//! Engine single pass' rules (engine_single_pass.rs, which needs the plugin's exports): where a constant buffer slot
//! sits in the engine's binding layout, and which stages are recorded once -- learned, banned, revalidated.
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

pub const STAGES: usize = 1024;

/// Clean frames a stage needs before it is broadcast.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassLearnFrames: AtomicU32 = AtomicU32::new(60);
/// Every this many frames one frame records everything twice and checks the pairs again (0: never).
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassRevalidate: AtomicU32 = AtomicU32::new(900);
/// Frames a stage stays recorded twice after a difference.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassBanFrames: AtomicU32 = AtomicU32::new(1800);
/// A fault on purpose: the next pair of records of this stage (its number and 1) is taken for one that differs, once.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassFault: AtomicU32 = AtomicU32::new(0);
/// [0] chunks broadcast, [1] chunks learned (recorded twice), [2] right switches swallowed, [3] right records
/// skipped, [4] right camera tables made, [5] heap changes under them, [6] broadcast draws as one view-instanced draw,
/// [7] broadcast draws sent twice, [8] hazards in a broadcast (dispatch, indirect, clear: the stage banned), [9] stage
/// bans, [10] learned records with another draw count, [11] learned records with another draw, [12] camera bindings
/// captured, [13] camera tables bound without the captured camera, [14] revalidation frames, [15] broadcast lists
/// given back their state.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassCounts: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Per stage (0..1023): 0 unknown, 1 learning, 2 broadcast, 3 banned -- the state the last chunk of the stage saw.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassStages: [AtomicU32; STAGES] = [const { AtomicU32::new(0) }; STAGES];

/// Per stage: why its eyes' records differed -- bit 12 a right draw the left record does not have (what decides),
/// bit 30 a hazard inside a broadcast, bit 31 another draw count; bits 0..11 (reports only) a right draw differing from
/// its POSITIONAL left partner for single_pass.rs' mismatch reason i (0 pipeline, 1 arguments, 2 root/tables/topology,
/// 3 index or vertex buffers, 4 stencil, 5 viewport, 6 scissor, 8 blend factor) -- stages sorted per eye differ there.
#[no_mangle]
pub static CyberpunkVR_EngineSinglePassStageWhy: [AtomicU32; STAGES] = [const { AtomicU32::new(0) }; STAGES];
/// Records why the stage differed (see CyberpunkVR_EngineSinglePassStageWhy).
pub fn note_why(stage: u32, bit: u32) {
    if let Some(w) = CyberpunkVR_EngineSinglePassStageWhy.get(stage as usize) {
        w.fetch_or(1 << bit, Relaxed);
    }
}

/// The stages' names, as the renderer named them when it numbered them (scene_velocity.rs' stage constructor detour).
static NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
pub fn name_stage(stage: u32, name: &[u8]) {
    if stage as usize >= STAGES {
        return;
    }
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if names.len() <= stage as usize {
        names.resize(stage as usize + 1, String::new());
    }
    names[stage as usize] = String::from_utf8_lossy(name).trim_start_matches("renderstage_").to_string();
}
/// "stage" or "stage (name)".
pub fn stage_label(stage: u32) -> String {
    let names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    match names.get(stage as usize) {
        Some(n) if !n.is_empty() => format!("{stage} ({n})"),
        _ => stage.to_string(),
    }
}

pub const C_BROADCAST: usize = 0;
pub const C_LEARNED: usize = 1;
pub const C_SWALLOWED: usize = 2;
pub const C_SKIPPED: usize = 3;
pub const C_RIGHT_TABLES: usize = 4;
pub const C_HEAP: usize = 5;
pub const C_TWIN: usize = 6;
pub const C_TWICE: usize = 7;
pub const C_HAZARD: usize = 8;
pub const C_BAN: usize = 9;
pub const C_COUNT_DIFF: usize = 10;
pub const C_DRAW_DIFF: usize = 11;
pub const C_CAPTURED: usize = 12;
pub const C_NO_CAMERA: usize = 13;
pub const C_REVALIDATE: usize = 14;
pub const C_RESTORED: usize = 15;

thread_local! {
    static DRAW_COUNT_BATCH: core::cell::Cell<(u32, u32)> = const { core::cell::Cell::new((0, 0)) };
}

pub fn count(i: usize) {
    if i == C_TWIN || i == C_TWICE {
        let (mut twin, mut twice) = DRAW_COUNT_BATCH.get();
        if i == C_TWIN {
            twin += 1;
            if twin >= 64 {
                CyberpunkVR_EngineSinglePassCounts[C_TWIN].fetch_add(twin as u64, Relaxed);
                twin = 0;
            }
        } else {
            twice += 1;
            if twice >= 64 {
                CyberpunkVR_EngineSinglePassCounts[C_TWICE].fetch_add(twice as u64, Relaxed);
                twice = 0;
            }
        }
        DRAW_COUNT_BATCH.set((twin, twice));
        return;
    }
    CyberpunkVR_EngineSinglePassCounts[i].fetch_add(1, Relaxed);
}

