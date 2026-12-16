//! Manual draw from empty hands. An equip request can finish after the hands
//! have separated, so keep the initial pinch for this one continuous hold.
use std::sync::atomic::{AtomicU64, Ordering};

static INPUT: AtomicU64 = AtomicU64::new(0);
static REQUEST: AtomicU64 = AtomicU64::new(0);

pub fn cancel() {
    REQUEST.store(0, Ordering::Release);
    INPUT.store(0, Ordering::Release);
}

// Observe physical triggers without consuming either one.
pub fn observe(now: u64, allowed: bool, free: bool, left: bool, right: bool) {
    if !allowed {
        cancel();
        return;
    }
    if !left || !right {
        REQUEST.store(0, Ordering::Release);
    }
    let buttons = u64::from(left) | (u64::from(right) << 1);
    INPUT.store(
        (now << 3) | (u64::from(free) << 2) | buttons,
        Ordering::Release,
    );
}

#[derive(Default)]
pub struct Gesture {
    released: bool,
    start: Option<u64>,
    minimum: Option<f32>,
}
impl Gesture {
    pub fn sample(&mut self, now: u64, mut distance: impl FnMut() -> Option<f32>) -> Option<f32> {
        let bits = INPUT.load(Ordering::Acquire);
        let stamp = bits >> 3;
        self.update(
            now,
            bits & 4 != 0 && stamp <= now && now - stamp <= 85,
            bits & 3,
            &mut distance,
        )
    }
    fn update(
        &mut self,
        now: u64,
        free: bool,
        buttons: u64,
        distance: &mut impl FnMut() -> Option<f32>,
    ) -> Option<f32> {
        if !free || buttons == 0 {
            *self = Self {
                released: free && buttons == 0,
                ..Self::default()
            };
            return None;
        }
        if !self.released {
            return None;
        }
        if buttons != 3 {
            if self.start.is_some() {
                *self = Self::default();
            }
            return None;
        }
        let start = *self.start.get_or_insert(now);
        let Some(span) = distance().filter(|v| v.is_finite() && (0.025..=1.8).contains(v)) else {
            *self = Self::default();
            return None;
        };
        if now < start || now - start > 900 {
            *self = Self::default();
            return None;
        }
        if span <= 0.20 {
            self.minimum = Some(self.minimum.map_or(span, |d| d.min(span)));
        }
        let near = self.minimum?;
        if span - near < 0.035 {
            return None;
        }
        *self = Self::default();
        (span - near <= 0.30).then_some(near)
    }
}
// Bits 0..8 hold the pinch in mm (at most 200), bit 9 marks a drop.
const FROM_DROP: u64 = 1 << 9;
const MAX_WAIT_MS: u64 = 950;

pub fn hands_free(kind: i32, equipped: bool, loose: bool, caught: bool) -> bool {
    !caught && ((kind == 0 && (!equipped || loose)) || kind == 5)
}

pub fn request(now: u64, span: f32, from_drop: bool) {
    REQUEST.store(
        (now << 10) | (u64::from(from_drop) * FROM_DROP) | (span * 1000.).round() as u64,
        Ordering::Release,
    );
}
// A successful handoff clears WEAPON_LOOSE just before the game processes
// the swap. Both triggers belong to this draw until the rig takes it.
pub fn switching_from_drop(now: u64) -> bool {
    drop_request(now).is_some()
}

pub(crate) fn drop_request(now: u64) -> Option<u64> {
    let token = REQUEST.load(Ordering::Acquire);
    (token & FROM_DROP != 0 && now.saturating_sub(token >> 10) <= MAX_WAIT_MS)
        .then_some(token >> 10)
}

// Rebinding the arms can take multiple graph passes. Keep the original pinch
// pending until both wrists agree with tracking on two distinct XR frames.
#[cfg(any(test, feature = "engine"))]
pub(crate) struct DropPose(Option<(u64, u32)>);

#[cfg(any(test, feature = "engine"))]
impl DropPose {
    pub(crate) const NEW: Self = Self(None);

    pub(crate) fn ready(&mut self, token: u64, epoch: u32, errors: [f32; 2], span: f32) -> bool {
        if !errors.iter().all(|&d| d <= 0.30) || !(0.01..2.1).contains(&span) {
            self.0 = None;
            return false;
        }
        let prev = self.0.replace((token, epoch));
        prev.is_some_and(|(id, frame)| id == token && (1..=3).contains(&epoch.wrapping_sub(frame)))
    }
}

