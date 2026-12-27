//! THE GAME'S SWAPCHAIN (formerly src/Hooks/SwapChain.cpp): the plugin's bootstrap -- the DXGI factory exports hooked
//! (dxgi.dll and Streamline's interposer), the factory's vtable patched on the first factory the game makes, the
//! swapchain created at the launcher's size, the early init around it (OS hooks, DRED, live controls, OpenXR, the
//! launcher fit), the device and queue wired into the overlay, the mirror, the depth capture and the XR session, the
//! window fitted to the monitor -- and the swapchain's own hooks: Present (the frame's hub, every per-frame poll in its
//! order, the overlay, the XR frame, the desktop mirror, the DXGI Present, the timings), SetFullscreenState (never
//! fullscreen), ResizeBuffers/ResizeBuffers1 (the launcher's size, verbatim).
//!
//! The state other C++ files read (g_gameHwnd, the DRED device, the cursor clip, the ECL counters) and the timing exports
//! stay the C++ half's; the subsystems are called through the runtime it attaches.
use core::cell::Cell;
use core::ffi::{c_char, c_void, CStr};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard};

use cvr_crt::{format, Arg};
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12Resource, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_RESOURCE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIFactory, IDXGIFactory2, IDXGISwapChain, IDXGISwapChain3, DXGI_SWAP_CHAIN_DESC,
    DXGI_SWAP_CHAIN_DESC1,
};

use crate::swapchain_state::{
    CandidateInfo, PresentDecision, SwapchainRegistry, DXGI_PRESENT_TEST,
};

extern "C" {
    static CyberpunkVR_PresentTiming: [AtomicU64; 8];
    static CyberpunkVR_PresentSections: [AtomicU64; 8];
    static CyberpunkVR_NodeTimeline: i32;
    static CyberpunkVR_PreparationRequest: AtomicU32;
    static CyberpunkVR_EarlyDepthRequest: AtomicU32;
    static CyberpunkVR_NativeStereoProbeState: AtomicU32;
    static CyberpunkVR_NativeStereoProbeRequest: AtomicU32;
    static CyberpunkVR_GeometryPacketRequest: AtomicU32;
    static CyberpunkVR_PreparationCameraTrace: AtomicU32;
    static CyberpunkVR_SinglePassTraceState: AtomicU32;
    static CyberpunkVR_SinglePassTraceRequest: AtomicU32;
    static CyberpunkVR_PreparedPairRequest: AtomicU32;
    fn CyberpunkVR_ProfPublish();
    fn CyberpunkVR_NodeCutPoll();
    fn CyberpunkVR_StageReplayPoll();
    fn CyberpunkVR_WaitDeferredPresent();
    fn CyberpunkVR_RegisterRtvSwapchain(swapchain: *mut c_void);
    fn RegisterGameFacingListVtable(device: *mut c_void);
    fn PrepareStartupLiveControls();
    fn InitOpenXREarly();
    fn FitLauncherResolutionToRuntime();
    fn GetForcedSwapchainWidth() -> u32;
    fn GetForcedSwapchainHeight() -> u32;
    fn GetForcedDisplayModeWidth() -> u32;
    fn GetForcedDisplayModeHeight() -> u32;
    fn GetForcedWindowWidth() -> u32;
    fn GetForcedWindowHeight() -> u32;
}
#[allow(non_snake_case)]
extern "system" {
    fn MH_Initialize() -> i32;
    fn MH_CreateHook(target: *mut c_void, detour: *mut c_void, original: *mut *mut c_void) -> i32;
    fn MH_EnableHook(target: *mut c_void) -> i32;
}
const MH_OK: i32 = 0;
const MH_ERROR_ALREADY_INITIALIZED: i32 = 1;
const DXGI_ERROR_INVALID_CALL: HRESULT = HRESULT(0x887A_0001_u32 as i32);
const DXGI_ERROR_NOT_CURRENTLY_AVAILABLE: HRESULT = HRESULT(0x887A_0022_u32 as i32);

/// What the C++ half provides: its state and the subsystems the hub calls, in the hub's order.
#[repr(C)]
pub struct Runtime {
    game_hwnd: *mut *mut c_void,
    cursor_clipped: *const bool,
    present_queue: *const AtomicPtr<c_void>,
    ecl_total_calls: *const AtomicU64,
    ecl_total_lists: *const AtomicU64,
    ecl_present_calls: *const AtomicU64,
    ecl_present_lists: *const AtomicU64,
    ecl_distinct_queues: *const AtomicU32,
    /// cvr::framegen::FinishGpuFrame under the image-submission lock.
    finish_gpu_frame: extern "C" fn(),
    gpu_profile_poll: extern "C" fn(),
    scene_profile_poll: extern "C" fn(),
    pair_probe_poll: extern "C" fn(),
    cascades_poll: extern "C" fn(),
    xr_on_present: extern "C" fn(*mut c_void),
    xr_pump_inline_frame: extern "C" fn(),
    xr_report_frame_rates: extern "C" fn(),
    desktop_mirror_render: extern "C" fn(*mut c_void, *mut c_void),
    desktop_mirror_invalidate: extern "C" fn(),
    xr_init_graphics: extern "C" fn(*mut c_void, *mut c_void),
    desktop_mirror_set_device_and_queue: extern "C" fn(*mut c_void, *mut c_void),
    desktop_monitor_window_rect: extern "C" fn(*mut c_void, *mut RECT) -> bool,
}
// The subsystems the runtime lent through one-line C++ forwards, called directly (each a plain call into its
// Rust export, with the forward's own preconditions).
fn retained_geometry_active() -> bool {
    unsafe { cvr_nrg2_active() }
}
fn trace_frame_boundary() {
    unsafe { cvr_sp_trace_frame_boundary() }
}
fn early_depth_before_frame_boundary() {
    unsafe { cvr_ned_before_frame_boundary() }
}
fn early_depth_frame_boundary() {
    unsafe { cvr_ned_frame_boundary() }
}
fn early_depth_run_tracking() -> bool {
    unsafe { cvr_ned_run_tracking() }
}
fn packets_frame_boundary(tracking: bool) {
    unsafe { cvr_gp_frame_boundary(tracking) }
}
fn prepared_pair_needs_native_bindings() -> bool {
    unsafe { cvr_npp2_needs_native_bindings() }
}
fn native_probe_frame_boundary(bindings: bool) {
    unsafe { cvr_nsps_frame_boundary(bindings) }
}
fn gpu_probe_poll() {
    unsafe { cvr_sgpw_poll() }
}
fn early_depth_poll() {
    unsafe { cvr_ned_poll() }
}
fn overlay_set_window(hwnd: *mut c_void) {
    unsafe { cvr_overlay_set_window(hwnd) }
}
fn prof_timeline_add(start: i64, end: i64, rva: u32, kind: u32, extra: u32) {
    unsafe { cvr_stereo_prof_timeline_add(start, end, rva, kind, extra) }
}
fn overlay_invalidate_swapchain_resources() {
    unsafe { cvr_overlay_invalidate_swapchain_resources() }
}
fn overlay_set_device_and_queue(device: *mut c_void, queue: *mut c_void) {
    unsafe { cvr_overlay_set_device_and_queue(device, queue) }
}
fn install_command_queue_diag_hook(queue: *mut c_void) {
    unsafe { cvr_depth_install_queue_hook(queue) }
}
fn install_depth_capture_hooks(device: *mut c_void) {
    unsafe { cvr_dh_install_descriptor_hooks(device) }
}
fn install_stage_pre_device() {
    // Stage::PreDevice.
    unsafe { cvr_hooks_install_stage(0) };
}
fn render_doc_resolve_hook_target(module: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe { cvr_renderdoc_resolve_hook_target(module, name) }
}
fn render_doc_chain_behind_hook(module: *const c_char, name: *const c_char, trampoline: *mut c_void) {
    unsafe { cvr_renderdoc_chain_behind_hook(module, name, trampoline) };
}
// The hub's subsystems that are Rust's already, called directly (formerly the runtime's callbacks to their C++ facades);
// the cvr-rig ones by symbol (the plugin links them).
extern "C" {
    fn cvr_nrg2_active() -> bool;
    fn cvr_sp_trace_frame_boundary();
    fn cvr_ned_before_frame_boundary();
    fn cvr_ned_frame_boundary();
    fn cvr_ned_run_tracking() -> bool;
    fn cvr_gp_frame_boundary(live_inputs: bool);
    fn cvr_npp2_needs_native_bindings() -> bool;
    fn cvr_nsps_frame_boundary(live: bool);
    fn cvr_sgpw_poll();
    fn cvr_ned_poll();
    fn cvr_overlay_set_window(hwnd: *mut c_void);
    fn cvr_stereo_prof_timeline_add(start: i64, end: i64, rva: u32, kind: u32, extra: u32);
    fn cvr_overlay_invalidate_swapchain_resources();
    fn cvr_overlay_set_device_and_queue(device: *mut c_void, queue: *mut c_void);
    fn cvr_depth_install_queue_hook(queue: *mut c_void);
    fn cvr_dh_install_descriptor_hooks(device: *mut c_void);
    fn cvr_hooks_install_stage(stage: i32) -> i32;
    fn cvr_renderdoc_resolve_hook_target(module: *mut c_void, function: *const c_char) -> *mut c_void;
    fn cvr_renderdoc_chain_behind_hook(module: *const c_char, function: *const c_char, trampoline: *mut c_void) -> bool;
    fn cvr_os_input_update_cursor_capture(hwnd: *mut c_void);
    fn cvr_os_input_install();
    fn cvr_sound_tick();
}
// SAFETY: functions and the plugin's globals, alive for the process.
unsafe impl Sync for Runtime {}
fn rt() -> &'static Runtime {
    &table::RT
}
fn log(text: &str) {
    cvr_host::log::write(text);
}
fn ptr<T>(p: *const T) -> String {
    format!("{:016X}", p as usize)
}
fn ticks() -> u64 {
    let mut t = 0i64;
    // SAFETY: a plain system query.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t as u64
}
fn timing(i: usize) -> &'static AtomicU64 {
    // SAFETY: an export of the C++ half.
    unsafe { &CyberpunkVR_PresentTiming[i] }
}
fn sections(i: usize) -> &'static AtomicU64 {
    // SAFETY: an export of the C++ half.
    unsafe { &CyberpunkVR_PresentSections[i] }
}
fn original(this: *mut c_void, slot: usize) -> *mut c_void {
    // SAFETY: a COM object: its first field is its vtable.
    let vt = unsafe { *(this as *const *mut *mut c_void) };
    cvr_engine::vtable::original(vt, slot)
}
unsafe fn patch(vt: *mut *mut c_void, slot: usize, hook: *mut c_void) -> bool {
    // SAFETY: the caller's live vtable.
    unsafe { cvr_engine::vtable::patch(vt, slot, hook) }
}
fn desc_of(swapchain: *mut c_void) -> Option<DXGI_SWAP_CHAIN_DESC> {
    // SAFETY: the game's swapchain.
    let sc = unsafe { IDXGISwapChain::from_raw_borrowed(&swapchain) }?;
    // SAFETY: as above.
    unsafe { sc.GetDesc() }.ok()
}

