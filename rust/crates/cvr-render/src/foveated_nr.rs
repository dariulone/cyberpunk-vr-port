//! Foveated Neural Rendering (DLSS 5 NR) geometry, working-scale sizing, gaze motion shift,
//! debounce, and `vrport.ini` persistence.
//!
//! Combines:
//! - Spatial foveated cropping (eye-tracked or lens-axis centered via `foveated::center_region` with
//!   constant clamped output dimensions so a moving crop never churns NR contexts).
//! - Vodka-style working resolution scaling (`100% / 75% / 50% / 25%`, even-aligned, min 64 px)
//!   paired with hue-preserving `1 / sqrt(m^2 + 1)` encode and linear ratio resolve decode so running
//!   the neural model at 75% or 50% preserves 100% of Cyberpunk's native DLSS sharpness and HDR neon hues.
//! - Smooth 4-edge interior feathering and motion-vector shift (or 60% large-saccade reset) for
//!   artifact-free gaze tracking.
use core::ffi::{c_char, c_void};
use core::fmt::Write as _;
use std::sync::Mutex;

use cvr_crt::{cpp_clamp, ptr, scan};

/// Where an eye, or a foveated crop of it, sits inside a resource (in pixels of that resource).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct EyeArea {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// Interior edge bits for `NrCrop::interior` (the decode fades in ONLY along edges inside the eye).
pub const EDGE_LEFT: u32 = 1;
pub const EDGE_RIGHT: u32 = 2;
pub const EDGE_TOP: u32 = 4;
pub const EDGE_BOTTOM: u32 = 8;

/// Codec modes (`xr_foveated_nr_codec`).
pub const CODEC_RATIO_RESOLVE: i32 = 0;
pub const CODEC_LEGACY_REINHARD: i32 = 1;

/// Proxy / model texture format preference (`xr_foveated_nr_proxy_fmt`).
pub const PROXY_FMT_RGBA8: i32 = 0;
pub const PROXY_FMT_RGBA16F: i32 = 1;

/// Working resolution scale presets (`xr_foveated_nr_scale`): 0 = 100%, 1 = 75%, 2 = 50%, 3 = 25%.
pub const MAX_SCALE_MODE: i32 = 3;
pub const WORK_SCALES: [f32; 4] = [1.0, 0.75, 0.50, 0.25];

/// Persisted settings for Foveated Neural Rendering (`vrport.ini` keys `xr_foveated_nr*`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// 1 = run DLSS 5 NR on a foveated crop of each eye; 0 = run on the whole eye.
    pub enabled: i32,
    /// Foveated region width in percent of eye output width (`20..=100`).
    pub width_percent: f32,
    /// Foveated region height in percent of eye output height (`20..=100`).
    pub height_percent: f32,
    /// Smoothstep edge feather ramp in percent of half region span (`0..=100`).
    pub feather_percent: f32,
    /// Working scale inside the NR crop: 0 = 100%, 1 = 75% (default), 2 = 50%, 3 = 25%.
    pub scale_mode: i32,
    /// 1 = follow eye gaze when available (falls back to lens axis); 0 = fixed on lens axis.
    pub gaze: i32,
    /// 1 = fixation-hold deadzone easing for gaze-tracked NR crop.
    pub gaze_smooth: i32,
    /// Fixation smoothing strength (`0..=100`).
    pub gaze_smoothing: f32,
    /// 0 = Vodka hue-preserving Ratio Resolve (default), 1 = Legacy Reinhard.
    pub codec_mode: i32,
    /// 0 = RGBA8_UNORM (half VRAM & bandwidth, auto-fallback RGBA16F), 1 = RGBA16F.
    pub proxy_format: i32,
    /// 1 = draw a crisp 2 px debug border on interior crop edges.
    pub show_boundary: i32,
}

pub const DEFAULTS: Settings = Settings {
    enabled: 1,
    width_percent: 50.0,
    height_percent: 50.0,
    feather_percent: 20.0,
    scale_mode: 1, // 75% working scale — Vodka sweet spot (~7.1x fewer pixels on 50x50% crop!)
    gaze: 1,
    gaze_smooth: 1,
    gaze_smoothing: 50.0,
    codec_mode: CODEC_RATIO_RESOLVE,
    proxy_format: PROXY_FMT_RGBA8,
    show_boundary: 0,
};

