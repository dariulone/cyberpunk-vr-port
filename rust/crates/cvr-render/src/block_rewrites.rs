//! Constant blocks rewritten on their way to the GPU for the shader twins (formerly ao_centre_write and
//! expo_centre_write in src/Stereo/Grading.cpp; the upload hooks and the node tests stay there).
//!
//! THE CONE AO'S PROJECTION CENTRE. The cone AO (node DrawConeAO) rebuilds view positions with its block's symmetric
//! tangents, and nothing else it binds knows the asymmetric projection's NDC shift, so its twins
//! (tools/asym_tests/asym_ao_shaders.py) read this view's centre from the block itself: row 12.z = x | y << 16 in signed
//! 1/16384 units (the pixel's NDC, y from the top, so shift.x and -shift.y), 12.w the tag. 12.zw is padding the
//! engine's shaders never read. Under ENGINE STEREO the engine runs the AO over the side-by-side frame as one picture
//! with the centre's tangents; the block's two-halves mode (row 14.y) is turned on with each eye's centre (12.z the
//! left, 13.w the right), row 0 given the eyes' tangents (rows 12/13 .xy, mirrored windows: the same) and the
//! separation in 14.w, for the twins' stereo recipe.
//!
//! THE AUTO-EXPOSURE'S VIEW CENTRE (node HistogramUpdate): the luminance image's 24-byte block gets row 1.zw = the
//! centre and its tag, so the twins (asym_expo_shaders.py) meter around the view's centre in both eyes. The block ends
//! at row 1.y: on the constant uploader (256-byte slots) the upload grows to 32 bytes; on the buffer uploader it is left
//! alone.
//!
//! The switches and counters are the C++ half's exports, attached here.
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

use cvr_engine::code;

use crate::{asym_projection, engine_stereo, menu_lobby};

pub const AO_CENTRE_ROW: usize = 12;
pub const AO_CENTRE_TAG: u32 = 0x4173_4331;
pub const AO_STEREO_TAG: u32 = 0x4173_5331;
pub const AO_BLOCK_BYTES: u32 = 240;
pub const AO_FOVEATED_BYTES: u32 = 256;
pub const AO_FOVEATED_TAG_HI24: u32 = 0x4641_4F00; // "FAO\0"
pub const LIGHT_BUF_BLOCK_BYTES: u32 = 192;
pub const LIGHT_BUF_FOVEATED_BYTES: u32 = 208;
pub const LIGHT_BUF_FOVEATED_TAG_HI24: u32 = 0x464C_4200; // "FLB\0"
pub const SSR_BLOCK_BYTES: u32 = 656;
pub const SSR_MERGE_BYTES: u32 = 704;
pub const SSR_FOVEATED_BYTES: u32 = 720;
pub const SSR_CROSS_BYTES: u32 = 768;
pub const SHARED_PIXEL_CONSTS_BYTES: u32 = 2576;
pub const SSR_FOVEATED_TAG_HI24: u32 = 0x4653_5200; // "FSR\0"
pub const FOG_BLOCK_BYTES: u32 = 800;
/// Unused 4th row of left-eye invProj in SVolFogConstants (bytes 512..527), unread by all 800B fog shaders.
pub const FOG_FOVEATED_ROW: usize = 32;
pub const FOG_FOVEATED_TAG_HI24: u32 = 0x4656_4700; // "FVG\0"
pub const NRD_RELAX_PREPASS_BYTES: u32 = 704;
pub const NRD_RELAX_ATROUS_BYTES: u32 = 712;
pub const NRD_RELAX_FOVEATED_BYTES: u32 = 736;
/// C++ sizeof(RaytracingCommonConstants) uploaded via CbUpload (0xCF0 = 3312 B, 16B-aligned from 3300 B DXIL layout).
pub const RT_COMMON_BYTES: u32 = 3312;
pub const RT_COMMON_LEGACY_BYTES: u32 = 3300;
pub const RT_COMMON_FOVEATED_BYTES: u32 = 3328;
pub const RT_FOVEATED_TAG_HI24: u32 = 0x4652_5400; // "FRT\0"
pub const AO_BLOCK_MAX: u32 = 1024;
pub const EXPO_CENTRE_TAG: u32 = 0x4173_4531;
pub const EXPO_BLOCK_MAX: u32 = 256;

/// Live switch for foveated DrawConeAO (cb3[15]):
/// 0 = off (original cones everywhere, no sky skip), 1 = sky skip only,
/// 2 = sky + balanced cones (High 15->7/4, Med 10->5/3, Low 5->3/2),
/// 3 = sky + aggressive cones (High 15->5/3, Med 10->4/2, Low 5->2/2).
#[no_mangle]
pub static CyberpunkVR_FoveatedAoMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedAoUploads: AtomicU64 = AtomicU64::new(0);

/// Live switch for foveated RenderLightBuffers (cb6[12]):
/// 0 = off (1x1), 1 = 2x1 outside r_in, 2 = 2x1 mid / 2x2 outer, 3 = 2x2 outside r_in.
#[no_mangle]
pub static CyberpunkVR_FoveatedLightBuffersMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedLightUploads: AtomicU64 = AtomicU64::new(0);

/// Live switch for foveated ScreenSpaceReflections (cb6[44]):
/// 0 = off, 1 = conservative, 2 = balanced, 3 = aggressive.
#[no_mangle]
pub static CyberpunkVR_FoveatedSsrMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedSsrUploads: AtomicU64 = AtomicU64::new(0);

/// Live switch for foveated VolumetricFog scattering (cb6[32]):
/// 0 = off (1x1), 1 = balanced (2x1 outer), 2 = performance (2x1 mid, 2x2 outer).
#[no_mangle]
pub static CyberpunkVR_FoveatedFogMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedFogUploads: AtomicU64 = AtomicU64::new(0);
/// Live switch: 1 = follow the unified foveated region (`foveated::region_radii` + centers, default);
/// 0 = uncoupled fixed `[0.22, 0.36]` (`[0.22, 0.34]` for LightBuffers).
#[no_mangle]
pub static CyberpunkVR_FoveatedRasterTighten: AtomicU32 = AtomicU32::new(1);

/// Live switch for foveated NRD ReLAX RT denoiser passes in RayTracingFilterOutput (cb6[45]):
/// 0 = off, 1 = balanced (outer PrePass skip + outer A-Trous step>=4 skip + mid 4-tap cardinal),
/// 2 = high (mid+outer PrePass skip + outer all A-Trous skip + mid step>=4 skip).
#[no_mangle]
pub static CyberpunkVR_FoveatedRtFilterMode: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedRtFilterUploads: AtomicU64 = AtomicU64::new(0);

/// Live switch for foveated RT/PT DXR RayGens, RTXDI RayGens, RTXDI Spatial CS, and `FilterRayTracedLocalShadow`
/// via `gCommonConstants[207]`: 0 = off (bit-exact native), 1 = Balanced, 2 = Performance.
#[no_mangle]
pub static CyberpunkVR_FoveatedRtTraceMode: AtomicU32 = AtomicU32::new(0);
/// Live switch: 1 = follow the unified foveated region (`foveated::region_radii` + centers, default);
/// 0 = uncoupled fixed `[0.22, 0.36]`.
#[no_mangle]
pub static CyberpunkVR_FoveatedRtTighten: AtomicU32 = AtomicU32::new(1);
/// Live switch for 3-ring far-periphery DXR compaction in `cb6[207].w` (Mode 2 outer ring):
/// 0 = Off (2x2 outer + RTXDI Spatial CS default; eliminates the 4x4 wet-asphalt firefly regression and is clean under FovDLSS-RR),
/// 1 = 4x2 PT+RTXDI (opt-in experimental; ~0.3-0.5 ms extra but can show 4x2 glossy/wet-asphalt artifacts),
/// 2 = 4x4 PT+RTXDI (experimental; 4x4 PT interior pixels bypass DLSS-RR's 3x3 firefly filter),
/// 3 = 4x2 PT only, 4 = 4x4 PT only, 5 = 4x4 PT + 4x2 RTXDI.
#[no_mangle]
pub static CyberpunkVR_FoveatedPtFarMode: AtomicU32 = AtomicU32::new(0);
/// Live override for `r_far` UV radius in thousandths (0 = auto `(r_out + 0.10).min(0.98)`).
#[no_mangle]
pub static CyberpunkVR_FoveatedPtFarRadiusMilli: AtomicU32 = AtomicU32::new(0);
/// Live switch for whole-warp foveated RTXDI Spatial Resampling compute (`cb6[207].w` bit 24):
/// 0 = Off, 1 = On (default; active only when `FoveatedRtTraceMode >= 1`).
#[no_mangle]
pub static CyberpunkVR_FoveatedRtxdiSpatial: AtomicU32 = AtomicU32::new(1);
/// Foveated RT local shadows (`xr_shadow_checker`, tools/asym_tests/shadow_checker_shaders.py): sent to the local
/// shadow RayGen twin 9487cc6fab9a6e76 in `gCommonConstants[206].w` (unused tail padding of the 3300 B struct, keeping
/// `cb6[207].w` free for PT/RTXDI far-periphery & RTXDI spatial flags). Bits 0..15 = radius in thousandths of the eye's
/// half-diagonal (0 = off), bit 17 = 1 in 4 instead of 1 in 2, bit 18 = centre on gaze, bit 20 = debug dark skip.
#[no_mangle]
pub static CyberpunkVR_ShadowCheckerRadius: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_DebugFoveatedRtTraceUploads: AtomicU64 = AtomicU64::new(0);

/// The exports.
#[repr(C)]
pub struct Runtime {
    /// CyberpunkVR_AsymAoBlockSize, CyberpunkVR_AsymAoPatch, CyberpunkVR_AsymAoPatchLoaded.
    pub ao_block_size: *const u32,
    pub ao_patch: *const AtomicU32,
    pub ao_patch_loaded: *const AtomicU32,
    /// CyberpunkVR_DebugAsymAoPatched[3]: MAIN, second view, neither.
    pub ao_patched: *mut u64,
    /// CyberpunkVR_EngineStereoAoHalves; CyberpunkVR_DebugEngineStereoAo[2]: turned to two halves, left alone.
    pub engine_stereo_ao_halves: *const AtomicU32,
    pub engine_stereo_ao: *mut u64,
    /// CyberpunkVR_ExpoCentreBlockSize, CyberpunkVR_ExposureCentre, CyberpunkVR_ExposureCentreLoaded.
    pub expo_block_size: *const u32,
    pub exposure_centre: *const AtomicU32,
    pub exposure_centre_loaded: *const AtomicU32,
    /// CyberpunkVR_DebugExpoCentred[3].
    pub expo_centred: *mut u64,
    /// CyberpunkVR_HudFlatInEye, CyberpunkVR_HudFlatInEyeBlocks, CyberpunkVR_HudShadowOffset, CyberpunkVR_HudEngineCurvature[2]
    /// (the engine's HUD bend, kept for the HUD panel's composite), CyberpunkVR_RuntimeDiagnostics.
    pub hud_flat_in_eye: *const i32,
    pub hud_flat_blocks: *const core::sync::atomic::AtomicU64,
    pub hud_shadow_offset: *const f32,
    pub hud_engine_curvature: *mut f32,
    pub runtime_diagnostics: *const i32,
    /// The environment meter (CyberpunkVR_ExposureMemory and its tuning) and its counters/parameters.
    pub exposure_memory: *const AtomicU32,
    pub exposure_memory_mode: *const u32,
    pub exposure_memory_write: *const f32,
    pub exposure_memory_age: *const f32,
    pub exposure_memory_distance: *const f32,
    pub exposure_memory_surprise: *const f32,
    pub exposure_level_time: *const f32,
    pub exposure_hemisphere: *const f32,
    pub exposure_gaze_gain: *const f32,
    pub exposure_gaze_limit: *const f32,
    pub debug_expo_env: *mut u64,
    pub debug_expo_env_params: *mut f32,
}
// SAFETY: exported variables of the C++ half, alive for the process.
unsafe impl Sync for Runtime {}
unsafe impl Send for Runtime {}

static RUNTIME: AtomicPtr<Runtime> = AtomicPtr::new(core::ptr::null_mut());

fn runtime() -> Option<&'static Runtime> {
    // SAFETY: attached once with a pointer the C++ half keeps for the process.
    unsafe { RUNTIME.load(Ordering::Acquire).as_ref() }
}

#[no_mangle]
pub extern "C" fn cvr_block_rewrites_attach(runtime: *mut Runtime) {
    RUNTIME.store(runtime, Ordering::Release);
}

fn bump(counters: *mut u64, i: usize) {
    // SAFETY: an exported counter array of the C++ half.
    unsafe {
        let p = counters.add(i);
        core::ptr::write_volatile(p, core::ptr::read_volatile(p).wrapping_add(1));
    }
}
fn flag(p: *const AtomicU32) -> bool {
    // SAFETY: an exported switch.
    unsafe { (*p).load(Ordering::Relaxed) != 0 }
}

/// A centre coordinate in the twins' signed 1/16384 units.
pub fn fixed(v: f32) -> u32 {
    let q = (v * 16384.0).round().clamp(-32768.0, 32767.0);
    (q as i16 as u16) as u32
}
/// x | y << 16.
pub fn packed(c: [f32; 2]) -> u32 {
    fixed(c[0]) | (fixed(c[1]) << 16)
}

fn put_u32(out: &mut [u8], at: usize, v: u32) {
    out[at..at + 4].copy_from_slice(&v.to_ne_bytes());
}
fn get_f32(out: &[u8], at: usize) -> f32 {
    f32::from_ne_bytes(out[at..at + 4].try_into().unwrap_or([0; 4]))
}

/// The view's centre (shift x, -shift y), or the middle when the side has no window of its own.
fn centre(side: i32) -> [f32; 2] {
    match asym_projection::view_window_of(side) {
        Some(w) if w.shift_x.is_finite() && w.shift_y.is_finite() => [w.shift_x, -w.shift_y],
        _ => [0.0, 0.0],
    }
}

/// The engine-stereo part of the AO block: the two-halves mode with each eye's centre, when the eyes' tangents in rows
/// 12/13 are usable. `eyes` are the eye cameras' (shift x, shift y), or None for one shared window (both MAIN's).
pub fn ao_stereo_halves(
    out: &mut [u8],
    c: [f32; 2],
    eyes: Option<[[f32; 2]; 2]>,
    separation: f32,
) -> bool {
    let tl = [get_f32(out, 12 * 16), get_f32(out, 12 * 16 + 4)];
    let tr = [get_f32(out, 13 * 16), get_f32(out, 13 * 16 + 4)];
    let (mut cl, mut cr) = (c, c);
    if let Some(e) = eyes {
        cl = [e[0][0], -e[0][1]];
        cr = [e[1][0], -e[1][1]];
    }
    if (tl[0] + tl[1] + tr[0] + tr[1]).is_finite()
        && tl[0] > 0.0
        && tl[1] > 0.0
        && (tl[0] - tr[0]).abs() < 1e-3
        && (tl[1] - tr[1]).abs() < 1e-3
    {
        out[0..4].copy_from_slice(&tl[0].to_ne_bytes());
        out[4..8].copy_from_slice(&tl[1].to_ne_bytes());
        put_u32(out, 12 * 16 + 8, packed(cl));
        put_u32(out, 12 * 16 + 12, AO_STEREO_TAG);
        put_u32(out, 13 * 16 + 12, packed(cr));
        put_u32(out, 14 * 16 + 4, 1);
        out[14 * 16 + 12..14 * 16 + 16].copy_from_slice(&separation.to_ne_bytes());
        true
    } else {
        false
    }
}

