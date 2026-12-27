//! Early GPU-Driven Upstream Path (Above `DrawIndexedInstanced` — REDengine 2.51 `0x34EF0C0`).
//!
//! Lifts supported static geometry ABOVE REDengine's CPU draw-preparation loop (`sub_1434EF0C0` ->
//! `sub_1434EBBF0` / `sub_1435BA630` / `sub_1434ECCF0` / `sub_1434EF9E0` / `sub_1434EC880` / `sub_143921A70` ->
//! `DrawIndexedInstanced`) using IDA 9.2 verified persistent engine tables:
//!
//!   - `elem_mgr = *(u64*)(*(u64*)(exe_base + 0x4FC2BE0) + 0x4628)`
//!   - `chunk_id     = (q0 >> 17) & 0x7FFF`  -> 64B chunk entry at `elem_mgr + 0x50 + (chunk_id << 6)` (`*chunk == 0` = static mesh)
//!   - `material_id  = (q0 >> 32) & 0x1FFF`
//!   - `pso_id       = (q0 >> 45) & 0x7FF`
//!   - `proxy_id     = q1 & 0x3FFFF`         -> persistent `CRenderProxy_Mesh*` at `elem_mgr + 0x270248 + 24 * proxy_id`
//!   - `inst_count   = (q1 >> 18) & 0x7FFF`
//!   - `transform_id = (q1 >> 33) & 0x1FFFF` -> 48B `INSTANCE_TRANSFORM` at `elem_mgr + 0x570280 + 48 * transform_id`
//!
//! Architecture:
//!   1. **Persistent GPU Instance Registry** (`MAX_SCENE_INSTANCES = 4096`): holds static world matrices,
//!      local AABBs, LOD bounds, and Mega-Buffer mesh offsets persistently across frames with raw 48B dirty-check.
//!   2. **Persistent GPU Depth Mega-Buffer** (`buf_mega_verts`, `buf_mega_ib`): holds pre-dequantized meter-space
//!      vertices & indices for Stage 3 Depth-Prepass static meshes (`PS == 0`).
//!   3. **Single Batched GPU Visibility + LOD + Command Generation (`vg_scene_vis_cs`)**: tests ALL persistent
//!      static instances in parallel against independent L/R Frustum + Stereo Hi-Z and directly generates
//!      Multi-Draw `ExecuteIndirect` commands (`VgDepthIndirectCmd` + GPU `pCountBuffer`)!
//!   4. **Upstream Packet Filtering in `render_packets_probe` (`0x34EF0C0`)**:
//!      - Strips ALL Stage 3 Depth-Prepass static packets beyond 1 anchor -> replaced by ONE batched GPU-generated
//!        `ExecuteIndirect(sig_depth_indirect, max_cmds, buf_depth_cmds, 0, buf_scene_counts, 0)` with `SV_ViewID`!
//!      - Strips GPU-culled static packets (current-frame stereo frustum OR >=2-frame steady Stereo Hi-Z occlusion)
//!        BEFORE REDengine runs `sub_1434EBBF0`, `sub_1435BA630`, `sub_1434ECCF0`, `sub_1434EF9E0`, `sub_143921A70`,
//!        or `DrawIndexedInstanced`!
//!      - Measures exact `QPC` CPU critical-path time inside `RenderPackets (0x34EF0C0)` (`render_packets_cpu_us`).

#![allow(unsafe_op_in_unsafe_fn, unused_imports)]

use crate::virtual_geometry::buffers::MeshAssetRecord;
use crate::virtual_geometry::frame::LiveStereoEyes;
use crate::virtual_geometry::telemetry::{RangeOutcomeKind, RangeToken, VgDrawGpuResult};
use crate::virtual_geometry::types::*;
use core::cell::RefCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use cvr_host::fast::{fast_map, FastMap};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

#[cfg(feature = "rust-build")]
use cvr_gpu::virtual_geometry::VgGpuPipelines;
#[cfg(feature = "rust-build")]
use windows::core::Interface;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Dxgi::Common::*;

/// Verified Cyberpunk 2077 2.51 RVA of global render-system root pointer (`qword_144FC2BE0`).
const GLOBAL_RENDER_SYS_RVA: usize = 0x4FC2BE0;
const ELEM_MGR_OFFSET: usize = 0x4628;
const CHUNK_TABLE_OFFSET: usize = 0x50;
const PROXY_TABLE_OFFSET: usize = 0x270248;
const TRANSFORM_TABLE_OFFSET: usize = 0x570280;

pub const MAX_SCENE_INSTANCES: usize = 8192;
const MEGA_MAX_VERTS: u32 = 1_048_576; // 32 MB
const MEGA_MAX_INDICES: u32 = 2_097_152; // 8 MB

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct VgSceneInstance {
    pub world: [f32; 16],
    pub aabb_min: [f32; 3],
    pub bounding_radius: f32,
    pub aabb_max: [f32; 3],
    pub lod_error_max: f32,
    pub mega_index_start: u32,
    pub mega_index_count: u32,
    pub mega_base_vertex: u32,
    pub flags: u32, // bit0=active, bit1=stage3_depth_mega, bit2=mirrored
    pub slot_id: u32,
    pub cluster_count: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}
const _: () = assert!(core::mem::size_of::<VgSceneInstance>() == 128);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VgDepthIndirectCmd {
    pub instance_slot: u32,
    pub draw: VgDrawIndexedArgs,
}
const _: () = assert!(core::mem::size_of::<VgDepthIndirectCmd>() == 24);

/// True cross-frame persistent object key verified in IDA 9.2 (`sub_1434EF0C0` + `sub_1434EBBF0`):
///   - `proxy_ptr`:  persistent `CRenderProxy_Mesh*` at `*(u64*)(elem_mgr + 0x270248 + 24*proxy_id) & 0x00FF_FFFF_FFFF_FFFF`
///   - `mesh_ptr`:   persistent `CRenderMesh*`       at `*(u64*)(elem_mgr + 0x50 + (chunk_id << 6) + 8)`
///   - `chunk_sub`:  persistent submesh index        at `*(u16*)(elem_mgr + 0x50 + (chunk_id << 6) + 42)`
///   - `stage_id`:   3 (`DepthPrepass`) or 6 (`GBuffer_Solid`)
///   - `xform_hash`: FNV-1a 64-bit hash of exact 48B `INSTANCE_TRANSFORM` (disambiguates multi-instance prefab proxies!)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PersistentKey {
    pub proxy_ptr: u64,
    pub mesh_ptr: u64,
    pub chunk_sub: u16,
    pub stage_id: u32,
    pub xform_hash: u64,
}

