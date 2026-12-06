//! VR-exact velocity-adaptive One-Euro VR hand smoothing and two-hand Focus aim filter.
//!
//! Ported directly from VR (`VR` + `FilterPresets` and
//! `VR`):
//!
//! 1. **Controller One-Euro Pose Filter (`OneEuroPoseFilter`)**:
//!    Always-on velocity-adaptive filter with separate linear (m/s) and angular (deg/s) cutoff curves.
//!    Kills high-frequency physiological hand tremor at rest while opening cutoff proportionally during
//!    fast flicks so there is zero swimmy lag on pistols, rifles, or snipers.
//!
//! 2. **Two-Hand Focus Rotational Filter (`OneEuroQuatFilter`)**:
//!    Tight rotational One-Euro filter with a 1 Hz derivative low-pass filter (`0.2 Hz` min cutoff,
//!    `beta = 0.02`, `clear_rate = 4.0/s`) engaged when holding the support-hand trigger in a two-hand
//!    hold, with smooth zero-jump strength decay on release.

use crate::cmath::{acos, atan2, clamp, sin, sqrt};
use crate::xr::{Quat, Vec3};

const TWO_PI: f32 = 6.283_185_3;
const RAD_TO_DEG: f32 = 57.295_78;
const MAX_DT: f32 = 0.1;

/// VR `TwoHandedAimingFirearm` Focus filter constants.
pub const FOCUS_MIN_CUTOFF_HZ: f32 = 0.2;
pub const FOCUS_BETA: f32 = 0.02;
pub const FOCUS_D_CUTOFF_HZ: f32 = 1.0;
pub const FOCUS_CLEAR_RATE: f32 = 4.0;

/// VR `HandTrackingDriver` filter preset (linear in Hz & Hz/(m/s), angular in Hz & Hz/(deg/s)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandFilterPreset {
    pub enabled: bool,
    pub lin_cutoff: f32,
    pub lin_beta: f32,
    pub ang_cutoff: f32,
    pub ang_beta: f32,
}

/// Exact VR `VR` table:
/// - `0`: Off
/// - `1`: Low (VR default)
/// - `2`: Medium
/// - `3`: High
pub const FILTER_PRESETS: [HandFilterPreset; 4] = [
    HandFilterPreset { enabled: false, lin_cutoff: 0.0, lin_beta: 0.0, ang_cutoff: 0.0, ang_beta: 0.0 },
    HandFilterPreset { enabled: true, lin_cutoff: 20.0, lin_beta: 0.08, ang_cutoff: 3.5, ang_beta: 0.025 },
    HandFilterPreset { enabled: true, lin_cutoff: 12.0, lin_beta: 0.07, ang_cutoff: 1.5, ang_beta: 0.015 },
    HandFilterPreset { enabled: true, lin_cutoff: 3.0, lin_beta: 0.14, ang_cutoff: 0.8, ang_beta: 0.007 },
];

/// Default VR hand filter preset (Preset 1: Low).
pub const DEFAULT_PRESET: HandFilterPreset = FILTER_PRESETS[1];

/// Maps the live tuning value (`CyberpunkVR_HandLerpSpeed`) to an VR preset:
/// - `<= 0.0`: Off (preset 0)
/// - `1`: Low (preset 1)
/// - `2`: Medium (preset 2)
/// - `3`: High (preset 3)
/// - `> 3.5` (any legacy UEVR lerp rate like 10 / 20 / 25 / 35): VR Default Low (preset 1),
///   giving every weapon class (including snipers) consistent tremor rejection with zero swimmy lag.
#[inline]
pub fn preset_from_setting(speed: f32) -> HandFilterPreset {
    if !(speed > 0.0) {
        FILTER_PRESETS[0]
    } else if speed <= 1.5 {
        FILTER_PRESETS[1]
    } else if speed <= 2.5 {
        FILTER_PRESETS[2]
    } else if speed <= 3.5 {
        FILTER_PRESETS[3]
    } else {
        FILTER_PRESETS[1]
    }
}

#[inline]
fn normalize_quat(q: Quat) -> Quat {
    let n = sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    if n > 1e-8 {
        let inv = 1.0 / n;
        Quat { x: q.x * inv, y: q.y * inv, z: q.z * inv, w: q.w * inv }
    } else {
        Quat::IDENTITY
    }
}

