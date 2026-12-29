//! CyberpunkVR_VirtualGeometryMode 7: draws the engine would make one by one, given to the GPU as one command.
//!
//! A scene stage's packets come sorted by what the engine binds for them (sub_1434EF0C0). Where a row of them differs in
//! nothing but the chunk (plan.rs), the engine gets the first alone: it binds the state, and in place of its draw goes one
//! ExecuteIndirect for the whole row, both eyes (single_pass.rs `broadcast_draw`). None of the others is looked at by the
//! engine at all: no chunk bound, no constants written, no descriptors copied, no draw made. The commands are made on the
//! GPU, out of a table of the scene it keeps (scene.rs), by a list that goes before the engine's (gpu.rs).
//!
//! With `CyberpunkVR_VirtualGeometryGroupTrees` a large chunk is drawn by the tree of its clusters: one walk on the GPU for
//! both eyes says which of them are drawn (vg_group_cut.hlsl), and every instance has an index list of its own. All passes of
//! a frame draw an instance by the same list (once.rs): the groups' commands name it, and a draw the engine makes itself is
//! given it in place of the chunk's (`late`).
//!
//! A packet is drawn once, by one of the two. Whatever a group cannot be drawn for is known while its list is recorded:
//! the engine then gets its packets after all, in a second call (`Plan::left`).

#[cfg(test)]
mod cut_tests;
pub mod audit;
#[cfg(feature = "rust-build")]
mod depth;
pub mod early;
pub mod giant;
pub mod gpu;
#[cfg(feature = "rust-build")]
pub mod pictures;
pub mod once;
pub mod plan;
#[cfg(feature = "rust-build")]
pub mod proof;
pub mod scene;
mod cells;
pub mod table;
mod worth;

use super::lod::{self, contract, engine, motion::Motion, ranges::Ranges, table::{Entry, Tree}, Seen};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use once::Decision;
use plan::{Member, Packet, Plan, Why};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub const MODE: u32 = 7;
/// The depth pass before all others.
const DEPTH_STAGE: u32 = 3;

/// Draws a group has at least; 1: every draw by itself (plan.rs `Plan::split`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupLeast: AtomicU32 = AtomicU32::new(4);
/// What the trees are for: 1 they are used, 2 what neither eye's view holds is left out, 4 what is turned away from both
/// eyes is, 8 errors of up to CyberpunkVR_VirtualGeometryErrorPx are allowed (a chunk the engine draws in some pass stays as
/// it is), 16 what is hidden from both eyes behind the depth stage 3 has drawn of the same frame is,
/// 32 errors are allowed to be up to four times as large away from where the eyes look, when that is known. 1 alone draws
/// every chunk whole.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupTrees: AtomicU32 = AtomicU32::new(31);
/// Triangles a chunk has at least to be drawn by its tree.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupTreeLeast: AtomicU32 = AtomicU32::new(500);
/// What the GPU's walks came to, since the start (gpu.rs `CUTS`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupCuts: [AtomicU64; gpu::CUTS] = [const { AtomicU64::new(0) }; gpu::CUTS];
pub fn trees_wanted(mode: u32) -> bool {
    mode == MODE && CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed) & 1 != 0
}
/// The way of a frame's depth to the walks: spans that would ask for it, of them with matrices it cannot be used for;
/// copies asked for, refused for the target, refused for its views, refused for its form, made; copies given to a queue;
/// submissions that asked, of them those that had it.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupDepth: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
fn of_depth(what: usize) {
    CyberpunkVR_VirtualGeometryGroupDepth[what].fetch_add(1, Relaxed);
}
/// Faults on purpose (`FAULT_*`), for the checks of what follows them. `FAULT_LAST` last while they are set, the others are over with the
/// first time.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupFault: AtomicU32 = AtomicU32::new(0);
/// No group is drawn: the engine gets every one of them back. The last draw of every group is left out (the picture has to
/// show it).
pub const FAULT_REFUSE: u32 = 1;
pub const FAULT_LOSE: u32 = 2;
/// The list that makes the commands cannot be made; the generations of one span are wrong.
pub const FAULT_CLOSE: u32 = 4;
pub const FAULT_STALE: u32 = 8;
/// The groups are made and none of their draws is: what all of their geometry costs the GPU, the most that leaving parts of
/// it out could ever save.
pub const FAULT_NOTHING: u32 = 16;
/// The walks take the side of the triangles that is drawn for the one that is not, and leave it out.
pub const FAULT_SIDE: u32 = 32;
/// As FAULT_CLOSE, for every submission: all commands are made by the processor.
pub const FAULT_CLOSE_ALL: u32 = 64;
/// Every group is given to the GPU with room for one command: more than one is what a group is for.
pub const FAULT_ONE: u32 = 128;
/// The walks have room for 8 nodes: most of them find that out when the engine has long left its draws to them, and draw
/// their chunks whole.
pub const FAULT_ROOM: u32 = 256;
/// The next chunk that is new to the table is not written to the GPU's.
pub const FAULT_FORGET: u32 = 512;
/// One draw of every span loses its last triangle: the one CyberpunkVR_VirtualGeometryGroupFaultAt says.
pub const FAULT_TRIANGLE: u32 = 1024;
/// The engine's first draw behind the groups of a proof goes without its index buffer (proof.rs `ENGINE_LAST`): only into
/// the proof's own targets.
pub const FAULT_BINDING: u32 = 2048;
/// What the engine writes of an instance within a frame is not asked after: things that have just come are judged by the
/// place of what had their number before (as it was until 4abbd08b).
pub const FAULT_LATE: u32 = 4096;
pub fn late_ignored() -> bool {
    fault(FAULT_LATE)
}
/// Errors stay allowed while a stage is recorded twice, and so drawn by the engine alone (as it was until 16f25e97).
pub const FAULT_TWICE: u32 = 8192;
const FAULT_LAST: u32 = FAULT_TWICE | FAULT_LATE | FAULT_ROOM | FAULT_ONE | FAULT_CLOSE_ALL | FAULT_REFUSE | FAULT_LOSE | FAULT_NOTHING | FAULT_SIDE | FAULT_TRIANGLE | FAULT_BINDING;
/// The draw of a span that FAULT_TRIANGLE is for (gpu.rs `drawn_of`); with proof.rs `ENGINE_LAST` how many groups more than
/// the last are the engine's.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupFaultAt: AtomicU32 = AtomicU32::new(0);
fn faulty() -> bool {
    CyberpunkVR_VirtualGeometryGroupFault.load(Relaxed) != 0
}
fn fault(which: u32) -> bool {
    let set = CyberpunkVR_VirtualGeometryGroupFault.load(Relaxed) & which != 0;
    if set && which & FAULT_LAST == 0 {
        CyberpunkVR_VirtualGeometryGroupFault.fetch_and(!which, Relaxed);
    }
    set
}

/// [0]: the GPU's table is audited all the time (audit.rs). Since the start: audits, slots compared, of them other than they
/// have to be, times the table was doubted, times it was found whole again; of the last audit the slots compared; the
/// last slot that was wrong.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupAudit: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
#[cfg(feature = "rust-build")]
static TRUST: Mutex<audit::Trust> = Mutex::new(audit::Trust::Whole);
#[cfg(feature = "rust-build")]
static TRUST_STALE: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "rust-build")]
fn reset_trust() {
    *TRUST.lock().unwrap_or_else(|e| e.into_inner()) = audit::Trust::Whole;
    TRUST_STALE.store(0, Relaxed);
}
/// Once a frame: what the GPU said of its table. Whether groups are to be made by it.
///
/// # Safety
/// The groups' own device and queue.
#[cfg(feature = "rust-build")]
unsafe fn trust(g: &mut gpu::Gpu, stale: Option<u32>) -> bool {
    let stats = &CyberpunkVR_VirtualGeometryGroupAudit;
    let mut trust = TRUST.lock().unwrap_or_else(|e| e.into_inner());
    let was = *trust;
    if stale.is_some_and(|n| TRUST_STALE.swap(n, Relaxed) < n) {
        trust.stale();
    }
    if let Some(found) = g.answer() {
        trust.found(found.differ.len());
        for (i, n) in [(1, 1), (2, found.compared), (3, found.differ.len())] {
            stats[i].fetch_add(n as u64, Relaxed);
        }
        stats[6].store(found.compared as u64, Relaxed);
        if let Some(d) = found.differ.last() {
            stats[7].store(d.0.into(), Relaxed);
        }
        scene::still_dirty(found.differ);
    }
    let whole = |t: audit::Trust| t == audit::Trust::Whole;
    if whole(was) != whole(*trust) {
        stats[if whole(was) { 4 } else { 5 }].fetch_add(1, Relaxed);
        cvr_host::log!("[virtual-geometry] mode 7: the GPU's table of the scene {}\n", if whole(was) { "has a row it should not have: no groups until it is audited" } else { "is whole again" });
    }
    if (!whole(*trust) || stats[0].load(Relaxed) != 0) && g.ask() {
        trust.asked();
    }
    whole(*trust)
}

