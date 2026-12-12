//! Pure-Rust surgical helpers used by `vrik::body::VRIK_PlaceBodyUnderHMD`:
//! - Soft-clamps extreme FPP strafe pelvis yaw (`±26°`) while preserving native running/crouch-walk pitch & roll.
//! - Soft-clamps excessive upward running toe pitch (`dorsiflexion`) without affecting idle or push-off.
//! - Keeps standing/running pelvis height rock-steady while preserving native crouch-walk height and smooth physical
//!   crouch stand-up.
//! - Computes neck-pivot squat drop (immune to head tilts/rolls) and 3D lean + hip-hinge bend parameters.
//! - Anchors climb/vault clips live to the rendered eye, and keeps slide/jump/fall/landing straight while preventing
//!   over-latched forward shift or chest/neck rising into the camera on slide entry.

use crate::math::{quat_conj, quat_mul, quat_norm};
use cvr_body::bend::{bend_weight, smooth_range};
use cvr_body::cmath::{atan2, clamp, cos, hypot, max, min, sin, sqrt};

/// Soft maximum pelvis yaw off model forward (~26°): preserves natural forward-sprint/walk pelvic twist (±12°)
/// while stopping Cyberpunk's 85–90° FPP strafe hip rotation from swinging the holster/belt across the player's front.
pub const MAX_HIPS_YAW_RAD: f32 = 0.4537856;

/// Soft maximum upward foot dorsiflexion above standing flat (~9°): stops Cyberpunk's FPP walk/run/sprint heel-strike
/// from cocking the boot toe +35..40° upward while leaving flat stance and downward push-off (-23°..-88°) untouched.
pub const MAX_FOOT_DORSIFLEX_RAD: f32 = 0.15707964;

/// Soft-clamp only the vertical (`+Z`) yaw twist of `native_hips_rot` relative to `ref_hips_rot`, keeping 100% of
/// native pelvic pitch and roll (stride lean/sway). Returns `(clamped_hips_rot, yaw_cut_rad)` where `yaw_cut_rad`
/// is `raw_yaw - clamped_yaw`.
pub fn clamp_hips_yaw(native_hips_rot: &[f32; 4], ref_hips_rot: &[f32; 4], max_yaw_rad: f32) -> ([f32; 4], f32) {
    let mut delta = quat_mul(native_hips_rot, &quat_conj(ref_hips_rot));
    quat_norm(&mut delta);
    // Swing-twist decomposition about model vertical (+Z): delta = twist_z * swing.
    let mut tw = [0.0f32, 0.0, delta[2], delta[3]];
    let n2 = tw[2] * tw[2] + tw[3] * tw[3];
    if !n2.is_finite() || n2 < 1e-10 {
        return (*native_hips_rot, 0.0);
    }
    let inv_n = 1.0 / sqrt(n2);
    tw[2] *= inv_n;
    tw[3] *= inv_n;
    if tw[3] < 0.0 {
        tw[2] = -tw[2];
        tw[3] = -tw[3];
    }
    let raw_yaw = 2.0 * atan2(tw[2], tw[3]);
    let swing = quat_mul(&quat_conj(&tw), &delta);
    let clamped_yaw = if max_yaw_rad > 1e-4 {
        max_yaw_rad * (raw_yaw / max_yaw_rad).tanh()
    } else {
        0.0
    };
    let new_tw = [0.0, 0.0, sin(clamped_yaw * 0.5), cos(clamped_yaw * 0.5)];
    let new_delta = quat_mul(&new_tw, &swing);
    let mut out = quat_mul(&new_delta, ref_hips_rot);
    quat_norm(&mut out);
    (out, raw_yaw - clamped_yaw)
}

