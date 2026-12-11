//! Another mod's workspot scene taken as the port's own cutscenes are (VRSetSceneOwnsCamera): the view takes the heading
//! the mod writes on the player's camera, as a quest scene's animated camera turns it. The flag, its comfort choice, a
//! set's generation and the tracking origin it was set on are one word, so the camera thread never reads them
//! half-updated, and a stale drop can never take a newer set (each set has its own generation).

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

const ON: u64 = 1 << 63;
const COMFORT: u64 = 1 << 62;
const GEN_SHIFT: u32 = 32;
const GEN: u64 = 0x3FFF_FFFF; // 30 bits, between COMFORT and the origin
const ORIGIN: u64 = 0xFFFF_FFFF;

/// The word for a flag set (or cleared: 0) on this tracking origin, as set number `generation`.
pub fn pack(on: bool, comfort: bool, generation: u64, origin: u64) -> u64 {
    if !on {
        return 0;
    }
    ON | if comfort { COMFORT } else { 0 } | (generation & GEN) << GEN_SHIFT | (origin & ORIGIN)
}

/// The word read on a frame -> (the scene owns the camera, its turn goes through the comfort filter). A flag outlives
/// neither the workspot nor the origin it was set on: read outside either it is not held (and the caller clears it).
pub fn read(word: u64, in_workspot: bool, origin: u64) -> (bool, bool) {
    let held = word & ON != 0 && in_workspot && word & ORIGIN == origin & ORIGIN;
    (held, held && word & COMFORT != 0)
}

/// The word is set but no longer held on this frame: the caller drops it.
pub fn stale(word: u64, in_workspot: bool, origin: u64) -> bool {
    word != 0 && !read(word, in_workspot, origin).0
}

/// This frame's answer from the shared word, dropping it when stale -> (owns, comfort, dropped). The drop only takes the
/// word it judged, so a set that lands in between (a new generation) survives.
pub fn take(flag: &AtomicU64, in_workspot: bool, origin: u64) -> (bool, bool, bool) {
    let word = flag.load(Relaxed);
    if stale(word, in_workspot, origin) {
        let dropped = flag.compare_exchange(word, 0, Relaxed, Relaxed).is_ok();
        return (false, false, dropped);
    }
    let (owns, comfort) = read(word, in_workspot, origin);
    (owns, comfort, false)
}

#[cfg(test)]
mod tests {
    use super::{pack, read, stale, take};
    use crate::frames::use_native_main_heading;
    use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const ORIGIN: u64 = 0x1_0000_0007;

    #[test]
    fn a_held_flag_takes_the_native_heading_at_tier_1() {
        let (owns, _) = read(pack(true, false, 1, ORIGIN), true, ORIGIN);
        assert!(owns);
        assert!(use_native_main_heading(false, 1, false, false, owns));
        assert!(!use_native_main_heading(false, 1, false, false, false));
        assert!(!use_native_main_heading(false, 1, true, false, owns), "a device camera keeps its own");
        assert!(!use_native_main_heading(false, 1, false, true, owns), "a braindance keeps its own");
    }

    #[test]
    fn the_flag_is_not_held_outside_a_workspot() {
        let w = pack(true, true, 1, ORIGIN);
        assert_eq!(read(w, false, ORIGIN), (false, false));
        assert!(stale(w, false, ORIGIN));
    }

    #[test]
    fn an_origin_change_drops_the_flag() {
        let w = pack(true, true, 1, ORIGIN);
        assert_eq!(read(w, true, ORIGIN + 1), (false, false));
        assert!(stale(w, true, ORIGIN + 1));
        assert!(!stale(w, true, ORIGIN));
    }

    #[test]
    fn comfort_only_with_the_flag_held() {
        assert_eq!(read(pack(true, true, 1, ORIGIN), true, ORIGIN), (true, true));
        assert_eq!(read(pack(true, false, 1, ORIGIN), true, ORIGIN), (true, false));
        assert_eq!(read(pack(true, true, 1, ORIGIN), false, ORIGIN), (false, false), "not held, no comfort");
        assert_eq!(pack(false, true, 1, ORIGIN), 0, "cleared is the empty word");
        assert!(!stale(0, false, ORIGIN));
    }

    #[test]
    fn a_stale_flag_is_dropped_on_its_first_read() {
        let flag = AtomicU64::new(pack(true, true, 1, ORIGIN));
        assert_eq!(take(&flag, true, ORIGIN), (true, true, false));
        assert_eq!(take(&flag, false, ORIGIN), (false, false, true), "the workspot ended");
        assert_eq!(flag.load(Relaxed), 0);
        assert_eq!(take(&flag, true, ORIGIN), (false, false, false), "stays dropped back in a workspot");
    }

    #[test]
    fn a_drop_never_takes_a_newer_set() {
        // The reader judged set 1 stale; a new set (2) on the same origin lands before its drop.
        let flag = AtomicU64::new(pack(true, true, 1, ORIGIN));
        let judged = flag.load(Relaxed);
        flag.store(pack(true, true, 2, ORIGIN), Relaxed);
        assert!(flag.compare_exchange(judged, 0, Relaxed, Relaxed).is_err());
        assert_eq!(take(&flag, true, ORIGIN), (true, true, false), "the new set survives");
        assert_ne!(pack(true, true, 1, ORIGIN), pack(true, true, 2, ORIGIN));
    }
}