pub const STATS: usize = 40;
/// Totals since the start (`S_*`); from `S_GPU` on what the GPU counted, `gpu::TOTALS` words; at `S_NOW` what is so now:
/// slots with a chunk, slots given up that a list still names, commands and counts taken, lists with groups,
/// submissions on their way, slots written, submissions made.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupStats: [AtomicU64; STATS] = [const { AtomicU64::new(0) }; STATS];
const WHY_ROW: usize = 2 + plan::WHYS;
/// For each of 64 stages: the packets, those in groups, and the engine's own by plan.rs `Why`.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupWhy: [AtomicU64; 64 * WHY_ROW] = [const { AtomicU64::new(0) }; 64 * WHY_ROW];
const S_SPANS: usize = 0;
/// Packets the spans had; groups planned and their draws; groups drawn and their draws; draws given back to the engine;
/// draws that waited for a pipeline; draws given to a queue; of submissions that are over; failures: of the list that makes
/// the commands, of a signal; spans without groups for want of room; groups not drawn, by why.
const S_PACKETS: usize = 1;
const S_GROUPS: usize = 2;
const S_DRAWS: usize = 3;
const S_GROUPS_DRAWN: usize = 4;
const S_DRAWS_DRAWN: usize = 5;
const S_BACK: usize = 6;
const S_WAITING: usize = 7;
const S_SUBMITTED: usize = 8;
const S_OVER: usize = 9;
const S_FAILED: usize = 10;
const S_NO_ROOM: usize = 12;
const S_REFUSED: usize = 13;
const S_GPU: usize = 16;
const S_NOW: usize = 24;
/// Submissions whose commands the processor made, and their draws.
const S_BACKUP: usize = 32;
fn add(what: usize, n: u64) {
    if n != 0 {
        CyberpunkVR_VirtualGeometryGroupStats[what].fetch_add(n, Relaxed);
    }
}

/// 1: what recording the scene's packets costs is counted, in every mode.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupTime: AtomicU32 = AtomicU32::new(0);
/// For each of 64 stages (both eyes in one record): the processor's cycles in sub_1434EF0C0 and what is in its place, the
/// calls of it, the draws the command lists got; behind them the cycles before the lists are given to the queue.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupCost: [AtomicU64; 64 * 3 + 1] = [const { AtomicU64::new(0) }; 64 * 3 + 1];
pub fn timing() -> bool {
    CyberpunkVR_VirtualGeometryGroupTime.load(Relaxed) != 0
}
/// 1, and not 2: what the GPU takes for a submission's list too (its stamps are a part of what the list costs).
pub fn clocked() -> bool {
    CyberpunkVR_VirtualGeometryGroupTime.load(Relaxed) == 1
}
/// Runs a record of `stage`, counting what it costs.
pub fn timed<R>(stage: u32, record: impl FnOnce() -> R) -> R {
    let begin = super::lod::cycles();
    let result = record();
    if let Some(row) = CyberpunkVR_VirtualGeometryGroupCost[..64 * 3].get(stage as usize * 3..) {
        row[0].fetch_add(super::lod::cycles().wrapping_sub(begin), Relaxed);
        row[1].fetch_add(1, Relaxed);
    }
    result
}
/// What the GPU has counted so far: commands, triangles (2 words), clusters its walks left.
pub fn counted() -> [u32; 4] {
    let s = |i: usize| CyberpunkVR_VirtualGeometryGroupStats[S_GPU + i].load(Relaxed) as u32;
    [s(0), s(4), s(5), CyberpunkVR_VirtualGeometryGroupCuts[14].load(Relaxed) as u32]
}
/// A draw, or a group of them, went into a list.
pub fn count_draw(stage: u32) {
    if let Some(n) = CyberpunkVR_VirtualGeometryGroupCost[..64 * 3].get(stage as usize * 3 + 2) {
        n.fetch_add(1, Relaxed);
    }
}
fn note_failure(which: usize) {
    add(S_FAILED + which, 1);
}

static GPU: Mutex<Option<gpu::Gpu>> = Mutex::new(None);
/// Groups are made: mode 7, and all it needs is there.
static ON: AtomicBool = AtomicBool::new(false);
/// The commands' and the counts' buffers, for the threads that record.
static COMMANDS: AtomicUsize = AtomicUsize::new(0);
static COUNTS: AtomicUsize = AtomicUsize::new(0);
/// Where the instances' buffer is, for the GPU.
static INSTANCES: AtomicU64 = AtomicU64::new(0);
/// And for the threads that record.
static INSTANCE_DATA: AtomicPtr<[u8; 48]> = AtomicPtr::new(core::ptr::null_mut());
/// Walks can be made: where their output is; 0 without them.
static OUTPUT: AtomicU64 = AtomicU64::new(0);
/// What the engine's own draws are given commands with (gpu.rs `late_signature`).
static LATE: AtomicUsize = AtomicUsize::new(0);
/// Room for commands, counts and instances.
type Room = [Ranges; 3];
static ROOM: Mutex<Option<Room>> = Mutex::new(None);
/// Spans there are, each with a list of the reserve (gpu.rs `Reserve`).
static LIVE: AtomicUsize = AtomicUsize::new(0);
static TAKEN: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

fn room<R>(f: impl FnOnce(&mut Room) -> R) -> R {
    f(ROOM.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| [gpu::COMMANDS, gpu::COUNTS, gpu::INSTANCES].map(Ranges::new)))
}
/// One instance's walk through its chunk's tree, as vg_group_cut.hlsl reads it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Job {
    /// The engine's instance: three rows, the translation in 1/131072 m.
    transform: [u32; 12],
    nodes: u32,
    clusters: u32,
    members: u32,
    /// Where the tree's pages begin.
    pages: u32,
    roots: u32,
    cluster_count: u32,
    /// Its number (once.rs).
    cut: u32,
    /// Indices of the whole chunk: no cut has more.
    whole: u32,
    /// The most the instance stretches a length.
    stretch: f32,
    /// `JOB_*`.
    flags: u32,
    /// Bytes of a vertex in its pages.
    vertex: u32,
    /// What it is drawn from instead, of any number of triangles (giant.rs `of`); 0: its tree.
    large: u32,
}
/// Its pipelines draw both sides of a triangle; the side it goes round clockwise on.
pub const JOB_BOTH_SIDES: u32 = 1;
pub const JOB_OTHER_SIDE: u32 = 2;
/// Nothing is asked: the chunk is drawn whole.
pub const JOB_WHOLE: u32 = 4;
/// Nothing is left out for its detail.
pub const JOB_EXACT: u32 = 8;
/// Whole draws the GPU was asked about since the start, those neither eye sees, their triangles, those out of both views;
/// parts of the world (cells.rs) it was asked about, those neither eye sees, the draws that went with them (32 bits each, that
/// go round).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryAsked: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Instances of a whole draw that is asked about (vg_group_args.hlsl `MOST`).
const ASKED_MOST: u32 = 8;
/// The stage whose whole draws are asked about: behind the one the depth is of, and all it draws is hidden by that depth.
const ASKED_STAGE: u32 = 6;
/// The frame that asks for its depth, or 0.
static HIDES: AtomicU64 = AtomicU64::new(0);
/// Of `Seen::how`: what is out of both views is left out; what is turned away from both eyes; errors are allowed; what is
/// behind the frame's depth as it is so far is left out; larger errors are allowed away from where the eyes look.
pub const IN_VIEW: u32 = 1;
pub const FACING: u32 = 2;
pub const ERRORS: u32 = 4;
pub const HIDDEN: u32 = 8;
pub const GAZE: u32 = 16;
/// The walks a span's draws are made by.
#[derive(Default)]
pub struct Cuts {
    numbers: Vec<u32>,
    /// The books they are in.
    books: once::Pair,
    /// The entries whose trees they read.
    trees: Vec<Arc<Entry>>,
}
/// A span's draws as one of the engine's lists has them, until that list is reset or gone: it may be given to a queue again.
pub struct Item {
    members: Vec<Member>,
    commands: (u32, u32),
    counts: (u32, u32),
    /// The place of the frame's instances its groups draw, in the instances' buffer.
    instances: (u32, u32),
    cuts: Cuts,
    /// The frame whose views its whole draws are asked about in (`plan::ASKED`); 0: they are not.
    asks: Asks,
}
/// Whole draws that are asked about: the frame in whose views; the part of the world (cells.rs) each member is in, of which
/// epoch of those.
#[derive(Default)]
struct Asks {
    frame: u64,
    epoch: u32,
    cells: Vec<u16>,
}
/// One more span may be there: it has a list of the reserve, whatever becomes of its submission.
fn reserved() -> bool {
    LIVE.fetch_update(SeqCst, SeqCst, |n| (n < gpu::RESERVES).then_some(n + 1)).is_ok()
}
impl Item {
    /// Room for the span's commands, counts and instances, and its slots held; None: the engine draws it all.
    fn new(plan: &Plan, cuts: Cuts) -> Option<Self> {
        // (from here on the span has all it needs to be drawn by the reserve)
        if !reserved() {
            return None;
        }
        let want = [plan.members.len() as u32, plan.groups.len() as u32, plan.instance_count];
        let got = room(|room| {
            let mut got = [(0, 0); 3];
            for i in 0..3 {
                if want[i] == 0 {
                    continue;
                }
                let Some(at) = room[i].take(want[i]) else {
                    (0..i).filter(|k| got[*k].1 != 0).for_each(|k| room[k].give(got[k].0, got[k].1));
                    return None;
                };
                got[i] = (at, want[i]);
            }
            Some(got)
        });
        let Some([commands, counts, instances]) = got else {
            LIVE.fetch_sub(1, SeqCst);
            return None;
        };
        TAKEN[0].fetch_add(commands.1, Relaxed);
        TAKEN[1].fetch_add(counts.1, Relaxed);
        read(&cuts);
        let mut item = Item { members: plan.members.clone(), commands, counts, instances, cuts, asks: Asks::default() };
        for g in plan.groups.iter().filter(|g| !g.persistent) {
            item.members[g.first as usize..][..g.count as usize].iter_mut().for_each(|m| m.instances += instances.0);
        }
        let held = item.members.iter().take_while(|m| scene::hold(m.slot(), m.generation & !plan::LAST)).count();
        if held != item.members.len() {
            item.members.truncate(held); // (what it gives back)
            return None;
        }
        Some(item)
    }
    /// The instances of its groups into their place, one part of them behind the other. (Nobody reads them before the span's
    /// list is given to the queue, nor has the place before this item is gone.)
    ///
    /// # Safety
    /// Every part is there to be read.
    unsafe fn place(&self, parts: impl Iterator<Item = (*const [u8; 48], u32)>) {
        if self.instances.1 == 0 {
            return;
        }
        let (mut to, mut room) = (INSTANCE_DATA.load(Acquire).add(self.instances.0 as usize), self.instances.1);
        for (from, n) in parts {
            assert!(n <= room, "more instances than there is room for");
            core::ptr::copy_nonoverlapping(from, to, n as usize);
            (to, room) = (to.add(n as usize), room - n);
        }
    }
    /// The frame (its own book) that its draws are looked at in; 0: none.
    fn view(&self) -> u64 {
        if self.cuts.numbers.is_empty() { self.asks.frame } else { self.cuts.books.own }
    }
    /// The whole draws of its groups may be asked about in this frame, but for those with an instance that is another one now
    /// than the GPU's table has.
    fn ask(&mut self, groups: &[plan::Group], frame: u64) {
        for g in groups {
            for m in self.members[g.first as usize..][..g.count as usize].iter_mut().filter(|m| m.slot & (plan::CUT | plan::LATE | plan::HALF) == 0) {
                let (first, n) = (m.first(), m.count());
                if n == 0 || n > ASKED_MOST {
                    continue;
                }
                if !g.persistent {
                    m.slot |= plan::ASKED | plan::FRAMES;
                } else if table::asked(first as usize, n) && (0..n).all(|i| !engine::persistent_late(u64::from(first) << 33, i)) {
                    m.slot |= plan::ASKED;
                } else {
                    continue;
                }
                self.asks.frame = frame;
            }
        }
        // which part of the world each is in, of those that stay where they are from frame to frame
        let members = &self.members;
        let of = |a: &mut cells::Asking| members.iter().map(|m| match m.slot & (plan::ASKED | plan::FRAMES) {
            plan::ASKED => a.of_asked(m.slot(), m.generation & !plan::LAST, m.first() as usize, m.count() as usize, || scene::placed_in(m.slot(), m.generation & !plan::LAST)),
            _ => 0,
        }).collect();
        if let Some((epoch, cells)) = (self.asks.frame == frame).then(|| cells::asking(of)).flatten() {
            (self.asks.epoch, self.asks.cells) = (epoch, cells);
        }
    }
    /// Room for `n` commands in place of draws the engine makes; none is there yet.
    fn late(n: u32) -> Option<Self> {
        if !reserved() {
            return None;
        }
        let Some(at) = room(|r| r[0].take(n)) else {
            LIVE.fetch_sub(1, SeqCst);
            return None;
        };
        TAKEN[0].fetch_add(n, Relaxed);
        Some(Item { members: Vec::new(), commands: (at, n), counts: (0, 0), instances: (0, 0), cuts: Cuts::default(), asks: Asks::default() })
    }
    /// The commands it did not need are others'.
    fn trim(&mut self) {
        let (at, n) = self.commands;
        let used = self.members.len() as u32;
        if used < n {
            room(|r| r[0].give(at + used, n - used));
            TAKEN[0].fetch_sub(n - used, Relaxed);
            self.commands.1 = used;
        }
    }
}
/// A list names these trees (whose ranges nobody gives back before it is reset).
fn read(cuts: &Cuts) {
    cuts.trees.iter().for_each(|e| {
        e.readers.fetch_add(1, SeqCst);
    });
}
impl Drop for Item {
    fn drop(&mut self) {
        self.members.iter().for_each(|m| scene::release(m.slot()));
        self.cuts.trees.iter().for_each(|e| {
            e.readers.fetch_sub(1, SeqCst);
        });
        room(|room| room.iter_mut().zip([self.commands, self.counts, self.instances]).filter(|(_, r)| r.1 != 0).for_each(|(room, (at, n))| room.give(at, n)));
        LIVE.fetch_sub(1, SeqCst);
        TAKEN[0].fetch_sub(self.commands.1, Relaxed);
        TAKEN[1].fetch_sub(self.counts.1, Relaxed);
    }
}

