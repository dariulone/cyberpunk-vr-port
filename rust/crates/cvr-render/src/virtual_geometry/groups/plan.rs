//! Which packets of a span become one command for the GPU: a row of them, one after another in the engine's own order,
//! between which the engine would bind nothing but the next chunk.

/// A render packet as sub_1434EF0C0 reads it.
pub type Packet = [u64; 2];

/// The instances are in the persistent transforms, which the GPU has: the packet is a draw of its own, and names all that
/// draw's arguments. Without it they are in the frame's table, and the engine collects those of packets of one chunk that
/// follow each other into one draw.
const PERSISTENT: u64 = 1 << 59;
/// The packet's material has parameters of the object or of the chunk (bits 14..16), or its chunk is bound anew (13).
const OF_ITS_OWN: u64 = 0xF << 13;
/// Of the second word: the object's own data (50) are not there, the instance goes the batches' way (51).
const WAY: u64 = 3 << 50;
const BATCHED: u64 = 1 << 51;

#[inline]
pub fn chunk(p: &Packet) -> usize {
    (p[0] >> 17) as usize & 0x7FFF
}
#[inline]
pub fn object(p: &Packet) -> usize {
    p[1] as usize & 0x3_FFFF
}
#[inline]
pub fn instances(p: &Packet) -> u32 {
    (p[1] >> 18) as u32 & 0x7FFF
}
#[inline]
pub fn first_instance(p: &Packet) -> u32 {
    (p[1] >> 33) as u32 & 0x1_FFFF
}
/// Its draw follows from the packet, its chunk and its instances' transforms alone.
#[inline]
pub fn plain(p: &Packet) -> bool {
    p[0] & OF_ITS_OWN == 0 && p[1] & WAY == BATCHED && instances(p) != 0
}
#[inline]
pub fn persistent(p: &Packet) -> bool {
    p[0] & PERSISTENT != 0
}
/// The state the engine binds by the packets' own words is the same: pipeline, material, its group, the fade, the flags.
#[inline]
pub fn same_state(a: &Packet, b: &Packet) -> bool {
    a[0] >> 32 == b[0] >> 32 && a[1] >> 50 == b[1] >> 50
}

/// Why a packet is the engine's to draw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum Why {
    /// Its material has parameters of the object or the chunk.
    Parameters,
    /// Its object has data of its own (it is skinned), or it goes the single draws' way.
    Own,
    /// It is not known that its material's vertex shaders read nothing but the chunk's quantization.
    Contract,
    /// Its chunk is not of the plain kind.
    Chunk,
    /// Too few in a row that differ in the chunk alone.
    Short,
    /// The group's pipeline is not there yet.
    Waiting,
    /// No room.
    Room,
}
pub const WHYS: usize = 7;
#[inline]
fn not_plain(p: &Packet) -> Why {
    if p[1] & WAY != BATCHED {
        Why::Own
    } else {
        Why::Parameters
    }
}

/// What the scene's table knows of a packet's chunk and object.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Found {
    pub slot: u32,
    pub generation: u32,
    /// The chunk's vertex layout: with it the engine finds another pipeline.
    pub layout: u32,
    /// The object's stencil value.
    pub stencil: u8,
    /// Half of a two-sided index list is asked for, and the chunk is one.
    pub half: bool,
    /// 1 and the number of its tree in the span; 0: it is drawn whole. By its tree an instance may be a draw of its own.
    pub tree: u32,
}

