//! Zero-fragmentation 1-to-1 `ID3D12Heap` TTL recycler for streamed D3D12 resources.
//!
//! Instead of pushing large streamed textures/buffers (256 KB..32 MB) into the engine's shared 64 MB
//! D3D12MA default `BlockVector` (where permanent small assets pin 64 MB blocks over multi-hour
//! sessions and bypass Cyberpunk 2077's own `D3DX12Residency::ResidencyManager`), each intercepted
//! streaming allocation gets its own exact-size `ID3D12Heap` placed at offset 0 and returned to a
//! bounded, TTL-evicted free list when the `ID3D12Resource` is destroyed:
//!
//! - **Lock-free retirement**: a lightweight `IUnknown` token attached via `SetPrivateDataInterface`
//!   pushes the owning `ID3D12Heap` onto a lock-free Treiber stack when the resource's last ref
//!   drops. It never acquires a mutex and never calls back into D3D12 under D3D12's internal lock.
//! - **Automatic wall-clock TTL & over-cap drain without `Present`**: a coalesced Windows
//!   threadpool timer (`CreateThreadpoolTimer`) automatically drains over-cap retired tokens
//!   immediately and enforces wall-clock TTL eviction even when `Present` stops (e.g. loading
//!   screens or pauses). `try_create` also evicts expired-TTL entries before matching so an expired
//!   heap can never be reused.
//! - **Leak-free early cache drop**: if `StreamingHeapCache` drops while resources are still alive,
//!   in-flight timer callbacks are waited and closed cleanly, and surviving tokens route to a
//!   lock-free orphan stack reaped on a Windows threadpool worker (outside D3D12's internal lock),
//!   immediately releasing their `Arc<RetiredPool>`.
//! - **Frame quarantine**: retired heaps wait `quarantine_frames` presented frames before becoming
//!   eligible for reuse (defense-in-depth on top of D3D12's GPU-completion contract). Quarantine
//!   bytes count against `max_idle_bytes`, expire by wall-clock TTL even if frames stall, and are
//!   evicted immediately under `vram_pressure_high`.
//! - **Residency safety**: any placed resource touched by `MakeResident`, `Evict`,
//!   `EnqueueMakeResident`, or `SetResidencyPriority` is translated to its owning `ID3D12Heap` and
//!   marked `residency_tainted`, so its heap is released instead of recycled on destruction (no
//!   inherited residency refcount or priority mismatch).
//! - **Best-fit matching (`<= 12.5%` slack)**: exact-size heaps on miss (0% internal waste) and
//!   tight best-fit matching on hit (`need <= heap_size <= need + need / 8`), reporting both
//!   exact `allocation_bytes` (`GetResourceAllocationInfo().SizeInBytes`) and `heap_bytes`.
//! - **0% external fragmentation**: 1 resource per heap means a persistent asset can never pin
//!   streaming VRAM, and `ID3D12Heap::Release()` happens outside all cache locks.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12Device1_Vtbl, ID3D12Device3_Vtbl, ID3D12Device_Vtbl, ID3D12Heap,
    ID3D12Object, ID3D12Resource, D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT,
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS,
    D3D12_FEATURE_DATA_D3D12_OPTIONS7, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAG_ALLOW_ALL_BUFFERS_AND_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_HEAP_TIER_2,
    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
};

// Compile-time verification of D3D12 device vtable slots used by device_creation.rs residency hooks.
const _: () = assert!(core::mem::offset_of!(ID3D12Device_Vtbl, MakeResident) == 34 * 8);
const _: () = assert!(core::mem::offset_of!(ID3D12Device_Vtbl, Evict) == 35 * 8);
const _: () = assert!(core::mem::offset_of!(ID3D12Device1_Vtbl, SetResidencyPriority) == 46 * 8);
const _: () = assert!(core::mem::offset_of!(ID3D12Device3_Vtbl, EnqueueMakeResident) == 50 * 8);

const HEAP_TOKEN_GUID: GUID = GUID::from_values(
    0x7d4c91e2,
    0x3b8a,
    0x4f15,
    [0x9a, 0x2e, 0x61, 0xc8, 0x54, 0x0b, 0xe7, 0x33],
);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

const ALIGN_64K: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64; // 65536
const MIN_BYTES: u64 = 128 * 1024; // 128 KB (captures 512x512 BC1 / 512x256 BC7 textures >256x256 texels)
const MAX_BYTES: u64 = 32 * 1024 * 1024; // 32 MB
const ALLOWED_HEAP_FLAG_MASK: i32 = 0x1000 | 0x04 | 0x40 | 0x80; // CREATE_NOT_ZEROED + ALLOW_ONLY_* bits

/// Cache policy knobs.
#[derive(Clone, Copy, Debug)]
pub struct CacheConfig {
    /// Minimum resource allocation size in bytes to intercept.
    pub min_bytes: u64,
    /// Maximum resource allocation size in bytes to intercept.
    pub max_bytes: u64,
    /// Hard ceiling on total retained (idle + quarantined) heap bytes kept in VRAM when headroom is ample.
    pub max_idle_bytes: u64,
    /// Seconds a retired heap may sit unused before being released back to WDDM.
    pub ttl_seconds: f64,
    /// Number of presented frames (`Present`) a retired heap waits in quarantine before reuse.
    pub quarantine_frames: u64,
    /// Maximum allowed slack numerator (denominator 8: 1 => <= 12.5% slack).
    pub max_slack_eighths: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            min_bytes: MIN_BYTES,
            max_bytes: MAX_BYTES,
            max_idle_bytes: 256 * 1024 * 1024,
            ttl_seconds: 10.0,
            quarantine_frames: 3,
            max_slack_eighths: 1,
        }
    }
}

/// Fast D3D12-spec exact allocation size for `BUFFER` resources (`Alignment == 0 || 64 KB`),
/// avoiding an 8-frame dive into `ID3D12Device::GetResourceAllocationInfo` / driver layout code.
#[inline]
pub fn fast_buffer_allocation_bytes(desc: &D3D12_RESOURCE_DESC) -> Option<u64> {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && (desc.Alignment == 0 || desc.Alignment == ALIGN_64K)
        && desc.Width > 0
        && desc.Width <= u64::MAX - ALIGN_64K
    {
        Some((desc.Width + ALIGN_64K - 1) & !(ALIGN_64K - 1))
    } else {
        None
    }
}

/// Live telemetry snapshot for diagnostics and A/B/C verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub hit_bytes: u64,
    pub miss_bytes: u64,
    pub fallbacks: u64,
    pub reject_small: u64,
    pub reject_large: u64,
    pub reject_align: u64,
    pub create_heap_count: u64,
    pub create_heap_us: u64,
    pub create_placed_us: u64,
    pub evicted_ttl: u64,
    pub evicted_cap: u64,
    pub evicted_pressure: u64,
    pub evicted_residency_tainted: u64,
    pub active_heaps: u64,
    pub active_bytes: u64,
    pub pending_retired_heaps: u64,
    pub pending_retired_bytes: u64,
    pub quarantined_heaps: u64,
    pub quarantined_bytes: u64,
    pub idle_heaps: u64,
    pub idle_bytes: u64,
    pub peak_retained_bytes: u64,
    pub pressure_bypass: bool,
    pub tier2: bool,
    pub not_zeroed: bool,
}

/// Function pointer matching `ID3D12Device::CreatePlacedResource`.
pub type CreatePlacedRawFn = unsafe extern "system" fn(
    this: *mut c_void,
    heap: *mut c_void,
    offset: u64,
    desc: *const D3D12_RESOURCE_DESC,
    initial_state: i32,
    clear_value: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT;

/// Result of a cache-backed placed resource creation.
pub struct RecycledResource {
    pub resource: *mut c_void,
    pub heap: *mut c_void,
    /// Exact `GetResourceAllocationInfo().SizeInBytes` for this resource (to report to observers).
    pub allocation_bytes: u64,
    /// Actual size of the owning `ID3D12Heap` (64 KB aligned, plus up to 12.5% slack on best-fit hit).
    pub heap_bytes: u64,
    pub hit: bool,
}

// ---- QPC clock & relative FILETIME helper -----------------------------------------------------------------------------

fn qpc_now() -> u64 {
    let mut t = 0i64;
    // SAFETY: plain user-mode counter read.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t as u64
}

fn qpc_freq() -> u64 {
    static FREQ: AtomicU64 = AtomicU64::new(0);
    let f = FREQ.load(Relaxed);
    if f != 0 {
        return f;
    }
    let mut q = 0i64;
    // SAFETY: plain query.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut q) };
    let val = q.max(1) as u64;
    FREQ.store(val, Relaxed);
    val
}

fn ticks_to_us(ticks: u64) -> u64 {
    ((ticks as u128).saturating_mul(1_000_000) / (qpc_freq() as u128)) as u64
}

fn relative_filetime_100ns(delay_100ns: u64) -> windows_sys::Win32::Foundation::FILETIME {
    let neg = -(delay_100ns.min(i64::MAX as u64) as i64) as u64;
    windows_sys::Win32::Foundation::FILETIME {
        dwLowDateTime: neg as u32,
        dwHighDateTime: (neg >> 32) as u32,
    }
}

// ---- Dedicated asynchronous ID3D12Heap reaper -------------------------------------------------------------------------
// Keeps D3DKMTDestroyAllocation2 (WDDM VidMm kernel lock) completely off Present and streaming worker threads,
// serializing heap destruction on a single NORMAL-priority background thread (avoiding Windows lock priority
// inversion inside D3D12Core/dxgkrnl!) with gentle 2 ms per-heap pacing during idle TTL/cap reaping so expired
// bursts never stall GPU submission, while supporting instant zero-sleep flush for OOM retry, pressure, and Drop.

struct ReaperState {
    queue: Vec<usize>,
    in_flight: usize,
    flushing_waiters: usize,
    urgent: bool,
}

struct AsyncHeapReaper {
    state: Mutex<ReaperState>,
    cv_work: Condvar,
    cv_idle: Condvar,
}

impl AsyncHeapReaper {
    fn global() -> &'static Self {
        static REAPER: OnceLock<AsyncHeapReaper> = OnceLock::new();
        REAPER.get_or_init(|| AsyncHeapReaper {
            state: Mutex::new(ReaperState {
                queue: Vec::with_capacity(128),
                in_flight: 0,
                flushing_waiters: 0,
                urgent: false,
            }),
            cv_work: Condvar::new(),
            cv_idle: Condvar::new(),
        })
    }

    fn ensure_worker_started(&'static self) {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED.load(Acquire) {
            return;
        }
        if !STARTED.swap(true, AcqRel) {
            let _ = std::thread::Builder::new()
                .name("cvr-heap-reaper".into())
                .spawn(move || {
                    // Stay at NORMAL priority: lowering priority below NORMAL risks severe Windows
                    // priority inversion when holding non-priority-inheriting D3D12Core / WDDM locks
                    // while 16 NORMAL-priority engine workers saturate CPU cores.
                    loop {
                        let (raw, pace_after) = {
                            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                            while st.queue.is_empty() {
                                st.urgent = false;
                                st = self.cv_work.wait(st).unwrap_or_else(|p| p.into_inner());
                            }
                            let raw = st.queue.pop().unwrap();
                            st.in_flight += 1;
                            let pace = st.flushing_waiters == 0 && !st.urgent && !st.queue.is_empty() && st.queue.len() < 64;
                            (raw, pace)
                        };
                        // SAFETY: owning ID3D12Heap* transferred from cache outside all cache/D3D12 locks.
                        unsafe { release_raw_heap(raw as *mut c_void) };
                        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                        st.in_flight -= 1;
                        if st.queue.is_empty() && st.in_flight == 0 {
                            st.urgent = false;
                            self.cv_idle.notify_all();
                        } else if pace_after && st.flushing_waiters == 0 && !st.urgent && !st.queue.is_empty() {
                            // Spread idle TTL/cap evictions gently (~1 heap / 2 ms) so a burst of
                            // expired heaps never monopolizes the WDDM VidMm kernel lock.
                            let _ = self
                                .cv_work
                                .wait_timeout(st, std::time::Duration::from_millis(2));
                        }
                    }
                });
        }
    }

    fn enqueue(&'static self, heaps: Vec<*mut c_void>, urgent: bool) {
        if heaps.is_empty() {
            return;
        }
        self.ensure_worker_started();
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.queue.extend(heaps.into_iter().map(|p| p as usize));
            if urgent {
                st.urgent = true;
            }
        }
        self.cv_work.notify_one();
    }

    fn flush_sync(&'static self) {
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.flushing_waiters += 1;
            self.cv_work.notify_all();
        }
        loop {
            let batch = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if !st.queue.is_empty() {
                    Some(core::mem::take(&mut st.queue))
                } else if st.in_flight > 0 {
                    let _st = self.cv_idle.wait(st).unwrap_or_else(|p| p.into_inner());
                    continue;
                } else {
                    st.flushing_waiters = st.flushing_waiters.saturating_sub(1);
                    st.urgent = false;
                    None
                }
            };
            match batch {
                Some(b) => {
                    for raw in b {
                        // SAFETY: owning ID3D12Heap* drained outside locks.
                        unsafe { release_raw_heap(raw as *mut c_void) };
                    }
                }
                None => break,
            }
        }
    }
}

// ---- Orphan reaper (handles surviving resources dropped after StreamingHeapCache::drop) -------------------------------

