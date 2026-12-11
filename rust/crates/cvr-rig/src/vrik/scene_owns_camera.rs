//! VRSetSceneOwnsCamera(on, comfort) -> Bool: another mod's workspot scene taken as the port's own cutscenes are, so
//! the view takes the heading the mod writes on the player's camera (docs/scene-view-yaw-20261210.md). Set on the game
//! thread, read by PatchCamera and LocateCamera on the camera thread; checked where it is read, so a flag that outlived
//! its workspot or tracking origin is dropped on the first frame it is read.

use super::env::{g_VRLocomotionState, log};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use cvr_camera::scene_owns::{pack, read, take};
use red4ext_abi::stack::StackFrame;

extern "C" {
    fn cvr_cpp_xr_tracking_origin_serial() -> u64;
}

/// The locomotion state a workspot puts the player in (WorkspotEvents.OnEnter).
const WORKSPOT: i32 = 9;

static FLAG: AtomicU64 = AtomicU64::new(0);

fn in_workspot() -> bool {
    // SAFETY: a plain i32 the C++ half writes each tick; a torn read is impossible.
    unsafe { g_VRLocomotionState == WORKSPOT }
}

/// Each set's number, so a stale drop judged on an older set cannot take a newer one.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// This frame: (the mod's scene owns the camera, its turn goes through the comfort filter). Read it once per frame.
pub fn current() -> (bool, bool) {
    if FLAG.load(Relaxed) == 0 {
        return (false, false);
    }
    // SAFETY: the C++ half's tracking origin read.
    let origin = unsafe { cvr_cpp_xr_tracking_origin_serial() };
    let (owns, comfort, dropped) = take(&FLAG, in_workspot(), origin);
    if dropped {
        log("[scene-owns] dropped: the workspot or the tracking origin it was set on ended\n");
    }
    (owns, comfort)
}

/// The mod's scene owns the camera this frame.
pub fn held() -> bool {
    current().0
}

/// VRSetSceneOwnsCamera(on: Bool, comfort: Bool) -> Bool: false when set outside a workspot.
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
    let ok = if !on {
        if FLAG.swap(0, Relaxed) != 0 {
            log("[scene-owns] cleared\n");
        }
        true
    } else if !in_workspot() {
        false
    } else {
        let origin = cvr_cpp_xr_tracking_origin_serial();
        let old = FLAG.load(Relaxed);
        if read(old, true, origin) == (true, comfort) {
            true // already held as asked: keep its generation, say nothing
        } else {
            let generation = GENERATION.fetch_add(1, Relaxed).wrapping_add(1);
            FLAG.store(pack(true, comfort, generation, origin), Relaxed);
            log(&format!("[scene-owns] set: the view takes the scene camera's heading (comfort {comfort})\n"));
            true
        }
    };
    if !out.is_null() {
        *out = ok;
    }
}
