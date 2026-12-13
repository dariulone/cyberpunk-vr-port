//! The session's life (formerly OpenXRManager::PollEvents, BeginSession and EndSession): the runtime's events, the
//! session begun on READY and ended on STOPPING, the frame threads stopped on EXITING and LOSS_PENDING, an automatic
//! recenter when the headset comes back on after an absence (include/Runtimes/PresenceRecenter.hpp), and a local
//! recenter when the runtime's own recenter moves the tracking space.
//!
//! The session's state is owned here (`SessionShared`); in the Rust build OpenXRManager's members are references to it,
//! so every reader in the C++ half reads this. What the C++ half does on a change it is asked through `EventHost`.
#![cfg_attr(test, allow(dead_code, unused_imports))]
use cvr_host::log;
use openxr_sys as xr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use xr::Handle as _;

/// Active OpenXR interaction profile detected via `xrGetCurrentInteractionProfile` (VR Layer 1 platform id).
/// 0 = Unknown, 1 = OculusTouch, 2 = ValveIndex, 3 = HtcVive, 4 = Wmr, 5 = Pico, 6 = SteamFrame, 7 = Simple.
static ACTIVE_CONTROLLER_PROFILE: AtomicU32 = AtomicU32::new(0);

#[no_mangle]
pub extern "C" fn cvr_xr_controller_profile() -> u32 {
    ACTIVE_CONTROLLER_PROFILE.load(Ordering::Relaxed)
}

fn classify_controller_profile(path: &str) -> u32 {
    let p = path.to_ascii_lowercase();
    if p.contains("oculus/touch") || p.contains("meta/touch") {
        1
    } else if p.contains("valve/index") {
        2
    } else if p.contains("htc/vive") {
        3
    } else if p.contains("microsoft/motion") || p.contains("hp/mixed_reality") {
        4
    } else if p.contains("bytedance/pico") || p.contains("pico") {
        5
    } else if p.contains("valve/frame_controller")
        || p.contains("frame_controller_valve")
        || p.contains("steam_frame")
        || p.contains("deckard")
        || p.contains("roy")
    {
        6
    } else if p.contains("khr/simple") {
        7
    } else {
        0
    }
}

/// The session's state, shared with OpenXRManager (its m_stopFrameThread, m_sessionRunning, m_sessionFocused and
/// m_sessionState are references to these).
#[repr(C)]
pub struct SessionShared {
    pub stop_frame_thread: AtomicBool,
    pub running: AtomicBool,
    pub focused: AtomicBool,
    /// XrSessionState.
    pub state: AtomicI32,
}
static SHARED: SessionShared = SessionShared {
    stop_frame_thread: AtomicBool::new(false),
    running: AtomicBool::new(false),
    focused: AtomicBool::new(false),
    state: AtomicI32::new(0),
};
#[no_mangle]
pub extern "C" fn cvr_xr_session_shared() -> *const SessionShared {
    &SHARED
}
/// The session's shared state (the frame threads' stop flag among it).
pub fn cvr_xr_session_shared_ref() -> &'static SessionShared {
    &SHARED
}
/// The session runs (begun, not yet ended).
pub fn session_running() -> bool {
    SHARED.running.load(Ordering::Acquire)
}
/// The session's current state.
pub fn session_state() -> xr::SessionState {
    xr::SessionState::from_raw(SHARED.state.load(Ordering::Relaxed))
}

#[cfg(not(test))]
extern "system" {
    fn xrPollEvent(instance: xr::Instance, buffer: *mut xr::EventDataBuffer) -> xr::Result;
    fn xrBeginSession(session: xr::Session, info: *const xr::SessionBeginInfo) -> xr::Result;
    fn xrEndSession(session: xr::Session) -> xr::Result;
}
#[allow(non_upper_case_globals)]
#[cfg(not(test))]
extern "C" {
    /// xr_auto_recenter.
    static CyberpunkVR_AutoRecenter: i32;
}

