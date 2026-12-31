//! Which limb of a corpse a slash goes through (Blade Protocol VR 0.9.40, `katana_penetration.lua` `Pen.LIMBS`):
//! the blade swept from its last pose to this one, against the limbs as capsules between their live bones.

use super::{closest_segments_st, dot3, len3, norm3, sub3, v3_add, v3_mul};
use red4ext_abi::handle::WeakHandle;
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

/// Where a weapon met a body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub at: V3,
    part: usize,
    /// The rig's bones the skin there hangs from.
    pub skin: &'static [&'static str],
}
impl Touch {
    pub fn head(&self) -> bool {
        self.part == 4
    }
    pub fn trunk(&self) -> bool {
        self.part == TRUNK_PART
    }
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
    skin: &'static [&'static str],
}
#[allow(clippy::too_many_arguments)]
const fn limb(part: usize, name: &'static str, a: usize, b: usize, radius: f32, from: f32, past: f32, skin: &'static [&'static str]) -> Limb {
    Limb { part, name, a, b, radius, from, past, skin }
}
const TRUNK_PART: usize = 5;
/// The trunk is not here: a slash never opens it.
const LIMBS: [Limb; 9] = [
    limb(4, "HEAD", 1, 0, 0.110, 0.60, 0.10, &["Head"]),
    limb(0, "LEFT_ARM", 3, 5, 0.080, 0.0, 0.0, &["LeftArm"]),
    limb(0, "LEFT_ARM", 5, 7, 0.070, 0.0, 0.10, &["LeftForeArm", "LeftHand"]),
    limb(1, "RIGHT_ARM", 4, 6, 0.080, 0.0, 0.0, &["RightArm"]),
    limb(1, "RIGHT_ARM", 6, 8, 0.070, 0.0, 0.10, &["RightForeArm", "RightHand"]),
    limb(2, "LEFT_LEG", 2, 9, 0.100, 0.40, 0.0, &["LeftUpLeg"]),
    limb(2, "LEFT_LEG", 9, 11, 0.085, 0.0, 0.06, &["LeftLeg", "LeftFoot"]),
    limb(3, "RIGHT_LEG", 2, 10, 0.100, 0.40, 0.0, &["RightUpLeg"]),
    limb(3, "RIGHT_LEG", 10, 12, 0.085, 0.0, 0.06, &["RightLeg", "RightFoot"]),
];
/// What a blow meets besides the limbs: the trunk, the shoulders, the neck.
const TRUNK: [Limb; 3] = [
    limb(TRUNK_PART, "", 2, 1, 0.145, 0.0, 0.0, TRUNK_SKIN),
    limb(TRUNK_PART, "", 3, 4, 0.100, 0.0, 0.0, TRUNK_SKIN),
    limb(TRUNK_PART, "", 1, 0, 0.080, 0.0, 0.0, TRUNK_SKIN),
];
const TRUNK_SKIN: &[&str] = &["Spine3", "Spine2", "Spine1", "Spine", "Hips", "LeftShoulder", "RightShoulder", "Neck", "Neck1"];
/// A cut may take a limb it only grazes; a blow is felt where the skin is: this share of the radius.
const SKIN: f32 = 0.80;
const TRUNK_SKIN_SHARE: f32 = 0.95;
/// The blade cuts from this share of its length on.
const EDGE_FROM: f32 = 0.15;
/// The blade is followed in steps no longer than this between two frames, so a thin limb does not slip through (m).
const STEP: f32 = 0.05;
/// Further than this in one frame the blade did not swing, it jumped: a snap turn, a teleport (m).
const JUMP: f32 = 0.60;
/// Unless the frame was long: a hard swing's tip goes this fast (m/s), up to this far (m).
const FASTEST: f32 = 27.0;
const JUMP_MOST: f32 = 0.95;

/// The first limb the blade's edge goes through on its way from `old` to `cur`, but for those in `severed`.
pub fn find_limb_cut(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32) -> Option<LimbCut> {
    limb_within(skel, old, cur, severed, JUMP)
}
/// `find_limb_cut`, a step of up to `longest` metres still being a swing.
pub fn limb_within(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32, longest: f32) -> Option<LimbCut> {
    sweep(LIMBS.iter(), skel, old, cur, severed, longest, |l| l.radius).map(|(l, at)| LimbCut { part: l.part, name: l.name, at })
}

/// Where the blade's edge first meets the body on its way from `old` to `cur`, but for the limbs in `severed`.
pub fn find_touch(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32) -> Option<V3> {
    sweep(LIMBS.iter().chain(&TRUNK), skel, old, cur, severed, JUMP, |l| l.radius).map(|(_, at)| at)
}
/// Where a weapon `girth` thick around its line first meets the body on its way from `old` to `cur`, but for the limbs
/// in `severed`; a step of up to `longest` metres is still a swing.
pub fn touch_body(skel: &Skeleton, old: Option<Pose>, cur: Pose, severed: u32, longest: f32, girth: f32) -> Option<Touch> {
    let skin = |l: &Limb| l.radius * if l.part == TRUNK_PART { TRUNK_SKIN_SHARE } else { SKIN } + girth;
    sweep(LIMBS.iter().chain(&TRUNK), skel, old, cur, severed, longest, skin).map(|(l, at)| Touch { at, part: l.part, skin: l.skin })
}

fn sweep<'a>(
    parts: impl Iterator<Item = &'a Limb>,
    skel: &Skeleton,
    old: Option<Pose>,
    cur: Pose,
    severed: u32,
    longest: f32,
    radius: impl Fn(&Limb) -> f32,
) -> Option<(&'a Limb, V3)> {
    let old = old.unwrap_or(cur);
    let (heel_move, tip_move) = (sub3(cur.0, old.0), sub3(cur.1, old.1));
    let span = len3(heel_move).max(len3(tip_move));
    if !(span <= longest) {
        return None;
    }
    let capsules: Vec<(&'a Limb, V3, V3)> = parts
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
                (gap / radius(l), (*l, at))
            })
            .filter(|(depth, _)| *depth <= 1.0)
            .min_by(|x, y| x.0.total_cmp(&y.0))
            .map(|(_, met)| met)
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

