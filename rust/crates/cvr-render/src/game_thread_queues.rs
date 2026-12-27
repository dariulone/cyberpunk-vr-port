//! The game thread does not run render jobs while it waits (formerly src/Stereo/GameThreadQueues.cpp; the file keeps
//! the exported switch and counters and the two detours' registration). The game thread waits for its frame's job
//! counters through sub_1405D3CFC -> FlushCounter, taking jobs itself through the dequeue sub_143811B10, which tries the
//! dispatcher's queues 3, 2 and 1 in that order; render node jobs are on 1. With
//! CyberpunkVR_GameThreadSkipRenderQueue on, the game thread's dequeue tries only 3 and 2 and gives the job token back
//! exactly as the original's empty path does.
//!
//! THE WAIT FOR THE WORLD TICK RUNS THE LUA HOST'S COLLECTOR: inside that wait (the counter wait called from the world
//! tick, told by its return address), an empty dequeue lends the time to the host's collector (src/Lua/HostGc.cpp
//! CvrLuaIdleWork, one slice of ~60 us).
//!
//! WHAT THE GAME THREAD WAITS FOR: it does not sleep in FlushCounter, it goes round. To the scheduler that is work, and a
//! critical path that ends in it says nothing. While CyberpunkVR_GameThreadIdleOn is set, every such wait is written down
//! (tools/virtual_geometry/src/critical_path.cpp goes on from its end with the thread that brought the counter to nothing).
#![allow(unsafe_op_in_unsafe_fn)]
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::cell::Cell;

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_GameThreadSkipRenderQueue: AtomicU32;
    /// [0] dequeues, [1] taken from queue 3, [2] from queue 2, [3] found nothing on 3 and 2 while 1 had jobs.
    static CyberpunkVR_GameThreadQueueStats: [AtomicU64; 4];
    /// The Lua host's collector slice.
    fn CvrLuaIdleWork();
}
#[link(name = "kernel32")]
extern "system" {
    fn ReleaseSemaphore(semaphore: *mut c_void, count: i32, previous: *mut i32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn QueryPerformanceCounter(now: *mut u64) -> i32;
    fn GetCurrentThreadId() -> u32;
}

/// The waits are written down.
#[no_mangle]
pub static CyberpunkVR_GameThreadIdleOn: AtomicU32 = AtomicU32::new(0);
/// How many there were.
#[no_mangle]
pub static CyberpunkVR_GameThreadIdleCount: AtomicU64 = AtomicU64::new(0);
/// Of the last `IDLE_RING`: from, until (QPC), who ended it (a thread; 0: the game thread got a job to run, or nobody knows),
/// where the wait was called from (RVA) and in the high half the waiting thread.
#[no_mangle]
pub static CyberpunkVR_GameThreadIdleRing: [[AtomicU64; 4]; IDLE_RING] = [const { [const { AtomicU64::new(0) }; 4] }; IDLE_RING];
const IDLE_RING: usize = 32768;
/// The counter the game thread waits for (0: none), and the thread that saw it at nothing first.
static WAITED: AtomicUsize = AtomicUsize::new(0);
static ENDED_BY: AtomicU32 = AtomicU32::new(0);
const COUNTER_LEFT: usize = 24;

thread_local! {
    /// The wait: called from, idle since, idle until; 0: not in one, not idle.
    static WAIT: Cell<(u64, u64, u64)> = const { Cell::new((0, 0, 0)) };
}
fn idle_is_over(ended_by: u32) {
    let (from, since, until) = WAIT.get();
    if since != 0 && until > since {
        let at = &CyberpunkVR_GameThreadIdleRing[CyberpunkVR_GameThreadIdleCount.load(Relaxed) as usize % IDLE_RING];
        // SAFETY: a plain call.
        let own = u64::from(unsafe { GetCurrentThreadId() });
        at.iter().zip([since, until, u64::from(ended_by), from | own << 32]).for_each(|(to, v)| to.store(v, Relaxed));
        CyberpunkVR_GameThreadIdleCount.fetch_add(1, Release);
    }
    WAIT.set((from, 0, 0));
}
/// What this thread does in `f` is to wait for the graphics card, by going round, too: the driver's sleep between two frames
/// (Reflex) looks at the clock until the time has come.
pub fn sleeps<R>(f: impl FnOnce() -> R) -> R {
    const REFLEX_SLEEP_RVA: u64 = 0x33E_0990;
    if CyberpunkVR_GameThreadIdleOn.load(Relaxed) == 0 {
        return f();
    }
    let (mut since, mut until) = (0u64, 0u64);
    // SAFETY: plain calls.
    unsafe { QueryPerformanceCounter(&mut since) };
    let result = f();
    unsafe { QueryPerformanceCounter(&mut until) };
    WAIT.set((REFLEX_SLEEP_RVA, since, until));
    idle_is_over(0);
    WAIT.set((0, 0, 0));
    result
}
/// The dequeue of a wait found nothing, or a job.
#[inline]
fn idle(taken: bool) {
    let (from, since, _) = WAIT.get();
    if from == 0 {
        return;
    }
    if taken {
        return idle_is_over(0);
    }
    let mut now = 0u64;
    // SAFETY: a plain call.
    unsafe { QueryPerformanceCounter(&mut now) };
    WAIT.set((from, if since == 0 { now } else { since }, now));
}
/// sub_14380FD20's trampoline: a job of a counter is over, and what waits for that counter goes on.
#[no_mangle]
pub static mut cvr_stereo_job_over_original: usize = 0;
/// # Safety
/// Called by the engine in place of sub_14380FD20, with its arguments.
#[no_mangle]
pub unsafe extern "C" fn cvr_stereo_job_over(dispatcher: usize, counter: usize) -> i64 {
    let original: unsafe extern "C" fn(usize, usize) -> i64 = core::mem::transmute(cvr_stereo_job_over_original);
    let waited = WAITED.load(Acquire);
    let result = original(dispatcher, counter);
    // (the counter is held by whoever waits for it; one that ends with another one's is brought to nothing in there, too)
    if waited != 0 && ENDED_BY.load(Relaxed) == 0 && (WAITED.load(Acquire) != waited || core::ptr::read_volatile((waited + COUNTER_LEFT) as *const i32) == 0) {
        let _ = ENDED_BY.compare_exchange(0, GetCurrentThreadId(), AcqRel, Relaxed);
    }
    result
}

/// The trampolines MinHook writes (src/Stereo/GameThreadQueues.cpp's CVR_DETOUR lines name them).
#[no_mangle]
pub static mut cvr_stereo_gt_dequeue_original: usize = 0;
#[no_mangle]
pub static mut cvr_stereo_world_tick_wait_original: usize = 0;

/// The world tick's call of the counter wait returns here (2.51).
const WORLD_TICK_WAIT_RETURN_RVA: usize = 0x36E1955;
const AVAILABLE: usize = 1152;
const SEMAPHORE: usize = 1160;
const RING_ENTRIES: usize = 32;
const RING_CAPACITY: usize = 40;
const RING_READ: usize = 64;
const RING_WRITE: usize = 128;

thread_local! {
    static WORLD_TICK_WAIT: Cell<bool> = const { Cell::new(false) };
}

fn exe_base() -> usize {
    static BASE: AtomicUsize = AtomicUsize::new(0);
    let mut base = BASE.load(Relaxed);
    if base == 0 {
        // SAFETY: the process image's own handle.
        base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
        BASE.store(base, Relaxed);
    }
    base
}

unsafe extern "C" fn world_tick_wait(
    dispatcher: usize,
    counter: *mut i64,
    a3: u8,
    a4: i32,
    a5: u8,
    return_address: usize,
) -> u8 {
    let original: unsafe extern "C" fn(usize, *mut i64, u8, i32, u8) -> u8 =
        core::mem::transmute(cvr_stereo_world_tick_wait_original);
    let base = exe_base();
    let told = CyberpunkVR_GameThreadIdleOn.load(Relaxed) != 0 && base != 0;
    if told {
        WAIT.set((return_address.wrapping_sub(base) as u64 & 0xFFFF_FFFF, 0, 0));
        ENDED_BY.store(0, Relaxed);
        WAITED.store(counter as usize, Release);
    }
    let world_tick = base != 0 && return_address == base + WORLD_TICK_WAIT_RETURN_RVA;
    if world_tick {
        WORLD_TICK_WAIT.set(true);
    }
    let result = original(dispatcher, counter, a3, a4, a5);
    if world_tick {
        WORLD_TICK_WAIT.set(false);
    }
    if told {
        WAITED.store(0, Release);
        // (whoever ended it may still be on its way out of there: it will be, within a microsecond or two)
        let mut by = ENDED_BY.load(Acquire);
        for _ in 0..200 {
            if by != 0 || WAIT.get().1 == 0 {
                break;
            }
            core::hint::spin_loop();
            by = ENDED_BY.load(Acquire);
        }
        idle_is_over(by);
        WAIT.set((0, 0, 0));
    }
    result
}
/// The counter wait sub_143810460's detour (5 args in 2.51): forwards all 5 args plus caller return address as arg 6.
#[unsafe(naked)]
#[no_mangle]
pub unsafe extern "C" fn cvr_stereo_world_tick_wait() {
    core::arch::naked_asm!(
        "sub rsp, 0x38",
        "movzx eax, byte ptr [rsp + 0x60]",
        "mov [rsp + 0x20], eax",
        "mov rax, [rsp + 0x38]",
        "mov [rsp + 0x28], rax",
        "call {body}",
        "add rsp, 0x38",
        "ret",
        body = sym world_tick_wait,
    );
}

fn ring(queue: usize) -> usize {
    128 + 256 * queue
}
/// One entry (40 bytes) taken from `queue`'s ring, as the engine's own dequeue takes it.
unsafe fn pop(q: *mut u8, queue: usize, out: *mut c_void) -> bool {
    let r = q.add(ring(queue));
    let read = &*(r.add(RING_READ) as *const AtomicI64);
    let at = read.load(Relaxed);
    if (at as u64) >= core::ptr::read_volatile(r.add(RING_WRITE) as *const u64) {
        return false;
    }
    let mask = core::ptr::read_unaligned(r.add(RING_CAPACITY) as *const u64).wrapping_sub(1);
    let entries = core::ptr::read_unaligned(r.add(RING_ENTRIES) as *const *const u8);
    let entry = entries.add(40 * ((at as u64) & mask) as usize);
    let mut copy = [0u8; 40];
    core::ptr::copy_nonoverlapping(entry, copy.as_mut_ptr(), 40);
    if read.compare_exchange(at, at + 1, SeqCst, SeqCst).is_err() {
        return false;
    }
    core::ptr::copy_nonoverlapping(copy.as_ptr(), out as *mut u8, 40);
    true
}
unsafe fn queued(q: *mut u8, queue: usize) -> bool {
    let r = q.add(ring(queue));
    core::ptr::read_volatile(r.add(RING_READ) as *const u64) < core::ptr::read_volatile(r.add(RING_WRITE) as *const u64)
}
unsafe fn dequeue(q: *mut u8, out: *mut c_void, queue: *mut u8) -> u8 {
    if CyberpunkVR_GameThreadSkipRenderQueue.load(Relaxed) == 0 {
        let original: unsafe extern "C" fn(*mut u8, *mut c_void, *mut u8) -> u8 = core::mem::transmute(cvr_stereo_gt_dequeue_original);
        return original(q, out, queue);
    }
    let stats = &*(&raw const CyberpunkVR_GameThreadQueueStats);
    stats[0].fetch_add(1, Relaxed);
    // Avoid bouncing `available`'s shared cache line with SeqCst CAS + fetch_add across all render workers while
    // queues 3 and 2 are empty (queue 1 render jobs are intentionally skipped on the game thread).
    if !queued(q, 3) && !queued(q, 2) {
        if queued(q, 1) {
            stats[3].fetch_add(1, Relaxed);
        }
        core::hint::spin_loop();
        return 0;
    }
    let available = &*(q.add(AVAILABLE) as *const AtomicI32);
    let count = available.load(Relaxed);
    if count <= 0 || available.compare_exchange(count, count - 1, SeqCst, SeqCst).is_err() {
        return 0;
    }
    if pop(q, 3, out) {
        *queue = 3;
        stats[1].fetch_add(1, Relaxed);
        return 1;
    }
    if pop(q, 2, out) {
        *queue = 2;
        stats[2].fetch_add(1, Relaxed);
        return 1;
    }
    if queued(q, 1) {
        stats[3].fetch_add(1, Relaxed);
    }
    // The token given back as the original's empty path does.
    if available.fetch_add(1, SeqCst) < 0 {
        ReleaseSemaphore(core::ptr::read_unaligned(q.add(SEMAPHORE) as *const *mut c_void), 1, core::ptr::null_mut());
    }
    0
}
/// The game thread's dequeue sub_143811B10's detour.
///
/// # Safety
/// Called by the engine in place of its dequeue, with its arguments.
#[no_mangle]
pub unsafe extern "C" fn cvr_stereo_gt_dequeue(q: *mut u8, out: *mut c_void, queue: *mut u8) -> u8 {
    let taken = dequeue(q, out, queue);
    idle(taken != 0);
    if taken == 0 && WORLD_TICK_WAIT.get() {
        CvrLuaIdleWork();
    }
    taken
}