/// include/Runtimes/PresenceRecenter.hpp OnSessionState: true exactly once per return from an absence.
fn on_session_state(away: &mut bool, previous: xr::SessionState, current: xr::SessionState) -> bool {
    let was_shown = previous == xr::SessionState::VISIBLE || previous == xr::SessionState::FOCUSED;
    if current == xr::SessionState::SYNCHRONIZED && was_shown {
        *away = true;
    }
    if current == xr::SessionState::STOPPING || current == xr::SessionState::IDLE {
        *away = false;
    }
    if current == xr::SessionState::FOCUSED && *away {
        *away = false;
        return true;
    }
    false
}
static AWAY: Mutex<bool> = Mutex::new(false);
/// Active tracking reference space type (LOCAL or STAGE); 0 before space creation (accept any).
static TRACKING_SPACE_TYPE: AtomicI32 = AtomicI32::new(0);
/// Deferred `change_time` (XrTime ns) for a coalesced native `EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING` recenter.
static PENDING_SPACE_CHANGE_NS: AtomicI64 = AtomicI64::new(0);
/// Timestamp (ms) of the last native reference-space change event/application, to suppress duplicate AWAY recenters.
static LAST_SPACE_CHANGE_MS: AtomicU64 = AtomicU64::new(0);

/// Record which OpenXR reference space type (`LOCAL` or `STAGE`) the session tracks in.
pub(crate) fn set_tracking_space_type(space_type: xr::ReferenceSpaceType) {
    TRACKING_SPACE_TYPE.store(space_type.into_raw(), Ordering::Release);
}

/// True while a native reference-space change is pending or occurred within `window_ms`.
pub fn reference_space_change_recent(window_ms: u64) -> bool {
    if PENDING_SPACE_CHANGE_NS.load(Ordering::Acquire) != 0 {
        return true;
    }
    let last = LAST_SPACE_CHANGE_MS.load(Ordering::Acquire);
    if last == 0 {
        return false;
    }
    let now = crate::tracking::now_ms() as u64;
    now >= last && now - last <= window_ms
}

/// A pending space change applies by this long after its event, whatever clock its `change_time` is on.
const SPACE_CHANGE_TIMEOUT_MS: u64 = 500;

/// Whether the space change pending for `target` applies now: `display_time` reached it, or the timeout since its
/// event (`event_ms`) ran out.
fn space_change_due(target: i64, display_time: i64, event_ms: u64, now_ms: u64) -> bool {
    target != 0
        && (display_time <= 0
            || display_time >= target
            || (event_ms != 0 && now_ms.saturating_sub(event_ms) >= SPACE_CHANGE_TIMEOUT_MS))
}

/// Apply a deferred native reference-space recenter once `display_time >= change_time` (coalesces bursts to 1 bump).
pub fn apply_pending_reference_space_change(display_time: i64) {
    let target = PENDING_SPACE_CHANGE_NS.load(Ordering::Acquire);
    if target == 0 {
        return;
    }
    let event_ms = LAST_SPACE_CHANGE_MS.load(Ordering::Acquire);
    if space_change_due(target, display_time, event_ms, crate::tracking::now_ms() as u64) {
        if PENDING_SPACE_CHANGE_NS
            .compare_exchange(target, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            LAST_SPACE_CHANGE_MS.store(crate::tracking::now_ms() as u64, Ordering::Release);
            crate::tracking::cvr_xr_request_recenter();
        }
    }
}

/// OpenXRManager::BeginSession: false when there is no session or it already runs; once begun, a threaded submit
/// wanted before the session started may begin (the submit thread woken).
///
/// # Safety
/// `session` is the live session or 0.
#[cfg(not(test))]
#[no_mangle]
pub unsafe extern "C" fn cvr_xr_begin_session(session: u64) -> bool {
    if session == 0 || SHARED.running.load(Ordering::Relaxed) {
        return false;
    }
    let info = xr::SessionBeginInfo {
        ty: xr::StructureType::SESSION_BEGIN_INFO,
        next: core::ptr::null(),
        primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
    };
    // SAFETY: the live session.
    unsafe {
        let res = xrBeginSession(xr::Session::from_raw(session), &info);
        if res.into_raw() < 0 {
            log!("OpenXRManager: xrBeginSession failed (res={})\n", res.into_raw());
            return false;
        }
        SHARED.running.store(true, Ordering::Relaxed);
        // In case threaded submit was wanted before the session started.
        crate::submit_thread::cvr_xr_notify_submit_thread();
    }
    log!("OpenXRManager: Session begun.\n");
    true
}
/// OpenXRManager::EndSession.
#[cfg(not(test))]
#[no_mangle]
pub unsafe extern "C" fn cvr_xr_end_session(session: u64) {
    if session == 0 || !SHARED.running.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the live session.
    unsafe { xrEndSession(xr::Session::from_raw(session)) };
    SHARED.running.store(false, Ordering::Relaxed);
    log!("OpenXRManager: Session ended.\n");
}

