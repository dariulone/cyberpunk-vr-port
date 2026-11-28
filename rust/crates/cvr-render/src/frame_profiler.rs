//! FRAME PROFILER: what each frame cost the CPU and the GPU, frame by frame, not only how many frames there were.
//!
//! One record per game Present (swapchain.rs) in a ring tools/vr_bench reads (CyberpunkVR_FrameProfileRing, its
//! count CyberpunkVR_FrameProfileCount, CyberpunkVR_FrameProfileRecordBytes the record's size):
//!   * the frame interval (Present to Present);
//!   * the render graph's CPU: every top-level node's time (node_dispatch.rs) since the previous Present, summed over
//!     the render workers -- the CPU the frame's rendering cost -- and its span, from the first of those nodes to the
//!     Present -- how long the render frame took on the CPU, its critical path;
//!   * the game thread's last finished frame (sub_1405D48F0, view_chain_timeline.rs);
//!   * the GPU frame timer's last frame (first list to last, gaps included: framegen's metrics, frame_timer.rs);
//!   * engine single pass: the chunks recorded once and twice since the previous Present.
//! The GPU's busy time per frame (gaps excluded) is the GPU queue timeline's (queue_timeline.rs), taken per bench window.
//! Two clock reads per node and a few atomics per frame; off with CyberpunkVR_FrameProfile 0 (live).
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering::*};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FrameRecord {
    /// QPC of the game's Present.
    pub present: i64,
    pub interval_us: u32,
    pub render_cpu_us: u32,
    pub render_span_us: u32,
    pub render_nodes: u32,
    pub game_us: u32,
    pub gpu_us: u32,
    pub single_pass_once: u32,
    pub single_pass_twice: u32,
}
const _: () = assert!(core::mem::size_of::<FrameRecord>() == 40);
pub const RING: usize = 4096;

/// 1: frames are recorded (live).
#[no_mangle]
pub static CyberpunkVR_FrameProfile: AtomicU32 = AtomicU32::new(1);
/// Records written since start (the ring holds the last RING).
#[no_mangle]
pub static CyberpunkVR_FrameProfileCount: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_FrameProfileRecordBytes: u32 = core::mem::size_of::<FrameRecord>() as u32;
#[no_mangle]
pub static mut CyberpunkVR_FrameProfileRing: [FrameRecord; RING] = [FrameRecord {
    present: 0,
    interval_us: 0,
    render_cpu_us: 0,
    render_span_us: 0,
    render_nodes: 0,
    game_us: 0,
    gpu_us: 0,
    single_pass_once: 0,
    single_pass_twice: 0,
}; RING];

static RENDER_TICKS: AtomicI64 = AtomicI64::new(0);
static FIRST_NODE: AtomicI64 = AtomicI64::new(i64::MAX);
static NODES: AtomicU32 = AtomicU32::new(0);
static LAST_PRESENT: AtomicI64 = AtomicI64::new(0);
static GAME_TICKS: AtomicI64 = AtomicI64::new(0);
static GPU_US: AtomicU32 = AtomicU32::new(0);
static ONCE_SEEN: AtomicU64 = AtomicU64::new(0);
static TWICE_SEEN: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicI64 = AtomicI64::new(0);

pub fn on() -> bool {
    CyberpunkVR_FrameProfile.load(Relaxed) != 0
}
fn frequency() -> i64 {
    let f = FREQUENCY.load(Relaxed);
    if f != 0 {
        return f;
    }
    let mut f = 0i64;
    // SAFETY: a plain system query into a local.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
    FREQUENCY.store(f.max(1), Relaxed);
    f.max(1)
}
fn us(ticks: i64) -> u32 {
    (ticks.max(0) as i128 * 1_000_000 / frequency() as i128).min(u32::MAX as i128) as u32
}

/// A top-level render-graph node ran from `t0` to `t1` (QPC).
pub fn node(t0: i64, t1: i64) {
    RENDER_TICKS.fetch_add((t1 - t0).max(0), Relaxed);
    FIRST_NODE.fetch_min(t0, Relaxed);
    NODES.fetch_add(1, Relaxed);
}
/// The game thread's frame ran from `t0` to `t1` (QPC).
pub fn game_frame(t0: i64, t1: i64) {
    GAME_TICKS.store((t1 - t0).max(0), Relaxed);
}
/// The GPU frame timer's last frame, in milliseconds.
pub fn gpu_frame(ms: f64) {
    if ms.is_finite() && ms >= 0.0 {
        GPU_US.store((ms * 1000.0).min(u32::MAX as f64) as u32, Relaxed);
    }
}
/// The game presents (QPC of the call): the frame's record.
pub fn present(now: i64) {
    let last = LAST_PRESENT.swap(now, Relaxed);
    let render = RENDER_TICKS.swap(0, Relaxed);
    let first = FIRST_NODE.swap(i64::MAX, Relaxed);
    let nodes = NODES.swap(0, Relaxed);
    if !on() || last == 0 {
        return;
    }
    #[cfg(feature = "rust-build")]
    let (once, twice) = {
        let c = &crate::engine_single_pass::CyberpunkVR_EngineSinglePassCounts;
        let (o, t) = (c[0].load(Relaxed), c[1].load(Relaxed));
        ((o - ONCE_SEEN.swap(o, Relaxed)) as u32, (t - TWICE_SEEN.swap(t, Relaxed)) as u32)
    };
    #[cfg(not(feature = "rust-build"))]
    let (once, twice) = (0u32, 0u32);
    let record = FrameRecord {
        present: now,
        interval_us: us(now - last),
        render_cpu_us: us(render),
        render_span_us: if first == i64::MAX || first > now { 0 } else { us(now - first) },
        render_nodes: nodes,
        game_us: us(GAME_TICKS.load(Relaxed)),
        gpu_us: GPU_US.load(Relaxed),
        single_pass_once: once,
        single_pass_twice: twice,
    };
    let n = CyberpunkVR_FrameProfileCount.load(Relaxed);
    // SAFETY: one writer (the game's Present); the reader takes the count after the record (Release below).
    unsafe { (*(&raw mut CyberpunkVR_FrameProfileRing))[(n % RING as u64) as usize] = record };
    CyberpunkVR_FrameProfileCount.store(n + 1, Release);
    #[cfg(feature = "rust-build")]
    if (n + 1) % 1800 == 0 && crate::engine_single_pass::CyberpunkVR_EngineSinglePass.load(Relaxed) != 0 {
        crate::engine_single_pass::report();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_frame_sums_its_nodes_and_spans_from_the_first() {
        let f = frequency();
        present(1_000);
        node(1_000 + f / 1000, 1_000 + 3 * f / 1000); // 2 ms
        node(1_000 + 2 * f / 1000, 1_000 + 5 * f / 1000); // 3 ms, overlapping
        game_frame(0, 4 * f / 1000);
        present(1_000 + 10 * f / 1000);
        let n = CyberpunkVR_FrameProfileCount.load(Relaxed);
        // SAFETY: the test's own ring entry.
        let r = unsafe { (*(&raw const CyberpunkVR_FrameProfileRing))[((n - 1) % RING as u64) as usize] };
        assert_eq!(r.render_nodes, 2);
        assert!((r.render_cpu_us as i64 - 5000).abs() <= 2, "{}", r.render_cpu_us);
        assert!((r.render_span_us as i64 - 9000).abs() <= 2, "{}", r.render_span_us);
        assert!((r.interval_us as i64 - 10000).abs() <= 2, "{}", r.interval_us);
        assert!((r.game_us as i64 - 4000).abs() <= 2, "{}", r.game_us);
    }
}
