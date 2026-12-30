//! WHO EACH HAND IS ON, for another mod (docs/mod-hand-contacts.md; the pure pieces are cvr_physhands::people_touch).
//! Physics thread, each step a hand is steered: the hand's shapes as touches_world grows them (the palm's box by 1.5 cm,
//! the fingers' and the forearm's capsules by 1 cm) against every person's capsule near -- not V's own body, and not
//! by person_meets_hand: a hand holding somebody still reports them. Every hit is gathered (touches_world stops at the
//! first), kept 100 ms past its last step and published for any thread. With nobody asking for a second the pass is
//! one atomic load.
use super::loose::penetration;
use super::math::compose;
use super::people::{person_entity, person_near, person_near_n, person_origin, person_owner, person_part, SELF_OWNER};
use super::px::{self, PxTransform};
use super::seq::Seq;
use super::tick_ms;
use super::touch::{apart, body_shapes, box_reach, deep, gptr, grown_box, palm_pose, BODY_SHAPES};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use cvr_physhands::people_touch::{asked_recently, contact, gather, shown_hand_part, CvrHandContact, Kept, MOST_CONTACTS, MOST_HITS};

/// the tick CyberpunkVR_HandContacts was last called at (0 never)
static ASKED: AtomicU64 = AtomicU64::new(0);
/// each hand's, physics thread writes
pub static TOUCHED: [Seq<Kept>; 2] = [Seq::new(Kept::EMPTY), Seq::new(Kept::EMPTY)];
static mut KEPT: [Kept; 2] = [Kept::EMPTY; 2];

/// PeopleTouchStep: hand `side` posed at `at_pose` (PhysX's space, as the people's shapes are) against the people near.
pub unsafe fn people_touch_step(side: usize, at_pose: &PxTransform) {
    let now = tick_ms();
    if side > 1 || !asked_recently(now, ASKED.load(Relaxed)) {
        return;
    }
    let Some(point_distance) = px::point_distance() else { return };
    if px::penetration().is_none() {
        return;
    }
    let mut hits = [CvrHandContact::ZERO; MOST_HITS];
    let mut n = 0usize;
    let mut calls = 0;
    let mut against = |g: *const c_void, at: &PxTransform, reach: f32, grow: f32, hand_part: u8| {
        for i in 0..person_near_n {
            if person_owner[i] == SELF_OWNER || person_entity[i] == 0 || calls >= 96 {
                continue;
            }
            let e = &person_near[i];
            if apart(&at.p, reach, e) {
                continue;
            }
            calls += 1;
            let Some((dir, depth)) = deep(penetration(g, at, e)) else { continue };
            // the capsule's nearest point to the hand shape's centre (0 back and the centre itself when inside it)
            let mut closest = at.p;
            let d2 = point_distance(at.p.as_ptr(), e.geometry_ptr(), (&e.pose as *const PxTransform).cast(), closest.as_mut_ptr());
            if !(d2 > 0.0 && closest.iter().all(|v| v.is_finite())) {
                closest = at.p;
            }
            gather(&mut hits, &mut n, contact(person_entity[i], person_part[i], hand_part, &dir, depth, grow, &closest, &person_origin));
        }
    };
    const PALM_GROW: f32 = 0.015;
    const CAPSULE_GROW: f32 = 0.01;
    let palm = grown_box(side, PALM_GROW);
    against(gptr(&palm), &palm_pose(side, at_pose), box_reach(&palm), PALM_GROW, 0);
    if let Some(bs) = body_shapes(side) {
        for i in 1..bs.n.min(BODY_SHAPES) {
            let s = &bs.s[i];
            // the fingers' (1) and the forearm's (2); a gun's boxes are not the hand
            if s.kind() != px::GEOM_CAPSULE || s.part > 2 {
                continue;
            }
            let mut g = s.capsule();
            g.radius += CAPSULE_GROW;
            let (wq, wp) = compose(&at_pose.q, &at_pose.p, &s.local.q, &s.local.p);
            let hand_part = shown_hand_part(s.part, &s.local, &bs.s[0].local);
            against(gptr(&g), &PxTransform { q: wq, p: wp }, g.half_height + g.radius, CAPSULE_GROW, hand_part);
        }
    }
    let kept = &mut KEPT[side];
    kept.step(now, &hits[..n]);
    TOUCHED[side].write(kept);
}

/// Who hand `right` (0 the left, 1 the right) is on: the people's capsules it met at the last physics step or within
/// 100 ms before it, at most `cap` written to `out`; the count. Any thread. A call also keeps the pass on for a second:
/// the first one after a pause reads 0, and the contacts follow from the next step.
#[no_mangle]
pub unsafe extern "C" fn CyberpunkVR_HandContacts(right: i32, out: *mut CvrHandContact, cap: u32) -> u32 {
    let now = tick_ms();
    ASKED.store(now, Relaxed);
    if out.is_null() || cap == 0 {
        return 0;
    }
    let Some(kept) = TOUCHED[usize::from(right != 0)].read() else { return 0 };
    // SAFETY: the caller's array of `cap` contacts.
    let out = unsafe { core::slice::from_raw_parts_mut(out, (cap as usize).min(MOST_CONTACTS)) };
    kept.read(now, out) as u32
}
