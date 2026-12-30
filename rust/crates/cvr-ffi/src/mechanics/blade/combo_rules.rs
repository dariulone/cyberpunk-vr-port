//! The finishing combo of Blade Protocol 0.9.33 (`finisher_combo.lua`, `finisher_gestures.lua`): two thrusts at once
//! open it, every blow does what it looks like, and after enough of them the player ends it their own way. No game
//! call in here: `combo.rs` measures, this decides.

use crate::mechanics::blade_protocol::corpse_cut::V3;
use crate::mechanics::blade_protocol::{dot3, len3, norm3, sub3};

// ------------------------------------------------------------------ The two thrusts that open it

/// What a double thrust asks of each hand. A sword leaves the second hand on the handle: shorter and looser.
struct Ask {
    along: f32,
    far: f32,
    arm: f32,
    straight: f32,
    peak: f32,
    lasts: f64,
    starts: f64,
    ends: f64,
}
const MANTIS: Ask = Ask { along: 0.80, far: 0.24, arm: 0.18, straight: 0.80, peak: 1.6, lasts: 0.260, starts: 0.080, ends: 0.075 };
const SWORD: Ask = Ask { along: 0.68, far: 0.16, arm: 0.12, straight: 0.70, peak: 1.15, lasts: 0.320, starts: 0.135, ends: 0.130 };
/// A hand that pushes, m/s.
const PUSH: f32 = 0.65;
const MOST_GAP: f64 = 0.105;

/// The hands on one image, in the world.
#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub at: f64,
    pub body: V3,
    pub head: V3,
    pub hands: [V3; 2],
}

#[derive(Clone, Copy, Debug)]
struct Stroke {
    begun: f64,
    from: V3,
    head: V3,
    way: V3,
    path: f32,
    peak: f32,
    pushes: u32,
    done: Option<f64>,
}

#[derive(Default)]
pub struct DoubleThrust {
    prior: Option<Pose>,
    strokes: [Option<Stroke>; 2],
}

impl DoubleThrust {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// `toward`: from the player to the enemy. True on the image where both arms have just thrust at them.
    pub fn push(&mut self, now: Pose, toward: V3, sword: bool) -> bool {
        let ask = if sword { &SWORD } else { &MANTIS };
        let Some(old) = self.prior.replace(now) else { return false };
        let dt = now.at - old.at;
        if !(dt > 0.0 && dt <= MOST_GAP) {
            self.strokes = [None; 2];
            return false;
        }
        let walked = sub3(now.body, old.body);
        let head = sub3(now.head, now.body);
        for side in 0..2 {
            let moved = sub3(sub3(now.hands[side], old.hands[side]), walked);
            let far = len3(moved);
            if far > (10.0 * dt as f32).min(0.31) {
                // The tracking jumped.
                self.strokes = [None; 2];
                return false;
            }
            let ahead = dot3(moved, toward);
            let speed = ahead / dt as f32;
            let live = self.strokes[side].take().filter(|s| now.at - s.begun <= ask.lasts);
            let begins = speed >= PUSH && ahead >= ask.along * far;
            let Some(mut s) = live.or_else(|| {
                begins.then(|| Stroke {
                    begun: old.at,
                    from: sub3(old.hands[side], old.body),
                    head: sub3(old.head, old.body),
                    way: toward,
                    path: 0.0,
                    peak: 0.0,
                    pushes: 0,
                    done: None,
                })
            }) else {
                continue;
            };
            let gone = dot3(sub3(sub3(now.hands[side], now.body), s.from), s.way);
            // Someone who leans moves the head too: the arm itself has to stretch.
            let arm = gone - dot3(sub3(head, s.head), s.way);
            s.path += far;
            s.peak = s.peak.max(speed);
            s.pushes += u32::from(speed >= PUSH);
            if ahead < -0.025 || gone <= 0.0 {
                continue;
            }
            let whole = gone >= ask.far && arm >= ask.arm && gone >= ask.straight * s.path && s.peak >= ask.peak && s.pushes >= 2;
            s.done = whole.then(|| s.done.unwrap_or(now.at));
            self.strokes[side] = Some(s);
        }
        let [Some(a), Some(b)] = &self.strokes else { return false };
        let (Some(a_done), Some(b_done)) = (a.done, b.done) else { return false };
        (a.begun - b.begun).abs() <= ask.starts && (a_done - b_done).abs() <= ask.ends
    }
}

