//! The submission chain and the deferred Present (formerly src/Stereo/SubmitChain.cpp; the file keeps the exported
//! switches and counters and the three detours' registration). Each render submission point (sub_1438F0310) is run
//! through a builder of the port's own whose first stage waits for the previous point's last stage (and the caller's),
//! so the points submit in order without the render thread waiting on each; a job of the port's marks each point
//! submitted. The presenting view's Present node (sub_1433F26A0), once the presenting output has been steady for 60
//! frames in the world (the second view's graph ran, or engine stereo draws both eyes), is deferred: the Present runs
//! as an engine job after the chain's tail, the node returning at once. Whatever must not overtake them waits: the next point, the next Present node, the next view job
//! builder (sub_140B603D8), and the packet code (CyberpunkVR_WaitDeferredPresentForPackets).
#![allow(unsafe_op_in_unsafe_fn)]
use crate::stereo_profiler::cvr_stereo_prof_now as prof_now;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering::*};
use std::cell::Cell;
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};

#[allow(non_upper_case_globals)]
extern "C" {
    /// 0 off, 1 the chain (the view job builder waits too), 2 the chain without that wait.
    static CyberpunkVR_SubmitChain: AtomicU32;
    static CyberpunkVR_SubmitChainStats: [AtomicU64; 8];
    static CyberpunkVR_SubmitChainPriority: AtomicI32;
    static CyberpunkVR_SubmitChainDeferPresent: AtomicU32;
    static CyberpunkVR_DeferredPresentStats: [AtomicU64; 8];
    static CyberpunkVR_DeferredPresentGate: [AtomicU64; 4];
    static CyberpunkVR_DeferredPresentPacketWaits: [AtomicU64; 2];
    fn cvr_cpp_stereo_log(text: *const core::ffi::c_char);
    fn GetMenuMode() -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn InvalidateRect(window: *mut c_void, rect: *const c_void, erase: i32) -> i32;
}

/// (builder, prio, prio2, tag): fresh after/done counters
const BUILDER_INIT_RVA: usize = 0x380C070;
/// (builder, &last): hands over the last stage's counter
const BUILDER_FINISH_RVA: usize = 0x380C3B0;
/// (&counter): drops one reference (sub_14380C020)
const COUNTER_RELEASE_RVA: usize = 0x380C020;
/// (dispatcher, job, prio, after, done)
const JOB_SCHEDULE_RVA: usize = 0x3810050;
const DISPATCHER_RVA: usize = 0x4FD3CF8;
/// (&out_counter, tag): allocates a counter with one reference into *out_counter (sub_14380BF40)
#[allow(dead_code)]
const COUNTER_NEW_RVA: usize = 0x380BF40;
/// the render device the Present node calls
const RENDER_DEVICE_RVA: usize = 0x4FC2BE0;
/// 2.51 inlined XeSS frame-generation present-id update into PRESENT_NODE (0x33F2724..0x33F2778):
/// IAT slots for xefgSwapChainGetLastPresentStatus and xefgSwapChainSetPresentId.
const XEFG_GET_STATUS_IAT_RVA: usize = 0x42605C8;
const XEFG_SET_PRESENT_ID_IAT_RVA: usize = 0x42605E0;
/// (&swapchain id, -, sync interval)
const SWAPCHAIN_PRESENT_RVA: usize = 0x38FC200;
const BUILDER_TAG: usize = 8;
const BUILDER_AFTER: usize = 16;
const BUILDER_PRIO: usize = 40;
const BUILDER_PRIO2: usize = 41;
const COUNTER_PENDING: usize = 24;
/// Frames the presenting output must have been the same before its Present is deferred.
const STEADY_FRAMES: u64 = 60;

/// The engine's job record (what the schedule copies).
#[repr(C)]
struct EngineJob {
    f: unsafe extern "C" fn(*mut c_void, *mut c_void),
    data: *mut c_void,
    name: *const c_void,
    misc: u64,
}

/// The trampolines MinHook writes (src/Stereo/SubmitChain.cpp's CVR_DETOUR lines name them).
#[no_mangle]
pub static mut cvr_submit_point_original: usize = 0;
#[no_mangle]
pub static mut cvr_present_node_original: usize = 0;
#[no_mangle]
pub static mut cvr_view_builder_original: usize = 0;

