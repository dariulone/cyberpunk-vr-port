//! WHO EACH HAND IS ON, for another mod (docs/mod-hand-contacts.md): the report's pure pieces -- the contact as
//! another mod reads it, the names of a person's capsules, one step's hits gathered and each kept 100 ms past its last
//! step. The physics thread's pass and CyberpunkVR_HandContacts are cvr-rig's (vrik/physhands/people_touch.rs).
use core::ffi::{c_char, CStr};

/// CvrHandContact: one person's capsule a hand is on. `part` is a place in PART_NAMES (1-based), `hand_part` 0 the palm,
/// 1 a finger, 2 the forearm; `point` the game's world, on the capsule; `normal` out of it toward the hand; `depth` m in,
/// less the test's own grow; `touched_ms` how long ago it was last met, 0 this step.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct CvrHandContact {
    pub entity: u64,
    pub part: u8,
    pub hand_part: u8,
    pub pad: [u8; 2],
    pub point: [f32; 3],
    pub normal: [f32; 3],
    pub depth: f32,
    pub touched_ms: u32,
}
const _: () = assert!(core::mem::size_of::<CvrHandContact>() == 48 && core::mem::align_of::<CvrHandContact>() == 8);
impl CvrHandContact {
    pub const ZERO: CvrHandContact = CvrHandContact { entity: 0, part: 0, hand_part: 0, pad: [0; 2], point: [0.0; 3], normal: [0.0; 3], depth: 0.0, touched_ms: 0 };
    fn same(&self, o: &CvrHandContact) -> bool {
        self.entity == o.entity && self.part == o.part && self.hand_part == o.hand_part
    }
}

/// Each hand's most contacts, a step's and those kept.
pub const MOST_CONTACTS: usize = 8;
/// The most a step gathers before the MOST_CONTACTS reported are chosen from them.
pub const MOST_HITS: usize = 32;
/// A contact is kept this long past the last step that met it: a reader at 20 Hz still sees a touch of one 90 Hz step.
pub const KEEP_MS: u64 = 100;
/// The pass runs while somebody asked within this long.
pub const ASKED_MS: u64 = 1000;

/// THE NAMES OF A PERSON'S CAPSULES, by `part` (1-based). 1..=24 body()'s places in cvr-ffi's
/// mechanics/hand_collision/people.rs, in its order, with the one only some body types have (CHEST_FRONT); then the
/// three capsules of a person whose slots do not answer (NPC_PARTS). Kept in step with body() by hand.
pub const PART_NAMES: [&CStr; BODY_PARTS + FALLBACK_PARTS] = [
    c"head",
    c"face",
    c"neck",
    c"trunk_low_l",
    c"trunk_mid_l",
    c"trunk_high_l",
    c"shoulder_l",
    c"trunk_low_r",
    c"trunk_mid_r",
    c"trunk_high_r",
    c"shoulder_r",
    c"chest_front",
    c"upper_arm_l",
    c"upper_arm_r",
    c"forearm_l",
    c"forearm_r",
    c"hand_l",
    c"hand_r",
    c"thigh_l",
    c"foot_l",
    c"shin_l",
    c"thigh_r",
    c"foot_r",
    c"shin_r",
    c"fallback_legs",
    c"fallback_trunk",
    c"fallback_head",
];
/// body()'s places with CHEST_FRONT among them
pub const BODY_PARTS: usize = 24;
/// the place a body type without it leaves out: the places after it are one lower in body()'s count
pub const CHEST_FRONT: usize = 12;
pub const FALLBACK_PARTS: usize = 3;

/// The part of body()'s `place` (1-based, as it counts them); 0 past the last.
pub fn body_part(place: usize, chest_front: bool) -> u8 {
    let at = if chest_front || place < CHEST_FRONT { place } else { place + 1 };
    if place == 0 || at > BODY_PARTS {
        0
    } else {
        at as u8
    }
}
/// The part of the fallback's capsule `place` (1-based); 0 past the last.
pub fn fallback_part(place: usize) -> u8 {
    if place == 0 || place > FALLBACK_PARTS {
        0
    } else {
        (BODY_PARTS + place) as u8
    }
}
/// The name of `part`; "" for one the table does not have.
pub fn part_name(part: u8) -> &'static CStr {
    (part as usize).checked_sub(1).and_then(|i| PART_NAMES.get(i)).copied().unwrap_or(c"")
}

