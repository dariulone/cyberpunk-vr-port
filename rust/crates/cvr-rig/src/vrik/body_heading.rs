//! The body's heading at the native movement adapter (formerly src/Hooks/BodyHeading.cpp): each motion request is
//! fed the follower's step (PhysicalMoveController::GetDeltaTransform, upstream of the transform write -- the
//! camera-input fields and the provider's velocity getter stay intact), and only a matching, actually accepted
//! request commits the independent view reference (the adapter's apply). Outside on-foot VRIK the native heading is
//! the fallback.
//!
//! The exports stay in src/Hooks/BodyHeading.cpp with its registration; the C++ API (Hooks/BodyHeading.hpp)
//! forwards here (src/Hooks/RoomscaleRust.cpp).
use super::body_yaw_follow::cvr_body_yaw_follow_step;
use super::env::log;
use super::roomscale_move::{
    cvr_roomscale_is_player_movement, cvr_roomscale_is_player_provider, cvr_roomscale_physical_body_heading_owned,
    cvr_roomscale_player_identity, PHYSICAL_ADAPTER_VTABLE,
};
use core::cell::Cell;
use core::ffi::c_void;
use cvr_body::cmath::{atan2, cos, sin};
use cvr_body::native_heading::NativeBodyHeading;
use cvr_engine::code::{expect, read, Pattern};
use cvr_engine::hooks::{install_chain, Detour};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

extern "C" {
    static mut CyberpunkVR_BodyHeadingHooksReady: i32;
    static mut CyberpunkVR_BodyHeadingCommits: u64;
    static mut CyberpunkVR_BodyHeadingRequests: u64;
    static mut CyberpunkVR_BodyTrackingYawRad: f32;
    static CyberpunkVR_DebugBodyHeadingSkip: i32;
    static mut CyberpunkVR_BodyYawRealignRad: f32;
    static mut CyberpunkVR_DebugBodyFollowOffsetDeg: f32;
    static g_lookStickX: AtomicU32;
    fn cvr_cpp_xr_tracking_origin_serial() -> u64;
}

const APPLY: usize = 0x2111820;
const APPLY_BYTES: &str = "48 8B C4 48 89 58 08 48 89 70 10 48 89 78 18 55 48 8D";
const MOTION: usize = 0x2113790;
const MOTION_BYTES: &str = "40 53 48 83 EC 30 0F 28 05 D3 DB 8E 02 49 8B D8 0F 11 02 F3 0F 10 89 A4 00 00 00";

type ApplyFn = unsafe extern "system" fn(*mut c_void, *const f32, *const f32, u8) -> bool;
type MotionFn = unsafe extern "system" fn(*mut c_void, *mut f32, *mut f32);
static mut ORIG_APPLY: *mut c_void = core::ptr::null_mut();
static mut ORIG_MOTION: *mut c_void = core::ptr::null_mut();
static BASE: AtomicUsize = AtomicUsize::new(0);
static HEADING: Mutex<NativeBodyHeading> = Mutex::new(unsafe { core::mem::zeroed() });
/// Consecutive accepted on-foot `cvr_body_heading_apply` commits since last reset (prevents PatchCamera from
/// clearing `RESUME_VIEW`/`taken` before `apply` has stably committed).
static COMMITTED_TICKS: AtomicU32 = AtomicU32::new(0);
/// Steady QPC microsecond timestamp until which residual engine alignment turns on post-exit frames are suppressed
/// so `h.view` stays locked to `RESUME_VIEW` throughout the exit-to-locomotion blend.
static RESUME_SETTLE_UNTIL_US: AtomicU64 = AtomicU64::new(0);

pub fn cvr_body_heading_committed_stable() -> bool {
    COMMITTED_TICKS.load(Ordering::Relaxed) >= 3
}

fn heading() -> std::sync::MutexGuard<'static, NativeBodyHeading> {
    HEADING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The body's turn away from the view (body - view: how far the head-led body turned with the player's own head) as
