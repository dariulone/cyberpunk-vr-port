//! The tracking reference the native turns move (formerly include/Runtimes/NativeBodyHeading.hpp). The locomotion
//! adapter owns the persistent body quaternion; this only consumes native turns, never a requested body turn.
use crate::cmath::remainder;

/// Same field order as the C++ class.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NativeBodyHeading {
    owner: usize,
    origin: u64,
    view: f32,
    body: f32,
    centre_yaw: f32,
    valid: bool,
}

pub fn wrap(yaw: f32) -> f32 {
    remainder(yaw, 6.28318530718)
}

impl NativeBodyHeading {
    pub fn reset(&mut self) {
        *self = NativeBodyHeading::default();
    }
    pub fn matches(&self, owner: usize, origin: u64) -> bool {
        self.valid && owner != 0 && owner == self.owner && origin == self.origin
    }
    pub fn owned_by(&self, owner: usize) -> bool {
        self.valid && owner != 0 && owner == self.owner
    }
    pub fn observe(&mut self, owner: usize, origin: u64, body_yaw: f32) -> bool {
        if owner == 0 || !body_yaw.is_finite() {
            return false;
        }
        if !self.matches(owner, origin) {
            if !self.valid || owner != self.owner {
                self.centre_yaw = wrap(body_yaw);
            }
            self.owner = owner;
            self.origin = origin;
            self.view = wrap(body_yaw);
            self.valid = true;
        }
        // A climb or another controller can turn the body: a body turn, never view input.
        self.body = wrap(body_yaw);
        true
    }
    /// The view put where a camera the game drove left it (a scene's base), the body kept: the head's own yaw, in the
    /// HMD's orientation all along, stays out of it.
    pub fn resume_view(&mut self, view: f32) {
        if self.valid && view.is_finite() {
            self.view = wrap(view);
        }
    }
    pub fn commit(&mut self, body_yaw: f32, native_turn: f32) {
        if !self.valid || !body_yaw.is_finite() || !native_turn.is_finite() {
            return;
        }
        self.view = wrap(self.view + native_turn);
        self.body = wrap(body_yaw);
    }
    pub fn view(&self) -> f32 {
        self.view
    }
    pub fn body(&self) -> f32 {
        self.body
    }
    pub fn centre_yaw(&self) -> f32 {
        self.centre_yaw
    }
    pub fn offset(&self) -> f32 {
        wrap(self.body - self.view)
    }
}

/// Minimum magnitude of a latched room turn before it can be treated as a stale crash/ragdoll offset (45 deg):
/// a neutral body (`taken ≈ 0`, e.g. `body_rotation_mode == Off` or standing straight) must never be replaced by a
/// sideways head glance when mounting a vehicle or starting a scene.
pub const TAKEN_CRASH_MIN_OFFSET: f32 = 0.785;
/// How far a large latched room turn may disagree with the live head yaw before it is rejected as stale (90 deg).
pub const TAKEN_HEAD_TOLERANCE: f32 = core::f32::consts::FRAC_PI_2;

/// The room turn to latch when the game takes the camera: keeps the on-foot body offset unless it is both large
/// (`> 45 deg`) and contradicts the live head yaw by more than `90 deg` (e.g. a bike crash/ragdoll left the body spun
/// backwards while the player faces forward). Preserves neutral-body sideways glances (`taken ≈ 0`) and real room turns.
pub fn plausible_taken(taken: f32, head_yaw: Option<f32>) -> f32 {
    let taken = if taken.is_finite() { wrap(taken) } else { 0.0 };
    match head_yaw.filter(|h| h.is_finite()) {
        Some(h) if taken.abs() > TAKEN_CRASH_MIN_OFFSET && wrap(taken - h).abs() > TAKEN_HEAD_TOLERANCE => wrap(h),
        _ => taken,
    }
}

/// A seat lost for this long is a dismount, not a flicker of the mount flag.
pub const DISMOUNT_DEBOUNCE_S: f32 = 0.15;
/// An exit state (vehicle state 4 or 7) this recent makes a dismount a normal exit.
pub const EXIT_STATE_RECENT_S: f32 = 0.5;
/// After a dismount the held room turn is released this long after leaving, even before the heading commits.
pub const DISMOUNT_RELEASE_S: f32 = 0.5;
/// The release timeout and the abnormal mark lapse this long after leaving (long enough to span crash ragdoll +
/// stand-up animation, while ensuring a much later scene's exit never inherits them).
pub const DISMOUNT_EXPIRE_S: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MountStep {
    /// The seat was taken (debounced false -> true).
    pub mounted: bool,
    /// The seat was left (debounced true -> false): Some(true) without an exit state (a crash or fall).
    pub dismounted: Option<bool>,
}

/// Debounced vehicle mount and dismount edges, with whether the dismount went through the exit states.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MountEdges {
    mounted: bool,
    off_since: Option<f64>,
    exit_state_at: Option<f64>,
    abnormal: bool,
    release_from: Option<f64>,
}

