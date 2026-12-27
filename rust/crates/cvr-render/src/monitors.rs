//! What Windows says of the monitors, asked once a second and not in every frame.
//!
//! The interface asks for the desktop's size in every frame, the view for the monitor's frequency: a new DXGI factory and a
//! list of all monitors each time, behind a lock of dxgi's that Present takes, too. That is 1.4 to 2.6 ms of a core a frame,
//! and 0.35 ms of the frame where it waits for the processor (docs/cpu-economy-20261226.md).
#![allow(unsafe_op_in_unsafe_fn)]
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// 0: the engine asks for itself, every time.
#[no_mangle]
pub static CyberpunkVR_KnownMonitors: AtomicU32 = AtomicU32::new(1);
/// How often it wanted to know, and how often Windows was asked.
#[no_mangle]
pub static CyberpunkVR_KnownMonitorsAsked: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount64() -> u64;
}

/// An answer, whom it is about, and when it was given (in milliseconds and one).
struct Known {
    of: AtomicU32,
    is: AtomicU64,
    when: AtomicU64,
}
/// Milliseconds an answer is good for.
const GOOD_FOR: u64 = 1000;
impl Known {
    const fn new() -> Self {
        Known { of: AtomicU32::new(0), is: AtomicU64::new(0), when: AtomicU64::new(0) }
    }
    /// (two threads that ask at once may both look it up)
    fn get(&self, of: u32, now: u64, look: impl FnOnce() -> u64) -> u64 {
        CyberpunkVR_KnownMonitorsAsked[0].fetch_add(1, Relaxed);
        let when = self.when.load(Acquire);
        if when != 0 && now < when - 1 + GOOD_FOR {
            let (is, about) = (self.is.load(Acquire), self.of.load(Acquire));
            if about == of && self.when.load(Acquire) == when {
                return is;
            }
        }
        CyberpunkVR_KnownMonitorsAsked[1].fetch_add(1, Relaxed);
        let is = look();
        self.when.store(0, Release);
        self.of.store(of, Release);
        self.is.store(is, Release);
        self.when.store(now + 1, Release);
        is
    }
}
static DESKTOP: Known = Known::new();
static FREQUENCY: Known = Known::new();
fn on() -> bool {
    CyberpunkVR_KnownMonitors.load(Relaxed) != 0
}

pub static DESKTOP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub const DESKTOP_RVA: usize = 0x33D_4520;
/// The monitor the game was told to use (2.51).
const MONITOR_RVA: usize = 0x4D3_5710;
/// sub_1433D4520: how large the desktop on the game's monitor is.
///
/// # Safety
/// Called by the engine in place of its own, with its arguments.
pub unsafe extern "C" fn desktop(this: usize, width: *mut u32, height: *mut u32) -> i32 {
    let original: unsafe extern "C" fn(usize, *mut u32, *mut u32) -> i32 = core::mem::transmute(DESKTOP_ORIGINAL.load(Relaxed));
    if !on() {
        return original(this, width, height);
    }
    let monitor = core::ptr::read_volatile(cvr_engine::code::rva(MONITOR_RVA) as *const u32);
    let is = DESKTOP.get(monitor, GetTickCount64(), || {
        let (mut w, mut h) = (0u32, 0u32);
        original(this, &mut w, &mut h);
        u64::from(w) | u64::from(h) << 32
    });
    (*width, *height) = (is as u32, (is >> 32) as u32);
    0
}

pub static FREQUENCY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub const FREQUENCY_RVA: usize = 0x38E_30E0;
/// sub_1438E30E0: how often a second a monitor shows a picture.
///
/// # Safety
/// Called by the engine in place of its own, with its arguments.
pub unsafe extern "C" fn frequency(monitor: i32) -> i64 {
    let original: unsafe extern "C" fn(i32) -> i64 = core::mem::transmute(FREQUENCY_ORIGINAL.load(Relaxed));
    if !on() {
        return original(monitor);
    }
    FREQUENCY.get(monitor as u32, GetTickCount64(), || original(monitor) as u64) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_good_for_a_second_and_for_whom_it_is_about() {
        let k = Known::new();
        let asked = std::cell::Cell::new(0);
        let get = |of: u32, now: u64| {
            k.get(of, now, || {
                asked.set(asked.get() + 1);
                u64::from(of) * 1000 + now
            })
        };
        assert_eq!((get(1, 0), asked.get()), (1000, 1));
        assert_eq!((get(1, 999), asked.get()), (1000, 1));
        assert_eq!((get(1, 1000), asked.get()), (2000, 2));
        assert_eq!((get(2, 1001), asked.get()), (3001, 3), "another monitor");
        assert_eq!((get(2, 1500), asked.get()), (3001, 3));
    }
}
