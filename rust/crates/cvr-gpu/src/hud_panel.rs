//! The HUD panels' canvases (formerly src/Render/HudPanel.cpp; the file keeps `Publish`, `Capture`, `Latest`,
//! `SetConsumerReady`, `ConsumerReady` and `Shutdown` as forwarders, hands each published snapshot over with its
//! sprites' texture leases, which Rust holds until it is done and gives back to the C++ half, and attaches the engine's
//! HUD buffers).
//!
//! One pipeline per channel (the main HUD, interactions, the Basilisk, surveillance, hit markers, and since main's 0.2.4
//! the vehicle's minimap -- in the HUD, or projected over a car's hood or a bike's bars with the quest text under it). The HUD natives
//! publish a snapshot of the channel's separate-window sprites; each frame the capture draws the newest one into a
//! fenced slot of three -- the sprites over a cleared five-mip canvas, its mips and a half-size four-mip blur pyramid,
//! then the engine's own HUD composite (layer only, the panel's brightness, shadow and glow, the engine's curvature
//! when it has one) into the slot's canvas and its mips -- and publishes the slot as the channel's latest frame, which
//! cvr-render's hud_frame draws into the engine's frame. A slot is reused once its fence passed and no consumer holds
//! its frame. A snapshot whose windows show nothing publishes an empty frame instead (no canvas, no GPU work); a
//! snapshot older than 300 ms publishes none.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::color_blit::{Blit, HUD_PARAMS};
use crate::stage_profile;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering::*};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use windows::core::{w, Interface};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory4, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

pub const CHANNELS: usize = 6;
/// The canvas's mips: a panel drawn smaller than its canvas (the projected map, 3 to 4 times) reads through them.
const CANVAS_MIPS: u16 = 4;
/// cvr::hud::Channel indices.
const INTERACTION: u32 = 1;
const BASILISK: u32 = 2;
const SURVEILLANCE: u32 = 3;
const HIT_MARKER: u32 = 4;
/// cvr::hud::Channel::VehicleMinimap.
pub const VEHICLE_MINIMAP: u32 = 5;
/// cvr::hud::MaxSprites: the sprites one channel's snapshot takes.
pub const MAX_SPRITES: usize = 64;
const STAGE_HUD_SPRITES: u32 = 7;
const STAGE_HUD_BLUR: u32 = 8;
const STAGE_HUD_STYLE: u32 = 9;

/// Diagnostic counters for live verification (0 overhead atomic increments).
#[no_mangle]
pub static CyberpunkVR_HudCanvasCreated: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_HudCanvasReleased: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_HudScratchCreated: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_HudPendingSkips: AtomicU64 = AtomicU64::new(0);

/// What the capture asks of the C++ half (src/Render/HudPanel.cpp attaches it): the engine's buffers the composite
/// reads, the curvature export and the release of a sprite's texture lease.
#[repr(C)]
pub struct Runtime {
    pub frame_constants: unsafe extern "C" fn() -> *mut c_void,
    pub hud_constants: unsafe extern "C" fn() -> *mut c_void,
    pub exposure: unsafe extern "C" fn() -> *mut c_void,
    /// CyberpunkVR_HudEngineCurvature.
    pub curvature: *const [f32; 2],
    /// Gives back a lease handed over with a sprite (a held std::shared_ptr<cvr::hud::TextureLease>).
    pub lease_release: unsafe extern "C" fn(*mut c_void),
}
/// The plugin's table, built here (formerly the C++ half's); a test program attaches its own.
#[cfg(feature = "plugin-tables")]
mod plugin {
    use core::ffi::c_void;
    unsafe extern "C" {
        fn CyberpunkVR_GetFrameConstantBuffer() -> *mut c_void;
        fn CyberpunkVR_GetHudConstantBuffer() -> *mut c_void;
        fn CyberpunkVR_GetHudExposureBuffer() -> *mut c_void;
        static CyberpunkVR_HudEngineCurvature: [f32; 2];
        /// delete std::shared_ptr<cvr::hud::TextureLease>* (src/Render/HudPanel.cpp).
        fn cvr_cpp_texture_lease_release(lease: *mut c_void);
    }
    // SAFETY: process-lifetime exports and plain functions.
    unsafe impl Sync for super::Runtime {}
    pub(super) static RT: super::Runtime = super::Runtime {
        frame_constants: CyberpunkVR_GetFrameConstantBuffer,
        hud_constants: CyberpunkVR_GetHudConstantBuffer,
        exposure: CyberpunkVR_GetHudExposureBuffer,
        curvature: &raw const CyberpunkVR_HudEngineCurvature,
        lease_release: cvr_cpp_texture_lease_release,
    };
}
#[cfg(feature = "plugin-tables")]
static RUNTIME: AtomicPtr<Runtime> = AtomicPtr::new((&raw const plugin::RT).cast_mut());
#[cfg(not(feature = "plugin-tables"))]
static RUNTIME: AtomicPtr<Runtime> = AtomicPtr::new(core::ptr::null_mut());
#[no_mangle]
pub extern "C" fn cvr_hud_panel_attach(runtime: *mut Runtime) {
    RUNTIME.store(runtime, Release);
}
fn runtime() -> Option<&'static Runtime> {
    // SAFETY: attached at the C++ half's static initialisation, for the process.
    unsafe { RUNTIME.load(Acquire).as_ref() }
}
fn now() -> u64 {
    // SAFETY: plain Win32 call.
    unsafe { GetTickCount64() }
}

/// One sprite as the HUD natives hand it over.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SpriteView {
    /// The texture lease, given back through Runtime::lease_release.
    pub lease: *mut c_void,
    /// The lease's resource (an engine colour target in its shader-read state).
    pub resource: *mut c_void,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub tint: [f32; 4],
    pub name: u64,
}
/// A snapshot as the HUD natives hand it over.
#[repr(C)]
pub struct SnapshotView {
    pub width: u32,
    pub height: u32,
    pub stamp: u64,
    pub generation: u64,
    pub masked: bool,
    pub loot_visible: bool,
    pub empty_content: bool,
    pub sprites: *const SpriteView,
    pub count: usize,
    /// The vehicle map projected (the windshield style), the map's share of the canvas height, and the compact tile's
    /// normalized rectangle on the ordinary HUD canvas (x, y, width, height).
    pub windshield_map: bool,
    pub windshield_split: f32,
    pub hud_rect: [f32; 4],
}
struct Snapshot {
    width: u32,
    height: u32,
    stamp: u64,
    generation: u64,
    masked: bool,
    loot_visible: bool,
    empty_content: bool,
    sprites: Vec<SpriteView>,
    windshield_map: bool,
    windshield_split: f32,
    hud_rect: [f32; 4],
}
// SAFETY: the leases are the C++ half's shared pointers, released once from any thread.
unsafe impl Send for Snapshot {}
unsafe impl Sync for Snapshot {}
impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Some(rt) = runtime() {
            for s in &self.sprites {
                if !s.lease.is_null() {
                    // SAFETY: a lease handed over once with this sprite.
                    unsafe { (rt.lease_release)(s.lease) };
                }
            }
        }
    }
}