/// ao_centre_write: true with the block to ship in `out`.
///
/// # Safety
/// `src` is the engine's block of `size` bytes; `out` has room for AO_BLOCK_MAX bytes.
#[no_mangle]
pub unsafe extern "C" fn cvr_ao_centre_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> bool {
    let Some(rt) = runtime() else { return false };
    // SAFETY: the export.
    let want = unsafe { core::ptr::read_volatile(rt.ao_block_size) };
    if want == 0
        || size != want
        || size > AO_BLOCK_MAX
        || (size as usize) < (AO_CENTRE_ROW + 1) * 16
        || src.is_null()
        || out.is_null()
    {
        return false;
    }
    if !flag(rt.ao_patch) || !flag(rt.ao_patch_loaded) {
        return false;
    }
    let c = centre(side);
    // SAFETY: the caller's buffer.
    let out = unsafe { core::slice::from_raw_parts_mut(out, size as usize) };
    if !code::read_bytes(src as usize, out) {
        return false;
    }
    put_u32(out, AO_CENTRE_ROW * 16 + 8, packed(c));
    put_u32(out, AO_CENTRE_ROW * 16 + 12, AO_CENTRE_TAG);
    bump(
        rt.ao_patched,
        if side == 0 || side == 1 {
            side as usize
        } else {
            2
        },
    );
    if engine_stereo::enabled()
        && engine_stereo::rendering()
        && flag(rt.engine_stereo_ao_halves)
        && size >= 15 * 16
    {
        let eyes = match (engine_stereo::eye_window(0), engine_stereo::eye_window(1)) {
            (Some(a), Some(b)) if (a.shift_x + a.shift_y + b.shift_x + b.shift_y).is_finite() => {
                Some([[a.shift_x, a.shift_y], [b.shift_x, b.shift_y]])
            }
            _ => None,
        };
        let halves = ao_stereo_halves(out, c, eyes, engine_stereo::eye_separation());
        bump(rt.engine_stereo_ao, if halves { 0 } else { 1 });
    }
    true
}

#[cfg(feature = "rust-build")]
unsafe extern "C" {
    static CyberpunkVR_MainIsRightEye: i32;
}

#[cfg(feature = "rust-build")]
fn main_is_right_eye() -> bool {
    // SAFETY: exported i32 switch owned by the plugin for the lifetime of the process.
    unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_MainIsRightEye) != 0 }
}

#[cfg(not(feature = "rust-build"))]
fn main_is_right_eye() -> bool {
    true
}

fn pack_unorm16_pair(a: f32, b: f32) -> u32 {
    let qa = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.5 };
    let qb = if b.is_finite() { b.clamp(0.0, 1.0) } else { 0.5 };
    let lo = (qa * 65535.0).round() as u32;
    let hi = (qb * 65535.0).round() as u32;
    (lo & 0xFFFF) | ((hi & 0xFFFF) << 16)
}

/// Reads both eyes' lens axes and (when needed) asymmetric frustum sums under a single `VIEWS` lock.
#[cfg(feature = "rust-build")]
fn eye_foveation_geometry(need_asym: bool) -> ([[f32; 2]; 2], Option<[f32; 2]>) {
    if !crate::eye_windows::projection_active() {
        return ([[0.5, 0.5], [0.5, 0.5]], None);
    }
    match crate::eye_windows::eye_windows(true) {
        Some(w) => {
            let axes = [
                crate::foveated::axis_of(w[0].l, w[0].r, w[0].d, w[0].u),
                crate::foveated::axis_of(w[1].l, w[1].r, w[1].d, w[1].u),
            ];
            let asym = need_asym.then_some([w[0].l + w[0].r, w[1].l + w[1].r]);
            (axes, asym)
        }
        None => ([[0.5, 0.5], [0.5, 0.5]], None),
    }
}
#[cfg(not(feature = "rust-build"))]
fn eye_foveation_geometry(_need_asym: bool) -> ([[f32; 2]; 2], Option<[f32; 2]>) {
    ([[0.5, 0.5], [0.5, 0.5]], None)
}

fn resolve_foveation_geometry_with_tighten(
    skip: bool,
    ring_span: f32,
    tighten: bool,
    need_asym: bool,
) -> ([f32; 2], [f32; 2], [f32; 2], Option<[f32; 2]>) {
    if skip {
        return ([0.5, 0.5], [0.5, 0.5], [0.22, 0.22 + ring_span], None);
    }
    let (base, asym) = eye_foveation_geometry(need_asym);
    if tighten {
        let region = crate::foveated::cvr_foveated_get_applied_settings();
        let (left_uv, right_uv) = crate::foveated::resolve_region_centers(base, region);
        let radii = crate::foveated::region_radii(region, ring_span);
        (left_uv, right_uv, radii, asym)
    } else {
        let resolved = crate::eye_gaze::resolve_eye_centers(base, 20.0, 20.0, 0.0, 0.0);
        (
            resolved[0].unwrap_or(base[0]),
            resolved[1].unwrap_or(base[1]),
            [0.22, 0.22 + ring_span],
            asym,
        )
    }
}

fn resolve_foveation_geometry(skip: bool, ring_span: f32, tighten: bool) -> ([f32; 2], [f32; 2], [f32; 2]) {
    let (l, r, radii, _) = resolve_foveation_geometry_with_tighten(skip, ring_span, tighten, false);
    (l, r, radii)
}

fn stereo_or_aer_mode(side: i32, engine_stereo_on: bool, engine_stereo_rendering: bool, mode: u32) -> (bool, u32) {
    let stereo_active = engine_stereo_on && engine_stereo_rendering;
    let effective = if (side != 0 && side != 1) || (engine_stereo_on && (!engine_stereo_rendering || side != 0)) {
        0
    } else {
        mode.min(3)
    };
    (stereo_active, effective)
}

#[allow(clippy::too_many_arguments)]
fn pack_foveation_row(
    out: &mut [u8],
    row: usize,
    tag_hi24: u32,
    stereo_active: bool,
    side: i32,
    main_is_right: bool,
    effective_mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) {
    if effective_mode == 0 {
        put_u32(out, row, 0);
        put_u32(out, row + 4, 0);
        put_u32(out, row + 8, 0);
        put_u32(out, row + 12, tag_hi24);
        return;
    }
    let slot_x = if stereo_active {
        left_uv
    } else if (side == 0) == main_is_right {
        right_uv
    } else {
        left_uv
    };
    put_u32(out, row, pack_unorm16_pair(slot_x[0], slot_x[1]));
    put_u32(out, row + 4, pack_unorm16_pair(right_uv[0], right_uv[1]));
    put_u32(out, row + 8, pack_unorm16_pair(radii[0], radii[1]));
    put_u32(out, row + 12, tag_hi24 | effective_mode);
}

static AO_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static LIGHT_BUF_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static SSR_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static FOG_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static RT_FILTER_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static RT_TRACE_FOVEATION_EVER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Per-Present frame counter used to advance each eye's VolumetricFog checkerboard phase once per eye-frame.
static FOG_PRESENT_SEQ: AtomicU32 = AtomicU32::new(0);
/// Per-eye packed `(last_present_tag << 32) | eye_frame_seq` so EngineStereo, 2-view stereo, and AER all advance
/// exactly 1 phase per eye-frame while multiple 800B fog uploads within the same Present share one phase.
static FOG_EYE_PHASE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Advances the VolumetricFog temporal Present counter once per Present.
pub fn note_fog_present() {
    FOG_PRESENT_SEQ.fetch_add(1, Ordering::Relaxed);
}

fn fog_eye_phase_seq_in(state: &[AtomicU64; 2], side: i32, present_seq: u32) -> u32 {
    let slot = if side == 1 { 1 } else { 0 };
    let tag = u64::from(present_seq).wrapping_add(1);
    let tag = if tag == 0 { 1 } else { tag };
    let mut cur = state[slot].load(Ordering::Relaxed);
    loop {
        let last_tag = cur >> 32;
        let seq = cur as u32;
        if last_tag == tag {
            return seq;
        }
        let next_seq = if last_tag == 0 { 0 } else { seq.wrapping_add(1) };
        let next = (tag << 32) | u64::from(next_seq);
        match state[slot].compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next_seq,
            Err(actual) => cur = actual,
        }
    }
}

/// True when foveated AO reduces cone counts (mode 2 balanced / mode 3 aggressive). Mode 1 (sky/no-AO early-out)
/// is built unconditionally into the clean `asym_ao_es` twin so it never needs the dynamic-loop `asym_ao_es_fov` twin.
pub fn ao_foveation_cones_enabled() -> bool {
    CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed) >= 2
}
/// True once foveated AO has been enabled in this process (avoids lock + CB growth while default-off, while still
/// clearing stale magic tags if toggled back to 0 live).
pub fn ao_foveation_active() -> bool {
    if CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed) != 0 {
        AO_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        AO_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}
pub fn light_buffers_foveation_enabled() -> bool {
    CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed) != 0
}
pub fn light_buffers_foveation_active() -> bool {
    if CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed) != 0 {
        LIGHT_BUF_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        LIGHT_BUF_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}
pub fn ssr_foveation_enabled() -> bool {
    CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed) != 0
}
pub fn ssr_foveation_active() -> bool {
    if CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed) != 0 {
        SSR_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        SSR_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}
pub fn fog_foveation_active() -> bool {
    if CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed) != 0 {
        FOG_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        FOG_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}
pub fn rt_filter_foveation_active() -> bool {
    if CyberpunkVR_FoveatedRtFilterMode.load(Ordering::Relaxed) != 0 {
        RT_FILTER_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        RT_FILTER_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}
pub fn rt_trace_foveation_active() -> bool {
    if CyberpunkVR_FoveatedRtTraceMode.load(Ordering::Relaxed) != 0
        || CyberpunkVR_ShadowCheckerRadius.load(Ordering::Relaxed) != 0
    {
        RT_TRACE_FOVEATION_EVER.store(true, Ordering::Relaxed);
        true
    } else {
        RT_TRACE_FOVEATION_EVER.load(Ordering::Relaxed)
    }
}

/// Writes DrawConeAO foveation parameters into cb3[15] (bytes 240..255) inside the same 256-byte D3D12 CBV slot.
#[allow(clippy::too_many_arguments)]
pub fn ao_foveation_pack_row15(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) -> u32 {
    if size != AO_BLOCK_BYTES || out.len() < AO_FOVEATED_BYTES as usize {
        return size;
    }
    let tag12 = u32::from_ne_bytes(
        out[AO_CENTRE_ROW * 16 + 12..AO_CENTRE_ROW * 16 + 16]
            .try_into()
            .unwrap_or([0; 4]),
    );
    let stereo_halves = tag12 == AO_STEREO_TAG;
    let effective_mode = if (side != 0 && side != 1) || (engine_stereo_on && (!stereo_halves || side != 0)) {
        0
    } else {
        mode.min(3)
    };
    pack_foveation_row(
        out,
        15 * 16,
        AO_FOVEATED_TAG_HI24,
        stereo_halves,
        side,
        main_is_right,
        effective_mode,
        left_uv,
        right_uv,
        radii,
    );
    AO_FOVEATED_BYTES
}

/// Extends a 240-byte DrawConeAO constant block (verified >= 256B capacity) to 256 bytes with live gaze/radii/mode in cb3[15].
///
/// # Safety
/// `out` has room for at least `AO_BLOCK_MAX` (>= 256) bytes, with `out[..size]` already populated.
pub unsafe fn ao_foveation_extend(out: *mut u8, size: u32, side: i32) -> u32 {
    if size != AO_BLOCK_BYTES || out.is_null() || AO_BLOCK_MAX < AO_FOVEATED_BYTES {
        return size;
    }
    let mode = CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed).min(3);
    // SAFETY: caller provides an `AO_BLOCK_MAX`-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, AO_FOVEATED_BYTES as usize) };
    let tighten = CyberpunkVR_FoveatedRasterTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii) =
        resolve_foveation_geometry(mode == 0 || (side != 0 && side != 1), 0.14, tighten);
    let ship = ao_foveation_pack_row15(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo::enabled(),
        mode,
        left_uv,
        right_uv,
        radii,
    );
    if ship == AO_FOVEATED_BYTES {
        CyberpunkVR_DebugFoveatedAoUploads.fetch_add(1, Ordering::Relaxed);
    }
    ship
}

/// Writes RenderLightBuffers foveation parameters into cb6[12] (bytes 192..207) inside the same 256-byte D3D12 CBV page.
#[allow(clippy::too_many_arguments)]
pub fn light_buffers_foveation_pack_row12(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) -> u32 {
    if size != LIGHT_BUF_BLOCK_BYTES || out.len() < LIGHT_BUF_FOVEATED_BYTES as usize {
        return size;
    }
    let (stereo_active, effective_mode) = stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode);
    pack_foveation_row(
        out,
        12 * 16,
        LIGHT_BUF_FOVEATED_TAG_HI24,
        stereo_active,
        side,
        main_is_right,
        effective_mode,
        left_uv,
        right_uv,
        radii,
    );
    LIGHT_BUF_FOVEATED_BYTES
}

/// Copies a 192-byte RenderLightBuffers cb6 upload into `out` and extends it to 208 bytes with live gaze/radii/mode in cb6[12].
///
/// # Safety
/// `src` points to `size` bytes; `out` has room for at least `LIGHT_BUF_FOVEATED_BYTES` (208) bytes.
pub unsafe fn light_buffers_foveation_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> Option<u32> {
    if size != LIGHT_BUF_BLOCK_BYTES || src.is_null() || out.is_null() {
        return None;
    }
    // SAFETY: caller provides a 256-byte scratch buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, LIGHT_BUF_FOVEATED_BYTES as usize) };
    if !code::read_bytes(src as usize, &mut buf[..LIGHT_BUF_BLOCK_BYTES as usize]) {
        return None;
    }
    let mode = CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed).min(3);
    let engine_stereo_on = engine_stereo::enabled();
    let engine_stereo_rendering = engine_stereo::rendering();
    let (_, effective) = stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode);
    let tighten = CyberpunkVR_FoveatedRasterTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii) = resolve_foveation_geometry(effective == 0, 0.12, tighten);
    let ship = light_buffers_foveation_pack_row12(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo_on,
        engine_stereo_rendering,
        mode,
        left_uv,
        right_uv,
        radii,
    );
    if ship == LIGHT_BUF_FOVEATED_BYTES {
        CyberpunkVR_DebugFoveatedLightUploads.fetch_add(1, Ordering::Relaxed);
        Some(ship)
    } else {
        None
    }
}

/// Writes ScreenSpaceReflections foveation parameters into cb6[44] (bytes 704..719) inside the same 768-byte CBV page.
#[allow(clippy::too_many_arguments)]
pub fn ssr_foveation_pack_row44(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) -> u32 {
    if (size != SSR_BLOCK_BYTES && size != SSR_MERGE_BYTES) || out.len() < SSR_FOVEATED_BYTES as usize {
        return size;
    }
    if size == SSR_BLOCK_BYTES {
        // Zero ssr_merge rows 41..43 so wide_merge's tag (row 41.w) stays 0 when ssr_merge did not run.
        out[SSR_BLOCK_BYTES as usize..SSR_MERGE_BYTES as usize].fill(0);
    }
    let (stereo_active, effective_mode) = stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode);
    pack_foveation_row(
        out,
        44 * 16,
        SSR_FOVEATED_TAG_HI24,
        stereo_active,
        side,
        main_is_right,
        effective_mode,
        left_uv,
        right_uv,
        radii,
    );
    SSR_FOVEATED_BYTES
}

