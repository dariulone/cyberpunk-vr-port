//! THE RUNTIME'S LENS OUTLINE PER EYE (XR_KHR_visibility_mask): what each eye can see through its lens, as the runtime
//! knows it -- the hidden-area mask's shape when the runtime gives one (cvr-render hidden_area), instead of the ellipse
//! a user sizes by eye.
//!
//! The extension is enabled with the instance when the runtime offers it. Each eye's outline is the line loop
//! (XR_VISIBILITY_MASK_TYPE_LINE_LOOP_KHR): the boundary of the visible area in the view's projection plane at one
//! metre (x right, y up: the same tangents as the view's FOV angles). It is asked for once the session exists and again
//! when the runtime says it changed (XrEventDataVisibilityMaskChangedKHR). An outline is kept only if it is plausible
//! for the eye's FOV -- it holds the straight-ahead direction and lies within the FOV's tangents (with a little
//! slack) -- so a runtime that answers in other units leaves the ellipse in place rather than masking what is seen.
use core::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use cvr_host::log;
use openxr_sys as xr;
#[cfg(not(test))]
use xr::Handle as _;

pub const EXTENSION: &CStr = c"XR_KHR_visibility_mask";

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The outlines are to be asked for at the next located views (their FOVs check them).
static PENDING: AtomicBool = AtomicBool::new(false);
static INSTANCE: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static OUTLINES: Mutex<[Option<Arc<Vec<[f32; 2]>>>; 2]> = Mutex::new([None, None]);

/// The instance enabled the extension.
pub fn enabled(instance: u64) {
    INSTANCE.store(instance, Relaxed);
    ENABLED.store(true, Relaxed);
    PENDING.store(true, Relaxed);
}
/// The runtime said the outlines changed (XrEventDataVisibilityMaskChangedKHR).
pub fn changed() {
    PENDING.store(ENABLED.load(Relaxed), Relaxed);
}
/// At the located views: the outlines asked for when pending.
///
/// # Safety
/// As `query`.
#[cfg(not(test))]
pub unsafe fn refresh(session: u64, fovs: [[f32; 4]; 2]) {
    if PENDING.swap(false, Relaxed) {
        // SAFETY: the caller's session.
        unsafe { query(session, fovs) };
    }
}

/// Eye `eye`'s visible outline (tangents, x right, y up), when the runtime gave a plausible one.
pub fn outline(eye: usize) -> Option<Arc<Vec<[f32; 2]>>> {
    if eye > 1 {
        return None;
    }
    OUTLINES.lock().unwrap_or_else(|p| p.into_inner())[eye].clone()
}
/// Changes whenever the outlines do.
pub fn generation() -> u64 {
    GENERATION.load(Relaxed)
}

