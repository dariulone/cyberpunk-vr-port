//! What is known of the draws of the engine's persistent instances from frame to frame, and the parts of the world they are in:
//! the GPU asks about a part first, and about none of the draws in one that neither eye sees (vg_group_args.hlsl `CELLS`).
//!
//! A record is of a draw: the chunk (scene.rs' slot and its generation: the mesh and its level), the instances, where they are
//! (the version of their transforms, which are in table.rs' table), the box they fill, the part. The engine's changes come row
//! by row (`changed`): a record made of another version is made anew when its draw is met, and no other.
//!
//! A part is a cube of 8 m, by the middle of what is in it, and its box all that ever was. Boxes only grow, so they are
//! written while the GPU reads them: whatever mixture of the old and the new it finds holds what was there before, and what is
//! new is asked about by lists that are given to the queue later. When there is no part left all begin anew, in another
//! buffer; what was recorded for the old one (`epoch`) is asked about draw by draw.

use super::super::lod::engine::{self, Placed, PERSISTENT};
use super::gpu;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::collections::HashMap;
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::*;

/// Parts; 0 is none. Of 32 bytes: the least and the greatest corner, 1/131072 m, each with a word that says nothing.
pub const CELLS: usize = 4096;
/// A part's side, and the most a draw in one may measure: 8 m.
const SIDE_BITS: u32 = 20;
/// What boxes are larger by: 2 mm, for numbers of 32 bits on the way.
const MARGIN: f64 = 256.0;
/// Records, at most; then all are made anew.
const RECORDS: usize = 1 << 16;
/// 0: every draw is asked about by itself.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryCellsOn: AtomicU32 = AtomicU32::new(1);
/// Since the start: records made, met again, made anew for a change of the engine's; parts there are now, times they began anew.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryRecords: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// How often the engine has changed a row.
static VERSION: [AtomicU32; PERSISTENT] = [const { AtomicU32::new(0) }; PERSISTENT];

#[derive(Clone, Copy, PartialEq, Debug)]
struct Record {
    generation: u32,
    /// Of all its instances' rows, together: they only grow.
    version: u32,
    bounds: [[i32; 3]; 2],
    cell: u16,
}
struct Cells {
    epoch: u32,
    /// The GPU's boxes.
    data: *mut [i32; 8],
    boxes: Vec<[[i32; 3]; 2]>,
    of_place: HashMap<[i32; 3], u16>,
    /// By the slot and the member's word of instances.
    records: HashMap<(u32, u32), Record>,
    full: bool,
}
// SAFETY: the mapped memory is written by whoever has the lock, for as long as `Buffer` lives, whose end takes this away.
unsafe impl Send for Cells {}
static NOW: Mutex<Option<Cells>> = Mutex::new(None);
fn with<R>(f: impl FnOnce(&mut Option<Cells>) -> R) -> R {
    f(&mut NOW.lock().unwrap_or_else(|e| e.into_inner()))
}
fn count(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryRecords[what].fetch_add(n, Relaxed);
}

