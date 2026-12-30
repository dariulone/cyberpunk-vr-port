//! How a blade sits in a body once it is in (`katana_penetration.lua`, Blade Protocol 0.9.33): how deep it can go, what
//! the wound follows, what stops the tip behind the body. No game call in here: `pierce_live.rs` measures and acts.

use super::pierce::{quat_from_two_vectors, BladeArchetype};
use super::pierce_body::{Contact, Span};
use super::pierce_rules::Out;
use super::vfx::BodyZone;
use crate::mechanics::blade_protocol::corpse_cut::{Skeleton, V3};
use crate::mechanics::blade_protocol::{closest_segments_st, dot3, len3, norm3, qmul, qrot, sub3, v3_add, v3_mul};
use cvr_rig::vrik::blade_pose::PenetrationEnd;

/// Where a bone is and how it is turned.
pub type Pose = (V3, [f32; 4]);

/// A body that moves more than this in one image was thrown or moved by the game, m.
const STEP: f32 = 0.34;
const STEP_DEAD: f32 = 0.52;
/// Someone alive this far from where the blade went in has left it, m.
const DRIFT: f32 = 0.65;
/// The longest a blade stays in someone able, and in a body that is done, s.
const STAYS: f64 = 12.0;
const STAYS_DONE: f64 = 60.0;
/// How often to look for a wall behind the body, s, and how fast one that is gone gives way, m/s.
const LOOK: f64 = 0.05;
const GIVES: f32 = 0.80;
/// The most the depth shown and the rail's can differ, m.
const MOST_OFF: f32 = 0.08;

/// How deep the tip already is from this wound, and how deep it can go before the guard touches the skin.
pub fn room(arch: BladeArchetype, base: V3, tip: V3, enter: V3) -> (f32, f32) {
    let blade = sub3(tip, base);
    let axis = norm3(blade);
    let (skin, least) = if arch == BladeArchetype::Knife { (0.01, 0.06) } else { (0.03, 0.20) };
    let most = (len3(blade) - skin).max(least);
    (dot3(sub3(tip, enter), axis).clamp(0.03, most), most)
}

/// How hard this part holds the blade, and whether it is metal. `armor`: `combat_guards::body_hardness`.
pub fn hardness(zone: BodyZone, armor: i32, dead: bool) -> (f32, bool) {
    let flesh = match zone {
        BodyZone::Head | BodyZone::Neck => 0.92,
        BodyZone::Chest | BodyZone::Abdomen => 0.78,
        BodyZone::LeftArm | BodyZone::RightArm => 0.56,
        BodyZone::LeftLeg | BodyZone::RightLeg => 0.62,
    };
    let metal = armor >= 2 || armor == 1 && zone == BodyZone::Chest;
    let plate = match armor {
        i32::MIN..=0 => 0.0,
        1 if metal => 0.40,
        1 => 0.15,
        _ => 0.60,
    };
    (if dead { flesh * 0.82 } else { flesh } + plate, metal)
}

/// The point of the body the blade is held by: the one of its axis nearest to the bone, so a trunk that turns does not
/// sweep the hand the way the skin would, 16 cm from that bone.
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    from: V3,
    hold: Hold,
}

#[derive(Clone, Copy, Debug)]
enum Hold {
    /// Turns with the bone.
    Bone(V3),
    /// Someone alive bends: stays at the same share of the part, `off` turning with the bone.
    Part { span: Span, share: f32, off: V3 },
}

fn ends(body: &Skeleton, (a, b, raise): Span) -> Option<(V3, V3)> {
    let up = |bone: usize, by: f32| body[bone].map(|p| [p[0], p[1], p[2] + by]);
    Some((up(a, raise.0)?, up(b, raise.1)?))
}
fn back([x, y, z, w]: [f32; 4]) -> [f32; 4] {
    [-x, -y, -z, w]
}

