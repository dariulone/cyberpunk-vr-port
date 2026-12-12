//! The capture's command ring, owned here (formerly OpenXRManager's m_capture* members): three allocators and their
//! lists, the fence and its event, the fence value, the allocators' fence values and the current allocator's index.
//! The C++ half's capture lock (m_captureMutex) guards it, as it guarded the members; include/Runtimes/OpenXRManager.hpp's
//! members are references to it. cvr-render's xr_capture_state.rs makes its objects (EnsureMonoCaptureResource) and
//! xr_capture.rs records on it; Shutdown releases it here.
use core::cell::UnsafeCell;
use core::ffi::c_void;

/// How many frame slots the capture pools hold per eye: a GPU-bound game with a 3-backbuffer DXGI swapchain
/// typically queues 2.5-3 frames ahead on the game's DIRECT queue (~30-35 ms at 80 FPS), so keeping 5 slots
/// (with per-slot metadata) lets the runtime's own queue always pick the newest GPU-completed frame without
/// evicting completed unsubmitted frames or stalling the compositor queue behind in-flight game work.
pub const CAPTURE_SLOTS: usize = 5;

#[repr(C)]
pub struct CaptureRing {
    /// ID3D12CommandAllocator*, ID3D12GraphicsCommandList* (each holding the reference made for it).
    pub allocators: [*mut c_void; CAPTURE_SLOTS],
    pub lists: [*mut c_void; CAPTURE_SLOTS],
    /// ID3D12Fence*, the fence's event (HANDLE).
    pub fence: *mut c_void,
    pub fence_event: *mut c_void,
    pub fence_value: u64,
    pub allocator_fences: [u64; CAPTURE_SLOTS],
    pub allocator_index: u32,
}
const _: () = assert!(
    core::mem::size_of::<CaptureRing>() == 152
        && core::mem::offset_of!(CaptureRing, fence_value) == 96
        && core::mem::offset_of!(CaptureRing, allocator_index) == 144,
    "mirrored by include/Runtimes/OpenXRManager.hpp"
);
impl CaptureRing {
    pub const EMPTY: CaptureRing = CaptureRing {
        allocators: [core::ptr::null_mut(); CAPTURE_SLOTS],
        lists: [core::ptr::null_mut(); CAPTURE_SLOTS],
        fence: core::ptr::null_mut(),
        fence_event: core::ptr::null_mut(),
        fence_value: 0,
        allocator_fences: [0; CAPTURE_SLOTS],
        allocator_index: 0,
    };
    /// OpenXRManager::Shutdown's part for the ring: its lists released, its fence's event closed, then `between` (the
    /// submission's events, closed there as the manager had it), then its fence and its allocators released. The fence
    /// values and the index stay.
    pub fn release(&mut self, between: impl FnOnce()) {
        self.lists.iter_mut().for_each(release_slot);
        if !self.fence_event.is_null() {
            // SAFETY: the ring's event, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.fence_event) };
            self.fence_event = core::ptr::null_mut();
        }
        between();
        release_slot(&mut self.fence);
        self.allocators.iter_mut().for_each(release_slot);
    }
}
/// A slot's reference released and the slot emptied.
fn release_slot(slot: &mut *mut c_void) {
    use windows::core::Interface as _;
    if !slot.is_null() {
        // SAFETY: the reference the ring took when it made the object, released once.
        drop(unsafe { windows::core::IUnknown::from_raw(*slot) });
        *slot = core::ptr::null_mut();
    }
}

struct RingCell(UnsafeCell<CaptureRing>);
// SAFETY: every access is under the C++ half's capture lock (or at shutdown, with the capture stopped).
unsafe impl Sync for RingCell {}
static RING: RingCell = RingCell(UnsafeCell::new(CaptureRing::EMPTY));
#[no_mangle]
pub extern "C" fn cvr_xr_capture_ring() -> *mut CaptureRing {
    RING.0.get()
}
/// Shutdown: the ring released, the submission's events closed in between (crate::submit_state).
#[no_mangle]
pub extern "C" fn cvr_xr_capture_release_ring() {
    // SAFETY: shutdown, with the capture stopped.
    unsafe { &mut *RING.0.get() }.release(|| crate::submit_state::SUBMIT.close_events());
}

/// Pure slot metadata used for ring selection and eviction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotMeta {
    pub serial: u64,
    pub origin: u64,
    pub capture_fence: u64,
    /// Texture present, both views valid (or eye-1 label valid), and no active write lease.
    pub ready: bool,
    /// True if a write lease or reader lease currently prevents overwriting this slot.
    pub busy: bool,
    /// For eye-1 eviction: whether this serial is still tracked by an eye-0 slot.
    pub paired: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeChoice {
    Direct(usize),
    Previous(usize),
    Buffered(usize),
    Wait,
}

