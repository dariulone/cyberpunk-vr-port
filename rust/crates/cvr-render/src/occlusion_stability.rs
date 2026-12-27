//! VR software occlusion culling stability (`visQuerySingleFrustum` + `TestProjectedAabb`).
//!
//! REDengine 4's CPU software occlusion rasterizer (`sub_143539EE0` -> `sub_143606F40` ->
//! `sub_143608380` -> `sub_143962C40` / `sub_1439634A0`) breaks in two compounding ways in VR:
//!
//! 1. **Under-sampled VR depth buffer (`sub_143539EE0` / `sub_143606F40`):**
//!    `sub_143539EE0` sizes the occlusion buffer as `sqrt(2073600 * view_aspect) / DepthBufferDimScale`
//!    (`DepthBufferDimScale = 6`). Under side-by-side `xr_engine_stereo=1` (e.g. `5712 x 3088`),
//!    `view_aspect = 1.85` (two eyes wide) even though MAIN's occlusion frustum is a ~1:1 single-eye
//!    union camera, shrinking vertical resolution to `176 -> 192 px` across VR's `~105-120 deg`
//!    vertical FOV (`0.60-0.75 deg` per occlusion pixel vs `~0.28 deg` on 16:9 flatscreen). Small
//!    props (and under wide symmetric FOV even whole rear building walls) span `< 1` occlusion pixel
//!    above foreground roof/pillar silhouettes and flip occluded/visible on `0.25 deg` head turns.
//! 2. **Non-conservative occluder edge bleed + stereo IPD parallax (`sub_1439634A0`):**
//!    Occluders are rasterized with pixel-center coverage (`sub_143962C40`) and tested on `2x2`
//!    quads (`sub_1439634A0`) from the single head-center camera, so an occluder edge can bleed up
//!    to `1` occlusion pixel past its true silhouette and ignore the `+/- half_ipd` horizontal
//!    offset of the left/right eyes.
//!
//! Two minimal hooks close both causes without disabling occlusion culling:
//! - In `cvr_cull_visquery_prepare` (`sub_143606F40`), clamp active occlusion buffer width and height
//!   (`tester + 0x194` / `+0x198`) to at least `CyberpunkVR_OcclusionMinDim` (`512` default ->
//!   `~0.20 deg/px`, matching desktop angular density at VR's ~1:1 eye union aspect).
//! - In `cvr_occlusion_test_aabb` (`sub_1439634A0`, the single chokepoint called by all 4 engine
//!   occlusion testers `sub_1439639A0`, `sub_143963C30`, `sub_143964280`, `sub_1439647B0`), expand
//!   the projected `[min_x, max_x] x [min_y, max_y]` test rect by a small conservative guard band
//!   (`CyberpunkVR_OcclusionGuardBandPxX10`, default `20` = `2.0 px` vertical, `2.5 px` horizontal
//!   under engine stereo to absorb both non-conservative rasterization and stereo IPD parallax).
#![allow(unsafe_op_in_unsafe_fn)]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

use cvr_engine::code::{image_base, read, read_bytes, write};

/// 2.51 RVA of `OcclusionRasterizer::TestProjectedAabb` (`sub_1439634A0`).
pub const OCCLUSION_TEST_AABB_RVA: usize = 0x396_34A0;

/// Verified 2.51 prologue of `sub_1439634A0`:
/// `mov r11, rsp; mov [r11+8], rbx; mov [r11+10h], rbp; push rsi; push rdi; push r12`.
const OCCLUSION_TEST_AABB_PROLOGUE: [u8; 15] = [
    0x4C, 0x8B, 0xDC, 0x49, 0x89, 0x5B, 0x08, 0x49, 0x89, 0x6B, 0x10, 0x56, 0x57, 0x41, 0x54,
];

/// Minimum software-occlusion buffer width & height (pixels; rounded up to 32 by `sub_14360C010`).
/// `0` restores vanilla `sub_143539EE0` sizing (`326 x 176 -> 352 x 192`).
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static CyberpunkVR_OcclusionMinDim: AtomicU32 = AtomicU32::new(512);

/// Conservative screen-space AABB guard band in tenths of an occlusion pixel (`20` = `2.0 px`).
/// `0` restores vanilla zero-margin depth testing.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static CyberpunkVR_OcclusionGuardBandPxX10: AtomicU32 = AtomicU32::new(20);