/// Whether the blade went across the body: a thrust is `blade::pierce`'s.
pub fn is_across(swing: V3, blade: Pose) -> bool {
    dot3(swing, norm3(sub3(blade.1, blade.0))).abs() <= MOST_ALONG * len3(swing)
}

/// The wound asked of the game at each try: some bodies have no clean one for a limb. Never `HOLE`, which takes
/// nothing off.
pub fn wound(tried: u8) -> Option<&'static str> {
    ["CLEAN", "CLEAN", "COARSE", "COARSE"].get(usize::from(tried)).copied()
}

/// How far a weapon's end may go in a frame of `dt` seconds and still have swung.
pub fn longest_step(dt: f32) -> f32 {
    (FASTEST * dt).clamp(JUMP, JUMP_MOST)
}

/// Times the game may refuse a limb before it is left alone: the killing blow had taken it already.
const TRIES: u8 = 3;

struct Severed {
    body: WeakHandle,
    mask: u32,
    refused: [u8; 5],
}

/// The limbs already cut from each corpse, for as long as the game keeps that corpse: its bones go on answering where a
/// limb was, so one forgotten sooner would be struck, and bleed, in the empty air.
#[derive(Default)]
pub struct SeveredLimbs(HashMap<u64, Severed>);
impl SeveredLimbs {
    pub fn mask(&self, eid: u64) -> u32 {
        self.0.get(&eid).map_or(0, |s| s.mask)
    }
    pub fn cut(&mut self, eid: u64, body: WeakHandle, part: usize) {
        self.0.entry(eid).or_insert(Severed { body, mask: 0, refused: [0; 5] }).mask |= 1 << part;
    }
    /// Forgets the corpses that are no longer `there`.
    pub fn forget_gone(&mut self, there: impl Fn(u64, &WeakHandle) -> bool) {
        self.0.retain(|eid, s| there(*eid, &s.body));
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
        let touch = |old, cur, gone| touch_body(&lying(), old, cur, gone, JUMP, 0.0).map(|t| t.at);
        let at = touch(Some(above), below, 0).expect("through the belly");
        assert!((at[1] - 0.2).abs() < 1e-3 && (at[2] - 0.1).abs() <= 0.15, "{at:?}");
        assert!(touch(None, across(-0.6, 0.6, 0.5, 0.15), 0).is_some(), "the shoulders");
        assert!(touch(Some(above), above, 0).is_none(), "0.30 m above it");
        assert!(touch(None, across(-0.8, 0.0, -0.675, 0.12), 0).is_some(), "a limb is felt too");
        assert!(touch(None, across(-0.8, -0.05, -0.675, 0.12), 1 << 2).is_none(), "but for one cut off");
    }

