//! Foveated DLSS's policy (formerly src/Render/FoveatedDlssSettings.cpp): its settings (the mode, the full-resolution
//! centre's size in percent of the view and its offset from the lens axis, the boundary overlay), the delayed
//! application (an expensive rebuild waits a second after the last change and while the panel is being edited), and the
//! centre region in render and output pixels.
//!
//! The centre sits on the eye's lens axis -- the point of its rendered image the eye looks straight ahead through (on an
//! asymmetric headset ~12 % of the width towards the nose and ~9 % of the height above the image centre on a Quest 3)
//! -- plus the user's offset. Its crop is chosen so that its origin and size land on whole output pixels: the centre's
//! own DLSS output is then copied into the eye image pixel for pixel, never resampled.
use core::ffi::{c_char, c_void};
use std::sync::Mutex;

use cvr_crt::{cpp_clamp, format, lroundf, ptr, scan, Arg};

/// cvr::foveated::Settings.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// Off, Quality, Balanced, Performance, Ultra Performance.
    pub mode: i32,
    pub width_percent: f32,
    pub height_percent: f32,
    pub show_boundary: bool,
    pub offset_x_percent: f32,
    pub offset_y_percent: f32,
    /// INI migration only; explicit axes take precedence.
    pub parsed_dimensions: u8,
}
/// Highest peripheral quality mode (0 = Off, 1 = Quality, 2 = Balanced, 3 = Performance, 4 = Ultra Performance).
pub const MAX_MODE: i32 = 4;
/// Peripheral DLAA input/output scale relative to the game's render resolution for `mode`.
pub fn peripheral_scale(mode: i32) -> f32 {
    const SCALES: [f32; 5] = [1.0, 1.0, 0.75, 0.5, 1.0 / 3.0];
    SCALES[mode.clamp(0, MAX_MODE) as usize]
}
/// Peripheral DLAA scale for DLSS Ray Reconstruction: RR's G-buffer denoiser scales with input pixels, so
/// `scale=1.0` + centre crop would exceed native RR cost; Quality starts at 0.75 and Balanced at 0.60.
pub fn rr_peripheral_scale(mode: i32) -> f32 {
    const SCALES: [f32; 5] = [1.0, 0.75, 0.6, 0.5, 1.0 / 3.0];
    SCALES[mode.clamp(0, MAX_MODE) as usize]
}
const DEFAULTS: Settings = Settings {
    mode: 0,
    width_percent: 70.0,
    height_percent: 65.0,
    show_boundary: false,
    offset_x_percent: 0.0,
    offset_y_percent: 0.0,
    parsed_dimensions: 0,
};
/// The offsets' range in percent of the eye image (the placement keeps the region inside the image).
pub const OFFSET_RANGE: f32 = 25.0;
/// parsed_dimensions: low nibble = canonical `xr_foveated_*` keys parsed from INI; high nibble = legacy
/// `xr_vrs_*` region keys parsed from INI (for one-way migration into the unified region).
const PARSED_WIDTH: u8 = 1;
const PARSED_HEIGHT: u8 = 2;
const PARSED_CENTER_X: u8 = 4;
const PARSED_CENTER_Y: u8 = 8;
pub(crate) const PARSED_VRS_WIDTH: u8 = 1 << 4;
pub(crate) const PARSED_VRS_HEIGHT: u8 = 1 << 5;
pub(crate) const PARSED_VRS_OFFSET_X: u8 = 1 << 6;
pub(crate) const PARSED_VRS_OFFSET_Y: u8 = 1 << 7;
/// The image-centred offset the old keys defaulted to (xr_foveated_offset_y=-10: about where a Quest 3's lens axis
/// lies); an old offset is migrated relative to it.
const OLD_DEFAULT_OFFSET_Y: f32 = -10.0;
impl Default for Settings {
    fn default() -> Settings {
        DEFAULTS
    }
}
impl Settings {
    /// SameAllocation: the mode and the centre's dimensions (moving its offset reuses the textures and NGX features).
    pub fn same_allocation(&self, o: &Settings) -> bool {
        self.mode == o.mode
            && self.width_percent == o.width_percent
            && self.height_percent == o.height_percent
    }
    /// SameReconstruction: everything that needs a rebuild (not the boundary overlay).
    pub fn same_reconstruction(&self, o: &Settings) -> bool {
        self.same_allocation(o)
            && self.offset_x_percent == o.offset_x_percent
            && self.offset_y_percent == o.offset_y_percent
    }
}
const _: () = assert!(core::mem::size_of::<Settings>() == 28 && core::mem::offset_of!(Settings, offset_x_percent) == 16);

/// cvr::foveated::Region: the centre in output pixels, its input size and its source origin in render pixels.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub input_w: u32,
    pub input_h: u32,
    pub source_x: u32,
    pub source_y: u32,
}

/// Normalize: the mode 0..4, the centre 20..100% (non-finite: the defaults), its offset within the view.
pub fn normalize(mut v: Settings) -> Settings {
    v.mode = v.mode.clamp(0, MAX_MODE);
    v.width_percent = if v.width_percent.is_finite() { cpp_clamp(v.width_percent, 20.0, 100.0) } else { DEFAULTS.width_percent };
    v.height_percent = if v.height_percent.is_finite() { cpp_clamp(v.height_percent, 20.0, 100.0) } else { DEFAULTS.height_percent };
    let range = OFFSET_RANGE;
    v.offset_x_percent = cpp_clamp(if v.offset_x_percent.is_finite() { v.offset_x_percent } else { DEFAULTS.offset_x_percent }, -range, range);
    v.offset_y_percent = cpp_clamp(if v.offset_y_percent.is_finite() { v.offset_y_percent } else { DEFAULTS.offset_y_percent }, -range, range);
    v.parsed_dimensions = 0;
    v
}
pub fn enabled(v: Settings) -> bool {
    normalize(v).mode != 0
}

/// Copies the unified foveated region (`width`, `height`, `offset_x`, `offset_y`) onto a `vrs::Settings`, preserving
/// only `vrs.mode`.
pub fn apply_region_to_vrs(vrs: crate::vrs::Settings, region: Settings) -> crate::vrs::Settings {
    let r = normalize(region);
    let mut out = crate::vrs::normalize(vrs);
    out.width = r.width_percent;
    out.height = r.height_percent;
    out.offset_x = r.offset_x_percent;
    out.offset_y = r.offset_y_percent;
    out
}

/// Reconciles parsed `vrport.ini` `foveated` and legacy `xr_vrs_*` region keys into one canonical region shared by
/// DLSS, FSR, VRS, and foveated lighting.
///
/// Precedence (all-or-nothing migration):
/// - When DLSS or FSR is active, or VRS is disabled (`xr_vrs == 0`), legacy `xr_vrs_*` region keys are ignored so
///   disabled/stale VRS leftovers never override active DLSS/FSR/lighting geometry.
/// - When DLSS and FSR are both off and VRS is active (`xr_vrs != 0`), legacy `xr_vrs_*` region keys migrate only if
///   the parsed `xr_foveated_*` region is still at its exact default (`70 × 65, 0 / 0`), avoiding partial-axis merges
///   and protecting legacy `xr_foveated_edges` / `xr_foveated_offset_*` configs from being clobbered.
/// - The returned `vrs::Settings` always mirrors the reconciled canonical region.
pub fn reconcile_vrs_region(
    foveated: Settings,
    vrs: crate::vrs::Settings,
    fsr_mode: i32,
) -> (Settings, crate::vrs::Settings) {
    let mask = foveated.parsed_dimensions;
    let mut merged = normalize(foveated);
    let vrs_norm = crate::vrs::normalize(vrs);
    let fov_is_default = merged.width_percent == DEFAULTS.width_percent
        && merged.height_percent == DEFAULTS.height_percent
        && merged.offset_x_percent == DEFAULTS.offset_x_percent
        && merged.offset_y_percent == DEFAULTS.offset_y_percent;
    if vrs_norm.mode != 0 && merged.mode == 0 && fsr_mode == 0 && fov_is_default {
        if (mask & PARSED_VRS_WIDTH) != 0 && vrs.width.is_finite() {
            merged.width_percent = vrs_norm.width;
        }
        if (mask & PARSED_VRS_HEIGHT) != 0 && vrs.height.is_finite() {
            merged.height_percent = vrs_norm.height;
        }
        if (mask & PARSED_VRS_OFFSET_X) != 0 && vrs.offset_x.is_finite() {
            merged.offset_x_percent = vrs_norm.offset_x;
        }
        if (mask & PARSED_VRS_OFFSET_Y) != 0 && vrs.offset_y.is_finite() {
            merged.offset_y_percent = vrs_norm.offset_y;
        }
    }
    let merged = normalize(merged);
    let synced_vrs = apply_region_to_vrs(vrs_norm, merged);
    (merged, synced_vrs)
}

