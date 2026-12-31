//! Katana held where the hands really are (`katana_drop.lua::second/slide/homeGrip/pass`, `init.lua::updateSupport`):
//! second hand on the handle or on the blade, trigger slide along the sword, return to the home grip, hand to hand.
//! No game call in here: `katana.rs` reads the poses, this decides, `sword_pair.rs` moves the arms.

use super::balance::{
    apart, grip_center, grip_frame, grip_gap, grip_mirror, grip_point, grip_section, grip_settle, grip_slide, grip_support,
    qinv, qnlerp, reference_slot, BladeHold, PalmFrame, Pose, SurfaceDesc, KNIFE_GRIP, SWORD_GRIP,
};
use super::{dot3, len3, qmul, qrot, sub3, v3_add};
use cvr_rig::vrik::sword_pair::PairState;

const GRIP_ON: f32 = 0.60;
const GRIP_OFF: f32 = 0.40;
const GRIP_FREE: f32 = 0.15;
const GRIP_SETTLE: f64 = 0.05;

pub type Fit<'a> = &'a dyn Fn(usize, &BladeHold) -> Option<BladeHold>;

/// What the free hand and the sword look like this frame.
pub struct SecondInput<'a> {
    pub now: f64,
    pub lead: usize,
    pub grip: f32,
    /// Free palm, world.
    pub palm: Option<[f32; 3]>,
    /// Sword, world.
    pub blade: Option<Pose>,
    /// Sword seen from the free wrist bone.
    pub raw: Option<Pose>,
    pub frame: Option<PalmFrame>,
    /// Raw controllers, world.
    pub controllers: [Option<[f32; 3]>; 2],
    pub slide: Option<usize>,
    pub blocked: bool,
    pub fit: Fit<'a>,
}

/// Order for `sword_pair::set_sword_pair`: the free wrist seen from the lead wrist, and both contacts.
#[derive(Clone, Copy, Debug)]
pub struct PairOrder {
    pub at: [f32; 3],
    pub turn: [f32; 4],
    pub first: [f32; 3],
    pub second: [f32; 3],
    pub moved: bool,
}

const SECOND: f32 = 0.11;
const SECOND_OFF: f32 = 0.42;
const CONTACT_GRACE: f64 = 0.09;
const REACH_TIME: f64 = 0.24;

struct Sliding {
    side: usize,
    time: f64,
    delta: [f32; 3],
    axis: [f32; 3],
    total: f32,
    active: bool,
}

struct Retry {
    at: f64,
    blade: bool,
    t: f32,
}

struct Returning {
    last: f64,
    pose: Option<BladeHold>,
    from: Option<[f32; 4]>,
    start: Option<f64>,
    done: bool,
}

#[derive(Default)]
pub struct SwordHold {
    /// The sword in the lead hand, seen from its wrist bone.
    pub held: Option<BladeHold>,
    /// The same sword in the second hand.
    pub other: Option<BladeHold>,
    pub other_closed: bool,
    /// `(side, amplitude, milliseconds)` to play once.
    pub pulse: Option<(usize, f32, f32)>,
    support_at: Option<f64>,
    approach_at: Option<f64>,
    sliding: Option<Sliding>,
    retry: Option<Retry>,
    retried: bool,
    returning: Option<Returning>,
}

impl SwordHold {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn free_second(&mut self) {
        self.other = None;
        self.support_at = None;
        self.approach_at = None;
        self.sliding = None;
        self.retry = None;
        self.retried = false;
    }

    /// `katana_drop.lua::second`: the free hand closes on the handle or on the blade, right where it is.
    pub fn second(&mut self, i: &SecondInput<'_>) -> Option<PairOrder> {
        let free = 1 - i.lead;
        let was = self.other_closed;
        self.other_closed = i.grip >= if was { GRIP_OFF } else { GRIP_ON };
        let recent = self.other.is_some()
            && self.support_at.is_some_and(|t| i.now >= t && i.now - t <= 0.075);
        let held = self.held.filter(|h| h.surface.is_some());
        let Some(held) = held.filter(|_| !i.blocked && self.other_closed && (i.palm.is_some() || recent)) else {
            self.free_second();
            return None;
        };
        let Some(blade) = i.blade else {
            if !recent {
                self.other = None;
                self.approach_at = None;
            }
            return None;
        };
        if let Some(palm) = i.palm {
            self.support_at = Some(i.now);
            if let Some(o) = self.other {
                let at = grip_point(&SWORD_GRIP, o.t);
                let mut away = len3(sub3(palm, v3_add(blade.p, qrot(blade.q, at))));
                // Near the limit, judge the hollow of the hand rather than its wrist.
                if away > SECOND_OFF - 0.16 {
                    if let Some(raw) = i.raw {
                        away = len3(sub3(grip_center(&o), v3_add(raw.p, qrot(raw.q, at))));
                    }
                }
                if away > SECOND_OFF {
                    self.other = None;
                    self.sliding = None;
                    self.retry = None;
                    return None;
                }
            }
        }
        if self.other.is_none() {
            self.other = Some(self.take_second(i, free, was, held.t)?);
        }
        let moved = self.slide(i.lead, i.slide.filter(|_| i.palm.is_some()), i.now, blade.q, i.controllers);
        let (held, other) = (self.held?, self.other?);
        let pair = held.pose.join(other.pose.invert());
        Some(PairOrder { at: pair.p, turn: pair.q, first: grip_center(&held), second: grip_center(&other), moved })
    }

