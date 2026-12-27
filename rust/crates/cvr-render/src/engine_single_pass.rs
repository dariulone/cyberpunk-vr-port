//! ENGINE SINGLE PASS: under engine stereo the engine records a stereo chunk ONCE for both eyes.
//!
//! The 2.5 scene pass driver (sub_1433F76D0) sends every chunk of a scene pass twice: the eye switch (sub_142093FB0
//! with 1) -- the left eye's camera constants uploaded and bound into the camera slot of the binding tables
//! (sub_143487D30 -> binder sub_1438E8C80), the left half's viewport (sub_143900590) --, the record (sub_1434EEE80, or
//! sub_1434EF0C0 for a chunk split over jobs), then the same with 2 and the same record again. The two records differ
//! in the camera tables (root parameters 0 and 18 of the material root) and the viewport, nothing else, for every
//! stage whose draws pair up (single_pass.rs pairs them at the D3D level and draws each pair as one view-instanced
//! draw -- but the engine still prepared the right eye's draws: ~11 ms of render-worker CPU a frame).
//!
//! HERE THE SECOND RECORD IS NOT MADE. At the left eye's switch the right eye's switch runs first (its camera's
//! binding and its viewport captured on their way through), then the left's; the record runs once while the D3D side
//! broadcasts it (single_pass.rs): each time the engine's table materializer (sub_143921A70) binds a binding table
//! holding the left eye's camera, it is made a second time by the materializer itself with the right eye's camera in
//! that slot -- the engine's own descriptor allocator and copy, the table it would have bound for the right eye -- and
//! handed to the D3D side instead of the list; every draw then goes to both eyes: one draw of the view-instanced twin
//! (left camera tables in 36/37, right in 0/18, two viewports), or the same draw twice (left state, then the right
//! tables and the viewport moved by the eyes' distance). The right eye's switch and record are swallowed.
//!
//! ONLY FOR STAGES WHOSE PAIRS MATCH. A stage (the chunk's render stage, +16 of the record's arguments) is learned
//! first: while unknown, it is recorded twice as the engine does and the D3D pairing compares every right draw with
//! its left partner; a stage whose records drew the same number of draws with nothing but the cameras differing for
//! CyberpunkVR_EngineSinglePassLearnFrames frames is broadcast. A difference (geometry the CPU made per eye, another
//! pipeline, another count) bans the stage for a while; every CyberpunkVR_EngineSinglePassRevalidate frames one frame
//! records everything twice again and checks. Off with CyberpunkVR_EngineSinglePass 0 (live).
#![allow(unsafe_op_in_unsafe_fn)]
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// 1: stereo chunks of learned stages are recorded once for both eyes; 0: as the engine records them (live).
#[no_mangle]
pub static CyberpunkVR_EngineSinglePass: AtomicU32 = AtomicU32::new(1);
pub use crate::engine_single_pass_rules::*;

pub const EYE_SWITCH_RVA: usize = 0x33F_7E00;
pub const MATERIALIZE_RVA: usize = 0x392_1A70;
/// sub_1439217C0(binding): every table of the layout dirty again (the root signature changed).
const ALL_DIRTY_RVA: usize = 0x392_17C0;

/// The trampolines MinHook writes: the eye switch, the materializer.
#[allow(non_upper_case_globals)]
pub static cvr_esp_originals: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

const MAX_BINDS: usize = 8;

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_PresentTiming: [AtomicU64; 8];
    static CyberpunkVR_SinglePass: AtomicU32;
}
pub(crate) fn frame() -> u64 {
    // SAFETY: an export of the plugin.
    unsafe { CyberpunkVR_PresentTiming[0].load(Relaxed) }
}

