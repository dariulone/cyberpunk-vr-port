//! A dead body moved by the blade that is in it: the parts round the wound are drawn to where the hand wants it, with the
//! strength of an arm. The rest of the body hangs from them by its own joints, so a trunk rises a little and the legs drag.

use crate::bp_blade_math::{clamp_len3, dot3, len3, vadd, vmul, vsub, Vec3};

/// Closer than this to where the hand wants it, the body is left alone (m, sine of the angle).
pub const SLACK: f32 = 0.02;
pub const SLACK_LEAN: f32 = 0.08;
/// How fast it is drawn there, per metre away (1/s), and at the most (m/s).
const FOLLOWS: f32 = 8.0;
const FASTEST: f32 = 2.0;
/// The strength of an arm across the blade (N), and what a second one adds.
const ARM: f32 = 420.0;
const BOTH: f32 = 1.55;
/// Along the blade, what the flesh holds: a blade just in, and more per metre of it (N).
const FLESH: f32 = 90.0;
const FLESH_DEEP: f32 = 600.0;
/// Parts this far from the wound are left to the joints (m).
const ROUND: f32 = 0.75;
/// The same for a blade that leans (1/s, rad/s, rad/s^2).
const TURNS: f32 = 6.0;
const FASTEST_TURN: f32 = 2.5;
const TWISTS: f32 = 22.0;

/// How much of what the wound does a part this far from it does too.
pub fn share(far: f32) -> f32 {
    let u = (1.0 - far.max(0.0) / ROUND).max(0.0);
    u * u * (3.0 - 2.0 * u)
}

#[derive(Clone, Copy, Debug)]
pub struct Tow {
    /// `PenetrationTelemetry`'s.
    pub strain: Vec3,
    pub lean: Vec3,
    /// The blade's, and how deep it is.
    pub axis: Vec3,
    pub depth: f32,
    pub both_hands: bool,
}

impl Tow {
    /// Whether the hand asks anything of the body.
    pub fn pulls(&self) -> bool {
        len3(self.strain) > SLACK || len3(self.lean) > SLACK_LEAN
    }