/// True for a window of ours (the mirror, dummies): everything the port creates registers a "CyberpunkVR*" class, and
/// its swapchains stay outside every path built around the game's single swapchain.
fn is_our_own_window(hwnd: *mut c_void) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut cls = [0u16; 64];
    // SAFETY: a class-name query into our buffer.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, cls.as_mut_ptr(), 63)
    };
    cls[..11].iter().copied().eq("CyberpunkVR".encode_utf16())
}

// ---- swapchain COM identity, lifecycle registry, destruction sentinel, and PresentContext ---------------------------

/// Free-threaded COM wrapper for D3D12 devices/queues stored in the process-wide swapchain registry.
#[derive(Clone)]
struct SendCom<T>(T);
// SAFETY: D3D12 devices and command queues are free-threaded.
unsafe impl<T> Send for SendCom<T> {}

#[derive(Clone)]
struct QueueEntry {
    id: usize,
    device_id: usize,
    device: SendCom<ID3D12Device>,
    queue: SendCom<ID3D12CommandQueue>,
}

static REGISTRY: Mutex<SwapchainRegistry<QueueEntry>> = Mutex::new(SwapchainRegistry::new());
/// Serializes our pre-Present backbuffer work against `ResizeBuffers`/`ResizeBuffers1` on the primary swapchain
/// without holding the lock across DXGI's original `Present` or `CyberpunkVR_WaitDeferredPresent`.
static PRESENT_RESIZE_LOCK: Mutex<()> = Mutex::new(());

fn registry() -> MutexGuard<'static, SwapchainRegistry<QueueEntry>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Canonical COM `IUnknown` identity for any COM interface pointer (0 for null).
fn com_identity_raw(raw: *mut c_void) -> usize {
    if raw.is_null() {
        return 0;
    }
    // SAFETY: borrowed COM interface pointer.
    unsafe { windows::core::IUnknown::from_raw_borrowed(&raw) }
        .and_then(|u| u.cast::<windows::core::IUnknown>().ok())
        .map_or(raw as usize, |u| u.as_raw() as usize)
}

fn com_identity<T: Interface>(obj: &T) -> usize {
    obj.cast::<windows::core::IUnknown>()
        .map_or_else(|_| obj.as_raw() as usize, |u| u.as_raw() as usize)
}

/// Extract a validated D3D12 DIRECT `ID3D12CommandQueue` and its owning `ID3D12Device` from a raw `IUnknown*`.
unsafe fn extract_direct_queue(raw: *mut c_void) -> Option<QueueEntry> {
    let unknown = unsafe { windows::core::IUnknown::from_raw_borrowed(&raw) }?;
    let queue = unknown.cast::<ID3D12CommandQueue>().ok()?;
    let desc = unsafe { queue.GetDesc() };
    if desc.Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return None;
    }
    let mut device: Option<ID3D12Device> = None;
    if unsafe { queue.GetDevice(&mut device) }.is_err() {
        return None;
    }
    let device = device?;
    Some(QueueEntry {
        id: com_identity(&queue),
        device_id: com_identity(&device),
        device: SendCom(device),
        queue: SendCom(queue),
    })
}

/// Inspect window and queue metadata for a `CreateSwapChain*` candidate.
unsafe fn inspect_candidate(
    device_or_queue: *mut c_void,
    hwnd: *mut c_void,
    desc_width: u32,
    desc_height: u32,
    buffer_count: u32,
) -> (CandidateInfo, Option<QueueEntry>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowLongW, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };
    let entry = unsafe { extract_direct_queue(device_or_queue) };
    let (mut win_w, mut win_h, mut visible, mut tool) = (0u32, 0u32, false, false);
    if !hwnd.is_null() {
        let mut rect = windows_sys::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: plain Win32 window queries.
        unsafe {
            if GetClientRect(hwnd, &mut rect) != 0 {
                win_w = (rect.right - rect.left).max(0) as u32;
                win_h = (rect.bottom - rect.top).max(0) as u32;
            }
            visible = IsWindowVisible(hwnd) != 0;
            tool = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0;
        }
    }
    let info = CandidateInfo {
        hwnd: hwnd as usize,
        is_our_window: is_our_own_window(hwnd),
        is_direct_queue: entry.is_some(),
        desc_width,
        desc_height,
        window_width: win_w,
        window_height: win_h,
        is_visible: visible,
        is_tool_window: tool,
        buffer_count,
    };
    (info, entry)
}

fn primary_hwnd_is_alive(reg: &SwapchainRegistry<QueueEntry>) -> bool {
    let Some(p) = reg.primary() else {
        return false;
    };
    if p.hwnd == 0 {
        return false;
    }
    // SAFETY: plain Win32 window validity query.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(p.hwnd as *mut c_void) != 0 }
}

/// Custom GUID for attaching a destruction sentinel via `IDXGISwapChain::SetPrivateDataInterface`.
const CVR_SWAPCHAIN_SENTINEL_GUID: GUID = GUID::from_u128(0x6E84_9F12_C37A_4B5E_91D0_5A42_8F01_0560);

#[repr(C)]
struct SentinelVtbl {
    query_interface:
        unsafe extern "system" fn(*mut SwapchainSentinel, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut SwapchainSentinel) -> u32,
    release: unsafe extern "system" fn(*mut SwapchainSentinel) -> u32,
}

#[repr(C)]
struct SwapchainSentinel {
    vtbl: *const SentinelVtbl,
    refs: AtomicU32,
    id: usize,
    armed: AtomicBool,
}

static SENTINEL_VTBL: SentinelVtbl = SentinelVtbl {
    query_interface: sentinel_qi,
    add_ref: sentinel_add_ref,
    release: sentinel_release,
};

unsafe extern "system" fn sentinel_qi(
    this: *mut SwapchainSentinel,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return HRESULT(0x8000_4003_u32 as i32); // E_POINTER
    }
    // SAFETY: valid COM pointer and GUID.
    unsafe {
        if !riid.is_null() && *riid == windows::core::IUnknown::IID {
            (*this).refs.fetch_add(1, Relaxed);
            *out = this.cast();
            HRESULT(0)
        } else {
            *out = core::ptr::null_mut();
            HRESULT(0x8000_4002_u32 as i32) // E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn sentinel_add_ref(this: *mut SwapchainSentinel) -> u32 {
    // SAFETY: valid COM object.
    unsafe { (*this).refs.fetch_add(1, Relaxed) + 1 }
}

unsafe extern "system" fn sentinel_release(this: *mut SwapchainSentinel) -> u32 {
    // SAFETY: valid COM object; freed once when refcount reaches zero.
    unsafe {
        let prev = (*this).refs.fetch_sub(1, AcqRel);
        if prev == 1 {
            let boxed = Box::from_raw(this);
            if boxed.armed.load(Acquire) {
                let removed = registry().on_destroyed(boxed.id);
                if removed {
                    cvr_gpu::gpu_diag::boot_trace_event(&format!(
                        "swapchain destroyed id={:016X}",
                        boxed.id
                    ));
                }
            }
            0
        } else {
            prev - 1
        }
    }
}

/// Attach a destruction observer to `swapchain` so the registry evicts dead COM identities automatically.
/// Fails silently if a proxy swapchain refuses `SetPrivateDataInterface`.
unsafe fn attach_destruction_sentinel(swapchain: &IDXGISwapChain, id: usize) {
    let sentinel = Box::into_raw(Box::new(SwapchainSentinel {
        vtbl: &SENTINEL_VTBL,
        refs: AtomicU32::new(1),
        id,
        armed: AtomicBool::new(false),
    }));
    // SAFETY: manual COM `IUnknown` with initial refcount 1; `from_raw` owns that initial ref.
    let unk = unsafe { windows::core::IUnknown::from_raw(sentinel.cast()) };
    // SAFETY: valid live swapchain and COM `IUnknown`.
    if unsafe { swapchain.SetPrivateDataInterface(&CVR_SWAPCHAIN_SENTINEL_GUID, &unk) }.is_ok() {
        // SAFETY: `swapchain` now holds a reference so `sentinel` stays alive.
        unsafe { (*sentinel).armed.store(true, Release) };
    }
    drop(unk);
}

/// Unified per-frame context built ONCE in `hooked_present` and handed to ImGui, XR capture, and desktop mirror.
struct PresentContext {
    swapchain: IDXGISwapChain,
    swapchain_id: usize,
    generation: u64,
    hwnd: *mut c_void,
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
    creation_queue_raw: *const c_void,
    backbuffer: ID3D12Resource,
    backbuffer_desc: D3D12_RESOURCE_DESC,
    swap_desc: DXGI_SWAP_CHAIN_DESC,
    index: u32,
    buffer_count: u32,
    frame_serial: u64,
}

/// True if `swapchain` should be handled as the game's primary swapchain (returns `(sc_id, is_primary)`).
fn classify_primary(swapchain: *mut c_void) -> (usize, bool) {
    let sc_id = com_identity_raw(swapchain);
    let reg = registry();
    if reg.primary_id().is_some() {
        (sc_id, reg.is_primary(sc_id))
    } else {
        // Fallback only when no primary was ever registered (e.g. CPVR_NO_FACTORY_HOOKS=1).
        let hwnd = desc_of(swapchain).map_or(core::ptr::null_mut(), |d| d.OutputWindow.0);
        (sc_id, !hwnd.is_null() && !is_our_own_window(hwnd))
    }
}

/// Resolve the frame's exact backbuffer index, resource, and owning command queue once per Present.
/// Never falls back to index 0 when `IDXGISwapChain3` is unavailable.
unsafe fn build_present_context(
    swapchain: *mut c_void,
    sc_id: usize,
    flags: u32,
) -> Option<PresentContext> {
    let sc = unsafe { IDXGISwapChain::from_raw_borrowed(&swapchain) }?.clone();
    let sc3 = match sc.cast::<IDXGISwapChain3>() {
        Ok(c) => c,
        Err(_) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Relaxed) {
                log("Present: IDXGISwapChain3 unavailable on primary swapchain; skipping GPU backbuffer access.\n");
            }
            return None;
        }
    };
    let swap_desc = unsafe { sc.GetDesc() }.ok()?;
    let index = unsafe { sc3.GetCurrentBackBufferIndex() };
    if swap_desc.BufferCount == 0 || index >= swap_desc.BufferCount {
        return None;
    }
    let backbuffer = unsafe { sc.GetBuffer::<ID3D12Resource>(index) }.ok()?;
    let backbuffer_desc = unsafe { backbuffer.GetDesc() };

    let resolved = {
        let mut reg = registry();
        if reg.primary_id().is_some() {
            match reg.resolve_present(sc_id, index, flags) {
                PresentDecision::Primary {
                    generation,
                    hwnd,
                    creation_queue,
                    queue,
                    buffer_count,
                    present_count,
                    ..
                } => Some((
                    generation,
                    if hwnd != 0 {
                        hwnd as *mut c_void
                    } else {
                        swap_desc.OutputWindow.0
                    },
                    queue.device.0,
                    queue.queue.0,
                    creation_queue.queue.0.as_raw() as *const c_void,
                    buffer_count.max(swap_desc.BufferCount),
                    present_count,
                )),
                PresentDecision::IndexOutOfRange {
                    generation,
                    buffer_count,
                } => {
                    static WARNED: AtomicBool = AtomicBool::new(false);
                    if !WARNED.swap(true, Relaxed) {
                        log(&format!(
                            "Present: backbuffer index {index} >= tracked count {buffer_count} (gen={generation}); skipping GPU backbuffer access.\n"
                        ));
                    }
                    None
                }
                PresentDecision::PassThroughTest | PresentDecision::Foreign => None,
            }
        } else {
            // Fallback when CPVR_NO_FACTORY_HOOKS=1: resolve queue from `g_presentQueue` if available.
            let q_raw = game_present_queue();
            unsafe { extract_direct_queue(q_raw) }.map(|qe| {
                (
                    0u64,
                    swap_desc.OutputWindow.0,
                    qe.device.0,
                    qe.queue.0.clone(),
                    qe.queue.0.as_raw() as *const c_void,
                    swap_desc.BufferCount,
                    0u64,
                )
            })
        }
    };
    let (generation, hwnd, device, queue, creation_queue_raw, buffer_count, frame_serial) = resolved?;
    Some(PresentContext {
        swapchain: sc,
        swapchain_id: sc_id,
        generation,
        hwnd,
        _device: device,
        queue,
        creation_queue_raw,
        backbuffer,
        backbuffer_desc,
        swap_desc,
        index,
        buffer_count,
        frame_serial,
    })
}