/// What the passes of a frame ask about their instances by.
#[derive(Clone, Copy)]
struct Thin {
    frame: u64,
    books: once::Pair,
    held: &'static once::Book,
    own: &'static once::Book,
    /// Snapshot of the frame's view.
    seen: Seen,
    /// Indices a chunk has at least to be drawn by its tree.
    least: u32,
    /// Nothing is thinned out in this frame: only what is drawn from a file has a walk.
    exact: bool,
}
/// Triangles a chunk has at least for its clusters to be looked at one by one in every frame, where some of it may not be
/// seen: for a smaller one that costs more than it saves.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupClosely: AtomicU32 = AtomicU32::new(2000);
impl Thin {
    /// For a thread that records a span: nothing the frame may draw is freed until it calls `lod::ledger::made`. None: the
    /// frame draws everything as it is.
    fn now() -> Option<Self> {
        if !trees_wanted(MODE) || OUTPUT.load(Acquire) == 0 {
            return None;
        }
        let (frame, books) = lod::seen_by_groups()?;
        let (held, own) = (once::book(books.held, false)?, once::book(books.own, true)?);
        let seen = own.seen_for(books.own)?;
        let least = CyberpunkVR_VirtualGeometryGroupTreeLeast.load(Relaxed).saturating_mul(3);
        let exact = once::exact(frame);
        (!exact || giant::any() && !once::exact_all(frame)).then(|| Thin { frame, books, held, own, seen, least, exact })
    }
    /// The walk an instance of a chunk with a tree is drawn by, and whether that may draw it coarser than it is; None: it is
    /// drawn whole, by every pass of the frame. `allowed`: this pass can draw it by one; `facing`: the side of a triangle its
    /// pipeline draws; `late`: the engine may have written the transform since.
    #[allow(clippy::too_many_arguments)]
    fn decide(&self, slot: u32, generation: u32, tree: (&'static Entry, bool), transform: [u32; 12], late: bool, facing: i32, allowed: bool) -> Option<(u32, bool)> {
        let (e, exact) = tree;
        let t = e.tree_in(self.frame)?;
        let large = if exact { 0 } else { giant::of(e, &transform) };
        if self.exact && large == 0 {
            return None;
        }
        let m = Measure::of(t, &transform, &self.seen).filter(|_| !late)?;
        // (what is drawn from a file is not the chunk, however near it is)
        let coarser = (m.coarser || large != 0) && !exact;
        // (where one of the eyes has all of it in view nothing is left out for being outside)
        let closely = large != 0 || e.indices / 3 >= CyberpunkVR_VirtualGeometryGroupClosely.load(Relaxed) && (self.seen.how & HIDDEN != 0 || !Measure::inside(t, &transform, m.stretch, &self.seen));
        if !coarser && !closely {
            once::count(once::O_DIRECT, 1);
            return None;
        }
        // (every pass of the frame comes to the same book)
        let one_side = allowed && scene::faces(slot, facing);
        let make = || {
            let sides = match facing {
                1 if one_side => 0,
                -1 if one_side => JOB_OTHER_SIDE,
                _ => JOB_BOTH_SIDES,
            };
            let flags = sides ^ if fault(FAULT_SIDE) { JOB_OTHER_SIDE } else { 0 } | if coarser { 0 } else { JOB_EXACT };
            once::count(once::O_FRAME, u64::from(closely));
            Job { transform, nodes: t.nodes, clusters: t.clusters, members: t.members, pages: t.pages, roots: t.roots, cluster_count: t.cluster_count, cut: 0, whole: e.indices, stretch: m.stretch, flags, vertex: t.vertex, large }
        };
        let (book, serial) = if closely { (self.own, self.books.own) } else { (self.held, self.books.held) };
        scene::reuse(scene::R_TREES, 1);
        let made = || {
            scene::reuse(scene::R_TREES_MADE, 1);
            allowed.then(make)
        };
        match book.decide_for(serial, &once::Key { slot, generation, transform }, made) {
            Decision::Whole => None,
            Decision::Cut(n) => {
                // (what was left out was left out for a pipeline that draws one side of a triangle: this one draws another)
                if closely && allowed && !one_side && self.seen.how & FACING != 0 {
                    if let Some(job) = book.job_for(serial, n) {
                        let of = job.flags;
                        let drawn = match facing {
                            1 => 0,
                            -1 => JOB_OTHER_SIDE,
                            _ => JOB_BOTH_SIDES,
                        };
                        if of & JOB_BOTH_SIDES == 0 && of & JOB_OTHER_SIDE != drawn {
                            once::other_way(self.frame, u32::MAX);
                        }
                    }
                }
                Some((n, coarser))
            }
        }
    }
}
/// What is known of an instance before its tree is walked.
struct Measure {
    stretch: f32,
    /// Something of it may be drawn coarser than it is.
    coarser: bool,
}
impl Measure {
    /// None: a transform nothing can be measured by.
    fn of(t: &Tree, transform: &[u32; 12], seen: &Seen) -> Option<Self> {
        let row = |r: usize, k: usize| f32::from_bits(transform[4 * r + k]);
        let stretch = lod::stretch(&core::array::from_fn(|k| [row(0, k), row(1, k), row(2, k)]));
        if !(stretch > 1e-6 && stretch < 1e6) {
            return None;
        }
        // nothing of it is farther ahead than this, and no error may be larger than there (vg_group_cut.hlsl `allowed`)
        let ahead = &seen.axes[2];
        let most = ahead[3] * (reach(ahead, &middle(t, transform, &seen.held)) + t.radius * stretch).max(0.0) * if seen.how & GAZE != 0 { 4.0 } else { 1.0 };
        Some(Measure { stretch, coarser: seen.how & ERRORS != 0 && t.finest * stretch <= most * 1.0001 })
    }
    /// One of the eyes has all of it in view.
    fn inside(t: &Tree, transform: &[u32; 12], stretch: f32, seen: &Seen) -> bool {
        let (at, radius) = (middle(t, transform, &seen.origin), t.radius * stretch);
        seen.how & IN_VIEW == 0 || seen.planes.iter().any(|eye| eye.iter().all(|q| reach(q, &at) + q[3] >= radius))
    }
}
/// Where the middle of a tree is, from a point of the world.
fn middle(t: &Tree, transform: &[u32; 12], from: &[i32; 3]) -> [f32; 3] {
    const UNIT: f32 = 1.0 / 131_072.0;
    core::array::from_fn(|r| (0..3).map(|k| f32::from_bits(transform[4 * r + k]) * t.center[k]).sum::<f32>() + (transform[4 * r + 3] as i32).wrapping_sub(from[r]) as f32 * UNIT)
}
fn reach(q: &[f32; 4], p: &[f32; 3]) -> f32 {
    q[0] * p[0] + q[1] * p[1] + q[2] * p[2]
}
/// Triangles the trees have spared, as far as the GPU has told (gpu.rs `SPARED_AT`; it goes round).
static SPARED: AtomicU32 = AtomicU32::new(0);
/// A frame begins (lod/mod.rs `begin_frame`): what is asked in it, and its books. `was`: the last one's; `moved`: the held
/// camera is another one.
pub fn begin_frame(frame: u64, was: once::Pair, moved: bool, seen: &mut Seen) -> once::Pair {
    static HOW: AtomicU32 = AtomicU32::new(0);
    let trees = CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed);
    let mut how = if trees & 1 != 0 { trees >> 1 & 31 } else { 0 };
    if seen.gaze[3] == 0.0 {
        how &= !GAZE;
    }
    if how & HIDDEN != 0 {
        of_depth(0);
        if !seen.falls() {
            of_depth(1);
            how &= !HIDDEN;
        }
    }
    #[cfg(feature = "rust-build")]
    if how & HIDDEN != 0 && !depth::worth_it(frame) {
        how &= !HIDDEN;
    }
    if trees & 1 != 0 && !worth::trees(SPARED.load(Relaxed)) {
        once::exact_frames(frame.wrapping_sub(1), 1);
    }
    // (where the eyes look is another place in every frame)
    let other = HOW.swap(how & (ERRORS | GAZE), Relaxed) != how & (ERRORS | GAZE) || how & GAZE != 0;
    seen.how = how;
    HIDES.store(if how & HIDDEN != 0 { frame } else { 0 }, Release);
    once::begin(frame, was, moved || other, seen)
}
static LISTS: Mutex<Option<HashMap<usize, Vec<Arc<Item>>>>> = Mutex::new(None);
/// Lists with groups: none, and nothing here costs anything.
static ANY: AtomicUsize = AtomicUsize::new(0);

