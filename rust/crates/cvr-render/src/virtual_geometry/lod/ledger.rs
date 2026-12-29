//! What became of every decision, from the batch the engine asked about to the GPU's fence, and through it: which frame's
//! index lists nobody reads any more.
//!
//! A list's recording is one thing from its first draw of ours until the list is reset: it has a number no other
//! recording ever gets (the list's address comes again, the number does not). It may be reset without being submitted
//! (then its draws are discarded, never completed) or submitted more than once (each time counts, as the GPU does it
//! each time). Every queue has a fence of its own.

use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Draw calls, instances, triangles of the engine's own index lists and of those that were drawn.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Sum {
    pub calls: u64,
    pub instances: u64,
    pub source: u64,
    pub drawn: u64,
}
impl Sum {
    pub fn add(&mut self, o: Sum) {
        self.calls += o.calls;
        self.instances += o.instances;
        self.source += o.source;
        self.drawn += o.drawn;
    }
}
/// The export's rows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum Row {
    /// Batches of the main view a level or an omission was looked for.
    Requested = 0,
    /// Those a plan with fewer triangles was made for.
    Planned = 1,
    /// Draws of the engine's that were replaced as planned.
    Accepted = 2,
    /// Planned draws that went as the engine sent them after all: each one is a fault, for other passes may not have.
    Refused = 3,
    /// Draw calls of ours written into command lists.
    Recorded = 4,
    /// The same in lists given to a queue, each time they are.
    Submitted = 5,
    /// The same behind a fence the GPU has passed.
    Completed = 6,
    /// Recorded into a list that was reset before it was given to a queue.
    Discarded = 7,
}
pub const ROWS: usize = 8;

