//! OpenXR `XR_EXT_eye_gaze_interaction` lifecycle and sampling.
//!
//! Keeps an isolated `"eye_gaze"` `XrActionSet` (`priority = 0`) with a single `"gaze_pose"` `POSE_INPUT` action
//! suggested against `/interaction_profiles/ext/eye_gaze_interaction` -> `/user/eyes_ext/input/gaze_ext/pose` so
//! `xr_input_actions=0` never suppresses eye tracking and eye gaze never touches `"gameplay"`.
//!
//! Publishes an `XrGazeSnapshot` through an `SrwLock` so `cvr-render` can read head-space cyclopean gaze rays
//! without blocking the XR loop.
#![cfg_attr(test, allow(dead_code, unused_imports))]

use core::ffi::{c_char, CStr};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use cvr_body::xr::{rotate_vector, Quat, Vec3};
use cvr_host::log;
use openxr_sys as xr;
use xr::Handle as _;

use crate::srw::{Guarded, SrwLock};

const PROFILE_PATH: &CStr = c"/interaction_profiles/ext/eye_gaze_interaction";
const GAZE_POSE_PATH: &CStr = c"/user/eyes_ext/input/gaze_ext/pose";
const BOUND_RECHECK_INTERVAL_US: u64 = 2_000_000;
/// Minimum interval between off-cycle live `xrLocateSpace` polls from render threads (2 ms).
const MIN_LIVE_POLL_US: u64 = 2_000;

#[cfg(not(test))]
extern "system" {
    fn xrCreateActionSet(instance: xr::Instance, info: *const xr::ActionSetCreateInfo, set: *mut xr::ActionSet) -> xr::Result;
    fn xrCreateAction(set: xr::ActionSet, info: *const xr::ActionCreateInfo, action: *mut xr::Action) -> xr::Result;
    fn xrDestroyActionSet(set: xr::ActionSet) -> xr::Result;
    fn xrStringToPath(instance: xr::Instance, text: *const c_char, path: *mut xr::Path) -> xr::Result;
    fn xrSuggestInteractionProfileBindings(instance: xr::Instance, bindings: *const xr::InteractionProfileSuggestedBinding) -> xr::Result;
    fn xrCreateActionSpace(session: xr::Session, info: *const xr::ActionSpaceCreateInfo, space: *mut xr::Space) -> xr::Result;
    fn xrDestroySpace(space: xr::Space) -> xr::Result;
    fn xrGetSystemProperties(instance: xr::Instance, system: xr::SystemId, properties: *mut xr::SystemProperties) -> xr::Result;
    fn xrEnumerateBoundSourcesForAction(
        session: xr::Session,
        info: *const xr::BoundSourcesForActionEnumerateInfo,
        capacity: u32,
        count: *mut u32,
        sources: *mut xr::Path,
    ) -> xr::Result;
    fn xrGetActionStatePose(session: xr::Session, get_info: *const xr::ActionStateGetInfo, state: *mut xr::ActionStatePose) -> xr::Result;
    fn xrLocateSpace(space: xr::Space, base_space: xr::Space, time: xr::Time, location: *mut xr::SpaceLocation) -> xr::Result;
}

#[cfg(test)]
#[allow(non_snake_case)]
mod test_xr_stubs {
    use core::ffi::c_char;
    use openxr_sys as xr;

    pub unsafe fn xrCreateActionSet(_: xr::Instance, _: *const xr::ActionSetCreateInfo, _: *mut xr::ActionSet) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrCreateAction(_: xr::ActionSet, _: *const xr::ActionCreateInfo, _: *mut xr::Action) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrDestroyActionSet(_: xr::ActionSet) -> xr::Result {
        xr::Result::SUCCESS
    }
    pub unsafe fn xrStringToPath(_: xr::Instance, _: *const c_char, _: *mut xr::Path) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrSuggestInteractionProfileBindings(_: xr::Instance, _: *const xr::InteractionProfileSuggestedBinding) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrCreateActionSpace(_: xr::Session, _: *const xr::ActionSpaceCreateInfo, _: *mut xr::Space) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrDestroySpace(_: xr::Space) -> xr::Result {
        xr::Result::SUCCESS
    }
    pub unsafe fn xrGetSystemProperties(_: xr::Instance, _: xr::SystemId, _: *mut xr::SystemProperties) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrEnumerateBoundSourcesForAction(
        _: xr::Session,
        _: *const xr::BoundSourcesForActionEnumerateInfo,
        _: u32,
        _: *mut u32,
        _: *mut xr::Path,
    ) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    pub unsafe fn xrGetActionStatePose(_: xr::Session, _: *const xr::ActionStateGetInfo, _: *mut xr::ActionStatePose) -> xr::Result {
        xr::Result::ERROR_RUNTIME_FAILURE
    }
    #[derive(Clone, Copy)]
    pub struct MockLocate {
        pub result: xr::Result,
        pub orientation: xr::Quaternionf,
        pub position: xr::Vector3f,
        pub flags: xr::SpaceLocationFlags,
        pub sample_time_ns: i64,
    }
    pub static MOCK_LOCATE: std::sync::Mutex<Option<MockLocate>> = std::sync::Mutex::new(None);
    pub static MOCK_LOCATE_CALLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    pub static MOCK_LOCATE_TIMES: std::sync::Mutex<Vec<(i64, bool)>> = std::sync::Mutex::new(Vec::new());
    pub static MOCK_LOCATE_SEQ: std::sync::Mutex<std::collections::VecDeque<MockLocate>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());

    pub unsafe fn xrLocateSpace(_: xr::Space, _: xr::Space, time: xr::Time, loc: *mut xr::SpaceLocation) -> xr::Result {
        MOCK_LOCATE_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let chained = !loc.is_null() && unsafe { !(*loc).next.is_null() };
        MOCK_LOCATE_TIMES.lock().unwrap_or_else(|p| p.into_inner()).push((time.as_nanos(), chained));
        let next = MOCK_LOCATE_SEQ.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
        let m = match next {
            Some(m) => m,
            None => match *MOCK_LOCATE.lock().unwrap_or_else(|p| p.into_inner()) {
                Some(m) => m,
                None => return xr::Result::ERROR_RUNTIME_FAILURE,
            },
        };
        if !loc.is_null() {
            // SAFETY: caller passed a valid SpaceLocation pointer (optionally chaining EyeGazeSampleTimeEXT).
            unsafe {
                (*loc).location_flags = m.flags;
                (*loc).pose.orientation = m.orientation;
                (*loc).pose.position = m.position;
                if !(*loc).next.is_null() {
                    let st = (*loc).next as *mut xr::EyeGazeSampleTimeEXT;
                    if (*st).ty == xr::StructureType::EYE_GAZE_SAMPLE_TIME_EXT {
                        (*st).time = xr::Time::from_nanos(m.sample_time_ns);
                    }
                }
            }
        }
        m.result
    }
}
#[cfg(test)]
use test_xr_stubs::*;