fn decode(now: u64, token: u64, input: u64) -> Option<f32> {
    let time = token >> 10;
    let last = input >> 3;
    if input & 3 != 3 || last > now || now - last > 85 || time > now || now - time > MAX_WAIT_MS {
        return None;
    }
    let span = (token & (FROM_DROP - 1)) as f32 * 0.001;
    (0.025..=0.201).contains(&span).then_some(span)
}
pub fn consume(now: u64) -> Option<f32> {
    let token = REQUEST.swap(0, Ordering::AcqRel);
    if token == 0 {
        return None;
    }
    decode(now, token, INPUT.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deliberate_draw_only_once_per_hold() {
        let mut g = Gesture::default();
        let mut sample =
            |now, free, buttons, span| g.update(now, free, buttons, &mut || Some(span));
        assert_eq!(sample(10, false, 3, 0.12), None);
        assert_eq!(sample(20, true, 3, 0.12), None);
        assert_eq!(sample(30, true, 3, 0.32), None);
        assert_eq!(sample(40, true, 0, 0.12), None);
        assert_eq!(sample(50, true, 1, 0.12), None);
        assert_eq!(sample(60, true, 3, 0.14), None);
        assert_eq!(sample(70, true, 3, 0.15), None);
        assert_eq!(sample(80, true, 3, 0.19), Some(0.14));
        assert_eq!(sample(90, true, 3, 0.12), None);
        assert_eq!(sample(100, true, 3, 0.40), None);
    }
    #[test]
    fn reject_cancelled_timed_out_and_untracked() {
        for (t, open, buttons, span) in [
            (25, true, 1, 0.1),
            (25, false, 3, 0.1),
            (25, true, 3, f32::NAN),
            (1000, true, 3, 0.1),
            (30, true, 3, 0.95),
        ] {
            let mut g = Gesture::default();
            g.update(10, true, 0, &mut || None);
            g.update(20, true, 3, &mut || Some(0.1));
            assert!(g.update(t, open, buttons, &mut || Some(span)).is_none());
            assert!(g.update(t + 10, true, 3, &mut || Some(0.3)).is_none());
        }
    }
    #[test]
    fn keep_the_original_pinch_until_the_rig_loads() {
        let mut p = super::super::Pickup::NEW;
        p.resume(0.135);
        p.update(true, 0.48, 0.50, 0.011);
        assert!(p.latched && !p.ready && p.transfer == 1.);
        for _ in 0..11 {
            p.update(true, 0.48, 0.50, 0.011);
        }
        assert!(p.ready);
        p.update(false, 0.48, 0.50, 0.011);
        assert!(!p.latched && !p.ready);
        p.update(true, 0.48, 0.50, 0.011);
        assert!(!p.latched);
    }

    #[test]
    fn drop_draw_preserves_the_pinch_and_requires_free_hands() {
        assert!(hands_free(0, true, true, false));
        assert!(!hands_free(0, true, false, false));
        assert!(!hands_free(0, false, true, true));
        assert!(!hands_free(0, true, true, true));
        assert!(!hands_free(3, false, true, false));
        assert!(hands_free(5, true, false, false));
        let mut gesture = Gesture::default();
        for (now, buttons, span) in [(50, 0, 0.4), (90, 3, 0.13), (140, 3, 0.18)] {
            observe(
                now,
                true,
                hands_free(0, true, true, false),
                buttons == 3,
                buttons == 3,
            );
            let pinch = gesture.sample(now, || Some(span));
            if now == 140 {
                request(now, pinch.unwrap(), true);
            } else {
                assert!(pinch.is_none());
            }
        }
        assert!(switching_from_drop(200));
        observe(420, true, false, true, true);
        assert!((consume(425).unwrap() - 0.13).abs() < 0.001);
        assert!(!switching_from_drop(426));
        request(500, 0.12, true);
        observe(505, true, false, false, true);
        assert!(!switching_from_drop(510));
        assert!(consume(510).is_none());
        request(520, 0.10, true);
        assert!(!switching_from_drop(1471));
        request(1480, 0.10, false);
        assert!(!switching_from_drop(1481));
        cancel();
    }

    #[test]
    fn drop_waits_for_two_recent_tracked_frames_of_the_same_request() {
        let mut pose = DropPose::NEW;
        let ok = [0.08, 0.04];
        assert!(!pose.ready(11, 3, ok, 0.3));
        assert!(!pose.ready(11, 3, ok, 0.3));
        assert!(!pose.ready(11, 7, ok, 0.4));
        assert!(!pose.ready(11, 8, [0.52, 0.04], 0.5));
        assert!(!pose.ready(11, 9, ok, 0.5));
        assert!(!pose.ready(12, 10, ok, 0.6));
        assert!(!pose.ready(12, 11, [0.08, f32::NAN], 0.6));
        assert!(!pose.ready(12, 12, ok, 2.8));
        assert!(!pose.ready(12, 13, ok, 0.7));
        assert!(pose.ready(12, 15, ok, 0.8));
        assert!(!pose.ready(13, u32::MAX, ok, 0.4));
        assert!(pose.ready(13, 0, ok, 0.5));
    }

    #[test]
    fn delayed_equip_requires_continuous_input() {
        let token = 100 << 10 | 140;
        assert!(decode(600, token, 590 << 3 | 3).is_some());
        assert!(decode(600, token, 590 << 3 | 1).is_none());
        assert!(decode(600, token, 150 << 3 | 3).is_none());
        assert!(decode(1200, token, 1200 << 3 | 3).is_none());
    }
}
