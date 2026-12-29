//! Statics are taken over before the engine makes their packets.
//!
//! Every frame the engine throws all chunk, material and pipeline numbers away (sub_1433E0D90) and every visible proxy's
//! gather (sub_14344B7D0 -> sub_14344BD50 -> sub_14344ABE0) makes its packets anew: sub_14344B170 for each chunk looks up the
//! material's techniques for the passes, gives chunk and material their numbers and appends a packet a technique to the
//! view's lists. sub_1434EEF50 copies a stage's lists together, filters them (three more reads of memory a packet) and sorts
//! them; sub_1434EF0C0 records them.
//!
//! What sub_14344B170 makes of a chunk with persistent instances follows from the material, the passes and a few flags (the
//! `key`) but for four fields: the chunk's number, its distance (for the sort alone), the object, the instances. So in a
//! frame the first of a key goes the engine's way, the leader. The others are held: 16 bytes each, no packets, nothing to
//! copy, filter or sort. Where a leader is recorded, whoever it is recorded for, the packets of those it leads are put behind
//! it, word for word those the engine would have made. From there on everything is as it was: a group that cannot be drawn
//! goes back to the engine as packets.
//!
//! Only for the view whose stages are recorded here, for keys whose packets were all of stages seen recorded here, one of
//! them the depth prepass or the G-buffer (3, 6): nothing is held before a leader's packets have been seen.

use super::plan::{self, Packet};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::cell::Cell;

/// 0: every packet is made by the engine.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryEarly: AtomicU32 = AtomicU32::new(1);
/// While GroupTime is on (the gathers' threads have no counter in common otherwise): calls of the emitter for the view,
/// leaders, calls held, packets not made for them. Always: packets made at the recording, leaders met there; keys with
/// something held whose leader nobody recorded; calls there was no room for. While GroupTime is on: calls held whose list the
/// engine was asked for to be compared, those that differed; cycles in the engine's emitter and its calls, cycles in holding
/// and in putting back. Always: keys; times it was turned off for what was not met. And, compared,
/// those that were others for one frame, for the engine's own answer had changed (`DOUBT`).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryEarlyStats: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
const S_CALLS: usize = 0;
const S_LEADERS: usize = 1;
const S_HELD: usize = 2;
const S_NOT_MADE: usize = 3;
const S_MADE: usize = 4;
const S_MET: usize = 5;
const S_LOST: usize = 6;
const S_NO_ROOM: usize = 7;
const S_COMPARED: usize = 8;
const S_DIFFERENT: usize = 9;
const S_ENGINE_CYCLES: usize = 10;
const S_ENGINE_CALLS: usize = 11;
const S_HOLD_CYCLES: usize = 12;
const S_PUT_CYCLES: usize = 13;
const S_KEYS: usize = 14;
const S_OFF: usize = 15;
const S_CHANGED: usize = 16;
#[inline]
fn add(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryEarlyStats[what].fetch_add(n, Relaxed);
}

/// What one call of the emitter is asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Call {
    /// All its packets follow from but for what is below.
    key: [u64; KEY],
    /// Without the chunk's number: what every one of its packets has, those with the fade's flag besides.
    first: [u64; 2],
    /// The object, the count of instances, the first (as the packet's second word has them).
    second: u64,
}
const KEY: usize = 5;
/// The fields that are the call's own.
const OWN_FIRST: u64 = 0x7FFF << 17 | 0x1FFF;
const OWN_SECOND: u64 = (1 << 50) - 1;
/// The object and the first instance.
const WHO: u64 = OWN_SECOND & !(0x7FFF << 18);

/// A packet the material's list has: the words, the stage, whether it has the fade's flag.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
struct Listed {
    first: u64,
    second: u64,
    stage: u32,
    fades: bool,
}
const LISTED: usize = 8;

const CLASSES: usize = 4096;
const PROBES: usize = 8;
const ROWS: usize = 1 << 15;
const BLOCK: u32 = 64;
const FREE: u64 = 0;
const WRITING: u64 = 1;
const THERE: u64 = 2;
const LEARNING: u64 = 3;
/// A key in a frame.
struct Class {
    /// The frame, and below it (2 bits) FREE, WRITING, THERE.
    state: AtomicU64,
    key: [AtomicU64; KEY],
    /// The leader: its object and first instance; its chunk's number.
    who: AtomicU64,
    chunk: AtomicU32,
    /// The next class with a leader of the same chunk, and 1.
    next: AtomicU32,
    /// The last row held, and 1.
    rows: AtomicU32,
    met: AtomicU32,
    /// The upper halves of the leader's packets, and bit 32.
    packets: [AtomicU64; LISTED],
}
#[allow(clippy::declare_interior_mutable_const)]
const NOBODY: Class = Class { state: AtomicU64::new(FREE), key: [const { AtomicU64::new(0) }; KEY], who: AtomicU64::new(0), chunk: AtomicU32::new(0), next: AtomicU32::new(0), rows: AtomicU32::new(0), met: AtomicU32::new(0), packets: [const { AtomicU64::new(0) }; LISTED] };
/// The chunk's number, its distance (from bit 16), the next row and 1 (from bit 32); the packet's second word's own fields.
type Row = [AtomicU64; 2];