static ORPHAN_RETIRED: AtomicPtr<HeapToken> = AtomicPtr::new(core::ptr::null_mut());
static ORPHAN_SCHEDULED: AtomicBool = AtomicBool::new(false);

unsafe fn push_orphan(tok: *mut HeapToken) {
    // SAFETY: exclusive ownership of `tok` whose `pool` has already been cleared.
    unsafe {
        let mut next = ORPHAN_RETIRED.load(Relaxed);
        loop {
            (*tok).next = next;
            match ORPHAN_RETIRED.compare_exchange_weak(next, tok, Release, Relaxed) {
                Ok(_) => break,
                Err(actual) => next = actual,
            }
        }
        if !ORPHAN_SCHEDULED.swap(true, AcqRel) {
            let ok = windows_sys::Win32::System::Threading::TrySubmitThreadpoolCallback(
                Some(orphan_reaper_cb),
                core::ptr::null_mut(),
                core::ptr::null(),
            );
            if ok == 0 {
                ORPHAN_SCHEDULED.store(false, Release);
            }
        }
    }
}

unsafe extern "system" fn orphan_reaper_cb(
    _instance: windows_sys::Win32::System::Threading::PTP_CALLBACK_INSTANCE,
    _context: *mut c_void,
) {
    drain_orphan_heaps();
}

/// Release any orphaned heaps from previously dropped caches (outside D3D12 internal locks).
pub fn drain_orphan_heaps() -> u64 {
    let mut freed = 0u64;
    loop {
        ORPHAN_SCHEDULED.store(false, Release);
        core::sync::atomic::fence(SeqCst);
        let mut head = ORPHAN_RETIRED.swap(core::ptr::null_mut(), Acquire);
        if head.is_null() {
            break;
        }
        while !head.is_null() {
            // SAFETY: exclusive ownership transferred via `push_orphan`.
            unsafe {
                let next = (*head).next;
                release_raw_heap((*head).heap);
                drop(Box::from_raw(head));
                freed += 1;
                head = next;
            }
        }
    }
    freed
}

// ---- Lock-free COM private-data lifetime token ------------------------------------------------------------------------

struct RetiredPool {
    head: AtomicPtr<HeapToken>,
    closed: AtomicBool,
    pressure_bypass: AtomicBool,
    /// Dynamic retained-bytes ceiling (<= `cfg.max_idle_bytes`), tightened automatically as DXGI VRAM headroom shrinks.
    effective_max_idle_bytes: AtomicU64,
    ttl_100ns: u64,
    /// Windows threadpool timer (`PTP_TIMER`, `isize` in `windows-sys`) used to auto-drain over-cap
    /// pending bursts and enforce wall-clock TTL even when `Present` pauses. Zero once closed.
    timer: AtomicIsize,
    /// In-flight `SetThreadpoolTimer` caller count (spin-drained in Drop before `CloseThreadpoolTimer`).
    timer_users: AtomicU32,
    timer_armed: AtomicBool,
    current_frame: AtomicU64,
    active_heaps: AtomicU64,
    active_bytes: AtomicU64,
    pending_retired_heaps: AtomicU64,
    pending_retired_bytes: AtomicU64,
    /// Mirror of `idle_bytes + quarantined_bytes` updated under `CacheCore::inner`, letting
    /// `token_release` detect combined `retained + pending > effective_max_idle_bytes` without locking.
    retained_bytes_approx: AtomicU64,
}

impl RetiredPool {
    fn new(cfg: &CacheConfig) -> Self {
        let ttl_100ns = if cfg.ttl_seconds > 0.0 {
            (cfg.ttl_seconds * 10_000_000.0).ceil() as u64
        } else {
            0
        };
        Self {
            head: AtomicPtr::new(core::ptr::null_mut()),
            closed: AtomicBool::new(false),
            pressure_bypass: AtomicBool::new(false),
            effective_max_idle_bytes: AtomicU64::new(cfg.max_idle_bytes),
            ttl_100ns,
            timer: AtomicIsize::new(0),
            timer_users: AtomicU32::new(0),
            timer_armed: AtomicBool::new(false),
            current_frame: AtomicU64::new(0),
            active_heaps: AtomicU64::new(0),
            active_bytes: AtomicU64::new(0),
            pending_retired_heaps: AtomicU64::new(0),
            pending_retired_bytes: AtomicU64::new(0),
            retained_bytes_approx: AtomicU64::new(0),
        }
    }

    /// Lock-free timer arming callable from `token_release` (outside D3D12 lock concerns, never
    /// acquires our cache mutex, never calls back into D3D12).
    fn arm_timer(&self, delay_100ns: u64, window_ms: u32) {
        self.timer_users.fetch_add(1, AcqRel);
        let t = self.timer.load(Acquire);
        if t != 0 && !self.closed.load(Acquire) {
            let ft = relative_filetime_100ns(delay_100ns);
            // SAFETY: `t` is pinned live while `timer_users > 0` because Drop swaps `timer` to null
            // and waits for `timer_users == 0` before calling `CloseThreadpoolTimer`.
            unsafe {
                windows_sys::Win32::System::Threading::SetThreadpoolTimer(
                    t,
                    &ft,
                    0,
                    window_ms,
                );
            }
        }
        self.timer_users.fetch_sub(1, Release);
    }
}

impl Drop for RetiredPool {
    fn drop(&mut self) {
        // Belt-and-suspenders: never call ID3D12Heap::Release() directly here in case Drop runs
        // on a `token_release` thread under a D3D12 object lock; hand any leftover nodes to the
        // threadpool reaper instead.
        let mut head = self.head.swap(core::ptr::null_mut(), Acquire);
        while !head.is_null() {
            // SAFETY: last owner of RetiredPool; tokens here had no live cache left to drain them.
            unsafe {
                let next = (*head).next;
                (*head).pool = core::ptr::null();
                push_orphan(head);
                head = next;
            }
        }
    }
}

#[repr(C)]
struct HeapToken {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    next: *mut HeapToken,
    heap: *mut c_void,
    size: u64,
    heap_class: u8,
    residency_tainted: AtomicBool,
    retired_frame: u64,
    retired_qpc: u64,
    pool: *const RetiredPool,
}

unsafe extern "system" fn token_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: caller's out pointer and live token.
    unsafe {
        *out = core::ptr::null_mut();
        if iid.is_null() || *iid != IID_IUNKNOWN {
            return E_NOINTERFACE;
        }
        *out = this;
        (*(this as *mut HeapToken)).refs.fetch_add(1, SeqCst);
    }
    S_OK
}

unsafe extern "system" fn token_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: live token.
    unsafe { (*(this as *mut HeapToken)).refs.fetch_add(1, SeqCst) + 1 }
}

/// D3D12 may release private data while holding its internal object lock: never take a mutex or
/// call back into D3D12 here — push onto the lock-free retired stack (or orphan reaper if the
/// cache has already been dropped) and arm the coalesced threadpool timer when needed.
unsafe extern "system" fn token_release(this: *mut c_void) -> u32 {
    let tok = this as *mut HeapToken;
    // SAFETY: live token; when refcount reaches 0 it transfers exclusively to the retired/orphan stack.
    unsafe {
        let n = (*tok).refs.fetch_sub(1, SeqCst) - 1;
        if n == 0 {
            let pool_ptr = (*tok).pool;
            // Pin `RetiredPool` for the remainder of this function so a racing `StreamingHeapCache::drop`
            // cannot free `pool` between our push and the post-push `closed` re-check.
            Arc::increment_strong_count(pool_ptr);
            let pool_guard = Arc::from_raw(pool_ptr);

            let size = (*tok).size;
            let tainted = (*tok).residency_tainted.load(Acquire);
            (*tok).retired_frame = pool_guard.current_frame.load(Relaxed);
            (*tok).retired_qpc = qpc_now();
            pool_guard.active_heaps.fetch_sub(1, Relaxed);
            pool_guard.active_bytes.fetch_sub(size, Relaxed);

            if pool_guard.closed.load(SeqCst) {
                (*tok).pool = core::ptr::null();
                push_orphan(tok);
                // Release the Arc reference that `HeapToken` itself held.
                drop(Arc::from_raw(pool_ptr));
            } else {
                pool_guard.pending_retired_heaps.fetch_add(1, Relaxed);
                let new_pending =
                    pool_guard.pending_retired_bytes.fetch_add(size, Relaxed) + size;
                let mut next = pool_guard.head.load(Relaxed);
                loop {
                    (*tok).next = next;
                    match pool_guard
                        .head
                        .compare_exchange_weak(next, tok, SeqCst, Relaxed)
                    {
                        Ok(_) => break,
                        Err(actual) => next = actual,
                    }
                }
                // Dekker linearizability check: if `StreamingHeapCache::drop` set `closed = true`
                // concurrently with our push, drain any stranded nodes into the orphan reaper so
                // neither `RetiredPool` nor any `HeapToken`/`ID3D12Heap` can ever leak.
                if pool_guard.closed.load(SeqCst) {
                    let mut orphan = pool_guard.head.swap(core::ptr::null_mut(), Acquire);
                    let mut drained_count = 0u64;
                    let mut drained_bytes = 0u64;
                    while !orphan.is_null() {
                        let nxt = (*orphan).next;
                        drained_count += 1;
                        drained_bytes += (*orphan).size;
                        (*orphan).pool = core::ptr::null();
                        push_orphan(orphan);
                        // Safe: `pool_guard` still holds strong_count >= 1.
                        drop(Arc::from_raw(pool_ptr));
                        orphan = nxt;
                    }
                    if drained_count > 0 {
                        pool_guard
                            .pending_retired_heaps
                            .fetch_sub(drained_count, Relaxed);
                        pool_guard
                            .pending_retired_bytes
                            .fetch_sub(drained_bytes, Relaxed);
                    }
                } else if new_pending
                    .saturating_add(pool_guard.retained_bytes_approx.load(Relaxed))
                    > pool_guard.effective_max_idle_bytes.load(Relaxed)
                    || pool_guard.pressure_bypass.load(Acquire)
                    || tainted
                {
                    // Immediately drain on a threadpool worker (outside D3D12 lock) so pending
                    // bursts, disabled-mode returns, and tainted heaps never linger past budget.
                    pool_guard.timer_armed.store(true, SeqCst);
                    pool_guard.arm_timer(0, 0);
                } else if pool_guard.ttl_100ns > 0
                    && !pool_guard.timer_armed.swap(true, SeqCst)
                {
                    // Arm wall-clock TTL expiry even if Present stalls.
                    pool_guard.arm_timer(pool_guard.ttl_100ns + 200_000, 50);
                }
            }
            drop(pool_guard);
        }
        n
    }
}

static TOKEN_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: token_query,
    AddRef: token_add_ref,
    Release: token_release,
};

unsafe fn release_raw_heap(raw: *mut c_void) {
    if !raw.is_null() {
        // SAFETY: owning reference to ID3D12Heap dropped outside cache & D3D12 internal locks.
        drop(unsafe { ID3D12Heap::from_raw(raw) });
    }
}

/// If `pageable` is a live placed `ID3D12Resource` created by `StreamingHeapCache`, marks its
/// `HeapToken` as `residency_tainted` (so the heap is conservatively released rather than recycled
/// on resource destruction) and returns its owning `ID3D12Heap*` pointer (valid for at least the
/// lifetime of `pageable`).
///
/// Works even after `StreamingHeapCache` creation is switched off at runtime, for all surviving
/// placed resources until their final `Release()`.
///
/// # Safety
/// `pageable` must be a valid `ID3D12Pageable*` (or null) kept alive for the duration of the
/// caller's D3D12 residency API call.
pub unsafe fn translate_pageable_and_taint(pageable: *mut c_void) -> Option<*mut c_void> {
    if pageable.is_null() {
        return None;
    }
    // SAFETY: live ID3D12Pageable inherits ID3D12Object.
    let obj = unsafe { ID3D12Object::from_raw_borrowed(&pageable) }?;
    let mut raw: *mut c_void = core::ptr::null_mut();
    let mut size: u32 = core::mem::size_of::<*mut c_void>() as u32;
    // SAFETY: queries interface private data; on S_OK, D3D12 AddRef'd the returned IUnknown*.
    let ok = unsafe { obj.GetPrivateData(&HEAP_TOKEN_GUID, &mut size, Some((&raw mut raw).cast())) }
        .is_ok();
    if !ok || size != core::mem::size_of::<*mut c_void>() as u32 || raw.is_null() {
        return None;
    }
    // SAFETY: owns the temporary reference added by GetPrivateData (released at scope end while
    // `pageable` still holds its own ref, so refcount drops >=2 -> >=1 and never retires here).
    let _temp_ref = unsafe { IUnknown::from_raw(raw) };
    let tok = unsafe { &*(raw as *const HeapToken) };
    if tok.vtbl != &raw const TOKEN_VTBL {
        return None;
    }
    tok.residency_tainted.store(true, Release);
    Some(tok.heap)
}

// ---- Core cache state -------------------------------------------------------------------------------------------------

struct CachedHeap {
    heap: *mut c_void,
    size: u64,
    heap_class: u8,
    retired_frame: u64,
    retired_qpc: u64,
}

// SAFETY: `ID3D12Heap` is free-threaded in D3D12 and exclusively owned while inside the cache.
unsafe impl Send for CachedHeap {}