/// cvr::hud::Frame: a slot's canvas and what it shows.
#[derive(Default)]
pub struct Frame {
    pub canvas: Option<ID3D12Resource>,
    pub stamp: u64,
    pub generation: u64,
    pub serial: u64,
    pub masked: bool,
    pub loot_visible: bool,
    /// No canvas: the channel shows nothing this frame (the snapshot's windows are empty).
    pub empty: bool,
    /// The producing queue's fence: the canvas is finished once it reaches `serial`. A reader on another queue reads it
    /// only after.
    pub fence: Option<ID3D12Fence>,
    pub windshield_map: bool,
    pub windshield_split: f32,
    pub hud_rect: [f32; 4],
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

/// Shared intermediate render targets (`raw` 5-mip + `blur` 4-mip + `blur_temp` 1-mip + RTV heap) reused across
/// every HUD channel and slot of matching `(device, width, height)`. All HUD captures execute sequentially on the
/// Present thread's single DIRECT command queue, so sharing intermediate scratch targets cuts HUD VRAM by ~50-60%
/// (including -175 MiB on Main HUD alone at 2648x2864) while keeping `HIGH` residency on the active working set.
struct Scratch {
    device_raw: usize,
    width: u32,
    height: u32,
    raw: ID3D12Resource,
    blur: ID3D12Resource,
    blur_temp: ID3D12Resource,
    rtv: ID3D12DescriptorHeap,
}
// SAFETY: D3D12 resources and descriptor heaps are free-threaded; recorded sequentially on one DIRECT queue.
unsafe impl Send for Scratch {}
unsafe impl Sync for Scratch {}

struct PendingScratch {
    device_raw: usize,
    width: u32,
    height: u32,
    result: Arc<Mutex<Option<Option<Scratch>>>>,
}

#[derive(Default)]
struct ScratchPool {
    entries: Vec<Arc<Scratch>>,
    pending: Option<PendingScratch>,
}

const MAX_SCRATCH_ENTRIES: usize = 4;
static SCRATCH_POOL: LazyLock<Mutex<ScratchPool>> = LazyLock::new(|| Mutex::new(ScratchPool::default()));

enum ScratchInit {
    Ready(Arc<Scratch>),
    Pending,
    Failed,
}

/// Items retired asynchronously off the Present thread on a `NORMAL`-priority reaper thread (never `BELOW_NORMAL`,
/// to avoid priority inversion on WDDM/D3D12Core internal locks).
#[allow(dead_code)]
enum RetiredItem {
    Resource(ID3D12Resource),
    Scratch(Arc<Scratch>),
}
// SAFETY: D3D12 COM objects are free-threaded and safe to Release from any thread once GPU fences pass.
unsafe impl Send for RetiredItem {}

struct ReaperState {
    queue: Mutex<VecDeque<RetiredItem>>,
    wake: Condvar,
    started: AtomicBool,
}
static HUD_REAPER: LazyLock<ReaperState> = LazyLock::new(|| ReaperState {
    queue: Mutex::new(VecDeque::new()),
    wake: Condvar::new(),
    started: AtomicBool::new(false),
});

fn retire_items(items: Vec<RetiredItem>) {
    if items.is_empty() {
        return;
    }
    if !HUD_REAPER.started.swap(true, AcqRel) {
        let res = std::thread::Builder::new()
            .name("cvr-hud-reaper".into())
            .spawn(|| loop {
                let item = {
                    let mut q = HUD_REAPER.queue.lock().unwrap_or_else(|e| e.into_inner());
                    while q.is_empty() {
                        q = HUD_REAPER.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                    q.pop_front()
                };
                drop(item);
                let more = !HUD_REAPER.queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                if more {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
        if res.is_err() {
            HUD_REAPER.started.store(false, Release);
            drop(items);
            return;
        }
    }
    let mut q = HUD_REAPER.queue.lock().unwrap_or_else(|e| e.into_inner());
    q.extend(items);
    HUD_REAPER.wake.notify_one();
}

/// Single persistent `NORMAL`-priority background worker for HUD texture creation and DXGI VRAM polling:
/// serializes `CreateCommittedResource` calls so a cold channel never spawns 3 concurrent WDDM allocation threads,
/// and keeps DXGI `QueryVideoMemoryInfo` completely off the Present thread.
enum WorkerJob {
    Canvas {
        device: SendDevice,
        width: u32,
        height: u32,
        high_priority: bool,
        result: Arc<Mutex<Option<Option<ID3D12Resource>>>>,
    },
    Scratch {
        device: SendDevice,
        width: u32,
        height: u32,
        result: Arc<Mutex<Option<Option<Scratch>>>>,
    },
    QueryVram {
        device: SendDevice,
    },
}

struct WorkerState {
    queue: Mutex<VecDeque<WorkerJob>>,
    wake: Condvar,
    started: AtomicBool,
    vram_poll_in_flight: AtomicBool,
    last_vram_poll_ms: AtomicU64,
}
static HUD_WORKER: LazyLock<WorkerState> = LazyLock::new(|| WorkerState {
    queue: Mutex::new(VecDeque::new()),
    wake: Condvar::new(),
    started: AtomicBool::new(false),
    vram_poll_in_flight: AtomicBool::new(false),
    last_vram_poll_ms: AtomicU64::new(0),
});

fn enqueue_worker(job: WorkerJob) -> bool {
    if !HUD_WORKER.started.swap(true, AcqRel) {
        let res = std::thread::Builder::new()
            .name("cvr-hud-worker".into())
            .spawn(|| {
                let mut cached_adapter: Option<(u64, IDXGIAdapter3)> = None;
                loop {
                    let job = {
                        let mut q = HUD_WORKER.queue.lock().unwrap_or_else(|e| e.into_inner());
                        while q.is_empty() {
                            q = HUD_WORKER.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        q.pop_front()
                    };
                    match job {
                        Some(WorkerJob::Canvas {
                            device,
                            width,
                            height,
                            high_priority,
                            result,
                        }) => {
                            let made = make_canvas(&device.0, width, height, high_priority);
                            *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
                        }
                        Some(WorkerJob::Scratch {
                            device,
                            width,
                            height,
                            result,
                        }) => {
                            let made = make_scratch(&device.0, width, height);
                            *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
                        }
                        Some(WorkerJob::QueryVram { device }) => {
                            query_and_update_vram_policy(&device.0, &mut cached_adapter);
                            HUD_WORKER.vram_poll_in_flight.store(false, Release);
                        }
                        None => {}
                    }
                }
            });
        if res.is_err() {
            HUD_WORKER.started.store(false, Release);
            return false;
        }
    }
    let mut q = HUD_WORKER.queue.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(job);
    HUD_WORKER.wake.notify_one();
    true
}

#[derive(Default)]
struct Slot {
    frame: Option<Arc<Frame>>,
    sources: Option<Arc<Snapshot>>,
    /// Keeps the shared scratch targets alive until this slot's GPU fence retires.
    scratch: Option<Arc<Scratch>>,
    allocator: Option<ID3D12CommandAllocator>,
    commands: Option<ID3D12GraphicsCommandList>,
    // One ring per fenced slot: sprites, mips, blur and native HUD style.
    blit: Blit,
    defaults: Option<ID3D12Resource>,
    default_data: usize,
    frame_constants: Option<ID3D12Resource>,
    hud_constants: Option<ID3D12Resource>,
    exposure: Option<ID3D12Resource>,
    fence_value: u64,
    pending: Option<PendingCanvas>,
}
#[derive(Default)]
struct Render {
    latest: Option<Arc<Frame>>,
    slots: [Slot; 3],
    fence: Option<ID3D12Fence>,
    device_owner: Option<ID3D12Device>,
    submitted: u64,
    /// When the channel last had something to show (GetTickCount64 ms; 0 never).
    last_content: u64,
}

const GIB: u64 = 1024 * 1024 * 1024;
const HIGH_VRAM_BUDGET_BYTES: u64 = 18 * GIB;
const MID_VRAM_BUDGET_BYTES: u64 = 10 * GIB;
const MID_LARGE_VRAM_BUDGET_BYTES: u64 = 13 * GIB;
const IDLE_RELEASE_NORMAL_MS: u64 = 20_000;
const IDLE_RELEASE_ELEVATED_MS: u64 = 5_000;
const IDLE_RELEASE_CRITICAL_MS: u64 = 1_000;
const VRAM_HYSTERESIS_MS: u64 = 5_000;
const VRAM_POLL_INTERVAL_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressureTier {
    Normal,
    Elevated,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetClass {
    Low,  // < 10 GiB (8 GB cards)
    Mid,  // 10..18 GiB (12-16 GB cards)
    High, // >= 18 GiB (24 GB+ cards)
}

/// Dynamic DXGI VRAM retention policy with 5-second hysteresis so auxiliary HUD canvases stay warm under normal
/// load (eliminating 0.3.0 cold-recreation stutters on 8/12/16 GB cards) while gracefully shedding idle slots
/// one at a time under genuine VRAM pressure.
#[derive(Clone, Copy, Debug)]
struct VramPolicy {
    budget_bytes: u64,
    usage_bytes: u64,
    tier: PressureTier,
    calm_since_ms: u64,
}

impl VramPolicy {
    const fn new() -> Self {
        Self {
            budget_bytes: 0,
            usage_bytes: 0,
            tier: PressureTier::Normal,
            calm_since_ms: 0,
        }
    }

    fn budget_class(&self) -> BudgetClass {
        if self.budget_bytes == 0 {
            // Before first DXGI query (or WARP with 0 budget): default to Mid/Normal.
            return BudgetClass::Mid;
        }
        if self.budget_bytes >= HIGH_VRAM_BUDGET_BYTES {
            BudgetClass::High
        } else if self.budget_bytes >= MID_VRAM_BUDGET_BYTES {
            BudgetClass::Mid
        } else {
            BudgetClass::Low
        }
    }

    fn update(&mut self, now_ms: u64, usage_bytes: u64, budget_bytes: u64) -> PressureTier {
        if budget_bytes == 0 {
            return self.tier;
        }
        self.usage_bytes = usage_bytes;
        self.budget_bytes = budget_bytes;
        let pct = (usage_bytes.saturating_mul(100)) / budget_bytes;
        if pct >= 92 {
            self.tier = PressureTier::Critical;
            self.calm_since_ms = 0;
            return self.tier;
        }
        if pct >= 85 {
            if self.tier == PressureTier::Normal {
                self.tier = PressureTier::Elevated;
                self.calm_since_ms = 0;
            } else if self.tier == PressureTier::Critical {
                // Critical -> Elevated only after 5 s continuously below 88%.
                if pct < 88 {
                    if self.calm_since_ms == 0 {
                        self.calm_since_ms = now_ms;
                    } else if now_ms.wrapping_sub(self.calm_since_ms) >= VRAM_HYSTERESIS_MS {
                        self.tier = PressureTier::Elevated;
                        self.calm_since_ms = 0;
                    }
                } else {
                    self.calm_since_ms = 0;
                }
            } else {
                self.calm_since_ms = 0;
            }
            return self.tier;
        }
        // pct < 85
        match self.tier {
            PressureTier::Normal => {
                self.calm_since_ms = 0;
            }
            PressureTier::Elevated => {
                if pct < 80 {
                    if self.calm_since_ms == 0 {
                        self.calm_since_ms = now_ms;
                    } else if now_ms.wrapping_sub(self.calm_since_ms) >= VRAM_HYSTERESIS_MS {
                        self.tier = PressureTier::Normal;
                        self.calm_since_ms = 0;
                    }
                } else {
                    self.calm_since_ms = 0;
                }
            }
            PressureTier::Critical => {
                if self.calm_since_ms == 0 {
                    self.calm_since_ms = now_ms;
                } else if now_ms.wrapping_sub(self.calm_since_ms) >= VRAM_HYSTERESIS_MS {
                    self.tier = if pct < 80 {
                        PressureTier::Normal
                    } else {
                        PressureTier::Elevated
                    };
                    self.calm_since_ms = 0;
                }
            }
        }
        self.tier
    }

    /// How many warm `Canvas` slots to keep after a channel goes idle.
    fn target_idle_slots(&self, channel: u32) -> usize {
        if channel == 0 || channel == VEHICLE_MINIMAP {
            return 3;
        }
        if self.tier == PressureTier::Critical {
            return 0;
        }
        match (self.budget_class(), self.tier) {
            (BudgetClass::High, PressureTier::Normal) => 3,
            (BudgetClass::High, PressureTier::Elevated) => match channel {
                INTERACTION => 3,
                SURVEILLANCE => 2,
                HIT_MARKER => 1,
                _ => 0,
            },
            (BudgetClass::Mid, PressureTier::Normal) => match channel {
                INTERACTION | SURVEILLANCE => 3,
                HIT_MARKER => {
                    if self.budget_bytes == 0 || self.budget_bytes >= MID_LARGE_VRAM_BUDGET_BYTES {
                        2
                    } else {
                        1
                    }
                }
                BASILISK => 0,
                _ => 0,
            },
            (BudgetClass::Mid, PressureTier::Elevated) => match channel {
                INTERACTION | SURVEILLANCE => 2,
                _ => 0,
            },
            (BudgetClass::Low, PressureTier::Normal) => match channel {
                INTERACTION | SURVEILLANCE => 2,
                _ => 0,
            },
            (BudgetClass::Low, PressureTier::Elevated) => match channel {
                INTERACTION | SURVEILLANCE => 1,
                _ => 0,
            },
            (_, PressureTier::Critical) => 0,
        }
    }

    /// How many active slots a channel should proactively warm up while actively rendering.
    fn target_active_slots(&self, channel: u32) -> usize {
        if channel == 0 || channel == VEHICLE_MINIMAP {
            return 3;
        }
        match (self.budget_class(), self.tier) {
            (_, PressureTier::Critical) => 2,
            (BudgetClass::Low, PressureTier::Elevated) => 2,
            (BudgetClass::Low, PressureTier::Normal) => 2,
            _ => 3,
        }
    }

    fn idle_release_delay_ms(&self) -> u64 {
        match self.tier {
            PressureTier::Normal => IDLE_RELEASE_NORMAL_MS,
            PressureTier::Elevated => IDLE_RELEASE_ELEVATED_MS,
            PressureTier::Critical => IDLE_RELEASE_CRITICAL_MS,
        }
    }
}

static VRAM_POLICY: Mutex<VramPolicy> = Mutex::new(VramPolicy::new());
/// Lock-free snapshot of `(tier, budget_bytes)` read on the Present hot path (0 mutex locks/frame).
static VRAM_POLICY_TIER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static VRAM_POLICY_BUDGET: AtomicU64 = AtomicU64::new(0);

fn current_vram_policy() -> VramPolicy {
    let tier = match VRAM_POLICY_TIER.load(Relaxed) {
        1 => PressureTier::Elevated,
        2 => PressureTier::Critical,
        _ => PressureTier::Normal,
    };
    VramPolicy {
        budget_bytes: VRAM_POLICY_BUDGET.load(Relaxed),
        usage_bytes: 0,
        tier,
        calm_since_ms: 0,
    }
}

fn query_and_update_vram_policy(
    device: &ID3D12Device,
    cached_adapter: &mut Option<(u64, IDXGIAdapter3)>,
) {
    // SAFETY: standard DXGI/D3D12 queries against the live adapter LUID (called on background worker only).
    // `CreateDXGIFactory1` + `EnumAdapterByLuid` runs ONCE per adapter LUID (never in the periodic poll loop)
    // so we never contend on the process-wide DXGI/Streamline factory lock during gameplay Presents.
    let sample = unsafe {
        let luid = device.GetAdapterLuid();
        let key = (luid.LowPart as u64) | ((luid.HighPart as u64) << 32);
        if cached_adapter.as_ref().map(|(k, _)| *k) != Some(key) {
            *cached_adapter = CreateDXGIFactory1::<IDXGIFactory4>()
                .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(luid))
                .ok()
                .map(|adapter| (key, adapter));
        }
        let Some((_, adapter)) = cached_adapter.as_ref() else {
            return;
        };
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        if adapter
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
            .is_err()
            || info.Budget == 0
        {
            return;
        }
        (info.CurrentUsage, info.Budget)
    };
    let mut policy = VRAM_POLICY.lock().unwrap_or_else(|e| e.into_inner());
    let prev = policy.tier;
    let next = policy.update(now(), sample.0, sample.1);
    VRAM_POLICY_BUDGET.store(policy.budget_bytes, Relaxed);
    VRAM_POLICY_TIER.store(
        match next {
            PressureTier::Normal => 0,
            PressureTier::Elevated => 1,
            PressureTier::Critical => 2,
        },
        Relaxed,
    );
    if next != prev {
        cvr_host::vlog!(
            "[hud-panel] VRAM pressure {:?} -> {:?} ({:.0}/{:.0} MiB)\n",
            prev,
            next,
            sample.0 as f64 / (1024.0 * 1024.0),
            sample.1 as f64 / (1024.0 * 1024.0)
        );
    }
}

/// Trigger a non-blocking off-Present DXGI VRAM poll at most once per second.
fn maybe_poll_vram(device: &ID3D12Device) {
    let t = now();
    let last = HUD_WORKER.last_vram_poll_ms.load(Relaxed);
    if last != 0 && t.wrapping_sub(last) < VRAM_POLL_INTERVAL_MS {
        return;
    }
    if HUD_WORKER.vram_poll_in_flight.swap(true, AcqRel) {
        return;
    }
    HUD_WORKER.last_vram_poll_ms.store(t, Relaxed);
    if !enqueue_worker(WorkerJob::QueryVram {
        device: SendDevice(device.clone()),
    }) {
        HUD_WORKER.vram_poll_in_flight.store(false, Release);
    }
}

/// Request HIGH residency priority on HUD panel render targets so WDDM VidMm keeps them in local VRAM rather than
/// demoting them over PCIe during native menus or streaming pressure.
fn set_hud_residency_high(device: &ID3D12Device, resources: &[&ID3D12Resource]) {
    let Ok(dev1) = device.cast::<ID3D12Device1>() else { return };
    let mut pageables: Vec<Option<ID3D12Pageable>> = Vec::with_capacity(resources.len());
    for r in resources {
        if let Ok(p) = (*r).cast::<ID3D12Pageable>() {
            pageables.push(Some(p));
        }
    }
    if pageables.is_empty() {
        return;
    }
    let priorities = vec![D3D12_RESIDENCY_PRIORITY_HIGH; pageables.len()];
    // SAFETY: valid device1, non-empty matching slices of live pageables and priorities.
    let _ = unsafe { dev1.SetResidencyPriority(pageables.len() as u32, pageables.as_ptr(), priorities.as_ptr()) };
}

fn count_ready_slots(r: &Render) -> usize {
    r.slots
        .iter()
        .filter(|s| s.frame.as_ref().is_some_and(|f| f.canvas.is_some()))
        .count()
}

/// ReleaseIdle: keeps Main (ch 0), VehicleMinimap (ch 5), and shared Scratch resident; trims excess idle auxiliary
/// `Canvas` slots gradually (at most 1 per tick) down to `VramPolicy::target_idle_slots`, handing retired `ID3D12Resource`s
/// to `retire_out` so `Release()` runs asynchronously off the Present thread and outside `p.render.lock()`.
fn release_idle(
    r: &mut Render,
    p: &Pipeline,
    channel: u32,
    policy: &VramPolicy,
    now_ms: u64,
    retire_out: &mut Vec<RetiredItem>,
) {
    let target = policy.target_idle_slots(channel);
    let ready = count_ready_slots(r);
    p.has_ready_slot.store(ready > 0, Release);
    if target >= 3 || ready <= target {
        if ready == 0 {
            r.last_content = 0;
        }
        return;
    }
    let delay = policy.idle_release_delay_ms();
    if r.last_content == 0 || now_ms.wrapping_sub(r.last_content) < delay {
        return;
    }
    // SAFETY: the channel's own fence.
    let completed = r
        .fence
        .as_ref()
        .map_or(u64::MAX, |f| unsafe { f.GetCompletedValue() });
    // Trim at most 1 excess slot per call (preferring oldest/highest index) for smooth gradual release.
    for slot in r.slots.iter_mut().rev() {
        let Some(frame) = slot.frame.as_ref() else {
            slot.pending = None;
            continue;
        };
        if frame.canvas.is_none() {
            continue;
        }
        if slot.fence_value > completed || Arc::strong_count(frame) != 1 {
            continue;
        }
        if let Some(mut old_frame) = slot.frame.take() {
            if let Some(inner) = Arc::get_mut(&mut old_frame) {
                if let Some(canvas) = inner.canvas.take() {
                    retire_out.push(RetiredItem::Resource(canvas));
                    CyberpunkVR_HudCanvasReleased.fetch_add(1, Relaxed);
                }
            }
        }
        if let Some(sc) = slot.scratch.take() {
            if Arc::strong_count(&sc) == 1 {
                retire_out.push(RetiredItem::Scratch(sc));
            }
        }
        slot.pending = None;
        break;
    }
    let remaining = count_ready_slots(r);
    p.has_ready_slot.store(remaining > 0, Release);
    if remaining <= target {
        if remaining == 0 {
            r.last_content = 0;
            // Channel has 0 ready canvas slots left: do not keep native widgets masked into a blank void.
            p.primed.store(false, Release);
        }
    }
}
// SAFETY: D3D12 objects are free-threaded; the render state is used under its lock.
unsafe impl Send for Render {}
struct Pipeline {
    snapshot: Mutex<Option<Arc<Snapshot>>>,
    render: Mutex<Render>,
    consumer_stamp: AtomicU64,
    /// NO FLAT COPY FIRST: a consumer that has shown its channel stays primed while it keeps answering (within a
    /// second) and still has at least one ready canvas slot, so the native slots stay masked between two images
    /// (2026-11-14) without hiding the HUD indefinitely when a channel was evicted under critical VRAM pressure.
    primed: AtomicBool,
    has_ready_slot: AtomicBool,
    consumer_seen: AtomicU64,
}
static PIPELINES: LazyLock<[Pipeline; CHANNELS]> = LazyLock::new(|| {
    core::array::from_fn(|_| Pipeline {
        snapshot: Mutex::new(None),
        render: Mutex::new(Render::default()),
        consumer_stamp: AtomicU64::new(0),
        primed: AtomicBool::new(false),
        has_ready_slot: AtomicBool::new(false),
        consumer_seen: AtomicU64::new(0),
    })
});
fn pipeline(channel: u32) -> Option<&'static Pipeline> {
    PIPELINES.get(channel as usize)
}

fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
    mip: u32,
) {
    let b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed interface pointer, not released by the barrier.
                pResource: unsafe { core::mem::transmute_copy(resource) },
                Subresource: mip,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    };
    // SAFETY: a recording list.
    unsafe { list.ResourceBarrier(&[b]) };
}

/// ColorBlit::HudParams' defaults (the engine's values read out of its b6 buffer).
fn hud_defaults() -> [f32; HUD_PARAMS] {
    [
        0.009017, 0.084242, // curvature
        0.0008, 0.0008, // shadowUV
        -0.0050, -0.0025, // mipOffset1
        -0.0108, -0.0068, // mipOffset2
        -0.0126, -0.0073, // mipOffset4
        0.08, 0.07, 0.06,   // glowWeight1, 2, 4
        0.0001, // aberration
        2.0,    // hudGain
        1.0,    // glowGain
        1.0,    // shadowStrength
        0.65,   // bloomGain
        1.8,    // bloomLod
        0.036,  // shadowMip
        0.0,    // time
        1.0,    // flicker
        0.0, 0.0, // targetW, targetH
        0.0, // debugMode
        0.0, // hudShiftU
        0.0, // layerOnly
        1.0, 1.0, 1.0, // panelBrightness, panelShadow, panelGlow
        0.0, // panelEngineCurve
        0.0, 1.0, // windshieldMap, windshieldSplit
    ]
}
const LAYER_ONLY: usize = 26;
const PANEL_BRIGHTNESS: usize = 27;
const PANEL_SHADOW: usize = 28;
const PANEL_GLOW: usize = 29;
const PANEL_ENGINE_CURVE: usize = 30;
const WINDSHIELD_MAP: usize = 31;
const WINDSHIELD_SPLIT: usize = 32;

/// THE PANEL IS FLAT. The engine bends its HUD as if on a curved visor (a barrel warp, strongest in the corners); on a
/// flat panel in a headset that tilts every corner element 5 to 9 degrees alike in both eyes: a crooked HUD
/// (2026-11-14). 1 bends the panel with the engine's values again.
#[no_mangle]
pub static mut CyberpunkVR_HudPanelCurve: i32 = 0;

unsafe fn committed(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
) -> Option<ID3D12Resource> {
    let properties = D3D12_HEAP_PROPERTIES {
        Type: heap,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    device
        .CreateCommittedResource(
            &properties,
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            clear.map(|c| c as *const _),
            &mut out,
        )
        .ok()?;
    out
}

/// Ensure a slot's lightweight non-texture D3D12 infrastructure (1 KB upload defaults, command allocator,
/// command list, and Blit descriptor ring for `width` x `height`).
unsafe fn ensure_slot_infra(
    slot: &mut Slot,
    device: &ID3D12Device,
    width: u32,
    height: u32,
) -> bool {
    if slot.defaults.is_none() {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1024,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let Some(defaults) = committed(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            &desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
        ) else {
            return false;
        };
        let mut mapped: *mut c_void = core::ptr::null_mut();
        if defaults.Map(0, None, Some(&mut mapped)).is_err() {
            slot.defaults = Some(defaults);
            return false;
        }
        core::ptr::write_bytes(mapped as *mut u8, 0, 1024);
        *(mapped as *mut f32).add(6) = 1.0;
        slot.default_data = mapped as usize;
        slot.defaults = Some(defaults);
    } else if slot.default_data == 0 {
        let mut mapped: *mut c_void = core::ptr::null_mut();
        if slot
            .defaults
            .as_ref()
            .is_some_and(|d| d.Map(0, None, Some(&mut mapped)).is_err())
        {
            return false;
        }
        core::ptr::write_bytes(mapped as *mut u8, 0, 1024);
        *(mapped as *mut f32).add(6) = 1.0;
        slot.default_data = mapped as usize;
    }
    if slot.allocator.is_none() {
        match device
            .CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        {
            Ok(a) => slot.allocator = Some(a),
            Err(_) => return false,
        }
    }
    if slot.commands.is_none() {
        let Some(allocator) = slot.allocator.as_ref() else {
            return false;
        };
        match device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            allocator,
            None,
        ) {
            Ok(l) => {
                let _ = l.Close();
                slot.commands = Some(l);
            }
            Err(_) => return false,
        }
    }
    slot.blit
        .ensure(device, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, width, height)
}

/// True if `slot` already owns a live `Canvas` matching `width` x `height`.
unsafe fn slot_canvas_matches(slot: &Slot, width: u32, height: u32) -> bool {
    slot.frame
        .as_ref()
        .and_then(|f| f.canvas.as_ref())
        .is_some_and(|c| {
            let d = c.GetDesc();
            d.Width == width as u64 && d.Height == height
        })
}

/// Retire any existing `Canvas` on `slot` into `retire_out` (off Present thread / outside lock).
fn detach_slot_canvas(slot: &mut Slot, retire_out: &mut Vec<RetiredItem>) {
    if let Some(mut old_frame) = slot.frame.take() {
        if let Some(inner) = Arc::get_mut(&mut old_frame) {
            if let Some(canvas) = inner.canvas.take() {
                retire_out.push(RetiredItem::Resource(canvas));
            }
        }
    }
}

/// Harvest a completed background `PendingCanvas` job into `slot` (returns `Some(true)` if ready,
/// `Some(false)` if creation failed, `None` if no completed job was ready to harvest).
unsafe fn harvest_slot_canvas(
    slot: &mut Slot,
    device: &ID3D12Device,
    width: u32,
    height: u32,
    retire_out: &mut Vec<RetiredItem>,
) -> Option<bool> {
    let matches = slot
        .pending
        .as_ref()
        .is_some_and(|p| p.width == width && p.height == height);
    if !matches {
        return None;
    }
    let done = slot
        .pending
        .as_ref()
        .and_then(|p| p.result.lock().unwrap_or_else(|e| e.into_inner()).take())?;
    slot.pending = None;
    let Some(canvas) = done else {
        return Some(false);
    };
    detach_slot_canvas(slot, retire_out);
    if !ensure_slot_infra(slot, device, width, height) {
        retire_out.push(RetiredItem::Resource(canvas));
        return Some(false);
    }
    slot.frame = Some(Arc::new(Frame {
        canvas: Some(canvas),
        ..Default::default()
    }));
    Some(true)
}

/// Enqueue a single serialized background `Canvas` creation job on `HUD_WORKER` for `slot`.
unsafe fn kick_slot_canvas(
    slot: &mut Slot,
    device: &ID3D12Device,
    width: u32,
    height: u32,
    high_priority: bool,
    retire_out: &mut Vec<RetiredItem>,
) -> Init {
    if slot
        .pending
        .as_ref()
        .is_some_and(|p| p.width == width && p.height == height)
    {
        return Init::Pending;
    }
    detach_slot_canvas(slot, retire_out);
    let cell: Arc<Mutex<Option<Option<ID3D12Resource>>>> = Arc::new(Mutex::new(None));
    slot.pending = Some(PendingCanvas {
        width,
        height,
        result: cell.clone(),
    });
    if enqueue_worker(WorkerJob::Canvas {
        device: SendDevice(device.clone()),
        width,
        height,
        high_priority,
        result: cell,
    }) {
        return Init::Pending;
    }
    // Fallback if worker thread could not start: create synchronously.
    slot.pending = None;
    let Some(canvas) = make_canvas(device, width, height, high_priority) else {
        return Init::Failed;
    };
    if !ensure_slot_infra(slot, device, width, height) {
        retire_out.push(RetiredItem::Resource(canvas));
        return Init::Failed;
    }
    slot.frame = Some(Arc::new(Frame {
        canvas: Some(canvas),
        ..Default::default()
    }));
    Init::Ready
}

/// Acquire or asynchronously create the shared `Scratch` (`raw + blur + blur_temp + rtv`) for `(device, width, height)`.
fn acquire_scratch(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    retire_out: &mut Vec<RetiredItem>,
) -> ScratchInit {
    let device_raw = device.as_raw() as usize;
    let mut pool = SCRATCH_POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = pool
        .entries
        .iter()
        .find(|s| s.device_raw == device_raw && s.width == width && s.height == height)
    {
        return ScratchInit::Ready(existing.clone());
    }
    if let Some(p) = pool
        .pending
        .as_ref()
        .filter(|p| p.device_raw == device_raw && p.width == width && p.height == height)
    {
        let done = p.result.lock().unwrap_or_else(|e| e.into_inner()).take();
        match done {
            None => return ScratchInit::Pending,
            Some(None) => {
                pool.pending = None;
                return ScratchInit::Failed;
            }
            Some(Some(scratch)) => {
                pool.pending = None;
                let arc = Arc::new(scratch);
                pool.entries.push(arc.clone());
                while pool.entries.len() > MAX_SCRATCH_ENTRIES {
                    if let Some(pos) = pool
                        .entries
                        .iter()
                        .position(|s| Arc::strong_count(s) == 1 && !Arc::ptr_eq(s, &arc))
                    {
                        retire_out.push(RetiredItem::Scratch(pool.entries.remove(pos)));
                    } else {
                        break;
                    }
                }
                return ScratchInit::Ready(arc);
            }
        }
    }
    // Kick off a single background scratch creation on the serialized worker.
    let cell: Arc<Mutex<Option<Option<Scratch>>>> = Arc::new(Mutex::new(None));
    pool.pending = Some(PendingScratch {
        device_raw,
        width,
        height,
        result: cell.clone(),
    });
    if enqueue_worker(WorkerJob::Scratch {
        device: SendDevice(device.clone()),
        width,
        height,
        result: cell,
    }) {
        return ScratchInit::Pending;
    }
    pool.pending = None;
    let Some(scratch) = make_scratch(device, width, height) else {
        return ScratchInit::Failed;
    };
    let arc = Arc::new(scratch);
    pool.entries.push(arc.clone());
    ScratchInit::Ready(arc)
}

/// The device handed to the texture worker (free-threaded).
struct SendDevice(ID3D12Device);
// SAFETY: ID3D12Device is free-threaded.
unsafe impl Send for SendDevice {}
/// A worker making a single slot's `Canvas` texture for `width` x `height`.
struct PendingCanvas {
    width: u32,
    height: u32,
    result: Arc<Mutex<Option<Option<ID3D12Resource>>>>,
}
/// The slot's state after init attempt: ready to record, still being made, or unusable.
#[derive(PartialEq, Eq)]
enum Init {
    Ready,
    Pending,
    Failed,
}
/// Create one slot's `Canvas` texture (4 mips, ~40 MiB at 2648x2864 — 60% smaller than creating all 4 per slot).
fn make_canvas(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    high_priority: bool,
) -> Option<ID3D12Resource> {
    let span = cvr_host::hitch::start();
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width as u64,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: CANVAS_MIPS,
        Format: DXGI_FORMAT_R8G8B8A8_TYPELESS,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let clear = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
    };
    // SAFETY: the live device and our description.
    unsafe {
        let canvas = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &desc,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            Some(&clear),
        )?;
        let _ = canvas.SetName(w!("CyberpunkVR HUD canvas"));
        if high_priority {
            set_hud_residency_high(device, &[&canvas]);
        }
        CyberpunkVR_HudCanvasCreated.fetch_add(1, Relaxed);
        cvr_host::hitch::end(span, 0.0, || {
            format!("HUD panel canvas made off Present for {width}x{height}")
        });
        Some(canvas)
    }
}

/// Create the shared intermediate `Scratch` textures (`raw` 5-mip + `blur` 4-mip + `blur_temp` 1-mip + RTV heap),
/// always tagged with `HIGH` residency because Main HUD and VehicleMinimap render through it every frame.
fn make_scratch(device: &ID3D12Device, width: u32, height: u32) -> Option<Scratch> {
    let span = cvr_host::hitch::start();
    let mut desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width as u64,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 5,
        Format: DXGI_FORMAT_R8G8B8A8_TYPELESS,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let clear = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
    };
    let rtv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
        NumDescriptors: 1,
        ..Default::default()
    };
    let rtv_view = D3D12_RENDER_TARGET_VIEW_DESC {
        Format: clear.Format,
        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_RTV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    // SAFETY: the live device and our descriptions.
    unsafe {
        let raw = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &desc,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            Some(&clear),
        )?;
        let _ = raw.SetName(w!("CyberpunkVR HUD shared raw"));
        desc.Width = (width as u64 / 2).max(1);
        desc.Height = (height / 2).max(1);
        desc.MipLevels = 4;
        let blur = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &desc,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            Some(&clear),
        )?;
        let _ = blur.SetName(w!("CyberpunkVR HUD shared blur"));
        desc.MipLevels = 1;
        let blur_temp = committed(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            &desc,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            Some(&clear),
        )?;
        let _ = blur_temp.SetName(w!("CyberpunkVR HUD shared blur_temp"));
        let rtv = device
            .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&rtv_desc)
            .ok()?;
        device.CreateRenderTargetView(&raw, Some(&rtv_view), rtv.GetCPUDescriptorHandleForHeapStart());
        set_hud_residency_high(device, &[&raw, &blur, &blur_temp]);
        CyberpunkVR_HudScratchCreated.fetch_add(1, Relaxed);
        cvr_host::hitch::end(span, 0.0, || {
            format!("HUD shared scratch textures made off Present for {width}x{height}")
        });
        Some(Scratch {
            device_raw: device.as_raw() as usize,
            width,
            height,
            raw,
            blur,
            blur_temp,
            rtv,
        })
    }
}

