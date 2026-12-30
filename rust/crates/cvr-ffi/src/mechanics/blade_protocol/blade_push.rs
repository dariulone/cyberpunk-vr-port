//! 1:1 native Rust port of Blade Protocol VR 0.9.33 (`blade_push.lua`):
//! Planted & released blade pushed by an open hand or closed fist without grabbing it.
//! - The wound/entry hole acts as a pivot in bone/world local space (`entry`).
//! - Pressing the pommel axially (`t < 0.03`, `inward > deep * 0.5`) sinks the blade deeper up to guard margin (`0.03 m`)
//!   and raycast room ahead of the tip.
//! - Pressing the side of the handle tilts the blade around `entry` clamped to the flesh/skull/wall cone (`cone()`).
//! - Release recoil: flesh elastically returns `4 deg` at `9 /s`; wall-pinned blades vibrate via a 240 Hz sub-stepped
//!   damped spring (`6 Hz`, damping `0.09`).
//! - 5-capsule hand collider built directly from live VRIK skeleton bones (`BONES`) with palm-sphere fallback (`r = 0.045 m`).

use super::balance::{arc_quat, qinv, qnorm, DropShape, Pose};
use super::{closest_segments_st, cross3, dot3, len3, play_haptic, qmul, qrot, sub3, v3_add, v3_mul};
use cvr_rig::vrik::cyberware_natives::HandWorldSnapshot;
use std::f32::consts::TAU;

pub const GRIP_RADIUS: f32 = 0.016;
pub const CLEAR: f32 = 0.008;
pub const CROSS: f32 = 0.10;
pub const MARGIN: f32 = 0.03;
pub const SINK_RATE: f32 = 16.0;
pub const TURN_RATE: f32 = 34.0;
pub const ELASTIC: f32 = 4.0 * std::f32::consts::PI / 180.0;
pub const RECOIL: f32 = 9.0;
pub const WALL_CONE: f32 = 5.0 * std::f32::consts::PI / 180.0;
pub const WALL_FREQ: f32 = TAU * 6.0;
pub const WALL_DAMP: f32 = 0.09;
pub const CONE_SHALLOW: f32 = 40.0 * std::f32::consts::PI / 180.0;
pub const CONE_DEEP: f32 = 14.0 * std::f32::consts::PI / 180.0;
pub const CONE_KNIFE: f32 = 44.0 * std::f32::consts::PI / 180.0;
pub const CONE_SKULL: f32 = 0.45;
pub const POMMEL_ANGLE: f32 = 0.5;
pub const CLOSING: f32 = 0.25;
pub const NEAR: f32 = 0.30;
pub const PALM_RADIUS: f32 = 0.045;
pub const FEEL_SINK: f32 = 0.010;
pub const FEEL_TURN: f32 = 1.6 * std::f32::consts::PI / 180.0;
pub const WRIST_GAP: f32 = 0.06;

/// Exact VRIK skeleton bone indices (`blade_push.lua:214`):
/// `[wrist, index_base, middle_base, pinky_base, index_tip, middle_tip, pinky_tip]`.
pub const BONES: [[usize; 7]; 2] = [
    [23, 46, 47, 49, 65, 66, 68],
    [24, 51, 52, 54, 69, 70, 72],
];

#[inline]
fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite()
        && v[1].is_finite()
        && v[2].is_finite()
        && v[0].abs() < 1e6
        && v[1].abs() < 1e6
        && v[2].abs() < 1e6
}

#[inline]
fn unit3(v: [f32; 3]) -> Option<[f32; 3]> {
    let n = len3(v);
    (n > 1e-9).then(|| [v[0] / n, v[1] / n, v[2] / n])
}

#[inline]
fn angle_between(a: [f32; 3], b: [f32; 3]) -> f32 {
    len3(cross3(a, b)).atan2(dot3(a, b))
}

/// Clamp unit vector `b` to at most `most` radians from unit vector `a` (`blade_push.lua:62-67`).
fn within_cone(a: [f32; 3], b: [f32; 3], most: f32) -> ([f32; 3], bool) {
    if angle_between(a, b) <= most {
        return (b, false);
    }
    let perp = sub3(b, v3_mul(a, dot3(a, b)));
    let Some(side) = unit3(perp) else {
        return (a, true);
    };
    let (c, s) = (most.cos(), most.sin());
    (v3_add(v3_mul(a, c), v3_mul(side, s)), true)
}

