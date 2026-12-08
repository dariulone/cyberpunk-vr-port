//! Embedded native Cyberpunk 2077 3D World Map inside our full-window VR menu (`section == Some("map")`).
//! Spawns `vrport\ui\vr_world_map.ent` (hosting Cyberpunk's real `world_map.inkwidget` / `WorldMapMenuGameController` /
//! `inkWorldMapPreviewGameController` / `3dmap_view.ent`) directly at the VR menu's 6DoF world pose, hides all VR menu
//! column buttons, pauses game time (`TimeSystem.SetTimeDilation` + `GodModeSystem.Invulnerable`), projects all mappins
//! directly through `3dmap_view.ent`'s live camera at full 3840x2160 logical coordinates (immune to V's head/body motion),
//! and bridges fingertip drag/tap, laser pointing, two-hand grip pinch-to-zoom, thumbstick pan/zoom/rotate, and VR
//! controller button bindings directly into `WorldMapMenuGameController`.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::lobby_spawn::{self as sp, add, cross, mul, V3};
use super::menu_core::*;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use red4ext_abi::handle::Handle;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

const MAP_ENT: &str = "vrport\\ui\\vr_world_map.ent";
const MAP_UI: &str = "vrp_map_ui";
const ATLAS_HUD_HINTS: &str = "vrport\\ui\\vr_hud_hints.inkatlas";

// Cyberpunk 2.5 InkSystem singleton RVA and cursor position offsets (verified in cp2077_2.5.i64).
const INK_SYSTEM_RVA: usize = 0x3C2B390;
const INK_CURSOR_X: usize = 0x2C0;
const INK_CURSOR_Y: usize = 0x2C4;

// Cyberpunk 2.5 engine detours for embedded VR World Map (verified in cp2077_2.5.i64):
// 1) gameCameraSystem::RegisterRTTCamera(sys, comp_handle_ptr, mode)
//    Demotes mode 2 -> 1 while embedded so virtual_camera_comp renders into world_map_texture.dtex
//    without overwriting CameraSystem+0x5E0 (player's stereo VR eyes).
const REG_RTT_CAM_RVA: usize = 0x1325F54;
const REG_RTT_CAM_PROLOGUE: &str = "45 85 C0 0F 84 A4 00 00 00 4C 8B DC";
// 2) gameuiMappinsContainerController::KickUpdateMappins(ctrl, job_ctx, cam_viewport_ctx)
// 3) gameuiWorldMapMenuGameController::OnTick(ctrl, cam_viewport_ctx)
//    When ctrl == EMBED_CTRL_PTR, feeds our lock-free ICameraProvider backed directly by
//    3dmap_view.ent's virtual_camera_comp and logical viewport (3840.0, 2160.0) so mappin
//    icons sit dead-center on their 3D buildings/roads and never drift with player movement.
const KICK_MAPPINS_RVA: usize = 0x8064BC;
const KICK_MAPPINS_PROLOGUE: &str = "48 89 5C 24 08 48 89 74 24 10 48 89 7C 24 18 55";
const WM_ONTICK_RVA: usize = 0x2D5ABCC;
const WM_ONTICK_PROLOGUE: &str = "48 8B C4 48 89 58 10 55 56 57 48 8D 68 A1";
// 4) gameuiWorldMapPreviewGameController::SetViewEnvironment(preview, remove)
//    Pushes base\weather\24h_basic\3dmap.envparam (manual EV100=13.0 exposure) onto the MAIN world's
//    EnvironmentManager at priority 7, turning the VR world black. Skipping while embedded keeps the VR world's
//    real lighting intact while virtual_camera_comp still applies its own private 3dmap.envparam to the 3D map RTT.
const WM_SET_ENV_RVA: usize = 0x2D5D474;
const WM_SET_ENV_PROLOGUE: &str = "48 89 5C 24 08 55 48 8B EC 48 83 EC 70 4C 8B 89";
// 5) gameuiWorldMapMenuGameController::UpdateClusters(ctrl, cam_viewport_ctx, job_ctx)
//    Patches cam_viewport_ctx so mappin clusters use the 3D map camera and 3840x2160 viewport too.
const WM_CLUSTERS_RVA: usize = 0x2D56334;
const WM_CLUSTERS_PROLOGUE: &str = "48 89 5C 24 08 48 89 74 24 10 48 89 7C 24 18 55";
// 6) gamegpsGPSSystem::Tick(gps, dt_ctx)
//    While the embedded VR map pauses world time (`TimeDilation = 0.0`), `*dt_ctx` becomes 0.0, freezing
//    GPSSystem's retry/update timers (sub_140D98D5C) so newly tracked quest routes stall at 2 stub points
//    until the map closes. Feeding real frame dt into GPSSystem::Tick lets quest routes finish building live
//    while the rest of the game world remains 100% paused.
const GPS_TICK_RVA: usize = 0x7C00C0;
const GPS_TICK_PROLOGUE: &str = "40 55 53 56 57 41 56 48 8B EC 48 83 EC 30";

type RegRttCamFn = unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, i32);
type KickMappinsFn = unsafe extern "C" fn(usize, usize, usize) -> usize;
type WmOnTickFn = unsafe extern "C" fn(usize, usize) -> usize;
type WmSetEnvFn = unsafe extern "C" fn(usize, u8) -> f64;
type WmClustersFn = unsafe extern "C" fn(usize, usize, usize) -> usize;
type GpsTickFn = unsafe extern "C" fn(usize, usize) -> usize;

static mut ORIGINAL_REG_RTT_CAM: *mut core::ffi::c_void = core::ptr::null_mut();
static mut ORIGINAL_KICK_MAPPINS: *mut core::ffi::c_void = core::ptr::null_mut();
static mut ORIGINAL_WM_ONTICK: *mut core::ffi::c_void = core::ptr::null_mut();
static mut ORIGINAL_WM_SET_ENV: *mut core::ffi::c_void = core::ptr::null_mut();
static mut ORIGINAL_WM_CLUSTERS: *mut core::ffi::c_void = core::ptr::null_mut();
static mut ORIGINAL_GPS_TICK: *mut core::ffi::c_void = core::ptr::null_mut();
static MAP_HOOKS_DONE: AtomicBool = AtomicBool::new(false);
static MAP_RTT_COMP: AtomicUsize = AtomicUsize::new(0);
static MAP_CAM_LOGGED: AtomicBool = AtomicBool::new(false);
static GPS_SYS_PTR: AtomicUsize = AtomicUsize::new(0);
static GPS_RAW_DT_BITS: AtomicU32 = AtomicU32::new(0);
static GPS_LAST_SEGS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

// Lock-free snapshot of 3dmap_view.ent's virtual_camera_comp for worker-thread mappin projection & cursor raycasting:
// [0..3]=pos, [3..6]=fwd, [6..9]=right, [9..12]=up, [12]=fx, [13]=fy, [14]=valid (u32 0/1), [15]=eff_fov_deg, [16]=aspect
static MAP_CAM_DATA: [AtomicU32; 17] = [const { AtomicU32::new(0) }; 17];

#[inline]
fn cam_store_f32(i: usize, v: f32) {
    MAP_CAM_DATA[i].store(v.to_bits(), Ordering::Relaxed);
}
#[inline]
fn cam_load_f32(i: usize) -> f32 {
    f32::from_bits(MAP_CAM_DATA[i].load(Ordering::Relaxed))
}
#[inline]
fn cam_valid() -> bool {
    MAP_CAM_DATA[14].load(Ordering::Acquire) != 0
}