/// What a recording holds: written by whichever thread writes the list, read when it is given to a queue.
#[derive(Default, Debug)]
pub struct Held([AtomicU64; 4]);
impl Held {
    #[inline]
    pub fn add(&self, s: Sum) {
        for (to, n) in self.0.iter().zip([s.calls, s.instances, s.source, s.drawn]) {
            to.fetch_add(n, Relaxed);
        }
    }
    fn sum(&self) -> Sum {
        let [calls, instances, source, drawn] = [0, 1, 2, 3].map(|i| self.0[i].load(Relaxed));
        Sum { calls, instances, source, drawn }
    }
}
/// A recording of a command list with draws of ours in it.
#[derive(Clone, Debug)]
struct Recording {
    number: u64,
    epoch: u64,
    /// The first frame whose index lists it reads.
    frame: u64,
    submits: u32,
    held: Arc<Held>,
}
#[derive(Debug)]
struct Submission {
    queue: usize,
    /// What the queue's fence has to reach; None: it could not be told to (over when a later submission of its queue is).
    value: Option<u64>,
    epoch: u64,
    frame: u64,
    sum: Sum,
}
/// The books themselves, without a device.
#[derive(Default)]
pub struct Books {
    epoch: u64,
    next: u64,
    lists: HashMap<usize, Recording>,
    flying: Vec<Submission>,
    rows: [Sum; ROWS],
    pub resubmitted: u64,
    pub unknown: u64,
    pub last_completed_frame: u64,
}
impl Books {
    /// Everything counted from here on is another epoch's: rows start at zero, and what is still on its way counts for
    /// none of them (but is waited for all the same).
    pub fn new_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.rows = [Sum::default(); ROWS];
        self.resubmitted = 0;
        self.epoch
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn count(&mut self, epoch: u64, row: Row, sum: Sum) {
        if epoch == self.epoch {
            self.rows[row as usize].add(sum);
        }
    }
    /// A list gets a draw of ours: its recording, a new one when it is the first since it was reset.
    pub fn begin(&mut self, list: usize, frame: u64) -> Arc<Held> {
        let (epoch, next) = (self.epoch, &mut self.next);
        let r = self.lists.entry(list).or_insert_with(|| {
            *next += 1;
            Recording { number: *next, epoch, frame, submits: 0, held: Arc::default() }
        });
        r.frame = r.frame.min(frame);
        r.held.clone()
    }
    /// The number of a list's recording: no other one ever has it.
    pub fn number(&self, list: usize) -> Option<u64> {
        self.lists.get(&list).map(|r| r.number)
    }
    /// A list was reset or is gone; whether it had draws of ours.
    pub fn reset(&mut self, list: usize) -> bool {
        let Some(r) = self.lists.remove(&list) else { return false };
        if r.submits == 0 {
            self.count(r.epoch, Row::Discarded, r.held.sum());
        }
        true
    }
    /// Lists were given to a queue. `signal`: tells the queue's fence to follow; what it will be, or None if that failed.
    pub fn executed(&mut self, queue: usize, lists: &[usize], signal: impl FnOnce() -> Option<u64>) {
        let mut parts: Vec<(u64, u64, Sum)> = Vec::new();
        for list in lists {
            let Some(r) = self.lists.get_mut(list) else { continue };
            r.submits += 1;
            self.resubmitted += u64::from(r.submits > 1);
            parts.push((r.epoch, r.frame, r.held.sum()));
        }
        if parts.is_empty() {
            return;
        }
        let value = signal();
        self.unknown += u64::from(value.is_none());
        if value.is_some() {
            // a queue does what it is given in order: what is behind this one's end is behind theirs
            self.flying.iter_mut().filter(|s| s.queue == queue && s.value.is_none()).for_each(|s| s.value = value);
        }
        for (epoch, frame, sum) in parts {
            self.count(epoch, Row::Submitted, sum);
            self.flying.push(Submission { queue, value, epoch, frame, sum });
        }
    }
    /// The queues' fences have come this far.
    pub fn poll(&mut self, reached: impl Fn(usize) -> u64) {
        let mut done = Vec::new();
        self.flying.retain(|s| {
            let over = s.value.is_some_and(|v| reached(s.queue) >= v);
            if over {
                done.push((s.epoch, s.frame, s.sum));
            }
            !over
        });
        for (epoch, frame, sum) in done {
            self.count(epoch, Row::Completed, sum);
            self.last_completed_frame = self.last_completed_frame.max(frame);
        }
    }
    /// The device is gone, and with it everything that was on its way.
    pub fn device_lost(&mut self) {
        self.lists.clear();
        self.flying.clear();
        self.new_epoch();
    }
    /// No index list of a frame before this one is read by a list that was not reset or by the GPU.
    pub fn oldest_frame(&self) -> u64 {
        self.lists.values().map(|r| r.frame).chain(self.flying.iter().map(|s| s.frame)).min().unwrap_or(u64::MAX)
    }
    pub fn sizes(&self) -> [u64; 2] {
        [self.lists.len() as u64, self.flying.len() as u64]
    }
    pub fn rows(&self) -> &[Sum; ROWS] {
        &self.rows
    }
}

// ---- the process' books

static BOOKS: Mutex<Option<Books>> = Mutex::new(None);
/// A list with draws of ours exists: the hooks of every reset and submission look no further without one.
static ANY: AtomicBool = AtomicBool::new(false);
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// Recordings that ended: what a thread remembers of its list may be about one of them.
static ENDED: AtomicU64 = AtomicU64::new(0);
pub fn books<T>(f: impl FnOnce(&mut Books) -> T) -> T {
    let mut guard = BOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let b = guard.get_or_insert_with(Books::default);
    let result = f(b);
    EPOCH.store(b.epoch, Relaxed);
    ANY.store(!b.lists.is_empty(), Release);
    result
}

/// A list with draws of ours exists.
#[inline]
pub fn any() -> bool {
    ANY.load(Acquire)
}