/// Whether `outline` is plausible for an eye whose FOV angles are `fov` (left, right, up, down radians): at least three
/// vertices, the straight-ahead direction inside, every vertex within the FOV's tangents grown by 10 %, and the
/// outline's bounds covering at least half of the FOV's on each axis.
pub fn plausible(outline: &[[f32; 2]], fov: [f32; 4]) -> bool {
    if outline.len() < 3 || outline.iter().any(|v| !v[0].is_finite() || !v[1].is_finite()) {
        return false;
    }
    let (l, r, u, d) = (fov[0].tan(), fov[1].tan(), fov[2].tan(), fov[3].tan());
    if !(l < 0.0 && r > 0.0 && u > 0.0 && d < 0.0) {
        return false;
    }
    let slack = 1.1;
    if outline.iter().any(|&[x, y]| x < l * slack || x > r * slack || y > u * slack || y < d * slack) {
        return false;
    }
    let (mut x0, mut x1, mut y0, mut y1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for &[x, y] in outline {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    if (x1 - x0) < 0.5 * (r - l) || (y1 - y0) < 0.5 * (u - d) {
        return false;
    }
    // the straight-ahead direction inside (even-odd)
    let mut inside = false;
    let mut j = outline.len() - 1;
    for i in 0..outline.len() {
        let ([xi, yi], [xj, yj]) = (outline[i], outline[j]);
        if (yi > 0.0) != (yj > 0.0) && 0.0 < (xj - xi) * (0.0 - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// The loop's vertices in the order its indices give (the vertices as they come when there are none).
pub fn ordered(vertices: &[[f32; 2]], indices: &[u32]) -> Vec<[f32; 2]> {
    if indices.is_empty() {
        return vertices.to_vec();
    }
    indices.iter().filter_map(|&i| vertices.get(i as usize).copied()).collect()
}

#[cfg(not(test))]
extern "system" {
    fn xrGetInstanceProcAddr(instance: xr::Instance, name: *const c_char, function: *mut Option<xr::pfn::VoidFunction>) -> xr::Result;
}

/// Both eyes' outlines asked for again (the session exists, or the runtime said they changed); `fovs` the views' FOV
/// angles (left, right, up, down) to check them against.
///
/// # Safety
/// `session` is the live session of the instance `enabled` was told.
#[cfg(not(test))]
pub unsafe fn query(session: u64, fovs: [[f32; 4]; 2]) {
    if !ENABLED.load(Relaxed) || session == 0 {
        return;
    }
    let instance = xr::Instance::from_raw(INSTANCE.load(Relaxed));
    let mut function: Option<xr::pfn::VoidFunction> = None;
    // SAFETY: the loader's lookup into a local.
    if unsafe { xrGetInstanceProcAddr(instance, c"xrGetVisibilityMaskKHR".as_ptr(), &mut function) }.into_raw() < 0 {
        return;
    }
    let Some(function) = function else { return };
    // SAFETY: the extension's entry point by its name.
    let get: xr::pfn::GetVisibilityMaskKHR = unsafe { core::mem::transmute(function) };
    let session = xr::Session::from_raw(session);
    let mut got: [Option<Arc<Vec<[f32; 2]>>>; 2] = [None, None];
    for (eye, slot) in got.iter_mut().enumerate() {
        let mut mask = xr::VisibilityMaskKHR {
            ty: xr::StructureType::VISIBILITY_MASK_KHR,
            next: core::ptr::null_mut(),
            vertex_capacity_input: 0,
            vertex_count_output: 0,
            vertices: core::ptr::null_mut(),
            index_capacity_input: 0,
            index_count_output: 0,
            indices: core::ptr::null_mut(),
        };
        let kind = xr::VisibilityMaskTypeKHR::LINE_LOOP;
        let stereo = xr::ViewConfigurationType::PRIMARY_STEREO;
        // SAFETY (both calls): the two-call idiom with buffers of the sizes the first call reported.
        let res = unsafe { get(session, stereo, eye as u32, kind, &mut mask) };
        if res.into_raw() < 0 || mask.vertex_count_output == 0 {
            log!("[visibility-mask] eye {eye}: none (res={})\n", res.into_raw());
            continue;
        }
        let mut vertices = vec![xr::Vector2f { x: 0.0, y: 0.0 }; mask.vertex_count_output as usize];
        let mut indices = vec![0u32; mask.index_count_output as usize];
        mask.vertex_capacity_input = vertices.len() as u32;
        mask.vertices = vertices.as_mut_ptr();
        mask.index_capacity_input = indices.len() as u32;
        mask.indices = if indices.is_empty() { core::ptr::null_mut() } else { indices.as_mut_ptr() };
        let res = unsafe { get(session, stereo, eye as u32, kind, &mut mask) };
        if res.into_raw() < 0 {
            log!("[visibility-mask] eye {eye}: refused (res={})\n", res.into_raw());
            continue;
        }
        vertices.truncate(mask.vertex_count_output as usize);
        indices.truncate(mask.index_count_output as usize);
        let points: Vec<[f32; 2]> = vertices.iter().map(|v| [v.x, v.y]).collect();
        let outline = ordered(&points, &indices);
        if plausible(&outline, fovs[eye]) {
            log!("[visibility-mask] eye {eye}: the runtime's lens outline, {} vertices\n", outline.len());
            *slot = Some(Arc::new(outline));
        } else {
            log!(
                "[visibility-mask] eye {eye}: {} vertices do not fit the eye's FOV {:?}; the user's ellipse stays\n",
                outline.len(),
                fovs[eye]
            );
        }
    }
    *OUTLINES.lock().unwrap_or_else(|p| p.into_inner()) = got;
    GENERATION.fetch_add(1, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quest3() -> [f32; 4] {
        [-0.942, 0.698, 0.778, -0.954]
    }

    #[test]
    fn an_outline_must_fit_the_eye() {
        let f = quest3();
        let (l, r, u, d) = (f[0].tan(), f[1].tan(), f[2].tan(), f[3].tan());
        let ellipse: Vec<[f32; 2]> = (0..64)
            .map(|i| {
                let a = i as f32 / 64.0 * core::f32::consts::TAU;
                let (c, s) = (a.cos(), a.sin());
                [if c < 0.0 { -l * c } else { r * c }, if s > 0.0 { u * s } else { -d * s }]
            })
            .collect();
        assert!(plausible(&ellipse, f));
        // in NDC instead of tangents: the left half too narrow for this eye's 54 degrees
        let ndc: Vec<[f32; 2]> = (0..64).map(|i| {
            let a = i as f32 / 64.0 * core::f32::consts::TAU;
            [0.2 * a.cos(), 0.2 * a.sin()]
        }).collect();
        assert!(!plausible(&ndc, f));
        // UV [0, 1]: the straight-ahead direction outside
        let uv: Vec<[f32; 2]> = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        assert!(!plausible(&uv, f));
        assert!(!plausible(&ellipse[..2], f));
    }

    #[test]
    fn a_loop_follows_its_indices() {
        let v = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
        assert_eq!(ordered(&v, &[2, 0, 1]), vec![[1.0, 1.0], [0.0, 0.0], [1.0, 0.0]]);
        assert_eq!(ordered(&v, &[]), v.to_vec());
    }
}
