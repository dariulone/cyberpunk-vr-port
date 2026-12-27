//! Whether the trees of clusters pay in this scene. They leave triangles out, and that is all they are for: on the engine's
//! lean meshes they spare a few ten thousand of a frame's, which the GPU draws in some hundredths of a millisecond, while
//! asking for them costs the threads that record 0.7 ms and the one that submits 0.04 (docs/virtual-geometry-v4-result-20261225.md).
//! So they are tried for some frames now and then, the GPU counts what they spare (vg_group_args.hlsl `SPARED`), and between
//! the trials they are used where that was worth it. A frame has them in all of its passes or in none (`once::exact`): what
//! the frame shows is the same within ErrorPx.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// Triangles of a frame, all of its passes together, that the trees have to spare; 0: they are always used. (250 000 are 0.18 ms
/// of the GPU, measured on AutoSave-4.)
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTreesWorth: AtomicU32 = AtomicU32::new(150_000);
/// Trials since the start, those that were worth it, the triangles a frame spared in the last one, 1 while the trees are used
/// between trials, frames with trees, frames without.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTrees: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Frames from one trial to the next; of a trial; and of those the first ones, in which pages are read and books are filled.
const EVERY: u32 = 1024;
const TRIAL: u32 = 48;
const SETTLE: u32 = 32;
#[derive(Default)]
struct Trial {
    /// Frames since this trial began.
    age: u32,
    /// What was spared until the part that counts.
    from: u32,
    on: bool,
}
impl Trial {
    /// A frame begins: whether it has trees, and what the trial that is over with it has found. `spared`: until now.
    fn step(&mut self, spared: u32, worth: u32) -> (bool, Option<u32>) {
        let age = self.age;
        self.age = (age + 1) % EVERY;
        let mut found = None;
        match age {
            SETTLE => self.from = spared,
            TRIAL => {
                let each = spared.wrapping_sub(self.from) / (TRIAL - SETTLE);
                // (what is at the edge does not come and go)
                self.on = each >= if self.on { worth / 4 * 3 } else { worth };
                found = Some(each);
            }
            _ => {}
        }
        (self.on || age < TRIAL, found)
    }
}
static NOW: std::sync::Mutex<Trial> = std::sync::Mutex::new(Trial { age: 0, from: 0, on: false });
/// Asked once, by the thread that begins a frame. `spared`: what the GPU has counted until now.
pub fn trees(spared: u32) -> bool {
    let worth = CyberpunkVR_VirtualGeometryTreesWorth.load(Relaxed);
    let of = |i: usize| &CyberpunkVR_VirtualGeometryTrees[i];
    let mut trial = NOW.lock().unwrap_or_else(|e| e.into_inner());
    if worth == 0 {
        *trial = Trial::default();
        of(4).fetch_add(1, Relaxed);
        return true;
    }
    let (is, found) = trial.step(spared, worth);
    if let Some(each) = found {
        of(0).fetch_add(1, Relaxed);
        of(1).fetch_add(u64::from(trial.on), Relaxed);
        of(2).store(each.into(), Relaxed);
    }
    of(3).store(u64::from(trial.on), Relaxed);
    of(if is { 4 } else { 5 }).fetch_add(1, Relaxed);
    is
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames with trees out of `frames`, when they spare `each` in every one that has them, a few frames late as the GPU tells it.
    fn run(t: &mut Trial, frames: u32, each: u32, spared: &mut u32) -> u32 {
        let mut late = std::collections::VecDeque::from(vec![*spared; 3]);
        (0..frames).map(|_| {
            let (is, _) = t.step(late.pop_front().unwrap(), 150_000);
            *spared = spared.wrapping_add(if is { each } else { 0 });
            late.push_back(*spared);
            u32::from(is)
        }).sum()
    }
    #[test]
    fn trees_are_used_between_trials_only_where_they_spare_enough() {
        // (the counter goes round meanwhile)
        let (mut t, mut spared) = (Trial::default(), u32::MAX - 1_000_000);
        assert_eq!(run(&mut t, EVERY, 12_000, &mut spared), TRIAL, "a scene of lean meshes: the trial alone");
        assert_eq!(run(&mut t, EVERY, 200_000, &mut spared), EVERY, "a dense one: from the trial on");
        assert_eq!(run(&mut t, EVERY, 120_000, &mut spared), EVERY, "a little less is no reason to stop");
        assert_eq!(run(&mut t, EVERY, 12_000, &mut spared), TRIAL, "and lean ones again");
    }
}
