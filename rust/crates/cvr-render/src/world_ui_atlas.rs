//! World UI sharpness on 2.51:
//! 1. Shared atlas scaling (`xr_world_ui_atlas`: 2K / 4K / 6K / 8K, default 4K).
//!    Scales the shared `inkWorldLayer` atlas texture and the 126 rectangles packed into it together while keeping
//!    logical tier thresholds and the dedicated 2048 target unchanged. `VirtualWindow::UpdateRenderRect` (`0xB29400`)
//!    derives the render viewport from `DynamicTexture`'s physical size * UVs, so all three widget classes (device
//!    screens, street signs, ads) render at the scaled physical resolution.
//! 2. VR coverage normalization (`xr_world_ui_coverage_fix`, default 1).
//!    In VR, wide rectilinear FOV inflates the view frustum area 3.6x-7.6x over flat 16:9 80 deg (starving widgets
//!    in the center of view by 1-1.5 tiers) while stretching projected AABB area by sec^3(theta) near lens edges
//!    (causing signs to snap sharp in periphery and blur again when looked at directly). Normalizing by
//!    `K_fov * cos^4(theta)` restores flat-equivalent center tiers, removes lens-edge popping, and prevents
//!    peripheral banners from stealing high-res slots.
use core::cell::Cell;
use cvr_engine::code::read;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

type Size = [f32; 2];
const STOCK: u32 = 2048;
const DEFAULT: u32 = 4096;
const SIZES: [u32; 4] = [STOCK, DEFAULT, 6144, 8192];

/// Reference flat 16:9 @ 80 deg horizontal (~50.53 deg vertical): tan(40 deg) * tan(25.267 deg).
const FLAT_TAN_AREA: f32 = 0.396_05;
const D2R: f32 = core::f32::consts::PI / 180.0;

// A missing key includes older vrport.ini files. An explicit but invalid
// size opts out. Never use an arbitrary value as a texture dimension.
fn parse(text: &str) -> u32 {
    let entry = text
        .trim_start_matches('\u{feff}')
        .lines()
        .rev()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "xr_world_ui_atlas");
    let Some((_, value)) = entry else {
        return DEFAULT;
    };
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| SIZES.contains(n))
        .unwrap_or(STOCK)
}

fn parse_coverage_fix(text: &str) -> bool {
    let entry = text
        .trim_start_matches('\u{feff}')
        .lines()
        .rev()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "xr_world_ui_coverage_fix");
    let Some((_, value)) = entry else {
        return true;
    };
    value.trim().parse::<i32>().map_or(true, |n| n != 0)
}

// The game constructs the atlas at startup. Menu edits and file reloads
// only change the next launch, even if the builder runs again this session.
pub(super) struct Setting {
    pub(super) startup: u32,
    requested: AtomicU32,
    coverage_fix: AtomicBool,
}

impl Setting {
    fn new(startup: u32, coverage_fix: bool) -> Self {
        Self {
            startup,
            requested: AtomicU32::new(startup),
            coverage_fix: AtomicBool::new(coverage_fix),
        }
    }

    pub(super) fn pixels(&self) -> u32 {
        self.requested.load(Relaxed)
    }

    pub(super) fn coverage_fix(&self) -> bool {
        self.coverage_fix.load(Relaxed)
    }

    pub(super) fn index(&self) -> i32 {
        (self.pixels() / STOCK) as i32 - 1
    }

    pub(super) fn select(&self, index: i32) {
        if let Some(&size) = SIZES.get(index as usize) {
            self.requested.store(size, Relaxed);
        }
    }
}

// One mip, RGBA8 sRGB, four bytes per texel (verified in sub_14352EF80).
pub(super) fn mib(pixels: u32) -> i32 {
    (u64::from(pixels).pow(2) * 4 / (1024 * 1024)) as i32
}