fn qrot_f32(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [qx, qy, qz, qw] = q;
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

fn live_map_camera() -> Option<usize> {
    let comp = MAP_RTT_COMP.load(Ordering::Acquire);
    cvr_render::map_rtt::is_world_map_camera(comp, cvr_engine::code::image_base()).then_some(comp)
}

/// Snapshot 3dmap_view.ent's live virtual_camera_comp into `MAP_CAM_DATA` (exact engine math from sub_140D29AA8/sub_1402A39C4).
unsafe fn snapshot_map_camera() -> bool {
    let Some(comp) = live_map_camera() else {
        return false;
    };
    let Some(vt) = cvr_engine::code::peek::<usize>(comp).filter(|&v| v != 0) else {
        return false;
    };
    let Some(fp) = cvr_engine::code::read::<[i32; 3]>(comp + 0xE0) else {
        return false;
    };
    let Some(mut q) = cvr_engine::code::read::<[f32; 4]>(comp + 0xF0) else {
        return false;
    };
    let qn = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !qn.is_finite() || qn < 1e-5 {
        return false;
    }
    for c in &mut q {
        *c /= qn;
    }
    let pos = [
        fp[0] as f32 * (1.0 / 131_072.0),
        fp[1] as f32 * (1.0 / 131_072.0),
        fp[2] as f32 * (1.0 / 131_072.0),
    ];
    let right = qrot_f32(q, [1.0, 0.0, 0.0]);
    let fwd = qrot_f32(q, [0.0, 1.0, 0.0]);
    let up = qrot_f32(q, [0.0, 0.0, 1.0]);

    // Vertical FOV via entCameraComponent::GetFOV (vtable + 592), fallback to comp + 0x128.
    let fov_deg = cvr_engine::code::read::<usize>(vt + 592)
        .filter(|&f| f != 0)
        .map(|f| {
            type GetFovFn = unsafe extern "C" fn(usize) -> f32;
            unsafe { core::mem::transmute::<usize, GetFovFn>(f)(comp) }
        })
        .filter(|v| v.is_finite() && *v > 1.0 && *v < 170.0)
        .or_else(|| cvr_engine::code::read::<f32>(comp + 0x128).filter(|v| v.is_finite() && *v > 1.0 && *v < 170.0))
        .unwrap_or(60.0);

    // Zoom via subobject at comp + 288 (vtable + 80), matching sub_140D29AA8 line 120.
    let zoom = cvr_engine::code::read::<usize>(comp + 288)
        .and_then(|svt| cvr_engine::code::read::<usize>(svt + 80))
        .filter(|&f| f != 0)
        .map(|f| {
            type GetZoomFn = unsafe extern "C" fn(usize) -> f32;
            unsafe { core::mem::transmute::<usize, GetZoomFn>(f)(comp + 288) }
        })
        .filter(|v| v.is_finite() && *v > 0.05 && *v < 100.0)
        .unwrap_or(1.0);

    let aspect_raw = cvr_engine::code::read::<f32>(comp + 2616).unwrap_or(0.0);
    let aspect = if aspect_raw.is_finite() && aspect_raw > 0.2 && aspect_raw < 10.0 {
        aspect_raw
    } else {
        16.0 / 9.0
    };
    let half_tan = (fov_deg.to_radians() * 0.5).tan().max(1e-4);
    let fy = (1.0 / half_tan) * zoom;
    let fx = fy / aspect;
    let eff_fov_deg = (2.0 * (1.0 / fy.max(1e-4)).atan()).to_degrees();

    for i in 0..3 {
        cam_store_f32(i, pos[i]);
        cam_store_f32(3 + i, fwd[i]);
        cam_store_f32(6 + i, right[i]);
        cam_store_f32(9 + i, up[i]);
    }
    cam_store_f32(12, fx);
    cam_store_f32(13, fy);
    cam_store_f32(15, eff_fov_deg);
    cam_store_f32(16, aspect);
    MAP_CAM_DATA[14].store(1, Ordering::Release);

    if !MAP_CAM_LOGGED.swap(true, Ordering::AcqRel) {
        cvr_host::log!(
            "[VRMap] 3dmap cam snapshot: pos=({:.1},{:.1},{:.1}) fwd=({:.2},{:.2},{:.2}) fov={:.1} zoom={:.2} aspect={:.3}\n",
            pos[0], pos[1], pos[2], fwd[0], fwd[1], fwd[2], fov_deg, zoom, aspect
        );
    }
    true
}

// Custom 'static ICameraProvider vtable implementing the exact slots called by sub_140806868,
// sub_14054A890, sub_142142700, sub_1402A4B18, sub_1402A4774, and sub_142D5B1C0 (UpdateWorldCursor):
//   slot 3  (+0x18 / +24) : GetFOV(self) -> f32 (vertical FOV deg accounting for zoom)
//   slot 4  (+0x20 / +32) : GetAspectRatio(self) -> f32
//   slot 6  (+0x30 / +48) : GetPos(self, out_vec3) -> out_vec3
//   slot 8  (+0x40 / +64) : GetForward(self, out_vec3) -> out_vec3
//   slot 9  (+0x48 / +72) : GetRight(self, out_vec3) -> out_vec3
//   slot 10 (+0x50 / +80) : GetUp(self, out_vec3) -> out_vec3
//   slot 13 (+0x68 / +104): ProjectWorldToNDC(self, out_vec2, world_vec3) -> out_vec2
//   slot 15 (+0x78 / +120): IsValid(self) -> u8
unsafe extern "C" fn cam_stub(_this: *const core::ffi::c_void) -> usize {
    0
}
unsafe extern "C" fn cam_get_fov(_this: *const core::ffi::c_void) -> f32 {
    let fov = cam_load_f32(15);
    if fov.is_finite() && fov > 0.5 && fov < 175.0 { fov } else { 25.0 }
}
unsafe extern "C" fn cam_get_aspect(_this: *const core::ffi::c_void) -> f32 {
    let a = cam_load_f32(16);
    if a.is_finite() && a > 0.2 && a < 10.0 { a } else { 16.0 / 9.0 }
}
unsafe extern "C" fn cam_get_pos(_this: *const core::ffi::c_void, out: *mut [f32; 3]) -> *mut [f32; 3] {
    if !out.is_null() {
        unsafe { *out = [cam_load_f32(0), cam_load_f32(1), cam_load_f32(2)] };
    }
    out
}
unsafe extern "C" fn cam_get_fwd(_this: *const core::ffi::c_void, out: *mut [f32; 3]) -> *mut [f32; 3] {
    if !out.is_null() {
        unsafe { *out = [cam_load_f32(3), cam_load_f32(4), cam_load_f32(5)] };
    }
    out
}
unsafe extern "C" fn cam_get_right(_this: *const core::ffi::c_void, out: *mut [f32; 3]) -> *mut [f32; 3] {
    if !out.is_null() {
        unsafe { *out = [cam_load_f32(6), cam_load_f32(7), cam_load_f32(8)] };
    }
    out
}
unsafe extern "C" fn cam_get_up(_this: *const core::ffi::c_void, out: *mut [f32; 3]) -> *mut [f32; 3] {
    if !out.is_null() {
        unsafe { *out = [cam_load_f32(9), cam_load_f32(10), cam_load_f32(11)] };
    }
    out
}
unsafe extern "C" fn cam_project_ndc(
    _this: *const core::ffi::c_void,
    out: *mut [f32; 2],
    world: *const [f32; 3],
) -> *mut [f32; 2] {
    if !out.is_null() && !world.is_null() {
        let w = unsafe { *world };
        let dx = w[0] - cam_load_f32(0);
        let dy = w[1] - cam_load_f32(1);
        let dz = w[2] - cam_load_f32(2);
        let vx = dx * cam_load_f32(6) + dy * cam_load_f32(7) + dz * cam_load_f32(8);
        let vy = dx * cam_load_f32(3) + dy * cam_load_f32(4) + dz * cam_load_f32(5);
        let vz = dx * cam_load_f32(9) + dy * cam_load_f32(10) + dz * cam_load_f32(11);
        let fx = cam_load_f32(12);
        let fy = cam_load_f32(13);
        let (nx, ny) = if vy > 0.05 {
            ((vx * fx) / vy, (vz * fy) / vy)
        } else {
            (vx.signum() * 4.0, vz.signum() * 4.0)
        };
        unsafe { *out = [nx, ny] };
    }
    out
}
unsafe extern "C" fn cam_is_valid(_this: *const core::ffi::c_void) -> u8 {
    u8::from(cam_valid())
}

/// Synchronously project a world position into 3840x2160 map screen pixels using `MAP_CAM_DATA`.
fn project_world_to_map(w: [f32; 3]) -> Option<(f64, f64)> {
    if !cam_valid() {
        return None;
    }
    let dx = w[0] - cam_load_f32(0);
    let dy = w[1] - cam_load_f32(1);
    let dz = w[2] - cam_load_f32(2);
    let vx = dx * cam_load_f32(6) + dy * cam_load_f32(7) + dz * cam_load_f32(8);
    let vy = dx * cam_load_f32(3) + dy * cam_load_f32(4) + dz * cam_load_f32(5);
    let vz = dx * cam_load_f32(9) + dy * cam_load_f32(10) + dz * cam_load_f32(11);
    if vy <= 0.05 {
        return None;
    }
    let nx = (vx * cam_load_f32(12)) / vy;
    let ny = (vz * cam_load_f32(13)) / vy;
    Some((((nx + 1.0) * 0.5) as f64 * WORLD_MAP_W, ((1.0 - ny) * 0.5) as f64 * WORLD_MAP_H))
}

/// Synchronously unproject a 3840x2160 map click `(mx, my)` onto world plane `z = plane_z` using `MAP_CAM_DATA`.
fn unproject_map_world(mx: f64, my: f64, plane_z: f32) -> Option<[f32; 3]> {
    if !cam_valid() {
        return None;
    }
    let fx = cam_load_f32(12);
    let fy = cam_load_f32(13);
    if fx.abs() < 1e-4 || fy.abs() < 1e-4 {
        return None;
    }
    let nx = (2.0 * (mx / WORLD_MAP_W) - 1.0) as f32;
    let ny = (1.0 - 2.0 * (my / WORLD_MAP_H)) as f32;
    let rx = cam_load_f32(3) + cam_load_f32(6) * (nx / fx) + cam_load_f32(9) * (ny / fy);
    let ry = cam_load_f32(4) + cam_load_f32(7) * (nx / fx) + cam_load_f32(10) * (ny / fy);
    let rz = cam_load_f32(5) + cam_load_f32(8) * (nx / fx) + cam_load_f32(11) * (ny / fy);
    if rz >= -1e-4 {
        return None;
    }
    let px = cam_load_f32(0);
    let py = cam_load_f32(1);
    let pz = cam_load_f32(2);
    let t = (plane_z - pz) / rz;
    if !t.is_finite() || t <= 0.0 || t > 30_000.0 {
        return None;
    }
    Some([px + rx * t, py + ry * t, plane_z])
}

#[repr(C)]
struct MapCamVTable([*const core::ffi::c_void; 16]);
#[repr(C)]
struct MapCamProvider {
    vtable: *const MapCamVTable,
}
// SAFETY: contains only static function-pointer table address; all state is atomic.
unsafe impl Sync for MapCamVTable {}
unsafe impl Sync for MapCamProvider {}

static MAP_CAM_VTABLE: MapCamVTable = MapCamVTable([
    cam_stub as *const core::ffi::c_void,        // +0x00
    cam_stub as *const core::ffi::c_void,        // +0x08
    cam_stub as *const core::ffi::c_void,        // +0x10
    cam_get_fov as *const core::ffi::c_void,     // +0x18 (+24) GetFOV
    cam_get_aspect as *const core::ffi::c_void,  // +0x20 (+32) GetAspectRatio
    cam_stub as *const core::ffi::c_void,        // +0x28
    cam_get_pos as *const core::ffi::c_void,     // +0x30 (+48) GetPos
    cam_stub as *const core::ffi::c_void,        // +0x38
    cam_get_fwd as *const core::ffi::c_void,     // +0x40 (+64) GetForward
    cam_get_right as *const core::ffi::c_void,   // +0x48 (+72) GetRight
    cam_get_up as *const core::ffi::c_void,      // +0x50 (+80) GetUp
    cam_stub as *const core::ffi::c_void,        // +0x58
    cam_stub as *const core::ffi::c_void,        // +0x60
    cam_project_ndc as *const core::ffi::c_void, // +0x68 (+104) ProjectWorldToNDC
    cam_stub as *const core::ffi::c_void,        // +0x70
    cam_is_valid as *const core::ffi::c_void,    // +0x78 (+120) IsValid
]);

static MAP_CAM_PROVIDER: MapCamProvider = MapCamProvider { vtable: &MAP_CAM_VTABLE };

unsafe extern "C" fn detour_register_rtt_cam(sys: *mut core::ffi::c_void, comp: *mut core::ffi::c_void, mode: i32) {
    let mut eff = mode;
    if mode == 2 && EMBED_WANTED.load(Ordering::Acquire) {
        // The native handle's first slot contains the component pointer.
        let comp_ptr = cvr_engine::code::peek::<usize>(comp as usize).unwrap_or(0);
        if cvr_render::map_rtt::is_world_map_camera(comp_ptr, cvr_engine::code::image_base()) {
            if MAP_RTT_COMP.swap(comp_ptr, Ordering::AcqRel) != comp_ptr {
                MAP_CAM_DATA[14].store(0, Ordering::Release);
                MAP_CAM_LOGGED.store(false, Ordering::Release);
            }
            cvr_host::log!("[VRMap] CameraSystem::RegisterRTTCamera mode 2 -> 1 comp={comp_ptr:016X} (keeping VR eyes on player)\n");
            eff = 1;
        }
    }
    // SAFETY: trampoline initialized before the detour was armed.
    unsafe { core::mem::transmute::<*mut core::ffi::c_void, RegRttCamFn>(ORIGINAL_REG_RTT_CAM)(sys, comp, eff) };
}

unsafe extern "C" fn detour_kick_mappins(ctrl: usize, a2: usize, a3: usize) -> usize {
    let orig = unsafe { core::mem::transmute::<*mut core::ffi::c_void, KickMappinsFn>(ORIGINAL_KICK_MAPPINS) };
    let embed = EMBED_CTRL_PTR.load(Ordering::Acquire);
    if embed != 0 && ctrl == embed && a3 != 0 && unsafe { snapshot_map_camera() } {
        let mut patched = [0u8; 64];
        // SAFETY: `a3` points to the engine's live projection input struct (>= 32 bytes).
        unsafe {
            core::ptr::copy_nonoverlapping(a3 as *const u8, patched.as_mut_ptr(), 32);
            *(patched.as_mut_ptr().add(8) as *mut usize) = &raw const MAP_CAM_PROVIDER as usize;
            *(patched.as_mut_ptr().add(16) as *mut f32) = WORLD_MAP_W as f32;
            *(patched.as_mut_ptr().add(20) as *mut f32) = WORLD_MAP_H as f32;
        }
        return unsafe { orig(ctrl, a2, patched.as_ptr() as usize) };
    }
    unsafe { orig(ctrl, a2, a3) }
}

unsafe extern "C" fn detour_wm_ontick(ctrl: usize, a2: usize) -> usize {
    let orig = unsafe { core::mem::transmute::<*mut core::ffi::c_void, WmOnTickFn>(ORIGINAL_WM_ONTICK) };
    let embed = EMBED_CTRL_PTR.load(Ordering::Acquire);
    if embed != 0 && ctrl == embed && a2 != 0 && unsafe { snapshot_map_camera() } {
        let mut patched = [0u8; 64];
        // SAFETY: `a2` points to the engine's live tick camera/viewport struct (>= 32 bytes).
        unsafe {
            core::ptr::copy_nonoverlapping(a2 as *const u8, patched.as_mut_ptr(), 32);
            *(patched.as_mut_ptr().add(8) as *mut usize) = &raw const MAP_CAM_PROVIDER as usize;
            *(patched.as_mut_ptr().add(16) as *mut f32) = WORLD_MAP_W as f32;
            *(patched.as_mut_ptr().add(20) as *mut f32) = WORLD_MAP_H as f32;
        }
        return unsafe { orig(ctrl, patched.as_ptr() as usize) };
    }
    unsafe { orig(ctrl, a2) }
}

unsafe extern "C" fn detour_wm_set_env(preview: usize, remove: u8) -> f64 {
    if EMBED_WANTED.load(Ordering::Acquire) {
        // Keep 3dmap.envparam (EV100=13.0) off the main VR world's global EnvironmentManager!
        // 3dmap_view.ent's virtual_camera_comp already applies 3dmap.envparam privately to the 3D map RTT.
        return 0.0;
    }
    let orig = unsafe { core::mem::transmute::<*mut core::ffi::c_void, WmSetEnvFn>(ORIGINAL_WM_SET_ENV) };
    unsafe { orig(preview, remove) }
}

unsafe extern "C" fn detour_wm_clusters(ctrl: usize, a2: usize, a3: usize) -> usize {
    let orig = unsafe { core::mem::transmute::<*mut core::ffi::c_void, WmClustersFn>(ORIGINAL_WM_CLUSTERS) };
    let embed = EMBED_CTRL_PTR.load(Ordering::Acquire);
    if embed != 0 && ctrl == embed && a2 != 0 && unsafe { snapshot_map_camera() } {
        let mut patched = [0u8; 64];
        unsafe {
            core::ptr::copy_nonoverlapping(a2 as *const u8, patched.as_mut_ptr(), 32);
            *(patched.as_mut_ptr().add(8) as *mut usize) = &raw const MAP_CAM_PROVIDER as usize;
            *(patched.as_mut_ptr().add(16) as *mut f32) = WORLD_MAP_W as f32;
            *(patched.as_mut_ptr().add(20) as *mut f32) = WORLD_MAP_H as f32;
        }
        return unsafe { orig(ctrl, patched.as_ptr() as usize, a3) };
    }
    unsafe { orig(ctrl, a2, a3) }
}

unsafe extern "C" fn detour_gps_tick(gps: usize, dt_ctx: usize) -> usize {
    let orig = unsafe { core::mem::transmute::<*mut core::ffi::c_void, GpsTickFn>(ORIGINAL_GPS_TICK) };
    if gps != 0 {
        GPS_SYS_PTR.store(gps, Ordering::Release);
    }
    if dt_ctx != 0 {
        let raw_dt = unsafe { *(dt_ctx as *const f32) };
        GPS_RAW_DT_BITS.store(raw_dt.to_bits(), Ordering::Relaxed);
        if EMBED_WANTED.load(Ordering::Acquire) {
            if gps != 0 {
                // If an async follow-up navmesh chunk appended extra segments to a channel since the previous
                // tick without re-arming its notify flag (+164), re-arm +164 so WorldMapMenuGameController
                // immediately receives the full route instead of waiting for map close/reopen.
                for (i, slot) in GPS_LAST_SEGS.iter().enumerate() {
                    let ch = gps + 208 + i * 216;
                    if let Some(segs) = cvr_engine::code::read::<u32>(ch + 108) {
                        let prev = slot.swap(segs, Ordering::AcqRel);
                        if segs != prev && segs > 0 {
                            // SAFETY: `ch + 164` is `GPSSystem` channel's `bool m_pathDirty` flag (sub_1407C0188).
                            unsafe {
                                *(ch.wrapping_add(164) as *mut u8) = 1;
                            }
                        }
                    }
                }
            }
            if !raw_dt.is_finite() || raw_dt < 0.005 {
                let mut patched = [0u8; 64];
                unsafe {
                    core::ptr::copy_nonoverlapping(dt_ctx as *const u8, patched.as_mut_ptr(), 32);
                    *(patched.as_mut_ptr() as *mut f32) = 0.033f32;
                }
                return unsafe { orig(gps, patched.as_ptr() as usize) };
            }
        }
    }
    unsafe { orig(gps, dt_ctx) }
}

fn ensure_map_hooks() {
    if MAP_HOOKS_DONE.load(Ordering::Acquire) || !cvr_engine::game_build::supported() {
        return;
    }
    let base = cvr_engine::code::image_base();
    let specs = [
        ("CameraSystem::RegisterRTTCamera", base + REG_RTT_CAM_RVA, REG_RTT_CAM_PROLOGUE, detour_register_rtt_cam as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_REG_RTT_CAM)),
        ("WorldMap::KickUpdateMappins", base + KICK_MAPPINS_RVA, KICK_MAPPINS_PROLOGUE, detour_kick_mappins as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_KICK_MAPPINS)),
        ("WorldMap::OnTick", base + WM_ONTICK_RVA, WM_ONTICK_PROLOGUE, detour_wm_ontick as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_WM_ONTICK)),
        ("WorldMapPreview::SetViewEnvironment", base + WM_SET_ENV_RVA, WM_SET_ENV_PROLOGUE, detour_wm_set_env as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_WM_SET_ENV)),
        ("WorldMap::UpdateClusters", base + WM_CLUSTERS_RVA, WM_CLUSTERS_PROLOGUE, detour_wm_clusters as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_WM_CLUSTERS)),
        ("GPSSystem::Tick", base + GPS_TICK_RVA, GPS_TICK_PROLOGUE, detour_gps_tick as *const core::ffi::c_void, core::ptr::addr_of_mut!(ORIGINAL_GPS_TICK)),
    ];
    let mut detours = Vec::with_capacity(specs.len());
    for (name, addr, pat_str, detour, original) in specs {
        let Some(pat) = cvr_engine::code::Pattern::parse(pat_str) else { continue };
        if !cvr_engine::code::expect(addr, &pat) {
            cvr_host::log!("[VRMap] hook prologue mismatch for {name} at {addr:016X}\n");
            continue;
        }
        detours.push(cvr_engine::hooks::Detour {
            name,
            target: addr,
            absolute: true,
            detour,
            original,
            expect: None,
        });
    }
    if detours.is_empty() {
        return;
    }
    // SAFETY: verified target prologues on supported build 2.5.
    match unsafe { cvr_engine::hooks::install_chain("vr-map-native", &detours) } {
        Ok(_) => {
            MAP_HOOKS_DONE.store(true, Ordering::Release);
            cvr_host::log!("[VRMap] installed {} native map hook(s)\n", detours.len());
        }
        Err(e) => cvr_host::log!("[VRMap] native map hooks failed: {e:?}\n"),
    }
}

