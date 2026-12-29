//! Virtual Geometry Subsystem for Cyberpunk VR (REDengine 2.51, Stages 0–12).
//!
//! Architecture & live controls (VG-251-v1):
//!   - `CyberpunkVR_VirtualGeometryMode`:
//!       0 = Stock REDengine (zero hot-path overhead unless tracing cohort)
//!       7 = GPU-driven indirect mesh batching & cluster-tree culling (`groups/mod.rs`, default off via `xr_virtual_geometry=0`)
//!       1 = Stage 1 Passive Observation (`mapping.jsonl` correlation & cohort census)
//!       2 = Stage 2 Exact Private Dual-Checkpoint Replay verification (`Set A` vs `Set B` + GPU bit compare)
//!       3 = Stage 3 Exact Owned-IB replacement without culling (`exact` / `force` / `restored`)
//!       4 = Stages 4–5 Stereo Independent L/R Hi-Z + Frustum + Cone Culling + ExecuteIndirect (`cull` / `cull2`)
//!       6 = per-instance LOD chains over the engine's own vertices for the whole main view (`lod/`): no GPU work inside
//!           the engine's command lists. Modes 1-5 are the earlier experiments, kept for their measurements.
//!       5 = Stages 6–11 Hierarchical Crack-Free DAG LOD + On-Disk `.cvg` Streaming + Eye-Tracked Foveation
//!           + selectable Backend (0=Indexed EI, 1=MeshShader `ms_6_5`, 2=VisBuffer HW, 3=Hybrid SW+HW).

#![allow(unsafe_op_in_unsafe_fn, unused_imports)]
pub mod admission;
pub mod buffers;
pub mod capture;
pub mod diagnostics;
pub mod dispatch;
#[cfg(feature = "rust-build")]
pub mod flight;
#[cfg(feature = "rust-build")]
pub mod heap_shadow;
pub mod frame;
pub mod frames;
pub mod global_scene;
pub mod groups;
pub mod identity;
pub mod live_gpu;
pub mod lod;
pub mod memory;
pub mod pages;
pub mod residency;
pub mod targets;
pub mod telemetry;
pub mod types;
pub mod upstream;

use admission::{AdmissionPolicy, RejectCode, DEFAULT_TARGET_PS_HASH, DEFAULT_TARGET_VS_HASH, RENDER_ELEMENTS_NODE_RVA};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::*};
use cvr_gpu::virtual_geometry::VgGpuPipelines;
use dispatch::{DispatchDecision, VgBackend};
use frame::FramePlan;
use identity::DrawBindingSnapshot;
use residency::PageResidencyManager;
use std::sync::{LazyLock, Mutex, OnceLock};
use telemetry::{RangeOutcomeKind, RangeToken};

// ---- Exported live runtime controls (listed in rust/exported-data.txt) ----

#[no_mangle]
pub static CyberpunkVR_VirtualGeometryMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryBackend: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryDepthSource: AtomicU32 = AtomicU32::new(1);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryStreaming: AtomicU32 = AtomicU32::new(1);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryBudgetMb: AtomicU32 = AtomicU32::new(512);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryFoveation: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryErrorPx: AtomicU32 = AtomicU32::new(50);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryForceFallback: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryCompatFlags: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryMappingDump: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTargetVs: AtomicU64 = AtomicU64::new(DEFAULT_TARGET_VS_HASH);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTargetPs: AtomicU64 = AtomicU64::new(DEFAULT_TARGET_PS_HASH);

// VG-251-v1 Trace, Verification & Negative-Control Exports
/// 1 = actively record per-frame JSONL (`frames/<case>.jsonl`) & primary range events (even in Mode 0 stock!).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTraceActive: AtomicU32 = AtomicU32::new(0);
/// Case index `0..14` matching `check_delivery.py::CASES` (`0=stock .. 14=hybrid`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTraceCase: AtomicU32 = AtomicU32::new(0);
/// Scene slot (`0` = primary scene, `1` = secondary coverage scene for `cull2`/`lod2`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTraceScene: AtomicU32 = AtomicU32::new(0);
/// Diagnostic control (P03-03): 1 = suppress VG's owned draw in Mode 3 to prove contribution vanishes (0 second owner).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryDebugSuppress: AtomicU32 = AtomicU32::new(0);
/// Modes 4 and 5 leave nothing out (bit 1 of the same: 2).
pub fn cull_flags(flags: u32) -> u32 {
    let off = CyberpunkVR_VirtualGeometryDebugSuppress.load(Relaxed) & 2 != 0;
    if off { flags & !(types::FRAME_FLAG_FRUSTUM | types::FRAME_FLAG_CONE | types::FRAME_FLAG_HIZ) } else { flags }
}
/// What was built is not published (bit 2: 4): every range has to stay the engine's.
pub fn unpublished() -> bool {
    CyberpunkVR_VirtualGeometryDebugSuppress.load(Relaxed) & 4 != 0
}
/// Diagnostic negative control (P02-01): 1 = mutate 1 triangle in Mode 2 Set B to prove bit comparator catches it.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryDebugReplayMutate: AtomicU32 = AtomicU32::new(0);
/// Controlled stationary-head eye-gaze yaw/pitch in tenths of a degree (0 = use live `eye_gaze::status()`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTestGazeYawX10: AtomicI32 = AtomicI32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTestGazePitchX10: AtomicI32 = AtomicI32::new(0);
/// 1 = Early GPU-Driven Upstream Path active (filters packets in 0x34EF0C0 above DrawIndexedInstanced).
/// Off since 2026-12-24: what it leaves out it leaves out by what earlier frames saw, and a ceiling the player stands under
/// was gone in half of the views. The late way draws the engine's picture; mode 7 is the one that takes work away early.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryUpstream: AtomicU32 = AtomicU32::new(0);

// ---- Runtime singletons ----

static FRAME_INDEX: AtomicU64 = AtomicU64::new(0);
static LAST_DISPATCH_RAYS_FRAME: AtomicU64 = AtomicU64::new(0);
static PREV_LOADING_SHOWN: AtomicBool = AtomicBool::new(false);
static EXE_VERIFIED_251: AtomicBool = AtomicBool::new(false);
static EXE_CHECKED: AtomicBool = AtomicBool::new(false);
static DEVICE_HEALTHY: AtomicBool = AtomicBool::new(true);

