//! Stages 0–12: GPU-Completed Telemetry Counters, Seqlock JSON Report (ABI v2), and `mapping.jsonl` Exporter.
//!
//! `drawsReplaced`, `replacedTris`, and `replaysVerified` now reflect strictly GPU-FENCE-COMPLETED tokens
//! from `telemetry::totals_snapshot()` — NEVER unverified decision-time guesses!

use crate::virtual_geometry::admission::{reject_counts_snapshot, REJECT_CODE_COUNT};
use crate::virtual_geometry::buffers;
use crate::virtual_geometry::capture;
use crate::virtual_geometry::telemetry;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::io::Write as _;

/// Exported 16x64-bit telemetry counters (`CyberpunkVR_VirtualGeometryStats`):
/// [0] draws_seen, [1] draws_admitted, [2] gpu_executed (completed), [3] admitted_triangles,
/// [4] gpu_issued_triangles (completed), [5] replays_matched (completed), [6] cold_cache_fallbacks,
/// [7] packet_scopes_entered, [8] frames_planned, [9] pages_uploaded,
/// [10] pages_evicted, [11] vram_usage_mb, [12] vram_budget_mb,
/// [13] mesh_shader_tier, [14] view_instancing_tier, [15] active_mode
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryStats: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// Seqlock JSON report readable by `tools/vr_bench/vr_bench.py` / `run_acceptance.py` via `ReadProcessMemory`.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryReportSeq: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static mut CyberpunkVR_VirtualGeometryReport: [u8; 4096] = [0u8; 4096];

pub fn bump_draws_seen() {
    CyberpunkVR_VirtualGeometryStats[0].fetch_add(1, Relaxed);
}
pub fn bump_draws_admitted(tris: u32) {
    CyberpunkVR_VirtualGeometryStats[1].fetch_add(1, Relaxed);
    CyberpunkVR_VirtualGeometryStats[3].fetch_add(tris as u64, Relaxed);
}
pub fn bump_cold_fallbacks() {
    CyberpunkVR_VirtualGeometryStats[6].fetch_add(1, Relaxed);
}
pub fn bump_packet_scope() {
    CyberpunkVR_VirtualGeometryStats[7].fetch_add(1, Relaxed);
}
pub fn bump_pages_uploaded() {
    CyberpunkVR_VirtualGeometryStats[9].fetch_add(1, Relaxed);
}
pub fn bump_frame_planned(mode: u32, vram_usage_mb: u64, vram_budget_mb: u64, ms_tier: u32, vi_tier: u32) {
    CyberpunkVR_VirtualGeometryStats[8].fetch_add(1, Relaxed);
    CyberpunkVR_VirtualGeometryStats[11].store(vram_usage_mb, Relaxed);
    CyberpunkVR_VirtualGeometryStats[12].store(vram_budget_mb, Relaxed);
    CyberpunkVR_VirtualGeometryStats[13].store(ms_tier as u64, Relaxed);
    CyberpunkVR_VirtualGeometryStats[14].store(vi_tier as u64, Relaxed);
    CyberpunkVR_VirtualGeometryStats[15].store(mode as u64, Relaxed);
}

