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

/// Eye cadence modes (`xr_foveated_nr_alt_eyes`): 0 = Both eyes, 1 = Alternating (Hybrid Cross-Eye), 2 = Alternating (Skip/Debug), 3 = Alternating (Temporal, debug/INI).
pub const ALT_EYES_OFF: i32 = 0;
pub const ALT_EYES_REPROJECT: i32 = 1;
pub const ALT_EYES_SKIP: i32 = 2;
pub const ALT_EYES_TEMPORAL: i32 = 3;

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
    /// Eye cadence: 0 = Both eyes, 1 = Alternating (Hybrid Cross-Eye), 2 = Alternating (Skip/Debug), 3 = Alternating (Temporal, debug/INI).
    pub alt_eyes: i32,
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
    alt_eyes: ALT_EYES_OFF,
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
    s.alt_eyes = s.alt_eyes.clamp(ALT_EYES_OFF, ALT_EYES_TEMPORAL);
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

fn sync_alt_eyes_global(mode: i32) {
    let clamped = mode.clamp(ALT_EYES_OFF, ALT_EYES_TEMPORAL);
    #[cfg(feature = "rust-build")]
    {
        // SAFETY: plain exported i32 global alive for process lifetime.
        unsafe { core::ptr::write_volatile(&raw mut crate::neural_render::CyberpunkVR_NrAlternateEyes, clamped) };
    }
    #[cfg(not(feature = "rust-build"))]
    {
        let _ = clamped;
    }
}

pub fn set_settings(s: Settings) {
    let norm = normalize(s);
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    g.settings = norm;
    sync_alt_eyes_global(norm.alt_eyes);
}

