//! What the builder is given of a chunk and what it makes of it, as it is kept from one start to the next (cache.rs): no
//! address and no number of this process in either.

use super::cache;
use super::table::{Joint, Level};

/// The builder's input for one chunk (tools/virtual_geometry/include/vg_lod_chain.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BuildChunk {
    pub index_offset: u32,
    pub index_count: u32,
    pub stream_offset: [u32; 5],
    pub stream_stride: [u8; 8],
    pub elements: [u8; 160],
    pub quant_scale: [f32; 4],
    pub quant_offset: [f32; 4],
    pub lod_mask: u32,
    pub vertex_factory: u32,
    pub two_sided: u32,
    /// 1 + the chunk of the mesh whose index list this one stands in for; 0: a chunk of the mesh.
    pub replaces: u32,
    pub wanted: u32,
}
/// Where the engine binds a chunk's vertices from, in the mesh's buffer: slots 0..3; a stride of 0: nothing.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Streams {
    pub offset: [u32; 4],
    pub stride: [u32; 4],
}
/// The levels of a chunk as they are made, and kept (cache.rs): no address and no number of this process in them.
#[derive(Default, PartialEq, Debug)]
pub struct Chain {
    pub status: u32,
    pub bounds: [f32; 6],
    pub joints: Vec<Joint>,
    pub levels: Vec<Level>,
    pub indices: Vec<u16>,
}
/// A chunk's tree: `clusters` do not say yet where in the pages they are (`places` does, from the tree's first).
#[derive(Default, PartialEq, Debug)]
pub struct Grown {
    pub status: u32,
    /// Its triangles, the bytes of a vertex in its pages, those of the same chunk in the engine's buffers, roots, rows.
    pub head: [u32; 5],
    pub nodes: Vec<[u32; 8]>,
    pub clusters: Vec<[u32; 12]>,
    pub members: Vec<u32>,
    pub places: Vec<[u32; 2]>,
    pub pages: Vec<u8>,
}
#[derive(PartialEq, Debug)]
pub enum Made {
    Chain(Chain),
    Tree(Grown),
}
impl Made {
    pub fn pack(&self) -> Vec<u8> {
        let mut p = cache::Pack::default();
        match self {
            Made::Chain(c) => {
                p.word(c.status);
                p.list(&c.bounds);
                p.list(&c.joints);
                p.list(&c.levels);
                p.list(&c.indices);
            }
            Made::Tree(t) => {
                p.word(t.status);
                p.list(&t.head);
                p.list(&t.nodes);
                p.list(&t.clusters);
                p.list(&t.members);
                p.list(&t.places);
                p.list(&t.pages);
            }
        }
        p.0
    }
    /// None: it is not what `pack` makes of anything the builder does.
    pub fn unpack(bytes: &[u8], tree: bool) -> Option<Self> {
        let mut u = cache::Unpack(bytes);
        let status = u.word().filter(|s| (1..=3).contains(s))?;
        let made = if tree {
            let t = Grown { status, head: u.list::<u32>()?.try_into().ok()?, nodes: u.list()?, clusters: u.list()?, members: u.list()?, places: u.list()?, pages: u.list()? };
            let sound = t.places.len() == t.clusters.len()
                && t.head[1] != 0
                && t.head[3] > 0
                && t.head[3] <= 32
                && t.clusters.len() <= 4096
                && t.places.iter().zip(&t.clusters).all(|(p, c)| {
                    p[1] <= 256
                        && c[10] < 65536
                        && u64::from(p[0]) + u64::from(p[1]) * u64::from(t.head[1]) + u64::from(c[10]) <= t.pages.len() as u64
                })
                && t.members.iter().all(|m| (*m as usize) < t.clusters.len())
                && t.head[3] as usize <= t.nodes.len()
                && t.nodes.iter().all(|n| {
                    let (from, count) = (n[5] as usize, (n[6] & 0x7FFF_FFFF) as usize);
                    from + count <= if n[6] >> 31 != 0 { t.members.len() } else { t.nodes.len() }
                });
            if status == 1 && (!sound || t.nodes.is_empty() || t.clusters.is_empty() || t.pages.is_empty()) {
                return None;
            }
            Made::Tree(t)
        } else {
            let c = Chain { status, bounds: u.list::<f32>()?.try_into().ok()?, joints: u.list()?, levels: u.list()?, indices: u.list()? };
            if !c.levels.iter().all(|l| l.first as usize + l.count as usize <= c.indices.len()) || (status == 1) != !c.levels.is_empty() {
                return None;
            }
            Made::Chain(c)
        };
        u.over().then_some(made)
    }
}

