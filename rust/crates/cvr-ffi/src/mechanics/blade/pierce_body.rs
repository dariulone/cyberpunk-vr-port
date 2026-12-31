//! Which part of a body the front of a blade is in (`katana_penetration.lua` `Pen.SEGMENTS`, Blade Protocol 0.9.33):
//! capsules between the live bones, so a corpse on the ground answers like someone standing. No game call in here.

use super::vfx::BodyZone;
use crate::mechanics::blade_protocol::corpse_cut::{Skeleton, V3};
use crate::mechanics::blade_protocol::{closest_segments_st, dot3, len3, norm3, sub3, v3_add, v3_mul};

/// Only the blade past this share of its length goes in.
pub const FRONT: f32 = 0.42;
/// Bones, indices of `corpse_cut::BONES`.
const HEAD: usize = 0;
const CHEST: usize = 1;
const HIPS: usize = 2;

/// A part of the body: the bones its capsule runs between, how much each end is raised, its radius, how much it wins
/// over its neighbours, and the bone the wound follows.
struct Part {
    zone: BodyZone,
    a: usize,
    b: usize,
    raise: (f32, f32),
    radius: f32,
    wins: f32,
    holds: usize,
}
const fn part(zone: BodyZone, a: usize, b: usize, raise: (f32, f32), radius: f32, wins: f32, holds: usize) -> Part {
    Part { zone, a, b, raise, radius, wins, holds }
}
const PARTS: [Part; 6] = [
    part(BodyZone::Chest, HIPS, CHEST, (0.0, 0.08), 0.165, 0.04, CHEST),
    part(BodyZone::Head, CHEST, HEAD, (0.14, 0.08), 0.115, 0.03, HEAD),
    part(BodyZone::LeftArm, 3, 5, (0.0, 0.0), 0.075, 0.0, 3),
    part(BodyZone::RightArm, 4, 6, (0.0, 0.0), 0.075, 0.0, 4),
    part(BodyZone::LeftLeg, HIPS, 9, (0.0, 0.0), 0.095, 0.0, 9),
    part(BodyZone::RightLeg, HIPS, 10, (0.0, 0.0), 0.095, 0.0, 10),
];
/// The lower part of the trunk is the belly.
const BELLY: f32 = 0.55;
/// The thickest a body can be along the blade, m.
const MOST_THROUGH: f32 = 0.60;

pub type Span = (usize, usize, (f32, f32));

#[derive(Clone, Copy, Debug)]
pub struct Contact {
    pub zone: BodyZone,
    /// The bone the wound follows, index of `corpse_cut::BONES`.
    pub bone: usize,
    /// The part itself: the two bones it runs between and how much each end is raised.
    pub span: Span,
    pub enter: V3,
    pub exit: V3,
    /// The lowest wins between two bodies.
    pub score: f32,
}

/// The part of this body the blade is in; `margin` metres around it count too.
pub fn contact(body: &Skeleton, base: V3, tip: V3, margin: f32) -> Option<Contact> {
    let blade = sub3(tip, base);
    if !(len3(blade) >= 0.08) {
        return None;
    }
    let axis = norm3(blade);
    let front = v3_add(base, v3_mul(blade, FRONT));
    PARTS
        .iter()
        .filter_map(|p| {
            let raised = |bone: usize, up: f32| body[bone].map(|b| [b[0], b[1], b[2] + up]);
            let (a, b) = (raised(p.a, p.raise.0)?, raised(p.b, p.raise.1)?);
            let radius = p.radius + margin;
            let (gap, on_blade, on_bone, ..) = closest_segments_st(front, tip, a, b);
            if !(gap <= radius) {
                return None;
            }
            let inside = |at: V3| closest_segments_st(at, at, a, b).0 <= radius;
            let enter = skin(on_blade, v3_mul(axis, -1.0), dot3(sub3(on_blade, base), axis).max(0.0), inside);
            let exit = skin(on_blade, axis, MOST_THROUGH, inside);
            let zone = if p.zone == BodyZone::Chest && in_belly(a, body[p.b]?, on_bone) { BodyZone::Abdomen } else { p.zone };
            Some(Contact { zone, bone: p.holds, span: (p.a, p.b, p.raise), enter, exit, score: gap / radius - p.wins })
        })
        .min_by(|x, y| x.score.total_cmp(&y.score))
}

/// Where the skin is, from a point in the body, this way and no further than `most`.
fn skin(from: V3, way: V3, most: f32, inside: impl Fn(V3) -> bool) -> V3 {
    let at = |d: f32| v3_add(from, v3_mul(way, d));
    let (mut near, mut far) = (0.0f32, None);
    while far.is_none() && near < most {
        let next = (near + 0.03).min(most);
        if inside(at(next)) {
            near = next;
        } else {
            far = Some(next);
        }
    }
    if let Some(mut far) = far {
        for _ in 0..5 {
            let mid = (near + far) * 0.5;
            if inside(at(mid)) {
                near = mid;
            } else {
                far = mid;
            }
        }
    }
    at(near)
}

