//! 1:1 Rust port of Blade Protocol VR (`0.9.33 / d0aad66`) `climb_ik.hpp` + `climb_bridge.cpp`
//! hand/arm support constraints:
//! - `WipeStop`: body-space wrist surface stop (knife cloth wipe & blade balance palm/fingertip brace),
//!   80 ms lease, 10 cm cap, preserving PhysHands wall pushback.
//! - `HandleGrip` + `within_twist`: stuck-blade regrip wrist lock during extraction (0.42 m reach cap,
//!   <= 85 deg wrist twist guard).
//! - `PairedWrist`, `align_support`, `contact_reached`, `seat_arm` (with unreachable `final_goal` pre-check).
//! - `SupportTimeline` (100 ms monotonic thread-safe approach across animation worker threads).
//! - `SwordPair` + `PairState` + `seat_sword` (dual-arm shared-workspace 5-iteration reach projection
//!   with zero bone scaling, short-handle damping, 120 deg flip guard, 105 deg twist guard, atomic rollback)
//!   + post-FK `confirm_support()` verifying both support wrist arrival and real lead-to-support transform.

#![allow(unsafe_op_in_unsafe_fn, static_mut_refs, clippy::too_many_arguments)]

use super::env::*;
use super::MAX_BONES;
use super::{body_frame_read, br, put4};

unsafe extern "C" {
    static g_menuModeValue: i32;
}
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::Mutex;

pub const COMMAND_LIFE_MS: u64 = 250;
pub const ARRIVAL_MS: u64 = 100;
const WIPE_LEASE_MS: u64 = 80;
const WIPE_MAX_M: f32 = 0.10;

// ---------------------------------------------------------------------------
// Math helpers (matching `climb_ik.hpp` / `playback.hpp` exact conventions)
// ---------------------------------------------------------------------------

#[inline]
pub fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
pub fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn mul3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

#[inline]
pub fn qinv(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

#[inline]
pub fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

#[inline]
pub fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let t = mul3(cross3(u, v), 2.0);
    add3(add3(v, mul3(t, q[3])), cross3(u, t))
}

#[inline]
pub fn unit_rotation(mut q: [f32; 4]) -> Option<[f32; 4]> {
    let norm = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !norm.is_finite() || !(0.5..=1.5).contains(&norm) {
        return None;
    }
    let inv = 1.0 / norm.sqrt();
    for k in &mut q {
        *k *= inv;
    }
    Some(q)
}

#[inline]
pub fn nlerp_quat(from: [f32; 4], mut to: [f32; 4], w: f32) -> [f32; 4] {
    let dot = from[0] * to[0] + from[1] * to[1] + from[2] * to[2] + from[3] * to[3];
    if dot < 0.0 {
        for c in &mut to {
            *c = -*c;
        }
    }
    let mut r = [
        from[0] + (to[0] - from[0]) * w,
        from[1] + (to[1] - from[1]) * w,
        from[2] + (to[2] - from[2]) * w,
        from[3] + (to[3] - from[3]) * w,
    ];
    let n = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2] + r[3] * r[3]).sqrt();
    if n > 1e-6 {
        for c in &mut r {
            *c /= n;
        }
        r
    } else {
        from
    }
}