    fn take_second(&mut self, i: &SecondInput<'_>, free: usize, was: bool, lead_t: f32) -> Option<BladeHold> {
        // A fist closed just before contact counts for 180 ms. One closed far from the sword is never attracted.
        let near = self.approach_at.is_some_and(|t| i.now >= t && i.now - t <= 0.18);
        if self.retry.as_ref().is_some_and(|r| i.now < r.at || i.now - r.at > 0.32) {
            self.retry = None;
        }
        if was && !near && self.retry.is_none() {
            return None;
        }
        let (raw, frame) = (i.raw?, i.frame?);
        let (gap, on_blade) = grip_gap(raw.p, raw.q, frame.c, &SWORD_GRIP)?;
        if self.retry.as_ref().is_some_and(|r| i.now - r.at < 0.045 || gap > 0.085 || r.blade != on_blade) {
            return None;
        }
        if gap > SECOND && gap <= 0.18 {
            if !was {
                self.approach_at = Some(i.now);
            }
            return None;
        }
        self.approach_at = None;
        if gap > SECOND {
            return None;
        }
        let o = grip_support(frame, raw, &SWORD_GRIP, lead_t, on_blade)?;
        if self.retry.as_ref().is_some_and(|r| (o.t - r.t).abs() > 0.09) {
            return None;
        }
        self.retry = None;
        let o = (i.fit)(free, &o).filter(|f| f.surface.is_some_and(|s| s.side == free))?;
        // Both wrists seen from the sword: a hold that goes through it, or too far, would twist the wrist.
        let (shift, turn) = apart(raw.invert(), o.pose.invert());
        (shift <= 0.18 && turn <= 75.0).then_some(o)
    }

    /// The other controller is the reference: moving both hands, or walking, is not sliding.
    fn slide(
        &mut self,
        lead: usize,
        side: Option<usize>,
        now: f64,
        q: [f32; 4],
        controllers: [Option<[f32; 3]>; 2],
    ) -> bool {
        let hands = side.and_then(|s| Some((s, controllers[s]?, controllers[1 - s]?)));
        let (Some((side, a, b)), Some(held), Some(other)) = (hands, self.held, self.other) else {
            self.sliding = None;
            return false;
        };
        let (mut moving, fixed) = if side == lead { (held, other) } else { (other, held) };
        let axis = qrot(q, qrot(grip_section(&moving, &SWORD_GRIP).q, [0.0, 0.0, 1.0]));
        let delta = sub3(a, b);
        let Some(s) = self.sliding.as_mut().filter(|s| {
            s.side == side
                && now > s.time
                && now - s.time <= 0.10
                && len3(sub3(delta, s.delta)) <= 0.12
                && dot3(axis, s.axis) >= 0.65
        }) else {
            self.sliding = Some(Sliding { side, time: now, delta, axis, total: 0.0, active: false });
            return false;
        };
        let limit = (((now - s.time) * 1.1) as f32).min(0.025);
        s.total += dot3(sub3(delta, s.delta), v3_add(axis, s.axis)) * 0.5;
        s.delta = delta;
        s.axis = axis;
        s.time = now;
        if s.total.abs() < if s.active { 0.0015 } else { 0.009 } {
            return false;
        }
        let step = s.total.clamp(-limit, limit);
        s.total = 0.0;
        if !grip_slide(&mut moving, Some(&fixed), step) {
            return false;
        }
        if !s.active {
            s.active = true;
            self.pulse = Some((side, 0.16, 18.0));
        }
        if side == lead {
            self.held = Some(moving);
        } else {
            self.other = Some(moving);
        }
        true
    }