struct Mine {
    epoch: u64,
    rows: [Sum; 5],
    verdicts: [u64; 4],
    /// The list this thread writes and its recording, as of `ended`.
    list: usize,
    held: Option<Arc<Held>>,
    ended: u64,
}
thread_local! {
    static MINE: UnsafeCell<Mine> = const { UnsafeCell::new(Mine {
        epoch: 0, rows: [Sum { calls: 0, instances: 0, source: 0, drawn: 0 }; 5], verdicts: [0; 4], list: 0, held: None, ended: 0,
    }) };
}
/// Counts a decision (one of the first five rows); entered when the thread's list is closed or its next one begun.
#[inline]
pub fn note(row: Row, sum: Sum) {
    MINE.with(|m| {
        // SAFETY: this thread's own, not held over another call.
        let m = unsafe { &mut *m.get() };
        let epoch = EPOCH.load(Relaxed);
        if m.epoch != epoch {
            m.epoch = epoch;
            m.rows = Default::default();
        }
        m.rows[row as usize].add(sum);
    });
}
/// Batches by what their material's contract allows (`Verdict`), and chunks two contracts met on (with the check on).
static VERDICTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[inline]
pub fn note_verdict(which: usize) {
    // SAFETY: as in `note`.
    MINE.with(|m| unsafe { (*m.get()).verdicts[which] += 1 });
}
fn enter(m: &mut Mine) {
    for (to, n) in VERDICTS.iter().zip(core::mem::take(&mut m.verdicts)).filter(|(_, n)| *n != 0) {
        to.fetch_add(n, Relaxed);
    }
    let rows = core::mem::take(&mut m.rows);
    if rows.iter().all(|r| *r == Sum::default()) {
        return;
    }
    books(|b| {
        for (row, sum) in [Row::Requested, Row::Planned, Row::Accepted, Row::Refused, Row::Recorded].into_iter().zip(rows) {
            b.count(m.epoch, row, sum);
        }
    });
}
/// A draw of ours is about to be written into a list; true when the list is new to the books.
#[inline]
pub fn writing(list: usize, frame: u64) -> bool {
    MINE.with(|m| {
        // SAFETY: as in `note`.
        let m = unsafe { &mut *m.get() };
        let ended = ENDED.load(Acquire);
        if m.list == list && m.ended == ended && m.held.is_some() {
            return false; // (frames only grow: its first one stands)
        }
        enter(m);
        (m.held, m.list, m.ended) = (Some(books(|b| b.begin(list, frame))), list, ended);
        true
    })
}
#[inline]
pub fn wrote(sum: Sum) {
    MINE.with(|m| {
        // SAFETY: as in `note`.
        if let Some(held) = unsafe { &(*m.get()).held } {
            held.add(sum);
        }
    });
    note(Row::Recorded, sum);
}
/// The list was closed by the thread that wrote it.
#[inline]
pub fn closed(list: usize) {
    MINE.with(|m| {
        // SAFETY: as in `note`.
        let m = unsafe { &mut *m.get() };
        enter(m);
        if m.list == list {
            (m.list, m.held) = (0, None);
        }
    });
}
/// The list was reset (or freed).
#[inline]
pub fn reset(list: usize) {
    MINE.with(|m| {
        // SAFETY: as in `note`.
        let m = unsafe { &mut *m.get() };
        if m.list == list {
            (m.list, m.held) = (0, None);
        }
    });
    if ANY.load(Acquire) && books(|b| b.reset(list)) {
        ENDED.fetch_add(1, Release);
    }
}

// ---- threads between the choice and the draw

const THREADS: usize = 256;
const IDLE: u64 = u64::MAX;
#[repr(align(64))]
struct Making(AtomicU64);
/// The frame each recording thread is making a draw of just now.
static MAKING: [Making; THREADS] = [const { Making(AtomicU64::new(IDLE)) }; THREADS];
static FREE_SLOTS: [AtomicU64; THREADS / 64] = [const { AtomicU64::new(u64::MAX) }; THREADS / 64];

