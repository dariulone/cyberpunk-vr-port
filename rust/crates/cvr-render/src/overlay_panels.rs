//! THE SETTINGS PANELS (formerly src/Overlay/OverlayPanels.cpp), written against the panels' widgets (`ui`): ImGui
//! in the overlay, the recorder in the VR menu's pages. So far: the VR hands panel -- hand tracking and the diagnostic
//! dump, the body settings persisted through the live controls' snapshot (hands only, roomscale, the body rotation
//! mode, VRIK's cutscene suspension on foot and in a vehicle, the scene camera's smoothing, the free-look cones, the
//! body's free zone), the arm IK calibration kept two-way with the manager's (sliders follow the loaded or
//! auto-calibrated values whenever nothing is being dragged, edits applied at once and saved when released), the
//! T-pose auto-calibration, the camera mount and its trims.
use core::sync::atomic::{AtomicPtr, Ordering::*};
use std::sync::Mutex;

use cvr_crt::Arg;
use cvr_settings::live_controls_ui_state::LiveControlsUiState;

use crate::ui;

/// What the hands panel asks of the C++ half (OpenXRManager's calibration).
#[repr(C)]
pub struct HandsRuntime {
    set_vr_hand_tracking_mode: extern "C" fn(i32),
    request_vr_diag: extern "C" fn(),
    get_vr_hand_calib: extern "C" fn(*mut f32),
    set_vr_hand_calib: extern "C" fn(*const f32),
    get_calibration_state: extern "C" fn() -> i32,
    get_calibration_progress: extern "C" fn() -> f32,
    start_auto_calibration: extern "C" fn(f32),
    get_camera_offset: extern "C" fn(*mut f32),
    bake_camera_offset: extern "C" fn(),
    clear_camera_offset: extern "C" fn(),
    save_calibration: extern "C" fn(),
    load_calibration: extern "C" fn(),
    set_shoulder_anatomical: extern "C" fn(f32, f32, f32, f32, f32, f32),
}
// SAFETY: the table holds plain functions.
unsafe impl Sync for HandsRuntime {}
/// The table, built here: the manager's calibration is cvr-xr's (switches.rs, calibration.rs; formerly a C++ table of
/// OpenXRManager calls).
static HANDS_RT: HandsRuntime = HandsRuntime {
    set_vr_hand_tracking_mode: xr::set_vr_hand_tracking_mode,
    request_vr_diag: xr::request_vr_diag,
    get_vr_hand_calib: xr::get_vr_hand_calib,
    set_vr_hand_calib: xr::set_vr_hand_calib,
    get_calibration_state: xr::get_calibration_state,
    get_calibration_progress: xr::get_calibration_progress,
    start_auto_calibration: xr::start_auto_calibration,
    get_camera_offset: xr::get_camera_offset,
    bake_camera_offset: xr::bake_camera_offset,
    clear_camera_offset: xr::clear_camera_offset,
    save_calibration: xr::save_calibration,
    load_calibration: xr::load_calibration,
    set_shoulder_anatomical: xr::set_shoulder_anatomical,
};
fn hands_rt() -> &'static HandsRuntime {
    &HANDS_RT
}

/// OpenXRManager's calibration and switches, as its inline members did them (include/Runtimes/OpenXRManager.hpp,
/// src/Runtimes/OpenXRCalibration.cpp): the state is cvr-xr's.
pub(crate) mod xr {
    use core::sync::atomic::Ordering::Relaxed;
    use cvr_camera::anchor::AnchorVector;
    use cvr_settings::live_controls_ui_state::LiveControlsUiState;
    use cvr_xr::calibration::{
        cvr_xr_calibration, cvr_xr_load_calibration, cvr_xr_save_calibration, cvr_xr_start_auto_calibration,
        CalibrationShared,
    };
    use cvr_xr::switches::SWITCHES;

    extern "C" {
        /// cvr::camera::ReadNeckCameraMount (cvr-rig's rig.rs).
        fn cvr_vrik_read_neck_camera_mount(offset: *mut AnchorVector) -> bool;
        /// cvr-ffi's host.rs: the plugin's main log.
        fn cvr_log_write(text: *const core::ffi::c_char, len: usize);
    }
    fn cal() -> &'static CalibrationShared {
        // SAFETY: a static block, alive for the process.
        unsafe { &*cvr_xr_calibration() }
    }
    pub extern "C" fn set_vr_hand_tracking_mode(mode: i32) {
        SWITCHES.hand_tracking_mode.store(mode, Relaxed);
    }
    pub extern "C" fn request_vr_diag() {
        SWITCHES.log_diag_request.fetch_add(1, Relaxed);
    }
    pub extern "C" fn get_vr_hand_calib(out: *mut f32) {
        for (i, v) in cal().calib.iter().enumerate() {
            // SAFETY: the caller's 14 floats.
            unsafe { *out.add(i) = v.load() };
        }
    }
    /// SetVRHandCalib: the 14 values in the [33..47] slots' order, then valid.
    pub extern "C" fn set_vr_hand_calib(values: *const f32) {
        for (i, v) in cal().calib.iter().enumerate() {
            // SAFETY: the caller's 14 floats.
            v.store(unsafe { *values.add(i) });
        }
        cal().calib_valid.store(1, Relaxed);
    }
    pub extern "C" fn get_calibration_state() -> i32 {
        cal().calib_state.load(Relaxed)
    }
    pub extern "C" fn get_calibration_progress() -> f32 {
        cal().calib_progress.load()
    }
    pub extern "C" fn start_auto_calibration(seconds: f32) {
        cvr_xr_start_auto_calibration(seconds);
    }
    /// The effective offset: the neutral-neck mount plus the stored camera trim.
    pub extern "C" fn get_camera_offset(out: *mut f32) {
        let mut mount = AnchorVector::default();
        // SAFETY: a mount to fill.
        unsafe { cvr_vrik_read_neck_camera_mount(&mut mount) };
        let trim = &cal().cam_bake_offset;
        // SAFETY: the caller's three floats.
        unsafe {
            *out = mount.x + trim[0].load();
            *out.add(1) = mount.y + trim[1].load();
            *out.add(2) = mount.z + trim[2].load();
        }
    }
    pub extern "C" fn clear_camera_offset() {
        for v in &cal().cam_bake_offset {
            v.store(0.0);
        }
    }
    /// BakeCameraOffset: reset to the rig's neutral neck mount, never sample an animated stance.
    pub extern "C" fn bake_camera_offset() {
        clear_camera_offset();
        // SAFETY: plain numbers and flags, assigned whole by the getter.
        let mut controls: LiveControlsUiState = unsafe { core::mem::zeroed() };
        // SAFETY: a snapshot to fill, then applied and saved whole.
        unsafe {
            super::GetLiveControlsUiState(&mut controls);
            controls.xrHeadOffsetX = 0.0;
            controls.xrHeadOffsetY = 0.0;
            controls.xrHeadOffsetZ = 0.0;
            crate::live_controls_ui::SetLiveControlsUiState(&controls, 1);
        }
        cvr_xr_save_calibration();
        let line = "Camera mount reset: neutral neck + 12cm forward (a woman's body 10cm), reference eyes + 10cm up.\n";
        // SAFETY: the text and its length.
        unsafe { cvr_log_write(line.as_ptr().cast(), line.len()) };
    }
    pub extern "C" fn save_calibration() {
        cvr_xr_save_calibration();
    }
    pub extern "C" fn load_calibration() {
        cvr_xr_load_calibration();
    }
    /// SetShoulderAnatomical: the anatomical HMD -> shoulder offsets, then valid.
    pub extern "C" fn set_shoulder_anatomical(rx: f32, ry: f32, rz: f32, lx: f32, ly: f32, lz: f32) {
        for (v, x) in cal().calib_ext.iter().zip([rx, ry, rz, lx, ly, lz]) {
            v.store(x);
        }
        cal().calib_ext_valid.store(1, Relaxed);
    }
    /// GetSharedSlot: the shared slots' block the present keeps, 0 outside it.
    pub extern "C" fn shared_slot(i: i32) -> f32 {
        let p = SWITCHES.shared_hands.load(Relaxed);
        if p.is_null() || !(0..256).contains(&i) {
            return 0.0;
        }
        // SAFETY: the present's 256-slot block.
        unsafe { *p.add(i as usize) }
    }
    pub extern "C" fn set_weapon_aim_enable(enable: i32) {
        SWITCHES.weapon_aim_enable.store(enable, Relaxed);
    }
}

// The overlay's own state and the C++ half's services the panels' tables hand on.
#[allow(non_upper_case_globals)]
extern "C" {
    /// ImGuiOverlay.cpp's: the compact ADS telemetry panel's switch and place, the hand gizmos' switches and scale.
    #[link_name = "?g_showCompactAdsTelemetry@overlay@@3_NA"]
    static mut g_showCompactAdsTelemetry: bool;
    #[link_name = "?g_compactAdsTelemetryX@overlay@@3MA"]
    static mut g_compactAdsTelemetryX: f32;
    #[link_name = "?g_compactAdsTelemetryY@overlay@@3MA"]
    static mut g_compactAdsTelemetryY: f32;
    #[link_name = "?g_drawHandLocator@overlay@@3_NA"]
    static mut g_drawHandLocator: bool;
    #[link_name = "?g_drawHandProxy3D@overlay@@3_NA"]
    static mut g_drawHandProxy3D: bool;
    #[link_name = "?g_drawHandDebugAxes@overlay@@3_NA"]
    static mut g_drawHandDebugAxes: bool;
    #[link_name = "?g_handLocatorScale@overlay@@3MA"]
    static mut g_handLocatorScale: f32;
    /// VrCore.cpp's: the verbose channel, the vehicle's state.
    #[link_name = "?g_verboseLog@@3HC"]
    static mut g_verboseLog: i32;
    #[link_name = "?g_isDriving@@3U?$atomic@_N@std@@A"]
    static g_isDriving: core::sync::atomic::AtomicBool;
    #[link_name = "?g_vehicleState@@3U?$atomic@H@std@@A"]
    static g_vehicleState: core::sync::atomic::AtomicI32;
}
unsafe extern "C" {
    /// The game upscaler's CAS block (xr_manager_services.rs).
    safe fn cvr_cpp_blocks_cas() -> bool;
}

extern "C" {
    /// cvr-rig wheel_grab.rs: the vehicle driven is a motorcycle.
    fn cvr_anim_wheel_mounted_bike() -> bool;
    /// cvr-rig haptics.rs: a haptic event (1 the belt touch) for a hand mask (1 left, 2 right).
    fn cvr_haptics_play(event: i32, hand_mask: i32);
    fn GetLiveControlsUiState(out: *mut LiveControlsUiState);
    fn cvr_rotation_mode_from_flags(physical: i32, tracked: i32, hybrid: i32, head_led: i32) -> i32;
    static CyberpunkVR_RuntimeDiagnostics: i32;
    static CyberpunkVR_BodyYawFollowDeadDeg: f32;
    static CyberpunkVR_DebugBodyFollowOffsetDeg: f32;
    static CyberpunkVR_DebugBodyFollowErrDeg: f32;
}
macro_rules! g {
    ($name:ident) => {{
        // SAFETY: an export of the C++ half, alive for the process.
        #[allow(unused_unsafe)]
        let value = unsafe { core::ptr::read_volatile(&raw const $name) };
        value
    }};
}

/// The overlay's snapshot of the live controls, taken now.
fn ui_state() -> LiveControlsUiState {
    // SAFETY: plain numbers and flags; the C++ half assigns the whole snapshot.
    let mut st: LiveControlsUiState = unsafe { core::mem::zeroed() };
    // SAFETY: a snapshot to fill.
    unsafe { GetLiveControlsUiState(&mut st) };
    st
}
/// Applied and saved, as the panel saves.
fn persist(st: &LiveControlsUiState) {
    // SAFETY: a whole snapshot.
    unsafe { crate::live_controls_ui::SetLiveControlsUiState(st, 1) };
}

/// The baked wrist euler base (Runtimes/WristBase.hpp): the calibration's wrist sliders are offsets from it.
const WRIST_BASE: [f32; 6] = [0.0, -90.0, -21.0, -180.0, -90.0, -15.0];

/// The hands panel's own state (statics of the C++ panel): the tracking switch and the calibration sliders.
struct Hands {
    tracking: bool,
    scale_r: f32,
    scale_l: f32,
    height_r: f32,
    height_l: f32,
    swing_r: f32,
    swing_l: f32,
    pole_r: f32,
    pole_l: f32,
    w_rp: f32,
    w_ry: f32,
    w_rr: f32,
    w_lp: f32,
    w_ly: f32,
    w_lr: f32,
    cal_dirty: bool,
}
static HANDS: Mutex<Hands> = Mutex::new(Hands {
    tracking: true, // default ON -- the backend's hand tracking mode also starts at 4
    scale_r: 1.0,
    scale_l: 1.0,
    height_r: 0.0,
    height_l: 0.0,
    swing_r: 1.0,
    swing_l: 1.0,
    pole_r: 0.0,
    pole_l: 0.0,
    w_rp: 0.0,
    w_ry: 0.0,
    w_rr: 0.0,
    w_lp: 0.0,
    w_ly: 0.0,
    w_lr: 0.0,
    cal_dirty: false,
});

/// Combo index -> stored minimum tier: Never (-1), Tier 2+ (1), Tier 3+ (2), Tier 4+ (3), Tier 5 (4).
const TIER_VALUES: [i32; 5] = [-1, 1, 2, 3, 4];

/// One cutscene-suspension combo; `vehicle` picks the field.
fn scene_suspend_control(
    st: &mut LiveControlsUiState,
    vehicle: bool,
    label: &str,
    id: &str,
    labels: &[&core::ffi::CStr],
    fallback: i32,
    help: &core::ffi::CStr,
) {
    let tier = if vehicle {
        st.xrVehicleCutsceneSuspendTier
    } else {
        st.xrCutsceneSuspendTier
    };
    let mut idx = TIER_VALUES
        .iter()
        .position(|&v| v == tier)
        .map_or(fallback, |i| i as i32);
    if ui::combo_str(&format!("{label}{id}"), &mut idx, labels) {
        let value = TIER_VALUES[idx as usize];
        if vehicle {
            st.xrVehicleCutsceneSuspendTier = value;
        } else {
            st.xrCutsceneSuspendTier = value;
        }
        persist(st);
    }
    if ui::is_item_hovered() {
        ui::set_tooltip(c"%s", &[Arg::S(help.as_ptr())]);
    }
}