/// Trampoline slot for `sub_1439634A0` filled by MinHook during `cvr_engine_detours_attach`.
#[no_mangle]
pub static cvr_occlusion_test_aabb_original: AtomicUsize = AtomicUsize::new(0);

/// Guard predicate: only attach `sub_1439634A0` if the 2.51 prologue matches verbatim.
pub extern "C" fn occlusion_test_aabb_wanted() -> bool {
    let base = image_base();
    if base == 0 {
        return false;
    }
    let mut got = [0u8; OCCLUSION_TEST_AABB_PROLOGUE.len()];
    read_bytes(base + OCCLUSION_TEST_AABB_RVA, &mut got) && got == OCCLUSION_TEST_AABB_PROLOGUE
}

/// Computes the VR-corrected software occlusion buffer dimensions `(width, height)`.
///
/// Leaves vanilla dimensions untouched when `min_dim == 0` or when inputs are out of range.
#[inline]
pub fn vr_occlusion_dims(w: u32, h: u32, min_dim: u32) -> (u32, u32) {
    if min_dim == 0 || w == 0 || h == 0 || w > 4096 || h > 4096 {
        return (w, h);
    }
    let target = min_dim.clamp(128, 1024);
    (w.max(target), h.max(target))
}

/// Called from `cvr_cull_visquery_prepare` (`sub_143606F40`) right before the original runs.
///
/// Only touches testers whose occlusion gate (`tester + 0x19E`) is enabled.
#[inline]
pub unsafe fn upgrade_occlusion_dims(tester: usize) {
    let min_dim = CyberpunkVR_OcclusionMinDim.load(Relaxed);
    if min_dim == 0 || tester == 0 {
        return;
    }
    let Some(gate) = read::<u8>(tester + 0x19E) else {
        return;
    };
    if gate == 0 {
        return;
    }
    let (Some(w), Some(h)) = (read::<u32>(tester + 0x194), read::<u32>(tester + 0x198)) else {
        return;
    };
    let (nw, nh) = vr_occlusion_dims(w, h, min_dim);
    if nw != w {
        let _ = write(tester + 0x194, nw);
    }
    if nh != h {
        let _ = write(tester + 0x198, nh);
    }
}

/// Expands a projected screen-space AABB `[min_x, min_y, min_z, w]`, `[max_x, max_y, max_z, w]`
/// by `(pad_x, pad_y)` occlusion pixels while leaving depth lanes, invalid/NaN rects, and
/// completely off-screen rects untouched.
#[inline]
pub fn expand_occlusion_rect(
    min_v: [f32; 4],
    max_v: [f32; 4],
    buf_w: f32,
    buf_h: f32,
    pad_x: f32,
    pad_y: f32,
) -> ([f32; 4], [f32; 4]) {
    if !(buf_w > 0.0 && buf_h > 0.0 && pad_x >= 0.0 && pad_y >= 0.0)
        || (pad_x == 0.0 && pad_y == 0.0)
    {
        return (min_v, max_v);
    }
    let (min_x, min_y) = (min_v[0], min_v[1]);
    let (max_x, max_y) = (max_v[0], max_v[1]);
    if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
        return (min_v, max_v);
    }
    if min_x > max_x || min_y > max_y {
        return (min_v, max_v);
    }
    // Never pull completely off-screen boxes back onto the occlusion buffer.
    if max_x < 0.0 || max_y < 0.0 || min_x >= buf_w || min_y >= buf_h {
        return (min_v, max_v);
    }
    let mut out_min = min_v;
    let mut out_max = max_v;
    out_min[0] = (min_x - pad_x).max(0.0);
    out_min[1] = (min_y - pad_y).max(0.0);
    out_max[0] = (max_x + pad_x).min(buf_w);
    out_max[1] = (max_y + pad_y).min(buf_h);
    (out_min, out_max)
}