// ---- the thread's state

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    /// Both eyes' switches ran (right, then left): the next record decides.
    Armed,
    /// The record runs once for both eyes.
    Broadcast,
    /// Recorded once: the right eye's switch and record are swallowed.
    Recorded,
    /// The right eye's switch was swallowed: its record is skipped.
    SkipRecord,
    /// A learned chunk: the left record ran, the right one comes as the engine sends it.
    LearnLeft,
    LearnRight,
}
#[derive(Clone, Copy, Default)]
struct Bind {
    slot: u32,
    stage: u32,
    index: u32,
    /// The engine's CPU descriptor in the slot (one per resource and render context: every upload of the camera
    /// constants points it at the new data -- after the left eye's switch it is the LEFT camera's again).
    descriptor: u64,
    /// The right eye's: a copy of that descriptor made right after its switch (the port's own CPU descriptor).
    snapshot: u64,
}

// ---- the right eye's descriptor copies: a non-shader-visible heap of the port's, MAX_BINDS per recording thread

const SNAPSHOT_THREADS: u32 = 96;
struct Snapshots {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap,
    device: windows::Win32::Graphics::Direct3D12::ID3D12Device,
    start: usize,
    increment: usize,
}
// SAFETY: D3D12 devices and heaps are free-threaded; each thread writes only its own descriptors.
unsafe impl Send for Snapshots {}
unsafe impl Sync for Snapshots {}
static SNAPSHOTS: std::sync::OnceLock<Option<Snapshots>> = std::sync::OnceLock::new();
static SNAPSHOT_NEXT: AtomicU32 = AtomicU32::new(0);
thread_local! {
    /// This thread's block of snapshot descriptors (u32::MAX: none left).
    static SNAPSHOT_BLOCK: core::cell::Cell<Option<u32>> = const { core::cell::Cell::new(None) };
}
fn snapshots() -> Option<&'static Snapshots> {
    SNAPSHOTS
        .get_or_init(|| {
            use windows::core::Interface;
            use windows::Win32::Graphics::Direct3D12::*;
            let raw = crate::device_creation::game_objects::game_device();
            // SAFETY: the game's live device.
            let device = unsafe { ID3D12Device::from_raw_borrowed(&raw) }?.clone();
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SNAPSHOT_THREADS * MAX_BINDS as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            // SAFETY: a plain heap creation.
            let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }.ok()?;
            // SAFETY: plain queries of the live heap and device.
            let (start, increment) = unsafe {
                (heap.GetCPUDescriptorHandleForHeapStart().ptr, device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize)
            };
            cvr_host::log!("[engine-single-pass] right-eye descriptor copies: {} descriptors\n", desc.NumDescriptors);
            Some(Snapshots { heap, device, start, increment })
        })
        .as_ref()
}
/// The right eye's copy of `descriptor` in this thread's `n`-th snapshot slot (None: no slot left).
fn snapshot(n: usize, descriptor: u64) -> Option<u64> {
    use windows::Win32::Graphics::Direct3D12::*;
    let s = snapshots()?;
    let block = SNAPSHOT_BLOCK.with(|b| match b.get() {
        Some(v) => v,
        None => {
            let v = SNAPSHOT_NEXT.fetch_add(1, Relaxed);
            let v = if v < SNAPSHOT_THREADS { v } else { u32::MAX };
            b.set(Some(v));
            v
        }
    });
    if block == u32::MAX || n >= MAX_BINDS {
        return None;
    }
    let _ = &s.heap;
    let to = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: s.start + (block as usize * MAX_BINDS + n) * s.increment };
    // SAFETY: the engine's live CPU descriptor (its binding slot's) copied into this thread's own slot.
    unsafe { s.device.CopyDescriptorsSimple(1, to, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: descriptor as usize }, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    Some(to.ptr as u64)
}
const NONE: u8 = 0;
const LEFT: u8 = 1;
const RIGHT: u8 = 2;
struct Thread {
    /// Depth of the scene pass driver on this thread (while the switch is on).
    driver: u32,
    /// Depth of the records inside it.
    recording: u32,
    phase: Phase,
    /// Whose switch runs: its camera bindings and viewport are captured.
    capture: u8,
    binds: [[Bind; MAX_BINDS]; 2],
    bind_count: [usize; 2],
    viewport_x: [i32; 2],
    viewport_known: u8,
    stage: u32,
    /// Draws of the learned chunk's left and right records.
    draws: [u32; 2],
    /// A learned right record drew something its left one did not.
    chunk_differs: bool,
    /// Root parameters the D3D side saw bound during a materializer call.
    bound_params: u64,
    /// The materializer makes the right eye's tables: the D3D side keeps these parameters' handles for the right eye.
    right_params: u64,
    /// Lists that got broadcast draws (their state given back after the record).
    lists: [usize; 4],
    list_count: usize,
    /// A learned chunk's serial.
    chunk_serial: u64,
}
const _: () = assert!(!core::mem::needs_drop::<Thread>());
struct Learn {
    entries: Vec<u64>,
    list: usize,
    serial: u64,
}
impl Thread {
    const fn new() -> Self {
        Thread {
            driver: 0,
            recording: 0,
            phase: Phase::Idle,
            capture: NONE,
            binds: [[Bind { slot: 0, stage: 0, index: 0, descriptor: 0, snapshot: 0 }; MAX_BINDS]; 2],
            bind_count: [0; 2],
            viewport_x: [0; 2],
            viewport_known: 0,
            stage: u32::MAX,
            draws: [0; 2],
            chunk_differs: false,
            bound_params: 0,
            right_params: 0,
            lists: [0; 4],
            list_count: 0,
            chunk_serial: 0,
        }
    }
}
thread_local! {
    /// Kept trivial (`!needs_drop`) so every per-draw/per-bind `with()` lowers to a direct TLS load
    /// instead of a lazy-destructor registration call on MSVC.
    static THREAD: UnsafeCell<Thread> = const { UnsafeCell::new(Thread::new()) };
    /// Separate `Drop` TLS used only during rare learning/revalidation frames.
    static LEARN: core::cell::RefCell<Learn> = const {
        core::cell::RefCell::new(Learn {
            entries: Vec::new(),
            list: 0,
            serial: u64::MAX,
        })
    };
}
/// The thread's state for a closure that calls nothing that reaches back here.
fn with<R>(f: impl FnOnce(&mut Thread) -> R) -> R {
    // SAFETY: this thread's own state; the closures below call no hook.
    THREAD.with(|t| f(unsafe { &mut *t.get() }))
}