/// last read on foot, with the player and the tracking origin it was read for. It outlives the heading's reset: a
/// camera the game takes over next (a scene, an interaction) starts from the body's yaw, the head's own yaw is in
/// the view already, so that camera's base leaves this turn out.
static LAST_OFFSET: Mutex<Option<(usize, u64, f32)>> = Mutex::new(None);

/// The body's turn away from the view as last read on foot, for this player and tracking origin (None for another
/// player or after the runtime recentred).
pub fn last_body_offset(owner: usize, origin: u64) -> Option<f32> {
    match *LAST_OFFSET.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((o, g, offset)) if owner != 0 && o == owner && g == origin => Some(offset),
        _ => None,
    }
}

/// The turn a camera the game took left out of its base (PatchCamera's), held until the heading is back: the heading
/// starts again from it, its view the body's yaw less that turn -- where the scene's base left the view. Started from
/// the body's yaw alone, the view turned by the head's own yaw at the scene's end (a player turned round in the room
/// saw the world spin past behind V, 2026-11-30).
static RESUME: Mutex<Option<(usize, u64, f32)>> = Mutex::new(None);
/// The exact world base yaw last rendered while the game/scene/vehicle drove the camera (PatchCamera / LocateCamera),
/// held until on-foot body heading takes back over. Resuming `h.view` from this yaw guarantees 0.00 deg camera jump
/// even when the cutscene rotated the camera away from V's body, comfort-filtered it, or the player turned their head.
static RESUME_VIEW: Mutex<Option<(usize, u64, f32)>> = Mutex::new(None);