/// One reference to the last stage of the last chained submission point (or the last deferred Present's counter).
struct Tail(usize);
static LOCK: Mutex<Tail> = Mutex::new(Tail(0));
static ISSUED: AtomicU64 = AtomicU64::new(0);
static SUBMITTED: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_LOGGED: AtomicBool = AtomicBool::new(false);
/// The game is exiting: no new deferred Present, and a queued one skips its Present.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_LOGGED: AtomicBool = AtomicBool::new(false);
static PRESENT_FAULT_LOGGED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Clone, Copy)]
struct DeferredPresent {
    /// render data +3976
    output: *mut u8,
    /// render data +416
    handle: u64,
    seq: u64,
}
// SAFETY: engine output/handle values are handed to the dedicated deferred-present worker sequentially.
unsafe impl Send for DeferredPresent {}

/// Dedicated OS worker thread for deferred Presents: NEVER runs on Cyberpunk's `redDispatcher` pool, so
/// even if all `redDispatcher` workers enter `wait_presented()` simultaneously (e.g. `render_packets_probe`
/// + `cvr_view_builder`), Present still completes immediately with zero thread-pool starvation deadlock.
struct PresentWorker {
    queue: Mutex<Option<DeferredPresent>>,
    wake: Condvar,
}
static PRESENT_WORKER: LazyLock<&'static PresentWorker> = LazyLock::new(|| {
    let worker: &'static PresentWorker = Box::leak(Box::new(PresentWorker {
        queue: Mutex::new(None),
        wake: Condvar::new(),
    }));
    let _ = std::thread::Builder::new()
        .name("cvr-deferred-present".into())
        .spawn(move || {
            loop {
                let item = {
                    let mut g = worker.queue.lock().unwrap_or_else(|p| p.into_inner());
                    loop {
                        if let Some(d) = g.take() {
                            break d;
                        }
                        g = worker.wake.wait(g).unwrap_or_else(|p| p.into_inner());
                    }
                };
                // SAFETY: handed off after Frame N's submission chain finished on `redDispatcher`.
                unsafe {
                    IN_DEFERRED_PRESENT.set(true);
                    run_present(item.output, item.handle);
                    IN_DEFERRED_PRESENT.set(false);
                }
                PRESENT_DONE.store(item.seq, Release);
                wake(&PRESENT_DONE);
                // SAFETY: plain counter export.
                unsafe { CyberpunkVR_DeferredPresentStats[1].fetch_add(1, Relaxed) };
            }
        });
    worker
});
static PRESENT_ISSUED: AtomicU64 = AtomicU64::new(0);
static PRESENT_DONE: AtomicU64 = AtomicU64::new(0);
/// The view object of the presenting view's graph.
static PRESENT_VIEW: AtomicPtr<c_void> = AtomicPtr::new(core::ptr::null_mut());
thread_local! {
    static IN_DEFERRED_PRESENT: Cell<bool> = const { Cell::new(false) };
}

fn base() -> usize {
    static BASE: OnceLock<usize> = OnceLock::new();
    // SAFETY: the process image's own handle.
    *BASE.get_or_init(|| unsafe { GetModuleHandleW(core::ptr::null()) } as usize)
}
unsafe fn engine<F: Copy>(rva: usize) -> F {
    let address = base() + rva;
    core::mem::transmute_copy(&address)
}
fn log(text: String) {
    if let Ok(text) = std::ffi::CString::new(text) {
        // SAFETY: a C++ service taking a NUL-terminated string.
        unsafe { cvr_cpp_stereo_log(text.as_ptr()) };
    }
}
/// Three seconds of QPC ticks: tolerates transient WDDM VRAM paging pauses without breaking `wait_submitted()`
/// out early while a valid queued command-list submission is still finishing (Issue #358).
fn give_up() -> i64 {
    static TICKS: OnceLock<i64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: a plain system query into a local.
        unsafe { QueryPerformanceFrequency(&mut f) };
        f * 3
    })
}

