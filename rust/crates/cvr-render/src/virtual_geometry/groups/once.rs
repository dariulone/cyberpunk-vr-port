//! One decision for every instance of a chunk, for all passes that draw it: whole, or by one walk through the chunk's tree,
//! whose index list all of them share.
//!
//! The decisions are in books. The detail an instance is drawn in hangs on the held camera (lod/lens.rs), which stays where it
//! is until the head has moved by centimetres: that book is kept as long, and its index lists are there for every frame of
//! it. Where the clusters of a large chunk are looked at one by one, for what an eye does not see of them, the book is the
//! frame's own; the detail is the same.
//!
//! What may be thinned out at all is the same for a whole frame before any of it is recorded: the chunk's tree (from the
//! frame after it came on), the chunk's being kept as it is (from the frame after somebody asked for that on), the frame's
//! own (`exact_frames`). Of the rest the first pass that comes to an instance decides, whichever thread records it, and the
//! others find what it said by the instance itself: the chunk's slot and generation and the transform, every bit of it. Two
//! instances of one chunk are two things here; the same triangles at the same place are one, whatever packet names them.

use super::Job;
use crate::virtual_geometry::lod::Seen;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

/// Books of each kind that are kept: those being recorded with or given to a queue.
const KEPT: usize = 4;
pub const BOOKS: usize = 2 * KEPT;
/// Walks in a book of the held camera's, and in a frame's. All told their numbers have 15 bits.
const HELD_CUTS: usize = 4096;
const FRAME_CUTS: usize = 2048;
pub const CUTS: usize = KEPT * (HELD_CUTS + FRAME_CUTS);
/// Room in the output for their index lists, 32 bits each.
const HELD_INDICES: u32 = 5 << 18;
const FRAME_INDICES: u32 = 3 << 17;
pub const INDICES: u32 = KEPT as u32 * (HELD_INDICES + FRAME_INDICES);
const _: () = assert!(CUTS <= 1 << 15);

/// The numbers of a book's walks: the first and how many there may be.
pub const fn numbers(book: usize) -> (usize, usize) {
    if book < KEPT { (book * HELD_CUTS, HELD_CUTS) } else { (KEPT * HELD_CUTS + (book - KEPT) * FRAME_CUTS, FRAME_CUTS) }
}
/// Its room in the output, in indices: the first and how many there are.
pub const fn room(book: usize) -> (u32, u32) {
    if book < KEPT { (book as u32 * HELD_INDICES, HELD_INDICES) } else { (KEPT as u32 * HELD_INDICES + (book - KEPT) as u32 * FRAME_INDICES, FRAME_INDICES) }
}
/// The book a walk is in.
pub fn book_of(cut: u32) -> usize {
    let held = KEPT * HELD_CUTS;
    if (cut as usize) < held { cut as usize / HELD_CUTS } else { KEPT + (cut as usize - held) / FRAME_CUTS }
}

/// An instance of a chunk, as every pass has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    pub slot: u32,
    pub generation: u32,
    pub transform: [u32; 12],
}
impl Key {
    fn hash(&self) -> u64 {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut h = u64::from(self.slot) << 32 ^ u64::from(self.generation);
        for w in self.transform.chunks_exact(2) {
            h = (h ^ (u64::from(w[0]) | u64::from(w[1]) << 32)).wrapping_mul(K);
            h ^= h >> 29;
        }
        h.wrapping_mul(K) | 1
    }
}
/// What an instance is drawn with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Whole,
    /// By the walk of this number.
    Cut(u32),
}
const SEEN_WORDS: usize = core::mem::size_of::<Seen>() / 8;
const _: () = assert!(core::mem::size_of::<Seen>() % 8 == 0);
const JOB_WORDS: usize = core::mem::size_of::<Job>() / 4;
const _: () = assert!(core::mem::size_of::<Job>() % 4 == 0);
const KEY_WORDS: usize = 14;

