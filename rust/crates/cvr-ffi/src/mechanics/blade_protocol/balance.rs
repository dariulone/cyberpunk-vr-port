//! 1:1 Rust port of Blade Protocol VR 0.9.33 (`d0aad66`):
//! - `free_grip.lua`: curved-blade geometry, tangent section frames, handle/blade grips, continuous trigger slide, guard clearance.
//! - `blade_hand.lua`: 766-bone reference weapon slots (`23->26`, `24->28`), calibrated Satori hilt pose (`fit_hilt`),
//!   live FK `hilt_limit` guard clearance (thumb/index/pinky distal tips vs `GUARD = +0.009 m`), `VRGraspSeat` surface fit,
//!   and `blade_push.lua` live FK palm/fingertip pad reader (`±0.0175 m` index tip).
//! - `blade_balance.lua`: tip & flat inverted-pendulum balance on open palm or extended index tip, pre-release brace,
//!   sub-stepped (`1/144 s`) inertial hand-reference damping, knife soft-gravity ramp, flat support deadzone,
//!   and angled upward finger-pop flip launch.
//! - `katana_drop.lua::Drop.step` & `Drop.throwOf`: rigid-bar tumble, wall/floor bounce, friction, lie-flat & topple.

#![allow(dead_code)]

use super::{cross3, dot3, len3, qmul, qrot, sub3, v3_add, v3_mul};

// ---------------------------------------------------------------------------
// Math & Pose primitives (matching `free_grip.lua` exact conventions)
// ---------------------------------------------------------------------------

pub const Q_ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

#[inline]
pub fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite()
        && v[1].is_finite()
        && v[2].is_finite()
        && v[0].abs() < 1e6
        && v[1].abs() < 1e6
        && v[2].abs() < 1e6
}