/// Depth at which the guard meets the skin/surface (`blade_push.lua:81`).
#[inline]
pub fn deepest(shape: &DropShape) -> f32 {
    shape.tip[2] - shape.handle[1][2] - MARGIN
}

/// Allowed angular tilt cone (`blade_push.lua:84-89`).
#[inline]
pub fn cone(depth: f32, shape: &DropShape, is_head: bool, pinned: bool) -> f32 {
    if pinned {
        return WALL_CONE;
    }
    let denom = deepest(shape).max(1e-4);
    let deep = (depth / denom).clamp(0.0, 1.0);
    let most = if shape.tip[2] < 0.4 { CONE_KNIFE } else { CONE_SHALLOW };
    (most + (CONE_DEEP - most) * deep) * if is_head { CONE_SKULL } else { 1.0 }
}

#[derive(Clone, Copy, Debug)]
pub struct HandCapsule {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub r: f32,
}

#[derive(Clone, Debug)]
pub struct PushHandInput {
    pub side: usize,
    pub grip: f32,
    pub parts: Vec<HandCapsule>,
}

#[derive(Clone, Debug, Default)]
struct HandMem {
    clear: bool,
    touching: bool,
    fist: bool,
    normals: [Option<[f32; 3]>; 8],
}

/// Per-planted-blade push state in bone/support local space (`blade_push.lua:91-96`).
#[derive(Clone, Debug)]
pub struct PushState {
    pub lp: [f32; 3],
    pub lq: [f32; 4],
    pub out: [f32; 3],
    pub dir: [f32; 3],
    pub rest: [f32; 3],
    pub vel: [f32; 3],
    pub depth: f32,
    pub deeper: f32,
    pub entry: [f32; 3],
    hands: [HandMem; 2],
    pulse: f32,
    limited: bool,
    felt: bool,
}

impl PushState {
    pub fn begin(lp: [f32; 3], lq: [f32; 4], out_local: [f32; 3], shape: &DropShape, depth: f32) -> Option<Self> {
        let out = unit3(out_local)?;
        let tip_local = v3_add(lp, qrot(lq, shape.tip));
        let entry = v3_add(tip_local, v3_mul(out, depth));
        Some(Self {
            lp,
            lq,
            out,
            dir: out,
            rest: out,
            vel: [0.0; 3],
            depth,
            deeper: 0.0,
            entry,
            hands: [HandMem::default(), HandMem::default()],
            pulse: 0.0,
            limited: false,
            felt: false,
        })
    }

    /// Current tilt angle in radians relative to initial entry axis (`blade_push.lua:98`).
    #[inline]
    pub fn tilt(&self) -> f32 {
        angle_between(self.out, self.dir)
    }

    /// Clear per-hand touch memories after grabbing the handle (`blade_push.lua:101`).
    pub fn grabbed(&mut self) {
        self.hands = [HandMem::default(), HandMem::default()];
    }

    /// Reconstruct blade local pose `(lp, lq)` from current `(dir, deeper)` (`blade_push.lua:103-106`).
    pub fn local_pose(&self) -> Pose {
        // The cones keep the two well under a half turn.
        let q = arc_quat(self.out, self.dir, self.out);
        let p = v3_add(
            v3_add(self.entry, qrot(q, sub3(self.lp, self.entry))),
            v3_mul(self.dir, -self.deeper),
        );
        Pose { p, q: qmul(q, self.lq) }
    }

    fn step_recoil(&mut self, dt: f32, pinned: bool) -> bool {
        let off = sub3(self.dir, self.rest);
        if !pinned {
            if len3(off) > 1e-5 {
                let k = 1.0 - (-RECOIL * dt).exp();
                if let Some(d) = unit3(sub3(self.dir, v3_mul(off, k))) {
                    self.dir = d;
                }
            }
            return len3(off) > 1e-4;
        }
        if len3(off) < 2e-4 && len3(self.vel) < 0.01 {
            self.dir = self.rest;
            self.vel = [0.0; 3];
            return false;
        }
        let mut left = dt.max(0.0);
        let w = WALL_FREQ;
        while left > 1e-6 {
            let h = left.min(1.0 / 240.0);
            let o = sub3(self.dir, self.rest);
            let acc = v3_add(v3_mul(o, -w * w), v3_mul(self.vel, -2.0 * WALL_DAMP * w));
            self.vel = v3_add(self.vel, v3_mul(acc, h));
            if let Some(d) = unit3(v3_add(self.dir, v3_mul(self.vel, h))) {
                self.dir = d;
            }
            left -= h;
        }
        true
    }
}