static GPU_PIPELINES: OnceLock<Option<VgGpuPipelines>> = OnceLock::new();
static CURRENT_FRAME: LazyLock<Mutex<FramePlan>> = LazyLock::new(|| Mutex::new(FramePlan::default()));
static RESIDENCY: LazyLock<Mutex<PageResidencyManager>> =
    LazyLock::new(|| Mutex::new(PageResidencyManager::new(512, 2048)));

#[inline(always)]
pub fn mode() -> u32 {
    CyberpunkVR_VirtualGeometryMode.load(Relaxed)
}

#[inline(always)]
pub fn trace_active() -> bool {
    LATCHED.load(Acquire) & LATCHED_TRACE != 0
}

/// The mode, ForceFallback and the trace of the frame that is drawn, taken together as the one before it was presented:
/// changed in the middle of a frame they would give one half of its draws to the engine and the other to the port, or count
/// one half.
static LATCHED: AtomicU32 = AtomicU32::new(0);
const LATCHED_FALLBACK: u32 = 1 << 31;
const LATCHED_TRACE: u32 = 1 << 30;
fn latch() {
    let bit = |on, bit| if on { bit } else { 0 };
    LATCHED.store(
        mode() & !(LATCHED_FALLBACK | LATCHED_TRACE)
            | bit(force_fallback_active(), LATCHED_FALLBACK)
            | bit(CyberpunkVR_VirtualGeometryTraceActive.load(Relaxed) != 0, LATCHED_TRACE),
        Release,
    );
}
/// (Modes 6 and 7 have a snapshot of their own for a frame: lod/mod.rs `begin_frame`.)
#[inline(always)]
pub fn frame_mode() -> u32 {
    LATCHED.load(Acquire) & !(LATCHED_FALLBACK | LATCHED_TRACE)
}
#[inline(always)]
pub fn frame_fallback() -> bool {
    LATCHED.load(Acquire) & LATCHED_FALLBACK != 0
}

#[inline(always)]
pub fn active() -> bool {
    matches!(frame_mode(), 1..=5) || trace_active()
}

pub fn test_gaze_yaw_x10() -> i32 {
    CyberpunkVR_VirtualGeometryTestGazeYawX10.load(Relaxed)
}

pub fn test_gaze_pitch_x10() -> i32 {
    CyberpunkVR_VirtualGeometryTestGazePitchX10.load(Relaxed)
}

#[inline(always)]
pub fn upstream_enabled() -> bool {
    CyberpunkVR_VirtualGeometryUpstream.load(Relaxed) != 0
}

#[inline(always)]
pub fn force_fallback_active() -> bool {
    CyberpunkVR_VirtualGeometryForceFallback.load(Relaxed) != 0
}

pub fn current_frame_meta() -> (u64, u64, i32, u32, u32) {
    let fp = *CURRENT_FRAME.lock().unwrap_or_else(|e| e.into_inner());
    (
        fp.frame_index.max(1),
        fp.scene_epoch,
        fp.backend as i32,
        CyberpunkVR_VirtualGeometryTraceCase.load(Relaxed),
        CyberpunkVR_VirtualGeometryTraceScene.load(Relaxed),
    )
}

/// Called from `list_detours/observers.rs` whenever `DispatchRays` runs (real RT/PT detection, P01-04).
#[inline]
pub fn note_dispatch_rays() {
    LAST_DISPATCH_RAYS_FRAME.store(FRAME_INDEX.load(Relaxed).max(1), Relaxed);
}

#[inline]
fn is_rt_or_pt_active(current_frame: u64) -> bool {
    let last = LAST_DISPATCH_RAYS_FRAME.load(Relaxed);
    last != 0 && current_frame.saturating_sub(last) <= 4
}

#[inline]
fn is_in_menu_or_loading() -> bool {
    #[cfg(feature = "rust-build")]
    {
        let menu = unsafe { crate::engine_stereo_sdk::cvr_engine_stereo_sdk_main_menus_up() > 0 };
        let loading = crate::engine_stereo::loading_shown();
        menu || loading
    }
    #[cfg(not(feature = "rust-build"))]
    {
        false
    }
}

/// Verifies REDengine 2.51 compatibility once (matching `virtual-geometry-ida-2.51.md` §3 & P01-01).
fn verify_exe_251() -> bool {
    if EXE_CHECKED.load(Acquire) {
        return EXE_VERIFIED_251.load(Relaxed);
    }
    #[cfg(feature = "rust-build")]
    let ok = {
        let base = unsafe { crate::stereo_shared::g_exe_base as u64 };
        let hooked_ok = unsafe { !crate::single_pass_probes::RENDER_PACKETS_ORIGINAL.is_null() };
        base != 0 && (hooked_ok || crate::code_tables::cvr_packets_prologue(base))
    };
    #[cfg(not(feature = "rust-build"))]
    let ok = true;

    EXE_VERIFIED_251.store(ok, Relaxed);
    EXE_CHECKED.store(true, Release);
    if ok {
        cvr_host::log!("[virtual-geometry] REDengine 2.51 verified (0x34EF0C0 detour active)\n");
    } else {
        cvr_host::log!("[virtual-geometry] EXE 2.51 check failed; VG path safely disabled\n");
    }
    ok
}