impl Anchor {
    pub fn new(c: &Contact, axis: V3, body: &Skeleton, bone: Pose, dead: bool) -> Option<Self> {
        let (a, b) = ends(body, c.span)?;
        let (_, from, ..) = closest_segments_st(c.enter, v3_add(c.enter, v3_mul(norm3(axis), 0.40)), a, b);
        let part = sub3(b, a);
        let long = dot3(part, part);
        let hold = if dead || long < 0.0025 {
            Hold::Bone(qrot(back(bone.1), sub3(from, bone.0)))
        } else {
            let share = (dot3(sub3(from, a), part) / long).clamp(0.0, 1.0);
            Hold::Part { span: c.span, share, off: qrot(back(bone.1), sub3(from, v3_add(a, v3_mul(part, share)))) }
        };
        Some(Self { from, hold })
    }

    /// The point it holds the body by, when the blade went in.
    pub fn from(&self) -> V3 {
        self.from
    }
    /// The same hold, counted from where the body is now.
    pub fn again(&self, body: &Skeleton, bone: Pose) -> Option<Self> {
        Some(Self { from: v3_add(self.from, self.moved(body, bone)?), hold: self.hold })
    }

    /// How far the wound went since the blade entered.
    pub fn moved(&self, body: &Skeleton, bone: Pose) -> Option<V3> {
        let at = match self.hold {
            Hold::Bone(local) => v3_add(bone.0, qrot(bone.1, local)),
            Hold::Part { span, share, off } => {
                let (a, b) = ends(body, span)?;
                v3_add(v3_add(a, v3_mul(sub3(b, a), share)), qrot(bone.1, off))
            }
        };
        Some(sub3(at, self.from))
    }
}

/// The most a dead body takes the blade round with it; past that it turns on the blade (cosine).
const MOST_TURN: f32 = 0.906;

/// How a blade that lay along `axis` when the bone was turned as `was` leans now with that dead body, without the turn
/// about the blade itself.
pub fn leans(axis: V3, was: &mut [f32; 4], bone: [f32; 4]) -> [f32; 4] {
    let to = qrot(qmul(bone, back(*was)), axis);
    let cos = dot3(axis, to);
    if cos >= MOST_TURN {
        return quat_from_two_vectors(axis, to);
    }
    let side = norm3(sub3(to, v3_mul(axis, cos)));
    let most = v3_add(v3_mul(axis, MOST_TURN), v3_mul(side, (1.0 - MOST_TURN * MOST_TURN).sqrt()));
    let lean = quat_from_two_vectors(axis, most);
    *was = qmul(back(lean), bone);
    lean
}

/// The body went without the blade: this far in one image, this far since the entry.
pub fn torn_away(dead: bool, step: f32, drift: f32) -> bool {
    if dead { step > STEP_DEAD } else { step > STEP || drift > DRIFT }
}

/// `done`: dead, or only waiting for the blade to come out.
pub fn outstayed(done: bool, held: f64) -> bool {
    held > if done { STAYS_DONE } else { STAYS }
}

/// How deep the tip meets what is behind the body: a wall, the ground, a table.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stop {
    depth: Option<f32>,
    looked: Option<f64>,
}

impl Stop {
    pub fn due(&self, now: f64) -> bool {
        self.looked.is_none_or(|at| now < at || now - at >= LOOK)
    }

    /// `found`: the depth something was just seen at. True when it is what stops the blade from now on.
    pub fn probe(&mut self, found: Option<f32>, most: f32, now: f64) -> bool {
        let gave = self.depth.map(|d| d + GIVES * self.looked.map_or(0.0, |at| (now - at).max(0.0) as f32));
        self.looked = Some(now);
        if let Some(new) = found.filter(|f| gave.is_none_or(|g| *f <= g)) {
            self.depth = Some(new);
            return true;
        }
        self.depth = gave.filter(|g| *g < most);
        false
    }

    pub fn depth(&self) -> Option<f32> {
        self.depth
    }
}

/// The depth the eye sees against the rail's, and whether the tip is against what stops it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sight {
    pub off: f32,
    pub touching: bool,
}

impl Sight {
    /// `tip_at`: how deep the blade drawn is. The rail starts from the hand one image late.
    pub fn see(&mut self, tip_at: f32, rail: f32) {
        let gap = tip_at - rail;
        if gap.abs() <= 0.15 {
            self.off = (self.off + (gap - self.off) * 0.2).clamp(-MOST_OFF, MOST_OFF);
        }
    }