/// Shortest-arc spherical linear interpolation (`Quaternion.Slerp`), normalized.
#[inline]
pub fn slerp_quat(a: Quat, b: Quat, t: f32) -> Quat {
    let t = clamp(t, 0.0, 1.0);
    let (mut bx, mut by, mut bz, mut bw) = (b.x, b.y, b.z, b.w);
    let mut dot = a.x * bx + a.y * by + a.z * bz + a.w * bw;
    if dot < 0.0 {
        dot = -dot;
        bx = -bx;
        by = -by;
        bz = -bz;
        bw = -bw;
    }
    if dot > 0.9995 {
        return normalize_quat(Quat {
            x: a.x + (bx - a.x) * t,
            y: a.y + (by - a.y) * t,
            z: a.z + (bz - a.z) * t,
            w: a.w + (bw - a.w) * t,
        });
    }
    let theta = acos(if dot > 1.0 { 1.0 } else { dot });
    let sin_theta = sin(theta);
    if sin_theta <= 1e-6 {
        return normalize_quat(a);
    }
    let w0 = sin((1.0 - t) * theta) / sin_theta;
    let w1 = sin(t * theta) / sin_theta;
    normalize_quat(Quat {
        x: a.x * w0 + bx * w1,
        y: a.y * w0 + by * w1,
        z: a.z * w0 + bz * w1,
        w: a.w * w0 + bw * w1,
    })
}

/// Angular distance in degrees between two unit quaternions along the shortest arc.
/// Uses `2 * atan2(|(conj(a) * b).xyz|, |dot(a, b)|)` so sub-0.1 deg micro-tremor has full f32 precision
/// without the `acos(dot)` cliff near `dot = 1.0`.
#[inline]
pub fn quat_angle_deg(a: Quat, b: Quat) -> f32 {
    let mut dot = a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w;
    if dot < 0.0 {
        dot = -dot;
    }
    let rx = a.w * b.x - a.x * b.w - a.y * b.z + a.z * b.y;
    let ry = a.w * b.y + a.x * b.z - a.y * b.w - a.z * b.x;
    let rz = a.w * b.z - a.x * b.y + a.y * b.x - a.z * b.w;
    let sin_half = sqrt(rx * rx + ry * ry + rz * rz);
    2.0 * atan2(sin_half, dot) * RAD_TO_DEG
}

/// One-Euro first-order smoothing factor `alpha = 1 / (1 + tau / dt)` with `tau = 1 / (2*pi*fc)`.
#[inline]
pub fn one_euro_alpha(cutoff_hz: f32, dt: f32) -> f32 {
    let fc = if cutoff_hz > 1e-4 { cutoff_hz } else { 1e-4 };
    let tau = 1.0 / (TWO_PI * fc);
    clamp(1.0 / (1.0 + tau / dt), 0.0, 1.0)
}

/// VR Layer-1 per-hand velocity-adaptive One-Euro pose filter (`HandTrackingDriver::Update`).
#[derive(Clone, Copy, Debug)]
pub struct OneEuroPoseFilter {
    initialized: bool,
    raw_prev_pos: Vec3,
    raw_prev_ori: Quat,
    filt_pos: Vec3,
    filt_ori: Quat,
}

impl OneEuroPoseFilter {
    pub const fn new() -> Self {
        Self {
            initialized: false,
            raw_prev_pos: Vec3 { x: 0.0, y: 0.0, z: 0.0 },
            raw_prev_ori: Quat::IDENTITY,
            filt_pos: Vec3 { x: 0.0, y: 0.0, z: 0.0 },
            filt_ori: Quat::IDENTITY,
        }
    }

    pub fn reset(&mut self) {
        self.initialized = false;
    }

    /// Filter one hand pose sample `(raw_pos, raw_ori)` with frame step `dt` (seconds).
    pub fn step(&mut self, raw_pos: Vec3, raw_ori: Quat, dt: f32, preset: HandFilterPreset) -> (Vec3, Quat) {
        let raw_ori = normalize_quat(raw_ori);
        if !preset.enabled {
            self.initialized = false;
            return (raw_pos, raw_ori);
        }
        if !self.initialized {
            self.raw_prev_pos = raw_pos;
            self.raw_prev_ori = raw_ori;
            self.filt_pos = raw_pos;
            self.filt_ori = raw_ori;
            self.initialized = true;
            return (raw_pos, raw_ori);
        }
        if !(dt > 1e-5) {
            return (self.filt_pos, self.filt_ori);
        }
        let dt = if dt > MAX_DT { MAX_DT } else { dt };

        let dx = raw_pos.x - self.raw_prev_pos.x;
        let dy = raw_pos.y - self.raw_prev_pos.y;
        let dz = raw_pos.z - self.raw_prev_pos.z;
        let lin_speed = sqrt(dx * dx + dy * dy + dz * dz) / dt;
        let ang_speed = quat_angle_deg(raw_ori, self.raw_prev_ori) / dt;

        self.raw_prev_pos = raw_pos;
        self.raw_prev_ori = raw_ori;

        let alpha_lin = one_euro_alpha(preset.lin_cutoff + preset.lin_beta * lin_speed, dt);
        let alpha_ang = one_euro_alpha(preset.ang_cutoff + preset.ang_beta * ang_speed, dt);

        self.filt_pos = Vec3 {
            x: self.filt_pos.x + (raw_pos.x - self.filt_pos.x) * alpha_lin,
            y: self.filt_pos.y + (raw_pos.y - self.filt_pos.y) * alpha_lin,
            z: self.filt_pos.z + (raw_pos.z - self.filt_pos.z) * alpha_lin,
        };
        self.filt_ori = slerp_quat(self.filt_ori, raw_ori, alpha_ang);
        (self.filt_pos, self.filt_ori)
    }
}

