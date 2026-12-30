//! Whose trigger pull it is while a gun is held: the hybrid blade and the manual reload ask the free hand for nearly the
//! same gesture (trigger, then a sharp pull), so a pull made on the gun stays with the gun until it is let go.
use super::hybrid::{qconj, TRIGGER_RELEASE_THRESH};
use super::{dot3, qrot, sub3};
use crate::mechanics::belt;
use red4ext_abi::handle::Handle;

/// Where the reload's parts are on a gun: along the barrel (m, behind and ahead of the weapon's origin), and how far
/// from it the hand that works them stays (the port's own grips: 0.14 m for a slide, 0.41 m ahead for a pump).
const BEHIND: f32 = 0.25;
const AHEAD: f32 = 0.55;
const AROUND: f32 = 0.22;
/// A pull this soon after the reload gave the hand back is still the reload's (s).
const AFTER_RELOAD: f64 = 0.35;

/// The firearm in the other hand: its pose (the barrel is +Y) and whether both hands grip it.
#[derive(Clone, Copy, Debug)]
pub struct HeldGun {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub two_hand: bool,
}

impl HeldGun {
    pub fn read(weapon: &Handle) -> Option<HeldGun> {
        let p = belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[]).ok()?;
        let rot = belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[]).ok()?;
        let two_hand = belt::native::<bool>("GetVRTwoHandActive", &[]) == Some(true);
        Some(HeldGun { pos: [p[0], p[1], p[2]], rot, two_hand })
    }

    fn worked_by(&self, hand: [f32; 3]) -> bool {
        let mut l = qrot(qconj(self.rot), sub3(hand, self.pos));
        l[1] -= l[1].clamp(-BEHIND, AHEAD);
        dot3(l, l) < AROUND * AROUND
    }
}

#[derive(Default)]
pub struct GunPress {
    mine: bool,
    until: f64,
}

impl GunPress {
    /// Whether the free hand's trigger works the gun and not the blade. `reloading`: the reload owns that hand now.
    pub fn holds(&mut self, trigger: f32, hand: Option<[f32; 3]>, gun: Option<&HeldGun>, reloading: bool, now: f64) -> bool {
        if reloading {
            self.until = now + AFTER_RELOAD;
        }
        if trigger < TRIGGER_RELEASE_THRESH {
            self.mine = false;
        } else if let Some(gun) = gun {
            self.mine |= gun.two_hand || now < self.until || hand.is_some_and(|h| gun.worked_by(h));
        }
        self.mine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    const AWAY: Option<[f32; 3]> = Some([-0.25, 0.40, 1.20]);
    fn gun(two_hand: bool) -> HeldGun {
        HeldGun { pos: [0.25, 0.37, 1.20], rot: LEVEL, two_hand }
    }

    #[test]
    fn a_pump_worked_two_handed_is_the_guns_until_let_go() {
        let mut p = GunPress::default();
        let far = Some([-0.25, 0.77, 1.20]);
        assert!(p.holds(1.0, far, Some(&gun(true)), false, 10.0));
        assert!(p.holds(1.0, far, Some(&gun(false)), false, 10.1), "the grip came apart on the way");
        assert!(!p.holds(0.0, far, Some(&gun(false)), false, 10.2), "let go");
        assert!(!p.holds(1.0, far, Some(&gun(false)), false, 10.3), "a new pull, away from it");
    }

    #[test]
    fn a_slide_or_a_magazine_is_the_guns() {
        for hand in [[0.20, 0.70, 1.16], [0.22, 0.47, 1.02], [0.25, 0.20, 1.25]] {
            let mut p = GunPress::default();
            assert!(p.holds(1.0, Some(hand), Some(&gun(false)), false, 10.0), "{hand:?}");
            assert!(p.holds(1.0, AWAY, Some(&gun(false)), false, 10.1), "the hand came off with the part");
        }
    }

    #[test]
    fn the_zone_turns_with_the_gun() {
        // A quarter turn to the left: the barrel points along -X.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let turned = HeldGun { rot: [0.0, 0.0, h, h], ..gun(false) };
        assert!(GunPress::default().holds(1.0, Some([-0.25, 0.37, 1.20]), Some(&turned), false, 10.0));
        assert!(!GunPress::default().holds(1.0, Some([0.20, 0.70, 1.16]), Some(&turned), false, 10.0));
    }

    #[test]
    fn a_pull_right_after_the_reload_is_still_the_guns() {
        let mut p = GunPress::default();
        p.holds(1.0, AWAY, Some(&gun(false)), true, 10.0);
        assert!(!p.holds(0.0, AWAY, Some(&gun(false)), false, 10.1));
        assert!(p.holds(1.0, AWAY, Some(&gun(false)), false, 10.2));
        assert!(!p.holds(0.0, AWAY, Some(&gun(false)), false, 10.6));
        assert!(!p.holds(1.0, AWAY, Some(&gun(false)), false, 10.7), "long after it");
    }

    #[test]
    fn away_from_the_gun_the_blade_keeps_its_gesture() {
        let mut p = GunPress::default();
        assert!(!p.holds(1.0, AWAY, Some(&gun(false)), false, 10.0));
        assert!(!p.holds(0.2, Some([0.25, 0.5, 1.20]), Some(&gun(true)), false, 10.1), "no pull at all");
        assert!(!p.holds(1.0, Some([0.25, 0.37, 1.20]), None, true, 10.2), "a katana or a knife");
        assert!(!p.holds(1.0, None, Some(&gun(false)), false, 10.6), "a hand not tracked");
    }
}