/// Soft-clamp excessive upward toe pitch (`dorsiflexion`) of a foot in model space without affecting flat stance,
/// downward push-off, or horizontal foot yaw/roll.
///
/// `neutral_pitch` is the standing-flat `atan2(toe.z - foot.z, hypot(dx, dy))` (~`-0.405 rad` / `-23°`).
/// Returns `Some(clamped_foot_rot)` only when `cur_pitch` exceeds `neutral_pitch + 3°`.
pub fn clamp_foot_dorsiflexion(
    foot_pos: &[f32; 3],
    toe_pos: &[f32; 3],
    foot_rot: &[f32; 4],
    neutral_pitch: f32,
    max_dorsiflex_rad: f32,
    blend: f32,
) -> Option<[f32; 4]> {
    let blend = clamp(if blend.is_finite() { blend } else { 0.0 }, 0.0, 1.0);
    if !(blend > 1e-4) || !neutral_pitch.is_finite() || !max_dorsiflex_rad.is_finite() {
        return None;
    }
    let v = [toe_pos[0] - foot_pos[0], toe_pos[1] - foot_pos[1], toe_pos[2] - foot_pos[2]];
    let horiz = hypot(v[0], v[1]);
    if !horiz.is_finite() || horiz < 0.04 || !v[2].is_finite() {
        return None;
    }
    let cur_pitch = atan2(v[2], horiz);
    const START_MARGIN: f32 = 0.05235988; // +3° above standing flat
    let start = neutral_pitch + START_MARGIN;
    if cur_pitch <= start {
        return None;
    }
    let span = max(0.02, max_dorsiflex_rad - START_MARGIN);
    let clamped = start + span * ((cur_pitch - start) / span).tanh();
    let excess = (cur_pitch - clamped) * blend;
    if !(excess > 1e-4) || !excess.is_finite() {
        return None;
    }
    // Right-hand rotation by `+excess` around `ax = z_up × u_horiz = [-vy/horiz, vx/horiz, 0]` pitches `v` strictly
    // downward toward `-Z` without disturbing horizontal yaw or lateral roll.
    let ax = [-v[1] / horiz, v[0] / horiz, 0.0];
    let (s, c) = (sin(excess * 0.5), cos(excess * 0.5));
    let dq = [ax[0] * s, ax[1] * s, 0.0, c];
    let mut out = quat_mul(&dq, foot_rot);
    quat_norm(&mut out);
    Some(out)
}

/// Slide (`detailed == 5` or `plain == 10`).
pub fn is_slide_move(detailed: i32, plain: i32) -> bool {
    plain == 10 || detailed == 5
}

/// Climb (`detailed == 8`) or vault (`detailed == 9` or `plain == 6`): the two moves whose camera climbs rapidly
/// ahead/upward and therefore need live head-anchored `clip_body_shift`.
pub fn is_climb_or_vault(detailed: i32, plain: i32) -> bool {
    plain == 6 || detailed == 8 || detailed == 9
}

/// All clip-owned locomotion moves: `HEAD`'s slide (`detailed == 5` or `plain == 10`), fall (`14`), jumps (`18..=22`),
/// landings (`23..=25`), PLUS climb & vault (`is_climb_or_vault`).
pub fn clip_move(detailed: i32, plain: i32) -> bool {
    is_slide_move(detailed, plain) || detailed == 14 || (18..=25).contains(&detailed) || is_climb_or_vault(detailed, plain)
}

/// Resolve placed pelvis height (`hips.z`) across standing/running, physical crouch, and button crouch-walk:
/// - Standing, walking, running, sprinting, and strafing (`cam_drop < 0.15 m`) stay on steady `stand_hips_z` so
///   Cyberpunk's 7–11 cm FPP stride hip bob never bounces the VR torso/chest/holsters up and down.
/// - Button crouch idle & crouch-walk (`cam_drop >= 0.35 m`, blended smoothly across `0.15..0.35 m`) use native
///   `native_z` so crouch-walk legs stride naturally at ~0.50 m instead of jamming at crouch-idle height (~0.34 m).
/// - Physical crouch & stand-up (`crouch_anim_deficit > 0.08 m`, or `is_crouch && deficit > 0.005 m`) take
///   `max(native_z, stand_z)` so real knees stay aligned cleanly while ignoring brief 4–5 cm pre-slide camera dips.
pub fn resolve_hips_z(
    stand_hips_z: f32,
    native_z: f32,
    cam_drop: f32,
    crouch_anim_deficit: f32,
    is_crouch: bool,
    squat_drop: f32,
    bend_placed: bool,
) -> f32 {
    let sq = if bend_placed || !squat_drop.is_finite() { 0.0 } else { max(0.0, squat_drop) };
    let stand_z = max(0.22, stand_hips_z - sq);
    if !native_z.is_finite() {
        return stand_z;
    }
    let deficit = if crouch_anim_deficit.is_finite() { crouch_anim_deficit } else { 0.0 };
    if deficit > 0.08 || (is_crouch && deficit > 0.005) {
        return max(native_z, stand_z);
    }
    let drop = if cam_drop.is_finite() { cam_drop } else { 0.0 };
    let crouch_w = smooth_range(drop, 0.15, 0.35);
    let native_target = max(0.22, native_z - sq);
    stand_z + (native_target - stand_z) * crouch_w
}