    /// True the moment the tip gets there.
    pub fn touch(&mut self, shown: f32, face: f32) -> bool {
        let was = self.touching;
        self.touching = shown >= face - if was { 0.06 } else { 0.015 };
        self.touching && !was
    }
}

/// What the rail says of the way the blade came out.
pub fn way_out(end: PenetrationEnd) -> Out {
    match end {
        PenetrationEnd::Extracted | PenetrationEnd::Lateral => Out::Drawn,
        PenetrationEnd::Rip => Out::Ripped,
        PenetrationEnd::Overrun | PenetrationEnd::Expired => Out::Lost,
    }
}

/// What someone alive does when the blade is torn out of them.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reel {
    Stumbles,
    Falls,
}

/// `leaned`: how far the hand had already bent the body, m. `past`: how far it went beyond that, m.
pub fn reel(end: PenetrationEnd, knife: bool, peak: f32, leaned: f32, past: f32) -> Option<Reel> {
    if matches!(end, PenetrationEnd::Extracted | PenetrationEnd::Expired) {
        return None;
    }
    let thrown = past >= 0.24 || end == PenetrationEnd::Rip && peak >= 0.20 && leaned + past >= 0.24;
    Some(if thrown && !knife { Reel::Falls } else { Reel::Stumbles })
}

#[cfg(test)]
mod tests {
    use super::super::pierce_body::contact;
    use super::BladeArchetype::*;
    use super::*;

    const STILL: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    const AHEAD: V3 = [0.0, 1.0, 0.0];

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    /// Someone standing at the origin: head, chest, hips and the left leg.
    fn standing() -> Skeleton {
        let mut s: Skeleton = [None; 13];
        s[0] = Some([0.0, 0.0, 1.62]);
        s[1] = Some([0.0, 0.0, 1.35]);
        s[2] = Some([0.0, 0.0, 0.98]);
        s[9] = Some([-0.12, 0.0, 0.52]);
        s
    }

    /// A 90 cm blade through this point, its tip 10 cm further.
    fn wound(body: &Skeleton, at: V3) -> Contact {
        contact(body, v3_add(at, [0.0, -0.8, 0.0]), v3_add(at, [0.0, 0.1, 0.0]), 0.0).expect("in the body")
    }

    #[test]
    fn the_guard_stops_at_the_skin() {
        let (first, most) = room(Katana, [0.0; 3], [0.0, 0.88, 0.0], [0.0, 0.80, 0.0]);
        assert!(near(first, 0.08) && near(most, 0.85), "{first} {most}");
        let (first, most) = room(Knife, [0.0; 3], [0.0, 0.18, 0.0], [0.0, 0.10, 0.0]);
        assert!(near(first, 0.08) && near(most, 0.17), "{first} {most}");
    }

    #[test]
    fn a_blade_that_just_touches_is_already_a_little_in() {
        assert!(near(room(Katana, [0.0; 3], [0.0, 0.88, 0.0], [0.0, 0.879, 0.0]).0, 0.03));
        assert!(near(room(Mantis, [0.0; 3], [0.0, 0.15, 0.0], [0.0, 0.10, 0.0]).1, 0.20), "a blade nobody measured well");
    }

    #[test]
    fn flesh_metal_and_the_dead_hold_a_blade_differently() {
        assert_eq!(hardness(BodyZone::Chest, 0, false), (0.78, false));
        assert!(hardness(BodyZone::Head, 0, false).0 > hardness(BodyZone::LeftArm, 0, false).0);
        assert!(hardness(BodyZone::Chest, 0, true).0 < 0.78);
        assert!(hardness(BodyZone::Chest, 1, false).1, "a plate on the chest");
        assert!(!hardness(BodyZone::LeftLeg, 1, false).1);
        assert!(hardness(BodyZone::LeftLeg, 2, false).1, "metal everywhere");
    }