#[cfg(feature = "rust-build")]
pub(crate) fn get_gpu_pipelines() -> Option<&'static VgGpuPipelines> {
    GPU_PIPELINES
        .get_or_init(|| {
            use windows::core::Interface;
            use windows::Win32::Graphics::Direct3D12::ID3D12Device;
            let raw = crate::device_creation::game_objects::game_device();
            if raw.is_null() {
                return None;
            }
            let dev = unsafe { ID3D12Device::from_raw_borrowed(&raw) }?.clone();
            let pipes = unsafe { VgGpuPipelines::create(&dev) };
            if let Some(ref p) = pipes {
                cvr_host::log!(
                    "[virtual-geometry] GPU pipelines ready: SM {}.{}, VI={}, MS={}, SM66Atomics={}, MeshPSO={}, VisPSO={}, VRAM={}/{} MiB\n",
                    p.caps.shader_model_major,
                    p.caps.shader_model_minor,
                    p.caps.view_instancing_tier,
                    p.caps.mesh_shader_tier,
                    p.caps.sm66_int64_atomics,
                    p.pso_mesh.is_some(),
                    p.pso_vis_hw.is_some(),
                    p.caps.vram_usage_bytes >> 20,
                    p.caps.vram_budget_bytes >> 20
                );
            } else {
                cvr_host::log!("[virtual-geometry] GPU lacks SM 6.6; VG compute/visbuffer disabled (stock fallback active)\n");
            }
            pipes
        })
        .as_ref()
}

/// Called once per game Present (`swapchain.rs`) to latch immutable `FramePlan`, harvest GPU fence completions,
/// poll `eye_gaze.rs`, update VRAM telemetry, and publish the seqlock ABI v2 report.
pub fn on_frame_present() {
    latch();
    let m = frame_mode();
    let tr = trace_active();
    #[cfg(feature = "rust-build")]
    {
        flight::retune();
        lod::present(m);
        groups::present(m);
        targets::present();
    }
    if !active() {
        return;
    }

    let frame = FRAME_INDEX.fetch_add(1, AcqRel) + 1;
    let _ = verify_exe_251();
    live_gpu::begin_new_frame_budgets();
    live_gpu::trim_cbv_map_if_large();

    // Detect scene loading transitions -> bump scene_epoch cleanly (P12-02)
    #[cfg(feature = "rust-build")]
    {
        let loading = crate::engine_stereo::loading_shown();
        let was_loading = PREV_LOADING_SHOWN.swap(loading, Relaxed);
        if loading && !was_loading {
            telemetry::bump_scene_epoch();
        }
    }

    if CyberpunkVR_VirtualGeometryMappingDump.swap(0, AcqRel) != 0 {
        capture::begin_mapping_capture();
    }

    let backend = CyberpunkVR_VirtualGeometryBackend.load(Relaxed);
    let depth_source = CyberpunkVR_VirtualGeometryDepthSource.load(Relaxed);
    let streaming = CyberpunkVR_VirtualGeometryStreaming.load(Relaxed);
    let budget_mb = CyberpunkVR_VirtualGeometryBudgetMb.load(Relaxed);
    let foveation = CyberpunkVR_VirtualGeometryFoveation.load(Relaxed);
    let error_px_x100 = CyberpunkVR_VirtualGeometryErrorPx.load(Relaxed);
    let compat_flags = CyberpunkVR_VirtualGeometryCompatFlags.load(Relaxed);
    let force_fb = frame_fallback();
    let case_id = CyberpunkVR_VirtualGeometryTraceCase.load(Relaxed);
    let scene_slot = CyberpunkVR_VirtualGeometryTraceScene.load(Relaxed);

    // (frames drawn before the trace began are not its rows, whenever they are over)
    telemetry::with_ledger(|l| l.trace_since(tr, frame));
    // Harvest completed GPU fences & finalize completed creation frames (non-blocking!)
    #[cfg(feature = "rust-build")]
    unsafe {
        live_gpu::poll_gpu_completions(frame, tr);
        if m != 2 {
            live_gpu::release_replay_pool();
        }
    }

    // Latch new creation frame into token ledger (mode/backend/forceFallback frozen at frame boundary!)
    telemetry::with_ledger(|l| {
        if !tr {
            l.close_trace_files();
        }
        l.begin_frame(frame, case_id, scene_slot, m, backend as i32, force_fb);
    });

    #[cfg(feature = "rust-build")]
    let (vram_usage, vram_budget, ms_tier, vi_tier) = {
        let pipes = get_gpu_pipelines();
        let raw = crate::device_creation::game_objects::game_device();
        let (u, b) = if !raw.is_null() {
            use windows::core::Interface;
            use windows::Win32::Graphics::Direct3D12::ID3D12Device;
            unsafe {
                ID3D12Device::from_raw_borrowed(&raw)
                    .map_or((0, 0), |d| cvr_gpu::virtual_geometry::query_local_vram(d))
            }
        } else {
            (0, 0)
        };
        let (ms, vi) = pipes.map_or((0, 0), |p| (p.caps.mesh_shader_tier, p.caps.view_instancing_tier));
        (u, b, ms, vi)
    };
    #[cfg(not(feature = "rust-build"))]
    let (vram_usage, vram_budget, ms_tier, vi_tier) = (0u64, 0u64, 0u32, 0u32);

    let live_eyes = frame::snapshot_live_eyes(test_gaze_yaw_x10(), test_gaze_pitch_x10());
    upstream::on_frame_present(&live_eyes);
    {
        let mut res = RESIDENCY.lock().unwrap_or_else(|e| e.into_inner());
        res.set_budget_mb(budget_mb);
        let mut fp = CURRENT_FRAME.lock().unwrap_or_else(|e| e.into_inner());
        fp.frame_index = frame;
        fp.scene_epoch = telemetry::scene_epoch();
        fp.page_table_version = res.page_table_version;
        fp.mode = m;
        fp.backend = backend;
        fp.depth_source = depth_source;
        fp.foveation_enabled = foveation != 0;
        fp.error_threshold_px = (error_px_x100 as f32 * 0.01).clamp(0.10, 4.0);
        fp.vram_usage_bytes = vram_usage;
        fp.vram_budget_bytes = vram_budget;
        if live_eyes.valid {
            fp.eyes = live_eyes.eyes;
            fp.eye_width = live_eyes.eye_width;
            fp.eye_height = live_eyes.eye_height;
        }
    }

    diagnostics::bump_frame_planned(m, vram_usage >> 20, vram_budget >> 20, ms_tier, vi_tier);
    diagnostics::publish_report(
        m,
        backend,
        depth_source,
        streaming,
        foveation,
        error_px_x100,
        budget_mb,
        compat_flags,
        force_fb,
        u32::from(tr),
        case_id,
    );
}

