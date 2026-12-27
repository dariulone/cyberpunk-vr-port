//! The pages of the chunks' trees: every cluster with its own vertices and indices (tools/virtual_geometry/include/
//! vg_hierarchy.h, `CvrVgPlace`), of which only what is drawn is in video memory.
//!
//! All pages are in one file, and at the same place in one buffer: a reserved one, whose addresses are all there and whose
//! memory is not. The builder's threads write the file (`put`), a thread of its own reads it. What has memory is
//! `Residency`'s: the walks (vg_group_cut.hlsl) write down the pages they drew from and those they missed; a missing one is
//! read, copied into a free place of the pool on the frame's first list, mapped, and from that list on it is there. Until
//! then the chunk is drawn whole, from the engine's own buffers, which hold all of it: nothing is pinned, and nothing is
//! ever missing in a picture.
//!
//! A place is taken from another page in two steps, for a walk's result is drawn from as long as its book is kept
//! (groups/once.rs), and the processor hears of it frames later: first no walk gets the page any more; when the queue is
//! through with the list that said so, everybody who drew from it has written that down, and if none of them is still
//! drawn, its memory is another one's.

use super::lod::ranges::Ranges;
use super::memory;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use windows::Win32::Graphics::Direct3D12::*;

/// D3D12's tile.
pub const PAGE: usize = 1 << 16;
/// Pages there are addresses for: 512 MB.
pub const PAGES: usize = 1 << 13;

/// Megabytes of video memory for them (read when the pool is made).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPoolMegabytes: AtomicU32 = AtomicU32::new(32);
/// Of these, pages that may be used at a time; 0: all. (May be changed at any time.)
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPoolPages: AtomicU32 = AtomicU32::new(0);
/// See `N_*`.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPages: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
const COUNTS: usize = 20;
/// Pages the pool has room for, that are there now, that were at most.
pub const N_POOL: usize = 0;
pub const N_THERE: usize = 1;
pub const N_MOST: usize = 2;
/// Pages with trees in the file, the bytes the trees take of them, the trees.
pub const N_STORED: usize = 3;
pub const N_STORED_BYTES: usize = 4;
pub const N_TREES: usize = 5;
/// Bytes of the same chunks in the engine's own buffers.
pub const N_ENGINE_BYTES: usize = 6;
/// Since the start: pages asked for by the walks, read, bytes read, reads that failed, pages put into the pool, of them those
/// that had been in it before, pages that lost their place, those that nearly did and were still drawn.
pub const N_WANTED: usize = 7;
pub const N_READ: usize = 8;
pub const N_READ_BYTES: usize = 9;
pub const N_FAILED: usize = 10;
pub const N_PUBLISHED: usize = 11;
pub const N_AGAIN: usize = 12;
pub const N_EVICTED: usize = 13;
pub const N_KEPT: usize = 14;
/// Pages that are asked for and not there yet, now.
pub const N_WAITING: usize = 15;
/// By the GPU, since the start: walks that missed a page, walks whose instance is drawn from pages, bytes of the clusters in
/// them.
pub const N_MISSED: usize = 16;
pub const N_DRAWN: usize = 17;
pub const N_DRAWN_BYTES: usize = 18;
/// Trees there was no address or no file for.
pub const N_REFUSED: usize = 19;
fn add(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryPages[what].fetch_add(n, Relaxed);
}
fn sub(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryPages[what].fetch_sub(n, Relaxed);
}
pub fn put_count(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryPages[what].store(n, Relaxed);
}

// ---- the file

struct Store {
    file: std::fs::File,
    /// Pages nobody has.
    free: Ranges,
    /// Trees in each.
    users: Vec<u32>,
    /// The page small trees are put into one behind the other, and how much of it is taken.
    open: Option<(u32, u32)>,
}
static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// Pages whose last tree is gone, which may still be there: nobody else's before `reclaim`.
static LEFT: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// One more than the last page anything was ever in.
static HIGH: AtomicU32 = AtomicU32::new(0);
pub fn high() -> u32 {
    HIGH.load(Acquire)
}

