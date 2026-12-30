//! Which limb of a corpse a slash goes through (Blade Protocol VR 0.9.40, `katana_penetration.lua` `Pen.LIMBS`):
//! the blade swept from its last pose to this one, against the limbs as capsules between their live bones.

use super::{closest_segments_st, dot3, len3, norm3, sub3, v3_add, v3_mul};
use std::collections::HashMap;

pub type V3 = [f32; 3];
/// A blade's pose: base, tip.
pub type Pose = (V3, V3);

/// The slots a corpse's limbs are read from.
pub const BONES: [&str; 13] = [
    "Head", "Chest", "Hips", "LeftArm", "RightArm", "LeftForeArm", "RightForeArm", "LeftHand", "RightHand", "LegLeft",
    "LegRight", "LeftFoot", "RightFoot",
];
pub type Skeleton = [Option<V3>; BONES.len()];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LimbCut {
    /// The limb's bit in the severed mask.
    pub part: usize,
    /// Its `gameDismBodyPart` name.
    pub name: &'static str,
    /// Where the blade crosses it.
    pub at: V3,
}

/// Whether `RequestDismemberment` may take the critical wound of this limb. An arm has one, `Explode_Left_Arm` or
/// `Explode_Right_Arm`, and it leaves no piece: the arm would vanish. The legs and the head have none.
pub fn critical(part: usize) -> bool {
    part > 1
}

/// A limb: the bones its capsule runs between (indices of `BONES`), its radius, the share of the first bone left to
/// the trunk (neck, hip), and how far past the last joint it goes (skull, fingers, toes), in metres.
struct Limb {
    part: usize,
    name: &'static str,
    a: usize,
    b: usize,
    radius: f32,
    from: f32,
    past: f32,
}
const fn limb(part: usize, name: &'static str, a: usize, b: usize, radius: f32, from: f32, past: f32) -> Limb {
    Limb { part, name, a, b, radius, from, past }
}
/// The trunk is not here: a slash never opens it.
const LIMBS: [Limb; 9] = [
    limb(4, "HEAD", 1, 0, 0.110, 0.60, 0.10),
    limb(0, "LEFT_ARM", 3, 5, 0.080, 0.0, 0.0),
    limb(0, "LEFT_ARM", 5, 7, 0.070, 0.0, 0.10),
    limb(1, "RIGHT_ARM", 4, 6, 0.080, 0.0, 0.0),
    limb(1, "RIGHT_ARM", 6, 8, 0.070, 0.0, 0.10),
    limb(2, "LEFT_LEG", 2, 9, 0.100, 0.40, 0.0),
    limb(2, "LEFT_LEG", 9, 11, 0.085, 0.0, 0.06),
    limb(3, "RIGHT_LEG", 2, 10, 0.100, 0.40, 0.0),
    limb(3, "RIGHT_LEG", 10, 12, 0.085, 0.0, 0.06),
];
/// What a blow meets besides the limbs: the trunk, the shoulders, the neck.
const TRUNK: [Limb; 3] = [limb(5, "", 2, 1, 0.145, 0.0, 0.0), limb(5, "", 3, 4, 0.100, 0.0, 0.0), limb(5, "", 1, 0, 0.080, 0.0, 0.0)];
/// The blade cuts from this share of its length on.
const EDGE_FROM: f32 = 0.15;
/// The blade is followed in steps no longer than this between two frames, so a thin limb does not slip through (m).
const STEP: f32 = 0.05;
/// Further than this in one frame the blade did not swing, it jumped: a snap turn, a teleport (m).
const JUMP: f32 = 0.60;

/// The first limb the blade's edge goes through on its way from `old` to `cur`, but for those in `severed`.
pub fn find_limb_cut(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32) -> Option<LimbCut> {
    sweep(LIMBS.iter(), skel, old, cur, severed)
}

/// Where the blade's edge first meets the body on its way from `old` to `cur`, but for the limbs in `severed`.
pub fn find_touch(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32) -> Option<V3> {
    sweep(LIMBS.iter().chain(&TRUNK), skel, old, cur, severed).map(|c| c.at)
}

