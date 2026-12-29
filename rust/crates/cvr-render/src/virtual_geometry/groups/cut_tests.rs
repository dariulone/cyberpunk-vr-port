//! vg_group_cut.hlsl and vg_group_cut_copy.hlsl on the software device, over a tree the builder made
//! (tests/data/torus.vgtree, `vg_tree_tests --write`): what is drawn of it is held against every triangle and every cluster
//! looked at one by one here.

use super::gpu::{self, tests::Rig, Gpu, COMMAND_BYTES, CUTS_AT};
use super::plan::{Member, LAST};
use super::*;
use crate::virtual_geometry::lod::{engine::Placed, tests as lod_tests};
use crate::virtual_geometry::pages;
use core::mem::ManuallyDrop;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

const UNITS: f64 = 131_072.0;

/// The tree as the file has it: nodes, roots, clusters, members, indices, then the lists.
struct Torus {
    head: [usize; 5],
    nodes: Vec<[u32; 8]>,
    clusters: Vec<[u32; 12]>,
    members: Vec<u32>,
    indices: Vec<u16>,
    points: Vec<[f32; 3]>,
    rows: usize,
}
fn torus() -> Torus {
    let bytes: &[u8] = include_bytes!("../../../tests/data/torus.vgtree");
    let words: Vec<u32> = bytes.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
    let head: [usize; 5] = core::array::from_fn(|i| words[i] as usize);
    let [nodes, _, clusters, members, indices] = head;
    let (a, b) = (5 + nodes * 8, 5 + nodes * 8 + clusters * 12);
    let shorts = |from: usize| bytes[from * 4..].chunks_exact(2).map(|b| u16::from_le_bytes(b.try_into().unwrap()));
    let all: Vec<u16> = shorts(b + members).take(indices).collect();
    // the points lie behind the indices, at a whole word
    let points = b + members + indices.div_ceil(2);
    Torus {
        head,
        nodes: words[5..a].chunks_exact(8).map(|c| c.try_into().unwrap()).collect(),
        clusters: words[a..b].chunks_exact(12).map(|c| c.try_into().unwrap()).collect(),
        members: words[b..b + members].to_vec(),
        indices: all,
        points: words[points..].chunks_exact(3).map(|p| core::array::from_fn(|i| f32::from_bits(p[i]))).collect(),
        rows: words[a..b].chunks_exact(12).filter(|c| f32::from_bits(c[8]) < 0.0).count(),
    }
}
impl Torus {
    /// The chunk's own list.
    fn own(&self) -> &[u16] {
        &self.indices[..self.clusters[..self.rows].iter().map(|c| c[10] as usize).sum()]
    }
    fn cluster(&self, i: usize) -> &[u16] {
        &self.indices[self.clusters[i][9] as usize..][..self.clusters[i][10] as usize]
    }
}

/// A vertex of the pages here: its number in the mesh, twice in the first stream (once with every bit turned) and three times
/// as large in the third. (The second and the fourth are not there.)
const VERTEX: usize = 12;
const STREAMS: [[u32; 4]; 4] = [[1, 0, 100, 8], [0; 4], [3, 0, 100, 4], [0; 4]];
/// The pool with the tree, `at` bytes into it, and its pages in the file.
unsafe fn pool(device: &ID3D12Device, t: &Torus, at: usize) -> (ID3D12Resource, super::super::lod::table::Tree, pages::Place) {
    // as vg_hierarchy.cpp puts them there, in another order
    let (mut data, mut places) = (Vec::<u8>::new(), Vec::new());
    for c in 0..t.clusters.len() {
        let mut own: Vec<u16> = Vec::new();
        let local: Vec<u8> = t.cluster(c).iter().map(|i| own.iter().position(|o| o == i).unwrap_or_else(|| { own.push(*i); own.len() - 1 }) as u8).collect();
        let need = own.len() * VERTEX + local.len();
        let mut begin = data.len().next_multiple_of(VERTEX);
        if begin / pages::PAGE != (begin + need - 1) / pages::PAGE {
            begin = begin.next_multiple_of(pages::PAGE).next_multiple_of(VERTEX);
        }
        data.resize(begin, 0xAB);
        for i in own.iter().map(|i| u32::from(*i)) {
            data.extend([i, !i, i * 3].iter().flat_map(|w| w.to_le_bytes()));
        }
        data.extend(local);
        data.resize(data.len().next_multiple_of(4), 0xCD);
        places.push((begin as u32, own.len() as u32));
    }
    let place = pages::put(&data, 0).unwrap();
    let mut clusters = t.clusters.clone();
    clusters.iter_mut().zip(places).for_each(|(c, (at, n))| super::super::lod::table::put_in_pages(c, place.at + at, n));
    let mut bytes = vec![0xEEu8; at];
    let mut put = |words: Vec<u8>| {
        let from = bytes.len() as u32;
        bytes.extend(words);
        bytes.resize(bytes.len().next_multiple_of(4), 0xEE);
        from
    };
    let words = |w: &[u32]| w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let tree = super::super::lod::table::Tree {
        nodes: put(words(t.nodes.as_flattened())),
        clusters: put(words(clusters.as_flattened())),
        members: put(words(&t.members)),
        pages: place.at,
        vertex: VERTEX as u32,
        roots: t.head[1] as u32,
        cluster_count: t.head[2] as u32,
        rows: t.rows as u32,
        ..Default::default()
    }
    .measured(&t.nodes, &t.clusters);
    let pool = gpu::buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes.len(), D3D12_RESOURCE_FLAG_NONE, windows::core::w!("pool")).unwrap();
    let mut data: *mut c_void = core::ptr::null_mut();
    pool.Map(0, None, Some(&mut data)).unwrap();
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
    (pool, tree, place)
}
/// All of its pages are in video memory.
unsafe fn there(rig: &mut Rig, place: &pages::Place) {
    let step = rig.gpu.trees.as_mut().unwrap().paging.residency.fill(place.pages());
    load(rig, &step);
}
unsafe fn load(rig: &Rig, step: &pages::Step) {
    let device = &rig.gpu.device;
    let upload = gpu::buffer(device, D3D12_HEAP_TYPE_UPLOAD, pages::upload_bytes(step), D3D12_RESOURCE_FLAG_NONE, windows::core::w!("pages")).unwrap();
    let mut data: *mut c_void = core::ptr::null_mut();
    upload.Map(0, None, Some(&mut data)).unwrap();
    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
    let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
    let paging = &rig.gpu.trees.as_ref().unwrap().paging;
    paging.record(&list, step, &upload, data.cast(), &mut 0);
    list.Close().unwrap();
    paging.map(rig.queue.as_raw(), step);
    rig.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
    rig.wait();
}

