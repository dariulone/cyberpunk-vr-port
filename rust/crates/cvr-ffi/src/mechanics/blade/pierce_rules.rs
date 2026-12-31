//! When a katana, a knife or a Mantis blade enters a body, what it costs and when it stays in
//! (`katana_penetration.lua`, Blade Protocol 0.9.33). No game call in here: `pierce.rs` measures, this decides.

use super::pierce::BladeArchetype;
use super::vfx::BodyZone;
use crate::mechanics::blade_protocol::{dot3, len3, norm3, sub3};

/// Above this the hand was not pushing: a tracking jump or a sweep, m/s.
const MAX_TIP_SPEED: f32 = 9.0;
/// An arm is thin: only a straight thrust goes in.
const ARM_ALONG: f32 = 0.72;
const WINDOW: f64 = 0.075;
const MOST_SAMPLES: usize = 8;
const MOST_GAP: f64 = 0.14;
const SPAN: std::ops::RangeInclusive<f32> = 0.018..=0.11;
const DEEP_AFTER: f64 = 0.24;
const TWIST: f32 = 60.0 * std::f32::consts::PI / 180.0;
const TWIST_REARM: f32 = 28.0 * std::f32::consts::PI / 180.0;
const TWIST_AGAIN: f64 = 0.60;
const TWISTS_THAT_HURT: u32 = 2;

/// The blades these rules are for. The axe, the machete and the chainsword keep the port's own.
pub fn ours(arch: BladeArchetype) -> bool {
    matches!(arch, BladeArchetype::Katana | BladeArchetype::Knife | BladeArchetype::Mantis)
}

/// The slowest push that goes in, along the blade, and how straight it must be (cosines).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    pub tip: f32,
    pub wrist: f32,
    pub along: f32,
    pub wrist_along: f32,
}

pub fn gate(arch: BladeArchetype, dead: bool) -> Gate {
    match (arch, dead) {
        (BladeArchetype::Mantis, false) => Gate { tip: 1.10, wrist: 0.70, along: 0.80, wrist_along: 0.70 },
        (BladeArchetype::Mantis, true) => Gate { tip: 0.55, wrist: 0.35, along: 0.80, wrist_along: 0.70 },
        (_, false) => Gate { tip: 0.42, wrist: 0.24, along: 0.62, wrist_along: 0.48 },
        (_, true) => Gate { tip: 0.24, wrist: 0.14, along: 0.54, wrist_along: 0.30 },
    }
}

struct Sample {
    at: f64,
    tip: [f32; 3],
    wrist: Option<[f32; 3]>,
    body: [f32; 3],
}

/// What the tip and the wrist did over the last instants, the player's own walk taken out.
#[derive(Clone, Copy, Debug)]
pub struct Travel {
    pub tip: [f32; 3],
    pub wrist: Option<[f32; 3]>,
    pub span: f32,
}

#[derive(Default)]
pub struct Motion {
    samples: Vec<Sample>,
}

impl Motion {
    pub fn push(&mut self, now: f64, tip: [f32; 3], wrist: Option<[f32; 3]>, body: [f32; 3]) {
        if self.samples.last().is_some_and(|last| now < last.at || now - last.at > MOST_GAP) {
            self.samples.clear();
        }
        self.samples.push(Sample { at: now, tip, wrist, body });
        while self.samples.len() > MOST_SAMPLES || (self.samples.len() > 2 && now - self.samples[0].at > WINDOW) {
            self.samples.remove(0);
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn travel(&self) -> Option<Travel> {
        let (old, new) = (self.samples.first()?, self.samples.last()?);
        let span = (new.at - old.at) as f32;
        if !SPAN.contains(&span) {
            return None;
        }
        let walked = sub3(new.body, old.body);
        Some(Travel {
            tip: sub3(sub3(new.tip, old.tip), walked),
            wrist: old.wrist.zip(new.wrist).map(|(a, b)| sub3(sub3(b, a), walked)),
            span,
        })
    }
}

/// A push that goes in: its speed along the blade and how straight it is.
#[derive(Clone, Copy, Debug)]
pub struct Thrust {
    pub speed: f32,
    pub along: f32,
}

pub fn thrust(gate: Gate, travel: &Travel, axis: [f32; 3]) -> Option<Thrust> {
    let axis = norm3(axis);
    // Speed along the blade and cosine with it; none for something that did not move.
    let measure = |d: [f32; 3]| {
        let far = len3(d);
        (far > 1e-4).then(|| (dot3(d, axis) / travel.span, dot3(d, axis) / far))
    };
    let (speed, along) = measure(travel.tip)?;
    if along < gate.along || speed < gate.tip || speed > MAX_TIP_SPEED {
        return None;
    }
    if let Some((wrist, wrist_along)) = travel.wrist.and_then(measure) {
        if wrist_along < gate.wrist_along || wrist < gate.wrist {
            return None;
        }
    }
    Some(Thrust { speed, along })
}

/// The bodies the game's own list has lost since they were seen are still there.
pub fn recall<T>(found: &mut Vec<(u64, T)>, known: Vec<(u64, T)>) {
    for (eid, body) in known {
        if eid != 0 && found.iter().all(|f| f.0 != eid) {
            found.push((eid, body));
        }
    }
}

pub fn zone_takes(zone: BodyZone, along: f32) -> bool {
    !matches!(zone, BodyZone::LeftArm | BodyZone::RightArm) || along >= ARM_ALONG
}

/// Shorter than this in the body, a blade let go of falls.
pub fn leave_depth(arch: BladeArchetype) -> f32 {
    if arch == BladeArchetype::Knife { 0.05 } else { 0.10 }
}

/// One blow of the held weapon, as a share of its own damage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strike {
    pub scale: f32,
    pub heavy: bool,
}

/// How the blade came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    Drawn,
    /// Torn out sideways, fast.
    Ripped,
    /// The body left, or the hand let go: nobody pulled it.
    Lost,
}

