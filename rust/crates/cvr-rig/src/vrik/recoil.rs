//! Hand recoil powered by the 3D Verlet spring-damper solver (`cvr_body::weapon_recoil`).
//! Each active firearm hand (`[1]` primary weapon in hand, `[0]` dual-wield left partner gun) integrates real
//! ballistic impulse at the weapon's bore axis above the wrist/shoulder pivot across `OneHanded`, `TwoHanded`, and
//! `Stocked` profiles, returning full 3D local displacement and quaternion rotation (pitch + yaw + roll + receiver shake).
use super::reload_handoff::{clock_qpc, clock_qpc_frequency};
use super::weapon_arm::cvr_anim_weapon_in_left_hand;
use crate::vrik::gestures::now_ms;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use cvr_body::cmath::sqrt;
use cvr_body::weapon_recoil::{lookup_ballistics, HoldMode, WeaponBallistics, WeaponRecoilSim};

extern "C" {
    static mut CyberpunkVR_HandRecoil: i32;
    static mut CyberpunkVR_WeaponKickDeg: f32;
    static mut CyberpunkVR_WeaponClass: i32;
    static mut CyberpunkVR_WeaponKickDegLeft: f32;
    static mut CyberpunkVR_WeaponClassLeft: i32;
    static mut CyberpunkVR_WeaponName: [u8; 64];
    static mut CyberpunkVR_DualWieldUntil: u64;
    static mut CyberpunkVR_RecoilDownPistol: f32;
    static mut CyberpunkVR_RecoilDownRifle: f32;
    static mut CyberpunkVR_RecoilDownShotgun: f32;
    static mut CyberpunkVR_RecoilScale: f32;
    static mut CyberpunkVR_TwoHandActive: i32;
    static mut CyberpunkVR_DebugRecoilClimbDeg: f32;
    static mut CyberpunkVR_DebugRecoilShots: u64;
    static mut CyberpunkVR_DebugRecoilCm: f32;
    static mut CyberpunkVR_DebugRecoilTicks: u64;
    static mut CyberpunkVR_DebugRecoilAppliedDeg: f32;
    static mut CyberpunkVR_DebugRecoilPeakDeg: f32;
    static mut CyberpunkVR_DebugRecoilPeakDegLeft: f32;
    static mut CyberpunkVR_DebugRecoilMode: i32;
    static mut CyberpunkVR_RuntimeDiagnostics: i32;
}

/// The installed parts' factor on each gun's recoil impulse ([1] primary weapon, [0] left partner gun),
/// set by `SetVRAttachmentRecoil`, as f32 bits.
static ATTACHMENT_SCALE: [AtomicU32; 2] = [AtomicU32::new(0x3F80_0000), AtomicU32::new(0x3F80_0000)];
/// The last consumed shot's largest sampled rise per gun: sequence in high 32 bits, degrees f32 bits in low 32 bits.
static SHOT_PEAK: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
/// Whether the primary stocked weapon is currently welded to the player's shoulder pocket (updated in `solve_weapon_hand_pose`).
static STOCKED: AtomicBool = AtomicBool::new(false);
/// Aiming posture alignment in `[0.0, 1.0]` as f32 bits (1.0 = square forward).
static POSTURE_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000);
/// Most recent HoldMode used for primary gun (0=1H, 1=2H, 2=Stocked), readable for diagnostics/telemetry.
static LAST_MODE: AtomicU8 = AtomicU8::new(0);

/// RecoilSetAttachmentScale: a factor in [0, 1] (anything else is 1).
pub fn set_attachment_scale(side: i32, scale: f32) {
    if side == 0 || side == 1 {
        let v = if (0.0..=1.0).contains(&scale) { scale } else { 1.0 };
        ATTACHMENT_SCALE[side as usize].store(v.to_bits(), Ordering::Relaxed);
    }
}

/// RecoilLastShotPeak: the gun's last shot sequence (low 32 bits) and its largest sampled rise in degrees.
pub fn last_shot_peak(side: i32) -> (u32, f32) {
    let peak = if side == 0 || side == 1 { SHOT_PEAK[side as usize].load(Ordering::Relaxed) } else { 0 };
    ((peak >> 32) as u32, f32::from_bits(peak as u32))
}