#[inline]
pub fn qinv(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

#[inline]
pub fn qnorm(mut q: [f32; 4]) -> Option<[f32; 4]> {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !n.is_finite() || !(0.5..1.5).contains(&n) {
        return None;
    }
    for c in &mut q {
        *c /= n;
    }
    Some(q)
}

#[inline]
pub fn qnlerp(a: [f32; 4], mut b: [f32; 4], u: f32) -> [f32; 4] {
    let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if d < 0.0 {
        for c in &mut b {
            *c = -*c;
        }
    }
    qnorm([
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
        a[3] + (b[3] - a[3]) * u,
    ])
    .unwrap_or(b)
}

#[inline]
pub fn cap3(v: [f32; 3], max_len: f32) -> [f32; 3] {
    let n = len3(v);
    if n > max_len && n > 1e-6 {
        v3_mul(v, max_len / n)
    } else {
        v
    }
}

#[inline]
pub fn turned(q: [f32; 4], w: [f32; 3]) -> [f32; 4] {
    let a = len3(w);
    if a < 1e-9 {
        return q;
    }
    let s = (a * 0.5).sin() / a;
    qnorm(qmul([w[0] * s, w[1] * s, w[2] * s, (a * 0.5).cos()], q)).unwrap_or(q)
}

#[inline]
pub fn arc_quat(a: [f32; 3], b: [f32; 3], side: [f32; 3]) -> [f32; 4] {
    let c = cross3(a, b);
    let w = 1.0 + dot3(a, b);
    if w < 1e-6 {
        return [side[0], side[1], side[2], 0.0];
    }
    let inv_s = 1.0 / (2.0 * w).sqrt();
    qnorm([c[0] * inv_s, c[1] * inv_s, c[2] * inv_s, (w * 0.5).sqrt()]).unwrap_or(Q_ID)
}

#[inline]
pub fn apart(a: Pose, b: Pose) -> (f32, f32) {
    let d = (a.q[0] * b.q[0] + a.q[1] * b.q[1] + a.q[2] * b.q[2] + a.q[3] * b.q[3])
        .abs()
        .min(1.0);
    (len3(sub3(a.p, b.p)), (2.0 * d.acos()).to_degrees())
}

#[inline]
pub fn quat_deg(q: [f32; 4]) -> f32 {
    (2.0 * q[3].abs().clamp(0.0, 1.0).acos()).to_degrees()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub p: [f32; 3],
    pub q: [f32; 4],
}

impl Default for Pose {
    fn default() -> Self {
        Self { p: [0.0; 3], q: Q_ID }
    }
}

impl Pose {
    #[inline]
    pub fn join(self, b: Pose) -> Pose {
        Pose {
            p: v3_add(self.p, qrot(self.q, b.p)),
            q: qnorm(qmul(self.q, b.q)).unwrap_or(Q_ID),
        }
    }

    #[inline]
    pub fn invert(self) -> Pose {
        let q = qinv(self.q);
        Pose {
            p: qrot(q, [-self.p[0], -self.p[1], -self.p[2]]),
            q,
        }
    }

    #[inline]
    pub fn within(self, b: Pose) -> Pose {
        self.invert().join(b)
    }
}

// ---------------------------------------------------------------------------
// 1. `free_grip.lua` (exact constants & curved-blade grip math)
// ---------------------------------------------------------------------------

pub const GRIP_SNAP_DEG: f32 = 15.0;
pub const GRIP_SLIP: f32 = 0.03;
pub const GRIP_HAND: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GripShape {
    pub palm: f32,
    pub low: f32,
    pub high: f32,
    pub back: f32,
    pub guard: f32,
    pub handle: [f32; 2],
    pub edge: Option<f32>,
    pub top: Option<f32>,
    pub tip: f32,
    pub curve: f32,
}

pub const SWORD_GRIP: GripShape = GripShape {
    palm: -0.055,
    low: -0.207,
    high: -0.050,
    back: -0.050,
    guard: 0.009,
    handle: [-0.25, 0.009],
    edge: Some(0.13),
    top: Some(0.80),
    tip: 0.878,
    curve: -0.0382,
};

pub const KNIFE_GRIP: GripShape = GripShape {
    palm: -0.040,
    low: -0.055,
    high: -0.030,
    back: -0.004,
    guard: 0.010,
    handle: [-0.09, 0.01],
    edge: None,
    top: None,
    tip: 0.205,
    curve: -0.01,
};

#[derive(Clone, Copy, Debug)]
pub struct PalmFrame {
    pub c: [f32; 3],
    pub a: [f32; 3],
    pub e: [f32; 3],
}

#[derive(Clone, Copy, Debug)]
pub struct SurfaceDesc {
    pub pose: Pose,
    pub side: usize, // 0 left, 1 right
    pub code: i32,
    pub half: [f32; 3],
}

#[derive(Clone, Copy, Debug)]
pub struct BladeHold {
    pub pose: Pose,
    pub t: f32,
    pub reversed: bool,
    pub blade: bool,
    pub guard_max: Option<f32>,
    pub surface: Option<SurfaceDesc>,
    pub local_knife: bool,
    pub follow_slot: bool,
}

#[inline]
pub fn grip_point(shape: &GripShape, t: f32) -> [f32; 3] {
    let y = if t > 0.0 {
        shape.curve * (t / shape.tip).powi(2)
    } else {
        0.0
    };
    [0.0, y, t]
}

pub fn grip_frame(home: Pose, shape: &GripShape) -> Option<PalmFrame> {
    let q = qnorm(home.q)?;
    if !finite3(home.p) {
        return None;
    }
    Some(PalmFrame {
        c: v3_add(home.p, qrot(q, grip_point(shape, shape.palm))),
        a: qrot(q, [0.0, 0.0, 1.0]),
        e: qrot(q, [0.0, 1.0, 0.0]),
    })
}

pub fn grip_mirror(f: PalmFrame) -> PalmFrame {
    PalmFrame {
        c: [-f.c[0], -f.c[1], -f.c[2]],
        a: [-f.a[0], -f.a[1], -f.a[2]],
        e: [-f.e[0], -f.e[1], -f.e[2]],
    }
}

fn straight(f: PalmFrame, raw: Pose) -> ([f32; 4], bool) {
    let along = qrot(raw.q, [0.0, 0.0, 1.0]);
    let reversed = dot3(along, f.a) < 0.0;
    let axis = if reversed { [-f.a[0], -f.a[1], -f.a[2]] } else { f.a };
    let mut q = qnorm(qmul(arc_quat(along, axis, f.e), raw.q)).unwrap_or(raw.q);
    let edge = qrot(q, [0.0, 1.0, 0.0]);
    let wanted = if dot3(edge, f.e) < 0.0 { [-f.e[0], -f.e[1], -f.e[2]] } else { f.e };
    if dot3(edge, wanted) > GRIP_SNAP_DEG.to_radians().cos() {
        q = qnorm(qmul(arc_quat(edge, wanted, axis), q)).unwrap_or(q);
    }
    (q, reversed)
}

#[inline]
fn seated(f: PalmFrame, shape: &GripShape, q: [f32; 4], t: f32) -> [f32; 3] {
    sub3(f.c, qrot(q, grip_point(shape, t)))
}

pub fn grip_settle(
    f: PalmFrame,
    raw: Pose,
    shape: &GripShape,
    only_handle: bool,
    only_blade: bool,
) -> Option<BladeHold> {
    let q_in = qnorm(raw.q)?;
    if !finite3(raw.p) {
        return None;
    }
    let raw = Pose { p: raw.p, q: q_in };
    let (q, reversed) = straight(f, raw);
    let mut t = qrot(qinv(raw.q), sub3(f.c, raw.p))[2];
    let blade = match (shape.edge, shape.top) {
        (Some(edge), Some(_)) if !only_handle => {
            only_blade || t > (shape.handle[1] + edge) * 0.5 + 0.02
        }
        _ => false,
    };
    if blade {
        t = t.clamp(shape.edge.unwrap(), shape.top.unwrap());
    } else {
        t = t.clamp(shape.low, if reversed { shape.back } else { shape.high });
    }
    Some(BladeHold {
        pose: Pose { p: seated(f, shape, q, t), q },
        t,
        reversed,
        blade,
        guard_max: None,
        surface: None,
        local_knife: false,
        follow_slot: false,
    })
}

pub fn grip_natural(f: PalmFrame, hold: &BladeHold, shape: &GripShape) -> bool {
    !hold.blade
        && (hold.t - shape.palm).abs() < GRIP_SLIP
        && dot3(qrot(hold.pose.q, [0.0, 0.0, 1.0]), f.a) > 0.9999
        && dot3(qrot(hold.pose.q, [0.0, 1.0, 0.0]), f.e) > 0.9999
}

pub fn grip_support(
    f: PalmFrame,
    raw: Pose,
    shape: &GripShape,
    lead_t: f32,
    want_blade: bool,
) -> Option<BladeHold> {
    let q_in = qnorm(raw.q)?;
    if !finite3(raw.p) {
        return None;
    }
    let raw = Pose { p: raw.p, q: q_in };
    let (q, reversed) = straight(f, raw);
    let mut t = qrot(qinv(raw.q), sub3(f.c, raw.p))[2];
    let (lo, hi, blade) = if want_blade && shape.edge.is_some() && shape.top.is_some() {
        (shape.edge.unwrap(), shape.top.unwrap(), true)
    } else {
        (shape.low, shape.high, false)
    };
    let (below, above) = (lead_t - GRIP_HAND, lead_t + GRIP_HAND);
    if below >= lo && !(blade && t > lead_t && above <= hi) {
        t = t.clamp(lo, hi.min(below));
    } else if above <= hi {
        t = t.clamp(lo.max(above), hi);
    } else {
        t = if lead_t - lo >= hi - lead_t { lo } else { hi };
    }
    Some(BladeHold {
        pose: Pose { p: seated(f, shape, q, t), q },
        t,
        reversed,
        blade,
        guard_max: None,
        surface: None,
        local_knife: false,
        follow_slot: false,
    })
}

/// Returns `(distance, is_blade)`.
pub fn grip_gap(p: [f32; 3], q: [f32; 4], hand: [f32; 3], shape: &GripShape) -> Option<(f32, bool)> {
    let q = qnorm(q)?;
    if !finite3(p) || !finite3(hand) {
        return None;
    }
    let at = qrot(qinv(q), sub3(hand, p));
    let far = |lo: f32, hi: f32| len3(sub3(at, grip_point(shape, at[2].clamp(lo, hi))));
    let handle = far(shape.handle[0], shape.handle[1]);
    if let (Some(edge), Some(top)) = (shape.edge, shape.top) {
        let blade = far(edge, top + 0.04);
        if blade < handle {
            return Some((blade, true));
        }
    }
    Some((handle, false))
}

/// Tangent frame of curved blade at `hold.t` (`free_grip.lua:151-155`).
pub fn grip_section(hold: &BladeHold, shape: &GripShape) -> Pose {
    let slope = if hold.blade {
        2.0 * shape.curve * hold.t / (shape.tip * shape.tip)
    } else {
        0.0
    };
    let angle = -0.5 * slope.atan();
    Pose {
        p: grip_point(shape, hold.t),
        q: [angle.sin(), 0.0, 0.0, angle.cos()],
    }
}

#[inline]
pub fn grip_center(h: &BladeHold) -> [f32; 3] {
    v3_add(h.pose.p, qrot(h.pose.q, grip_point(&SWORD_GRIP, h.t)))
}

fn move_to(h: &mut BladeHold, t: f32) -> bool {
    if (t - h.t).abs() < 1e-5 {
        return false;
    }
    let contact = h.pose.join(grip_section(h, &SWORD_GRIP));
    h.t = t;
    let res = contact.join(grip_section(h, &SWORD_GRIP).invert());
    h.pose = res;
    true
}

pub fn grip_slide(h: &mut BladeHold, fixed: Option<&BladeHold>, step: f32) -> bool {
    let (mut lo, mut hi) = if h.blade {
        (SWORD_GRIP.edge.unwrap(), SWORD_GRIP.top.unwrap())
    } else {
        (SWORD_GRIP.low, h.guard_max.unwrap_or(SWORD_GRIP.high))
    };
    if let Some(fx) = fixed {
        if h.t < fx.t {
            hi = hi.min(fx.t - GRIP_HAND);
        } else {
            lo = lo.max(fx.t + GRIP_HAND);
        }
    }
    if lo > hi {
        return false;
    }
    move_to(h, (h.t + step).clamp(lo, hi))
}

pub fn grip_guard(h: &mut BladeHold, other: Option<&mut BladeHold>) -> bool {
    if h.blade || h.surface.is_none() {
        return false;
    }
    let mut t = h.t.min(h.guard_max.unwrap_or(SWORD_GRIP.high));
    let mut moved = false;
    if let Some(o) = other {
        if o.surface.is_some() && !o.blade {
            if h.t > o.t {
                moved = move_to(o, o.t.min(t - GRIP_HAND));
            } else {
                t = t.min(o.t - GRIP_HAND);
            }
        }
    }
    move_to(h, SWORD_GRIP.low.max(t)) || moved
}

// ---------------------------------------------------------------------------
// 2. `blade_hand.lua`: 766-bone reference slots, calibrated Satori hilt,
//    live FK `hilt_limit`, `VRGraspSeat` surface fit, and FK finger pads.
// ---------------------------------------------------------------------------

/// Reference `WeaponLeft` (26) & `WeaponRight` (28) in wrist frames 23 & 24 (`blade_hand.lua:23-26`).
pub fn reference_slot(side: usize) -> Pose {
    if side == 0 {
        Pose {
            p: [0.087_285, -0.042_12, -0.020_95],
            q: qnorm([-0.506_438_6, -0.507_859_6, 0.513_835_9, -0.470_713_5]).unwrap_or(Q_ID),
        }
    } else {
        Pose {
            p: [-0.087_285, 0.042_12, 0.020_95],
            q: qnorm([-0.470_713_6, 0.513_835_9, 0.507_859_6, 0.506_438_6]).unwrap_or(Q_ID),
        }
    }
}

/// Calibrated Satori hilt anchors in each wrist frame (`blade_hand.lua:31-36`).
pub fn hilt_anchor(side: usize) -> Pose {
    let katana = Pose {
        p: [-0.064_730, 0.032_000, 0.029_430],
        q: qnorm([-0.617_781, 0.375_381, 0.616_113, 0.312_796]).unwrap_or(Q_ID),
    };
    let wrist = Pose {
        p: [0.028_279_11, -0.039_856_24, 0.079_125_64],
        q: qnorm([0.234_895_32, 0.022_236_2, -0.961_736_26, 0.139_259]).unwrap_or(Q_ID),
    };
    if side == 0 {
        wrist.within(katana).join(Pose { p: [0.0, 0.0, -0.115_002], q: Q_ID })
    } else {
        katana.join(Pose { p: [0.0, 0.0, -0.050_151], q: Q_ID })
    }
}

pub fn fit_hilt(side: usize, hold: &BladeHold, part: Pose) -> BladeHold {
    let contact = hilt_anchor(side);
    let mut q = contact.q;
    if hold.reversed {
        q = qmul(q, [0.0, 1.0, 0.0, 0.0]);
    }
    let roll = qmul(qinv(q), hold.pose.q);
    if roll[2].abs() > roll[3].abs() {
        q = qmul(q, [0.0, 0.0, 1.0, 0.0]);
    }
    let aim = Pose { p: contact.p, q };
    let surf_pose = reference_slot(side).within(aim);
    let mut settled = BladeHold {
        pose: aim.join(part.invert()),
        t: hold.t,
        reversed: hold.reversed,
        blade: false,
        guard_max: hold.guard_max,
        surface: Some(SurfaceDesc {
            pose: surf_pose,
            side,
            code: 0,
            half: [0.014, 0.020, 0.085],
        }),
        local_knife: false,
        follow_slot: false,
    };
    grip_guard(&mut settled, None);
    settled
}

pub fn home_hilt_pose(side: usize, t: f32) -> BladeHold {
    let seed = BladeHold {
        pose: Pose { p: [0.0; 3], q: hilt_anchor(side).q },
        t,
        reversed: false,
        blade: false,
        guard_max: None,
        surface: None,
        local_knife: false,
        follow_slot: false,
    };
    fit_hilt(side, &seed, grip_section(&seed, &SWORD_GRIP))
}

/// Live FK weapon-slot transform relative to wrist (`23->26` left, `24->28` right) (`blade_hand.lua:125-135`).
pub fn live_finger_slot(side: usize) -> Option<Pose> {
    let wrist = 23 + side;
    let weapon = 26 + 2 * side;
    let (ap, aq) = cvr_rig::vrik::fk_bone_model_pose(wrist)?;
    let (bp, bq) = cvr_rig::vrik::fk_bone_model_pose(weapon)?;
    let slot = Pose { p: ap, q: aq }.within(Pose { p: bp, q: bq });
    let reach = len3(slot.p);
    (0.015..=0.18).contains(&reach).then_some(slot)
}

/// Live FK guard clearance (`blade_hand.lua:156-188`): measures actual thumb/index/pinky distal tips
/// in blade coordinates and returns the maximum safe `t <= GUARD - 0.004 - extent` so fingers never clip the guard.
pub fn live_hilt_limit(side: usize, hold: &BladeHold) -> Option<f32> {
    if hold.blade || hold.surface.is_none_or(|s| s.side != side) {
        return None;
    }
    let (origin, q) = cvr_rig::vrik::fk_bone_model_pose(23 + side)?;
    let blade = Pose { p: origin, q }.join(hold.pose);
    let inv = qinv(blade.q);
    let i = side * 5;
    let j = side * 4;
    let specs: [(usize, f32, Option<f32>); 8] = [
        (45 + i, 0.012, None),
        (55 + i, 0.011, Some(0.0264)),
        (46 + i, 0.011, None),
        (56 + i, 0.010, None),
        (65 + j, 0.009, Some(0.0175)),
        (49 + i, 0.010, None),
        (59 + i, 0.009, None),
        (68 + j, 0.008, Some(0.0137)),
    ];
    let mut extent = -1.0f32;
    for (idx, radius, tip) in specs {
        let p = cvr_rig::vrik::fk_bone_model_pos(idx)?;
        let pt = qrot(inv, sub3(p, blade.p));
        let mut high = pt[2];
        if let Some(tip_len) = tip {
            let turn = cvr_rig::vrik::fk_bone_model_rot(idx)?;
            let dir_x = if side == 0 { tip_len } else { -tip_len };
            let end_off = qrot(qmul(inv, turn), [dir_x, 0.0, 0.0]);
            high += end_off[2].max(0.0);
        }
        let span = high + radius - hold.t;
        if span > extent {
            extent = span;
        }
    }
    if !(0.015..=0.115).contains(&extent) {
        return None;
    }
    Some((SWORD_GRIP.guard - 0.004 - extent).clamp(-0.100, SWORD_GRIP.high))
}

/// Fit a blade/handle hold onto a hand using calibrated `fit_hilt` (handle) or native `VRGraspSeat` (curved blade)
/// (`blade_hand.lua:192-220`).
pub fn fit_surface_hold(side: usize, hold: &BladeHold, shape: &GripShape) -> Option<BladeHold> {
    if shape.tip != SWORD_GRIP.tip || !finite3(hold.pose.p) || qnorm(hold.pose.q).is_none() {
        return None;
    }
    if let Some(s) = hold.surface {
        return (s.side == side).then_some(*hold);
    }
    let part = grip_section(hold, shape);
    if !hold.blade && (side == 1 || cvr_rig::vrik::two_hand::katana_hilt_grip_19().is_some()) {
        return Some(fit_hilt(side, hold, part));
    }
    let seed = hold.pose.join(part);
    let local_pose = reference_slot(side).within(seed);
    let (code, half) = if hold.blade {
        (0i32, [0.005f32, 0.018, 0.085])
    } else {
        (2i32, [0.014f32, 0.014, 0.085])
    };
    let mut out_p = [0.0f32; 3];
    let mut out_q = Q_ID;
    let ok = unsafe {
        cvr_rig::vrik::grasp::cvr_grasp_seat(
            side as i32,
            code,
            half.as_ptr(),
            local_pose.p.as_ptr(),
            local_pose.q.as_ptr(),
            out_p.as_mut_ptr(),
            out_q.as_mut_ptr(),
        )
    };
    if !ok || !finite3(out_p) {
        return None;
    }
    let q = qnorm(out_q)?;
    let surface = SurfaceDesc {
        pose: Pose { p: out_p, q },
        side,
        code,
        half,
    };
    let target = reference_slot(side).join(surface.pose);
    let reach = len3(target.p);
    let (gap, turn) = apart(seed, target);
    if !(0.025..=0.16).contains(&reach) || gap > 0.095 || turn > 100.0 {
        return None;
    }
    let mut settled = BladeHold {
        pose: target.join(part.invert()),
        t: hold.t,
        reversed: hold.reversed,
        blade: hold.blade,
        guard_max: None,
        surface: Some(surface),
        local_knife: false,
        follow_slot: false,
    };
    grip_guard(&mut settled, None);
    Some(settled)
}

/// Convert a world-space weapon pose `(p_world, q_world)` into wrist-bone-local `Pose` (`blade_hand.lua:80-93`).
pub fn world_pose_in_wrist(side: usize, p_world: [f32; 3], q_world: [f32; 4]) -> Option<Pose> {
    let q_world = qnorm(q_world)?;
    if !finite3(p_world) {
        return None;
    }
    let (wrist_p, wrist_q) = cvr_rig::vrik::fk_bone_model_pose(23 + side)?;
    let mut bpos = [0.0f32; 3];
    let mut brot = Q_ID;
    let mut byaw = 0.0f32;
    if !unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
        return None;
    }
    let frot = qnorm(brot)?;
    let inv_f = qinv(frot);
    let here_model = qrot(inv_f, sub3(p_world, bpos));
    let seen_q = qnorm(qmul(inv_f, q_world))?;
    Some(Pose { p: wrist_p, q: wrist_q }.within(Pose { p: here_model, q: seen_q }))
}