/// What a wound costs from the entry to the way out.
#[derive(Clone, Copy, Debug)]
pub struct Wound {
    knife: bool,
    /// A knife in the belly: lighter, it is meant to be done again.
    belly: bool,
    /// A knife nobody heard: `pierce.rs` ends it on the way out.
    quiet: bool,
    begun: f64,
    first: f32,
    peak: f32,
    deep: bool,
    twisted: bool,
    twists: u32,
    twist_at: f64,
}

impl Wound {
    pub fn new(arch: BladeArchetype, zone: BodyZone, quiet: bool, first: f32, now: f64) -> Self {
        let knife = arch == BladeArchetype::Knife;
        Self {
            knife,
            belly: knife && zone == BodyZone::Abdomen,
            quiet,
            begun: now,
            first,
            peak: first,
            deep: false,
            twisted: false,
            twists: 0,
            twist_at: f64::NEG_INFINITY,
        }
    }

    pub fn entry(&self) -> Option<Strike> {
        (!self.quiet).then_some(Strike { scale: if self.belly { 0.18 } else { 0.35 }, heavy: false })
    }

    /// `twist`: how far the hand turned since the entry. `limit`: where the blade must stop, when something stops it.
    pub fn step(&mut self, depth: f32, twist: f32, limit: Option<f32>, now: f64) -> Option<Strike> {
        self.peak = self.peak.max(depth);
        if twist.abs() <= TWIST_REARM {
            self.twisted = false;
        } else if twist.abs() >= TWIST
            && !self.twisted
            && depth >= if self.knife { 0.06 } else { 0.10 }
            && now - self.twist_at >= TWIST_AGAIN
        {
            self.twisted = true;
            self.twist_at = now;
            self.twists += 1;
            if self.twists <= TWISTS_THAT_HURT && !self.quiet {
                return Some(Strike { scale: 0.9, heavy: true });
            }
        }
        if self.deep || self.quiet || self.belly || now - self.begun < DEEP_AFTER {
            return None;
        }
        let (mark, gain, least) = if self.knife { (0.09, 0.04, 0.05) } else { (0.20, 0.11, 0.08) };
        let stopped = limit.map_or(f32::INFINITY, |l| (l - 0.02_f32).max(least));
        self.deep = depth >= (self.first + gain).max(mark).min(stopped);
        self.deep.then_some(Strike { scale: 0.55, heavy: false })
    }

    pub fn out(&self, how: Out) -> Option<Strike> {
        if how == Out::Lost || self.quiet || self.peak < if self.knife { 0.05 } else { 0.12 } {
            return None;
        }
        Some(match how {
            _ if self.belly => Strike { scale: 0.45, heavy: false },
            Out::Ripped => Strike { scale: 1.5, heavy: true },
            _ => Strike { scale: 1.0, heavy: true },
        })
    }

    pub fn peak(&self) -> f32 {
        self.peak
    }
    pub fn twists(&self) -> u32 {
        self.twists
    }
    pub fn in_belly(&self) -> bool {
        self.belly
    }