    /// The arms could not reach: let go, and take the same place again without a new click, once.
    pub fn retry_support(&mut self, now: f64) {
        self.retry = self
            .other
            .filter(|o| o.surface.is_some() && !self.retried)
            .map(|o| Retry { at: now, blade: o.blade, t: o.t });
        self.retried = true;
        self.other = None;
        self.sliding = None;
    }

    /// `katana_drop.lua::homeGrip`: one hand on the sword, trigger pulled, the grip goes back under the guard.
    /// A short full press is enough; the grip has to stay closed. Returns `(trigger reserved, sword moved)`.
    pub fn home_grip(
        &mut self,
        side: usize,
        now: f64,
        trigger: f32,
        grip: f32,
        locked: bool,
        home: &dyn Fn(f32) -> Option<BladeHold>,
    ) -> (bool, bool) {
        let state = self.returning.take().filter(|s| now > s.last && now - s.last <= 0.10);
        let ours = self.held.filter(|h| !h.blade && h.surface.is_some_and(|s| s.side == side));
        let Some(mut h) = ours else { return (false, false) };
        let under_way = state.as_ref().is_some_and(|s| s.pose.is_some() && s.start.is_some() && !s.done);
        if locked || self.other.is_some() || grip < GRIP_OFF || trigger < 0.35 && !under_way {
            return (false, false);
        }
        let goal = SWORD_GRIP.palm.min(h.guard_max.unwrap_or(SWORD_GRIP.high));
        let mut s = match state {
            Some(s) => s,
            None => {
                if trigger < 0.45 {
                    return (false, false);
                }
                let pose = home(goal);
                let turn = pose.is_some_and(|p| {
                    h.reversed || qmul(qinv(h.pose.q), p.pose.q)[3].abs() < 0.999_95
                });
                if !turn && (goal - h.t).abs() < 0.004 {
                    return (false, false);
                }
                Returning { last: now, pose, from: turn.then_some(h.pose.q), start: None, done: false }
            }
        };
        let dt = (now - s.last) as f32;
        s.last = now;
        if trigger >= 0.60 {
            s.start = s.start.or(Some(now));
        }
        let Some(start) = s.start.filter(|t| !s.done && now - t >= 0.07) else {
            self.returning = Some(s);
            return (true, false);
        };
        let most = (0.70 * dt).min(0.025);
        let step = (goal - h.t).clamp(-most, most);
        let mut moved = grip_slide(&mut h, None, step);
        let mut u = 1.0f32;
        if let (Some(from), Some(pose)) = (s.from, s.pose) {
            u = (((now - start - 0.07) / 0.23) as f32).clamp(0.0, 1.0);
            let c = grip_center(&h);
            h.pose.q = qnlerp(from, pose.pose.q, u * u * (3.0 - 2.0 * u));
            h.pose.p = sub3(c, qrot(h.pose.q, grip_point(&SWORD_GRIP, h.t)));
            moved = true;
        }
        if (goal - h.t).abs() < 1e-5 && u >= 1.0 {
            s.done = true;
            if let Some(pose) = s.pose {
                h.pose.q = pose.pose.q;
                h.surface = pose.surface;
                h.reversed = false;
                h.pose.p = sub3(grip_center(&pose), qrot(h.pose.q, grip_point(&SWORD_GRIP, h.t)));
            }
            self.pulse = Some((side, 0.21, 24.0));
        }
        self.held = Some(h);
        self.returning = Some(s);
        (true, moved)
    }

    /// The lead hand opens while the second one holds: the sword is now in that one, where it already was.
    pub fn pass(&mut self) -> bool {
        let Some(o) = self.other.filter(|o| o.surface.is_some()) else { return false };
        self.clear();
        self.held = Some(o);
        true
    }
}

/// Centre and axes of a palm closed on a handle, from the calibrated hilt of that hand (`blade_hand.lua::frame`).
pub fn palm_frame(side: usize, fit: Fit<'_>) -> Option<PalmFrame> {
    let seed = BladeHold {
        pose: reference_slot(side),
        t: SWORD_GRIP.palm,
        reversed: false,
        blade: false,
        guard_max: None,
        surface: None,
        local_knife: false,
        follow_slot: false,
    };
    grip_frame(fit(side, &seed)?.pose, &SWORD_GRIP)
}

/// Two hands on the sword: the trigger says which one slides. Letting a grip go stays a pass or a drop.
pub fn choose_slide(was: Option<usize>, lead: usize, touching: bool, triggers: [f32; 2], grips: [f32; 2]) -> Option<usize> {
    if !touching || grips.iter().any(|&g| g < GRIP_OFF) {
        return None;
    }
    [lead, 1 - lead].into_iter().find(|&s| {
        triggers[s] >= if was == Some(s) { 0.38 } else { 0.60 } && triggers[1 - s] < 0.35
    })
}

