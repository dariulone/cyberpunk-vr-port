//! Blade Protocol VR 1-to-1 native Mantis Blade animation playback & dynamic articulation.
//!
//! Direct port of Inturio's `native/mantis/playback.hpp`, `native/mantis/articulation.hpp`,
//! `ForearmBladeRig` (`native/mantis/physx_blade_math.hpp`), and `commitPose` / `hybridMotion`
//! (`native/mantis/plugin.cpp`).
use super::mantis_tracks::{Pose, BONE_COUNT, EQUIP, PARENT, UNEQUIP};
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const ARM_JOINT_COUNT: usize = BONE_COUNT / 2;
pub const SUSPENSION_PANELS: [usize; 7] = [2, 3, 4, 6, 7, 8, 9];
pub const WRIST_SOCKET: usize = 10;
pub const BLADE_PIVOT: usize = 11;
pub const EDGE_BASE: usize = 15;
pub const EDGE_CARRIER: usize = 18;
pub const EDGE_RAIL: usize = 19;
pub const EDGE_TIP: usize = 20;
pub const BLADE_PISTON: usize = 21;
pub const CASING_HINGE: usize = 22;

pub const OPENING_RAIL_STROKE: f32 = 0.455;
pub const OPENING_CARRIER_STROKE: f32 = OPENING_RAIL_STROKE * 0.35;
pub const CLOSING_RAIL_STROKE: f32 = 0.483;
pub const CLOSING_CARRIER_STROKE: f32 = 0.098;

/// Orientation of each suspension root in the anatomical frame of the CyberpunkVRPort profile.
pub const STOCK_MOUNT: [[f32; 4]; 2] = [
    [-0.241117011, -0.288679028, 0.69135071, 0.616896427],
    [0.616898474, -0.691354974, -0.288672374, 0.241107514],
];

/// `blade03_JNT` orientations in the forearm `mount_frame`.
pub const BLADE3_MOUNT_ROT: [[f32; 4]; 2] = [
    [0.0816022771, 0.0867413841, -0.68721317, -0.71662756],
    [-0.71662905, 0.687214357, 0.0867321154, -0.0815890509],
];

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Bone {
    pub position: [f32; 4],
    pub rotation: [f32; 4],
    pub scale: [f32; 4],
}
const _: () = assert!(core::mem::size_of::<Bone>() == 48);

#[derive(Clone, Copy, Debug, Default)]
pub struct Articulation {
    pub pitch: f32,
    pub yaw: f32,
    pub travel: f32,
}

impl Articulation {
    #[inline]
    pub fn active(&self) -> bool {
        self.pitch != 0.0 || self.yaw != 0.0 || self.travel != 0.0
    }

    #[inline]
    pub fn turn(&self) -> [f32; 4] {
        let y = 0.5 * self.pitch;
        let z = 0.5 * self.yaw;
        multiply(&[0.0, y.sin(), 0.0, y.cos()], &[0.0, 0.0, z.sin(), z.cos()])
    }