/// Publish: the channel's newest snapshot (the HUD natives', once per update); its leases are Rust's from here on.
///
/// # Safety
/// `view` is null or a snapshot whose `count` sprites are readable; each lease is handed over once.
#[no_mangle]
pub unsafe extern "C" fn cvr_hud_panel_publish(view: *const SnapshotView, channel: u32) {
    let Some(p) = pipeline(channel) else { return };
    let value = view.as_ref().map(|v| {
        Arc::new(Snapshot {
            width: v.width,
            height: v.height,
            stamp: v.stamp,
            generation: v.generation,
            masked: v.masked,
            loot_visible: v.loot_visible,
            empty_content: v.empty_content,
            sprites: if v.sprites.is_null() {
                Vec::new()
            } else {
                core::slice::from_raw_parts(v.sprites, v.count).to_vec()
            },
            windshield_map: v.windshield_map,
            windshield_split: v.windshield_split,
            hud_rect: v.hud_rect,
        })
    });
    let previous = {
        let mut s = p.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        core::mem::replace(&mut *s, value)
    };
    drop(previous);
}
/// ConsumerReady: the frame's drawer acknowledged the channel within 300 ms.
#[no_mangle]
pub extern "C" fn cvr_hud_panel_consumer_ready(channel: u32) -> bool {
    pipeline(channel).is_some_and(|p| {
        let stamp = p.consumer_stamp.load(Acquire);
        stamp != 0 && now().wrapping_sub(stamp) < 300
    })
}
/// SetConsumerReady: a yes primes the consumer and refreshes its liveness timestamp; a no clears readiness
/// and only keeps `consumer_seen` alive while the channel still holds a warm ready canvas slot (preserving
/// NO FLAT COPY FIRST across menus and 1-frame hitches, without masking an evicted channel indefinitely).
#[no_mangle]
pub extern "C" fn cvr_hud_panel_set_consumer_ready(ready: bool, channel: u32) {
    if let Some(p) = pipeline(channel) {
        let t = now();
        p.consumer_stamp.store(if ready { t } else { 0 }, Release);
        if ready {
            p.consumer_seen.store(t, Release);
            p.primed.store(true, Release);
        } else if p.has_ready_slot.load(Acquire) {
            p.consumer_seen.store(t, Release);
        } else {
            p.primed.store(false, Release);
        }
    }
}
/// ConsumerPrimed: it has shown the channel, is still answering, and still holds at least one ready canvas slot.
#[no_mangle]
pub extern "C" fn cvr_hud_panel_consumer_primed(channel: u32) -> bool {
    pipeline(channel).is_some_and(|p| {
        let seen = p.consumer_seen.load(Acquire);
        p.primed.load(Acquire)
            && p.has_ready_slot.load(Acquire)
            && seen != 0
            && now().wrapping_sub(seen) < 1000
    })
}
/// The frames the channel is in are still shown while the game makes no new one: a primed channel stays so.
pub fn consumer_alive(channel: u32) {
    if let Some(p) = pipeline(channel) {
        if p.primed.load(Acquire) && p.has_ready_slot.load(Acquire) {
            p.consumer_seen.store(now(), Release);
        }
    }
}
/// DropConsumer: a consumer that cannot show the channel at all (switched off, another device): the game's own slots come
/// back.
#[no_mangle]
pub extern "C" fn cvr_hud_panel_drop_consumer(channel: u32) {
    if let Some(p) = pipeline(channel) {
        p.primed.store(false, Release);
        p.consumer_stamp.store(0, Release);
    }
}
/// MaskNative: the native slots are hidden while the consumer is ready or primed.
pub fn mask_native(channel: u32) -> bool {
    cvr_hud_panel_consumer_ready(channel) || cvr_hud_panel_consumer_primed(channel)
}

