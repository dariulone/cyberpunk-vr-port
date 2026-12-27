//! Bit-for-bit Rust port of Blade Protocol VR 0.9.33 (`d0aad66`):
//! - `native/mantis/body_pose.hpp` (enemy hips translation, bilateral 2-bone leg IK, dangling lifted legs,
//!   4-record `Retained` partial-refresh undo buffer, 300 ms silence + 200 ms cubic fade)
//! - `native/mantis/wall_pose.hpp` (35-bone wall-pinned upper-body struggle IK: spine straighten, waist/thorax
//!   yaw split, head gaze, 4-pass constrained-wrist 2-bone arm IK, reach fade, 24 finger curl/fan, 4-frame `WallMemory`)
//! - `body_steps.lua` (pure-math enemy stepping, lifting, free-fall gravity & landing dip state machine)

pub const MAX_HIP_SHIFT: f32 = 0.30;
pub const MAX_HIP_DROP: f32 = 0.34;
pub const MAX_FOOT_SHIFT: f32 = 0.60;
pub const MAX_FOOT_LIFT: f32 = 0.20;
pub const MAX_LIFT: f32 = 0.55;
pub const MAX_SWING: f32 = 0.18;
pub const TOE_DROP: f32 = 0.62;
pub const LEG_STRETCH: f32 = 0.985;
pub const LEG_FOLD: f32 = 0.42;
pub const TOUCHED_BONES: usize = 7;

pub const BODY_BONE_NAMES: [&str; TOUCHED_BONES] = [
    "Hips",
    "LeftUpLeg",
    "LeftLeg",
    "LeftFoot",
    "RightUpLeg",
    "RightLeg",
    "RightFoot",
];

pub const WALL_BONE_COUNT: usize = 35;
pub const WALL_BONE_NAMES: [&str; WALL_BONE_COUNT] = [
    "Head",
    "Spine3",
    "LeftShoulder",
    "LeftArm",
    "LeftForeArm",
    "LeftHand",
    "RightShoulder",
    "RightArm",
    "RightForeArm",
    "RightHand",
    "LeftHandIndex1",
    "LeftHandIndex2",
    "LeftHandIndex3",
    "LeftHandMiddle1",
    "LeftHandMiddle2",
    "LeftHandMiddle3",
    "LeftHandRing1",
    "LeftHandRing2",
    "LeftHandRing3",
    "LeftHandPinky1",
    "LeftHandPinky2",
    "LeftHandPinky3",
    "RightHandIndex1",
    "RightHandIndex2",
    "RightHandIndex3",
    "RightHandMiddle1",
    "RightHandMiddle2",
    "RightHandMiddle3",
    "RightHandRing1",
    "RightHandRing2",
    "RightHandRing3",
    "RightHandPinky1",
    "RightHandPinky2",
    "RightHandPinky3",
    "Spine1",
];

/// Exact 48-byte REDengine `QsTransform` bone slot (`position`, `rotation`, `scale`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub struct Bone {
    pub position: [f32; 4],
    pub rotation: [f32; 4],
    pub scale: [f32; 4],
}

impl Default for Bone {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0, 1.0],
        }
    }
}

impl Bone {
    #[inline]
    pub fn as_bytes(&self) -> [u8; 48] {
        let mut out = [0u8; 48];
        for i in 0..4 {
            out[i * 4..i * 4 + 4].copy_from_slice(&self.position[i].to_ne_bytes());
            out[16 + i * 4..16 + i * 4 + 4].copy_from_slice(&self.rotation[i].to_ne_bytes());
            out[32 + i * 4..32 + i * 4 + 4].copy_from_slice(&self.scale[i].to_ne_bytes());
        }
        out
    }

    #[inline]
    pub fn eq_bits(&self, other: &Self) -> bool {
        eq_f32x4(&self.position, &other.position)
            && eq_f32x4(&self.rotation, &other.rotation)
            && eq_f32x4(&self.scale, &other.scale)
    }
}

