//! Smart guns, "the eyes choose, the barrel decides": the pure half of what vrik::weapon_aim does.
//!
//! * THE AIM (aim_view): where the head or the eyes look, which is where targets are noticed and the targeting frame is
//!   drawn, and how wide the noticing area is there (seen_yaw).
//! * THE BARREL CHECK, before the engine's smart-gun lock timers: which noticed targets the barrel can take (barrel_angles
//!   from the muzzle, the game's own locking-box test) and the state each gets from that answer (gate_state).
use cvr_body::cmath::{atan2, hypot, sqrt};

/// SmartGunTarget states as the engine stores them at run time (flags, not the decompiled 0-4).
pub const VISIBLE: u32 = 1;
pub const TARGETABLE: u32 = 2;
pub const LOCKING: u32 = 4;
pub const UNLOCKING: u32 = 8;
pub const LOCKED: u32 = 16;

const DEGREES: f32 = 180.0 / core::f32::consts::PI;

/// A target's yaw and pitch in degrees as the barrel sees it: from the muzzle, about the barrel's own axis, yaw in the
/// world's horizontal plane (Z up, as the targeting system's angles). None for a target on top of the muzzle or a
/// barrel that isn't a direction.
pub fn barrel_angles(muzzle: [f32; 3], barrel: [f32; 3], target: [f32; 3]) -> Option<(f32, f32)> {
    let bl = sqrt(barrel[0] * barrel[0] + barrel[1] * barrel[1] + barrel[2] * barrel[2]);
    let d = [target[0] - muzzle[0], target[1] - muzzle[1], target[2] - muzzle[2]];
    let dl = sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
    if !(bl > 0.5 && bl.is_finite()) || !(dl > 0.05 && dl.is_finite()) {
        return None;
    }
    let b = [barrel[0] / bl, barrel[1] / bl, barrel[2] / bl];
    // right = barrel x world up; straight up or down, any horizontal axis will do
    let rl = hypot(b[1], b[0]);
    let r = if rl < 1e-4 { [1.0, 0.0, 0.0] } else { [b[1] / rl, -b[0] / rl, 0.0f32] };
    // up = right x barrel
    let u = [r[1] * b[2] - r[2] * b[1], r[2] * b[0] - r[0] * b[2], r[0] * b[1] - r[1] * b[0]];
    let x = d[0] * r[0] + d[1] * r[1] + d[2] * r[2];
    let y = d[0] * b[0] + d[1] * b[1] + d[2] * b[2];
    let z = d[0] * u[0] + d[1] * u[1] + d[2] * u[2];
    Some((atan2(x, y) * DEGREES, atan2(z, hypot(x, y)) * DEGREES))
}

/// The game's own locking-box test (2.51 `0x254CEB0`) in real degrees: |pitch| and |yaw| each under the weapon's locking
/// angle. The game itself compares angles magnified by the view's zoom against the angle times the zoom (the handler's
/// float at +0x3C, seen 2026-12-20: 1 at the hip, 2 to 4 through the Ashura's scope, with its point angles 3 times the
/// true ones at 3x), which is the same test: the box is the gun's angle in real degrees at every zoom level.
pub fn inside_locking_box(yaw: f32, pitch: f32, lock_yaw: f32, lock_pitch: f32) -> bool {
    yaw.abs() < lock_yaw.abs() && pitch.abs() < lock_pitch.abs()
}

/// How wide the noticing area really is, to one side, when the aim points up or down by `elevation` (its sine given).
/// The game rates a point by the difference of compass direction and of elevation from the aim (seen 2026-12-20: a
/// point 53.1 degrees off the aim about its own axis rated 55.9, its compass difference), so `yaw_deg` of compass is
/// fewer real degrees across the higher or lower the aim points. Returns the angle about the aim's own axis.
pub fn seen_yaw(yaw_deg: f32, elevation_sin: f32) -> f32 {
    let s = if elevation_sin.is_finite() { elevation_sin.clamp(-1.0, 1.0) } else { 0.0 };
    let c = sqrt((1.0 - s * s).max(0.0));
    let y = yaw_deg / DEGREES;
    let (sy, cy) = (cvr_body::cmath::sin(y), cvr_body::cmath::cos(y));
    atan2(c * sy, c * c * cy + s * s) * DEGREES
}

