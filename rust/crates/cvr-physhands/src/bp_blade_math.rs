//! Bit-for-bit Rust port of Blade Protocol VR 0.9.33 (`native/mantis/physx_blade_math.hpp` & `blade_constraint.hpp`):
//! - 6-box compound PhysX blade hulls (Mantis Blades & Katana/Knife profiles)
//! - Forearm <-> `blade03_JNT` rigid rig calibration, raw elbow reconstruction, and swing-twist wrist back-projection
//! - Dynamic PhysX collision-group `BladeCensus` (allocates private filter bits `[32..=61]` upward, disjoint from PhysHands)
//! - Anti-bounce PD `BladeMotor` (0.075 m/s wall press, Bonelab settling, dual-end anti-seesaw, wall body push & block normals)
//! - Model-space One-Euro `BladeVrikFilter` with anatomical reach guard and `<4 ms` intra-frame shadow-pass freeze
//! - Corpse impale rail (`PxD6Joint`) + `CorpsePin` / `CorpseRail` / `CorpseRecall` / `CorpseShape` (22-part human ragdoll)
//! - 5-mode `BladeConstraint` (`FleshPin`, `ImpactDrag`, `WallStop`, `FreeDrag`, `Penetration` + 45 ms release blend)

#![allow(clippy::too_many_arguments, clippy::excessive_precision)]

use core::f32::consts::PI;