/// `Row::what` for `Decision::Whole`; else 1 and the walk's number. Above it, the book that says so: another one's word is
/// none yet.
const WHOLE: u32 = 0;
struct Row {
    what: AtomicU64,
    key: [AtomicU32; KEY_WORDS],
}
impl Row {
    fn store_key(&self, k: &Key) {
        self.key[0].store(k.slot, Relaxed);
        self.key[1].store(k.generation, Relaxed);
        for (dst, &src) in self.key[2..].iter().zip(&k.transform) {
            dst.store(src, Relaxed);
        }
    }
    fn load_key(&self) -> Key {
        Key {
            slot: self.key[0].load(Relaxed),
            generation: self.key[1].load(Relaxed),
            transform: core::array::from_fn(|i| self.key[2 + i].load(Relaxed)),
        }
    }
}
pub struct Book {
    /// 0: none.
    serial: AtomicU64,
    /// Set before any thread attempts to claim a tag slot so `open` never skips clearing `tags`.
    dirty: AtomicBool,
    /// `(serial << 32) | (hash32 | 1)` of the row beside it; 0: nobody's.
    tags: Box<[AtomicU64]>,
    rows: Box<[Row]>,
    taken: AtomicU32,
    jobs: Box<[[AtomicU32; JOB_WORDS]]>,
    first: u32,
    cuts: AtomicU32,
    seen: [AtomicU64; SEEN_WORDS],
}

static ALL: std::sync::LazyLock<[Book; BOOKS]> = std::sync::LazyLock::new(|| {
    core::array::from_fn(|b| {
        let (first, cuts) = numbers(b);
        // (twice as many places as decisions there may be, of which not all are walks)
        let rows = cuts * 4;
        Book {
            serial: AtomicU64::new(0),
            dirty: AtomicBool::new(false),
            tags: (0..rows).map(|_| AtomicU64::new(0)).collect(),
            rows: (0..rows).map(|_| Row { what: AtomicU64::new(0), key: core::array::from_fn(|_| AtomicU32::new(0)) }).collect(),
            taken: AtomicU32::new(0),
            jobs: (0..cuts).map(|_| core::array::from_fn(|_| AtomicU32::new(0))).collect(),
            first: first as u32,
            cuts: AtomicU32::new(0),
            seen: core::array::from_fn(|_| AtomicU64::new(0)),
        }
    })
});

/// Since the start: instances decided, of them by a walk; found again (by another pass, or another frame of the held camera);
/// left whole for want of room; books of the held camera's begun. Then what must not be: draws of an instance that went
/// another way than was decided for it, the last such frame, the last such stage. And instances whole without a question:
/// nothing coarser is allowed them, and they are in view.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupOnce: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
pub const O_DECIDED: usize = 0;
pub const O_CUT: usize = 1;
pub const O_AGAIN: usize = 2;
pub const O_NO_ROOM: usize = 3;
pub const O_BOOKS: usize = 4;
pub const O_OTHER_WAY: usize = 5;
pub const O_DIRECT: usize = 8;
/// Draws of the engine's that were given an instance's walk, and the instances in them; walks of a frame's own books.
pub const O_LATE: usize = 9;
pub const O_LATE_INSTANCES: usize = 10;
pub const O_FRAME: usize = 11;
thread_local! {
    static COUNTED: [core::cell::Cell<u64>; 12] = const { [const { core::cell::Cell::new(0) }; 12] };
}
/// (By the thread; `counted` adds it up.)
#[inline]
pub fn count(what: usize, n: u64) {
    COUNTED.with(|c| c[what].set(c[what].get() + n));
}
/// What this thread has counted goes to the others'.
pub fn counted() {
    COUNTED.with(|c| {
        for (to, n) in CyberpunkVR_VirtualGeometryGroupOnce.iter().zip(c) {
            let n = n.take();
            if n != 0 {
                to.fetch_add(n, Relaxed);
            }
        }
    });
}
/// A draw of an instance that is thinned out went as it is: the passes of this frame do not lie on each other.
pub fn other_way(frame: u64, stage: u32) {
    count(O_OTHER_WAY, 1);
    CyberpunkVR_VirtualGeometryGroupOnce[O_OTHER_WAY + 1].store(frame, Relaxed);
    CyberpunkVR_VirtualGeometryGroupOnce[O_OTHER_WAY + 2].store(stage.into(), Relaxed);
}