/// Where a tree's pages are, in the file and in the buffer. Given back when it is dropped.
#[derive(Debug)]
pub struct Place {
    pub at: u32,
    bytes: u32,
    engines: u32,
}
impl Place {
    pub fn pages(&self) -> core::ops::RangeInclusive<u32> {
        self.at / PAGE as u32..=(self.at + self.bytes - 1) / PAGE as u32
    }
}
impl Drop for Place {
    fn drop(&mut self) {
        let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = store.as_mut() else { return };
        sub(N_STORED_BYTES, self.bytes.into());
        sub(N_ENGINE_BYTES, self.engines.into());
        sub(N_TREES, 1);
        for page in self.pages() {
            s.users[page as usize] -= 1;
            if s.users[page as usize] == 0 {
                if s.open.is_some_and(|o| o.0 == page) {
                    s.open = None;
                }
                LEFT.lock().unwrap_or_else(|e| e.into_inner()).push(page);
            }
        }
    }
}
fn create() -> Option<Store> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const TEMPORARY: u32 = 0x100;
    #[cfg(not(test))]
    let path = super::diagnostics::mapping_log_path().with_file_name("vg_pages.tmp");
    #[cfg(test)]
    let path = std::env::temp_dir().join(format!("cvr_vg_pages_{}.tmp", std::process::id()));
    match std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).attributes(TEMPORARY).custom_flags(DELETE_ON_CLOSE).open(&path) {
        Ok(file) => Some(Store { file, free: Ranges::new(PAGES as u32), users: vec![0; PAGES], open: None }),
        Err(error) => {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) == 0 {
                cvr_host::log!("[virtual-geometry] pages: {}: {error}\n", path.display());
            }
            None
        }
    }
}
/// A tree's pages into the file; `engines`: the bytes the engine has the same chunk in. None: there is no room, or no file.
pub fn put(pages: &[u8], engines: u32) -> Option<Place> {
    use std::os::windows::fs::FileExt;
    /// Where in a page a small tree may begin.
    const STEP: u32 = 256;
    let bytes = u32::try_from(pages.len()).ok().filter(|n| *n != 0)?;
    let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if store.is_none() {
        *store = create();
    }
    let placed = store.as_mut().and_then(|s| {
        let page = PAGE as u32;
        let at = match s.open.filter(|o| bytes <= page - o.1) {
            Some((open, used)) => open * page + used,
            None => s.free.take(bytes.div_ceil(page))? * page,
        };
        let end = at + bytes;
        // (behind this one is more room than behind the last)
        let (last, used) = ((end - 1) / page, ((end - 1) % page + 1).next_multiple_of(STEP));
        if s.open.is_none_or(|o| o.0 == last || o.1 > used) {
            s.open = Some((last, used)).filter(|o| o.1 < page);
        }
        let place = Place { at, bytes, engines };
        // (under the lock: nobody reads a page some of which is still to be written)
        if let Err(error) = s.file.seek_write(pages, at.into()).and_then(|n| if n == pages.len() { Ok(()) } else { Err(std::io::ErrorKind::WriteZero.into()) }) {
            cvr_host::log!("[virtual-geometry] pages: not written: {error}\n");
            add(N_FAILED, 1);
            for p in place.pages().filter(|p| s.users[*p as usize] == 0) {
                s.free.give(p, 1);
            }
            s.open = None;
            core::mem::forget(place);
            return None;
        }
        place.pages().for_each(|p| s.users[p as usize] += 1);
        HIGH.fetch_max(last + 1, AcqRel);
        Some(place)
    });
    match &placed {
        Some(_) => {
            add(N_STORED_BYTES, bytes.into());
            add(N_ENGINE_BYTES, engines.into());
            add(N_TREES, 1);
        }
        None => add(N_REFUSED, 1),
    }
    placed
}
/// The pages nobody has any more and which are not `there`: somebody else's from now on.
fn reclaim(mut there: impl FnMut(u32) -> bool) {
    let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = store.as_mut() else { return };
    LEFT.lock().unwrap_or_else(|e| e.into_inner()).retain(|&page| {
        let gone = !there(page);
        if gone {
            s.free.give(page, 1);
        }
        !gone
    });
    put_count(N_STORED, PAGES as u64 - s.free.free());
}

// ---- the thread that reads

type Read = (u32, Option<Box<[u8]>>);
static ASKED: Mutex<VecDeque<u32>> = Mutex::new(VecDeque::new());
static ASKED_READY: Condvar = Condvar::new();
static READ: Mutex<Vec<Read>> = Mutex::new(Vec::new());