// The embedded 16:9 map quad is 1.0 x 0.5625 m centered on vr_menu.ent (1.0 x 0.50 m -> 3200 x 1600 px).
// In vr_menu.ent pixel coordinates (PX = 3200 px/m), the map quad spans x=[0, 3200], y=[-100, 1700].
// Our bottom VR HUD hints (above) + action buttons (below) occupy y=[BAR_Y, BAR_Y + BAR_H] cleanly inside the window.
const MAP_TOP_Y: f64 = -100.0;
const MAP_H_PX: f64 = 1800.0;
const BAR_H: f64 = 144.0;
const BAR_Y: f64 = CH - BAR_H - 12.0;
// Place 12 mm behind vr_menu.ent (and opaque backing at 24 mm) so alpha-blend sorting always keeps our VR bottom bar cleanly in front.
const BACK_DEPTH: f64 = 0.012;
const WORLD_MAP_W: f64 = 3840.0;
const WORLD_MAP_H: f64 = 2160.0;

struct SharedMap {
    ctrl: Handle,
    entity_attached: bool,
    saved_cursor: Option<[f32; 2]>,
    time_paused: bool,
    hints_hidden: bool,
}
// SAFETY: engine reference-counted handles accessed strictly under the mutex.
unsafe impl Send for SharedMap {}

static MAP_SHARED: Mutex<Option<SharedMap>> = Mutex::new(None);
static EMBED_WANTED: AtomicBool = AtomicBool::new(false);
static EMBED_CTRL_PTR: AtomicUsize = AtomicUsize::new(0);

fn shared_lock() -> std::sync::MutexGuard<'static, Option<SharedMap>> {
    MAP_SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

fn embedded_ctrl() -> Handle {
    shared_lock().as_ref().map_or_else(Handle::null, |s| s.ctrl.clone())
}

/// True when `ctrl` is our embedded VR menu WorldMapMenuGameController (suppresses flat-quad mode).
pub(crate) fn is_embedded(ctrl: &Handle) -> bool {
    let p = EMBED_CTRL_PTR.load(Ordering::Acquire);
    p != 0 && ctrl.instance as usize == p
}

/// Called from `WorldMapMenuGameController::OnInitialize` hook. Claims the controller if we spawned `vr_world_map.ent`.
pub(crate) fn claim_on_init(ctrl: &Handle) -> bool {
    if ctrl.is_null() || !EMBED_WANTED.load(Ordering::Acquire) {
        return false;
    }
    let cur = EMBED_CTRL_PTR.load(Ordering::Acquire);
    if cur != 0 && cur != ctrl.instance as usize {
        return false;
    }
    EMBED_CTRL_PTR.store(ctrl.instance as usize, Ordering::Release);
    let mut g = shared_lock();
    let st = g.get_or_insert_with(|| SharedMap {
        ctrl: Handle::null(),
        entity_attached: false,
        saved_cursor: None,
        time_paused: false,
        hints_hidden: false,
    });
    st.ctrl = ctrl.clone();
    st.entity_attached = false;
    st.hints_hidden = false;
    cvr_host::log!("[VRMap] claimed embedded WorldMapMenuGameController {:016X}\n", ctrl.instance as usize);
    true
}