/// Flushes this thread's batched broadcast draw counts into the exported counters (called at chunk end).
pub fn flush_counts() {
    let (twin, twice) = DRAW_COUNT_BATCH.replace((0, 0));
    if twin != 0 {
        CyberpunkVR_EngineSinglePassCounts[C_TWIN].fetch_add(twin as u64, Relaxed);
    }
    if twice != 0 {
        CyberpunkVR_EngineSinglePassCounts[C_TWICE].fetch_add(twice as u64, Relaxed);
    }
}

// ---- the stages

struct Stage {
    /// Last frame the stage was seen, its clean frames in a row, the frame its ban ends.
    seen: AtomicU64,
    clean: AtomicU32,
    banned_until: AtomicU64,
}
static STAGE_TABLE: [Stage; STAGES] = [const { Stage { seen: AtomicU64::new(u64::MAX), clean: AtomicU32::new(0), banned_until: AtomicU64::new(0) } }; STAGES];

/// The next one of these frames that is passed over, and how many in a row were.
static POSTPONED: AtomicU64 = AtomicU64::new(u64::MAX);
static POSTPONED_TIMES: AtomicU32 = AtomicU32::new(0);
/// One in so many comes nevertheless.
const POSTPONED_MOST: u32 = 20;
/// A frame on which every chunk is recorded twice and its pairs checked.
pub fn revalidation(now: u64) -> bool {
    let every = CyberpunkVR_EngineSinglePassRevalidate.load(Relaxed) as u64;
    every != 0 && now % every == 0 && POSTPONED.load(Relaxed) != now
}
/// In frame `now` something is drawn that such a frame would show otherwise (virtual_geometry/groups/giant.rs): the next one is
/// passed over, said well before it begins, for all of its threads to see the same.
pub fn postpone(now: u64) {
    let every = CyberpunkVR_EngineSinglePassRevalidate.load(Relaxed) as u64;
    if every < 8 {
        return;
    }
    let next = (now / every + 1) * every;
    let was = POSTPONED.load(Relaxed);
    if was == next || next - now < 4 {
        return;
    }
    let times = if was.wrapping_add(every) == next { POSTPONED_TIMES.load(Relaxed) + 1 } else { 1 };
    if times <= POSTPONED_MOST && POSTPONED.compare_exchange(was, next, Relaxed, Relaxed).is_ok() {
        POSTPONED_TIMES.store(times, Relaxed);
    }
}
/// Whether the stage's chunks are recorded once on this frame (its state published either way).
pub fn eligible(stage: u32, now: u64) -> bool {
    let Some(s) = STAGE_TABLE.get(stage as usize) else { return false };
    if now < s.banned_until.load(Relaxed) {
        CyberpunkVR_EngineSinglePassStages[stage as usize].store(3, Relaxed);
        return false;
    }
    let learned = s.clean.load(Relaxed) >= CyberpunkVR_EngineSinglePassLearnFrames.load(Relaxed);
    // a revalidation frame records a learned stage twice without making it "learning" in the published state
    CyberpunkVR_EngineSinglePassStages[stage as usize].store(if learned { 2 } else { 1 }, Relaxed);
    learned && !revalidation(now)
}
/// Whether the stage is banned on this frame.
pub fn banned(stage: u32, now: u64) -> bool {
    STAGE_TABLE.get(stage as usize).is_some_and(|s| now < s.banned_until.load(Relaxed))
}
/// A learned chunk of the stage ended clean or not; returns true when this difference started a ban.
pub fn learned(stage: u32, now: u64, clean: bool) -> bool {
    let Some(s) = STAGE_TABLE.get(stage as usize) else { return false };
    let clean = clean && CyberpunkVR_EngineSinglePassFault.compare_exchange(stage + 1, 0, Relaxed, Relaxed).is_err();
    if !clean {
        let until = now + CyberpunkVR_EngineSinglePassBanFrames.load(Relaxed) as u64;
        let started = s.banned_until.swap(until, Relaxed) <= now;
        if started {
            count(C_BAN);
        }
        s.clean.store(0, Relaxed);
        return started;
    }
    // one clean frame per frame the stage is seen in
    if s.seen.swap(now, Relaxed) != now {
        s.clean.fetch_add(1, Relaxed);
    }
    false
}

// ---- the binding layout (2.5's sub_140336D3C)