// ---- the swapchain's hooks ----------------------------------------------------------------------------------------

type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type SetFullscreenStateFn = unsafe extern "system" fn(*mut c_void, i32, *mut c_void) -> HRESULT;
type ResizeBuffersFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32) -> HRESULT;
type ResizeBuffers1Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    i32,
    u32,
    *const u32,
    *const *mut c_void,
) -> HRESULT;

unsafe extern "system" fn hooked_present(
    swapchain: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> HRESULT {
    let forward_raw = || -> HRESULT {
        let orig = original(swapchain, 8);
        if orig.is_null() {
            return DXGI_ERROR_INVALID_CALL;
        }
        // SAFETY: DXGI's own Present.
        unsafe {
            core::mem::transmute::<*mut c_void, PresentFn>(orig)(swapchain, sync_interval, flags)
        }
    };

    // 1. Filter DXGI_PRESENT_TEST and non-primary/foreign swapchains BEFORE any side effects
    // (no DRED device overwrite, no g_gameHwnd overwrite, no counters, no overlay/XR/mirror work).
    if (flags & DXGI_PRESENT_TEST) != 0 {
        return forward_raw();
    }
    let (sc_id, is_primary) = classify_primary(swapchain);
    if !is_primary {
        return forward_raw();
    }

    let hook_start = ticks();
    let r = rt();
    // SAFETY: verified primary game swapchain.
    unsafe { cvr_gpu::gpu_diag::cvr_dred_remember_device_from_swapchain(swapchain) };
    let desc = desc_of(swapchain);
    let hwnd = desc.map_or(core::ptr::null_mut(), |d| d.OutputWindow.0);

    cvr_gpu::queue_timeline::cvr_queue_timeline_present();
    {
        static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);
        if timing(6).load(Relaxed) == 0 {
            let mut f = 0i64;
            // SAFETY: a plain system query.
            unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
            timing(6).store(f as u64, SeqCst);
        }
        let last = LAST_PRESENT.load(Relaxed);
        if last != 0 {
            timing(1).fetch_add(hook_start.wrapping_sub(last), Relaxed);
        }
        LAST_PRESENT.store(hook_start, Relaxed);
        timing(0).fetch_add(1, Relaxed);
        crate::frame_profiler::present(hook_start as i64);
    }

    // Build ONE unified PresentContext (exact backbuffer index, resource, generation, and owning queue)
    // while holding PRESENT_RESIZE_LOCK so a concurrent ResizeBuffers* cannot release buffers underneath us.
    // The lock and PresentContext are released BEFORE calling DXGI's original Present.
    let present_guard = PRESENT_RESIZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: verified primary swapchain.
    let present_ctx = unsafe { build_present_context(swapchain, sc_id, flags) };
    if let Some(ref ctx) = present_ctx {
        table::g_presentQueue.store(ctx.queue.as_raw(), Release);
    }

    let finish_start = ticks();
    (r.finish_gpu_frame)();
    let mut section_start = ticks();
    timing(2).fetch_add(section_start.wrapping_sub(finish_start), Relaxed);
    let mut section = |index: usize| {
        let now = ticks();
        sections(index).fetch_add(now.wrapping_sub(section_start), Relaxed);
        section_start = now;
    };
    cvr_gpu::command_resources::cvr_gpu_collect_command_resources();
    (r.gpu_profile_poll)();
    (r.scene_profile_poll)();
    (r.pair_probe_poll)();
    (r.cascades_poll)();
    crate::neural_render::on_present();
    crate::resource_census::poll();
    // SAFETY: exports of the C++ half.
    unsafe {
        if CyberpunkVR_PreparationRequest.load(SeqCst) != 0
            && (CyberpunkVR_EarlyDepthRequest.load(SeqCst) != 0 || retained_geometry_active())
            && CyberpunkVR_NativeStereoProbeState.load(SeqCst) != 1
        {
            CyberpunkVR_NativeStereoProbeRequest.store(1, SeqCst);
            CyberpunkVR_GeometryPacketRequest.store(1, SeqCst);
        }
        if CyberpunkVR_PreparationCameraTrace.load(SeqCst) != 0
            && CyberpunkVR_PreparationRequest.load(SeqCst) != 0
            && CyberpunkVR_SinglePassTraceState.load(SeqCst) != 1
            && CyberpunkVR_SinglePassTraceRequest.load(SeqCst) == 0
        {
            CyberpunkVR_SinglePassTraceRequest
                .store(CyberpunkVR_PreparationRequest.load(SeqCst), SeqCst);
        }
    }
    trace_frame_boundary();
    early_depth_before_frame_boundary();
    crate::preparation_trace::cvr_prep_frame_boundary();
    early_depth_frame_boundary();
    crate::collector_probe::cvr_ccp_poll();
    packets_frame_boundary(early_depth_run_tracking());
    let native_bindings = early_depth_run_tracking()
        || prepared_pair_needs_native_bindings()
        // SAFETY: an export of the C++ half.
        || unsafe { CyberpunkVR_PreparedPairRequest.load(Relaxed) } != 0;
    native_probe_frame_boundary(native_bindings);
    gpu_probe_poll();
    early_depth_poll();

    // Bind the overlay to the verified primary game window if it changed.
    // SAFETY: the C++ half's g_gameHwnd, written on this thread.
    unsafe {
        if desc.is_some() && !hwnd.is_null() && *r.game_hwnd != hwnd {
            *r.game_hwnd = hwnd;
            overlay_set_window(hwnd);
            log(&format!(
                "Present: bound overlay to game window {}\n",
                ptr(hwnd)
            ));
        }
    }
    if desc.is_some() {
        // SAFETY: the game's window.
        unsafe { cvr_os_input_update_cursor_capture(hwnd) };
    }
    // DLSS is loaded lazily after the renderer first evaluates a frame (or never, on non-NVIDIA without Streamline):
    // probe every Present on NVIDIA (or before device vendor is known) so lazy Streamline/DLSS hooks install with
    // zero latency, and throttle probes to every 120th Present on non-NVIDIA GPUs.
    static NGX_HOOK_TRIED: AtomicBool = AtomicBool::new(false);
    static NGX_PROBES: AtomicU32 = AtomicU32::new(0);
    if !NGX_HOOK_TRIED.load(Acquire) {
        let throttle = crate::single_pass::game_vendor().is_some_and(|v| v != 0x10DE);
        let due = !throttle || NGX_PROBES.fetch_add(1, Relaxed) % 120 == 0;
        if due && crate::ngx::cvr_ngx_install() {
            NGX_HOOK_TRIED.store(true, Release);
        }
    }
    // The stereo profiler's frame ends here (unconditional: it normalises what it accumulated), then the node-cut rule
    // and the stage replay's census.
    // SAFETY: the C++ half's functions.
    unsafe {
        CyberpunkVR_ProfPublish();
        CyberpunkVR_NodeCutPoll();
        CyberpunkVR_StageReplayPoll();
    }
    // The presented size for the scene-depth picker, the choice reopened for the next frame.
    let (w, h, known) = match desc {
        Some(d) => (d.BufferDesc.Width, d.BufferDesc.Height, true),
        None => (0, 0, false),
    };
    cvr_gpu::depth_capture::cvr_depth_present(w, h, known);

    section(0);
    crate::engine_stereo::cvr_engine_stereo_note_present();
    crate::block_rewrites::note_fog_present();
    crate::menu_lobby::cvr_menu_lobby_tick();
    // SAFETY: a plain tick.
    unsafe { cvr_sound_tick() };

    if let Some(ref ctx) = present_ctx {
        let overlay_ctx = crate::imgui_overlay::OverlayPresentCtx {
            swap_chain: &ctx.swapchain,
            swapchain_id: ctx.swapchain_id,
            generation: ctx.generation,
            hwnd: ctx.hwnd,
            queue: &ctx.queue,
            creation_queue_raw: ctx.creation_queue_raw,
            back_buffer: &ctx.backbuffer,
            frame_index: ctx.index,
            width: ctx.swap_desc.BufferDesc.Width,
            height: ctx.swap_desc.BufferDesc.Height,
            frame_serial: ctx.frame_serial,
        };
        // SAFETY: live objects from unified PresentContext.
        unsafe { crate::imgui_overlay::render_with_context(&overlay_ctx) };
        section(1);
        crate::xr_capture::DESKTOP_EYE_HANDLED.store(false, Relaxed);
        let xr_ctx = crate::xr_present_host::XrPresentCtx {
            swap_chain: ctx.swapchain.as_raw(),
            hwnd: ctx.hwnd,
            generation: ctx.generation,
            buffer_width: ctx.swap_desc.BufferDesc.Width,
            buffer_height: ctx.swap_desc.BufferDesc.Height,
            buffer_format: ctx.swap_desc.BufferDesc.Format.0 as u32,
            index: ctx.index,
            back_buffer: ctx.backbuffer.as_raw(),
            resource_desc: ctx.backbuffer_desc,
            queue: ctx.queue.as_raw(),
            creation_queue: ctx.creation_queue_raw as *mut c_void,
            frame_serial: ctx.frame_serial,
        };
        crate::xr_present_host::on_present_with_context(&xr_ctx);
        section(2);
        // One XR frame inline on the Present thread.
        let pump_start = ticks();
        (r.xr_pump_inline_frame)();
        timing(3).fetch_add(ticks().wrapping_sub(pump_start), Relaxed);
        section_start = ticks();
        let mut section = |index: usize| {
            let now = ticks();
            sections(index).fetch_add(now.wrapping_sub(section_start), Relaxed);
            section_start = now;
        };
        // After the pump, so an inline cycle is complete when its numbers are read.
        (r.xr_report_frame_rates)();
        let mirror_ctx = cvr_gpu::desktop_mirror::MirrorPresentCtx {
            swapchain_raw: ctx.swapchain.as_raw(),
            swapchain_id: ctx.swapchain_id,
            generation: ctx.generation,
            hwnd: HWND(ctx.hwnd),
            queue: &ctx.queue,
            creation_queue_raw: ctx.creation_queue_raw,
            back_buffer: &ctx.backbuffer,
            frame_index: ctx.index,
            buffer_count: ctx.buffer_count,
            format: ctx.swap_desc.BufferDesc.Format,
            frame_serial: ctx.frame_serial,
        };
        // The monitor's eye: cut from the side-by-side frame when the capture did not record it (the capture skipped the
        // frame), never under a shared menu frame unless the loading screen is drawn into each half.
        if let Some(eye) = crate::xr_capture::monitor_eye() {
            if !crate::xr_capture::DESKTOP_EYE_HANDLED.load(Relaxed)
                && crate::engine_stereo::enabled()
                && (!crate::xr_capture::shared_menu_frame() || crate::xr_capture::loading_side_by_side())
            {
                cvr_gpu::desktop_mirror::packed_eye_with_context(&mirror_ctx, eye);
            }
        }
        // SAFETY: live objects from unified PresentContext.
        unsafe { crate::imgui_overlay::render_desktop_with_context(&overlay_ctx) };
        section(3);
        // The OpenXR capture has copied the whole frame on this queue; only now is the desktop's copy replaced by its
        // window-aspect centre crop.
        if !ctx.hwnd.is_null() {
            let free = cvr_settings::desktop_window::free();
            cvr_gpu::desktop_mirror::PLAYER_WINDOW.store(free, Relaxed);
            if free {
                // SAFETY: plain getters.
                let (fw, fh) = unsafe { (GetForcedDisplayModeWidth(), GetForcedDisplayModeHeight()) };
                cvr_settings::desktop_window::on_present(ctx.hwnd as _, fw, fh);
            }
            cvr_gpu::desktop_mirror::render_with_context(&mirror_ctx);
        }
        section(4);
    } else {
        // Backbuffer/IDXGISwapChain3/queue could not be resolved safely: skip GPU backbuffer touches, still drive
        // inline XR frame pump so the headset doesn't stall.
        section(1);
        section(2);
        let pump_start = ticks();
        (r.xr_pump_inline_frame)();
        timing(3).fetch_add(ticks().wrapping_sub(pump_start), Relaxed);
        section_start = ticks();
        (r.xr_report_frame_rates)();
        let now = ticks();
        sections(3).fetch_add(now.wrapping_sub(section_start), Relaxed);
        section_start = now;
        let now = ticks();
        sections(4).fetch_add(now.wrapping_sub(section_start), Relaxed);
    }

    // Drop our temporary backbuffer ref and release PRESENT_RESIZE_LOCK before invoking DXGI Present.
    drop(present_ctx);
    drop(present_guard);

    let orig = original(swapchain, 8);
    let dxgi_start = ticks();
    let hr = if orig.is_null() {
        DXGI_ERROR_INVALID_CALL
    } else {
        // SAFETY: DXGI's own Present.
        unsafe {
            core::mem::transmute::<*mut c_void, PresentFn>(orig)(swapchain, sync_interval, flags)
        }
    };
    section_start = ticks();
    timing(4).fetch_add(section_start.wrapping_sub(dxgi_start), Relaxed);
    if hr.is_err() {
        log(&format!(
            "[DRED] Present failure observed. hr=0x{:08X}({}) removed={} swapChain={}\n",
            hr.0 as u32,
            cvr_gpu::gpu_diag::hr_name(hr.0),
            cvr_gpu::gpu_diag::cvr_dred_is_device_removed_hr(hr.0) as i32,
            ptr(swapchain)
        ));
    }
    if hr.is_err() && cvr_gpu::gpu_diag::cvr_dred_is_device_removed_hr(hr.0) {
        // SAFETY: the swapchain the hook was given.
        unsafe { cvr_gpu::gpu_diag::cvr_dred_dump_once(swapchain, hr.0) };
    }
    static PRESENT_LOG_COUNTER: AtomicU64 = AtomicU64::new(0);
    // Advance StreamingHeapCache frame epoch strictly once per presented frame (never per ExecuteCommandLists).
    crate::device_creation::on_frame_present();
    crate::virtual_geometry::on_frame_present();
    // a failed Present always, the first one, and every 600th only with the verbose diagnostics
    let n = PRESENT_LOG_COUNTER.fetch_add(1, Relaxed).wrapping_add(1);
    if hr.0 != 0 || n == 1 || (cvr_host::log::verbose() && n % 600 == 1) {
        present_report(hr, desc, hwnd);
    }
    let now = ticks();
    sections(5).fetch_add(now.wrapping_sub(section_start), Relaxed);
    // This frame is already rendered: publish and notify the XR consumer before throttling the producer.
    let pace_start = ticks();
    cvr_gpu::framegen_core::cvr_framegen_pace_rendered_frame();
    timing(7).fetch_add(ticks().wrapping_sub(pace_start), Relaxed);
    timing(5).fetch_add(ticks().wrapping_sub(hook_start), Relaxed);
    // SAFETY: an export of the C++ half.
    if unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_NodeTimeline) } != 0 {
        prof_timeline_add(hook_start as i64, ticks() as i64, 0, 3, 0);
    }
    hr
}

