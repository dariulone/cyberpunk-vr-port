//! The chunks seen by the main view and their LOD chains: found without a lock by the recording threads.

use super::engine::{self, Chunk, BINDING_BYTES};
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

/// One level: a range of the index pool and how far it is from the engine's own chunk, in mesh units.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Level {
    pub first: u32,
    pub count: u32,
    pub error: f32,
}

/// The vertices a joint moves (tools/virtual_geometry/include/vg_lod_chain.h).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Joint {
    pub joint: u32,
    pub center: [f32; 3],
    pub radius: f32,
}
/// A chunk's tree of clusters in the pool (tools/virtual_geometry/include/vg_hierarchy.h): the bytes its lists begin at,
/// from the pool's beginning.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: u32,
    pub clusters: u32,
    pub members: u32,
    /// Where its pages begin (pages.rs), and the bytes of a vertex in them.
    pub pages: u32,
    pub vertex: u32,
    pub roots: u32,
    pub cluster_count: u32,
    /// Of the clusters, the chunk's own list in rows.
    pub rows: u32,
    /// The least error anything coarser than those has (infinite: there is none), and where all of it is, in mesh units.
    pub finest: f32,
    pub center: [f32; 3],
    pub radius: f32,
}
/// A cluster's words as the GPU has them (vg_group_cut.hlsl `PLACE`): where in the pages it is, its indices, its vertices.
pub fn put_in_pages(cluster: &mut [u32; 12], at: u32, vertices: u32) {
    cluster[9] = at;
    cluster[10] |= vertices << 16;
}
impl Tree {
    /// Of its nodes and clusters as the builder and the GPU have them (tools/virtual_geometry/include/vg_hierarchy.h).
    pub fn measured(mut self, nodes: &[[u32; 8]], clusters: &[[u32; 12]]) -> Self {
        let f = |w: u32| f32::from_bits(w);
        self.finest = clusters.iter().map(|c| f(c[8])).filter(|e| *e >= 0.0).fold(f32::INFINITY, f32::min);
        if let Some(first) = nodes.first() {
            self.center = core::array::from_fn(|i| f(first[i]));
            self.radius = nodes[..(self.roots as usize).min(nodes.len())].iter().map(|n| (0..3).map(|i| (f(n[i]) - self.center[i]).powi(2)).sum::<f32>().sqrt() + f(n[3])).fold(0.0, f32::max);
        }
        self
    }
}
/// Where the chunk's vertices are, in mesh units: a box, and for a skeleton its joints' spheres.
#[derive(Debug)]
pub struct Bounds {
    pub center: [f32; 3],
    pub half: [f32; 3],
    pub joints: Vec<Joint>,
    /// The matrices a pose needs for them: the highest joint and one.
    pub pose: usize,
}

// Absent (no entry) -> BUILDING -> UPLOADING -> RESIDENT -> RETIRING -> FREE; see life.rs for who may take which step.
/// Asked for: read back, simplified.
pub const BUILDING: u32 = 0;
/// Its index lists are in the pool and the GPU has finished writing them.
pub const RESIDENT: u32 = 1;
/// No levels to draw (perhaps bounds to leave it out by).
pub const NOTHING: u32 = 2;
/// Nobody reads its range any more; asked for again when it is drawn.
pub const FREE: u32 = 3;
/// Its index lists are on their way into the pool.
pub const UPLOADING: u32 = 4;
/// No frame from `until` on draws it; lists and queues may still read it.
pub const RETIRING: u32 = 5;
/// It could not be made (no memory, no room in the pool): tried again after `until`.
pub const FAILED: u32 = 6;
/// Given up before it was used: the mode was left, the mesh is gone, the device is another.
pub const CANCELLED: u32 = 7;