#[derive(Clone, Copy)]
pub struct LinkInput {
    pub now: f64,
    /// Answer of the arm solver, or nothing when no order was given.
    pub status: Option<PairState>,
    pub free_closed: bool,
    pub grips: [f32; 2],
    pub lead: usize,
    pub busy: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkOut {
    pub close_fingers: bool,
    /// The second hand really holds the sword: it may keep it alone.
    pub receiver: bool,
    pub touched: bool,
    pub lost: bool,
}

/// `init.lua::updateSupport`: what the arm solver's answer means for the fingers and for passing the sword.
#[derive(Default)]
pub struct PairLink {
    contact_at: Option<f64>,
    confirmed_at: Option<f64>,
    reaching_at: Option<f64>,
    seated: bool,
}

impl PairLink {
    pub fn judge(&mut self, i: LinkInput) -> LinkOut {
        let mut out = LinkOut::default();
        let Some(status) = i.status else {
            *self = Self::default();
            return out;
        };
        self.seated = status == PairState::Seated;
        if self.seated || status == PairState::Sliding && self.contact_at.is_some() {
            out.touched = self.contact_at.is_none();
            self.contact_at = Some(i.now);
            if self.seated {
                self.confirmed_at = Some(i.now);
            }
            self.reaching_at = None;
        } else if status != PairState::Sliding {
            let since = *self.reaching_at.get_or_insert(i.now);
            if i.now - since > REACH_TIME {
                *self = Self::default();
                out.lost = true;
                return out;
            }
        }
        let fresh = |t: Option<f64>| t.is_some_and(|t| i.now >= t && i.now - t <= CONTACT_GRACE);
        let grace = fresh(self.contact_at);
        // The arm pose is one frame late while the lead hand opens: its last confirmed contact still counts.
        let releasing = grace
            && fresh(self.confirmed_at)
            && !i.busy
            && i.grips[i.lead] < GRIP_OFF
            && i.grips[1 - i.lead] >= GRIP_OFF
            && matches!(status, PairState::Sliding | PairState::Moving | PairState::NoPose);
        out.close_fingers = (self.seated || grace) && i.free_closed;
        out.receiver = (self.seated || releasing) && i.free_closed;
        out
    }

    pub fn touching(&self, now: f64) -> bool {
        self.seated || self.contact_at.is_some_and(|t| now >= t && now - t < 0.10)
    }
}

/// What opening the lead hand does to the sword.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// The second hand is on its way: nothing falls yet.
    Held,
    /// The hand may still be closing again.
    Wait,
    /// The second hand holds the sword and keeps it.
    Pass,
    Fall,
}

/// Asked while the lead grip is below `GRIP_OFF`, `since` seconds after it went there (`katana_drop.lua::watch`).
pub fn lead_opens(grip: f32, since: f64, paired: bool, receiver: bool) -> Opening {
    if paired && !receiver {
        Opening::Held
    } else if grip > GRIP_FREE && since < GRIP_SETTLE {
        Opening::Wait
    } else if receiver {
        Opening::Pass
    } else {
        Opening::Fall
    }
}

/// `katana_drop.lua::choose`: a loose sword is held by the hand that takes it, the way round it takes it.
pub fn pickup(side: usize, raw: Pose, frame: PalmFrame, fit: Fit<'_>) -> Option<BladeHold> {
    let h = grip_settle(frame, raw, &SWORD_GRIP, true, false)?;
    fit(side, &h).filter(|h| h.surface.is_some())
}

pub use cvr_rig::vrik::cyberware_natives::armed_left;

/// The hand that has the weapon, for what the hands may touch and take. `slot` is where the game keeps it all the while.
pub fn holder(loose: bool, carry: i32, slot: Option<i32>) -> Option<i32> {
    match carry {
        _ if loose => None,
        0 | 1 => Some(carry),
        _ => slot,
    }
}

/// Whether an armed throw keeps the trigger from turning the knife. Not in the hand that aims for the game: its trigger
/// is both, a click turns the knife and a hold aims.
pub fn aim_keeps_trigger(aiming: bool, side: usize, native: usize) -> bool {
    aiming && side == native
}