/// Every 600th Present (and every one that did not succeed): its result, the window, the cursor clip and the
/// command-queue share.
fn present_report(hr: HRESULT, desc: Option<DXGI_SWAP_CHAIN_DESC>, hwnd: *mut c_void) {
    let r = rt();
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetForegroundWindow, GetWindowRect,
    };
    // SAFETY: window queries.
    let foreground = unsafe { GetForegroundWindow() };
    let mut client = windows_sys::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut window = client;
    if desc.is_some() && !hwnd.is_null() {
        // SAFETY: as above.
        unsafe {
            GetClientRect(hwnd, &mut client);
            GetWindowRect(hwnd, &mut window);
        }
    }
    // SAFETY: the C++ half's state.
    let clipped = unsafe { *r.cursor_clipped };
    log(&format!(
        "Present result: hr=0x{:08X} hwnd={} fg={} windowed={} desc={}x{} client={}x{} window=({},{})-({},{}) cursorClipped={}\n",
        hr.0 as u32,
        ptr(if desc.is_some() { hwnd } else { core::ptr::null_mut() }),
        ptr(foreground),
        desc.map_or(-1, |d| (d.Windowed.0 != 0) as i32),
        desc.map_or(0, |d| d.BufferDesc.Width),
        desc.map_or(0, |d| d.BufferDesc.Height),
        client.right - client.left,
        client.bottom - client.top,
        window.left,
        window.top,
        window.right,
        window.bottom,
        clipped as i32
    ));
    // SAFETY: the C++ half's counters.
    unsafe {
        let total_lists = (*r.ecl_total_lists).load(Relaxed);
        let present_lists = (*r.ecl_present_lists).load(Relaxed);
        let share = if total_lists != 0 {
            100.0 * present_lists as f64 / total_lists as f64
        } else {
            0.0
        };
        log(&format(
            c"[ECL-DIAG] presentQueue=%p lists present=%llu/%llu calls=%llu/%llu share=%.1f%% distinctQueues=%u\n",
            &[
                Arg::U((*r.present_queue).load(Relaxed) as u64),
                Arg::U(present_lists),
                Arg::U(total_lists),
                Arg::U((*r.ecl_present_calls).load(Relaxed)),
                Arg::U((*r.ecl_total_calls).load(Relaxed)),
                Arg::F(share),
                Arg::U(u64::from((*r.ecl_distinct_queues).load(Relaxed))),
            ],
        )
        .to_string_lossy());
    }
}

unsafe extern "system" fn hooked_set_fullscreen_state(
    swapchain: *mut c_void,
    fullscreen: i32,
    target: *mut c_void,
) -> HRESULT {
    let orig = original(swapchain, 10);
    let (_, is_primary) = classify_primary(swapchain);
    if !is_primary {
        if orig.is_null() {
            return DXGI_ERROR_INVALID_CALL;
        }
        // SAFETY: DXGI's own SetFullscreenState for non-primary swapchains.
        return unsafe {
            core::mem::transmute::<*mut c_void, SetFullscreenStateFn>(orig)(
                swapchain, fullscreen, target,
            )
        };
    }
    if !target.is_null() {
        // SAFETY: a live output.
        unsafe { cvr_gpu::display_modes::cvr_display_modes_install_output(target) };
    }
    cvr_host::vlog_to!(log,
        "SetFullscreenState intercepted: fullscreen={} target={}.\n",
        (fullscreen != 0) as i32,
        ptr(target)
    );
    if fullscreen != 0 {
        return DXGI_ERROR_NOT_CURRENTLY_AVAILABLE;
    }
    if orig.is_null() {
        return DXGI_ERROR_INVALID_CALL;
    }
    // SAFETY: DXGI's own SetFullscreenState.
    unsafe { core::mem::transmute::<*mut c_void, SetFullscreenStateFn>(orig)(swapchain, 0, target) }
}

