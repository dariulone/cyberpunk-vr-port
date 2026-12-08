//! Opt-in legacy native menu transition protection (`config/vrport_menu_gpu_drain.txt`).
//!
//! When enabled, entering `MenuScenario_HubMenu` or `MenuScenario_PauseMenu` freezes world time
//! (`TimeDilation("VRMenuDrain", 0.0)` + `Invulnerable`), pauses `ANR / FG` frame generation,
//! and drains the game's present D3D12 command queue (bounded at 250 ms) before native menu
//! allocations run. Returning to `MenuScenario_Idle` drains the queue again and keeps world time
//! and frame generation held for a warm-up window (`>= 2000 ms` and `>= 90` frames, capped at
//! `6000 ms`) so streaming/residency settles before gameplay resumes.
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use cvr_host::paths::{self, Folder};
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, D3D12_FENCE_FLAG_NONE,
};
use windows::Win32::System::Threading::{CreateEventA, WaitForSingleObject};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

pub const CONFIG_FILE: &str = "vrport_menu_gpu_drain.txt";
pub const DRAIN_TIMEOUT_MS: u32 = 250;
pub const WARMUP_MIN_MS: u64 = 2_000;
pub const WARMUP_MIN_FRAMES: u32 = 90;
pub const WARMUP_MAX_MS: u64 = 6_000;

