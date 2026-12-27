//! The free ranges of the index pool.

use std::collections::BTreeMap;

/// Free ranges by their start.
pub struct Ranges(BTreeMap<u32, u32>);
impl Ranges {
    pub fn new(size: u32) -> Self {
        Ranges(BTreeMap::from([(0, size)]))
    }
    pub fn free(&self) -> u64 {
        self.0.values().map(|&n| u64::from(n)).sum()
    }
    pub fn take(&mut self, n: u32) -> Option<u32> {
        let (&at, &size) = self.0.iter().find(|(_, &size)| size >= n)?;
        self.0.remove(&at);
        if size > n {
            self.0.insert(at + n, size - n);
        }
        Some(at)
    }
    pub fn give(&mut self, mut at: u32, mut n: u32) {
        if let Some((&before, &size)) = self.0.range(..at).next_back() {
            if before + size == at {
                self.0.remove(&before);
                (at, n) = (before, size + n);
            }
        }
        if let Some(size) = self.0.remove(&(at + n)) {
            n += size;
        }
        self.0.insert(at, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_never_overlap_and_grow_together_again() {
        let mut r = Ranges::new(1000);
        let mut held = Vec::new();
        let mut state = 7u32;
        for _ in 0..4000 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if state >> 31 == 0 || held.is_empty() {
                let n = 1 + (state >> 8) % 90;
                if let Some(at) = r.take(n) {
                    assert!(at + n <= 1000);
                    assert!(held.iter().all(|&(a, m): &(u32, u32)| at + n <= a || a + m <= at), "{at}+{n} is taken");
                    held.push((at, n));
                }
            } else {
                let (at, n) = held.swap_remove(state as usize % held.len());
                r.give(at, n);
            }
            assert_eq!(r.free() + held.iter().map(|h| u64::from(h.1)).sum::<u64>(), 1000);
        }
        for (at, n) in held {
            r.give(at, n);
        }
        assert_eq!(r.take(1000), Some(0), "one range again");
        assert_eq!(r.take(1), None);
    }
}
