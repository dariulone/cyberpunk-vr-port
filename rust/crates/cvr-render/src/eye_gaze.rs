//! Eye-tracked foveation (`XR_EXT_eye_gaze_interaction`): 3D velocity-adaptive fixation filtering,
//! blink hold-and-decay, and 2 m vergence frustum projection onto each physical eye's rendered image.
//!
//! When disabled (`xr_eye_tracked_foveation=0`), `resolve_eye_center` returns `None` so fixed foveated DLSS
//! places its full-resolution centre on `foveated::eye_axis` + user offset identically to `0.2.6`.
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use cvr_crt::{cpp_clamp, format, ptr, scan, Arg};
#[cfg(feature = "rust-build")]
use cvr_xr::eye_gaze::XrGazeSnapshot;

#[cfg(not(feature = "rust-build"))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct XrGazeSnapshot {
    pub extension_enabled: bool,
    pub instance_ready: bool,
    pub system_supported: bool,
    pub bound_checked: bool,
    pub bound_any: bool,
    pub sample_valid: bool,
    pub duplicate_sample: bool,
    pub test_active: bool,
    pub sample_seq: u64,
    pub sample_us: u64,
    pub sample_time_ns: i64,
    pub origin: [f32; 3],
    pub dir: [f32; 3],
    pub valid_samples: u64,
}

const XR_FRESH_US: u64 = 120_000;

/// Default fixation deadband (deg) at `DEFAULTS.deadzone = 1.5` (`deadzone / 3.0`).
pub const K_DEADBAND_DEG: f32 = 0.5;
/// Default full-snap angle threshold (deg) (`K_DEADBAND_DEG + K_ANGLE_SPAN_DEG`).
pub const K_SACCADE_DEG: f32 = 1.7;
const K_ANGLE_SPAN_DEG: f32 = 1.2;
pub const K_SACCADE_TAIL_US: u64 = 60_000;
pub const K_BLINK_HOLD_US: u64 = 350_000;
pub const K_MAX_DUPLICATE_HOLD_US: u64 = 150_000;
/// Default fixation EMA time constant (s) at `DEFAULTS.smoothing = 0.5` (`0.120 * smoothing`).
pub const K_FIXATION_TAU_SEC: f32 = 0.060;
pub const K_DECAY_TAU_SEC: f32 = 0.150;
pub const K_DEFAULT_CONVERGENCE_M: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackingState {
    Unavailable,
    Unbound,
    Inactive,
    HoldingBlink,
    Active,
}

impl TrackingState {
    pub fn as_str(self) -> &'static str {
        match self {
            TrackingState::Unavailable => "unavailable",
            TrackingState::Unbound => "unbound",
            TrackingState::Inactive => "inactive",
            TrackingState::HoldingBlink => "holding_blink",
            TrackingState::Active => "active",
        }
    }

    /// True while eye gaze actively steers or holds the foveation centre (disabling manual offset sliders).
    pub fn is_driving(self) -> bool {
        matches!(self, TrackingState::Active | TrackingState::HoldingBlink)
    }
}

/// Tangents of a rendered eye window in the head (`VIEW`) frame: `left < right`, `down < up`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrustumTangents {
    pub left: f32,
    pub right: f32,
    pub down: f32,
    pub up: f32,
}

/// `xr_eye_tracked_foveation`, `xr_eye_gaze_smoothing`, `xr_eye_gaze_deadzone`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: i32,
    /// 0 = raw, 0.95 = very slow.
    pub smoothing: f32,
    /// Fixation deadzone control (`deadband_deg = clamp(deadzone / 3.0, 0.0, 3.5)`).
    pub deadzone: f32,
}
const DEFAULTS: Settings = Settings { enabled: 0, smoothing: 0.50, deadzone: 1.5 };
impl Default for Settings {
    fn default() -> Self {
        DEFAULTS
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub enabled: bool,
    pub valid: bool,
    /// Last projected gaze centre per physical eye (`0 = left`, `1 = right`) as `[u, v]` in `[0.0, 1.0]`.
    pub eye_uv: [[f32; 2]; 2],
    pub state: TrackingState,
    pub blend: f32,
    pub valid_samples: u64,
    pub extension_enabled: bool,
    pub system_supported: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            enabled: false,
            valid: false,
            eye_uv: [[0.5, 0.5]; 2],
            state: TrackingState::Unavailable,
            blend: 0.0,
            valid_samples: 0,
            extension_enabled: false,
            system_supported: false,
        }
    }
}

/// Normalizes a 3D vector; returns `None` if non-finite or near-zero length.
pub fn normalize_vec3(v: [f32; 3]) -> Option<[f32; 3]> {
    if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
        return None;
    }
    let len_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if !len_sq.is_finite() || !(len_sq > 1e-10) {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    Some([v[0] * inv, v[1] * inv, v[2] * inv])
}

/// Projects a head-space (`VIEW`) gaze ray `(origin, dir)` into physical eye `eye` (`0 = left`, `1 = right`)
/// normalized image coordinates `[u, v]` in `[0.0, 1.0]` (`+u` right, `+v` down), using `convergence_meters`
/// IPD vergence when positive (`0.0` projects `dir` without IPD parallax).
pub fn project_gaze_to_eye_uv(
    origin: [f32; 3],
    dir: [f32; 3],
    eye: usize,
    ipd_meters: f32,
    convergence_meters: f32,
    w: FrustumTangents,
) -> Option<[f32; 2]> {
    if eye > 1 {
        return None;
    }
    if !origin[0].is_finite() || !origin[1].is_finite() || !origin[2].is_finite() {
        return None;
    }
    let dir = normalize_vec3(dir)?;
    if dir[2] >= -0.1 {
        return None;
    }
    let span_x = w.right - w.left;
    let span_y = w.up - w.down;
    if !span_x.is_finite() || !span_y.is_finite() || !(span_x > 1e-4) || !(span_y > 1e-4) {
        return None;
    }

    let ipd = if ipd_meters.is_finite() && ipd_meters > 0.0 && ipd_meters < 0.2 {
        ipd_meters
    } else {
        0.064
    };
    let eye_x = if eye == 0 { -0.5 } else { 0.5 } * ipd;

    let ray = if convergence_meters.is_finite() && convergence_meters > 0.0 {
        let fix = [
            origin[0] + convergence_meters * dir[0],
            origin[1] + convergence_meters * dir[1],
            origin[2] + convergence_meters * dir[2],
        ];
        [fix[0] - eye_x, fix[1], fix[2]]
    } else {
        dir
    };
    if !(ray[2] < -0.05) {
        return None;
    }

    let tx = ray[0] / (-ray[2]);
    let ty = ray[1] / (-ray[2]);
    let u = (tx - w.left) / span_x;
    let v = (w.up - ty) / span_y;
    if !u.is_finite() || !v.is_finite() {
        return None;
    }
    Some([cpp_clamp(u, 0.0, 1.0), cpp_clamp(v, 0.0, 1.0)])
}

/// Velocity-adaptive fixation deadband + saccade pass-through + blink hold-and-decay 3D gaze filter.
#[derive(Clone, Copy, Debug)]
pub struct GazeFilter {
    has_valid: bool,
    dir: [f32; 3],
    prev_raw_dir: [f32; 3],
    origin: [f32; 3],
    last_distinct_us: u64,
    last_hw_sample_time_ns: i64,
    last_tick_us: u64,
    last_valid_us: u64,
    saccade_until_us: u64,
    prev_step_dir: [f32; 3],
    active_blend: f32,
    state: TrackingState,
}