#[cfg(not(test))]
extern "system" {
    fn xrGetCurrentInteractionProfile(session: xr::Session, top: xr::Path, profile: *mut xr::InteractionProfileState) -> xr::Result;
    fn xrPathToString(instance: xr::Instance, path: xr::Path, capacity: u32, count: *mut u32, buffer: *mut core::ffi::c_char) -> xr::Result;
    fn xrEnumerateBoundSourcesForAction(session: xr::Session, info: *const xr::BoundSourcesForActionEnumerateInfo,
        capacity: u32, count: *mut u32, sources: *mut xr::Path) -> xr::Result;
}
/// The hands with a physical input bound to the grip action, for the driving rumble's grip gate
/// (cvr_settings::haptic_route::grip_bound). Some profiles bind none (the Vive wand, Windows MR, the simple
/// controller), and a hand that cannot squeeze can never hold the wheel. Unknown reads as unbound.
///
/// # Safety
/// The live instance and session.
#[cfg(not(test))]
unsafe fn read_grip_bindings(instance: xr::Instance, session: xr::Session) {
    let grip = crate::actions::actions().grip;
    let mut mask = 0u32;
    if grip != 0 {
        let info = xr::BoundSourcesForActionEnumerateInfo {
            ty: xr::StructureType::BOUND_SOURCES_FOR_ACTION_ENUMERATE_INFO,
            next: core::ptr::null(),
            action: xr::Action::from_raw(grip),
        };
        let mut paths = [xr::Path::NULL; 16];
        let mut count = 0u32;
        // SAFETY (whole block): the live session and instance; buffers of the sizes passed.
        unsafe {
            if xrEnumerateBoundSourcesForAction(session, &info, paths.len() as u32, &mut count, paths.as_mut_ptr()).into_raw() >= 0 {
                for path in &paths[..(count as usize).min(paths.len())] {
                    let mut buffer = [0 as core::ffi::c_char; 256];
                    let mut size = 0u32;
                    if xrPathToString(instance, *path, buffer.len() as u32, &mut size, buffer.as_mut_ptr()).into_raw() >= 0 {
                        let name = core::ffi::CStr::from_ptr(buffer.as_ptr()).to_bytes();
                        if name.starts_with(b"/user/hand/left/") {
                            mask |= 1;
                        } else if name.starts_with(b"/user/hand/right/") {
                            mask |= 2;
                        }
                    }
                }
            }
        }
    }
    cvr_settings::haptic_route::set_grip_bound(mask);
    log!(
        "OpenXRManager[Input]: grip bound left={} right={} (driving rumble grip gate applies only to a bound hand)\n",
        mask & 1 != 0,
        mask & 2 != 0
    );
}
#[cfg(not(test))]
extern "C" {
    fn GetInputActionsEnabled() -> i32;
    /// cvr-rig haptics.rs: every pending pulse dropped.
    fn cvr_haptics_clear();
}
/// Each hand's interaction profile as the runtime selected it.
///
/// # Safety
/// The live instance and session.
#[cfg(not(test))]
unsafe fn log_interaction_profiles(instance: xr::Instance, session: xr::Session) {
    // SAFETY (whole body): the manager's handles and paths; buffers of their sizes.
    unsafe {
        let paths = crate::core_handles::core().hand_paths;
        for (hand, &top) in paths.iter().enumerate() {
            let mut profile: xr::InteractionProfileState = core::mem::zeroed();
            profile.ty = xr::StructureType::INTERACTION_PROFILE_STATE;
            let result = xrGetCurrentInteractionProfile(session, xr::Path::from_raw(top), &mut profile);
            let mut name = String::from("unbound");
            if result.into_raw() >= 0 && profile.interaction_profile != xr::Path::NULL {
                let mut buffer = [0 as core::ffi::c_char; 256];
                let mut count = 0u32;
                name = if xrPathToString(instance, profile.interaction_profile, buffer.len() as u32, &mut count, buffer.as_mut_ptr()).into_raw() < 0 {
                    "unresolved".into()
                } else {
                    core::ffi::CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned()
                };
            }
            let prof_id = classify_controller_profile(&name);
            if prof_id != 0 {
                ACTIVE_CONTROLLER_PROFILE.store(prof_id, Ordering::Relaxed);
            }
            log!(
                "OpenXRManager[Input]: hand={} profile={} id={} result={} actions={} xinput={} disable_mouse_y={}\n",
                if hand == 0 { "left" } else { "right" },
                name,
                prof_id,
                result.into_raw(),
                GetInputActionsEnabled(),
                cvr_settings::lc!(xrXInputHook),
                cvr_settings::lc!(xrDisableMouseY)
            );
        }
    }
}