/// Choose which slot `take()` submits from the capture ring.
pub fn pick_take_slot(
    metas: &[SlotMeta],
    origin: u64,
    last: u64,
    finished_only: bool,
    finished_buffer: bool,
    completed: Option<u64>,
) -> TakeChoice {
    let valid = |m: &SlotMeta| m.ready && m.serial != 0 && (m.origin == origin || m.origin == 0);
    let mut newest: Option<(usize, u64)> = None;
    for (i, m) in metas.iter().enumerate() {
        if valid(m) && newest.is_none_or(|(_, s)| m.serial > s) {
            newest = Some((i, m.serial));
        }
    }
    let Some((newest_idx, newest_serial)) = newest else {
        return TakeChoice::Wait;
    };
    if !finished_only {
        return TakeChoice::Direct(newest_idx);
    }
    let Some(completed) = completed else {
        return TakeChoice::Direct(newest_idx);
    };
    if completed == u64::MAX {
        return TakeChoice::Wait;
    }
    let newest_meta = metas[newest_idx];
    let running = newest_serial != last && completed < newest_meta.capture_fence;
    if running {
        let mut best_done: Option<(usize, u64)> = None;
        for (i, m) in metas.iter().enumerate() {
            if valid(m)
                && m.serial > last
                && completed >= m.capture_fence
                && best_done.is_none_or(|(_, s)| m.serial > s)
            {
                best_done = Some((i, m.serial));
            }
        }
        return match best_done {
            Some((idx, _)) => TakeChoice::Previous(idx),
            None => TakeChoice::Wait,
        };
    }
    if finished_buffer {
        let mut buffered: Option<(usize, u64)> = None;
        for (i, m) in metas.iter().enumerate() {
            if valid(m)
                && m.serial > last
                && m.serial < newest_serial
                && completed >= m.capture_fence
                && buffered.is_none_or(|(_, s)| m.serial > s)
            {
                buffered = Some((i, m.serial));
            }
        }
        if let Some((idx, _)) = buffered {
            return TakeChoice::Buffered(idx);
        }
    }
    TakeChoice::Direct(newest_idx)
}

/// Choose which slot a producer write (`begin_snapshot` or `take_eye_slot`) overwrites next.
/// Preserves the newest frame and the ready/oldest unsubmitted frontier on the runtime's own queue.
pub fn pick_evict_slot(
    metas: &[SlotMeta],
    origin: u64,
    last: u64,
    own: bool,
    completed: Option<u64>,
    cursor: usize,
) -> Option<usize> {
    let n = metas.len();
    if n == 0 {
        return None;
    }
    let same_origin = |m: &SlotMeta| m.origin == origin || m.origin == 0 || origin == 0;
    let mut newest_serial = 0u64;
    let mut ready_frontier = 0u64;
    let mut oldest_unsubmitted = 0u64;
    let gpu_done = |m: &SlotMeta| completed.is_some_and(|g| g != u64::MAX && g >= m.capture_fence);
    for m in metas {
        if m.serial != 0 && same_origin(m) {
            if m.serial > newest_serial {
                newest_serial = m.serial;
            }
            if own && m.serial > last {
                if gpu_done(m) && m.serial > ready_frontier {
                    ready_frontier = m.serial;
                }
                if oldest_unsubmitted == 0 || m.serial < oldest_unsubmitted {
                    oldest_unsubmitted = m.serial;
                }
            }
        }
    }
    let protected_frontier = if own {
        if ready_frontier != 0 {
            ready_frontier
        } else {
            oldest_unsubmitted
        }
    } else {
        0
    };

    let mut best_tier0: Option<(usize, bool)> = None;
    let mut best_tier1: Option<(usize, u64)> = None;
    let mut best_tier2: Option<(usize, u64)> = None;
    let mut best_tier3: Option<usize> = None;

    for step in 1..=n {
        let idx = (cursor + step) % n;
        let m = metas[idx];
        if m.busy {
            continue;
        }
        if newest_serial != 0 && m.serial == newest_serial && same_origin(&m) {
            continue;
        }
        let is_empty = m.serial == 0;
        let stale_origin = !is_empty && !same_origin(&m);
        let already_submitted = !is_empty && m.serial <= last;
        let orphaned = !is_empty && !m.paired;
        if is_empty || stale_origin || already_submitted || orphaned {
            if best_tier0.is_none() || (is_empty && !best_tier0.unwrap().1) {
                best_tier0 = Some((idx, is_empty));
                if is_empty {
                    break;
                }
            }
            continue;
        }
        if own && ready_frontier != 0 && m.serial < ready_frontier {
            if best_tier1.is_none_or(|(_, s)| m.serial < s) {
                best_tier1 = Some((idx, m.serial));
            }
            continue;
        }
        if m.serial != protected_frontier {
            if best_tier2.is_none_or(|(_, s)| m.serial < s) {
                best_tier2 = Some((idx, m.serial));
            }
            continue;
        }
        if !own && best_tier3.is_none() {
            best_tier3 = Some(idx);
        }
    }

    best_tier0
        .map(|(i, _)| i)
        .or_else(|| best_tier1.map(|(i, _)| i))
        .or_else(|| best_tier2.map(|(i, _)| i))
        .or(best_tier3)
}

#[cfg(test)]
mod tests {
    //! The release's order: the fence's event is closed before the submission's events, the fence after them.
    use super::*;

