//! INK & DYNAMIC-TEXTURE VRAM GUARD (2.51):
//!
//! At ultra-wide stereo window sizes (e.g. 7344x3968 or 10768x5816), three engine paths blow past a 16 GB GPU's
//! WDDM budget when opening/closing fullscreen menus such as the 3D World Map:
//!
//! 1. `DynamicTexture::ScaleToViewport` (RVA `0x629CD0`, called only from `sub_140BB8610` for `scaleToViewport=1`
//!    UI textures like `world_map_texture.dtex`): scales to `7054x3968` / `10340x5816` (`107-229 MiB` plus a
//!    `1.5-3.5 GB` deferred RTT FrameGraph). Clamping its viewport input to `2560x1440` keeps 16:9 UI RTTs crisp
//!    without ever allocating the oversized transient texture.
//! 2. `inkOffscreenPool::Resize` (RVA `0xA60770`): raises its power-of-two cap from `4096` to `8192` whenever
//!    `height > 2160`, creating `3x 8192x4096` (`384 MiB`) or `3x 8192x8192` (`768 MiB` per pool) offscreen
//!    composite render targets. Clamping its input to `4096x2160` preserves CDPR's exact 4K pool layout
//!    (`4096x4096` / `2048x2048` / `1024x1024`) and never allocates `8192`-wide textures.
//! 3. `inkSystem::ProcessOffscreenPoolMaintenance` (RVA `0xD2AEE0`, called each `inkSystem::Update`): owns the
//!    engine's built-in refcounted pool purge flags (`inkSystem+0x649`, `+0x64A`) that invoke `DynamicTexture::ReleaseGpu`
//!    (`vtable+0x168` = `sub_140629800`) under each pool's spinlock. Triggering both flags shortly after exiting
//!    menu mode frees menu offscreen composite textures back to D3D12/VRAM instead of leaking them for the session.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

use cvr_engine::code;
use cvr_host::log;

extern "C" {
    fn GetMenuMode() -> i32;
}

#[allow(non_snake_case)]
extern "system" {
    fn MH_CreateHook(target: *mut c_void, detour: *mut c_void, original: *mut *mut c_void) -> i32;
    fn MH_EnableHook(target: *mut c_void) -> i32;
    fn MH_DisableHook(target: *mut c_void) -> i32;
    fn MH_RemoveHook(target: *mut c_void) -> i32;
}

/// DynamicTexture::ScaleToViewport(dtex, vp_w, vp_h) (2.51 `sub_140629CD0`).
const DYNTEX_SCALE_TO_VP_RVA: usize = 0x629CD0;
const DYNTEX_SCALE_TO_VP_BYTES: &[u8] =
    b"\x40\x55\x48\x83\xec\x30\x80\x79\x48\x00\x48\x8b\xe9\x0f\x84\x68";

/// inkOffscreenPool::Resize(pool_pair, float size[2]) (2.51 `sub_140A60770`).
const INK_POOL_RESIZE_RVA: usize = 0xA60770;
const INK_POOL_RESIZE_BYTES: &[u8] =
    b"\x40\x53\x48\x83\xec\x20\xf3\x0f\x10\x0a\x48\x8b\xd9\x0f\x2e\x89";

/// inkSystem::ProcessOffscreenPoolMaintenance(ink_sys, a2) (2.51 `sub_140D2AEE0`).
const INK_POOL_MAINT_RVA: usize = 0xD2AEE0;
const INK_POOL_MAINT_BYTES: &[u8] =
    b"\x48\x89\x5c\x24\x18\x48\x89\x74\x24\x20\x57\x41\x56\x41\x57\x48";

/// Maximum viewport size fed into `DynamicTexture::ScaleToViewport` (matches the 2560x1440 3D map RTT clamp).
const MAX_DYNTEX_VP_W: i32 = 2560;
const MAX_DYNTEX_VP_H: i32 = 1440;

/// Maximum dimensions fed into `inkOffscreenPool::Resize` (keeps `v4 = 4096.0` instead of `8192.0`,
/// giving CDPR's 4K pool layout: `4096x4096` / `2048x2048` / `1024x1024` for high-res VR).
const MAX_POOL_W: f32 = 4096.0;
const MAX_POOL_H: f32 = 2160.0;

/// Ink ticks after menu exit before purging menu offscreen render-target GPU allocations.
const MENU_EXIT_PURGE_TICKS: u32 = 12;