/// Extends an already-populated 656- or 704-byte SSR cb6 buffer in `out` to 720 bytes with live gaze/radii/mode in cb6[44].
///
/// # Safety
/// `out` has room for at least `SSR_FOVEATED_BYTES` (720) bytes, with `out[..size]` already populated.
pub unsafe fn ssr_foveation_extend(out: *mut u8, size: u32, side: i32) -> u32 {
    if (size != SSR_BLOCK_BYTES && size != SSR_MERGE_BYTES) || out.is_null() {
        return size;
    }
    // SAFETY: caller provides a 720-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, SSR_FOVEATED_BYTES as usize) };
    let mode = CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed).min(3);
    let engine_stereo_on = engine_stereo::enabled();
    let engine_stereo_rendering = engine_stereo::rendering();
    let (_, effective) = stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode);
    let tighten = CyberpunkVR_FoveatedRasterTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii) = resolve_foveation_geometry(effective == 0, 0.14, tighten);
    let ship = ssr_foveation_pack_row44(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo_on,
        engine_stereo_rendering,
        mode,
        left_uv,
        right_uv,
        radii,
    );
    if ship == SSR_FOVEATED_BYTES {
        CyberpunkVR_DebugFoveatedSsrUploads.fetch_add(1, Ordering::Relaxed);
    }
    ship
}

/// Copies a 656-byte SSR cb6 upload into `out` and extends it to 720 bytes with live gaze/radii/mode in cb6[44].
///
/// # Safety
/// `src` points to `size` bytes; `out` has room for at least `SSR_FOVEATED_BYTES` (720) bytes.
pub unsafe fn ssr_foveation_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> Option<u32> {
    if size != SSR_BLOCK_BYTES || src.is_null() || out.is_null() {
        return None;
    }
    // SAFETY: caller provides a 720-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, SSR_FOVEATED_BYTES as usize) };
    if !code::read_bytes(src as usize, &mut buf[..SSR_BLOCK_BYTES as usize]) {
        return None;
    }
    let ship = unsafe { ssr_foveation_extend(out, size, side) };
    (ship == SSR_FOVEATED_BYTES).then_some(ship)
}

#[derive(Clone, Copy)]
struct SsrCrossCache {
    valid: bool,
    /// Row-major 3x4 (clip x, y, w) mapping Left eye screen -> Right eye clip (unscaled by W, H).
    l2r: [f32; 12],
    /// Row-major 3x4 (clip x, y, w) mapping Right eye screen -> Left eye clip (unscaled by W, H).
    r2l: [f32; 12],
}

static SSR_CROSS_CACHE: std::sync::Mutex<SsrCrossCache> = std::sync::Mutex::new(SsrCrossCache {
    valid: false,
    l2r: [0.0; 12],
    r2l: [0.0; 12],
});

const SPC_EYE_START_ROW: usize = 85;
const SPC_EYE_SLICE_BYTES: usize = 36 * 16; // cb12[85..=120]

/// Computes the two unscaled 3x4 cross-eye reprojection matrices (`F_other * I_this`) from `cb12[85..=120]`:
///   - `I_L`: rows 85..=88 (rel 0..=3),   `F_L`: rows 97, 98, 100 (rel 12, 13, 15)
///   - `I_R`: rows 105..=108 (rel 20..=23), `F_R`: rows 117, 118, 120 (rel 32, 33, 35)
/// Returns `None` if either eye's forward perspective row is zero or non-finite (e.g. mono/blank upload).
pub(crate) fn compute_ssr_cross_matrices_from_slice(slice: &[u8]) -> Option<([f32; 12], [f32; 12])> {
    if slice.len() < SPC_EYE_SLICE_BYTES {
        return None;
    }
    let row4 = |rel: usize| -> [f64; 4] {
        let base = rel * 16;
        [
            read_f32_le(slice, base) as f64,
            read_f32_le(slice, base + 4) as f64,
            read_f32_le(slice, base + 8) as f64,
            read_f32_le(slice, base + 12) as f64,
        ]
    };
    let norm2 = |v: [f64; 4]| v[0] * v[0] + v[1] * v[1] + v[2] * v[2] + v[3] * v[3];
    let fl_w = row4(15);
    let fr_w = row4(35);
    let il_w = row4(3);
    let ir_w = row4(23);
    if !(norm2(fl_w) > 1e-12 && norm2(fr_w) > 1e-12 && norm2(il_w) > 1e-12 && norm2(ir_w) > 1e-12) {
        return None;
    }
    let mul = |inv_rel: usize, fwd_rel: usize| -> Option<[f32; 12]> {
        let inv = [
            row4(inv_rel),
            row4(inv_rel + 1),
            row4(inv_rel + 2),
            row4(inv_rel + 3),
        ];
        let fwd = [row4(fwd_rel), row4(fwd_rel + 1), row4(fwd_rel + 3)];
        let mut m = [0.0f32; 12];
        for r in 0..3 {
            for c in 0..4 {
                let d = fwd[r][0] * inv[c][0]
                    + fwd[r][1] * inv[c][1]
                    + fwd[r][2] * inv[c][2]
                    + fwd[r][3] * inv[c][3];
                let v = d as f32;
                if !v.is_finite() {
                    return None;
                }
                m[r * 4 + c] = v;
            }
        }
        Some(m)
    };
    let l2r = mul(0, 32)?;
    let r2l = mul(20, 12)?;
    Some((l2r, r2l))
}

/// Captures the active frame's per-eye screen-to-world and world-to-clip matrices from the 2576-byte
/// `SharedPixelConsts` (`cb12`) upload once per frame so SSR compute shaders read the pre-multiplied 3x4
/// matrix straight from `cb6[45..47]` with zero LDS and zero entry barrier.
///
/// # Safety
/// `src` points to `size` bytes (read guarded via `code::read_bytes`).
pub unsafe fn observe_shared_pixel_consts(size: u32, src: *const u8) {
    if size != SHARED_PIXEL_CONSTS_BYTES || src.is_null() {
        return;
    }
    let mut slice = [0u8; SPC_EYE_SLICE_BYTES];
    if !code::read_bytes(src as usize + SPC_EYE_START_ROW * 16, &mut slice) {
        return;
    }
    let Some((l2r, r2l)) = compute_ssr_cross_matrices_from_slice(&slice) else {
        return;
    };
    let mut cache = SSR_CROSS_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    cache.l2r = l2r;
    cache.r2l = r2l;
    cache.valid = true;
}

/// Writes the active eye's pre-multiplied 3x4 cross-eye reprojection matrix `M = F_other * I_this * diag(W, H, 1, 1)`
/// into `cb6[45..47]` (bytes `720..767`, same 3x256B = 768B D3D12 CBV page as `CB_SSRRaymarch`).
///
/// Preserves bytes `0..size` (including `ssr_merge` rows 41..43 and foveation row 44 when present) and zeroes any gap
/// `size..720`. When stereo is inactive or matrices are unavailable, zeroes `cb6[45..47]` so `cw = 0` cleanly disables
/// cross-eye reprojection in shaders.
pub(crate) fn ssr_cross_pack_rows45_47(
    out: &mut [u8],
    size: u32,
    side: i32,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    matrices: Option<([f32; 12], [f32; 12])>,
) -> u32 {
    if (size != SSR_BLOCK_BYTES && size != SSR_MERGE_BYTES && size != SSR_FOVEATED_BYTES)
        || out.len() < SSR_CROSS_BYTES as usize
    {
        return size;
    }
    let row45 = 45 * 16; // byte 720
    if (size as usize) < row45 {
        out[size as usize..row45].fill(0);
    }
    let eye = u32::from_le_bytes(out[40 * 16 + 12..40 * 16 + 16].try_into().unwrap_or([0; 4]));
    let w = read_f32_le(out, 33 * 16);
    let h = read_f32_le(out, 33 * 16 + 4);
    let raw = if engine_stereo_on
        && engine_stereo_rendering
        && side == 0
        && w.is_finite()
        && w > 0.0
        && h.is_finite()
        && h > 0.0
    {
        matrices.and_then(|(l2r, r2l)| match eye {
            1 => Some(l2r),
            2 => Some(r2l),
            _ => None,
        })
    } else {
        None
    };
    if let Some(m) = raw {
        for r in 0..3 {
            let base = row45 + r * 16;
            let vals = [m[r * 4] * w, m[r * 4 + 1] * h, m[r * 4 + 2], m[r * 4 + 3]];
            for (c, v) in vals.into_iter().enumerate() {
                out[base + c * 4..base + c * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    } else {
        out[row45..SSR_CROSS_BYTES as usize].fill(0);
    }
    SSR_CROSS_BYTES
}

/// Extends an already-populated 656-, 704-, or 720-byte SSR `cb6` buffer in `out` to 768 bytes with the pre-multiplied
/// cross-eye 3x4 reprojection matrix in `cb6[45..47]`.
///
/// # Safety
/// `out` has room for at least `SSR_CROSS_BYTES` (768) bytes, with `out[..size]` already populated.
pub unsafe fn ssr_cross_extend(out: *mut u8, size: u32, side: i32) -> u32 {
    if (size != SSR_BLOCK_BYTES && size != SSR_MERGE_BYTES && size != SSR_FOVEATED_BYTES)
        || out.is_null()
    {
        return size;
    }
    // SAFETY: caller provides a 768-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, SSR_CROSS_BYTES as usize) };
    let matrices = {
        let cache = SSR_CROSS_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        cache.valid.then_some((cache.l2r, cache.r2l))
    };
    ssr_cross_pack_rows45_47(
        buf,
        size,
        side,
        engine_stereo::enabled(),
        engine_stereo::rendering(),
        matrices,
    )
}

/// Writes VolumetricFog foveation parameters in-place into unused cb6[32] (bytes 512..527) of the 800B SVolFogConstants block.
/// When `effective_mode == 0`, writes `FOG_FOVEATED_TAG_HI24 | 0` so toggling off or rendering scope/mirror views
/// deterministically clears any stale tag on a reused CBV slot.
/// When active, packs 2 temporal-phase bits (`px` in bit 4, `py` in bit 5) derived from `eye_frame_seq` (visiting all 4
/// 2x2 corners `(0,0),(1,1),(0,1),(1,0)` with `px` flipping every eye-frame across EngineStereo, 2-view stereo, and AER)
/// so Cyberpunk's temporal fog reprojection + spatial blur never advects light unidirectionally across coarse froxels.
#[allow(clippy::too_many_arguments)]
pub fn fog_foveation_pack_row32(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    mode: u32,
    eye_frame_seq: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) -> bool {
    if size != FOG_BLOCK_BYTES || out.len() < FOG_BLOCK_BYTES as usize {
        return false;
    }
    let (stereo_active, effective_mode) =
        stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode.min(2));
    const PHASE_SEQ: [u32; 4] = [0b00, 0b11, 0b10, 0b01];
    let phase_idx = (eye_frame_seq & 3) as usize;
    let phase_ctl = if effective_mode != 0 {
        (PHASE_SEQ[phase_idx] << 4) | effective_mode
    } else {
        0
    };
    pack_foveation_row(
        out,
        FOG_FOVEATED_ROW * 16,
        FOG_FOVEATED_TAG_HI24,
        stereo_active,
        side,
        main_is_right,
        phase_ctl,
        left_uv,
        right_uv,
        radii,
    );
    true
}

/// Copies an 800-byte VolumetricFog cb6 upload into `out` and writes live gaze/radii/mode into unused cb6[32].
/// Caller gates on `fog_foveation_active()` and `shader_patches::asym_fog_active()` so untouched blocks ship with zero
/// overhead while default-off or when fog twins are unavailable.
///
/// # Safety
/// `src` points to `size` bytes; `out` has room for at least `FOG_BLOCK_BYTES` (800) bytes.
pub unsafe fn fog_foveation_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> Option<u32> {
    if size != FOG_BLOCK_BYTES || src.is_null() || out.is_null() {
        return None;
    }
    // SAFETY: caller provides an 800-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, FOG_BLOCK_BYTES as usize) };
    if !code::read_bytes(src as usize, buf) {
        return None;
    }
    let mode = CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed).min(2);
    let engine_stereo_on = engine_stereo::enabled();
    let engine_stereo_rendering = engine_stereo::rendering();
    let (_, effective) = stereo_or_aer_mode(side, engine_stereo_on, engine_stereo_rendering, mode);
    let tighten = CyberpunkVR_FoveatedRasterTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii) = resolve_foveation_geometry(effective == 0, 0.14, tighten);
    let eye_frame_seq = if effective != 0 {
        fog_eye_phase_seq_in(&FOG_EYE_PHASE, side, FOG_PRESENT_SEQ.load(Ordering::Relaxed))
    } else {
        0
    };
    if fog_foveation_pack_row32(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo_on,
        engine_stereo_rendering,
        mode,
        eye_frame_seq,
        left_uv,
        right_uv,
        radii,
    ) {
        CyberpunkVR_DebugFoveatedFogUploads.fetch_add(1, Ordering::Relaxed);
        Some(FOG_BLOCK_BYTES)
    } else {
        None
    }
}

fn read_f32_le(buf: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(buf[off..off + 4].try_into().unwrap_or([0; 4]))
}

/// Pure packer for foveated NRD ReLAX (`RayTracingFilterOutput`) cb6[45] (bytes 720..735).
///
/// Accepts `size == 704` (PrePass) or `size == 712` (A-Trous), zeroes bytes `size..720`, and packs:
///   cb6[45].x = pack_unorm16(gaze_u, gaze_v) for this eye
///   cb6[45].y = pack_unorm16(r_in, r_out)
///   cb6[45].z = RT_FOVEATED_TAG_HI24 | effective_mode
///   cb6[45].w = 0
///
/// Under `engine_stereo`, NRD dispatches Eye 0 and Eye 1 sequentially under `side == 0`; we identify
/// which eye a block belongs to directly from `dot(cb6[19].xyz, cb6[17].xyz)` (`dot(gFrustumForward, gFrustumRight)`),
/// whose sign equals `sign(l + r)` for asymmetric VR projections.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_filter_foveation_pack_row45(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    eye_asym_sums: Option<[f32; 2]>,
    mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
) -> u32 {
    if (size != NRD_RELAX_PREPASS_BYTES && size != NRD_RELAX_ATROUS_BYTES)
        || out.len() < NRD_RELAX_FOVEATED_BYTES as usize
    {
        return size;
    }
    let row = 45 * 16; // byte 720
    out[size as usize..row].fill(0);
    let effective_mode = if side != 0 && side != 1 {
        0
    } else if engine_stereo_on && (!engine_stereo_rendering || side != 0) {
        0
    } else if radii[0].is_finite() && radii[0] >= 1.42 {
        // Unified 100%x100% region (radii=[1.5, 1.5]): unorm16 clamps r_in to 1.0, which could still
        // clip opposite screen corners under off-center eye gaze (d^2 up to 2.0). Force mode 0 so
        // 100%x100% remains strictly native 1x1 everywhere.
        0
    } else {
        mode.min(2)
    };
    if effective_mode == 0 {
        put_u32(out, row, 0);
        put_u32(out, row + 4, 0);
        put_u32(out, row + 8, RT_FOVEATED_TAG_HI24);
        put_u32(out, row + 12, 0);
        return NRD_RELAX_FOVEATED_BYTES;
    }
    let gaze_uv = if engine_stereo_on {
        // cb6[17].xyz = gFrustumRight (bytes 272..283), cb6[19].xyz = gFrustumForward (bytes 304..315).
        let rx = read_f32_le(out, 17 * 16);
        let ry = read_f32_le(out, 17 * 16 + 4);
        let rz = read_f32_le(out, 17 * 16 + 8);
        let fx = read_f32_le(out, 19 * 16);
        let fy = read_f32_le(out, 19 * 16 + 4);
        let fz = read_f32_le(out, 19 * 16 + 8);
        let asym = fx * rx + fy * ry + fz * rz;
        if let Some([l_sum, r_sum]) = eye_asym_sums {
            if l_sum * r_sum < -1e-6 && asym.is_finite() && asym.abs() > 1e-4 {
                if (asym < 0.0) == (l_sum < 0.0) { left_uv } else { right_uv }
            } else {
                [(left_uv[0] + right_uv[0]) * 0.5, (left_uv[1] + right_uv[1]) * 0.5]
            }
        } else if asym.is_finite() && asym.abs() > 1e-4 {
            // Default Quest/OpenXR asymmetric convention: left eye wider temporally -> l+r < 0 -> dot < 0.
            if asym < 0.0 { left_uv } else { right_uv }
        } else {
            [(left_uv[0] + right_uv[0]) * 0.5, (left_uv[1] + right_uv[1]) * 0.5]
        }
    } else if (side == 0) == main_is_right {
        right_uv
    } else {
        left_uv
    };
    put_u32(out, row, pack_unorm16_pair(gaze_uv[0], gaze_uv[1]));
    put_u32(out, row + 4, pack_unorm16_pair(radii[0], radii[1]));
    put_u32(out, row + 8, RT_FOVEATED_TAG_HI24 | effective_mode);
    put_u32(out, row + 12, 0);
    NRD_RELAX_FOVEATED_BYTES
}