/// One draw, as the shader reads it (vg_group_args.hlsl), and one of a group or one of the engine's.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Member {
    /// With `HALF`, `CUT`, `LATE`.
    pub slot: u32,
    /// The first, 17 bits; their count above, or, with `CUT`, the number of the one instance's walk (once.rs). A group of the
    /// frame's instances counts them from its span's first.
    pub instances: u32,
    /// The group in its span; above, the draw's place in the group (16 bits each). With `LATE` the first instance.
    pub place: u32,
    /// Bit 31: the group's last.
    pub generation: u32,
}
/// Half of the index list.
pub const HALF: u32 = 1 << 31;
/// By a walk through the chunk's tree.
pub const CUT: u32 = 1 << 30;
/// In place of a draw of the engine's, with the state it has bound for that.
pub const LATE: u32 = 1 << 29;
/// The GPU may ask whether anybody sees it: every instance has its transform in the table (table.rs), or, with `FRAMES`, among
/// the frame's.
pub const ASKED: u32 = 1 << 28;
pub const FRAMES: u32 = 1 << 27;
pub const LAST: u32 = 1 << 31;
impl Member {
    #[inline]
    pub fn slot(&self) -> u32 {
        self.slot & !(HALF | CUT | LATE | ASKED | FRAMES)
    }
    pub fn first(&self) -> u32 {
        if self.slot & LATE != 0 { self.place } else { self.instances & 0x1_FFFF }
    }
    /// Its instances.
    pub fn count(&self) -> u32 {
        if self.slot & CUT != 0 { 1 } else { self.instances >> 17 }
    }
    pub fn cut(&self) -> Option<u32> {
        (self.slot & CUT != 0).then_some(self.instances >> 17)
    }
    /// The next instance of the same chunk goes with these: false, and it is another draw.
    pub fn take(&mut self, slot: u32, first: u32, n: u32) -> bool {
        let goes = self.slot == slot && slot & CUT == 0 && self.first() + self.count() == first && self.count() + n <= INSTANCES;
        self.instances += if goes { n << 17 } else { 0 };
        goes
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Group {
    /// The packet the engine still gets: it binds the state, and its draw is the group's.
    pub head: Packet,
    pub layout: u32,
    /// Its draws in `Plan::members`.
    pub first: u32,
    pub count: u32,
    /// Its packets in `Plan::taken`.
    pub packets: (u32, u32),
    pub persistent: bool,
}

/// A span and what became of it. `kept` with every group in place of its head is the span, in its order.
#[derive(Default)]
pub struct Plan {
    /// What the engine gets.
    pub kept: Vec<Packet>,
    pub members: Vec<Member>,
    /// The groups' packets, for the engine should one not be drawn.
    pub taken: Vec<Packet>,
    pub groups: Vec<Group>,
    /// Instances out of the frame's table: the first's number there, their count, one after another.
    pub instances: Vec<(u32, u32)>,
    pub instance_count: u32,
    /// The numbers of the walks its draws are made by.
    pub cuts: Vec<u32>,
    /// Packets left with the engine, by `Why`.
    pub why: [u32; WHYS],
}
/// Groups in a span: 16 bits, and a command each needs a count.
const GROUPS: usize = 4096;
/// Instances a draw can have, and a span out of the frame's table.
const INSTANCES: u32 = 0x7FFF;

impl Plan {
    /// `least`: draws a group has at least (1: every draw is a group of its own: the engine prepares all of them, and only
    /// the draw is another, to tell the two apart in what they cost); `room`: draws there is room for. `stays`: why these
    /// packets, of one state, are for the engine alone. `look`: the chunk and object of every packet of such a row, or the
    /// same. `ready`: the group's pipeline can be drawn with; which side of a triangle it draws. `cut`: the walk an instance
    /// of a packet whose chunk has a tree is drawn by, for such a pipeline; None: it is drawn whole.
    pub fn split(
        &mut self,
        packets: &[Packet],
        least: usize,
        room: usize,
        mut stays: impl FnMut(&[Packet]) -> Option<Why>,
        mut look: impl FnMut(&[Packet], &mut Vec<Result<Found, Why>>),
        mut ready: impl FnMut(&Packet, u32) -> Option<i32>,
        mut cut: impl FnMut(&Packet, u32, &Found, i32) -> Option<u32>,
    ) {
        self.kept.clear();
        self.members.clear();
        self.taken.clear();
        self.groups.clear();
        self.instances.clear();
        self.instance_count = 0;
        self.cuts.clear();
        self.why = [0; WHYS];
        let (least, most) = (least.max(1), if least <= 1 { 1 } else { usize::from(u16::MAX) });
        let mut found = Vec::new();
        let mut looked = Vec::new();
        let mut i = 0;
        while i < packets.len() {
            let head = &packets[i];
            let mut end = i + 1;
            if plain(head) {
                while end < packets.len() && plain(&packets[end]) && same_state(head, &packets[end]) {
                    end += 1;
                }
            }
            let why = match plain(head) {
                false => Some(not_plain(head)),
                true if end - i < least => Some(Why::Short),
                true => stays(&packets[i..end]),
            };
            if let Some(why) = why {
                self.why[why as usize] += (end - i) as u32;
                self.kept.extend_from_slice(&packets[i..end]);
                i = end;
                continue;
            }
            // the row is broken where the scene knows of a difference, too
            looked.clear();
            look(&packets[i..end], &mut looked);
            debug_assert_eq!(looked.len(), end - i);
            let begin = i;
            while i < end {
                found.clear();
                let first = looked[i - begin];
                if let Ok(first) = first {
                    found.push(first);
                    while i + found.len() < end && found.len() < most {
                        match looked[i - begin + found.len()] {
                            Ok(f) if f.layout == first.layout && f.stencil == first.stencil => found.push(f),
                            _ => break,
                        }
                    }
                }
                let n = found.len().max(1);
                let row = &packets[i..i + n];
                i += n;
                let persistent = persistent(&row[0]);
                // the draws the engine would make of them, at most
                let draws = 1 + row.windows(2).zip(found.windows(2)).filter(|(p, f)| !joins(&p[0], &p[1], &f[0], &f[1])).count();
                // and the commands it takes at most
                let commands = draws + row.iter().zip(&found).filter(|(_, f)| f.tree != 0).map(|(p, _)| self::instances(p) as usize).sum::<usize>();
                let instances = if persistent { 0 } else { row.iter().map(instances).sum::<u32>() };
                let mut facing = 0;
                let why = match first {
                    Err(why) => Some(why),
                    Ok(_) if draws < least => Some(Why::Short),
                    Ok(_) if self.members.len() + commands > room.min(self.members.len() + usize::from(u16::MAX)) || self.groups.len() == GROUPS || self.instance_count + instances > INSTANCES => Some(Why::Room),
                    Ok(f) => match ready(&row[0], f.layout) {
                        Some(side) => {
                            facing = side;
                            None
                        }
                        None => Some(Why::Waiting),
                    },
                };
                if let Some(why) = why {
                    self.why[why as usize] += n as u32;
                    self.kept.extend_from_slice(row);
                    continue;
                }
                let (group, first) = (self.groups.len() as u32, self.members.len());
                for (p, f) in row.iter().zip(&found) {
                    let n = self::instances(p);
                    let at = if persistent {
                        first_instance(p)
                    } else {
                        self.instances.push((first_instance(p), n));
                        self.instance_count += n;
                        self.instance_count - n
                    };
                    let mut put = |slot: u32, at: u32, n: u32, cut: Option<u32>| {
                        let slot = slot | if cut.is_some() { CUT } else { 0 };
                        if self.members[first..].last_mut().is_some_and(|last| last.take(slot, at, n)) {
                            return;
                        }
                        self.members.push(Member { slot, instances: at | cut.unwrap_or(n) << 17, place: group | ((self.members.len() - first) as u32) << 16, generation: f.generation & !LAST });
                    };
                    if f.tree == 0 {
                        put(f.slot | if f.half { HALF } else { 0 }, at, n, None);
                        continue;
                    }
                    for i in 0..n {
                        let by = cut(p, i, f, facing);
                        self.cuts.extend(by);
                        put(f.slot, at + i, 1, by);
                    }
                }
                if let Some(last) = self.members.last_mut() {
                    last.generation |= LAST;
                }
                self.groups.push(Group {
                    head: row[0],
                    layout: found[0].layout,
                    first: first as u32,
                    count: (self.members.len() - first) as u32,
                    packets: (self.taken.len() as u32, row.len() as u32),
                    persistent,
                });
                self.kept.push(row[0]);
                self.taken.extend_from_slice(row);
            }
        }
    }
    /// What the engine has to draw after all: the packets of the groups `drawn` says no of, but for their heads, which
    /// it has drawn itself.
    pub fn left(&self, drawn: &[bool]) -> Vec<Packet> {
        self.groups
            .iter()
            .enumerate()
            .filter(|(i, _)| !drawn.get(*i).copied().unwrap_or(false))
            .flat_map(|(_, g)| self.packets(g)[1..].iter().copied())
            .collect()
    }
    /// A group's packets.
    pub fn packets(&self, g: &Group) -> &[Packet] {
        &self.taken[g.packets.0 as usize..][..g.packets.1 as usize]
    }
}
/// The second's instances follow the first's in one draw of the same chunk.
fn joins(a: &Packet, b: &Packet, of_a: &Found, of_b: &Found) -> bool {
    of_a.slot == of_b.slot && of_a.half == of_b.half && (!persistent(a) || first_instance(a) + instances(a) == first_instance(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pipeline: u64, chunk: u64, first: u64) -> Packet {
        [PERSISTENT | pipeline << 45 | chunk << 17, BATCHED | first << 33 | 1 << 18 | chunk]
    }
    fn look(p: &Packet) -> Result<Found, Why> {
        Ok(Found { slot: chunk(p) as u32 + 100, generation: 7, ..Default::default() })
    }
    /// A row, one packet after another.
    fn each(look: impl Fn(&Packet) -> Result<Found, Why>) -> impl FnMut(&[Packet], &mut Vec<Result<Found, Why>>) {
        move |row, to| to.extend(row.iter().map(&look))
    }
    /// The span again out of the plan, every group's packets in place of its head.
    fn whole(plan: &Plan) -> Vec<Packet> {
        let mut groups = plan.groups.iter().peekable();
        let mut all = Vec::new();
        for p in &plan.kept {
            match groups.peek() {
                Some(g) if g.head == *p => {
                    all.extend_from_slice(plan.packets(g));
                    groups.next();
                }
                _ => all.push(*p),
            }
        }
        assert!(groups.next().is_none());
        all
    }

    #[test]
    fn a_row_of_one_state_is_one_group_in_order() {
        let span: Vec<_> = (0..5).map(|i| packet(3, 10 + i, 1000 - i)).collect();
        let mut plan = Plan::default();
        plan.split(&span, 4, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!(plan.kept, [span[0]]);
        assert_eq!(plan.groups.len(), 1);
        for (k, m) in plan.members.iter().enumerate() {
            assert_eq!(m.slot, 110 + k as u32);
            assert_eq!((m.instances & 0x1_FFFF, m.instances >> 17), (1000 - k as u32, 1));
            assert_eq!(m.place, (k as u32) << 16);
            assert_eq!(m.generation, 7 | if k == 4 { LAST } else { 0 });
        }
        assert_eq!(whole(&plan), span);
    }

    #[test]
    fn every_difference_in_state_ends_a_group() {
        let base = packet(3, 10, 5);
        // the pipeline, the material's group, a flag, the fade, the half, parameters of its own, the other way of drawing, the
        // object's own data, not persistent, nothing to draw
        let others = [
            [base[0] ^ 1 << 45, base[1]],
            [base[0] ^ 1 << 32, base[1]],
            [base[0] ^ 1 << 62, base[1]],
            [base[0], base[1] ^ 1 << 54],
            [base[0], base[1] ^ 1 << 53],
            [base[0] | 1 << 14, base[1]],
            [base[0] | 1 << 13, base[1]],
            [base[0], base[1] ^ BATCHED],
            [base[0], base[1] | 1 << 50],
            // of the frame's instances, among persistent ones
            [base[0] ^ PERSISTENT, base[1]],
            [base[0], base[1] & !(0x7FFF << 18)],
        ];
        for other in others {
            let span = [packet(3, 1, 1), packet(3, 2, 2), other, packet(3, 4, 4), packet(3, 5, 5)];
            let mut plan = Plan::default();
            plan.split(&span, 2, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
            assert_eq!(plan.groups.len(), 2, "{other:X?}");
            assert_eq!(plan.kept, [span[0], other, span[3]]);
            assert_eq!(whole(&plan), span);
            plan.split(&span, 3, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
            assert_eq!((plan.groups.len(), &plan.kept[..]), (0, &span[..]));
        }
    }

    #[test]
    fn what_the_scene_does_not_know_stays_with_the_engine() {
        let span: Vec<_> = (0..9).map(|i| packet(3, i, i)).collect();
        let mut plan = Plan::default();
        // the fifth is unknown, the last has another stencil value
        plan.split(&span, 2, 100, |_| None, each(|p| if chunk(p) == 4 { Err(Why::Chunk) } else { Ok(Found { stencil: u8::from(chunk(p) == 8), ..look(p)? }) }), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.why[Why::Chunk as usize], plan.why[Why::Short as usize], plan.why.iter().sum::<u32>()), (1, 1, 2));
        assert_eq!(plan.groups.iter().map(|g| (g.first, g.count)).collect::<Vec<_>>(), [(0, 4), (4, 3)]);
        assert_eq!(plan.kept, [span[0], span[4], span[5], span[8]]);
        assert_eq!(whole(&plan), span);
        // another vertex layout is another pipeline
        plan.split(&span, 2, 100, |_| None, each(|p| Ok(Found { layout: u32::from(chunk(p) >= 3), ..look(p)? })), |_, layout| (layout == 1).then_some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.groups[0].count, plan.why[Why::Waiting as usize]), (1, 6, 3));
        assert_eq!(whole(&plan), span);
    }

    #[test]
    fn a_group_of_one_leaves_the_engine_everything() {
        let span: Vec<_> = (0..5).map(|i| packet(3, i, i)).collect();
        let mut plan = Plan::default();
        plan.split(&span, 1, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), &plan.kept[..]), (5, &span[..]));
        assert!(plan.members.iter().all(|m| m.generation & LAST != 0 && m.place >> 16 == 0));
        assert!(plan.left(&[]).is_empty());
    }

    #[test]
    fn instances_that_follow_each_other_are_one_draw() {
        // of the frame: three chunks, the second in three packets of 1, 2 and 3 instances, from anywhere in the table
        let of_frame = |chunk: u64, first: u64, n: u64| -> Packet { [3 << 45 | chunk << 17, BATCHED | first << 33 | n << 18 | chunk] };
        let span = [of_frame(1, 70, 4), of_frame(2, 9, 1), of_frame(2, 500, 2), of_frame(2, 100, 3), of_frame(3, 7, 1)];
        let mut plan = Plan::default();
        plan.split(&span, 3, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!(plan.members.iter().map(|m| (m.slot, m.instances & 0x1_FFFF, m.instances >> 17, m.place >> 16)).collect::<Vec<_>>(), [(101, 0, 4, 0), (102, 4, 6, 1), (103, 10, 1, 2)]);
        assert_eq!((&plan.instances[..], plan.instance_count), (&[(70, 4), (9, 1), (500, 2), (100, 3), (7, 1)][..], 11));
        assert_eq!((plan.groups[0].count, plan.groups[0].packets, plan.groups[0].persistent), (3, (0, 5), false));
        assert_eq!((whole(&plan), plan.left(&[])), (span.to_vec(), span[1..].to_vec()));
        // the engine would make three draws of it: not a group of four
        plan.split(&span, 4, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.instance_count, plan.why[Why::Short as usize]), (0, 0, 5));
        // persistent ones, when they are neighbours in the table
        let span: Vec<_> = [(1, 10), (1, 11), (1, 13), (2, 14)].map(|(c, first)| packet(3, c, first)).into();
        plan.split(&span, 2, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!(plan.members.iter().map(|m| (m.slot, m.instances & 0x1_FFFF, m.instances >> 17)).collect::<Vec<_>>(), [(101, 10, 2), (101, 13, 1), (102, 14, 1)]);
        assert!(plan.instances.is_empty());
    }

    #[test]
    fn by_its_tree_every_instance_is_a_draw() {
        // chunk 2 has a tree: its two packets, of 3 and 2 instances, are 5 commands
        let with = |chunk: u64, first: u64, n: u64| -> Packet { [3 << 45 | chunk << 17 | PERSISTENT, BATCHED | first << 33 | n << 18 | chunk] };
        let span = [with(1, 10, 2), with(2, 20, 3), with(2, 23, 2), with(3, 40, 1), with(3, 41, 1)];
        let mut plan = Plan::default();
        plan.split(&span, 2, 100, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2) * 8, ..look(p)? })), |_, _| Some(-1), |p, i, f, side| {
            assert_eq!((chunk(p), f.tree, side), (2, 8, -1));
            Some(500 + first_instance(p) + i)
        });
        let of = |plan: &Plan| plan.members.iter().map(|m| (m.slot(), m.first(), m.count(), m.cut(), m.place >> 16)).collect::<Vec<_>>();
        assert_eq!(of(&plan), [(101, 10, 2, None, 0), (102, 20, 1, Some(520), 1), (102, 21, 1, Some(521), 2), (102, 22, 1, Some(522), 3), (102, 23, 1, Some(523), 4), (102, 24, 1, Some(524), 5), (103, 40, 2, None, 6)]);
        assert_eq!(plan.cuts, [520, 521, 522, 523, 524]);
        assert_eq!((plan.groups[0].count, plan.members[6].generation & LAST != 0, whole(&plan)), (7, true, span.to_vec()));
        // those that are drawn whole go together where they are neighbours
        plan.split(&span, 2, 100, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2) * 8, ..look(p)? })), |_, _| Some(0), |p, i, _, _| (first_instance(p) + i == 21).then_some(9));
        assert_eq!(of(&plan), [(101, 10, 2, None, 0), (102, 20, 1, None, 1), (102, 21, 1, Some(9), 2), (102, 22, 3, None, 3), (103, 40, 2, None, 4)]);
        assert_eq!((plan.groups[0].count, plan.members[4].generation & LAST != 0, whole(&plan)), (5, true, span.to_vec()));
        plan.split(&span, 2, 100, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2) * 8, ..look(p)? })), |_, _| Some(0), |p, i, _, _| Some(first_instance(p) + i));
        // the engine would make four draws: a group of five they are not, trees or no trees
        plan.split(&span, 5, 100, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2), ..look(p)? })), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.cuts.len(), plan.why[Why::Short as usize]), (0, 0, 5));
        // of the frame's instances, each at its own place behind the others
        let of_frame: Vec<Packet> = span.iter().map(|p| [p[0] ^ PERSISTENT, p[1]]).collect();
        plan.split(&of_frame, 2, 100, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2), ..look(p)? })), |_, _| Some(0), |_, i, _, _| Some(i));
        assert_eq!(plan.members.iter().map(|m| m.instances & 0x1_FFFF).collect::<Vec<_>>(), [0, 2, 3, 4, 5, 6, 7]);
        // no room for the commands
        plan.split(&span, 2, 7, |_| None, each(|p| Ok(Found { tree: u32::from(chunk(p) == 2), ..look(p)? })), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.why[Why::Room as usize]), (0, 5));
    }

    #[test]
    fn no_room_is_no_group() {
        let span: Vec<_> = (0..10).map(|i| packet(3 + i / 5, i, i)).collect();
        let mut plan = Plan::default();
        plan.split(&span, 2, 9, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.members.len()), (1, 5));
        assert_eq!(whole(&plan), span);
        plan.split(&span, 2, 10, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!((plan.groups.len(), plan.members.len()), (2, 10));
    }

    #[test]
    fn a_group_that_was_not_drawn_goes_back_whole() {
        let span: Vec<_> = (0..12).map(|i| packet(3 + i / 4, i, i)).collect();
        let mut plan = Plan::default();
        plan.split(&span, 2, 100, |_| None, each(look), |_, _| Some(0), |_, _, _, _| None);
        assert_eq!(plan.groups.len(), 3);
        // every draw exactly once: the engine's own, the groups', the ones given back
        for drawn in 0..8u32 {
            let drawn: Vec<bool> = (0..3).map(|i| drawn >> i & 1 != 0).collect();
            let mut all = plan.left(&drawn);
            for (g, &d) in plan.groups.iter().zip(&drawn) {
                if d {
                    all.extend_from_slice(plan.packets(g));
                } else {
                    all.push(g.head);
                }
            }
            all.sort_unstable_by_key(|p| chunk(p));
            assert_eq!(all, span);
        }
        assert_eq!(plan.left(&[]).len(), 9);
    }
}