/// An instance: its axes' columns, and its place in metres.
#[derive(Clone, Copy)]
struct Put {
    axes: [[f32; 3]; 3],
    at: [f64; 3],
}
impl Put {
    fn turned(turn: f32, scale: [f32; 3], at: [f64; 3]) -> Put {
        let (s, c) = turn.sin_cos();
        Put { axes: [[c * scale[0], s * scale[0], 0.0], [-s * scale[1], c * scale[1], 0.0], [0.0, 0.0, scale[2]]], at }
    }
    /// The second axis leans towards the first and the third towards both: no turning and stretching comes to this.
    fn leaning(turn: f32, scale: [f32; 3], lean: f32, at: [f64; 3]) -> Put {
        let mut p = Put::turned(turn, scale, at);
        for k in 0..3 {
            p.axes[1][k] += lean * p.axes[0][k];
            p.axes[2][k] += lean * (p.axes[1][k] - p.axes[0][k]);
        }
        p
    }
    fn words(&self) -> [u32; 12] {
        core::array::from_fn(|i| if i % 4 == 3 { ((self.at[i / 4] * UNITS).round() as i32) as u32 } else { self.axes[i % 4][i / 4].to_bits() })
    }
    fn point(&self, p: &[f32; 3]) -> [f64; 3] {
        core::array::from_fn(|r| (0..3).map(|k| f64::from(self.axes[k][r]) * f64::from(p[k])).sum::<f64>() + self.at[r])
    }
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// What the GPU leaves of each instance, and its counters; also what the commands of two passes say of its index list.
unsafe fn walk(rig: &mut Rig, tree: &super::super::lod::table::Tree, own: &[u16], seen: Seen, puts: &[Put], flags: u32, depth: Option<&gpu::Depth>) -> (Vec<Vec<u32>>, [u32; gpu::CUTS]) {
    scene::forget();
    scene::take_dirty();
    let whole = own.len() as u32;
    let placed = Placed { vertices: STREAMS, indices: [5, 0, 7, 57], count: whole, ..Default::default() };
    let (slot, generation) = scene::put(placed);
    let output = rig.gpu.trees.as_ref().unwrap().output.clone();
    let n = puts.len() as u32;
    let books = once::tests::fresh(&seen);
    let depth = depth.map(|d| gpu::Depth { frame: books.own, ..d.clone() });
    let numbers: Vec<u32> = puts.iter().map(|p| {
        let job = Job {
            transform: p.words(),
            nodes: tree.nodes,
            clusters: tree.clusters,
            members: tree.members,
            pages: tree.pages,
            vertex: tree.vertex,
            roots: tree.roots,
            cluster_count: tree.cluster_count,
            stretch: lod::stretch(&p.axes),
            flags,
            whole,
            ..Default::default()
        };
        match once::book(books.own, true).unwrap().decide(&once::Key { slot, generation, transform: p.words() }, || Some(job)) {
            Decision::Cut(c) => c,
            Decision::Whole => panic!("no room"),
        }
    }).collect();
    // two passes: each has its commands, and one walk made them both
    let item = |commands: u32| {
        let members = numbers.iter().enumerate().map(|(i, c)| Member { slot: slot | plan::CUT, instances: i as u32 | c << 17, place: (i as u32) << 16, generation: generation | if i as u32 == n - 1 { LAST } else { 0 } }).collect();
        // (no ranges of the room's: never given back)
        ManuallyDrop::new(Arc::new(Item { members, commands: (commands, n), counts: (commands / 100, 1), instances: (0, 0), cuts: Cuts { numbers: numbers.clone(), books, trees: Vec::new() }, asks: Default::default() }))
    };
    let (first, second) = (item(3), item(103));
    let words = COMMAND_BYTES as usize / 4;
    let made = |rig: &Rig, at: u32| rig.read(&rig.gpu.commands, (at + n) as usize * COMMAND_BYTES as usize)[at as usize * words..].to_vec();
    assert_eq!(rig.gpu.submit(rig.queue.as_raw(), gpu::tests::execute, core::slice::from_ref(&*first), depth.as_ref(), false), gpu::Made::ByTheGpu);
    rig.wait();
    let (commands, results) = (made(rig, 3), rig.read(&rig.gpu.results.clone(), once::CUTS * 32));
    let (_, totals) = rig.gpu.harvest();
    assert_eq!(rig.gpu.submit(rig.queue.as_raw(), gpu::tests::execute, core::slice::from_ref(&*second), depth.as_ref(), false), gpu::Made::ByTheGpu);
    rig.wait();
    let (_, again) = rig.gpu.harvest();
    assert_eq!(commands, made(rig, 103), "every pass draws an instance by the same list");
    assert_eq!(totals.unwrap()[CUTS_AT..][..gpu::CUTS], again.unwrap()[CUTS_AT..][..gpu::CUTS], "and walks through no tree again");
    // what the draws have less than their chunks is what is counted for it, in either pass
    let less: u32 = (0..n as usize).map(|i| (whole - commands[i * words + 22]) / 3).sum();
    assert_eq!(again.unwrap()[gpu::SPARED_AT] - totals.unwrap()[gpu::SPARED_AT], less, "triangles spared");
    let (from, room) = once::room(once::book_of(numbers[0]));
    let lists = rig.read(&output, (from + room) as usize * 4);
    let stored = rig.gpu.trees.as_ref().unwrap().paging.pages.clone();
    let vertices = rig.read(&stored, pages::high() as usize * pages::PAGE);
    let mut rooms = Vec::new();
    let drawn = numbers.iter().enumerate().map(|(i, cut)| {
        let c = &commands[i * words..][..words];
        assert_eq!(c[23], 1);
        let r = &results[*cut as usize * 8..][..8];
        // where all of it is
        let far = |p: &[f32; 3]| -> f64 {
            let w = puts[i].point(p);
            (0..3).map(|k| (w[k] - f64::from(r[4 + k] as i32) / UNITS).powi(2)).sum::<f64>().sqrt()
        };
        assert!(flags & JOB_WHOLE != 0 || far(&tree.center) < 1e-3 && f64::from(f32::from_bits(r[7])) >= f64::from(tree.radius * lod::stretch(&puts[i].axes)) * 0.9999);
        if r[3] != 0 && c[22] != 0 {
            assert_eq!((c[18..22].to_vec(), c[22]), (vec![5, 0, 7, 57], whole), "the chunk's own list");
            assert_eq!(c[2..18], *STREAMS.as_flattened(), "and its own vertices");
            return list(own);
        }
        if c[22] == 0 {
            return Vec::new(); // (nothing of it is left, or all of it is out of view: that is asked by every pass)
        }
        let at = output.GetGPUVirtualAddress() + u64::from(r[0]) * 4;
        assert_eq!((c[18], c[19]), (at as u32, (at >> 32) as u32));
        assert_eq!((c[20], c[21], c[22]), (c[22].max(1) * 4, 42, r[1]), "bytes, format");
        for (s, off) in [(0, 0), (2, 8)] {
            let at = stored.GetGPUVirtualAddress() + u64::from(tree.pages) + off;
            let all = (pages::PAGES * pages::PAGE) as u32 - tree.pages - off as u32;
            assert_eq!(c[2 + s * 4..][..4], [at as u32, (at >> 32) as u32, all, VERTEX as u32], "stream {s}");
        }
        assert_eq!((&c[6..10], &c[14..18]), (&[0; 4][..], &[0; 4][..]));
        assert!(r[0] >= from && r[0] + r[1] <= from + room);
        rooms.push((r[0], r[1]));
        // which of the mesh's vertices the draw gets, out of every stream
        (r[0]..r[0] + r[1]).map(|i| {
            let v = &vertices[tree.pages as usize / 4 + lists[i as usize] as usize * (VERTEX / 4)..][..VERTEX / 4];
            assert_eq!(v[1..], [!v[0], v[0].wrapping_mul(3)]);
            v[0]
        }).collect()
    });
    let drawn = drawn.collect();
    rooms.sort_unstable();
    assert!(rooms.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "no two lists have an index in common");
    (drawn, totals.unwrap()[CUTS_AT..][..gpu::CUTS].try_into().unwrap())
}
fn list(of: &[u16]) -> Vec<u32> {
    of.iter().map(|i| u32::from(*i)).collect()
}
fn triangles(of: &[u32]) -> std::collections::HashSet<[u32; 3]> {
    of.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect()
}

/// The triangles of the chunk an eye sees: some of it inside every plane, and, with `facing`, its counterclockwise side
/// (or, where that is -1, its other one) towards that eye.
fn must_be_drawn(t: &Torus, put: &Put, seen: &Seen, facing: f64) -> std::collections::HashSet<[u32; 3]> {
    let origin = seen.origin.map(|o| f64::from(o) / UNITS);
    let points: Vec<[f64; 3]> = t.points.iter().map(|p| put.point(p)).map(|p| core::array::from_fn(|i| p[i] - origin[i])).collect();
    let mut set = std::collections::HashSet::new();
    for tri in t.own().chunks_exact(3) {
        let p: [[f64; 3]; 3] = core::array::from_fn(|i| points[tri[i] as usize]);
        let sub = |a: [f64; 3], b: [f64; 3]| -> [f64; 3] { core::array::from_fn(|i| a[i] - b[i]) };
        let (u, v) = (sub(p[1], p[0]), sub(p[2], p[0]));
        let normal = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        for e in 0..2 {
            let inside = p.iter().any(|p| seen.planes[e].iter().all(|q| dot(*p, [0, 1, 2].map(|i| f64::from(q[i]))) + f64::from(q[3]) > 1e-5));
            let eye = [0, 1, 2].map(|i| f64::from(seen.eyes[e][i]));
            if inside && (facing == 0.0 || facing * dot(normal, sub(eye, p[0])) > 1e-9) {
                set.insert([u32::from(tri[0]), u32::from(tri[1]), u32::from(tri[2])]);
            }
        }
    }
    set
}

#[test]
fn a_walk_leaves_what_an_eye_sees() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let t = torus();
        let own = t.own().len() as u32;
        assert!(t.rows > 32 && t.head[2] > t.rows, "{} rows, {} clusters", t.rows, t.head[2]);
        let (pool, tree, place) = pool(&rig.gpu.device, &t, 64);
        assert!(rig.gpu.trees(&pool).is_some());
        there(&mut rig, &place);
        // in front of both eyes, at the view's side, behind, right around the eyes, mirrored, and much stretched
        let puts = [
            Put::turned(0.3, [0.2; 3], [0.0, 3.0, 0.0]),
            Put::turned(1.0, [0.2; 3], [2.0, 3.0, 0.2]),
            Put::turned(0.0, [0.2; 3], [0.0, -5.0, 0.0]),
            Put::turned(0.7, [0.3; 3], [0.0, 0.0, 0.0]),
            Put::turned(0.7, [-0.2, 0.2, 0.2], [-0.4, 3.0, -0.4]),
            Put::turned(2.0, [0.08, 0.6, 0.25], [-1.0, 4.0, 0.5]),
        ];
        let seen = |how| lod_tests::seen(0.2, -0.1, 1000.0, how);