/// Detour of `sub_1439634A0(rasterizer, out_vis, min_xyzw, max_xyzw) -> out_vis`.
#[no_mangle]
pub unsafe extern "C" fn cvr_occlusion_test_aabb(
    rasterizer: *const u8,
    out_vis: *mut u8,
    min_v: *const [f32; 4],
    max_v: *const [f32; 4],
) -> *mut u8 {
    let original: unsafe extern "C" fn(*const u8, *mut u8, *const [f32; 4], *const [f32; 4]) -> *mut u8 =
        core::mem::transmute(cvr_occlusion_test_aabb_original.load(Acquire));

    let pad_x10 = CyberpunkVR_OcclusionGuardBandPxX10.load(Relaxed);
    if pad_x10 == 0 || rasterizer.is_null() || min_v.is_null() || max_v.is_null() {
        return original(rasterizer, out_vis, min_v, max_v);
    }

    let max_arr = *max_v;
    // Fast path: reversed-Z near-clipped objects (`max_z >= 1.0`) immediately return visible (2).
    if max_arr[2] >= 1.0 {
        return original(rasterizer, out_vis, min_v, max_v);
    }

    let min_arr = *min_v;
    let buf_w = *(rasterizer.add(0x48) as *const i32) as f32;
    let buf_h = *(rasterizer.add(0x4C) as *const i32) as f32;
    let pad_y = (pad_x10.min(160) as f32) * 0.1;
    // Add 25% extra horizontal margin under single-frustum engine stereo for +/- half-IPD parallax.
    let pad_x = if crate::engine_stereo::enabled() {
        pad_y * 1.25
    } else {
        pad_y
    };

    let (pmin, pmax) = expand_occlusion_rect(min_arr, max_arr, buf_w, buf_h, pad_x, pad_y);
    original(rasterizer, out_vis, &pmin, &pmax)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vr_occlusion_dims_upgrades_squashed_stereo_buffer() {
        assert_eq!(vr_occlusion_dims(326, 176, 512), (512, 512));
        assert_eq!(vr_occlusion_dims(640, 360, 512), (640, 512));
        assert_eq!(vr_occlusion_dims(960, 640, 512), (960, 640));
    }

    #[test]
    fn vr_occlusion_dims_respects_disable_and_sanity_bounds() {
        assert_eq!(vr_occlusion_dims(326, 176, 0), (326, 176));
        assert_eq!(vr_occlusion_dims(0, 176, 512), (0, 176));
        assert_eq!(vr_occlusion_dims(326, 0, 512), (326, 0));
        assert_eq!(vr_occlusion_dims(5000, 176, 512), (5000, 176));
        assert_eq!(vr_occlusion_dims(326, 176, 4096), (1024, 1024));
    }

    #[test]
    fn expand_occlusion_rect_pads_and_clamps_preserving_depth() {
        let (mn, mx) = expand_occlusion_rect(
            [100.2, 50.4, 0.003, 1.0],
            [101.0, 51.2, 0.004, 1.0],
            512.0,
            512.0,
            2.5,
            2.0,
        );
        assert_eq!(mn, [97.7, 48.4, 0.003, 1.0]);
        assert_eq!(mx, [103.5, 53.2, 0.004, 1.0]);

        // Clamps cleanly at buffer edges.
        let (mn2, mx2) = expand_occlusion_rect(
            [1.0, 510.5, 0.01, 1.0],
            [511.0, 511.5, 0.02, 1.0],
            512.0,
            512.0,
            2.5,
            2.0,
        );
        assert_eq!(mn2[0], 0.0);
        assert_eq!(mn2[1], 508.5);
        assert_eq!(mx2[0], 512.0);
        assert_eq!(mx2[1], 512.0);
    }

    #[test]
    fn expand_occlusion_rect_ignores_offscreen_and_nan() {
        let off_min = [-20.0, 10.0, 0.01, 1.0];
        let off_max = [-1.0, 20.0, 0.02, 1.0];
        assert_eq!(
            expand_occlusion_rect(off_min, off_max, 512.0, 512.0, 2.5, 2.0),
            (off_min, off_max)
        );

        let nan_min = [f32::NAN, 10.0, 0.01, 1.0];
        let nan_max = [20.0, 20.0, 0.02, 1.0];
        let (got_min, got_max) = expand_occlusion_rect(nan_min, nan_max, 512.0, 512.0, 2.5, 2.0);
        assert!(got_min[0].is_nan());
        assert_eq!(got_max, nan_max);
    }
}