/// Copies a 704- or 712-byte NRD ReLAX cb6 upload into `out` and extends it to 736 bytes with live gaze/radii/mode in cb6[45].
///
/// # Safety
/// `src` points to `size` bytes; `out` has room for at least `NRD_RELAX_FOVEATED_BYTES` (736) bytes.
pub unsafe fn rt_filter_foveation_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> Option<u32> {
    if (size != NRD_RELAX_PREPASS_BYTES && size != NRD_RELAX_ATROUS_BYTES)
        || src.is_null()
        || out.is_null()
    {
        return None;
    }
    // SAFETY: caller provides a 736-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, NRD_RELAX_FOVEATED_BYTES as usize) };
    if !code::read_bytes(src as usize, &mut buf[..size as usize]) {
        return None;
    }
    let mode = CyberpunkVR_FoveatedRtFilterMode.load(Ordering::Relaxed).min(2);
    let engine_stereo_on = engine_stereo::enabled();
    let engine_stereo_rendering = engine_stereo::rendering();
    let skip_gaze = mode == 0
        || (side != 0 && side != 1)
        || (engine_stereo_on && (!engine_stereo_rendering || side != 0));
    let tighten = CyberpunkVR_FoveatedRtTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii, eye_asym) =
        resolve_foveation_geometry_with_tighten(skip_gaze, 0.14, tighten, engine_stereo_on);
    let ship = rt_filter_foveation_pack_row45(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo_on,
        engine_stereo_rendering,
        eye_asym,
        mode,
        left_uv,
        right_uv,
        radii,
    );
    if ship == NRD_RELAX_FOVEATED_BYTES {
        CyberpunkVR_DebugFoveatedRtFilterUploads.fetch_add(1, Ordering::Relaxed);
        Some(ship)
    } else {
        None
    }
}

/// Pure packer for foveated RT/PT/RTXDI DXR RayGens, RTXDI Spatial CS, local-shadow RayGen (`9487cc6fab9a6e76`),
/// and `FilterRayTracedLocalShadow` via `gCommonConstants[206..207]` (bytes 3308..3327).
///
/// Accepts `size == 3312` (the engine's 0xCF0-byte CbUpload size) or `3300` (DXIL layout size), preserves bytes
/// `0..3300` (including `cb6[206].x` at `3296..3299`), zeroes any gap `size..3312`, and packs:
///   cb6[206].w = `shadow_checker` (`xr_shadow_checker` bitfield) on active eye passes, else 0
///   cb6[207].x = pack_unorm16(gaze_u, gaze_v) for this eye (`cb6[204].w == 1` left, `2` right under engine_stereo)
///   cb6[207].y = pack_unorm16(r_in, r_out) when `effective_mode != 0`, else 0
///   cb6[207].z = RT_FOVEATED_TAG_HI24 | effective_mode
///   cb6[207].w = `far_word` (unorm16 `r_far` | `pt_far << 16` | `rtxdi_far << 20` | `rtxdi_spatial << 24`) when `effective_mode != 0`, else 0
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_trace_foveation_pack_row207(
    out: &mut [u8],
    size: u32,
    side: i32,
    main_is_right: bool,
    engine_stereo_on: bool,
    engine_stereo_rendering: bool,
    mode: u32,
    left_uv: [f32; 2],
    right_uv: [f32; 2],
    radii: [f32; 2],
    far_word: u32,
    shadow_checker: u32,
) -> u32 {
    if (size != RT_COMMON_BYTES && size != RT_COMMON_LEGACY_BYTES)
        || out.len() < RT_COMMON_FOVEATED_BYTES as usize
    {
        return size;
    }
    let row = 207 * 16; // byte 3312
    out[size as usize..row].fill(0);
    let invalid_eye = (side != 0 && side != 1) || (engine_stereo_on && (!engine_stereo_rendering || side != 0));
    let effective_mode = if invalid_eye {
        0
    } else if radii[0].is_finite() && radii[0] >= 1.42 {
        // Unified 100%x100% region (radii=[1.5, 1.5]): unorm16 clamps r_in to 1.0, which could still
        // clip opposite screen corners under off-center eye gaze (d^2 up to 2.0). Force mode 0 so
        // 100%x100% remains strictly native 1x1 everywhere.
        0
    } else {
        mode.min(2)
    };
    let effective_shadow = if invalid_eye { 0 } else { shadow_checker };
    // Always write cb6[206].w (unused tail padding bytes 3308..3311) so uninitialized C++ struct padding
    // can never spuriously enable the local-shadow checker when `xr_shadow_checker=0`.
    put_u32(out, 206 * 16 + 12, effective_shadow);
    if effective_mode == 0 && effective_shadow == 0 {
        put_u32(out, row, 0);
        put_u32(out, row + 4, 0);
        put_u32(out, row + 8, RT_FOVEATED_TAG_HI24);
        put_u32(out, row + 12, 0);
        return RT_COMMON_FOVEATED_BYTES;
    }
    let gaze_uv = if engine_stereo_on {
        // gCommonConstants row 204.w (bytes 3276..3279): 1 = left eye, 2 = right eye.
        let eye_id = u32::from_le_bytes(out[204 * 16 + 12..204 * 16 + 16].try_into().unwrap_or([0; 4]));
        match eye_id {
            1 => left_uv,
            2 => right_uv,
            _ => [(left_uv[0] + right_uv[0]) * 0.5, (left_uv[1] + right_uv[1]) * 0.5],
        }
    } else if (side == 0) == main_is_right {
        right_uv
    } else {
        left_uv
    };
    put_u32(out, row, pack_unorm16_pair(gaze_uv[0], gaze_uv[1]));
    if effective_mode == 0 {
        put_u32(out, row + 4, 0);
        put_u32(out, row + 8, RT_FOVEATED_TAG_HI24);
        put_u32(out, row + 12, 0);
        return RT_COMMON_FOVEATED_BYTES;
    }
    put_u32(out, row + 4, pack_unorm16_pair(radii[0], radii[1]));
    put_u32(out, row + 8, RT_FOVEATED_TAG_HI24 | effective_mode);
    put_u32(out, row + 12, far_word);
    RT_COMMON_FOVEATED_BYTES
}

/// Packs `cb6[207].w` for 3-ring far-periphery PT/RTXDI DXR compaction and RTXDI spatial compute:
///   bits 0..15:  r_far as unorm16
///   bits 16..19: pt_far_mode (0 = 2x2, 1 = 4x2, 2 = 4x4)
///   bits 20..23: rtxdi_far_mode (0 = 2x2, 1 = 4x2, 2 = 4x4)
///   bit  24:     rtxdi_spatial_enable (0/1)
pub(crate) fn rt_trace_far_word(r_out: f32, far_mode: u32, far_radius_milli: u32, rtxdi_spatial: bool) -> u32 {
    let (pt_far, rtxdi_far) = match far_mode {
        1 => (1u32, 1u32),
        2 => (2, 2),
        3 => (1, 0),
        4 => (2, 0),
        5 => (2, 1),
        _ => (0, 0),
    };
    let r_out = if r_out.is_finite() { r_out.clamp(0.0, 1.0) } else { 0.5 };
    let max_r = if r_out >= 0.98 { 1.0 } else { 0.98 };
    let r_far = if far_radius_milli != 0 {
        (far_radius_milli as f32 * 0.001).max(r_out + 0.02).min(max_r)
    } else {
        (r_out + 0.10).min(max_r)
    };
    let r_far_u16 = (r_far.clamp(0.0, 1.0) * 65535.0).round() as u32;
    (r_far_u16 & 0xFFFF)
        | ((pt_far & 0xF) << 16)
        | ((rtxdi_far & 0xF) << 20)
        | (u32::from(rtxdi_spatial) << 24)
}

/// Copies a 3312-byte (or 3300-byte) gCommonConstants cb6 upload into `out` and extends it to 3328 bytes with live gaze/radii/mode in cb6[207].
///
/// # Safety
/// `src` points to `size` bytes; `out` has room for at least `RT_COMMON_FOVEATED_BYTES` (3328) bytes.
pub unsafe fn rt_trace_foveation_write(
    size: u32,
    src: *const u8,
    out: *mut u8,
    side: i32,
) -> Option<u32> {
    if (size != RT_COMMON_BYTES && size != RT_COMMON_LEGACY_BYTES) || src.is_null() || out.is_null() {
        return None;
    }
    // SAFETY: caller provides a 3328-byte aligned buffer.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, RT_COMMON_FOVEATED_BYTES as usize) };
    if !code::read_bytes(src as usize, &mut buf[..size as usize]) {
        return None;
    }
    let mode = CyberpunkVR_FoveatedRtTraceMode.load(Ordering::Relaxed).min(2);
    let shadow_checker = CyberpunkVR_ShadowCheckerRadius.load(Ordering::Relaxed);
    let engine_stereo_on = engine_stereo::enabled();
    let engine_stereo_rendering = engine_stereo::rendering();
    let invalid_eye = (side != 0 && side != 1)
        || (engine_stereo_on && (!engine_stereo_rendering || side != 0));
    let skip_gaze = (mode == 0 && shadow_checker == 0) || invalid_eye;
    let tighten = CyberpunkVR_FoveatedRtTighten.load(Ordering::Relaxed) != 0;
    let (left_uv, right_uv, radii) = resolve_foveation_geometry(skip_gaze, 0.14, tighten);
    let far_word = if mode == 0 || invalid_eye {
        0
    } else {
        rt_trace_far_word(
            radii[1],
            CyberpunkVR_FoveatedPtFarMode.load(Ordering::Relaxed),
            CyberpunkVR_FoveatedPtFarRadiusMilli.load(Ordering::Relaxed),
            CyberpunkVR_FoveatedRtxdiSpatial.load(Ordering::Relaxed) != 0,
        )
    };
    let ship = rt_trace_foveation_pack_row207(
        buf,
        size,
        side,
        main_is_right_eye(),
        engine_stereo_on,
        engine_stereo_rendering,
        mode,
        left_uv,
        right_uv,
        radii,
        far_word,
        shadow_checker,
    );
    if ship == RT_COMMON_FOVEATED_BYTES {
        CyberpunkVR_DebugFoveatedRtTraceUploads.fetch_add(1, Ordering::Relaxed);
        Some(ship)
    } else {
        None
    }
}

/// expo_centre_write: true with the block to ship in `out` and its size in `ship`.
///
/// # Safety
/// `src` is the engine's block of `size` bytes; `out` has room for EXPO_BLOCK_MAX bytes; `ship` is a u32.
#[no_mangle]
pub unsafe extern "C" fn cvr_expo_centre_write(
    size: u32,
    src: *const u8,
    cb_path: bool,
    out: *mut u8,
    ship: *mut u32,
    side: i32,
) -> bool {
    let Some(rt) = runtime() else { return false };
    // SAFETY: the export.
    let want = unsafe { core::ptr::read_volatile(rt.expo_block_size) };
    if src.is_null()
        || out.is_null()
        || ship.is_null()
        || size != want
        || size < 24
        || size > EXPO_BLOCK_MAX
    {
        return false;
    }
    if size < 32 && !cb_path {
        return false;
    }
    if !flag(rt.exposure_centre) || !flag(rt.exposure_centre_loaded) {
        return false;
    }
    let c = centre(side);
    let shipped = size.max(32);
    // SAFETY: the caller's buffer and size slot.
    unsafe { *ship = shipped };
    let out = unsafe { core::slice::from_raw_parts_mut(out, shipped as usize) };
    out.fill(0);
    if !code::read_bytes(src as usize, &mut out[..size as usize]) {
        return false;
    }
    put_u32(out, 24, packed(c));
    put_u32(out, 28, EXPO_CENTRE_TAG);
    bump(
        rt.expo_centred,
        if side == 0 || side == 1 {
            side as usize
        } else {
            2
        },
    );
    true
}

// ---- the auto-exposure's environment meter

const EXPO_ENV_TAG: u32 = 0x4173_4532;
const EXPO_ACC_TAG: u32 = 0x4173_4533;
const EXPO_ADAPT_BYTES: u32 = 56;
const EXPO_ADAPT_ENV_BYTES: u32 = 112;
const EXPO_ENV_BYTES: u32 = 96;
/// Render/ViewCameraLayout.hpp: the scene camera descriptor.
const VIEW_CAMERA: usize = 0xE0;

/// The view's camera: position (1/131072 fixed point), and the camera's right, forward and up (its +X, +Y, +Z) from
/// the orientation quaternion at +16.
pub fn camera_basis(
    fixed: [i32; 3],
    q: [f32; 4],
) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    let mut norm = 0.0f32;
    for v in q {
        if !v.is_finite() {
            return None;
        }
        norm += v * v;
    }
    if !(0.98..=1.02).contains(&norm) {
        return None;
    }
    let position = fixed.map(|f| (f as f64 / 131072.0) as f32);
    let [x, y, z, w] = q;
    let forward = [
        2.0 * (x * y - w * z),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + w * x),
    ];
    let right = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + w * z),
        2.0 * (x * z - w * y),
    ];
    let up = [
        2.0 * (x * z + w * y),
        2.0 * (y * z - w * x),
        1.0 - 2.0 * (x * x + y * y),
    ];
    Some((position, forward, right, up))
}

fn view_camera(view: usize) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    if view == 0 {
        return None;
    }
    let fixed = code::read::<[i32; 3]>(view + VIEW_CAMERA)?;
    let q = code::read::<[f32; 4]>(view + VIEW_CAMERA + 16)?;
    camera_basis(fixed, q)
}

unsafe fn bind_cells(debug: *mut u64, snapshot: bool) -> bool {
    // SAFETY: the debug counters of the caller.
    unsafe { crate::ssr_merge::cvr_ssr_merge_bind_exposure_cells(0, debug, snapshot) }
}

