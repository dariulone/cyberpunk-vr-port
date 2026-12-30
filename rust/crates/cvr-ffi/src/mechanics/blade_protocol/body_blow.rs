//! What a blow does to a dead body by what strikes and how hard: how far it moves it, the mark it leaves, what it breaks.
//! And what the hand gets back (`init.lua:4277-4330`): the shake, the blood, the weapon held back a moment.

/// What strikes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    Mantis,
    Katana,
    Knife,
    /// A sword or a machete.
    Sword,
    Axe,
    /// The chainsword.
    Saw,
    Wire,
    /// A one-handed club.
    Club,
    /// A two-handed one.
    Bat,
    Hammer,
    Fist,
    /// The Gorilla Arms.
    StrongFist,
}

/// How a mark looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One line along the edge.
    Cut,
    /// Several, side by side and crooked.
    Torn,
    /// Skin split around the point struck.
    Split,
}
/// The mark a blow leaves on the skin (m).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scar {
    pub shape: Shape,
    pub length: f32,
    pub half_width: f32,
}
/// One line of a mark: from the point struck, half of its length, half its width, the way out of the body.
#[derive(Clone, Copy, Debug)]
pub struct Stroke {
    pub off: [f32; 3],
    pub half: [f32; 3],
    pub half_width: f32,
    pub out: [f32; 3],
}
impl Scar {
    /// The lines of this mark for a weapon lying `along` and going by `motion`; `turn` changes how they lie from one
    /// blow to the next.
    pub fn strokes(self, along: [f32; 3], motion: [f32; 3], turn: u32) -> Vec<Stroke> {
        use super::{cross3, dot3, norm3, sub3, v3_add, v3_mul};
        let back = norm3(v3_mul(motion, -1.0));
        let edge = norm3(along);
        let out = match self.shape {
            Shape::Split => back,
            _ => norm3(sub3(back, v3_mul(edge, dot3(back, edge)))),
        };
        let first = norm3(sub3(edge, v3_mul(out, dot3(edge, out))));
        let across = cross3(out, first);
        // How far each line is beside the first (m), its turn (rad), its share of the length and of the width.
        let spin = (turn % 7) as f32 * 0.9;
        let lines: Vec<(f32, f32, f32, f32)> = match self.shape {
            Shape::Cut => vec![(0.0, 0.0, 1.0, 1.0)],
            Shape::Torn => vec![(0.0, 0.04, 1.0, 1.0), (0.018, -0.13, 0.8, 0.8), (-0.016, 0.17, 0.7, 0.9)],
            Shape::Split => vec![(0.0, spin, 1.0, 1.0), (0.0, spin + 0.95, 0.75, 0.9), (0.0, spin + 2.15, 0.6, 0.8)],
        };
        lines
            .into_iter()
            .map(|(beside, turned, long, wide)| {
                let way = v3_add(v3_mul(first, turned.cos()), v3_mul(across, turned.sin()));
                Stroke { off: v3_mul(across, beside), half: v3_mul(way, 0.5 * self.length * long), half_width: self.half_width * wide, out }
            })
            .collect()
    }
}
/// What becomes of a head struck by something blunt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crush {
    No,
    Crushed,
    Burst,
}

/// The fastest a weapon is counted (m/s).
pub const HARDEST_SWING: f32 = 10.0;
const BOTH_HANDS: f32 = 1.2;
/// The push from which a head is crushed, and from which nothing is left of it.
const CRUSHING: f32 = 22.0;
const BURSTING: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Feel {
    /// Blood left on the blade.
    pub stain: f32,
    /// The hand's shake: how strong, how long (ms).
    pub shake: (f32, f32),
    /// How long the weapon stays behind the hand (s).
    pub brake: f32,
}