#[inline]
pub fn on_packets_enter(node_rva: u32, stage_id: u32, view_side: i32, span_begin: u64, span_end: u64, broadcast: bool) {
    if !active() {
        return;
    }
    diagnostics::bump_packet_scope();
    let _ = capture::enter_packet_scope(node_rva, stage_id, view_side, span_begin, span_end, broadcast);
}

#[inline]
pub fn on_packets_leave() {
    if !active() {
        return;
    }
    capture::leave_packet_scope();
}

/// Called from `single_pass::cvr_single_pass_reset` when a command list is reset.
pub fn on_list_reset(list_ptr: usize) {
    if !active() {
        return;
    }
    live_gpu::on_list_reset_cancel_captures(list_ptr);
    telemetry::with_ledger(|l| l.on_list_reset(list_ptr));
}

/// Called from `ecl_table::after` right after `ExecuteCommandLists(queue, count, lists)`.
#[cfg(feature = "rust-build")]
pub unsafe fn on_execute_command_lists(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    if !active() {
        return;
    }
    live_gpu::on_execute_command_lists(queue, count, lists);
}

/// Final emission-point Virtual Geometry execution hook called inside `single_pass::broadcast_draw`
/// AFTER twin PSO, twin root, L/R camera tables, viewports, and scissors are bound!
///
/// Returns `true` iff VG genuinely took ownership and emitted the replacement draw (caller MUST skip
/// original draw -> strictly 1 owner!). Returns `false` if stock draw must execute.
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn execute_broadcast_draw(
    list: *mut c_void,
    list_gen: u64,
    node_rva: u32,
    eng_pso: usize,
    root_sig: usize,
    topology: i32,
    predication_active: bool,
    ib: &windows::Win32::Graphics::Direct3D12::D3D12_INDEX_BUFFER_VIEW,
    vb0: &windows::Win32::Graphics::Direct3D12::D3D12_VERTEX_BUFFER_VIEW,
    vb7: &windows::Win32::Graphics::Direct3D12::D3D12_VERTEX_BUFFER_VIEW,
    table0_gpu: u64,
    table18_gpu: u64,
    table1_gpu: u64,
    bound_heaps: [usize; 2],
    rtv_handles: &[usize],
    dsv_handle: usize,
    pos_dxgi_format: u32,
    pos_byte_offset: u32,
    front_ccw: bool,
    args: &[u32; 5],
    is_twin_single_pass: bool,
    cbr_original: usize,
    indirect_original: usize,
    iaib_original: Option<unsafe extern "system" fn(*mut c_void, *const windows::Win32::Graphics::Direct3D12::D3D12_INDEX_BUFFER_VIEW)>,
    drawidx_original: Option<unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32)>,
    restore_engine_graphics: impl FnOnce(),
) -> bool {
    if !active() {
        return false;
    }
    let fp = *CURRENT_FRAME.lock().unwrap_or_else(|e| e.into_inner());
    // (not the plan's, which stays as it was while the mode is 0 and nothing is traced)
    let m = frame_mode();
    let tr = trace_active();
    let force_fb = frame_fallback();
    let case_id = CyberpunkVR_VirtualGeometryTraceCase.load(Relaxed);
    let scene_slot = CyberpunkVR_VirtualGeometryTraceScene.load(Relaxed);
    let streaming = CyberpunkVR_VirtualGeometryStreaming.load(Relaxed) != 0;
    let compat_flags = CyberpunkVR_VirtualGeometryCompatFlags.load(Relaxed);
    let target_vs = CyberpunkVR_VirtualGeometryTargetVs.load(Relaxed);
    let target_ps = CyberpunkVR_VirtualGeometryTargetPs.load(Relaxed);

    let (vs_h, ps_h) = if eng_pso == 0 {
        (0, 0)
    } else {
        crate::census_pso::vs_ps_of(eng_pso as *mut c_void)
    };
    let scope = capture::current_packet_scope().unwrap_or_default();
    let eff_node = if node_rva != 0 { node_rva } else if scope.node_rva != 0 { scope.node_rva } else { RENDER_ELEMENTS_NODE_RVA };

    let snap = DrawBindingSnapshot {
        frame_id: fp.frame_index.max(1),
        list_ptr: list as usize,
        list_generation: list_gen,
        node_rva: eff_node,
        stage_id: scope.stage_id,
        view_side: scope.view_side,
        pso_ptr: eng_pso,
        root_sig_ptr: root_sig,
        vs_hash: vs_h,
        ps_hash: ps_h,
        topology,
        predication_active,
        ib_gpu_va: ib.BufferLocation,
        ib_size_bytes: ib.SizeInBytes,
        ib_format: ib.Format.0 as u32,
        vb0_gpu_va: vb0.BufferLocation,
        vb0_size_bytes: vb0.SizeInBytes,
        vb0_stride: vb0.StrideInBytes,
        index_count: args[0],
        instance_count: args[1],
        start_index: args[2],
        base_vertex: args[3] as i32,
        start_instance: args[4],
        packet_span_seq: scope.seq,
        packet_span_begin: scope.span_begin,
        packet_span_end: scope.span_end,
        broadcast_single_pass: is_twin_single_pass,
    };

    // Cohort check independent of active VG mode / ForceFallback (FORMAT.md: fixed cohort across all 15 windows!)
    let cohort_policy = AdmissionPolicy {
        mode: 3, // evaluate fixed cohort eligibility regardless of Mode=0 or ForceFallback!
        force_fallback: false,
        exe_verified_251: verify_exe_251(),
        device_healthy: DEVICE_HEALTHY.load(Relaxed),
        rt_or_pt_active: is_rt_or_pt_active(fp.frame_index),
        in_menu_or_loading: is_in_menu_or_loading(),
        target_vs_hash: target_vs,
        target_ps_hash: target_ps,
        compat_flags,
        min_indices: 96,
    };
    let in_cohort = admission::evaluate_admission(&snap, &cohort_policy) == RejectCode::Admitted;
    let logical_tris = ((args[0] / 3) as u64) * (args[1].max(1) as u64);

    if m == 0 {
        // Pure Stock Mode 0: zero GPU mutation! Only count fixed cohort when tracing stock window.
        if tr && in_cohort {
            telemetry::with_ledger(|l| {
                let rid = l.next_range_id();
                l.record_token(RangeToken {
                    range_id: rid,
                    frame_id: snap.frame_id,
                    scene_epoch: fp.scene_epoch,
                    list_ptr: snap.list_ptr,
                    list_gen,
                    mode: 0,
                    requested_backend: fp.backend as i32,
                    force_fallback: force_fb,
                    case_id,
                    scene_slot,
                    eligible_tris: logical_tris,
                    mesh_hash: 0,
                    outcome: RangeOutcomeKind::Stock {
                        observed: false,
                        forced_to_stock: false,
                        reject_code: RejectCode::ModeOff as u32,
                    },
                });
            });
        }
        return false;
    }

    let policy = AdmissionPolicy {
        mode: m,
        force_fallback: force_fb,
        ..cohort_policy
    };

    let (ms_ok, vb_ok) = get_gpu_pipelines().map_or((false, false), |p| {
        (p.caps.supports_mesh_shaders() && p.pso_mesh.is_some(), p.caps.supports_visbuffer_hybrid() && p.pso_vis_hw.is_some())
    });

    let decision = dispatch::evaluate_draw(
        &snap,
        table0_gpu,
        table18_gpu,
        &policy,
        VgBackend::from_u32(fp.backend),
        ms_ok,
        vb_ok,
    );

    let record_stock = |mesh_hash: u64, observed: bool, forced: bool, reject_code: u32| {
        if in_cohort {
            telemetry::with_ledger(|l| {
                let rid = l.next_range_id();
                l.record_token(RangeToken {
                    range_id: rid,
                    frame_id: snap.frame_id,
                    scene_epoch: fp.scene_epoch,
                    list_ptr: snap.list_ptr,
                    list_gen,
                    mode: m,
                    requested_backend: fp.backend as i32,
                    force_fallback: force_fb,
                    case_id,
                    scene_slot,
                    eligible_tris: logical_tris,
                    mesh_hash,
                    outcome: RangeOutcomeKind::Stock {
                        observed,
                        forced_to_stock: forced,
                        reject_code,
                    },
                });
            });
        }
    };

    let ib_fmt_bits = if snap.ib_format == 57 { 16 } else { 32 };

    match decision {
        DispatchDecision::FallbackToStock(code) => {
            record_stock(0, false, code == RejectCode::ForceFallback, code as u32);
            false
        }
        DispatchDecision::ObservedOnly { bkey, mesh } => {
            // Mode 1: Passive observation only; warm cold cache asynchronously with ALL pages resident (mode < 5)
            // so Mode 4 (`cull`) never sees absent non-root pages, while fresh Mode 5 (`stream`) keeps non-root absent!
            if mesh.is_none() && in_cohort {
                let _ = live_gpu::try_record_cold_capture(
                    list, cbr_original, bkey, snap.frame_id, ib_fmt_bits,
                    snap.ib_size_bytes, snap.vb0_size_bytes, pos_dxgi_format, pos_byte_offset, false,
                );
            }
            let mh = mesh.as_ref().map_or(0, |r| r.key.content_hash);
            record_stock(mh, true, false, 0);
            false
        }
        DispatchDecision::RunExactReplay { bkey, mesh } => {
            // Mode 2: Real independent dual-checkpoint replay + GPU bit comparison alongside untouched stock draw!
            let Some(rec) = mesh else {
                let _ = live_gpu::try_record_cold_capture(
                    list, cbr_original, bkey, snap.frame_id, ib_fmt_bits,
                    snap.ib_size_bytes, snap.vb0_size_bytes, pos_dxgi_format, pos_byte_offset, false,
                );
                record_stock(0, false, false, RejectCode::ColdCacheFallback as u32);
                return false;
            };
            if is_twin_single_pass {
                if let (Some(iaib), Some(drawidx)) = (iaib_original, drawidx_original) {
                    let mutate = CyberpunkVR_VirtualGeometryDebugReplayMutate.load(Relaxed) != 0;
                    if let Some(slot_id) = live_gpu::record_mode2_independent_replay(
                        list, &rec, scope.stage_id, bound_heaps[0] | bound_heaps[1], ib, rtv_handles, dsv_handle, args, iaib, drawidx, mutate,
                    ) {
                        restore_engine_graphics();
                        telemetry::with_ledger(|l| {
                            let rid = l.next_range_id();
                            l.record_token(RangeToken {
                                range_id: rid,
                                frame_id: snap.frame_id,
                                scene_epoch: fp.scene_epoch,
                                list_ptr: snap.list_ptr,
                                list_gen,
                                mode: m,
                                requested_backend: fp.backend as i32,
                                force_fallback: force_fb,
                                case_id,
                                scene_slot,
                                eligible_tris: logical_tris,
                                mesh_hash: rec.key.content_hash,
                                outcome: RangeOutcomeKind::ReplayCompare { slot_id, test_result: None },
                            });
                        });
                        return false; // Real game draw STILL executes on stock!
                    }
                }
            }
            record_stock(rec.key.content_hash, false, false, 0);
            false
        }
        DispatchDecision::ColdCaptureFallback { bkey } => {
            let _ = live_gpu::try_record_cold_capture(
                list, cbr_original, bkey, snap.frame_id, ib_fmt_bits,
                snap.ib_size_bytes, snap.vb0_size_bytes, pos_dxgi_format, pos_byte_offset, streaming && m >= 5,
            );
            record_stock(0, false, false, RejectCode::ColdCacheFallback as u32);
            false
        }
        DispatchDecision::ReplaceWithVg { mesh, backend } => {
            let Some(ref gpu) = mesh.gpu else {
                record_stock(mesh.key.content_hash, false, false, RejectCode::ColdCacheFallback as u32);
                return false;
            };
            let Some(iaib) = iaib_original else {
                record_stock(mesh.key.content_hash, false, false, RejectCode::MissingGeometryBinding as u32);
                return false;
            };

            if m == 3 {
                // Mode 3 (`exact` / `restored`): Bind VG's own independent exact IB directly into real game targets!
                let Some(drawidx) = drawidx_original else {
                    record_stock(mesh.key.content_hash, false, false, RejectCode::MissingGeometryBinding as u32);
                    return false;
                };
                let _internal = cvr_host::probe::Internal::new();
                iaib(list, &gpu.exact_ib_view);
                let suppress = CyberpunkVR_VirtualGeometryDebugSuppress.load(Relaxed) & 1 != 0;
                if !suppress {
                    drawidx(list, args[0], args[1], 0, args[3] as i32, args[4]);
                }
                // Immediately restore engine's original IB so subsequent draws are 100% untouched!
                iaib(list, ib);

                telemetry::with_ledger(|l| {
                    let rid = l.next_range_id();
                    l.record_token(RangeToken {
                        range_id: rid,
                        frame_id: snap.frame_id,
                        scene_epoch: fp.scene_epoch,
                        list_ptr: snap.list_ptr,
                        list_gen,
                        mode: m,
                        requested_backend: fp.backend as i32,
                        force_fallback: force_fb,
                        case_id,
                        scene_slot,
                        eligible_tris: logical_tris,
                        mesh_hash: mesh.key.content_hash,
                        outcome: RangeOutcomeKind::VgOwned {
                            backend: 0,
                            source_tris: logical_tris,
                            fixed_issued_tris: Some(if suppress { 0 } else { logical_tris }),
                            stats_slot_id: None,
                            test_gpu_stats: None,
                        },
                    });
                });
                return true; // VG owned this draw -> SKIP original engine draw (1 owner)!
            }

            // Modes 4 & 5: Real GPU Stereo Hi-Z + Frustum + Cone + DAG LOD + Streaming + Foveation + Backends 0..3
            // + Early GPU-Driven Global Scene Single-Pass GPU Compute!
            if indirect_original == 0 || !is_twin_single_pass {
                record_stock(mesh.key.content_hash, false, false, RejectCode::MissingGeometryBinding as u32);
                return false;
            }
            // Attach any upstream-skipped packets onto this real command list so they retire on gfx_fence!
            upstream::flush_pending_upstream_tokens_to_list(snap.list_ptr, list_gen, backend as i32);
            let is_stage3_depth = ps_h == 0 && scope.stage_id == 3;
            let is_main_geom_stage = scope.stage_id == 3 || scope.stage_id == 6;

            // For auxiliary passes (Stages 4, 5, 7, 10, 19, 21, 24) on Backend 0: emit zero-barrier owned-IB replacement
            // (eliminates ~250/frame per-draw compute + graphics-restore stalls while Stage 3 & Stage 6 run Global Scene GPU Compute!).
            if backend == VgBackend::IndexedExecuteIndirect && !is_main_geom_stage {
                if let Some(drawidx) = drawidx_original {
                    let _internal = cvr_host::probe::Internal::new();
                    iaib(list, &gpu.exact_ib_view);
                    drawidx(list, args[0], args[1], 0, args[3] as i32, args[4]);
                    iaib(list, ib);
                    telemetry::with_ledger(|l| {
                        let rid = l.next_range_id();
                        l.record_token(RangeToken {
                            range_id: rid,
                            frame_id: snap.frame_id,
                            scene_epoch: fp.scene_epoch,
                            list_ptr: snap.list_ptr,
                            list_gen,
                            mode: m,
                            requested_backend: fp.backend as i32,
                            force_fallback: force_fb,
                            case_id,
                            scene_slot,
                            eligible_tris: logical_tris,
                            mesh_hash: mesh.key.content_hash,
                            outcome: RangeOutcomeKind::VgOwned {
                                backend: 0,
                                source_tris: logical_tris,
                                fixed_issued_tris: Some(logical_tris),
                                stats_slot_id: None,
                                test_gpu_stats: None,
                            },
                        });
                    });
                    return true;
                }
            }
            if let Some(stats_slot) = live_gpu::execute_mode4_5_gpu_draw(
                list,
                &mesh,
                m,
                backend as i32,
                fp.depth_source,
                streaming,
                fp.foveation_enabled,
                fp.error_threshold_px,
                snap.frame_id,
                ib,
                vb0.BufferLocation,
                vb7,
                table1_gpu,
                bound_heaps,
                pos_dxgi_format,
                scope.stage_id,
                is_stage3_depth,
                front_ccw,
                logical_tris,
                dsv_handle,
                args,
                iaib,
                indirect_original,
                restore_engine_graphics,
            ) {
                telemetry::with_ledger(|l| {
                    let rid = l.next_range_id();
                    l.record_token(RangeToken {
                        range_id: rid,
                        frame_id: snap.frame_id,
                        scene_epoch: fp.scene_epoch,
                        list_ptr: snap.list_ptr,
                        list_gen,
                        mode: m,
                        requested_backend: fp.backend as i32,
                        force_fallback: force_fb,
                        case_id,
                        scene_slot,
                        eligible_tris: logical_tris,
                        mesh_hash: mesh.key.content_hash,
                        outcome: RangeOutcomeKind::VgOwned {
                            backend: backend as i32,
                            source_tris: logical_tris,
                            fixed_issued_tris: None,
                            stats_slot_id: Some(stats_slot),
                            test_gpu_stats: None,
                        },
                    });
                });
                return true; // VG owned & executed real GPU command -> SKIP original engine draw!
            }
            // For multi-instance / 64B-stride draws (REDengine `sub_1434EC880` Branch A/B) whose transient VB7 is
            // not CPU-accessible, NEVER guess transforms from persistent `elem_mgr + 0x570280`: on Backend 0 emit
            // zero-barrier owned `exact_ib_view` (100% VG-owned, zero false culls); on Backend 1..3 keep stock.
            if backend == VgBackend::IndexedExecuteIndirect && args[1] > 1 {
                if let Some(drawidx) = drawidx_original {
                    let _internal = cvr_host::probe::Internal::new();
                    iaib(list, &gpu.exact_ib_view);
                    drawidx(list, args[0], args[1], 0, args[3] as i32, args[4]);
                    iaib(list, ib);
                    telemetry::with_ledger(|l| {
                        let rid = l.next_range_id();
                        l.record_token(RangeToken {
                            range_id: rid,
                            frame_id: snap.frame_id,
                            scene_epoch: fp.scene_epoch,
                            list_ptr: snap.list_ptr,
                            list_gen,
                            mode: m,
                            requested_backend: fp.backend as i32,
                            force_fallback: force_fb,
                            case_id,
                            scene_slot,
                            eligible_tris: logical_tris,
                            mesh_hash: mesh.key.content_hash,
                            outcome: RangeOutcomeKind::VgOwned {
                                backend: 0,
                                source_tris: logical_tris,
                                fixed_issued_tris: Some(logical_tris),
                                stats_slot_id: None,
                                test_gpu_stats: None,
                            },
                        });
                    });
                    return true;
                }
            }
            record_stock(mesh.key.content_hash, false, false, RejectCode::MissingGeometryBinding as u32);
            false
        }
    }
}

