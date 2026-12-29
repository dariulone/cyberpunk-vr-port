//! mods/cet/CyberpunkVRPort_VRIK's per-frame pump (the mod's onUpdate, the mirror double and the console's
//! EquipCyberware aside, which stay the Lua host's): the first-person neck cap's skin tone every 0.25 s (VRNeckCapSync,
//! in the main menu's lobby too); the overlay's mouse-Y setting every 0.25 s; a recenter 3.5 s after the player
//! attaches (the Lua observer reports it: VRIKGameAttached), asked by bumping vrik_recenter.ini's counter; then, with a
//! player: its locomotion, detailed locomotion, scanner and paired-animation states to the plugin; the engine-native
//! camera write (the desired world quaternion in shared [100..103], published with [151] under mode [84], made local
//! to the player's orientation and written through the FPP camera's SetLocalOrientation, acknowledged with
//! SetVRCamAck); the sprint animation's input zeroed; the FPP camera's pitch limits (0/0 with the mouse's Y off, else
//! +-80); the FPP arms restored once; UpdateVRIKAnimInputs; the FPP camera's world pose (the translation row and the
//! engine's Matrix.ToQuat of its local-to-world) with the player's yaw, position and orientation to SetVRPlayerYaw.
//! The plugin's natives are called through the RTTI as the Lua called them (script_call::call_native), except the five
//! state setters of the locomotion push, whose cvr-rig bodies are called directly (see push_locomotion).
//!
//! WHAT IS LOOKED UP ONCE: the pump runs every frame with a player, and it used to re-resolve the same metadata every
//! time -- AnimationControllerComponent.SetInputFloat (a class-chain walk), Matrix.ToQuat (a class lookup and a walk of
//! its functions), the FPP camera's pitchMax/pitchMin properties (two CClass::GetProperty calls) -- and to run
//! Matrix.GetTranslation as a full VM call just to read the matrix's fourth row. The functions are kept on their first
//! hit (registered for the process; a miss is asked again next frame, as before), the pitch properties per camera
//! class (a camera of another class is looked up afresh), and the translation is read straight out of the matrix as
//! force_fpp does. The writes and the calls themselves still happen every frame. Together with the direct setters
//! that is some 5 lookup chains and 6 VM round trips a frame less, tens of microseconds by the reviewers' count.
use crate::script_call::{call_handle, call_native, method, Value};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

static LOCO_STATE: AtomicI32 = AtomicI32::new(0);
static LOCO_DETAILED: AtomicI32 = AtomicI32::new(0);
static VISION_STATE: AtomicI32 = AtomicI32::new(0);
static BODY_CARRYING_STATE: AtomicI32 = AtomicI32::new(0);

/// Latest `(Locomotion, LocomotionDetailed, Vision)` values published by `vrik::tick` on this frame (zero VM cost).
#[inline]
pub(super) fn locomotion_snapshot() -> (i32, i32, i32) {
    (
        LOCO_STATE.load(Ordering::Relaxed),
        LOCO_DETAILED.load(Ordering::Relaxed),
        VISION_STATE.load(Ordering::Relaxed),
    )
}

/// Latest `PlayerStateMachine.BodyCarrying` (`gamePSMBodyCarrying`: 0=Default, 1=PickUp, 2=Carry, 3=Dispose, 4=Drop, 5=Aim, 6=Throw).
#[inline]
pub(super) fn body_carrying_state() -> i32 {
    BODY_CARRYING_STATE.load(Ordering::Relaxed)
}

#[inline]
fn set_remote_vehicle_control(active: bool, tpp: bool) {
    cvr_render::vrcore_exports::g_isRemoteControllingVehicle.store(active, Ordering::Relaxed);
    cvr_render::vrcore_exports::g_isRemoteVehicleCameraTpp.store(active && tpp, Ordering::Relaxed);
}

#[inline]
pub(in crate::mechanics) fn clear_remote_vehicle_control() {
    set_remote_vehicle_control(false, false);
}

#[inline]
pub(in crate::mechanics) fn remote_vehicle_control() -> bool {
    cvr_render::vrcore_exports::g_isRemoteControllingVehicle.load(Ordering::Relaxed)
}