impl Default for OneEuroPoseFilter {
    fn default() -> Self {
        Self::new()
    }
}

/// VR Layer-2 Two-Hand "Steady Aim / Focus" rotational One-Euro filter with derivative LPF
/// (`TwoHandedAimingFirearm::ApplyAiming`).
#[derive(Clone, Copy, Debug)]
pub struct OneEuroQuatFilter {
    initialized: bool,
    raw_prev: Quat,
    filt: Quat,
    vel_filt: f32,
    strength: f32,
}

impl OneEuroQuatFilter {
    pub const fn new() -> Self {
        Self {
            initialized: false,
            raw_prev: Quat::IDENTITY,
            filt: Quat::IDENTITY,
            vel_filt: 0.0,
            strength: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.initialized = false;
        self.vel_filt = 0.0;
        self.strength = 0.0;
    }

    /// True while Focus is engaged or smoothly releasing back to raw orientation.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.strength > 1e-4
    }

    #[inline]
    pub fn strength(&self) -> f32 {
        self.strength
    }

    /// Filter weapon orientation `raw` while `active` (support hand trigger held in two-hand grip).
    /// When `active` goes false, `strength` decays at `4.0/s` (0.25 s) so release never snaps.
    pub fn step(&mut self, raw: Quat, active: bool, dt: f32) -> Quat {
        let raw = normalize_quat(raw);
        let dt_pos = if dt > 0.0 { if dt > MAX_DT { MAX_DT } else { dt } } else { 0.0 };
        if active {
            self.strength = 1.0;
        } else if self.strength > 0.0 {
            self.strength -= FOCUS_CLEAR_RATE * dt_pos;
            if self.strength < 0.0 {
                self.strength = 0.0;
            }
        }
        if self.strength <= 0.0 {
            self.initialized = false;
            self.vel_filt = 0.0;
            self.raw_prev = raw;
            self.filt = raw;
            return raw;
        }
        if !self.initialized {
            self.raw_prev = raw;
            self.filt = raw;
            self.vel_filt = 0.0;
            self.initialized = true;
            return raw;
        }
        if !(dt_pos > 1e-5) {
            return slerp_quat(raw, self.filt, self.strength);
        }

        let vel_deg_s = quat_angle_deg(raw, self.raw_prev) / dt_pos;
        self.raw_prev = raw;

        let alpha_d = one_euro_alpha(FOCUS_D_CUTOFF_HZ, dt_pos);
        self.vel_filt += alpha_d * (vel_deg_s - self.vel_filt);

        let alpha = one_euro_alpha(FOCUS_MIN_CUTOFF_HZ + FOCUS_BETA * self.vel_filt, dt_pos);
        // Exact VR blend: at strength=1 equals slerp(filt, raw, alpha); as strength->0 glides smoothly to raw.
        let out = slerp_quat(raw, self.filt, self.strength * (1.0 - alpha));
        self.filt = out;
        out
    }
}