/// Apply immediately (bypasses 1 s UI drag debounce; used on INI load and `dev_cmd nr`).
pub fn set_settings_immediate(s: Settings) {
    let norm = normalize(s);
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    g.settings = norm;
    g.immediate_gen = g.immediate_gen.wrapping_add(1);
    sync_alt_eyes_global(norm.alt_eyes);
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
        let norm = normalize(p);
        g.settings = norm;
        g.immediate_gen = g.immediate_gen.wrapping_add(1);
        sync_alt_eyes_global(norm.alt_eyes);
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
        if scan(line, c"xr_foveated_nr_alt_eyes = %d", &[ptr(&mut iv)]) == 1 {
            return apply(|s, i, _| s.alt_eyes = i, iv, 0.0);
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
    let _ = writeln!(out, "xr_foveated_nr_alt_eyes={}", s.alt_eyes);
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

/// Maps a depth resource DXGI format to an SRV-compatible format (rejecting typed `D*` depth-stencil formats).
pub(crate) fn depth_srv_format(fmt: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> Option<windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    match fmt {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        _ => None,
    }
}

pub(crate) fn depth_linear_params(camera_near: f32, camera_far: f32, depth_inverted: bool) -> Option<(f32, f32)> {
    if !camera_near.is_finite() || camera_near <= 1e-4 {
        return None;
    }
    let inv_n = 1.0 / camera_near;
    let inv_f = if camera_far.is_finite() && camera_far > camera_near * 1.01 {
        1.0 / camera_far
    } else {
        0.0
    };
    let (depth_a, depth_b) = if depth_inverted {
        (inv_n - inv_f, inv_f)
    } else {
        (-(inv_n - inv_f), inv_n)
    };
    (depth_a.is_finite() && depth_b.is_finite()).then_some((depth_a, depth_b))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CrossEyeParams {
    pub depth_a: f32,
    pub depth_b: f32,
    pub cross_ax: f32,
    pub cross_bx: f32,
    pub cross_cx: f32,
    pub cross_ay: f32,
    pub cross_by: f32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cross_eye_params(
    windows: [[f32; 4]; 2],
    eye_sep: f32,
    camera_near: f32,
    camera_far: f32,
    depth_inverted: bool,
    dst_eye: usize,
    dst_output_span: [u32; 2],
    dst_origin: [u32; 2],
    dst_crop: [u32; 2],
    src_output_span: [u32; 2],
    src_origin: [u32; 2],
    src_crop: [u32; 2],
) -> Option<CrossEyeParams> {
    if dst_eye > 1
        || !eye_sep.is_finite()
        || !(0.001..=0.25).contains(&eye_sep)
        || !camera_near.is_finite()
        || camera_near <= 1e-4
        || dst_output_span[0] == 0
        || dst_output_span[1] == 0
        || dst_crop[0] == 0
        || dst_crop[1] == 0
        || src_output_span[0] == 0
        || src_output_span[1] == 0
        || src_crop[0] == 0
        || src_crop[1] == 0
    {
        return None;
    }
    let src_eye = 1 - dst_eye;
    let [l_d, r_d, d_d, u_d] = windows[dst_eye];
    let [l_o, r_o, d_o, u_o] = windows[src_eye];
    let (sx_d, sx_o) = (r_d - l_d, r_o - l_o);
    let (sy_d, sy_o) = (d_d - u_d, d_o - u_o);
    if !(sx_d > 1e-4 && sx_o > 1e-4 && sy_d.abs() > 1e-4 && sy_o.abs() > 1e-4) {
        return None;
    }

    let (depth_a, depth_b) = depth_linear_params(camera_near, camera_far, depth_inverted)?;

    let dx = if dst_eye == 0 { -eye_sep } else { eye_sep };
    let a_u_d = dst_crop[0] as f32 / dst_output_span[0] as f32;
    let b_u_d = dst_origin[0] as f32 / dst_output_span[0] as f32;
    let inv_a_u_o = src_output_span[0] as f32 / src_crop[0] as f32;
    let b_u_o = src_origin[0] as f32 / src_output_span[0] as f32;

    let a_v_d = dst_crop[1] as f32 / dst_output_span[1] as f32;
    let b_v_d = dst_origin[1] as f32 / dst_output_span[1] as f32;
    let inv_a_v_o = src_output_span[1] as f32 / src_crop[1] as f32;
    let b_v_o = src_origin[1] as f32 / src_output_span[1] as f32;

    let cross_ax = (a_u_d * sx_d / sx_o) * inv_a_u_o;
    let cross_bx = ((l_d + b_u_d * sx_d - l_o) / sx_o - b_u_o) * inv_a_u_o;
    let cross_cx = (dx / sx_o) * inv_a_u_o;
    let cross_ay = (a_v_d * sy_d / sy_o) * inv_a_v_o;
    let cross_by = ((u_d + b_v_d * sy_d - u_o) / sy_o - b_v_o) * inv_a_v_o;

    if ![depth_a, depth_b, cross_ax, cross_bx, cross_cx, cross_ay, cross_by].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(CrossEyeParams { depth_a, depth_b, cross_ax, cross_bx, cross_cx, cross_ay, cross_by })
}

/// Returns `Some(temporal_valid)` when this off-eye pass should run reprojection instead of full NGX DLSS 5.
#[allow(clippy::too_many_arguments)]
pub(crate) fn can_reproject_alt_eye(
    alt_mode: i32,
    per_eye: bool,
    is_off_eye: bool,
    reinhard: bool,
    reset_forced: bool,
    evals: u32,
    fresh: bool,
    frame: u32,
    last_eval: u32,
    moved: [i32; 2],
    crop: [u32; 2],
) -> Option<bool> {
    let is_hybrid = alt_mode == ALT_EYES_REPROJECT;
    let is_temporal = alt_mode == ALT_EYES_TEMPORAL;
    if (!is_hybrid && !is_temporal)
        || !per_eye
        || !is_off_eye
        || reinhard
        || reset_forced
        || evals == 0
        || fresh
        || crop[0] == 0
        || crop[1] == 0
    {
        return None;
    }
    let temporal_valid = frame.wrapping_sub(last_eval) == 1
        && (moved[0].unsigned_abs() as f32) <= crop[0] as f32 * 0.35
        && (moved[1].unsigned_abs() as f32) <= crop[1] as f32 * 0.35;
    if is_temporal && !temporal_valid {
        return None;
    }
    Some(temporal_valid)
}

pub(crate) fn reproject_motion_params(
    mv_mode: i32,
    motion_scale: [f32; 2],
    motion_span: [u32; 2],
    output_span: [u32; 2],
    crop: [u32; 2],
    user_scale: [f32; 2],
    moved: [i32; 2],
) -> ([f32; 2], [f32; 2]) {
    let cw = crop[0].max(1) as f32;
    let ch = crop[1].max(1) as f32;
    let out_over_crop = [output_span[0] as f32 / cw, output_span[1] as f32 / ch];
    let mv_to_crop_uv = match mv_mode {
        1 => [
            motion_scale[0] * user_scale[0] * out_over_crop[0],
            motion_scale[1] * user_scale[1] * out_over_crop[1],
        ],
        2 => [
            -motion_scale[0] * user_scale[0] * out_over_crop[0],
            -motion_scale[1] * user_scale[1] * out_over_crop[1],
        ],
        3 => [user_scale[0] * out_over_crop[0], user_scale[1] * out_over_crop[1]],
        _ => [
            user_scale[0] * out_over_crop[0] / motion_span[0].max(1) as f32,
            user_scale[1] * out_over_crop[1] / motion_span[1].max(1) as f32,
        ],
    };
    let origin_delta_uv = [moved[0] as f32 / cw, moved[1] as f32 / ch];
    (mv_to_crop_uv, origin_delta_uv)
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

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn alt_eyes_parses_clamps_and_round_trips() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(normalize(Settings { alt_eyes: -1, ..DEFAULTS }).alt_eyes, ALT_EYES_OFF);
        assert_eq!(normalize(Settings { alt_eyes: 9, ..DEFAULTS }).alt_eyes, ALT_EYES_TEMPORAL);
        let text = format_settings(Settings { alt_eyes: ALT_EYES_REPROJECT, ..DEFAULTS });
        assert!(text.contains("xr_foveated_nr_alt_eyes=1"));
        clear_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_nr_alt_eyes=2".as_ptr()));
        }
        apply_pending();
        assert_eq!(get_settings().alt_eyes, ALT_EYES_SKIP);
        clear_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_nr_alt_eyes=3".as_ptr()));
        }
        apply_pending();
        assert_eq!(get_settings().alt_eyes, ALT_EYES_TEMPORAL);
        set_settings_immediate(DEFAULTS);
        assert_eq!(get_settings().alt_eyes, ALT_EYES_OFF);
    }

    #[test]
    fn can_reproject_alt_eye_guards() {
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 9, [20, -10], [1000, 1000]), Some(true));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 5, false, 0, u32::MAX, [0, 0], [1000, 1000]), Some(true));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 8, [0, 0], [1000, 1000]), Some(false));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 9, [350, 0], [1000, 1000]), Some(true));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 9, [351, 0], [1000, 1000]), Some(false));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 9, [0, 351], [1000, 1000]), Some(false));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 10, [0, 0], [1000, 1000]), Some(false));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, false, 10, 9, [0, 0], [0, 0]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_TEMPORAL, true, true, false, false, 1, false, 10, 9, [20, -10], [1000, 1000]), Some(true));
        assert_eq!(can_reproject_alt_eye(ALT_EYES_TEMPORAL, true, true, false, false, 1, false, 10, 8, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_TEMPORAL, true, true, false, false, 1, false, 10, 9, [351, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_TEMPORAL, true, true, false, false, 1, false, 10, 9, [0, 351], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_OFF, true, true, false, false, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_SKIP, true, true, false, false, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, false, true, false, false, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, false, false, false, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, true, false, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, true, 1, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 0, false, 10, 9, [0, 0], [1000, 1000]), None);
        assert_eq!(can_reproject_alt_eye(ALT_EYES_REPROJECT, true, true, false, false, 1, true, 10, 9, [0, 0], [1000, 1000]), None);
    }

    #[test]
    fn cross_eye_params_geometry_and_signs() {
        let sym = [[-1.0, 1.0, -1.0, 1.0], [-1.0, 1.0, -1.0, 1.0]];
        // Symmetric, full eye, inverted infinite depth (near=0.1).
        let lr = cross_eye_params(sym, 0.064, 0.1, f32::INFINITY, true, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).unwrap();
        // Infinity (d=0 -> inv_z=0): center maps to center.
        let inv_z_inf = lr.depth_a * 0.0 + lr.depth_b;
        assert!((inv_z_inf).abs() < 1e-6);
        let u_inf = lr.cross_ax * 0.5 + lr.cross_bx + lr.cross_cx * inv_z_inf;
        assert!((u_inf - 0.5).abs() < 1e-5);
        // z = 1.0 m (d = 0.1 -> inv_z = 1.0): point straight ahead of Left shifts LEFT in Right (< 0.5).
        let inv_z_1m = lr.depth_a * 0.1 + lr.depth_b;
        assert!((inv_z_1m - 1.0).abs() < 1e-5);
        let u_1m = lr.cross_ax * 0.5 + lr.cross_bx + lr.cross_cx * inv_z_1m;
        assert!((u_1m - (0.5 - 0.032)).abs() < 1e-5);
        // Opposite eye (Right -> Left): point straight ahead of Right shifts RIGHT in Left (> 0.5).
        let rl = cross_eye_params(sym, 0.064, 0.1, f32::INFINITY, true, 1, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).unwrap();
        let u_rl = rl.cross_ax * 0.5 + rl.cross_bx + rl.cross_cx * inv_z_1m;
        assert!((u_rl - (0.5 + 0.032)).abs() < 1e-5);
        // Finite far plane & non-inverted depth endpoints (near=0.1, far=10.0).
        let fin = cross_eye_params(sym, 0.064, 0.1, 10.0, false, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).unwrap();
        assert!((fin.depth_a * 0.0 + fin.depth_b - 10.0).abs() < 1e-4);
        assert!((fin.depth_a * 1.0 + fin.depth_b - 0.1).abs() < 1e-4);
        // Asymmetric mirrored eye windows (like Steam Frame): straight ahead (tx=0, ty=0) at infinity maps to straight ahead in other eye!
        let asym = [[-1.677, 1.207, -1.720, 1.179], [-1.207, 1.677, -1.720, 1.179]];
        let ax = cross_eye_params(asym, 0.064, 0.1, 1000.0, true, 0, [3064, 3080], [0, 0], [3064, 3080], [3064, 3080], [0, 0], [3064, 3080]).unwrap();
        let u_l_zero = (0.0 - asym[0][0]) / (asym[0][1] - asym[0][0]);
        let u_r_zero = (0.0 - asym[1][0]) / (asym[1][1] - asym[1][0]);
        let u_mapped = ax.cross_ax * u_l_zero + ax.cross_bx;
        assert!((u_mapped - u_r_zero).abs() < 1e-4);
        // Y coordinate invariant for equal vertical windows.
        assert!((ax.cross_ay - 1.0).abs() < 1e-5);
        assert!(ax.cross_by.abs() < 1e-5);
        // Unequal/non-zero foveated crops + asymmetric vertical eye windows + z = 1.0 m.
        let asym_v = [[-1.6, 1.2, -1.8, 1.0], [-1.2, 1.6, -1.5, 1.3]];
        let crop_p = cross_eye_params(asym_v, 0.064, 0.1, f32::INFINITY, true, 0, [3000, 3000], [900, 800], [1000, 1200], [3000, 3000], [1000, 900], [900, 1000]).unwrap();
        let (tx_0, ty_0) = (0.0f32, 0.0f32);
        let u_dst_full = (tx_0 - asym_v[0][0]) / (asym_v[0][1] - asym_v[0][0]);
        let v_dst_full = (asym_v[0][3] - ty_0) / (asym_v[0][3] - asym_v[0][2]);
        let u_dst = (u_dst_full * 3000.0 - 900.0) / 1000.0;
        let v_dst = (v_dst_full * 3000.0 - 800.0) / 1200.0;
        let u_src_exp = (((tx_0 - 0.064) - asym_v[1][0]) / (asym_v[1][1] - asym_v[1][0]) * 3000.0 - 1000.0) / 900.0;
        let v_src_exp = ((asym_v[1][3] - ty_0) / (asym_v[1][3] - asym_v[1][2]) * 3000.0 - 900.0) / 1000.0;
        assert!((crop_p.cross_ax * u_dst + crop_p.cross_bx + crop_p.cross_cx * 1.0 - u_src_exp).abs() < 1e-4);
        assert!((crop_p.cross_ay * v_dst + crop_p.cross_by - v_src_exp).abs() < 1e-4);
        // Rejection guards.
        assert!(cross_eye_params(sym, 0.0, 0.1, 100.0, true, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).is_none());
        assert!(cross_eye_params(sym, f32::NAN, 0.1, 100.0, true, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).is_none());
        assert!(cross_eye_params(sym, 0.5, 0.1, 100.0, true, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).is_none());
        assert!(cross_eye_params(sym, 0.064, 0.0, 100.0, true, 0, [1000, 1000], [0, 0], [1000, 1000], [1000, 1000], [0, 0], [1000, 1000]).is_none());
        assert!(cross_eye_params(sym, 0.064, 0.1, 100.0, true, 0, [1000, 1000], [0, 0], [0, 1000], [1000, 1000], [0, 0], [1000, 1000]).is_none());
    }

    #[test]
    fn reproject_motion_params_scales_correctly() {
        let (mv, od) = reproject_motion_params(1, [2.0, -1.0], [1500, 1500], [3000, 3000], [1000, 1200], [1.0, 1.0], [100, -60]);
        assert!((mv[0] - 6.0).abs() < 1e-5);
        assert!((mv[1] - -2.5).abs() < 1e-5);
        assert!((od[0] - 0.1).abs() < 1e-5);
        assert!((od[1] - -0.05).abs() < 1e-5);

        let (mv2, _) = reproject_motion_params(2, [2.0, -1.0], [1500, 1500], [3000, 3000], [1000, 1200], [1.0, 1.0], [0, 0]);
        assert!((mv2[0] + 6.0).abs() < 1e-5);
        assert!((mv2[1] - 2.5).abs() < 1e-5);

        // Mode 0 ("As given"): divides by motion_span, then scales by user_scale * (output_span / crop).
        let (mv0, _) = reproject_motion_params(0, [999.0, 999.0], [1500, 1500], [3000, 3000], [1000, 1200], [0.5, 2.0], [0, 0]);
        assert!((mv0[0] - 0.001).abs() < 1e-6);
        assert!((mv0[1] - (5.0 / 1500.0)).abs() < 1e-6);

        // Mode 3 ("Output size"): scales by user_scale * (output_span / crop).
        let (mv3, _) = reproject_motion_params(3, [999.0, -999.0], [1500, 1500], [3000, 3000], [1000, 1200], [2.0, 0.5], [0, 0]);
        assert!((mv3[0] - 6.0).abs() < 1e-5);
        assert!((mv3[1] - 1.25).abs() < 1e-5);
    }

    #[test]
    fn depth_srv_format_rejects_typed_depth_stencil() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32_FLOAT), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        assert_eq!(depth_srv_format(DXGI_FORMAT_R24G8_TYPELESS), Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS));
        assert_eq!(depth_srv_format(DXGI_FORMAT_D32_FLOAT), None);
        assert_eq!(depth_srv_format(DXGI_FORMAT_D32_FLOAT_S8X24_UINT), None);
        assert_eq!(depth_srv_format(DXGI_FORMAT_D24_UNORM_S8_UINT), None);
        assert_eq!(depth_srv_format(DXGI_FORMAT_UNKNOWN), None);
    }

    #[test]
    fn depth_linear_params_endpoints() {
        assert_eq!(depth_linear_params(0.0, 100.0, true), None);
        assert_eq!(depth_linear_params(f32::NAN, 100.0, true), None);
        let (a, b) = depth_linear_params(0.1, f32::INFINITY, true).unwrap();
        assert!((a * 0.0 + b).abs() < 1e-6);
        assert!((a * 1.0 + b - 10.0).abs() < 1e-5);
        let (af, bf) = depth_linear_params(0.1, 10.0, false).unwrap();
        assert!((af * 0.0 + bf - 10.0).abs() < 1e-5);
        assert!((af * 1.0 + bf - 0.1).abs() < 1e-5);
    }

    #[test]
    fn compile_nr_reproject_shader() {
        let blob = crate::fsr3_shaders::compile_cs(crate::fsr3_shaders::NR_REPROJECT, "Reproject", "nr");
        assert!(blob.is_some(), "NR_REPROJECT must compile cleanly under FXC cs_5_0");
    }

    #[test]
    fn compile_nr_depth_copy_shader() {
        let blob = crate::fsr3_shaders::compile_cs(crate::fsr3_shaders::NR_DEPTH_COPY, "DepthCopy", "nr");
        assert!(blob.is_some(), "NR_DEPTH_COPY must compile cleanly under FXC cs_5_0");
    }
}