/// Held (Some) while the game's camera has the turn left out (a scene, a vehicle's seat), cleared (None) once the
/// heading is back.
pub fn hold_resume(resume: Option<(usize, u64, f32)>) {
    *RESUME.lock().unwrap_or_else(|e| e.into_inner()) = resume;
}
/// The turn a camera the game took leaves out of the view's base, while held (the scene and up to the heading's return).
pub fn resume_offset(owner: usize, origin: u64) -> Option<f32> {
    match *RESUME.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((o, g, offset)) if owner != 0 && o == owner && g == origin => Some(offset),
        _ => None,
    }
}
/// Held (Some) with the exact rendered camera base yaw during cutscenes/workspots/vehicles, cleared once on-foot
/// heading has resumed.
pub fn hold_resume_view(resume: Option<(usize, u64, f32)>) {
    *RESUME_VIEW.lock().unwrap_or_else(|e| e.into_inner()) = match resume {
        Some((o, g, yaw)) if o != 0 && yaw.is_finite() => Some((o, g, yaw)),
        _ => None,
    };
}
/// The exact rendered camera base yaw held across a cutscene/workspot/vehicle exit for this player and tracking origin.
pub fn resume_view_yaw(owner: usize, origin: u64) -> Option<f32> {
    match *RESUME_VIEW.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((o, g, yaw)) if owner != 0 && o == owner && g == origin && yaw.is_finite() => Some(yaw),
        _ => None,
    }
}
/// Clears the last on-foot offset (abnormal vehicle dismount edge: prevents stale crash tumble offsets from leaking).
pub fn clear_last_offset() {
    *LAST_OFFSET.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
/// Set while off a vehicle that was left without an exit state (a crash or fall): the held view is the tumbling
/// vehicle's, so the heading must not resume from it.
static ABNORMAL_DISMOUNT: AtomicBool = AtomicBool::new(false);
pub fn set_abnormal_dismount(abnormal: bool) {
    ABNORMAL_DISMOUNT.store(abnormal, Ordering::Relaxed);
}
/// The live head yaw relative to the recenter base, for this tracking origin.
unsafe fn head_yaw_for(origin: u64) -> Option<f32> {
    let mut hp = super::camera_link::HeadPose::default();
    if !super::xr_calls::acquire_frame_head(&mut hp) || !hp.valid || hp.origin_serial != origin {
        return None;
    }
    let [x, y, z, w] = hp.ori;
    cvr_body::roomscale::head_yaw(x, y, z, w)
}
/// Active room-turn offset for scene cameras: held resume offset if latched, otherwise last on-foot body offset.
pub fn active_taken_offset(owner: usize, origin: u64) -> f32 {
    resume_offset(owner, origin).or_else(|| last_body_offset(owner, origin)).unwrap_or(0.0)
}

#[derive(Clone, Copy, Default)]
struct PendingTurn {
    adapter: usize,
    owner: usize,
    origin: u64,
    native_turn: f32,
    rotation: [f32; 4],
    valid: bool,
}
thread_local! {
    static PENDING: Cell<PendingTurn> = const { Cell::new(PendingTurn { adapter: 0, owner: 0, origin: 0, native_turn: 0.0, rotation: [0.0; 4], valid: false }) };
}

fn player_adapter(adapter: usize) -> bool {
    let Some(state) = read::<usize>(adapter + 0x18) else { return false };
    cvr_roomscale_is_player_movement(state as *const c_void)
        && read::<usize>(state + 0x160) == Some(adapter)
        && read::<usize>(state + 0xA8).is_some_and(|p| cvr_roomscale_is_player_provider(p as *const c_void))
}
fn yaw_of(q: &[f32; 4]) -> Option<f32> {
    let n = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !n.is_finite() || n < 0.5 || n > 1.5 {
        return None;
    }
    Some(atan2(2.0 * (q[3] * q[2] + q[0] * q[1]), 1.0 - 2.0 * (q[1] * q[1] + q[2] * q[2])))
}

/// The provider's motion request (vtable+20): the follower's step turned into the requested rotation, the request
/// noted for the commit.
#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_motion(provider: *mut c_void, position: *mut f32, rotation: *mut f32) {
    let original: MotionFn = core::mem::transmute(ORIG_MOTION);
    original(provider, position, rotation);
    PENDING.with(|p| p.set(PendingTurn::default()));
    if CyberpunkVR_BodyHeadingHooksReady == 0 || !cvr_roomscale_is_player_provider(provider) || !cvr_roomscale_physical_body_heading_owned() {
        return;
    }
    let Some(state) = read::<usize>(provider as usize + 0x10) else { return };
    let Some(adapter) = read::<usize>(state + 0x160) else { return };
    if adapter == 0 || read::<usize>(adapter) != Some(BASE.load(Ordering::Relaxed) + PHYSICAL_ADAPTER_VTABLE) || !player_adapter(adapter) {
        return;
    }
    let owner = cvr_roomscale_player_identity();
    let origin = cvr_cpp_xr_tracking_origin_serial();
    let Some(before) = read::<[f32; 4]>(adapter + 0x30).and_then(|q| yaw_of(&q)) else { return };
    let r = [*rotation, *rotation.add(1), *rotation.add(2), *rotation.add(3)];
    let Some(native_turn) = yaw_of(&r) else { return };
    let mut resumed_from_view = false;
    let abnormal = ABNORMAL_DISMOUNT.load(Ordering::Relaxed);
    let abnormal_head = if abnormal { head_yaw_for(origin) } else { None };
    let offset = {
        let mut h = heading();
        let fresh = !h.matches(owner, origin);
        h.observe(owner, origin, before);
        if fresh {
            if abnormal {
                // After a crash the body faces where the player's head does, not where the vehicle tumbled.
                if let Some(head) = abnormal_head {
                    h.resume_view(before - head);
                } else if let Some(taken) = resume_offset(owner, origin) {
                    h.resume_view(before - taken);
                }
            } else if let Some(view_yaw) = resume_view_yaw(owner, origin) {
                h.resume_view(view_yaw);
                resumed_from_view = true;
            } else if let Some(taken) = resume_offset(owner, origin) {
                h.resume_view(before - taken);
            }
        }
        h.offset()
    };
    let now = super::roomscale_move::now_us();
    if resumed_from_view {
        RESUME_SETTLE_UNTIL_US.store(now.saturating_add(300_000), Ordering::Relaxed);
    }
    let settling = resumed_from_view || now < RESUME_SETTLE_UNTIL_US.load(Ordering::Relaxed);
    let step = if CyberpunkVR_DebugBodyHeadingSkip != 0 { 0.0 } else { cvr_body_yaw_follow_step(offset) };
    let (s, c) = (sin(step * 0.5), cos(step * 0.5));
    let delta = [c * r[0] - s * r[1], c * r[1] + s * r[0], c * r[2] + s * r[3], c * r[3] - s * r[2]];
    if step != 0.0 {
        core::ptr::copy_nonoverlapping(delta.as_ptr(), rotation, 4);
    } else if settling && native_turn.abs() > 0.015 {
        // Suppress oscillating engine exit-alignment turns (e.g. +-20 deg/frame for ~170 ms after vehicle exit)
        // when the user is not turning with the stick, so V's torso/arms never thrash at VRIK reactivation.
        let stick_x = f32::from_bits(g_lookStickX.load(Ordering::Relaxed)).abs();
        if stick_x < 0.15 {
            let identity = [0.0f32, 0.0, 0.0, 1.0];
            core::ptr::copy_nonoverlapping(identity.as_ptr(), rotation, 4);
        }
    }
    let rotation_now = [*rotation, *rotation.add(1), *rotation.add(2), *rotation.add(3)];
    // Across the post-exit settle window (~0.30 s after resuming from a cutscene/vehicle/workspot), suppress
    // residual engine exit-alignment turns in `r` so the camera base stays locked to the exact last scene yaw.
    let commit_turn = if settling { 0.0 } else { native_turn };
    PENDING.with(|p| p.set(PendingTurn { adapter, owner, origin, native_turn: commit_turn, rotation: rotation_now, valid: true }));
    CyberpunkVR_BodyHeadingRequests += 1;
}