/// What a choice reads comes first, in two cache lines.
#[repr(C, align(64))]
pub struct Entry {
    pub state: AtomicU32,
    /// The first level's error (as bits; infinite without levels): most instances are nearer than anything it allows.
    pub finest: AtomicU32,
    /// The frames that draw it: [from, until).
    pub from: AtomicU64,
    pub until: AtomicU64,
    /// How far the vertex shader may move a vertex beyond the bounds, in metres.
    pub loose: f32,
    /// The first frame that draws it as the engine does, whatever its contract says: a draw of it did not go as planned.
    pub broken: AtomicU64,
    pub indices: u32,
    pub index_buffer: u32,
    pub index_offset: u32,
    pub mesh: usize,
    pub sub: u16,
    pub factory: u8,
    pub flags: u8,
    pub lod_mask: u8,
    pub bounds: OnceLock<Bounds>,
    pub levels: OnceLock<Vec<Level>>,
    pub used: AtomicU64,
    /// Its range of the index pool, in indices, and where on the GPU that pool begins.
    pub range: OnceLock<(u32, u32)>,
    pub pool: AtomicU64,
    /// Stream offsets, quantization and buffer as the chain was built for them.
    pub binding: [u8; BINDING_BYTES],
    /// It is asked for its tree (`Chunk::tree`), which this is.
    pub is_tree: bool,
    pub tree: OnceLock<Tree>,
    /// Its pages: given back with the entry.
    pub pages: OnceLock<crate::virtual_geometry::pages::Place>,
    /// Command lists of mode 7 that name its range: it is not given back before they are reset.
    pub readers: AtomicU32,
    /// What it is drawn from instead, of any number of triangles (groups/giant.rs `known`); 0: its tree.
    pub large: AtomicU32,
    /// The device's epoch it was asked for in.
    pub device: u64,
    /// Why it has no levels (`REASON_*`).
    pub reason: AtomicU32,
    /// With the check on: the engine stages that drew it, and how often each level was chosen.
    pub stages: AtomicU64,
    pub choices: [AtomicU32; 16],
}
pub const REASON_NONE: u32 = 0;
pub const REASON_NO_GAIN: u32 = 1;
pub const REASON_INPUT: u32 = 2;
pub const REASON_COUNT: u32 = 3;
pub const REASON_BUFFER: u32 = 4;
impl Entry {
    pub fn nothing(&self, reason: u32) {
        self.reason.store(reason, Relaxed);
        self.state.store(NOTHING, Release);
    }
    /// It was not made: asked for again from `until` on.
    pub fn give_up(&self, state: u32, until: u64) {
        self.until.store(until, Relaxed);
        self.state.store(state, Release);
    }
    #[inline]
    /// What a frame draws it with: its bounds and its levels (none when the engine's own list is all there is).
    pub fn drawn_in(&self, frame: u64) -> Option<(&Bounds, &[Level])> {
        let state = self.state.load(Acquire);
        if !matches!(state, RESIDENT | RETIRING | NOTHING) || self.from.load(Relaxed) > frame || frame >= self.until.load(Relaxed) {
            return None;
        }
        self.bounds.get().map(|b| (b, self.levels.get().map_or(&[][..], Vec::as_slice)))
    }
    /// What mode 7 draws it by in a frame.
    #[inline]
    pub fn tree_in(&self, frame: u64) -> Option<&Tree> {
        let state = self.state.load(Acquire);
        (matches!(state, RESIDENT | RETIRING) && self.from.load(Relaxed) <= frame && frame < self.until.load(Relaxed)).then(|| self.tree.get()).flatten()
    }
    /// It is no use to wait for it: given up, or gone.
    #[inline]
    pub fn over(&self, frame: u64) -> bool {
        matches!(self.state.load(Acquire), FREE | FAILED | CANCELLED) || frame >= self.until.load(Relaxed)
    }
    #[inline]
    fn same_chunk(&self, c: &Chunk) -> bool {
        self.is_tree == c.tree && self.mesh == c.mesh && self.sub == c.sub && self.indices == c.indices && self.index_buffer == c.index_buffer && self.index_offset == c.index_offset
    }
    /// The chunk still is what the chain was built from.
    #[inline]
    unsafe fn matches(&self, binding: *const u8) -> bool {
        // offsets and quantization (28..80), layout and buffer handle (112..120)
        let same = |a: usize, b: usize| core::slice::from_raw_parts(binding.add(a), b - a) == &self.binding[a..b];
        same(28, 80) && same(112, 120)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_record_is_found_again_until_it_changes() {
        #[repr(align(64))]
        struct Record([u64; 8]);
        let entry: &'static Entry = Box::leak(Box::new(Entry::for_test(2)));
        let mut r = Record([0, 7, 0, 0, 36, 0, 0, 0]);
        let at = |r: &Record| r.0.as_ptr().cast::<u8>();
        // SAFETY: this test's records.
        unsafe {
            assert!(seen(at(&r), 5).is_none(), "not looked up yet");
            note(at(&r), 5, Some(entry));
            assert!(seen(at(&r), 5).is_some_and(|e| e.is_some_and(|e| core::ptr::eq(e, entry))));
            assert!(seen(at(&r), 6).is_none(), "every frame looks itself");
            r.0[4] = 72;
            assert!(seen(at(&r), 5).is_none(), "another index count");
            note(at(&r), 5, None);
            assert!(seen(at(&r), 5).is_none(), "the frame's first answer stays");
            note(at(&r), 6, None);
            assert!(seen(at(&r), 6).is_some_and(|e| e.is_none()));
        }
    }
}
#[cfg(test)]
impl Entry {
    pub fn for_test(factory: u8) -> Self {
        Entry {
            mesh: 0, sub: 0, indices: 0, index_buffer: 0, index_offset: 0, binding: [0; BINDING_BYTES], loose: loose(factory), broken: AtomicU64::new(u64::MAX), device: 0, bounds: OnceLock::new(),
            factory, flags: 0, lod_mask: 1, finest: AtomicU32::new(0), state: AtomicU32::new(RESIDENT), from: AtomicU64::new(0), until: AtomicU64::new(u64::MAX), used: AtomicU64::new(0),
            levels: OnceLock::new(), range: OnceLock::new(), pool: AtomicU64::new(0), reason: AtomicU32::new(REASON_NONE), stages: AtomicU64::new(0),
            choices: [const { AtomicU32::new(0) }; 16], is_tree: false, tree: OnceLock::new(), pages: OnceLock::new(), readers: AtomicU32::new(0), large: AtomicU32::new(0),
        }
    }
}

const BUCKETS: usize = 16384;
const WAYS: usize = 8;
static TABLE: [[AtomicPtr<Entry>; WAYS]; BUCKETS] = [const { [const { AtomicPtr::new(core::ptr::null_mut()) }; WAYS] }; BUCKETS];
static WRITE: Mutex<Vec<(u64, Arc<Entry>)>> = Mutex::new(Vec::new());
/// Entries another one took the place of.
pub static ORPHANS: Mutex<Vec<Arc<Entry>>> = Mutex::new(Vec::new());
pub static ENTRIES: AtomicU32 = AtomicU32::new(0);
pub static OVERFLOWS: AtomicU32 = AtomicU32::new(0);

fn bucket(c: &Chunk) -> &'static [AtomicPtr<Entry>; WAYS] {
    let h = ((c.mesh >> 4) as u64 ^ (u64::from(c.sub) << 40) ^ (u64::from(c.indices) << 20) ^ (u64::from(c.index_offset) << 8)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    &TABLE[(h >> 50) as usize & (BUCKETS - 1)]
}

/// The chunk's entry, when it is known, unchanged and not given up. It outlives its removal until no thread draws a frame
/// that could have found it.
#[inline]
pub unsafe fn find(c: &Chunk, binding: *const u8, frame: u64) -> Option<&'static Entry> {
    for way in bucket(c) {
        let p = way.load(Acquire);
        if p.is_null() {
            continue;
        }
        let e = &*p;
        if e.same_chunk(c) && frame < e.until.load(Relaxed) && e.matches(binding) {
            return Some(e);
        }
    }
    None
}