/// Snapshot of the OpenXR eye-gaze runtime state and latest sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct XrGazeSnapshot {
    pub extension_enabled: bool,
    pub instance_ready: bool,
    pub system_supported: bool,
    pub bound_checked: bool,
    pub bound_any: bool,
    pub sample_valid: bool,
    pub duplicate_sample: bool,
    pub test_active: bool,
    pub sample_seq: u64,
    /// When the sample was read.
    pub sample_us: u64,
    /// Hardware `XrEyeGazeSampleTimeEXT` timestamp in nanoseconds (`0` when unsupported/synthetic).
    pub sample_time_ns: i64,
    /// When the tracker's last new one was: a tracker that gives the same sample again and again grows old by this.
    pub new_us: u64,
    pub origin: [f32; 3],
    pub dir: [f32; 3],
    pub valid_samples: u64,
}

static SNAPSHOT_LOCK: SrwLock = SrwLock::new();
static SNAPSHOT: Guarded<XrGazeSnapshot> = Guarded::new(XrGazeSnapshot {
    extension_enabled: false,
    instance_ready: false,
    system_supported: false,
    bound_checked: false,
    bound_any: false,
    sample_valid: false,
    duplicate_sample: false,
    test_active: false,
    sample_seq: 0,
    sample_us: 0,
    sample_time_ns: 0,
    new_us: 0,
    origin: [0.0, 0.0, 0.0],
    dir: [0.0, 0.0, -1.0],
    valid_samples: 0,
});

static ACTION_SET_HANDLE: AtomicU64 = AtomicU64::new(0);
static RECHECK_BOUND: AtomicBool = AtomicBool::new(true);
static LIVE_POLL_READY: AtomicBool = AtomicBool::new(false);
static SYNCING_ACTIONS: AtomicBool = AtomicBool::new(false);
static LAST_LOCATE_US: AtomicU64 = AtomicU64::new(0);
static PUBLISHED_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII guard preventing render-thread `poll_latest_if_newer()` from overlapping `xrSyncActions` on `"eye_gaze"`.
pub struct SyncActionsGuard;

impl Drop for SyncActionsGuard {
    fn drop(&mut self) {
        SYNCING_ACTIONS.store(false, Ordering::Release);
    }
}

/// Marks `xrSyncActions` in flight and drains any active render-thread `xrLocateSpace` before returning.
pub fn begin_sync_actions() -> SyncActionsGuard {
    SYNCING_ACTIONS.store(true, Ordering::Release);
    // Drain any single in-flight render-thread `locate_gaze_locked` holding `STATE`.
    drop(lock_state());
    SyncActionsGuard
}

/// Test override mode: 0 = real OpenXR gaze; 1 = inject valid ray (tan_x, tan_y, -1); 2 = simulate blink/dropout;
/// 3 = the tracker is stuck: the runtime gives its last sample again, valid and with the same time.
pub static TEST_MODE: AtomicI32 = AtomicI32::new(0);
pub static TEST_TAN_X: AtomicU32 = AtomicU32::new(0);
pub static TEST_TAN_Y: AtomicU32 = AtomicU32::new(0);

/// Sets deterministic test gaze overrides for unit and probe tests.
pub fn set_test_gaze(mode: i32, tan_x: f32, tan_y: f32) {
    TEST_TAN_X.store(tan_x.to_bits(), Ordering::Relaxed);
    TEST_TAN_Y.store(tan_y.to_bits(), Ordering::Relaxed);
    TEST_MODE.store(mode, Ordering::Release);
}

struct EyeGazeState {
    extension_enabled: bool,
    instance_ready: bool,
    system_supported: bool,
    bound_checked: bool,
    bound_any: bool,
    last_bound_res: i32,
    last_bound_check_us: u64,
    locate_error_logged: bool,
    sample_time_unsupported: bool,
    pose_active: bool,
    last_display_time: i64,
    last_display_time_us: u64,
    last_sample_time: i64,
    prev_test_mode: i32,
    sample_seq: u64,
    sample_us: u64,
    sample_time_ns: i64,
    new_us: u64,
    origin: [f32; 3],
    dir: [f32; 3],
    valid_samples: u64,
    action_set: u64,
    gaze_action: u64,
    gaze_space: u64,
}

impl EyeGazeState {
    const fn new() -> Self {
        Self {
            extension_enabled: false,
            instance_ready: false,
            system_supported: false,
            bound_checked: false,
            bound_any: false,
            last_bound_res: 0,
            last_bound_check_us: 0,
            locate_error_logged: false,
            sample_time_unsupported: false,
            pose_active: false,
            last_display_time: 0,
            last_display_time_us: 0,
            last_sample_time: 0,
            prev_test_mode: 0,
            sample_seq: 0,
            sample_us: 0,
            sample_time_ns: 0,
            new_us: 0,
            origin: [0.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
            valid_samples: 0,
            action_set: 0,
            gaze_action: 0,
            gaze_space: 0,
        }
    }

    /// What the runtime gave: published, and counted as new when it is.
    fn take(&mut self, sample: Option<([f32; 3], [f32; 3])>, duplicate_sample: bool, now_us: u64) {
        if let Some((origin, dir)) = sample {
            self.origin = origin;
            self.dir = dir;
            self.sample_us = now_us;
            if !duplicate_sample {
                self.new_us = now_us;
                self.sample_seq += 1;
                self.valid_samples += 1;
            }
        }
        self.publish(sample.is_some(), duplicate_sample);
    }
    fn publish(&self, sample_valid: bool, duplicate_sample: bool) {
        let snap = XrGazeSnapshot {
            extension_enabled: self.extension_enabled,
            instance_ready: self.instance_ready,
            system_supported: self.system_supported,
            bound_checked: self.bound_checked,
            bound_any: self.bound_any,
            sample_valid,
            duplicate_sample,
            test_active: self.prev_test_mode != 0,
            sample_seq: self.sample_seq,
            sample_us: self.sample_us,
            sample_time_ns: self.sample_time_ns,
            new_us: self.new_us,
            origin: self.origin,
            dir: self.dir,
            valid_samples: self.valid_samples,
        };
        let guard = SNAPSHOT_LOCK.lock();
        *SNAPSHOT.get(&guard) = snap;
        // Publish `0` when the snapshot is invalid so `poll_latest_if_newer()` skips `SNAPSHOT_LOCK`
        // during shutdown, session-stop, unlocated head, or dropout states.
        PUBLISHED_SEQ.store(if sample_valid { self.sample_seq } else { 0 }, Ordering::Release);
    }
}

static STATE: Mutex<EyeGazeState> = Mutex::new(EyeGazeState::new());

fn lock_state() -> std::sync::MutexGuard<'static, EyeGazeState> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

fn copy_name(dst: &mut [c_char], src: &str) {
    for (d, s) in dst.iter_mut().zip(src.bytes()) {
        *d = s as c_char;
    }
}

fn normalize_dir(v: [f32; 3]) -> Option<[f32; 3]> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return None;
    }
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if !len_sq.is_finite() || len_sq <= 1e-10 {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    Some([v[0] * inv, v[1] * inv, v[2] * inv])
}