    #[test]
    fn a_blow_beside_the_body_is_not_one() {
        assert!(touch_body(&lying(), None, across(-0.8, -0.55, 0.44, 0.1), 0, JUMP, 0.0).is_none(), "6 cm beside the bones of the forearm");
        assert!(touch_body(&lying(), None, across(-0.8, -0.55, 0.46, 0.1), 0, JUMP, 0.0).is_some(), "on it");
        assert!(touch_body(&lying(), None, across(-0.6, 0.6, 0.2, 0.26), 0, JUMP, 0.0).is_none(), "2 cm above the belly");
        assert!(touch_body(&lying(), None, across(-0.6, 0.6, 0.2, 0.26), 0, JUMP, 0.035).is_some(), "a bat is thick");
    }

    #[test]
    fn a_touch_says_what_it_met() {
        let on = |x0: f32, x1: f32, y: f32, z: f32| touch_body(&lying(), None, across(x0, x1, y, z), 0, JUMP, 0.0).expect("met");
        assert_eq!(on(-0.6, 0.6, 0.2, 0.1).skin[0], "Spine3");
        assert!(on(-0.6, 0.6, 0.2, 0.1).trunk() && !on(-0.6, 0.6, 0.2, 0.1).head());
        assert!(on(-0.3, 0.3, 0.8, 0.1).head());
        assert_eq!(on(-0.8, 0.0, -0.675, 0.12).skin, ["LeftLeg", "LeftFoot"]);
        assert_eq!(on(-0.8, -0.05, -0.3, 0.12).skin, ["LeftUpLeg"]);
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
    fn a_fast_slash_at_a_low_frame_rate_is_still_a_slash() {
        // 22 m/s at the tip, 30 images a second: 0.73 m from one to the next.
        let (above, below) = (across(-0.8, 0.0, -0.675, 0.45), across(-0.8, 0.0, -0.675, -0.28));
        let dt = 1.0 / 30.0;
        assert_eq!(name(limb_within(&lying(), Some(above), below, 0, longest_step(dt))), Some("LEFT_LEG"));
        // The same distance at 90 images a second is a snap turn.
        assert_eq!(name(limb_within(&lying(), Some(above), below, 0, longest_step(1.0 / 90.0))), None);
        assert!(longest_step(0.2) < 1.0, "a hitch does not make a teleport a swing");
    }

    #[test]
    fn a_limb_the_game_will_not_cut_clean_is_asked_for_a_rougher_wound() {
        let asked: Vec<_> = (0..6).map_while(wound).collect();
        assert_eq!(asked, ["CLEAN", "CLEAN", "COARSE", "COARSE"]);
    }

    #[test]
    fn a_thrust_is_not_a_blow_across() {
        let blade = across(-0.8, 0.0, 0.3, 0.1);
        assert!(is_across([0.0, 2.0, 0.0], blade));
        assert!(!is_across([2.0, 0.2, 0.0], blade));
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
        limbs.cut(7, WeakHandle::null(), 0);
        limbs.cut(7, WeakHandle::null(), 2);
        limbs.refused(7, 0);
        assert_eq!(limbs.mask(7), 1 << 2);
    }

    #[test]
    fn a_cut_limb_is_remembered_as_long_as_its_corpse_is_there() {
        let mut limbs = SeveredLimbs::default();
        limbs.cut(7, WeakHandle::null(), 2);
        limbs.cut(8, WeakHandle::null(), 0);
        limbs.forget_gone(|_, _| true);
        assert_eq!((limbs.mask(7), limbs.mask(8)), (1 << 2, 1 << 0));
        let shin = across(-0.8, -0.05, -0.675, 0.12);
        assert!(touch_body(&lying(), None, shin, limbs.mask(7), JUMP, 0.0).is_none(), "nothing is left there to strike");
        limbs.forget_gone(|eid, _| eid != 7);
        assert_eq!((limbs.mask(7), limbs.mask(8)), (0, 1 << 0), "only the corpse that went away");
    }

    #[test]
    fn a_limb_the_game_keeps_refusing_is_left_alone() {
        // A head the killing blow already took: its bones still answer, and the game never cuts it again.
        let mut limbs = SeveredLimbs::default();
        for i in 0..3 {
            assert_eq!(limbs.mask(7), 0, "try {i}");
            limbs.cut(7, WeakHandle::null(), 4);
            limbs.refused(7, 4);
        }
        assert_eq!(limbs.mask(7), 1 << 4);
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
