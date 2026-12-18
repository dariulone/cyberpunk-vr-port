//! THE FRAME GENERATION'S SETTINGS, STATISTICS AND PACING (formerly src/Framegen/Framegen.cpp with
//! include/Framegen/History.hpp and FramePolicy.hpp's pacing: PresentationPeriod, CadenceLock, PhaseLockedPacing,
//! CycleClock -- main's 0.2.4; Framegen.cpp keeps the exports and the C++ face).
//!
//! The settings are sanitised as they are set; the statistics (frame rates over a two-second window, the CPU and GPU
//! frame times' history with its percentiles and graph, the hardware's) are kept only while the FPS overlay shows
//! them. The pacing holds the game's producer after its Present: while frame generation runs, two display periods a real
//! frame (three under the opt-in cadence lock while the game cannot make two), its release locked to the display cycle
//! when xrWaitFrame keeps its period; the plain refresh cap (the next Present in the middle of a display cycle)
//! otherwise.
use core::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering,
};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimerEx, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

use crate::hardware_telemetry::{self, HardwareStatistics};

pub const GRAPH_POINTS: usize = 120;

/// cvr::framegen::Settings.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub overlay: bool,
    pub auto_pace: bool,
    /// Switches in the byte before the backend: FSR3's two (main's fsr3OpticalFlow and fsr3Show, both on by default --
    /// FSR3_NO_OPTICAL_FLOW, FSR3_HIDE: set, the bit turns its switch off) and main's cadenceLock (CADENCE_LOCK, off by
    /// default). A zeroed copy has the defaults.
    pub flags: u8,
    pub backend: i32,
    pub quality: i32,
    pub flow_scale: i32,
    pub overlay_corner: i32,
    pub overlay_layout: i32,
    pub overlay_follow: i32,
    pub history_seconds: i32,
    pub overlay_cone: f32,
    pub overlay_scale: f32,
    pub overlay_distance: f32,
    pub overlay_x: f32,
    pub overlay_y: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: false,
            overlay: false,
            auto_pace: true,
            flags: 0,
            backend: 1,
            quality: 2,
            flow_scale: 50,
            overlay_corner: 1,
            overlay_layout: 0,
            overlay_follow: 1,
            history_seconds: 30,
            overlay_cone: 60.0,
            overlay_scale: 1.0,
            overlay_distance: 1.25,
            overlay_x: 0.0,
            overlay_y: 0.0,
        }
    }
}
const _: () = assert!(core::mem::size_of::<Settings>() == 52 && core::mem::offset_of!(Settings, backend) == 4);
/// Settings::fsr3: FSR3 interpolation without FidelityFX's optical flow (the engine's vectors alone).
pub const FSR3_NO_OPTICAL_FLOW: u8 = 1;
/// Settings::fsr3: FSR3 generates, the headset gets only the real frames (what showing them costs; not saved).
pub const FSR3_HIDE: u8 = 2;
/// Settings::flags: real frames three display periods apart while the game cannot make two (CadenceLock,
/// xr_framegen_cadence_lock). Off: always two, the rate the headset's refresh was chosen for; a slow frame is absorbed
/// by the XR side instead.
pub const CADENCE_LOCK: u8 = 4;
/// The frame generators (cvr::framegen::Backend): 0 FidelityFX, 1 NVIDIA OFA + FidelityFX, 2 DLSS-G, 3 ANR FG, 4 FSR3
/// interpolation, 5 FSR3 extrapolation. ANR FG is not in this build: it runs as DLSS-G.
pub fn clamp_backend(backend: i32) -> i32 {
    // 3 is ANR FG (main's 0.2.4)
    backend.clamp(0, 5)
}
impl Settings {
    /// main's fsr3OpticalFlow.
    pub fn fsr3_optical_flow(&self) -> bool {
        self.flags & FSR3_NO_OPTICAL_FLOW == 0
    }
    /// main's fsr3Show.
    pub fn fsr3_show(&self) -> bool {
        self.flags & FSR3_HIDE == 0
    }
    /// main's cadenceLock.
    pub fn cadence_lock(&self) -> bool {
        self.flags & CADENCE_LOCK != 0
    }
    pub fn set_fsr3_optical_flow(&mut self, on: bool) {
        self.flags = if on { self.flags & !FSR3_NO_OPTICAL_FLOW } else { self.flags | FSR3_NO_OPTICAL_FLOW };
    }
    pub fn set_fsr3_show(&mut self, on: bool) {
        self.flags = if on { self.flags & !FSR3_HIDE } else { self.flags | FSR3_HIDE };
    }
    pub fn set_cadence_lock(&mut self, on: bool) {
        self.flags = if on { self.flags | CADENCE_LOCK } else { self.flags & !CADENCE_LOCK };
    }
}

/// cvr::framegen::Statistics.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Statistics {
    pub real_fps: f64,
    pub generated_fps: f64,
    pub output_fps: f64,
    pub repeat_fps: f64,
    pub cpu_ms: f64,
    pub cpu_peak_ms: f64,
    pub gpu_ms: f64,
    pub gpu_peak_ms: f64,
    pub generation_ms: f64,
    pub generation_span_ms: f64,
    pub average_fps: f64,
    pub minimum_fps: f64,
    pub maximum_fps: f64,
    pub low1_fps: f64,
    pub low01_fps: f64,
    pub cpu_average_ms: f64,
    pub gpu_average_ms: f64,
    pub cpu_p99_ms: f64,
    pub cpu_p999_ms: f64,
    pub gpu_p99_ms: f64,
    pub gpu_p999_ms: f64,
    pub elapsed_seconds: f64,
    pub budget_ms: f64,
    pub repeat_percent: f64,
    pub history_samples: u32,
    pub cpu_graph: [f32; GRAPH_POINTS],
    pub gpu_graph: [f32; GRAPH_POINTS],
    pub hardware: HardwareStatistics,
    pub real_frames: u64,
    pub generated_frames: u64,
    pub repeated_frames: u64,
    pub skipped: u64,
    pub vram_bytes: u64,
    pub real_submissions: u64,
    pub input_frames: [u64; 2],
    pub render_width: [u32; 2],
    pub render_height: [u32; 2],
    pub active: bool,
    pub gpu_valid: bool,
    pub inputs_ready: bool,
    pub status: [u8; 160],
}
const _: () = assert!(core::mem::size_of::<Statistics>() == 2232);
impl Default for Statistics {
    fn default() -> Self {
        let mut status = [0u8; 160];
        status[..8].copy_from_slice(b"Disabled");
        Statistics {
            real_fps: 0.0,
            generated_fps: 0.0,
            output_fps: 0.0,
            repeat_fps: 0.0,
            cpu_ms: 0.0,
            cpu_peak_ms: 0.0,
            gpu_ms: 0.0,
            gpu_peak_ms: 0.0,
            generation_ms: 0.0,
            generation_span_ms: 0.0,
            average_fps: 0.0,
            minimum_fps: 0.0,
            maximum_fps: 0.0,
            low1_fps: 0.0,
            low01_fps: 0.0,
            cpu_average_ms: 0.0,
            gpu_average_ms: 0.0,
            cpu_p99_ms: 0.0,
            cpu_p999_ms: 0.0,
            gpu_p99_ms: 0.0,
            gpu_p999_ms: 0.0,
            elapsed_seconds: 0.0,
            budget_ms: 0.0,
            repeat_percent: 0.0,
            history_samples: 0,
            cpu_graph: [0.0; GRAPH_POINTS],
            gpu_graph: [0.0; GRAPH_POINTS],
            hardware: HardwareStatistics::default(),
            real_frames: 0,
            generated_frames: 0,
            repeated_frames: 0,
            skipped: 0,
            vram_bytes: 0,
            real_submissions: 0,
            input_frames: [0; 2],
            render_width: [0; 2],
            render_height: [0; 2],
            active: false,
            gpu_valid: false,
            inputs_ready: false,
            status,
        }
    }
}

/// The C++ half's exports and the AFW launch flag.
#[repr(C)]
pub struct Runtime {
    pub report: *mut u8,
    pub report_size: usize,
    pub report_seq: *const AtomicU32,
    pub fps_cap_counts: *mut u64,
    pub ring_count: *const [AtomicU64; 2],
    pub ring_cpu: *mut f32,
    pub ring_gpu: *mut f32,
    pub runtime_diagnostics: *const i32,
    /// cvr::afw::Launch: frame generation is off for an AFW launch.
    pub afw_launch: extern "C" fn() -> bool,
}
/// The plugin's table, built here (formerly the C++ half's); a test program attaches its own.
#[cfg(feature = "plugin-tables")]
mod plugin {
    use core::sync::atomic::{AtomicU32, AtomicU64};
    unsafe extern "C" {
        static mut CyberpunkVR_FramegenReport: [u8; 2048];
        static CyberpunkVR_FramegenReportSeq: AtomicU32;
        static mut CyberpunkVR_DebugFpsCap: [u64; 2];
        static CyberpunkVR_FrameRingCount: [AtomicU64; 2];
        static mut CyberpunkVR_FrameRingCpu: [f32; 8192];
        static mut CyberpunkVR_FrameRingGpu: [f32; 8192];
        static CyberpunkVR_RuntimeDiagnostics: i32;
        /// cvr::afw::Launch (cvr-render afw.rs).
        safe fn cvr_afw_launch() -> bool;
    }
    // SAFETY: process-lifetime exports and a plain function.
    unsafe impl Sync for super::Runtime {}
    pub(super) static RT: super::Runtime = super::Runtime {
        report: (&raw mut CyberpunkVR_FramegenReport).cast(),
        report_size: 2048,
        report_seq: &raw const CyberpunkVR_FramegenReportSeq,
        fps_cap_counts: (&raw mut CyberpunkVR_DebugFpsCap).cast(),
        ring_count: &raw const CyberpunkVR_FrameRingCount,
        ring_cpu: (&raw mut CyberpunkVR_FrameRingCpu).cast(),
        ring_gpu: (&raw mut CyberpunkVR_FrameRingGpu).cast(),
        runtime_diagnostics: &raw const CyberpunkVR_RuntimeDiagnostics,
        afw_launch: cvr_afw_launch,
    };
}
#[cfg(feature = "plugin-tables")]
static RUNTIME: AtomicPtr<Runtime> = AtomicPtr::new((&raw const plugin::RT).cast_mut());
#[cfg(not(feature = "plugin-tables"))]
static RUNTIME: AtomicPtr<Runtime> = AtomicPtr::new(core::ptr::null_mut());
#[no_mangle]
pub extern "C" fn cvr_framegen_attach(runtime: *mut Runtime) {
    RUNTIME.store(runtime, Ordering::Release);
}
fn runtime() -> Option<&'static Runtime> {
    // SAFETY: attached at the C++ half's static initialisation.
    unsafe { RUNTIME.load(Ordering::Acquire).as_ref() }
}
fn diagnostics() -> bool {
    // SAFETY: an export of the C++ half.
    runtime().is_some_and(|rt| unsafe { core::ptr::read_volatile(rt.runtime_diagnostics) } != 0)
}
fn afw_launch() -> bool {
    runtime().is_some_and(|rt| (rt.afw_launch)())
}

// ---- the clock

/// NowMs: the performance counter in milliseconds.
#[no_mangle]
pub extern "C" fn cvr_framegen_now_ms() -> f64 {
    static SCALE: AtomicU64 = AtomicU64::new(0);
    let mut scale = f64::from_bits(SCALE.load(Ordering::Relaxed));
    if scale == 0.0 {
        let mut f = 0i64;
        // SAFETY: plain Win32 calls.
        unsafe { QueryPerformanceFrequency(&mut f) };
        scale = 1000.0 / f as f64;
        SCALE.store(scale.to_bits(), Ordering::Relaxed);
    }
    let mut v = 0i64;
    // SAFETY: as above.
    unsafe { QueryPerformanceCounter(&mut v) };
    v as f64 * scale
}
fn now_ms() -> f64 {
    cvr_framegen_now_ms()
}

// ---- History.hpp