/// Enables `XR_EXT_eye_gaze_interaction` when advertised by the OpenXR runtime.
pub fn choose_extensions(available: &[xr::ExtensionProperties], enabled: &mut Vec<*const c_char>) {
    let mut st = lock_state();
    st.extension_enabled = false;
    st.instance_ready = false;
    st.system_supported = false;
    for p in available {
        // SAFETY: OpenXR runtime wrote a NUL-terminated extension name within `p.extension_name`.
        let name = unsafe { CStr::from_ptr(p.extension_name.as_ptr()) };
        if name.to_bytes_with_nul() == xr::EXT_EYE_GAZE_INTERACTION_EXTENSION_NAME {
            st.extension_enabled = true;
            enabled.push(xr::EXT_EYE_GAZE_INTERACTION_EXTENSION_NAME.as_ptr().cast());
            break;
        }
    }
    st.publish(false, false);
    let supported = st.extension_enabled as i32;
    drop(st);
    log!("OpenXRManager: eye-gaze (XR_EXT_eye_gaze_interaction) supported={supported}\n");
}

/// Queries `XrSystemEyeGazeInteractionPropertiesEXT` for the selected OpenXR system.
pub fn inspect_system(instance: xr::Instance, system_id: xr::SystemId) {
    let mut st = lock_state();
    st.instance_ready = false;
    st.system_supported = false;
    if !st.extension_enabled || instance == xr::Instance::NULL || system_id == xr::SystemId::NULL {
        st.publish(false, false);
        return;
    }

    // SAFETY: `gaze_props` is chained onto `sys_props` for `xrGetSystemProperties`.
    let (res, supported) = unsafe {
        let mut gaze_props: xr::SystemEyeGazeInteractionPropertiesEXT = core::mem::zeroed();
        gaze_props.ty = xr::StructureType::SYSTEM_EYE_GAZE_INTERACTION_PROPERTIES_EXT;
        let mut sys_props: xr::SystemProperties = core::mem::zeroed();
        sys_props.ty = xr::StructureType::SYSTEM_PROPERTIES;
        sys_props.next = (&raw mut gaze_props).cast();
        let res = xrGetSystemProperties(instance, system_id, &mut sys_props);
        let supported = res.into_raw() >= 0 && gaze_props.supports_eye_gaze_interaction != xr::FALSE;
        (res.into_raw(), supported)
    };
    st.system_supported = supported;
    st.instance_ready = true;
    st.publish(false, false);
    drop(st);
    log!("[eye-gaze] system supportsEyeGazeInteraction={} (res={res})\n", supported as i32);
}

/// Creates the isolated `"eye_gaze"` action set and `"gaze_pose"` action, independent of `xr_input_actions`.
pub fn create_actions(instance: xr::Instance) {
    let mut st = lock_state();
    if !st.extension_enabled || instance == xr::Instance::NULL {
        return;
    }

    // SAFETY: OpenXR loader calls with zero-initialized structs and valid `ty` tags.
    unsafe {
        let mut set_info: xr::ActionSetCreateInfo = core::mem::zeroed();
        set_info.ty = xr::StructureType::ACTION_SET_CREATE_INFO;
        copy_name(&mut set_info.action_set_name, "eye_gaze");
        copy_name(&mut set_info.localized_action_set_name, "Eye Gaze");
        set_info.priority = 0;
        let mut set = xr::ActionSet::NULL;
        let res = xrCreateActionSet(instance, &set_info, &mut set);
        if res.into_raw() < 0 || set == xr::ActionSet::NULL {
            log!("[eye-gaze] failed to create action set (res={})\n", res.into_raw());
            return;
        }

        let mut action_info: xr::ActionCreateInfo = core::mem::zeroed();
        action_info.ty = xr::StructureType::ACTION_CREATE_INFO;
        action_info.action_type = xr::ActionType::POSE_INPUT;
        copy_name(&mut action_info.action_name, "gaze_pose");
        copy_name(&mut action_info.localized_action_name, "Eye Gaze Pose");
        let mut action = xr::Action::NULL;
        let res = xrCreateAction(set, &action_info, &mut action);
        if res.into_raw() < 0 || action == xr::Action::NULL {
            log!("[eye-gaze] failed to create gaze_pose action (res={})\n", res.into_raw());
            xrDestroyActionSet(set);
            return;
        }

        st.action_set = set.into_raw();
        st.gaze_action = action.into_raw();
        ACTION_SET_HANDLE.store(st.action_set, Ordering::Release);

        let mut profile = xr::Path::NULL;
        let mut binding_path = xr::Path::NULL;
        if xrStringToPath(instance, PROFILE_PATH.as_ptr(), &mut profile).into_raw() >= 0
            && xrStringToPath(instance, GAZE_POSE_PATH.as_ptr(), &mut binding_path).into_raw() >= 0
        {
            let binding = xr::ActionSuggestedBinding {
                action,
                binding: binding_path,
            };
            let sb = xr::InteractionProfileSuggestedBinding {
                ty: xr::StructureType::INTERACTION_PROFILE_SUGGESTED_BINDING,
                next: core::ptr::null(),
                interaction_profile: profile,
                count_suggested_bindings: 1,
                suggested_bindings: &binding,
            };
            let suggest_res = xrSuggestInteractionProfileBindings(instance, &sb);
            log!(
                "[eye-gaze] suggest bindings {} -> {}\n",
                PROFILE_PATH.to_str().unwrap_or(""),
                suggest_res.into_raw()
            );
        }
    }
}

/// Returns the isolated `"eye_gaze"` `XrActionSet` raw handle (or 0 if unavailable).
pub fn action_set() -> u64 {
    ACTION_SET_HANDLE.load(Ordering::Acquire)
}

/// Creates the gaze `XrActionSpace` once the session has attached action sets.
pub fn on_session_created(session: u64) {
    let mut st = lock_state();
    if st.gaze_space != 0 {
        // SAFETY: `gaze_space` was created by `xrCreateActionSpace` and is destroyed before replacing it.
        unsafe { xrDestroySpace(xr::Space::from_raw(st.gaze_space)) };
        st.gaze_space = 0;
    }
    st.bound_checked = false;
    st.bound_any = false;
    st.last_bound_res = 0;
    st.last_bound_check_us = 0;
    RECHECK_BOUND.store(true, Ordering::Relaxed);
    st.locate_error_logged = false;
    st.sample_time_unsupported = false;
    st.pose_active = false;
    st.last_display_time = 0;
    st.last_display_time_us = 0;
    st.last_sample_time = 0;
    st.sample_time_ns = 0;
    st.prev_test_mode = 0;
    LIVE_POLL_READY.store(false, Ordering::Release);
    LAST_LOCATE_US.store(0, Ordering::Relaxed);
    if session == 0 || st.gaze_action == 0 {
        st.publish(false, false);
        return;
    }

    let info = xr::ActionSpaceCreateInfo {
        ty: xr::StructureType::ACTION_SPACE_CREATE_INFO,
        next: core::ptr::null(),
        action: xr::Action::from_raw(st.gaze_action),
        subaction_path: xr::Path::NULL,
        pose_in_action_space: xr::Posef {
            orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
        },
    };
    let mut space = xr::Space::NULL;
    // SAFETY: `session` and `st.gaze_action` are live OpenXR handles from this lifecycle.
    let res = unsafe { xrCreateActionSpace(xr::Session::from_raw(session), &info, &mut space) };
    if res.into_raw() < 0 {
        log!("[eye-gaze] xrCreateActionSpace failed (res={})\n", res.into_raw());
        st.gaze_space = 0;
    } else {
        st.gaze_space = space.into_raw();
    }
    st.publish(false, false);
}