/// expo_acc_extend: the luminance image's block after the centre write (32 bytes) grown to 96 with its samples'
/// frame -- MAIN's lens window and camera basis and the accumulation tag on MAIN with the cells bound, zeros elsewhere.
///
/// # Safety
/// `out` has room for 96 bytes and holds `*ship` of them; `ship` is a u32.
#[no_mangle]
pub unsafe extern "C" fn cvr_expo_acc_extend(out: *mut u8, ship: *mut u32, side: i32, view: usize) {
    let Some(rt) = runtime() else { return };
    // SAFETY: the caller's buffer and size.
    let (out, shipped) = unsafe {
        (
            core::slice::from_raw_parts_mut(out, EXPO_ENV_BYTES as usize),
            &mut *ship,
        )
    };
    if *shipped > 32 {
        return;
    }
    out[*shipped as usize..].fill(0);
    *shipped = EXPO_ENV_BYTES;
    if side != 0 || !flag(rt.exposure_memory) {
        return;
    }
    let (Some(w), Some((_, forward, right, up))) =
        (asym_projection::view_window_of(0), view_camera(view))
    else {
        bump(rt.debug_expo_env, 5);
        return;
    };
    // SAFETY: the export counters.
    if !unsafe { bind_cells(rt.debug_expo_env, false) } {
        return;
    }
    // shift = -centre / half span, in tangents
    let (cx, cy) = (-w.shift_x * w.half_x, -w.shift_y * w.half_y);
    let window = [cx - w.half_x, cx + w.half_x, cy - w.half_y, cy + w.half_y];
    for (k, v) in window.iter().enumerate() {
        out[32 + 4 * k..36 + 4 * k].copy_from_slice(&v.to_ne_bytes());
    }
    for (row, axis) in [right, up, forward].iter().enumerate() {
        for (k, v) in axis.iter().enumerate() {
            let at = 48 + 16 * row + 4 * k;
            out[at..at + 4].copy_from_slice(&v.to_ne_bytes());
        }
    }
    put_u32(out, 60, EXPO_ACC_TAG);
    bump(rt.debug_expo_env, 7);
}

struct EnvClock {
    last: i64,
    position: [f32; 3],
    have: bool,
    /// The last block was metered for a vehicle's cabin.
    cabin: bool,
}
static ENV_CLOCK: std::sync::Mutex<EnvClock> = std::sync::Mutex::new(EnvClock {
    last: 0,
    position: [0.0; 3],
    have: false,
    cabin: false,
});

#[cfg(feature = "rust-build")]
extern "C" {
    /// cvr-rig wheel_grab: the mounted vehicle is a motorcycle (no cabin).
    fn cvr_anim_wheel_mounted_bike() -> bool;
}

/// CyberpunkVR_ExposureVehicleLowPercentile.
#[cfg(feature = "rust-build")]
fn cabin_low_percentile() -> f32 {
    // SAFETY: an export.
    unsafe { core::ptr::read_volatile(&raw const crate::used_moved_exports::CyberpunkVR_ExposureVehicleLowPercentile) }
}
/// The other builds (the unit tests) have no exports.
#[cfg(not(feature = "rust-build"))]
fn cabin_low_percentile() -> f32 {
    0.6
}
#[cfg(not(feature = "rust-build"))]
fn metering_cabin() -> bool {
    false
}
/// The view is metered for a vehicle's cabin (CyberpunkVR_ExposureVehicleMeter): mounted in anything but a motorcycle
/// at 1, in every vehicle at 2.
#[cfg(feature = "rust-build")]
fn metering_cabin() -> bool {
    // SAFETY: an export.
    let meter = unsafe { core::ptr::read_volatile(&raw const crate::used_moved_exports::CyberpunkVR_ExposureVehicleMeter) };
    if meter == 0 || !crate::vrcore_exports::g_isInVehicle.load(Ordering::Relaxed) {
        return false;
    }
    // SAFETY: a plain query of the wheel module's state.
    meter >= 2 || !unsafe { cvr_anim_wheel_mounted_bike() }
}

/// The adaptation block's histogram percentiles (row 0.w low, row 1.x high; measured 0.02 / 0.97): in a cabin the low
/// one raised to `want` (below the high one by 0.05), so only the brighter part of the view -- the street through the
/// glass -- sets the exposure, and the dash and a black roof filling a headset's tall view no longer push it up.
pub fn raise_low_percentile(block: &mut [u8], want: f32) {
    if block.len() < 20 {
        return;
    }
    let low = f32::from_ne_bytes([block[12], block[13], block[14], block[15]]);
    let high = f32::from_ne_bytes([block[16], block[17], block[18], block[19]]);
    if !(want.is_finite() && high.is_finite() && low.is_finite()) || want <= low {
        return;
    }
    let raised = want.min(high - 0.05);
    if raised > low {
        block[12..16].copy_from_slice(&raised.to_ne_bytes());
    }
}

fn qpc() -> (i64, i64) {
    let (mut now, mut frequency) = (0i64, 0i64);
    // SAFETY: out integers.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut now);
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency);
    }
    (now, frequency)
}

/// expo_env_write: the adaptation's 56-byte block grown to 112 with the environment meter's rates (the cells' write
/// rate, the confidence fade with time and the player's movement, the surprise fade, the level offset's rate), the
/// view's forward, its own part (gain, limit) and the mode. A pause or a jump starts the cells afresh. True with the
/// block to ship in `out` and its size in `ship`.
///
/// # Safety
/// `src` is the engine's block; `out` has room for 112 bytes; `ship` is a u32.
#[no_mangle]
pub unsafe extern "C" fn cvr_expo_env_write(
    size: u32,
    src: *const u8,
    cb_path: bool,
    out: *mut u8,
    ship: *mut u32,
    side: i32,
    view: usize,
) -> bool {
    let Some(rt) = runtime() else { return false };
    if src.is_null() || size != EXPO_ADAPT_BYTES {
        return false;
    }
    if !flag(rt.exposure_centre) || !flag(rt.exposure_centre_loaded) {
        return false;
    }
    if !cb_path {
        bump(rt.debug_expo_env, 2);
        return false;
    }
    // SAFETY: the caller's buffer and size slot.
    let out = unsafe { core::slice::from_raw_parts_mut(out, EXPO_ADAPT_ENV_BYTES as usize) };
    out.fill(0);
    if !code::read_bytes(src as usize, &mut out[..size as usize]) {
        return false;
    }
    // SAFETY: as above.
    unsafe { *ship = EXPO_ADAPT_ENV_BYTES };
    let cabin = metering_cabin();
    if cabin {
        raise_low_percentile(out, cabin_low_percentile());
    }
    if side != 0 || !flag(rt.exposure_memory) {
        bump(rt.debug_expo_env, 1);
        return true;
    }
    let Some((position, forward, _, _)) = view_camera(view) else {
        bump(rt.debug_expo_env, 5);
        return true;
    };
    // SAFETY: the export counters.
    if !unsafe { bind_cells(rt.debug_expo_env, true) } {
        return true;
    }
    let (now, frequency) = qpc();
    let mut clock = ENV_CLOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dt = if clock.have {
        (now - clock.last) as f64 / frequency as f64
    } else {
        0.0
    };
    let mut moved = 0.0f32;
    for i in 0..3 {
        moved += (position[i] - clock.position[i]) * (position[i] - clock.position[i]);
    }
    moved = moved.sqrt();
    let left_cabin = clock.cabin && !cabin;
    clock.cabin = cabin;
    // A pause (loading, a menu), a jump (teleport, fast travel) or stepping out of a cabin starts the cells afresh.
    let reset = !clock.have || !(0.0..=2.0).contains(&dt) || !(moved <= 30.0) || left_cabin;
    clock.last = now;
    clock.position = position;
    clock.have = true;
    drop(clock);
    // SAFETY: the tuning exports.
    let tuning = |p: *const f32| unsafe { core::ptr::read_volatile(p) };
    let positive = |v: f32, fallback: f32| {
        if v.is_finite() && v > 0.0 {
            v
        } else {
            fallback
        }
    };
    let (mut rate, mut fade, mut surprise, mut level_rate) = (1.0f32, 0.0f32, 0.0f32, 1.0f32);
    if reset {
        moved = 0.0;
        bump(rt.debug_expo_env, 6);
    } else {
        rate = (1.0 - (-dt / positive(tuning(rt.exposure_memory_write), 0.25) as f64).exp()) as f32;
        fade = (-dt / positive(tuning(rt.exposure_memory_age), 600.0) as f64
            - (moved / positive(tuning(rt.exposure_memory_distance), 4.0)) as f64)
            .exp() as f32;
        surprise = (dt / positive(tuning(rt.exposure_memory_surprise), 0.5) as f64) as f32;
        level_rate =
            (1.0 - (-dt / positive(tuning(rt.exposure_level_time), 8.0) as f64).exp()) as f32;
    }
    let mut gain = tuning(rt.exposure_gaze_gain);
    let mut limit = tuning(rt.exposure_gaze_limit);
    if !gain.is_finite() || gain < 0.0 {
        gain = 0.0;
    }
    if !limit.is_finite() || limit < 0.0 {
        limit = 0.0;
    }
    let mut lean = tuning(rt.exposure_hemisphere);
    if !lean.is_finite() {
        lean = 0.0;
    }
    // SAFETY: an export.
    let memory_mode = unsafe { core::ptr::read_volatile(rt.exposure_memory_mode) };
    // in a cabin the environment gives way to the game's own meter (mode 1); a diagnostic mode stays
    let base_mode = if cabin && memory_mode & 255 == 0 { 1 } else { memory_mode & 255 };
    let mode = base_mode | (((lean.clamp(0.0, 1.0) * 255.0).round() as i32 as u32) << 8);
    put_u32(out, 56, EXPO_ENV_TAG);
    out[60..64].copy_from_slice(&surprise.to_ne_bytes());
    for (k, v) in [forward[0], forward[1], forward[2], rate]
        .iter()
        .enumerate()
    {
        out[64 + 4 * k..68 + 4 * k].copy_from_slice(&v.to_ne_bytes());
    }
    for (k, v) in [fade, gain, limit * 0.693_147_18].iter().enumerate() {
        out[80 + 4 * k..84 + 4 * k].copy_from_slice(&v.to_ne_bytes());
    }
    put_u32(out, 92, mode);
    out[96..100].copy_from_slice(&level_rate.to_ne_bytes());
    let debug = [
        forward[0], forward[1], forward[2], rate, fade, moved, dt as f32, level_rate,
    ];
    // SAFETY: the export, eight floats.
    unsafe { core::ptr::copy_nonoverlapping(debug.as_ptr(), rt.debug_expo_env_params, 8) };
    bump(rt.debug_expo_env, 0);
    true
}
// ---- the HUD composite

/// hud_cb_block_plausible: the HUD composite's constants (fxCompositionShaderParams) by fingerprint -- register 16.zw
/// exactly the HUD surface's size, and the rest in range for what it claims to be (curvature small, glow weights and
/// saturation in [0, 1], aberration tiny) and actually set (a halo, a glow and a curvature present; the curvature may
/// be the port's own zero). A block of zeros passes every range test, and the upload ring is full of them.
pub fn hud_block_plausible(r: &[f32; 68], w: f32, h: f32, engine_curvature_y: f32) -> bool {
    if r[66] != w || r[67] != h {
        return false;
    }
    let (cxk, cyk) = (r[12], r[13]);
    if !(cxk.abs() < 0.5 && cyk.abs() < 0.5) {
        return false;
    }
    let (w1, w2, w4) = (r[34], r[35], r[36]);
    if !((0.0..=1.0).contains(&w1) && (0.0..=1.0).contains(&w2) && (0.0..=1.0).contains(&w4)) {
        return false;
    }
    let (sat, ab) = (r[26], r[27]);
    if !((0.0..0.01).contains(&ab) && (0.0..=4.0).contains(&sat)) {
        return false;
    }
    let (bg, bl) = (r[20], r[21]);
    if !((0.0..=4.0).contains(&bg) && (0.0..=8.0).contains(&bl)) {
        return false;
    }
    bg > 1e-4
        && (w1 > 1e-4 || w2 > 1e-4 || w4 > 1e-4)
        && (cxk.abs() > 1e-6
            || cyk.abs() > 1e-6
            || (engine_curvature_y != 0.0 && cxk == 0.0 && cyk == 0.0))
}

/// The C++ name, for Hud.cpp's ring scan and Grading.cpp's flatten.
///
/// # Safety
/// `p` is any address; it is read guarded.
#[no_mangle]
pub unsafe extern "C" fn cvr_hud_block_plausible(p: *const u8, w: f32, h: f32) -> bool {
    let Some(r) = code::read::<[f32; 68]>(p as usize) else {
        return false;
    };
    let curvature_y = runtime().map_or(0.0, |rt| {
        // SAFETY: the export's second float.
        unsafe { core::ptr::read_volatile(rt.hud_engine_curvature.add(1)) }
    });
    hud_block_plausible(&r, w, h, curvature_y)
}

/// 2.50 engine stereo uploaded COM as 432 bytes (0x1B0); 2.51 CRenderNode_DrawHUD (sub_143598050)
/// uploads COM as 528 bytes (0x210) (keep 556/560/576 accepted as well).
#[inline]
pub const fn is_hud_composite_engine_stereo_size(size: u32) -> bool {
    matches!(size, 432 | 528 | 556 | 560 | 576)
}

/// 2.51 CRenderNode_CompositionPostProcess (sub_143596BA0) uploads the 176-byte (0xB0) tile-classifier
/// COM block (rows 0..9 CompositionShaderParams + row 10 uint4(width, height, tilesX, tilesY)).
pub const HUD_COMPOSITE_TILE_CLASSIFY_BYTES: u32 = 176;

/// Fingerprint for the 176-byte HUD occupied-tile classifier block (rows 0..9 CompositionShaderParams,
/// row 10 uint4(w, h, tilesX, tilesY)).
pub fn hud_tile_classify_plausible(r: &[f32; 44], engine_curvature_y: f32) -> bool {
    let w = r[40].to_bits();
    let h = r[41].to_bits();
    let tx = r[42].to_bits();
    let ty = r[43].to_bits();
    if !((64..=16384).contains(&w)
        && (64..=16384).contains(&h)
        && tx == w.div_ceil(16)
        && ty == h.div_ceil(16))
    {
        return false;
    }
    let (cxk, cyk) = (r[12], r[13]);
    if !(cxk.abs() < 0.5 && cyk.abs() < 0.5) {
        return false;
    }
    let (w1, w2, w4) = (r[34], r[35], r[36]);
    if !((0.0..=1.0).contains(&w1) && (0.0..=1.0).contains(&w2) && (0.0..=1.0).contains(&w4)) {
        return false;
    }
    let (sat, ab) = (r[26], r[27]);
    if !((0.0..0.01).contains(&ab) && (0.0..=4.0).contains(&sat)) {
        return false;
    }
    let (bg, bl) = (r[20], r[21]);
    if !((0.0..=4.0).contains(&bg) && (0.0..=8.0).contains(&bl)) {
        return false;
    }
    bg > 1e-4
        && (w1 > 1e-4 || w2 > 1e-4 || w4 > 1e-4)
        && (cxk.abs() > 1e-6
            || cyk.abs() > 1e-6
            || (engine_curvature_y != 0.0 && cxk == 0.0 && cyk == 0.0))
}

/// FlattenHudTileClassify: keep CRenderNode_CompositionPostProcess's 176-byte (0xB0) occupied-tile
/// classifier curvature-flat alongside CRenderNode_DrawHUD so outer-corner HUD/markers are never
/// misclassified into the empty-tile fast path.
///
/// # Safety
/// `src` is the engine's 176-byte block; `out` has room for 176 bytes.
#[no_mangle]
pub unsafe extern "C" fn cvr_flatten_hud_tile_classify(
    size: u32,
    src: *const u8,
    out: *mut u8,
) -> bool {
    let Some(rt) = runtime() else { return false };
    if size != HUD_COMPOSITE_TILE_CLASSIFY_BYTES
        || src.is_null()
        || out.is_null()
        || !engine_stereo::enabled()
    {
        return false;
    }
    // SAFETY: exports of the C++ half.
    unsafe {
        if core::ptr::read_volatile(rt.hud_flat_in_eye) == 0 {
            return false;
        }
        let Some(head) = code::read::<[f32; 44]>(src as usize) else {
            return false;
        };
        let curvature_y = core::ptr::read_volatile(rt.hud_engine_curvature.add(1));
        if !hud_tile_classify_plausible(&head, curvature_y) {
            return false;
        }
        let out_bytes = core::slice::from_raw_parts_mut(out, size as usize);
        if !code::read_bytes(src as usize, out_bytes) {
            return false;
        }
        let o = out as *mut f32;
        *o.add(12) = 0.0;
        *o.add(13) = 0.0;
    }
    true
}