/// Capture: the channel's newest snapshot drawn into a free slot on `queue` and published as its latest frame.
/// `style` is the panel's brightness, shadow and glow (xr_hud_brightness, xr_hud_shadow, xr_hud_glow).
///
/// # Safety
/// `device` and `queue` are live or null.
struct RecordedCapture {
    cmd: ID3D12CommandList,
    fence: ID3D12Fence,
    fence_value: u64,
    profile: Option<Arc<stage_profile::Batch>>,
}

/// Submit one or more recorded HUD channel captures in a single `ExecuteCommandLists` call on `queue`,
/// preserving strict sequential execution order on the shared `Scratch` textures while collapsing
/// multiple active channels into one WDDM kernel submit.
unsafe fn submit_recorded(queue: &ID3D12CommandQueue, recorded: &[RecordedCapture]) {
    if recorded.is_empty() {
        return;
    }
    let mut cmds: [Option<ID3D12CommandList>; CHANNELS] = Default::default();
    let count = recorded.len().min(CHANNELS);
    for i in 0..count {
        cmds[i] = Some(recorded[i].cmd.clone());
    }
    // SAFETY: valid live queue and closed direct command lists.
    unsafe { queue.ExecuteCommandLists(&cmds[..count]) };
    for rec in &recorded[..count] {
        // SAFETY: valid live queue and per-channel fence.
        if unsafe { queue.Signal(&rec.fence, rec.fence_value) }.is_ok() {
            if let Some(b) = rec.profile.as_ref() {
                stage_profile::submitted(b, queue, &rec.fence, rec.fence_value);
            }
        }
    }
}