/// Fixed foveation center UV for an eye (`base` + user offset), clamped so the `width_percent × height_percent` box
/// stays inside `[0, 1]²` (matching `rate_foveation::placed_centre` and `eye_gaze::resolve_eye_uv`).
pub fn fixed_region_center(base: [f32; 2], region: Settings) -> [f32; 2] {
    let s = normalize(region);
    let half_w = (s.width_percent * 0.005).min(0.5);
    let half_h = (s.height_percent * 0.005).min(0.5);
    let bx = if base[0].is_finite() { base[0].clamp(0.0, 1.0) } else { 0.5 };
    let by = if base[1].is_finite() { base[1].clamp(0.0, 1.0) } else { 0.5 };
    [
        (bx + s.offset_x_percent * 0.01).clamp(half_w, 1.0 - half_w),
        (by + s.offset_y_percent * 0.01).clamp(half_h, 1.0 - half_h),
    ]
}

/// Resolves both eyes' foveation centers from the unified region (eye-tracked when driving, fixed clamped center
/// otherwise).
pub fn resolve_region_centers(base: [[f32; 2]; 2], region: Settings) -> ([f32; 2], [f32; 2]) {
    let s = normalize(region);
    let resolved = crate::eye_gaze::resolve_eye_centers(
        base,
        s.width_percent,
        s.height_percent,
        s.offset_x_percent,
        s.offset_y_percent,
    );
    (
        resolved[0].unwrap_or_else(|| fixed_region_center(base[0], s)),
        resolved[1].unwrap_or_else(|| fixed_region_center(base[1], s)),
    )
}

/// Area-matched radial thresholds `[r_in, r_out]` for circular lighting shaders: `π · r_in² = (W/100) · (H/100)`,
/// preserving full-res pixel area across all box sizes and aspect ratios (avoiding corner-diagonal blowup at the
/// `70% × 65%` default or elongated regions like `100% × 20%`), with a `ring_span` mid-to-outer transition ring.
pub fn region_radii(region: Settings, ring_span: f32) -> [f32; 2] {
    let s = normalize(region);
    // 100% x 100% requests full resolution across the entire eye (including asymmetric corners): never coarsen.
    if s.width_percent >= 100.0 && s.height_percent >= 100.0 {
        return [1.5, 1.5];
    }
    let r_in = (s.width_percent * s.height_percent * 1e-4 / core::f32::consts::PI).sqrt();
    let span = if ring_span.is_finite() { ring_span.max(0.08) } else { 0.14 };
    let r_out = (r_in + span).min(0.95);
    [r_in, r_out]
}

/// cvr::foveated::SettingsDelay.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SettingsDelay {
    pub requested: Settings,
    pub applied: Settings,
    pub apply_after: u64,
    pub editing: bool,
}
const _: () = assert!(core::mem::size_of::<SettingsDelay>() == 72 && core::mem::offset_of!(SettingsDelay, apply_after) == 56);
impl SettingsDelay {
    pub const NEW: SettingsDelay = SettingsDelay { requested: DEFAULTS, applied: DEFAULTS, apply_after: 0, editing: false };
    /// A new request: mode or dimension changes wait a second (and while the UI slider is being dragged) so DLSS, FSR,
    /// VRS, and foveated lighting apply together; offset moves, boundary toggles, and turning DLSS Off apply at once.
    pub fn request(&mut self, value: Settings, now: u64) {
        let value = normalize(value);
        if !value.same_allocation(&self.requested) {
            self.apply_after = now + 1000;
        }
        self.requested = value;
        self.applied.show_boundary = value.show_boundary;
        if !enabled(value) {
            self.applied.mode = 0;
            if !self.editing && now >= self.apply_after {
                self.applied = value;
            } else if self.applied.width_percent == value.width_percent
                && self.applied.height_percent == value.height_percent
            {
                self.applied.offset_x_percent = value.offset_x_percent;
                self.applied.offset_y_percent = value.offset_y_percent;
            }
        } else if self.applied.same_allocation(&value) && !self.editing && now >= self.apply_after {
            self.applied.offset_x_percent = value.offset_x_percent;
            self.applied.offset_y_percent = value.offset_y_percent;
        }
    }
    pub fn apply_immediate(&mut self, value: Settings, now: u64) {
        if self.editing {
            self.request(value, now);
        } else {
            let value = normalize(value);
            self.requested = value;
            self.applied = value;
            self.apply_after = 0;
        }
    }
    pub fn set_editing(&mut self, active: bool, now: u64) {
        if active || self.editing {
            self.apply_after = now + 1000;
        }
        self.editing = active;
    }
    pub fn update(&mut self, now: u64) {
        if !self.editing && now >= self.apply_after {
            self.applied = self.requested;
        }
    }
}

/// The straight-ahead point of a rendered image with this window (tangents), as fractions of the image from its left
/// and top edges; the centre for a window that does not hold it.
pub fn axis_of(l: f32, r: f32, d: f32, u: f32) -> [f32; 2] {
    let (sx, sy) = (r - l, u - d);
    if !(sx > 0.0 && sy > 0.0 && l < 0.0 && r > 0.0 && d < 0.0 && u > 0.0) {
        return [0.5, 0.5];
    }
    // Quantised to 1/400: the windows come from float tracking data; the region must not move with their noise.
    let q = |v: f32| (v.clamp(0.1, 0.9) * 400.0).round() / 400.0;
    [q(-l / sx), q(u / sy)]
}

/// The lens axis of physical eye `eye` (0 left, 1 right) in its rendered image: its asymmetric window when the
/// projection gives each eye its own, else the image centre (a symmetric window is centred on the axis).
#[cfg(feature = "rust-build")]
pub fn eye_axis(eye: usize) -> [f32; 2] {
    if eye > 1 || !crate::eye_windows::projection_active() {
        return [0.5, 0.5];
    }
    crate::eye_windows::eye_windows(true).map_or([0.5, 0.5], |w| axis_of(w[eye].l, w[eye].r, w[eye].d, w[eye].u))
}
/// Without the plugin's views (the unit tests' build): the image centre.
#[cfg(not(feature = "rust-build"))]
pub fn eye_axis(_eye: usize) -> [f32; 2] {
    [0.5, 0.5]
}

/// One axis of the centre: a size near `percent` of `full` render pixels and an origin near `centre` (a fraction of
/// `full`) whose images at `scale` output pixels per render pixel are as close to whole pixels as a few pixels' search
/// finds -- the centre's DLSS output then lands on the eye image's pixel grid.
fn place(full: u32, percent: f32, centre: f32, scale: f64) -> (u32, u32) {
    let off_grid = |v: f64| (v - v.round()).abs();
    let least = 32.min(full as i64);
    let wanted = (lroundf(full as f32 * percent / 100.0) as i64).clamp(least, full as i64);
    let mut size = wanted;
    let mut best = f64::MAX;
    for d in -8i64..=8 {
        let candidate = wanted + d;
        if candidate < least || candidate > full as i64 {
            continue;
        }
        let cost = off_grid(candidate as f64 * scale) + d.unsigned_abs() as f64 * 1e-4;
        if cost < best {
            best = cost;
            size = candidate;
        }
    }
    let last = full as i64 - size;
    let wanted_origin = ((centre as f64 * full as f64) - size as f64 * 0.5).round() as i64;
    let mut origin = wanted_origin.clamp(0, last);
    let mut best = f64::MAX;
    for d in -8i64..=8 {
        let candidate = wanted_origin.clamp(0, last) + d;
        if candidate < 0 || candidate > last {
            continue;
        }
        let cost = off_grid(candidate as f64 * scale) + d.unsigned_abs() as f64 * 1e-4;
        if cost < best {
            best = cost;
            origin = candidate;
        }
    }
    (origin as u32, size as u32)
}