struct CacheInner {
    quarantine: Vec<CachedHeap>,
    quarantined_bytes: u64,
    available: Vec<CachedHeap>,
    idle_bytes: u64,
    peak_retained_bytes: u64,
    hits: u64,
    misses: u64,
    hit_bytes: u64,
    miss_bytes: u64,
    fallbacks: u64,
    reject_small: u64,
    reject_large: u64,
    reject_align: u64,
    create_heap_count: u64,
    create_heap_ticks: u64,
    create_placed_ticks: u64,
    evicted_ttl: u64,
    evicted_cap: u64,
    evicted_pressure: u64,
    evicted_residency_tainted: u64,
}

impl CacheInner {
    fn new() -> Self {
        Self {
            quarantine: Vec::new(),
            quarantined_bytes: 0,
            available: Vec::new(),
            idle_bytes: 0,
            peak_retained_bytes: 0,
            hits: 0,
            misses: 0,
            hit_bytes: 0,
            miss_bytes: 0,
            fallbacks: 0,
            reject_small: 0,
            reject_large: 0,
            reject_align: 0,
            create_heap_count: 0,
            create_heap_ticks: 0,
            create_placed_ticks: 0,
            evicted_ttl: 0,
            evicted_cap: 0,
            evicted_pressure: 0,
            evicted_residency_tainted: 0,
        }
    }

    fn retained_bytes(&self) -> u64 {
        self.idle_bytes.saturating_add(self.quarantined_bytes)
    }

    fn oldest_retired_qpc(&self) -> Option<u64> {
        self.available
            .iter()
            .chain(self.quarantine.iter())
            .map(|e| e.retired_qpc)
            .min()
    }

    fn update_peak(&mut self) {
        let r = self.retained_bytes();
        if r > self.peak_retained_bytes {
            self.peak_retained_bytes = r;
        }
    }
}

struct DeviceCaps {
    probed: AtomicBool,
    tier2: AtomicBool,
    not_zeroed: AtomicBool,
}

impl DeviceCaps {
    const fn new() -> Self {
        Self {
            probed: AtomicBool::new(false),
            tier2: AtomicBool::new(false),
            not_zeroed: AtomicBool::new(false),
        }
    }

    fn ensure_probed(&self, device: &ID3D12Device) -> (bool, bool) {
        if !self.probed.load(Acquire) {
            let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
            // SAFETY: plain feature query on live device.
            let tier2 = unsafe {
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS,
                        (&raw mut opts).cast(),
                        core::mem::size_of_val(&opts) as u32,
                    )
                    .is_ok()
            } && opts.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;

            let mut opts7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            // SAFETY: same probe D3D12MA uses for D3D12_HEAP_FLAG_CREATE_NOT_ZEROED.
            let not_zeroed = unsafe {
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut opts7).cast(),
                        core::mem::size_of_val(&opts7) as u32,
                    )
                    .is_ok()
            };
            self.tier2.store(tier2, Relaxed);
            self.not_zeroed.store(not_zeroed, Relaxed);
            self.probed.store(true, Release);
        }
        (self.tier2.load(Relaxed), self.not_zeroed.load(Relaxed))
    }
}

struct CacheCore {
    cfg: CacheConfig,
    retired: Arc<RetiredPool>,
    inner: Mutex<CacheInner>,
    caps: DeviceCaps,
}

unsafe extern "system" fn ttl_timer_cb(
    _instance: windows_sys::Win32::System::Threading::PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _timer: windows_sys::Win32::System::Threading::PTP_TIMER,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: `StreamingHeapCache::drop` cancels and waits for all running callbacks via
    // `WaitForThreadpoolTimerCallbacks(t, TRUE)` before dropping `self.core`, so `core` is pinned
    // and valid for the entire duration of this callback.
    let core = unsafe { &*(context as *const CacheCore) };
    if core.retired.closed.load(Acquire) {
        return;
    }
    core.retired.timer_armed.store(false, SeqCst);
    let pressure = core.retired.pressure_bypass.load(Acquire);
    core.trim_at(qpc_now(), pressure);
}

impl CacheCore {
    fn ttl_ticks(&self) -> u64 {
        (self.cfg.ttl_seconds.max(0.0) * qpc_freq() as f64) as u64
    }