/// The barrel's verdict on one target the engine rated by the head ray. Only a target the head noticed (Targetable or
/// Locking) changes: inside the barrel's box it may lock (Locking); otherwise it's held at Targetable, or, if it was
/// Locked or Unlocking, set to Visible so the engine runs its own unlocking time and animation.
pub fn gate_state(state: u32, prev_state: u32, reaches: bool) -> u32 {
    if state != TARGETABLE && state != LOCKING {
        return state;
    }
    if reaches {
        LOCKING
    } else if prev_state == LOCKED || prev_state == UNLOCKING {
        VISIBLE
    } else {
        TARGETABLE
    }
}

/// `v` turned by the unit quaternion `q` (x, y, z, w), in the game's axes (X right, Y forward, Z up).
pub fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let t = [2.0 * (q[1] * v[2] - q[2] * v[1]), 2.0 * (q[2] * v[0] - q[0] * v[2]), 2.0 * (q[0] * v[1] - q[1] * v[0])];
    [
        v[0] + q[3] * t[0] + q[1] * t[2] - q[2] * t[1],
        v[1] + q[3] * t[1] + q[2] * t[0] - q[0] * t[2],
        v[2] + q[3] * t[2] + q[0] * t[1] - q[1] * t[0],
    ]
}

fn normalized(v: [f32; 3]) -> Option<[f32; 3]> {
    let l = sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    (l > 1e-4 && l.is_finite()).then(|| [v[0] / l, v[1] / l, v[2] / l])
}

/// The shortest turn (a unit quaternion x, y, z, w) taking direction `from` onto `to`; None for opposite or unusable
/// directions.
pub fn arc(from: [f32; 3], to: [f32; 3]) -> Option<[f32; 4]> {
    let (f, t) = (normalized(from)?, normalized(to)?);
    let dot = f[0] * t[0] + f[1] * t[1] + f[2] * t[2];
    if dot < -0.95 {
        return None;
    }
    let q = [f[1] * t[2] - f[2] * t[1], f[2] * t[0] - f[0] * t[2], f[0] * t[1] - f[1] * t[0], 1.0 + dot];
    let n = sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
    (n > 1e-6).then(|| [q[0] / n, q[1] / n, q[2] / n, q[3] / n])
}

/// An eye-gaze direction from OpenXR's view space (+X right, +Y up, -Z forward) turned into the game world by the
/// head's orientation `head_q` (the game camera's: +X right, +Y forward, +Z up).
pub fn eye_world_dir(head_q: [f32; 4], view_dir: [f32; 3]) -> Option<[f32; 3]> {
    let local = normalized([view_dir[0], -view_dir[2], view_dir[1]])?;
    normalized(rotate(head_q, local))
}

/// The smart aim relative to the head, in OpenXR's view space (+X right, +Y up, -Z forward). There is one aim: the noticing ray is this turned into the world (eye_world_dir) and the targeting frame is
/// drawn on it, so the two can't disagree.
/// - Following the head (`follow_eyes` false): straight ahead lifted by the port's gaze-centre tangent `tangent_y`, not
///   smoothed, so it moves exactly with the head.
/// - Following the eyes: the tracker's sample `eye`, or the head's direction while it has none (a blink), eased from
///   `prev` with time constant `tau` seconds over `dt` seconds (smooth_dir), all relative to the head.
pub fn aim_view(tangent_y: f32, follow_eyes: bool, eye: Option<[f32; 3]>, prev: Option<[f32; 3]>, dt: f32, tau: f32, zoom: f32) -> [f32; 3] {
    // THROUGH A ZOOM the eyes (and the gaze centre they rest on) point at the magnified picture: the real direction is
    // `zoom` times closer to the view's centre, in tangents. Without this the frame, drawn through the zoomed view,
    // would land `zoom` times too far out.
    let z = if zoom.is_finite() && zoom > 1.0 { zoom.min(16.0) } else { 1.0 };
    let ty = if tangent_y.is_finite() && tangent_y.abs() <= 1.0 { tangent_y } else { 0.0 };
    let head = normalized([0.0, ty / z, -1.0]).unwrap_or([0.0, 0.0, -1.0]);
    if !follow_eyes {
        return head;
    }
    // an eye sample that isn't ahead of the face isn't one
    let eye = eye.and_then(normalized).filter(|e| e[2] < -0.1).and_then(|e| normalized([e[0] / -e[2] / z, e[1] / -e[2] / z, -1.0]));
    smooth_dir(prev, eye.unwrap_or(head), dt, tau)
}

