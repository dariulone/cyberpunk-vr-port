//! What the GPU has of the scene's table, held against what this side wrote down that it has (scene.rs `contents`): every
//! slot, byte for byte. A row that was lost on its way shows by itself in the draws that name it -- its generation is
//! another one, and they draw nothing -- but not which one it was, nor whether there are more. So then no more groups are made
//! until an audit that began after that found every slot as it has to be; those it finds otherwise are written again.

use super::gpu::{buffer, Execute, Gpu};
use super::scene::{self, CHUNK_BYTES, CONSTANT_BYTES, SLOTS};
use crate::virtual_geometry::lod::engine::Placed;
use core::ffi::c_void;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

const CONSTANTS_AT: usize = SLOTS * CHUNK_BYTES;
pub struct Audit {
    /// Recorded once: both tables copied back whole.
    list: ID3D12GraphicsCommandList,
    _allocator: ID3D12CommandAllocator,
    _back: ID3D12Resource,
    data: *const u8,
    /// The fence's value behind the copy that is on its way, and what it has to be.
    on_its_way: Option<(u64, Vec<(u32, Placed)>)>,
}
// SAFETY: free-threaded objects; the mapped memory is read once the fence says so.
unsafe impl Send for Audit {}
#[derive(Debug, Default)]
pub struct Found {
    pub compared: usize,
    /// Slot, generation and content of those the GPU has something else of.
    pub differ: Vec<(u32, u32, Placed)>,
}

impl Audit {
    unsafe fn new(device: &ID3D12Device, chunks: &ID3D12Resource, constants: &ID3D12Resource) -> Option<Self> {
        let bytes = CONSTANTS_AT + SLOTS * CONSTANT_BYTES;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG scene back"))?;
        let mut data: *mut c_void = core::ptr::null_mut();
        back.Map(0, None, Some(&mut data)).ok()?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        // (buffers are in the common state between two submissions, and copied from without a word)
        list.CopyBufferRegion(&back, 0, chunks, 0, CONSTANTS_AT as u64);
        list.CopyBufferRegion(&back, CONSTANTS_AT as u64, constants, 0, (SLOTS * CONSTANT_BYTES) as u64);
        list.Close().ok()?;
        Some(Self { list, _allocator: allocator, _back: back, data: data.cast(), on_its_way: None })
    }
}

impl Gpu {
    /// An audit begins, unless one is on its way. (What waits to be written is given to the queue before it.)
    pub unsafe fn ask(&mut self) -> bool {
        let Some((queue, execute)) = self.queue() else { return false };
        if self.preparing() {
            return false;
        }
        let _own = cvr_host::probe::Internal::new();
        if self.audit.is_none() {
            self.audit = Audit::new(&self.device, &self.chunks, &self.constants);
        }
        if self.audit.as_ref().is_none_or(|a| a.on_its_way.is_some()) {
            return false;
        }
        let want = scene::contents(<[_]>::to_vec);
        self.submit(queue, execute, &[], None, false);
        let list = self.audit.as_ref().map(|a| a.list.as_raw());
        let Some(list) = list else { return false };
        execute(queue, 1, &list);
        let Some(at) = self.mark() else { return false };
        if let Some(a) = self.audit.as_mut() {
            a.on_its_way = Some((at, want));
        }
        true
    }
    /// What the one that was on its way has found.
    pub unsafe fn answer(&mut self) -> Option<Found> {
        let (done, constants) = (self.done(), self.constants.GetGPUVirtualAddress());
        let a = self.audit.as_mut()?;
        if done == u64::MAX || a.on_its_way.as_ref()?.0 > done {
            return None;
        }
        let (_, want) = a.on_its_way.take()?;
        let of = |at: usize, bytes: usize| core::slice::from_raw_parts(a.data.add(at), bytes);
        let mut found = Found::default();
        scene::contents(|now| {
            for (slot, ((generation, placed), now)) in want.iter().zip(now).enumerate() {
                // never used, or another's since
                if *generation == u32::MAX || (generation, placed) != (&now.0, &now.1) {
                    continue;
                }
                found.compared += 1;
                let right = of(slot * CHUNK_BYTES, CHUNK_BYTES) == scene::chunk_bytes(placed, *generation, constants + (slot * CONSTANT_BYTES) as u64)
                    && of(CONSTANTS_AT + slot * CONSTANT_BYTES, CONSTANT_BYTES) == scene::constant_bytes(placed);
                if !right {
                    found.differ.push((slot as u32, *generation, *placed));
                }
            }
        });
        Some(found)
    }
    fn queue(&self) -> Option<(*mut c_void, Execute)> {
        self.queue.as_ref().zip(self.given_by).map(|(q, execute)| (q.as_raw(), execute))
    }
}