impl Arm {
    pub fn edged(self) -> bool {
        !matches!(self, Self::Club | Self::Bat | Self::Hammer | Self::Fist | Self::StrongFist)
    }
    /// The blade stages follow it, and show the blood on it.
    pub fn followed(self) -> bool {
        matches!(self, Self::Mantis | Self::Katana | Self::Knife)
    }
    /// A knife takes no limb off.
    pub fn takes_limbs(self) -> bool {
        self.edged() && self != Self::Knife
    }
    /// What this arm's blow at `speed` (m/s) gives back.
    pub fn feel(self, speed: f32) -> Feel {
        use super::impact::{CORPSE_BLOW_SPEED, MIN_HIT_SPEED};
        let hard = ((speed - MIN_HIT_SPEED) / (CORPSE_BLOW_SPEED - MIN_HIT_SPEED)).clamp(0.0, 1.0);
        let (longest, brake) = match self {
            Self::Katana | Self::Club | Self::Bat | Self::Hammer => (220.0, 0.075),
            Self::Mantis | Self::Knife | Self::Sword | Self::Axe | Self::Saw => (220.0, 0.055),
            Self::Wire => (120.0, 0.0),
            Self::Fist | Self::StrongFist => (90.0, 0.0),
        };
        Feel {
            stain: if self.edged() { 0.48 } else { 0.0 },
            shake: (0.55 + 0.45 * hard, longest * (0.5 + 0.5 * hard)),
            brake,
        }
    }
    /// How much of its speed it passes on: its weight, and how much of it stops on the body instead of going through.
    fn heft(self) -> f32 {
        match self {
            Self::Knife => 0.7,
            Self::Wire => 1.0,
            Self::Fist => 1.2,
            Self::Mantis => 1.8,
            Self::Katana => 2.0,
            Self::Sword => 2.2,
            Self::Club => 2.3,
            Self::Saw => 2.6,
            Self::Axe => 2.8,
            Self::Bat => 3.2,
            Self::StrongFist => 3.6,
            Self::Hammer => 4.2,
        }
    }
    /// How hard this arm's blow at `speed` (m/s) pushes a body. A slow one barely does.
    pub fn push(self, speed: f32, both_hands: bool) -> f32 {
        let speed = speed.min(HARDEST_SWING);
        let full = (speed / super::impact::CORPSE_BLOW_SPEED).min(1.0);
        self.heft() * speed * full * if both_hands { BOTH_HANDS } else { 1.0 }
    }
    /// How thick it is around the line it is followed by (m).
    pub fn girth(self) -> f32 {
        match self {
            Self::Saw | Self::Club => 0.03,
            Self::Bat => 0.035,
            Self::Fist | Self::StrongFist => 0.04,
            Self::Hammer => 0.06,
            _ => 0.0,
        }
    }
    /// The mark it leaves on a limb or on the trunk.
    pub fn scar(self, speed: f32, limb: bool) -> Scar {
        let (shape, length, half_width) = match self {
            Self::Knife => (Shape::Cut, 0.10, 0.0030),
            Self::Mantis => (Shape::Cut, 0.22, 0.0040),
            Self::Katana => (Shape::Cut, 0.27, 0.0045),
            Self::Sword => (Shape::Cut, 0.24, 0.0055),
            Self::Axe => (Shape::Cut, 0.13, 0.0100),
            Self::Wire => (Shape::Cut, 0.24, 0.0018),
            Self::Saw => (Shape::Torn, 0.22, 0.0070),
            Self::Fist => (Shape::Split, 0.025, 0.0030),
            Self::StrongFist => (Shape::Split, 0.065, 0.0080),
            Self::Club => (Shape::Split, 0.055, 0.0065),
            Self::Bat => (Shape::Split, 0.070, 0.0080),
            Self::Hammer => (Shape::Split, 0.085, 0.0110),
        };
        let hard = 0.5 + 0.5 * (speed / 8.0).min(1.0);
        Scar { shape, length: (length * hard).min(if limb { 0.14 } else { 0.30 }), half_width: half_width * hard }
    }
    /// What it does to a head.
    pub fn crushes(self, speed: f32, both_hands: bool) -> Crush {
        match self.push(speed, both_hands) {
            _ if self.edged() => Crush::No,
            p if p >= BURSTING => Crush::Burst,
            p if p >= CRUSHING => Crush::Crushed,
            _ => Crush::No,
        }
    }
    /// The spray a blow of this push raises from flesh besides a cut's, and how long it is let run (s).
    pub fn spray(self, push: f32) -> Option<(&'static str, f32)> {
        const SMALL: &str = "base\\fx\\characters\\_damage\\impacts\\imp_character_flesh_small.effect";
        const LARGE: &str = "base\\fx\\characters\\_damage\\impacts\\imp_character_flesh_large.effect";
        const BLADE: &str = "base\\fx\\characters\\_damage\\impacts\\character_flesh\\melee\\imp_character_flesh_norm_katana.effect";
        const SAW: &str = "base\\fx\\weapons\\melee\\chainsword\\finisher\\w_chainsword_finisher_01.effect";
        match self {
            Self::Saw => Some((SAW, 0.45)),
            Self::Axe if push >= 8.0 => Some((SMALL, 2.0)),
            Self::Wire | Self::Knife => None,
            _ if self.edged() => (push >= 10.0).then_some((BLADE, 2.0)),
            _ if push >= CRUSHING => Some((LARGE, 2.0)),
            _ => (push >= 8.0).then_some((SMALL, 2.0)),
        }
    }
    /// It tears the belly or the chest open.
    pub fn opens_trunk(self, speed: f32) -> bool {
        match self {
            Self::Saw => speed >= 3.0,
            Self::Axe => speed >= 7.0,
            _ => false,
        }
    }
}