struct State {
    /// The FPS lock's quarter-second clock and the value the settings last took (-1 none).
    fps_lock_timer: f64,
    fps_lock_value: i32,
    neck_cap_timer: f64,
    settings_timer: f64,
    recenter_pending: f64,
    recenter_counter: i64,
    mouse_disable: bool,
    need_restore_arms: bool,
    loco_warned: bool,
    cam_write_last_seq: f32,
    last_cam: Option<([f32; 4], [f32; 4])>,
    /// The FPP camera's class and its pitchMax/pitchMin properties (all three as addresses): looked up for the first
    /// camera class that has both, and used while the camera is of that class.
    pitch_props: Option<(usize, usize, usize)>,
    reported: bool,
}
static STATE: Mutex<State> = Mutex::new(State {
    fps_lock_timer: 0.0,
    fps_lock_value: -1,
    neck_cap_timer: 0.0,
    settings_timer: 0.0,
    recenter_pending: -1.0,
    recenter_counter: -1,
    mouse_disable: true,
    need_restore_arms: true,
    loco_warned: false,
    cam_write_last_seq: -1.0,
    last_cam: None,
    pitch_props: None,
    reported: false,
});
/// The ToggleVRHands hotkey's state (VRIKTrackingEnabled): the diagnostic capture kept fresh while it is on.
pub(in crate::mechanics) static TRACKING: AtomicBool = AtomicBool::new(false);

type R<T> = Result<T, String>;
fn m<T: crate::script_call::Ret>(o: &Handle, name: &str, values: &[Value]) -> R<T> {
    // SAFETY: the caller's live object, held.
    unsafe { method::<T>(o.instance, name, values) }.ok_or_else(|| format!("{name} failed"))
}
fn native<T: crate::script_call::Ret>(name: &str, values: &[Value]) -> R<T> {
    // SAFETY: one of the plugin's own natives, called as the script VM calls it.
    unsafe { call_native::<T>(name, values) }.ok_or_else(|| format!("{name} failed"))
}
fn shared(i: i32) -> f32 {
    // SAFETY: the shared block's read.
    unsafe { cvr_rig::vrik::provider::shared_slot(i) }
}