#[derive(Clone, Copy, Default)]
struct HistorySummary {
    samples: u32,
    average: f64,
    minimum: f64,
    peak: f64,
    p99: f64,
    p999: f64,
    low1: f64,
    low01: f64,
}
#[derive(Clone, Copy, Default)]
struct Sample {
    stamp: f64,
    ms: f64,
}
const HISTORY: usize = 16384;
struct FrameHistory {
    values: Vec<Sample>,
    count: usize,
    head: usize,
}
impl FrameHistory {
    fn new() -> FrameHistory {
        FrameHistory {
            values: vec![Sample::default(); HISTORY],
            count: 0,
            head: 0,
        }
    }
    fn add(&mut self, now: f64, ms: f64) {
        if !ms.is_finite() || ms <= 0.0 {
            return;
        }
        self.values[self.head] = Sample { stamp: now, ms };
        self.head = (self.head + 1) % HISTORY;
        self.count = (self.count + 1).min(HISTORY);
    }
    fn clear(&mut self) {
        self.count = 0;
        self.head = 0;
    }
    fn summarize(&self, now: f64, seconds: f64) -> HistorySummary {
        let mut result = HistorySummary::default();
        let mut samples: Vec<f64> = Vec::with_capacity(self.count);
        let mut sum = 0.0;
        for v in &self.values[..self.count] {
            if v.stamp >= now - seconds * 1000.0 && v.stamp <= now {
                samples.push(v.ms);
                sum += v.ms;
            }
        }
        if samples.is_empty() {
            return result;
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
        result.samples = samples.len() as u32;
        result.average = sum / samples.len() as f64;
        result.minimum = samples[0];
        result.peak = *samples.last().unwrap();
        let n = samples.len();
        let percentile = |p: f64| samples[(n - 1).min(((p * n as f64).ceil() - 1.0) as usize)];
        let slow_mean = |fraction: f64| {
            let k = 1usize.max((fraction * n as f64).ceil() as usize);
            let s: f64 = samples[n - k..].iter().sum();
            1000.0 * k as f64 / s
        };
        if n >= 100 {
            result.p99 = percentile(0.99);
            result.low1 = slow_mean(0.01);
        }
        if n >= 1000 {
            result.p999 = percentile(0.999);
            result.low01 = slow_mean(0.001);
        }
        result
    }
    fn graph(&self, now: f64, seconds: f64) -> [f32; GRAPH_POINTS] {
        let mut graph = [0.0f32; GRAPH_POINTS];
        let start = now - seconds * 1000.0;
        for v in &self.values[..self.count] {
            if v.stamp >= start && v.stamp <= now {
                let index = (GRAPH_POINTS - 1)
                    .min(((v.stamp - start) / (seconds * 1000.0) * GRAPH_POINTS as f64) as usize);
                graph[index] = graph[index].max(v.ms as f32);
            }
        }
        graph
    }
}

// ---- the rate windows

const WINDOW: usize = 512;
struct Window {
    values: [Sample; WINDOW],
    head: usize,
    count: usize,
    started: f64,
}
impl Window {
    const fn new() -> Window {
        Window {
            values: [Sample {
                stamp: 0.0,
                ms: 0.0,
            }; WINDOW],
            head: 0,
            count: 0,
            started: 0.0,
        }
    }
    fn add(&mut self, now: f64, value: f64) {
        if self.count == 0 {
            self.started = now;
        }
        self.values[self.head] = Sample {
            stamp: now,
            ms: value,
        };
        self.head = (self.head + 1) % WINDOW;
        self.count = (self.count + 1).min(WINDOW);
    }
    fn rate(&self, now: f64) -> f64 {
        if self.count < 2 {
            return 0.0;
        }
        let mut used = 0usize;
        let (mut first, mut last) = (now, 0.0f64);
        for v in &self.values[..self.count] {
            first = first.min(v.stamp);
            last = last.max(v.stamp);
            if v.stamp <= now && now - v.stamp <= 2000.0 {
                used += 1;
            }
        }
        let interval = (last - first) / (self.count - 1) as f64;
        let mut window = 2000.0f64.min(now - self.started + interval);
        // Menu rendering can fill the ring in less than two seconds: that shorter measured window.
        if self.count == WINDOW {
            window = window.min(now - first + interval);
        }
        if window > 0.0 {
            used as f64 * 1000.0 / window
        } else {
            0.0
        }
    }
    fn peak(&self, now: f64) -> f64 {
        let mut result = 0.0f64;
        for v in &self.values[..self.count] {
            if now - v.stamp <= 2000.0 {
                result = result.max(v.ms);
            }
        }
        result
    }
}

// ---- the state

struct State {
    settings: Settings,
    stats: Statistics,
    real: Window,
    generated: Window,
    output: Window,
    repeats: Window,
    cpu: Window,
    gpu: Window,
    cpu_history: FrameHistory,
    gpu_history: FrameHistory,
    cached: Statistics,
    next_refresh: f64,
    next_summary: f64,
    started: f64,
    cpu_summary: HistorySummary,
    gpu_summary: HistorySummary,
    last_real: u64,
    last_real_time: f64,
}
impl State {
    fn clear_metrics(&mut self) {
        self.real = Window::new();
        self.generated = Window::new();
        self.output = Window::new();
        self.repeats = Window::new();
        self.cpu = Window::new();
        self.gpu = Window::new();
        self.cpu_history.clear();
        self.gpu_history.clear();
        self.cpu_summary = HistorySummary::default();
        self.gpu_summary = HistorySummary::default();
        self.next_refresh = 0.0;
        self.next_summary = 0.0;
        self.started = 0.0;
        self.last_real = 0;
        self.last_real_time = 0.0;
        let (active, status) = (self.stats.active, self.stats.status);
        self.stats = Statistics::default();
        self.stats.active = active;
        self.stats.status = status;
        self.cached = Statistics::default();
    }
}
static STATE: Mutex<Option<Box<State>>> = Mutex::new(None);
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(|| {
        Box::new(State {
            settings: Settings::default(),
            stats: Statistics::default(),
            real: Window::new(),
            generated: Window::new(),
            output: Window::new(),
            repeats: Window::new(),
            cpu: Window::new(),
            gpu: Window::new(),
            cpu_history: FrameHistory::new(),
            gpu_history: FrameHistory::new(),
            cached: Statistics::default(),
            next_refresh: 0.0,
            next_summary: 0.0,
            started: 0.0,
            cpu_summary: HistorySummary::default(),
            gpu_summary: HistorySummary::default(),
            last_real: 0,
            last_real_time: 0.0,
        })
    });
    f(s)
}
static SETTINGS_WRITE: Mutex<()> = Mutex::new(());
static ENABLED: AtomicBool = AtomicBool::new(false);
static METRICS: AtomicBool = AtomicBool::new(false);
static DEPTH_CAPTURE: AtomicBool = AtomicBool::new(false);
static AUTO_PACE: AtomicBool = AtomicBool::new(true);
static PACING_READY: AtomicBool = AtomicBool::new(false);
static PACING_READY_LAST_MS: AtomicU64 = AtomicU64::new(0);
static DISPLAY_PERIOD: AtomicI64 = AtomicI64::new(0);
/// When xrWaitFrame last returned (NowMs, f64 bits): the phase of the display cycle the frame cap aims at.
static DISPLAY_CYCLE_MS: AtomicU64 = AtomicU64::new(0);
/// When xrWaitFrame returned for the last consumer cycle (Midpoint, or Real under extrapolation): locking Present
/// modulo `interval` (2*period) to this anchor eliminates the 50% wrong-parity (+1 display period) lock.
static CONSUMER_CYCLE_MS: AtomicU64 = AtomicU64::new(0);
/// True while the XR submit path requires GPU-completed captures before xrWaitFrame (e.g. SteamVR finished_capture).
static FINISHED_CAPTURE_MODE: AtomicBool = AtomicBool::new(false);
/// EWMA of capture GPU queue latency (done_ms - capture_ms) in ms, updated by the capture fence watcher.
static CAPTURE_GPU_Q_MS: AtomicU64 = AtomicU64::new(0);
/// EWMA of framegen generation GPU span in ms (used to keep Present early enough on heavy GPU scenes).
static GEN_SPAN_MS: AtomicU64 = AtomicU64::new(0);
/// Last timestamp (ms) the GameThread pacer hook ran; while fresh (<250 ms), Present records lead without sleeping
/// on RenderThread and MaximumFPS avoids competing at 45 Hz.
static GT_PACER_LAST_MS: AtomicU64 = AtomicU64::new(0);
static FPS_CAP: AtomicBool = AtomicBool::new(true);
static PACING_INTERVAL_MS: AtomicU64 = AtomicU64::new(0);
static RESET_PACING: AtomicBool = AtomicBool::new(true);
/// Real frames three display periods apart while the game cannot make two (Settings::cadence_lock).
static CADENCE_LOCK_ON: AtomicBool = AtomicBool::new(false);
/// Whether xrWaitFrame's returns keep the predicted period (CycleClock), so framegen's pacing may lock to them.
static CYCLE_STEADY: AtomicBool = AtomicBool::new(false);
/// Presentation cycles whose newest capture skipped a native frame (missed adjacent frames), counted (main's 0.2.4).
#[no_mangle]
pub static CyberpunkVR_FramegenPairGaps: AtomicU64 = AtomicU64::new(0);
/// 1 while CadenceLock holds real frames three display periods apart.
#[no_mangle]
pub static CyberpunkVR_FramegenThreePeriods: AtomicU32 = AtomicU32::new(0);
/// Framegen's pacing per released frame (runtime diagnostics only), a ring of 8192 rows: the end of the Present, the
/// time waiting for the schedule's lock, the game's smoothed work, the previous and the new target, the display cycle
/// (NaN when not steady), the period, the interval, the hold, the time held, the release, 0. On the game thread
/// columns 0..2 are the time after ReflexSleep, the duration of ReflexSleep and the smoothed wake-to-Present
/// lead. Column 9 is only the additional timer wait. Column 11 is the smoothed unpaced frame time.
#[no_mangle]
pub static mut CyberpunkVR_PaceTrace: [[f64; 12]; 8192] = [[0.0; 12]; 8192];
#[no_mangle]
pub static CyberpunkVR_PaceTraceCount: AtomicU64 = AtomicU64::new(0);
static ACTIVE_BACKEND: AtomicI32 = AtomicI32::new(-1);

fn f64_load(a: &AtomicU64) -> f64 {
    f64::from_bits(a.load(Ordering::Relaxed))
}
fn f64_store(a: &AtomicU64, v: f64) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

// ---- the report (CyberpunkVR_FramegenReport)

fn write_report(text: &str) {
    let Some(rt) = runtime() else { return };
    // SAFETY: the C++ half's export: a buffer of report_size bytes and its seqlock.
    unsafe {
        let seq = &*rt.report_seq;
        seq.fetch_add(1, Ordering::AcqRel);
        let n = text.len().min(rt.report_size - 1);
        core::ptr::copy_nonoverlapping(text.as_ptr(), rt.report, n);
        *rt.report.add(n) = 0;
        seq.fetch_add(1, Ordering::Release);
    }
}
fn report_empty() -> bool {
    // SAFETY: as above.
    runtime().is_none_or(|rt| unsafe { *rt.report } == 0)
}

// ---- the C ABI (include/Framegen/Framegen.hpp)

#[no_mangle]
pub extern "C" fn cvr_framegen_get_settings(out: *mut Settings) {
    let s = with(|s| s.settings);
    // SAFETY: the caller's out pointer.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = s;
    }
}
#[no_mangle]
pub extern "C" fn cvr_framegen_active_backend() -> i32 {
    let v = ACTIVE_BACKEND.load(Ordering::Relaxed);
    if v < 0 {
        with(|s| s.settings.backend)
    } else {
        v
    }
}
#[no_mangle]
pub extern "C" fn cvr_framegen_publish_active_backend(value: i32) {
    ACTIVE_BACKEND.store(value, Ordering::Relaxed);
}
/// Enabled: off for an AFW launch (its pairs are one drawn eye and one warped).
#[no_mangle]
pub extern "C" fn cvr_framegen_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed) && !afw_launch()
}
#[no_mangle]
pub extern "C" fn cvr_framegen_depth_capture_enabled() -> bool {
    DEPTH_CAPTURE.load(Ordering::Relaxed)
}
#[no_mangle]
pub extern "C" fn cvr_framegen_capture_inputs_enabled() -> bool {
    cvr_framegen_enabled() || cvr_framegen_depth_capture_enabled() || afw_launch()
}
#[no_mangle]
pub extern "C" fn cvr_framegen_motion_wanted() -> bool {
    cvr_framegen_enabled() || afw_launch()
}
#[no_mangle]
pub extern "C" fn cvr_framegen_set_depth_capture_enabled(value: bool) {
    DEPTH_CAPTURE.store(value, Ordering::Relaxed);
}
#[no_mangle]
pub extern "C" fn cvr_framegen_metrics_enabled() -> bool {
    METRICS.load(Ordering::Relaxed)
}
/// True whenever generator GPU timestamps should be recorded: either the FPS overlay is on,
/// or auto-pacing needs live `GEN_SPAN_MS` (`!finished_capture` runtimes like VDXR/Simulator)
/// so pacing behavior never depends on whether the FPS overlay is visible.
#[no_mangle]
pub extern "C" fn cvr_framegen_pacing_timing_needed() -> bool {
    METRICS.load(Ordering::Relaxed)
        || (ENABLED.load(Ordering::Relaxed)
            && AUTO_PACE.load(Ordering::Relaxed)
            && !FINISHED_CAPTURE_MODE.load(Ordering::Relaxed))
}
unsafe extern "C" fn metrics_enabled() -> bool {
    cvr_framegen_metrics_enabled()
}