/// Resets transient sample validity when the OpenXR session stops.
pub fn on_session_stopped() {
    LIVE_POLL_READY.store(false, Ordering::Release);
    LAST_LOCATE_US.store(0, Ordering::Relaxed);
    let mut st = lock_state();
    st.pose_active = false;
    st.last_display_time = 0;
    st.last_display_time_us = 0;
    st.last_sample_time = 0;
    st.sample_time_ns = 0;
    st.prev_test_mode = 0;
    st.publish(false, false);
}

/// Requests a bound-source recheck on the next focused XR cycle after an interaction-profile change.
pub fn on_interaction_profile_changed() {
    RECHECK_BOUND.store(true, Ordering::Relaxed);
}

/// Destroys `gaze_space` and clears session-scoped eye-gaze state before `xrDestroySession`.
pub fn on_session_destroying() {
    LIVE_POLL_READY.store(false, Ordering::Release);
    LAST_LOCATE_US.store(0, Ordering::Relaxed);
    let mut st = lock_state();
    if st.gaze_space != 0 {
        // SAFETY: `gaze_space` was created by `xrCreateActionSpace` and is destroyed once before session teardown.
        unsafe { xrDestroySpace(xr::Space::from_raw(st.gaze_space)) };
        st.gaze_space = 0;
    }
    st.bound_checked = false;
    st.bound_any = false;
    st.last_bound_res = 0;
    st.last_bound_check_us = 0;
    RECHECK_BOUND.store(true, Ordering::Relaxed);
    st.locate_error_logged = false;
    st.sample_time_unsupported = false;
    st.pose_active = false;
    st.last_display_time = 0;
    st.last_display_time_us = 0;
    st.last_sample_time = 0;
    st.sample_time_ns = 0;
    st.prev_test_mode = 0;
    st.publish(false, false);
}

/// Destroys the isolated `"eye_gaze"` action set at session teardown.
pub fn destroy_actions() {
    let mut st = lock_state();
    ACTION_SET_HANDLE.store(0, Ordering::Release);
    if st.action_set != 0 {
        // SAFETY: `action_set` was created by `xrCreateActionSet` and is destroyed once.
        unsafe { xrDestroyActionSet(xr::ActionSet::from_raw(st.action_set)) };
        st.action_set = 0;
    }
    st.gaze_action = 0;
}

/// Tears down all eye-gaze OpenXR state prior to `xrDestroyInstance`.
pub fn shutdown() {
    on_session_destroying();
    destroy_actions();
    let mut st = lock_state();
    st.extension_enabled = false;
    st.instance_ready = false;
    st.system_supported = false;
    st.prev_test_mode = 0;
    st.sample_seq = 0;
    st.sample_us = 0;
    st.sample_time_ns = 0;
    st.new_us = 0;
    st.origin = [0.0, 0.0, 0.0];
    st.dir = [0.0, 0.0, -1.0];
    st.valid_samples = 0;
    st.publish(false, false);
}

/// Marks live OpenXR gaze sample validity false when the cycle has no located head.
pub fn note_unlocated() {
    if TEST_MODE.load(Ordering::Relaxed) != 0 {
        return;
    }
    LIVE_POLL_READY.store(false, Ordering::Release);
    let mut st = lock_state();
    st.pose_active = false;
    st.publish(false, false);
}

fn qpc_now_us() -> u64 {
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut t, mut f) = (0i64, 0i64);
    // SAFETY: plain out-parameters.
    unsafe {
        QueryPerformanceFrequency(&mut f);
        QueryPerformanceCounter(&mut t);
    }
    if f <= 0 || t <= 0 {
        return 0;
    }
    let whole = (t / f) as u64;
    let rem = (t % f) as u64;
    whole.saturating_mul(1_000_000).saturating_add(rem.saturating_mul(1_000_000) / f as u64)
}

/// Locates `gaze_space` relative to `view_space` at `locate_time` while holding `STATE`.
///
/// Returns `Some((origin, dir, sample_time_ns, duplicate_sample))` when tracked orientation is valid
/// (`sample_time_ns == 0` when `XrEyeGazeSampleTimeEXT` is unsupported or absent).
fn locate_gaze_locked(
    st: &mut EyeGazeState,
    view_space: u64,
    locate_time: i64,
) -> Option<([f32; 3], [f32; 3], i64, bool)> {
    if st.gaze_space == 0 || view_space == 0 || locate_time <= 0 {
        return None;
    }
    // SAFETY: caller holds `STATE`, guaranteeing `st.gaze_space` (and `view_space` via teardown ordering) remain live.
    unsafe {
        let mut sample_time: xr::EyeGazeSampleTimeEXT = core::mem::zeroed();
        sample_time.ty = xr::StructureType::EYE_GAZE_SAMPLE_TIME_EXT;
        let mut loc: xr::SpaceLocation = core::mem::zeroed();
        loc.ty = xr::StructureType::SPACE_LOCATION;
        loc.next = if st.sample_time_unsupported {
            core::ptr::null_mut()
        } else {
            (&raw mut sample_time).cast()
        };
        let gaze_space = xr::Space::from_raw(st.gaze_space);
        let view_space = xr::Space::from_raw(view_space);
        let mut effective_time = locate_time;
        let mut loc_res = xrLocateSpace(gaze_space, view_space, xr::Time::from_nanos(effective_time), &mut loc);
        // If an extrapolated time was rejected, fall back once to the XR thread's last predicted display time.
        if loc_res == xr::Result::ERROR_TIME_INVALID && st.last_display_time > 0 && effective_time != st.last_display_time {
            effective_time = st.last_display_time;
            sample_time.time = xr::Time::from_nanos(0);
            loc.location_flags = xr::SpaceLocationFlags::EMPTY;
            loc_res = xrLocateSpace(gaze_space, view_space, xr::Time::from_nanos(effective_time), &mut loc);
        }
        if loc_res == xr::Result::ERROR_SESSION_LOST || loc_res == xr::Result::ERROR_INSTANCE_LOST {
            st.pose_active = false;
            LIVE_POLL_READY.store(false, Ordering::Release);
            if !st.locate_error_logged {
                st.locate_error_logged = true;
                log!("[eye-gaze] xrLocateSpace failed (res={}); disabling live poll\n", loc_res.into_raw());
            }
            return None;
        }
        if loc_res.into_raw() < 0 && loc_res != xr::Result::ERROR_TIME_INVALID && !st.sample_time_unsupported {
            let mut retry_loc: xr::SpaceLocation = core::mem::zeroed();
            retry_loc.ty = xr::StructureType::SPACE_LOCATION;
            let retry_res = xrLocateSpace(gaze_space, view_space, xr::Time::from_nanos(effective_time), &mut retry_loc);
            if retry_res.into_raw() >= 0 {
                st.sample_time_unsupported = true;
                loc = retry_loc;
                loc_res = retry_res;
                log!("[eye-gaze] XrEyeGazeSampleTimeEXT unsupported; falling back to unchained xrLocateSpace\n");
            }
        }
        if loc_res.into_raw() < 0 {
            if !st.locate_error_logged {
                st.locate_error_logged = true;
                log!("[eye-gaze] xrLocateSpace failed (res={})\n", loc_res.into_raw());
            }
            return None;
        }
        let need_ori = xr::SpaceLocationFlags::ORIENTATION_VALID | xr::SpaceLocationFlags::ORIENTATION_TRACKED;
        if (loc.location_flags & need_ori) != need_ori {
            return None;
        }
        let raw_q = loc.pose.orientation;
        let q_len_sq = raw_q.x * raw_q.x + raw_q.y * raw_q.y + raw_q.z * raw_q.z + raw_q.w * raw_q.w;
        if !q_len_sq.is_finite() || q_len_sq <= 1e-6 {
            return None;
        }
        let inv_q = 1.0 / q_len_sq.sqrt();
        let q = Quat {
            x: raw_q.x * inv_q,
            y: raw_q.y * inv_q,
            z: raw_q.z * inv_q,
            w: raw_q.w * inv_q,
        };
        let fwd = rotate_vector(q, Vec3 { x: 0.0, y: 0.0, z: -1.0 });
        let dir = normalize_dir([fwd.x, fwd.y, fwd.z])?;
        let origin = if loc.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID)
            && loc.pose.position.x.is_finite()
            && loc.pose.position.y.is_finite()
            && loc.pose.position.z.is_finite()
        {
            [loc.pose.position.x, loc.pose.position.y, loc.pose.position.z]
        } else {
            [0.0, 0.0, 0.0]
        };
        let mut sample_time_ns = 0i64;
        let mut duplicate_sample = false;
        if !st.sample_time_unsupported && sample_time.time.as_nanos() > 0 {
            let t = sample_time.time.as_nanos();
            sample_time_ns = t;
            duplicate_sample = st.last_sample_time > 0 && t <= st.last_sample_time;
            st.last_sample_time = st.last_sample_time.max(t);
        }
        Some((origin, dir, sample_time_ns, duplicate_sample))
    }
}