#[inline]
fn eq_f32x4(a: &[f32; 4], b: &[f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

pub type V3 = [f32; 3];
pub type Quat = [f32; 4];

const UP: V3 = [0.0, 0.0, 1.0];

#[inline]
fn vadd(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
fn vsub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
fn vmul(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
fn vdot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
fn vcross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
#[inline]
fn vlen(a: V3) -> f32 {
    vdot(a, a).sqrt()
}
#[inline]
fn vfinite(v: V3) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}
#[inline]
fn vlimit(v: V3, most: f32) -> V3 {
    let n = vlen(v);
    if n > most && n > 1e-6 {
        vmul(v, most / n)
    } else {
        v
    }
}
#[inline]
fn on_plane(v: V3, normal: V3) -> V3 {
    vsub(v, vmul(normal, vdot(v, normal)))
}
#[inline]
pub fn ease(x: f32) -> f32 {
    let u = x.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}
#[inline]
fn qmul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
#[inline]
fn qinv(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}
#[inline]
fn qnorm_inplace(q: &mut Quat) {
    let inv = 1.0 / (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    q[0] *= inv;
    q[1] *= inv;
    q[2] *= inv;
    q[3] *= inv;
}
#[inline]
fn qrot(q: Quat, v: V3) -> V3 {
    let vec_q = [v[0], v[1], v[2], 0.0];
    let r = qmul(qmul(q, vec_q), qinv(q));
    [r[0], r[1], r[2]]
}
#[inline]
fn unit_rotation(mut q: Quat) -> Option<Quat> {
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
fn qblend(a: Quat, b: Quat, weight: f32) -> Quat {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let mut out = [
        a[0] + (sign * b[0] - a[0]) * weight,
        a[1] + (sign * b[1] - a[1]) * weight,
        a[2] + (sign * b[2] - a[2]) * weight,
        a[3] + (sign * b[3] - a[3]) * weight,
    ];
    qnorm_inplace(&mut out);
    out
}
#[inline]
fn turn_between(from: V3, to: V3) -> Quat {
    let squared = vdot(from, from) * vdot(to, to);
    if !(squared > 1e-10) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let axis = vcross(from, to);
    let w = squared.sqrt() + vdot(from, to);
    let norm = vlen(axis).hypot(w);
    if norm > 1e-6 {
        return [axis[0] / norm, axis[1] / norm, axis[2] / norm, w / norm];
    }
    let basis = if from[0].abs() > from[1].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let other = vcross(from, basis);
    let ol = vlen(other);
    [other[0] / ol, other[1] / ol, other[2] / ol, 0.0]
}

// ------------------------------------------------------------------ body_pose.hpp

#[derive(Clone, Copy, Debug, Default)]
pub struct Command {
    pub hips: V3,
    pub feet: [V3; 2],
    pub hang: f32,
}

#[inline]
pub fn lift_of(c: &Command) -> f32 {
    c.feet[0][2].min(c.feet[1][2]).clamp(0.0, MAX_LIFT)
}

pub fn limited(mut c: Command) -> Command {
    let level = |v: V3, most: f32| {
        let flat = vlimit([v[0], v[1], 0.0], most);
        [flat[0], flat[1], v[2]]
    };
    let lift = lift_of(&c);
    let lowest = c.feet[0][2].min(c.feet[1][2]).max(0.0);
    for foot in &mut c.feet {
        *foot = level(*foot, MAX_FOOT_SHIFT);
        foot[2] = lift + (foot[2] - lowest).clamp(0.0, MAX_FOOT_LIFT);
    }
    let middle = [
        (c.feet[0][0] + c.feet[1][0]) * 0.5,
        (c.feet[0][1] + c.feet[1][1]) * 0.5,
        0.0,
    ];
    c.hips = vadd(middle, level(vsub(c.hips, middle), MAX_HIP_SHIFT));
    c.hips[2] = c.hips[2].clamp(lift - MAX_HIP_DROP, lift);
    c.hang = c.hang.clamp(0.0, (lift / 0.25).min(1.0));
    c
}

#[inline]
pub fn finite_command(c: &Command) -> bool {
    vfinite(c.hips) && vfinite(c.feet[0]) && vfinite(c.feet[1]) && c.hang.is_finite()
}

#[inline]
pub fn scaled(c: &Command, weight: f32) -> Command {
    Command {
        hips: vmul(c.hips, weight),
        feet: [vmul(c.feet[0], weight), vmul(c.feet[1], weight)],
        hang: c.hang * weight,
    }
}

/// Share of displacement still applied: 1.0 while demanded, then cubic fade over 200 ms after 300 ms silence.
#[inline]
pub fn fade(now: u64, asked: u64, released: u64) -> f32 {
    const SILENCE: u64 = 300;
    const FADE_MS: f32 = 200.0;
    let mut from = released;
    if from == 0 && now > asked && now - asked > SILENCE {
        from = asked + SILENCE;
    }
    if from == 0 || now <= from {
        return 1.0;
    }
    let left = 1.0 - (now - from) as f32 / FADE_MS;
    if left <= 0.0 {
        0.0
    } else {
        left * left * (3.0 - 2.0 * left)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Skeleton {
    pub parents: Vec<i16>,
    pub touched: [i32; TOUCHED_BONES],
}

impl Skeleton {
    #[inline]
    pub fn hips(&self) -> i32 {
        self.touched[0]
    }
    #[inline]
    pub fn upper(&self, side: usize) -> i32 {
        self.touched[1 + side * 3]
    }
    #[inline]
    pub fn shin(&self, side: usize) -> i32 {
        self.touched[2 + side * 3]
    }
    #[inline]
    pub fn foot(&self, side: usize) -> i32 {
        self.touched[3 + side * 3]
    }
    pub fn below(&self, mut bone: i32, ancestor: i32) -> bool {
        for _ in 0..64 {
            if bone < 0 || (bone as usize) >= self.parents.len() {
                return false;
            }
            bone = self.parents[bone as usize] as i32;
            if bone == ancestor {
                return true;
            }
        }
        false
    }
    pub fn valid(&self) -> bool {
        let n = self.parents.len() as i32;
        for &p in &self.parents {
            let pi = p as i32;
            if pi < -1 || pi >= n {
                return false;
            }
        }
        for &b in &self.touched {
            if b < 0 || b >= n {
                return false;
            }
        }
        for side in 0..2 {
            if !self.below(self.upper(side), self.hips())
                || !self.below(self.shin(side), self.upper(side))
                || !self.below(self.foot(side), self.shin(side))
            {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub p: V3,
    pub q: Quat,
    pub scale: f32,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            p: [0.0; 3],
            q: [0.0, 0.0, 0.0, 1.0],
            scale: 1.0,
        }
    }
}

#[inline]
pub fn uniform_scale(bone: &Bone) -> Option<f32> {
    let mean = (bone.scale[0] + bone.scale[1] + bone.scale[2]) / 3.0;
    if !mean.is_finite() || !(0.5..=2.0).contains(&mean) {
        return None;
    }
    for k in 0..3 {
        if (bone.scale[k] - mean).abs() > 0.02 * mean {
            return None;
        }
    }
    Some(mean)
}

pub fn place_of(rig: &Skeleton, bones: &[Bone], bone: i32) -> Option<Place> {
    let mut chain = [0i32; 64];
    let mut n = 0usize;
    let mut b = bone;
    while b >= 0 {
        if n == chain.len() || (b as usize) >= rig.parents.len() || (b as usize) >= bones.len() {
            return None;
        }
        chain[n] = b;
        n += 1;
        b = rig.parents[b as usize] as i32;
    }
    let mut at = Place::default();
    while n > 0 {
        n -= 1;
        let joint = &bones[chain[n] as usize];
        let local = unit_rotation(joint.rotation)?;
        let scale = uniform_scale(joint)?;
        let jpos = [joint.position[0], joint.position[1], joint.position[2]];
        at.p = vadd(at.p, qrot(at.q, vmul(jpos, at.scale)));
        at.q = qmul(at.q, local);
        at.scale *= scale;
    }
    if !vfinite(at.p) {
        return None;
    }
    Some(at)
}

#[inline]
fn set_rotation(bone: &mut Bone, mut q: Quat) {
    qnorm_inplace(&mut q);
    bone.rotation = q;
}

/// Move hips and fold legs on `bones`. Returns hips drop (m) relative to upright (lifted or not),
/// or `None` if refused (leaving `bones` unchanged).
pub fn solve(rig: &Skeleton, bones: &mut [Bone], asked: Command) -> Option<f32> {
    let command = limited(asked);
    let hips = place_of(rig, bones, rig.hips())?;
    let hip_parent = rig.parents[rig.hips() as usize] as i32;
    let base = if hip_parent >= 0 {
        place_of(rig, bones, hip_parent)?
    } else {
        Place::default()
    };

    #[derive(Clone, Copy)]
    struct Limb {
        upper: Place,
        shin: Place,
        foot: Place,
        thigh: f32,
        calf: f32,
        reach: f32,
        target: V3,
    }

    let mut legs = [Limb {
        upper: Place::default(),
        shin: Place::default(),
        foot: Place::default(),
        thigh: 0.0,
        calf: 0.0,
        reach: 0.0,
        target: [0.0; 3],
    }; 2];

    let mut moved = vadd(hips.p, command.hips);
    let mut drop = 0.0f32;
    for side in 0..2 {
        let a = place_of(rig, bones, rig.upper(side))?;
        let b = place_of(rig, bones, rig.shin(side))?;
        let c = place_of(rig, bones, rig.foot(side))?;
        let thigh = vlen(vsub(b.p, a.p));
        let calf = vlen(vsub(c.p, b.p));
        if !(0.10..=1.5).contains(&thigh) || !(0.10..=1.5).contains(&calf) {
            return None;
        }
        let reach = ((thigh + calf) * LEG_STRETCH).max(vlen(vsub(c.p, a.p)).min(thigh + calf - 0.0005));
        let mut target = vadd(c.p, command.feet[side]);
        let joint = vadd(moved, vsub(a.p, hips.p));
        if command.hang > 0.0 {
            let foot = command.feet[side];
            let swing = vlimit([foot[0] - command.hips[0], foot[1] - command.hips[1], 0.0], MAX_SWING);
            let rest = [
                (c.p[0] - a.p[0]) * 0.35 + swing[0],
                (c.p[1] - a.p[1]) * 0.35 + swing[1] + if side != 0 { 0.05 } else { 0.0 },
                0.0,
            ];
            let most = (thigh + calf) * if side != 0 { 0.94 } else { 0.975 };
            let down = (most * most - rest[0] * rest[0] - rest[1] * rest[1])
                .max(0.25 * most * most)
                .sqrt();
            let loose = [
                joint[0] + rest[0],
                joint[1] + rest[1],
                (joint[2] - down).max(c.p[2] + 0.06),
            ];
            target = vadd(target, vmul(vsub(loose, target), command.hang));
        }
        let across = (joint[0] - target[0]).hypot(joint[1] - target[1]);
        let tall = (reach * reach - across * across).max(0.09 * reach * reach).sqrt();
        drop = drop.max(joint[2] - target[2] - tall);
        legs[side] = Limb {
            upper: a,
            shin: b,
            foot: c,
            thigh,
            calf,
            reach,
            target,
        };
    }
    let sunk = lift_of(&command) - command.hips[2];
    drop = drop.min((MAX_HIP_DROP - sunk).max(0.0));
    moved[2] -= drop;

    let mut was = [Bone::default(); TOUCHED_BONES];
    for i in 0..TOUCHED_BONES {
        was[i] = bones[rig.touched[i] as usize];
    }
    let restore_was = |bones: &mut [Bone]| {
        for i in 0..TOUCHED_BONES {
            bones[rig.touched[i] as usize] = was[i];
        }
    };

    let local = vmul(qrot(qinv(base.q), vsub(moved, base.p)), 1.0 / base.scale);
    {
        let pelvis = &mut bones[rig.hips() as usize];
        pelvis.position[0] = local[0];
        pelvis.position[1] = local[1];
        pelvis.position[2] = local[2];
    }

    let turn = |bones: &mut [Bone], bone: i32, model: Quat| -> bool {
        let parent = rig.parents[bone as usize] as i32;
        let Some(above) = place_of(rig, bones, parent) else {
            return false;
        };
        set_rotation(&mut bones[bone as usize], qmul(qinv(above.q), model));
        true
    };

    let dip = -0.5 * TOE_DROP * command.hang;
    let toes = [dip.sin(), 0.0, 0.0, dip.cos()];
    for side in 0..2 {
        let leg = &legs[side];
        let Some(now) = place_of(rig, bones, rig.upper(side)) else {
            restore_was(bones);
            return None;
        };
        let reach = vsub(leg.target, now.p);
        let apart = vlen(reach);
        if apart < 0.05 {
            restore_was(bones);
            return None;
        }
        let toward = vmul(reach, 1.0 / apart);
        let span = apart.clamp((leg.thigh + leg.calf) * LEG_FOLD, leg.reach);
        let ankle = vadd(now.p, vmul(toward, span));
        let natural = vsub(leg.foot.p, leg.upper.p);
        let stance = vlen(natural);
        if stance < 0.05 {
            restore_was(bones);
            return None;
        }
        let mut pole = vadd(
            on_plane(vsub(leg.shin.p, leg.upper.p), vmul(natural, 1.0 / stance)),
            [0.0, 0.02, 0.0],
        );
        pole = on_plane(pole, toward);
        if vlen(pole) < 0.004 {
            pole = on_plane([0.0, 1.0, 0.0], toward);
        }
        let pole_len = vlen(pole);
        if pole_len < 0.004 {
            restore_was(bones);
            return None;
        }
        let mid = (leg.thigh * leg.thigh - leg.calf * leg.calf + span * span) / (2.0 * span);
        let bend = (leg.thigh * leg.thigh - mid * mid).max(0.0).sqrt();
        let knee = vadd(vadd(now.p, vmul(toward, mid)), vmul(pole, bend / pole_len));

        let thigh_turn = turn_between(vsub(leg.shin.p, leg.upper.p), vsub(knee, now.p));
        if !turn(bones, rig.upper(side), qmul(thigh_turn, leg.upper.q)) {
            restore_was(bones);
            return None;
        }
        let carried = qrot(thigh_turn, vsub(leg.foot.p, leg.shin.p));
        let shin_turn = qmul(turn_between(carried, vsub(ankle, knee)), thigh_turn);
        if !turn(bones, rig.shin(side), qmul(shin_turn, leg.shin.q))
            || !turn(bones, rig.foot(side), qmul(toes, leg.foot.q))
        {
            restore_was(bones);
            return None;
        }
    }
    for &b in &rig.touched {
        let bone = &bones[b as usize];
        for k in 0..4 {
            if !bone.position[k].is_finite() || !bone.rotation[k].is_finite() {
                restore_was(bones);
                return None;
            }
        }
    }
    Some(drop + sunk)
}

#[derive(Clone, Copy, Default)]
struct RetainedRecord {
    buffer: usize,
    used: bool,
    before: [Bone; TOUCHED_BONES],
    after: [Bone; TOUCHED_BONES],
}

/// 4-record undo buffer preventing double-application when REDengine reuses or copies a pose buffer.
#[derive(Clone, Default)]
pub struct Retained {
    records: [RetainedRecord; 4],
    next: usize,
}

impl Retained {
    pub fn restore(&self, rig: &Skeleton, bones: &mut [Bone]) {
        let buf_addr = bones.as_ptr() as usize;
        let mut own: Option<&RetainedRecord> = None;
        for record in &self.records {
            if !record.used {
                continue;
            }
            if record.buffer == buf_addr {
                own = Some(record);
            }
            let mut all = true;
            for i in 0..TOUCHED_BONES {
                if !bones[rig.touched[i] as usize].eq_bits(&record.after[i]) {
                    all = false;
                    break;
                }
            }
            if !all {
                continue;
            }
            for i in 0..TOUCHED_BONES {
                bones[rig.touched[i] as usize] = record.before[i];
            }
            return;
        }
        let Some(own) = own else { return };
        for i in 0..TOUCHED_BONES {
            let bone = &mut bones[rig.touched[i] as usize];
            if eq_f32x4(&bone.position, &own.after[i].position) {
                bone.position = own.before[i].position;
            }
            if eq_f32x4(&bone.rotation, &own.after[i].rotation) {
                bone.rotation = own.before[i].rotation;
            }
        }
    }

    pub fn apply(&mut self, rig: &Skeleton, bones: &mut [Bone], command: Command) -> Option<f32> {
        self.restore(rig, bones);
        let buf_addr = bones.as_ptr() as usize;
        let slot_idx = self
            .records
            .iter()
            .position(|r| r.used && r.buffer == buf_addr)
            .unwrap_or_else(|| {
                let s = self.next;
                self.next = (self.next + 1) % self.records.len();
                s
            });
        self.records[slot_idx].used = false;
        self.records[slot_idx].buffer = buf_addr;
        for i in 0..TOUCHED_BONES {
            self.records[slot_idx].before[i] = bones[rig.touched[i] as usize];
        }
        let drop = solve(rig, bones, command)?;
        for i in 0..TOUCHED_BONES {
            self.records[slot_idx].after[i] = bones[rig.touched[i] as usize];
        }
        self.records[slot_idx].used = true;
        Some(drop)
    }
}

// ------------------------------------------------------------------ wall_pose.hpp

#[derive(Clone, Copy, Debug, Default)]
pub struct WallCommand {
    pub point: V3,
    pub out: V3,
    pub grip: [f32; 2],
    pub look: f32,
    pub effort: f32,
}

impl WallCommand {
    pub fn valid(&self) -> bool {
        vfinite(self.point)
            && vlen(self.point) < 4.0
            && vfinite(self.out)
            && (vlen(self.out) - 1.0).abs() < 0.02
            && self.look.is_finite()
            && self.effort.is_finite()
            && self.grip[0].is_finite()
            && self.grip[1].is_finite()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WallRig {
    pub index: [i32; WALL_BONE_COUNT],
}

impl Default for WallRig {
    fn default() -> Self {
        Self {
            index: [-1; WALL_BONE_COUNT],
        }
    }
}

impl WallRig {
    pub fn find(&mut self, mut get: impl FnMut(&str) -> i32) {
        for (i, name) in WALL_BONE_NAMES.iter().enumerate() {
            self.index[i] = get(name);
        }
    }

    pub fn valid(&self, rig: &Skeleton) -> bool {
        let n = rig.parents.len() as i32;
        for i in 0..WALL_BONE_COUNT {
            if self.index[i] < 0 && (10..34).contains(&i) {
                continue;
            }
            if self.index[i] < 0 || self.index[i] >= n {
                return false;
            }
            if (10..34).contains(&i) && !rig.below(self.index[i], self.index[if i < 22 { 5 } else { 9 }]) {
                return false;
            }
        }
        for i in 2..10 {
            let parent_slot = if i == 2 || i == 6 { 1 } else { i - 1 };
            if !rig.below(self.index[i], self.index[parent_slot]) {
                return false;
            }
        }
        rig.below(self.index[0], self.index[1]) && rig.below(self.index[1], self.index[34])
    }
}

#[inline]
fn wall_unit(v: V3, fallback: V3) -> V3 {
    let l = vlen(v);
    if l > 0.0001 {
        vmul(v, 1.0 / l)
    } else {
        fallback
    }
}

#[inline]
fn wall_frame(x: V3, z: V3) -> Quat {
    let q = turn_between([1.0, 0.0, 0.0], x);
    let current = qrot(q, [0.0, 0.0, 1.0]);
    let a = 0.5 * vdot(x, vcross(current, z)).atan2(vdot(current, z));
    let roll = [a.sin(), 0.0, 0.0, a.cos()];
    qmul(q, roll)
}

#[inline]
fn wall_wrist(mut q: Quat) -> Quat {
    if q[3] < 0.0 {
        for k in &mut q {
            *k = -*k;
        }
    }
    let half = q[0].atan2(q[3]);
    let undo = [-half.sin(), 0.0, 0.0, half.cos()];
    let mut swing = qmul(q, undo);
    const MAX_HALF: f32 = 0.49;
    if swing[3] < MAX_HALF.cos() {
        let k = MAX_HALF.sin() / swing[1].hypot(swing[2]).max(0.0001);
        swing = [0.0, swing[1] * k, swing[2] * k, MAX_HALF.cos()];
    }
    let t = half.clamp(-0.77, 0.77);
    let twist = [t.sin(), 0.0, 0.0, t.cos()];
    qmul(swing, twist)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WallArm {
    pub arm: Quat,
    pub fore: Quat,
    pub hand: Quat,
    pub gap: f32,
    pub valid: bool,
}

#[inline]
pub fn wall_palm(sign: f32) -> V3 {
    [-sign * 0.080, 0.0, sign * 0.023]
}

#[inline]
pub fn wall_least_span(l: f32, r: f32) -> f32 {
    (l * l + r * r + 2.0 * l * r * 2.43f32.cos()).sqrt()
}

pub fn wall_arm(shoulder: V3, contact: V3, out: V3, right: V3, sign: f32, l: f32, r: f32) -> WallArm {
    let mut result = WallArm::default();
    let exterior = vmul(right, sign);
    let local_palm = wall_palm(sign);
    let fingers = wall_unit(on_plane(vsub(UP, vmul(exterior, 0.58)), out), vmul(exterior, -1.0));
    let mut palm = vadd(vmul(fingers, 0.080), vmul(vcross(fingers, out), 0.023 * sign));
    let min_span = wall_least_span(l, r);

    for _ in 0..4 {
        let delta = vsub(vsub(contact, palm), shoulder);
        let d = vlen(delta);
        if d < 0.01 {
            return WallArm::default();
        }
        let dir = vmul(delta, 1.0 / d);
        let span = d.clamp(min_span, 0.985 * (l + r));
        let target = vmul(dir, span);
        let pole = wall_unit(
            on_plane(vsub(vsub(vmul(exterior, 0.82), UP), vmul(out, 0.25)), dir),
            wall_unit(on_plane(exterior, dir), [0.0; 3]),
        );
        if vlen(pole) < 0.5 {
            return WallArm::default();
        }
        let mid = (l * l - r * r + span * span) / (2.0 * span);
        let elbow = vadd(vmul(dir, mid), vmul(pole, (l * l - mid * mid).max(0.0).sqrt()));
        let upper = vmul(elbow, 1.0 / l);
        let fore = vmul(vsub(target, elbow), 1.0 / r);
        let z = wall_unit(vcross(fore, upper), [0.0; 3]);
        if vlen(z) < 0.5 {
            return WallArm::default();
        }
        result.arm = wall_frame(vmul(upper, -sign), z);
        let angle = -0.5 * vdot(upper, fore).clamp(-1.0, 1.0).acos();
        result.fore = [0.0, 0.0, angle.sin(), angle.cos()];
        let fore_world = qmul(result.arm, result.fore);
        let distal = wall_unit(on_plane(vadd(fore, vmul(fingers, 0.65)), out), fingers);
        let hand_world = wall_frame(vmul(distal, -sign), vcross(distal, out));
        result.hand = wall_wrist(qmul(qinv(fore_world), hand_world));
        let wrist = qmul(fore_world, result.hand);
        palm = qrot(wrist, local_palm);
        result.gap = vlen(vsub(vadd(target, palm), vsub(contact, shoulder)));
    }
    result.valid = true;
    result
}

pub fn wall_place(
    shoulder: V3,
    cmd: &WallCommand,
    right: V3,
    sign: f32,
    l: f32,
    r: f32,
    wanted: f32,
) -> f32 {
    let missing = |at: f32| {
        let arm = wall_arm(shoulder, vadd(cmd.point, vmul(cmd.out, at)), cmd.out, right, sign, l, r);
        if arm.valid { arm.gap } else { 1.0 }
    };
    const TOUCH: f32 = 0.008;
    const STEP: f32 = 0.03;
    if missing(wanted) <= TOUCH {
        return wanted;
    }
    let mut best = wanted;
    let mut shift = 1.0f32;
    for way in [1.0f32, -1.0] {
        let limit = if way > 0.0 { 0.18 } else { 0.09 };
        let mut d = STEP;
        while d <= limit + 0.001 {
            if missing(wanted + way * d) <= TOUCH {
                let mut no = d - STEP;
                let mut yes = d;
                for _ in 0..5 {
                    let mid = (no + yes) * 0.5;
                    if missing(wanted + way * mid) <= TOUCH {
                        yes = mid;
                    } else {
                        no = mid;
                    }
                }
                if yes < shift {
                    shift = yes;
                    best = wanted + way * yes;
                }
                break;
            }
            d += STEP;
        }
    }
    best
}

#[derive(Clone, Copy)]
struct WallFrame {
    used: bool,
    before: [Quat; WALL_BONE_COUNT],
    after: [Quat; WALL_BONE_COUNT],
}

impl Default for WallFrame {
    fn default() -> Self {
        Self {
            used: false,
            before: [[0.0, 0.0, 0.0, 1.0]; WALL_BONE_COUNT],
            after: [[0.0, 0.0, 0.0, 1.0]; WALL_BONE_COUNT],
        }
    }
}

#[derive(Clone, Default)]
pub struct WallMemory {
    history: [WallFrame; 4],
    cursor: usize,
}

impl WallMemory {
    pub fn restore(&self, wall: &WallRig, bones: &mut [Bone]) {
        let hlen = self.history.len();
        for i in 0..WALL_BONE_COUNT {
            if wall.index[i] < 0 {
                continue;
            }
            let rot = &mut bones[wall.index[i] as usize].rotation;
            for n in 1..=hlen {
                let f = &self.history[(self.cursor + hlen - n) % hlen];
                if f.used && eq_f32x4(rot, &f.after[i]) {
                    *rot = f.before[i];
                    break;
                }
            }
        }
    }

    pub fn apply(
        &mut self,
        rig: &Skeleton,
        wall: &WallRig,
        bones: &mut [Bone],
        cmd: &WallCommand,
        weight: f32,
    ) -> [f32; 2] {
        let mut gaps = [-1.0f32, -1.0];
        if !cmd.valid() || !wall.valid(rig) {
            return gaps;
        }
        self.restore(wall, bones);
        let hlen = self.history.len();
        let fi = self.cursor % hlen;
        self.cursor = self.cursor.wrapping_add(1);
        self.history[fi].used = false;
        let id = wall.index;
        let mut before = [[0.0, 0.0, 0.0, 1.0]; WALL_BONE_COUNT];
        for i in 0..WALL_BONE_COUNT {
            if id[i] >= 0 {
                before[i] = bones[id[i] as usize].rotation;
            }
        }
        self.history[fi].before = before;

        let turn = |bones: &mut [Bone], i: usize, world: Quat, t: f32| {
            let parent_idx = rig.parents[id[i] as usize] as i32;
            let Some(parent) = place_of(rig, bones, parent_idx) else {
                return;
            };
            let q = qmul(qinv(parent.q), world);
            if unit_rotation(q).is_none() {
                return;
            }
            bones[id[i] as usize].rotation = qblend(before[i], q, t.clamp(0.0, 1.0));
        };

        let effort = cmd.effort.clamp(0.0, 1.0);
        if let (Some(spine), Some(chest)) = (place_of(rig, bones, id[34]), place_of(rig, bones, id[1])) {
            let upright = [0.026 * effort, 0.08 + 0.16 * effort, 1.0];
            let straighten = turn_between(vsub(chest.p, spine.p), upright);
            let amount = (0.32 / straighten[3].clamp(0.0, 1.0).acos().max(0.01)).min(1.0);
            turn(
                bones,
                34,
                qmul(straighten, spine.q),
                amount * weight * ease(cmd.look * 2.0 + cmd.grip[0] + cmd.grip[1]),
            );
        }

        if let (Some(ls), Some(rs), Some(pivot)) = (
            place_of(rig, bones, id[3]),
            place_of(rig, bones, id[7]),
            place_of(rig, bones, id[34]),
        ) {
            let across = vsub(rs.p, ls.p);
            let mid = vmul(vadd(ls.p, rs.p), 0.5);
            let toward = vsub(vadd(cmd.point, vmul(cmd.out, 0.32)), mid);
            let facing = across[0] * toward[1] - across[1] * toward[0];
            let lateral = across[0] * toward[0] + across[1] * toward[1];
            let yaw = (-lateral).atan2(facing);
            let gain = ease(toward[0].hypot(toward[1]) / 0.18) * weight * ease(cmd.grip[0] + cmd.grip[1]);
            let angle = yaw.clamp(-1.22, 1.22) * gain;
            let twist = |a: f32| [0.0, 0.0, (a * 0.5).sin(), (a * 0.5).cos()];
            turn(bones, 34, qmul(twist(angle * 0.55), pivot.q), 1.0);
            if let Some(thorax) = place_of(rig, bones, id[1]) {
                turn(bones, 1, qmul(twist(angle * 0.45), thorax.q), 1.0);
            }
        }

        if let Some(head) = place_of(rig, bones, id[0]) {
            let aim = vsub(cmd.point, head.p);
            let pitch = aim[2].atan2(aim[0].hypot(aim[1]).max(0.10)).clamp(-0.63, 0.12);
            let gaze = [aim[0].clamp(-0.20, 0.20), pitch.cos(), pitch.sin()];
            let tilt = turn_between([0.0, 1.0, 0.0], gaze);
            turn(bones, 0, qmul(tilt, head.q), cmd.look * weight);
        }

        let (Some(a), Some(b)) = (place_of(rig, bones, id[3]), place_of(rig, bones, id[7])) else {
            for i in 0..WALL_BONE_COUNT {
                if id[i] >= 0 {
                    self.history[fi].after[i] = bones[id[i] as usize].rotation;
                }
            }
            self.history[fi].used = true;
            return gaps;
        };
        let shoulder_span = vlen(vsub(b.p, a.p));
        if shoulder_span < 0.1 {
            for i in 0..WALL_BONE_COUNT {
                if id[i] >= 0 {
                    self.history[fi].after[i] = bones[id[i] as usize].rotation;
                }
            }
            self.history[fi].used = true;
            return gaps;
        }
        let right = vmul(vsub(b.p, a.p), 1.0 / shoulder_span);
        let mut first_hand = 0.0f32;
        let mut first_grip = 0.0f32;

        for side in 0..2 {
            let mut g = (cmd.grip[side] * weight).clamp(0.0, 1.0);
            if g <= 0.0 {
                continue;
            }
            let j = 2 + side * 4;
            let sign = if side != 0 { 1.0 } else { -1.0 };
            let (Some(shoulder), Some(origin)) = (place_of(rig, bones, id[j]), place_of(rig, bones, id[j + 1])) else {
                continue;
            };
            let reach = vsub(origin.p, shoulder.p);
            let shrug = turn_between(reach, vadd(reach, [0.0, 0.028 + 0.027 * effort, 0.024 * effort]));
            turn(bones, j, qmul(shrug, shoulder.q), g);

            let (Some(u), Some(e), Some(h)) = (
                place_of(rig, bones, id[j + 1]),
                place_of(rig, bones, id[j + 2]),
                place_of(rig, bones, id[j + 3]),
            ) else {
                continue;
            };
            let l = vlen(vsub(e.p, u.p));
            let r = vlen(vsub(h.p, e.p));
            if !(0.12..=0.65).contains(&l) || !(0.12..=0.65).contains(&r) {
                continue;
            }
            let wanted = if side != 0 {
                0.108f32.max((first_hand + 0.095) * first_grip)
            } else {
                0.0
            };
            let place = wall_place(u.p, cmd, right, sign, l, r, wanted);
            if side == 0 {
                first_hand = place;
                first_grip = ease(g);
            }
            let contact = vadd(cmd.point, vmul(cmd.out, place));
            let arm = wall_arm(u.p, contact, cmd.out, right, sign, l, r);
            if !arm.valid {
                continue;
            }
            let reachable = 1.0 - ease((arm.gap - 0.025) / 0.055);
            g *= reachable;
            if g <= 0.0 {
                continue;
            }
            let Some(parent) = place_of(rig, bones, rig.parents[id[j + 1] as usize] as i32) else {
                continue;
            };
            let local = [qmul(qinv(parent.q), arm.arm), arm.fore, arm.hand];
            for n in 0..3 {
                let i = j + 1 + n;
                bones[id[i] as usize].rotation = qblend(before[i], local[n], g);
            }
            let close = ease((g - 0.66) / 0.34);
            for n in 0..12 {
                let i = 10 + 12 * side + n;
                if id[i] < 0 {
                    continue;
                }
                let base_ang = match n % 3 {
                    0 => 0.97,
                    1 => 1.25,
                    _ => 0.68,
                };
                let angle = -0.5 * base_ang - 0.025 * (n / 3) as f32;
                let mut goal = [0.0, 0.0, angle.sin(), angle.cos()];
                if n % 3 == 0 {
                    let spread = 0.032 * ((n / 3) as f32 - 1.5) * sign;
                    let fan = [0.0, spread.sin(), 0.0, spread.cos()];
                    goal = qmul(fan, goal);
                }
                bones[id[i] as usize].rotation = qblend(before[i], goal, close);
            }
            if let Some(actual) = place_of(rig, bones, id[j + 3]) {
                if reachable > 0.5 {
                    gaps[side] = vlen(vsub(vadd(actual.p, qrot(actual.q, wall_palm(sign))), contact));
                }
            }
        }
        for i in 0..WALL_BONE_COUNT {
            if id[i] >= 0 {
                self.history[fi].after[i] = bones[id[i] as usize].rotation;
            }
        }
        self.history[fi].used = true;
        gaps
    }
}

// ------------------------------------------------------------------ body_steps.lua (pure math 1:1)

pub const STEPS_START: f32 = 0.17;
pub const STEPS_HOME: f32 = 0.05;
pub const STEPS_CLOSE: f32 = 0.06;
pub const STEPS_STRIDE: f32 = 0.40;
pub const STEPS_SHORT: f32 = 0.04;
pub const STEPS_TIME: f64 = 0.27;
pub const STEPS_FAST: f64 = 0.19;
pub const STEPS_RISE: f32 = 0.07;
pub const STEPS_WAIT: f64 = 0.06;
pub const STEPS_RETRY: f64 = 0.15;
pub const STEPS_REACH: f32 = 0.54;
pub const STEPS_LIFT_FREE: f32 = 0.05;
pub const STEPS_LIFT_MAX: f32 = 0.50;
pub const STEPS_LIFT_SPEED: f32 = 0.50;
pub const STEPS_LOWER_SPEED: f32 = 1.00;
pub const STEPS_AIR_SPEED: f32 = 1.10;
pub const STEPS_HANG_FROM: f32 = 0.04;
pub const STEPS_HANG_TO: f32 = 0.28;

#[derive(Clone, Copy, Debug)]
struct StepSwing {
    foot: usize,
    from: [f32; 2],
    to: [f32; 2],
    at: f64,
    time: f64,
    rise: f32,
}

#[derive(Clone, Debug)]
pub struct BodySteps {
    pub at: f64,
    pub rest_at: f64,
    pub feet: [[f32; 3]; 2],
    pub lift: f32,
    pub hang: f32,
    pub speed: f32,
    pub dip: f32,
    pub last: usize,
    pub taken: u32,
    pub highest: f32,
    pub blocked: bool,
    pub home: bool,
    pub landed: Option<f32>,
    swing: Option<StepSwing>,
}

impl BodySteps {
    pub fn new(now: f64) -> Self {
        Self {
            at: now,
            rest_at: now,
            feet: [[0.0; 3]; 2],
            lift: 0.0,
            hang: 0.0,
            speed: 0.0,
            dip: 0.0,
            last: 0,
            taken: 0,
            highest: 0.0,
            blocked: false,
            home: false,
            landed: None,
            swing: None,
        }
    }

    #[inline]
    pub fn center(&self) -> [f32; 2] {
        [
            (self.feet[0][0] + self.feet[1][0]) * 0.5,
            (self.feet[0][1] + self.feet[1][1]) * 0.5,
        ]
    }

    #[inline]
    pub fn still(&self) -> bool {
        self.swing.is_none()
            && self.lift <= 0.0
            && self.dip <= 0.002
            && self.feet[0][0].hypot(self.feet[0][1]) < 0.01
            && self.feet[1][0].hypot(self.feet[1][1]) < 0.01
    }

    pub fn shift(&mut self, move_xy: [f32; 2]) {
        for f in &mut self.feet {
            f[0] -= move_xy[0];
            f[1] -= move_xy[1];
        }
        if let Some(ref mut sw) = self.swing {
            sw.from[0] -= move_xy[0];
            sw.from[1] -= move_xy[1];
            sw.to[0] -= move_xy[0];
            sw.to[1] -= move_xy[1];
        }
    }

    fn bounded(v: [f32; 2], most: f32) -> [f32; 2] {
        let n = v[0].hypot(v[1]);
        if n <= most {
            v
        } else {
            [v[0] * most / n, v[1] * most / n]
        }
    }

    fn first_foot(across: f32, ahead: f32, last: usize) -> usize {
        if across.abs() > ahead.abs() * 1.2 {
            if across > 0.0 { 1 } else { 0 }
        } else {
            1 - last
        }
    }

    fn begin(
        &mut self,
        foot: usize,
        goal: [f32; 2],
        far: f32,
        now: f64,
        clear: &mut Option<&mut dyn FnMut([f32; 2], [f32; 2]) -> bool>,
    ) -> bool {
        let from = [self.feet[foot][0], self.feet[foot][1]];
        let step = Self::bounded([goal[0] - from[0], goal[1] - from[1]], STEPS_STRIDE);
        for share in [1.0f32, 0.5] {
            let to = Self::bounded([from[0] + step[0] * share, from[1] + step[1] * share], STEPS_REACH);
            let span = (to[0] - from[0]).hypot(to[1] - from[1]);
            if span < STEPS_SHORT {
                break;
            }
            let ok = match clear.as_mut() {
                Some(f) => f(from, to),
                None => true,
            };
            if ok {
                self.swing = Some(StepSwing {
                    foot,
                    from,
                    to,
                    at: now,
                    time: if far > 0.30 { STEPS_FAST } else { STEPS_TIME },
                    rise: STEPS_RISE * (span / 0.20).clamp(0.4, 1.2),
                });
                self.blocked = false;
                self.taken += 1;
                self.last = foot;
                return true;
            }
        }
        self.blocked = true;
        self.rest_at = now + STEPS_RETRY - STEPS_WAIT;
        false
    }

    pub fn update(
        &mut self,
        now: f64,
        want: [f32; 2],
        up: Option<f32>,
        right: [f32; 2],
        ahead: [f32; 2],
        mut clear: Option<&mut dyn FnMut([f32; 2], [f32; 2]) -> bool>,
    ) {
        let dt = ((now - self.at) as f32).clamp(0.0, 0.10);
        self.at = now;
        self.landed = None;
        self.dip *= (-dt / 0.16).exp();
        if self.dip < 0.002 {
            self.dip = 0.0;
        }

        if let Some(up_val) = up {
            let goal = (up_val - STEPS_LIFT_FREE).clamp(0.0, STEPS_LIFT_MAX);
            let step = (goal - self.lift) * (1.0 - (-dt / 0.09).exp());
            self.lift = (self.lift + step.clamp(-STEPS_LOWER_SPEED * dt, STEPS_LIFT_SPEED * dt))
                .clamp(0.0, STEPS_LIFT_MAX);
            if goal == 0.0 && self.lift < 0.004 {
                self.lift = 0.0;
            }
            self.speed = 0.0;
        } else if self.lift > 0.0 {
            self.speed += 9.81 * dt;
            self.lift -= self.speed * dt;
            if self.lift <= 0.0 {
                self.landed = Some(self.highest);
                self.lift = 0.0;
                self.speed = 0.0;
                self.dip = (0.04 + self.highest * 0.35).clamp(0.0, 0.22);
                self.rest_at = now + 0.10;
            }
        }
        self.highest = if self.lift > 0.0 {
            self.highest.max(self.lift)
        } else {
            0.0
        };
        self.hang = ease((self.lift - STEPS_HANG_FROM) / (STEPS_HANG_TO - STEPS_HANG_FROM));

        if self.lift > 0.02 {
            self.swing = None;
            self.blocked = false;
            let goal = Self::bounded(want, STEPS_REACH);
            for p in &mut self.feet {
                let k = 1.0 - (-dt / 0.16).exp();
                let step = Self::bounded([(goal[0] - p[0]) * k, (goal[1] - p[1]) * k], STEPS_AIR_SPEED * dt);
                p[0] += step[0];
                p[1] += step[1];
                p[2] = 0.0;
            }
        } else if let Some(sw) = self.swing {
            let s = (((now - sw.at) / sw.time) as f32).clamp(0.0, 1.0);
            let k = ease(s);
            let p = &mut self.feet[sw.foot];
            p[0] = sw.from[0] + (sw.to[0] - sw.from[0]) * k;
            p[1] = sw.from[1] + (sw.to[1] - sw.from[1]) * k;
            p[2] = sw.rise * (core::f32::consts::PI * s).sin();
            if s >= 1.0 {
                p[2] = 0.0;
                self.swing = None;
                self.rest_at = now;
            }
        } else if now - self.rest_at >= STEPS_WAIT {
            let c = self.center();
            let lean = [want[0] - c[0], want[1] - c[1]];
            let far = lean[0].hypot(lean[1]);
            let apart = (self.feet[0][0] - self.feet[1][0]).hypot(self.feet[0][1] - self.feet[1][1]);
            let thresh = if self.home { STEPS_HOME } else { STEPS_START };
            if far >= thresh {
                let foot = if apart > STEPS_CLOSE {
                    1 - self.last
                } else {
                    Self::first_foot(
                        lean[0] * right[0] + lean[1] * right[1],
                        lean[0] * ahead[0] + lean[1] * ahead[1],
                        self.last,
                    )
                };
                self.begin(foot, want, far, now, &mut clear);
            } else if apart > STEPS_CLOSE {
                let other = [self.feet[self.last][0], self.feet[self.last][1]];
                if !self.begin(1 - self.last, other, far, now, &mut clear) {
                    self.last = 1 - self.last;
                }
            } else {
                self.blocked = false;
                if self.home {
                    let k = (-dt / 0.10).exp();
                    self.feet[0][0] *= k;
                    self.feet[0][1] *= k;
                    self.feet[1][0] *= k;
                    self.feet[1][1] *= k;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_limits_match_body_pose_test() {
        let one = limited(Command {
            hips: [0.0, 0.0, 0.5],
            feet: [[0.0, 0.0, 0.5], [0.0, 0.0, 0.0]],
            hang: 1.0,
        });
        assert_eq!(one.feet[0][2], MAX_FOOT_LIFT);
        assert_eq!(one.hips[2], 0.0);
        assert_eq!(one.hang, 0.0);

        let high = limited(Command {
            hips: [0.0, 0.0, 3.0],
            feet: [[0.0, 0.0, 3.0], [0.0, 0.0, 3.0]],
            hang: 4.0,
        });
        assert_eq!(high.hips[2], MAX_LIFT);
        assert_eq!(high.feet[0][2], MAX_LIFT);
        assert_eq!(high.hang, 1.0);

        let walked = limited(Command {
            hips: [0.9, 0.0, 0.0],
            feet: [[0.5, 0.0, 0.0], [0.5, 0.0, 0.0]],
            hang: 0.0,
        });
        assert!((walked.hips[0] - 0.8).abs() < 1e-4);
    }

    #[test]
    fn fade_timings_match_upstream() {
        assert_eq!(fade(1000, 990, 0), 1.0);
        assert_eq!(fade(1250, 990, 0), 1.0);
        assert!(fade(1400, 1000, 0) < 1.0);
        assert_eq!(fade(1600, 1000, 0), 0.0);
        assert!(fade(1100, 1000, 1000) < 0.6);
        assert_eq!(fade(1200, 1000, 1000), 0.0);
    }

    #[test]
    fn body_steps_stride_lift_and_land() {
        let mut s = BodySteps::new(0.0);
        // Push past START -> takes a step and lands both feet
        for i in 1..=20 {
            let t = i as f64 * 0.05;
            s.update(t, [0.35, 0.0], None, [1.0, 0.0], [0.0, 1.0], None);
        }
        assert!(s.taken >= 1);
        assert!(s.center()[0] > 0.15);

        // Lift then drop -> records landing height and dip
        for i in 21..=40 {
            let t = i as f64 * 0.05;
            s.update(t, [0.35, 0.0], Some(0.35), [1.0, 0.0], [0.0, 1.0], None);
        }
        assert!(s.lift > 0.20 && s.hang > 0.5);
        let mut landed = None;
        let mut peak_dip = 0.0f32;
        for i in 41..=65 {
            let t = i as f64 * 0.05;
            s.update(t, [0.35, 0.0], None, [1.0, 0.0], [0.0, 1.0], None);
            if s.landed.is_some() {
                landed = s.landed;
            }
            peak_dip = peak_dip.max(s.dip);
        }
        assert!(landed.is_some_and(|h| h > 0.20));
        assert!(peak_dip > 0.05);
    }
}