/// The engine has other transforms there, from the next frame on.
pub fn changed(row: usize) {
    if let Some(v) = VERSION.get(row) {
        v.fetch_add(1, SeqCst);
    }
}
fn version(first: usize, n: usize) -> u32 {
    VERSION[first..first + n].iter().fold(0, |sum, v| sum.wrapping_add(v.load(SeqCst)))
}
/// The box, in the world, of what a chunk's box is at these instances; None: it is not in numbers, or larger than a part.
fn bounds(placed: &Placed, rows: impl Iterator<Item = [u8; 48]>) -> Option<[[i32; 3]; 2]> {
    let q = placed.quantization.map(|w| f64::from(f32::from_bits(w)));
    let mut all = [[i32::MAX; 3], [i32::MIN; 3]];
    for row in rows {
        // SAFETY: numbers.
        let w: [u32; 12] = unsafe { core::mem::transmute(row) };
        for r in 0..3 {
            let axis = |k: usize| f64::from(f32::from_bits(w[4 * r + k]));
            let middle = (0..3).map(|k| axis(k) * q[4 + k]).sum::<f64>() * 131_072.0 + f64::from(w[4 * r + 3] as i32);
            let half = (0..3).map(|k| (axis(k) * q[k]).abs()).sum::<f64>() * 131_072.0 + MARGIN;
            let (low, high) = ((middle - half).floor(), (middle + half).ceil());
            // (what is no number is not within)
            if !(low > -2e9 && high < 2e9 && high - low <= f64::from(1 << SIDE_BITS)) {
                return None;
            }
            all[0][r] = all[0][r].min(low as i32);
            all[1][r] = all[1][r].max(high as i32);
        }
    }
    (0..3).all(|r| all[0][r] <= all[1][r] && i64::from(all[1][r]) - i64::from(all[0][r]) <= 1i64 << SIDE_BITS).then_some(all)
}
impl Cells {
    fn part(&mut self, b: &[[i32; 3]; 2]) -> u16 {
        let place: [i32; 3] = core::array::from_fn(|r| (b[0][r] + (b[1][r] - b[0][r]) / 2) >> SIDE_BITS);
        let cell = match self.of_place.get(&place) {
            Some(c) => *c,
            None if self.boxes.len() == CELLS => {
                self.full = true;
                return 0;
            }
            None => {
                self.boxes.push([[i32::MAX; 3], [i32::MIN; 3]]);
                self.of_place.insert(place, self.boxes.len() as u16 - 1);
                self.boxes.len() as u16 - 1
            }
        };
        let all = &mut self.boxes[cell as usize];
        for r in 0..3 {
            all[0][r] = all[0][r].min(b[0][r]);
            all[1][r] = all[1][r].max(b[1][r]);
            // SAFETY: the part's own row; words, each of which the GPU reads whole.
            unsafe {
                (&raw mut (*self.data.add(cell as usize))[r]).write_volatile(all[0][r]);
                (&raw mut (*self.data.add(cell as usize))[4 + r]).write_volatile(all[1][r]);
            }
        }
        cell
    }
}
/// The parts the draws of a span are in (`Asks`).
pub struct Asking<'a>(&'a mut Cells);
/// `f` asks about draws, one after another; the epoch it asked in. None: there is no table of parts.
pub fn asking<R>(f: impl FnOnce(&mut Asking) -> R) -> Option<(u32, R)> {
    if CyberpunkVR_VirtualGeometryCellsOn.load(Relaxed) == 0 {
        return None;
    }
    with(|c| c.as_mut().map(|c| (c.epoch, f(&mut Asking(c)))))
}
impl Asking<'_> {
    /// The part of a draw whose rows are all as the engine has them (table.rs `asked`); 0: it is in none.
    pub fn of(&mut self, slot: u32, generation: u32, first: usize, n: usize, placed: impl FnOnce() -> Option<Placed>) -> u16 {
        self.of_inner(slot, generation, first, n, false, placed)
    }
    /// Like `of`, additionally requiring every row in `first..first + n` to stay non-stale (`table::asked`) while its
    /// version and transforms are snapshotted under `persistent_still`.
    pub fn of_asked(&mut self, slot: u32, generation: u32, first: usize, n: usize, placed: impl FnOnce() -> Option<Placed>) -> u16 {
        self.of_inner(slot, generation, first, n, true, placed)
    }
    fn of_inner(&mut self, slot: u32, generation: u32, first: usize, n: usize, require_asked: bool, placed: impl FnOnce() -> Option<Placed>) -> u16 {
        if require_asked && !super::table::asked(first, n as u32) {
            return 0;
        }
        let (key, current_version) = ((slot, first as u32 | (n as u32) << 17), version(first, n));
        let known = self.0.records.get(&key);
        if let Some(r) = known.filter(|r| r.generation == generation && r.version == current_version) {
            if require_asked && !super::table::asked(first, n as u32) {
                return 0;
            }
            count(1, 1);
            return r.cell;
        }
        count(if known.is_some() { 2 } else { 0 }, 1);
        let Some(placed) = placed() else { return 0 };
        let Some((version, b)) = engine::persistent_still(|| {
            if require_asked && !super::table::asked(first, n as u32) {
                return None;
            }
            let v = version(first, n);
            let b = bounds(&placed, (first..first + n).map(engine::persistent_row));
            Some((v, b))
        }) else {
            return 0;
        };
        let cell = b.map_or(0, |b| self.0.part(&b));
        if self.0.records.len() >= RECORDS {
            self.0.records.clear();
        }
        self.0.records.insert(key, Record { generation, version, bounds: b.unwrap_or_default(), cell });
        cell
    }
}
/// The epoch, and how many parts there are, with the first that is none.
pub fn now() -> Option<(u32, u32)> {
    with(|c| c.as_ref().map(|c| (c.epoch, c.boxes.len() as u32)))
}