impl Default for GazeFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl GazeFilter {
    pub const fn new() -> Self {
        Self {
            has_valid: false,
            dir: [0.0, 0.0, -1.0],
            prev_raw_dir: [0.0, 0.0, -1.0],
            origin: [0.0, 0.0, 0.0],
            last_distinct_us: 0,
            last_hw_sample_time_ns: 0,
            last_tick_us: 0,
            last_valid_us: 0,
            saccade_until_us: 0,
            prev_step_dir: [0.0, 0.0, 0.0],
            active_blend: 0.0,
            state: TrackingState::Inactive,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn update(&mut self, valid: bool, origin: [f32; 3], dir: [f32; 3], now_ms: u64) {
        self.update_us(valid, origin, dir, now_ms.saturating_mul(1000), false, DEFAULTS);
    }

    pub fn update_us(
        &mut self,
        valid: bool,
        origin: [f32; 3],
        dir: [f32; 3],
        now_us: u64,
        duplicate_sample: bool,
        settings: Settings,
    ) {
        self.update_us_with_hw_time(valid, origin, dir, now_us, 0, duplicate_sample, settings);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_us_with_hw_time(
        &mut self,
        valid: bool,
        origin: [f32; 3],
        dir: [f32; 3],
        now_us: u64,
        sample_time_ns: i64,
        duplicate_sample: bool,
        settings: Settings,
    ) {
        let tick_dt_sec = if self.last_tick_us == 0 {
            0.0
        } else if now_us > self.last_tick_us {
            ((now_us - self.last_tick_us) as f32 * 1e-6).min(0.1)
        } else {
            0.0
        };
        // Clamp against concurrent threads sampling QPC slightly earlier before acquiring `STATE.lock()`
        // so out-of-order timestamps never fail `now_us >= last_distinct_us` / `last_valid_us` checks.
        let now_us = now_us.max(self.last_tick_us);
        self.last_tick_us = now_us;

        let norm_dir = if valid && origin[0].is_finite() && origin[1].is_finite() && origin[2].is_finite() {
            normalize_vec3(dir).filter(|d| d[2] < -0.1)
        } else {
            None
        };
        let raw_usable = norm_dir.is_some();

        if raw_usable && duplicate_sample && self.has_valid {
            if self.state == TrackingState::Active
                && now_us >= self.last_distinct_us
                && (now_us - self.last_distinct_us) <= K_MAX_DUPLICATE_HOLD_US
            {
                self.last_valid_us = self.last_valid_us.max(now_us);
                self.active_blend = 1.0;
                return;
            }
            // Stale/frozen sampleTime (> 150 ms without a new hardware sample): fall through as unusable.
        }

        if !duplicate_sample {
            if let Some(dir) = norm_dir {
                if !self.has_valid {
                    self.dir = dir;
                    self.prev_raw_dir = dir;
                    self.origin = origin;
                    self.has_valid = true;
                } else {
                    let sample_dt_sec = if self.last_distinct_us > 0 && now_us > self.last_distinct_us {
                        ((now_us - self.last_distinct_us) as f32 * 1e-6).min(0.1)
                    } else {
                        0.0
                    };
                    // Prefer hardware XrEyeGazeSampleTimeEXT interval for velocity so irregular consumer
                    // spacing never inflates fixation drift into a phantom velocity spike; without hardware
                    // timestamps, floor at 8 ms.
                    let vel_dt_sec = if sample_time_ns > 0
                        && self.last_hw_sample_time_ns > 0
                        && sample_time_ns > self.last_hw_sample_time_ns
                    {
                        ((sample_time_ns - self.last_hw_sample_time_ns) as f32 * 1e-9).clamp(0.002, 0.1)
                    } else if sample_dt_sec > 0.0 {
                        sample_dt_sec.max(0.008)
                    } else {
                        0.0
                    };
                    let dot = cpp_clamp(
                        self.dir[0] * dir[0] + self.dir[1] * dir[1] + self.dir[2] * dir[2],
                        -1.0,
                        1.0,
                    );
                    let delta_deg = dot.acos() * 57.2957795_f32;
                    // Measure single-sample angular velocity from raw-to-raw displacement (`prev_raw_dir -> dir`)
                    // rather than accumulated EMA lag (`self.dir -> dir`), so 10-20 deg/s smooth pursuit on
                    // 120-240 Hz eye trackers never inflates into phantom saccade snaps.
                    let raw_dot = cpp_clamp(
                        self.prev_raw_dir[0] * dir[0]
                            + self.prev_raw_dir[1] * dir[1]
                            + self.prev_raw_dir[2] * dir[2],
                        -1.0,
                        1.0,
                    );
                    let raw_step_deg = raw_dot.acos() * 57.2957795_f32;
                    let step_vec = [
                        dir[0] - self.prev_raw_dir[0],
                        dir[1] - self.prev_raw_dir[1],
                        dir[2] - self.prev_raw_dir[2],
                    ];
                    let step_dir = normalize_vec3(step_vec).unwrap_or([0.0; 3]);
                    let same_dir = self.prev_step_dir[0] * step_dir[0]
                        + self.prev_step_dir[1] * step_dir[1]
                        + self.prev_step_dir[2] * step_dir[2]
                        > 0.5;
                    let smoothing = if settings.smoothing.is_finite() {
                        cpp_clamp(settings.smoothing, 0.0, 0.95)
                    } else {
                        DEFAULTS.smoothing
                    };
                    let deadzone = if settings.deadzone.is_finite() { settings.deadzone } else { DEFAULTS.deadzone };
                    let fixation_tau = (0.120 * smoothing).clamp(0.0, 0.250);
                    let deadband_deg = (deadzone / 3.0).clamp(0.0, 3.5);
                    let slow_alpha = if fixation_tau <= 1e-5 {
                        1.0
                    } else {
                        1.0 - (-sample_dt_sec / fixation_tau).exp()
                    };
                    let angle_t = cpp_clamp((delta_deg - deadband_deg) / K_ANGLE_SPAN_DEG, 0.0, 1.0);
                    // Hardware-timed angular-velocity unlock once clearly outside the deadband (or on two
                    // consecutive same-direction steps) so high-rate saccades snap immediately while single
                    // noise spikes and slow fixation drift / smooth pursuit stay damped.
                    let vel_eligible = delta_deg > deadband_deg + 0.35 || (delta_deg > deadband_deg && same_dir);
                    let vel_t = if vel_eligible && vel_dt_sec >= 0.002 {
                        let vel_deg_s = raw_step_deg / vel_dt_sec;
                        let vel_lo = 40.0 + deadband_deg * 40.0 + smoothing * 30.0;
                        let vel_hi = vel_lo + 90.0;
                        cpp_clamp((vel_deg_s - vel_lo) / (vel_hi - vel_lo), 0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.prev_raw_dir = dir;
                    self.prev_step_dir = if raw_step_deg > 0.05 { step_dir } else { [0.0; 3] };
                    let mut t = angle_t.max(vel_t);
                    if t >= 0.85 {
                        self.saccade_until_us = self.saccade_until_us.max(now_us.saturating_add(K_SACCADE_TAIL_US));
                    }
                    // Keep saccade deceleration/landing crisp for K_SACCADE_TAIL_US while still moving above jitter floor.
                    if self.saccade_until_us > 0
                        && now_us <= self.saccade_until_us
                        && delta_deg > (deadband_deg * 0.5).max(0.25)
                    {
                        t = 1.0;
                    }
                    let smooth = t * t * (3.0 - 2.0 * t);
                    let alpha = slow_alpha + (1.0 - slow_alpha) * smooth;

                    let next_dir = [
                        self.dir[0] + (dir[0] - self.dir[0]) * alpha,
                        self.dir[1] + (dir[1] - self.dir[1]) * alpha,
                        self.dir[2] + (dir[2] - self.dir[2]) * alpha,
                    ];
                    self.dir = normalize_vec3(next_dir).unwrap_or(dir);
                    for i in 0..3 {
                        self.origin[i] += (origin[i] - self.origin[i]) * alpha;
                    }
                }
                self.last_distinct_us = self.last_distinct_us.max(now_us);
                if sample_time_ns > 0 {
                    self.last_hw_sample_time_ns = self.last_hw_sample_time_ns.max(sample_time_ns);
                }
                self.last_valid_us = self.last_valid_us.max(now_us);
                self.active_blend = 1.0;
                self.state = TrackingState::Active;
                return;
            }
        }

        if self.has_valid && now_us >= self.last_valid_us && (now_us - self.last_valid_us) <= K_BLINK_HOLD_US {
            self.active_blend = 1.0;
            self.prev_step_dir = [0.0; 3];
            self.state = TrackingState::HoldingBlink;
            return;
        }

        self.state = TrackingState::Inactive;
        self.saccade_until_us = 0;
        self.prev_step_dir = [0.0; 3];
        self.active_blend *= (-tick_dt_sec / K_DECAY_TAU_SEC).exp();
        if self.active_blend < 0.001 {
            self.active_blend = 0.0;
            self.has_valid = false;
            self.last_hw_sample_time_ns = 0;
            self.last_distinct_us = 0;
        }
    }

    pub fn state(&self) -> TrackingState {
        self.state
    }
    pub fn active_blend(&self) -> f32 {
        self.active_blend
    }
    pub fn has_direction(&self) -> bool {
        self.has_valid || self.active_blend > 0.0
    }
    pub fn direction(&self) -> [f32; 3] {
        self.dir
    }
    pub fn origin(&self) -> [f32; 3] {
        self.origin
    }
}

fn openxr_idle_state(xr_snap: &XrGazeSnapshot) -> TrackingState {
    if xr_snap.extension_enabled
        && xr_snap.instance_ready
        && (xr_snap.system_supported || xr_snap.bound_any)
    {
        if xr_snap.system_supported && xr_snap.bound_checked && !xr_snap.bound_any {
            TrackingState::Unbound
        } else {
            TrackingState::Inactive
        }
    } else {
        TrackingState::Unavailable
    }
}

struct State {
    settings: Settings,
    /// Parsed from the ini during a poll, applied with the foveated settings (`None`: no gaze keys seen).
    pending: Option<Settings>,
    status: Status,
    /// Coherent per-frame snapshot latched at frame start (`latch_frame`) so VRS, lighting, RT/PT, NR, and both
    /// eyes of DLSS/DLSS-RR shade with the exact same stereo gaze pair regardless of eye order or concurrent `tick()`.
    frame_latched: Status,
    nr_latched_live: bool,
    nr_latched_centre: [[f32; 2]; 2],
    has_frame_latch: bool,
    filter: GazeFilter,
    last_xr_seq: u64,
    prev_xr_test_active: bool,
    last_windows: [FrustumTangents; 2],
    have_last_windows: [bool; 2],
    logged_windows: bool,
    nr_smooth: NrHoldSmooth,
}

impl State {
    const fn new() -> Self {
        let initial_status = Status {
            enabled: false,
            valid: false,
            eye_uv: [[0.5, 0.5]; 2],
            state: TrackingState::Unavailable,
            blend: 0.0,
            valid_samples: 0,
            extension_enabled: false,
            system_supported: false,
        };
        Self {
            settings: DEFAULTS,
            pending: None,
            status: initial_status,
            frame_latched: initial_status,
            nr_latched_live: false,
            nr_latched_centre: [[0.5; 2]; 2],
            has_frame_latch: false,
            filter: GazeFilter::new(),
            last_xr_seq: 0,
            prev_xr_test_active: false,
            last_windows: [FrustumTangents { left: 0.0, right: 0.0, down: 0.0, up: 0.0 }; 2],
            have_last_windows: [false; 2],
            logged_windows: false,
            nr_smooth: NrHoldSmooth::new(),
        }
    }

    fn reset_tracking(&mut self, idle_state: TrackingState) {
        self.filter = GazeFilter::new();
        self.last_xr_seq = 0;
        self.prev_xr_test_active = false;
        self.status.valid = false;
        self.status.blend = 0.0;
        self.status.state = idle_state;
        self.nr_smooth = NrHoldSmooth::new();
        self.frame_latched = self.status;
        self.nr_latched_live = false;
        self.nr_latched_centre = [[0.5; 2]; 2];
        self.has_frame_latch = false;
        HAS_FRAME_LATCH.store(false, Ordering::Release);
        LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
        VRCAM_PENDING_MAIN.store(false, Ordering::Relaxed);
    }

    fn resolved_status(&self) -> Status {
        if self.has_frame_latch {
            self.frame_latched
        } else {
            self.status
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());
static ENABLED: AtomicBool = AtomicBool::new(false);
static HAS_FRAME_LATCH: AtomicBool = AtomicBool::new(false);
static LAST_CONSUMED_SEQ: AtomicU64 = AtomicU64::new(0);
/// In 2-view stereo (`xr_engine_stereo=0`), `VRCAM` (`side == 1`) prepares before `MAIN` (`side == 0`).
/// When `VRCAM` latches a frame, this flag tells the paired `MAIN` prepare to reuse that exact latch.
static VRCAM_PENDING_MAIN: AtomicBool = AtomicBool::new(false);
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}
fn log(text: &str) {
    cvr_host::log::write(text);
}

/// The tangents of the image the engine renders for physical eye `eye`: the asymmetric eye
/// window when the port renders one, otherwise the symmetric game frustum.
#[cfg(not(feature = "rust-build"))]
fn rendered_window(_eye: usize) -> Option<FrustumTangents> {
    None
}
#[cfg(feature = "rust-build")]
fn rendered_window(eye: usize) -> Option<FrustumTangents> {
    if eye > 1 {
        return None;
    }
    let asym = if crate::eye_windows::projection_active() {
        crate::eye_windows::eye_windows(true)
    } else {
        None
    };
    let w = match asym {
        Some(w) => FrustumTangents { left: w[eye].l, right: w[eye].r, down: w[eye].d, up: w[eye].u },
        None => {
            let mut h = crate::vr_core_settings::GetGameRenderFovDeg();
            let mut v = crate::vr_core_settings::GetGameRenderVerticalFovDeg();
            if !(h > 1.0 && h < 170.0) {
                h = cvr_xr::runtime_info::RUNTIME.horizontal_fov_deg.load();
            }
            if !(v > 1.0 && v < 179.0) {
                v = cvr_xr::runtime_info::RUNTIME.vertical_fov_deg.load();
            }
            if !(h > 1.0 && h < 170.0 && v > 1.0 && v < 179.0) {
                return None;
            }
            let (tx, ty) = ((h * 0.5).to_radians().tan(), (v * 0.5).to_radians().tan());
            FrustumTangents { left: -tx, right: tx, down: -ty, up: ty }
        }
    };
    (w.left < w.right && w.down < w.up && w.left < 0.0 && w.right > 0.0 && w.up > 0.0 && w.down < 0.0).then_some(w)
}

pub fn normalize(mut s: Settings) -> Settings {
    s.enabled = (s.enabled != 0) as i32;
    s.smoothing = if s.smoothing.is_finite() { cpp_clamp(s.smoothing, 0.0, 0.95) } else { DEFAULTS.smoothing };
    s.deadzone = if s.deadzone.is_finite() { cpp_clamp(s.deadzone, 0.0, 10.0) } else { DEFAULTS.deadzone };
    s
}
pub fn get_settings() -> Settings {
    state().settings
}
pub fn set_settings(s: Settings) {
    let s = normalize(s);
    let xr_snap = live_xr_snapshot();
    let mut g = state();
    if g.settings.enabled != s.enabled {
        log(&std::format!("[eye-gaze] eye-tracked foveation {}\n", if s.enabled != 0 { "on" } else { "off" }));
        if s.enabled == 0 && !NR_GAZE_WANTED.load(Ordering::Acquire) {
            let idle = openxr_idle_state(&xr_snap);
            g.reset_tracking(idle);
        }
    }
    g.settings = s;
    g.status.enabled = s.enabled != 0;
    ENABLED.store(s.enabled != 0, Ordering::Release);
}
pub fn set_enabled(enabled: bool) {
    let xr_snap = live_xr_snapshot();
    let mut g = state();
    let next = enabled as i32;
    if g.settings.enabled != next {
        log(&std::format!("[eye-gaze] eye-tracked foveation {}\n", if enabled { "on" } else { "off" }));
        if !enabled && !NR_GAZE_WANTED.load(Ordering::Acquire) {
            let idle = openxr_idle_state(&xr_snap);
            g.reset_tracking(idle);
        }
    }
    g.settings.enabled = next;
    g.status.enabled = enabled;
    ENABLED.store(enabled, Ordering::Release);
}
pub fn get_status() -> Status {
    state().status
}
pub fn status() -> Status {
    get_status()
}

/// Seeds pending gaze settings with `DEFAULTS` before an INI parse pass so removed keys revert cleanly.
pub fn seed_pending() {
    state().pending = Some(DEFAULTS);
}

/// Clears any unapplied pending gaze settings when a poll aborts early.
pub fn clear_pending() {
    state().pending = None;
}

/// One ini line into the pending gaze settings; false when it is not a gaze key.
///
/// # Safety
/// `line` is a C string.
pub unsafe fn parse_setting(line: *const c_char) -> bool {
    let mut g = state();
    let mut s = g.pending.unwrap_or(g.settings);
    let (mut number, mut amount) = (0i32, 0f32);
    // SAFETY: the caller's line; each field converted into its own type.
    let hit = unsafe {
        if scan(line, c"xr_eye_tracked_foveation = %d", &[ptr(&mut number)]) == 1
            || scan(line, c"xr_foveated_eye_tracked = %d", &[ptr(&mut number)]) == 1
        {
            s.enabled = number;
            true
        } else if scan(line, c"xr_eye_gaze_smoothing = %f", &[ptr(&mut amount)]) == 1 {
            s.smoothing = amount;
            true
        } else if scan(line, c"xr_eye_gaze_deadzone = %f", &[ptr(&mut amount)]) == 1 {
            s.deadzone = amount;
            true
        } else {
            false
        }
    };
    if hit {
        g.pending = Some(s);
    }
    hit
}

/// Applies the settings parsed since `seed_pending()`.
pub fn apply_pending() {
    let pending = state().pending.take();
    if let Some(s) = pending {
        set_settings(s);
    }
}

pub fn settings_text(s: Settings) -> std::ffi::CString {
    let s = normalize(s);
    format(
        c"xr_eye_tracked_foveation=%d\nxr_eye_gaze_smoothing=%.2f\nxr_eye_gaze_deadzone=%.2f\n",
        &[Arg::I(s.enabled), Arg::F(s.smoothing as f64), Arg::F(s.deadzone as f64)],
    )
}

/// # Safety
/// `file` is an open C runtime FILE.
pub unsafe fn write_settings(file: *mut c_void, s: Settings) {
    // SAFETY: the caller's FILE.
    unsafe { cvr_crt::fputs_to(file, &settings_text(s)) };
}

/// # Safety
/// `file` is an open C runtime FILE.
pub unsafe fn write_current_settings(file: *mut c_void) {
    // SAFETY: the caller's FILE.
    unsafe { write_settings(file, get_settings()) };
}

fn tick_with_inputs(
    g: &mut State,
    now_us: u64,
    xr_snap: &XrGazeSnapshot,
    windows: [Option<FrustumTangents>; 2],
    ipd_meters: f32,
) {
    g.status.enabled = g.settings.enabled != 0;
    g.status.extension_enabled = xr_snap.extension_enabled;
    g.status.system_supported = xr_snap.system_supported;
    g.status.valid_samples = xr_snap.valid_samples;

    let idle = openxr_idle_state(xr_snap);
    if g.settings.enabled == 0 && !NR_GAZE_WANTED.load(Ordering::Acquire) {
        g.reset_tracking(idle);
        return;
    }

    for (eye, w) in windows.iter().enumerate() {
        if let Some(w) = *w {
            g.last_windows[eye] = w;
            g.have_last_windows[eye] = true;
            if !g.logged_windows && eye == 0 {
                g.logged_windows = true;
                log(&std::format!(
                    "[eye-gaze] eye window tangents l={:.3} r={:.3} u={:.3} d={:.3}\n",
                    w.left, w.right, w.up, w.down
                ));
            }
        }
    }

    let settings = g.settings;
    if !xr_snap.instance_ready && !xr_snap.test_active {
        g.last_xr_seq = 0;
        LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
    }
    if g.prev_xr_test_active != xr_snap.test_active {
        g.filter = GazeFilter::new();
        g.last_xr_seq = 0;
        LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
        g.prev_xr_test_active = xr_snap.test_active;
    }
    let xr_fresh_window = xr_snap.sample_valid && now_us.saturating_sub(xr_snap.sample_us) <= XR_FRESH_US;
    // Monotonic sequence check: unseen `sample_seq > g.last_xr_seq` is always applied even if the XR thread
    // double-polled the same hardware timestamp before the next frame; stale `sample_seq <= g.last_xr_seq`
    // (e.g. a concurrent thread arriving late) is treated as duplicate and never rewinds `g.last_xr_seq`.
    let xr_dup = if xr_snap.sample_seq != 0 {
        xr_snap.sample_seq <= g.last_xr_seq
    } else {
        xr_snap.duplicate_sample
    };
    let xr_has_fresh = xr_fresh_window && !xr_dup;
    let xr_continuing = (xr_snap.bound_any || xr_snap.test_active) && g.filter.has_direction();

    if xr_has_fresh || xr_continuing {
        if xr_fresh_window {
            if !xr_dup {
                g.last_xr_seq = g.last_xr_seq.max(xr_snap.sample_seq);
                LAST_CONSUMED_SEQ.fetch_max(xr_snap.sample_seq, Ordering::Relaxed);
            }
            g.filter.update_us_with_hw_time(
                true,
                xr_snap.origin,
                xr_snap.dir,
                now_us,
                xr_snap.sample_time_ns,
                xr_dup,
                settings,
            );
        } else {
            g.filter.update_us_with_hw_time(false, [0.0; 3], [0.0, 0.0, -1.0], now_us, 0, false, settings);
        }
    } else if g.filter.has_direction() {
        g.filter.update_us_with_hw_time(false, [0.0; 3], [0.0, 0.0, -1.0], now_us, 0, false, settings);
    }

    if !g.filter.has_direction() {
        g.status.valid = false;
        g.status.blend = 0.0;
        g.status.state = idle;
        if !g.has_frame_latch {
            g.frame_latched = g.status;
        }
        return;
    }

    if !g.have_last_windows[0] || !g.have_last_windows[1] {
        g.status.valid = false;
        g.status.blend = 0.0;
        g.status.state = TrackingState::Inactive;
        if !g.has_frame_latch {
            g.frame_latched = g.status;
        }
        return;
    }

    for eye in 0..2 {
        let Some(uv) = project_gaze_to_eye_uv(
            g.filter.origin(),
            g.filter.direction(),
            eye,
            ipd_meters,
            K_DEFAULT_CONVERGENCE_M,
            g.last_windows[eye],
        ) else {
            g.status.valid = false;
            g.status.blend = 0.0;
            g.status.state = TrackingState::Inactive;
            if !g.has_frame_latch {
                g.frame_latched = g.status;
            }
            return;
        };
        g.status.eye_uv[eye] = uv;
    }

    g.status.state = g.filter.state();
    g.status.blend = g.filter.active_blend();
    g.status.valid = g.status.blend > 0.0;
    if !g.has_frame_latch {
        g.frame_latched = g.status;
    }
}

fn now_us() -> u64 {
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut t, mut f) = (0i64, 0i64);
    // SAFETY: plain out-parameters.
    unsafe {
        QueryPerformanceFrequency(&mut f);
        QueryPerformanceCounter(&mut t);
    }
    if f <= 0 || t <= 0 {
        return 0;
    }
    let whole = (t / f) as u64;
    let rem = (t % f) as u64;
    whole.saturating_mul(1_000_000).saturating_add(rem.saturating_mul(1_000_000) / f as u64)
}

#[cfg(feature = "rust-build")]
fn live_xr_snapshot() -> XrGazeSnapshot {
    cvr_xr::eye_gaze::snapshot()
}
#[cfg(not(feature = "rust-build"))]
fn live_xr_snapshot() -> XrGazeSnapshot {
    XrGazeSnapshot::default()
}

#[cfg(feature = "rust-build")]
fn live_xr_poll_latest_if_newer(last_consumed_seq: u64) -> Option<XrGazeSnapshot> {
    cvr_xr::eye_gaze::poll_latest_if_newer(last_consumed_seq)
}
#[cfg(not(feature = "rust-build"))]
fn live_xr_poll_latest_if_newer(_last_consumed_seq: u64) -> Option<XrGazeSnapshot> {
    None
}

#[cfg(feature = "rust-build")]
fn live_ipd() -> f32 {
    cvr_xr::runtime_info::RUNTIME.ipd.load()
}
#[cfg(not(feature = "rust-build"))]
fn live_ipd() -> f32 {
    0.064
}

/// Fixation-hold easing constants for Foveated Neural Rendering's moving window:
/// while the eye fixates inside `NR_SMOOTH_RADIUS`, the NR crop holds rock-still (zero micro-jitter
/// & zero motion-shift overhead); when the eye looks away it glides smoothly with both eyes locked together.
const NR_SMOOTH_TAU_SEC: f32 = 0.15;
const NR_SMOOTH_RADIUS: f32 = 0.05;
const NR_GLIDE_TAU_SEC: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
struct NrHoldSmooth {
    gaze: [[f32; 2]; 2],
    centre: [[f32; 2]; 2],
    moving: bool,
    last_us: u64,
    live: bool,
}

impl NrHoldSmooth {
    const fn new() -> Self {
        Self { gaze: [[0.5; 2]; 2], centre: [[0.5; 2]; 2], moving: false, last_us: 0, live: false }
    }

    fn update(&mut self, target: Option<[[f32; 2]; 2]>, now_us: u64, strength: f32) {
        let Some(target) = target.filter(|t| t.iter().flatten().all(|v| v.is_finite())) else {
            self.live = false;
            return;
        };
        let strength = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
        if !self.live || strength <= 0.0 {
            *self = Self { gaze: target, centre: target, moving: false, last_us: now_us, live: true };
            return;
        }
        let dt = (now_us.saturating_sub(self.last_us) as f32 * 1e-6).min(0.1);
        self.last_us = now_us.max(self.last_us);
        let ease = |tau: f32| if tau > 1e-5 { 1.0 - (-dt / tau).exp() } else { 1.0 };
        let toward = |from: &mut [[f32; 2]; 2], to: [[f32; 2]; 2], a: f32| {
            for (f, t) in from.iter_mut().zip(to) {
                f[0] += (t[0] - f[0]) * a;
                f[1] += (t[1] - f[1]) * a;
            }
        };
        toward(&mut self.gaze, target, ease(NR_SMOOTH_TAU_SEC * strength));
        let off = |s: &Self| {
            (0..2)
                .map(|e| (s.gaze[e][0] - s.centre[e][0]).hypot(s.gaze[e][1] - s.centre[e][1]))
                .fold(0.0f32, f32::max)
        };
        let radius = NR_SMOOTH_RADIUS * strength;
        if off(self) > radius {
            self.moving = true;
        }
        if self.moving {
            let gaze = self.gaze;
            toward(&mut self.centre, gaze, ease(NR_GLIDE_TAU_SEC));
            if off(self) < radius * 0.25 {
                self.moving = false;
            }
        }
    }
}

/// True while Foveated Neural Rendering wants eye-gaze tracking even if `xr_eye_tracked_foveation == 0`.
static NR_GAZE_WANTED: AtomicBool = AtomicBool::new(false);

/// Consumes a fresh valid `XrGazeSnapshot` at frame start without advancing dropout/blink decay clocks
/// (which remain paced once per game Present in `tick()`). Returns `true` if a newer sample was applied.
fn refresh_with_inputs(
    g: &mut State,
    now_us: u64,
    xr_snap: &XrGazeSnapshot,
    windows: [Option<FrustumTangents>; 2],
    ipd_meters: f32,
) -> bool {
    if g.settings.enabled == 0 && !NR_GAZE_WANTED.load(Ordering::Acquire) {
        return false;
    }
    if !xr_snap.sample_valid || now_us.saturating_sub(xr_snap.sample_us) > XR_FRESH_US {
        return false;
    }
    let seq_stale = xr_snap.sample_seq != 0
        && xr_snap.sample_seq <= g.last_xr_seq
        && g.prev_xr_test_active == xr_snap.test_active;
    if seq_stale || (xr_snap.sample_seq == 0 && xr_snap.duplicate_sample) {
        return false;
    }
    tick_with_inputs(g, now_us, xr_snap, windows, ipd_meters);
    true
}

/// Latches one coherent eye-gaze stereo pair at the start of frame preparation (shared across VRS,
/// foveated lighting, RT/PT, foveated NR, and both eyes of DLSS/DLSS-RR for the entire frame).
///
/// Polls OpenXR on demand when active (throttled to 2 ms) via an atomic fast path, filters any newer
/// hardware sample, and publishes an immutable per-frame snapshot so concurrent `tick()` updates or
/// reversed eye order (`MainIsRightEye`) can never cause cross-eye tear or intra-frame pass misalignment.
pub fn latch_frame() {
    let enabled = ENABLED.load(Ordering::Acquire);
    let nr_wanted = NR_GAZE_WANTED.load(Ordering::Acquire);
    if !enabled && !nr_wanted {
        return;
    }
    let last_consumed = LAST_CONSUMED_SEQ.load(Ordering::Relaxed);
    let fresh = live_xr_poll_latest_if_newer(last_consumed).filter(|s| s.sample_valid);
    let (now, ipd, windows, fnr) = if fresh.is_some() {
        let fnr = nr_wanted.then(crate::foveated_nr::get_settings);
        (now_us(), live_ipd(), [rendered_window(0), rendered_window(1)], fnr)
    } else {
        (0, 0.064, [None, None], None)
    };
    let mut g = state();
    if g.settings.enabled == 0 && !NR_GAZE_WANTED.load(Ordering::Acquire) {
        return;
    }
    if let Some(xr_snap) = fresh {
        if refresh_with_inputs(&mut g, now, &xr_snap, windows, ipd) {
            if let Some(fnr) = fnr {
                let strength = if fnr.gaze_smooth != 0 { fnr.gaze_smoothing / 100.0 } else { 0.0 };
                let target = (g.status.valid && g.status.blend > 0.0).then_some(g.status.eye_uv);
                g.nr_smooth.update(target, now, strength);
            }
        }
    }
    g.frame_latched = g.status;
    g.nr_latched_live = g.nr_smooth.live;
    g.nr_latched_centre = g.nr_smooth.centre;
    g.has_frame_latch = true;
    HAS_FRAME_LATCH.store(true, Ordering::Release);
}

/// Latches once per stereo pair for non-engine-stereo paths (2-view stereo, AER, mono):
/// - `side == 1` (`VRCAM`, which prepares before `MAIN` in 2-view stereo) latches immediately and arms
///   `VRCAM_PENDING_MAIN` so the paired `MAIN` view reuses the exact same stereo gaze snapshot.
/// - `side == 0` (`MAIN`) consumes `VRCAM_PENDING_MAIN` without re-latching in 2-view stereo, or latches
///   freshly in AER / mono when no `VRCAM` prepared first.
pub fn latch_frame_for_view(side: i32) {
    if !ENABLED.load(Ordering::Acquire) && !NR_GAZE_WANTED.load(Ordering::Acquire) {
        VRCAM_PENDING_MAIN.store(false, Ordering::Relaxed);
        return;
    }
    match side {
        1 => {
            latch_frame();
            VRCAM_PENDING_MAIN.store(true, Ordering::Release);
        }
        0 => {
            if !VRCAM_PENDING_MAIN.swap(false, Ordering::AcqRel) {
                latch_frame();
            }
        }
        _ => {}
    }
}

/// Clears any latched world-frame gaze snapshot (e.g. when entering 1-eye flat menus/loading) so consumers
/// follow live `tick()` status rather than a frozen pre-menu world frame.
pub fn clear_frame_latch() {
    let had_pending = VRCAM_PENDING_MAIN.swap(false, Ordering::Relaxed);
    if !HAS_FRAME_LATCH.load(Ordering::Acquire) && !had_pending {
        return;
    }
    let mut g = state();
    g.has_frame_latch = false;
    g.frame_latched = g.status;
    g.nr_latched_live = g.nr_smooth.live;
    g.nr_latched_centre = g.nr_smooth.centre;
    HAS_FRAME_LATCH.store(false, Ordering::Release);
}

/// Once per game Present: read the newest OpenXR eye-gaze snapshot and advance 3D filtering.
pub fn tick() {
    let fnr = crate::foveated_nr::get_settings();
    #[cfg(feature = "rust-build")]
    let nr_on = unsafe { core::ptr::read_volatile(&raw const crate::neural_render::CyberpunkVR_NrEnable) } != 0;
    #[cfg(not(feature = "rust-build"))]
    let nr_on = false;
    NR_GAZE_WANTED.store(nr_on && fnr.enabled != 0 && fnr.gaze != 0, Ordering::Release);
    let now_us = now_us();
    let xr_snap = live_xr_snapshot();
    let ipd = live_ipd();
    let windows = [rendered_window(0), rendered_window(1)];
    let mut g = state();
    tick_with_inputs(&mut g, now_us, &xr_snap, windows, ipd);
    let strength = if fnr.gaze_smooth != 0 { fnr.gaze_smoothing / 100.0 } else { 0.0 };
    let target = (g.status.valid && g.status.blend > 0.0).then_some(g.status.eye_uv);
    g.nr_smooth.update(target, now_us, strength);
    if !g.has_frame_latch {
        g.nr_latched_live = g.nr_smooth.live;
        g.nr_latched_centre = g.nr_smooth.centre;
    }
}

/// Resolved foveated NR region centre for physical `eye` (`0 = left`, `1 = right`) as `[u, v]` of its rendered image,
/// eased by `NrHoldSmooth` and blended with `base_axis` on blinks/tracking loss. Returns `(centre, gaze_active)`.
pub fn nr_centre(eye: usize, base_axis: [f32; 2]) -> ([f32; 2], bool) {
    if eye > 1 || !NR_GAZE_WANTED.load(Ordering::Acquire) {
        return (base_axis, false);
    }
    let (valid, blend, uv) = {
        let g = state();
        let s = g.resolved_status();
        let (nr_live, centre) = if g.has_frame_latch {
            (g.nr_latched_live, g.nr_latched_centre[eye])
        } else {
            (g.nr_smooth.live, g.nr_smooth.centre[eye])
        };
        (s.valid && nr_live, s.blend, centre)
    };
    if !valid || !(blend > 0.0) || !uv[0].is_finite() || !uv[1].is_finite() {
        return (base_axis, false);
    }
    let t = blend.min(1.0);
    ([base_axis[0] + (uv[0] - base_axis[0]) * t, base_axis[1] + (uv[1] - base_axis[1]) * t], true)
}

fn resolve_eye_uv(
    base_axis: [f32; 2],
    width_percent: f32,
    height_percent: f32,
    user_offset_x_percent: f32,
    user_offset_y_percent: f32,
    blend: f32,
    uv: [f32; 2],
) -> ([f32; 2], f32, f32) {
    let w_pct = if width_percent.is_finite() { cpp_clamp(width_percent, 20.0, 100.0) } else { 70.0 };
    let h_pct = if height_percent.is_finite() { cpp_clamp(height_percent, 20.0, 100.0) } else { 65.0 };
    let half_w = (w_pct * 0.005).min(0.5);
    let half_h = (h_pct * 0.005).min(0.5);
    let bx = if base_axis[0].is_finite() { cpp_clamp(base_axis[0], 0.0, 1.0) } else { 0.5 };
    let by = if base_axis[1].is_finite() { cpp_clamp(base_axis[1], 0.0, 1.0) } else { 0.5 };
    let ox = if user_offset_x_percent.is_finite() { user_offset_x_percent } else { 0.0 };
    let oy = if user_offset_y_percent.is_finite() { user_offset_y_percent } else { 0.0 };

    let fixed_x = cpp_clamp(bx + ox * 0.01, half_w, 1.0 - half_w);
    let fixed_y = cpp_clamp(by + oy * 0.01, half_h, 1.0 - half_h);
    let gaze_x = cpp_clamp(uv[0], half_w, 1.0 - half_w);
    let gaze_y = cpp_clamp(uv[1], half_h, 1.0 - half_h);
    let t = cpp_clamp(blend, 0.0, 1.0);
    let eff_x = cpp_clamp(fixed_x + (gaze_x - fixed_x) * t, half_w, 1.0 - half_w);
    let eff_y = cpp_clamp(fixed_y + (gaze_y - fixed_y) * t, half_h, 1.0 - half_h);
    let eff_ox = (eff_x - bx) * 100.0;
    let eff_oy = (eff_y - by) * 100.0;
    ([eff_x, eff_y], eff_ox, eff_oy)
}

/// Resolves the placed foveation centre for physical `eye` (`0 = left`, `1 = right`) on `0.2.6`.
///
/// Returns `(gaze_axis_uv, effective_offset_x_percent, effective_offset_y_percent, driving)`:
/// - When `enabled == 0` or `blend <= 0.0`, returns `(None, user_offset_x_percent, user_offset_y_percent, false)`
///   so `foveated::center_region` places the centre identically to fixed `0.2.6`.
/// - When `blend > 0.0`, clamps both the fixed axis (`base_axis + user_offset / 100`) and the projected gaze UV
///   to `[half_w, 1 - half_w]` × `[half_h, 1 - half_h]` before lerping by `blend`, so peripheral gaze reaches the
///   full image boundary without `OFFSET_RANGE` (`±25%`) clipping and post-blink decay moves inward immediately
///   without sticking on the image edge.
pub fn resolve_eye_center(
    eye: usize,
    base_axis: [f32; 2],
    width_percent: f32,
    height_percent: f32,
    user_offset_x_percent: f32,
    user_offset_y_percent: f32,
) -> (Option<[f32; 2]>, f32, f32, bool) {
    let (enabled, valid, blend, st, uv) = {
        let g = state();
        let s = g.resolved_status();
        let idx = eye.min(1);
        (g.settings.enabled != 0, s.valid, s.blend, s.state, s.eye_uv[idx])
    };
    if eye > 1 || !enabled || !valid || !(blend > 0.0) {
        return (None, user_offset_x_percent, user_offset_y_percent, false);
    }
    let (eff_uv, eff_ox, eff_oy) = resolve_eye_uv(
        base_axis,
        width_percent,
        height_percent,
        user_offset_x_percent,
        user_offset_y_percent,
        blend,
        uv,
    );
    (Some(eff_uv), eff_ox, eff_oy, st.is_driving())
}

/// Atomically resolves both eyes' foveation centres from the current frame-latched stereo pair.
pub fn resolve_eye_centers(
    base_axes: [[f32; 2]; 2],
    width_percent: f32,
    height_percent: f32,
    user_offset_x_percent: f32,
    user_offset_y_percent: f32,
) -> [Option<[f32; 2]>; 2] {
    let (enabled, valid, blend, eye_uv) = {
        let g = state();
        let s = g.resolved_status();
        (g.settings.enabled != 0, s.valid, s.blend, s.eye_uv)
    };
    if !enabled || !valid || !(blend > 0.0) {
        return [None, None];
    }
    [0, 1].map(|eye| {
        Some(
            resolve_eye_uv(
                base_axes[eye],
                width_percent,
                height_percent,
                user_offset_x_percent,
                user_offset_y_percent,
                blend,
                eye_uv[eye],
            )
            .0,
        )
    })
}

#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) struct TestGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl Drop for TestGuard {
    fn drop(&mut self) {
        let mut g = state();
        *g = State::new();
        ENABLED.store(false, Ordering::Release);
        HAS_FRAME_LATCH.store(false, Ordering::Release);
        LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
        VRCAM_PENDING_MAIN.store(false, Ordering::Relaxed);
        NR_GAZE_WANTED.store(false, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) fn test_guard() -> TestGuard {
    let guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut g = state();
    *g = State::new();
    ENABLED.store(false, Ordering::Release);
    HAS_FRAME_LATCH.store(false, Ordering::Release);
    LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
    VRCAM_PENDING_MAIN.store(false, Ordering::Relaxed);
    NR_GAZE_WANTED.store(false, Ordering::Release);
    TestGuard(guard)
}

#[cfg(test)]
pub(crate) fn set_test_gaze(
    enabled: bool,
    valid: bool,
    tracking_state: TrackingState,
    blend: f32,
    eye_uv: [[f32; 2]; 2],
) {
    let mut g = state();
    g.settings.enabled = enabled as i32;
    g.status.enabled = enabled;
    g.status.valid = valid;
    g.status.state = tracking_state;
    g.status.blend = blend;
    g.status.eye_uv = eye_uv;
    g.frame_latched = g.status;
    ENABLED.store(enabled, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn sym_window() -> FrustumTangents {
        FrustumTangents { left: -1.0, right: 1.0, down: -1.0, up: 1.0 }
    }

    fn reset_global() {
        let mut g = state();
        *g = State::new();
        ENABLED.store(false, Ordering::Release);
        HAS_FRAME_LATCH.store(false, Ordering::Release);
        LAST_CONSUMED_SEQ.store(0, Ordering::Relaxed);
        VRCAM_PENDING_MAIN.store(false, Ordering::Relaxed);
        NR_GAZE_WANTED.store(false, Ordering::Release);
    }

    #[test]
    fn filter_fixation_jitter_vs_saccade() {
        let mut f = GazeFilter::new();
        f.update_us(true, [0.0, 0.0, 0.0], [0.0, 0.0, -1.0], 10_000, false, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Active);
        assert_eq!(f.active_blend(), 1.0);

        // 0.25 deg jitter (< 0.5 deg deadband): heavily damped
        let jitter_rad = 0.25_f32.to_radians();
        let jitter_dir = [jitter_rad.sin(), 0.0, -jitter_rad.cos()];
        f.update_us(true, [0.0, 0.0, 0.0], jitter_dir, 21_111, false, DEFAULTS);
        let after_jitter_deg = f.direction()[0].asin().to_degrees();
        assert!(after_jitter_deg < 0.05, "jitter leaked: {after_jitter_deg}");

        // 8 deg saccade (> K_SACCADE_DEG 1.7 deg): immediate snap (alpha = 1)
        let sac_rad = 8.0_f32.to_radians();
        let sac_dir = [sac_rad.sin(), 0.0, -sac_rad.cos()];
        f.update_us(true, [0.0, 0.0, 0.0], sac_dir, 32_222, false, DEFAULTS);
        assert!((f.direction()[0] - sac_dir[0]).abs() < 1e-4);
        assert!((f.direction()[2] - sac_dir[2]).abs() < 1e-4);
    }

    #[test]
    fn filter_smoothing_and_deadzone_controls_adjust_response() {
        let jitter_rad = 0.8_f32.to_radians();
        let step_dir = [jitter_rad.sin(), 0.0, -jitter_rad.cos()];

        let mut raw_filter = GazeFilter::new();
        let raw_cfg = Settings { enabled: 1, smoothing: 0.0, deadzone: 0.0 };
        raw_filter.update_us(true, [0.0; 3], [0.0, 0.0, -1.0], 10_000, false, raw_cfg);
        raw_filter.update_us(true, [0.0; 3], step_dir, 20_000, false, raw_cfg);
        assert!((raw_filter.direction()[0] - step_dir[0]).abs() < 1e-4);

        let mut heavy_filter = GazeFilter::new();
        let heavy_cfg = Settings { enabled: 1, smoothing: 0.95, deadzone: 6.0 };
        heavy_filter.update_us(true, [0.0; 3], [0.0, 0.0, -1.0], 10_000, false, heavy_cfg);
        heavy_filter.update_us(true, [0.0; 3], step_dir, 20_000, false, heavy_cfg);
        assert!(heavy_filter.direction()[0] < step_dir[0] * 0.15);
    }

    #[test]
    fn filter_blink_hold_and_decay() {
        let mut f = GazeFilter::new();
        let rad = 10.0_f32.to_radians();
        f.update_us(true, [0.0, 0.0, 0.0], [rad.sin(), 0.0, -rad.cos()], 100_000, false, DEFAULTS);
        let held_dir = f.direction();

        // Blink at +200 ms (<= 350 ms hold): HoldingBlink, blend stays 1.0
        f.update_us(false, [0.0; 3], [0.0, 0.0, -1.0], 300_000, false, DEFAULTS);
        assert_eq!(f.state(), TrackingState::HoldingBlink);
        assert_eq!(f.active_blend(), 1.0);
        assert_eq!(f.direction(), held_dir);

        // At +450 ms (> 350 ms): Inactive and decaying smoothly
        f.update_us(false, [0.0; 3], [0.0, 0.0, -1.0], 550_000, false, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Inactive);
        assert!(f.active_blend() > 0.0 && f.active_blend() < 1.0);

        // Advance 2 seconds: fully decayed to 0
        let mut t = 550_000u64;
        for _ in 0..30 {
            t += 80_000;
            f.update_us(false, [0.0; 3], [0.0, 0.0, -1.0], t, false, DEFAULTS);
        }
        assert_eq!(f.active_blend(), 0.0);
        assert!(!f.has_direction());
    }

    #[test]
    fn filter_duplicate_sample_hold_expires_after_150ms() {
        let mut f = GazeFilter::new();
        let rad1 = 5.0_f32.to_radians();
        let rad2 = 12.0_f32.to_radians();
        let d1 = [rad1.sin(), 0.0, -rad1.cos()];
        let d2 = [rad2.sin(), 0.0, -rad2.cos()];

        f.update_us(true, [0.0; 3], d1, 100_000, false, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Active);

        // Duplicate sample at +100 ms (<= 150 ms): refreshes last_valid_us without re-filtering d2
        f.update_us(true, [0.0; 3], d2, 200_000, true, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Active);
        assert!((f.direction()[0] - d1[0]).abs() < 1e-5);

        // Frozen duplicate at +200 ms (> 150 ms since distinct): transitions into HoldingBlink
        f.update_us(true, [0.0; 3], d2, 300_000, true, DEFAULTS);
        assert_eq!(f.state(), TrackingState::HoldingBlink);

        // Still frozen past 200_000 + 350_000 = 550_000 -> Inactive decay
        f.update_us(true, [0.0; 3], d2, 600_000, true, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Inactive);
        assert!(f.active_blend() < 1.0);
    }

    #[test]
    fn projection_vergence_asymmetric_frustum_and_signs() {
        // Asymmetric left/right windows: straight-ahead cyclopean gaze with 0 vergence lands on foveated::axis_of
        let q3_left = FrustumTangents {
            left: (-0.942f32).tan(),
            right: 0.698f32.tan(),
            down: (-0.954f32).tan(),
            up: 0.778f32.tan(),
        };
        let uv0 = project_gaze_to_eye_uv([0.0; 3], [0.0, 0.0, -1.0], 0, 0.064, 0.0, q3_left).unwrap();
        let axis = crate::foveated::axis_of(q3_left.left, q3_left.right, q3_left.down, q3_left.up);
        assert!((uv0[0] - axis[0]).abs() < 0.003 && (uv0[1] - axis[1]).abs() < 0.003, "{uv0:?} vs {axis:?}");

        // Symmetric window + 2 m vergence: left eye converges nasally (+u), right eye nasally (-u)
        let w = sym_window();
        let l = project_gaze_to_eye_uv([0.0; 3], [0.0, 0.0, -1.0], 0, 0.064, 2.0, w).unwrap();
        let r = project_gaze_to_eye_uv([0.0; 3], [0.0, 0.0, -1.0], 1, 0.064, 2.0, w).unwrap();
        assert!(l[0] > 0.5 && r[0] < 0.5, "vergence sign wrong: l={l:?}, r={r:?}");
        assert!((l[0] - (1.0 - r[0])).abs() < 1e-5);
        assert!((l[1] - 0.5).abs() < 1e-5 && (r[1] - 0.5).abs() < 1e-5);

        // Gaze right (+X) and up (+Y): u increases (> 0.5), v decreases (< 0.5, top of screen)
        let up_right = normalize_vec3([0.3, 0.3, -1.0]).unwrap();
        let ur = project_gaze_to_eye_uv([0.0; 3], up_right, 0, 0.064, 2.0, w).unwrap();
        assert!(ur[0] > 0.60 && ur[1] < 0.40, "axis sign mismatch: {ur:?}");
    }

    #[test]
    fn resolve_eye_center_reaches_full_periphery_and_decays_without_edge_sticking() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_global();

        // Disabled -> None (exact 0.2.6 fixed path)
        let (axis, ox, oy, driving) = resolve_eye_center(0, [0.62, 0.41], 40.0, 40.0, 5.0, -3.0);
        assert!(axis.is_none());
        assert!(!driving);
        assert_eq!((ox, oy), (5.0, -3.0));

        // Active with 40% width box (`half_w = 0.20`, valid centre `[0.20, 0.80]`) and extreme peripheral gaze `u = 0.95`:
        // reaches `0.80` (`+30%` from `0.50`, NOT clipped by `foveated::OFFSET_RANGE = 25%`!)
        {
            let mut g = state();
            g.settings.enabled = 1;
            g.status.enabled = true;
            g.status.valid = true;
            g.status.state = TrackingState::Active;
            g.status.blend = 1.0;
            g.status.eye_uv[0] = [0.95, 0.05];
        }
        let (axis_full, ox_full, oy_full, driving) = resolve_eye_center(0, [0.5, 0.5], 40.0, 40.0, 0.0, 0.0);
        let axis_full = axis_full.unwrap();
        assert!(driving);
        assert!((axis_full[0] - 0.80).abs() < 1e-5 && (axis_full[1] - 0.20).abs() < 1e-5);
        assert!((ox_full - 30.0).abs() < 1e-4 && (oy_full + 30.0).abs() < 1e-4);

        // First post-blink decay frame (`blend = 0.95`, `Inactive`): moves inward immediately (`0.785 < 0.80`)
        {
            let mut g = state();
            g.status.state = TrackingState::Inactive;
            g.status.blend = 0.95;
        }
        let (axis_decay, _, _, driving_decay) = resolve_eye_center(0, [0.5, 0.5], 40.0, 40.0, 0.0, 0.0);
        let axis_decay = axis_decay.unwrap();
        assert!(!driving_decay);
        assert!(axis_decay[0] < 0.80 && axis_decay[0] > 0.78, "stuck on edge: {axis_decay:?}");

        // Continuity into fixed fallback (`blend -> 0+` matches `foveated::center_region` at `blend == 0`)
        {
            let mut g = state();
            g.status.blend = 0.001;
        }
        let s = crate::foveated::Settings {
            mode: 2,
            width_percent: 40.0,
            height_percent: 40.0,
            show_boundary: false,
            offset_x_percent: 12.0,
            offset_y_percent: -8.0,
            parsed_dimensions: 0,
        };
        let (near_zero_axis, _, _, _) =
            resolve_eye_center(0, [0.62, 0.41], s.width_percent, s.height_percent, s.offset_x_percent, s.offset_y_percent);
        let mut zero_off = s;
        zero_off.offset_x_percent = 0.0;
        zero_off.offset_y_percent = 0.0;
        let r_near = crate::foveated::center_region(zero_off, 1485, 1485, 2560, 2560, near_zero_axis.unwrap());
        let r_fixed = crate::foveated::center_region(s, 1485, 1485, 2560, 2560, [0.62, 0.41]);
        assert_eq!(r_near, r_fixed);

        reset_global();
    }

    #[test]
    fn unbound_and_unavailable_states_and_unbind_decay() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_global();
        set_enabled(true);

        // Extension disabled -> Unavailable
        {
            let mut g = state();
            tick_with_inputs(&mut g, 10_000, &XrGazeSnapshot::default(), [None, None], 0.064);
            assert_eq!(g.status.state, TrackingState::Unavailable);
        }

        // System supported + bound_checked + !bound_any -> Unbound
        let unbound_snap = XrGazeSnapshot {
            extension_enabled: true,
            instance_ready: true,
            system_supported: true,
            bound_checked: true,
            bound_any: false,
            ..Default::default()
        };
        {
            let mut g = state();
            tick_with_inputs(&mut g, 20_000, &unbound_snap, [Some(sym_window()), Some(sym_window())], 0.064);
            assert_eq!(g.status.state, TrackingState::Unbound);
        }

        // Active OpenXR sample -> Active, then unbinding (`bound_any = false`) decays cleanly to Unbound
        let active_snap = XrGazeSnapshot {
            bound_any: true,
            sample_valid: true,
            sample_seq: 1,
            sample_us: 100_000,
            dir: [0.1, 0.0, -0.9949874],
            valid_samples: 1,
            ..unbound_snap
        };
        {
            let mut g = state();
            tick_with_inputs(&mut g, 100_000, &active_snap, [Some(sym_window()), Some(sym_window())], 0.064);
            assert_eq!(g.status.state, TrackingState::Active);
            assert_eq!(g.status.blend, 1.0);

            let mut t_us = 100_000u64;
            for _ in 0..35 {
                t_us += 100_000;
                tick_with_inputs(&mut g, t_us, &unbound_snap, [Some(sym_window()), Some(sym_window())], 0.064);
            }
            assert_eq!(g.status.state, TrackingState::Unbound);
            assert_eq!(g.status.blend, 0.0);
        }

        reset_global();
    }

    #[test]
    fn ini_seed_pending_reverts_removed_keys_and_round_trips() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_global();
        let l1 = CString::new("xr_foveated_eye_tracked = 1").unwrap();
        let l2 = CString::new("xr_eye_gaze_smoothing = 0.35").unwrap();
        let l3 = CString::new("xr_eye_gaze_deadzone = 2.25").unwrap();
        seed_pending();
        unsafe {
            assert!(parse_setting(l1.as_ptr()));
            assert!(parse_setting(l2.as_ptr()));
            assert!(parse_setting(l3.as_ptr()));
        }
        apply_pending();
        let s = get_settings();
        assert_eq!(s, Settings { enabled: 1, smoothing: 0.35, deadzone: 2.25 });
        let txt = settings_text(s).into_string().unwrap();
        assert!(txt.contains("xr_eye_tracked_foveation=1"));
        assert!(txt.contains("xr_eye_gaze_smoothing=0.35"));
        assert!(txt.contains("xr_eye_gaze_deadzone=2.25"));

        // Subsequent poll where keys were deleted from INI reverts to DEFAULTS
        seed_pending();
        apply_pending();
        assert_eq!(get_settings(), DEFAULTS);
        reset_global();
    }

    #[test]
    fn eye_gaze_settings_strings_present_in_all_18_locales() {
        let parsed: serde_json::Value = serde_json::from_str(include_str!(
            "../../cvr-ffi/src/mechanics/menu_locale.json"
        ))
        .expect("valid menu_locale.json");
        let locales = [
            "ar-ar", "cz-cz", "de-de", "es-es", "es-mx", "fr-fr", "hu-hu", "it-it", "jp-jp",
            "kr-kr", "pl-pl", "pt-br", "th-th", "tr-tr", "ua-ua", "zh-cn", "zh-tw", "ru-ru",
        ];
        let keys = [
            "FOVEATED RENDERING",
            "Region tracking",
            "Fixed",
            "Eye-tracked",
            "Fixed uses Center offset X/Y. Eye-tracked follows your OpenXR gaze and falls back smoothly to Center offset X/Y when tracking is unavailable.",
            "Eye gaze: Active (OpenXR)",
            "Eye gaze: Holding blink",
            "Eye gaze: Unbound (check OpenXR bindings)",
            "Eye gaze: Inactive",
            "Eye gaze: Unavailable",
        ];
        for loc in locales {
            let s = parsed
                .get(loc)
                .and_then(|c| c.get("s"))
                .and_then(serde_json::Value::as_object)
                .unwrap_or_else(|| panic!("missing s map for {loc}"));
            for key in keys {
                let val = s
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_else(|| panic!("missing key {key:?} in {loc}"));
                assert!(!val.is_empty(), "empty translation for {key:?} in {loc}");
                assert!(!val.contains('\u{FFFD}'), "UTF-8 replacement char in {loc} for {key:?}");
                assert!(!val.contains("Bigscreen"), "stale Bigscreen string in {loc} for {key:?}");
            }
        }
    }

    #[test]
    fn resolve_eye_centers_matches_per_eye_resolve_eye_center() {
        let _guard = test_guard();
        let axes = [[0.62, 0.41], [0.38, 0.41]];

        // Disabled -> [None, None], matching resolve_eye_center
        assert_eq!(
            resolve_eye_centers(axes, 50.0, 45.0, 8.0, -5.0),
            [
                resolve_eye_center(0, axes[0], 50.0, 45.0, 8.0, -5.0).0,
                resolve_eye_center(1, axes[1], 50.0, 45.0, 8.0, -5.0).0,
            ]
        );

        // Active with asymmetric eye UVs and non-zero user offsets
        set_test_gaze(true, true, TrackingState::Active, 1.0, [[0.85, 0.12], [0.18, 0.77]]);
        assert_eq!(
            resolve_eye_centers(axes, 40.0, 50.0, 12.0, -7.0),
            [
                resolve_eye_center(0, axes[0], 40.0, 50.0, 12.0, -7.0).0,
                resolve_eye_center(1, axes[1], 40.0, 50.0, 12.0, -7.0).0,
            ]
        );

        // Partial blink decay blend with extreme peripheral UV clamping
        set_test_gaze(true, true, TrackingState::Inactive, 0.4, [[0.99, 0.01], [0.02, 0.96]]);
        assert_eq!(
            resolve_eye_centers(axes, 40.0, 50.0, 12.0, -7.0),
            [
                resolve_eye_center(0, axes[0], 40.0, 50.0, 12.0, -7.0).0,
                resolve_eye_center(1, axes[1], 40.0, 50.0, 12.0, -7.0).0,
            ]
        );
    }

    #[test]
    fn filter_high_rate_velocity_unlock_and_saccade_landing_tail() {
        let mut f = GazeFilter::new();
        f.update_us_with_hw_time(true, [0.0; 3], [0.0, 0.0, -1.0], 10_000, 10_000_000, false, DEFAULTS);

        // 1.0 deg step in 6 ms hardware interval (~167 deg/s, saccade onset):
        // clearly outside 0.5 deg deadband AND high hardware velocity -> immediate snap (alpha = 1.0).
        let r1 = 1.0_f32.to_radians();
        let d1 = [r1.sin(), 0.0, -r1.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d1, 16_000, 16_000_000, false, DEFAULTS);
        assert!((f.direction()[0] - d1[0]).abs() < 1e-4, "saccade onset lagged: {:?}", f.direction());

        // Large 12 deg saccade peak at +14 ms, followed by 1.1 deg landing deceleration +14 ms later:
        // inside 60 ms post-saccade tail -> lands with zero trailing lag.
        let r2 = 13.0_f32.to_radians();
        let d2 = [r2.sin(), 0.0, -r2.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d2, 30_000, 30_000_000, false, DEFAULTS);
        assert!((f.direction()[0] - d2[0]).abs() < 1e-4);

        let r3 = 14.1_f32.to_radians();
        let d3 = [r3.sin(), 0.0, -r3.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d3, 44_000, 44_000_000, false, DEFAULTS);
        assert!((f.direction()[0] - d3[0]).abs() < 1e-4, "saccade landing lagged: {:?}", f.direction());

        // Micro-jitter (0.20 deg) even during the landing window stays damped below jitter floor.
        let r4 = 14.3_f32.to_radians();
        let d4 = [r4.sin(), 0.0, -r4.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d4, 55_000, 55_000_000, false, DEFAULTS);
        let deg4 = f.direction()[0].asin().to_degrees();
        assert!(deg4 < 14.15, "jitter leaked during landing window: {deg4}");
    }

    #[test]
    fn filter_hw_time_prevents_phantom_velocity_spikes_and_single_noise_snaps() {
        // Two 60 Hz hardware samples (16.7 ms apart) consumed 2.8 ms apart with slow 0.6 deg fixation drift (36 deg/s):
        // must NOT snap as a phantom 214 deg/s saccade.
        let mut f = GazeFilter::new();
        f.update_us_with_hw_time(true, [0.0; 3], [0.0, 0.0, -1.0], 10_000, 100_000_000, false, DEFAULTS);
        let r = 0.6_f32.to_radians();
        let d = [r.sin(), 0.0, -r.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d, 12_800, 116_700_000, false, DEFAULTS);
        let deg = f.direction()[0].asin().to_degrees();
        assert!(deg < 0.25, "fixation drift triggered phantom velocity snap: {deg}");

        // Single 0.55 deg noise spike at 240 Hz (4.17 ms hardware interval) stays damped and does not arm tail.
        let mut f2 = GazeFilter::new();
        f2.update_us_with_hw_time(true, [0.0; 3], [0.0, 0.0, -1.0], 10_000, 100_000_000, false, DEFAULTS);
        let rn = 0.55_f32.to_radians();
        let dn = [rn.sin(), 0.0, -rn.cos()];
        f2.update_us_with_hw_time(true, [0.0; 3], dn, 14_170, 104_170_000, false, DEFAULTS);
        let deg_n = f2.direction()[0].asin().to_degrees();
        assert!(deg_n < 0.20, "single 240 Hz noise spike snapped: {deg_n}");
    }

    #[test]
    fn refresh_with_inputs_consumes_fresh_sample_without_advancing_blink_decay() {
        let _guard = test_guard();
        let mut g = state();
        g.settings.enabled = 1;
        g.status.enabled = true;
        let wins = [Some(sym_window()), Some(sym_window())];

        let s1 = XrGazeSnapshot {
            extension_enabled: true,
            instance_ready: true,
            system_supported: true,
            bound_checked: true,
            bound_any: true,
            sample_valid: true,
            sample_seq: 1,
            sample_us: 100_000,
            dir: [0.0, 0.0, -1.0],
            valid_samples: 1,
            ..Default::default()
        };
        assert!(refresh_with_inputs(&mut g, 100_000, &s1, wins, 0.064));
        assert_eq!(g.last_xr_seq, 1);
        let uv1 = g.status.eye_uv;

        // Same sequence again -> no-op.
        assert!(!refresh_with_inputs(&mut g, 104_000, &s1, wins, 0.064));

        // Newer sequence arrives mid-frame (before next OnPresent) -> immediately shifts eye_uv!
        let yaw = 12.0_f32.to_radians();
        let s2 = XrGazeSnapshot {
            sample_seq: 2,
            sample_us: 106_000,
            dir: [yaw.sin(), 0.0, -yaw.cos()],
            valid_samples: 2,
            ..s1
        };
        assert!(refresh_with_inputs(&mut g, 106_000, &s2, wins, 0.064));
        assert_eq!(g.last_xr_seq, 2);
        assert!(g.status.eye_uv[0][0] > uv1[0][0] + 0.08, "mid-frame saccade not applied: {:?} vs {:?}", g.status.eye_uv, uv1);

        // Subsequent OnPresent tick with same seq=2 sees duplicate -> keeps Active without double-filtering.
        let uv2 = g.status.eye_uv;
        tick_with_inputs(&mut g, 110_000, &s2, wins, 0.064);
        assert_eq!(g.status.state, TrackingState::Active);
        assert_eq!(g.status.eye_uv, uv2);

        // If the XR thread polled a new hardware sample twice before the next game frame (marking
        // duplicate_sample=true while sample_seq=3 is unseen here), consumer MUST still apply seq=3!
        let yaw_left = (-14.0_f32).to_radians();
        let s3_double_polled = XrGazeSnapshot {
            sample_seq: 3,
            sample_us: 120_000,
            duplicate_sample: true,
            dir: [yaw_left.sin(), 0.0, -yaw_left.cos()],
            valid_samples: 3,
            ..s2
        };
        assert!(refresh_with_inputs(&mut g, 120_000, &s3_double_polled, wins, 0.064));
        assert_eq!(g.last_xr_seq, 3);
        assert!(g.status.eye_uv[0][0] < 0.45, "double-polled unseen saccade dropped: {:?}", g.status.eye_uv);

        // Out-of-order stale sample (seq=2 arriving after seq=3) MUST NOT rewind last_xr_seq or snap gaze backward!
        assert!(!refresh_with_inputs(&mut g, 122_000, &s2, wins, 0.064));
        assert_eq!(g.last_xr_seq, 3);
        let uv3 = g.status.eye_uv;
        tick_with_inputs(&mut g, 124_000, &s2, wins, 0.064);
        assert_eq!(g.last_xr_seq, 3);
        assert_eq!(g.status.eye_uv, uv3);

        // Transient invalid snapshot during refresh_with_inputs does NOT trigger blink/decay early.
        let invalid = XrGazeSnapshot { sample_valid: false, ..s3_double_polled };
        assert!(!refresh_with_inputs(&mut g, 500_000, &invalid, wins, 0.064));
        assert_eq!(g.status.state, TrackingState::Active);
        assert_eq!(g.status.blend, 1.0);
    }

    #[test]
    fn frame_latch_prevents_cross_eye_tear_and_intra_frame_drift() {
        let _guard = test_guard();
        let wins = [Some(sym_window()), Some(sym_window())];
        let axes = [[0.5, 0.5], [0.5, 0.5]];
        let s1 = XrGazeSnapshot {
            extension_enabled: true,
            instance_ready: true,
            system_supported: true,
            bound_checked: true,
            bound_any: true,
            sample_valid: true,
            sample_seq: 10,
            sample_us: 100_000,
            dir: [0.0, 0.0, -1.0],
            valid_samples: 10,
            ..Default::default()
        };
        {
            let mut g = state();
            g.settings.enabled = 1;
            g.status.enabled = true;
            ENABLED.store(true, Ordering::Release);
            tick_with_inputs(&mut g, 100_000, &s1, wins, 0.064);
            g.frame_latched = g.status;
            g.has_frame_latch = true;
        }
        let pre_dlss = resolve_eye_centers(axes, 40.0, 40.0, 0.0, 0.0);
        // Simulate eye 1 evaluated BEFORE eye 0 (MainIsRightEye=1) and a concurrent Present tick mutating live status.
        let eye1_first = resolve_eye_center(1, axes[1], 40.0, 40.0, 0.0, 0.0).0;
        {
            let yaw = 18.0_f32.to_radians();
            let s2 = XrGazeSnapshot {
                sample_seq: 11,
                sample_us: 108_000,
                dir: [yaw.sin(), 0.0, -yaw.cos()],
                valid_samples: 11,
                ..s1
            };
            let mut g = state();
            tick_with_inputs(&mut g, 108_000, &s2, wins, 0.064);
            // Live status advanced for next frame, but frame_latched stays coherent for the in-flight frame!
            assert!(g.status.eye_uv[0][0] > g.frame_latched.eye_uv[0][0] + 0.10);
        }
        let eye0_second = resolve_eye_center(0, axes[0], 40.0, 40.0, 0.0, 0.0).0;
        assert_eq!([eye0_second, eye1_first], pre_dlss);

        // Next frame's latch_frame() promotes the new live status cleanly for all passes of frame N+1.
        latch_frame();
        let next_frame = resolve_eye_centers(axes, 40.0, 40.0, 0.0, 0.0);
        assert!(next_frame[0].unwrap()[0] > pre_dlss[0].unwrap()[0] + 0.10);
        assert_eq!(
            next_frame,
            [
                resolve_eye_center(0, axes[0], 40.0, 40.0, 0.0, 0.0).0,
                resolve_eye_center(1, axes[1], 40.0, 40.0, 0.0, 0.0).0,
            ]
        );
    }

    #[test]
    fn filter_smooth_pursuit_at_120hz_and_240hz_never_triggers_phantom_saccade_snaps() {
        // Steady 20 deg/s smooth pursuit on 120 Hz (8.33 ms) and 240 Hz (4.17 ms) eye trackers:
        // EMA lag exceeds deadband (~1.2 deg), yet raw-to-raw velocity is 20 deg/s (< vel_lo 75 deg/s),
        // so the filter must NEVER arm `saccade_until_us` or staircase-snap onto raw gaze.
        for &(hz, step_us) in &[(120.0_f32, 8_333_u64), (240.0_f32, 4_167_u64)] {
            let mut f = GazeFilter::new();
            let mut now_us = 10_000_u64;
            let mut hw_ns = 100_000_000_i64;
            f.update_us_with_hw_time(true, [0.0; 3], [0.0, 0.0, -1.0], now_us, hw_ns, false, DEFAULTS);
            let deg_per_sample = 20.0 / hz;
            for i in 1..=60 {
                now_us += step_us;
                hw_ns += (step_us as i64) * 1_000;
                let target_deg = i as f32 * deg_per_sample;
                let r = target_deg.to_radians();
                let d = [r.sin(), 0.0, -r.cos()];
                f.update_us_with_hw_time(true, [0.0; 3], d, now_us, hw_ns, false, DEFAULTS);
                assert_eq!(
                    f.saccade_until_us, 0,
                    "smooth 20 deg/s pursuit at {hz} Hz armed saccade tail on sample {i}"
                );
                let out_deg = f.direction()[0].asin().to_degrees();
                // Must track smoothly behind target without snapping to exact target_deg.
                assert!(
                    target_deg - out_deg > 0.02,
                    "smooth 20 deg/s pursuit at {hz} Hz snapped on sample {i}: out={out_deg} target={target_deg}"
                );
            }
        }
    }

    #[test]
    fn filter_out_of_order_now_us_never_drops_active_state() {
        let mut f = GazeFilter::new();
        let d = [0.1_f32.sin(), 0.0, -0.1_f32.cos()];
        f.update_us_with_hw_time(true, [0.0; 3], d, 100_050, 100_050_000, false, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Active);

        // Concurrent `tick()` sampled `now_us = 100_000` before `latch_frame()` acquired `STATE.lock()`
        // and arrives late with a duplicate sample: must stay Active with blend 1.0.
        f.update_us_with_hw_time(true, [0.0; 3], d, 100_000, 100_050_000, true, DEFAULTS);
        assert_eq!(f.state(), TrackingState::Active);
        assert_eq!(f.active_blend(), 1.0);
    }

    #[test]
    fn two_view_stereo_latches_on_vrcam_and_reuses_for_main_and_clears_latch() {
        let _guard = test_guard();
        let wins = [Some(sym_window()), Some(sym_window())];
        let axes = [[0.5, 0.5], [0.5, 0.5]];
        let s1 = XrGazeSnapshot {
            extension_enabled: true,
            instance_ready: true,
            system_supported: true,
            bound_checked: true,
            bound_any: true,
            sample_valid: true,
            sample_seq: 1,
            sample_us: 100_000,
            dir: [0.0, 0.0, -1.0],
            valid_samples: 1,
            ..Default::default()
        };
        {
            let mut g = state();
            g.settings.enabled = 1;
            g.status.enabled = true;
            ENABLED.store(true, Ordering::Release);
            tick_with_inputs(&mut g, 100_000, &s1, wins, 0.064);
        }
        // VRCAM (side == 1) prepares first and latches s1.
        latch_frame_for_view(1);
        let vrcam_gaze = resolve_eye_centers(axes, 40.0, 40.0, 0.0, 0.0);

        // New gaze arrives between VRCAM and MAIN: MAIN (side == 0) must reuse VRCAM's latch (no stereo tear).
        {
            let yaw = 16.0_f32.to_radians();
            let s2 = XrGazeSnapshot {
                sample_seq: 2,
                sample_us: 106_000,
                dir: [yaw.sin(), 0.0, -yaw.cos()],
                valid_samples: 2,
                ..s1
            };
            let mut g = state();
            tick_with_inputs(&mut g, 106_000, &s2, wins, 0.064);
        }
        latch_frame_for_view(0);
        assert_eq!(resolve_eye_centers(axes, 40.0, 40.0, 0.0, 0.0), vrcam_gaze);

        // Next frame in AER/mono (side == 0 without prior VRCAM) latches the newer live gaze immediately.
        latch_frame_for_view(0);
        let aer_gaze = resolve_eye_centers(axes, 40.0, 40.0, 0.0, 0.0);
        assert!(aer_gaze[0].unwrap()[0] > vrcam_gaze[0].unwrap()[0] + 0.10);

        // clear_frame_latch() (1-eye menu) and reset_tracking() both clear has_frame_latch.
        clear_frame_latch();
        assert!(!state().has_frame_latch);
        latch_frame();
        assert!(state().has_frame_latch);
        set_enabled(false);
        assert!(!state().has_frame_latch);
    }

    #[test]
    fn nr_only_gaze_latches_coherently_and_survives_eye_tracking_toggle() {
        let _guard = test_guard();
        let wins = [Some(sym_window()), Some(sym_window())];
        let base = [0.5, 0.5];
        let s1 = XrGazeSnapshot {
            extension_enabled: true,
            instance_ready: true,
            system_supported: true,
            bound_checked: true,
            bound_any: true,
            sample_valid: true,
            sample_seq: 1,
            sample_us: 100_000,
            dir: [0.0, 0.0, -1.0],
            valid_samples: 1,
            ..Default::default()
        };
        // NR-only gaze: xr_eye_tracked_foveation=0 (ENABLED=false) while NR_GAZE_WANTED=true.
        NR_GAZE_WANTED.store(true, Ordering::Release);
        {
            let mut g = state();
            tick_with_inputs(&mut g, 100_000, &s1, wins, 0.064);
            let uv = g.status.eye_uv;
            g.nr_smooth.update(Some(uv), 100_000, 0.0);
        }
        latch_frame();
        assert!(state().has_frame_latch, "NR-only gaze must still latch frames");
        let (c0_a, on_a) = nr_centre(0, base);
        let (c1_a, _) = nr_centre(1, base);
        assert!(on_a);

        // Concurrent tick updates live status + nr_smooth for frame N+1 while frame N is in flight:
        // nr_centre() must keep returning frame N's latched centre with zero cross-eye tear.
        let yaw = 18.0_f32.to_radians();
        let s2 = XrGazeSnapshot {
            sample_seq: 2,
            sample_us: 108_000,
            dir: [yaw.sin(), 0.0, -yaw.cos()],
            valid_samples: 2,
            ..s1
        };
        {
            let mut g = state();
            tick_with_inputs(&mut g, 108_000, &s2, wins, 0.064);
            let uv = g.status.eye_uv;
            g.nr_smooth.update(Some(uv), 108_000, 0.0);
        }
        assert_eq!(nr_centre(0, base).0, c0_a);
        assert_eq!(nr_centre(1, base).0, c1_a);

        // Next frame's latch_frame() promotes the new NR centre coherently for both eyes.
        latch_frame();
        let (c0_b, on_b) = nr_centre(0, base);
        let (c1_b, _) = nr_centre(1, base);
        assert!(on_b);
        assert!(c0_b[0] > c0_a[0] + 0.10 && c1_b[0] > c1_a[0] + 0.10);

        // Enabling then disabling DLSS/VRS eye tracking while NR_GAZE_WANTED=true must not wipe NR tracking.
        set_enabled(true);
        set_enabled(false);
        assert!(nr_centre(0, base).1);

        // Once both ENABLED and NR_GAZE_WANTED are false, latch_frame() is a no-op and does not re-arm latch.
        clear_frame_latch();
        NR_GAZE_WANTED.store(false, Ordering::Release);
        latch_frame();
        assert!(!state().has_frame_latch);
    }

    #[test]
    fn car_wheel_lock_strings_present_in_all_18_locales() {
        let parsed: serde_json::Value = serde_json::from_str(include_str!(
            "../../cvr-ffi/src/mechanics/menu_locale.json"
        ))
        .expect("valid menu_locale.json");
        let locales = [
            "ar-ar", "cz-cz", "de-de", "es-es", "es-mx", "fr-fr", "hu-hu", "it-it", "jp-jp",
            "kr-kr", "pl-pl", "pt-br", "th-th", "tr-tr", "ua-ua", "zh-cn", "zh-tw", "ru-ru",
        ];
        let keys = [
            "Car full lock at (deg)",
            "Car steering wheel: how far your hands turn (per side) to reach full lock.\n162.5 deg = 1:1 with the cabin wheel (default). Lower = more sensitive,\nso smaller hand movements turn harder without overhand regripping.",
        ];
        for loc in locales {
            let s = parsed
                .get(loc)
                .and_then(|c| c.get("s"))
                .and_then(serde_json::Value::as_object)
                .unwrap_or_else(|| panic!("missing s map for {loc}"));
            for key in keys {
                let val = s
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_else(|| panic!("missing key {key:?} in {loc}"));
                assert!(!val.trim().is_empty(), "empty translation for {key:?} in {loc}");
            }
        }
    }
}