        // nothing is asked: the chunk's own list, in its order
        let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen(0), &puts, 0, None);
        assert!(drawn.iter().all(|d| *d == list(t.own())));
        assert_eq!((totals[0], totals[9], totals[10], totals[12], totals[14]), (6, 0, own * 2, own * 2, t.rows as u32 * 6));

        // outside of both views
        let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen(IN_VIEW), &puts, 0, None);
        for (p, d) in puts.iter().zip(&drawn) {
            let missing: Vec<_> = must_be_drawn(&t, p, &seen(0), 0.0).difference(&triangles(d)).copied().collect();
            assert!(missing.is_empty(), "{} triangles in view are not drawn", missing.len());
        }
        assert_eq!((drawn[0].len() as u32, drawn[2].len()), (own, 0));
        assert!(drawn[1].len() as u32 > 0 && (drawn[1].len() as u32) < own, "{:?} of {own}; in view {:?}; {totals:?}", drawn.iter().map(Vec::len).collect::<Vec<_>>(), puts.iter().map(|p| must_be_drawn(&t, p, &seen(0), 0.0).len() * 3).collect::<Vec<_>>());
        assert!(totals[2] + totals[4] > 0, "something was left out: {totals:?}");

        // and turned away from both eyes; whichever side the pipeline draws, and with both nothing is
        let mut away = 0;
        for (flags, side) in [(0, 1.0), (JOB_OTHER_SIDE, -1.0), (JOB_BOTH_SIDES, 0.0)] {
            let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen(IN_VIEW | FACING), &puts, flags, None);
            let mut less = 0;
            for (i, (p, d)) in puts.iter().zip(&drawn).enumerate() {
                let must = must_be_drawn(&t, p, &seen(0), side);
                assert_eq!(must.difference(&triangles(d)).count(), 0, "instance {i}, side {side}");
                assert!(must.len() > 100 || i == 2, "instance {i} shows {}", must.len());
                // (the check would tell: the other side's triangles are not all there)
                less += usize::from(must_be_drawn(&t, p, &seen(0), -side).difference(&triangles(d)).count() > 0);
            }
            // (they are counted since the start)
            let now = totals[5] - core::mem::replace(&mut away, totals[5]);
            assert!(if side == 0.0 { now == 0 } else { now > 0 && less >= 3 }, "side {side}: {less} of the instances, {now} clusters; {totals:?}");
        }

        // a transform nothing can be asked of
        let (drawn, _) = walk(&mut rig, &tree, t.own(), seen(7), &puts, JOB_WHOLE, None);
        assert!(drawn.iter().all(|d| *d == list(t.own())));
        scene::forget();
        scene::take_dirty();
    }
}

