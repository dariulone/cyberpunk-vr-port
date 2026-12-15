//! Game-thread retry for an unmatched custom swing. No engine handles escape this call.
use super::super::blade;
use super::{entity_id, hostile};
use cvr_rig::monowire::contact::{self, Contact, FIRST};
use cvr_rig::wire::{Vec3, COUNT};
use red4ext_abi::handle::Handle;

pub(in crate::mechanics) struct Retry<'a> {
    pub previous: Option<f32>,
    pub epoch: u32,
    pub sequence: u32,
    pub recovered: &'a mut Option<u64>,
}

fn point(v: Vec3) -> [f32; 4] {
    [v.x, v.y, v.z, 1.]
}

// Bound supplemental scene calls, including both visibility checks. If any
// required call fails or the budget runs out, no contact is added.
struct Queries<'a> {
    sq: &'a Handle,
    remaining: u32,
}
impl Queries<'_> {
    fn ray(&mut self, a: [f32; 4], b: [f32; 4]) -> Option<Option<Handle>> {
        self.remaining = self.remaining.checked_sub(1)?;
        let mut hit = blade::Trace::zeroed();
        let touched = blade::checked_raycast(self.sq, &a, &b, "Melee", false, &mut hit)?;
        Some(touched.then(|| hit.entity()))
    }
}

impl Retry<'_> {
    pub(super) fn claimed(&self, id: u64) -> bool {
        *self.recovered == Some(id)
    }

    pub(super) fn unmatched(&self, passive: bool, begin_on_contact: bool, count: i32) -> bool {
        !passive && begin_on_contact && count == 0 && self.recovered.is_none()
    }

    pub(super) fn find(
        &self,
        sq: &Handle,
        side: usize,
        touching: &[u64],
        already: impl Fn(u64) -> bool,
    ) -> Option<(u64, Contact)> {
        let sweep = contact::sweep(side, self.sequence, self.previous? as u32, self.epoch)?;
        let mut queries = Queries { sq, remaining: 96 };
        let mut shapes_left = 4u32;
        for i in (FIRST..COUNT - 1).rev() {
            let Some(segment) = sweep.segment(i) else {
                continue;
            };
            let [a, b, c, d] = segment.map(point);
            let mid = |x, y| blade::lerp(&x, &y, 0.5);
            // Probe the visible material's motion and the final segment. The
            // broad query can only nominate an NPC, never award a contact.
            let mut last = None;
            for (start, end) in [(mid(a, b), mid(c, d)), (c, d), (b, d)] {
                if blade::dist(&start, &end) < 0.001 {
                    continue;
                }
                let Some(npc) = queries.ray(start, end)? else {
                    continue;
                };
                if npc.is_null() || last == Some(npc.instance) {
                    continue;
                }
                last = Some(npc.instance);
                if !hostile(&npc) {
                    continue;
                }
                let id = entity_id(&npc);
                if id == 0 || touching.contains(&id) || already(id) {
                    continue;
                }
                shapes_left = shapes_left.checked_sub(1)?;
                let shapes = blade::hit_representation(&npc);
                if shapes.is_null() {
                    continue;
                }
                let overlap = crate::blade_natives::swept_contact(
                    shapes.instance.cast(),
                    &[blade::p3(&a), blade::p3(&b), blade::p3(&c), blade::p3(&d)],
                    None,
                );
                let found =
                    sweep.contact(i, overlap, |s, e| match queries.ray(point(s), point(e)) {
                        Some(None) => true,
                        Some(Some(obj)) => obj.instance == npc.instance,
                        None => false,
                    });
                if let Some(hit) = found {
                    return Some((id, hit));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_only_the_recovered_target() {
        let mut slot = None;
        let retry = Retry {
            previous: Some(12.),
            epoch: 13,
            sequence: 7,
            recovered: &mut slot,
        };
        assert!(retry.unmatched(false, true, 0));
        assert!(!retry.unmatched(true, true, 0));
        assert!(!retry.unmatched(false, false, 0));
        assert!(!retry.unmatched(false, true, 1));
        *retry.recovered = Some(1234);
        assert!(retry.claimed(1234));
        assert!(!retry.claimed(4321));
        assert!(!retry.unmatched(false, true, 0));
    }
}