/// Exact 1:1 `climb_ik::turnBetween(from, to)`.
pub fn turn_between(from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    let squared = dot3(from, from) * dot3(to, to);
    if !(squared > 1e-10) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let axis = cross3(from, to);
    let w = squared.sqrt() + dot3(from, to);
    let norm = len3(axis).hypot(w);
    if norm > 1e-6 {
        return [axis[0] / norm, axis[1] / norm, axis[2] / norm, w / norm];
    }
    let ortho_hint = if from[0].abs() > from[1].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let other = cross3(from, ortho_hint);
    let other_len = len3(other);
    if other_len > 1e-6 {
        [other[0] / other_len, other[1] / other_len, other[2] / other_len, 0.0]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

// ---------------------------------------------------------------------------
// Core geometry structs (1:1 `climb_ik.hpp`)
// ---------------------------------------------------------------------------

/// `climb_ik::WipeStop`: model-space wrist stop preserving PhysHands wall pushback.
#[derive(Clone, Copy, Debug, Default)]
pub struct WipeStop {
    pub side: i32,
    pub until: u64,
    pub delta: [f32; 3],
}

impl WipeStop {
    pub const EMPTY: Self = Self {
        side: -1,
        until: 0,
        delta: [0.0; 3],
    };

    pub fn set(&mut self, hand: i32, now: u64, offset: [f32; 3]) -> bool {
        *self = Self::EMPTY;
        let size = len3(offset);
        if !(0..=1).contains(&hand) || !finite3(offset) || !(size > 0.0001 && size < 1.0) {
            return false;
        }
        let scale = (WIPE_MAX_M / size).min(1.0);
        *self = Self {
            side: hand,
            until: now.saturating_add(WIPE_LEASE_MS),
            delta: mul3(offset, scale),
        };
        true
    }

    pub fn target(&self, hand: i32, now: u64, raw: [f32; 3], stopped: [f32; 3]) -> Option<[f32; 3]> {
        if hand != self.side || now >= self.until || !finite3(raw) || !finite3(stopped) {
            return None;
        }
        let mut movement = self.delta;
        // Preserve wall pushback already applied by PhysHands (`climb_ik.hpp:45-48`).
        let shift = sub3(stopped, raw);
        let square = dot3(shift, shift);
        let deeper = dot3(movement, shift);
        if square > 0.008 * 0.008 && deeper < 0.0 {
            movement = sub3(movement, mul3(shift, deeper / square));
        }
        if len3(movement) < 0.0001 {
            return None;
        }
        Some(add3(stopped, movement))
    }
}

/// `climb_ik::HandleGrip`: wrist pose relative to the handle/blade when stuck.
#[derive(Clone, Copy, Debug, Default)]
pub struct HandleGrip {
    pub origin: [f32; 3],
    pub turn: [f32; 4],
    pub ready: bool,
}

impl HandleGrip {
    pub fn capture(
        &mut self,
        handle: [f32; 3],
        weapon: [f32; 4],
        wrist: [f32; 3],
        rotation: [f32; 4],
    ) -> bool {
        self.ready = false;
        let (Some(w), Some(h)) = (unit_rotation(weapon), unit_rotation(rotation)) else {
            return false;
        };
        let gap = len3(sub3(wrist, handle));
        if !(gap > 0.015 && gap < 0.17) {
            return false;
        }
        let back = qinv(w);
        self.origin = qrot(back, sub3(wrist, handle));
        self.turn = qmul(back, h);
        self.ready = true;
        true
    }

    pub fn set(&mut self, wrist: [f32; 3], rotation: [f32; 4]) -> bool {
        self.ready = false;
        let Some(h) = unit_rotation(rotation) else {
            return false;
        };
        if !finite3(wrist) || len3(wrist) > 1.1 {
            return false;
        }
        self.origin = wrist;
        self.turn = h;
        self.ready = true;
        true
    }

    pub fn resolve(&self, handle: [f32; 3], weapon: [f32; 4]) -> Option<([f32; 3], [f32; 4])> {
        let w = unit_rotation(weapon)?;
        if !self.ready || !finite3(handle) {
            return None;
        }
        let wrist = add3(handle, qrot(w, self.origin));
        let rot = qmul(w, self.turn);
        Some((wrist, rot))
    }
}

/// `climb_ik::withinTwist`: rejects excessive wrist twist (> 85 deg) vs real controller during pull.
#[inline]
pub fn within_twist(target: [f32; 4], reference: [f32; 4], min_cos_half: f32) -> bool {
    let (Some(a), Some(b)) = (unit_rotation(target), unit_rotation(reference)) else {
        return false;
    };
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    dot.abs() >= min_cos_half
}

pub const DEFAULT_MIN_TWIST_COS_HALF: f32 = 0.737; // cos(85° / 2)

/// `climb_ik::contactReached`: <= 10 mm and <= 8 deg (`cos(4°) = 0.997564`).
#[inline]
pub fn contact_reached(
    target: [f32; 3],
    goal: [f32; 4],
    wrist: [f32; 3],
    turn: [f32; 4],
) -> bool {
    let (Some(a), Some(b)) = (unit_rotation(goal), unit_rotation(turn)) else {
        return false;
    };
    if !finite3(target) || !finite3(wrist) || !(len3(sub3(target, wrist)) <= 0.010) {
        return false;
    }
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    dot.abs() >= 0.997_564
}

/// `climb_ik::PairedWrist`: support hand tracking / smooth arrival for 1-arm support poses.
#[derive(Clone, Copy, Debug)]
pub struct PairedWrist {
    pub offset: [f32; 3],
    pub relative: [f32; 4],
    pub armed: i32,
    pub stamp: u64,
    pub since: u64,
    pub seated: bool,
}

impl Default for PairedWrist {
    fn default() -> Self {
        Self {
            offset: [0.0; 3],
            relative: [0.0, 0.0, 0.0, 1.0],
            armed: -1,
            stamp: 0,
            since: 0,
            seated: false,
        }
    }
}

impl PairedWrist {
    pub const ARRIVAL: u64 = 120;

    pub fn follow(
        &mut self,
        lead: i32,
        now: u64,
        hand: [f32; 3],
        weapon: [f32; 4],
        p: &mut [f32; 3],
        q: &mut [f32; 4],
    ) -> bool {
        if self.armed != lead || now < self.stamp || now - self.stamp > 100 {
            self.seated = false;
            self.since = now;
        }
        self.stamp = now;
        self.armed = lead;
        let (Some(origin), Some(grip)) = (unit_rotation(weapon), unit_rotation(*q)) else {
            return false;
        };
        if !(0..=1).contains(&lead) || !finite3(hand) || !finite3(*p) {
            return false;
        }
        if !self.seated {
            let gap = len3(sub3(*p, hand));
            if now.saturating_sub(self.since) < 180 || !(0.10..=0.24).contains(&gap) {
                return false;
            }
            let back = qinv(origin);
            self.offset = qrot(back, sub3(*p, hand));
            self.relative = qmul(back, grip);
            self.seated = true;
        }
        let target = add3(hand, qrot(origin, self.offset));
        if !finite3(target) || len3(sub3(target, *p)) > 0.48 {
            return false;
        }
        *p = target;
        *q = qmul(origin, self.relative);
        true
    }

    pub fn sit(
        &mut self,
        lead: i32,
        now: u64,
        at: [f32; 3],
        turn: [f32; 4],
        hand: [f32; 3],
        weapon: [f32; 4],
        p: &mut [f32; 3],
        q: &mut [f32; 4],
    ) -> bool {
        if self.armed != lead || now < self.stamp || now - self.stamp > 100 {
            self.since = now;
        }
        self.seated = false;
        self.stamp = now;
        self.armed = lead;
        let (Some(origin), Some(local), Some(shown)) =
            (unit_rotation(weapon), unit_rotation(turn), unit_rotation(*q))
        else {
            self.armed = -1;
            return false;
        };
        if !(0..=1).contains(&lead) || !finite3(hand) || !finite3(*p) || !finite3(at) {
            self.armed = -1;
            return false;
        }
        let target = add3(hand, qrot(origin, at));
        if !finite3(target) || len3(sub3(target, *p)) > 0.48 {
            self.armed = -1;
            return false;
        }
        let u = (now.saturating_sub(self.since) as f32 / Self::ARRIVAL as f32).min(1.0);
        let w = u * u * (3.0 - 2.0 * u);
        let goal_q = qmul(origin, local);
        *p = add3(*p, mul3(sub3(target, *p), w));
        *q = nlerp_quat(shown, goal_q, w);
        true
    }
}

/// `climb_ik::alignSupport`: geometric two-bone arm solver preserving elbow plane & bone lengths.
pub fn align_support(
    shoulder: [f32; 3],
    elbow: [f32; 3],
    wrist: [f32; 3],
    goal: [f32; 3],
    side: i32,
) -> Option<[[f32; 4]; 2]> {
    let upper = sub3(elbow, shoulder);
    let fore = sub3(wrist, elbow);
    let delta = sub3(goal, shoulder);
    let a = len3(upper);
    let b = len3(fore);
    let span = len3(delta);
    if !(a > 0.15 && a < 0.44 && b > 0.15 && b < 0.42 && span > 0.06 && span < a + b + 0.32) {
        return None;
    }
    let axis = mul3(delta, 1.0 / span);
    let d = span.clamp(((a - b).abs() + 0.02).max(0.10), a + b - 0.001);
    let projection = (a * a - b * b + d * d) / (2.0 * d);
    let height = (a * a - projection * projection).max(0.0).sqrt();
    let mut normal = sub3(upper, mul3(axis, dot3(upper, axis)));
    if len3(normal) < 0.01 {
        let down = [if side != 0 { 0.5 } else { -0.5 }, 0.0, -1.0];
        normal = sub3(down, mul3(axis, dot3(down, axis)));
    }
    let nlen = len3(normal);
    if nlen < 0.001 {
        return None;
    }
    let pivot = add3(mul3(axis, projection), mul3(normal, height / nlen));
    Some([
        turn_between(upper, pivot),
        turn_between(fore, sub3(mul3(axis, d), pivot)),
    ])
}

/// `climb_ik::seatArm` with `final_goal` reachability pre-check.
pub fn seat_arm<RP, RR, WR>(
    count: usize,
    parents: &[i16],
    side: i32,
    target: [f32; 3],
    q: [f32; 4],
    pos: RP,
    rot: RR,
    mut write_local_rot: WR,
    final_goal: Option<[f32; 3]>,
) -> bool
where
    RP: Fn(usize) -> [f32; 3],
    RR: Fn(usize) -> [f32; 4],
    WR: FnMut(usize, [f32; 4]),
{
    if count <= 24 || parents.len() < count || !(0..=1).contains(&side) || unit_rotation(q).is_none() {
        return false;
    }
    let wrist = (23 + side) as usize;
    let old = pos(wrist);
    let joint = |child: usize| -> Option<usize> {
        let mut j = parents[child] as i32;
        for _ in 0..6 {
            if j < 0 || (j as usize) >= count {
                return None;
            }
            let ju = j as usize;
            if len3(sub3(pos(child), pos(ju))) > 0.15 {
                return Some(ju);
            }
            j = parents[ju] as i32;
        }
        None
    };
    let Some(fore) = joint(wrist) else { return false };
    let Some(upper) = joint(fore) else { return false };
    if let Some(fg) = final_goal {
        let span = len3(sub3(fg, pos(upper)));
        let a = len3(sub3(pos(fore), pos(upper)));
        let b = len3(sub3(old, pos(fore)));
        let min_r = ((a - b).abs() + 0.02).max(0.10) - 0.01;
        let max_r = a + b + 0.009;
        if !(span >= min_r && span <= max_r) {
            return false;
        }
    }
    let Some(delta) = align_support(pos(upper), pos(fore), old, target, side) else {
        return false;
    };
    let joints = [upper, fore, wrist];
    let turns = [delta[0], delta[1], qmul(q, qinv(rot(wrist)))];
    let mut previous = [0.0, 0.0, 0.0, 1.0];
    let mut changed = [[0.0f32; 4]; 3];
    for j in 0..3 {
        let node = joints[j];
        let parent = parents[node] as i32;
        if parent < 0 || (parent as usize) >= count {
            return false;
        }
        let changed_parent = qmul(previous, rot(parent as usize));
        let changed_node = qmul(turns[j], rot(node));
        let Some(next) = unit_rotation(qmul(qinv(changed_parent), changed_node)) else {
            return false;
        };
        changed[j] = next;
        previous = turns[j];
    }
    for j in 0..3 {
        write_local_rot(joints[j], changed[j]);
    }
    true
}

/// `climb_ik::SupportTimeline`: thread-safe monotonic arrival clock across animation workers.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimelineSample {
    pub generation: u64,
    pub sequence: u64,
    pub progress: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SupportTimeline {
    pub generation: u64,
    pub since: u64,
    pub issued: u64,
    pub committed: u64,
}

impl SupportTimeline {
    pub fn reset(&mut self, now: u64) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.since = now;
        self.issued = 0;
        self.committed = 0;
    }

    pub fn sample(&mut self, now: u64) -> TimelineSample {
        let elapsed = now.saturating_sub(self.since);
        self.issued += 1;
        TimelineSample {
            generation: self.generation,
            sequence: self.issued,
            progress: (elapsed.min(ARRIVAL_MS) as f32) / (ARRIVAL_MS as f32),
        }
    }

    pub fn commit(&mut self, s: TimelineSample) -> bool {
        if s.generation == 0
            || s.generation != self.generation
            || s.sequence <= self.committed
            || s.sequence > self.issued
        {
            return false;
        }
        self.committed = s.sequence;
        true
    }
}

/// `climb_ik::SwordPair`: palm/hilt contact section centers in each wrist's local frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct SwordPair {
    pub first: [f32; 3],
    pub second: [f32; 3],
}