/// Swapchain resize reset: releases RTVs (including backbuffers) while preserving live scene DSVs.
pub fn on_swapchain_resize() {
    DEVICE_HEALTHY.store(false, Release);
    capture::clear_all_lists();
    live_gpu::on_swapchain_resize();
    global_scene::on_device_reset();
    upstream::on_device_reset();
    buffers::on_device_reset();
    telemetry::bump_scene_epoch();
    telemetry::with_ledger(|l| l.clear_for_reset());
    let frame = FRAME_INDEX.load(Relaxed);
    let mut res = RESIDENCY.lock().unwrap_or_else(|e| e.into_inner());
    res.on_scene_reset(frame + 1);
    DEVICE_HEALTHY.store(true, Release);
    cvr_host::log!("[virtual-geometry] swapchain resize reset completed cleanly (epoch={})\n", telemetry::scene_epoch());
}

/// Safe device-lost / shutdown reset (P12-02).
pub fn on_device_lost_or_resize() {
    DEVICE_HEALTHY.store(false, Release);
    capture::clear_all_lists();
    live_gpu::on_device_reset();
    global_scene::on_device_reset();
    upstream::on_device_reset();
    buffers::on_device_reset();
    telemetry::bump_scene_epoch();
    telemetry::with_ledger(|l| l.clear_for_reset());
    let frame = FRAME_INDEX.load(Relaxed);
    let mut res = RESIDENCY.lock().unwrap_or_else(|e| e.into_inner());
    res.on_scene_reset(frame + 1);
    DEVICE_HEALTHY.store(true, Release);
    cvr_host::log!("[virtual-geometry] device/resize reset completed cleanly (epoch={})\n", telemetry::scene_epoch());
}