/// Converts raw rectilinear VR screen-area coverage `[0, 1]` into flat-equivalent spherical coverage with gentle
/// foveal weighting (`K_fov * cos^4(theta)`), cancelling wide-FOV area dilution (including double-wide SBS aspect
/// in `engine_stereo`) and lens-edge `sec^3(theta)` stretch.
///
/// `(p00, p11, p20, p21)` are the actual perspective projection terms used by `UpdateCoverage` (`ndc_x = p00*rx + p20`,
/// `ndc_y = p11*ry + p21`), so `1/p00 = tan(h_fov/2)` and `1/p11 = tan(v_fov/2)` match the exact frustum that projected `rect`.
pub(super) fn adjust_coverage_proj(
    raw: f32,
    rect: [f32; 4],
    vp_w: f32,
    vp_h: f32,
    p00: f32,
    p11: f32,
    p20: f32,
    p21: f32,
) -> f32 {
    if !(raw > 0.0 && raw.is_finite())
        || !(vp_w > 1.0 && vp_h > 1.0)
        || !(p00 > 0.05 && p11 > 0.05 && p00.is_finite() && p11.is_finite())
        || !(p20.is_finite() && p21.is_finite())
    {
        return raw;
    }
    let tan_h = 1.0 / p00;
    let tan_v = 1.0 / p11;
    let k_fov = (tan_h * tan_v / FLAT_TAN_AREA).clamp(1.0, 12.0);
    if k_fov <= 1.01 {
        return raw;
    }
    let cx = ((rect[0] + rect[2]) * 0.5 / vp_w).clamp(0.0, 1.0) * 2.0 - 1.0;
    let cy = 1.0 - ((rect[1] + rect[3]) * 0.5 / vp_h).clamp(0.0, 1.0) * 2.0;
    let rx = (cx - p20) * tan_h;
    let ry = (cy - p21) * tan_v;
    let sec2 = 1.0 + rx * rx + ry * ry;
    let de_stretch = 1.0 / (sec2 * sec2);
    (raw * k_fov * de_stretch).clamp(0.0, 1.0)
}

/// Fallback when the live camera projection matrix cannot be read from `LayerTick.view`: derives `(p00, p11)` from
/// vertical FOV and viewport aspect (using `vp_w / vp_h` so double-wide SBS viewports are accounted for).
pub(super) fn adjust_coverage_fov(
    raw: f32,
    rect: [f32; 4],
    vp_w: f32,
    vp_h: f32,
    h_fov_deg: f32,
    v_fov_deg: f32,
) -> f32 {
    if !(v_fov_deg > 10.0 && v_fov_deg < 175.0 && vp_w > 1.0 && vp_h > 1.0) {
        return raw;
    }
    let tan_v = (v_fov_deg * 0.5 * D2R).tan();
    let tan_h_from_vp = tan_v * (vp_w / vp_h);
    let tan_h = if h_fov_deg > 10.0 && h_fov_deg < 175.0 {
        // Under double-wide SBS (`vp_w/vp_h` ~ 2x single-eye), `vp_w/vp_h` captures the actual camera frustum width.
        tan_h_from_vp.max((h_fov_deg * 0.5 * D2R).tan())
    } else {
        tan_h_from_vp
    };
    if !(tan_h > 0.05 && tan_v > 0.05 && tan_h.is_finite() && tan_v.is_finite()) {
        return raw;
    }
    adjust_coverage_proj(raw, rect, vp_w, vp_h, 1.0 / tan_h, 1.0 / tan_v, 0.0, 0.0)
}

// The atlas functions are generic. Restrict scaling to this thread, exact
// object and synchronous builder invocation. Do not retain game pointers.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Scope {
    Outside,
    Creating(usize),
    Packing(usize, u32),
}

thread_local! {
    static SCOPE: Cell<Scope> = const { Cell::new(Scope::Outside) };
}

fn building<T>(atlas: Option<usize>, run: impl FnOnce() -> T) -> T {
    let outer = SCOPE.replace(atlas.map_or(Scope::Outside, Scope::Creating));
    let result = run();
    SCOPE.set(outer);
    result
}