/// CenterRegion: the full-resolution centre, at least 32 render pixels, on the lens axis `axis` (fractions of the image,
/// eye_axis) moved by the offset, inside the image, its crop aligned to the output's pixels (place).
pub fn center_region(settings: Settings, render_w: u32, render_h: u32, output_w: u32, output_h: u32, axis: [f32; 2]) -> Region {
    if render_w == 0 || render_h == 0 || output_w == 0 || output_h == 0 {
        return Region::default();
    }
    let s = normalize(settings);
    let (scale_x, scale_y) = (output_w as f64 / render_w as f64, output_h as f64 / render_h as f64);
    let (source_x, input_w) = place(render_w, s.width_percent, axis[0] + s.offset_x_percent / 100.0, scale_x);
    let (source_y, input_h) = place(render_h, s.height_percent, axis[1] + s.offset_y_percent / 100.0, scale_y);
    let x = ((source_x as f64 * scale_x).round() as u32).min(output_w - 1);
    let y = ((source_y as f64 * scale_y).round() as u32).min(output_h - 1);
    Region {
        x,
        y,
        width: ((input_w as f64 * scale_x).round() as u32).clamp(1, output_w - x),
        height: ((input_h as f64 * scale_y).round() as u32).clamp(1, output_h - y),
        input_w,
        input_h,
        source_x,
        source_y,
    }
}

/// The centre of physical eye `eye` for `center_region`, with the settings to place it with. When eye tracking drives
/// the region, the centre is the gaze UV (already carrying the offset, so the placed settings carry none); otherwise
/// the lens axis and the user offset, as before.
pub fn placed_centre(eye: usize, settings: Settings) -> ([f32; 2], Settings) {
    let s = normalize(settings);
    let idx = eye.min(1);
    let base = [eye_axis(0), eye_axis(1)];
    let resolved = crate::eye_gaze::resolve_eye_centers(
        base,
        s.width_percent,
        s.height_percent,
        s.offset_x_percent,
        s.offset_y_percent,
    );
    match resolved[idx] {
        Some(uv) => (uv, Settings { offset_x_percent: 0.0, offset_y_percent: 0.0, ..s }),
        None => (base[idx], s),
    }
}

/// Computes `(moved, center_reset, saccade_reset, crop_shift)` between two same-sized central crops.
///
/// Small and medium moves shift central motion vectors by `(next.source_x - prev.source_x, next.source_y - prev.source_y)`
/// so DLSS temporal history tracks the moving crop; jumps larger than 60% of the central crop span reset ONLY the
/// central DLSS feature (`center_reset = true, crop_shift = [0, 0]`) while leaving peripheral DLSS untouched.
pub fn compute_crop_step(explicit_reset: bool, prev: Region, next: Region) -> (bool, bool, bool, [f32; 2]) {
    let moved = prev.x != next.x
        || prev.y != next.y
        || prev.source_x != next.source_x
        || prev.source_y != next.source_y;
    if explicit_reset {
        return (moved, true, false, [0.0, 0.0]);
    }
    if !moved {
        return (false, false, false, [0.0, 0.0]);
    }
    let dx = next.source_x as f32 - prev.source_x as f32;
    let dy = next.source_y as f32 - prev.source_y as f32;
    let large_saccade = dx.abs() > prev.input_w as f32 * 0.60 || dy.abs() > prev.input_h as f32 * 0.60;
    if large_saccade {
        (true, true, true, [0.0, 0.0])
    } else {
        (true, false, false, [dx, dy])
    }
}

/// ParseSetting: one ini line, as `sscanf_s` reads it; xr_foveated_edges (the old form) sets the axes no explicit key set.
///
/// # Safety
/// `line` is a C string.
pub unsafe fn parse_setting(line: *const c_char, v: &mut Settings) -> bool {
    let (mut number, mut amount) = (0i32, 0f32);
    // SAFETY: the caller's line; each field converted into its own type.
    unsafe {
        if scan(line, c"xr_foveated_dlss = %d", &[ptr(&mut number)]) == 1 {
            v.mode = number;
            return true;
        }
        if scan(line, c"xr_foveated_width = %f", &[ptr(&mut amount)]) == 1 {
            v.width_percent = amount;
            if amount.is_finite() {
                v.parsed_dimensions |= PARSED_WIDTH;
            } else {
                v.parsed_dimensions &= !PARSED_WIDTH;
            }
            return true;
        }
        if scan(line, c"xr_foveated_height = %f", &[ptr(&mut amount)]) == 1 {
            v.height_percent = amount;
            if amount.is_finite() {
                v.parsed_dimensions |= PARSED_HEIGHT;
            } else {
                v.parsed_dimensions &= !PARSED_HEIGHT;
            }
            return true;
        }
        if scan(line, c"xr_foveated_center_x = %f", &[ptr(&mut amount)]) == 1 {
            v.offset_x_percent = amount;
            if amount.is_finite() {
                v.parsed_dimensions |= PARSED_CENTER_X;
            } else {
                v.parsed_dimensions &= !PARSED_CENTER_X;
            }
            return true;
        }
        if scan(line, c"xr_foveated_center_y = %f", &[ptr(&mut amount)]) == 1 {
            v.offset_y_percent = amount;
            if amount.is_finite() {
                v.parsed_dimensions |= PARSED_CENTER_Y;
            } else {
                v.parsed_dimensions &= !PARSED_CENTER_Y;
            }
            return true;
        }
        // The old keys were offsets from the image centre; their default (0, -10) put the region about on a Quest 3's
        // lens axis, so an old offset becomes one from the axis relative to that default.
        if scan(line, c"xr_foveated_offset_x = %f", &[ptr(&mut amount)]) == 1 {
            if v.parsed_dimensions & PARSED_CENTER_X == 0 {
                v.offset_x_percent = amount;
            }
            return true;
        }
        if scan(line, c"xr_foveated_offset_y = %f", &[ptr(&mut amount)]) == 1 {
            if v.parsed_dimensions & PARSED_CENTER_Y == 0 {
                v.offset_y_percent = amount - OLD_DEFAULT_OFFSET_Y;
            }
            return true;
        }
        if scan(line, c"xr_foveated_edges = %f", &[ptr(&mut amount)]) == 1 {
            let size = 100.0 - 2.0 * cpp_clamp(amount, 0.0, 40.0);
            if v.parsed_dimensions & PARSED_WIDTH == 0 {
                v.width_percent = if amount.is_finite() { size } else { DEFAULTS.width_percent };
            }
            if v.parsed_dimensions & PARSED_HEIGHT == 0 {
                v.height_percent = if amount.is_finite() { size } else { DEFAULTS.height_percent };
            }
            return true;
        }
        if scan(line, c"xr_foveated_boundary = %d", &[ptr(&mut number)]) == 1 {
            v.show_boundary = number != 0;
            return true;
        }
    }
    false
}

/// WriteSettings' text.
pub fn settings_text(v: Settings) -> std::ffi::CString {
    let v = normalize(v);
    format(
        c"xr_foveated_dlss=%d\nxr_foveated_width=%.2f\nxr_foveated_height=%.2f\nxr_foveated_boundary=%d\nxr_foveated_center_x=%.2f\nxr_foveated_center_y=%.2f\n",
        &[
            Arg::I(v.mode),
            Arg::F(v.width_percent as f64),
            Arg::F(v.height_percent as f64),
            Arg::I(v.show_boundary as i32),
            Arg::F(v.offset_x_percent as f64),
            Arg::F(v.offset_y_percent as f64),
        ],
    )
}

// ---- the settings the passes read (GetSettings / SetSettings ...)

