//! What may be done with a chunk in ALL its passes, known before the first of them is recorded.
//!
//! A chunk is drawn by several passes, each with a pipeline of its own; one of them with fewer triangles and another
//! with the engine's do not fit together. The engine looks a pipeline up by its material template and vertex factory, and
//! its shader cache holds every technique a template has for a factory: contracts.bin (tools/virtual_geometry/
//! contracts.py) says what the least of all their vertex shaders allows. That is so before anything is drawn; nothing
//! here is learned from what was drawn before.
//!
//! A render packet names its pipeline by a number. The number is given in sub_14351FC60, from which the packet comes:
//! its verdict is there before the packet is. (Numbers are given anew every frame; the engine's own table of what they
//! stand for is written with ours, so one is right as long as the other.) A number that was never seen there, a template or factory the table does
//! not know, or a shader that is not the one the table was made from: the engine's own draws.

use super::motion::Motion;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// Pipeline numbers of a packet: 11 bits.
pub const PIPELINES: usize = 2048;
#[inline]
pub fn pipeline(packet: u64) -> usize {
    (packet >> 45) as usize & (PIPELINES - 1)
}

/// What every pass allows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd)]
#[repr(u8)]
pub enum Verdict {
    /// A pass moves the vertices by what was not measured, or is not known: the engine's own draws.
    Stock = 0,
    /// No levels, but what lies outside both eyes' view may be left out.
    Hide = 1,
    /// Any of the chunk's levels.
    Levels = 2,
}
impl Verdict {
    /// What one pipeline's vertex shader allows by itself.
    pub fn of(m: Motion) -> Self {
        if m.measured() {
            Verdict::Levels
        } else if m.bounded() {
            Verdict::Hide
        } else {
            Verdict::Stock
        }
    }
    fn number(n: u64) -> Self {
        match n & 3 {
            2 => Verdict::Levels,
            1 => Verdict::Hide,
            _ => Verdict::Stock,
        }
    }
}

/// tools/virtual_geometry/contracts.py: 6 bytes for every template and factory, sorted.
static CONTRACTS: &[u8] = include_bytes!("contracts.bin");
const RECORD: usize = 6;
/// Of a material template and a vertex factory (+64: dismembered); None: the game's shaders have no such pair.
pub fn known(template: u32, factory: u8) -> Option<Verdict> {
    let record = |i: usize| &CONTRACTS[i * RECORD..(i + 1) * RECORD];
    let key = |i: usize| (u32::from_le_bytes(record(i)[..4].try_into().unwrap_or_default()), record(i)[4]);
    let (mut low, mut high) = (0, CONTRACTS.len() / RECORD);
    while low < high {
        let middle = (low + high) / 2;
        if key(middle) < (template, factory) { low = middle + 1 } else { high = middle }
    }
    (low < CONTRACTS.len() / RECORD && key(low) == (template, factory)).then(|| Verdict::number(u64::from(record(low)[5])))
}

/// By number: the template (32 bits), the factory (8), the verdict (2), the engine's pipeline (22).
static NUMBERS: [AtomicU64; PIPELINES] = [const { AtomicU64::new(0) }; PIPELINES];
const PIPELINE_BITS: u32 = 22;
fn pack(template: u32, factory: u8, pipeline: u32) -> u64 {
    u64::from(template) << 32 | u64::from(factory) << 24 | u64::from(pipeline) & ((1 << PIPELINE_BITS) - 1)
}
const VERDICT_MASK: u64 = 3 << PIPELINE_BITS;
/// The verdict for a packet and every other packet of its chunk and material.
#[inline]
pub fn verdict(packet: u64) -> Verdict {
    Verdict::number(NUMBERS[pipeline(packet)].load(Acquire) >> PIPELINE_BITS)
}
/// What a number stands for, for the check's lines: the template, the factory, the engine's pipeline.
pub fn stands_for(packet: u64) -> (u32, u8, u32) {
    let n = NUMBERS[pipeline(packet)].load(Relaxed);
    ((n >> 32) as u32, (n >> 24) as u8, n as u32 & ((1 << PIPELINE_BITS) - 1))
}

/// Numbers given, those of a template or factory the table does not know, those whose shader allows less than the table
/// says.
pub static GIVEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Presents / frame epochs so far, in every mode; 0: none yet, and nothing is taken for seen.
static PRESENTS: AtomicU32 = AtomicU32::new(0);
/// Per-pipeline bit set when `give()` last observed `shader() == None` (not yet compiled).
static UNRESOLVED: [AtomicU32; PIPELINES / 32] = [const { AtomicU32::new(0) }; PIPELINES / 32];
pub fn invalidate() {
    if PRESENTS.fetch_add(1, Relaxed) == u32::MAX {
        PRESENTS.store(1, Relaxed);
    }
}
pub fn present() {
    invalidate();
}
/// Packets made for another element manager than the one the frame is drawn with.
pub static OTHERS: AtomicU64 = AtomicU64::new(0);

