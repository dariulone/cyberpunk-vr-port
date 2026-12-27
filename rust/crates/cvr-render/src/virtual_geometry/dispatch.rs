//! Stages 2–11: Command Dispatch & Atomic Fallback Controller (No Fake Decision-Time Counters).
//!
//! Pure evaluation layer: determines admission, binding key, and effective backend without mutating
//! GPU-completion telemetry. Actual `recorded`, `submitted`, `executed`, `empty`, and `matched`
//! counts are produced strictly by `telemetry::TokenLedger` + GPU fence completion in `live_gpu.rs`!

use crate::virtual_geometry::admission::{evaluate_admission, record_outcome, AdmissionPolicy, RejectCode};
use crate::virtual_geometry::buffers::{self, BindingCacheKey, MeshAssetRecord};
use crate::virtual_geometry::capture::{self, MappingEntry};
use crate::virtual_geometry::diagnostics;
use crate::virtual_geometry::identity::DrawBindingSnapshot;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VgBackend {
    IndexedExecuteIndirect = 0,
    NativeMeshShader = 1,
    VisibilityBufferHw = 2,
    VisibilityBufferHybridSwHw = 3,
}

impl VgBackend {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::NativeMeshShader,
            2 => Self::VisibilityBufferHw,
            3 => Self::VisibilityBufferHybridSwHw,
            _ => Self::IndexedExecuteIndirect,
        }
    }
}

#[derive(Clone)]
pub enum DispatchDecision {
    /// Leave draw completely untouched on REDengine's stock path (zero visual risk).
    FallbackToStock(RejectCode),
    /// Observed passively in Mode 1; draw executes on REDengine's stock path.
    ObservedOnly {
        bkey: BindingCacheKey,
        mesh: Option<Arc<MeshAssetRecord>>,
    },
    /// Mode 2: Run independent dual-checkpoint replay comparison alongside stock draw.
    RunExactReplay {
        bkey: BindingCacheKey,
        mesh: Option<Arc<MeshAssetRecord>>,
    },
    /// Modes 3–5: Cold cache miss; schedule non-blocking async readback & leave draw on stock!
    ColdCaptureFallback {
        bkey: BindingCacheKey,
    },
    /// Modes 3–5: Verified resident `.cvg` asset ready for atomic GPU replacement.
    ReplaceWithVg {
        mesh: Arc<MeshAssetRecord>,
        backend: VgBackend,
    },
}

/// Evaluates an admitted/candidate `RenderElements` draw at the final emission point (`broadcast_draw`).
/// NEVER bumps `executed` or `matched` counters here — only records observation / admission rejections.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_draw(
    snap: &DrawBindingSnapshot,
    table0_gpu: u64,
    table18_gpu: u64,
    policy: &AdmissionPolicy,
    requested_backend: VgBackend,
    supports_mesh_shader: bool,
    supports_visbuffer_hybrid: bool,
) -> DispatchDecision {
    diagnostics::bump_draws_seen();
    let code = evaluate_admission(snap, policy);
    if code != RejectCode::Admitted {
        record_outcome(code);
        return DispatchDecision::FallbackToStock(code);
    }

    let ib_gen = buffers::engine_buffer_generation(snap.ib_gpu_va);
    let vb0_gen = buffers::engine_buffer_generation(snap.vb0_gpu_va);
    let bkey = BindingCacheKey {
        ib_gpu_va: snap.ib_gpu_va,
        ib_buf_gen: ib_gen,
        start_index: snap.start_index,
        index_count: snap.index_count,
        base_vertex: snap.base_vertex,
        vb0_gpu_va: snap.vb0_gpu_va,
        vb0_buf_gen: vb0_gen,
        vb0_stride: snap.vb0_stride,
        vs_hash: snap.vs_hash,
        ps_hash: snap.ps_hash,
    };
    let inst_fp = snap.instance_fingerprint(table0_gpu, table18_gpu);
    let found = buffers::lookup_by_binding(&bkey, snap.frame_id);
    let content_hash = found
        .as_ref()
        .map_or_else(|| snap.build_mesh_key(ib_gen, 0, 1).content_hash, |m| m.key.content_hash);

    diagnostics::bump_draws_admitted((snap.index_count / 3) * snap.instance_count.max(1));

    // Record Stage 1 mapping entry when capture is armed
    if capture::record_mapping(MappingEntry {
        snap: *snap,
        mesh_content_hash: content_hash,
        instance_fp: inst_fp,
        reject_code: RejectCode::Admitted as u32,
    }) {
        diagnostics::flush_mapping_jsonl();
    }

    // Mode 1: Pure passive observation (also optionally warms cold capture for subsequent replay)
    if policy.mode == 1 {
        record_outcome(RejectCode::Admitted);
        return DispatchDecision::ObservedOnly { bkey, mesh: found };
    }

    // Mode 2: Real GPU dual-checkpoint exact replay verification (stock output untouched!)
    if policy.mode == 2 {
        record_outcome(RejectCode::Admitted);
        return DispatchDecision::RunExactReplay { bkey, mesh: found };
    }

    // Modes 3..5: Require a built, CRC32-validated, root-pinned `.cvg` asset with live GPU buffers.
    let Some(rec) = found else {
        record_outcome(RejectCode::ColdCacheFallback);
        diagnostics::bump_cold_fallbacks();
        return DispatchDecision::ColdCaptureFallback { bkey };
    };
    if !rec.root_pinned {
        record_outcome(RejectCode::NoResidentRootPage);
        return DispatchDecision::FallbackToStock(RejectCode::NoResidentRootPage);
    }

    let effective_backend = match requested_backend {
        VgBackend::NativeMeshShader if supports_mesh_shader => VgBackend::NativeMeshShader,
        VgBackend::VisibilityBufferHybridSwHw if supports_visbuffer_hybrid => VgBackend::VisibilityBufferHybridSwHw,
        VgBackend::VisibilityBufferHw if supports_visbuffer_hybrid => VgBackend::VisibilityBufferHw,
        _ => VgBackend::IndexedExecuteIndirect,
    };

    record_outcome(RejectCode::Admitted);
    DispatchDecision::ReplaceWithVg {
        mesh: rec,
        backend: effective_backend,
    }
}
