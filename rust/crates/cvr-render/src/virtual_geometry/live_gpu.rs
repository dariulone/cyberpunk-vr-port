//! Live In-Game Cyberpunk 2077 2.51 Virtual Geometry GPU Engine (Stages 1–11).
//!
//! Coordinates:
//!   - Bounded async GPU readback of admitted REDengine IB + VB0 buffers (never stalls render thread).
//!   - Dedicated background worker invoking compiled C++20 `vg_core` (`cvr_vg_build_mesh_from_raw`)
//!     to build/load `.cvg` disk caches and upload owned GPU buffers over `D3D12_COMMAND_LIST_TYPE_COPY`.
//!   - Stage 7 async on-disk `.cvg` page streaming via `cvr_vg_read_page_from_disk` + `copy_queue` + `copy_fence`.
//!   - Stage 2 independent dual-checkpoint private replay (`Set A` vs `Set B` + `vg_replay_compare_cs`).
//!   - Stage 3 real owned-IB substitution (`Mode 3`, plus contribution-exclusion control).
//!   - Stages 4–5 live Stereo L/R Hi-Z + Frustum + Cone + unified-IB `ExecuteIndirect(DRAW_INDEXED)`.
//!   - Stages 6–11 live DAG LOD + Streaming + Eye-Tracked Foveation + Mesh Shaders (`DISPATCH_MESH`)
//!     + 64-bit Visibility Buffer (`HW` & `Hybrid SW+HW`).

#![allow(unsafe_op_in_unsafe_fn, unused_imports)]

use crate::virtual_geometry::buffers::{self, BindingCacheKey, MeshAssetRecord};
use crate::virtual_geometry::telemetry::{ReplayGpuResult, VgDrawGpuResult};
use crate::virtual_geometry::types::*;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

#[cfg(feature = "rust-build")]
use cvr_gpu::virtual_geometry::VgGpuPipelines;
#[cfg(feature = "rust-build")]
use windows::core::Interface;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Dxgi::Common::*;

// ============================================================================
// 1. C++20 vg_core FFI bindings (linked via cvr_vg_core in CMakeLists.txt)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CvrVgBuiltMeshView {
    opaque_handle: *mut c_void,
    content_hash: u64,
    from_disk_cache: u32,
    exact_equivalence: u32,
    header_ptr: *const c_void,
    vertices_ptr: *const c_void,
    vertex_count: u32,
    clusters_ptr: *const c_void,
    cluster_count: u32,
    groups_ptr: *const c_void,
    group_count: u32,
    group_deps_ptr: *const c_void,
    group_dep_count: u32,
    bvh_nodes_ptr: *const c_void,
    bvh_node_count: u32,
    bvh_order_ptr: *const c_void,
    bvh_order_count: u32,
    remap_ptr: *const c_void,
    remap_count: u32,
    local_idx_ptr: *const c_void,
    local_idx_count: u32,
    pages_ptr: *const c_void,
    page_count: u32,
    fallback_ib_u32: *const c_void,
    fallback_ib_count: u32,
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    build_ms: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CvrVgPageReadView {
    opaque_handle: *mut c_void,
    page_id: u32,
    crc32: u32,
    byte_size: u32,
    cluster_count: u32,
    cluster_ids: *const u32,
    remap_offsets: *const u32,
    remap_counts: *const u32,
    index_offsets: *const u32,
    index_counts: *const u32,
    remap_data: *const u32,
    remap_total: u32,
    local_index_data: *const u8,
    local_index_total: u32,
}

#[cfg(feature = "rust-build")]
extern "C" {
    fn cvr_vg_build_mesh_from_raw(
        ib_bytes: *const u8,
        ib_byte_len: u32,
        ib_format_bits: u32,
        index_count: u32,
        base_vertex: i32,
        vb0_bytes: *const u8,
        vb0_byte_len: u32,
        vb0_stride: u32,
        pos_dxgi_format: u32,
        pos_byte_offset: u32,
        vs_hash: u64,
        ps_hash: u64,
        cache_dir_utf8: *const c_char,
        enable_dag_lod: u32,
        out_view: *mut CvrVgBuiltMeshView,
    ) -> i32;
    fn cvr_vg_free_built_mesh(opaque_handle: *mut c_void);
    fn cvr_vg_read_page_from_disk(
        cvg_path_utf8: *const c_char,
        page_desc_48b: *const c_void,
        out_view: *mut CvrVgPageReadView,
    ) -> i32;
    fn cvr_vg_free_page_read(opaque_handle: *mut c_void);
}

// ============================================================================
// 2. Render-Target / Depth-Stencil CPU Descriptor -> Resource (targets.rs)
// ============================================================================

#[cfg(feature = "rust-build")]
pub use super::targets::TargetDescriptorInfo;
#[cfg(feature = "rust-build")]
pub(crate) use super::targets::lookup as lookup_target_desc;

/// # Safety
/// The arguments of the device's call.
#[cfg(feature = "rust-build")]
pub unsafe fn note_rtv_created(resource: *mut c_void, format: u32, handle: usize) {
    super::targets::note(resource, format, handle, false);
}
/// # Safety
/// As `note_rtv_created`.
#[cfg(feature = "rust-build")]
pub unsafe fn note_dsv_created(resource: *mut c_void, format: u32, handle: usize) {
    super::targets::note(resource, format, handle, true);
}

pub fn clear_target_descriptors() {
    #[cfg(feature = "rust-build")]
    {
        super::targets::clear();
        CBV_MAP.write().unwrap_or_else(|e| e.into_inner()).clear();
        HEAP_INFO_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub fn clear_rtv_descriptors() {
    #[cfg(feature = "rust-build")]
    {
        super::targets::clear_rtvs();
        CBV_MAP.write().unwrap_or_else(|e| e.into_inner()).clear();
        HEAP_INFO_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(feature = "rust-build")]
static CBV_MAP: LazyLock<std::sync::RwLock<cvr_host::fast::FastMap<usize, (u64, u32)>>> =
    LazyLock::new(|| std::sync::RwLock::new(cvr_host::fast::fast_map()));
#[cfg(feature = "rust-build")]
static HEAP_INFO_CACHE: LazyLock<Mutex<BTreeMap<usize, (usize, u64, u32, u32)>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
#[cfg(feature = "rust-build")]
static CBV_DESC_INC: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Records a CBV descriptor write so Mode 4/5 can read REDengine's VS `b5` (`FrequentVertex`)
/// vertex dequantization scale (`b5[4].xyz`) and offset (`b5[5].xyz`) cleanly without guessing.
#[cfg(feature = "rust-build")]
pub fn note_cbv_created(cpu_handle: usize, buffer_location: u64, size_bytes: u32) {
    if cpu_handle == 0 || buffer_location == 0 || size_bytes < 96 {
        return;
    }
    let mut map = CBV_MAP.write().unwrap_or_else(|e| e.into_inner());
    if map.len() > 1_048_576 {
        map.clear();
    }
    map.insert(cpu_handle, (buffer_location, size_bytes));
}

/// Trims stale CBV descriptor mappings safely at frame Present boundaries (never mid-frame!).
pub fn trim_cbv_map_if_large() {
    #[cfg(feature = "rust-build")]
    {
        let mut map = CBV_MAP.write().unwrap_or_else(|e| e.into_inner());
        if map.len() > 262_144 {
            map.clear();
        }
    }
}

/// Propagates `CBV_MAP` entries across `ID3D12Device::CopyDescriptors` / `CopyDescriptorsSimple` (called from `DepthCapture.cpp`).
#[cfg(feature = "rust-build")]
#[no_mangle]
pub unsafe extern "C" fn cvr_vg_note_cbv_copy(
    device: *mut c_void,
    num_dest_ranges: u32,
    dest_starts: *const usize,
    dest_sizes: *const u32,
    num_src_ranges: u32,
    src_starts: *const usize,
    src_sizes: *const u32,
) {
    if !crate::virtual_geometry::active()
        || cvr_host::probe::internal()
        || device.is_null()
        || num_dest_ranges == 0
        || num_src_ranges == 0
        || dest_starts.is_null()
        || src_starts.is_null()
    {
        return;
    }
    let mut inc = CBV_DESC_INC.load(Relaxed);
    if inc == 0 {
        if let Some(dev) = ID3D12Device::from_raw_borrowed(&device) {
            inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            if inc != 0 {
                CBV_DESC_INC.store(inc, Relaxed);
            }
        }
    }
    if inc == 0 {
        return;
    }
    let mut map = CBV_MAP.write().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() {
        return;
    }
    let (mut di, mut doff) = (0usize, 0usize);
    let (mut si, mut soff) = (0usize, 0usize);
    let dn = num_dest_ranges as usize;
    let sn = num_src_ranges as usize;
    let mut copied = 0usize;
    while di < dn && si < sn && copied < 4096 {
        let dcnt = if dest_sizes.is_null() { 1 } else { *dest_sizes.add(di) as usize };
        let scnt = if src_sizes.is_null() { 1 } else { *src_sizes.add(si) as usize };
        if doff >= dcnt {
            di += 1;
            doff = 0;
            continue;
        }
        if soff >= scnt {
            si += 1;
            soff = 0;
            continue;
        }
        let step = (dcnt - doff).min(scnt - soff);
        let dbase = *dest_starts.add(di);
        let sbase = *src_starts.add(si);
        for k in 0..step {
            let sh = sbase.wrapping_add((soff + k) * inc);
            if let Some(&val) = map.get(&sh) {
                let dh = dbase.wrapping_add((doff + k) * inc);
                map.insert(dh, val);
            }
        }
        doff += step;
        soff += step;
        copied += step;
    }
}

#[cfg(feature = "rust-build")]
unsafe fn lookup_b5_quant(
    dev: &ID3D12Device,
    bound_heaps: [usize; 2],
    table1_gpu: u64,
) -> Option<([f32; 3], [f32; 3])> {
    if table1_gpu == 0 {
        return None;
    }
    for cbv_heap_raw in bound_heaps {
        if cbv_heap_raw == 0 {
            continue;
        }
        let heap_info: Option<(usize, u64, u32, u32)> = {
            let mut cache = HEAP_INFO_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&v) = cache.get(&cbv_heap_raw) {
                (v.2 != 0).then_some(v)
            } else {
                let raw = cbv_heap_raw as *mut c_void;
                let Some(heap) = ID3D12DescriptorHeap::from_raw_borrowed(&raw) else {
                    continue;
                };
                let desc = heap.GetDesc();
                let val = if desc.Type == D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
                    && (desc.Flags.0 & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE.0) != 0
                {
                    let cs = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                    let gs = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                    let stride = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                    (cs, gs, stride, desc.NumDescriptors)
                } else {
                    (0, 0, 0, 0)
                };
                if cache.len() > 128 {
                    cache.clear();
                }
                cache.insert(cbv_heap_raw, val);
                (val.2 != 0).then_some(val)
            }
        };
        let Some((cpu_start, gpu_start, inc, num_desc)) = heap_info else {
            continue;
        };
        if table1_gpu < gpu_start {
            continue;
        }
        let delta = table1_gpu - gpu_start;
        if delta % (inc as u64) != 0 {
            continue;
        }
        let slot_b5 = (delta / (inc as u64)) + 1; // root parameter 1 = VS b4..b7 -> offset +1 is b5 (FrequentVertex)!
        if slot_b5 >= num_desc as u64 {
            continue;
        }
        let cpu_b5 = cpu_start + (slot_b5 as usize) * (inc as usize);
        let Some((va, sz)) = CBV_MAP.read().unwrap_or_else(|e| e.into_inner()).get(&cpu_b5).copied() else {
            continue;
        };
        if va == 0 || sz < 96 {
            continue;
        }
        let mut raw_bytes = [0u8; 96]; // float4[6]: [4]=quantScale, [5]=quantOffset
        if !buffers::read_engine_upload_bytes(va, &mut raw_bytes) {
            continue;
        }
        let rf = |i: usize| f32::from_le_bytes(raw_bytes[i * 4..i * 4 + 4].try_into().unwrap());
        let scale = [rf(16), rf(17), rf(18)];
        let offset = [rf(20), rf(21), rf(22)];
        if scale.iter().all(|v| v.is_finite() && v.abs() > 1e-6 && v.abs() < 1e6)
            && offset.iter().all(|v| v.is_finite() && v.abs() < 1e6)
        {
            return Some((scale, offset));
        }
    }
    None
}

// ============================================================================
// 3. Fenced GPU Sync, Readback Slots, Background C++20 Builder & Stage 7 Streamer
// ============================================================================

pub static NEXT_GFX_FENCE: AtomicU64 = AtomicU64::new(1);
pub static NEXT_COPY_FENCE: AtomicU64 = AtomicU64::new(1);
static CAPTURES_THIS_FRAME: AtomicU32 = AtomicU32::new(0);
static REPLAYS_THIS_FRAME: AtomicU32 = AtomicU32::new(0);
static REPLAY_PINNED_VISIBLE_HASH: AtomicU64 = AtomicU64::new(0);
static REPLAY_REJECTED_HASHES: LazyLock<Mutex<cvr_host::fast::FastMap<u64, ()>>> =
    LazyLock::new(|| Mutex::new(cvr_host::fast::fast_map()));
static VIS_LIST_OWNER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static VIS_DRAWS_THIS_FRAME: AtomicU32 = AtomicU32::new(0);
static MS_LIST_OWNER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static MS_DRAWS_THIS_FRAME: AtomicU32 = AtomicU32::new(0);
static LAST_HIZ_FRAME: AtomicU64 = AtomicU64::new(0);
static HIZ_GEN: AtomicU64 = AtomicU64::new(0);
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);

pub fn begin_new_frame_budgets() {
    CAPTURES_THIS_FRAME.store(0, Relaxed);
    let prev_replays = REPLAYS_THIS_FRAME.swap(0, AcqRel);
    if prev_replays == 0 && crate::virtual_geometry::frame_mode() == 2 {
        REPLAY_PINNED_VISIBLE_HASH.store(0, Release);
    REPLAY_REJECTED_HASHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    VIS_LIST_OWNER.store(0, Release);
    VIS_DRAWS_THIS_FRAME.store(0, Relaxed);
    MS_LIST_OWNER.store(0, Release);
    MS_DRAWS_THIS_FRAME.store(0, Relaxed);
}

pub fn vg_cache_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        ) as usize
    };
    if len > 0 && len < buf.len() {
        let exe = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if let Some(root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let p = root.join("cyberpunkvrport").join("cache").join("vg");
            let _ = std::fs::create_dir_all(&p);
            return p;
        }
    }
    let p = PathBuf::from("vg_cache");
    let _ = std::fs::create_dir_all(&p);
    p
}

#[cfg(feature = "rust-build")]
struct PendingColdReadback {
    bkey: BindingCacheKey,
    frame_id: u64,
    list_ptr: usize,
    fence_val: u64,
    ib_format_bits: u32,
    index_count: u32,
    base_vertex: i32,
    vb0_stride: u32,
    pos_dxgi_format: u32,
    pos_byte_offset: u32,
    vs_hash: u64,
    ps_hash: u64,
    ib_bytes: u32,
    vb0_bytes: u32,
    rb_ib: ID3D12Resource,
    rb_vb0: ID3D12Resource,
    _keep_src_ib: ID3D12Resource,
    _keep_src_vb0: ID3D12Resource,
    streaming_mode: bool,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for PendingColdReadback {}

#[cfg(feature = "rust-build")]
struct CompletedReadbackWork {
    bkey: BindingCacheKey,
    frame_id: u64,
    ib_format_bits: u32,
    index_count: u32,
    base_vertex: i32,
    vb0_stride: u32,
    pos_dxgi_format: u32,
    pos_byte_offset: u32,
    vs_hash: u64,
    ps_hash: u64,
    ib_data: Vec<u8>,
    vb0_data: Vec<u8>,
    streaming_mode: bool,
}

#[cfg(feature = "rust-build")]
struct PageStreamJob {
    mesh: Arc<MeshAssetRecord>,
    page_ids: Vec<u32>,
}

#[cfg(feature = "rust-build")]
static COLD_RECORDED: LazyLock<Mutex<Vec<PendingColdReadback>>> = LazyLock::new(|| Mutex::new(Vec::new()));
#[cfg(feature = "rust-build")]
static COLD_SUBMITTED: LazyLock<Mutex<Vec<PendingColdReadback>>> = LazyLock::new(|| Mutex::new(Vec::new()));
#[cfg(feature = "rust-build")]
static BUILD_QUEUE: LazyLock<Mutex<std::collections::VecDeque<CompletedReadbackWork>>> =
    LazyLock::new(|| Mutex::new(std::collections::VecDeque::new()));
#[cfg(feature = "rust-build")]
static PAGE_STREAM_QUEUE: LazyLock<Mutex<std::collections::VecDeque<PageStreamJob>>> =
    LazyLock::new(|| Mutex::new(std::collections::VecDeque::new()));

// Reusable bounded Mode 2 replay scratch pool (max 3 sets -> prevents D3D12MA OOM on 4K stereo targets!)
#[cfg(feature = "rust-build")]
struct ReplayScratchSet {
    w: u32,
    h: u32,
    d_fmt: DXGI_FORMAT,
    d_res_fmt: DXGI_FORMAT,
    mrt_fmts: Vec<(DXGI_FORMAT, DXGI_FORMAT)>, // (res_fmt, view_fmt)
    d_pre: ID3D12Resource,
    d_a: ID3D12Resource,
    d_b: ID3D12Resource,
    c_pre0: Option<ID3D12Resource>, // ONLY MRT0 needs PreDraw snapshot (MRT1..3 aren't compared vs PreDraw!)
    c_a: Vec<ID3D12Resource>,
    c_b: Vec<ID3D12Resource>,
    dsv_heap: ID3D12DescriptorHeap,
    rtv_heap: Option<ID3D12DescriptorHeap>,
    cmp_heap: ID3D12DescriptorHeap,
    uav_out: ID3D12Resource,
    zero_stg: ID3D12Resource,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for ReplayScratchSet {}

#[cfg(feature = "rust-build")]
static REPLAY_FREE_POOL: LazyLock<Mutex<Vec<ReplayScratchSet>>> = LazyLock::new(|| Mutex::new(Vec::new()));
#[cfg(feature = "rust-build")]
static REPLAY_ALLOCATED: AtomicU32 = AtomicU32::new(0);

/// Immediately frees Mode 2 private replay scratch textures when switching away from Mode 2 (reclaims 100% VRAM!).
pub fn release_replay_pool() {
    #[cfg(feature = "rust-build")]
    {
        let mut pool = REPLAY_FREE_POOL.lock().unwrap_or_else(|e| e.into_inner());
        let dropped = pool.len() as u32;
        if dropped > 0 {
            pool.clear();
            let _ = REPLAY_ALLOCATED.fetch_update(AcqRel, Acquire, |v| Some(v.saturating_sub(dropped)));
        }
    }
}

// Fenced small stats readback slots for Mode 2 replay (32B) and Mode 4/5 GPU draw counters (128B)
#[cfg(feature = "rust-build")]
struct ReplayReadbackSlot {
    mesh_hash: u64,
    pin_key: u64,
    rb_buf: ID3D12Resource,
    scratch: ReplayScratchSet,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for ReplayReadbackSlot {}

/// D3D12 256-byte-aligned constant-buffer stride for `VgFrameConstants` (640B -> 768B!).
const MAX_MULTI_INSTS: usize = 32;
const INSTS_OFFSET: usize = 512;
const CB_FRAME_STRIDE: usize = 768;
const _: () = assert!(core::mem::size_of::<VgFrameConstants>() <= CB_FRAME_STRIDE && CB_FRAME_STRIDE % 256 == 0);
const CB_SLOTS_OFFSET: usize = INSTS_OFFSET + MAX_MULTI_INSTS * core::mem::size_of::<VgInstance>(); // 512 + 7168 = 7680
const _: () = assert!(CB_SLOTS_OFFSET % 256 == 0);
const ZERO_TAIL_OFFSET: usize = CB_SLOTS_OFFSET + 8 * CB_FRAME_STRIDE; // 13824
const DRAW_RING_SLOTS: usize = 2048;
const DRAW_RING_UP_STRIDE: usize = 24576; // 48 MiB upload ring -> ZERO CreateCommittedResource per draw!
const DRAW_RING_RB_STRIDE: usize = 512;   // 1 MiB readback ring ([0..128) counters, [128..384) page_reqs)

#[cfg(feature = "rust-build")]
struct DrawScratchRing {
    up_buf: ID3D12Resource,
    up_ptr: *mut u8,
    rb_buf: ID3D12Resource,
    rb_ptr: *const u8,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for DrawScratchRing {}
#[cfg(feature = "rust-build")]
unsafe impl Sync for DrawScratchRing {}

#[cfg(feature = "rust-build")]
static DRAW_RING: LazyLock<Mutex<Option<Arc<DrawScratchRing>>>> = LazyLock::new(|| Mutex::new(None));
#[cfg(feature = "rust-build")]
static DRAW_RING_CURSOR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "rust-build")]
unsafe fn get_or_create_draw_ring(dev: &ID3D12Device) -> Option<Arc<DrawScratchRing>> {
    let mut g = DRAW_RING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref r) = *g {
        return Some(r.clone());
    }
    let up_buf = create_buf(
        dev,
        (DRAW_RING_SLOTS * DRAW_RING_UP_STRIDE) as u64,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    )?;
    let rb_buf = create_buf(
        dev,
        (DRAW_RING_SLOTS * DRAW_RING_RB_STRIDE) as u64,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let mut up_p: *mut c_void = core::ptr::null_mut();
    let mut rb_p: *mut c_void = core::ptr::null_mut();
    let zero_rng = D3D12_RANGE { Begin: 0, End: 0 };
    if up_buf.Map(0, Some(&zero_rng), Some(&mut up_p)).is_err() || up_p.is_null() {
        return None;
    }
    if rb_buf.Map(0, None, Some(&mut rb_p)).is_err() || rb_p.is_null() {
        up_buf.Unmap(0, Some(&zero_rng));
        return None;
    }
    let ring = Arc::new(DrawScratchRing {
        up_buf,
        up_ptr: up_p.cast::<u8>(),
        rb_buf,
        rb_ptr: rb_p.cast::<u8>(),
    });
    *g = Some(ring.clone());
    Some(ring)
}

#[cfg(feature = "rust-build")]
struct VgStatsReadbackSlot {
    mesh: Arc<MeshAssetRecord>,
    backend: i32,
    instance_count: u32,
    did_mesh_dispatch: bool,
    did_vis_pass: bool,
    has_page_reqs: bool,
    upstream_slot_idx: Option<u32>,
    global_rb: Option<(Arc<crate::virtual_geometry::global_scene::GlobalPoolGpu>, usize, u32)>,
    rb_ring: Option<(Arc<DrawScratchRing>, usize)>,
    rb_counters_fallback: Option<ID3D12Resource>,
    _keep: Vec<ID3D12Resource>,
    _keep_heaps: Vec<ID3D12DescriptorHeap>,
}

/// Cached per-mesh `(quantScale, quantOffset)` from REDengine `b5` (`FrequentVertex`) so Stage 3
/// DepthPrepass draws immediately decode their exact meter-space transform without falling back to stock!
/// Single shared shader-visible CBV/SRV/UAV heap (65,536 descriptors = 1,024 meshes x 64 slots)
/// eliminating ~1,800/frame D3D12 `SetDescriptorHeaps` CPU+GPU pipeline flushes!
#[cfg(feature = "rust-build")]
struct GlobalMeshHeap {
    heap: ID3D12DescriptorHeap,
    next_mesh_slot: u32,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for GlobalMeshHeap {}

#[cfg(feature = "rust-build")]
const GLOBAL_HEAP_MAX_MESHES: u32 = 1024;
#[cfg(feature = "rust-build")]
static VG_GLOBAL_HEAP: LazyLock<Mutex<Option<GlobalMeshHeap>>> = LazyLock::new(|| Mutex::new(None));

#[cfg(feature = "rust-build")]
unsafe fn alloc_mesh_heap_slice(dev: &ID3D12Device) -> Option<(ID3D12DescriptorHeap, u32)> {
    let mut g = VG_GLOBAL_HEAP.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let hd = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: GLOBAL_HEAP_MAX_MESHES * 64,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        if let Ok(heap) = dev.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&hd) {
            *g = Some(GlobalMeshHeap { heap, next_mesh_slot: 0 });
        }
    }
    if let Some(ref mut gh) = *g {
        if gh.next_mesh_slot < GLOBAL_HEAP_MAX_MESHES {
            let base = gh.next_mesh_slot * 64;
            gh.next_mesh_slot += 1;
            return Some((gh.heap.clone(), base));
        }
    }
    drop(g);
    let hd = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 64,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    let h: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&hd).ok()?;
    Some((h, 0))
}