/// `katana_drop.lua::choose`: a knife is held by the hand that takes it, the way round it takes it. The short handle
/// has one place for each. `seat`: the knife seen from the wrist the game armed, as the game holds it.
pub fn pickup_knife(side: usize, armed: usize, raw: Pose, seat: Pose) -> Option<BladeHold> {
    let f = grip_frame(seat, &KNIFE_GRIP)?;
    let f = if side == armed { f } else { grip_mirror(f) };
    let mut h = grip_settle(f, raw, &KNIFE_GRIP, true, false)?;
    h.t = if h.reversed { KNIFE_GRIP.back } else { KNIFE_GRIP.palm };
    h.pose.p = sub3(f.c, qrot(h.pose.q, grip_point(&KNIFE_GRIP, h.t)));
    Some(if side == armed { h } else { knife_in_hand(side, h) })
}

/// A knife held by the hand the game did not arm: it goes with that hand's slot, and the fingers close on its handle.
pub fn knife_in_hand(side: usize, mut h: BladeHold) -> BladeHold {
    let at = h.pose.join(grip_section(&h, &KNIFE_GRIP));
    h.follow_slot = true;
    h.surface = (0.025..=0.16).contains(&len3(at.p)).then(|| SurfaceDesc {
        pose: reference_slot(side).within(at),
        side,
        code: 2,
        half: [0.014, 0.014, 0.085],
    });
    h
}

#[cfg(test)]
mod tests {
    use super::super::balance::{fit_hilt, hilt_anchor, home_hilt_pose, Q_ID};
    use super::*;

    const DT: f64 = 1.0 / 90.0;

    fn fit(side: usize, h: &BladeHold) -> Option<BladeHold> {
        // The curved blade needs the finger solver of the game: keep the hold, only mark whose hand it is.
        let mut out = fit_hilt(side, h, grip_section(h, &SWORD_GRIP));
        if h.blade {
            out.pose = h.pose;
            out.blade = true;
            out.t = h.t;
        }
        Some(out)
    }

    /// The sword as the free wrist sees it when its palm is `off` metres away from section `t`.
    fn seen(side: usize, t: f32, off: f32) -> Pose {
        let f = palm_frame(side, &fit).expect("palm frame");
        let q = hilt_anchor(side).q;
        let away = qrot(q, [off, 0.0, 0.0]);
        Pose { p: sub3(v3_add(f.c, away), qrot(q, grip_point(&SWORD_GRIP, t))), q }
    }

    fn carrying(t: f32) -> SwordHold {
        SwordHold { held: Some(home_hilt_pose(1, t)), ..Default::default() }
    }

    struct Hand {
        now: f64,
        t: f32,
        off: f32,
        grip: f32,
        slide: Option<usize>,
        controllers: [Option<[f32; 3]>; 2],
        blocked: bool,
    }

    impl Hand {
        fn at(t: f32, off: f32, grip: f32) -> Self {
            Hand { now: 1.0, t, off, grip, slide: None, controllers: [Some([0.0; 3]); 2], blocked: false }
        }
        fn show(&self, h: &mut SwordHold) -> Option<PairOrder> {
            let blade = Pose { p: [0.0; 3], q: Q_ID };
            h.second(&SecondInput {
                now: self.now,
                lead: 1,
                grip: self.grip,
                palm: Some(v3_add(grip_point(&SWORD_GRIP, self.t), [self.off, 0.0, 0.0])),
                blade: Some(blade),
                raw: Some(seen(0, self.t, self.off)),
                frame: palm_frame(0, &fit),
                controllers: self.controllers,
                slide: self.slide,
                blocked: self.blocked,
                fit: &fit,
            })
        }
    }

    #[test]
    fn the_hand_that_has_the_blade_is_the_one_that_holds() {
        assert_eq!(holder(false, -1, Some(1)), Some(1), "as the game says");
        assert_eq!(holder(false, 0, Some(1)), Some(0), "passed to the left hand");
        assert_eq!(holder(false, 1, Some(0)), Some(1), "a left-handed player's, passed to the right");
        assert_eq!(holder(true, -1, Some(1)), None, "on the ground, or in a wall: both hands are free");
        assert_eq!(holder(false, -1, None), None);
    }

    #[test]
    fn a_click_turns_the_knife_in_either_hand() {
        assert!(aim_keeps_trigger(true, 1, 1), "the other trigger aims: this one throws");
        assert!(!aim_keeps_trigger(false, 1, 1));
        // The game aims with the trigger of this very hand: a click is a click.
        assert!(!aim_keeps_trigger(true, 0, 1) && !aim_keeps_trigger(true, 1, 0));
    }

