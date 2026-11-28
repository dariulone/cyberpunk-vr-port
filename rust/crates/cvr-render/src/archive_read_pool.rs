//! THE ARCHIVE READER'S SCRATCH BUFFERS KEPT (2.5's serializationAsyncSourceImpl). The asynchronous archive source
//! works off its queued reads in jobs (sub_1407B1EA8, scheduled by sub_140A0CB78, up to about the job system's worker
//! count at once); each job takes a scratch buffer of dword_143BF6FA0 bytes (1 MB) from the source's pool (+0xD0),
//! which its first request fills with two (sub_1407B1CBC). With the pool empty the job allocates one and ZEROES it
//! (sub_1407B2368: memset of the whole megabyte), uses it and frees it again: only a buffer that came from the pool
//! goes back -- the job's guard (sub_14201E930) pushes it when the job's "from the pool" flag is set. A streaming
//! burst (a teleport, a fast turn into an unstreamed street) runs a dozen of these jobs at once, thousands a second:
//! in the hitch frames of tools/vr_bench/hitch_bench.py 44 % of the game's CPU was that memset (96 of 216 s of
//! samples, every core busy, the game thread waiting for a core in its message pump).
//!
//! The guard's detour sets the flag for every buffer it hands back: a buffer made because the pool was empty goes to
//! the pool as well, so the pool grows to the most jobs that ran at once (a few megabytes) and the allocations and
//! memsets stop. The pool's own buffers were never zeroed again on reuse, so no reader relies on zeroes. Off with
//! CyberpunkVR_ArchiveReadPoolKeep 0 (live: from then on a buffer made for an empty pool is freed again).
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The job guard's invoke (the lambda sub_14201E990 builds; its captures are [source, &from_pool]).
pub const GUARD_RVA: usize = 0x201_E930;
/// Its first 60 bytes on 2.5: the flag test, the source's lock at +0x7C, the push into the pool at +0xD0.
const GUARD_CODE: [u8; 60] = [
    0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0x41, 0x08, 0x48, 0x8B, 0xF2, 0x48, 0x8B, 0xF9,
    0x80, 0x38, 0x00, 0x74, 0x2D, 0x48, 0x89, 0x5C, 0x24, 0x30, 0x48, 0x8B, 0x19, 0x48, 0x8D, 0x4B, 0x7C, 0xE8, 0xA6, 0xB9,
    0x2A, 0x00, 0x48, 0x8B, 0x0F, 0x48, 0x8B, 0xD6, 0x48, 0x81, 0xC1, 0xD0, 0x00, 0x00, 0x00, 0xE8, 0xE8, 0x33, 0x79, 0xFE,
];

/// 1: a scratch buffer made for an empty pool is kept in the pool; 0: freed after its job, as the engine does (live).
/// Off, and the guard's detour not installed (engine_detours.rs): the streaming stalled with it while driving.
#[no_mangle]
pub static CyberpunkVR_ArchiveReadPoolKeep: AtomicU32 = AtomicU32::new(0);
/// [0] buffers the guard handed back, [1] of them made for an empty pool and kept.
#[no_mangle]
pub static CyberpunkVR_ArchiveReadPoolCounts: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The guard's original (MinHook's trampoline).
pub static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Whether the guard is the code this was made for (2.5's).
pub extern "C" fn guard_layout_known() -> bool {
    cvr_engine::code::read::<[u8; 60]>(cvr_engine::code::rva(GUARD_RVA)) == Some(GUARD_CODE)
}

/// The guard's detour: `captures` = [source, &from_pool], `buffer` = the job's buffer slot ({data, size, ...}).
///
/// # Safety
/// Called by the engine in place of the guard, with its arguments.
pub unsafe extern "C" fn guard(captures: *mut usize, buffer: *mut usize) -> usize {
    // SAFETY: the engine's arguments: the lambda's captures (the source and the job's flag on its stack) and the
    // job's buffer slot, both live for the call.
    unsafe {
        if !captures.is_null() && !buffer.is_null() {
            let flag = *captures.add(1) as *mut u8;
            if !flag.is_null() && *captures != 0 && *buffer != 0 {
                CyberpunkVR_ArchiveReadPoolCounts[0].fetch_add(1, Relaxed);
                if *flag == 0 && CyberpunkVR_ArchiveReadPoolKeep.load(Relaxed) != 0 {
                    *flag = 1;
                    CyberpunkVR_ArchiveReadPoolCounts[1].fetch_add(1, Relaxed);
                }
            }
        }
        let original: unsafe extern "C" fn(*mut usize, *mut usize) -> usize = core::mem::transmute(ORIGINAL.load(Relaxed));
        original(captures, buffer)
    }
}

/// The original's slot for the registration.
pub fn original_slot() -> *mut c_void {
    ORIGINAL.as_ptr().cast()
}