#[cfg(feature = "rust-build")]
static MESH_QUANT_CACHE: LazyLock<Mutex<cvr_host::fast::FastMap<(u64, u64, u32, u32, i32), ([f32; 3], [f32; 3])>>> =
    LazyLock::new(|| Mutex::new(cvr_host::fast::fast_map()));

#[cfg(feature = "rust-build")]
struct PrebatchedDraw {
    mesh_hash: u64,
    raw_xform_48b: [u8; 48],
    start_instance: u32,
    slot_id: u32,
    mesh: Arc<MeshAssetRecord>,
}

#[cfg(feature = "rust-build")]
#[derive(Default)]
struct SpanPrebatchState {
    list_raw: usize,
    items: Vec<PrebatchedDraw>,
    consumed: Vec<Arc<MeshAssetRecord>>,
}

#[cfg(feature = "rust-build")]
thread_local! {
    static SPAN_PREBATCH: core::cell::RefCell<SpanPrebatchState> = core::cell::RefCell::new(SpanPrebatchState::default());
}

/// Transitions ALL pre-batched mesh buffers (`consumed` + any unconsumed `items`) back to `COMMON` in ONE barrier batch
/// right before `RenderPackets` returns!
#[cfg(feature = "rust-build")]
pub unsafe fn flush_span_prebatch_leftovers() {
    SPAN_PREBATCH.with(|c| {
        let mut st = c.borrow_mut();
        if st.items.is_empty() && st.consumed.is_empty() {
            st.list_raw = 0;
            return;
        }
        let lr = st.list_raw as *mut c_void;
        let items = core::mem::take(&mut st.items);
        let consumed = core::mem::take(&mut st.consumed);
        st.list_raw = 0;
        if lr.is_null() {
            return;
        }
        let Some(list) = ID3D12GraphicsCommandList::from_raw_borrowed(&lr) else {
            return;
        };
        let mut bars = Vec::with_capacity((items.len() + consumed.len()) * 2);
        if !items.is_empty() {
            let mut vs = VG_STATS_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            for it in &items {
                vs.remove(&it.slot_id);
                if let Some(ref gpu) = it.mesh.gpu {
                    bars.push(transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
                    bars.push(transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
                }
            }
        }
        for mesh in &consumed {
            if let Some(ref gpu) = mesh.gpu {
                bars.push(transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
                bars.push(transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
            }
        }
        if !bars.is_empty() {
            let _internal = cvr_host::probe::Internal::new();
            list.ResourceBarrier(&bars);
        }
    });
}
#[cfg(feature = "rust-build")]
unsafe impl Send for VgStatsReadbackSlot {}

#[cfg(feature = "rust-build")]
static NEXT_SLOT_ID: AtomicU32 = AtomicU32::new(1);
#[cfg(feature = "rust-build")]
static REPLAY_SLOTS: LazyLock<Mutex<BTreeMap<u32, ReplayReadbackSlot>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));
#[cfg(feature = "rust-build")]
static VG_STATS_SLOTS: LazyLock<Mutex<BTreeMap<u32, VgStatsReadbackSlot>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

// Shared Stereo Hi-Z Pyramid + Visibility Buffer Scratch (resized dynamically to match live render target!)
#[cfg(feature = "rust-build")]
struct SharedStereoGpuState {
    eye_w: u32,
    eye_h: u32,
    hiz_mips: u16,
    hiz_l: ID3D12Resource,
    hiz_r: ID3D12Resource,
    hiz_heap: ID3D12DescriptorHeap,
    hiz_inc: u32,
    // Stage 10/11 shared 64-bit Visibility Buffer scratch + material resolve UAVs (kept compact <= 256x256 or eye res)
    vis_w: u32,
    vis_h: u32,
    buf_vis_l: ID3D12Resource,
    buf_vis_r: ID3D12Resource,
    buf_sw_stats: ID3D12Resource,
    buf_mat_counts: ID3D12Resource,
    buf_mat_pixels: ID3D12Resource,
    buf_mat_disp: ID3D12Resource,
    tex_vis_mrt0: ID3D12Resource,
    tex_vis_mrt1: ID3D12Resource,
    tex_vis_mrt2: ID3D12Resource,
    tex_vis_mrt3: ID3D12Resource,
    tex_vis_depth: ID3D12Resource,
    /// Stage 9 offscreen stereo 4-RTV + D32_S8X24 target set (2*vis_w x vis_h) for `pso_mesh` G-buffer validation.
    ms_rt0: ID3D12Resource,
    ms_rt1: ID3D12Resource,
    ms_rt2: ID3D12Resource,
    ms_rt3: ID3D12Resource,
    ms_dsv_tex: ID3D12Resource,
    ms_rtv_heap: ID3D12DescriptorHeap,
    ms_dsv_heap: ID3D12DescriptorHeap,
    ms_rtv_inc: u32,
    /// Non-shader-visible CPU heap holding UAV descriptors for ClearUnorderedAccessViewUint!
    vis_cpu_heap: ID3D12DescriptorHeap,
    vis_inc: u32,
    hiz_valid: bool,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for SharedStereoGpuState {}

#[cfg(feature = "rust-build")]
static SHARED_STEREO: LazyLock<Mutex<Option<SharedStereoGpuState>>> = LazyLock::new(|| Mutex::new(None));
/// Retired SharedStereoGpuState sets kept alive until device reset so in-flight GPU lists NEVER dangle!
#[cfg(feature = "rust-build")]
static SHARED_STEREO_RETIRED: LazyLock<Mutex<Vec<SharedStereoGpuState>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static HIZ_READY_FAST: AtomicBool = AtomicBool::new(false);
static HIZ_DIMS_FAST: AtomicU64 = AtomicU64::new(0); // (eye_w << 32) | (eye_h << 16) | mips

#[cfg(feature = "rust-build")]
pub(crate) fn transition_res(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
    sub: u32,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { core::mem::transmute_copy(res) },
                Subresource: sub,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

#[cfg(feature = "rust-build")]
pub(crate) fn uav_barrier(res: Option<&ID3D12Resource>) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: core::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: match res {
                    Some(r) => unsafe { core::mem::transmute_copy(r) },
                    None => core::mem::ManuallyDrop::new(None),
                },
            }),
        },
    }
}

#[cfg(feature = "rust-build")]
pub(crate) unsafe fn create_buf(
    device: &ID3D12Device,
    bytes: u64,
    heap_type: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    init_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let hp = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let rd = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: ((bytes.max(256) + 255) & !255),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    // D3D12 spec: DEFAULT-heap buffers always start in COMMON (zero Warning 1328).
    let st = if heap_type == D3D12_HEAP_TYPE_DEFAULT {
        D3D12_RESOURCE_STATE_COMMON
    } else {
        init_state
    };
    let mut out: Option<ID3D12Resource> = None;
    device
        .CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, st, None, &mut out)
        .ok()?;
    out
}

#[cfg(feature = "rust-build")]
unsafe fn create_tex2d(
    device: &ID3D12Device,
    w: u32,
    h: u32,
    mips: u16,
    fmt: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    init_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let hp = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let rd = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w as u64,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: mips,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    device
        .CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, init_state, None, &mut out)
        .ok()?;
    out
}

#[cfg(feature = "rust-build")]
pub(crate) unsafe fn upload_copy_queue_sync(
    device: &ID3D12Device,
    copy_queue: &ID3D12CommandQueue,
    copy_fence: &ID3D12Fence,
    copies: &[(&ID3D12Resource, u64, &[u8])],
) -> bool {
    if copies.is_empty() {
        return true;
    }
    let _internal = cvr_host::probe::Internal::new();
    let Ok(alloc) = device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_COPY) else {
        return false;
    };
    let Ok(list) = device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
        0,
        D3D12_COMMAND_LIST_TYPE_COPY,
        &alloc,
        None::<&ID3D12PipelineState>,
    ) else {
        return false;
    };
    let mut stagings: Vec<ID3D12Resource> = Vec::with_capacity(copies.len());
    for &(dst, dst_off, bytes) in copies {
        if bytes.is_empty() {
            continue;
        }
        let Some(stg) = create_buf(
            device,
            bytes.len() as u64,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        ) else {
            return false;
        };
        let mut mapped: *mut c_void = core::ptr::null_mut();
        if stg.Map(0, None, Some(&mut mapped)).is_err() || mapped.is_null() {
            return false;
        }
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
        stg.Unmap(0, None);
        list.CopyBufferRegion(dst, dst_off, &stg, 0, bytes.len() as u64);
        stagings.push(stg);
    }
    if list.Close().is_err() {
        return false;
    }
    let cl: ID3D12CommandList = match list.cast() {
        Ok(c) => c,
        Err(_) => return false,
    };
    copy_queue.ExecuteCommandLists(&[Some(cl)]);
    let fval = NEXT_COPY_FENCE.fetch_add(1, AcqRel);
    if copy_queue.Signal(copy_fence, fval).is_err() {
        return false;
    }
    // Wait on dedicated background worker thread (NEVER on render thread!)
    while copy_fence.GetCompletedValue() < fval {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    drop(stagings);
    true
}