#[cfg(test)]
mod tests {
    use super::*;
    use admission::{evaluate_admission, RejectCode, COMPAT_ALL_OPAQUE_STATIC, COMPAT_MULTI_INSTANCE, RENDER_ELEMENTS_NODE_RVA};
    use frame::{min_gaze_angle_rad, projection_jacobian_bound, stereo_lod_score};
    use identity::{matrix_det3x3, matrix_stretch_upper_bound};
    use residency::{validate_cvg_bytes, PageResidencyManager, PageState};
    use types::*;

    #[test]
    fn a_frame_keeps_its_mode_and_its_refusal() {
        let set = |mode, refused| {
            CyberpunkVR_VirtualGeometryMode.store(mode, Relaxed);
            CyberpunkVR_VirtualGeometryForceFallback.store(refused, Relaxed);
        };
        let of_the_frame = || (frame_mode(), frame_fallback(), active());
        set(3, 1);
        latch();
        assert_eq!(of_the_frame(), (3, true, true));
        // taken back, and the mode left, while the frame is drawn
        set(3, 0);
        assert_eq!(of_the_frame(), (3, true, true));
        set(0, 0);
        assert_eq!(of_the_frame(), (3, true, true));
        latch();
        assert_eq!(of_the_frame(), (0, false, false));
        // a trace begins with a whole frame and does not bring the mode before back
        CyberpunkVR_VirtualGeometryTraceActive.store(1, Relaxed);
        assert_eq!(of_the_frame(), (0, false, false));
        latch();
        assert_eq!(of_the_frame(), (0, false, true));
        CyberpunkVR_VirtualGeometryTraceActive.store(0, Relaxed);
        set(7, 0);
        latch();
        assert_eq!(of_the_frame(), (7, false, false));
        set(0, 0);
        latch();
    }