/// The pages as they come and go, with the walks of the shader itself: a pool of four pages, two trees of five, three of which are drawn.
/// Every picture is whole; what is asked for comes, is drawn from, loses its place to the other tree, and comes again.
#[test]
fn a_walk_that_misses_a_page_draws_the_chunk_whole_until_it_came() {
    use pages::{CyberpunkVR_VirtualGeometryPages, CyberpunkVR_VirtualGeometryPoolPages, Place, N_AGAIN, N_EVICTED, N_PUBLISHED, N_READ, N_THERE};
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let _pages = pages::tests::alone();
        CyberpunkVR_VirtualGeometryPoolPages.store(4, Relaxed);
        let mut rig = Rig::new();
        let one = many(&torus(), 2, 0.0);
        let (first, tree_a, place_a) = pool(&rig.gpu.device, &one, 0);
        // the other tree is in the same pool of trees
        let (second, tree_b, place_b) = pool(&rig.gpu.device, &one, first.GetDesc().Width as usize);
        {
            let (mut a, mut b): (*mut c_void, *mut c_void) = (core::ptr::null_mut(), core::ptr::null_mut());
            first.Map(0, None, Some(&mut a)).unwrap();
            second.Map(0, None, Some(&mut b)).unwrap();
            core::ptr::copy_nonoverlapping(a.cast::<u8>(), b.cast::<u8>(), first.GetDesc().Width as usize);
        }
        assert!(rig.gpu.trees(&second).is_some());
        let n = |p: &Place| p.pages().count();
        println!("pages of the trees: {:?} {:?}", place_a.pages(), place_b.pages());
        assert_eq!((n(&place_a), n(&place_b)), (5, 5));
        let count = |what: usize| CyberpunkVR_VirtualGeometryPages[what].load(Relaxed);
        // most of it from its side: nearly every page has a cluster that is drawn
        let put = [Put::turned(0.3, [0.2; 3], [0.0, 3.0, 0.0])];
        let seen = lod_tests::seen(0.0, 0.0, 1000.0, IN_VIEW | FACING);
        let must = triangles_must(&one, &put[0], &seen);
        let before = [N_PUBLISHED, N_EVICTED, N_AGAIN, N_READ].map(count);
        let mut run = |tree: &super::super::lod::table::Tree| -> usize {
            // frames until it is drawn from its pages
            for frame in 0..400 {
                let (drawn, totals) = walk(&mut rig, tree, one.own(), seen, &put, 0, None);
                let is = triangles(&drawn[0]);
                assert_eq!(must.difference(&is).count(), 0, "frame {frame}: something is missing");
                let whole = drawn[0].len() == one.own().len();
                if !whole {
                    assert!(totals[17] > 0 && (totals[18] as usize) > drawn[0].len());
                    return frame;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            panic!("its pages never came: {:?}", CyberpunkVR_VirtualGeometryPages.iter().map(|c| c.load(Relaxed)).collect::<Vec<_>>());
        };
        let frames = [run(&tree_a), run(&tree_b), run(&tree_a), run(&tree_a)];
        let after = [N_PUBLISHED, N_EVICTED, N_AGAIN, N_READ].map(count);
        let new: [u64; 4] = core::array::from_fn(|i| after[i] - before[i]);
        println!("whole for {frames:?} frames; published, evicted, of them again, read: {new:?}; {} there", count(N_THERE));
        assert!(frames[..3].iter().all(|f| *f > 0) && frames[3] == 0, "{frames:?}");
        assert!(new[1] > 0 && new[2] > 0 && count(N_THERE) <= 4, "{new:?}");
        CyberpunkVR_VirtualGeometryPoolPages.store(0, Relaxed);
        scene::forget();
        scene::take_dirty();
    }
}
fn triangles_must(t: &Torus, put: &Put, seen: &Seen) -> std::collections::HashSet<[u32; 3]> {
    must_be_drawn(t, put, seen, 1.0)
}

/// vg_group_cut.hlsl `over`, for the reference.
fn over(seen: &Seen, put: &Put, sphere: &[u32], error: f32, stretch: f32) -> bool {
    if !(0.0..=3.3e38).contains(&error) {
        return error >= 0.0;
    }
    let c: [f32; 3] = core::array::from_fn(|i| f32::from_bits(sphere[i]));
    let radius = f32::from_bits(sphere[3]) * stretch;
    let to: [f32; 3] = core::array::from_fn(|r| {
        (0..3).map(|k| put.axes[k][r] * c[k]).sum::<f32>() + (((put.at[r] * UNITS).round() as i32) - seen.held[r]) as f32 / UNITS as f32
    });
    let lens = lod::lens::Lens {
        axes: core::array::from_fn(|a| core::array::from_fn(|k| seen.axes[a][k])),
        side: [seen.axes[0][3], seen.axes[1][3]],
        slack: seen.slack,
        turn: seen.eyes[0][3],
        per_metre: seen.axes[2][3],
    };
    !(error * stretch <= lens.allowed(&lens.extent(&to, radius, |_| radius), 0.0) * beside(seen, &to, radius))
}
fn beside(seen: &Seen, to: &[f32; 3], radius: f32) -> f32 {
    if seen.how & GAZE == 0 {
        return 1.0;
    }
    let (along, away) = ((0..3).map(|i| seen.gaze[i] * to[i]).sum::<f32>(), (0..3).map(|i| to[i] * to[i]).sum::<f32>().sqrt());
    1.0 + [0.9397f32, 0.8660, 0.7660].iter().filter(|c| along - **c * away + (1.0 + **c) * (radius + seen.slack) < 0.0).count() as f32
}

#[test]
fn a_walk_takes_the_detail_every_cluster_alone_would() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let t = torus();
        let own = t.own().len() as u32;
        let (pool, tree, place) = pool(&rig.gpu.device, &t, 4096);
        assert!(rig.gpu.trees(&pool).is_some());
        there(&mut rig, &place);
        let puts: Vec<Put> = (0..24).map(|i| Put::turned(i as f32 * 0.7, [1.0 + i as f32 * 0.05; 3], [i as f64 * 0.3 - 3.0, 2.0 + 6.0 * i as f64, (i % 5) as f64 * 0.4])).collect();
        // looked at evenly; looked at to the left; and to the right: errors are larger where nobody looks
        let even = lod_tests::seen(0.0, 0.0, 250.0, ERRORS);
        let look = |x: f32| Seen { how: ERRORS | GAZE, gaze: [x, (1.0 - x * x).sqrt(), 0.0, 1.0], ..even };
        let (mut triangles_of, mut direct) = (Vec::new(), 0);
        for seen in [even, look(-0.8), look(0.8)] {
        let before = triangles_of.len();
        let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen, &puts, 0, None);
        triangles_of.push(drawn.iter().map(Vec::len).collect::<Vec<_>>());
        let (mut coarse, mut between) = (0, 0);
        for (i, (p, d)) in puts.iter().zip(&drawn).enumerate() {
            let stretch = lod::stretch(&p.axes);
            // what the processor leaves whole without a walk is what a walk would leave whole
            let m = Measure::of(&tree, &p.words(), &seen).unwrap();
            assert!(m.coarser || *d == list(t.own()), "instance {i}: a walk finds something coarser");
            direct += usize::from(!m.coarser);
            let mut is = vec![false; t.head[2]];
            for n in t.nodes.iter().filter(|n| n[6] >> 31 != 0 && over(&seen, p, &n[..4], f32::from_bits(n[4]), stretch)) {
                for &k in &t.members[n[5] as usize..][..(n[6] & 0x7FFF_FFFF) as usize] {
                    let c = &t.clusters[k as usize];
                    is[k as usize] |= !over(&seen, p, &c[4..8], f32::from_bits(c[8]), stretch);
                }
            }
            let want: Vec<u32> = is.iter().enumerate().filter(|(_, is)| **is).flat_map(|(k, _)| list(t.cluster(k))).collect();
            assert_eq!(*d, want, "instance {i}");
            // what is made of a group is not wanted finer unless the group is: no two details in one place
            for c in t.clusters[t.rows..].iter().filter(|c| over(&seen, p, &c[4..8], f32::from_bits(c[8]), stretch)) {
                let k = (c.as_ptr() as usize - t.clusters.as_ptr() as usize) / 48;
                let g = t.nodes.iter().find(|n| n[6] >> 31 != 0 && t.members[n[5] as usize..][..(n[6] & 0x7FFF_FFFF) as usize].contains(&(k as u32))).unwrap();
                assert!(over(&seen, p, &g[..4], f32::from_bits(g[4]), stretch), "instance {i}, cluster {k}");
            }
            coarse += usize::from((want.len() as u32) < own);
            between += usize::from(is[..t.rows].iter().any(|r| *r) && is[t.rows..].iter().any(|r| *r));
        }
        assert!(coarse > 5 && between > 0, "{coarse} coarser, {between} of more than one detail: {totals:?}");
        // the whole tree is not looked at for the far ones (counted since the start)
        assert!(totals[1] < 24 * t.head[0] as u32 * (before as u32 + 1), "{totals:?}");
        }
        assert!((1..40).contains(&direct), "{direct} of 72 instances are too near for anything coarser");
        let sum = |k: usize| triangles_of[k].iter().sum::<usize>();
        assert!(sum(1) < sum(0) && sum(2) < sum(0) && triangles_of[1] != triangles_of[2], "{} evenly, {} and {} to the sides", sum(0), sum(1), sum(2));
        scene::forget();
        scene::take_dirty();
    }
}

/// One tree of `copies` of the torus side by side along the x axis, `step` apart, the first at the origin: every level of
/// detail under one root of its own over all the copies.
fn many(t: &Torus, copies: usize, step: f32) -> Torus {
    let [nodes, roots, clusters, members, indices] = t.head;
    let count = t.points.len();
    let moved = |words: &mut [u32], by: f32| words[0] = (f32::from_bits(words[0]) + by).to_bits();
    let mut all = Torus { head: [0; 5], nodes: Vec::new(), clusters: Vec::new(), members: Vec::new(), indices: Vec::new(), points: Vec::new(), rows: 0 };
    // the chunk's own list first, then the coarser clusters' indices; of the clusters, rows first, too
    let own = t.own().len();
    let (rows, coarse) = (t.rows, clusters - t.rows);
    let vertex = |k: usize, i: u16| (k * count + i as usize) as u16;
    assert!(copies * count <= 1 << 16);
    for k in 0..copies {
        all.indices.extend(t.own().iter().map(|i| vertex(k, *i)));
    }
    for k in 0..copies {
        all.indices.extend(t.indices[own..].iter().map(|i| vertex(k, *i)));
        all.points.extend(t.points.iter().map(|p| [p[0] + k as f32 * step, p[1], p[2]]));
    }
    let cluster = |k: usize, i: usize| {
        let mut c = t.clusters[i];
        moved(&mut c[..4], k as f32 * step);
        moved(&mut c[4..8], k as f32 * step);
        c[9] = if i < rows { k * own + c[9] as usize } else { copies * own + k * (indices - own) + c[9] as usize - own } as u32;
        c
    };
    all.clusters.extend((0..copies).flat_map(|k| (0..rows).map(move |i| (k, i))).map(|(k, i)| cluster(k, i)));
    all.clusters.extend((0..copies).flat_map(|k| (rows..clusters).map(move |i| (k, i))).map(|(k, i)| cluster(k, i)));
    let number = |k: usize, i: usize| if i < rows { k * rows + i } else { copies * rows + k * coarse + i - rows } as u32;
    // nodes: the roots over all, the copies' roots level by level, then the rest of every copy
    let place = |k: usize, i: usize| if i < roots { roots + i * copies + k } else { roots + roots * copies + k * (nodes - roots) + i - roots };
    all.nodes = vec![[0; 8]; roots + copies * nodes];
    for k in 0..copies {
        all.members.extend(t.members.iter().map(|m| number(k, *m as usize)));
        for (i, n) in t.nodes.iter().enumerate() {
            let mut n = *n;
            moved(&mut n[..4], k as f32 * step);
            n[5] = if n[6] >> 31 != 0 { k * members + n[5] as usize } else { place(k, n[5] as usize) } as u32;
            all.nodes[place(k, i)] = n;
        }
    }
    for level in 0..roots {
        let children: Vec<[u32; 8]> = (0..copies).map(|k| all.nodes[place(k, level)]).collect();
        let half = (copies - 1) as f32 * step * 0.5;
        let radius = children.iter().map(|c| f32::from_bits(c[3])).fold(0.0, f32::max) + half + 0.01;
        let first = f32::from_bits(children[0][0]);
        let error = children.iter().map(|c| f32::from_bits(c[4])).fold(0.0, f32::max);
        all.nodes[level] = [(first + half).to_bits(), children[0][1], children[0][2], radius.to_bits(), error.to_bits(), place(0, level) as u32, copies as u32, 0];
    }
    all.head = [all.nodes.len(), roots, all.clusters.len(), all.members.len(), all.indices.len()];
    all.rows = copies * rows;
    all
}