/// The frame of lod/mod.rs from which on, and until which, nothing is thinned out: 32 bits each.
static EXACT: AtomicU64 = AtomicU64::new(0);
/// And nothing is drawn from a file (giant.rs) either. That is another surface, which is seen to come and go: only where it has
/// to be. Mostly it is enough that the chunks concerned are kept as they are (scene.rs `keep_exact`).
static EXACT_ALL: AtomicU64 = AtomicU64::new(0);
/// `frames` from the one after `now` on draw everything as it is; one that said so already is not cut short. What a frame
/// does never changes within it.
pub fn exact_frames(now: u64, frames: u32) {
    put_exact(&EXACT, now, frames);
}
/// So do they with what has a file.
pub fn exact_frames_all(now: u64, frames: u32) {
    put_exact(&EXACT, now, frames);
    put_exact(&EXACT_ALL, now, frames);
}
fn put_exact(to: &AtomicU64, now: u64, frames: u32) {
    let next = now as u32 + 1;
    let _ = to.fetch_update(SeqCst, SeqCst, |was| {
        let (from, until) = ((was >> 32) as u32, was as u32);
        let from = if from <= next && next <= until { from } else { next };
        Some(u64::from(from) << 32 | u64::from(until.max(next + frames)))
    });
}
pub fn exact(frame: u64) -> bool {
    is_exact(&EXACT, frame)
}
pub fn exact_all(frame: u64) -> bool {
    is_exact(&EXACT_ALL, frame)
}
fn is_exact(of: &AtomicU64, frame: u64) -> bool {
    let is = of.load(SeqCst);
    ((is >> 32) as u32..is as u32).contains(&(frame as u32))
}

/// Somebody has a reason for new decisions: the next frame begins a book.
static AFRESH: AtomicBool = AtomicBool::new(false);
pub fn afresh() {
    AFRESH.store(true, Relaxed);
}
/// The books a frame draws with: the held camera's, and its own (serials; 0: none).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Pair {
    pub held: u64,
    pub own: u64,
}
impl Pair {
    /// The serial of the book at this place, for who draws with these.
    pub fn of(&self, place: usize) -> u64 {
        if is_own(place) { self.own } else { self.held }
    }
}
/// A frame's own book is at this place.
pub fn is_own(place: usize) -> bool {
    place >= KEPT
}
fn index(serial: u64, own: bool) -> usize {
    (serial as usize % KEPT) + if own { KEPT } else { 0 }
}
/// A frame begins: nobody records it yet, and nobody records the one four before it. `was`: the last one's books; `moved`:
/// its held camera is another one. `seen`: all the frame's own walks ask; those of the held camera are kept for others, whose
/// eyes look elsewhere, and only leave out details.
pub fn begin(frame: u64, was: Pair, moved: bool, seen: &Seen) -> Pair {
    let full = book(was.held, false).is_none_or(|b| b.cuts.load(Relaxed) as usize * 4 > b.jobs.len() * 3 || b.taken.load(Relaxed) as usize * 4 > b.rows.len() * 3 / 2);
    let mut held = was.held;
    if AFRESH.swap(false, Relaxed) || moved || full {
        held += 1;
        count(O_BOOKS, 1);
        ALL[index(held, false)].open(held, &Seen { how: seen.how & (super::ERRORS | super::GAZE), ..*seen });
    }
    ALL[index(frame, true)].open(frame, seen);
    Pair { held, own: frame }
}
/// A book, while it is there.
pub fn book(serial: u64, own: bool) -> Option<&'static Book> {
    let b = &ALL[index(serial, own)];
    (serial != 0 && b.serial.load(SeqCst) == serial).then_some(b)
}
/// The book of this place, and its serial (0: none).
pub fn at(place: usize) -> (&'static Book, u64) {
    (&ALL[place], ALL[place].serial.load(SeqCst))
}