    fn sample_draw() -> DrawBindingSnapshot {
        DrawBindingSnapshot {
            frame_id: 10,
            list_ptr: 0x1000,
            list_generation: 5,
            node_rva: RENDER_ELEMENTS_NODE_RVA,
            stage_id: 3,
            view_side: 0,
            pso_ptr: 0x2000,
            root_sig_ptr: 0x3000,
            vs_hash: DEFAULT_TARGET_VS_HASH,
            ps_hash: DEFAULT_TARGET_PS_HASH,
            topology: 4,
            predication_active: false,
            ib_gpu_va: 0x1000_0000,
            ib_size_bytes: 65536,
            ib_format: 42,
            vb0_gpu_va: 0x2000_0000,
            vb0_size_bytes: 131072,
            vb0_stride: 48,
            index_count: 1500,
            instance_count: 1,
            start_index: 0,
            base_vertex: -32,
            start_instance: 0,
            packet_span_seq: 1,
            packet_span_begin: 0x4000,
            packet_span_end: 0x4100,
            broadcast_single_pass: true,
        }
    }

    #[test]
    fn admission_rejects_unsafe_draws_and_admits_target_family() {
        let mut pol = AdmissionPolicy {
            mode: 4,
            ..Default::default()
        };
        let mut s = sample_draw();
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::Admitted);

