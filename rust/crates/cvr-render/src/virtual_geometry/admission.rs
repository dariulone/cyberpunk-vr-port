//! Stages 1, 2 & 12: Atomic Admission Gate & Explicit Rejection Codes.
//!
//! Every refused draw receives a deterministic numeric rejection code counted in telemetry,
//! and atomically falls back to REDengine's stock rendering path with zero partial state mutation.

use crate::virtual_geometry::identity::DrawBindingSnapshot;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Verified top opaque static material family discovered in Stage 0 on Cyberpunk 2077 2.51 (`AutoSave-4`):
/// 1.17 ms/frame, 1,581 draws/frame = 29.5% of RenderElements GPU time.
pub const DEFAULT_TARGET_VS_HASH: u64 = 0xfa32_0ad4_8b3f_8072;
pub const DEFAULT_TARGET_PS_HASH: u64 = 0xe856_b24f_a87e_8e74;

/// REDengine 2.51 `RenderElements` pass driver RVA (verified in IDA 9.2 + live profile).
pub const RENDER_ELEMENTS_NODE_RVA: u32 = 0x33F_76D0;
pub const LOCAL_SHADOW_NODE_RVA: u32 = 0x355_49A0;

/// D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST = 4.
const TOPOLOGY_TRIANGLELIST: i32 = 4;
/// DXGI_FORMAT_R32_UINT = 42, DXGI_FORMAT_R16_UINT = 57.
const DXGI_FORMAT_R32_UINT: u32 = 42;
const DXGI_FORMAT_R16_UINT: u32 = 57;

/// Stage 12 compatibility expansion flags (`CyberpunkVR_VirtualGeometryCompatFlags`).
pub const COMPAT_MULTI_INSTANCE: u32 = 1 << 0;
pub const COMPAT_VELOCITY_SYNCED: u32 = 1 << 1;
pub const COMPAT_SHADOWS: u32 = 1 << 2;
pub const COMPAT_RTT_AND_SCOPES: u32 = 1 << 3;
pub const COMPAT_ALPHA_TEST: u32 = 1 << 4;
pub const COMPAT_DYNAMIC_RIGID: u32 = 1 << 5;
pub const COMPAT_ALL_OPAQUE_STATIC: u32 = 1 << 6;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectCode {
    Admitted = 0,
    ModeOff = 1,
    ForceFallback = 2,
    UnknownExeVersion = 3,
    NonTargetNode = 4,
    NonTargetShaderFamily = 5,
    UnsupportedTopology = 6,
    ActivePredication = 7,
    UnsupportedIndexFormat = 8,
    MultiInstanceNotAdmitted = 9,
    ZeroOrTinyDraw = 10,
    MissingGeometryBinding = 11,
    DeviceLostOrResize = 12,
    RtOrPtActive = 13,
    MenuOrLoading = 14,
    ColdCacheFallback = 15,
    NoResidentRootPage = 16,
    OverflowFallback = 17,
}

pub const REJECT_CODE_COUNT: usize = 18;

static REJECT_COUNTERS: [AtomicU64; REJECT_CODE_COUNT] = [const { AtomicU64::new(0) }; REJECT_CODE_COUNT];

pub fn record_outcome(code: RejectCode) {
    REJECT_COUNTERS[code as usize].fetch_add(1, Relaxed);
}

pub fn reject_counts_snapshot() -> [u64; REJECT_CODE_COUNT] {
    core::array::from_fn(|i| REJECT_COUNTERS[i].load(Relaxed))
}

pub fn reset_reject_counts() {
    for c in &REJECT_COUNTERS {
        c.store(0, Relaxed);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AdmissionPolicy {
    pub mode: u32,
    pub force_fallback: bool,
    pub exe_verified_251: bool,
    pub device_healthy: bool,
    pub rt_or_pt_active: bool,
    pub in_menu_or_loading: bool,
    pub target_vs_hash: u64,
    pub target_ps_hash: u64,
    pub compat_flags: u32,
    pub min_indices: u32,
}

impl Default for AdmissionPolicy {
    fn default() -> Self {
        Self {
            mode: 0,
            force_fallback: false,
            exe_verified_251: true,
            device_healthy: true,
            rt_or_pt_active: false,
            in_menu_or_loading: false,
            target_vs_hash: DEFAULT_TARGET_VS_HASH,
            target_ps_hash: DEFAULT_TARGET_PS_HASH,
            compat_flags: 0,
            min_indices: 96, // >= 32 triangles to amortize per-cluster work
        }
    }
}

/// Evaluates whether a draw command is eligible for Virtual Geometry observation/replacement.
pub fn evaluate_admission(snap: &DrawBindingSnapshot, policy: &AdmissionPolicy) -> RejectCode {
    if policy.mode == 0 {
        return RejectCode::ModeOff;
    }
    if policy.force_fallback {
        return RejectCode::ForceFallback;
    }
    if !policy.exe_verified_251 {
        return RejectCode::UnknownExeVersion;
    }
    if !policy.device_healthy {
        return RejectCode::DeviceLostOrResize;
    }
    if policy.in_menu_or_loading {
        return RejectCode::MenuOrLoading;
    }
    if policy.rt_or_pt_active {
        return RejectCode::RtOrPtActive;
    }
    let node_ok = snap.node_rva == RENDER_ELEMENTS_NODE_RVA
        || ((policy.compat_flags & COMPAT_SHADOWS) != 0 && snap.node_rva == LOCAL_SHADOW_NODE_RVA);
    if !node_ok {
        return RejectCode::NonTargetNode;
    }
    if snap.predication_active {
        return RejectCode::ActivePredication;
    }
    if snap.topology != TOPOLOGY_TRIANGLELIST {
        return RejectCode::UnsupportedTopology;
    }
    if snap.ib_format != DXGI_FORMAT_R32_UINT && snap.ib_format != DXGI_FORMAT_R16_UINT {
        return RejectCode::UnsupportedIndexFormat;
    }
    if snap.ib_gpu_va == 0 || snap.vb0_gpu_va == 0 || snap.vb0_stride == 0 {
        return RejectCode::MissingGeometryBinding;
    }
    if snap.index_count < policy.min_indices || !snap.index_count.is_multiple_of(3) {
        return RejectCode::ZeroOrTinyDraw;
    }
    if snap.instance_count != 1 && (policy.compat_flags & COMPAT_MULTI_INSTANCE) == 0 {
        return RejectCode::MultiInstanceNotAdmitted;
    }
    // Mode 1 (observe) accepts all RenderElements opaque draws for complete census;
    // Modes 2..5 restrict strictly to the verified opaque static family unless COMPAT_ALL_OPAQUE_STATIC is enabled.
    if policy.mode >= 2 && (policy.compat_flags & COMPAT_ALL_OPAQUE_STATIC) == 0 {
        let vs_match = policy.target_vs_hash == 0 || snap.vs_hash == policy.target_vs_hash;
        let ps_match = policy.target_ps_hash == 0 || snap.ps_hash == policy.target_ps_hash;
        if !vs_match || !ps_match {
            return RejectCode::NonTargetShaderFamily;
        }
    }
    RejectCode::Admitted
}
