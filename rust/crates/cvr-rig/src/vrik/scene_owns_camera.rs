//! VRSetSceneOwnsCamera(on, comfort) -> Bool: another mod's workspot scene taken as the port's own cutscenes are, so
//! the view takes the heading the mod writes on the player's camera (docs/scene-view-yaw-20261210.md). Set on the game
//! thread, read by PatchCamera and LocateCamera on the camera thread; checked where it is read, so a flag that outlived
//! its workspot is dropped on the first frame it is read. It ends with the workspot, whether or not the mod cleared it
//! first: the workspot's end goes through RESUME_VIEW, where the on-foot workspot branch would take the body's heading.

use super::env::{g_VRLocomotionState, log};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use cvr_camera::scene_owns::{pack, read, take};
use red4ext_abi::stack::StackFrame;

/// The locomotion state a workspot puts the player in (WorkspotEvents.OnEnter).
const WORKSPOT: i32 = 9;

static FLAG: AtomicU64 = AtomicU64::new(0);
/// Each set's number, so a stale drop judged on an older set cannot take a newer one.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// The mod has cleared the flag inside the workspot: it is held until the workspot ends (said once).
static CLEAR_ASKED: AtomicBool = AtomicBool::new(false);

fn in_workspot() -> bool {
    // SAFETY: a plain i32 the C++ half writes each tick; a torn read is impossible.
    unsafe { g_VRLocomotionState == WORKSPOT }
}

/// This frame: (the mod's scene owns the camera, its turn goes through the comfort filter). Read it once per frame.
pub fn current() -> (bool, bool) {
    if FLAG.load(Relaxed) == 0 {
        return (false, false);
    }
    let (owns, comfort, dropped) = take(&FLAG, in_workspot());
    if dropped {
        CLEAR_ASKED.store(false, Relaxed);
        log("[scene-owns] dropped: the workspot it was set in ended\n");
    }
    (owns, comfort)
}

/// The mod's scene owns the camera this frame.
pub fn held() -> bool {
    current().0
}

/// VRSetSceneOwnsCamera(on: Bool, comfort: Bool) -> Bool: false when set outside a workspot. A clear inside the
/// workspot takes effect when it ends.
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
        if !in_workspot() {
            if FLAG.swap(0, Relaxed) != 0 {
                log("[scene-owns] cleared\n");
            }
        } else if FLAG.load(Relaxed) != 0 && !CLEAR_ASKED.swap(true, Relaxed) {
            log("[scene-owns] clear asked: held until the workspot ends, so leaving it does not snap the view\n");
        }
        true
    } else if !in_workspot() {
        false
    } else {
        CLEAR_ASKED.store(false, Relaxed);
        let old = FLAG.load(Relaxed);
        if read(old, true) == (true, comfort) {
            true // already held as asked: keep its generation, say nothing
        } else {
            let generation = GENERATION.fetch_add(1, Relaxed).wrapping_add(1);
            FLAG.store(pack(true, comfort, generation), Relaxed);
            log(&format!("[scene-owns] set: the view takes the scene camera's heading (comfort {comfort})\n"));
            true
        }
    };
    if !out.is_null() {
        *out = ok;
    }
}