/// The switch, engine stereo and the D3D side's single pass (its pipelines and hooks) on.
fn enabled() -> bool {
    CyberpunkVR_EngineSinglePass.load(Relaxed) != 0
        // SAFETY: an export of the plugin.
        && unsafe { CyberpunkVR_SinglePass.load(Relaxed) } == 1
        && crate::single_pass::is_active()
        && crate::engine_stereo::cvr_engine_stereo_enabled()
}

/// A learned chunk of the stage ended clean or not (a ban that starts is logged).
fn learn(stage: u32, now: u64, clean: bool) {
    if crate::engine_single_pass_rules::learned(stage, now, clean) {
        #[cfg(feature = "rust-build")]
        crate::virtual_geometry::groups::a_stage_is_the_engines();
        let why = CyberpunkVR_EngineSinglePassStageWhy.get(stage as usize).map_or(0, |w| w.load(Relaxed));
        cvr_host::log!("[engine-single-pass] stage {} recorded twice again: its eyes' records differ (frame {now}, why {why:#010X})\n", stage_label(stage));
    }
}
/// Something a broadcast cannot give the right eye ran inside it: the stage goes back to two records.
fn ban_current(why: &str) {
    let stage = with(|t| t.stage);
    count(C_HAZARD);
    note_why(stage, 30);
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) < 16 {
        cvr_host::log!("[engine-single-pass] stage {}: {why} inside a broadcast record\n", stage_label(stage));
    }
    learn(stage, frame(), false);
}

// ---- the D3D side's questions (single_pass.rs)

