//! PER-WEAPON 6-DOF GRIP ALIGNMENT (VR, both hands + dual-wield + global firearm trim):
//!
//! - Layer 1 (Controller / Global Firearm Trim): symmetric gun-local `[pitch, yaw, roll]` degrees and
//!   `[side, fwd, up]` meters applied to all firearms (classes 1..=4) in both hands, mirrored on left hand,
//!   without disturbing bare-hand or melee calibration.
//! - Layer 2 (Per-Weapon 6-DOF): independent Right (`side = 1`) and Left (`side = 0`, single left-handed OR
//!   dual-wield!) weapon rotation (stored in bone-local `[p, y, r]` for backwards compatibility with
//!   `weapon_wrist_defaults.json`, edited in intuitive gun-local `[pitch, yaw, roll]`) plus gun-local 3D
//!   grip pivot offset `[side, fwd, up]` meters so each weapon's handle sits squarely in the controller palm.
//! - Left-hand weapon parity: compensates the baked 6.0 deg pitch asymmetry between `kWristBase` right (-21)
//!   and left (-15) whenever a weapon is held in the left hand, so dual-wield pistols point parallel.
//! - Live bare-gun world frame publication (`note_bare_gun_world` / `bare_gun_world`): lets `cvr-ffi`
//!   compare any weapon's live `GetMuzzleSlotWorldTransform()` against the bare hand frame completely
//!   independently of headset hardware or OpenXR Simulator pitch shims.
use super::recoil::{Q_BONE_TO_GUN_L, Q_BONE_TO_GUN_R};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

type Q = [f32; 4];
type V3 = [f32; 3];

const ID: Q = [0.0, 0.0, 0.0, 1.0];
const ONE_BITS: u32 = 0x3F80_0000;

/// Baked `kWristBase` pitch difference between Right (-21 deg) and Left (-15 deg) hands: bare Left barrel
/// sits 6.0 deg lower than Right at identical controller poses, so left-held weapons get +6.0 deg gun pitch.
pub const LEFT_HAND_PARITY_PITCH_DEG: f32 = 6.0;

struct HandSlot {
    /// Per-weapon bone-local rotation quaternion (from stored `[p, y, r]` degrees).
    delta: [AtomicU32; 4],
    /// Per-weapon gun-local 3D grip offset in meters (`[+X right, +Y barrel fwd, +Z gun up]`).
    offset: [AtomicU32; 3],
    /// True when this hand holds a weapon with an active grip profile.
    active: AtomicBool,
    /// True when this hand holds a firearm (classes 1..=4) so Global Firearm Trim applies.
    is_firearm: AtomicBool,
}

impl HandSlot {
    const fn new() -> Self {
        Self {
            delta: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(ONE_BITS)],
            offset: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
            active: AtomicBool::new(false),
            is_firearm: AtomicBool::new(false),
        }
    }
    fn store(&self, active: bool, is_firearm: bool, q: Q, offset_m: V3) {
        for (slot, v) in self.delta.iter().zip(q) {
            slot.store(v.to_bits(), Relaxed);
        }
        for (slot, v) in self.offset.iter().zip(offset_m) {
            slot.store(v.to_bits(), Relaxed);
        }
        self.is_firearm.store(is_firearm, Relaxed);
        self.active.store(active, Relaxed);
    }
    fn load_delta(&self) -> Q {
        core::array::from_fn(|i| f32::from_bits(self.delta[i].load(Relaxed)))
    }
    fn load_offset(&self) -> V3 {
        core::array::from_fn(|i| f32::from_bits(self.offset[i].load(Relaxed)))
    }
}

/// Index 0 = Left hand, Index 1 = Right hand.
static HANDS: [HandSlot; 2] = [HandSlot::new(), HandSlot::new()];

/// Global symmetric firearm trim in gun-local space: `[pitch_deg, yaw_deg, roll_deg, side_m, fwd_m, up_m]`.
static GLOBAL_ROT_DEG: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
static GLOBAL_OFF_M: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
static GLOBAL_ON: AtomicBool = AtomicBool::new(false);