/// Whether a hand can have gone from `before` to `speed` (m/s) in one frame: a swing gathers over several, a snap turn
/// or a teleport has it all at once.
pub fn gathered(speed: f32, before: f32) -> bool {
    speed <= 8.0 || before >= speed * 0.25
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snap_turn_is_not_a_blow() {
        assert!(!gathered(22.0, 0.3), "a blade carried round by a snap turn");
        assert!(!gathered(77.0, 2.0), "a teleport");
        // A hard slash at 45 images a second.
        for w in [0.0, 5.0, 11.0, 17.0, 21.0, 14.0, 4.0].windows(2) {
            assert!(gathered(w[1], w[0]), "{w:?}");
        }
    }
    const ALL: [Arm; 12] = [
        Arm::Mantis, Arm::Katana, Arm::Knife, Arm::Sword, Arm::Axe, Arm::Saw, Arm::Wire, Arm::Club, Arm::Bat, Arm::Hammer, Arm::Fist, Arm::StrongFist,
    ];

    #[test]
    fn a_body_moves_by_how_hard_and_with_what_it_is_struck() {
        for arm in ALL {
            assert!(arm.push(2.0, false) < 0.25 * arm.push(5.0, false), "{arm:?}: a tap is not a blow");
            assert!(arm.push(10.0, false) > 1.9 * arm.push(5.0, false), "{arm:?}: twice as fast, twice the push");
            assert_eq!(arm.push(40.0, false), arm.push(10.0, false), "{arm:?}: no arm swings faster");
            assert!(arm.push(8.0, true) > arm.push(8.0, false), "{arm:?}: both hands behind it");
        }
        let order = [Arm::Knife, Arm::Wire, Arm::Fist, Arm::Mantis, Arm::Katana, Arm::Sword, Arm::Saw, Arm::Axe, Arm::Bat, Arm::StrongFist, Arm::Hammer];
        for w in order.windows(2) {
            assert!(w[0].push(6.0, false) < w[1].push(6.0, false), "{:?} pushes less than {:?}", w[0], w[1]);
        }
        // What sent bodies flying: every contact pushed at 28 at least.
        assert!(Arm::Knife.push(6.0, false) < 6.0, "a knife does not throw a body");
        assert!(Arm::Katana.push(2.5, false) < 4.0);
    }

    #[test]
    fn a_head_gives_way_to_a_heavy_weapon_swung_hard() {
        for arm in ALL {
            assert_eq!(arm.crushes(3.0, true), Crush::No, "{arm:?}: a tap");
            assert!(arm.edged() || arm == Arm::Fist || arm.crushes(12.0, true) != Crush::No, "{arm:?}: swung as hard as it goes");
        }
        assert_eq!(Arm::Fist.crushes(12.0, true), Crush::No, "bare knuckles");
        assert_eq!(Arm::Katana.crushes(12.0, true), Crush::No, "a blade cuts");
        assert_eq!(Arm::Bat.crushes(7.5, false), Crush::Crushed);
        assert_eq!(Arm::Hammer.crushes(8.0, true), Crush::Burst);
        assert_eq!(Arm::Club.crushes(6.0, false), Crush::No);
    }

    #[test]
    fn each_kind_of_weapon_leaves_its_own_mark() {
        let trunk = |arm: Arm| arm.scar(6.0, false);
        assert!(trunk(Arm::Katana).length > 1.8 * trunk(Arm::Knife).length, "a long cut and a short one");
        assert!(trunk(Arm::Axe).half_width > 1.5 * trunk(Arm::Katana).half_width, "a chop gapes");
        assert!(trunk(Arm::Wire).half_width < trunk(Arm::Knife).half_width);
        assert_eq!((trunk(Arm::Katana).shape, trunk(Arm::Saw).shape, trunk(Arm::Hammer).shape), (Shape::Cut, Shape::Torn, Shape::Split));
        for arm in ALL {
            let (light, hard, limb) = (arm.scar(1.5, false), arm.scar(9.0, false), arm.scar(9.0, true));
            assert!(light.length < hard.length, "{arm:?}");
            assert!(limb.length <= 0.14 && hard.length <= 0.30, "{arm:?}: no longer than what it is on");
            assert_eq!(hard.shape == Shape::Split, !arm.edged(), "{arm:?}");
        }
    }

    #[test]
    fn a_cut_lies_along_the_edge_and_a_split_around_the_point() {
        use super::super::{dot3, len3};
        // An edge along x going down, and a little along itself.
        let (along, motion) = ([1.0, 0.0, 0.0], [2.0, 0.0, -6.0]);
        let cut = Arm::Katana.scar(6.0, false).strokes(along, motion, 3);
        assert_eq!(cut.len(), 1);
        assert!((cut[0].out[2] - 1.0).abs() < 1e-5 && cut[0].half[1].abs() + cut[0].half[2].abs() < 1e-5, "{cut:?}");
        assert!((2.0 * len3(cut[0].half) - Arm::Katana.scar(6.0, false).length).abs() < 1e-5);
        for (arm, turn) in [(Arm::Saw, 1), (Arm::Hammer, 1), (Arm::Hammer, 2), (Arm::Fist, 5)] {
            // (a fist's "edge" may lie along its own motion)
            for motion in [motion, [6.0, 0.1, 0.0]] {
                let lines = arm.scar(6.0, false).strokes(along, motion, turn);
                assert_eq!(lines.len(), 3, "{arm:?}");
                for l in &lines {
                    assert!((len3(l.out) - 1.0).abs() < 1e-4 && dot3(l.out, l.half).abs() < 1e-4 && len3(l.half) > 0.004, "{arm:?}: {l:?}");
                }
            }
        }
        let first = |turn| Arm::Bat.scar(6.0, false).strokes(along, motion, turn)[0].half;
        assert!(len3(super::super::sub3(first(1), first(2))) > 0.005, "two blows do not leave the same mark");
    }

    #[test]
    fn only_what_tears_opens_a_trunk() {
        for arm in ALL {
            assert_eq!(arm.opens_trunk(12.0), matches!(arm, Arm::Saw | Arm::Axe), "{arm:?}");
            assert!(!arm.opens_trunk(2.0), "{arm:?}");
        }
        assert!(Arm::Saw.opens_trunk(4.0) && !Arm::Axe.opens_trunk(4.0), "an axe must be swung hard");
    }

    #[test]
    fn every_arm_feels_the_body_it_strikes() {
        for arm in ALL {
            let (light, hard) = (arm.feel(1.5), arm.feel(5.0));
            assert!(light.shake.0 >= 0.4 && light.shake.1 >= 40.0, "{arm:?}: {light:?}");
            assert!(hard.shake.0 > light.shake.0 && hard.shake.0 <= 1.0, "{arm:?}: {hard:?}");
            assert_eq!(arm.feel(30.0), hard, "{arm:?}: no more than Blade Protocol's");
        }
    }

    #[test]
    fn a_weapon_is_held_back_by_the_flesh_and_a_fist_is_not() {
        for arm in ALL {
            let brake = arm.feel(4.0).brake;
            let held = !matches!(arm, Arm::Fist | Arm::StrongFist | Arm::Wire);
            assert_eq!(brake > 0.0, held, "{arm:?}");
            assert!(brake <= 0.075, "{arm:?}: the blade must have caught up before the swing ends");
        }
    }

    #[test]
    fn only_a_blade_is_stained() {
        for arm in ALL {
            assert_eq!(arm.feel(4.0).stain > 0.0, arm.edged(), "{arm:?}");
        }
        assert!(Arm::Katana.takes_limbs() && Arm::Sword.takes_limbs() && Arm::Saw.takes_limbs() && !Arm::Knife.takes_limbs() && !Arm::Club.takes_limbs());
    }
}