/// A record runs once for both eyes on this thread.
pub(crate) fn broadcast() -> bool {
    with(|t| t.phase == Phase::Broadcast && t.recording != 0)
}
/// A learned chunk's right record runs (its draws are compared with the left record's).
pub(crate) fn learning() -> bool {
    with(|t| t.phase == Phase::LearnRight && t.recording != 0)
}
/// A learned chunk's left or right record runs.
pub(crate) fn learning_any() -> bool {
    with(|t| matches!(t.phase, Phase::LearnLeft | Phase::LearnRight) && t.recording != 0)
}
/// The materializer is making the right eye's tables: (whether, and the parameters it makes).
pub(crate) fn binding_right() -> Option<u64> {
    with(|t| (t.right_params != 0).then_some(t.right_params))
}
/// A root parameter the engine bound.
pub(crate) fn note_bound(index: usize) {
    with(|t| t.bound_params |= 1u64 << index);
}
/// A draw reached the D3D side.
pub(crate) fn note_draw() {
    with(|t| match t.phase {
        Phase::LearnLeft if t.recording != 0 => t.draws[0] += 1,
        Phase::LearnRight if t.recording != 0 => t.draws[1] += 1,
        _ => {}
    });
}
/// The D3D pairing found a right draw that differs from its POSITIONAL left partner (single_pass.rs' mismatch
/// reasons): recorded per stage for the reports only -- the engine sorts some stages per eye camera, so the n-th draws
/// need not be one object. What decides is `learned_draw`.
pub(crate) fn note_mismatch(why: usize) {
    if matches!(why, 7 | 9 | 10) {
        return;
    }
    let stage = with(|t| (t.phase == Phase::LearnRight).then_some(t.stage));
    if let Some(stage) = stage {
        note_why(stage, why as u32);
    }
}
/// A draw of a learned chunk, by its signature (single_pass.rs `signature`: pipeline, arguments, buffers, output state;
/// not the camera tables, not the per-instance data the engine uploads per record): the left record's are kept, each
/// right one must take one of them -- the same draws in any order. One the left record does not have marks the chunk.
pub(crate) fn learned_draw(list: usize, signature: u64) {
    let (phase, serial) = with(|t| if t.recording == 0 { (Phase::Idle, 0) } else { (t.phase, t.chunk_serial) });
    let unmatched = match phase {
        Phase::LearnLeft => {
            LEARN.with_borrow_mut(|l| {
                if l.list != list || l.serial != serial {
                    l.list = list;
                    l.serial = serial;
                    l.entries.clear();
                }
                l.entries.push(signature);
            });
            false
        }
        Phase::LearnRight => {
            let miss = LEARN.with_borrow_mut(|l| match l.entries.iter().position(|&s| s == signature) {
                Some(i) if l.list == list && l.serial == serial => {
                    l.entries.swap_remove(i);
                    false
                }
                _ => true,
            });
            if miss {
                with(|t| t.chunk_differs = true);
            }
            miss
        }
        _ => false,
    };
    if unmatched {
        let stage = with(|t| t.stage);
        note_why(stage, 12);
    }
}
/// The stage this thread records for the main view's stereo scene pass (once for both eyes, or for each while it is
/// learned); Err(true) inside the scene pass driver but outside such a record.
#[inline]
pub(crate) fn scene_stage() -> Result<u32, bool> {
    with(|t| match t.phase {
        Phase::Broadcast | Phase::LearnLeft | Phase::LearnRight if t.recording != 0 => Ok(t.stage),
        _ => Err(t.driver != 0),
    })
}
/// The right eye's viewport offset in pixels (from the two switches' viewports).
pub(crate) fn right_dx() -> i32 {
    with(|t| t.viewport_x[1] - t.viewport_x[0])
}
/// A list that got broadcast draws.
pub(crate) fn touch_list(list: *mut c_void) {
    with(|t| {
        let l = list as usize;
        if t.lists[..t.list_count].contains(&l) {
            return;
        }
        if t.list_count < t.lists.len() {
            t.lists[t.list_count] = l;
            t.list_count += 1;
        }
    });
}
/// A command a broadcast cannot send for the right eye (single_pass.rs' flushing slots).
pub(crate) fn hazard(slot: usize) {
    let why = match slot {
        14 | 76 | 79 => "a dispatch",
        47..=50 => "a clear",
        59 => "an indirect execution",
        _ => "a command",
    };
    ban_current(why);
}

// ---- the scene pass driver (node_features.rs)