/// The mod's requestRecenter(): the counter bumped in vrik_recenter.ini (the plugin polls it).
fn request_recenter(s: &mut State) {
    if s.recenter_counter < 0 {
        // Seeded per session (os.time()), so the plugin sees a change.
        s.recenter_counter = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    }
    s.recenter_counter += 1;
    let path = cvr_host::paths::file(cvr_host::paths::Folder::Lua, "CyberpunkVRPort_VRIK\\vrik_recenter.ini");
    if std::fs::write(&path, format!("recenter={}\n", s.recenter_counter)).is_ok() {
        log!("[mechanics] vrik: recenter requested from Rust ({})\n", s.recenter_counter);
    }
}
/// The mod's pushLocomotion(): the world's time dilation and the state machine's states to the plugin.
///
/// The five setters (SetVRWorldTimeScale, SetVRLocomotionState, SetVRLocomotionDetailed, SetVRScannerState,
/// SetVRPairedAnimationState) are called as their cvr-rig bodies, not through the script VM: the same values in the
/// same order every frame, and no C++ under them, so nothing loses the VM call's SEH guard (UpdateVRIKAnimInputs and
/// SetVRPlayerYaw, which do reach C++, stay VM calls). The natives stay registered for the startup check and the CET
/// path. A VM-level failure of a setter used to end the push early; a direct call cannot fail, so only the blackboard
/// reads can now.
fn push_locomotion(player: &Handle) -> R<()> {
    use super::boards::{cached_field, get};
    use cvr_rig::vrik::provider as rig;
    let ts = super::game_system("GetTimeSystem");
    if !ts.is_null() {
        // SAFETY: the time system, held.
        if let Some(scale) = unsafe { crate::script_call::call_float(ts.instance, "GetActiveTimeDilation") } {
            rig::set_world_time_scale(scale);
        }
    }
    let bb = super::boards::psm_board(player)?;
    if bb.is_null() {
        clear_remote_vehicle_control();
        return Ok(());
    }
    let int = |name: &'static str| -> R<i32> { get::<i32>(&bb, "GetInt", cached_field("PlayerStateMachine", name)?) };
    let flag = |name: &'static str| -> bool { cached_field("PlayerStateMachine", name).and_then(|f| get::<bool>(&bb, "GetBool", f)).unwrap_or(false) };
    // Issue #608: Carhacker / quest Take Control (`VehicleRemoteControlDrive`) keeps V on foot (`g_isInVehicle=false`)
    // with weapons force-unequipped; publish dedicated flags from PlayerStateMachine so RT/LT/steering pass through.
    let remote_veh_id = cached_field("PlayerStateMachine", "EntityIDVehicleRemoteControlled")
        .and_then(|f| get::<u64>(&bb, "GetEntityID", f))
        .unwrap_or(0);
    let remote_veh = remote_veh_id != 0;
    let remote_veh_tpp = remote_veh && flag("IsVehicleRemoteControlCameraTPP");
    set_remote_vehicle_control(remote_veh, remote_veh_tpp);
    // Item #18: disable PhysHands inside elevator cabs so vertical cab travel never pulls hands away from the body.
    cvr_rig::vrik::physhands::set_in_moving_elevator(flag("IsPlayerInsideMovingElevator") || flag("IsPlayerInsideElevator"));
    let (loco, loco_det, vision) = (int("Locomotion")?, int("LocomotionDetailed")?, int("Vision")?);
    LOCO_STATE.store(loco, Ordering::Relaxed);
    LOCO_DETAILED.store(loco_det, Ordering::Relaxed);
    VISION_STATE.store(vision, Ordering::Relaxed);
    rig::set_locomotion_state(loco);
    rig::set_locomotion_detailed(loco_det);
    rig::set_scanner_state(vision);
    let (takedown, carrying, disposal) = (int("Takedown")?, int("BodyCarrying")?, int("BodyDisposalDetailed")?);
    BODY_CARRYING_STATE.store(carrying, Ordering::Relaxed);
    rig::set_paired_animation_state(takedown, carrying, disposal);
    Ok(())
}
/// The mod's applyCamWrite(): local = conj(parent world) * desired world, through the camera's own setter.
fn apply_cam_write(s: &mut State, player: &Handle) -> R<()> {
    if shared(84) != 1.0 {
        return Ok(());
    }
    let s1 = shared(151);
    if s1 == 0.0 || s1 == s.cam_write_last_seq {
        return Ok(());
    }
    let (qx, qy, qz, qw) = (shared(100) as f64, shared(101) as f64, shared(102) as f64, shared(103) as f64);
    // Torn-publish guard: the sequence is written last, a changed re-read spans two publishes.
    if shared(151) != s1 {
        return Ok(());
    }
    // SAFETY: the player, held.
    let cam = unsafe { call_handle(player.instance, "GetFPPCameraComponent", &[]) }.ok_or("GetFPPCameraComponent failed")?;
    if cam.is_null() {
        return Ok(());
    }
    let pw = m::<[f32; 4]>(player, "GetWorldOrientation", &[])?;
    let (ci, cj, ck, cr) = (-pw[0] as f64, -pw[1] as f64, -pw[2] as f64, pw[3] as f64);
    let li = cr * qx + ci * qw + cj * qz - ck * qy;
    let lj = cr * qy - ci * qz + cj * qw + ck * qx;
    let lk = cr * qz + ci * qy - cj * qx + ck * qw;
    let lr = cr * qw - ci * qx - cj * qy - ck * qz;
    let n = (li * li + lj * lj + lk * lk + lr * lr).sqrt();
    if n < 1e-6 {
        return Ok(());
    }
    let q = [(li / n) as f32, (lj / n) as f32, (lk / n) as f32, (lr / n) as f32];
    m::<()>(&cam, "SetLocalOrientation", &[Value::Ptr(q.as_ptr().cast())])?;
    s.cam_write_last_seq = s1;
    native::<()>("SetVRCamAck", &[Value::Float(s1)])?;
    Ok(())
}
/// A function kept on its first hit: `cache` holds its address once `find` returned one (a registered function lives
/// for the process); a miss is asked again next time, as the uncached lookup was.
fn kept_function(
    cache: &OnceLock<usize>,
    find: impl FnOnce() -> Option<&'static red4ext_abi::function::BaseFunction>,
) -> Option<&'static red4ext_abi::function::BaseFunction> {
    if let Some(&f) = cache.get() {
        // SAFETY: a registered function, alive for the process.
        return unsafe { (f as *const red4ext_abi::function::BaseFunction).as_ref() };
    }
    let f = find()?;
    let _ = cache.set(f as *const red4ext_abi::function::BaseFunction as usize);
    Some(f)
}
/// The FPP camera's world pose: the translation row of its local-to-world and the engine's Matrix.ToQuat of it.
///
/// The position used to be the engine's Matrix.GetTranslation, a whole VM call returning the matrix's fourth row; it
/// is read from the row directly now, as force_fpp, belt and world_touch read the same GetLocalToWorld matrix. Only its
/// X, Y and Z are ever used (SetVRPlayerYaw, the first pump's log line, LogVRDiag). The rotation stays the engine's
/// ToQuat, its function kept once found.
fn camera_world_pose(cam: &Handle) -> R<([f32; 4], [f32; 4])> {
    static TO_QUAT: OnceLock<usize> = OnceLock::new();
    let l2w = m::<[[f32; 4]; 4]>(cam, "GetLocalToWorld", &[])?;
    let q = kept_function(&TO_QUAT, || crate::script_call::native_class_function("Matrix", "ToQuat")).ok_or("no Matrix.ToQuat")?;
    let pos = l2w[3];
    // SAFETY: the static with the matrix in place.
    let quat = unsafe { crate::script_call::invoke::<[f32; 4]>(core::ptr::null_mut(), q, &[Value::Ptr(l2w.as_ptr().cast())]) }
        .ok_or("ToQuat failed")?;
    Ok((pos, quat))
}