/// The pipelines groups can be drawn with now, by the engine's pipeline and vertex layout, and the stage (its targets).
type Key = (u32, u32, u32);
static READY: RwLock<Option<HashMap<Key, Option<i32>>>> = RwLock::new(None);
/// Which side of a triangle it draws (pipeline_stream.rs `facing`); None: it is not there.
fn ready(key: Key) -> Option<i32> {
    READY.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).copied().flatten())
}
fn set_ready(key: Key, is: Option<i32>) {
    READY.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, is);
}

/// A span this thread records.
#[derive(Default)]
struct Span {
    plan: Plan,
    drawn: Vec<bool>,
    next: usize,
    stage: u32,
    item: Option<Arc<Item>>,
    /// The list its groups are drawn in.
    list: usize,
    /// Pipelines (and layouts) that groups wait for: what the engine draws with them now is asked.
    asked: Vec<(usize, Key)>,
    /// This thread's spans so far; by a buffer's handle, the last one the engine was told of it in.
    serial: u32,
    noted: Vec<u32>,
    /// The trees its chunks have, and which side each group's pipeline was known to draw when it was planned.
    trees: Vec<(&'static Entry, bool)>,
    facing: Vec<i32>,
    /// What its instances are asked by.
    thin: Option<Thin>,
    /// What its list is given to a queue with: the groups' commands, and those in place of the engine's own draws, the last
    /// of which there may be room in.
    late: Vec<Held>,
}
enum Held {
    Shared(Arc<Item>),
    Open(Item),
}
impl Held {
    fn shared(self) -> Arc<Item> {
        match self {
            Held::Shared(i) => i,
            Held::Open(mut i) => {
                i.trim();
                Arc::new(i)
            }
        }
    }
}
/// More handles than the engine has.
const HANDLES: usize = 1 << 16;
#[derive(Clone, Copy, Default)]
enum Now {
    #[default]
    Nothing,
    /// The engine's draw of this group's head is about to be made.
    Group(usize),
    /// Its draw shows the pipeline of this key.
    Ask(Key),
}
#[derive(Clone, Copy)]
enum Transforms {
    Persistent(u64),
    Frame(*const [u8; 48]),
}
impl Transforms {
    #[inline]
    unsafe fn get(self, i: u32) -> Option<[u32; 12]> {
        match self {
            Self::Persistent(second) => engine::persistent_words_of(second, i),
            Self::Frame(at) => Some(core::ptr::read_unaligned(at.add(i as usize).cast())),
        }
    }
}
thread_local! {
    static SPAN: Cell<Option<Box<Span>>> = const { Cell::new(None) };
    static SPARE: Cell<Option<Box<Span>>> = const { Cell::new(None) };
    static NOW: Cell<Now> = const { Cell::new(Now::Nothing) };
    static RECORDING: Cell<bool> = const { Cell::new(false) };
    /// The engine's batch that is about to be drawn: its packet, its instances' transforms, their number.
    static ENGINES: Cell<Option<(Packet, Transforms, u32)>> = const { Cell::new(None) };
    /// The next index buffer this thread binds is not bound (`FAULT_BINDING`).
    static UNBOUND: Cell<bool> = const { Cell::new(false) };
}
/// Whether the index buffer about to be bound is to be left out: once, and in a proof alone.
#[inline]
pub fn binding_lost() -> bool {
    CyberpunkVR_VirtualGeometryGroupFault.load(Relaxed) & FAULT_BINDING != 0 && UNBOUND.replace(false)
}
#[inline]
pub fn on() -> bool {
    ON.load(Relaxed)
}
/// Presents so far.
#[cfg(feature = "rust-build")]
pub fn now() -> u32 {
    crate::engine_single_pass::frame() as u32
}
#[cfg(not(feature = "rust-build"))]
fn now() -> u32 {
    0
}
/// This thread records a span with groups.
#[inline]
pub fn recording() -> bool {
    RECORDING.get()
}

/// Enough frames for the next to say the same again.
#[cfg(feature = "rust-build")]
const TWICE_FRAMES: u32 = 3;
/// A stage's eyes are recorded one after the other from now on: the engine draws what is in it, and what other passes draw of
/// the same has to lie on that. What that is nobody knows yet.
#[cfg(feature = "rust-build")]
pub fn a_stage_is_the_engines() {
    if !fault(FAULT_TWICE) {
        once::exact_frames_all(lod::frame(), TWICE_FRAMES);
    }
}
/// Such a stage's packets, as they are recorded.
///
/// # Safety
/// The engine's packets, as in `span`.
#[cfg(feature = "rust-build")]
pub unsafe fn recorded_twice(stage: u32, packets: &[Packet]) {
    // (what is drawn from files goes on, but for the chunks that are in it: a rare stage is learned for as long as it takes to
    // be seen in sixty frames, and all others would come and go with it)
    if !fault(FAULT_TWICE) {
        once::exact_frames(lod::frame(), TWICE_FRAMES);
    }
    let manager = engine::element_manager();
    if manager != 0 {
        if let Some(thin) = Thin::now() {
            for p in packets {
                let n = plan::instances(p);
                let first = plan::first_instance(p) as usize;
                let at = if plan::persistent(p) {
                    Transforms::Persistent(p[1])
                } else {
                    Transforms::Frame(engine::frame_instances(manager, first))
                };
                as_it_is(&thin, stage, manager, p, at, n);
            }
        }
    }
    lod::ledger::made();
}
/// The engine draws these instances of the packet's chunk as they are, and nothing can be put in their place: so do all
/// passes behind this one. One before it may have drawn them otherwise.
///
/// # Safety
/// As `span`; `at`: their transforms.
unsafe fn as_it_is(thin: &Thin, stage: u32, manager: usize, p: &Packet, at: Transforms, n: u32) {
    if engine::count(manager, plan::chunk(p)) < thin.least {
        return; // (it has no tree)
    }
    let Some(c) = scene::look(manager, plan::chunk(p), now(), Some((thin.frame, thin.least))) else { return };
    let Some(tree) = c.tree else { return };
    for i in 0..n {
        let Some(transform) = at.get(i) else { continue };
        let late = plan::persistent(p) && engine::persistent_late(p[1], i) && !late_ignored();
        if let Some((_, true)) = thin.decide(c.slot, c.generation, tree, transform, late, 0, false) {
            once::other_way(thin.frame, stage);
            scene::keep_exact(c.slot, thin.frame);
        }
    }
    // (as long as the pass is there, and not until the next one is off)
    if tree.0.large.load(Relaxed) != 0 {
        scene::keep_exact(c.slot, thin.frame);
    }
}

/// The engine draws a packet's instances one by one, each with its transform in the constants.
///
/// # Safety
/// The engine's packet and its instances' transforms.
pub unsafe fn singles(stage: u32, packet: *const u64, transforms: *const u8, n: u32) {
    if !RECORDING.get() {
        return;
    }
    let Some(thin) = SPAN.take().map(|s| {
        let thin = s.thin;
        SPAN.set(Some(s));
        thin
    }).flatten() else { return };
    as_it_is(&thin, stage, engine::element_manager(), &core::ptr::read_unaligned(packet.cast()), Transforms::Frame(transforms.cast()), n);
}
/// The span this thread records has announced its frame (`lod::ledger::making`).
pub fn announced() -> bool {
    let Some(s) = SPAN.take() else { return false };
    let is = s.thin.is_some();
    SPAN.set(Some(s));
    is
}
/// Chunks may be drawn coarser than they are, where nobody can tell.
pub fn errors_allowed() -> bool {
    trees_wanted(MODE) && CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed) & ERRORS << 1 != 0
}