/// Spins before a waiter parks.
const SPINS: u32 = 64;
/// One park's bound: the give-up check runs between parks.
const PARK_MS: u32 = 2;
/// Parks until `counter` moves from `seen` (or PARK_MS).
fn park(counter: &AtomicU64, seen: u64) {
    use windows_sys::Win32::System::Threading::WaitOnAddress;
    // SAFETY: a live atomic and a local of its size.
    unsafe { WaitOnAddress(counter.as_ptr().cast(), (&raw const seen).cast(), 8, PARK_MS) };
}
fn wake(counter: &AtomicU64) {
    // SAFETY: a live atomic's address.
    unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll(counter.as_ptr().cast()) };
}
unsafe fn pending(counter: usize) -> bool {
    counter != 0 && core::ptr::read_volatile((counter + COUNTER_PENDING) as *const i32) != 0
}
fn chain_pending() -> bool {
    SUBMITTED.load(Acquire) < ISSUED.load(Acquire)
}
/// The job after a submission point's last stage: that point (its sequence number in `data`) has submitted.
unsafe extern "C" fn mark_submitted(data: *mut c_void, _unused: *mut c_void) {
    let seq = data as u64;
    let mut seen = SUBMITTED.load(Relaxed);
    while seen < seq {
        match SUBMITTED.compare_exchange_weak(seen, seq, Release, Relaxed) {
            Ok(_) => break,
            Err(now) => seen = now,
        }
    }
    wake(&SUBMITTED);
    CyberpunkVR_SubmitChainStats[1].fetch_add(1, Relaxed);
}
/// Until every issued point has submitted (or half a second); the ticks waited.
unsafe fn wait_submitted() -> i64 {
    let target = ISSUED.load(Acquire);
    if SUBMITTED.load(Acquire) >= target {
        return 0;
    }
    let t0 = prof_now();
    let mut i = 0u32;
    loop {
        let seen = SUBMITTED.load(Acquire);
        if seen >= target {
            break;
        }
        if i < SPINS {
            core::hint::spin_loop();
        } else {
            park(&SUBMITTED, seen);
        }
        if i >= SPINS && prof_now() - t0 > give_up() {
            CyberpunkVR_SubmitChainStats[6].fetch_add(1, Relaxed);
            if !TIMEOUT_LOGGED.swap(true, SeqCst) {
                log(format!(
                    "[submit-chain] chain stalled: {} of {} submission points submitted after 3000 ms",
                    SUBMITTED.load(SeqCst),
                    target
                ));
            }
            break;
        }
        i = i.saturating_add(1);
    }
    prof_now() - t0
}
fn present_pending() -> bool {
    PRESENT_DONE.load(Acquire) < PRESENT_ISSUED.load(Acquire)
}
/// Until the deferred Present has run (or half a second), except inside it; the ticks waited.
unsafe fn wait_presented() -> i64 {
    if !present_pending() || IN_DEFERRED_PRESENT.get() {
        return 0;
    }
    let t0 = prof_now();
    let mut i = 0u32;
    loop {
        let done = PRESENT_DONE.load(Acquire);
        if done >= PRESENT_ISSUED.load(Acquire) {
            break;
        }
        if i < SPINS {
            core::hint::spin_loop();
        } else {
            park(&PRESENT_DONE, done);
        }
        if i >= SPINS && prof_now() - t0 > give_up() {
            CyberpunkVR_DeferredPresentStats[7].fetch_add(1, Relaxed);
            log(format!("[submit-chain] deferred present {} not done after 3000 ms", PRESENT_ISSUED.load(SeqCst)));
            break;
        }
        i = i.saturating_add(1);
    }
    prof_now() - t0
}

unsafe extern "C" fn noop_job(_data: *mut c_void, _unused: *mut c_void) {}

/// 2.51 inlined `CounterLink(src, dst)` (verified in `sub_14380C1D0` & `sub_14380C3B0`):
/// schedules a no-op job on the engine dispatcher at priority 3 with `after = src`, `done = dst`.
unsafe fn link_counters(src: usize, dst: usize) {
    let job = EngineJob {
        f: noop_job,
        data: core::ptr::null_mut(),
        name: core::ptr::null(),
        misc: 1u64 << 32,
    };
    let schedule: unsafe extern "C" fn(usize, *const EngineJob, u8, usize, usize) -> i32 = engine(JOB_SCHEDULE_RVA);
    schedule(core::ptr::read_volatile((base() + DISPATCHER_RVA) as *const usize), &job, 3, src, dst);
}