    /// Move lock-free retired tokens into `quarantine` / `available` (or `to_release` when
    /// residency-tainted or under active VRAM pressure).
    fn drain_retired_locked(
        &self,
        st: &mut CacheInner,
        cur_frame: u64,
        discard_for_pressure: bool,
        to_release: &mut Vec<*mut c_void>,
    ) {
        let mut head = self.retired.head.swap(core::ptr::null_mut(), SeqCst);
        let mut drained_count = 0u64;
        let mut drained_bytes = 0u64;
        while !head.is_null() {
            // SAFETY: exclusive ownership transferred from token_release.
            unsafe {
                let next = (*head).next;
                let tainted = (*head).residency_tainted.load(Acquire);
                let entry = CachedHeap {
                    heap: (*head).heap,
                    size: (*head).size,
                    heap_class: (*head).heap_class,
                    retired_frame: (*head).retired_frame,
                    retired_qpc: (*head).retired_qpc,
                };
                drained_count += 1;
                drained_bytes += entry.size;
                // Drop the Arc reference that HeapToken held to RetiredPool.
                drop(Arc::from_raw((*head).pool));
                drop(Box::from_raw(head));

                if tainted {
                    st.evicted_residency_tainted += 1;
                    to_release.push(entry.heap);
                } else if discard_for_pressure {
                    st.evicted_pressure += 1;
                    to_release.push(entry.heap);
                } else if cur_frame.saturating_sub(entry.retired_frame)
                    >= self.cfg.quarantine_frames
                {
                    st.idle_bytes += entry.size;
                    st.available.push(entry);
                } else {
                    st.quarantined_bytes += entry.size;
                    st.quarantine.push(entry);
                }
                head = next;
            }
        }
        if drained_count > 0 {
            self.retired
                .pending_retired_heaps
                .fetch_sub(drained_count, Relaxed);
            self.retired
                .pending_retired_bytes
                .fetch_sub(drained_bytes, Relaxed);
        }

        // Promote any previously quarantined heaps whose frame delay has elapsed.
        let mut i = 0;
        while i < st.quarantine.len() {
            if cur_frame.saturating_sub(st.quarantine[i].retired_frame)
                >= self.cfg.quarantine_frames
            {
                let entry = st.quarantine.swap_remove(i);
                st.quarantined_bytes -= entry.size;
                if discard_for_pressure {
                    st.evicted_pressure += 1;
                    to_release.push(entry.heap);
                } else {
                    st.idle_bytes += entry.size;
                    st.available.push(entry);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Evict expired-TTL entries from BOTH `available` and `quarantine`.
    fn evict_ttl_locked(&self, st: &mut CacheInner, now_qpc: u64, to_release: &mut Vec<*mut c_void>) {
        let ttl_ticks = self.ttl_ticks();
        if ttl_ticks == 0 {
            return;
        }
        let mut i = 0;
        while i < st.available.len() {
            if now_qpc.saturating_sub(st.available[i].retired_qpc) >= ttl_ticks {
                let entry = st.available.swap_remove(i);
                st.idle_bytes -= entry.size;
                st.evicted_ttl += 1;
                to_release.push(entry.heap);
            } else {
                i += 1;
            }
        }
        let mut j = 0;
        while j < st.quarantine.len() {
            if now_qpc.saturating_sub(st.quarantine[j].retired_qpc) >= ttl_ticks {
                let entry = st.quarantine.swap_remove(j);
                st.quarantined_bytes -= entry.size;
                st.evicted_ttl += 1;
                to_release.push(entry.heap);
            } else {
                j += 1;
            }
        }
    }

    /// Enforce `idle_bytes + quarantined_bytes <= effective_max_idle_bytes`.
    /// Uses cost-aware LRU on `available` (preferring older large heaps over tiny 128 KB heaps so
    /// cap eviction frees maximal VRAM per future `CreateHeap` call; TTL still evicts all sizes),
    /// then evicts oldest `quarantine` heaps if quarantine alone exceeds the cap.
    fn enforce_cap_locked(&self, st: &mut CacheInner, now_qpc: u64, to_release: &mut Vec<*mut c_void>) {
        let cap = self.retired.effective_max_idle_bytes.load(Acquire);
        let min_age_ticks = qpc_freq() / 2; // 0.5 s floor prevents evicting brand-new large heaps ahead of older same-size heaps
        while st.retained_bytes() > cap && !st.available.is_empty() {
            let victim_idx = st
                .available
                .iter()
                .enumerate()
                .max_by_key(|(_, e)| {
                    let age = now_qpc.saturating_sub(e.retired_qpc).saturating_add(min_age_ticks);
                    (age as u128).saturating_mul(e.size as u128)
                })
                .map(|(idx, _)| idx)
                .unwrap();
            let entry = st.available.swap_remove(victim_idx);
            st.idle_bytes -= entry.size;
            st.evicted_cap += 1;
            to_release.push(entry.heap);
        }
        while st.retained_bytes() > cap && !st.quarantine.is_empty() {
            let oldest_idx = st
                .quarantine
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.retired_qpc)
                .map(|(idx, _)| idx)
                .unwrap();
            let entry = st.quarantine.swap_remove(oldest_idx);
            st.quarantined_bytes -= entry.size;
            st.evicted_cap += 1;
            to_release.push(entry.heap);
        }
        st.update_peak();
        self.retired
            .retained_bytes_approx
            .store(st.retained_bytes(), Release);
    }

    fn collect_evictions_locked(
        &self,
        st: &mut CacheInner,
        now_qpc: u64,
        vram_pressure_high: bool,
        to_release: &mut Vec<*mut c_void>,
    ) {
        if vram_pressure_high {
            self.retired.pressure_bypass.store(true, Release);
            for entry in st.available.drain(..) {
                to_release.push(entry.heap);
                st.evicted_pressure += 1;
            }
            st.idle_bytes = 0;
            for entry in st.quarantine.drain(..) {
                to_release.push(entry.heap);
                st.evicted_pressure += 1;
            }
            st.quarantined_bytes = 0;
            self.retired.retained_bytes_approx.store(0, Release);
            return;
        }
        self.retired.pressure_bypass.store(false, Release);
        self.evict_ttl_locked(st, now_qpc, to_release);
        self.enforce_cap_locked(st, now_qpc, to_release);
    }

    fn reschedule_ttl_timer_if_needed(&self, oldest_qpc: Option<u64>, now_qpc: u64) {
        let Some(oldest) = oldest_qpc else {
            return;
        };
        let ttl_ticks = self.ttl_ticks();
        if ttl_ticks == 0 || self.retired.closed.load(Acquire) {
            return;
        }
        let elapsed = now_qpc.saturating_sub(oldest);
        let rem_ticks = ttl_ticks.saturating_sub(elapsed);
        let rem_100ns = ((rem_ticks as u128).saturating_mul(10_000_000) / (qpc_freq() as u128))
            as u64;
        // At least 15 ms to avoid spinning on clock granularity.
        self.retired.timer_armed.store(true, Release);
        self.retired.arm_timer(rem_100ns.max(150_000), 25);
    }

    fn trim_at(&self, now_qpc: u64, vram_pressure_high: bool) {
        self.trim_at_inner(now_qpc, vram_pressure_high, false);
    }

    fn trim_sync_pressure(&self) {
        self.trim_at_inner(qpc_now(), true, true);
        AsyncHeapReaper::global().flush_sync();
    }

    fn trim_at_inner(&self, now_qpc: u64, vram_pressure_high: bool, sync_release: bool) {
        let cur_frame = self.retired.current_frame.load(Acquire);
        let mut to_release = Vec::new();
        let oldest_left = {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            self.drain_retired_locked(&mut st, cur_frame, vram_pressure_high, &mut to_release);
            self.collect_evictions_locked(&mut st, now_qpc, vram_pressure_high, &mut to_release);
            if vram_pressure_high {
                None
            } else {
                st.oldest_retired_qpc()
            }
        };
        if sync_release {
            for raw in to_release {
                // SAFETY: released outside the cache mutex.
                unsafe { release_raw_heap(raw) };
            }
            drain_orphan_heaps();
        } else {
            AsyncHeapReaper::global().enqueue(to_release, vram_pressure_high);
        }
        if !vram_pressure_high {
            self.reschedule_ttl_timer_if_needed(oldest_left, now_qpc);
        }
    }

    fn drain_and_release_all(&self) {
        let mut to_release = Vec::new();
        {
            let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let mut head = self.retired.head.swap(core::ptr::null_mut(), SeqCst);
            let mut drained_count = 0u64;
            let mut drained_bytes = 0u64;
            while !head.is_null() {
                // SAFETY: exclusive ownership from retired stack.
                unsafe {
                    let next = (*head).next;
                    drained_count += 1;
                    drained_bytes += (*head).size;
                    to_release.push((*head).heap);
                    drop(Arc::from_raw((*head).pool));
                    drop(Box::from_raw(head));
                    head = next;
                }
            }
            if drained_count > 0 {
                self.retired
                    .pending_retired_heaps
                    .fetch_sub(drained_count, Relaxed);
                self.retired
                    .pending_retired_bytes
                    .fetch_sub(drained_bytes, Relaxed);
            }
            for e in st.quarantine.drain(..) {
                to_release.push(e.heap);
            }
            st.quarantined_bytes = 0;
            for e in st.available.drain(..) {
                to_release.push(e.heap);
            }
            st.idle_bytes = 0;
            self.retired.retained_bytes_approx.store(0, Release);
        }
        for raw in to_release {
            // SAFETY: released outside the cache mutex.
            unsafe { release_raw_heap(raw) };
        }
        AsyncHeapReaper::global().flush_sync();
        drain_orphan_heaps();
    }
}

/// 1-to-1 `ID3D12Heap` TTL recycler (heap-pinned `Arc<CacheCore>` so the Windows threadpool timer
/// callback context stays valid even if `StreamingHeapCache` is moved).
pub struct StreamingHeapCache {
    core: Arc<CacheCore>,
}

impl StreamingHeapCache {
    pub fn new(cfg: CacheConfig) -> Self {
        drain_orphan_heaps();
        let core = Arc::new(CacheCore {
            cfg,
            retired: Arc::new(RetiredPool::new(&cfg)),
            inner: Mutex::new(CacheInner::new()),
            caps: DeviceCaps::new(),
        });
        // SAFETY: `Arc::as_ptr(&core)` stays pinned and valid until `StreamingHeapCache::drop`
        // cancels and waits for all timer callbacks before dropping `self.core`.
        let timer = unsafe {
            windows_sys::Win32::System::Threading::CreateThreadpoolTimer(
                Some(ttl_timer_cb),
                Arc::as_ptr(&core) as *mut c_void,
                core::ptr::null(),
            )
        };
        if timer != 0 {
            core.retired.timer.store(timer, Release);
        }
        Self { core }
    }

    /// Advance the frame epoch. Must be called strictly once per presented game frame
    /// (`IDXGISwapChain::Present`), never per `ExecuteCommandLists`.
    pub fn advance_frame(&self) -> u64 {
        self.core.retired.current_frame.fetch_add(1, AcqRel) + 1
    }

    pub fn current_frame(&self) -> u64 {
        self.core.retired.current_frame.load(Acquire)
    }

    /// Fast O(1) check used by residency hooks to skip scanning when no cache-backed placed
    /// resources are currently alive.
    pub fn has_active_heaps(&self) -> bool {
        self.core.retired.active_heaps.load(Acquire) != 0
    }

    /// Lock-free O(1) check safe to call on `Present` without ever acquiring `inner` mutex.
    pub fn has_any_heaps_fast(&self) -> bool {
        self.core.retired.active_heaps.load(Acquire) != 0
            || self.core.retired.pending_retired_heaps.load(Acquire) != 0
            || self.core.retired.retained_bytes_approx.load(Acquire) != 0
    }

    /// True if any heaps are currently active, pending retirement, quarantined, or idle.
    pub fn has_any_heaps(&self) -> bool {
        if self.has_any_heaps_fast() {
            return true;
        }
        let st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
        !st.quarantine.is_empty() || !st.available.is_empty()
    }

    /// Current dynamic retained-bytes cap (in bytes).
    pub fn effective_max_idle_bytes(&self) -> u64 {
        self.core.retired.effective_max_idle_bytes.load(Acquire)
    }

    /// Update adaptive idle-cap ceiling from live DXGI local VRAM `(usage, budget)` bytes.
    /// Returns `true` when VRAM pressure is high (caller should pass `true` to `trim`).
    pub fn update_vram_budget(&self, usage: u64, budget: u64) -> bool {
        let ceiling = self.core.cfg.max_idle_bytes;
        if budget == 0 {
            self.core
                .retired
                .effective_max_idle_bytes
                .store(ceiling, Release);
            return false;
        }
        let free = budget.saturating_sub(usage);
        if usage >= budget.saturating_mul(92) / 100 || free < (256 << 20) {
            self.core.retired.effective_max_idle_bytes.store(0, Release);
            return true;
        }
        let target = if usage >= budget.saturating_mul(86) / 100 || free < (768 << 20) {
            ceiling.min(64 << 20)
        } else if usage >= budget.saturating_mul(78) / 100 || free < (1536 << 20) {
            ceiling.min(128 << 20)
        } else {
            ceiling
        };
        self.core
            .retired
            .effective_max_idle_bytes
            .store(target, Release);
        false
    }

    pub fn min_bytes(&self) -> u64 {
        self.core.cfg.min_bytes
    }

    pub fn max_bytes(&self) -> u64 {
        self.core.cfg.max_bytes
    }

    /// Fast eligibility check before querying `GetResourceAllocationInfo`.
    pub fn is_desc_eligible(
        hp: *const D3D12_HEAP_PROPERTIES,
        heap_flags: i32,
        desc: *const D3D12_RESOURCE_DESC,
        initial_state: i32,
        clear_value: *const c_void,
        protected_session: *mut c_void,
        riid: *const GUID,
    ) -> bool {
        if hp.is_null()
            || desc.is_null()
            || riid.is_null()
            || !clear_value.is_null()
            || !protected_session.is_null()
        {
            return false;
        }
        // SAFETY: caller's input pointers, checked non-null above.
        let (hp, d, riid) = unsafe { (&*hp, &*desc, &*riid) };
        if *riid != ID3D12Resource::IID {
            return false;
        }
        if hp.Type != D3D12_HEAP_TYPE_DEFAULT
            || hp.CreationNodeMask > 1
            || hp.VisibleNodeMask > 1
        {
            return false;
        }
        if (heap_flags & !ALLOWED_HEAP_FLAG_MASK) != 0 {
            return false;
        }
        if initial_state == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.0 {
            return false;
        }
        if d.Flags != D3D12_RESOURCE_FLAG_NONE {
            return false;
        }
        if d.SampleDesc.Count > 1 {
            return false;
        }
        matches!(
            d.Dimension,
            D3D12_RESOURCE_DIMENSION_BUFFER
                | D3D12_RESOURCE_DIMENSION_TEXTURE1D
                | D3D12_RESOURCE_DIMENSION_TEXTURE2D
                | D3D12_RESOURCE_DIMENSION_TEXTURE3D
        )
    }

    fn heap_class_for(desc: &D3D12_RESOURCE_DESC, tier2: bool) -> u8 {
        if tier2 {
            0
        } else if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            1
        } else {
            2
        }
    }

    fn heap_flags_for(
        heap_class: u8,
        not_zeroed: bool,
    ) -> windows::Win32::Graphics::Direct3D12::D3D12_HEAP_FLAGS {
        let base = match heap_class {
            0 => D3D12_HEAP_FLAG_ALLOW_ALL_BUFFERS_AND_TEXTURES,
            1 => D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            _ => D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        if not_zeroed {
            base | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED
        } else {
            base
        }
    }

    /// Drain retired heaps and evict expired / over-cap / pressure-evicted heaps.
    pub fn trim(&self, vram_pressure_high: bool) {
        self.core.trim_at(qpc_now(), vram_pressure_high);
    }

    /// Deterministic variant of `trim` taking an explicit QPC timestamp (useful for unit tests).
    pub fn trim_at(&self, now_qpc: u64, vram_pressure_high: bool) {
        self.core.trim_at(now_qpc, vram_pressure_high);
    }

    /// Release all retired, quarantined, and idle heaps immediately (for shutdown & leak tests).
    pub fn drain_and_release_all(&self) {
        self.core.drain_and_release_all();
    }

    /// Attempt to satisfy a `CreateCommittedResource` call using a recycled 1-to-1 `ID3D12Heap`.
    ///
    /// Returns `Some(RecycledResource)` on success, `None` if ineligible, bypassed under VRAM
    /// pressure, or on fallback (caller should proceed with original `CreateCommittedResource`).
    ///
    /// # Safety
    /// `device_raw` must be a valid `ID3D12Device*`, pointers must be valid for the call, and
    /// `create_placed_raw` must be the real (unhooked) `ID3D12Device::CreatePlacedResource`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn try_create(
        &self,
        device_raw: *mut c_void,
        hp: *const D3D12_HEAP_PROPERTIES,
        heap_flags: i32,
        desc: *const D3D12_RESOURCE_DESC,
        initial_state: i32,
        clear_value: *const c_void,
        protected_session: *mut c_void,
        riid: *const GUID,
        create_placed_raw: CreatePlacedRawFn,
    ) -> Option<RecycledResource> {
        unsafe {
            self.try_create_tracked(
                device_raw,
                hp,
                heap_flags,
                desc,
                initial_state,
                clear_value,
                protected_session,
                riid,
                create_placed_raw,
                None,
            )
        }
    }

    /// Variant of `try_create` that optionally writes back the queried `SizeInBytes` even when
    /// rejecting/falling back so the caller never queries `GetResourceAllocationInfo` twice.
    ///
    /// # Safety
    /// Same requirements as `try_create`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn try_create_tracked(
        &self,
        device_raw: *mut c_void,
        hp: *const D3D12_HEAP_PROPERTIES,
        heap_flags: i32,
        desc: *const D3D12_RESOURCE_DESC,
        initial_state: i32,
        clear_value: *const c_void,
        protected_session: *mut c_void,
        riid: *const GUID,
        create_placed_raw: CreatePlacedRawFn,
        out_alloc_bytes: Option<&mut u64>,
    ) -> Option<RecycledResource> {
        if !Self::is_desc_eligible(
            hp,
            heap_flags,
            desc,
            initial_state,
            clear_value,
            protected_session,
            riid,
        ) {
            return None;
        }
        // Under active VRAM pressure or disabled mode, do not accumulate additional cached heaps.
        if self.core.retired.pressure_bypass.load(Acquire) {
            if self.core.retired.pending_retired_heaps.load(Relaxed) != 0 {
                self.trim(true);
            }
            return None;
        }

        // SAFETY: live device & validated desc/hp.
        let device = unsafe { ID3D12Device::from_raw_borrowed(&device_raw) }?;
        let d = unsafe { *desc };
        let hp_val = unsafe { *hp };
        let (alloc_bytes, align) = if let Some(buf_bytes) = fast_buffer_allocation_bytes(&d) {
            (buf_bytes, ALIGN_64K)
        } else {
            let info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
            (info.SizeInBytes, info.Alignment)
        };
        if let Some(slot) = out_alloc_bytes {
            if alloc_bytes != u64::MAX {
                *slot = alloc_bytes;
            }
        }
        if alloc_bytes == u64::MAX || alloc_bytes < self.core.cfg.min_bytes {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.reject_small += 1;
            return None;
        }
        if alloc_bytes > self.core.cfg.max_bytes {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.reject_large += 1;
            return None;
        }
        if align > ALIGN_64K {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.reject_align += 1;
            return None;
        }
        let need = (alloc_bytes + ALIGN_64K - 1) & !(ALIGN_64K - 1);
        let max_acceptable =
            need.saturating_add((need >> 3).saturating_mul(self.core.cfg.max_slack_eighths));

        let (tier2, not_zeroed) = self.core.caps.ensure_probed(device);
        let heap_class = Self::heap_class_for(&d, tier2);
        let cur_frame = self.core.retired.current_frame.load(Acquire);
        let now_qpc = qpc_now();

        // 1. Drain newly retired tokens, evict TTL-expired entries BEFORE matching (so an expired
        // heap can never be reused), pop best-fit, and enforce cap.
        let mut to_release = Vec::new();
        let popped = {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            self.core
                .drain_retired_locked(&mut st, cur_frame, false, &mut to_release);
            self.core.evict_ttl_locked(&mut st, now_qpc, &mut to_release);
            let best_idx = st
                .available
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.heap_class == heap_class && e.size >= need && e.size <= max_acceptable
                })
                .min_by_key(|(_, e)| e.size)
                .map(|(idx, _)| idx);
            let popped = if let Some(idx) = best_idx {
                let e = st.available.swap_remove(idx);
                st.idle_bytes -= e.size;
                st.hits += 1;
                st.hit_bytes += alloc_bytes;
                Some((e.heap, e.size, true))
            } else {
                st.misses += 1;
                st.miss_bytes += alloc_bytes;
                None
            };
            self.core.enforce_cap_locked(&mut st, now_qpc, &mut to_release);
            popped
        };
        AsyncHeapReaper::global().enqueue(to_release, false);