/// Latest bare-hand gun-frame world quaternion (before `weapon_wrist` turn) per hand [0=L, 1=R].
static BARE_GUN_WORLD: [[AtomicU32; 4]; 2] = [
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(ONE_BITS)],
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(ONE_BITS)],
];
static BARE_GUN_VALID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// SetVRHandOffset's quaternion of (pitch, yaw, roll) degrees in bone-local XYZ convention.
pub fn quat_of(pitch: f32, yaw: f32, roll: f32) -> Q {
    let d2r = 0.017_453_292_52f32 * 0.5;
    let (cp, sp) = ((pitch * d2r).cos(), (pitch * d2r).sin());
    let (cy, sy) = ((yaw * d2r).cos(), (yaw * d2r).sin());
    let (cr, sr) = ((roll * d2r).cos(), (roll * d2r).sin());
    [
        sp * cy * cr + cp * sy * sr,
        cp * sy * cr - sp * cy * sr,
        cp * cy * sr + sp * sy * cr,
        cp * cy * cr - sp * sy * sr,
    ]
}

fn qmul(a: &Q, b: &Q) -> Q {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn qconj(q: &Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}

fn qnorm(mut q: Q) -> Q {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 1e-6 {
        for v in &mut q {
            *v /= n;
        }
        q
    } else {
        ID
    }
}

/// Build a gun-local rotation quaternion from intuitive gun axes:
/// - `gun_pitch_deg`: muzzle UP (`+X_gun` right-hand rule)
/// - `gun_yaw_deg`: muzzle LEFT (`+Z_gun` right-hand rule)
/// - `gun_roll_deg`: cant RIGHT / CW (`+Y_gun` right-hand rule)
pub fn gun_quat_of(gun_pitch_deg: f32, gun_yaw_deg: f32, gun_roll_deg: f32) -> Q {
    let d2r = 0.017_453_292_52f32 * 0.5;
    let qp = [(gun_pitch_deg * d2r).sin(), 0.0, 0.0, (gun_pitch_deg * d2r).cos()];
    let qy = [0.0, 0.0, (gun_yaw_deg * d2r).sin(), (gun_yaw_deg * d2r).cos()];
    let qr = [0.0, (gun_roll_deg * d2r).sin(), 0.0, (gun_roll_deg * d2r).cos()];
    qnorm(qmul(&qy, &qmul(&qp, &qr)))
}

/// Convert a gun-local rotation into the hand bone's local space (`Q_BONE_TO_GUN * q_gun * conj(Q_BONE_TO_GUN)`).
pub fn gun_rot_to_bone(q_gun: Q, left_hand: bool) -> Q {
    let b2g = if left_hand { Q_BONE_TO_GUN_L } else { Q_BONE_TO_GUN_R };
    qnorm(qmul(&b2g, &qmul(&q_gun, &qconj(&b2g))))
}

/// Convert legacy stored bone-local `[p, y, r]` (RightHand convention) into intuitive gun-local `[pitch, yaw, roll]`.
/// Verified: bone +X = -Y_gun (roll), bone +Y = +Z_gun (yaw), bone +Z = -X_gun (pitch).
pub fn bone_to_gun_deg(bone_pyr: [f32; 3]) -> [f32; 3] {
    [-bone_pyr[2], bone_pyr[1], -bone_pyr[0]]
}

/// Convert intuitive gun-local `[pitch, yaw, roll]` into legacy stored bone-local `[p, y, r]` (RightHand convention).
pub fn gun_to_bone_deg(gun_pyr: [f32; 3]) -> [f32; 3] {
    [-gun_pyr[2], gun_pyr[1], -gun_pyr[0]]
}

/// Legacy single-hand setter (kept for unit tests and compatibility; sets Right hand).
pub fn set_degrees(pitch: f32, yaw: f32, roll: f32) {
    set_hand(1, true, true, [pitch, yaw, roll], [0.0; 3]);
}

/// Set one hand's (`side`: 0 = Left, 1 = Right) active weapon grip turn (in legacy bone-local degrees) and
/// gun-local 3D grip offset in meters (`[+X right, +Y fwd, +Z up]`).
pub fn set_hand(side: usize, active: bool, is_firearm: bool, bone_pyr: [f32; 3], offset_m: V3) {
    if side > 1 {
        return;
    }
    let rot_ok = bone_pyr.iter().all(|v| v.is_finite());
    let off_ok = offset_m.iter().all(|v| v.is_finite());
    let has_turn = rot_ok && bone_pyr.iter().any(|&v| v != 0.0);
    let q = if active && has_turn { quat_of(bone_pyr[0], bone_pyr[1], bone_pyr[2]) } else { ID };
    let off = if active && off_ok {
        [offset_m[0].clamp(-0.15, 0.15), offset_m[1].clamp(-0.15, 0.15), offset_m[2].clamp(-0.15, 0.15)]
    } else {
        [0.0; 3]
    };
    HANDS[side].store(active, is_firearm, q, off);
}

/// Set the symmetric global firearm grip trim in gun-local coordinates:
/// `rot_deg = [pitch, yaw, roll]` (deg) and `offset_m = [side, fwd, up]` (m).
pub fn set_global_trim(rot_deg: [f32; 3], offset_m: V3) {
    let ok = rot_deg.iter().all(|v| v.is_finite()) && offset_m.iter().all(|v| v.is_finite());
    let r = if ok { [rot_deg[0].clamp(-45.0, 45.0), rot_deg[1].clamp(-45.0, 45.0), rot_deg[2].clamp(-45.0, 45.0)] } else { [0.0; 3] };
    let o = if ok { [offset_m[0].clamp(-0.10, 0.10), offset_m[1].clamp(-0.10, 0.10), offset_m[2].clamp(-0.10, 0.10)] } else { [0.0; 3] };
    let on = r.iter().any(|&v| v != 0.0) || o.iter().any(|&v| v != 0.0);
    for (s, v) in GLOBAL_ROT_DEG.iter().zip(r) {
        s.store(v.to_bits(), Relaxed);
    }
    for (s, v) in GLOBAL_OFF_M.iter().zip(o) {
        s.store(v.to_bits(), Relaxed);
    }
    GLOBAL_ON.store(on, Relaxed);
}

fn load_global_rot() -> [f32; 3] {
    core::array::from_fn(|i| f32::from_bits(GLOBAL_ROT_DEG[i].load(Relaxed)))
}

fn load_global_off() -> V3 {
    core::array::from_fn(|i| f32::from_bits(GLOBAL_OFF_M[i].load(Relaxed)))
}

/// Apply the per-weapon rotation (+ global firearm trim + left-hand parity when `side == 0`) to `wrist`.
pub fn apply_hand(side: usize, wrist: Q) -> Q {
    if side > 1 {
        return wrist;
    }
    let slot = &HANDS[side];
    if !slot.active.load(Relaxed) {
        return wrist;
    }
    let left = side == 0;
    let is_firearm = slot.is_firearm.load(Relaxed);
    // Normalize left-hand base (-15 deg -> -21 deg) BEFORE composing gun-local per-weapon + global rotations,
    // guaranteeing exact 0.0000 deg L/R mirror symmetry even under large combined pitch+yaw+roll adjustments.
    let base = if left && is_firearm {
        let q_parity = gun_rot_to_bone(gun_quat_of(LEFT_HAND_PARITY_PITCH_DEG, 0.0, 0.0), true);
        qnorm(qmul(&wrist, &q_parity))
    } else {
        wrist
    };
    let mut d = slot.load_delta();
    if is_firearm && GLOBAL_ON.load(Relaxed) {
        let g = load_global_rot();
        if g[0] != 0.0 || g[1] != 0.0 || g[2] != 0.0 {
            let q_glob = gun_rot_to_bone(
                gun_quat_of(g[0], if left { -g[1] } else { g[1] }, if left { -g[2] } else { g[2] }),
                left,
            );
            d = qnorm(qmul(&d, &q_glob));
        }
    }
    qnorm(qmul(&base, &d))
}

/// Legacy single-hand apply (Right hand).
pub fn apply(wrist: Q) -> Q {
    apply_hand(1, wrist)
}

/// Return the gun-local 3D grip translation offset in meters (`[+X right, +Y fwd, +Z up]`) for `side`
/// (`0 = Left` X-mirrored, `1 = Right`), combining per-weapon offset and global firearm trim.
pub fn offset_hand(side: usize) -> Option<V3> {
    if side > 1 {
        return None;
    }
    let slot = &HANDS[side];
    if !slot.active.load(Relaxed) {
        return None;
    }
    let left = side == 0;
    let mut off = slot.load_offset();
    if slot.is_firearm.load(Relaxed) && GLOBAL_ON.load(Relaxed) {
        let g = load_global_off();
        off[0] += g[0];
        off[1] += g[1];
        off[2] += g[2];
    }
    if left {
        off[0] = -off[0];
    }
    if off[0] == 0.0 && off[1] == 0.0 && off[2] == 0.0 {
        None
    } else {
        Some(off)
    }
}

/// Record the bare-hand gun-frame world quaternion (before `weapon_wrist` turn) from `pose_hook.rs`.
pub(crate) fn note_bare_gun_world(side: usize, q: Q) {
    if side > 1 || !q.iter().all(|v| v.is_finite()) {
        return;
    }
    for (slot, v) in BARE_GUN_WORLD[side].iter().zip(q) {
        slot.store(v.to_bits(), Relaxed);
    }
    BARE_GUN_VALID[side].store(true, Relaxed);
}

/// Read the latest bare-hand gun-frame world quaternion (before `weapon_wrist` turn) for `side` (0=L, 1=R).
pub fn bare_gun_world(side: usize) -> Option<Q> {
    if side > 1 || !BARE_GUN_VALID[side].load(Relaxed) {
        return None;
    }
    Some(core::array::from_fn(|i| f32::from_bits(BARE_GUN_WORLD[side][i].load(Relaxed))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qrot(q: &Q, v: V3) -> V3 {
        let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
        let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
        let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
        [
            v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
            v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
            v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
        ]
    }

    #[test]
    fn no_turn_leaves_the_wrist() {
        set_global_trim([0.0; 3], [0.0; 3]);
        set_hand(1, false, false, [0.0; 3], [0.0; 3]);
        let w = quat_of(10.0, -90.0, -21.0);
        assert_eq!(apply(w), w);
        set_degrees(0.0, 0.0, 10.0);
        let got = apply(quat_of(0.0, 0.0, 5.0));
        let want = quat_of(0.0, 0.0, 15.0);
        for i in 0..4 {
            assert!((got[i] - want[i]).abs() < 1e-5, "{got:?} {want:?}");
        }
        set_hand(1, false, false, [0.0; 3], [0.0; 3]);
    }

    #[test]
    fn gun_axes_and_left_right_parity_are_exact() {
        set_global_trim([0.0; 3], [0.0; 3]);
        let wr = quat_of(0.0, -90.0, -21.0);
        let wl = quat_of(-180.0, -90.0, -15.0);

        // Apply the same firearm turn to both right and left hands (e.g. Lexington [1.5, -3.0, 6.0])
        set_hand(1, true, true, [1.5, -3.0, 6.0], [0.01, 0.02, -0.005]);
        set_hand(0, true, true, [1.5, -3.0, 6.0], [0.01, 0.02, -0.005]);
        set_global_trim([4.0, 2.0, -1.0], [0.005, 0.01, 0.003]);

        let gun_r = qnorm(qmul(&apply_hand(1, wr), &Q_BONE_TO_GUN_R));
        let gun_l = qnorm(qmul(&apply_hand(0, wl), &Q_BONE_TO_GUN_L));
        let fwd_r = qrot(&gun_r, [0.0, 1.0, 0.0]);
        let fwd_l = qrot(&gun_l, [0.0, 1.0, 0.0]);
        let up_r = qrot(&gun_r, [0.0, 0.0, 1.0]);
        let up_l = qrot(&gun_l, [0.0, 0.0, 1.0]);

        // Pitch (Z component of forward) MUST match identically across R and L (zero 6 deg asymmetry!).
        assert!((fwd_r[2] - fwd_l[2]).abs() < 1e-4, "R/L pitch mismatch: fwd_r={fwd_r:?} fwd_l={fwd_l:?}");
        // Yaw (X component of forward) MUST mirror symmetrically.
        assert!((fwd_r[0] + fwd_l[0]).abs() < 1e-4, "R/L yaw mismatch: fwd_r={fwd_r:?} fwd_l={fwd_l:?}");
        // Roll (X component of up) MUST mirror symmetrically.
        assert!((up_r[0] + up_l[0]).abs() < 1e-4, "R/L roll mismatch: up_r={up_r:?} up_l={up_l:?}");

        // 3D offsets mirror X and preserve Y/Z.
        let off_r = offset_hand(1).unwrap();
        let off_l = offset_hand(0).unwrap();
        assert!((off_r[0] + off_l[0]).abs() < 1e-6);
        assert!((off_r[1] - off_l[1]).abs() < 1e-6);
        assert!((off_r[2] - off_l[2]).abs() < 1e-6);

        // Large combined gun_pyr + global trim MUST maintain exact < 1e-4 L/R mirror symmetry (parity composed first!).
        let big_bone = gun_to_bone_deg([25.0, 15.0, 15.0]);
        set_hand(1, true, true, big_bone, [0.02, -0.01, 0.015]);
        set_hand(0, true, true, big_bone, [0.02, -0.01, 0.015]);
        set_global_trim([10.0, 12.0, -8.0], [0.015, 0.02, -0.01]);
        let big_r = qnorm(qmul(&apply_hand(1, wr), &Q_BONE_TO_GUN_R));
        let big_l = qnorm(qmul(&apply_hand(0, wl), &Q_BONE_TO_GUN_L));
        let bf_r = qrot(&big_r, [0.0, 1.0, 0.0]);
        let bf_l = qrot(&big_l, [0.0, 1.0, 0.0]);
        let bu_r = qrot(&big_r, [0.0, 0.0, 1.0]);
        let bu_l = qrot(&big_l, [0.0, 0.0, 1.0]);
        assert!((bf_r[2] - bf_l[2]).abs() < 1e-4, "large R/L pitch mismatch: {bf_r:?} vs {bf_l:?}");
        assert!((bf_r[0] + bf_l[0]).abs() < 1e-4, "large R/L yaw mismatch: {bf_r:?} vs {bf_l:?}");
        assert!((bu_r[0] + bu_l[0]).abs() < 1e-4, "large R/L roll mismatch: {bu_r:?} vs {bu_l:?}");
        let big_off_r = offset_hand(1).unwrap();
        let big_off_l = offset_hand(0).unwrap();
        assert!((big_off_r[0] + big_off_l[0]).abs() < 1e-6);
        assert!((big_off_r[1] - big_off_l[1]).abs() < 1e-6);
        assert!((big_off_r[2] - big_off_l[2]).abs() < 1e-6);

        // Positive gun_pitch raises the barrel (+Z of forward increases).
        set_global_trim([0.0; 3], [0.0; 3]);
        let base_r = qnorm(qmul(&wr, &Q_BONE_TO_GUN_R));
        let base_fwd = qrot(&base_r, [0.0, 1.0, 0.0]);
        let bone_p = gun_to_bone_deg([10.0, 0.0, 0.0]);
        set_hand(1, true, true, bone_p, [0.0; 3]);
        let raised_r = qnorm(qmul(&apply_hand(1, wr), &Q_BONE_TO_GUN_R));
        let raised_fwd = qrot(&raised_r, [0.0, 1.0, 0.0]);
        assert!(raised_fwd[2] > base_fwd[2] + 0.05, "positive gun pitch must raise barrel: base={base_fwd:?} raised={raised_fwd:?}");

        set_hand(1, false, false, [0.0; 3], [0.0; 3]);
        set_hand(0, false, false, [0.0; 3], [0.0; 3]);
    }
}