/// DrawVRHandsControls: everything that used to live only in the desktop CET window; values reach the arm IK through
/// the manager. The defaults mirror the plugin's baked calibration, so the rig behaves the same before anything is
/// Body, roomscale, calibration, manual IK, full-body tracking, and face tracking (Page 2: BODY).
fn draw_body_page(st: &mut LiveControlsUiState) -> bool {
    let rt = hands_rt();
    let mut changed = false;

    if ui::collapsing_header(c"BODY & ROOMSCALE", DEFAULT_OPEN) {
        let mut hands_only = st.xrBodyHandsOnly != 0;
        if ui::checkbox(c"Hands only (hide the body)", &mut hands_only) {
            st.xrBodyHandsOnly = hands_only as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Draw only your hands: the rest of the body and all clothing are hidden,\nthe arms are cut at the wrists. The tactical belt and the weapons\nhanging in their holsters stay visible.");
        let mut roomscale = st.xrRoomscaleMovement != 0;
        if ui::checkbox(c"Roomscale movement", &mut roomscale) {
            st.xrRoomscaleMovement = roomscale as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Move the player capsule with physical horizontal head movement.\nUses native collision/steps and preserves stick or WASD movement.\nSuspended in menus, vehicles and scripted movement.");
        // cvr::body::RotationMode: Off, HeadCone, Tracked, Hybrid, HeadLed.
        // SAFETY: Rust's own function under its C name.
        let mut mode = unsafe {
            cvr_rotation_mode_from_flags(
                st.xrPhysicalBodyRotation,
                st.xrTrackedBodyRotation,
                st.xrHybridBodyRotation,
                st.xrHeadLedBodyRotation,
            )
        };
        ui::set_next_item_width(410.0);
        if ui::combo(
            c"Body rotation",
            &mut mode,
            &[
                c"Stick / snap only",
                c"Head + free-look cone",
                c"HMD + controllers",
                c"Hybrid",
                c"Head-led (default)",
            ],
        ) {
            st.xrPhysicalBodyRotation = (mode == 1) as i32;
            st.xrTrackedBodyRotation = (mode == 2) as i32;
            st.xrHybridBodyRotation = (mode == 3) as i32;
            st.xrHeadLedBodyRotation = (mode == 4) as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Head-led: the body stays while the head looks within 10 degrees, then turns\nto the head at 300 deg/s; looking down (past 30 degrees) it stays until 70 degrees. No controllers.\nHybrid: the head cone upright, HMD + controllers looking down or bent.\nHMD + controllers always disables the body cones. Missing tracking holds heading.");
        let tracked_body = mode == 2;
        let hybrid_body = mode == 3;
        let body_rot = mode != 0;
        scene_suspend_control(
            st,
            false,
            "Suspend VRIK in cutscenes (on foot)",
            "##cutsceneSuspend",
            &[
                c"Never (VRIK always on)",
                c"Staged scenes and up (Tier 2+)",
                c"Tier 3 and up  [default]",
                c"Cinematics (Tier 4+)",
                c"Full cinematics only (Tier 5)",
            ],
            2,
            c"Applies only on foot. VRIK yields to the scene animation at or above this tier.\nThe vehicle threshold is configured separately below.",
        );
        scene_suspend_control(
            st,
            true,
            "Suspend VRIK in cutscenes (vehicle)",
            "##cutsceneSuspendVehicle",
            &[
                c"Never (VRIK always on)",
                c"Staged scenes and up (Tier 2+)",
                c"Tier 3 and up",
                c"Cinematics (Tier 4+)  [default]",
                c"Full cinematics only (Tier 5)",
            ],
            3,
            c"Applies in vehicles, including passenger window combat.\nVRIK yields to the scene animation at or above this tier. Never keeps VRIK enabled.",
        );
        {
            let mut comfort = st.xrSceneCamComfortDeg;
            if ui::slider_float(
                c"Scene camera smoothing",
                &mut comfort,
                0.0,
                45.0,
                c"%.0f deg",
            ) {
                st.xrSceneCamComfortDeg = comfort;
                persist(st);
                changed = true;
            }
            ui::tooltip(c"While a scene drives the camera, its turning within this angle does not\nturn the view; past it the view eases after the scene camera. Cuts still switch at once.\n0 = the scene camera exactly as the game moves it. Default: 30 degrees.");
        }
        ui::begin_disabled(!body_rot || tracked_body);
        let mut cone = st.xrBodyFreeLookDeg;
        if ui::slider_float(c"Free-look cone", &mut cone, 0.0, 60.0, c"%.0f deg") {
            st.xrBodyFreeLookDeg = cone;
            persist(st);
            changed = true;
        }
        tooltip_allow_disabled(c"How far your head may turn before the body starts coming around.\nThe body settles toward the centre, then restores the full free-look zone.\nDefault: 10 degrees. Hybrid uses this value while looking ahead.");
        ui::end_disabled();
        ui::begin_disabled(mode != 1);
        let mut down_cone = st.xrBodyFreeLookDownDeg;
        if ui::slider_float(
            c"Free-look cone when looking down",
            &mut down_cone,
            0.0,
            90.0,
            c"%.0f deg",
        ) {
            st.xrBodyFreeLookDownDeg = down_cone;
            persist(st);
            changed = true;
        }
        tooltip_allow_disabled(c"Extra room to reach chest-mounted items.\nBlends in from 10 to 30 degrees of downward head tilt.\nNever narrows the normal cone; set the same value to disable widening.");
        let mut swim_cone = st.xrBodyFreeLookSwimDeg;
        if ui::slider_float(
            c"Free-look cone in water",
            &mut swim_cone,
            0.0,
            90.0,
            c"%.0f deg",
        ) {
            st.xrBodyFreeLookSwimDeg = swim_cone;
            persist(st);
            changed = true;
        }
        tooltip_allow_disabled(c"One fixed cone on the surface and underwater.\nLooking down and physical bending do not widen it. Default: 5 degrees.");
        ui::end_disabled();
        if tracked_body {
            ui::text_disabled(
                c"Body free-look cones are disabled in HMD + controllers mode.",
                &[],
            );
        }
        if hybrid_body {
            ui::text_disabled(
                c"Hybrid: head cone upright; HMD + controllers when looking down or bending.",
                &[],
            );
        }
        let mut radius_cm = st.xrBodyMoveRadius * 100.0;
        if ui::slider_float(
            c"Body movement free zone",
            &mut radius_cm,
            0.0,
            15.0,
            c"%.1f cm",
        ) {
            st.xrBodyMoveRadius = radius_cm * 0.01;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Small physical head movements leave the body in place.\nOutside this zone the body follows smoothly; camera tracking remains immediate.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"CALIBRATION", DEFAULT_OPEN) {
        let c_state = (rt.get_calibration_state)();
        if c_state == 1 {
            let prog = (rt.get_calibration_progress)();
            ui::text_colored(
                [1.0, 0.9, 0.3, 1.0],
                c"AUTO-CALIBRATING: stretch arms STRAIGHT OUT to the sides, stand straight facing forward. Hold for %.1fs (%.0f%%).",
                &[
                    Arg::F(((1.0 - prog) * 4.0) as f64),
                    Arg::F((prog * 100.0) as f64),
                ],
            );
            ui::progress_bar(prog, 280.0, 0.0);
        } else {
            if ui::button_sized(c"Start Auto-Calibration (T-pose, 4s)", 280.0, 0.0) {
                (rt.start_auto_calibration)(4.0);
            }
            ui::tooltip(c"Press once, then stretch BOTH hands OUT to the sides at shoulder height\nand stand straight facing forward. The mod measures the controller\npositions, computes shoulder pivots + arm scale, and saves vrik_calibration.ini.");
            if c_state == 2 {
                ui::same_line();
                ui::text_colored([0.4, 1.0, 0.4, 1.0], c"Saved.", &[]);
            }
        }
        if ui::button_sized(c"Reset camera to neck", 180.0, 0.0) {
            (rt.bake_camera_offset)();
        }
        ui::tooltip(c"Uses the neutral neck, 12 cm forward (10 for a woman's body) and 10 cm above reference eyes.\nResets camera trims; no stance, head direction or Bake measurement is needed.");
        ui::same_line();
        if ui::button_sized(c"Clear trim##cambake", 90.0, 0.0) {
            (rt.clear_camera_offset)();
            (rt.save_calibration)();
        }
        ui::tooltip(c"Clears any saved camera mount trim back to zero.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"MANUAL IK CALIBRATION", 0) {
        let mut h = HANDS.lock().unwrap_or_else(|p| p.into_inner());
        let wb = WRIST_BASE;
        if !ui::is_any_item_active() {
            let mut c = [0.0f32; 14];
            (rt.get_vr_hand_calib)(c.as_mut_ptr());
            (h.scale_r, h.scale_l, h.height_r, h.height_l) = (c[0], c[1], c[2], c[3]);
            (h.swing_r, h.swing_l, h.pole_r, h.pole_l) = (c[4], c[5], c[6], c[7]);
            (h.w_rp, h.w_ry, h.w_rr) = (c[8] - wb[0], c[9] - wb[1], c[10] - wb[2]);
            (h.w_lp, h.w_ly, h.w_lr) = (c[11] - wb[3], c[12] - wb[4], c[13] - wb[5]);
        }
        let mut cal_changed = false;
        cal_changed |= ui::slider_float(c"Reach scale R", &mut h.scale_r, 0.80, 1.30, c"%.3f");
        cal_changed |= ui::slider_float(c"Reach scale L", &mut h.scale_l, 0.80, 1.30, c"%.3f");
        cal_changed |= ui::slider_float(c"Height R", &mut h.height_r, -0.20, 0.50, c"%.3f m");
        cal_changed |= ui::slider_float(c"Height L", &mut h.height_l, -0.20, 0.50, c"%.3f m");
        cal_changed |= ui::slider_float(c"Elbow swing R", &mut h.swing_r, -3.0, 3.0, c"%.2f");
        cal_changed |= ui::slider_float(c"Elbow swing L", &mut h.swing_l, -3.0, 3.0, c"%.2f");
        cal_changed |= ui::slider_float(c"Elbow pole R", &mut h.pole_r, -180.0, 180.0, c"%.1f deg");
        cal_changed |= ui::slider_float(c"Elbow pole L", &mut h.pole_l, -180.0, 180.0, c"%.1f deg");
        ui::separator();
        ui::text_unformatted(c"Wrist rotation offset (palm/finger alignment, deg)");
        cal_changed |= ui::slider_float(c"Wrist R pitch", &mut h.w_rp, -180.0, 180.0, c"%.1f");
        cal_changed |= ui::slider_float(c"Wrist R yaw", &mut h.w_ry, -180.0, 180.0, c"%.1f");
        cal_changed |= ui::slider_float(c"Wrist R roll", &mut h.w_rr, -180.0, 180.0, c"%.1f");
        cal_changed |= ui::slider_float(c"Wrist L pitch", &mut h.w_lp, -180.0, 180.0, c"%.1f");
        cal_changed |= ui::slider_float(c"Wrist L yaw", &mut h.w_ly, -180.0, 180.0, c"%.1f");
        cal_changed |= ui::slider_float(c"Wrist L roll", &mut h.w_lr, -180.0, 180.0, c"%.1f");
        let load = ui::button(c"Load");
        ui::tooltip(c"Reload arm calibration from vrik_calibration.ini.");
        ui::same_line();
        if ui::button(c"Reset Defaults") {
            (h.scale_r, h.scale_l, h.height_r, h.height_l) = (1.0, 1.0, 0.0, 0.0);
            (h.swing_r, h.swing_l, h.pole_r, h.pole_l) = (1.0, 1.0, 0.0, 0.0);
            (h.w_rp, h.w_ry, h.w_rr, h.w_lp, h.w_ly, h.w_lr) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            (rt.set_shoulder_anatomical)(0.14, -0.17, 0.05, -0.14, -0.17, 0.05);
            cal_changed = true;
        }
        ui::tooltip(c"Reset arm reach, elbow, shoulder, and wrist offsets back to defaults.");
        if cal_changed {
            let calib = [
                h.scale_r, h.scale_l, h.height_r, h.height_l,
                h.swing_r, h.swing_l, h.pole_r, h.pole_l,
                wb[0] + h.w_rp, wb[1] + h.w_ry, wb[2] + h.w_rr,
                wb[3] + h.w_lp, wb[4] + h.w_ly, wb[5] + h.w_lr,
            ];
            (rt.set_vr_hand_calib)(calib.as_ptr());
            h.cal_dirty = true;
        }
        if h.cal_dirty && !ui::is_any_item_active() {
            (rt.save_calibration)();
            h.cal_dirty = false;
        }
        if load {
            (rt.load_calibration)();
        }
        ui::rec_section_end();
    }

    fbt_settings(&CONTROLS_RT);
    face_tracking_settings();
    changed
}

/// Hand physics, finger tracking, and weapon grip offsets (Page 3: HANDS).
fn draw_hands_page(st: &mut LiveControlsUiState) -> bool {
    let mut changed = false;

    if ui::collapsing_header(c"HAND PHYSICS", DEFAULT_OPEN) {
        let mut collision = st.xrHandCollision != 0;
        if ui::checkbox(c"Hand collision", &mut collision) {
            st.xrHandCollision = collision as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Hands and arms stop at the body and at each other.\nEmpty hands also stop at walls and furniture (static world geometry).\nOnly the drawn arm stops; your real hand does not.");
        let mut collision_vehicle = st.xrHandCollisionVehicle != 0;
        if ui::checkbox(c"Hand collision in vehicles", &mut collision_vehicle) {
            st.xrHandCollisionVehicle = collision_vehicle as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Seated, hands stop at the car's cabin, the body and each other.\nA hand on the wheel is never stopped.");
        let mut hand_push = st.xrHandPush != 0;
        if ui::checkbox(c"Hands push loose objects", &mut hand_push) {
            st.xrHandPush = hand_push as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"An empty hand clear of the body shoves bottles, crates and the like, and a hand pressed\nagainst a light prop knocks that one prop loose. Never in a vehicle.\nExperimental: turn it off if the player is ever thrown about.");
        let mut prop_grab = st.xrPropGrab != 0;
        if ui::checkbox(c"Pick up small objects", &mut prop_grab) {
            st.xrPropGrab = prop_grab as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Squeeze the grip at a loose object to carry it, let go to drop or throw it. One hand lifts\nabout 6 kg, two about 30, and the other hand can take it over.\nExperimental: turn it off if the player is ever thrown about.");
        let mut carry_picture = st.xrCarryPicture != 0;
        if ui::checkbox(c"Carried objects stick to the hand", &mut carry_picture) {
            st.xrCarryPicture = carry_picture as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Draws a carried thing on the hand in the same frame, while its body follows in the physics.\nAgainst a wall the picture goes back to the body. Off: the picture is on the body, and trails a swing.");
        let mut lead_ms = st.xrCarryLead * 1000.0;
        if ui::slider_float(c"Carried objects lead the hand (ms)", &mut lead_ms, 0.0, 100.0, c"%.0f") {
            st.xrCarryLead = lead_ms * 0.001;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"Physics reaches the screen after the hand does. Raise it until a thing swung fast stops trailing the hand,\nlower it if it runs ahead when the hand stops.");
        let mut contact_cm = st.xrContactMargin * 100.0;
        if ui::slider_float(c"Distance kept from surfaces (cm)", &mut contact_cm, 0.0, 5.0, c"%.1f") {
            st.xrContactMargin = contact_cm * 0.01;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"The game's collision is simpler and often smaller than what is drawn. More distance keeps\nhands and fingers out of the mesh, and makes them stop a little before they touch.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"FINGER TRACKING", DEFAULT_OPEN) {
        changed |= checkbox_int(c"Enable finger tracking", &mut st.xrFingerBones);
        ui::tooltip(c"Each of V's fingers follows your own, from hand tracking (finger-tracking gloves, Index controllers).\nTurning it on applies at the next game start. Off: finger poses from the buttons.");
        ui::begin_disabled(st.xrFingerBones == 0);
        changed |= checkbox_int(
            c"Grip input from finger position instead of the sensor",
            &mut st.xrGripFromFingers,
        );
        tooltip_allow_disabled(c"The grip is a fist or a thumbs-up, from the fingers' position,\nnot the controller's grip sensor: a relaxed hand never grips.");
        changed |= checkbox_int(c"Enable finger spread", &mut st.xrFingerSpreadOn);
        tooltip_allow_disabled(c"V's fingers also spread sideways as yours do.\nOff: the fingers only bend, from the curl.");
        ui::begin_disabled(st.xrFingerSpreadOn == 0);
        changed |= ui::slider_float(c"Finger spread", &mut st.xrFingerSpread, 0.0, 2.0, c"%.2fx");
        tooltip_allow_disabled(
            c"V's fingers spread sideways as yours do.\n0: off, the fingers only curl. 1: default.",
        );
        ui::end_disabled();
        ui::end_disabled();
        ui::rec_section_end();
    }

    draw_weapon_grip_section();
    changed
}

/// touched.
#[no_mangle]
pub extern "C" fn cvr_draw_vr_hands_controls() {
    let mut st = ui_state();
    let _ = draw_body_page(&mut st);
    let _ = draw_hands_page(&mut st);
}

#[cfg(not(test))]
extern "C" {
    fn cvr_weapon_grip_ui_get(
        out_name: *mut core::ffi::c_char,
        name_cap: usize,
        out_weapon: *mut f32,
        out_global: *mut f32,
        out_live_err: *mut f32,
        out_flags: *mut i32,
    );
    fn cvr_weapon_grip_ui_set_weapon(
        gun_pitch: f32,
        gun_yaw: f32,
        gun_roll: f32,
        side_mm: f32,
        fwd_mm: f32,
        up_mm: f32,
    );
    fn cvr_weapon_grip_ui_set_global(
        pitch: f32,
        yaw: f32,
        roll: f32,
        side_mm: f32,
        fwd_mm: f32,
        up_mm: f32,
    );
    fn cvr_weapon_grip_ui_action(action: i32);
}

#[cfg(test)]
unsafe fn cvr_weapon_grip_ui_get(
    _: *mut core::ffi::c_char,
    _: usize,
    _: *mut f32,
    _: *mut f32,
    _: *mut f32,
    _: *mut i32,
) {}
#[cfg(test)]
unsafe fn cvr_weapon_grip_ui_set_weapon(_: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
#[cfg(test)]
unsafe fn cvr_weapon_grip_ui_set_global(_: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
#[cfg(test)]
unsafe fn cvr_weapon_grip_ui_action(_: i32) {}

fn controller_profile_label(id: i32) -> &'static core::ffi::CStr {
    match id {
        1 => c"Oculus / Meta Touch",
        2 => c"Valve Index",
        3 => c"HTC Vive",
        4 => c"WMR Motion",
        5 => c"Pico",
        6 => c"Steam Frame",
        7 => c"OpenXR Simple",
        _ => c"Default / Simulator",
    }
}

/// In-headset VR Weapon Grip Adjustment panel: per-weapon 6-DOF gun-local alignment
/// (Gun Pitch/Yaw/Roll + 3D Grip Pivot Offset Side/Forward/Up mm), live hardware-independent barrel
/// angle readout + one-click Auto-Align Barrel, and symmetric Global Firearm Grip Trim.
fn draw_weapon_grip_section() {
    ui::separator();
    ui::text_unformatted(c"Weapon Grip Adjustment (Gun-local 6-DOF, per weapon & global)");

    let mut name_buf = [0 as core::ffi::c_char; 96];
    let mut w = [0.0f32; 6];
    let mut g = [0.0f32; 6];
    let mut err = [0.0f32; 3];
    let mut flags = [0i32; 4];
    // SAFETY: calls exported FFI snapshot function in cvr-ffi with valid stack buffers.
    unsafe {
        cvr_weapon_grip_ui_get(
            name_buf.as_mut_ptr(),
            name_buf.len(),
            w.as_mut_ptr(),
            g.as_mut_ptr(),
            err.as_mut_ptr(),
            flags.as_mut_ptr(),
        );
    }
    let has_weapon = flags[0] != 0;
    let has_both = (flags[1] & 2) != 0;
    let editing_left = (flags[1] & 4) != 0;
    let live_err_ok = flags[2] != 0;
    let ctrl_id = flags[3];

    ui::text(
        c"Controller profile: %s",
        &[Arg::S(controller_profile_label(ctrl_id).as_ptr())],
    );

    if has_weapon {
        ui::text(c"Held weapon: %s", &[Arg::S(name_buf.as_ptr())]);
        if has_both {
            ui::same_line();
            let switch_lbl = if editing_left { c"Right Hand##wg_hand" } else { c"Left Hand##wg_hand" };
            if ui::button(switch_lbl) {
                // SAFETY: switches dual-wield active hand in cvr-ffi.
                unsafe { cvr_weapon_grip_ui_action(5) };
            }
        }
        if live_err_ok {
            ui::text(
                c"Barrel vs bare hand: pitch %+.1f  yaw %+.1f  roll %+.1f deg",
                &[Arg::F(err[0] as f64), Arg::F(err[1] as f64), Arg::F(err[2] as f64)],
            );
        }
        let mut w_changed = false;
        w_changed |= ui::slider_float(c"Gun Pitch (up/down)##wg_p", &mut w[0], -60.0, 60.0, c"%.1f deg");
        w_changed |= ui::slider_float(c"Gun Yaw (left/right)##wg_y", &mut w[1], -60.0, 60.0, c"%.1f deg");
        w_changed |= ui::slider_float(c"Gun Roll (cant)##wg_r", &mut w[2], -60.0, 60.0, c"%.1f deg");
        w_changed |= ui::slider_float(c"Grip Side##wg_sx", &mut w[3], -80.0, 80.0, c"%.0f mm");
        w_changed |= ui::slider_float(c"Grip Forward##wg_fy", &mut w[4], -80.0, 80.0, c"%.0f mm");
        w_changed |= ui::slider_float(c"Grip Up##wg_uz", &mut w[5], -80.0, 80.0, c"%.0f mm");
        if w_changed {
            // SAFETY: updates mutex-guarded state in cvr-ffi.
            unsafe { cvr_weapon_grip_ui_set_weapon(w[0], w[1], w[2], w[3], w[4], w[5]) };
        }
        if live_err_ok && ui::button(c"Auto-Align Barrel##wg_auto") {
            // SAFETY: queues auto-align action in cvr-ffi.
            unsafe { cvr_weapon_grip_ui_action(1) };
        }
        if live_err_ok {
            ui::same_line();
        }
        if ui::button(c"Reset Weapon##wg_rst") {
            // SAFETY: resets current weapon grip in cvr-ffi.
            unsafe { cvr_weapon_grip_ui_action(2) };
        }
        ui::same_line();
        if ui::button(c"Save Grip##wg_save") {
            // SAFETY: flushes grip config to disk in cvr-ffi.
            unsafe { cvr_weapon_grip_ui_action(4) };
        }
    } else {
        ui::text_unformatted(c"Draw a weapon to tune its per-weapon 6-DOF grip alignment.");
    }

    ui::separator();
    ui::text_unformatted(c"Global Firearm Grip Trim (all firearms, L/R symmetric, leaves bare hands intact)");
    let mut g_changed = false;
    g_changed |= ui::slider_float(c"Global Gun Pitch##gg_p", &mut g[0], -45.0, 45.0, c"%.1f deg");
    g_changed |= ui::slider_float(c"Global Gun Yaw##gg_y", &mut g[1], -45.0, 45.0, c"%.1f deg");
    g_changed |= ui::slider_float(c"Global Gun Roll##gg_r", &mut g[2], -45.0, 45.0, c"%.1f deg");
    g_changed |= ui::slider_float(c"Global Grip Side##gg_sx", &mut g[3], -80.0, 80.0, c"%.0f mm");
    g_changed |= ui::slider_float(c"Global Grip Forward##gg_fy", &mut g[4], -80.0, 80.0, c"%.0f mm");
    g_changed |= ui::slider_float(c"Global Grip Up##gg_uz", &mut g[5], -80.0, 80.0, c"%.0f mm");
    if g_changed {
        // SAFETY: updates global firearm trim in cvr-ffi.
        unsafe { cvr_weapon_grip_ui_set_global(g[0], g[1], g[2], g[3], g[4], g[5]) };
    }
    if ui::button(c"Reset Global Trim##gg_rst") {
        // SAFETY: resets global firearm trim in cvr-ffi.
        unsafe { cvr_weapon_grip_ui_action(3) };
    }
}

// ---- the stereo panel ----------------------------------------------------------------------------------------------

/// What the stereo panel keeps of the overlay's own (the compact ADS telemetry panel's switch and place).
#[repr(C)]
pub struct StereoRuntime {
    show_compact_ads_telemetry: *mut bool,
    compact_ads_telemetry_x: *mut f32,
    compact_ads_telemetry_y: *mut f32,
}
// SAFETY: the table holds addresses of the overlay's statics.
unsafe impl Sync for StereoRuntime {}
static STEREO_RT: StereoRuntime = StereoRuntime {
    show_compact_ads_telemetry: &raw mut g_showCompactAdsTelemetry,
    compact_ads_telemetry_x: &raw mut g_compactAdsTelemetryX,
    compact_ads_telemetry_y: &raw mut g_compactAdsTelemetryY,
};

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_StereoModuleLoaded: i32;
    static mut CyberpunkVR_StereoLog: i32;
    static mut CyberpunkVR_StereoSubmit: i32;
    static mut CyberpunkVR_StereoEyeMaxAgeMs: u32;
    static CyberpunkVR_DebugVrcamEyeAgeMs: u32;
    static CyberpunkVR_DebugStereoEyeSubmits: u64;
    static mut CyberpunkVR_StableCopy: i32;
    static mut CyberpunkVR_StableFromTonemap: i32;
    static CyberpunkVR_DebugStableCopies: u64;
    static CyberpunkVR_DebugStableSkips: u64;
    static CyberpunkVR_VrcamDlss: i32;
    static mut CyberpunkVR_ForceVrcamCam: u32;
    static CyberpunkVR_VrcamEnabled: u32;
    static mut CyberpunkVR_MirrorOutput: u32;
    static CyberpunkVR_DebugVrcamNodeHits: u64;
    static CyberpunkVR_DebugMirrorRtvHits: u64;
    static CyberpunkVR_MainIsRightEye: i32;
    static CyberpunkVR_DebugMainProjYY: f32;
    static CyberpunkVR_DebugMainCamFov: f32;
    static CyberpunkVR_MainAdsZoomFactor: f32;
    static CyberpunkVR_DebugVrcamWantFov: f32;
    static CyberpunkVR_DebugVrcamBaseFov: f32;
    static mut CyberpunkVR_ProfEnable: i32;
    static CyberpunkVR_ProfFrameMs: f64;
    static CyberpunkVR_ProfDispMainMs: f64;
    static CyberpunkVR_ProfDispVrcamMs: f64;
    static CyberpunkVR_ProfDispMainNodes: u32;
    static CyberpunkVR_ProfDispVrcamNodes: u32;
    static CyberpunkVR_DebugViewKeyMainNodes: u64;
    static CyberpunkVR_DebugViewKeyOtherNodes: u64;
    fn CyberpunkVR_SetVrcamEnabled(on: u32);
    fn CyberpunkVR_VrcamComponentName() -> *const core::ffi::c_char;
    fn CyberpunkVR_VrcamCameraName() -> *const core::ffi::c_char;
    fn CyberpunkVR_ProfDumpNodes();
    fn CyberpunkVR_ProfSnapshotNodes(
        rva: *mut u32,
        msv: *mut f64,
        msm: *mut f64,
        cv: *mut u32,
        cm: *mut u32,
        maxn: i32,
    ) -> i32;
    fn CyberpunkVR_ProfNodeName(rva: u32) -> *const core::ffi::c_char;
}
macro_rules! s {
    ($name:ident, $value:expr) => {{
        let value = $value;
        // SAFETY: as g!.
        #[allow(unused_unsafe)]
        unsafe {
            core::ptr::write_volatile(&raw mut $name, value)
        }
    }};
}
fn diagnostics() -> bool {
    g!(CyberpunkVR_RuntimeDiagnostics) != 0
}

/// DrawStereoControls: three questions reported separately, because each fails on its own -- is the second view
/// rendering, did a colour frame come from it, did it reach the headset; then the switches.
#[no_mangle]
pub extern "C" fn cvr_draw_stereo_controls() {
    if g!(CyberpunkVR_StereoModuleLoaded) == 0 {
        ui::text_colored([1.0, 0.55, 0.35, 1.0], c"Stereo module not installed.", &[]);
        ui::text_wrapped(
            c"The engine hooks did not load, so everything below is inert and the headset is on the plain mono path. Either CyberpunkVR_StereoModuleEnable is 0, or bin\\x64\\vrport_nostereo.txt exists. See the \"Stereo:\" line in cyberpunkvrport.log.",
            &[],
        );
        return;
    }
    let eye_age = g!(CyberpunkVR_DebugVrcamEyeAgeMs);
    let eye_ever_produced = eye_age != 0xFFFF_FFFF;
    let eye_fresh = eye_ever_produced && eye_age <= g!(CyberpunkVR_StereoEyeMaxAgeMs);
    let submit_on = g!(CyberpunkVR_StereoSubmit) != 0;
    // Which eye VRCAM lands in is CyberpunkVR_MainIsRightEye's to decide, so the wording is derived.
    let (vrcam_eye, main_eye) = if g!(CyberpunkVR_MainIsRightEye) != 0 {
        (c"LEFT", c"RIGHT")
    } else {
        (c"RIGHT", c"LEFT")
    };

    // Under engine stereo the engine renders both eyes: the VRCAM eye's freshness says nothing about the headset (it
    // read "no second eye" in gameplay with both eyes rendered).
    let engine = crate::engine_stereo::enabled();
    if engine {
        ui::text_colored([0.45, 0.9, 0.5, 1.0], c"Stereo active  (engine stereo: the engine renders both eyes)", &[]);
    } else if submit_on && eye_fresh {
        ui::text_colored(
            [0.45, 0.9, 0.5, 1.0],
            c"Stereo active  (%s = VRCAM, %s = MAIN)",
            &[Arg::S(vrcam_eye.as_ptr()), Arg::S(main_eye.as_ptr())],
        );
    } else if submit_on {
        ui::text_colored(
            [1.0, 0.8, 0.35, 1.0],
            c"No second eye right now -> both eyes get MAIN (mono)",
            &[],
        );
        ui::text_disabled(c"Expected in menus and while loading. If it stays here in gameplay: the VRCAM component is off, or vrcam.json names a camera the player entity does not carry.", &[]);
    } else {
        ui::text_disabled(c"Stereo submit off -> both eyes get MAIN (mono)", &[]);
    }
    if !engine && diagnostics() {
        if eye_ever_produced {
            ui::text_disabled(
                c"vrcam eye age %u ms  (stale over %u)   eye submits %llu",
                &[
                    Arg::U(eye_age as u64),
                    Arg::U(g!(CyberpunkVR_StereoEyeMaxAgeMs) as u64),
                    Arg::U(g!(CyberpunkVR_DebugStereoEyeSubmits)),
                ],
            );
        } else {
            ui::text_disabled(c"vrcam eye: never produced a frame", &[]);
        }
    }
    ui::separator();

    let mut submit = submit_on;
    let submit_label = cvr_crt::format(c"Send VRCAM to the %s EYE", &[Arg::S(vrcam_eye.as_ptr())]);
    if ui::checkbox(&submit_label, &mut submit) {
        s!(CyberpunkVR_StereoSubmit, submit as i32);
    }
    if ui::is_item_hovered() {
        ui::set_tooltip(
            c"Off = the old behaviour, MAIN duplicated into both eyes.\nOn = the %s eye gets the VRCAM view's own final colour --\nthe same image the desktop mirror shows -- re-encoded to the\nswapchain's sRGB format and scaled to the eye size.",
            &[Arg::S(vrcam_eye.as_ptr())],
        );
    }
    // No separate capture switch: the submit path drives the eye capture from the checkbox above.
    if diagnostics() {
        ui::text_disabled(
            c"snapshot copies %llu   skips %llu   vrcam RTV hits %llu",
            &[
                Arg::U(g!(CyberpunkVR_DebugStableCopies)),
                Arg::U(g!(CyberpunkVR_DebugStableSkips)),
                Arg::U(g!(CyberpunkVR_DebugMirrorRtvHits)),
            ],
        );
    }

    let mut max_age = g!(CyberpunkVR_StereoEyeMaxAgeMs) as i32;
    if ui::slider_int(c"Eye staleness limit (ms)", &mut max_age, 33, 1000) {
        s!(CyberpunkVR_StereoEyeMaxAgeMs, max_age as u32);
    }
    if ui::is_item_hovered() {
        ui::set_tooltip(
            c"How long the last VRCAM frame stays usable. Past this the %s\neye falls back to MAIN -- one eye frozen while the other moves\nis far worse to look at than mono.",
            &[Arg::S(vrcam_eye.as_ptr())],
        );
    }

    ui::separator();
    // Read-only on purpose: VRCAM's upscaler mirrors MAIN's, decided at graph build from MAIN's own flags.
    ui::text_disabled(
        c"VRCAM DLSS: %s  (follows MAIN's upscaler, no switch)",
        &[Arg::S(if g!(CyberpunkVR_VrcamDlss) != 0 {
            c"ON".as_ptr()
        } else {
            c"off".as_ptr()
        })],
    );
    ui::tooltip(c"On whenever MAIN is upscaling with DLSS: vrcam gets its own\nStreamline viewport and renders below its target.\nOff for DLAA / TAA / no upscaler. Change it in the game's\ngraphics settings, not here.");
    let mut force_cam = g!(CyberpunkVR_ForceVrcamCam) != 0;
    if ui::checkbox(
        c"Match VRCAM projection to MAIN  (fov / zoom / near / far)",
        &mut force_cam,
    ) {
        s!(CyberpunkVR_ForceVrcamCam, force_cam as u32);
    }

    ui::separator();
    // The RTT component's isEnabled through the game's RTTI: off stops the engine rendering the second view at all.
    let mut vrcam_on = g!(CyberpunkVR_VrcamEnabled) != 0;
    if ui::checkbox(
        c"VRCAM component  (RTTI Toggle: force ON/OFF)",
        &mut vrcam_on,
    ) {
        // SAFETY: the C++ half's switch.
        unsafe { CyberpunkVR_SetVrcamEnabled(vrcam_on as u32) };
    }
    // SAFETY: names kept for the process.
    let (component, camera) = unsafe {
        (
            CyberpunkVR_VrcamComponentName(),
            CyberpunkVR_VrcamCameraName(),
        )
    };
    ui::text_disabled(
        c"component %s   camera %s",
        &[Arg::S(component), Arg::S(camera)],
    );
    if diagnostics() {
        ui::text_disabled(
            c"view nodes: main %llu   other %llu   vrcam %llu",
            &[
                Arg::U(g!(CyberpunkVR_DebugViewKeyMainNodes)),
                Arg::U(g!(CyberpunkVR_DebugViewKeyOtherNodes)),
                Arg::U(g!(CyberpunkVR_DebugVrcamNodeHits)),
            ],
        );
    }

    // A second swapchain and window mirroring the VRCAM eye (for OBS / desktop preview); a copy per frame.
    let mut mirror_on = g!(CyberpunkVR_MirrorOutput) != 0;
    if ui::checkbox(
        c"VRCAM Mirror  (separate window, for capture)",
        &mut mirror_on,
    ) {
        s!(CyberpunkVR_MirrorOutput, mirror_on as u32);
    }

    // Weapon ADS is not a toggle: the vrcam eye always follows MAIN's vertical fov, narrowed by the aim zoom.
    ui::text_disabled(
        c"vrcam fov %.2f  (asset %.2f)   main yy %.5f  fov %.2f   ADS x%.3f",
        &[
            Arg::F(g!(CyberpunkVR_DebugVrcamWantFov) as f64),
            Arg::F(g!(CyberpunkVR_DebugVrcamBaseFov) as f64),
            Arg::F(g!(CyberpunkVR_DebugMainProjYY) as f64),
            Arg::F(g!(CyberpunkVR_DebugMainCamFov) as f64),
            Arg::F(g!(CyberpunkVR_MainAdsZoomFactor) as f64),
        ],
    );

    if ui::collapsing_header(c"Diagnostics", 0) {
        // SAFETY: attached at the C++ half's static initialisation; the overlay's own globals.
        let r = &STEREO_RT;
        // SAFETY: as above.
        unsafe {
            ui::checkbox(
                c"Compact ADS camera telemetry (in-headset)",
                &mut *r.show_compact_ads_telemetry,
            );
        }
        ui::tooltip(c"A small panel that stays up after F10 is closed, reporting what the ENGINE did to the camera when the sights came up:\ndelta and peak in centimetres, right/forward/up in the heading's own basis, against a baseline captured while hip firing.\nStereo submission is unaffected.");
        // SAFETY: as above.
        if unsafe { *r.show_compact_ads_telemetry } {
            ui::indent();
            // SAFETY: as above.
            unsafe {
                ui::slider_float(
                    c"Telemetry X",
                    &mut *r.compact_ads_telemetry_x,
                    0.10,
                    0.90,
                    c"%.2f",
                );
                ui::slider_float(
                    c"Telemetry Y",
                    &mut *r.compact_ads_telemetry_y,
                    0.10,
                    0.90,
                    c"%.2f",
                );
            }
            ui::text_disabled(c"Normalised position in the eye image", &[]);
            ui::unindent();
        }
        ui::separator();

        let mut slog = g!(CyberpunkVR_StereoLog) != 0;
        if ui::checkbox(c"Stereo logging -> cyberpunkvrport.log", &mut slog) {
            s!(CyberpunkVR_StereoLog, slog as i32);
        }
        let mut stable = g!(CyberpunkVR_StableCopy) != 0;
        if ui::checkbox(c"Committed snapshot of the VRCAM final", &mut stable) {
            s!(CyberpunkVR_StableCopy, stable as i32);
        }
        ui::tooltip(c"Off = read the engine's transient directly. That target is a\nframe-graph allocation which a later pass aliases, which is what\nmade the image alternate bright/dark. Leave on.");
        let mut from_tonemap = g!(CyberpunkVR_StableFromTonemap) != 0;
        if ui::checkbox(
            c"Snapshot at the tonemap node instead of RenderFinal2D",
            &mut from_tonemap,
        ) {
            s!(CyberpunkVR_StableFromTonemap, from_tonemap as i32);
        }

        let mut prof = g!(CyberpunkVR_ProfEnable) != 0;
        if ui::checkbox(c"Node CPU profiler  (per-node self+incl ms)", &mut prof) {
            s!(CyberpunkVR_ProfEnable, prof as i32);
        }
        ui::text_disabled(
            c"frame %.2f ms   dispatch: main %.2f (%u)  vrcam %.2f (%u)",
            &[
                Arg::F(g!(CyberpunkVR_ProfFrameMs)),
                Arg::F(g!(CyberpunkVR_ProfDispMainMs)),
                Arg::U(g!(CyberpunkVR_ProfDispMainNodes) as u64),
                Arg::F(g!(CyberpunkVR_ProfDispVrcamMs)),
                Arg::U(g!(CyberpunkVR_ProfDispVrcamNodes) as u64),
            ],
        );
        if ui::button(c"Dump node audit -> log  (resets window)") {
            // SAFETY: the C++ half's dump.
            unsafe { CyberpunkVR_ProfDumpNodes() };
        }
        if prof {
            // Top 15 by SELF time: inclusive double-counts, SceneDrv contains every scene pass it dispatches.
            let (mut rva, mut msv, mut msm, mut cv, mut cm) =
                ([0u32; 15], [0f64; 15], [0f64; 15], [0u32; 15], [0u32; 15]);
            // SAFETY: arrays of 15.
            let n = unsafe {
                CyberpunkVR_ProfSnapshotNodes(
                    rva.as_mut_ptr(),
                    msv.as_mut_ptr(),
                    msm.as_mut_ptr(),
                    cv.as_mut_ptr(),
                    cm.as_mut_ptr(),
                    15,
                )
            };
            ui::text_disabled(c"top %d by self ms/frame   (main | vrcam)", &[Arg::I(n)]);
            for i in 0..n.clamp(0, 15) as usize {
                // SAFETY: a name kept for the process, or null.
                let nm = unsafe { CyberpunkVR_ProfNodeName(rva[i]) };
                // SAFETY: as above.
                let named = !nm.is_null() && unsafe { *nm } != 0;
                ui::text(
                    c"%-30s %6.3f | %6.3f",
                    &[
                        Arg::S(if named { nm } else { c"?".as_ptr() }),
                        Arg::F(msm[i]),
                        Arg::F(msv[i]),
                    ],
                );
            }
        }
        ui::rec_section_end();
    }
}

// ---- the driving panel ---------------------------------------------------------------------------------------------

/// What the driving panel reads of the C++ half (the live state under diagnostics, the seat).
#[repr(C)]
pub struct DrivingRuntime {
    /// OpenXRManager::GetSharedSlot.
    shared_slot: extern "C" fn(i32) -> f32,
    is_driving: *const core::sync::atomic::AtomicBool,
    vehicle_state: *const core::sync::atomic::AtomicI32,
}
// SAFETY: the table holds a plain function and addresses of statics.
unsafe impl Sync for DrivingRuntime {}
static DRIVING_RT: DrivingRuntime = DrivingRuntime {
    shared_slot: xr::shared_slot,
    is_driving: &raw const g_isDriving,
    vehicle_state: &raw const g_vehicleState,
};

#[allow(non_upper_case_globals)]
extern "C" {
    static g_wheelBlendRight: core::sync::atomic::AtomicU32;
    static g_wheelBlendLeft: core::sync::atomic::AtomicU32;
    static g_wheelSteer: core::sync::atomic::AtomicU32;
    static g_wheelSteerDeg: core::sync::atomic::AtomicU32;
    static g_wheelHornMask: core::sync::atomic::AtomicI32;
    static g_isInVehicle: bool;
}
/// vrshared::kWheelArmedMask and its bits.
const WHEEL_ARMED_MASK_SLOT: i32 = 163;
const WHEEL_ARMED_RIGHT_BIT: i32 = 1;
const WHEEL_ARMED_LEFT_BIT: i32 = 2;
/// RED4ext::game::PSMVehicle::Combat: a passenger's window combat (cvr::anim::IsPassengerWindowCombat).
const PSM_VEHICLE_COMBAT: i32 = 2;

/// CheckboxInt.
fn checkbox_int(label: &core::ffi::CStr, value: &mut i32) -> bool {
    let mut checked = *value != 0;
    let changed = ui::checkbox(label, &mut checked);
    if changed {
        *value = checked as i32;
    }
    changed
}
fn atomic_f32(a: &core::sync::atomic::AtomicU32) -> f32 {
    f32::from_bits(a.load(core::sync::atomic::Ordering::Relaxed))
}

/// DrawDrivingControls: the hands on the wheel, the horn on its hub, the gun in the driver's seat, the seated camera
/// offset.
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_driving_controls(state: *mut LiveControlsUiState) -> bool {
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let mut changed = false;
    if ui::collapsing_header(c"WHEEL & STEERING", DEFAULT_OPEN) {
        changed |= checkbox_int(c"Grab the wheel with the grips", &mut st.xrWheelGrab);
        ui::tooltip(c"While DRIVING, bring a hand to where the driving animation holds the\nwheel (or the handlebars) and squeeze that grip: the arm is handed back\nto the game's own animation -- hand on the wheel, fingers wrapped around\nit -- instead of following the controller. Release the grip and it goes\nback to your hand.\n\nEach hand is independent: hold the wheel with one and keep the other on\na gun. While a hand is at the wheel that grip does nothing else (no\nholster equip, no magazine grab).");
        changed |= checkbox_int(c"Hold a car's wheel anywhere on the rim", &mut st.xrWheelAnywhere);
        ui::tooltip(c"Your hand stays where you took hold and slides round the rim with your own hand, so\nyou can steer one-handed from the top and change grip in a hard turn.\nOff: a grab puts the hand where the driving animation holds it. Bikes always do.");
        {
            let mut r = if st.xrWheelRadius > 0.0 {
                st.xrWheelRadius
            } else {
                0.13
            };
            if ui::slider_float(c"Grab radius (m)", &mut r, 0.05, 0.60, c"%.2f") {
                st.xrWheelRadius = r;
                changed = true;
            }
            ui::tooltip(c"How close your hand has to be to the animated hand before the\ngrip counts as grabbing the wheel. Bigger = easier to catch a\nwheel you cannot see; too big and every grip in a car grabs.");
            use cvr_settings::wheel_range::{
                bike_bar_lock_degrees, bike_body_lean_share, car_wheel_lock_degrees, BIKE_BAR_LOCK_MAX,
                BIKE_BAR_LOCK_MIN, CAR_WHEEL_LOCK_MAX, CAR_WHEEL_LOCK_MIN,
            };
            let mut cm = car_wheel_lock_degrees(st.xrWheelSteerMaxDeg);
            if ui::slider_float(c"Car full lock at (deg)", &mut cm, CAR_WHEEL_LOCK_MIN, CAR_WHEEL_LOCK_MAX, c"%.1f") {
                st.xrWheelSteerMaxDeg = cm;
                changed = true;
            }
            ui::tooltip(c"Car steering wheel: how far your hands turn (per side) to reach full lock.\n162.5 deg = 1:1 with the cabin wheel (default). Lower = more sensitive,\nso smaller hand movements turn harder without overhand regripping.");
            let mut m = bike_bar_lock_degrees(st.xrBikeBarLockDeg);
            if ui::slider_float(c"Bike full lock at (deg)", &mut m, BIKE_BAR_LOCK_MIN, BIKE_BAR_LOCK_MAX, c"%.0f") {
                st.xrBikeBarLockDeg = m;
                changed = true;
            }
            ui::tooltip(c"Motorcycle handlebars: push one hand forward and pull the other back.\nThis is how far the bars turn, seen from above, to reach full lock. Lower = more sensitive.\nTwo hands use the line between them; one hand turns about a point half the bars' width to its side.\nAdding or releasing a hand keeps the current turn.");
            let mut lean = bike_body_lean_share(st.xrBikeBodyLean);
            if ui::slider_float(c"Bike body lean", &mut lean, 0.0, 1.0, c"%.2f") {
                st.xrBikeBodyLean = lean;
                changed = true;
            }
            ui::tooltip(c"Lean your body sideways to steer a motorcycle, added to your arms while holding the bars.\nThe value is the share of full lock from a 15 cm lean; 0 turns it off.\nCentre is where your body was when you grabbed the bars.");
            let mut d = if st.xrWheelSteerDeadDeg >= 0.0 {
                st.xrWheelSteerDeadDeg
            } else {
                0.0
            };
            if ui::slider_float(c"Steering deadzone (deg)", &mut d, 0.0, 20.0, c"%.1f") {
                st.xrWheelSteerDeadDeg = d;
                changed = true;
            }
            ui::tooltip(c"Tilt around centre that steers nothing at all.\nRaise it if the car drifts while you hold the wheel straight;\nevery degree here is a degree of dead wheel off centre.");

            changed |= checkbox_int(c"Steering prediction", &mut st.xrWheelPrediction);
            ui::tooltip(c"Gently anticipate a continuing turn from recent hand movement.\nLimited to 8 ms and 0.5 degrees; neutral stays unchanged.\nPrediction stops on a pause, reversal or grip change.\nOff by default. It cannot anticipate the start of a turn.");
            if st.xrWheelPrediction != 0 {
                changed |= ui::slider_float(
                    c"Prediction horizon (ms)",
                    &mut st.xrWheelPredictionMs,
                    0.0,
                    8.0,
                    c"%.1f",
                );
                ui::tooltip(c"How many milliseconds ahead steering prediction looks (0 to 8 ms).");
            }
            changed |= checkbox_int(c"Horn -- press or hit wheel hub", &mut st.xrWheelHorn);
            ui::tooltip(c"While DRIVING, push your hand into the MIDDLE of the wheel or slap/hit\nthe horn pad to honk. Simply holding a hand near the wheel does not honk;\na hand that is GRABBING the wheel never honks.");
            let mut hr = if st.xrWheelHornRadius > 0.0 {
                st.xrWheelHornRadius
            } else {
                0.12
            };
            if ui::slider_float(c"Horn hub radius (m)", &mut hr, 0.04, 0.30, c"%.2f") {
                st.xrWheelHornRadius = hr;
                changed = true;
            }
            ui::tooltip(c"How near the wheel centre the hand counts as on the hub.\nBigger = easier to find the horn without seeing it; too big\nand it reaches the rim, so every grab honks.");

            changed |= checkbox_int(
                c"Trigger fires the gun while driving",
                &mut st.xrVehicleGunTrigger,
            );
            ui::tooltip(c"Draw a weapon in the driver seat and the RIGHT TRIGGER stops being the\nthrottle and becomes the gun: drive with the left hand on the wheel and\nshoot with the right.\n\nThe LEFT STICK drives meanwhile: forward = throttle, back = brake and\nreverse, sideways = steering. With a hand on the wheel the wheel steers\nand the stick only goes forward and back. Holster the weapon and the\ntrigger is the throttle again.");

            if diagnostics() {
                // SAFETY: attached at the C++ half's static initialisation; its atomics and the Rust half's under C names.
                unsafe {
                    let r = &DRIVING_RT;
                    let mask = (r.shared_slot)(WHEEL_ARMED_MASK_SLOT) as i32;
                    let horn = g_wheelHornMask.load(core::sync::atomic::Ordering::Relaxed);
                    ui::text(
                        c"driving %d   at wheel  L %d R %d   hold  L %.2f R %.2f",
                        &[
                            Arg::I((*r.is_driving).load(core::sync::atomic::Ordering::Relaxed) as i32),
                            Arg::I((mask & WHEEL_ARMED_LEFT_BIT != 0) as i32),
                            Arg::I((mask & WHEEL_ARMED_RIGHT_BIT != 0) as i32),
                            Arg::F(atomic_f32(&g_wheelBlendLeft) as f64),
                            Arg::F(atomic_f32(&g_wheelBlendRight) as f64),
                        ],
                    );
                    ui::text(
                        c"steer  %+.1f deg  ->  stick %+.2f     horn  L %d R %d",
                        &[
                            Arg::F(atomic_f32(&g_wheelSteerDeg) as f64),
                            Arg::F(atomic_f32(&g_wheelSteer) as f64),
                            Arg::I((horn & WHEEL_ARMED_LEFT_BIT != 0) as i32),
                            Arg::I((horn & WHEEL_ARMED_RIGHT_BIT != 0) as i32),
                        ],
                    );
                }
            }
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"SEATED CAMERA OFFSET", DEFAULT_OPEN) {
        const CAR_HEAD_TIP: &core::ffi::CStr = c"Seated camera offset added while in a car and ignored on foot or on a motorcycle, so car and street view positions can be tuned separately. Zero = default car seat position.";
        const BIKE_HEAD_TIP: &core::ffi::CStr = c"Motorcycle seated camera offset, used instead of Car Head sliders while riding a bike and ignored everywhere else. Zero = default motorcycle view.";
        // SAFETY: attached at the C++ half's static initialisation; its atomic and its C-linkage bool.
        let (in_vehicle, vehicle_state) = unsafe {
            let r = &DRIVING_RT;
            (
                core::ptr::read_volatile(&raw const g_isInVehicle),
                (*r.vehicle_state).load(core::sync::atomic::Ordering::Relaxed),
            )
        };
        let passenger_combat = in_vehicle && vehicle_state == PSM_VEHICLE_COMBAT;
        ui::begin_disabled(passenger_combat);
        changed |= ui::slider_float(c"Car Head X right", &mut st.xrVehHeadOffsetX, -0.50, 0.50, c"%.3f m");
        tooltip_allow_disabled(CAR_HEAD_TIP);
        changed |= ui::slider_float(c"Car Head Y forward", &mut st.xrVehHeadOffsetY, -0.50, 0.50, c"%.3f m");
        tooltip_allow_disabled(CAR_HEAD_TIP);
        changed |= ui::slider_float(c"Car Head Z up", &mut st.xrVehHeadOffsetZ, -0.50, 0.50, c"%.3f m");
        tooltip_allow_disabled(CAR_HEAD_TIP);
        ui::end_disabled();
        // SAFETY: cvr-rig's flag under its C name.
        let on_bike = in_vehicle && unsafe { cvr_anim_wheel_mounted_bike() };
        ui::text_disabled(
            if passenger_combat {
                c"(window combat: use DISPLAY > Camera Offset)"
            } else if on_bike {
                c"(on a motorcycle: these are ignored)"
            } else if in_vehicle {
                c"(in a vehicle: these are live)"
            } else {
                c"(on foot: these are ignored)"
            },
            &[],
        );
        changed |= ui::slider_float(c"Bike Head X right", &mut st.xrBikeHeadOffsetX, -0.50, 0.50, c"%.3f m");
        ui::tooltip(BIKE_HEAD_TIP);
        changed |= ui::slider_float(c"Bike Head Y forward", &mut st.xrBikeHeadOffsetY, -0.50, 0.50, c"%.3f m");
        ui::tooltip(BIKE_HEAD_TIP);
        changed |= ui::slider_float(c"Bike Head Z up", &mut st.xrBikeHeadOffsetZ, -0.50, 0.50, c"%.3f m");
        ui::tooltip(BIKE_HEAD_TIP);
        ui::text_disabled(
            if on_bike {
                c"(on a motorcycle: these are live)"
            } else {
                c"(not on a motorcycle: these are ignored)"
            },
            &[],
        );
        ui::rec_section_end();
    }
    changed
}

// ---- the FOV control and the FPS overlay panel ------------------------------------------------------------------

/// cvr::framegen::Settings (include/Framegen/Framegen.hpp), as MSVC lays it out inside the snapshot.
#[repr(C)]
pub struct FramegenSettings {
    pub enabled: bool,
    pub overlay: bool,
    pub auto_pace: bool,
    /// The switches (cvr_gpu::framegen_core::FSR3_NO_OPTICAL_FLOW, FSR3_HIDE, CADENCE_LOCK).
    pub flags: u8,
    pub backend: i32,
    pub quality: i32,
    pub flow_scale: i32,
    pub overlay_corner: i32,
    pub overlay_layout: i32,
    pub overlay_follow: i32,
    pub history_seconds: i32,
    pub overlay_cone: f32,
    pub overlay_scale: f32,
    pub overlay_distance: f32,
    pub overlay_x: f32,
    pub overlay_y: f32,
}
const _: () = {
    assert!(core::mem::size_of::<FramegenSettings>() == 52);
    assert!(core::mem::offset_of!(FramegenSettings, backend) == 4);
    assert!(core::mem::offset_of!(FramegenSettings, overlay_corner) == 16);
    assert!(core::mem::offset_of!(FramegenSettings, history_seconds) == 28);
    assert!(core::mem::offset_of!(FramegenSettings, overlay_y) == 48);
};
fn framegen_settings(st: &mut LiveControlsUiState) -> &mut FramegenSettings {
    // SAFETY: the snapshot's framegen member is a cvr::framegen::Settings of this layout (52 bytes, 4-aligned).
    unsafe { &mut *(st.framegen.as_mut_ptr() as *mut FramegenSettings) }
}

/// cvr::framegen::GetStatistics, the fields the panel shows, flattened by the C++ half.
#[repr(C)]
pub struct FpsStats {
    real_fps: f64,
    generated_fps: f64,
    output_fps: f64,
    average_fps: f64,
    minimum_fps: f64,
    maximum_fps: f64,
    low1_fps: f64,
    low01_fps: f64,
    budget_ms: f64,
    cpu_ms: f64,
    cpu_peak_ms: f64,
    gpu_ms: f64,
    gpu_peak_ms: f64,
    generation_ms: f64,
    cpu_usage: f64,
    core_maximum: f64,
    gpu_usage: f64,
    gpu_temperature: f64,
    vram_bytes: u64,
    skipped: u64,
    ram_used: u64,
    ram_total: u64,
    app_working_set: u64,
    gpu_memory_used: u64,
    gpu_memory_total: u64,
    gpu_process_used: u64,
    gpu_process_budget: u64,
    cpu_graph: *const f32,
    gpu_graph: *const f32,
    graph_count: i32,
    gpu_valid: bool,
    inputs_ready: bool,
    gpu_memory_valid: bool,
    gpu_process_memory_valid: bool,
    cpu_name: *const core::ffi::c_char,
    gpu_name: *const core::ffi::c_char,
}

/// What these panels ask of the C++ half.
#[repr(C)]
pub struct FpsRuntime {
    is_runtime_psvr2: extern "C" fn() -> bool,
    reset_statistics: extern "C" fn(),
    /// The statistics into `out`; the graphs and names stay valid until the next call (render thread).
    statistics: extern "C" fn(*mut FpsStats),
}
/// The FPS panel's table, built here (formerly src/Overlay/OverlayPanels.cpp's).
mod fps_table {
    use super::{FpsRuntime, FpsStats};
    use cvr_gpu::framegen_core::{cvr_framegen_reset_statistics, cvr_framegen_statistics, Statistics, GRAPH_POINTS};
    unsafe extern "C" {
        /// OpenXRManager::IsRuntimePsvr2 (src/Overlay/OverlayPanels.cpp).
        safe fn cvr_cpp_xr_runtime_psvr2() -> bool;
    }
    /// The last statistics (render thread): the graphs and names the panel reads stay valid until the next call.
    static mut STATS: Statistics = unsafe { core::mem::zeroed() };
    extern "C" fn statistics(o: *mut FpsStats) {
        // SAFETY: the render thread's statistics and the caller's output.
        unsafe {
            let s = &mut *(&raw mut STATS);
            cvr_framegen_statistics(s);
            let hw = &s.hardware;
            *o = FpsStats {
                real_fps: s.real_fps, generated_fps: s.generated_fps, output_fps: s.output_fps,
                average_fps: s.average_fps, minimum_fps: s.minimum_fps, maximum_fps: s.maximum_fps,
                low1_fps: s.low1_fps, low01_fps: s.low01_fps, budget_ms: s.budget_ms, cpu_ms: s.cpu_ms,
                cpu_peak_ms: s.cpu_peak_ms, gpu_ms: s.gpu_ms, gpu_peak_ms: s.gpu_peak_ms,
                generation_ms: s.generation_ms, cpu_usage: hw.cpu_usage, core_maximum: hw.core_maximum,
                gpu_usage: hw.gpu_usage, gpu_temperature: hw.gpu_temperature, vram_bytes: s.vram_bytes,
                skipped: s.skipped, ram_used: hw.ram_used, ram_total: hw.ram_total,
                app_working_set: hw.app_working_set, gpu_memory_used: hw.gpu_memory_used,
                gpu_memory_total: hw.gpu_memory_total, gpu_process_used: hw.gpu_process_used,
                gpu_process_budget: hw.gpu_process_budget, cpu_graph: s.cpu_graph.as_ptr(),
                gpu_graph: s.gpu_graph.as_ptr(), graph_count: GRAPH_POINTS as i32, gpu_valid: s.gpu_valid,
                inputs_ready: s.inputs_ready, gpu_memory_valid: hw.gpu_memory_valid,
                gpu_process_memory_valid: hw.gpu_process_memory_valid, cpu_name: hw.cpu_name.as_ptr().cast(),
                gpu_name: hw.gpu_name.as_ptr().cast(),
            };
        }
    }
    pub(super) static RT: FpsRuntime = FpsRuntime {
        is_runtime_psvr2: cvr_cpp_xr_runtime_psvr2,
        reset_statistics: cvr_framegen_reset_statistics,
        statistics,
    };
}
static FPS_RUNTIME: AtomicPtr<FpsRuntime> = AtomicPtr::new((&raw const fps_table::RT).cast_mut());
#[no_mangle]
pub extern "C" fn cvr_overlay_fps_attach(runtime: *const FpsRuntime) {
    FPS_RUNTIME.store(runtime as *mut FpsRuntime, Release);
}
fn fps_rt() -> &'static FpsRuntime {
    // SAFETY: attached at the C++ half's static initialisation.
    unsafe { &*FPS_RUNTIME.load(Acquire) }
}

extern "C" {
    fn GetGameRenderFovDeg() -> f32;
    fn GetGameRenderVerticalFovDeg() -> f32;
}

/// DrawFovControl: the override, its presets and the render / projection fov, and what the camera renders now.
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_fov_control(state: *mut LiveControlsUiState) -> bool {
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let mut changed = false;
    let psvr2 = (fps_rt().is_runtime_psvr2)();
    let default_fov = if psvr2 { 104.5 } else { 112.0 };
    let mut override_enabled = st.xrForceFov > 0.0;
    if ui::checkbox(c"Enable FOV override", &mut override_enabled) {
        st.xrForceFov = if override_enabled { default_fov } else { 0.0 };
        changed = true;
    }
    if !override_enabled {
        ui::begin_disabled(true);
    }
    let mut preset = 0;
    if (st.xrForceFov - 104.5).abs() < 0.01 {
        preset = 1;
    } else if (st.xrForceFov - 94.0).abs() < 0.01 {
        preset = 2;
    } else if (st.xrForceFov - 104.0).abs() < 0.01 {
        preset = 3;
    }
    if ui::combo_z(
        c"FOV preset",
        &mut preset,
        b"Custom\0PSVR2 - 104.5 deg\0Quest 3 legacy - 94 deg (test)\0Pico 4 - 104 deg\0\0",
    ) && preset > 0
    {
        st.xrForceFov = [0.0, 104.5, 94.0, 104.0][preset as usize];
        changed = true;
    }
    let mut fov = if override_enabled {
        st.xrForceFov
    } else {
        default_fov
    };
    if ui::slider_float(
        c"Horizontal render / projection FOV",
        &mut fov,
        80.0,
        140.0,
        c"%.1f deg",
    ) {
        st.xrForceFov = fov;
        changed = true;
    }
    if !override_enabled {
        ui::end_disabled();
    }
    ui::text_wrapped(c"Override changes BOTH the game VR camera and OpenXR projection. Off uses automatic panel-edge coverage, which can be wider than the per-eye FOV span.", &[]);
    if psvr2 {
        ui::text_wrapped(c"PSVR2: 104.5 deg restores the previous override. Automatic coverage measured 123 deg on this setup.", &[]);
    }
    ui::text_wrapped(c"Narrower coverage can improve central detail at the same resolution, but may reveal black borders. Quest 3 legacy is an optional comparison, not a universal correction; keep the matching headset resolution preset.", &[]);
    // SAFETY: Rust's own functions under their C names.
    let (actual, vertical) = unsafe { (GetGameRenderFovDeg(), GetGameRenderVerticalFovDeg()) };
    if actual > 1.0 && vertical > 1.0 {
        ui::text(
            c"Camera render FOV: %.1f H / %.1f V deg",
            &[Arg::F(actual as f64), Arg::F(vertical as f64)],
        );
    }
    changed
}

/// User-facing FPS overlay placement & toggles (shown under HUD -> FPS OVERLAY).
fn draw_fps_overlay_settings(st: &mut LiveControlsUiState) -> bool {
    let fg = framegen_settings(st);
    let mut changed = false;
    changed |= ui::checkbox(c"FPS overlay", &mut fg.overlay);
    ui::tooltip(c"Show the in-headset performance overlay (FPS, frametimes, GPU/CPU load and VRAM).");
    changed |= ui::combo_z(
        c"Overlay layout",
        &mut fg.overlay_layout,
        b"Detailed\0Compact\0Minimal\0\0",
    );
    changed |= ui::combo_z(
        c"Overlay position",
        &mut fg.overlay_corner,
        b"Top left\0Top right\0Bottom left\0Bottom right\0Top center\0Bottom center\0Left center\0Right center\0Center\0\0",
    );
    changed |= ui::slider_float(c"Overlay size", &mut fg.overlay_scale, 0.5, 2.0, c"%.2fx");
    changed |= ui::slider_float(
        c"Overlay distance",
        &mut fg.overlay_distance,
        0.5,
        5.0,
        c"%.2f m",
    );
    changed |= ui::slider_float(
        c"Overlay horizontal offset",
        &mut fg.overlay_x,
        -60.0,
        60.0,
        c"%.1f deg",
    );
    changed |= ui::slider_float(
        c"Overlay vertical offset",
        &mut fg.overlay_y,
        -45.0,
        45.0,
        c"%.1f deg",
    );
    changed |= checkbox_int(c"Overlay free look", &mut fg.overlay_follow);
    ui::begin_disabled(fg.overlay_follow == 0);
    changed |= ui::slider_float(
        c"Overlay free-look cone",
        &mut fg.overlay_cone,
        5.0,
        90.0,
        c"%.1f deg",
    );
    tooltip_allow_disabled(c"Hold the panel heading inside this yaw range; catch up beyond it.");
    ui::end_disabled();
    let mut history = match fg.history_seconds {
        10 => 0,
        60 => 2,
        120 => 3,
        _ => 1,
    };
    if ui::combo_z(
        c"History window",
        &mut history,
        b"10 seconds\030 seconds\060 seconds\0120 seconds\0\0",
    ) {
        fg.history_seconds = [10, 30, 60, 120][history as usize];
        changed = true;
    }
    if fg.overlay {
        let rt = fps_rt();
        if ui::button(c"Reset statistics") {
            (rt.reset_statistics)();
        }
        ui::tooltip(c"Reset FPS average, min/max, and 1%% / 0.1%% low statistics.");
    }
    changed
}

/// Live hardware/frametime telemetry dump (shown under ADVANCED -> LIVE TELEMETRY).
fn draw_fps_overlay_telemetry(st: &mut LiveControlsUiState) {
    let fg = framegen_settings(st);
    if !fg.overlay {
        ui::text_disabled(c"FPS overlay and statistics are off (enable in HUD > FPS OVERLAY).", &[]);
        return;
    }
    let rt = fps_rt();
    // SAFETY: plain numbers and pointers, all written by the C++ half.
    let mut s: FpsStats = unsafe { core::mem::zeroed() };
    (rt.statistics)(&mut s);
    ui::text(
        c"Real %.1f FPS   Framegen %.1f FPS   Output %.1f FPS",
        &[
            Arg::F(s.real_fps),
            Arg::F(s.generated_fps),
            Arg::F(s.output_fps),
        ],
    );
    ui::text(
        c"Average %.1f FPS   Min %.1f   Max %.1f",
        &[
            Arg::F(s.average_fps),
            Arg::F(s.minimum_fps),
            Arg::F(s.maximum_fps),
        ],
    );
    if s.low1_fps > 0.0 {
        ui::text(c"1%% low %.1f FPS", &[Arg::F(s.low1_fps)]);
    } else {
        ui::text_disabled(c"1%% low: collecting 100 real frame intervals", &[]);
    }
    if s.low01_fps > 0.0 {
        ui::text(c"0.1%% low %.1f FPS", &[Arg::F(s.low01_fps)]);
    } else {
        ui::text_disabled(c"0.1%% low: collecting 1000 real frame intervals", &[]);
    }
    let graph_max = 33.34f64.max(s.budget_ms * 2.0) as f32;
    ui::plot_lines(c"CPU history (ms)", s.cpu_graph, s.graph_count, 0.0, graph_max, 0.0, 55.0);
    ui::plot_lines(c"GPU history (ms)", s.gpu_graph, s.graph_count, 0.0, graph_max, 0.0, 55.0);
    ui::text(c"CPU frame %.2f ms   Peak %.2f ms", &[Arg::F(s.cpu_ms), Arg::F(s.cpu_peak_ms)]);
    if s.gpu_valid {
        ui::text(c"GPU frame %.2f ms   Peak %.2f ms", &[Arg::F(s.gpu_ms), Arg::F(s.gpu_peak_ms)]);
    } else {
        ui::text_disabled(c"GPU frame timing: waiting for completed queries", &[]);
    }
    ui::text(
        c"Generation %.2f ms   Tracked VRAM %.1f MiB",
        &[
            Arg::F(s.generation_ms),
            Arg::F(s.vram_bytes as f64 / (1024.0 * 1024.0)),
        ],
    );
    let gib = 1024.0f64 * 1024.0 * 1024.0;
    // SAFETY: NUL-terminated names the C++ half keeps until the next call.
    let named = |p: *const core::ffi::c_char| {
        if !p.is_null() && unsafe { *p } != 0 {
            p
        } else {
            c"--".as_ptr()
        }
    };
    ui::text(c"CPU: %s", &[Arg::S(named(s.cpu_name))]);
    ui::text(c"GPU: %s", &[Arg::S(named(s.gpu_name))]);
    if s.cpu_usage >= 0.0 {
        ui::text(c"CPU load %.1f%%   Busiest logical core %.1f%%", &[Arg::F(s.cpu_usage), Arg::F(s.core_maximum)]);
    }
    if s.gpu_usage >= 0.0 {
        ui::text(c"GPU load %.1f%%   Temperature %.0f C", &[Arg::F(s.gpu_usage), Arg::F(s.gpu_temperature)]);
    }
    if s.gpu_memory_valid {
        ui::text(
            c"GPU memory %.2f / %.2f GiB",
            &[Arg::F(s.gpu_memory_used as f64 / gib), Arg::F(s.gpu_memory_total as f64 / gib)],
        );
    }
    if s.gpu_process_memory_valid {
        ui::text(
            c"Game GPU memory %.2f GiB   Budget %.2f GiB",
            &[Arg::F(s.gpu_process_used as f64 / gib), Arg::F(s.gpu_process_budget as f64 / gib)],
        );
    }
    ui::text(
        c"RAM %.2f / %.2f GiB   Game working set %.2f GiB",
        &[
            Arg::F(s.ram_used as f64 / gib),
            Arg::F(s.ram_total as f64 / gib),
            Arg::F(s.app_working_set as f64 / gib),
        ],
    );
    ui::text(
        c"Depth + motion: %s   Skipped %llu",
        &[
            Arg::S(if s.inputs_ready { c"both eyes observed".as_ptr() } else { c"waiting".as_ptr() }),
            Arg::U(s.skipped),
        ],
    );
}

/// DrawFpsOverlayControls: ABI export kept intact (settings + live telemetry).
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_fps_overlay_controls(state: *mut LiveControlsUiState) -> bool {
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let changed = draw_fps_overlay_settings(st);
    draw_fps_overlay_telemetry(st);
    changed
}

// ---- the live controls: GENERAL ------------------------------------------------------------------------------------

/// What the GENERAL section asks of the C++ half: the game upscaler's CAS block, the hidden area's status, the
/// overlay's gizmo switches and the verbose channel.
#[repr(C)]
pub struct GeneralRuntime {
    blocks_cas: extern "C" fn() -> bool,
    /// cvr::hidden_area::GetStatus into a HiddenAreaStatus.
    hidden_area_status: extern "C" fn(*mut HiddenAreaStatus),
    draw_hand_locator: *mut bool,
    draw_hand_proxy_3d: *mut bool,
    draw_hand_debug_axes: *mut bool,
    hand_locator_scale: *mut f32,
    verbose_log: *mut i32,
}
// SAFETY: the table holds plain functions and addresses of statics.
unsafe impl Sync for GeneralRuntime {}
static GENERAL_RT: GeneralRuntime = GeneralRuntime {
    blocks_cas: cvr_cpp_blocks_cas,
    hidden_area_status,
    draw_hand_locator: &raw mut g_drawHandLocator,
    draw_hand_proxy_3d: &raw mut g_drawHandProxy3D,
    draw_hand_debug_axes: &raw mut g_drawHandDebugAxes,
    hand_locator_scale: &raw mut g_handLocatorScale,
    verbose_log: &raw mut g_verboseLog,
};

/// cvr::hidden_area::Status.
/// hidden_area::GetStatus (formerly OverlayPanels.cpp's service over HiddenArea.cpp's): the last masked clear's
/// rectangles, covered share and size per view, and each view's masked clears.
extern "C" fn hidden_area_status(out: *mut HiddenAreaStatus) {
    let mut s = HiddenAreaStatus::default();
    // SAFETY: room for two of each.
    unsafe {
        crate::hidden_area_runtime::cvr_hidden_area_last(
            s.rects.as_mut_ptr(),
            s.hidden_percent.as_mut_ptr(),
            s.width.as_mut_ptr(),
            s.height.as_mut_ptr(),
        )
    };
    for (m, v) in s.masked.iter_mut().zip(&crate::used_moved_exports_rest::CyberpunkVR_HiddenAreaMasked) {
        *m = v.load(core::sync::atomic::Ordering::Relaxed);
    }
    // SAFETY: the caller's output.
    unsafe { *out = s };
}
#[repr(C)]
#[derive(Default)]
pub struct HiddenAreaStatus {
    masked: [u64; 2],
    rects: [u32; 2],
    hidden_percent: [f32; 2],
    width: [u32; 2],
    height: [u32; 2],
}
const _: () = {
    assert!(core::mem::size_of::<crate::foveated::Settings>() == 28);
    assert!(core::mem::size_of::<crate::vrs::Settings>() == 20);
    assert!(core::mem::size_of::<crate::hidden_area::Settings>() == 8);
    assert!(core::mem::size_of::<HiddenAreaStatus>() == 48);
};
/// ImGuiTreeNodeFlags_DefaultOpen.
const DEFAULT_OPEN: i32 = 1 << 5;
/// ImGuiHoveredFlags_AllowWhenDisabled.
const ALLOW_WHEN_DISABLED: i32 = 1 << 10;

/// An eye tracker the port can read: OpenXR eye gaze enabled, the system supports it and it is bound (the eye-gaze
/// status's own test for "unavailable" and "unbound").
fn smart_link_eye_tracker() -> bool {
    let s = cvr_xr::eye_gaze::snapshot();
    s.extension_enabled
        && s.instance_ready
        && (s.system_supported || s.bound_any)
        && !(s.system_supported && s.bound_checked && !s.bound_any)
}

fn eye_gaze_status_text(state: crate::eye_gaze::TrackingState) -> &'static core::ffi::CStr {
    match state {
        crate::eye_gaze::TrackingState::Active => c"Eye gaze: Active (OpenXR)",
        crate::eye_gaze::TrackingState::HoldingBlink => c"Eye gaze: Holding blink",
        crate::eye_gaze::TrackingState::Unbound => c"Eye gaze: Unbound (check OpenXR bindings)",
        crate::eye_gaze::TrackingState::Inactive => c"Eye gaze: Inactive",
        crate::eye_gaze::TrackingState::Unavailable => c"Eye gaze: Unavailable",
    }
}

fn tooltip_allow_disabled(text: &core::ffi::CStr) {
    if ui::is_item_hovered_flags(ALLOW_WHEN_DISABLED) {
        ui::set_tooltip(text, &[]);
    }
}

/// DrawLiveControls' GENERAL section: CAS sharpening, foveated rendering, shared sun shadows, the scope lens's
/// stabilisation, the hidden area mask, the game menus' quad, tracking and camera offsets, the debug gizmos, the
/// verbose log.
///
/// Page 3: FOVEATED (dedicated 2-column Foveated Rendering & Eye Tracking page).
fn draw_live_controls_foveated(
    st: &mut LiveControlsUiState,
    foveated_editing: *mut bool,
) -> bool {
    if let Some(editing) = unsafe { foveated_editing.as_mut() } {
        *editing = false;
    }
    let mut changed = false;
    // SAFETY: the snapshot's foveated (28B) and vrs (20B) members match their Rust structs.
    let foveated =
        unsafe { &mut *(st.foveated.as_mut_ptr() as *mut crate::foveated::Settings) };
    let v = unsafe { &mut *(st.vrs.as_mut_ptr() as *mut crate::vrs::Settings) };
    let stereo_vrs = crate::engine_stereo::enabled();
    let mut fsr_mode = crate::foveated_fsr::mode();
    let mut fl = crate::foveated_lighting::get_settings();

    if ui::collapsing_header(c"UPSCALING & SHADING", DEFAULT_OPEN) {
        changed |= ui::combo_z(
            c"Peripheral quality",
            &mut foveated.mode,
            b"Off\0Quality\0Balanced\0Performance\0Ultra Performance\0\0",
        );
        ui::tooltip(c"Center follows game DLSS/DLAA. DLSS SR periphery uses 100%% / 75%% / 50%% / 33%% of render resolution; DLSS Ray Reconstruction uses 75%% / 60%% / 50%% / 33%%.");
        if ui::combo_z(
            c"FSR peripheral quality",
            &mut fsr_mode,
            b"Off\0Quality\0Balanced\0Performance\0Direct\0\0",
        ) {
            crate::foveated_fsr::set_mode(fsr_mode);
            changed = true;
        }
        ui::tooltip(c"For AMD FSR 3.1 / 4 (FidelityFX API). Center uses full FSR quality; periphery uses 100%% / 75%% / 50%% of render resolution, or Direct (game frame, no second upscale). Fixed crop only. If started Off or Direct, toggle FSR in Video settings or restart before choosing Quality, Balanced, or Performance.");
        changed |= ui::combo_z(
            c"Peripheral shading",
            &mut v.mode,
            b"Off\02 x 2\04 x 4\0\0",
        );
        ui::tooltip(c"Variable Rate Shading (VRS) for opaque scene materials and compatible fullscreen passes in both eyes. Center stays 1 x 1. Unsupported 4 x 4 falls back to 2 x 2.");
        if v.mode != 0 {
            let (vrs_state, tile_size, additional_rates) = if stereo_vrs {
                crate::rate_foveation::ui_status()
            } else {
                // SAFETY: plain numbers and flags, written by the call.
                let mut s: crate::fixed_vrs::Status = unsafe { core::mem::zeroed() };
                // SAFETY: a status to fill.
                unsafe { crate::fixed_vrs::cvr_vrs_get_status(&mut s) };
                let state = if s.failed {
                    3
                } else if s.checked && !s.supported {
                    2
                } else if s.ready_maps == 0 {
                    0
                } else {
                    1
                };
                (state, s.tile_size, s.additional_rates)
            };
            match vrs_state {
                3 => ui::text_disabled(c"Unavailable: GPU resource error", &[]),
                2 => ui::text_disabled(c"VRS Tier 2 unavailable", &[]),
                1 => ui::text_disabled(
                    c"%s | %u px tiles",
                    &[
                        Arg::S(if v.mode == 2 && additional_rates {
                            c"4 x 4".as_ptr()
                        } else {
                            c"2 x 2".as_ptr()
                        }),
                        Arg::U(tile_size as u64),
                    ],
                ),
                _ => ui::text_disabled(c"Preparing", &[]),
            }
        }
        let mut geometry = i32::from(crate::virtual_geometry::lod::settings::setting());
        if checkbox_int(c"Virtual geometry", &mut geometry) {
            crate::virtual_geometry::lod::settings::set(geometry != 0);
            changed = true;
        }
        ui::tooltip(c"Static meshes are drawn by the GPU's own lists: once for both eyes, thinned out where the difference is under half a pixel. Off: the game's own draws. Experimental.");
        let prev_fl_preset = fl.preset;
        if ui::combo_z(
            c"Foveated lighting",
            &mut fl.preset,
            b"Off\0Balanced\0Performance\0\0",
        ) && fl.preset != prev_fl_preset
        {
            fl = crate::foveated_lighting::Settings {
                preset: fl.preset,
                ..Default::default()
            };
            crate::foveated_lighting::set_settings(fl);
            changed = true;
        }
        ui::tooltip(c"Peripheral coarsening for AO, SSR, volumetric fog, light buffers, ray tracing, and Path Tracing (RTXDI). Balanced keeps deferred lights at 1x1 to avoid neon darkening; Performance adds 2x2 lights VRS. Shares the region controls and follows Region tracking.");
        let fl_resolved = crate::foveated_lighting::resolve(fl);
        if fl.preset == 0 && fl_resolved.any_active() {
            ui::text_disabled(c"Custom per-pass overrides active in vrport.ini (changing preset resets them).", &[]);
        }
        ui::rec_section_end();
    }

    let fl_active = crate::foveated_lighting::resolve(fl).any_active();
    let dlss_or_fsr = foveated.mode != 0 || fsr_mode != 0;
    let vrs_active = v.mode != 0;
    let any_foveated = dlss_or_fsr || fl_active || vrs_active;
    let any_eye_tracked = foveated.mode != 0 || fl_active || (vrs_active && stereo_vrs);
    let any_fixed_only = fsr_mode != 0 || (vrs_active && !stereo_vrs);
    let mut region_tracking = i32::from(crate::eye_gaze::get_settings().enabled != 0);
    let gaze_status = crate::eye_gaze::get_status();

    if ui::collapsing_header(c"LIVE STATUS", DEFAULT_OPEN) {
        let fsr_status = crate::foveated_fsr::status();
        // SAFETY: plain numbers and a C string, all written by the call.
        let mut status: crate::foveated_dlss::Status = unsafe { core::mem::zeroed() };
        // SAFETY: a status to fill.
        unsafe { crate::foveated_dlss::cvr_foveated_dlss_status(&mut status) };
        if foveated.mode != 0 || !fsr_status.engine_present {
            ui::text_disabled(
                c"%s",
                &[Arg::S(status.text.as_ptr() as *const core::ffi::c_char)],
            );
        }
        if fsr_mode != 0 || fsr_status.engine_present {
            ui::text_disabled(c"%s", &[Arg::S(fsr_status.text.as_ptr())]);
        }
        if any_eye_tracked && region_tracking != 0 {
            ui::text_disabled(eye_gaze_status_text(gaze_status.state), &[]);
        }
        if foveated.mode != 0 && status.evaluations != 0 {
            ui::text(
                c"DLSS GPU: native %.2f ms / foveated %.2f ms",
                &[
                    Arg::F(status.native_ms as f64),
                    Arg::F(status.total_ms as f64),
                ],
            );
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"REGION & EYE TRACKING", DEFAULT_OPEN) {
        ui::begin_disabled(!any_eye_tracked);
        if ui::combo_z(
            c"Region tracking",
            &mut region_tracking,
            b"Fixed\0Eye-tracked\0\0",
        ) {
            crate::eye_gaze::set_enabled(region_tracking != 0);
            changed = true;
        }
        tooltip_allow_disabled(c"Fixed uses Center offset X/Y. Eye-tracked follows your OpenXR gaze and falls back smoothly to Center offset X/Y when tracking is unavailable.");
        ui::end_disabled();
        let gaze_driving = any_eye_tracked && region_tracking != 0 && gaze_status.state.is_driving();
        let offsets_locked_by_gaze = gaze_driving && !any_fixed_only;
        ui::begin_disabled(!any_foveated);
        changed |= ui::slider_float(
            c"Center width",
            &mut foveated.width_percent,
            20.0,
            100.0,
            c"%.1f %%",
        );
        let mut editing = crate::vr_widgets::last_slider_active();
        tooltip_allow_disabled(c"Full-quality region width as a percentage of each eye image.");
        changed |= ui::slider_float(
            c"Center height",
            &mut foveated.height_percent,
            20.0,
            100.0,
            c"%.1f %%",
        );
        editing |= crate::vr_widgets::last_slider_active();
        tooltip_allow_disabled(c"Full-quality region height as a percentage of each eye image.");
        *foveated = crate::foveated::cvr_foveated_normalize(*foveated);
        let range = crate::foveated::OFFSET_RANGE;
        ui::begin_disabled(foveated.width_percent >= 100.0 || offsets_locked_by_gaze);
        changed |= ui::slider_float(
            c"Center offset X",
            &mut foveated.offset_x_percent,
            -range,
            range,
            c"%.1f %%",
        );
        tooltip_allow_disabled(c"From the lens centre (where the eye looks straight ahead), in percent of eye-image width. Negative = left, positive = right. The region always stays inside the image.");
        ui::end_disabled();
        ui::begin_disabled(foveated.height_percent >= 100.0 || offsets_locked_by_gaze);
        changed |= ui::slider_float(
            c"Center offset Y",
            &mut foveated.offset_y_percent,
            -range,
            range,
            c"%.1f %%",
        );
        tooltip_allow_disabled(
            c"From the lens centre, in percent of eye-image height. Negative = up, positive = down toward the hands.",
        );
        ui::end_disabled();
        ui::end_disabled();
        *v = crate::foveated::apply_region_to_vrs(*v, *foveated);
        if !foveated_editing.is_null() {
            // SAFETY: the caller's bool.
            unsafe { *foveated_editing = editing };
        }
        ui::begin_disabled(!dlss_or_fsr);
        changed |= ui::checkbox(c"Show region boundary", &mut foveated.show_boundary);
        tooltip_allow_disabled(c"Draws a red outline around the full-quality center region when Foveated DLSS or FSR is active.");
        ui::end_disabled();
        ui::rec_section_end();
    }
    changed |= crate::neural_render::draw_foveated_controls();
    changed
}

/// Page 2: DISPLAY (Image, Projection, Performance, Hidden Area Mask, and Camera Offset).
fn draw_live_controls_display(st: &mut LiveControlsUiState) -> bool {
    let rt = &GENERAL_RT;
    let mut changed = false;

    if ui::collapsing_header(c"IMAGE & PROJECTION", DEFAULT_OPEN) {
        let cas_blocked = (rt.blocks_cas)();
        let mut cas_amount = if cas_blocked { 0.0 } else { st.xrSharpmix };
        ui::begin_disabled(cas_blocked);
        if ui::slider_float(c"CAS Sharpening", &mut cas_amount, 0.0, 1.0, c"%.3f") && !cas_blocked {
            st.xrSharpmix = cas_amount;
            changed = true;
        }
        tooltip_allow_disabled(c"Contrast-adaptive sharpening for both eyes. 0 = off, 1 = full strength. Disabled automatically with game DLAA.");
        ui::end_disabled();
        // SAFETY: the caller's snapshot.
        changed |= unsafe { cvr_draw_fov_control(st) };
        changed |= ui::slider_float(c"World scale", &mut st.xrWorldScale, 0.20, 3.0, c"%.2f");
        ui::tooltip(
            c"Scales eye separation AND head translation together.\nLower it (e.g. 0.8) to make the world look BIGGER / yourself smaller; raise to shrink the world. Use this if V and NPCs feel too large.",
        );
        changed |= ui::slider_float(c"IPD scale", &mut st.xrIpdScale, 0.50, 2.0, c"%.2fx");
        ui::tooltip(
            c"Eye-separation multiplier on the runtime IPD. 1.0 = the neutral baseline (+-0.033 m on a typical headset).\nAffects stereo depth (diorama vs giant), NOT the monocular size.",
        );
        changed |= checkbox_int(c"Asymmetric projection", &mut st.xrAsymProjection);
        ui::tooltip(
            c"ON: each eye renders exactly its own off-centre lens window (more of the panel used, square pixels).\nOFF: the symmetric frustum sized to the widest half-angle.",
        );
        changed |= ui::slider_float(
            c"Motion prediction (ms)",
            &mut st.xrMotionPredictMs,
            0.0,
            60.0,
            c"%.1f ms",
        );
        ui::tooltip(
            c"Forward-predicts the head pose by this many ms using head velocity, hiding render-to-photon latency. 0 = off.\nTune up until motion feels responsive without overshoot.",
        );
        changed |= checkbox_int(c"Mono mode", &mut st.monoMode);
        ui::tooltip(
            c"One picture for both eyes, drawn once from the centre of the head: no depth, the most frames. Engine stereo and the second view are off.",
        );
        if crate::afw::cvr_afw_launch() {
            let source = if crate::afw::cvr_afw_uses_osr() { c"OSR" } else { c"AFW" };
            ui::text_disabled(c"%s on from the ini (xr_osr / xr_afw)", &[Arg::S(source.as_ptr())]);
        }
        if restart_pending() {
            ui::text_colored([1.0, 0.8, 0.35, 1.0], c"Restart the game to apply", &[]);
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"SIGNS AND SCREENS", DEFAULT_OPEN) {
        use crate::world_ui_atlas::{mib, setting};
        let atlas = setting();
        let mut index = atlas.index();
        if ui::combo(c"World UI atlas (restart)", &mut index, &[c"2K", c"4K", c"6K", c"8K"]) {
            atlas.select(index);
            changed = true;
        }
        ui::tooltip(
            c"Resolution of the shared atlas used by street signs, ads and in-world screens. Higher values are sharper but use more VRAM and GPU time when screens repaint. Restart required.",
        );
        let pixels = atlas.pixels();
        let memory = mib(pixels);
        ui::text_disabled(c"%d MiB VRAM (+%d MiB vs 2K)", &[Arg::I(memory), Arg::I(memory - mib(2048))]);
        if pixels != atlas.startup {
            ui::text_colored([1.0, 0.8, 0.35, 1.0], c"Restart the game to apply", &[]);
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"PERFORMANCE", DEFAULT_OPEN) {
        let mut reflex = st.nvidiaReflex + 1;
        if ui::combo_z(
            c"NVIDIA Reflex",
            &mut reflex,
            b"Game setting\0Off (higher FPS)\0On (lower latency)\0On + Boost\0\0",
        ) {
            st.nvidiaReflex = reflex - 1;
            changed = true;
        }
        ui::tooltip(c"Controls NVIDIA Reflex latency reduction. On lowers head-turn latency; Off can improve GPU utilization and FPS at the cost of higher latency.");
        // SAFETY: a plain query.
        let applied = unsafe { cvr_reflex_get_applied_mode() };
        let applied_name = match applied {
            0 => c"Off",
            1 => c"On",
            2 => c"On + Boost",
            _ => c"Waiting for renderer",
        };
        ui::text_disabled(c"Applied: %s", &[Arg::S(applied_name.as_ptr())]);
        changed |= checkbox_int(c"Limit FPS to the headset refresh rate", &mut st.fpsCap);
        ui::tooltip(
            c"Frames above the headset's refresh rate are never shown: they only load the GPU and make the picture stutter now and then. Off lets the game run free.",
        );
        changed |= checkbox_int(c"Shared sun shadows", &mut st.monoCascades);
        ui::tooltip(c"Render sun cascades once for both eyes. Shadow quality and distance remain controlled by the game.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"HIDDEN AREA MASK", DEFAULT_OPEN) {
        ui::push_id(c"hiddenArea");
        // SAFETY: the snapshot's hiddenArea member is a cvr::hidden_area::Settings (8 bytes, 4-aligned).
        let h = unsafe { &mut *(st.hiddenArea.as_mut_ptr() as *mut crate::hidden_area::Settings) };
        changed |= checkbox_int(c"Mask lens edges", &mut h.enabled);
        ui::tooltip(c"Skips shading the parts of each eye image the lens never shows. The visible area is unchanged.");
        ui::begin_disabled(h.enabled == 0);
        let outlines = crate::hidden_area_runtime::lens_outlines();
        let mut lens = h.enabled != crate::hidden_area::ELLIPSE;
        if ui::checkbox(c"Headset lens shape", &mut lens) && h.enabled != 0 {
            h.enabled = if lens { crate::hidden_area::LENS } else { crate::hidden_area::ELLIPSE };
            changed = true;
        }
        tooltip_allow_disabled(c"Use the exact visible area the VR runtime reports for each lens. Off: an ellipse sized by the slider below.");
        let lens_used = h.enabled == crate::hidden_area::LENS && outlines.is_some();
        match &outlines {
            Some((left, right)) => ui::text_disabled(
                c"Runtime lens shape: %d / %d points",
                &[Arg::I(*left as i32), Arg::I(*right as i32)],
            ),
            None => ui::text_disabled(c"The runtime gives no lens shape: ellipse", &[]),
        }
        ui::begin_disabled(lens_used);
        changed |= ui::slider_float(
            c"Visible radius",
            &mut h.radius,
            crate::hidden_area::MIN_RADIUS,
            crate::hidden_area::MAX_RADIUS,
            c"%.0f %%",
        );
        tooltip_allow_disabled(c"The ellipse's size as a percentage of the eye's field of view: 100%% touches its edges, 141%% masks nothing inside it.\nLower it until a dark border appears at the edge of the lens, then raise it until the border is gone.");
        ui::end_disabled();
        ui::end_disabled();
        *h = crate::hidden_area::cvr_hidden_area_normalize(*h);
        if h.enabled != 0 {
            let mut s = HiddenAreaStatus::default();
            (rt.hidden_area_status)(&mut s);
            if s.masked[0] == 0 && s.masked[1] == 0 {
                ui::text_disabled(c"Waiting for the scene depth", &[]);
            } else if crate::engine_stereo::enabled() {
                ui::text_disabled(c"Masked %.1f %% of pixels (both eyes)", &[Arg::F(s.hidden_percent[0] as f64)]);
            } else {
                ui::text_disabled(
                    c"Masked %.1f %% / %.1f %% of pixels (MAIN / VRCAM)",
                    &[
                        Arg::F(s.hidden_percent[0] as f64),
                        Arg::F(s.hidden_percent[1] as f64),
                    ],
                );
            }
        }
        ui::pop_id();
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"CAMERA OFFSET", 0) {
        const HEAD_TIP: &core::ffi::CStr = c"Standing head camera offset applied to both eyes on foot. Zero = default neutral camera position.";
        changed |= ui::slider_float(c"Head X right", &mut st.xrHeadOffsetX, -0.50, 0.50, c"%.3f m");
        ui::tooltip(HEAD_TIP);
        changed |= ui::slider_float(c"Head Y forward", &mut st.xrHeadOffsetY, -0.50, 0.50, c"%.3f m");
        ui::tooltip(HEAD_TIP);
        changed |= ui::slider_float(c"Head Z up", &mut st.xrHeadOffsetZ, -0.50, 0.50, c"%.3f m");
        ui::tooltip(HEAD_TIP);
        changed |= checkbox_int(c"Disable Mouse Y (Pitch)", &mut st.xrDisableMouseY);
        ui::tooltip(c"Suppress mouse/right-stick pitch so only the HMD controls vertical look. Applied by the CET VRIK mod and the XInput merge. On by default.");
        ui::rec_section_end();
    }
    changed
}

/// # Safety
/// `state` is the panel's LiveControlsUiState; `foveated_editing` is null or a writable bool.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_live_controls_general(
    state: *mut LiveControlsUiState,
    foveated_editing: *mut bool,
) -> bool {
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let mut changed = draw_live_controls_display(st);
    changed |= draw_live_controls_foveated(st, foveated_editing);
    changed
}

/// SliderIntClamped: widgets::SliderInt on a copy, clamped back.
/// The PSVR2 Toolkit audio companion's settings (plugins/cyber_engine_tweaks/mods/PSVR2 Haptics/settings.ini beside the
/// game's exe): read once a second, written through a temporary file replaced in one move (main's 0.2.4).
fn toolkit_audio_settings() {
    struct Audio {
        enabled: bool,
        valid: bool,
        strength: i32,
        last_read: u64,
        error: bool,
    }
    static AUDIO: Mutex<Audio> = Mutex::new(Audio { enabled: false, valid: false, strength: 35, last_read: 0, error: false });
    let mut a = AUDIO.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("plugins/cyber_engine_tweaks/mods/PSVR2 Haptics/settings.ini")))
    else {
        return;
    };
    // SAFETY: a plain Win32 call.
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    if now.wrapping_sub(a.last_read) > 1000 {
        a.last_read = now;
        let (mut version, mut enabled, mut strength) = (-1i32, -1i32, -1i32);
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                let number = |key: &str| line.strip_prefix(key).and_then(leading_int);
                if let Some(n) = number("Version=") {
                    version = n;
                }
                if let Some(n) = number("AudioEnabled=") {
                    enabled = n;
                }
                if let Some(n) = number("AudioStrength=") {
                    strength = n;
                }
            }
        }
        a.valid = version == 1 && (enabled == 0 || enabled == 1) && (0..=300).contains(&strength);
        if a.valid {
            a.enabled = enabled != 0;
            a.strength = strength;
        }
    }
    ui::begin_disabled(!a.valid);
    let mut edited = ui::checkbox(c"Toolkit audio haptics", &mut a.enabled);
    edited |= slider_int_clamped(c"Toolkit audio strength (%)", &mut a.strength, 0, 300);
    ui::end_disabled();
    if edited {
        let mut temporary = path.clone().into_os_string();
        temporary.push(".f10.tmp");
        let text = format!("Version=1\nAudioEnabled={}\nAudioStrength={}\n", a.enabled as i32, a.strength);
        let written = std::fs::write(&temporary, text).is_ok()
            // std's rename is MoveFileExW(MOVEFILE_REPLACE_EXISTING)
            && std::fs::rename(&temporary, &path).is_ok();
        a.error = !written;
        a.last_read = 0;
    }
    if !a.valid {
        ui::text_wrapped(c"Toolkit audio companion settings missing or invalid. Install the PSVR2Toolkit audio settings companion.", &[]);
    }
    if a.error {
        ui::text_wrapped(c"%s", &[Arg::S(c"Unable to save Toolkit audio settings.".as_ptr())]);
    }
    ui::text_wrapped(c"Applies live through the updated Toolkit bridge. Captures default playback audio; weapon effects and adaptive triggers are separate. The driving-only channel and grip controls below apply to the separate port road/engine effect.", &[]);
}
/// sscanf's %d: blanks, a sign and the digits that follow; None without a digit.
fn leading_int(v: &str) -> Option<i32> {
    let t = v.trim_start();
    let (sign, digits) = match t.as_bytes().first() {
        Some(b'-') => (-1i64, &t[1..]),
        Some(b'+') => (1, &t[1..]),
        _ => (1, t),
    };
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return None;
    }
    digits[..end].parse::<i64>().ok().map(|n| (sign * n).clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}
fn slider_int_clamped(label: &core::ffi::CStr, value: &mut i32, min: i32, max: i32) -> bool {
    let mut temp = *value;
    let changed = ui::slider_int(label, &mut temp, min, max);
    if changed {
        *value = temp.clamp(min, max);
    }
    changed
}

// ---- the live controls: FRAMEGEN -----------------------------------------------------------------------------------

/// What the FRAMEGEN section asks of the C++ half.
#[repr(C)]
pub struct FramegenRuntime {
    /// cvr::framegen::ActiveBackend: 0 FidelityFX, 1 NVIDIA OFA + FidelityFX, 2 DLSS Frame Generation.
    active_backend: extern "C" fn() -> i32,
    /// cvr::framegen::dlssg::Reason(provider): 0 NVIDIA's DLSS-G, 1 ANR FG.
    dlssg_reason: extern "C" fn(u8) -> *const core::ffi::c_char,
    /// cvr::framegen::GetRuntimeStatus's text into a 160-byte buffer.
    runtime_status: extern "C" fn(*mut core::ffi::c_char),
}
/// The frame generation panel's table, built here (formerly src/Overlay/OverlayPanels.cpp's).
mod framegen_table {
    use super::FramegenRuntime;
    use core::ffi::c_char;
    /// cvr::framegen::GetRuntimeStatus's text into the caller's 160 bytes.
    extern "C" fn runtime_status(out: *mut c_char) {
        let mut text = [0u8; 160];
        cvr_gpu::framegen_core::cvr_framegen_runtime_status(text.as_mut_ptr());
        // SAFETY: the caller's 160 bytes.
        unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), out.cast(), text.len()) };
    }
    extern "C" fn dlssg_reason(provider: u8) -> *const c_char {
        crate::dlssg_native::reason_of(provider)
    }
    pub(super) static RT: FramegenRuntime = FramegenRuntime {
        active_backend: cvr_gpu::framegen_core::cvr_framegen_active_backend,
        dlssg_reason,
        runtime_status,
    };
}
static FRAMEGEN_RUNTIME: AtomicPtr<FramegenRuntime> = AtomicPtr::new((&raw const framegen_table::RT).cast_mut());
#[no_mangle]
pub extern "C" fn cvr_overlay_framegen_attach(runtime: *const FramegenRuntime) {
    FRAMEGEN_RUNTIME.store(runtime as *mut FramegenRuntime, Release);
}
const BACKEND_FIDELITYFX: i32 = 0;
const BACKEND_NVIDIA: i32 = 1;
const BACKEND_DLSSG: i32 = 2;
const BACKEND_ANR: i32 = 3;
const BACKEND_FSR3_INTERPOLATION: i32 = 4;
const BACKEND_FSR3_EXTRAPOLATION: i32 = 5;

/// DrawLiveControls' FRAMEGEN section: the generator, its backend and what the GPU allows of it, the optical flow's
/// scale, adaptive pacing, the runtime's status line.
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_live_controls_framegen(state: *mut LiveControlsUiState) -> bool {
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    // SAFETY: attached at the C++ half's static initialisation.
    let rt = unsafe { &*FRAMEGEN_RUNTIME.load(Acquire) };
    let fg = framegen_settings(st);
    let mut changed = false;
    let active = (rt.active_backend)();
    let ofa = crate::framegen_generator::nvidia_optical_flow_status();
    let downgraded = fg.enabled && fg.flow_scale != 0 && active == BACKEND_FIDELITYFX;

    if ui::collapsing_header(c"FRAME GENERATION", DEFAULT_OPEN) {
        changed |= ui::checkbox(c"Enable frame generation", &mut fg.enabled);
        ui::tooltip(c"Generates intermediate stereo frames from game motion vectors and depth to reach headset refresh rate.");
        let mut row = fg.backend.clamp(0, 5);
        if ui::combo_z(
            c"Frame generator",
            &mut row,
            b"FidelityFX\0NVIDIA OFA + FidelityFX\0NVIDIA DLSS Frame Generation\0ANR FG (Apex Neural Rendering)\0FSR3 interpolation\0FSR3 extrapolation\0\0",
        ) {
            fg.backend = row.clamp(0, 5);
            changed = true;
        }
        ui::tooltip(c"Selects the stereo frame generation backend. Interpolation inserts a smooth midpoint frame; Extrapolation shows the real frame first and predicts a half-frame on spare cycles.");
        use cvr_gpu::framegen_core::FSR3_NO_OPTICAL_FLOW;
        if fg.backend == BACKEND_FSR3_INTERPOLATION {
            let mut flow = fg.flags & FSR3_NO_OPTICAL_FLOW == 0;
            if ui::checkbox(c"FSR3 optical flow", &mut flow) {
                fg.flags = if flow { fg.flags & !FSR3_NO_OPTICAL_FLOW } else { fg.flags | FSR3_NO_OPTICAL_FLOW };
                changed = true;
            }
            ui::tooltip(c"Use FSR3 optical flow to refine motion vectors for particles and disocclusions.");
        }
        if fg.backend == BACKEND_NVIDIA && !(ofa == 0 || downgraded) && fg.flow_scale != 0 {
            changed |= ui::combo_z(
                c"NVIDIA quality",
                &mut fg.quality,
                b"Fast (performance)\0Medium (balanced)\0Slow (best)\0\0",
            );
            ui::tooltip(c"NVIDIA optical flow's performance level. Does not affect FidelityFX.");
        }
        if fg.backend == BACKEND_FIDELITYFX || fg.backend == BACKEND_NVIDIA {
            let mut scale = match fg.flow_scale {
                100 => 4,
                75 => 3,
                50 => 2,
                25 => 1,
                0 => 0,
                _ => 2,
            };
            if ui::combo_z(
                c"Optical flow",
                &mut scale,
                b"Off (game vectors only)\025%\050%\075%\0100%\0\0",
            ) {
                fg.flow_scale = match scale {
                    4 => 100,
                    3 => 75,
                    2 => 50,
                    1 => 25,
                    0 => 0,
                    _ => 50,
                };
                changed = true;
            }
            ui::tooltip(c"The game's motion vectors already describe almost all motion; optical flow adds GPU time and memory for what they miss (some particles and effects).");
        }
        changed |= ui::checkbox(c"Adaptive real-frame pacing", &mut fg.auto_pace);
        ui::tooltip(c"Up to half headset refresh. Leaves more GPU time for generated frames when adjacent real frames are being missed.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"STATUS & INFO", DEFAULT_OPEN) {
        if fg.backend == BACKEND_DLSSG && fg.enabled && active != BACKEND_DLSSG {
            ui::text_wrapped(
                c"DLSS Frame Generation is not available here (%s); FidelityFX is used.",
                &[Arg::S((rt.dlssg_reason)(0))],
            );
        } else if fg.backend == BACKEND_ANR && fg.enabled && active != BACKEND_ANR {
            ui::text_wrapped(c"ANR FG is not available here (%s); FidelityFX is used.", &[Arg::S((rt.dlssg_reason)(1))]);
        } else if fg.backend == BACKEND_NVIDIA && (ofa == 0 || downgraded) {
            ui::text_wrapped(
                c"NVIDIA optical flow is not available on this GPU; FidelityFX optical flow is used (NVIDIA quality does not apply).",
                &[],
            );
        }
        if fg.backend == BACKEND_DLSSG {
            ui::text_wrapped(c"NVIDIA's frame generation model on the game's motion vectors and depth. Highest quality, RTX 40/50.", &[]);
        } else if fg.backend == BACKEND_ANR {
            ui::text_wrapped(c"Apex Neural Rendering's frame generation model (beta), run as a DLSS-G provider on the game's motion vectors and depth. Any recent NVIDIA, AMD or Intel GPU.", &[]);
        } else if fg.backend == BACKEND_FSR3_EXTRAPOLATION {
            ui::text_wrapped(c"The real stereo pair is shown first. A spare display cycle can show a half-frame prediction from its motion vectors.", &[]);
        } else {
            ui::text_wrapped(c"Uses game motion vectors and depth in both eyes. Adds one intermediate frame between real frames.", &[]);
        }
        ui::separator();
        let mut text = [0 as core::ffi::c_char; 160];
        (rt.runtime_status)(text.as_mut_ptr());
        ui::text_wrapped(c"%s", &[Arg::S(text.as_ptr())]);
        ui::rec_section_end();
    }
    changed
}

// ---- the live controls: HUD ----------------------------------------------------------------------------------------

/// The HUD section's element combo: `static int element=10;` (the minimap).
static HUD_ELEMENT: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(10);
/// cvr::hud::Elements' labels as C strings, for the element combo.
fn hud_element_labels() -> &'static [std::ffi::CString] {
    static LABELS: std::sync::OnceLock<Vec<std::ffi::CString>> = std::sync::OnceLock::new();
    LABELS.get_or_init(|| {
        cvr_settings::hud_layout::ELEMENTS
            .iter()
            .map(|e| std::ffi::CString::new(e.label).expect("a label without NUL"))
            .collect()
    })
}

/// DrawLiveControls' HUD section: the HUD panel, how it follows, its depth and what keeps it in front of the world and
/// the hands, its look; the interactions / dialogs panel; one HUD element's place, size and opacity.
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_live_controls_hud(state: *mut LiveControlsUiState) -> bool {
    use cvr_settings::hud_layout::{self, ElementSettings};
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let mut changed = false;
    if ui::collapsing_header(c"MAIN HUD PANEL", DEFAULT_OPEN) {
        changed |= checkbox_int(c"Enable HUD panel", &mut st.xrHudPanel);
        changed |= ui::combo(
            c"Follow",
            &mut st.xrHudFollowMode,
            &[c"Head / free-look cone", c"Body rotation"],
        );
        ui::begin_disabled(st.xrHudFollowMode != 0);
        changed |= ui::slider_float(
            c"Free-look cone",
            &mut st.xrHudFollowDeg,
            5.0,
            90.0,
            c"%.1f deg",
        );
        tooltip_allow_disabled(c"Catch up beyond the cone, or after 3 seconds at rest when the yaw offset is over 10 degrees inside it.");
        ui::end_disabled();
        changed |= ui::slider_float(c"HUD FOV", &mut st.xrHudFov, 30.0, 120.0, c"%.1f deg");
        changed |= checkbox_int(c"Stereo depth", &mut st.xrHudStereoDepth);
        ui::tooltip(c"Off: the HUD has the same direction in both eyes.\nOn: place it at the selected physical depth.");
        ui::begin_disabled(st.xrHudStereoDepth == 0);
        changed |= ui::slider_float(c"Depth", &mut st.xrHudDistance, 0.5, 5.0, c"%.2f m");
        changed |= checkbox_int(c"Keep HUD in front of the world", &mut st.xrHudClearance);
        tooltip_allow_disabled(c"The HUD comes closer when a wall or a person is nearer than Depth.\nOff: always at Depth.");
        ui::begin_disabled(st.xrHudClearance == 0);
        changed |= ui::slider_float(
            c"Grow when brought closer",
            &mut st.xrHudClearanceGrow,
            0.0,
            1.0,
            c"%.2f",
        );
        tooltip_allow_disabled(c"0: same size on screen. 1: same size in the world.");
        changed |= checkbox_int(
            c"Hands push the HUD out of view",
            &mut st.xrHudClearanceHands,
        );
        tooltip_allow_disabled(c"While a hand is in front of the HUD, the HUD grows until its elements leave the view, so your hands are not covered by it.");
        ui::begin_disabled(st.xrHudClearanceHands == 0);
        changed |= ui::slider_float(
            c"Out-of-view amount",
            &mut st.xrHudClearanceHandsScale,
            1.0,
            3.0,
            c"%.2fx",
        );
        tooltip_allow_disabled(c"How far the HUD moves out while a hand is in front of it.\n1: not at all. 2: to the edge of the view, a small head turn away. 3: fully out of view.");
        ui::end_disabled();
        ui::end_disabled();
        ui::end_disabled();
        changed |= ui::slider_float(c"Brightness", &mut st.xrHudBrightness, 0.25, 3.0, c"%.2fx");
        changed |= ui::slider_float(c"Shadow / outline", &mut st.xrHudShadow, 0.0, 2.0, c"%.2fx");
        changed |= ui::slider_float(c"Glow", &mut st.xrHudGlow, 0.0, 2.0, c"%.2fx");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"INTERACTIONS / DIALOGS", DEFAULT_OPEN) {
        changed |= checkbox_int(
            c"World-space interactions / dialogs",
            &mut st.xrInteractionPanel,
        );
        changed |= ui::slider_float(
            c"Interaction free-look cone",
            &mut st.xrInteractionFollowDeg,
            0.0,
            90.0,
            c"%.1f deg",
        );
        ui::tooltip(
            c"Interaction prompts and dialog choices share this panel. It follows only beyond the cone; no delayed catch-up at rest.",
        );
        changed |= ui::slider_float(
            c"Loot free-look cone",
            &mut st.xrLootFollowDeg,
            0.0,
            90.0,
            c"%.1f deg",
        );
        ui::tooltip(
            c"Used while the loot panel and item description are visible. Default: 10 degrees.",
        );
        changed |= ui::slider_float(
            c"Interaction distance",
            &mut st.xrInteractionDistance,
            0.5,
            5.0,
            c"%.2f m",
        );
        changed |= checkbox_int(c"Prompt at the object's depth", &mut st.xrInteractionAnchor);
        ui::tooltip(c"The prompt sits 10 cm in front of the object it names.\nInteraction distance is then used only when nothing is targeted.");
        changed |= ui::slider_float(
            c"Interaction FOV",
            &mut st.xrInteractionFov,
            30.0,
            120.0,
            c"%.1f deg",
        );
        ui::tooltip(c"Angular size of the interaction and dialog prompt panel.");
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"HUD ELEMENT LAYOUT", DEFAULT_OPEN) {
        let labels: Vec<&core::ffi::CStr> = hud_element_labels().iter().map(|s| s.as_c_str()).collect();
        let mut element = HUD_ELEMENT.load(Relaxed);
        ui::combo(c"Element", &mut element, &labels);
        HUD_ELEMENT.store(element, Relaxed);
        let element = element.clamp(0, hud_layout::COUNT as i32 - 1) as usize;
        if !hud_layout::status()[element].available {
            ui::text_disabled(
                c"Not currently visible in gameplay; settings are still saved.",
                &[],
            );
        }
        // SAFETY: cvr::hud::LayoutSettings, 40 ElementSettings of 20 bytes, held as 200 u32 of the same alignment.
        let elements =
            unsafe { &mut *(st.hudElements.as_mut_ptr() as *mut [ElementSettings; hud_layout::COUNT]) };
        let transform = &mut elements[element];
        changed |= checkbox_int(c"Show element", &mut transform.visible);
        changed |= ui::slider_float(c"Horizontal offset", &mut transform.x, -100.0, 100.0, c"%.1f %%");
        changed |= ui::slider_float(c"Vertical offset", &mut transform.y, -100.0, 100.0, c"%.1f %%");
        changed |= ui::slider_float(c"Size", &mut transform.scale, 0.1, 3.0, c"%.2fx");
        changed |= ui::slider_float(c"Opacity", &mut transform.opacity, 0.0, 1.0, c"%.2f");
        if ui::button(c"Reset element") {
            *transform = ElementSettings::DEFAULT;
            changed = true;
        }
        ui::same_line();
        if ui::button(c"Reset all elements") {
            *elements = [ElementSettings::DEFAULT; hud_layout::COUNT];
            changed = true;
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"FPS OVERLAY", 0) {
        changed |= draw_fps_overlay_settings(st);
        ui::rec_section_end();
    }
    changed
}

// ---- the live controls: CONTROLS -----------------------------------------------------------------------------------

/// What the CONTROLS section asks of the C++ half.
#[repr(C)]
pub struct ControlsRuntime {
    /// The FBT calibration's step, availability, start and cancel (fbt_calibration.rs).
    calibration_step: extern "C" fn() -> i32,
    calibration_available: extern "C" fn() -> bool,
    start_calibration: extern "C" fn(),
    cancel_calibration: extern "C" fn(),
    /// OpenXRManager::SetWeaponAimEnable.
    set_weapon_aim_enable: extern "C" fn(i32),
}
// SAFETY: the table holds plain functions.
unsafe impl Sync for ControlsRuntime {}
static CONTROLS_RT: ControlsRuntime = ControlsRuntime {
    calibration_step: crate::fbt_calibration::cvr_cpp_fbt_calibration_step,
    calibration_available: crate::fbt_calibration::calibration_available,
    start_calibration: crate::fbt_calibration::start_calibration,
    cancel_calibration: crate::fbt_calibration::cvr_cpp_fbt_cancel_calibration,
    set_weapon_aim_enable: xr::set_weapon_aim_enable,
};
/// The FULL-BODY TRACKING section (formerly cvr::fbt::game::DrawSettingsSection, Fbt/Game/Menu.cpp): the calibration's
/// button for its step (in game only), and the switches, each needing the one before.
fn fbt_settings(rt: &ControlsRuntime) {
    use cvr_settings::fbt_settings::{enabled, set_enabled, ARMS, LEGS, SLIME_JOINTS, SPINE, STICK_STEPS};
    if !ui::collapsing_header(c"FULL-BODY TRACKING", 0) {
        return;
    }
    match (rt.calibration_step)() {
        0 => {
            let available = (rt.calibration_available)();
            ui::begin_disabled(!available);
            if ui::button(c"Calibrate full-body tracking") {
                (rt.start_calibration)();
            }
            tooltip_allow_disabled(c"Three steps: look ahead at the horizon line, press both triggers;\nstand straight, arms along the body, look down, press both triggers;\nthen the T-pose on the cross until the countdown ends.\nNeeds the Vive Trackers on the waist and both feet.");
            ui::end_disabled();
            if !available {
                ui::text_colored([1.0, 0.75, 0.2, 1.0], c"Full-body calibration works in game only: load a save first.", &[]);
            }
        }
        1 => {
            if ui::button(c"Step 1: look ahead at the horizon line, then press both triggers (press to cancel)") {
                (rt.cancel_calibration)();
            }
            ui::tooltip(c"Release both triggers, take the pose, then pull both together.");
        }
        2 => {
            if ui::button(c"Step 2: arms down, look down, then press both triggers (press to cancel)") {
                (rt.cancel_calibration)();
            }
            ui::tooltip(c"Release both triggers, take the pose, then pull both together.");
        }
        _ => {
            if ui::button(c"Step 3: face the cross: head on its top, arms straight out along its arms, until the countdown ends (press to keep V's arms)") {
                (rt.cancel_calibration)();
            }
            ui::tooltip(c"Stand facing the cross; the dots turn green on their marks, then the countdown runs.");
        }
    }
    let mut slime_joints = enabled(SLIME_JOINTS);
    if ui::checkbox(c"SlimeVR chest, knees and elbows", &mut slime_joints) {
        set_enabled(SLIME_JOINTS, slime_joints);
    }
    ui::tooltip(c"Use SlimeVR's anatomical joint trackers, assigned Chest, Left/Right Knee and Left/Right Elbow in SteamVR.\nCalibrate with the chest tracker active. Knees require legs; chest requires spine; elbows require arms.\nMissing optional trackers fall back to the normal IK. Physical Vive trackers need different joint offsets.");
    let mut legs = enabled(LEGS);
    if ui::checkbox(c"V's legs follow the trackers", &mut legs) {
        set_enabled(LEGS, legs);
    }
    ui::tooltip(c"V's hips and legs follow your waist and foot trackers (needs a calibration).\nThe spine, head and arms stay as before.");
    ui::begin_disabled(!legs);
    let mut steps = enabled(STICK_STEPS);
    if ui::checkbox(c"Animate feet during stick movement", &mut steps) {
        set_enabled(STICK_STEPS, steps);
    }
    tooltip_allow_disabled(c"Adds steps at your in-game walking or running speed. Moving your real feet takes priority.");
    let mut spine = enabled(SPINE);
    if ui::checkbox(c"V's spine and head follow the headset", &mut spine) {
        set_enabled(SPINE, spine);
    }
    tooltip_allow_disabled(c"V's spine bends from your hips to your headset, V's eyes on your view (with the legs on).\nThe arms stay as before.");
    ui::begin_disabled(!spine);
    let mut arms = enabled(ARMS);
    if ui::checkbox(c"V's arms follow the controllers", &mut arms) {
        set_enabled(ARMS, arms);
    }
    tooltip_allow_disabled(c"V's arms reach your controllers with V's arm length set by the calibration (with the spine on).\nOff: the arms as before.");
    ui::end_disabled();
    ui::end_disabled();
    ui::rec_section_end();
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CvrFaceSettings {
    enabled: u8,
    mouth: u8,
    blink: u8,
    eyes: u8,
    brows: u8,
    port: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CvrFaceStatus {
    listening: u8,
    hooks: u8,
    bound: u8,
    _pad: u8,
    socket_error: i32,
    save_error: i32,
    fresh: u32,
    mapped: u32,
    packets: u64,
    malformed: u64,
    owner_passes: u64,
    facial_passes: u64,
    writes: u64,
    faults: u64,
    rejected: u64,
}

extern "C" {
    fn cvr_cpp_face_get_settings(out: *mut CvrFaceSettings);
    fn cvr_cpp_face_set_settings(settings: *const CvrFaceSettings);
    fn cvr_cpp_face_get_status(out: *mut CvrFaceStatus);
}

/// The FACE TRACKING section (src/Anim/FaceTracking.cpp): Quest Pro / Steam Link ALT OSC in interactive mirrors.
fn face_tracking_settings() {
    if !ui::collapsing_header(c"FACE TRACKING", 0) {
        return;
    }
    let mut s = CvrFaceSettings::default();
    // SAFETY: plain repr(C) struct filled by src/Anim/FaceTracking.cpp.
    unsafe { cvr_cpp_face_get_settings(&mut s) };
    let mut enabled = s.enabled != 0;
    let mut mouth = s.mouth != 0;
    let mut blink = s.blink != 0;
    let mut eyes = s.eyes != 0;
    let mut brows = s.brows != 0;
    let mut changed = false;
    changed |= ui::checkbox(c"Quest Pro face tracking in mirrors (experimental)", &mut enabled);
    ui::text_wrapped(c"Steam Link ALT OSC. Applies to V in interactive mirrors; story scenes retain their animation.", &[]);
    ui::begin_disabled(!enabled);
    changed |= ui::checkbox(c"Smile and mouth", &mut mouth);
    changed |= ui::checkbox(c"Blink", &mut blink);
    changed |= ui::checkbox(c"Eye direction", &mut eyes);
    changed |= ui::checkbox(c"Eyebrows", &mut brows);
    ui::end_disabled();
    ui::text(c"OSC port: %d (localhost)", &[Arg::I(s.port)]);
    let mut st = CvrFaceStatus::default();
    // SAFETY: plain repr(C) struct filled by src/Anim/FaceTracking.cpp.
    unsafe { cvr_cpp_face_get_status(&mut st) };
    if st.save_error != 0 {
        ui::text_wrapped(c"Settings apply this session, but saving face_tracking.ini failed.", &[]);
    }
    if enabled {
        if st.hooks == 0 {
            ui::text_wrapped(c"Facial adapter unavailable for this game build.", &[]);
        } else if st.socket_error == 10048 || st.socket_error == 10013 {
            ui::text_wrapped(c"OSC port is busy or unavailable. Close the face diagnostic or another listener, or change port in face_tracking.ini.", &[]);
        } else if st.socket_error != 0 {
            ui::text(c"OSC socket error: %d", &[Arg::I(st.socket_error)]);
        } else if st.fresh == 0 {
            ui::text_wrapped(c"Waiting for face data. Enable Steam Link face sharing and ALT OSC output.", &[]);
        } else {
            ui::text(c"Live face channels: %u", &[Arg::U(u64::from(st.fresh))]);
        }
        if st.bound != 0 {
            ui::text(c"V's mirror rig: %u mapped controls", &[Arg::U(u64::from(st.mapped))]);
        } else {
            ui::text_wrapped(c"Open an interactive mirror to connect V's face.", &[]);
        }
    }
    if changed {
        s.enabled = u8::from(enabled);
        s.mouth = u8::from(mouth);
        s.blink = u8::from(blink);
        s.eyes = u8::from(eyes);
        s.brows = u8::from(brows);
        // SAFETY: plain repr(C) struct read by src/Anim/FaceTracking.cpp.
        unsafe { cvr_cpp_face_set_settings(&s) };
    }
    ui::rec_section_end();
}
/// The hand aim switch: `static bool s_weaponAim = true;` -- the backend's m_weaponAimEnable also starts at 1.
static WEAPON_AIM: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// DrawLiveControls' CONTROLS section: movement & comfort, weapons & menus, and haptics (Page 0: CONTROLS).
///
/// # Safety
/// `state` is the panel's LiveControlsUiState.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_live_controls_controls(state: *mut LiveControlsUiState) -> bool {
    // SAFETY: attached at the C++ half's static initialisation.
    let rt = &CONTROLS_RT;
    // SAFETY: the caller's snapshot.
    let Some(st) = (unsafe { state.as_mut() }) else {
        return false;
    };
    let mut changed = false;

    if ui::collapsing_header(c"MOVEMENT & COMFORT", DEFAULT_OPEN) {
        changed |= checkbox_int(c"Left-handed controls", &mut st.xrLeftHanded);
        ui::tooltip(
            c"The two controllers trade roles: the left trigger fires and the right one aims, the right stick walks and the left one turns, dashes and crouches. X jumps, Y drops the magazine, A reloads and interacts, B switches weapons, and the right stick click is the D-pad.",
        );
        if st.xrLeftHanded != 0 {
            changed |= ui::combo_z(
                c"Left-handed bindings",
                &mut st.xrLeftHandedBindings,
                b"Same as right-handed\0Left stick walks, buttons mirrored\0Left stick turns, buttons mirrored\0\0",
            );
            ui::tooltip(
                c"Same as right-handed: only triggers and grips move to the weapon hand.\nLeft stick walks: buttons mirrored, sticks unchanged.\nLeft stick turns: buttons and sticks both mirrored.",
            );
        }
        let mut move_source = st.xrMovementSource;
        if !(0..=3).contains(&move_source) {
            move_source = (st.xrMovementControl != 0) as i32;
        }
        if ui::combo(
            c"Move source",
            &mut move_source,
            &[c"Game (camera)", c"HMD (head)", c"Left hand", c"Right hand"],
        ) {
            st.xrMovementSource = move_source;
            st.xrMovementControl = (move_source != 0) as i32;
            changed = true;
        }
        ui::tooltip(
            c"Game: left stick walks the way the camera faces (vanilla).\nHMD: walks where the headset faces.\nLeft/Right hand: walks where that controller points. Vehicles always keep game heading.",
        );
        changed |= ui::combo_z(
            c"Sprint",
            &mut st.xrSprintMode,
            b"Hold the left stick forward\0Click the left stick\0\0",
        );
        ui::tooltip(
            c"Hold the left stick forward: holding the stick at the stop sprints (default).\nClick the left stick: clicking sprints until the stick is released.",
        );
        let mut analog_movement = st.xrMovementSpeedMode == 1;
        if ui::checkbox(c"Analog movement", &mut analog_movement) {
            st.xrMovementSpeedMode = analog_movement as i32;
            changed = true;
        }
        ui::tooltip(c"On: speed follows left-stick travel. Off: fixed-speed movement (default).\nVehicle controls keep their existing response.");
        ui::begin_disabled(!analog_movement);
        let mut left_deadzone = (st.xrLeftStickDeadzone * 100.0 + 0.5) as i32;
        let mut right_deadzone = (st.xrRightStickDeadzone * 100.0 + 0.5) as i32;
        let mut full_input = (st.xrMaxInputThreshold * 100.0 + 0.5) as i32;
        if ui::slider_int_fmt(c"Left stick deadzone", &mut left_deadzone, 0, 30, c"%d%%") {
            st.xrLeftStickDeadzone = left_deadzone as f32 * 0.01;
            changed = true;
        }
        tooltip_allow_disabled(c"Inner deadzone percentage for the left thumbstick when analog movement is enabled.");
        if ui::slider_int_fmt(c"Right stick deadzone", &mut right_deadzone, 0, 30, c"%d%%") {
            st.xrRightStickDeadzone = right_deadzone as f32 * 0.01;
            changed = true;
        }
        tooltip_allow_disabled(c"Inner deadzone percentage for the right thumbstick when analog movement is enabled.");
        if ui::slider_int_fmt(c"Full input threshold", &mut full_input, 80, 100, c"%d%%") {
            st.xrMaxInputThreshold = full_input as f32 * 0.01;
            changed = true;
        }
        tooltip_allow_disabled(c"Raw travel that produces full analog input and activates sprint, dash and crouch.\nUsable travel between the deadzone and this threshold maps to 0-100%%.");
        ui::end_disabled();
        changed |= checkbox_int(c"Snap turn", &mut st.xrSnapTurn);
        ui::tooltip(
            c"Convert the right-stick X axis into discrete snap pulses instead of smooth rotation. Helps with motion sickness.",
        );
        if st.xrSnapTurn != 0 {
            changed |= ui::slider_float(
                c"Snap angle",
                &mut st.xrSnapTurnAngleDeg,
                10.0,
                90.0,
                c"%.0f deg",
            );
            ui::tooltip(c"Rotation angle in degrees for each snap turn pulse.");
        }
        changed |= checkbox_int(c"Physical crouch", &mut st.xrPhysicalCrouch);
        ui::tooltip(c"Ducking physically in roomscale automatically crouches V in-game; standing back up releases crouch.");
        ui::begin_disabled(st.xrPhysicalCrouch == 0);
        let mut crouch_cm = st.xrPhysicalCrouchDepth * 100.0;
        if ui::slider_float(
            c"Physical crouch depth",
            &mut crouch_cm,
            15.0,
            55.0,
            c"%.0f cm",
        ) {
            st.xrPhysicalCrouchDepth = crouch_cm * 0.01;
            changed = true;
        }
        tooltip_allow_disabled(c"Head height drop required to enter physical crouch (after lean compensation). Standing back up releases crouch.");
        ui::end_disabled();
        changed |= checkbox_int(c"Breaststroke swimming", &mut st.xrBreaststrokeSwim);
        ui::tooltip(
            c"In water: reach forward with both hands, sweep out and pull back. Gentle strokes swim normally; fast pulls boost. Swim where the headset points, including up/down. To rise, push both hands down from chest level. Pull left stick back to stop.",
        );
        changed |= checkbox_int(c"Ladder grip climbing", &mut st.xrLadderGripClimb);
        ui::tooltip(
            c"Grip a side rail or rung. Pull the hand down to climb up, or move it up to climb down. Release to stop.",
        );
        changed |= checkbox_int(c"Auto finish near ladder top", &mut st.xrLadderAutoFinish);
        ui::tooltip(
            c"After an upward pull near the top, finish climbing even when grips are released. Move the stick or push a held hand upward to cancel.",
        );
        if st.xrLadderAutoFinish != 0 {
            changed |= ui::slider_float(
                c"Ladder finish distance",
                &mut st.xrLadderFinishDistance,
                0.2,
                1.2,
                c"%.2f m",
            );
            ui::tooltip(c"Distance from the top of the ladder at which auto-finish can trigger.");
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"WEAPONS & MENUS", DEFAULT_OPEN) {
        let mut weapon_aim = WEAPON_AIM.load(Relaxed);
        if ui::checkbox(c"Hand aim  (off = Decoupled VR Head Aim)", &mut weapon_aim) {
            (rt.set_weapon_aim_enable)(weapon_aim as i32);
        }
        WEAPON_AIM.store(weapon_aim, Relaxed);
        ui::tooltip(
            c"ON (Hand Aim): the controller points the weapon and VRIK drives the arms.\nOFF (Decoupled VR Head Aim): the weapon follows your head, the game keeps owning its ADS animations, and VRIK stands down for the weapon arm.",
        );
        changed |= ui::checkbox(
            c"Weapon Aim laser dot (where the bullet hits)",
            &mut st.xrWeaponLaserDot,
        );
        ui::tooltip(
            c"Red dot projected from the actual weapon muzzle direction through the game camera -- marks exactly where the bullet will fly.",
        );
        changed |= checkbox_int(c"Immersive holsters", &mut st.xrImmersiveHolsters);
        ui::tooltip(
            c"ON: equipped weapons hang on the body (pistols right hip, blades left hip, rifles over shoulders, knives chest). Reach and squeeze grip to draw or holster.\nOFF: fixed slot per zone (over-shoulder = Slot 1, right hip = Slot 2, left hip = Slot 3).",
        );
        changed |= checkbox_int(c"Hold the gun by the grip", &mut st.xrWeaponGripHold);
        ui::tooltip(
            c"ON: a gun stays in hand only while holding grip; letting go throws/drops it and returns it to the holster once still or far away.\nOFF: gun stays in hand until holstered.",
        );
        changed |= checkbox_int(c"VR melee piercing", &mut st.xrMeleePierce);
        ui::tooltip(
            c"ON: blades physically pierce, skewer, saw through, and lodge inside enemies with compliant hand drag, spine coupling, and native wound VFX.\nOFF: standard VR melee swings only.",
        );
        changed |= checkbox_int(c"Leave pierced blade on grip release", &mut st.xrMeleePierceDrop);
        ui::tooltip(
            c"ON: opening grip while a knife or sword is buried deep leaves it sticking out of the enemy so you can re-grab and pull it out (auto-returns safely if too far).\nOFF: blades stay in hand until pulled free.",
        );
        // greyed out without an eye tracker (the same test as the eye-gaze status: unavailable or unbound)
        ui::begin_disabled(!smart_link_eye_tracker());
        changed |= ui::combo(c"Smart guns follow", &mut st.xrSmartLinkEyes, &[c"Head", c"Eyes"]);
        tooltip_allow_disabled(
            c"Where a smart gun notices targets and draws its targeting frame in your vision.\nHead: where your head looks. Eyes: where your eyes look (eye tracking); back to the head while the tracker loses your eyes.\nEither way, only the barrel decides which target may lock.",
        );
        ui::end_disabled();
        changed |= checkbox_int(c"Reload highlight", &mut st.xrReloadGlow);
        ui::tooltip(c"On: highlights empty magazines, magwells, bolts and slides during physical reload.\nOff: no highlight; physical reload works the same.");
        changed |= slider_int_clamped(c"Scope lens stabilization", &mut st.scopeStabilize, 0, 100);
        ui::tooltip(c"Magnifying scope lenses while moving: share of stabilised image (percent). Higher reduces flicker on lights and grates but softens slightly. 0 = off.");
        changed |= checkbox_int(c"Open the VR menu with a grip swipe", &mut st.xrMenuGesture);
        ui::tooltip(
            c"Hold right grip and sweep straight down to open or close the VR menu.\nOff: only L3 + R3 (both sticks pressed) opens it. Ignored while holding a wheel, ladder, or item.",
        );
        changed |= checkbox_int(c"VR weapon wheel on a held Y", &mut st.xrVrWeaponWheel);
        ui::tooltip(
            c"Hold Y: opens the real-time VR wheel in front of you to pick weapons, arm cyberware, grenades or healing items.\nOff: uses the game's built-in slow-motion wheel.",
        );
        // held data shards (cvr-ffi shard_hold.rs): the neck slot they are read at, and the buzz that guides the hand
        changed |= ui::combo(c"Data shard neck slot", &mut st.xrShardNeckSide, &[c"Left ear (default)", c"Right ear", c"Either ear"]);
        ui::tooltip(c"Take a data shard from its case or where it lies, and put it to this side of your neck to read it.");
        let mut read_cm = st.xrShardReadRange * 100.0;
        if ui::slider_float(c"Data shard read range", &mut read_cm, 5.0, 20.0, c"%.0f cm") {
            st.xrShardReadRange = read_cm * 0.01;
            changed = true;
        }
        ui::tooltip(c"How near the neck slot a held shard has to come to be read.");
        changed |= checkbox_int(c"Data shard guidance buzz", &mut st.xrShardGuide);
        ui::tooltip(c"A buzz that quickens as the hand holding a shard nears the neck slot.");
        if st.xrShardGuide != 0 {
            let mut guide_cm = st.xrShardGuideRange * 100.0;
            if ui::slider_float(c"Data shard guidance range", &mut guide_cm, 10.0, 40.0, c"%.0f cm") {
                st.xrShardGuideRange = guide_cm * 0.01;
                changed = true;
            }
            ui::tooltip(c"How near the neck slot the buzz starts.");
        }
        // the VR shard reader (cvr-ffi menu_shard.rs): its place, its text, the fling that closes it
        changed |= ui::combo(
            c"Shard reader placement",
            &mut st.xrShardPlace,
            &[c"Follows lazily (default)", c"Always facing you", c"Stays where it opened"],
        );
        ui::tooltip(
            c"Where a read shard's panel stays.\nFollows lazily: it keeps before your eyes as you walk, and turns once your head has turned the follow angle away.\nAlways facing you: it turns with your head at once.\nStays where it opened: it stays put and closes when you walk away.",
        );
        if st.xrShardPlace == 0 {
            changed |= ui::slider_float(c"Shard reader follow angle", &mut st.xrShardFollowAngle, 10.0, 60.0, c"%.0f deg");
            ui::tooltip(c"How far your head turns away before the panel turns to face you again.");
        }
        let mut shard_cm = st.xrShardDistance * 100.0;
        if ui::slider_float(c"Shard reader distance", &mut shard_cm, 35.0, 80.0, c"%.0f cm") {
            st.xrShardDistance = shard_cm * 0.01;
            changed = true;
        }
        ui::tooltip(c"How far before your eyes the panel opens.");
        let mut shard_drop_cm = st.xrShardDrop * 100.0;
        if ui::slider_float(c"Shard reader height below the eyes", &mut shard_drop_cm, 0.0, 35.0, c"%.0f cm") {
            st.xrShardDrop = shard_drop_cm * 0.01;
            changed = true;
        }
        ui::tooltip(c"How far below your eyes the panel's centre sits.");
        changed |= slider_int_clamped(c"Shard reader text size", &mut st.xrShardTextSize, 26, 44);
        ui::tooltip(c"The size of a shard's text (the next shard you open).");
        changed |= checkbox_int(c"Fling the shard reader to close", &mut st.xrShardFling);
        ui::tooltip(c"A fast sideways swipe of a fingertip pressed on the panel flings it away and closes it.");
        if st.xrShardFling != 0 {
            changed |= ui::slider_float(c"Shard reader fling speed", &mut st.xrShardFlingSpeed, 0.6, 3.0, c"%.1f m/s");
            ui::tooltip(c"How fast the fingertip must move sideways to fling. Higher: harder to fling by accident.");
            let mut fling_cm = st.xrShardFlingDistance * 100.0;
            if ui::slider_float(c"Shard reader fling distance", &mut fling_cm, 3.0, 15.0, c"%.0f cm") {
                st.xrShardFlingDistance = fling_cm * 0.01;
                changed = true;
            }
            ui::tooltip(c"How far the fingertip must move sideways from where it pressed to fling.");
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"BLADE PROTOCOL (MANTIS / KATANA / KNIFE)", 0) {
        changed |= checkbox_int(c"Enable Blade Protocol", &mut st.bpEnabled);
        ui::tooltip(c"Master switch for native Blade Protocol mechanics (Mantis deploy/climb/backflip, Hybrid blade, 3D parry/deflect, heat, blood, Chiburi, world scratching, solid PhysX blades).");
        ui::begin_disabled(st.bpEnabled == 0);
        changed |= checkbox_int(c"Solid PhysX blades", &mut st.bpPhysx);
        tooltip_allow_disabled(c"Simulate physical blade collision against world geometry and enemies via native PhysX.");
        changed |= checkbox_int(c"Wall stop fallback", &mut st.bpWallStop);
        tooltip_allow_disabled(c"Stop blade penetration at walls when native PhysX walls are inactive or holding a katana/knife.");
        changed |= checkbox_int(c"Hybrid free-arm Mantis Blade", &mut st.bpHybrid);
        tooltip_allow_disabled(c"Deploy a Mantis Blade on your free arm while holding a firearm, katana, or knife.");
        changed |= checkbox_int(c"Dynamic wrist-inertia blade flex", &mut st.bpDynamicBlades);
        tooltip_allow_disabled(c"Subtle spring deflection of Mantis Blades with wrist swing velocity.");
        if st.bpDynamicBlades != 0 {
            changed |= slider_int_clamped(c"Blade flex amplitude", &mut st.bpBladeAmplitude, 0, 100);
            changed |= slider_int_clamped(c"Blade flex response", &mut st.bpBladeResponse, 0, 100);
        }
        changed |= checkbox_int(c"Trigger + wrist flick Mantis deploy", &mut st.bpTriggerDeploy);
        tooltip_allow_disabled(c"Deploy/fold Mantis Blades by squeezing trigger and flicking your wrist. Turn off to deploy only with B or the Weapon Wheel.");
        if st.bpTriggerDeploy != 0 {
            changed |= slider_int_clamped(c"Mantis open sensitivity", &mut st.bpOpenSensitivity, 0, 100);
            changed |= slider_int_clamped(c"Mantis close sensitivity", &mut st.bpCloseSensitivity, 0, 100);
        }
        changed |= checkbox_int(c"Wall climbing & sliding", &mut st.bpClimb);
        tooltip_allow_disabled(c"Anchor deployed Mantis Blades into walls to climb, wall-run, mantle ledges, and slide.");
        if st.bpClimb != 0 {
            changed |= slider_int_clamped(c"Wall slide speed", &mut st.bpClimbSlideSpeed, 25, 100);
            changed |= checkbox_int(c"Wall jump 360 backflip", &mut st.bpClimbBackflip);
        }
        changed |= checkbox_int(c"Aerial dive strike", &mut st.bpAirDive);
        changed |= checkbox_int(c"Charged ground leap / dash", &mut st.bpChargedLeap);
        changed |= checkbox_int(c"3D melee parry & cross-guard", &mut st.bpParry);
        if st.bpParry != 0 {
            changed |= checkbox_int(c"Parry consumes stamina", &mut st.bpParryStamina);
        }
        changed |= checkbox_int(c"3D bullet deflection", &mut st.bpBulletDeflect);
        if st.bpBulletDeflect != 0 {
            changed |= ui::combo(
                c"Bullet reflect aim mode",
                &mut st.bpBulletAimMode,
                &[c"Hybrid (angle + shooter assist)", c"Pure blade angle", c"Auto return to shooter"],
            );
            changed |= checkbox_int(c"Require Lead & Steel perk for bullets", &mut st.bpBulletRequirePerk);
        }
        changed |= checkbox_int(c"Surface scratching & destructibles", &mut st.bpSurfaceScratch);
        changed |= checkbox_int(c"Blade friction heat & thermal burn", &mut st.bpHeat);
        changed |= checkbox_int(c"Arterial blood, Chiburi & cloth wipe", &mut st.bpBlood);
        changed |= checkbox_int(c"Post-mortem corpse dismemberment", &mut st.bpCorpseDismember);
        changed |= checkbox_int(c"Finisher physical resistance", &mut st.bpFinisherResistance);
        changed |= checkbox_int(c"Free-drop katana / knife in grip-hold mode", &mut st.bpDropKatana);
        tooltip_allow_disabled(c"When 'Hold the gun by the grip' is ON, releasing grip drops/balances katanas and knives physically.");
        ui::end_disabled();
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"HEALING", DEFAULT_OPEN) {
        changed |= checkbox_int(c"Healing gestures", &mut st.xrVrHealing);
        ui::tooltip(
            c"ON: grip with the off hand in the grab zone to take out the equipped healing item, then bring the inhaler to your mouth or jab the injector into your body.\nOFF: no healing gestures; the D-pad and the VR wheel still heal.",
        );
        if st.xrVrHealing != 0 {
            changed |= ui::combo(
                c"Grab zone",
                &mut st.xrVrHealingZone,
                &[c"Behind the off-hand shoulder", c"Middle of the chest"],
            );
            ui::tooltip(c"Where the off hand grips to take out a healing item: behind its own shoulder (the left; the right with left-handed controls), or at the middle of the chest.");
            changed |= ui::combo(
                c"Blood Pump",
                &mut st.xrVrHealingPumpTrigger,
                &[c"Heals on grip", c"Heals on a trigger squeeze"],
            );
            ui::tooltip(
                c"Heals on grip: gripping in the grab zone heals at once.\nHeals on a trigger squeeze: hold the grip in the grab zone; each trigger squeeze heals.",
            );
        }
        changed |= checkbox_int(c"D-pad heals", &mut st.xrDpadHeals);
        ui::tooltip(c"ON: D-pad up heals, as in the flat game.\nOFF: D-pad up does nothing; the gestures and the VR wheel still heal.");
        changed |= checkbox_int(c"Choosing a healing item on the wheel heals", &mut st.xrWheelSwitchHeals);
        ui::tooltip(
            c"ON: choosing a different healing item on the VR wheel switches to it and uses it at once.\nOFF: it only switches, so no charge is spent. Choosing the item that is already equipped still heals.",
        );
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"HAPTICS & VIBRATION", DEFAULT_OPEN) {
        let route = &cvr_settings::haptic_route::HAPTIC_ROUTE;
        if cvr_xr::runtime_info::RUNTIME.psvr2() {
            changed |= ui::combo(
                c"PSVR2 haptics output (restart)",
                &mut st.xrPsvr2HapticBackend,
                &[c"OpenXR (standard vibration)", c"Prefer Toolkit (OpenXR fallback)", c"Auto (detect bridge at startup)"],
            );
            ui::tooltip(c"Restart the game after changing output. Toolkit bridge provides adaptive triggers and optional full-game audio haptics.");
            ui::text(
                c"Active output: %s",
                &[Arg::S(if route.toolkit() { c"Toolkit bridge" } else { c"OpenXR" }.as_ptr())],
            );
            if route.pending(true) {
                ui::text_unformatted(c"Saved output will take effect after restarting the game.");
            }
            if !route.bridge_detected() && st.xrPsvr2HapticBackend != 0 {
                ui::text_wrapped(c"No compatible bridge listener detected at startup: using OpenXR. Start bridge BEFORE launching game for advanced haptics.", &[]);
            }
        }
        if route.toolkit() {
            toolkit_audio_settings();
        }
        changed |= checkbox_int(c"Controller vibration", &mut st.xrHaptics);
        ui::tooltip(
            c"Haptics for weapon recoil, melee swings/blocks/parries, belt touch, grenade pins, and audio-derived driving rumble.",
        );
        ui::begin_disabled(st.xrHaptics == 0);
        changed |= ui::slider_float(c"Vibration strength", &mut st.xrHapticScale, 0.0, 2.0, c"%.2fx");
        tooltip_allow_disabled(c"Master multiplier for all VR controller haptic events.");
        if !route.toolkit() {
            changed |= ui::slider_float(c"OpenXR gun/swing/road gain", &mut st.xrOpenXrHapticGain, 0.0, 2.0, c"%.2fx");
            tooltip_allow_disabled(c"Additional output gain for OpenXR haptic pulses.");
        }
        let mut vehicle_audio = st.xrOpenXrVehicleHapticGain > 0.0;
        if ui::checkbox(c"Driving road/engine haptics", &mut vehicle_audio) {
            st.xrOpenXrVehicleHapticGain = if vehicle_audio { 1.0 } else { 0.0 };
            changed = true;
        }
        tooltip_allow_disabled(c"Enable 28-320 Hz audio-derived road and engine rumble in your controllers while driving.");
        changed |= ui::slider_float(
            c"Driving road/engine strength",
            &mut st.xrOpenXrVehicleHapticGain,
            0.0,
            2.0,
            c"%.2fx",
        );
        tooltip_allow_disabled(c"Strength of the 28-320 Hz road/engine rumble envelope while driving. Default output audio can contribute. Zero disables vehicle rumble only.");
        changed |= ui::combo(
            c"Driving audio channels",
            &mut st.xrVehicleAudioChannels,
            &[c"Stereo", c"Stronger channel to both hands", c"Left audio to both hands", c"Right audio to both hands"],
        );
        tooltip_allow_disabled(c"How left and right game audio channels map to your left and right controllers while driving.");
        changed |= ui::checkbox(c"Driving audio only while each hand holds wheel/handlebar", &mut st.xrVehicleAudioRequireGrip);
        tooltip_allow_disabled(c"On: each hand feels road/engine rumble only while gripping the steering wheel or handlebars.\nOff: rumble continues even with hands off the wheel.");
        ui::end_disabled();
        ui::rec_section_end();
    }
    changed
}

// ---- the live controls: STEREO, AVATAR and the panel ---------------------------------------------------------------

extern "C" {
    /// ImGuiOverlay.cpp: 1 skips the overlay's submission when nothing is drawn.
    static mut CyberpunkVR_OverlaySkipEmpty: i32;
    /// Stereo/EngineStereo.cpp: the mono switch and the eyes-take-turns switch, as the live controls set them.
    static mut CyberpunkVR_MonoMode: i32;
    static mut CyberpunkVR_Afw: i32;
    /// Hooks/Reflex: the mode the game's options block was last given; -2 before the first.
    fn cvr_reflex_get_applied_mode() -> i32;
}
fn log(text: &str) {
    cvr_host::log::write(text);
}
/// cvr::engine_stereo::RestartPending: the running launch does not match the switches -- engine stereo, the way out
/// of a mono launch, eyes taking turns on or off need a restart.
fn restart_pending() -> bool {
    let afw = g!(CyberpunkVR_Afw) != 0;
    if afw != crate::afw::cvr_afw_launch() {
        return true;
    }
    if afw {
        return false;
    }
    let mono = g!(CyberpunkVR_MonoMode);
    ((crate::engine_stereo::cvr_engine_stereo_requested() && mono == 0)
        != crate::engine_stereo::cvr_engine_stereo_enabled())
        || (crate::engine_stereo::cvr_engine_stereo_mono_launch() && mono == 0)
}

/// Page 6: ADVANCED (Experimental DLSS 5, F10 Overlay Panel, Legacy/Compatibility, Debug Visualization, Stereo Diagnostics,
/// Live Telemetry, and Debug Actions at the very bottom).
fn draw_live_controls_advanced(state: *mut LiveControlsUiState, st: &mut LiveControlsUiState) -> bool {
    let mut changed = false;

    crate::neural_render::draw_controls();

    if ui::collapsing_header(c"F10 OVERLAY PANEL", 0) {
        // SAFETY: the caller's snapshot.
        changed |= unsafe { crate::vr_style::draw_f10_overlay_panel_controls(st) };
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"LEGACY & COMPATIBILITY", 0) {
        let rt_h = hands_rt();
        {
            let mut h = HANDS.lock().unwrap_or_else(|p| p.into_inner());
            if ui::checkbox(c"Start VR hand tracking", &mut h.tracking) {
                (rt_h.set_vr_hand_tracking_mode)(if h.tracking { 4 } else { 0 });
            }
            ui::tooltip(c"Enable full-arm VRIK hand tracking (mode 4). Turn off only for debugging native animations.");
        }
        changed |= checkbox_int(c"Enable VR -> XInput merge", &mut st.xrXInputHook);
        ui::tooltip(c"OR the VR controller state into XInput gamepad 0 every poll.\nOff = the game only sees a physical pad / nothing.");
        changed |= checkbox_int(c"VR menu quad", &mut st.xrMenuRect);
        ui::tooltip(c"Display flat game menus on the legacy floating VR quad.");
        changed |= ui::slider_float(c"VR menu FOV", &mut st.xrMenuFov, 30.0, 120.0, c"%.1f deg");
        ui::tooltip(c"Angular size of the legacy flat game menu quad.");
        let mut stable_empty_pacing = g!(CyberpunkVR_OverlaySkipEmpty) == 0;
        if ui::checkbox(
            c"Stable pacing with no overlay graphics",
            &mut stable_empty_pacing,
        ) {
            s!(
                CyberpunkVR_OverlaySkipEmpty,
                if stable_empty_pacing { 0 } else { 1 }
            );
            let line = cvr_crt::format(
                c"[pacing] stable empty-overlay pacing=%d (skipEmpty=%d)\n",
                &[
                    Arg::I(stable_empty_pacing as i32),
                    Arg::I(g!(CyberpunkVR_OverlaySkipEmpty)),
                ],
            );
            log(&line.to_string_lossy());
        }
        ui::tooltip(
            c"Keep the previous-overlay fence pacing even when no overlay is drawn. Adds a small empty command submission. Off by default and resets OFF at launch.",
        );
        let mut reuse_last_frame = st.xrReuseLastFrame != 0;
        if ui::checkbox(c"Reuse last clean frame", &mut reuse_last_frame) {
            st.xrReuseLastFrame = reuse_last_frame as i32;
            changed = true;
        }
        ui::tooltip(
            c"On stale ticks, re-submit the last clean captured eye and let the compositor reproject it instead of warping stale content again.",
        );
        changed |= ui::slider_float(
            c"Stereo separation x",
            &mut st.xrStereoScale,
            0.25,
            5.0,
            c"%.2fx",
        );
        ui::tooltip(
            c"Legacy stereo separation multiplier (use IPD scale in DISPLAY for normal tuning; crank to 3-5x only for flat-monitor eye-alternation testing).",
        );
        {
            use cvr_gpu::framegen_core::FSR3_HIDE;
            let fg = framegen_settings(st);
            let mut show = fg.flags & FSR3_HIDE == 0;
            if ui::checkbox(c"Show FSR3 generated frames", &mut show) {
                fg.flags = if show { fg.flags & !FSR3_HIDE } else { fg.flags | FSR3_HIDE };
                changed = true;
            }
            ui::tooltip(c"Debug switch for FSR3 frame generation A/B testing: uncheck to hide generated frames while keeping the pipeline active.");
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"DEBUG VISUALIZATION", 0) {
        let rt_g = &GENERAL_RT;
        let mut debug_view = st.xrDebugView != 0;
        if ui::checkbox(c"Show collision shapes and rays", &mut debug_view) {
            st.xrDebugView = debug_view as i32;
            persist(st);
            changed = true;
        }
        ui::tooltip(c"For finding physics faults (costs frame rate, resets OFF on restart). Blue = hands, cyan = fingers, magenta = NPCs, grey = world, yellow = dynamic props, green/red = rays.");
        // SAFETY: the overlay's own globals, render thread.
        unsafe {
            ui::checkbox(c"Enable hand overlay", &mut *rt_g.draw_hand_locator);
            ui::checkbox(c"Draw 3D hand proxy", &mut *rt_g.draw_hand_proxy_3d);
            ui::checkbox(c"Draw debug wire/axes", &mut *rt_g.draw_hand_debug_axes);
            ui::slider_float(
                c"Locator scale",
                &mut *rt_g.hand_locator_scale,
                0.50,
                2.00,
                c"%.2f",
            );
            let mut vl = core::ptr::read_volatile(rt_g.verbose_log);
            if checkbox_int(c"Verbose log (spammy diag)", &mut vl) {
                core::ptr::write_volatile(rt_g.verbose_log, vl);
            }
            ui::tooltip(c"Off by default for a clean cyberpunkvrport.log. Enable only when capturing ClipCursor / depth / hook diagnostics.");
        }
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"STEREO & VRCAM DIAGNOSTICS", 0) {
        cvr_draw_stereo_controls();
        ui::rec_section_end();
    }

    if ui::collapsing_header(c"LIVE TELEMETRY", 0) {
        draw_fps_overlay_telemetry(st);
        ui::rec_section_end();
    }

    // All diagnostic / debug action buttons grouped together at the very end of the last tab.
    if ui::collapsing_header(c"DEBUG ACTIONS", DEFAULT_OPEN) {
        if ui::button(c"Test left vibration") {
            // SAFETY: cvr-rig's haptic event under its C name: the belt touch, the left hand.
            unsafe { cvr_haptics_play(1, 1) };
        }
        ui::tooltip(c"Send a short test haptic pulse to the left controller.");
        ui::same_line();
        if ui::button(c"Test right vibration") {
            // SAFETY: as above, the right hand.
            unsafe { cvr_haptics_play(1, 2) };
        }
        ui::tooltip(c"Send a short test haptic pulse to the right controller.");
        let rt_h = hands_rt();
        if ui::button(c"Log VR Diag") {
            (rt_h.request_vr_diag)();
        }
        ui::tooltip(c"Dumps gizmo vs. bone poses to vrik_diag.txt (next to dxgi.dll) for tuning arm IK.");
        ui::same_line();
        if ui::button(c"Dump node audit -> log  (resets window)") {
            // SAFETY: the C++ half's dump.
            unsafe { CyberpunkVR_ProfDumpNodes() };
        }
        ui::tooltip(c"Writes the render-graph node CPU profiler table to cyberpunkvrport.log and resets its window.");
        if ui::button(c"Save vrport.ini") {
            // SAFETY: the caller's snapshot.
            unsafe { crate::live_controls_ui::SetLiveControlsUiState(state, 1) };
        }
        ui::tooltip(c"Settings save automatically on change. Press to force-write cyberpunkvrport/config/vrport.ini immediately.");
        ui::rec_section_end();
    }
    changed
}

/// DrawLiveControls: Recenter header button, then the 10 compact single-column tabs:
/// 0 CONTROLS, 1 DRIVING, 2 BODY, 3 HANDS, 4 HUD, 5 DISPLAY, 6 FOVEATED, 7 FRAMEGEN, 8 BINDINGS, 9 ADVANCED.
///
/// # Safety
/// `state` is the panel's LiveControlsUiState; `foveated_editing` is null or writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_draw_live_controls(
    state: *mut LiveControlsUiState,
    section: i32,
    foveated_editing: *mut bool,
) -> bool {
    let mut changed = false;
    // SAFETY: the caller's flag, or null.
    if let Some(editing) = unsafe { foveated_editing.as_mut() } {
        *editing = false;
    }

    if ui::button(c"Recenter HMD (F7)") {
        crate::live_controls_poll::RequestLiveControlsRecenter();
    }
    ui::tooltip(c"Recenter the VR seated/standing view origin to your current head position and facing direction.");

    let tabs = section < 0;
    if !tabs || ui::begin_tab_bar(c"CyberpunkVRPortTabs") {
        let open = |index: i32, label: &core::ffi::CStr| {
            if tabs {
                ui::begin_tab_item(label)
            } else {
                section == index
            }
        };
        let close = || {
            if tabs {
                ui::end_tab_item();
            }
        };
        let mut hud_tab_open = false;
        if open(0, c"CONTROLS") {
            // SAFETY: the caller's snapshot.
            changed |= unsafe { cvr_draw_live_controls_controls(state) };
            close();
        }
        if open(1, c"DRIVING") {
            // SAFETY: the caller's snapshot.
            changed |= unsafe { cvr_draw_driving_controls(state) };
            close();
        }
        if open(2, c"BODY") {
            if let Some(st) = unsafe { state.as_mut() } {
                changed |= draw_body_page(st);
            }
            close();
        }
        if open(3, c"HANDS") {
            if let Some(st) = unsafe { state.as_mut() } {
                changed |= draw_hands_page(st);
            }
            close();
        }
        if open(4, c"HUD") {
            hud_tab_open = true;
            // SAFETY: the caller's snapshot.
            changed |= unsafe { cvr_draw_live_controls_hud(state) };
            close();
        }
        cvr_xr::hud_natives::set_hud_preview_overlay(hud_tab_open);
        if open(5, c"DISPLAY") {
            if let Some(st) = unsafe { state.as_mut() } {
                changed |= draw_live_controls_display(st);
            }
            close();
        }
        if open(6, c"FOVEATED") {
            if let Some(st) = unsafe { state.as_mut() } {
                changed |= draw_live_controls_foveated(st, foveated_editing);
            }
            close();
        }
        if open(7, c"FRAMEGEN") {
            // SAFETY: the caller's snapshot.
            changed |= unsafe { cvr_draw_live_controls_framegen(state) };
            close();
        }
        if open(8, c"BINDINGS") {
            ui::draw_bindings();
            close();
        }
        if open(9, c"ADVANCED") {
            if let Some(st) = unsafe { state.as_mut() } {
                changed |= draw_live_controls_advanced(state, st);
            }
            close();
        }
        if tabs {
            ui::end_tab_bar();
        }
    }
    changed
}
