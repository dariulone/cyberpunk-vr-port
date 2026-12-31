//! A blade the hand let go of in a body, and the body it nails to a wall (`katana_penetration.lua` `canLeave`,
//! `nailCorpse`, `watchLeft` and `pushLeft`, Blade Protocol 0.9.33). No game call in here.

use super::pierce::BladeArchetype;
use super::pierce_rules::{leave_depth, Strike};
use super::vfx::BodyZone;
use crate::mechanics::blade_protocol::corpse_cut::V3;
use crate::mechanics::blade_protocol::{dot3, len3, sub3, v3_add, v3_mul};

/// The middle of the trunk is a little in front of the bone of the chest, m.
const FRONT: f32 = 0.05;
/// Half the thickness of the trunk, kept between the nail and the wall, m.
const ROOM: f32 = 0.15;
/// How long someone killed by the blade hangs alive on the wall, s, and someone it did not kill at most.
const MORTAL_HANG: f64 = 2.5;
const MOST_LIVING: f64 = 8.0;
/// A hand on the blade: how far it goes in, m, and turns, rad, before blood comes, and before it hurts again.
const BLEED: (f32, f32) = (0.035, 9.0 * RADIANS);
const HURT: (f32, f32) = (0.07, 22.0 * RADIANS);
const RADIANS: f32 = std::f32::consts::PI / 180.0;
/// How far the hand goes past where the blade stops before they give way, m, and how often anything hurts, s.
const STAGGER: f32 = 0.05;
const AGAIN: f64 = 0.60;

/// What decides whether a blade let go of stays in the wall behind them.
pub struct Behind {
    pub arch: BladeArchetype,
    /// The tip touches something, whose surface points this way.
    pub normal: Option<V3>,
    pub dead: bool,
    pub boss: bool,
    pub zone: BodyZone,
    /// Kept in place by the blade, or already killed by it.
    pub held: bool,
    /// The other blade is in the same person.
    pub shared: bool,
}

pub fn stays(arch: BladeArchetype, depth: f32) -> bool {
    arch != BladeArchetype::Mantis && depth >= leave_depth(arch)
}
pub fn pins(b: &Behind) -> bool {
    let Some(normal) = b.normal.filter(|_| b.arch != BladeArchetype::Knife && !b.shared) else { return false };
    let limb = matches!(b.zone, BodyZone::LeftArm | BodyZone::RightArm | BodyZone::LeftLeg | BodyZone::RightLeg);
    b.dead || normal[2].abs() < 0.6 && !b.boss && !limb && b.held
}
/// Let go of against the wall, the blade ends its course: how much further the tip goes, m.
pub fn sink(most: f32, stop: f32, bite: f32, depth: f32) -> f32 {
    ((stop + bite).min(most) - depth).clamp(0.0, 0.2)
}

/// Where the body hangs, in the terms of `bp_blade::request_corpse_pin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Nail {
    pub mode: i32,
    /// The point held, and how far above the hips it is.
    pub at: [f32; 4],
    /// The blade, and how far the body can slide to its guard.
    pub axis: [f32; 4],
    /// The bone of the wound, and how far the body can slide to the wall.
    pub bone: [f32; 4],
}

pub struct Hung {
    pub entry: V3,
    pub axis: V3,
    pub bone: V3,
    pub zone: BodyZone,
    /// Thickness of the body along the blade, m.
    pub thick: f32,
    /// In the body when the hand let go, where it stops once let go, and the most it can go, m.
    pub depth: f32,
    pub full: f32,
    pub most: f32,
    pub stop: Option<f32>,
}

/// `fresh`: they just died against the wall, which is there.
pub fn nail(h: &Hung, fresh: Option<Option<V3>>) -> Nail {
    let along = |p: V3| dot3(sub3(p, h.entry), h.axis);
    let (mut middle, mut to_wall) = (h.thick.min(h.depth) * 0.5, h.stop.map_or(0.0, |s| (s - h.thick).max(0.0)));
    if let Some(wall) = fresh {
        // They went back against the wall since the blow: the nail follows the trunk along the blade.
        middle = along(h.bone) - FRONT;
        let room = wall.map(|w| along(w) - middle);
        to_wall = room.map_or(0.0, |r| (r - ROOM).max(0.0));
        middle += room.map_or(0.0, |r| (r - ROOM).min(0.0));
    }
    let front = if fresh.is_some() { middle - h.thick * 0.5 } else { 0.0 };
    let lift = match h.zone {
        BodyZone::Abdomen => 0.10,
        BodyZone::Chest => 0.38,
        BodyZone::Neck => 0.60,
        BodyZone::Head => 0.75,
        _ => 0.0,
    };
    let at = v3_add(h.entry, v3_mul(h.axis, middle));
    Nail {
        mode: if fresh.is_some() { 4 } else { 1 },
        at: [at[0], at[1], at[2], lift],
        axis: [h.axis[0], h.axis[1], h.axis[2], (front - (h.full - h.most)).max(0.0)],
        bone: [h.bone[0], h.bone[1], h.bone[2], to_wall],
    }
}