impl Default for Settings {
    fn default() -> Self {
        DEFAULTS
    }
}

pub fn normalize(mut s: Settings) -> Settings {
    s.enabled = i32::from(s.enabled != 0);
    s.width_percent = if s.width_percent.is_finite() {
        cpp_clamp(s.width_percent, 20.0, 100.0)
    } else {
        DEFAULTS.width_percent
    };
    s.height_percent = if s.height_percent.is_finite() {
        cpp_clamp(s.height_percent, 20.0, 100.0)
    } else {
        DEFAULTS.height_percent
    };
    s.feather_percent = if s.feather_percent.is_finite() {
        cpp_clamp(s.feather_percent, 0.0, 100.0)
    } else {
        DEFAULTS.feather_percent
    };
    s.scale_mode = s.scale_mode.clamp(0, MAX_SCALE_MODE);
    s.gaze = i32::from(s.gaze != 0);
    s.gaze_smooth = i32::from(s.gaze_smooth != 0);
    s.gaze_smoothing = if s.gaze_smoothing.is_finite() {
        cpp_clamp(s.gaze_smoothing, 0.0, 100.0)
    } else {
        DEFAULTS.gaze_smoothing
    };
    s.codec_mode = s.codec_mode.clamp(CODEC_RATIO_RESOLVE, CODEC_LEGACY_REINHARD);
    s.proxy_format = s.proxy_format.clamp(PROXY_FMT_RGBA8, PROXY_FMT_RGBA16F);
    s.show_boundary = i32::from(s.show_boundary != 0);
    s
}

#[inline]
pub fn scale_factor(scale_mode: i32) -> f32 {
    WORK_SCALES[scale_mode.clamp(0, MAX_SCALE_MODE) as usize]
}

/// Even-aligned working resolution inside `crop` (`>= 64 px` when `crop >= 64`, never exceeds `crop`).
pub fn work_size(crop: [u32; 2], scale_mode: i32) -> [u32; 2] {
    let f = scale_factor(scale_mode);
    let dim = |full: u32| -> u32 {
        if full <= 64 {
            return full.max(1);
        }
        if f >= 0.999 {
            return full;
        }
        let scaled = ((f64::from(full) * f64::from(f)).round() as u32) & !1;
        scaled.clamp(64, full)
    };
    [dim(crop[0]), dim(crop[1])]
}

/// The foveated NR region of one eye across output, depth, and motion textures.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct NrCrop {
    pub output: EyeArea,
    pub depth: EyeArea,
    pub motion: EyeArea,
    /// `EDGE_*` mask of edges strictly inside the eye (eligible for feathering).
    pub interior: u32,
}