// ------------------------------------------------------------------ How far from them

/// Where the combo is played, from the eyes to the chest, m; a sword is a little longer.
const PLACE: f32 = 0.82;
const SWORD_MORE: f32 = 0.08;
/// From here there is no need to go to them, m.
const NEAR: f32 = 1.30;
/// The port does not dash less than this, m.
const SHORTEST: f32 = 0.44;

/// How far to dash, m; none when they are close enough already.
pub fn dash(gap: f32, sword: bool) -> Option<f32> {
    let place = PLACE + if sword { SWORD_MORE } else { 0.0 };
    (gap > NEAR.max(place + SHORTEST)).then_some(gap - place)
}

// ------------------------------------------------------------------ The blows

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Neck,
    Chest,
    Belly,
}

/// The slowest slash, m/s across the blade, and the most of it that may run along the blade.
const SWING: f32 = 1.5;
const MOST_ALONG: f32 = 0.68;

/// Whether the blade, whose tip `moved` over `span` seconds without the player's own walk, is being swung.
pub fn swings(moved: V3, span: f32, blade: V3) -> bool {
    let far = len3(moved);
    let along = dot3(moved, norm3(blade));
    span > 0.0 && along.abs() <= MOST_ALONG * far && (far * far - along * along).max(0.0).sqrt() >= SWING * span
}