// Check the logical 1, 2, ... 64 slot table before changing either input.
// The first tier owns a dedicated 2048 texture and bypasses this packer.
fn shared_atlas(manager: usize) -> Option<usize> {
    if manager == 0
        || read::<u32>(manager + 0x0C)? != 7
        || read::<u32>(manager + 0x1C)? != 0
        || read::<Size>(manager + 0x4C)? != [1920., 1080.]
    {
        return None;
    }
    let tiers = read::<usize>(manager)?;
    if tiers == 0 {
        return None;
    }
    for i in 0..7 {
        let entry = tiers + i * 24;
        if read::<u32>(entry)? != 1 << i || read::<Size>(entry + 4)? != [(STOCK >> i) as f32; 2] {
            return None;
        }
    }
    read::<usize>(manager + 0x20).filter(|&p| p != 0)
}

// Only accept the first matching creation. Keep the scope inactive inside
// the initializer, so any calls it makes see the original arguments.
fn initialize(
    atlas: usize,
    size: *const Size,
    texture: u8,
    padding: f32,
    pixels: u32,
    run: impl FnOnce(*const Size),
) -> bool {
    let scope = SCOPE.get();
    if matches!(scope, Scope::Creating(a) | Scope::Packing(a, _) if a == atlas) {
        SCOPE.set(Scope::Outside);
        if scope == Scope::Creating(atlas)
            && texture == 1
            && padding == 0.
            && read::<Size>(size as usize) == Some([STOCK as f32; 2])
        {
            run(&[pixels as f32; 2]);
            SCOPE.set(Scope::Packing(atlas, pixels / STOCK));
            return true;
        }
    }
    run(size);
    false
}

fn packed_size(atlas: usize, size: *const Size) -> Option<Size> {
    let Scope::Packing(active, scale) = SCOPE.get() else {
        return None;
    };
    if active != atlas {
        return None;
    }
    Some(read::<Size>(size as usize)?.map(|v| v * scale as f32))
}

#[cfg(feature = "rust-build")]
pub(super) use hooks::{install, reload, setting};

#[cfg(feature = "rust-build")]
mod hooks {
    use super::*;
    use core::ffi::c_void;
    use cvr_engine::code::image_base;
    use cvr_engine::hooks::{install_chain, Detour};
    use cvr_host::{log, paths};
    use std::io::ErrorKind;
    use std::sync::OnceLock;

    // 2.51 shared atlas builder & rect packer RVAs.
    const BUILD: usize = 0xD3D0F0;
    const CREATE: usize = 0x3929630;
    const PACK: usize = 0x39297C0;

    // 2.51 coverage update RVAs (all three wrapper classes).
    // - 0x1A2ED70: worlduiWorldLayerWidget (device/computer screens), rect +0x50, cov +0x68
    // - 0x1A3C1F0: worlduiStreetSignWidgetComponentWrapper & worlduiAdvertisementWidgetComponentWrapper, rect +0x40, cov +0x58
    // - 0x1A50260: worlduiAdvertisementWidgetNodeInstanceWrapper, rect +0x40, cov +0x58
    const COV_DEVICE: usize = 0x1A2ED70;
    const COV_SIGN_AD_COMP: usize = 0x1A3C1F0;
    const COV_AD_NODE: usize = 0x1A50260;

    type Build = unsafe extern "C" fn(usize);
    type Create = unsafe extern "C" fn(usize, *const Size, u8, f32);
    type Pack = unsafe extern "C" fn(usize, u64, *const Size) -> *mut c_void;
    type UpdateCov = unsafe extern "C" fn(usize, usize);

    static mut ORIGINAL_BUILD: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_CREATE: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_PACK: *mut c_void = core::ptr::null_mut();

    static mut ORIGINAL_COV_DEVICE: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_COV_SIGN_AD_COMP: *mut c_void = core::ptr::null_mut();
    static mut ORIGINAL_COV_AD_NODE: *mut c_void = core::ptr::null_mut();

    static LOGGED_COV_FIX: AtomicBool = AtomicBool::new(false);