#[test]
fn what_is_out_of_view_costs_a_walk_nothing() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let one = torus();
        let seen = lod_tests::seen(0.0, 0.0, 1000.0, IN_VIEW);
        // the first copy ahead; the others far to the side, out of the view
        let ahead = Put::turned(0.0, [0.2; 3], [0.0, 3.0, 0.0]);
        let mut looked = Vec::new();
        for copies in [2usize, 11] {
            let t = many(&one, copies, 60.0);
            let (pool, tree, place) = pool(&rig.gpu.device, &t, 0);
            rig.gpu = Gpu::create(rig.gpu.device.clone()).unwrap();
            assert!(rig.gpu.trees(&pool).is_some());
            there(&mut rig, &place);
            let own = t.own().len() as u32;
            let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen, &[ahead], 0, None);
            let must = must_be_drawn(&t, &ahead, &seen, 0.0);
            assert_eq!(must.difference(&triangles(&drawn[0])).count(), 0);
            assert!(triangles(&drawn[0]).len() < one.own().len() / 3 * 2, "{} triangles", triangles(&drawn[0]).len());
            looked.push((totals[1], totals[2], totals[3], t.head[0], t.rows));
            // turned round, the hidden ones are there: their data is whole
            let side = lod_tests::seen(-1.2, 0.0, 1000.0, IN_VIEW);
            let (drawn, _) = walk(&mut rig, &tree, t.own(), side, &[ahead], 0, None);
            let must = must_be_drawn(&t, &ahead, &side, 0.0);
            assert!(must.iter().filter(|t| t[0] as usize >= one.points.len()).count() >= one.own().len() / 3, "{} triangles", must.len());
            assert_eq!(must.difference(&triangles(&drawn[0])).count(), 0);
        }
        let [(nodes, _, clusters, ..), (more_nodes, _, more_clusters, ..)] = looked[..] else { unreachable!() };
        // ten times the hidden leaves: a node more for each copy and level, and no cluster more
        let roots = one.head[1] as u32;
        assert!(more_nodes <= nodes + 9 * roots && more_clusters == clusters, "{looked:?}");
        scene::forget();
        scene::take_dirty();
    }
}

/// A picture of depth with both eyes side by side: `depth` of an eye's pixel, 0 where nothing is.
unsafe fn picture(device: &ID3D12Device, size: [u32; 2], frame: u64, depth: impl Fn(usize, u32, u32) -> f32) -> gpu::Depth {
    let pitch = (size[0] * 2 * 4).next_multiple_of(256);
    let bytes = pitch as usize * size[1] as usize;
    let pixels = gpu::buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("depth")).unwrap();
    let mut data: *mut c_void = core::ptr::null_mut();
    pixels.Map(0, None, Some(&mut data)).unwrap();
    let words = core::slice::from_raw_parts_mut(data.cast::<f32>(), bytes / 4);
    for y in 0..size[1] {
        for x in 0..size[0] * 2 {
            words[(y * pitch / 4 + x) as usize] = depth((x / size[0]) as usize, x % size[0], y);
        }
    }
    gpu::Depth { pixels, pitch, eyes: [[0, 0, size[0], size[1]], [size[0], 0, size[0], size[1]]], frame, serial: frame }
}

#[test]
fn a_walk_leaves_out_what_neither_eye_can_see_for_what_is_before_it() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let t = torus();
        let own = t.own().len() as u32;
        let (pool, tree, place) = pool(&rig.gpu.device, &t, 64);
        assert!(rig.gpu.trees(&pool).is_some());
        there(&mut rig, &place);
        let size = [201u32, 151];
        // a wall 2 m away, over the left 60 % of a picture, with a hole of one pixel far from all that is behind it
        let wall = |x: u32, y: u32| if x < size[0] * 6 / 10 && (x, y) != (3, 3) { 0.05 / 2.0 } else { 0.0 };
        let puts = [
            Put::turned(0.3, [0.05; 3], [-1.0, 5.0, 0.0]),  // behind it
            Put::turned(0.3, [0.03; 3], [-0.3, 1.0, 0.0]),  // before it
            Put::turned(0.3, [0.05; 3], [3.0, 5.0, 0.0]),   // beside it
            Put::turned(0.3, [0.3; 3], [1.0, 5.0, 0.0]),    // some of it behind it
        ];
        let seen = lod_tests::seen(0.0, 0.0, 1000.0, HIDDEN);
        assert!(seen.falls());
        let whole = triangles(&list(t.own()));
        // the triangles with a point that is nearer than its pixel, in either eye
        let must = |put: &Put, picture: &dyn Fn(usize, u32, u32) -> f32| -> std::collections::HashSet<[u32; 3]> {
            let origin = seen.origin.map(|o| f64::from(o) / UNITS);
            let open: Vec<bool> = t.points.iter().map(|p| {
                let p = put.point(p);
                (0..2).any(|e| {
                    let c: [f64; 4] = seen.clip[e].map(|r| (0..3).map(|k| f64::from(r[k]) * (p[k] - origin[k])).sum::<f64>() + f64::from(r[3]));
                    let (x, y) = ((c[0] / c[3] * 0.5 + 0.5) * f64::from(size[0]), (0.5 - c[1] / c[3] * 0.5) * f64::from(size[1]));
                    x >= 0.0 && y >= 0.0 && x < f64::from(size[0]) && y < f64::from(size[1]) && c[2] / c[3] > f64::from(picture(e, x as u32, y as u32))
                })
            }).collect();
            whole.iter().filter(|t| t.iter().any(|i| open[*i as usize])).copied().collect()
        };

        let both = |_: usize, x: u32, y: u32| wall(x, y);
        let depth = picture(&rig.gpu.device, size, 1, both);
        let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen, &puts, 0, Some(&depth));
        let drawn: Vec<_> = drawn.iter().map(|d| triangles(d)).collect();
        assert_eq!((drawn[0].len(), drawn[1].len(), drawn[2].len()), (0, whole.len(), whole.len()), "{totals:?}");
        assert!(!drawn[3].is_empty() && drawn[3].len() < whole.len(), "{} of {}", drawn[3].len(), whole.len());
        for (i, p) in puts.iter().enumerate() {
            assert_eq!(must(p, &both).difference(&drawn[i]).count(), 0, "instance {i}");
        }
        assert!(totals[6] > 0 && totals[4] == 0 && totals[5] == 0, "for what is before them alone: {totals:?}");

        // every level is the farthest of what it stands for
        let (levels, bytes) = gpu::levels(size[0], size[1]);
        assert_eq!((levels.len(), levels[0][1..3].to_vec(), levels[7][1..3].to_vec()), (8, vec![101, 76], vec![1, 1]));
        let made = rig.read(&rig.gpu.trees.as_ref().unwrap().pyramid.0.clone(), bytes as usize * 2);
        for e in 0..2usize {
            for (k, l) in levels.iter().enumerate() {
                let step = 2u32 << k;
                for v in 0..l[2] {
                    for u in 0..l[1] {
                        let want = (v * step..((v + 1) * step).min(size[1])).flat_map(|y| (u * step..((u + 1) * step).min(size[0])).map(move |x| (x, y))).map(|(x, y)| wall(x, y)).fold(1.0, f32::min);
                        assert_eq!(f32::from_bits(made[e * bytes as usize / 4 + (l[0] / 4 + v * l[1] + u) as usize]), want, "eye {e}, level {k}, {u}, {v}");
                    }
                }
            }
        }

        // one eye sees past it: nothing is hidden
        let left = |e: usize, x: u32, y: u32| if e == 0 { wall(x, y) } else { 0.0 };
        let depth = picture(&rig.gpu.device, size, 2, left);
        let (drawn, _) = walk(&mut rig, &tree, t.own(), seen, &puts, 0, Some(&depth));
        assert!(drawn.iter().all(|d| d.len() as u32 == own));
        // what is as far as what is before it is not behind it: the picture is as near as the nearest point of the first one
        let nearest: [(f32, u16); 2] = core::array::from_fn(|e| {
            let origin = seen.origin.map(|o| f64::from(o) / UNITS);
            t.points.iter().enumerate().map(|(i, p)| {
                let p = puts[0].point(p);
                let c: [f64; 4] = seen.clip[e].map(|r| (0..3).map(|k| f64::from(r[k]) * (p[k] - origin[k])).sum::<f64>() + f64::from(r[3]));
                ((c[2] / c[3]) as f32, i as u16)
            }).fold((0.0, 0), |a, b| if b.0 > a.0 { b } else { a })
        });
        for (frame, times) in [(3u64, 1.0f32), (4, 1.1)] {
            let depth = picture(&rig.gpu.device, size, frame, |e: usize, _: u32, _: u32| nearest[e].0 * times);
            let (drawn, _) = walk(&mut rig, &tree, t.own(), seen, &puts, 0, Some(&depth));
            let there = |i: u16| triangles(&drawn[0]).iter().any(|t| t.contains(&u32::from(i)));
            if times == 1.0 {
                assert!(nearest.iter().all(|n| there(n.1)), "as far as the picture, and left out");
            } else {
                assert!(drawn[0].is_empty(), "well before it, the picture hides all of it (what is asked is the sphere around a cluster, not its points)");
            }
        }
        // depth of another frame hides nothing
        let depth = picture(&rig.gpu.device, size, 7, both);
        rig.gpu.trees.as_mut().unwrap().built = 7;
        let (drawn, _) = walk(&mut rig, &tree, t.own(), Seen { how: HIDDEN, ..seen }, &puts, 0, None);
        assert!(drawn.iter().all(|d| d.len() as u32 == own));
        drop(depth);
        scene::forget();
        scene::take_dirty();
    }
}