/// Everything a chunk's levels or tree are made of, and nothing that is another in the next start: its own lists and vertices
/// and those of the chunks it is drawn with, whose outlines it keeps (tools/virtual_geometry/src/vg_chunk.hpp `border_locks`).
/// None: something is not where it is said to be.
pub fn key_of(bytes: &[u8], chunks: &[BuildChunk], streams: &[Streams], which: usize, tree: bool) -> Option<cache::Key> {
    let mut h = cache::Hasher::new(u64::from(tree));
    let own = chunks.get(which)?;
    let mut chunk = |c: &BuildChunk, s: Option<&Streams>| -> Option<()> {
        let list = bytes.get(c.index_offset as usize..(c.index_offset as usize).checked_add(c.index_count as usize * 2)?)?;
        let vertices = list.chunks_exact(2).map(|i| usize::from(u16::from_le_bytes([i[0], i[1]])) + 1).max().unwrap_or(0);
        h.bytes(&c.elements);
        h.bytes(&c.stream_stride);
        c.quant_scale.iter().chain(&c.quant_offset).for_each(|q| h.number(q.to_bits().into()));
        for n in [c.vertex_factory, c.two_sided, u32::from(c.replaces != 0), c.lod_mask & own.lod_mask] {
            h.number(n.into());
        }
        h.bytes(list);
        let mut put = |at: u32, stride: usize| match stride {
            0 => h.number(0),
            // (a stream that is not all there is one the builder refuses)
            n => h.bytes(bytes.get(at as usize..(at as usize + n * vertices).min(bytes.len())).unwrap_or(&[])),
        };
        for (at, stride) in c.stream_offset.iter().zip(c.stream_stride) {
            put(*at, stride.into());
        }
        if let Some(s) = s {
            (0..4).for_each(|i| put(s.offset[i], s.stride[i] as usize));
        }
        Some(())
    };
    chunk(own, streams.get(which).filter(|_| tree))?;
    for (i, c) in chunks.iter().enumerate() {
        if i != which && (c.lod_mask & own.lod_mask != 0 || own.replaces == i as u32 + 1) {
            chunk(c, None)?;
        }
    }
    Some(h.key())
}