/// The submission point sub_1438F0310's detour.
///
/// # Safety
/// Called by the engine in place of its submission point, with its arguments.
#[no_mangle]
pub unsafe extern "C" fn cvr_submit_point(name: usize, range: *mut c_void, builder: *mut u8, fences: *mut c_void) {
    type Point = unsafe extern "C" fn(usize, *mut c_void, *mut u8, *mut c_void);
    let original: Point = core::mem::transmute(cvr_submit_point_original);
    if CyberpunkVR_SubmitChain.load(Relaxed) == 0 || builder.is_null() {
        if chain_pending() {
            CyberpunkVR_SubmitChainStats[7].fetch_add(1, Relaxed);
            wait_submitted();
        }
        wait_presented();
        original(name, range, builder, fences);
        return;
    }
    // Deferred Present runs on its own OS thread (outside `redDispatcher`), so waiting for it here never
    // starves the pool and guarantees Frame N's Present completes before Frame N+1 submits command lists.
    if present_pending() {
        wait_presented();
    }
    #[repr(C, align(16))]
    struct Own([u8; 64]);
    let mut own = Own([0u8; 64]);
    let forced = CyberpunkVR_SubmitChainPriority.load(Relaxed);
    let priority = if (0..=3).contains(&forced) {
        forced as u8
    } else {
        *builder.add(BUILDER_PRIO)
    };
    let mut tail = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let init: unsafe extern "C" fn(*mut u8, u8, u8, usize) -> *mut c_void = engine(BUILDER_INIT_RVA);
    init(
        own.0.as_mut_ptr(),
        priority,
        *builder.add(BUILDER_PRIO2),
        core::ptr::read_unaligned(builder.add(BUILDER_TAG) as *const usize),
    );
    let first = core::ptr::read_unaligned(own.0.as_ptr().add(BUILDER_AFTER) as *const usize);
    let caller_after = core::ptr::read_unaligned(builder.add(BUILDER_AFTER) as *const usize);
    if pending(tail.0) {
        link_counters(tail.0, first);
    }
    if pending(caller_after) {
        link_counters(caller_after, first);
    }
    original(name, range, own.0.as_mut_ptr(), fences);
    let mut last = 0usize;
    let finish: unsafe extern "C" fn(*mut u8, *mut usize) -> *mut c_void = engine(BUILDER_FINISH_RVA);
    finish(own.0.as_mut_ptr(), &mut last);
    let seq = ISSUED.load(Relaxed) + 1;
    if last != 0 {
        let job = EngineJob {
            f: mark_submitted,
            data: seq as *mut c_void,
            name: core::ptr::null(),
            misc: 0,
        };
        let schedule: unsafe extern "C" fn(usize, *const EngineJob, u8, usize, usize) -> i32 = engine(JOB_SCHEDULE_RVA);
        schedule(
            core::ptr::read_volatile((base() + DISPATCHER_RVA) as *const usize),
            &job,
            own.0[BUILDER_PRIO],
            last,
            0,
        );
    }
    ISSUED.store(seq, Release);
    if last == 0 {
        mark_submitted(seq as *mut c_void, core::ptr::null_mut());
    }
    if tail.0 != 0 {
        let release: unsafe extern "C" fn(*mut usize) = engine(COUNTER_RELEASE_RVA);
        release(&mut tail.0);
    }
    tail.0 = last;
    drop(tail);
    CyberpunkVR_SubmitChainStats[0].fetch_add(1, Relaxed);
}