#[test]
fn a_walk_without_room_draws_the_chunk_whole() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let mut t = torus();
        let own = t.own().len() as u32;
        let near = [Put::turned(0.3, [0.2; 3], [0.0, 3.0, 0.0]), Put::turned(0.3, [0.2; 3], [0.0, 3.0, 0.4])];
        let seen = lod_tests::seen(0.0, 0.0, 1000.0, IN_VIEW | FACING | ERRORS);
        // the first root has more children than the queue holds; every one of them is a group of the tree
        let group = *t.nodes.iter().find(|n| n[6] >> 31 != 0).unwrap();
        for (children, lost) in [(900usize, false), (1025, true), (5000, true)] {
            t.nodes[0][5] = t.nodes.len() as u32;
            t.nodes[0][6] = children as u32;
            t.nodes.extend(core::iter::repeat_n(group, children));
            t.head[0] = t.nodes.len();
            let (pool, tree, place) = pool(&rig.gpu.device, &t, 0);
            rig.gpu = Gpu::create(rig.gpu.device.clone()).unwrap();
            assert!(rig.gpu.trees(&pool).is_some());
            there(&mut rig, &place);
            let (drawn, totals) = walk(&mut rig, &tree, t.own(), seen, &near, 0, None);
            assert_eq!(totals[9], if lost { 2 } else { 0 }, "{children} children: {totals:?}");
            // a queue of 8 is too small for all of them
            let short = Seen { how: seen.how | 32, ..seen };
            let before = totals[9];
            let (drawn_short, totals) = walk(&mut rig, &tree, t.own(), short, &near, 0, None);
            assert!(totals[9] == before + 2 && drawn_short.iter().all(|d| *d == list(t.own())), "{totals:?}");
            // whole, once, in its order: not a part of it and not more, and nothing beside it (`walk` looks)
            // (a tree that is all there, and of which nothing is left out, is the chunk's own list, too)
            assert!(!lost || drawn.iter().all(|d| *d == list(t.own())), "{children} children");
        }
        scene::forget();
        scene::take_dirty();
    }
}

/// Both eyes, the left alone, the right alone, neither: what a walk for two eyes says of every cluster is what a walk for
/// each eye alone says, and each eye's triangles, looked at one by one, are all there. For meshes that lean, mirrored ones
/// that do, around the eyes, at the sides of the view, and behind a wall one eye sees past.
#[test]
fn the_four_answers_of_two_eyes_are_those_of_each() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        let t = torus();
        let own = t.own().len() as u32;
        let (pool, tree, place) = pool(&rig.gpu.device, &t, 64);
        assert!(rig.gpu.trees(&pool).is_some());
        there(&mut rig, &place);
        let puts = [
            Put::leaning(0.4, [0.2; 3], 0.8, [0.0, 3.0, 0.0]),
            Put::leaning(1.2, [-0.2, 0.25, 0.2], 0.7, [-0.3, 2.5, 0.2]),
            Put::leaning(0.0, [0.3; 3], -0.6, [0.0, 0.05, 0.0]),
            Put::leaning(0.9, [0.3, -0.1, 0.3], 0.5, [2.2, 2.6, 0.0]),
            Put::turned(0.2, [0.1; 3], [-1.35, 1.5, 0.0]),
            Put::leaning(2.0, [0.1; 3], 0.9, [1.35, 1.5, 0.0]),
            Put::turned(0.0, [0.1; 3], [0.0, 0.4, 0.0]),
        ];
        // of a list, the chunk's clusters that are in it (each triangle is in one of them)
        let owner: std::collections::HashMap<[u32; 3], usize> = (0..t.rows).flat_map(|c| triangles(&list(t.cluster(c))).into_iter().map(move |x| (x, c))).collect();
        assert_eq!(owner.len() * 3, own as usize);
        let clusters = |d: &[u32]| triangles(d).iter().map(|x| owner[x]).collect::<std::collections::HashSet<usize>>();
        let mut before = [0u32; gpu::CUTS];
        let mut all = [0usize; 4];
        for (round, (how, flags, side)) in [(IN_VIEW, 0, 0.0), (IN_VIEW | FACING, 0, 1.0), (IN_VIEW | FACING, JOB_OTHER_SIDE, -1.0), (IN_VIEW | FACING | HIDDEN, 0, 1.0), (IN_VIEW | HIDDEN, 0, 0.0)].into_iter().enumerate() {
            // the wall stands before the left eye alone, then before the right one alone
            let depth = (how & HIDDEN != 0).then(|| picture(&rig.gpu.device, [201, 151], round as u64 + 1, |e, _, _| if e == round % 2 { 0.05 / 2.0 } else { 0.0 }));
            let seen = lod_tests::seen(0.0, 0.0, 1000.0, how);
            let mut alone = [seen, seen];
            for (e, a) in alone.iter_mut().enumerate() {
                a.planes[1 - e] = [[0.0, 0.0, 0.0, -1e6]; 5];
            }
            let [left, right, both] = [&alone[0], &alone[1], &seen].map(|s| {
                let (drawn, totals) = walk(&mut rig, &tree, t.own(), Seen { ..*s }, &puts, flags, depth.as_ref());
                let now: [u32; gpu::CUTS] = core::array::from_fn(|i| totals[i].wrapping_sub(before[i]));
                before = totals;
                if how & HIDDEN == 0 {
                    for (i, (p, d)) in puts.iter().zip(&drawn).enumerate() {
                        assert_eq!(must_be_drawn(&t, p, s, side).difference(&triangles(d)).count(), 0, "round {round}, instance {i}");
                    }
                }
                (drawn.iter().map(|d| clusters(d)).collect::<Vec<_>>(), now)
            });
            let mut n = [0usize; 4];
            for i in 0..puts.len() {
                let (l, r) = (&left.0[i], &right.0[i]);
                assert_eq!(l | r, both.0[i], "round {round}, instance {i}: what either eye sees and what is drawn for both");
                let counted = [t.rows - (l | r).len(), (l - r).len(), (r - l).len(), (l & r).len()];
                n = core::array::from_fn(|k| n[k] + counted[k]);
            }
            // and the GPU's own count of them: seen by one eye, by the left one alone, drawn
            let c = both.1;
            assert_eq!([c[15] as usize, (c[8] - c[15]) as usize, (c[14] - c[8]) as usize], [n[1], n[2], n[3]], "round {round}: {n:?} {c:?}");
            all = core::array::from_fn(|k| all[k] + n[k]);
        }
        println!("clusters neither eye sees, the left alone, the right alone, both: {all:?}");
        assert!(all.iter().all(|n| *n > 0), "{all:?}");
        scene::forget();
        scene::take_dirty();
    }
}
/// Depth with more than one sample a pixel is not read at all: an empty sample could be taken for one that hides.
#[test]
fn depth_of_many_samples_hides_nothing() {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let rig = Rig::new();
        let like = |format, samples| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 201,
            Height: 151,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..Default::default()
        };
        for format in [DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS] {
            assert!(gpu::place_of(&rig.gpu.device, &like(format, 1)).is_some());
            for samples in [2, 4, 8] {
                assert!(gpu::place_of(&rig.gpu.device, &like(format, samples)).is_none(), "{samples} samples");
            }
        }
        // sixteen bits of depth are no 32
        assert!(gpu::place_of(&rig.gpu.device, &like(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_TYPELESS, 1)).is_none());
    }
}