/// Computes the foveated NR crop of `size_percent` (`width`, `height`, 20..=100%) centered on `axis`
/// (normalized eye image fractions), or `None` for the whole eye.
pub fn nr_crop(
    output: EyeArea,
    depth: EyeArea,
    motion: EyeArea,
    size_percent: [f32; 2],
    axis: [f32; 2],
) -> Option<NrCrop> {
    if size_percent[0] >= 100.0 && size_percent[1] >= 100.0 {
        return None;
    }
    if output.width == 0
        || output.height == 0
        || depth.width == 0
        || depth.height == 0
        || motion.width == 0
        || motion.height == 0
    {
        return None;
    }
    let settings = crate::foveated::Settings {
        mode: 1,
        width_percent: size_percent[0],
        height_percent: size_percent[1],
        ..Default::default()
    };
    let r = crate::foveated::center_region(settings, depth.width, depth.height, output.width, output.height, axis);
    if r.width == 0 || r.height == 0 || r.input_w == 0 || r.input_h == 0 {
        return None;
    }
    // Keep constant output dimensions regardless of gaze edge proximity so moving the crop never
    // allocates a new NR context.
    let fixed = |input: u32, out_full: u32, in_full: u32| {
        ((f64::from(input) * f64::from(out_full) / f64::from(in_full)).round() as u32).clamp(1, out_full)
    };
    let (width, height) = (
        fixed(r.input_w, output.width, depth.width),
        fixed(r.input_h, output.height, depth.height),
    );
    let (x, y) = (r.x.min(output.width - width), r.y.min(output.height - height));
    let to_motion = |v: u32, full_motion: u32, full_depth: u32| {
        ((u64::from(v) * u64::from(full_motion) + u64::from(full_depth) / 2) / u64::from(full_depth)) as u32
    };
    let mx = to_motion(r.source_x, motion.width, depth.width);
    let my = to_motion(r.source_y, motion.height, depth.height);
    let mw = to_motion(r.input_w, motion.width, depth.width).clamp(1, motion.width - mx.min(motion.width - 1));
    let mh = to_motion(r.input_h, motion.height, depth.height).clamp(1, motion.height - my.min(motion.height - 1));

    let mut interior = 0;
    if x > 0 {
        interior |= EDGE_LEFT;
    }
    if x + width < output.width {
        interior |= EDGE_RIGHT;
    }
    if y > 0 {
        interior |= EDGE_TOP;
    }
    if y + height < output.height {
        interior |= EDGE_BOTTOM;
    }
    Some(NrCrop {
        output: EyeArea { left: output.left + x, top: output.top + y, width, height },
        depth: EyeArea { left: depth.left + r.source_x, top: depth.top + r.source_y, width: r.input_w, height: r.input_h },
        motion: EyeArea { left: motion.left + mx, top: motion.top + my, width: mw, height: mh },
        interior,
    })
}

/// Edge-blend smoothstep ramp in output pixels (horizontal, vertical): `percent` of half the crop span.
pub fn feather_px(crop: EyeArea, percent: f32) -> [f32; 2] {
    let f = if percent.is_finite() { percent.clamp(0.0, 100.0) / 100.0 } else { 0.0 };
    [f * crop.width as f32 * 0.5, f * crop.height as f32 * 0.5]
}

/// True when the crop origin jumped by more than 60% of its width or height in a single frame
/// (large eye saccade -> skip motion shift and issue `DLSSNR.Reset = 1` instead!).
pub fn is_large_saccade(moved: [i32; 2], crop_wh: [u32; 2]) -> bool {
    if crop_wh[0] == 0 || crop_wh[1] == 0 {
        return false;
    }
    (moved[0].unsigned_abs() as f32) > crop_wh[0] as f32 * 0.60
        || (moved[1].unsigned_abs() as f32) > crop_wh[1] as f32 * 0.60
}

/// Computes the additive offset to add to cropped motion vectors (in the game's MV units) when the
/// foveated region moved by `moved` output pixels on the eye since the previous frame.
pub fn motion_shift(moved: [i32; 2], per_output: [f32; 2], scale: [f32; 2]) -> Option<[f32; 2]> {
    let usable = |s: f32| s.is_finite() && s.abs() > 1e-6;
    if moved == [0, 0]
        || !usable(scale[0])
        || !usable(scale[1])
        || !per_output.iter().all(|p| p.is_finite() && *p > 0.0)
    {
        return None;
    }
    Some([moved[0] as f32 * per_output[0] / scale[0], moved[1] as f32 * per_output[1] / scale[1]])
}

/// Debounce time before a dragged width/height slider triggers an NR context rebuild.
pub const SETTLE_MS: u64 = 1000;

/// Debounces `(width_pct, height_pct, scale_mode)` changes so dragging UI sliders does not churn NR contexts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settle {
    applied: Option<(f32, f32, i32)>,
    pending: (f32, f32, i32),
    since: u64,
}

impl Settle {
    pub const NEW: Settle = Settle { applied: None, pending: (0.0, 0.0, 0), since: 0 };

    pub fn update(&mut self, want: (f32, f32, i32), now_ms: u64, immediate: bool) -> (f32, f32, i32) {
        if immediate || self.applied.is_none() {
            self.applied = Some(want);
            self.pending = want;
            self.since = now_ms;
            return want;
        }
        let applied = self.applied.unwrap();
        if want != self.pending {
            self.pending = want;
            self.since = now_ms;
        }
        if applied != self.pending && now_ms.saturating_sub(self.since) >= SETTLE_MS {
            self.applied = Some(self.pending);
        }
        self.applied.unwrap_or(want)
    }
}