fn apply_xr_sample_locked(
    st: &mut EyeGazeState,
    now_us: u64,
    origin: [f32; 3],
    dir: [f32; 3],
    sample_time_ns: i64,
    duplicate_sample: bool,
) {
    st.sample_us = now_us;
    if !duplicate_sample {
        st.new_us = now_us;
        st.origin = origin;
        st.dir = dir;
        st.sample_time_ns = sample_time_ns;
        st.sample_seq += 1;
        st.valid_samples += 1;
    }
}
fn dir_or_origin_changed(prev_origin: [f32; 3], prev_dir: [f32; 3], origin: [f32; 3], dir: [f32; 3]) -> bool {
    let dot = prev_dir[0] * dir[0] + prev_dir[1] * dir[1] + prev_dir[2] * dir[2];
    if dot < 0.999999 {
        return true;
    }
    let dx = origin[0] - prev_origin[0];
    let dy = origin[1] - prev_origin[1];
    let dz = origin[2] - prev_origin[2];
    (dx * dx + dy * dy + dz * dz) > 1e-8
}

/// Samples `XR_EXT_eye_gaze_interaction` after `xrSyncActions` on the XR frame thread and publishes a snapshot.
pub fn sample_openxr(session: u64, view_space: u64, display_time: i64, sync_ok: bool) {
    sample_openxr_at(session, view_space, display_time, sync_ok, qpc_now_us());
}

fn sample_openxr_at(session: u64, view_space: u64, display_time: i64, sync_ok: bool, now_us: u64) {
    let test_mode = TEST_MODE.load(Ordering::Relaxed);
    let mut st = lock_state();
    if (st.prev_test_mode != 0) != (test_mode != 0) {
        st.last_sample_time = 0;
    }
    st.prev_test_mode = test_mode;

    if test_mode != 0 {
        LIVE_POLL_READY.store(false, Ordering::Release);
        st.pose_active = false;
        if test_mode == 1 {
            let tan_x = f32::from_bits(TEST_TAN_X.load(Ordering::Relaxed));
            let tan_y = f32::from_bits(TEST_TAN_Y.load(Ordering::Relaxed));
            st.sample_time_ns = 0;
            st.take(Some(([0.0; 3], normalize_dir([tan_x, tan_y, -1.0]).unwrap_or([0.0, 0.0, -1.0]))), false, now_us);
        } else if test_mode == 3 && st.valid_samples != 0 {
            let again = (st.origin, st.dir);
            st.take(Some(again), true, now_us);
        } else {
            st.take(None, false, now_us);
        }
        return;
    }

    if !st.extension_enabled || st.gaze_space == 0 || view_space == 0 {
        LIVE_POLL_READY.store(false, Ordering::Release);
        st.pose_active = false;
        st.publish(false, false);
        return;
    }

    let mut sample_valid = false;
    let mut duplicate_sample = false;
    let mut sample_origin = [0.0f32; 3];
    let mut sample_dir = [0.0f32, 0.0, -1.0];
    let mut sample_time_ns = 0i64;
    let mut live_poll_ready = false;

    if crate::events::session_state() == xr::SessionState::FOCUSED
        && sync_ok
        && session != 0
        && st.gaze_action != 0
    {
        let xr_session = xr::Session::from_raw(session);
        let recheck = RECHECK_BOUND.swap(false, Ordering::Relaxed);
        let periodic = !st.bound_any
            && (st.last_bound_check_us == 0
                || (now_us >= st.last_bound_check_us && (now_us - st.last_bound_check_us) >= BOUND_RECHECK_INTERVAL_US));
        if recheck || periodic {
            st.last_bound_check_us = now_us;
            let bound_info = xr::BoundSourcesForActionEnumerateInfo {
                ty: xr::StructureType::BOUND_SOURCES_FOR_ACTION_ENUMERATE_INFO,
                next: core::ptr::null(),
                action: xr::Action::from_raw(st.gaze_action),
            };
            let mut count = 0u32;
            // SAFETY: live session and gaze action; querying bound source count only.
            let bound_res = unsafe {
                xrEnumerateBoundSourcesForAction(xr_session, &bound_info, 0, &mut count, core::ptr::null_mut())
            }
            .into_raw();
            let prev_bound_any = st.bound_any;
            st.bound_any = bound_res >= 0 && count > 0;
            if !st.bound_checked || st.bound_any != prev_bound_any || bound_res != st.last_bound_res {
                log!(
                    "[eye-gaze] bound sources={count} (res={bound_res}, systemSupported={})\n",
                    st.system_supported as i32
                );
            }
            st.last_bound_res = bound_res;
            st.bound_checked = true;
        }

        // SAFETY: OpenXR calls with live session/action/space handles and valid `ty` tags.
        let pose_active = unsafe {
            let get_info = xr::ActionStateGetInfo {
                ty: xr::StructureType::ACTION_STATE_GET_INFO,
                next: core::ptr::null(),
                action: xr::Action::from_raw(st.gaze_action),
                subaction_path: xr::Path::NULL,
            };
            let mut pose_state: xr::ActionStatePose = core::mem::zeroed();
            pose_state.ty = xr::StructureType::ACTION_STATE_POSE;
            let pose_res = xrGetActionStatePose(xr_session, &get_info, &mut pose_state);
            pose_res.into_raw() >= 0 && pose_state.is_active != xr::FALSE
        };
        if pose_active {
            st.bound_any = true;
        }
        if display_time > 0 {
            st.last_display_time = display_time;
            st.last_display_time_us = now_us;
        }
        if (pose_active || st.bound_any || st.system_supported) && display_time > 0 {
            LAST_LOCATE_US.fetch_max(now_us, Ordering::Relaxed);
            if let Some((origin, dir, hw_time_ns, dup)) = locate_gaze_locked(&mut st, view_space, display_time) {
                sample_origin = origin;
                sample_dir = dir;
                sample_time_ns = hw_time_ns;
                sample_valid = true;
                duplicate_sample = dup;
                st.bound_any = true;
            }
            live_poll_ready = pose_active || sample_valid;
        }
    }

    st.pose_active = live_poll_ready;
    LIVE_POLL_READY.store(live_poll_ready, Ordering::Release);
    if sample_valid {
        apply_xr_sample_locked(&mut st, now_us, sample_origin, sample_dir, sample_time_ns, duplicate_sample);
    }
    st.publish(sample_valid, duplicate_sample);
}