pub struct DriverGuard(bool);
impl Drop for DriverGuard {
    fn drop(&mut self) {
        if self.0 {
            flush_counts();
            with(|t| {
                t.driver -= 1;
                if t.driver == 0 {
                    t.phase = Phase::Idle;
                    t.capture = NONE;
                }
            });
        }
    }
}
/// The scene pass driver runs (its whole call).
pub fn driver_enter() -> DriverGuard {
    if !enabled() {
        return DriverGuard(false);
    }
    with(|t| t.driver += 1);
    DriverGuard(true)
}

// ---- the eye switch: sub_142093FB0(switch, context, eye)

type EyeSwitchFn = unsafe extern "C" fn(*mut c_void, *mut c_void, u8) -> i64;
fn original<T: Copy>(i: usize) -> T {
    let f = cvr_esp_originals[i].load(Acquire);
    // SAFETY: a trampoline of type T, written before the detour is enabled.
    unsafe { core::mem::transmute_copy(&f) }
}

/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn eye_switch(switch: *mut c_void, context: *mut c_void, eye: u8) -> i64 {
    let f: EyeSwitchFn = original(0);
    let (driver, recording, phase) = with(|t| (t.driver, t.recording, t.phase));
    if driver == 0 || recording != 0 || eye == 0 || !enabled() {
        return f(switch, context, eye);
    }
    match (eye, phase) {
        (1, _) => {
            // The right eye's camera and viewport first (captured), then the left eye's: the record that follows
            // may draw for both.
            with(|t| {
                t.capture = RIGHT;
                t.bind_count = [0; 2];
                t.viewport_known = 0;
                t.phase = Phase::Idle;
            });
            f(switch, context, 2);
            with(|t| t.capture = LEFT);
            let r = f(switch, context, 1);
            with(|t| {
                t.capture = NONE;
                t.phase = Phase::Armed;
            });
            r
        }
        (2, Phase::Recorded) => {
            with(|t| t.phase = Phase::SkipRecord);
            count(C_SWALLOWED);
            0
        }
        (2, Phase::LearnLeft) => {
            with(|t| t.phase = Phase::LearnRight);
            f(switch, context, eye)
        }
        _ => {
            with(|t| t.phase = Phase::Idle);
            f(switch, context, eye)
        }
    }
}

/// The binder (sub_1438E8C80: slot, resource, stage mask) bound a constant buffer: during a captured switch, the
/// descriptor now in each stage's slot is that eye's.
///
/// # Safety
/// Called right after the engine's own bind on the same thread.
pub unsafe fn after_bind(slot: u32, stages: u32) {
    let capture = with(|t| t.capture);
    if capture == NONE {
        return;
    }
    let Some(binding) = binding_state() else { return };
    let layout = *binding.add(13) as *const u8;
    let descriptors = *binding.add(5) as *const u64;
    if layout.is_null() || descriptors.is_null() {
        return;
    }
    let eye = (capture - 1) as usize;
    for stage in 0..4u32 {
        if (stages >> stage) & 1 == 0 {
            continue;
        }
        let Some(table) = locate(layout, stage, slot) else { continue };
        let descriptor = *descriptors.add(table.index as usize);
        let n = with(|t| t.bind_count[eye]);
        if n >= MAX_BINDS || descriptor == 0 {
            continue;
        }
        // the right eye's descriptor is copied now: the left eye's switch repoints the engine's own at its data
        let snapshot = if capture == RIGHT {
            match snapshot(n, descriptor) {
                Some(s) => s,
                None => continue,
            }
        } else {
            descriptor
        };
        with(|t| {
            t.binds[eye][n] = Bind { slot, stage, index: table.index, descriptor, snapshot };
            t.bind_count[eye] = n + 1;
        });
        count(C_CAPTURED);
    }
}
/// The viewport setter (sub_143900590) ran with this rectangle's x: during a captured switch, that eye's.
pub fn viewport_set(x: i32) {
    with(|t| {
        if t.capture != NONE {
            let eye = (t.capture - 1) as usize;
            t.viewport_x[eye] = x;
            t.viewport_known |= 1 << eye;
        }
    });
}