/// Whether the node's view presents: its render data's output and present flag (under SEH; a fault says yes).
unsafe extern "C" fn presents_raw(context: *mut u8, out: *mut bool, _unused: *mut c_void) -> bool {
    let view = *(context as *const *mut u8);
    let table = *(view as *const *const usize);
    let data_of: unsafe extern "C" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*table.add(4));
    let data = data_of(view as *mut c_void);
    *out = !data.is_null() && !(*(data.add(0xF98) as *const *mut c_void)).is_null() && *data.add(336) != 0;
    true
}
unsafe fn presents(context: *mut u8) -> bool {
    let mut answer = false;
    match cvr_engine::code::guarded_call3(
        presents_raw as *const () as usize,
        context as *mut c_void,
        &mut answer as *mut bool as *mut c_void,
        core::ptr::null_mut(),
    ) {
        Some(_) => answer,
        None => true,
    }
}
/// What the engine's Present node does for the output: the device's frame end, the XeFG present id, the swapchain's
/// present and the window repainted (under SEH).
unsafe extern "C" fn run_present_raw(output: *mut u8, handle: *mut c_void, _unused: *mut c_void) -> bool {
    let handle = handle as usize as u64;
    let device = core::ptr::read_volatile((base() + RENDER_DEVICE_RVA) as *const usize);
    if device == 0 {
        return true;
    }
    let table = *(device as *const *const usize);
    if table.is_null() {
        return true;
    }
    type DeviceOutput = unsafe extern "C" fn(usize, u64);
    for slot in [56 / 8, 0x80 / 8, 0xA8 / 8] {
        let f: DeviceOutput = core::mem::transmute(*table.add(slot));
        f(device, handle);
    }
    // 2.51 inlined XeFG present-id update (verified at PRESENT_NODE 0x33F2724..0x33F2778).
    let xefg = *((device + 0x4678) as *const usize);
    if xefg != 0 {
        let ctx = *((xefg + 24) as *const usize);
        if ctx != 0 && *((xefg + 222) as *const u8) != 0 {
            let get_status: unsafe extern "C" fn(usize, *mut [u32; 3]) -> i32 =
                core::mem::transmute(core::ptr::read_volatile((base() + XEFG_GET_STATUS_IAT_RVA) as *const usize));
            let set_present_id: unsafe extern "C" fn(usize, u32) -> u32 =
                core::mem::transmute(core::ptr::read_volatile((base() + XEFG_SET_PRESENT_ID_IAT_RVA) as *const usize));
            let mut status = [0u32; 3];
            get_status(ctx, &mut status);
            let id = *((xefg + 212) as *const u32);
            let ctx2 = *((xefg + 24) as *const usize);
            *((xefg + 216) as *mut u32) = status[0];
            if set_present_id(ctx2, id) == 0 {
                *((xefg + 212) as *mut u32) = id.wrapping_add(1);
            }
        }
    }
    if *output.add(0x134) == 0 {
        let present: unsafe extern "C" fn(*const u32, usize, u32) -> usize = engine(SWAPCHAIN_PRESENT_RVA);
        present(output.add(56) as *const u32, 0, *(output.add(0x54) as *const u32));
        // the window wrapper is cleared during the engine's exit
        let wrapper = *(output.add(48) as *const usize);
        if wrapper != 0 {
            let window = *((wrapper + 8) as *const *mut c_void);
            if !window.is_null() {
                InvalidateRect(window, core::ptr::null(), 1);
            }
        }
    }
    true
}
unsafe fn run_present(output: *mut u8, handle: u64) {
    if output.is_null() || SHUTTING_DOWN.load(Acquire) {
        return;
    }
    let ran = cvr_engine::code::guarded_call3(
        run_present_raw as *const () as usize,
        output as *mut c_void,
        handle as usize as *mut c_void,
        core::ptr::null_mut(),
    );
    if ran.is_none() && !PRESENT_FAULT_LOGGED.swap(true, SeqCst) {
        log("[submit-chain] deferred present faulted (shutdown?)".to_string());
    }
}
/// The presenting view's output and handle (under SEH; a fault says no).
unsafe extern "C" fn present_target_raw(context: *mut u8, output: *mut *mut u8, handle: *mut u64) -> bool {
    let view = *(context as *const *mut u8);
    let table = *(view as *const *const usize);
    let data_of: unsafe extern "C" fn(*mut c_void) -> *mut u8 = core::mem::transmute(*table.add(4));
    let data = data_of(view as *mut c_void);
    if data.is_null() || (*(data.add(0xF98) as *const *mut u8)).is_null() || *data.add(336) == 0 {
        return false;
    }
    *output = *(data.add(0xF98) as *const *mut u8);
    *handle = *(data.add(416) as *const u64);
    PRESENT_VIEW.store(view as *mut c_void, Relaxed);
    true
}
unsafe fn present_target(context: *mut u8, output: &mut *mut u8, handle: &mut u64) -> bool {
    cvr_engine::code::guarded_call3(
        present_target_raw as *const () as usize,
        context as *mut c_void,
        output as *mut *mut u8 as *mut c_void,
        handle as *mut u64 as *mut c_void,
    )
    .unwrap_or(false)
}
/// Hands the deferred Present to the dedicated `cvr-deferred-present` OS worker thread once all prior
/// submission points (`tail.0`) have already completed on `redDispatcher`, returning `false` if shutdown
/// began or engine state is tearing down.
unsafe fn defer_present(output: *mut u8, handle: u64) -> bool {
    if present_pending() {
        let ticks = wait_presented();
        CyberpunkVR_DeferredPresentStats[2].fetch_add(1, Relaxed);
        CyberpunkVR_DeferredPresentStats[3].fetch_add(ticks as u64, Relaxed);
    }
    // Drain Frame N's submission chain BEFORE returning from the Present node: only this single thread
    // waits while all other `redDispatcher` workers are free (Frame N+1 has not fanned out packets yet),
    // so the dedicated Present thread depends on ZERO `redDispatcher` work and can never deadlock.
    if chain_pending() {
        let ticks = wait_submitted();
        CyberpunkVR_SubmitChainStats[2].fetch_add(1, Relaxed);
        CyberpunkVR_SubmitChainStats[3].fetch_add(ticks as u64, Relaxed);
    }
    let tail = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if SHUTTING_DOWN.load(Acquire) {
        return false;
    }
    let device = core::ptr::read_volatile((base() + RENDER_DEVICE_RVA) as *const usize);
    if device == 0 {
        return false;
    }
    let busy_host = *((device + 18008) as *const usize);
    if busy_host == 0 {
        return false;
    }
    // The node's own clearing of the output's busy byte, done here as it would have been before the Present.
    *((busy_host + 498) as *mut u8) = 0;
    let seq = PRESENT_ISSUED.load(Relaxed) + 1;
    let worker = *PRESENT_WORKER;
    {
        let mut q = worker.queue.lock().unwrap_or_else(|p| p.into_inner());
        *q = Some(DeferredPresent { output, handle, seq });
        PRESENT_ISSUED.store(seq, Release);
        worker.wake.notify_one();
    }
    drop(tail);
    CyberpunkVR_DeferredPresentStats[0].fetch_add(1, Relaxed);
    true
}