static HOLD_FRAMEGEN: AtomicBool = AtomicBool::new(false);
static WARMUP_ACTIVE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<MenuDrainState> = Mutex::new(MenuDrainState::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WarmupWindow {
    started_ms: u64,
    frames: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarmupOutcome {
    pub elapsed_ms: u64,
    pub frames: u32,
    pub timed_out: bool,
    pub unset_pause: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainOutcome {
    NoQueue,
    SetupFailed,
    Drained { elapsed_ms: u64 },
    TimedOut { elapsed_ms: u64 },
}

#[derive(Debug, Default)]
struct MenuDrainState {
    in_menu: bool,
    warmup: Option<WarmupWindow>,
    time_paused_by_us: bool,
}

impl MenuDrainState {
    const fn new() -> Self {
        Self {
            in_menu: false,
            warmup: None,
            time_paused_by_us: false,
        }
    }

    fn enter_menu(&mut self, paused_time: bool) -> bool {
        let fresh = !self.in_menu;
        self.in_menu = true;
        self.warmup = None;
        self.time_paused_by_us |= paused_time;
        fresh
    }

    fn leave_menu(&mut self, now_ms: u64) -> bool {
        if !self.in_menu {
            return false;
        }
        self.in_menu = false;
        self.warmup = Some(WarmupWindow {
            started_ms: now_ms,
            frames: 0,
        });
        true
    }

    fn hold_framegen(&self) -> bool {
        self.in_menu || self.warmup.is_some()
    }

    fn warmup_active(&self) -> bool {
        self.warmup.is_some()
    }

    fn tick(&mut self, now_ms: u64) -> Option<WarmupOutcome> {
        let w = self.warmup.as_mut()?;
        w.frames = w.frames.saturating_add(1);
        let elapsed_ms = now_ms.saturating_sub(w.started_ms);
        let ready = elapsed_ms >= WARMUP_MIN_MS && w.frames >= WARMUP_MIN_FRAMES;
        let capped = elapsed_ms >= WARMUP_MAX_MS;
        if !ready && !capped {
            return None;
        }
        let frames = w.frames;
        self.warmup = None;
        let unset_pause = core::mem::take(&mut self.time_paused_by_us);
        Some(WarmupOutcome {
            elapsed_ms,
            frames,
            timed_out: capped && !ready,
            unset_pause,
        })
    }

    fn reset(&mut self) {
        self.in_menu = false;
        self.warmup = None;
        self.time_paused_by_us = false;
    }
}

#[inline]
fn now_ms() -> u64 {
    // SAFETY: GetTickCount64 has no preconditions.
    unsafe { GetTickCount64() }
}

fn sync_atomics(st: &MenuDrainState) {
    HOLD_FRAMEGEN.store(st.hold_framegen(), Ordering::Release);
    WARMUP_ACTIVE.store(st.warmup_active(), Ordering::Release);
}

pub fn enabled() -> bool {
    paths::file(Folder::Config, CONFIG_FILE).is_file()
}

/// Fast lock-free query for the XR frame loop (`gameplay` gate).
pub fn hold_framegen() -> bool {
    HOLD_FRAMEGEN.load(Ordering::Acquire)
}

/// Arm protection on legacy menu entry and perform a bounded GPU queue drain.
/// Note: caller must have already called `TimeSystem.SetTimeDilation` / `AddGodMode` if desired.
pub fn on_menu_open(paused_time: bool) {
    let fresh = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = st.enter_menu(paused_time);
        sync_atomics(&st);
        fresh
    };
    let outcome = drain_present_queue(DRAIN_TIMEOUT_MS);
    cvr_host::log!(
        "[MenuDrain] enter (fresh={fresh}, time_paused={paused_time}): {}\n",
        format_drain(outcome)
    );
}

/// Drain GPU work on exiting a previously armed legacy menu and start the warm-up window.
pub fn on_menu_close() {
    let was_armed = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let armed = st.leave_menu(now_ms());
        sync_atomics(&st);
        armed
    };
    if !was_armed {
        return;
    }
    let outcome = drain_present_queue(DRAIN_TIMEOUT_MS);
    cvr_host::log!(
        "[MenuDrain] leave: {}; warmup armed (>={}ms && >={}f, cap={}ms)\n",
        format_drain(outcome),
        WARMUP_MIN_MS,
        WARMUP_MIN_FRAMES,
        WARMUP_MAX_MS
    );
}

/// Advance the post-menu warm-up once per game frame. Returns `Some(WarmupOutcome)` exactly once
/// when gameplay should resume.
pub fn poll_warmup_done() -> Option<WarmupOutcome> {
    if !WARMUP_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let outcome = st.tick(now_ms())?;
    sync_atomics(&st);
    Some(outcome)
}

/// Reset state cleanly without issuing script calls (safe from `detach_session_handles`).
pub fn reset() {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.reset();
    sync_atomics(&st);
}

fn format_drain(outcome: DrainOutcome) -> String {
    match outcome {
        DrainOutcome::NoQueue => "queue=none".to_string(),
        DrainOutcome::SetupFailed => "queue=setup_failed".to_string(),
        DrainOutcome::Drained { elapsed_ms } => format!("drained in {elapsed_ms}ms"),
        DrainOutcome::TimedOut { elapsed_ms } => format!("drain TIMEOUT after {elapsed_ms}ms"),
    }
}

fn present_queue_ptr() -> *mut c_void {
    #[cfg(feature = "rust-build")]
    {
        crate::swapchain::game_present_queue()
    }
    #[cfg(not(feature = "rust-build"))]
    {
        core::ptr::null_mut()
    }
}

/// Signal a transient fence on the game's present queue and wait up to `timeout_ms`.
/// Called with no state mutex held so other threads never block waiting on the GPU.
fn drain_present_queue(timeout_ms: u32) -> DrainOutcome {
    let queue_ptr = present_queue_ptr();
    if queue_ptr.is_null() {
        return DrainOutcome::NoQueue;
    }
    let start = now_ms();
    // SAFETY: `present_queue_ptr` yields a live borrowed ID3D12CommandQueue pointer without incrementing refcount;
    // `from_raw_borrowed` creates a non-owning reference for the duration of this scope.
    unsafe {
        let Some(queue) = ID3D12CommandQueue::from_raw_borrowed(&queue_ptr) else {
            return DrainOutcome::NoQueue;
        };
        let mut device: Option<ID3D12Device> = None;
        if queue.GetDevice(&mut device).is_err() {
            return DrainOutcome::SetupFailed;
        }
        let Some(device) = device else {
            return DrainOutcome::SetupFailed;
        };
        let Ok(fence): windows::core::Result<ID3D12Fence> =
            device.CreateFence(0, D3D12_FENCE_FLAG_NONE)
        else {
            return DrainOutcome::SetupFailed;
        };
        let Ok(event) = CreateEventA(None, false, false, None) else {
            return DrainOutcome::SetupFailed;
        };
        if event.is_invalid() {
            return DrainOutcome::SetupFailed;
        }
        let setup_ok = queue.Signal(&fence, 1).is_ok()
            && fence.SetEventOnCompletion(1, event).is_ok();
        if !setup_ok {
            let _ = CloseHandle(event);
            return DrainOutcome::SetupFailed;
        }
        let wait = WaitForSingleObject(event, timeout_ms);
        let _ = CloseHandle(event);
        let elapsed_ms = now_ms().saturating_sub(start);
        if wait == WAIT_OBJECT_0 {
            DrainOutcome::Drained { elapsed_ms }
        } else {
            DrainOutcome::TimedOut { elapsed_ms }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unarmed_leave_does_not_arm_warmup() {
        let mut st = MenuDrainState::new();
        assert!(!st.hold_framegen());
        assert!(!st.leave_menu(1_000));
        assert!(!st.hold_framegen());
        assert!(st.tick(2_000).is_none());
    }

    #[test]
    fn open_then_close_holds_framegen_until_both_2000ms_and_90_frames() {
        let mut st = MenuDrainState::new();
        assert!(st.enter_menu(true));
        assert!(st.hold_framegen());
        assert!(!st.warmup_active());

        assert!(st.leave_menu(10_000));
        assert!(st.hold_framegen());
        assert!(st.warmup_active());

        // 89 frames even after 2000ms elapsed: still waiting.
        for i in 1..WARMUP_MIN_FRAMES {
            assert!(
                st.tick(10_000 + WARMUP_MIN_MS + u64::from(i)).is_none(),
                "frame {i} should not finish warmup before 90 frames"
            );
        }
        assert!(st.hold_framegen());

        // Frame 90 before 2000ms elapsed: still waiting.
        let mut st_fast = MenuDrainState::new();
        st_fast.enter_menu(true);
        st_fast.leave_menu(1_000);
        for _ in 0..WARMUP_MIN_FRAMES {
            assert!(st_fast.tick(2_500).is_none());
        }
        // Once elapsed hits 2000ms on a subsequent frame, warmup completes cleanly.
        let done_fast = st_fast.tick(3_000).expect("warmup should finish once both thresholds pass");
        assert!(!done_fast.timed_out);
        assert!(done_fast.unset_pause);
        assert!(!st_fast.hold_framegen());

        // Frame 90 after 2000ms on original state completes.
        let done = st.tick(12_500).expect("frame 90 after 2000ms should complete");
        assert_eq!(done.frames, WARMUP_MIN_FRAMES);
        assert_eq!(done.elapsed_ms, 2_500);
        assert!(!done.timed_out);
        assert!(done.unset_pause);
        assert!(!st.hold_framegen());
        assert!(!st.warmup_active());
    }

    #[test]
    fn warmup_respects_max_safety_cap_at_very_low_fps() {
        let mut st = MenuDrainState::new();
        st.enter_menu(true);
        st.leave_menu(5_000);
        assert!(st.tick(8_000).is_none());
        let done = st
            .tick(5_000 + WARMUP_MAX_MS)
            .expect("safety cap must release low-FPS transition");
        assert!(done.timed_out);
        assert!(done.unset_pause);
        assert_eq!(done.frames, 2);
        assert!(!st.hold_framegen());
    }

    #[test]
    fn reentering_menu_during_warmup_rearms_cleanly_and_reset_clears_all() {
        let mut st = MenuDrainState::new();
        st.enter_menu(true);
        st.leave_menu(1_000);
        assert!(st.warmup_active());

        // Opening another native menu mid-warmup cancels warmup and keeps hold_framegen active.
        assert!(st.enter_menu(true));
        assert!(!st.warmup_active());
        assert!(st.hold_framegen());

        st.reset();
        assert!(!st.in_menu);
        assert!(!st.warmup_active());
        assert!(!st.time_paused_by_us);
        assert!(!st.hold_framegen());
    }
}