fn read(page: u32) -> Option<Box<[u8]>> {
    use std::os::windows::fs::FileExt;
    let file = {
        let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
        let s = store.as_mut()?;
        // what is read is not written any more: another tree in it would be missing in the pool
        if s.open.is_some_and(|o| o.0 == page) {
            s.open = None;
        }
        s.file.try_clone().ok()?
    };
    let mut bytes = vec![0u8; PAGE].into_boxed_slice();
    let mut at = 0;
    while at < PAGE {
        match file.seek_read(&mut bytes[at..], page as u64 * PAGE as u64 + at as u64) {
            Ok(0) => break, // (the file's end: the rest is nobody's)
            Ok(n) => at += n,
            Err(error) if error.raw_os_error() == Some(38) => break, // ERROR_HANDLE_EOF
            Err(error) => {
                cvr_host::log!("[virtual-geometry] pages: page {page} not read: {error}\n");
                return None;
            }
        }
    }
    add(N_READ, 1);
    add(N_READ_BYTES, at as u64);
    Some(bytes)
}
fn ask(pages: impl Iterator<Item = u32>) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("cvr-vg-pages".into()).spawn(|| loop {
            let page = {
                let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    match asked.pop_front() {
                        Some(p) => break p,
                        None => asked = ASKED_READY.wait(asked).unwrap_or_else(|e| e.into_inner()),
                    }
                }
            };
            let bytes = read(page);
            READ.lock().unwrap_or_else(|e| e.into_inner()).push((page, bytes));
        });
    });
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let before = asked.len();
    asked.extend(pages);
    if asked.len() != before {
        ASKED_READY.notify_one();
    }
}

// ---- what is there

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Absent,
    /// Being read, or read and without a place.
    Asked,
    There(u32),
    /// No walk gets it from the list of this mark on; its place is still its own.
    Leaving(u32, u64),
}
/// What a frame's first list does about the pages.
#[derive(Default)]
pub struct Step {
    /// Page, place, what is in it.
    pub load: Vec<(u32, u32, Box<[u8]>)>,
    /// Page, whether the walks get it from now on.
    pub table: Vec<(u32, bool)>,
}
impl Step {
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}
/// Loads of a frame; pages on their way from the file.
const LOADS: usize = 8;
const WAITING: usize = 32;
/// Frames that may be recorded or on their way when another one's first list is given to the queue.
const GRACE: u32 = 8;
/// Frames after which new decisions are asked for where pages came, or where none can come for want of a place.
const AFRESH: u32 = 8;
const STARVED: u32 = 16;