/// The GPU's side of it.
pub struct Buffer {
    pub boxes: ID3D12Resource,
    old: gpu::Retired<ID3D12Resource>,
}
impl Buffer {
    unsafe fn new(device: &ID3D12Device, epoch: u32) -> Option<ID3D12Resource> {
        let boxes = gpu::buffer_for(super::super::memory::Kind::Tables, device, D3D12_HEAP_TYPE_UPLOAD, CELLS * 32, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG parts of the world"))?;
        let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
        boxes.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
        let cells = Cells { epoch, data: data.cast(), boxes: vec![[[0; 3]; 2]], of_place: HashMap::new(), records: HashMap::new(), full: false };
        with(|c| *c = Some(cells));
        Some(boxes)
    }
    pub unsafe fn create(device: &ID3D12Device) -> Option<Self> {
        let epoch = CyberpunkVR_VirtualGeometryRecords[4].fetch_add(1, SeqCst) as u32 + 1;
        Some(Buffer { boxes: Self::new(device, epoch)?, old: Default::default() })
    }
    /// Once a present: `mark` and `done` as `Table::follow` has them.
    pub unsafe fn follow(&mut self, device: &ID3D12Device, mark: impl FnMut() -> Option<u64>, done: u64) {
        // (lists that name the old one are given to the queue before its next word is asked for: they are made at submission)
        self.old.look(|_| false, mark, done);
        if with(|c| c.as_ref().is_some_and(|c| c.full)) {
            let epoch = CyberpunkVR_VirtualGeometryRecords[4].fetch_add(1, SeqCst) as u32 + 1;
            if let Some(new) = Self::new(device, epoch) {
                self.old.put(core::mem::replace(&mut self.boxes, new));
            }
        }
        CyberpunkVR_VirtualGeometryRecords[3].store(now().map_or(0, |n| u64::from(n.1) - 1), Relaxed);
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        with(|c| *c = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(scale: [f32; 3], offset: [f32; 3]) -> Placed {
        Placed { quantization: [scale[0], scale[1], scale[2], 1.0, offset[0], offset[1], offset[2], 0.0].map(f32::to_bits), count: 3, ..Default::default() }
    }
    fn at(x: f64, y: f64, z: f64) -> [u32; 12] {
        let m = |v: f64| (v * 131_072.0) as i32 as u32;
        let one = 1f32.to_bits();
        [one, 0, 0, m(x), 0, one, 0, m(y), 0, 0, one, m(z)]
    }

    #[test]
    fn a_part_holds_all_that_was_ever_in_it_and_a_record_is_made_anew_for_a_change_alone() {
        let _one = super::super::tests::alone();
        // SAFETY: a device of its own, and mapped memory.
        unsafe {
            let rig = gpu::tests::Rig::new();
            engine::persistent_settle(false);
            let mut table = super::super::table::Table::create(&rig.gpu.device).unwrap();
            const ROW: usize = 70_000;
            super::super::table::tests::put(ROW, &[at(1.0, 2.0, 3.0), at(2.0, 2.0, 3.0), at(100.0, 2.0, 3.0), at(f64::NAN, 0.0, 0.0)]);
            let p = placed([-0.5, 0.25, 1.0], [0.0, 0.0, 0.5]);
            let of = |row: usize, n: usize| asking(|a| a.of(9, 1, row, n, || Some(p))).unwrap().1;
            let boxes = |c: u16| with(|x| x.as_ref().unwrap().data.add(c as usize).read_volatile());
            let counts = || core::array::from_fn::<u64, 3, _>(|i| CyberpunkVR_VirtualGeometryRecords[i].load(Relaxed));
            let before = counts();
            let (a, b, c) = (of(ROW, 1), of(ROW + 1, 1), of(ROW + 2, 1));
            assert!(a != 0 && a == b && c != 0 && c != a);
            let m = |v: f64| (v * 131_072.0) as i32;
            let holds = |c: u16, low: [f64; 3], high: [f64; 3]| (0..3).all(|r| boxes(c)[r] <= m(low[r]) && boxes(c)[4 + r] >= m(high[r]) && boxes(c)[r] > m(low[r] - 0.01) && boxes(c)[4 + r] < m(high[r] + 0.01));
            assert!(holds(a, [0.5, 1.75, 2.5], [2.5, 2.25, 4.5]), "{:?}", boxes(a));
            // met again, none is made; two that are far apart are in no part, nor what is no number
            assert_eq!((of(ROW, 1), of(ROW + 1, 1)), (a, a));
            assert_eq!((of(ROW + 1, 2), of(ROW, 2)), (0, a));
            assert_eq!(counts().map(|n| n), [before[0] + 5, before[1] + 2, before[2]]);
            // one goes elsewhere: its record alone is made anew, and its old part keeps its box
            super::super::table::tests::put(ROW, &[at(50.0, 2.0, 3.0)]);
            let now = of(ROW, 1);
            assert!(now != a && now != 0 && of(ROW + 1, 1) == a);
            assert_eq!(counts()[2], before[2] + 1);
            assert!(holds(a, [0.5, 1.75, 2.5], [2.5, 2.25, 4.5]) && holds(now, [49.5, 1.75, 2.5], [50.5, 2.25, 4.5]));
            // another chunk in the slot, or a larger one than a part
            assert_eq!(asking(|a| a.of(9, 2, ROW, 1, || Some(placed([5.0; 3], [0.0; 3])))).unwrap().1, 0);
            // when there is no part left all begin anew, and what was asked before is of another epoch
            let epoch = super::now().unwrap().0;
            for i in 0..CELLS + 5 {
                super::super::table::tests::put(ROW, &[at((i % 100) as f64 * 9.0, (i / 100) as f64 * 9.0, 500.0)]);
                of(ROW, 1);
            }
            assert_eq!(super::now().unwrap(), (epoch, CELLS as u32));
            table.follow(|| Some(1), 0);
            assert_eq!(super::now().unwrap(), (epoch + 1, 1));
            drop(table);
            assert!(super::now().is_none() && asking(|_| ()).is_none());
        }
    }

    #[test]
    fn bounds_handles_wide_i32_spans_without_overflow() {
        let p = placed([0.5; 3], [0.0; 3]);
        // Two instances ~20,000 m apart: `all[1] - all[0]` exceeds i32::MAX in 1/131072 m fixed-point units.
        let rows: [[u8; 48]; 2] = unsafe {
            [
                core::mem::transmute(at(-10_000.0, 0.0, 0.0)),
                core::mem::transmute(at(10_000.0, 0.0, 0.0)),
            ]
        };
        assert!(bounds(&p, rows.into_iter()).is_none(), "span wider than 8 m must return None without i32 overflow");
    }
}