/// The adapter's apply: never alters a native request or its destination; a matching, accepted request commits.
#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_apply(adapter: *mut c_void, position: *const f32, rotation: *const f32, flag: u8) -> bool {
    let original: ApplyFn = core::mem::transmute(ORIG_APPLY);
    let pending = PENDING.with(|p| p.get());
    let bits = |v: &[f32; 4]| v.map(f32::to_bits);
    let matching = pending.valid
        && pending.adapter == adapter as usize
        && pending.owner == cvr_roomscale_player_identity()
        && bits(&pending.rotation) == bits(&[*rotation, *rotation.add(1), *rotation.add(2), *rotation.add(3)]);
    if matching {
        PENDING.with(|p| {
            let mut v = p.get();
            v.valid = false;
            p.set(v);
        });
    }
    let applied = original(adapter, position, rotation, flag);
    if matching && applied {
        if let Some(after) = read::<[f32; 4]>(adapter as usize + 0x30).and_then(|q| yaw_of(&q)) {
            let mut h = heading();
            if h.matches(pending.owner, pending.origin) {
                h.commit(after, pending.native_turn);
                COMMITTED_TICKS.fetch_add(1, Ordering::Relaxed);
                CyberpunkVR_BodyTrackingYawRad = h.view();
                CyberpunkVR_BodyYawRealignRad = h.offset();
                CyberpunkVR_DebugBodyFollowOffsetDeg = h.offset() * 57.295_779_5;
                CyberpunkVR_BodyHeadingCommits += 1;
            }
        }
    }
    applied
}

/// The image base and the two originals: the install's, or the tests' fakes.
#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_bind(base: usize, apply: *mut c_void, motion: *mut c_void) {
    BASE.store(base, Ordering::Relaxed);
    ORIG_APPLY = apply;
    ORIG_MOTION = motion;
}