#[cfg(feature = "rust-build")]
fn ensure_worker_thread() {
    if WORKER_STARTED.swap(true, AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("cvr-vg-worker".into())
        .spawn(|| worker_loop());
}

#[cfg(feature = "rust-build")]
fn worker_loop() {
    let cache_dir = vg_cache_dir();
    let cache_cstr = std::ffi::CString::new(cache_dir.to_string_lossy().as_bytes()).unwrap_or_default();

    loop {
        // 1. Prioritize Stage 7 on-disk page streaming requests!
        let maybe_page = PAGE_STREAM_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        if let Some(job) = maybe_page {
            process_page_stream_job(job);
            continue;
        }

        // 2. Build cold meshes via compiled C++20 vg_core + async Copy Queue upload!
        let maybe_work = BUILD_QUEUE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        if let Some(work) = maybe_work {
            process_cold_build_job(work, &cache_cstr, &cache_dir);
            continue;
        }

        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

#[cfg(feature = "rust-build")]
fn process_page_stream_job(job: PageStreamJob) {
    let Some(pipes) = crate::virtual_geometry::get_gpu_pipelines() else {
        return;
    };
    let (Some(cq), Some(cf)) = (&pipes.copy_queue, &pipes.copy_fence) else {
        return;
    };
    let raw_dev = crate::device_creation::game_objects::game_device();
    if raw_dev.is_null() {
        return;
    }
    let Some(dev) = (unsafe { ID3D12Device::from_raw_borrowed(&raw_dev) }) else {
        return;
    };
    let Some(ref gpu) = job.mesh.gpu else {
        return;
    };
    let Ok(path_c) = std::ffi::CString::new(job.mesh.cvg_path.as_str()) else {
        return;
    };

    for pid in job.page_ids {
        let pid_u = pid as usize;
        if pid_u >= job.mesh.pages.len() {
            continue;
        }
        {
            let res = gpu.page_res_cpu.lock().unwrap_or_else(|e| e.into_inner());
            if res.get(pid_u).copied().unwrap_or(1) != 0 {
                continue;
            }
        }
        let desc = job.mesh.pages[pid_u];
        let mut pv = CvrVgPageReadView::default();
        let ok = unsafe {
            cvr_vg_read_page_from_disk(
                path_c.as_ptr(),
                (&raw const desc).cast(),
                &mut pv,
            )
        };
        if ok == 0 || pv.opaque_handle.is_null() {
            continue;
        }
        // Upload verified on-disk cluster remap & local_index slices via real Copy Queue!
        unsafe {
            let cl_cnt = pv.cluster_count as usize;
            let r_offs = core::slice::from_raw_parts(pv.remap_offsets, cl_cnt);
            let r_cnts = core::slice::from_raw_parts(pv.remap_counts, cl_cnt);
            let i_offs = core::slice::from_raw_parts(pv.index_offsets, cl_cnt);
            let i_cnts = core::slice::from_raw_parts(pv.index_counts, cl_cnt);
            let r_data = core::slice::from_raw_parts(pv.remap_data, pv.remap_total as usize);
            let i_data = core::slice::from_raw_parts(pv.local_index_data, pv.local_index_total as usize);

            let mut copies: Vec<(&ID3D12Resource, u64, &[u8])> = Vec::with_capacity(cl_cnt * 2 + 1);
            let mut r_cur = 0usize;
            let mut i_cur = 0usize;
            for c in 0..cl_cnt {
                let rc = r_cnts[c] as usize;
                let ic = i_cnts[c] as usize;
                if rc > 0 && r_cur + rc <= r_data.len() {
                    let b = core::slice::from_raw_parts(r_data.as_ptr().add(r_cur).cast::<u8>(), rc * 4);
                    copies.push((&gpu.buf_remap, r_offs[c] as u64 * 4, b));
                    r_cur += rc;
                }
                if ic > 0 && i_cur + ic <= i_data.len() {
                    let b = &i_data[i_cur..i_cur + ic];
                    copies.push((&gpu.buf_local_idx, i_offs[c] as u64, b));
                    i_cur += ic;
                }
            }
            if upload_copy_queue_sync(dev, cq, cf, &copies) {
                // ONLY AFTER Copy Queue fence completed: publish page residency bit!
                let mut res = gpu.page_res_cpu.lock().unwrap_or_else(|e| e.into_inner());
                if pid_u < res.len() {
                    res[pid_u] = 1;
                    let table_bytes = core::slice::from_raw_parts(res.as_ptr().cast::<u8>(), res.len() * 4);
                    let _ = upload_copy_queue_sync(dev, cq, cf, &[(&gpu.buf_page_res, 0, table_bytes)]);
                    if res.iter().all(|&x| x != 0) {
                        gpu.all_pages_resident.store(true, Release);
                    }
                    crate::virtual_geometry::diagnostics::bump_pages_uploaded();
                }
            }
            cvr_vg_free_page_read(pv.opaque_handle);
        }
    }
}

#[cfg(feature = "rust-build")]
fn process_cold_build_job(work: CompletedReadbackWork, cache_cstr: &std::ffi::CString, cache_dir: &std::path::Path) {
    let mut view = CvrVgBuiltMeshView::default();
    let ok = unsafe {
        cvr_vg_build_mesh_from_raw(
            work.ib_data.as_ptr(),
            work.ib_data.len() as u32,
            work.ib_format_bits,
            work.index_count,
            work.base_vertex,
            work.vb0_data.as_ptr(),
            work.vb0_data.len() as u32,
            work.vb0_stride,
            work.pos_dxgi_format,
            work.pos_byte_offset,
            work.vs_hash,
            work.ps_hash,
            cache_cstr.as_ptr(),
            1, // enable_dag_lod
            &mut view,
        )
    };
    if ok == 0 || view.opaque_handle.is_null() || view.exact_equivalence == 0 {
        buffers::finish_cold_capture_failed(&work.bkey);
        return;
    }

    let built_ok = !crate::virtual_geometry::unpublished() && unsafe { upload_and_publish_built_mesh(&work, &view, cache_dir).is_some() };
    unsafe { cvr_vg_free_built_mesh(view.opaque_handle) };
    if !built_ok {
        buffers::finish_cold_capture_failed(&work.bkey);
    }
}

#[cfg(feature = "rust-build")]
unsafe fn upload_and_publish_built_mesh(
    work: &CompletedReadbackWork,
    view: &CvrVgBuiltMeshView,
    cache_dir: &std::path::Path,
) -> Option<()> {
    let pipes = crate::virtual_geometry::get_gpu_pipelines()?;
    let (Some(cq), Some(cf)) = (&pipes.copy_queue, &pipes.copy_fence) else {
        return None;
    };
    let raw_dev = crate::device_creation::game_objects::game_device();
    if raw_dev.is_null() {
        return None;
    }
    let dev = ID3D12Device::from_raw_borrowed(&raw_dev)?;

    let hdr = *(view.header_ptr as *const CvgFileHeader);
    let pages = if view.page_count > 0 && !view.pages_ptr.is_null() {
        core::slice::from_raw_parts(view.pages_ptr as *const CvgPageDesc, view.page_count as usize).to_vec()
    } else {
        Vec::new()
    };

    let verts_bytes = core::slice::from_raw_parts(view.vertices_ptr as *const u8, view.vertex_count as usize * core::mem::size_of::<VgVertex>());
    let clusters_slice = core::slice::from_raw_parts(view.clusters_ptr as *const VgCluster, view.cluster_count as usize);
    let clusters_bytes = core::slice::from_raw_parts(view.clusters_ptr as *const u8, view.cluster_count as usize * core::mem::size_of::<VgCluster>());
    let groups_bytes = if view.group_count > 0 {
        core::slice::from_raw_parts(view.groups_ptr as *const u8, view.group_count as usize * core::mem::size_of::<VgGroup>())
    } else {
        &[0u8; 64]
    };
    let deps_bytes = if view.group_dep_count > 0 {
        core::slice::from_raw_parts(view.group_deps_ptr as *const u8, view.group_dep_count as usize * 4)
    } else {
        &[0u8; 4]
    };
    let bvh_bytes = if view.bvh_node_count > 0 {
        core::slice::from_raw_parts(view.bvh_nodes_ptr as *const u8, view.bvh_node_count as usize * core::mem::size_of::<VgBvhNode>())
    } else {
        &[0u8; 64]
    };
    let bvh_ord_bytes = if view.bvh_order_count > 0 {
        core::slice::from_raw_parts(view.bvh_order_ptr as *const u8, view.bvh_order_count as usize * 4)
    } else {
        &[0u8; 4]
    };
    let remap_all = core::slice::from_raw_parts(view.remap_ptr as *const u32, view.remap_count as usize);
    let lidx_all = core::slice::from_raw_parts(view.local_idx_ptr as *const u8, view.local_idx_count as usize);
    let fb_u32_bytes = core::slice::from_raw_parts(view.fallback_ib_u32 as *const u8, view.fallback_ib_count as usize * 4);

    // Stage 7 real streaming: when streaming_mode && pages.len() > root_page_count,
    // keep non-root cluster remap/local_idx ZEROED on GPU until requested and read from disk!
    let root_pages = hdr.root_page_count.max(1);
    let partial_stream = work.streaming_mode && pages.len() > root_pages as usize;
    let mut page_res_init = vec![if partial_stream { 0u32 } else { 1u32 }; pages.len().max(1)];
    for i in 0..(root_pages as usize).min(page_res_init.len()) {
        page_res_init[i] = 1;
    }
    let mut remap_init_vec;
    let mut lidx_init_vec;
    let (remap_upload, lidx_upload): (&[u8], &[u8]) = if partial_stream {
        remap_init_vec = vec![0u32; remap_all.len().max(1)];
        lidx_init_vec = vec![0u8; lidx_all.len().max(1)];
        for cl in clusters_slice {
            if (cl.flags & CLUSTER_FLAG_IS_ROOT) != 0 {
                let vo = cl.vertex_offset as usize;
                let vc = cl.vertex_count as usize;
                let io = cl.index_offset as usize;
                let ic = (cl.triangle_count * 3) as usize;
                if vo + vc <= remap_all.len() {
                    remap_init_vec[vo..vo + vc].copy_from_slice(&remap_all[vo..vo + vc]);
                }
                if io + ic <= lidx_all.len() {
                    lidx_init_vec[io..io + ic].copy_from_slice(&lidx_all[io..io + ic]);
                }
            }
        }
        (
            core::slice::from_raw_parts(remap_init_vec.as_ptr().cast::<u8>(), remap_init_vec.len() * 4),
            &lidx_init_vec,
        )
    } else {
        (
            core::slice::from_raw_parts(remap_all.as_ptr().cast::<u8>(), remap_all.len() * 4),
            lidx_all,
        )
    };

    let orig_idx_cnt = view.fallback_ib_count;
    let unified_total = orig_idx_cnt * 2 + 256;
    let max_vis = view.cluster_count.max(1) + 16;

    // Create owned D3D12 GPU buffers (ALL default-heap created in COMMON -> 0 Warning 1328!)
    let exact_ib = create_buf(dev, work.ib_data.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let unified_ib = create_buf(dev, unified_total as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_verts = create_buf(dev, verts_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_clusters = create_buf(dev, clusters_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_groups = create_buf(dev, groups_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_group_deps = create_buf(dev, deps_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_bvh_nodes = create_buf(dev, bvh_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_bvh_order = create_buf(dev, bvh_ord_bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_remap = create_buf(dev, remap_upload.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_local_idx = create_buf(dev, lidx_upload.len() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_page_res = create_buf(dev, (page_res_init.len() * 4) as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_instances = create_buf(dev, (MAX_MULTI_INSTS * core::mem::size_of::<VgInstance>()) as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_cb_frame = create_buf(dev, (8 * CB_FRAME_STRIDE) as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;

    let buf_group_refined = create_buf(dev, view.group_count.max(1) as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_page_reqs = create_buf(dev, 64 * core::mem::size_of::<VgPageRequest>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_page_req_cnt = create_buf(dev, 64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_page_dedup = create_buf(dev, page_res_init.len() as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_vis_clusters = create_buf(dev, max_vis as u64 * core::mem::size_of::<VgVisibleCluster>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_counters = create_buf(dev, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_draw_args = create_buf(dev, 4 * core::mem::size_of::<VgDrawIndexedArgs>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_mesh_args = create_buf(dev, 4 * core::mem::size_of::<VgDispatchArgs>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_prev_culled = create_buf(dev, view.cluster_count.max(1) as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;

    // Upload all initial payload via real Async Copy Queue + Copy Fence wait!
    let page_res_bytes = core::slice::from_raw_parts(page_res_init.as_ptr().cast::<u8>(), page_res_init.len() * 4);
    let uploaded = upload_copy_queue_sync(
        dev,
        cq,
        cf,
        &[
            (&exact_ib, 0, &work.ib_data),
            (&unified_ib, 0, fb_u32_bytes), // untouched fallback in [0..orig_idx_cnt)!
            (&buf_verts, 0, verts_bytes),
            (&buf_clusters, 0, clusters_bytes),
            (&buf_groups, 0, groups_bytes),
            (&buf_group_deps, 0, deps_bytes),
            (&buf_bvh_nodes, 0, bvh_bytes),
            (&buf_bvh_order, 0, bvh_ord_bytes),
            (&buf_remap, 0, remap_upload),
            (&buf_local_idx, 0, lidx_upload),
            (&buf_page_res, 0, page_res_bytes),
        ],
    );
    if !uploaded {
        return None;
    }
    // Also register vertices & fallback indices in the Persistent GPU Depth Mega-Buffer for Early Stage 3 Multi-Draw!
    crate::virtual_geometry::upstream::upload_mesh_to_mega_buffer(
        dev,
        cq,
        cf,
        view.content_hash,
        verts_bytes,
        view.vertex_count,
        fb_u32_bytes,
        view.fallback_ib_count,
    );
    // And register fully-resident meshes in the Single-Pass Global Scene GPU Pool (3 dispatches/span!)
    if !partial_stream {
        crate::virtual_geometry::global_scene::register_mesh_in_pool(
            dev,
            cq,
            cf,
            view.content_hash,
            clusters_bytes,
            view.cluster_count,
            groups_bytes,
            view.group_count,
            deps_bytes,
            view.group_dep_count,
            remap_upload,
            view.remap_count,
            lidx_upload,
            fb_u32_bytes,
            view.fallback_ib_count,
            hdr.max_dag_level,
        );
    }

    // Allocate 64-descriptor slice from single shared VG_GLOBAL_HEAP (zero per-mesh SetDescriptorHeaps flushes!)
    let (srv_uav_heap, heap_base_slot) = alloc_mesh_heap_slice(dev)?;
    let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let cpu_h = |slot: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = srv_uav_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += ((heap_base_slot + slot) as usize) * (inc as usize);
        h
    };
    let srv_struct = |slot: u32, res: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: 0,
            NumElements: cnt.max(1),
            StructureByteStride: stride,
            Flags: D3D12_BUFFER_SRV_FLAG_NONE,
        };
        dev.CreateShaderResourceView(res, Some(&d), cpu_h(slot));
    };
    let srv_raw = |slot: u32, res: &ID3D12Resource, bytes: usize| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: 0,
            NumElements: ((bytes.max(4) + 3) / 4) as u32,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
        dev.CreateShaderResourceView(res, Some(&d), cpu_h(slot));
    };
    let uav_struct = |slot: u32, res: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_UAV {
            FirstElement: 0,
            NumElements: cnt.max(1),
            StructureByteStride: stride,
            CounterOffsetInBytes: 0,
            Flags: D3D12_BUFFER_UAV_FLAG_NONE,
        };
        dev.CreateUnorderedAccessView(res, None, Some(&d), cpu_h(slot));
    };
    let uav_raw = |slot: u32, res: &ID3D12Resource, bytes: usize| {
        let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_UAV {
            FirstElement: 0,
            NumElements: ((bytes.max(4) + 3) / 4) as u32,
            StructureByteStride: 0,
            CounterOffsetInBytes: 0,
            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
        };
        dev.CreateUnorderedAccessView(res, None, Some(&d), cpu_h(slot));
    };

    // Block 0 (0..7): DAG SRVs
    srv_struct(0, &buf_instances, MAX_MULTI_INSTS as u32, core::mem::size_of::<VgInstance>() as u32);
    srv_struct(1, &buf_groups, view.group_count.max(1), core::mem::size_of::<VgGroup>() as u32);
    srv_struct(2, &buf_group_deps, view.group_dep_count.max(1), 4);
    srv_struct(3, &buf_page_res, page_res_init.len() as u32, 4);
    // Block 1 (8..15): DAG UAVs
    uav_struct(8, &buf_group_refined, view.group_count.max(1), 4);
    uav_struct(9, &buf_page_reqs, 64, core::mem::size_of::<VgPageRequest>() as u32);
    uav_raw(10, &buf_page_req_cnt, 64);
    uav_struct(11, &buf_page_dedup, page_res_init.len() as u32, 4);
    // Block 2 (16..23): Cull SRVs (22, 23 filled with Hi-Z Texture2D SRVs dynamically when Hi-Z exists)
    srv_struct(16, &buf_instances, MAX_MULTI_INSTS as u32, core::mem::size_of::<VgInstance>() as u32);
    srv_struct(17, &buf_clusters, view.cluster_count.max(1), core::mem::size_of::<VgCluster>() as u32);
    srv_struct(18, &buf_group_refined, view.group_count.max(1), 4);
    srv_struct(19, &buf_page_res, page_res_init.len() as u32, 4);
    srv_struct(20, &buf_remap, view.remap_count.max(1), 4);
    srv_raw(21, &buf_local_idx, lidx_upload.len());
    // Block 3 (24..31): Cull UAVs
    uav_struct(24, &buf_vis_clusters, max_vis, core::mem::size_of::<VgVisibleCluster>() as u32);
    uav_struct(25, &buf_compact_ib_ref(&unified_ib), unified_total, 4);
    uav_raw(26, &buf_counters, 256);
    uav_struct(27, &buf_draw_args, 4, core::mem::size_of::<VgDrawIndexedArgs>() as u32);
    uav_struct(28, &buf_mesh_args, 4, core::mem::size_of::<VgDispatchArgs>() as u32);
    uav_struct(29, &buf_prev_culled, view.cluster_count.max(1), 4);
    // Block 4 (32..39): Mesh / VisHW / VisSW / Resolve SRVs
    srv_struct(32, &buf_instances, MAX_MULTI_INSTS as u32, core::mem::size_of::<VgInstance>() as u32);
    srv_struct(33, &buf_clusters, view.cluster_count.max(1), core::mem::size_of::<VgCluster>() as u32);
    srv_struct(34, &buf_vis_clusters, max_vis, core::mem::size_of::<VgVisibleCluster>() as u32);
    srv_struct(35, &buf_verts, view.vertex_count.max(1), core::mem::size_of::<VgVertex>() as u32);
    srv_struct(36, &buf_remap, view.remap_count.max(1), 4);
    srv_raw(37, &buf_local_idx, lidx_upload.len());

    let exact_ib_view = D3D12_INDEX_BUFFER_VIEW {
        BufferLocation: exact_ib.GetGPUVirtualAddress(),
        SizeInBytes: work.ib_data.len() as u32,
        Format: if work.ib_format_bits == 16 { DXGI_FORMAT_R16_UINT } else { DXGI_FORMAT_R32_UINT },
    };
    let unified_ib_view = D3D12_INDEX_BUFFER_VIEW {
        BufferLocation: unified_ib.GetGPUVirtualAddress(),
        SizeInBytes: unified_total * 4,
        Format: DXGI_FORMAT_R32_UINT,
    };

    let gpu_bytes = (work.ib_data.len()
        + (unified_total as usize * 4)
        + verts_bytes.len()
        + clusters_bytes.len()
        + groups_bytes.len()
        + bvh_bytes.len()
        + remap_upload.len()
        + lidx_upload.len()) as u64;

    let cvg_path = cache_dir
        .join(format!("{:016x}.cvg", view.content_hash))
        .to_string_lossy()
        .into_owned();

    let gpu = buffers::LiveMeshGpuBuffers {
        exact_ib,
        exact_ib_view,
        unified_ib,
        unified_ib_view,
        orig_index_count: orig_idx_cnt,
        unified_total_indices: unified_total,
        vertex_count: view.vertex_count.max(1),
        cluster_count: view.cluster_count.max(1),
        max_vis_clusters: max_vis,
        remap_count: view.remap_count.max(1),
        local_idx_bytes: lidx_upload.len().max(4) as u32,
        buf_verts,
        buf_clusters,
        buf_groups,
        buf_group_deps,
        buf_bvh_nodes,
        buf_bvh_order,
        buf_remap,
        buf_local_idx,
        buf_page_res,
        buf_instances,
        buf_group_refined,
        buf_page_reqs,
        buf_page_req_cnt,
        buf_page_dedup,
        buf_vis_clusters,
        buf_counters,
        buf_draw_args,
        buf_mesh_args,
        buf_prev_culled,
        buf_cb_frame,
        srv_uav_heap,
        heap_base_slot,
        cbv_srv_uav_inc: inc,
        hiz_bound_gen: AtomicU64::new(0),
        page_res_cpu: Mutex::new(page_res_init),
        all_pages_resident: AtomicBool::new(!partial_stream),
    };

    let _rec = buffers::publish_built_mesh(
        Some(work.bkey),
        hdr.key,
        hdr,
        cvg_path,
        pages,
        view.aabb_min,
        view.aabb_max,
        view.from_disk_cache != 0,
        gpu_bytes,
        work.frame_id,
        Some(gpu),
    );
    Some(())
}

#[cfg(feature = "rust-build")]
#[inline]
fn buf_compact_ib_ref(r: &ID3D12Resource) -> &ID3D12Resource {
    r
}

/// Records an asynchronous one-shot `CopyBufferRegion` readback of the draw's IB subrange & VB0 view.
/// Zero render-thread stall: runs only up to 4 cold captures per frame!
#[cfg(feature = "rust-build")]
pub unsafe fn try_record_cold_capture(
    list: *mut c_void,
    cbr_original: usize,
    bkey: BindingCacheKey,
    frame_id: u64,
    ib_format_bits: u32,
    ib_size_bytes: u32,
    vb0_size_bytes: u32,
    pos_dxgi_format: u32,
    pos_byte_offset: u32,
    streaming_mode: bool,
) -> bool {
    if list.is_null() || cbr_original == 0 || CAPTURES_THIS_FRAME.load(Relaxed) >= 16 {
        return false;
    }
    let idx_elem_bytes = if ib_format_bits == 16 { 2u64 } else { 4u64 };
    let ib_sub_bytes = (bkey.index_count as u64).saturating_mul(idx_elem_bytes);
    let ib_va_at_start = bkey
        .ib_gpu_va
        .saturating_add((bkey.start_index as u64).saturating_mul(idx_elem_bytes));
    let vb0_bytes = (vb0_size_bytes as u64).min(8 * 1024 * 1024);
    if ib_sub_bytes == 0 || ib_sub_bytes > 4 * 1024 * 1024 || ib_sub_bytes > ib_size_bytes as u64 || vb0_bytes < bkey.vb0_stride as u64 {
        return false;
    }

    let Some((src_ib, ib_off, _ib_sz, _)) = buffers::lookup_engine_buffer(ib_va_at_start, ib_sub_bytes) else {
        return false;
    };
    let Some((src_vb0, vb0_off, _vb_sz, _)) = buffers::lookup_engine_buffer(bkey.vb0_gpu_va, vb0_bytes) else {
        return false;
    };
    if !buffers::try_begin_cold_capture(bkey, frame_id, 64) {
        return false;
    }

    let raw_dev = crate::device_creation::game_objects::game_device();
    let Some(dev) = (!raw_dev.is_null())
        .then(|| ID3D12Device::from_raw_borrowed(&raw_dev))
        .flatten()
    else {
        buffers::finish_cold_capture_failed(&bkey);
        return false;
    };
    let Some(rb_ib) = create_buf(dev, ib_sub_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST) else {
        buffers::finish_cold_capture_failed(&bkey);
        return false;
    };
    let Some(rb_vb0) = create_buf(dev, vb0_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST) else {
        buffers::finish_cold_capture_failed(&bkey);
        return false;
    };

    ensure_worker_thread();
    type CbrFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64);
    let cbr: CbrFn = core::mem::transmute(cbr_original);
    let _internal = cvr_host::probe::Internal::new();
    cbr(list, rb_ib.as_raw(), 0, src_ib.as_raw(), ib_off, ib_sub_bytes);
    cbr(list, rb_vb0.as_raw(), 0, src_vb0.as_raw(), vb0_off, vb0_bytes);

    CAPTURES_THIS_FRAME.fetch_add(1, Relaxed);
    COLD_RECORDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(PendingColdReadback {
            bkey,
            frame_id,
            list_ptr: list as usize,
            fence_val: 0,
            ib_format_bits,
            index_count: bkey.index_count,
            base_vertex: bkey.base_vertex,
            vb0_stride: bkey.vb0_stride,
            pos_dxgi_format,
            pos_byte_offset,
            vs_hash: bkey.vs_hash,
            ps_hash: bkey.ps_hash,
            ib_bytes: ib_sub_bytes as u32,
            vb0_bytes: vb0_bytes as u32,
            rb_ib,
            rb_vb0,
            _keep_src_ib: src_ib,
            _keep_src_vb0: src_vb0,
            streaming_mode,
        });
    true
}

/// Called from `single_pass::cvr_single_pass_reset` to drop canceled unsubmitted readbacks on `list_ptr`.
pub fn on_list_reset_cancel_captures(list_ptr: usize) {
    #[cfg(feature = "rust-build")]
    {
        let mut rec = COLD_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < rec.len() {
            if rec[i].list_ptr == list_ptr {
                let removed = rec.swap_remove(i);
                buffers::finish_cold_capture_failed(&removed.bkey);
            } else {
                i += 1;
            }
        }
    }
    #[cfg(not(feature = "rust-build"))]
    {
        let _ = list_ptr;
    }
}

/// Called from `ecl_table::after` right after `ExecuteCommandLists(queue, count, lists)`.
/// Signals our dedicated VG `gfx_fence` on `queue` and tags all submitted command-list tokens & cold captures.
#[cfg(feature = "rust-build")]
pub unsafe fn on_execute_command_lists(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    if queue.is_null() || lists.is_null() || count == 0 {
        return;
    }
    let Some(pipes) = crate::virtual_geometry::get_gpu_pipelines() else {
        return;
    };
    let Some(ref fence) = pipes.gfx_fence else {
        return;
    };
    let Some(q) = ID3D12CommandQueue::from_raw_borrowed(&queue) else {
        return;
    };

    let list_ptrs: Vec<usize> = (0..count as usize)
        .map(|i| (*lists.add(i)) as usize)
        .filter(|&p| p != 0)
        .collect();
    if list_ptrs.is_empty() {
        return;
    }

    // Check if any submitted list has VG tokens or cold captures before signaling the queue fence
    let fval = NEXT_GFX_FENCE.fetch_add(1, AcqRel);
    let mut need_signal = false;

    crate::virtual_geometry::telemetry::with_ledger(|ledger| {
        for &lp in &list_ptrs {
            if ledger.on_list_submitted(lp, fval).is_some() {
                need_signal = true;
            }
        }
    });

    {
        let mut rec = COLD_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        let mut sub = COLD_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < rec.len() {
            if list_ptrs.contains(&rec[i].list_ptr) {
                let mut item = rec.swap_remove(i);
                item.fence_val = fval;
                sub.push(item);
                need_signal = true;
            } else {
                i += 1;
            }
        }
    }

    if crate::virtual_geometry::upstream::on_execute_command_lists(&list_ptrs, fval) {
        need_signal = true;
    }

    if need_signal {
        let _internal = cvr_host::probe::Internal::new();
        let _ = q.Signal(fence, fval);
    }
}

/// Polled non-blockingly on `on_frame_present()` to harvest completed readbacks and retire GPU-completed tokens!
#[cfg(feature = "rust-build")]
pub unsafe fn poll_gpu_completions(latest_frame_id: u64, trace_active: bool) {
    let Some(pipes) = crate::virtual_geometry::get_gpu_pipelines() else {
        return;
    };
    let Some(ref fence) = pipes.gfx_fence else {
        return;
    };
    let completed = fence.GetCompletedValue();

    // 1. Harvest completed cold geometry readbacks -> hand raw bytes to background C++20 worker
    {
        let mut sub = COLD_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        let mut i = 0;
        while i < sub.len() {
            if sub[i].fence_val <= completed {
                ready.push(sub.swap_remove(i));
            } else {
                i += 1;
            }
        }
        drop(sub);

        for item in ready {
            let mut ib_data = vec![0u8; item.ib_bytes as usize];
            let mut vb0_data = vec![0u8; item.vb0_bytes as usize];
            let mut ok = true;

            let mut ptr: *mut c_void = core::ptr::null_mut();
            let rng_ib = D3D12_RANGE { Begin: 0, End: item.ib_bytes as usize };
            if item.rb_ib.Map(0, Some(&rng_ib), Some(&mut ptr)).is_ok() && !ptr.is_null() {
                core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), ib_data.as_mut_ptr(), ib_data.len());
                let none = D3D12_RANGE { Begin: 0, End: 0 };
                item.rb_ib.Unmap(0, Some(&none));
            } else {
                ok = false;
            }
            let rng_vb = D3D12_RANGE { Begin: 0, End: item.vb0_bytes as usize };
            if ok && item.rb_vb0.Map(0, Some(&rng_vb), Some(&mut ptr)).is_ok() && !ptr.is_null() {
                core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), vb0_data.as_mut_ptr(), vb0_data.len());
                let none = D3D12_RANGE { Begin: 0, End: 0 };
                item.rb_vb0.Unmap(0, Some(&none));
            } else {
                ok = false;
            }

            if ok {
                BUILD_QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(CompletedReadbackWork {
                        bkey: item.bkey,
                        frame_id: item.frame_id,
                        ib_format_bits: item.ib_format_bits,
                        index_count: item.index_count,
                        base_vertex: item.base_vertex,
                        vb0_stride: item.vb0_stride,
                        pos_dxgi_format: item.pos_dxgi_format,
                        pos_byte_offset: item.pos_byte_offset,
                        vs_hash: item.vs_hash,
                        ps_hash: item.ps_hash,
                        ib_data,
                        vb0_data,
                        streaming_mode: item.streaming_mode,
                    });
            } else {
                buffers::finish_cold_capture_failed(&item.bkey);
            }
        }
    }

    // 2. Retire completed token batches & read back real GPU Mode 2 replay / Mode 4-5 stats!
    crate::virtual_geometry::telemetry::with_ledger(|ledger| {
        ledger.retire_completed(
            completed,
            latest_frame_id,
            trace_active,
            |slot_id| readback_replay_slot(slot_id),
            |slot_id| readback_vg_stats_slot(slot_id),
        );
    });
}

#[cfg(feature = "rust-build")]
unsafe fn readback_replay_slot(slot_id: u32) -> ReplayGpuResult {
    let slot = REPLAY_SLOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&slot_id);
    let Some(slot) = slot else {
        return ReplayGpuResult::default();
    };
    let mut words = [0u32; 8];
    let mut ptr: *mut c_void = core::ptr::null_mut();
    let rng = D3D12_RANGE { Begin: 0, End: 32 };
    if slot.rb_buf.Map(0, Some(&rng), Some(&mut ptr)).is_ok() && !ptr.is_null() {
        core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), words.as_mut_ptr().cast::<u8>(), 32);
        let none = D3D12_RANGE { Begin: 0, End: 0 };
        slot.rb_buf.Unmap(0, Some(&none));
    }
    let completed = words[7] == 0x5647_5232; // "VGR2"
    let res = ReplayGpuResult {
        completed,
        mismatched_bits: words[0] as u64,
        left_changed_px: words[1],
        right_changed_px: words[2],
    };
    if completed && res.mismatched_bits == 0 {
        if res.left_changed_px > 0 || res.right_changed_px > 0 {
            buffers::mark_replay_verified(slot.mesh_hash, true);
            if res.left_changed_px >= 256 && res.right_changed_px >= 256 && slot.pin_key != 0 {
                let _ = REPLAY_PINNED_VISIBLE_HASH.compare_exchange(0, slot.pin_key, AcqRel, Acquire);
            }
        } else {
            // If a previously pinned object became occluded (e.g. NPC/vehicle), unpin immediately!
            let _ = REPLAY_PINNED_VISIBLE_HASH.compare_exchange(slot.pin_key, 0, AcqRel, Acquire);
        }
    } else if completed && res.mismatched_bits > 0 {
        let mutate = crate::virtual_geometry::CyberpunkVR_VirtualGeometryDebugReplayMutate.load(Relaxed) != 0;
        if !mutate {
            static MISMATCH_LOG: AtomicU32 = AtomicU32::new(0);
            if MISMATCH_LOG.fetch_add(1, Relaxed) < 12 {
                let xy = words[3];
                cvr_host::log!(
                    "[virtual-geometry] Mode 2 mismatch detail: bits={} xy=({},{}) plane={} exp={:#010X} act={:#010X} left={} right={} hash={:016x}\n",
                    words[0], xy & 0xFFFF, xy >> 16, words[4], words[5], words[6], words[1], words[2], slot.mesh_hash
                );
            }
            // TASK.md Stage 2: any unmutated mismatch revokes replay admission for this mesh & unpins it!
            buffers::mark_replay_verified(slot.mesh_hash, false);
            REPLAY_REJECTED_HASHES.lock().unwrap_or_else(|e| e.into_inner()).insert(slot.pin_key, ());
            let _ = REPLAY_PINNED_VISIBLE_HASH.compare_exchange(slot.pin_key, 0, AcqRel, Acquire);
        }
    }
    // Recycle scratch textures back into REPLAY_FREE_POOL (only while Mode 2 is active, else release VRAM immediately!)
    if crate::virtual_geometry::frame_mode() == 2 {
        let mut pool = REPLAY_FREE_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < 3 {
            pool.push(slot.scratch);
        } else {
            let _ = REPLAY_ALLOCATED.fetch_update(AcqRel, Acquire, |v| Some(v.saturating_sub(1)));
        }
    } else {
        let _ = REPLAY_ALLOCATED.fetch_update(AcqRel, Acquire, |v| Some(v.saturating_sub(1)));
    }
    res
}

#[cfg(feature = "rust-build")]
unsafe fn readback_vg_stats_slot(slot_id: u32) -> VgDrawGpuResult {
    let slot = VG_STATS_SLOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&slot_id);
    let Some(slot) = slot else {
        return VgDrawGpuResult::default();
    };
    if let Some((ref ggpu, rslot, inst_id)) = slot.global_rb {
        return crate::virtual_geometry::global_scene::readback_global_inst_stats(
            ggpu,
            rslot,
            inst_id,
            slot.upstream_slot_idx,
        );
    }
    let mut words = [0u32; 32]; // 128 bytes
    let mut page_req_buf = [VgPageRequest::default(); 16];
    if let Some((ref ring, rslot)) = slot.rb_ring {
        let base = ring.rb_ptr.add(rslot * DRAW_RING_RB_STRIDE);
        core::ptr::copy_nonoverlapping(base, words.as_mut_ptr().cast::<u8>(), 128);
        if slot.has_page_reqs {
            core::ptr::copy_nonoverlapping(
                base.add(128),
                page_req_buf.as_mut_ptr().cast::<u8>(),
                16 * core::mem::size_of::<VgPageRequest>(),
            );
        }
    } else if let Some(ref rb) = slot.rb_counters_fallback {
        let mut ptr: *mut c_void = core::ptr::null_mut();
        let rng = D3D12_RANGE { Begin: 0, End: 128 };
        if rb.Map(0, Some(&rng), Some(&mut ptr)).is_ok() && !ptr.is_null() {
            core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), words.as_mut_ptr().cast::<u8>(), 128);
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            rb.Unmap(0, Some(&none));
        }
    }

    // [0..16): cull counters (0=vis_clusters, 1=compact_idx, 2=overflow, 3=both, 4=L, 5=R, 6=frust, 7=cone, 8=hiz, 9=lod_inact, 10=page_miss, 13=streamed_bytes_used)
    // [16..24): dag/page counters (16=req_cnt, 17=req_drop, 18=gaze_changed, 19=coarsened, 20=refined)
    // [24..32): vis/mat counters (28=hw_win, 29=sw_win, 30=resolved)
    let vis_clusters = words[0];
    let compact_idx = words[1];
    let overflow = words[2] != 0;
    let hiz_culled = words[8] as u64;
    let streamed_bytes = words[13] as u64;
    let req_cnt = words[16];
    let gaze_changed = words[18] as u64;
    let coarsened = words[19] as u64;
    let hw_win = if slot.did_vis_pass { words[28] as u64 } else { 0 };
    let sw_win = if slot.did_vis_pass { words[29] as u64 } else { 0 };
    let resolved = if slot.did_vis_pass { words[30] as u64 } else { 0 };

    static LOG_STATS_NONZERO: AtomicBool = AtomicBool::new(false);
    static LOG_STATS_FIRST: AtomicBool = AtomicBool::new(false);
    if !LOG_STATS_FIRST.swap(true, Relaxed) || (vis_clusters > 0 && !LOG_STATS_NONZERO.swap(true, Relaxed)) {
        cvr_host::log!(
            "[virtual-geometry] Mode 4/5 GPU stats: vis={} idx={} ovf={} both={} L={} R={} frust={} cone={} hiz={} lodInact={} pageMiss={} coarsened={} gaze={} sw={} hw={}\n",
            vis_clusters, compact_idx, u32::from(overflow), words[3], words[4], words[5], words[6], words[7], words[8], words[9], words[10], coarsened, gaze_changed, sw_win, hw_win
        );
    }

    // If GPU emitted Stage 7 page requests, queue real disk->CopyQueue streaming!
    if req_cnt > 0 && slot.has_page_reqs {
        let n = (req_cnt as usize).min(16);
        let pids: Vec<u32> = page_req_buf[..n].iter().map(|r| r.page_id).collect();
        if !pids.is_empty() {
            ensure_worker_thread();
            let mut q = PAGE_STREAM_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() < 32 {
                q.push_back(PageStreamJob {
                    mesh: slot.mesh.clone(),
                    page_ids: pids,
                });
            }
        }
    }

    let is_empty = !overflow && compact_idx == 0;
    if let Some(si) = slot.upstream_slot_idx {
        crate::virtual_geometry::upstream::note_draw_gpu_empty(si, is_empty);
    }

    VgDrawGpuResult {
        issued_tris: ((compact_idx / 3) as u64).saturating_mul(slot.instance_count.max(1) as u64),
        empty: is_empty,
        hiz_rejected_both: hiz_culled,
        coarsened_groups: coarsened,
        streamed_bytes_used: streamed_bytes,
        gaze_changed_groups: gaze_changed,
        mesh_dispatches: if slot.did_mesh_dispatch && vis_clusters > 0 && !overflow { 1 } else { 0 },
        resolved_pixels: resolved,
        hw_winning_pixels: hw_win,
        sw_winning_pixels: sw_win,
        overflow_fallback: overflow,
    }
}

// ============================================================================
// 4. Live Mode 2 Independent Dual-Checkpoint Replay + Mode 4/5 Execution
// ============================================================================

/// Reads live `(quantScale, quantOffset)` directly from REDengine 2.51's thread-local `b5` (`FrequentVertex`)
/// CPU shadow buffer verified in IDA 9.2 (`sub_1438FB600` @ `0x1438FB600`: `gs:[0x58] -> [0] -> +0x198 -> +0xA8 -> +0x40/+0x50`).
/// Zero D3D12 CBV lock contention, works for 100% of static draws on the active render worker thread!
#[cfg(feature = "rust-build")]
unsafe fn read_live_b5_quant_tls() -> Option<([f32; 3], [f32; 3])> {
    use cvr_engine::code;
    let tls_arr: usize;
    core::arch::asm!(
        "mov {}, gs:[0x58]",
        out(reg) tls_arr,
        options(nostack, readonly, preserves_flags),
    );
    if tls_arr == 0 {
        return None;
    }
    let tls_slot0 = code::read::<usize>(tls_arr)?;
    if tls_slot0 == 0 {
        return None;
    }
    let rctx = code::read::<usize>(tls_slot0.wrapping_add(0x198))?;
    if rctx == 0 {
        return None;
    }
    let b5_cpu = code::read::<usize>(rctx.wrapping_add(0xA8))?;
    if b5_cpu == 0 {
        return None;
    }
    let scale = code::read::<[f32; 3]>(b5_cpu.wrapping_add(0x40))?;
    let offset = code::read::<[f32; 3]>(b5_cpu.wrapping_add(0x50))?;
    if scale.iter().all(|v| v.is_finite() && v.abs() > 1e-6 && v.abs() < 1e6)
        && offset.iter().all(|v| v.is_finite() && v.abs() < 1e6)
    {
        Some((scale, offset))
    } else {
        None
    }
}

/// Reads a static object's live 3x4 `INSTANCE_TRANSFORM` from upload VB7 OR REDengine 2.51's persistent
/// `elem_mgr + 0x570280 + 48 * start_instance` table (`sub_1434EC880` Branch 1), PLUS live VS `b5`
/// (`FrequentVertex`) dequantization scale/offset from REDengine's TLS shadow buffer (`sub_1438FB600`),
/// decoding REDengine's `i32` fixed-point `1/131072 m` translation relative to `origin_fixed`!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn read_live_instance_transform(
    dev: &ID3D12Device,
    submesh_qkey: (u64, u64, u32, u32, i32),
    vb7: &D3D12_VERTEX_BUFFER_VIEW,
    start_instance: u32,
    allow_persistent_table: bool,
    table1_gpu: u64,
    bound_heaps: [usize; 2],
    pos_dxgi_format: u32,
    front_ccw: bool,
    origin_fixed: [i32; 3],
    view_det: f32,
    rec: &MeshAssetRecord,
) -> Option<(VgInstance, [f32; 3], [f32; 3], [u8; 48])> {
    if vb7.BufferLocation == 0 || vb7.StrideInBytes < 48 {
        static LOG_VB7_EMPTY: AtomicBool = AtomicBool::new(false);
        if !LOG_VB7_EMPTY.swap(true, Relaxed) {
            cvr_host::log!(
                "[virtual-geometry] Mode 4/5 fallback: instance VB empty/short (va={:#X}, stride={}, size={})\n",
                vb7.BufferLocation, vb7.StrideInBytes, vb7.SizeInBytes
            );
        }
        return None;
    }
    let off = (start_instance as u64).checked_mul(vb7.StrideInBytes as u64)?;
    if off.checked_add(48)? > vb7.SizeInBytes as u64 {
        return None;
    }
    let mut bytes = [0u8; 48];
    // ALWAYS read the exact live VB7 upload buffer first (lock-free RwLock + persistently mapped pointer: ~25 ns!).
    // Per IDA 9.2 decompilation of `sub_1434EC880`: ONLY Branch C (`InstanceCount == 1 && Stride == 48`) indexes
    // REDengine's persistent `elem_mgr + 0x570280` table! Branch A (stride 64) and Branch B (multi-instance transient ring
    // `a1 + 64`) use transient ring offsets and MUST NEVER fall back to `elem_mgr + 0x570280`!
    let got_bytes = buffers::read_engine_upload_bytes(vb7.BufferLocation + off, &mut bytes)
        || (allow_persistent_table
            && vb7.StrideInBytes == 48
            && if let Some(p48) = crate::virtual_geometry::upstream::read_persistent_transform_48(start_instance) {
                bytes = p48;
                true
            } else {
                false
            });
    if !got_bytes {
        static LOG_VB7_READ: AtomicBool = AtomicBool::new(false);
        if !LOG_VB7_READ.swap(true, Relaxed) {
            cvr_host::log!(
                "[virtual-geometry] Mode 4/5 fallback: instance VB & elem_mgr read failed (va={:#X}, off={:#X}, si={})\n",
                vb7.BufferLocation, off, start_instance
            );
        }
        return None;
    }
    let rf = |i: usize| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let ri = |i: usize| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());

    // 3x3 linear matrix from INSTANCE_TRANSFORM[0..2].xyz
    let m00 = rf(0); let m01 = rf(1); let m02 = rf(2);
    let m10 = rf(4); let m11 = rf(5); let m12 = rf(6);
    let m20 = rf(8); let m21 = rf(9); let m22 = rf(10);
    if ![m00, m01, m02, m10, m11, m12, m20, m21, m22].iter().all(|v| v.is_finite()) {
        return None;
    }

    // Translation in INSTANCE_TRANSFORM[0..2].w is int32 fixed point in 1/131072 m (rebased to origin_fixed!)
    let t_rel = [
        ((ri(3) as i64 - origin_fixed[0] as i64) as f64 / 131072.0) as f32,
        ((ri(7) as i64 - origin_fixed[1] as i64) as f64 / 131072.0) as f32,
        ((ri(11) as i64 - origin_fixed[2] as i64) as f64 / 131072.0) as f32,
    ];
    if !t_rel.iter().all(|v| v.is_finite() && v.abs() < 1e5) {
        return None;
    }

    // For quantized R16G16B16A16_SNORM (13) meshes, read FrequentVertex b5[4].xyz (scale) & b5[5].xyz (offset):
    // Primary: exact GPU-bound b5 CBV from `table1_gpu` (O(1) RwLock CBV_MAP + lock-free persistent upload read!),
    // falling back to exact submesh cache `(vb0_va, ib_va, start_idx, idx_cnt, base_vtx)` and TLS `b5` (`sub_1438FB600`).
    let is_snorm = pos_dxgi_format == 0 || pos_dxgi_format == 13;
    let (qs, qo) = if is_snorm {
        let qkey = submesh_qkey;
        if let Some((s, o)) = lookup_b5_quant(dev, bound_heaps, table1_gpu) {
            static LOG_TLS_DIFF: AtomicU32 = AtomicU32::new(0);
            if LOG_TLS_DIFF.load(Relaxed) < 3 {
                if let Some((ts, to)) = read_live_b5_quant_tls() {
                    let diff = (s[0] - ts[0]).abs() + (s[1] - ts[1]).abs() + (s[2] - ts[2]).abs()
                        + (o[0] - to[0]).abs() + (o[1] - to[1]).abs() + (o[2] - to[2]).abs();
                    if diff > 0.05 && LOG_TLS_DIFF.fetch_add(1, Relaxed) < 3 {
                        cvr_host::log!(
                            "[virtual-geometry] b5 CBV vs TLS differed (CBV s={:?} o={:?} vs TLS s={:?} o={:?}) -> using exact GPU CBV!\n",
                            s, o, ts, to
                        );
                    }
                }
            }
            let mut qc = MESH_QUANT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if qc.len() < 16384 {
                qc.insert(qkey, (s, o));
            }
            (s, o)
        } else if let Some((s, o)) = MESH_QUANT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&qkey).copied() {
            (s, o)
        } else if let Some((s, o)) = read_live_b5_quant_tls() {
            (s, o)
        } else {
            static LOGGED_MISS: AtomicBool = AtomicBool::new(false);
            if !LOGGED_MISS.swap(true, Relaxed) {
                cvr_host::log!(
                    "[virtual-geometry] b5 FrequentVertex TLS+cache+CBV lookup missed (heaps=[{:#X},{:#X}], t1={:#X}, fmt={}); falling back\n",
                    bound_heaps[0], bound_heaps[1], table1_gpu, pos_dxgi_format
                );
            }
            return None;
        }
    } else {
        ([1.0, 1.0, 1.0], [0.0, 0.0, 0.0])
    };

    let inst = build_vg_instance_from_raw48(&bytes, qs, qo, front_ccw, origin_fixed, view_det, rec)?;
    static LOG_FIRST_OK: AtomicBool = AtomicBool::new(false);
    if !LOG_FIRST_OK.swap(true, Relaxed) {
        let det = crate::virtual_geometry::identity::matrix_det3x3(&inst.world);
        cvr_host::log!(
            "[virtual-geometry] Mode 4/5 first live transform OK: fmt={} front_ccw={} det={:.3} view_det={:.3} flags={:#X} qs=[{:.2},{:.2},{:.2}] qo=[{:.2},{:.2},{:.2}] t=[{:.2},{:.2},{:.2}]\n",
            pos_dxgi_format, front_ccw, det, view_det, inst.flags, qs[0], qs[1], qs[2], qo[0], qo[1], qo[2], t_rel[0], t_rel[1], t_rel[2]
        );
    }
    Some((inst, qs, qo, bytes))
}

#[cfg(feature = "rust-build")]
fn build_vg_instance_from_raw48(
    bytes: &[u8; 48],
    qs: [f32; 3],
    qo: [f32; 3],
    front_ccw: bool,
    origin_fixed: [i32; 3],
    view_det: f32,
    rec: &MeshAssetRecord,
) -> Option<VgInstance> {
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

    let world: [f32; 16] = [
        m00 * qs[0], m10 * qs[0], m20 * qs[0], 0.0,
        m01 * qs[1], m11 * qs[1], m21 * qs[1], 0.0,
        m02 * qs[2], m12 * qs[2], m22 * qs[2], 0.0,
        tx,          ty,          tz,          1.0,
    ];
    let det = crate::virtual_geometry::identity::matrix_det3x3(&world);
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    let stretch = crate::virtual_geometry::identity::matrix_stretch_upper_bound(&world);
    let inv_det = 1.0 / det;
    let a = world[0]; let b = world[1]; let c = world[2];
    let d = world[4]; let e = world[5]; let f = world[6];
    let g = world[8]; let h = world[9]; let i = world[10];
    let i00 = (e * i - f * h) * inv_det;
    let i01 = (c * h - b * i) * inv_det;
    let i02 = (b * f - c * e) * inv_det;
    let i10 = (f * g - d * i) * inv_det;
    let i11 = (a * i - c * g) * inv_det;
    let i12 = (c * d - a * f) * inv_det;
    let i20 = (d * h - e * g) * inv_det;
    let i21 = (b * g - a * h) * inv_det;
    let i22 = (a * e - b * d) * inv_det;
    let inv_world: [f32; 12] = [
        i00, i10, i20, -(tx * i00 + ty * i10 + tz * i20),
        i01, i11, i21, -(tx * i01 + ty * i11 + tz * i21),
        i02, i12, i22, -(tx * i02 + ty * i12 + tz * i22),
    ];
    let mut flags = 0u32;
    if det < 0.0 {
        flags |= INSTANCE_FLAG_MIRRORED;
    }
    if front_ccw {
        flags |= INSTANCE_FLAG_FRONT_CCW;
    }
    let vdet = if view_det.is_finite() && view_det.abs() > 1e-5 { view_det } else { -1.0 };
    if ((det * vdet) < 0.0) != front_ccw {
        flags |= INSTANCE_FLAG_TWO_SIDED;
    }
    Some(VgInstance {
        world,
        prev_world: world,
        inv_world,
        stretch_upper_bound: stretch,
        mesh_id: rec.mesh_id,
        material_id: VG_INVALID_ID,
        flags,
        cluster_begin: 0,
        cluster_count: rec.header.cluster_count,
        group_begin: 0,
        group_count: rec.header.group_count,
        generation: rec.device_generation as u32,
        bvh_root_node: 0,
        bvh_node_count: rec.header.bvh_node_count,
        page_offset: 0,
    })
}

/// Ensures shared Stereo Hi-Z pyramids and Stage 10-11 Visibility Buffer resources match live eye size.
#[cfg(feature = "rust-build")]
unsafe fn ensure_shared_stereo(
    dev: &ID3D12Device,
    eye_w: u32,
    eye_h: u32,
) -> Option<()> {
    let mut guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref s) = *guard {
        if s.eye_w == eye_w && s.eye_h == eye_h {
            return Some(());
        }
    }
    let mips = (((eye_w.max(eye_h).max(1) as f32).log2().floor() as u16) + 1).min(12);
    let hiz_l = create_tex2d(dev, eye_w, eye_h, mips, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)?;
    let hiz_r = create_tex2d(dev, eye_w, eye_h, mips, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)?;
    let hd = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 64,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    let hiz_heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&hd).ok()?;
    let hiz_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let hcpu = |slot: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = hiz_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (slot as usize) * (hiz_inc as usize);
        h
    };
    // Slot 0 = live depth SRV (updated per build); 1..13 = hiz_l mip SRVs; 13..25 = hiz_l mip UAVs;
    // 25..37 = hiz_r mip SRVs; 37..49 = hiz_r mip UAVs
    for m in 0..mips {
        let mut sd = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        sd.Anonymous.Texture2D = D3D12_TEX2D_SRV {
            MostDetailedMip: m as u32,
            MipLevels: 1,
            PlaneSlice: 0,
            ResourceMinLODClamp: 0.0,
        };
        dev.CreateShaderResourceView(&hiz_l, Some(&sd), hcpu(1 + m as u32));
        dev.CreateShaderResourceView(&hiz_r, Some(&sd), hcpu(25 + m as u32));

        let mut ud = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        ud.Anonymous.Texture2D = D3D12_TEX2D_UAV { MipSlice: m as u32, PlaneSlice: 0 };
        dev.CreateUnorderedAccessView(&hiz_l, None, Some(&ud), hcpu(13 + m as u32));
        dev.CreateUnorderedAccessView(&hiz_r, None, Some(&ud), hcpu(37 + m as u32));
    }

    // Stage 10-11 64-bit Visibility Buffer & Resolve scratch (compact half-res per eye to keep VRAM modest)
    let vis_w = (eye_w / 2).clamp(256, 960);
    let vis_h = (eye_h / 2).clamp(256, 1024);
    let vis_bytes = vis_w as u64 * vis_h as u64 * 8;
    let buf_vis_l = create_buf(dev, vis_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_vis_r = create_buf(dev, vis_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_sw_stats = create_buf(dev, 64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_mat_counts = create_buf(dev, 64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_mat_pixels = create_buf(dev, vis_w as u64 * vis_h as u64 * 4 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_mat_disp = create_buf(dev, 4 * core::mem::size_of::<VgDispatchArgs>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let tex_vis_mrt0 = create_tex2d(dev, vis_w, vis_h, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let tex_vis_mrt1 = create_tex2d(dev, vis_w, vis_h, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let tex_vis_mrt2 = create_tex2d(dev, vis_w, vis_h, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let tex_vis_mrt3 = create_tex2d(dev, vis_w, vis_h, 1, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let tex_vis_depth = create_tex2d(dev, vis_w, vis_h, 1, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;

    // Stage 9 offscreen stereo 4-RTV + D32_S8X24 targets (exact match for pso_mesh RTVFormats/DSVFormat!)
    let ms_w = vis_w * 2;
    let ms_h = vis_h;
    let ms_rt0 = create_tex2d(dev, ms_w, ms_h, 1, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET)?;
    let ms_rt1 = create_tex2d(dev, ms_w, ms_h, 1, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET)?;
    let ms_rt2 = create_tex2d(dev, ms_w, ms_h, 1, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET)?;
    let ms_rt3 = create_tex2d(dev, ms_w, ms_h, 1, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET)?;
    let ms_dsv_tex = create_tex2d(dev, ms_w, ms_h, 1, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE)?;
    let ms_rtv_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })
        .ok()?;
    let ms_rtv_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    {
        let base = ms_rtv_heap.GetCPUDescriptorHandleForHeapStart();
        for (i, r) in [&ms_rt0, &ms_rt1, &ms_rt2, &ms_rt3].iter().enumerate() {
            let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + i * (ms_rtv_inc as usize) };
            dev.CreateRenderTargetView(*r, None, h);
        }
    }
    let ms_dsv_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })
        .ok()?;
    dev.CreateDepthStencilView(&ms_dsv_tex, None, ms_dsv_heap.GetCPUDescriptorHandleForHeapStart());

    let vhd_cpu = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: 8,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
        NodeMask: 0,
    };
    let vis_cpu_heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&vhd_cpu).ok()?;
    let vis_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let ccpu = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = vis_cpu_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (s as usize) * (vis_inc as usize);
        h
    };
    let make_cpu_raw_uav = |slot: u32, r: &ID3D12Resource, bytes: u64| {
        let mut u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        u.Anonymous.Buffer = D3D12_BUFFER_UAV {
            NumElements: (bytes.max(4) / 4) as u32,
            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            ..Default::default()
        };
        dev.CreateUnorderedAccessView(r, None, Some(&u), ccpu(slot));
    };
    make_cpu_raw_uav(0, &buf_vis_l, vis_bytes);
    make_cpu_raw_uav(1, &buf_sw_stats, 64);
    make_cpu_raw_uav(2, &buf_mat_counts, 64);

    HIZ_GEN.fetch_add(1, AcqRel);
    if let Some(old) = guard.replace(SharedStereoGpuState {
        eye_w,
        eye_h,
        hiz_mips: mips,
        hiz_l,
        hiz_r,
        hiz_heap,
        hiz_inc,
        vis_w,
        vis_h,
        buf_vis_l,
        buf_vis_r,
        buf_sw_stats,
        buf_mat_counts,
        buf_mat_pixels,
        buf_mat_disp,
        tex_vis_mrt0,
        tex_vis_mrt1,
        tex_vis_mrt2,
        tex_vis_mrt3,
        tex_vis_depth,
        ms_rt0,
        ms_rt1,
        ms_rt2,
        ms_rt3,
        ms_dsv_tex,
        ms_rtv_heap,
        ms_dsv_heap,
        ms_rtv_inc,
        vis_cpu_heap,
        vis_inc,
        hiz_valid: false,
    }) {
        SHARED_STEREO_RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push(old);
    }
    Some(())
}

/// Builds live independent L & R Reverse-Z Hi-Z pyramids once per frame from the bound stereo depth target!
#[cfg(feature = "rust-build")]
unsafe fn build_live_hiz_once_per_frame(
    list: &ID3D12GraphicsCommandList,
    pipes: &VgGpuPipelines,
    dev: &ID3D12Device,
    dsv_handle: usize,
    frame_id: u64,
) -> bool {
    let prev_hiz_frame = LAST_HIZ_FRAME.swap(frame_id, AcqRel);
    if prev_hiz_frame == frame_id {
        return HIZ_READY_FAST.load(Acquire);
    }
    struct HizClaimGuard(u64, bool);
    impl Drop for HizClaimGuard {
        fn drop(&mut self) {
            if self.1 {
                LAST_HIZ_FRAME.store(self.0, Release);
            }
        }
    }
    let mut hiz_guard = HizClaimGuard(prev_hiz_frame, true);
    let Some(dinfo) = lookup_target_desc(dsv_handle) else {
        return false;
    };
    let sbs_w = dinfo.width as u32;
    let sbs_h = dinfo.height;
    let eye_w = sbs_w / 2;
    let eye_h = sbs_h;
    if eye_w < 128 || eye_h < 128 {
        return false;
    }
    if ensure_shared_stereo(dev, eye_w, eye_h).is_none() {
        return false;
    }
    let mut guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ref mut st) = *guard else {
        return false;
    };

    // Create SRV of live depth texture at slot 0 (R32_FLOAT_X8X24_TYPELESS for D32S8, or R32_FLOAT)
    let depth_srv_fmt = match dinfo.format {
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        _ => DXGI_FORMAT_R32_FLOAT,
    };
    let mut dsrv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: depth_srv_fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ..Default::default()
    };
    dsrv.Anonymous.Texture2D = D3D12_TEX2D_SRV {
        MostDetailedMip: 0,
        MipLevels: 1,
        PlaneSlice: 0,
        ResourceMinLODClamp: 0.0,
    };
    let hcpu0 = st.hiz_heap.GetCPUDescriptorHandleForHeapStart();
    dev.CreateShaderResourceView(&dinfo.resource, Some(&dsrv), hcpu0);

    let gpu_h = |slot: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = st.hiz_heap.GetGPUDescriptorHandleForHeapStart();
        h.ptr += (slot as u64) * (st.hiz_inc as u64);
        h
    };

    let _internal = cvr_host::probe::Internal::new();
    let b_in = [
        transition_res(&dinfo.resource, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, 0),
        transition_res(&st.hiz_l, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.hiz_r, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_in);
    list.SetDescriptorHeaps(&[Some(st.hiz_heap.clone())]);
    list.SetComputeRootSignature(&pipes.rs_hiz);
    list.SetPipelineState(&pipes.pso_hiz_copy);

    for eye in 0..2u32 {
        let c: [u32; 8] = [eye * eye_w, 0, eye_w, eye_h, eye_w, eye_h, 1, 0];
        list.SetComputeRoot32BitConstants(0, 8, c.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, gpu_h(0));
        list.SetComputeRootDescriptorTable(2, gpu_h(if eye == 0 { 13 } else { 37 }));
        list.Dispatch((eye_w + 7) / 8, (eye_h + 7) / 8, 1);
    }

    list.SetPipelineState(&pipes.pso_hiz_reduce);
    let (mut sw, mut sh) = (eye_w, eye_h);
    for m in 1..st.hiz_mips {
        let dw = (sw >> 1).max(1);
        let dh = (sh >> 1).max(1);
        let bm = [
            transition_res(&st.hiz_l, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, (m - 1) as u32),
            transition_res(&st.hiz_r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, (m - 1) as u32),
        ];
        list.ResourceBarrier(&bm);
        let c: [u32; 8] = [0, 0, sw, sh, dw, dh, 1, 0];
        list.SetComputeRoot32BitConstants(0, 8, c.as_ptr().cast(), 0);
        for eye in 0..2u32 {
            list.SetComputeRootDescriptorTable(1, gpu_h((if eye == 0 { 1 } else { 25 }) + (m - 1) as u32));
            list.SetComputeRootDescriptorTable(2, gpu_h((if eye == 0 { 13 } else { 37 }) + m as u32));
            list.Dispatch((dw + 7) / 8, (dh + 7) / 8, 1);
        }
        sw = dw;
        sh = dh;
    }

    let b_out = [
        transition_res(&st.hiz_l, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, (st.hiz_mips - 1) as u32),
        transition_res(&st.hiz_r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, (st.hiz_mips - 1) as u32),
        transition_res(&dinfo.resource, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE, 0),
    ];
    list.ResourceBarrier(&b_out);
    st.hiz_valid = true;
    HIZ_DIMS_FAST.store(((eye_w as u64) << 32) | ((eye_h as u64) << 16) | (st.hiz_mips as u64), Release);
    HIZ_READY_FAST.store(true, Release);
    hiz_guard.1 = false;
    static LOG_HIZ: AtomicBool = AtomicBool::new(false);
    if !LOG_HIZ.swap(true, Relaxed) {
        cvr_host::log!(
            "[virtual-geometry] Stereo Hi-Z pyramid built live: eye={}x{} mips={} d_fmt={}\n",
            eye_w, eye_h, st.hiz_mips, dinfo.format.0
        );
    }
    true
}

/// Binds the latest Stereo L/R Hi-Z SRVs into arbitrary descriptor heap slots (used by `upstream.rs`).
#[cfg(feature = "rust-build")]
pub(crate) unsafe fn bind_hiz_srvs_into_heap(
    dev: &ID3D12Device,
    heap: &ID3D12DescriptorHeap,
    inc: u32,
    bound_gen: &AtomicU64,
    slot_l: u32,
    slot_r: u32,
) -> (u32, u32, u32, bool) {
    let cur_gen = HIZ_GEN.load(Acquire);
    let guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ref st) = *guard else {
        return (0, 0, 0, false);
    };
    if !st.hiz_valid {
        return (0, 0, 0, false);
    }
    if bound_gen.swap(cur_gen, AcqRel) != cur_gen {
        let cpu_h = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
            let mut h = heap.GetCPUDescriptorHandleForHeapStart();
            h.ptr += (s as usize) * (inc as usize);
            h
        };
        let mut sd = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        sd.Anonymous.Texture2D = D3D12_TEX2D_SRV {
            MostDetailedMip: 0,
            MipLevels: st.hiz_mips as u32,
            PlaneSlice: 0,
            ResourceMinLODClamp: 0.0,
        };
        dev.CreateShaderResourceView(&st.hiz_l, Some(&sd), cpu_h(slot_l));
        dev.CreateShaderResourceView(&st.hiz_r, Some(&sd), cpu_h(slot_r));
    }
    (st.eye_w, st.eye_h, st.hiz_mips as u32, true)
}

#[cfg(feature = "rust-build")]
unsafe fn copy_tex2d_sub(list: &ID3D12GraphicsCommandList, dst: &ID3D12Resource, dst_sub: u32, src: &ID3D12Resource, src_sub: u32) {
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::ManuallyDrop::new(Some(dst.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: dst_sub },
    };
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::ManuallyDrop::new(Some(src.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: src_sub },
    };
    list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
    let _ = core::mem::ManuallyDrop::into_inner(dst_loc.pResource);
    let _ = core::mem::ManuallyDrop::into_inner(src_loc.pResource);
}

#[cfg(feature = "rust-build")]
fn is_gbuffer_float_or_unorm(fmt: DXGI_FORMAT) -> bool {
    matches!(
        fmt,
        DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R11G11B10_FLOAT
    )
}

#[cfg(feature = "rust-build")]
unsafe fn acquire_replay_scratch(
    dev: &ID3D12Device,
    w: u32,
    h: u32,
    dinfo: &TargetDescriptorInfo,
    rtv_infos: &[TargetDescriptorInfo],
) -> Option<ReplayScratchSet> {
    // Always allocate private depth copies as TYPELESS so BOTH DSV and SRV creation ALWAYS succeed!
    let (d_typeless, d_dsv_fmt, d_srv_fmt) = match dinfo.format {
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => (
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        ),
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => (
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_R32_FLOAT,
        ),
        _ => return None,
    };
    let mrt_fmts: Vec<(DXGI_FORMAT, DXGI_FORMAT)> = rtv_infos
        .iter()
        .map(|ri| (ri.format, ri.format))
        .collect();

    // Try reusing an identical free scratch set from REPLAY_FREE_POOL (0 VRAM allocation!)
    {
        let mut pool = REPLAY_FREE_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = pool.iter().position(|s| {
            s.w == w && s.h == h && s.d_fmt == d_dsv_fmt && s.d_res_fmt == d_typeless && s.mrt_fmts == mrt_fmts
        }) {
            return Some(pool.swap_remove(idx));
        }
        if !pool.is_empty() {
            let dropped = pool.len() as u32;
            pool.clear();
            let _ = REPLAY_ALLOCATED.fetch_update(AcqRel, Acquire, |v| Some(v.saturating_sub(dropped)));
        }
    }

    if REPLAY_ALLOCATED.load(Acquire) >= 3 {
        return None;
    }

    let mrt_cnt = rtv_infos.len();
    let make_depth_copy = || -> Option<ID3D12Resource> {
        create_tex2d(dev, w, h, 1, d_typeless, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_COPY_DEST)
    };
    let d_pre = make_depth_copy()?;
    let d_a = make_depth_copy()?;
    let d_b = make_depth_copy()?;
    let c_pre0 = if mrt_cnt >= 1 {
        Some(create_tex2d(dev, w, h, 1, mrt_fmts[0].0, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)?)
    } else {
        None
    };
    let mut c_a: Vec<ID3D12Resource> = Vec::with_capacity(mrt_cnt);
    let mut c_b: Vec<ID3D12Resource> = Vec::with_capacity(mrt_cnt);
    for &(rf, _) in &mrt_fmts {
        c_a.push(create_tex2d(dev, w, h, 1, rf, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)?);
        c_b.push(create_tex2d(dev, w, h, 1, rf, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)?);
    }

    let dsv_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })
        .ok()?;
    let dsv_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
    let dsv_h = |idx: usize| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut hh = dsv_heap.GetCPUDescriptorHandleForHeapStart();
        hh.ptr += idx * (dsv_inc as usize);
        hh
    };
    let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: d_dsv_fmt,
        ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
        Flags: D3D12_DSV_FLAG_NONE,
        Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 } },
    };
    dev.CreateDepthStencilView(&d_a, Some(&dsv_desc), dsv_h(0));
    dev.CreateDepthStencilView(&d_b, Some(&dsv_desc), dsv_h(1));

    let rtv_heap: Option<ID3D12DescriptorHeap> = if mrt_cnt > 0 {
        let rh: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: (mrt_cnt * 2) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .ok()?;
        let rtv_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let base = rh.GetCPUDescriptorHandleForHeapStart();
        for i in 0..mrt_cnt {
            let ha = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + i * (rtv_inc as usize) };
            let hb = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + (mrt_cnt + i) * (rtv_inc as usize) };
            let rd = D3D12_RENDER_TARGET_VIEW_DESC {
                Format: mrt_fmts[i].1,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_RTV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            dev.CreateRenderTargetView(&c_a[i], Some(&rd), ha);
            dev.CreateRenderTargetView(&c_b[i], Some(&rd), hb);
        }
        Some(rh)
    } else {
        None
    };

    let uav_out = create_buf(dev, 64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let zero_stg = create_buf(dev, 64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    {
        let mut zp: *mut c_void = core::ptr::null_mut();
        if zero_stg.Map(0, None, Some(&mut zp)).is_ok() && !zp.is_null() {
            core::ptr::write_bytes(zp.cast::<u8>(), 0, 64);
            zero_stg.Unmap(0, None);
        }
    }
    let cmp_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 16,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
        .ok()?;
    let cmp_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let ccpu = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut hh = cmp_heap.GetCPUDescriptorHandleForHeapStart();
        hh.ptr += (s as usize) * (cmp_inc as usize);
        hh
    };
    let make_tex_srv = |slot: u32, res: &ID3D12Resource, fmt: DXGI_FORMAT| {
        let mut sd = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        sd.Anonymous.Texture2D = D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() };
        dev.CreateShaderResourceView(res, Some(&sd), ccpu(slot));
    };
    make_tex_srv(0, &d_a, d_srv_fmt);
    make_tex_srv(1, &d_b, d_srv_fmt);
    make_tex_srv(2, &d_pre, d_srv_fmt);
    if let Some(ref cp0) = c_pre0 {
        make_tex_srv(3, &c_a[0], mrt_fmts[0].1);
        make_tex_srv(4, &c_b[0], mrt_fmts[0].1);
        make_tex_srv(5, cp0, mrt_fmts[0].1);
    } else {
        make_tex_srv(3, &d_pre, d_srv_fmt);
        make_tex_srv(4, &d_pre, d_srv_fmt);
        make_tex_srv(5, &d_pre, d_srv_fmt);
    }
    for m in 1..4usize {
        let s_a = (4 + m * 2) as u32;
        if m < mrt_cnt {
            make_tex_srv(s_a, &c_a[m], mrt_fmts[m].1);
            make_tex_srv(s_a + 1, &c_b[m], mrt_fmts[m].1);
        } else {
            make_tex_srv(s_a, &d_pre, d_srv_fmt);
            make_tex_srv(s_a + 1, &d_pre, d_srv_fmt);
        }
    }
    let mut ud = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    ud.Anonymous.Buffer = D3D12_BUFFER_UAV {
        FirstElement: 0,
        NumElements: 16,
        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
        ..Default::default()
    };
    dev.CreateUnorderedAccessView(&uav_out, None, Some(&ud), ccpu(12));

    REPLAY_ALLOCATED.fetch_add(1, AcqRel);
    Some(ReplayScratchSet {
        w,
        h,
        d_fmt: d_dsv_fmt,
        d_res_fmt: d_typeless,
        mrt_fmts,
        d_pre,
        d_a,
        d_b,
        c_pre0,
        c_a,
        c_b,
        dsv_heap,
        rtv_heap,
        cmp_heap,
        uav_out,
        zero_stg,
    })
}