    #[test]
    fn the_wound_goes_where_the_body_goes() {
        let body = standing();
        let c = wound(&body, [0.05, 0.0, 1.30]);
        for dead in [false, true] {
            let a = Anchor::new(&c, AHEAD, &body, ([0.0, 0.0, 1.35], STILL), dead).unwrap();
            let still = a.moved(&body, ([0.0, 0.0, 1.35], STILL)).unwrap();
            assert!(len3(still) < 1e-4, "{still:?}");
            let step = [0.3, -0.2, 0.05];
            let away = body.map(|b| b.map(|p| v3_add(p, step)));
            let m = a.moved(&away, (v3_add([0.0, 0.0, 1.35], step), STILL)).unwrap();
            assert!(len3(sub3(m, step)) < 1e-4, "{m:?}");
        }
    }

    #[test]
    fn a_blade_in_the_belly_hardly_follows_the_shoulders() {
        let body = standing();
        let c = wound(&body, [0.0, 0.0, 1.02]);
        let a = Anchor::new(&c, AHEAD, &body, ([0.0, 0.0, 1.35], STILL), false).unwrap();
        let mut bent = body;
        bent[1] = Some([0.0, 0.40, 1.25]);
        let m = a.moved(&bent, ([0.0, 0.40, 1.25], STILL)).unwrap();
        assert!(len3(m) < 0.10, "{m:?}");
    }

    #[test]
    fn a_corpse_that_rolls_takes_the_blade_round_with_it() {
        let body = standing();
        let c = wound(&body, [0.0, 0.0, 1.35]);
        let bone: V3 = [0.10, 0.0, 1.35];
        let a = Anchor::new(&c, AHEAD, &body, (bone, STILL), true).unwrap();
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let m = a.moved(&body, (bone, [0.0, 0.0, half, half])).unwrap();
        // The point 10 cm to the left of the bone ends up 10 cm behind it.
        assert!(len3(sub3(m, [0.10, -0.10, 0.0])) < 1e-3, "{m:?}");
    }

    #[test]
    fn a_blade_taken_back_is_held_by_the_same_point() {
        let body = standing();
        let c = wound(&body, [0.0, 0.0, 1.35]);
        let a = Anchor::new(&c, AHEAD, &body, ([0.10, 0.0, 1.35], STILL), true).unwrap();
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let lay = ([1.0, 2.0, 0.2], [0.0, 0.0, half, half]);
        let again = a.again(&body, lay).unwrap();
        assert!(len3(again.moved(&body, lay).unwrap()) < 1e-4, "it starts from there");
        assert!(len3(sub3(v3_add(a.from(), a.moved(&body, lay).unwrap()), again.from())) < 1e-4);
        let m = again.moved(&body, ([1.0, 2.0, 0.5], lay.1)).unwrap();
        assert!(len3(sub3(m, [0.0, 0.0, 0.3])) < 1e-4, "{m:?}");
    }

    #[test]
    fn a_dead_body_leans_the_blade_a_little_then_turns_on_it() {
        let about_x = |deg: f32| [(deg.to_radians() * 0.5).sin(), 0.0, 0.0, (deg.to_radians() * 0.5).cos()];
        let angle = |lean: [f32; 4]| dot3(AHEAD, qrot(lean, AHEAD)).clamp(-1.0, 1.0).acos().to_degrees();
        let mut was = STILL;
        assert!((angle(leans(AHEAD, &mut was, about_x(15.0))) - 15.0).abs() < 0.2);
        assert!((angle(leans(AHEAD, &mut was, about_x(90.0))) - 25.0).abs() < 0.2, "a body that falls does not take the hand");
        assert!((angle(leans(AHEAD, &mut was, about_x(80.0))) - 15.0).abs() < 0.3, "from there it comes back with it");
        // About the blade itself, nothing.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert!(angle(leans(AHEAD, &mut STILL.clone(), [0.0, half, 0.0, half])) < 0.1);
    }

    #[test]
    fn a_wound_without_its_bones_is_lost() {
        let body = standing();
        let c = wound(&body, [0.0, 0.0, 1.30]);
        let a = Anchor::new(&c, AHEAD, &body, ([0.0, 0.0, 1.35], STILL), false).unwrap();
        assert!(a.moved(&[None; 13], ([0.0, 0.0, 1.35], STILL)).is_none());
    }