struct Table {
    /// The numbers' frame: everything of another one is void.
    frame: AtomicU64,
    classes: [Class; CLASSES],
    rows: [Row; ROWS],
    used: AtomicU32,
    /// By the chunk's number: the frame (32 bits), the last class with a leader of that chunk and 1.
    of_chunk: [AtomicU64; 1 << 15],
    /// By the key's hash: its upper bits, 14 bits of the frame it was learned in, 1: may be taken over, 2: may not.
    known: [AtomicU64; KNOWN],
    /// Classes with rows, those whose leader was recorded.
    led: AtomicU32,
    met: AtomicU32,
}
const KNOWN: usize = 8192;
/// Frames until a key that may not be taken over is looked at again.
const AGAIN: u64 = 256;
static TABLE: Table = Table {
    frame: AtomicU64::new(1),
    classes: [NOBODY; CLASSES],
    rows: [const { [const { AtomicU64::new(0) }; 2] }; ROWS],
    used: AtomicU32::new(0),
    of_chunk: [const { AtomicU64::new(0) }; 1 << 15],
    known: [const { AtomicU64::new(0) }; KNOWN],
    led: AtomicU32::new(0),
    met: AtomicU32::new(0),
};

fn hash(key: &[u64; KEY]) -> u64 {
    let h = key.iter().fold(0x9E37_79B9_7F4A_7C15u64, |h, w| (h.rotate_left(23) ^ w).wrapping_mul(0xA076_1D64_78BD_642F));
    h ^ h >> 29
}
enum Offer {
    /// The engine makes its packets; what they are is written down for this class (`Table::learn`).
    Lead(usize, u64),
    /// Nothing is made for it now.
    Held(usize),
    Engine,
}
thread_local! {
    /// Rows this thread may fill: of a frame, from, until.
    static MINE: Cell<(u64, u32, u32)> = const { Cell::new((0, 0, 0)) };
}
impl Table {
    /// `chunk`: gives the chunk's number, as the engine would (0: there is none).
    fn offer(&self, call: &Call, chunk: impl FnOnce() -> u32) -> Offer {
        let frame = self.frame.load(Acquire);
        let h = hash(&call.key);
        let known = self.known[h as usize % KNOWN].load(Relaxed);
        let (same, kind) = ((known ^ h) >> 16 == 0, known & 3);
        if same && kind == 2 && (frame.wrapping_sub(known >> 2) & 0x3FFF) < AGAIN {
            return Offer::Engine;
        }
        for i in 0..PROBES {
            let at = ((h >> 32) as usize + i) % CLASSES;
            let c = &self.classes[at];
            let mut state = c.state.load(Acquire);
            if state >> 2 < frame && state & 3 != WRITING && c.state.compare_exchange(state, frame << 2 | WRITING, Acquire, Relaxed).is_ok() {
                let number = chunk();
                if number == 0 {
                    c.state.store(FREE, Release);
                    return Offer::Engine;
                }
                c.key.iter().zip(call.key).for_each(|(to, w)| to.store(w, Relaxed));
                c.who.store(call.second & WHO, Relaxed);
                c.chunk.store(number, Relaxed);
                c.rows.store(0, Relaxed);
                c.met.store(0, Relaxed);
                c.packets.iter().for_each(|p| p.store(0, Relaxed));
                let of = &self.of_chunk[number as usize & 0x7FFF];
                let mut last = of.load(Relaxed);
                loop {
                    c.next.store(if last >> 32 == frame & 0xFFFF_FFFF { last as u32 } else { 0 }, Relaxed);
                    match of.compare_exchange_weak(last, (frame & 0xFFFF_FFFF) << 32 | (at as u64 + 1), Release, Relaxed) {
                        Ok(_) => break,
                        Err(now) => last = now,
                    }
                }
                c.state.store(frame << 2 | LEARNING, Release);
                return Offer::Lead(at, frame);
            }
            // (whoever writes it asks for a chunk's number and nothing else)
            let mut turns = 0u32;
            state = c.state.load(Acquire);
            while state & 3 == WRITING {
                turns += 1;
                if turns < 2000 { core::hint::spin_loop() } else { std::thread::yield_now() }
                state = c.state.load(Acquire);
            }
            if state == frame << 2 | LEARNING && c.key.iter().zip(call.key).all(|(k, w)| k.load(Relaxed) == w) {
                return Offer::Engine;
            }
            if state != frame << 2 | THERE || !c.key.iter().zip(call.key).all(|(k, w)| k.load(Relaxed) == w) {
                continue;
            }
            if !(same && kind == 1) {
                return Offer::Engine; // (what its packets are is only being learned)
            }
            let Some(row) = self.row(frame) else {
                add(S_NO_ROOM, 1);
                return Offer::Engine;
            };
            let number = chunk();
            if number == 0 {
                return Offer::Engine;
            }
            let r = &self.rows[row as usize];
            r[1].store(call.second, Relaxed);
            let own = u64::from(number) | (call.first[0] & 0x1FFF) << 16;
            let mut last = c.rows.load(Relaxed);
            loop {
                r[0].store(own | u64::from(last) << 32, Relaxed);
                match c.rows.compare_exchange_weak(last, row + 1, Release, Relaxed) {
                    Ok(_) => break,
                    Err(now) => last = now,
                }
            }
            if last == 0 {
                self.led.fetch_add(1, Relaxed);
            }
            return Offer::Held(at);
        }
        Offer::Engine
    }
    fn row(&self, frame: u64) -> Option<u32> {
        let (of, mut from, mut until) = MINE.get();
        if of != frame || from == until {
            from = self.used.fetch_add(BLOCK, Relaxed);
            if from as usize + BLOCK as usize > ROWS {
                self.used.fetch_sub(BLOCK, Relaxed);
                return None;
            }
            until = from + BLOCK;
        }
        MINE.set((frame, from + 1, until));
        Some(from)
    }
    /// The leader's list: what its packets are, and whether the key may be taken over from now on. `stages`: those seen
    /// recorded.
    fn learn(&self, at: usize, frame: u64, call: &Call, list: &[Listed], stages: u64) {
        let c = &self.classes[at];
        for (to, l) in c.packets.iter().zip(list) {
            to.store(1 << 32 | (l.first | call.first[usize::from(l.fades)]) >> 32, Release);
        }
        const FIRST: u64 = 1 << 3 | 1 << 6;
        let of = list.iter().fold(0u64, |of, l| of | 1u64.checked_shl(l.stage).unwrap_or(1 << 63));
        let may = !list.is_empty() && list.len() <= LISTED && of & !stages == 0 && of & FIRST != 0;
        let h = hash(&call.key);
        let known = &self.known[h as usize % KNOWN];
        let now = h >> 16 << 16 | (frame & 0x3FFF) << 2 | if may { 1 } else { 2 };
        if known.swap(now, Relaxed) >> 16 != now >> 16 {
            add(S_KEYS, 1);
        }
        if may {
            let _ = c.state.compare_exchange(frame << 2 | LEARNING, frame << 2 | THERE, Release, Relaxed);
        }
    }
    /// The class whose leader's packet this is.
    fn led_by(&self, p: &Packet, frame: u64) -> Option<&Class> {
        let last = self.of_chunk[plan::chunk(p)].load(Acquire);
        if last >> 32 != frame & 0xFFFF_FFFF {
            return None;
        }
        let mut next = last as u32;
        while next != 0 {
            let c = &self.classes[next as usize - 1];
            if c.who.load(Relaxed) == p[1] & WHO && c.rows.load(Relaxed) != 0 && c.packets.iter().any(|h| h.load(Acquire) == 1 << 32 | p[0] >> 32) {
                return Some(c);
            }
            next = c.next.load(Relaxed);
        }
        None
    }
    /// The packets with those that were held behind their leaders; false: there are none, and `to` is not touched.
    fn put_back(&self, packets: &[Packet], to: &mut Vec<Packet>) -> bool {
        if self.led.load(Acquire) == 0 {
            return false;
        }
        let frame = self.frame.load(Acquire);
        let mut from = None;
        let mut rows: Vec<[u64; 2]> = Vec::new();
        let (mut made, mut met) = (0, 0);
        for (i, p) in packets.iter().enumerate() {
            let class = if plan::persistent(p) { self.led_by(p, frame) } else { None };
            let Some(c) = class else { continue };
            let begin = *from.get_or_insert_with(|| {
                to.clear();
                0
            });
            to.extend_from_slice(&packets[begin..=i]);
            from = Some(i + 1);
            rows.clear();
            let mut next = c.rows.load(Acquire);
            while next != 0 {
                let r = &self.rows[next as usize - 1];
                let row = [r[0].load(Relaxed), r[1].load(Relaxed)];
                next = (row[0] >> 32) as u32;
                rows.push([row[0] & 0xFFFF_FFFF, row[1]]);
            }
            // (instances of one chunk that are neighbours in the table are one draw, as they are when the engine sorted them)
            rows.sort_unstable_by_key(|r| (r[0] & 0x7FFF, r[1] >> 33));
            to.extend(rows.iter().map(|r| [p[0] & !OWN_FIRST | (r[0] & 0x7FFF) << 17 | r[0] >> 16 & 0x1FFF, p[1] & !OWN_SECOND | r[1]]));
            if c.met.swap(1, Relaxed) == 0 {
                self.met.fetch_add(1, Relaxed);
            }
            made += rows.len() as u64;
            met += 1;
        }
        match from {
            Some(from) => to.extend_from_slice(&packets[from..]),
            None => return false, // (all of them are another part's, or another view's)
        }
        add(S_MADE, made);
        add(S_MET, met);
        true
    }
    /// The engine throws its numbers away: nothing that was held is asked for any more. The classes that led something, and
    /// how many of them were recorded.
    fn void(&self) -> (u32, u32) {
        let was = (self.led.swap(0, SeqCst), self.met.swap(0, SeqCst));
        self.used.store(0, SeqCst);
        self.frame.fetch_add(1, SeqCst);
        was
    }
}