/// The launcher's size, verbatim: nothing is recomputed here (the old aspect re-derivation cost 3.4 degrees of
/// vertical field on a Quest 3, see the C++ reference).
fn forced_size(name: &str, width: u32, height: u32) -> (u32, u32) {
    // SAFETY: a deferred present finishes before the buffers change; the forced sizes are the C++ half's getters.
    let (fw, fh) = unsafe {
        CyberpunkVR_WaitDeferredPresent();
        (GetForcedSwapchainWidth(), GetForcedSwapchainHeight())
    };
    let w = if fw != 0 { fw } else { width };
    let h = if fh != 0 { fh } else { height };
    if w != width || h != height {
        log(&format!("{name} override: {width}x{height} -> {w}x{h}\n"));
    }
    (w, h)
}
/// Release every held backbuffer reference across HUD, overlay, mirror, and XR before `ResizeBuffers*` or
/// primary swapchain recreation.
fn invalidate_swapchain_caches() {
    let r = rt();
    crate::hud_frame::invalidate();
    crate::rate_foveation::invalidate_output_size();
    overlay_invalidate_swapchain_resources();
    (r.desktop_mirror_invalidate)();
    cvr_xr::presented::cvr_xr_presented_release();
    crate::virtual_geometry::on_device_lost_or_resize();
}
unsafe extern "system" fn hooked_resize_buffers(
    swapchain: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: i32,
    flags: u32,
) -> HRESULT {
    let orig = original(swapchain, 13);
    let (sc_id, is_primary) = classify_primary(swapchain);
    if !is_primary {
        if orig.is_null() {
            return DXGI_ERROR_INVALID_CALL;
        }
        // SAFETY: DXGI's own ResizeBuffers for non-primary swapchains.
        return unsafe {
            core::mem::transmute::<*mut c_void, ResizeBuffersFn>(orig)(
                swapchain, count, width, height, format, flags,
            )
        };
    }
    // Must drain deferred presents BEFORE taking PRESENT_RESIZE_LOCK to avoid lock inversion.
    let (w, h) = forced_size("ResizeBuffers", width, height);
    let _guard = PRESENT_RESIZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    invalidate_swapchain_caches();
    let result = if orig.is_null() {
        DXGI_ERROR_INVALID_CALL
    } else {
        // SAFETY: DXGI's own ResizeBuffers.
        unsafe {
            core::mem::transmute::<*mut c_void, ResizeBuffersFn>(orig)(
                swapchain, count, w, h, format, flags,
            )
        }
    };
    if result.is_ok() {
        let actual = desc_of(swapchain);
        let actual_count = actual.map_or(0, |d| d.BufferCount);
        let actual_w = actual.map_or(w, |d| d.BufferDesc.Width);
        let actual_h = actual.map_or(h, |d| d.BufferDesc.Height);
        let actual_fmt = actual.map_or(format, |d| d.BufferDesc.Format.0);
        let (gen, reset_q) = {
            let mut reg = registry();
            let gen = reg.on_resize_buffers(sc_id, count, actual_count, actual_w, actual_h, actual_fmt);
            let q = reg.get(sc_id).map(|e| e.creation_queue.queue.0.as_raw());
            (gen, q)
        };
        if let Some(q) = reset_q {
            table::g_presentQueue.store(q, Release);
        }
        cvr_gpu::gpu_diag::boot_trace_event(&format!(
            "ResizeBuffers ok sc={:016X} gen={:?} reqCount={count} actualCount={actual_count} size={actual_w}x{actual_h} fmt={actual_fmt} resetQ={}",
            sc_id,
            gen,
            reset_q.map_or_else(|| "none".into(), |p| ptr(p))
        ));
        // SAFETY: primary game swapchain.
        unsafe { CyberpunkVR_RegisterRtvSwapchain(swapchain) };
    } else {
        cvr_gpu::gpu_diag::boot_trace_event(&format!(
            "ResizeBuffers failed sc={:016X} hr=0x{:08X}({}); keeping prior queue scheme",
            sc_id,
            result.0 as u32,
            cvr_gpu::gpu_diag::hr_name(result.0)
        ));
    }
    result
}
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn hooked_resize_buffers1(
    swapchain: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: i32,
    flags: u32,
    node_mask: *const u32,
    queues: *const *mut c_void,
) -> HRESULT {
    let orig = original(swapchain, 39);
    let (sc_id, is_primary) = classify_primary(swapchain);
    if !is_primary {
        if orig.is_null() {
            return DXGI_ERROR_INVALID_CALL;
        }
        // SAFETY: DXGI's own ResizeBuffers1 for non-primary swapchains.
        return unsafe {
            core::mem::transmute::<*mut c_void, ResizeBuffers1Fn>(orig)(
                swapchain, count, width, height, format, flags, node_mask, queues,
            )
        };
    }
    // Must drain deferred presents BEFORE taking PRESENT_RESIZE_LOCK to avoid lock inversion.
    let (w, h) = forced_size("ResizeBuffers1", width, height);
    let _guard = PRESENT_RESIZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let expected_count = if count != 0 {
        count
    } else {
        registry()
            .buffer_count_of(sc_id)
            .or_else(|| desc_of(swapchain).map(|d| d.BufferCount))
            .unwrap_or(0)
    };
    let parsed_queues: Option<Vec<QueueEntry>> = if !queues.is_null() && expected_count > 0 {
        let mut list = Vec::with_capacity(expected_count as usize);
        let mut all_ok = true;
        for i in 0..expected_count as usize {
            // SAFETY: caller's `ppPresentQueue` array has `expected_count` entries per DXGI spec.
            let q_raw = unsafe { *queues.add(i) };
            // SAFETY: validating COM queue entry.
            if let Some(qe) = unsafe { extract_direct_queue(q_raw) } {
                install_command_queue_diag_hook(qe.queue.0.as_raw());
                list.push(qe);
            } else {
                all_ok = false;
                break;
            }
        }
        all_ok.then_some(list)
    } else {
        None
    };
    invalidate_swapchain_caches();
    let result = if orig.is_null() {
        DXGI_ERROR_INVALID_CALL
    } else {
        // SAFETY: DXGI's own ResizeBuffers1.
        unsafe {
            core::mem::transmute::<*mut c_void, ResizeBuffers1Fn>(orig)(
                swapchain, count, w, h, format, flags, node_mask, queues,
            )
        }
    };
    if result.is_ok() {
        let actual = desc_of(swapchain);
        let actual_count = actual.map_or(expected_count, |d| d.BufferCount);
        let actual_w = actual.map_or(w, |d| d.BufferDesc.Width);
        let actual_h = actual.map_or(h, |d| d.BufferDesc.Height);
        let actual_fmt = actual.map_or(format, |d| d.BufferDesc.Format.0);
        let (gen, q0) = {
            let mut reg = registry();
            let gen = reg.on_resize_buffers1(
                sc_id,
                count,
                actual_count,
                actual_w,
                actual_h,
                actual_fmt,
                parsed_queues.as_deref(),
            );
            let q0 = reg
                .get(sc_id)
                .and_then(|e| e.buffer_queues.first())
                .map(|q| q.queue.0.as_raw());
            (gen, q0)
        };
        if let Some(q) = q0 {
            table::g_presentQueue.store(q, Release);
        }
        cvr_gpu::gpu_diag::boot_trace_event(&format!(
            "ResizeBuffers1 ok sc={:016X} gen={:?} reqCount={count} actualCount={actual_count} size={actual_w}x{actual_h} fmt={actual_fmt} explicitQueues={} q0={}",
            sc_id,
            gen,
            parsed_queues.as_ref().map_or(0, Vec::len),
            q0.map_or_else(|| "none".into(), |p| ptr(p))
        ));
        // SAFETY: primary game swapchain.
        unsafe { CyberpunkVR_RegisterRtvSwapchain(swapchain) };
    } else {
        cvr_gpu::gpu_diag::boot_trace_event(&format!(
            "ResizeBuffers1 failed sc={:016X} hr=0x{:08X}({}); keeping prior queue scheme",
            sc_id,
            result.0 as u32,
            cvr_gpu::gpu_diag::hr_name(result.0)
        ));
    }
    result
}

/// InstallSwapchainHooks: Present (8), SetFullscreenState (10), ResizeBuffers (13) and IDXGISwapChain3's ResizeBuffers1
/// (39).
#[no_mangle]
pub unsafe extern "C" fn cvr_swapchain_install_hooks(swapchain: *mut c_void) {
    // SAFETY: the C++ half's function; the game's swapchain and its vtables.
    unsafe {
        if swapchain.is_null() {
            return;
        }
        let (_, is_primary) = classify_primary(swapchain);
        if is_primary {
            CyberpunkVR_RegisterRtvSwapchain(swapchain);
        }
        let vt = *(swapchain as *const *mut *mut c_void);
        if vt.is_null() {
            return;
        }
        patch(vt, 8, hooked_present as *mut c_void);
        patch(vt, 10, hooked_set_fullscreen_state as *mut c_void);
        patch(vt, 13, hooked_resize_buffers as *mut c_void);
        if let Some(sc) = IDXGISwapChain::from_raw_borrowed(&swapchain) {
            if let Ok(sc3) = sc.cast::<IDXGISwapChain3>() {
                let vt3 = *(sc3.as_raw() as *const *mut *mut c_void);
                patch(vt3, 39, hooked_resize_buffers1 as *mut c_void);
            }
        }
    }
}

// ---- the factory ---------------------------------------------------------------------------------------------------

type FacCreateSwapChainFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut DXGI_SWAP_CHAIN_DESC,
    *mut *mut c_void,
) -> HRESULT;
type FacCreateSwapChainForHwndFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
struct NestedCreated {
    sc_id: usize,
    queue: QueueEntry,
}

thread_local! {
    /// Prevents double processing when an interposer/overlay factory (`sl.interposer.dll`) invokes `dxgi.dll`
    /// on the same thread during `CreateSwapChain*`.
    static CREATE_DEPTH: Cell<u32> = const { Cell::new(0) };
    static NESTED_CREATED: Cell<Option<NestedCreated>> = const { Cell::new(None) };
}

