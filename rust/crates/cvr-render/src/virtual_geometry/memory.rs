//! The bytes this mode has, of the graphics card and of the system, by what they are for; and one limit for all it has of
//! the card together, whatever for.
//!
//! What would be past the limit is not made: whoever asked goes without it as when there is no memory, and the engine draws.
//! An object is counted until Direct3D says that it is gone (`ID3DDestructionNotifier`), not until somebody let go of it.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::ID3DDestructionNotifier;
use windows::Win32::Graphics::Direct3D12::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    /// The pool of the ordinary trees' pages.
    Pages = 0,
    /// What walks leave: index lists, vertices.
    Output = 1,
    /// Chunks, constants, commands, results, tables of pages.
    Tables = 2,
    /// Mode 6's index lists.
    Lists = 3,
    /// All of giant.rs' on the card.
    Large = 4,
    Upload = 5,
    Readback = 6,
}
const KINDS: usize = 7;
const VIDEO: usize = 5;

/// Megabytes of the card's memory for all of it.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryMemoryMegabytes: AtomicU32 = AtomicU32::new(512);
/// Bytes now, by `Kind`; all of the card's, the most there was of it, all of the system's, the most of it; what the limit
/// refused, times and bytes of the last one.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryMemory: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
const NOW: usize = KINDS;
const MOST: usize = KINDS + 1;
const SYSTEM: usize = KINDS + 2;
const SYSTEM_MOST: usize = KINDS + 3;
const REFUSED: usize = KINDS + 4;
const REFUSED_BYTES: usize = KINDS + 5;
fn of(what: usize) -> &'static AtomicU64 {
    &CyberpunkVR_VirtualGeometryMemory[what]
}

impl Kind {
    /// What a buffer in such a heap is for, unless somebody says otherwise.
    pub fn of_heap(heap: D3D12_HEAP_TYPE) -> Self {
        match heap {
            D3D12_HEAP_TYPE_UPLOAD => Kind::Upload,
            D3D12_HEAP_TYPE_READBACK => Kind::Readback,
            _ => Kind::Tables,
        }
    }
}
/// Room for so many bytes, taken at once; none past the limit.
#[must_use]
pub fn take(kind: Kind, bytes: u64) -> bool {
    let video = (kind as usize) < VIDEO;
    let limit = if video { u64::from(CyberpunkVR_VirtualGeometryMemoryMegabytes.load(Relaxed)) << 20 } else { u64::MAX };
    let (all, most) = if video { (NOW, MOST) } else { (SYSTEM, SYSTEM_MOST) };
    match of(all).fetch_update(Relaxed, Relaxed, |now| now.checked_add(bytes).filter(|n| *n <= limit)) {
        Ok(was) => {
            of(most).fetch_max(was + bytes, Relaxed);
            of(kind as usize).fetch_add(bytes, Relaxed);
            true
        }
        Err(_) => {
            of(REFUSED).fetch_add(1, Relaxed);
            of(REFUSED_BYTES).store(bytes, Relaxed);
            false
        }
    }
}
/// What is left of the card's.
pub fn left() -> u64 {
    (u64::from(CyberpunkVR_VirtualGeometryMemoryMegabytes.load(Relaxed)) << 20).saturating_sub(of(NOW).load(Relaxed))
}
/// It was not made after all, or is gone.
pub fn gone(kind: Kind, bytes: u64) {
    of(kind as usize).fetch_sub(bytes, Relaxed);
    of(if (kind as usize) < VIDEO { NOW } else { SYSTEM }).fetch_sub(bytes, Relaxed);
}
/// What was taken for it is given back when the object is gone.
pub fn until_gone(object: &impl Interface, kind: Kind, bytes: u64) {
    unsafe extern "system" fn over(data: *mut c_void) {
        let data = data as u64;
        // SAFETY: `kind` as it was written below.
        gone(unsafe { core::mem::transmute::<u8, Kind>((data >> 56) as u8) }, data & ((1 << 56) - 1));
    }
    // SAFETY: a live object; the data is a number.
    // (without the notice it is counted for good: rather too much than too little)
    let _ = object.cast::<ID3DDestructionNotifier>().and_then(|n| unsafe { n.RegisterDestructionCallback(Some(over), ((kind as u64) << 56 | bytes) as *const c_void) });
}

#[cfg(test)]
mod tests {
    use super::super::groups::gpu;
    use super::*;

    #[test]
    fn what_is_made_is_counted_until_it_is_gone_and_no_more_than_the_limit() {
        // SAFETY: a device of its own.
        unsafe {
            // (others make theirs meanwhile: the room is what is left of a kind nobody else in the tests has)
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let make = |bytes| gpu::buffer_for(Kind::Lists, &device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("a test's"));
            let lists = || of(Kind::Lists as usize).load(Relaxed);
            let (a, b) = (make(1 << 20).unwrap(), make(3 << 20).unwrap());
            assert_eq!(lists(), 4 << 20);
            assert!(of(NOW).load(Relaxed) >= 4 << 20 && of(MOST).load(Relaxed) >= 4 << 20);
            let again = a.clone();
            drop(a);
            assert_eq!(lists(), 4 << 20, "somebody still has it");
            drop(again);
            assert_eq!(lists(), 3 << 20);
            let refused = of(REFUSED).load(Relaxed);
            assert!(make(600 << 20).is_none(), "past the limit");
            assert_eq!((lists(), of(REFUSED).load(Relaxed), of(REFUSED_BYTES).load(Relaxed)), (3 << 20, refused + 1, 600 << 20));
            drop(b);
            assert_eq!(lists(), 0);
        }
    }
}