/// The presenting view's node only, one frame at a time.
struct Steady {
    last_output: usize,
    last_handle: u64,
    steady: u64,
}
static STEADY: Mutex<Steady> = Mutex::new(Steady {
    last_output: 0,
    last_handle: 0,
    steady: 0,
});
/// Presenting nodes run; SECONDARY is PRESENTING when a graph last ran the node without presenting.
static PRESENTING: AtomicU64 = AtomicU64::new(0);
static SECONDARY: AtomicU64 = AtomicU64::new(0);

/// Engine stereo has no second graph to mark the world: both eyes drawn this frame, no loading screen or menu.
fn engine_stereo_in_world() -> bool {
    use crate::engine_stereo as es;
    // SAFETY: a plain getter of the plugin.
    let menu = unsafe { GetMenuMode() } != 0 && !crate::menu_lobby::cvr_menu_lobby_world_shown();
    es::enabled() && es::rendering() && es::world_drawn() && !es::loading_shown() && !menu
}
fn in_world(frame: u64, secondary: u64, engine_stereo: impl FnOnce() -> bool) -> bool {
    frame.wrapping_sub(secondary) <= 2 || engine_stereo()
}

/// The Present node sub_1433F26A0's detour.
///
/// # Safety
/// Called by the engine in place of its node, with its arguments.
#[no_mangle]
pub unsafe extern "C" fn cvr_present_node(node: *mut c_void, context: *mut u8, job: *mut c_void) {
    let presenting_node = !context.is_null() && *context.add(48) & 2 != 0;
    if presenting_node
        && CyberpunkVR_SubmitChain.load(Relaxed) != 0
        && CyberpunkVR_SubmitChainDeferPresent.load(Relaxed) != 0
        && !cvr_gpu::framegen_core::cvr_framegen_pacing_active()
        && !SHUTTING_DOWN.load(Acquire)
    {
        let (mut output, mut handle) = (core::ptr::null_mut(), 0u64);
        if present_target(context, &mut output, &mut handle) {
            let gate = &*(&raw const CyberpunkVR_DeferredPresentGate);
            let mut s = STEADY.lock().unwrap_or_else(|p| p.into_inner());
            if output as usize != s.last_output {
                gate[2].fetch_add(1, Relaxed);
            }
            if handle != s.last_handle {
                gate[3].fetch_add(1, Relaxed);
            }
            s.steady = if output as usize == s.last_output { s.steady + 1 } else { 0 };
            s.last_output = output as usize;
            s.last_handle = handle;
            let frame = PRESENTING.fetch_add(1, Relaxed) + 1;
            gate[0].store(s.steady, Relaxed);
            gate[1].store(frame.wrapping_sub(SECONDARY.load(Relaxed)), Relaxed);
            let steady = s.steady;
            drop(s);
            if steady >= STEADY_FRAMES
                && in_world(frame, SECONDARY.load(Relaxed), engine_stereo_in_world)
                && defer_present(output, handle)
            {
                return;
            }
            CyberpunkVR_DeferredPresentStats[6].fetch_add(1, Relaxed);
        } else {
            SECONDARY.store(PRESENTING.load(Relaxed), Relaxed);
        }
    }
    wait_presented();
    if presenting_node && chain_pending() && presents(context) {
        let ticks = wait_submitted();
        CyberpunkVR_SubmitChainStats[2].fetch_add(1, Relaxed);
        CyberpunkVR_SubmitChainStats[3].fetch_add(ticks as u64, Relaxed);
    }
    let original: unsafe extern "C" fn(*mut c_void, *mut u8, *mut c_void) = core::mem::transmute(cvr_present_node_original);
    original(node, context, job);
}