static DELAY: Mutex<SettingsDelay> = Mutex::new(SettingsDelay::NEW);
fn delay() -> std::sync::MutexGuard<'static, SettingsDelay> {
    DELAY.lock().unwrap_or_else(|p| p.into_inner())
}
/// True while the overlay's unified region width/height slider is actively being dragged.
pub(crate) fn is_editing() -> bool {
    delay().editing
}
/// Advances `DELAY` to `now` and snapshots `(applied, apply_after, editing)` under a single lock so VRS stays
/// lock-step with DLSS, FSR, and lighting regardless of per-frame tick order.
pub(crate) fn update_and_delay_state(now: u64) -> (Settings, u64, bool) {
    let mut d = delay();
    d.update(now);
    (d.applied, d.apply_after, d.editing)
}
/// Applies INI-loaded settings immediately unless the user is actively dragging a UI slider (avoids Frame-1 and
/// live-INI double-allocations in FSR/DLSS/VRS on startup or external config reloads).
pub fn set_settings_immediate(v: Settings) {
    delay().apply_immediate(v, tick_ms());
}
fn tick_ms() -> u64 {
    // SAFETY: a plain clock read.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

// ---- the C ABI (include/Render/FoveatedDlss.hpp)

#[no_mangle]
pub extern "C" fn cvr_foveated_normalize(v: Settings) -> Settings {
    normalize(v)
}
#[no_mangle]
pub extern "C" fn cvr_foveated_enabled(v: Settings) -> bool {
    enabled(v)
}
#[no_mangle]
pub extern "C" fn cvr_foveated_get_settings() -> Settings {
    delay().requested
}
#[no_mangle]
pub extern "C" fn cvr_foveated_get_applied_settings() -> Settings {
    delay().applied
}
#[no_mangle]
pub extern "C" fn cvr_foveated_set_settings(v: Settings) {
    delay().request(v, tick_ms());
}
#[no_mangle]
pub extern "C" fn cvr_foveated_set_ui_editing(active: bool) {
    delay().set_editing(active, tick_ms());
}
#[no_mangle]
pub extern "C" fn cvr_foveated_update_settings() {
    delay().update(tick_ms());
}
#[no_mangle]
pub extern "C" fn cvr_foveated_center_region(v: Settings, render_w: u32, render_h: u32, output_w: u32, output_h: u32) -> Region {
    center_region(v, render_w, render_h, output_w, output_h, [0.5, 0.5])
}
/// # Safety
/// `line` is a C string, `v` a Settings.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_parse_setting(line: *const c_char, v: *mut Settings) -> bool {
    // SAFETY: the caller's line and settings.
    match unsafe { v.as_mut() } {
        Some(v) if !line.is_null() => unsafe { parse_setting(line, v) },
        _ => false,
    }
}
/// # Safety
/// `file` is an open C runtime FILE.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_write_settings(file: *mut c_void, v: Settings) {
    // SAFETY: the caller's FILE.
    unsafe { cvr_crt::fputs_to(file, &settings_text(v)) };
}
/// SettingsDelay::Request on the caller's delay.
///
/// # Safety
/// `d` is a SettingsDelay.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_delay_request(d: *mut SettingsDelay, v: Settings, now: u64) {
    // SAFETY: the caller's delay.
    if let Some(d) = unsafe { d.as_mut() } {
        d.request(v, now);
    }
}
/// # Safety
/// `d` is a SettingsDelay.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_delay_set_editing(d: *mut SettingsDelay, active: bool, now: u64) {
    // SAFETY: the caller's delay.
    if let Some(d) = unsafe { d.as_mut() } {
        d.set_editing(active, now);
    }
}
/// # Safety
/// `d` is a SettingsDelay.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_delay_update(d: *mut SettingsDelay, now: u64) {
    // SAFETY: the caller's delay.
    if let Some(d) = unsafe { d.as_mut() } {
        d.update(now);
    }
}

fn le_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn le_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

/// Returns `true` when a PE image's `IMAGE_EXPORT_DIRECTORY.Name` equals `expected` (ASCII case-insensitive, NUL-terminated).
pub fn pe_export_name_is<'a>(
    mut read_at: impl FnMut(usize, usize) -> Option<&'a [u8]>,
    expected: &[u8],
) -> bool {
    let mut check = || -> Option<bool> {
        let dos = read_at(0, 64)?;
        if dos.len() < 64 || le_u16(dos, 0)? != 0x5A4D {
            return Some(false);
        }
        let pe = le_u32(dos, 0x3C)? as usize;
        let coff = read_at(pe, 24)?;
        if coff.len() < 24 || le_u32(coff, 0)? != 0x0000_4550 {
            return Some(false);
        }
        let opt = read_at(pe.checked_add(24)?, usize::from(le_u16(coff, 20)?).min(240))?;
        let (size_of_image, exp_rva, exp_size) = match le_u16(opt, 0)? {
            0x020B if opt.len() >= 120 => (le_u32(opt, 56)?, le_u32(opt, 112)?, le_u32(opt, 116)?),
            0x010B if opt.len() >= 104 => (le_u32(opt, 56)?, le_u32(opt, 96)?, le_u32(opt, 100)?),
            _ => return Some(false),
        };
        if exp_rva == 0 || exp_size < 40 || exp_rva.checked_add(40)? > size_of_image {
            return Some(false);
        }
        let exp = read_at(exp_rva as usize, 40)?;
        if exp.len() < 40 {
            return Some(false);
        }
        let name_rva = le_u32(exp, 12)? as usize;
        let image_size = size_of_image as usize;
        let need = expected.len() + 1;
        if name_rva == 0 || name_rva >= image_size || (image_size - name_rva).min(64) < need {
            return Some(false);
        }
        let name = read_at(name_rva, need)?;
        Some(name.len() >= need && name[expected.len()] == 0 && name[..expected.len()].eq_ignore_ascii_case(expected))
    };
    check().unwrap_or(false)
}

/// Returns `true` when a PE image's `IMAGE_EXPORT_DIRECTORY.Name` is `"nvngx_dlss.dll"` (identifying DLSS Super
/// Resolution across `nvngx_dlss.dll`, NGX OTA `.bin` modules, and custom overrides).
pub fn pe_export_name_is_dlss_sr<'a>(read_at: impl FnMut(usize, usize) -> Option<&'a [u8]>) -> bool {
    pe_export_name_is(read_at, b"nvngx_dlss.dll")
}

/// Returns `true` when a PE image's `IMAGE_EXPORT_DIRECTORY.Name` is `"nvngx_dlssd.dll"` (identifying DLSS Ray
/// Reconstruction across `nvngx_dlssd.dll`, NGX OTA `.bin` modules, and custom overrides).
pub fn pe_export_name_is_dlss_rr<'a>(read_at: impl FnMut(usize, usize) -> Option<&'a [u8]>) -> bool {
    pe_export_name_is(read_at, b"nvngx_dlssd.dll")
}

fn path_ends_with_ci(path: &str, suffix: &[u8]) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= suffix.len()
        && bytes[bytes.len() - suffix.len()..].iter().zip(suffix).all(|(&a, &b)| {
            let a = if a == b'/' { b'\\' } else { a.to_ascii_lowercase() };
            a == b
        })
}

/// Returns `true` when `path` points to the game's shipped `\bin\x64\nvngx_dlss.dll`.
pub fn is_shipped_game_dlss_path(path: &str) -> bool {
    path_ends_with_ci(path, b"\\bin\\x64\\nvngx_dlss.dll")
}

/// Returns `true` when `path` points to the game's shipped `\bin\x64\nvngx_dlssd.dll`.
pub fn is_shipped_game_dlss_rr_path(path: &str) -> bool {
    path_ends_with_ci(path, b"\\bin\\x64\\nvngx_dlssd.dll")
}

/// Adjusts a full-eye `ViewToClipMatrix` to match a cropped center sub-window `[source_x..source_x+input_w] x
/// [source_y..source_y+input_h]` inside `render_w x render_h` so unprojecting cropped UV `[0,1]^2` produces the exact
/// same view-space rays as the full eye. Detects row-vector (`clip = view * P`) vs column-vector (`clip = P * view`)
/// automatically from the perspective divide entries `P[2][3]` and `P[3][2]`.
pub fn crop_view_to_clip(orig: &[f32; 16], region: Region, render_w: u32, render_h: u32) -> [f32; 16] {
    if render_w == 0 || render_h == 0 || region.input_w == 0 || region.input_h == 0 {
        return *orig;
    }
    let rw = render_w as f64;
    let rh = render_h as f64;
    let cw = region.input_w as f64;
    let ch = region.input_h as f64;
    let cx = region.source_x as f64;
    let cy = region.source_y as f64;
    // Full-eye NDC (x_f, y_f) -> crop NDC (x_c, y_c):
    //   u_f = (cx + u_c * cw) / rw, x_f = 2*u_f - 1  =>  x_c = x_f * (rw/cw) + (rw - 2*cx - cw) / cw
    //   v_f = (cy + v_c * ch) / rh, y_f = 1 - 2*v_f  =>  y_c = y_f * (rh/ch) + (2*cy + ch - rh) / ch
    let sx = (rw / cw) as f32;
    let sy = (rh / ch) as f32;
    let tx = ((rw - 2.0 * cx - cw) / cw) as f32;
    let ty = ((2.0 * cy + ch - rh) / ch) as f32;
    let mut out = *orig;
    let col_vec = orig[3 * 4 + 2].abs() > 0.5 && orig[2 * 4 + 3].abs() < 0.5;
    if col_vec {
        // clip = S_crop * (P * view)
        for c in 0..4 {
            out[c] = orig[c] * sx + orig[3 * 4 + c] * tx;
            out[4 + c] = orig[4 + c] * sy + orig[3 * 4 + c] * ty;
        }
    } else {
        // clip = (view * P) * S_crop
        for r in 0..4 {
            out[r * 4] = orig[r * 4] * sx + orig[r * 4 + 3] * tx;
            out[r * 4 + 1] = orig[r * 4 + 1] * sy + orig[r * 4 + 3] * ty;
        }
    }
    out
}