/// One step of the aim's smoothing: `prev` eased toward `target` with time constant `tau` seconds over `dt` seconds
/// (tau 0 = no smoothing). A first step, or a jump of more than 60 degrees (a cut, a menu), takes the target at once;
/// no time passed (two updates in one clock tick) keeps `prev`.
pub fn smooth_dir(prev: Option<[f32; 3]>, target: [f32; 3], dt: f32, tau: f32) -> [f32; 3] {
    let Some(t) = normalized(target) else { return prev.unwrap_or([0.0, 0.0, -1.0]) };
    let Some(p) = prev.and_then(normalized) else { return t };
    if p[0] * t[0] + p[1] * t[1] + p[2] * t[2] < 0.5 || !(tau > 0.0) {
        return t;
    }
    if !(dt > 0.0) {
        return p;
    }
    let a = 1.0 - (-dt.min(0.25) / tau).exp();
    normalized([p[0] + (t[0] - p[0]) * a, p[1] + (t[1] - p[1]) * a, p[2] + (t[2] - p[2]) * a]).unwrap_or(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_aim_follows_the_head_exactly_and_the_eyes_with_a_little_easing() {
        let v = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3 && (a[2] - b[2]).abs() < 1e-3;
        // the head: straight ahead, whatever came before, never eased
        let d = aim_view(0.0, false, Some([0.5, 0.0, -1.0]), Some([1.0, 0.0, 0.0]), 0.011, 0.01, 1.0);
        assert!(v(d, [0.0, 0.0, -1.0]));
        // the head, lifted by the gaze-centre tangent
        let d = aim_view(0.1, false, None, None, 0.0, 0.0, 1.0);
        assert!(d[1] > 0.09 && d[2] < -0.99 && d[0] == 0.0);
        // the eyes: the first sample is taken as it is
        let aside = normalized([0.3, 0.0, -1.0]).unwrap();
        let d = aim_view(0.0, true, Some(aside), None, 0.0, 0.01, 1.0);
        assert!(v(d, aside));
        // then eased from the last direction
        let d = aim_view(0.0, true, Some(aside), Some([0.0, 0.0, -1.0]), 0.011, 0.01, 1.0);
        assert!(d[0] > 0.05 && d[0] < aside[0]);
        // a blink: eased back toward the head, not jumped
        let d = aim_view(0.0, true, None, Some(aside), 0.011, 0.01, 1.0);
        assert!(d[0] > 0.0 && d[0] < aside[0]);
        // a sample pointing behind the face is no sample
        let d = aim_view(0.0, true, Some([0.0, 0.0, 1.0]), None, 0.0, 0.01, 1.0);
        assert!(v(d, [0.0, 0.0, -1.0]));
        // through a 4x zoom: eyes 0.3 to the side of the picture are 0.075 to the side for real; the head's lift too
        let d = aim_view(0.0, true, Some(aside), None, 0.0, 0.01, 4.0);
        assert!((d[0] / -d[2] - 0.075).abs() < 1e-3);
        let d = aim_view(0.12, false, None, None, 0.0, 0.0, 4.0);
        assert!((d[1] / -d[2] - 0.03).abs() < 1e-3);
        // a zoom under 1 or not a number is no zoom
        let d = aim_view(0.0, true, Some(aside), None, 0.0, 0.01, f32::NAN);
        assert!(v(d, aside));
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    #[test]
    fn barrel_angles_are_measured_from_the_muzzle_along_the_barrel() {
        let muzzle = [100.0, 200.0, 1.5];
        // straight down the barrel (+Y): no yaw, no pitch
        let (yaw, pitch) = barrel_angles(muzzle, [0.0, 1.0, 0.0], [100.0, 220.0, 1.5]).unwrap();
        assert!(close(yaw, 0.0) && close(pitch, 0.0));
        // 10 m ahead, 10 m to the side: 45 degrees of yaw (the box test takes |yaw|)
        let (yaw, pitch) = barrel_angles(muzzle, [0.0, 1.0, 0.0], [110.0, 210.0, 1.5]).unwrap();
        assert!(close(yaw.abs(), 45.0) && close(pitch, 0.0));
        // 10 m ahead, 10 m up: 45 degrees of pitch, upward positive
        let (yaw, pitch) = barrel_angles(muzzle, [0.0, 1.0, 0.0], [100.0, 210.0, 11.5]).unwrap();
        assert!(close(yaw, 0.0) && close(pitch, 45.0));
        // a barrel tilted 30 degrees up, target along it: centred
        let up30 = [0.0, 30f32.to_radians().cos(), 30f32.to_radians().sin()];
        let along = [muzzle[0], muzzle[1] + 20.0 * up30[1], muzzle[2] + 20.0 * up30[2]];
        let (yaw, pitch) = barrel_angles(muzzle, up30, along).unwrap();
        assert!(close(yaw, 0.0) && close(pitch, 0.0));
        // a barrel turned 90 degrees (+X), target 5 m along it and 5 m up: no yaw, 45 pitch
        let (yaw, pitch) = barrel_angles(muzzle, [1.0, 0.0, 0.0], [105.0, 200.0, 6.5]).unwrap();
        assert!(close(yaw, 0.0) && close(pitch, 45.0));
        // behind the muzzle: far outside any box
        let (yaw, _) = barrel_angles(muzzle, [0.0, 1.0, 0.0], [100.0, 190.0, 1.5]).unwrap();
        assert!(yaw.abs() > 170.0);
        // measured from the muzzle, not the head: a muzzle 0.5 m right of the eye sees a target 10 m ahead of the eye at
        // about 2.9 degrees of yaw
        let (yaw, _) = barrel_angles([100.5, 200.0, 1.5], [0.0, 1.0, 0.0], [100.0, 210.0, 1.5]).unwrap();
        assert!(close(yaw.abs(), 2.862));
        // a barrel straight up still gives an answer
        assert!(barrel_angles(muzzle, [0.0, 0.0, 1.0], [100.0, 200.0, 10.0]).is_some());
        // degenerate inputs
        assert!(barrel_angles(muzzle, [0.0, 0.0, 0.0], [100.0, 210.0, 1.5]).is_none());
        assert!(barrel_angles(muzzle, [0.0, 1.0, 0.0], muzzle).is_none());
        assert!(barrel_angles(muzzle, [0.0, f32::NAN, 0.0], [100.0, 210.0, 1.5]).is_none());
    }

    #[test]
    fn locking_box_matches_the_games_test() {
        // locking angles 10 (yaw) x 6 (pitch) degrees
        assert!(inside_locking_box(9.9, 5.9, 10.0, 6.0));
        assert!(inside_locking_box(-9.9, -5.9, 10.0, 6.0));
        assert!(!inside_locking_box(10.0, 0.0, 10.0, 6.0));
        assert!(!inside_locking_box(0.0, 6.5, 10.0, 6.0));
        // level: the compass angle is the real one; looking 60 degrees up it is about half as wide; straight up, nothing
        assert!(close(seen_yaw(15.0, 0.0), 15.0));
        assert!((seen_yaw(15.0, 0.866) - 7.4).abs() < 0.2);
        assert!(seen_yaw(15.0, 1.0).abs() < 0.01);
        // the log's own sample: 55.9 of compass seen 6.5 degrees below the aim's level is 53-odd real degrees
        assert!(seen_yaw(55.9, 0.0) > seen_yaw(55.9, 0.3));
    }

    #[test]
    fn the_barrel_decides_which_noticed_targets_may_lock() {
        // in the barrel's box: noticed targets lock, whatever the head's box said
        assert_eq!(gate_state(TARGETABLE, TARGETABLE, true), LOCKING);
        assert_eq!(gate_state(LOCKING, LOCKING, true), LOCKING);
        assert_eq!(gate_state(LOCKING, LOCKED, true), LOCKING);
        // out of reach: held at Targetable; a Locking one then gets the port's grace after the timers
        assert_eq!(gate_state(LOCKING, TARGETABLE, false), TARGETABLE);
        assert_eq!(gate_state(LOCKING, LOCKING, false), TARGETABLE);
        assert_eq!(gate_state(TARGETABLE, VISIBLE, false), TARGETABLE);
        // a lock the barrel lost goes through the engine's own unlocking (Visible with a Locked or Unlocking past)
        assert_eq!(gate_state(LOCKING, LOCKED, false), VISIBLE);
        assert_eq!(gate_state(TARGETABLE, UNLOCKING, false), VISIBLE);
        // targets the head didn't notice are left alone
        assert_eq!(gate_state(VISIBLE, LOCKED, true), VISIBLE);
        assert_eq!(gate_state(VISIBLE, VISIBLE, false), VISIBLE);
        assert_eq!(gate_state(LOCKED, LOCKED, false), LOCKED);
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-3)
    }

    #[test]
    fn eye_gaze_turns_into_the_world_with_the_head() {
        let ident = [0.0, 0.0, 0.0, 1.0];
        // OpenXR straight ahead (-Z) is the game's forward (+Y); up is up, right is right
        assert!(near(eye_world_dir(ident, [0.0, 0.0, -1.0]).unwrap(), [0.0, 1.0, 0.0]));
        assert!(near(eye_world_dir(ident, [0.0, 1.0, 0.0]).unwrap(), [0.0, 0.0, 1.0]));
        assert!(near(eye_world_dir(ident, [1.0, 0.0, 0.0]).unwrap(), [1.0, 0.0, 0.0]));
        // head turned 90 degrees left about Z (forward +Y becomes -X): eyes ahead follow it
        let h = core::f32::consts::FRAC_1_SQRT_2;
        let left = [0.0, 0.0, h, h];
        assert!(near(rotate(left, [0.0, 1.0, 0.0]), [-1.0, 0.0, 0.0]));
        assert!(near(eye_world_dir(left, [0.0, 0.0, -1.0]).unwrap(), [-1.0, 0.0, 0.0]));
        // matches the forward the port takes from a camera quaternion elsewhere: 2(xy - zw), 1 - 2(x2 + z2), 2(yz + xw)
        let q = [0.1, 0.2, 0.3, (1.0f32 - 0.01 - 0.04 - 0.09).sqrt()];
        let f = [2.0 * (q[0] * q[1] - q[2] * q[3]), 1.0 - 2.0 * (q[0] * q[0] + q[2] * q[2]), 2.0 * (q[1] * q[2] + q[0] * q[3])];
        assert!(near(rotate(q, [0.0, 1.0, 0.0]), f));
        assert!(eye_world_dir(ident, [0.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn the_aim_is_smoothed_a_little() {
        let ahead = [0.0, 1.0, 0.0];
        let aside = [10f32.to_radians().sin(), 10f32.to_radians().cos(), 0.0];
        // first step and no smoothing: the target at once
        assert!(near(smooth_dir(None, aside, 0.011, 0.035), aside));
        assert!(near(smooth_dir(Some(ahead), aside, 0.011, 0.0), aside));
        // one 11 ms frame with a 35 ms time constant moves about 27 % of the way
        let s = smooth_dir(Some(ahead), aside, 0.011, 0.035);
        let moved = s[0].atan2(s[1]).to_degrees();
        assert!(moved > 2.4 && moved < 3.0, "{moved}");
        // after ten frames it's nearly there
        let mut d = ahead;
        for _ in 0..10 {
            d = smooth_dir(Some(d), aside, 0.011, 0.035);
        }
        assert!(d[0].atan2(d[1]).to_degrees() > 9.5);
        // a jump past 60 degrees is taken at once
        let behind = [1.0, 0.0, 0.0];
        assert!(near(smooth_dir(Some(ahead), behind, 0.011, 0.035), behind));
        // no time passed: no move (it must not snap to the target)
        assert!(near(smooth_dir(Some(ahead), aside, 0.0, 0.035), ahead));
    }

    #[test]
    fn shortest_turn_from_aim_to_barrel() {
        let aim = [0.0, 1.0, 0.0];
        let barrel = [20f32.to_radians().sin(), 20f32.to_radians().cos(), 0.0];
        let q = arc(aim, barrel).unwrap();
        assert!(near(rotate(q, aim), barrel));
        // a direction 5 degrees above the aim keeps its 5 degrees above the barrel's horizon line after the turn
        let up5 = [0.0, 5f32.to_radians().cos(), 5f32.to_radians().sin()];
        let turned = rotate(q, up5);
        assert!((turned[2].asin().to_degrees() - 5.0).abs() < 0.1);
        // opposite directions: no turn
        assert!(arc(aim, [0.0, -1.0, 0.0]).is_none());
    }
}