/// Publishes a seqlock-guarded ABI v2 JSON summary to `CyberpunkVR_VirtualGeometryReport`
/// driven strictly by GPU-fence-completed tokens in `telemetry::totals_snapshot()`.
#[allow(clippy::too_many_arguments)]
pub fn publish_report(
    mode: u32,
    backend: u32,
    depth_source: u32,
    streaming: u32,
    foveation: u32,
    error_px_x100: u32,
    budget_mb: u32,
    compat_flags: u32,
    force_fallback: bool,
    trace_active: u32,
    trace_case: u32,
) {
    let t = telemetry::totals_snapshot();
    // Mirror strictly GPU-completed counts into legacy stats slots [2], [4], [5]
    CyberpunkVR_VirtualGeometryStats[2].store(t.executed, Relaxed);
    CyberpunkVR_VirtualGeometryStats[4].store(t.issued_tris, Relaxed);
    CyberpunkVR_VirtualGeometryStats[5].store(t.matched, Relaxed);

    let s: [u64; 16] = core::array::from_fn(|i| CyberpunkVR_VirtualGeometryStats[i].load(Relaxed));
    let rej: [u64; REJECT_CODE_COUNT] = reject_counts_snapshot();
    let (mesh_count, gpu_bytes, cold_q, dev_gen, disk_hits, fresh_builds) = buffers::registry_stats();
    let eng_bufs = buffers::engine_buffer_count();
    let run_id = telemetry::run_id();
    let scene_epoch = telemetry::scene_epoch();
    let up = crate::virtual_geometry::upstream::telemetry_snapshot();
    let up_on = u32::from(crate::virtual_geometry::upstream_enabled());

    let json = format!(
        "{{\"abiVersion\":2,\"runId\":\"{run_id}\",\"sceneEpoch\":{scene_epoch},\
         \"mode\":{mode},\"requestedBackend\":{backend},\"executedBackend\":{},\"forceFallback\":{force_fallback},\
         \"traceActive\":{trace_active},\"traceCase\":\"{}\",\"upstream\":{up_on},\
         \"depthSource\":{depth_source},\"streaming\":{streaming},\"foveation\":{foveation},\
         \"errorPx\":{:.2},\"budgetMb\":{budget_mb},\"compatFlags\":{compat_flags},\
         \"drawsSeen\":{},\"drawsAdmitted\":{},\"drawsReplaced\":{},\"admittedTris\":{},\"replacedTris\":{},\
         \"replaysVerified\":{},\"coldFallbacks\":{},\"packetScopes\":{},\"frames\":{},\"completedFrames\":{},\
         \"eligible\":{},\"eligibleTris\":{},\"stock\":{},\"recorded\":{},\"submitted\":{},\"executed\":{},\"empty\":{},\
         \"sourceTris\":{},\"issuedTris\":{},\"attempted\":{},\"compared\":{},\"matched\":{},\"mismatchedBits\":{},\
         \"observed\":{},\"forcedToStock\":{},\"hizRejectedBoth\":{},\"coarsenedGroups\":{},\
         \"streamedBytesUsed\":{},\"gazeChangedGroups\":{},\"meshDispatches\":{},\
         \"resolvedPixels\":{},\"hwWinningPixels\":{},\"swWinningPixels\":{},\
         \"canceled\":{},\"dupSubmits\":{},\"inFlightBatches\":{},\"pagesUploaded\":{},\
         \"vramUsageMb\":{},\"vramBudgetMb\":{},\"meshShaderTier\":{},\"viewInstancingTier\":{},\
         \"residentMeshes\":{},\"vgGpuBytes\":{},\"coldQueue\":{},\"deviceGen\":{},\
         \"diskHits\":{},\"freshBuilds\":{},\"trackedEngBufs\":{},\
         \"renderPacketsCpuUs\":{},\"upstreamPktsTotal\":{},\"upstreamPktsSkipped\":{},\
         \"upstreamCulledSkipped\":{},\"upstreamDepthMegaSkipped\":{},\"persistentInstances\":{},\
         \"megaDepthMeshes\":{},\"gpuVisBatches\":{},\"gpuMultiDraws\":{},\"gpuMultiDrawInsts\":{},\
         \"gpuSceneFrustumCulled\":{},\"gpuSceneHizCulled\":{},\
         \"rejects\":[{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}]}}",
        t.last_executed_backend,
        telemetry::case_name(trace_case),
        error_px_x100 as f32 * 0.01,
        s[0], s[1], t.executed, s[3], t.issued_tris,
        t.matched, s[6], s[7], s[8], t.completed_frames,
        t.eligible, t.eligible_tris, t.stock, t.recorded, t.submitted, t.executed, t.empty,
        t.source_tris, t.issued_tris, t.attempted, t.compared, t.matched, t.mismatched_bits,
        t.observed, t.forced_to_stock, t.hiz_rejected_both, t.coarsened_groups,
        t.streamed_bytes_used, t.gaze_changed_groups, t.mesh_dispatches,
        t.resolved_pixels, t.hw_winning_pixels, t.sw_winning_pixels,
        t.canceled, t.duplicate_submits, t.in_flight_batches, s[9],
        s[11], s[12], s[13], s[14],
        mesh_count, gpu_bytes, cold_q, dev_gen,
        disk_hits, fresh_builds, eng_bufs,
        up.render_packets_cpu_us, up.packets_total, up.packets_skipped,
        up.culled_skipped, up.depth_mega_skipped, up.persistent_instances,
        up.mega_depth_meshes, up.gpu_vis_batches, up.gpu_multi_draws, up.gpu_multi_draw_instances,
        up.gpu_scene_frustum_culled, up.gpu_scene_hiz_culled,
        rej[0], rej[1], rej[2], rej[3], rej[4], rej[5], rej[6], rej[7], rej[8],
        rej[9], rej[10], rej[11], rej[12], rej[13], rej[14], rej[15], rej[16], rej[17],
    );

    let bytes = json.as_bytes();
    let n = bytes.len().min(4095);
    let seq = CyberpunkVR_VirtualGeometryReportSeq.fetch_add(1, AcqRel);
    if (seq & 1) == 0 {
        unsafe {
            let dst = (&raw mut CyberpunkVR_VirtualGeometryReport).cast::<u8>();
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
            *dst.add(n) = 0;
        }
        CyberpunkVR_VirtualGeometryReportSeq.store(seq.wrapping_add(2), Release);
    }
}