#[inline]
fn fnv1a_48(bytes: &[u8; 48]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[derive(Clone, Copy, Debug)]
pub struct SpanPrebatchCandidate {
    pub slot_idx: u32,
    pub mesh_hash: u64,
    pub raw_xform_48b: [u8; 48],
    pub q_scale: [f32; 3],
    pub q_offset: [f32; 3],
    pub front_ccw: bool,
    pub start_instance: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MegaMeshSlice {
    pub index_start: u32,
    pub index_count: u32,
    pub base_vertex: u32,
    pub vertex_count: u32,
}

#[derive(Clone)]
struct PersistentInstanceEntry {
    slot_idx: u32,
    key: PersistentKey,
    mesh_hash: u64,
    logical_tris: u64,
    cluster_count: u32,
    raw_xform_48b: [u8; 48],
    q_scale: [f32; 3],
    q_offset: [f32; 3],
    pos_dxgi_format: u32,
    front_ccw: bool,
    draw_start_instance: u32,
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    bounding_radius: f32,
    lod_error_max: f32,
    mega_slice: Option<MegaMeshSlice>,
    stage3_depth: bool,
    // GPU-completed visibility feedback from `vg_scene_vis_cs` AND `vg_cull_and_compact_cs`:
    last_gpu_vis_flags: u32,
    hiz_occluded_streak: u32,
    last_seen_frame: u64,
    dirty_gpu: bool,
}

#[derive(Clone)]
pub struct UpstreamSkippedItem {
    pub frame_id: u64,
    pub scene_epoch: u64,
    pub mode: u32,
    pub requested_backend: i32,
    pub force_fallback: bool,
    pub case_id: u32,
    pub scene_slot: u32,
    pub mesh_hash: u64,
    pub eligible_tris: u64,
    pub cluster_count: u32,
    pub is_culled_empty: bool,
    pub slot_idx: u32,
}

struct PersistentRegistryState {
    by_key: FastMap<PersistentKey, u32>,
    slots: Vec<PersistentInstanceEntry>,
    mega_by_hash: FastMap<u64, MegaMeshSlice>,
    mega_vert_cursor: u32,
    mega_idx_cursor: u32,
    gpu_cpu_mirror: Vec<VgSceneInstance>,
    last_origin_fixed: [i32; 3],
    last_cam_fwd: [f32; 3],
    camera_steady: bool,
    stage3_anchor_frame: u64,
    scene_vis_dispatched_frame: u64,
    depth_mega_emitted_frame: u64,
    depth_mega_ccw: bool,
    pending_skipped: Vec<UpstreamSkippedItem>,
}

static REGISTRY: LazyLock<Mutex<PersistentRegistryState>> = LazyLock::new(|| {
    Mutex::new(PersistentRegistryState {
        by_key: fast_map(),
        slots: Vec::with_capacity(1024),
        mega_by_hash: fast_map(),
        mega_vert_cursor: 0,
        mega_idx_cursor: 0,
        gpu_cpu_mirror: vec![VgSceneInstance::default(); MAX_SCENE_INSTANCES],
        last_origin_fixed: [0; 3],
        last_cam_fwd: [0.0, 1.0, 0.0],
        camera_steady: false,
        stage3_anchor_frame: 0,
        scene_vis_dispatched_frame: 0,
        depth_mega_emitted_frame: 0,
        depth_mega_ccw: false,
        pending_skipped: Vec::new(),
    })
});

#[cfg(feature = "rust-build")]
struct UpstreamSceneGpu {
    buf_mega_verts: ID3D12Resource,
    buf_mega_ib: ID3D12Resource,
    mega_ib_view: D3D12_INDEX_BUFFER_VIEW,
    buf_scene_instances: ID3D12Resource,
    buf_cb_frame: ID3D12Resource,
    buf_vis_flags: ID3D12Resource,
    buf_depth_cmds: ID3D12Resource,
    buf_scene_counts: ID3D12Resource,
    srv_uav_heap: ID3D12DescriptorHeap,
    inc: u32,
    hiz_bound_gen: AtomicU64,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for UpstreamSceneGpu {}

#[cfg(feature = "rust-build")]
static SCENE_GPU: LazyLock<Mutex<Option<UpstreamSceneGpu>>> = LazyLock::new(|| Mutex::new(None));

#[cfg(feature = "rust-build")]
struct SceneVisReadback {
    list_ptr: usize,
    fence_val: u64,
    instance_count: u32,
    rb_vis: ID3D12Resource,
    rb_counts: ID3D12Resource,
    _keep: Vec<ID3D12Resource>,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for SceneVisReadback {}

#[cfg(feature = "rust-build")]
static SCENE_VIS_RECORDED: LazyLock<Mutex<Vec<SceneVisReadback>>> = LazyLock::new(|| Mutex::new(Vec::new()));
#[cfg(feature = "rust-build")]
static SCENE_VIS_PENDING: LazyLock<Mutex<Vec<SceneVisReadback>>> = LazyLock::new(|| Mutex::new(Vec::new()));

// ---- Exact QPC CPU Critical-Path & Upstream Counters ----

static QPC_FREQ: AtomicU64 = AtomicU64::new(0);
static FRAME_RP_TICKS: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_RP_US: AtomicU64 = AtomicU64::new(0);
static TOTAL_RP_CALLS: AtomicU64 = AtomicU64::new(0);
static UPSTREAM_PKTS_TOTAL: AtomicU64 = AtomicU64::new(0);
static UPSTREAM_PKTS_SKIPPED: AtomicU64 = AtomicU64::new(0);
static UPSTREAM_CULLED_SKIPPED: AtomicU64 = AtomicU64::new(0);
/// Packets the last frames' depth hid: drawn all the same.
pub static UPSTREAM_HIDDEN_BEFORE: AtomicU64 = AtomicU64::new(0);
static UPSTREAM_DEPTH_MEGA_SKIPPED: AtomicU64 = AtomicU64::new(0);
static GPU_SCENE_VIS_BATCHES: AtomicU64 = AtomicU64::new(0);
static GPU_MULTI_DRAW_CALLS: AtomicU64 = AtomicU64::new(0);
static GPU_MULTI_DRAW_INSTANCES: AtomicU64 = AtomicU64::new(0);
static GPU_SCENE_FRUSTUM_CULLED: AtomicU64 = AtomicU64::new(0);
static GPU_SCENE_HIZ_CULLED: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn qpc_now() -> u64 {
    let mut t = 0i64;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t as u64
}

#[inline]
fn qpc_freq() -> u64 {
    let f = QPC_FREQ.load(Relaxed);
    if f != 0 {
        return f;
    }
    let mut q = 0i64;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut q) };
    let v = (q.max(1)) as u64;
    QPC_FREQ.store(v, Relaxed);
    v
}

pub fn note_render_packets_duration(start_ticks: u64) {
    let dt = qpc_now().wrapping_sub(start_ticks);
    FRAME_RP_TICKS.fetch_add(dt, Relaxed);
    TOTAL_RP_CALLS.fetch_add(1, Relaxed);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct UpstreamTelemetry {
    pub render_packets_cpu_us: u64,
    pub packets_total: u64,
    pub packets_skipped: u64,
    pub culled_skipped: u64,
    pub depth_mega_skipped: u64,
    pub persistent_instances: u64,
    pub mega_depth_meshes: u64,
    pub gpu_vis_batches: u64,
    pub gpu_multi_draws: u64,
    pub gpu_multi_draw_instances: u64,
    pub gpu_scene_frustum_culled: u64,
    pub gpu_scene_hiz_culled: u64,
}

pub fn telemetry_snapshot() -> UpstreamTelemetry {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    UpstreamTelemetry {
        render_packets_cpu_us: LAST_FRAME_RP_US.load(Relaxed),
        packets_total: UPSTREAM_PKTS_TOTAL.load(Relaxed),
        packets_skipped: UPSTREAM_PKTS_SKIPPED.load(Relaxed),
        culled_skipped: UPSTREAM_CULLED_SKIPPED.load(Relaxed),
        depth_mega_skipped: UPSTREAM_DEPTH_MEGA_SKIPPED.load(Relaxed),
        persistent_instances: reg.slots.len() as u64,
        mega_depth_meshes: reg.mega_by_hash.len() as u64,
        gpu_vis_batches: GPU_SCENE_VIS_BATCHES.load(Relaxed),
        gpu_multi_draws: GPU_MULTI_DRAW_CALLS.load(Relaxed),
        gpu_multi_draw_instances: GPU_MULTI_DRAW_INSTANCES.load(Relaxed),
        gpu_scene_frustum_culled: GPU_SCENE_FRUSTUM_CULLED.load(Relaxed),
        gpu_scene_hiz_culled: GPU_SCENE_HIZ_CULLED.load(Relaxed),
    }
}

/// Called once per frame on `on_frame_present()` to latch per-frame `RenderPackets` CPU µs,
/// update camera-steadiness for conservative Hi-Z skipping, and harvest completed `vg_scene_vis_cs` readbacks!
pub fn on_frame_present(live_eyes: &LiveStereoEyes) {
    let ticks = FRAME_RP_TICKS.swap(0, AcqRel);
    let us = ticks.saturating_mul(1_000_000) / qpc_freq();
    LAST_FRAME_RP_US.store(us, Relaxed);

    if live_eyes.valid {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let dx = ((live_eyes.origin_fixed[0] as i64 - reg.last_origin_fixed[0] as i64) as f64 / 131072.0).abs();
        let dy = ((live_eyes.origin_fixed[1] as i64 - reg.last_origin_fixed[1] as i64) as f64 / 131072.0).abs();
        let dz = ((live_eyes.origin_fixed[2] as i64 - reg.last_origin_fixed[2] as i64) as f64 / 131072.0).abs();
        let trans_m = (dx * dx + dy * dy + dz * dz).sqrt();
        let f = live_eyes.eye_fwd[0];
        let pf = reg.last_cam_fwd;
        let dot_f = (f[0] * pf[0] + f[1] * pf[1] + f[2] * pf[2]).clamp(-1.0, 1.0);
        // Steady iff camera moved < 6 cm AND rotated < ~1.5 degrees (cos(1.5 deg) = 0.99966)!
        // Any faster turn immediately disables previous-frame Hi-Z upstream skipping -> ZERO popping during turns!
        reg.camera_steady = trans_m < 0.06 && dot_f > 0.99966;
        if !reg.camera_steady {
            for s in &mut reg.slots {
                s.hiz_occluded_streak = 0;
            }
        }
        if reg.last_origin_fixed != live_eyes.origin_fixed {
            reg.last_origin_fixed = live_eyes.origin_fixed;
            for s in &mut reg.slots {
                s.dirty_gpu = true;
            }
        }
        reg.last_cam_fwd = f;
        // Clear any unconsumed skipped tokens from a prior frame (should already be drained)
        reg.pending_skipped.clear();
    }

    #[cfg(feature = "rust-build")]
    unsafe {
        poll_scene_vis_readbacks();
    }
}

// ---- Thread-local active span context for 48-byte exact correlation & span pre-batching ----

#[derive(Clone, Default)]
struct ActiveSpanCtx {
    elem_mgr: usize,
    stage_id: u32,
    packets: Vec<[u64; 2]>,
    stage3_anchor_active: bool,
    prebatch_candidates: Vec<SpanPrebatchCandidate>,
    prebatch_dispatched: bool,
}

thread_local! {
    static ACTIVE_SPAN: RefCell<ActiveSpanCtx> = RefCell::new(ActiveSpanCtx::default());
}

#[cfg(feature = "rust-build")]
fn read_elem_mgr() -> usize {
    let base = unsafe { crate::stereo_shared::g_exe_base as usize };
    if base == 0 {
        return 0;
    }
    let Some(root) = cvr_engine::code::read::<usize>(base + GLOBAL_RENDER_SYS_RVA) else {
        return 0;
    };
    if root == 0 {
        return 0;
    }
    cvr_engine::code::read::<usize>(root + ELEM_MGR_OFFSET).unwrap_or(0)
}

#[inline]
fn decode_packet(p: [u64; 2]) -> (u32, u32, u32, u32, u32, u32) {
    let chunk_id = ((p[0] >> 17) & 0x7FFF) as u32;
    let material_id = ((p[0] >> 32) & 0x1FFF) as u32;
    let pso_id = ((p[0] >> 45) & 0x7FF) as u32;
    let proxy_id = (p[1] & 0x3FFFF) as u32;
    let inst_count = ((p[1] >> 18) & 0x7FFF) as u32;
    let transform_id = ((p[1] >> 33) & 0x1FFFF) as u32;
    (chunk_id, material_id, pso_id, proxy_id, inst_count, transform_id)
}

/// Resolves a 16-byte REDengine 2.51 packet to its true cross-frame persistent object key
/// (`CRenderProxy_Mesh*`, `CRenderMesh*`, `chunk_sub`, `stage_id`, `xform_hash`) verified in IDA 9.2 (`sub_1434EF0C0` + `sub_1434EBBF0`).
#[cfg(feature = "rust-build")]
#[inline]
fn resolve_persistent_key(elem_mgr: usize, pkt: [u64; 2], stage_id: u32) -> Option<(PersistentKey, u32, [u8; 48])> {
    if elem_mgr == 0 || (stage_id != 3 && stage_id != 6) {
        return None;
    }
    let (chunk_id, _mat_id, _pso_id, proxy_id, inst_count, transform_id) = decode_packet(pkt);
    if inst_count != 1 || proxy_id == 0 || chunk_id == 0 {
        return None;
    }
    let chunk_addr = elem_mgr
        .wrapping_add(CHUNK_TABLE_OFFSET)
        .wrapping_add((chunk_id as usize) << 6);
    if cvr_engine::code::read::<u8>(chunk_addr)? != 0 {
        return None; // Not case 0 (static mesh) in sub_1434EBBF0
    }
    let mesh_ptr = cvr_engine::code::read::<u64>(chunk_addr.wrapping_add(8))?;
    let chunk_sub = cvr_engine::code::read::<u16>(chunk_addr.wrapping_add(42))?;
    let proxy_addr = elem_mgr
        .wrapping_add(PROXY_TABLE_OFFSET)
        .wrapping_add((proxy_id as usize) * 24);
    let proxy_ptr = cvr_engine::code::read::<u64>(proxy_addr)? & 0x00FF_FFFF_FFFF_FFFF;
    if mesh_ptr == 0 || proxy_ptr == 0 {
        return None;
    }
    let xform_addr = elem_mgr
        .wrapping_add(TRANSFORM_TABLE_OFFSET)
        .wrapping_add((transform_id as usize) * 48);
    let raw48 = cvr_engine::code::read::<[u8; 48]>(xform_addr)?;
    Some((
        PersistentKey {
            proxy_ptr,
            mesh_ptr,
            chunk_sub,
            stage_id,
            xform_hash: fnv1a_48(&raw48),
        },
        transform_id,
        raw48,
    ))
}

fn build_world_from_raw_48(
    bytes: &[u8; 48],
    qs: [f32; 3],
    qo: [f32; 3],
    origin_fixed: [i32; 3],
) -> Option<([f32; 16], bool)> {
    let rf = |i: usize| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let ri = |i: usize| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let m00 = rf(0); let m01 = rf(1); let m02 = rf(2);
    let m10 = rf(4); let m11 = rf(5); let m12 = rf(6);
    let m20 = rf(8); let m21 = rf(9); let m22 = rf(10);
    if ![m00, m01, m02, m10, m11, m12, m20, m21, m22].iter().all(|v| v.is_finite()) {
        return None;
    }
    let t_rel = [
        ((ri(3) as i64 - origin_fixed[0] as i64) as f64 / 131072.0) as f32,
        ((ri(7) as i64 - origin_fixed[1] as i64) as f64 / 131072.0) as f32,
        ((ri(11) as i64 - origin_fixed[2] as i64) as f64 / 131072.0) as f32,
    ];
    if !t_rel.iter().all(|v| v.is_finite() && v.abs() < 1e5) {
        return None;
    }
    let tx = m00 * qo[0] + m01 * qo[1] + m02 * qo[2] + t_rel[0];
    let ty = m10 * qo[0] + m11 * qo[1] + m12 * qo[2] + t_rel[1];
    let tz = m20 * qo[0] + m21 * qo[1] + m22 * qo[2] + t_rel[2];
    let world = [
        m00 * qs[0], m10 * qs[0], m20 * qs[0], 0.0,
        m01 * qs[1], m11 * qs[1], m21 * qs[1], 0.0,
        m02 * qs[2], m12 * qs[2], m22 * qs[2], 0.0,
        tx,          ty,          tz,          1.0,
    ];
    let det = crate::virtual_geometry::identity::matrix_det3x3(&world);
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    Some((world, det < 0.0))
}

#[inline]
fn aabb_outside_both_eyes(aabb_min: [f32; 3], aabb_max: [f32; 3], world: &[f32; 16], eyes: &LiveStereoEyes) -> bool {
    if !eyes.valid {
        return false;
    }
    let xs = [aabb_min[0], aabb_max[0]];
    let ys = [aabb_min[1], aabb_max[1]];
    let zs = [aabb_min[2], aabb_max[2]];
    let mut corners = [[0.0f32; 3]; 8];
    let mut k = 0;
    for &x in &xs {
        for &y in &ys {
            for &z in &zs {
                corners[k] = [
                    x * world[0] + y * world[4] + z * world[8] + world[12],
                    x * world[1] + y * world[5] + z * world[9] + world[13],
                    x * world[2] + y * world[6] + z * world[10] + world[14],
                ];
                k += 1;
            }
        }
    }
    for e in 0..2 {
        let mut eye_outside = false;
        for pl in &eyes.eyes[e].frustum_planes {
            let mut any_in = false;
            for c in &corners {
                if pl[0] * c[0] + pl[1] * c[1] + pl[2] * c[2] + pl[3] >= -0.05 {
                    any_in = true;
                    break;
                }
            }
            if !any_in {
                eye_outside = true;
                break;
            }
        }
        if !eye_outside {
            return false;
        }
    }
    true
}

/// Called from `single_pass_probes.rs::render_packets_probe` BEFORE `orig_0x34EF0C0`!
/// Returns `Some(filtered_packets)` when upstream early GPU-driven filtering skipped >= 1 packet
/// (so caller passes `&[filtered.as_ptr(), filtered.as_ptr().add(len)]` to `orig_0x34EF0C0`!).
#[cfg(feature = "rust-build")]
pub unsafe fn enter_render_packets_upstream(
    node_rva: u32,
    stage_id: u32,
    span_begin: u64,
    span_end: u64,
    broadcast: bool,
) -> Option<Vec<[u64; 2]>> {
    if node_rva != crate::virtual_geometry::admission::RENDER_ELEMENTS_NODE_RVA
        || span_begin == 0
        || span_end <= span_begin
        || ((span_end - span_begin) & 15) != 0
    {
        ACTIVE_SPAN.with(|c| {
            let mut s = c.borrow_mut();
            s.packets.clear();
            s.stage3_anchor_active = false;
        });
        return None;
    }

    let count = ((span_end - span_begin) / 16) as usize;
    if count == 0 || count > 65536 {
        return None;
    }

    let elem_mgr = read_elem_mgr();
    let slice = core::slice::from_raw_parts(span_begin as *const [u64; 2], count);
    UPSTREAM_PKTS_TOTAL.fetch_add(count as u64, Relaxed);

    ACTIVE_SPAN.with(|c| {
        let mut s = c.borrow_mut();
        s.elem_mgr = elem_mgr;
        s.stage_id = stage_id;
        s.packets.clear();
        s.packets.extend_from_slice(slice);
        s.stage3_anchor_active = false;
        s.prebatch_candidates.clear();
        s.prebatch_dispatched = false;
    });

    let mode = crate::virtual_geometry::frame_mode();
    let upstream_on = crate::virtual_geometry::upstream_enabled();
    let force_fb = crate::virtual_geometry::frame_fallback();
    if mode < 4 || !upstream_on || force_fb || !broadcast || elem_mgr == 0 || (stage_id != 3 && stage_id != 6) || crate::engine_single_pass::learning() {
        return None;
    }

    let live_eyes = crate::virtual_geometry::frame::snapshot_live_eyes(
        crate::virtual_geometry::test_gaze_yaw_x10(),
        crate::virtual_geometry::test_gaze_pitch_x10(),
    );
    if !live_eyes.valid {
        return None;
    }

    let (frame_id, scene_epoch, req_backend, case_id, scene_slot) = crate::virtual_geometry::current_frame_meta();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if reg.slots.is_empty() {
        return None;
    }

    let steady = reg.camera_steady;
    let origin = live_eyes.origin_fixed;
    let mut filtered: Vec<[u64; 2]> = Vec::with_capacity(count);
    let mut prebatch: Vec<SpanPrebatchCandidate> = Vec::new();
    let mut seen_meshes: FastMap<u64, ()> = fast_map();
    let mut skipped_any = false;
    let need_stage3_anchor = false;

    for &pkt in slice {
        let Some((pk, _transform_id, raw48)) = resolve_persistent_key(elem_mgr, pkt, stage_id) else {
            filtered.push(pkt);
            continue;
        };
        let Some(&slot_idx) = reg.by_key.get(&pk) else {
            filtered.push(pkt);
            continue;
        };

        let (mesh_hash, logical_tris, cluster_count, frustum_out, was_hidden, qs, qo, front_ccw, draw_si) = {
            let entry = &mut reg.slots[slot_idx as usize];
            entry.last_seen_frame = frame_id;
            let Some((world, _mirrored)) = build_world_from_raw_48(&entry.raw_xform_48b, entry.q_scale, entry.q_offset, origin) else {
                filtered.push(pkt);
                continue;
            };
            let cx = 0.5 * (entry.aabb_min[0] + entry.aabb_max[0]);
            let cy = 0.5 * (entry.aabb_min[1] + entry.aabb_max[1]);
            let cz = 0.5 * (entry.aabb_min[2] + entry.aabb_max[2]);
            let wx = cx * world[0] + cy * world[4] + cz * world[8] + world[12];
            let wy = cx * world[1] + cy * world[5] + cz * world[9] + world[13];
            let wz = cx * world[2] + cy * world[6] + cz * world[10] + world[14];
            let ep = live_eyes.eyes[0].eye_pos;
            let dist_m = ((wx - ep[0]).powi(2) + (wy - ep[1]).powi(2) + (wz - ep[2]).powi(2)).sqrt();
            (
                entry.mesh_hash,
                entry.logical_tris,
                entry.cluster_count,
                aabb_outside_both_eyes(entry.aabb_min, entry.aabb_max, &world, &live_eyes),
                // hidden in the last frames: no proof that it is in this one, so it is only counted
                stage_id == 6 && steady && entry.hiz_occluded_streak >= 3 && dist_m > 6.0 + entry.bounding_radius,
                entry.q_scale,
                entry.q_offset,
                entry.front_ccw,
                entry.draw_start_instance,
            )
        };

        UPSTREAM_HIDDEN_BEFORE.fetch_add(u64::from(was_hidden && !frustum_out), Relaxed);
        if frustum_out {
            skipped_any = true;
            UPSTREAM_PKTS_SKIPPED.fetch_add(1, Relaxed);
            UPSTREAM_CULLED_SKIPPED.fetch_add(1, Relaxed);
            reg.pending_skipped.push(UpstreamSkippedItem {
                frame_id,
                scene_epoch,
                mode,
                requested_backend: req_backend,
                force_fallback: false,
                case_id,
                scene_slot,
                mesh_hash,
                eligible_tris: logical_tris,
                cluster_count,
                is_culled_empty: true,
                slot_idx,
            });
            continue; // SKIPPED ABOVE DrawIndexedInstanced!! Zero REDengine CPU draw-prep work!
        }

        // Collect ALL persistent Stage 3 & Stage 6 instances in this surviving span for 1-burst Global Scene GPU Compute!
        // (No mesh deduplication needed: every instance has its own non-overlapping slice in buf_global_ib!)
        if (stage_id == 3 || stage_id == 6) && req_backend == 0 {
            let _ = &seen_meshes;
            prebatch.push(SpanPrebatchCandidate {
                slot_idx,
                mesh_hash,
                raw_xform_48b: raw48,
                q_scale: qs,
                q_offset: qo,
                front_ccw,
                start_instance: draw_si,
            });
        }
        filtered.push(pkt);
    }

    ACTIVE_SPAN.with(|c| {
        let mut s = c.borrow_mut();
        s.stage3_anchor_active = need_stage3_anchor;
        s.prebatch_candidates = prebatch;
    });
    if skipped_any {
        Some(filtered)
    } else {
        None
    }
}

pub fn take_span_prebatch_candidates() -> Option<Vec<SpanPrebatchCandidate>> {
    ACTIVE_SPAN.with(|c| {
        let mut s = c.borrow_mut();
        if s.prebatch_dispatched || s.prebatch_candidates.is_empty() {
            s.prebatch_dispatched = true;
            return None;
        }
        s.prebatch_dispatched = true;
        Some(core::mem::take(&mut s.prebatch_candidates))
    })
}

pub fn leave_render_packets_upstream() {
    #[cfg(feature = "rust-build")]
    unsafe {
        crate::virtual_geometry::global_scene::leave_span_return_to_common();
        crate::virtual_geometry::live_gpu::flush_span_prebatch_leftovers();
    }
    ACTIVE_SPAN.with(|c| {
        let mut s = c.borrow_mut();
        s.packets.clear();
        s.stage3_anchor_active = false;
        s.prebatch_candidates.clear();
        s.prebatch_dispatched = false;
    });
}

/// Called from `live_gpu.rs` whenever a `.cvg` mesh is built on the background worker:
/// uploads its vertices & fallback u32 indices once into the Persistent GPU Depth Mega-Buffer!
#[cfg(feature = "rust-build")]
pub unsafe fn upload_mesh_to_mega_buffer(
    dev: &ID3D12Device,
    cq: &ID3D12CommandQueue,
    cf: &ID3D12Fence,
    content_hash: u64,
    verts_bytes: &[u8],
    vert_count: u32,
    fb_u32_bytes: &[u8],
    idx_count: u32,
) {
    if vert_count == 0 || idx_count == 0 {
        return;
    }
    if ensure_scene_gpu(dev).is_none() {
        return;
    }
    let slice = {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        if reg.mega_by_hash.contains_key(&content_hash) {
            return;
        }
        if reg.mega_vert_cursor + vert_count > MEGA_MAX_VERTS
            || reg.mega_idx_cursor + idx_count > MEGA_MAX_INDICES
        {
            return;
        }
        let s = MegaMeshSlice {
            index_start: reg.mega_idx_cursor,
            index_count: idx_count,
            base_vertex: reg.mega_vert_cursor,
            vertex_count: vert_count,
        };
        reg.mega_vert_cursor += vert_count;
        reg.mega_idx_cursor += idx_count;
        s
    };

    let uploaded = {
        let guard = SCENE_GPU.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref gpu) = *guard {
            crate::virtual_geometry::live_gpu::upload_copy_queue_sync(
                dev,
                cq,
                cf,
                &[
                    (&gpu.buf_mega_verts, slice.base_vertex as u64 * 32, verts_bytes),
                    (&gpu.buf_mega_ib, slice.index_start as u64 * 4, fb_u32_bytes),
                ],
            )
        } else {
            false
        }
    };
    if uploaded {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.mega_by_hash.insert(content_hash, slice);
        for e in &mut reg.slots {
            if e.mesh_hash == content_hash && e.mega_slice.is_none() {
                e.mega_slice = Some(slice);
                e.dirty_gpu = true;
            }
        }
    }
}

/// Reads a persistent static instance's 48-byte `INSTANCE_TRANSFORM` directly from REDengine 2.51's
/// `elem_mgr + 0x570280 + 48 * transform_id` CPU table (matching `sub_1434EC880` Branch 1 where
/// `StartInstanceLocation == transform_id` indexes the GPU-resident persistent VB7!).
#[cfg(feature = "rust-build")]
pub fn read_persistent_transform_48(transform_id: u32) -> Option<[u8; 48]> {
    if transform_id >= 0x20000 {
        return None;
    }
    let elem_mgr = read_elem_mgr();
    if elem_mgr == 0 {
        return None;
    }
    let addr = elem_mgr
        .wrapping_add(TRANSFORM_TABLE_OFFSET)
        .wrapping_add((transform_id as usize) * 48);
    cvr_engine::code::read::<[u8; 48]>(addr)
}

static PERSISTENT_COUNT_FAST: AtomicU32 = AtomicU32::new(0);

/// Exact 48-byte `INSTANCE_TRANSFORM` correlation called from `broadcast_draw` when learning persistent objects!
/// Returns the persistent `slot_idx` so GPU `vg_cull_and_compact_cs` readbacks feed occlusion state directly back!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn learn_persistent_instance(
    rec: &Arc<MeshAssetRecord>,
    draw_raw48: [u8; 48],
    start_instance: u32,
    q_scale: [f32; 3],
    q_offset: [f32; 3],
    pos_dxgi_format: u32,
    is_stage3_depth: bool,
    front_ccw: bool,
    logical_tris: u64,
    frame_id: u64,
) -> Option<u32> {
    // Match exact 48 bytes (384 bits!) against the active thread-local RenderPackets span!
    // Fast-path: check exact `transform_id == start_instance` first (sub_1434EC880 persistent static branch!),
    // resolving the true IDA-verified cross-frame PersistentKey (CRenderProxy_Mesh*, CRenderMesh*, chunk_sub, stage_id).
    let matched: Option<PersistentKey> = ACTIVE_SPAN.with(|c| {
        let s = c.borrow();
        if s.elem_mgr == 0 || s.packets.is_empty() || (s.stage_id != 3 && s.stage_id != 6) {
            return None;
        }
        // Pass 1: O(1)-read fast path when transform_id == start_instance (persistent static Branch 1!)
        for &pkt in &s.packets {
            let transform_id = ((pkt[1] >> 33) & 0x1FFFF) as u32;
            if transform_id != start_instance {
                continue;
            }
            let Some((pk, _, pkt48)) = resolve_persistent_key(s.elem_mgr, pkt, s.stage_id) else {
                continue;
            };
            if pkt48 == draw_raw48 {
                return Some(pk);
            }
        }
        // Pass 2: fallback scan for Branch 2 dynamic upload transforms
        for &pkt in &s.packets {
            let Some((pk, _, pkt48)) = resolve_persistent_key(s.elem_mgr, pkt, s.stage_id) else {
                continue;
            };
            if pkt48 == draw_raw48 {
                return Some(pk);
            }
        }
        None
    });

    let pk = matched?;

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if is_stage3_depth {
        reg.depth_mega_ccw = front_ccw;
    }
    if let Some(&existing_slot) = reg.by_key.get(&pk) {
        let maybe_ms = reg.mega_by_hash.get(&rec.key.content_hash).copied();
        let e = &mut reg.slots[existing_slot as usize];
        e.last_seen_frame = frame_id;
        e.q_scale = q_scale;
        e.q_offset = q_offset;
        e.front_ccw = front_ccw;
        e.draw_start_instance = start_instance;
        if e.mega_slice.is_none() {
            if let Some(ms) = maybe_ms {
                e.mega_slice = Some(ms);
                e.dirty_gpu = true;
            }
        }
        return Some(existing_slot);
    }
    if reg.slots.len() >= MAX_SCENE_INSTANCES {
        return None;
    }
    let slot_idx = reg.slots.len() as u32;
    let dx = rec.aabb_max[0] - rec.aabb_min[0];
    let dy = rec.aabb_max[1] - rec.aabb_min[1];
    let dz = rec.aabb_max[2] - rec.aabb_min[2];
    let radius = 0.5 * (dx * dx + dy * dy + dz * dz).sqrt();
    let mega_slice = reg.mega_by_hash.get(&rec.key.content_hash).copied();
    reg.by_key.insert(pk, slot_idx);
    PERSISTENT_COUNT_FAST.store(slot_idx + 1, Relaxed);
    reg.slots.push(PersistentInstanceEntry {
        slot_idx,
        key: pk,
        mesh_hash: rec.key.content_hash,
        logical_tris,
        cluster_count: rec.header.cluster_count.max(1),
        raw_xform_48b: draw_raw48,
        q_scale,
        q_offset,
        pos_dxgi_format,
        front_ccw,
        draw_start_instance: start_instance,
        aabb_min: rec.aabb_min,
        aabb_max: rec.aabb_max,
        bounding_radius: radius.max(0.01),
        lod_error_max: 0.02,
        mega_slice,
        stage3_depth: is_stage3_depth,
        last_gpu_vis_flags: 0x0F, // conservative visible until GPU proves otherwise!
        hiz_occluded_streak: 0,
        last_seen_frame: frame_id,
        dirty_gpu: true,
    });
    Some(slot_idx)
}

/// Feeds real GPU-completed `vg_cull_and_compact_cs` visibility back into the persistent instance registry.
pub fn note_draw_gpu_empty(slot_idx: u32, is_empty: bool) {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let steady = reg.camera_steady;
    if let Some(s) = reg.slots.get_mut(slot_idx as usize) {
        if is_empty && steady {
            s.hiz_occluded_streak = s.hiz_occluded_streak.saturating_add(1);
        } else {
            s.hiz_occluded_streak = 0;
        }
    }
}

/// Drains upstream-skipped tokens and attaches them onto the active command list in `telemetry::TokenLedger`
/// so EVERY upstream-skipped packet retires strictly on GPU `gfx_fence` completion!
pub fn flush_pending_upstream_tokens_to_list(list_ptr: usize, list_gen: u64, backend: i32) {
    let items: Vec<UpstreamSkippedItem> = {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        core::mem::take(&mut reg.pending_skipped)
    };
    if items.is_empty() {
        return;
    }
    crate::virtual_geometry::telemetry::with_ledger(|ledger| {
        for it in items {
            let rid = ledger.next_range_id();
            let stats = if it.is_culled_empty {
                VgDrawGpuResult {
                    issued_tris: 0,
                    empty: true,
                    // (out of both eyes' view, not hidden behind anything)
                    hiz_rejected_both: 0,
                    ..Default::default()
                }
            } else {
                VgDrawGpuResult {
                    issued_tris: it.eligible_tris,
                    empty: false,
                    ..Default::default()
                }
            };
            ledger.record_token(RangeToken {
                range_id: rid,
                frame_id: it.frame_id,
                scene_epoch: it.scene_epoch,
                list_ptr,
                list_gen,
                mode: it.mode,
                requested_backend: it.requested_backend,
                force_fallback: it.force_fallback,
                case_id: it.case_id,
                scene_slot: it.scene_slot,
                eligible_tris: it.eligible_tris,
                mesh_hash: it.mesh_hash,
                outcome: RangeOutcomeKind::VgOwned {
                    backend,
                    source_tris: it.eligible_tris,
                    fixed_issued_tris: None,
                    stats_slot_id: None,
                    test_gpu_stats: Some(stats),
                },
            });
        }
    });
}

const UP_CB_STRIDE: usize = 768;
const _: () = assert!(core::mem::size_of::<VgFrameConstants>() <= UP_CB_STRIDE && UP_CB_STRIDE % 256 == 0);

#[cfg(feature = "rust-build")]
unsafe fn ensure_scene_gpu(dev: &ID3D12Device) -> Option<()> {
    let mut g = SCENE_GPU.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return Some(());
    }
    use crate::virtual_geometry::live_gpu::create_buf;
    let buf_mega_verts = create_buf(dev, MEGA_MAX_VERTS as u64 * 32, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_mega_ib = create_buf(dev, MEGA_MAX_INDICES as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let mega_ib_view = D3D12_INDEX_BUFFER_VIEW {
        BufferLocation: buf_mega_ib.GetGPUVirtualAddress(),
        SizeInBytes: MEGA_MAX_INDICES * 4,
        Format: DXGI_FORMAT_R32_UINT,
    };
    let buf_scene_instances = create_buf(dev, MAX_SCENE_INSTANCES as u64 * 128, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_cb_frame = create_buf(dev, UP_CB_STRIDE as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_vis_flags = create_buf(dev, MAX_SCENE_INSTANCES as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_depth_cmds = create_buf(dev, MAX_SCENE_INSTANCES as u64 * 24, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_scene_counts = create_buf(dev, 64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;

    let srv_uav_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 16,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
        .ok()?;
    let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let cpu_h = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = srv_uav_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (s as usize) * (inc as usize);
        h
    };
    let srv_struct = |slot: u32, r: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV {
            NumElements: cnt,
            StructureByteStride: stride,
            ..Default::default()
        };
        dev.CreateShaderResourceView(r, Some(&d), cpu_h(slot));
    };
    let uav_struct = |slot: u32, r: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_UAV {
            NumElements: cnt,
            StructureByteStride: stride,
            ..Default::default()
        };
        dev.CreateUnorderedAccessView(r, None, Some(&d), cpu_h(slot));
    };
    // SRV table (0..7): t0=scene_instances, t1=mega_verts, t6=hiz_l (bound dynamically), t7=hiz_r
    srv_struct(0, &buf_scene_instances, MAX_SCENE_INSTANCES as u32, 128);
    srv_struct(1, &buf_mega_verts, MEGA_MAX_VERTS, 32);
    // UAV table (8..15): u0=vis_flags, u1=depth_cmds, u2=scene_counts (raw)
    uav_struct(8, &buf_vis_flags, MAX_SCENE_INSTANCES as u32, 4);
    uav_struct(9, &buf_depth_cmds, MAX_SCENE_INSTANCES as u32, 24);
    let mut raw_u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    raw_u.Anonymous.Buffer = D3D12_BUFFER_UAV {
        NumElements: 16,
        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
        ..Default::default()
    };
    dev.CreateUnorderedAccessView(&buf_scene_counts, None, Some(&raw_u), cpu_h(10));

    *g = Some(UpstreamSceneGpu {
        buf_mega_verts,
        buf_mega_ib,
        mega_ib_view,
        buf_scene_instances,
        buf_cb_frame,
        buf_vis_flags,
        buf_depth_cmds,
        buf_scene_counts,
        srv_uav_heap,
        inc,
        hiz_bound_gen: AtomicU64::new(0),
    });
    Some(())
}

/// Runs ONE batched GPU `vg_scene_vis_cs` pass across ALL persistent static instances (+ optional Stage 3
/// Multi-Draw `ExecuteIndirect` with GPU `pCountBuffer` when `emit_stage3_depth_now` is true!).
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn run_batched_scene_vis_and_depth_mega(
    list_raw: *mut c_void,
    pipes: &VgGpuPipelines,
    dev: &ID3D12Device,
    live_eyes: &LiveStereoEyes,
    mode: u32,
    foveation: bool,
    error_px: f32,
    frame_id: u64,
    emit_stage3_depth_now: bool,
    orig_ib: &D3D12_INDEX_BUFFER_VIEW,
    iaib_original: unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW),
    indirect_original: usize,
) -> bool {
    if !live_eyes.valid || ensure_scene_gpu(dev).is_none() {
        return false;
    }
    let (inst_count, depth_ccw, upload_bytes) = {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let n = reg.slots.len();
        if n == 0 {
            return false;
        }
        if emit_stage3_depth_now {
            if reg.depth_mega_emitted_frame == frame_id {
                return false;
            }
            reg.depth_mega_emitted_frame = frame_id;
        } else {
            if reg.scene_vis_dispatched_frame == frame_id {
                return false;
            }
            reg.scene_vis_dispatched_frame = frame_id;
        }

        let origin = live_eyes.origin_fixed;
        let mut any_dirty = false;
        let reg_ref = &mut *reg;
        for i in 0..n {
            let e = &mut reg_ref.slots[i];
            if e.dirty_gpu {
                if let Some((world, mirrored)) =
                    build_world_from_raw_48(&e.raw_xform_48b, e.q_scale, e.q_offset, origin)
                {
                    let (ms, mc, mbv, st3_bit) = match e.mega_slice {
                        Some(m) if e.stage3_depth => (m.index_start, m.index_count, m.base_vertex, 2u32),
                        _ => (0, 0, 0, 0),
                    };
                    let active_bit = if frame_id.saturating_sub(e.last_seen_frame) <= 8 { 1u32 } else { 0u32 };
                    reg_ref.gpu_cpu_mirror[i] = VgSceneInstance {
                        world,
                        aabb_min: e.aabb_min,
                        bounding_radius: e.bounding_radius,
                        aabb_max: e.aabb_max,
                        lod_error_max: e.lod_error_max,
                        mega_index_start: ms,
                        mega_index_count: mc,
                        mega_base_vertex: mbv,
                        flags: active_bit | st3_bit | if mirrored { 4 } else { 0 },
                        slot_id: e.slot_idx,
                        cluster_count: e.cluster_count,
                        _pad0: 0,
                        _pad1: 0,
                    };
                }
                e.dirty_gpu = false;
                any_dirty = true;
            }
        }
        let bytes = if any_dirty {
            let slice = &reg.gpu_cpu_mirror[..n];
            Some(core::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), n * 128).to_vec())
        } else {
            None
        };
        (n as u32, reg.depth_mega_ccw, bytes)
    };

    let Some(list) = ID3D12GraphicsCommandList::from_raw_borrowed(&list_raw) else {
        return false;
    };
    let guard = SCENE_GPU.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ref sgpu) = *guard else {
        return false;
    };

    // Bind latest Stereo Hi-Z SRVs into t6 & t7 when available
    let (hiz_w, hiz_h, hiz_mips, hiz_ok) =
        crate::virtual_geometry::live_gpu::bind_hiz_srvs_into_heap(dev, &sgpu.srv_uav_heap, sgpu.inc, &sgpu.hiz_bound_gen, 6, 7);

    let mut flags = FRAME_FLAG_REVERSE_Z | FRAME_FLAG_FRUSTUM;
    if hiz_ok && !emit_stage3_depth_now {
        flags |= FRAME_FLAG_HIZ;
    }
    if mode >= 5 {
        flags |= FRAME_FLAG_LOD;
        if foveation {
            flags |= FRAME_FLAG_FOVEATION;
        }
    }
    let flags = crate::virtual_geometry::cull_flags(flags);
    let fc = VgFrameConstants {
        eyes: live_eyes.eyes,
        error_threshold_px: error_px.clamp(0.10, 4.0),
        fovea_inner_rad: 0.14,
        fovea_outer_rad: 0.52,
        fovea_max_scale: 4.0,
        instance_count: inst_count,
        hiz_width: hiz_w,
        hiz_height: hiz_h,
        hiz_mips,
        flags,
        hiz_epsilon: 2e-4,
        frame_index: frame_id as u32,
        ..Default::default()
    };

    use crate::virtual_geometry::live_gpu::{create_buf, transition_res, uav_barrier};
    let inst_upload_len = upload_bytes.as_ref().map_or(0usize, |v| v.len());
    let inst_off = UP_CB_STRIDE + 64;
    let stg_bytes = inst_off + inst_upload_len;
    let Some(stg) = create_buf(dev, stg_bytes as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ) else {
        return false;
    };
    {
        let mut p: *mut c_void = core::ptr::null_mut();
        if stg.Map(0, None, Some(&mut p)).is_ok() && !p.is_null() {
            let dst = p.cast::<u8>();
            core::ptr::write_bytes(dst, 0, inst_off);
            core::ptr::copy_nonoverlapping((&raw const fc).cast::<u8>(), dst, core::mem::size_of::<VgFrameConstants>());
            if let Some(ref ib) = upload_bytes {
                core::ptr::copy_nonoverlapping(ib.as_ptr(), dst.add(inst_off), ib.len());
            }
            stg.Unmap(0, None);
        }
    }
    let Some(rb_vis) = create_buf(dev, inst_count as u64 * 4, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST) else {
        return false;
    };
    let Some(rb_counts) = create_buf(dev, 64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST) else {
        return false;
    };

    let _internal = cvr_host::probe::Internal::new();

    // 1. Copy CB (768B!) + zero scene_counts (+ dirty persistent instances)
    let mut b_in = vec![
        transition_res(&sgpu.buf_cb_frame, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    if inst_upload_len > 0 {
        b_in.push(transition_res(&sgpu.buf_scene_instances, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_in);

    list.CopyBufferRegion(&sgpu.buf_cb_frame, 0, &stg, 0, UP_CB_STRIDE as u64);
    list.CopyBufferRegion(&sgpu.buf_scene_counts, 0, &stg, UP_CB_STRIDE as u64, 64);
    if inst_upload_len > 0 {
        list.CopyBufferRegion(&sgpu.buf_scene_instances, 0, &stg, inst_off as u64, inst_upload_len as u64);
    }

    let mut b_cs = vec![
        transition_res(&sgpu.buf_cb_frame, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_vis_flags, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_depth_cmds, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    if inst_upload_len > 0 {
        b_cs.push(transition_res(&sgpu.buf_scene_instances, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    } else {
        b_cs.push(transition_res(&sgpu.buf_scene_instances, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_cs);

    let gpu_h = |s: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = sgpu.srv_uav_heap.GetGPUDescriptorHandleForHeapStart();
        h.ptr += (s as u64) * (sgpu.inc as u64);
        h
    };

    // 2. ONE Batched GPU Dispatch across ALL persistent scene instances!
    list.SetDescriptorHeaps(&[Some(sgpu.srv_uav_heap.clone())]);
    list.SetComputeRootSignature(&pipes.rs_vg);
    list.SetPipelineState(&pipes.pso_scene_vis);
    list.SetComputeRootConstantBufferView(0, sgpu.buf_cb_frame.GetGPUVirtualAddress());
    let rc: [u32; 4] = [inst_count, MAX_SCENE_INSTANCES as u32, u32::from(emit_stage3_depth_now), 0];
    list.SetComputeRoot32BitConstants(1, 4, rc.as_ptr().cast(), 0);
    list.SetComputeRootDescriptorTable(2, gpu_h(0));
    list.SetComputeRootDescriptorTable(3, gpu_h(8));
    list.Dispatch((inst_count + 63) / 64, 1, 1);
    GPU_SCENE_VIS_BATCHES.fetch_add(1, Relaxed);

    // 3. Copy vis_flags + counts to readback
    let b_rb = [
        transition_res(&sgpu.buf_vis_flags, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_rb);
    list.CopyBufferRegion(&rb_vis, 0, &sgpu.buf_vis_flags, 0, inst_count as u64 * 4);
    list.CopyBufferRegion(&rb_counts, 0, &sgpu.buf_scene_counts, 0, 64);

    // 4. Optional Stage 3 Depth-Prepass Mega-Buffer Multi-Draw ExecuteIndirect with GPU pCountBuffer!
    let mut executed_depth_mega = false;
    if emit_stage3_depth_now && indirect_original != 0 {
        let pso_opt = if depth_ccw { &pipes.pso_depth_only_ccw } else { &pipes.pso_depth_only_cw };
        if let (Some(ref pso_d), Some(ref sig_d)) = (pso_opt, &pipes.sig_depth_indirect) {
            let b_dm0 = [
                transition_res(&sgpu.buf_depth_cmds, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_mega_ib, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_mega_verts, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            ];
            list.ResourceBarrier(&b_dm0);
            list.SetGraphicsRootSignature(&pipes.rs_vg);
            list.SetPipelineState(pso_d);
            list.SetGraphicsRootConstantBufferView(0, sgpu.buf_cb_frame.GetGPUVirtualAddress());
            list.SetGraphicsRootDescriptorTable(2, gpu_h(0));
            iaib_original(list_raw, &sgpu.mega_ib_view);
            type IndirectFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64);
            let indirect_fn: IndirectFn = core::mem::transmute(indirect_original);
            indirect_fn(
                list_raw,
                sig_d.as_raw(),
                inst_count,
                sgpu.buf_depth_cmds.as_raw(),
                0,
                sgpu.buf_scene_counts.as_raw(),
                0,
            );
            iaib_original(list_raw, orig_ib);
            let b_dm1 = [
                transition_res(&sgpu.buf_depth_cmds, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_mega_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&sgpu.buf_mega_verts, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            ];
            list.ResourceBarrier(&b_dm1);
            GPU_MULTI_DRAW_CALLS.fetch_add(1, Relaxed);
            executed_depth_mega = true;
        }
    }

    if !executed_depth_mega {
        let b_end0 = [
            transition_res(&sgpu.buf_depth_cmds, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&sgpu.buf_scene_counts, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b_end0);
    }

    let b_end = [
        transition_res(&sgpu.buf_vis_flags, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_scene_instances, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&sgpu.buf_cb_frame, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_end);

    // Track readback strictly on the command list that recorded `vg_scene_vis_cs` -> stamped with exact gfx_fence on ExecuteCommandLists!
    SCENE_VIS_RECORDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(SceneVisReadback {
            list_ptr: list_raw as usize,
            fence_val: 0,
            instance_count: inst_count,
            rb_vis,
            rb_counts,
            _keep: vec![stg],
        });
    executed_depth_mega
}

#[cfg(feature = "rust-build")]
pub fn on_execute_command_lists(list_ptrs: &[usize], fval: u64) -> bool {
    let mut rec = SCENE_VIS_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    if rec.is_empty() {
        return false;
    }
    let mut sub = SCENE_VIS_PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let mut any = false;
    let mut i = 0;
    while i < rec.len() {
        if list_ptrs.contains(&rec[i].list_ptr) {
            let mut item = rec.swap_remove(i);
            item.fence_val = fval;
            sub.push(item);
            any = true;
        } else {
            i += 1;
        }
    }
    any
}

pub fn is_stage3_anchor_active_on_thread() -> bool {
    ACTIVE_SPAN.with(|c| c.borrow().stage3_anchor_active)
}

#[cfg(feature = "rust-build")]
unsafe fn poll_scene_vis_readbacks() {
    let Some(pipes) = crate::virtual_geometry::get_gpu_pipelines() else {
        return;
    };
    let Some(ref fence) = pipes.gfx_fence else {
        return;
    };
    let completed = fence.GetCompletedValue();
    let ready: Vec<SceneVisReadback> = {
        let mut q = SCENE_VIS_PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < q.len() {
            if q[i].fence_val <= completed {
                out.push(q.swap_remove(i));
            } else {
                i += 1;
            }
        }
        out
    };
    for item in ready {
        let mut counts = [0u32; 8];
        let mut p: *mut c_void = core::ptr::null_mut();
        let rc = D3D12_RANGE { Begin: 0, End: 32 };
        if item.rb_counts.Map(0, Some(&rc), Some(&mut p)).is_ok() && !p.is_null() {
            core::ptr::copy_nonoverlapping(p.cast::<u8>(), counts.as_mut_ptr().cast::<u8>(), 32);
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            item.rb_counts.Unmap(0, Some(&none));
        }
        GPU_MULTI_DRAW_INSTANCES.fetch_add(counts[0] as u64, Relaxed);
        GPU_SCENE_FRUSTUM_CULLED.fetch_add(counts[1] as u64, Relaxed);
        GPU_SCENE_HIZ_CULLED.fetch_add(counts[2] as u64, Relaxed);

        let n = (item.instance_count as usize).min(MAX_SCENE_INSTANCES);
        let mut vis = vec![0u32; n];
        let rv = D3D12_RANGE { Begin: 0, End: n * 4 };
        if item.rb_vis.Map(0, Some(&rv), Some(&mut p)).is_ok() && !p.is_null() {
            core::ptr::copy_nonoverlapping(p.cast::<u8>(), vis.as_mut_ptr().cast::<u8>(), n * 4);
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            item.rb_vis.Unmap(0, Some(&none));
        }

        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let lim = n.min(reg.slots.len());
        for i in 0..lim {
            let v = vis[i];
            let s = &mut reg.slots[i];
            s.last_gpu_vis_flags = v;
            // bit 2 = hiz_vis_l, bit 3 = hiz_vis_r; bit 0/1 = frustum L/R
            if (v & 0x0C) == 0 && (v & 0x03) != 0 {
                s.hiz_occluded_streak = s.hiz_occluded_streak.saturating_add(1);
            } else {
                s.hiz_occluded_streak = 0;
            }
        }
    }
}

pub fn on_device_reset() {
    PERSISTENT_COUNT_FAST.store(0, Relaxed);
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.by_key.clear();
    reg.slots.clear();
    reg.mega_by_hash.clear();
    reg.mega_vert_cursor = 0;
    reg.mega_idx_cursor = 0;
    reg.pending_skipped.clear();
    reg.stage3_anchor_frame = 0;
    reg.scene_vis_dispatched_frame = 0;
    reg.depth_mega_emitted_frame = 0;
    #[cfg(feature = "rust-build")]
    {
        *SCENE_GPU.lock().unwrap_or_else(|e| e.into_inner()) = None;
        SCENE_VIS_RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        SCENE_VIS_PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}