// ---- the engine's side

type Emit = unsafe extern "C" fn(usize, u32, *const u8, *const usize, usize, usize, usize, *const u32) -> i64;
type Element = unsafe extern "C" fn(usize, *mut u16, usize, u32, usize, usize) -> *mut u16;
type Reset = unsafe extern "C" fn(usize) -> usize;
pub const EMIT_RVA: usize = 0x344_B170;
pub const RESET_RVA: usize = 0x33E_0D90;
const ELEMENT_RVA: usize = 0x354_1350;
pub static EMIT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub static RESET_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The lists the view's packets go to whose stages are recorded here; the stages that were.
static OUTPUT: AtomicUsize = AtomicUsize::new(0);
static STAGES: AtomicU64 = AtomicU64::new(0);
/// Frames in a row in which most leaders were not recorded; frames it stays off for that.
static MISSED: AtomicU32 = AtomicU32::new(0);
static REST: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// The emitter's list is asked for (`caught`), and what it was.
    static CATCH: Cell<bool> = const { Cell::new(false) };
    static CAUGHT: Cell<([Listed; LISTED], usize)> = const { Cell::new(([Listed { first: 0, second: 0, stage: 0, fades: false }; LISTED], 0)) };
    static BEHIND: Cell<Vec<Packet>> = const { Cell::new(Vec::new()) };
}
/// sub_14351FC60 made a material's list: 24 bytes a packet, their count at +192.
///
/// # Safety
/// The engine's list.
#[inline]
pub unsafe fn caught(list: usize) {
    if CATCH.get() {
        let n = core::ptr::read_unaligned((list + 192) as *const u32) as usize;
        let mut to = [Listed::default(); LISTED];
        for (i, l) in to.iter_mut().enumerate().take(n) {
            let at = list + 24 * i;
            *l = Listed { first: core::ptr::read_unaligned(at as *const u64), second: core::ptr::read_unaligned((at + 8) as *const u64), stage: core::ptr::read_unaligned((at + 16) as *const u32), fades: *((at + 20) as *const u8) != 0 };
        }
        CAUGHT.set((to, n));
    }
}
#[inline]
unsafe fn at<T: Copy>(p: usize) -> T {
    core::ptr::read_unaligned(p as *const T)
}
/// The distance as sub_14344B170 has it in a packet.
fn distance(metres: f32) -> u64 {
    let bits = metres.to_bits();
    let small = (bits >> 23).wrapping_sub(120) << 23;
    match () {
        _ if !(metres > 0.007_812_5) => 0,
        _ if small & 0x7F80_0000 < 0x1000_0000 => u64::from((bits & 0x807F_FFFF | small) >> 15 & 0x1FFF),
        _ => 0x1FFF,
    }
}
/// None: a call that is more than its packets, or whose packets are not of the kind that is taken over.
///
/// # Safety
/// The emitter's arguments.
#[inline]
unsafe fn read(proxy: usize, desc: usize, context: usize, fade: u8, passes: u64, instances: *const u32) -> Option<Call> {
    let [first, n] = core::ptr::read_unaligned(instances.cast::<[u32; 2]>());
    // persistent instances, one packet of them; nothing that deforms it
    if first == u32::MAX || !(1..=0x7FFF).contains(&n) || at::<usize>(context + 48) != 0 {
        return None;
    }
    let (row, template, parameters) = (at::<usize>(desc + 8), at::<usize>(desc + 16), at::<usize>(desc + 24));
    if row == 0 || template == 0 || parameters == 0 || !matches!(at::<u32>(parameters + 88), 1 | 2) {
        return None; // (of the others the emitter writes something into the proxy)
    }
    let detail = at::<u8>(proxy + 241) & 0xC0;
    let flags = u64::from(at::<u16>(row + 32)) | u64::from(at::<u8>(row + 42)) << 16 | u64::from(fade) << 24 | u64::from(detail) << 32 | u64::from(at::<u8>(context + 64)) << 40 | u64::from(at::<u8>(context + 65)) << 48 | u64::from(at::<u8>(desc + 40)) << 56;
    // (what sub_1434EE570 leaves packets out by, the list of the stage's ten)
    let filter = u64::from(at::<u8>(proxy + 125) >> 3) | u64::from(at::<u8>(context + 24)) << 8;
    let words = distance(at::<f32>(context + 40)) | u64::from(at::<u8>(desc + 40) != 0) << 13 | u64::from(detail) << 54 | 1 << 59;
    Some(Call {
        key: [template as u64, parameters as u64, passes, flags, filter],
        first: [words, words | u64::from(fade & 3) << 56],
        second: u64::from(at::<u32>(proxy + 152) & 0x3_FFFF) | u64::from(n) << 18 | u64::from(first & 0x1_FFFF) << 33,
    })
}
#[cfg(feature = "rust-build")]
fn exe(rva: usize) -> usize {
    // SAFETY: written once, before the engine draws.
    unsafe { crate::stereo_shared::g_exe_base as usize + rva }
}
#[cfg(not(feature = "rust-build"))]
fn exe(_: usize) -> usize {
    unreachable!("no engine in this build")
}
fn cycles() -> u64 {
    // SAFETY: a counter of the processor's.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// sub_14344B170: a proxy's chunk for the passes of a view. `desc`: the chunk's place in its mesh, its level (+6), its row of
/// the proxy's materials, the template, the parameters; `context`: the element manager, the view's lists; `instances`: the
/// first persistent one and their count.
///
/// # Safety
/// The engine's arguments.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn emit(proxy: usize, worker: u32, desc: *const u8, context: *const usize, fade: usize, passes: usize, partial: usize, instances: *const u32) -> i64 {
    let original: Emit = core::mem::transmute(EMIT_ORIGINAL.load(Relaxed));
    let engine = || original(proxy, worker, desc, context, fade, passes, partial, instances);
    let timed = super::timing();
    let output = OUTPUT.load(Relaxed);
    if output == 0 || context.is_null() || *context.add(1) != output {
        return engine(); // (another view's)
    }
    let measured = || {
        let begin = if timed { cycles() } else { 0 };
        let r = engine();
        if timed {
            add(S_ENGINE_CYCLES, cycles() - begin);
            add(S_ENGINE_CALLS, 1);
        }
        r
    };
    if timed {
        add(S_CALLS, 1);
    }
    if !super::on() || CyberpunkVR_VirtualGeometryEarly.load(Relaxed) == 0 || REST.load(Relaxed) != 0 {
        return measured();
    }
    let begin = if timed { cycles() } else { 0 };
    let Some(call) = read(proxy, desc as usize, context as usize, fade as u8, passes as u64, instances) else { return measured() };
    let chunk = || {
        let mesh = at::<usize>(proxy + 216);
        if mesh == 0 {
            return 0;
        }
        let element: Element = core::mem::transmute(exe(ELEMENT_RVA));
        let mut number = 0u16;
        u32::from(*element(mesh, &mut number, *context, at::<u16>(desc as usize).into(), usize::from(*desc.add(6)), u32::MAX as usize)) & 0x7FFF
    };
    let list = |r: &mut i64| {
        CATCH.set(true);
        CAUGHT.set(([Listed::default(); LISTED], 0));
        *r = measured();
        CATCH.set(false);
        CAUGHT.get()
    };
    let mut r = 0;
    match TABLE.offer(&call, chunk) {
        Offer::Engine => r = measured(),
        Offer::Lead(at, frame) => {
            if timed {
                add(S_LEADERS, 1);
            }
            let (listed, n) = list(&mut r);
            // (more than the list has room for is nobody's to hold)
            TABLE.learn(at, frame, &call, if n > LISTED { &[] } else { &listed[..n] }, STAGES.load(Relaxed));
        }
        Offer::Held(at) => {
            if timed {
                add(S_HOLD_CYCLES, cycles() - begin);
                add(S_HELD, 1);
                add(S_NOT_MADE, TABLE.classes[at].packets.iter().filter(|p| p.load(Relaxed) != 0).count() as u64);
                compare(at, &call);
            }
        }
    }
    r
}
/// A key whose packets were not its leader's, and the frame that was in: it is asked about again in one of the next. The engine
/// numbers a material by what is in it (sub_14351B9D0 keeps the number until its textures or constants change), and a
/// template's packets by the pipelines that are ready (sub_143523400): both change while a frame is made, and what comes
/// behind has others for that frame, the engine's own packets too. What is wrong with a key is wrong in every frame.
static DOUBT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Now and then, while it is measured: the material's list for a call that was held is that of its leader. (The list is asked
/// for once more; nothing is appended.)
unsafe fn compare(at: usize, call: &Call) {
    thread_local! {
        static TURN: Cell<u32> = const { Cell::new(0) };
    }
    TURN.set(TURN.get().wrapping_add(1));
    let (key, frame) = (hash(&call.key) | 1, TABLE.frame.load(Relaxed));
    let again = DOUBT[0].load(Acquire) == key && DOUBT[1].load(Relaxed) != frame;
    if TURN.get() % 64 != 0 && !again {
        return;
    }
    let packets: Vec<u64> = TABLE.classes[at].packets.iter().map(|p| p.load(Acquire)).filter(|p| *p != 0).collect();
    if packets.is_empty() {
        return; // (its leader is still being made)
    }
    // as sub_14344B170 asks for it
    let flags = call.key[3];
    let (of_row, factory, fade, both) = (flags as u16, (flags >> 16) as u8, (flags >> 24) as u8, flags >> 48 & 0xFF != 0);
    let template = call.key[0] as usize;
    let bits = u8::from(fade != 0) | if both && of_row & 0x200 != 0 && at_byte(template + 2800) & 0x40 != 0 { 4 } else { 0 };
    let factory = [factory, bits];
    let mut list = [0u64; 32];
    let manager = super::super::lod::engine::element_manager();
    super::super::lod::contract::register_chunk(template, manager, call.key[2], factory.as_ptr(), call.key[1] as usize, list.as_mut_ptr() as usize);
    let n = (list[24] as u32 as usize).min(LISTED);
    let theirs: Vec<u64> = (0..n).map(|i| 1 << 32 | (list[3 * i] | call.first[usize::from((list[3 * i + 2] >> 32) as u8 != 0)]) >> 32).collect();
    add(S_COMPARED, 1);
    if again && DOUBT[0].compare_exchange(key, 0, Relaxed, Relaxed).is_err() {
        return; // (somebody else has asked)
    }
    if theirs != packets && !again {
        DOUBT[1].store(frame, Relaxed);
        DOUBT[0].store(key, Release);
        add(S_CHANGED, 1);
    } else if theirs != packets {
        add(S_DIFFERENT, 1);
        static LINES: AtomicU32 = AtomicU32::new(0);
        if LINES.fetch_add(1, Relaxed) < 20 {
            cvr_host::log!("[vg-early] key {:X?}: the leader's packets {packets:X?}, its own {theirs:X?}\n", call.key);
        }
    }
}
unsafe fn at_byte(p: usize) -> u8 {
    at::<u8>(p)
}
/// sub_1433E0D90: all chunk numbers are given up; between two frames.
///
/// # Safety
/// The engine's argument.
pub unsafe extern "C" fn reset(manager: usize) -> usize {
    let original: Reset = core::mem::transmute(RESET_ORIGINAL.load(Relaxed));
    let (led, met) = TABLE.void();
    add(S_LOST, u64::from(led.saturating_sub(met)));
    let rest = REST.load(Relaxed);
    if rest != 0 {
        REST.store(rest - 1, Relaxed);
    } else if led >= 8 && met * 2 < led {
        // what is held must be recorded: when it is not, somebody else reads the lists, or nobody
        if MISSED.fetch_add(1, Relaxed) == 2 {
            MISSED.store(0, Relaxed);
            REST.store(600, Relaxed);
            STAGES.store(0, Relaxed);
            TABLE.known.iter().for_each(|k| k.store(0, Relaxed));
            add(S_OFF, 1);
            cvr_host::log!("[vg-early] {met} of {led} leaders were recorded: the engine makes every packet for 600 frames\n");
        }
    } else if led != 0 {
        MISSED.store(0, Relaxed);
    }
    original(manager)
}