    /// Deep enough for a silent knife to kill on the way out.
    pub fn silent_end(&self, how: Out) -> bool {
        self.quiet && how != Out::Lost && self.peak >= 0.05
    }
}

#[cfg(test)]
mod tests {
    use super::BladeArchetype::*;
    use super::*;

    const AHEAD: [f32; 3] = [0.0, 1.0, 0.0];

    /// Tip and wrist at these speeds along the blade, over 50 ms.
    fn push(tip: f32, wrist: f32) -> Travel {
        Travel { tip: [0.0, tip * 0.05, 0.0], wrist: Some([0.0, wrist * 0.05, 0.0]), span: 0.05 }
    }

    fn enters(arch: BladeArchetype, dead: bool, tip: f32, wrist: f32) -> bool {
        thrust(gate(arch, dead), &push(tip, wrist), AHEAD).is_some()
    }

    #[test]
    fn a_calm_push_of_the_arm_goes_into_a_living_body() {
        assert!(enters(Katana, false, 0.45, 0.26));
        assert!(enters(Knife, false, 0.45, 0.26));
        assert!(!enters(Katana, false, 0.40, 0.26), "the tip is too slow");
        assert!(!enters(Katana, false, 0.45, 0.20), "the wrist hardly moves");
    }

    #[test]
    fn a_corpse_the_game_no_longer_lists_still_takes_the_blade() {
        let mut found = vec![(1, "standing"), (2, "just killed")];
        recall(&mut found, vec![(2, "just killed"), (3, "killed a while ago")]);
        assert_eq!(found, [(1, "standing"), (2, "just killed"), (3, "killed a while ago")]);
        recall(&mut found, vec![(0, "no id")]);
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn a_corpse_takes_a_slower_push() {
        assert!(enters(Katana, true, 0.26, 0.16));
        assert!(!enters(Katana, true, 0.22, 0.16));
        assert!(!enters(Katana, false, 0.26, 0.16));
    }

    #[test]
    fn mantis_blades_need_a_real_thrust() {
        assert!(!enters(Mantis, false, 1.0, 0.8));
        assert!(enters(Mantis, false, 1.2, 0.8));
        assert!(!enters(Mantis, true, 0.5, 0.4));
        assert!(enters(Mantis, true, 0.6, 0.4));
    }

    #[test]
    fn a_slash_does_not_go_in() {
        let slash = Travel { tip: [0.10, 0.05, 0.0], wrist: Some([0.02, 0.03, 0.0]), span: 0.05 };
        assert!(thrust(gate(Katana, false), &slash, AHEAD).is_none());
        let hook = Travel { tip: [0.0, 0.10, 0.0], wrist: Some([0.03, 0.013, 0.0]), span: 0.05 };
        assert!(thrust(gate(Katana, false), &hook, AHEAD).is_none(), "the wrist goes sideways");
        let back = Travel { tip: [0.0, -0.10, 0.0], wrist: Some([0.0, -0.05, 0.0]), span: 0.05 };
        assert!(thrust(gate(Katana, true), &back, AHEAD).is_none());
    }

    #[test]
    fn a_tracking_jump_is_not_a_thrust() {
        assert!(!enters(Katana, false, 9.5, 3.0));
        assert!(enters(Katana, false, 8.5, 3.0));
    }

    #[test]
    fn a_wrist_nobody_sees_is_not_held_against_the_thrust() {
        let blind = Travel { wrist: None, ..push(0.6, 0.0) };
        assert!(thrust(gate(Katana, false), &blind, AHEAD).is_some());
        assert!(enters(Katana, false, 0.6, 0.0), "a wrist that did not move at all says nothing");
    }

    #[test]
    fn the_thrust_says_how_fast_and_how_straight() {
        let t = thrust(gate(Katana, false), &Travel { tip: [0.03, 0.04, 0.0], wrist: None, span: 0.05 }, AHEAD).unwrap();
        assert!((t.speed - 0.8).abs() < 1e-4 && (t.along - 0.8).abs() < 1e-4);
    }

    #[test]
    fn an_arm_only_takes_a_straight_thrust() {
        assert!(!zone_takes(BodyZone::LeftArm, 0.70));
        assert!(!zone_takes(BodyZone::RightArm, 0.70));
        assert!(zone_takes(BodyZone::RightArm, 0.73));
        assert!(zone_takes(BodyZone::LeftLeg, 0.63));
        assert!(zone_takes(BodyZone::Chest, 0.63));
    }

    /// `n` images at 90 Hz, everything moving at these speeds along the blade.
    fn walk(m: &mut Motion, from: f64, n: usize, tip: f32, wrist: f32, body: f32) -> f64 {
        let mut now = from;
        for i in 0..n {
            now = from + i as f64 / 90.0;
            let t = (now - from) as f32;
            m.push(now, [0.0, tip * t, 1.0], Some([0.0, wrist * t, 1.0]), [0.0, body * t, 0.0]);
        }
        now
    }

    #[test]
    fn walking_into_someone_is_not_a_thrust() {
        let mut m = Motion::default();
        walk(&mut m, 10.0, 8, 1.5, 1.5, 1.5);
        let t = m.travel().unwrap();
        assert!(len3(t.tip) < 1e-4 && len3(t.wrist.unwrap()) < 1e-4);
    }

    #[test]
    fn the_window_smooths_the_last_instants() {
        let mut m = Motion::default();
        walk(&mut m, 10.0, 20, 0.6, 0.3, 0.0);
        let t = m.travel().unwrap();
        assert!(t.span > 0.05 && t.span <= 0.078, "{}", t.span);
        assert!((t.tip[1] / t.span - 0.6).abs() < 0.01);
        assert!((t.wrist.unwrap()[1] / t.span - 0.3).abs() < 0.01);
    }

    #[test]
    fn a_single_image_or_a_gap_says_nothing() {
        let mut m = Motion::default();
        m.push(10.0, [0.0; 3], None, [0.0; 3]);
        assert!(m.travel().is_none());
        m.push(10.011, [0.0, 0.01, 0.0], None, [0.0; 3]);
        assert!(m.travel().is_none(), "11 ms is one image");
        m.push(10.022, [0.0, 0.02, 0.0], None, [0.0; 3]);
        assert!(m.travel().is_some());
        m.push(10.200, [0.0, 0.90, 0.0], None, [0.0; 3]);
        assert!(m.travel().is_none(), "the hand was lost in between");
        m.push(10.100, [0.0; 3], None, [0.0; 3]);
        assert!(m.travel().is_none(), "the clock went back");
    }

    #[test]
    fn slow_images_still_give_a_thrust() {
        let mut m = Motion::default();
        for i in 0..4 {
            m.push(10.0 + f64::from(i) * 0.09, [0.0, i as f32 * 0.06, 0.0], None, [0.0; 3]);
        }
        let t = m.travel().unwrap();
        assert!((t.span - 0.09).abs() < 1e-4);
        assert!((t.tip[1] - 0.06).abs() < 1e-4);
    }

    #[test]
    fn entering_costs_a_third_of_a_blow() {
        let w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 0.0);
        assert_eq!(w.entry(), Some(Strike { scale: 0.35, heavy: false }));
        let belly = Wound::new(Knife, BodyZone::Abdomen, false, 0.03, 0.0);
        assert_eq!(belly.entry(), Some(Strike { scale: 0.18, heavy: false }));
        let katana_belly = Wound::new(Katana, BodyZone::Abdomen, false, 0.03, 0.0);
        assert_eq!(katana_belly.entry(), Some(Strike { scale: 0.35, heavy: false }));
    }

