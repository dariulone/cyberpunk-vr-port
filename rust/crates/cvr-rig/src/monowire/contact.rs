//! Outbound lead-strand snapshots. No engine handles or queries on the pose worker.
use super::mix;
use crate::wire::{COUNT, REACH, Vec3, dot, finite, length};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const FIRST: usize = 5; // skip the wrist and palm
const GAP: f32 = 0.25;
const SLOTS: usize = 4;
static RECENT: Mutex<[Option<Frame>; SLOTS]> = Mutex::new([None; SLOTS]);

#[derive(Clone, Copy)]
struct Frame {
    epoch: u32,
    sequence: u32,
    side: usize,
    time: Instant,
    reach: f32,
    shown: [Vec3; COUNT],
    raw: [Vec3; COUNT],
}

pub fn publish(
    epoch: u32,
    side: usize,
    sequence: u32,
    reach: f32,
    shown: [Vec3; COUNT],
    raw: [Vec3; COUNT],
) {
    if side >= 2
        || !(0.1..=REACH).contains(&reach)
        || !shown.iter().chain(&raw).copied().all(finite)
    {
        return;
    }
    if let Ok(mut slots) = RECENT.try_lock() {
        slots[epoch as usize % SLOTS] = Some(Frame {
            epoch,
            sequence,
            side,
            time: Instant::now(),
            reach,
            shown,
            raw,
        });
    }
}

pub struct Sweep {
    old: Frame,
    new: Frame,
}

pub fn sweep(side: usize, seq: u32, prev: u32, epoch: u32) -> Option<Sweep> {
    let (a, b) = {
        let q = RECENT.try_lock().ok()?;
        (q[prev as usize % SLOTS]?, q[epoch as usize % SLOTS]?)
    };
    if (a.epoch, b.epoch) != (prev, epoch) || (b.side, b.sequence) != (side, seq) {
        return None;
    }
    Sweep::between(a, b, Instant::now())
}

fn distance2(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let d = b - a;
    let u = (dot(p - a, d) / dot(d, d).max(1e-10)).clamp(0., 1.);
    let delta = p - mix(a, b, u);
    dot(delta, delta)
}

fn bounds(p: [Vec3; 4]) -> [[f32; 2]; 3] {
    let mut b = [[f32::INFINITY, f32::NEG_INFINITY]; 3];
    for v in p {
        for (r, x) in b.iter_mut().zip([v.x, v.y, v.z]) {
            r[0] = r[0].min(x);
            r[1] = r[1].max(x);
        }
    }
    b
}

#[derive(Clone, Copy, Debug)]
pub struct Contact {
    pub from: Vec3,
    pub to: Vec3,
    #[cfg(test)]
    gap: f32,
}

impl Sweep {
    fn between(old: Frame, new: Frame, now: Instant) -> Option<Self> {
        if old.side != new.side
            || old.sequence != new.sequence
            || !(1..SLOTS as u32).contains(&new.epoch.wrapping_sub(old.epoch))
            || new.time.checked_duration_since(old.time)? > Duration::from_millis(50)
            || now.checked_duration_since(new.time)? > Duration::from_millis(60)
            || length(new.raw[0] - old.raw[0]) > 0.45
        {
            return None;
        }
        Some(Self { old, new })
    }

    // Only spend scene queries where swept bounds can come within the tolerance.
    pub fn segment(&self, i: usize) -> Option<[Vec3; 4]> {
        let first = super::visible_start(&self.new.shown);
        if first != super::visible_start(&self.old.shown) || !(first..COUNT - 1).contains(&i) {
            return None;
        }
        let p = [
            self.old.shown[i],
            self.old.shown[i + 1],
            self.new.shown[i],
            self.new.shown[i + 1],
        ];
        let motion = length(p[2] - p[0]).max(length(p[3] - p[1]));
        if !(0.001..=0.85).contains(&motion) || length(p[1] - p[0]).max(length(p[3] - p[2])) < 0.001
        {
            return None;
        }
        let b = bounds(p);
        for j in 0..COUNT - 1 {
            let r = bounds([
                self.old.raw[j],
                self.old.raw[j + 1],
                self.new.raw[j],
                self.new.raw[j + 1],
            ]);
            if (0..3).all(|k| b[k][1] + GAP >= r[k][0] && r[k][1] + GAP >= b[k][0]) {
                return Some(p);
            }
        }
        None
    }