        // 2. On cache miss, allocate an exact-size ID3D12Heap outside our mutex.
        let (heap_raw, heap_size, hit) = match popped {
            Some(v) => v,
            None => {
                let mut hdesc = D3D12_HEAP_DESC {
                    SizeInBytes: need,
                    Properties: D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        CPUPageProperty: hp_val.CPUPageProperty,
                        MemoryPoolPreference: hp_val.MemoryPoolPreference,
                        CreationNodeMask: hp_val.CreationNodeMask,
                        VisibleNodeMask: hp_val.VisibleNodeMask,
                    },
                    Alignment: ALIGN_64K,
                    Flags: Self::heap_flags_for(heap_class, not_zeroed),
                };
                let mut created: Option<ID3D12Heap> = None;
                let t0 = qpc_now();
                // SAFETY: valid heap desc on live device.
                let mut res = unsafe { device.CreateHeap(&hdesc, &mut created) };
                if res.is_err() && not_zeroed {
                    hdesc.Flags = Self::heap_flags_for(heap_class, false);
                    res = unsafe { device.CreateHeap(&hdesc, &mut created) };
                    if res.is_ok() {
                        self.core.caps.not_zeroed.store(false, Relaxed);
                    }
                }
                if res.is_err() {
                    self.core.trim_sync_pressure();
                    res = unsafe { device.CreateHeap(&hdesc, &mut created) };
                }
                let dt = qpc_now().saturating_sub(t0);
                {
                    let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
                    st.create_heap_count += 1;
                    st.create_heap_ticks += dt;
                    if res.is_err() || created.is_none() {
                        st.fallbacks += 1;
                        return None;
                    }
                }
                (created.unwrap().into_raw(), need, false)
            }
        };

        // 3. Create placed resource at offset 0 via the unhooked CreatePlacedResource.
        // On error (e.g. OOM while idle/quarantined heaps occupy VRAM), flush aggressively and retry once.
        let mut res_raw: *mut c_void = core::ptr::null_mut();
        let tp0 = qpc_now();
        // SAFETY: heap_raw is a valid ID3D12Heap of size >= need and alignment 64 KB.
        let mut hr = unsafe {
            create_placed_raw(
                device_raw,
                heap_raw,
                0,
                desc,
                initial_state,
                core::ptr::null(),
                riid,
                &mut res_raw,
            )
        };
        if hr.is_err() || res_raw.is_null() {
            self.core.trim_sync_pressure();
            res_raw = core::ptr::null_mut();
            hr = unsafe {
                create_placed_raw(
                    device_raw,
                    heap_raw,
                    0,
                    desc,
                    initial_state,
                    core::ptr::null(),
                    riid,
                    &mut res_raw,
                )
            };
        }
        let dtp = qpc_now().saturating_sub(tp0);
        {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.create_placed_ticks += dtp;
        }
        if hr.is_err() || res_raw.is_null() {
            AsyncHeapReaper::global().enqueue(vec![heap_raw], false);
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.fallbacks += 1;
            return None;
        }

        // 4. Attach lock-free HeapToken as private data so heap returns automatically on Resource::Release().
        let pool_ptr = Arc::into_raw(Arc::clone(&self.core.retired));
        let tok_ptr = Box::into_raw(Box::new(HeapToken {
            vtbl: &TOKEN_VTBL,
            refs: AtomicU32::new(1),
            next: core::ptr::null_mut(),
            heap: heap_raw,
            size: heap_size,
            heap_class,
            residency_tainted: AtomicBool::new(false),
            retired_frame: 0,
            retired_qpc: 0,
            pool: pool_ptr,
        }));
        self.core.retired.active_heaps.fetch_add(1, Relaxed);
        self.core.retired.active_bytes.fetch_add(heap_size, Relaxed);

        let attached = unsafe {
            // SAFETY: res_raw is a live ID3D12Resource; `owner` holds creation ref (dropped after SetPrivateDataInterface).
            let owner = IUnknown::from_raw(tok_ptr.cast());
            ID3D12Resource::from_raw_borrowed(&res_raw)
                .is_some_and(|r| r.SetPrivateDataInterface(&HEAP_TOKEN_GUID, &owner).is_ok())
        };
        if !attached {
            unsafe { drop(ID3D12Resource::from_raw(res_raw)) };
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            st.fallbacks += 1;
            return None;
        }

        Some(RecycledResource {
            resource: res_raw,
            heap: heap_raw,
            allocation_bytes: alloc_bytes,
            heap_bytes: heap_size,
            hit,
        })
    }

    /// Snapshot live telemetry while preserving cap & TTL invariants.
    pub fn stats(&self) -> CacheStats {
        let cur_frame = self.core.retired.current_frame.load(Acquire);
        let now_qpc = qpc_now();
        let mut to_release = Vec::new();
        let snap = {
            let mut st = self.core.inner.lock().unwrap_or_else(|p| p.into_inner());
            let pressure = self.core.retired.pressure_bypass.load(Acquire);
            self.core
                .drain_retired_locked(&mut st, cur_frame, pressure, &mut to_release);
            if pressure {
                self.core
                    .collect_evictions_locked(&mut st, now_qpc, true, &mut to_release);
            } else {
                self.core.evict_ttl_locked(&mut st, now_qpc, &mut to_release);
                self.core.enforce_cap_locked(&mut st, now_qpc, &mut to_release);
            }
            CacheStats {
                hits: st.hits,
                misses: st.misses,
                hit_bytes: st.hit_bytes,
                miss_bytes: st.miss_bytes,
                fallbacks: st.fallbacks,
                reject_small: st.reject_small,
                reject_large: st.reject_large,
                reject_align: st.reject_align,
                create_heap_count: st.create_heap_count,
                create_heap_us: ticks_to_us(st.create_heap_ticks),
                create_placed_us: ticks_to_us(st.create_placed_ticks),
                evicted_ttl: st.evicted_ttl,
                evicted_cap: st.evicted_cap,
                evicted_pressure: st.evicted_pressure,
                evicted_residency_tainted: st.evicted_residency_tainted,
                active_heaps: self.core.retired.active_heaps.load(Relaxed),
                active_bytes: self.core.retired.active_bytes.load(Relaxed),
                pending_retired_heaps: self.core.retired.pending_retired_heaps.load(Relaxed),
                pending_retired_bytes: self.core.retired.pending_retired_bytes.load(Relaxed),
                quarantined_heaps: st.quarantine.len() as u64,
                quarantined_bytes: st.quarantined_bytes,
                idle_heaps: st.available.len() as u64,
                idle_bytes: st.idle_bytes,
                peak_retained_bytes: st.peak_retained_bytes,
                pressure_bypass: pressure,
                tier2: self.core.caps.tier2.load(Relaxed),
                not_zeroed: self.core.caps.not_zeroed.load(Relaxed),
            }
        };
        AsyncHeapReaper::global().enqueue(to_release, snap.pressure_bypass);
        snap
    }

    /// Peek raw counts without draining `retired.head` (useful for observing `pending_retired_*`).
    pub fn peek_pending_retired(&self) -> (u64, u64) {
        (
            self.core.retired.pending_retired_heaps.load(Acquire),
            self.core.retired.pending_retired_bytes.load(Acquire),
        )
    }

    #[cfg(test)]
    fn retired_weak(&self) -> std::sync::Weak<RetiredPool> {
        Arc::downgrade(&self.core.retired)
    }
}

impl Drop for StreamingHeapCache {
    fn drop(&mut self) {
        // 1. Mark closed with SeqCst and swap out timer handle so no new SetThreadpoolTimer calls start.
        self.core.retired.closed.store(true, SeqCst);
        let timer = self.core.retired.timer.swap(0, SeqCst);
        // 2. Wait for any in-flight `token_release` call to `SetThreadpoolTimer` to exit.
        while self.core.retired.timer_users.load(Acquire) != 0 {
            core::hint::spin_loop();
        }
        // 3. Cancel pending timer callbacks and wait for any running callback to finish BEFORE dropping `core`.
        if timer != 0 {
            // SAFETY: exclusive ownership of valid PTP_TIMER; no other thread can touch it now.
            unsafe {
                windows_sys::Win32::System::Threading::SetThreadpoolTimer(
                    timer,
                    core::ptr::null(),
                    0,
                    0,
                );
                windows_sys::Win32::System::Threading::WaitForThreadpoolTimerCallbacks(timer, 1);
                windows_sys::Win32::System::Threading::CloseThreadpoolTimer(timer);
            }
        }
        // 4. Drain all retired, quarantined, and idle heaps.
        self.core.drain_and_release_all();
    }
}