impl Nail {
    /// The same nail once the body has slid this far to the guard.
    pub fn after(&self, slid: f32) -> Nail {
        let moved = |p: [f32; 4], w: f32| [p[0] + self.axis[0] * slid, p[1] + self.axis[1] * slid, p[2] + self.axis[2] * slid, w];
        let [x, y, z, guard] = self.axis;
        Nail { mode: self.mode, at: moved(self.at, self.at[3]), axis: [x, y, z, guard + slid], bone: moved(self.bone, self.bone[3] - slid) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    Dies,
    BreaksFree,
}

/// Someone alive, nailed to a wall for `held` seconds, whom the blade has killed since `mortal` seconds.
pub fn fate(held: f64, mortal: Option<f64>, limit: Option<f64>) -> Option<Fate> {
    match mortal {
        Some(since) => (since >= MORTAL_HANG).then_some(Fate::Dies),
        None => (held >= limit.unwrap_or(MOST_LIVING)).then_some(Fate::BreaksFree),
    }
}

/// What a bare hand did to the blade in one image.
#[derive(Clone, Copy, Debug, Default)]
pub struct Push {
    pub sunk: f32,
    pub turned: f32,
    /// How far the hand is past where the blade stops.
    pub strain: Option<V3>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Felt {
    pub bleeds: bool,
    pub hurt: Option<Strike>,
    pub staggers: bool,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Pushes {
    blood: (f32, f32),
    hurt: (f32, f32),
    again: f64,
}

impl Pushes {
    /// `quiet`: dead, or killed already: nothing hurts any more.
    pub fn push(&mut self, p: &Push, quiet: bool, now: f64) -> Felt {
        let mut felt = Felt::default();
        self.blood = (self.blood.0 + p.sunk, self.blood.1 + p.turned);
        self.hurt = (self.hurt.0 + p.sunk, self.hurt.1 + p.turned);
        if self.blood.0 >= BLEED.0 || self.blood.1 >= BLEED.1 {
            self.blood = (0.0, 0.0);
            felt.bleeds = true;
        }
        if quiet || now < self.again {
            self.hurt = (0.0, 0.0);
            return felt;
        }
        let (sunk, torn) = (self.hurt.0 >= HURT.0, self.hurt.1 >= HURT.1);
        if sunk || torn {
            self.hurt = (0.0, 0.0);
            felt.hurt = Some(Strike { scale: if sunk { 0.55 } else { 0.40 }, heavy: false });
        }
        felt.staggers = sunk || torn || p.strain.is_some_and(|s| len3(s) >= STAGGER);
        if felt.staggers {
            self.again = now + AGAIN;
        }
        felt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AHEAD: V3 = [0.0, 1.0, 0.0];

    fn wall() -> Behind {
        Behind {
            arch: BladeArchetype::Katana,
            normal: Some([0.0, -1.0, 0.0]),
            dead: false,
            boss: false,
            zone: BodyZone::Chest,
            held: true,
            shared: false,
        }
    }

    #[test]
    fn a_blade_barely_in_falls_when_the_hand_opens() {
        assert!(stays(BladeArchetype::Katana, 0.12));
        assert!(!stays(BladeArchetype::Katana, 0.08));
        assert!(stays(BladeArchetype::Knife, 0.06));
        assert!(!stays(BladeArchetype::Mantis, 0.40), "a Mantis blade is part of the arm");
    }

    #[test]
    fn someone_alive_is_nailed_to_a_wall_by_the_trunk_or_the_head() {
        assert!(pins(&wall()));
        assert!(!pins(&Behind { normal: None, ..wall() }), "the tip touches nothing");
        assert!(!pins(&Behind { normal: Some([0.0, -0.6, 0.8]), ..wall() }), "that is the ground");
        assert!(!pins(&Behind { zone: BodyZone::LeftArm, ..wall() }));
        assert!(!pins(&Behind { boss: true, ..wall() }));
        assert!(!pins(&Behind { held: false, ..wall() }), "they walk away with it");
        assert!(!pins(&Behind { arch: BladeArchetype::Knife, ..wall() }), "a knife is too short");
        assert!(!pins(&Behind { shared: true, ..wall() }));
    }

    #[test]
    fn a_corpse_is_nailed_to_anything_by_anything() {
        let corpse = || Behind { dead: true, held: false, ..wall() };
        assert!(pins(&corpse()));
        assert!(pins(&Behind { normal: Some([0.0, 0.0, 1.0]), ..corpse() }), "to the ground too");
        assert!(pins(&Behind { zone: BodyZone::RightLeg, ..corpse() }));
        assert!(!pins(&Behind { normal: None, ..corpse() }));
    }

    #[test]
    fn the_tip_ends_its_course_in_the_wall() {
        assert!((sink(0.70, 0.40, 0.10, 0.42) - 0.08).abs() < 1e-5);
        assert!((sink(0.45, 0.40, 0.10, 0.42) - 0.03).abs() < 1e-5, "the guard stops it first");
        assert_eq!(sink(0.70, 0.40, 0.0, 0.42), 0.0);
    }

    fn hung() -> Hung {
        Hung {
            entry: [0.0, 0.0, 1.3],
            axis: AHEAD,
            bone: [0.0, 0.17, 1.35],
            zone: BodyZone::Chest,
            thick: 0.24,
            depth: 0.40,
            full: 0.45,
            most: 0.60,
            stop: Some(0.40),
        }
    }

    #[test]
    fn a_corpse_hangs_by_the_middle_of_what_the_blade_goes_through() {
        let n = nail(&hung(), None);
        assert_eq!(n.mode, 1);
        assert!((n.at[1] - 0.12).abs() < 1e-5 && (n.at[3] - 0.38).abs() < 1e-5, "{:?}", n.at);
        assert!((n.axis[3] - 0.15).abs() < 1e-5, "what is left of the blade before the guard: {}", n.axis[3]);
        assert!((n.bone[3] - 0.16).abs() < 1e-5, "from its back to the wall: {}", n.bone[3]);
        let shallow = nail(&Hung { depth: 0.12, stop: None, ..hung() }, None);
        assert!((shallow.at[1] - 0.06).abs() < 1e-5 && shallow.bone[3] == 0.0);
    }

    #[test]
    fn someone_who_dies_at_the_wall_hangs_by_the_trunk_without_going_into_it() {
        let n = nail(&hung(), Some(Some([0.0, 0.40, 1.3])));
        assert_eq!(n.mode, 4);
        assert!((n.at[1] - 0.12).abs() < 1e-5, "{:?}", n.at);
        assert!((n.bone[3] - 0.13).abs() < 1e-5, "{}", n.bone[3]);
        assert!((n.axis[3] - 0.15).abs() < 1e-5, "{}", n.axis[3]);
        let tight = nail(&hung(), Some(Some([0.0, 0.20, 1.3])));
        assert!((tight.at[1] - 0.05).abs() < 1e-5 && tight.bone[3] == 0.0, "{tight:?}");
    }

    #[test]
    fn a_nail_put_back_keeps_what_is_left_of_the_way() {
        let n = nail(&hung(), None);
        let m = n.after(-0.05);
        assert!((m.at[1] - (n.at[1] - 0.05)).abs() < 1e-5 && m.at[3] == n.at[3]);
        assert!((m.axis[3] - (n.axis[3] - 0.05)).abs() < 1e-5);
        assert!((m.bone[1] - (n.bone[1] - 0.05)).abs() < 1e-5 && (m.bone[3] - (n.bone[3] + 0.05)).abs() < 1e-5);
    }

    #[test]
    fn someone_nailed_dies_or_breaks_free() {
        assert_eq!(fate(2.0, Some(2.0), None), None);
        assert_eq!(fate(9.0, Some(2.5), Some(5.0)), Some(Fate::Dies));
        assert_eq!(fate(7.9, None, None), None);
        assert_eq!(fate(8.0, None, None), Some(Fate::BreaksFree));
        assert_eq!(fate(5.1, None, Some(5.0)), Some(Fate::BreaksFree), "as strong as they are");
    }

    #[test]
    fn a_hand_that_pushes_the_blade_hurts_again() {
        let mut p = Pushes::default();
        let push = |sunk, turned| Push { sunk, turned, strain: None };
        assert_eq!(p.push(&push(0.02, 0.0), false, 1.0), Felt::default());
        assert!(p.push(&push(0.02, 0.0), false, 1.1).bleeds);
        let felt = p.push(&push(0.031, 0.0), false, 1.2);
        assert_eq!(felt.hurt, Some(Strike { scale: 0.55, heavy: false }));
        assert!(felt.staggers);
        assert_eq!(p.push(&push(0.09, 0.0), false, 1.5).hurt, None, "too soon");
        assert_eq!(p.push(&push(0.0, 0.40), false, 2.0).hurt, Some(Strike { scale: 0.40, heavy: false }));
    }

    #[test]
    fn a_hand_past_the_stop_only_makes_them_stagger() {
        let mut p = Pushes::default();
        let past = |by: f32| Push { strain: Some([by, 0.0, 0.0]), ..Push::default() };
        assert!(!p.push(&past(0.03), false, 1.0).staggers);
        let felt = p.push(&past(0.06), false, 1.1);
        assert!(felt.staggers && felt.hurt.is_none());
        assert!(!p.push(&past(0.06), false, 1.3).staggers, "not every image");
    }

    #[test]
    fn a_corpse_bleeds_and_feels_nothing() {
        let mut p = Pushes::default();
        let felt = p.push(&Push { sunk: 0.10, turned: 0.5, strain: Some([0.2, 0.0, 0.0]) }, true, 1.0);
        assert_eq!(felt, Felt { bleeds: true, hurt: None, staggers: false });
    }
}