pub struct Residency {
    state: Vec<State>,
    /// By page: the last frame a walk drew from it, and missed it.
    drawn: Vec<u32>,
    missed: Vec<u32>,
    /// It was in the pool before.
    known: Vec<bool>,
    /// Pages that were missed and are not asked for yet.
    wants: Vec<u32>,
    asked: usize,
    /// Places nobody has; those in use.
    places: Vec<u32>,
    used: u32,
    ready: VecDeque<(u32, Box<[u8]>)>,
    /// The books of the held camera, and the frame the first list came in that draws by them.
    books: VecDeque<(u64, u32)>,
    frame: u32,
    came: bool,
    fresh: u32,
    waits_since: u32,
}
impl Residency {
    pub fn new(places: u32) -> Self {
        Residency {
            state: vec![State::Absent; PAGES],
            drawn: vec![0; PAGES],
            missed: vec![0; PAGES],
            known: vec![false; PAGES],
            wants: Vec::new(),
            asked: 0,
            places: (0..places).rev().collect(),
            used: 0,
            ready: VecDeque::new(),
            books: VecDeque::new(),
            frame: 0,
            came: false,
            fresh: 0,
            waits_since: 0,
        }
    }
    /// The first frame whose walks may still be drawn by.
    fn since(&self) -> u32 {
        self.books.front().map_or(self.frame, |b| b.1).min(self.frame.saturating_sub(GRACE))
    }
    /// The GPU is through with the list of `mark`: what the walks have written down until then, two words a page (when it was
    /// drawn from last, when it was missed).
    pub fn heard(&mut self, words: &[u32], mark: u64) {
        for (page, w) in words.chunks_exact(2).enumerate() {
            self.drawn[page] = self.drawn[page].max(w[0]);
            if w[1] > self.missed[page] {
                self.missed[page] = w[1];
                if self.state[page] == State::Absent && !self.wants.contains(&(page as u32)) {
                    self.wants.push(page as u32);
                    add(N_WANTED, 1);
                }
            }
        }
        let since = self.since();
        for page in 0..self.state.len() {
            if let State::Leaving(place, at) = self.state[page] {
                // (missed since then: a walk wants it again)
                if at <= mark && self.drawn[page] < since && self.missed[page] < since {
                    self.state[page] = State::Absent;
                    self.places.push(place);
                    self.used -= 1;
                    add(N_EVICTED, 1);
                }
            }
        }
    }
    /// A frame's first list is about to be recorded, whose mark will be `mark`; `held`: the serial of the held camera's book it
    /// draws by; `most`: places that may be used. Also: whether the frames after this one are to decide anew.
    pub fn step(&mut self, frame: u32, held: u64, mark: u64, most: u32) -> (Step, bool) {
        self.step_with(frame, held, mark, most, core::mem::take(&mut *READ.lock().unwrap_or_else(|e| e.into_inner())), |pages| ask(pages.iter().copied()))
    }
    fn step_with(&mut self, frame: u32, held: u64, mark: u64, most: u32, read: Vec<Read>, ask: impl FnOnce(&[u32])) -> (Step, bool) {
        self.frame = frame;
        if self.books.back().is_none_or(|b| b.0 != held) {
            self.books.push_back((held, frame));
        }
        // (a book is drawn by until the next one is there, and by the frames on their way)
        while self.books.len() > 1 && self.books[1].1 + GRACE <= frame {
            self.books.pop_front();
        }
        for (page, bytes) in read {
            if self.state[page as usize] != State::Asked {
                continue; // (another pool's question)
            }
            self.asked = self.asked.saturating_sub(1);
            match bytes {
                Some(bytes) => self.ready.push_back((page, bytes)),
                None => {
                    // (asked for again when a walk misses it again)
                    self.state[page as usize] = State::Absent;
                    add(N_FAILED, 1);
                }
            }
        }
        let mut step = Step::default();
        let since = self.since();
        // what was to leave and is wanted, or still drawn by
        let mut leaving = 0;
        for page in 0..self.state.len() {
            if let State::Leaving(place, _) = self.state[page] {
                if self.drawn[page] >= since || self.missed[page] >= since {
                    self.state[page] = State::There(place);
                    step.table.push((page as u32, true));
                    self.came |= self.missed[page] >= since;
                    add(N_KEPT, 1);
                } else {
                    leaving += 1;
                }
            }
        }
        while step.load.len() < LOADS && self.used < most && !self.places.is_empty() {
            let (Some((page, bytes)), Some(place)) = (self.ready.pop_front(), self.places.last().copied()) else { break };
            self.places.pop();
            self.used += 1;
            self.state[page as usize] = State::There(place);
            // (whoever missed it is yet to draw from it)
            self.drawn[page as usize] = frame;
            add(N_PUBLISHED, 1);
            add(N_AGAIN, u64::from(core::mem::replace(&mut self.known[page as usize], true)));
            step.table.push((page, true));
            step.load.push((page, place, bytes));
            self.came = true;
        }
        // places for those that are left, of the pages nobody has drawn by for longest
        let over = (self.used as usize).saturating_sub(most as usize);
        let short = (self.ready.len().min(LOADS) + over).saturating_sub(leaving);
        if short != 0 {
            let mut old: Vec<(u32, u32)> = (0..self.state.len()).filter(|p| matches!(self.state[*p], State::There(_)) && self.drawn[*p] < since).map(|p| (self.drawn[p], p as u32)).collect();
            old.sort_unstable();
            for &(_, page) in old.iter().take(short) {
                let State::There(place) = self.state[page as usize] else { continue };
                self.state[page as usize] = State::Leaving(place, mark);
                step.table.push((page, false));
            }
            if old.is_empty() && self.waits_since == 0 {
                self.waits_since = frame;
            }
        } else {
            self.waits_since = 0;
        }
        // what the walks miss, the newest first
        self.wants.retain(|p| self.state[*p as usize] == State::Absent);
        self.wants.sort_unstable_by_key(|p| core::cmp::Reverse(self.missed[*p as usize]));
        let n = self.wants.len().min(WAITING.saturating_sub(self.asked + self.ready.len()));
        let now: Vec<u32> = self.wants.drain(..n).collect();
        for p in &now {
            self.state[*p as usize] = State::Asked;
        }
        self.asked += n;
        ask(&now);
        put_count(N_THERE, self.used.into());
        CyberpunkVR_VirtualGeometryPages[N_MOST].fetch_max(self.used.into(), Relaxed);
        put_count(N_WAITING, (self.wants.len() + self.asked + self.ready.len()) as u64);
        // a walk of the held camera is not made again by itself: it is when what it missed is there
        let starved = self.waits_since != 0 && self.waits_since + STARVED <= frame;
        let afresh = (self.came || starved) && self.fresh + AFRESH <= frame;
        if afresh {
            (self.came, self.fresh, self.waits_since) = (false, frame, 0);
        }
        (step, afresh)
    }
    /// The list of `mark` was not made: nothing of the step has happened.
    pub fn undo(&mut self, step: Step, mark: u64) {
        for &(page, there) in &step.table {
            let p = page as usize;
            match self.state[p] {
                State::Leaving(place, _) if !there => self.state[p] = State::There(place),
                // (it had been cleared before, by a list the queue got before this mark)
                State::There(place) if there && !step.load.iter().any(|l| l.0 == page) => self.state[p] = State::Leaving(place, mark),
                _ => {}
            }
        }
        for (page, place, bytes) in step.load.into_iter().rev() {
            self.state[page as usize] = State::Asked;
            self.places.push(place);
            self.used -= 1;
            self.ready.push_front((page, bytes));
        }
    }
    /// These pages are there at once (for tests that are not about that).
    #[cfg(test)]
    pub fn fill(&mut self, pages: impl Iterator<Item = u32>) -> Step {
        let mut step = Step::default();
        for page in pages.filter(|p| self.state[*p as usize] == State::Absent).collect::<Vec<_>>() {
            let place = self.places.pop().expect("the pool is too small");
            self.used += 1;
            self.state[page as usize] = State::There(place);
            step.table.push((page, true));
            step.load.push((page, place, read(page).unwrap()));
        }
        step
    }
    fn there(&self, page: u32) -> bool {
        self.state[page as usize] != State::Absent
    }
    /// The pages whose trees are gone are other trees' as soon as they are out of the pool.
    pub fn reclaim(&mut self) {
        reclaim(|p| self.there(p));
        self.wants.retain(|p| self.state[*p as usize] == State::Absent);
    }
}