// ---------------------------------------------------------------------------
// 3. `blade_balance.lua` + `blade_push.lua` FK palm/index pads + rigid-bar drop
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct DropShape {
    pub center: [f32; 3],
    pub tip: [f32; 3],
    pub pommel: [f32; 3],
    pub handle: [[f32; 3]; 2],
    pub inertia: f32,
    pub pull_min: f32,
    pub pull_left: f32,
    pub grip: GripShape,
    pub is_knife: bool,
}

pub const KATANA_DROP_SHAPE: DropShape = DropShape {
    center: [0.0, -0.01, 0.25],
    tip: [0.0, -0.038, 0.878],
    pommel: [0.0, 0.0, -0.24],
    handle: [[0.0, 0.0, -0.18], [0.0, 0.0, 0.05]],
    inertia: 0.10,
    pull_min: 0.08,
    pull_left: 0.02,
    grip: SWORD_GRIP,
    is_knife: false,
};

pub const KNIFE_DROP_SHAPE: DropShape = DropShape {
    center: [0.0, 0.0, 0.04],
    tip: [0.0, -0.01, 0.205],
    pommel: [0.0, 0.0, -0.10],
    handle: [[0.0, 0.0, -0.09], [0.0, 0.0, 0.01]],
    inertia: 0.010,
    pull_min: 0.04,
    pull_left: 0.01,
    grip: KNIFE_GRIP,
    is_knife: true,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct BalancePads {
    pub palm: Option<[f32; 3]>,
    pub index: Option<[f32; 3]>,
}

/// Read live FK open-palm & extended-index-tip support pads in world space
/// (`blade_push.lua:201-231` + `blade_balance.lua:17-32`).
pub fn read_balance_pads(side: usize, pointing: bool) -> Option<BalancePads> {
    let mut bpos = [0.0f32; 3];
    let mut brot = Q_ID;
    let mut byaw = 0.0f32;
    if !unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
        return None;
    }
    let frot = qnorm(brot)?;
    let to_world = |m: [f32; 3]| v3_add(bpos, qrot(frot, m));
    // Exact `blade_push.lua::BONES`: wrist(23/24), middle_mcp(47/52), index_mcp(46/51), pinky_mcp(49/54), index_distal(65/69)
    let i = side * 5;
    let j = side * 4;
    let wrist = to_world(cvr_rig::vrik::fk_bone_model_pos(23 + side)?);
    let mid_b = to_world(cvr_rig::vrik::fk_bone_model_pos(47 + i)?);
    let idx_a = to_world(cvr_rig::vrik::fk_bone_model_pos(46 + i)?);
    let pinky = to_world(cvr_rig::vrik::fk_bone_model_pos(49 + i)?);
    let (idx_d_m, idx_d_q) = cvr_rig::vrik::fk_bone_model_pose(65 + j)?;
    // Exact `blade_push.lua:246`: side 0 (Lua 1, Left) = +0.0175, side 1 (Lua 2, Right) = -0.0175.
    let tip_dx = if side == 0 { 0.0175f32 } else { -0.0175f32 };
    let idx_b = to_world(v3_add(idx_d_m, qrot(idx_d_q, [tip_dx, 0.0, 0.0])));

    // Exact `blade_push.lua:237` (`WRIST_GAP = 0.06`): reject stale/unmatched FK bone if wrist drifted far from hand.
    let raw_w = unsafe { cvr_rig::vrik::hand_body::hand_raw_world(side != 0) };
    if raw_w[3] >= 0.5 && len3(sub3(wrist, [raw_w[0], raw_w[1], raw_w[2]])) > 0.06 {
        return None;
    }

    let fwd_v = sub3(mid_b, wrist);
    let fl = len3(fwd_v);
    if fl <= 1e-6 {
        return None;
    }
    let forward = v3_mul(fwd_v, 1.0 / fl);
    let mut n = cross3(forward, sub3(idx_a, pinky));
    let nl = len3(n);
    if nl <= 1e-6 {
        return None;
    }
    n = v3_mul(n, 1.0 / nl);
    if side == 1 {
        n = v3_mul(n, -1.0);
    }
    let mut pads = BalancePads::default();
    if !pointing && n[2] > 0.48 {
        // Exact `blade_push.lua:249` + `blade_balance.lua:26`:
        // `mid.a = wrist + 0.45 * (mid_b - wrist)`, `palm = mid.a + 0.25 * (mid_b - mid.a) + 0.015 * n`
        // = `wrist + 0.5875 * (mid_b - wrist) + 0.015 * n`.
        let mid_a = v3_add(wrist, v3_mul(fwd_v, 0.45));
        let palm_base = v3_add(mid_a, v3_mul(sub3(mid_b, mid_a), 0.25));
        pads.palm = Some(v3_add(palm_base, v3_mul(n, 0.015)));
    }
    let finger = sub3(idx_b, idx_a);
    let min_len = if pointing { 0.052 } else { 0.045 };
    if len3(finger) > min_len && finger[2] > -0.032 && dot3(finger, forward) > 0.012 {
        pads.index = Some(v3_add(idx_b, [0.0, 0.0, 0.008]));
    }
    (pads.palm.is_some() || pads.index.is_some()).then_some(pads)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BalancePart {
    Palm,
    Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BalanceKind {
    Tip,
    Flat,
}

#[derive(Clone, Copy, Debug)]
pub struct BalanceContact {
    pub side: usize,
    pub part: BalancePart,
    pub kind: BalanceKind,
    pub lever: [f32; 3],
    pub score: f32,
    pub offset: [f32; 3],
    pub pad: [f32; 3],
    pub tip: [f32; 3],
    pub velocity: [f32; 3],
    pub depth: f32,
    pub origin: Option<[f32; 3]>,
    pub applied: bool,
    pub at: f64,
    pub age: f32,
    pub peak: f32,
    pub rise: f32,
    pub samples: u32,
    pub launch_v: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug)]
pub struct RigidBlade {
    pub c: [f32; 3],
    pub q: [f32; 4],
    pub v: [f32; 3],
    pub w: [f32; 3],
    pub shape: DropShape,
    pub touching: bool,
    pub floor: Option<[f32; 3]>,
    pub standing: bool,
}

pub fn balance_contact(
    shape: &DropShape,
    p: [f32; 3],
    q: [f32; 4],
    pads: BalancePads,
    measured_tip: Option<[f32; 3]>,
    old: Option<&BalanceContact>,
) -> Option<BalanceContact> {
    if !(shape.inertia > 0.0) {
        return None;
    }
    let tip = measured_tip.filter(|&m| finite3(m)).unwrap_or(shape.tip);
    let axis = qrot(q, [0.0, 0.0, 1.0]);
    let flat = qrot(q, [1.0, 0.0, 0.0]);
    let kind = if axis[2] < -0.72 {
        BalanceKind::Tip
    } else if axis[2].abs() < 0.40 && flat[2].abs() > 0.60 {
        BalanceKind::Flat
    } else {
        return None;
    };
    let mut best: Option<BalanceContact> = None;
    for (part, pad_opt) in [(BalancePart::Palm, pads.palm), (BalancePart::Index, pads.index)] {
        let Some(pad) = pad_opt.filter(|&v| finite3(v)) else {
            continue;
        };
        let continuing = old.is_some_and(|o| o.part == part && o.kind == kind);
        let point = if kind == BalanceKind::Flat {
            let t = qrot(qinv(q), sub3(pad, p))[2];
            if t >= 0.018 && t <= tip[2] - 0.012 {
                let mut pt = grip_point(&shape.grip, t);
                pt[0] = if flat[2] < 0.0 { 0.004 } else { -0.004 };
                pt
            } else {
                continue;
            }
        } else {
            tip
        };
        let delta = sub3(v3_add(p, qrot(q, point)), pad);
        let base_r = if part == BalancePart::Index { 0.025 } else { 0.047 };
        let radius = base_r + if continuing { 0.006 } else { 0.0 };
        let d2 = delta[0] * delta[0] + delta[1] * delta[1];
        let score = d2 + delta[2] * delta[2];
        let z_lo = if continuing { -0.082 } else { -0.022 };
        let z_hi = if continuing { 0.024 } else { 0.016 };
        if d2 <= radius * radius
            && delta[2] >= z_lo
            && delta[2] <= z_hi
            && best.is_none_or(|b| score < b.score)
        {
            best = Some(BalanceContact {
                side: 0,
                part,
                kind,
                lever: sub3(shape.center, point),
                score,
                offset: cap3([delta[0], delta[1], 0.0], if part == BalancePart::Index { 0.009 } else { radius }),
                pad,
                tip,
                velocity: [0.0; 3],
                depth: (-delta[2]).max(0.0),
                origin: None,
                applied: false,
                at: 0.0,
                age: 0.0,
                peak: 0.0,
                rise: 0.0,
                samples: 0,
                launch_v: None,
            });
        }
    }
    best
}

pub fn balance_brace(
    shape: &DropShape,
    mut p: [f32; 3],
    q: [f32; 4],
    pads: BalancePads,
    measured_tip: Option<[f32; 3]>,
    old: Option<&BalanceContact>,
    raw_ctrl: Option<[f32; 3]>,
) -> Option<BalanceContact> {
    let offset = if let Some(raw) = raw_ctrl.filter(|&v| finite3(v)) {
        let off = old.and_then(|o| o.origin).unwrap_or_else(|| qrot(qinv(q), sub3(p, raw)));
        let target = v3_add(raw, qrot(q, off));
        if len3(sub3(target, p)) > 0.115 {
            return None;
        }
        p = target;
        Some(off)
    } else if old.and_then(|o| o.origin).is_some() {
        return None;
    } else {
        None
    };
    let mut c = balance_contact(shape, p, q, pads, measured_tip, old)?;
    c.origin = offset;
    Some(c)
}

#[inline]
pub fn balance_slow(v: [f32; 3], w: [f32; 3], q: [f32; 4], c: &BalanceContact) -> bool {
    let r = qrot(q, c.lever);
    len3(v) < 1.25 && len3(w) < 4.0 && len3(sub3(v, cross3(w, r))) < 1.10
}

pub fn balance_land(body: &mut RigidBlade, c: &mut BalanceContact) {
    let scale = if c.kind == BalanceKind::Tip { 0.10 } else { 0.25 };
    body.w = v3_mul(body.w, scale);
    c.age = 0.0;
    c.peak = 0.0;
    c.rise = 0.0;
    c.samples = 0;
    c.launch_v = None;
}

/// Exact 1:1 `blade_balance.lua:112-219` (`B.step`).
/// Returns `Ok(())` while staying balanced, or `Err(reason)` (`"pop"`, `"tilt"`, `"withdraw"`, `"wall"`, `"jump"`, `"tracking"`).
pub fn balance_step<F>(
    body: &mut RigidBlade,
    c: &mut BalanceContact,
    pads: Option<BalancePads>,
    dt: f32,
    mut ray_blocked: F,
) -> Result<(), &'static str>
where
    F: FnMut([f32; 3], [f32; 3]) -> bool,
{
    let pad = pads.and_then(|ps| match c.part {
        BalancePart::Palm => ps.palm,
        BalancePart::Index => ps.index,
    });
    let Some(pad) = pad.filter(|&v| finite3(v)) else {
        return Err("tracking");
    };
    if !(dt > 0.001 && dt <= 0.080) {
        return Err("tracking");
    }
    let motion = sub3(pad, c.pad);
    let velocity = v3_mul(motion, 1.0 / dt);
    if len3(motion) > 0.22 || len3(velocity) > 7.5 {
        return Err("jump");
    }
    let alpha = 1.0 - (-dt / 0.018).exp();
    let filtered = v3_add(c.velocity, v3_mul(sub3(velocity, c.velocity), alpha));
    let accel = v3_mul(sub3(filtered, c.velocity), 1.0 / dt);

    let peak = c.peak;
    let rising_now = velocity[2] > 0.24;
    let cur_samples = c.samples + u32::from(rising_now);
    let cur_rise = c.rise + motion[2].max(0.0);
    let cur_peak = if rising_now {
        (peak * (-dt / 0.14).exp()).max(velocity[2])
    } else {
        peak
    };
    let horiz_sq = velocity[0] * velocity[0] + velocity[1] * velocity[1];
    let pop = peak >= 0.62
        && cur_samples >= 2
        && cur_rise >= 0.020
        && (velocity[2] < peak * 0.78 || accel[2] < -7.0)
        && velocity[2] > -1.35
        && horiz_sq < 12.25
        && peak >= 0.40 * horiz_sq.sqrt();
    let rising_push = velocity[2] > 0.35 || (cur_peak >= 0.55 && velocity[2] > 0.05);
    if !pop
        && (accel[2] < -14.5
            || (velocity[2] < -0.55 && accel[2] < -7.5)
            || (!rising_push && accel[0] * accel[0] + accel[1] * accel[1] > 55.0 * 55.0))
    {
        return Err("withdraw");
    }
    let mut launch_v = c.launch_v;
    if rising_now {
        c.samples = cur_samples;
        c.rise = cur_rise;
        let next_peak = cur_peak;
        if velocity[2] >= next_peak * 0.70 || launch_v.is_none() {
            launch_v = Some([filtered[0], filtered[1], next_peak]);
            c.launch_v = launch_v;
        }
        c.peak = next_peak;
    } else {
        c.rise = 0.0;
        c.peak = 0.0;
        c.samples = 0;
        if !pop {
            c.launch_v = None;
        }
    }

    let assist = c.kind == BalanceKind::Tip && body.shape.tip[2] < 0.4;
    let g = if assist { 0.045 + 0.125 * c.age.min(1.0) } else { 1.0 };
    let lateral = cap3([accel[0], accel[1], 0.0], 20.0);
    let vert_accel = [0.0, 0.0, accel[2].clamp(-10.0, 10.0)];
    let pivot_gain = 1.0f32;
    let gravity = v3_add(
        sub3([0.0, 0.0, -9.81 * g], v3_mul(lateral, pivot_gain)),
        v3_mul(vert_accel, if assist { -0.45 } else { -1.0 }),
    );
    let flat = c.kind == BalanceKind::Flat;
    let prev_vel = c.velocity;
    let mut q = body.q;
    let mut w = body.w;
    let mut remaining = dt;
    let mut elapsed = 0.0f32;

    while remaining > 1e-6 {
        let h = remaining.min(1.0 / 144.0);
        let r = qrot(q, c.lever);
        if flat {
            if qrot(q, [0.0, 0.0, 1.0])[2].abs() > 0.51 || qrot(q, [1.0, 0.0, 0.0])[2].abs() < 0.44 {
                return Err("tilt");
            }
        } else if r[2] < len3(r) * 0.59 {
            return Err("tilt");
        }
        let inertia = body.shape.inertia + dot3(r, r);
        let mut torque = cross3(r, gravity);
        if flat {
            let reach = (if c.part == BalancePart::Index { 0.012 } else { 0.040 }) * 9.81;
            torque = sub3(torque, cap3(torque, reach));
        }
        w = v3_add(w, v3_mul(torque, h / inertia));
        let damp = if flat { 7.0 } else if assist { 4.4 } else { 0.55 };
        let frac = if dt > 0.0 { ((elapsed + h) / dt).min(1.0) } else { 1.0 };
        let cur_v = v3_add(prev_vel, v3_mul(sub3(filtered, prev_vel), frac));
        let hand_ref = if !flat {
            v3_mul(cross3(r, [cur_v[0], cur_v[1], 0.0]), -pivot_gain / inertia)
        } else {
            [0.0; 3]
        };
        let w_inertial = sub3(w, hand_ref);
        w = cap3(v3_add(hand_ref, v3_mul(w_inertial, (-damp * h).exp())), 16.0);
        let speed = len3(w);
        if speed > 1e-6 {
            let a = speed * h * 0.5;
            let t = v3_mul(w, a.sin() / speed);
            q = qnorm(qmul([t[0], t[1], t[2], a.cos()], q)).unwrap_or(q);
        }
        elapsed += h;
        remaining -= h;
    }

    let arm = qrot(q, c.lever);
    let center = v3_add(v3_add(pad, c.offset), arm);
    for pt in [c.tip, body.shape.pommel, body.shape.center] {
        let d = sub3(pt, body.shape.center);
        let a = v3_add(body.c, qrot(body.q, d));
        let b = v3_add(center, qrot(q, d));
        if len3(sub3(a, b)) > 0.001 && ray_blocked(a, b) {
            return Err("wall");
        }
    }
    c.age += dt;
    c.pad = pad;
    c.velocity = filtered;
    body.q = q;
    body.w = w;
    body.c = center;
    body.v = v3_add(filtered, cross3(w, arm));
    body.touching = false;
    body.floor = None;
    body.standing = false;

    if pop {
        let lv = launch_v.unwrap_or([filtered[0], filtered[1], peak]);
        let vz = (peak * 1.32).clamp(1.35, 3.5);
        let vx = (lv[0] * 0.65).clamp(-1.5, 1.5);
        let vy = (lv[1] * 0.65).clamp(-1.5, 1.5);
        let impulse = [vx, vy, vz];
        let spin_inertia = body.shape.inertia + dot3(arm, arm) * 0.35;
        let spin_gain = if flat { 1.15 } else { 1.25 };
        let dw = v3_mul(cross3([-arm[0], -arm[1], -arm[2]], impulse), spin_gain / spin_inertia);
        body.v = impulse;
        body.w = cap3(v3_add(w, dw), 16.0);
        c.launch_v = None;
        return Err("pop");
    }
    Ok(())
}

/// Exact 1:1 `katana_drop.lua::Drop.step` rigid-bar bounce/friction/lie-flat simulation.
/// Returns `(hardest_impact_speed, impact_point, impact_normal)`.
pub fn drop_step<F>(body: &mut RigidBlade, dt: f32, mut ray: F) -> (f32, Option<[f32; 3]>, Option<[f32; 3]>)
where
    F: FnMut([f32; 3], [f32; 3]) -> Option<([f32; 3], [f32; 3])>,
{
    const GRAVITY: f32 = 9.81;
    const BOUNCE: f32 = 0.22;
    const FRICTION: f32 = 0.45;
    const SKIN: f32 = 0.018;
    const MAX_SPIN: f32 = 14.0;
    const TOPPLE: f32 = 12.0;

    let from = body.c;
    let shape = body.shape;
    body.v[2] -= GRAVITY * dt;
    body.w = v3_mul(body.w, (-0.5 * dt).exp());
    body.c = v3_add(body.c, v3_mul(body.v, dt));
    body.q = turned(body.q, v3_mul(body.w, dt));
    body.touching = false;

    let mut hardest = 0.0f32;
    let mut where_hit = None;
    let mut hit_n = None;

    let mut contact = |body: &mut RigidBlade, a: [f32; 3], target: [f32; 3], is_center: bool| {
        let way = sub3(target, a);
        let far = len3(way);
        if far < 1e-5 {
            return;
        }
        let end = v3_add(target, v3_mul(way, SKIN / far));
        let Some((hp, hn)) = ray(a, end) else {
            return;
        };
        if !finite3(hp) || !finite3(hn) {
            return;
        }
        let sz = len3(hn);
        if sz < 0.5 {
            return;
        }
        let mut n = v3_mul(hn, 1.0 / sz);
        if dot3(n, way) > 0.0 {
            n = [-n[0], -n[1], -n[2]];
        }
        let deep = SKIN - dot3(sub3(target, hp), n);
        if deep <= 0.0 {
            return;
        }
        body.touching = true;
        if n[2] > 0.6 {
            body.floor = Some(n);
        }
        let r = if is_center { [0.0; 3] } else { sub3(target, body.c) };
        let turn = cross3(r, n);
        let share = deep.min(0.60) / (1.0 + dot3(turn, turn) / shape.inertia);
        body.c = v3_add(body.c, v3_mul(n, share));
        body.q = turned(body.q, cap3(v3_mul(turn, share / shape.inertia), 0.5));
        let speed = v3_add(body.v, cross3(body.w, r));
        let into = -dot3(speed, n);
        if into <= 0.0 {
            return;
        }
        let lever = cross3(r, n);
        let bounce = if into > 1.0 { BOUNCE } else { 0.0 };
        let j = (1.0 + bounce) * into / (1.0 + dot3(lever, lever) / shape.inertia);
        let slide = v3_add(speed, v3_mul(n, into));
        let fast = len3(slide);
        let mut push = v3_mul(n, j);
        if fast > 1e-4 {
            let t = v3_mul(slide, 1.0 / fast);
            let arm = cross3(r, t);
            let f_imp = (FRICTION * j).min(fast / (1.0 + dot3(arm, arm) / shape.inertia));
            push = sub3(push, v3_mul(t, f_imp));
        }
        body.v = v3_add(body.v, push);
        body.w = cap3(v3_add(body.w, v3_mul(cross3(r, push), 1.0 / shape.inertia)), MAX_SPIN);
        if into > hardest {
            hardest = into;
            where_hit = Some(hp);
            hit_n = Some(n);
        }
    };

    contact(body, from, body.c, true);
    let tip_pt = v3_add(body.c, qrot(body.q, sub3(shape.tip, shape.center)));
    contact(body, body.c, tip_pt, false);
    let pom_pt = v3_add(body.c, qrot(body.q, sub3(shape.pommel, shape.center)));
    contact(body, body.c, pom_pt, false);

    if body.touching {
        body.w = v3_mul(body.w, (-5.0 * dt).exp());
        body.v = v3_mul(body.v, (-2.5 * dt).exp());
        if let Some(floor) = body.floor {
            let along = qrot(body.q, [0.0, 0.0, 1.0]);
            let mut flat = qrot(body.q, [1.0, 0.0, 0.0]);
            if dot3(flat, floor) < 0.0 {
                flat = [-flat[0], -flat[1], -flat[2]];
            }
            let lean = dot3(cross3(flat, floor), along);
            let tilt = lean.atan2(dot3(flat, floor));
            body.q = turned(body.q, v3_mul(along, tilt * (1.0 - (-9.0 * dt).exp())));
            let upright = dot3(along, floor);
            body.standing = upright.abs() > 0.97;
            if body.standing {
                let mut side = cross3(v3_mul(floor, upright), along);
                if len3(side) < 1e-3 {
                    side = flat;
                }
                let sl = len3(side).max(1e-6);
                body.w = v3_add(body.w, v3_mul(side, TOPPLE * dt / sl));
            }
        }
    }

    if let Some(up) = body.floor {
        let along = qrot(body.q, [0.0, 0.0, 1.0]);
        if dot3(along, up).abs() < 0.14 && len3(body.v) < 0.9 && len3(body.w) < 2.5 {
            let a = v3_add(body.c, v3_mul(up, 0.02));
            let b = sub3(body.c, v3_mul(up, 0.10));
            if let Some((hp, _)) = ray(a, b) {
                if finite3(hp) {
                    let u = 1.0 - (-14.0 * dt).exp();
                    let ax = cross3(along, up);
                    let d = dot3(along, up);
                    body.q = turned(body.q, v3_mul(ax, -d * u));
                    body.c = v3_add(body.c, v3_mul(up, (SKIN - dot3(sub3(body.c, hp), up)) * u));
                    body.v = v3_mul(body.v, (-16.0 * dt).exp());
                    body.w = v3_mul(body.w, (-16.0 * dt).exp());
                    body.v[2] = body.v[2].max(-0.1);
                    body.touching = true;
                }
            }
        }
    }

    (hardest, where_hit, hit_n)
}

/// Release velocity & angular velocity over the last 50..120 ms (`katana_drop.lua::Drop.throwOf`).
pub fn throw_of(trail: &[(f64, [f32; 3], [f32; 4])], shape: &DropShape) -> ([f32; 3], [f32; 3]) {
    let Some(&(last_t, last_p, last_q)) = trail.last() else {
        return ([0.0; 3], [0.0; 3]);
    };
    let mut from = None;
    for &(t, p, q) in trail.iter().rev().skip(1) {
        let span = last_t - t;
        if span > 0.12 {
            break;
        }
        from = Some((t, p, q));
        if span >= 0.05 {
            break;
        }
    }
    let Some((from_t, from_p, from_q)) = from else {
        return ([0.0; 3], [0.0; 3]);
    };
    let dt = (last_t - from_t) as f32;
    if dt < 0.004 {
        return ([0.0; 3], [0.0; 3]);
    }
    let c1 = v3_add(last_p, qrot(last_q, shape.center));
    let c0 = v3_add(from_p, qrot(from_q, shape.center));
    let v = cap3(v3_mul(sub3(c1, c0), 1.0 / dt), 9.0);
    let mut d = qmul(last_q, qinv(from_q));
    if d[3] < 0.0 {
        for c in &mut d {
            *c = -*c;
        }
    }
    let s = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let w = if s > 1e-6 {
        let a = 2.0 * s.atan2(d[3]) / (s * dt);
        cap3([d[0] * a, d[1] * a, d[2] * a], 14.0)
    } else {
        [0.0; 3]
    };
    (v, w)
}

#[inline]
pub fn handle_gap(p: [f32; 3], q: [f32; 4], hand: [f32; 3], shape: &DropShape) -> (f32, f32, f32) {
    let a = v3_add(p, qrot(q, shape.handle[0]));
    let b = v3_add(p, qrot(q, shape.handle[1]));
    let ab = sub3(b, a);
    let t = (dot3(sub3(hand, a), ab) / dot3(ab, ab).max(1e-6)).clamp(0.0, 1.0);
    let d = sub3(hand, v3_add(a, v3_mul(ab, t)));
    (len3(d), d[0].hypot(d[1]), d[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_arc_brings_one_way_onto_the_other_at_every_angle() {
        for k in 0..=36 {
            let a = (k as f32 * 5.0).to_radians();
            let to = [0.6 * a.sin(), 0.8 * a.sin(), a.cos()];
            let got = qrot(arc_quat([0.0, 0.0, 1.0], to, [1.0, 0.0, 0.0]), [0.0, 0.0, 1.0]);
            assert!(len3(sub3(got, to)) < 0.002, "at {} degrees: {got:?} for {to:?}", k * 5);
        }
    }

    #[test]
    fn free_grip_slide_enforces_guard_clearance_and_hand_separation() {
        let mut h = home_hilt_pose(1, -0.055);
        h.guard_max = Some(-0.070);
        let mut low = home_hilt_pose(0, -0.140);
        // Guard push moves primary down to -0.070 and keeps support 8 cm below (-0.150)
        assert!(grip_guard(&mut h, Some(&mut low)));
        assert!((h.t - (-0.070)).abs() < 1e-4);
        assert!((low.t - (-0.150)).abs() < 1e-4);
        // Sliding low upward cannot cross h.t - 0.08
        assert!(!grip_slide(&mut low, Some(&h), 0.05));
        assert!(grip_slide(&mut low, Some(&h), -0.03));
        assert!((low.t - (-0.180)).abs() < 1e-4);
    }

    #[test]
    fn blade_balance_tip_stays_balanced_and_pops_upward_on_deceleration() {
        // Vertical tip-down katana balanced on palm at z=1.0
        let q_down = [1.0, 0.0, 0.0, 0.0]; // rotates +Z to -Z
        let pad0 = [0.0, 0.0, 1.0];
        let pads0 = BalancePads { palm: Some(pad0), index: None };
        let p0 = sub3(pad0, qrot(q_down, KATANA_DROP_SHAPE.tip));
        let mut c = balance_contact(&KATANA_DROP_SHAPE, p0, q_down, pads0, None, None).expect("tip contact");
        assert_eq!(c.kind, BalanceKind::Tip);
        let mut body = RigidBlade {
            c: v3_add(p0, qrot(q_down, KATANA_DROP_SHAPE.center)),
            q: q_down,
            v: [0.0; 3],
            w: [0.0; 3],
            shape: KATANA_DROP_SHAPE,
            touching: false,
            floor: None,
            standing: false,
        };
        balance_land(&mut body, &mut c);
        // Calm hold stays balanced
        assert!(balance_step(&mut body, &mut c, Some(pads0), 0.016, |_, _| false).is_ok());

        // Fast upward push over 3 frames (v_z ~ 1.0 m/s, rise >= 0.020 m), then brake -> "pop"!
        let mut z = 1.0f32;
        for _ in 0..3 {
            z += 0.016; // 1.0 m/s upward
            let ps = BalancePads { palm: Some([0.0, 0.0, z]), index: None };
            assert!(balance_step(&mut body, &mut c, Some(ps), 0.016, |_, _| false).is_ok());
        }
        // Brake frame (v_z = 0.0 < peak * 0.78)
        let ps_stop = BalancePads { palm: Some([0.0, 0.0, z]), index: None };
        let res = balance_step(&mut body, &mut c, Some(ps_stop), 0.016, |_, _| false);
        assert_eq!(res, Err("pop"));
        assert!(body.v[2] >= 1.35, "pop launch vz={}", body.v[2]);
    }

    #[test]
    fn drop_step_settles_flat_on_floor() {
        let mut body = RigidBlade {
            c: [0.0, 0.0, 0.40],
            q: [0.2, 0.1, 0.0, (1.0 - 0.05f32).sqrt()],
            v: [0.0; 3],
            w: [0.0; 3],
            shape: KATANA_DROP_SHAPE,
            touching: false,
            floor: None,
            standing: false,
        };
        let floor_ray = |a: [f32; 3], b: [f32; 3]| -> Option<([f32; 3], [f32; 3])> {
            if a[2] >= 0.0 && b[2] < 0.0 {
                let t = a[2] / (a[2] - b[2]).max(1e-6);
                let hit = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, 0.0];
                Some((hit, [0.0, 0.0, 1.0]))
            } else {
                None
            }
        };
        for _ in 0..180 {
            drop_step(&mut body, 1.0 / 72.0, floor_ray);
        }
        assert!(body.floor.is_some());
        assert!(body.c[2] < 0.08 && body.c[2] > -0.02, "settled z={}", body.c[2]);
        assert!(len3(body.v) < 0.20, "settled v={:?}", body.v);
    }
}