/// Flushes captured Stage 1 mapping entries to `<port_log>/vg_mapping.jsonl`.
pub fn flush_mapping_jsonl() {
    let entries = capture::drain_mapping_entries();
    if entries.is_empty() {
        return;
    }
    let path = mapping_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(mut f) = std::fs::File::create(&path) else {
        return;
    };
    for e in &entries {
        let s = &e.snap;
        let _ = writeln!(
            f,
            "{{\"frame\":{},\"list\":\"0x{:x}\",\"gen\":{},\"node\":\"0x{:x}\",\"stage\":{},\"side\":{},\
             \"pso\":\"0x{:x}\",\"root\":\"0x{:x}\",\"vs\":\"{:016x}\",\"ps\":\"{:016x}\",\"topo\":{},\
             \"pred\":{},\"ib\":\"0x{:x}\",\"ibBytes\":{},\"ibFmt\":{},\"vb0\":\"0x{:x}\",\"vb0Stride\":{},\
             \"idxCount\":{},\"instCount\":{},\"startIdx\":{},\"baseVtx\":{},\"startInst\":{},\
             \"spanSeq\":{},\"spanBegin\":\"0x{:x}\",\"spanEnd\":\"0x{:x}\",\"singlePass\":{},\
             \"meshHash\":\"{:016x}\",\"instFp\":\"{:016x}\",\"reject\":{}}}",
            s.frame_id, s.list_ptr, s.list_generation, s.node_rva, s.stage_id, s.view_side,
            s.pso_ptr, s.root_sig_ptr, s.vs_hash, s.ps_hash, s.topology,
            s.predication_active, s.ib_gpu_va, s.ib_size_bytes, s.ib_format, s.vb0_gpu_va, s.vb0_stride,
            s.index_count, s.instance_count, s.start_index, s.base_vertex, s.start_instance,
            s.packet_span_seq, s.packet_span_begin, s.packet_span_end, s.broadcast_single_pass,
            e.mesh_content_hash, e.instance_fp, e.reject_code
        );
    }
    cvr_host::log!(
        "[virtual-geometry] wrote {} Stage 1 mapping rows to {}\n",
        entries.len(),
        path.display()
    );
}

pub(super) fn mapping_log_path() -> std::path::PathBuf {
    let mut buf = [0u16; 1024];
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        ) as usize
    };
    if len > 0 && len < buf.len() {
        let exe = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if let Some(root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            return root.join("cyberpunkvrport").join("log").join("vg_mapping.jsonl");
        }
    }
    std::path::PathBuf::from("vg_mapping.jsonl")
}