/// The lower part of the trunk, along the spine even when it is bent.
fn in_belly(hips: V3, chest: V3, at: V3) -> bool {
    let spine = sub3(chest, hips);
    let square = dot3(spine, spine);
    square > 0.015 && dot3(sub3(at, hips), spine) < BELLY * square
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Someone standing at the origin, facing -Y.
    fn standing() -> Skeleton {
        let mut s: Skeleton = [None; 13];
        s[HEAD] = Some([0.0, 0.0, 1.62]);
        s[CHEST] = Some([0.0, 0.0, 1.35]);
        s[HIPS] = Some([0.0, 0.0, 0.98]);
        s[3] = Some([-0.20, 0.0, 1.42]);
        s[4] = Some([0.20, 0.0, 1.42]);
        s[5] = Some([-0.45, 0.0, 1.20]);
        s[6] = Some([0.45, 0.0, 1.20]);
        s[9] = Some([-0.12, 0.0, 0.52]);
        s[10] = Some([0.12, 0.0, 0.52]);
        s
    }

    /// The same body on its back along X, 12 cm above the ground.
    fn lying() -> Skeleton {
        standing().map(|b| b.map(|p| [p[2], p[0], 0.12]))
    }

    /// A 90 cm blade coming from -Y whose tip is at this point.
    fn towards(tip: V3) -> (V3, V3) {
        ([tip[0], tip[1] - 0.9, tip[2]], tip)
    }

    fn zone(body: &Skeleton, blade: (V3, V3)) -> Option<BodyZone> {
        contact(body, blade.0, blade.1, 0.0).map(|c| c.zone)
    }

    #[test]
    fn each_part_answers_with_its_zone() {
        let s = standing();
        assert_eq!(zone(&s, towards([0.0, 0.0, 1.35])), Some(BodyZone::Chest));
        assert_eq!(zone(&s, towards([0.0, 0.0, 1.05])), Some(BodyZone::Abdomen));
        assert_eq!(zone(&s, towards([0.0, 0.0, 1.66])), Some(BodyZone::Head));
        assert_eq!(zone(&s, towards([-0.35, 0.0, 1.29])), Some(BodyZone::LeftArm));
        assert_eq!(zone(&s, towards([0.35, 0.0, 1.29])), Some(BodyZone::RightArm));
        assert_eq!(zone(&s, towards([-0.12, 0.0, 0.55])), Some(BodyZone::LeftLeg));
        assert_eq!(zone(&s, towards([0.12, 0.0, 0.55])), Some(BodyZone::RightLeg));
    }

    #[test]
    fn a_blade_beside_the_body_touches_nothing() {
        let s = standing();
        assert_eq!(zone(&s, towards([0.0, -0.20, 1.35])), None, "3 cm short of the chest");
        assert_eq!(zone(&s, towards([0.70, 0.0, 1.35])), None);
        assert_eq!(zone(&s, towards([0.0, 0.0, 2.10])), None);
    }

    #[test]
    fn a_thrust_about_to_go_in_is_seen_coming() {
        let blade = towards([0.0, -0.30, 1.35]);
        assert!(contact(&standing(), blade.0, blade.1, 0.0).is_none());
        assert!(contact(&standing(), blade.0, blade.1, 0.18).is_some());
    }

    #[test]
    fn the_back_of_the_blade_does_not_go_in() {
        // The tip is far past the body; only the part next to the guard is in the chest.
        assert_eq!(zone(&standing(), ([0.0, -0.05, 1.35], [0.0, 0.85, 1.35])), None);
    }

    #[test]
    fn the_wound_is_on_the_skin_and_goes_through() {
        let blade = towards([0.0, 0.05, 1.20]);
        let c = contact(&standing(), blade.0, blade.1, 0.0).unwrap();
        assert!((c.enter[1] + 0.165).abs() < 0.005, "{:?}", c.enter);
        assert!((c.exit[1] - 0.165).abs() < 0.015, "{:?}", c.exit);
        assert_eq!((c.enter[0], c.enter[2]), (0.0, 1.20));
    }

    #[test]
    fn a_corpse_on_the_ground_takes_the_blade_from_above() {
        let down = |x: f32, y: f32| ([x, y, 1.0], [x, y, 0.10]);
        assert_eq!(zone(&lying(), down(1.30, 0.0)), Some(BodyZone::Chest));
        assert_eq!(zone(&lying(), down(1.02, 0.0)), Some(BodyZone::Abdomen));
        assert_eq!(zone(&lying(), down(0.60, 0.11)), Some(BodyZone::RightLeg));
        assert_eq!(zone(&lying(), down(1.30, 0.80)), None);
    }

    #[test]
    fn the_wound_follows_the_bone_of_its_part() {
        let bone = |tip: V3| {
            let b = towards(tip);
            contact(&standing(), b.0, b.1, 0.0).unwrap().bone
        };
        assert_eq!(bone([0.0, 0.0, 1.35]), CHEST);
        assert_eq!(bone([0.0, 0.0, 1.05]), CHEST);
        assert_eq!(bone([0.0, 0.0, 1.66]), HEAD);
        assert_eq!(bone([0.12, 0.0, 0.55]), 10);
    }

    #[test]
    fn a_cut_limb_is_not_there_any_more() {
        let mut s = standing();
        s[3] = None;
        s[5] = None;
        assert_eq!(zone(&s, towards([-0.35, 0.0, 1.29])), None);
        assert_eq!(zone(&[None; 13], towards([0.0, 0.0, 1.35])), None);
    }

    #[test]
    fn the_closest_part_wins() {
        let s = standing();
        let (near, far) = (towards([0.0, 0.0, 1.30]), towards([0.13, 0.0, 1.30]));
        let (a, b) = (contact(&s, near.0, near.1, 0.0).unwrap(), contact(&s, far.0, far.1, 0.0).unwrap());
        assert!(a.score < b.score);
    }
}