/// Which part of them a slash went through, from its height.
pub fn zone(z: f32, neck: f32, chest: f32) -> Zone {
    if z < chest - 0.18 {
        Zone::Belly
    } else if z >= chest + 0.65 * (neck - chest) {
        Zone::Neck
    } else {
        Zone::Chest
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Thrust,
    /// The zone, and the limb the blade crossed.
    Slash(Zone, Option<usize>),
    /// Both blades in, the hands go apart.
    Apart,
    /// Both blades in, the hands go up.
    Up,
}

/// Slower than this a blade moves in the wound, m/s; and how fast the hands go apart.
const TEAR: f32 = 1.0;
const APART: f32 = 0.75;

/// What a hand whose blade is in them does: `moved` over `span` seconds without the player's own walk.
pub fn tear(moved: V3, span: f32, toward: V3, side: usize) -> Option<Act> {
    let far = len3(moved);
    if !(span > 0.0 && far >= TEAR * span) {
        return None;
    }
    if moved[2] >= 0.6 * far {
        return Some(Act::Up);
    }
    let flat = toward[0].hypot(toward[1]).max(1e-4);
    let right = (moved[0] * toward[1] - moved[1] * toward[0]) / flat;
    let out = if side == 1 { right } else { -right };
    (out >= 0.5 * moved[0].hypot(moved[1]) && out >= APART * span).then_some(Act::Apart)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The arms come off.
    Arms,
    /// The belly opens.
    Belly,
    /// The head comes off.
    Head,
    /// The last blow is enough.
    /// With the limb the blow took, if any.
    Blow(Option<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Nothing,
    /// The other hand has to do the same.
    Waiting,
    /// It counts.
    Hit,
    /// It counts, and this limb comes off.
    Cut(usize),
    Final(Ending),
}

/// Blows before the player may end it: `HITS` with Mantis blades, half with a sword.
const HITS: u32 = 6;
/// Blows past that which end it whatever they are.
const TOO_MANY: u32 = 2;
/// The same hand does not strike twice within this, s.
const AGAIN: f64 = 0.16;
/// The two hands of an ending may be this far apart, s.
const TOGETHER: f64 = 0.60;
/// Nothing for this long, or this far away for this long: it is over.
const IDLE: f64 = 8.0;
const AWAY: f32 = 1.5;
const AWAY_FOR: f64 = 0.4;

pub struct Combo {
    needed: u32,
    hits: u32,
    inside: [bool; 2],
    cut: u32,
    struck: [f64; 2],
    waiting: Option<(usize, Act, f64)>,
    progress: f64,
    away: Option<f64>,
}

impl Combo {
    pub fn new(sword: bool, now: f64) -> Self {
        Self {
            needed: if sword { HITS.div_ceil(2) } else { HITS },
            hits: 0,
            inside: [false; 2],
            cut: 0,
            struck: [f64::NEG_INFINITY; 2],
            waiting: None,
            progress: now,
            away: None,
        }
    }

    pub fn hits(&self) -> u32 {
        self.hits
    }

    /// This blade is in them, or no longer.
    pub fn plant(&mut self, side: usize, inside: bool) {
        self.inside[side] = inside;
        if !inside && self.waiting.is_some_and(|(s, ..)| s == side) {
            self.waiting = None;
        }
    }

    /// The player may end it.
    pub fn open(&self) -> bool {
        self.hits >= self.needed
    }

    /// Both blades are in and the player may end it: pulling them apart or up counts.
    pub fn may_tear(&self) -> bool {
        self.open() && self.inside == [true; 2]
    }

    pub fn feed(&mut self, side: usize, act: Act, now: f64) -> Verdict {
        if now - self.struck[side] < AGAIN {
            return Verdict::Nothing;
        }
        let limb = match act {
            Act::Apart | Act::Up => return self.torn(side, act, now),
            Act::Slash(Zone::Neck, _) if self.open() => return Verdict::Final(Ending::Head),
            Act::Slash(_, limb) => limb,
            Act::Thrust => None,
        };
        let limb = limb.filter(|l| self.cut & (1 << l) == 0);
        (self.struck[side], self.progress) = (now, now);
        self.hits += 1;
        if self.hits >= self.needed + TOO_MANY {
            return Verdict::Final(Ending::Blow(limb));
        }
        match limb {
            Some(l) => {
                self.cut |= 1 << l;
                Verdict::Cut(l)
            }
            None => Verdict::Hit,
        }
    }

    fn torn(&mut self, side: usize, act: Act, now: f64) -> Verdict {
        if !self.may_tear() {
            return Verdict::Nothing;
        }
        if self.waiting.is_some_and(|(s, a, at)| s != side && a == act && now - at <= TOGETHER) {
            return Verdict::Final(if act == Act::Apart { Ending::Arms } else { Ending::Belly });
        }
        self.waiting = Some((side, act, now));
        Verdict::Waiting
    }

    /// Why it stops, when it does. `gap`: how far the player went from where the last blow was struck.
    pub fn over(&mut self, gap: f32, now: f64) -> Option<&'static str> {
        if gap > AWAY {
            if now - *self.away.get_or_insert(now) >= AWAY_FOR {
                return Some("away");
            }
        } else {
            self.away = None;
        }
        (now - self.progress >= IDLE).then_some("idle")
    }
}

/// A flinch wears the stun off this long after it, s, although the game still shows it on them.
const WORN: f64 = 1.8;

/// What keeps them from hitting back.
#[derive(Default)]
pub struct Stun {
    shaken: Option<f64>,
}

impl Stun {

    /// They flinched.
    pub fn shake(&mut self, now: f64) {
        self.shaken.get_or_insert(now);
    }

    /// To be put on them again? `still`: the game says it is on them.
    pub fn again(&mut self, still: bool, now: f64) -> bool {
        let due = !still || self.shaken.is_some_and(|at| now - at >= WORN);
        if due {
            self.shaken = None;
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AHEAD: V3 = [0.0, 1.0, 0.0];

    /// Both arms from the chest, one image every 11 ms: how fast each goes, when each starts, how the body and the head
    /// go along.
    fn thrusts(speed: [f32; 2], late: [f64; 2], body: f32, head: f32, sword: bool) -> bool {
        let mut d = DoubleThrust::default();
        (0..40).any(|i| {
            let t = f64::from(i) * 0.011;
            let gone = |s: usize| speed[s] * (t - 0.05 - late[s]).clamp(0.0, 0.20) as f32;
            let walked = body * t as f32;
            let hand = |s: usize| [if s == 0 { -0.2 } else { 0.2 }, 0.2 + gone(s) + walked, 1.3];
            let leaned = head * (t - 0.05).clamp(0.0, 0.20) as f32;
            let pose = Pose { at: 10.0 + t, body: [0.0, walked, 0.0], head: [0.0, walked + leaned, 1.7], hands: [hand(0), hand(1)] };
            d.push(pose, AHEAD, sword)
        })
    }

    #[test]
    fn two_arms_thrusting_together_open_it() {
        assert!(thrusts([2.0, 2.0], [0.0, 0.0], 0.0, 0.0, false));
        assert!(thrusts([2.0, 1.8], [0.0, 0.03], 0.0, 0.0, false));
        assert!(thrusts([1.3, 1.3], [0.0, 0.0], 0.0, 0.0, true));
    }

    #[test]
    fn one_arm_alone_does_not() {
        assert!(!thrusts([2.0, 0.0], [0.0, 0.0], 0.0, 0.0, false));
        assert!(!thrusts([0.0, 2.0], [0.0, 0.0], 0.0, 0.0, true));
    }

    #[test]
    fn one_arm_after_the_other_does_not() {
        assert!(!thrusts([2.0, 2.0], [0.0, 0.11], 0.0, 0.0, false));
        assert!(thrusts([2.0, 2.0], [0.0, 0.11], 0.0, 0.0, true), "the hands on a handle are looser");
        assert!(!thrusts([2.0, 2.0], [0.0, 0.17], 0.0, 0.0, true));
    }

    #[test]
    fn a_soft_push_does_not() {
        assert!(!thrusts([1.4, 1.4], [0.0, 0.0], 0.0, 0.0, false));
        assert!(!thrusts([1.0, 1.0], [0.0, 0.0], 0.0, 0.0, true));
    }

    #[test]
    fn walking_or_leaning_towards_them_does_not() {
        assert!(!thrusts([0.0, 0.0], [0.0, 0.0], 3.0, 0.0, false), "the arms do not move");
        assert!(!thrusts([2.0, 2.0], [0.0, 0.0], 0.0, 1.8, false), "the head goes with the hands");
        assert!(thrusts([2.0, 2.0], [0.0, 0.0], 3.0, 0.0, false), "a thrust while walking is a thrust");
    }

    #[test]
    fn thrusting_somewhere_else_or_a_tracking_jump_does_not() {
        let run = |hand: fn(f32) -> V3| {
            let mut d = DoubleThrust::default();
            (0..30).any(|i| {
                let t = i as f32 * 0.011;
                let h = hand(t);
                d.push(Pose { at: f64::from(t), body: [0.0; 3], head: [0.0, 0.0, 1.7], hands: [h, h] }, AHEAD, false)
            })
        };
        assert!(run(|t| [0.0, 2.0 * t.min(0.2), 1.3]));
        assert!(!run(|t| [2.0 * t.min(0.2), 0.0, 1.3]), "sideways");
        assert!(!run(|t| [0.0, if t > 0.1 { 0.5 } else { 0.0 }, 1.3]), "a jump");
    }

    #[test]
    fn the_dash_ends_at_arms_length() {
        assert_eq!(dash(1.25, false), None);
        assert!((dash(2.0, false).unwrap() - 1.18).abs() < 1e-5);
        assert!((dash(2.0, true).unwrap() - 1.10).abs() < 1e-5);
        assert_eq!(dash(1.33, true), None, "the port refuses a dash under 43 cm");
        assert!(dash(1.31, false).unwrap() >= 0.43);
    }

    #[test]
    fn a_blade_moving_across_itself_swings() {
        let go = |v: V3| swings([v[0] * 0.05, v[1] * 0.05, v[2] * 0.05], 0.05, [0.0, 0.8, 0.0]);
        assert!(go([2.0, 0.0, 0.0]));
        assert!(go([1.8, 1.0, 0.0]), "a slash that also goes in");
        assert!(go([0.0, 0.0, -2.0]), "from above");
        assert!(!go([1.0, 0.0, 0.0]), "a hand taking its place");
        assert!(!go([0.6, 3.0, 0.0]), "a thrust");
        assert!(!go([0.6, -3.0, 0.0]), "pulled out");
        assert!(!swings([0.1, 0.0, 0.0], 0.0, [0.0, 0.8, 0.0]));
    }

    #[test]
    fn the_last_blow_takes_the_limb_it_lands_on() {
        let last = |first: Option<usize>, then: Option<usize>| {
            let mut c = Combo::new(false, 0.0);
            let mut now = 0.0;
            loop {
                now += 0.4;
                let limb = if c.hits() == 0 { first } else if c.hits() == HITS + TOO_MANY - 1 { then } else { None };
                if let Verdict::Final(end) = c.feed(0, Act::Slash(Zone::Chest, limb), now) {
                    return end;
                }
                assert!(now < 20.0);
            }
        };
        assert_eq!(last(None, Some(1)), Ending::Blow(Some(1)));
        assert_eq!(last(None, None), Ending::Blow(None));
        assert_eq!(last(Some(1), Some(1)), Ending::Blow(None), "already off");
    }

    #[test]
    fn the_height_says_the_zone() {
        let at = |z| zone(z, 1.52, 1.35);
        assert_eq!(at(1.55), Zone::Neck);
        assert_eq!(at(1.42), Zone::Chest, "above the chest is not the neck yet");
        assert_eq!(at(1.20), Zone::Chest);
        assert_eq!(at(1.10), Zone::Belly);
    }

    #[test]
    fn pulling_the_blades_apart_or_up_is_told_from_moving_them() {
        let go = |m: V3, side| tear([m[0] * 0.05, m[1] * 0.05, m[2] * 0.05], 0.05, AHEAD, side);
        assert_eq!(go([1.5, 0.0, 0.0], 1), Some(Act::Apart), "the right hand goes right");
        assert_eq!(go([-1.5, 0.0, 0.0], 0), Some(Act::Apart));
        assert_eq!(go([-1.5, 0.0, 0.0], 1), None, "inwards");
        assert_eq!(go([0.2, 0.0, 1.5], 1), Some(Act::Up));
        assert_eq!(go([0.0, 0.0, -1.5], 1), None);
        assert_eq!(go([0.0, -1.5, 0.0], 1), None, "straight out");
        assert_eq!(go([0.6, 0.0, 0.0], 1), None, "moved gently in the wound");
    }

    const CHEST: Act = Act::Slash(Zone::Chest, None);
    const NECK: Act = Act::Slash(Zone::Neck, None);

    /// A combo that already has this many blows, half a second apart, and the time it is.
    fn after(hits: u32, sword: bool) -> (Combo, f64) {
        let mut c = Combo::new(sword, 0.0);
        for i in 0..hits {
            assert_eq!(c.feed(i as usize % 2, CHEST, f64::from(i) * 0.5), Verdict::Hit);
        }
        (c, f64::from(hits) * 0.5)
    }

    #[test]
    fn a_limb_comes_off_once() {
        let mut c = Combo::new(false, 0.0);
        assert_eq!(c.feed(1, Act::Slash(Zone::Chest, Some(0)), 0.0), Verdict::Cut(0));
        assert_eq!(c.feed(1, Act::Slash(Zone::Chest, Some(0)), 0.5), Verdict::Hit);
        assert_eq!(c.feed(1, Act::Slash(Zone::Belly, Some(3)), 1.0), Verdict::Cut(3));
        assert_eq!(c.hits(), 3);
    }

    #[test]
    fn a_hand_does_not_strike_twice_at_once_but_both_may() {
        let mut c = Combo::new(false, 0.0);
        assert_eq!(c.feed(0, CHEST, 1.0), Verdict::Hit);
        assert_eq!(c.feed(0, CHEST, 1.1), Verdict::Nothing);
        assert_eq!(c.feed(1, Act::Thrust, 1.1), Verdict::Hit);
        assert_eq!(c.hits(), 2);
    }

    #[test]
    fn the_neck_ends_it_only_once_enough_blows_landed() {
        let (mut c, now) = after(5, false);
        assert!(!c.open());
        assert_eq!(c.feed(0, NECK, now), Verdict::Hit);
        assert!(c.open());
        assert_eq!(c.feed(1, NECK, now + 0.5), Verdict::Final(Ending::Head));
    }

    #[test]
    fn a_sword_needs_half_as_many() {
        let (mut c, now) = after(3, true);
        assert!(c.open());
        assert_eq!(c.feed(1, NECK, now), Verdict::Final(Ending::Head));
    }

    #[test]
    fn going_on_ends_it_too() {
        let (mut c, now) = after(7, false);
        assert_eq!(c.feed(1, Act::Thrust, now), Verdict::Final(Ending::Blow(None)));
    }

    #[test]
    fn both_blades_in_and_pulled_the_same_way_end_it() {
        for (act, ending) in [(Act::Apart, Ending::Arms), (Act::Up, Ending::Belly)] {
            let (mut c, now) = after(6, false);
            c.plant(0, true);
            assert!(!c.may_tear());
            c.plant(1, true);
            assert!(c.may_tear());
            assert_eq!(c.feed(0, act, now), Verdict::Waiting);
            assert_eq!(c.feed(0, act, now + 0.2), Verdict::Waiting, "the same hand again is not the other one");
            assert_eq!(c.feed(1, act, now + 0.3), Verdict::Final(ending));
        }
    }

    #[test]
    fn hands_that_disagree_or_come_too_late_do_not_end_it() {
        let ready = || {
            let (mut c, now) = after(6, false);
            c.plant(0, true);
            c.plant(1, true);
            (c, now)
        };
        let (mut c, now) = ready();
        assert_eq!(c.feed(0, Act::Apart, now), Verdict::Waiting);
        assert_eq!(c.feed(1, Act::Up, now + 0.1), Verdict::Waiting);
        let (mut c, now) = ready();
        assert_eq!(c.feed(0, Act::Up, now), Verdict::Waiting);
        assert_eq!(c.feed(1, Act::Up, now + 0.7), Verdict::Waiting);
        assert_eq!(c.feed(0, Act::Up, now + 0.9), Verdict::Final(Ending::Belly));
    }

    #[test]
    fn tearing_is_nothing_with_a_blade_out_or_too_early() {
        let (mut c, now) = after(6, false);
        c.plant(0, true);
        assert_eq!(c.feed(0, Act::Up, now), Verdict::Nothing);
        c.plant(1, true);
        assert_eq!(c.feed(0, Act::Up, now), Verdict::Waiting);
        c.plant(0, false);
        assert_eq!(c.feed(1, Act::Up, now + 0.1), Verdict::Nothing);
        let (mut c, now) = after(5, false);
        c.plant(0, true);
        c.plant(1, true);
        assert!(!c.may_tear());
        assert_eq!(c.feed(0, Act::Apart, now), Verdict::Nothing);
    }

    #[test]
    fn someone_struck_is_stunned_again_before_they_hit_back() {
        let mut s = Stun::default();
        assert!(!s.again(true, 30.0), "nobody struck them");
        assert!(s.again(false, 30.0), "lost");
        // The flinch wears it off although the game still shows it.
        s.shake(31.0);
        s.shake(32.5);
        assert!(!s.again(true, 32.7));
        assert!(s.again(true, 32.81), "from the first blow, not the last");
        assert!(!s.again(true, 40.0), "until they are struck again");
        s.shake(40.0);
        assert!(!s.again(true, 40.1));
        assert!(s.again(true, 41.81));
    }

    #[test]
    fn it_stops_when_nothing_happens_or_the_player_leaves() {
        let (mut c, now) = after(2, false);
        assert_eq!(c.over(0.2, now), None);
        assert_eq!(c.over(0.2, now + 7.0), None);
        assert_eq!(c.over(0.2, now + 8.0), Some("idle"));
        let (mut c, now) = after(2, false);
        assert_eq!(c.over(1.8, now), None);
        assert_eq!(c.over(1.2, now + 0.3), None);
        assert_eq!(c.over(1.8, now + 0.5), None, "a new walk away");
        assert_eq!(c.over(1.8, now + 0.95), Some("away"));
    }
}