/// One hit as reported: `dir` is computePenetration's with the hand as geom0 (the way the hand moves out, so out of the
/// person's capsule), `closest` the capsule's nearest point to the hand shape's centre (PhysX's scene space), `origin`
/// that scene's place in the game's world, `grow` what the hand shape was grown by for the test.
#[allow(clippy::too_many_arguments)]
pub fn contact(entity: u64, part: u8, hand_part: u8, dir: &[f32; 3], depth: f32, grow: f32, closest: &[f32; 3], origin: &[f32; 3]) -> CvrHandContact {
    CvrHandContact {
        entity,
        part,
        hand_part,
        pad: [0; 2],
        point: [closest[0] + origin[0], closest[1] + origin[1], closest[2] + origin[2]],
        normal: *dir,
        depth: (depth - grow).max(0.0),
        touched_ms: 0,
    }
}
/// The hand part a hand shape posed at `at` in the hand's frame reports: a finger's or the forearm's capsule parked in
/// the palm (posed exactly as the palm's box, `palm`: cvr-rig's shapes.rs, with nothing to pose it by) is the palm.
pub fn shown_hand_part<T: PartialEq>(part: u8, at: &T, palm: &T) -> u8 {
    if at == palm {
        0
    } else {
        part
    }
}
/// A step's hit added: one per person, part and hand part (the deepest), at most `hits`' length (MOST_HITS).
pub fn gather(hits: &mut [CvrHandContact], n: &mut usize, c: CvrHandContact) {
    if let Some(h) = hits[..*n].iter_mut().find(|h| h.same(&c)) {
        if c.depth > h.depth {
            *h = c;
        }
    } else if *n < hits.len() {
        hits[*n] = c;
        *n += 1;
    }
}
/// Somebody asked (CyberpunkVR_HandContacts) within ASKED_MS of `now`; `asked` 0 never. An `asked` past `now` (the
/// reader's clock read after the physics thread's) is just now.
pub fn asked_recently(now: u64, asked: u64) -> bool {
    asked != 0 && now.saturating_sub(asked) < ASKED_MS
}

/// KEPT: a hand's contacts, each person's part once first (this step's, then those met within KEEP_MS), then the other
/// hand parts on a part already in while there is room; each with the tick it was last met.
#[derive(Clone, Copy)]
pub struct Kept {
    pub c: [CvrHandContact; MOST_CONTACTS],
    pub seen: [u64; MOST_CONTACTS],
    pub n: usize,
}
impl Kept {
    pub const EMPTY: Kept = Kept { c: [CvrHandContact::ZERO; MOST_CONTACTS], seen: [0; MOST_CONTACTS], n: 0 };
    /// This step's hits (gathered: one per key) taken at `now`, and a kept one not among them while it was met within
    /// KEEP_MS, as it last was. More than MOST_CONTACTS: every part a hand is on is reported before a second hand part on
    /// one (eight from the palm and a finger on four parts dropped a fifth part only a finger was on).
    pub fn step(&mut self, now: u64, hits: &[CvrHandContact]) {
        const MOST: usize = MOST_HITS + MOST_CONTACTS;
        let mut cand = [CvrHandContact::ZERO; MOST];
        let mut seen = [0u64; MOST];
        let mut m = 0;
        for h in hits.iter().take(MOST_HITS) {
            cand[m] = *h;
            seen[m] = now;
            m += 1;
        }
        for i in 0..self.n.min(MOST_CONTACTS) {
            let old = &self.c[i];
            if now.wrapping_sub(self.seen[i]) <= KEEP_MS && !hits.iter().any(|c| c.same(old)) {
                cand[m] = *old;
                seen[m] = self.seen[i];
                m += 1;
            }
        }
        let mut next = Kept::EMPTY;
        let mut taken = [false; MOST];
        for first_of_part in [true, false] {
            for j in 0..m {
                if next.n >= MOST_CONTACTS {
                    break;
                }
                let c = &cand[j];
                if taken[j] || (first_of_part && next.c[..next.n].iter().any(|t| t.entity == c.entity && t.part == c.part)) {
                    continue;
                }
                next.c[next.n] = *c;
                next.seen[next.n] = seen[j];
                next.n += 1;
                taken[j] = true;
            }
        }
        *self = next;
    }
    /// What is kept as of `now`, each with how long ago it was met: the count written, at most out's length.
    pub fn read(&self, now: u64, out: &mut [CvrHandContact]) -> usize {
        let mut m = 0;
        for i in 0..self.n.min(MOST_CONTACTS) {
            let ago = now.saturating_sub(self.seen[i]);
            if m >= out.len() || ago > KEEP_MS {
                continue;
            }
            out[m] = CvrHandContact { touched_ms: ago as u32, ..self.c[i] };
            m += 1;
        }
        m
    }
}

