//! `vrport.ini` settings for eye-tracked foveated compute & lighting passes:
//!   - `xr_foveated_lighting=0|1|2` (master preset: 0 = Off, 1 = Balanced, 2 = Performance)
//!   - Optional per-pass overrides (preserved on save only when explicitly configured):
//!       `xr_foveated_ao=0..3`            -> `CyberpunkVR_FoveatedAoMode`
//!       `xr_foveated_ssr=0..3`           -> `CyberpunkVR_FoveatedSsrMode`
//!       `xr_foveated_lights_vrs=0..2`    -> `CyberpunkVR_RateFoveationLights` (active when engine VRS is on, i.e. `xr_vrs > 0` or `xr_hidden_area > 0`)
//!       `xr_foveated_light_buffers=0..3` -> `CyberpunkVR_FoveatedLightBuffersMode`
//!       `xr_foveated_fog=0..2`           -> `CyberpunkVR_FoveatedFogMode` (VolumetricFog scattering cb6[32])
//!       `xr_foveated_rt_filter=0..2`     -> `CyberpunkVR_FoveatedRtFilterMode` (NRD ReLAX denoiser passes in `RayTracingFilterOutput`)
//!       `xr_foveated_rt_trace=0..2`      -> `CyberpunkVR_FoveatedRtTraceMode` (RT/PT/RTXDI DXR RayGens, RTXDI Spatial CS, and `FilterRayTracedLocalShadow` via `gCommonConstants[207]`)
//!       `xr_foveated_rt_tighten=0|1`     -> `CyberpunkVR_FoveatedRtTighten` (1 = follow unified foveated region, 0 = fixed `[0.22, 0.36]`)
//!       `xr_shadow_checker=<u32>`        -> `CyberpunkVR_ShadowCheckerRadius` (foveated RT local-shadow ray checker; 0 = off)
use core::ffi::{c_char, c_void};
use core::sync::atomic::Ordering;
use std::sync::Mutex;

use core::fmt::Write as _;
use cvr_crt::{ptr, scan};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// 0 = Off, 1 = Balanced, 2 = Performance.
    pub preset: i32,
    pub ao_override: Option<i32>,
    pub ssr_override: Option<i32>,
    pub lights_vrs_override: Option<i32>,
    pub light_buffers_override: Option<i32>,
    pub fog_override: Option<i32>,
    pub rt_filter_override: Option<i32>,
    pub rt_trace_override: Option<i32>,
    pub rt_tighten_override: Option<i32>,
    pub shadow_checker_override: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    pub ao_mode: u32,
    pub ssr_mode: u32,
    pub lights_vrs_mode: u32,
    pub light_buffers_mode: u32,
    pub fog_mode: u32,
    pub rt_filter_mode: u32,
    pub rt_trace_mode: u32,
    pub rt_tighten: u32,
    pub shadow_checker: u32,
}

impl Resolved {
    /// True when at least one foveated lighting or RT pass mode is enabled (ignores coupling flags like `rt_tighten`).
    pub fn any_active(self) -> bool {
        self.ao_mode != 0
            || self.ssr_mode != 0
            || self.lights_vrs_mode != 0
            || self.light_buffers_mode != 0
            || self.fog_mode != 0
            || self.rt_filter_mode != 0
            || self.rt_trace_mode != 0
            || self.shadow_checker != 0
    }
}

pub fn normalize(s: Settings) -> Settings {
    Settings {
        preset: s.preset.clamp(0, 2),
        ao_override: s.ao_override.map(|v| v.clamp(0, 3)),
        ssr_override: s.ssr_override.map(|v| v.clamp(0, 3)),
        lights_vrs_override: s.lights_vrs_override.map(|v| v.clamp(0, 2)),
        light_buffers_override: s.light_buffers_override.map(|v| v.clamp(0, 3)),
        fog_override: s.fog_override.map(|v| v.clamp(0, 2)),
        rt_filter_override: s.rt_filter_override.map(|v| v.clamp(0, 2)),
        rt_trace_override: s.rt_trace_override.map(|v| v.clamp(0, 2)),
        rt_tighten_override: s.rt_tighten_override.map(|v| v.clamp(0, 1)),
        shadow_checker_override: s.shadow_checker_override.filter(|&v| v != 0),
    }
}