/// Fast-path live poll for frame-start latching: returns `None` without calling QPC or locking `SNAPSHOT`
/// when eye gaze is inactive/unsupported or when `PUBLISHED_SEQ <= last_consumed_seq`. When live polling is
/// active, checks QPC against the 2 ms throttle and issues a non-blocking `xrLocateSpace` when due.
pub fn poll_latest_if_newer(last_consumed_seq: u64) -> Option<XrGazeSnapshot> {
    if TEST_MODE.load(Ordering::Relaxed) != 0
        || !LIVE_POLL_READY.load(Ordering::Acquire)
        || SYNCING_ACTIONS.load(Ordering::Acquire)
    {
        return (PUBLISHED_SEQ.load(Ordering::Acquire) > last_consumed_seq).then(snapshot);
    }
    let now_us = qpc_now_us();
    let last = LAST_LOCATE_US.load(Ordering::Relaxed);
    if last != 0 && now_us.saturating_sub(last) < MIN_LIVE_POLL_US {
        return (PUBLISHED_SEQ.load(Ordering::Acquire) > last_consumed_seq).then(snapshot);
    }
    poll_latest_at_inner(now_us, None);
    (PUBLISHED_SEQ.load(Ordering::Acquire) > last_consumed_seq).then(snapshot)
}

#[cfg(test)]
fn poll_latest_at(now_us: u64, override_space_time: Option<(u64, i64)>) -> XrGazeSnapshot {
    poll_latest_at_inner(now_us, override_space_time);
    snapshot()
}

fn poll_latest_at_inner(now_us: u64, override_space_time: Option<(u64, i64)>) {
    if TEST_MODE.load(Ordering::Relaxed) != 0
        || !LIVE_POLL_READY.load(Ordering::Acquire)
        || SYNCING_ACTIONS.load(Ordering::Acquire)
    {
        return;
    }
    let last = LAST_LOCATE_US.load(Ordering::Relaxed);
    if last != 0 && now_us.saturating_sub(last) < MIN_LIVE_POLL_US {
        return;
    }
    let Ok(mut st) = STATE.try_lock() else {
        return;
    };
    if TEST_MODE.load(Ordering::Relaxed) != 0
        || SYNCING_ACTIONS.load(Ordering::Acquire)
        || !st.extension_enabled
        || st.gaze_space == 0
        || !st.pose_active
    {
        return;
    }
    let last = LAST_LOCATE_US.load(Ordering::Relaxed);
    if last != 0 && now_us.saturating_sub(last) < MIN_LIVE_POLL_US {
        return;
    }
    let (view_space, locate_time) = match override_space_time {
        Some(pair) => pair,
        None => {
            if crate::events::session_state() != xr::SessionState::FOCUSED || !crate::events::session_running() {
                return;
            }
            let view_space = crate::frame::VIEW_SPACE.load(Ordering::Acquire);
            // Advance from the XR frame thread's last predicted display time by bounded wall-clock elapsed time
            // (<= 16 ms) rather than multi-frame pipeline-predicted HMD aim time.
            let locate_time = if st.last_display_time > 0 {
                let elapsed_us = now_us.saturating_sub(st.last_display_time_us).min(16_000);
                st.last_display_time.saturating_add((elapsed_us as i64) * 1_000)
            } else {
                0
            };
            (view_space, locate_time)
        }
    };
    if view_space == 0 || locate_time <= 0 {
        return;
    }
    LAST_LOCATE_US.fetch_max(now_us, Ordering::Relaxed);
    if let Some((origin, dir, sample_time_ns, duplicate)) = locate_gaze_locked(&mut st, view_space, locate_time) {
        let is_newer = if sample_time_ns > 0 {
            !duplicate
        } else {
            st.valid_samples == 0 || dir_or_origin_changed(st.origin, st.dir, origin, dir)
        };
        if is_newer {
            st.origin = origin;
            st.dir = dir;
            st.sample_us = now_us;
            st.new_us = now_us;
            st.sample_time_ns = sample_time_ns;
            st.sample_seq += 1;
            st.valid_samples += 1;
            st.publish(true, false);
        }
    }
}