/// Called from `WorldMapMenuGameController::OnUninitialize` hook.
pub(crate) fn release_on_uninit(ctrl: &Handle) -> bool {
    if !is_embedded(ctrl) {
        return false;
    }
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    MAP_RTT_COMP.store(0, Ordering::Release);
    MAP_CAM_DATA[14].store(0, Ordering::Release);
    if let Some(st) = shared_lock().as_mut() {
        st.ctrl = Handle::null();
        st.entity_attached = false;
    }
    cvr_host::log!("[VRMap] released embedded WorldMapMenuGameController\n");
    true
}

/// Called from `WorldMapMenuGameController::OnEntityAttached` hook.
pub(crate) fn on_entity_attached(ctrl: &Handle) {
    if !is_embedded(ctrl) {
        return;
    }
    if let Some(st) = shared_lock().as_mut() {
        st.entity_attached = true;
    }
    cvr_host::log!("[VRMap] embedded 3D world map entity attached and live\n");
}

// ---- Time dilation & invulnerability pause while map is open
fn pause_time(on: bool) {
    let ts = super::game_system("GetTimeSystem");
    let god = super::game_system("GetGodModeSystem");
    let pl = player();
    let eid = if !pl.is_null() { rt::call(&pl, "GetEntityID", &[]) } else { None };
    let invuln = ev("gameGodModeType", "Invulnerable");
    if on {
        if !ts.is_null() {
            rt::call(&ts, "SetTimeDilation", &[A::Name(cname("VRMap")), A::N(0.0)]);
        }
        if !god.is_null() {
            if let Some(id) = eid.as_ref() {
                rt::call(&god, "AddGodMode", &[A::P(id.as_ptr().cast()), A::N(invuln), A::Name(cname("VRMap"))]);
            }
        }
        if let Some(st) = shared_lock().as_mut() {
            st.time_paused = true;
        }
        cvr_host::log!("[VRMap] time paused (TimeDilation=0.0 + Invulnerable)\n");
    } else {
        if !ts.is_null() {
            rt::call(&ts, "UnsetTimeDilation", &[A::Name(cname("VRMap"))]);
            rt::call(&ts, "UnsetTimeDilation", &[A::Name(cname("WorldMap"))]);
        }
        if !god.is_null() {
            if let Some(id) = eid.as_ref() {
                rt::call(&god, "RemoveGodMode", &[A::P(id.as_ptr().cast()), A::N(invuln), A::Name(cname("VRMap"))]);
                rt::call(&god, "RemoveGodMode", &[A::P(id.as_ptr().cast()), A::N(invuln), A::Name(cname("WorldMap"))]);
            }
        }
        if let Some(st) = shared_lock().as_mut() {
            st.time_paused = false;
        }
        cvr_host::log!("[VRMap] time resumed (TimeDilation unset)\n");
    }
}

// ---- Native InkSystem cursor injection (feeds WorldMapMenuGameController::UpdateWorldCursor)
fn read_ink_cursor() -> Option<[f32; 2]> {
    if !cvr_engine::game_build::supported() {
        return None;
    }
    // SAFETY: verified InkSystem global RVA on Cyberpunk 2.5.
    unsafe {
        let sys = *((cvr_engine::code::image_base() + INK_SYSTEM_RVA) as *const usize);
        if sys == 0 {
            return None;
        }
        let x = *((sys + INK_CURSOR_X) as *const f32);
        let y = *((sys + INK_CURSOR_Y) as *const f32);
        Some([x, y])
    }
}

fn write_ink_cursor(x: f32, y: f32) {
    if !cvr_engine::game_build::supported() {
        return;
    }
    // SAFETY: verified InkSystem global RVA on Cyberpunk 2.5.
    unsafe {
        let sys = *((cvr_engine::code::image_base() + INK_SYSTEM_RVA) as *const usize);
        if sys == 0 {
            return;
        }
        *((sys + INK_CURSOR_X) as *mut f32) = x;
        *((sys + INK_CURSOR_Y) as *mut f32) = y;
    }
}

// ---- Native WorldMapMenuGameController / inkWorldMapPreviewGameController actions
fn entity_preview(ctrl: &Handle) -> Handle {
    if ctrl.is_null() {
        return Handle::null();
    }
    o(ctrl, "GetEntityPreview", &[])
}

/// Issue two separate axis-aligned `Move` calls (matching native `worldMap.script:1115, 1123`).
/// A single combined `(vx, vy)` vector gets rotated by TopDown's -89 deg pitch (`cos(-89 deg) = 0.01745`),
/// projected onto XY and normalized — magnifying 2% stick X noise into a 49-71 deg horizontal zigzag!
/// Splitting X and Y cancels `cos(-89 deg)` completely on the Y axis.
fn preview_move(ctrl: &Handle, vx: f32, vy: f32) {
    let pv = entity_preview(ctrl);
    if pv.is_null() {
        return;
    }
    if vx.abs() > 1e-4 {
        let dir_x = [1.0f32, 0.0, 0.0, 0.0];
        rt::call(&pv, "Move", &[A::P(dir_x.as_ptr().cast()), A::N(f64::from(vx))]);
    }
    if vy.abs() > 1e-4 {
        let dir_y = [0.0f32, 1.0, 0.0, 0.0];
        rt::call(&pv, "Move", &[A::P(dir_y.as_ptr().cast()), A::N(f64::from(vy))]);
    }
}

fn preview_zoom(ctrl: &Handle, zoom_in: bool, strength: f32) {
    let pv = entity_preview(ctrl);
    if pv.is_null() {
        return;
    }
    rt::call(&pv, if zoom_in { "ZoomIn" } else { "ZoomOut" }, &[A::N(f64::from(strength))]);
}

fn preview_rotate_yaw(ctrl: &Handle, strength: f32) {
    let pv = entity_preview(ctrl);
    if pv.is_null() {
        return;
    }
    rt::call(&pv, "RotateYaw", &[A::N(f64::from(strength))]);
}

fn toggle_camera_mode(ctrl: &Handle) -> Option<()> {
    use cvr_engine::code::peek;
    if !is_embedded(ctrl) || !b(ctrl, "IsEntityAttachedAndSetup", &[]) {
        return None;
    }
    let comp = live_map_camera()?;
    let texture = peek::<usize>(comp + 0x1E8).filter(|&ptr| ptr != 0)?;
    // ViewCreate binds the color backing from this slot. A component alone can exist before the backing.
    peek::<usize>(texture + 0x78).filter(|&backing| backing != 0)?;

    const CAMERA_MODE: &str = "gameuiEWorldMapCameraMode";
    let pv = entity_preview(ctrl);
    let current = rt::num(&pv, "GetCameraMode", &[])?;
    let top = crate::script_call::enum_value(CAMERA_MODE, "TopDown")? as f64;
    let zoom = crate::script_call::enum_value(CAMERA_MODE, "ZoomLevels")? as f64;
    let next = [(top, zoom), (zoom, top)].into_iter().find_map(|(from, to)| (from != to && current == from).then_some(to))?;
    rt::call_typed(&pv, "SetCameraMode", &[CAMERA_MODE], &[A::N(next)])?;
    Some(())
}

fn cycle_filter(ctrl: &Handle, next: bool) {
    if ctrl.is_null() {
        return;
    }
    rt::call(ctrl, if next { "CycleQuickFilterNext" } else { "CycleQuickFilterPrev" }, &[]);
}

fn jump_to_player(ctrl: &Handle) {
    if ctrl.is_null() {
        return;
    }
    rt::call(ctrl, "MoveToPlayer", &[]);
}

/// Write a synchronous ray-plane fallback world position into `ctrl + 0x448` (`WorldMapMenuGameController`'s
/// cursor world position read by `TrackCustomPositionMappin` @ `0x142D5A27C`) whenever the async physics raycast
/// has not yet converged on `(mx, my)` or the click landed on terrain with no 3D map collision mesh.
fn sync_custom_cursor_world(ctrl: &Handle, mx: f64, my: f64) {
    if ctrl.is_null() {
        return;
    }
    let ptr = ctrl.instance as usize;
    if ptr == 0 {
        return;
    }
    let cur_w = cvr_engine::code::read::<[f32; 3]>(ptr + 0x448).unwrap_or([0.0; 3]);
    let cur_valid = (cur_w[0].abs() + cur_w[1].abs() + cur_w[2].abs()) > 1.0
        && project_world_to_map(cur_w).is_some_and(|(px, py)| (px - mx).hypot(py - my) < 56.0);
    if cur_valid {
        return;
    }
    let pl = player();
    // Clamp fallback plane_z to Night City street level (5..32 m) so clicking a road on the map while standing
    // inside a high megabuilding or on a skyscraper roof (z=119 m) still road-snaps cleanly for GPS routing!
    let plane_z = if !pl.is_null() {
        super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[])
            .map(|p| p[2].clamp(5.0, 32.0))
            .unwrap_or(16.0)
    } else {
        16.0
    };
    if let Some(hit_w) = unproject_map_world(mx, my, plane_z) {
        // SAFETY: `ctrl + 0x448` is `WorldMapMenuGameController`'s live `Vector3` cursor world pos (verified in CP2077 2.5).
        unsafe {
            *(ptr.wrapping_add(0x448) as *mut [f32; 3]) = hit_w;
        }
    }
}

fn track_or_waypoint(ctrl: &Handle, click_xy: Option<(f64, f64)>) {
    if ctrl.is_null() {
        return;
    }
    let sel = pf(ctrl, "selectedMappin").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if !sel.is_null() {
        rt::call(ctrl, "TryTrackQuestOrSetWaypoint", &[]);
    } else {
        if let Some((mx, my)) = click_xy {
            sync_custom_cursor_world(ctrl, mx, my);
        }
        rt::call(ctrl, "TrackCustomPositionMappin", &[]);
    }
}

fn try_fast_travel(m: &mut Menu, ctrl: &Handle) -> bool {
    if ctrl.is_null() {
        return false;
    }
    let sel = pf(ctrl, "selectedMappin").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if sel.is_null() {
        let t = loc::tr("Наведите на точку быстрого перемещения", "Point at a Fast Travel point first");
        toast(m, &t);
        return false;
    }
    let variant = n(&sel, "GetMappinVariant", &[]);
    let ft_var = ev("gamedataMappinVariant", "FastTravelVariant");
    let ncart_var = ev("gamedataMappinVariant", "Zzz17_NCARTVariant");
    if (variant - ft_var).abs() > 0.5 && (variant - ncart_var).abs() > 0.5 {
        let t = loc::tr("Наведите на точку быстрого перемещения", "Point at a Fast Travel point first");
        toast(m, &t);
        return false;
    }
    let mappin = o(&sel, "GetMappin", &[]);
    let point_data = if !mappin.is_null() { o(&mappin, "GetPointData", &[]) } else { Handle::null() };
    let pl = player();
    if point_data.is_null() || pl.is_null() {
        return false;
    }
    let container = super::game_system("GetScriptableSystemsContainer");
    let fts = o(&container, "Get", &[A::Name(cname("FastTravelSystem"))]);
    if fts.is_null() {
        return false;
    }
    let req = ink::new("PerformFastTravelRequest");
    if req.is_null() {
        return false;
    }
    super::menu_main::set_handle_prop(&req, "pointData", &point_data);
    super::menu_main::set_handle_prop(&req, "player", &pl);
    rt::call(&fts, "QueueRequest", &[A::H(&req)]);
    super::menu_main::close(m);
    true
}