/// `record` with the engine's span of packets (the first's address, that behind the last), or with one that has what was held
/// in it.
///
/// # Safety
/// sub_1434EF0C0's arguments.
pub unsafe fn whole<R>(span: *const c_void, record: impl FnOnce(*const c_void) -> R) -> R {
    if span.is_null() || TABLE.led.load(Acquire) == 0 {
        return record(span);
    }
    let [begin, end] = core::ptr::read_unaligned(span.cast::<[usize; 2]>());
    if begin == 0 || end <= begin {
        return record(span);
    }
    let timed = super::timing();
    let since = if timed { cycles() } else { 0 };
    let mut behind = BEHIND.take();
    let there = TABLE.put_back(core::slice::from_raw_parts(begin as *const Packet, (end - begin) / 16), &mut behind);
    if timed {
        add(S_PUT_CYCLES, cycles() - since);
    }
    let r = if there {
        let range = behind.as_ptr_range();
        let span = [range.start as usize, range.end as usize];
        record(span.as_ptr().cast())
    } else {
        record(span)
    };
    BEHIND.set(behind);
    r
}
/// A stage of the main view is recorded, both eyes at once: the lists its packets come from. (`arguments`: the graph's
/// context, whose view has them.)
///
/// # Safety
/// sub_1434EF0C0's arguments.
pub unsafe fn recorded(arguments: *const c_void, stage: u32) {
    let context: usize = at(arguments as usize);
    let view: usize = if context == 0 { 0 } else { at(context + 24) };
    let lists: usize = if view == 0 { 0 } else { at(view + 11328) };
    if lists == 0 || stage >= 64 {
        return;
    }
    if OUTPUT.load(Relaxed) != lists + 64 {
        // (another view of the main scene, after a load)
        STAGES.store(0, Relaxed);
        TABLE.known.iter().for_each(|k| k.store(0, Relaxed));
        OUTPUT.store(lists + 64, Relaxed);
    }
    let bit = 1 << stage;
    if STAGES.load(Relaxed) & bit == 0 {
        STAGES.fetch_or(bit, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A table of its own, on the heap (it is large).
    fn table() -> Box<Table> {
        // SAFETY: numbers alone, and all of them may be 0.
        let t = unsafe { Box::<Table>::new_zeroed().assume_init() };
        t.frame.store(1, Relaxed);
        t
    }
    /// A material as the engine has it: its packets for the passes.
    fn listed(material: u64) -> Vec<Listed> {
        let one = |stage: u32, pipeline: u64| Listed { first: (material & 0x1FFF) << 32 | pipeline << 45, second: 3 << 50 & (1 << 51) | (material & 1) << 62, stage, fades: stage == 6 };
        match material % 4 {
            0 => vec![one(6, 7 + material % 50)],
            1 => vec![one(3, 100 + material % 9), one(6, 200 + material % 40)],
            2 => vec![one(3, 60), one(6, 300 + material % 40), one(10, 400)],
            _ => vec![],
        }
    }
    #[derive(Clone, Copy)]
    struct Thing {
        material: u64,
        mesh: u32,
        object: u64,
        first: u64,
        n: u64,
        metres: f32,
        fade: u8,
    }
    fn call(t: &Thing) -> Call {
        let words = distance(t.metres) | 1 << 59;
        Call { key: [t.material * 64 + 0x10_0000, t.material * 8, 0xFFFF, u64::from(t.fade) << 24, 2], first: [words, words | u64::from(t.fade & 3) << 56], second: t.object | t.n << 18 | t.first << 33 }
    }
    /// sub_14344B170: what it appends for a thing.
    fn engine(t: &Thing) -> Vec<(u32, Packet)> {
        let c = call(t);
        listed(t.material).iter().map(|l| (l.stage, [l.first | c.first[usize::from(l.fades)] | u64::from(t.mesh) << 17, l.second & !(1 << 52) | c.second])).collect()
    }
    fn things(n: usize, seed: u64) -> Vec<Thing> {
        let mut x = seed;
        let mut next = |m: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % m
        };
        (0..n)
            .map(|i| {
                // (most materials are on many things, some on one)
                let material = if next(4) == 0 { 1000 + next(3000) } else { next(60) };
                Thing { material, mesh: 1 + next(900) as u32, object: 1 + i as u64, first: i as u64 * 4, n: 1 + next(3), metres: next(90_000) as f32 * 0.01, fade: u8::from(next(9) == 0) }
            })
            .collect()
    }
    /// A frame: who asks when is up to the threads. The stages' lists, and what was held.
    fn frame(t: &Table, things: &[Thing], stages: u64, threads: usize) -> HashMap<u32, Vec<Packet>> {
        let lists = std::sync::Mutex::new(HashMap::<u32, Vec<Packet>>::new());
        std::thread::scope(|s| {
            for k in 0..threads {
                let lists = &lists;
                s.spawn(move || {
                    let mut own = Vec::new();
                    for thing in things.iter().skip(k).step_by(threads) {
                        let c = call(thing);
                        match t.offer(&c, || thing.mesh) {
                            Offer::Held(_) => {}
                            Offer::Engine => own.extend(engine(thing)),
                            Offer::Lead(at, frame) => {
                                own.extend(engine(thing));
                                t.learn(at, frame, &c, &listed(thing.material), stages);
                            }
                        }
                    }
                    let mut lists = lists.lock().unwrap();
                    own.into_iter().for_each(|(stage, p)| lists.entry(stage).or_default().push(p));
                });
            }
        });
        lists.into_inner().unwrap()
    }
    fn sorted(mut p: Vec<Packet>) -> Vec<Packet> {
        p.sort_unstable();
        p
    }

    #[test]
    fn what_is_recorded_is_what_the_engine_would_have_made() {
        let t = table();
        let stages = 1 << 3 | 1 << 6 | 1 << 10;
        let mut left = Vec::new();
        for f in 0..12u64 {
            // half of the things stay, half are others
            let mut all = things(3000, 5);
            all.extend(things(1500, 100 + f).into_iter().map(|t| Thing { object: t.object + 5000, first: t.first + 20_000, ..t }));
            let mut want = HashMap::<u32, Vec<Packet>>::new();
            all.iter().flat_map(engine).for_each(|(stage, p)| want.entry(stage).or_default().push(p));
            let lists = frame(&t, &all, stages, 1 + f as usize % 8);
            let made: usize = lists.values().map(Vec::len).sum();
            left.push(made as f32 / want.values().map(Vec::len).sum::<usize>() as f32);
            for (stage, want) in want {
                // the engine sorts them, and records them in parts
                let mut list = sorted(lists.get(&stage).cloned().unwrap_or_default());
                list.sort_by_key(|p| p[0] >> 32);
                let mut got = Vec::new();
                for part in list.chunks(list.len() / 5 + 1) {
                    let mut to = vec![[1, 1]; 3];
                    if t.put_back(part, &mut to) {
                        got.extend(to);
                    } else {
                        got.extend_from_slice(part);
                    }
                }
                // (a state's packets are still one behind the other)
                assert_eq!(got.windows(2).filter(|w| w[0][0] >> 32 != w[1][0] >> 32).count(), list.windows(2).filter(|w| w[0][0] >> 32 != w[1][0] >> 32).count());
                assert_eq!(sorted(got), sorted(want), "frame {f}, stage {stage}");
            }
            let (led, met) = t.void();
            assert!(led == met && led != 0, "{met} of {led} were met");
        }
        // most packets are not made
        assert!(left.iter().all(|l| *l < 0.6), "{left:?}");
    }
    #[test]
    fn only_what_is_recorded_here_is_held() {
        let t = table();
        let thing = |object: u64, material: u64| Thing { material, mesh: object as u32, object, first: object, n: 1, metres: 3.0, fade: 0 };
        // 4: the G-buffer alone; 2: a stage besides that nobody has seen recorded; 3: no packets
        for (material, stages, held) in [(4, 1 << 6, true), (2, 1 << 3 | 1 << 6, false), (2, 1 << 3 | 1 << 6 | 1 << 10, true), (3, u64::MAX, false)] {
            t.void();
            t.known.iter().for_each(|k| k.store(0, Relaxed));
            for f in 0..3 {
                let lists = frame(&t, &(1..=5).map(|o| thing(o, material)).collect::<Vec<_>>(), stages, 1);
                let n = lists.get(&6).map_or(0, Vec::len);
                assert_eq!(n, if material == 3 { 0 } else if held { 1 } else { 5 }, "material {material} frame {f}");
                t.void();
            }
        }
        // the depth prepass and the G-buffer have no part in it
        let l = [Listed { stage: 10, ..Default::default() }];
        let c = call(&thing(1, 4000));
        let Offer::Lead(at, frame) = t.offer(&c, || 1) else { panic!() };
        t.learn(at, frame, &c, &l, u64::MAX);
        assert!(matches!(t.offer(&c, || 2), Offer::Engine));
        // it is asked about again some time
        (0..AGAIN).for_each(|_| { t.void(); });
        assert!(matches!(t.offer(&c, || 1), Offer::Lead(_, _)));
    }
    #[test]
    fn what_there_is_no_room_for_is_the_engines() {
        let t = table();
        // more things of one material than rows, twice
        let all: Vec<Thing> = (0..ROWS as u64 + 3000).map(|i| Thing { material: 0, mesh: 1 + (i % 30_000) as u32, object: 1 + i, first: i, n: 1, metres: 1.0, fade: 0 }).collect();
        for f in 0..2 {
            let lists = frame(&t, &all, 1 << 6, 3);
            let mut to = Vec::new();
            let got = if t.put_back(&lists[&6], &mut to) { to } else { lists[&6].clone() };
            assert_eq!(sorted(got), sorted(all.iter().flat_map(engine).map(|p| p.1).collect()), "frame {f}");
            t.void();
        }
        // a chunk without a number is nobody's to hold
        let thing = all[0];
        let Offer::Lead(at, lead_frame) = t.offer(&call(&thing), || 1) else { panic!() };
        t.learn(at, lead_frame, &call(&thing), &listed(0), 1 << 6);
        assert!(matches!(t.offer(&call(&all[1]), || 0), Offer::Engine));
        // more materials than classes: the rest goes the engine's way
        t.void();
        let many: Vec<Thing> = (0..6000).map(|i| Thing { material: i * 4, mesh: 1 + i as u32, object: 1 + i, ..thing }).collect();
        let lists = frame(&t, &many, 1 << 6, 4);
        assert_eq!(lists[&6].len(), 6000);
    }

    #[test]
    fn unlearned_leader_does_not_hold_followers_and_zero_chunk_is_ignored() {
        let t = table();
        let a = Thing { material: 0, mesh: 7, object: 1, first: 0, n: 1, metres: 2.0, fade: 0 };
        let b = Thing { material: 0, mesh: 8, object: 2, first: 4, n: 1, metres: 2.0, fade: 0 };
        let ca = call(&a);
        let cb = call(&b);
        // Warm `known` so `kind == 1` in frame 1.
        let Offer::Lead(at, f1) = t.offer(&ca, || a.mesh) else { panic!() };
        t.learn(at, f1, &ca, &listed(0), 1 << 6);
        t.void();
        // Frame 2: zero-chunk leader must bail cleanly without locking the class.
        assert!(matches!(t.offer(&ca, || 0), Offer::Engine));
        // Real leader claims LEARNING state: before `learn` runs, follower MUST NOT be held.
        let Offer::Lead(at2, f2) = t.offer(&ca, || a.mesh) else { panic!() };
        assert!(matches!(t.offer(&cb, || b.mesh), Offer::Engine), "follower before leader learns must not be held");
        // If leader fails `may` (empty packets), follower still goes to Engine.
        t.learn(at2, f2, &ca, &[], 1 << 6);
        assert!(matches!(t.offer(&cb, || b.mesh), Offer::Engine));
    }
    #[test]
    fn a_distance_is_the_engines() {
        // sub_14344B170, written out
        let theirs = |metres: f32| -> u64 {
            let v69 = metres.to_bits();
            let mut v32 = 0u32;
            if metres > 0.0078125 {
                v32 = 0x1FFF;
                let ecx = (v69 >> 23).wrapping_sub(0x78) << 23 | v69 & 0x807F_FFFF;
                if ecx & 0x7F80_0000 < 0x1000_0000 {
                    v32 = ecx >> 15;
                }
            }
            u64::from(v32 & 0x1FFF)
        };
        let some = [0.0, -1.0, 0.0078125, 0.0078126, 0.01, 0.5, 1.0, 3.3, 77.0, 1e3, 65_535.0, 1e6, 1e9, 1e30, f32::INFINITY, f32::NAN];
        assert!(some.iter().all(|m| distance(*m) == theirs(*m)));
        assert!((1..400).all(|i| distance(i as f32) >= distance(i as f32 - 0.5)));
    }
    #[test]
    fn a_call_is_read_from_where_the_engine_has_it() {
        let mut proxy = [0u8; 512];
        let (mut desc, mut context, mut row, mut parameters) = ([0u8; 48], [0u8; 80], [0u8; 48], [0u8; 96]);
        fn put<const N: usize>(b: &mut [u8], at: usize, v: [u8; N]) {
            b[at..at + N].copy_from_slice(&v);
        }
        put(&mut proxy, 152, 0xABC1_2345u32.to_le_bytes());
        put(&mut proxy, 241, [0xC5]);
        put(&mut proxy, 125, [0x1F]);
        put(&mut row, 32, 0x280u16.to_le_bytes());
        put(&mut row, 42, [2]);
        put(&mut parameters, 88, 1u32.to_le_bytes());
        put(&mut desc, 8, (row.as_ptr() as usize).to_le_bytes());
        put(&mut desc, 16, 0x7777usize.to_le_bytes());
        put(&mut desc, 24, (parameters.as_ptr() as usize).to_le_bytes());
        put(&mut desc, 40, [1]);
        put(&mut context, 24, [4]);
        put(&mut context, 40, 12.5f32.to_le_bytes());
        put(&mut context, 64, [1, 0]);
        let ask = |p: &[u8], d: &[u8], c: &[u8], i: [u32; 2]| unsafe { read(p.as_ptr() as usize, d.as_ptr() as usize, c.as_ptr() as usize, 1, 0xFF, i.as_ptr()) };
        let c = ask(&proxy, &desc, &context, [0x1_2345, 3]).unwrap();
        assert_eq!(c.key, [0x7777, parameters.as_ptr() as u64, 0xFF, 0x280 | 2 << 16 | 1 << 24 | 0xC0 << 32 | 1 << 40 | 1 << 56, 3 | 4 << 8]);
        assert_eq!(c.first, [distance(12.5) | 1 << 13 | 0xC0 << 54 | 1 << 59, distance(12.5) | 1 << 13 | 0xC0 << 54 | 1 << 59 | 1 << 56]);
        assert_eq!(c.second, 0x1_2345 | 3 << 18 | 0x1_2345 << 33);
        // the frame's own instances, none, too many of them; something that deforms it; other parameters
        assert!([[u32::MAX, 1], [5, 0], [5, 0x8000]].iter().all(|i| ask(&proxy, &desc, &context, *i).is_none()));
        put(&mut context, 48, 1usize.to_le_bytes());
        assert!(ask(&proxy, &desc, &context, [1, 1]).is_none());
        put(&mut context, 48, 0usize.to_le_bytes());
        put(&mut parameters, 88, 3u32.to_le_bytes());
        let _ = core::hint::black_box(&parameters);
        assert!(ask(&proxy, &desc, &context, [1, 1]).is_none());
    }
}