/// Output event produced by `step_push` (`blade_push.lua:138-210`).
#[derive(Clone, Copy, Debug)]
pub struct PushEvent {
    pub pose: Pose,
    pub out_local: [f32; 3],
    pub sunk: f32,
    pub moved: f32,
    pub depth: f32,
    pub tilt: f32,
    pub side: Option<usize>,
    pub touch: Option<usize>,
    pub limit: bool,
    pub at: Option<[f32; 3]>,
    pub strain: Option<[f32; 3]>,
    pub axis: [f32; 3],
    pub entry: [f32; 3],
}

/// Pure-math step of `blade_push.lua:133-211`.
/// `bp, bq`: support bone/entity pose in world space (identity for static world wall).
#[allow(clippy::too_many_arguments)]
pub fn step_push(
    p: &mut PushState,
    shape: &DropShape,
    bp: [f32; 3],
    bq: [f32; 4],
    hands: &[PushHandInput],
    dt: f32,
    max_cone: f32,
    pinned: bool,
    mut room_fn: impl FnMut(f32, &PushState) -> f32,
) -> Option<PushEvent> {
    let back = qinv(bq);
    let most = deepest(shape);
    let from = p.dir;
    let mut sunk = 0.0f32;
    let mut turned = false;
    let mut touching = false;
    let mut ev_side: Option<usize> = None;
    let mut ev_touch: Option<usize> = None;
    let mut ev_limit = false;
    let mut ev_at: Option<[f32; 3]> = None;
    let mut ev_strain: Option<[f32; 3]> = None;

    for hand in hands {
        if hand.side >= 2 {
            continue;
        }
        let mut on = false;
        let shut = hand.grip > CLOSING;
        if shut && !p.hands[hand.side].fist {
            p.hands[hand.side].clear = false;
        }
        for (i, part) in hand.parts.iter().take(8).enumerate() {
            if !finite3(part.a) || !finite3(part.b) {
                continue;
            }
            let cur = p.local_pose();
            let ha = qrot(back, sub3(part.a, bp));
            let hb = qrot(back, sub3(part.b, bp));
            let c0 = v3_add(cur.p, qrot(cur.q, shape.pommel));
            let c1 = v3_add(cur.p, qrot(cur.q, shape.handle[1]));
            let (_, h, c, _, t) = closest_segments_st(ha, hb, c0, c1);
            let gap = sub3(c, h);
            let away = len3(gap);
            let reach = part.r + GRIP_RADIUS;
            let mut n = unit3(gap);
            let old = p.hands[hand.side].normals[i];
            let mut deep = reach - away;
            if p.hands[hand.side].clear
                && away < CROSS
                && old.is_some()
                && (n.is_none() || dot3(n.unwrap(), old.unwrap()) < -0.2)
            {
                n = old;
                deep = reach + away;
            }
            if let Some(nv) = n {
                p.hands[hand.side].normals[i] = Some(nv);
            }
            on = on || deep > -CLEAR;
            if let Some(nv) = n {
                if deep > 0.0 && p.hands[hand.side].clear {
                    touching = true;
                    ev_side = Some(hand.side);
                    ev_at = Some(v3_add(bp, qrot(bq, c)));
                    if !p.hands[hand.side].touching {
                        p.hands[hand.side].touching = true;
                        ev_touch = Some(hand.side);
                    }
                    let push = v3_mul(nv, deep);
                    let inward = -dot3(push, p.dir);
                    if t < 0.03 && inward > deep * POMMEL_ANGLE {
                        let want = inward * (1.0 - (-SINK_RATE * dt).exp());
                        let mut free = want.min(most - p.depth - p.deeper);
                        free = free.min(room_fn(want, p)).max(0.0);
                        p.deeper += free;
                        sunk += free;
                        if free < want * 0.5 {
                            ev_limit = true;
                            ev_strain = Some(qrot(bq, v3_mul(p.dir, -inward)));
                        }
                    } else {
                        let side_v = v3_add(push, v3_mul(p.dir, inward));
                        let arm = sub3(c, p.entry);
                        let lever = dot3(arm, arm);
                        if lever > 0.0016 && len3(side_v) > 1e-5 {
                            let spin = cross3(arm, side_v);
                            let k = (1.0 - (-TURN_RATE * dt).exp()) / lever;
                            if let Some(cand) = unit3(v3_add(p.dir, v3_mul(cross3(spin, p.dir), k))) {
                                let (clamped, stopped) = within_cone(p.out, cand, max_cone);
                                p.dir = clamped;
                                p.vel = [0.0; 3];
                                turned = true;
                                if stopped {
                                    ev_limit = true;
                                    ev_strain = Some(qrot(bq, side_v));
                                }
                            }
                        }
                    }
                }
            }
        }
        if !on {
            let m = &mut p.hands[hand.side];
            m.clear = true;
            m.touching = false;
            m.fist = shut;
        }
    }

    if touching {
        if !pinned {
            p.rest = within_cone(p.dir, p.rest, ELASTIC).0;
        }
    } else if !p.step_recoil(dt, pinned) {
        return None;
    }

    let moved = if turned { angle_between(from, p.dir) } else { 0.0 };
    let new_pose = p.local_pose();
    Some(PushEvent {
        pose: new_pose,
        out_local: p.dir,
        sunk,
        moved,
        depth: p.depth + p.deeper,
        tilt: angle_between(p.out, p.dir),
        side: ev_side,
        touch: ev_touch,
        limit: ev_limit,
        at: ev_at,
        strain: ev_strain,
        axis: qrot(bq, v3_mul(p.dir, -1.0)),
        entry: v3_add(bp, qrot(bq, p.entry)),
    })
}