/// Hide flat bottom keyboard hints inside WorldMapRoot (replaced by our VR bottom bar + HUD hints),
/// refresh native inline prompt icons (e.g. Quick Filter arrows) to VR controller glyphs, and sync clock.
fn polish_embedded_widgets(ctrl: &Handle, map_root: &Handle) {
    if !map_root.is_null() {
        let hints = o(map_root, "GetWidgetByPathName", &[A::Name(cname("InputHintsContainer"))]);
        if !hints.is_null() {
            ink::visible(&hints, false);
        }
    }
    cvr_rig::vrik::input_prompts::refresh_prompt_icons_vr();
    if !ctrl.is_null() {
        let ts = super::game_system("GetTimeSystem");
        if !ts.is_null() {
            if let Some(gt) = rt::call(&ts, "GetGameTime", &[]) {
                let h = rt::static_num("GameTime", "Hours", &[A::P(gt.as_ptr().cast())]).unwrap_or(0.0) as i32;
                let min = rt::static_num("GameTime", "Minutes", &[A::P(gt.as_ptr().cast())]).unwrap_or(0.0) as i32;
                if let Some(wref) = pf(ctrl, "gameTimeText") {
                    let tw = fh(&wref, "widget");
                    if !tw.is_null() {
                        ink::set_text(&tw, &format!("{h:02}:{min:02}"));
                    }
                }
            }
        }
    }
}

/// Find the closest visible interactive mappin child under `SpawnContainer` to `(mx, my)` in 3840x2160 coordinates.
fn hit_test_mappin(ctrl: &Handle, mx: f64, my: f64) -> Handle {
    let container = o(ctrl, "GetSpawnContainer", &[]);
    if container.is_null() {
        return Handle::null();
    }
    let count = (n(&container, "GetNumChildren", &[]) as usize).min(600);
    let mut best = Handle::null();
    let mut best_d2 = 64.0 * 64.0;
    for i in 0..count {
        let w = o(&container, "GetWidgetByIndex", &[A::N(i as f64)]);
        if w.is_null() || !b(&w, "IsVisible", &[]) || !b(&w, "IsInteractive", &[]) {
            continue;
        }
        let Some(mg) = rt::call(&w, "GetMargin", &[]) else { continue };
        let mv = Val::of(&mg);
        let mut wx = fnum(&mv, "left");
        let mut wy = fnum(&mv, "top");
        if let Some(tr) = rt::call(&w, "GetTranslation", &[]) {
            let tv = Val::of(&tr);
            wx += fnum(&tv, "X");
            wy += fnum(&tv, "Y");
        }
        let (dx, dy) = (wx - mx, wy - my);
        let d2 = dx * dx + dy * dy;
        if d2 < best_d2 {
            let mc = o(&w, "GetController", &[]);
            if !mc.is_null() && b(&mc, "CanSelectMappin", &[]) {
                best_d2 = d2;
                best = mc;
            }
        }
    }
    best
}

// ---- Per-menu state
#[derive(Default)]
struct HandDrag {
    active: bool,
    start_x: f64,
    start_y: f64,
    last_x: f64,
    last_y: f64,
    dragged: bool,
}

#[derive(Default)]
pub(super) struct MapState {
    pub active: bool,
    pub surf: Surf,
    hands: [HandDrag; 2],
    last_pinch: Option<f64>,
    grip_pinch_dist: Option<f64>,
    grip_pinch_active: bool,
    prev_btns: u16,
    toggle_camera_requested: bool,
    last_hit_at: f64,
    last_hovered_ptr: usize,
}

fn resolve_map(m: &Menu, h: &mut Surf) -> bool {
    if h.id.is_none() {
        return false;
    }
    if !h.root.is_null() {
        return true;
    }
    h.entity = sp::find_entity(h.id);
    if !h.entity.is_null() {
        h.comp = sp::find_comp(&h.entity, MAP_UI);
    }
    if !h.comp.is_null() {
        h.root = ink::child(&h.comp, "GetWidget", &[]);
    }
    if !h.root.is_null() {
        h.ready_in = Some(m.time - h.at);
        return true;
    }
    false
}

/// Enter embedded VR Map mode: pause time, capture thumbsticks & grips, spawn `vr_world_map.ent`.
pub(super) fn enter(m: &mut Menu, c: V3, r: V3, u: V3) {
    if m.map.active {
        return;
    }
    cvr_render::streaming_cleanup::opened(cvr_render::streaming_cleanup::Entrance::VrMap);
    ensure_map_hooks();
    m.map.active = true;
    m.map.prev_btns = current_btn_mask();
    EMBED_WANTED.store(true, Ordering::Release);
    MAP_RTT_COMP.store(0, Ordering::Release);
    for s in &GPS_LAST_SEGS {
        s.store(0, Ordering::Release);
    }
    MAP_CAM_DATA[14].store(0, Ordering::Release);
    MAP_CAM_LOGGED.store(false, Ordering::Release);
    let resolution = cvr_settings::map_resolution::selected();
    cvr_render::frame_graph::set_vr_map_rtt_resolution(Some(resolution));
    let prev_cursor = read_ink_cursor();
    {
        let mut g = shared_lock();
        *g = Some(SharedMap {
            ctrl: Handle::null(),
            entity_attached: false,
            saved_cursor: prev_cursor,
            time_paused: false,
            hints_hidden: false,
        });
    }
    pause_time(true);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(true);
    let n_dir = cross(r, u);
    let (p, q) = pose(add(c, mul(n_dir, -BACK_DEPTH)), r, u);
    m.map.surf = spawn(m, MAP_ENT, p, q);
    cvr_host::log!("[VRMap] spawned embedded {MAP_ENT} id={:?} ({resolution:?})\n", m.map.surf.id);
}

/// Leave embedded VR Map mode: despawn `vr_world_map.ent`, restore time, release sticks/grips, restore Ink cursor.
pub(super) fn leave(m: &mut Menu) {
    let was_active = m.map.active || m.map.surf.id.is_some() || EMBED_WANTED.load(Ordering::Acquire);
    if !was_active {
        return;
    }
    cvr_render::streaming_cleanup::closed(cvr_render::streaming_cleanup::Entrance::VrMap);
    EMBED_WANTED.store(false, Ordering::Release);
    MAP_RTT_COMP.store(0, Ordering::Release);
    for s in &GPS_LAST_SEGS {
        s.store(0, Ordering::Release);
    }
    MAP_CAM_DATA[14].store(0, Ordering::Release);
    cvr_render::frame_graph::set_vr_map_rtt_resolution(None);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(false);
    let mut surf = std::mem::take(&mut m.map.surf);
    despawn(m, &mut surf);
    let saved_cursor = shared_lock().as_ref().and_then(|s| s.saved_cursor);
    if let Some([cx, cy]) = saved_cursor {
        write_ink_cursor(cx, cy);
    }
    pause_time(false);
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    *shared_lock() = None;
    m.map = MapState::default();
    cvr_host::log!("[VRMap] left embedded VR Map cleanly\n");
}

fn hud_icon(host: &Handle, part: &str, x: f64, y: f64, size: f64, col: [f64; 3]) -> Handle {
    k::image(host, x, y, size, size, ATLAS_HUD_HINTS, part, Some(col), 1.0)
}

#[allow(clippy::too_many_arguments)]
fn bar_btn(
    m: &mut Menu,
    host: &Handle,
    x: f64,
    y_local: f64,
    w: f64,
    h: f64,
    icon_part: Option<&str>,
    text: &str,
    key: &str,
    accent: [f64; 3],
    f: Act,
) {
    let bg = k::round_fill(host, x, y_local, w, h, accent, 0.14, Some(8.0));
    let edge = k::round_edge(host, x, y_local, w, h, accent, 0.72, Some(8.0));
    let icon_h = if let Some(part) = icon_part {
        let isz = 38.0;
        let ix = x + 14.0;
        let iy = y_local + (h - isz) * 0.5;
        Some(hud_icon(host, part, ix, iy, isz, accent))
    } else {
        None
    };
    let (tx, tw, align) = if icon_part.is_some() {
        (x + 58.0, w - 68.0, "left")
    } else {
        (x + 8.0, w - 16.0, "center")
    };
    let lbl = k::text(host, tx, y_local, tw, h, text, 26.0, k::WHITE, align, false);
    let b = button(
        m,
        "p1",
        &ORIGIN,
        x,
        BAR_Y + y_local,
        w,
        h,
        Some(f),
        Some(Rc::new(move |hov, _| {
            ink::opacity(&bg, if hov { 0.34 } else { 0.14 });
            k::tint(&edge, if hov { k::YELLOW } else { accent }, Some(if hov { 1.0 } else { 0.72 }));
            ink::tint(&lbl, if hov { k::YELLOW } else { k::WHITE });
            if let Some(ic) = icon_h.as_ref() {
                ink::tint(ic, if hov { k::YELLOW } else { accent });
            }
        })),
    );
    *b.key.borrow_mut() = Some(key.to_string());
}

fn hint_item_width(icons: &[&str], label: &str) -> f64 {
    let isz = 44.0;
    let icon_w = icons.len() as f64 * (isz + 6.0) + icons.len().saturating_sub(1) as f64 * 24.0;
    let lw = (label.chars().count() as f64 * 17.0).clamp(105.0, 380.0);
    icon_w + 4.0 + lw
}

fn hint_item(host: &Handle, x: f64, y: f64, icons: &[&str], label: &str) -> f64 {
    let mut cx = x;
    let isz = 44.0;
    for (idx, part) in icons.iter().enumerate() {
        if idx > 0 {
            k::text(host, cx, y + 2.0, 22.0, 44.0, "+", 28.0, k::CYAN, "center", false);
            cx += 24.0;
        }
        hud_icon(host, part, cx, y + 2.0, isz, k::CYAN);
        cx += isz + 6.0;
    }
    let lw = (label.chars().count() as f64 * 17.0).clamp(105.0, 380.0);
    k::text(host, cx + 4.0, y + 4.0, lw, 44.0, label, 30.0, k::TEXT, "left", false);
    cx + 4.0 + lw + 34.0
}