/// Current VR HoldMode for the primary gun (0=OneHanded, 1=TwoHanded, 2=Stocked).
pub fn current_hold_mode() -> u8 {
    LAST_MODE.load(Ordering::Relaxed)
}

static mut LAST_SHOT_MS: f64 = 0.0;
/// One counter per gun crossing from the shot detour's thread: [1] primary weapon, [0] left partner gun.
static SHOT_SEQ: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static mut SIM: [WeaponRecoilSim; 2] = [WeaponRecoilSim::new(), WeaponRecoilSim::new()];
static mut SEEN_SEQ: [u64; 2] = [0; 2];
static mut PENDING_SHOTS: [u64; 2] = [0; 2];
static mut LAST_MS: f64 = 0.0;
/// The refractory window's last round per gun.
static mut ROUND_MS: [f64; 2] = [0.0; 2];
/// Family name storage for left partner gun (`side == 0`); primary (`side == 1`) reads `CyberpunkVR_WeaponName`.
static mut LEFT_FAMILY: [u8; 64] = [0; 64];
static mut LEFT_FAMILY_LEN: usize = 0;

/// Record the weapon family name for `side` (`0` = left partner gun, `1` = primary gun).
pub fn set_weapon_family(side: usize, name: &str) {
    if side == 0 {
        unsafe {
            let mut j = 0usize;
            for b in name.bytes() {
                if j >= 63 {
                    break;
                }
                if b.is_ascii_alphanumeric() || b == b'_' {
                    LEFT_FAMILY[j] = b.to_ascii_lowercase();
                    j += 1;
                }
            }
            LEFT_FAMILY[j] = 0;
            LEFT_FAMILY_LEN = j;
        }
    }
}

/// Read the active primary weapon's VR ballistics (used by shoulder-stock check and recoil solver).
pub unsafe fn primary_ballistics() -> WeaponBallistics {
    let raw = &*(&raw const CyberpunkVR_WeaponName);
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let name = core::str::from_utf8(&raw[..len]).unwrap_or("");
    lookup_ballistics(name, CyberpunkVR_WeaponClass)
}

unsafe fn ballistics_of(side: usize) -> WeaponBallistics {
    if side == 0 && dual_live() {
        let len = LEFT_FAMILY_LEN.min(63);
        let name = core::str::from_utf8(&LEFT_FAMILY[..len]).unwrap_or("");
        return lookup_ballistics(name, CyberpunkVR_WeaponClassLeft);
    }
    primary_ballistics()
}

/// Constant bone-local -> weapon-local (`+X right, +Y barrel fwd, +Z up`) quaternions for RightHand / LeftHand bones.
/// Verified from `g_VRWristR`/`g_VRWristL` so recoil kick, yaw/roll axes, and stock-weld work identically across
/// Simulator, Quest, Index, PSVR2, and custom wrist calibrations (independent of the 75-degree OpenXR grip pitch!).
pub(crate) const Q_BONE_TO_GUN_R: [f32; 4] = [-0.5, 0.5, 0.5, 0.5];
pub(crate) const Q_BONE_TO_GUN_L: [f32; 4] = [0.5, 0.5, -0.5, 0.5];

/// Compute the true weapon-barrel orientation quaternion (`+X right, +Y barrel forward, +Z gun up`) in model space
/// from the steered controller orientation `controller_rot` (`hm`) and the active hand's wrist quaternion.
pub(crate) fn weapon_frame(controller_rot: [f32; 4], wrist: Option<[f32; 4]>, left_hand: bool) -> [f32; 4] {
    let bone = if let Some(w) = wrist {
        let mut b = crate::math::quat_mul(&controller_rot, &w);
        crate::math::quat_norm(&mut b);
        b
    } else {
        controller_rot
    };
    let b2g = if left_hand { Q_BONE_TO_GUN_L } else { Q_BONE_TO_GUN_R };
    let mut g = crate::math::quat_mul(&bone, &b2g);
    crate::math::quat_norm(&mut g);
    g
}

