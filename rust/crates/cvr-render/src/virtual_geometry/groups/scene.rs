//! The scene as the GPU has it: everything a chunk is drawn with, once, for as long as it is drawn. A slot stands for its
//! content (the engine gives its chunks other numbers every few frames): it is written when that is first seen and never
//! again. Nobody drew it for a while, it is given up, and used anew only when no list that names it can be given to the
//! GPU any more.

use super::super::lod::{self, engine, table::Entry};
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::*};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const SLOTS: usize = 1 << 14;
/// Of vg_group_args.hlsl.
pub const CHUNK_BYTES: usize = 96;
/// The chunk's constants (b5): rows 4 and 5, its quantization, are all the vertex shaders these draws have read of them
/// (virtual_geometry/lod/contracts.bin's); rows 0..2 are the identity, as sub_1434EF0C0 leaves them.
pub const CONSTANT_BYTES: usize = 256;

/// Bit 31 is the shader's.
const GENERATIONS: u32 = 0x7FFF_FFFF;
struct Slot {
    /// Lists that name it.
    users: AtomicU32,
    generation: AtomicU32,
    /// Of what it stands for, as long as it has its generation.
    content: AtomicU64,
    layout: AtomicU32,
    two_sided: AtomicU32,
    /// Its indices.
    count: AtomicU32,
    buffers: [AtomicU32; 5],
    /// The frame it was last drawn in.
    seen: AtomicU32,
    /// Its tree of clusters (a reference of its own, or null), the frame of lod/mod.rs it came in and the one it was last asked
    /// for in.
    tree: AtomicPtr<Entry>,
    planted: AtomicU32,
    asked: AtomicU32,
    /// The frames of lod/mod.rs it is drawn as it is in: from one on (above) until another.
    exact: AtomicU64,
    /// Which sides of a triangle the pipelines it was seen with draw: 1 the one, 2 the other, 4 both.
    facings: AtomicU32,
}
static TABLE: [Slot; SLOTS] = [const { Slot { users: AtomicU32::new(0), generation: AtomicU32::new(1), content: AtomicU64::new(0), layout: AtomicU32::new(0), two_sided: AtomicU32::new(0), count: AtomicU32::new(0), buffers: [const { AtomicU32::new(0) }; 5], seen: AtomicU32::new(0), tree: AtomicPtr::new(core::ptr::null_mut()), planted: AtomicU32::new(0), asked: AtomicU32::new(0), exact: AtomicU64::new(0), facings: AtomicU32::new(0) } }; SLOTS];
/// The contents there are slots for, by their own bits (0: nothing): found without the table's lock. (Not by the packets'
/// chunk number: hundreds of chunks get another one every frame.)
struct Row {
    content: AtomicU64,
    slot: AtomicU32,
}
const ROW_COUNT: usize = 1 << 16;
/// Places a content may be in, one after another.
const WAYS: usize = 4;
static ROWS: [Row; ROW_COUNT] = [const { Row { content: AtomicU64::new(0), slot: AtomicU32::new(0) } }; ROW_COUNT];
fn rows(content: u64) -> impl Iterator<Item = &'static Row> {
    let at = (content >> 48) as usize;
    (0..WAYS).map(move |i| &ROWS[(at + i) % ROW_COUNT])
}
const NONE: u32 = u32::MAX;
/// Frames a chunk is drawn as it is for from when it is first seen (its passes and their pipelines are not known before),
/// and after a pass of it could not be drawn by its walk.
const EXACT_FIRST: u32 = 8;
const EXACT_AGAIN: u32 = 120;
impl Row {
    fn put(&self, content: u64, slot: u32) {
        self.content.store(0, SeqCst);
        self.slot.store(slot, SeqCst);
        self.content.store(content, SeqCst);
    }
    fn get(&self, content: u64) -> Option<u32> {
        let slot = (self.content.load(SeqCst) == content).then(|| self.slot.load(SeqCst))?;
        (self.content.load(SeqCst) == content).then_some(slot)
    }
}
/// What the packets' chunk numbers were found to be in this frame: the passes behind the first one that draws a chunk do not
/// go through the engine's mesh, its binding and its buffers for it again. A number is another chunk's in another frame, so
/// a row is of one frame and of one record of the engine's (`fresh`). (What the mesh is drawn from may be replaced while the
/// frame is recorded: what the frame's first pass drew it from is there for as long as the frame is.)
///
/// The next frame reads the engine's mesh again (it may be drawn from other buffers under the same record), but where that
/// comes to the same slot it is not looked for: the slot itself says what it stands for.
#[repr(align(16))]
struct Fresh {
    of: AtomicU64,
    /// The slot, and above it its generation.
    is: AtomicU64,
}
static FRESH: [Fresh; 1 << 15] = [const { Fresh { of: AtomicU64::new(0), is: AtomicU64::new(0) } }; 1 << 15];
/// What `look` did, by the stage of the span (`groups::timing`): chunks asked about, those the frame had not asked about
/// yet, of these the ones that were what they were in the last frame.
pub const REUSE_ROW: usize = 8;
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryReuse: [AtomicU64; 64 * REUSE_ROW] = [const { AtomicU64::new(0) }; 64 * REUSE_ROW];
pub const R_LOOKED: usize = 0;
pub const R_ANEW: usize = 1;
pub const R_SAME: usize = 2;
/// Instances asked about by their trees, decisions made for them; instances with a skeleton, decisions made for those.
pub const R_TREES: usize = 3;
pub const R_TREES_MADE: usize = 4;
pub const R_SKINNED: usize = 5;
pub const R_SKINNED_MADE: usize = 6;
thread_local! {
    static STAGE: core::cell::Cell<u32> = const { core::cell::Cell::new(u32::MAX) };
}
/// The stage this thread records from now on; `u32::MAX`: nothing is counted.
pub fn counting(stage: u32) {
    STAGE.set(stage);
}
#[inline]
pub fn reuse(what: usize, n: u64) {
    let stage = STAGE.get();
    if stage < 64 {
        CyberpunkVR_VirtualGeometryReuse[stage as usize * REUSE_ROW + what].fetch_add(n, Relaxed);
    }
}
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}
/// The record of a chunk in this frame, as 64 bits; never 0.
#[inline]
unsafe fn record_now(manager: usize, chunk: usize, now: u32) -> u64 {
    let r = core::ptr::read_unaligned(engine::record(manager, chunk).cast::<[u64; 8]>());
    let mut h = fold((u64::from(now) << 32 | lod::frame() & 0xFFFF_FFFF) ^ 0xA076_1D64_78BD_642F, 0xE703_7ED1_A0B4_28DB);
    for w in r.chunks_exact(2) {
        h = fold(h ^ w[0], w[1] ^ 0x8EBC_6AF0_9C88_C6E3);
    }
    h.max(1)
}
impl Fresh {
    #[inline]
    fn get(&self, of: u64) -> Option<(u32, u32)> {
        let is = (self.of.load(Acquire) == of).then(|| self.is.load(Acquire))?;
        (self.of.load(Acquire) == of).then_some((is as u32, (is >> 32) as u32))
    }
    /// What it was last, of whatever record in whatever frame.
    #[inline]
    fn last(&self) -> (u32, u32) {
        let is = self.is.load(Acquire);
        (is as u32, (is >> 32) as u32)
    }
    fn put(&self, of: u64, slot: u32, generation: u32) {
        self.of.store(0, SeqCst);
        self.is.store(u64::from(slot) | u64::from(generation) << 32, SeqCst);
        self.of.store(of, SeqCst);
    }
}
/// 64 bits of all a chunk is drawn with; never 0.
fn content(p: &engine::Placed) -> u64 {
    // two words by two of their own keys each, as independent products
    const KEYS: [u64; 4] = [0xA076_1D64_78BD_642F, 0xE703_7ED1_A0B4_28DB, 0x8EBC_6AF0_9C88_C6E3, 0x5899_65CC_7537_4CC3];
    let pair = |a: u32, b: u32| u64::from(a) | u64::from(b) << 32;
    let four = |w: &[u32; 4], k: usize| fold(pair(w[0], w[1]) ^ KEYS[k & 3], pair(w[2], w[3]) ^ KEYS[(k + 1) & 3].rotate_left(k as u32 * 7));
    let q = |i: usize| -> &[u32; 4] { p.quantization[i..i + 4].first_chunk().unwrap_or(&[0; 4]) };
    let mut h = 0u64;
    for (k, part) in p.vertices.iter().chain([&p.indices, q(0), q(4), &[p.count, p.layout, u32::from(p.two_sided), p.buffers[4]]]).enumerate() {
        h = h.rotate_left(5).wrapping_add(four(part, k));
    }
    let b = &p.buffers;
    h = h.rotate_left(5).wrapping_add(four(&[b[0], b[1], b[2], b[3]], 8));
    fold(h ^ KEYS[0], KEYS[1]).max(1)
}