/// Stage 2 (P02-01): Records independent dual-private-target replay (`Set A` original IB vs `Set B` VG owned IB)
/// + GPU bit-exact comparator `vg_replay_compare_cs` + fenced 32-byte readback using the bounded reusable pool!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn record_mode2_independent_replay(
    list_raw: *mut c_void,
    rec: &MeshAssetRecord,
    stage_id: u32,
    cbv_heap_raw: usize,
    orig_ib: &D3D12_INDEX_BUFFER_VIEW,
    rtv_handles: &[usize],
    dsv_handle: usize,
    args: &[u32; 5],
    iaib_original: unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW),
    drawidx_original: unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32),
    mutate_negative_control: bool,
) -> Option<u32> {
    // Strictly 1 replay per frame via atomic claim (prevents 3 worker threads consuming all 3 pool slots on 1 frame!).
    // Once a clearly visible stereo instance (left >= 64px && right >= 64px) is confirmed, pin replay to that exact instance!
    if stage_id != 6 || cbv_heap_raw == 0 || dsv_handle == 0 || rtv_handles.len() < 3 {
        return None;
    }
    let pin_key = rec.key.content_hash.max(1);
    let pinned = REPLAY_PINNED_VISIBLE_HASH.load(Acquire);
    if pinned != 0 {
        if pin_key != pinned {
            return None;
        }
    } else {
        if args[0] < 1200 {
            return None;
        }
        if REPLAY_REJECTED_HASHES.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&pin_key) {
            return None;
        }
    }
    if REPLAYS_THIS_FRAME.compare_exchange(0, 1, AcqRel, Acquire).is_err() {
        return None;
    }
    struct ReplayClaimGuard(bool);
    impl Drop for ReplayClaimGuard {
        fn drop(&mut self) {
            if self.0 {
                REPLAYS_THIS_FRAME.store(0, Release);
            }
        }
    }
    let mut claim_guard = ReplayClaimGuard(true);
    let gpu = rec.gpu.as_ref()?;
    let pipes = crate::virtual_geometry::get_gpu_pipelines()?;
    let raw_dev = crate::device_creation::game_objects::game_device();
    let dev = (!raw_dev.is_null())
        .then(|| ID3D12Device::from_raw_borrowed(&raw_dev))
        .flatten()?;
    let list = ID3D12GraphicsCommandList::from_raw_borrowed(&list_raw)?;
    let dinfo = lookup_target_desc(dsv_handle)?;
    let w = dinfo.width as u32;
    let h = dinfo.height;
    if w < 256 || h < 256 || w > 8192 || h > 8192 {
        return None;
    }

    let mut rtv_infos: Vec<TargetDescriptorInfo> = Vec::new();
    for &rh in rtv_handles.iter().take(4) {
        let Some(ri) = lookup_target_desc(rh) else {
            return None;
        };
        if ri.width != dinfo.width || ri.height != dinfo.height || !is_gbuffer_float_or_unorm(ri.format) {
            return None;
        }
        rtv_infos.push(ri);
    }
    let mrt_cnt = rtv_infos.len();
    if mrt_cnt < 3 {
        return None;
    }

    static LOGGED_FIRST: AtomicBool = AtomicBool::new(false);
    if !LOGGED_FIRST.swap(true, Relaxed) {
        let fmts: Vec<i32> = rtv_infos.iter().map(|r| r.format.0).collect();
        cvr_host::log!(
            "[virtual-geometry] Mode 2 replay first target: {}x{} d_fmt={} d_res={} mrts={:?} heap={:#X} idx={}\n",
            w, h, dinfo.format.0, dinfo.resource.GetDesc().Format.0, fmts, cbv_heap_raw, args[0]
        );
    }

    let scratch = acquire_replay_scratch(dev, w, h, &dinfo, &rtv_infos)?;
    let rb_out = create_buf(dev, 64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)?;

    let dsv_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
    let dsv_h = |idx: usize| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut hh = scratch.dsv_heap.GetCPUDescriptorHandleForHeapStart();
        hh.ptr += idx * (dsv_inc as usize);
        hh
    };
    let rtv_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    let mut rtvs_a = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 4];
    let mut rtvs_b = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 4];
    if let Some(ref rh) = scratch.rtv_heap {
        let base = rh.GetCPUDescriptorHandleForHeapStart();
        for i in 0..mrt_cnt {
            rtvs_a[i] = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + i * (rtv_inc as usize) };
            rtvs_b[i] = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base.ptr + (mrt_cnt + i) * (rtv_inc as usize) };
        }
    }
    let cmp_inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let cgpa = |s: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut hh = scratch.cmp_heap.GetGPUDescriptorHandleForHeapStart();
        hh.ptr += (s as u64) * (cmp_inc as u64);
        hh
    };

    let _internal = cvr_host::probe::Internal::new();
    let is_d32s8 = scratch.d_res_fmt == DXGI_FORMAT_R32G8X24_TYPELESS;
    let d_src_desc = dinfo.resource.GetDesc();
    let d_src_plane1 = (d_src_desc.MipLevels as u32).max(1) * (d_src_desc.DepthOrArraySize as u32).max(1);

    // 1. Copy current pre-draw live targets via CopyTextureRegion (immune to mip/array mismatches!)
    let mut b_snap = Vec::with_capacity(1 + mrt_cnt);
    b_snap.push(transition_res(&dinfo.resource, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    for ri in &rtv_infos {
        b_snap.push(transition_res(&ri.resource, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_snap);

    copy_tex2d_sub(list, &scratch.d_pre, 0, &dinfo.resource, 0);
    copy_tex2d_sub(list, &scratch.d_a, 0, &dinfo.resource, 0);
    copy_tex2d_sub(list, &scratch.d_b, 0, &dinfo.resource, 0);
    if is_d32s8 {
        copy_tex2d_sub(list, &scratch.d_a, 1, &dinfo.resource, d_src_plane1);
        copy_tex2d_sub(list, &scratch.d_b, 1, &dinfo.resource, d_src_plane1);
    }
    if let Some(ref cp0) = scratch.c_pre0 {
        copy_tex2d_sub(list, cp0, 0, &rtv_infos[0].resource, 0);
    }
    for i in 0..mrt_cnt {
        copy_tex2d_sub(list, &scratch.c_a[i], 0, &rtv_infos[i].resource, 0);
        copy_tex2d_sub(list, &scratch.c_b[i], 0, &rtv_infos[i].resource, 0);
    }

    let mut b_draw = Vec::with_capacity(4 + mrt_cnt * 3);
    b_draw.push(transition_res(&dinfo.resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_draw.push(transition_res(&scratch.d_pre, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_draw.push(transition_res(&scratch.d_a, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_draw.push(transition_res(&scratch.d_b, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    if let Some(ref cp0) = scratch.c_pre0 {
        b_draw.push(transition_res(cp0, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    for i in 0..mrt_cnt {
        b_draw.push(transition_res(&rtv_infos[i].resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
        b_draw.push(transition_res(&scratch.c_a[i], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
        b_draw.push(transition_res(&scratch.c_b[i], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_draw);

    // 2. Branch A (Game Reference): bind Set A, engine original IB -> draw both eyes (view-instanced)!
    let dsv_a_h = dsv_h(0);
    list.OMSetRenderTargets(
        mrt_cnt as u32,
        if mrt_cnt > 0 { Some(rtvs_a.as_ptr()) } else { None },
        false,
        Some(&dsv_a_h),
    );
    iaib_original(list_raw, orig_ib);
    drawidx_original(list_raw, args[0], args[1], args[2], args[3] as i32, args[4]);

    // 3. Branch B (VG Owned IB): bind Set B, VG's independent exact_ib -> draw both eyes!
    let dsv_b_h = dsv_h(1);
    list.OMSetRenderTargets(
        mrt_cnt as u32,
        if mrt_cnt > 0 { Some(rtvs_b.as_ptr()) } else { None },
        false,
        Some(&dsv_b_h),
    );
    iaib_original(list_raw, &gpu.exact_ib_view);
    let vg_indices = if mutate_negative_control && args[0] >= 6 {
        ((args[0] / 6) * 3).max(3)
    } else {
        args[0]
    };
    drawidx_original(list_raw, vg_indices, args[1], 0, args[3] as i32, args[4]);

    // 4. Transition Set A & Set B to SRV, zero uav_out, and run GPU Bit-Exact Comparator!
    let mut b_cmp = Vec::with_capacity(3 + mrt_cnt * 2);
    b_cmp.push(transition_res(&scratch.d_a, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_cmp.push(transition_res(&scratch.d_b, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_cmp.push(transition_res(&scratch.uav_out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    for i in 0..mrt_cnt {
        b_cmp.push(transition_res(&scratch.c_a[i], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
        b_cmp.push(transition_res(&scratch.c_b[i], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_cmp);

    list.CopyBufferRegion(&scratch.uav_out, 0, &scratch.zero_stg, 0, 64);
    let b_z1 = [transition_res(&scratch.uav_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
    list.ResourceBarrier(&b_z1);

    list.SetDescriptorHeaps(&[Some(scratch.cmp_heap.clone())]);
    list.SetComputeRootSignature(&pipes.rs_replay_compare);
    list.SetPipelineState(&pipes.pso_replay_compare);
    let rc: [u32; 4] = [w, h, w / 2, mrt_cnt as u32];
    list.SetComputeRoot32BitConstants(0, 4, rc.as_ptr().cast(), 0);
    list.SetComputeRootDescriptorTable(1, cgpa(0));
    list.SetComputeRootDescriptorTable(2, cgpa(12));
    list.Dispatch((w + 7) / 8, (h + 7) / 8, 1);

    let b_rb = [transition_res(&scratch.uav_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
    list.ResourceBarrier(&b_rb);
    list.CopyBufferRegion(&rb_out, 0, &scratch.uav_out, 0, 32);

    // Return ALL reusable scratch textures cleanly to COPY_DEST and uav_out to COMMON for next reuse!
    let mut b_reset = Vec::with_capacity(5 + mrt_cnt * 2);
    b_reset.push(transition_res(&scratch.d_pre, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_reset.push(transition_res(&scratch.d_a, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_reset.push(transition_res(&scratch.d_b, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    b_reset.push(transition_res(&scratch.uav_out, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    if let Some(ref cp0) = scratch.c_pre0 {
        b_reset.push(transition_res(cp0, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    for i in 0..mrt_cnt {
        b_reset.push(transition_res(&scratch.c_a[i], D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
        b_reset.push(transition_res(&scratch.c_b[i], D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES));
    }
    list.ResourceBarrier(&b_reset);

    // 5. Restore engine's original IB + original RTV/DSV!
    iaib_original(list_raw, orig_ib);
    let orig_rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = rtv_handles
        .iter()
        .map(|&p| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: p })
        .collect();
    let orig_dsv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_handle };
    list.OMSetRenderTargets(
        orig_rtvs.len() as u32,
        if orig_rtvs.is_empty() { None } else { Some(orig_rtvs.as_ptr()) },
        false,
        Some(&orig_dsv),
    );

    let slot_id = NEXT_SLOT_ID.fetch_add(1, Relaxed);
    REPLAY_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
        slot_id,
        ReplayReadbackSlot {
            mesh_hash: rec.key.content_hash,
            pin_key,
            rb_buf: rb_out,
            scratch,
        },
    );
    claim_guard.0 = false;
    Some(slot_id)
}

/// Live Mode 4 & Mode 5 GPU Cull + DAG LOD + Streaming + Foveation + ExecuteIndirect / DispatchMesh / VisBuffer!
/// Returns `Some(stats_slot_id)` if VG genuinely recorded the replacement draw on `list` (caller skips engine draw!).
/// Note: Caller MUST restore engine descriptor heaps + graphics root + twin PSO + viewports/scissors if `Some` returned.
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn execute_mode4_5_gpu_draw(
    list_raw: *mut c_void,
    rec: &Arc<MeshAssetRecord>,
    mode: u32,
    backend: i32,
    depth_source: u32,
    streaming: bool,
    foveation: bool,
    error_px: f32,
    frame_id: u64,
    orig_ib: &D3D12_INDEX_BUFFER_VIEW,
    vb0_va: u64,
    vb7: &D3D12_VERTEX_BUFFER_VIEW,
    table1_gpu: u64,
    bound_heaps: [usize; 2],
    pos_dxgi_format: u32,
    stage_id: u32,
    is_stage3_depth: bool,
    front_ccw: bool,
    logical_tris: u64,
    dsv_handle: usize,
    args: &[u32; 5],
    iaib_original: unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW),
    indirect_original: usize,
    restore_engine_graphics: impl FnOnce(),
) -> Option<u32> {
    if bound_heaps[0] == 0 && bound_heaps[1] == 0 {
        static LOG_NO_HEAP: AtomicBool = AtomicBool::new(false);
        if !LOG_NO_HEAP.swap(true, Relaxed) {
            cvr_host::log!("[virtual-geometry] Mode 4/5 fallback: no bound descriptor heap\n");
        }
        return None;
    }
    let gpu = rec.gpu.as_ref()?;
    let pipes = crate::virtual_geometry::get_gpu_pipelines()?;
    let raw_dev = crate::device_creation::game_objects::game_device();
    let dev = (!raw_dev.is_null())
        .then(|| ID3D12Device::from_raw_borrowed(&raw_dev))
        .flatten()?;
    let list = ID3D12GraphicsCommandList::from_raw_borrowed(&list_raw)?;

    // Require live latched REDengine L/R eye cameras AND readable instance world matrix + b5 dequant (zero false culls!)
    let live_eyes = crate::virtual_geometry::frame::snapshot_live_eyes(
        crate::virtual_geometry::test_gaze_yaw_x10(),
        crate::virtual_geometry::test_gaze_pitch_x10(),
    );
    if !live_eyes.valid {
        static LOG_NO_EYES: AtomicBool = AtomicBool::new(false);
        if !LOG_NO_EYES.swap(true, Relaxed) {
            cvr_host::log!("[virtual-geometry] Mode 4/5 fallback: live_eyes not latched yet\n");
        }
        return None;
    }
    let submesh_qkey = (vb0_va, orig_ib.BufferLocation, args[2], args[0], args[3] as i32);
    let (inst, qs, qo, raw48) = read_live_instance_transform(
        dev,
        submesh_qkey,
        vb7,
        args[4],
        args[1] == 1,
        table1_gpu,
        bound_heaps,
        pos_dxgi_format,
        front_ccw,
        live_eyes.origin_fixed,
        live_eyes.view_det,
        rec,
    )?;

    // Ultra-fast Global Scene path: check if this Stage 3 or Stage 6 backend-0 draw was ALREADY prepared by
    // this span's single 3-dispatch Global Scene GPU burst! ZERO compute, ZERO barriers, ZERO SetDescriptorHeaps,
    // ZERO restore_engine_graphics() — ONLY IASetIndexBuffer + ExecuteIndirect + IASetIndexBuffer!
    if (stage_id == 3 || stage_id == 6) && args[1] == 1 && backend == 0 && crate::virtual_geometry::upstream_enabled() {
        if let Some((rslot, ginst_id, up_slot, ggpu)) = crate::virtual_geometry::global_scene::try_consume_prepared_draw(
            list_raw,
            rec.key.content_hash,
            raw48,
            args[4],
            orig_ib,
            pipes,
            iaib_original,
            indirect_original,
        ) {
            let slot_id = NEXT_SLOT_ID.fetch_add(1, Relaxed);
            VG_STATS_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
                slot_id,
                VgStatsReadbackSlot {
                    mesh: rec.clone(),
                    backend: 0,
                    instance_count: args[1].max(1),
                    did_mesh_dispatch: false,
                    did_vis_pass: false,
                    has_page_reqs: false,
                    upstream_slot_idx: up_slot,
                    global_rb: Some((ggpu, rslot, ginst_id)),
                    rb_ring: None,
                    rb_counters_fallback: None,
                    _keep: Vec::new(),
                    _keep_heaps: Vec::new(),
                },
            );
            return Some(slot_id);
        }
    }

    // Early GPU-Driven Upstream Learning: register this static instance persistently (IDA-verified PersistentKey!)
    let upstream_slot_idx = if crate::virtual_geometry::upstream_enabled() {
        crate::virtual_geometry::upstream::learn_persistent_instance(
            rec,
            raw48,
            args[4],
            qs,
            qo,
            pos_dxgi_format,
            is_stage3_depth,
            front_ccw,
            logical_tris,
            frame_id,
        )
    } else {
        None
    };

    // Also register fully-resident instances in the Single-Pass Global Scene GPU Pool (Stage 3 & Stage 6)!
    let is_partial_stream_mesh = mode >= 5 && streaming && !gpu.all_pages_resident.load(Acquire);
    if (stage_id == 3 || stage_id == 6) && args[1] == 1 && !is_partial_stream_mesh && crate::virtual_geometry::upstream_enabled() {
        crate::virtual_geometry::global_scene::register_instance(
            rec,
            raw48,
            qs,
            qo,
            front_ccw,
            args[4],
            stage_id,
            upstream_slot_idx,
            frame_id,
        );
    }

    // Build live independent L/R Stereo Hi-Z pyramid strictly on Stage 6 Main G-Buffer (guaranteed DEPTH_WRITE!)
    let hiz_ready = if mode >= 4 && depth_source >= 1 && dsv_handle != 0 && stage_id == 6 {
        if LAST_HIZ_FRAME.load(Acquire) == frame_id {
            HIZ_READY_FAST.load(Acquire)
        } else {
            build_live_hiz_once_per_frame(list, pipes, dev, dsv_handle, frame_id)
        }
    } else {
        HIZ_READY_FAST.load(Acquire)
    };

    // Early GPU-Driven Batched Scene Visibility (once per frame right after Stereo Hi-Z builds!)
    if crate::virtual_geometry::upstream_enabled() && hiz_ready && !is_stage3_depth {
        let _ = crate::virtual_geometry::upstream::run_batched_scene_vis_and_depth_mega(
            list_raw, pipes, dev, &live_eyes, mode, foveation, error_px, frame_id,
            false, orig_ib, iaib_original, indirect_original,
        );
    }

    // Early GPU-Driven Single-Pass Global Scene Compute Burst (3 dispatches for ALL persistent draws in this span!):
    // Replaces ~50-214 per-mesh barriers/copies/dispatches/restores with ONE 3-dispatch global GPU burst + ONE restore_engine_graphics()!
    if (stage_id == 3 || stage_id == 6)
        && args[1] == 1
        && backend == 0
        && !is_partial_stream_mesh
        && crate::virtual_geometry::upstream_enabled()
        && crate::virtual_geometry::global_scene::has_instance(rec.key.content_hash, raw48, args[4], stage_id)
    {
        if let Some(cands) = crate::virtual_geometry::upstream::take_span_prebatch_candidates() {
            if crate::virtual_geometry::global_scene::try_run_global_pass_for_span(
                list_raw,
                pipes,
                dev,
                &live_eyes,
                stage_id,
                mode,
                foveation,
                error_px,
                hiz_ready,
                frame_id,
                &cands,
            ) {
                restore_engine_graphics();
                if let Some((rslot, ginst_id, up_slot, ggpu)) = crate::virtual_geometry::global_scene::try_consume_prepared_draw(
                    list_raw,
                    rec.key.content_hash,
                    raw48,
                    args[4],
                    orig_ib,
                    pipes,
                    iaib_original,
                    indirect_original,
                ) {
                    let slot_id = NEXT_SLOT_ID.fetch_add(1, Relaxed);
                    VG_STATS_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        slot_id,
                        VgStatsReadbackSlot {
                            mesh: rec.clone(),
                            backend: 0,
                            instance_count: 1,
                            did_mesh_dispatch: false,
                            did_vis_pass: false,
                            has_page_reqs: false,
                            upstream_slot_idx: up_slot,
                            global_rb: Some((ggpu, rslot, ginst_id)),
                            rb_ring: None,
                            rb_counters_fallback: None,
                            _keep: Vec::new(),
                            _keep_heaps: Vec::new(),
                        },
                    );
                    return Some(slot_id);
                }
                return None; // Safe fallback to untouched stock draw if draw #0 wasn't in prepared list
            }
        }
    }

    // Update mesh's Hi-Z SRV descriptors (slots 22 & 23) ONLY when HIZ_GEN changes (0 mutex lock in steady state!)
    let (hiz_w, hiz_h, hiz_mips) = if hiz_ready {
        let cur_gen = HIZ_GEN.load(Acquire);
        if gpu.hiz_bound_gen.load(Acquire) != cur_gen {
            let guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref st) = *guard {
                if gpu.hiz_bound_gen.swap(cur_gen, AcqRel) != cur_gen {
                    let cpu_h = |slot: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
                        let mut h = gpu.srv_uav_heap.GetCPUDescriptorHandleForHeapStart();
                        h.ptr += ((gpu.heap_base_slot + slot) as usize) * (gpu.cbv_srv_uav_inc as usize);
                        h
                    };
                    let mut sd = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_FLOAT,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        ..Default::default()
                    };
                    sd.Anonymous.Texture2D = D3D12_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: st.hiz_mips as u32,
                        PlaneSlice: 0,
                        ResourceMinLODClamp: 0.0,
                    };
                    dev.CreateShaderResourceView(&st.hiz_l, Some(&sd), cpu_h(22));
                    dev.CreateShaderResourceView(&st.hiz_r, Some(&sd), cpu_h(23));
                }
            }
        }
        let packed = HIZ_DIMS_FAST.load(Acquire);
        ((packed >> 32) as u32, ((packed >> 16) & 0xFFFF) as u32, (packed & 0xFFFF) as u32)
    } else {
        (0, 0, 0)
    };

    // Build all `args[1]` instances for multi-instance union culling (zero false culls on instanced props!)
    let draw_inst_cnt = args[1].max(1) as usize;
    if draw_inst_cnt > MAX_MULTI_INSTS {
        return None; // Safe stock fallback for >32-instance batches
    }
    let mut inst_arr = [VgInstance::default(); MAX_MULTI_INSTS];
    inst_arr[0] = inst;
    if draw_inst_cnt > 1 {
        let stride = vb7.StrideInBytes as usize;
        let base_off = (args[4] as u64).checked_mul(stride as u64)?;
        let total_vb7 = (draw_inst_cnt as u64).checked_mul(stride as u64)?;
        if base_off.checked_add(total_vb7)? > vb7.SizeInBytes as u64 || stride > 256 {
            return None;
        }
        let mut batch = [0u8; MAX_MULTI_INSTS * 256];
        let slice = &mut batch[..draw_inst_cnt * stride];
        if !buffers::read_engine_upload_bytes(vb7.BufferLocation + base_off, slice) {
            return None;
        }
        for k in 1..draw_inst_cnt {
            let mut r48 = [0u8; 48];
            r48.copy_from_slice(&slice[k * stride..k * stride + 48]);
            inst_arr[k] = build_vg_instance_from_raw48(&r48, qs, qo, front_ccw, live_eyes.origin_fixed, live_eyes.view_det, rec)?;
        }
    }

    // Build VgFrameConstants with exact live REDengine L/R eyes + gaze + unified IB offset
    let mut flags = FRAME_FLAG_REVERSE_Z | FRAME_FLAG_FRUSTUM | FRAME_FLAG_CONE;
    if hiz_ready && stage_id == 6 {
        flags |= FRAME_FLAG_HIZ;
    }
    if mode >= 5 {
        flags |= FRAME_FLAG_LOD;
        if foveation {
            flags |= FRAME_FLAG_FOVEATION;
        }
    }
    if draw_inst_cnt > 1 {
        flags |= FRAME_FLAG_MULTI_INST_UNION;
    }
    let flags = crate::virtual_geometry::cull_flags(flags);
    let max_lv = if mode >= 5 { rec.header.max_dag_level.min(7) } else { 0 };
    let base_fc = VgFrameConstants {
        eyes: live_eyes.eyes,
        error_threshold_px: error_px.clamp(0.10, 4.0),
        fovea_inner_rad: 0.14,
        fovea_outer_rad: 0.52,
        fovea_max_scale: 4.0,
        instance_count: draw_inst_cnt as u32,
        cluster_count: rec.header.cluster_count,
        group_count: rec.header.group_count,
        dag_level: 0,
        hiz_width: hiz_w,
        hiz_height: hiz_h,
        hiz_mips,
        flags,
        hiz_epsilon: 2e-4,
        sw_raster_max_px: 20.0,
        max_visible_clusters: rec.header.cluster_count + 16,
        max_output_indices: gpu.orig_index_count + 128,
        max_page_requests: 64,
        frame_index: frame_id as u32,
        page_table_version: 1,
        compact_ib_start_index: gpu.orig_index_count,
    };

    // Zero-allocation DrawScratchRing staging layout (CB_FRAME_STRIDE = 768B >= 640B VgFrameConstants!):
    //   [0..256)          : zeros (counters / page_req_cnt / mesh_args)
    //   [256..512)        : safe fallback VgDrawIndexedArgs
    //   [512..7680)       : up to 32 x VgInstance (224B each = 7168B)
    //   [7680..13824)     : 8 x 768B VgFrameConstants slots (dag_level 0..=max_lv)
    //   [13824..24576)    : zeros for buf_group_refined & buf_vis_clusters
    let insts_bytes = draw_inst_cnt * core::mem::size_of::<VgInstance>();
    let grp_zero_bytes = (rec.header.group_count.max(1) as u64) * 4;
    let vis_zero_bytes = ((rec.header.cluster_count.max(1) + 16) as u64) * (core::mem::size_of::<VgVisibleCluster>() as u64);
    let zero_tail = grp_zero_bytes.max(vis_zero_bytes).max(256);
    let stg_bytes = (ZERO_TAIL_OFFSET as u64) + zero_tail;
    let fb_args = VgDrawIndexedArgs {
        index_count_per_instance: gpu.orig_index_count,
        instance_count: args[1],
        start_index_location: 0, // Untouched fallback region [0..orig_index_count)!
        base_vertex_location: 0, // Fallback u32 indices already include base_vertex!
        start_instance_location: args[4],
    };
    let ring = get_or_create_draw_ring(dev)?;
    let rslot = DRAW_RING_CURSOR.fetch_add(1, Relaxed) & (DRAW_RING_SLOTS - 1);
    let mut keep_extra: Vec<ID3D12Resource> = Vec::new();
    let (stg_res_ref, stg_base_off): (&ID3D12Resource, u64) = if stg_bytes <= DRAW_RING_UP_STRIDE as u64 {
        let dst = ring.up_ptr.add(rslot * DRAW_RING_UP_STRIDE);
        core::ptr::write_bytes(dst, 0, stg_bytes as usize);
        core::ptr::copy_nonoverlapping((&raw const fb_args).cast::<u8>(), dst.add(256), core::mem::size_of::<VgDrawIndexedArgs>());
        core::ptr::copy_nonoverlapping(inst_arr.as_ptr().cast::<u8>(), dst.add(INSTS_OFFSET), insts_bytes);
        for lv in 0..=max_lv {
            let mut fc_lv = base_fc;
            fc_lv.dag_level = lv;
            core::ptr::copy_nonoverlapping(
                (&raw const fc_lv).cast::<u8>(),
                dst.add(CB_SLOTS_OFFSET + (lv as usize) * CB_FRAME_STRIDE),
                core::mem::size_of::<VgFrameConstants>(),
            );
        }
        (&ring.up_buf, (rslot * DRAW_RING_UP_STRIDE) as u64)
    } else {
        let stg_big = create_buf(dev, stg_bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let mut p: *mut c_void = core::ptr::null_mut();
        if stg_big.Map(0, None, Some(&mut p)).is_ok() && !p.is_null() {
            let dst = p.cast::<u8>();
            core::ptr::write_bytes(dst, 0, stg_bytes as usize);
            core::ptr::copy_nonoverlapping((&raw const fb_args).cast::<u8>(), dst.add(256), core::mem::size_of::<VgDrawIndexedArgs>());
            core::ptr::copy_nonoverlapping(inst_arr.as_ptr().cast::<u8>(), dst.add(INSTS_OFFSET), insts_bytes);
            for lv in 0..=max_lv {
                let mut fc_lv = base_fc;
                fc_lv.dag_level = lv;
                core::ptr::copy_nonoverlapping(
                    (&raw const fc_lv).cast::<u8>(),
                    dst.add(CB_SLOTS_OFFSET + (lv as usize) * CB_FRAME_STRIDE),
                    core::mem::size_of::<VgFrameConstants>(),
                );
            }
            stg_big.Unmap(0, None);
        }
        keep_extra.push(stg_big);
        (&keep_extra[0], 0)
    };
    let rb_base_off = (rslot * DRAW_RING_RB_STRIDE) as u64;
    let has_page_reqs = mode >= 5 && streaming;

    let gpu_h = |slot: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = gpu.srv_uav_heap.GetGPUDescriptorHandleForHeapStart();
        h.ptr += ((gpu.heap_base_slot + slot) as u64) * (gpu.cbv_srv_uav_inc as u64);
        h
    };

    let _internal = cvr_host::probe::Internal::new();

    // 1. All mesh buffers start in COMMON -> copy per-draw inst/fc/fallback/zeros in command-list order (ZERO CPU/GPU race!)
    let b_copy_in = [
        transition_res(&gpu.buf_instances, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cb_frame, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_counters, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_req_cnt, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_group_refined, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_copy_in);

    list.CopyBufferRegion(&gpu.buf_instances, 0, stg_res_ref, stg_base_off + INSTS_OFFSET as u64, insts_bytes as u64);
    list.CopyBufferRegion(&gpu.buf_cb_frame, 0, stg_res_ref, stg_base_off + CB_SLOTS_OFFSET as u64, ((max_lv as u64) + 1) * (CB_FRAME_STRIDE as u64));
    list.CopyBufferRegion(&gpu.buf_counters, 0, stg_res_ref, stg_base_off, 256);
    list.CopyBufferRegion(&gpu.buf_page_req_cnt, 0, stg_res_ref, stg_base_off, 64);
    list.CopyBufferRegion(&gpu.buf_draw_args, 0, stg_res_ref, stg_base_off + 256, core::mem::size_of::<VgDrawIndexedArgs>() as u64);
    list.CopyBufferRegion(&gpu.buf_mesh_args, 0, stg_res_ref, stg_base_off, 4 * core::mem::size_of::<VgDispatchArgs>() as u64);
    list.CopyBufferRegion(&gpu.buf_group_refined, 0, stg_res_ref, stg_base_off + ZERO_TAIL_OFFSET as u64, grp_zero_bytes);
    list.CopyBufferRegion(&gpu.buf_vis_clusters, 0, stg_res_ref, stg_base_off + ZERO_TAIL_OFFSET as u64, vis_zero_bytes);

    let b_uav0 = [
        transition_res(&gpu.buf_instances, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cb_frame, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_counters, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_req_cnt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_group_refined, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_reqs, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_dedup, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_prev_culled, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_uav0);

    list.SetDescriptorHeaps(&[Some(gpu.srv_uav_heap.clone())]);
    list.SetComputeRootSignature(&pipes.rs_vg);

    // 2. Stage 6/7/8 GPU Top-Down Multi-Level DAG LOD Evaluation (from max_lv down to 0!)
    let cb_base_va = gpu.buf_cb_frame.GetGPUVirtualAddress();
    if mode >= 5 && rec.header.group_count > 0 {
        list.SetPipelineState(&pipes.pso_dag_eval);
        list.SetComputeRootDescriptorTable(2, gpu_h(0));
        list.SetComputeRootDescriptorTable(3, gpu_h(8));
        let gx = (rec.header.group_count + 63) / 64;
        for lv in (0..=max_lv).rev() {
            list.SetComputeRootConstantBufferView(0, cb_base_va + (lv as u64) * (CB_FRAME_STRIDE as u64));
            list.Dispatch(gx, 1, 1);
            let ub = [uav_barrier(Some(&gpu.buf_group_refined))];
            list.ResourceBarrier(&ub);
        }
    }

    // 3. Stage 4 & 5 GPU Stereo Cull + Scatter Compact IB + Publish Indirect Args
    let b_gr_srv = [transition_res(&gpu.buf_group_refined, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
    list.ResourceBarrier(&b_gr_srv);

    list.SetComputeRootConstantBufferView(0, cb_base_va);
    list.SetPipelineState(&pipes.pso_cull);
    list.SetComputeRootDescriptorTable(2, gpu_h(16));
    list.SetComputeRootDescriptorTable(3, gpu_h(24));
    list.Dispatch((rec.header.cluster_count + 63) / 64, 1, 1);
    let ubs = [
        uav_barrier(Some(&gpu.buf_vis_clusters)),
        uav_barrier(Some(&gpu.buf_counters)),
    ];
    list.ResourceBarrier(&ubs);

    list.SetPipelineState(&pipes.pso_scatter);
    list.Dispatch(rec.header.cluster_count.max(1), 1, 1);
    let ub_ib = [uav_barrier(Some(&gpu.unified_ib))];
    list.ResourceBarrier(&ub_ib);

    list.SetPipelineState(&pipes.pso_publish);
    list.Dispatch(1, 1, 1);
    let ub_pub = [uav_barrier(Some(&gpu.buf_draw_args)), uav_barrier(Some(&gpu.buf_mesh_args))];
    list.ResourceBarrier(&ub_pub);

    // 4. Copy GPU-measured counters (+ page_reqs) into persistent DrawScratchRing readback slot!
    let b_rb = [
        transition_res(&gpu.buf_counters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_req_cnt, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_rb);
    list.CopyBufferRegion(&ring.rb_buf, rb_base_off, &gpu.buf_counters, 0, 64);
    list.CopyBufferRegion(&ring.rb_buf, rb_base_off + 64, &gpu.buf_page_req_cnt, 0, 32);
    if has_page_reqs {
        let brq = [transition_res(&gpu.buf_page_reqs, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
        list.ResourceBarrier(&brq);
        list.CopyBufferRegion(&ring.rb_buf, rb_base_off + 128, &gpu.buf_page_reqs, 0, 16 * core::mem::size_of::<VgPageRequest>() as u64);
        let brq2 = [transition_res(&gpu.buf_page_reqs, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
        list.ResourceBarrier(&brq2);
    } else {
        let brq2 = [transition_res(&gpu.buf_page_reqs, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
        list.ResourceBarrier(&brq2);
    }

    // 5. Execute real GPU geometry command for requested backend, then return ALL mesh buffers to COMMON!
    type IndirectFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64);
    let indirect_fn: IndirectFn = core::mem::transmute(indirect_original);
    let mut keep_heaps: Vec<ID3D12DescriptorHeap> = Vec::new();
    let mut did_mesh_dispatch = false;
    let mut did_vis_pass = false;

    let list_id = list_raw as usize;

    if backend == 1 {
        // Stage 9: Real ExecuteIndirect(DISPATCH_MESH) via ms_6_5 + SV_ViewID!
        //   - On Stage 3 Depth Prepass (0 RTVs, D32_S8X24): dispatch directly into live Stereo Depth Buffer (1 owner!).
        //   - On Stage 6 Main G-Buffer: run bounded real DISPATCH_MESH into matching 4-RTV+D32S8X24 stereo targets on
        //     one claimed list (0 cross-list races!), then restore engine PBR state & draw compacted IB via ExecuteIndirect!
        let pso_ms_depth = if front_ccw { &pipes.pso_mesh_depth_ccw } else { &pipes.pso_mesh_depth_cw };
        if is_stage3_depth {
            if let (Some(ref pso_md), Some(ref sig_ms)) = (pso_ms_depth, &pipes.sig_dispatch_mesh) {
                let b_ms0 = [
                    transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                ];
                list.ResourceBarrier(&b_ms0);
                list.SetGraphicsRootSignature(&pipes.rs_vg);
                list.SetPipelineState(pso_md);
                list.SetGraphicsRootConstantBufferView(0, cb_base_va);
                let mrc: [u32; 4] = [rec.header.cluster_count, 0, 0, 0];
                list.SetGraphicsRoot32BitConstants(1, 4, mrc.as_ptr().cast(), 0);
                list.SetGraphicsRootDescriptorTable(2, gpu_h(32));
                indirect_fn(list_raw, sig_ms.as_raw(), 1, gpu.buf_mesh_args.as_raw(), 0, core::ptr::null_mut(), 0);
                did_mesh_dispatch = true;
                let b_ms1 = [
                    transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                ];
                list.ResourceBarrier(&b_ms1);
                restore_engine_graphics();
            } else {
                restore_engine_graphics();
                let b_ei0 = [
                    transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                ];
                list.ResourceBarrier(&b_ei0);
                iaib_original(list_raw, &gpu.unified_ib_view);
                indirect_fn(list_raw, pipes.sig_draw_indexed.as_raw(), 1, gpu.buf_draw_args.as_raw(), 0, core::ptr::null_mut(), 0);
                let b_ei1 = [
                    transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                    transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                ];
                list.ResourceBarrier(&b_ei1);
                iaib_original(list_raw, orig_ib);
            }
        } else {
            let mut vis_in_srv = false;
            let mut margs_in_ind = false;
            if let (Some(ref pso_ms), Some(ref sig_ms)) = (&pipes.pso_mesh, &pipes.sig_dispatch_mesh) {
                let owner = MS_LIST_OWNER.load(Acquire);
                let claimed = owner == list_id
                    || (owner == 0 && MS_LIST_OWNER.compare_exchange(0, list_id, AcqRel, Acquire).is_ok());
                if claimed {
                    let ms_idx = MS_DRAWS_THIS_FRAME.fetch_add(1, Relaxed);
                    if ms_idx < 16 {
                    let need_init = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner()).is_none();
                    if need_init {
                        let _ = ensure_shared_stereo(dev, live_eyes.eye_width.max(512), live_eyes.eye_height.max(512));
                    }
                    let guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref st) = *guard {
                        let b_ms0 = [
                            transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                            transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                        ];
                        list.ResourceBarrier(&b_ms0);
                        vis_in_srv = true;
                        margs_in_ind = true;

                        let rtv_base = st.ms_rtv_heap.GetCPUDescriptorHandleForHeapStart();
                        let rtvs = [
                            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base.ptr },
                            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base.ptr + (st.ms_rtv_inc as usize) },
                            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base.ptr + 2 * (st.ms_rtv_inc as usize) },
                            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_base.ptr + 3 * (st.ms_rtv_inc as usize) },
                        ];
                        let dsv = st.ms_dsv_heap.GetCPUDescriptorHandleForHeapStart();
                        if ms_idx == 0 {
                            list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.0, 0, None);
                        }
                        list.OMSetRenderTargets(4, Some(rtvs.as_ptr()), false, Some(&dsv));
                        let mw = st.vis_w as f32;
                        let mh = st.vis_h as f32;
                        let vps = [
                            D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: mw, Height: mh, MinDepth: 0.0, MaxDepth: 1.0 },
                            D3D12_VIEWPORT { TopLeftX: mw, TopLeftY: 0.0, Width: mw, Height: mh, MinDepth: 0.0, MaxDepth: 1.0 },
                        ];
                        let scs = [
                            windows::Win32::Foundation::RECT { left: 0, top: 0, right: st.vis_w as i32, bottom: st.vis_h as i32 },
                            windows::Win32::Foundation::RECT { left: st.vis_w as i32, top: 0, right: (st.vis_w * 2) as i32, bottom: st.vis_h as i32 },
                        ];
                        list.RSSetViewports(&vps);
                        list.RSSetScissorRects(&scs);
                        list.SetGraphicsRootSignature(&pipes.rs_vg);
                        list.SetPipelineState(pso_ms);
                        list.SetGraphicsRootConstantBufferView(0, cb_base_va);
                        let mrc: [u32; 4] = [rec.header.cluster_count, 0, 0, 0];
                        list.SetGraphicsRoot32BitConstants(1, 4, mrc.as_ptr().cast(), 0);
                        list.SetGraphicsRootDescriptorTable(2, gpu_h(32));
                        indirect_fn(list_raw, sig_ms.as_raw(), 1, gpu.buf_mesh_args.as_raw(), 0, core::ptr::null_mut(), 0);
                        did_mesh_dispatch = true;
                    }
                    }
                }
            }
            // Restore native REDengine PBR material targets/PSO/tables and render compacted IB cleanly!
            restore_engine_graphics();
            let b_ei0 = [
                transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            ];
            list.ResourceBarrier(&b_ei0);
            iaib_original(list_raw, &gpu.unified_ib_view);
            indirect_fn(list_raw, pipes.sig_draw_indexed.as_raw(), 1, gpu.buf_draw_args.as_raw(), 0, core::ptr::null_mut(), 0);
            let b_ei1 = [
                transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
                transition_res(
                    &gpu.buf_vis_clusters,
                    if vis_in_srv { D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE } else { D3D12_RESOURCE_STATE_UNORDERED_ACCESS },
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                ),
                transition_res(
                    &gpu.buf_mesh_args,
                    if margs_in_ind { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT } else { D3D12_RESOURCE_STATE_UNORDERED_ACCESS },
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                ),
            ];
            list.ResourceBarrier(&b_ei1);
            iaib_original(list_raw, orig_ib);
        }
    } else if backend == 2 || backend == 3 {
        // Stages 10 & 11: Real 64-bit Visibility Buffer (HW-only OR Hybrid HW+SW) + Material Classify & Resolve
        // Bounded to 1 claimed command list per frame (up to 12 diverse draws sequentially -> 0 cross-list races!)
        // PLUS preserve native REDengine G-buffer output via ExecuteIndirect so game lighting stays 100% artifact-free!
        if stage_id == 6 {
            let owner = VIS_LIST_OWNER.load(Acquire);
            let claimed = owner == list_id
                || (owner == 0 && VIS_LIST_OWNER.compare_exchange(0, list_id, AcqRel, Acquire).is_ok());
            if claimed && VIS_DRAWS_THIS_FRAME.fetch_add(1, Relaxed) < 12 {
                if let Some(vh) = run_live_visbuffer_pass(
                    list,
                    pipes,
                    dev,
                    gpu,
                    rec.header.cluster_count.min(256).max(1),
                    &ring.rb_buf,
                    rb_base_off,
                    backend == 3,
                ) {
                    keep_heaps.push(vh);
                    did_vis_pass = true;
                }
            }
        }
        restore_engine_graphics();
        let b_ei0 = [
            transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b_ei0);
        iaib_original(list_raw, &gpu.unified_ib_view);
        indirect_fn(list_raw, pipes.sig_draw_indexed.as_raw(), 1, gpu.buf_draw_args.as_raw(), 0, core::ptr::null_mut(), 0);
        let b_ei1 = [
            transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b_ei1);
        iaib_original(list_raw, orig_ib);
    } else {
        // Modes 4 & 5 Backend 0: Restore engine's REAL twin PSO, twin root, material tables, and heaps,
        // bind VG's unified [fallback | compact] IB, and execute real ExecuteIndirect(DRAW_INDEXED)!
        restore_engine_graphics();
        let b_ei0 = [
            transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b_ei0);
        iaib_original(list_raw, &gpu.unified_ib_view);
        indirect_fn(list_raw, pipes.sig_draw_indexed.as_raw(), 1, gpu.buf_draw_args.as_raw(), 0, core::ptr::null_mut(), 0);
        let b_ei1 = [
            transition_res(&gpu.unified_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_mesh_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b_ei1);
        iaib_original(list_raw, orig_ib);
    }

    // Return remaining mesh state buffers to COMMON so next draw always sees deterministic COMMON!
    let b_end_common = [
        transition_res(&gpu.buf_instances, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cb_frame, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_counters, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_req_cnt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_group_refined, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_page_dedup, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_prev_culled, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_end_common);

    let slot_id = NEXT_SLOT_ID.fetch_add(1, Relaxed);
    VG_STATS_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(
        slot_id,
        VgStatsReadbackSlot {
            mesh: rec.clone(),
            backend,
            instance_count: args[1].max(1),
            did_mesh_dispatch,
            did_vis_pass,
            has_page_reqs,
            upstream_slot_idx,
            global_rb: None,
            rb_ring: Some((ring, rslot)),
            rb_counters_fallback: None,
            _keep: keep_extra,
            _keep_heaps: keep_heaps,
        },
    );
    Some(slot_id)
}

#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
unsafe fn run_live_visbuffer_pass(
    list: &ID3D12GraphicsCommandList,
    pipes: &VgGpuPipelines,
    dev: &ID3D12Device,
    gpu: &buffers::LiveMeshGpuBuffers,
    cluster_cap: u32,
    rb_counters: &ID3D12Resource,
    rb_base_off: u64,
    enable_sw_hybrid: bool,
) -> Option<ID3D12DescriptorHeap> {
    let (Some(ref pso_hw), Some(ref pso_sw), Some(ref pso_cls)) =
        (&pipes.pso_vis_hw, &pipes.pso_vis_sw, &pipes.pso_mat_classify)
    else {
        return None;
    };
    let need_init = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner()).is_none();
    if need_init {
        let _ = ensure_shared_stereo(dev, 960, 1024);
    }
    let guard = SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ref st) = *guard else {
        return None;
    };
    let vis_w = st.vis_w;
    let vis_h = st.vis_h;
    let vis_bytes = vis_w as u64 * vis_h as u64 * 8;

    // Allocate per-draw shader-visible heap (kept alive in VgStatsReadbackSlot until gfx_fence completes!)
    let vis_heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 24,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
        .ok()?;
    let vcpu = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = vis_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (s as usize) * (st.vis_inc as usize);
        h
    };
    let vgpu = |s: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = vis_heap.GetGPUDescriptorHandleForHeapStart();
        h.ptr += (s as u64) * (st.vis_inc as u64);
        h
    };
    let ccpu = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = st.vis_cpu_heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (s as usize) * (st.vis_inc as usize);
        h
    };
    // Create 6 direct SRVs into `vis_heap` slots 0..5 (NEVER CopyDescriptorsSimple from a SHADER_VISIBLE heap!)
    let make_vis_srv = |slot: u32, res: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: 0,
            NumElements: cnt.max(1),
            StructureByteStride: stride,
            Flags: D3D12_BUFFER_SRV_FLAG_NONE,
        };
        dev.CreateShaderResourceView(res, Some(&d), vcpu(slot));
    };
    make_vis_srv(0, &gpu.buf_instances, MAX_MULTI_INSTS as u32, core::mem::size_of::<VgInstance>() as u32);
    make_vis_srv(1, &gpu.buf_clusters, gpu.cluster_count, core::mem::size_of::<VgCluster>() as u32);
    make_vis_srv(2, &gpu.buf_vis_clusters, gpu.max_vis_clusters, core::mem::size_of::<VgVisibleCluster>() as u32);
    make_vis_srv(3, &gpu.buf_verts, gpu.vertex_count, core::mem::size_of::<VgVertex>() as u32);
    make_vis_srv(4, &gpu.buf_remap, gpu.remap_count, 4);
    {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: 0,
            NumElements: ((gpu.local_idx_bytes.max(4) + 3) / 4),
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
        dev.CreateShaderResourceView(&gpu.buf_local_idx, Some(&d), vcpu(5));
    }

    // Raw SRV of vis_l at slot 6, UAV of vis_l at 8, sw_stats at 9, mat_counts at 16, mat_pixels at 17
    let mut rsrv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ..Default::default()
    };
    rsrv.Anonymous.Buffer = D3D12_BUFFER_SRV {
        NumElements: (vis_bytes / 4) as u32,
        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        ..Default::default()
    };
    dev.CreateShaderResourceView(&st.buf_vis_l, Some(&rsrv), vcpu(6));

    let make_raw_uav = |slot: u32, r: &ID3D12Resource, bytes: u64| {
        let mut u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        u.Anonymous.Buffer = D3D12_BUFFER_UAV {
            NumElements: (bytes.max(4) / 4) as u32,
            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            ..Default::default()
        };
        dev.CreateUnorderedAccessView(r, None, Some(&u), vcpu(slot));
    };
    make_raw_uav(8, &st.buf_vis_l, vis_bytes);
    make_raw_uav(9, &st.buf_sw_stats, 64);
    make_raw_uav(16, &st.buf_mat_counts, 64);
    let mut mp_u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    mp_u.Anonymous.Buffer = D3D12_BUFFER_UAV {
        NumElements: vis_w * vis_h * 4,
        StructureByteStride: 4,
        ..Default::default()
    };
    dev.CreateUnorderedAccessView(&st.buf_mat_pixels, None, Some(&mp_u), vcpu(17));

    let mut md_u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        ..Default::default()
    };
    md_u.Anonymous.Buffer = D3D12_BUFFER_UAV {
        NumElements: 4,
        StructureByteStride: core::mem::size_of::<VgDispatchArgs>() as u32,
        ..Default::default()
    };
    dev.CreateUnorderedAccessView(&st.buf_mat_disp, None, Some(&md_u), vcpu(18));
    let make_tex_uav = |slot: u32, r: &ID3D12Resource, fmt: DXGI_FORMAT| {
        let mut u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        u.Anonymous.Texture2D = D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 };
        dev.CreateUnorderedAccessView(r, None, Some(&u), vcpu(slot));
    };
    make_tex_uav(19, &st.tex_vis_mrt0, DXGI_FORMAT_R32G32B32A32_FLOAT);
    make_tex_uav(20, &st.tex_vis_mrt1, DXGI_FORMAT_R32G32B32A32_FLOAT);
    make_tex_uav(21, &st.tex_vis_mrt2, DXGI_FORMAT_R32G32B32A32_FLOAT);
    make_tex_uav(22, &st.tex_vis_mrt3, DXGI_FORMAT_R16G16_FLOAT);
    make_tex_uav(23, &st.tex_vis_depth, DXGI_FORMAT_R32_FLOAT);

    // Transition shared vis buffers COMMON -> UAV and zero them cleanly via ClearUnorderedAccessViewUint!
    let b0 = [
        transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_vis_l, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_sw_stats, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_mat_counts, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_mat_pixels, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_mat_disp, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b0);
    list.SetDescriptorHeaps(&[Some(vis_heap.clone())]);

    let zeros = [0u32; 4];
    list.ClearUnorderedAccessViewUint(vgpu(8), ccpu(0), &st.buf_vis_l, &zeros, &[]);
    list.ClearUnorderedAccessViewUint(vgpu(9), ccpu(1), &st.buf_sw_stats, &zeros, &[]);
    list.ClearUnorderedAccessViewUint(vgpu(16), ccpu(2), &st.buf_mat_counts, &zeros, &[]);
    let ub_clr = [uav_barrier(Some(&st.buf_vis_l)), uav_barrier(Some(&st.buf_mat_counts))];
    list.ResourceBarrier(&ub_clr);

    // 1. HW VisBuffer pass
    list.SetGraphicsRootSignature(&pipes.rs_vg);
    list.SetPipelineState(pso_hw);
    list.SetGraphicsRootConstantBufferView(0, gpu.buf_cb_frame.GetGPUVirtualAddress());
    let hw_rc: [u32; 4] = [0, vis_w, vis_h, u32::from(enable_sw_hybrid)];
    list.SetGraphicsRoot32BitConstants(1, 4, hw_rc.as_ptr().cast(), 0);
    list.SetGraphicsRootDescriptorTable(2, vgpu(0));
    list.SetGraphicsRootDescriptorTable(3, vgpu(8));
    let vp = [D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: vis_w as f32, Height: vis_h as f32, MinDepth: 0.0, MaxDepth: 1.0 }];
    let sc = [windows::Win32::Foundation::RECT { left: 0, top: 0, right: vis_w as i32, bottom: vis_h as i32 }];
    list.RSSetViewports(&vp);
    list.RSSetScissorRects(&sc);
    list.OMSetRenderTargets(0, None, false, None);
    list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    list.DrawInstanced(124 * 3, cluster_cap, 0, 0);

    // 2. Stage 11 Hybrid Compute SW Micro-Triangle Rasterizer
    if enable_sw_hybrid {
        let ub = [uav_barrier(Some(&st.buf_vis_l))];
        list.ResourceBarrier(&ub);
        list.SetComputeRootSignature(&pipes.rs_vg);
        list.SetPipelineState(pso_sw);
        list.SetComputeRootConstantBufferView(0, gpu.buf_cb_frame.GetGPUVirtualAddress());
        let sw_rc: [u32; 4] = [0, vis_w, vis_h, cluster_cap];
        list.SetComputeRoot32BitConstants(1, 4, sw_rc.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(2, vgpu(0));
        list.SetComputeRootDescriptorTable(3, vgpu(8));
        list.Dispatch(cluster_cap, 1, 1);
    }

    // 3. Classify & count winning HW vs SW & resolved pixels + full analytical-derivative G-buffer resolve!
    let b_cls = [transition_res(&st.buf_vis_l, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
    list.ResourceBarrier(&b_cls);
    list.SetComputeRootSignature(&pipes.rs_vg);
    list.SetPipelineState(pso_cls);
    list.SetComputeRootConstantBufferView(0, gpu.buf_cb_frame.GetGPUVirtualAddress());
    let cls_rc: [u32; 4] = [0, vis_w, vis_h, 0xFFFF_FFFF];
    list.SetComputeRoot32BitConstants(1, 4, cls_rc.as_ptr().cast(), 0);
    list.SetComputeRootDescriptorTable(2, vgpu(0));
    list.SetComputeRootDescriptorTable(3, vgpu(16));
    list.Dispatch((vis_w + 7) / 8, (vis_h + 7) / 8, 1);

    if let Some(ref pso_res) = pipes.pso_mat_resolve_full {
        let ub_r = [uav_barrier(Some(&st.buf_mat_counts))];
        list.ResourceBarrier(&ub_r);
        list.SetPipelineState(pso_res);
        list.Dispatch((vis_w + 7) / 8, (vis_h + 7) / 8, 1);
    }

    let b_mc = [
        transition_res(&st.buf_mat_counts, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_vis_l, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_sw_stats, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_mat_pixels, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&st.buf_mat_disp, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_vis_clusters, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_mc);
    list.CopyBufferRegion(rb_counters, rb_base_off + 96, &st.buf_mat_counts, 0, 32);
    let b_mc2 = [transition_res(&st.buf_mat_counts, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)];
    list.ResourceBarrier(&b_mc2);
    Some(vis_heap)
}

pub fn on_swapchain_resize() {
    reset_gpu_state(false);
}

pub fn on_device_reset() {
    reset_gpu_state(true);
}

fn reset_gpu_state(clear_all_targets: bool) {
    LAST_HIZ_FRAME.store(0, Release);
    HIZ_READY_FAST.store(false, Release);
    HIZ_DIMS_FAST.store(0, Release);
    REPLAY_PINNED_VISIBLE_HASH.store(0, Release);
    REPLAY_REJECTED_HASHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if clear_all_targets {
        clear_target_descriptors();
    } else {
        clear_rtv_descriptors();
    }
    #[cfg(feature = "rust-build")]
    {
        COLD_RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        COLD_SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        BUILD_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
        PAGE_STREAM_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
        REPLAY_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        REPLAY_FREE_POOL.lock().unwrap_or_else(|e| e.into_inner()).clear();
        REPLAY_ALLOCATED.store(0, Release);
        VG_STATS_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        MESH_QUANT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *VG_GLOBAL_HEAP.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *SHARED_STEREO.lock().unwrap_or_else(|e| e.into_inner()) = None;
        SHARED_STEREO_RETIRED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *DRAW_RING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