unsafe fn record_channel(
    device: &ID3D12Device,
    channel: u32,
    style: [f32; 3],
    policy: &VramPolicy,
    now_ms: u64,
) -> Option<RecordedCapture> {
    let p = pipeline(channel)?;
    let source = p.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut retire_out: Vec<RetiredItem> = Vec::new();
    let result = {
        let mut guard = p.render.lock().unwrap_or_else(|e| e.into_inner());
        let r = &mut *guard;
        // Retire GPU-completed transient bindings (source leases, scratch ref, constants) before any early return.
        if let Some(fence) = r.fence.as_ref() {
            let completed = fence.GetCompletedValue();
            for slot in r.slots.iter_mut() {
                if slot.fence_value != 0 && slot.fence_value <= completed {
                    slot.sources = None;
                    if let Some(sc) = slot.scratch.take() {
                        if Arc::strong_count(&sc) == 1 {
                            retire_out.push(RetiredItem::Scratch(sc));
                        }
                    }
                    slot.frame_constants = None;
                    slot.hud_constants = None;
                    slot.exposure = None;
                }
            }
        }
        if let Some(s) = source
            .as_ref()
            .filter(|s| s.sprites.is_empty() && s.empty_content && now_ms.wrapping_sub(s.stamp) <= 300)
        {
            // Nothing visible in the channel: publish an empty frame instead of building a canvas of zeros.
            r.latest = Some(Arc::new(Frame {
                empty: true,
                stamp: s.stamp,
                generation: s.generation,
                masked: s.masked,
                loot_visible: s.loot_visible,
                ..Default::default()
            }));
            release_idle(r, p, channel, policy, now_ms, &mut retire_out);
            None
        } else if let Some(source) =
            source.filter(|s| !s.sprites.is_empty() && now_ms.wrapping_sub(s.stamp) <= 300)
        {
            r.last_content = now_ms;
            if r.fence.is_none() {
                match device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) {
                    Ok(f) => r.fence = Some(f),
                    Err(_) => {
                        drop(guard);
                        retire_items(retire_out);
                        return None;
                    }
                }
                r.device_owner = Some(device.clone());
            }
            if r.device_owner.as_ref().map(|d| d.as_raw()) != Some(device.as_raw()) {
                cvr_hud_panel_drop_consumer(channel);
                drop(guard);
                retire_items(retire_out);
                return None;
            }
            let Some(fence) = r.fence.clone() else {
                drop(guard);
                retire_items(retire_out);
                return None;
            };
            let completed = fence.GetCompletedValue();
            let high_priority = channel == 0 || channel == VEHICLE_MINIMAP;
            let desired_active = policy.target_active_slots(channel);

            // Pass 1: Harvest any finished background canvas jobs on free slots.
            for slot in r.slots.iter_mut() {
                let is_free = slot.fence_value <= completed
                    && slot
                        .frame
                        .as_ref()
                        .is_none_or(|f| Arc::strong_count(f) == 1);
                if !is_free {
                    continue;
                }
                if let Some(false) =
                    harvest_slot_canvas(slot, device, source.width, source.height, &mut retire_out)
                {
                    cvr_hud_panel_drop_consumer(channel);
                    drop(guard);
                    retire_items(retire_out);
                    return None;
                }
            }
            p.has_ready_slot.store(count_ready_slots(r) > 0, Release);

            // Acquire the shared Scratch (`raw + blur + blur_temp + rtv`) for this size.
            let scratch = match acquire_scratch(device, source.width, source.height, &mut retire_out) {
                ScratchInit::Ready(sc) => sc,
                ScratchInit::Pending => {
                    // Pipeline slot 0's Canvas right behind Scratch on the serialized worker so both are ready together.
                    let has_any_ready = r
                        .slots
                        .iter()
                        .any(|s| slot_canvas_matches(s, source.width, source.height));
                    let has_pending = r.slots.iter().any(|s| s.pending.is_some());
                    if !has_any_ready && !has_pending {
                        if let Some(free_slot) = r.slots.iter_mut().find(|s| {
                            s.fence_value <= completed
                                && s.frame.as_ref().is_none_or(|f| Arc::strong_count(f) == 1)
                        }) {
                            let _ = kick_slot_canvas(
                                free_slot,
                                device,
                                source.width,
                                source.height,
                                high_priority,
                                &mut retire_out,
                            );
                        }
                    }
                    CyberpunkVR_HudPendingSkips.fetch_add(1, Relaxed);
                    drop(guard);
                    retire_items(retire_out);
                    return None;
                }
                ScratchInit::Failed => {
                    cvr_hud_panel_drop_consumer(channel);
                    drop(guard);
                    retire_items(retire_out);
                    return None;
                }
            };

            // Pass 2: Pick an already-ready free slot of matching size.
            let mut chosen_idx: Option<usize> = None;
            let mut ready_matching = 0usize;
            let mut pending_matching = 0usize;
            let mut first_unready_free: Option<usize> = None;
            for (idx, slot) in r.slots.iter().enumerate() {
                let matches = slot_canvas_matches(slot, source.width, source.height);
                if matches {
                    ready_matching += 1;
                }
                if slot
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.width == source.width && p.height == source.height)
                {
                    pending_matching += 1;
                }
                let is_free = slot.fence_value <= completed
                    && slot
                        .frame
                        .as_ref()
                        .is_none_or(|f| Arc::strong_count(f) == 1);
                if is_free {
                    if matches && chosen_idx.is_none() {
                        chosen_idx = Some(idx);
                    } else if !matches && first_unready_free.is_none() {
                        first_unready_free = Some(idx);
                    }
                }
            }

            // Proactively warm up at most 1 additional slot in the background (never 3 threads at once!).
            if pending_matching == 0 && ready_matching < desired_active {
                if let Some(warm_idx) = first_unready_free {
                    let res = kick_slot_canvas(
                        &mut r.slots[warm_idx],
                        device,
                        source.width,
                        source.height,
                        high_priority,
                        &mut retire_out,
                    );
                    if res == Init::Ready && chosen_idx.is_none() {
                        chosen_idx = Some(warm_idx);
                    } else if res == Init::Failed && chosen_idx.is_none() {
                        cvr_hud_panel_drop_consumer(channel);
                        drop(guard);
                        retire_items(retire_out);
                        return None;
                    }
                }
            }

            let Some(chosen_idx) = chosen_idx else {
                p.has_ready_slot.store(count_ready_slots(r) > 0, Release);
                CyberpunkVR_HudPendingSkips.fetch_add(1, Relaxed);
                drop(guard);
                retire_items(retire_out);
                return None;
            };

            let Render {
                latest,
                slots,
                submitted,
                ..
            } = r;
            let slot = &mut slots[chosen_idx];
            slot.sources = None;
            slot.frame_constants = None;
            slot.hud_constants = None;
            slot.exposure = None;
            if !ensure_slot_infra(slot, device, source.width, source.height) {
                cvr_hud_panel_drop_consumer(channel);
                drop(guard);
                retire_items(retire_out);
                return None;
            }
            let (Some(allocator), Some(cmd)) = (slot.allocator.clone(), slot.commands.clone()) else {
                drop(guard);
                retire_items(retire_out);
                return None;
            };
            if allocator.Reset().is_err() || cmd.Reset(&allocator, None).is_err() {
                drop(guard);
                retire_items(retire_out);
                return None;
            }
            let Some(canvas) = slot.frame.as_ref().and_then(|f| f.canvas.clone()) else {
                drop(guard);
                retire_items(retire_out);
                return None;
            };
            let raw = &scratch.raw;
            let blur = &scratch.blur;
            let blur_temp = &scratch.blur_temp;
            let rtv = &scratch.rtv;
            let profile = stage_profile::begin(&cmd);
            let scope = |stage: u32| {
                profile
                    .as_ref()
                    .and_then(|b| stage_profile::scope_begin(b, stage))
            };
            let end = |index: Option<usize>| {
                if let (Some(b), Some(i)) = (profile.as_ref(), index) {
                    stage_profile::scope_end(b, i);
                }
            };
            let psr = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
            let mut ok = true;
            {
                let sprites = scope(STAGE_HUD_SPRITES);
                transition(&cmd, raw, psr, rt, 0);
                cmd.ClearRenderTargetView(rtv.GetCPUDescriptorHandleForHeapStart(), &[0.0; 4], None);
                for sprite in &source.sprites {
                    // Native separate-window textures rest in PIXEL|NON_PIXEL_SHADER_RESOURCE. Sampling needs no
                    // transition and leaves the game's resource-state tracker intact.
                    let resource = ID3D12Resource::from_raw_borrowed(&sprite.resource);
                    ok &= resource.is_some_and(|src| {
                        slot.blit.record_overlay(
                            &cmd,
                            src,
                            raw,
                            0,
                            true,
                            [sprite.x, sprite.y],
                            [sprite.width, sprite.height],
                            Some(sprite.tint),
                            0,
                            0,
                            0,
                            0.0,
                        )
                    });
                }
                transition(&cmd, raw, rt, psr, 0);
                end(sprites);
            }
            let need_blur = !source.windshield_map && (style[1] > 0.0 || style[2] > 0.0);
            let need_glow = !source.windshield_map && style[2] > 0.0;
            if need_blur {
                let blurring = scope(STAGE_HUD_BLUR);
                let mut pass = |src: &ID3D12Resource,
                                src_mip: u32,
                                dst: &ID3D12Resource,
                                dst_mip: u32,
                                axis: i32| {
                    let d = dst.GetDesc();
                    transition(&cmd, dst, psr, rt, dst_mip);
                    ok &= slot.blit.record_overlay(
                        &cmd,
                        src,
                        dst,
                        4,
                        true,
                        [0.0, 0.0],
                        [
                            (d.Width >> dst_mip).max(1) as f32,
                            (d.Height >> dst_mip).max(1) as f32,
                        ],
                        None,
                        src_mip,
                        dst_mip,
                        axis,
                        0.0,
                    );
                    transition(&cmd, dst, rt, psr, dst_mip);
                };
                // Mip 1 feeds the separable blur for shadow; mips 2..4 of `raw` and mips 1..3 of `blur`
                // are only sampled when `panelGlow > 0` (glow G1/G2/G4 and wide bloom halo).
                let raw_mips = if need_glow { 5 } else { 2 };
                for mip in 1..raw_mips {
                    pass(raw, mip - 1, raw, mip, 0);
                }
                pass(raw, 1, blur_temp, 0, 1);
                pass(blur_temp, 0, blur, 0, 2);
                if need_glow {
                    for mip in 1..4 {
                        pass(blur, mip - 1, blur, mip, 0);
                    }
                }
                end(blurring);
            }
            {
                let styling = scope(STAGE_HUD_STYLE);
                transition(&cmd, &canvas, psr, rt, 0);
                let held = |f: Option<unsafe extern "C" fn() -> *mut c_void>| {
                    f.and_then(|f| {
                        let p = f();
                        ID3D12Resource::from_raw_borrowed(&p).cloned()
                    })
                };
                let rt_ = runtime();
                slot.frame_constants = held(rt_.map(|r| r.frame_constants));
                slot.hud_constants = held(rt_.map(|r| r.hud_constants));
                slot.exposure = held(rt_.map(|r| r.exposure));
                // Defaults remain immutable while this slot is in flight. A missing optional native buffer cannot prevent
                // the HUD from appearing after a cold start.
                if slot.default_data != 0 {
                    *(slot.default_data as *mut f32) = (now_ms % 100000) as f32 * 0.001;
                }
                let mut params = hud_defaults();
                params[LAYER_ONLY] = 1.0;
                let curvature = rt_
                    .and_then(|r| r.curvature.as_ref())
                    .map(|c| core::ptr::read_volatile(c))
                    .unwrap_or([0.0; 2]);
                if core::ptr::read_volatile(&raw const CyberpunkVR_HudPanelCurve) != 0 && curvature[1] != 0.0 {
                    params[0] = curvature[0];
                    params[1] = curvature[1];
                    params[PANEL_ENGINE_CURVE] = 1.0;
                }
                params[WINDSHIELD_MAP] = if source.windshield_map { 1.0 } else { 0.0 };
                params[WINDSHIELD_SPLIT] = source.windshield_split;
                params[PANEL_BRIGHTNESS] = style[0];
                params[PANEL_SHADOW] = style[1];
                params[PANEL_GLOW] = style[2];
                let defaults = slot.defaults.clone();
                let pick = |r: &Option<ID3D12Resource>| r.clone().or_else(|| defaults.clone());
                match (
                    pick(&slot.exposure),
                    pick(&slot.frame_constants),
                    pick(&slot.hud_constants),
                ) {
                    (Some(e), Some(f), Some(h)) => {
                        ok &= slot.blit.record_hud_composite(
                            &cmd, raw, raw, blur, &e, &f, &h, &canvas, &params,
                        );
                    }
                    _ => ok = false,
                }
                transition(&cmd, &canvas, rt, psr, 0);
                for mip in 1..CANVAS_MIPS as u32 {
                    transition(&cmd, &canvas, psr, rt, mip);
                    ok &= slot.blit.record_overlay(
                        &cmd,
                        &canvas,
                        &canvas,
                        4,
                        true,
                        [0.0, 0.0],
                        [(source.width >> mip).max(1) as f32, (source.height >> mip).max(1) as f32],
                        None,
                        mip - 1,
                        mip,
                        0,
                        0.0,
                    );
                    transition(&cmd, &canvas, rt, psr, mip);
                }
                end(styling);
            }
            if cmd.Close().is_err() {
                drop(guard);
                retire_items(retire_out);
                return None;
            }
            *submitted += 1;
            let fence_value = *submitted;
            slot.fence_value = fence_value;
            slot.sources = Some(source.clone());
            slot.scratch = Some(scratch);
            if let Some(frame) = slot.frame.as_mut().and_then(Arc::get_mut) {
                frame.stamp = source.stamp;
                frame.generation = source.generation;
                frame.serial = fence_value;
                frame.masked = source.masked;
                frame.loot_visible = source.loot_visible;
                frame.fence = Some(fence.clone());
                frame.hud_rect = source.hud_rect;
                frame.windshield_map = source.windshield_map;
                frame.windshield_split = source.windshield_split;
            }
            p.has_ready_slot.store(true, Release);
            if ok {
                *latest = slot.frame.clone();
            } else {
                cvr_hud_panel_set_consumer_ready(false, channel);
            }
            Some(RecordedCapture {
                cmd: cmd.cast::<ID3D12CommandList>().unwrap_or_else(|_| unreachable!()),
                fence,
                fence_value,
                profile,
            })
        } else {
            r.latest = None;
            release_idle(r, p, channel, policy, now_ms, &mut retire_out);
            None
        }
    };
    retire_items(retire_out);
    result
}