/// Of all chunks of a mesh, whose levels are compared: their index lists and first streams, and how those are read.
pub fn mesh_key(bytes: &[u8], chunks: &[BuildChunk]) -> Option<cache::Key> {
    let mut h = cache::Hasher::new(2);
    for c in chunks {
        let list = bytes.get(c.index_offset as usize..(c.index_offset as usize).checked_add(c.index_count as usize * 2)?)?;
        let vertices = list.chunks_exact(2).map(|i| usize::from(u16::from_le_bytes([i[0], i[1]])) + 1).max().unwrap_or(0);
        h.bytes(&c.elements);
        c.quant_scale.iter().chain(&c.quant_offset).for_each(|q| h.number(q.to_bits().into()));
        for n in [c.lod_mask, c.two_sided, u32::from(c.replaces != 0)] {
            h.number(n.into());
        }
        h.bytes(list);
        // (the position's stream is among them)
        for (at, stride) in c.stream_offset.iter().zip(c.stream_stride) {
            h.number(stride.into());
            if stride != 0 {
                h.bytes(bytes.get(*at as usize..(*at as usize + usize::from(stride) * vertices).min(bytes.len())).unwrap_or(&[]));
            }
        }
    }
    Some(h.key())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Made {
        // two rows of a list and one coarser cluster over them
        let mut clusters = vec![[0u32; 12]; 3];
        clusters.iter_mut().for_each(|c| c[10] = 9);
        let nodes = vec![[0, 0, 0, 0, 0, 1, 2, 0], [0, 0, 0, 0, 0, 0, 2 | 1 << 31, 0], [0, 0, 0, 0, 0, 2, 1 | 1 << 31, 0]];
        Made::Tree(Grown { status: 1, head: [6, 24, 500, 1, 2], nodes, clusters, members: vec![0, 1, 2], places: vec![[0, 3], [96, 3], [192, 3]], pages: (0..288).map(|i| i as u8).collect() })
    }
    fn chain() -> Made {
        Made::Chain(Chain { status: 1, bounds: [-1.0, -2.0, -3.0, 1.0, 2.0, 3.0], joints: vec![Joint { joint: 4, center: [1.0, 2.0, 3.0], radius: 0.5 }], levels: vec![Level { first: 0, count: 6, error: 0.01 }, Level { first: 6, count: 3, error: 0.02 }], indices: vec![0, 1, 2, 2, 1, 3, 0, 1, 3] })
    }

    #[test]
    fn what_is_made_is_the_same_when_it_was_kept() {
        for (made, tree) in [(tree(), true), (chain(), false), (Made::Tree(Grown { status: 2, ..Default::default() }), true), (Made::Chain(Chain { status: 3, ..Default::default() }), false)] {
            let packed = made.pack();
            assert_eq!(Made::unpack(&packed, tree).as_ref(), Some(&made));
            // cut short anywhere, or with more behind it, it is nothing
            assert!((0..packed.len()).all(|n| Made::unpack(&packed[..n], tree).is_none()));
            assert!(Made::unpack(&[&packed[..], &[0]].concat(), tree).is_none());
        }
    }
    #[test]
    fn what_the_gpu_could_not_walk_is_not_taken() {
        type Spoil = fn(&mut Grown);
        let spoils: [Spoil; 7] = [|t| t.members[1] = 3, |t| t.nodes[0][5] = 2, |t| t.nodes[1][6] = 4 | 1 << 31, |t| t.places[2][0] = 280, |t| t.head[3] = 4, |t| { t.places.pop(); }, |t| t.pages.clear()];
        for spoil in spoils {
            let Made::Tree(mut t) = tree() else { unreachable!() };
            spoil(&mut t);
            assert!(Made::unpack(&Made::Tree(t).pack(), true).is_none());
        }
        let Made::Chain(mut c) = chain() else { unreachable!() };
        c.levels[1].count = 4;
        assert!(Made::unpack(&Made::Chain(c).pack(), false).is_none());
    }

    /// A buffer with three chunks of a triangle each: positions of 8 bytes, then the lists.
    fn mesh() -> (Vec<u8>, Vec<BuildChunk>, Vec<Streams>) {
        let mut bytes: Vec<u8> = (0..9 * 8).map(|i| (i * 7) as u8).collect();
        let lists = bytes.len();
        (0..3).for_each(|_| bytes.extend([0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes())));
        let chunk = |k: usize| BuildChunk {
            index_offset: (lists + k * 6) as u32,
            index_count: 3,
            stream_offset: [k as u32 * 24, 0, 0, 0, 0],
            stream_stride: [8, 0, 0, 0, 0, 0, 0, 0],
            elements: core::array::from_fn(|i| [13u8, 1, 0, 0, 0].get(i).copied().unwrap_or(0)),
            quant_scale: [1.0; 4],
            quant_offset: [0.0; 4],
            lod_mask: if k == 2 { 2 } else { 1 },
            vertex_factory: 1,
            two_sided: 0,
            replaces: 0,
            wanted: 0,
        };
        let streams = (0..3).map(|k| Streams { offset: [k * 24, 0, 0, 0], stride: [8, 0, 0, 0] }).collect();
        (bytes, (0..3).map(chunk).collect(), streams)
    }
    #[test]
    fn a_key_is_the_content_and_not_where_it_lies() {
        let (bytes, chunks, streams) = mesh();
        let key = |b: &[u8], c: &[BuildChunk], s: &[Streams]| key_of(b, c, s, 0, true).unwrap();
        let was = key(&bytes, &chunks, &streams);
        assert_ne!(was, key_of(&bytes, &chunks, &streams, 0, false).unwrap());
        // all of it somewhere else, and another chunk asked for with it
        let moved: Vec<u8> = [&[0xAA; 32][..], &bytes].concat();
        let (_, mut c, mut s) = mesh();
        c.iter_mut().for_each(|c| (c.index_offset, c.stream_offset[0], c.wanted) = (c.index_offset + 32, c.stream_offset[0] + 32, 1));
        s.iter_mut().for_each(|s| s.offset[0] += 32);
        assert_eq!(was, key(&moved, &c, &s));
        // its own vertices, its neighbour's of the same LOD; those of another LOD it does not touch
        for (at, same) in [(3, false), (24 + 3, false), (48 + 3, true)] {
            let mut b = bytes.clone();
            b[at] ^= 1;
            assert_eq!(was == key(&b, &chunks, &streams), same, "byte {at}");
        }
        type Other = fn(&mut BuildChunk);
        let others: [Other; 5] = [|c| c.quant_scale[1] = 2.0, |c| c.vertex_factory = 2, |c| c.two_sided = 1, |c| c.elements[1] = 2, |c| c.lod_mask = 3];
        for other in others {
            let (_, mut c, _) = mesh();
            other(&mut c[0]);
            assert_ne!(was, key(&bytes, &c, &streams));
        }
        // a list that is not there
        let (_, mut c, _) = mesh();
        c[0].index_offset = 1 << 20;
        assert!(key_of(&bytes, &c, &streams, 0, true).is_none());
    }

    #[test]
    fn corrupt_tree_cache_headers_are_rejected() {
        let valid = |head: [u32; 5]| {
            Made::Tree(Grown {
                status: 1,
                head,
                nodes: vec![[0; 8]],
                clusters: vec![[0; 12]],
                members: vec![0],
                places: vec![[0, 1]],
                pages: vec![0; 16],
            })
        };
        assert!(Made::unpack(&valid([1, 12, 12, 1, 1]).pack(), true).is_some());
        for bad_head in [
            [1, 0, 12, 1, 1],  // vertex_bytes == 0
            [1, 12, 12, 0, 1], // roots == 0
            [1, 12, 12, 33, 1], // roots > 32
        ] {
            assert!(Made::unpack(&valid(bad_head).pack(), true).is_none(), "head={bad_head:?} must be rejected");
        }
    }
}