/// `climb_ik::PairState` (exact discriminant mapping 0..=10).
#[repr(i32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PairState {
    #[default]
    Moving = 0,
    Seated = 1,
    TooFar = 2,
    Reach = 3,
    Rig = 4,
    Missed = 5,
    Invalid = 6,
    Sliding = 7,
    Twist = 8,
    NoPose = 9,
    Changed = 10,
}

/// `climb_ik::seatSword`. `held`: both hands are already on the sword. How a wrist can turn says whether a hand may
/// take the sword, not whether it keeps it: from then on only a hand that really goes away leaves it.
pub fn seat_sword<RP, RR, RL, WL>(
    count: usize,
    parents: &[i16],
    lead: i32,
    at: [f32; 3],
    relative: [f32; 4],
    contacts: SwordPair,
    progress: f32,
    held: bool,
    pos: RP,
    rot: RR,
    read_local_rot: RL,
    mut write_local_rot: WL,
) -> (PairState, [f32; 3], [f32; 4])
where
    RP: Fn(usize) -> [f32; 3],
    RR: Fn(usize) -> [f32; 4],
    RL: Fn(usize) -> [f32; 4],
    WL: FnMut(usize, [f32; 4]),
{
    let zero_out = ([0.0f32; 3], [0.0, 0.0, 0.0, 1.0]);
    let Some(relative) = unit_rotation(relative) else {
        return (PairState::Invalid, zero_out.0, zero_out.1);
    };
    if count <= 24
        || parents.len() < count
        || !(0..=1).contains(&lead)
        || !(0.0..=1.0).contains(&progress)
        || !finite3(at)
    {
        return (PairState::Invalid, zero_out.0, zero_out.1);
    }
    let other = 1 - lead;
    let hand = (23 + lead) as usize;
    let free = (23 + other) as usize;
    for s in [lead as usize, other as usize] {
        if parents[23 + s] as usize != 20 + s
            || parents[20 + s] as usize != 17 + s
            || !finite3(pos(23 + s))
        {
            return (PairState::Rig, zero_out.0, zero_out.1);
        }
    }
    let (Some(primary), Some(support)) = (unit_rotation(rot(hand)), unit_rotation(rot(free))) else {
        return (PairState::Rig, zero_out.0, zero_out.1);
    };
    let a = add3(pos(hand), qrot(primary, contacts.first));
    let b = add3(pos(free), qrot(support, contacts.second));
    let rail = sub3(add3(at, qrot(relative, contacts.second)), contacts.first);
    let expected = qrot(primary, rail);
    let actual = sub3(b, a);
    let rail_len = len3(rail);
    let actual_len = len3(actual);
    if !(rail_len > 0.06
        && rail_len < 1.1
        && (held || actual_len > 0.025)
        && (actual_len - rail_len).abs() < 0.32)
    {
        return (PairState::TooFar, zero_out.0, zero_out.1);
    }
    let swing = turn_between(expected, actual);
    if !held && !(swing[3] > 0.50) {
        return (PairState::TooFar, zero_out.0, zero_out.1);
    }
    let mut weight = (rail_len * 3.5).clamp(0.45, 1.0);
    if held {
        // Past 120 deg the line between the hands says less and less, down to nothing at 180: the sword never flips.
        let past = ((2.0 * swing[3].clamp(0.0, 1.0).acos().to_degrees() - 120.0) / 60.0).clamp(0.0, 1.0);
        weight *= (1.0 - past * past * (3.0 - 2.0 * past)) * (actual_len / 0.06).min(1.0);
    }
    let Some(bend) = unit_rotation([
        swing[0] * weight,
        swing[1] * weight,
        swing[2] * weight,
        1.0 + (swing[3] - 1.0) * weight,
    ]) else {
        return (PairState::Invalid, zero_out.0, zero_out.1);
    };
    let aim = qmul(bend, primary);
    let orientation = qmul(aim, relative);
    let twist = qmul(qinv(support), orientation);
    if !held && !(twist[3].abs() >= 0.608_76) {
        // 105 deg support wrist twist guard
        return (PairState::Twist, zero_out.0, orientation);
    }
    let span = qrot(aim, at);
    let mut start = sub3(
        mul3(sub3(add3(a, b), qrot(aim, rail)), 0.5),
        qrot(aim, contacts.first),
    );
    let (tries, lead_most, free_most) = if held { (24, 0.40, 0.50) } else { (5, 0.185, 0.255) };
    for _ in 0..tries {
        for s in [lead, other] {
            let su = s as usize;
            let upper = pos(17 + su);
            let elbow = pos(20 + su);
            let u = len3(sub3(elbow, upper));
            let v = len3(sub3(pos(23 + su), elbow));
            if !(u > 0.15 && u < 0.44 && v > 0.15 && v < 0.42) {
                return (PairState::Rig, zero_out.0, orientation);
            }
            let p_arm = if s == lead { start } else { add3(start, span) };
            let delta = sub3(p_arm, upper);
            let d = len3(delta);
            if !(d > 0.001) {
                return (PairState::Reach, zero_out.0, orientation);
            }
            let feasible = d.clamp(((u - v).abs() + 0.02).max(0.10), u + v - 0.002);
            start = add3(start, mul3(delta, (feasible - d) / d));
        }
    }
    let target = add3(start, span);
    if !(len3(sub3(start, pos(hand))) < lead_most && len3(sub3(target, pos(free))) < free_most) {
        return (PairState::Reach, target, orientation);
    }
    let t = progress * progress * (3.0 - 2.0 * progress);

    // Atomic rollback if support arm cannot reach its target.
    let lu = lead as usize;
    let saved = [
        read_local_rot(17 + lu),
        read_local_rot(20 + lu),
        read_local_rot(hand),
    ];
    let lead_goal = {
        let w = pos(hand);
        add3(w, mul3(sub3(start, w), t))
    };
    let lead_q = nlerp_quat(primary, aim, t);
    if !seat_arm(
        count,
        parents,
        lead,
        lead_goal,
        lead_q,
        &pos,
        &rot,
        &mut write_local_rot,
        Some(start),
    ) {
        return (PairState::Reach, target, orientation);
    }
    let sup_goal = {
        let w = pos(free);
        add3(w, mul3(sub3(target, w), t))
    };
    let sup_q = nlerp_quat(support, orientation, t);
    if !seat_arm(
        count,
        parents,
        other,
        sup_goal,
        sup_q,
        &pos,
        &rot,
        &mut write_local_rot,
        Some(target),
    ) {
        write_local_rot(17 + lu, saved[0]);
        write_local_rot(20 + lu, saved[1]);
        write_local_rot(hand, saved[2]);
        return (PairState::Reach, target, orientation);
    }
    let state = if progress >= 1.0 {
        PairState::Seated
    } else {
        PairState::Moving
    };
    (state, target, orientation)
}