// ---- on the GPU

pub struct Paging {
    pub residency: Residency,
    /// All pages' addresses; memory is where `heap` is mapped.
    pub pages: ID3D12Resource,
    heap: ID3D12Heap,
    places: u32,
    /// A word a page for the walks: it is there. Two words a page of theirs.
    pub table: ID3D12Resource,
    pub touched: ID3D12Resource,
}
/// Bytes of an upload a step takes at most.
pub fn upload_bytes(step: &Step) -> usize {
    step.load.len() * PAGE + step.table.len() * 4 + 64
}
impl Paging {
    /// None: the device has no memory for it, or no reserved resources whose holes may be read.
    pub unsafe fn create(device: &ID3D12Device) -> Option<Self> {
        use super::groups::gpu::buffer;
        use windows::core::w;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32).ok()?;
        if options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
            return None;
        }
        let places = (CyberpunkVR_VirtualGeometryPoolMegabytes.load(Relaxed) << 20).div_ceil(PAGE as u32).clamp(16, PAGES as u32);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: places as u64 * PAGE as u64,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: PAGE as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        if !memory::take(memory::Kind::Pages, desc.SizeInBytes) {
            return None;
        }
        let made = device.CreateHeap(&desc, &mut heap);
        let Some(heap) = heap.filter(|_| made.is_ok()) else {
            memory::gone(memory::Kind::Pages, desc.SizeInBytes);
            return None;
        };
        memory::until_gone(&heap, memory::Kind::Pages, desc.SizeInBytes);
        let _ = heap.SetName(w!("CVR VG page pool"));
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (PAGES * PAGE) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut pages: Option<ID3D12Resource> = None;
        device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut pages).ok()?;
        let pages = pages?;
        let _ = pages.SetName(w!("CVR VG pages"));
        put_count(N_POOL, places.into());
        Some(Paging {
            residency: Residency::new(places),
            pages,
            heap,
            places,
            table: buffer(device, D3D12_HEAP_TYPE_DEFAULT, PAGES * 4, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG pages that are there"))?,
            touched: buffer(device, D3D12_HEAP_TYPE_DEFAULT, PAGES * 8, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, w!("CVR VG pages drawn from"))?,
        })
    }
    /// Places that may be used now.
    pub fn most(&self) -> u32 {
        match CyberpunkVR_VirtualGeometryPoolPages.load(Relaxed) {
            0 => self.places,
            n => n.min(self.places),
        }
    }
    /// The step's copies into the list, whose upload is `data` at `address`..., from byte `at` on. (The pages are mapped by `map`
    /// before the list is given to the queue.)
    pub unsafe fn record(&self, list: &ID3D12GraphicsCommandList, step: &Step, upload: &ID3D12Resource, data: *mut u8, at: &mut usize) {
        use super::groups::gpu::transition;
        use D3D12_RESOURCE_STATE_COMMON as COMMON;
        use D3D12_RESOURCE_STATE_COPY_DEST as WRITTEN;
        use D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE as READ;
        if step.is_empty() {
            return;
        }
        if !step.load.is_empty() {
            // the memory was another page's
            let other = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING, ..Default::default() };
            list.ResourceBarrier(&[other, transition(&self.pages, COMMON, WRITTEN)]);
            *at = at.next_multiple_of(16);
            for (page, _, bytes) in &step.load {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), data.add(*at), PAGE);
                list.CopyBufferRegion(&self.pages, u64::from(*page) * PAGE as u64, upload, *at as u64, PAGE as u64);
                *at += PAGE;
            }
            list.ResourceBarrier(&[transition(&self.pages, WRITTEN, READ | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER)]);
        }
        list.ResourceBarrier(&[transition(&self.table, COMMON, WRITTEN)]);
        *at = at.next_multiple_of(4);
        for (page, there) in &step.table {
            core::ptr::copy_nonoverlapping(u32::from(*there).to_le_bytes().as_ptr(), data.add(*at), 4);
            list.CopyBufferRegion(&self.table, u64::from(*page) * 4, upload, *at as u64, 4);
            *at += 4;
        }
        list.ResourceBarrier(&[transition(&self.table, WRITTEN, READ)]);
    }
    /// The queue gives the step's pages their memory, before the list with their contents.
    pub unsafe fn map(&self, queue: *mut c_void, step: &Step) {
        use windows::core::Interface;
        let Some(queue) = ID3D12CommandQueue::from_raw_borrowed(&queue).filter(|_| !step.load.is_empty()) else { return };
        let n = step.load.len() as u32;
        let at: Vec<D3D12_TILED_RESOURCE_COORDINATE> = step.load.iter().map(|l| D3D12_TILED_RESOURCE_COORDINATE { X: l.0, ..Default::default() }).collect();
        let size = vec![D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() }; n as usize];
        let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; n as usize];
        let places: Vec<u32> = step.load.iter().map(|l| l.1).collect();
        let tiles = vec![1u32; n as usize];
        queue.UpdateTileMappings(&self.pages, n, Some(at.as_ptr()), Some(size.as_ptr()), &self.heap, n, Some(flags.as_ptr()), Some(places.as_ptr()), Some(tiles.as_ptr()), D3D12_TILE_MAPPING_FLAG_NONE);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The file and what is read of it are one for the process.
    pub fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn page(n: u8) -> Box<[u8]> {
        vec![n; PAGE].into_boxed_slice()
    }

    #[test]
    fn small_trees_share_a_page_and_large_ones_begin_one() {
        let _one = alone();
        reclaim(|_| false); // (what other tests left)
        let bytes = |n: usize, k: u8| -> Vec<u8> { (0..n).map(|i| (i as u8).wrapping_mul(31) ^ k).collect() };
        let trees: Vec<(Vec<u8>, Place)> = [20_000, 30_000, 200_000, 9_000, 65_536, 10, 5_000].iter().enumerate().map(|(k, n)| { let b = bytes(*n, k as u8); let p = put(&b, 7).unwrap(); (b, p) }).collect();
        let mut ends: Vec<(u32, u32)> = trees.iter().map(|(b, p)| (p.at, p.at + b.len() as u32)).collect();
        for (from, to) in &ends {
            assert!(from % 256 == 0 && (from % PAGE as u32 == 0 || from / PAGE as u32 == (to - 1) / PAGE as u32), "{from}..{to}");
        }
        ends.sort_unstable();
        assert!(ends.windows(2).all(|w| w[0].1 <= w[1].0));
        // (a fourth of the third tree's last page is left, and there is no tree for it that has less elsewhere)
        assert_eq!(trees[0].1.at / PAGE as u32, trees[1].1.at / PAGE as u32);
        let at = |i: usize, off: usize| { let p = trees[i].1.at as usize + off; read((p / PAGE) as u32).unwrap()[p % PAGE] };
        for (i, (b, _)) in trees.iter().enumerate() {
            for off in [0, b.len() / 2, b.len() - 1] {
                assert_eq!(at(i, off), b[off], "tree {i}, byte {off}");
            }
        }
        // a page that was read gets nothing more
        let last = put(&bytes(100, 1), 7).unwrap();
        assert!(trees.iter().all(|(_, p)| !p.pages().contains(&(last.at / PAGE as u32))));
        // it is somebody else's when its trees are gone, and when it is out of the pool
        let mine: Vec<u32> = trees.iter().flat_map(|(_, p)| p.pages()).collect();
        drop(trees);
        reclaim(|p| p == mine[0]);
        let more: Vec<Place> = (0..20).map(|_| put(&bytes(PAGE, 0), 7).unwrap()).collect();
        let theirs: Vec<u32> = more.iter().map(|p| p.at / PAGE as u32).collect();
        assert!(!theirs.contains(&mine[0]) && theirs.iter().any(|p| mine.contains(p)), "{mine:?}, then {theirs:?}");
        drop((more, last));
        reclaim(|_| false);
        assert_eq!(STORE.lock().unwrap().as_ref().unwrap().free.free(), PAGES as u64);
    }

    /// A walk of the GPU's, as the residency hears of it.
    struct World {
        r: Residency,
        words: Vec<u32>,
        there: Vec<bool>,
        memory: Vec<Option<u32>>,
        frame: u32,
        held: u64,
        asked: Vec<u32>,
    }
    impl World {
        fn new(places: u32) -> Self {
            World { r: Residency::new(places), words: vec![0; PAGES * 2], there: vec![false; PAGES], memory: vec![None; places as usize], frame: 100, held: 1, asked: Vec::new() }
        }
        /// A frame: its first list, then its walks over `pages`; what they came to. `heard`: the GPU's word comes at once.
        fn frame(&mut self, pages: &[u32], heard: bool, most: u32) -> bool {
            self.frame += 1;
            let mark = u64::from(self.frame);
            let read = self.asked.drain(..).map(|p| (p, Some(page(p as u8)))).collect();
            let mut asked = Vec::new();
            let (step, afresh) = self.r.step_with(self.frame, self.held, mark, most, read, |p| asked = p.to_vec());
            self.asked = asked;
            for (page, place, bytes) in &step.load {
                assert_eq!(bytes[0], *page as u8);
                self.memory[*place as usize] = Some(*page);
            }
            step.table.iter().for_each(|(p, is)| self.there[*p as usize] = *is);
            let all = pages.iter().all(|p| self.there[*p as usize]);
            for &p in pages {
                self.words[p as usize * 2 + usize::from(!self.there[p as usize])] = self.frame;
                if self.there[p as usize] {
                    assert!(self.memory.contains(&Some(p)), "page {p} is said to be there");
                }
            }
            if heard {
                self.r.heard(&self.words, mark);
            }
            self.held += u64::from(afresh);
            all
        }
    }

    #[test]
    fn a_missing_page_is_read_and_there_until_others_need_its_place() {
        let mut w = World::new(4);
        assert!(!w.frame(&[10, 11], true, 4));
        assert!(!w.frame(&[10, 11], true, 4), "asked for");
        assert!(w.frame(&[10, 11], true, 4), "read, and there with the next list");
        for _ in 0..20 {
            assert!(w.frame(&[10, 11], true, 4));
        }
        // four more than there is room for beside them: they come as the first two are not drawn any more
        let mut came = 0;
        for i in 0..60 {
            came = if w.frame(&[20, 21, 22, 23], true, 4) { came } else { i };
        }
        assert!((8..40).contains(&came), "{came}");
        assert!(!w.there[10] && !w.there[11]);
        // back again: read anew
        let again = CyberpunkVR_VirtualGeometryPages[N_AGAIN].load(Relaxed);
        for _ in 0..60 {
            w.frame(&[10, 11], true, 4);
        }
        assert!(w.there[10] && w.there[11] && CyberpunkVR_VirtualGeometryPages[N_AGAIN].load(Relaxed) >= again + 2);
    }

    #[test]
    fn what_a_kept_book_was_walked_with_keeps_its_place() {
        let mut w = World::new(4);
        for _ in 0..10 {
            w.frame(&[1, 2, 3, 4], true, 4);
        }
        // the held camera's walks were made once, and are drawn from in every frame since; others miss pages
        let place = |w: &World, p: u32| w.memory.iter().position(|m| *m == Some(p));
        let was: Vec<_> = (1..5).map(|p| place(&w, p)).collect();
        let held = w.held;
        for _ in 0..STARVED {
            if w.held != held {
                break;
            }
            w.frame(&[50], true, 4);
            if w.held == held {
                assert_eq!((1..5).map(|p| place(&w, p)).collect::<Vec<_>>(), was, "frame {}", w.frame);
            }
        }
        // at last new decisions are asked for; what they do not need goes, but not before the old ones are through
        for _ in 0..STARVED + 20 {
            w.frame(&[50, 1], true, 4);
        }
        assert!(w.held > held && w.there[50] && w.there[1]);
    }

    #[test]
    fn a_page_drawn_from_in_the_frame_it_was_to_leave_stays() {
        let mut w = World::new(2);
        for _ in 0..6 {
            w.frame(&[1, 2], true, 2);
        }
        w.held += 1;
        for _ in 0..GRACE + 2 {
            w.frame(&[], true, 2);
        }
        // the processor hears nothing for a while, and takes them for unused; a walk drew from one just before it was cleared
        w.frame(&[1, 7], false, 2);
        w.r.heard(&{ let mut only = vec![0; PAGES * 2]; only[15] = w.frame; only }, 0);
        for _ in 0..3 {
            w.frame(&[], false, 2);
        }
        assert!(!w.there[1] && w.there[2], "one place is asked for");
        let place = w.memory.iter().position(|m| *m == Some(1));
        w.r.heard(&w.words.clone(), w.frame.into());
        w.frame(&[], true, 2);
        assert!(w.there[1] && w.memory.iter().position(|m| *m == Some(1)) == place, "it was drawn from by a book that is still kept");
        // the other one's is free
        for _ in 0..4 {
            w.frame(&[7], true, 2);
        }
        assert!(w.there[7] && w.there[1] && !w.there[2]);
    }

    #[test]
    fn a_list_that_was_not_made_changes_nothing() {
        let mut r = Residency::new(4);
        r.heard(&{ let mut w = vec![0; 20]; w[7] = 5; w[9] = 5; w }, 1);
        let mut asked = Vec::new();
        let (step, _) = r.step_with(6, 1, 2, 4, Vec::new(), |p| asked = p.to_vec());
        asked.sort_unstable();
        assert!(step.is_empty() && asked == [3, 4]);
        let (step, _) = r.step_with(7, 1, 3, 4, vec![(3, Some(page(3))), (4, None)], |_| ());
        assert_eq!((step.load.len(), step.table.clone(), r.used), (1, vec![(3, true)], 1));
        assert_eq!(r.state[4], State::Absent, "it could not be read");
        r.undo(step, 3);
        assert_eq!((r.used, r.places.len(), r.state[3]), (0, 4, State::Asked));
        let (step, _) = r.step_with(8, 1, 4, 4, Vec::new(), |_| ());
        assert_eq!(step.load[0].0, 3);
        // to leave, and not said to anybody
        r.used = 1;
        let (step, _) = r.step_with(40, 2, 5, 0, Vec::new(), |_| ());
        let (step, _) = if step.is_empty() { r.step_with(60, 2, 6, 0, Vec::new(), |_| ()) } else { (step, false) };
        assert_eq!(step.table, [(3, false)]);
        r.undo(step, 6);
        assert!(matches!(r.state[3], State::There(_)));
    }

    #[test]
    fn a_smaller_pool_gives_up_what_is_over() {
        let mut w = World::new(8);
        for _ in 0..12 {
            w.frame(&[1, 2, 3, 4, 5, 6, 7, 8], true, 8);
        }
        assert_eq!(w.r.used, 8);
        for _ in 0..80 {
            w.held += u64::from(w.frame % 20 == 0);
            w.frame(&[1, 2], true, 3);
        }
        assert_eq!(w.r.used, 3);
        assert!(w.there[1] && w.there[2]);
    }
}