/// A stage's packets, both eyes at once: `record` is the engine's own recorder, for any of them.
///
/// # Safety
/// The engine's packets, on the thread that is about to record them.
pub unsafe fn span(stage: u32, packets: &[Packet], mut record: impl FnMut(&[Packet]) -> i64) -> i64 {
    let mut least = CyberpunkVR_VirtualGeometryGroupLeast.load(Relaxed) as usize;
    #[cfg(feature = "rust-build")]
    if crate::scene_velocity::again() {
        least = usize::MAX; // (most of these draws are not made: scene_velocity.rs)
    }
    let manager = engine::element_manager();
    if manager == 0 || recording() || packets.is_empty() {
        return record(packets);
    }
    scene::counting(if timing() { stage } else { u32::MAX });
    let thin = Thin::now();
    let span_frame = thin.as_ref().map_or_else(lod::frame, |t| t.frame);
    if packets.len() < least && thin.is_none() {
        lod::ledger::made();
        return record(packets);
    }
    let mut s = SPARE.take().unwrap_or_default();
    s.asked.clear();
    s.item = None;
    s.list = 0;
    s.next = 0;
    s.stage = stage;
    s.serial = s.serial.wrapping_add(1);
    if s.noted.is_empty() || s.serial == 0 {
        s.noted = vec![0; HANDLES];
        s.serial = 1;
    }
    s.thin = thin;
    let now = now();
    let of_trees = thin.map(|t| (t.frame, t.least));
    s.trees.clear();
    s.facing.clear();
    let trees = RefCell::new(core::mem::take(&mut s.trees));
    let mut used: Vec<Arc<Entry>> = Vec::new();
    let asked = &mut s.asked;
    let facing = &mut s.facing;
    s.plan.split(
        packets,
        least,
        gpu::COMMANDS as usize / 4,
        |row| {
            if contract::verdict(row[0][0]) != contract::Verdict::Levels {
                return Some(Why::Contract); // (the pipeline's, which is one for the row)
            }
            None
        },
        |row, to| {
            let mut trees = trees.borrow_mut();
            let mut packets = row.iter();
            scene::look_all(manager, row.iter().map(|p| (plan::chunk(p), plan::object(p))), now, of_trees, |c| {
                let (Some(p), Some(c)) = (packets.next(), c) else {
                    to.push(Err(Why::Chunk));
                    return;
                };
                let tree = c.tree.map_or(0, |(e, exact)| {
                    // (chunks that are kept as they are may have the same tree)
                    if !trees.last().is_some_and(|l| core::ptr::eq(l.0, e) && l.1 == exact) {
                        trees.push((e, exact));
                    }
                    trees.len() as u32
                });
                to.push(Ok(plan::Found { slot: c.slot, generation: c.generation, layout: c.layout, stencil: engine::stencil(manager, plan::object(p)), half: c.two_sided && p[1] & engine::PACKET_HALF != 0, tree }));
            });
        },
        |p, layout| {
            let number = contract::pipeline(p[0]);
            let key = (engine::pipeline_handle(manager, number), layout, stage);
            let is = ready(key);
            match is {
                Some(side) => facing.push(side),
                None if !asked.contains(&(number, key)) => asked.push((number, key)),
                None => {}
            }
            is
        },
        |p, i, f, facing| {
            let thin = thin.as_ref()?;
            let tree = *trees.borrow().get(f.tree as usize - 1)?;
            let (transform, late) = if plan::persistent(p) {
                (engine::persistent_words_of(p[1], i)?, engine::persistent_late(p[1], i) && !late_ignored())
            } else {
                (core::ptr::read_unaligned(engine::frame_instances(manager, plan::first_instance(p) as usize).add(i as usize).cast()), false)
            };
            let (cut, _) = thin.decide(f.slot, f.generation, tree, transform, late, facing, true)?;
            if !used.last().is_some_and(|l| core::ptr::eq(&**l, tree.0)) {
                used.push(lod::table::share(tree.0));
            }
            Some(cut)
        },
    );
    s.trees = trees.into_inner();
    let groups = s.plan.groups.len();
    add(S_SPANS, 1);
    add(S_PACKETS, packets.len() as u64);
    add(S_WAITING, u64::from(s.plan.why[Why::Waiting as usize]));
    if stage < 64 {
        let row = &CyberpunkVR_VirtualGeometryGroupWhy[stage as usize * WHY_ROW..];
        for (to, n) in row.iter().zip([packets.len(), s.plan.taken.len()].into_iter().chain(s.plan.why.map(|n| n as usize))) {
            to.fetch_add(n as u64, Relaxed);
        }
    }
    if groups != 0 {
        let cuts = Cuts { numbers: s.plan.cuts.clone(), books: thin.map_or(once::Pair::default(), |t| t.books), trees: used };
        match Item::new(&s.plan, cuts) {
            Some(mut item) => {
                item.place(s.plan.instances.iter().map(|&(first, n)| (engine::frame_instances(manager, first as usize), n)));
                if stage == ASKED_STAGE && HIDES.load(Acquire) == span_frame && s.item.is_none() {
                    item.ask(&s.plan.groups, span_frame);
                }
                if fault(FAULT_STALE) {
                    item.members.iter_mut().for_each(|m| m.generation ^= 1);
                }
                s.item = Some(Arc::new(item));
            }
            None => add(S_NO_ROOM, 1),
        }
    }
    let grouped = s.item.is_some();
    if !grouped && s.asked.is_empty() && thin.is_none() {
        lod::ledger::made();
        SPARE.set(Some(s));
        return record(packets);
    }
    let draws = s.plan.members.len();
    s.drawn.clear();
    s.drawn.resize(if grouped { groups } else { 0 }, false);
    let kept = core::mem::take(&mut s.plan.kept);
    SPAN.set(Some(s));
    RECORDING.set(true);
    let result = record(if grouped { &kept } else { packets });
    let mut s = SPAN.take().unwrap_or_default();
    s.plan.kept = kept;
    let mut proved = None;
    if grouped {
        add(S_GROUPS, groups as u64);
        add(S_DRAWS, draws as u64);
        let refused = s.drawn.iter().filter(|d| !**d).count();
        add(S_GROUPS_DRAWN, (groups - refused) as u64);
        add(S_DRAWS_DRAWN, s.plan.groups.iter().zip(&s.drawn).filter(|(_, d)| **d).map(|(g, _)| u64::from(g.count)).sum());
        if super::frames::on() {
            use super::frames::{add as log, cohort, CUTS, EARLY, MULTI, REPLACED, REPLACED_TRIANGLES};
            // (a group's first packet is not in `left`: the engine draws it itself where the group is not)
            let (mut n, mut triangles) = (0, 0);
            for (g, _) in s.plan.groups.iter().zip(&s.drawn).filter(|(_, d)| **d) {
                let of = cohort(manager, s.plan.packets(g));
                (n, triangles) = (n + of.0, triangles + of.1);
                log(MULTI, u32::from(g.count > 1));
            }
            log(REPLACED, n);
            log(EARLY, n);
            log(REPLACED_TRIANGLES, triangles);
            if refused != groups {
                log(CUTS, s.plan.cuts.len() as u32);
            }
        }
        let back = s.plan.left(&s.drawn);
        let item = s.item.take();
        if !back.is_empty() {
            // (they are the engine's now, with the walks their instances have)
            add(S_BACK, back.len() as u64);
            SPAN.set(Some(s));
            record(&back);
            s = SPAN.take().unwrap_or_default();
        }
        if refused != groups {
            s.late.extend(item.clone().map(Held::Shared));
            proved = item.map(|i| (i, refused));
        }
    }
    RECORDING.set(false);
    NOW.set(Now::Nothing);
    lod::ledger::made();
    once::counted();
    #[cfg(feature = "rust-build")]
    if stage == DEPTH_STAGE && s.list != 0 && HIDES.load(Acquire) == span_frame {
        depth::copy(s.list, span_frame);
    }
    // before the list can be closed: it goes to the queue with what makes its commands
    if !s.late.is_empty() && s.list != 0 {
        #[cfg(feature = "rust-build")]
        super::lod::fences::mark(s.list);
        let items: Vec<Arc<Item>> = s.late.drain(..).map(Held::shared).filter(|i| !i.members.is_empty()).collect();
        if !items.is_empty() {
            let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
            let lists = lists.get_or_insert_with(HashMap::new);
            lists.entry(s.list).or_default().extend(items);
            ANY.store(lists.len(), Release);
        }
    } else {
        s.late.clear();
    }
    #[cfg(feature = "rust-build")]
    if let Some((item, refused)) = proved {
        // (some groups may have gone back to the engine, which took their first packet together with a neighbour's: here
        // every group is drawn by itself, those too)
        if proof::wanted(stage, now, s.plan.members.len()) {
            s = prove(s, stage, now, Some(item), refused, &mut record);
        }
    }
    #[cfg(not(feature = "rust-build"))]
    let _ = proved;
    s.item = None;
    SPARE.set(Some(s));
    result
}

