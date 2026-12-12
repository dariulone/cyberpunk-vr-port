//! VRSetSceneOwnsCamera(on, comfort) -> Bool: another mod's workspot scene taken as the port's own cutscenes are, so
//! the view takes the heading the mod writes on the player's camera (docs/scene-view-yaw-20261210.md). Set on the game
//! thread, read by PatchCamera and LocateCamera on the camera thread; bound to the full 64-bit `PlayerPuppet*` identity
//! (surviving VR Recenter, dropping on save load/menu, vehicle mount/dismount, or workspot exit).

use super::env::{g_VRLocomotionState, g_isInVehicle, log};
use super::roomscale_move::cvr_roomscale_player_identity;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering::{Acquire, Release}};
use cvr_camera::scene_owns::SceneOwnsState;
use red4ext_abi::stack::StackFrame;
use std::sync::Mutex;

extern "C" {
    fn cvr_cpp_pose_vehicle_state() -> i32;
}

/// The locomotion state a workspot puts the player in (WorkspotEvents.OnEnter).
const WORKSPOT: i32 = 9;

/// Single-load fast path so steady-state gameplay without an active mod scene takes zero locks.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<SceneOwnsState> = Mutex::new(SceneOwnsState::new());

fn in_unmounted_workspot() -> bool {
    // SAFETY: volatile reads of game-thread globals and C++ pose vehicle state (4 = mounting, 7 = exiting).
    unsafe {
        core::ptr::read_volatile(&raw const g_VRLocomotionState) == WORKSPOT
            && !core::ptr::read_volatile(&raw const g_isInVehicle)
            && !matches!(cvr_cpp_pose_vehicle_state(), 4 | 7)
    }
}

/// This frame: (the mod's scene owns the camera, its turn goes through the comfort filter). Read it once per frame.
pub fn current() -> (bool, bool) {
    if !ACTIVE.load(Acquire) {
        return (false, false);
    }
    let owner = cvr_roomscale_player_identity() as u64;
    let in_ws = in_unmounted_workspot();
    let (owns, comfort, dropped) = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let res = st.take(in_ws, owner);
        if !st.on {
            ACTIVE.store(false, Release);
        }
        res
    };
    if dropped {
        log("[scene-owns] dropped: the workspot or player session it was set on ended\n");
    }
    (owns, comfort)
}

/// The mod's scene owns the camera this frame.
pub fn held() -> bool {
    current().0
}

/// VRSetSceneOwnsCamera(on: Bool, comfort: Bool) -> Bool: false when set outside an unmounted workspot.
///
/// # Safety
/// Called by the script VM.
#[no_mangle]
pub unsafe extern "C" fn VRSetSceneOwnsCamera(_this: *mut c_void, frame: *mut StackFrame, out: *mut bool, _unused: i64) {
    let mut on = false;
    let mut comfort = false;
    if let Some(frame) = frame.as_mut() {
        frame.get_parameter(&mut on);
        frame.get_parameter(&mut comfort);
        frame.finish_params();
    }
    let owner = cvr_roomscale_player_identity() as u64;
    let in_ws = in_unmounted_workspot();
    let (ok, changed) = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let res = st.set(on, comfort, in_ws, owner);
        ACTIVE.store(st.on, Release);
        res
    };
    if changed {
        if on {
            log(&format!("[scene-owns] set: the view takes the scene camera's heading (comfort {comfort})\n"));
        } else {
            log("[scene-owns] cleared\n");
        }
    }
    if !out.is_null() {
        *out = ok;
    }
}
