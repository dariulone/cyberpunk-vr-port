//! What every single frame had of the ranges virtual geometry is measured by, and what became of them: counted the same way in
//! modes 0, 6 and 7, for a series that needs them frame by frame. Asked for by CyberpunkVR_VirtualGeometryFrameLog; off, a
//! span costs one look at it.
//!
//! The cohort is every packet of the main view's scene stages that is a rigid mesh with nothing of its object's own,
//! whatever becomes of it (tools/virtual_geometry/groups.py `plain`). A packet is counted by the frame it is recorded in: the
//! presents so far.

use super::groups::plan::{self, Packet};
use super::lod::engine;
use core::sync::atomic::{AtomicU32, Ordering::*};

#[no_mangle]
pub static CyberpunkVR_VirtualGeometryFrameLog: AtomicU32 = AtomicU32::new(0);
pub const FRAMES: usize = 4096;
pub const WORDS: usize = 16;
/// A frame's row, at its number % `FRAMES`: its number; the cohort's packets and triangles; those replaced, and their
/// triangles before anything is left out; those of them taken before the engine prepared them; indirect draws of more than
/// one; walks that chose a detail; the time of the present that ends it (2 words, QPC); and what the GPU had counted until
/// then since the start, some frames late: commands, triangles (2 words), clusters left.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryFrames: [AtomicU32; FRAMES * WORDS] = [const { AtomicU32::new(0) }; FRAMES * WORDS];
pub const REPLACED: usize = 3;
pub const REPLACED_TRIANGLES: usize = 4;
pub const EARLY: usize = 5;
pub const MULTI: usize = 6;
pub const CUTS: usize = 7;
static NOW: AtomicU32 = AtomicU32::new(0);

#[inline]
pub fn on() -> bool {
    CyberpunkVR_VirtualGeometryFrameLog.load(Relaxed) != 0
}
fn row(frame: u32) -> &'static [AtomicU32] {
    &CyberpunkVR_VirtualGeometryFrames[frame as usize % FRAMES * WORDS..][..WORDS]
}
pub fn add(what: usize, n: u32) {
    if on() && n != 0 {
        row(NOW.load(Relaxed))[what].fetch_add(n, Relaxed);
    }
}
/// Packets of the cohort and the triangles the engine would draw for them.
///
/// # Safety
/// The engine's packets and element manager, in the frame they are of.
pub unsafe fn cohort(manager: usize, packets: &[Packet]) -> (u32, u32) {
    let (mut n, mut triangles) = (0, 0);
    for p in packets.iter().filter(|p| plan::plain(p)) {
        let record = engine::record(manager, plan::chunk(p));
        // (0: a mesh; a decal's box, say, has constants of its own)
        let count = core::ptr::read_unaligned(record.add(32).cast::<u32>());
        if *record != 0 || count == 0 {
            continue;
        }
        let half = p[1] & engine::PACKET_HALF != 0 && engine::two_sided(record);
        n += 1;
        triangles += (count >> u32::from(half)) / 3 * plan::instances(p);
    }
    (n, triangles)
}
/// A scene stage's packets are about to be recorded.
///
/// # Safety
/// As `cohort`.
pub unsafe fn count(packets: &[Packet]) {
    let manager = engine::element_manager();
    if manager != 0 {
        let (n, triangles) = cohort(manager, packets);
        add(1, n);
        add(2, triangles);
    }
}
/// The game presents: the frame is over, the next one's row is empty.
pub fn present(gpu: impl FnOnce() -> [u32; 4]) {
    if !on() {
        return;
    }
    let now = NOW.load(Relaxed);
    let mut qpc = 0i64;
    // SAFETY: a local output.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut qpc) };
    let this = row(now);
    this[8].store(qpc as u32, Relaxed);
    this[9].store((qpc >> 32) as u32, Relaxed);
    this[10..14].iter().zip(gpu()).for_each(|(to, n)| to.store(n, Relaxed));
    let next = row(now.wrapping_add(1));
    next.iter().for_each(|w| w.store(0, Relaxed));
    next[0].store(now.wrapping_add(1), Relaxed);
    NOW.store(now.wrapping_add(1), Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_has_its_own_numbers_and_the_next_begins_with_none() {
        CyberpunkVR_VirtualGeometryFrameLog.store(1, Relaxed);
        let first = NOW.load(Relaxed);
        for f in 0..FRAMES as u32 + 3 {
            add(REPLACED, 5 + f);
            present(|| [f, 0, 0, 9]);
        }
        let read = |f: u32| row(f).iter().map(|w| w.load(Relaxed)).collect::<Vec<_>>();
        // (rows are used anew; one that is of an older frame says so by its number)
        for f in 4..FRAMES as u32 + 3 {
            let r = read(first + f);
            assert_eq!((r[0], r[REPLACED], r[10], r[13]), (first + f, 5 + f, f, 9));
        }
        assert_eq!(read(first + FRAMES as u32 + 3)[1..], [0; WORDS - 1]);
        CyberpunkVR_VirtualGeometryFrameLog.store(0, Relaxed);
        add(REPLACED, 7);
        present(|| panic!("nobody asked"));
        assert_eq!(read(first + FRAMES as u32 + 3)[REPLACED], 0);
    }
}