/// The view job sub_1434CDA50's detour (2.51 inlined the view job builder 0xB603D8 into sub_1434CDA50):
/// the next frame's views wait for the deferred Present, and for the chain in mode 1.
///
/// # Safety
/// Called by the engine in place of its view job, with its arguments.
#[no_mangle]
pub unsafe extern "C" fn cvr_view_builder(a1: *mut c_void, a2: *mut c_void) -> i64 {
    if present_pending() {
        let ticks = wait_presented();
        CyberpunkVR_DeferredPresentStats[4].fetch_add(1, Relaxed);
        CyberpunkVR_DeferredPresentStats[5].fetch_add(ticks as u64, Relaxed);
    }
    if CyberpunkVR_SubmitChain.load(Relaxed) == 1 && chain_pending() {
        let ticks = wait_submitted();
        CyberpunkVR_SubmitChainStats[4].fetch_add(1, Relaxed);
        CyberpunkVR_SubmitChainStats[5].fetch_add(ticks as u64, Relaxed);
    }
    let original: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i64 = core::mem::transmute(cvr_view_builder_original);
    original(a1, a2)
}

/// Until the deferred Present has run (the swapchain's own Present and the overlay call it).
#[no_mangle]
pub extern "C" fn CyberpunkVR_WaitDeferredPresent() {
    // SAFETY: the module's own waits.
    unsafe { wait_presented() };
}
/// The packet code's wait for the deferred Present, counted.
#[no_mangle]
pub extern "C" fn CyberpunkVR_WaitDeferredPresentForPackets() {
    if !present_pending() {
        return;
    }
    // SAFETY: the module's own waits and the C++ counters.
    unsafe {
        let ticks = wait_presented();
        if ticks == 0 {
            return;
        }
        CyberpunkVR_DeferredPresentPacketWaits[0].fetch_add(1, Relaxed);
        CyberpunkVR_DeferredPresentPacketWaits[1].fetch_add(ticks as u64, Relaxed);
    }
}
/// The game is exiting: Present nodes stop deferring, a queued Present is skipped, and the queued work is drained.
/// Safe to call more than once.
#[no_mangle]
pub extern "C" fn CyberpunkVR_SubmitChainShutdown() {
    SHUTTING_DOWN.store(true, SeqCst);
    // Serialize with any in-flight `defer_present` so no new job can publish `PRESENT_ISSUED` after drain starts.
    {
        let _barrier = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    }
    // SAFETY: the module's own waits.
    let (presented, submitted) = unsafe { (wait_presented(), wait_submitted()) };
    if !SHUTDOWN_LOGGED.swap(true, SeqCst) {
        log(format!(
            "[submit-chain] shutdown drain: presents issued {} done {}, points issued {} submitted {} (waited {} + {} ticks)",
            PRESENT_ISSUED.load(SeqCst),
            PRESENT_DONE.load(SeqCst),
            ISSUED.load(SeqCst),
            SUBMITTED.load(SeqCst),
            presented,
            submitted
        ));
    }
}
/// xr_submit_chain: 0 off, 1 the chain with the view builder's wait, 2 without it.
#[no_mangle]
pub extern "C" fn CyberpunkVR_SubmitChainConfigure(mode: i32) {
    // SAFETY: the C++ switch.
    unsafe { CyberpunkVR_SubmitChain.store(mode.clamp(0, 2) as u32, Relaxed) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_from_the_second_graph_or_engine_stereo() {
        assert!(in_world(100, 99, || false));
        assert!(in_world(100, 98, || false));
        assert!(!in_world(100, 97, || false));
        assert!(!in_world(9847, 0, || false));
        assert!(in_world(9847, 0, || true));
        assert!(in_world(1, 0, || panic!("not asked when the second graph ran")));
    }
}