fn acquire_slot() -> Option<usize> {
    for (word, bits) in FREE_SLOTS.iter().enumerate() {
        let mut cur = bits.load(Relaxed);
        while cur != 0 {
            let bit = cur.trailing_zeros() as usize;
            match bits.compare_exchange_weak(cur, cur & !(1u64 << bit), AcqRel, Relaxed) {
                Ok(_) => return Some(word * 64 + bit),
                Err(next) => cur = next,
            }
        }
    }
    None
}
struct SlotGuard(Cell<Option<usize>>);
impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Some(s) = self.0.get() {
            MAKING[s].0.store(IDLE, Release);
            FREE_SLOTS[s / 64].fetch_or(1u64 << (s % 64), Release);
        }
    }
}
thread_local! {
    static SLOT: SlotGuard = const { SlotGuard(Cell::new(None)) };
}
/// This thread reads index lists and entries of `frame` until `made`: true when `now` still says so afterwards (whoever
/// frees something of `frame` looks here after the next one was announced). False: too many threads, nothing is read.
#[inline]
pub fn making(frame: u64, now: impl Fn() -> u64) -> bool {
    SLOT.with(|g| {
        let s = match g.0.get() {
            Some(s) => s,
            None => {
                let Some(s) = acquire_slot() else { return false };
                g.0.set(Some(s));
                s
            }
        };
        MAKING[s].0.store(frame, SeqCst);
        core::sync::atomic::fence(SeqCst);
        now() == frame
    })
}
#[inline]
pub fn made() {
    SLOT.with(|g| {
        if let Some(s) = g.0.get() {
            MAKING[s].0.store(IDLE, Release);
        }
    });
}
/// Nothing reads an index list of a frame before this one any more: no thread, no list, no queue.
pub fn oldest_frame() -> u64 {
    core::sync::atomic::fence(SeqCst);
    let threads = MAKING.iter().map(|m| m.0.load(SeqCst)).min().unwrap_or(IDLE);
    threads.min(books(|b| b.oldest_frame()))
}

// ---- the export