/// Captured NGX Ray Reconstruction feature creation parameters (shared with `foveated_rr.rs`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct RrFeatureConfig {
    pub output_w: u32,
    pub output_h: u32,
    pub flags: u32,
    pub quality: u32,
    pub denoise_mode: i32,
    pub roughness_mode: i32,
    pub use_hw_depth: i32,
    pub presets: [u32; 6],
}
impl RrFeatureConfig {
    pub fn matches(&self, o: &RrFeatureConfig) -> bool {
        self.output_w == o.output_w
            && self.output_h == o.output_h
            && self.flags == o.flags
            && self.quality == o.quality
    }
}

/// Ranked game RR feature registry mirroring `foveated_dlss::Registry`. Allows duplicate entries that share identical
/// `RrFeatureConfig` (such as EngineStereo Eye 0 + Eye 1 viewports) without falsely treating them as ambiguous.
#[derive(Default)]
pub struct RrFeatureRegistry {
    entries: Vec<(usize, usize, u32, RrFeatureConfig)>,
}
impl RrFeatureRegistry {
    pub fn remember(&mut self, handle: usize, parameters: usize, view: u32, config: RrFeatureConfig) {
        if self.entries.len() >= 128 {
            self.entries.remove(0);
        }
        if let Some(e) = self.entries.iter_mut().find(|e| {
            (handle != 0 && e.0 == handle)
                || (handle == 0 && parameters != 0 && e.1 == parameters && e.2 == view)
        }) {
            *e = (handle, parameters, view, config);
        } else {
            self.entries.push((handle, parameters, view, config));
        }
    }
    pub fn has_matching_config(&self, want: &RrFeatureConfig) -> bool {
        self.entries.iter().any(|e| e.3.matches(want))
    }
    pub fn find(&self, handle: usize, parameters: usize, view: u32, config: &mut RrFeatureConfig) -> bool {
        let mut best: Option<&(usize, usize, u32, RrFeatureConfig)> = None;
        let mut best_rank = 0u32;
        let mut ambiguous = false;
        for e in self.entries.iter().rev() {
            if !e.3.matches(config) {
                continue;
            }
            let rank = if handle != 0 && e.0 == handle {
                3
            } else if parameters != 0 && e.1 == parameters {
                2
            } else if view != 0 && e.2 == view {
                1
            } else {
                0
            };
            match best {
                Some(b) if rank < best_rank => {}
                Some(b) if rank == best_rank => {
                    if rank <= 1 && e.3 != b.3 {
                        ambiguous = true;
                    }
                }
                _ => {
                    best = Some(e);
                    best_rank = rank;
                    ambiguous = false;
                }
            }
        }
        match best {
            Some(b) if !ambiguous => {
                *config = b.3;
                true
            }
            _ => false,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centre_region_lands_on_output_pixels() {
        let s = Settings { mode: 1, width_percent: 60.0, height_percent: 60.0, show_boundary: false, offset_x_percent: 0.0, offset_y_percent: 0.0, parsed_dimensions: 0 };
        for (render, output) in [(1485u32, 2560u32), (1081, 1864), (1169, 2016)] {
            let r = center_region(s, render, render, output, output, [0.5, 0.5]);
            let scale = output as f64 / render as f64;
            assert!((r.input_w as i64 - (render as f64 * 0.6).round() as i64).abs() <= 8);
            assert!(((r.source_x as f64 + r.input_w as f64 * 0.5) - render as f64 * 0.5).abs() <= 9.0);
            // origin and size within a twentieth of an output pixel of whole pixels
            for v in [r.source_x as f64 * scale, r.input_w as f64 * scale] {
                assert!((v - v.round()).abs() < 0.05, "{render}->{output}: {v}");
            }
            assert!(r.x + r.width <= output && r.y + r.height <= output);
        }
    }

    #[test]
    fn centre_follows_the_lens_axis() {
        let s = Settings { mode: 2, width_percent: 70.0, height_percent: 65.0, show_boundary: false, offset_x_percent: 0.0, offset_y_percent: 0.0, parsed_dimensions: 0 };
        // Quest 3's left eye: 54 deg left, 40 right, 44.6 up, 54.7 down
        let axis = axis_of((-0.942f32).tan(), 0.698f32.tan(), (-0.954f32).tan(), 0.778f32.tan());
        assert!((axis[0] - 0.621).abs() < 0.01 && (axis[1] - 0.41).abs() < 0.01, "{axis:?}");
        let r = center_region(s, 1081, 1169, 1864, 2016, axis);
        let centre = (r.source_x as f32 + r.input_w as f32 * 0.5) / 1081.0;
        // 0.621 wanted; a 70 % region stops at the image's right edge first
        assert!(r.source_x + r.input_w <= 1081 && centre > 0.6, "{r:?}");
        let vertical = (r.source_y as f32 + r.input_h as f32 * 0.5) / 1169.0;
        assert!((vertical - 0.41).abs() < 0.01, "{r:?}");
    }

    #[test]
    fn old_offsets_migrate_to_the_axis() {
        let mut v = DEFAULTS;
        unsafe {
            assert!(parse_setting(c"xr_foveated_offset_x = 3".as_ptr(), &mut v));
            assert!(parse_setting(c"xr_foveated_offset_y = -10".as_ptr(), &mut v));
        }
        assert_eq!((v.offset_x_percent, v.offset_y_percent), (3.0, 0.0));
        let mut v = DEFAULTS;
        unsafe {
            assert!(parse_setting(c"xr_foveated_center_y = 4".as_ptr(), &mut v));
            assert!(parse_setting(c"xr_foveated_offset_y = -10".as_ptr(), &mut v));
        }
        assert_eq!(v.offset_y_percent, 4.0);
        assert!(settings_text(DEFAULTS).to_str().unwrap().contains("xr_foveated_center_y=0.00"));
    }

    #[test]
    fn the_delay_holds_a_rebuild_a_second() {
        let mut d = SettingsDelay::NEW;
        let mut s = DEFAULTS;
        s.mode = 1;
        d.request(s, 0);
        d.update(500);
        assert_eq!(d.applied.mode, 0);
        d.update(1000);
        assert_eq!(d.applied.mode, 1);
        s.mode = 0;
        d.request(s, 2000);
        assert_eq!(d.applied.mode, 0);
    }

    #[test]
    fn edges_fill_only_the_axes_not_set() {
        let mut v = DEFAULTS;
        unsafe {
            assert!(parse_setting(c"xr_foveated_width = 50".as_ptr(), &mut v));
            assert!(parse_setting(c"xr_foveated_edges = 10".as_ptr(), &mut v));
        }
        assert_eq!((v.width_percent, v.height_percent), (50.0, 80.0));
    }

    #[test]
    fn reconcile_vrs_region_migrates_legacy_keys_and_preserves_canonical_precedence() {
        // 1. Hand-edited INI with only legacy xr_vrs_* keys (no xr_foveated_* region keys) migrates cleanly.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            let (ok, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
            assert!(ok && m1 == 0);
            let (ok, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=45".as_ptr(), &mut v);
            assert!(ok && m2 == PARSED_VRS_WIDTH);
            let (ok, m3) = crate::vrs::parse_setting_with_mask(c"xr_vrs_height=42".as_ptr(), &mut v);
            assert!(ok && m3 == PARSED_VRS_HEIGHT);
            let (ok, m4) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_x=-6".as_ptr(), &mut v);
            assert!(ok && m4 == PARSED_VRS_OFFSET_X);
            let (ok, m5) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_y=4".as_ptr(), &mut v);
            assert!(ok && m5 == PARSED_VRS_OFFSET_Y);
            f.parsed_dimensions |= m1 | m2 | m3 | m4 | m5;
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent, rf.offset_x_percent, rf.offset_y_percent), (45.0, 42.0, -6.0, 4.0));
        assert_eq!((rv.mode, rv.width, rv.height, rv.offset_x, rv.offset_y), (2, 45.0, 42.0, -6.0, 4.0));

        // 2. Saved pre-unification VRS-only INI (DLSS/FSR off, xr_foveated_* still at exact defaults, xr_vrs_* customized)
        //    migrates the user's VRS region rather than silently resetting to 70x65.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            assert!(parse_setting(c"xr_foveated_dlss=0".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_width=70.00".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_height=65.00".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_center_x=0.00".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_center_y=0.00".as_ptr(), &mut f));
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=50.00".as_ptr(), &mut v);
            let (_, m3) = crate::vrs::parse_setting_with_mask(c"xr_vrs_height=48.00".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2 | m3;
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent), (50.0, 48.0));
        assert_eq!((rv.width, rv.height), (50.0, 48.0));

        // 3. When DLSS or FSR is active, canonical xr_foveated_* wins even if left at defaults and drives VRS too.
        f.mode = 3;
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent), (70.0, 65.0));
        assert_eq!((rv.width, rv.height), (70.0, 65.0));
        f.mode = 0;
        let (rf, rv) = reconcile_vrs_region(f, v, 2);
        assert_eq!((rf.width_percent, rf.height_percent), (70.0, 65.0));
        assert_eq!((rv.width, rv.height), (70.0, 65.0));

        // 4. Disabled VRS leftover does not override explicit canonical xr_foveated_* defaults.
        v.mode = 0;
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent), (70.0, 65.0));
        assert_eq!((rv.mode, rv.width, rv.height), (0, 70.0, 65.0));

        // 5. Explicit non-default xr_foveated_* always beats legacy xr_vrs_* regardless of parse order.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=85".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2;
            assert!(parse_setting(c"xr_foveated_width=40".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_height=40".as_ptr(), &mut f));
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent), (40.0, 40.0));
        assert_eq!((rv.width, rv.height), (40.0, 40.0));

        // 6. Legacy xr_foveated_edges is never clobbered by legacy xr_vrs_width (including edges=15 -> 70x70 and
        //    edges=17.5 -> 65x65 with active VRS).
        for (edges_line, expected) in [
            (c"xr_foveated_edges=25", 50.0f32),
            (c"xr_foveated_edges=15", 70.0f32),
            (c"xr_foveated_edges=17.5", 65.0f32),
        ] {
            let mut f = DEFAULTS;
            let mut v = crate::vrs::Settings::default();
            unsafe {
                assert!(parse_setting(edges_line.as_ptr(), &mut f));
                let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
                let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=40".as_ptr(), &mut v);
                let (_, m3) = crate::vrs::parse_setting_with_mask(c"xr_vrs_height=40".as_ptr(), &mut v);
                f.parsed_dimensions |= m1 | m2 | m3;
            }
            let (rf, rv) = reconcile_vrs_region(f, v, 0);
            assert_eq!((rf.width_percent, rf.height_percent), (expected, expected));
            assert_eq!((rv.width, rv.height), (expected, expected));
        }

        // 6b. All-or-nothing migration: customizing any xr_foveated_* axis blocks partial-axis merges from xr_vrs_*
        //     and protects legacy xr_foveated_offset_x/y values.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            assert!(parse_setting(c"xr_foveated_width=45".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_offset_x=0".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_offset_y=-10".as_ptr(), &mut f));
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=85".as_ptr(), &mut v);
            let (_, m3) = crate::vrs::parse_setting_with_mask(c"xr_vrs_height=80".as_ptr(), &mut v);
            let (_, m4) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_x=12".as_ptr(), &mut v);
            let (_, m5) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_y=8".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2 | m3 | m4 | m5;
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent, rf.offset_x_percent, rf.offset_y_percent), (45.0, 65.0, 0.0, 0.0));
        assert_eq!((rv.width, rv.height, rv.offset_x, rv.offset_y), (45.0, 65.0, 0.0, 0.0));

        // 7. Disabled VRS leftovers never override active DLSS/FSR/lighting or legacy xr_foveated_offset/edges.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            assert!(parse_setting(c"xr_foveated_dlss=2".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_offset_x=0".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_offset_y=-10".as_ptr(), &mut f));
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=0".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=45".as_ptr(), &mut v);
            let (_, m3) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_x=12".as_ptr(), &mut v);
            let (_, m4) = crate::vrs::parse_setting_with_mask(c"xr_vrs_offset_y=8".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2 | m3 | m4;
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent, rf.offset_x_percent, rf.offset_y_percent), (70.0, 65.0, 0.0, 0.0));
        assert_eq!((rv.mode, rv.width, rv.offset_x, rv.offset_y), (0, 70.0, 0.0, 0.0));

        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            assert!(parse_setting(c"xr_foveated_edges=15".as_ptr(), &mut f));
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=0".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=40".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2;
        }
        let (rf, _) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rf.height_percent), (70.0, 70.0));

        // 8. Non-finite xr_foveated_width (including overriding an earlier valid line) does not block active-VRS fallback.
        let mut f = DEFAULTS;
        let mut v = crate::vrs::Settings::default();
        unsafe {
            assert!(parse_setting(c"xr_foveated_width=45".as_ptr(), &mut f));
            assert!(parse_setting(c"xr_foveated_width=nan".as_ptr(), &mut f));
            let (_, m1) = crate::vrs::parse_setting_with_mask(c"xr_vrs=2".as_ptr(), &mut v);
            let (_, m2) = crate::vrs::parse_setting_with_mask(c"xr_vrs_width=52".as_ptr(), &mut v);
            f.parsed_dimensions |= m1 | m2;
        }
        let (rf, rv) = reconcile_vrs_region(f, v, 0);
        assert_eq!((rf.width_percent, rv.width), (52.0, 52.0));
    }

    #[test]
    fn dimension_changes_debounce_even_when_dlss_mode_is_off() {
        let mut d = SettingsDelay::NEW;
        let mut s = DEFAULTS;
        s.width_percent = 45.0;
        d.set_editing(true, 100);
        d.request(s, 100);
        d.update(5000);
        // Held while dragging even though DLSS mode == 0 (protects FSR/VRS/lighting from mid-drag thrash).
        assert_eq!(d.applied.width_percent, 70.0);
        d.set_editing(false, 5000);
        d.update(5999);
        assert_eq!(d.applied.width_percent, 70.0);
        d.update(6000);
        assert_eq!(d.applied.width_percent, 45.0);

        // Offset-only move while DLSS mode == 0 still applies immediately without waiting 1s.
        s.offset_x_percent = -8.0;
        d.request(s, 6100);
        assert_eq!(d.applied.offset_x_percent, -8.0);

        // INI-loaded immediate apply commits dimensions at once when not dragging, but defers during an active drag.
        let mut ini = DEFAULTS;
        ini.width_percent = 40.0;
        ini.height_percent = 40.0;
        d.apply_immediate(ini, 7000);
        assert_eq!((d.applied.width_percent, d.applied.height_percent, d.apply_after), (40.0, 40.0, 0));
        d.set_editing(true, 7100);
        ini.width_percent = 55.0;
        d.apply_immediate(ini, 7100);
        assert_eq!(d.applied.width_percent, 40.0);
        d.set_editing(false, 7500);
        d.update(8500);
        assert_eq!(d.applied.width_percent, 55.0);
    }

    #[test]
    fn region_radii_and_fixed_center_match_box_geometry() {
        for (w, h, span) in [
            (20.0f32, 20.0f32, 0.14f32),
            (40.0, 40.0, 0.14),
            (40.0, 40.0, 0.12),
            (70.0, 65.0, 0.14),
            (100.0, 20.0, 0.14),
        ] {
            let s = Settings { width_percent: w, height_percent: h, ..DEFAULTS };
            let r = region_radii(s, span);
            let box_area = (w * 0.01) * (h * 0.01);
            let circle_area = core::f32::consts::PI * r[0] * r[0];
            assert!((circle_area - box_area).abs() < 1e-5, "{w}x{h}: area {circle_area} != {box_area}");
            assert!((r[1] - (r[0] + span).min(0.95)).abs() < 1e-5, "{w}x{h}: r={r:?}");
        }
        // 100% x 100% covers all four eye corners without any peripheral coarsening.
        assert_eq!(region_radii(Settings { width_percent: 100.0, height_percent: 100.0, ..DEFAULTS }, 0.14), [1.5, 1.5]);
        // Elongated 100x20 keeps circular radius well below 0.50 (no full-vertical-span blowup).
        let strip = region_radii(Settings { width_percent: 100.0, height_percent: 20.0, ..DEFAULTS }, 0.14);
        assert!(strip[0] < 0.30 && strip[1] < 0.45, "{strip:?}");
        // Default 70x65 preserves meaningful mid/outer periphery rings (r_in ~0.381, r_out ~0.521).
        let def = region_radii(DEFAULTS, 0.14);
        assert!((def[0] - 0.38064).abs() < 1e-4 && (def[1] - 0.52064).abs() < 1e-4, "{def:?}");
        // Fixed center respects offsets and clamps inside [half_w, 1 - half_w] x [half_h, 1 - half_h].
        let s = Settings { width_percent: 40.0, height_percent: 50.0, offset_x_percent: 10.0, offset_y_percent: -5.0, ..DEFAULTS };
        let c = fixed_region_center([0.5, 0.5], s);
        assert!((c[0] - 0.6).abs() < 1e-5 && (c[1] - 0.45).abs() < 1e-5, "{c:?}");
        let clamped = fixed_region_center([0.9, 0.1], s);
        assert!((clamped[0] - 0.8).abs() < 1e-5 && (clamped[1] - 0.25).abs() < 1e-5, "{clamped:?}");
        let nan_safe = fixed_region_center([f32::NAN, f32::INFINITY], s);
        assert!((nan_safe[0] - 0.6).abs() < 1e-5 && (nan_safe[1] - 0.45).abs() < 1e-5, "{nan_safe:?}");

        // resolve_region_centers uses fixed clamped center when eye tracking is off, and gaze UV when driving.
        let _gaze_guard = crate::eye_gaze::test_guard();
        let axes = [[0.60, 0.42], [0.40, 0.42]];
        let (l_fixed, r_fixed) = resolve_region_centers(axes, s);
        assert!((l_fixed[0] - 0.70).abs() < 1e-5 && (l_fixed[1] - 0.37).abs() < 1e-5, "{l_fixed:?}");
        assert!((r_fixed[0] - 0.50).abs() < 1e-5 && (r_fixed[1] - 0.37).abs() < 1e-5, "{r_fixed:?}");

        crate::eye_gaze::set_test_gaze(
            true,
            true,
            crate::eye_gaze::TrackingState::Active,
            1.0,
            [[0.25, 0.70], [0.75, 0.30]],
        );
        let (l_gaze, r_gaze) = resolve_region_centers(axes, s);
        assert!((l_gaze[0] - 0.25).abs() < 1e-5 && (l_gaze[1] - 0.70).abs() < 1e-5, "{l_gaze:?}");
        assert!((r_gaze[0] - 0.75).abs() < 1e-5 && (r_gaze[1] - 0.30).abs() < 1e-5, "{r_gaze:?}");
    }

    #[test]
    fn offset_only_changes_apply_immediately_without_rebuild_delay() {
        let mut d = SettingsDelay::NEW;
        let mut s = DEFAULTS;
        s.mode = 2;
        d.request(s, 0);
        d.update(1000);
        assert_eq!(d.applied.mode, 2);

        s.offset_x_percent = 12.5;
        s.offset_y_percent = -8.0;
        d.request(s, 1100);
        assert_eq!((d.applied.offset_x_percent, d.applied.offset_y_percent), (12.5, -8.0));
    }

    #[test]
    fn compute_crop_step_shifts_small_moves_and_resets_large_saccades() {
        let prev = Region { x: 100, y: 100, width: 800, height: 800, input_w: 400, input_h: 400, source_x: 50, source_y: 50 };
        assert_eq!(compute_crop_step(false, prev, prev), (false, false, false, [0.0, 0.0]));

        let small = Region { x: 140, y: 80, source_x: 70, source_y: 40, ..prev };
        assert_eq!(compute_crop_step(false, prev, small), (true, false, false, [20.0, -10.0]));

        let saccade = Region { x: 620, y: 100, source_x: 310, source_y: 50, ..prev }; // dx = 260 > 400 * 0.60 = 240
        assert_eq!(compute_crop_step(false, prev, saccade), (true, true, true, [0.0, 0.0]));

        assert_eq!(compute_crop_step(true, prev, small), (true, true, false, [0.0, 0.0]));
    }

    #[test]
    fn pe_export_name_and_shipped_path_identify_dlss_sr_overrides() {
        let make_pe64 = |name: &[u8], exp_rva: u32, name_rva: u32| -> Vec<u8> {
            let total = name_rva as usize + name.len();
            let mut b = vec![0u8; total.max(0x280)];
            b[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
            b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            b[0x80..0x84].copy_from_slice(&0x0000_4550u32.to_le_bytes());
            b[0x80 + 20..0x80 + 22].copy_from_slice(&240u16.to_le_bytes());
            b[0x98..0x9A].copy_from_slice(&0x020Bu16.to_le_bytes());
            b[0x98 + 56..0x98 + 60].copy_from_slice(&(total as u32).to_le_bytes());
            b[0x98 + 112..0x98 + 116].copy_from_slice(&exp_rva.to_le_bytes());
            b[0x98 + 116..0x98 + 120].copy_from_slice(&40u32.to_le_bytes());
            if (exp_rva as usize) + 16 <= b.len() {
                b[exp_rva as usize + 12..exp_rva as usize + 16].copy_from_slice(&name_rva.to_le_bytes());
            }
            if (name_rva as usize) + name.len() <= b.len() {
                b[name_rva as usize..name_rva as usize + name.len()].copy_from_slice(name);
            }
            b
        };
        let check = |b: &[u8]| pe_export_name_is_dlss_sr(|off, len| b.get(off..off.checked_add(len)?));
        assert!(check(&make_pe64(b"nvngx_dlss.dll\0", 0x200, 0x240)));
        assert!(check(&make_pe64(b"NVNGX_DLSS.DLL\0", 0x200, 0x240)));
        for other in [b"nvngx_dlssd.dll\0".as_slice(), b"nvngx_dlssg.dll\0", b"sl.dlss.dll\0", b"nvngx_dlss.dll_x\0"] {
            assert!(!check(&make_pe64(other, 0x200, 0x240)));
        }
        assert!(!check(&make_pe64(b"nvngx_dlss.dll\0", 0, 0x240)));
        let mut bad = make_pe64(b"nvngx_dlss.dll\0", 0x200, 0x240);
        bad[0x200 + 12..0x200 + 16].copy_from_slice(&0x900u32.to_le_bytes());
        assert!(!check(&bad));
        bad[0x98 + 112..0x98 + 116].copy_from_slice(&0x900u32.to_le_bytes());
        assert!(!check(&bad));
        let valid = make_pe64(b"nvngx_dlss.dll\0", 0x200, 0x240);
        assert!(!check(&[]) && !check(&valid[..32]) && !check(&valid[..0x80 + 20]));
        assert!(is_shipped_game_dlss_path(r"C:\Games\Cyberpunk 2077\bin\x64\nvngx_dlss.dll"));
        assert!(is_shipped_game_dlss_path("D:/Cyberpunk 2077/BIN/X64/NVNGX_DLSS.DLL"));
        assert!(!is_shipped_game_dlss_path(r"C:\ProgramData\NVIDIA\NGX\models\dlss\versions\1\files\160_E658700.bin"));
        assert!(!is_shipped_game_dlss_path(r"C:\DLSS\nvngx_dlss.dll"));
    }

    #[test]
    fn ultra_performance_mode_clamps_scales_and_round_trips() {
        let mut s = DEFAULTS;
        s.mode = 4;
        assert_eq!(normalize(s).mode, 4);
        assert!(enabled(s));
        assert!((peripheral_scale(4) - (1.0 / 3.0)).abs() < 1e-6);
        assert_eq!(peripheral_scale(3), 0.5);
        assert_eq!(peripheral_scale(2), 0.75);
        assert_eq!(peripheral_scale(1), 1.0);
        assert_eq!(peripheral_scale(0), 1.0);
        assert!((rr_peripheral_scale(4) - (1.0 / 3.0)).abs() < 1e-6);
        assert_eq!(rr_peripheral_scale(3), 0.5);
        assert_eq!(rr_peripheral_scale(2), 0.6);
        assert_eq!(rr_peripheral_scale(1), 0.75);
        assert_eq!(rr_peripheral_scale(0), 1.0);

        let mut high = DEFAULTS;
        high.mode = 9;
        assert_eq!(normalize(high).mode, MAX_MODE);
        assert!((peripheral_scale(9) - (1.0 / 3.0)).abs() < 1e-6);

        let mut low = DEFAULTS;
        low.mode = -3;
        assert_eq!(normalize(low).mode, 0);
        assert_eq!(peripheral_scale(-3), 1.0);

        let mut parsed = DEFAULTS;
        unsafe {
            assert!(parse_setting(c"xr_foveated_dlss = 4".as_ptr(), &mut parsed));
        }
        assert_eq!(parsed.mode, 4);
        assert!(settings_text(parsed).to_str().unwrap().contains("xr_foveated_dlss=4\n"));
    }

    #[test]
    fn pe_export_name_and_shipped_path_identify_dlss_rr_overrides() {
        let make_pe64 = |name: &[u8], exp_rva: u32, name_rva: u32| -> Vec<u8> {
            let total = name_rva as usize + name.len();
            let mut b = vec![0u8; total.max(0x280)];
            b[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
            b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
            b[0x80..0x84].copy_from_slice(&0x0000_4550u32.to_le_bytes());
            b[0x80 + 20..0x80 + 22].copy_from_slice(&240u16.to_le_bytes());
            b[0x98..0x9A].copy_from_slice(&0x020Bu16.to_le_bytes());
            b[0x98 + 56..0x98 + 60].copy_from_slice(&(total as u32).to_le_bytes());
            b[0x98 + 112..0x98 + 116].copy_from_slice(&exp_rva.to_le_bytes());
            b[0x98 + 116..0x98 + 120].copy_from_slice(&40u32.to_le_bytes());
            if (exp_rva as usize) + 16 <= b.len() {
                b[exp_rva as usize + 12..exp_rva as usize + 16].copy_from_slice(&name_rva.to_le_bytes());
            }
            if (name_rva as usize) + name.len() <= b.len() {
                b[name_rva as usize..name_rva as usize + name.len()].copy_from_slice(name);
            }
            b
        };
        let check_rr = |b: &[u8]| pe_export_name_is_dlss_rr(|off, len| b.get(off..off.checked_add(len)?));
        assert!(check_rr(&make_pe64(b"nvngx_dlssd.dll\0", 0x200, 0x240)));
        assert!(check_rr(&make_pe64(b"NVNGX_DLSSD.DLL\0", 0x200, 0x240)));
        assert!(!check_rr(&make_pe64(b"nvngx_dlss.dll\0", 0x200, 0x240)));
        assert!(is_shipped_game_dlss_rr_path(r"C:\Games\Cyberpunk 2077\bin\x64\nvngx_dlssd.dll"));
        assert!(!is_shipped_game_dlss_rr_path(r"C:\ProgramData\NVIDIA\NGX\models\dlssd\versions\20318480\files\160_E658700.bin"));
    }

    #[test]
    fn crop_view_to_clip_matches_full_eye_subfrustum_for_both_conventions() {
        let (l, r, b, t, n) = (-1.439f32, 0.902f32, -1.390f32, 0.965f32, 0.02f32);
        let p_row: [f32; 16] = [
            2.0 / (r - l), 0.0, 0.0, 0.0,
            0.0, 2.0 / (t - b), 0.0, 0.0,
            -(r + l) / (r - l), -(t + b) / (t - b), 0.0, 1.0,
            0.0, 0.0, n, 0.0,
        ];
        let mut p_col = [0.0f32; 16];
        for i in 0..4 {
            for j in 0..4 {
                p_col[i * 4 + j] = p_row[j * 4 + i];
            }
        }
        let region = Region { x: 1195, y: 664, width: 757, height: 783, source_x: 693, source_y: 385, input_w: 439, input_h: 454 };
        let (rw, rh) = (1480u32, 1489u32);
        let c_row = crop_view_to_clip(&p_row, region, rw, rh);
        let c_col = crop_view_to_clip(&p_col, region, rw, rh);
        for &(u_c, v_c) in &[(0.0f32, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.37, 0.61)] {
            let u_f = (region.source_x as f32 + u_c * region.input_w as f32) / rw as f32;
            let v_f = (region.source_y as f32 + v_c * region.input_h as f32) / rh as f32;
            let ndc_fx = 2.0 * u_f - 1.0;
            let ndc_fy = 1.0 - 2.0 * v_f;
            let z = 5.0f32;
            let vx = (ndc_fx * (r - l) * 0.5 + (r + l) * 0.5) * z;
            let vy = (ndc_fy * (t - b) * 0.5 + (t + b) * 0.5) * z;
            let cx_r = vx * c_row[0] + vy * c_row[4] + z * c_row[8] + c_row[12];
            let cy_r = vx * c_row[1] + vy * c_row[5] + z * c_row[9] + c_row[13];
            let cw_r = vx * c_row[3] + vy * c_row[7] + z * c_row[11] + c_row[15];
            let exp_x = 2.0 * u_c - 1.0;
            let exp_y = 1.0 - 2.0 * v_c;
            assert!((cx_r / cw_r - exp_x).abs() < 1e-4, "row x: {} vs {}", cx_r / cw_r, exp_x);
            assert!((cy_r / cw_r - exp_y).abs() < 1e-4, "row y: {} vs {}", cy_r / cw_r, exp_y);
            let cx_c = c_col[0] * vx + c_col[1] * vy + c_col[2] * z + c_col[3];
            let cy_c = c_col[4] * vx + c_col[5] * vy + c_col[6] * z + c_col[7];
            let cw_c = c_col[12] * vx + c_col[13] * vy + c_col[14] * z + c_col[15];
            assert!((cx_c / cw_c - exp_x).abs() < 1e-4, "col x: {} vs {}", cx_c / cw_c, exp_x);
            assert!((cy_c / cw_c - exp_y).abs() < 1e-4, "col y: {} vs {}", cy_c / cw_c, exp_y);
        }
    }

    #[test]
    fn rr_registry_allows_identical_stereo_eyes_and_rejects_disagreeing_fallback() {
        let mut reg = RrFeatureRegistry::default();
        let eye_cfg = RrFeatureConfig {
            output_w: 3064,
            output_h: 3080,
            flags: 11,
            quality: 0,
            denoise_mode: 1,
            roughness_mode: 1,
            use_hw_depth: 1,
            presets: [0, 0, 0, 4, 0, 0],
        };
        // EngineStereo creates Eye 0 and Eye 1 under the same pose.view == 1 with identical config.
        reg.remember(0x1000, 0x2000, 1, eye_cfg);
        reg.remember(0x1001, 0x2001, 1, eye_cfg);

        // Handle/param substitution (new handle & param bag, same view == 1) must still resolve cleanly.
        let mut query = RrFeatureConfig { output_w: 3064, output_h: 3080, flags: 11, quality: 0, ..Default::default() };
        assert!(reg.find(0x9999, 0x8888, 1, &mut query));
        assert_eq!(query, eye_cfg);

        // Fallback (view == 0) with identical stereo configs also resolves cleanly.
        let mut query0 = RrFeatureConfig { output_w: 3064, output_h: 3080, flags: 11, quality: 0, ..Default::default() };
        assert!(reg.find(0x9999, 0x8888, 0, &mut query0));
        assert_eq!(query0, eye_cfg);

        // Adding a disagreeing preset under the same matching key makes rank-0/1 fallback ambiguous,
        // while exact handle match (rank 3) still succeeds deterministically.
        let mut alt = eye_cfg;
        alt.presets[3] = 5;
        reg.remember(0x1002, 0x2002, 1, alt);
        let mut amb = RrFeatureConfig { output_w: 3064, output_h: 3080, flags: 11, quality: 0, ..Default::default() };
        assert!(!reg.find(0x9999, 0x8888, 1, &mut amb));
        let mut exact = RrFeatureConfig { output_w: 3064, output_h: 3080, flags: 11, quality: 0, ..Default::default() };
        assert!(reg.find(0x1002, 0x8888, 1, &mut exact));
        assert_eq!(exact.presets[3], 5);
    }
}