/// What a chunk record of the engine's stood for when this frame looked it up: found again without reading the mesh,
/// its binding and its entry, which are not in the cache for most batches.
#[repr(align(64))]
struct Slot {
    /// `BUSY` while it is written.
    frame: AtomicU64,
    record: [AtomicU64; RECORD_WORDS],
    /// Null: nothing of ours is drawn for it.
    entry: AtomicPtr<Entry>,
}
/// The words of a record that say which chunk it is and with which index list.
const RECORD_WORDS: usize = 6;
const SLOTS: usize = 32768;
const BUSY: u64 = u64::MAX;
static SEEN: [Slot; SLOTS] = [const { Slot { frame: AtomicU64::new(0), record: [const { AtomicU64::new(0) }; RECORD_WORDS], entry: AtomicPtr::new(core::ptr::null_mut()) } }; SLOTS];

#[inline]
fn slot(record: *const u8) -> &'static Slot {
    &SEEN[(record as usize >> 6) % SLOTS]
}
#[inline]
unsafe fn word(record: *const u8, i: usize) -> u64 {
    core::ptr::read_unaligned(record.cast::<u64>().add(i))
}
/// What this frame already found for a record: None when it has not looked, Some(None) when nothing of ours is drawn.
///
/// # Safety
/// `record` is a chunk record of the engine's.
#[inline]
pub unsafe fn seen(record: *const u8, frame: u64) -> Option<Option<&'static Entry>> {
    let s = slot(record);
    if s.frame.load(Acquire) != frame || (0..RECORD_WORDS).any(|i| s.record[i].load(Relaxed) != word(record, i)) {
        return None;
    }
    let entry = s.entry.load(Relaxed);
    core::sync::atomic::fence(Acquire);
    // SAFETY: an entry found this frame outlives it (`free`).
    (s.frame.load(Relaxed) == frame).then(|| entry.as_ref())
}
/// # Safety
/// As `seen`.
pub unsafe fn note(record: *const u8, frame: u64, entry: Option<&'static Entry>) {
    let s = slot(record);
    // written once a frame, so that who reads it this frame never sees it change
    let before = s.frame.load(Relaxed);
    if before >= frame || s.frame.compare_exchange(before, BUSY, AcqRel, Relaxed).is_err() {
        return;
    }
    core::sync::atomic::fence(Release);
    for i in 0..RECORD_WORDS {
        s.record[i].store(word(record, i), Relaxed);
    }
    s.entry.store(entry.map_or(core::ptr::null_mut(), |e| core::ptr::from_ref(e).cast_mut()), Relaxed);
    s.frame.store(frame, Release);
}