struct CreateDepthGuard;
impl CreateDepthGuard {
    fn enter() -> (Self, u32) {
        let prev = CREATE_DEPTH.with(|d| {
            let v = d.get();
            d.set(v + 1);
            v
        });
        (Self, prev)
    }
}
impl Drop for CreateDepthGuard {
    fn drop(&mut self) {
        CREATE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// One-time pre-swapchain init (OS input, live controls, OpenXR early instance, launcher fit).
/// Deliberately does NOT wire D3D12 graphics (done post-success) and does NOT call `GpuDiagBeforeDevice`
/// (which already ran before `D3D12CreateDevice` in `stereo_start.rs`).
unsafe fn run_early_init_once() {
    static EARLY: AtomicBool = AtomicBool::new(false);
    if EARLY.compare_exchange(false, true, SeqCst, SeqCst).is_ok() {
        // SAFETY: one-time startup sequence before forced swapchain sizing.
        unsafe {
            cvr_os_input_install();
            PrepareStartupLiveControls();
            InitOpenXREarly(); // creates the XR instance/session; InitGraphics needs it
            FitLauncherResolutionToRuntime(); // before the swapchain is sized from the pick
        }
    }
}

/// Wire D3D12 device/queue into XR, overlay, desktop mirror, depth capture, and ECL hooks AFTER `CreateSwapChain*`
/// has succeeded and the swapchain has been promoted to primary.
///
/// OpenXR `InitGraphics` (and `SUBMIT.device`/`SUBMIT.queue`) stays strictly write-once; subsequent primary
/// swapchain recreations invalidate backbuffer caches and update fallback overlay/mirror queues without mutating
/// `SUBMIT.queue`.
unsafe fn wire_primary_graphics(entry: &QueueEntry, replaced_primary: bool) {
    let r = rt();
    let d = entry.device.0.as_raw();
    let q = entry.queue.0.as_raw();
    static XR_WIRED: AtomicBool = AtomicBool::new(false);
    static LAST_DEVICE_ID: AtomicUsize = AtomicUsize::new(0);
    let first_time = XR_WIRED.compare_exchange(false, true, SeqCst, SeqCst).is_ok();
    let prev_dev = LAST_DEVICE_ID.swap(entry.device_id, AcqRel);
    let device_changed = prev_dev != entry.device_id;

    // SAFETY: live device and DIRECT queue.
    unsafe { cvr_gpu::gpu_diag::cvr_dred_remember_device(d) };
    install_command_queue_diag_hook(q);
    table::g_presentQueue.store(q, Release);

    if first_time {
        log(&format!(
            "PluginBootstrap: primary confirmed device={} queue={}\n",
            ptr(d),
            ptr(q)
        ));
        (r.xr_init_graphics)(d, q);
        overlay_set_device_and_queue(d, q);
        (r.desktop_mirror_set_device_and_queue)(d, q);
        install_depth_capture_hooks(d);
        // The device came from the queue the GAME passed: the game-facing one (wrapped under a capture layer).
        // SAFETY: the C++ half's function.
        unsafe { RegisterGameFacingListVtable(d) };
    } else {
        if device_changed {
            install_depth_capture_hooks(d);
            // SAFETY: live device.
            unsafe { RegisterGameFacingListVtable(d) };
        }
        overlay_set_device_and_queue(d, q);
        (r.desktop_mirror_set_device_and_queue)(d, q);
        if replaced_primary {
            invalidate_swapchain_caches();
        }
    }
}

/// Confirm a newly created swapchain AFTER `CreateSwapChain*` returned `S_OK`.
unsafe fn confirm_created_swapchain(
    swapchain: *mut c_void,
    hwnd: *mut c_void,
    candidate: CandidateInfo,
    outer_queue: Option<QueueEntry>,
    nested: Option<NestedCreated>,
) {
    if swapchain.is_null() {
        return;
    }
    let Some(sc) = (unsafe { IDXGISwapChain::from_raw_borrowed(&swapchain) }) else {
        return;
    };
    let sc_id = com_identity(sc);
    let mut chosen_queue = outer_queue;
    if let (Some(outer), Some(inner)) = (chosen_queue.as_ref(), nested.as_ref()) {
        if inner.sc_id == sc_id && inner.queue.id != outer.id {
            log(&format!(
                "PluginBootstrap: nested CreateSwapChain substituted queue {} -> {} on sc={:016X}; using actual DXGI queue\n",
                ptr(outer.queue.0.as_raw()),
                ptr(inner.queue.queue.0.as_raw()),
                sc_id
            ));
            chosen_queue = Some(inner.queue.clone());
        }
    }
    let Some(queue_entry) = chosen_queue else {
        return;
    };

    let actual_desc = unsafe { sc.GetDesc() }.ok();
    let final_hwnd = actual_desc
        .map(|d| d.OutputWindow.0)
        .filter(|h| !h.is_null())
        .unwrap_or(hwnd);
    if is_our_own_window(final_hwnd) {
        return;
    }
    let buf_count = actual_desc.map_or(candidate.buffer_count.max(1), |d| d.BufferCount.max(1));
    let width = actual_desc.map_or(candidate.desc_width, |d| d.BufferDesc.Width);
    let height = actual_desc.map_or(candidate.desc_height, |d| d.BufferDesc.Height);
    let format = actual_desc.map_or(0, |d| d.BufferDesc.Format.0);

    let outcome = {
        let mut reg = registry();
        let alive = primary_hwnd_is_alive(&reg);
        reg.register_created(
            sc_id,
            final_hwnd as usize,
            queue_entry.device_id,
            queue_entry.clone(),
            buf_count,
            width,
            height,
            format,
            candidate.is_eligible_primary(),
            alive,
        )
    };

    // SAFETY: live swapchain.
    unsafe { attach_destruction_sentinel(sc, sc_id) };

    cvr_gpu::gpu_diag::boot_trace_event(&format!(
        "CreateSwapChain ok sc={:016X} gen={} primary={} replaced={} eligible={} hwnd={} size={width}x{height} buffers={buf_count} fmt={format} dev={} q={}",
        sc_id,
        outcome.generation,
        outcome.is_primary as i32,
        outcome.replaced_previous_primary as i32,
        candidate.is_eligible_primary() as i32,
        ptr(final_hwnd),
        ptr(queue_entry.device.0.as_raw()),
        ptr(queue_entry.queue.0.as_raw()),
    ));

    if !outcome.is_primary {
        return;
    }

    // SAFETY: promoted primary game swapchain with validated device and DIRECT queue.
    unsafe {
        wire_primary_graphics(&queue_entry, outcome.replaced_previous_primary);
        plugin_post_swapchain(swapchain, final_hwnd);
    }
}

/// ...and everything after, on the primary swapchain that came back: the window fitted to the monitor (the backbuffer
/// stays at the forced size), the overlay bound, the swapchain's hooks.
unsafe fn plugin_post_swapchain(swapchain: *mut c_void, hwnd: *mut c_void) {
    if swapchain.is_null() || is_our_own_window(hwnd) {
        return;
    }
    let r = rt();
    if !hwnd.is_null() {
        // SAFETY: the C++ half's getters.
        let (mut win_w, mut win_h) = unsafe { (GetForcedWindowWidth(), GetForcedWindowHeight()) };
        let (mut win_x, mut win_y) = (0, 0);
        let mut place = false;
        // SAFETY: as above.
        if win_w == unsafe { GetForcedDisplayModeWidth() } {
            win_w = 0; // not a real window override
        }
        if win_w == 0 {
            let mut rect = RECT::default();
            if (r.desktop_monitor_window_rect)(hwnd, &mut rect) {
                win_w = (rect.right - rect.left) as u32;
                win_h = (rect.bottom - rect.top) as u32;
                win_x = rect.left;
                win_y = rect.top;
                place = true;
            }
        }
        if win_w != 0 && win_h != 0 {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, SWP_NOMOVE, SWP_NOZORDER,
            };
            // SAFETY: the game's window.
            unsafe {
                SetWindowPos(
                    hwnd,
                    core::ptr::null_mut(),
                    win_x,
                    win_y,
                    win_w as i32,
                    win_h as i32,
                    SWP_NOZORDER | if place { 0 } else { SWP_NOMOVE },
                )
            };
            log(&format!(
                "PluginBootstrap: desktop window set to {win_w}x{win_h}\n"
            ));
        }
    }
    if !hwnd.is_null() {
        // SAFETY: the C++ half's g_gameHwnd.
        unsafe { *r.game_hwnd = hwnd };
        overlay_set_window(hwnd);
    }
    // SAFETY: the game's swapchain.
    unsafe { cvr_swapchain_install_hooks(swapchain) };
    // SAFETY: a one-time install.
    unsafe { cvr_os_input_install() };
    log(&format!(
        "PluginBootstrap: swapchain hooked, overlay bound to {}\n",
        ptr(hwnd)
    ));
}

unsafe extern "system" fn detour_fac_create_swapchain(
    this: *mut c_void,
    device: *mut c_void,
    desc: *mut DXGI_SWAP_CHAIN_DESC,
    out: *mut *mut c_void,
) -> HRESULT {
    let orig_ptr = original(this, 10);
    if orig_ptr.is_null() {
        return DXGI_ERROR_INVALID_CALL;
    }
    // SAFETY: per-vtable original CreateSwapChain.
    let orig: FacCreateSwapChainFn = unsafe { core::mem::transmute(orig_ptr) };
    let (_depth_guard, prev_depth) = CreateDepthGuard::enter();

    if prev_depth > 0 {
        let hr = unsafe { orig(this, device, desc, out) };
        if hr.is_ok() && !out.is_null() && unsafe { !(*out).is_null() } {
            if let Some(qe) = unsafe { extract_direct_queue(device) } {
                let sc_id = com_identity_raw(unsafe { *out });
                NESTED_CREATED.with(|c| c.set(Some(NestedCreated { sc_id, queue: qe })));
            }
        }
        return hr;
    }

    NESTED_CREATED.with(|c| c.set(None));
    // SAFETY: the game's arguments; the factory's original.
    unsafe {
        let (hwnd, dw, dh, bc) = desc.as_ref().map_or(
            (core::ptr::null_mut(), 0, 0, 0),
            |d| (d.OutputWindow.0, d.BufferDesc.Width, d.BufferDesc.Height, d.BufferCount),
        );
        let (candidate, queue_entry) = inspect_candidate(device, hwnd, dw, dh, bc);
        let should_override = {
            let reg = registry();
            reg.should_override_create(&candidate, primary_hwnd_is_alive(&reg))
        };
        let mut local: Option<DXGI_SWAP_CHAIN_DESC> = desc.as_ref().copied();
        let mut use_desc = desc;
        if should_override {
            run_early_init_once();
            let (fw, fh) = (GetForcedDisplayModeWidth(), GetForcedDisplayModeHeight());
            if let (Some(d), Some(local)) = (desc.as_ref(), local.as_mut()) {
                let mut changed = false;
                if fw != 0 && fh != 0 {
                    local.BufferDesc.Width = fw;
                    local.BufferDesc.Height = fh;
                    changed = true;
                    log(&format!(
                        "CreateSwapChain override: {}x{} -> {}x{}\n",
                        d.BufferDesc.Width, d.BufferDesc.Height, fw, fh
                    ));
                }
                if !local.Windowed.as_bool() {
                    local.Windowed = true.into();
                    changed = true;
                }
                if changed {
                    use_desc = local;
                }
            }
        }
        let hr = orig(this, device, use_desc, out);
        let nested = NESTED_CREATED.with(|c| c.take());
        if hr.is_ok() && !out.is_null() && !(*out).is_null() {
            confirm_created_swapchain(
                *out,
                use_desc
                    .as_ref()
                    .map_or(core::ptr::null_mut(), |d| d.OutputWindow.0),
                candidate,
                queue_entry,
                nested,
            );
        } else {
            cvr_gpu::gpu_diag::boot_trace_event(&format!(
                "CreateSwapChain failed hr=0x{:08X}({}) hwnd={}",
                hr.0 as u32,
                cvr_gpu::gpu_diag::hr_name(hr.0),
                ptr(hwnd)
            ));
        }
        hr
    }
}

unsafe extern "system" fn detour_fac_create_swapchain_for_hwnd(
    this: *mut c_void,
    device: *mut c_void,
    hwnd: *mut c_void,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen: *const c_void,
    restrict: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let orig_ptr = original(this, 15);
    if orig_ptr.is_null() {
        return DXGI_ERROR_INVALID_CALL;
    }
    // SAFETY: per-vtable original CreateSwapChainForHwnd.
    let orig: FacCreateSwapChainForHwndFn = unsafe { core::mem::transmute(orig_ptr) };
    let (_depth_guard, prev_depth) = CreateDepthGuard::enter();

    if prev_depth > 0 {
        let hr = unsafe { orig(this, device, hwnd, desc, fullscreen, restrict, out) };
        if hr.is_ok() && !out.is_null() && unsafe { !(*out).is_null() } {
            if let Some(qe) = unsafe { extract_direct_queue(device) } {
                let sc_id = com_identity_raw(unsafe { *out });
                NESTED_CREATED.with(|c| c.set(Some(NestedCreated { sc_id, queue: qe })));
            }
        }
        return hr;
    }

    NESTED_CREATED.with(|c| c.set(None));
    // SAFETY: the game's arguments; the factory's original.
    unsafe {
        // Our own mirror/dummy windows go straight through.
        if is_our_own_window(hwnd) {
            return orig(this, device, hwnd, desc, fullscreen, restrict, out);
        }
        let (dw, dh, bc) = desc.as_ref().map_or((0, 0, 0), |d| (d.Width, d.Height, d.BufferCount));
        let (candidate, queue_entry) = inspect_candidate(device, hwnd, dw, dh, bc);
        let should_override = {
            let reg = registry();
            reg.should_override_create(&candidate, primary_hwnd_is_alive(&reg))
        };
        let mut local: Option<DXGI_SWAP_CHAIN_DESC1> = desc.as_ref().copied();
        let mut use_desc = desc;
        if should_override {
            run_early_init_once();
            let (fw, fh) = (GetForcedSwapchainWidth(), GetForcedSwapchainHeight());
            if let (Some(d), Some(local), true) = (desc.as_ref(), local.as_mut(), fw != 0 && fh != 0) {
                local.Width = fw;
                local.Height = fh;
                use_desc = local;
                log(&format!(
                    "CreateSwapChainForHwnd override: {}x{} -> {}x{}\n",
                    d.Width, d.Height, fw, fh
                ));
            }
        }
        let hr = orig(this, device, hwnd, use_desc, fullscreen, restrict, out);
        let nested = NESTED_CREATED.with(|c| c.take());
        if hr.is_ok() && !out.is_null() && !(*out).is_null() {
            confirm_created_swapchain(*out, hwnd, candidate, queue_entry, nested);
        } else {
            cvr_gpu::gpu_diag::boot_trace_event(&format!(
                "CreateSwapChainForHwnd failed hr=0x{:08X}({}) hwnd={}",
                hr.0 as u32,
                cvr_gpu::gpu_diag::hr_name(hr.0),
                ptr(hwnd)
            ));
        }
        hr
    }
}

/// Patch EVERY distinct DXGI factory vtable the game creates (`dxgi.dll`, `sl.interposer.dll`, overlays):
/// `CreateSwapChain` (slot 10) and `CreateSwapChainForHwnd` (slot 15), keyed per `(vtable, slot)` in
/// `cvr_engine::vtable` so distinct factories never overwrite each other's originals.
unsafe fn hook_factory_vtable(factory: *mut c_void) -> bool {
    // SAFETY: the factory the game was handed.
    let Some(unknown) = (unsafe { windows::core::IUnknown::from_raw_borrowed(&factory) }) else {
        return false;
    };
    if let Ok(f2) = unknown.cast::<IDXGIFactory2>() {
        // SAFETY: live IDXGIFactory2 vtable.
        unsafe {
            let vt = *(f2.as_raw() as *const *mut *mut c_void);
            if vt.is_null() {
                return false;
            }
            let newly_a = cvr_engine::vtable::original(vt, 10).is_null();
            let newly_b = cvr_engine::vtable::original(vt, 15).is_null();
            let a = patch(vt, 10, detour_fac_create_swapchain as *mut c_void);
            let b = patch(vt, 15, detour_fac_create_swapchain_for_hwnd as *mut c_void);
            if newly_a || newly_b {
                log(&format!(
                    "PluginBootstrap: factory2 vtable={} hooked csc={} cscfh={} fac={}\n",
                    ptr(vt),
                    a as i32,
                    b as i32,
                    ptr(factory)
                ));
            }
            return a || b;
        }
    }
    if let Ok(f) = unknown.cast::<IDXGIFactory>() {
        // SAFETY: live IDXGIFactory vtable.
        unsafe {
            let vt = *(f.as_raw() as *const *mut *mut c_void);
            if vt.is_null() {
                return false;
            }
            let newly = cvr_engine::vtable::original(vt, 10).is_null();
            let a = patch(vt, 10, detour_fac_create_swapchain as *mut c_void);
            if newly {
                log(&format!(
                    "PluginBootstrap: factory vtable={} hooked csc={} fac={}\n",
                    ptr(vt),
                    a as i32,
                    ptr(factory)
                ));
            }
            return a;
        }
    }
    false
}

type CreateFactoryFn = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type CreateFactory2Fn = unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> HRESULT;
/// Separate original slots for `dxgi.dll` (0..3) and `sl.interposer.dll` (3..6) so hooking `dxgi.dll`
/// never blocks hooking Streamline's interposer exports.
static ORIG_CREATE_FACTORY: [AtomicUsize; 6] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static HOOKED_FACTORY_TARGETS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

unsafe fn call_factory_trampoline(slot: usize, riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe {
        let hr = core::mem::transmute::<usize, CreateFactoryFn>(
            ORIG_CREATE_FACTORY[slot].load(SeqCst),
        )(riid, pp);
        if hr.is_ok() && !pp.is_null() && !(*pp).is_null() {
            hook_factory_vtable(*pp);
        }
        hr
    }
}
unsafe fn call_factory2_trampoline(
    slot: usize,
    flags: u32,
    riid: *const GUID,
    pp: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let hr = core::mem::transmute::<usize, CreateFactory2Fn>(
            ORIG_CREATE_FACTORY[slot].load(SeqCst),
        )(flags, riid, pp);
        if hr.is_ok() && !pp.is_null() && !(*pp).is_null() {
            hook_factory_vtable(*pp);
        }
        hr
    }
}
unsafe extern "system" fn hook_dxgi_create_factory(riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory_trampoline(0, riid, pp) }
}
unsafe extern "system" fn hook_dxgi_create_factory1(riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory_trampoline(1, riid, pp) }
}
unsafe extern "system" fn hook_dxgi_create_factory2(flags: u32, riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory2_trampoline(2, flags, riid, pp) }
}
unsafe extern "system" fn hook_sl_create_factory(riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory_trampoline(3, riid, pp) }
}
unsafe extern "system" fn hook_sl_create_factory1(riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory_trampoline(4, riid, pp) }
}
unsafe extern "system" fn hook_sl_create_factory2(flags: u32, riid: *const GUID, pp: *mut *mut c_void) -> HRESULT {
    unsafe { call_factory2_trampoline(5, flags, riid, pp) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(core::iter::once(0)).collect()
}
fn env_is_one(name: &CStr) -> bool {
    let mut value = [0u8; 8];
    // SAFETY: a lookup into our buffer.
    unsafe {
        windows_sys::Win32::System::Environment::GetEnvironmentVariableA(
            name.as_ptr() as *const u8,
            value.as_mut_ptr(),
            8,
        ) > 0
            && value[0] == b'1'
    }
}

/// The three factory exports of `module` (resolved through RenderDoc when a capture layer is resident, so the factory
/// the game gets is the wrapped one). `base_slot` is 0 for `dxgi.dll`, 3 for `sl.interposer.dll`.
fn hook_factory_exports_in(module: &str, base_slot: usize) {
    let name_w = wide(module);
    // SAFETY: a module query.
    let m = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name_w.as_ptr()) };
    if m.is_null() {
        return;
    }
    let targets: [(&CStr, usize); 3] = if base_slot == 0 {
        [
            (c"CreateDXGIFactory", hook_dxgi_create_factory as *const () as usize),
            (c"CreateDXGIFactory1", hook_dxgi_create_factory1 as *const () as usize),
            (c"CreateDXGIFactory2", hook_dxgi_create_factory2 as *const () as usize),
        ]
    } else {
        [
            (c"CreateDXGIFactory", hook_sl_create_factory as *const () as usize),
            (c"CreateDXGIFactory1", hook_sl_create_factory1 as *const () as usize),
            (c"CreateDXGIFactory2", hook_sl_create_factory2 as *const () as usize),
        ]
    };
    for (i, (name, detour)) in targets.into_iter().enumerate() {
        let slot = base_slot + i;
        let target = render_doc_resolve_hook_target(m, name.as_ptr());
        if target.is_null() || ORIG_CREATE_FACTORY[slot].load(SeqCst) != 0 {
            continue;
        }
        {
            let seen = HOOKED_FACTORY_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
            if seen.contains(&(target as usize)) {
                continue;
            }
        }
        // SAFETY: MinHook on the export.
        let ok = unsafe {
            MH_CreateHook(
                target,
                detour as *mut c_void,
                ORIG_CREATE_FACTORY[slot].as_ptr() as *mut *mut c_void,
            ) == MH_OK
                && MH_EnableHook(target) == MH_OK
        };
        if ok {
            HOOKED_FACTORY_TARGETS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(target as usize);
            log(&format!(
                "PluginBootstrap: hooked {}!{}\n",
                module,
                name.to_string_lossy()
            ));
            // ...and OPTIONALLY tell a resident capture layer that ITS original is our trampoline (off by default: it
            // was seen to kill the game; CPVR_RD_CHAIN=1 tries it again under a debugger).
            if env_is_one(c"CPVR_RD_CHAIN") {
                let ansi = std::ffi::CString::new(module).unwrap_or_default();
                render_doc_chain_behind_hook(
                    ansi.as_ptr(),
                    name.as_ptr(),
                    ORIG_CREATE_FACTORY[slot].load(SeqCst) as *mut c_void,
                );
            }
        }
    }
}