/// OpenXRManager::PollEvents: every event the runtime has queued; a recenter asked for (crate::tracking) when the
/// headset is back on after an absence or the runtime moved the tracking space.
///
/// # Safety
/// `instance` and `session` are the live handles (0 when absent).
#[cfg(not(test))]
#[no_mangle]
pub unsafe extern "C" fn cvr_xr_poll_events(instance: u64, session: u64) {
    if instance == 0 {
        return;
    }
    // SAFETY (whole body): the loader's queue read into a buffer of its size.
    unsafe {
        let instance = xr::Instance::from_raw(instance);
        let mut event: xr::EventDataBuffer = core::mem::zeroed();
        event.ty = xr::StructureType::EVENT_DATA_BUFFER;
        while xrPollEvent(instance, &mut event) == xr::Result::SUCCESS {
            if event.ty == xr::StructureType::EVENT_DATA_VISIBILITY_MASK_CHANGED_KHR {
                log!("OpenXRManager: the runtime changed its lens outlines\n");
                crate::visibility_mask::changed();
            }
            if event.ty == xr::StructureType::EVENT_DATA_SESSION_STATE_CHANGED {
                let changed = &*(&event as *const xr::EventDataBuffer as *const xr::EventDataSessionStateChanged);
                let previous = xr::SessionState::from_raw(SHARED.state.load(Ordering::Relaxed));
                let current = changed.state;
                SHARED.state.store(current.into_raw(), Ordering::Relaxed);
                SHARED.focused.store(current == xr::SessionState::FOCUSED, Ordering::Relaxed);
                if current != xr::SessionState::FOCUSED {
                    crate::input::focus_lost();
                    crate::eye_gaze::note_unlocated();
                }
                log!("OpenXRManager: Session state -> {}\n", current.into_raw());
                let back = {
                    let mut away = AWAY.lock().unwrap_or_else(|p| p.into_inner());
                    on_session_state(&mut away, previous, current)
                };
                if back {
                    if reference_space_change_recent(500) {
                        log!("OpenXRManager: headset back on after recent native recenter -> skipping duplicate auto-recenter.\n");
                    } else if CyberpunkVR_AutoRecenter != 0 {
                        crate::tracking::cvr_xr_request_recenter();
                        log!("OpenXRManager: headset back on after an absence -> automatic recenter.\n");
                    } else {
                        log!("OpenXRManager: headset back on after an absence (xr_auto_recenter=0, not recentering).\n");
                    }
                }
                if current == xr::SessionState::READY {
                    cvr_xr_begin_session(session);
                } else if current == xr::SessionState::STOPPING {
                    // the controllers stop buzzing with the session (main's 0.2.4)
                    cvr_haptics_clear();
                    crate::eye_gaze::on_session_stopped();
                    cvr_xr_end_session(session);
                } else if current == xr::SessionState::EXITING || current == xr::SessionState::LOSS_PENDING {
                    crate::eye_gaze::on_session_stopped();
                    SHARED.stop_frame_thread.store(true, Ordering::Relaxed);
                }
            } else if event.ty == xr::StructureType::EVENT_DATA_INTERACTION_PROFILE_CHANGED {
                crate::eye_gaze::on_interaction_profile_changed();
                // A successful binding suggestion is not proof the runtime selected that profile: the actual per-hand
                // profile reported for input reports (main's 0.2.4).
                if session != 0 {
                    log_interaction_profiles(instance, xr::Session::from_raw(session));
                    read_grip_bindings(instance, xr::Session::from_raw(session));
                }
            } else if event.ty == xr::StructureType::EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING {
                let changed = &*(&event as *const xr::EventDataBuffer as *const xr::EventDataReferenceSpaceChangePending);
                let active_type = TRACKING_SPACE_TYPE.load(Ordering::Acquire);
                let event_type = changed.reference_space_type.into_raw();
                if active_type != 0 && event_type != active_type {
                    log!(
                        "OpenXRManager: Ignoring reference space change for refSpace={} (tracking in {}).\n",
                        event_type,
                        active_type
                    );
                } else {
                    let change_ns = changed.change_time.as_nanos();
                    LAST_SPACE_CHANGE_MS.store(crate::tracking::now_ms() as u64, Ordering::Release);
                    if change_ns > 0 {
                        // Coalesce multiple pending events until display_time reaches change_time so we snapshot
                        // the NEW space pose once instead of double-bumping against the old space.
                        PENDING_SPACE_CHANGE_NS.store(change_ns, Ordering::Release);
                        log!(
                            "OpenXRManager: Tracking space change pending (native recenter), refSpace={} changeTime={} -> deferred local recenter.\n",
                            event_type,
                            change_ns
                        );
                    } else {
                        log!(
                            "OpenXRManager: Tracking space change pending (native recenter), refSpace={} -> local recenter.\n",
                            event_type
                        );
                        crate::tracking::cvr_xr_request_recenter();
                    }
                }
            }
            event = core::mem::zeroed();
            event.ty = xr::StructureType::EVENT_DATA_BUFFER;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn count(states: &[xr::SessionState]) -> usize {
        let mut away = false;
        states.windows(2).filter(|w| on_session_state(&mut away, w[0], w[1])).count()
    }
    #[test]
    fn a_pending_space_change_applies_at_its_time_or_the_timeout() {
        let (target, event) = (5_000_000_000i64, 10_000u64);
        assert!(!space_change_due(0, 9_000_000_000, event, event + 10_000), "nothing pending");
        assert!(!space_change_due(target, 4_000_000_000, event, event + 100));
        assert!(space_change_due(target, target, event, event));
        assert!(space_change_due(target, 0, event, event), "no display time yet");
        // a change_time on another clock never reached: the timeout applies it
        let far = i64::MAX - 1;
        assert!(!space_change_due(far, target, event, event + SPACE_CHANGE_TIMEOUT_MS - 1));
        assert!(space_change_due(far, target, event, event + SPACE_CHANGE_TIMEOUT_MS));
        assert!(!space_change_due(far, target, 0, u64::MAX), "no event time: no timeout");
        assert!(!space_change_due(far, target, event, event - 1), "a clock behind the event");
    }

    #[test]
    fn presence_recenters_as_the_header_asserts() {
        use xr::SessionState as S;
        assert_eq!(count(&[S::IDLE, S::READY, S::SYNCHRONIZED, S::VISIBLE, S::FOCUSED]), 0, "start-up");
        assert_eq!(count(&[S::FOCUSED, S::VISIBLE, S::FOCUSED]), 0, "dashboard");
        assert_eq!(count(&[S::FOCUSED, S::VISIBLE, S::SYNCHRONIZED, S::VISIBLE, S::FOCUSED]), 1, "off and on");
        assert_eq!(count(&[S::FOCUSED, S::SYNCHRONIZED, S::FOCUSED, S::SYNCHRONIZED, S::FOCUSED]), 2, "twice");
    }

    #[test]
    fn classifies_steam_frame_and_standard_profiles() {
        assert_eq!(classify_controller_profile("/interaction_profiles/oculus/touch_controller"), 1);
        assert_eq!(classify_controller_profile("/interaction_profiles/valve/index_controller"), 2);
        assert_eq!(classify_controller_profile("/interaction_profiles/htc/vive_controller"), 3);
        assert_eq!(classify_controller_profile("/interaction_profiles/microsoft/motion_controller"), 4);
        assert_eq!(classify_controller_profile("/interaction_profiles/bytedance/pico4_controller"), 5);
        assert_eq!(classify_controller_profile("/interaction_profiles/valve/frame_controller_valve"), 6);
        assert_eq!(classify_controller_profile("/interaction_profiles/khr/simple_controller"), 7);
        assert_eq!(classify_controller_profile("unbound"), 0);
    }
}