/// The span's groups once more, into targets of our own and beside the engine's draws of the same packets.
#[cfg(feature = "rust-build")]
unsafe fn prove(s: Box<Span>, stage: u32, now: u32, item: Option<Arc<Item>>, back: usize, record: &mut impl FnMut(&[Packet]) -> i64) -> Box<Span> {
    let list = s.list as *mut c_void;
    let (targets, depth) = crate::single_pass::targets_of(list);
    let heads: Vec<Packet> = s.plan.groups.iter().map(|g| g.head).collect();
    let what = (s.plan.groups.len(), s.plan.members.len(), item.as_ref().map_or(0, |i| i.cuts.numbers.len()), back);
    let mut s = Some(s);
    proof::prove(list, stage, now, what, &targets, depth, |groups| {
        let Some(mut span) = s.take() else { return };
        if groups {
            // with ENGINE_LAST the packets of the last group, or of as many more as CyberpunkVR_VirtualGeometryGroupFaultAt
            // says, are the engine's again, right behind the others' commands: what those have bound must not be there for them
            let own = (heads.len().max(2) - 1).saturating_sub(CyberpunkVR_VirtualGeometryGroupFaultAt.load(Relaxed) as usize).max(1);
            let last = heads.get(own).filter(|_| proof::engine_last()).and_then(|h| span.plan.taken.iter().rposition(|p| p == h));
            let behind = last.map(|at| span.plan.taken[at..].to_vec());
            span.drawn.fill(false);
            span.next = 0;
            span.thin = None;
            span.late.clear();
            span.item = item.clone();
            SPAN.set(Some(span));
            RECORDING.set(true);
            record(&heads[..if behind.is_some() { own } else { heads.len() }]);
            RECORDING.set(false);
            NOW.set(Now::Nothing);
            let mut drew = SPAN.take();
            if let Some(d) = drew.as_mut() {
                d.late.clear();
            }
            if let Some(behind) = behind {
                UNBOUND.set(true);
                record(&behind);
                UNBOUND.set(false);
            } else if let Some(back) = drew.as_ref().map(|s| s.plan.left(&s.drawn)).filter(|b| !b.is_empty()) {
                // as in the frame itself: what goes back is drawn by the engine
                record(&back);
            }
            s = drew;
        } else {
            record(&span.plan.taken);
            s = Some(span);
        }
    });
    s.unwrap_or_default()
}

/// Advances the group cursor when a skinned batch skips over a group head packet.
///
/// # Safety
/// `packet` points to a readable engine `Packet`.
pub unsafe fn flush_mixed(packet: *const u64) {
    if !RECORDING.get() || packet.is_null() {
        return;
    }
    let p: Packet = core::ptr::read_unaligned(packet.cast());
    if let Some(mut s) = SPAN.take() {
        if s.item.is_some() {
            if let Some(rel) = s.plan.groups[s.next..].iter().position(|g| g.head == p) {
                s.next += rel + 1;
            }
        }
        SPAN.set(Some(s));
    }
}

/// sub_1434EC880, while `recording`: the engine draws what it collected of `packet`.
///
/// # Safety
/// The engine's packet and batch; `draw` is its own function.
pub unsafe fn flush(packet: *const u64, batch: engine::Batch, draw: impl FnOnce()) {
    let mut what = Now::Nothing;
    let (transforms, collected) = batch.plain();
    let p: Packet = core::ptr::read_unaligned(packet.cast());
    if let Some(mut s) = SPAN.take() {
        if let Some(i) = s.item.is_some().then(|| s.plan.groups[s.next..].iter().position(|g| g.head == p).map(|rel| s.next + rel)).flatten() {
            s.next = i + 1;
            // (with another packet's instances among them it is more than the group's first draw: the engine's)
            what = if collected == plan::instances(&p) { Now::Group(i) } else { Now::Nothing };
            if let Some(engine) = use_buffers() {
                // what the engine does with every buffer it draws from
                let context = render_context();
                let g = s.plan.groups[i];
                for m in &s.plan.members[g.first as usize..(g.first + g.count) as usize] {
                    for b in scene::buffers(m.slot()) {
                        // once a span: it is one list
                        let seen = s.noted.get(b as usize) == Some(&s.serial);
                        if !seen {
                            engine.note(context, b);
                            if let Some(n) = s.noted.get_mut(b as usize) {
                                *n = s.serial;
                            }
                        }
                    }
                }
            }
        } else if let Some(&(_, key)) = s.asked.iter().find(|(number, _)| *number == contract::pipeline(p[0])) {
            // (the same pipeline may come with another layout)
            if plan::plain(&p) && scene::look(engine::element_manager(), plan::chunk(&p), now(), None).is_some_and(|c| c.layout == key.1) {
                what = Now::Ask(key);
            }
        }
        let thinned = s.thin.is_some() && collected != 0;
        SPAN.set(Some(s));
        if thinned {
            let at = if plan::persistent(&p) {
                Transforms::Persistent(p[1])
            } else {
                Transforms::Frame(transforms.cast_const())
            };
            ENGINES.set(Some((p, at, collected)));
        }
    }
    NOW.set(what);
    draw();
    NOW.set(Now::Nothing);
    ENGINES.set(None);
}
/// The draw the engine is about to make, both eyes at once, with all it has bound: the commands to make instead, where the
/// frame has walks for its instances: the signature, the buffer, the first command's place and their number.
///
/// # Safety
/// The list this thread records; `args` are the draw's own; `facing`, `motion`: of the pipeline bound.
pub unsafe fn late(list: usize, args: &[u32; 5], facing: i32, motion: Motion) -> Option<(usize, usize, u64, u32)> {
    let (p, at, n) = ENGINES.get().filter(|(_, _, n)| *n == args[1])?;
    let mut s = SPAN.take()?;
    ENGINES.set(None);
    let r = in_place(&mut s, list, &p, at, n, args, facing, motion);
    SPAN.set(Some(s));
    let (first, n) = r?;
    let signature = LATE.load(Relaxed);
    Some((signature, COMMANDS.load(Relaxed), u64::from(first) * u64::from(gpu::COMMAND_BYTES) + u64::from(gpu::LATE_AT), n))
}
#[allow(clippy::too_many_arguments)]
unsafe fn in_place(s: &mut Span, list: usize, p: &Packet, at: Transforms, n: u32, args: &[u32; 5], facing: i32, motion: Motion) -> Option<(u32, u32)> {
    /// Commands a span takes room for at a time.
    const ROOM: u32 = 128;
    let thin = s.thin?;
    let manager = engine::element_manager();
    if engine::count(manager, plan::chunk(p)) < thin.least {
        return None; // (most have no tree: nothing else is asked about them)
    }
    let c = scene::look(manager, plan::chunk(p), now(), Some((thin.frame, thin.least)))?;
    let tree = c.tree?;
    // its material's passes move nothing the trees were not measured for, nor does this pipeline; and it is the chunk's own list
    let allowed = contract::verdict(p[0]) == contract::Verdict::Levels && contract::Verdict::of(motion) == contract::Verdict::Levels && [args[0], args[2], args[3]] == [tree.0.indices, 0, 0] && (s.list == 0 || s.list == list);
    let mut members: Vec<Member> = Vec::new();
    let (mut cuts, mut coarser) = (Vec::new(), false);
    for i in 0..n {
        let Some(transform) = at.get(i) else { return None };
        let late = plan::persistent(p) && engine::persistent_late(p[1], i) && !late_ignored();
        let by = thin.decide(c.slot, c.generation, tree, transform, late, facing, allowed);
        coarser |= by.is_some_and(|b| b.1);
        cuts.extend(by.map(|b| b.0));
        let (slot, first) = (c.slot | plan::LATE | if by.is_some() { plan::CUT } else { 0 }, args[4] + i);
        if !members.last_mut().is_some_and(|m| m.take(slot, first, 1)) {
            members.push(Member { slot, instances: by.map_or(1, |b| b.0) << 17, place: first, generation: c.generation & !plan::LAST });
        }
    }
    if cuts.is_empty() {
        return None;
    }
    let refused = |thin: &Thin, s: &Span| {
        if coarser {
            once::other_way(thin.frame, s.stage);
            scene::keep_exact(c.slot, thin.frame);
        }
        None
    };
    if !allowed {
        return refused(&thin, s);
    }
    let held = members.iter().take_while(|m| scene::hold(m.slot(), m.generation)).count();
    if held != members.len() {
        members[..held].iter().for_each(|m| scene::release(m.slot()));
        return refused(&thin, s);
    }
    let more = members.len() as u32;
    let room = matches!(s.late.last(), Some(Held::Open(i)) if i.members.len() as u32 + more <= i.commands.1);
    if !room {
        match Item::late(more.max(ROOM)) {
            Some(item) => s.late.push(Held::Open(item)),
            None => {
                members.iter().for_each(|m| scene::release(m.slot()));
                return refused(&thin, s);
            }
        }
    }
    let Some(Held::Open(item)) = s.late.last_mut() else {
        members.iter().for_each(|m| scene::release(m.slot()));
        return refused(&thin, s);
    };
    s.list = list;
    once::count(once::O_LATE, 1);
    once::count(once::O_LATE_INSTANCES, cuts.len() as u64);
    let first = item.commands.0 + item.members.len() as u32;
    item.members.extend(members);
    item.cuts.books = thin.books;
    item.cuts.numbers.extend(cuts);
    if !item.cuts.trees.last().is_some_and(|l| core::ptr::eq(&**l, tree.0)) {
        tree.0.readers.fetch_add(1, SeqCst);
        item.cuts.trees.push(lod::table::share(tree.0));
    }
    Some((first, more))
}
fn use_buffers() -> Option<&'static engine::UseBuffers> {
    static FOUND: OnceLock<Option<engine::UseBuffers>> = OnceLock::new();
    FOUND.get_or_init(engine::UseBuffers::find).as_ref()
}
#[cfg(feature = "rust-build")]
unsafe fn render_context() -> usize {
    crate::render_tls::current_render_context(crate::stereo_shared::g_exe_base as usize)
}
#[cfg(not(feature = "rust-build"))]
unsafe fn render_context() -> usize {
    0
}

