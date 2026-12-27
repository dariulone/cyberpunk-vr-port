//! The engine's persistent instances as the GPU asks about them (vg_group_args.hlsl): a row of 48 bytes each, at the engine's
//! own number, in memory both sides reach. The engine's buffer is not read for that: its state is the engine's.
//!
//! A row is what stands still between two changes. When the engine has changed one, that frame and those after it do not ask
//! about it (`asked`), and draw it; when the queue is through with all frames before, which may still read the old one, the
//! new one is written over it, and it is asked about again. So a scene that stands costs nothing, a thing that moves is
//! drawn, and nobody reads a row that is being written.
//!
//! What else a record needs is where it was: the chunk's place, its box and constants are in the scene's table (scene.rs), under
//! a slot with its generation; the level is the packet's.

use super::super::lod::engine::{self, PERSISTENT};
use super::gpu;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::*;

/// Since the start: rows the engine changed, rows written, bytes of those; now: rows that are not asked about.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryInstances: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// A bit a row: it is another one than the engine's.
static STALE: [AtomicU64; PERSISTENT / 64] = [const { AtomicU64::new(0) }; PERSISTENT / 64];
/// There is a table; until then nobody writes anything down.
static LIVE: AtomicBool = AtomicBool::new(false);
/// Rows that became stale since `follow` asked.
static CHANGED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The engine changed these rows, between two frames (engine.rs `persistent_write`).
pub fn changed(rows: core::ops::Range<usize>) {
    if !LIVE.load(Acquire) {
        return;
    }
    let mut to = CHANGED.lock().unwrap_or_else(|e| e.into_inner());
    for row in rows.start..rows.end.min(PERSISTENT) {
        CyberpunkVR_VirtualGeometryInstances[0].fetch_add(1, Relaxed);
        super::cells::changed(row);
        if STALE[row / 64].fetch_or(1 << (row % 64), SeqCst) >> (row % 64) & 1 == 0 {
            to.push(row as u32);
        }
    }
}
/// The GPU may ask about `n` rows from this one on, in the frame that is being recorded.
pub fn asked(row: usize, n: u32) -> bool {
    LIVE.load(Acquire) && row + n as usize <= PERSISTENT && (row..row + n as usize).all(|r| STALE[r / 64].load(SeqCst) >> (r % 64) & 1 == 0)
}