/// `inkSystem` field offsets verified in `sub_140D2AEE0` (2.51).
const INK_SYS_OFFSCREEN_POOL: usize = 0x350; // +848: pointer to pool pair
const INK_POOL_CACHED_W: usize = 0xA0; // +160: f32
const INK_POOL_CACHED_H: usize = 0xA4; // +164: f32
const INK_SYS_REBUILD_COUNTDOWN: usize = 0x640; // +1600: i32
const INK_SYS_REBUILD_PENDING: usize = 0x644; // +1604: i32
const INK_SYS_PURGE_POOL0: usize = 0x649; // +1609: u8
const INK_SYS_PURGE_POOL1: usize = 0x64A; // +1610: u8

static ORIG_DYNTEX_SCALE: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static ORIG_POOL_RESIZE: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
static ORIG_POOL_MAINT: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());

static LOGGED_DYNTEX_CLAMP: AtomicBool = AtomicBool::new(false);
static LOGGED_POOL_CLAMP: AtomicBool = AtomicBool::new(false);
static POOL_CATCHUP_DONE: AtomicBool = AtomicBool::new(false);
static WAS_MENU_OPEN: AtomicBool = AtomicBool::new(false);
static PURGE_COUNTDOWN: AtomicU32 = AtomicU32::new(0);
static PURGE_LOG_COUNT: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn detour_dyntex_scale_to_vp(dtex: usize, vp_w: i32, vp_h: i32) {
    let (cw, ch) = if vp_w > MAX_DYNTEX_VP_W || vp_h > MAX_DYNTEX_VP_H {
        let nw = vp_w.min(MAX_DYNTEX_VP_W);
        let nh = vp_h.min(MAX_DYNTEX_VP_H);
        if !LOGGED_DYNTEX_CLAMP.swap(true, Ordering::AcqRel) {
            log!(
                "[ink-vram] clamped DynamicTexture::ScaleToViewport {}x{} -> {}x{}\n",
                vp_w,
                vp_h,
                nw,
                nh
            );
        }
        (nw, nh)
    } else {
        (vp_w, vp_h)
    };
    let orig = ORIG_DYNTEX_SCALE.load(Ordering::Acquire);
    if !orig.is_null() {
        // SAFETY: MinHook trampoline for `sub_140629CD0`.
        unsafe {
            let f: unsafe extern "C" fn(usize, i32, i32) = core::mem::transmute(orig);
            f(dtex, cw, ch);
        }
    }
}

unsafe extern "C" fn detour_ink_pool_resize(pool_pair: usize, size: *const [f32; 2]) -> i64 {
    let capped;
    let pass = if !size.is_null() {
        // SAFETY: engine passes a valid `float[2]` pointer.
        let [w, h] = unsafe { *size };
        if w > MAX_POOL_W || h > MAX_POOL_H {
            capped = [w.min(MAX_POOL_W), h.min(MAX_POOL_H)];
            if !LOGGED_POOL_CLAMP.swap(true, Ordering::AcqRel) {
                log!(
                    "[ink-vram] clamped ink offscreen RT pool {:.0}x{:.0} -> {:.0}x{:.0}\n",
                    w,
                    h,
                    capped[0],
                    capped[1]
                );
            }
            capped.as_ptr().cast::<[f32; 2]>()
        } else {
            size
        }
    } else {
        size
    };
    let orig = ORIG_POOL_RESIZE.load(Ordering::Acquire);
    if !orig.is_null() {
        // SAFETY: MinHook trampoline for `sub_140A60770`.
        unsafe {
            let f: unsafe extern "C" fn(usize, *const [f32; 2]) -> i64 = core::mem::transmute(orig);
            f(pool_pair, pass)
        }
    } else {
        0
    }
}