/// The chunk noted for a build; None when another thread was first or its bucket is full of live entries.
pub unsafe fn insert(c: &Chunk, binding: *const u8, frame: u64, device: u64) -> Option<Arc<Entry>> {
    let mut retired = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if find(c, binding, frame).is_some() {
        return None;
    }
    let mut copy = [0u8; BINDING_BYTES];
    core::ptr::copy_nonoverlapping(binding, copy.as_mut_ptr(), BINDING_BYTES);
    let Some(description) = engine::description(c.mesh, c.sub) else { return None };
    let factory = *description.add(244);
    let entry = Arc::new(Entry {
        mesh: c.mesh,
        sub: c.sub,
        indices: c.indices,
        index_buffer: c.index_buffer,
        index_offset: c.index_offset,
        binding: copy,
        loose: loose(factory),
        broken: AtomicU64::new(u64::MAX),
        device,
        bounds: OnceLock::new(),
        factory,
        flags: *description.add(242),
        lod_mask: *description.add(245),
        state: AtomicU32::new(BUILDING),
        finest: AtomicU32::new(f32::INFINITY.to_bits()),
        from: AtomicU64::new(u64::MAX),
        until: AtomicU64::new(u64::MAX),
        used: AtomicU64::new(frame),
        levels: OnceLock::new(),
        range: OnceLock::new(),
        pool: AtomicU64::new(0),
        reason: AtomicU32::new(REASON_NONE),
        stages: AtomicU64::new(0),
        choices: [const { AtomicU32::new(0) }; 16],
        is_tree: c.tree,
        tree: OnceLock::new(),
        pages: OnceLock::new(),
        readers: AtomicU32::new(0),
        large: AtomicU32::new(0),
    });
    let ways = bucket(c);
    // the stale entry of the same chunk, else a free way
    let place = ways
        .iter()
        .find(|w| {
            let p = w.load(Acquire);
            !p.is_null() && (*p).same_chunk(c)
        })
        .or_else(|| ways.iter().find(|w| w.load(Acquire).is_null()));
    let Some(place) = place else {
        OVERFLOWS.fetch_add(1, Relaxed);
        return None;
    };
    let old = place.swap(Arc::into_raw(entry.clone()).cast_mut(), AcqRel);
    if old.is_null() {
        ENTRIES.fetch_add(1, Relaxed);
    } else {
        // the same chunk with other contents: nobody finds the old one any more, but its range is still its own
        core::sync::atomic::fence(SeqCst);
        let at = super::frame().max(frame);
        let old = Arc::from_raw(old);
        ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).push(old.clone());
        retired.push((at, old));
    }
    Some(entry)
}