/// Update shoulder-stock weld state and posture alignment from the clean, pre-recoil weapon barrel frame `gun_rot`
/// in model space, anchoring the player's shoulder pocket directly to their HMD eye origin (`view_pos_m`) in the
/// horizontal view frame (just like VR HMD-anchored stock collider, invariant to avatar vs player height).
pub unsafe fn update_posture(
    target: [f32; 3],
    gun_rot: [f32; 4],
    view_pos_m: [f32; 3],
    view_rot: [f32; 4],
    left_hand: bool,
) {
    let wpn = primary_ballistics();
    let two_hand = CyberpunkVR_TwoHandActive != 0 && !dual_live();

    // True barrel forward (+Y_gun) and HMD gaze forward (+Y_view) in model space.
    let wpn_fwd = quat_rot(&gun_rot, [0.0, 1.0, 0.0]);
    let view_fwd = quat_rot(&view_rot, [0.0, 1.0, 0.0]);

    // Posture alignment: 1.0 when barrel points broadly forward with gaze, gently softer when firing off-angle.
    let align = (wpn_fwd[0] * view_fwd[0] + wpn_fwd[1] * view_fwd[1] + wpn_fwd[2] * view_fwd[2]).clamp(-1.0, 1.0);
    let posture = ((align + 0.25) / 1.15).clamp(0.25, 1.0);
    POSTURE_BITS.store(posture.to_bits(), Ordering::Relaxed);

    if !two_hand || !wpn.has_stock || wpn.stock_len_m <= 0.01 {
        STOCKED.store(false, Ordering::Relaxed);
        return;
    }

    // Horizontal view basis (+Y fwd, +X right, +Z up) anchored at real HMD eye origin `view_pos_m`.
    // Clavicle / cheek-weld shoulder pocket sits ~15 cm lateral, ~4 cm behind eyes, ~14 cm below eye line (body-scaled).
    let ws = super::camera_math::cvr_camera_world_scale();
    let fh_len = sqrt(view_fwd[0] * view_fwd[0] + view_fwd[1] * view_fwd[1]);
    let (fx, fy) = if fh_len > 1e-5 { (view_fwd[0] / fh_len, view_fwd[1] / fh_len) } else { (0.0, 1.0) };
    let (rx, ry) = (fy, -fx);
    let side_sign = if left_hand { -1.0f32 } else { 1.0f32 };
    let wpn_up = quat_rot(&gun_rot, [0.0, 0.0, 1.0]);
    let pocket = [
        view_pos_m[0] + (rx * (side_sign * 0.15) - fx * 0.04) * ws,
        view_pos_m[1] + (ry * (side_sign * 0.15) - fy * 0.04) * ws,
        view_pos_m[2] - 0.14 * ws,
    ];
    let butt = [
        target[0] - wpn_fwd[0] * wpn.stock_len_m - wpn_up[0] * 0.03,
        target[1] - wpn_fwd[1] * wpn.stock_len_m - wpn_up[1] * 0.03,
        target[2] - wpn_fwd[2] * wpn.stock_len_m - wpn_up[2] * 0.03,
    ];
    let dx = butt[0] - pocket[0];
    let dy = butt[1] - pocket[1];
    let dz = butt[2] - pocket[2];
    let dist = sqrt(dx * dx + dy * dy + dz * dz);
    let fwd_gap = dx * fx + dy * fy;

    let was = STOCKED.load(Ordering::Relaxed);
    let now_stocked = if was {
        dist < 0.32 * ws && fwd_gap < 0.26 * ws && dz.abs() < 0.24 * ws
    } else {
        dist < 0.26 * ws && fwd_gap < 0.20 * ws && dz.abs() < 0.19 * ws
    };
    STOCKED.store(now_stocked, Ordering::Relaxed);
}