fn prewarm_and_policy(device: &ID3D12Device) -> (VramPolicy, u64) {
    // The slots' blit pipelines, shared by every slot of every channel, made at the first call (the boot's frames): built
    // at a channel's first show they froze that frame for ~50 ms.
    static WARMED: AtomicBool = AtomicBool::new(false);
    if !WARMED.swap(true, AcqRel) {
        crate::color_blit::prewarm(device, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB);
    }
    maybe_poll_vram(device);
    (current_vram_policy(), now())
}

#[no_mangle]
pub unsafe extern "C" fn cvr_hud_panel_capture(
    device: *mut c_void,
    queue: *mut c_void,
    channel: u32,
    style: *const [f32; 3],
) {
    let (Some(device), Some(queue)) = (
        ID3D12Device::from_raw_borrowed(&device),
        ID3D12CommandQueue::from_raw_borrowed(&queue),
    ) else {
        return;
    };
    let (policy, now_ms) = prewarm_and_policy(device);
    let style = style.as_ref().copied().unwrap_or([1.0; 3]);
    if let Some(rec) = record_channel(device, channel, style, &policy, now_ms) {
        submit_recorded(queue, &[rec]);
    }
}

/// Record all active HUD channels (0..CHANNELS) and execute them in one batched `ExecuteCommandLists` submission.
#[no_mangle]
pub unsafe extern "C" fn cvr_hud_panel_capture_all(
    device: *mut c_void,
    queue: *mut c_void,
    style: *const [f32; 3],
) {
    let (Some(device), Some(queue)) = (
        ID3D12Device::from_raw_borrowed(&device),
        ID3D12CommandQueue::from_raw_borrowed(&queue),
    ) else {
        return;
    };
    let (policy, now_ms) = prewarm_and_policy(device);
    let style = style.as_ref().copied().unwrap_or([1.0; 3]);
    let mut batch: Vec<RecordedCapture> = Vec::with_capacity(CHANNELS);
    for channel in 0..CHANNELS as u32 {
        if let Some(rec) = record_channel(device, channel, style, &policy, now_ms) {
            batch.push(rec);
        }
    }
    submit_recorded(queue, &batch);
}