impl MountEdges {
    pub fn step(&mut self, in_vehicle: bool, exit_state: bool, now_s: f64) -> MountStep {
        let mut out = MountStep::default();
        if exit_state {
            self.exit_state_at = Some(now_s);
        }
        if in_vehicle {
            self.off_since = None;
            self.abnormal = false;
            if !self.mounted {
                self.mounted = true;
                self.release_from = None;
                out.mounted = true;
            }
            return out;
        }
        if !self.mounted {
            if self.release_from.is_some_and(|t| now_s - t >= DISMOUNT_EXPIRE_S as f64) {
                self.released();
            }
            return out;
        }
        let since = match self.off_since {
            Some(t) => t,
            None => {
                self.off_since = Some(now_s);
                self.abnormal = !self.exit_recent(now_s);
                now_s
            }
        };
        if exit_state {
            self.abnormal = false;
        }
        if now_s - since >= DISMOUNT_DEBOUNCE_S as f64 {
            self.mounted = false;
            self.off_since = None;
            self.release_from = Some(since);
            out.dismounted = Some(self.abnormal);
        }
        out
    }
    fn exit_recent(&self, now_s: f64) -> bool {
        self.exit_state_at.is_some_and(|t| now_s - t <= EXIT_STATE_RECENT_S as f64)
    }
    /// Off the seat without an exit state, until the held turn is released or the seat is taken again.
    pub fn abnormal_pending(&self) -> bool {
        self.abnormal
    }
    /// The post-dismount release timeout has run out (until `released`).
    pub fn release_due(&self, now_s: f64) -> bool {
        self.release_from.is_some_and(|t| now_s - t >= DISMOUNT_RELEASE_S as f64)
    }
    /// The held turn was released: the timeout and the abnormal mark are spent.
    pub fn released(&mut self) {
        self.release_from = None;
        self.abnormal = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PI: f32 = core::f32::consts::PI;

    #[test]
    fn plausible_taken_rejects_crash_offset_and_preserves_glances_and_room_turns() {
        // A crash left the body turned round (~180 deg) while the head looks ahead: the head yaw wins.
        assert!((plausible_taken(PI, Some(0.1)) - 0.1).abs() < 1e-6);
        // Neutral body (e.g. body_rotation_mode == Off or standing straight) glancing 60-110 deg sideways to mount:
        // must keep taken == 0 instead of rotating the seat sideways!
        assert_eq!(plausible_taken(0.0, Some(60f32.to_radians())), 0.0);
        assert_eq!(plausible_taken(0.0, Some(-110f32.to_radians())), 0.0);
        assert_eq!(plausible_taken(20f32.to_radians(), Some(80f32.to_radians())), 20f32.to_radians());
        // A player physically facing backwards in the room keeps a large turn.
        assert_eq!(plausible_taken(2.9, Some(2.8)), 2.9);
        // Agreement across the +-pi seam is not a disagreement.
        let (a, b) = (179f32.to_radians(), (-179f32).to_radians());
        assert_eq!(plausible_taken(a, Some(b)), a);
        // No head yaw: the latched value stands; a non-finite taken falls back to 0.
        assert_eq!(plausible_taken(1.2, None), 1.2);
        assert_eq!(plausible_taken(f32::NAN, Some(1.5)), 0.0);
        assert_eq!(plausible_taken(1.0, Some(1.0 + TAKEN_HEAD_TOLERANCE * 0.9)), 1.0);
    }

    #[test]
    fn mount_edges_classify_abnormal_and_normal_dismounts() {
        let mut m = MountEdges::default();
        assert!(m.step(true, true, 0.0).mounted, "first seat is a mount edge (entering transition)");
        assert!(!m.step(true, false, 1.0).mounted);
        // Crash: the seat is lost with no exit state.
        assert_eq!(m.step(false, false, 2.0), MountStep::default());
        assert!(m.abnormal_pending());
        assert_eq!(m.step(false, false, 2.2).dismounted, Some(true));
        assert!(m.abnormal_pending());
        // Normal exit: the exit state precedes the drop.
        assert!(m.step(true, false, 3.0).mounted);
        assert!(!m.abnormal_pending());
        m.step(true, true, 4.0);
        m.step(false, true, 4.1);
        assert!(!m.abnormal_pending());
        assert_eq!(m.step(false, false, 4.3).dismounted, Some(false));
        // The exit state arriving just after the drop still makes it normal.
        m.step(true, false, 6.0);
        m.step(false, false, 7.0);
        m.step(false, true, 7.05);
        assert_eq!(m.step(false, false, 7.2).dismounted, Some(false));
    }

    #[test]
    fn mount_edges_ignore_flicker() {
        let mut m = MountEdges::default();
        m.step(true, false, 0.0);
        assert_eq!(m.step(false, false, 1.0), MountStep::default());
        let back = m.step(true, false, 1.05);
        assert!(!back.mounted && back.dismounted.is_none(), "a short drop is neither edge");
        assert!(!m.abnormal_pending());
        assert_eq!(m.step(false, false, 1.1), MountStep::default());
    }

    #[test]
    fn release_timeout_fires_once_and_resets_on_mount() {
        let mut m = MountEdges::default();
        m.step(true, false, 0.0);
        m.step(false, false, 1.0);
        m.step(false, false, 1.2);
        assert!(!m.release_due(1.4));
        assert!(m.release_due(1.5));
        m.released();
        assert!(!m.release_due(9.0) && !m.abnormal_pending());
        // Unreleased, survives a multi-second ragdoll (~5 s) and lapses after DISMOUNT_EXPIRE_S (8 s).
        m.step(true, false, 9.5);
        m.step(false, false, 9.6);
        m.step(false, false, 9.8);
        assert!(m.release_due(10.2) && m.abnormal_pending());
        m.step(false, false, 14.5);
        assert!(m.abnormal_pending(), "still pending during long crash ragdoll");
        m.step(false, false, 17.7);
        assert!(!m.release_due(17.7) && !m.abnormal_pending());
        // A mount before the timeout cancels it.
        m.step(true, false, 20.0);
        m.step(false, false, 21.0);
        m.step(false, false, 21.2);
        m.step(true, false, 21.3);
        assert!(!m.release_due(30.0));
    }
}