/// Resolves preset defaults and applies any explicit per-pass overrides (order-independent).
pub fn resolve(s: Settings) -> Resolved {
    let s = normalize(s);
    let (base_ao, base_ssr, base_lights_vrs, base_light_buf, base_fog, base_rt_filter, base_rt_trace) = match s.preset {
        // Balanced: AO balanced + sky, SSR conservative, LightsIntegrate 1x1 (off to preserve peripheral neon/bloom), LightBuffers 2x1/2x2, VolFog 2x1 outer, NRD ReLAX Balanced, RT Trace Balanced.
        1 => (2u32, 1u32, 0u32, 2u32, 1u32, 1u32, 1u32),
        // Performance: AO aggressive + sky, SSR balanced, LightsIntegrate 2x2 MIN VRS, LightBuffers 2x2, VolFog 2x1/2x2, NRD ReLAX High, RT Trace High.
        2 => (3u32, 2u32, 1u32, 3u32, 2u32, 2u32, 2u32),
        _ => (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32),
    };
    Resolved {
        ao_mode: s.ao_override.map_or(base_ao, |v| v as u32),
        ssr_mode: s.ssr_override.map_or(base_ssr, |v| v as u32),
        lights_vrs_mode: s.lights_vrs_override.map_or(base_lights_vrs, |v| v as u32),
        light_buffers_mode: s.light_buffers_override.map_or(base_light_buf, |v| v as u32),
        fog_mode: s.fog_override.map_or(base_fog, |v| v as u32),
        rt_filter_mode: s.rt_filter_override.map_or(base_rt_filter, |v| v as u32),
        rt_trace_mode: s.rt_trace_override.map_or(base_rt_trace, |v| v as u32),
        rt_tighten: s.rt_tighten_override.map_or(1, |v| v as u32),
        shadow_checker: s.shadow_checker_override.unwrap_or(0),
    }
}

struct State {
    settings: Settings,
    pending: Option<Settings>,
    applied_once: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    settings: Settings {
        preset: 0,
        ao_override: None,
        ssr_override: None,
        lights_vrs_override: None,
        light_buffers_override: None,
        fog_override: None,
        rt_filter_override: None,
        rt_trace_override: None,
        rt_tighten_override: None,
        shadow_checker_override: None,
    },
    pending: None,
    applied_once: false,
});

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn get_settings() -> Settings {
    lock().settings
}