    #[test]
    fn second_hand_closes_below_the_lead_hand_without_crossing_it() {
        let mut h = carrying(-0.055);
        assert!(Hand::at(-0.10, 0.02, 0.0).show(&mut h).is_none(), "an open hand holds nothing");
        let order = Hand::at(-0.10, 0.02, 1.0).show(&mut h).expect("the closed hand takes the handle");
        let o = h.other.expect("second hold");
        assert!(!o.blade);
        assert!(o.t <= h.held.unwrap().t - 0.08 + 1e-4, "at {}", o.t);
        // The two contacts named to the arm solver are the two hands' sections of one rigid sword.
        let rail = sub3(v3_add(order.at, qrot(order.turn, order.second)), order.first);
        assert!((len3(rail) - (h.held.unwrap().t - o.t)).abs() < 1e-3);
    }

    #[test]
    fn second_hand_can_hold_the_blade_itself() {
        let mut h = carrying(-0.055);
        assert!(Hand::at(0.40, 0.01, 1.0).show(&mut h).is_some());
        let o = h.other.unwrap();
        assert!(o.blade && (o.t - 0.40).abs() < 0.02, "{} {}", o.blade, o.t);
    }

    #[test]
    fn a_fist_closed_far_away_is_never_pulled_onto_the_sword() {
        let mut h = carrying(-0.055);
        assert!(Hand::at(-0.15, 0.40, 1.0).show(&mut h).is_none());
        let mut near = Hand::at(-0.15, 0.02, 1.0);
        near.now += 0.30;
        assert!(near.show(&mut h).is_none(), "already closed: open it and close it again");
        near.now += DT;
        near.grip = 0.0;
        assert!(near.show(&mut h).is_none());
        near.now += DT;
        near.grip = 1.0;
        assert!(near.show(&mut h).is_some());
    }

    #[test]
    fn a_fist_closed_just_before_contact_still_takes_the_sword() {
        let mut h = carrying(-0.055);
        assert!(Hand::at(-0.15, 0.15, 1.0).show(&mut h).is_none());
        let mut later = Hand::at(-0.15, 0.03, 1.0);
        later.now += 0.12;
        assert!(later.show(&mut h).is_some());
    }

    #[test]
    fn opening_or_leaving_or_climbing_frees_the_second_hand() {
        for case in 0..3 {
            let mut h = carrying(-0.055);
            let mut hand = Hand::at(-0.15, 0.02, 1.0);
            assert!(hand.show(&mut h).is_some());
            hand.now += DT;
            match case {
                0 => hand.grip = 0.2,
                1 => hand.off = 0.60,
                _ => hand.blocked = true,
            }
            assert!(hand.show(&mut h).is_none(), "case {case}");
            assert!(h.other.is_none(), "case {case}");
        }
    }

    #[test]
    fn trigger_slides_the_second_hand_and_stops_one_fist_from_the_other() {
        let mut h = carrying(-0.055);
        let mut hand = Hand::at(-0.19, 0.02, 1.0);
        assert!(hand.show(&mut h).is_some());
        let start = h.other.unwrap().t;
        hand.slide = Some(0);
        let mut z = 0.0;
        for _ in 0..90 {
            hand.now += DT;
            z += 0.005;
            hand.controllers[0] = Some([0.0, 0.0, z]);
            assert!(hand.show(&mut h).is_some());
        }
        let end = h.other.unwrap().t;
        assert!(end > start + 0.03, "{start} -> {end}");
        assert!((end - (h.held.unwrap().t - 0.08)).abs() < 2e-3, "stopped at {end}");
    }

    #[test]
    fn both_hands_moving_together_do_not_slide() {
        let mut h = carrying(-0.055);
        let mut hand = Hand::at(-0.19, 0.02, 1.0);
        assert!(hand.show(&mut h).is_some());
        let start = h.other.unwrap().t;
        hand.slide = Some(0);
        for i in 1..60 {
            hand.now += DT;
            let p = Some([0.0, 0.0, i as f32 * 0.01]);
            hand.controllers = [p, p];
            assert!(hand.show(&mut h).is_some());
        }
        assert!((h.other.unwrap().t - start).abs() < 1e-5);
    }

    #[test]
    fn holding_the_trigger_alone_brings_the_hand_back_under_the_guard() {
        let mut h = carrying(-0.18);
        let home = |t: f32| Some(home_hilt_pose(1, t));
        let mut now = 1.0;
        let mut any = false;
        for _ in 0..90 {
            let (reserved, moved) = h.home_grip(1, now, 1.0, 1.0, false, &home);
            assert!(reserved, "the trigger belongs to the sword while the hand moves");
            any |= moved;
            now += DT;
        }
        assert!(any);
        assert!((h.held.unwrap().t - (-0.055)).abs() < 1e-3, "{}", h.held.unwrap().t);
    }