/// Installed from src/Hooks/BodyHeading.cpp's registration (Boot, 79).
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_body_heading_install() -> bool {
    let base = cvr_engine::code::image_base();
    BASE.store(base, Ordering::Relaxed);
    let site = |rva: usize, bytes: &str| Pattern::parse(bytes).is_some_and(|p| expect(base + rva, &p));
    if base == 0 || !site(APPLY, APPLY_BYTES) || !site(MOTION, MOTION_BYTES) {
        log("BodyHeading: native ABI mismatch; hooks not installed.\n");
        return false;
    }
    let detours = [
        Detour {
            name: "AdapterApply",
            target: APPLY,
            absolute: false,
            detour: cvr_body_heading_apply as *const c_void,
            original: core::ptr::addr_of_mut!(ORIG_APPLY),
            expect: Some(APPLY_BYTES),
        },
        Detour {
            name: "ProviderMotion",
            target: MOTION,
            absolute: false,
            detour: cvr_body_heading_motion as *const c_void,
            original: core::ptr::addr_of_mut!(ORIG_MOTION),
            expect: Some(MOTION_BYTES),
        },
    ];
    if install_chain("body-heading", &detours).is_err() {
        return false;
    }
    CyberpunkVR_BodyHeadingHooksReady = 1;
    log("BodyHeading: native body motion source and commit observer installed (2.31).\n");
    true
}

// ---- the API (Hooks/BodyHeading.hpp)

#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_ready() -> bool {
    CyberpunkVR_BodyHeadingHooksReady != 0
}
#[no_mangle]
pub unsafe extern "C" fn cvr_body_centre_yaw(fallback: f32) -> f32 {
    if !cvr_roomscale_physical_body_heading_owned() {
        return fallback;
    }
    let owner = cvr_roomscale_player_identity();
    let h = heading();
    if h.owned_by(owner) {
        h.centre_yaw()
    } else {
        fallback
    }
}
#[no_mangle]
pub unsafe extern "C" fn cvr_body_tracking_yaw(fallback: f32) -> f32 {
    let mut yaw = 0.0f32;
    if cvr_body_read_tracking_yaw(&mut yaw) {
        yaw
    } else {
        // Keep BODY_FRAME, LocateCamera, ladder placement, and vehicle hands aligned with PatchCamera whenever
        // PatchCamera has subtracted `taken` (ladders, vehicles, cutscenes, workspots) after a room turn.
        let owner = cvr_roomscale_player_identity();
        let origin = cvr_cpp_xr_tracking_origin_serial();
        if let Some(view_yaw) = resume_view_yaw(owner, origin) {
            view_yaw
        } else {
            fallback - resume_offset(owner, origin).unwrap_or(0.0)
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn cvr_body_read_tracking_yaw(yaw: *mut f32) -> bool {
    if yaw.is_null() {
        return false;
    }
    if !cvr_roomscale_physical_body_heading_owned() {
        cvr_body_heading_reset();
        return false;
    }
    let owner = cvr_roomscale_player_identity();
    let origin = cvr_cpp_xr_tracking_origin_serial();
    let h = heading();
    if !h.matches(owner, origin) {
        return false;
    }
    *yaw = h.view();
    *LAST_OFFSET.lock().unwrap_or_else(|e| e.into_inner()) = Some((owner, origin, h.offset()));
    true
}
#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_offset() -> f32 {
    if !cvr_roomscale_physical_body_heading_owned() {
        return 0.0;
    }
    let owner = cvr_roomscale_player_identity();
    let origin = cvr_cpp_xr_tracking_origin_serial();
    let h = heading();
    if h.matches(owner, origin) {
        h.offset()
    } else {
        0.0
    }
}
#[no_mangle]
pub unsafe extern "C" fn cvr_body_heading_reset() {
    heading().reset();
    COMMITTED_TICKS.store(0, Ordering::Relaxed);
    RESUME_SETTLE_UNTIL_US.store(0, Ordering::Relaxed);
    CyberpunkVR_BodyTrackingYawRad = 0.0;
    CyberpunkVR_BodyYawRealignRad = 0.0;
    CyberpunkVR_DebugBodyFollowOffsetDeg = 0.0;
}