pub const BLADE_SEGMENT_COUNT: usize = 6;
pub const MAX_IMPALE_SLOTS: usize = 3;
pub const HUMAN_CORPSE_PARTS: u32 = 22;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    #[inline]
    pub const fn from_arr(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }
    #[inline]
    pub const fn to_arr(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }
    #[inline]
    pub const fn from_arr(a: [f32; 4]) -> Self {
        Self { x: a[0], y: a[1], z: a[2], w: a[3] }
    }
    #[inline]
    pub const fn to_arr(self) -> [f32; 4] {
        [self.x, self.y, self.z, self.w]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct PxTransform {
    pub q: Quat,
    pub p: Vec3,
}

const _: () = assert!(core::mem::size_of::<PxTransform>() == 28);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct PxBounds {
    pub lo: [f32; 3],
    pub hi: [f32; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct PxJointLinearLimit {
    pub restitution: f32,
    pub bounce_threshold: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub contact_distance: f32,
    pub value: f32,
}

const _: () = assert!(core::mem::size_of::<PxJointLinearLimit>() == 24);

impl PxJointLinearLimit {
    pub const fn new(value: f32) -> Self {
        Self {
            restitution: 0.0,
            bounce_threshold: 0.0,
            stiffness: 0.0,
            damping: 0.0,
            contact_distance: 0.01,
            value,
        }
    }
}

#[inline]
pub fn finite3(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

#[inline]
pub fn finite_q(q: Quat) -> bool {
    q.x.is_finite() && q.y.is_finite() && q.z.is_finite() && q.w.is_finite()
}

#[inline]
pub fn vadd(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

#[inline]
pub fn vsub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

#[inline]
pub fn vmul(v: Vec3, s: f32) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

#[inline]
pub fn dot3(a: Vec3, b: Vec3) -> f32 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

#[inline]
pub fn len3(v: Vec3) -> f32 {
    dot3(v, v).sqrt()
}

#[inline]
pub fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}

#[inline]
pub fn norm3(v: Vec3, fallback: Vec3) -> Vec3 {
    let n = len3(v);
    if n > 1e-6 { vmul(v, 1.0 / n) } else { fallback }
}

#[inline]
pub fn clamp_len3(v: Vec3, max_len: f32) -> Vec3 {
    let n = len3(v);
    if n > max_len && n > 1e-6 { vmul(v, max_len / n) } else { v }
}

#[inline]
pub fn qnorm(q: &mut Quat) -> bool {
    if !finite_q(*q) {
        return false;
    }
    let n = (q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w).sqrt();
    if n < 1e-6 {
        return false;
    }
    q.x /= n;
    q.y /= n;
    q.z /= n;
    q.w /= n;
    true
}

#[inline]
pub fn qconj(q: Quat) -> Quat {
    Quat::new(-q.x, -q.y, -q.z, q.w)
}

#[inline]
pub fn qmul(a: Quat, b: Quat) -> Quat {
    Quat::new(
        a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
    )
}

#[inline]
pub fn qrot(q: Quat, v: Vec3) -> Vec3 {
    let u = Vec3::new(q.x, q.y, q.z);
    let t = vmul(cross3(u, v), 2.0);
    vadd(vadd(v, vmul(t, q.w)), cross3(u, t))
}

#[inline]
pub fn qfrom_axis_angle(axis: Vec3, rad: f32) -> Quat {
    let half = rad * 0.5;
    let s = half.sin();
    Quat::new(axis.x * s, axis.y * s, axis.z * s, half.cos())
}

#[inline]
pub fn qfrom_unit_x_to(dir: Vec3) -> Quat {
    let d = norm3(dir, Vec3::new(1.0, 0.0, 0.0));
    let c = d.x;
    if c > 0.9999 {
        return Quat::IDENTITY;
    }
    if c < -0.9999 {
        return Quat::new(0.0, 0.0, 1.0, 0.0);
    }
    let axis = cross3(Vec3::new(1.0, 0.0, 0.0), d);
    let mut q = Quat::new(axis.x, axis.y, axis.z, 1.0 + c);
    qnorm(&mut q);
    q
}

#[inline]
pub fn qslerp(a: Quat, mut b: Quat, t: f32) -> Quat {
    let t = t.clamp(0.0, 1.0);
    let mut d = a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w;
    if d < 0.0 {
        b = Quat::new(-b.x, -b.y, -b.z, -b.w);
        d = -d;
    }
    if d > 0.9995 {
        let mut out = Quat::new(
            a.x + (b.x - a.x) * t,
            a.y + (b.y - a.y) * t,
            a.z + (b.z - a.z) * t,
            a.w + (b.w - a.w) * t,
        );
        qnorm(&mut out);
        return out;
    }
    let theta = d.clamp(-1.0, 1.0).acos();
    let s = theta.sin();
    let w0 = ((1.0 - t) * theta).sin() / s;
    let w1 = (t * theta).sin() / s;
    let mut out = Quat::new(a.x * w0 + b.x * w1, a.y * w0 + b.y * w1, a.z * w0 + b.z * w1, a.w * w0 + b.w * w1);
    qnorm(&mut out);
    out
}

#[inline]
pub fn q_angle_rad(q: Quat) -> f32 {
    let w = q.w.abs().clamp(0.0, 1.0);
    let v = (q.x * q.x + q.y * q.y + q.z * q.z).sqrt();
    2.0 * v.atan2(w)
}

#[inline]
pub fn q_clamp_angle(mut dq: Quat, max_rad: f32) -> Quat {
    if dq.w < 0.0 {
        dq = Quat::new(-dq.x, -dq.y, -dq.z, -dq.w);
    }
    let v = (dq.x * dq.x + dq.y * dq.y + dq.z * dq.z).sqrt();
    let angle = 2.0 * v.atan2(dq.w);
    if angle <= max_rad || v < 1e-6 {
        return dq;
    }
    let s = (max_rad * 0.5).sin() / v;
    Quat::new(dq.x * s, dq.y * s, dq.z * s, (max_rad * 0.5).cos())
}

#[inline]
pub fn q_angular_velocity(from: Quat, to: Quat, dt: f32) -> Vec3 {
    if dt < 1e-4 {
        return Vec3::ZERO;
    }
    let mut dq = qmul(to, qconj(from));
    if dq.w < 0.0 {
        dq = Quat::new(-dq.x, -dq.y, -dq.z, -dq.w);
    }
    let v = (dq.x * dq.x + dq.y * dq.y + dq.z * dq.z).sqrt();
    if v < 1e-6 {
        return Vec3::ZERO;
    }
    let angle = 2.0 * v.atan2(dq.w);
    let scale = angle / (v * dt);
    Vec3::new(dq.x * scale, dq.y * scale, dq.z * scale)
}

#[inline]
pub fn qarc(a: Vec3, b: Vec3) -> Quat {
    let c = dot3(a, b);
    if c < -0.9999 {
        let side = if a.x.abs() < 0.9 { Vec3::new(1.0, 0.0, 0.0) } else { Vec3::new(0.0, 1.0, 0.0) };
        return qfrom_axis_angle(norm3(vsub(side, vmul(a, dot3(side, a))), Vec3::new(0.0, 0.0, 1.0)), PI);
    }
    let mut q = Quat::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x, 1.0 + c);
    qnorm(&mut q);
    q
}

// ------------------------------------------------------------------ 6-box compound blade hulls

// ------------------------------------------------------------------ NPC Capsules & Blade Hulls

#[derive(Clone, Copy, Debug, Default)]
pub struct NpcCapsuleSpec {
    pub a: Vec3,
    pub b: Vec3,
    pub radius: f32,
    /// bit 0 = left blade, bit 1 = right blade
    pub meet_mask: u8,
}

pub fn compute_capsule_pose(a: Vec3, b: Vec3, radius: f32) -> Option<(PxTransform, f32)> {
    if !finite3(a) || !finite3(b) || !radius.is_finite() || !(0.015..=0.45).contains(&radius) {
        return None;
    }
    let d = vsub(b, a);
    let len = len3(d);
    if !len.is_finite() || len > 1.8 {
        return None;
    }
    let p = vmul(vadd(a, b), 0.5);
    let q = if len > 1e-4 {
        qfrom_unit_x_to(vmul(d, 1.0 / len))
    } else {
        Quat::IDENTITY
    };
    let half = (len * 0.5).max(0.002);
    Some((PxTransform { q, p }, half))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BladeSegmentBox {
    pub center: Vec3,
    pub half: [f32; 3],
}

pub const BLADE3_MOUNT_ROT: [Quat; 2] = [
    Quat::new(0.0816022771, 0.0867413841, -0.68721317, -0.71662756),
    Quat::new(-0.71662905, 0.687214357, 0.0867321154, -0.0815890509),
];

pub const BLADE3_MOUNT_OFFSET_NOMINAL: [Vec3; 2] = [
    Vec3::new(-0.05091551, 0.00055564, 0.19858003),
    Vec3::new(0.05091230, 0.00055784, 0.19857744),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct BladeCompoundSpec {
    pub boxes: [BladeSegmentBox; BLADE_SEGMENT_COUNT],
    pub local_com: Vec3,
    pub katana: bool,
    pub scale: f32,
    pub valid: bool,
}

pub fn build_katana_compound_spec(side: i32, length: f32) -> BladeCompoundSpec {
    let mut spec = BladeCompoundSpec::default();
    if (side != 0 && side != 1) || !length.is_finite() || !(0.08..=1.20).contains(&length) {
        return spec;
    }
    const STOPS: [f32; 7] = [0.0, 0.066, 0.236, 0.403, 0.604, 0.837, 1.0];
    const HALF_HEIGHT: [f32; 6] = [0.017, 0.016, 0.016, 0.015, 0.013, 0.010];
    let sign = if side == 0 { 1.0 } else { -1.0 };
    spec.scale = length / 0.643;
    let root = -0.235 * spec.scale;
    for i in 0..BLADE_SEGMENT_COUNT {
        let mid = (STOPS[i] + STOPS[i + 1]) * 0.5;
        let curve = 0.04 * mid * (1.0 - mid) * length;
        spec.boxes[i] = BladeSegmentBox {
            center: Vec3::new(sign * (root + length * mid), curve, 0.0),
            half: [length * (STOPS[i + 1] - STOPS[i]) * 0.5, HALF_HEIGHT[i], 0.005],
        };
    }
    spec.local_com = Vec3::new(sign * (root + 0.39 * length), 0.006, 0.0);
    spec.katana = true;
    spec.valid = true;
    spec
}

pub fn build_mantis_compound_spec(side: i32, deploy_scale: f32) -> BladeCompoundSpec {
    let mut out = BladeCompoundSpec::default();
    if side != 0 && side != 1 {
        return out;
    }
    let sc = if deploy_scale.is_finite() { deploy_scale } else { 1.0 }.clamp(0.5, 2.0);
    let sx = if side == 0 { 1.0 } else { -1.0 };
    let sz = if side == 0 { 1.0 } else { -1.0 };
    const LEFT_NOMINAL: [BladeSegmentBox; BLADE_SEGMENT_COUNT] = [
        BladeSegmentBox { center: Vec3::new(-0.1840, 0.0, -0.0180), half: [0.0510, 0.0105, 0.0280] },
        BladeSegmentBox { center: Vec3::new(-0.0865, 0.0, -0.0055), half: [0.0465, 0.0125, 0.0205] },
        BladeSegmentBox { center: Vec3::new(0.0250, 0.0, 0.0010), half: [0.0650, 0.0110, 0.0185] },
        BladeSegmentBox { center: Vec3::new(0.1675, 0.0, -0.0010), half: [0.0775, 0.0053, 0.0145] },
        BladeSegmentBox { center: Vec3::new(0.3000, 0.0, -0.0020), half: [0.0550, 0.0045, 0.0110] },
        BladeSegmentBox { center: Vec3::new(0.3815, 0.0, -0.0045), half: [0.0265, 0.0040, 0.0075] },
    ];
    for i in 0..BLADE_SEGMENT_COUNT {
        let src = LEFT_NOMINAL[i];
        out.boxes[i].center = Vec3::new(src.center.x * sx * sc, src.center.y * sc, src.center.z * sz * sc);
        out.boxes[i].half[0] = (src.half[0] * sc).max(0.004);
        out.boxes[i].half[1] = (src.half[1] * sc).max(0.0015);
        out.boxes[i].half[2] = (src.half[2] * sc).max(0.0050);
    }
    out.local_com = Vec3::new(0.035 * sx * sc, 0.0, -0.004 * sz * sc);
    out.scale = sc;
    out.valid = true;
    out
}

// ------------------------------------------------------------------ Forearm <-> blade03_JNT calibration

#[derive(Clone, Copy, Debug)]
pub struct ForearmBladeRig {
    pub shoulder_model: Vec3,
    pub forearm_model: Vec3,
    pub elbow_pole_model: Vec3,
    pub upper_arm_len: f32,
    pub fore_arm_len: f32,
    pub has_shoulder: bool,
    pub dorsal_in_hand: Vec3,
    pub mount_bias: Quat,
    pub wrist_offset_in_mount: Vec3,
    pub deploy_scale: f32,
    pub calibrated: bool,
}

impl Default for ForearmBladeRig {
    fn default() -> Self {
        Self {
            shoulder_model: Vec3::ZERO,
            forearm_model: Vec3::ZERO,
            elbow_pole_model: Vec3::new(0.0, -1.0, 0.0),
            upper_arm_len: 0.28,
            fore_arm_len: 0.26,
            has_shoulder: false,
            dorsal_in_hand: Vec3::new(0.0, 0.0, 1.0),
            mount_bias: Quat::IDENTITY,
            wrist_offset_in_mount: Vec3::ZERO,
            deploy_scale: 1.0,
            calibrated: false,
        }
    }
}

pub fn compute_mount_frame(forearm_pos: Vec3, wrist_pos: Vec3, hand_rot: Quat, dorsal_in_hand: Vec3) -> Option<Quat> {
    if !finite3(forearm_pos) || !finite3(wrist_pos) || !finite_q(hand_rot) || !finite3(dorsal_in_hand) {
        return None;
    }
    let axis_raw = vsub(wrist_pos, forearm_pos);
    let axis_len = len3(axis_raw);
    if !(0.05..=0.75).contains(&axis_len) {
        return None;
    }
    let axis = vmul(axis_raw, 1.0 / axis_len);
    let mut dorsal = qrot(hand_rot, dorsal_in_hand);
    dorsal = vsub(dorsal, vmul(axis, dot3(dorsal, axis)));
    let dorsal_len = len3(dorsal);
    if dorsal_len < 1e-3 {
        return None;
    }
    dorsal = vmul(dorsal, 1.0 / dorsal_len);

    let cy = axis.y;
    let mut swing = Quat::IDENTITY;
    if cy < -0.9999 {
        swing = Quat::new(1.0, 0.0, 0.0, 0.0);
    } else if cy < 0.9999 {
        let cr = cross3(Vec3::new(0.0, 1.0, 0.0), axis);
        swing = Quat::new(cr.x, cr.y, cr.z, 1.0 + cy);
        if !qnorm(&mut swing) {
            return None;
        }
    }
    let normal = qrot(swing, Vec3::new(0.0, 0.0, 1.0));
    let cr2 = cross3(normal, dorsal);
    let half = 0.5 * dot3(cr2, axis).atan2(dot3(normal, dorsal));
    let sh = half.sin();
    let turn = Quat::new(axis.x * sh, axis.y * sh, axis.z * sh, half.cos());
    let mut out = qmul(turn, swing);
    qnorm(&mut out).then_some(out)
}

pub fn reconstruct_raw_elbow(rig: &ForearmBladeRig, raw_wrist_model: Vec3) -> Vec3 {
    if !rig.has_shoulder || !finite3(rig.shoulder_model) || !finite3(raw_wrist_model) {
        return rig.forearm_model;
    }
    let sw = vsub(raw_wrist_model, rig.shoulder_model);
    let raw_dist = len3(sw);
    if raw_dist < 0.04 {
        return rig.forearm_model;
    }
    let l1 = rig.upper_arm_len.clamp(0.14, 0.50);
    let l2 = rig.fore_arm_len.clamp(0.14, 0.50);
    let min_d = (l1 - l2).abs() + 0.005;
    let max_d = (l1 + l2) - 1e-5;
    let dir = vmul(sw, 1.0 / raw_dist);
    if raw_dist >= max_d {
        return vadd(rig.shoulder_model, vmul(dir, l1));
    }
    let dist = raw_dist.clamp(min_d, max_d);
    let mut pole = vsub(rig.elbow_pole_model, vmul(dir, dot3(rig.elbow_pole_model, dir)));
    let pole_len = len3(pole);
    if pole_len < 1e-3 {
        return rig.forearm_model;
    }
    pole = vmul(pole, 1.0 / pole_len);
    let a = (l1 * l1 + dist * dist - l2 * l2) / (2.0 * dist);
    let h = (l1 * l1 - a * a).max(0.0).sqrt();
    let elbow = vadd(vadd(rig.shoulder_model, vmul(dir, a)), vmul(pole, h));
    if finite3(elbow) { elbow } else { rig.forearm_model }
}

pub fn calibrate_forearm_blade_rig(
    side: usize,
    shoulder_model: Vec3,
    forearm_model: Vec3,
    raw_wrist_model: Vec3,
    mut raw_hand_rot_model: Quat,
    blade3_pos_model: Vec3,
    mut blade3_rot_model: Quat,
    deploy_scale: f32,
    out_rig: &mut ForearmBladeRig,
) -> bool {
    if side >= 2
        || !finite3(forearm_model)
        || !finite3(raw_wrist_model)
        || !finite_q(raw_hand_rot_model)
        || !finite3(blade3_pos_model)
        || !finite_q(blade3_rot_model)
    {
        return false;
    }
    if !qnorm(&mut blade3_rot_model) || !qnorm(&mut raw_hand_rot_model) {
        return false;
    }
    let mut mount_actual = qmul(blade3_rot_model, qconj(BLADE3_MOUNT_ROT[side]));
    if !qnorm(&mut mount_actual) {
        return false;
    }
    let dorsal_model = qrot(mount_actual, Vec3::new(0.0, 0.0, 1.0));
    let dorsal_local = norm3(qrot(qconj(raw_hand_rot_model), dorsal_model), Vec3::new(0.0, 0.0, 1.0));
    let off_in_mount = qrot(qconj(mount_actual), vsub(blade3_pos_model, raw_wrist_model));
    if !finite3(off_in_mount) || len3(off_in_mount) > 0.55 {
        return false;
    }
    out_rig.forearm_model = forearm_model;
    out_rig.dorsal_in_hand = dorsal_local;
    out_rig.wrist_offset_in_mount = off_in_mount;
    out_rig.mount_bias = Quat::IDENTITY;
    if let Some(computed_mount) = compute_mount_frame(forearm_model, raw_wrist_model, raw_hand_rot_model, dorsal_local) {
        let mut bias = qmul(qconj(computed_mount), mount_actual);
        if qnorm(&mut bias) {
            out_rig.mount_bias = q_clamp_angle(bias, 12.0 * PI / 180.0);
        }
    }
    out_rig.deploy_scale = if deploy_scale.is_finite() { deploy_scale } else { 1.0 }.clamp(0.5, 2.0);
    out_rig.has_shoulder = false;
    if finite3(shoulder_model) {
        let l1 = len3(vsub(forearm_model, shoulder_model));
        let l2 = len3(vsub(raw_wrist_model, forearm_model));
        let sw = vsub(raw_wrist_model, shoulder_model);
        let sw_len = len3(sw);
        if (0.14..=0.50).contains(&l1) && (0.14..=0.50).contains(&l2) && sw_len >= 0.05 {
            out_rig.shoulder_model = shoulder_model;
            out_rig.upper_arm_len = l1;
            out_rig.fore_arm_len = l2;
            let dir = vmul(sw, 1.0 / sw_len);
            let se = vsub(forearm_model, shoulder_model);
            let perp = vsub(se, vmul(dir, dot3(se, dir)));
            let perp_len = len3(perp);
            if perp_len > 1e-4 {
                out_rig.elbow_pole_model = vmul(perp, 1.0 / perp_len);
            } else if len3(out_rig.elbow_pole_model) < 0.5 {
                out_rig.elbow_pole_model = norm3(
                    Vec3::new(if side == 0 { -0.35 } else { 0.35 }, -0.75, -0.55),
                    Vec3::new(0.0, -1.0, 0.0),
                );
            }
            out_rig.has_shoulder = true;
        }
    }
    out_rig.calibrated = true;
    true
}

pub fn compute_raw_blade3_model(
    side: usize,
    rig: &ForearmBladeRig,
    raw_wrist_model: Vec3,
    raw_hand_rot_model: Quat,
) -> Option<(Vec3, Quat, Quat)> {
    if side >= 2 || !rig.calibrated {
        return None;
    }
    let raw_elbow = reconstruct_raw_elbow(rig, raw_wrist_model);
    let base_mount = compute_mount_frame(raw_elbow, raw_wrist_model, raw_hand_rot_model, rig.dorsal_in_hand)?;
    let mut out_mount = qmul(base_mount, rig.mount_bias);
    if !qnorm(&mut out_mount) {
        return None;
    }
    let out_pos = vadd(raw_wrist_model, qrot(out_mount, rig.wrist_offset_in_mount));
    let mut out_rot = qmul(out_mount, BLADE3_MOUNT_ROT[side]);
    if !finite3(out_pos) || !qnorm(&mut out_rot) {
        return None;
    }
    Some((out_pos, out_rot, out_mount))
}

pub fn compute_wrist_from_blade3_model(
    side: usize,
    rig: &ForearmBladeRig,
    solved_blade3_pos_model: Vec3,
    solved_blade3_rot_model: Quat,
    raw_mount_model: Quat,
    raw_hand_rot_model: Quat,
    full_rotation: bool,
    swing_weight: f32,
) -> Option<(Vec3, Quat)> {
    if side >= 2 || !rig.calibrated || !finite3(solved_blade3_pos_model) || !finite_q(solved_blade3_rot_model) {
        return None;
    }
    let mut solved_mount = qmul(solved_blade3_rot_model, qconj(BLADE3_MOUNT_ROT[side]));
    if !qnorm(&mut solved_mount) {
        return None;
    }
    let out_wrist = vsub(solved_blade3_pos_model, qrot(solved_mount, rig.wrist_offset_in_mount));
    let mut dq_mount = qmul(solved_mount, qconj(raw_mount_model));
    if !qnorm(&mut dq_mount) {
        return None;
    }
    if dq_mount.w < 0.0 {
        dq_mount = Quat::new(-dq_mount.x, -dq_mount.y, -dq_mount.z, -dq_mount.w);
    }
    if full_rotation {
        let mut out_rot = qmul(dq_mount, raw_hand_rot_model);
        return (finite3(out_wrist) && qnorm(&mut out_rot)).then_some((out_wrist, out_rot));
    }
    let forearm_axis = norm3(qrot(raw_mount_model, Vec3::new(0.0, 1.0, 0.0)), Vec3::new(0.0, 1.0, 0.0));
    let proj = dot3(Vec3::new(dq_mount.x, dq_mount.y, dq_mount.z), forearm_axis);
    let mut twist = Quat::new(forearm_axis.x * proj, forearm_axis.y * proj, forearm_axis.z * proj, dq_mount.w);
    if !qnorm(&mut twist) {
        twist = Quat::IDENTITY;
    }
    let sw = swing_weight.clamp(0.0, 1.0);
    if sw > 1e-3 {
        let mut swing = qmul(dq_mount, qconj(twist));
        if qnorm(&mut swing) {
            let scaled_swing = qslerp(Quat::IDENTITY, swing, sw);
            let mut out_rot = qmul(qmul(scaled_swing, twist), raw_hand_rot_model);
            return (finite3(out_wrist) && qnorm(&mut out_rot)).then_some((out_wrist, out_rot));
        }
    }
    let mut out_rot = qmul(twist, raw_hand_rot_model);
    (finite3(out_wrist) && qnorm(&mut out_rot)).then_some((out_wrist, out_rot))
}

// ------------------------------------------------------------------ BladeCensus

#[derive(Clone, Copy, Debug, Default)]
pub struct GroupSeen {
    pub group: u64,
    pub n_static: i32,
    pub n_light: i32,
    pub n_kinematic: i32,
    pub n_heavy: i32,
    pub n_ragdoll: i32,
    pub n_player: i32,
    pub capsules: i32,
    pub limbs: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FilterResult {
    pub filter_l: [u32; 4],
    pub filter_r: [u32; 4],
    pub group_bit_l: u32,
    pub group_bit_r: u32,
    pub world_mask: u64,
    pub static_world_mask: u64,
    pub ragdoll_world_mask: u64,
    pub ok: bool,
}

#[derive(Clone, Debug)]
pub struct BladeCensus {
    seen: [GroupSeen; 64],
    count: usize,
    statics: i32,
    lights: i32,
    mask_all: u64,
    foreign_groups: u64,
}

impl Default for BladeCensus {
    fn default() -> Self {
        Self::new()
    }
}

impl BladeCensus {
    pub const HEAVY_MASS_KG: f32 = 50.0;

    pub const fn new() -> Self {
        Self {
            seen: [GroupSeen {
                group: 0,
                n_static: 0,
                n_light: 0,
                n_kinematic: 0,
                n_heavy: 0,
                n_ragdoll: 0,
                n_player: 0,
                capsules: 0,
                limbs: 0,
            }; 64],
            count: 0,
            statics: 0,
            lights: 0,
            mask_all: 0,
            foreign_groups: 0,
        }
    }

    pub fn reset(&mut self) {
        self.count = 0;
        self.statics = 0;
        self.lights = 0;
        self.mask_all = 0;
        self.foreign_groups = 0;
    }

    pub fn note_foreign_shape(&mut self, w: [u32; 4]) {
        let group = u64::from(w[0]) | (u64::from(w[1]) << 32);
        let mask = u64::from(w[2]) | (u64::from(w[3]) << 32);
        if group != !0u64 {
            self.foreign_groups |= group;
        }
        if mask != !0u64 {
            self.mask_all |= mask;
        }
    }

    pub fn record_shape(
        &mut self,
        w: [u32; 4],
        is_static: bool,
        is_kinematic: bool,
        is_heavy: bool,
        by_player: bool,
        is_capsule: bool,
        cap_radius: f32,
        cap_half: f32,
        is_ragdoll: bool,
    ) {
        let group = u64::from(w[0]) | (u64::from(w[1]) << 32);
        let mask = u64::from(w[2]) | (u64::from(w[3]) << 32);
        if group == 0 || group == !0u64 || mask == !0u64 {
            return;
        }
        self.mask_all |= mask;
        let idx = match (0..self.count).find(|&i| self.seen[i].group == group) {
            Some(i) => i,
            None => {
                if self.count >= 64 {
                    return;
                }
                self.seen[self.count] = GroupSeen { group, ..Default::default() };
                let i = self.count;
                self.count += 1;
                i
            }
        };
        let g = &mut self.seen[idx];
        if is_static {
            g.n_static += 1;
            self.statics += 1;
        } else if is_ragdoll {
            g.n_ragdoll += 1;
        } else if is_kinematic {
            g.n_kinematic += 1;
        } else if is_heavy {
            g.n_heavy += 1;
        } else {
            g.n_light += 1;
            self.lights += 1;
        }
        if by_player && is_kinematic {
            g.n_player += 1;
        }
        if is_kinematic && is_capsule {
            g.capsules += 1;
            if cap_radius < 0.15 && cap_half < 0.40 {
                g.limbs += 1;
            }
        }
    }

    pub fn worth_meeting(g: &GroupSeen) -> bool {
        if g.n_ragdoll > 0 && g.n_static == 0 {
            return false;
        }
        let good = g.n_static + g.n_light + g.n_kinematic;
        let controllers = (g.capsules - g.limbs > g.limbs) && (g.n_static + g.n_light == 0);
        good > 0 && g.n_player == 0 && (g.n_heavy * 10 <= good) && !controllers
    }

    pub fn build_filter(&self, keep_bit_l: u32, keep_bit_r: u32) -> FilterResult {
        let mut res = FilterResult::default();
        if self.count == 0 || self.statics == 0 {
            return res;
        }
        let mut player_bits = 0u64;
        let mut all_world_groups = 0u64;
        let mut static_all_bits = 0u64;
        let mut ragdoll_all_bits = 0u64;
        for i in 0..self.count {
            let s = &self.seen[i];
            all_world_groups |= s.group;
            if s.n_player > 0 {
                player_bits |= s.group;
            }
            if s.n_static > 0 {
                static_all_bits |= s.group;
            }
            if s.n_ragdoll > 0 {
                ragdoll_all_bits |= s.group;
            }
        }
        let ragdoll_only_bits = ragdoll_all_bits & !static_all_bits;
        let forbidden = self.mask_all | self.foreign_groups | all_world_groups | (3u64 << 62);
        let mut bit_l: i32 = -1;
        let mut bit_r: i32 = -1;
        if (32..=61).contains(&keep_bit_l) && ((forbidden >> keep_bit_l) & 1) == 0 {
            bit_l = keep_bit_l as i32;
        }
        if (32..=61).contains(&keep_bit_r) && keep_bit_r != keep_bit_l && ((forbidden >> keep_bit_r) & 1) == 0 {
            bit_r = keep_bit_r as i32;
        }
        for b in 32..=61 {
            if bit_l >= 0 && bit_r >= 0 {
                break;
            }
            if ((forbidden >> b) & 1) != 0 {
                continue;
            }
            if bit_l < 0 && b != bit_r {
                bit_l = b;
            } else if bit_r < 0 && b != bit_l {
                bit_r = b;
            }
        }
        if bit_l < 0 || bit_r < 0 {
            return res;
        }
        let group_l = 1u64 << (bit_l as u32);
        let group_r = 1u64 << (bit_r as u32);
        let allowed = !(3u64 << 62) & !group_l & !group_r & !player_bits & !self.foreign_groups & !ragdoll_only_bits;
        let mut mask = 0u64;
        for i in 0..self.count {
            let g = &self.seen[i];
            if !Self::worth_meeting(g) || (g.group & mask) != 0 {
                continue;
            }
            let mut best_bit: i32 = -1;
            let mut best_cost = 0i32;
            for b in 0..62 {
                if ((g.group >> b) & 1) == 0 || ((allowed >> b) & 1) == 0 {
                    continue;
                }
                let mut cost = 0i32;
                for j in 0..self.count {
                    if ((self.seen[j].group >> b) & 1) != 0 && !Self::worth_meeting(&self.seen[j]) {
                        let sj = &self.seen[j];
                        cost += sj.n_static + sj.n_light + sj.n_kinematic + sj.n_heavy + sj.n_ragdoll;
                    }
                }
                if best_bit < 0 || cost < best_cost {
                    best_bit = b;
                    best_cost = cost;
                }
            }
            if best_bit >= 0 {
                mask |= 1u64 << (best_bit as u32);
            }
        }
        if mask == 0 {
            return res;
        }
        let mut static_mask = 0u64;
        for i in 0..self.count {
            let g = &self.seen[i];
            if g.n_static > 0 && Self::worth_meeting(g) {
                static_mask |= g.group & mask;
            }
        }
        res.filter_l = [group_l as u32, (group_l >> 32) as u32, mask as u32, (mask >> 32) as u32];
        res.filter_r = [group_r as u32, (group_r >> 32) as u32, mask as u32, (mask >> 32) as u32];
        res.group_bit_l = bit_l as u32;
        res.group_bit_r = bit_r as u32;
        res.world_mask = mask;
        res.static_world_mask = static_mask;
        res.ragdoll_world_mask = ragdoll_only_bits;
        res.ok = true;
        res
    }

    pub fn static_count(&self) -> i32 {
        self.statics
    }

    pub fn light_count(&self) -> i32 {
        self.lights
    }

    pub fn group_count(&self) -> usize {
        self.count
    }

    pub fn foreign_group_mask(&self) -> u64 {
        self.foreign_groups
    }
}

// ------------------------------------------------------------------ BladeMotor

#[derive(Clone, Copy, Debug, Default)]
pub struct ImpaleDrive {
    pub active: bool,
    pub heavy: bool,
    pub rail_axis: Vec3,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SteerCommand {
    pub teleport: bool,
    pub touching: bool,
    pub new_contact: bool,
    pub linear_vel: Vec3,
    pub angular_vel: Vec3,
}

#[derive(Clone, Debug)]
pub struct BladeMotor {
    gave_valid: bool,
    was_touching: bool,
    has_prev_target: bool,
    gave_com_vel: Vec3,
    gave_ang_vel: Vec3,
    pushed_out: Vec3,
    prev_target: PxTransform,
    settle_lin: f32,
    last_ask_lin: f32,
    touch_until_ms: u64,
    contact_released_at_ms: u64,
}

impl Default for BladeMotor {
    fn default() -> Self {
        Self::new()
    }
}

impl BladeMotor {
    pub const MASS_KG: f32 = 0.65;
    pub const TELEPORT_GAP_M: f32 = 1.15;
    pub const IMPALE_TELEPORT_GAP_M: f32 = 2.20;
    pub const TOUCH_HOLD_MS: u64 = 70;
    pub const RELEASE_RAMP_MS: u64 = 50;
    pub const PRESS_SPEED_MPS: f32 = 0.075;
    pub const PRESS_CATCH_SPEED_MPS: f32 = 0.45;
    pub const WEAPON_WALL_SPIN_RAD: f32 = 12.0;
    pub const WEAPON_WALL_SPIN_ACCEL: f32 = 1200.0;
    pub const WEAPON_WALL_PRESS_SPIN_RAD: f32 = 5.5;
    pub const WEAPON_WALL_PRESS_SPIN_ACCEL: f32 = 320.0;
    pub const BODY_PUSH_MIN_HORIZ_NORMAL: f32 = 0.35;
    pub const BODY_PUSH_DEAD_ZONE_M: f32 = 0.028;
    pub const BODY_BLOCK_DEAD_ZONE_M: f32 = 0.004;
    pub const BODY_PUSH_GAIN: f32 = 4.2;
    pub const BODY_PUSH_MAX_SPEED_MPS: f32 = 1.50;

    pub const fn new() -> Self {
        Self {
            gave_valid: false,
            was_touching: false,
            has_prev_target: false,
            gave_com_vel: Vec3::ZERO,
            gave_ang_vel: Vec3::ZERO,
            pushed_out: Vec3::ZERO,
            prev_target: PxTransform { q: Quat::IDENTITY, p: Vec3::ZERO },
            settle_lin: 1.0,
            last_ask_lin: 0.0,
            touch_until_ms: 0,
            contact_released_at_ms: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn clear_gave(&mut self) {
        self.gave_valid = false;
    }

    pub fn sync_given_lin_vel(&mut self, com_vel: Vec3) {
        if self.gave_valid && finite3(com_vel) {
            self.gave_com_vel = com_vel;
        }
    }

    pub fn is_touching(&self, now_ms: u64) -> bool {
        now_ms < self.touch_until_ms
    }

    pub fn contact_normal(&self) -> Vec3 {
        self.pushed_out
    }

    pub fn compute_wall_body_push(touching: bool, carrying: bool, now_pos: Vec3, target_pos: Vec3, pushed_out: Vec3) -> Vec3 {
        if !touching || carrying || !finite3(now_pos) || !finite3(target_pos) || !finite3(pushed_out) {
            return Vec3::ZERO;
        }
        let nh = (pushed_out.x * pushed_out.x + pushed_out.y * pushed_out.y).sqrt();
        if nh < Self::BODY_PUSH_MIN_HORIZ_NORMAL {
            return Vec3::ZERO;
        }
        let into = -((target_pos.x - now_pos.x) * pushed_out.x + (target_pos.y - now_pos.y) * pushed_out.y) / nh;
        let past = into - Self::BODY_PUSH_DEAD_ZONE_M;
        if !(past > 0.0 && past.is_finite()) {
            return Vec3::ZERO;
        }
        let speed = (Self::BODY_PUSH_GAIN * past).min(Self::BODY_PUSH_MAX_SPEED_MPS);
        Vec3::new(pushed_out.x * speed, pushed_out.y * speed, 0.0)
    }

    pub fn compute_wall_block_normal(touching: bool, carrying: bool, now_pos: Vec3, target_pos: Vec3, pushed_out: Vec3) -> Vec3 {
        if !touching || carrying || !finite3(now_pos) || !finite3(target_pos) || !finite3(pushed_out) {
            return Vec3::ZERO;
        }
        let nh = (pushed_out.x * pushed_out.x + pushed_out.y * pushed_out.y).sqrt();
        if nh < Self::BODY_PUSH_MIN_HORIZ_NORMAL {
            return Vec3::ZERO;
        }
        let into = -((target_pos.x - now_pos.x) * pushed_out.x + (target_pos.y - now_pos.y) * pushed_out.y) / nh;
        if !(into > Self::BODY_BLOCK_DEAD_ZONE_M && into.is_finite()) {
            return Vec3::ZERO;
        }
        Vec3::new(pushed_out.x / nh, pushed_out.y / nh, 0.0)
    }

    pub fn detect_stop_immediate(&self, current_com_vel: Vec3, current_ang_vel: Vec3, carrying: bool) -> bool {
        if !self.gave_valid || carrying {
            return false;
        }
        len3(vsub(current_com_vel, self.gave_com_vel)) > 0.12 || len3(vsub(current_ang_vel, self.gave_ang_vel)) > 1.40
    }

    pub fn compute_steer(
        &mut self,
        now_pose: PxTransform,
        target_pose: PxTransform,
        current_com_vel: Vec3,
        current_ang_vel: Vec3,
        local_com: Vec3,
        dt: f32,
        now_ms: u64,
        force_teleport: bool,
        player_pace: Vec3,
        carrying: bool,
        contact_hull: Option<&BladeCompoundSpec>,
        impale_drive: Option<&ImpaleDrive>,
    ) -> SteerCommand {
        let mut cmd = SteerCommand::default();
        let safe_dt = dt.clamp(0.004, 0.05);
        let pace = if finite3(player_pace) { clamp_len3(player_pace, 15.0) } else { Vec3::ZERO };
        let gap = vsub(target_pose.p, now_pose.p);
        let max_gap = if carrying { Self::IMPALE_TELEPORT_GAP_M } else { Self::TELEPORT_GAP_M };
        if force_teleport || !finite3(now_pose.p) || !finite3(target_pose.p) || len3(gap) > max_gap {
            cmd.teleport = true;
            self.reset();
            return cmd;
        }

        let raw_rate = vmul(gap, 1.0 / safe_dt);
        let impale_active = impale_drive.is_some_and(|d| d.active && len3(d.rail_axis) > 0.5);

        if carrying {
            self.touch_until_ms = 0;
            self.pushed_out = Vec3::ZERO;
        } else if self.gave_valid {
            let dv_solver = vsub(current_com_vel, self.gave_com_vel);
            let dl = len3(dv_solver);
            let da = len3(vsub(current_ang_vel, self.gave_ang_vel));
            const LIN_THRESH: f32 = 0.042;
            const ANG_THRESH: f32 = 0.60;
            if dl > LIN_THRESH || da > ANG_THRESH {
                self.touch_until_ms = now_ms + Self::TOUCH_HOLD_MS;
            }
            if dl > LIN_THRESH {
                let raw_out = vmul(dv_solver, 1.0 / dl);
                let opposes_push = dot3(raw_out, gap) < -0.0015 || dot3(raw_out, vsub(self.gave_com_vel, pace)) < -0.02;
                if self.was_touching && len3(self.pushed_out) > 0.5 {
                    let align = dot3(self.pushed_out, raw_out);
                    if align > 0.45 && opposes_push {
                        self.pushed_out = norm3(vadd(vmul(self.pushed_out, 0.82), vmul(raw_out, 0.18)), self.pushed_out);
                    } else if dot3(gap, self.pushed_out) >= -0.003 && opposes_push {
                        self.pushed_out = raw_out;
                    }
                } else if opposes_push || !self.was_touching {
                    self.pushed_out = raw_out;
                }
            }
        }

        if !carrying && self.was_touching && len3(self.pushed_out) > 0.5 {
            let normal_gap = dot3(gap, self.pushed_out);
            let normal_rel_rate = dot3(vsub(raw_rate, pace), self.pushed_out);
            if normal_gap > 0.005 && normal_rel_rate > 0.35 {
                self.touch_until_ms = 0;
            }
        }

        cmd.touching = !carrying && now_ms < self.touch_until_ms;
        cmd.new_contact = cmd.touching && !self.was_touching;
        if self.was_touching && !cmd.touching {
            self.contact_released_at_ms = now_ms;
        } else if cmd.touching {
            self.contact_released_at_ms = 0;
        }
        self.was_touching = cmd.touching;

        let mut release_blend = 1.0f32;
        if !cmd.touching && !impale_active && self.contact_released_at_ms != 0 {
            let since_rel = now_ms.saturating_sub(self.contact_released_at_ms);
            if since_rel < Self::RELEASE_RAMP_MS {
                release_blend = since_rel as f32 / Self::RELEASE_RAMP_MS as f32;
            } else {
                self.contact_released_at_ms = 0;
            }
        }

        let com_world = qrot(now_pose.q, local_com);
        let mut pivot_vel = vsub(current_com_vel, cross3(current_ang_vel, com_world));
        let have_prev = self.has_prev_target
            && finite3(self.prev_target.p)
            && finite_q(self.prev_target.q)
            && len3(vsub(target_pose.p, self.prev_target.p)) < 0.35;
        let carry_lin = if have_prev { vmul(vsub(target_pose.p, self.prev_target.p), 1.0 / safe_dt) } else { pace };
        let behind_lin = vsub(raw_rate, carry_lin);

        let mut set_pivot_vel;
        let want_ang;
        let max_ang_accel;

        if let Some(drive) = impale_drive.filter(|_| impale_active) {
            self.settle_lin = 1.0;
            self.last_ask_lin = 0.0;
            let rail_axis = norm3(drive.rail_axis, Vec3::new(1.0, 0.0, 0.0));
            let rel_rate = vsub(raw_rate, pace);
            let axial_rate = dot3(rel_rate, rail_axis);
            let lat_rate = vsub(rel_rate, vmul(rail_axis, axial_rate));
            let max_ax_speed = if drive.heavy { 1.15 } else { 1.95 };
            let max_ax_accel = if drive.heavy { 45.0 } else { 72.0 };
            let max_lat_speed = if drive.heavy { 4.60 } else { 6.40 };
            let max_lat_accel = if drive.heavy { 210.0 } else { 250.0 };
            let want_lin = vadd(
                vadd(pace, vmul(rail_axis, axial_rate.clamp(-max_ax_speed, max_ax_speed))),
                clamp_len3(lat_rate, max_lat_speed),
            );
            let diff = vsub(want_lin, pivot_vel);
            let diff_ax = dot3(diff, rail_axis);
            let diff_lat = vsub(diff, vmul(rail_axis, diff_ax));
            let dv_ax = diff_ax.clamp(-max_ax_accel * safe_dt, max_ax_accel * safe_dt);
            let dv_lat = clamp_len3(diff_lat, max_lat_accel * safe_dt);
            set_pivot_vel = vadd(vadd(pivot_vel, vmul(rail_axis, dv_ax)), dv_lat);
            let ang_gain = if drive.heavy { 0.84 } else { 0.95 };
            let max_ang_speed = if drive.heavy { 6.5 } else { 11.5 };
            want_ang = clamp_len3(vmul(q_angular_velocity(now_pose.q, target_pose.q, safe_dt), ang_gain), max_ang_speed);
            max_ang_accel = if drive.heavy { 180.0 } else { 280.0 };
        } else if cmd.touching && len3(self.pushed_out) > 0.5 {
            let total_normal_rate = dot3(raw_rate, self.pushed_out);
            let pace_out_scalar = dot3(pace, self.pushed_out).max(0.0);
            let pace_norm = vmul(self.pushed_out, pace_out_scalar);
            let pace_tang = vsub(pace, vmul(self.pushed_out, dot3(pace, self.pushed_out)));
            let carry_tang = vsub(vsub(carry_lin, vmul(self.pushed_out, dot3(carry_lin, self.pushed_out))), pace_tang);
            let behind_tang = vsub(behind_lin, vmul(self.pushed_out, dot3(behind_lin, self.pushed_out)));
            if total_normal_rate < 0.0 {
                pivot_vel = vsub(pivot_vel, vmul(self.pushed_out, dot3(vsub(pivot_vel, pace_norm), self.pushed_out).max(0.0)));
                let into = (-total_normal_rate * 0.25).min(Self::PRESS_SPEED_MPS);
                let normal_cmd = vadd(pace_norm, vmul(self.pushed_out, -into));
                let tang_cmd = vadd(pace_tang, clamp_len3(vadd(carry_tang, clamp_len3(behind_tang, Self::PRESS_CATCH_SPEED_MPS)), 6.5));
                let want_lin = vadd(normal_cmd, tang_cmd);
                let dvn = len3(vsub(want_lin, pivot_vel));
                if cmd.new_contact {
                    self.settle_lin = 0.65;
                } else if dvn > self.last_ask_lin + 0.015 {
                    self.settle_lin = (self.settle_lin + 3.2 * safe_dt).min(1.0);
                } else {
                    self.settle_lin = (self.settle_lin - 4.0 * safe_dt).max(0.18);
                }
                self.last_ask_lin = dvn;
                let max_lin_accel = (260.0 * self.settle_lin).max(45.0);
                set_pivot_vel = vadd(pivot_vel, clamp_len3(vsub(want_lin, pivot_vel), max_lin_accel * safe_dt));
                want_ang = clamp_len3(q_angular_velocity(now_pose.q, target_pose.q, safe_dt), Self::WEAPON_WALL_PRESS_SPIN_RAD);
                max_ang_accel = Self::WEAPON_WALL_PRESS_SPIN_ACCEL;
            } else {
                self.settle_lin = 1.0;
                self.last_ask_lin = 0.0;
                let normal_cmd = vmul(self.pushed_out, total_normal_rate.min(18.0));
                let tang_cmd = vadd(pace_tang, clamp_len3(vadd(carry_tang, clamp_len3(behind_tang, 2.5)), 8.0));
                let want_lin = vadd(normal_cmd, tang_cmd);
                set_pivot_vel = vadd(pivot_vel, clamp_len3(vsub(want_lin, pivot_vel), 340.0 * safe_dt));
                want_ang = clamp_len3(q_angular_velocity(now_pose.q, target_pose.q, safe_dt), Self::WEAPON_WALL_SPIN_RAD);
                max_ang_accel = Self::WEAPON_WALL_SPIN_ACCEL;
            }
        } else if cmd.touching {
            self.settle_lin = (self.settle_lin - 4.0 * safe_dt).max(0.18);
            let want_lin = vadd(pace, clamp_len3(vmul(vsub(raw_rate, pace), 0.30), 1.2));
            let max_lin_accel = (140.0 * self.settle_lin).max(45.0);
            set_pivot_vel = vadd(pivot_vel, clamp_len3(vsub(want_lin, pivot_vel), max_lin_accel * safe_dt));
            want_ang = clamp_len3(q_angular_velocity(now_pose.q, target_pose.q, safe_dt), Self::WEAPON_WALL_PRESS_SPIN_RAD);
            max_ang_accel = Self::WEAPON_WALL_PRESS_SPIN_ACCEL;
        } else {
            self.settle_lin = 1.0;
            self.last_ask_lin = 0.0;
            let want_lin = vadd(pace, clamp_len3(vsub(raw_rate, pace), 24.0));
            let max_lin_accel = 220.0 + (650.0 - 220.0) * release_blend;
            set_pivot_vel = vadd(pivot_vel, clamp_len3(vsub(want_lin, pivot_vel), max_lin_accel * safe_dt));
            let ang_gain = 0.65 + (1.0 - 0.65) * release_blend;
            let max_ang_speed = 8.0 + (42.0 - 8.0) * release_blend;
            want_ang = clamp_len3(vmul(q_angular_velocity(now_pose.q, target_pose.q, safe_dt), ang_gain), max_ang_speed);
            max_ang_accel = 180.0 + (1800.0 - 180.0) * release_blend;
        }

        let dw = clamp_len3(vsub(want_ang, current_ang_vel), max_ang_accel * safe_dt);
        let mut set_ang = vadd(current_ang_vel, dw);

        if cmd.touching && !cmd.new_contact && len3(self.pushed_out) > 0.5 {
            if let Some(hull) = contact_hull {
                let heel_box = &hull.boxes[0];
                let tip_box = &hull.boxes[BLADE_SEGMENT_COUNT - 1];
                let sign = if tip_box.center.x > heel_box.center.x { 1.0 } else { -1.0 };
                let heel = qrot(now_pose.q, vsub(heel_box.center, Vec3::new(sign * heel_box.half[0], 0.0, 0.0)));
                let tip = qrot(now_pose.q, vadd(tip_box.center, Vec3::new(sign * tip_box.half[0], 0.0, 0.0)));
                let levers = [cross3(tip, self.pushed_out), cross3(heel, self.pushed_out)];
                let depths = [dot3(tip, self.pushed_out), dot3(heel, self.pushed_out)];
                let tip_deep = depths[0] <= depths[1] + 0.04;
                let heel_deep = depths[1] <= depths[0] + 0.04;
                let apply_end = [
                    tip_deep || dot3(want_ang, levers[0]) < -0.05,
                    heel_deep && dot3(want_ang, levers[1]) < -0.05,
                ];
                for e in 0..2 {
                    if !apply_end[e] {
                        continue;
                    }
                    let lever = levers[e];
                    if dot3(vsub(raw_rate, pace), self.pushed_out) <= 0.0 && dot3(want_ang, lever) < -0.05 {
                        set_pivot_vel = vsub(set_pivot_vel, vmul(self.pushed_out, dot3(vsub(set_pivot_vel, pace), self.pushed_out).max(0.0)));
                    }
                    let radial_rate = dot3(set_ang, lever);
                    let allowed = (-0.015 - dot3(vsub(set_pivot_vel, pace), self.pushed_out)).min(0.0);
                    let lever_sq = dot3(lever, lever);
                    if lever_sq > 1e-5 && radial_rate < allowed {
                        set_ang = vadd(set_ang, vmul(lever, (allowed - radial_rate) / lever_sq));
                    }
                }
            }
        }

        let set_com_vel = vadd(set_pivot_vel, cross3(set_ang, com_world));
        cmd.linear_vel = set_com_vel;
        cmd.angular_vel = set_ang;
        self.gave_com_vel = set_com_vel;
        self.gave_ang_vel = set_ang;
        self.gave_valid = true;
        self.prev_target = target_pose;
        self.has_prev_target = true;
        cmd
    }
}

// ------------------------------------------------------------------ BladeVrikFilter

#[derive(Clone, Debug)]
pub struct BladeVrikFilter {
    stuck_pos: Vec3,
    stuck_prev_pos: Vec3,
    stuck_vel: Vec3,
    stuck_rot: Quat,
    stuck_prev_rot: Quat,
    stuck_spin: f32,
    residual_offset: Vec3,
    residual_delta_rot: Quat,
    last_out_pos: Vec3,
    last_out_rot: Quat,
    last_feedback_ms: u64,
    was_engaged: bool,
    last_out_valid: bool,
    last_out_applied: bool,
}

impl Default for BladeVrikFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl BladeVrikFilter {
    pub const MAX_VRIK_OFFSET_M: f32 = 0.82;
    pub const MAX_VRIK_LEVER_RAD: f32 = 32.0 * PI / 180.0;
    pub const MAX_VRIK_IMPALE_LEVER_RAD: f32 = 65.0 * PI / 180.0;
    pub const FREE_AIR_DEADZONE_M: f32 = 0.0015;
    pub const FREE_AIR_DEADZONE_RAD: f32 = 0.008;
    pub const ONE_EURO_MIN_HZ: f32 = 2.0;
    pub const ONE_EURO_BETA: f32 = 42.0;
    pub const ONE_EURO_SPEED_HZ: f32 = 2.5;
    pub const STICK_HOLD_M: f32 = 0.010;
    pub const STICK_TURN_RAD: f32 = 0.05;
    pub const REST_DEADBAND_M: f32 = 0.0022;
    pub const REST_DEADBAND_RAD: f32 = 0.008;
    pub const RELEASE_BLEND_MS: u64 = 45;

    pub const fn new() -> Self {
        Self {
            stuck_pos: Vec3::ZERO,
            stuck_prev_pos: Vec3::ZERO,
            stuck_vel: Vec3::ZERO,
            stuck_rot: Quat::IDENTITY,
            stuck_prev_rot: Quat::IDENTITY,
            stuck_spin: 0.0,
            residual_offset: Vec3::ZERO,
            residual_delta_rot: Quat::IDENTITY,
            last_out_pos: Vec3::ZERO,
            last_out_rot: Quat::IDENTITY,
            last_feedback_ms: 0,
            was_engaged: false,
            last_out_valid: false,
            last_out_applied: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn compute_vrik_feedback(
        &mut self,
        active: bool,
        touching: bool,
        raw_wrist_model: Vec3,
        raw_rot_model: Quat,
        solved_wrist_model: Vec3,
        solved_rot_model: Quat,
        now_ms: u64,
        impaling: bool,
        dt_override_sec: f32,
        shoulder_model: Option<Vec3>,
    ) -> Option<(Vec3, Quat)> {
        let raw_dt = if dt_override_sec >= 0.0 {
            dt_override_sec
        } else if self.last_feedback_ms == 0 {
            0.011
        } else {
            now_ms.saturating_sub(self.last_feedback_ms) as f32 * 0.001
        };

        if self.last_out_valid && dt_override_sec >= 0.0 && raw_dt < 0.004 && self.was_engaged == (active && touching) {
            return self.last_out_applied.then_some((self.last_out_pos, self.last_out_rot));
        }

        let dt = raw_dt.clamp(0.004, 0.05);
        self.last_feedback_ms = now_ms;

        let mut target_pos = raw_wrist_model;
        let mut target_rot = raw_rot_model;
        let mut engaged = false;

        if active && touching && finite3(solved_wrist_model) && finite_q(solved_rot_model) {
            let raw_off = vsub(solved_wrist_model, raw_wrist_model);
            let off_len = len3(raw_off);
            let mut raw_delta = qmul(solved_rot_model, qconj(raw_rot_model));
            qnorm(&mut raw_delta);
            let ang = q_angle_rad(raw_delta);
            let pos_thresh = if self.was_engaged { 0.0010 } else { Self::FREE_AIR_DEADZONE_M };
            let ang_thresh = if self.was_engaged { 0.005 } else { Self::FREE_AIR_DEADZONE_RAD };
            if impaling || off_len > pos_thresh || ang > ang_thresh {
                let max_lever = if impaling { Self::MAX_VRIK_IMPALE_LEVER_RAD } else { Self::MAX_VRIK_LEVER_RAD };
                let clamped_off = clamp_len3(raw_off, Self::MAX_VRIK_OFFSET_M);
                let clamped_delta = q_clamp_angle(raw_delta, max_lever);
                target_pos = vadd(raw_wrist_model, clamped_off);
                target_rot = qmul(clamped_delta, raw_rot_model);
                qnorm(&mut target_rot);
                engaged = true;
            }
        }

        if engaged {
            if !self.was_engaged {
                self.stuck_pos = target_pos;
                self.stuck_prev_pos = target_pos;
                self.stuck_vel = Vec3::ZERO;
                self.stuck_rot = target_rot;
                self.stuck_prev_rot = target_rot;
                self.stuck_spin = 0.0;
            } else {
                const TWO_PI: f32 = 6.2831853;
                let speed_alpha = 1.0 - (-TWO_PI * Self::ONE_EURO_SPEED_HZ * dt).exp();
                let inst_vel = vmul(vsub(target_pos, self.stuck_prev_pos), 1.0 / dt);
                self.stuck_vel = vadd(self.stuck_vel, vmul(vsub(inst_vel, self.stuck_vel), speed_alpha));
                let sp = len3(self.stuck_vel);

                let mut step_q = qmul(target_rot, qconj(self.stuck_prev_rot));
                qnorm(&mut step_q);
                let inst_spin = q_angle_rad(step_q) / dt;
                self.stuck_spin += (inst_spin - self.stuck_spin) * speed_alpha;

                self.stuck_prev_pos = target_pos;
                self.stuck_prev_rot = target_rot;

                let cutoff = Self::ONE_EURO_MIN_HZ + Self::ONE_EURO_BETA * (sp + 0.10 * self.stuck_spin);
                let alpha = 1.0 - (-TWO_PI * cutoff * dt).exp();

                let pos_diff = vsub(target_pos, self.stuck_pos);
                let pos_dist = len3(pos_diff);
                if pos_dist >= Self::REST_DEADBAND_M || sp >= 0.035 {
                    self.stuck_pos = vadd(self.stuck_pos, vmul(pos_diff, alpha));
                    let lag = vsub(target_pos, self.stuck_pos);
                    let lag_len = len3(lag);
                    if lag_len > Self::STICK_HOLD_M {
                        self.stuck_pos = vadd(self.stuck_pos, vmul(lag, 1.0 - Self::STICK_HOLD_M / lag_len));
                    }
                }

                let mut rot_diff = qmul(target_rot, qconj(self.stuck_rot));
                qnorm(&mut rot_diff);
                let rot_dist = q_angle_rad(rot_diff);
                if rot_dist >= Self::REST_DEADBAND_RAD || self.stuck_spin >= 0.15 {
                    self.stuck_rot = qslerp(self.stuck_rot, target_rot, alpha);
                    let mut rem_q = qmul(target_rot, qconj(self.stuck_rot));
                    qnorm(&mut rem_q);
                    let rem_ang = q_angle_rad(rem_q);
                    if rem_ang > Self::STICK_TURN_RAD {
                        let catch_frac = 1.0 - Self::STICK_TURN_RAD / rem_ang;
                        self.stuck_rot = qslerp(self.stuck_rot, target_rot, catch_frac);
                    }
                }
            }

            let mut guarded_pos = self.stuck_pos;
            if !impaling {
                if let Some(sh) = shoulder_model.filter(|&s| finite3(s)) {
                    let max_reach = len3(vsub(raw_wrist_model, sh)) + 0.015;
                    let from_sh = vsub(guarded_pos, sh);
                    let out_reach = len3(from_sh);
                    if out_reach > max_reach && out_reach > 1e-4 {
                        guarded_pos = vadd(sh, vmul(from_sh, max_reach / out_reach));
                        self.stuck_pos = guarded_pos;
                    }
                }
            }

            self.residual_offset = clamp_len3(vsub(guarded_pos, raw_wrist_model), Self::MAX_VRIK_OFFSET_M);
            self.residual_delta_rot = qmul(self.stuck_rot, qconj(raw_rot_model));
            qnorm(&mut self.residual_delta_rot);
            let out_wrist = vadd(raw_wrist_model, self.residual_offset);
            let mut out_rot = qmul(self.residual_delta_rot, raw_rot_model);
            qnorm(&mut out_rot);
            self.was_engaged = true;
            self.last_out_pos = out_wrist;
            self.last_out_rot = out_rot;
            self.last_out_applied = true;
            self.last_out_valid = true;
            return Some((out_wrist, out_rot));
        }

        self.was_engaged = false;
        let tau = Self::RELEASE_BLEND_MS as f32 * 0.001;
        let alpha = 1.0 - (-dt / tau.max(0.004)).exp();
        self.residual_offset = vmul(self.residual_offset, 1.0 - alpha);
        self.residual_delta_rot = qslerp(self.residual_delta_rot, Quat::IDENTITY, alpha);
        if len3(self.residual_offset) < 0.001 && q_angle_rad(self.residual_delta_rot) < 0.005 {
            self.residual_offset = Vec3::ZERO;
            self.residual_delta_rot = Quat::IDENTITY;
            self.last_out_applied = false;
            self.last_out_valid = true;
            return None;
        }
        let out_wrist = vadd(raw_wrist_model, self.residual_offset);
        let mut out_rot = qmul(self.residual_delta_rot, raw_rot_model);
        qnorm(&mut out_rot);
        self.last_out_pos = out_wrist;
        self.last_out_rot = out_rot;
        self.last_out_applied = true;
        self.last_out_valid = true;
        Some((out_wrist, out_rot))
    }
}

// ------------------------------------------------------------------ Corpse Impale / Pin / Recall

#[derive(Clone, Copy, Debug, Default)]
pub struct ImpaleHandRetreat {
    pub prev_wrist: Vec3,
    pub advance: f32,
    pub furthest_advance: f32,
    pub tracked: bool,
}

impl ImpaleHandRetreat {
    pub fn update(&mut self, wrist: Vec3, current_axis: Vec3) -> f32 {
        if !finite3(wrist) || !finite3(current_axis) {
            return self.furthest_advance - self.advance;
        }
        if !self.tracked {
            self.prev_wrist = wrist;
            self.advance = 0.0;
            self.furthest_advance = 0.0;
            self.tracked = true;
            return 0.0;
        }
        let dir = norm3(current_axis, Vec3::new(1.0, 0.0, 0.0));
        let step = dot3(vsub(wrist, self.prev_wrist), dir);
        self.prev_wrist = wrist;
        if step.is_finite() && step.abs() < 0.40 {
            self.advance += step;
            self.furthest_advance = self.furthest_advance.max(self.advance);
        }
        self.furthest_advance - self.advance
    }
}

pub fn compute_raw_impale_slide(
    hand_blade_pose: PxTransform,
    blade_frame: PxTransform,
    body_pose: PxTransform,
    body_frame: PxTransform,
) -> Option<f32> {
    if !finite3(hand_blade_pose.p) || !finite_q(hand_blade_pose.q) || !finite3(body_pose.p) || !finite_q(body_pose.q) {
        return None;
    }
    let hand_mid = vadd(hand_blade_pose.p, qrot(hand_blade_pose.q, blade_frame.p));
    let body_anchor = vadd(body_pose.p, qrot(body_pose.q, body_frame.p));
    let hand_rail_q = qmul(hand_blade_pose.q, blade_frame.q);
    let hand_axis = norm3(qrot(hand_rail_q, Vec3::new(1.0, 0.0, 0.0)), Vec3::new(1.0, 0.0, 0.0));
    let slide = dot3(vsub(body_anchor, hand_mid), hand_axis);
    slide.is_finite().then_some(slide)
}

#[inline]
pub fn impale_withdrawn(solved_slide: f32, hand_slide: f32, hand_retreat: f32, half_span: f32) -> bool {
    if hand_slide >= half_span + 0.14 && hand_retreat >= 0.08 {
        return true;
    }
    solved_slide >= half_span - 0.025 && hand_slide >= half_span + 0.04 && hand_retreat >= 0.07
}

#[inline]
pub fn should_detach_slid_off_tip(
    held_ms: u64,
    slide_from_mid: f32,
    half_span: f32,
    body_along_blade_speed: f32,
    axis_world_z: f32,
    hand_retreat: f32,
) -> bool {
    if held_ms < 1400 || slide_from_mid < half_span - 0.012 {
        return false;
    }
    if axis_world_z <= -0.78 && body_along_blade_speed > 1.10 {
        return true;
    }
    if body_along_blade_speed > 2.60 {
        return true;
    }
    hand_retreat >= 0.08 && body_along_blade_speed > 0.65
}

#[inline]
pub fn impale_entry_damping(solved_slide: f32, half_span: f32, catch_up_speed: f32, body_mass: f32) -> f32 {
    if solved_slide > half_span - 0.05 && catch_up_speed > 0.0 {
        if body_mass < 3.0 { 16.0 } else { 28.0 }
    } else if body_mass < 3.0 {
        22.0
    } else {
        48.0
    }
}

pub fn build_blade_rail_frames(
    side: usize,
    deploy_scale: f32,
    blade_pose: PxTransform,
    body_pose: PxTransform,
    hit_px: Vec3,
) -> Option<(PxTransform, PxTransform, f32, f32)> {
    if side >= 2
        || !finite3(blade_pose.p)
        || !finite_q(blade_pose.q)
        || !finite3(body_pose.p)
        || !finite_q(body_pose.q)
        || !finite3(hit_px)
    {
        return None;
    }
    let mut bq = blade_pose.q;
    let mut tq = body_pose.q;
    if !qnorm(&mut bq) || !qnorm(&mut tq) {
        return None;
    }
    let sc = if deploy_scale.is_finite() { deploy_scale } else { 1.0 }.clamp(0.5, 2.0);
    let sx = if side == 0 { 1.0 } else { -1.0 };
    let min_x = -0.105 * sc;
    let max_x = 0.408 * sc;
    let mid_x = 0.5 * (min_x + max_x);
    let half_span = 0.5 * (max_x - min_x);

    let blade_frame = PxTransform {
        p: Vec3::new(mid_x * sx, 0.0, 0.0),
        q: if side == 0 { Quat::IDENTITY } else { Quat::new(0.0, 1.0, 0.0, 0.0) },
    };
    let blade_frame_world_q = qmul(bq, blade_frame.q);
    let blade_mid_world = vadd(blade_pose.p, qrot(bq, blade_frame.p));
    let rail_axis_world = norm3(qrot(blade_frame_world_q, Vec3::new(1.0, 0.0, 0.0)), Vec3::new(1.0, 0.0, 0.0));

    let raw_slide = dot3(vsub(hit_px, blade_mid_world), rail_axis_world);
    if !raw_slide.is_finite() || raw_slide < -half_span - 0.04 || raw_slide > half_span + 0.065 {
        return None;
    }
    let clamped_slide = raw_slide.clamp(-half_span + 0.025, half_span - 0.130);
    let anchor_world = vadd(blade_mid_world, vmul(rail_axis_world, clamped_slide));
    if len3(vsub(hit_px, anchor_world)) > 0.14 {
        return None;
    }

    let mut rel_body = qrot(qconj(tq), vsub(anchor_world, body_pose.p));
    let initial_slide;
    if !finite3(rel_body) {
        return None;
    }
    if len3(rel_body) > 0.18 {
        let body_slide = dot3(vsub(body_pose.p, blade_mid_world), rail_axis_world).clamp(-half_span + 0.025, half_span - 0.130);
        let body_on_blade = vadd(blade_mid_world, vmul(rail_axis_world, body_slide));
        let body_rel = qrot(qconj(tq), vsub(body_on_blade, body_pose.p));
        if finite3(body_rel) && len3(body_rel) <= 0.18 {
            rel_body = body_rel;
            initial_slide = body_slide;
        } else {
            return None;
        }
    } else {
        initial_slide = clamped_slide;
    }
    let mut body_q = qmul(qconj(tq), blade_frame_world_q);
    if !qnorm(&mut body_q) || !initial_slide.is_finite() || half_span <= 0.08 {
        return None;
    }
    Some((blade_frame, PxTransform { q: body_q, p: rel_body }, half_span, initial_slide))
}

pub fn evaluate_impale_slide(
    blade_pose: PxTransform,
    blade_frame: PxTransform,
    body_pose: PxTransform,
    body_frame: PxTransform,
) -> Option<(f32, f32, Vec3, f32)> {
    if !finite3(blade_pose.p) || !finite_q(blade_pose.q) || !finite3(body_pose.p) || !finite_q(body_pose.q) {
        return None;
    }
    let blade_mid = vadd(blade_pose.p, qrot(blade_pose.q, blade_frame.p));
    let body_anchor = vadd(body_pose.p, qrot(body_pose.q, body_frame.p));
    let rail_q = qmul(blade_pose.q, blade_frame.q);
    let axis_world = norm3(qrot(rail_q, Vec3::new(1.0, 0.0, 0.0)), Vec3::new(1.0, 0.0, 0.0));
    let delta = vsub(body_anchor, blade_mid);
    let slide = dot3(delta, axis_world);
    let perp = vsub(delta, vmul(axis_world, slide));
    let perp_dist = len3(perp);
    let body_rail_q = qmul(body_pose.q, body_frame.q);
    let body_axis = norm3(qrot(body_rail_q, Vec3::new(1.0, 0.0, 0.0)), axis_world);
    let align_cos = dot3(axis_world, body_axis);
    (slide.is_finite() && perp_dist.is_finite()).then_some((slide, perp_dist, axis_world, align_cos))
}

pub fn damp_impale_slide(
    blade_vel: &mut Vec3,
    body_vel: &mut Vec3,
    axis_world: Vec3,
    blade_mass: f32,
    body_mass: f32,
    damping_rate: f32,
    dt: f32,
    kinematic_body: bool,
    apply_to_blade: bool,
) -> bool {
    if !finite3(*blade_vel)
        || !finite3(*body_vel)
        || !finite3(axis_world)
        || !(blade_mass > 0.0 && blade_mass.is_finite())
        || (!kinematic_body && !(body_mass > 0.0 && body_mass.is_finite()))
        || !(damping_rate > 0.0 && damping_rate.is_finite())
        || !(dt > 0.0 && dt <= 0.1)
    {
        return false;
    }
    let dir = norm3(axis_world, Vec3::new(1.0, 0.0, 0.0));
    let rel = dot3(vsub(*blade_vel, *body_vel), dir);
    if !rel.is_finite() || rel.abs() < 1e-4 {
        return false;
    }
    let decay = 1.0 - (-damping_rate.min(60.0) * dt).exp();
    let reduction = rel * decay;
    if kinematic_body {
        if apply_to_blade {
            *blade_vel = vsub(*blade_vel, vmul(dir, reduction));
        }
        return apply_to_blade;
    }
    if apply_to_blade {
        let blade_share = body_mass / (blade_mass + body_mass);
        *blade_vel = vsub(*blade_vel, vmul(dir, reduction * blade_share));
        *body_vel = vadd(*body_vel, vmul(dir, reduction * (1.0 - blade_share)));
    } else {
        *body_vel = vadd(*body_vel, vmul(dir, reduction));
    }
    true
}

pub fn score_impale_candidate(
    mass_kg: f32,
    bounds: PxBounds,
    is_kinematic: bool,
    seg_a: Vec3,
    seg_b: Vec3,
    prefer_px: Vec3,
    max_dist_m: f32,
) -> Option<f32> {
    if is_kinematic || !mass_kg.is_finite() || !(0.15..=14.0).contains(&mass_kg) {
        return None;
    }
    let ex = bounds.hi[0] - bounds.lo[0];
    let ey = bounds.hi[1] - bounds.lo[1];
    let ez = bounds.hi[2] - bounds.lo[2];
    if !ex.is_finite() || !ey.is_finite() || !ez.is_finite() || ex < 0.0 || ey < 0.0 || ez < 0.0 {
        return None;
    }
    let max_side = ex.max(ey).max(ez);
    if !(0.065..=1.75).contains(&max_side) {
        return None;
    }
    let c = Vec3::new(
        0.5 * (bounds.lo[0] + bounds.hi[0]),
        0.5 * (bounds.lo[1] + bounds.hi[1]),
        0.5 * (bounds.lo[2] + bounds.hi[2]),
    );
    let ab = vsub(seg_b, seg_a);
    let ab2 = dot3(ab, ab);
    let t = if ab2 > 1e-6 { (dot3(vsub(c, seg_a), ab) / ab2).clamp(0.0, 1.0) } else { 0.0 };
    let on_seg = vadd(seg_a, vmul(ab, t));
    let out_axis = |v: f32, lo: f32, hi: f32| if v < lo { lo - v } else if v > hi { v - hi } else { 0.0 };
    let seg_gap = len3(Vec3::new(
        out_axis(on_seg.x, bounds.lo[0], bounds.hi[0]),
        out_axis(on_seg.y, bounds.lo[1], bounds.hi[1]),
        out_axis(on_seg.z, bounds.lo[2], bounds.hi[2]),
    ));
    if seg_gap > max_dist_m {
        return None;
    }
    let pref_gap = len3(Vec3::new(
        out_axis(prefer_px.x, bounds.lo[0], bounds.hi[0]),
        out_axis(prefer_px.y, bounds.lo[1], bounds.hi[1]),
        out_axis(prefer_px.z, bounds.lo[2], bounds.hi[2]),
    ));
    if pref_gap > max_dist_m {
        return None;
    }
    let vol = (ex * ey * ez).clamp(0.0, 2.0);
    let score = seg_gap * 2.0 + pref_gap + vol * 0.15;
    score.is_finite().then_some(score)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CorpseRail {
    pub guard: f32,
    pub wall: f32,
}

impl CorpseRail {
    pub const MOST: f32 = 0.80;
    pub const LEAST: f32 = 0.02;

    pub fn new(to_guard: f32, to_wall: f32) -> Self {
        Self { guard: Self::clean(to_guard), wall: Self::clean(to_wall) }
    }
    pub fn clean(v: f32) -> f32 {
        if v.is_finite() { v.clamp(0.0, Self::MOST) } else { 0.0 }
    }
    pub fn slides(&self) -> bool {
        self.guard + self.wall >= Self::LEAST
    }
    pub fn half(&self) -> f32 {
        if self.slides() { 0.5 * (self.guard + self.wall) } else { 0.0 }
    }
    pub fn mid(&self) -> f32 {
        if self.slides() { 0.5 * (self.wall - self.guard) } else { 0.0 }
    }
}

pub fn corpse_pin_frames(
    body_pose: PxTransform,
    point_px: Vec3,
    axis: Vec3,
    rail: CorpseRail,
    slid: f32,
) -> Option<(PxTransform, PxTransform)> {
    let mut bq = body_pose.q;
    if !finite3(body_pose.p) || !finite3(point_px) || !finite3(axis) || !(len3(axis) > 0.5) || !qnorm(&mut bq) {
        return None;
    }
    let anchor = PxTransform {
        q: qfrom_unit_x_to(axis),
        p: vadd(point_px, vmul(axis, rail.mid())),
    };
    let mut bf = PxTransform {
        q: qmul(qconj(bq), anchor.q),
        p: qrot(qconj(bq), vsub(vadd(point_px, vmul(axis, slid)), body_pose.p)),
    };
    (finite3(bf.p) && qnorm(&mut bf.q)).then_some((anchor, bf))
}

pub fn corpse_pin_gap(anchor: PxTransform, body_pose: PxTransform, body_frame: PxTransform, rail: CorpseRail) -> f32 {
    let off = vsub(vadd(body_pose.p, qrot(body_pose.q, body_frame.p)), anchor.p);
    let axis = qrot(anchor.q, Vec3::new(1.0, 0.0, 0.0));
    let along = dot3(off, axis);
    let past = (along.abs() - rail.half()).max(0.0);
    let side = vsub(off, vmul(axis, along));
    (past * past + dot3(side, side)).sqrt()
}

pub fn corpse_pin_slide(anchor: PxTransform, body_pose: PxTransform, body_frame: PxTransform, rail: CorpseRail) -> f32 {
    let off = vsub(vadd(body_pose.p, qrot(body_pose.q, body_frame.p)), anchor.p);
    dot3(off, qrot(anchor.q, Vec3::new(1.0, 0.0, 0.0))) + rail.mid()
}

pub fn corpse_rail_speed(along: f32, dt: f32) -> f32 {
    const GRIP: f32 = 2.2;
    const DRAG: f32 = 25.0;
    if !along.is_finite() || along.abs() < GRIP * dt {
        return 0.0;
    }
    along * (-DRAG * dt).exp()
}

pub fn corpse_rail_brake(along: f32, change: f32) -> f32 {
    if along * change >= 0.0 {
        return along;
    }
    if change.abs() >= along.abs() { 0.0 } else { along + change }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CorpseRecall {
    pub from: Vec3,
    pub to: Vec3,
    pub turn: Quat,
}

impl CorpseRecall {
    pub const MAX_SHIFT: f32 = 2.6;

    pub fn valid(&self) -> bool {
        let mut q = self.turn;
        finite3(self.from) && finite3(self.to) && qnorm(&mut q) && len3(vsub(self.to, self.from)) <= Self::MAX_SHIFT
    }

    pub fn apply(&self, t: PxTransform) -> PxTransform {
        PxTransform {
            q: qmul(self.turn, t.q),
            p: vadd(self.to, qrot(self.turn, vsub(t.p, self.from))),
        }
    }
}

pub fn corpse_upright(legs: Vec3, blade: Vec3, chest: Quat) -> Quat {
    let stand = qarc(
        norm3(legs, Vec3::new(0.0, 0.0, -1.0)),
        norm3(Vec3::new(-0.12 * blade.x, -0.12 * blade.y, -1.0), Vec3::new(0.0, 0.0, -1.0)),
    );
    let rest = qmul(chest, qconj(stand));
    let mut heading = Quat::new(0.0, 0.0, rest.z, rest.w);
    if rest.z * rest.z + rest.w * rest.w < 1e-4 || !qnorm(&mut heading) {
        return stand;
    }
    qmul(heading, stand)
}

#[inline]
pub fn bulk(b: PxBounds) -> f32 {
    (((b.hi[0] - b.lo[0]) * (b.hi[1] - b.lo[1]) * (b.hi[2] - b.lo[2])) / 0.012).clamp(0.0, 1.0)
}

#[inline]
pub fn trunk_score(b: PxBounds, middle: Vec3, bone: Vec3) -> f32 {
    len3(vsub(middle, bone)) + 0.45 * (1.0 - bulk(b))
}

#[derive(Clone, Copy, Debug)]
pub struct CorpseShape {
    pub centre: Vec3,
    pub up: Vec3,
    pub scale: f32,
}

impl Default for CorpseShape {
    fn default() -> Self {
        Self { centre: Vec3::ZERO, up: Vec3::new(0.0, 0.0, 1.0), scale: 1.0 }
    }
}

impl CorpseShape {
    pub fn of(middle: &[Vec3]) -> Self {
        let mut s = Self::default();
        if middle.is_empty() {
            return s;
        }
        let inv = 1.0 / middle.len() as f32;
        for &m in middle {
            s.centre = vadd(s.centre, vmul(m, inv));
        }
        let mut tip = s.centre;
        for &m in middle {
            if len3(vsub(m, s.centre)) > len3(vsub(tip, s.centre)) {
                tip = m;
            }
        }
        let mut feet = Vec3::ZERO;
        let mut n = 0.0f32;
        for &m in middle {
            if len3(vsub(m, tip)) < 0.45 {
                feet = vadd(feet, m);
                n += 1.0;
            }
        }
        if n <= 0.0 {
            return s;
        }
        let rise = vsub(s.centre, vmul(feet, 1.0 / n));
        let tall = len3(rise);
        if tall < 0.2 {
            return s;
        }
        s.up = vmul(rise, 1.0 / tall);
        s.scale = (tall / 0.80).clamp(0.85, 1.3);
        s
    }

    pub fn part(&self, lift: f32) -> Vec3 {
        vadd(self.centre, vmul(self.up, lift * self.scale))
    }

    pub fn lying(&self) -> bool {
        self.up.z < 0.6
    }
}

#[inline]
pub const fn human_corpse_part(lift: f32) -> u32 {
    if lift < 0.20 { 3 } else if lift < 0.50 { 9 } else if lift < 0.68 { 12 } else { 15 }
}

#[inline]
pub const fn human_limb(part: u32) -> bool {
    matches!(part, 4 | 5 | 7 | 8 | 13 | 14 | 16..=21)
}

pub fn corpse_part(boxes: &[PxBounds], middle: &[Vec3], shape: CorpseShape, lift: f32) -> usize {
    let wanted = shape.part(lift);
    let mut best = boxes.len();
    let mut least = 1e9f32;
    for i in 0..boxes.len().min(middle.len()) {
        let score = len3(vsub(middle[i], wanted)) + 0.20 * (1.0 - bulk(boxes[i]));
        if score < least {
            least = score;
            best = i;
        }
    }
    best
}

pub fn corpse_slide(middle: Vec3, nail: Vec3, axis: Vec3) -> Vec3 {
    const OFF: f32 = 0.04;
    let away = vsub(nail, middle);
    let along = vmul(axis, dot3(away, axis));
    let across = vsub(away, along);
    let a = len3(along);
    let c = len3(across);
    vadd(
        vmul(along, if a > OFF { (a - OFF) / a } else { 0.0 }),
        vmul(across, if c > OFF { (c - OFF) / c } else { 0.0 }),
    )
}

pub fn score_corpse_body(mass_kg: f32, b: PxBounds, body_pos: Vec3, point: Vec3, bone: Vec3, max_gap_m: f32) -> Option<f32> {
    if !mass_kg.is_finite() || mass_kg < 0.15 || !finite3(body_pos) {
        return None;
    }
    let out = |v: f32, lo: f32, hi: f32| if v < lo { lo - v } else if v > hi { v - hi } else { 0.0 };
    let gap = len3(Vec3::new(
        out(point.x, b.lo[0], b.hi[0]),
        out(point.y, b.lo[1], b.hi[1]),
        out(point.z, b.lo[2], b.hi[2]),
    ));
    let span = (b.hi[0] - b.lo[0]).max(b.hi[1] - b.lo[1]).max(b.hi[2] - b.lo[2]);
    if !gap.is_finite() || gap > max_gap_m || !(0.04..=1.75).contains(&span) {
        return None;
    }
    let middle = Vec3::new(0.5 * (b.lo[0] + b.hi[0]), 0.5 * (b.lo[1] + b.hi[1]), 0.5 * (b.lo[2] + b.hi[2]));
    let score = gap * 2.0 + trunk_score(b, middle, bone);
    score.is_finite().then_some(score)
}

// ------------------------------------------------------------------ BladeConstraint (5 modes)

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum ConstraintMode {
    #[default]
    Off = 0,
    FleshPin = 1,
    ImpactDrag = 2,
    WallStop = 3,
    FreeDrag = 4,
    Penetration = 5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum PenetrationEnd {
    #[default]
    Extracted = 0,
    Lateral = -1,
    Overrun = -2,
    Expired = -3,
    Rip = -4,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ConstraintPose {
    pub position: Vec3,
    pub rotation: Option<Quat>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PenetrationTelemetry {
    pub depth: f32,
    pub slip_speed: f32,
    pub tension: f32,
    pub active: bool,
    pub end: PenetrationEnd,
    pub twist: f32,
    pub pull: Vec3,
    /// In a body that `carry_penetration` follows: how far the hand wants the wound from where it is, and the turn it
    /// wants of the blade (its axis, long as the sine of the angle).
    pub strain: Vec3,
    pub lean: Vec3,
}

#[derive(Clone, Debug)]
pub struct BladeConstraint {
    mode: ConstraintMode,
    drag: f32,
    peak_drag: f32,
    release_drag: f32,
    drag_samples: u32,
    pen_depth: f32,
    pen_max_depth: f32,
    pen_stick_push: f32,
    pen_stick_pull: f32,
    pen_kinetic_drag: f32,
    pen_slip_speed: f32,
    pen_tension: f32,
    pen_twist: f32,
    pen_along: f32,
    pen_lateral: Option<Vec3>,
    pen_lateral_at: u64,
    rip_windows: i32,
    pen_relative: bool,
    pen_end: PenetrationEnd,
    pen_bone_shift: Vec3,
    pen_pull: Vec3,
    pen_hand: Vec3,
    /// A blade taken back: where its handle wants the wrist, then what that adds to the hand's own pose.
    pen_seat: Option<(Vec3, Quat)>,
    pen_seated: Option<(Vec3, Quat)>,
    /// The wound when the blade went in, and how the body turned since.
    pen_carry: Option<(Vec3, Quat)>,
    pen_loose: f32,
    /// The hand's turn and the blade's axis when the rail was laid.
    pen_from: Option<(Quat, Vec3)>,
    pen_strain: Vec3,
    pen_lean: Vec3,
    yielded_at: Option<u64>,
    withdrawal_at: Option<u64>,
    last_motion: u64,
    sampled_at: u64,
    anchor: Option<Vec3>,
    anchor_rot: Option<Quat>,
    axis: Vec3,
    started_at: u64,
    duration: u64,
    expires_at: u64,
    last_output: Option<Vec3>,
    last_rot_output: Option<Quat>,
    release_from: Option<Vec3>,
    release_from_rot: Option<Quat>,
    release_at: u64,
}

impl Default for BladeConstraint {
    fn default() -> Self {
        Self::new()
    }
}

impl BladeConstraint {
    pub const MAX_PULL_OFF: f32 = 0.85;
    pub const MAX_WALL_DEPTH: f32 = 0.45;
    pub const MAX_FLESH_FLEX_RAD: f32 = 3.5 * PI / 180.0;
    pub const MAX_PEN_FLEX_RAD: f32 = 3.0 * PI / 180.0;
    pub const MAX_PEN_LATERAL_BREAK: f32 = 0.34;
    pub const MAX_PEN_LATERAL_DEEP: f32 = 0.52;
    pub const MAX_PEN_DEPTH: f32 = 0.90;
    pub const RIP_LATERAL: f32 = 0.14;
    pub const RIP_SPEED: f32 = 2.4;
    pub const RIP_OUTRUN: f32 = 1.0;
    pub const RIP_MAX_SPEED: f32 = 7.5;
    pub const MAX_PEN_BONE_SHIFT: f32 = 6.0;
    /// How far a hand draws a dead body by a deep blade before the blade comes out instead (m), and slower than this it
    /// has not begun to (m/s).
    pub const LIFT: f32 = 0.05;
    pub const LIFT_SLIP: f32 = 0.08;
    /// A hand goes to the handle of a planted blade in this long.
    pub const SEAT_MS: u64 = 120;
    pub const RELEASE_BLEND_MS: u64 = 45;

    pub const fn new() -> Self {
        Self {
            mode: ConstraintMode::Off,
            drag: 0.0,
            peak_drag: 0.0,
            release_drag: 0.0,
            drag_samples: 0,
            pen_depth: 0.0,
            pen_max_depth: 0.52,
            pen_stick_push: 0.025,
            pen_stick_pull: 0.036,
            pen_kinetic_drag: 0.020,
            pen_slip_speed: 0.0,
            pen_tension: 0.0,
            pen_twist: 0.0,
            pen_along: 0.0,
            pen_lateral: None,
            pen_lateral_at: 0,
            rip_windows: 0,
            pen_relative: false,
            pen_end: PenetrationEnd::Extracted,
            pen_bone_shift: Vec3::ZERO,
            pen_pull: Vec3::ZERO,
            pen_hand: Vec3::ZERO,
            pen_seat: None,
            pen_seated: None,
            pen_carry: None,
            pen_loose: 0.0,
            pen_from: None,
            pen_strain: Vec3::ZERO,
            pen_lean: Vec3::ZERO,
            yielded_at: None,
            withdrawal_at: None,
            last_motion: 0,
            sampled_at: 0,
            anchor: None,
            anchor_rot: None,
            axis: Vec3::ZERO,
            started_at: 0,
            duration: 0,
            expires_at: 0,
            last_output: None,
            last_rot_output: None,
            release_from: None,
            release_from_rot: None,
            release_at: 0,
        }
    }

    pub fn current_mode(&self) -> ConstraintMode {
        self.mode
    }

    /// Slow motion stops the hands' physics, not a blade that is in something: it is held there, and comes out, in real
    /// time. The other modes answer that physics.
    pub fn runs_in_slow_motion(&self) -> bool {
        match self.mode {
            ConstraintMode::Penetration => true,
            ConstraintMode::Off => self.release_from.is_some(),
            _ => false,
        }
    }

    pub fn applied_drag_peak(&self) -> f32 {
        if self.drag_samples > 0 { self.peak_drag } else { -1.0 }
    }

    #[inline]
    pub fn drag_limit(reach_ratio: f32) -> f32 {
        let extension = ((reach_ratio - 0.90) / 0.09).clamp(0.0, 1.0);
        0.082 - 0.047 * extension
    }

    pub fn clear(&mut self, at_ms: u64, ease_drag: bool) {
        self.release_drag = 0.0;
        if ease_drag
            && self.mode == ConstraintMode::FreeDrag
            && at_ms < self.expires_at
            && at_ms >= self.sampled_at
            && at_ms - self.sampled_at < 60
        {
            self.release_drag = self.drag;
            self.release_at = at_ms;
        }
        if matches!(self.mode, ConstraintMode::FleshPin | ConstraintMode::Penetration) && self.last_output.is_some() {
            self.release_from = self.last_output;
            self.release_from_rot = self.last_rot_output;
            self.release_at = at_ms;
        } else {
            self.release_from = None;
            self.release_from_rot = None;
        }
        if self.mode == ConstraintMode::Penetration {
            self.pen_end = PenetrationEnd::Expired;
        }
        self.mode = ConstraintMode::Off;
        self.anchor = None;
        self.anchor_rot = None;
        self.expires_at = 0;
        self.pen_relative = false;
        self.pen_bone_shift = Vec3::ZERO;
        self.pen_slip_speed = 0.0;
        self.pen_tension = 0.0;
        self.forget_body();
    }

    fn forget_body(&mut self) {
        self.pen_seat = None;
        self.pen_seated = None;
        self.pen_carry = None;
        self.pen_loose = 0.0;
        self.pen_from = None;
        self.pen_strain = Vec3::ZERO;
        self.pen_lean = Vec3::ZERO;
    }

    /// The rail just laid is that of a blade already in place: the hand goes to its handle, where the wrist is at
    /// `wrist`, turned by `turn`, and keeps from then on the same gap to the tracked one.
    pub fn seat_penetration(&mut self, wrist: Vec3, turn: Quat) {
        let mut turn = turn;
        if self.mode == ConstraintMode::Penetration && self.anchor.is_none() && finite3(wrist) && qnorm(&mut turn) {
            self.pen_seat = Some((wrist, turn));
        }
    }

    /// The blade turns about its wound with the body: `entry` when it went in, `turn` of the body since. `loose`: how
    /// much further than usual the hand may be from the rail, as a heavy body comes after it (m).
    pub fn carry_penetration(&mut self, entry: Vec3, turn: Quat, loose: f32) {
        let mut turn = turn;
        if self.mode == ConstraintMode::Penetration && finite3(entry) && qnorm(&mut turn) {
            self.pen_carry = Some((entry, turn));
            self.pen_loose = loose.clamp(0.0, 0.20);
        }
    }

    /// The hand on the handle, from the tracked one.
    fn seated(&mut self, wrist: Vec3, turn: Option<Quat>) -> (Vec3, Option<Quat>) {
        if let Some((at, turned)) = self.pen_seat.take() {
            let by = turn.map_or(Quat::IDENTITY, |t| qmul(turned, qconj(t)));
            self.pen_seated = Some((vsub(at, wrist), by));
        }
        match self.pen_seated {
            Some((off, by)) if self.mode == ConstraintMode::Penetration => (vadd(wrist, off), turn.map(|t| qmul(by, t))),
            _ => (wrist, turn),
        }
    }

    fn unit_vec(v: Vec3) -> Option<Vec3> {
        if !finite3(v) {
            return None;
        }
        let n = len3(v);
        (n >= 1e-4).then(|| vmul(v, 1.0 / n))
    }

    fn shortest_arc(from: Vec3, to: Vec3) -> Option<Quat> {
        let d = dot3(from, to).clamp(-1.0, 1.0);
        if d > 0.99995 || d < -0.9999 {
            return None;
        }
        let c = cross3(from, to);
        let mut q = Quat::new(c.x, c.y, c.z, 1.0 + d);
        qnorm(&mut q).then_some(q)
    }

    fn twist_about(base: Quat, target: Quat, about: Vec3) -> f32 {
        let mut dq = qmul(target, qconj(base));
        if dq.w < 0.0 {
            dq = Quat::new(-dq.x, -dq.y, -dq.z, -dq.w);
        }
        2.0 * (dq.x * about.x + dq.y * about.y + dq.z * about.z).atan2(dq.w)
    }

    fn clamp_toward(base: Quat, target: Quat, gain: f32, max_rad: f32) -> Quat {
        let mut dq = qmul(target, qconj(base));
        if dq.w < 0.0 {
            dq = Quat::new(-dq.x, -dq.y, -dq.z, -dq.w);
        }
        let v = (dq.x * dq.x + dq.y * dq.y + dq.z * dq.z).sqrt();
        if v < 1e-6 {
            return base;
        }
        let angle = 2.0 * v.atan2(dq.w);
        let clamped = (angle * gain).min(max_rad);
        let s = (clamped * 0.5).sin() / v;
        let step = Quat::new(dq.x * s, dq.y * s, dq.z * s, (clamped * 0.5).cos());
        let mut out = qmul(step, base);
        if qnorm(&mut out) { out } else { base }
    }

    pub fn configure_penetration(
        &mut self,
        anchor_or_shift: Vec3,
        world_axis: Vec3,
        initial_depth: f32,
        hardness: f32,
        max_depth: f32,
        duration_seconds: f32,
        now_ms: u64,
        relative_shift: bool,
    ) -> bool {
        if !finite3(anchor_or_shift)
            || !initial_depth.is_finite()
            || !hardness.is_finite()
            || !max_depth.is_finite()
            || !duration_seconds.is_finite()
        {
            return false;
        }
        let Some(unit_axis) = Self::unit_vec(world_axis) else { return false };
        let duration_ms = (duration_seconds.clamp(0.06, 1.5) * 1000.0) as u64;
        let same_active = self.mode == ConstraintMode::Penetration && now_ms < self.expires_at && self.pen_relative == relative_shift;
        let h = hardness.clamp(0.35, 1.6);
        let max_d = max_depth.clamp(0.03, Self::MAX_PEN_DEPTH);
        if same_active {
            if let (Some(ar), Some(dq)) = (self.anchor_rot, Self::shortest_arc(self.axis, unit_axis)) {
                let mut rot = qmul(dq, ar);
                if qnorm(&mut rot) {
                    self.anchor_rot = Some(rot);
                }
            }
        }
        self.release_drag = 0.0;
        self.mode = ConstraintMode::Penetration;
        self.pen_relative = relative_shift;
        if relative_shift {
            self.pen_bone_shift = if same_active { clamp_len3(anchor_or_shift, Self::MAX_PEN_BONE_SHIFT) } else { Vec3::ZERO };
        } else {
            self.anchor = Some(anchor_or_shift);
            self.pen_bone_shift = Vec3::ZERO;
        }
        self.axis = unit_axis;
        self.pen_max_depth = max_d;
        self.pen_stick_push = 0.018 + 0.020 * h;
        self.pen_stick_pull = 0.026 + 0.030 * h;
        self.pen_kinetic_drag = 0.016 + 0.020 * h;
        if !same_active {
            if relative_shift {
                self.anchor = None;
            }
            self.anchor_rot = None;
            self.started_at = now_ms;
            self.sampled_at = now_ms;
            self.pen_depth = initial_depth.clamp(0.02, Self::MAX_PEN_DEPTH);
            self.pen_twist = 0.0;
            self.pen_pull = Vec3::ZERO;
            self.pen_lateral = None;
            self.rip_windows = 0;
            self.pen_end = PenetrationEnd::Extracted;
            self.pen_slip_speed = 0.0;
            self.pen_tension = 0.0;
            self.forget_body();
        }
        self.duration = duration_ms;
        self.expires_at = now_ms + duration_ms;
        self.release_from = None;
        self.release_from_rot = None;
        true
    }

    pub fn penetration_telemetry(&self, now_ms: u64) -> PenetrationTelemetry {
        if self.mode != ConstraintMode::Penetration || now_ms >= self.expires_at {
            return PenetrationTelemetry {
                depth: self.pen_depth,
                slip_speed: 0.0,
                tension: 0.0,
                active: false,
                end: if self.mode == ConstraintMode::Penetration { PenetrationEnd::Expired } else { self.pen_end },
                twist: self.pen_twist,
                pull: Vec3::ZERO,
                strain: Vec3::ZERO,
                lean: Vec3::ZERO,
            };
        }
        PenetrationTelemetry {
            depth: self.pen_depth,
            slip_speed: self.pen_slip_speed,
            tension: self.pen_tension,
            active: true,
            end: PenetrationEnd::Extracted,
            twist: self.pen_twist,
            pull: self.pen_pull,
            strain: self.pen_strain,
            lean: self.pen_lean,
        }
    }

    pub fn configure(
        &mut self,
        new_mode: ConstraintMode,
        explicit_point: Option<Vec3>,
        world_axis: Vec3,
        duration_seconds: f32,
        now_ms: u64,
    ) -> bool {
        if matches!(new_mode, ConstraintMode::Off | ConstraintMode::Penetration) {
            self.clear(now_ms, new_mode == ConstraintMode::Off);
            return true;
        }
        if explicit_point.is_some_and(|p| !finite3(p)) {
            return false;
        }
        let Some(unit_axis) = Self::unit_vec(world_axis) else { return false };
        let duration_ms = (duration_seconds.clamp(0.04, 1.0) * 1000.0) as u64;
        let same_active = self.mode == new_mode && now_ms < self.expires_at;

        self.release_drag = 0.0;
        self.mode = new_mode;
        self.axis = unit_axis;
        match new_mode {
            ConstraintMode::FreeDrag => {
                if !same_active {
                    self.anchor = explicit_point;
                    self.anchor_rot = None;
                    self.drag = 0.0;
                    self.sampled_at = now_ms;
                    self.started_at = now_ms;
                    self.last_motion = now_ms;
                    self.peak_drag = 0.0;
                    self.drag_samples = 0;
                    self.yielded_at = None;
                    self.withdrawal_at = None;
                }
            }
            ConstraintMode::WallStop => {
                let Some(pt) = explicit_point else { return false };
                self.anchor = Some(pt);
                self.anchor_rot = None;
                self.started_at = now_ms;
            }
            _ => {
                if !same_active {
                    self.anchor = explicit_point;
                    self.anchor_rot = None;
                    self.started_at = now_ms;
                    self.duration = duration_ms;
                } else if explicit_point.is_some() {
                    self.anchor = explicit_point;
                }
            }
        }
        if new_mode != ConstraintMode::ImpactDrag || !same_active {
            self.duration = duration_ms;
        }
        self.expires_at = now_ms + duration_ms;
        self.release_from = None;
        self.release_from_rot = None;
        true
    }

    pub fn apply_pose(
        &mut self,
        raw_wrist_world: Vec3,
        raw_rot_world: Option<Quat>,
        now_ms: u64,
        reach_ratio: f32,
    ) -> Option<ConstraintPose> {
        if !finite3(raw_wrist_world) {
            return None;
        }
        let unit_raw_rot = raw_rot_world.and_then(|mut q| qnorm(&mut q).then_some(q));

        if self.mode != ConstraintMode::Off && now_ms >= self.expires_at {
            self.clear(self.expires_at, false);
        }

        if self.mode == ConstraintMode::Off {
            if self.release_drag != 0.0 {
                let age = if now_ms >= self.release_at { now_ms - self.release_at } else { Self::RELEASE_BLEND_MS };
                if age < Self::RELEASE_BLEND_MS {
                    let remaining = 1.0 - age as f32 / Self::RELEASE_BLEND_MS as f32;
                    return Some(ConstraintPose {
                        position: vsub(raw_wrist_world, vmul(self.axis, self.release_drag * remaining)),
                        rotation: None,
                    });
                }
                self.release_drag = 0.0;
            }
            let Some(rf) = self.release_from else {
                self.last_output = None;
                self.last_rot_output = None;
                return None;
            };
            let elapsed = if now_ms >= self.release_at { now_ms - self.release_at } else { Self::RELEASE_BLEND_MS };
            if elapsed >= Self::RELEASE_BLEND_MS {
                self.release_from = None;
                self.release_from_rot = None;
                self.last_output = None;
                self.last_rot_output = None;
                return None;
            }
            let alpha = elapsed as f32 / Self::RELEASE_BLEND_MS as f32;
            let blended = vadd(rf, vmul(vsub(raw_wrist_world, rf), alpha));
            if len3(vsub(blended, raw_wrist_world)) > Self::MAX_PULL_OFF {
                self.release_from = None;
                self.release_from_rot = None;
                self.last_output = None;
                self.last_rot_output = None;
                return None;
            }
            let blended_rot = match (self.release_from_rot, unit_raw_rot) {
                (Some(a), Some(b)) => Some(qslerp(a, b, alpha)),
                _ => None,
            };
            self.last_output = Some(blended);
            self.last_rot_output = blended_rot;
            return Some(ConstraintPose { position: blended, rotation: blended_rot });
        }

        let (hand, hand_rot) = (raw_wrist_world, unit_raw_rot);
        let (raw_wrist_world, unit_raw_rot) = self.seated(hand, hand_rot);
        let anchor = match self.anchor {
            Some(a) => a,
            None => {
                let a = if self.mode == ConstraintMode::Penetration && self.pen_relative {
                    vsub(raw_wrist_world, vmul(self.axis, self.pen_depth))
                } else {
                    raw_wrist_world
                };
                self.anchor = Some(a);
                a
            }
        };
        let effective_anchor = if self.mode == ConstraintMode::Penetration && self.pen_relative {
            let from = self.pen_carry.map_or(anchor, |(entry, turn)| vadd(entry, qrot(turn, vsub(anchor, entry))));
            vadd(from, self.pen_bone_shift)
        } else {
            anchor
        };
        let delta = vsub(raw_wrist_world, effective_anchor);
        let separation = len3(delta);
        if self.mode != ConstraintMode::Penetration && separation > Self::MAX_PULL_OFF {
            self.clear(now_ms, false);
            return None;
        }

        let mut constrained;
        let mut constrained_rot = None;

        match self.mode {
            ConstraintMode::FreeDrag => {
                let dt = if now_ms >= self.sampled_at { (now_ms - self.sampled_at) as f32 } else { 0.0 };
                let step = dot3(delta, self.axis);
                if dt > 90.0 || separation > 0.32 {
                    self.clear(now_ms, false);
                    return None;
                }
                if step.abs() >= 0.0006 {
                    self.last_motion = now_ms;
                }
                if now_ms >= self.last_motion && now_ms - self.last_motion > 125 {
                    self.drag *= (-dt / 82.0).exp();
                }
                if step > 0.002 {
                    self.withdrawal_at = None;
                }
                let pulling = self.yielded_at.is_some() && step < -0.0006;
                let pull_gain = if pulling && self.withdrawal_at.is_none() { 0.97 } else { 0.82 };
                if self.drag * step < 0.0 {
                    let remaining = self.drag + step;
                    self.drag = remaining * if remaining * self.drag < 0.0 { pull_gain } else { 1.0 };
                } else {
                    let gain = if step < 0.0 { pull_gain } else if self.drag.abs() < 0.04 { 0.9 } else { 0.65 };
                    self.drag += step * gain;
                }
                let peak_limit = Self::drag_limit(reach_ratio);
                self.drag = self.drag.clamp(-0.062, peak_limit);
                if self.yielded_at.is_none() && self.drag >= 0.042f32.min(peak_limit * 0.9) {
                    self.yielded_at = Some(now_ms);
                }
                if let Some(ya) = self.yielded_at {
                    if now_ms >= ya && self.drag > 0.0 && step >= -0.0006 {
                        let elapsed = (now_ms - ya) as f32;
                        let f = ((elapsed - 60.0) / 70.0).clamp(0.0, 1.0);
                        let limit = peak_limit - (peak_limit - 0.022) * (f * f * (3.0 - 2.0 * f));
                        self.drag = self.drag.min(limit);
                    }
                }
                if pulling && self.withdrawal_at.is_none() && self.drag <= -0.032 {
                    self.withdrawal_at = Some(now_ms);
                }
                if let Some(wa) = self.withdrawal_at {
                    if now_ms >= wa && self.drag < 0.0 && step <= 0.0006 {
                        let f = (((now_ms - wa) as f32 - 25.0) / 70.0).clamp(0.0, 1.0);
                        self.drag = self.drag.max(-0.062 + 0.043 * f * f * (3.0 - 2.0 * f));
                    }
                }
                self.peak_drag = self.peak_drag.max(self.drag.abs());
                self.drag_samples += 1;
                constrained = vsub(raw_wrist_world, vmul(self.axis, self.drag));
                self.anchor = Some(raw_wrist_world);
                self.sampled_at = now_ms;
            }
            ConstraintMode::Penetration => {
                let dt_sec = (now_ms.saturating_sub(self.sampled_at) as f32 * 0.001).clamp(0.001, 0.06);
                self.sampled_at = now_ms;
                let raw_along = dot3(delta, self.axis);
                let perp = vsub(delta, vmul(self.axis, raw_along));
                let perp_len = len3(perp);
                let went = vsub(raw_wrist_world, anchor);
                let hand_perp = vsub(went, vmul(self.axis, dot3(went, self.axis)));
                match self.pen_lateral {
                    None => {
                        self.pen_lateral = Some(perp);
                        self.pen_hand = hand_perp;
                        self.pen_along = raw_along;
                        self.pen_lateral_at = now_ms;
                    }
                    Some(prev_lat) if now_ms.saturating_sub(self.pen_lateral_at) >= 30 => {
                        let span = (now_ms - self.pen_lateral_at) as f32 * 0.001;
                        let side = len3(vsub(perp, prev_lat)) / span;
                        let hand_side = len3(vsub(hand_perp, self.pen_hand)) / span;
                        let along = (raw_along - self.pen_along).abs() / span;
                        let fast = hand_side > Self::RIP_SPEED
                            && side > Self::RIP_OUTRUN
                            && dot3(vsub(hand_perp, self.pen_hand), perp) > 0.0;
                        let ripping = self.pen_depth >= 0.08
                            && perp_len > len3(prev_lat)
                            && fast
                            && side.max(hand_side) < Self::RIP_MAX_SPEED
                            && side.max(hand_side) > along * 1.3;
                        self.rip_windows = if ripping { self.rip_windows + 1 } else { 0 };
                        self.pen_lateral = Some(perp);
                        self.pen_hand = hand_perp;
                        self.pen_along = raw_along;
                        self.pen_lateral_at = now_ms;
                    }
                    _ => {}
                }
                if self.rip_windows >= 2 && perp_len > Self::RIP_LATERAL + self.pen_loose {
                    self.clear(now_ms, false);
                    self.pen_end = PenetrationEnd::Rip;
                    return None;
                }
                if perp_len > Self::MAX_PEN_LATERAL_DEEP.min(Self::MAX_PEN_LATERAL_BREAK + 0.30 * self.pen_depth.max(0.0)) + self.pen_loose {
                    let ripped = self.rip_windows > 0;
                    self.clear(now_ms, false);
                    self.pen_end = if ripped { PenetrationEnd::Rip } else { PenetrationEnd::Lateral };
                    return None;
                }
                let depth_factor = 1.0 + 0.45 * (self.pen_depth / 0.30).clamp(0.0, 1.0);
                let push_thresh = self.pen_stick_push * depth_factor;
                let mut pull_thresh = self.pen_stick_pull * depth_factor;
                if self.pen_carry.is_some() && self.pen_loose > 0.0 && self.pen_slip_speed > -Self::LIFT_SLIP {
                    pull_thresh += Self::LIFT * ((self.pen_depth - 0.08) / 0.20).clamp(0.0, 1.0);
                }
                let drag_offset = self.pen_kinetic_drag * depth_factor;
                let tension = raw_along - self.pen_depth;
                self.pen_tension = tension;
                let mut next_depth = self.pen_depth;
                let mut elastic_along = 0.0;
                if tension > push_thresh {
                    let goal = (raw_along - drag_offset).clamp(-0.025, self.pen_max_depth);
                    if goal > self.pen_depth {
                        let alpha = 1.0 - (-dt_sec / 0.048).exp();
                        next_depth = self.pen_depth + (goal - self.pen_depth) * alpha;
                    }
                } else if tension < -pull_thresh {
                    let goal = (raw_along + drag_offset).clamp(-0.025, self.pen_max_depth);
                    if goal < self.pen_depth {
                        let alpha = 1.0 - (-dt_sec / 0.040).exp();
                        next_depth = self.pen_depth + (goal - self.pen_depth) * alpha;
                    }
                } else {
                    elastic_along = (tension * 0.06).clamp(-0.0025, 0.0025);
                }
                if next_depth > self.pen_max_depth {
                    next_depth = self.pen_max_depth + (next_depth - self.pen_max_depth) * (-dt_sec / 0.045).exp();
                }
                let raw_slip = (next_depth - self.pen_depth) / dt_sec;
                self.pen_slip_speed = self.pen_slip_speed * 0.55 + raw_slip * 0.45;
                self.pen_depth = next_depth;
                if self.pen_depth <= -0.008 || (self.pen_depth < 0.024 && raw_along < -0.065) {
                    self.pen_depth = 0.0;
                    self.clear(now_ms, false);
                    self.pen_end = PenetrationEnd::Extracted;
                    return None;
                }
                self.pen_pull = vsub(vsub(raw_wrist_world, anchor), vmul(self.axis, self.pen_depth));
                if let Some((entry, _)) = self.pen_carry {
                    let (first, axis) = *self.pen_from.get_or_insert((unit_raw_rot.unwrap_or(Quat::IDENTITY), self.axis));
                    let turned = unit_raw_rot.map_or(Quat::IDENTITY, |now| qmul(now, qconj(first)));
                    let reach = vsub(vsub(entry, anchor), vmul(axis, self.pen_depth));
                    let wanted = vadd(raw_wrist_world, qrot(turned, reach));
                    self.pen_strain = vsub(wanted, vadd(entry, self.pen_bone_shift));
                    self.pen_lean = cross3(self.axis, qrot(turned, axis));
                }
                let slide_perp = clamp_len3(vmul(perp, 0.015), 0.003);
                constrained = vadd(vadd(effective_anchor, vmul(self.axis, self.pen_depth + elastic_along)), slide_perp);
                if let Some(ur) = unit_raw_rot {
                    let ar = *self.anchor_rot.get_or_insert(ur);
                    self.pen_twist = Self::twist_about(ar, ur, self.axis);
                    let mut rot = Self::clamp_toward(ar, ur, 0.06, Self::MAX_PEN_FLEX_RAD);
                    let roll = ((self.pen_twist.abs() - 0.436).max(0.0) * 0.35).min(0.31);
                    if roll > 0.0 {
                        let s = (roll.copysign(self.pen_twist) * 0.5).sin();
                        let twist_q = Quat::new(self.axis.x * s, self.axis.y * s, self.axis.z * s, (roll * 0.5).cos());
                        let mut out = qmul(twist_q, rot);
                        if qnorm(&mut out) {
                            rot = out;
                        }
                    }
                    constrained_rot = Some(rot);
                }
            }
            ConstraintMode::FleshPin => {
                let along = dot3(delta, self.axis);
                let perp = vsub(delta, vmul(self.axis, along));
                let slide_along = if along >= 0.0 { (along * 0.62).min(0.36) } else { (along * 0.48).max(-0.18) };
                let slide_perp = clamp_len3(vmul(perp, 0.02), 0.004);
                constrained = vadd(vadd(anchor, vmul(self.axis, slide_along)), slide_perp);
                if let Some(ur) = unit_raw_rot {
                    let ar = *self.anchor_rot.get_or_insert(ur);
                    constrained_rot = Some(Self::clamp_toward(ar, ur, 0.06, Self::MAX_FLESH_FLEX_RAD));
                }
            }
            ConstraintMode::ImpactDrag => {
                let elapsed = if now_ms >= self.started_at { now_ms - self.started_at } else { self.duration };
                let progress = if self.duration > 0 { (elapsed as f32 / self.duration as f32).clamp(0.0, 1.0) } else { 1.0 };
                let compliance = 0.18 + 0.82 * (progress * progress);
                constrained = vadd(anchor, vmul(delta, compliance));
            }
            ConstraintMode::WallStop => {
                let pen = dot3(delta, self.axis);
                if pen >= 0.0 {
                    self.last_output = Some(raw_wrist_world);
                    self.last_rot_output = None;
                    return None;
                }
                if -pen > Self::MAX_WALL_DEPTH {
                    self.clear(now_ms, false);
                    return None;
                }
                constrained = vsub(raw_wrist_world, vmul(self.axis, pen));
            }
            ConstraintMode::Off => unreachable!(),
        }

        let age = now_ms.saturating_sub(self.started_at);
        if self.mode == ConstraintMode::Penetration && self.pen_seated.is_some() && age < Self::SEAT_MS {
            let u = age as f32 / Self::SEAT_MS as f32;
            let u = u * u * (3.0 - 2.0 * u);
            constrained = vadd(hand, vmul(vsub(constrained, hand), u));
            constrained_rot = hand_rot.zip(constrained_rot).map(|(a, b)| qslerp(a, b, u));
        }
        if !finite3(constrained) || len3(vsub(constrained, hand)) > Self::MAX_PULL_OFF {
            let overrun = self.mode == ConstraintMode::Penetration;
            self.clear(now_ms, false);
            if overrun {
                self.pen_end = PenetrationEnd::Overrun;
            }
            return None;
        }
        self.last_output = Some(constrained);
        self.last_rot_output = constrained_rot;
        Some(ConstraintPose { position: constrained, rotation: constrained_rot })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blade_in_someone_is_held_and_let_go_in_slow_motion_too() {
        let (ahead, zero) = (Vec3::new(0.0, 1.0, 0.0), Vec3::ZERO);
        let mut c = BladeConstraint::new();
        assert!(!c.runs_in_slow_motion(), "nothing to hold");
        assert!(c.configure(ConstraintMode::FleshPin, Some(zero), ahead, 0.5, 1000));
        assert!(!c.runs_in_slow_motion(), "this one answers the hands' physics");
        c.clear(1010, false);
        let mut c = BladeConstraint::new();
        assert!(c.configure_penetration(zero, ahead, 0.20, 1.0, 0.50, 1.0, 1000, true));
        assert!(c.apply_pose(zero, None, 1011, 0.0).is_some());
        assert!(c.runs_in_slow_motion());
        // Slashed out of them: gone at once, then the hand is eased back.
        assert!(c.apply_pose(Vec3::new(0.60, 0.0, 0.0), None, 1022, 0.0).is_none());
        assert_eq!(c.current_mode(), ConstraintMode::Off);
        assert!(c.runs_in_slow_motion(), "the hand still has to come back");
        assert!(c.apply_pose(Vec3::new(0.60, 0.0, 0.0), None, 1100, 0.0).is_none());
        assert!(!c.runs_in_slow_motion());
    }

    /// A turn of `deg` degrees about z.
    fn about_z(deg: f32) -> Quat {
        let half = deg.to_radians() * 0.5;
        Quat::new(0.0, 0.0, half.sin(), half.cos())
    }
    fn near(a: Vec3, b: Vec3) -> bool {
        len3(vsub(a, b)) < 0.004
    }

    #[test]
    fn a_hand_that_takes_a_planted_blade_back_goes_to_its_handle() {
        let ahead = Vec3::new(0.0, 1.0, 0.0);
        let (raw, handle, turned) = (Vec3::new(0.15, -0.10, 0.05), Vec3::ZERO, about_z(40.0));
        let mut c = BladeConstraint::new();
        assert!(c.configure_penetration(Vec3::ZERO, ahead, 0.30, 1.0, 0.80, 1.0, 1000, true));
        c.seat_penetration(handle, turned);
        let first = c.apply_pose(raw, Some(Quat::IDENTITY), 1001, 0.0).expect("held");
        assert!(near(first.position, raw), "the hand does not jump: {:?}", first.position);
        let mut last = first;
        for t in 1..=30 {
            last = c.apply_pose(raw, Some(Quat::IDENTITY), 1001 + 10 * t, 0.0).expect("still held");
        }
        assert!(near(last.position, handle), "it is on the handle: {:?}", last.position);
        assert!(q_angle_rad(qmul(last.rotation.unwrap(), qconj(turned))) < 0.02, "and turned like it");
        assert!((c.penetration_telemetry(1301).depth - 0.30).abs() < 1e-3, "the blade did not move");
        // From there the rail is the one of any blade: a pull takes it out.
        for t in 1..=120 {
            let back = vsub(raw, vmul(ahead, 0.006 * t as f32));
            if c.apply_pose(back, Some(Quat::IDENTITY), 1301 + 8 * t, 0.0).is_none() {
                break;
            }
        }
        assert_eq!(c.penetration_telemetry(1301 + 961).end, PenetrationEnd::Extracted);
    }

    #[test]
    fn a_body_that_turns_takes_the_blade_round_its_wound() {
        let (ahead, entry) = (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.60, 0.0));
        let mut c = BladeConstraint::new();
        assert!(c.configure_penetration(Vec3::ZERO, ahead, 0.20, 1.0, 0.80, 1.0, 1000, true));
        c.carry_penetration(entry, Quat::IDENTITY, 0.12);
        assert!(c.apply_pose(Vec3::ZERO, Some(Quat::IDENTITY), 1001, 0.0).is_some());
        let turn = about_z(20.0);
        assert!(c.configure_penetration(Vec3::ZERO, qrot(turn, ahead), 0.20, 1.0, 0.80, 1.0, 1010, true));
        c.carry_penetration(entry, turn, 0.12);
        let out = c.apply_pose(Vec3::ZERO, Some(Quat::IDENTITY), 1011, 0.0).expect("held");
        assert!(near(out.position, vadd(entry, qrot(turn, Vec3::new(0.0, -0.60, 0.0)))), "{:?}", out.position);
    }

    #[test]
    fn the_strain_is_how_far_the_hand_wants_the_wound() {
        let (ahead, entry) = (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.60, 0.0));
        let at = |wrist: Vec3, turn: Quat| {
            let mut c = BladeConstraint::new();
            assert!(c.configure_penetration(Vec3::ZERO, ahead, 0.20, 1.0, 0.80, 1.0, 1000, true));
            c.carry_penetration(entry, Quat::IDENTITY, 0.12);
            assert!(c.apply_pose(Vec3::ZERO, Some(Quat::IDENTITY), 1001, 0.0).is_some());
            assert!(c.apply_pose(wrist, Some(turn), 1010, 0.0).is_some());
            c.penetration_telemetry(1011)
        };
        let still = at(Vec3::ZERO, Quat::IDENTITY);
        assert!(len3(still.strain) < 1e-4 && len3(still.lean) < 1e-4);
        assert!(near(at(Vec3::new(0.0, 0.0, 0.10), Quat::IDENTITY).strain, Vec3::new(0.0, 0.0, 0.10)), "lifted");
        // The wound is 0.60 m from the wrist: the blade is a lever.
        let turned = at(Vec3::ZERO, about_z(10.0));
        assert!((turned.strain.x + 0.60 * 10f32.to_radians().sin()).abs() < 0.004, "{:?}", turned.strain);
        assert!((turned.lean.z - 10f32.to_radians().sin()).abs() < 1e-3, "{:?}", turned.lean);
    }

    #[test]
    fn a_deep_blade_lifts_a_dead_body_before_it_slides_out() {
        let ahead = Vec3::new(0.0, 1.0, 0.0);
        let pulled = |dead: bool, depth: f32, back: f32| {
            let mut c = BladeConstraint::new();
            assert!(c.configure_penetration(Vec3::ZERO, ahead, depth, 1.0, 0.80, 1.0, 1000, true));
            if dead {
                c.carry_penetration(Vec3::new(0.0, 0.60, 0.0), Quat::IDENTITY, 0.12);
            }
            for t in 0..=60 {
                c.apply_pose(vmul(ahead, -back * t as f32 / 60.0), None, 1001 + 12 * t, 0.0).expect("in them");
            }
            c.penetration_telemetry(1001 + 721)
        };
        let deep = pulled(true, 0.35, 0.10);
        assert!((deep.depth - 0.35).abs() < 1e-3 && (deep.strain.y + 0.10).abs() < 0.004, "{deep:?}");
        assert!(pulled(true, 0.35, 0.25).depth < 0.20, "then it comes, and not by halves");
        let shallow = |dead| pulled(dead, 0.08, 0.10).depth;
        assert!((shallow(true) - shallow(false)).abs() < 1e-4, "a shallow one holds nothing more");
        assert!(pulled(false, 0.35, 0.10).depth < 0.34, "someone alive is not lifted");
    }

    #[test]
    fn a_heavy_body_may_lag_behind_the_blade_without_leaving_it() {
        let ahead = Vec3::new(0.0, 1.0, 0.0);
        let held = |loose: f32| {
            let mut c = BladeConstraint::new();
            assert!(c.configure_penetration(Vec3::ZERO, ahead, 0.20, 1.0, 0.80, 1.0, 1000, true));
            c.carry_penetration(Vec3::new(0.0, 0.60, 0.0), Quat::IDENTITY, loose);
            (0..=50).all(|t| c.apply_pose(Vec3::new(0.0, 0.0, 0.01 * t as f32), None, 1001 + 12 * t, 0.0).is_some())
        };
        assert!(!held(0.0) && held(0.12));
    }

    #[test]
    fn compound_hulls_match_exact_blade_protocol_extents() {
        let ml = build_mantis_compound_spec(0, 1.0);
        let mr = build_mantis_compound_spec(1, 1.0);
        assert!(ml.valid && mr.valid);
        assert!((ml.boxes[0].center.x - (-0.1840)).abs() < 1e-6);
        assert!((ml.boxes[5].center.x + ml.boxes[5].half[0] - 0.408).abs() < 1e-5);
        assert!((mr.boxes[5].center.x - mr.boxes[5].half[0] - (-0.408)).abs() < 1e-5);

        let kl = build_katana_compound_spec(0, 0.82);
        assert!(kl.valid && kl.katana);
        assert!((kl.boxes[0].half[1] - 0.017).abs() < 1e-6);
        assert!((kl.boxes[5].half[1] - 0.010).abs() < 1e-6);
    }

    #[test]
    fn wall_body_push_and_block_normals_respect_deadzones_and_floors() {
        let wall_n = Vec3::new(0.0, -1.0, 0.0);
        // Under 28 mm deadzone -> no push, but > 4 mm -> block normal active
        let p = BladeMotor::compute_wall_body_push(true, false, Vec3::ZERO, Vec3::new(0.0, 0.015, 0.0), wall_n);
        assert_eq!(len3(p), 0.0);
        let bn = BladeMotor::compute_wall_block_normal(true, false, Vec3::ZERO, Vec3::new(0.0, 0.015, 0.0), wall_n);
        assert!((bn.y - (-1.0)).abs() < 1e-5);
        // Floor normal (nh < 0.35) -> neither push nor block
        let floor_n = Vec3::new(0.0, 0.0, 1.0);
        assert_eq!(len3(BladeMotor::compute_wall_body_push(true, false, Vec3::ZERO, Vec3::new(0.0, 0.0, -0.2), floor_n)), 0.0);
        // Past 28 mm -> linear push clamped to 1.50 m/s
        let p2 = BladeMotor::compute_wall_body_push(true, false, Vec3::ZERO, Vec3::new(0.0, 0.128, 0.0), wall_n);
        assert!((p2.y - (-0.42)).abs() < 1e-4);
    }

    #[test]
    fn census_allocates_disjoint_bits_and_excludes_ragdolls_and_player() {
        let mut c = BladeCensus::new();
        // World static on bit 0
        c.record_shape([1, 0, 0, 0], true, false, false, false, false, 0.0, 0.0, false);
        // Player kinematic capsule on bit 2
        c.record_shape([4, 0, 0, 0], false, true, false, true, true, 0.35, 0.85, false);
        // Ragdoll-only group on bit 10
        c.record_shape([1024, 0, 0, 0], false, false, false, false, false, 0.0, 0.0, true);
        // Foreign PhysHands on bit 61
        c.note_foreign_shape([0, 1 << 29, 0, 0]);
        let r = c.build_filter(0, 0);
        assert!(r.ok);
        assert_eq!(r.group_bit_l, 32);
        assert_eq!(r.group_bit_r, 33);
        assert_eq!(r.world_mask & 1, 1);
        assert_eq!(r.world_mask & 4, 0);
        assert_eq!(r.world_mask & 1024, 0);
    }

    #[test]
    fn blade_constraint_wall_stop_and_free_drag_match_cpp() {
        let mut c = BladeConstraint::new();
        let n = Vec3::new(0.0, -1.0, 0.0);
        assert!(c.configure(ConstraintMode::WallStop, Some(Vec3::new(0.0, 1.0, 0.0)), n, 0.2, 1000));
        // Behind wall (y = 1.15 -> pen = -0.15) -> clamped onto y = 1.0
        let out = c.apply_pose(Vec3::new(0.25, 1.15, 0.5), None, 1010, 0.5).unwrap();
        assert!((out.position.x - 0.25).abs() < 1e-5);
        assert!((out.position.y - 1.0).abs() < 1e-5);
        // Pulling out (y = 0.90 -> pen = +0.10) -> free
        assert!(c.apply_pose(Vec3::new(0.25, 0.90, 0.5), None, 1020, 0.5).is_none());

        // FreeDrag reach limit tapers at full arm extension
        assert!((BladeConstraint::drag_limit(0.5) - 0.082).abs() < 1e-6);
        assert!((BladeConstraint::drag_limit(1.0) - 0.035).abs() < 1e-6);
    }

    #[test]
    fn corpse_pin_rail_and_human_parts_match_cpp() {
        assert_eq!(human_corpse_part(0.10), 3);
        assert_eq!(human_corpse_part(0.35), 9);
        assert_eq!(human_corpse_part(0.60), 12);
        assert_eq!(human_corpse_part(0.75), 15);
        let rail = CorpseRail::new(0.10, 0.30);
        assert!(rail.slides());
        assert!((rail.half() - 0.20).abs() < 1e-6);
        assert!((rail.mid() - 0.10).abs() < 1e-6);
        let body = PxTransform { q: Quat::IDENTITY, p: Vec3::new(0.0, 2.0, 1.0) };
        let (anchor, bf) = corpse_pin_frames(body, Vec3::new(0.0, 2.0, 1.0), Vec3::new(0.0, 1.0, 0.0), rail, 0.0).unwrap();
        assert!(corpse_pin_gap(anchor, body, bf, rail) < 1e-5);
        assert!(corpse_pin_slide(anchor, body, bf, rail).abs() < 1e-5);
    }
}