// ---- WARP + D3D12 Debug Layer test suite ------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Foundation::E_OUTOFMEMORY;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12CreateDevice, D3D12GetDebugInterface, ID3D12CommandAllocator, ID3D12CommandList,
        ID3D12CommandQueue, ID3D12Debug, ID3D12Device1, ID3D12Device3, ID3D12Fence,
        ID3D12GraphicsCommandList, ID3D12InfoQueue, ID3D12Pageable,
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
        D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_TYPE_READBACK,
        D3D12_HEAP_TYPE_UPLOAD, D3D12_MESSAGE_SEVERITY_ERROR, D3D12_MESSAGE_SEVERITY_WARNING,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESIDENCY_FLAG_NONE,
        D3D12_RESIDENCY_PRIORITY_NORMAL, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
        D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
        D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT,
        D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
        D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

    struct WarpEnv {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        alloc: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        fence_val: u64,
        info_queue: Option<ID3D12InfoQueue>,
        create_placed_raw: CreatePlacedRawFn,
    }

    impl WarpEnv {
        fn new(enable_debug: bool) -> Self {
            unsafe {
                if enable_debug {
                    let mut dbg: Option<ID3D12Debug> = None;
                    if D3D12GetDebugInterface(&mut dbg).is_ok() {
                        if let Some(d) = dbg {
                            d.EnableDebugLayer();
                        }
                    }
                }
                let factory: IDXGIFactory4 = CreateDXGIFactory1().expect("DXGI factory");
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("WARP adapter");
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                    .expect("D3D12CreateDevice WARP");
                let device = device.unwrap();
                let info_queue = device.cast::<ID3D12InfoQueue>().ok();
                if let Some(iq) = &info_queue {
                    iq.ClearStoredMessages();
                }
                let qdesc = D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                };
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&qdesc).unwrap();
                let alloc: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .unwrap();
                list.Close().unwrap();
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                let vt = *(device.as_raw() as *const *const *const c_void);
                let create_placed_raw: CreatePlacedRawFn = core::mem::transmute(*vt.add(29));
                Self {
                    device,
                    queue,
                    alloc,
                    list,
                    fence,
                    fence_val: 0,
                    info_queue,
                    create_placed_raw,
                }
            }
        }

        fn wait_gpu(&mut self) {
            unsafe {
                self.fence_val += 1;
                let v = self.fence_val;
                self.queue.Signal(&self.fence, v).unwrap();
                if self.fence.GetCompletedValue() < v {
                    let ev = CreateEventW(None, false, false, None).unwrap();
                    self.fence.SetEventOnCompletion(v, ev).unwrap();
                    WaitForSingleObject(ev, INFINITE);
                    let _ = windows::Win32::Foundation::CloseHandle(ev);
                }
            }
        }

        fn assert_no_debug_messages(&self) {
            let Some(iq) = &self.info_queue else { return };
            unsafe {
                let n = iq.GetNumStoredMessages();
                let mut problems = Vec::new();
                for i in 0..n {
                    let mut len = 0usize;
                    let _ = iq.GetMessage(i, None, &mut len);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u8; len];
                    let msg_ptr =
                        buf.as_mut_ptr() as *mut windows::Win32::Graphics::Direct3D12::D3D12_MESSAGE;
                    if iq.GetMessage(i, Some(msg_ptr), &mut len).is_ok() {
                        let msg = &*msg_ptr;
                        if msg.Severity == D3D12_MESSAGE_SEVERITY_ERROR
                            || msg.Severity == D3D12_MESSAGE_SEVERITY_WARNING
                            || msg.Severity.0 <= 1
                        {
                            let desc = core::slice::from_raw_parts(
                                msg.pDescription,
                                msg.DescriptionByteLength.saturating_sub(1),
                            );
                            problems.push(format!(
                                "sev={} id={:?}: {}",
                                msg.Severity.0,
                                msg.ID,
                                String::from_utf8_lossy(desc)
                            ));
                        }
                    }
                }
                iq.ClearStoredMessages();
                assert!(
                    problems.is_empty(),
                    "D3D12 Debug Layer reported {} errors/warnings:\n{}",
                    problems.len(),
                    problems.join("\n")
                );
            }
        }

        fn default_hp() -> D3D12_HEAP_PROPERTIES {
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            }
        }

        fn buf_desc(bytes: u64) -> D3D12_RESOURCE_DESC {
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            }
        }

        fn tex2d_desc(
            w: u64,
            h: u32,
            mips: u16,
            fmt: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        ) -> D3D12_RESOURCE_DESC {
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: w,
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: mips,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            }
        }

        fn create_staging(&self, bytes: u64, upload: bool) -> ID3D12Resource {
            let hp = D3D12_HEAP_PROPERTIES {
                Type: if upload {
                    D3D12_HEAP_TYPE_UPLOAD
                } else {
                    D3D12_HEAP_TYPE_READBACK
                },
                ..Default::default()
            };
            let state = if upload {
                D3D12_RESOURCE_STATE_GENERIC_READ
            } else {
                D3D12_RESOURCE_STATE_COPY_DEST
            };
            let desc = Self::buf_desc(bytes);
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &hp,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        }

        fn roundtrip_buffer(&mut self, dst: &ID3D12Resource, bytes: usize, seed: u8) {
            let up = self.create_staging(bytes as u64, true);
            let rb = self.create_staging(bytes as u64, false);
            unsafe {
                let mut p = core::ptr::null_mut();
                up.Map(0, None, Some(&mut p)).unwrap();
                let sl = core::slice::from_raw_parts_mut(p as *mut u8, bytes);
                for (i, b) in sl.iter_mut().enumerate() {
                    *b = seed.wrapping_add((i as u8).wrapping_mul(31));
                }
                up.Unmap(0, None);

                self.alloc.Reset().unwrap();
                self.list.Reset(&self.alloc, None).unwrap();
                self.list.CopyBufferRegion(dst, 0, &up, 0, bytes as u64);
                let mut b1 = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: core::mem::ManuallyDrop::new(
                            D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: core::mem::ManuallyDrop::new(Some(dst.clone())),
                                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                                StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                            },
                        ),
                    },
                };
                self.list.ResourceBarrier(core::slice::from_ref(&b1));
                core::mem::ManuallyDrop::drop(&mut (*b1.Anonymous.Transition).pResource);
                core::mem::ManuallyDrop::drop(&mut b1.Anonymous.Transition);
                self.list.CopyBufferRegion(&rb, 0, dst, 0, bytes as u64);
                self.list.Close().unwrap();
                let lists: [Option<ID3D12CommandList>; 1] = [Some(self.list.cast().unwrap())];
                self.queue.ExecuteCommandLists(&lists);
                self.wait_gpu();

                let mut rp = core::ptr::null_mut();
                rb.Map(0, None, Some(&mut rp)).unwrap();
                let got = core::slice::from_raw_parts(rp as *const u8, bytes);
                for (i, &b) in got.iter().enumerate() {
                    let exp = seed.wrapping_add((i as u8).wrapping_mul(31));
                    assert_eq!(b, exp, "buffer mismatch at byte {i}");
                }
                rb.Unmap(0, None);
            }
        }

        fn roundtrip_tex2d(&mut self, dst: &ID3D12Resource, w: u32, h: u32, seed: u8) {
            let row_pitch = ((w * 4) + 255) & !255;
            let total = (row_pitch * h) as usize;
            let up = self.create_staging(total as u64, true);
            let rb = self.create_staging(total as u64, false);
            unsafe {
                let mut p = core::ptr::null_mut();
                up.Map(0, None, Some(&mut p)).unwrap();
                let sl = core::slice::from_raw_parts_mut(p as *mut u8, total);
                for (i, b) in sl.iter_mut().enumerate() {
                    *b = seed ^ ((i.wrapping_mul(17) & 0xFF) as u8);
                }
                up.Unmap(0, None);

                let fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: w,
                        Height: h,
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                };
                let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(up.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: fp,
                    },
                };
                let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(dst.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let mut rb_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: fp,
                    },
                };

                self.alloc.Reset().unwrap();
                self.list.Reset(&self.alloc, None).unwrap();
                self.list
                    .CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let mut b1 = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: core::mem::ManuallyDrop::new(
                            D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: core::mem::ManuallyDrop::new(Some(dst.clone())),
                                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                                StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                            },
                        ),
                    },
                };
                self.list.ResourceBarrier(core::slice::from_ref(&b1));
                core::mem::ManuallyDrop::drop(&mut (*b1.Anonymous.Transition).pResource);
                core::mem::ManuallyDrop::drop(&mut b1.Anonymous.Transition);
                self.list
                    .CopyTextureRegion(&rb_loc, 0, 0, 0, &dst_loc, None);
                core::mem::ManuallyDrop::drop(&mut src_loc.pResource);
                core::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
                core::mem::ManuallyDrop::drop(&mut rb_loc.pResource);
                self.list.Close().unwrap();
                let lists: [Option<ID3D12CommandList>; 1] = [Some(self.list.cast().unwrap())];
                self.queue.ExecuteCommandLists(&lists);
                self.wait_gpu();

                let mut rp = core::ptr::null_mut();
                rb.Map(0, None, Some(&mut rp)).unwrap();
                let got = core::slice::from_raw_parts(rp as *const u8, total);
                for y in 0..h as usize {
                    for x in 0..(w as usize * 4) {
                        let idx = y * row_pitch as usize + x;
                        let exp = seed ^ ((idx.wrapping_mul(17) & 0xFF) as u8);
                        assert_eq!(got[idx], exp, "tex2d mismatch at ({x},{y})");
                    }
                }
                rb.Unmap(0, None);
            }
        }

        fn alloc_recycled(
            &self,
            cache: &StreamingHeapCache,
            desc: &D3D12_RESOURCE_DESC,
            state: D3D12_RESOURCE_STATES,
        ) -> Option<(ID3D12Resource, *mut c_void, u64, u64, bool)> {
            let hp = Self::default_hp();
            let rec = unsafe {
                cache.try_create(
                    self.device.as_raw(),
                    &hp,
                    0,
                    desc,
                    state.0,
                    core::ptr::null(),
                    core::ptr::null_mut(),
                    &ID3D12Resource::IID,
                    self.create_placed_raw,
                )
            }?;
            let res = unsafe { ID3D12Resource::from_raw(rec.resource) };
            Some((res, rec.heap, rec.allocation_bytes, rec.heap_bytes, rec.hit))
        }
    }

    #[test]
    fn warp_debug_layer_reuse_data_integrity_and_get_heap_properties() {
        let mut env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig::default());

        let bdesc = WarpEnv::buf_desc(1024 * 1024);
        let (buf1, heap1, ab1, hb1, hit1) = env
            .alloc_recycled(&cache, &bdesc, D3D12_RESOURCE_STATE_COPY_DEST)
            .expect("1 MB buffer eligible");
        assert!(!hit1);
        assert_eq!(ab1, 1024 * 1024);
        assert_eq!(hb1, 1024 * 1024);

        let mut got_hp = D3D12_HEAP_PROPERTIES::default();
        let mut got_hf = D3D12_HEAP_FLAG_NONE;
        let hp_res = unsafe { buf1.GetHeapProperties(Some(&mut got_hp), Some(&mut got_hf)) };
        assert!(hp_res.is_ok());
        assert_eq!(got_hp.Type, D3D12_HEAP_TYPE_DEFAULT);
        env.roundtrip_buffer(&buf1, 1024 * 1024, 0xA5);

        drop(buf1);
        let s_q = cache.stats();
        assert_eq!(s_q.active_heaps, 0);
        assert_eq!(s_q.quarantined_heaps, 1);
        assert_eq!(s_q.idle_heaps, 0);

        for _ in 0..3 {
            cache.advance_frame();
        }
        let s_idle = cache.stats();
        assert_eq!(s_idle.quarantined_heaps, 0);
        assert_eq!(s_idle.idle_heaps, 1);
        assert_eq!(s_idle.idle_bytes, 1024 * 1024);

        let tdesc = WarpEnv::tex2d_desc(512, 512, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        let (tex1, heap2, ab2, hb2, hit2) = env
            .alloc_recycled(&cache, &tdesc, D3D12_RESOURCE_STATE_COPY_DEST)
            .expect("512x512 RGBA8 tex eligible");
        if cache.stats().tier2 {
            assert!(hit2, "on Tier 2, 1 MB Texture2D must reuse the retired 1 MB buffer heap");
            assert_eq!(heap1, heap2);
            assert_eq!(ab2, 1024 * 1024);
            assert_eq!(hb2, 1024 * 1024);
        }
        env.roundtrip_tex2d(&tex1, 512, 512, 0x3C);
        drop(tex1);

        for _ in 0..3 {
            cache.advance_frame();
        }
        let (tex2, heap3, _, _, hit3) = env
            .alloc_recycled(&cache, &tdesc, D3D12_RESOURCE_STATE_COPY_DEST)
            .unwrap();
        assert!(hit3);
        assert_eq!(heap3, heap2);
        env.roundtrip_tex2d(&tex2, 512, 512, 0xF1);
        drop(tex2);

        cache.drain_and_release_all();
        let fin = cache.stats();
        assert_eq!(fin.active_heaps, 0);
        assert_eq!(fin.quarantined_heaps, 0);
        assert_eq!(fin.idle_heaps, 0);
        assert_eq!(fin.idle_bytes, 0);
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_quarantine_blocks_premature_reuse() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 3,
            ..Default::default()
        });
        let desc = WarpEnv::buf_desc(512 * 1024);
        let (r0, h0, _, _, hit0) = env
            .alloc_recycled(&cache, &desc, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        assert!(!hit0);
        drop(r0);

        for f in 0..3 {
            let (r, h, _, _, hit) = env
                .alloc_recycled(&cache, &desc, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            assert!(!hit, "must not reuse at frame {f}");
            assert_ne!(h, h0);
            drop(r);
            cache.advance_frame();
        }
        let (r3, h3, _, _, hit3) = env
            .alloc_recycled(&cache, &desc, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        assert!(hit3);
        assert_eq!(h3, h0);
        drop(r3);
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_best_fit_slack_and_separate_allocation_vs_heap_bytes() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 0,
            ..Default::default()
        });
        let (a, ha, _, _, _) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(4 * 1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        let (b, _hb, _, _, _) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(16 * 1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(a);
        drop(b);

        let (small, _, ab_s, hb_s, hit_s) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(512 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        assert!(!hit_s);
        assert_eq!(ab_s, 512 * 1024);
        assert_eq!(hb_s, 512 * 1024);
        drop(small);

        let (med, hm, ab_m, hb_m, hit_m) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(3840 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        assert!(hit_m);
        assert_eq!(hm, ha);
        assert_eq!(ab_m, 3840 * 1024, "observers must receive exact allocation_bytes (3.75 MiB)");
        assert_eq!(hb_m, 4 * 1024 * 1024, "heap_bytes must reflect owning 4 MiB heap");
        drop(med);

        let bc7 = WarpEnv::tex2d_desc(2048, 2048, 11, DXGI_FORMAT_BC7_UNORM);
        let (t1, ht1, abt1, hbt1, hit_t1) = env
            .alloc_recycled(&cache, &bc7, D3D12_RESOURCE_STATE_COPY_DEST)
            .unwrap();
        assert!(!hit_t1);
        drop(t1);
        let (t2, ht2, abt2, hbt2, hit_t2) = env
            .alloc_recycled(&cache, &bc7, D3D12_RESOURCE_STATE_COPY_DEST)
            .unwrap();
        assert!(hit_t2);
        assert_eq!(ht1, ht2);
        assert_eq!(abt1, abt2);
        assert_eq!(hbt1, hbt2);
        drop(t2);

        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    /// Regression test for quarantine cap, wall-clock TTL, and pressure bypass.
    #[test]
    fn warp_quarantine_respects_cap_ttl_and_vram_pressure() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            max_idle_bytes: 128 * 1024 * 1024,
            ttl_seconds: 6.0,
            ..Default::default()
        });

        // 1. Create 5 x 32 MiB (= 160 MiB > 128 MiB cap) and destroy all 5 on frame 0
        let desc32 = WarpEnv::buf_desc(32 * 1024 * 1024);
        let mut live = Vec::new();
        for _ in 0..5 {
            let (r, _, _, _, _) = env
                .alloc_recycled(&cache, &desc32, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            live.push(r);
        }
        live.clear();

        // Wait briefly for automatic over-cap drain or verify via stats() (which also enforces cap!).
        let s_cap = cache.stats();
        assert_eq!(s_cap.active_bytes, 0);
        assert_eq!(s_cap.pending_retired_bytes, 0);
        assert_eq!(s_cap.idle_bytes, 0);
        assert!(
            s_cap.quarantined_bytes <= 128 * 1024 * 1024,
            "quarantined_bytes {} exceeded 128 MiB cap!",
            s_cap.quarantined_bytes
        );
        assert_eq!(s_cap.evicted_cap, 1);
        assert_eq!(s_cap.peak_retained_bytes, 128 * 1024 * 1024);

        // 2. Under VRAM pressure trim(true), ALL remaining quarantined heaps (128 MiB) MUST be freed!
        cache.trim(true);
        let s_press = cache.stats();
        assert_eq!(s_press.active_bytes, 0);
        assert_eq!(s_press.idle_bytes, 0);
        assert_eq!(s_press.quarantined_bytes, 0);
        assert_eq!(s_press.evicted_pressure, 4);
        assert!(s_press.pressure_bypass);

        // While pressure_bypass is active, try_create must NOT accumulate new cached heaps
        assert!(
            env.alloc_recycled(&cache, &WarpEnv::buf_desc(1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
                .is_none(),
            "try_create must bypass while pressure_bypass is active"
        );

        // 3. Clearing pressure via trim(false) restores caching; stalled frames still expire quarantine via TTL!
        cache.trim(false);
        assert!(!cache.stats().pressure_bypass);
        let (r_ttl, _, _, _, _) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(2 * 1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(r_ttl);
        assert_eq!(cache.stats().quarantined_heaps, 1);
        let future_qpc = qpc_now() + 10 * qpc_freq();
        cache.trim_at(future_qpc, false);
        let s_ttl = cache.stats();
        assert_eq!(s_ttl.quarantined_heaps, 0);
        assert_eq!(s_ttl.quarantined_bytes, 0);
        assert_eq!(s_ttl.evicted_ttl, 1);

        env.assert_no_debug_messages();
    }

    /// Regression test for automatic wall-clock TTL & over-cap pending drain WITHOUT any `Present`
    /// or manual `trim()` calls, plus guaranteeing `try_create` NEVER reuses an expired-TTL heap.
    #[test]
    fn warp_real_wallclock_ttl_and_overcap_auto_drain_without_present() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            max_idle_bytes: 128 * 1024 * 1024,
            ttl_seconds: 0.25,
            quarantine_frames: 3,
            ..Default::default()
        });

        // Drop 5 x 32 MiB (= 160 MiB > 128 MiB) with ZERO advance_frame() and ZERO trim() calls!
        let desc32 = WarpEnv::buf_desc(32 * 1024 * 1024);
        let mut live = Vec::new();
        for _ in 0..5 {
            let (r, _, _, _, _) = env
                .alloc_recycled(&cache, &desc32, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            live.push(r);
        }
        live.clear();

        // Phase 1: within 100 ms (before 250 ms TTL), over-cap pending MUST auto-drain to <= 128 MiB!
        for _ in 0..20 {
            if cache.peek_pending_retired().0 == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            cache.peek_pending_retired().0,
            0,
            "over-cap pending tokens must auto-drain without Present"
        );

        // Phase 2: wait real wall-clock past 250 ms TTL with ZERO Present / trim() calls!
        std::thread::sleep(std::time::Duration::from_millis(450));
        let (pend_n, pend_b) = cache.peek_pending_retired();
        assert_eq!((pend_n, pend_b), (0, 0));
        let st = cache.stats();
        assert_eq!(st.quarantined_bytes, 0, "wall-clock timer must evict quarantine without Present");
        assert_eq!(st.idle_bytes, 0);
        assert!(st.evicted_cap >= 1);
        assert!(st.evicted_ttl >= 4);
        assert!(st.peak_retained_bytes <= 128 * 1024 * 1024);

        // Phase 3: verify try_create NEVER reuses an expired-TTL heap even with quarantine_frames=0!
        let cache2 = StreamingHeapCache::new(CacheConfig {
            max_idle_bytes: 128 * 1024 * 1024,
            ttl_seconds: 0.08,
            quarantine_frames: 0,
            ..Default::default()
        });
        let d1 = WarpEnv::buf_desc(1024 * 1024);
        let (r1, h1, _, _, _) = env
            .alloc_recycled(&cache2, &d1, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(r1);
        std::thread::sleep(std::time::Duration::from_millis(120));
        let (r2, h2, _, _, hit2) = env
            .alloc_recycled(&cache2, &d1, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        assert!(!hit2, "try_create must NEVER reuse a TTL-expired heap");
        assert_ne!(h1, h2);
        assert!(cache2.stats().evicted_ttl >= 1);
        drop(r2);

        cache2.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    /// Regression test: after live mode switch `2 -> 1`, surviving resources destroyed later must
    /// NEVER refill `idle` or `quarantine` even after 30+ frames.
    #[test]
    fn warp_disabled_mode_never_refills_idle_after_30_frames() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 3,
            ..Default::default()
        });
        let d4 = WarpEnv::buf_desc(4 * 1024 * 1024);
        let (r1, _, _, _, _) = env
            .alloc_recycled(&cache, &d4, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        let (r2, _, _, _, _) = env
            .alloc_recycled(&cache, &d4, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();

        // Simulate switching 2 -> 1: trim(true) drains and sets pressure_bypass = true
        drop(r1);
        cache.trim(true);

        // Now surviving r2 drops while mode is disabled, followed by 30 frames & disabled-mode trim(!enabled)
        drop(r2);
        for _ in 0..30 {
            cache.advance_frame();
        }
        let cache_enabled = false;
        cache.trim(!cache_enabled);

        let st = cache.stats();
        assert_eq!(st.active_heaps, 0);
        assert_eq!(st.idle_heaps, 0, "disabled cache must never refill idle pool");
        assert_eq!(st.idle_bytes, 0);
        assert_eq!(st.quarantined_heaps, 0);
        assert_eq!(st.pending_retired_heaps, 0);
        assert_eq!(st.evicted_pressure, 2);
        env.assert_no_debug_messages();
    }

    /// Regression test: dropping `StreamingHeapCache` before the last live resource must NOT leak
    /// `RetiredPool`, `HeapToken`, or `ID3D12Heap`.
    #[test]
    fn warp_early_cache_drop_releases_pool_token_and_heap_without_leak() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig::default());
        let weak_pool = cache.retired_weak();

        let (res, heap_raw, _, _, _) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        let heap_probe: ID3D12Heap =
            unsafe { ID3D12Heap::from_raw_borrowed(&heap_raw).unwrap().clone() };

        drop(cache);
        assert!(
            weak_pool.upgrade().is_some(),
            "RetiredPool stays alive while live resource still exists"
        );

        drop(res);
        assert!(
            weak_pool.upgrade().is_none(),
            "RetiredPool leaked after surviving resource dropped!"
        );

        for _ in 0..50 {
            drain_orphan_heaps();
            let refs = unsafe {
                let r = (Interface::vtable(&heap_probe).base__.base__.base__.base__.AddRef)(
                    heap_probe.as_raw(),
                );
                (Interface::vtable(&heap_probe).base__.base__.base__.base__.Release)(
                    heap_probe.as_raw(),
                );
                r - 1
            };
            if refs == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let final_refs = unsafe {
            let r = (Interface::vtable(&heap_probe).base__.base__.base__.base__.AddRef)(
                heap_probe.as_raw(),
            );
            (Interface::vtable(&heap_probe).base__.base__.base__.base__.Release)(
                heap_probe.as_raw(),
            );
            r - 1
        };
        assert_eq!(
            final_refs, 1,
            "ID3D12Heap leaked after early cache drop! expected refcount=1 (probe only), got {final_refs}"
        );
        drop(heap_probe);
        env.assert_no_debug_messages();
    }

    /// Regression test: artificial OOM in `CreatePlacedResource` must trim idle/quarantined heaps
    /// and retry once.
    #[test]
    fn warp_create_placed_oom_trims_and_retries() {
        static REAL_PLACED: core::sync::atomic::AtomicUsize =
            core::sync::atomic::AtomicUsize::new(0);
        static ATTEMPTS: AtomicU32 = AtomicU32::new(0);

        unsafe extern "system" fn oom_once_placed(
            this: *mut c_void,
            heap: *mut c_void,
            offset: u64,
            desc: *const D3D12_RESOURCE_DESC,
            initial_state: i32,
            clear_value: *const c_void,
            riid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let n = ATTEMPTS.fetch_add(1, SeqCst);
            if n == 0 {
                return E_OUTOFMEMORY;
            }
            unsafe {
                let real: CreatePlacedRawFn = core::mem::transmute(REAL_PLACED.load(Acquire));
                real(this, heap, offset, desc, initial_state, clear_value, riid, out)
            }
        }

        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 0,
            ..Default::default()
        });

        let (seed, _, _, _, _) = env
            .alloc_recycled(&cache, &WarpEnv::buf_desc(2 * 1024 * 1024), D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(seed);
        assert_eq!(cache.stats().idle_heaps, 1);

        REAL_PLACED.store(env.create_placed_raw as usize, Release);
        ATTEMPTS.store(0, SeqCst);

        let hp = WarpEnv::default_hp();
        let desc1 = WarpEnv::buf_desc(1024 * 1024);
        let rec = unsafe {
            cache.try_create(
                env.device.as_raw(),
                &hp,
                0,
                &desc1,
                D3D12_RESOURCE_STATE_COMMON.0,
                core::ptr::null(),
                core::ptr::null_mut(),
                &ID3D12Resource::IID,
                oom_once_placed,
            )
        }
        .expect("CreatePlacedResource retry after trim must succeed");
        assert_eq!(ATTEMPTS.load(SeqCst), 2, "must perform trim + retry");
        let mid = cache.stats();
        assert_eq!(mid.idle_heaps, 0, "idle 2 MiB heap must have been trimmed on OOM");
        assert!(mid.evicted_pressure >= 1);
        assert_eq!(mid.fallbacks, 0);

        unsafe { drop(ID3D12Resource::from_raw(rec.resource)) };
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    /// Regression test for residency translation + conservative taint discard with strict HRESULT
    /// checks and `EnqueueMakeResident` fence completion wait.
    #[test]
    fn warp_residency_translation_and_tainted_heap_not_recycled() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 0,
            ..Default::default()
        });

        let desc = WarpEnv::buf_desc(1024 * 1024);
        let (placed_res, expected_heap, _, _, _) = env
            .alloc_recycled(&cache, &desc, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();

        let mut committed_opt: Option<ID3D12Resource> = None;
        unsafe {
            env.device
                .CreateCommittedResource(
                    &WarpEnv::default_hp(),
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut committed_opt,
                )
                .unwrap();
        }
        let committed_res = committed_opt.unwrap();
        assert!(unsafe { translate_pageable_and_taint(committed_res.as_raw()) }.is_none());

        let translated = unsafe { translate_pageable_and_taint(placed_res.as_raw()) }
            .expect("placed resource must translate to owning heap");
        assert_eq!(translated, expected_heap);

        unsafe {
            let p_comm: ID3D12Pageable = committed_res.cast().unwrap();
            let p_heap: ID3D12Pageable = ID3D12Heap::from_raw_borrowed(&translated)
                .unwrap()
                .cast()
                .unwrap();
            let batch = [Some(p_comm.clone()), Some(p_heap.clone())];
            env.device.Evict(&batch).expect("mixed Evict S_OK");
            env.device
                .MakeResident(&batch)
                .expect("mixed MakeResident S_OK");

            let dev1 = env
                .device
                .cast::<ID3D12Device1>()
                .expect("WARP implements ID3D12Device1");
            let prios = [
                D3D12_RESIDENCY_PRIORITY_NORMAL,
                D3D12_RESIDENCY_PRIORITY_NORMAL,
            ];
            dev1.SetResidencyPriority(batch.len() as u32, batch.as_ptr(), prios.as_ptr())
                .expect("SetResidencyPriority S_OK");

            let dev3 = env
                .device
                .cast::<ID3D12Device3>()
                .expect("WARP implements ID3D12Device3");
            let fence: ID3D12Fence = env.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            dev3.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &batch, &fence, 1)
                .expect("EnqueueMakeResident S_OK");
            if fence.GetCompletedValue() < 1 {
                let ev = CreateEventW(None, false, false, None).unwrap();
                fence.SetEventOnCompletion(1, ev).unwrap();
                WaitForSingleObject(ev, INFINITE);
                let _ = windows::Win32::Foundation::CloseHandle(ev);
            }
            assert!(fence.GetCompletedValue() >= 1);
            // Balance the extra residency ref added by EnqueueMakeResident
            env.device.Evict(&batch).expect("balanced Evict S_OK");
        }

        drop(placed_res);
        // Wait briefly for immediate tainted drain or call stats()
        let st = cache.stats();
        assert_eq!(st.active_heaps, 0);
        assert_eq!(st.idle_heaps, 0, "residency-tainted heap must NOT enter idle pool");
        assert_eq!(st.quarantined_heaps, 0, "residency-tainted heap must NOT enter quarantine");
        assert_eq!(st.evicted_residency_tainted, 1);

        drop(committed_res);
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_long_session_zero_fragmentation_and_ttl_pressure_eviction() {
        let env = WarpEnv::new(true);
        let cap_mb = 32u64;
        let cache = StreamingHeapCache::new(CacheConfig {
            max_idle_bytes: cap_mb * 1024 * 1024,
            ttl_seconds: 5.0,
            quarantine_frames: 3,
            ..Default::default()
        });

        let shapes = [
            WarpEnv::tex2d_desc(512, 512, 10, DXGI_FORMAT_BC7_UNORM),
            WarpEnv::tex2d_desc(1024, 1024, 11, DXGI_FORMAT_BC7_UNORM),
            WarpEnv::tex2d_desc(2048, 2048, 12, DXGI_FORMAT_BC7_UNORM),
            WarpEnv::buf_desc(512 * 1024),
            WarpEnv::buf_desc(1024 * 1024),
            WarpEnv::buf_desc(2 * 1024 * 1024),
        ];

        let mut permanent: Vec<ID3D12Resource> = Vec::new();
        for i in 0..12 {
            let (r, _, _, _, _) = env
                .alloc_recycled(
                    &cache,
                    &shapes[i % shapes.len()],
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )
                .unwrap();
            permanent.push(r);
        }
        let mut district: Vec<ID3D12Resource> = Vec::new();
        for wave in 0..40usize {
            district.clear();
            for _ in 0..4 {
                cache.advance_frame();
            }
            cache.trim(false);
            let s = cache.stats();
            assert!(
                s.idle_bytes + s.quarantined_bytes <= cap_mb * 1024 * 1024,
                "wave {wave}: retained {} exceeded cap {}",
                s.idle_bytes + s.quarantined_bytes,
                cap_mb * 1024 * 1024
            );
            for j in 0..20 {
                let d = &shapes[(wave * 7 + j) % shapes.len()];
                let (r, _, _, _, _) = env
                    .alloc_recycled(&cache, d, D3D12_RESOURCE_STATE_COPY_DEST)
                    .unwrap();
                district.push(r);
            }
        }
        let mid = cache.stats();
        let hit_rate = 100.0 * mid.hits as f64 / (mid.hits + mid.misses).max(1) as f64;
        assert!(hit_rate > 85.0, "expected >85% hit rate across districts, got {hit_rate:.1}%");

        district.clear();
        for _ in 0..4 {
            cache.advance_frame();
        }
        let future_qpc = qpc_now() + 10 * qpc_freq();
        cache.trim_at(future_qpc, false);
        let after_ttl = cache.stats();
        assert_eq!(after_ttl.idle_bytes, 0);
        assert_eq!(after_ttl.quarantined_bytes, 0);
        assert_eq!(after_ttl.active_heaps, 12);
        assert!(after_ttl.evicted_ttl > 0);

        permanent.clear();
        for _ in 0..4 {
            cache.advance_frame();
        }
        assert_eq!(cache.stats().idle_heaps, 12);
        cache.trim(true);
        let after_press = cache.stats();
        assert_eq!(after_press.idle_bytes, 0);
        assert_eq!(after_press.quarantined_bytes, 0);
        assert_eq!(after_press.evicted_pressure, 12);
        assert_eq!(after_press.active_heaps, 0);
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_eligibility_filter_rejects_all_unsafe_resources() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig::default());
        let hp_def = WarpEnv::default_hp();
        let hp_up = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let hp_rb = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };

        let good_buf = WarpEnv::buf_desc(1024 * 1024);
        let too_small = WarpEnv::buf_desc(64 * 1024);
        let too_large = WarpEnv::buf_desc(64 * 1024 * 1024);
        let mut rt = WarpEnv::tex2d_desc(1024, 1024, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        rt.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let mut ds = WarpEnv::tex2d_desc(1024, 1024, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        ds.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        let mut uav = WarpEnv::buf_desc(1024 * 1024);
        uav.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let mut msaa = WarpEnv::tex2d_desc(512, 512, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        msaa.SampleDesc.Count = 4;

        let try_one = |hp: &D3D12_HEAP_PROPERTIES,
                       hf: i32,
                       d: &D3D12_RESOURCE_DESC,
                       st: i32,
                       cv: *const c_void,
                       prot: *mut c_void| {
            unsafe {
                cache.try_create(
                    env.device.as_raw(),
                    hp,
                    hf,
                    d,
                    st,
                    cv,
                    prot,
                    &ID3D12Resource::IID,
                    env.create_placed_raw,
                )
            }
            .is_some()
        };

        assert!(!try_one(&hp_up, 0, &good_buf, D3D12_RESOURCE_STATE_GENERIC_READ.0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_rb, 0, &good_buf, D3D12_RESOURCE_STATE_COPY_DEST.0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, D3D12_HEAP_FLAG_SHARED.0, &good_buf, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &rt, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &ds, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &uav, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &msaa, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &good_buf, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &good_buf, 0, 1usize as *const c_void, core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &good_buf, 0, core::ptr::null(), 1usize as *mut c_void));
        assert!(!try_one(&hp_def, 0, &too_small, 0, core::ptr::null(), core::ptr::null_mut()));
        assert!(!try_one(&hp_def, 0, &too_large, 0, core::ptr::null(), core::ptr::null_mut()));
        assert_eq!(cache.stats().active_heaps, 0);
        assert_eq!(cache.stats().misses, 0);
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_multithreaded_stress_and_timing_comparison() {
        let env = WarpEnv::new(false);
        let cache = Arc::new(StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 0,
            max_idle_bytes: 128 * 1024 * 1024,
            ..Default::default()
        }));

        let dev_ptr = env.device.as_raw() as usize;
        let placed_fn = env.create_placed_raw;
        let mut handles = Vec::new();
        for tid in 0..4usize {
            let c = Arc::clone(&cache);
            handles.push(std::thread::spawn(move || {
                let sizes = [512 * 1024u64, 1024 * 1024, 2 * 1024 * 1024, 4 * 1024 * 1024];
                let hp = WarpEnv::default_hp();
                for i in 0..60usize {
                    let desc = WarpEnv::buf_desc(sizes[(tid + i) % sizes.len()]);
                    let rec = unsafe {
                        c.try_create(
                            dev_ptr as *mut c_void,
                            &hp,
                            0,
                            &desc,
                            D3D12_RESOURCE_STATE_COMMON.0,
                            core::ptr::null(),
                            core::ptr::null_mut(),
                            &ID3D12Resource::IID,
                            placed_fn,
                        )
                    }
                    .expect("concurrent alloc");
                    unsafe { drop(ID3D12Resource::from_raw(rec.resource)) };
                    if i % 15 == 0 {
                        c.trim(false);
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let mt = cache.stats();
        assert_eq!(mt.fallbacks, 0);
        assert_eq!(mt.active_heaps, 0);
        assert!(mt.hits > 180);
        cache.drain_and_release_all();

        let desc4 = WarpEnv::buf_desc(4 * 1024 * 1024);
        let hp = WarpEnv::default_hp();
        let t0 = Instant::now();
        for _ in 0..100 {
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                env.device
                    .CreateCommittedResource(
                        &hp,
                        D3D12_HEAP_FLAG_NONE,
                        &desc4,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            drop(out);
        }
        let committed_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let prime = env
            .alloc_recycled(&cache, &desc4, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(prime);
        let t1 = Instant::now();
        for _ in 0..100 {
            let (r, _, _, _, hit) = env
                .alloc_recycled(&cache, &desc4, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            assert!(hit);
            drop(r);
        }
        let recycled_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[WARP] 100 x 4MB (warm 100% hit): CreateCommittedResource={:.2} ms vs Recycled Placed={:.2} ms -> {:.1}x faster",
            committed_ms,
            recycled_ms,
            committed_ms / recycled_ms.max(0.001)
        );
        cache.drain_and_release_all();
    }

    #[test]
    fn warp_vtable_hook_end_to_end_transparent_interception() {
        use core::sync::atomic::AtomicUsize;
        use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};

        type CreateCommittedRaw = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_HEAP_PROPERTIES,
            i32,
            *const D3D12_RESOURCE_DESC,
            i32,
            *const c_void,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT;

        static ORIG_COMMITTED: AtomicUsize = AtomicUsize::new(0);
        static ORIG_PLACED: AtomicUsize = AtomicUsize::new(0);
        static TEST_CACHE: AtomicPtr<StreamingHeapCache> = AtomicPtr::new(core::ptr::null_mut());

        unsafe extern "system" fn hook_committed(
            this: *mut c_void,
            hp: *const D3D12_HEAP_PROPERTIES,
            hf: i32,
            desc: *const D3D12_RESOURCE_DESC,
            state: i32,
            clear: *const c_void,
            riid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let cache = TEST_CACHE.load(Acquire);
            unsafe {
                if !cache.is_null() && !out.is_null() {
                    let placed: CreatePlacedRawFn = core::mem::transmute(ORIG_PLACED.load(Acquire));
                    if let Some(rec) = (&*cache).try_create(
                        this,
                        hp,
                        hf,
                        desc,
                        state,
                        clear,
                        core::ptr::null_mut(),
                        riid,
                        placed,
                    ) {
                        *out = rec.resource;
                        return S_OK;
                    }
                }
                let orig: CreateCommittedRaw = core::mem::transmute(ORIG_COMMITTED.load(Acquire));
                orig(this, hp, hf, desc, state, clear, riid, out)
            }
        }

        let mut env = WarpEnv::new(true);
        let cache = Box::new(StreamingHeapCache::new(CacheConfig {
            quarantine_frames: 2,
            ..Default::default()
        }));
        let vt = unsafe { *(env.device.as_raw() as *mut *mut *const c_void) };
        let slot27 = unsafe { vt.add(27) };
        let orig27 = unsafe { *slot27 };
        let orig29 = unsafe { *vt.add(29) };
        ORIG_COMMITTED.store(orig27 as usize, Release);
        ORIG_PLACED.store(orig29 as usize, Release);
        TEST_CACHE.store(&*cache as *const StreamingHeapCache as *mut StreamingHeapCache, Release);

        unsafe {
            let mut old = 0u32;
            assert_ne!(VirtualProtect(slot27.cast(), 8, PAGE_READWRITE, &mut old), 0);
            *slot27 = hook_committed as *const c_void;
            let mut junk = 0u32;
            VirtualProtect(slot27.cast(), 8, old, &mut junk);
        }

        let hp = WarpEnv::default_hp();
        let bdesc = WarpEnv::buf_desc(2 * 1024 * 1024);
        let mut r1: Option<ID3D12Resource> = None;
        unsafe {
            env.device
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &bdesc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut r1,
                )
                .unwrap();
        }
        let r1 = r1.unwrap();
        env.roundtrip_buffer(&r1, 2 * 1024 * 1024, 0x5A);
        drop(r1);
        cache.advance_frame();
        cache.advance_frame();

        let mut r2: Option<ID3D12Resource> = None;
        unsafe {
            env.device
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &bdesc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut r2,
                )
                .unwrap();
        }
        let r2 = r2.unwrap();
        env.roundtrip_buffer(&r2, 2 * 1024 * 1024, 0xC3);
        drop(r2);

        let mut rt_desc = WarpEnv::tex2d_desc(512, 512, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        rt_desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let mut rt: Option<ID3D12Resource> = None;
        unsafe {
            env.device
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &rt_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut rt,
                )
                .unwrap();
        }
        drop(rt);

        unsafe {
            let mut old = 0u32;
            assert_ne!(VirtualProtect(slot27.cast(), 8, PAGE_READWRITE, &mut old), 0);
            *slot27 = orig27;
            let mut junk = 0u32;
            VirtualProtect(slot27.cast(), 8, old, &mut junk);
        }
        TEST_CACHE.store(core::ptr::null_mut(), Release);

        let st = cache.stats();
        assert_eq!(st.misses, 1);
        assert_eq!(st.hits, 1);
        assert_eq!(st.fallbacks, 0);
        assert_eq!(st.active_heaps, 0);
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_async_reaper_and_adaptive_vram_cap() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            max_idle_bytes: 256 * 1024 * 1024,
            quarantine_frames: 0,
            ttl_seconds: 10.0,
            ..Default::default()
        });
        assert_eq!(cache.effective_max_idle_bytes(), 256 * 1024 * 1024);

        // Ample headroom (8 GB / 16 GB): stays at 256 MB ceiling
        assert!(!cache.update_vram_budget(8u64 << 30, 16u64 << 30));
        assert_eq!(cache.effective_max_idle_bytes(), 256 * 1024 * 1024);

        // Moderate headroom (80% of 10 GB): tightens to 128 MB
        assert!(!cache.update_vram_budget(8u64 << 30, 10u64 << 30));
        assert_eq!(cache.effective_max_idle_bytes(), 128 * 1024 * 1024);

        // Tight headroom (88% of 10 GB): tightens to 64 MB
        assert!(!cache.update_vram_budget(8800u64 << 20, 10000u64 << 20));
        assert_eq!(cache.effective_max_idle_bytes(), 64 * 1024 * 1024);

        // Allocate 3 x 32 MB (= 96 MB > 64 MB tight cap) and release -> async reaper frees 1 heap
        let d32 = WarpEnv::buf_desc(32 * 1024 * 1024);
        let mut live = Vec::new();
        for _ in 0..3 {
            let (r, _, _, _, _) = env
                .alloc_recycled(&cache, &d32, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            live.push(r);
        }
        live.clear();
        cache.trim(false);
        let s = cache.stats();
        assert!(s.idle_bytes <= 64 * 1024 * 1024);
        assert_eq!(s.evicted_cap, 1);

        // Pressure (>= 92% budget): returns true and sets cap to 0
        assert!(cache.update_vram_budget(9300u64 << 20, 10000u64 << 20));
        assert_eq!(cache.effective_max_idle_bytes(), 0);
        cache.trim(true);
        let sp = cache.stats();
        assert_eq!(sp.idle_bytes, 0);
        assert!(sp.pressure_bypass);

        // Deterministic sync flush on drain_and_release_all releases all async-reaper queues cleanly
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_cost_aware_cap_eviction_preserves_small_heaps() {
        let env = WarpEnv::new(true);
        let cache = StreamingHeapCache::new(CacheConfig {
            min_bytes: 128 * 1024,
            max_idle_bytes: 5 * 1024 * 1024,
            quarantine_frames: 0,
            ttl_seconds: 10.0,
            ..Default::default()
        });
        // Create 4 small 128 KB heaps first (oldest), then two 4 MB heaps (exceeds 5 MB cap -> must evict a 4 MB heap, keeping the 128 KB heaps!)
        let d_small = WarpEnv::buf_desc(128 * 1024);
        let d_big = WarpEnv::buf_desc(4 * 1024 * 1024);
        let mut smalls = Vec::new();
        for _ in 0..4 {
            let (r, _, _, _, _) = env
                .alloc_recycled(&cache, &d_small, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            smalls.push(r);
        }
        smalls.clear();
        cache.trim(false);
        assert_eq!(cache.stats().idle_heaps, 4);

        let (b1, _, _, _, _) = env
            .alloc_recycled(&cache, &d_big, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        let (b2, _, _, _, _) = env
            .alloc_recycled(&cache, &d_big, D3D12_RESOURCE_STATE_COMMON)
            .unwrap();
        drop(b1);
        drop(b2);
        cache.trim(false);
        let st = cache.stats();
        assert!(st.idle_bytes <= 5 * 1024 * 1024);
        assert_eq!(st.evicted_cap, 1, "should evict ONE 4 MB heap rather than four 128 KB heaps");
        // Verify the 4 small 128 KB heaps are ALL still warm in cache (4/4 hits!)
        let mut reacquired = Vec::new();
        for _ in 0..4 {
            let (r, _, _, _, hit) = env
                .alloc_recycled(&cache, &d_small, D3D12_RESOURCE_STATE_COMMON)
                .unwrap();
            assert!(hit, "128 KB heap must be preserved over large 4 MB heap on cap eviction");
            reacquired.push(r);
        }
        reacquired.clear();
        cache.drain_and_release_all();
        env.assert_no_debug_messages();
    }

    #[test]
    fn warp_fast_buffer_allocation_size_matches_d3d12() {
        let env = WarpEnv::new(true);
        for &sz in &[1u64, 256, 4096, 65535, 65536, 65537, 131072, 196608, 262144, 33_554_432] {
            let d = WarpEnv::buf_desc(sz);
            let fast = fast_buffer_allocation_bytes(&d).expect("valid buffer desc");
            let info = unsafe { env.device.GetResourceAllocationInfo(0, &[d]) };
            assert_eq!(fast, info.SizeInBytes, "mismatch for buffer width={sz}");
            assert_eq!(info.Alignment, ALIGN_64K, "unexpected alignment for buffer width={sz}");
        }
        let tex = WarpEnv::tex2d_desc(512, 512, 1, DXGI_FORMAT_BC7_UNORM);
        assert!(fast_buffer_allocation_bytes(&tex).is_none());
        env.assert_no_debug_messages();
    }
}