    #[test]
    fn a_body_that_jumps_away_leaves_the_blade() {
        assert!(!torn_away(false, 0.30, 0.60));
        assert!(torn_away(false, 0.35, 0.10), "one jump");
        assert!(torn_away(false, 0.02, 0.66), "too far from where it was hit");
        assert!(!torn_away(true, 0.50, 3.0), "a carried corpse goes anywhere");
        assert!(torn_away(true, 0.53, 0.0));
    }

    #[test]
    fn a_blade_does_not_stay_for_ever_in_someone_able() {
        assert!(!outstayed(false, 11.9) && outstayed(false, 12.1));
        assert!(!outstayed(true, 59.0) && outstayed(true, 60.1));
    }

    #[test]
    fn the_tip_stops_at_the_wall_behind() {
        let mut s = Stop::default();
        assert!(s.due(10.0));
        assert!(s.probe(Some(0.30), 0.85, 10.0), "a new thing in the way");
        assert_eq!(s.depth(), Some(0.30));
        assert!(!s.due(10.04) && s.due(10.051));
        assert!(s.probe(Some(0.25), 0.85, 10.05));
        assert_eq!(s.depth(), Some(0.25), "closer at once");
    }

    #[test]
    fn the_wall_gives_way_slowly_when_it_is_gone() {
        let mut s = Stop::default();
        s.probe(Some(0.30), 0.85, 10.0);
        assert!(!s.probe(None, 0.85, 10.05));
        assert!(near(s.depth().unwrap(), 0.34), "{:?}", s.depth());
        assert!(!s.probe(Some(0.60), 0.85, 10.10), "further than what gave way");
        assert!(near(s.depth().unwrap(), 0.38));
        s.probe(None, 0.85, 10.80);
        assert_eq!(s.depth(), None, "past the guard nothing stops it any more");
    }

    #[test]
    fn the_depth_shown_is_the_one_seen() {
        let mut s = Sight::default();
        for _ in 0..60 {
            s.see(0.35, 0.30);
        }
        assert!(near(s.off, 0.05), "{}", s.off);
        s.see(0.80, 0.30);
        assert!(near(s.off, 0.05), "a wild reading does not count");
        for _ in 0..60 {
            s.see(0.42, 0.30);
        }
        assert!(near(s.off, 0.08), "never more than 8 cm");
    }

    #[test]
    fn the_wall_is_felt_once() {
        let mut s = Sight::default();
        assert!(!s.touch(0.20, 0.30));
        assert!(s.touch(0.29, 0.30));
        assert!(!s.touch(0.30, 0.30) && s.touching);
        assert!(!s.touch(0.26, 0.30) && s.touching, "a hair back is still the wall");
        assert!(!s.touch(0.23, 0.30) && !s.touching);
        assert!(s.touch(0.29, 0.30));
    }

    #[test]
    fn a_blade_pulled_out_is_not_a_blade_lost() {
        assert_eq!(way_out(PenetrationEnd::Extracted), Out::Drawn);
        assert_eq!(way_out(PenetrationEnd::Lateral), Out::Drawn);
        assert_eq!(way_out(PenetrationEnd::Rip), Out::Ripped);
        assert_eq!(way_out(PenetrationEnd::Overrun), Out::Lost);
        assert_eq!(way_out(PenetrationEnd::Expired), Out::Lost);
    }

    #[test]
    fn a_blade_torn_out_makes_them_reel() {
        let blade = |end, peak, leaned, past| reel(end, false, peak, leaned, past);
        assert_eq!(blade(PenetrationEnd::Extracted, 0.40, 0.2, 0.3), None, "a clean withdrawal");
        assert_eq!(blade(PenetrationEnd::Lateral, 0.40, 0.05, 0.10), Some(Reel::Stumbles));
        assert_eq!(blade(PenetrationEnd::Overrun, 0.10, 0.0, 0.25), Some(Reel::Falls), "the hand went far past the body");
        assert_eq!(blade(PenetrationEnd::Rip, 0.25, 0.14, 0.12), Some(Reel::Falls));
        assert_eq!(blade(PenetrationEnd::Rip, 0.15, 0.14, 0.12), Some(Reel::Stumbles), "it was not deep");
        assert_eq!(reel(PenetrationEnd::Rip, true, 0.25, 0.2, 0.3), Some(Reel::Stumbles), "a knife throws nobody down");
    }
}
