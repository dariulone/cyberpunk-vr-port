//! One writer, any readers: a sequence counter round each copy (PhysHands.cpp's Seq<T>).
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{fence, AtomicU32, Ordering::*};

/// Volatile word-wise copy kept out-of-line so multi-kilobyte `Seq<T>` structs (e.g. `PeopleNear`, `People`)
/// compile to a tight loop instead of exploding LLVM SelectionDAG into megabytes of scalar `mov` instructions.
#[inline(never)]
unsafe fn volatile_copy_bytes(dst: *mut u8, src: *const u8, len: usize) {
    const WORD: usize = core::mem::size_of::<usize>();
    let mut i = 0usize;
    if (dst as usize) % WORD == 0 && (src as usize) % WORD == 0 {
        while i + WORD <= len {
            let v = unsafe { core::ptr::read_volatile(src.add(i) as *const usize) };
            unsafe { core::ptr::write_volatile(dst.add(i) as *mut usize, v) };
            i += WORD;
        }
    }
    while i < len {
        let b = unsafe { core::ptr::read_volatile(src.add(i)) };
        unsafe { core::ptr::write_volatile(dst.add(i), b) };
        i += 1;
    }
}

pub struct Seq<T: Copy> {
    seq: AtomicU32,
    data: UnsafeCell<T>,
}
// SAFETY: a reader copies under the counter and retries a torn copy; one writer at a time (each Seq's documented thread).
unsafe impl<T: Copy + Send> Sync for Seq<T> {}
impl<T: Copy> Seq<T> {
    pub const fn new(v: T) -> Seq<T> {
        Seq { seq: AtomicU32::new(0), data: UnsafeCell::new(v) }
    }
    pub fn write(&self, v: &T) {
        let s = self.seq.load(Relaxed);
        self.seq.store(s.wrapping_add(1), Relaxed);
        fence(Release);
        // SAFETY: the one writer; readers see an odd counter and retry.
        unsafe {
            volatile_copy_bytes(
                self.data.get().cast::<u8>(),
                (v as *const T).cast::<u8>(),
                core::mem::size_of::<T>(),
            );
        }
        fence(Release);
        self.seq.store(s.wrapping_add(2), Release);
    }
    /// The last whole copy, or None when there is none (never written) or eight tries tore.
    pub fn read(&self) -> Option<T> {
        for _ in 0..8 {
            let a = self.seq.load(Acquire);
            if a & 1 != 0 {
                continue;
            }
            let mut out = MaybeUninit::<T>::uninit();
            // SAFETY: a copy that is kept only when the counter did not move under it.
            unsafe {
                volatile_copy_bytes(
                    out.as_mut_ptr().cast::<u8>(),
                    self.data.get().cast::<u8>(),
                    core::mem::size_of::<T>(),
                );
            }
            fence(Acquire);
            if self.seq.load(Relaxed) == a {
                // SAFETY: `self.data` always holds an initialized `T`, and the seqlock counter did not change.
                return (a != 0).then(|| unsafe { out.assume_init() });
            }
        }
        None
    }
}