unsafe extern "C" fn detour_ink_pool_maint(ink_sys: usize, a2: usize) -> i64 {
    if ink_sys != 0 {
        // Safety net if `sub_140A60770` already ran before our Boot hook installed: trigger the
        // engine's own `sub_140D2AEE0` rebuild path once so any pre-built 8192 pool is rebuilt capped.
        if !POOL_CATCHUP_DONE.load(Ordering::Acquire) {
            if let Some(pool_pair) = code::read::<usize>(ink_sys + INK_SYS_OFFSCREEN_POOL) {
                if pool_pair != 0 {
                    let cw = code::read::<f32>(pool_pair + INK_POOL_CACHED_W).unwrap_or(0.0);
                    let ch = code::read::<f32>(pool_pair + INK_POOL_CACHED_H).unwrap_or(0.0);
                    if cw > MAX_POOL_W || ch > MAX_POOL_H {
                        let _ = code::write(ink_sys + INK_SYS_REBUILD_COUNTDOWN, 0i32);
                        let _ = code::write(ink_sys + INK_SYS_REBUILD_PENDING, 1i32);
                        log!(
                            "[ink-vram] triggering catch-up offscreen pool rebuild ({:.0}x{:.0} -> <={:.0}x{:.0})\n",
                            cw,
                            ch,
                            MAX_POOL_W,
                            MAX_POOL_H
                        );
                    }
                    POOL_CATCHUP_DONE.store(true, Ordering::Release);
                }
            }
        }

        // Purge ink offscreen composite GPU textures shortly after leaving a fullscreen menu (or embedded VR map)
        // so large menu render targets are returned to VRAM immediately instead of persisting for the session.
        let menu_open = unsafe { GetMenuMode() } != 0 || crate::frame_graph::vr_map_rtt_clamp_active();
        let prev = WAS_MENU_OPEN.swap(menu_open, Ordering::AcqRel);
        if menu_open {
            PURGE_COUNTDOWN.store(0, Ordering::Relaxed);
        } else if prev {
            PURGE_COUNTDOWN.store(MENU_EXIT_PURGE_TICKS, Ordering::Relaxed);
        } else {
            let rem = PURGE_COUNTDOWN.load(Ordering::Relaxed);
            if rem > 1 {
                PURGE_COUNTDOWN.store(rem - 1, Ordering::Relaxed);
            } else if rem == 1 {
                PURGE_COUNTDOWN.store(0, Ordering::Relaxed);
                let _ = code::write(ink_sys + INK_SYS_PURGE_POOL0, 1u8);
                let _ = code::write(ink_sys + INK_SYS_PURGE_POOL1, 1u8);
                let n = PURGE_LOG_COUNT.fetch_add(1, Ordering::Relaxed);
                if n < 5 {
                    log!("[ink-vram] purged ink offscreen RT pools after menu exit (#{})\n", n + 1);
                }
            }
        }
    }
    let orig = ORIG_POOL_MAINT.load(Ordering::Acquire);
    if !orig.is_null() {
        // SAFETY: MinHook trampoline for `sub_140D2AEE0`.
        unsafe {
            let f: unsafe extern "C" fn(usize, usize) -> i64 = core::mem::transmute(orig);
            f(ink_sys, a2)
        }
    } else {
        0
    }
}

struct Site {
    name: &'static str,
    rva: usize,
    bytes: &'static [u8],
    detour: usize,
    orig: &'static AtomicPtr<c_void>,
}

/// Install the ink/DynamicTexture VRAM guard hooks (Boot stage, order 84).
#[no_mangle]
pub extern "C" fn cvr_ink_vram_install() -> bool {
    let base = code::image_base();
    if base == 0 {
        return false;
    }
    let sites = [
        Site {
            name: "DynamicTexture::ScaleToViewport",
            rva: DYNTEX_SCALE_TO_VP_RVA,
            bytes: DYNTEX_SCALE_TO_VP_BYTES,
            detour: detour_dyntex_scale_to_vp as *const () as usize,
            orig: &ORIG_DYNTEX_SCALE,
        },
        Site {
            name: "inkOffscreenPool::Resize",
            rva: INK_POOL_RESIZE_RVA,
            bytes: INK_POOL_RESIZE_BYTES,
            detour: detour_ink_pool_resize as *const () as usize,
            orig: &ORIG_POOL_RESIZE,
        },
        Site {
            name: "inkSystem::ProcessOffscreenPoolMaintenance",
            rva: INK_POOL_MAINT_RVA,
            bytes: INK_POOL_MAINT_BYTES,
            detour: detour_ink_pool_maint as *const () as usize,
            orig: &ORIG_POOL_MAINT,
        },
    ];
    let mut installed = 0usize;
    for s in &sites {
        // SAFETY: reading prologue bytes inside Cyberpunk2077.exe.
        let code_slice =
            unsafe { core::slice::from_raw_parts((base + s.rva) as *const u8, s.bytes.len()) };
        let matches = code_slice == s.bytes
            || (code_slice[0] == 0xE9 && code_slice[5..] == s.bytes[5..]);
        if !matches {
            log!(
                "[ink-vram] signature mismatch at {} (RVA {:X}); skipping\n",
                s.name,
                s.rva
            );
            continue;
        }
        let target = (base + s.rva) as *mut c_void;
        // SAFETY: validated engine function prologue; MinHook creates & enables detour.
        let created = unsafe { MH_CreateHook(target, s.detour as *mut c_void, s.orig.as_ptr()) };
        if created != 0 {
            log!("[ink-vram] MH_CreateHook failed for {} ({})\n", s.name, created);
            continue;
        }
        let enabled = unsafe { MH_EnableHook(target) };
        if enabled != 0 {
            unsafe {
                MH_DisableHook(target);
                MH_RemoveHook(target);
            }
            log!("[ink-vram] MH_EnableHook failed for {} ({})\n", s.name, enabled);
            continue;
        }
        installed += 1;
    }
    log!("[ink-vram] installed {}/{} hooks\n", installed, sites.len());
    installed > 0
}