/// CyberpunkVRPort_PluginBootstrap: from the plugin entry, as early as possible -- the game must still be ahead of its
/// own CreateDXGIFactory call.
#[no_mangle]
pub extern "C" fn cvr_swapchain_plugin_bootstrap() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        return;
    }
    // SAFETY: MinHook's initialisation.
    let st = unsafe { MH_Initialize() };
    if st != MH_OK && st != MH_ERROR_ALREADY_INITIALIZED {
        log(&format!("PluginBootstrap: MH_Initialize failed {st}\n"));
        return;
    }
    // Device-initialisation observers go in synchronously while RED4ext loads the plugin.
    install_stage_pre_device();
    // Before anything touches NVAPI: RenderDoc's switch that lets it through (a no-op without a capture layer).
    // SAFETY: a plain query.
    unsafe { cvr_gpu::renderdoc_bridge::cvr_renderdoc_allow_nvapi() };
    // A capture layer in the process is only named in the log; CPVR_NO_FACTORY_HOOKS=1 is the one thing that disarms
    // the factory hooks (stereo, the mirror and the forced FOV are built on them).
    let capture = [
        "ngfx-capture-interception.dll",
        "ngfx-capture-injection.dll",
    ]
    .into_iter()
    .find(|m| {
        let w = wide(m);
        // SAFETY: a module query.
        !unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(w.as_ptr()) }
            .is_null()
    });
    let mut value = [0u8; 8];
    // SAFETY: a lookup into our buffer.
    let have_var = unsafe {
        windows_sys::Win32::System::Environment::GetEnvironmentVariableA(
            c"CPVR_NO_FACTORY_HOOKS".as_ptr() as *const u8,
            value.as_mut_ptr(),
            8,
        )
    } > 0;
    if have_var && value[0] == b'1' {
        log(&format!(
            "PluginBootstrap: factory exports left unhooked ({}) -- stereo and the mirror will not work, the render and the capture will. capture layer: {}\n",
            "CPVR_NO_FACTORY_HOOKS=1",
            capture.unwrap_or("none")
        ));
        return;
    }
    if let Some(layer) = capture {
        log(&format!(
            "PluginBootstrap: capture layer {layer} is resident and the factory hooks are ON -- stereo, the mirror and the forced FOV work; a capture from Nsight has been seen to crash inside that layer.\n"
        ));
    }
    // Both the real DXGI and Streamline's interposer: with frame generation the game talks to the interposer's exports.
    hook_factory_exports_in("dxgi.dll", 0);
    hook_factory_exports_in("sl.interposer.dll", 3);
}