/// Build the 5-capsule hand collider in world space directly from live VRIK skeleton bones (`blade_push.lua:218-252`).
/// Zero RTTI round-trips: reads `body_frame_read` + `fk_bone_model_pos` directly from `cvr-rig`.
pub fn read_hand_capsules(side: usize, palm_world: [f32; 3]) -> Option<Vec<HandCapsule>> {
    if side >= 2 || !finite3(palm_world) {
        return None;
    }
    let mut bpos = [0.0f32; 3];
    let mut brot = [0.0f32, 0.0, 0.0, 1.0];
    let mut byaw = 0.0f32;
    if !unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
        return None;
    }
    let fq = qnorm(brot)?;
    let mut pts = [[0.0f32; 3]; 7];
    for (i, &bone_idx) in BONES[side].iter().enumerate() {
        let local = cvr_rig::vrik::fk_bone_model_pos(bone_idx)?;
        if !finite3(local) {
            return None;
        }
        pts[i] = v3_add(bpos, qrot(fq, local));
    }
    if len3(sub3(pts[0], palm_world)) > WRIST_GAP {
        return None;
    }
    let finger = |from: [f32; 3], to: [f32; 3]| -> HandCapsule {
        let b = unit3(sub3(to, from))
            .map(|w| v3_add(to, v3_mul(w, 0.018)))
            .unwrap_or(to);
        HandCapsule { a: from, b, r: 0.010 }
    };
    let palm_base = v3_add(pts[0], v3_mul(sub3(pts[2], pts[0]), 0.45));
    Some(vec![
        HandCapsule { a: palm_base, b: pts[2], r: 0.030 },
        HandCapsule { a: pts[1], b: pts[3], r: 0.017 },
        finger(pts[1], pts[4]),
        finger(pts[2], pts[5]),
        finger(pts[3], pts[6]),
    ])
}

/// Apply exact `blade_push.lua:259-274` tactile haptics from a `PushEvent`.
pub fn emit_push_haptics(p: &mut PushState, e: &PushEvent) {
    if let Some(touch_side) = e.touch {
        p.felt = true;
        play_haptic(if touch_side == 0 { 1 } else { 2 }, 0.30, 22.0);
    }
    let Some(side) = e.side else {
        return;
    };
    p.pulse += e.sunk / FEEL_SINK + e.moved / FEEL_TURN;
    let mask = if side == 0 { 1 } else { 2 };
    if e.limit && !p.limited {
        play_haptic(mask, 0.65, 40.0);
        p.pulse = 0.0;
    } else if p.pulse >= 1.0 {
        play_haptic(mask, (0.16 + 0.10 * p.pulse).min(0.55), 18.0);
        p.pulse = 0.0;
    }
    p.limited = e.limit;
}