/// FlattenHudComposite: the engine's HUD warp off under the asymmetric projection, and under engine stereo the halo
/// taps and the shadow offset taken out of each eye's half (the composite runs each eye about its own centre); the main
/// menu's block, while the lobby shows its world, composed with the world instead. True with the block to ship in
/// `out` (the engine's curvature kept for the HUD panel).
///
/// # Safety
/// `src` is the engine's block of `size` bytes; `out` has room for `size` bytes (up to 576).
#[no_mangle]
pub unsafe extern "C" fn cvr_flatten_hud_composite(
    size: u32,
    src: *const u8,
    out: *mut u8,
) -> bool {
    let Some(rt) = runtime() else { return false };
    let es_on = engine_stereo::enabled();
    let engine_stereo = es_on && is_hud_composite_engine_stereo_size(size);
    // Under engine stereo never inspect 512-byte scene uploads in 2.51's buf_commit path (reads
    // D3D12 write-combined upload heap memory thousands of times per frame inside CRenderNode_RenderElements).
    if src.is_null()
        || out.is_null()
        || !(engine_stereo || (!es_on && (size == 512 || size == 528) && asym_projection::active()))
    {
        return false;
    }
    let lobby = engine_stereo && menu_lobby::active();
    // SAFETY: export of the C++ half.
    if !lobby && unsafe { core::ptr::read_volatile(rt.hud_flat_in_eye) } == 0 {
        return false;
    }
    // Check only the 8-byte surface size (row 16.zw) before copying the 272-byte header.
    let Some([w, h]) = code::read::<[f32; 2]>(src as usize + 66 * 4) else {
        return false;
    };
    if !((64.0..=16384.0).contains(&w) && (64.0..=16384.0).contains(&h)) {
        return false;
    }
    // SAFETY: the caller's 512-byte buffer.
    let out_bytes = unsafe { core::slice::from_raw_parts_mut(out, size as usize) };
    // The main menu shown in its world. Its block has no glow, so the HUD's fingerprint below does not take it.
    if lobby {
        if !code::read_bytes(src as usize, out_bytes) {
            return false;
        }
        // SAFETY: a 432-byte block in the caller's buffer.
        if unsafe { menu_lobby::compose_world(out as *mut f32) } {
            return true;
        }
    }
    // SAFETY: exports of the C++ half.
    unsafe {
        if core::ptr::read_volatile(rt.hud_flat_in_eye) == 0 {
            return false;
        }
        let Some(head) = code::read::<[f32; 68]>(src as usize) else {
            return false;
        };
        let curvature_y = core::ptr::read_volatile(rt.hud_engine_curvature.add(1));
        if !hud_block_plausible(&head, w, h, curvature_y) {
            return false;
        }
        if !code::read_bytes(src as usize, out_bytes) {
            return false;
        }
        let o = out as *mut f32;
        core::ptr::write_volatile(rt.hud_engine_curvature, *o.add(12));
        core::ptr::write_volatile(rt.hud_engine_curvature.add(1), *o.add(13));
        *o.add(12) = 0.0;
        *o.add(13) = 0.0;
        if engine_stereo {
            for i in 0..4 {
                *o.add(7 * 4 + i) = 0.0;
            }
            *o.add(8 * 4) = 0.0;
            *o.add(8 * 4 + 1) = 0.0;
            let shadow = core::ptr::read_volatile(rt.hud_shadow_offset);
            *o.add(14) *= shadow;
            *o.add(15) *= shadow;
        }
        if core::ptr::read_volatile(rt.runtime_diagnostics) != 0 {
            (*rt.hud_flat_blocks).fetch_add(1, Ordering::Relaxed);
        }
    }
    true
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cabin_meters_the_brighter_part_of_the_view() {
        let block = |low: f32, high: f32| {
            let mut b = [0u8; 56];
            b[12..16].copy_from_slice(&low.to_ne_bytes());
            b[16..20].copy_from_slice(&high.to_ne_bytes());
            b
        };
        let low_of = |b: &[u8]| f32::from_ne_bytes([b[12], b[13], b[14], b[15]]);
        let mut b = block(0.02, 0.97);
        raise_low_percentile(&mut b, 0.6);
        assert_eq!(low_of(&b), 0.6);
        // never up to the high percentile
        let mut b = block(0.02, 0.62);
        raise_low_percentile(&mut b, 0.6);
        assert!((low_of(&b) - 0.57).abs() < 1e-6);
        // a lower wish, or a broken block, leaves it
        let mut b = block(0.3, 0.97);
        raise_low_percentile(&mut b, 0.2);
        assert_eq!(low_of(&b), 0.3);
        let mut b = block(0.02, f32::NAN);
        raise_low_percentile(&mut b, 0.6);
        assert_eq!(low_of(&b), 0.02);
    }

    #[test]
    fn the_centre_is_in_signed_units_of_one_16384th() {
        assert_eq!(fixed(0.0), 0);
        assert_eq!(fixed(0.5), 8192);
        assert_eq!(fixed(-0.5), (-8192i16) as u16 as u32);
        assert_eq!(fixed(3.0), 32767, "clamped");
        assert_eq!(fixed(-3.0), 0x8000);
        assert_eq!(
            packed([0.25, -0.25]),
            4096 | ((-4096i16 as u16 as u32) << 16)
        );
        // Half away from zero, as roundf.
        assert_eq!(fixed(0.5 / 16384.0), 1);
    }

    #[test]
    fn the_two_halves_go_where_the_twins_read_them() {
        let mut block = vec![0u8; 15 * 16];
        let t = [1.2f32, 1.1f32];
        for row in [12usize, 13] {
            block[row * 16..row * 16 + 4].copy_from_slice(&t[0].to_ne_bytes());
            block[row * 16 + 4..row * 16 + 8].copy_from_slice(&t[1].to_ne_bytes());
        }
        let eyes = Some([[0.2f32, -0.1], [-0.2, -0.1]]);
        assert!(ao_stereo_halves(&mut block, [0.0, 0.0], eyes, 0.064));
        assert_eq!(get_f32(&block, 0), 1.2);
        assert_eq!(get_f32(&block, 4), 1.1);
        assert_eq!(
            u32::from_ne_bytes(block[12 * 16 + 8..12 * 16 + 12].try_into().unwrap()),
            packed([0.2, 0.1])
        );
        assert_eq!(
            u32::from_ne_bytes(block[12 * 16 + 12..12 * 16 + 16].try_into().unwrap()),
            AO_STEREO_TAG
        );
        assert_eq!(
            u32::from_ne_bytes(block[13 * 16 + 12..13 * 16 + 16].try_into().unwrap()),
            packed([-0.2, 0.1])
        );
        assert_eq!(
            u32::from_ne_bytes(block[14 * 16 + 4..14 * 16 + 8].try_into().unwrap()),
            1
        );
        assert_eq!(get_f32(&block, 14 * 16 + 12), 0.064);
        // Tangents that disagree between the eyes: left alone.
        let mut odd = vec![0u8; 15 * 16];
        odd[12 * 16..12 * 16 + 4].copy_from_slice(&1.0f32.to_ne_bytes());
        odd[12 * 16 + 4..12 * 16 + 8].copy_from_slice(&1.0f32.to_ne_bytes());
        odd[13 * 16..13 * 16 + 4].copy_from_slice(&2.0f32.to_ne_bytes());
        odd[13 * 16 + 4..13 * 16 + 8].copy_from_slice(&1.0f32.to_ne_bytes());
        let before = odd.clone();
        assert!(!ao_stereo_halves(&mut odd, [0.0, 0.0], None, 0.064));
        assert_eq!(odd, before);
    }

    fn hud_block() -> [f32; 68] {
        let mut r = [0.0f32; 68];
        r[66] = 4128.0;
        r[67] = 2232.0;
        r[12] = 0.05; // the engine's bend
        r[13] = 0.02;
        r[34] = 0.5; // a glow
        r[26] = 1.0; // saturation
        r[27] = 0.001; // aberration
        r[20] = 1.0; // a halo
        r
    }

    #[test]
    fn the_hud_composite_by_fingerprint() {
        let r = hud_block();
        assert!(hud_block_plausible(&r, 4128.0, 2232.0, 0.0));
        assert!(
            !hud_block_plausible(&r, 4128.0, 2160.0, 0.0),
            "another surface"
        );
        let zeros = {
            let mut z = [0.0f32; 68];
            z[66] = 4128.0;
            z[67] = 2232.0;
            z
        };
        assert!(
            !hud_block_plausible(&zeros, 4128.0, 2232.0, 0.0),
            "a block of zeros is not set"
        );
        // The port's own zero curvature counts once the engine's was kept.
        let mut flat = r;
        flat[12] = 0.0;
        flat[13] = 0.0;
        assert!(!hud_block_plausible(&flat, 4128.0, 2232.0, 0.0));
        assert!(hud_block_plausible(&flat, 4128.0, 2232.0, 0.02));
        let mut nan = r;
        nan[13] = f32::NAN;
        assert!(!hud_block_plausible(&nan, 4128.0, 2232.0, 0.0));
    }

    #[test]
    fn hud_composite_251_sizes_and_live_capture_fingerprints() {
        // 2.51 CRenderNode_DrawHUD (sub_143598050) uploads 0x210 = 528 bytes.
        assert!(is_hud_composite_engine_stereo_size(432));
        assert!(is_hud_composite_engine_stereo_size(528));
        assert!(is_hud_composite_engine_stereo_size(556));
        assert!(is_hud_composite_engine_stereo_size(560));
        assert!(is_hud_composite_engine_stereo_size(576));
        assert!(!is_hud_composite_engine_stereo_size(512));
        assert!(!is_hud_composite_engine_stereo_size(176));

        // Exact 2.51 capture values from CRenderNode_DrawHUD (5296x2864 SBS).
        let mut r = [0.0f32; 68];
        r[12] = 0.009017;
        r[13] = 0.084242;
        r[14] = 0.0008;
        r[15] = 0.0008;
        r[20] = 0.65;
        r[21] = 1.8;
        r[26] = 1.0;
        r[27] = 0.0001;
        r[34] = 0.08;
        r[35] = 0.07;
        r[36] = 0.06;
        r[66] = 5296.0;
        r[67] = 2864.0;
        assert!(hud_block_plausible(&r, 5296.0, 2864.0, 0.0));

        // Exact 2.51 capture values from CRenderNode_CompositionPostProcess tile classifier (0xB0 = 176 bytes).
        let mut tc = [0.0f32; 44];
        tc[..40].copy_from_slice(&r[..40]);
        tc[40] = f32::from_bits(5296);
        tc[41] = f32::from_bits(2864);
        tc[42] = f32::from_bits(331);
        tc[43] = f32::from_bits(179);
        assert!(hud_tile_classify_plausible(&tc, 0.0));

        // Mismatched tile dimensions or zeroed block must fail.
        let mut bad_tiles = tc;
        bad_tiles[42] = f32::from_bits(330);
        assert!(!hud_tile_classify_plausible(&bad_tiles, 0.0));
        assert!(!hud_tile_classify_plausible(&[0.0; 44], 0.0));
    }

    #[test]
    fn the_camera_basis_is_the_quaternion_s_axes() {
        let (p, f, r, u) = camera_basis([131072, -262144, 0], [0.0, 0.0, 0.0, 1.0]).unwrap();
        assert_eq!(p, [1.0, -2.0, 0.0]);
        assert_eq!(
            (f, r, u),
            ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0])
        );
        // A quarter turn about +Z: forward becomes -X.
        let h = core::f32::consts::FRAC_1_SQRT_2;
        let (_, f, _, _) = camera_basis([0; 3], [0.0, 0.0, h, h]).unwrap();
        assert!((f[0] + 1.0).abs() < 1e-6 && f[1].abs() < 1e-6);
        // Not a rotation: refused.
        assert!(camera_basis([0; 3], [0.0, 0.0, 0.0, 0.5]).is_none());
        assert!(camera_basis([0; 3], [f32::NAN, 0.0, 0.0, 1.0]).is_none());
    }

    #[test]
    fn ao_foveation_row15_packs_per_eye_and_stereo_halves() {
        let mut buf = vec![0xA5u8; AO_FOVEATED_BYTES as usize];
        put_u32(&mut buf, AO_CENTRE_ROW * 16 + 12, AO_CENTRE_TAG);
        let prefix = buf[..AO_BLOCK_BYTES as usize].to_vec();
        let r15 = |b: &[u8], off: usize| u32::from_ne_bytes(b[240 + off..244 + off].try_into().unwrap());

        // Per-eye AER with default main_is_right = true: side 0 (MAIN) -> right_uv, side 1 (VRCAM) -> left_uv.
        let ship = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, 0, true, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(ship, AO_FOVEATED_BYTES);
        assert_eq!(&buf[..AO_BLOCK_BYTES as usize], &prefix[..]);
        assert_eq!(r15(&buf, 0), pack_unorm16_pair(0.75, 0.60));
        assert_eq!(r15(&buf, 4), pack_unorm16_pair(0.75, 0.60));
        assert_eq!(r15(&buf, 8), pack_unorm16_pair(0.22, 0.36));
        assert_eq!(r15(&buf, 12), AO_FOVEATED_TAG_HI24 | 2);

        let ship = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, 1, true, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(ship, AO_FOVEATED_BYTES);
        assert_eq!(r15(&buf, 0), pack_unorm16_pair(0.25, 0.40));

        // main_is_right = false flips the mapping: side 1 -> right_uv.
        let _ = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, 1, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(r15(&buf, 0), pack_unorm16_pair(0.75, 0.60));

        // Non-eye view (side == -1) or engine_stereo without stereo_halves forces mode = 0.
        let _ = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, -1, true, false, 3, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(r15(&buf, 12), AO_FOVEATED_TAG_HI24);
        assert_eq!(r15(&buf, 0), 0);
        let _ = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, 0, true, true, 3, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(r15(&buf, 12), AO_FOVEATED_TAG_HI24);

        // Two-halves stereo: cb3[15].x = left, cb3[15].y = right; mode clamped at 3; NaN -> 0.5.
        put_u32(&mut buf, AO_CENTRE_ROW * 16 + 12, AO_STEREO_TAG);
        // Auxiliary view (side == -1) stays unfoveated even if stereo_halves tag is present.
        let _ = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, -1, true, true, 3, [0.30, 0.50], [0.70, 0.50], [0.22, 0.36],
        );
        assert_eq!(r15(&buf, 12), AO_FOVEATED_TAG_HI24);
        let ship = ao_foveation_pack_row15(
            &mut buf, AO_BLOCK_BYTES, 0, true, true, 99, [0.30, f32::NAN], [0.70, 0.50], [0.22, 0.36],
        );
        assert_eq!(ship, AO_FOVEATED_BYTES);
        assert_eq!(r15(&buf, 0), pack_unorm16_pair(0.30, 0.50));
        assert_eq!(r15(&buf, 4), pack_unorm16_pair(0.70, 0.50));
        assert_eq!(r15(&buf, 12), AO_FOVEATED_TAG_HI24 | 3);

        // Non-240-byte upload: left untouched.
        assert_eq!(
            ao_foveation_pack_row15(&mut buf, 128, 0, true, false, 2, [0.5, 0.5], [0.5, 0.5], [0.22, 0.36]),
            128
        );
    }

    #[test]
    fn light_buffers_foveation_row12_packs_stereo_and_per_eye() {
        let mut buf = vec![0x5Au8; LIGHT_BUF_FOVEATED_BYTES as usize];
        let prefix = buf[..LIGHT_BUF_BLOCK_BYTES as usize].to_vec();
        let r12 = |b: &[u8], off: usize| u32::from_ne_bytes(b[192 + off..196 + off].try_into().unwrap());

        // Engine stereo active (MAIN side 0): cb6[12].x = left, cb6[12].y = right, mode clamped at 3.
        let ship = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 0, true, true, true, 99, [0.30, 0.45], [0.70, 0.55], [0.22, 0.34],
        );
        assert_eq!(ship, LIGHT_BUF_FOVEATED_BYTES);
        assert_eq!(&buf[..LIGHT_BUF_BLOCK_BYTES as usize], &prefix[..]);
        assert_eq!(r12(&buf, 0), pack_unorm16_pair(0.30, 0.45));
        assert_eq!(r12(&buf, 4), pack_unorm16_pair(0.70, 0.55));
        assert_eq!(r12(&buf, 8), pack_unorm16_pair(0.22, 0.34));
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24 | 3);

        // Engine stereo auxiliary view (side -1: scope/mirror) or mono frame (!rendering) forces mode 0.
        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, -1, true, true, true, 3, [0.30, 0.45], [0.70, 0.55], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 0), 0);
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24);
        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 0, true, true, false, 3, [0.30, 0.45], [0.70, 0.55], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24);

        // Two-pass AER: test full MainIsRightEye truth table + mode 0 + side -1.
        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 0, true, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 0), pack_unorm16_pair(0.75, 0.60));
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24 | 2);

        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 1, true, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 0), pack_unorm16_pair(0.25, 0.40));

        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 1, false, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 0), pack_unorm16_pair(0.75, 0.60));

        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, 0, true, false, false, 0, [0.25, 0.40], [0.75, 0.60], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 0), 0);
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24);

        let _ = light_buffers_foveation_pack_row12(
            &mut buf, LIGHT_BUF_BLOCK_BYTES, -1, true, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.34],
        );
        assert_eq!(r12(&buf, 12), LIGHT_BUF_FOVEATED_TAG_HI24);

        // Wrong size: untouched.
        assert_eq!(
            light_buffers_foveation_pack_row12(&mut buf, 160, 0, true, true, true, 2, [0.5, 0.5], [0.5, 0.5], [0.22, 0.34]),
            160
        );
    }

    #[test]
    fn ssr_foveation_row44_packs_stereo_and_per_eye() {
        let mut buf = vec![0xA5u8; SSR_FOVEATED_BYTES as usize];
        let prefix = buf[..SSR_BLOCK_BYTES as usize].to_vec();
        let r44 = |b: &[u8], off: usize| u32::from_ne_bytes(b[704 + off..708 + off].try_into().unwrap());

        // Engine stereo active (656B input): zeroes rows 41..43, packs left/right into cb6[44].xy, clamps mode at 3.
        let ship = ssr_foveation_pack_row44(
            &mut buf, SSR_BLOCK_BYTES, 0, true, true, true, 99, [0.30, 0.45], [0.70, 0.55], [0.22, 0.36],
        );
        assert_eq!(ship, SSR_FOVEATED_BYTES);
        assert_eq!(&buf[..SSR_BLOCK_BYTES as usize], &prefix[..]);
        assert!(buf[SSR_BLOCK_BYTES as usize..SSR_MERGE_BYTES as usize].iter().all(|&b| b == 0));
        assert_eq!(r44(&buf, 0), pack_unorm16_pair(0.30, 0.45));
        assert_eq!(r44(&buf, 4), pack_unorm16_pair(0.70, 0.55));
        assert_eq!(r44(&buf, 8), pack_unorm16_pair(0.22, 0.36));
        assert_eq!(r44(&buf, 12), SSR_FOVEATED_TAG_HI24 | 3);

        // Extending a 704B ssr_merge block preserves rows 41..43 intact.
        buf[656..704].fill(0x3C);
        let ship = ssr_foveation_pack_row44(
            &mut buf, SSR_MERGE_BYTES, 0, true, false, false, 2, [0.25, 0.40], [0.75, 0.60], [0.22, 0.36],
        );
        assert_eq!(ship, SSR_FOVEATED_BYTES);
        assert!(buf[656..704].iter().all(|&b| b == 0x3C));
        assert_eq!(r44(&buf, 0), pack_unorm16_pair(0.75, 0.60));
        assert_eq!(r44(&buf, 12), SSR_FOVEATED_TAG_HI24 | 2);

        // Scope/mirror (side == -1), secondary view under engine_stereo (side == 1), and mono frame (!rendering) force mode 0.
        let _ = ssr_foveation_pack_row44(
            &mut buf, SSR_BLOCK_BYTES, -1, true, true, true, 3, [0.30, 0.45], [0.70, 0.55], [0.22, 0.36],
        );
        assert_eq!(r44(&buf, 0), 0);
        assert_eq!(r44(&buf, 12), SSR_FOVEATED_TAG_HI24);
        let _ = ssr_foveation_pack_row44(
            &mut buf, SSR_BLOCK_BYTES, 1, true, true, true, 3, [0.30, 0.45], [0.70, 0.55], [0.22, 0.36],
        );
        assert_eq!(r44(&buf, 0), 0);
        assert_eq!(r44(&buf, 12), SSR_FOVEATED_TAG_HI24);
        let _ = ssr_foveation_pack_row44(
            &mut buf, SSR_BLOCK_BYTES, 0, true, true, false, 3, [0.30, 0.45], [0.70, 0.55], [0.22, 0.36],
        );
        assert_eq!(r44(&buf, 12), SSR_FOVEATED_TAG_HI24);

        // Wrong size: untouched.
        assert_eq!(
            ssr_foveation_pack_row44(&mut buf, 512, 0, true, true, true, 2, [0.5, 0.5], [0.5, 0.5], [0.22, 0.36]),
            512
        );
    }

    #[test]
    fn ssr_cross_rows45_47_matches_direct_two_step_reprojection() {
        // Build realistic synthetic I_L, F_L, I_R, F_R matrices in cb12[85..=120] and verify that
        // M = F_other * I_this * diag(W, H, 1, 1) matches F_other * (I_this * (u*W, v*H, z, 1)).
        let mut slice = vec![0u8; SPC_EYE_SLICE_BYTES];
        let write_row = |buf: &mut [u8], rel: usize, v: [f32; 4]| {
            for (c, f) in v.into_iter().enumerate() {
                buf[rel * 16 + c * 4..rel * 16 + c * 4 + 4].copy_from_slice(&f.to_le_bytes());
            }
        };
        let i_l: [[f32; 4]; 4] = [
            [0.0012, 0.0001, -0.0002, 0.0],
            [-0.0001, -0.0018, 0.0003, 0.0],
            [0.15, -0.08, 1.0, 0.02],
            [-1.2, 0.9, 0.05, 1.0],
        ];
        let f_l: [[f32; 4]; 4] = [
            [1.1, 0.05, -0.12, 0.04],
            [-0.04, 1.25, 0.07, -0.03],
            [0.0, 0.0, 0.01, 0.5],
            [0.02, -0.01, 0.98, 0.15],
        ];
        let i_r: [[f32; 4]; 4] = [
            [0.00125, -0.00005, 0.00015, 0.0],
            [0.00008, -0.00175, -0.0002, 0.0],
            [-0.14, 0.06, 1.0, 0.018],
            [-1.1, 0.85, 0.06, 1.0],
        ];
        let f_r: [[f32; 4]; 4] = [
            [1.08, -0.03, 0.14, -0.06],
            [0.03, 1.24, -0.05, 0.02],
            [0.0, 0.0, 0.01, 0.5],
            [-0.015, 0.02, 0.99, 0.18],
        ];
        for c in 0..4 {
            write_row(&mut slice, c, i_l[c]);
            write_row(&mut slice, 12 + c, f_l[c]);
            write_row(&mut slice, 20 + c, i_r[c]);
            write_row(&mut slice, 32 + c, f_r[c]);
        }
        let mats = compute_ssr_cross_matrices_from_slice(&slice).expect("valid matrices");

        let (w, h) = (3840.0f32, 2048.0f32);
        let mut cb6 = vec![0xA5u8; SSR_CROSS_BYTES as usize];
        cb6[33 * 16..33 * 16 + 4].copy_from_slice(&w.to_le_bytes());
        cb6[33 * 16 + 4..33 * 16 + 8].copy_from_slice(&h.to_le_bytes());

        // Test Left eye (eye=1 -> L2R) from 656B block: zeroes rows 41..44 and writes rows 45..47.
        cb6[40 * 16 + 12..40 * 16 + 16].copy_from_slice(&1u32.to_le_bytes());
        let ship = ssr_cross_pack_rows45_47(&mut cb6, SSR_BLOCK_BYTES, 0, true, true, Some(mats));
        assert_eq!(ship, SSR_CROSS_BYTES);
        assert!(cb6[656..720].iter().all(|&b| b == 0));

        let eval_cb6 = |buf: &[u8], u: f32, v: f32, z: f32| -> [f32; 3] {
            let mut out = [0.0f32; 3];
            for r in 0..3 {
                let base = (45 + r) * 16;
                out[r] = read_f32_le(buf, base) * u
                    + read_f32_le(buf, base + 4) * v
                    + read_f32_le(buf, base + 8) * z
                    + read_f32_le(buf, base + 12);
            }
            out
        };
        let eval_direct = |inv: &[[f32; 4]; 4], fwd: &[[f32; 4]; 4], u: f32, v: f32, z: f32| -> [f32; 3] {
            let px = u * w;
            let py = v * h;
            let mut world = [0.0f64; 4];
            for k in 0..4 {
                world[k] = inv[0][k] as f64 * px as f64
                    + inv[1][k] as f64 * py as f64
                    + inv[2][k] as f64 * z as f64
                    + inv[3][k] as f64;
            }
            let dot = |row: &[f32; 4]| -> f32 {
                (row[0] as f64 * world[0]
                    + row[1] as f64 * world[1]
                    + row[2] as f64 * world[2]
                    + row[3] as f64 * world[3]) as f32
            };
            [dot(&fwd[0]), dot(&fwd[1]), dot(&fwd[3])]
        };
        for (u, v, z) in [(0.97, 0.42, 0.25), (1.03, 0.71, 0.05), (0.12, 0.88, 0.85)] {
            let got = eval_cb6(&cb6, u, v, z);
            let exp = eval_direct(&i_l, &f_r, u, v, z);
            for k in 0..3 {
                assert!((got[k] - exp[k]).abs() < 1e-5, "L2R k={k} got={} exp={}", got[k], exp[k]);
            }
        }

        // Test Right eye (eye=2 -> R2L) extending a 720B foveated block: preserves row 44 intact.
        cb6[704..720].fill(0x5C);
        cb6[40 * 16 + 12..40 * 16 + 16].copy_from_slice(&2u32.to_le_bytes());
        let ship = ssr_cross_pack_rows45_47(&mut cb6, SSR_FOVEATED_BYTES, 0, true, true, Some(mats));
        assert_eq!(ship, SSR_CROSS_BYTES);
        assert!(cb6[704..720].iter().all(|&b| b == 0x5C));
        for (u, v, z) in [(0.02, 0.55, 0.35), (-0.04, 0.25, 0.12)] {
            let got = eval_cb6(&cb6, u, v, z);
            let exp = eval_direct(&i_r, &f_l, u, v, z);
            for k in 0..3 {
                assert!((got[k] - exp[k]).abs() < 1e-5, "R2L k={k} got={} exp={}", got[k], exp[k]);
            }
        }

        // Inactive stereo / side != 0 / eye == 0 zeroes cb6[45..47] cleanly.
        let ship = ssr_cross_pack_rows45_47(&mut cb6, SSR_BLOCK_BYTES, -1, true, true, Some(mats));
        assert_eq!(ship, SSR_CROSS_BYTES);
        assert!(cb6[720..768].iter().all(|&b| b == 0));

        // Blank SharedPixelConsts slice returns None.
        let zeros = vec![0u8; SPC_EYE_SLICE_BYTES];
        assert!(compute_ssr_cross_matrices_from_slice(&zeros).is_none());
    }

    #[test]
    fn fog_foveation_row32_and_per_eye_phase_stepping() {
        let mut buf = vec![0x5Au8; FOG_BLOCK_BYTES as usize];
        let r32 = |b: &[u8], off: usize| u32::from_ne_bytes(b[512 + off..516 + off].try_into().unwrap());
        assert!(fog_foveation_pack_row32(
            &mut buf, FOG_BLOCK_BYTES, 0, true, true, true, 9, 0, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
        ));
        assert_eq!(r32(&buf, 0), pack_unorm16_pair(0.35, 0.45));
        assert_eq!(r32(&buf, 4), pack_unorm16_pair(0.65, 0.55));
        assert_eq!(r32(&buf, 8), pack_unorm16_pair(0.28, 0.42));
        assert_eq!(r32(&buf, 12), FOG_FOVEATED_TAG_HI24 | 2);

        // Per-eye phase tracker advances 1 phase per eye-frame under EngineStereo, 2-view stereo, AND AER,
        // while keeping multiple fog uploads in the same Present locked to the same phase.
        let es_state = [AtomicU64::new(0), AtomicU64::new(0)];
        let mut es_phases = Vec::new();
        for present in 0..4u32 {
            let seq_a = fog_eye_phase_seq_in(&es_state, 0, present);
            let seq_b = fog_eye_phase_seq_in(&es_state, 0, present);
            assert_eq!(seq_a, seq_b);
            assert!(fog_foveation_pack_row32(
                &mut buf, FOG_BLOCK_BYTES, 0, true, true, true, 2, seq_a, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
            ));
            let ctl = r32(&buf, 12);
            assert_eq!(ctl & !0xFF, FOG_FOVEATED_TAG_HI24);
            assert_eq!(ctl & 0x0F, 2);
            es_phases.push((ctl >> 4) & 3);
        }
        assert_eq!(es_phases, vec![0b00, 0b11, 0b10, 0b01]);

        // 2-view stereo (both eyes every Present): each eye steps every frame rather than stalling every other frame.
        let two_view = [AtomicU64::new(0), AtomicU64::new(0)];
        let (mut l_phases, mut r_phases) = (Vec::new(), Vec::new());
        for present in 0..4u32 {
            let s0 = fog_eye_phase_seq_in(&two_view, 0, present);
            let s1 = fog_eye_phase_seq_in(&two_view, 1, present);
            assert!(fog_foveation_pack_row32(
                &mut buf, FOG_BLOCK_BYTES, 0, false, false, false, 1, s0, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
            ));
            l_phases.push((r32(&buf, 12) >> 4) & 3);
            assert!(fog_foveation_pack_row32(
                &mut buf, FOG_BLOCK_BYTES, 1, false, false, false, 1, s1, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
            ));
            r_phases.push((r32(&buf, 12) >> 4) & 3);
        }
        assert_eq!(l_phases, vec![0b00, 0b11, 0b10, 0b01]);
        assert_eq!(r_phases, vec![0b00, 0b11, 0b10, 0b01]);

        // AER (alternating Presents per eye): each eye visits all 4 phases on consecutive eye frames.
        let aer = [AtomicU64::new(0), AtomicU64::new(0)];
        let (mut aer_l, mut aer_r) = (Vec::new(), Vec::new());
        for present in 0..8u32 {
            let side = (present & 1) as i32;
            let seq = fog_eye_phase_seq_in(&aer, side, present);
            assert!(fog_foveation_pack_row32(
                &mut buf, FOG_BLOCK_BYTES, side, false, false, false, 1, seq, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
            ));
            if side == 0 {
                aer_l.push((r32(&buf, 12) >> 4) & 3);
            } else {
                aer_r.push((r32(&buf, 12) >> 4) & 3);
            }
        }
        assert_eq!(aer_l, vec![0b00, 0b11, 0b10, 0b01]);
        assert_eq!(aer_r, vec![0b00, 0b11, 0b10, 0b01]);

        // Scope/mirror (side == -1) and mode == 0 deterministically clear cb6[32] to tagged mode 0.
        assert!(fog_foveation_pack_row32(
            &mut buf, FOG_BLOCK_BYTES, -1, true, true, true, 2, 1, [0.35, 0.45], [0.65, 0.55], [0.28, 0.42],
        ));
        assert_eq!(r32(&buf, 0), 0);
        assert_eq!(r32(&buf, 12), FOG_FOVEATED_TAG_HI24);
    }

    #[test]
    fn rt_filter_foveation_row45_detects_eye_from_frustum_and_packs_modes() {
        let mut buf = vec![0u8; NRD_RELAX_FOVEATED_BYTES as usize];
        let set_vec3 = |b: &mut [u8], row: usize, v: [f32; 3]| {
            for (i, f) in v.into_iter().enumerate() {
                b[row * 16 + i * 4..row * 16 + i * 4 + 4].copy_from_slice(&f.to_le_bytes());
            }
        };
        let r45 = |b: &[u8], off: usize| u32::from_le_bytes(b[720 + off..724 + off].try_into().unwrap());

        // Asymmetric Quest-like frustum: left eye l+r < 0 => dot(fwd, right) < 0.
        set_vec3(&mut buf, 17, [1.0, 0.0, 0.0]);
        set_vec3(&mut buf, 19, [-0.15, 0.0, 1.0]);
        buf[704..720].fill(0xEE);
        let ship = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_PREPASS_BYTES, 0, true, true, true, Some([-0.3, 0.3]), 99,
            [0.62, 0.41], [0.38, 0.41], [0.22, 0.36],
        );
        assert_eq!(ship, NRD_RELAX_FOVEATED_BYTES);
        assert!(buf[704..720].iter().all(|&b| b == 0));
        assert_eq!(r45(&buf, 0), pack_unorm16_pair(0.62, 0.41));
        assert_eq!(r45(&buf, 4), pack_unorm16_pair(0.22, 0.36));
        assert_eq!(r45(&buf, 8), RT_FOVEATED_TAG_HI24 | 2);
        assert_eq!(r45(&buf, 12), 0);

        // Right eye (712B A-Trous): dot(fwd, right) > 0, bytes 704..711 preserved, 712..719 zeroed.
        set_vec3(&mut buf, 19, [0.15, 0.0, 1.0]);
        buf[704..712].fill(0x55);
        buf[712..720].fill(0xEE);
        let ship = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_ATROUS_BYTES, 0, true, true, true, Some([-0.3, 0.3]), 1,
            [0.62, 0.41], [0.38, 0.41], [0.22, 0.36],
        );
        assert_eq!(ship, NRD_RELAX_FOVEATED_BYTES);
        assert!(buf[704..712].iter().all(|&b| b == 0x55));
        assert!(buf[712..720].iter().all(|&b| b == 0));
        assert_eq!(r45(&buf, 0), pack_unorm16_pair(0.38, 0.41));
        assert_eq!(r45(&buf, 8), RT_FOVEATED_TAG_HI24 | 1);

        // Symmetric projection (dot == 0): averages left and right gaze UV.
        set_vec3(&mut buf, 19, [0.0, 0.0, 1.0]);
        let _ = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_PREPASS_BYTES, 0, true, true, true, Some([0.0, 0.0]), 2,
            [0.40, 0.42], [0.60, 0.58], [0.22, 0.36],
        );
        assert_eq!(r45(&buf, 0), pack_unorm16_pair(0.50, 0.50));

        // Scope/mirror (side == -1) or mode 0 forces effective_mode = 0.
        let _ = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_PREPASS_BYTES, -1, true, true, true, Some([-0.3, 0.3]), 2,
            [0.62, 0.41], [0.38, 0.41], [0.22, 0.36],
        );
        assert_eq!(r45(&buf, 0), 0);
        assert_eq!(r45(&buf, 8), RT_FOVEATED_TAG_HI24);

        // Non-engine-stereo (AER): side 0/1 selects physical eye via main_is_right.
        let _ = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_PREPASS_BYTES, 0, true, false, false, None, 2,
            [0.62, 0.41], [0.38, 0.41], [0.22, 0.36],
        );
        assert_eq!(r45(&buf, 0), pack_unorm16_pair(0.38, 0.41));
        let _ = rt_filter_foveation_pack_row45(
            &mut buf, NRD_RELAX_PREPASS_BYTES, 1, true, false, false, None, 2,
            [0.62, 0.41], [0.38, 0.41], [0.22, 0.36],
        );
        assert_eq!(r45(&buf, 0), pack_unorm16_pair(0.62, 0.41));

        // Wrong size: untouched.
        assert_eq!(
            rt_filter_foveation_pack_row45(
                &mut buf, 516, 0, true, true, true, None, 2, [0.5, 0.5], [0.5, 0.5], [0.22, 0.36]
            ),
            516
        );
    }

    #[test]
    fn rt_trace_foveation_row207_selects_eye_and_preserves_row206x() {
        let mut buf = vec![0u8; RT_COMMON_FOVEATED_BYTES as usize];
        let r207 = |b: &[u8], off: usize| u32::from_le_bytes(b[3312 + off..3316 + off].try_into().unwrap());
        let r206w = |b: &[u8]| u32::from_le_bytes(b[3308..3312].try_into().unwrap());
        buf[3296..3300].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        buf[3300..3312].fill(0xEE);
        buf[204 * 16 + 12..204 * 16 + 16].copy_from_slice(&1u32.to_le_bytes());
        let ship = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_LEGACY_BYTES, 0, true, true, true, 99, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], 0, 0,
        );
        assert_eq!(ship, RT_COMMON_FOVEATED_BYTES);
        assert_eq!(u32::from_le_bytes(buf[3296..3300].try_into().unwrap()), 0x1234_5678);
        assert!(buf[3300..3312].iter().all(|&b| b == 0));
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.62, 0.41));
        assert_eq!(r207(&buf, 4), pack_unorm16_pair(0.22, 0.36));
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24 | 2);
        assert_eq!(r207(&buf, 12), 0);

        // Shadow checker occupies cb6[206].w (3308..3311) without colliding with cb6[207].w (`far_word`) or cb6[206].x.
        buf[3300..3312].fill(0xAB);
        buf[204 * 16 + 12..204 * 16 + 16].copy_from_slice(&2u32.to_le_bytes());
        let fw = rt_trace_far_word(0.36, 5, 460, true);
        let ship = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 0, true, true, true, 1, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 393516,
        );
        assert_eq!(ship, RT_COMMON_FOVEATED_BYTES);
        assert_eq!(u32::from_le_bytes(buf[3296..3300].try_into().unwrap()), 0x1234_5678);
        assert!(buf[3300..3308].iter().all(|&b| b == 0xAB));
        assert_eq!(r206w(&buf), 393516);
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.38, 0.41));
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24 | 1);
        assert_eq!(r207(&buf, 12), fw);

        buf[204 * 16 + 12..204 * 16 + 16].copy_from_slice(&0u32.to_le_bytes());
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 0, true, true, true, 2, [0.40, 0.40], [0.60, 0.60], [0.22, 0.36], 0, 0,
        );
        assert_eq!(r206w(&buf), 0);
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.50, 0.50));

        // Invalid / non-eye side clears both mode/far_word and shadow_checker.
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, -1, true, true, true, 2, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 393516,
        );
        assert_eq!(r206w(&buf), 0);
        assert_eq!(r207(&buf, 0), 0);
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24);
        assert_eq!(r207(&buf, 12), 0);

        // Mode 0 + shadow_checker 0 clears gaze/far_word/shadow_checker cleanly (zeroing uninitialized padding).
        buf[3308..3312].fill(0xFF);
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 0, true, true, true, 0, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 0,
        );
        assert_eq!(r206w(&buf), 0);
        assert_eq!(r207(&buf, 0), 0);
        assert_eq!(r207(&buf, 4), 0);
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24);
        assert_eq!(r207(&buf, 12), 0);

        // Mode 0 + shadow_checker != 0 still populates per-eye gaze UV in cb6[207].x while keeping mode 0 / far_word 0!
        buf[204 * 16 + 12..204 * 16 + 16].copy_from_slice(&1u32.to_le_bytes());
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 0, true, true, true, 0, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 393516,
        );
        assert_eq!(r206w(&buf), 393516);
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.62, 0.41));
        assert_eq!(r207(&buf, 4), 0);
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24);
        assert_eq!(r207(&buf, 12), 0);

        // AER (engine_stereo_on = false): side 0/1 selects physical eye via main_is_right and preserves far_word.
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 0, true, false, false, 2, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 0,
        );
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.38, 0.41));
        assert_eq!(r207(&buf, 8), RT_FOVEATED_TAG_HI24 | 2);
        assert_eq!(r207(&buf, 12), fw);
        let _ = rt_trace_foveation_pack_row207(
            &mut buf, RT_COMMON_BYTES, 1, true, false, false, 2, [0.62, 0.41], [0.38, 0.41], [0.22, 0.36], fw, 0,
        );
        assert_eq!(r207(&buf, 0), pack_unorm16_pair(0.62, 0.41));
        assert_eq!(r207(&buf, 12), fw);

        assert_eq!(
            rt_trace_foveation_pack_row207(
                &mut buf, 3000, 0, true, true, true, 2, [0.5, 0.5], [0.5, 0.5], [0.22, 0.36], 0, 0
            ),
            3000
        );
    }

    #[test]
    fn resolve_foveation_geometry_honors_tighten_off_fallback() {
        let (_l, _r, radii_off) = resolve_foveation_geometry(false, 0.14, false);
        assert_eq!(radii_off, [0.22, 0.36]);
        let (_l, _r, radii_lb) = resolve_foveation_geometry(false, 0.12, false);
        assert_eq!(radii_lb, [0.22, 0.34]);
        let (_l, _r, radii_skip) = resolve_foveation_geometry(true, 0.14, true);
        assert_eq!(radii_skip, [0.22, 0.36]);
    }

    #[test]
    fn rt_trace_far_word_packs_radii_and_modes_cleanly() {
        let w = rt_trace_far_word(0.36, 5, 0, true);
        let r = (w & 0xFFFF) as f32 / 65535.0;
        assert!((r - 0.46).abs() < 1e-4, "r={r}");
        assert_eq!((w >> 16) & 0xF, 2);
        assert_eq!((w >> 20) & 0xF, 1);
        assert_eq!((w >> 24) & 1, 1);

        let w2 = rt_trace_far_word(0.42, 1, 300, false);
        let r2 = (w2 & 0xFFFF) as f32 / 65535.0;
        assert!((r2 - 0.44).abs() < 1e-4, "r2={r2}");
        assert_eq!((w2 >> 16) & 0xF, 1);
        assert_eq!((w2 >> 20) & 0xF, 1);
        assert_eq!((w2 >> 24) & 1, 0);

        // Verify all far_mode mappings including out-of-range fallback to (0, 0).
        for (mode, exp_pt, exp_rtxdi) in [
            (0, 0, 0),
            (1, 1, 1),
            (2, 2, 2),
            (3, 1, 0),
            (4, 2, 0),
            (5, 2, 1),
            (6, 0, 0),
            (u32::MAX, 0, 0),
        ] {
            let wm = rt_trace_far_word(0.36, mode, 0, false);
            assert_eq!((wm >> 16) & 0xF, exp_pt, "mode={mode}");
            assert_eq!((wm >> 20) & 0xF, exp_rtxdi, "mode={mode}");
        }

        // Large unified foveation regions (e.g. ~100x99 -> r_out ~0.704, 100x100 -> r_out = 1.5 clamped to 1.0)
        // must keep r_far >= r_out without overflowing or panicking.
        let w_large = rt_trace_far_word(0.704, 1, 0, true);
        let r_large = (w_large & 0xFFFF) as f32 / 65535.0;
        assert!((r_large - 0.804).abs() < 1e-4, "r_large={r_large}");
        let w_cap = rt_trace_far_word(0.95, 1, 500, true);
        let r_cap = (w_cap & 0xFFFF) as f32 / 65535.0;
        assert!((r_cap - 0.97).abs() < 1e-4, "r_cap={r_cap}");
        for high_r in [0.98f32, 1.0, 1.5] {
            let w_hi = rt_trace_far_word(high_r, 1, 0, true);
            let r_hi = (w_hi & 0xFFFF) as f32 / 65535.0;
            assert!((r_hi - 1.0).abs() < 1e-4, "high_r={high_r} r_hi={r_hi}");
        }
        // Huge far_radius_milli clamps cleanly to max_r.
        let w_milli = rt_trace_far_word(0.36, 1, u32::MAX, true);
        let r_milli = (w_milli & 0xFFFF) as f32 / 65535.0;
        assert!((r_milli - 0.98).abs() < 1e-4, "r_milli={r_milli}");

        // Non-finite r_out falls back cleanly to 0.5 -> r_far = 0.60.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let wb = rt_trace_far_word(bad, 2, 0, true);
            let rb = (wb & 0xFFFF) as f32 / 65535.0;
            assert!((rb - 0.60).abs() < 1e-4, "bad={bad} rb={rb}");
        }
    }

    #[test]
    fn rt_trace_pack_row207_disables_100x100_and_non_rendering_engine_stereo() {
        let mut buf = vec![0u8; RT_COMMON_FOVEATED_BYTES as usize];
        // Unified 100%x100% region (`radii=[1.5, 1.5]`) with off-center eye gaze must force mode=0 & far_word=0.
        let far = rt_trace_far_word(0.36, 1, 0, true);
        let ship = rt_trace_foveation_pack_row207(
            &mut buf,
            RT_COMMON_BYTES,
            0,
            false,
            true,
            true,
            2,
            [0.2, 0.2],
            [0.8, 0.8],
            [1.5, 1.5],
            far,
            0,
        );
        assert_eq!(ship, RT_COMMON_FOVEATED_BYTES);
        let row = 207 * 16;
        assert_eq!(u32::from_le_bytes(buf[row + 8..row + 12].try_into().unwrap()), RT_FOVEATED_TAG_HI24);
        assert_eq!(u32::from_le_bytes(buf[row + 12..row + 16].try_into().unwrap()), 0);

        // Engine stereo non-rendering (1-eye menu) or side != 0 (PiP scope) must force mode=0, far_word=0, and shadow_checker=0.
        for (es_rend, side) in [(false, 0), (true, 1), (true, 2)] {
            let s = rt_trace_foveation_pack_row207(
                &mut buf,
                RT_COMMON_BYTES,
                side,
                false,
                true,
                es_rend,
                2,
                [0.5, 0.5],
                [0.5, 0.5],
                [0.22, 0.36],
                far,
                393516,
            );
            assert_eq!(s, RT_COMMON_FOVEATED_BYTES);
            assert_eq!(u32::from_le_bytes(buf[3308..3312].try_into().unwrap()), 0);
            assert_eq!(u32::from_le_bytes(buf[row + 8..row + 12].try_into().unwrap()), RT_FOVEATED_TAG_HI24);
            assert_eq!(u32::from_le_bytes(buf[row + 12..row + 16].try_into().unwrap()), 0);
        }
    }
}