/// Clamp the clip entry XY latch (`s_referenceModelPos[hips] - clip.hips`) to standing FPP bounds so entering a
/// slide after `clip.hips.y` has already pulled rearward (`-0.34 m`) never latches a `+0.32 m` forward shove into
/// the player's face.
pub fn clamp_clip_offset(raw_xy: [f32; 2]) -> [f32; 2] {
    let x = if raw_xy[0].is_finite() { clamp(raw_xy[0], -0.12, 0.12) } else { 0.0 };
    let y = if raw_xy[1].is_finite() { clamp(raw_xy[1], 0.0, 0.21) } else { 0.195 };
    [x, y]
}

/// Model-space shift for slide, jump, fall, and landing clips:
/// - Keeps XY strictly straight (`clip_offset_xy + orbit_xy`), never twisting the sliding body sideways.
/// - Applies a downward-only `shift.z` whenever the VR camera drops faster than the clip's camera or head bone
///   (e.g. slide entry frames where `cam_pos.z` drops 18 cm below `clip.camera.z` and `clip.head.z` sits above the
///   eyes), preventing the upper chest/neck/collar from clipping into the near plane and causing black entry frames.
pub fn non_climb_clip_shift(
    clip_offset_xy: [f32; 2],
    orbit_xy: [f32; 2],
    cam_pos_z: f32,
    clip_cam_z: f32,
    clip_cam_valid: bool,
    eye_target_z: f32,
    clip_head_z: f32,
    have_clip_head: bool,
) -> [f32; 3] {
    let sx = if clip_offset_xy[0].is_finite() && orbit_xy[0].is_finite() {
        clamp(clip_offset_xy[0] + orbit_xy[0], -0.85, 0.85)
    } else {
        0.0
    };
    let sy = if clip_offset_xy[1].is_finite() && orbit_xy[1].is_finite() {
        clamp(clip_offset_xy[1] + orbit_xy[1], -0.85, 0.85)
    } else {
        0.0
    };
    let dz_cam = if clip_cam_valid && cam_pos_z.is_finite() && clip_cam_z.is_finite() {
        min(0.0, cam_pos_z - clip_cam_z)
    } else {
        0.0
    };
    let dz_head = if have_clip_head && eye_target_z.is_finite() && clip_head_z.is_finite() {
        min(0.0, (eye_target_z - 0.08) - clip_head_z)
    } else {
        0.0
    };
    let sz = clamp(min(dz_cam, dz_head), -0.35, 0.0);
    [sx, sy, sz]
}

/// Post-blend downward-only head-clearance adjustment for active slide frames (including partial `0 < clip_w < 1`
/// entry frames): guarantees the solved head/neck stays at least `min_clearance` below `eye_target_z`.
pub fn clip_head_clearance_dz(eye_target_z: f32, solved_head_z: f32, min_clearance: f32) -> f32 {
    if !eye_target_z.is_finite() || !solved_head_z.is_finite() || !min_clearance.is_finite() {
        return 0.0;
    }
    clamp(min(0.0, (eye_target_z - max(0.0, min_clearance)) - solved_head_z), -0.35, 0.0)
}

/// Exact vertical pelvis drop required to keep the lowest planted foot on the floor after scaling leg segments
/// by `body_scale` (for height compensation). Scales down naturally in crouch poses where thighs are horizontal
/// so feet never sink underground during crouch-idle or crouch-walk.
pub fn actual_hips_drop(hips_drop: f32, body_scale: f32, native_hips_z: f32, min_foot_z: f32) -> f32 {
    if !(hips_drop > 0.0) || !hips_drop.is_finite() {
        return 0.0;
    }
    if (1.0 - body_scale).abs() <= 1e-5 || !native_hips_z.is_finite() || !min_foot_z.is_finite() {
        return hips_drop;
    }
    let leg_z = max(0.0, native_hips_z - min_foot_z);
    min(hips_drop, leg_z * max(0.0, 1.0 - body_scale))
}