/// Latest: the channel's newest frame if under 300 ms old; `completed_only` the newest one its queue has finished (a
/// reader on another queue -- frame generation's pictures on the runtime's -- runs right after the capture, when the
/// newest is usually still on the GPU).
pub fn latest(channel: u32, completed_only: bool) -> Option<Arc<Frame>> {
    let p = pipeline(channel)?;
    let r = p.render.lock().unwrap_or_else(|e| e.into_inner());
    let t = now();
    let latest = r.latest.clone().filter(|f| t.wrapping_sub(f.stamp) < 300)?;
    if !completed_only || latest.empty {
        return Some(latest);
    }
    // SAFETY: a live fence.
    let completed = r.fence.as_ref().map_or(0, |f| unsafe { f.GetCompletedValue() });
    if completed == u64::MAX {
        return None;
    }
    if latest.serial <= completed {
        return Some(latest);
    }
    // A completed fenced slot instead: its shared ownership keeps the capture from reusing it.
    r.slots
        .iter()
        .filter_map(|s| s.frame.as_ref())
        .filter(|f| f.serial != 0 && f.serial <= completed && t.wrapping_sub(f.stamp) < 300)
        .max_by_key(|f| f.serial)
        .cloned()
}
/// Shutdown: the channel's slots released once the GPU passed them (kept otherwise: the manager drains first).
#[no_mangle]
pub extern "C" fn cvr_hud_panel_shutdown(channel: u32) {
    let Some(p) = pipeline(channel) else { return };
    cvr_hud_panel_drop_consumer(channel);
    {
        let mut guard = p.render.lock().unwrap_or_else(|e| e.into_inner());
        let r = &mut *guard;
        // Shutdown follows the manager's GPU drain. If the device still has pending work, retain these bounded
        // resources rather than release native heaps underneath a command list.
        // SAFETY: a live fence.
        if r.fence
            .as_ref()
            .is_some_and(|f| unsafe { f.GetCompletedValue() } < r.submitted)
        {
            return;
        }
        r.latest = None;
        for slot in r.slots.iter_mut() {
            slot.sources = None;
            slot.scratch = None;
            slot.frame = None;
            slot.commands = None;
            slot.allocator = None;
            slot.blit.shutdown();
            slot.pending = None;
            slot.frame_constants = None;
            slot.hud_constants = None;
            slot.exposure = None;
            if let Some(d) = slot.defaults.as_ref() {
                if slot.default_data != 0 {
                    // SAFETY: mapped once by initialize.
                    unsafe { d.Unmap(0, None) };
                }
            }
            slot.default_data = 0;
            slot.defaults = None;
            slot.fence_value = 0;
        }
        r.fence = None;
        r.device_owner = None;
        r.submitted = 0;
        r.last_content = 0;
        p.has_ready_slot.store(false, Release);
    }
    let previous = p.snapshot.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(previous);
    // Once every channel has released its device owner, drop the shared scratch pool cleanly.
    let any_active = PIPELINES
        .iter()
        .any(|pipe| pipe.render.lock().unwrap_or_else(|e| e.into_inner()).device_owner.is_some());
    if !any_active {
        let mut pool = SCRATCH_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.entries.clear();
        pool.pending = None;
        HUD_WORKER.last_vram_poll_ms.store(0, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_defaults_have_the_headers_layout() {
        let d = hud_defaults();
        assert_eq!(d.len(), 33);
        assert_eq!((d[31], d[32]), (0.0, 1.0));
        assert_eq!((d[0], d[1]), (0.009017, 0.084242));
        assert_eq!((d[17], d[18], d[21]), (0.65, 1.8, 1.0));
        assert_eq!((d[22], d[23]), (0.0, 0.0));
        assert_eq!((d[27], d[28], d[29], d[30]), (1.0, 1.0, 1.0, 0.0));
        assert_eq!(core::mem::size_of::<SpriteView>(), 56);
        assert_eq!(core::mem::size_of::<SnapshotView>(), 72);
    }

    #[test]
    fn vram_policy_budgets_and_hysteresis_8_12_16_24gb() {
        // 8 GiB adapter
        let mut p = VramPolicy::new();
        assert_eq!(p.update(1_000, 5 * GIB, 8 * GIB), PressureTier::Normal);
        assert_eq!(p.budget_class(), BudgetClass::Low);
        assert_eq!(p.target_idle_slots(0), 3);
        assert_eq!(p.target_idle_slots(VEHICLE_MINIMAP), 3);
        assert_eq!(p.target_idle_slots(INTERACTION), 2);
        assert_eq!(p.target_idle_slots(SURVEILLANCE), 2);
        assert_eq!(p.target_idle_slots(HIT_MARKER), 0);
        assert_eq!(p.target_idle_slots(BASILISK), 0);

        // Upward transitions are immediate: 86% -> Elevated, 93% -> Critical
        assert_eq!(p.update(2_000, 7_050 * 1024 * 1024, 8 * GIB), PressureTier::Elevated);
        assert_eq!(p.target_idle_slots(INTERACTION), 1);
        assert_eq!(p.target_idle_slots(SURVEILLANCE), 1);
        assert_eq!(p.update(3_000, 7_620 * 1024 * 1024, 8 * GIB), PressureTier::Critical);
        assert_eq!(p.target_idle_slots(0), 3);
        assert_eq!(p.target_idle_slots(VEHICLE_MINIMAP), 3);
        assert_eq!(p.target_idle_slots(INTERACTION), 0);
        assert_eq!(p.target_idle_slots(SURVEILLANCE), 0);

        // Downward hysteresis: Critical -> Elevated needs 5 s below 88%
        assert_eq!(p.update(4_000, 7_000 * 1024 * 1024, 8 * GIB), PressureTier::Critical); // ~85.4% (<88%), starts timer
        assert_eq!(p.update(8_999, 7_000 * 1024 * 1024, 8 * GIB), PressureTier::Critical); // 4999 ms: not yet
        assert_eq!(p.update(9_000, 7_000 * 1024 * 1024, 8 * GIB), PressureTier::Elevated); // 5000 ms: drops!

        // Elevated -> Normal needs 5 s below 80%; a bounce to 82% resets the timer
        assert_eq!(p.update(10_000, 6_000 * 1024 * 1024, 8 * GIB), PressureTier::Elevated); // 73%, starts timer
        assert_eq!(p.update(13_000, 6_720 * 1024 * 1024, 8 * GIB), PressureTier::Elevated); // 82%, resets timer
        assert_eq!(p.update(14_000, 6_000 * 1024 * 1024, 8 * GIB), PressureTier::Elevated); // restarts timer
        assert_eq!(p.update(18_999, 6_000 * 1024 * 1024, 8 * GIB), PressureTier::Elevated);
        assert_eq!(p.update(19_000, 6_000 * 1024 * 1024, 8 * GIB), PressureTier::Normal);

        // 12 GiB & 16 GiB (Mid)
        let mut p12 = VramPolicy::new();
        assert_eq!(p12.update(1_000, 7 * GIB, 12 * GIB), PressureTier::Normal);
        assert_eq!(p12.budget_class(), BudgetClass::Mid);
        assert_eq!(p12.target_idle_slots(INTERACTION), 3);
        assert_eq!(p12.target_idle_slots(SURVEILLANCE), 3);
        assert_eq!(p12.target_idle_slots(HIT_MARKER), 1);
        assert_eq!(p12.target_idle_slots(BASILISK), 0);

        let mut p16 = VramPolicy::new();
        assert_eq!(p16.update(1_000, 8 * GIB, 15_227 * 1024 * 1024), PressureTier::Normal);
        assert_eq!(p16.budget_class(), BudgetClass::Mid);
        assert_eq!(p16.target_idle_slots(INTERACTION), 3);
        assert_eq!(p16.target_idle_slots(SURVEILLANCE), 3);
        assert_eq!(p16.target_idle_slots(HIT_MARKER), 2);
        assert_eq!(p16.target_idle_slots(BASILISK), 0);
        assert_eq!(p16.update(2_000, 13_500 * 1024 * 1024, 15_227 * 1024 * 1024), PressureTier::Elevated);
        assert_eq!(p16.target_idle_slots(INTERACTION), 2);
        assert_eq!(p16.target_idle_slots(SURVEILLANCE), 2);
        assert_eq!(p16.target_idle_slots(HIT_MARKER), 0);

        // 24 GiB (High)
        let mut p24 = VramPolicy::new();
        assert_eq!(p24.update(1_000, 12 * GIB, 24 * GIB), PressureTier::Normal);
        assert_eq!(p24.budget_class(), BudgetClass::High);
        assert_eq!(p24.target_idle_slots(BASILISK), 3);
        assert_eq!(p24.target_idle_slots(HIT_MARKER), 3);
    }

    #[test]
    fn consumer_primed_preserves_warm_and_unmasks_evicted_channel() {
        let ch = INTERACTION;
        cvr_hud_panel_drop_consumer(ch);
        let p = pipeline(ch).unwrap();

        // Warm channel: NO FLAT COPY FIRST stays intact across menu / transient false.
        p.has_ready_slot.store(true, Release);
        cvr_hud_panel_set_consumer_ready(true, ch);
        assert!(mask_native(ch));
        cvr_hud_panel_set_consumer_ready(false, ch);
        assert!(cvr_hud_panel_consumer_primed(ch));
        assert!(mask_native(ch));

        // Evicted channel (0 ready slots): must NOT keep native HUD masked indefinitely.
        p.has_ready_slot.store(false, Release);
        assert!(!cvr_hud_panel_consumer_primed(ch));
        assert!(!mask_native(ch));
        cvr_hud_panel_set_consumer_ready(false, ch);
        assert!(!p.primed.load(Acquire));
        assert!(!mask_native(ch));

        cvr_hud_panel_drop_consumer(ch);
    }

    #[test]
    fn warp_shared_scratch_multichannel_readback_idle_trim_and_debug_layer() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

        const W: u32 = 64;
        const H: u32 = 64;
        unsafe {
            // Enable D3D12 Debug Layer when installed.
            let mut dbg: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut dbg).is_ok() {
                if let Some(d) = dbg {
                    d.EnableDebugLayer();
                }
            }
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let info_queue: Option<ID3D12InfoQueue> = device.cast().ok();
            if let Some(iq) = &info_queue {
                iq.ClearStoredMessages();
            }

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let sync_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let sync_val = AtomicU64::new(0);
            let wait_queue = || {
                let v = sync_val.fetch_add(1, AcqRel) + 1;
                queue.Signal(&sync_fence, v).unwrap();
                while sync_fence.GetCompletedValue() < v {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            };

            // Reset channels & counters cleanly before test.
            for ch in 0..CHANNELS as u32 {
                cvr_hud_panel_shutdown(ch);
            }
            let scratch_before = CyberpunkVR_HudScratchCreated.load(Relaxed);

            // Create 3 solid-color RGBA8_UNORM_SRGB source textures (Red, Green, Blue) in PIXEL_SHADER_RESOURCE.
            let make_solid = |rgba: [u8; 4]| -> ID3D12Resource {
                let tex_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: W as u64,
                    Height: H,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                };
                let tex = committed(
                    &device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                )
                .unwrap();
                let pitch = ((W as usize * 4) + 255) & !255;
                let buf_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (pitch * H as usize) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let up = committed(
                    &device,
                    D3D12_HEAP_TYPE_UPLOAD,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                )
                .unwrap();
                let mut ptr: *mut c_void = core::ptr::null_mut();
                up.Map(0, None, Some(&mut ptr)).unwrap();
                for y in 0..H as usize {
                    let row = core::slice::from_raw_parts_mut((ptr as *mut u8).add(y * pitch), W as usize * 4);
                    for x in 0..W as usize {
                        row[x * 4..x * 4 + 4].copy_from_slice(&rgba);
                    }
                }
                up.Unmap(0, None);
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(up.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                                Width: W,
                                Height: H,
                                Depth: 1,
                                RowPitch: pitch as u32,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                transition(
                    &list,
                    &tex,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    0,
                );
                list.Close().unwrap();
                let cmd: ID3D12CommandList = list.cast().unwrap();
                queue.ExecuteCommandLists(&[Some(cmd)]);
                wait_queue();
                let mut dst_owned = dst;
                let mut src_owned = src;
                core::mem::ManuallyDrop::drop(&mut dst_owned.pResource);
                core::mem::ManuallyDrop::drop(&mut src_owned.pResource);
                tex
            };

            let red = make_solid([255, 0, 0, 255]);
            let green = make_solid([0, 255, 0, 255]);
            let blue = make_solid([0, 0, 255, 255]);
            let style = [1.0f32, 0.0, 0.0];

            // Configure policy as 16 GiB Normal before running captures.
            VRAM_POLICY
                .lock()
                .unwrap()
                .update(now(), 8 * GIB, 15_227 * 1024 * 1024);

            let publish_solid = |ch: u32, tex: &ID3D12Resource, gen: u64| {
                let sprite = SpriteView {
                    lease: core::ptr::null_mut(),
                    resource: tex.as_raw(),
                    x: 0.0,
                    y: 0.0,
                    width: W as f32,
                    height: H as f32,
                    tint: [1.0; 4],
                    name: ch as u64 + 1,
                };
                let view = SnapshotView {
                    width: W,
                    height: H,
                    stamp: now(),
                    generation: gen,
                    masked: true,
                    loot_visible: false,
                    empty_content: false,
                    sprites: &sprite,
                    count: 1,
                    windshield_map: false,
                    windshield_split: 1.0,
                    hud_rect: [0.0, 0.0, 1.0, 1.0],
                };
                cvr_hud_panel_publish(&view, ch);
            };

            // Warm up all 3 channels (Main=0, Interaction=1, Surveillance=3) in a single batched submit.
            for frame_idx in 1..=12u64 {
                publish_solid(0, &red, frame_idx);
                publish_solid(INTERACTION, &green, frame_idx);
                publish_solid(SURVEILLANCE, &blue, frame_idx);
                cvr_hud_panel_capture_all(device.as_raw(), queue.as_raw(), &style);
                wait_queue();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }

            // All 3 channels MUST share exactly 1 Scratch texture set!
            assert_eq!(
                CyberpunkVR_HudScratchCreated.load(Relaxed) - scratch_before,
                1,
                "Main + Interaction + Surveillance must share 1 single Scratch set"
            );

            // Read back center pixel of each channel's Canvas and verify zero cross-channel corruption!
            let read_center = |tex: &ID3D12Resource| -> [u8; 4] {
                let pitch = ((W as usize * 4) + 255) & !255;
                let buf_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (pitch * H as usize) as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let rb = committed(
                    &device,
                    D3D12_HEAP_TYPE_READBACK,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                )
                .unwrap();
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                transition(
                    &list,
                    tex,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    0,
                );
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                                Width: W,
                                Height: H,
                                Depth: 1,
                                RowPitch: pitch as u32,
                            },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                transition(
                    &list,
                    tex,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    0,
                );
                list.Close().unwrap();
                let cmd: ID3D12CommandList = list.cast().unwrap();
                queue.ExecuteCommandLists(&[Some(cmd)]);
                wait_queue();
                let mut dst_owned = dst;
                let mut src_owned = src;
                core::mem::ManuallyDrop::drop(&mut dst_owned.pResource);
                core::mem::ManuallyDrop::drop(&mut src_owned.pResource);
                let mut ptr: *mut c_void = core::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).unwrap();
                let px_ptr = (ptr as *const u8).add((H as usize / 2) * pitch + (W as usize / 2) * 4);
                let px = [*px_ptr, *px_ptr.add(1), *px_ptr.add(2), *px_ptr.add(3)];
                rb.Unmap(0, None);
                px
            };

            let f0 = latest(0, true).expect("Main latest ready");
            let f1 = latest(INTERACTION, true).expect("Interaction latest ready");
            let f3 = latest(SURVEILLANCE, true).expect("Surveillance latest ready");
            let px0 = read_center(f0.canvas.as_ref().unwrap());
            let px1 = read_center(f1.canvas.as_ref().unwrap());
            let px3 = read_center(f3.canvas.as_ref().unwrap());
            drop((f0, f1, f3));
            assert!(px0[0] > 100 && px0[1] < 40 && px0[2] < 40, "Main expected red, got {px0:?}");
            assert!(px1[1] > 100 && px1[0] < 40 && px1[2] < 40, "Interaction expected green, got {px1:?}");
            assert!(px3[2] > 100 && px3[0] < 40 && px3[1] < 40, "Surveillance expected blue, got {px3:?}");

            // Simulate 21 s idle on Interaction under 16 GiB Normal: MUST keep all 3 slots (0 released)!
            let p_int = pipeline(INTERACTION).unwrap();
            {
                let mut r = p_int.render.lock().unwrap();
                r.latest = None;
                let slots_before = count_ready_slots(&r);
                assert!(slots_before >= 2, "expected warm slots, got {slots_before}");
                let future = r.last_content + 25_000;
                let pol16 = *VRAM_POLICY.lock().unwrap();
                let mut retired = Vec::new();
                release_idle(&mut r, p_int, INTERACTION, &pol16, future, &mut retired);
                assert!(retired.is_empty(), "16 GiB Normal must keep Interaction slots warm");
                assert_eq!(count_ready_slots(&r), slots_before);

                // Under 8 GiB Normal: trims at most 1 excess slot down to target=2!
                let mut pol8 = VramPolicy::new();
                pol8.update(future, 5 * GIB, 8 * GIB);
                release_idle(&mut r, p_int, INTERACTION, &pol8, future, &mut retired);
                assert_eq!(count_ready_slots(&r), 2, "8 GiB Normal keeps 2 warm Interaction slots");

                // Under Critical >=92%: trims gradually 1 slot per call down to 0, unmasks native!
                let mut pol_crit = VramPolicy::new();
                pol_crit.update(future, 7_600 * 1024 * 1024, 8 * GIB);
                release_idle(&mut r, p_int, INTERACTION, &pol_crit, future, &mut retired);
                assert_eq!(count_ready_slots(&r), 1);
                release_idle(&mut r, p_int, INTERACTION, &pol_crit, future, &mut retired);
                assert_eq!(count_ready_slots(&r), 0);
                assert!(!p_int.has_ready_slot.load(Acquire));
                drop(r);
                drop(retired);
            }

            // Shutdown all channels cleanly.
            wait_queue();
            for ch in 0..CHANNELS as u32 {
                cvr_hud_panel_shutdown(ch);
            }

            // Assert zero D3D12 Debug Layer errors/warnings!
            if let Some(iq) = &info_queue {
                let count = iq.GetNumStoredMessages();
                let mut bad = Vec::new();
                for i in 0..count {
                    let mut len = 0usize;
                    let _ = iq.GetMessage(i, None, &mut len);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u8; len];
                    if iq.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len).is_ok() {
                        let msg = &*(buf.as_ptr() as *const D3D12_MESSAGE);
                        if msg.Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION
                            || msg.Severity == D3D12_MESSAGE_SEVERITY_ERROR
                            || msg.Severity == D3D12_MESSAGE_SEVERITY_WARNING
                        {
                            let txt = core::ffi::CStr::from_ptr(msg.pDescription.cast())
                                .to_string_lossy()
                                .into_owned();
                            bad.push(format!("{:?}: {txt}", msg.Severity));
                        }
                    }
                }
                assert!(bad.is_empty(), "D3D12 Debug Layer messages: {bad:#?}");
            }
        }
    }
}