/// The name of a person's capsule as CyberpunkVR_HandContacts reports it (`part`): a static NUL-terminated string,
/// "" for a part the table does not have. Any thread.
#[no_mangle]
pub extern "C" fn CyberpunkVR_PartName(part: u8) -> *const c_char {
    part_name(part).as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    fn hit(entity: u64, part: u8, hand_part: u8, depth: f32) -> CvrHandContact {
        CvrHandContact { entity, part, hand_part, depth, ..CvrHandContact::ZERO }
    }

    #[test]
    fn contact_layout_is_the_documented_48_bytes() {
        assert_eq!(core::mem::size_of::<CvrHandContact>(), 48);
        assert_eq!(offset_of!(CvrHandContact, entity), 0);
        assert_eq!(offset_of!(CvrHandContact, part), 8);
        assert_eq!(offset_of!(CvrHandContact, hand_part), 9);
        assert_eq!(offset_of!(CvrHandContact, point), 12);
        assert_eq!(offset_of!(CvrHandContact, normal), 24);
        assert_eq!(offset_of!(CvrHandContact, depth), 36);
        assert_eq!(offset_of!(CvrHandContact, touched_ms), 40);
    }

    #[test]
    fn every_place_of_both_body_types_and_the_fallback_has_its_own_name() {
        let with: Vec<u8> = (1..=BODY_PARTS).map(|p| body_part(p, true)).collect();
        let without: Vec<u8> = (1..BODY_PARTS).map(|p| body_part(p, false)).collect();
        assert_eq!(with, (1..=BODY_PARTS as u8).collect::<Vec<_>>());
        assert!(!without.contains(&(CHEST_FRONT as u8)) && !without.contains(&0), "{without:?}");
        assert_eq!(without.last(), Some(&(BODY_PARTS as u8)), "a body without the front still ends on the last shin");
        assert_eq!(body_part(BODY_PARTS, false), 0, "one place fewer");
        assert_eq!(body_part(BODY_PARTS + 1, true), 0);
        assert_eq!(body_part(0, true), 0);
        assert_eq!((1..=FALLBACK_PARTS).map(fallback_part).collect::<Vec<_>>(), [25, 26, 27]);
        assert_eq!(fallback_part(4), 0);
        assert_eq!(PART_NAMES.len(), BODY_PARTS + FALLBACK_PARTS);
        assert_eq!(part_name(CHEST_FRONT as u8).to_str(), Ok("chest_front"));
        assert_eq!(part_name(body_part(CHEST_FRONT, false)).to_str(), Ok("upper_arm_l"));
        assert_eq!(part_name(body_part(23, false)).to_str(), Ok("shin_r"));
        assert_eq!(part_name(1).to_str(), Ok("head"));
        assert_eq!(part_name(0).to_bytes(), b"");
        assert_eq!(part_name(28).to_bytes(), b"");
        let mut names: Vec<&[u8]> = PART_NAMES.iter().map(|n| n.to_bytes()).collect();
        assert!(names.iter().all(|n| !n.is_empty()));
        names.sort();
        names.dedup();
        assert_eq!(names.len(), PART_NAMES.len(), "names are unique");
        // SAFETY: a static NUL-terminated string.
        let s = unsafe { CStr::from_ptr(CyberpunkVR_PartName(3)) };
        assert_eq!(s.to_str(), Ok("neck"));
        // SAFETY: as above.
        assert_eq!(unsafe { CStr::from_ptr(CyberpunkVR_PartName(200)) }.to_bytes(), b"");
    }

    #[test]
    fn a_hit_is_on_the_capsule_in_the_world_out_toward_the_hand_less_the_grow() {
        // a capsule along x at the scene's origin, radius 0.1; the palm's box above it, pressed 2 cm in with its 1.5 cm
        // grow: PhysX moves the box (geom0) out along +z, and the capsule's nearest point to the box's centre is its top
        let c = contact(7, 13, 0, &[0.0, 0.0, 1.0], 0.02, 0.015, &[0.05, 0.0, 0.1], &[100.0, -50.0, 2.0]);
        assert_eq!((c.entity, c.part, c.hand_part, c.touched_ms), (7, 13, 0, 0));
        assert_eq!(c.point, [100.05, -50.0, 2.1]);
        assert_eq!(c.normal, [0.0, 0.0, 1.0]);
        assert!((c.depth - 0.005).abs() < 1e-6, "{}", c.depth);
        let at = contact(7, 13, 1, &[0.0, 0.0, 1.0], 0.008, 0.01, &[0.0; 3], &[0.0; 3]);
        assert_eq!(at.depth, 0.0, "within the grow: at the surface");
    }

    #[test]
    fn gather_keeps_the_deepest_of_a_key_and_at_most_most_hits() {
        let mut hits = [CvrHandContact::ZERO; MOST_HITS];
        let mut n = 0;
        gather(&mut hits, &mut n, hit(1, 4, 1, 0.002));
        gather(&mut hits, &mut n, hit(1, 4, 1, 0.006));
        gather(&mut hits, &mut n, hit(1, 4, 1, 0.001));
        gather(&mut hits, &mut n, hit(1, 4, 0, 0.001));
        gather(&mut hits, &mut n, hit(2, 4, 1, 0.001));
        assert_eq!(n, 3);
        assert_eq!(hits[0].depth, 0.006);
        for p in 10..50 {
            gather(&mut hits, &mut n, hit(1, p, 2, 0.0));
        }
        assert_eq!(n, MOST_HITS);
        assert_eq!(hits[MOST_HITS - 1].part, 10 + (MOST_HITS - 4) as u8);
    }

    #[test]
    fn a_contact_is_kept_100_ms_past_its_last_step_then_gone() {
        let mut k = Kept::EMPTY;
        let mut out = [CvrHandContact::ZERO; MOST_CONTACTS];
        k.step(1000, &[hit(1, 4, 0, 0.003), hit(1, 5, 1, 0.0)]);
        assert_eq!(k.read(1000, &mut out), 2);
        assert_eq!((out[0].touched_ms, out[1].touched_ms), (0, 0));
        // the next step meets only part 5: part 4 kept, as it was
        k.step(1011, &[hit(1, 5, 1, 0.001)]);
        assert_eq!(k.read(1011, &mut out), 2);
        assert_eq!((out[0].part, out[0].touched_ms, out[0].depth), (5, 0, 0.001));
        assert_eq!((out[1].part, out[1].touched_ms, out[1].depth), (4, 11, 0.003));
        // a reader later than the steps: the age is the reader's
        assert_eq!(k.read(1060, &mut out), 2);
        assert_eq!((out[0].touched_ms, out[1].touched_ms), (49, 60));
        k.step(1100, &[]);
        assert_eq!(k.read(1100, &mut out), 2, "part 4 at exactly 100 ms is still kept");
        k.step(1101, &[]);
        assert_eq!(k.read(1101, &mut out), 1);
        assert_eq!(out[0].part, 5);
        // no steps at all (the hands off): a reader still sees it expire
        assert_eq!(k.read(1112, &mut out), 0);
        // met again: one entry, fresh
        k.step(1200, &[hit(1, 5, 1, 0.0)]);
        assert_eq!(k.read(1200, &mut out), 1);
        assert_eq!(k.read(1200, &mut out[..0]), 0, "cap 0");
    }

    #[test]
    fn this_steps_hits_come_before_the_kept_when_room_runs_out() {
        let mut k = Kept::EMPTY;
        let old: Vec<_> = (1..=8).map(|p| hit(1, p, 0, 0.0)).collect();
        k.step(0, &old);
        let new: Vec<_> = (11..=16).map(|p| hit(1, p, 0, 0.0)).collect();
        k.step(10, &new);
        let mut out = [CvrHandContact::ZERO; MOST_CONTACTS];
        assert_eq!(k.read(10, &mut out), MOST_CONTACTS);
        assert_eq!(out.iter().map(|c| c.part).collect::<Vec<_>>(), [11, 12, 13, 14, 15, 16, 1, 2]);
    }

    /// the palm and a finger on each of parts 4 to 7: eight entries
    fn palm_and_finger_on_four_parts() -> Vec<CvrHandContact> {
        (4..8).flat_map(|p| [hit(1, p, 0, 0.0), hit(1, p, 1, 0.0)]).collect()
    }

    #[test]
    fn a_part_met_only_by_a_later_shape_is_not_crowded_out() {
        // a finger alone on a fifth part, found after the eight: every part is reported before a second hand part of one
        let mut hits = palm_and_finger_on_four_parts();
        hits.push(hit(1, 9, 1, 0.0));
        let mut k = Kept::EMPTY;
        k.step(0, &hits);
        let mut out = [CvrHandContact::ZERO; MOST_CONTACTS];
        assert_eq!(k.read(0, &mut out), MOST_CONTACTS);
        let mut parts: Vec<u8> = out.iter().map(|c| c.part).collect();
        parts.sort();
        parts.dedup();
        assert_eq!(parts, [4, 5, 6, 7, 9]);
    }

    #[test]
    fn a_kept_part_outranks_a_second_hand_part_of_a_part_already_in() {
        let mut k = Kept::EMPTY;
        k.step(0, &[hit(1, 9, 1, 0.0)]);
        // the next step meets eight entries on four other parts: part 9, met 11 ms ago, is still kept
        k.step(11, &palm_and_finger_on_four_parts());
        let mut out = [CvrHandContact::ZERO; MOST_CONTACTS];
        assert_eq!(k.read(11, &mut out), MOST_CONTACTS);
        assert!(out.iter().any(|c| c.part == 9 && c.touched_ms == 11), "{out:?}");
        for p in 4..8 {
            assert!(out.iter().any(|c| c.part == p && c.touched_ms == 0), "part {p}: {out:?}");
        }
    }

    #[test]
    fn a_capsule_parked_in_the_palm_reports_the_palm() {
        let palm = ([0.0f32, 0.0, 0.0, 1.0], [0.08f32, 0.0, 0.01]);
        // no finger pose: the fingers' capsules sit where the palm's box does, as does an unposed forearm's
        assert_eq!(shown_hand_part(1, &palm, &palm), 0);
        assert_eq!(shown_hand_part(2, &palm, &palm), 0);
        // posed: their own
        assert_eq!(shown_hand_part(1, &([0.0, 0.0, 0.0, 1.0], [0.15, 0.01, 0.0]), &palm), 1);
        assert_eq!(shown_hand_part(2, &([0.0, 0.0, 0.0, 1.0], [-0.12, 0.0, 0.0]), &palm), 2);
    }

    #[test]
    fn asked_within_a_second() {
        assert!(!asked_recently(5000, 0) && !asked_recently(500, 0), "never asked");
        assert!(asked_recently(5000, 4001));
        assert!(!asked_recently(5000, 4000));
        assert!(asked_recently(5000, 5000));
        // the reader's clock read a tick after the physics thread's: just asked, not a second ago
        assert!(asked_recently(5000, 5016));
    }
}