// ---- Live settings store & vrport.ini persistence (subsystem 2 / FOVEATED) -----------------------------------------

struct Store {
    settings: Settings,
    pending: Option<Settings>,
    immediate_gen: u64,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    settings: DEFAULTS,
    pending: None,
    immediate_gen: 0,
});

pub fn get_settings() -> Settings {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).settings
}

pub fn set_settings(s: Settings) {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    g.settings = normalize(s);
}

/// Apply immediately (bypasses 1 s UI drag debounce; used on INI load and `dev_cmd nr`).
pub fn set_settings_immediate(s: Settings) {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    g.settings = normalize(s);
    g.immediate_gen = g.immediate_gen.wrapping_add(1);
}

pub fn immediate_generation() -> u64 {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).immediate_gen
}

pub fn clear_pending() {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).pending = None;
}

pub fn apply_pending() {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = g.pending.take() {
        g.settings = normalize(p);
        g.immediate_gen = g.immediate_gen.wrapping_add(1);
    }
}

/// Parse one `vrport.ini` line for `xr_foveated_nr*` keys.
///
/// # Safety
/// `line` is a valid NUL-terminated C string.
pub unsafe fn parse_setting(line: *const c_char) -> bool {
    let (mut iv, mut fv) = (0i32, 0f32);
    let apply = |f: fn(&mut Settings, i32, f32), i: i32, fl: f32| {
        let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
        let cur = g.settings;
        let dst = g.pending.get_or_insert(cur);
        f(dst, i, fl);
        true
    };
    unsafe {
        if scan(line, c"xr_foveated_nr = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.enabled = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_width = %f", &[ptr(&mut fv)]) == 1 {
            return apply(|s, _, fl| s.width_percent = fl, 0, fv);
        }
        if scan(line, c"xr_foveated_nr_height = %f", &[ptr(&mut fv)]) == 1 {
            return apply(|s, _, fl| s.height_percent = fl, 0, fv);
        }
        if scan(line, c"xr_foveated_nr_feather = %f", &[ptr(&mut fv)]) == 1 {
            return apply(|s, _, fl| s.feather_percent = fl, 0, fv);
        }
        if scan(line, c"xr_foveated_nr_scale = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.scale_mode = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_gaze = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.gaze = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_gaze_smooth = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.gaze_smooth = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_gaze_smoothing = %f", &[ptr(&mut fv)]) == 1 {
            return apply(|s, _, fl| s.gaze_smoothing = fl, 0, fv);
        }
        if scan(line, c"xr_foveated_nr_codec = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.codec_mode = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_proxy_fmt = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.proxy_format = i, iv, 0.0);
        }
        if scan(line, c"xr_foveated_nr_boundary = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.show_boundary = i, iv, 0.0);
        }
    }
    false
}

pub fn format_settings(s: Settings) -> String {
    let s = normalize(s);
    let mut out = String::with_capacity(256);
    let _ = writeln!(out, "xr_foveated_nr={}", s.enabled);
    let _ = writeln!(out, "xr_foveated_nr_width={:.1}", s.width_percent);
    let _ = writeln!(out, "xr_foveated_nr_height={:.1}", s.height_percent);
    let _ = writeln!(out, "xr_foveated_nr_feather={:.1}", s.feather_percent);
    let _ = writeln!(out, "xr_foveated_nr_scale={}", s.scale_mode);
    let _ = writeln!(out, "xr_foveated_nr_gaze={}", s.gaze);
    let _ = writeln!(out, "xr_foveated_nr_gaze_smooth={}", s.gaze_smooth);
    let _ = writeln!(out, "xr_foveated_nr_gaze_smoothing={:.1}", s.gaze_smoothing);
    let _ = writeln!(out, "xr_foveated_nr_codec={}", s.codec_mode);
    let _ = writeln!(out, "xr_foveated_nr_proxy_fmt={}", s.proxy_format);
    let _ = writeln!(out, "xr_foveated_nr_boundary={}", s.show_boundary);
    out
}