const HEAD: usize = 16;
const TAIL: usize = HEAD + ROWS * 4;
const WORDS: usize = TAIL + 4;
/// Version 1: [0] the version, [1] the number of words, [2] odd while it is written, [3] the device's epoch, [4] the
/// scene's, [5] the books' (a mode switched, a device lost: rows start at zero), [6] the mode drawn with, [7] the frame, [8]
/// the last frame whose draws the GPU has finished, [9] lists with draws of ours, [10] submissions on their way, [11]
/// submissions whose fence could not be asked for, [12] lists submitted again without a reset, [13] presents, [14] numbers
/// of pipelines given / unknown to the contracts (32 bits each), [15] whose shader allowed less / packets of other
/// element managers. From [16] the
/// rows (`Row`), four words each (`Sum`), all since the epoch began. Behind them, since the start: batches by contract
/// (stock, hide, levels) and chunks two contracts met on in one frame.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodLedger: [AtomicU64; WORDS] = [const { AtomicU64::new(0) }; WORDS];
/// Once a present, in every mode: with mode 6 off, an epoch of its own that counts nothing.
pub fn publish(device: u64, scene: u64, mode: u32, frame: u64) {
    let out = &CyberpunkVR_VirtualGeometryLodLedger;
    let given = &super::contract::GIVEN;
    let g = |i: usize| given[i].load(Relaxed) & 0xFFFF_FFFF;
    let (epoch, rows, [lists, flying], completed, unknown, again) = books(|b| (b.epoch, b.rows, b.sizes(), b.last_completed_frame, b.unknown, b.resubmitted));
    let n = out[2].load(Relaxed);
    out[2].store(n + 1, Relaxed);
    core::sync::atomic::fence(Release);
    let head = [1, WORDS as u64, n + 1, device, scene, epoch, u64::from(mode), frame, completed, lists, flying, unknown, again, out[13].load(Relaxed) + 1, g(0) << 32 | g(1), g(2) << 32 | super::contract::OTHERS.load(Relaxed) & 0xFFFF_FFFF];
    for (i, v) in head.into_iter().enumerate().filter(|(i, _)| *i != 2) {
        out[i].store(v, Relaxed);
    }
    for (to, r) in out[HEAD..TAIL].chunks(4).zip(rows) {
        for (to, v) in to.iter().zip([r.calls, r.instances, r.source, r.drawn]) {
            to.store(v, Relaxed);
        }
    }
    for (to, v) in out[TAIL..].iter().zip(&VERDICTS) {
        to.store(v.load(Relaxed), Relaxed);
    }
    out[2].store(n + 2, Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    const ONE: Sum = Sum { calls: 1, instances: 2, source: 30, drawn: 10 };
    fn row(b: &Books, r: Row) -> u64 {
        b.rows[r as usize].calls
    }

    #[test]
    fn a_list_reset_before_it_is_sent_completes_nothing() {
        let mut b = Books::default();
        let old = b.begin(0x10, 5);
        old.add(ONE);
        let n = b.number(0x10);
        b.reset(0x10);
        // the same address, another recording
        b.begin(0x10, 6).add(ONE);
        assert_ne!(n, b.number(0x10));
        old.add(ONE); // a late word about the old one
        b.executed(1, &[0x10], || Some(1));
        b.poll(|_| 1);
        assert_eq!([Row::Submitted, Row::Completed, Row::Discarded].map(|r| row(&b, r)), [1, 1, 1]);
    }
    #[test]
    fn a_list_sent_twice_is_drawn_twice_and_read_until_both_are_over() {
        let mut b = Books::default();
        b.begin(0x10, 5).add(ONE);
        b.executed(1, &[0x10], || Some(1));
        b.executed(1, &[0x10], || Some(2));
        b.reset(0x10);
        b.poll(|_| 1);
        assert_eq!((row(&b, Row::Completed), b.oldest_frame()), (1, 5));
        b.poll(|_| 2);
        assert_eq!((row(&b, Row::Submitted), row(&b, Row::Completed), row(&b, Row::Discarded), b.resubmitted), (2, 2, 0, 1));
        assert_eq!(b.oldest_frame(), u64::MAX);
    }
    #[test]
    fn every_queue_and_every_list_is_waited_for() {
        let mut b = Books::default();
        for (list, frame) in [(0x10, 5), (0x20, 6), (0x30, 7)] {
            b.begin(list, frame).add(ONE);
        }
        b.executed(1, &[0x10, 0x99], || Some(8));
        b.executed(2, &[0x20], || Some(3));
        b.reset(0x10);
        b.reset(0x20);
        // the first queue is far ahead: it says nothing about the second
        b.poll(|q| if q == 1 { 100 } else { 2 });
        assert_eq!(b.oldest_frame(), 6);
        b.poll(|_| 3);
        assert_eq!(b.oldest_frame(), 7, "a list nobody has sent yet, however old");
        b.reset(0x30);
        assert_eq!(b.oldest_frame(), u64::MAX);
    }
    #[test]
    fn what_could_not_be_signalled_is_over_when_its_queue_says_so_and_not_before() {
        let mut b = Books::default();
        b.begin(0x10, 5).add(ONE);
        b.executed(1, &[0x10], || None);
        b.reset(0x10);
        b.poll(|_| u64::MAX - 1);
        assert_eq!((row(&b, Row::Submitted), row(&b, Row::Completed), b.unknown, b.oldest_frame()), (1, 0, 1, 5));
        // another queue's word is none; a later one of its own is
        for (list, queue, value) in [(0x20, 2, 50), (0x30, 1, 7)] {
            b.begin(list, 9).add(ONE);
            b.executed(queue, &[list], || Some(value));
            b.reset(list);
            assert_eq!(b.oldest_frame(), 5);
            b.poll(|q| if q == 2 { 50 } else { 6 });
        }
        assert_eq!(b.oldest_frame(), 5);
        b.poll(|_| 50);
        assert_eq!((row(&b, Row::Completed), b.oldest_frame()), (3, u64::MAX));
        b.begin(0x40, 11).add(ONE);
        b.executed(1, &[0x40], || None);
        b.device_lost();
        assert_eq!(b.oldest_frame(), u64::MAX);
    }
    #[test]
    fn a_list_written_by_one_thread_and_closed_by_another_is_sent_whole() {
        let mut b = Books::default();
        let first = b.begin(0x10, 5);
        first.add(ONE);
        std::thread::scope(|t| {
            t.spawn(|| first.add(ONE));
        });
        b.executed(1, &[0x10], || Some(1));
        assert_eq!(row(&b, Row::Submitted), 2);
    }
    #[test]
    fn a_new_epoch_counts_nothing_of_the_old() {
        let mut b = Books::default();
        let first = b.new_epoch();
        b.begin(0x10, 5).add(ONE);
        b.executed(1, &[0x10], || Some(1));
        // the mode is switched off while the GPU still draws
        b.new_epoch();
        b.count(first, Row::Planned, ONE);
        b.poll(|_| 1);
        assert_eq!(b.rows, [Sum::default(); ROWS]);
        assert_eq!(b.oldest_frame(), 5, "the list is still there");
        b.reset(0x10);
        assert_eq!(b.rows, [Sum::default(); ROWS]);
    }
}