    #[test]
    fn a_short_full_press_is_enough_but_a_half_press_or_an_open_hand_does_nothing() {
        let home = |t: f32| Some(home_hilt_pose(1, t));
        for (press, grip, goal) in [(1.0, 1.0, -0.055), (0.5, 1.0, -0.18), (1.0, 0.0, -0.18)] {
            let mut h = carrying(-0.18);
            assert!(h.home_grip(1, 1.0, press, 1.0, false, &home).0);
            for i in 1..90 {
                h.home_grip(1, 1.0 + f64::from(i) * DT, 0.0, grip, false, &home);
            }
            assert!((h.held.unwrap().t - goal).abs() < 1e-3, "press {press} grip {grip}: {}", h.held.unwrap().t);
        }
    }

    #[test]
    fn passing_gives_the_sword_to_the_hand_that_already_holds_it() {
        let mut h = carrying(-0.055);
        assert!(!h.pass(), "nobody to give it to");
        assert!(Hand::at(-0.15, 0.02, 1.0).show(&mut h).is_some());
        let o = h.other.unwrap();
        assert!(h.pass());
        let now_held = h.held.unwrap();
        assert_eq!(now_held.surface.unwrap().side, 0);
        assert!((now_held.t - o.t).abs() < 1e-6 && h.other.is_none());
    }

    #[test]
    fn a_lost_second_hand_comes_back_without_a_new_click_but_only_once_and_briefly() {
        let mut h = carrying(-0.055);
        let mut hand = Hand::at(-0.15, 0.02, 1.0);
        assert!(hand.show(&mut h).is_some());
        h.retry_support(hand.now);
        hand.now += 0.02;
        assert!(hand.show(&mut h).is_none(), "too early");
        hand.now += 0.05;
        assert!(hand.show(&mut h).is_some());
        h.retry_support(hand.now);
        hand.now += 0.07;
        assert!(hand.show(&mut h).is_none(), "one retry per closing");
    }

    #[test]
    fn trigger_picks_the_sliding_hand_only_when_both_hands_hold() {
        assert_eq!(choose_slide(None, 1, true, [0.7, 0.0], [1.0, 1.0]), Some(0));
        assert_eq!(choose_slide(None, 1, true, [0.0, 0.7], [1.0, 1.0]), Some(1));
        assert_eq!(choose_slide(None, 1, true, [0.5, 0.0], [1.0, 1.0]), None);
        assert_eq!(choose_slide(Some(0), 1, true, [0.5, 0.0], [1.0, 1.0]), Some(0));
        assert_eq!(choose_slide(None, 1, true, [0.7, 0.7], [1.0, 1.0]), None);
        assert_eq!(choose_slide(None, 1, true, [0.7, 0.0], [1.0, 0.2]), None);
        assert_eq!(choose_slide(None, 1, false, [0.7, 0.0], [1.0, 1.0]), None);
    }

    fn link(now: f64, status: Option<PairState>, grips: [f32; 2]) -> LinkInput {
        LinkInput { now, status, free_closed: grips[0] >= 0.4, grips, lead: 1, busy: false }
    }

    #[test]
    fn fingers_close_on_contact_and_an_unreachable_hand_is_dropped_after_a_quarter_second() {
        let mut l = PairLink::default();
        assert_eq!(l.judge(link(1.0, Some(PairState::Moving), [1.0, 1.0])), LinkOut::default());
        let hit = l.judge(link(1.1, Some(PairState::Seated), [1.0, 1.0]));
        assert!(hit.close_fingers && hit.touched && hit.receiver && !hit.lost);
        assert!(!l.judge(link(1.11, Some(PairState::Seated), [1.0, 1.0])).touched, "one pulse per contact");
        assert!(l.judge(link(1.15, Some(PairState::Reach), [1.0, 1.0])).close_fingers, "one late frame keeps the fist");
        assert!(!l.judge(link(1.30, Some(PairState::Reach), [1.0, 1.0])).close_fingers);
        assert!(l.judge(link(1.45, Some(PairState::Reach), [1.0, 1.0])).lost);
    }

    #[test]
    fn the_sword_changes_hands_only_after_a_confirmed_contact() {
        let mut l = PairLink::default();
        assert!(!l.judge(link(1.0, Some(PairState::Moving), [1.0, 0.0])).receiver);
        l.judge(link(1.1, Some(PairState::Seated), [1.0, 1.0]));
        assert!(l.judge(link(1.15, Some(PairState::Moving), [1.0, 0.1])).receiver, "the lead hand just opened");
        assert!(!l.judge(link(1.25, Some(PairState::Moving), [1.0, 0.1])).receiver, "contact is too old");
    }