struct Known {
    placed: engine::Placed,
    slot: u32,
}
struct Scene {
    /// By `content`.
    known: HashMap<u64, Known>,
    free: Vec<u32>,
    retired: Vec<u32>,
    /// Written since the GPU was last given any.
    dirty: Vec<(u32, u32, engine::Placed)>,
    /// What every slot was last given for, and its generation then: a list may name it after the slot was given up.
    contents: Vec<(u32, engine::Placed)>,
}
static SCENE: Mutex<Option<Scene>> = Mutex::new(None);
/// Slots written, chunks that had none left.
pub static WRITTEN: AtomicU64 = AtomicU64::new(0);
pub static FULL: AtomicU64 = AtomicU64::new(0);
fn with<R>(f: impl FnOnce(&mut Scene) -> R) -> R {
    let mut guard = SCENE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| Scene { known: HashMap::new(), free: (0..SLOTS as u32).rev().collect(), retired: Vec::new(), dirty: Vec::new(), contents: vec![(u32::MAX, engine::Placed::default()); SLOTS] }))
}

impl Scene {
    /// Nobody gets the slot from now on.
    fn retire(&mut self, slot: u32) {
        let t = &TABLE[slot as usize];
        t.generation.store(t.generation.load(Relaxed).wrapping_add(1) & GENERATIONS, SeqCst);
        t.plant(None);
        self.retired.push(slot);
    }
    fn take(&mut self) -> Option<u32> {
        if self.free.is_empty() {
            let free = &mut self.free;
            self.retired.retain(|&s| {
                let used = TABLE[s as usize].users.load(SeqCst) != 0;
                if !used {
                    free.push(s);
                }
                used
            });
        }
        self.free.pop()
    }
    fn place(&mut self, content: u64, placed: engine::Placed, now: u32) -> u32 {
        if let Some(known) = self.known.get(&content) {
            if known.placed != placed {
                return NONE; // another chunk of the same 64 bits: the engine's to draw
            }
            // (its row went to another)
            Self::show(content, known.slot);
            return known.slot;
        }
        let Some(slot) = self.take() else {
            FULL.fetch_add(1, Relaxed);
            return NONE;
        };
        let t = &TABLE[slot as usize];
        t.content.store(content, SeqCst);
        t.layout.store(placed.layout, Relaxed);
        t.two_sided.store(u32::from(placed.two_sided), Relaxed);
        t.count.store(placed.count, Relaxed);
        t.buffers.iter().zip(placed.buffers).for_each(|(t, b)| t.store(b, Relaxed));
        t.seen.store(now, Relaxed);
        t.asked.store(0, Relaxed);
        let frame = lod::frame() as u32;
        t.exact.store(u64::from(frame) << 32 | u64::from(frame + EXACT_FIRST), Relaxed);
        t.facings.store(0, Relaxed);
        self.dirty.push((slot, t.generation.load(Relaxed), placed));
        self.contents[slot as usize] = (t.generation.load(Relaxed), placed);
        self.known.insert(content, Known { placed, slot });
        Self::show(content, slot);
        WRITTEN.fetch_add(1, Relaxed);
        slot
    }
    /// From now on found without the lock (which the caller holds).
    fn show(content: u64, slot: u32) {
        let row = rows(content).find(|r| r.content.load(Relaxed) == 0).or_else(|| rows(content).next());
        if let Some(row) = row {
            row.put(content, slot);
        }
    }
}