    fn read_config() -> (u32, bool) {
        let path = paths::file(paths::Folder::Config, "vrport.ini");
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                (parse(&text), parse_coverage_fix(&text))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (DEFAULT, true),
            Err(_) => {
                log!("[world-ui] cannot read vrport.ini, keeping 2048\n");
                (STOCK, true)
            }
        }
    }

    pub(crate) fn setting() -> &'static Setting {
        static SETTING: OnceLock<Setting> = OnceLock::new();
        SETTING.get_or_init(|| {
            let (pixels, cov_fix) = read_config();
            Setting::new(pixels, cov_fix)
        })
    }

    pub(crate) fn reload() {
        let (pixels, cov_fix) = read_config();
        let s = setting();
        s.requested.store(pixels, Relaxed);
        s.coverage_fix.store(cov_fix, Relaxed);
    }

    unsafe extern "C" fn build(manager: usize) {
        // SAFETY: the boot chain installs all three trampolines before enabling any.
        let original = unsafe { core::mem::transmute::<*mut c_void, Build>(ORIGINAL_BUILD) };
        let atlas = shared_atlas(manager);
        if atlas.is_none() {
            log!("[world-ui] unexpected manager layout, keeping the native atlas\n");
        }
        // SAFETY: forward the engine's manager unchanged.
        building(atlas, || unsafe { original(manager) });
    }

    unsafe extern "C" fn create(atlas: usize, size: *const Size, texture: u8, padding: f32) {
        // SAFETY: the guarded 2.51 texture packer initializer.
        let original = unsafe { core::mem::transmute::<*mut c_void, Create>(ORIGINAL_CREATE) };
        let pixels = setting().startup;
        let changed = initialize(atlas, size, texture, padding, pixels, |dimensions| {
            // SAFETY: the initializer copies the two dimensions during this call.
            unsafe { original(atlas, dimensions, texture, padding) }
        });
        if changed {
            log!(
                "[world-ui] shared atlas {} x {}, dedicated target unchanged\n",
                pixels,
                pixels
            );
        }
    }

    unsafe extern "C" fn pack(atlas: usize, id: u64, size: *const Size) -> *mut c_void {
        // SAFETY: the guarded 2.51 rectangle packer.
        let original = unsafe { core::mem::transmute::<*mut c_void, Pack>(ORIGINAL_PACK) };
        // The packer consumes a copy. The builder keeps the logical dimensions
        // for the coverage thresholds, even when the physical texture is larger.
        let physical = packed_size(atlas, size);
        let dimensions = physical.as_ref().map_or(size, core::ptr::from_ref);
        // SAFETY: both pairs remain live for the duration of this call.
        unsafe { original(atlas, id, dimensions) }
    }

    // 2.51 UI projection view & gameCameraSystem vtable RVAs (verified in world_markers.rs & IDA).
    const UI_VIEW_VTABLE: usize = 0x46D82F8;
    const CAMERA_SYS_VTABLE: usize = 0x47FCB18;

    #[inline(always)]
    unsafe fn read_view_projection(ctx: usize) -> Option<[f32; 4]> {
        let base = image_base();
        if base == 0 {
            return None;
        }
        // SAFETY: `original(wrapper, ctx)` just dereferenced `view = *(ctx + 8)` and `system = *(view + 8)`.
        let view = unsafe { *((ctx + 0x08) as *const usize) };
        if view == 0 || unsafe { *(view as *const usize) } != base + UI_VIEW_VTABLE {
            return None;
        }
        let system = unsafe { *((view + 0x08) as *const usize) };
        if system == 0 || unsafe { *(system as *const usize) } != base + CAMERA_SYS_VTABLE {
            return None;
        }
        let proj = system + 0x60 + 0x190;
        let p00 = unsafe { *(proj as *const f32) };
        let p11 = unsafe { *((proj + 20) as *const f32) };
        let p20 = unsafe { *((proj + 32) as *const f32) };
        let p21 = unsafe { *((proj + 36) as *const f32) };
        let p23 = unsafe { *((proj + 44) as *const f32) };
        let p33 = unsafe { *((proj + 60) as *const f32) };
        if !(p00 > 0.05 && p11 > 0.05 && p00.is_finite() && p11.is_finite())
            || !(p20.is_finite() && p21.is_finite())
            || (p23 - 1.0).abs() > 1e-4
            || p33 != 0.0
        {
            return None;
        }
        let narrow = crate::engine_stereo::ui_view_narrowing(view as *const c_void);
        Some([p00 * narrow, p11, p20 * narrow, p21])
    }

    #[inline(always)]
    unsafe fn run_coverage_fix(
        original: UpdateCov,
        wrapper: usize,
        ctx: usize,
        rect_off: usize,
        cov_off: usize,
        kind: &str,
    ) {
        if !setting().coverage_fix() || wrapper == 0 || ctx == 0 {
            // SAFETY: forwarding directly to the engine's UpdateCoverage.
            unsafe { original(wrapper, ctx) };
            return;
        }
        // SAFETY: wrapper + cov_off is the verified float field written by original when its WeakHandle locks.
        // Using a NaN sentinel guarantees we never double-scale a stale coverage value if the WeakHandle expired.
        let cov_ptr = (wrapper + cov_off) as *mut f32;
        let prev = unsafe { *cov_ptr };
        unsafe { *cov_ptr = f32::NAN };
        unsafe { original(wrapper, ctx) };
        let raw = unsafe { *cov_ptr };
        if raw.is_nan() {
            unsafe { *cov_ptr = prev };
            return;
        }
        if !(raw > 0.0 && raw.is_finite()) {
            return;
        }
        // SAFETY: ctx + 0x10/+0x14 are viewport_w/h (f32) and wrapper + rect_off is the 4-float clamped screen rect.
        let vp_w = unsafe { *((ctx + 0x10) as *const f32) };
        let vp_h = unsafe { *((ctx + 0x14) as *const f32) };
        let rect = unsafe { *((wrapper + rect_off) as *const [f32; 4]) };
        let proj = unsafe { read_view_projection(ctx) };
        let fixed = if let Some([p00, p11, p20, p21]) = proj {
            adjust_coverage_proj(raw, rect, vp_w, vp_h, p00, p11, p20, p21)
        } else {
            let v_fov = f32::from_bits(crate::vrcore_exports::g_normalFovOverrideValue.load(Relaxed));
            let h_fov = f32::from_bits(crate::vrcore_exports::g_engineHorizontalFovDeg.load(Relaxed));
            adjust_coverage_fov(raw, rect, vp_w, vp_h, h_fov, v_fov)
        };
        unsafe { *cov_ptr = fixed };
        if (fixed - raw).abs() > 1e-5 && !LOGGED_COV_FIX.swap(true, Relaxed) {
            if let Some([p00, p11, p20, p21]) = proj {
                let h_deg = 2.0 * (1.0 / p00).atan() / D2R;
                let v_deg = 2.0 * (1.0 / p11).atan() / D2R;
                let k = (1.0 / (p00 * p11) / FLAT_TAN_AREA).clamp(1.0, 12.0);
                log!(
                    "[world-ui] VR coverage fix active ({}): vp={}x{} proj=({:.3},{:.3} off {:.2},{:.2}) cam_fov=({:.1}H x {:.1}V) k={:.2}x sample {:.4} -> {:.4}\n",
                    kind,
                    vp_w as i32,
                    vp_h as i32,
                    p00,
                    p11,
                    p20,
                    p21,
                    h_deg,
                    v_deg,
                    k,
                    raw,
                    fixed
                );
            } else {
                let v_fov = f32::from_bits(crate::vrcore_exports::g_normalFovOverrideValue.load(Relaxed));
                let h_fov = f32::from_bits(crate::vrcore_exports::g_engineHorizontalFovDeg.load(Relaxed));
                log!(
                    "[world-ui] VR coverage fix active ({} fallback): vp={}x{} fov=({:.1}H x {:.1}V) sample {:.4} -> {:.4}\n",
                    kind,
                    vp_w as i32,
                    vp_h as i32,
                    h_fov,
                    v_fov,
                    raw,
                    fixed
                );
            }
        }
    }

    unsafe extern "C" fn cov_device(wrapper: usize, ctx: usize) {
        // SAFETY: initialized before hook enable.
        let original = unsafe { core::mem::transmute::<*mut c_void, UpdateCov>(ORIGINAL_COV_DEVICE) };
        unsafe { run_coverage_fix(original, wrapper, ctx, 0x50, 0x68, "device") };
    }

    unsafe extern "C" fn cov_sign_ad_comp(wrapper: usize, ctx: usize) {
        // SAFETY: initialized before hook enable.
        let original = unsafe { core::mem::transmute::<*mut c_void, UpdateCov>(ORIGINAL_COV_SIGN_AD_COMP) };
        unsafe { run_coverage_fix(original, wrapper, ctx, 0x40, 0x58, "sign/ad-comp") };
    }

    unsafe extern "C" fn cov_ad_node(wrapper: usize, ctx: usize) {
        // SAFETY: initialized before hook enable.
        let original = unsafe { core::mem::transmute::<*mut c_void, UpdateCov>(ORIGINAL_COV_AD_NODE) };
        unsafe { run_coverage_fix(original, wrapper, ctx, 0x40, 0x58, "ad-node") };
    }

    fn install_atlas(base: usize) -> bool {
        if setting().startup == STOCK {
            return true;
        }
        // Verify both direct calls in the builder as well as the three entries.
        if read::<[u8; 5]>(base + 0xD3D145) != Some([0xE8, 0xE6, 0xC4, 0xBE, 0x02])
            || read::<[u8; 5]>(base + 0xD3D3FE) != Some([0xE8, 0xBD, 0xC3, 0xBE, 0x02])
        {
            log!("[world-ui] unexpected atlas builder, leaving atlas at native 2048\n");
            return false;
        }
        let chain = [
            Detour {
                name: "WorldUiAtlasCreate",
                target: CREATE,
                absolute: false,
                detour: create as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_CREATE),
                expect: Some("48 89 5C 24 08 48 89 74 24 10 48 89 7C 24 18 4C"),
            },
            Detour {
                name: "WorldUiAtlasPack",
                target: PACK,
                absolute: false,
                detour: pack as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_PACK),
                expect: Some("48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 48"),
            },
            Detour {
                name: "WorldUiAtlasBuild",
                target: BUILD,
                absolute: false,
                detour: build as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_BUILD),
                expect: Some("48 8B C4 48 89 48 08 55 53 56 41 56 41 57 48 8D"),
            },
        ];
        // SAFETY: boot only, 2.51 build and entry guards, static trampoline slots.
        unsafe { install_chain("world-ui-atlas", &chain) }.is_ok()
    }

    fn install_coverage() -> bool {
        let chain = [
            Detour {
                name: "WorldUiCovDevice",
                target: COV_DEVICE,
                absolute: false,
                detour: cov_device as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_COV_DEVICE),
                expect: Some("48 89 5C 24 10 57 48 83 EC 50 48 8B 41 10 0F 57"),
            },
            Detour {
                name: "WorldUiCovSignAdComp",
                target: COV_SIGN_AD_COMP,
                absolute: false,
                detour: cov_sign_ad_comp as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_COV_SIGN_AD_COMP),
                expect: Some("48 89 5C 24 10 57 48 83 EC 40 48 8B 41 18 0F 57"),
            },
            Detour {
                name: "WorldUiCovAdNode",
                target: COV_AD_NODE,
                absolute: false,
                detour: cov_ad_node as *const c_void,
                original: core::ptr::addr_of_mut!(ORIGINAL_COV_AD_NODE),
                expect: Some("48 89 5C 24 10 57 48 83 EC 40 48 8B 41 18 0F 57"),
            },
        ];
        // SAFETY: boot only, 2.51 build and prologue guards, lock-free detours.
        let ok = unsafe { install_chain("world-ui-coverage", &chain) }.is_ok();
        if ok {
            log!(
                "[world-ui] coverage hooks installed (xr_world_ui_coverage_fix={})\n",
                i32::from(setting().coverage_fix())
            );
        }
        ok
    }

    pub(crate) extern "C" fn install() -> bool {
        if !cvr_engine::game_build::supported() {
            return false;
        }
        let base = image_base();
        if base == 0 {
            return false;
        }
        let cov_ok = install_coverage();
        let atlas_ok = install_atlas(base);
        cov_ok || atlas_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), 4096);
        assert_eq!(parse("xr_menu_fov=65\n# xr_world_ui_atlas=8192"), 4096);
        assert_eq!(parse("\u{feff}xr_world_ui_atlas = 6144\r\n"), 6144);
        assert_eq!(
            parse("xr_world_ui_atlas=8192\nxr_world_ui_atlas=2048"),
            STOCK
        );
        for bad in ["", "0", "8193", "-1", "2.5", "16384"] {
            assert_eq!(parse(&format!("xr_world_ui_atlas={bad}")), STOCK);
        }
        assert!(parse_coverage_fix(""));
        assert!(parse_coverage_fix("xr_world_ui_coverage_fix=1\n"));
        assert!(!parse_coverage_fix("xr_world_ui_coverage_fix=0\n"));
        assert!(parse_coverage_fix("xr_world_ui_coverage_fix=0\nxr_world_ui_coverage_fix=1"));
        assert!(!parse_coverage_fix("xr_world_ui_coverage_fix=1\nxr_world_ui_coverage_fix=0"));
    }

    #[test]
    fn menu_changes_only_the_next_launch() {
        let setting = Setting::new(DEFAULT, true);
        assert!(setting.coverage_fix());
        assert_eq!(setting.index(), 1);
        for (index, size, memory) in [(0, 2048, 16), (1, 4096, 64), (2, 6144, 144), (3, 8192, 256)]
        {
            setting.select(index);
            assert_eq!(setting.index(), index);
            assert_eq!(setting.pixels(), size);
            assert_eq!(mib(size), memory);
            assert_eq!(setting.startup, DEFAULT);
            assert_eq!(parse(&format!("xr_world_ui_atlas={size}\n")), size);
        }
        setting.select(4);
        setting.select(-1);
        assert_eq!(setting.pixels(), 8192);
    }

    #[test]
    fn coverage_normalization_restores_center_and_cancels_edge_popping() {
        let (w, h) = (2648.0, 2864.0);
        // Flat 16:9 @ 80H x 50.53V -> untouched.
        let center_16x9 = [1920.0 * 0.45, 1080.0 * 0.45, 1920.0 * 0.55, 1080.0 * 0.55];
        let flat = adjust_coverage_fov(0.01, center_16x9, 1920.0, 1080.0, 80.0, 50.53);
        assert!((flat - 0.01).abs() < 1e-4, "flat got {flat}");

        // Quest 3 single-eye ~104H x 96V: frustum area is ~3.59x flat -> center gets ~3.59x boost.
        let center_rect = [w * 0.45, h * 0.45, w * 0.55, h * 0.55];
        let q3_center = adjust_coverage_fov(0.0015, center_rect, w, h, 104.0, 96.0);
        assert!(q3_center > 0.0050 && q3_center < 0.0058, "got {q3_center}");

        // Same sign moved to lens edge (~45 deg off-axis, cx = 0.8): rectilinear projection inflates
        // raw area ~2.93x -> raw_edge = 0.0015 * 2.93 = 0.0044. After cos^4(theta) de-stretching,
        // peripheral sign MUST NOT exceed center coverage (eliminating edge popping & slot stealing).
        let edge_rect = [w * 0.85, h * 0.45, w * 0.95, h * 0.55];
        let q3_edge = adjust_coverage_fov(0.0015 * 2.93, edge_rect, w, h, 104.0, 96.0);
        assert!(
            q3_edge < q3_center && q3_edge > 0.0030,
            "edge={q3_edge} should stay below center={q3_center} without collapsing"
        );

        // Engine-stereo double-wide SBS (5296x2864, p00=0.4514 -> 131.4H, p11=0.8347 -> 100.3V):
        // Frustum area is 6.70x flat 16:9. Center gets 6.70x; off-screen SBS wing (60 deg, cx=0.78)
        // stays well below center even with 8x sec^3 rectilinear inflation.
        let (sw, sh) = (5296.0, 2864.0);
        let sbs_center_rect = [sw * 0.45, sh * 0.45, sw * 0.55, sh * 0.55];
        let sbs_center = adjust_coverage_proj(0.001, sbs_center_rect, sw, sh, 0.4514, 0.8347, 0.0, 0.0);
        assert!(sbs_center > 0.0064 && sbs_center < 0.0070, "sbs_center={sbs_center}");
        let sbs_wing_rect = [sw * 0.84, sh * 0.45, sw * 0.94, sh * 0.55]; // cx = 0.78 -> rx = 1.73 (60 deg)
        let sbs_wing = adjust_coverage_proj(0.001 * 8.0, sbs_wing_rect, sw, sh, 0.4514, 0.8347, 0.0, 0.0);
        assert!(
            sbs_wing < sbs_center * 0.6,
            "off-screen SBS wing {sbs_wing} must stay well below center {sbs_center}"
        );

        // Clamping & invalid inputs.
        assert_eq!(adjust_coverage_fov(0.5, center_rect, w, h, 120.0, 110.0), 1.0);
        assert_eq!(adjust_coverage_fov(0.0, center_rect, w, h, 104.0, 96.0), 0.0);
        assert_eq!(adjust_coverage_fov(0.02, center_rect, w, h, 0.0, 0.0), 0.02);
        assert_eq!(adjust_coverage_proj(0.02, center_rect, w, h, 0.0, 0.8, 0.0, 0.0), 0.02);
    }

    #[test]
    fn manager_layout() {
        let tiers: [[u32; 6]; 7] = core::array::from_fn(|i| {
            let side = ((STOCK >> i) as f32).to_bits();
            [1 << i, side, side, 0, 0, 0]
        });
        let mut manager = [0u32; 0x90 / 4];
        let ptr = tiers.as_ptr() as usize;
        manager[0] = ptr as u32;
        manager[1] = (ptr >> 32) as u32;
        manager[3] = 7;
        manager[8] = 42;
        manager[19] = 1920f32.to_bits();
        manager[20] = 1080f32.to_bits();
        assert_eq!(shared_atlas(manager.as_ptr() as usize), Some(42));
        for (index, bad) in [(3, 6), (7, 1), (8, 0), (19, 0)] {
            let mut changed = manager;
            changed[index] = bad;
            assert_eq!(shared_atlas(changed.as_ptr() as usize), None);
        }
    }

    #[test]
    fn unexpected_initialization_disables_scaling() {
        for (size, texture, padding) in [
            ([2048., 1024.], 1, 0.),
            ([2048.; 2], 0, 0.),
            ([2048.; 2], 1, 1.),
        ] {
            building(Some(42), || {
                assert!(!initialize(42, &size, texture, padding, DEFAULT, |p| {
                    assert_eq!(p, &size as *const Size)
                }));
                assert_eq!(packed_size(42, &[32.; 2]), None);
                assert_eq!(SCOPE.get(), Scope::Outside);
            });
        }
    }

    #[test]
    fn preserves_every_shared_slot_and_ignores_other_builds() {
        for scale in [2, 3, 4] {
            building(Some(42), || {
                let size = [32.; 2];
                assert_eq!(packed_size(42, &size), None);
                let native = [STOCK as f32; 2];
                assert!(!initialize(
                    43,
                    &native,
                    1,
                    0.,
                    STOCK * scale,
                    |p| assert_eq!(p, &native as *const Size)
                ));
                assert!(initialize(42, &native, 1, 0., STOCK * scale, |p| {
                    assert_eq!(read::<Size>(p as usize), Some([(STOCK * scale) as f32; 2]));
                    assert_eq!(packed_size(42, &size), None);
                }));
                assert_eq!(packed_size(43, &size), None);
                building(None, || assert_eq!(packed_size(42, &size), None));
                std::thread::spawn(|| assert_eq!(packed_size(42, &[32.; 2]), None))
                    .join()
                    .unwrap();
                let mut count = 0;
                for tier in 1..=6 {
                    let logical = [(STOCK >> tier) as f32; 2];
                    for _ in 0..(1 << tier) {
                        let physical = packed_size(42, &logical).unwrap();
                        assert_eq!(physical, [(STOCK * scale >> tier) as f32; 2]);
                        assert_eq!(
                            physical[0] / (STOCK * scale) as f32,
                            logical[0] / STOCK as f32
                        );
                        count += 1;
                    }
                }
                assert_eq!(count, 126);
            });
            assert_eq!(SCOPE.get(), Scope::Outside);
        }
    }
}