pub struct Table {
    pub rows: ID3D12Resource,
    pub cells: super::cells::Buffer,
    device: ID3D12Device,
    data: *mut [u8; 48],
    /// Rows that are to be written, and since when: presents that are to pass until every list of a frame before is with the
    /// queue, then the value its fence reaches when it is through with them.
    waiting: Vec<(Wait, Vec<u32>)>,
}
enum Wait {
    Presents(u32),
    Fence(u64),
}
/// Frames that may be recorded, or on their way to the queue, when a row changes.
const PRESENTS: u32 = 3;
impl Table {
    /// All of it as it is now.
    pub unsafe fn create(device: &ID3D12Device) -> Option<Self> {
        let rows = gpu::buffer_for(super::super::memory::Kind::Tables, device, D3D12_HEAP_TYPE_UPLOAD, PERSISTENT * 48, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG instances"))?;
        let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
        rows.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
        let table = Table { rows, cells: super::cells::Buffer::create(device)?, device: device.clone(), data: data.cast(), waiting: Vec::new() };
        engine::persistent_still(|| {
            CHANGED.lock().unwrap_or_else(|e| e.into_inner()).clear();
            (0..PERSISTENT).for_each(|r| table.write(r));
            STALE.iter().for_each(|s| s.store(0, SeqCst));
            LIVE.store(true, SeqCst);
        });
        Some(table)
    }
    unsafe fn write(&self, row: usize) {
        self.data.add(row).write(engine::persistent_row(row));
    }
    /// Once a present. `mark`: a value the queue's fence reaches when it is through with everything it was given; `done`: the
    /// one it has reached.
    pub unsafe fn follow(&mut self, mut mark: impl FnMut() -> Option<u64>, done: u64) {
        self.cells.follow(&self.device, &mut mark, done);
        let new = core::mem::take(&mut *CHANGED.lock().unwrap_or_else(|e| e.into_inner()));
        if !new.is_empty() {
            self.waiting.push((Wait::Presents(PRESENTS), new));
        }
        let mut marked = None;
        for (wait, _) in &mut self.waiting {
            match wait {
                Wait::Presents(0) => {
                    marked = marked.or_else(&mut mark);
                    if let Some(at) = marked {
                        *wait = Wait::Fence(at);
                    }
                }
                Wait::Presents(n) => *n -= 1,
                Wait::Fence(_) => {}
            }
        }
        // (a lost device says u64::MAX, and reads nothing)
        let ready = self.waiting.iter().take_while(|w| matches!(w.0, Wait::Fence(at) if at <= done)).count();
        if ready != 0 {
            let rows: Vec<u32> = self.waiting.drain(..ready).flat_map(|w| w.1).collect();
            // (a row that has changed once more since then gets what it is now: nobody has asked about it in between)
            // (and they are the engine's again before it may change one: a change that finds a row stale is not written down)
            engine::persistent_still(|| {
                rows.iter().for_each(|r| self.write(*r as usize));
                core::sync::atomic::fence(SeqCst);
                #[cfg(test)]
                tests::between();
                rows.iter().for_each(|r| {
                    STALE[*r as usize / 64].fetch_and(!(1 << (r % 64)), SeqCst);
                });
            });
            CyberpunkVR_VirtualGeometryInstances[1].fetch_add(rows.len() as u64, Relaxed);
            CyberpunkVR_VirtualGeometryInstances[2].fetch_add(rows.len() as u64 * 48, Relaxed);
        }
        CyberpunkVR_VirtualGeometryInstances[3].store(self.waiting.iter().map(|w| w.1.len() as u64).sum(), Relaxed);
    }
}
impl Drop for Table {
    fn drop(&mut self) {
        LIVE.store(false, SeqCst);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A row as it is on the GPU's side.
    pub unsafe fn row(t: &Table, row: usize) -> [u8; 48] {
        t.data.add(row).read()
    }
    /// The engine has these transforms from a row on, between two frames.
    pub fn put(first: usize, rows: &[[u32; 12]]) {
        // SAFETY: an array of words.
        unsafe { engine::persistent_uploaded(rows.as_ptr().cast(), rows.len() as u32 * 12, first as u32) };
    }

    /// What the engine does after rows were written and before they may be asked about.
    static BETWEEN: Mutex<Option<fn()>> = Mutex::new(None);
    pub fn between() {
        let what = BETWEEN.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(what) = what {
            what();
        }
    }
    #[test]
    fn a_change_while_rows_are_written_is_not_lost() {
        let _one = super::super::tests::alone();
        static MADE: AtomicBool = AtomicBool::new(false);
        const AT: usize = 80_000;
        // SAFETY: a device of its own, and mapped memory.
        unsafe {
            let rig = gpu::tests::Rig::new();
            engine::persistent_settle(false);
            let mut t = Table::create(&rig.gpu.device).unwrap();
            put(AT, &[[1; 12]]);
            (0..PRESENTS + 1).for_each(|_| t.follow(|| Some(1), 0));
            assert!(!asked(AT, 1));
            // another thread's change comes just then: it is made before the row may be asked about, or it waits
            *BETWEEN.lock().unwrap() = Some(|| {
                std::thread::spawn(|| {
                    put(AT, &[[2; 12]]);
                    MADE.store(true, SeqCst);
                });
                let until = std::time::Instant::now() + std::time::Duration::from_millis(200);
                while !MADE.load(SeqCst) && std::time::Instant::now() < until {
                    std::thread::yield_now();
                }
            });
            t.follow(|| None, 1);
            assert!(BETWEEN.lock().unwrap().is_none(), "the rows were written");
            while !MADE.load(SeqCst) {
                std::thread::yield_now();
            }
            assert!(engine::persistent_row(AT) == core::mem::transmute::<[u32; 12], [u8; 48]>([2; 12]));
            assert!(!asked(AT, 1), "a row is asked about that is not the engine's");
            (0..PRESENTS + 2).for_each(|_| t.follow(|| Some(2), 2));
            assert!(asked(AT, 1) && row(&t, AT) == engine::persistent_row(AT));
        }
    }

    #[test]
    fn a_row_is_written_over_only_when_nobody_reads_the_old_one() {
        let _one = super::super::tests::alone();
        // SAFETY: a device of its own, and mapped memory.
        unsafe {
            let rig = gpu::tests::Rig::new();
            engine::persistent_settle(false);
            let of = |n: u32| -> [u32; 12] { core::array::from_fn(|i| n + i as u32) };
            let bytes = |n: u32| -> [u8; 48] { core::mem::transmute(of(n)) };
            const AT: usize = 90_000;
            put(AT, &[of(100), of(200)]);
            let mut t = Table::create(&rig.gpu.device).unwrap();
            assert!(asked(AT, 2) && row(&t, AT) == bytes(100) && row(&t, AT + 1) == bytes(200));
            // the second one changes: from now on nobody asks about it, and frames on their way still read the old one
            put(AT + 1, &[of(300)]);
            assert!(asked(AT, 1) && !asked(AT + 1, 1) && !asked(AT, 2));
            let (mut marks, mut done) = (0u64, 0u64);
            for _ in 0..PRESENTS + 5 {
                t.follow(|| { marks += 1; Some(marks) }, done);
                assert!(row(&t, AT + 1) == bytes(200) && !asked(AT + 1, 1), "the queue is not through with what may read it");
            }
            assert_eq!(marks, 1, "it is asked to say so once");
            // it changes again while it waits: what is written is what it is then
            put(AT + 1, &[of(400)]);
            done = 1;
            t.follow(|| None, done);
            assert!(row(&t, AT + 1) == bytes(400) && asked(AT, 2));
            assert_eq!(row(&t, AT), bytes(100));
            // a queue that takes no mark is asked again, and nothing is written meanwhile
            put(AT, &[of(500)]);
            for _ in 0..PRESENTS + 3 {
                t.follow(|| None, u64::MAX - 1);
            }
            assert!(row(&t, AT) == bytes(100) && !asked(AT, 1));
            t.follow(|| Some(2), 1);
            t.follow(|| None, 2);
            assert!(row(&t, AT) == bytes(500) && asked(AT, 2));
            drop(t);
            assert!(!asked(AT, 1), "without a table nothing is asked");
        }
    }
}