fn pump(s: &mut State, dt: f64) -> R<()> {
    s.settings_timer += dt;
    if s.settings_timer >= 0.25 {
        s.settings_timer = 0.0;
        if let Ok(v) = native::<bool>("GetVRMouseYDisabled", &[]) {
            s.mouse_disable = v;
        }
    }
    let mut player = Handle::null();
    // SAFETY: GetPlayer(GameInstance) into a handle of ours.
    unsafe { crate::anim_lookup::get_player(&mut player) };
    // A queued recenter once gameplay has settled and the player exists.
    if s.recenter_pending >= 0.0 {
        s.recenter_pending -= dt;
        // Not the main menu's puppet: the lobby places the player itself, and a recenter there landed in the middle
        // of the intro's flight (the eyes jumped, the overlay guard drained, frames went uncaptured). The C++ build's
        // Lua observer was registered too late to see that puppet attach.
        if s.recenter_pending < 0.0 && !player.is_null() && !super::is_lobby_active() {
            request_recenter(s);
        }
    }
    if player.is_null() {
        clear_remote_vehicle_control();
        return Ok(());
    }
    if push_locomotion(&player).is_err() {
        clear_remote_vehicle_control();
        if !s.loco_warned {
            s.loco_warned = true;
            log!("[VRIK] locomotion state unavailable -- sprint crouch gate off\n");
        }
    }
    let _ = apply_cam_write(s, &player);
    // The sprint animation's input zeroed every frame (the state machine re-asserts it on sprint entry). The static is
    // first looked up here, past the player check, so the scripts are loaded and it is the static (not the class's
    // private member of the same name) that is kept.
    static SET_INPUT_FLOAT: OnceLock<usize> = OnceLock::new();
    if let Some(f) = kept_function(&SET_INPUT_FLOAT, || crate::script_call::static_function("AnimationControllerComponent", "SetInputFloat")) {
        // SAFETY: the static with the player held.
        unsafe {
            crate::script_call::invoke::<()>(core::ptr::null_mut(), f, &[Value::Handle(&player), Value::U64(CName::hashed("sprint").0), Value::Float(0.0)])
        };
    }
    // SAFETY: the player, held.
    let cam = unsafe { call_handle(player.instance, "GetFPPCameraComponent", &[]) }.unwrap_or_else(Handle::null);
    if !cam.is_null() {
        extern "C" {
            fn cvr_cpp_device_cam_active() -> bool;
        }
        // SAFETY: plain engine-state query exported by cvr-render/cpp_services.rs.
        let dev_cam = unsafe { cvr_cpp_device_cam_active() };
        let (max, min) = if s.mouse_disable && !dev_cam { (0.0f32, 0.0f32) } else { (80.0, -80.0) };
        // SAFETY: the live camera, held.
        let class = unsafe { red4ext_abi::rtti::object_class(cam.instance) }.map_or(0, |c| c as *const red4ext_abi::rtti::Class as usize);
        match s.pitch_props {
            Some((kept, pmax, pmin)) if kept == class && class != 0 => {
                use red4ext_abi::function::Property;
                // SAFETY: the two Float properties of this camera's class, kept from the lookup below, at the instance
                // (CProperty::GetValuePtr, as script_call::property takes them).
                unsafe {
                    *(*(pmax as *const Property)).value_ptr::<f32>(cam.instance) = max;
                    *(*(pmin as *const Property)).value_ptr::<f32>(cam.instance) = min;
                }
            }
            _ => {
                // SAFETY: the camera's Float properties.
                unsafe {
                    if let Some(p) = crate::script_call::property(cam.instance, "pitchMax") {
                        *(p as *mut f32) = max;
                    }
                    if let Some(p) = crate::script_call::property(cam.instance, "pitchMin") {
                        *(p as *mut f32) = min;
                    }
                }
                // Kept only when the class has both (a miss keeps taking the path above, its audit line included).
                if class != 0 {
                    // SAFETY: the class read above, registered for the process.
                    let c = unsafe { &*(class as *const red4ext_abi::rtti::Class) };
                    if let (Some(pmax), Some(pmin)) = (c.property_named("pitchMax"), c.property_named("pitchMin")) {
                        s.pitch_props = Some((class, pmax as *const _ as usize, pmin as *const _ as usize));
                    }
                }
            }
        }
    }
    if s.need_restore_arms {
        let _ = native::<i32>("RestoreVRFppArms", &[]);
        s.need_restore_arms = false;
    }
    let _ = native::<i32>("UpdateVRIKAnimInputs", &[]);
    if cam.is_null() {
        return Ok(());
    }
    let (cam_pos, cam_quat) = camera_world_pose(&cam)?;
    s.last_cam = Some((cam_pos, cam_quat));
    if TRACKING.load(Ordering::Relaxed) {
        let _ = native::<i32>("SetVRDiagCapture", &[Value::Int32(1)]);
    }
    // The entity's world orientation (the conjugate is the exact world->model rotation); from the yaw only without it.
    let yaw = m::<f32>(&player, "GetWorldYaw", &[]).unwrap_or(0.0);
    let eq = m::<[f32; 4]>(&player, "GetWorldOrientation", &[]).unwrap_or_else(|_| {
        let h = (yaw as f64).to_radians() * 0.5;
        [0.0, 0.0, h.sin() as f32, h.cos() as f32]
    });
    let ep = m::<[f32; 4]>(&player, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
    let values = [
        Value::Float(yaw),
        Value::Float(cam_quat[0]),
        Value::Float(cam_quat[1]),
        Value::Float(cam_quat[2]),
        Value::Float(cam_quat[3]),
        Value::Float(cam_pos[0]),
        Value::Float(cam_pos[1]),
        Value::Float(cam_pos[2]),
        Value::Float(ep[0]),
        Value::Float(ep[1]),
        Value::Float(ep[2]),
        Value::Float(eq[0]),
        Value::Float(eq[1]),
        Value::Float(eq[2]),
        Value::Float(eq[3]),
    ];
    native::<i32>("SetVRPlayerYaw", &values)?;
    if !s.reported {
        s.reported = true;
        cvr_host::vlog!(
            "[mechanics] vrik: pump from Rust (camera ({:.2}, {:.2}, {:.2}), yaw {yaw:.1}, mouse Y off {})\n",
            cam_pos[0],
            cam_pos[1],
            cam_pos[2],
            s.mouse_disable
        );
    }
    Ok(())
}

/// THE ENGINE'S FPS LOCK FOLLOWS THE HEADSET (main's f7a824dd5): every quarter second the game's MaximumFPS setting is
/// switched on and set to the plugin's target (shared [226]: the headset's refresh, half of it under frame generation),
/// clamped to 10..240; a value the settings took is not written again.
fn sync_game_fps_lock(s: &mut State, dt: f64) {
    unsafe extern "C" {
        fn cvr_cpp_xr_get_shared_slot(slot: i32) -> f32;
    }
    s.fps_lock_timer += dt;
    if s.fps_lock_timer < 0.25 {
        return;
    }
    s.fps_lock_timer = 0.0;
    // SAFETY: the shared block's read.
    let target = f64::from(unsafe { cvr_cpp_xr_get_shared_slot(226) });
    if !(target >= 10.0) {
        if s.fps_lock_value == 0 {
            return;
        }
        let settings = super::game_system("GetSettingsSystem");
        if settings.is_null() {
            return;
        }
        // SAFETY: the settings system, held for the call.
        let Some(enabled) = unsafe {
            call_handle(
                settings.instance,
                "GetVar",
                &[Value::U64(CName::add(c"/video/display").0), Value::U64(CName::add(c"MaximumFPS_OnOff").0)],
            )
        }
        .filter(|h| !h.is_null()) else {
            return;
        };
        // SAFETY: the config var, held for the call.
        let ok = unsafe {
            method::<bool>(enabled.instance, "GetValue", &[]) == Some(false)
                || method::<()>(enabled.instance, "SetValue", &[Value::Bool(false)]).is_some()
        };
        if ok {
            s.fps_lock_value = 0;
            log!("[mechanics] vrik: the game's FPS lock off\n");
        }
        return;
    }
    let value = (target.clamp(10.0, 240.0) + 0.5).floor() as i32;
    if value == s.fps_lock_value {
        return;
    }
    let settings = super::game_system("GetSettingsSystem");
    if settings.is_null() {
        return;
    }
    let var = |name: &core::ffi::CStr| {
        // SAFETY: the settings system, held for the call.
        unsafe { call_handle(settings.instance, "GetVar", &[Value::U64(CName::add(c"/video/display").0), Value::U64(CName::add(name).0)]) }
            .filter(|h| !h.is_null())
    };
    let (Some(enabled), Some(cap)) = (var(c"MaximumFPS_OnOff"), var(c"MaximumFPS_Value")) else { return };
    // SAFETY: the config vars, held for the calls.
    let ok = unsafe {
        let on = method::<bool>(enabled.instance, "GetValue", &[]) == Some(true)
            || method::<()>(enabled.instance, "SetValue", &[Value::Bool(true)]).is_some();
        let set = method::<i32>(cap.instance, "GetValue", &[]) == Some(value)
            || method::<()>(cap.instance, "SetValue", &[Value::Int32(value)]).is_some();
        on && set
    };
    if ok {
        s.fps_lock_value = value;
        log!("[mechanics] vrik: the game's FPS lock at {value} (the headset's cadence)\n");
    }
}

/// The mod's onUpdate (its pump).
pub(in crate::mechanics) fn tick(dt: f32) {
    let mut s = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let dt = f64::from(dt);
    sync_game_fps_lock(&mut s, dt);
    s.neck_cap_timer += dt;
    if s.neck_cap_timer >= 0.25 {
        s.neck_cap_timer = 0.0;
        let _ = native::<i32>("VRNeckCapSync", &[]);
    }
    if let Err(e) = pump(&mut s, dt) {
        static LAST: Mutex<Option<String>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        if last.as_deref() != Some(e.as_str()) {
            log!("[mechanics] vrik: {e}\n");
            *last = Some(e);
        }
    }
}
/// VRIKGameAttached: the player attached to the world (a save load, a spawn); a recenter 3.5 s later.
pub(in crate::mechanics) fn game_attached() {
    if super::is_lobby_active() {
        return;
    }
    STATE.lock().unwrap_or_else(|p| p.into_inner()).recenter_pending = 3.5;
}
/// VRIKLogDiag: the LogVRDiag hotkey with the last camera pose.
pub(in crate::mechanics) fn log_diag() {
    let pose = STATE.lock().unwrap_or_else(|p| p.into_inner()).last_cam;
    let _ = native::<i32>("SetVRDiagCapture", &[Value::Int32(1)]);
    if let Some((p, q)) = pose {
        let _ = native::<i32>(
            "LogVRDiag",
            &[Value::Float(p[0]), Value::Float(p[1]), Value::Float(p[2]), Value::Float(q[0]), Value::Float(q[1]), Value::Float(q[2]), Value::Float(q[3])],
        );
    }
}