/// A constant buffer slot's place in the binding layout: its table, the table's root parameter, the descriptor index
/// of the slot and whether the table is a compute one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Located {
    pub table: u32,
    pub parameter: u32,
    pub index: u32,
    pub compute: bool,
}
/// # Safety
/// `layout` is the engine's binding layout (at least 1219 bytes).
pub unsafe fn locate(layout: *const u8, stage: u32, slot: u32) -> Option<Located> {
    if stage >= 4 || slot >= 14 {
        return None;
    }
    // SAFETY (whole body): inside the layout as the caller vouches -- the constant buffers' slot map (14 slots of 2
    // bytes per stage at +1107) and the 16-byte table entries at +56.
    unsafe {
        let t = *layout.add(1107 + 28 * stage as usize + 2 * slot as usize);
        if t == 0xFF || t >= 64 {
            return None;
        }
        let entry = layout.add(56 + 16 * t as usize);
        let first = core::ptr::read_unaligned(entry.add(4) as *const u32);
        let register = core::ptr::read_unaligned(entry.add(8) as *const u16) as u32;
        Some(Located {
            table: t as u32,
            parameter: *entry.add(14) as u32,
            index: (slot + first).wrapping_sub(register),
            compute: *entry.add(13) == 2,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout with one constant-buffer table for stage 0 (b0..b3 at descriptor 10, root parameter 0) and one for
    /// stage 1 (b0..b3 at 20, parameter 18, compute).
    fn layout() -> Vec<u8> {
        let mut l = vec![0xFFu8; 2600];
        for t in 0..2usize {
            let e = 56 + 16 * t;
            l[e..e + 16].fill(0);
            l[e + 4..e + 8].copy_from_slice(&(10u32 + 10 * t as u32).to_le_bytes());
            l[e + 8..e + 10].copy_from_slice(&0u16.to_le_bytes());
            l[e + 10..e + 12].copy_from_slice(&4u16.to_le_bytes());
            l[e + 13] = if t == 1 { 2 } else { 0 };
            l[e + 14] = if t == 1 { 18 } else { 0 };
            for slot in 0..4 {
                l[1107 + 28 * t + 2 * slot] = t as u8;
            }
        }
        l
    }
    #[test]
    fn a_slot_is_found_as_the_binder_finds_it() {
        let l = layout();
        // SAFETY: a buffer of the layout's size.
        let a = unsafe { locate(l.as_ptr(), 0, 1) }.unwrap();
        assert_eq!(a, Located { table: 0, parameter: 0, index: 11, compute: false });
        // SAFETY: as above.
        let b = unsafe { locate(l.as_ptr(), 1, 3) }.unwrap();
        assert_eq!(b, Located { table: 1, parameter: 18, index: 23, compute: true });
        // a slot the stage's tables do not hold, a stage and a slot out of range
        // SAFETY: as above.
        unsafe {
            assert!(locate(l.as_ptr(), 0, 5).is_none());
            assert!(locate(l.as_ptr(), 4, 0).is_none());
            assert!(locate(l.as_ptr(), 0, 14).is_none());
        }
    }
    #[test]
    fn a_stage_is_broadcast_after_its_clean_frames_and_banned_on_a_difference() {
        CyberpunkVR_EngineSinglePassLearnFrames.store(3, Relaxed);
        CyberpunkVR_EngineSinglePassRevalidate.store(0, Relaxed);
        CyberpunkVR_EngineSinglePassBanFrames.store(10, Relaxed);
        let stage = 700;
        for now in 1..=3u64 {
            assert!(!eligible(stage, now));
            learned(stage, now, true);
            learned(stage, now, true); // a second chunk of the same frame counts once
        }
        assert!(eligible(stage, 4));
        assert!(learned(stage, 4, false));
        assert!(!learned(stage, 5, false)); // still banned: no new ban
        assert!(banned(stage, 5));
        assert!(!eligible(stage, 14));
        for now in 15..=17u64 {
            learned(stage, now, true);
        }
        assert!(eligible(stage, 18));
        assert!(!eligible(5000, 18));
        // a revalidation frame records everything twice
        CyberpunkVR_EngineSinglePassRevalidate.store(9, Relaxed);
        assert!(!eligible(stage, 18));
        assert!(eligible(stage, 19));
        // passed over while somebody asks for that in time, but not for ever
        postpone(24);
        assert!(revalidation(27), "too late for it");
        let mut came = Vec::new();
        for now in 28..28 + 9 * 60 {
            if revalidation(now) {
                came.push(now);
            }
            postpone(now);
        }
        assert_eq!(came, [36 + 9 * 20, 36 + 9 * 41], "one in twenty-one");
        CyberpunkVR_EngineSinglePassRevalidate.store(0, Relaxed);
        // a pair of its own is spoilt on purpose, once
        CyberpunkVR_EngineSinglePassFault.store(stage + 1, Relaxed);
        assert!(!learned(stage + 1, 20, true) && eligible(stage, 20));
        assert!(learned(stage, 20, true) && banned(stage, 21));
        assert!(!learned(stage, 40, true) && !banned(stage, 40), "once");
    }
    #[test]
    fn draw_count_batching_flushes_at_64_and_on_flush_counts() {
        flush_counts();
        let twin0 = CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed);
        let twice0 = CyberpunkVR_EngineSinglePassCounts[C_TWICE].load(Relaxed);
        for _ in 0..63 {
            count(C_TWIN);
        }
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed), twin0);
        count(C_TWIN);
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed), twin0 + 64);
        for _ in 0..7 {
            count(C_TWIN);
        }
        for _ in 0..5 {
            count(C_TWICE);
        }
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed), twin0 + 64);
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWICE].load(Relaxed), twice0);
        flush_counts();
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed), twin0 + 71);
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWICE].load(Relaxed), twice0 + 5);
        flush_counts();
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWIN].load(Relaxed), twin0 + 71);
        assert_eq!(CyberpunkVR_EngineSinglePassCounts[C_TWICE].load(Relaxed), twice0 + 5);
    }
}