/// The thread's binding state: the render context's +96.
unsafe fn binding_state() -> Option<*mut u64> {
    let base = cvr_engine::code::image_base();
    if base == 0 {
        return None;
    }
    let context = crate::render_tls::current_render_context(base);
    if context == 0 {
        return None;
    }
    let binding = *((context + 96) as *const usize) as *mut u64;
    (!binding.is_null()).then_some(binding)
}

// ---- the record: sub_1434EEE80 and sub_1434EF0C0 (debug_draw_stereo.rs, single_pass_probes.rs)

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Record {
    /// Not ours: the engine's call as it is.
    Pass,
    /// The right eye's record of a broadcast chunk: not made.
    Skip,
    Broadcast,
    LearnLeft,
    LearnRight,
}
/// A record is about to run with these arguments (the draw context: the stage at +16).
///
/// # Safety
/// `arguments` is the engine's record argument block.
pub unsafe fn record_begin(arguments: *const u8) -> Record {
    let (driver, recording, phase) = with(|t| (t.driver, t.recording, t.phase));
    if driver == 0 {
        return Record::Pass;
    }
    if recording != 0 {
        with(|t| t.recording += 1);
        return Record::Pass;
    }
    let decided = match phase {
        Phase::Armed => {
            let stage = if arguments.is_null() { u32::MAX } else { core::ptr::read_unaligned(arguments.add(16) as *const u32) };
            let now = frame();
            if revalidation(now) {
                static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
                if LAST.swap(now, Relaxed) != now {
                    count(C_REVALIDATE);
                }
            }
            let ready = with(|t| t.viewport_known == 3 && t.bind_count[0] == t.bind_count[1] && t.bind_count[0] != 0);
            if ready && eligible(stage, now) && enabled() {
                with(|t| {
                    t.stage = stage;
                    t.phase = Phase::Broadcast;
                    t.list_count = 0;
                });
                count(C_BROADCAST);
                Record::Broadcast
            } else {
                with(|t| {
                    t.stage = stage;
                    t.phase = Phase::LearnLeft;
                    t.draws = [0; 2];
                    t.chunk_differs = false;
                    t.chunk_serial += 1;
                });
                count(C_LEARNED);
                Record::LearnLeft
            }
        }
        Phase::SkipRecord => {
            with(|t| t.phase = Phase::Idle);
            count(C_SKIPPED);
            return Record::Skip;
        }
        Phase::LearnRight => Record::LearnRight,
        _ => Record::Pass,
    };
    with(|t| t.recording += 1);
    decided
}
/// The record begun with `record_begin` returned.
pub fn record_end(r: Record) {
    if r == Record::Skip {
        return;
    }
    let (driver, recording) = with(|t| (t.driver, t.recording));
    if driver == 0 || recording == 0 {
        return;
    }
    let outermost = with(|t| {
        t.recording -= 1;
        t.recording == 0
    });
    if !outermost {
        return;
    }
    match r {
        Record::Broadcast => {
            flush_counts();
            // the lists' own state again, for whatever the engine records next
            let (lists, n) = with(|t| (t.lists, t.list_count));
            with(|t| {
                t.phase = Phase::Recorded;
                t.list_count = 0;
            });
            for &l in &lists[..n] {
                // SAFETY: a list this thread is recording.
                unsafe { crate::single_pass::broadcast_end(l as *mut c_void) };
                count(C_RESTORED);
            }
        }
        Record::LearnRight => {
            let (stage, draws, differs) = with(|t| {
                t.phase = Phase::Idle;
                (t.stage, t.draws, t.chunk_differs)
            });
            if draws[0] != draws[1] {
                count(C_COUNT_DIFF);
                note_why(stage, 31);
            } else if differs {
                count(C_DRAW_DIFF);
            }
            learn(stage, frame(), draws[0] == draws[1] && !differs);
        }
        _ => {}
    }
}

// ---- the materializer: sub_143921A70(binding, render context, flag)

type MaterializeFn = unsafe extern "C" fn(*mut u64, *mut c_void, u64) -> u8;