/// Build the full-window VR Map bottom control bar (first button = Close, no duplicate Filter arrows,
/// HUD hint icons + VR movement bindings strip) and interactive full-map touch/laser surface on `m.layer_panel`.
pub(super) fn draw(m: &mut Menu, layer: &Handle, frame_pose: Option<(V3, V3, V3)>) {
    if !m.map.active {
        if let Some((c, r, u)) = frame_pose {
            enter(m, c, r, u);
        }
    }
    // Solid dark opaque backing behind the entire 1.0 x 0.5625 m map quad (0.024 m behind vr_menu.ent).
    m.glass_rects.push(GRect {
        x: -16.0,
        y: MAP_TOP_Y - 16.0,
        w: CW + 32.0,
        h: MAP_H_PX + 32.0,
        depth: Some(0.024),
        icon: false,
        opaque: true,
        visible: true,
    });

    // Full-map transparent interactive surface above the bottom bar (1-hand finger/laser drag pan,
    // 2-hand pinch zoom, tap on native filter arrows, mappin selection, waypoint, fast travel).
    let map_btn = button(m, "p1", &ORIGIN, 0.0, 0.0, CW, BAR_Y, None, None);
    *map_btn.key.borrow_mut() = Some("mapSurface".into());
    map_btn.mute.set(true);
    *map_btn.drag.borrow_mut() = Some(Rc::new(|m, px, phase, hand, py| {
        if m.map.grip_pinch_active {
            return;
        }
        let idx = hand.saturating_sub(1).min(1);
        match phase {
            "begin" => {
                if let (Some(x), Some(y)) = (px, py) {
                    m.map.hands[idx] = HandDrag { active: true, start_x: x, start_y: y, last_x: x, last_y: y, dragged: false };
                    if m.map.hands[0].active && m.map.hands[1].active {
                        let d = (m.map.hands[0].last_x - m.map.hands[1].last_x).hypot(m.map.hands[0].last_y - m.map.hands[1].last_y);
                        m.map.last_pinch = Some(d);
                        m.map.hands[0].dragged = true;
                        m.map.hands[1].dragged = true;
                    }
                }
            }
            "move" => {
                let (Some(x), Some(y)) = (px, py) else { return };
                let prev_x = m.map.hands[idx].last_x;
                let prev_y = m.map.hands[idx].last_y;
                m.map.hands[idx].last_x = x;
                m.map.hands[idx].last_y = y;
                let ctrl = embedded_ctrl();
                if m.map.hands[0].active && m.map.hands[1].active {
                    let d = (m.map.hands[0].last_x - m.map.hands[1].last_x).hypot(m.map.hands[0].last_y - m.map.hands[1].last_y);
                    if let Some(prev) = m.map.last_pinch {
                        let delta = (d - prev) / 120.0;
                        if delta.abs() > 0.008 {
                            preview_zoom(&ctrl, delta > 0.0, (delta.abs() as f32).clamp(0.05, 3.5));
                        }
                    }
                    m.map.last_pinch = Some(d);
                } else {
                    if !m.map.hands[idx].dragged && (x - m.map.hands[idx].start_x).hypot(y - m.map.hands[idx].start_y) > 24.0 {
                        m.map.hands[idx].dragged = true;
                    }
                    if m.map.hands[idx].dragged {
                        let dx = (x - prev_x) / 38.0;
                        let dy = (y - prev_y) / 38.0;
                        if dx.hypot(dy) > 0.002 {
                            // Dragging right pulls map right -> camera moves left (-dx); dragging down pulls map down -> camera moves up (+dy).
                            // Split-axis preview_move avoids TopDown -89 deg pitch horizontal zigzag!
                            preview_move(&ctrl, (-dx as f32).clamp(-4.0, 4.0), (dy as f32).clamp(-4.0, 4.0));
                        }
                    }
                }
            }
            "end" => {
                let was_drag = m.map.hands[idx].dragged;
                let (lx, ly) = (m.map.hands[idx].last_x, m.map.hands[idx].last_y);
                m.map.hands[idx].active = false;
                m.map.hands[idx].dragged = false;
                m.map.last_pinch = None;
                if !was_drag {
                    let ctrl = embedded_ctrl();
                    if !ctrl.is_null() {
                        let u = (lx / CW).clamp(0.0, 1.0);
                        let v = ((ly - MAP_TOP_Y) / MAP_H_PX).clamp(0.0, 1.0);
                        // Allow tapping directly on the native map's Quick Filter "< [LB/Q]" and "[RB/E] >" buttons.
                        if (0.08..=0.17).contains(&v) {
                            if (0.02..=0.11).contains(&u) {
                                cycle_filter(&ctrl, false);
                                play(m, "click");
                                return;
                            }
                            if (0.20..=0.30).contains(&u) {
                                cycle_filter(&ctrl, true);
                                play(m, "click");
                                return;
                            }
                        }
                        let mx = u * WORLD_MAP_W;
                        let my = v * WORLD_MAP_H;
                        write_ink_cursor(mx as f32, my as f32);
                        let hit = hit_test_mappin(&ctrl, mx, my);
                        rt::call(&ctrl, "SetSelectedMappin", &[A::H(&hit)]);
                        if !hit.is_null() {
                            let var = n(&hit, "GetMappinVariant", &[]);
                            let is_ft = (var - ev("gamedataMappinVariant", "FastTravelVariant")).abs() < 0.5
                                || (var - ev("gamedataMappinVariant", "Zzz17_NCARTVariant")).abs() < 0.5;
                            if is_ft && b(&ctrl, "IsFastTravelEnabled", &[]) {
                                try_fast_travel(m, &ctrl);
                                return;
                            }
                        }
                        track_or_waypoint(&ctrl, Some((mx, my)));
                        play(m, "click");
                    }
                }
            }
            _ => {}
        }
    }));

    // Seamless transparent bottom overlay (no protruding full-width navy strip or cyan line):
    // Row 1 (ABOVE buttons): larger, crisp VR HUD movement hints
    // Row 2 (BELOW hints): action buttons starting with CLOSE (Y opens Journal, matching native [Y] Open Journal)
    let bar = ink::canvas(layer, 0.0, BAR_Y, CW, BAR_H);

    let y_hints = 4.0;
    let hint_specs: [(&[&str], String); 5] = [
        (&["ls"], loc::tr("Переместить", "Pan")),
        (&["rs_vertical"], loc::tr("Масштаб", "Zoom")),
        (&["rs_horizontal"], loc::tr("Поворот", "Rotate")),
        (&["vr_grip_l", "vr_grip_r"], loc::tr("2 грипа: масштаб", "2x Grip: Pinch")),
        (&["rt"], loc::tr("Палец: двигать / клик", "Finger: drag / click")),
    ];
    let total_hw: f64 = hint_specs.iter().map(|(ic, l)| hint_item_width(ic, l)).sum::<f64>()
        + 34.0 * (hint_specs.len() - 1) as f64;
    let mut hx = ((CW - total_hw) * 0.5).max(360.0);
    for (ic, lbl) in &hint_specs {
        hx = hint_item(&bar, hx, y_hints, ic, lbl);
    }

    let y_btn = 66.0;
    let h_btn = 60.0;
    // First button: CLOSE; Y opens Journal (matching native map binding)
    bar_btn(
        m,
        &bar,
        554.0,
        y_btn,
        245.0,
        h_btn,
        Some("b"),
        &loc::tr("ЗАКРЫТЬ", "CLOSE"),
        "mapClose",
        k::RED,
        Rc::new(|m, _| super::menu_main::close(m)),
    );
    bar_btn(
        m,
        &bar,
        813.0,
        y_btn,
        215.0,
        h_btn,
        Some("menu"),
        &loc::tr("МЕНЮ", "MENU"),
        "mapBack",
        k::CYAN,
        Rc::new(|m, _| super::menu_main::open_section(m, None, true)),
    );
    bar_btn(
        m,
        &bar,
        1042.0,
        y_btn,
        240.0,
        h_btn,
        Some("y"),
        &loc::tr("ЖУРНАЛ", "JOURNAL"),
        "mapJournal",
        k::CYAN,
        Rc::new(|m, _| super::menu_main::open_section(m, Some("journal"), true)),
    );
    bar_btn(
        m,
        &bar,
        1296.0,
        y_btn,
        220.0,
        h_btn,
        None,
        &loc::tr("К ИГРОКУ", "PLAYER"),
        "mapPlayer",
        k::CYAN,
        Rc::new(|_, _| jump_to_player(&embedded_ctrl())),
    );
    bar_btn(
        m,
        &bar,
        1530.0,
        y_btn,
        84.0,
        h_btn,
        None,
        "-",
        "mapZoomOut",
        k::CYAN,
        Rc::new(|_, _| {
            let ctrl = embedded_ctrl();
            if rt::call(&ctrl, "ZoomWithMouse", &[A::B(false)]).is_none() {
                preview_zoom(&ctrl, false, 1.5);
            }
        }),
    );
    bar_btn(
        m,
        &bar,
        1624.0,
        y_btn,
        84.0,
        h_btn,
        None,
        "+",
        "mapZoomIn",
        k::CYAN,
        Rc::new(|_, _| {
            let ctrl = embedded_ctrl();
            if rt::call(&ctrl, "ZoomWithMouse", &[A::B(true)]).is_none() {
                preview_zoom(&ctrl, true, 1.5);
            }
        }),
    );
    bar_btn(
        m,
        &bar,
        1722.0,
        y_btn,
        210.0,
        h_btn,
        Some("x"),
        "2D / 3D",
        "mapCamMode",
        k::CYAN,
        Rc::new(|m, _| m.map.toggle_camera_requested = true),
    );
    bar_btn(
        m,
        &bar,
        1946.0,
        y_btn,
        315.0,
        h_btn,
        Some("a"),
        &loc::tr("МЕТКА / ЦЕЛЬ", "TRACK / PIN"),
        "mapTrack",
        k::YELLOW,
        Rc::new(|_, _| track_or_waypoint(&embedded_ctrl(), None)),
    );
    bar_btn(
        m,
        &bar,
        2275.0,
        y_btn,
        370.0,
        h_btn,
        Some("rt"),
        &loc::tr("БЫСТР. ПЕРЕМЕЩ.", "FAST TRAVEL"),
        "mapFastTravel",
        k::CYAN,
        Rc::new(|m, _| {
            let ctrl = embedded_ctrl();
            try_fast_travel(m, &ctrl);
        }),
    );
}

const BTN_B: u16 = 0x2000;
const BTN_A: u16 = 0x1000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;
const BTN_LB: u16 = 0x0100;
const BTN_RB: u16 = 0x0200;

fn current_btn_mask() -> u16 {
    let mut mask = 0u16;
    for bit in [BTN_A, BTN_B, BTN_X, BTN_Y, BTN_LB, BTN_RB] {
        if cvr_rig::vrik::xinput::face_buttons_held(bit) {
            mask |= bit;
        }
    }
    mask
}