impl Book {
    fn open(&self, serial: u64, seen: &Seen) {
        self.serial.store(0, SeqCst);
        let dirty = self.dirty.swap(false, AcqRel);
        if dirty || self.taken.swap(0, Relaxed) != 0 {
            self.tags.iter().for_each(|t| t.store(0, Relaxed));
        }
        self.taken.store(0, Relaxed);
        self.cuts.store(0, Relaxed);
        // SAFETY: `Seen` is `#[repr(C)]` plain numbers with zero padding and a multiple of 8 bytes.
        let words: [u64; SEEN_WORDS] = unsafe { core::mem::transmute(*seen) };
        for (dst, src) in self.seen.iter().zip(words) {
            dst.store(src, Relaxed);
        }
        self.serial.store(serial, SeqCst);
    }
    /// Snapshot of `seen` verified to belong to `expected_serial`.
    pub fn seen_for(&self, expected_serial: u64) -> Option<Seen> {
        if expected_serial == 0 || self.serial.load(Acquire) != expected_serial {
            return None;
        }
        let words: [u64; SEEN_WORDS] = core::array::from_fn(|i| self.seen[i].load(Relaxed));
        core::sync::atomic::fence(Acquire);
        // SAFETY: words written by `open` under the same non-zero serial.
        (self.serial.load(Relaxed) == expected_serial).then(|| unsafe { core::mem::transmute::<[u64; SEEN_WORDS], Seen>(words) })
    }
    pub fn seen(&self) -> Seen {
        loop {
            let s = self.serial.load(Acquire);
            if s == 0 {
                return Seen::default();
            }
            if let Some(seen) = self.seen_for(s) {
                return seen;
            }
            core::hint::spin_loop();
        }
    }
    /// A walk of this book, verified against `expected_serial`.
    pub fn job_for(&self, expected_serial: u64, cut: u32) -> Option<Job> {
        if expected_serial == 0 || self.serial.load(Acquire) != expected_serial {
            return None;
        }
        let idx = cut.checked_sub(self.first)? as usize;
        let slot = self.jobs.get(idx)?;
        let words: [u32; JOB_WORDS] = core::array::from_fn(|i| slot[i].load(Relaxed));
        core::sync::atomic::fence(Acquire);
        // SAFETY: `Job` is `#[repr(C)]` plain 32-bit words with zero padding.
        (self.serial.load(Relaxed) == expected_serial).then(|| unsafe { core::mem::transmute::<[u32; JOB_WORDS], Job>(words) })
    }
    /// A walk of this book, by its number.
    pub fn job(&self, cut: u32) -> Job {
        let s = self.serial.load(Acquire);
        self.job_for(s, cut).unwrap_or_default()
    }
    fn said(&self, row: &Row, expected_serial: u64) -> Option<Decision> {
        let (now, mut spins) = (expected_serial as u32, 0u32);
        loop {
            let what = row.what.load(Acquire);
            if (what >> 32) as u32 == now {
                return Some(match what as u32 {
                    WHOLE => Decision::Whole,
                    n => Decision::Cut(n - 1),
                });
            }
            if self.serial.load(Acquire) != expected_serial {
                return None;
            }
            // (the thread that decides is a few stores from its end, unless it lost its core)
            spins += 1;
            if spins > 200 { std::thread::yield_now() } else { core::hint::spin_loop() }
        }
    }
    /// What the instance is drawn with for `expected_serial`: what was said before, or `make`'s answer: None whole, else its
    /// walk, whose number is filled in here. Returns `Decision::Whole` if the book has moved on to another serial.
    pub fn decide_for(&self, expected_serial: u64, key: &Key, make: impl FnOnce() -> Option<Job>) -> Decision {
        if expected_serial == 0 || self.serial.load(Acquire) != expected_serial {
            return Decision::Whole;
        }
        let hash = key.hash();
        let tag = (expected_serial << 32) | (hash & 0xFFFF_FFFF) | 1;
        for i in 0..self.rows.len() {
            let at = (hash >> 40) as usize + i & (self.rows.len() - 1);
            let row = &self.rows[at];
            let mut t = self.tags[at].load(Acquire);
            if t == 0 {
                if self.serial.load(Acquire) != expected_serial {
                    return Decision::Whole;
                }
                self.dirty.store(true, Release);
                match self.tags[at].compare_exchange(0, tag, AcqRel, Acquire) {
                    Ok(_) => {
                        if self.serial.load(Acquire) != expected_serial {
                            return Decision::Whole;
                        }
                        row.store_key(key);
                        // (what is left whole for want of a place has one, too: the next pass has to find it)
                        let full = self.taken.fetch_add(1, Relaxed) as usize >= self.rows.len() / 2;
                        let decision = if full { None } else { make() }.map_or(Decision::Whole, |job| self.cut(expected_serial, job));
                        let what = match decision {
                            Decision::Whole => WHOLE,
                            Decision::Cut(n) => n + 1,
                        };
                        row.what.store(u64::from(what) | (expected_serial << 32), Release);
                        if self.serial.load(Acquire) != expected_serial {
                            return Decision::Whole;
                        }
                        count(O_NO_ROOM, full.into());
                        count(O_DECIDED, 1);
                        count(O_CUT, u64::from(decision != Decision::Whole));
                        return decision;
                    }
                    Err(now) => t = now,
                }
            }
            if t == tag {
                let Some(said) = self.said(row, expected_serial) else {
                    return Decision::Whole;
                };
                let stored = row.load_key();
                core::sync::atomic::fence(Acquire);
                if self.serial.load(Acquire) != expected_serial {
                    return Decision::Whole;
                }
                if stored == *key {
                    count(O_AGAIN, 1);
                    return said;
                }
            }
        }
        Decision::Whole
    }
    /// What the instance is drawn with: what was said before, or `make`'s answer: None whole, else its walk, whose number is
    /// filled in here.
    pub fn decide(&self, key: &Key, make: impl FnOnce() -> Option<Job>) -> Decision {
        self.decide_for(self.serial.load(Acquire), key, make)
    }
    fn cut(&self, expected_serial: u64, mut job: Job) -> Decision {
        if self.serial.load(Acquire) != expected_serial {
            return Decision::Whole;
        }
        let Ok(number) = self.cuts.fetch_update(Relaxed, Relaxed, |n| ((n as usize) < self.jobs.len()).then_some(n + 1)) else {
            count(O_NO_ROOM, 1);
            return Decision::Whole;
        };
        job.cut = self.first + number;
        // SAFETY: `Job` is `#[repr(C)]` plain 32-bit words with zero padding.
        let words: [u32; JOB_WORDS] = unsafe { core::mem::transmute(job) };
        for (dst, src) in self.jobs[number as usize].iter().zip(words) {
            dst.store(src, Relaxed);
        }
        core::sync::atomic::fence(Release);
        if self.serial.load(Acquire) != expected_serial {
            return Decision::Whole;
        }
        Decision::Cut(job.cut)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn key(slot: u32, x: u32) -> Key {
        let mut transform = [0; 12];
        transform[3] = x;
        Key { slot, generation: 7, transform }
    }
    /// Books nobody has used, for a test that needs its own.
    pub fn fresh(seen: &Seen) -> Pair {
        static NEXT: AtomicU64 = AtomicU64::new(1000);
        let n = NEXT.fetch_add(1, Relaxed);
        begin(n, Pair { held: n, own: 0 }, true, seen)
    }

    #[test]
    fn a_frame_decides_once_for_an_instance_whoever_asks_first() {
        let _one = super::super::tests::alone();
        let books = fresh(&Seen::default());
        for (serial, own) in [(books.held, false), (books.own, true)] {
            let f = book(serial, own).unwrap();
            // eight passes at once, each with the same instances in an order of its own; every other one would leave them whole
            const N: usize = 1500;
            let all: Vec<Vec<(u32, Decision)>> = std::thread::scope(|s| {
                let threads: Vec<_> = (0..8u32).map(|t| s.spawn(move || {
                    let mut said = Vec::new();
                    for i in 0..N as u32 {
                        let i = (i * 7 + t * 1111) % N as u32;
                        said.push((i, f.decide(&key(i % 10, i), || (t % 2 == 0).then(Job::default))));
                    }
                    said.sort_unstable_by_key(|s| s.0);
                    said
                })).collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert!(all.iter().all(|a| *a == all[0]), "every pass draws an instance the same way");
            // each walk is one instance's
            let cuts: Vec<u32> = all[0].iter().filter_map(|(_, d)| match d { Decision::Cut(c) => Some(*c), Decision::Whole => None }).collect();
            assert_eq!(cuts.iter().collect::<std::collections::HashSet<_>>().len(), cuts.len());
            assert!(cuts.iter().all(|c| f.job(*c).cut == *c && book_of(*c) == index(serial, own)));
            // ten instances share a slot, and are told apart; another generation of it is another chunk
            assert_eq!(f.decide(&key(3, 13), || panic!()), all[0][13].1);
            assert_eq!(f.decide(&Key { generation: 8, ..key(3, 13) }, || None), Decision::Whole);
            assert_eq!(f.decide(&Key { generation: 8, ..key(3, 13) }, || panic!()), Decision::Whole);
        }
    }

    #[test]
    fn the_held_cameras_book_is_kept_until_it_moves() {
        let _one = super::super::tests::alone();
        let seen = Seen::default();
        let first = fresh(&seen);
        let said = book(first.held, false).unwrap().decide(&key(1, 1), || Some(Job::default()));
        let mut now = first;
        for k in 1..10 {
            now = begin(first.own + k, now, false, &seen);
            assert_eq!(now, Pair { held: first.held, own: first.own + k });
            assert_eq!(book(now.held, false).unwrap().decide(&key(1, 1), || panic!()), said);
            assert_eq!(book(now.own, true).unwrap().decide(&key(1, 1), || None), Decision::Whole);
        }
        // it moves: another book, and the old one is there for who still has it
        let next = begin(now.own + 1, now, true, &seen);
        assert_eq!(next.held, first.held + 1);
        assert_eq!(book(next.held, false).unwrap().decide(&key(1, 1), || None), Decision::Whole);
        assert!(book(first.held, false).is_some() && book(now.own - 3, true).is_none() && book(now.own - 2, true).is_some());
        // somebody asks for new decisions
        afresh();
        assert_eq!(begin(next.own + 1, next, false, &seen).held, first.held + 2);
        assert_eq!(begin(next.own + 2, Pair { held: first.held + 2, own: 0 }, false, &seen).held, first.held + 2);
    }

    #[test]
    fn what_there_is_no_room_for_is_whole_in_every_pass() {
        let _one = super::super::tests::alone();
        let seen = Seen::default();
        let books = fresh(&seen);
        let f = book(books.held, false).unwrap();
        let many: Vec<Decision> = (0..HELD_CUTS as u32 + 100).map(|i| f.decide(&key(2, i), || Some(Job::default()))).collect();
        assert_eq!(many.iter().filter(|d| **d != Decision::Whole).count(), HELD_CUTS);
        assert!((0..HELD_CUTS as u32 + 100).map(|i| f.decide(&key(2, i), || panic!("decided anew"))).eq(many));
        // half of the places are taken: what comes then is whole, and stays so, until there is none left at all
        for i in 0..f.rows.len() as u32 {
            f.decide(&key(3, i), || None);
        }
        for i in 0..2 {
            assert_eq!(f.decide(&key(9, i), || Some(Job::default())), Decision::Whole);
        }
        // a book that is nearly full is not kept
        assert_eq!(begin(books.own + 1, books, false, &seen).held, books.held + 1);
    }

    #[test]
    fn numbers_and_rooms_are_nobody_elses() {
        let (mut cuts, mut indices) = (0, 0);
        for b in 0..BOOKS {
            assert_eq!((numbers(b).0, room(b).0), (cuts, indices));
            (cuts, indices) = (cuts + numbers(b).1, indices + room(b).1);
            assert_eq!((book_of(numbers(b).0 as u32), book_of(cuts as u32 - 1)), (b, b));
        }
        assert_eq!((cuts, indices), (CUTS, INDICES));
    }

    #[test]
    fn a_frame_that_draws_everything_as_it_is_does_so_from_its_beginning() {
        let was = EXACT.swap(0, SeqCst);
        exact_frames(100, 3);
        assert_eq!([99, 100, 101, 103, 104].map(exact), [false, false, true, true, false]);
        // asked for again in the middle
        exact_frames(102, 3);
        assert_eq!([101, 102, 105, 106].map(exact), [true, true, true, false]);
        exact_frames(200, 1);
        assert_eq!([105, 200, 201, 202].map(exact), [false, false, true, false]);
        // what is drawn from files goes on, unless it is said of that, too
        let files = EXACT_ALL.swap(0, SeqCst);
        exact_frames(300, 2);
        assert_eq!([301, 302, 303].map(|f| (exact(f), exact_all(f))), [(true, false), (true, false), (false, false)]);
        exact_frames_all(301, 2);
        assert_eq!([301, 302, 303, 304].map(|f| (exact(f), exact_all(f))), [(true, false), (true, true), (true, true), (false, false)]);
        EXACT_ALL.store(files, SeqCst);
        EXACT.store(was, SeqCst);
    }

    #[test]
    fn decide_for_and_said_never_spin_when_book_reopens() {
        let _one = super::super::tests::alone();
        let seen = Seen::default();
        let books = fresh(&seen);
        let b = book(books.own, true).unwrap();
        let k = key(42, 99);
        // Simulate a stale writer that claimed the tag slot for `books.own` without writing `what`, then book reopens.
        let hash = k.hash();
        let at = (hash >> 40) as usize & (b.rows.len() - 1);
        let tag = (books.own << 32) | (hash & 0xFFFF_FFFF) | 1;
        b.dirty.store(true, Release);
        b.tags[at].store(tag, Release);
        // Reopen the same book slot `KEPT` frames later: `dirty` guarantees `tags` is cleared.
        let reopened = begin(books.own + KEPT as u64, books, false, &seen);
        assert_eq!(b.tags[at].load(Acquire), 0);
        // A delayed thread holding the old serial immediately gets `Decision::Whole` without spinning or writing.
        assert_eq!(b.decide_for(books.own, &k, || panic!("must not run make on stale serial")), Decision::Whole);
        assert!(b.seen_for(books.own).is_none());
        assert!(b.seen_for(reopened.own).is_some());
    }
}
