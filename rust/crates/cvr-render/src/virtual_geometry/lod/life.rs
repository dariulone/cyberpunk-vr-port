//! When an index list may be drawn and when its place may be written again.
//!
//! Both are facts, not numbers of frames. Drawn: from the first frame that begins after the GPU has finished writing it
//! (`turn` runs between two frames, so no pass of a frame sees less or more than another). Written again: when a frame has
//! begun that does not draw it, no thread makes a draw of an earlier one, and every list that has such draws was reset
//! or has been passed by its queue's fence, on every queue it was given to (ledger.rs).

use super::table::{self, Entry};
use core::sync::atomic::Ordering::*;
use std::sync::{Arc, Mutex};

enum Step {
    Show(Arc<Entry>),
    Retire(Arc<Entry>),
}
static STEPS: Mutex<Vec<Step>> = Mutex::new(Vec::new());
fn step(s: Step) {
    STEPS.lock().unwrap_or_else(|e| e.into_inner()).push(s);
}
/// The entry is complete, and so is what the GPU had to write for it: drawn from the next frame on.
pub fn show(e: Arc<Entry>) {
    step(Step::Show(e));
}
/// Not drawn from the next frame on.
pub fn retire(e: Arc<Entry>) {
    step(Step::Retire(e));
}
/// `frame` is about to begin: nobody draws it yet.
pub fn turn(frame: u64) {
    for s in core::mem::take(&mut *STEPS.lock().unwrap_or_else(|e| e.into_inner())) {
        match s {
            Step::Show(e) => {
                let state = e.state.load(Acquire);
                if matches!(state, table::UPLOADING | table::NOTHING) {
                    e.from.store(frame, Relaxed);
                    e.state.store(if state == table::UPLOADING { table::RESIDENT } else { state }, Release);
                }
            }
            Step::Retire(e) => {
                if e.state.load(Acquire) == table::RESIDENT {
                    e.until.store(frame, Relaxed);
                    e.state.store(table::RETIRING, Release);
                }
            }
        }
    }
}
/// Nothing waits for a frame to begin any more (another device).
pub fn forget() {
    STEPS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The entries whose range is to be given back.
#[derive(Default)]
pub struct Leaving(Vec<Arc<Entry>>);
impl Leaving {
    /// Asks for an entry to be retired; it is given back by `free`.
    pub fn retire(&mut self, e: Arc<Entry>) {
        if e.state.load(Acquire) == table::RESIDENT && !self.0.iter().any(|o| Arc::ptr_eq(o, &e)) {
            retire(e.clone());
            self.0.push(e);
        }
    }
    /// The ranges nobody reads: `begun` is the last frame that has begun, `oldest` the first one somebody may still draw or
    /// read (asked for after `begun`).
    pub fn free(&mut self, begun: u64, oldest: u64, mut give: impl FnMut(u32, u32)) {
        self.0.retain(|e| {
            let until = e.until.load(Relaxed);
            // (mode 7's lists say themselves what they read, and until when)
            let over = e.state.load(Acquire) == table::RETIRING && begun >= until && oldest >= until && e.readers.load(SeqCst) == 0;
            if over {
                if let Some(&(first, count)) = e.range.get() {
                    give(first, count);
                }
                e.state.store(table::FREE, Release);
            }
            !over
        });
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::super::ledger::{Books, Sum};
    use super::*;
    /// `turn` works on the process' own steps.
    static ALONE: Mutex<()> = Mutex::new(());
    fn entry(state: u32) -> Arc<Entry> {
        let e = Entry::for_test(2);
        e.state.store(state, Relaxed);
        e.from.store(u64::MAX, Relaxed);
        e.range.set((100, 6)).unwrap();
        e.bounds.set(table::Bounds { center: [0.0; 3], half: [1.0; 3], joints: Vec::new(), pose: 0 }).unwrap();
        Arc::new(e)
    }

    #[test]
    fn it_is_drawn_from_the_next_frame_on_and_never_within_one() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let e = entry(table::UPLOADING);
        turn(7);
        assert!(e.drawn_in(7).is_none());
        show(e.clone());
        // frame 7 goes on: its later passes see what its first one did
        assert!(e.drawn_in(7).is_none());
        turn(8);
        assert!(e.drawn_in(7).is_none() && e.drawn_in(8).is_some());
        retire(e.clone());
        assert!(e.drawn_in(8).is_some());
        turn(9);
        assert!(e.drawn_in(8).is_some() && e.drawn_in(9).is_none());
    }

    #[test]
    fn a_range_is_given_back_when_its_last_reader_is_through_however_long_that_takes() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let (e, mut books, mut leaving) = (entry(table::UPLOADING), Books::default(), Leaving::default());
        show(e.clone());
        turn(20);
        // frame 20 draws it into two lists, on two queues
        for list in [1, 2] {
            books.begin(list, 20).add(Sum { calls: 1, instances: 1, source: 2, drawn: 1 });
        }
        books.executed(1, &[1], || Some(1));
        leaving.retire(e.clone());
        leaving.retire(e.clone());
        assert_eq!(leaving.len(), 1);
        let mut given = Vec::new();
        let mut step = |leaving: &mut Leaving, books: &Books, begun: u64| {
            leaving.free(begun, books.oldest_frame(), |a, n| given.push((a, n)));
            given.len()
        };
        assert_eq!(step(&mut leaving, &books, 20), 0, "the next frame has not begun");
        turn(21);
        assert_eq!(step(&mut leaving, &books, 21), 0);
        books.reset(1);
        books.poll(|_| 1);
        // the second list waits, written and not sent: a hundred frames
        assert_eq!(step(&mut leaving, &books, 121), 0);
        books.executed(2, &[2], || Some(9));
        books.reset(2);
        books.poll(|q| if q == 1 { 500 } else { 8 });
        assert_eq!(step(&mut leaving, &books, 300), 0, "the other queue's fence is not its");
        books.poll(|_| 9);
        assert_eq!(step(&mut leaving, &books, 301), 1);
        assert_eq!((e.state.load(Relaxed), leaving.len()), (table::FREE, 0));
        assert_eq!(step(&mut leaving, &books, 302), 1, "once");
    }

    #[test]
    fn what_was_given_up_is_not_shown_by_a_late_word() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let e = entry(table::UPLOADING);
        show(e.clone());
        e.give_up(table::CANCELLED, 0);
        turn(30);
        assert!(e.drawn_in(30).is_none());
        assert_eq!(e.state.load(Relaxed), table::CANCELLED);
    }
}