/// Per-frame tick while VR Map is open: place `vr_world_map.ent`, bridge VR grips pinch-zoom, sticks, buttons & cursor.
pub(super) fn update(m: &mut Menu, _dt: f64, c: V3, r: V3, u: V3, moving: bool) {
    if !m.map.active {
        return;
    }
    let mut surf = std::mem::take(&mut m.map.surf);
    let resolved = resolve_map(m, &mut surf);
    if resolved {
        unglitch(&surf);
        if ready(&mut surf) && (moving || !surf.placed) {
            let n_dir = cross(r, u);
            let (p, q) = pose(add(c, mul(n_dir, -BACK_DEPTH)), r, u);
            place(&surf, p, q);
            surf.placed = true;
            cvr_host::vlog!("[VRMap] placed embedded 3D world map surface at ({:.2}, {:.2}, {:.2})\n", p[0], p[1], p[2]);
        }
    }
    let map_root = surf.root.clone();
    m.map.surf = surf;

    let ctrl = embedded_ctrl();
    if ctrl.is_null() {
        return;
    }

    // One-time cleanup once entity preview has attached
    let need_polish = shared_lock().as_ref().is_some_and(|s| s.entity_attached && !s.hints_hidden);
    if need_polish {
        polish_embedded_widgets(&ctrl, &map_root);
        if let Some(st) = shared_lock().as_mut() {
            st.hints_hidden = true;
        }
    }

    // Active VR cursor (finger touch or laser) over the map region
    let active_cursor = [1usize, 0usize].into_iter().find_map(|i| {
        let cur = m.cursors.get(i)?;
        let op = ink::get::<f32>(&cur.host, "GetOpacity", &[]).unwrap_or(0.0);
        (op > 0.05 && cur.y < BAR_Y).then_some((cur.x, cur.y))
    });
    let active_mx_my = active_cursor.map(|(cx, cy)| {
        let u_norm = (cx / CW).clamp(0.0, 1.0);
        let v_norm = ((cy - MAP_TOP_Y) / MAP_H_PX).clamp(0.0, 1.0);
        (u_norm * WORLD_MAP_W, v_norm * WORLD_MAP_H)
    });

    // VR controller button bindings (edge-triggered)
    let cur_btns = current_btn_mask();
    let pressed = cur_btns & !m.map.prev_btns;
    m.map.prev_btns = cur_btns;
    if pressed & BTN_B != 0 {
        play(m, "click");
        super::menu_main::close(m);
        return;
    }
    if pressed & BTN_Y != 0 {
        play(m, "click");
        super::menu_main::open_section(m, Some("journal"), true);
        return;
    }
    let toggle_camera_requested = std::mem::take(&mut m.map.toggle_camera_requested);
    if (toggle_camera_requested || pressed & BTN_X != 0) && m.map.surf.placed && toggle_camera_mode(&ctrl).is_some() {
        play(m, "click");
    }
    if pressed & BTN_A != 0 {
        track_or_waypoint(&ctrl, active_mx_my);
        play(m, "click");
    }
    if pressed & BTN_LB != 0 {
        cycle_filter(&ctrl, false);
        play(m, "click");
    }
    if pressed & BTN_RB != 0 {
        cycle_filter(&ctrl, true);
        play(m, "click");
    }

    // Two-hand grip pinch-to-zoom (smartphone-style: hold BOTH grips and spread/pinch hands apart or together)
    let grips = cvr_rig::vrik::vr_menu::map_grips();
    if grips[0] > 0.55 && grips[1] > 0.55 {
        m.map.grip_pinch_active = true;
        if let (Some(p0), Some(p1)) = (cvr_rig::vrik::vr_menu::map_hand_pos(0), cvr_rig::vrik::vr_menu::map_hand_pos(1)) {
            let d = (f64::from(p1[0] - p0[0]).powi(2) + f64::from(p1[1] - p0[1]).powi(2) + f64::from(p1[2] - p0[2]).powi(2)).sqrt();
            if let Some(prev) = m.map.grip_pinch_dist {
                let ratio = (d - prev) / prev.max(0.08);
                if ratio.abs() > 0.0015 {
                    let strength = ((ratio.abs() * 32.0) as f32).clamp(0.06, 4.5);
                    preview_zoom(&ctrl, ratio > 0.0, strength);
                }
            }
            m.map.grip_pinch_dist = Some(d);
        }
    } else {
        m.map.grip_pinch_active = false;
        m.map.grip_pinch_dist = None;
    }

    // Bridge captured VR thumbsticks -> smooth 3D map pan (left stick, split-axis) & zoom/rotate (right stick).
    // WorldMapPreview::Move/ZoomIn/ZoomOut/RotateYaw integrate by engine dt internally.
    let sticks = cvr_rig::vrik::vr_menu::map_sticks();
    let (lx, ly, rx, ry) = (sticks[0], sticks[1], sticks[2], sticks[3]);
    let dz = 0.16f32;
    let lmag = lx.hypot(ly);
    if lmag > dz {
        let s = ((lmag - dz) / (1.0 - dz)).clamp(0.0, 1.0) / lmag;
        preview_move(&ctrl, lx * s, ly * s);
    }
    if ry.abs() > dz {
        let gain = ((ry.abs() - dz) / (1.0 - dz)).clamp(0.0, 1.0);
        preview_zoom(&ctrl, ry > 0.0, gain);
    }
    if rx.abs() > dz {
        let gain = ((rx.abs() - dz) / (1.0 - dz)).clamp(0.0, 1.0);
        preview_rotate_yaw(&ctrl, if rx > 0.0 { gain } else { -gain });
    }

    // Bridge active VR cursor (finger touch or laser) -> native Ink cursor + mappin hover/tooltip
    if let Some((mx, my)) = active_mx_my {
        write_ink_cursor(mx as f32, my as f32);
        if m.time - m.map.last_hit_at >= 0.05 && !m.map.hands[0].dragged && !m.map.hands[1].dragged && !m.map.grip_pinch_active {
            m.map.last_hit_at = m.time;
            let hit = hit_test_mappin(&ctrl, mx, my);
            let hp = hit.instance as usize;
            if hp != m.map.last_hovered_ptr {
                m.map.last_hovered_ptr = hp;
                rt::call(&ctrl, "SetSelectedMappin", &[A::H(&hit)]);
            }
        }
    }
}