/// A number was given to the pipeline of a template and factory; `shader`: what its vertex shader does, when it can be
/// told now.
fn give(number: usize, template: u32, factory: u8, pipeline: u32, shader: impl FnOnce() -> Option<Motion>) -> bool {
    let slot = &NUMBERS[number];
    let new = pack(template, factory, pipeline);
    let old = slot.load(Relaxed);
    let bit = 1u32 << (number & 31);
    let unresolved = UNRESOLVED[number >> 5].load(Relaxed) & bit != 0;
    if old & !VERDICT_MASK == new && !unresolved {
        return false;
    }
    let table = known(template, factory);
    let mut verdict = table.unwrap_or(Verdict::Stock);
    let own = shader().map(Verdict::of);
    if own.is_some() {
        UNRESOLVED[number >> 5].fetch_and(!bit, Relaxed);
    } else {
        UNRESOLVED[number >> 5].fetch_or(bit, Relaxed);
    }
    GIVEN[0].fetch_add(1, Relaxed);
    if table.is_none() {
        GIVEN[1].fetch_add(1, Relaxed);
    }
    let less = own.filter(|&o| o < verdict);
    if let Some(own) = less {
        GIVEN[2].fetch_add(1, Relaxed);
        verdict = own;
    }
    slot.store(new | (verdict as u64) << PIPELINE_BITS, Release);
    if old & !VERDICT_MASK != 0 && old & !VERDICT_MASK != new {
        invalidate();
    }
    less.is_some()
}

/// Lists of packets this thread has looked at in the Present they are of: a material's packets are the same numbers for
/// every chunk it is on, and a few hundred lists come thousands of times a frame. A number that is another pipeline's comes
/// in a list of that one's, which is another list; the engine's own handle behind a number is asked for anew in every frame.
struct Seen(core::cell::UnsafeCell<[(u64, u32); 256]>);
thread_local! {
    static SEEN: Seen = const { Seen(core::cell::UnsafeCell::new([(0, 0); 256])) };
}
/// Lists that came, those that were looked at.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLists: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Whether the list is new to this thread in this frame (1 and up); from now on it is not.
fn new_here(template: usize, factory: u8, numbers: impl Iterator<Item = u64>, now: u32) -> bool {
    let mut h = (template as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(factory);
    for n in numbers {
        h = (h.rotate_left(11) ^ n).wrapping_mul(0xA076_1D64_78BD_642F);
    }
    h ^= h >> 32;
    SEEN.with(|s| {
        // SAFETY: this thread's own, for these lines.
        let row = unsafe { &mut (*s.0.get())[h as usize & 255] };
        core::mem::replace(row, (h, now)) != (h, now)
    })
}

type RegisterChunk = unsafe extern "C" fn(usize, usize, u64, *const u8, usize, usize) -> i64;
pub const REGISTER_CHUNK_RVA: usize = 0x351_FC60;
pub static REGISTER_CHUNK_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The template's key in a material template's object: the high half of the key its techniques are looked up by
/// (sub_143520550).
pub const TEMPLATE_KEY: usize = 296;
/// sub_14351FC60: the packets of a chunk with its material, for the passes of a view. `list`: 24 bytes a packet, their
/// count at +192. `factory`: the vertex factory and its flags (4: dismembered). Followed in every mode: packets are kept.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn register_chunk(template: usize, manager: usize, passes: u64, factory: *const u8, parameters: usize, list: usize) -> i64 {
    let original: RegisterChunk = core::mem::transmute(REGISTER_CHUNK_ORIGINAL.load(Relaxed));
    let result = original(template, manager, passes, factory, parameters, list);
    super::super::groups::early::caught(list);
    // (the list has room for eight before its count)
    let count = core::ptr::read_unaligned((list + 192) as *const u32).min(8) as usize;
    if count == 0 || template == 0 || factory.is_null() {
        return result;
    }
    if manager != super::engine::element_manager() {
        OTHERS.fetch_add(1, Relaxed);
        return result; // numbers of its own, which the main view's packets are not
    }
    let factory = *factory | (*factory.add(1) & 4) << 4;
    let now = PRESENTS.load(Relaxed);
    let timed = super::super::groups::timing();
    if timed {
        CyberpunkVR_VirtualGeometryLists[0].fetch_add(1, Relaxed);
    }
    // (of a list the template and the numbers say all: its key, its factory, its shaders)
    if now != 0 && !new_here(template, factory, (0..count).map(|i| pipeline(core::ptr::read_unaligned((list + 24 * i) as *const u64)) as u64), now) {
        return result;
    }
    if timed {
        CyberpunkVR_VirtualGeometryLists[1].fetch_add(1, Relaxed);
    }
    let key = core::ptr::read_unaligned((template + TEMPLATE_KEY) as *const u32);
    for i in 0..count {
        let n = pipeline(core::ptr::read_unaligned((list + 24 * i) as *const u64));
        if n == 0 {
            continue;
        }
        let handle = super::engine::pipeline_handle(manager, n);
        if give(n, key, factory, handle, || super::engine::pipeline_motion(handle)) {
            static LINES: AtomicU64 = AtomicU64::new(0);
            if LINES.fetch_add(1, Relaxed) < 100 {
                cvr_host::log!("[virtual-geometry] pipeline {n} ({handle}) of template {key:08X} factory {factory}: its shader ({:?}) allows less than the table\n", super::engine::pipeline_motion(handle));
            }
        }
    }
    result
}