/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn materialize(binding: *mut u64, context: *mut c_void, flag: u64) -> u8 {
    let f: MaterializeFn = original(1);
    if binding.is_null() || !broadcast() {
        return f(binding, context, flag);
    }
    with(|t| t.bound_params = 0);
    let result = f(binding, context, flag);
    for _attempt in 0..2 {
        let layout = *binding.add(13) as *const u8;
        let descriptors = *binding.add(5) as *mut u64;
        if layout.is_null() || descriptors.is_null() {
            break;
        }
        let (dirty, params, swapped, n) = with(|t| {
            let bound = t.bound_params;
            if bound == 0 {
                return (0u64, 0u64, [(0u32, 0u64); MAX_BINDS], 0usize);
            }
            let count_pairs = t.bind_count[0].min(t.bind_count[1]);
            let mut dirty = 0u64;
            let mut params = 0u64;
            let mut swapped: [(u32, u64); MAX_BINDS] = [(0, 0); MAX_BINDS];
            let mut n = 0;
            for i in 0..count_pairs {
                let (left, right) = (t.binds[0][i], t.binds[1][i]);
                if left.slot != right.slot || left.stage != right.stage || left.index != right.index {
                    continue;
                }
                let Some(table) = locate(layout, left.stage, left.slot) else { continue };
                if table.compute || table.index != left.index || table.parameter >= 64 || (bound >> table.parameter) & 1 == 0 {
                    continue;
                }
                let slot = descriptors.add(table.index as usize);
                if *slot != left.descriptor {
                    count(C_NO_CAMERA);
                    continue;
                }
                *slot = right.snapshot;
                swapped[n] = (table.index, left.descriptor);
                n += 1;
                dirty |= 1u64 << table.table;
                params |= 1u64 << table.parameter;
            }
            (dirty, params, swapped, n)
        });
        if dirty == 0 {
            break;
        }
        let heap = *binding;
        *binding.add(14) |= dirty;
        with(|t| t.right_params = params);
        f(binding, context, flag);
        with(|t| t.right_params = 0);
        for &(index, left) in &swapped[..n] {
            *descriptors.add(index as usize) = left;
        }
        count(C_RIGHT_TABLES);
        if *binding == heap {
            break;
        }
        // The heap changed under the right tables: every table again on the new heap, then the right ones again.
        count(C_HEAP);
        let base = cvr_engine::code::image_base();
        let all_dirty: unsafe extern "C" fn(*mut u64) -> i64 = core::mem::transmute(base + ALL_DIRTY_RVA);
        all_dirty(binding);
        with(|t| t.bound_params = 0);
        f(binding, context, flag);
    }
    result
}

/// Now and then: where the chunks went.
pub fn report() {
    let c = |i: usize| CyberpunkVR_EngineSinglePassCounts[i].load(Relaxed);
    let mut broadcast = Vec::new();
    let mut banned = Vec::new();
    for (i, s) in CyberpunkVR_EngineSinglePassStages.iter().enumerate() {
        match s.load(Relaxed) {
            2 => broadcast.push(stage_label(i as u32)),
            3 => banned.push(format!("{}:{:#X}", stage_label(i as u32), CyberpunkVR_EngineSinglePassStageWhy[i].load(Relaxed))),
            _ => {}
        }
    }
    cvr_host::vlog!(
        "[engine-single-pass] chunks once {} twice {}; right switches swallowed {} records skipped {}; right camera tables {} (heap changes {}); draws one view-instanced {} twice {}; hazards {} bans {}; learned count/draw differences {}/{}; stages once {:?} banned {:?}\n",
        c(C_BROADCAST),
        c(C_LEARNED),
        c(C_SWALLOWED),
        c(C_SKIPPED),
        c(C_RIGHT_TABLES),
        c(C_HEAP),
        c(C_TWIN),
        c(C_TWICE),
        c(C_HAZARD),
        c(C_BAN),
        c(C_COUNT_DIFF),
        c(C_DRAW_DIFF),
        broadcast,
        banned
    );
}