/// Whether the draw about to be made is a group's (or shows a pipeline groups wait for).
#[inline]
pub fn asked() -> bool {
    RECORDING.get() && !matches!(NOW.get(), Now::Nothing)
}
/// The group's pipeline for what the engine has bound is this one, or is not there (yet): whether it is to be drawn with.
/// `facing`: the side of a triangle it draws.
pub fn pipeline(there: bool, facing: i32) -> bool {
    match NOW.get() {
        Now::Ask(key) => {
            if there {
                set_ready(key, Some(facing));
            }
            false
        }
        Now::Group(i) if !there || !as_known(i, facing) => {
            if let Some(s) = SPAN.take() {
                // the engine found another pipeline than the last time: asked again
                let g = &s.plan.groups[i];
                // SAFETY: the engine's table, one of whose packets it just drew.
                let handle = unsafe { engine::pipeline_handle(engine::element_manager(), contract::pipeline(g.head[0])) };
                set_ready((handle, g.layout, s.stage), None);
                SPAN.set(Some(s));
            }
            add(S_REFUSED, 1);
            false
        }
        Now::Group(_) => {
            let refuse = fault(FAULT_REFUSE);
            add(S_REFUSED + 1, u64::from(refuse));
            !refuse
        }
        Now::Nothing => false,
    }
}
/// What was left out of a group's chunks was left out for the pipeline it is drawn with.
fn as_known(group: usize, facing: i32) -> bool {
    let Some(s) = SPAN.take() else { return false };
    let is = s.facing.get(group).is_none_or(|f| *f == facing);
    SPAN.set(Some(s));
    is
}
/// The instances' buffer, where the group about to be drawn has its own (vertex buffer 7).
pub fn instances() -> Option<(u64, u32, u32)> {
    let Now::Group(i) = NOW.get() else { return None };
    let s = SPAN.take()?;
    let persistent = s.plan.groups[i].persistent;
    SPAN.set(Some(s));
    (!persistent).then(|| (INSTANCES.load(Relaxed), gpu::INSTANCES * 48, 48))
}
/// The group in place of the engine's draw, with its root, pipeline, tables and views on the list.
///
/// # Safety
/// A list this thread records; `execute` is its ExecuteIndirect, `signature` that of the root on it.
pub unsafe fn draw(list: *mut c_void, execute: usize, signature: usize) -> bool {
    type ExecuteIndirect = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64);
    let (Now::Group(i), Some(mut s)) = (NOW.get(), SPAN.take()) else { return false };
    let mut done = false;
    if let Some(item) = s.item.as_ref().filter(|_| execute != 0 && (s.list == 0 || s.list == list as usize) && !s.drawn[i]) {
        let g = &s.plan.groups[i];
        let f: ExecuteIndirect = core::mem::transmute(execute);
        let _own = cvr_host::probe::Internal::new();
        let most = if fault(FAULT_ONE) { 1 } else { g.count - u32::from(fault(FAULT_LOSE)) };
        if !fault(FAULT_NOTHING) {
            f(
                list,
                signature as *mut c_void,
                most,
                COMMANDS.load(Relaxed) as *mut c_void,
                u64::from(item.commands.0 + g.first) * u64::from(gpu::COMMAND_BYTES),
                COUNTS.load(Relaxed) as *mut c_void,
                u64::from(item.counts.0 + i as u32) * 4,
            );
        }
        s.list = list as usize;
        s.drawn[i] = true;
        done = true;
    } else {
        add(S_REFUSED + 2, 1);
    }
    SPAN.set(Some(s));
    done
}

/// How many of these lists have to be given to the queue before the commands of the others can be made: those up to the last
/// one that copies the frame's depth, if one behind it draws what may be hidden; 0: none.
///
/// # Safety
/// The submission's lists.
#[cfg(feature = "rust-build")]
pub unsafe fn apart(count: u32, lists: *const *mut c_void) -> u32 {
    if ANY.load(Acquire) == 0 || lists.is_null() || CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed) & HIDDEN << 1 == 0 {
        return 0;
    }
    let lists: &[usize] = core::slice::from_raw_parts(lists.cast(), count as usize);
    let Some(last) = depth::last_copy(lists) else { return 0 };
    let known = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let asks = |l: &usize| known.as_ref().and_then(|k| k.get(l)).is_some_and(|items| items.iter().any(|i| i.view() != 0));
    if lists[last + 1..].iter().any(asks) { last as u32 + 1 } else { 0 }
}
/// The engine's lists are about to be given to a queue: the list that makes their commands, which has to go right before
/// them, in the same call; null: they need none. `prepared` says that it was given.
///
/// # Safety
/// The submission's queue, lists and the queue's own ExecuteCommandLists.
pub unsafe fn before_submit(queue: *mut c_void, count: u32, lists: *const *mut c_void, original: gpu::Execute) -> *mut c_void {
    let none = core::ptr::null_mut();
    #[cfg(feature = "rust-build")]
    super::flight::given(count, lists);
    if ANY.load(Acquire) == 0 || lists.is_null() || queue.is_null() {
        return none;
    }
    let begin = if timing() { super::lod::cycles() } else { 0 };
    let items: Vec<Arc<Item>> = {
        let known = LISTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(known) = known.as_ref() else { return none };
        core::slice::from_raw_parts(lists, count as usize).iter().filter_map(|l| known.get(&(*l as usize))).flatten().cloned().collect()
    };
    if items.is_empty() {
        return none;
    }
    let mut guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    let Some(g) = guard.as_mut() else { return none };
    let draws: usize = items.iter().map(|i| i.members.len()).sum();
    #[cfg(feature = "rust-build")]
    let depth = depth::drawn(items.iter().map(|i| i.view()).filter(|v| *v != 0).max());
    #[cfg(not(feature = "rust-build"))]
    let depth = None;
    let (list, made) = g.prepare(queue, original, &items, depth.as_ref(), false);
    #[cfg(feature = "rust-build")]
    depth::given(core::slice::from_raw_parts(lists.cast(), count as usize));
    add(S_SUBMITTED, draws as u64);
    gpu::count_submission();
    if made == gpu::Made::Here {
        add(S_BACKUP, 1);
        add(S_BACKUP + 1, draws as u64);
    }
    if begin != 0 {
        CyberpunkVR_VirtualGeometryGroupCost[64 * 3].fetch_add(super::lod::cycles().wrapping_sub(begin), Relaxed);
    }
    list
}
/// The queue has the list `before_submit` made, and the engine's behind it.
pub fn prepared() {
    if let Some(g) = GPU.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        g.given();
    }
}
/// They were given to it.
///
/// # Safety
/// As `before_submit`.
#[cfg(feature = "rust-build")]
pub unsafe fn after_submit(queue: *mut c_void, count: u32, lists: *const *mut c_void, original: gpu::Execute) {
    if !lists.is_null() && !queue.is_null() {
        proof::submitted(queue, core::slice::from_raw_parts(lists.cast(), count as usize), original);
        pictures::submitted(queue, core::slice::from_raw_parts(lists.cast(), count as usize));
    }
}
/// The list is reset, or gone: it draws nothing of ours any more.
pub fn list_reset(list: usize) {
    if cvr_host::probe::internal() {
        return; // a list of ours, maybe under the lock of what is asked for here
    }
    #[cfg(feature = "rust-build")]
    {
        proof::list_reset(list);
        pictures::list_reset(list);
        depth::list_reset(list);
    }
    if ANY.load(Relaxed) == 0 {
        return;
    }
    let items = {
        let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lists) = lists.as_mut() else { return };
        let items = lists.remove(&list);
        ANY.store(lists.len(), Release);
        items
    };
    drop(items);
}