// ---- the helpers the other swapchain files use -------------------------------------------------------------------

/// # Safety
/// `out_w` and `out_h` are writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_swapchain_fit_render_size(
    rw: u32,
    rh: u32,
    mw: u32,
    mh: u32,
    out_w: *mut u32,
    out_h: *mut u32,
) {
    let (w, h) = crate::swapchain_fit::fit_render_size_inside_bounds(rw, rh, mw, mh);
    // SAFETY: the caller's slots.
    unsafe {
        *out_w = w;
        *out_h = h;
    }
}

/// DebugName: the ANSI name when there is one, else the wide one converted to UTF-8 into `buffer`.
///
/// # Safety
/// `ansi` and `wide` are null or NUL-terminated; `buffer` holds `size` bytes (or is null).
#[no_mangle]
pub unsafe extern "C" fn cvr_swapchain_debug_name(
    ansi: *const c_char,
    wide: *const u16,
    buffer: *mut c_char,
    size: usize,
) -> *const c_char {
    // SAFETY: the caller's strings and buffer.
    unsafe {
        if !ansi.is_null() && *ansi != 0 {
            return ansi;
        }
        if wide.is_null() {
            return c"<unnamed>".as_ptr();
        }
        if buffer.is_null() || size == 0 {
            return c"<invalid-buffer>".as_ptr();
        }
        let written = windows_sys::Win32::Globalization::WideCharToMultiByte(
            windows_sys::Win32::Globalization::CP_UTF8,
            0,
            wide,
            -1,
            buffer as *mut u8,
            size as i32,
            core::ptr::null(),
            core::ptr::null_mut(),
        );
        if written > 0 {
            buffer
        } else {
            c"<wide-conversion-failed>".as_ptr()
        }
    }
}

/// The game's `RenderDevice::ReflexSleep` (sub_1433E0990, called once per frame on GameThread at the end of
/// `CBaseEngine::Tick` on all GPU vendors): runs original first, then sleeps for framegen's phase-locked GameThread
/// pacing strictly BEFORE the next frame's `PatchCamera`.
#[allow(non_upper_case_globals)]
pub static mut cvr_framegen_gt_sleep_original: usize = 0;

/// # Safety
/// Called by the engine in place of `sub_1433E0990`, with its arguments.
pub unsafe extern "C" fn cvr_framegen_gt_sleep(device: *mut c_void, frame_id: u32) {
    let tick_end = cvr_gpu::framegen_core::cvr_framegen_now_ms();
    // SAFETY: written once during detour install before the hook fires; called with the engine's own arguments.
    unsafe {
        let orig = cvr_framegen_gt_sleep_original;
        if orig != 0 {
            let f: unsafe extern "C" fn(*mut c_void, u32) = core::mem::transmute(orig);
            crate::game_thread_queues::sleeps(|| f(device, frame_id));
        }
    }
    cvr_gpu::framegen_core::pace_game_thread(tick_end);
}

/// The direct queue handed to the game's swapchain, published by depth_capture.
pub(crate) fn game_present_queue() -> *mut c_void {
    table::g_presentQueue.load(Relaxed)
}

// ---- the hub's table (formerly src/Hooks/SwapChain.cpp's): the state it reads and the subsystems it calls, in the
// hub's order -- Rust's directly, the OpenXR manager's and the GPU frame timer's through the C++ half's services
mod table {
    use super::Runtime;
    use core::ffi::c_void;
    use core::sync::atomic::AtomicPtr;
    use windows::Win32::Foundation::RECT;

    /// std::atomic<void*> g_presentQueue: the queue the game presents on (the queue observer's, DepthCapture.cpp's).
    #[export_name = "?g_presentQueue@@3U?$atomic@PEAX@std@@A"]
    #[allow(non_upper_case_globals)]
    pub static g_presentQueue: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
    #[allow(non_upper_case_globals)]
    unsafe extern "C" {
        /// HWND g_gameHwnd (src/Hooks/OsInput.cpp).
        #[link_name = "?g_gameHwnd@@3PEAUHWND__@@EA"]
        static mut g_gameHwnd: *mut c_void;
    }
    unsafe extern "C" fn metrics() -> bool {
        // framegen's statistics or the frame profiler (frame_profiler.rs)
        cvr_gpu::framegen_core::cvr_framegen_metrics_enabled() || crate::frame_profiler::on()
    }
    unsafe extern "C" fn on_gpu_frame(ms: f64) {
        crate::frame_profiler::gpu_frame(ms);
        cvr_gpu::framegen_core::cvr_framegen_on_gpu_frame(ms)
    }
    /// cvr::framegen::FinishGpuFrame under the image-submission lock.
    extern "C" fn finish_gpu_frame() {
        cvr_host::submission::cvr_image_submission_lock();
        // SAFETY: the frame timer's callbacks of their types.
        unsafe { cvr_gpu::frame_timer::cvr_gpu_frame_timer_finish(super::game_present_queue(), metrics, on_gpu_frame) };
        cvr_host::submission::cvr_image_submission_unlock();
    }
    extern "C" fn gpu_profile_poll() {
        cvr_gpu::stage_profile::cvr_gpu_stage_poll()
    }
    extern "C" fn scene_profile_poll() {
        cvr_gpu::scene_profile::cvr_scene_profile_poll()
    }
    extern "C" fn pair_probe_poll() {
        crate::pair_probe::cvr_pair_probe_poll()
    }
    extern "C" fn cascades_poll() {
        cvr_gpu::mono_cascades::cvr_mono_cascades_poll()
    }
    extern "C" fn xr_on_present(swap_chain: *mut c_void) {
        crate::xr_present_host::on_present(swap_chain)
    }
    extern "C" fn xr_pump_inline_frame() {
        crate::xr_manager_loop::pump_inline_frame()
    }
    extern "C" fn xr_report_frame_rates() {
        crate::xr_manager_loop::report_frame_rates()
    }
    /// DesktopMirrorRender: only with a swapchain and a window.
    extern "C" fn desktop_mirror_render(swap_chain: *mut c_void, hwnd: *mut c_void) {
        if !swap_chain.is_null() && !hwnd.is_null() {
            // The launcher's windowed outputs: the window is the player's, set up on its own thread at the first
            // present (cvr_settings::desktop_window).
            let free = cvr_settings::desktop_window::free();
            cvr_gpu::desktop_mirror::PLAYER_WINDOW.store(free, core::sync::atomic::Ordering::Relaxed);
            if free {
                // SAFETY: plain getters.
                let (w, h) = unsafe { (super::GetForcedDisplayModeWidth(), super::GetForcedDisplayModeHeight()) };
                cvr_settings::desktop_window::on_present(hwnd as _, w, h);
            }
            // SAFETY: the game's swapchain and window.
            unsafe { cvr_gpu::desktop_mirror::cvr_desktop_mirror_render(swap_chain, hwnd) }
        }
    }
    extern "C" fn desktop_mirror_invalidate() {
        cvr_gpu::desktop_mirror::cvr_desktop_mirror_invalidate()
    }
    extern "C" fn xr_init_graphics(device: *mut c_void, queue: *mut c_void) {
        crate::xr_manager_loop::init_graphics(device, queue);
    }
    extern "C" fn desktop_mirror_set_device_and_queue(device: *mut c_void, queue: *mut c_void) {
        // SAFETY: the game's device and queue (or null).
        unsafe { cvr_gpu::desktop_mirror::cvr_desktop_mirror_set_device_and_queue(device, queue) }
    }
    /// GetDesktopMonitorWindowRect(hwnd, rect): the window's rectangle on its monitor, no monitor or target rectangle.
    extern "C" fn desktop_monitor_window_rect(hwnd: *mut c_void, rect: *mut RECT) -> bool {
        // SAFETY: the caller's window and rectangle.
        unsafe {
            cvr_gpu::desktop_mirror::cvr_desktop_monitor_window_rect(hwnd, rect.cast(), core::ptr::null_mut(), core::ptr::null_mut())
        }
    }
    use crate::moved_globals::{g_cursorClipped, g_eclDistinctQueues, g_eclPresentCalls, g_eclPresentLists, g_eclTotalCalls, g_eclTotalLists};
    pub(super) static RT: Runtime = Runtime {
        game_hwnd: &raw mut g_gameHwnd,
        cursor_clipped: (&raw const g_cursorClipped).cast::<bool>(),
        present_queue: &raw const g_presentQueue,
        ecl_total_calls: &raw const g_eclTotalCalls,
        ecl_total_lists: &raw const g_eclTotalLists,
        ecl_present_calls: &raw const g_eclPresentCalls,
        ecl_present_lists: &raw const g_eclPresentLists,
        ecl_distinct_queues: &raw const g_eclDistinctQueues,
        finish_gpu_frame,
        gpu_profile_poll,
        scene_profile_poll,
        pair_probe_poll,
        cascades_poll,
        xr_on_present,
        xr_pump_inline_frame,
        xr_report_frame_rates,
        desktop_mirror_render,
        desktop_mirror_invalidate,
        xr_init_graphics,
        desktop_mirror_set_device_and_queue,
        desktop_monitor_window_rect,
    };
}