    /// Its velocities after `dt` seconds: `mass` kg drawn, going at `lin`, turning at `ang`.
    pub fn step(&self, mass: f32, lin: Vec3, ang: Vec3, dt: f32) -> (Vec3, Vec3) {
        let arms = if self.both_hands { BOTH } else { 1.0 };
        let (far, lean) = (len3(self.strain), len3(self.lean));
        let mut out = (lin, ang);
        if far > SLACK {
            let want = clamp_len3(vmul(self.strain, FOLLOWS * (far - SLACK) / far), FASTEST);
            let change = vsub(want, lin);
            let along = dot3(change, self.axis);
            let across = clamp_len3(vsub(change, vmul(self.axis, along)), ARM * arms * dt / mass.max(0.5));
            let most = (FLESH + FLESH_DEEP * self.depth.max(0.0)) * dt / mass.max(0.5);
            out.0 = vadd(lin, vadd(across, vmul(self.axis, along.clamp(-most, most))));
        }
        if lean > SLACK_LEAN {
            let want = clamp_len3(vmul(self.lean, TURNS), FASTEST_TURN);
            let about = vsub(ang, vmul(self.axis, dot3(ang, self.axis)));
            out.1 = vadd(ang, clamp_len3(vsub(want, about), TWISTS * arms * dt));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bp_blade_math::{len3, vadd, vmul};

    const UP: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    const DOWN: Vec3 = Vec3::new(0.0, 0.0, -1.0);
    const DT: f32 = 1.0 / 60.0;

    /// `kg` on the ground, the hand `far` m from where the wound is, for a second: how far it went, how fast it goes.
    fn drawn(kg: f32, far: Vec3, axis: Vec3, both_hands: bool) -> (Vec3, f32) {
        drawn_by(0.40, kg, far, axis, both_hands)
    }
    fn drawn_by(depth: f32, kg: f32, far: Vec3, axis: Vec3, both_hands: bool) -> (Vec3, f32) {
        let (mut at, mut vel) = (Vec3::ZERO, Vec3::ZERO);
        let mut fastest = 0.0f32;
        for _ in 0..60 {
            let t = Tow { strain: crate::bp_blade_math::vsub(far, at), lean: Vec3::ZERO, axis, depth, both_hands };
            vel = vadd(vel, vmul(DOWN, 9.81 * DT));
            vel = t.step(kg, vel, Vec3::ZERO, DT).0;
            at = vadd(at, vmul(vel, DT));
            if at.z < 0.0 {
                (at.z, vel.z) = (0.0, 0.0);
            }
            fastest = fastest.max(len3(vel));
        }
        (at, fastest)
    }

    #[test]
    fn a_blade_through_a_body_lifts_what_an_arm_can() {
        let far = vmul(UP, 0.25);
        let level = Vec3::new(0.0, 1.0, 0.0);
        assert!(drawn(30.0, far, level, false).0.z > 0.18, "the shoulders and the head");
        assert!(drawn(78.0, far, level, false).0.z < 0.01, "not all of someone");
        assert!(drawn(55.0, far, level, false).0.z < 0.05 && drawn(55.0, far, level, true).0.z > 0.15, "two hands do more");
    }

    #[test]
    fn a_body_follows_the_blade_without_flying() {
        let level = Vec3::new(0.0, 1.0, 0.0);
        let (at, fastest) = drawn(20.0, Vec3::new(0.40, 0.0, 0.0), level, true);
        assert!((at.x - 0.40).abs() < 0.05 && fastest < 2.2, "{at:?} {fastest}");
        let hand = Tow { strain: Vec3::new(3.0, 0.0, 0.0), lean: Vec3::ZERO, axis: level, depth: 0.1, both_hands: true };
        assert!(len3(hand.step(1.0, Vec3::ZERO, Vec3::ZERO, DT).0) < 2.2, "nor does a hand alone");
    }

    #[test]
    fn along_the_blade_only_the_flesh_holds() {
        // A blade straight down through someone, pulled up: it has to be deep to lift them.
        let far = vmul(UP, 0.25);
        assert!(drawn_by(0.10, 30.0, far, UP, false).0.z < 0.02);
        assert!(drawn_by(0.10, 12.0, far, UP, false).0.z > 0.10, "an arm comes with it");
        assert!(drawn_by(0.40, 30.0, far, UP, false).0.z > 0.10);
        assert!(drawn_by(0.40, 60.0, far, UP, true).0.z < 0.02);
    }

    #[test]
    fn the_parts_round_the_wound_come_with_it() {
        assert!(share(0.0) == 1.0 && share(0.30) > 0.5 && share(0.30) < 1.0);
        assert!(share(0.60) > 0.0 && share(0.60) < 0.3 && share(1.0) == 0.0);
    }

    #[test]
    fn a_blade_at_rest_leaves_the_body_alone() {
        let (lin, ang) = (Vec3::new(0.3, 0.0, -0.4), Vec3::new(0.0, 1.0, 0.0));
        let t = Tow { strain: Vec3::new(0.0, 0.0, 0.01), lean: Vec3::new(0.02, 0.0, 0.0), axis: UP, depth: 0.3, both_hands: false };
        assert_eq!(t.step(15.0, lin, ang, DT), (lin, ang));
    }

    #[test]
    fn a_blade_that_leans_turns_the_body_the_same_way() {
        let t = Tow { strain: Vec3::ZERO, lean: Vec3::new(0.5, 0.0, 0.0), axis: UP, depth: 0.3, both_hands: false };
        let mut ang = Vec3::ZERO;
        for _ in 0..30 {
            ang = t.step(15.0, Vec3::ZERO, ang, DT).1;
        }
        assert!(ang.x > 1.0 && ang.x < 3.0 && ang.y.abs() + ang.z.abs() < 1e-4, "{ang:?}");
    }
}