/// Garments are pushed out over what is under them, vehicles dented, foliage and cloth blown about.
fn loose(factory: u8) -> f32 {
    match factory {
        1 | 2 | 25 | 31 | 32 | 33 => 0.0,
        3..=6 => 0.05,
        _ => 0.5,
    }
}

/// The entries no view drew for `idle` frames: those that hold a range are returned to be retired, the others leave the
/// table (their memory: `free`). Those that are drawn from a file stay for ten minutes: they are few, and until such a one is
/// there again the chunk itself is seen.
pub fn collect(frame: u64, idle: u64) -> Vec<Arc<Entry>> {
    const LARGE: u64 = 18_000;
    let mut retired = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut resident = Vec::new();
    let mut unlinked = Vec::new();
    for way in TABLE.iter().flatten() {
        let p = way.load(Acquire);
        // SAFETY: the table's entries are alive; only this function, `clear` and `insert` (under the lock) take them out.
        let Some(e) = (unsafe { p.as_ref() }) else { continue };
        if e.used.load(Relaxed) + if e.large.load(Relaxed) != 0 { idle.max(LARGE) } else { idle } >= frame {
            continue;
        }
        match e.state.load(Acquire) {
            RESIDENT => {
                // SAFETY: the reference the table holds, and one more.
                resident.push(unsafe {
                    Arc::increment_strong_count(p);
                    Arc::from_raw(p)
                });
            }
            BUILDING | UPLOADING | RETIRING => {}
            _ => {
                way.store(core::ptr::null_mut(), Release);
                ENTRIES.fetch_sub(1, Relaxed);
                // SAFETY: the reference the table held.
                unlinked.push(unsafe { Arc::from_raw(p) });
            }
        }
    }
    if !unlinked.is_empty() {
        core::sync::atomic::fence(SeqCst);
        let at = super::frame().max(frame);
        retired.extend(unlinked.into_iter().map(|e| (at, e)));
    }
    resident
}
/// Every entry leaves the table: they are another device's.
pub fn clear(frame: u64) {
    let mut retired = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut unlinked = Vec::new();
    for way in TABLE.iter().flatten() {
        let p = way.swap(core::ptr::null_mut(), AcqRel);
        if !p.is_null() {
            ENTRIES.fetch_sub(1, Relaxed);
            // SAFETY: the reference the table held.
            let e = unsafe { Arc::from_raw(p) };
            e.give_up(CANCELLED, 0);
            unlinked.push(e);
        }
    }
    if !unlinked.is_empty() {
        core::sync::atomic::fence(SeqCst);
        let at = super::frame().max(frame);
        retired.extend(unlinked.into_iter().map(|e| (at, e)));
    }
}
/// Frees what left the table in a frame before `oldest`, the first one anybody may still be drawing.
pub fn free(oldest: u64) {
    WRITE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(at, _)| *at >= oldest);
}
/// Another reference to an entry `find` gave, for longer than its frame.
///
/// # Safety
/// The entry was found by this thread in the frame it is making.
pub unsafe fn share(e: &'static Entry) -> Arc<Entry> {
    let p = core::ptr::from_ref(e);
    Arc::increment_strong_count(p);
    Arc::from_raw(p)
}
/// Such a reference is not needed any more: who read it in `frame` may still have it.
pub fn bury(frame: u64, e: Arc<Entry>) {
    WRITE.lock().unwrap_or_else(|e| e.into_inner()).push((frame, e));
}
/// Every entry of the table (the present thread's walk for eviction).
pub fn each(mut f: impl FnMut(&Entry)) {
    let _held = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    for way in TABLE.iter().flatten() {
        let p = way.load(Acquire);
        if !p.is_null() {
            // SAFETY: alive while the lock is held.
            f(unsafe { &*p });
        }
    }
}