#[cfg(test)]
pub(super) fn for_test(number: usize, template: u32, factory: u8, shader: Option<Motion>) {
    NUMBERS[number].store(0, Relaxed);
    give(number, template, factory, number as u32, || shader);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_answers() {
        assert_eq!(CONTRACTS.len() % RECORD, 0);
        let keys: Vec<_> = CONTRACTS.chunks(RECORD).map(|r| (u32::from_le_bytes(r[..4].try_into().unwrap()), r[4], r[5])).collect();
        assert!(keys.len() > 2000 && keys.windows(2).all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)));
        for &(t, f, v) in &keys {
            assert_eq!(known(t, f).map(|v| v as u8), Some(v));
        }
        const METAL_BASE: u32 = 0xEC51_FC55;
        assert_eq!(known(METAL_BASE, 2), Some(Verdict::Levels), "a wall");
        assert_eq!(known(METAL_BASE, 3), Some(Verdict::Levels), "a body");
        assert_eq!(known(METAL_BASE, 3 | 64), Some(Verdict::Stock), "one with wounds");
        assert_eq!(known(METAL_BASE, 5), Some(Verdict::Hide), "what it wears");
        assert_eq!(known(METAL_BASE, 22), Some(Verdict::Stock), "a car: dented in the G-buffer, not in the highlights");
        assert_eq!(known(0x5A20_7DF5, 3), Some(Verdict::Stock), "hair");
        assert_eq!([known(0, 2), known(u32::MAX, 255), known(METAL_BASE, 200)], [None; 3]);
    }

    #[test]
    fn a_number_has_its_verdict_before_its_packet_and_loses_it_with_it() {
        const METAL_BASE: u32 = 0xEC51_FC55;
        let packet = |n: u64| n << 45 | 0x1234_5678 | 7 << 56;
        assert_eq!(verdict(packet(2001)), Verdict::Stock, "never given");
        for_test(2001, METAL_BASE, 2, Some(Motion::Plain));
        for_test(2002, METAL_BASE, 2, None);
        for_test(2003, METAL_BASE, 5, Some(Motion::Garment));
        for_test(2004, 0x1234_5678, 2, Some(Motion::Plain));
        for_test(2005, METAL_BASE, 2, Some(Motion::Unknown));
        assert_eq!([2001, 2002, 2003, 2004, 2005].map(|n| verdict(packet(n))), [Verdict::Levels, Verdict::Levels, Verdict::Hide, Verdict::Stock, Verdict::Stock]);
        assert_eq!(stands_for(packet(2003)), (METAL_BASE, 5, 2003));
        // the same number for another material
        give(2001, 0x5A20_7DF5, 3, 77, || Some(Motion::Plain));
        assert_eq!(verdict(packet(2001)), Verdict::Stock);
    }

    #[test]
    fn a_list_is_looked_at_once_a_frame() {
        let new = |template, factory, numbers: &[u64], now| new_here(template, factory, numbers.iter().copied(), now);
        assert_eq!([new(0x1000, 2, &[5, 6], 9), new(0x1000, 2, &[5, 6], 9), new(0x1000, 2, &[5, 6], 10)], [true, false, true]);
        // another template, factory, number, order, length: each is another list
        for (template, factory, numbers) in [(0x1008, 2, &[5u64, 6][..]), (0x1000, 3, &[5, 6]), (0x1000, 2, &[5, 7]), (0x1000, 2, &[6, 5]), (0x1000, 2, &[5]), (0x1000, 2, &[5, 6, 0])] {
            assert!(new(template, factory, numbers, 10), "{template:X} {factory} {numbers:?}");
        }
        // what another thread looked at is new to this one
        assert!(std::thread::spawn(move || new_here(0x1000, 2, [5, 6].into_iter(), 10)).join().unwrap());
    }

    #[test]
    fn passes_of_one_chunk_agree_whatever_order_they_come_in() {
        // a car's paint: its first pass has a shader that dents nothing, the others have not come yet
        for (n, shader) in [(2010, Motion::Plain), (2011, Motion::Dents), (2012, Motion::Plain)] {
            for_test(n, 0xEC51_FC55, 23, Some(shader));
            assert!((2010..=n).all(|n| verdict((n as u64) << 45) == Verdict::Stock), "after {n}");
        }
    }
}