        pol.force_fallback = true;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::ForceFallback);
        pol.force_fallback = false;

        pol.rt_or_pt_active = true;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::RtOrPtActive);
        pol.rt_or_pt_active = false;

        pol.in_menu_or_loading = true;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::MenuOrLoading);
        pol.in_menu_or_loading = false;

        s.predication_active = true;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::ActivePredication);
        s.predication_active = false;

        s.instance_count = 4;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::MultiInstanceNotAdmitted);
        pol.compat_flags |= COMPAT_MULTI_INSTANCE;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::Admitted);

        s.ps_hash = 0xDEAD_BEEF;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::NonTargetShaderFamily);
        pol.compat_flags |= COMPAT_ALL_OPAQUE_STATIC;
        assert_eq!(evaluate_admission(&s, &pol), RejectCode::Admitted);
    }

    #[test]
    fn identity_distinguishes_generation_and_instances() {
        let s1 = sample_draw();
        let mut s2 = s1;
        s2.start_instance = 7;
        assert_eq!(s1.build_mesh_key(1, 0, 1).content_hash, s2.build_mesh_key(1, 0, 1).content_hash);
        assert_ne!(s1.build_mesh_key(1, 0, 1).content_hash, s1.build_mesh_key(2, 0, 1).content_hash);
        assert_ne!(s1.instance_fingerprint(0xA, 0xB), s2.instance_fingerprint(0xA, 0xB));
    }

    #[test]
    fn matrix_stretch_and_mirror_detection() {
        let shear: [f32; 16] = [
            -2.0, 1.5, 0.0, 0.0,
             0.0, 3.0, 0.5, 0.0,
             0.0, 0.0, 1.0, 0.0,
             0.0, 0.0, 0.0, 1.0,
        ];
        assert!(matrix_det3x3(&shear) < 0.0);
        let st = matrix_stretch_upper_bound(&shear);
        assert!((3.45..=4.5).contains(&st), "stretch={st}");
    }

    #[test]
    fn page_residency_pins_roots_and_respects_budget_hysteresis() {
        let mut mgr = PageResidencyManager::new(32, 128);
        let root_desc = CvgPageDesc {
            page_id: 0,
            is_root: 1,
            byte_size: 64 * 1024,
            parent_page_id: VG_INVALID_ID,
            ..Default::default()
        };
        assert!(mgr.pin_root_page(1, &root_desc, 1).is_some());
        assert!(mgr.is_resident(1, 0));

        assert!(mgr.enqueue_request(
            VgPageRequest {
                mesh_id: 1,
                page_id: 1,
                priority_bits: 1.0f32.to_bits(),
                generation: 1,
            },
            2
        ));
        mgr.tick(2, 0, 0, 5, 5, 64 * 1024);
        assert!(!mgr.is_resident(1, 1));
        mgr.tick(3, 5, 5, 6, 6, 64 * 1024);
        assert!(mgr.is_resident(1, 1));

        mgr.on_scene_reset(10);
        assert!(mgr.is_resident(1, 0));
        assert!(!mgr.is_resident(1, 1));
        mgr.tick(4, 10, 10, 11, 11, 64 * 1024);
        assert_eq!(mgr.slots.iter().filter(|s| s.state == PageState::Resident).count(), 1);
    }

    #[test]
    fn cvg_validation_rejects_bad_magic_and_crc() {
        let bad = vec![0u8; 256];
        assert!(validate_cvg_bytes(&bad).is_err());

        let mut buf = vec![0u8; core::mem::size_of::<CvgFileHeader>() + 16];
        let mut hdr = CvgFileHeader {
            magic: CVG_MAGIC,
            version: CVG_VERSION,
            payload_crc32: crc32_compute(&buf[core::mem::size_of::<CvgFileHeader>()..], 0),
            ..Default::default()
        };
        let hdr_bytes = unsafe {
            core::slice::from_raw_parts((&raw const hdr).cast::<u8>(), core::mem::size_of::<CvgFileHeader>())
        };
        hdr.header_crc32 = crc32_compute(hdr_bytes, 0);
        unsafe {
            core::ptr::copy_nonoverlapping(
                (&raw const hdr).cast::<u8>(),
                buf.as_mut_ptr(),
                core::mem::size_of::<CvgFileHeader>(),
            );
        }
        assert!(validate_cvg_bytes(&buf).is_ok());
        buf[core::mem::size_of::<CvgFileHeader>() + 2] ^= 0xFF;
        assert!(validate_cvg_bytes(&buf).is_err());
    }

    #[test]
    fn stereo_foveated_lod_score_reduces_periphery_while_preserving_center() {
        let mut eye = VgEyeCamera::default();
        eye.view_proj[0] = 1.0;
        eye.view_proj[5] = 1.0;
        eye.view_proj[11] = 1.0;
        eye.view_proj[14] = 0.1;
        eye.eye_pos = [0.0, 0.0, 0.0, 0.1];
        eye.viewport = [0.0, 0.0, 1864.0, 2016.0];
        eye.gaze_dir = [0.0, 0.0, 1.0, 1.0];

        assert!(projection_jacobian_bound(&eye, [0.0, 0.0, 0.05], 0.2) > 1e20);
        assert!(min_gaze_angle_rad(&eye, [0.0, 0.0, 10.0], 0.5) == 0.0);
        assert!(min_gaze_angle_rad(&eye, [8.0, 0.0, 10.0], 0.5) > 0.5);

        let mut fc = VgFrameConstants {
            eyes: [eye, eye],
            error_threshold_px: 0.5,
            fovea_inner_rad: 0.12,
            fovea_outer_rad: 0.50,
            fovea_max_scale: 4.0,
            flags: FRAME_FLAG_REVERSE_Z | FRAME_FLAG_LOD | FRAME_FLAG_FOVEATION,
            ..Default::default()
        };
        let mut inst = VgInstance::default();
        inst.world[0] = 1.0;
        inst.world[5] = 1.0;
        inst.world[10] = 1.0;
        inst.world[15] = 1.0;
        inst.stretch_upper_bound = 1.0;

        let center_score = stereo_lod_score(&fc, &inst, [0.0, 0.0, 20.0], 1.0, 0.02);
        let periph_score = stereo_lod_score(&fc, &inst, [12.0, 0.0, 20.0], 1.0, 0.02);
        assert!(periph_score < center_score);

        fc.eyes[0].gaze_dir[3] = 0.0;
        fc.eyes[1].gaze_dir[3] = 0.0;
        let fallback_score = stereo_lod_score(&fc, &inst, [12.0, 0.0, 20.0], 1.0, 0.02);
        assert!(fallback_score > periph_score);
    }
}