/// Remove the eye-rotation displacement relative to the neutral skull pose only to the extent that `hd` actually
/// contains motion in that direction. Keeps head tilts/nods/rolls strictly neutral while preserving genuine body leans.
pub fn cancel_eye_rotation_delta(hd: &[f32; 3], eye_off: &[f32; 3], neutral_eye_off: &[f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        let de = eye_off[k] - neutral_eye_off[k];
        let explained = if de > 0.0 {
            min(de, max(0.0, hd[k]))
        } else {
            max(de, min(0.0, hd[k]))
        };
        out[k] = hd[k] - explained;
    }
    out
}

/// Neck-pivot squat drop (from `SharedPose(90)`):
/// - Strictly `0` for any descent inside `threshold` (default `0.20 m`), so head tilts, nods, and rolls NEVER squat.
/// - Past `threshold`, smoothly bleeds the deadband to `0` over `0.24 m` so genuine physical squats and physical crouch
///   (`~0.35..0.45 m`) match real eye height cleanly without a 20 cm standing offset.
pub fn squat_drop_from_neck(
    neck_y: f32,
    squat_threshold: f32,
    hinge: f32,
    bend_angle: f32,
    world_scale: f32,
) -> f32 {
    if !neck_y.is_finite() || !squat_threshold.is_finite() || !hinge.is_finite() || !world_scale.is_finite() {
        return 0.0;
    }
    let thresh = max(0.05, squat_threshold);
    let net_drop = -neck_y - hinge;
    let ordinary_drop = if net_drop > thresh {
        let deadband = thresh * (1.0 - clamp((net_drop - thresh) / 0.24, 0.0, 1.0));
        max(0.0, net_drop - deadband)
    } else {
        0.0
    };
    let reach_drop = max(0.0, -(neck_y + 0.08) - 0.02 - hinge);
    let reach_weight = bend_weight(bend_angle);
    let drop = ordinary_drop + (reach_drop - ordinary_drop) * reach_weight;
    if !(drop > 0.0) {
        return 0.0;
    }
    min(0.7, drop * max(0.2, world_scale))
}

/// Combined hip-hinge bend (`BendTracker` `bend_angle`) and 3D physical body lean (`lean_xy`, after subtracting
/// roomscale orbit and skull-pivot eye rotation).
///
/// Returns `(eff_angle, dir_xy, fit_weight)`:
/// - Strictly `(0.0, [0.0, 1.0], 0.0)` during upright standing, head tilts/nods/rolls, walking, running, and
///   crouch-walking (`bend_angle == 0` and `hypot(lean_xy) <= 0.11 m`), leaving spine and pelvis 100% untouched.
/// - Forward bending over (`BendTracker`) reproduces `HEAD`'s exact `[0, 1]` pelvis+spine hip hinge.
/// - Standing and crouched leans (`hypot(lean_xy) > 0.11 m`) smoothly hinge pelvis + spine toward `lean_xy` and
///   drive `fit_weight -> 1.0` so the torso never detaches from the camera/head.
pub fn lean_bend_params(bend_angle: f32, lean_xy: [f32; 2]) -> (f32, [f32; 2], f32) {
    let ba = if bend_angle.is_finite() && bend_angle > 0.0 { bend_angle } else { 0.0 };
    let lx = if lean_xy[0].is_finite() { lean_xy[0] } else { 0.0 };
    let ly = if lean_xy[1].is_finite() { lean_xy[1] } else { 0.0 };
    let span = hypot(lx, ly);

    // Deadband at 11 cm leaves head tilts/nods/rolls and normal jitter untouched; ramps smoothly to full lean by 22 cm.
    let lean_w = smooth_range(span, 0.11, 0.22);
    let lean_angle = if lean_w > 0.0 {
        min(0.85, atan2(span, 0.63) * lean_w)
    } else {
        0.0
    };
    let eff_angle = max(ba, lean_angle);
    if !(eff_angle > 1e-5) {
        return (0.0, [0.0, 1.0], 0.0);
    }

    // Blend direction smoothly from pure forward `[0, 1]` toward actual 2D lean direction so forward bends match
    // `HEAD` identically while sideways/diagonal/back leans bend in the actual direction of lean.
    let dir = if span > 0.05 {
        let dw = smooth_range(span, 0.05, 0.14);
        let ux = lx / span;
        let uy = ly / span;
        let bx = ux * dw;
        let by = 1.0 + (uy - 1.0) * dw;
        let bn = hypot(bx, by);
        if bn > 1e-4 { [bx / bn, by / bn] } else { [ux, uy] }
    } else {
        [0.0, 1.0]
    };

    let fit_w = max(bend_weight(ba), smooth_range(span, 0.11, 0.20));
    (eff_angle, dir, clamp(fit_w, 0.0, 1.0))
}