    #[test]
    fn going_deep_costs_once_and_not_right_after_the_entry() {
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 10.0);
        assert_eq!(w.step(0.30, 0.0, None, 10.10), None, "too soon");
        assert_eq!(w.step(0.18, 0.0, None, 10.30), None, "not deep enough");
        assert_eq!(w.step(0.21, 0.0, None, 10.40), Some(Strike { scale: 0.55, heavy: false }));
        assert_eq!(w.step(0.40, 0.0, None, 10.50), None);
    }

    #[test]
    fn a_long_entry_must_still_go_further_in() {
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.12, 10.0);
        assert_eq!(w.step(0.22, 0.0, None, 10.30), None);
        assert!(w.step(0.24, 0.0, None, 10.40).is_some());
    }

    #[test]
    fn a_blade_stopped_by_a_wall_is_as_deep_as_it_gets() {
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 10.0);
        assert_eq!(w.step(0.13, 0.0, Some(0.16), 10.30), None);
        assert!(w.step(0.145, 0.0, Some(0.16), 10.30).is_some());
    }

    #[test]
    fn a_knife_is_deep_sooner() {
        let mut w = Wound::new(Knife, BodyZone::Chest, false, 0.03, 10.0);
        assert_eq!(w.step(0.08, 0.0, Some(0.18), 10.30), None);
        assert!(w.step(0.095, 0.0, Some(0.18), 10.30).is_some());
        let mut belly = Wound::new(Knife, BodyZone::Abdomen, false, 0.03, 10.0);
        assert_eq!(belly.step(0.17, 0.0, Some(0.18), 10.30), None, "the belly is paid on the way out");
    }

    #[test]
    fn turning_the_wrist_tears_the_wound_twice_at_most() {
        let deg = |d: f32| d.to_radians();
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 10.0);
        assert_eq!(w.step(0.12, deg(50.0), None, 11.0), None);
        assert_eq!(w.step(0.12, deg(-61.0), None, 11.1), Some(Strike { scale: 0.9, heavy: true }));
        assert_eq!(w.step(0.12, deg(-80.0), None, 12.0), None, "still the same turn");
        assert_eq!(w.step(0.12, deg(20.0), None, 12.1), None);
        assert!(w.step(0.12, deg(65.0), None, 12.2).is_some());
        assert_eq!(w.step(0.12, 0.0, None, 13.0), None);
        assert_eq!(w.step(0.12, deg(65.0), None, 14.0), None, "the third one costs nothing");
    }

    #[test]
    fn a_turn_needs_depth_and_a_pause() {
        let deg = |d: f32| d.to_radians();
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 10.0);
        assert_eq!(w.step(0.09, deg(65.0), None, 11.0), None);
        assert!(w.step(0.11, deg(65.0), None, 11.1).is_some(), "the turn counts once the blade is in");
        assert_eq!(w.step(0.11, 0.0, None, 11.2), None);
        assert_eq!(w.step(0.11, deg(65.0), None, 11.3), None, "too soon after the first");
        let mut knife = Wound::new(Knife, BodyZone::Chest, false, 0.03, 10.0);
        assert!(knife.step(0.07, deg(65.0), None, 11.0).is_some());
    }

    #[test]
    fn pulling_the_blade_out_is_the_full_blow() {
        let mut w = Wound::new(Katana, BodyZone::Chest, false, 0.04, 10.0);
        assert_eq!(w.out(Out::Drawn), None, "it hardly went in");
        w.step(0.13, 0.0, None, 10.1);
        w.step(0.01, 0.0, None, 10.2);
        assert_eq!(w.out(Out::Drawn), Some(Strike { scale: 1.0, heavy: true }));
        assert_eq!(w.out(Out::Ripped), Some(Strike { scale: 1.5, heavy: true }));
        assert_eq!(w.out(Out::Lost), None);
    }

    #[test]
    fn a_knife_comes_out_of_the_belly_lightly() {
        let mut w = Wound::new(Knife, BodyZone::Abdomen, false, 0.03, 10.0);
        assert_eq!(w.out(Out::Drawn), None);
        w.step(0.06, 0.0, None, 10.1);
        assert_eq!(w.out(Out::Drawn), Some(Strike { scale: 0.45, heavy: false }));
        let mut chest = Wound::new(Knife, BodyZone::Chest, false, 0.03, 10.0);
        chest.step(0.06, 0.0, None, 10.1);
        assert_eq!(chest.out(Out::Drawn), Some(Strike { scale: 1.0, heavy: true }));
    }

    #[test]
    fn a_silent_knife_says_nothing_until_it_is_drawn() {
        let mut w = Wound::new(Knife, BodyZone::Neck, true, 0.03, 10.0);
        assert_eq!(w.entry(), None);
        assert_eq!(w.step(0.15, 0.0, Some(0.18), 11.0), None);
        assert_eq!(w.step(0.15, 1.2, Some(0.18), 12.0), None);
        assert_eq!(w.out(Out::Drawn), None);
        assert!(w.silent_end(Out::Drawn) && w.silent_end(Out::Ripped));
        assert!(!w.silent_end(Out::Lost));
        assert!(!Wound::new(Knife, BodyZone::Neck, true, 0.03, 10.0).silent_end(Out::Drawn), "3 cm is a scratch");
        let mut loud = Wound::new(Knife, BodyZone::Neck, false, 0.03, 10.0);
        loud.step(0.15, 0.0, None, 11.0);
        assert!(!loud.silent_end(Out::Drawn));
    }

    #[test]
    fn a_blade_stays_when_it_is_in_far_enough() {
        assert_eq!(leave_depth(Katana), 0.10);
        assert_eq!(leave_depth(Knife), 0.05);
    }

    #[test]
    fn the_other_blades_keep_their_own_rules() {
        assert!(ours(Katana) && ours(Knife) && ours(Mantis));
        assert!(!ours(Axe) && !ours(Machete) && !ours(Chainsword));
    }
}