    /// Same rigid transform as `playback.hpp` (`articulate`). Set `undo = true` before fitting a mount.
    pub fn transform(&self, side: usize, scale: f32, p: &mut [f32; 3], q: &mut [f32; 4], undo: bool) {
        if !self.active() {
            return;
        }
        let sign = if side == 0 { 1.0f32 } else { -1.0 };
        let pivot = [-0.179931 * (scale * sign), 0.0, -0.041395 * (scale * sign)];
        let retracted = [pivot[0] + self.travel * scale * sign, pivot[1], pivot[2]];
        let d = self.turn();
        let next = multiply(q, &if undo { inverse(&d) } else { d });
        let a = rotate(q, if undo { &retracted } else { &pivot });
        let b = rotate(&next, if undo { &pivot } else { &retracted });
        for k in 0..3 {
            p[k] = p[k] + a[k] - b[k];
        }
        *q = next;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Blade {
    pub extension: f32,
    pub closing_clip: bool,
    pub motion: Articulation,
}

impl Default for Blade {
    fn default() -> Self {
        Self {
            extension: 1.0,
            closing_clip: false,
            motion: Articulation::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum MotionMode {
    Off = 0,
    Free = 1,
    Hold = 2,
    Contact = 3,
}

impl MotionMode {
    #[inline]
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Free),
            2 => Some(Self::Hold),
            3 => Some(Self::Contact),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ArmSample {
    /// Shoulder to raw wrist, body/model space.
    pub displacement: [f32; 3],
    pub mount: [f32; 4],
    pub reach: f32,
    pub bend: f32,
    pub scale: f32,
    pub stamp: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ForearmBladeRig {
    pub shoulder_model: [f32; 3],
    pub forearm_model: [f32; 3],
    pub elbow_pole_model: [f32; 3],
    pub upper_arm_len: f32,
    pub fore_arm_len: f32,
    pub has_shoulder: bool,
    pub dorsal_in_hand: [f32; 3],
    pub mount_bias: [f32; 4],
    pub wrist_offset_in_mount: [f32; 3],
    pub deploy_scale: f32,
    pub calibrated: bool,
}

impl Default for ForearmBladeRig {
    fn default() -> Self {
        Self {
            shoulder_model: [0.0; 3],
            forearm_model: [0.0; 3],
            elbow_pole_model: [0.0, -1.0, 0.0],
            upper_arm_len: 0.28,
            fore_arm_len: 0.26,
            has_shoulder: false,
            dorsal_in_hand: [0.0, 0.0, 1.0],
            mount_bias: [0.0, 0.0, 0.0, 1.0],
            wrist_offset_in_mount: [0.0; 3],
            deploy_scale: 1.0,
            calibrated: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BladeSpring {
    pub prior: ArmSample,
    pub pose: Articulation,
    pub lag: Articulation,
    pub last: u64,
    pub contact_until: u64,
    pub armed: bool,
}

impl BladeSpring {
    pub const EXTENSION_LIMIT: f32 = -0.105;

    #[inline]
    fn ramp(x: f32) -> f32 {
        ease(x)
    }

    #[inline]
    fn mix(from: Articulation, to: Articulation, t: f32) -> Articulation {
        Articulation {
            pitch: lerp(from.pitch, to.pitch, t),
            yaw: lerp(from.yaw, to.yaw, t),
            travel: lerp(from.travel, to.travel, t),
        }
    }

    /// One update per pose command (`articulation.hpp:66-124`).
    /// Returns `true` when the armed extension-lock click fires.
    pub fn step(
        &mut self,
        _side: usize,
        mode: MotionMode,
        s: &ArmSample,
        amount: f32,
        response: f32,
        now: u64,
    ) -> bool {
        if mode == MotionMode::Off || amount <= 0.0 {
            *self = Self::default();
            return false;
        }
        if now < self.last || (self.last != 0 && now - self.last > 120) {
            *self = Self::default();
        }
        let dt = if self.last != 0 {
            ((now - self.last) as f32 * 0.001).min(0.05)
        } else {
            0.0
        };
        self.last = now;
        if mode == MotionMode::Hold {
            self.prior = ArmSample::default();
            self.lag = self.pose;
            self.armed = false;
            return false;
        }
        if s.stamp == 0 || (now >= s.stamp && now - s.stamp > 120) {
            *self = Self::default();
            return false;
        }
        if mode == MotionMode::Contact {
            self.contact_until = now.saturating_add(100);
        }
        let pressed = now < self.contact_until;
        let mut v = [0.0f32; 3];
        if self.prior.stamp != 0 && s.stamp > self.prior.stamp && s.stamp - self.prior.stamp <= 60 {
            let d = sub3(&s.displacement, &self.prior.displacement);
            if len3(&d) < 0.20 {
                let inv_dt = 1000.0 / (s.stamp - self.prior.stamp) as f32;
                let scaled = [d[0] * inv_dt, d[1] * inv_dt, d[2] * inv_dt];
                v = rotate(&inverse(&s.mount), &scaled);
            }
        }
        self.prior = *s;

        let reach = Self::ramp((s.reach - 0.60) / 0.30);
        let push = Self::ramp((v[1] - 0.42) / 1.60);
        let cut = Self::ramp((v[0].hypot(v[2]) - 0.65) / 2.30);
        let open = reach.max(push).max(cut * 0.65);
        let bend = s.bend.clamp(-0.55, 0.55);
        let fold = 1.0 - open;

        let arm = rotate(&inverse(&s.mount), &s.displacement);
        let align = if arm[1] > 0.08 {
            (arm[2].atan2(arm[1]) - 0.055).clamp(0.0, -Self::EXTENSION_LIMIT)
        } else {
            0.0
        };
        let extended = Self::ramp((s.reach - 0.72) / 0.18);
        let angle = lerp(0.142 * fold - 0.055 * bend, -align, extended) - 0.018 * push;
        let mut target = Articulation {
            pitch: angle.clamp(Self::EXTENSION_LIMIT, 0.155) * amount,
            yaw: 0.0,
            travel: 0.054 * fold * amount,
        };
        if pressed {
            target = Articulation {
                pitch: self.pose.pitch,
                yaw: self.pose.yaw,
                travel: self.pose.travel.max(0.034 * amount),
            };
            self.lag.pitch = self.pose.pitch;
            self.lag.yaw = self.pose.yaw;
            self.armed = false;
        }
        let rate = (13.0 + 27.0 * response) * if open > 0.85 || pressed { 1.20 } else { 0.78 };
        let alpha = 1.0 - (-dt * rate).exp();
        self.lag = Self::mix(self.lag, target, alpha);
        let next = Self::mix(self.pose, self.lag, alpha);

        let distance = s.scale
            * (0.59 * ((next.pitch - self.pose.pitch).abs() + (next.yaw - self.pose.yaw).abs())
                + (next.travel - self.pose.travel).abs());
        let clamp_t = if distance > 0.0 {
            (0.88 * dt / distance).min(1.0)
        } else {
            1.0
        };
        self.pose = Self::mix(self.pose, next, clamp_t);
        if !pressed && self.pose.travel > 0.022 * amount && s.reach < 0.77 {
            self.armed = true;
        }
        if self.armed && !pressed && self.pose.travel < 0.009 * amount && s.reach > 0.89 {
            self.armed = false;
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Exact `playback.hpp` + `physx_blade_math.hpp` pure math helpers
// ---------------------------------------------------------------------------

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn ease(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[inline]
fn finite3(v: &[f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn finite_q(q: &[f32; 4]) -> bool {
    q[0].is_finite() && q[1].is_finite() && q[2].is_finite() && q[3].is_finite()
}

#[inline]
fn sub3(a: &[f32; 3], b: &[f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn dot3(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: &[f32; 3], b: &[f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn len3(v: &[f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

#[inline]
fn norm3(v: &[f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let n = len3(v);
    if n > 1e-6 {
        [v[0] / n, v[1] / n, v[2] / n]
    } else {
        fallback
    }
}

#[inline]
fn magnitude(v: &[f32; 3]) -> f32 {
    v[0].hypot(v[1]).hypot(v[2])
}

#[inline]
fn normalize(q: &mut [f32; 4]) {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 1e-12 {
        let inv = 1.0 / n;
        for v in q.iter_mut() {
            *v *= inv;
        }
    } else {
        *q = [0.0, 0.0, 0.0, 1.0];
    }
}

#[inline]
fn qnorm_checked(q: &mut [f32; 4]) -> bool {
    if !finite_q(q) {
        return false;
    }
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n < 1e-6 {
        return false;
    }
    let inv = 1.0 / n;
    for v in q.iter_mut() {
        *v *= inv;
    }
    true
}

#[inline]
fn qclamp_angle(mut dq: [f32; 4], max_rad: f32) -> [f32; 4] {
    if dq[3] < 0.0 {
        dq = [-dq[0], -dq[1], -dq[2], -dq[3]];
    }
    let v = (dq[0] * dq[0] + dq[1] * dq[1] + dq[2] * dq[2]).sqrt();
    let angle = 2.0 * v.atan2(dq[3]);
    if angle <= max_rad || v < 1e-6 {
        return dq;
    }
    let s = (max_rad * 0.5).sin() / v;
    [dq[0] * s, dq[1] * s, dq[2] * s, (max_rad * 0.5).cos()]
}

#[inline]
pub fn multiply(a: &[f32; 4], b: &[f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

#[inline]
pub fn inverse(q: &[f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

#[inline]
pub fn rotate(q: &[f32; 4], point: &[f32; 3]) -> [f32; 3] {
    let vector = [point[0], point[1], point[2], 0.0];
    let result = multiply(&multiply(q, &vector), &inverse(q));
    [result[0], result[1], result[2]]
}

#[inline]
fn blend(a: &Pose, b: &Pose, weight: f32) -> Pose {
    let mut out = Pose::IDENTITY;
    let dot = a.rotation[0] * b.rotation[0]
        + a.rotation[1] * b.rotation[1]
        + a.rotation[2] * b.rotation[2]
        + a.rotation[3] * b.rotation[3];
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    for i in 0..3 {
        out.position[i] = lerp(a.position[i], b.position[i], weight);
    }
    for i in 0..4 {
        out.rotation[i] = lerp(a.rotation[i], sign * b.rotation[i], weight);
    }
    normalize(&mut out.rotation);
    out
}

#[inline]
fn open_pose(bone: usize) -> Pose {
    EQUIP[EQUIP.len() - 1][bone]
}

#[inline]
fn sample<const COUNT: usize>(clip: &[[Pose; BONE_COUNT]; COUNT], bone: usize, phase: f32) -> Pose {
    let key = phase.clamp(0.0, 1.0) * (COUNT - 1) as f32;
    let first = (key as usize).min(COUNT - 2);
    blend(&clip[first][bone], &clip[first + 1][bone], key - first as f32)
}

#[inline]
fn local_pose(bone: &Bone) -> Pose {
    let mut pose = Pose {
        position: [bone.position[0], bone.position[1], bone.position[2]],
        rotation: bone.rotation,
    };
    normalize(&mut pose.rotation);
    pose
}

#[inline]
fn write_pose(bone: &mut Bone, pose: &Pose) {
    bone.position[0] = pose.position[0];
    bone.position[1] = pose.position[1];
    bone.position[2] = pose.position[2];
    bone.rotation = pose.rotation;
}

#[inline]
fn compose(parent: &Pose, child: &Pose) -> Pose {
    let mut model = *child;
    let offset = rotate(&parent.rotation, &child.position);
    for axis in 0..3 {
        model.position[axis] = parent.position[axis] + offset[axis];
    }
    model.rotation = multiply(&parent.rotation, &child.rotation);
    normalize(&mut model.rotation);
    model
}

#[inline]
fn relative_to(parent: &Pose, model: &Pose) -> Pose {
    let mut local = *model;
    let orientation = inverse(&parent.rotation);
    for axis in 0..3 {
        local.position[axis] -= parent.position[axis];
    }
    local.position = rotate(&orientation, &local.position);
    local.rotation = multiply(&orientation, &model.rotation);
    normalize(&mut local.rotation);
    local
}

#[inline]
fn clip_pose(index: usize, blade: Blade) -> Pose {
    let stowed = UNEQUIP[UNEQUIP.len() - 1][index];
    if blade.extension == 0.0 {
        return stowed;
    }
    if blade.closing_clip {
        let key = sample(&UNEQUIP, index, 1.0 - blade.extension);
        return blend(&open_pose(index), &key, ease((1.0 - blade.extension) / 0.15));
    }
    let key = sample(&EQUIP, index, blade.extension);
    blend(&stowed, &key, ease(blade.extension / 0.20))
}

type ArmPose = [Pose; ARM_JOINT_COUNT];

#[inline]
fn wrist_support(joint: usize) -> bool {
    joint == 0 || joint == 1 || joint == 5 || joint == WRIST_SOCKET
}

#[inline]
fn retarget(
    stock: &Pose,
    opened: &Pose,
    key: &Pose,
    parent_frame: &[f32; 4],
    joint_frame: &[f32; 4],
    scale: f32,
) -> Pose {
    let mut target = *stock;
    let offset = [
        key.position[0] - opened.position[0],
        key.position[1] - opened.position[1],
        key.position[2] - opened.position[2],
    ];
    let displacement = rotate(parent_frame, &offset);
    for k in 0..3 {
        target.position[k] += displacement[k] * scale;
    }
    target.rotation = multiply(&multiply(parent_frame, &key.rotation), &inverse(joint_frame));
    normalize(&mut target.rotation);
    target
}

#[inline]
fn align_edge(base: &mut Pose, fitted_axis: &[f32; 3], folded_axis: &[f32; 3], weight: f32) {
    let a = magnitude(fitted_axis);
    let b = magnitude(folded_axis);
    if a < 1e-5 || b < 1e-5 {
        return;
    }
    let ab = a * b;
    let mut turn = Pose::new(
        [0.0; 3],
        [
            (fitted_axis[1] * folded_axis[2] - fitted_axis[2] * folded_axis[1]) / ab,
            (fitted_axis[2] * folded_axis[0] - fitted_axis[0] * folded_axis[2]) / ab,
            (fitted_axis[0] * folded_axis[1] - fitted_axis[1] * folded_axis[0]) / ab,
            1.0 + (fitted_axis[0] * folded_axis[0]
                + fitted_axis[1] * folded_axis[1]
                + fitted_axis[2] * folded_axis[2])
                / ab,
        ],
    );
    if turn.rotation[3] < 1e-5 {
        return;
    }
    normalize(&mut turn.rotation);
    let rotation = blend(&Pose::IDENTITY, &turn, weight);
    base.rotation = multiply(&base.rotation, &rotation.rotation);
    normalize(&mut base.rotation);
}

#[inline]
fn slide_edge(motion: &mut ArmPose, stock: &ArmPose, blade: Blade) {
    let axis = stock[EDGE_TIP].position;
    let start = if blade.closing_clip { 0.18 } else { 0.24 };
    let finish = if blade.closing_clip { 0.84 } else { 0.90 };
    let remaining = 1.0 - ease((blade.extension - start) / (finish - start));
    for joint in [EDGE_CARRIER, EDGE_RAIL, EDGE_TIP] {
        motion[joint] = stock[joint];
        let stroke = if blade.closing_clip {
            if joint == EDGE_CARRIER { CLOSING_CARRIER_STROKE } else { CLOSING_RAIL_STROKE }
        } else if joint == EDGE_CARRIER {
            OPENING_CARRIER_STROKE
        } else {
            OPENING_RAIL_STROKE
        };
        let travel = stroke * remaining;
        for k in 0..3 {
            motion[joint].position[k] -= axis[k] * travel;
        }
    }
}

#[inline]
fn model_poses(local: &ArmPose, first: usize) -> ArmPose {
    let mut model = [Pose::IDENTITY; ARM_JOINT_COUNT];
    model[0] = Pose::IDENTITY;
    for joint in 1..ARM_JOINT_COUNT {
        let parent = (PARENT[first + joint] as usize) - first;
        model[joint] = compose(&model[parent], &local[joint]);
    }
    model
}

fn animate_mechanism(stock: &ArmPose, stock_model: &ArmPose, blade: Blade, scale: f32) -> ArmPose {
    let mut motion = [Pose::IDENTITY; ARM_JOINT_COUNT];
    let mut bases = [[0.0f32, 0.0, 0.0, 1.0]; ARM_JOINT_COUNT];
    for joint in 1..ARM_JOINT_COUNT {
        let parent = PARENT[joint] as usize;
        let opened = open_pose(joint);
        bases[joint] = multiply(&inverse(&stock[joint].rotation), &multiply(&bases[parent], &opened.rotation));
        motion[joint] = retarget(
            &stock[joint],
            &opened,
            &clip_pose(joint, blade),
            &bases[parent],
            &bases[joint],
            scale,
        );
    }
    let closed_pin = rotate(&bases[BLADE_PIVOT], &clip_pose(EDGE_BASE, blade).position);
    let ext_ease = ease(blade.extension);
    for k in 0..3 {
        motion[EDGE_BASE].position[k] = lerp(closed_pin[k] * scale, motion[EDGE_BASE].position[k], ext_ease);
    }
    let native_axis = rotate(&bases[EDGE_BASE], &clip_pose(EDGE_TIP, blade).position);
    align_edge(&mut motion[EDGE_BASE], &stock[EDGE_TIP].position, &native_axis, 1.0 - ext_ease);
    slide_edge(&mut motion, stock, blade);
    let mut result = model_poses(&motion, 0);

    let mut mount_offset = [0.0f32; 3];
    for k in 0..3 {
        mount_offset[k] = stock_model[BLADE_PIVOT].position[k] - result[BLADE_PIVOT].position[k];
    }
    for joint in 1..ARM_JOINT_COUNT {
        if wrist_support(joint) {
            result[joint] = stock_model[joint];
        } else if joint >= BLADE_PIVOT {
            for k in 0..3 {
                result[joint].position[k] += mount_offset[k];
            }
        }
    }
    result
}

fn guide_closing_edge(hinge: &mut Pose, tip: &Pose, mount: &[f32; 4], target_width: f32) {
    let edge = relative_to(hinge, tip);
    let current = rotate(mount, &rotate(&hinge.rotation, &edge.position));
    let length = magnitude(&current);
    let sagittal_length = current[1].hypot(current[2]);
    if length < 1e-5 || sagittal_length < 1e-5 {
        return;
    }
    let pivot = rotate(mount, &hinge.position)[0];
    let across = (target_width - pivot).clamp(-length, length);
    let projected = (length * length - across * across).max(0.0).sqrt() / sagittal_length;
    let target = [across, current[1] * projected, current[2] * projected];
    let parent_rotation = inverse(&hinge.rotation);
    let corrected = rotate(&parent_rotation, &rotate(&inverse(mount), &target));
    align_edge(hinge, &edge.position, &corrected, 1.0);
}

#[inline]
fn mirror_vector(offset: &[f32; 3]) -> [f32; 3] {
    let mut anatomical = rotate(&STOCK_MOUNT[0], offset);
    anatomical[0] = -anatomical[0];
    rotate(&inverse(&STOCK_MOUNT[1]), &anatomical)
}

fn mirror_motion(left: &ArmPose, right: &ArmPose, animated: &ArmPose, scale_ratio: f32) -> ArmPose {
    let mut result = *right;
    for joint in 1..ARM_JOINT_COUNT {
        if wrist_support(joint) {
            continue;
        }
        let key = &animated[joint];
        let base = &left[joint];
        let offset = [
            key.position[0] - base.position[0],
            key.position[1] - base.position[1],
            key.position[2] - base.position[2],
        ];
        let displacement = mirror_vector(&offset);
        let target = &mut result[joint];
        for k in 0..3 {
            target.position[k] += displacement[k] * scale_ratio;
        }
        let delta = multiply(&key.rotation, &inverse(&base.rotation));
        let axis = mirror_vector(&[delta[0], delta[1], delta[2]]);
        let rotation = [-axis[0], -axis[1], -axis[2], delta[3]];
        target.rotation = multiply(&rotation, &target.rotation);
        normalize(&mut target.rotation);
    }
    result
}

fn seat_closing_edge(model: &mut ArmPose, stock: &ArmPose, side: usize, extension: f32, scale: f32) -> f32 {
    let seating = ease((0.62 - extension) / 0.50);
    let hinge = model[EDGE_BASE];
    let mount = &STOCK_MOUNT[side];
    let mount_inverse = inverse(mount);
    let mut socket = stock[EDGE_BASE];
    let forward = rotate(&mount_inverse, &[0.0, 1.0, 0.0]);
    let axis = relative_to(&stock[EDGE_BASE], &stock[EDGE_TIP]);
    let slide_direction = rotate(&inverse(&socket.rotation), &forward);
    align_edge(&mut socket, &axis.position, &slide_direction, 1.0);

    let clearance = 0.040 * ease(extension / 0.25);
    let into_forearm = [if side == 0 { 0.0084 } else { -0.0084 }, -0.2184, -0.0078 + clearance];
    let offset = rotate(&mount_inverse, &into_forearm);
    for k in 0..3 {
        socket.position[k] = stock[WRIST_SOCKET].position[k] + scale * offset[k];
    }
    let opened_width = rotate(mount, &stock[EDGE_TIP].position)[0];
    let docked_width = rotate(mount, &socket.position)[0];
    let mut guided = hinge;
    guide_closing_edge(&mut guided, &model[EDGE_TIP], mount, lerp(docked_width, opened_width, ease(extension)));
    model[EDGE_BASE] = blend(&guided, &socket, seating);
    for joint in [EDGE_CARRIER, EDGE_RAIL, EDGE_TIP, BLADE_PISTON] {
        model[joint] = compose(&model[EDGE_BASE], &relative_to(&hinge, &model[joint]));
    }
    let closing_casing = ease((0.32 - extension) / 0.32) * scale;
    let inset = [if side == 0 { 0.028 } else { -0.028 }, 0.0, -0.038];
    let panel_travel = rotate(&mount_inverse, &inset);
    for joint in CASING_HINGE..ARM_JOINT_COUNT {
        for k in 0..3 {
            model[joint].position[k] += panel_travel[k] * closing_casing;
        }
    }
    let piston_inset = [0.0, 0.019, 0.041];
    let piston_travel = rotate(&mount_inverse, &piston_inset);
    for k in 0..3 {
        model[BLADE_PISTON].position[k] += piston_travel[k] * closing_casing;
    }
    lerp(1.0, 0.38, ease((0.38 - extension) / 0.315))
}

fn fold_casing(model: &mut ArmPose, side: usize, extension: f32, scale: f32) -> f32 {
    let closure = ease((0.27 - extension) / 0.27);
    let mount_inv = inverse(&STOCK_MOUNT[side]);
    let inset = [if side == 0 { 0.008 } else { -0.008 }, -0.032, -0.004];
    let travel = rotate(&mount_inv, &inset);
    for joint in CASING_HINGE..ARM_JOINT_COUNT {
        for k in 0..3 {
            model[joint].position[k] += travel[k] * closure * scale;
        }
    }
    let suspension_inset = [if side == 0 { 0.019 } else { -0.019 }, 0.0, -0.005];
    let suspension_travel = rotate(&mount_inv, &suspension_inset);
    for joint in SUSPENSION_PANELS {
        for k in 0..3 {
            model[joint].position[k] += suspension_travel[k] * closure * scale;
        }
    }
    lerp(1.0, 0.62, closure)
}

fn articulate(
    bones: &mut [Bone],
    indices: &[i32; BONE_COUNT],
    side: usize,
    motion: &Articulation,
    scale: f32,
) {
    if !motion.active() {
        return;
    }
    let idx = |i: usize| indices[side * ARM_JOINT_COUNT + i] as usize;
    let carrier = local_pose(&bones[idx(EDGE_CARRIER)]);
    let base = local_pose(&bones[idx(EDGE_BASE)]);
    let piston = compose(&base, &local_pose(&bones[idx(BLADE_PISTON)]));
    let turn = motion.turn();
    let delta = multiply(&multiply(&carrier.rotation, &turn), &inverse(&carrier.rotation));
    let mut moved = base;
    moved.rotation = multiply(&base.rotation, &delta);
    normalize(&mut moved.rotation);
    write_pose(&mut bones[idx(EDGE_BASE)], &moved);
    write_pose(&mut bones[idx(BLADE_PISTON)], &relative_to(&moved, &piston));
    let slide = [(if side == 0 { -1.0 } else { 1.0 }) * scale * motion.travel, 0.0, 0.0];
    let shift = rotate(&carrier.rotation, &slide);
    for joint in [EDGE_CARRIER, EDGE_RAIL, EDGE_TIP] {
        let b = &mut bones[idx(joint)];
        for j in 0..3 {
            b.position[j] += shift[j];
        }
    }
}

/// Exact 1-to-1 `pco::applyPose` (`playback.hpp:375-447`).
/// Must run right after the stock `MANTIS_DEPLOYMENT` loop and before `VRIK_ComputeFK`.
pub fn apply_pose(
    bones: &mut [Bone],
    indices: &[i32; BONE_COUNT],
    parents: &[i16],
    blades: &[Blade; 2],
    scale: [f32; 2],
) -> bool {
    let mut seen = [false; 2048];
    if bones.is_empty() || bones.len() > seen.len() {
        return false;
    }
    for &value in &scale {
        if !(0.5..=2.0).contains(&value) {
            return false;
        }
    }
    for &index in indices.iter() {
        if index < 0 || (index as usize) >= bones.len() || seen[index as usize] {
            return false;
        }
        let bone = &bones[index as usize];
        let norm = bone.rotation[0] * bone.rotation[0]
            + bone.rotation[1] * bone.rotation[1]
            + bone.rotation[2] * bone.rotation[2]
            + bone.rotation[3] * bone.rotation[3];
        if !(norm > 0.5 && norm < 1.5) {
            return false;
        }
        if !bone.position[0].is_finite() || !bone.position[1].is_finite() || !bone.position[2].is_finite() {
            return false;
        }
        seen[index as usize] = true;
    }
    for i in 0..BONE_COUNT {
        if PARENT[i] >= 0
            && ((indices[i] as usize) >= parents.len()
                || parents[indices[i] as usize] as i32 != indices[PARENT[i] as usize])
        {
            return false;
        }
    }
    let animate_edges = |bones: &mut [Bone]| {
        for side in 0..2 {
            if blades[side].extension == 1.0 || (blades[side].closing_clip && blades[side].extension > 0.72) {
                articulate(bones, indices, side, &blades[side].motion, scale[side]);
            }
        }
    };
    if blades[0].extension == 1.0 && blades[1].extension == 1.0 {
        animate_edges(bones);
        return true;
    }

    let mut left = [Pose::IDENTITY; ARM_JOINT_COUNT];
    for i in 1..ARM_JOINT_COUNT {
        left[i] = local_pose(&bones[indices[i] as usize]);
    }
    let left_model = model_poses(&left, 0);

    for side in 0..2 {
        if blades[side].extension == 1.0 {
            continue;
        }
        let first = side * ARM_JOINT_COUNT;
        let mut model = animate_mechanism(&left, &left_model, blades[side], scale[0]);
        let mut stock = left_model;
        if side == 1 {
            let mut right = [Pose::IDENTITY; ARM_JOINT_COUNT];
            for i in 1..ARM_JOINT_COUNT {
                right[i] = local_pose(&bones[indices[first + i] as usize]);
            }
            stock = model_poses(&right, first);
            model = mirror_motion(&left_model, &stock, &model, scale[1] / scale[0]);
            let mut rails = [Pose::IDENTITY; ARM_JOINT_COUNT];
            slide_edge(&mut rails, &right, blades[side]);
            for joint in [EDGE_CARRIER, EDGE_RAIL, EDGE_TIP] {
                model[joint] = compose(&model[EDGE_BASE], &rails[joint]);
            }
        }
        let edge_scale = if blades[side].closing_clip {
            seat_closing_edge(&mut model, &stock, side, blades[side].extension, scale[side])
        } else {
            1.0
        };
        let casing_scale = if blades[side].closing_clip {
            fold_casing(&mut model, side, blades[side].extension, scale[side])
        } else {
            1.0
        };
        for joint in 1..ARM_JOINT_COUNT {
            if wrist_support(joint) {
                continue;
            }
            let parent = (PARENT[first + joint] as usize) - first;
            let bone = &mut bones[indices[first + joint] as usize];
            write_pose(bone, &relative_to(&model[parent], &model[joint]));
            if blades[side].closing_clip && (joint == EDGE_BASE || joint == BLADE_PISTON || joint == CASING_HINGE) {
                let local_scale = if joint == EDGE_BASE {
                    edge_scale
                } else if joint == BLADE_PISTON {
                    casing_scale / edge_scale
                } else {
                    casing_scale
                };
                for k in 0..3 {
                    bone.scale[k] *= local_scale;
                }
                if joint == BLADE_PISTON {
                    for k in 0..3 {
                        bone.position[k] /= edge_scale;
                    }
                }
            }
        }
    }
    animate_edges(bones);
    true
}

// ---------------------------------------------------------------------------
// Exact `ForearmBladeRig` + `sampleArm` (`physx_blade_math.hpp` & `articulation.hpp`)
// ---------------------------------------------------------------------------

pub fn compute_mount_frame(
    forearm_pos: &[f32; 3],
    wrist_pos: &[f32; 3],
    hand_rot: &[f32; 4],
    dorsal_in_hand: &[f32; 3],
) -> Option<[f32; 4]> {
    if !finite3(forearm_pos) || !finite3(wrist_pos) || !finite_q(hand_rot) || !finite3(dorsal_in_hand) {
        return None;
    }
    let mut axis = sub3(wrist_pos, forearm_pos);
    let axis_len = len3(&axis);
    if !(0.05..=0.75).contains(&axis_len) {
        return None;
    }
    for k in 0..3 {
        axis[k] /= axis_len;
    }
    let mut dorsal = rotate(hand_rot, dorsal_in_hand);
    let d = dot3(&dorsal, &axis);
    for k in 0..3 {
        dorsal[k] -= axis[k] * d;
    }
    let dorsal_len = len3(&dorsal);
    if dorsal_len < 1e-3 {
        return None;
    }
    for k in 0..3 {
        dorsal[k] /= dorsal_len;
    }
    let cy = axis[1];
    let mut swing = [0.0f32, 0.0, 0.0, 1.0];
    if cy < -0.9999 {
        swing = [1.0, 0.0, 0.0, 0.0];
    } else if cy < 0.9999 {
        let cr = cross3(&[0.0, 1.0, 0.0], &axis);
        swing = [cr[0], cr[1], cr[2], 1.0 + cy];
        if !qnorm_checked(&mut swing) {
            return None;
        }
    }
    let normal = rotate(&swing, &[0.0, 0.0, 1.0]);
    let cr2 = cross3(&normal, &dorsal);
    let half = 0.5 * dot3(&cr2, &axis).atan2(dot3(&normal, &dorsal));
    let sh = half.sin();
    let turn = [axis[0] * sh, axis[1] * sh, axis[2] * sh, half.cos()];
    let mut out = multiply(&turn, &swing);
    if qnorm_checked(&mut out) {
        Some(out)
    } else {
        None
    }
}

pub fn reconstruct_raw_elbow(rig: &ForearmBladeRig, raw_wrist_model: &[f32; 3]) -> [f32; 3] {
    if !rig.has_shoulder || !finite3(&rig.shoulder_model) || !finite3(raw_wrist_model) {
        return rig.forearm_model;
    }
    let sw = sub3(raw_wrist_model, &rig.shoulder_model);
    let raw_dist = len3(&sw);
    if raw_dist < 0.04 {
        return rig.forearm_model;
    }
    let l1 = rig.upper_arm_len.clamp(0.14, 0.50);
    let l2 = rig.fore_arm_len.clamp(0.14, 0.50);
    let min_d = (l1 - l2).abs() + 0.005;
    let max_d = (l1 + l2) - 1e-5;
    let dir = [sw[0] / raw_dist, sw[1] / raw_dist, sw[2] / raw_dist];
    if raw_dist >= max_d {
        return [
            rig.shoulder_model[0] + dir[0] * l1,
            rig.shoulder_model[1] + dir[1] * l1,
            rig.shoulder_model[2] + dir[2] * l1,
        ];
    }
    let dist = raw_dist.clamp(min_d, max_d);
    let d_pole = dot3(&rig.elbow_pole_model, &dir);
    let mut pole = [
        rig.elbow_pole_model[0] - dir[0] * d_pole,
        rig.elbow_pole_model[1] - dir[1] * d_pole,
        rig.elbow_pole_model[2] - dir[2] * d_pole,
    ];
    let pole_len = len3(&pole);
    if pole_len < 1e-3 {
        return rig.forearm_model;
    }
    for k in 0..3 {
        pole[k] /= pole_len;
    }
    let a = (l1 * l1 + dist * dist - l2 * l2) / (2.0 * dist);
    let h = (l1 * l1 - a * a).max(0.0).sqrt();
    let elbow = [
        rig.shoulder_model[0] + dir[0] * a + pole[0] * h,
        rig.shoulder_model[1] + dir[1] * a + pole[1] * h,
        rig.shoulder_model[2] + dir[2] * a + pole[2] * h,
    ];
    if finite3(&elbow) { elbow } else { rig.forearm_model }
}

pub fn calibrate_forearm_blade_rig(
    side: usize,
    shoulder_model: &[f32; 3],
    forearm_model: &[f32; 3],
    raw_wrist_model: &[f32; 3],
    raw_hand_rot_model: &[f32; 4],
    blade3_pos_model: &[f32; 3],
    blade3_rot_model: &[f32; 4],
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
    let mut b3_rot = *blade3_rot_model;
    let mut h_rot = *raw_hand_rot_model;
    if !qnorm_checked(&mut b3_rot) || !qnorm_checked(&mut h_rot) {
        return false;
    }
    let mut mount_actual = multiply(&b3_rot, &inverse(&BLADE3_MOUNT_ROT[side]));
    if !qnorm_checked(&mut mount_actual) {
        return false;
    }
    let dorsal_model = rotate(&mount_actual, &[0.0, 0.0, 1.0]);
    let dorsal_local = norm3(&rotate(&inverse(&h_rot), &dorsal_model), [0.0, 0.0, 1.0]);
    let off_in_mount = rotate(&inverse(&mount_actual), &sub3(blade3_pos_model, raw_wrist_model));
    if !finite3(&off_in_mount) || len3(&off_in_mount) > 0.55 {
        return false;
    }
    out_rig.forearm_model = *forearm_model;
    out_rig.dorsal_in_hand = dorsal_local;
    out_rig.wrist_offset_in_mount = off_in_mount;
    out_rig.mount_bias = [0.0, 0.0, 0.0, 1.0];
    if let Some(computed_mount) = compute_mount_frame(forearm_model, raw_wrist_model, &h_rot, &dorsal_local) {
        let mut bias = multiply(&inverse(&computed_mount), &mount_actual);
        if qnorm_checked(&mut bias) {
            out_rig.mount_bias = qclamp_angle(bias, 12.0 * core::f32::consts::PI / 180.0);
        }
    }
    out_rig.deploy_scale = if deploy_scale.is_finite() {
        deploy_scale.clamp(0.5, 2.0)
    } else {
        1.0
    };
    out_rig.has_shoulder = false;
    if finite3(shoulder_model) {
        let l1 = len3(&sub3(forearm_model, shoulder_model));
        let l2 = len3(&sub3(raw_wrist_model, forearm_model));
        let sw = sub3(raw_wrist_model, shoulder_model);
        let sw_len = len3(&sw);
        if (0.14..=0.50).contains(&l1) && (0.14..=0.50).contains(&l2) && sw_len >= 0.05 {
            out_rig.shoulder_model = *shoulder_model;
            out_rig.upper_arm_len = l1;
            out_rig.fore_arm_len = l2;
            let dir = [sw[0] / sw_len, sw[1] / sw_len, sw[2] / sw_len];
            let se = sub3(forearm_model, shoulder_model);
            let dp = dot3(&se, &dir);
            let perp = [se[0] - dir[0] * dp, se[1] - dir[1] * dp, se[2] - dir[2] * dp];
            let perp_len = len3(&perp);
            if perp_len > 1e-4 {
                out_rig.elbow_pole_model = [perp[0] / perp_len, perp[1] / perp_len, perp[2] / perp_len];
            } else if len3(&out_rig.elbow_pole_model) < 0.5 {
                out_rig.elbow_pole_model = norm3(
                    &[if side == 0 { -0.35 } else { 0.35 }, -0.75, -0.55],
                    [0.0, -1.0, 0.0],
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
    raw_wrist_model: &[f32; 3],
    raw_hand_rot_model: &[f32; 4],
) -> Option<([f32; 3], [f32; 4], [f32; 4])> {
    if side >= 2 || !rig.calibrated {
        return None;
    }
    let raw_elbow = reconstruct_raw_elbow(rig, raw_wrist_model);
    let base_mount = compute_mount_frame(&raw_elbow, raw_wrist_model, raw_hand_rot_model, &rig.dorsal_in_hand)?;
    let mut out_mount = multiply(&base_mount, &rig.mount_bias);
    if !qnorm_checked(&mut out_mount) {
        return None;
    }
    let off = rotate(&out_mount, &rig.wrist_offset_in_mount);
    let out_pos = [
        raw_wrist_model[0] + off[0],
        raw_wrist_model[1] + off[1],
        raw_wrist_model[2] + off[2],
    ];
    let mut out_rot = multiply(&out_mount, &BLADE3_MOUNT_ROT[side]);
    if finite3(&out_pos) && qnorm_checked(&mut out_rot) {
        Some((out_pos, out_rot, out_mount))
    } else {
        None
    }
}

pub fn sample_arm(
    side: usize,
    rig: &ForearmBladeRig,
    wrist: &[f32; 3],
    mut hand: [f32; 4],
    stamp: u64,
) -> Option<ArmSample> {
    let span = rig.upper_arm_len + rig.fore_arm_len;
    if !rig.has_shoulder
        || !finite3(&rig.shoulder_model)
        || !(span > 0.25 && span <= 1.0)
        || !finite3(wrist)
        || !qnorm_checked(&mut hand)
    {
        return None;
    }
    let (_p, _q, mount) = compute_raw_blade3_model(side, rig, wrist, &hand)?;
    let axis = rotate(&hand, &[if side == 0 { 1.0 } else { -1.0 }, 0.0, 0.0]);
    let delta = sub3(wrist, &rig.shoulder_model);
    let reach = len3(&delta) / span;
    let bend = dot3(&axis, &rotate(&mount, &[0.0, 0.0, 1.0]));
    if (0.08..1.8).contains(&reach) && (0.5..=2.0).contains(&rig.deploy_scale) {
        Some(ArmSample {
            displacement: delta,
            mount,
            reach,
            bend,
            scale: rig.deploy_scale,
            stamp,
        })
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Thread-safe runtime state bridging `blade_protocol` (cvr-ffi) & `cyberware.rs` (cvr-rig)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct ForearmRigSlot {
    rig: ForearmBladeRig,
    stamp_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct RawHandSlot {
    wrist_model: [f32; 3],
    hand_rot_model: [f32; 4],
    free_of_phys_hands: bool,
    stamp_ms: u64,
    valid: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BladeVisualPose {
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub stamp_ms: u64,
}

struct MantisRuntime {
    command: Option<[Blade; 2]>,
    command_time_ms: u64,
    springs: [BladeSpring; 2],
    hybrid_springs: [BladeSpring; 2],
    rigs: [ForearmRigSlot; 2],
    raw_hands: [RawHandSlot; 2],
    visual_poses: [BladeVisualPose; 2],
    feedback_active: [bool; 2],
    last_feedback_end_ms: [u64; 2],
}

const RECALIBRATE_CALM_MS: u64 = 350;

impl Default for MantisRuntime {
    fn default() -> Self {
        Self {
            command: None,
            command_time_ms: 0,
            springs: [BladeSpring::default(); 2],
            hybrid_springs: [BladeSpring::default(); 2],
            rigs: [ForearmRigSlot::default(); 2],
            raw_hands: [RawHandSlot::default(); 2],
            visual_poses: [BladeVisualPose::default(); 2],
            feedback_active: [false; 2],
            last_feedback_end_ms: [0; 2],
        }
    }
}

static STATE: Mutex<MantisRuntime> = Mutex::new(MantisRuntime {
    command: None,
    command_time_ms: 0,
    springs: [
        BladeSpring {
            prior: ArmSample { displacement: [0.0; 3], mount: [0.0; 4], reach: 0.0, bend: 0.0, scale: 0.0, stamp: 0 },
            pose: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            lag: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            last: 0,
            contact_until: 0,
            armed: false,
        },
        BladeSpring {
            prior: ArmSample { displacement: [0.0; 3], mount: [0.0; 4], reach: 0.0, bend: 0.0, scale: 0.0, stamp: 0 },
            pose: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            lag: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            last: 0,
            contact_until: 0,
            armed: false,
        },
    ],
    hybrid_springs: [
        BladeSpring {
            prior: ArmSample { displacement: [0.0; 3], mount: [0.0; 4], reach: 0.0, bend: 0.0, scale: 0.0, stamp: 0 },
            pose: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            lag: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            last: 0,
            contact_until: 0,
            armed: false,
        },
        BladeSpring {
            prior: ArmSample { displacement: [0.0; 3], mount: [0.0; 4], reach: 0.0, bend: 0.0, scale: 0.0, stamp: 0 },
            pose: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            lag: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
            last: 0,
            contact_until: 0,
            armed: false,
        },
    ],
    rigs: [
        ForearmRigSlot {
            rig: ForearmBladeRig {
                shoulder_model: [0.0; 3],
                forearm_model: [0.0; 3],
                elbow_pole_model: [0.0, -1.0, 0.0],
                upper_arm_len: 0.28,
                fore_arm_len: 0.26,
                has_shoulder: false,
                dorsal_in_hand: [0.0, 0.0, 1.0],
                mount_bias: [0.0, 0.0, 0.0, 1.0],
                wrist_offset_in_mount: [0.0; 3],
                deploy_scale: 1.0,
                calibrated: false,
            },
            stamp_ms: 0,
        },
        ForearmRigSlot {
            rig: ForearmBladeRig {
                shoulder_model: [0.0; 3],
                forearm_model: [0.0; 3],
                elbow_pole_model: [0.0, -1.0, 0.0],
                upper_arm_len: 0.28,
                fore_arm_len: 0.26,
                has_shoulder: false,
                dorsal_in_hand: [0.0, 0.0, 1.0],
                mount_bias: [0.0, 0.0, 0.0, 1.0],
                wrist_offset_in_mount: [0.0; 3],
                deploy_scale: 1.0,
                calibrated: false,
            },
            stamp_ms: 0,
        },
    ],
    raw_hands: [
        RawHandSlot { wrist_model: [0.0; 3], hand_rot_model: [0.0, 0.0, 0.0, 1.0], free_of_phys_hands: true, stamp_ms: 0, valid: false },
        RawHandSlot { wrist_model: [0.0; 3], hand_rot_model: [0.0, 0.0, 0.0, 1.0], free_of_phys_hands: true, stamp_ms: 0, valid: false },
    ],
    visual_poses: [
        BladeVisualPose { position: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], stamp_ms: 0 },
        BladeVisualPose { position: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], stamp_ms: 0 },
    ],
    feedback_active: [false; 2],
    last_feedback_end_ms: [0; 2],
});

/// Record active blade contact feedback (exact `physx_probe.cpp:43,2866-2868` `RecalibrateCalmMs = 350` guard).
pub fn set_contact_feedback_active(side: usize, active: bool, now_ms: u64) {
    if side >= 2 {
        return;
    }
    if let Ok(mut st) = STATE.lock() {
        let was = st.feedback_active[side];
        st.feedback_active[side] = active;
        if was && !active {
            st.last_feedback_end_ms[side] = now_ms;
        }
    }
}

static CLOSED_FRAME_TIME_MS: AtomicU64 = AtomicU64::new(0);

/// Publish raw tracked hand target in body/model space (called by VRIK `arm.rs` before PhysHands / WallPin).
pub fn publish_raw_hand_model(
    side: usize,
    raw_wrist_model: [f32; 3],
    raw_hand_rot_model: [f32; 4],
    free_of_phys_hands: bool,
    now_ms: u64,
) {
    if side >= 2 || !finite3(&raw_wrist_model) || !finite_q(&raw_hand_rot_model) {
        return;
    }
    if let Ok(mut st) = STATE.lock() {
        st.raw_hands[side] = RawHandSlot {
            wrist_model: raw_wrist_model,
            hand_rot_model: raw_hand_rot_model,
            free_of_phys_hands,
            stamp_ms: now_ms,
            valid: true,
        };
    }
}

/// Called from `apply_mantis_pose` right after the final `VRIK_ComputeFK` (matching `plugin.cpp:186-233`).
pub fn publish_forearm_calibration_and_visual(
    side: usize,
    shoulder_model: [f32; 3],
    forearm_model: [f32; 3],
    blade3_pos_model: [f32; 3],
    blade3_rot_model: [f32; 4],
    deploy_scale: f32,
    fully_open: bool,
    motion_applied: Option<Articulation>,
    now_ms: u64,
) {
    if side >= 2 || !finite3(&forearm_model) {
        return;
    }
    let Ok(mut st) = STATE.lock() else { return };
    if fully_open && finite3(&blade3_pos_model) && finite_q(&blade3_rot_model) {
        st.visual_poses[side] = BladeVisualPose {
            position: blade3_pos_model,
            rotation: blade3_rot_model,
            stamp_ms: now_ms,
        };
    } else {
        st.visual_poses[side].stamp_ms = 0;
    }
    let mut neutral_p = blade3_pos_model;
    let mut neutral_q = blade3_rot_model;
    if let Some(m) = motion_applied {
        m.transform(side, deploy_scale, &mut neutral_p, &mut neutral_q, true);
    }
    super::physhands::bp_blade::publish_forearm_calibration(
        side,
        shoulder_model,
        forearm_model,
        neutral_p,
        neutral_q,
        deploy_scale,
        fully_open,
        now_ms,
    );
    let end_ms = st.last_feedback_end_ms[side];
    let calm_after_contact = !st.feedback_active[side]
        && (end_ms == 0 || (now_ms >= end_ms && now_ms - end_ms >= RECALIBRATE_CALM_MS));
    if fully_open && calm_after_contact {
        let raw = st.raw_hands[side];
        let raw_fresh = raw.valid && (now_ms < raw.stamp_ms || now_ms - raw.stamp_ms <= 120);
        if raw_fresh && (raw.free_of_phys_hands || !st.rigs[side].rig.calibrated) {
            let mut calibrated = st.rigs[side].rig;
            if calibrate_forearm_blade_rig(
                side,
                &shoulder_model,
                &forearm_model,
                &raw.wrist_model,
                &raw.hand_rot_model,
                &neutral_p,
                &neutral_q,
                deploy_scale,
                &mut calibrated,
            ) {
                st.rigs[side] = ForearmRigSlot {
                    rig: calibrated,
                    stamp_ms: now_ms,
                };
                return;
            }
        }
        // Exact `physx_probe.cpp:2903-2911`: in free air (even while PhysHands shifts the palm), keep elbow,
        // shoulder, and stamp_ms fresh so articulation never freezes after 120 ms!
        if st.rigs[side].rig.calibrated {
            st.rigs[side].rig.forearm_model = forearm_model;
            if finite3(&shoulder_model) {
                st.rigs[side].rig.shoulder_model = shoulder_model;
            }
            st.rigs[side].stamp_ms = now_ms;
            return;
        }
    }
    // Exact `physx_probe.cpp:2913-2920`: during active contact feedback, never re-inject the displaced elbow;
    // refresh only the fixed shoulder and stamp_ms to reconstruct the raw elbow analytically without oscillation.
    if st.rigs[side].rig.calibrated && finite3(&shoulder_model) {
        st.rigs[side].rig.shoulder_model = shoulder_model;
        st.rigs[side].stamp_ms = now_ms;
    }
}

/// Exact 1-to-1 `plugin.cpp:commitPose` (456-504).
///
/// Pass `left = -1.0, right = -1.0` to release back to default full open.
/// Returns bitmask:
/// - bit 0 / bit 1: armed extension-lock click fired on left / right
/// - bit 2 / bit 3: dynamic articulation currently active on left / right
/// - `-1` on invalid arguments
pub fn commit_pose(
    left: f32,
    close_left: bool,
    right: f32,
    close_right: bool,
    amount: f32,
    response: f32,
    mode_l: i32,
    mode_r: i32,
    impaling: [bool; 2],
    now_ms: u64,
) -> i32 {
    let release = left == -1.0 && right == -1.0;
    if !release && !((0.0..=1.0).contains(&left) && (0.0..=1.0).contains(&right)) {
        return -1;
    }
    if !(0.0..=1.0).contains(&amount) || !(0.0..=1.0).contains(&response) {
        return -1;
    }
    let (Some(ml), Some(mr)) = (MotionMode::from_i32(mode_l), MotionMode::from_i32(mode_r)) else {
        return -1;
    };
    let Ok(mut st) = STATE.lock() else { return -1 };
    let mut blades = [
        Blade { extension: if release { 1.0 } else { left }, closing_clip: close_left, motion: Articulation::default() },
        Blade { extension: if release { 1.0 } else { right }, closing_clip: close_right, motion: Articulation::default() },
    ];
    let modes = [ml, mr];
    let mut status = 0i32;

    for side in 0..2 {
        let mut mode = modes[side];
        let extension = blades[side].extension;
        let spring_last = st.springs[side].last;
        let spring_pose = st.springs[side].pose;
        if blades[side].closing_clip
            && extension > 0.72
            && extension < 1.0
            && amount > 0.0
            && now_ms >= spring_last
            && now_ms - spring_last <= 120
            && spring_pose.active()
        {
            // Blend into the retract clip without jumping to full reach on its first frame.
            let f = ease((extension - 0.72) / 0.28);
            blades[side].motion = Articulation {
                pitch: spring_pose.pitch * f,
                yaw: spring_pose.yaw * f,
                travel: spring_pose.travel * f,
            };
            super::physhands::bp_blade::publish_articulation(side, Articulation::default(), now_ms);
            continue;
        }
        if extension != 1.0 || amount == 0.0 {
            mode = MotionMode::Off;
        }
        if mode != MotionMode::Off && (impaling[side] || super::physhands::bp_blade::is_impaling(side)) {
            mode = MotionMode::Hold;
        }
        let sample = if mode == MotionMode::Off || mode == MotionMode::Hold {
            ArmSample::default()
        } else {
            let rig_slot = st.rigs[side];
            let raw = st.raw_hands[side];
            if (now_ms <= rig_slot.stamp_ms || now_ms - rig_slot.stamp_ms <= 120) && raw.valid {
                sample_arm(side, &rig_slot.rig, &raw.wrist_model, raw.hand_rot_model, raw.stamp_ms)
                    .unwrap_or_default()
            } else {
                ArmSample::default()
            }
        };
        if st.springs[side].step(side, mode, &sample, amount, response, now_ms) {
            status |= 1 << side;
        }
        blades[side].motion = st.springs[side].pose;
        super::physhands::bp_blade::publish_articulation(side, blades[side].motion, now_ms);
        if st.springs[side].pose.active() {
            status |= 4 << side;
        }
    }

    if release {
        st.command = None;
        CLOSED_FRAME_TIME_MS.store(0, Ordering::Relaxed);
    } else {
        st.command = Some(blades);
        st.command_time_ms = now_ms;
    }
    status
}

/// Snapshot active blade playback command for the current VRIK animation pass (`plugin.cpp:166-172`).
pub fn snapshot_command(now_ms: u64) -> Option<[Blade; 2]> {
    let Ok(st) = STATE.lock() else { return None };
    let mut snap = st.command?;
    let age = now_ms.saturating_sub(st.command_time_ms);
    if age > 300 {
        return None;
    }
    if age > 120 {
        for b in &mut snap {
            b.motion = Articulation::default();
        }
    }
    Some(snap)
}

/// Record whether both Mantis blades finished a pose pass fully stowed (`plugin.cpp:271-272`).
pub fn note_published_blades(blades: Option<&[Blade; 2]>, now_ms: u64) {
    if let Some(b) = blades {
        if b[0].extension == 0.0 && b[1].extension == 0.0 {
            CLOSED_FRAME_TIME_MS.store(now_ms, Ordering::Relaxed);
        } else {
            CLOSED_FRAME_TIME_MS.store(0, Ordering::Relaxed);
        }
    }
}

/// Exact 1-to-1 `PCOMantisBothClosed` (`plugin.cpp:450-454`).
pub fn both_closed(now_ms: u64) -> bool {
    let stamp = CLOSED_FRAME_TIME_MS.load(Ordering::Relaxed);
    stamp != 0 && now_ms.saturating_sub(stamp) <= 150
}

/// Read the live `blade03_JNT` model-space pose from the most recent VRIK pass (fresh within 120 ms).
pub fn read_visual_pose_model(side: usize, now_ms: u64) -> Option<([f32; 3], [f32; 4])> {
    if side >= 2 {
        return None;
    }
    let Ok(st) = STATE.lock() else { return None };
    let vp = st.visual_poses[side];
    if vp.stamp_ms == 0 || now_ms.saturating_sub(vp.stamp_ms) > 120 {
        return None;
    }
    Some((vp.position, vp.rotation))
}

/// Normalized arm extension (`len(raw_wrist - shoulder) / (upper + fore)`) matching `physx_probe.cpp:2938-2947`.
pub fn arm_extension(side: usize, now_ms: u64) -> f32 {
    if side >= 2 {
        return 0.0;
    }
    let Ok(st) = STATE.lock() else { return 0.0 };
    let slot = st.rigs[side];
    let raw = st.raw_hands[side];
    if slot.stamp_ms == 0 || now_ms.saturating_sub(slot.stamp_ms) > 120 || !raw.valid {
        return 0.0;
    }
    let rig = &slot.rig;
    if !rig.calibrated || !rig.has_shoulder {
        return 0.0;
    }
    let span = rig.upper_arm_len + rig.fore_arm_len;
    let reach = len3(&sub3(&raw.wrist_model, &rig.shoulder_model));
    if span > 0.15 && reach.is_finite() { reach / span } else { 0.0 }
}

/// Exact 1-to-1 `PCOMantisHybridMotion` (`plugin.cpp:520-549`).
/// Returns `[pitch_rad, 0.0, click_0_or_1, valid_0_or_1]`.
pub fn step_hybrid_motion(
    side: usize,
    mode: i32,
    displacement: [f32; 3],
    reach: f32,
    mut mount: [f32; 4],
    amount: f32,
    response: f32,
    bend: f32,
    impaling: bool,
    now_ms: u64,
) -> [f32; 4] {
    if side >= 2 {
        return [0.0; 4];
    }
    let Some(m) = MotionMode::from_i32(mode) else { return [0.0; 4] };
    let Ok(mut st) = STATE.lock() else { return [0.0; 4] };
    let spring = &mut st.hybrid_springs[side];
    if m == MotionMode::Off
        || !finite3(&displacement)
        || !qnorm_checked(&mut mount)
        || !(0.08..1.8).contains(&reach)
        || bend.abs() > 1.01
        || !(0.0..=1.0).contains(&amount)
        || !(0.0..=1.0).contains(&response)
    {
        *spring = BladeSpring::default();
        return [0.0; 4];
    }
    let sample = ArmSample {
        displacement,
        mount,
        reach,
        bend,
        scale: 1.0,
        stamp: now_ms,
    };
    let state = if impaling { MotionMode::Hold } else { m };
    let click = spring.step(side, state, &sample, amount, response, now_ms);
    let p = spring.pose;
    [
        (p.pitch + 0.35 * p.travel).clamp(BladeSpring::EXTENSION_LIMIT, 0.16),
        0.0,
        if click { 1.0 } else { 0.0 },
        1.0,
    ]
}

/// Reset all Mantis playback & articulation state (on game exit / rig rebind / weapon unequip).
pub fn reset_all() {
    if let Ok(mut st) = STATE.lock() {
        *st = MantisRuntime::default();
    }
    CLOSED_FRAME_TIME_MS.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::MANTIS_DEPLOYMENT;

    fn build_stock_bones() -> (Vec<Bone>, [i32; BONE_COUNT], Vec<i16>) {
        // Place the 54 Mantis bones cleanly in indices 0..54 with local transforms derived from MANTIS_DEPLOYMENT.
        let mut model_pos = [[0.0f32; 3]; BONE_COUNT];
        let mut model_rot = [[0.0f32, 0.0, 0.0, 1.0]; BONE_COUNT];
        for i in 0..BONE_COUNT {
            model_pos[i] = MANTIS_DEPLOYMENT[i].position;
            model_rot[i] = MANTIS_DEPLOYMENT[i].rotation;
        }
        let mut bones = Vec::with_capacity(BONE_COUNT);
        let mut indices = [0i32; BONE_COUNT];
        let mut parents = vec![-1i16; BONE_COUNT];
        for i in 0..BONE_COUNT {
            indices[i] = i as i32;
            parents[i] = PARENT[i];
            let (lp, lr) = if PARENT[i] >= 0 {
                let p = PARENT[i] as usize;
                let rel = relative_to(
                    &Pose::new(model_pos[p], model_rot[p]),
                    &Pose::new(model_pos[i], model_rot[i]),
                );
                (rel.position, rel.rotation)
            } else {
                (model_pos[i], model_rot[i])
            };
            bones.push(Bone {
                position: [lp[0], lp[1], lp[2], 0.0],
                rotation: lr,
                scale: [1.0, 1.0, 1.0, 0.0],
            });
        }
        (bones, indices, parents)
    }

    #[test]
    fn apply_pose_full_open_identity() {
        let (mut bones, indices, parents) = build_stock_bones();
        let before = bones.clone();
        let blades = [Blade::default(), Blade::default()];
        assert!(apply_pose(&mut bones, &indices, &parents, &blades, [1.0, 1.0]));
        for i in 0..BONE_COUNT {
            for k in 0..3 {
                assert!((bones[i].position[k] - before[i].position[k]).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn apply_pose_closing_seats_edge_and_scales_cleanly() {
        let (mut bones, indices, parents) = build_stock_bones();
        let blades = [
            Blade { extension: 0.0, closing_clip: true, motion: Articulation::default() },
            Blade { extension: 0.0, closing_clip: true, motion: Articulation::default() },
        ];
        assert!(apply_pose(&mut bones, &indices, &parents, &blades, [1.0, 1.0]));
        // Both sides should scale EdgeBase to 0.38 and CasingHinge to 0.62 at extension=0.
        for side in 0..2 {
            let eb = &bones[indices[side * ARM_JOINT_COUNT + EDGE_BASE] as usize];
            let ch = &bones[indices[side * ARM_JOINT_COUNT + CASING_HINGE] as usize];
            assert!((eb.scale[0] - 0.38).abs() < 1e-4, "side {side} edge scale {}", eb.scale[0]);
            assert!((ch.scale[0] - 0.62).abs() < 1e-4, "side {side} casing scale {}", ch.scale[0]);
            // All rotations finite and normalized.
            for j in 0..ARM_JOINT_COUNT {
                let b = &bones[indices[side * ARM_JOINT_COUNT + j] as usize];
                let qn = b.rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
                assert!((qn - 1.0).abs() < 1e-4);
                assert!(b.position[0].is_finite() && b.position[1].is_finite() && b.position[2].is_finite());
            }
        }
    }

    #[test]
    fn articulation_transform_roundtrip() {
        let art = Articulation { pitch: 0.11, yaw: -0.02, travel: 0.04 };
        let mut p = [0.21, 0.32, 0.14];
        let mut q = [0.1, -0.2, 0.3, 0.92736185];
        normalize(&mut q);
        let p0 = p;
        let q0 = q;
        art.transform(0, 1.05, &mut p, &mut q, false);
        art.transform(0, 1.05, &mut p, &mut q, true);
        for k in 0..3 {
            assert!((p[k] - p0[k]).abs() < 1e-5);
        }
        for k in 0..4 {
            assert!((q[k] - q0[k]).abs() < 1e-5);
        }
    }

    #[test]
    fn blade_spring_arms_and_clicks_on_extension() {
        let mut spring = BladeSpring::default();
        let mut s = ArmSample {
            displacement: [0.0, 0.35, 0.0],
            mount: [0.0, 0.0, 0.0, 1.0],
            reach: 0.62,
            bend: 0.0,
            scale: 1.0,
            stamp: 1000,
        };
        for i in 0..25 {
            s.stamp = 1000 + i * 16;
            spring.step(0, MotionMode::Free, &s, 0.65, 0.5, s.stamp);
        }
        assert!(spring.armed, "spring should arm when retracted (travel={})", spring.pose.travel);
        // Extend arm straight out rapidly.
        s.reach = 0.95;
        s.displacement = [0.0, 0.55, 0.0];
        let mut clicked = false;
        for i in 25..60 {
            s.stamp = 1000 + i * 16;
            if spring.step(0, MotionMode::Free, &s, 0.65, 0.5, s.stamp) {
                clicked = true;
            }
        }
        assert!(clicked, "spring should fire extension click when straightened");
    }
}