fn sweep<'a>(
    parts: impl Iterator<Item = &'a Limb>,
    skel: &Skeleton,
    old: Option<Pose>,
    cur: Pose,
    severed: u32,
) -> Option<LimbCut> {
    let old = old.unwrap_or(cur);
    let (heel_move, tip_move) = (sub3(cur.0, old.0), sub3(cur.1, old.1));
    let span = len3(heel_move).max(len3(tip_move));
    if !(span <= JUMP) {
        return None;
    }
    let capsules: Vec<(&Limb, V3, V3)> = parts
        .filter(|l| severed & (1 << l.part) == 0)
        .filter_map(|l| {
            let (a, b) = (skel[l.a]?, skel[l.b]?);
            let bone = sub3(b, a);
            Some((l, v3_add(a, v3_mul(bone, l.from)), v3_add(b, v3_mul(norm3(bone), l.past))))
        })
        .collect();
    let steps = (span / STEP).ceil().max(1.0) as u32;
    (1..=steps).find_map(|i| {
        let t = i as f32 / steps as f32;
        let (heel, tip) = (v3_add(old.0, v3_mul(heel_move, t)), v3_add(old.1, v3_mul(tip_move, t)));
        let edge = v3_add(heel, v3_mul(sub3(tip, heel), EDGE_FROM));
        capsules
            .iter()
            .map(|(l, a, b)| {
                let (gap, at, ..) = closest_segments_st(edge, tip, *a, *b);
                (gap / l.radius, LimbCut { part: l.part, name: l.name, at })
            })
            .filter(|(depth, _)| *depth <= 1.0)
            .min_by(|x, y| x.0.total_cmp(&y.0))
            .map(|(_, cut)| cut)
    })
}

/// The blade's own velocity, without the player's locomotion.
pub fn swing_velocity(vel: V3, body_delta: V3, dt: f32) -> V3 {
    if dt > 1e-4 {
        sub3(vel, v3_mul(body_delta, 1.0 / dt))
    } else {
        vel
    }
}

/// The slowest move across the blade that cuts (m/s), and the most of it that may run along the blade.
const SLASH_SPEED: f32 = 3.0;
const MOST_ALONG: f32 = 0.68;

/// The blade moves across itself, fast: not a thrust, nor the blade pulled out.
pub fn is_slash(swing: V3, blade: Pose) -> bool {
    let speed = len3(swing);
    let along = dot3(swing, norm3(sub3(blade.1, blade.0)));
    along.abs() <= MOST_ALONG * speed && (speed * speed - along * along).max(0.0).sqrt() >= SLASH_SPEED
}

/// Times the game may refuse a limb before it is left alone: the killing blow had taken it already.
const TRIES: u8 = 3;

#[derive(Default)]
struct Severed {
    mask: u32,
    refused: [u8; 5],
    at: f64,
}