/// Dev command handler (`dev map <status|cam_pos|mappin_sample|zoom_in|zoom_out|pan dx dy|filter_next|player|cam_3d|track|tap_at u v>`).
pub(super) fn dev(arg: &str) -> String {
    let ctrl = embedded_ctrl();
    let (attached, paused) = shared_lock().as_ref().map_or((false, false), |s| (s.entity_attached, s.time_paused));
    match arg.trim() {
        "" | "status" => {
            let setup = !ctrl.is_null() && b(&ctrl, "IsEntityAttachedAndSetup", &[]);
            let zoom = if !ctrl.is_null() { n(&ctrl, "GetCurrentZoom", &[]) } else { -1.0 };
            let mappins = if !ctrl.is_null() {
                let c = o(&ctrl, "GetSpawnContainer", &[]);
                if !c.is_null() { n(&c, "GetNumChildren", &[]) as i64 } else { -1 }
            } else {
                -1
            };
            let ts = super::game_system("GetTimeSystem");
            let dilated = !ts.is_null() && b(&ts, "IsTimeDilationActive", &[]);
            let game_sec = super::menu_gpdata::game_seconds_now();
            let ms = cvr_rig::vrik::menu_surface::stats_snapshot();
            format!(
                "ctrl={} attached={attached} setup={setup} cam_valid={} zoom={zoom:.2} mappins={mappins} paused={paused} time_dilated={dilated} game_sec={game_sec:.2} surfaces_alloc={} surfaces_live={}",
                !ctrl.is_null(), cam_valid(), ms[0], ms[7]
            )
        }
        "cam_pos" => {
            if !cam_valid() {
                return "cam_invalid".into();
            }
            format!(
                "cam_pos=({:.3},{:.3},{:.3}) fov={:.2} aspect={:.3}",
                cam_load_f32(0),
                cam_load_f32(1),
                cam_load_f32(2),
                cam_load_f32(15),
                cam_load_f32(16)
            )
        }
        "mappin_sample" => {
            if ctrl.is_null() {
                return "no ctrl".into();
            }
            let c = o(&ctrl, "GetSpawnContainer", &[]);
            if c.is_null() {
                return "no container".into();
            }
            let count = (n(&c, "GetNumChildren", &[]) as usize).min(400);
            let mut pts = Vec::new();
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for i in 0..count {
                let w = o(&c, "GetWidgetByIndex", &[A::N(i as f64)]);
                if w.is_null() || !b(&w, "IsVisible", &[]) {
                    continue;
                }
                let Some(mg) = rt::call(&w, "GetMargin", &[]) else { continue };
                let mv = Val::of(&mg);
                let mut wx = fnum(&mv, "left");
                let mut wy = fnum(&mv, "top");
                if let Some(tr) = rt::call(&w, "GetTranslation", &[]) {
                    let tv = Val::of(&tr);
                    wx += fnum(&tv, "X");
                    wy += fnum(&tv, "Y");
                }
                if wx > 10.0 && wx < 3830.0 && wy > 10.0 && wy < 2150.0 {
                    min_x = min_x.min(wx);
                    max_x = max_x.max(wx);
                    min_y = min_y.min(wy);
                    max_y = max_y.max(wy);
                    if pts.len() < 6 {
                        pts.push(format!("({wx:.1},{wy:.1})"));
                    }
                }
            }
            format!(
                "visible_in_bounds x=[{min_x:.1}..{max_x:.1}] y=[{min_y:.1}..{max_y:.1}] sample=[{}]",
                pts.join(", ")
            )
        }
        "zoom_in" => {
            preview_zoom(&ctrl, true, 2.0);
            format!("zoom_in zoom={:.2}", if !ctrl.is_null() { n(&ctrl, "GetCurrentZoom", &[]) } else { -1.0 })
        }
        "zoom_out" => {
            preview_zoom(&ctrl, false, 2.0);
            format!("zoom_out zoom={:.2}", if !ctrl.is_null() { n(&ctrl, "GetCurrentZoom", &[]) } else { -1.0 })
        }
        "filter_next" => {
            cycle_filter(&ctrl, true);
            "filter_next ok".into()
        }
        "player" => {
            jump_to_player(&ctrl);
            "player ok".into()
        }
        "cam_3d" => {
            if toggle_camera_mode(&ctrl).is_some() {
                "cam_3d toggled".into()
            } else {
                "map camera unavailable".into()
            }
        }
        "gps_diag" => {
            if ctrl.is_null() {
                return "no ctrl".into();
            }
            let ptr = ctrl.instance as usize;
            let dump_path = |slot: usize, w: &Handle| -> String {
                let base = ptr + 536 + slot * 40;
                let wdata = cvr_engine::code::read::<usize>(base + 16).unwrap_or(0);
                let wcnt = cvr_engine::code::read::<u32>(base + 28).unwrap_or(0);
                let mut wpts = Vec::new();
                if wdata != 0 {
                    for i in 0..wcnt.min(4) as usize {
                        if let Some(p) = cvr_engine::code::read::<[f32; 3]>(wdata + i * 16) {
                            wpts.push(format!("({:.0},{:.0},{:.0})", p[0], p[1], p[2]));
                        }
                    }
                }
                if w.is_null() {
                    return format!("wpts={wcnt}[{}] widget=null", wpts.join(","));
                }
                let wp = w.instance as usize;
                let vis = b(w, "IsVisible", &[]);
                let st = s(w, "GetState", &[]);
                let op = n(w, "GetOpacity", &[]);
                let par = o(w, "GetParentWidget", &[]);
                let par_op = if !par.is_null() { n(&par, "GetOpacity", &[]) } else { -1.0 };
                let par_vis = !par.is_null() && b(&par, "IsVisible", &[]);
                let tint = rt::call(w, "GetTintColor", &[])
                    .map(|v| {
                        let tv = Val::of(&v);
                        format!("({:.2},{:.2},{:.2},{:.2})", fnum(&tv, "Red"), fnum(&tv, "Green"), fnum(&tv, "Blue"), fnum(&tv, "Alpha"))
                    })
                    .unwrap_or_else(|| "?".into());
                let atlas = cvr_engine::code::read::<usize>(wp + 624).unwrap_or(0);
                let loaded = cvr_engine::code::read::<u8>(wp + 785).unwrap_or(0);
                let vdata = cvr_engine::code::read::<usize>(wp + 848).unwrap_or(0);
                let vcnt = cvr_engine::code::read::<u32>(wp + 860).unwrap_or(0);
                let vlen = cvr_engine::code::read::<f32>(wp + 864).unwrap_or(-1.0);
                let mut vpts = Vec::new();
                if vdata != 0 {
                    for i in 0..vcnt.min(4) as usize {
                        if let Some(p) = cvr_engine::code::read::<[f32; 2]>(vdata + i * 12) {
                            vpts.push(format!("({:.0},{:.0})", p[0], p[1]));
                        }
                    }
                }
                format!(
                    "wpts={wcnt}[{}] vis={vis} st={st} op={op:.2} par=(vis:{par_vis},op:{par_op:.2}) tint={tint} atlas={atlas:#x} ld={loaded} verts={vcnt}(len={vlen:.0})[{}]",
                    wpts.join(","),
                    vpts.join(",")
                )
            };
            let q_w = pf(&ctrl, "gpsQuestPathWidget").map(|v| fh(&v, "widget")).unwrap_or_else(Handle::null);
            let p_w = pf(&ctrl, "gpsPlayerTrackedPathWidget").map(|v| fh(&v, "widget")).unwrap_or_else(Handle::null);
            let q_info = dump_path(0, &q_w);
            let p_info = dump_path(1, &p_w);
            let sel = pf(&ctrl, "selectedMappin").map(|v| v.handle()).unwrap_or_else(Handle::null);
            let gps_ptr = GPS_SYS_PTR.load(Ordering::Acquire);
            let raw_dt = f32::from_bits(GPS_RAW_DT_BITS.load(Ordering::Relaxed));
            let gps_extra = if gps_ptr != 0 {
                let ch0 = gps_ptr + 208;
                let ch1 = gps_ptr + 424;
                let dump_ch = |ch: usize| -> String {
                    let tok = cvr_engine::code::read::<i32>(ch + 12).unwrap_or(-2);
                    let tgt = cvr_engine::code::read::<usize>(ch + 32).unwrap_or(0);
                    let acc = cvr_engine::code::read::<f32>(ch + 64).unwrap_or(-1.0);
                    let rflg = cvr_engine::code::read::<u8>(ch + 68).unwrap_or(0);
                    let rtm = cvr_engine::code::read::<f32>(ch + 72).unwrap_or(-1.0);
                    let en = cvr_engine::code::read::<u8>(ch + 76).unwrap_or(0);
                    let segs = cvr_engine::code::read::<u32>(ch + 108).unwrap_or(0);
                    let prio = cvr_engine::code::read::<u8>(ch + 172).unwrap_or(0);
                    format!("tok={tok} tgt={tgt:#x} en={en} segs={segs} acc={acc:.2} r=({rflg},{rtm:.2}) prio={prio}")
                };
                let nav_mgr = cvr_engine::code::read::<usize>(gps_ptr + 128).unwrap_or(0);
                let qcnt = if nav_mgr != 0 { cvr_engine::code::read::<u32>(nav_mgr + 156).unwrap_or(0) } else { 0 };
                let mut qst = String::new();
                if nav_mgr != 0 && qcnt > 0 {
                    let qbase = cvr_engine::code::read::<usize>(nav_mgr + 144).unwrap_or(0);
                    if qbase != 0 {
                        for qi in 0..qcnt.min(4) as usize {
                            let qe = qbase + qi * 368;
                            let id = cvr_engine::code::read::<u32>(qe).unwrap_or(0);
                            let step = cvr_engine::code::read::<u32>(qe + 312).unwrap_or(0);
                            let leg = cvr_engine::code::read::<u32>(qe + 316).unwrap_or(0);
                            let sptr = cvr_engine::code::read::<usize>(qe + 352).unwrap_or(0);
                            let stxt = if sptr > 0x10000 {
                                // SAFETY: ASCII diagnostic string literal stored by engine in query + 352.
                                unsafe { std::ffi::CStr::from_ptr(sptr as *const i8).to_string_lossy().into_owned() }
                            } else {
                                "-".into()
                            };
                            qst.push_str(&format!("#{id}(leg={leg},step={step},s={stxt}) "));
                        }
                    }
                }
                format!("gps={gps_ptr:#x} raw_dt={raw_dt:.4} ch0[{}] ch1[{}] active_q={qcnt}[{}]", dump_ch(ch0), dump_ch(ch1), qst.trim())
            } else {
                format!("gps=0 raw_dt={raw_dt:.4}")
            };
            format!("Q[{q_info}] | P[{p_info}] | {gps_extra} | sel={}", !sel.is_null())
        }
        rest if rest == "click_quest" || rest.starts_with("click_quest ") => {
            if ctrl.is_null() {
                return "no ctrl".into();
            }
            let c = o(&ctrl, "GetSpawnContainer", &[]);
            if c.is_null() {
                return "no container".into();
            }
            let nth: usize = rest.strip_prefix("click_quest ").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
            let count = (n(&c, "GetNumChildren", &[]) as usize).min(600);
            let mut seen = 0usize;
            let mut chosen: Option<(usize, f64, f64, Handle)> = None;
            for i in 0..count {
                let w = o(&c, "GetWidgetByIndex", &[A::N(i as f64)]);
                if w.is_null() || !b(&w, "IsVisible", &[]) {
                    continue;
                }
                let mc = o(&w, "GetController", &[]);
                if mc.is_null() {
                    continue;
                }
                let can_q = rt::call_typed(&ctrl, "CanQuestTrackMappin", &["whandle:gameuiBaseWorldMapMappinController"], &[A::H(&mc)])
                    .map(|o| Val::of(&o).bool()).unwrap_or(false);
                if !can_q || b(&mc, "IsTracked", &[]) {
                    continue;
                }
                let Some(mg) = rt::call(&w, "GetMargin", &[]) else { continue };
                let mv = Val::of(&mg);
                let mut wx = fnum(&mv, "left");
                let mut wy = fnum(&mv, "top");
                if let Some(tr) = rt::call(&w, "GetTranslation", &[]) {
                    let tv = Val::of(&tr);
                    wx += fnum(&tv, "X");
                    wy += fnum(&tv, "Y");
                }
                if wx > 200.0 && wx < 3640.0 && wy > 200.0 && wy < 1900.0 {
                    if seen == nth {
                        chosen = Some((i, wx, wy, mc));
                        break;
                    }
                    seen += 1;
                }
            }
            let Some((idx, wx, wy, target_mc)) = chosen else {
                return format!("no untracked visible quest pin #{nth} in bounds (found {seen})");
            };
            write_ink_cursor(wx as f32, wy as f32);
            let hit = hit_test_mappin(&ctrl, wx, wy);
            let hit_same = hit.instance == target_mc.instance;
            rt::call(&ctrl, "SetSelectedMappin", &[A::H(&hit)]);
            let sel_after = pf(&ctrl, "selectedMappin").map(|v| !v.handle().is_null()).unwrap_or(false);
            let try_res = rt::call(&ctrl, "TryTrackQuestOrSetWaypoint", &[]).is_some();
            let ptr = ctrl.instance as usize;
            let q_pts = cvr_engine::code::read::<u32>(ptr + 564).unwrap_or(0);
            let p_pts = cvr_engine::code::read::<u32>(ptr + 604).unwrap_or(0);
            format!(
                "pin#{idx}({wx:.0},{wy:.0}) hit={} hit_same={hit_same} sel={sel_after} try_call={try_res} pts=[q:{q_pts},p:{p_pts}]",
                !hit.is_null()
            )
        }
        "track" => {
            track_or_waypoint(&ctrl, None);
            "track ok".into()
        }
        rest if rest.starts_with("tap_at ") => {
            if ctrl.is_null() {
                return "no ctrl".into();
            }
            let v: Vec<f64> = rest["tap_at ".len()..].split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let u = v.first().copied().unwrap_or(0.55).clamp(0.0, 1.0);
            let vv = v.get(1).copied().unwrap_or(0.45).clamp(0.0, 1.0);
            let mx = u * WORLD_MAP_W;
            let my = vv * WORLD_MAP_H;
            write_ink_cursor(mx as f32, my as f32);
            let hit = hit_test_mappin(&ctrl, mx, my);
            let hit_pin = !hit.is_null();
            rt::call(&ctrl, "SetSelectedMappin", &[A::H(&hit)]);
            track_or_waypoint(&ctrl, Some((mx, my)));
            let ptr = ctrl.instance as usize;
            let cur_w = cvr_engine::code::read::<[f32; 3]>(ptr + 0x448).unwrap_or([0.0; 3]);
            let custom_id = cvr_engine::code::read::<u64>(ptr + 0x3A8).unwrap_or(0);
            format!(
                "tap_at ({u:.3},{vv:.3}) hit_pin={hit_pin} cursor_world=({:.2},{:.2},{:.2}) custom_id={custom_id}",
                cur_w[0], cur_w[1], cur_w[2]
            )
        }
        rest if rest.starts_with("pan ") => {
            let v: Vec<f32> = rest["pan ".len()..].split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let (dx, dy) = (v.first().copied().unwrap_or(1.0), v.get(1).copied().unwrap_or(0.0));
            preview_move(&ctrl, dx, dy);
            format!("pan ({dx}, {dy}) ok")
        }
        _ => "map: status | cam_pos | mappin_sample | zoom_in | zoom_out | pan <dx> <dy> | filter_next | player | cam_3d | track | tap_at <u> <v>".into(),
    }
}
/// Release embedded map controller handles and atomics without script calls before world teardown.
pub(super) fn detach() {
    EMBED_WANTED.store(false, Ordering::Release);
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    MAP_RTT_COMP.store(0, Ordering::Release);
    GPS_SYS_PTR.store(0, Ordering::Release);
    cvr_render::frame_graph::set_vr_map_rtt_resolution(None);
    MAP_CAM_DATA[14].store(0, Ordering::Release);
    let old = shared_lock().take();
    drop(old);
}