#[inline]
fn quat_rot(q: &[f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

unsafe fn dual_live() -> bool {
    now_ms() < core::ptr::read_volatile(&raw const CyberpunkVR_DualWieldUntil)
}

unsafe fn kick_of(side: usize) -> f32 {
    if side == 0 && dual_live() && CyberpunkVR_WeaponKickDegLeft > 0.0 {
        return CyberpunkVR_WeaponKickDegLeft;
    }
    CyberpunkVR_WeaponKickDeg
}

unsafe fn class_of(side: usize) -> i32 {
    if side == 0 && dual_live() && CyberpunkVR_WeaponClassLeft > 0 {
        return CyberpunkVR_WeaponClassLeft;
    }
    CyberpunkVR_WeaponClass
}

unsafe fn hold_mode_for(side: usize, wpn: &WeaponBallistics) -> HoldMode {
    if side == 1 && !dual_live() && CyberpunkVR_TwoHandActive != 0 {
        if wpn.has_stock && STOCKED.load(Ordering::Relaxed) {
            HoldMode::Stocked
        } else {
            HoldMode::TwoHanded
        }
    } else {
        HoldMode::OneHanded
    }
}

/// The performance counter in milliseconds.
unsafe fn now_ms_qpc() -> f64 {
    let f = clock_qpc_frequency();
    if f == 0.0 {
        return 0.0;
    }
    clock_qpc() as f64 * 1000.0 / f
}

/// One round out of one gun: ONE ROUND, ONE IMPULSE (14 ms multi-pellet merge guard so rapid double-taps & 1000+ RPM
/// SMGs never drop recoil/haptic kicks), and its crisp VR haptic crack.
unsafe fn on_shot_side(side: usize) {
    let now = now_ms_qpc();
    if ROUND_MS[side] > 0.0 && (now - ROUND_MS[side]) < 14.0 {
        return;
    }
    ROUND_MS[side] = now;
    LAST_SHOT_MS = now;
    SHOT_SEQ[side].fetch_add(1, Ordering::Release);
    // Left-handed the weapon in hand is the LEFT controller's.
    let hand = if cvr_anim_weapon_in_left_hand() { 1 - side as i32 } else { side as i32 };
    let dual = dual_live();
    super::haptics::cvr_haptics_shot(class_of(side), !dual && side == 1 && CyberpunkVR_TwoHandActive != 0, hand, kick_of(side), dual);
}

#[no_mangle]
pub unsafe extern "C" fn RecoilOnShot() {
    on_shot_side(1);
}

#[no_mangle]
pub unsafe extern "C" fn RecoilOnShotLeft() {
    on_shot_side(0);
}

/// Advance both VR recoil simulators to now: once per fresh solve, before either arm is built.
#[no_mangle]
pub unsafe extern "C" fn RecoilTick() {
    if CyberpunkVR_RuntimeDiagnostics != 0 {
        CyberpunkVR_DebugRecoilTicks = CyberpunkVR_DebugRecoilTicks.wrapping_add(1);
    }
    let now = now_ms_qpc();
    // Off, or a pause past a quarter second: simulators rest and rounds fired meanwhile are not owed.
    if CyberpunkVR_HandRecoil == 0 || (LAST_MS > 0.0 && now - LAST_MS > 250.0) {
        for side in 0..2usize {
            SIM[side].reset();
            SEEN_SEQ[side] = SHOT_SEQ[side].load(Ordering::Acquire);
            PENDING_SHOTS[side] = 0;
        }
        LAST_MS = now;
        CyberpunkVR_DebugRecoilClimbDeg = 0.0;
        CyberpunkVR_DebugRecoilCm = 0.0;
        return;
    }
    let mut dt = if LAST_MS > 0.0 { ((now - LAST_MS) * 0.001) as f32 } else { 0.0 };
    LAST_MS = now;
    if dt < 0.0 {
        dt = 0.0;
    }

    for g in 0..2usize {
        let seq = SHOT_SEQ[g].load(Ordering::Acquire);
        if seq == SEEN_SEQ[g] {
            continue;
        }
        let shots = seq.wrapping_sub(SEEN_SEQ[g]);
        SEEN_SEQ[g] = seq;
        if CyberpunkVR_RuntimeDiagnostics != 0 {
            CyberpunkVR_DebugRecoilShots = CyberpunkVR_DebugRecoilShots.wrapping_add(shots);
        }
        PENDING_SHOTS[g] = PENDING_SHOTS[g].wrapping_add(shots);
    }

    let dual = dual_live();
    let user_scale = CyberpunkVR_RecoilScale.clamp(0.0, 3.0);
    let posture = f32::from_bits(POSTURE_BITS.load(Ordering::Relaxed)).clamp(0.25, 1.0);

    for side in 0..2usize {
        if side == 0 && !dual {
            // Left simulator is only active during dual-wield; when two-handing a single rifle,
            // the support hand rides the recoiling forend attachment directly.
            PENDING_SHOTS[0] = 0;
            if !SIM[0].is_asleep() {
                SIM[0].reset();
            }
            continue;
        }
        let wpn = ballistics_of(side);
        let mode = hold_mode_for(side, &wpn);
        if side == 1 {
            LAST_MODE.store(mode as u8, Ordering::Relaxed);
            CyberpunkVR_DebugRecoilMode = mode as i32;
        }
        let att_scale = f32::from_bits(ATTACHMENT_SCALE[side].load(Ordering::Relaxed));
        let perk_scale = f32::from_bits(PERK_RECOIL_SCALE[side].load(Ordering::Relaxed)).clamp(0.15, 2.0);
        let scale = user_scale * att_scale * perk_scale;
        // Advance prior recoil across the elapsed frame interval before injecting newly arrived shots:
        // `dt` elapsed before the new shot fired, so stepping after `add_shot` pitches the barrel up
        // by a full frame on the shot/tracer frame itself. Stepping first keeps the barrel level with
        // the outgoing tracer on the shot frame, then kicks upward on the immediately following frame.
        SIM[side].step(dt, &wpn, mode, if side == 1 { posture } else { 1.0 });
        let shots = PENDING_SHOTS[side];
        if shots != 0 {
            for _ in 0..shots.min(4) {
                SIM[side].add_shot(&wpn, mode, scale);
            }
            PENDING_SHOTS[side] = 0;
        }
    }

    CyberpunkVR_DebugRecoilClimbDeg = SIM[1].pitch_deg();
    CyberpunkVR_DebugRecoilCm = SIM[1].back_m() * 100.0;
}

static PERK_RECOIL_SCALE: [AtomicU32; 2] = [AtomicU32::new(1.0f32.to_bits()), AtomicU32::new(1.0f32.to_bits())];

/// Set dynamic VR-perk physical recoil multiplier (`side`: 0=left, 1=right, -1=both; clamped `0.15..=2.0`).
pub fn set_perk_recoil_scale(side: i32, scale: f32) {
    let bits = scale.clamp(0.15, 2.0).to_bits();
    match side {
        0 => PERK_RECOIL_SCALE[0].store(bits, Ordering::Relaxed),
        1 => PERK_RECOIL_SCALE[1].store(bits, Ordering::Relaxed),
        _ => {
            PERK_RECOIL_SCALE[0].store(bits, Ordering::Relaxed);
            PERK_RECOIL_SCALE[1].store(bits, Ordering::Relaxed);
        }
    }
}

/// Legacy compatibility helper: how linear travel splits between back and down, unit length.
#[no_mangle]
pub unsafe extern "C" fn RecoilTravelMix(outBack: *mut f32, outDown: *mut f32) {
    let mut d = CyberpunkVR_RecoilDownPistol;
    if CyberpunkVR_WeaponClass == 2 || CyberpunkVR_WeaponClass == 4 {
        d = CyberpunkVR_RecoilDownRifle;
    } else if CyberpunkVR_WeaponClass == 3 {
        d = CyberpunkVR_RecoilDownShotgun;
    }
    d = d.clamp(0.0, 1.0);
    let back = 1.0 - d;
    let len = sqrt(back * back + d * d);
    let k = if len > 1e-6 { 1.0 / len } else { 0.0 };
    if !outBack.is_null() {
        *outBack = back * k;
    }
    if !outDown.is_null() {
        *outDown = d * k;
    }
}

unsafe fn record_peak_telemetry(su: usize, side: i32, weapon_hand: i32, pitch_deg: f32) {
    if weapon_hand != 0 && SEEN_SEQ[su] != 0 {
        let seq = SEEN_SEQ[su] as u32;
        let (previous_seq, previous) = last_shot_peak(side);
        let peak = pitch_deg.abs();
        if seq != previous_seq || peak > previous {
            SHOT_PEAK[su].store((u64::from(seq) << 32) | u64::from(peak.to_bits()), Ordering::Relaxed);
        }
    }
    if side == 1 {
        CyberpunkVR_DebugRecoilAppliedDeg = pitch_deg;
        let a = pitch_deg.abs();
        if a > CyberpunkVR_DebugRecoilPeakDeg {
            CyberpunkVR_DebugRecoilPeakDeg = a;
        }
    } else {
        let a = pitch_deg.abs();
        if a > CyberpunkVR_DebugRecoilPeakDegLeft {
            CyberpunkVR_DebugRecoilPeakDegLeft = a;
        }
    }
}

/// Full 3D VR recoil sample in the weapon/controller local frame:
/// - `out_pos_local`: `[x_right, y_fwd (negative = back), z_up]` in metres
/// - `out_rot_local`: normalized quaternion `[x, y, z, w]` (pitch + yaw + roll + receiver micro-shake)
/// Returns `true` if a non-zero recoil offset is active.
pub unsafe fn sample_3d(side: i32, weapon_hand: i32, out_pos_local: &mut [f32; 3], out_rot_local: &mut [f32; 4]) -> bool {
    *out_pos_local = [0.0; 3];
    *out_rot_local = [0.0, 0.0, 0.0, 1.0];
    if CyberpunkVR_HandRecoil == 0 || !(0..=1).contains(&side) {
        return false;
    }
    let mut wh = weapon_hand;
    let partner_gun = side == 0 && dual_live();
    if partner_gun {
        wh = 1;
    }
    if wh == 0 {
        return false;
    }
    let su = side as usize;
    let (pos, rot) = SIM[su].sample_pose();
    let pitch_deg = SIM[su].pitch_deg();
    record_peak_telemetry(su, side, wh, pitch_deg);
    if SIM[su].is_asleep() {
        return false;
    }
    *out_pos_local = pos;
    *out_rot_local = rot;
    true
}

/// Legacy 1D recoil sample (kept for C ABI compatibility): metres of backward kick and radians of upward pitch.
#[no_mangle]
pub unsafe extern "C" fn RecoilSample(side: i32, weaponHand: i32, outBackM: *mut f32, outRiseRad: *mut f32) {
    *outBackM = 0.0;
    *outRiseRad = 0.0;
    if CyberpunkVR_HandRecoil == 0 || !(0..=1).contains(&side) {
        return;
    }
    let mut wh = weaponHand;
    if side == 0 && dual_live() {
        wh = 1;
    }
    if wh == 0 && CyberpunkVR_TwoHandActive == 0 {
        return;
    }
    let su = if side == 0 && !dual_live() { 1 } else { side as usize };
    let back_m = SIM[su].back_m();
    let (_, e) = SIM[su].sample_euler();
    let pitch_rad = e[0];
    *outBackM = back_m;
    *outRiseRad = pitch_rad;
    record_peak_telemetry(su, side, wh, pitch_rad * 57.295_779_5);
}

/// When the last round left, on the recoil's own clock.
#[no_mangle]
pub unsafe extern "C" fn RecoilLastShotMs() -> f64 {
    LAST_SHOT_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use cvr_body::cmath::{cos, sin};

    #[test]
    fn weapon_frame_unpitches_real_openxr_grip_for_both_hands() {
        let half = 75.0f32.to_radians() * 0.5;
        let hm = [sin(half), 0.0, 0.0, cos(half)];
        let wr = [0.12885998, -0.69526621, -0.12885998, 0.69526621];
        let wl = [-0.70105738, -0.09229596, 0.70105738, 0.09229596];

        let gr = weapon_frame(hm, Some(wr), false);
        let fwd_r = quat_rot(&gr, [0.0, 1.0, 0.0]);
        let up_r = quat_rot(&gr, [0.0, 0.0, 1.0]);
        let right_r = quat_rot(&gr, [1.0, 0.0, 0.0]);
        assert!(fwd_r[1] > 0.98 && fwd_r[0].abs() < 0.02, "RH barrel fwd should point +Y: {fwd_r:?}");
        assert!(up_r[2] > 0.98 && up_r[0].abs() < 0.02, "RH gun up should point +Z: {up_r:?}");
        assert!(right_r[0] > 0.98, "RH gun right should point +X: {right_r:?}");

        let gl = weapon_frame(hm, Some(wl), true);
        let fwd_l = quat_rot(&gl, [0.0, 1.0, 0.0]);
        let up_l = quat_rot(&gl, [0.0, 0.0, 1.0]);
        let right_l = quat_rot(&gl, [1.0, 0.0, 0.0]);
        assert!(fwd_l[1] > 0.99 && fwd_l[0].abs() < 0.02, "LH barrel fwd should point +Y: {fwd_l:?}");
        assert!(up_l[2] > 0.99 && up_l[0].abs() < 0.02, "LH gun up should point +Z: {up_l:?}");
        assert!(right_l[0] > 0.99, "LH gun right should point +X: {right_l:?}");
    }
}