    #[test]
    fn opening_the_lead_hand_drops_the_sword_unless_the_second_hand_has_it() {
        assert_eq!(lead_opens(0.05, 0.0, false, false), Opening::Fall, "one hand, wide open");
        assert_eq!(lead_opens(0.30, 0.01, false, false), Opening::Wait);
        assert_eq!(lead_opens(0.30, 0.06, false, false), Opening::Fall);
        assert_eq!(lead_opens(0.05, 1.0, true, false), Opening::Held, "the second hand is still arriving");
        assert_eq!(lead_opens(0.30, 0.01, true, true), Opening::Wait);
        assert_eq!(lead_opens(0.05, 0.0, true, true), Opening::Pass);
    }

    #[test]
    fn either_hand_picks_the_sword_up_where_it_closes_and_the_way_round_it_closes() {
        for side in 0..2 {
            let f = palm_frame(side, &fit).unwrap();
            let h = pickup(side, seen(side, -0.12, 0.03), f, &fit).expect("held");
            assert_eq!(h.surface.unwrap().side, side);
            assert!(!h.reversed && !h.blade);
            assert!((h.t + 0.12).abs() < 0.01, "side {side} at {}", h.t);
            // Blade down: half a turn around the palm.
            let up = seen(side, -0.12, 0.0);
            let q = qmul(up.q, [1.0, 0.0, 0.0, 0.0]);
            let down = Pose { p: sub3(f.c, qrot(q, grip_point(&SWORD_GRIP, -0.12))), q };
            assert!(pickup(side, down, f, &fit).expect("held").reversed, "side {side}");
        }
    }

    #[test]
    fn the_hand_that_carries_the_sword_is_the_armed_one() {
        assert!(!armed_left(false, -1) && armed_left(true, -1));
        assert!(armed_left(false, 0), "right-handed, sword passed to the left hand");
        assert!(!armed_left(true, 1), "left-handed, sword passed to the right hand");
    }

    /// The knife as the wrist of `side` sees it, `off` metres from the middle of its palm and `turn` rad out of line.
    fn knife_seen(side: usize, back: bool, off: f32, turn: f32) -> (Pose, PalmFrame) {
        let f = grip_frame(reference_slot(1), &KNIFE_GRIP).expect("palm");
        let f = if side == 1 { f } else { grip_mirror(f) };
        let up = if side == 1 { reference_slot(1).q } else { qmul(reference_slot(1).q, [1.0, 0.0, 0.0, 0.0]) };
        let q = if back { qmul(up, [1.0, 0.0, 0.0, 0.0]) } else { up };
        let q = qmul(q, [(turn * 0.5).sin(), 0.0, 0.0, (turn * 0.5).cos()]);
        let c = v3_add(f.c, [off, 0.0, 0.0]);
        (Pose { p: sub3(c, qrot(q, grip_point(&KNIFE_GRIP, -0.02))), q }, f)
    }

    #[test]
    fn a_knife_stays_in_the_hand_that_takes_it() {
        for armed in [1usize, 0] {
            let other = 1 - armed;
            for back in [false, true] {
                let (raw, f) = knife_seen(other, back, 0.03, 0.2);
                let h = pickup_knife(other, armed, raw, reference_slot(armed)).expect("the other hand takes it");
                let on = h.surface.expect("its fingers close");
                assert!(h.follow_slot && on.side == other && on.code == 2);
                assert_eq!(h.reversed, back);
                let at = v3_add(h.pose.p, qrot(h.pose.q, grip_point(&KNIFE_GRIP, h.t)));
                assert!(len3(sub3(at, f.c)) < 1e-4, "the handle is in the palm");
                assert!(dot3(qrot(h.pose.q, [0.0, 0.0, 1.0]), f.a).abs() > 0.9999, "along the fist");
            }
        }
    }

    #[test]
    fn the_armed_hand_takes_a_knife_back_where_the_game_holds_it() {
        let (raw, _) = knife_seen(1, false, 0.02, -0.15);
        let h = pickup_knife(1, 1, raw, reference_slot(1)).expect("hold");
        assert!(!h.follow_slot && !h.reversed && h.surface.is_none());
        let (raw, _) = knife_seen(1, true, 0.02, -0.15);
        let h = pickup_knife(1, 1, raw, reference_slot(1)).expect("hold");
        assert!(!h.follow_slot && h.reversed, "the way round the hand found it");
    }
}