/// Convenience per-frame runner for a planted blade in support frame `(bp, bq)` (`blade_push.lua:277-328`).
#[allow(clippy::too_many_arguments)]
pub fn tick_planted_push(
    push: &mut Option<PushState>,
    lp: [f32; 3],
    lq: [f32; 4],
    out_local: [f32; 3],
    shape: &DropShape,
    depth: f32,
    is_head: bool,
    pinned: bool,
    bp: [f32; 3],
    bq: [f32; 4],
    snap: &HandWorldSnapshot,
    grips: [f32; 2],
    dt: f32,
    ray_room: impl FnMut([f32; 3], [f32; 3]) -> Option<[f32; 3]>,
) -> Option<PushEvent> {
    let low = v3_add(bp, qrot(bq, v3_add(lp, qrot(lq, shape.pommel))));
    let high = v3_add(bp, qrot(bq, v3_add(lp, qrot(lq, shape.handle[1]))));
    let mut hands = Vec::with_capacity(2);
    let mut near = false;
    if snap.valid {
        for side in 0..2 {
            if !snap.hand_valid[side] {
                continue;
            }
            let palm = snap.hand_world_pos[side];
            if !finite3(palm) {
                continue;
            }
            let (dist, _, _, _, _) = closest_segments_st(palm, palm, low, high);
            let close = dist < NEAR;
            let parts = if close {
                read_hand_capsules(side, palm)
                    .unwrap_or_else(|| vec![HandCapsule { a: palm, b: palm, r: PALM_RADIUS }])
            } else {
                Vec::new()
            };
            hands.push(PushHandInput { side, grip: grips[side], parts });
            near = near || close;
        }
    }
    if !near && push.is_none() {
        return None;
    }
    if push.is_none() {
        *push = PushState::begin(lp, lq, out_local, shape, depth);
    }
    let p = push.as_mut()?;
    let max_cone = cone(depth, shape, is_head, pinned).max(p.tilt());
    let mut ray_fn = ray_room;
    let ev = step_push(p, shape, bp, bq, &hands, dt, max_cone, pinned, |want, st| {
        if pinned {
            return 0.0;
        }
        let cur = st.local_pose();
        let tip = v3_add(bp, qrot(bq, v3_add(cur.p, qrot(cur.q, shape.tip))));
        let Some(ahead) = unit3(qrot(bq, st.dir)) else {
            return want;
        };
        let a = v3_add(tip, v3_mul(ahead, 0.05));
        let b = v3_add(tip, v3_mul(ahead, -want - 0.02));
        if let Some(hit_pt) = ray_fn(a, b) {
            (dot3(sub3(tip, hit_pt), ahead) - 0.004).max(0.0)
        } else {
            want
        }
    });
    if let Some(ref e) = ev {
        emit_push_haptics(p, e);
    } else if p.felt {
        p.felt = false;
    }
    ev
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mechanics::blade_protocol::balance::{KATANA_DROP_SHAPE, KNIFE_DROP_SHAPE, Q_ID};

    #[test]
    fn cone_matches_flesh_skull_knife_and_wall_rules() {
        assert!((cone(0.0, &KATANA_DROP_SHAPE, false, true) - WALL_CONE).abs() < 1e-5);
        assert!((cone(0.0, &KATANA_DROP_SHAPE, false, false) - CONE_SHALLOW).abs() < 1e-5);
        assert!((cone(1.0, &KATANA_DROP_SHAPE, false, false) - CONE_DEEP).abs() < 1e-5);
        assert!((cone(0.0, &KNIFE_DROP_SHAPE, false, false) - CONE_KNIFE).abs() < 1e-5);
        assert!((cone(0.0, &KATANA_DROP_SHAPE, true, false) - CONE_SHALLOW * CONE_SKULL).abs() < 1e-5);
    }

    #[test]
    fn pommel_push_sinks_blade_and_side_push_tilts_within_cone() {
        let shape = KATANA_DROP_SHAPE;
        // Blade pointing +Z into flesh (so out_local = -Z).
        let mut p = PushState::begin([0.0, 0.0, 0.0], Q_ID, [0.0, 0.0, -1.0], &shape, 0.25).unwrap();
        // First frame: hand far away to establish `clear = true`.
        let clear_hands = vec![PushHandInput {
            side: 1,
            grip: 0.0,
            parts: vec![HandCapsule { a: [0.5, 0.0, 0.0], b: [0.5, 0.0, 0.0], r: PALM_RADIUS }],
        }];
        let _ = step_push(&mut p, &shape, [0.0; 3], Q_ID, &clear_hands, 0.016, CONE_SHALLOW, false, |w, _| w);

        // Push axially on the pommel toward +Z (into the wound).
        let pommel_z = shape.pommel[2];
        let push_pommel = vec![PushHandInput {
            side: 1,
            grip: 0.0,
            parts: vec![HandCapsule {
                a: [0.0, 0.0, pommel_z - 0.03],
                b: [0.0, 0.0, pommel_z - 0.03],
                r: PALM_RADIUS,
            }],
        }];
        let ev = step_push(&mut p, &shape, [0.0; 3], Q_ID, &push_pommel, 0.016, CONE_SHALLOW, false, |w, _| w)
            .expect("pommel push event");
        assert!(ev.sunk > 0.002, "expected axial sink > 2 mm, got {}", ev.sunk);
        assert!(ev.depth > 0.25);

        // Push sideways on the handle (+X) -> tilts blade within cone.
        let mid_z = 0.5 * (shape.pommel[2] + shape.handle[1][2]);
        let push_side = vec![PushHandInput {
            side: 1,
            grip: 0.0,
            parts: vec![HandCapsule {
                a: [-0.03, 0.0, mid_z],
                b: [-0.03, 0.0, mid_z],
                r: PALM_RADIUS,
            }],
        }];
        let mut tilt = 0.0f32;
        for _ in 0..40 {
            if let Some(e) = step_push(&mut p, &shape, [0.0; 3], Q_ID, &push_side, 0.016, CONE_SHALLOW, false, |w, _| w) {
                tilt = e.tilt;
            }
        }
        // The handle gives way until the palm no longer presses it: 3.1 cm, 72 cm from the wound.
        assert!((tilt - 0.0429).abs() < 0.002, "tilt={tilt}");
    }

    #[test]
    fn a_pushed_blade_turns_about_the_place_where_it_goes_in() {
        for (shape, cone) in [(KNIFE_DROP_SHAPE, WALL_CONE), (KATANA_DROP_SHAPE, WALL_CONE), (KATANA_DROP_SHAPE, CONE_SHALLOW)] {
            let depth = 0.03;
            let mut p = PushState::begin([0.0; 3], Q_ID, [0.0, 0.0, -1.0], &shape, depth).unwrap();
            let mid_z = 0.5 * (shape.pommel[2] + shape.handle[1][2]);
            let hand = |x: f32| {
                let at = [x, 0.0, mid_z];
                vec![PushHandInput { side: 1, grip: 0.0, parts: vec![HandCapsule { a: at, b: at, r: PALM_RADIUS }] }]
            };
            let mut pose = Pose { p: [0.0; 3], q: Q_ID };
            for x in [-0.5, -0.03, -0.03, -0.03, -0.03, -0.03, -0.03] {
                if let Some(e) = step_push(&mut p, &shape, [0.0; 3], Q_ID, &hand(x), 0.016, cone, true, |_, _| 0.0) {
                    pose = e.pose;
                }
            }
            let at = |v: [f32; 3]| v3_add(pose.p, qrot(pose.q, v));
            let hole = v3_add(shape.tip, [0.0, 0.0, -depth]);
            assert!(len3(sub3(at(hole), hole)) < 1e-4, "it slid out of its hole: {:?}", at(hole));
            let gone = sub3(at(shape.pommel), shape.pommel);
            assert!(gone[0] > 0.01 && gone[0] <= 1.2 * cone.sin() * (hole[2] - shape.pommel[2]), "the handle goes with the hand: {gone:?}");
        }
    }

    #[test]
    fn wall_pinned_blade_vibrates_and_settles_with_240hz_spring() {
        let shape = KATANA_DROP_SHAPE;
        let mut p = PushState::begin([0.0, 0.0, 0.0], Q_ID, [0.0, 0.0, -1.0], &shape, 0.06).unwrap();
        // Deflect slightly to wall cone edge, then release with no hands.
        p.dir = unit3([WALL_CONE.sin(), 0.0, -WALL_CONE.cos()]).unwrap();
        let mut sign_changes = 0;
        let mut prev_x = p.dir[0];
        let mut settled = false;
        for _ in 0..300 {
            let res = step_push(&mut p, &shape, [0.0; 3], Q_ID, &[], 1.0 / 90.0, WALL_CONE, true, |_, _| 0.0);
            if res.is_none() {
                settled = true;
                break;
            }
            if p.dir[0] * prev_x < 0.0 {
                sign_changes += 1;
            }
            prev_x = p.dir[0];
        }
        assert!(sign_changes >= 2, "expected damped wall oscillation, sign_changes={sign_changes}");
        assert!(settled || angle_between(p.dir, p.rest) < 0.01);
    }
}