    // The overlap time and strand fraction are from the game's actual NPC hit shapes.
    // GAP compares two curves at that time. It never inflates a target or the attack.
    pub fn contact(
        &self,
        i: usize,
        hit: [f32; 4],
        mut clear: impl FnMut(Vec3, Vec3) -> bool,
    ) -> Option<Contact> {
        let [t, u, _, valid] = hit;
        if valid != 1. || !(0.0..=1.0).contains(&t) || !(0.0..=1.0).contains(&u) {
            return None;
        }
        let [a, b, c, d] = self.segment(i)?;
        let from = mix(a, b, u);
        let to = mix(c, d, u);
        if length(to - from) < 0.001 {
            return None;
        }
        let point = mix(from, to, t);
        let raw = |k: usize| mix(self.old.raw[k], self.new.raw[k], t);
        let anchor = raw(0);
        if length(point - anchor) > self.old.reach.min(self.new.reach) {
            return None;
        }
        let mut min2 = f32::INFINITY;
        let mut prev = anchor;
        for j in 1..COUNT {
            let p = raw(j);
            min2 = min2.min(distance2(point, prev, p));
            prev = p;
        }
        if min2 > GAP * GAP {
            return None;
        }
        let mut open = |a: Vec3, b: Vec3| length(b - a) < 0.0001 || clear(a, b);
        if !open(anchor, point) || !open(from, point) {
            return None;
        }
        // Trace the connected prefix up to the exact contact. Ignore zero-length
        // seam rings and never examine the continuation beyond the contact.
        let first = super::visible_start(&self.new.shown);
        prev = if first == FIRST {
            anchor
        } else {
            mix(self.old.shown[first], self.new.shown[first], t)
        };
        for j in first..=i {
            let p = mix(self.old.shown[j], self.new.shown[j], t);
            if !open(prev, p) {
                return None;
            }
            prev = p;
        }
        if !open(prev, point) {
            return None;
        }
        Some(Contact {
            from,
            to,
            #[cfg(test)]
            gap: min2.sqrt(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::v3;

    fn fixture(gap: f32) -> Sweep {
        let start = Instant::now();
        let frame = |epoch, dx| {
            let raw = std::array::from_fn(|i| v3(dx, i as f32 * 0.1, 1.3));
            let shown =
                std::array::from_fn(|i| v3(dx + gap, i.saturating_sub(FIRST) as f32 * 0.1, 1.3));
            Frame {
                epoch,
                time: start + Duration::from_millis(11 * u64::from(epoch)),
                sequence: 5,
                side: 1,
                reach: 5.,
                raw,
                shown,
            }
        };
        let latest = frame(2, 0.12);
        Sweep::between(frame(1, -0.12), latest, latest.time).unwrap()
    }
    const HIT: [f32; 4] = [0.5, 0.4, 0.05, 1.];
    fn wall(height: f32) -> impl Fn(Vec3, Vec3) -> bool {
        move |a, b| {
            let t = (1.03 - a.y) / (b.y - a.y);
            !(0.0..=1.0).contains(&t) || mix(a, b, t).z > height
        }
    }

    #[test]
    fn exact_shape_and_simultaneous_distance() {
        let s = fixture(0.25);
        let hit = s.contact(29, HIT, wall(0.9)).unwrap();
        assert!((hit.gap - 0.25).abs() < 0.00001);
        // Earlier positions of the visible line are close to later positions of
        // the solver here. The distance at the actual contact is still too large.
        assert!(fixture(0.251).contact(29, HIT, wall(0.9)).is_none());
        for miss in [[0.; 4], [1.1, 0., 0., 1.], [0.2, f32::NAN, 0., 1.]] {
            assert!(
                s.contact(29, miss, |_, _| panic!("missing overlap"))
                    .is_none()
            );
        }
    }

    #[test]
    fn check_both_hand_ray_and_wire_prefix() {
        let mut s = fixture(0.16);
        assert!(s.contact(29, HIT, wall(0.9)).is_some());
        assert!(s.contact(29, HIT, wall(3.)).is_none());
        for f in [&mut s.old, &mut s.new] {
            f.shown[15].z = 0.6;
            f.shown[16].z = 0.65;
        }
        // The hand ray clears the counter but the visible strand dips through it.
        assert!(s.contact(29, HIT, wall(0.9)).is_none());
        for f in [&mut s.old, &mut s.new] {
            f.shown[15].z = 2.4;
            f.shown[16].z = 2.4;
        }
        // The strand clears this higher wall but the hand ray does not.
        assert!(s.contact(29, HIT, wall(1.6)).is_none());
        assert!(s.contact(29, HIT, |_, _| false).is_none());
        // A wall further along the wire does not hide an earlier contact.
        assert!(s.contact(10, HIT, wall(3.)).is_some());
    }

    #[test]
    fn reject_jump_seam_and_out_of_reach() {
        let mut s = fixture(0.15);
        assert!(s.segment(FIRST - 1).is_none() && s.segment(COUNT - 1).is_none());
        for f in [&mut s.old, &mut s.new] {
            f.shown[21] = f.shown[20];
        }
        assert!(s.segment(20).is_none());
        s.new.shown[25].y += 1.;
        assert!(s.segment(25).is_none());
        s.new.reach = 2.0;
        assert!(s.contact(29, HIT, wall(0.)).is_none());
    }

    #[test]
    fn no_invisible_segment_from_the_hand_to_the_diagonal() {
        let mut s = fixture(0.1);
        for f in [&mut s.old, &mut s.new] {
            let hand = f.raw[0];
            f.shown[5..12].fill(hand);
        }
        assert!((5..12).all(|j| s.segment(j).is_none()));
        assert!(s.segment(12).is_some());
        assert!(
            s.contact(11, HIT, |_, _| panic!("invisible segment"))
                .is_none()
        );
        assert!(s.contact(29, HIT, wall(3.)).is_none());
        assert!(s.contact(29, HIT, wall(0.9)).is_some());
    }

    #[test]
    fn stale_or_unrelated_samples_cannot_bridge() {
        let s = fixture(0.12);
        let (a, b) = (s.old, s.new);
        let late = Duration::from_millis(80);
        for f in [
            Frame { epoch: 1, ..b },
            Frame { epoch: 6, ..b },
            Frame { side: 0, ..b },
            Frame { sequence: 6, ..b },
            Frame {
                time: b.time + late,
                ..b
            },
        ] {
            assert!(Sweep::between(a, f, f.time).is_none());
        }
        assert!(Sweep::between(a, b, b.time + late).is_none());
        assert!(Sweep::between(b, a, b.time).is_none());
    }
}