/// Numbers that look like chance, the same in every run.
struct Chance(u64);
impl Chance {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn within(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
}

#[test]
fn a_whole_draw_that_an_eye_may_see_is_drawn() {
    let (gone, one_eye, _) = whole_draws(false);
    assert!(gone > 700 && one_eye > 50, "{gone} gone, {one_eye} for one eye");
}
#[test]
fn draws_behind_a_wall_go_with_their_part_of_the_world() {
    // [parts, those nobody sees, draws that went with them]
    let (gone, one_eye, parts) = whole_draws(true);
    println!("parts of the world: {parts:?}, {gone} draws gone, {one_eye} seen by one eye alone");
    assert!(one_eye > 0 && parts[1] > 20 && parts[0] > parts[1] + 20 && parts[2] as usize > gone / 4 && (parts[2] as usize) < gone, "{parts:?} of {gone}");
}
/// Draws of all kinds before a picture of squares at all distances, or far behind a wall that ends in the middle of the view;
/// how many nobody saw, and how many one eye alone; of the parts of the world, what the GPU counted.
fn whole_draws(wall: bool) -> (usize, usize, [u32; 3]) {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        scene::forget();
        scene::take_dirty();
        let (pool, ..) = pool(&rig.gpu.device, &torus(), 64);
        assert!(rig.gpu.trees(&pool).is_some());
        let mut c = Chance(0x9E37_79B9_7F4A_7C15);
        // chunks whose boxes are of all forms, and not around the middle of their own space
        let boxes: Vec<([f32; 3], [f32; 3])> = (0..7).map(|_| (core::array::from_fn(|_| c.within(0.02, 1.0) as f32 * if c.next() < 0.3 { -1.0 } else { 1.0 }), core::array::from_fn(|_| c.within(-1.0, 1.0) as f32))).collect();
        let slots: Vec<(u32, u32)> = boxes.iter().enumerate().map(|(i, (scale, offset))| {
            let q: [f32; 8] = [scale[0], scale[1], scale[2], 1.0, offset[0], offset[1], offset[2], 0.0];
            scene::put(Placed { vertices: STREAMS, indices: [5, 0, 7, 57], count: 300 + 3 * i as u32, quantization: q.map(f32::to_bits), ..Default::default() })
        }).collect();
        // draws of up to 9 instances (one more than is asked about), turned, leaning, stretched, near and far, around the view's sides
        const DRAWS: usize = 1800;
        const ROW: usize = 40_000;
        let mut puts: Vec<Put> = Vec::new();
        let mut draws: Vec<(usize, usize, u32)> = Vec::new();
        for _ in 0..DRAWS {
            let n = if c.next() < 0.7 { 1 } else { 1 + (c.next() * 9.0) as u32 };
            draws.push(((c.next() * boxes.len() as f64) as usize, puts.len(), n));
            let far = if wall { c.within(9.0, 90.0) } else { c.within(0.3, 12.0) };
            let at = [c.within(-1.6, 1.6) * far, far, c.within(-1.5, 1.5) * far];
            for _ in 0..n {
                let big = c.within(0.02, 0.6);
                let scale = core::array::from_fn(|_| (big * c.within(0.3, 1.0)) as f32);
                puts.push(Put::leaning(c.within(0.0, 6.3) as f32, scale, c.within(-0.6, 0.6) as f32, core::array::from_fn(|k| at[k] + c.within(-0.4, 0.4))));
            }
        }
        // in groups of 1 to 130
        let mut groups = vec![0usize];
        while let Some(next) = Some(groups[groups.len() - 1] + 1 + (c.next().powi(3) * 130.0) as usize).filter(|n| *n < DRAWS) {
            groups.push(next);
        }
        assert!(groups.len() < 2000 && groups.windows(2).any(|w| w[1] - w[0] > 64) && groups.windows(2).any(|w| w[1] - w[0] == 1));
        // the one half of them is among the engine's persistent instances, the other among the frame's
        super::super::lod::engine::persistent_settle(false);
        super::table::tests::put(ROW, &puts.iter().map(Put::words).collect::<Vec<_>>());
        rig.gpu.follow();
        assert!(super::table::asked(ROW, puts.len() as u32));
        for (i, p) in puts.iter().enumerate() {
            rig.gpu.instance_data.add(i).write(core::mem::transmute::<[u32; 12], [u8; 48]>(p.words()));
        }
        // squares of 4 to 32 pixels at all distances, and holes between them
        let size = [301u32, 211];
        let square = 16u32;
        let mut squares = |_: usize| -> Vec<f32> { if wall { return (0..(size[0].div_ceil(square) * size[1].div_ceil(square))).map(|i| if i % size[0].div_ceil(square) < 11 { 0.05 / 5.0 } else { 0.0 }).collect() } (0..(size[0].div_ceil(square) * size[1].div_ceil(square)) as usize).map(|_| if c.next() < 0.12 { 0.0 } else { (0.05 / c.within(0.4, 5.0)) as f32 }).collect() };
        let pictures = [squares(0), squares(1)];
        let shown = |e: usize, x: u32, y: u32| pictures[e][(y / square * size[0].div_ceil(square) + x / square) as usize];
        let (mut gone, mut kept_for_one, mut frame, mut told, mut parts) = (0usize, 0usize, 0u64, [0u32; 7], [0u32; 3]);
        for (yaw, pitch) in [(0.0, 0.0), (0.4, -0.2)] {
            let seen = lod_tests::seen_askew(yaw, pitch, super::IN_VIEW | HIDDEN);
            assert!(seen.falls());
            let books = once::tests::fresh(&seen);
            frame = books.own;
            let depth = picture(&rig.gpu.device, size, frame, shown);
            let item = |commands: u32, asks: u64, flag: u32| {
                let (epoch, cells) = super::cells::asking(|a| draws.iter().enumerate().map(|(i, (b, first, n))| {
                    if i % 2 == 1 || *n > super::ASKED_MOST { return 0 }
                    a.of(slots[*b].0, slots[*b].1, ROW + first, *n as usize, || scene::placed_in(slots[*b].0, slots[*b].1))
                }).collect::<Vec<u16>>()).unwrap();
                let members = draws.iter().enumerate().map(|(i, (b, first, n))| {
                    let group = groups.partition_point(|g| *g <= i) - 1;
                    let last = groups.get(group + 1).is_none_or(|g| *g == i + 1);
                    let frames = i % 2 == 1;
                    Member { slot: slots[*b].0 | flag | if frames && flag != 0 { plan::FRAMES } else { 0 }, instances: (*first + if frames { 0 } else { ROW }) as u32 | n << 17, place: ((i - groups[group]) as u32) << 16 | group as u32, generation: slots[*b].1 | if last { LAST } else { 0 } }
                }).collect();
                ManuallyDrop::new([Arc::new(Item { members, commands: (commands, DRAWS as u32), counts: (commands, groups.len() as u32), instances: (0, 0), cuts: Cuts::default(), asks: super::Asks { frame: asks, epoch, cells } })])
            };
            let words = COMMAND_BYTES as usize / 4;
            let mut counts = |rig: &mut Rig, item: &[Arc<Item>], at: usize, depth: Option<&gpu::Depth>| -> (Vec<u32>, [u32; 7]) {
                assert_eq!(rig.gpu.submit(rig.queue.as_raw(), gpu::tests::execute, item, depth, false), gpu::Made::ByTheGpu);
                rig.wait();
                let (made, count) = (rig.read(&rig.gpu.commands, (at + DRAWS) * COMMAND_BYTES as usize), rig.read(&rig.gpu.counts, (at + groups.len()) * 4));
                // the commands of a group are its draws, close up and in their order; by its first instance each is known
                let mut there = vec![0; DRAWS];
                for (g, from) in groups.iter().enumerate() {
                    let to = groups.get(g + 1).copied().unwrap_or(DRAWS);
                    let mut i = *from;
                    for k in 0..count[at + g] as usize {
                        let c = &made[(at + from + k) * words..][..words];
                        while i < to && draws[i].1 + if i % 2 == 1 { 0 } else { ROW } != c[26] as usize {
                            i += 1;
                        }
                        assert!(i < to, "command {k} of group {g} is none of its draws, or not in its place");
                        assert_eq!((c[22], c[23]), (300 + 3 * draws[i].0 as u32, draws[i].2));
                        there[i] = c[23];
                        i += 1;
                    }
                }
                let now: [u32; 7] = rig.gpu.harvest().1.unwrap()[gpu::ASKED_AT..][..7].try_into().unwrap();
                let was = core::mem::replace(&mut told, now);
                (there, core::array::from_fn(|i| now[i] - was[i]))
            };
            let (asked, first) = counts(&mut rig, &item(0, frame, plan::ASKED)[..], 0, Some(&depth));
            // what an eye sees of a box: any of many points of it, inside of its view and nearer than its picture
            let origin = seen.origin.map(|o| f64::from(o) / UNITS);
            let sees = |e: usize, b: usize, p: &Put| -> bool {
                const N: i32 = 6;
                (0..=N).flat_map(|x| (0..=N).flat_map(move |y| (0..=N).map(move |z| [x, y, z]))).any(|g| {
                    let own: [f32; 3] = core::array::from_fn(|k| (g[k] as f32 / N as f32 * 2.0 - 1.0) * boxes[b].0[k] + boxes[b].1[k]);
                    let w = p.point(&own);
                    let v: [f64; 4] = seen.clip[e].map(|r| (0..3).map(|k| f64::from(r[k]) * (w[k] - origin[k])).sum::<f64>() + f64::from(r[3]));
                    let (x, y) = ((v[0] / v[3] * 0.5 + 0.5) * f64::from(size[0]), (0.5 - v[1] / v[3] * 0.5) * f64::from(size[1]));
                    v[3] > 0.05 && x >= 0.0 && y >= 0.0 && x < f64::from(size[0]) && y < f64::from(size[1]) && v[2] / v[3] > f64::from(shown(e, x as u32, y as u32))
                })
            };
            let mut here = 0;
            for (i, (b, first, n)) in draws.iter().enumerate() {
                let eyes = [0, 1].map(|e| puts[*first..][..*n as usize].iter().any(|p| sees(e, *b, p)));
                assert!(asked[i] == *n || asked[i] == 0);
                assert!(asked[i] == *n || eyes == [false; 2], "draw {i} of {n}: seen by {eyes:?}, and not drawn");
                assert!(asked[i] == *n || *n <= super::ASKED_MOST);
                here += u32::from(asked[i] == 0);
                kept_for_one += usize::from(eyes[0] != eyes[1]);
            }
            gone += here as usize;
            let triangles: u32 = draws.iter().zip(&asked).filter(|(_, a)| **a == 0).map(|((b, _, n), _)| n * (300 + 3 * *b as u32) / 3).sum();
            assert_eq!((first[0], first[1], first[2]), (DRAWS as u32, here, triangles), "what the GPU counted");
            (0..3).for_each(|i| parts[i] += first[4 + i]);
            assert!(first[3] > 0 && first[3] < here, "of both kinds: {} of {here} out of view", first[3]);
            // the frame's next submission has the levels already; without the flag, in another frame's view, without its depth: all of them
            let (again, _) = counts(&mut rig, &item(2000, frame, plan::ASKED)[..], 2000, Some(&depth));
            assert_eq!(again, asked);
            let whole: Vec<u32> = draws.iter().map(|d| d.2).collect();
            for (what, item, depth) in [("not to be asked", item(4000, frame, 0), Some(&depth)), ("another frame", item(4000, frame - 1, plan::ASKED), Some(&depth)), ("no depth", item(4000, frame, plan::ASKED), None)] {
                assert!(counts(&mut rig, &item[..], 4000, depth).0 == whole, "{what}");
            }
        }
        println!("{gone} of {} not drawn, {kept_for_one} seen by one eye alone", 2 * DRAWS);
        // a view that asks for nothing hidden
        let books = once::tests::fresh(&lod_tests::seen_askew(0.0, 0.0, super::IN_VIEW));
        assert!(books.own > frame);
        scene::forget();
        scene::take_dirty();
        (gone, kept_for_one, parts)
    }
}