// ---------------------------------------------------------------------------
// Global runtime bridge (mirrors `climb_bridge.cpp:269-567, 1111-1211`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct SupportSeat {
    at: [f32; 3],
    turn: [f32; 4],
    until: u64,
    lead: i32,
    explicit_pose: bool,
    sword: bool,
    contacts: SwordPair,
}

impl Default for SupportSeat {
    fn default() -> Self {
        Self {
            at: [0.0; 3],
            turn: [0.0, 0.0, 0.0, 1.0],
            until: 0,
            lead: -1,
            explicit_pose: false,
            sword: false,
            contacts: SwordPair::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RegripState {
    grip: HandleGrip,
    point_world: [f32; 3],
    rot_world: [f32; 4],
    side: i32,
    until: u64,
}

impl Default for RegripState {
    fn default() -> Self {
        Self {
            grip: HandleGrip::default(),
            point_world: [0.0; 3],
            rot_world: [0.0, 0.0, 0.0, 1.0],
            side: -1,
            until: 0,
        }
    }
}

struct BridgeState {
    support_seat: SupportSeat,
    confirmed_seat: SupportSeat,
    last_pair: PairState,
    timeline: SupportTimeline,
    /// The timeline generation both hands were last confirmed on the sword in.
    seated_in: u64,
    support_used: u64,
    wipe_stop: WipeStop,
    regrip: RegripState,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            support_seat: SupportSeat::default(),
            confirmed_seat: SupportSeat::default(),
            last_pair: PairState::Moving,
            timeline: SupportTimeline::default(),
            seated_in: 0,
            support_used: 0,
            wipe_stop: WipeStop::EMPTY,
            regrip: RegripState::default(),
        }
    }
}

impl BridgeState {
    /// Both hands have been on the sword since this hold began.
    fn held(&self) -> bool {
        self.seated_in != 0 && self.seated_in == self.timeline.generation
    }
}

static BRIDGE: Mutex<BridgeState> = Mutex::new(BridgeState {
    support_seat: SupportSeat {
        at: [0.0; 3],
        turn: [0.0, 0.0, 0.0, 1.0],
        until: 0,
        lead: -1,
        explicit_pose: false,
        sword: false,
        contacts: SwordPair {
            first: [0.0; 3],
            second: [0.0; 3],
        },
    },
    confirmed_seat: SupportSeat {
        at: [0.0; 3],
        turn: [0.0, 0.0, 0.0, 1.0],
        until: 0,
        lead: -1,
        explicit_pose: false,
        sword: false,
        contacts: SwordPair {
            first: [0.0; 3],
            second: [0.0; 3],
        },
    },
    last_pair: PairState::Moving,
    timeline: SupportTimeline {
        generation: 0,
        since: 0,
        issued: 0,
        committed: 0,
    },
    seated_in: 0,
    support_used: 0,
    wipe_stop: WipeStop::EMPTY,
    regrip: RegripState {
        grip: HandleGrip {
            origin: [0.0; 3],
            turn: [0.0, 0.0, 0.0, 1.0],
            ready: false,
        },
        point_world: [0.0; 3],
        rot_world: [0.0, 0.0, 0.0, 1.0],
        side: -1,
        until: 0,
    },
});

static SUPPORT_UNTIL: AtomicU64 = AtomicU64::new(0);
static WIPE_UNTIL: AtomicU64 = AtomicU64::new(0);
static REGRIP_UNTIL: AtomicU64 = AtomicU64::new(0);
static TWO_HAND_SUPPRESS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
struct WristTarget {
    side: i32,
    stamp: u64,
    point: [f32; 3],
    rotation: [f32; 4],
}

impl Default for WristTarget {
    fn default() -> Self {
        Self {
            side: -1,
            stamp: 0,
            point: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SupportCheck {
    requested: SupportSeat,
    state: PairState,
    sample: TimelineSample,
    wrist: i32,
    target: [f32; 3],
    rotation: [f32; 4],
}

struct ThreadSupport {
    paired: PairedWrist,
    arm_generation: u64,
    pending: SupportCheck,
    pulling_wrist: WristTarget,
}

impl Default for ThreadSupport {
    fn default() -> Self {
        Self {
            paired: PairedWrist::default(),
            arm_generation: 0,
            pending: SupportCheck {
                wrist: -1,
                rotation: [0.0, 0.0, 0.0, 1.0],
                ..Default::default()
            },
            pulling_wrist: WristTarget::default(),
        }
    }
}

thread_local! {
    static TLS_SUPPORT: RefCell<ThreadSupport> = RefCell::new(ThreadSupport::default());
}

#[inline]
fn now_ms() -> u64 {
    unsafe { super::gestures::now_ms() }
}

/// Fast lock-free check used by `two_hand.rs` so native firearm/katana two-hand weld yields cleanly
/// whenever Blade Protocol `SwordPair` / `SupportSeat` is actively steering the katana.
#[inline]
pub fn is_active() -> bool {
    let u = SUPPORT_UNTIL.load(Acquire);
    u != 0 && now_ms() < u
}

/// Suppress native firearm/katana `two_hand.rs` while Blade Protocol surface-hands / reversed / blade-grip owns the katana.
#[inline]
pub fn set_two_hand_suppress(suppress: bool) {
    TWO_HAND_SUPPRESS.store(suppress, Release);
}

#[inline]
pub fn two_hand_suppressed() -> bool {
    TWO_HAND_SUPPRESS.load(Acquire)
}

/// Clear all support, wipe-stop, and regrip leases (on detach / menu / vehicle / reset).
pub fn reset_all() {
    SUPPORT_UNTIL.store(0, Release);
    WIPE_UNTIL.store(0, Release);
    REGRIP_UNTIL.store(0, Release);
    TWO_HAND_SUPPRESS.store(false, Release);
    if let Ok(mut b) = BRIDGE.lock() {
        *b = BridgeState::default();
    }
}

fn set_support_inner(seat: SupportSeat, now: u64, status: Option<&mut PairState>) -> bool {
    let mut b = BRIDGE.lock().unwrap_or_else(|e| e.into_inner());
    if seat.lead < 0
        || seat.lead != b.support_seat.lead
        || seat.explicit_pose != b.support_seat.explicit_pose
        || seat.sword != b.support_seat.sword
        || now >= b.support_seat.until
    {
        b.last_pair = PairState::Moving;
        b.timeline.reset(now);
        b.support_used = 0;
    }
    if let Some(st) = status {
        *st = b.last_pair;
        if b.last_pair == PairState::Seated {
            *st = if b.support_used != 0
                && now >= b.support_used
                && now - b.support_used < COMMAND_LIFE_MS
            {
                PairState::Changed
            } else {
                PairState::NoPose
            };
        } else if b.last_pair == PairState::Moving
            && now >= b.timeline.since.saturating_add(2 * ARRIVAL_MS)
        {
            *st = PairState::NoPose;
        }
        // Sliding along the hilt: last FK confirmed the previous pose; keep fingers closed without passing.
        if seat.sword
            && b.support_used != 0
            && now >= b.support_used
            && now - b.support_used < COMMAND_LIFE_MS
            && contact_reached(
                b.support_seat.at,
                b.support_seat.turn,
                b.confirmed_seat.at,
                b.confirmed_seat.turn,
            )
            && len3(sub3(seat.at, b.support_seat.at)) < 0.030
            && contact_reached([0.0; 3], seat.turn, [0.0; 3], b.support_seat.turn)
        {
            *st = PairState::Sliding;
        }
    }
    b.support_seat = seat;
    SUPPORT_UNTIL.store(seat.until, Release);
    seat.lead >= 0
        && b.support_used != 0
        && now >= b.support_used
        && now - b.support_used < COMMAND_LIFE_MS
        && (!seat.explicit_pose
            || contact_reached(seat.at, seat.turn, b.confirmed_seat.at, b.confirmed_seat.turn))
}

/// 1:1 `PCOMantisWipeOffset(side, delta_model)`: `Some(delta)` sets an 80 ms body-space wrist stop
/// (capped at 10 cm, preserving PhysHands pushback); `None` clears the stop for `side`.
pub fn set_wipe_offset(side: i32, delta_model: Option<[f32; 3]>) -> bool {
    if !(0..=1).contains(&side) {
        return false;
    }
    let mut b = BRIDGE.lock().unwrap_or_else(|e| e.into_inner());
    match delta_model {
        None => {
            if b.wipe_stop.side == side {
                b.wipe_stop = WipeStop::EMPTY;
                WIPE_UNTIL.store(0, Release);
            }
            true
        }
        Some(delta) => {
            let ok = b.wipe_stop.set(side, now_ms(), delta);
            WIPE_UNTIL.store(if ok { b.wipe_stop.until } else { 0 }, Release);
            ok
        }
    }
}

/// 1:1 `PCOMantisSwordPair(lead_side, at, turn, first_contact, second_contact) -> PairState`.
pub fn set_sword_pair(
    lead: i32,
    at: [f32; 3],
    turn: [f32; 4],
    first: [f32; 3],
    second: [f32; 3],
) -> PairState {
    let turn = unit_rotation(turn);
    let valid = (0..=1).contains(&lead)
        && turn.is_some()
        && finite3(at)
        && finite3(first)
        && finite3(second)
        && len3(at) < 1.2
        && len3(first) < 0.17
        && len3(second) < 0.17;
    let now = now_ms();
    let mut status = PairState::Invalid;
    let seat = if valid {
        SupportSeat {
            at,
            turn: turn.unwrap(),
            until: now.saturating_add(COMMAND_LIFE_MS),
            lead,
            explicit_pose: true,
            sword: true,
            contacts: SwordPair { first, second },
        }
    } else {
        SupportSeat::default()
    };
    let ready = set_support_inner(seat, now, Some(&mut status));
    if !valid {
        PairState::Invalid
    } else if ready {
        PairState::Seated
    } else {
        status
    }
}

/// Clear active `SwordPair` / `SupportSeat` lease immediately.
pub fn clear_support() {
    let _ = set_support_inner(SupportSeat::default(), now_ms(), None);
}

/// 1:1 `PCOMantisSupportPose(lead, at, turn) -> bool`.
pub fn set_support_pose(lead: i32, at: [f32; 3], turn: [f32; 4]) -> bool {
    let turn = unit_rotation(turn);
    let valid = (0..=1).contains(&lead) && turn.is_some() && finite3(at) && len3(at) < 1.2;
    let now = now_ms();
    let seat = if valid {
        SupportSeat {
            at,
            turn: turn.unwrap(),
            until: now.saturating_add(COMMAND_LIFE_MS),
            lead,
            explicit_pose: true,
            sword: false,
            contacts: SwordPair::default(),
        }
    } else {
        SupportSeat::default()
    };
    set_support_inner(seat, now, None)
}

/// 1:1 `PCOMantisGripPose(side, mode, p, q, wrist_model, hand_model)`:
/// - `mode == 0`: clear regrip lease
/// - `mode == 1`: capture grip offset from world `(p, q)` and model `(wrist_model, hand_model)`
/// - `mode == 3`: set explicit blade-local wrist `(p, q)`
/// - `mode == 2`: resolve world `(p, q)` and extend regrip lease by `COMMAND_LIFE_MS`
pub fn set_handle_grip(
    side: i32,
    mode: i32,
    p: [f32; 3],
    q: [f32; 4],
    wrist_model: [f32; 3],
    hand_model: [f32; 4],
) -> bool {
    if !(0..=1).contains(&side) {
        return false;
    }
    let mut b = BRIDGE.lock().unwrap_or_else(|e| e.into_inner());
    if mode == 0 {
        b.regrip.until = 0;
        REGRIP_UNTIL.store(0, Release);
        return true;
    }
    if mode == 1 || mode == 3 {
        b.regrip = RegripState::default();
        REGRIP_UNTIL.store(0, Release);
    }
    if !finite3(p) {
        return false;
    }
    if mode == 1 {
        let mut bpos = [0.0f32; 3];
        let mut brot = [0.0f32; 4];
        let mut byaw = 0.0f32;
        if !unsafe { body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
            return false;
        }
        let Some(frot) = unit_rotation(brot) else {
            return false;
        };
        let wrist_world = add3(bpos, qrot(frot, wrist_model));
        let hand_world = qmul(frot, hand_model);
        if !b.regrip.grip.capture(p, q, wrist_world, hand_world) {
            return false;
        }
        b.regrip.side = side;
        true
    } else if mode == 3 {
        if !b.regrip.grip.set(p, q) {
            return false;
        }
        b.regrip.side = side;
        true
    } else if mode == 2 && b.regrip.side == side {
        let Some((wp, wq)) = b.regrip.grip.resolve(p, q) else {
            return false;
        };
        b.regrip.point_world = wp;
        b.regrip.rot_world = wq;
        let until = now_ms().saturating_add(COMMAND_LIFE_MS);
        b.regrip.until = until;
        REGRIP_UNTIL.store(until, Release);
        true
    } else {
        false
    }
}

/// Applied inside `arm.rs::VRIK_ApplyHandStop` right after `apply_wall_pin` (`climb_bridge.cpp:495-504`).
/// Returns `true` when active regrip owns `(target, hand_rot)` (0.42 m reach cap & <= 85 deg wrist twist).
pub unsafe fn apply_handle_grip_stop(
    side: i32,
    raw_target: [f32; 3],
    raw_rot: [f32; 4],
    target: *mut f32,
    hand_rot: *mut f32,
) -> bool {
    if !(0..=1).contains(&side) || target.is_null() || hand_rot.is_null() {
        return false;
    }
    TLS_SUPPORT.with(|cell| {
        let mut tls = cell.borrow_mut();
        if tls.pulling_wrist.side == side {
            tls.pulling_wrist = WristTarget::default();
        }
    });
    let until = REGRIP_UNTIL.load(Acquire);
    let now = now_ms();
    if until == 0 || now >= until || g_isInVehicle || g_menuModeValue != 0 {
        return false;
    }
    let handle = {
        let Ok(b) = BRIDGE.lock() else { return false };
        if b.regrip.until > now && b.regrip.side == side {
            Some((b.regrip.point_world, b.regrip.rot_world))
        } else {
            None
        }
    };
    let Some((pw, rw)) = handle else {
        return false;
    };
    let mut bpos = [0.0f32; 3];
    let mut brot = [0.0f32; 4];
    let mut byaw = 0.0f32;
    if !body_frame_read(&mut bpos, &mut brot, &mut byaw) {
        return false;
    }
    let Some(frot) = unit_rotation(brot) else {
        return false;
    };
    let inv_f = qinv(frot);
    let wrist = qrot(inv_f, sub3(pw, bpos));
    let turn = qmul(inv_f, rw);
    if finite3(wrist)
        && len3(sub3(wrist, raw_target)) < 0.42
        && within_twist(turn, raw_rot, DEFAULT_MIN_TWIST_COS_HALF)
    {
        *target = wrist[0];
        *target.add(1) = wrist[1];
        *target.add(2) = wrist[2];
        *hand_rot = turn[0];
        *hand_rot.add(1) = turn[1];
        *hand_rot.add(2) = turn[2];
        *hand_rot.add(3) = turn[3];
        TLS_SUPPORT.with(|cell| {
            cell.borrow_mut().pulling_wrist = WristTarget {
                side,
                stamp: now,
                point: wrist,
                rotation: turn,
            };
        });
        return true;
    }
    false
}

/// Applied inside `arm.rs::VRIK_ApplyHandStop` AFTER PhysHands (`climb_bridge.cpp:560-567`),
/// preserving PhysHands wall pushback.
pub unsafe fn apply_wipe_stop(side: i32, raw_target: [f32; 3], post_target: &mut [f32; 3]) -> bool {
    let until = WIPE_UNTIL.load(Acquire);
    let now = now_ms();
    if until == 0 || now >= until || !(0..=1).contains(&side) || g_isInVehicle || g_menuModeValue != 0 {
        return false;
    }
    let cloth = {
        let Ok(b) = BRIDGE.lock() else { return false };
        b.wipe_stop
    };
    if cloth.side != side {
        return false;
    }
    if let Some(out) = cloth.target(side, now, raw_target, *post_target) {
        *post_target = out;
        return true;
    }
    false
}

/// Called inside `cache.rs::VRIK_SyncShadowUpper` after `VRIK_ComputeFK` (`climb_bridge.cpp:1111-1179`).
/// Returns `true` when arm local rotations were modified (caller must re-run `VRIK_ComputeFK`).
pub unsafe fn apply_support(bone_buf: *mut u8, count: i32) -> bool {
    let now = now_ms();
    let count_u = count as usize;
    if bone_buf.is_null() || count <= 24 || count_u > MAX_BONES || g_isInVehicle || g_menuModeValue != 0 {
        return false;
    }
    let mut seat = SupportSeat::default();
    let mut sample = TimelineSample::default();
    let mut held = false;
    let mut request = WristTarget::default();

    TLS_SUPPORT.with(|cell| {
        let mut tls = cell.borrow_mut();
        tls.pending = SupportCheck {
            wrist: -1,
            rotation: [0.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        if now < SUPPORT_UNTIL.load(Acquire) {
            if let Ok(mut b) = BRIDGE.lock() {
                seat = b.support_seat;
                sample = b.timeline.sample(now);
                held = b.held();
                tls.pending.requested = seat;
                tls.pending.sample = sample;
                if !seat.sword && tls.arm_generation != b.timeline.generation {
                    tls.paired = PairedWrist::default();
                    tls.arm_generation = b.timeline.generation;
                }
            }
        }
        request = tls.pulling_wrist;
        tls.pulling_wrist = WristTarget::default();
    });

    let lead = if now < seat.until { seat.lead } else { -1 };
    let pulling = request.side >= 0 && now.saturating_sub(request.stamp) < COMMAND_LIFE_MS;
    if lead < 0 || pulling {
        TLS_SUPPORT.with(|cell| cell.borrow_mut().paired.armed = -1);
    }
    if lead < 0 && !pulling {
        return false;
    }

    let parents = &g_VRBoneParent[..count_u];
    let pos = |i: usize| g_fkPos[i];
    let rot = |i: usize| g_fkRot[i];
    let read_local = |i: usize| {
        let p = br(bone_buf, i as i32);
        [*p, *p.add(1), *p.add(2), *p.add(3)]
    };
    let mut write_local = |i: usize, q: [f32; 4]| {
        put4(br(bone_buf, i as i32), &q);
    };

    let side = if pulling { request.side } else { 1 - lead };
    let wrist = (23 + side) as usize;
    let old = pos(wrist);

    if seat.sword && !pulling {
        let (state, target, orientation) = seat_sword(
            count_u,
            parents,
            lead,
            seat.at,
            seat.turn,
            seat.contacts,
            sample.progress,
            held,
            pos,
            rot,
            read_local,
            &mut write_local,
        );
        TLS_SUPPORT.with(|cell| {
            let mut tls = cell.borrow_mut();
            tls.pending.state = state;
            tls.pending.target = target;
            tls.pending.rotation = orientation;
            if state == PairState::Seated {
                tls.pending.wrist = wrist as i32;
            }
        });
        return state == PairState::Moving || state == PairState::Seated;
    }

    let mut target = old;
    let mut q = rot(wrist);
    let mut final_target = target;
    let mut final_rot = q;
    if pulling {
        if !(len3(sub3(request.point, old)) < 0.40) {
            return false;
        }
        target = request.point;
        q = request.rotation;
    } else {
        let hand = (23 + lead) as usize;
        let placed = TLS_SUPPORT.with(|cell| {
            let mut tls = cell.borrow_mut();
            if seat.explicit_pose {
                tls.paired
                    .sit(lead, now, seat.at, seat.turn, pos(hand), rot(hand), &mut target, &mut q)
            } else {
                tls.paired
                    .follow(lead, now, pos(hand), rot(hand), &mut target, &mut q)
            }
        });
        if !placed {
            return false;
        }
        final_target = target;
        final_rot = q;
        if seat.explicit_pose {
            final_target = add3(pos(hand), qrot(rot(hand), seat.at));
            final_rot = qmul(rot(hand), seat.turn);
        }
    }

    let ok = seat_arm(
        count_u,
        parents,
        side,
        target,
        q,
        pos,
        rot,
        &mut write_local,
        if pulling { None } else { Some(final_target) },
    );
    if !ok {
        if !pulling {
            TLS_SUPPORT.with(|cell| cell.borrow_mut().paired.armed = -1);
        }
        return false;
    }
    if !pulling {
        TLS_SUPPORT.with(|cell| {
            let mut tls = cell.borrow_mut();
            tls.pending.target = final_target;
            tls.pending.rotation = final_rot;
            tls.pending.wrist = wrist as i32;
        });
    }
    true
}

/// Called inside `cache.rs::VRIK_SyncShadowUpper` right after the final `VRIK_ComputeFK`
/// (`climb_bridge.cpp:1183-1211`, `plugin.cpp:306`).
pub unsafe fn confirm_support() {
    let check = TLS_SUPPORT.with(|cell| {
        let mut tls = cell.borrow_mut();
        let c = tls.pending;
        tls.pending = SupportCheck {
            wrist: -1,
            rotation: [0.0, 0.0, 0.0, 1.0],
            ..Default::default()
        };
        c
    });
    if check.sample.generation == 0 {
        return;
    }
    let mut reached = false;
    if check.wrist >= 0 && (check.wrist as usize) < MAX_BONES {
        let wu = check.wrist as usize;
        reached = contact_reached(check.target, check.rotation, g_fkPos[wu], g_fkRot[wu]);
    }
    if reached && check.requested.sword && (0..=1).contains(&check.requested.lead) {
        let hand = (23 + check.requested.lead) as usize;
        let wu = check.wrist as usize;
        let expected_p = add3(g_fkPos[hand], qrot(g_fkRot[hand], check.requested.at));
        let expected_q = qmul(g_fkRot[hand], check.requested.turn);
        reached = contact_reached(expected_p, expected_q, g_fkPos[wu], g_fkRot[wu]);
    }
    if let Ok(mut b) = BRIDGE.lock() {
        if b.timeline.commit(check.sample) {
            b.last_pair = if reached {
                PairState::Seated
            } else if check.wrist >= 0 {
                PairState::Missed
            } else {
                check.state
            };
            b.support_used = if reached { now_ms() } else { 0 };
            if reached {
                b.seated_in = check.sample.generation;
                b.confirmed_seat = check.requested;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fk_build(local_pos: &[[f32; 3]], local_rot: &[[f32; 4]], parents: &[i16]) -> (Vec<[f32; 3]>, Vec<[f32; 4]>) {
        let n = parents.len();
        let mut mp = vec![[0.0f32; 3]; n];
        let mut mr = vec![[0.0, 0.0, 0.0, 1.0]; n];
        for i in 0..n {
            let p = parents[i];
            if p < 0 {
                mp[i] = local_pos[i];
                mr[i] = local_rot[i];
            } else {
                let pu = p as usize;
                mp[i] = add3(mp[pu], qrot(mr[pu], local_pos[i]));
                mr[i] = qmul(mr[pu], local_rot[i]);
            }
        }
        (mp, mr)
    }

    fn make_fpp_rig() -> (Vec<i16>, Vec<[f32; 3]>, Vec<[f32; 4]>) {
        // Minimal 29-bone FPP rig with exact shoulder(17/18) -> elbow(20/21) -> wrist(23/24).
        let n = 29;
        let mut parents = vec![-1i16; n];
        let mut lp = vec![[0.0f32; 3]; n];
        let mut lr = vec![[0.0, 0.0, 0.0, 1.0]; n];
        // Chest at 10
        lp[10] = [0.0, 0.0, 1.40];
        // Left arm: 17 upper -> 20 fore -> 23 wrist
        parents[17] = 10;
        lp[17] = [-0.18, 0.0, 0.0];
        parents[20] = 17;
        lp[20] = [0.0, 0.28, -0.05];
        parents[23] = 20;
        lp[23] = [0.05, 0.26, 0.0];
        // Right arm: 18 upper -> 21 fore -> 24 wrist
        parents[18] = 10;
        lp[18] = [0.18, 0.0, 0.0];
        parents[21] = 18;
        lp[21] = [0.0, 0.28, -0.05];
        parents[24] = 21;
        lp[24] = [-0.05, 0.26, 0.0];
        // Slight initial yaw so arms aren't degenerate, the wrists 17 cm apart
        let qz = |deg: f32| {
            let h = deg.to_radians() * 0.5;
            [0.0, 0.0, h.sin(), h.cos()]
        };
        lr[17] = qz(-5.0);
        lr[18] = qz(5.0);
        (parents, lp, lr)
    }

    #[test]
    fn within_twist_matches_upstream_bounds() {
        let id = [0.0, 0.0, 0.0, 1.0];
        let deg40 = [0.0, 0.0, (20.0f32).to_radians().sin(), (20.0f32).to_radians().cos()];
        let deg95 = [0.0, 0.0, (47.5f32).to_radians().sin(), (47.5f32).to_radians().cos()];
        assert!(within_twist(deg40, id, DEFAULT_MIN_TWIST_COS_HALF));
        assert!(!within_twist(deg95, id, DEFAULT_MIN_TWIST_COS_HALF));
        assert!(!within_twist([0.0; 4], id, DEFAULT_MIN_TWIST_COS_HALF));
    }

    #[test]
    fn wipe_stop_preserves_physx_wall_pushback_and_enforces_deadline_and_cap() {
        let mut w = WipeStop::EMPTY;
        assert!(!w.set(2, 1000, [0.0, 0.05, 0.0]));
        assert!(!w.set(0, 1000, [f32::NAN, 0.05, 0.0]));
        assert!(w.set(1, 1000, [0.0, 0.0, 0.25])); // capped to 0.10
        assert!((w.delta[2] - 0.10).abs() < 1e-5);
        // Deadline: valid at 1079, expired at 1080
        let t = w.target(1, 1079, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]).unwrap();
        assert!((t[2] - 0.10).abs() < 1e-5);
        assert!(w.target(1, 1080, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]).is_none());

        // Wall pushback along -Z: inward +Z wipe component must be stripped while +X slide survives.
        assert!(w.set(1, 2000, [0.04, 0.0, 0.06]));
        let raw = [0.0, 0.0, 0.0];
        let stopped = [0.0, 0.0, -0.05]; // PhysHands pushed back by 5 cm in -Z
        let out = w.target(1, 2010, raw, stopped).unwrap();
        assert!((out[0] - 0.04).abs() < 1e-5, "tangential slide preserved: {out:?}");
        assert!((out[2] - (-0.05)).abs() < 1e-5, "must not undo wall pushback: {out:?}");
    }

    #[test]
    fn contact_reached_handles_antipodal_quats_and_thresholds() {
        let q = [0.0, 0.0, 0.0, 1.0];
        let neg_q = [0.0, 0.0, 0.0, -1.0];
        let deg6 = [0.0, 0.0, (3.0f32).to_radians().sin(), (3.0f32).to_radians().cos()];
        let deg12 = [0.0, 0.0, (6.0f32).to_radians().sin(), (6.0f32).to_radians().cos()];
        assert!(contact_reached([0.0, 0.0, 0.0], q, [0.008, 0.0, 0.0], neg_q));
        assert!(contact_reached([0.0, 0.0, 0.0], q, [0.0, 0.0, 0.0], deg6));
        assert!(!contact_reached([0.0, 0.0, 0.0], q, [0.05, 0.0, 0.0], q));
        assert!(!contact_reached([0.0, 0.0, 0.0], q, [0.0, 0.0, 0.0], deg12));
        assert!(!contact_reached([0.0, 0.0, 0.0], [0.0; 4], [0.0, 0.0, 0.0], q));
    }

    #[test]
    fn support_timeline_is_monotonic_and_rejects_stale_generations() {
        let mut tl = SupportTimeline::default();
        tl.reset(1000);
        let s1 = tl.sample(1000);
        let s2 = tl.sample(1050);
        let s3 = tl.sample(1150);
        assert!((s1.progress - 0.0).abs() < 1e-5);
        assert!((s2.progress - 0.5).abs() < 1e-5);
        assert!((s3.progress - 1.0).abs() < 1e-5);
        assert!(tl.commit(s2));
        assert!(!tl.commit(s1)); // older sequence rejected
        assert!(tl.commit(s3));
        tl.reset(1200);
        assert!(!tl.commit(s3)); // previous generation rejected
    }

    #[test]
    fn seat_sword_solves_both_arms_with_zero_stretch_and_sub_mm_fk_accuracy() {
        let (parents, lp, lr_init) = make_fpp_rig();
        let (mp0, mr0) = fk_build(&lp, &lr_init, &parents);
        let lead = 1; // right hand
        let other = 0; // left hand
        let hand = 23 + lead;
        let free = 23 + other;

        // Place support wrist relative to primary wrist at realistic two-hand katana offset
        let inv_lead = qinv(mr0[hand]);
        let at_actual = qrot(inv_lead, sub3(mp0[free], mp0[hand]));
        let rel = qmul(inv_lead, mr0[free]);
        let contacts = SwordPair {
            first: [0.0, 0.02, 0.0],
            second: [0.0, 0.02, 0.0],
        };

        // Shift `at` slightly to test dual-arm solving at u = 0, 0.5, 1.0
        let at = add3(at_actual, [0.02, -0.015, 0.01]);
        for &u in &[0.0f32, 0.5, 1.0] {
            let mut lr = lr_init.clone();
            let (st, target, orient) = seat_sword(
                parents.len(),
                &parents,
                lead as i32,
                at,
                rel,
                contacts,
                u,
                false,
                |i| mp0[i],
                |i| mr0[i],
                |i| lr_init[i],
                |i, q| lr[i] = q,
            );
            let expected_state = if u >= 1.0 { PairState::Seated } else { PairState::Moving };
            assert_eq!(st, expected_state, "u={u}");
            let (mp1, mr1) = fk_build(&lp, &lr, &parents);
            // Zero bone scaling: upper/forearm lengths unchanged (< 0.1 mm)
            for s in [0usize, 1] {
                let u0 = len3(sub3(mp0[20 + s], mp0[17 + s]));
                let u1 = len3(sub3(mp1[20 + s], mp1[17 + s]));
                let v0 = len3(sub3(mp0[23 + s], mp0[20 + s]));
                let v1 = len3(sub3(mp1[23 + s], mp1[20 + s]));
                assert!((u1 - u0).abs() < 1e-4 && (v1 - v0).abs() < 1e-4);
            }
            if u >= 1.0 {
                assert!(
                    contact_reached(target, orient, mp1[free], mr1[free]),
                    "support FK drifted: err={}",
                    len3(sub3(target, mp1[free]))
                );
                let rel_p = add3(mp1[hand], qrot(mr1[hand], at));
                let rel_q = qmul(mr1[hand], rel);
                assert!(contact_reached(rel_p, rel_q, mp1[free], mr1[free]));
            }
        }
    }

    /// Both arms of the test rig solved for a sword seen `at` and `rel` from the lead wrist.
    fn solve(at: [f32; 3], rel: [f32; 4], held: bool) -> (PairState, [f32; 4], f32, f32) {
        let (parents, lp, lr_init) = make_fpp_rig();
        let (mp0, mr0) = fk_build(&lp, &lr_init, &parents);
        let mut lr = lr_init.clone();
        let (state, _, orient) = seat_sword(
            parents.len(),
            &parents,
            1,
            at,
            rel,
            SwordPair::default(),
            1.0,
            held,
            |i| mp0[i],
            |i| mr0[i],
            |i| lr_init[i],
            |i, q| lr[i] = q,
        );
        let (mp1, mr1) = fk_build(&lp, &lr, &parents);
        let (p, q) = (add3(mp1[24], qrot(mr1[24], at)), qmul(mr1[24], rel));
        assert!(state != PairState::Seated || contact_reached(p, q, mp1[23], mr1[23]), "both hands off the sword");
        (state, orient, len3(sub3(mp1[24], mp0[24])), len3(sub3(mp1[23], mp0[23])))
    }

    /// The free wrist of the test rig seen from the lead wrist.
    fn rig_pair() -> ([f32; 3], [f32; 4]) {
        let (parents, lp, lr) = make_fpp_rig();
        let (mp, mr) = fk_build(&lp, &lr, &parents);
        let back = qinv(mr[24]);
        (qrot(back, sub3(mp[23], mp[24])), qmul(back, mr[23]))
    }

    fn about(axis: usize, deg: f32) -> [f32; 4] {
        let h = deg.to_radians() * 0.5;
        let mut q = [0.0, 0.0, 0.0, h.cos()];
        q[axis] = h.sin();
        q
    }

    #[test]
    fn a_held_sword_never_leaves_the_second_hand_because_of_its_wrist() {
        let (at, rel) = rig_pair();
        assert_eq!(solve(at, qmul(rel, about(1, 130.0)), false).0, PairState::Twist, "not taken so");
        for axis in 0..3 {
            for deg in (0..360).step_by(10) {
                let (state, ..) = solve(at, qmul(rel, about(axis, deg as f32)), true);
                assert_eq!(state, PairState::Seated, "axis {axis}, {deg} deg");
            }
        }
    }

    #[test]
    fn a_held_sword_stays_in_both_hands_whichever_way_it_points() {
        let (at, rel) = rig_pair();
        // On the handle and on the blade: the hands 9 cm to 26 cm apart along the sword.
        for apart in [0.09f32, 0.17, 0.26] {
            let near = mul3(at, apart / len3(at));
            for axis in 0..3 {
                let mut before: Option<[f32; 4]> = None;
                for deg in 0..=360 {
                    let turn = about(axis, deg as f32);
                    let (state, orient, lead, free) = solve(qrot(turn, near), qmul(turn, rel), true);
                    assert_eq!(state, PairState::Seated, "{apart} m, axis {axis}, {deg} deg: {lead:.3} m {free:.3} m");
                    if let Some(b) = before {
                        let cos = b.iter().zip(orient).map(|(a, b)| a * b).sum::<f32>().abs().min(1.0);
                        let step = 2.0 * cos.acos().to_degrees();
                        assert!(step < 6.0, "{apart} m, axis {axis}: the sword jumps {step:.0} deg at {deg} deg");
                    }
                    before = Some(orient);
                }
            }
        }
    }

    #[test]
    fn a_hand_that_really_goes_away_still_lets_go() {
        let (at, rel) = rig_pair();
        assert_eq!(solve(mul3(at, 0.09 / len3(at)), rel, false).0, PairState::Seated);
        assert_eq!(solve(mul3(at, (len3(at) + 0.33) / len3(at)), rel, true).0, PairState::TooFar);
    }

    #[test]
    fn a_new_hold_is_not_a_held_one() {
        let mut b = BridgeState::default();
        assert!(!b.held());
        b.timeline.reset(1000);
        assert!(!b.held());
        b.seated_in = b.timeline.generation;
        assert!(b.held());
        b.timeline.reset(2000);
        assert!(!b.held(), "the order lapsed: both hands start again");
    }

    #[test]
    fn seat_sword_rejects_twist_and_rolls_back_atomically_on_reach_failure() {
        let (parents, lp, lr_init) = make_fpp_rig();
        let (mp0, mr0) = fk_build(&lp, &lr_init, &parents);
        let hand = 24usize;
        let free = 23usize;
        let inv_lead = qinv(mr0[hand]);
        let at_actual = qrot(inv_lead, sub3(mp0[free], mp0[hand]));
        // 130 deg relative twist -> PairState::Twist
        let twist_130 = [0.0, (65.0f32).to_radians().sin(), 0.0, (65.0f32).to_radians().cos()];
        let rel_twisted = qmul(qmul(inv_lead, mr0[free]), twist_130);
        let mut lr = lr_init.clone();
        let (st, _, _) = seat_sword(
            parents.len(),
            &parents,
            1,
            at_actual,
            rel_twisted,
            SwordPair::default(),
            1.0,
            false,
            |i| mp0[i],
            |i| mr0[i],
            |i| lr_init[i],
            |i, q| lr[i] = q,
        );
        assert_eq!(st, PairState::Twist);
        assert_eq!(lr, lr_init);

        // Unreachable `final_goal` pre-check in `seat_arm`
        let far_goal = [0.0, 5.0, 1.4];
        let ok = seat_arm(
            parents.len(),
            &parents,
            1,
            mp0[24],
            mr0[24],
            |i| mp0[i],
            |i| mr0[i],
            |i, q| lr[i] = q,
            Some(far_goal),
        );
        assert!(!ok);
        assert_eq!(lr, lr_init);
    }
}