/// The limbs already cut from each corpse.
#[derive(Default)]
pub struct SeveredLimbs(HashMap<u64, Severed>);
impl SeveredLimbs {
    pub fn mask(&mut self, eid: u64, now: f64) -> u32 {
        self.0.retain(|_, s| now - s.at < 60.0);
        self.0.get(&eid).map_or(0, |s| s.mask)
    }
    pub fn cut(&mut self, eid: u64, part: usize, now: f64) {
        let s = self.0.entry(eid).or_default();
        s.mask |= 1 << part;
        s.at = now;
    }
    /// The game did not take the limb off: it can be cut again, `TRIES` times in all.
    pub fn refused(&mut self, eid: u64, part: usize) {
        if let Some(s) = self.0.get_mut(&eid) {
            s.refused[part] += 1;
            if s.refused[part] < TRIES {
                s.mask &= !(1 << part);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body lying on its back along Y, 0.10 m above the ground, arms out.
    fn lying() -> Skeleton {
        let at = |name: &str| match name {
            "Head" => [0.0, 0.75, 0.1],
            "Chest" => [0.0, 0.45, 0.1],
            "Hips" => [0.0, 0.0, 0.1],
            "LeftArm" => [-0.18, 0.5, 0.1],
            "LeftForeArm" => [-0.45, 0.5, 0.1],
            "LeftHand" => [-0.70, 0.5, 0.1],
            "RightArm" => [0.18, 0.5, 0.1],
            "RightForeArm" => [0.45, 0.5, 0.1],
            "RightHand" => [0.70, 0.5, 0.1],
            "LegLeft" => [-0.12, -0.45, 0.1],
            "LeftFoot" => [-0.12, -0.90, 0.1],
            "LegRight" => [0.12, -0.45, 0.1],
            "RightFoot" => [0.12, -0.90, 0.1],
            _ => unreachable!(),
        };
        BONES.map(|b| Some(at(b)))
    }
    /// A blade across the body at `y`, `z`, its base on the left at `x0`, its tip at `x1`.
    fn across(x0: f32, x1: f32, y: f32, z: f32) -> Pose {
        ([x0, y, z], [x1, y, z])
    }
    fn name(cut: Option<LimbCut>) -> Option<&'static str> {
        cut.map(|c| c.name)
    }

    #[test]
    fn a_slash_between_two_joints_cuts_the_limb() {
        // The middle of the shin is 0.22 m from the knee and from the ankle.
        let blade = across(-0.8, 0.0, -0.675, 0.12);
        assert_eq!(name(find_limb_cut(&lying(), Some(across(-0.8, 0.0, -0.675, 0.16)), blade, 0)), Some("LEFT_LEG"));
    }

    #[test]
    fn a_slash_crossing_a_limb_between_two_frames_cuts_it() {
        let (above, below) = (across(-0.8, 0.0, -0.675, 0.35), across(-0.8, 0.0, -0.675, -0.2));
        assert_eq!(find_limb_cut(&lying(), None, below, 0), None, "neither pose touches the shin");
        let cut = find_limb_cut(&lying(), Some(above), below, 0).expect("the sweep goes through it");
        assert_eq!(cut.name, "LEFT_LEG");
        assert!((cut.at[2] - 0.1).abs() < 0.1 && (cut.at[1] + 0.675).abs() < 1e-3, "cut where it crosses: {:?}", cut.at);
    }

    #[test]
    fn each_limb_answers_with_its_own_part() {
        let s = lying();
        let down = |x: f32, y: f32| (([x, y, 0.9], [x, y, 0.05]), ([x, y - 0.02, 0.9], [x, y - 0.02, 0.05]));
        for (x, y, part, want) in [
            (0.0, 0.78, 4, "HEAD"),
            (-0.32, 0.5, 0, "LEFT_ARM"),
            (-0.60, 0.5, 0, "LEFT_ARM"),
            (0.32, 0.5, 1, "RIGHT_ARM"),
            (0.60, 0.5, 1, "RIGHT_ARM"),
            (-0.12, -0.7, 2, "LEFT_LEG"),
            (0.12, -0.7, 3, "RIGHT_LEG"),
        ] {
            let (old, cur) = down(x, y);
            let cut = find_limb_cut(&s, Some(old), cur, 0).unwrap_or_else(|| panic!("nothing at {x} {y}"));
            assert_eq!((cut.part, cut.name), (part, want));
        }
    }

    #[test]
    fn the_trunk_is_never_cut() {
        let (above, below) = (across(-0.6, 0.6, 0.2, 0.4), across(-0.6, 0.6, 0.2, -0.1));
        assert_eq!(find_limb_cut(&lying(), Some(above), below, 0), None);
    }

    #[test]
    fn a_blow_on_the_trunk_is_felt() {
        let (above, below) = (across(-0.6, 0.6, 0.2, 0.4), across(-0.6, 0.6, 0.2, -0.1));
        let at = find_touch(&lying(), Some(above), below, 0).expect("through the belly");
        assert!((at[1] - 0.2).abs() < 1e-3 && (at[2] - 0.1).abs() <= 0.15, "{at:?}");
        assert!(find_touch(&lying(), None, across(-0.6, 0.6, 0.5, 0.15), 0).is_some(), "the shoulders");
        assert!(find_touch(&lying(), Some(above), above, 0).is_none(), "0.30 m above it");
        assert!(find_touch(&lying(), None, across(-0.8, 0.0, -0.675, 0.12), 0).is_some(), "a limb is felt too");
        assert!(find_touch(&lying(), None, across(-0.8, -0.05, -0.675, 0.12), 1 << 2).is_none(), "but for one cut off");
    }

    #[test]
    fn a_limb_already_off_is_passed_through() {
        let (above, below) = (across(-0.8, 0.6, -0.675, 0.3), across(-0.8, 0.6, -0.675, 0.0));
        assert_eq!(name(find_limb_cut(&lying(), Some(above), below, 1 << 2)), Some("RIGHT_LEG"));
        assert_eq!(find_limb_cut(&lying(), Some(above), below, 1 << 2 | 1 << 3), None);
    }

    #[test]
    fn a_blade_that_jumped_went_through_nothing() {
        // A snap turn, a teleport: 1 m in one frame.
        let (old, cur) = (across(-0.8, 0.0, -0.675, 1.12), across(-0.8, 0.0, -0.675, 0.12));
        assert_eq!(find_limb_cut(&lying(), Some(old), cur, 0), None);
    }

    #[test]
    fn the_hilt_does_not_cut() {
        // The first 15 % of the blade, and only they, are on the shin.
        let blade = across(-0.12, 1.2, -0.675, 0.1);
        let only_left = 1 << 3;
        assert_eq!(find_limb_cut(&lying(), Some(blade), blade, only_left), None);
    }

    #[test]
    fn a_cut_arm_is_not_blown_up() {
        for l in &LIMBS {
            assert_eq!(critical(l.part), !l.name.ends_with("_ARM"), "{}", l.name);
        }
    }

    #[test]
    fn a_missing_bone_only_hides_its_own_limb() {
        let mut s = lying();
        s[BONES.iter().position(|b| *b == "LeftFoot").unwrap()] = None;
        let (above, below) = (across(-0.8, 0.6, -0.675, 0.3), across(-0.8, 0.6, -0.675, 0.0));
        assert_eq!(name(find_limb_cut(&s, Some(above), below, 0)), Some("RIGHT_LEG"));
    }

    #[test]
    fn running_past_a_corpse_is_not_a_slash() {
        // 6 m/s of locomotion, the hand still on the body.
        let v = swing_velocity([6.0, 0.0, 0.0], [6.0 / 90.0, 0.0, 0.0], 1.0 / 90.0);
        assert!(len3(v) < 1e-3, "{v:?}");
        // The hand's own movement stays.
        let v = swing_velocity([6.0, 4.0, 0.0], [6.0 / 90.0, 0.0, 0.0], 1.0 / 90.0);
        assert!((v[1] - 4.0).abs() < 1e-3);
    }

    #[test]
    fn a_cut_the_game_refused_can_be_tried_again() {
        let mut limbs = SeveredLimbs::default();
        limbs.cut(7, 0, 1.0);
        limbs.cut(7, 2, 1.0);
        limbs.refused(7, 0);
        assert_eq!(limbs.mask(7, 1.2), 1 << 2);
    }

    #[test]
    fn a_limb_the_game_keeps_refusing_is_left_alone() {
        // A head the killing blow already took: its bones still answer, and the game never cuts it again.
        let mut limbs = SeveredLimbs::default();
        for i in 0..3 {
            assert_eq!(limbs.mask(7, f64::from(i)), 0, "try {i}");
            limbs.cut(7, 4, f64::from(i));
            limbs.refused(7, 4);
        }
        assert_eq!(limbs.mask(7, 3.0), 1 << 4);
    }

    #[test]
    fn only_a_fast_transverse_move_is_a_slash() {
        let blade = ([0.0, 0.0, 1.0], [1.0, 0.0, 1.0]);
        assert!(is_slash([0.0, 0.0, -3.1], blade));
        assert!(!is_slash([0.0, 0.0, -2.9], blade), "too slow");
        assert!(!is_slash([12.0, 0.0, 0.0], blade), "a thrust, or the blade pulled out");
        assert!(!is_slash([8.0, 0.0, -7.0], blade), "more thrust than slash");
        assert!(is_slash([4.0, 0.0, -7.0], blade), "a drawn cut");
    }
}