/// Reads the latest published OpenXR eye-gaze snapshot.
pub fn snapshot() -> XrGazeSnapshot {
    let guard = SNAPSHOT_LOCK.lock();
    *SNAPSHOT.get(&guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reset_all() {
        set_test_gaze(0, 0.0, 0.0);
        SYNCING_ACTIONS.store(false, Ordering::Release);
        test_xr_stubs::MOCK_LOCATE_CALLS.store(0, Ordering::Relaxed);
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        test_xr_stubs::MOCK_LOCATE_SEQ.lock().unwrap_or_else(|p| p.into_inner()).clear();
        test_xr_stubs::MOCK_LOCATE_TIMES.lock().unwrap_or_else(|p| p.into_inner()).clear();
        shutdown();
        let mut st = lock_state();
        st.sample_seq = 0;
        st.publish(false, false);
    }

    #[test]
    fn snapshot_srw_round_trips_published_fields() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();
        {
            let mut st = lock_state();
            st.extension_enabled = true;
            st.instance_ready = true;
            st.system_supported = true;
            st.bound_checked = true;
            st.bound_any = true;
            st.sample_seq = 42;
            st.sample_us = 123_456;
            st.origin = [0.01, -0.02, 0.03];
            st.dir = [0.1, 0.2, -0.9746794];
            st.valid_samples = 42;
            st.publish(true, true);
        }
        let s = snapshot();
        assert!(s.extension_enabled);
        assert!(s.instance_ready);
        assert!(s.system_supported);
        assert!(s.bound_checked);
        assert!(s.bound_any);
        assert!(s.sample_valid);
        assert!(s.duplicate_sample);
        assert_eq!(s.sample_seq, 42);
        assert_eq!(s.sample_us, 123_456);
        assert_eq!(s.origin, [0.01, -0.02, 0.03]);
        assert_eq!(s.dir, [0.1, 0.2, -0.9746794]);
        assert_eq!(s.valid_samples, 42);
        reset_all();
    }

    #[test]
    fn test_mode_overrides_and_state_transitions() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();

        set_test_gaze(1, 0.25, -0.5);
        sample_openxr_at(0, 0, 0, false, 10_000);
        let s1 = snapshot();
        assert!(s1.sample_valid);
        assert!(s1.test_active);
        assert!(!s1.duplicate_sample);
        assert_eq!(s1.sample_seq, 1);
        assert_eq!(s1.sample_us, 10_000);
        assert_eq!(s1.valid_samples, 1);
        assert!(s1.dir[0] > 0.0 && s1.dir[1] < 0.0 && s1.dir[2] < 0.0);
        let len = (s1.dir[0] * s1.dir[0] + s1.dir[1] * s1.dir[1] + s1.dir[2] * s1.dir[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-5);

        // stuck: read again and again, and never new
        set_test_gaze(3, 0.0, 0.0);
        for now in [12_000, 14_000] {
            sample_openxr_at(0, 0, 0, false, now);
            let s = snapshot();
            assert!(s.sample_valid && s.duplicate_sample);
            assert_eq!((s.sample_us, s.new_us, s.sample_seq, s.valid_samples, s.dir), (now, 10_000, 1, 1, s1.dir));
        }

        set_test_gaze(2, 0.0, 0.0);
        sample_openxr_at(0, 0, 0, false, 20_000);
        let s2 = snapshot();
        assert!(!s2.sample_valid);
        assert!(s2.test_active);
        assert_eq!(s2.valid_samples, 1);

        set_test_gaze(0, 0.0, 0.0);
        sample_openxr_at(0, 0, 0, false, 30_000);
        let s3 = snapshot();
        assert!(!s3.sample_valid);
        assert!(!s3.test_active);
        assert!(!s3.extension_enabled);

        {
            let mut st = lock_state();
            st.extension_enabled = true;
            st.instance_ready = true;
            st.publish(true, false);
        }
        assert!(snapshot().sample_valid);
        on_session_stopped();
        assert!(!snapshot().sample_valid);

        {
            let st = lock_state();
            st.publish(true, false);
        }
        note_unlocated();
        assert!(!snapshot().sample_valid);

        shutdown();
        let end = snapshot();
        assert!(!end.extension_enabled && !end.instance_ready && !end.sample_valid);
        assert_eq!(action_set(), 0);
    }

    #[test]
    fn choose_extensions_detects_eye_gaze_extension() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();
        let mut props: xr::ExtensionProperties = unsafe { core::mem::zeroed() };
        props.ty = xr::StructureType::EXTENSION_PROPERTIES;
        for (dst, &src) in props.extension_name.iter_mut().zip(xr::EXT_EYE_GAZE_INTERACTION_EXTENSION_NAME) {
            *dst = src as c_char;
        }
        let mut enabled = Vec::new();
        choose_extensions(&[props], &mut enabled);
        assert_eq!(enabled.len(), 1);
        assert!(snapshot().extension_enabled);
        assert!(!snapshot().instance_ready);

        enabled.clear();
        choose_extensions(&[], &mut enabled);
        assert!(enabled.is_empty());
        assert!(!snapshot().extension_enabled);
        reset_all();
    }

    #[test]
    fn normalize_dir_rejects_degenerate_vectors() {
        assert!(normalize_dir([0.0, 0.0, 0.0]).is_none());
        assert!(normalize_dir([f32::NAN, 0.0, -1.0]).is_none());
        assert!(normalize_dir([0.0, f32::INFINITY, -1.0]).is_none());
        let ok = normalize_dir([0.0, 3.0, -4.0]).unwrap();
        assert!((ok[1] - 0.6).abs() < 1e-6 && (ok[2] + 0.8).abs() < 1e-6);
    }

    #[test]
    fn poll_latest_throttles_deduplicates_and_fast_forwards_new_samples() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();
        test_xr_stubs::MOCK_LOCATE_CALLS.store(0, Ordering::Relaxed);
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = None;

        // Seed an active gaze session with one XR-cycle sample at t=10_000 us.
        {
            let mut st = lock_state();
            st.extension_enabled = true;
            st.instance_ready = true;
            st.system_supported = true;
            st.bound_any = true;
            st.gaze_space = 0x1234;
            st.pose_active = true;
            st.last_display_time = 50_000_000;
            st.last_sample_time = 40_000_000;
            st.sample_seq = 1;
            st.valid_samples = 1;
            st.sample_us = 10_000;
            st.dir = [0.0, 0.0, -1.0];
            st.publish(true, false);
        }
        LIVE_POLL_READY.store(true, Ordering::Release);
        LAST_LOCATE_US.store(10_000, Ordering::Relaxed);

        let yaw10_rad = 10.0_f32.to_radians();
        let q_yaw10 = xr::Quaternionf {
            x: 0.0,
            y: -(yaw10_rad * 0.5).sin(), // rotate -Z toward +X
            z: 0.0,
            w: (yaw10_rad * 0.5).cos(),
        };
        let valid_flags = xr::SpaceLocationFlags::ORIENTATION_VALID
            | xr::SpaceLocationFlags::ORIENTATION_TRACKED
            | xr::SpaceLocationFlags::POSITION_VALID;

        // Within 2 ms throttle window -> zero OpenXR calls.
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = Some(test_xr_stubs::MockLocate {
            result: xr::Result::SUCCESS,
            orientation: q_yaw10,
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
            flags: valid_flags,
            sample_time_ns: 45_000_000,
        });
        let throttled = poll_latest_at(11_500, Some((0x5678, 55_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 0);
        assert_eq!(throttled.sample_seq, 1);

        // Past 2 ms throttle with newer hardware sample_time -> publishes immediately!
        let fresh = poll_latest_at(12_500, Some((0x5678, 55_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.sample_seq, 2);
        assert_eq!(fresh.valid_samples, 2);
        assert_eq!(fresh.sample_us, 12_500);
        assert!(!fresh.duplicate_sample);
        assert!(fresh.dir[0] > 0.15, "expected +X yaw: {:?}", fresh.dir);

        // Same hardware sample_time again -> does NOT bump sample_seq or sample_us.
        let dup = poll_latest_at(16_000, Some((0x5678, 60_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 2);
        assert_eq!(dup.sample_seq, 2);
        assert_eq!(dup.sample_us, 12_500);

        // Transient blink (untracked flags) during mid-frame poll does NOT stomp valid snapshot.
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = Some(test_xr_stubs::MockLocate {
            result: xr::Result::SUCCESS,
            orientation: q_yaw10,
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
            flags: xr::SpaceLocationFlags::EMPTY,
            sample_time_ns: 50_000_000,
        });
        let blink_poll = poll_latest_at(20_000, Some((0x5678, 65_000_000)));
        assert!(blink_poll.sample_valid);
        assert_eq!(blink_poll.sample_seq, 2);

        // Contended STATE lock -> try_lock returns cached snapshot without blocking or calling xrLocateSpace.
        {
            let _held = lock_state();
            let contended = poll_latest_at(25_000, Some((0x5678, 70_000_000)));
            assert_eq!(contended.sample_seq, 2);
            assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 3);
        }

        // Teardown disables live polling cleanly.
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = None;
        on_session_destroying();
        assert!(!LIVE_POLL_READY.load(Ordering::Acquire));
        reset_all();
    }

    #[test]
    fn poll_latest_guards_sync_actions_backward_time_and_session_lost() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();
        test_xr_stubs::MOCK_LOCATE_CALLS.store(0, Ordering::Relaxed);

        {
            let mut st = lock_state();
            st.extension_enabled = true;
            st.instance_ready = true;
            st.system_supported = true;
            st.bound_any = true;
            st.gaze_space = 0x1234;
            st.pose_active = true;
            st.last_display_time = 50_000_000;
            st.last_display_time_us = 10_000;
            st.last_sample_time = 45_000_000;
            st.sample_seq = 5;
            st.valid_samples = 5;
            st.sample_us = 10_000;
            st.publish(true, false);
        }
        LIVE_POLL_READY.store(true, Ordering::Release);
        LAST_LOCATE_US.store(10_000, Ordering::Relaxed);

        let valid_flags = xr::SpaceLocationFlags::ORIENTATION_VALID
            | xr::SpaceLocationFlags::ORIENTATION_TRACKED
            | xr::SpaceLocationFlags::POSITION_VALID;
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = Some(test_xr_stubs::MockLocate {
            result: xr::Result::SUCCESS,
            orientation: xr::Quaternionf { x: 0.0, y: -0.05, z: 0.0, w: 0.9987492 },
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
            flags: valid_flags,
            sample_time_ns: 40_000_000,
        });

        // now_us < LAST_LOCATE_US still throttles (zero OpenXR calls, no backward overwrite).
        let back = poll_latest_at(9_500, Some((0x5678, 55_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 0);
        assert_eq!(back.sample_seq, 5);
        assert_eq!(LAST_LOCATE_US.load(Ordering::Relaxed), 10_000);

        // SYNCING_ACTIONS active -> skips xrLocateSpace without blocking.
        {
            let _sync = begin_sync_actions();
            let during_sync = poll_latest_at(15_000, Some((0x5678, 55_000_000)));
            assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 0);
            assert_eq!(during_sync.sample_seq, 5);
        }

        // Backward hardware sample_time (40M < 45M) is treated as duplicate and never rewinds last_sample_time.
        let older_hw = poll_latest_at(15_000, Some((0x5678, 55_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(older_hw.sample_seq, 5);
        assert_eq!(lock_state().last_sample_time, 45_000_000);

        // XR_ERROR_SESSION_LOST trips circuit-breaker cleanly (single call, no unchained retry, disables LIVE_POLL_READY).
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = Some(test_xr_stubs::MockLocate {
            result: xr::Result::ERROR_SESSION_LOST,
            orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
            flags: xr::SpaceLocationFlags::EMPTY,
            sample_time_ns: 0,
        });
        let _ = poll_latest_at(20_000, Some((0x5678, 60_000_000)));
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 2);
        assert!(!LIVE_POLL_READY.load(Ordering::Acquire));

        // Once LIVE_POLL_READY is false, poll_latest_if_newer returns None without touching xrLocateSpace.
        assert!(poll_latest_if_newer(5).is_none());
        assert_eq!(test_xr_stubs::MOCK_LOCATE_CALLS.load(Ordering::Relaxed), 2);

        // After shutdown(), PUBLISHED_SEQ resets to 0 so poll_latest_if_newer(0) stays None.
        shutdown();
        assert_eq!(PUBLISHED_SEQ.load(Ordering::Acquire), 0);
        assert!(poll_latest_if_newer(0).is_none());

        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = None;
        reset_all();
    }

    #[test]
    fn duplicate_older_hw_sample_never_rewinds_published_ray_and_time_invalid_uses_fallback() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_all();
        test_xr_stubs::MOCK_LOCATE_CALLS.store(0, Ordering::Relaxed);

        let yaw12 = 12.0_f32.to_radians();
        let newer_dir = [yaw12.sin(), 0.0, -yaw12.cos()];
        let valid_flags = xr::SpaceLocationFlags::ORIENTATION_VALID
            | xr::SpaceLocationFlags::ORIENTATION_TRACKED
            | xr::SpaceLocationFlags::POSITION_VALID;
        {
            let mut st = lock_state();
            st.extension_enabled = true;
            st.instance_ready = true;
            st.system_supported = true;
            st.bound_any = true;
            st.gaze_space = 0x1234;
            st.gaze_action = 0x2345;
            st.pose_active = true;
            st.last_display_time = 50_000_000;
            st.last_sample_time = 48_000_000;
            st.sample_seq = 9;
            st.valid_samples = 9;
            st.sample_us = 10_000;
            st.origin = [0.02, 0.0, 0.0];
            st.dir = newer_dir;
            st.publish(true, false);
        }
        // Duplicate / older hardware timestamp (45M < 48M) via locate_gaze_locked sets duplicate_sample=true;
        // verify published ray is NOT rewound to the older straight-ahead pose.
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = Some(test_xr_stubs::MockLocate {
            result: xr::Result::SUCCESS,
            orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
            position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
            flags: valid_flags,
            sample_time_ns: 45_000_000,
        });
        {
            let mut st = lock_state();
            let (origin, dir, hw_ns, dup) = locate_gaze_locked(&mut st, 0x5678, 55_000_000).unwrap();
            assert!(dup);
            apply_xr_sample_locked(&mut st, 15_000, origin, dir, hw_ns, dup);
            st.publish(true, dup);
        }
        let s = snapshot();
        assert_eq!(s.dir, newer_dir);
        assert_eq!(s.origin, [0.02, 0.0, 0.0]);
        assert_eq!(s.sample_seq, 9);

        // Verify ERROR_TIME_INVALID falls back to st.last_display_time, and if that returns an unsupported-chain
        // error, the unchained retry ALSO uses st.last_display_time (never the rejected extrapolated locate_time).
        test_xr_stubs::MOCK_LOCATE_CALLS.store(0, Ordering::Relaxed);
        test_xr_stubs::MOCK_LOCATE_TIMES.lock().unwrap().clear();
        {
            let mut seq = test_xr_stubs::MOCK_LOCATE_SEQ.lock().unwrap();
            seq.clear();
            seq.push_back(test_xr_stubs::MockLocate {
                result: xr::Result::ERROR_TIME_INVALID,
                orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
                position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
                flags: xr::SpaceLocationFlags::EMPTY,
                sample_time_ns: 0,
            });
            seq.push_back(test_xr_stubs::MockLocate {
                result: xr::Result::ERROR_VALIDATION_FAILURE,
                orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
                position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
                flags: xr::SpaceLocationFlags::EMPTY,
                sample_time_ns: 0,
            });
            seq.push_back(test_xr_stubs::MockLocate {
                result: xr::Result::SUCCESS,
                orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
                position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
                flags: valid_flags,
                sample_time_ns: 0,
            });
        }
        {
            let mut st = lock_state();
            assert!(locate_gaze_locked(&mut st, 0x5678, 60_000_000).is_some());
            assert!(st.sample_time_unsupported);
            assert_eq!(
                *test_xr_stubs::MOCK_LOCATE_TIMES.lock().unwrap(),
                vec![(60_000_000, true), (50_000_000, true), (50_000_000, false)]
            );
        }

        test_xr_stubs::MOCK_LOCATE_SEQ.lock().unwrap().clear();
        test_xr_stubs::MOCK_LOCATE_TIMES.lock().unwrap().clear();
        *test_xr_stubs::MOCK_LOCATE.lock().unwrap() = None;
        reset_all();
    }
}