    fn slot(serial: u64, fence: u64) -> SlotMeta {
        SlotMeta {
            serial,
            origin: 1,
            capture_fence: fence,
            ready: serial != 0,
            busy: false,
            paired: true,
        }
    }

    #[test]
    fn released_in_the_managers_order() {
        let mut ring = CaptureRing::EMPTY;
        // SAFETY: a plain event of the test's.
        ring.fence_event = unsafe { windows_sys::Win32::System::Threading::CreateEventW(core::ptr::null(), 0, 0, core::ptr::null()) };
        ring.fence_value = 9;
        ring.allocator_index = 2;
        assert!(!ring.fence_event.is_null());
        let event = ring.fence_event;
        let mut between = 0;
        ring.release(|| {
            let mut flags = 0u32;
            // SAFETY: a query of a handle value; a closed one fails.
            let open = unsafe { windows_sys::Win32::Foundation::GetHandleInformation(event, &mut flags) } != 0;
            assert!(!open, "the fence's event closed first");
            between += 1;
        });
        assert_eq!(between, 1);
        assert!(ring.fence_event.is_null() && ring.fence.is_null() && ring.lists.iter().all(|l| l.is_null()));
        assert_eq!((ring.fence_value, ring.allocator_index), (9, 2));
    }

    #[test]
    fn five_slot_ring_sustains_full_rate_under_three_frame_gpu_queue() {
        let mut ring = [SlotMeta::default(); CAPTURE_SLOTS];
        let mut cursor = 0usize;
        let mut last_submitted = 0u64;
        let mut submitted_serials = Vec::new();

        let mut next_cap_ms = 0.0f64;
        let mut next_xr_ms = 5.0f64;
        let mut serial = 0u64;
        let mut completions: Vec<(f64, u64)> = Vec::new();
        let gpu_q_ms = 32.0f64;
        let frame_dt = 1000.0 / 79.5;
        let display_dt = 1000.0 / 90.0;

        while next_cap_ms < 2000.0 {
            if next_cap_ms <= next_xr_ms {
                let t = next_cap_ms;
                let completed = completions
                    .iter()
                    .filter(|&&(done_t, _)| done_t <= t)
                    .map(|&(_, f)| f)
                    .max()
                    .unwrap_or(0);
                let victim = pick_evict_slot(&ring, 1, last_submitted, true, Some(completed), cursor)
                    .expect("5-slot ring must always have an evictable slot at 2.5-3 frame queue depth");
                serial += 1;
                ring[victim] = slot(serial, serial);
                cursor = victim;
                completions.push((t + gpu_q_ms, serial));
                next_cap_ms += frame_dt;
            } else {
                let t = next_xr_ms;
                let completed = completions
                    .iter()
                    .filter(|&&(done_t, _)| done_t <= t)
                    .map(|&(_, f)| f)
                    .max()
                    .unwrap_or(0);
                match pick_take_slot(&ring, 1, last_submitted, true, false, Some(completed)) {
                    TakeChoice::Direct(i) | TakeChoice::Previous(i) | TakeChoice::Buffered(i) => {
                        let s = ring[i].serial;
                        if s > last_submitted {
                            last_submitted = s;
                            submitted_serials.push(s);
                        }
                    }
                    TakeChoice::Wait => {}
                }
                next_xr_ms += display_dt;
            }
        }
        let expected_min = (serial as f64 * 0.94) as usize;
        assert!(
            submitted_serials.len() >= expected_min,
            "submitted {} of {} produced frames (expected >= {})",
            submitted_serials.len(),
            serial,
            expected_min
        );
    }

    #[test]
    fn finished_only_picks_newest_completed_and_waits_when_already_submitted() {
        let mut ring = [SlotMeta::default(); CAPTURE_SLOTS];
        ring[0] = slot(10, 10);
        ring[1] = slot(11, 11);
        ring[2] = slot(12, 12);
        ring[3] = slot(13, 13);
        assert_eq!(pick_take_slot(&ring, 1, 9, true, false, Some(11)), TakeChoice::Previous(1));
        assert_eq!(pick_take_slot(&ring, 1, 11, true, false, Some(11)), TakeChoice::Wait);
        assert_eq!(pick_take_slot(&ring, 1, 11, true, false, Some(13)), TakeChoice::Direct(3));
        assert_eq!(pick_take_slot(&ring, 1, 11, true, true, Some(13)), TakeChoice::Buffered(2));
    }

    #[test]
    fn evict_prefers_submitted_and_never_drops_protected_frontier() {
        let mut ring = [SlotMeta::default(); CAPTURE_SLOTS];
        ring[0] = slot(10, 10);
        ring[1] = slot(11, 11);
        ring[2] = slot(12, 12);
        ring[3] = slot(13, 13);
        ring[4] = slot(14, 14);
        assert_eq!(pick_evict_slot(&ring, 1, 10, true, Some(11), 4), Some(0));
        ring[0].busy = true;
        assert_eq!(pick_evict_slot(&ring, 1, 10, true, Some(11), 4), Some(2));
    }
}