/// Whether the GPU's table is what it has to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trust {
    Whole,
    /// A draw named a row that is not there: nothing is drawn by the table.
    Doubt,
    /// An audit that began since then is on its way.
    Asked,
}
impl Trust {
    pub fn stale(&mut self) {
        *self = Self::Doubt;
    }
    pub fn asked(&mut self) {
        if *self == Self::Doubt {
            *self = Self::Asked;
        }
    }
    pub fn found(&mut self, differ: usize) {
        *self = match (*self, differ) {
            // (one that began before the doubt says nothing of it)
            (Self::Doubt, _) | (_, 1..) => Self::Doubt,
            _ => Self::Whole,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::super::gpu::tests::{execute, Rig};
    use super::super::{scene, tests::alone};
    use super::*;

    #[test]
    fn an_audit_finds_the_row_that_was_lost_and_a_slot_used_anew() {
        // SAFETY: a device of its own.
        unsafe {
            let _one = alone();
            let mut rig = Rig::new();
            let queue = rig.queue.as_raw();
            scene::forget();
            scene::take_dirty();
            let placed = |n: u32| Placed { vertices: [[n; 4]; 4], indices: [n, 0, 7, 57], count: 3 * n, quantization: [n; 8], ..Default::default() };
            let mut audit = |rig: &mut Rig| {
                assert!(rig.gpu.ask() && !rig.gpu.ask(), "one at a time");
                rig.wait();
                rig.gpu.answer().unwrap()
            };
            assert!(!rig.gpu.ask(), "no queue yet");
            let slots: Vec<_> = (1..=40).map(|n| scene::put(placed(n))).collect();
            rig.gpu.submit(queue, execute, &[], None, false);
            let first = audit(&mut rig);
            assert!(first.compared >= 40 && first.differ.is_empty(), "{first:?}");
            // three more, and the first of them is lost
            let lost = scene::put(placed(41));
            (42..=43).for_each(|n| {
                scene::put(placed(n));
            });
            let new = scene::take_dirty();
            assert_eq!((new.len(), new[0].0), (3, lost.0));
            scene::still_dirty(new[1..].to_vec());
            let found = audit(&mut rig);
            assert_eq!((found.compared, found.differ.iter().map(|d| (d.0, d.1)).collect::<Vec<_>>()), (first.compared + 3, vec![lost]));
            // written again it is there
            scene::still_dirty(found.differ);
            assert!(audit(&mut rig).differ.is_empty());
            // more chunks come and go than there are slots: they hold others with other generations, and every one is looked at
            let mut of: std::collections::HashMap<u32, u32> = slots.iter().copied().collect();
            let mut anew = 0;
            for round in 1..=5 {
                scene::forget();
                for n in 0..SLOTS as u32 / 4 {
                    let (slot, generation) = scene::put(placed(round * 100_000 + n));
                    anew += usize::from(of.insert(slot, generation).is_some_and(|g| g != generation));
                }
                let found = audit(&mut rig);
                assert!(found.compared >= SLOTS / 4 && found.differ.is_empty(), "round {round}: {} compared, {} differ", found.compared, found.differ.len());
            }
            assert!(anew > 1000, "{anew}");
            // and a byte of a row that is not what it was
            let other = scene::put(placed(200));
            scene::take_dirty();
            let mut wrong = placed(200);
            wrong.quantization[7] ^= 1;
            scene::still_dirty(vec![(other.0, other.1, wrong)]);
            assert_eq!(audit(&mut rig).differ.iter().map(|d| d.0).collect::<Vec<_>>(), [other.0]);
            scene::forget();
            scene::take_dirty();
        }
    }
    #[test]
    fn a_doubt_ends_with_an_audit_that_began_after_it() {
        let mut t = Trust::Whole;
        t.asked();
        t.stale();
        t.found(0);
        assert_eq!(t, Trust::Doubt, "asked before");
        t.asked();
        t.found(2);
        assert_eq!(t, Trust::Doubt, "rows were missing: once more");
        t.asked();
        t.stale();
        t.found(0);
        assert_eq!(t, Trust::Doubt, "another one meanwhile");
        t.asked();
        t.found(0);
        assert_eq!(t, Trust::Whole);
        t.found(1);
        assert_eq!(t, Trust::Doubt, "found without a doubt");
    }
}