#[test]
fn the_levels_hold_the_farthest_of_every_square() {
    // SAFETY: a device of its own.
    unsafe {
        let _one = tests::alone();
        let mut rig = Rig::new();
        scene::forget();
        scene::take_dirty();
        let (pool, ..) = pool(&rig.gpu.device, &torus(), 64);
        assert!(rig.gpu.trees(&pool).is_some());
        let (slot, generation) = scene::put(Placed { vertices: STREAMS, indices: [5, 0, 7, 57], count: 300, ..Default::default() });
        rig.gpu.follow();
        let mut c = Chance(77);
        // odd and even, narrow, with more squares than one group has, and with fewer levels than one makes
        for size in [[301u32, 211], [64, 64], [65, 129], [517, 3], [1, 700], [2, 1], [20, 20]] {
            let values: Vec<f32> = (0..size[0] * size[1] * 2).map(|_| if c.next() < 0.01 { 0.0 } else { c.within(0.1, 1.0) as f32 }).collect();
            let of = |e: usize, x: u32, y: u32| values[((e as u32 * size[1] + y) * size[0] + x) as usize];
            let books = once::tests::fresh(&lod_tests::seen_askew(0.0, 0.0, super::IN_VIEW | HIDDEN));
            let depth = picture(&rig.gpu.device, size, books.own, of);
            let member = Member { slot: slot | plan::ASKED | plan::FRAMES, instances: 1 << 17, place: 0, generation: generation | LAST };
            let item = ManuallyDrop::new([Arc::new(Item { members: vec![member], commands: (0, 1), counts: (0, 1), instances: (0, 0), cuts: Cuts::default(), asks: super::Asks { frame: books.own, ..Default::default() } })]);
            assert_eq!(rig.gpu.submit(rig.queue.as_raw(), gpu::tests::execute, &item[..], Some(&depth), false), gpu::Made::ByTheGpu);
            rig.wait();
            let (levels, bytes) = gpu::levels(size[0], size[1]);
            let pyramid = rig.gpu.trees.as_ref().unwrap().pyramid.0.clone();
            let made = rig.read(&pyramid, bytes as usize * 2);
            for e in 0..2 {
                for (k, l) in levels.iter().enumerate() {
                    for y in 0..l[2] {
                        for x in 0..l[1] {
                            let (x1, y1) = (((x + 1) << (k + 1)).min(size[0]), ((y + 1) << (k + 1)).min(size[1]));
                            let farthest = (y << (k + 1)..y1).flat_map(|y| (x << (k + 1)..x1).map(move |x| (x, y))).map(|(x, y)| of(e, x, y)).fold(f32::MAX, f32::min);
                            let is = f32::from_bits(made[(e as u32 * bytes / 4 + l[0] / 4 + y * l[1] + x) as usize]);
                            assert_eq!(is, farthest, "{size:?}, eye {e}, level {k}, {x} {y}");
                        }
                    }
                }
            }
        }
        scene::forget();
        scene::take_dirty();
    }
}