pub fn set_settings(s: Settings) {
    let s = normalize(s);
    let resolved = resolve(s);
    let should_log = {
        let mut g = lock();
        let prev = g.settings;
        let first = !g.applied_once;
        let changed = first || prev != s;
        g.settings = s;
        g.applied_once = true;
        if changed {
            crate::block_rewrites::CyberpunkVR_FoveatedAoMode.store(resolved.ao_mode, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.store(resolved.ssr_mode, Ordering::Relaxed);
            crate::rate_foveation::set_lights_mode(resolved.lights_vrs_mode);
            crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.store(resolved.light_buffers_mode, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_FoveatedFogMode.store(resolved.fog_mode, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_FoveatedRtFilterMode.store(resolved.rt_filter_mode, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_FoveatedRtTraceMode.store(resolved.rt_trace_mode, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_FoveatedRtTighten.store(resolved.rt_tighten, Ordering::Relaxed);
            crate::block_rewrites::CyberpunkVR_ShadowCheckerRadius.store(resolved.shadow_checker, Ordering::Relaxed);
        }
        let active = resolved.any_active();
        changed && (!first || active || s.preset != 0)
    };
    if should_log {
        #[cfg(feature = "rust-build")]
        cvr_host::log!(
            "[foveated-lighting] preset={} -> ao={} ssr={} lights_vrs={} light_buffers={} fog={} rt_filter={} rt_trace={} shadow_checker={}\n",
            s.preset,
            resolved.ao_mode,
            resolved.ssr_mode,
            resolved.lights_vrs_mode,
            resolved.light_buffers_mode,
            resolved.fog_mode,
            resolved.rt_filter_mode,
            resolved.rt_trace_mode,
            resolved.shadow_checker
        );
    }
}

/// Seeds pending settings with defaults before an INI parse pass so removed keys revert cleanly to off.
pub fn seed_pending() {
    lock().pending = Some(Settings::default());
}

/// Clears any unapplied pending settings when a poll aborts early.
pub fn clear_pending() {
    lock().pending = None;
}

/// Parses one `vrport.ini` line into pending foveated-lighting settings.
///
/// # Safety
/// `line` is a valid NUL-terminated C string.
pub unsafe fn parse_setting(line: *const c_char) -> bool {
    if line.is_null() {
        return false;
    }
    let mut g = lock();
    let mut s = g.pending.unwrap_or(g.settings);
    let mut number = 0i32;
    // SAFETY: caller's NUL-terminated C string and local i32 output.
    let hit = unsafe {
        if scan(line, c"xr_foveated_lighting = %d", &[ptr(&mut number)]) == 1 {
            s.preset = number;
            true
        } else if scan(line, c"xr_foveated_ao = %d", &[ptr(&mut number)]) == 1 {
            s.ao_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_ssr = %d", &[ptr(&mut number)]) == 1 {
            s.ssr_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_lights_vrs = %d", &[ptr(&mut number)]) == 1 {
            s.lights_vrs_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_light_buffers = %d", &[ptr(&mut number)]) == 1 {
            s.light_buffers_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_fog = %d", &[ptr(&mut number)]) == 1 {
            s.fog_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_rt_filter = %d", &[ptr(&mut number)]) == 1 {
            s.rt_filter_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_rt_trace = %d", &[ptr(&mut number)]) == 1 {
            s.rt_trace_override = Some(number);
            true
        } else if scan(line, c"xr_foveated_rt_tighten = %d", &[ptr(&mut number)]) == 1 {
            s.rt_tighten_override = Some(number);
            true
        } else if scan(line, c"xr_shadow_checker = %d", &[ptr(&mut number)]) == 1 {
            s.shadow_checker_override = Some(number.max(0) as u32);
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
    let pending = lock().pending.take();
    if let Some(s) = pending {
        set_settings(s);
    }
}

pub fn settings_text(s: Settings) -> std::ffi::CString {
    let s = normalize(s);
    let mut out = String::with_capacity(128);
    let _ = writeln!(out, "xr_foveated_lighting={}", s.preset);
    for (key, val) in [
        ("xr_foveated_ao", s.ao_override),
        ("xr_foveated_ssr", s.ssr_override),
        ("xr_foveated_lights_vrs", s.lights_vrs_override),
        ("xr_foveated_light_buffers", s.light_buffers_override),
        ("xr_foveated_fog", s.fog_override),
        ("xr_foveated_rt_filter", s.rt_filter_override),
        ("xr_foveated_rt_trace", s.rt_trace_override),
        ("xr_foveated_rt_tighten", s.rt_tighten_override),
    ] {
        if let Some(v) = val {
            let _ = writeln!(out, "{key}={v}");
        }
    }
    // Written only when on so an untouched vrport.ini stays unchanged.
    if let Some(checker) = s.shadow_checker_override {
        let _ = writeln!(out, "xr_shadow_checker={checker}");
    }
    std::ffi::CString::new(out).unwrap_or_default()
}

/// # Safety
/// `file` is an open C runtime FILE.
pub unsafe fn write_settings(file: *mut c_void, s: Settings) {
    // SAFETY: caller's open FILE.
    unsafe { cvr_crt::fputs_to(file, &settings_text(s)) };
}

/// # Safety
/// `file` is an open C runtime FILE.
pub unsafe fn write_current_settings(file: *mut c_void) {
    // SAFETY: caller's open FILE.
    unsafe { write_settings(file, get_settings()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn presets_and_overrides_resolve_independently_of_order() {
        let off = resolve(Settings { preset: 0, ..Default::default() });
        assert_eq!(
            off,
            Resolved {
                ao_mode: 0,
                ssr_mode: 0,
                lights_vrs_mode: 0,
                light_buffers_mode: 0,
                fog_mode: 0,
                rt_filter_mode: 0,
                rt_trace_mode: 0,
                rt_tighten: 1,
                shadow_checker: 0,
            }
        );
        // Critical: rt_tighten defaults to 1, so any_active() must still report false when all pass modes are 0.
        assert!(!off.any_active());
        let balanced = resolve(Settings { preset: 1, ..Default::default() });
        assert_eq!(
            balanced,
            Resolved {
                ao_mode: 2,
                ssr_mode: 1,
                lights_vrs_mode: 0,
                light_buffers_mode: 2,
                fog_mode: 1,
                rt_filter_mode: 1,
                rt_trace_mode: 1,
                rt_tighten: 1,
                shadow_checker: 0,
            }
        );
        assert!(balanced.any_active());
        // Explicit xr_foveated_lights_vrs override still enables LightsIntegrate VRS on Balanced (1 or 2) and disables it on Performance.
        assert_eq!(resolve(Settings { preset: 1, lights_vrs_override: Some(1), ..Default::default() }).lights_vrs_mode, 1);
        assert_eq!(resolve(Settings { preset: 1, lights_vrs_override: Some(2), ..Default::default() }).lights_vrs_mode, 2);
        assert_eq!(resolve(Settings { preset: 2, lights_vrs_override: Some(0), ..Default::default() }).lights_vrs_mode, 0);
        // Balanced has lights_vrs=0 by default, so disabling the 6 active passes leaves nothing active.
        assert!(
            !resolve(Settings {
                preset: 1,
                ao_override: Some(0),
                ssr_override: Some(0),
                lights_vrs_override: None,
                light_buffers_override: Some(0),
                fog_override: Some(0),
                rt_filter_override: Some(0),
                rt_trace_override: Some(0),
                rt_tighten_override: None,
                shadow_checker_override: None,
            })
            .any_active()
        );
        assert!(resolve(Settings { preset: 0, lights_vrs_override: Some(1), ..Default::default() }).any_active());
        assert!(resolve(Settings { preset: 0, shadow_checker_override: Some(393516), ..Default::default() }).any_active());
        assert_eq!(
            resolve(Settings { preset: 2, ..Default::default() }),
            Resolved {
                ao_mode: 3,
                ssr_mode: 2,
                lights_vrs_mode: 1,
                light_buffers_mode: 3,
                fog_mode: 2,
                rt_filter_mode: 2,
                rt_trace_mode: 2,
                rt_tighten: 1,
                shadow_checker: 0,
            }
        );
        // Out-of-range values clamp cleanly; explicit overrides win over preset defaults.
        assert_eq!(
            resolve(Settings {
                preset: 99,
                ao_override: Some(1),
                ssr_override: Some(7),
                lights_vrs_override: Some(9),
                light_buffers_override: Some(-5),
                fog_override: Some(5),
                rt_filter_override: Some(9),
                rt_trace_override: Some(1),
                rt_tighten_override: Some(0),
                shadow_checker_override: Some(393516),
            }),
            Resolved {
                ao_mode: 1,
                ssr_mode: 3,
                lights_vrs_mode: 2,
                light_buffers_mode: 0,
                fog_mode: 2,
                rt_filter_mode: 2,
                rt_trace_mode: 1,
                rt_tighten: 0,
                shadow_checker: 393516,
            }
        );
        assert!(resolve(Settings { fog_override: Some(1), ..Default::default() }).any_active());
        assert!(!resolve(Settings { rt_tighten_override: Some(0), ..Default::default() }).any_active());
    }

    #[test]
    fn parse_apply_and_serialize_round_trip() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Duplicate keys (last wins), order-independent overrides vs preset 2.
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_ao = 1".as_ptr()));
            assert!(parse_setting(c"xr_foveated_ao = 2".as_ptr()));
            assert!(parse_setting(c"xr_foveated_ssr=3".as_ptr()));
            assert!(parse_setting(c"xr_foveated_lighting = 2".as_ptr()));
            assert!(parse_setting(c"xr_foveated_lights_vrs=2".as_ptr()));
            assert!(parse_setting(c"xr_foveated_light_buffers=1".as_ptr()));
            assert!(parse_setting(c"xr_foveated_fog=9".as_ptr()));
            assert!(parse_setting(c"xr_foveated_rt_filter=1".as_ptr()));
            assert!(parse_setting(c"xr_foveated_rt_trace=2".as_ptr()));
            assert!(parse_setting(c"xr_foveated_rt_tighten=0".as_ptr()));
            assert!(!parse_setting(c"xr_vrs = 2".as_ptr()));
        }
        apply_pending();
        let cur = get_settings();
        assert_eq!(cur.preset, 2);
        assert_eq!(cur.ao_override, Some(2));
        assert_eq!(cur.ssr_override, Some(3));
        assert_eq!(cur.lights_vrs_override, Some(2));
        assert_eq!(cur.light_buffers_override, Some(1));
        assert_eq!(cur.fog_override, Some(2));
        assert_eq!(cur.rt_filter_override, Some(1));
        assert_eq!(cur.rt_trace_override, Some(2));
        assert_eq!(cur.rt_tighten_override, Some(0));
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed),
            3
        );
        assert_eq!(crate::rate_foveation::lights_mode(), 2);
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtFilterMode.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTraceMode.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTighten.load(Ordering::Relaxed),
            0
        );
        let text = settings_text(cur).into_string().unwrap();
        assert_eq!(
            text,
            "xr_foveated_lighting=2\nxr_foveated_ao=2\nxr_foveated_ssr=3\nxr_foveated_lights_vrs=2\nxr_foveated_light_buffers=1\nxr_foveated_fog=2\nxr_foveated_rt_filter=1\nxr_foveated_rt_trace=2\nxr_foveated_rt_tighten=0\n"
        );

        // Aborted poll (clear_pending) must leave current settings and live atomics (including xr_shadow_checker) untouched.
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_lighting=0".as_ptr()));
            assert!(parse_setting(c"xr_foveated_fog=0".as_ptr()));
            assert!(parse_setting(c"xr_shadow_checker=393516".as_ptr()));
        }
        clear_pending();
        apply_pending();
        assert_eq!(get_settings(), cur);
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_ShadowCheckerRadius.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed),
            3
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed),
            2
        );
        assert_eq!(crate::rate_foveation::lights_mode(), 2);

        // Preset 0 + single explicit override enables only that pass and omits unset overrides on save.
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_lighting=0".as_ptr()));
            assert!(parse_setting(c"xr_foveated_ao=3".as_ptr()));
        }
        apply_pending();
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed),
            3
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(crate::rate_foveation::lights_mode(), 0);
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtFilterMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTraceMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTighten.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            settings_text(get_settings()).into_string().unwrap(),
            "xr_foveated_lighting=0\nxr_foveated_ao=3\n"
        );

        // Unchanged INI re-apply preserves live in-memory overrides (e.g. vr_bench ab).
        crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.store(3, Ordering::Relaxed);
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_lighting=0".as_ptr()));
            assert!(parse_setting(c"xr_foveated_ao=3".as_ptr()));
        }
        apply_pending();
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed),
            3
        );

        // Transitioning Performance (lights_vrs=1) -> Balanced (lights_vrs=0) clears live lights_mode cleanly
        // and omits unset overrides when serialized.
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_lighting=2".as_ptr()));
        }
        apply_pending();
        assert_eq!(crate::rate_foveation::lights_mode(), 1);
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_foveated_lighting=1".as_ptr()));
        }
        apply_pending();
        assert_eq!(crate::rate_foveation::lights_mode(), 0);
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed),
            1
        );
        assert_eq!(settings_text(get_settings()).into_string().unwrap(), "xr_foveated_lighting=1\n");

        // xr_shadow_checker: applies via pending poll, activates rt_trace_foveation_active(), serializes only while non-zero,
        // and reverts to 0 cleanly when removed from vrport.ini.
        seed_pending();
        unsafe {
            assert!(parse_setting(c"xr_shadow_checker = 393516".as_ptr()));
        }
        apply_pending();
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_ShadowCheckerRadius.load(Ordering::Relaxed),
            393516
        );
        assert!(crate::block_rewrites::rt_trace_foveation_active());
        assert_eq!(
            settings_text(get_settings()).into_string().unwrap(),
            "xr_foveated_lighting=0\nxr_shadow_checker=393516\n"
        );

        // Removing keys in a subsequent INI poll reverts cleanly to 0 (off).
        seed_pending();
        apply_pending();
        assert_eq!(get_settings(), Settings::default());
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_ShadowCheckerRadius.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedAoMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedSsrMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(crate::rate_foveation::lights_mode(), 0);
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedLightBuffersMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedFogMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtFilterMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTraceMode.load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            crate::block_rewrites::CyberpunkVR_FoveatedRtTighten.load(Ordering::Relaxed),
            1
        );
        assert_eq!(settings_text(get_settings()).into_string().unwrap(), "xr_foveated_lighting=0\n");
    }
}