/// Once a frame, between two of them.
#[cfg(feature = "rust-build")]
pub fn present(mode: u32) {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::ID3D12Device;
    /// Presents after the mode was left until its memory is given back; those a chunk nobody draws keeps its slot for.
    const KEPT: u32 = 7200;
    const UNSEEN: u32 = 600;
    static IDLE: AtomicU32 = AtomicU32::new(0);
    static IDLE_ASKED: AtomicU64 = AtomicU64::new(0);
    static FAILED: AtomicUsize = AtomicUsize::new(0);
    let wanted = mode == MODE && !super::force_fallback_active();
    proof::present();
    pictures::present();
    let pool = if trees_wanted(mode) { lod::service::pool() } else { None };
    let mut guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    if !wanted && guard.is_none() {
        return;
    }
    let raw = crate::device_creation::game_objects::game_device();
    // SAFETY: the game's device, or null.
    let device = unsafe { ID3D12Device::from_raw_borrowed(&raw) };
    // SAFETY: a live device's own word.
    let alive = device.is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_ok());
    let mut trusted = true;
    if let Some(g) = guard.as_mut() {
        let same_device = alive && g.device.as_raw() == raw;
        if same_device && !g.preparing() {
            // SAFETY: its own objects.
            unsafe { g.tell() };
        }
        // SAFETY: as above.
        let (draws, totals) = unsafe { g.harvest() };
        // SAFETY: as above.
        trusted = if !same_device {
            true
        } else if g.preparing() {
            *TRUST.lock().unwrap_or_else(|e| e.into_inner()) == audit::Trust::Whole
        } else {
            unsafe { trust(g, totals.map(|t| t[1])) }
        };
        add(S_OVER, draws);
        for (to, n) in CyberpunkVR_VirtualGeometryGroupStats[S_GPU..S_NOW].iter().zip(totals.iter().flatten()) {
            to.store(u64::from(*n), Relaxed);
        }
        for (to, n) in CyberpunkVR_VirtualGeometryGroupCuts.iter().zip(totals.iter().flatten().skip(gpu::CUTS_AT)) {
            to.store(u64::from(*n), Relaxed);
        }
        if CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed) & HIDDEN << 1 != 0 && wanted && same_device && !g.preparing() {
            // SAFETY: as above.
            unsafe { g.follow() };
        }
        if let Some(t) = &totals {
            SPARED.store(t[gpu::SPARED_AT], Relaxed);
            for (to, n) in CyberpunkVR_VirtualGeometryAsked.iter().zip(&t[gpu::ASKED_AT..]) {
                to.store(u64::from(*n), Relaxed);
            }
            use super::pages::{put_count, N_DRAWN, N_DRAWN_BYTES, N_MISSED};
            let c = &t[gpu::CUTS_AT + 16..];
            put_count(N_MISSED, c[0].into());
            put_count(N_DRAWN, c[1].into());
            put_count(N_DRAWN_BYTES, u64::from(c[2]) | u64::from(c[3]) << 32);
        }
        if !same_device {
            ON.store(false, SeqCst);
            // lists of the other device may still name it
            // SAFETY: as above.
            static ASKED: AtomicU64 = AtomicU64::new(0);
            if !g.preparing() && ANY.load(Acquire) == 0 && unsafe { g.over(&ASKED) } {
                ASKED.store(0, Relaxed);
                scene::forget();
                depth::forget();
                reset_trust();
                *READY.write().unwrap_or_else(|e| e.into_inner()) = None;
                *guard = None;
            }
        }
    }
    if wanted && alive && guard.is_none() && FAILED.load(Relaxed) != raw as usize {
        // SAFETY: a live device.
        *guard = device.cloned().and_then(|d| unsafe { gpu::Gpu::create(d) });
        match guard.as_ref() {
            Some(g) => {
                COMMANDS.store(g.commands.as_raw() as usize, SeqCst);
                COUNTS.store(g.counts.as_raw() as usize, SeqCst);
                // SAFETY: a buffer of its own.
                INSTANCES.store(unsafe { g.instances.GetGPUVirtualAddress() }, SeqCst);
                INSTANCE_DATA.store(g.instance_data, SeqCst);
                LATE.store(g.late.as_raw() as usize, SeqCst);
                scene::forget();
                reset_trust();
                cvr_host::log!("[virtual-geometry] mode 7: ready; the engine's own bookkeeping of buffers {}\n", if use_buffers().is_some() { "found" } else { "NOT FOUND: no groups" });
            }
            None => {
                FAILED.store(raw as usize, Relaxed); // (not tried again every frame)
                cvr_host::log!("[virtual-geometry] mode 7: its buffers or its shader were refused\n");
            }
        }
    }
    if let Some(g) = guard.as_mut().filter(|g| alive && g.device.as_raw() == raw && !g.preparing()) {
        // SAFETY: a live device's.
        unsafe {
            depth::present(g, false);
        }
    }
    if let Some(g) = guard.as_mut() {
        /// Presents a thread may still make the walks of a frame in that began before them.
        const SETTLED: u32 = 4;
        static OTHER: AtomicU32 = AtomicU32::new(0);
        static ASKED: AtomicU64 = AtomicU64::new(0);
        let pool = pool.filter(|_| wanted && alive && g.device.as_raw() == raw);
        let output = match pool {
            // SAFETY: the game's device, which the pool is of.
            Some(pool) if g.walks(&pool) => unsafe { g.trees(&pool) },
            Some(pool) => {
                // the trees are of another pool: no walk is made until nobody makes, holds or runs one through the old one
                let waited = OTHER.fetch_add(1, Relaxed);
                if waited == 0 {
                    ASKED.store(0, Relaxed);
                    scene::uproot();
                }
                let has_tree_lists = || {
                    let lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
                    lists.as_ref().is_some_and(|m| m.values().flatten().any(|i| !i.cuts.numbers.is_empty() || !i.cuts.trees.is_empty()))
                };
                // SAFETY: as above.
                let through = !g.preparing() && waited >= SETTLED && (ASKED.load(Relaxed) != 0 || !has_tree_lists()) && unsafe { g.over(&ASKED) };
                if through {
                    OTHER.store(0, Relaxed);
                    // SAFETY: as above.
                    unsafe { g.trees(&pool) }
                } else {
                    None
                }
            }
            None => None,
        };
        OUTPUT.store(output.unwrap_or(0), Release);
    }
    let on = wanted && alive && trusted && use_buffers().is_some() && guard.as_ref().is_some_and(|g| g.device.as_raw() == raw);
    if on != ON.swap(on, SeqCst) {
        cvr_host::log!("[virtual-geometry] mode 7: groups {}\n", if on { "on" } else { "off" });
    }
    if on {
        IDLE.store(0, Relaxed);
        IDLE_ASKED.store(0, Relaxed);
        let now = now();
        if now % 256 == 0 {
            scene::collect(now, UNSEEN);
        }
    } else if guard.as_ref().is_some_and(|g| !g.preparing()) && IDLE.fetch_add(1, Relaxed) > KEPT && ANY.load(Acquire) == 0 {
        // SAFETY: its own objects.
        if guard.as_mut().is_some_and(|g| unsafe { depth::present(g, true) && g.over(&IDLE_ASKED) }) {
            scene::forget();
            reset_trust();
            *guard = None;
        }
    }
    let (slots, given_up) = scene::population();
    let what = [slots, given_up, TAKEN[0].load(Relaxed) as usize, TAKEN[1].load(Relaxed) as usize, ANY.load(Relaxed), guard.as_ref().map_or(0, gpu::Gpu::flying), scene::WRITTEN.load(Relaxed) as usize, gpu::SUBMITTED.load(Relaxed) as usize];
    for (to, n) in CyberpunkVR_VirtualGeometryGroupStats[S_NOW..].iter().zip(what) {
        to.store(n as u64, Relaxed);
    }
}

#[cfg(test)]
pub mod tests {
    /// The table and the lists are one for the process: the tests that write them go one after another.
    pub fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }
    use super::*;

    #[test]
    fn a_frame_asks_what_its_eyes_see_and_the_held_camera_does_not() {
        let _one = alone();
        let mut seen = Seen { how: 0, ..Default::default() };
        let was = once::tests::fresh(&seen);
        let books = begin_frame(was.own + 1, was, true, &mut seen);
        // (this view's depth does not fall with the distance: nothing is hidden by it)
        let want = CyberpunkVR_VirtualGeometryGroupTrees.load(Relaxed) >> 1 & (IN_VIEW | FACING | ERRORS);
        assert_eq!(want, IN_VIEW | FACING | ERRORS);
        assert_eq!(once::book(books.own, true).unwrap().seen().how, want, "the frame's own walks leave out what neither eye sees");
        assert_eq!(once::book(books.held, false).unwrap().seen().how, ERRORS, "those that are kept over frames must not");
    }

    #[test]
    fn a_span_writes_its_instances_one_part_behind_the_other_and_no_others() {
        let _one = alone();
        let mut memory = vec![[0u8; 48]; 12];
        INSTANCE_DATA.store(memory.as_mut_ptr(), SeqCst);
        let from: Vec<[u8; 48]> = (1..=9).map(|n| [n; 48]).collect();
        let item = core::mem::ManuallyDrop::new(Item { members: Vec::new(), commands: (0, 0), counts: (0, 0), instances: (4, 5), cuts: Cuts::default(), asks: Asks::default() });
        // SAFETY: memory of the test's own.
        unsafe { item.place([(&raw const from[6], 2), (&raw const from[0], 3)].into_iter()) };
        INSTANCE_DATA.store(core::ptr::null_mut(), SeqCst);
        assert_eq!(memory.iter().map(|m| m[47]).collect::<Vec<_>>(), [0, 0, 0, 0, 7, 8, 1, 2, 3, 0, 0, 0]);
    }

    /// Where a span's packets become ours: with everything the reserve needs for them, or not at all.
    #[test]
    fn a_span_without_a_reserve_is_the_engines_and_every_draw_has_one_owner() {
        let _one = alone();
        scene::forget();
        let packet = |i: u64| -> Packet { [1 << 59 | 3 << 45 | (i & 0x7FFF) << 17, 1 << 51 | (i & 0x1_FFFF) << 33 | 1 << 18] };
        let slots: Vec<(u32, u32)> = (0..5000).map(|i| scene::put(engine::Placed { count: 3, layout: 1, buffers: [i + 1, 0, 0, 0, 0], ..Default::default() })).collect();
        let span: Vec<Packet> = (0..5000).map(packet).collect();
        let mut plan = Plan::default();
        plan.split(&span, 4, gpu::COMMANDS as usize / 4, |_| None, |row, to| to.extend(row.iter().map(|p| Ok(plan::Found { slot: slots[plan::chunk(p)].0, generation: slots[plan::chunk(p)].1, ..Default::default() }))), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.members.len(), plan.kept.len()), (5000, 1));
        let (mut items, mut ours, mut engines) = (Vec::new(), 0, 0);
        for _ in 0..20 {
            match Item::new(&plan, Cuts::default()) {
                Some(item) => {
                    ours += item.members.len();
                    items.push(item);
                }
                None => engines += span.len(),
            }
        }
        // more distinct chunks in a span than the reserve once had room for, more spans than there are commands
        assert_eq!((items.len(), ours + engines), (gpu::COMMANDS as usize / 5000, 20 * span.len()));
        let mut ranges: Vec<_> = items.iter().map(|i| i.commands).collect();
        ranges.sort_unstable();
        assert!(ranges.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0) && ranges.iter().all(|r| r.0 + r.1 <= gpu::COMMANDS), "no two spans have a command in common");
        items.clear();
        // and no more spans than there are lists of the reserve
        plan.split(&span[..4], 4, 100, |_| None, |row, to| to.extend(row.iter().map(|p| Ok(plan::Found { slot: slots[plan::chunk(p)].0, generation: slots[plan::chunk(p)].1, ..Default::default() }))), |_, _| Some(0), |_, _, _, _| None);
        items.extend((0..gpu::RESERVES + 3).filter_map(|_| Item::new(&plan, Cuts::default())));
        assert_eq!(items.len(), gpu::RESERVES);
        items.pop();
        items.extend(Item::new(&plan, Cuts::default()));
        assert_eq!((items.len(), LIVE.load(SeqCst)), (gpu::RESERVES, gpu::RESERVES));
        items.clear();
        assert_eq!((LIVE.load(SeqCst), room(|r| r[0].free())), (0, u64::from(gpu::COMMANDS)));
        scene::forget();
        scene::take_dirty();
    }
}