/// The optical flow's size in percent of the display; 0 = none (the engine's vectors alone), anything else 50.
pub fn flow_scale(value: i32) -> i32 {
    if matches!(value, 100 | 75 | 50 | 25 | 0) {
        value
    } else {
        50
    }
}

fn bounded(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        cvr_body::cmath::clamp(v, lo, hi)
    } else {
        fallback
    }
}
/// SetSettings: sanitised, the metrics cleared when the overlay comes or goes.
///
/// # Safety
/// `value` is readable.
#[no_mangle]
pub unsafe extern "C" fn cvr_framegen_set_settings(value: *const Settings) {
    // SAFETY: as the caller vouches.
    let Some(&value) = (unsafe { value.as_ref() }) else {
        return;
    };
    let mut value = value;
    let _settings_lock = SETTINGS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    value.backend = clamp_backend(value.backend);
    value.quality = value.quality.clamp(0, 2);
    value.flow_scale = flow_scale(value.flow_scale);
    value.overlay_corner = value.overlay_corner.clamp(0, 8);
    value.overlay_layout = value.overlay_layout.clamp(0, 2);
    value.overlay_follow = i32::from(value.overlay_follow != 0);
    value.history_seconds = if matches!(value.history_seconds, 10 | 60 | 120) {
        value.history_seconds
    } else {
        30
    };
    value.overlay_cone = bounded(value.overlay_cone, 5.0, 90.0, 60.0);
    value.overlay_scale = bounded(value.overlay_scale, 0.5, 2.0, 1.0);
    value.overlay_distance = bounded(value.overlay_distance, 0.5, 5.0, 1.25);
    value.overlay_x = bounded(value.overlay_x, -60.0, 60.0, 0.0);
    value.overlay_y = bounded(value.overlay_y, -45.0, 45.0, 0.0);
    let metrics_changed = with(|s| {
        let metrics_changed = value.overlay != s.settings.overlay;
        let disabled_report_changed = metrics_changed
            || value.enabled != s.settings.enabled
            || value.backend != s.settings.backend
            || report_empty();
        if metrics_changed {
            s.clear_metrics();
        }
        if value.history_seconds != s.settings.history_seconds {
            s.next_refresh = 0.0;
            s.next_summary = 0.0;
        }
        s.settings = value;
        ENABLED.store(value.enabled, Ordering::Relaxed);
        METRICS.store(value.overlay, Ordering::Relaxed);
        AUTO_PACE.store(value.auto_pace, Ordering::Relaxed);
        CADENCE_LOCK_ON.store(value.cadence_lock(), Ordering::Relaxed);
        if !value.enabled || !value.auto_pace {
            f64_store(&PACING_INTERVAL_MS, 0.0);
            RESET_PACING.store(true, Ordering::Relaxed);
        }
        if !value.enabled {
            PACING_READY.store(false, Ordering::Relaxed);
            f64_store(&PACING_READY_LAST_MS, 0.0);
            s.stats.generation_ms = 0.0;
        }
        if diagnostics() && !value.overlay && disabled_report_changed {
            write_report(&format!(
                "{{\"enabled\":{},\"backend\":{},\"metrics\":0,\"status\":\"FPS telemetry disabled\"}}",
                i32::from(value.enabled),
                value.backend
            ));
        }
        metrics_changed
    });
    if value.overlay {
        // SAFETY: the telemetry's own entry, with this module's metrics query.
        unsafe { hardware_telemetry::cvr_gpu_hw_telemetry_wake(metrics_enabled) };
    } else if metrics_changed {
        hardware_telemetry::cvr_gpu_hw_telemetry_stop();
    }
}