impl Default for OneEuroQuatFilter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmath::{cos, sin};

    fn yaw_quat(deg: f32) -> Quat {
        let r = deg * (3.141_592_65 / 180.0) * 0.5;
        Quat { x: 0.0, y: sin(r), z: 0.0, w: cos(r) }
    }

    #[test]
    fn pose_filter_seeds_then_attenuates_tremor_but_tracks_fast_flicks() {
        let dt = 1.0 / 90.0;
        // 1) Micro-tremor at rest (+/- 0.5 deg alternating at 45 Hz): VR Low (3.5 Hz) strongly damps it.
        let mut f_rest = OneEuroPoseFilter::new();
        let p0 = Vec3 { x: 0.2, y: 1.4, z: -0.3 };
        let (p, q) = f_rest.step(p0, yaw_quat(0.0), dt, DEFAULT_PRESET);
        assert_eq!(p, p0);
        assert!(quat_angle_deg(q, yaw_quat(0.0)) < 1e-4);

        let (_, q_tremor) = f_rest.step(p0, yaw_quat(0.5), dt, DEFAULT_PRESET);
        let moved_tremor = quat_angle_deg(yaw_quat(0.0), q_tremor);
        // At ~45 deg/s (0.5 deg in 11.1 ms), fc = 3.5 + 0.025*45 = 4.625 Hz -> alpha ~ 0.244 -> ~0.122 deg
        assert!(moved_tremor > 0.08 && moved_tremor < 0.20, "tremor damping wrong: {moved_tremor} deg");

        // 2) Fast flick (10 deg in 11.1 ms = 900 deg/s): cutoff jumps to 3.5 + 22.5 = 26 Hz -> alpha ~ 0.645!
        let mut f_flick = OneEuroPoseFilter::new();
        f_flick.step(p0, yaw_quat(0.0), dt, DEFAULT_PRESET);
        let (_, q_flick) = f_flick.step(p0, yaw_quat(10.0), dt, DEFAULT_PRESET);
        let frac_flick = quat_angle_deg(yaw_quat(0.0), q_flick) / 10.0;
        let frac_tremor = moved_tremor / 0.5;
        assert!(
            frac_flick > frac_tremor * 2.0 && frac_flick > 0.55,
            "fast flick must open cutoff much wider than tremor: flick={frac_flick:.3} tremor={frac_tremor:.3}"
        );

        // 3) Linear position stays crisp (~0.58 alpha at 90 Hz, no sniper molasses!).
        let mut f_pos = OneEuroPoseFilter::new();
        f_pos.step(p0, Quat::IDENTITY, dt, DEFAULT_PRESET);
        let (p_next, _) = f_pos.step(Vec3 { x: 0.3, y: 1.4, z: -0.3 }, Quat::IDENTITY, dt, DEFAULT_PRESET);
        let lin_frac = (p_next.x - 0.2) / 0.1;
        assert!(lin_frac > 0.55 && lin_frac < 0.75, "linear alpha wrong: {lin_frac:.3}");
    }

    #[test]
    fn pose_filter_off_preset_passes_raw_and_resets() {
        let mut f = OneEuroPoseFilter::new();
        let p0 = Vec3 { x: 0.1, y: 0.2, z: 0.3 };
        let p1 = Vec3 { x: 0.9, y: 0.2, z: 0.3 };
        let (o0, _) = f.step(p0, Quat::IDENTITY, 0.011, FILTER_PRESETS[0]);
        let (o1, _) = f.step(p1, yaw_quat(30.0), 0.011, FILTER_PRESETS[0]);
        assert_eq!(o0, p0);
        assert_eq!(o1, p1);
    }

    #[test]
    fn focus_filter_holds_rock_steady_and_releases_without_snap() {
        let dt = 1.0 / 90.0;
        let mut focus = OneEuroQuatFilter::new();
        // Inactive: raw passthrough
        let q0 = focus.step(yaw_quat(5.0), false, dt);
        assert!(!focus.is_active());
        assert!(quat_angle_deg(q0, yaw_quat(5.0)) < 1e-4);

        // Engage focus at 0 deg, then inject 1 deg jitter spike -> should move < 0.05 deg!
        let _ = focus.step(yaw_quat(0.0), true, dt);
        assert!(focus.is_active());
        let q_jitter = focus.step(yaw_quat(1.0), true, dt);
        let jitter_leak = quat_angle_deg(yaw_quat(0.0), q_jitter);
        assert!(jitter_leak < 0.05, "focus must suppress micro-jitter strongly: {jitter_leak:.4} deg");

        // Release focus while raw sits at 10 deg -> smooth 0.25s glide with no single-frame snap!
        let mut prev = q_jitter;
        let mut max_step = 0.0f32;
        for _ in 0..30 {
            let cur = focus.step(yaw_quat(10.0), false, dt);
            let step_deg = quat_angle_deg(prev, cur);
            if step_deg > max_step {
                max_step = step_deg;
            }
            prev = cur;
        }
        assert!(!focus.is_active(), "focus must finish releasing within 0.33s");
        assert!(quat_angle_deg(prev, yaw_quat(10.0)) < 1e-3, "must converge to raw");
        assert!(max_step < 2.5, "release must be smooth without a single-frame snap: max_step={max_step:.2} deg");
    }

    #[test]
    fn preset_mapping_converts_legacy_rates_to_default() {
        assert!(!preset_from_setting(0.0).enabled);
        assert_eq!(preset_from_setting(1.0), FILTER_PRESETS[1]);
        assert_eq!(preset_from_setting(2.0), FILTER_PRESETS[2]);
        assert_eq!(preset_from_setting(3.0), FILTER_PRESETS[3]);
        assert_eq!(preset_from_setting(10.0), FILTER_PRESETS[1]);
        assert_eq!(preset_from_setting(25.0), FILTER_PRESETS[1]);
    }
}