impl Slot {
    /// Another tree, or none.
    fn plant(&self, e: Option<Arc<Entry>>) {
        let old = self.tree.swap(e.map_or(core::ptr::null_mut(), |e| Arc::into_raw(e).cast_mut()), AcqRel);
        if !old.is_null() {
            // SAFETY: the reference this slot had. (A thread that read it just now keeps its frame from being over.)
            lod::table::bury(lod::frame(), unsafe { Arc::from_raw(old) });
        }
    }
    /// The chunk's tree in this frame of `lod`; asked for where there is none.
    ///
    /// # Safety
    /// As `look`, by a thread that is making the frame (`lod::seen_by_groups`).
    unsafe fn tree(&self, generation: u32, manager: usize, chunk: usize, frame: u64) -> Option<&'static Entry> {
        /// Frames until what could not be had is asked for again.
        const AGAIN: u32 = 60;
        if let Some(e) = self.tree.load(Acquire).as_ref().filter(|e| !e.over(frame)) {
            if e.used.load(Relaxed) != frame {
                e.used.store(frame, Relaxed);
            }
            // (a pass of the frame it came in may have been without it)
            return (e.tree_in(frame).is_some() && self.planted.load(Relaxed) < frame as u32).then_some(e);
        }
        let (now, last) = (frame as u32 | 1, self.asked.load(Relaxed));
        if (last != 0 && now.wrapping_sub(last) < AGAIN) || self.asked.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
            return None;
        }
        let mut c = engine::chunk(engine::record(manager, chunk)).filter(|c| c.own_indices)?;
        c.tree = true;
        let binding = engine::binding(c.mesh, c.sub)?;
        #[cfg(feature = "rust-build")]
        if lod::table::find(&c, binding, frame).is_none() {
            lod::service::request(&c, binding, frame);
        }
        if let Some(e) = lod::table::find(&c, binding, frame) {
            let e = lod::table::share(e);
            // (the slot may have been given to another chunk meanwhile)
            with(|_| {
                if self.generation.load(SeqCst) == generation {
                    self.planted.store(frame as u32, Relaxed);
                    self.plant(Some(e));
                }
            });
        }
        None
    }
}
/// What `look` says of a chunk.
#[derive(Clone, Copy)]
pub struct Looked {
    pub slot: u32,
    pub generation: u32,
    pub layout: u32,
    /// Its index list has both sides.
    pub two_sided: bool,
    /// And whether nothing of another detail may be drawn for it.
    pub tree: Option<(&'static Entry, bool)>,
}
/// A pass of this frame could not draw the slot's chunk by its walk: from the next frame on none does for a while.
pub fn keep_exact(slot: u32, frame: u64) {
    let next = frame as u32 + 1;
    let _ = TABLE[slot as usize].exact.fetch_update(SeqCst, SeqCst, |was| {
        let (from, until) = ((was >> 32) as u32, was as u32);
        let from = if (from..=until).contains(&next) { from } else { next };
        Some(u64::from(from) << 32 | u64::from(until.max(next + EXACT_AGAIN)))
    });
}
/// A pipeline that draws this side of a triangle (1, -1; 0: both) draws the slot's chunk. Whether all that did so far draw
/// that side alone.
pub fn faces(slot: u32, facing: i32) -> bool {
    let (seen, bit) = (&TABLE[slot as usize].facings, match facing { 1 => 1, -1 => 2, _ => 4 });
    let was = seen.load(Relaxed);
    if was & bit == 0 {
        seen.fetch_or(bit, Relaxed);
    }
    was | bit != 4 && was & !bit == 0
}
/// The slot of what the engine draws the chunk with now, and its generation.
unsafe fn find(manager: usize, chunk: usize, now: u32) -> Option<(u32, u32)> {
    let placed = engine::placed(manager, chunk)?;
    let content = content(&placed);
    let (slot, generation) = FRESH[chunk % FRESH.len()].last();
    if let Some(t) = TABLE.get(slot as usize) {
        // (whoever wrote that: the generation is of this content before and after)
        if t.generation.load(SeqCst) == generation && t.content.load(SeqCst) == content && t.generation.load(SeqCst) == generation {
            reuse(R_SAME, 1);
            return Some((slot, generation));
        }
    }
    // (a slot is given up in this order: its row, its generation. Its row still there, the generation is that of the content)
    let known = rows(content).find_map(|r| {
        let slot = r.get(content)?;
        let generation = TABLE.get(slot as usize)?.generation.load(SeqCst);
        (r.get(content) == Some(slot)).then_some((slot, generation))
    });
    let (slot, generation) = known.unwrap_or_else(|| {
        with(|s| {
            let slot = s.place(content, placed, now);
            (slot, TABLE.get(slot as usize).map_or(0, |t| t.generation.load(SeqCst)))
        })
    });
    ((slot as usize) < SLOTS).then_some((slot, generation))
}
/// A chunk's slot and what is known of it; None: it is only for the engine to draw. The engine's own records are read once
/// a frame (`Fresh`). `trees`: the frame of `lod` it is drawn by its tree in, and
/// the indices a chunk has at least for one.
///
/// # Safety
/// `manager` is the element manager, whose packet names the chunk; with `trees`, the thread is making that frame.
#[inline]
pub unsafe fn look(manager: usize, chunk: usize, now: u32, trees: Option<(u64, u32)>) -> Option<Looked> {
    resolve(manager, chunk, record_now(manager, chunk, now), now, trees)
}
/// `look` for a row of packets (their chunks and objects), in their order. A record is read once, and what a step will read
/// is asked for along the whole row before the first of them waits for it.
///
/// # Safety
/// As `look`.
pub unsafe fn look_all(manager: usize, packets: impl Iterator<Item = (usize, usize)>, now: u32, trees: Option<(u64, u32)>, mut each: impl FnMut(Option<Looked>)) {
    use core::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
    thread_local! {
        static ROW: core::cell::Cell<Vec<(usize, u64)>> = const { core::cell::Cell::new(Vec::new()) };
        static ANEW: core::cell::Cell<Vec<usize>> = const { core::cell::Cell::new(Vec::new()) };
    }
    let (mut row, mut anew) = (ROW.take(), ANEW.take());
    row.clear();
    anew.clear();
    for (chunk, object) in packets {
        engine::records_soon(manager, chunk, object);
        _mm_prefetch::<_MM_HINT_T0>((&raw const FRESH[chunk % FRESH.len()]).cast());
        row.push((chunk, 0));
    }
    for (chunk, of) in &mut row {
        *of = record_now(manager, *chunk, now);
        let fresh = &FRESH[*chunk % FRESH.len()];
        let slot = match fresh.get(*of) {
            Some((slot, _)) => slot,
            None => {
                anew.push(*chunk);
                fresh.last().0
            }
        };
        _mm_prefetch::<_MM_HINT_T0>((&raw const TABLE[slot as usize % SLOTS]).cast());
    }
    if !anew.is_empty() {
        engine::placed_soon(manager, &anew);
    }
    for (chunk, of) in &row {
        each(resolve(manager, *chunk, *of, now, trees));
    }
    ROW.set(row);
    ANEW.set(anew);
}
#[inline]
unsafe fn resolve(manager: usize, chunk: usize, of: u64, now: u32, trees: Option<(u64, u32)>) -> Option<Looked> {
    let fresh = &FRESH[chunk % FRESH.len()];
    reuse(R_LOOKED, 1);
    let known = fresh.get(of).filter(|(slot, generation)| TABLE.get(*slot as usize).is_some_and(|t| t.generation.load(SeqCst) == *generation));
    let (slot, generation) = match known {
        Some(known) => known,
        None => {
            reuse(R_ANEW, 1);
            let found = find(manager, chunk, now)?;
            fresh.put(of, found.0, found.1);
            found
        }
    };
    let t = TABLE.get(slot as usize)?;
    if t.seen.load(Relaxed) != now {
        t.seen.store(now, Relaxed);
    }
    let tree = match trees {
        Some((frame, least)) if t.count.load(Relaxed) >= least && t.two_sided.load(Relaxed) == 0 => {
            let exact = t.exact.load(SeqCst);
            t.tree(generation, manager, chunk, frame).map(|e| (e, ((exact >> 32) as u32..exact as u32).contains(&(frame as u32))))
        }
        _ => None,
    };
    Some(Looked { slot, generation, layout: t.layout.load(Relaxed), two_sided: t.two_sided.load(Relaxed) != 0, tree })
}
/// A list will name the slot; false: it was given up meanwhile (and is not held).
#[inline]
pub fn hold(slot: u32, generation: u32) -> bool {
    let t = &TABLE[slot as usize];
    t.users.fetch_add(1, SeqCst);
    // (`retire` changes the generation before anybody asks for the users)
    if t.generation.load(SeqCst) == generation {
        return true;
    }
    t.users.fetch_sub(1, SeqCst);
    false
}
#[inline]
pub fn release(slot: u32) {
    TABLE[slot as usize].users.fetch_sub(1, SeqCst);
}
/// The engine's buffers a slot's chunk is drawn from (a slot that is held).
#[inline]
pub fn buffers(slot: u32) -> impl Iterator<Item = u32> {
    TABLE[slot as usize].buffers.iter().map(|b| b.load(Relaxed)).filter(|b| *b != 0)
}

/// What the GPU has not got yet.
pub fn take_dirty() -> Vec<(u32, u32, engine::Placed)> {
    with(|s| core::mem::take(&mut s.dirty))
}
/// They were not given to it after all: before all that came since.
pub fn still_dirty(mut old: Vec<(u32, u32, engine::Placed)>) {
    with(|s| {
        old.append(&mut s.dirty);
        s.dirty = old;
    });
}
/// Every slot's content and generation.
pub fn contents<R>(f: impl FnOnce(&[(u32, engine::Placed)]) -> R) -> R {
    with(|s| f(&s.contents))
}
/// What nobody drew in the last `frames` before `now` loses its slot. But for what is drawn from a file, as long as its entry is
/// there: a new slot begins with frames of the chunk as it is, and here that is another surface, seen to change.
pub fn collect(now: u32, frames: u32) {
    let frame = lod::frame();
    give_up(|slot| {
        let t = &TABLE[slot as usize];
        // SAFETY: the slot's own reference; it is taken away under the lock `give_up` holds.
        let large = unsafe { t.tree.load(Acquire).as_ref() }.is_some_and(|e| e.large.load(Relaxed) != 0 && !e.over(frame));
        !large && now.wrapping_sub(t.seen.load(Relaxed)) > frames
    });
}
fn give_up(which: impl Fn(u32) -> bool) {
    with(|s| {
        let old: Vec<u32> = s.known.values().map(|k| k.slot).filter(|slot| which(*slot)).collect();
        if old.is_empty() {
            return;
        }
        let mut gone = vec![false; SLOTS];
        old.iter().for_each(|slot| gone[*slot as usize] = true);
        s.known.retain(|_, k| !gone[k.slot as usize]);
        // (whoever has just read a row finds the slot's generation changed: `hold`)
        ROWS.iter().filter(|r| gone.get(r.slot.load(SeqCst) as usize) == Some(&true)).for_each(|r| r.put(0, NONE));
        old.into_iter().for_each(|slot| s.retire(slot));
    });
}
/// The trees are of a pool that is not there any more: asked for anew.
pub fn uproot() {
    with(|_| {
        for t in &TABLE {
            t.plant(None);
            t.asked.store(0, Relaxed);
        }
    });
}
/// The GPU's table is another one, or none: whatever is drawn is written anew.
pub fn forget() {
    with(|s| {
        s.dirty.clear();
        // (an audit holds the new one against what it was given, not against what the old one had)
        s.contents.fill((u32::MAX, engine::Placed::default()));
    });
    give_up(|_| true);
}
/// Slots with a chunk, and slots given up that a list still names.
pub fn population() -> (usize, usize) {
    with(|s| (s.known.len(), s.retired.iter().filter(|&&r| TABLE[r as usize].users.load(Relaxed) != 0).count()))
}

/// The slot as the shader reads it; `constants`: where its constants are.
/// What a slot was given to, if it still is.
pub fn placed_in(slot: u32, generation: u32) -> Option<engine::Placed> {
    with(|s| s.contents.get(slot as usize).filter(|c| c.0 == generation).map(|c| c.1))
}
pub fn chunk_bytes(p: &engine::Placed, generation: u32, constants: u64) -> [u8; CHUNK_BYTES] {
    let mut out = [0u8; CHUNK_BYTES];
    let words = p.vertices.iter().flatten().chain(&p.indices).copied().chain([constants as u32, (constants >> 32) as u32, p.count, generation]);
    for (o, w) in out.chunks_exact_mut(4).zip(words) {
        o.copy_from_slice(&w.to_le_bytes());
    }
    out
}
pub fn constant_bytes(p: &engine::Placed) -> [u8; CONSTANT_BYTES] {
    let one = 1f32.to_bits();
    let rows = [[one, 0, 0, 0], [0, one, 0, 0], [0, 0, one, 0], [0, 0, 0, one]];
    let mut out = [0u8; CONSTANT_BYTES];
    for (o, w) in out.chunks_exact_mut(4).zip(rows.iter().flatten().chain(&p.quantization)) {
        o.copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// A chunk in the table without an engine: its slot and generation.
#[cfg(test)]
pub fn put(placed: engine::Placed) -> (u32, u32) {
    let slot = with(|s| s.place(content(&placed), placed, 0));
    (slot, TABLE[slot as usize].generation.load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(n: u32) -> engine::Placed {
        engine::Placed { count: n, layout: 5, ..Default::default() }
    }
    #[test]
    fn every_word_of_a_chunk_is_in_its_content() {
        let p = engine::Placed { vertices: core::array::from_fn(|i| core::array::from_fn(|k| (i * 4 + k) as u32 * 0x0101_0101)), indices: [9, 8, 7, 6], count: 36, two_sided: false, quantization: core::array::from_fn(|i| i as u32), layout: 77, buffers: [1, 2, 3, 4, 5] };
        let mut seen = std::collections::HashSet::from([content(&p)]);
        let mut other = |f: &dyn Fn(&mut engine::Placed, u32)| {
            for bit in 0..32 {
                let mut q = p;
                f(&mut q, 1 << bit);
                assert!(seen.insert(content(&q)), "a bit that changes nothing");
            }
        };
        for i in 0..4 {
            for k in 0..4 {
                other(&|q, b| q.vertices[i][k] ^= b);
            }
            other(&|q, b| q.indices[i] ^= b);
        }
        (0..8).for_each(|i| other(&|q, b| q.quantization[i] ^= b));
        (0..5).for_each(|i| other(&|q, b| q.buffers[i] ^= b));
        other(&|q, b| q.count ^= b);
        other(&|q, b| q.layout ^= b);
        assert!(seen.insert(content(&engine::Placed { two_sided: true, ..p })));
        // words changing places, and pairs of words
        assert!(seen.insert(content(&engine::Placed { indices: [8, 9, 7, 6], ..p })) && seen.insert(content(&engine::Placed { indices: [7, 6, 9, 8], ..p })));
    }

    #[test]
    fn a_chunk_is_kept_as_it_is_from_the_next_frame_on() {
        let _one = super::super::tests::alone();
        forget();
        let slot = with(|s| s.place(content(&placed(7)), placed(7), 50));
        let is = |frame: u32| {
            let e = TABLE[slot as usize].exact.load(Relaxed);
            ((e >> 32) as u32..e as u32).contains(&frame)
        };
        let first = lod::frame() as u32;
        assert_eq!([first, first + EXACT_FIRST - 1, first + EXACT_FIRST].map(is), [true, true, false]);
        keep_exact(slot, 1000);
        assert_eq!([1000, 1001, 1000 + EXACT_AGAIN, 1001 + EXACT_AGAIN].map(is), [false, true, true, false]);
        // asked for once more in the middle: the frame it was asked for in does what it did
        keep_exact(slot, 1050);
        assert_eq!([1001, 1050, 1050 + EXACT_AGAIN, 1051 + EXACT_AGAIN].map(is), [true, true, true, false]);
        // pipelines of one side, then one of the other
        assert_eq!([faces(slot, 1), faces(slot, 1), faces(slot, -1), faces(slot, 1), faces(slot, 0)], [true, true, false, false, false]);
        forget();
    }

    #[test]
    fn what_is_drawn_from_a_file_keeps_its_slot() {
        let _one = super::super::tests::alone();
        forget();
        let slot = |n: u32| with(|s| s.place(content(&placed(n)), placed(n), 50));
        let (plain, large) = (slot(7), slot(8));
        let generation = |slot: u32| TABLE[slot as usize].generation.load(Relaxed);
        let was = [generation(plain), generation(large)];
        let entry = |n: u32| {
            let e = Entry::for_test(2);
            e.large.store(n, Relaxed);
            Some(Arc::new(e))
        };
        with(|_| (TABLE[plain as usize].plant(entry(0)), TABLE[large as usize].plant(entry(3))));
        collect(60, 600);
        assert_eq!([generation(plain), generation(large)], was, "both were drawn a moment ago");
        collect(5000, 600);
        assert!(generation(plain) != was[0] && generation(large) == was[1]);
        // until its entry is gone
        // SAFETY: under the test's lock nobody else plants anything.
        unsafe { TABLE[large as usize].tree.load(Acquire).as_ref() }.unwrap().until.store(0, Relaxed);
        collect(5000, 600);
        assert_ne!(generation(large), was[1]);
        forget();
    }

    #[test]
    fn a_slot_is_what_it_was_for_everyone_who_names_it() {
        let _one = super::super::tests::alone();
        forget();
        take_dirty();
        let slot = |p: engine::Placed, now: u32| with(|s| s.place(content(&p), p, now));
        let generation = |slot: u32| TABLE[slot as usize].generation.load(Relaxed);
        let a = slot(placed(3), 10);
        assert_eq!((a, take_dirty().len()), (slot(placed(3), 11), 1), "the same content is written once, whatever its number");
        let g = generation(a);
        assert!(hold(a, g));
        // nobody draws it any more, but a list names it
        collect(610, 600);
        let shown = || rows(content(&placed(3))).find_map(|r| r.get(content(&placed(3))));
        assert_eq!((population(), shown()), ((1, 0), Some(a)));
        collect(611, 600);
        assert_eq!((population(), shown()), ((0, 1), None));
        assert!(!hold(a, g), "given up");
        let b = slot(placed(3), 612);
        assert_ne!(a, b);
        assert_eq!(take_dirty(), [(b, generation(b), placed(3))]);
        // no other gets it, however many come
        let others: Vec<u32> = (100..100 + SLOTS as u32 + 10).map(|n| slot(placed(n), 612)).collect();
        assert!(!others.contains(&a));
        assert!(others.contains(&NONE), "there is an end to the slots");
        assert_eq!(population().1, 1);
        // the list is over
        release(a);
        assert_eq!(slot(placed(1), 613), a);
        assert_ne!(generation(a), g);
        // two contents of the same 64 bits: the second is not taken for the first
        assert_eq!(with(|s| s.place(content(&placed(1)), placed(2), 613)), NONE);
        forget();
        assert_eq!(population(), (0, 0));
        assert!(take_dirty().is_empty());
    }

    #[test]
    fn bytes_are_where_the_shader_reads_them() {
        let p = engine::Placed { vertices: [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12], [13, 14, 15, 16]], indices: [17, 18, 19, 20], count: 21, quantization: [30, 31, 32, 33, 34, 35, 36, 37], ..Default::default() };
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let c = chunk_bytes(&p, 22, 0x1_0000_0002);
        assert_eq!((0..20).map(|i| word(&c, i * 4)).collect::<Vec<_>>(), (1..=20).collect::<Vec<_>>());
        assert_eq!([word(&c, 80), word(&c, 84), word(&c, 88), word(&c, 92)], [2, 1, 21, 22]);
        let k = constant_bytes(&p);
        assert_eq!((word(&k, 0), word(&k, 20), word(&k, 64), word(&k, 92)), (1f32.to_bits(), 1f32.to_bits(), 30, 37));
    }
}