fn status_text(status: &[u8; 160]) -> String {
    let end = status.iter().position(|&b| b == 0).unwrap_or(status.len());
    String::from_utf8_lossy(&status[..end]).into_owned()
}
/// GetRuntimeStatus: whether generation runs, and its status line (160 bytes).
#[no_mangle]
pub extern "C" fn cvr_framegen_runtime_status(text: *mut u8) -> bool {
    with(|s| {
        if !text.is_null() {
            // SAFETY: the caller's 160 bytes.
            unsafe { core::ptr::copy_nonoverlapping(s.stats.status.as_ptr(), text, 160) };
        }
        s.stats.active
    })
}
/// GetStatistics: refreshed at most every 250 ms while the overlay shows them (the history's summary every second).
///
/// # Safety
/// `out` is writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_framegen_statistics(out: *mut Statistics) {
    let result = with(|s| {
        if !s.settings.overlay {
            return s.stats;
        }
        let now = now_ms();
        if now < s.next_refresh {
            return s.cached;
        }
        s.next_refresh = now + 250.0;
        let mut result = s.stats;
        result.real_fps = s.real.rate(now);
        result.generated_fps = s.generated.rate(now);
        result.output_fps = s.output.rate(now);
        result.repeat_fps = s.repeats.rate(now);
        result.cpu_peak_ms = s.cpu.peak(now);
        result.gpu_peak_ms = s.gpu.peak(now);
        let seconds = s.settings.history_seconds as f64;
        if now >= s.next_summary {
            s.cpu_summary = s.cpu_history.summarize(now, seconds);
            s.gpu_summary = s.gpu_history.summarize(now, seconds);
            s.next_summary = now + 1000.0;
        }
        let (c, g) = (s.cpu_summary, s.gpu_summary);
        result.history_samples = c.samples;
        result.cpu_average_ms = c.average;
        result.gpu_average_ms = g.average;
        result.average_fps = if c.average > 0.0 {
            1000.0 / c.average
        } else {
            0.0
        };
        result.low1_fps = c.low1;
        result.low01_fps = c.low01;
        result.minimum_fps = if c.peak > 0.0 { 1000.0 / c.peak } else { 0.0 };
        result.maximum_fps = if c.minimum > 0.0 {
            1000.0 / c.minimum
        } else {
            0.0
        };
        result.cpu_p99_ms = c.p99;
        result.cpu_p999_ms = c.p999;
        result.gpu_p99_ms = g.p99;
        result.gpu_p999_ms = g.p999;
        result.cpu_graph = s.cpu_history.graph(now, seconds);
        result.gpu_graph = s.gpu_history.graph(now, seconds);
        // SAFETY: the telemetry's own read.
        unsafe { hardware_telemetry::cvr_gpu_hw_telemetry_read(&mut result.hardware) };
        result.elapsed_seconds = if s.started != 0.0 {
            (now - s.started) / 1000.0
        } else {
            0.0
        };
        result.budget_ms = DISPLAY_PERIOD.load(Ordering::Relaxed) as f64
            * 1e-6
            * if s.settings.enabled { 2.0 } else { 1.0 };
        if s.settings.enabled && s.settings.auto_pace {
            result.budget_ms = result.budget_ms.max(f64_load(&PACING_INTERVAL_MS));
        }
        if result.budget_ms <= 0.0 {
            result.budget_ms = 1000.0 / 90.0;
        }
        let submissions =
            result.real_submissions + result.generated_frames + result.repeated_frames;
        result.repeat_percent = if submissions != 0 {
            100.0 * result.repeated_frames as f64 / submissions as f64
        } else {
            0.0
        };
        if diagnostics() {
            let h = &result.hardware;
            write_report(&format!(
                "{{\"enabled\":{},\"active\":{},\"backend\":{},\"metrics\":1,\"real_fps\":{:.3},\"fg_fps\":{:.3},\"output_fps\":{:.3},\"repeats_fps\":{:.3},\
                 \"cpu_ms\":{:.3},\"gpu_ms\":{:.3},\"generation_ms\":{:.3},\"generation_span_ms\":{:.3},\"pace_ms\":{:.3},\"real\":{},\"generated\":{},\"real_submitted\":{},\"repeated\":{},\"skipped\":{},\"vram_bytes\":{},\
                 \"inputs\":[{},{}],\"average_fps\":{:.3},\"minimum_fps\":{:.3},\"maximum_fps\":{:.3},\"low1\":{:.3},\"low01\":{:.3},\"cpu_usage\":{:.2},\"gpu_usage\":{:.2},\"gpu_temp\":{:.1},\
                 \"gpu_memory_used\":{},\"gpu_memory_total\":{},\"ram_used\":{},\"ram_total\":{},\"status\":\"{}\"}}",
                i32::from(s.settings.enabled),
                i32::from(result.active),
                s.settings.backend,
                result.real_fps,
                result.generated_fps,
                result.output_fps,
                result.repeat_fps,
                result.cpu_ms,
                result.gpu_ms,
                result.generation_ms,
                result.generation_span_ms,
                result.budget_ms,
                result.real_frames,
                result.generated_frames,
                result.real_submissions,
                result.repeated_frames,
                result.skipped,
                result.vram_bytes,
                result.input_frames[0],
                result.input_frames[1],
                result.average_fps,
                result.minimum_fps,
                result.maximum_fps,
                result.low1_fps,
                result.low01_fps,
                h.cpu_usage,
                h.gpu_usage,
                h.gpu_temperature,
                h.gpu_memory_used,
                h.gpu_memory_total,
                h.ram_used,
                h.ram_total,
                status_text(&result.status)
            ));
        }
        s.cached = result;
        result
    });
    // SAFETY: as the caller vouches.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = result;
    }
}
#[no_mangle]
pub extern "C" fn cvr_framegen_reset_statistics() {
    with(State::clear_metrics);
}
/// Status: the status line (snprintf "%s" into 160 bytes) and whether generation runs.
///
/// # Safety
/// `text` is NUL-terminated or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_framegen_status(text: *const core::ffi::c_char, active: bool) {
    // SAFETY: as the caller vouches.
    let bytes = if text.is_null() {
        &b""[..]
    } else {
        unsafe { core::ffi::CStr::from_ptr(text) }.to_bytes()
    };
    with(|s| {
        s.stats.active = active;
        let n = bytes.len().min(159);
        s.stats.status = [0; 160];
        s.stats.status[..n].copy_from_slice(&bytes[..n]);
    });
}
fn ring(index: usize, value: f32) {
    let Some(rt) = runtime() else { return };
    // SAFETY: the C++ half's ring exports (8192 entries each).
    unsafe {
        let count = &(*rt.ring_count)[index];
        let n = count.load(Ordering::Relaxed);
        let ring = if index == 0 { rt.ring_cpu } else { rt.ring_gpu };
        *ring.add((n % 8192) as usize) = value;
        count.store(n + 1, Ordering::Release);
    }
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_real_frame(serial: u64, now: f64) {
    if !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if !s.settings.overlay || serial == 0 || serial == s.last_real {
            return;
        }
        if s.started == 0.0 {
            s.started = now;
        }
        if s.last_real_time > 0.0 && now > s.last_real_time {
            s.stats.cpu_ms = now - s.last_real_time;
            s.cpu.add(now, s.stats.cpu_ms);
            s.cpu_history.add(now, s.stats.cpu_ms);
            ring(0, s.stats.cpu_ms as f32);
        }
        s.last_real = serial;
        s.last_real_time = now;
        s.real.add(now, 0.0);
        s.stats.real_frames += 1;
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_submitted(_serial: u64, synth: bool, repeat: bool, now: f64) {
    if !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if !s.settings.overlay {
            return;
        }
        if repeat {
            s.repeats.add(now, 0.0);
            s.stats.repeated_frames += 1;
            return;
        }
        s.output.add(now, 0.0);
        if synth {
            s.generated.add(now, 0.0);
            s.stats.generated_frames += 1;
        } else {
            s.stats.real_submissions += 1;
        }
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_gpu_frame(ms: f64) {
    if !cvr_framegen_metrics_enabled() || !ms.is_finite() || ms < 0.0 || ms > 10000.0 {
        return;
    }
    with(|s| {
        if !s.settings.overlay {
            return;
        }
        s.stats.gpu_valid = true;
        s.stats.gpu_ms = ms;
        let now = now_ms();
        s.gpu.add(now, ms);
        s.gpu_history.add(now, ms);
        ring(1, ms as f32);
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_generation(ms: f64, span_ms: f64) {
    if span_ms.is_finite() && (0.0..50.0).contains(&span_ms) {
        let cur = f64_load(&GEN_SPAN_MS);
        let next = if cur > 0.0 { cur + (span_ms - cur) * 0.125 } else { span_ms };
        f64_store(&GEN_SPAN_MS, next);
    }
    if !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if s.settings.overlay {
            s.stats.generation_ms = ms;
            s.stats.generation_span_ms = span_ms;
        }
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_input(eye: u32, w: u32, h: u32) {
    if eye > 1 || !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if !s.settings.overlay {
            return;
        }
        s.stats.input_frames[eye as usize] += 1;
        s.stats.render_width[eye as usize] = w;
        s.stats.render_height[eye as usize] = h;
        s.stats.inputs_ready = s.stats.input_frames[0] != 0 && s.stats.input_frames[1] != 0;
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_on_skip() {
    if !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if s.settings.overlay {
            s.stats.skipped += 1;
        }
    });
}
#[no_mangle]
pub extern "C" fn cvr_framegen_set_vram(bytes: u64) {
    if !cvr_framegen_metrics_enabled() {
        return;
    }
    with(|s| {
        if s.settings.overlay {
            s.stats.vram_bytes = bytes;
        }
    });
}
/// DisplayPeriod: the predicted display period at xrWaitFrame's return -- under SteamVR filtered (PresentationPeriod),
/// the return timed into the cycle clock (CycleClock), its steadiness published for the pacing. One XR-loop owner
/// writes it.
#[no_mangle]
pub extern "C" fn cvr_framegen_display_period(ns: i64, steam_vr: bool) {
    if !(4_000_000..=40_000_000).contains(&ns) {
        return;
    }
    static CLOCK: Mutex<(CycleClock, PresentationPeriod)> = Mutex::new((CycleClock::new(), PresentationPeriod::new()));
    let mut g = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (clock, period) = &mut *g;
    let now = now_ms();
    let ns = if steam_vr {
        period.observe(now, ns)
    } else {
        period.reset();
        ns
    };
    clock.tick(now, ns as f64 * 1e-6);
    DISPLAY_PERIOD.store(ns, Ordering::Relaxed);
    f64_store(&DISPLAY_CYCLE_MS, now);
    CYCLE_STEADY.store(clock.steady(), Ordering::Relaxed);
}
/// The headset's refresh rate from the last predicted display period (0 before one).
pub fn display_hz() -> f64 {
    let ns = DISPLAY_PERIOD.load(Ordering::Relaxed);
    if ns > 0 {
        1.0e9 / ns as f64
    } else {
        0.0
    }
}
/// Timestamp (ms) of the latest xrWaitFrame return.
pub fn display_cycle_ms() -> f64 {
    f64_load(&DISPLAY_CYCLE_MS)
}
/// Publish the xrWaitFrame return timestamp of an accepted consumer cycle (Midpoint, or Real under extrapolation).
pub fn on_consumer_cycle(cycle_ms: f64) {
    if cycle_ms.is_finite() && cycle_ms > 0.0 {
        f64_store(&CONSUMER_CYCLE_MS, cycle_ms);
    }
}
/// Publish whether the XR submit path only selects GPU-finished captures (e.g. SteamVR finished_capture).
pub fn set_finished_capture(finished: bool) {
    FINISHED_CAPTURE_MODE.store(finished, Ordering::Relaxed);
}
/// Observe one capture's GPU queue latency (`done_ms - capture_ms`) for adaptive phase lead.
pub fn observe_capture_gpu_q(ms: f64) {
    if ms.is_finite() && (0.0..100.0).contains(&ms) {
        let cur = f64_load(&CAPTURE_GPU_Q_MS);
        let next = if cur > 0.0 { cur + (ms - cur) * 0.125 } else { ms };
        f64_store(&CAPTURE_GPU_Q_MS, next);
    }
}
/// True while Framegen phase-locked auto-pacing is currently armed and active.
#[no_mangle]
pub extern "C" fn cvr_framegen_pacing_active() -> bool {
    cvr_framegen_enabled()
        && AUTO_PACE.load(Ordering::Relaxed)
        && PACING_READY.load(Ordering::Relaxed)
        && DISPLAY_PERIOD.load(Ordering::Relaxed) != 0
}
fn gt_pacer_fresh(now: f64) -> bool {
    let last = f64_load(&GT_PACER_LAST_MS);
    last > 0.0 && now >= last && now - last <= 250.0
}
/// Only advertise the real-frame cadence once the GT hook has actually taken over from Present.
/// The driver needs the interval, not the phase correction that belongs to the XR consumer.
#[no_mangle]
pub extern "C" fn cvr_framegen_reflex_interval_us() -> u32 {
    if !cvr_framegen_pacing_active() || !gt_pacer_fresh(now_ms()) {
        return 0;
    }
    (f64_load(&PACING_INTERVAL_MS) * 1000.0).round() as u32
}
fn gt_pacer_seen_recently(now: f64) -> bool {
    let last = f64_load(&GT_PACER_LAST_MS);
    last > 0.0 && now >= last && now - last <= 2500.0
}
#[cfg(test)]
fn target_hz(
    hz: f64,
    enabled: bool,
    auto_pace: bool,
    fps_cap: bool,
    pacing_ready: bool,
    last_ready_ms: f64,
    now: f64,
) -> f64 {
    target_hz_with_gt_pacer(hz, enabled, auto_pace, fps_cap, pacing_ready, last_ready_ms, now, false)
}
#[allow(clippy::too_many_arguments)]
fn target_hz_with_gt_pacer(
    hz: f64,
    enabled: bool,
    auto_pace: bool,
    fps_cap: bool,
    pacing_ready: bool,
    last_ready_ms: f64,
    now: f64,
    gt_pacer: bool,
) -> f64 {
    const HOLD_MS: f64 = 1000.0;
    if !(hz > 0.0) || (!fps_cap && !(enabled && auto_pace)) {
        return 0.0;
    }
    let active = pacing_ready || (last_ready_ms > 0.0 && now >= last_ready_ms && now - last_ready_ms < HOLD_MS);
    // When the phase-locked GameThread pacer is active, do not arm Cyberpunk's un-phased 45 Hz MaximumFPS
    // limiter alongside it (two independent 45 Hz timers fight and inflate pose-to-present latency). Keep only
    // the full-refresh safety cap if xr_fps_cap is enabled.
    if enabled && auto_pace && active && hz >= 55.0 && !gt_pacer {
        hz * 0.5
    } else if fps_cap {
        hz
    } else {
        0.0
    }
}
/// The rate the game should render at: half the headset's refresh while RenderThread fallback auto-pacing is active,
/// the headset's refresh when `xr_fps_cap` is on (including while GameThread phase-locked pacing owns 45 Hz),
/// or 0 (unlocked) when neither cap nor fallback auto-pacing applies.
pub fn target_game_hz() -> f64 {
    let auto_pace = with(|s| s.settings.auto_pace);
    let now = now_ms();
    target_hz_with_gt_pacer(
        display_hz(),
        cvr_framegen_enabled(),
        auto_pace,
        cvr_framegen_fps_cap(),
        PACING_READY.load(Ordering::Relaxed),
        f64_load(&PACING_READY_LAST_MS),
        now,
        gt_pacer_seen_recently(now),
    )
}
#[no_mangle]
pub extern "C" fn cvr_framegen_fps_cap() -> bool {
    FPS_CAP.load(Ordering::Relaxed)
}
#[no_mangle]
pub extern "C" fn cvr_framegen_set_fps_cap(on: bool) {
    FPS_CAP.store(on, Ordering::Relaxed);
}

// ---- the pacing

fn wait(timer: &mut HANDLE, ms: f64) {
    if timer.is_null() {
        // SAFETY: a plain Win32 call.
        *timer = unsafe {
            CreateWaitableTimerExW(
                core::ptr::null(),
                core::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
    }
    if !timer.is_null() {
        let due = -((ms * 10000.0) as i64);
        // SAFETY: our timer.
        unsafe {
            if SetWaitableTimerEx(
                *timer,
                &due,
                0,
                None,
                core::ptr::null(),
                core::ptr::null(),
                0,
            ) != 0
            {
                WaitForSingleObject(*timer, 100);
            }
        }
    }
}
struct Cap {
    timer: HANDLE,
    released: f64,
    work: f64,
}
// SAFETY: a waitable timer handle, used under its mutex only.
unsafe impl Send for Cap {}
static CAP: Mutex<Cap> = Mutex::new(Cap {
    timer: core::ptr::null_mut(),
    released: 0.0,
    work: 0.0,
});

/// THE GAME RUNS AT THE HEADSET'S RATE AT MOST (xr_fps_cap): the producer held after its Present until its NEXT Present
/// falls in the middle of a display cycle. A game that cannot reach the refresh is never held. Caller holds the pacing
/// lock.
fn cap_to_display(period: i64) {
    let mut s = CAP.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    let cycle = f64_load(&DISPLAY_CYCLE_MS);
    let per = period as f64 * 1e-6;
    // The XR phase gives the best placement when it is live; with the runtime idle or its cycle callback absent for a
    // while the producer is kept one headset period from its previous release, so framegen-off still follows the
    // headset's rate (main's 87693549b).
    if !FPS_CAP.load(Ordering::Relaxed) || period == 0 {
        s.released = 0.0;
        s.work = 0.0;
        return;
    }
    let have_cycle = cycle > 0.0 && now - cycle <= 100.0;
    // The game's own time from release to the end of its Present, smoothed over about eight frames.
    if s.released > 0.0 {
        let w = now - s.released;
        if w > 0.0 && w < 100.0 {
            s.work = if s.work > 0.0 {
                s.work + (w - s.work) * 0.125
            } else {
                w
            };
        }
    }
    let mut wait_ms = 0.0;
    if s.work > 0.0 && s.work < per * 0.9 {
        // The first mid-cycle instant at least half a period away: one period on from a Present already there.
        if have_cycle {
            let next = cycle + per * (0.5 + ((now - cycle) / per).ceil());
            wait_ms = (next - s.work - now).min(per * 2.0);
        } else {
            wait_ms = (per - (now - s.released)).min(per * 2.0);
        }
    }
    let rt = runtime();
    if wait_ms > 0.2 {
        wait(&mut s.timer, wait_ms);
        // SAFETY: the C++ half's export.
        if let Some(rt) = rt {
            unsafe { *rt.fps_cap_counts += 1 };
        }
    } else if let Some(rt) = rt {
        // SAFETY: as above.
        unsafe { *rt.fps_cap_counts.add(1) += 1 };
    }
    s.released = now_ms();
}
#[no_mangle]
pub extern "C" fn cvr_framegen_pacing_ready(ready: bool) {
    PACING_READY.store(ready, Ordering::Relaxed);
    if ready {
        f64_store(&PACING_READY_LAST_MS, now_ms());
    } else {
        f64_store(&PACING_INTERVAL_MS, 0.0);
        f64_store(&CONSUMER_CYCLE_MS, 0.0);
        RESET_PACING.store(true, Ordering::Relaxed);
    }
}

/// FramePolicy.hpp's PresentationPeriod (main's 0.2.4): SteamVR's predicted period wanders a little above the real one
/// on some frames; the period kept is the stable one -- a shorter one at once, a longer one only once it has held for a
/// second.
#[derive(Clone, Copy, Default)]
struct PresentationPeriod {
    stable: i64,
    candidate: i64,
    candidate_since: f64,
    last: f64,
}
impl PresentationPeriod {
    const fn new() -> Self {
        PresentationPeriod { stable: 0, candidate: 0, candidate_since: 0.0, last: 0.0 }
    }
    fn reset(&mut self) {
        *self = Self::new();
    }
    fn observe(&mut self, now: f64, reported: i64) -> i64 {
        if !now.is_finite() || !(4_000_000..=40_000_000).contains(&reported) {
            return self.stable;
        }
        // SteamVR Motion Smoothing / reprojection reports integer multiples (2x, 3x, 4x) of the native panel period
        // (e.g. 22.222 ms or 33.333 ms on a 90 Hz headset, 16.667 ms or 25 ms on 120 Hz). Keep the native panel
        // period instead of latching the throttled cadence and halving it a second time (#463).
        if self.stable > 0 {
            for k in 2..=4i64 {
                let multiple = self.stable.saturating_mul(k);
                if (reported - multiple).abs() <= multiple / 20 {
                    self.last = now;
                    self.candidate = 0;
                    return self.stable;
                }
            }
        }
        // Normalize sub-58.8 Hz reprojection periods (e.g. cold-start or post-stall resume during 1/2 or 1/3
        // reprojection) back into the native VR headset range (60..=144+ Hz).
        let normalized = if reported > 29_000_000 {
            reported / 3
        } else if reported > 17_000_000 {
            reported / 2
        } else {
            reported
        };
        if self.stable == 0 || now < self.last || now - self.last > 1000.0 {
            self.stable = normalized;
            self.candidate = 0;
            self.last = now;
            return self.stable;
        }
        self.last = now;
        if (normalized - self.stable).abs() <= self.stable / 1000 {
            self.candidate = 0;
            return self.stable;
        }
        if normalized < self.stable {
            self.stable = normalized;
            self.candidate = 0;
            return self.stable;
        }
        // Never promote upward by >= 1.75x (reprojection / missed-vsync multiple).
        if normalized >= self.stable * 7 / 4 {
            self.candidate = 0;
            return self.stable;
        }
        if self.candidate == 0 || (normalized - self.candidate).abs() > self.candidate / 1000 {
            self.candidate = normalized;
            self.candidate_since = now;
        } else if now - self.candidate_since >= 1000.0 {
            self.stable = self.candidate;
            self.candidate = 0;
        }
        self.stable
    }
}

/// FramePolicy.hpp's CadenceLock (main's 0.2.4): THE REAL-FRAME CADENCE OF FRAME GENERATION -- two display periods a
/// real frame (45 of 90 Hz), or three (30) while the game cannot make two: a whole-period lock, as SteamVR motion
/// smoothing and Meta's Application SpaceWarp hold an application at an exact fraction of the refresh (an interval in
/// between mixes two- and three-period frames on the display grid). The decision is the game's own frame time against
/// the two-period budget, per one-second window; a teleport, a load or a skipped capture misses neighbours for reasons a
/// slower cadence does not cure.
#[derive(Clone, Copy, Default)]
struct CadenceLock {
    window_start: f64,
    period: f64,
    frames: u32,
    over: u32,
    tight: u32,
    three: bool,
}
impl CadenceLock {
    fn reset(&mut self) {
        *self = CadenceLock::default();
    }
    fn three(&self) -> bool {
        self.three
    }
    /// `now` and `work` in ms; `work` is the game's own time for this frame, from its release to the end of its Present.
    fn observe(&mut self, now: f64, display_period: f64, work: f64) -> f64 {
        if !now.is_finite() || !display_period.is_finite() || display_period <= 0.0 {
            self.reset();
            return 0.0;
        }
        if display_period != self.period || now < self.window_start || now - self.window_start > 2000.0 {
            *self = CadenceLock { period: display_period, window_start: now, ..CadenceLock::default() };
        }
        // a load or a hitch (100 ms and more) is not the game's steady cost
        if work.is_finite() && work > 0.0 && work < 100.0 {
            let budget = self.period * 2.0;
            self.frames += 1;
            // this frame could not have made a two-period slot
            if work > budget - 1.0 {
                self.over += 1;
            }
            // too close to it to return safely
            if work > budget - 3.0 {
                self.tight += 1;
            }
        }
        if now - self.window_start >= 1000.0 {
            if self.frames >= 10 {
                if !self.three && self.over * 4 >= self.frames {
                    self.three = true;
                } else if self.three && self.tight * 20 <= self.frames {
                    self.three = false;
                }
            }
            self.window_start = now;
            self.frames = 0;
            self.over = 0;
            self.tight = 0;
        }
        self.period * if self.three { 3.0 } else { 2.0 }
    }
}

/// How many milliseconds BEFORE the next consumer cycle (Midpoint, or Real under extrapolation) Present should land.
/// - Non-SteamVR (`finished_capture == false`): 0.5*period (minimum latency), shifted earlier only when
///   `gpu_q + gen_span + 1.5 ms` would exceed one display period.
/// - SteamVR (`finished_capture == true`): `gpu_q + 1.5 ms` so the capture is GPU-complete before `xrWaitFrame`.
fn lead_before_consumer(
    period: f64,
    interval: f64,
    finished_capture: bool,
    gpu_q_ms: f64,
    gen_span_ms: f64,
) -> f64 {
    let min_lead = period * 0.5;
    let max_lead = (interval - period * 0.5).max(min_lead);
    if !(gpu_q_ms.is_finite() && gpu_q_ms > 0.0) {
        return min_lead;
    }
    let want = if finished_capture {
        gpu_q_ms + 1.5
    } else {
        let span = if gen_span_ms.is_finite() && gen_span_ms > 0.0 {
            gen_span_ms
        } else {
            4.5
        };
        gpu_q_ms + span + 1.5 - period
    };
    want.clamp(min_lead, max_lead)
}

/// Snap `desired` Present time onto the consumer parity grid (`consumer_cycle - lead` modulo `interval`) when a
/// fresh consumer cycle anchor is available, or fall back to mid-cycle modulo `period` before priming locks in.
fn snap_to_phase(
    desired: f64,
    now: f64,
    consumer_cycle: f64,
    display_cycle: f64,
    period: f64,
    interval: f64,
    lead: f64,
) -> f64 {
    if consumer_cycle.is_finite() && now >= consumer_cycle && now - consumer_cycle <= 250.0 {
        let grid = consumer_cycle - lead;
        grid + interval * ((desired - grid) / interval - 0.25).ceil()
    } else if display_cycle.is_finite() && now >= display_cycle && now - display_cycle <= 500.0 {
        let grid = display_cycle + period * 0.5;
        grid + period * ((desired - grid) / period - 0.25).ceil()
    } else {
        desired
    }
}

/// FramePolicy.hpp's PhaseLockedPacing (main's 0.2.4): THE REAL FRAMES OF FRAME GENERATION, LOCKED TO THE DISPLAY CYCLE
/// (xr_framegen_pace). Fallback RenderThread pacer used only when the GameThread pacer hook is absent.
#[derive(Clone, Copy, Default)]
struct PhaseLockedPacing {
    target: f64,
    released: f64,
    work: f64,
}
impl PhaseLockedPacing {
    fn reset(&mut self) {
        *self = PhaseLockedPacing::default();
    }
    fn target(&self) -> f64 {
        self.target
    }
    fn work(&self) -> f64 {
        self.work
    }
    /// The game's own time for the frame ending now, unsmoothed; NaN before the first release.
    fn elapsed(&self, now: f64) -> f64 {
        if self.released > 0.0 && now >= self.released {
            now - self.released
        } else {
            f64::NAN
        }
    }
    #[cfg(test)]
    fn hold(&mut self, now: f64, cycle: f64, period: f64, interval: f64) -> f64 {
        self.hold_parity(now, f64::NAN, cycle, period, interval, period * 0.5)
    }
    fn hold_parity(
        &mut self,
        now: f64,
        consumer_cycle: f64,
        display_cycle: f64,
        period: f64,
        interval: f64,
        lead: f64,
    ) -> f64 {
        if !now.is_finite() || !period.is_finite() || period <= 0.0 || !interval.is_finite() {
            self.reset();
            return 0.0;
        }
        let interval = interval.max(period * 2.0);
        // the game's own time from its release to the end of its Present, smoothed over about eight frames
        if self.released > 0.0 {
            let w = now - self.released;
            if w > 0.0 && w < 100.0 {
                self.work = if self.work > 0.0 { self.work + (w - self.work) * 0.125 } else { w };
            }
        }
        let earliest = now + self.work;
        // a schedule that fell more than two real frames behind (a load, a menu) starts again from now
        let desired = if self.target > 0.0 && earliest - self.target < interval * 2.0 {
            (self.target + interval).max(earliest)
        } else {
            earliest
        };
        let next = snap_to_phase(desired, now, consumer_cycle, display_cycle, period, interval, lead);
        self.target = next;
        let hold = next - self.work - now;
        if hold > 0.2 {
            hold.min((interval + period).min(80.0))
        } else {
            0.0
        }
    }
    fn released(&mut self, now: f64) {
        self.released = now;
    }
}

/// GameThread phase-locked pacer: sleeps at `RenderDevice::ReflexSleep` (end of frame N's `CBaseEngine::Tick`,
/// immediately BEFORE frame N+1 samples `PatchCamera`) so the pacing sleep sits OUTSIDE `PatchCamera -> Present`
/// instead of inflating head-pose age by +10..16 ms on `RenderThread`.
///
/// Paces `wake_target` directly on the `interval` cadence (PLL) with a small bounded phase nudge from where
/// `Present` actually lands relative to the consumer parity grid. Stepping `wake_target` directly instead of
/// `present_target - lead(t)` prevents positive-feedback stretching when pipeline queuing `lead` varies
/// (`25..35 ms > interval`), and computing un-paced busy time by subtracting `hold_ms` avoids falsely shutting
/// the pacer off when a pipelined 45 Hz game hits `now - last_present == 22.22 ms`.
#[derive(Clone, Copy, Default)]
struct GtPacer {
    /// `(wake_ms, hold_ms)` for in-flight frames launched by GameThread.
    wakes: [(f64, f64); 4],
    wake_head: usize,
    wake_len: usize,
    /// Smoothed elapsed time from GameThread wake -> Present end (ms).
    lead: f64,
    /// One-shot bounded proportional phase nudge (ms) from latest Present phase error, consumed by `hold()`.
    phase_nudge: f64,
    /// Smoothed GameThread active tick duration (excluding pacing sleep, ms).
    gt_work: f64,
    /// Smoothed un-paced busy time per frame (ms, for telemetry & opt-in CadenceLock).
    busy: f64,
    /// Last unsmoothed un-paced busy sample for CadenceLock.
    last_busy: f64,
    last_present: f64,
    last_wake: f64,
    last_hold: f64,
    /// Planned wake timestamp for the next GameThread frame (ms).
    wake_target: f64,
}
impl GtPacer {
    fn reset(&mut self) {
        *self = GtPacer::default();
    }
    fn target(&self) -> f64 {
        if self.wake_target > 0.0 {
            self.wake_target + self.lead
        } else {
            0.0
        }
    }
    fn lead(&self) -> f64 {
        self.lead
    }
    fn busy(&self) -> f64 {
        self.busy
    }
    fn last_busy(&self) -> f64 {
        if self.last_busy > 0.0 {
            self.last_busy
        } else {
            f64::NAN
        }
    }
    fn push_wake(&mut self, wake_ms: f64, hold_ms: f64) {
        if self.wake_len == self.wakes.len() {
            self.wake_head = (self.wake_head + 1) % self.wakes.len();
            self.wake_len -= 1;
        }
        let tail = (self.wake_head + self.wake_len) % self.wakes.len();
        self.wakes[tail] = (wake_ms, hold_ms);
        self.wake_len += 1;
        self.last_wake = wake_ms;
        // Re-anchor if the OS delayed wake well past target so the next frame doesn't burst to catch up.
        if self.wake_target > 0.0 && wake_ms - self.wake_target > 3.0 {
            self.wake_target = wake_ms;
        }
    }
    /// Called at the end of `hooked_present()` (no sleep): matches this Present with the GameThread wake that
    /// produced it, updates `lead` (`present - wake`) and true un-paced `busy` time, and computes a gentle
    /// bounded phase nudge toward the consumer parity grid.
    fn on_present(
        &mut self,
        now: f64,
        consumer_cycle: f64,
        display_cycle: f64,
        period: f64,
        interval: f64,
        lead_before_consumer: f64,
    ) {
        if !now.is_finite() {
            return;
        }
        // Discard stale wakes from loads/menus (>120 ms old).
        while self.wake_len > 0 {
            let (oldest, _) = self.wakes[self.wake_head];
            if now - oldest > 120.0 || now < oldest {
                self.wake_head = (self.wake_head + 1) % self.wakes.len();
                self.wake_len -= 1;
            } else {
                break;
            }
        }
        if self.wake_len > 0 {
            let (wake_ms, hold_ms) = self.wakes[self.wake_head];
            let dt = now - wake_ms;
            // A Present arriving <3 ms after wake belongs to an earlier pre-pacer frame already in flight:
            // leave `wake_ms` in the ring for the frame it actually launched.
            if dt >= 3.0 && dt < 120.0 {
                self.wake_head = (self.wake_head + 1) % self.wakes.len();
                self.wake_len -= 1;
                self.lead = if self.lead > 0.0 { self.lead + (dt - self.lead) * 0.20 } else { dt };
                // True un-paced busy time: when pipelined (wake_ms < last_present), subtract this frame's
                // intentional pacing sleep so a smoothly paced 22.22 ms game isn't misread as 100% busy.
                let busy = if self.last_present > 0.0 && now > self.last_present && self.last_present > wake_ms {
                    let present_dt = now - self.last_present;
                    (present_dt - hold_ms).max(self.gt_work)
                } else {
                    dt
                };
                if busy > 0.5 && busy < 120.0 {
                    self.last_busy = busy;
                    self.busy = if self.busy > 0.0 { self.busy + (busy - self.busy) * 0.20 } else { busy };
                }
            }
        }
        if period.is_finite() && period > 0.0 && interval >= period * 2.0 {
            if consumer_cycle.is_finite() && now >= consumer_cycle && now - consumer_cycle <= 250.0 {
                let grid = consumer_cycle - lead_before_consumer;
                let rem = (now - grid).rem_euclid(interval);
                let err = if rem > interval * 0.5 { rem - interval } else { rem };
                // Prefer delaying slightly when near the opposite half-cycle (err > +0.35*interval) so phase
                // lock glides cleanly into the next consumer parity slot without creating a PairGap burst.
                let nudge = if err > interval * 0.35 {
                    ((interval - err) * 0.20).clamp(0.2, 1.5)
                } else {
                    (-err * 0.20).clamp(-1.2, 1.5)
                };
                self.phase_nudge = nudge;
            } else if display_cycle.is_finite() && now >= display_cycle && now - display_cycle <= 500.0 {
                let grid = display_cycle + period * 0.5;
                let rem = (now - grid).rem_euclid(period);
                let err = if rem > period * 0.5 { rem - period } else { rem };
                self.phase_nudge = (-err * 0.20).clamp(-1.0, 1.2);
            }
        }
        self.last_present = now;
    }
    /// Compute how long `GameThread` should sleep before starting the next frame's `PatchCamera`, stepping
    /// `wake_target` cleanly by `interval` plus a gentle bounded phase nudge from `on_present`.
    fn hold(&mut self, tick_end: f64, now: f64, period: f64, interval: f64) -> f64 {
        if !now.is_finite() || !period.is_finite() || period <= 0.0 || !interval.is_finite() {
            self.reset();
            return 0.0;
        }
        let interval = interval.max(period * 2.0);
        // The native Reflex call and our timer share one deadline. Only work up to the call is GT work.
        if self.last_wake > 0.0 && tick_end > self.last_wake {
            let gt = tick_end - self.last_wake;
            if gt > 0.2 && gt < 120.0 {
                self.gt_work = if self.gt_work > 0.0 {
                    self.gt_work + (gt - self.gt_work) * 0.125
                } else {
                    gt
                };
            }
        }
        let nudge = self.phase_nudge;
        self.phase_nudge = 0.0;

        // Cold start or resume after load/menu pause: start immediately without a slam sleep.
        if self.wake_target == 0.0
            || now < self.wake_target - interval
            || now - self.wake_target > interval * 3.0
        {
            self.wake_target = now;
            self.last_hold = 0.0;
            return 0.0;
        }
        let nominal = self.wake_target + interval;
        // Never hold back a frame that already exceeded the cadence budget (CPU or GPU backpressure).
        if now >= nominal {
            self.wake_target = now;
            self.last_hold = 0.0;
            return 0.0;
        }
        let next_wake = (nominal + nudge).max(now);
        let raw_hold = next_wake - now;
        if raw_hold > 0.2 {
            let hold = raw_hold.min(interval + 1.5);
            self.wake_target = now + hold;
            self.last_hold = hold;
            hold
        } else {
            self.wake_target = now;
            self.last_hold = 0.0;
            0.0
        }
    }
}

/// FramePolicy.hpp's CycleClock (main's 0.2.4): WHETHER xrWaitFrame's RETURNS ARE A DISPLAY CLOCK. The phase lock needs
/// them a whole number of predicted periods apart; the SteamVR null driver returns 136 times a second against a 90 Hz
/// period, and a grid rebuilt from each return moved by a fraction of a period every cycle. A runtime whose loop does not
/// keep its period falls back to the plain interval.
#[derive(Clone, Copy, Default)]
struct CycleClock {
    last: f64,
    error: f64,
    count: u32,
}
impl CycleClock {
    const fn new() -> Self {
        CycleClock { last: 0.0, error: 0.0, count: 0 }
    }
    fn tick(&mut self, now: f64, period: f64) {
        if !now.is_finite() || !period.is_finite() || period <= 0.0 {
            *self = Self::new();
            return;
        }
        if self.last > 0.0 && now > self.last && now - self.last < 500.0 {
            let dt = now - self.last;
            // a cycle the loop skipped still lands on the grid: measured against the nearest whole number of periods
            let cycles = (dt / period).round().max(1.0);
            let e = ((dt - cycles * period).abs() / period).min(1.0);
            self.error = if self.count != 0 { self.error + (e - self.error) * 0.05 } else { e };
            self.count += 1;
        } else if self.last > 0.0 {
            self.error = 0.0;
            self.count = 0;
        }
        self.last = now;
    }
    fn steady(&self) -> bool {
        self.count >= 30 && self.error < 0.12
    }
}

/// OnPresentationCycle: a cycle whose newest capture skipped native frames, counted (the cadence lock decides on the
/// game's own frame time instead: main's 0.2.4).
#[no_mangle]
pub extern "C" fn cvr_framegen_on_presentation_cycle(missed_adjacent_frame: bool) {
    if missed_adjacent_frame {
        CyberpunkVR_FramegenPairGaps.fetch_add(1, Ordering::Relaxed);
    }
}
struct Pace {
    handle: HANDLE,
    gt_handle: HANDLE,
    phase: PhaseLockedPacing,
    gt: GtPacer,
    cadence: CadenceLock,
}
// SAFETY: waitable timer handles, used under the pacing mutex / GameThread only.
unsafe impl Send for Pace {}
static PACE: Mutex<Pace> = Mutex::new(Pace {
    handle: core::ptr::null_mut(),
    gt_handle: core::ptr::null_mut(),
    phase: PhaseLockedPacing { target: 0.0, released: 0.0, work: 0.0 },
    gt: GtPacer {
        wakes: [(0.0, 0.0); 4],
        wake_head: 0,
        wake_len: 0,
        lead: 0.0,
        phase_nudge: 0.0,
        gt_work: 0.0,
        busy: 0.0,
        last_busy: 0.0,
        last_present: 0.0,
        last_wake: 0.0,
        last_hold: 0.0,
        wake_target: 0.0,
    },
    cadence: CadenceLock { window_start: 0.0, period: 0.0, frames: 0, over: 0, tight: 0, three: false },
});

/// PaceGameThread: called on Cyberpunk's GameThread at `RenderDevice::ReflexSleep` (end of frame N's tick,
/// immediately BEFORE frame N+1 samples `PatchCamera`). Sleeps outside the `PatchCamera -> Present` window so
/// framegen pacing keeps exact 45/90 consumer-parity cadence without adding +10..16 ms of stale pose latency.
pub fn pace_game_thread(tick_end: f64) {
    let now_enter = now_ms();
    f64_store(&GT_PACER_LAST_MS, now_enter);
    let period = DISPLAY_PERIOD.load(Ordering::Relaxed);
    if !cvr_framegen_enabled() || !AUTO_PACE.load(Ordering::Relaxed) || !PACING_READY.load(Ordering::Relaxed) || period == 0 {
        let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
        guard.gt.reset();
        return;
    }
    let diag = diagnostics();
    let (hold, wait_handle, trace_meta) = {
        let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
        let timer = &mut *guard;
        if RESET_PACING.swap(false, Ordering::Relaxed) {
            timer.cadence.reset();
            timer.gt.reset();
        }
        let now = now_ms();
        let per = period as f64 * 1e-6;
        let lock_cadence = CADENCE_LOCK_ON.load(Ordering::Relaxed);
        if !lock_cadence {
            timer.cadence.reset();
        }
        let interval = if lock_cadence {
            timer.cadence.observe(now, per, timer.gt.last_busy())
        } else {
            per * 2.0
        };
        f64_store(&PACING_INTERVAL_MS, interval);
        CyberpunkVR_FramegenThreePeriods.store(u32::from(timer.cadence.three()), Ordering::Relaxed);
        let steady = CYCLE_STEADY.load(Ordering::Relaxed);
        let display_cycle = if steady { f64_load(&DISPLAY_CYCLE_MS) } else { f64::NAN };
        let consumer_cycle = if steady {
            let c = f64_load(&CONSUMER_CYCLE_MS);
            if c > 0.0 { c } else { f64::NAN }
        } else {
            f64::NAN
        };
        let prev_target = timer.gt.target();
        let hold = timer.gt.hold(tick_end, now, per, interval);
        if hold > 0.0 && timer.gt_handle.is_null() {
            // SAFETY: plain Win32 timer creation.
            timer.gt_handle = unsafe {
                CreateWaitableTimerExW(
                    core::ptr::null(),
                    core::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
        }
        let meta = (
            now,
            timer.gt.lead(),
            prev_target,
            timer.gt.target(),
            if consumer_cycle.is_finite() { consumer_cycle } else { display_cycle },
            per,
            interval,
            timer.gt.busy(),
        );
        (hold, timer.gt_handle, meta)
    };
    // Sleep OUTSIDE the PACE mutex so RenderThread's `on_present()` never blocks on GameThread's pacing sleep!
    let wait_start = if diag { now_ms() } else { 0.0 };
    if hold > 0.0 && !wait_handle.is_null() {
        let mut h = wait_handle;
        wait(&mut h, hold);
    }
    let released = now_ms();
    f64_store(&GT_PACER_LAST_MS, released);
    {
        let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
        // Account for actual time in both waits, including cases where Reflex used the entire budget.
        guard.gt.push_wake(released, released - tick_end);
    }
    if diag {
        let (now, lead, prev_target, target, cyc, per, interval, busy) = trace_meta;
        let n = CyberpunkVR_PaceTraceCount.load(Ordering::Relaxed);
        let row = [
            now,
            now_enter - tick_end,
            lead,
            prev_target,
            target,
            cyc,
            per,
            interval,
            hold,
            released - wait_start,
            released,
            busy,
        ];
        // SAFETY: diagnostics ring; single writer while GameThread pacer is active.
        unsafe { (*(&raw mut CyberpunkVR_PaceTrace))[(n % 8192) as usize] = row };
        CyberpunkVR_PaceTraceCount.store(n + 1, Ordering::Release);
    }
}

/// PaceRenderedFrame: framegen's pacing hook at the end of `hooked_present()`. When the GameThread pacer is active,
/// records Present completion time (`lead` & `busy`) and returns immediately without sleeping on `RenderThread`.
/// Otherwise falls back to RenderThread phase-locked pacing (with consumer-cycle parity), or the plain refresh cap.
#[no_mangle]
pub extern "C" fn cvr_framegen_pace_rendered_frame() {
    let now = now_ms();
    let period = DISPLAY_PERIOD.load(Ordering::Relaxed);
    if !cvr_framegen_enabled() || !AUTO_PACE.load(Ordering::Relaxed) || !PACING_READY.load(Ordering::Relaxed) || period == 0 {
        let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
        guard.phase.reset();
        guard.gt.reset();
        guard.cadence.reset();
        drop(guard);
        f64_store(&PACING_INTERVAL_MS, 0.0);
        CyberpunkVR_FramegenThreePeriods.store(0, Ordering::Relaxed);
        cap_to_display(period);
        return;
    }
    if gt_pacer_fresh(now) {
        let per = period as f64 * 1e-6;
        let interval = f64_load(&PACING_INTERVAL_MS).max(per * 2.0);
        let steady = CYCLE_STEADY.load(Ordering::Relaxed);
        let display_cycle = if steady { f64_load(&DISPLAY_CYCLE_MS) } else { f64::NAN };
        let consumer_cycle = if steady {
            let c = f64_load(&CONSUMER_CYCLE_MS);
            if c > 0.0 { c } else { f64::NAN }
        } else {
            f64::NAN
        };
        let lead_phase = lead_before_consumer(
            per,
            interval,
            FINISHED_CAPTURE_MODE.load(Ordering::Relaxed),
            f64_load(&CAPTURE_GPU_Q_MS),
            f64_load(&GEN_SPAN_MS),
        );
        let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
        guard.phase.reset();
        guard
            .gt
            .on_present(now, consumer_cycle, display_cycle, per, interval, lead_phase);
        return;
    }
    let entered = if diagnostics() { now } else { 0.0 };
    let mut guard = PACE.lock().unwrap_or_else(|e| e.into_inner());
    let timer = &mut *guard;
    if RESET_PACING.swap(false, Ordering::Relaxed) {
        timer.cadence.reset();
    }
    let now = now_ms();
    let per = period as f64 * 1e-6;
    let lock_cadence = CADENCE_LOCK_ON.load(Ordering::Relaxed);
    if !lock_cadence {
        timer.cadence.reset();
    }
    let interval = if lock_cadence { timer.cadence.observe(now, per, timer.phase.elapsed(now)) } else { per * 2.0 };
    f64_store(&PACING_INTERVAL_MS, interval);
    CyberpunkVR_FramegenThreePeriods.store(u32::from(timer.cadence.three()), Ordering::Relaxed);
    let steady = CYCLE_STEADY.load(Ordering::Relaxed);
    let display_cycle = if steady { f64_load(&DISPLAY_CYCLE_MS) } else { f64::NAN };
    let consumer_cycle = if steady {
        let c = f64_load(&CONSUMER_CYCLE_MS);
        if c > 0.0 { c } else { f64::NAN }
    } else {
        f64::NAN
    };
    let lead_phase = lead_before_consumer(
        per,
        interval,
        FINISHED_CAPTURE_MODE.load(Ordering::Relaxed),
        f64_load(&CAPTURE_GPU_Q_MS),
        f64_load(&GEN_SPAN_MS),
    );
    let previous_target = timer.phase.target();
    let hold = timer
        .phase
        .hold_parity(now, consumer_cycle, display_cycle, per, interval, lead_phase);
    let wait_start = if entered != 0.0 { now_ms() } else { 0.0 };
    if hold > 0.0 {
        wait(&mut timer.handle, hold);
    }
    let released = now_ms();
    timer.phase.released(released);
    if entered != 0.0 {
        let n = CyberpunkVR_PaceTraceCount.load(Ordering::Relaxed);
        let cyc = if consumer_cycle.is_finite() { consumer_cycle } else { display_cycle };
        let row = [now, now - entered, timer.phase.work(), previous_target, timer.phase.target(), cyc, per, interval, hold,
            released - wait_start, released, 0.0];
        // SAFETY: the export's own ring, written under the pacing lock; readers follow the count.
        unsafe { (*(&raw mut CyberpunkVR_PaceTrace))[(n % 8192) as usize] = row };
        CyberpunkVR_PaceTraceCount.store(n + 1, Ordering::Release);
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[test]
    fn the_cadence_moves_to_three_on_a_slow_second_and_back() {
        let mut c = CadenceLock::default();
        let p = 11.1;
        // a second of frames over the two-period budget (22.2 ms): three periods after the window
        let mut t = 0.0;
        // a second and a bit: the window closes after 1000 ms from its first frame
        for _ in 0..45 {
            t += 25.0;
            c.observe(t, p, 23.0);
        }
        assert!(c.three());
        assert!((c.observe(t, p, 23.0) - p * 3.0).abs() < 1e-9);
        // two seconds of easy frames: back to two
        for _ in 0..90 {
            t += 22.2;
            c.observe(t, p, 10.0);
        }
        assert!(!c.three());
    }

    #[test]
    fn the_release_lands_mid_cycle() {
        let mut ph = PhaseLockedPacing::default();
        let p = 10.0;
        let cycle = 1000.0;
        // the first frame: no work known, released at once (a hold from the grid only)
        let h = ph.hold(1003.0, cycle, p, 2.0 * p);
        ph.released(1003.0 + h);
        // the next Present ends 6 ms after its release: the target is a mid-cycle instant
        let now = 1003.0 + h + 6.0;
        let h2 = ph.hold(now, cycle, p, 2.0 * p);
        let target = ph.target();
        assert!(((target - (cycle + p * 0.5)) / p).fract().abs() < 1e-9, "{target}");
        assert!(h2 >= 0.0 && h2 <= 3.0 * p);
    }

    #[test]
    fn the_cycle_clock_and_the_presentation_period() {
        let mut c = CycleClock::new();
        for i in 0..40 {
            c.tick(1000.0 + f64::from(i) * 11.111, 11.111);
        }
        assert!(c.steady());
        // the SteamVR null driver's 136 returns a second against a 90 Hz period
        let mut d = CycleClock::new();
        for i in 0..60 {
            d.tick(1000.0 + f64::from(i) * 7.35, 11.111);
        }
        assert!(!d.steady());
        let mut pp = PresentationPeriod::new();
        assert_eq!(pp.observe(0.0, 11_111_111), 11_111_111);
        // a longer period is taken only once it has held a second
        assert_eq!(pp.observe(10.0, 11_500_000), 11_111_111);
        assert_eq!(pp.observe(1020.0, 11_500_000), 11_500_000);
        // a shorter one at once
        assert_eq!(pp.observe(1030.0, 11_111_111), 11_111_111);
    }

    #[test]
    fn snap_to_phase_locks_consumer_parity_and_recovers_wrong_half() {
        let p = 11.111;
        let interval = 2.0 * p;
        let lead = 0.5 * p;
        let consumer = 1000.0; // Midpoint cycle at 1000.0, 1022.222, 1044.444
        let good_grid = consumer - lead; // 994.4445, 1016.6665, 1038.8885
        // Good parity desired lands right on 1016.6665
        let s1 = snap_to_phase(1016.8, 1006.0, consumer, 1000.0, p, interval, lead);
        assert!((s1 - (good_grid + interval)).abs() < 1e-6, "{s1}");
        // Wrong parity (half an interval late: 1027.7775) steps smoothly to the next good slot (1038.8885)
        let s2 = snap_to_phase(1027.7775, 1015.0, consumer, 1011.111, p, interval, lead);
        assert!((s2 - (good_grid + 2.0 * interval)).abs() < 1e-6, "{s2}");
        // Modulo interval check: EVERY snapped point matches good_grid mod interval (never good_grid + p!)
        for k in 0..40 {
            let desired = 1005.0 + k as f64 * 1.3;
            let snapped = snap_to_phase(desired, 1005.0, consumer, 1000.0, p, interval, lead);
            let rem = (snapped - good_grid).rem_euclid(interval);
            let err = rem.min(interval - rem);
            assert!(err < 1e-6, "desired={desired} snapped={snapped} err={err}");
        }
    }

    #[test]
    fn lead_before_consumer_adapts_for_normal_heavy_and_steamvr() {
        let p = 11.111;
        let interval = 2.0 * p;
        // Normal non-SteamVR GPU queue (7.8 ms) + 4.5 ms gen: stays at minimum 0.5*p
        let normal = lead_before_consumer(p, interval, false, 7.8, 4.5);
        assert!((normal - p * 0.5).abs() < 1e-6, "{normal}");
        // Heavy non-SteamVR GPU queue (14.0 ms) + 4.5 ms gen: shifts earlier so capture+gen finish before scanout
        let heavy = lead_before_consumer(p, interval, false, 14.0, 4.5);
        assert!((heavy - (14.0 + 4.5 + 1.5 - p)).abs() < 1e-6, "{heavy}");
        // SteamVR finished_capture=true: capture must complete before xrWaitFrame -> gpu_q + 1.5 ms
        let svr = lead_before_consumer(p, interval, true, 8.0, 4.5);
        assert!((svr - 9.5).abs() < 1e-6, "{svr}");
        // Clamped to interval - 0.5*p
        let extreme = lead_before_consumer(p, interval, true, 25.0, 4.5);
        assert!((extreme - (interval - p * 0.5)).abs() < 1e-6, "{extreme}");
    }

    #[test]
    fn gt_pacer_locks_present_to_consumer_grid_and_never_throttles_slow_game() {
        let p: f64 = 11.111;
        let interval = 2.0 * p;
        let lead_phase = 0.5 * p;
        let gt_cost = 4.0;
        let rt_cost = 8.0; // wake -> Present = 12.0 ms
        let mut gt = GtPacer::default();
        let mut t_wake = 1000.0;
        let mut last_present = 0.0;
        for i in 0..40 {
            // Frame i executes GT and RT
            let t_gt_end = t_wake + gt_cost;
            let t_present = t_wake + gt_cost + rt_cost;
            // Hold for frame i+1 computed at end of frame i's GT tick
            let hold = gt.hold(t_gt_end, t_gt_end, p, interval);
            let next_wake = t_gt_end + hold;
            // Frame i finishes Present (likely while GT sleeps!)
            let present_consumer = 1000.0 + ((t_present - 1000.0) / interval).floor() * interval;
            gt.on_present(t_present, present_consumer, present_consumer, p, interval, lead_phase);
            last_present = t_present;
            gt.push_wake(next_wake, hold);
            t_wake = next_wake;
            if i == 0 {
                // Simulate a stray pre-pacer Present 1 ms after wake: must not corrupt lead!
                gt.on_present(next_wake + 1.0, present_consumer, present_consumer, p, interval, lead_phase);
            }
        }
        let grid = 1000.0 - lead_phase;
        let rem = (last_present - grid).rem_euclid(interval);
        let err = rem.min(interval - rem);
        assert!(err < 0.25, "expected Present locked to consumer grid, err={err} ms");

        // Slow game (GT/GPU backpressure 26 ms > 22.22 ms): never sleeps
        let mut slow = GtPacer::default();
        let mut w = 2000.0;
        for _ in 0..20 {
            let h = slow.hold(w, w, p, interval);
            assert_eq!(h, 0.0, "slow game must never be held");
            slow.push_wake(w, h);
            slow.on_present(w + 26.0, 2000.0, 2000.0, p, interval, lead_phase);
            w += 26.0;
        }
    }

    #[test]
    fn reflex_and_the_gt_timer_share_the_budget_and_neither_counts_as_work() {
        let mut gt = GtPacer { wake_target: 1000.0, last_wake: 1000.0, ..Default::default() };
        // 14 ms of work, then Reflex spends 6 ms of the 8 ms slack. Present is pipelined.
        assert_eq!(gt.hold(1014.0, 1020.0, 11.0, 22.0), 2.0);
        gt.push_wake(1022.0, 8.0);
        gt.last_present = 1030.0;
        gt.on_present(1052.0, f64::NAN, f64::NAN, 11.0, 22.0, 5.5);
        assert_eq!(gt.last_busy(), 14.0);
        // Reflex alone can also run past the deadline. No additional wait, no catch-up burst.
        assert_eq!(gt.hold(1036.0, 1047.0, 11.0, 22.0), 0.0);
        gt.push_wake(1047.0, 11.0);
        assert_eq!(gt.gt_work, 14.0);
        assert_eq!(gt.hold(1061.0, 1061.0, 11.0, 22.0), 8.0);
    }

    #[test]
    fn gt_pacer_pipelined_lead_over_interval_never_oscillates_or_bursts() {
        // Real Cyberpunk 2077 VR pipelining: GT=15 ms, RT=16 ms -> lead=31 ms > interval=22.222 ms.
        // Previously `last_present.max(wake_ms)` read `busy = 22.222 >= 21.722`, shutting off GtPacer
        // every ~4 frames, causing 13 ms PairGap bursts and 16 ms re-engagement slams.
        let p: f64 = 11.111;
        let interval = 2.0 * p;
        let lead_phase = 0.5 * p;
        let gt_cost = 15.0;
        let lead_cost = 31.0; // wake -> Present spans > 1 interval!

        let mut gt = GtPacer::default();
        let mut t_wake = 1000.0;
        let mut in_flight: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
        let mut prev_present = 0.0;
        let mut steady_dts = Vec::new();
        let mut last_present = 0.0;

        for i in 0..60 {
            // Single 34 ms hitch on frame 30 to test clean recovery without burst or slam.
            let this_gt = if i == 30 { 34.0 } else { gt_cost };
            let t_gt_end = t_wake + this_gt;
            let this_present = t_wake + this_gt + (lead_cost - gt_cost);
            in_flight.push_back(this_present);

            // Drain any previous frame's Present that completed before t_gt_end.
            while let Some(&tp) = in_flight.front() {
                if tp <= t_gt_end {
                    in_flight.pop_front();
                    let pc = 1000.0 + ((tp - 1000.0) / interval).floor() * interval;
                    gt.on_present(tp, pc, pc, p, interval, lead_phase);
                    if prev_present > 0.0 && i >= 15 && i != 31 && i != 32 {
                        steady_dts.push(tp - prev_present);
                    }
                    prev_present = tp;
                    last_present = tp;
                } else {
                    break;
                }
            }

            let hold = gt.hold(t_gt_end, t_gt_end, p, interval);
            let next_wake = t_gt_end + hold;
            if i == 30 {
                assert_eq!(hold, 0.0, "hitch frame must not sleep");
            } else if i >= 2 {
                assert!(hold > 4.0 && hold < 11.0, "frame {i}: unexpected hold={hold:.2} ms (oscillation!)");
            }
            gt.push_wake(next_wake, hold);
            t_wake = next_wake;
        }

        // Steady-state Present intervals must stay tight around 22.222 ms (zero PairGap bursts, zero slams).
        for (k, &dt) in steady_dts.iter().enumerate() {
            assert!(
                (20.5..=24.2).contains(&dt),
                "steady frame {k}: Present dt={dt:.2} ms out of [20.5, 24.2]"
            );
        }
        // Present must converge onto the consumer parity grid!
        let grid = 1000.0 - lead_phase;
        let rem = (last_present - grid).rem_euclid(interval);
        let err = rem.min(interval - rem);
        assert!(err < 0.35, "pipelined Present failed to lock consumer grid, err={err:.3} ms");
        // True un-paced busy time must stay well below interval (~15 ms, not 22.22 ms).
        assert!(gt.busy() < 18.0, "un-paced busy inflated to {:.2} ms", gt.busy());
    }
}

// ---- the live controls' keys

/// sscanf's "key = %d" / "key = %f": the key at the line's start, blanks, '=', blanks, the number.
fn value_after<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let rest = line.strip_prefix(key)?;
    let rest = &rest[rest
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(rest.len())..];
    let rest = rest.strip_prefix(b"=")?;
    Some(
        &rest[rest
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(rest.len())..],
    )
}
fn scan_int(v: &[u8]) -> Option<i32> {
    let mut end = usize::from(v.first().is_some_and(|&b| b == b'+' || b == b'-'));
    let digits = v[end..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    end += digits;
    let n: i64 = core::str::from_utf8(&v[..end]).ok()?.parse().ok()?;
    Some(n as i32)
}
fn scan_float(v: &[u8]) -> Option<f32> {
    let mut i = usize::from(v.first().is_some_and(|&b| b == b'+' || b == b'-'));
    let lower: Vec<u8> = v[i..]
        .iter()
        .take(8)
        .map(|b| b.to_ascii_lowercase())
        .collect();
    if lower.starts_with(b"inf") || lower.starts_with(b"nan") {
        let negative = v[0] == b'-';
        let x = if lower.starts_with(b"inf") {
            f32::INFINITY
        } else {
            f32::NAN
        };
        return Some(if negative { -x } else { x });
    }
    let whole = v[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    i += whole;
    let mut frac = 0;
    if v.get(i) == Some(&b'.') {
        frac = v[i + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
        i += 1 + frac;
    }
    if whole + frac == 0 {
        return None;
    }
    if matches!(v.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(v.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let exp = v[j..].iter().take_while(|b| b.is_ascii_digit()).count();
        if exp > 0 {
            i = j + exp;
        }
    }
    core::str::from_utf8(&v[..i]).ok()?.parse::<f32>().ok()
}
/// ParseSetting: one xr_framegen* line into `value`; false for any other line.
pub fn parse_setting(line: &[u8], value: &mut Settings) -> bool {
    let int = |key: &[u8]| value_after(line, key).and_then(scan_int);
    let float = |key: &[u8]| value_after(line, key).and_then(scan_float);
    if let Some(n) = int(b"xr_framegen") {
        value.enabled = n != 0;
    } else if let Some(n) = int(b"xr_framegen_overlay") {
        value.overlay = n != 0;
    } else if let Some(n) = int(b"xr_framegen_pace") {
        value.auto_pace = n != 0;
    } else if let Some(n) = int(b"xr_framegen_backend") {
        value.backend = clamp_backend(n);
    } else if let Some(n) = int(b"xr_fsr3_optical_flow") {
        value.set_fsr3_optical_flow(n != 0);
    } else if let Some(n) = int(b"xr_framegen_cadence_lock") {
        value.set_cadence_lock(n != 0);
    } else if let Some(n) = int(b"xr_framegen_quality") {
        value.quality = n;
    } else if let Some(n) = int(b"xr_framegen_flow_scale") {
        value.flow_scale = n;
    } else if let Some(n) = int(b"xr_framegen_overlay_corner") {
        value.overlay_corner = n;
    } else if let Some(n) = int(b"xr_framegen_overlay_layout") {
        value.overlay_layout = n;
    } else if let Some(n) = int(b"xr_framegen_overlay_follow") {
        value.overlay_follow = n;
    } else if let Some(n) = int(b"xr_framegen_history") {
        value.history_seconds = n;
    } else if let Some(f) = float(b"xr_framegen_overlay_cone") {
        value.overlay_cone = f;
    } else if let Some(f) = float(b"xr_framegen_overlay_scale") {
        value.overlay_scale = f;
    } else if let Some(f) = float(b"xr_framegen_overlay_distance") {
        value.overlay_distance = f;
    } else if let Some(f) = float(b"xr_framegen_overlay_x") {
        value.overlay_x = f;
    } else if let Some(f) = float(b"xr_framegen_overlay_y") {
        value.overlay_y = f;
    } else {
        return false;
    }
    true
}
/// # Safety
/// `line` is NUL-terminated; `value` is writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_framegen_parse_setting(
    line: *const core::ffi::c_char,
    value: *mut Settings,
) -> bool {
    // SAFETY: as the caller vouches.
    let (Some(value), false) = (unsafe { value.as_mut() }, line.is_null()) else {
        return false;
    };
    parse_setting(unsafe { core::ffi::CStr::from_ptr(line) }.to_bytes(), value)
}
/// WriteSettings' text.
pub fn settings_text(s: &Settings) -> String {
    format!(
        "xr_fsr3_optical_flow={}\nxr_framegen={}\nxr_framegen_overlay={}\nxr_framegen_pace={}\nxr_framegen_backend={}\nxr_framegen_quality={}\nxr_framegen_flow_scale={}\nxr_framegen_overlay_corner={}\n\
         xr_framegen_cadence_lock={}\nxr_framegen_overlay_layout={}\nxr_framegen_overlay_follow={}\nxr_framegen_history={}\nxr_framegen_overlay_cone={:.2}\nxr_framegen_overlay_scale={:.3}\nxr_framegen_overlay_distance={:.3}\nxr_framegen_overlay_x={:.2}\nxr_framegen_overlay_y={:.2}\n",
        i32::from(s.fsr3_optical_flow()),
        i32::from(s.enabled),
        i32::from(s.overlay),
        i32::from(s.auto_pace),
        s.backend,
        s.quality,
        s.flow_scale,
        s.overlay_corner,
        i32::from(s.cadence_lock()),
        s.overlay_layout,
        s.overlay_follow,
        s.history_seconds,
        s.overlay_cone as f64,
        s.overlay_scale as f64,
        s.overlay_distance as f64,
        s.overlay_x as f64,
        s.overlay_y as f64
    )
}
/// # Safety
/// `s` is readable; `out` holds `size` bytes. Returns the text's length (written NUL-terminated when it fits).
#[no_mangle]
pub unsafe extern "C" fn cvr_framegen_settings_text(
    s: *const Settings,
    out: *mut u8,
    size: usize,
) -> usize {
    // SAFETY: as the caller vouches.
    let Some(s) = (unsafe { s.as_ref() }) else {
        return 0;
    };
    let text = settings_text(s);
    if !out.is_null() && size > text.len() {
        // SAFETY: as the caller vouches.
        unsafe {
            core::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len());
            *out.add(text.len()) = 0;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_lines_parse_as_sscanf_did() {
        let mut s = Settings::default();
        assert!(parse_setting(b"xr_framegen = 1", &mut s) && s.enabled);
        assert!(parse_setting(b"xr_framegen_overlay=1", &mut s) && s.overlay);
        assert!(parse_setting(b"xr_framegen_backend = 7", &mut s) && s.backend == 5);
        assert!(parse_setting(b"xr_framegen_backend = 3", &mut s) && s.backend == 3);
        assert!(parse_setting(b"xr_framegen_backend = 4", &mut s) && s.backend == 4);
        assert!(parse_setting(b"xr_fsr3_optical_flow = 0", &mut s) && !s.fsr3_optical_flow() && s.fsr3_show());
        assert!(parse_setting(b"xr_fsr3_optical_flow = 1", &mut s) && s.fsr3_optical_flow());
        assert!(
            parse_setting(b"xr_framegen_overlay_cone = 45.5", &mut s) && s.overlay_cone == 45.5
        );
        assert!(parse_setting(b"xr_framegen_overlay_x=-12", &mut s) && s.overlay_x == -12.0);
        assert!(!parse_setting(b"xr_framegen_unknown = 1", &mut s));
        assert!(!parse_setting(b" xr_framegen = 1", &mut s));
        assert!(!parse_setting(b"xr_framegen = x", &mut s));
    }

    #[test]
    fn settings_round_trip_through_their_text() {
        let s = Settings {
            enabled: true,
            overlay: true,
            overlay_cone: 33.25,
            overlay_x: -5.5,
            ..Settings::default()
        };
        let text = settings_text(&s);
        let mut back = Settings::default();
        for line in text.lines() {
            assert!(parse_setting(line.as_bytes(), &mut back), "{line}");
        }
        assert_eq!(back, s);
    }

    #[test]
    fn flow_scale_keeps_its_steps() {
        for v in [100, 75, 50, 25, 0] {
            assert_eq!(flow_scale(v), v);
        }
        for v in [-1, 1, 10, 33, 60, 101, i32::MIN, i32::MAX] {
            assert_eq!(flow_scale(v), 50);
        }
    }

    #[test]
    fn history_percentiles_and_lows() {
        let mut h = FrameHistory::new();
        for i in 0..1000 {
            h.add(i as f64, if i % 100 == 0 { 50.0 } else { 10.0 });
        }
        let s = h.summarize(999.0, 10.0);
        assert_eq!(s.samples, 1000);
        assert_eq!(s.peak, 50.0);
        assert_eq!(s.p99, 10.0);
        assert_eq!(s.p999, 50.0);
        assert!((s.low1 - 20.0).abs() < 1e-9);
    }

    #[test]
    fn target_hz_respects_fps_cap_and_auto_pace_with_hysteresis() {
        // Both fps_cap and auto_pace disabled -> unlocked (0.0) even while FG is active (#463).
        assert_eq!(target_hz(90.0, false, false, false, true, 1000.0, 1050.0), 0.0);
        assert_eq!(target_hz(90.0, true, false, false, true, 1000.0, 1050.0), 0.0);
        // fps_cap=true, FG off or auto_pace=false -> headset refresh.
        assert_eq!(target_hz(90.0, false, true, true, true, 1000.0, 1050.0), 90.0);
        assert_eq!(target_hz(90.0, true, false, true, true, 1000.0, 1050.0), 90.0);
        // FG on + auto_pace=true + fps_cap=true -> halves only while active (1s hold).
        assert_eq!(target_hz(90.0, true, true, true, false, 0.0, 1050.0), 90.0);
        assert_eq!(target_hz(90.0, true, true, true, true, 1000.0, 1050.0), 45.0);
        assert_eq!(target_hz(90.0, true, true, true, false, 1000.0, 1500.0), 45.0);
        assert_eq!(target_hz(90.0, true, true, true, false, 1000.0, 2000.0), 90.0);
        // FG on + auto_pace=true + fps_cap=false -> 45 when active, unlocked when inactive.
        assert_eq!(target_hz(90.0, true, true, false, true, 1000.0, 1050.0), 45.0);
        assert_eq!(target_hz(90.0, true, true, false, false, 1000.0, 2000.0), 0.0);
        // Guard against ever halving a sub-55 Hz rate.
        assert_eq!(target_hz(45.0, true, true, true, true, 1000.0, 1050.0), 45.0);
        // When GameThread pacer owns 45 Hz pacing, do not arm competing 45 Hz engine MaximumFPS cap.
        assert_eq!(target_hz_with_gt_pacer(90.0, true, true, true, true, 1000.0, 1050.0, true), 90.0);
        assert_eq!(target_hz_with_gt_pacer(90.0, true, true, false, true, 1000.0, 1050.0, true), 0.0);
    }

    #[test]
    fn presentation_period_ignores_steamvr_reprojection_multiples() {
        let mut p = PresentationPeriod::new();
        let p90 = 11_111_111;
        assert_eq!(p.observe(0.0, p90), p90);
        // Sustained 1/2 (45 Hz) and 1/3 (30 Hz) SteamVR reprojection must not latch into DISPLAY_PERIOD.
        for i in 1..=120 {
            assert_eq!(p.observe(i as f64 * 22.2, 22_222_222), p90);
        }
        for i in 1..=120 {
            assert_eq!(p.observe(3000.0 + i as f64 * 33.3, 33_333_333), p90);
        }
        // Even after a >1s stall, a 3x reprojection sample keeps 90 Hz.
        assert_eq!(p.observe(9000.0, 33_333_333), p90);

        // 120 Hz -> 60 Hz (2x) and 40 Hz (3x) stays 120 Hz.
        let mut p120 = PresentationPeriod::new();
        let ns120 = 8_333_333;
        assert_eq!(p120.observe(0.0, ns120), ns120);
        for i in 1..=120 {
            assert_eq!(p120.observe(i as f64 * 16.7, 16_666_666), ns120);
        }
        assert_eq!(p120.observe(2500.0, 25_000_000), ns120);

        // Cold-start while SteamVR is already reprojecting at 45 Hz or 30 Hz normalizes to 90 Hz.
        let mut cold45 = PresentationPeriod::new();
        assert_eq!(cold45.observe(0.0, 22_222_222), 11_111_111);
        let mut cold30 = PresentationPeriod::new();
        assert_eq!(cold30.observe(0.0, 33_333_333), 11_111_111);
    }

    #[test]
    fn pacing_timing_is_decoupled_from_fps_overlay() {
        let mut prev = Settings::default();
        cvr_framegen_get_settings(&mut prev);
        let prev_finished = FINISHED_CAPTURE_MODE.load(Ordering::Relaxed);

        let mut s = prev;
        s.enabled = true;
        s.auto_pace = true;
        s.overlay = false;
        unsafe { cvr_framegen_set_settings(&s) };
        FINISHED_CAPTURE_MODE.store(false, Ordering::Relaxed);
        assert!(!cvr_framegen_metrics_enabled(), "overlay is off");
        assert!(
            cvr_framegen_pacing_timing_needed(),
            "auto-pacing on !finished_capture must keep GPU generation timestamps active even with overlay off"
        );
        FINISHED_CAPTURE_MODE.store(true, Ordering::Relaxed);
        assert!(
            !cvr_framegen_pacing_timing_needed(),
            "finished_capture pacing does not use gen_span_ms when overlay is off"
        );
        s.overlay = true;
        unsafe { cvr_framegen_set_settings(&s) };
        assert!(cvr_framegen_pacing_timing_needed(), "overlay on always enables timestamps");

        FINISHED_CAPTURE_MODE.store(prev_finished, Ordering::Relaxed);
        unsafe { cvr_framegen_set_settings(&prev) };
    }
}