/// Live model-space translation applied ONLY to climb/vault clips so the clip's eye tracks `eye_target` on every
/// frame without entry-latched lag. (Slides, jumps, falls, and landings use `HEAD`'s latched `s_clipOffset`!)
pub fn clip_body_shift(
    eye_target: &[f32; 3],
    clip_head: &[f32; 3],
    eye_off: &[f32; 3],
    have_clip_head: bool,
    fallback_xy: [f32; 2],
) -> [f32; 3] {
    if !have_clip_head {
        return [clamp(fallback_xy[0], -0.85, 0.85), clamp(fallback_xy[1], -0.85, 0.85), 0.0];
    }
    let clip_eye = [
        clip_head[0] + eye_off[0],
        clip_head[1] + eye_off[1],
        clip_head[2] + eye_off[2],
    ];
    let sx = eye_target[0] - clip_eye[0];
    let sy = eye_target[1] - clip_eye[1];
    let sz = eye_target[2] - clip_eye[2];
    if !sx.is_finite() || !sy.is_finite() || !sz.is_finite() {
        return [0.0, 0.0, 0.0];
    }
    [clamp(sx, -0.85, 0.85), clamp(sy, -0.85, 0.85), clamp(sz, -0.35, 0.35)]
}

/// Blend weight for `plant_feet`:
/// - `0.0` during standing idle, walking, forward running/sprinting, and crouch-walking.
/// - Smoothly engages during squats (`squat_drop`), physical-crouch stand-up (`lift > 6..12 cm`), or large
///   strafe pelvis yaw clamping (`|yaw_cut| > 0.15 rad`) so strafing feet keep stepping sideways cleanly.
pub fn plant_feet_weight(squat_drop: f32, lift: f32, yaw_cut: f32, clip_w: f32) -> f32 {
    let cw = clamp(if clip_w.is_finite() { clip_w } else { 0.0 }, 0.0, 1.0);
    let sq_w = smooth_range(squat_drop, 0.0, 0.03);
    let lift_w = smooth_range(lift, 0.06, 0.12);
    let strafe_w = smooth_range(yaw_cut.abs(), 0.15, 0.45);
    max(max(sq_w, lift_w), strafe_w) * (1.0 - cw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::quat_rotate_vec;

    const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    const REF_HIPS_ROT: [f32; 4] = [0.7017, -0.0873, 0.7017, -0.0873];

    #[test]
    fn clip_move_distinguishes_slide_from_climb_and_vault() {
        // Slide (detailed 5, plain 10), Fall (14), Jump/Land (18..25): clip_move true, NOT climb/vault!
        assert!(clip_move(5, 0) && !is_climb_or_vault(5, 0), "slide must stay on HEAD latched offset");
        assert!(clip_move(0, 10) && !is_climb_or_vault(0, 10), "slide plain must stay on HEAD latched offset");
        assert!(clip_move(14, 0) && !is_climb_or_vault(14, 0), "fall");
        for d in 18..=25 {
            assert!(clip_move(d, 5) && !is_climb_or_vault(d, 5), "jump/land {d}");
        }
        // Climb (8) & Vault (9 / plain 6): both clip_move AND is_climb_or_vault!
        assert!(clip_move(8, 0) && is_climb_or_vault(8, 0), "climb");
        assert!(clip_move(9, 0) && is_climb_or_vault(9, 0), "vault detailed");
        assert!(clip_move(0, 6) && is_climb_or_vault(0, 6), "vault plain");
        // Normal on-foot locomotion: false
        assert!(!clip_move(1, 0) && !clip_move(3, 1) && !clip_move(4, 2));
    }

    #[test]
    fn clamp_hips_yaw_stops_90deg_strafe_while_keeping_pitch_roll_and_forward_sprint() {
        let mut r = REF_HIPS_ROT;
        quat_norm(&mut r);
        let mk = |yaw_deg: f32, pitch_deg: f32| -> [f32; 4] {
            let (hy, hp) = (yaw_deg.to_radians() * 0.5, pitch_deg.to_radians() * 0.5);
            let qy = [0.0, 0.0, sin(hy), cos(hy)];
            let qp = [sin(hp), 0.0, 0.0, cos(hp)];
            let mut q = quat_mul(&quat_mul(&qy, &qp), &r);
            quat_norm(&mut q);
            q
        };
        let extract_yaw_deg = |q: [f32; 4]| -> f32 {
            let d = quat_mul(&q, &quat_conj(&r));
            let fwd = quat_rotate_vec(&d, &[0.0, 1.0, 0.0]);
            atan2(-fwd[0], fwd[1]).to_degrees()
        };

        let (sc, scut) = clamp_hips_yaw(&mk(10.0, -8.0), &r, MAX_HIPS_YAW_RAD);
        assert!((extract_yaw_deg(sc) - 9.5).abs() < 0.6);
        assert_eq!(plant_feet_weight(0.0, 0.0, scut, 0.0), 0.0);

        let (lc, lcut) = clamp_hips_yaw(&mk(86.0, -4.0), &r, MAX_HIPS_YAW_RAD);
        let ly = extract_yaw_deg(lc);
        assert!(ly > 24.0 && ly <= 26.5, "strafe left yaw: {ly}");
        assert_eq!(plant_feet_weight(0.0, 0.0, lcut, 0.0), 1.0);

        let (rc, rcut) = clamp_hips_yaw(&mk(-83.0, -6.0), &r, MAX_HIPS_YAW_RAD);
        let ry = extract_yaw_deg(rc);
        assert!(ry < -24.0 && ry >= -26.5, "strafe right yaw: {ry}");
        assert!(rcut.to_degrees() < -55.0);
    }

    #[test]
    fn clamp_foot_dorsiflexion_fixes_running_toe_up_while_keeping_idle_and_pushoff() {
        let neutral_pitch = -23.2f32.to_radians();
        let foot_pos = [0.10f32, 0.20, 0.14];
        let len = 0.165f32;
        let mk_toe = |yaw_deg: f32, pitch_deg: f32| -> [f32; 3] {
            let (y, p) = (yaw_deg.to_radians(), pitch_deg.to_radians());
            let h = len * cos(p);
            [foot_pos[0] + h * sin(y), foot_pos[1] + h * cos(y), foot_pos[2] + len * sin(p)]
        };

        for pitch in [-85.0f32, -45.0, -25.0, -23.2, -20.5] {
            let toe = mk_toe(8.0, pitch);
            assert!(clamp_foot_dorsiflexion(&foot_pos, &toe, &ID, neutral_pitch, MAX_FOOT_DORSIFLEX_RAD, 1.0).is_none());
        }

        let toe_up = mk_toe(18.0, 16.4);
        let new_rot = clamp_foot_dorsiflexion(&foot_pos, &toe_up, &ID, neutral_pitch, MAX_FOOT_DORSIFLEX_RAD, 1.0)
            .expect("running toe-up +16.4 deg must be clamped");
        let v_before = [toe_up[0] - foot_pos[0], toe_up[1] - foot_pos[1], toe_up[2] - foot_pos[2]];
        let v_after = quat_rotate_vec(&new_rot, &v_before);
        let after_pitch = atan2(v_after[2], hypot(v_after[0], v_after[1])).to_degrees();
        let after_yaw = atan2(v_after[0], v_after[1]).to_degrees();
        assert!(after_pitch <= -13.8 && after_pitch >= -15.0, "got {after_pitch:.2}");
        assert!((after_yaw - 18.0).abs() < 0.05, "yaw drifted to {after_yaw:.2}");
    }

    #[test]
    fn neck_pivot_squat_ignores_head_tilts_and_reaches_full_crouch_smoothly() {
        // Head tilt down (-70 deg) produces neck_y ~ -0.02..0.00; upright nod -15 cm stays under 0.20 threshold -> 0!
        for ny in [0.0f32, -0.02, -0.08, -0.15, -0.19] {
            assert_eq!(squat_drop_from_neck(ny, 0.20, 0.0, 0.0, 1.0), 0.0, "premature squat at neck_y={ny}");
        }
        // Genuine squat -25..-45 cm descends monotonically without cliffs and reaches full depth by -45 cm
        let mut prev = 0.0f32;
        for step in 10..=24 {
            let ny = -0.02 * step as f32;
            let d = squat_drop_from_neck(ny, 0.20, 0.0, 0.0, 1.0);
            assert!(d >= prev - 1e-5, "non-monotonic at {ny}");
            assert!(d - prev < 0.045, "cliff at {ny}: {prev:.3} -> {d:.3}");
            prev = d;
        }
        assert!((squat_drop_from_neck(-0.45, 0.20, 0.0, 0.0, 1.0) - 0.45).abs() < 1e-4);
    }

    #[test]
    fn lean_bend_params_leaves_head_tilts_untouched_and_supports_pelvis_bend_and_3d_leans() {
        // Head tilts, nods, and 40° rolls leave residual lean_xy <= 0.10 m and bend_angle == 0 -> completely untouched!
        for xy in [[0.0, 0.0], [0.0, 0.06], [0.08, 0.02], [-0.07, 0.05]] {
            let (ang, _, w) = lean_bend_params(0.0, xy);
            assert_eq!(ang, 0.0, "head tilt {xy:?} triggered bend {ang}");
            assert_eq!(w, 0.0);
        }
        // Forward hip-hinge bend from BendTracker: exact HEAD [0, 1] forward axis
        let (ang, dir, w) = lean_bend_params(0.55, [0.0, 0.0]);
        assert!((ang - 0.55).abs() < 1e-5);
        assert_eq!(dir, [0.0, 1.0]);
        assert!((w - 1.0).abs() < 1e-4);
        // Sideways 30 cm body lean (standing or crouched): hinges pelvis+spine right (+X) with full eye fit!
        let (ang, dir, w) = lean_bend_params(0.0, [0.30, 0.0]);
        assert!(ang > 0.35, "expected sideways lean angle, got {ang}");
        assert!(dir[0] > 0.99 && dir[1].abs() < 0.01, "expected +X lean dir, got {dir:?}");
        assert!((w - 1.0).abs() < 1e-4);
    }

    #[test]
    fn actual_hips_drop_keeps_crouch_feet_on_ground() {
        let stand = actual_hips_drop(0.028, 0.968, 0.951, 0.090);
        let crouch_idle = actual_hips_drop(0.028, 0.968, 0.346, 0.090);
        let crouch_walk = actual_hips_drop(0.028, 0.968, 0.515, 0.090);
        let foot_stand = (0.951 - stand) + (0.090 - 0.951) * 0.968;
        let foot_crouch = (0.346 - crouch_idle) + (0.090 - 0.346) * 0.968;
        let foot_cwalk = (0.515 - crouch_walk) + (0.090 - 0.515) * 0.968;
        assert!((foot_stand - 0.090).abs() < 1e-4);
        assert!((foot_crouch - 0.090).abs() < 1e-4);
        assert!((foot_cwalk - 0.090).abs() < 1e-4);
    }

    #[test]
    fn clip_body_shift_anchors_vault_and_climb_live_to_camera() {
        let eye_off = [0.0, 0.072, 0.093];
        let eye_target = [0.0, 0.412, 1.673];
        let clip_head = [-0.05, -0.10, 1.62];
        let shift = clip_body_shift(&eye_target, &clip_head, &eye_off, true, [0.0, 0.2]);
        for k in 0..3 {
            assert!((clip_head[k] + shift[k] + eye_off[k] - eye_target[k]).abs() < 1e-5);
        }
    }

    #[test]
    fn cancel_eye_rotation_delta_handles_real_hmd_and_eye_pivoted_look_down() {
        let neutral = [0.0, 0.072, 0.093];
        let look_down = [0.0, 0.116, -0.016];
        assert_eq!(cancel_eye_rotation_delta(&[0.0, 0.0, 0.0], &look_down, &neutral), [0.0, 0.0, 0.0]);
        assert_eq!(cancel_eye_rotation_delta(&[0.0, 0.04, -0.10], &look_down, &neutral), [0.0, 0.0, 0.0]);
        let real_lean = cancel_eye_rotation_delta(&[0.0, 0.34, -0.18], &look_down, &neutral);
        assert!((real_lean[1] - 0.296).abs() < 1e-3);
    }

    #[test]
    fn resolve_hips_z_eliminates_running_bounce_while_keeping_crouch_walk_and_phys_crouch() {
        // Standing / running / sprinting: clip.hips.z bobs 0.805..0.954 m, but cam_drop == 0 -> steady stand_hips_z!
        for native_z in [0.805f32, 0.847, 0.892, 0.926] {
            let z = resolve_hips_z(0.917, native_z, 0.0, 0.0, false, 0.0, false);
            assert!((z - 0.917).abs() < 1e-5, "run bounce leaked at native_z={native_z}: got {z}");
        }
        // Pre-slide 4.8 cm camera blip (not crouched): must NOT false-trigger physical crouch lift.
        assert!((resolve_hips_z(0.917, 0.780, 0.0, 0.048, false, 0.0, false) - 0.917).abs() < 1e-5);
        // Button crouch-idle & crouch-walk (cam_drop = 0.58 m): uses native crouch height smoothly.
        assert!((resolve_hips_z(0.337, 0.338, 0.58, 0.0, true, 0.0, false) - 0.338).abs() < 1e-5);
        assert!((resolve_hips_z(0.337, 0.502, 0.58, 0.0, true, 0.0, false) - 0.502).abs() < 1e-5);
        // Physical crouch stand-up (cam_drop = 0.0, deficit = 0.45 m, squat_drop = 0.0): tracks stand_hips_z cleanly.
        assert!((resolve_hips_z(0.917, 0.340, 0.0, 0.45, false, 0.0, false) - 0.917).abs() < 1e-5);
        // Physical crouch active (cam_drop = 0.0, deficit = 0.58 m, squat_drop = 0.45 m): tracks real squat height.
        assert!((resolve_hips_z(0.917, 0.340, 0.0, 0.58, true, 0.45, false) - 0.467).abs() < 1e-5);
    }

    #[test]
    fn clamp_clip_offset_and_slide_shift_prevent_entry_clipping_and_keep_slide_straight() {
        // Live slide Frame 11 over-latched +0.323 m forward -> clamped to standing +0.210 m.
        let off = clamp_clip_offset([0.002, 0.323]);
        assert!((off[0] - 0.002).abs() < 1e-5);
        assert!((off[1] - 0.210).abs() < 1e-5);
        // Live slide Frame 12: camZ=0.743, cCamZ=0.924, eyeT=0.768, clip.head.z=0.894 -> lowers body cleanly below eyes!
        let sh12 = non_climb_clip_shift(off, [0.0, 0.0], 0.7429, 0.9243, true, 0.7675, 0.8941, true);
        assert!((sh12[0] - 0.002).abs() < 1e-5, "slide must not twist sideways: {sh12:?}");
        assert!((sh12[1] - 0.210).abs() < 1e-5);
        assert!(0.8941 + sh12[2] <= 0.7675 - 0.08 + 1e-4, "head stayed too close to eye: {sh12:?}");
        assert!(sh12[2] <= -0.181, "expected >= 18 cm downward shift on frame 12, got {}", sh12[2]);
        // Live slide Frame 13 (deep reclined slide): head already low (0.189), camZ 0.482 vs cCamZ 0.545 -> -0.063 m.
        let sh13 = non_climb_clip_shift(off, [0.0, 0.0], 0.4818, 0.5446, true, 0.5064, 0.1889, true);
        assert!((sh13[2] - (0.4818 - 0.5446)).abs() < 1e-4);
        // Normal standing / jump apex where clip matches camera: shift.z == 0.0.
        let sh_ok = non_climb_clip_shift([0.0, 0.195], [0.0, 0.0], 1.60, 1.60, true, 1.64, 1.55, true);
        assert_eq!(sh_ok[2], 0.0);
        // Partial blend safety guard lowers solved head below eye_target - 8 cm.
        assert!((clip_head_clearance_dz(0.7675, 0.8941, 0.08) - (-0.2066)).abs() < 1e-4);
        assert_eq!(clip_head_clearance_dz(1.64, 1.55, 0.08), 0.0);
    }
}