/// Write `xr_foveated_nr*` keys to an open C `FILE*`.
///
/// # Safety
/// `file` is a valid C runtime `FILE*`.
pub unsafe fn write_settings(file: *mut c_void, s: Settings) {
    let cstr = std::ffi::CString::new(format_settings(s)).unwrap_or_default();
    // SAFETY: valid NUL-terminated string and open FILE*.
    unsafe { cvr_crt::fputs_to(file, &cstr) };
}

/// Write current `xr_foveated_nr*` keys to an open C `FILE*`.
///
/// # Safety
/// `file` is a valid C runtime `FILE*`.
pub unsafe fn write_current_settings(file: *mut c_void) {
    // SAFETY: valid open FILE*.
    unsafe { write_settings(file, get_settings()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn area(left: u32, top: u32, width: u32, height: u32) -> EyeArea {
        EyeArea { left, top, width, height }
    }

    #[test]
    fn whole_eye_returns_none() {
        let (o, d) = (area(0, 0, 2648, 2864), area(0, 0, 1765, 1909));
        assert_eq!(nr_crop(o, d, d, [100.0, 100.0], [0.5, 0.5]), None);
        assert_eq!(nr_crop(area(0, 0, 0, 0), d, d, [50.0, 50.0], [0.5, 0.5]), None);
    }

    #[test]
    fn moving_crop_keeps_constant_dimensions_across_all_axes() {
        let (o, d) = (area(2648, 0, 2648, 2864), area(1765, 0, 1765, 1909));
        let center = nr_crop(o, d, d, [50.0, 50.0], [0.5, 0.5]).unwrap();
        for i in 0..=50 {
            let t = i as f32 / 50.0;
            for axis in [[t, 0.5], [0.5, t], [t, t], [1.0 - t, t]] {
                let c = nr_crop(o, d, d, [50.0, 50.0], axis).unwrap();
                assert_eq!((c.output.width, c.output.height), (center.output.width, center.output.height));
                assert_eq!((c.depth.width, c.depth.height), (center.depth.width, center.depth.height));
                assert!(c.output.left >= o.left && c.output.left + c.output.width <= o.left + o.width);
                assert!(c.output.top + c.output.height <= o.height);
            }
        }
    }

    #[test]
    fn work_size_is_even_aligned_and_clamped() {
        assert_eq!(work_size([1324, 1432], 0), [1324, 1432]);
        assert_eq!(work_size([1324, 1432], 1), [992, 1074]); // 75%, even
        assert_eq!(work_size([1324, 1432], 2), [662, 716]);  // 50%, even
        assert_eq!(work_size([1324, 1432], 3), [330, 358]);  // 25%, even
        assert_eq!(work_size([100, 100], 3), [64, 64]);      // min 64
        assert_eq!(work_size([40, 40], 2), [40, 40]);        // small crop untouched
    }

    #[test]
    fn large_saccade_threshold_and_motion_shift() {
        assert!(!is_large_saccade([100, -50], [1000, 1000]));
        assert!(is_large_saccade([601, 0], [1000, 1000]));
        assert!(is_large_saccade([0, -610], [1000, 1000]));
        assert_eq!(motion_shift([0, 0], [1.0; 2], [2.0, 2.0]), None);
        assert_eq!(motion_shift([12, -6], [0.5; 2], [2.0, -4.0]), Some([3.0, 0.75]));
    }

    #[test]
    fn settle_debounces_drags_and_respects_immediate() {
        let mut s = Settle::NEW;
        assert_eq!(s.update((50.0, 50.0, 1), 100, false), (50.0, 50.0, 1));
        assert_eq!(s.update((60.0, 50.0, 1), 500, false), (50.0, 50.0, 1));
        assert_eq!(s.update((60.0, 50.0, 1), 1499, false), (50.0, 50.0, 1));
        assert_eq!(s.update((60.0, 50.0, 1), 1500, false), (60.0, 50.0, 1));
        assert_eq!(s.update((40.0, 40.0, 2), 1510, true), (40.0, 40.0, 2));
    }
}
