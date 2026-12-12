//! Which call of an animated object's pose conversion (LocalToModel) is the final one of its update, learned from the
//! updates when the engine's own update body does not run (vrik::anim_pose_hook): another plugin's replacement makes
//! that call from its own code, so the engine's call site never returns.
//!
//! Each such update votes with the site its last conversion returned to; a site is learned once it leads the others by
//! LEARN_LEAD, and kept. Another site takes one from the lead, so the odd update whose last conversion is not the final
//! one (a hierarchy rebuild) is outvoted. The vote is one word, so the job threads update it without a lock; a lost
//! race is one vote fewer.

/// The lead a site needs over the others to be learned.
pub const LEARN_LEAD: u64 = 16;
/// The lead is capped, so it fits its bits whatever the run.
pub const LEAD_CAP: u64 = 2 * LEARN_LEAD;

const LEAD_BITS: u32 = 16;
const LEAD_MASK: u64 = (1 << LEAD_BITS) - 1;
/// User-mode code addresses are under 2^47; a site at or past 2^48 would not fit the word.
const SITE_LIMIT: u64 = 1 << 48;

/// The vote as one word: the leading site and its lead.
pub(crate) fn pack(site: usize, lead: u64) -> u64 {
    ((site as u64) << LEAD_BITS) | (lead & LEAD_MASK)
}
pub(crate) fn site_of(vote: u64) -> usize {
    (vote >> LEAD_BITS) as usize
}
pub(crate) fn lead_of(vote: u64) -> u64 {
    vote & LEAD_MASK
}

/// One update whose last conversion returned to `site` (0: no conversion of its own descriptor in it, which leaves the
/// vote as it is) -> the vote after it.
pub fn vote_step(vote: u64, site: usize) -> u64 {
    if site == 0 || site as u64 >= SITE_LIMIT {
        return vote;
    }
    let (leader, lead) = (site_of(vote), lead_of(vote));
    if site == leader {
        pack(site, (lead + 1).min(LEAD_CAP))
    } else if lead <= 1 {
        pack(site, 1)
    } else {
        pack(leader, lead - 1)
    }
}

/// The site this vote learns, 0 while no site leads by LEARN_LEAD.
pub fn learned(vote: u64) -> usize {
    if lead_of(vote) >= LEARN_LEAD {
        site_of(vote)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::{lead_of, learned, pack, site_of, vote_step, LEAD_CAP, LEARN_LEAD};

    const FINAL: usize = 0x7FF8_1234_5678;
    const REBUILD: usize = 0x7FF8_1234_9000;

    /// The vote after these sites, and every site it learned on the way.
    fn run(sites: &[usize]) -> (u64, Vec<usize>) {
        let mut v = 0;
        let mut seen = Vec::new();
        for &site in sites {
            v = vote_step(v, site);
            let l = learned(v);
            if l != 0 && !seen.contains(&l) {
                seen.push(l);
            }
        }
        (v, seen)
    }

    #[test]
    fn the_final_site_is_learned_after_its_lead() {
        let n = LEARN_LEAD as usize;
        assert!(run(&vec![FINAL; n - 1]).1.is_empty());
        assert_eq!(run(&vec![FINAL; n]).1, vec![FINAL]);
    }

    #[test]
    fn updates_without_a_conversion_neither_count_nor_break() {
        let mut sites = Vec::new();
        for _ in 0..LEARN_LEAD {
            sites.extend([FINAL, 0, 0]);
        }
        assert_eq!(run(&sites).1, vec![FINAL]);
    }

    #[test]
    fn an_odd_rebuild_is_never_learned() {
        let mut sites = Vec::new();
        for i in 0..(LEARN_LEAD as usize * 3) {
            sites.push(if i % 4 == 3 { REBUILD } else { FINAL });
        }
        assert_eq!(run(&sites).1, vec![FINAL], "only the final site, at no step the rebuild");
    }

    #[test]
    fn sites_that_never_agree_learn_nothing() {
        let sites: Vec<usize> = (1..=LEARN_LEAD as usize * 4).map(|i| FINAL + i * 0x10).collect();
        assert!(run(&sites).1.is_empty());
    }

    #[test]
    fn a_real_code_address_round_trips_and_one_past_the_word_is_refused() {
        let v = pack(FINAL, 7);
        assert_eq!((site_of(v), lead_of(v)), (FINAL, 7));
        assert_eq!(vote_step(v, 1 << 48), v);
        assert_eq!(vote_step(v, 0), v);
    }

    #[test]
    fn the_lead_is_capped() {
        let (v, _) = run(&vec![FINAL; 10_000]);
        assert_eq!(lead_of(v), LEAD_CAP);
    }
}
