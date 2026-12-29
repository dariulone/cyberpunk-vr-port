//! The game's meshes drawn from files of vg_giant's (tools/virtual_geometry/include/vg_giant.h): any number of triangles in
//! place of the engine's chunk, with that chunk's materials, in all passes, for every instance of it.
//!
//! The files are in the folder `dense` beside the port's logs. Each says which chunk of which mesh it stands for, by the
//! mesh's contents (made.rs `mesh_key`): the builder knows them when it has read a mesh back (service.rs).
//!
//! The walk of such an instance is another one than the others' (rust/shaders/hlsl/vg_giant.hlsl), all of a submission's
//! together: it goes through the file's groups, of which only the tree is always in memory, asks for the pages it misses, and
//! writes what is left out in the vertices of the chunk it stands for. Its result lies where every walk's does
//! (vg_group_cut.hlsl), and says that its lists are here: the commands of all passes find it there. Where there is no room, or
//! nothing of it is there yet, that result is the chunk itself.

use super::gpu::{buffer, buffer_for, compute, transition};
use super::Job;
use crate::virtual_geometry::memory::{self, Kind};
use crate::virtual_geometry::lod::{cache, made::BuildChunk, made::Streams, table::Entry, Seen};
use core::ffi::c_void;
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering::*};
use std::collections::VecDeque;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use windows::core::w;
use windows::Win32::Graphics::Direct3D12::*;

/// 1: meshes that have a file are drawn from it.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGiant: AtomicU32 = AtomicU32::new(1);
/// The files: 0 not looked for, 1 being read, 2 there, 3 there are none, or it was given up. Their sources' triangles; of the
/// last walk known: triangles, clusters, nodes looked at, groups missing, what room ran out; pages there, read, put out, without
/// a place; how many thousandths of the allowed error are allowed; walks made; files; instances of the last walk; chunks of the
/// game's that have one; submissions whose instances were drawn by the chunks' own trees for want of a slot; slots.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGiantState: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];
/// Instances walked last, where they are in the world (the middle, in millimetres) and the file's number: four numbers each.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGiantWhere: [AtomicI64; 64] = [const { AtomicI64::new(0) }; 64];
fn say(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryGiantState[what].store(n, Relaxed);
}

const PAGE: usize = 65536;
const NODE: usize = 32;
const GROUP: usize = 8;
const UNIT: f32 = 1.0 / 131_072.0;
/// Of a file: the chunk's box is what it is put into, whatever its own size (vg_giant.h).
const FIT: u32 = 8;
/// Its triangles go round the other way than the chunk's.
const TURNED: u32 = 16;
/// Of a walk (vg_giant.hlsl).
const ROUNDS: usize = 9;
const QUEUE: u32 = 1 << 20;
const WANTED: u32 = 1 << 16;
const VISIBLE: u32 = 1 << 16;
const FEEDBACK: u32 = 1 << 14;
/// Instances of one walk, and of these the roots of a file.
pub const MOST: usize = 128;
const ROOTS: u32 = 32;
/// Of what a frame's walks write out: bytes of vertices, indices; for each of the frames that may be on their way.
const VERTICES: u32 = 32 << 20;
const INDICES: u32 = 3 << 20;
pub const RING: usize = 4;
const LOADS: usize = 16;
const COUNTERS: usize = 64 + MOST * 16;

#[cfg(feature = "rust-build")]
extern "C" {
    fn cvr_vgg_unpack(packed: *const u8, bytes: u64, page: *mut u32) -> i32;
}
/// (the tests' builds have none of the C++)
#[cfg(not(feature = "rust-build"))]
unsafe fn cvr_vgg_unpack(_: *const u8, _: u64, _: *mut u32) -> i32 {
    0
}

// ---- the files

/// A chunk of a mesh, by its contents.
type Which = (cache::Key, u32);
#[derive(Clone, Debug, Default, PartialEq)]
struct Dense {
    which: Which,
    /// Indices of the chunk.
    indices: u32,
    triangles: u64,
    kinds: u32,
    step: f32,
    /// Metres it is off the chunk's surface, at most.
    relief: f32,
    roots: u32,
    center: [f32; 3],
    radius: f32,
    /// Where its nodes, groups and pages begin among all files'; its last page.
    base: [u32; 3],
    last: u32,
}
/// All of them: one behind the other, as if they were one.
#[derive(Default)]
struct Library {
    files: Vec<std::fs::File>,
    dense: Vec<Dense>,
    of: HashMap<Which, u32>,
    pages: u32,
    /// The nodes, and the groups from byte `groups_at` on.
    tables: Vec<u8>,
    groups_at: usize,
    /// Of a page: its file, and where in it it is.
    at: Vec<(u32, u64, u64)>,
    first: Vec<u32>,
    on: Vec<u32>,
}
/// Bytes of all trees together: what is always in memory.
const TABLES: usize = 160 << 20;
struct Head {
    dense: Dense,
    nodes: Vec<u8>,
    groups: Vec<u8>,
    begins: Vec<u64>,
    first: Vec<u32>,
    on: Vec<u32>,
}
fn head(file: &std::fs::File) -> std::io::Result<Head> {
    use std::os::windows::fs::FileExt;
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let size = file.metadata()?.len();
    let read = |at: u64, bytes: u64| -> std::io::Result<Vec<u8>> {
        if at.checked_add(bytes).is_none_or(|end| end > size) {
            return Err(bad());
        }
        let mut out = vec![0u8; bytes as usize];
        let mut done = 0;
        while done < out.len() {
            match file.seek_read(&mut out[done..], at + done as u64)? {
                0 => return Err(bad()),
                n => done += n,
            }
        }
        Ok(out)
    };
    let words = |b: Vec<u8>| -> Vec<u32> { b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect() };
    let h = read(0, 152)?;
    let u = |at: usize| u32::from_le_bytes(h[at..at + 4].try_into().unwrap());
    let long = |at: usize| u64::from_le_bytes(h[at..at + 8].try_into().unwrap());
    let f = |at: usize| f32::from_bits(u(at));
    if u(0) != 0x3147_4756 || u(4) != 3 {
        return Err(bad());
    }
    let (pages, groups, nodes, roots, dependencies) = (u(36), u(40), u(48), u(52), u(56));
    let begins: Vec<u64> = read(long(96), (u64::from(pages) + 1) * 8)?.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let first = words(read(long(80), (u64::from(pages) + 1) * 4)?);
    let on = words(read(long(88), u64::from(dependencies) * 4)?);
    let sound = pages != 0
        && (1..=nodes.min(ROOTS)).contains(&roots)
        && begins.last().is_some_and(|&end| end <= size)
        && begins.windows(2).all(|w| w[0] < w[1] && w[1] - w[0] <= (PAGE as u64) * 4)
        && first.first() == Some(&0)
        && first.windows(2).all(|w| w[0] <= w[1])
        && first.last() == Some(&dependencies)
        && on.iter().all(|p| *p < pages)
        && f(116) > 0.0;
    if !sound {
        return Err(bad());
    }
    let dense = Dense {
        which: ([long(120), long(128)], u(136)),
        indices: u(140),
        triangles: long(8),
        kinds: u(60),
        step: f(32),
        relief: f(144),
        roots,
        center: [f(104), f(108), f(112)],
        radius: f(116),
        base: [0; 3],
        last: pages - 1,
    };
    Ok(Head { dense, nodes: read(long(64), u64::from(nodes) * NODE as u64)?, groups: read(long(72), u64::from(groups) * GROUP as u64)?, begins, first, on })
}
impl Library {
    /// One more; false: there is one for that chunk already, or no room for its tree.
    fn add(&mut self, file: std::fs::File, h: Head, groups: &mut Vec<u8>) -> bool {
        if self.of.contains_key(&h.dense.which) || self.tables.len() + groups.len() + h.nodes.len() + h.groups.len() > TABLES {
            return false;
        }
        let mut d = h.dense;
        d.base = [(self.tables.len() / NODE) as u32, (groups.len() / GROUP) as u32, self.pages];
        d.last += self.pages;
        let n = self.files.len() as u32;
        self.of.insert(d.which, n);
        self.tables.extend(h.nodes);
        groups.extend(h.groups);
        self.at.extend(h.begins.windows(2).map(|w| (n, w[0], w[1])));
        let from = self.on.len() as u32;
        self.first.pop();
        self.first.extend(h.first.iter().map(|i| i + from));
        self.on.extend(h.on.iter().map(|p| p + self.pages));
        self.pages = d.last + 1;
        self.files.push(file);
        self.dense.push(d);
        true
    }
    fn open(folder: &std::path::Path) -> Self {
        let mut all = Library::default();
        let mut groups = Vec::new();
        let mut names: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "vgg")).collect();
        names.sort();
        for path in names {
            match std::fs::File::open(&path).and_then(|f| head(&f).map(|h| (f, h))) {
                Ok((f, h)) => {
                    let said = format!("{} triangles for chunk {} of {:016x}{:016x}, {} pages", h.dense.triangles, h.dense.which.1, h.dense.which.0[0], h.dense.which.0[1], h.dense.last + 1);
                    let taken = all.add(f, h, &mut groups);
                    cvr_host::log!("[virtual-geometry] {}: {said}{}\n", path.display(), if taken { "" } else { ": not taken" });
                }
                Err(error) => cvr_host::log!("[virtual-geometry] {}: {error}\n", path.display()),
            }
        }
        all.groups_at = all.tables.len();
        all.tables.extend(groups);
        all
    }
    fn page(&self, page: u32) -> Option<Box<[u32]>> {
        use std::os::windows::fs::FileExt;
        let (file, from, to) = self.at[page as usize];
        let mut packed = vec![0u8; (to - from) as usize];
        let mut done = 0;
        while done < packed.len() {
            match self.files[file as usize].seek_read(&mut packed[done..], from + done as u64) {
                Ok(n) if n != 0 => done += n,
                _ => return None,
            }
        }
        let mut out = vec![0u32; PAGE / 4].into_boxed_slice();
        // SAFETY: a page's room, and as many packed bytes as it says.
        (unsafe { cvr_vgg_unpack(packed.as_ptr(), packed.len() as u64, out.as_mut_ptr()) } != 0).then_some(out)
    }
    fn needs(&self, page: u32) -> &[u32] {
        &self.on[self.first[page as usize] as usize..self.first[page as usize + 1] as usize]
    }
}
static LIBRARY: OnceLock<Option<Arc<Library>>> = OnceLock::new();
/// All files there are; read once, by whoever asks first.
fn library() -> Option<&'static Arc<Library>> {
    LIBRARY
        .get_or_init(|| {
            say(0, 1);
            let all = Library::open(&crate::virtual_geometry::diagnostics::mapping_log_path().with_file_name("..").join("dense"));
            say(1, all.dense.iter().map(|d| d.triangles).sum());
            say(13, all.files.len() as u64);
            say(0, if all.files.is_empty() { 3 } else { 2 });
            (!all.files.is_empty()).then(|| Arc::new(all))
        })
        .as_ref()
}

// ---- what it stands for

/// Where in a vertex, all streams one behind the other, what is written is.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Layout {
    size: u32,
    position: u32,
    normal: u32,
    tangent: u32,
    texture: [u32; 2],
    colour: u32,
}
const NONE: u32 = u32::MAX;
/// `elements`: five bytes each: packing, usage, its number, stream, 0 for a vertex'; `strides`: 0 for a stream there is not.
fn layout_of(elements: &[u8], strides: [u32; 4]) -> Option<Layout> {
    if strides.iter().any(|s| s % 4 != 0) {
        return None;
    }
    let begin: [u32; 4] = core::array::from_fn(|i| strides[..i].iter().sum());
    let mut l = Layout { size: strides.iter().sum(), position: NONE, normal: NONE, tangent: NONE, texture: [NONE; 2], colour: NONE };
    let mut at = [0u32; 4];
    for e in elements.chunks_exact(5) {
        if e[0] == 0 || e[0] == 255 {
            break;
        }
        let stream = usize::from(e[3]);
        if e[4] != 0 || stream >= 4 {
            continue;
        }
        let bytes = match e[0] {
            5 | 13 => 8,
            3 | 4 | 7 | 14 | 17 | 22 | 25 | 26 | 28 => 4,
            _ => return None,
        };
        let here = begin[stream] + at[stream];
        at[stream] += bytes;
        if at[stream] > strides[stream] {
            return None;
        }
        match (e[1], e[2], e[0]) {
            (1, 0, 13) => l.position = here,
            (2, 0, 28) => l.normal = here,
            (3, 0, 28) => l.tangent = here,
            (5, n @ (0 | 1), 4) => l.texture[usize::from(n)] = here,
            (6, 0, 22) => l.colour = here,
            _ => {}
        }
    }
    (l.position != NONE && l.size <= 64).then_some(l)
}
/// A chunk of a mesh that is in the game's memory now, and the file it is drawn from.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Target {
    dense: u32,
    layout: Layout,
    scale: [f32; 3],
    offset: [f32; 3],
}
static TARGETS: RwLock<Vec<Target>> = RwLock::new(Vec::new());

/// There are files: a mesh that was read back may have one.
pub fn any() -> bool {
    CyberpunkVR_VirtualGeometryGiant.load(Relaxed) != 0 && library().is_some()
}
/// The builder has read a mesh: this chunk of it is drawn from a file from now on, if it has one.
pub fn known(e: &Entry, key: cache::Key, chunk: &BuildChunk, streams: &Streams) {
    let Some(&dense) = library().and_then(|l| l.of.get(&(key, e.sub.into()))) else { return };
    let Some(layout) = layout_of(&chunk.elements, streams.stride) else { return };
    let three = |v: &[f32; 4]| [v[0], v[1], v[2]];
    let target = Target { dense, layout, scale: three(&chunk.quant_scale), offset: three(&chunk.quant_offset) };
    if !target.scale.iter().all(|s| *s > 0.0) {
        return;
    }
    let mut all = TARGETS.write().unwrap_or_else(|e| e.into_inner());
    let n = all.iter().position(|t| *t == target).unwrap_or_else(|| {
        all.push(target);
        all.len() - 1
    });
    say(15, all.len() as u64);
    drop(all);
    e.large.store(n as u32 + 1, Release);
}
/// How far the surface it is drawn with is off the engine's, for the finer levels' choice (finer.rs).
pub fn relief(key: cache::Key, sub: u32) -> f32 {
    LIBRARY.get().and_then(|l| l.as_ref()).and_then(|l| l.of.get(&(key, sub)).map(|n| l.dense[*n as usize].relief)).unwrap_or(0.0)
}
/// What this instance is drawn from (a number, for `Job`): the same answer for all passes of a frame, but for the first after
/// the builder said so. 0: nothing.
#[inline]
pub fn of(e: &Entry, transform: &[u32; 12]) -> u32 {
    let n = e.large.load(Relaxed);
    if n == 0 || CyberpunkVR_VirtualGeometryGiant.load(Relaxed) == 0 || !even(transform) {
        return 0;
    }
    n
}
/// The transform stretches all ways alike: what an error comes to in the world is one number.
fn even(transform: &[u32; 12]) -> bool {
    let column = |k: usize| -> [f32; 3] { core::array::from_fn(|r| f32::from_bits(transform[4 * r + k])) };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (a, b, c) = (column(0), column(1), column(2));
    let long = [dot(a, a), dot(b, b), dot(c, c)];
    let most = long[0].max(long[1]).max(long[2]);
    most.is_finite() && most > 1.1e-8 && most < 1e9 && long[0].min(long[1]).min(long[2]) >= most * 0.998 && [dot(a, b), dot(b, c), dot(c, a)].iter().all(|d| d.abs() <= most * 0.001)
}

// ---- where it is seen from, in its own space

#[derive(Clone, Copy, Debug, PartialEq)]
struct Local {
    planes: [[f32; 4]; 10],
    eyes: [[f32; 3]; 2],
    /// The held camera's axes (of unit length) and place, and how much of the world a unit of this space is.
    axes: [[f32; 3]; 3],
    held: [f32; 3],
    unit: f32,
    /// It is turned inside out.
    mirrored: bool,
}
/// `fit`: from the file's space into the chunk's: where, and how large. None: a transform that stretches one way more than
/// another (what an error comes to in the world is not one number then).
fn local(transform: &[u32; 12], fit: [f32; 4], seen: &Seen) -> Option<Local> {
    let m: [[f32; 3]; 3] = core::array::from_fn(|r| core::array::from_fn(|k| f32::from_bits(transform[4 * r + k])));
    let at: [f32; 3] = core::array::from_fn(|r| (transform[4 * r + 3] as i32).wrapping_sub(seen.origin[r]) as f32 * UNIT);
    let column = |k: usize| [m[0][k], m[1][k], m[2][k]];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (a, b, c) = (column(0), column(1), column(2));
    let of = [cross(b, c), cross(c, a), cross(a, b)];
    let determinant = dot(a, of[0]);
    if !(determinant.abs() > 1e-12) {
        return None;
    }
    if !even(transform) {
        return None;
    }
    let unit = dot(a, a).max(dot(b, b)).max(dot(c, c)).sqrt() * fit[3];
    let planes = core::array::from_fn(|i| {
        let p = seen.planes[i / 5][i % 5];
        let n = [p[0], p[1], p[2]];
        // over the chunk's points, then over the file's
        let inner: [f32; 3] = core::array::from_fn(|k| dot(n, column(k)));
        let far = dot(n, at) + p[3] + dot(inner, [fit[0], fit[1], fit[2]]);
        let length = dot(inner, inner).sqrt() * fit[3];
        let s = if length > 1e-12 { 1.0 / length } else { 0.0 };
        [inner[0] * fit[3] * s, inner[1] * fit[3] * s, inner[2] * fit[3] * s, far * s]
    });
    let inside = |from_origin: [f32; 3]| -> [f32; 3] {
        let to: [f32; 3] = core::array::from_fn(|r| from_origin[r] - at[r]);
        core::array::from_fn(|k| (dot(of[k], to) / determinant - fit[k]) / fit[3])
    };
    let eyes = core::array::from_fn(|e| inside([seen.eyes[e][0], seen.eyes[e][1], seen.eyes[e][2]]));
    let held = inside(core::array::from_fn(|r| seen.held[r].wrapping_sub(seen.origin[r]) as f32 * UNIT));
    let axes = seen.axes.map(|x| {
        let inner: [f32; 3] = core::array::from_fn(|k| dot([x[0], x[1], x[2]], column(k)));
        let length = dot(inner, inner).sqrt().max(1e-12);
        inner.map(|v| v / length)
    });
    Some(Local { planes, eyes, axes, held, unit, mirrored: determinant < 0.0 })
}

// ---- the pages

#[derive(Default)]
struct Reads {
    asked: Mutex<(VecDeque<u32>, bool)>,
    some: Condvar,
    #[allow(clippy::type_complexity)]
    read: Mutex<Vec<(u32, Option<Box<[u32]>>)>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Absent,
    Asked,
    There,
    /// It could not be read: whoever needs it goes without.
    Lost,
}
struct Residency {
    state: Vec<State>,
    place: Vec<u32>,
    used: Vec<u32>,
    /// Pages in the pool that depend on it.
    holders: Vec<u32>,
    free: Vec<u32>,
    places: usize,
    there: Vec<u32>,
    ready: Vec<(u32, Box<[u32]>)>,
    /// Where the pool or the lists cannot hold what is asked for, larger errors are allowed, until they can.
    pressure: f32,
    short_of: u32,
    too_little: f32,
}
#[derive(Default)]
struct Step {
    load: Vec<(u32, Box<[u32]>)>,
    /// Page, and its place and one, or 0.
    table: Vec<(u32, u32)>,
}
impl Residency {
    fn new(pages: u32, places: u32) -> Self {
        let n = pages as usize;
        Residency { state: vec![State::Absent; n], place: vec![0; n], used: vec![0; n], holders: vec![0; n], free: (0..places).rev().collect(), places: places as usize, there: Vec::new(), ready: Vec::new(), pressure: 1.0, short_of: 0, too_little: 1.0 }
    }
    /// With all it depends on, which has to be there before it.
    fn ask(&mut self, source: &Library, page: u32, now: u32, out: &mut Vec<u32>) {
        let mut stack = vec![page];
        while let Some(p) = stack.pop() {
            self.used[p as usize] = self.used[p as usize].max(now);
            if self.state[p as usize] == State::Absent {
                self.state[p as usize] = State::Asked;
                out.push(p);
                stack.extend_from_slice(source.needs(p));
            }
        }
    }
    fn short(&mut self, now: u32) {
        if self.short_of != now {
            self.short_of = now;
            self.pressure = (self.pressure * 1.03).min(64.0);
            self.too_little = self.pressure;
        }
    }
    /// What this frame's list does. `held`: the last pages of the files that are drawn from now, which do not go.
    fn step(&mut self, source: &Library, held: &[u32], now: u32) -> Step {
        let mut step = Step::default();
        held.iter().for_each(|p| self.used[*p as usize] = self.used[*p as usize].max(now));
        // what others depend on lies behind them in the file
        self.ready.sort_unstable_by_key(|r| core::cmp::Reverse(r.0));
        let mut old: Option<Vec<u32>> = None;
        let mut later = Vec::new();
        for (page, bytes) in core::mem::take(&mut self.ready) {
            let p = page as usize;
            if step.load.len() == LOADS || source.needs(page).iter().any(|n| self.state[*n as usize] != State::There) {
                later.push((page, bytes));
                continue;
            }
            if self.free.is_empty() {
                let old = old.get_or_insert_with(|| {
                    let mut v: Vec<u32> = self.there.iter().copied().filter(|p| self.used[*p as usize].saturating_add(8) < now).collect();
                    v.sort_unstable_by_key(|p| (core::cmp::Reverse(self.used[*p as usize]), core::cmp::Reverse(*p)));
                    v
                });
                while let Some(q) = old.pop() {
                    let i = q as usize;
                    if self.state[i] != State::There || self.holders[i] != 0 {
                        continue;
                    }
                    self.state[i] = State::Absent;
                    self.free.push(self.place[i]);
                    source.needs(q).iter().for_each(|n| self.holders[*n as usize] -= 1);
                    step.table.push((q, 0));
                    CyberpunkVR_VirtualGeometryGiantState[9].fetch_add(1, Relaxed);
                    break;
                }
            }
            let Some(to) = self.free.pop() else {
                // no room: whoever needs it asks again
                self.state[p] = State::Absent;
                CyberpunkVR_VirtualGeometryGiantState[10].fetch_add(1, Relaxed);
                self.short(now);
                continue;
            };
            self.state[p] = State::There;
            self.place[p] = to;
            self.used[p] = self.used[p].max(now);
            source.needs(page).iter().for_each(|n| self.holders[*n as usize] += 1);
            self.there.push(page);
            step.table.push((page, to + 1));
            step.load.push((to, bytes));
            CyberpunkVR_VirtualGeometryGiantState[8].fetch_add(1, Relaxed);
        }
        self.ready = later;
        if old.is_some() {
            let state = &self.state;
            self.there.retain(|p| state[*p as usize] == State::There);
        }
        if self.pressure > 1.0 && now % 16 == 0 && self.short_of + 32 < now {
            // back, while a good part of the pool is of no use to anybody
            let idle = self.free.len() + self.there.iter().filter(|p| self.used[**p as usize].saturating_add(8) < now && self.holders[**p as usize] == 0).count();
            let least = if self.short_of + 900 < now { 1.0 } else { self.too_little * 1.05 };
            if idle * 5 > self.places {
                self.pressure = (self.pressure * 0.97).max(least.min(self.pressure)).max(1.0);
            }
        }
        say(7, self.there.len() as u64);
        say(11, (self.pressure * 1000.0) as u64);
        step
    }
}

// ---- on the GPU

/// (vg_giant.hlsl `Frame`)
#[repr(C)]
#[derive(Clone, Copy)]
struct Constants {
    stamp: u32,
    instances: u32,
    queue_room: u32,
    group_room: u32,
    visible_room: u32,
    feedback_room: u32,
    vertex_room: u32,
    index_room: u32,
    first_vertex: u32,
    first_index: u32,
    cursor: u32,
    fresh: u32,
}
/// (vg_giant.hlsl `INSTANCE`)
#[repr(C)]
#[derive(Clone, Copy)]
struct Instance {
    planes: [[f32; 4]; 10],
    eyes: [[f32; 4]; 2],
    axes: [[f32; 4]; 3],
    held: [f32; 4],
    fit: [f32; 4],
    scale: [f32; 3],
    step: f32,
    offset: [f32; 3],
    how: u32,
    size: u32,
    at_position: u32,
    at_normal: u32,
    at_tangent: u32,
    at_texture: [u32; 2],
    at_colour: u32,
    flip: u32,
    middle: [i32; 3],
    radius: f32,
    cut: u32,
    whole: u32,
    base: [u32; 3],
    unused: [u32; 3],
}
const _: () = assert!(size_of::<Instance>() == 384);

const COUNTERS_AT: usize = 256;
const ARGS_AT: usize = COUNTERS_AT + COUNTERS;
const TABLE_AT: usize = ARGS_AT + 16;
const EACH_AT: usize = 4096;
const QUEUE_AT: usize = EACH_AT + MOST * size_of::<Instance>();
const PAGES_AT: usize = 2 * PAGE;
const _: () = assert!(size_of::<Constants>() <= COUNTERS_AT && TABLE_AT + (LOADS + LOADS) * 4 <= EACH_AT && QUEUE_AT + MOST * ROOTS as usize * 8 <= PAGES_AT);
const UPLOAD: usize = PAGES_AT + LOADS * PAGE;
/// Of the counters, those that are about the whole walk.
const TOLD: usize = 64;
const BACK: usize = 256 + FEEDBACK as usize * 4;

/// What a walk needs of the processor's, until the GPU is through with it.
struct Slot {
    upload: ID3D12Resource,
    data: *mut u8,
    back: ID3D12Resource,
    back_data: *const u32,
    fence: u64,
}
impl Slot {
    unsafe fn new(device: &ID3D12Device) -> Option<Self> {
        let upload = buffer(device, D3D12_HEAP_TYPE_UPLOAD, UPLOAD, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG giant upload"))?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, BACK, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG giant back"))?;
        let (mut data, mut back_data): (*mut c_void, *mut c_void) = (core::ptr::null_mut(), core::ptr::null_mut());
        upload.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
        back.Map(0, None, Some(&mut back_data)).ok()?;
        Some(Slot { upload, data: data.cast(), back, back_data: back_data.cast(), fence: 0 })
    }
}
/// Slots there are at first, and at most (1.2 MB each). A frame has two or three walks, and three or four frames may be on
/// their way; when the GPU falls behind there are more.
const SLOTS: usize = 8;
const MOST_SLOTS: usize = 32;
/// Walks one submission may have: of its own frame's instances and of those of the one before.
const WALKS: usize = 2;
struct Live {
    device: usize,
    source: Arc<Library>,
    /// Of a file: when it was last drawn from; 0: never.
    drawn: Vec<u32>,
    residency: Residency,
    reads: Arc<Reads>,
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    pool: ID3D12Resource,
    nodes: ID3D12Resource,
    groups: ID3D12Resource,
    each: ID3D12Resource,
    resident: ID3D12Resource,
    /// The shader's u0..u6: queue, wanted, visible, counters, stamps, feedback, arguments.
    work: Vec<ID3D12Resource>,
    vertices: ID3D12Resource,
    indices: ID3D12Resource,
    /// The tables on their way, until the list that copies them is over.
    tables: Option<(ID3D12Resource, u64)>,
    slots: Vec<Slot>,
    stamp: u32,
    last: u64,
    /// The book whose walks wrote what is in each part of the output (once.rs).
    rings: [u64; RING],
}
// SAFETY: free-threaded objects and their memory, used under the lock around the whole.
unsafe impl Send for Live {}
impl Drop for Live {
    fn drop(&mut self) {
        self.reads.asked.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.reads.some.notify_all();
    }
}
static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Others the GPU may still read (none so far: there is one for a device).
static GONE: Mutex<Vec<Live>> = Mutex::new(Vec::new());

/// Where the commands find what a walk of the file's has written out.
#[derive(Clone, Copy, Default)]
pub struct Lists {
    pub indices: u64,
    pub vertices: u64,
    pub bytes: u32,
}

const TURN: usize = 0;
const NODES: usize = 1;
const GROUPS: usize = 2;
const CLUSTERS: usize = 3;
const DRAWS: usize = 4;
const PLACE: usize = 5;
const DECODE: usize = 6;
static SHADERS: [&[u8]; 7] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_turn.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_nodes.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_groups.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_clusters.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_draws.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_place.dxil")),
    include_bytes!(concat!(env!("OUT_DIR"), "/vg_giant_decode.dxil")),
];

impl Live {
    unsafe fn create(device: &ID3D12Device, source: Arc<Library>) -> Option<Self> {
        use windows::core::Interface;
        let (root, first) = compute(device, SHADERS[0], 1, 1, 5, 10)?;
        let mut pipelines = vec![first];
        for shader in &SHADERS[1..] {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: shader.as_ptr().cast(), BytecodeLength: shader.len() },
                ..Default::default()
            };
            pipelines.push(device.CreateComputePipelineState(&desc).ok()?);
        }
        let read = |bytes: usize, name| buffer_for(Kind::Large, device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE, name);
        let open = |bytes: usize, name| buffer_for(Kind::Large, device, D3D12_HEAP_TYPE_DEFAULT, bytes.max(256), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, name);
        let pages = source.pages as usize;
        // its pages have what the rest leaves of the mode's memory, 256 MB at most
        let rest = VERTICES as usize * RING + INDICES as usize * RING * 4 + source.tables.len() + pages * 8 + QUEUE as usize * 8 + WANTED as usize * 8 + VISIBLE as usize * 16 + (1 << 20);
        // (64 MB for what the ordinary trees may still grow into)
        let places = (memory::left() as usize).saturating_sub(rest + (64 << 20)) / PAGE;
        if places < 64 {
            return None;
        }
        let places = places.min(256 * 16).min(pages.max(16)) as u32;
        let work = vec![
            open(QUEUE as usize * 8, w!("CVR VG giant queue"))?,
            open(WANTED as usize * 8, w!("CVR VG giant groups wanted"))?,
            open(VISIBLE as usize * 16, w!("CVR VG giant clusters left"))?,
            open(COUNTERS, w!("CVR VG giant counters"))?,
            open(pages * 4 + RING * 8, w!("CVR VG giant stamps"))?,
            open(FEEDBACK as usize * 4, w!("CVR VG giant feedback"))?,
            open(256, w!("CVR VG giant arguments"))?,
        ];
        let mut slots = Vec::new();
        for _ in 0..SLOTS {
            slots.push(Slot::new(device)?);
        }
        let tables = buffer(device, D3D12_HEAP_TYPE_UPLOAD, source.tables.len(), D3D12_RESOURCE_FLAG_NONE, w!("CVR VG giant tables"))?;
        let mut to: *mut c_void = core::ptr::null_mut();
        tables.Map(0, Some(&D3D12_RANGE::default()), Some(&mut to)).ok()?;
        core::ptr::copy_nonoverlapping(source.tables.as_ptr(), to.cast(), source.tables.len());
        let reads = Arc::new(Reads::default());
        for _ in 0..2 {
            let (reads, source) = (reads.clone(), source.clone());
            let _ = std::thread::Builder::new().name("cvr-vg-giant-pages".into()).spawn(move || loop {
                let page = {
                    let mut asked = reads.asked.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if asked.1 {
                            return;
                        }
                        match asked.0.pop_front() {
                            Some(p) => break p,
                            None => asked = reads.some.wait(asked).unwrap_or_else(|e| e.into_inner()),
                        }
                    }
                };
                let bytes = source.page(page);
                reads.read.lock().unwrap_or_else(|e| e.into_inner()).push((page, bytes));
            });
        }
        Some(Live {
            device: device.as_raw() as usize,
            drawn: vec![0; source.dense.len()],
            residency: Residency::new(source.pages, places),
            reads,
            root,
            pipelines,
            pool: read(places as usize * PAGE, w!("CVR VG giant pool"))?,
            nodes: read(source.groups_at, w!("CVR VG giant nodes"))?,
            groups: read(source.tables.len() - source.groups_at, w!("CVR VG giant groups"))?,
            each: read(MOST * size_of::<Instance>(), w!("CVR VG giant instances"))?,
            resident: read(pages * 4, w!("CVR VG giant pages that are there"))?,
            work,
            vertices: open(VERTICES as usize * RING, w!("CVR VG giant vertices"))?,
            indices: open(INDICES as usize * RING * 4, w!("CVR VG giant indices"))?,
            tables: Some((tables, 0)),
            slots,
            stamp: 0,
            last: 0,
            rings: [u64::MAX; RING],
            source,
        })
    }
    /// What the GPU said of the frames it is through with, and the pages that came.
    unsafe fn hear(&mut self, done: u64) {
        let mut ask = Vec::new();
        for i in 0..self.slots.len() {
            let s = &mut self.slots[i];
            if s.fence == 0 || s.fence > done || done == u64::MAX {
                continue;
            }
            s.fence = 0;
            let word = |at: usize| core::ptr::read_volatile(s.back_data.add(at));
            let counters: [u32; TOLD / 4] = core::array::from_fn(word);
            let told: Vec<u32> = (0..counters[5].min(FEEDBACK) as usize).map(|k| word(64 + k)).collect();
            for (what, at) in [(2, 12), (3, 4), (4, 6), (5, 9), (6, 10)] {
                say(what, u64::from(if at == 12 { counters[12] / 3 } else { counters[at] }));
            }
            let now = self.stamp;
            for t in told {
                let page = t & 0x7FFF_FFFF;
                if page >= self.source.pages {
                    continue;
                }
                if t >> 31 != 0 {
                    self.residency.ask(&self.source, page, now, &mut ask);
                } else if self.residency.used[page as usize] < now {
                    self.residency.used[page as usize] = now;
                }
            }
            if counters[10] != 0 {
                self.residency.short(now);
            }
        }
        // (the last page of a file is what it is drawn from while nothing else of it is there)
        for (d, _) in self.source.dense.iter().zip(&self.drawn).filter(|d| *d.1 == self.stamp) {
            self.residency.ask(&self.source, d.last, self.stamp, &mut ask);
        }
        if !ask.is_empty() {
            self.reads.asked.lock().unwrap_or_else(|e| e.into_inner()).0.extend(ask);
            self.reads.some.notify_all();
        }
        for (page, bytes) in core::mem::take(&mut *self.reads.read.lock().unwrap_or_else(|e| e.into_inner())) {
            match bytes {
                Some(b) => self.residency.ready.push((page, b)),
                None => self.residency.state[page as usize] = State::Lost,
            }
        }
    }
    /// There are slots for a submission's walks, made if need be.
    unsafe fn room(&mut self, device: &ID3D12Device, done: u64) -> bool {
        self.hear(done);
        while self.slots.iter().filter(|s| s.fence == 0).count() < WALKS {
            let Some(s) = (self.slots.len() < MOST_SLOTS).then(|| Slot::new(device)).flatten() else { return false };
            self.slots.push(s);
        }
        say(17, self.slots.len() as u64);
        true
    }
    /// `jobs`: `MOST` at most; `book`: the one they are of, and its serial. `first_walk`: true on the first giant walk
    /// recorded into `list` (resources start in `COMMON`), false on subsequent walks in the same list.
    #[allow(clippy::too_many_arguments)]
    unsafe fn record(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, dispatch: &ID3D12CommandSignature, results: (&ID3D12Resource, D3D12_RESOURCE_STATES), jobs: &[Job], seen: &Seen, book: (usize, u64), fence: u64, done: u64, first_walk: bool) -> Option<Lists> {
        use D3D12_RESOURCE_STATE_COMMON as COMMON;
        use D3D12_RESOURCE_STATE_COPY_DEST as WRITTEN;
        use D3D12_RESOURCE_STATE_COPY_SOURCE as COPIED;
        use D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT as ARGUMENT;
        use D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE as READ;
        use D3D12_RESOURCE_STATE_UNORDERED_ACCESS as OPEN;
        let source = self.source.clone();
        let mut instances = Vec::with_capacity(jobs.len());
        let mut roots: Vec<u32> = Vec::new();
        let mut touched_dense: Vec<usize> = Vec::with_capacity(jobs.len());
        {
            let targets = TARGETS.read().unwrap_or_else(|e| e.into_inner());
            for job in jobs {
                let target = targets.get((job.large as usize).checked_sub(1)?)?;
                let d = &source.dense[target.dense as usize];
                let i = instance(job, target, d, seen, self.residency.pressure)?;
                roots.extend((0..d.roots).flat_map(|r| [instances.len() as u32, d.base[0] + r]));
                touched_dense.push(target.dense as usize);
                instances.push(i);
            }
        }
        self.hear(done);
        let slot = match self.slots.iter().position(|s| s.fence == 0) {
            Some(slot) => slot,
            None if self.slots.len() < MOST_SLOTS => {
                self.slots.push(Slot::new(device)?);
                say(17, self.slots.len() as u64);
                self.slots.len() - 1
            }
            None => return None,
        };
        self.stamp += 1;
        for (idx, (&dense_idx, i)) in touched_dense.iter().zip(&instances).enumerate() {
            self.drawn[dense_idx] = self.stamp;
            if let Some(to) = CyberpunkVR_VirtualGeometryGiantWhere.get(4 * idx..4 * idx + 4) {
                (0..3).for_each(|k| to[k].store((f64::from(i.middle[k]) * f64::from(UNIT) * 1000.0) as i64, Relaxed));
                to[3].store(dense_idx as i64, Relaxed);
            }
        }
        let held: Vec<u32> = source.dense.iter().zip(&self.drawn).filter(|d| *d.1 != 0 && d.1 + 600 > self.stamp).map(|d| d.0.last).collect();
        let step = self.residency.step(&source, &held, self.stamp);
        let s = &mut self.slots[slot];
        s.fence = fence;
        self.last = fence;
        let put = |at: usize, bytes: &[u8]| core::ptr::copy_nonoverlapping(bytes.as_ptr(), s.data.add(at), bytes.len());
        let words = |w: &[u32]| core::slice::from_raw_parts(w.as_ptr().cast::<u8>(), size_of_val(w));

        // ---- what came, and what went
        if let Some((tables, until)) = self.tables.as_mut() {
            if *until == 0 {
                *until = fence;
                let all = [(&self.nodes, 0, source.groups_at), (&self.groups, source.groups_at, source.tables.len() - source.groups_at)];
                let before = if first_walk { COMMON } else { READ };
                list.ResourceBarrier(&all.map(|(to, ..)| transition(to, before, WRITTEN)));
                for (to, from, bytes) in all {
                    list.CopyBufferRegion(to, 0, &*tables, from as u64, bytes as u64);
                }
                list.ResourceBarrier(&all.map(|(to, ..)| transition(to, WRITTEN, READ)));
            }
        }
        if self.tables.as_ref().is_some_and(|t| t.1 <= done && t.1 != fence) {
            self.tables = None;
        }
        if !step.table.is_empty() {
            let before = if first_walk { COMMON } else { READ };
            list.ResourceBarrier(&[transition(&self.pool, before, WRITTEN), transition(&self.resident, before, WRITTEN)]);
            for (k, (to, bytes)) in step.load.iter().enumerate() {
                put(PAGES_AT + k * PAGE, words(bytes));
                list.CopyBufferRegion(&self.pool, u64::from(*to) * PAGE as u64, &s.upload, (PAGES_AT + k * PAGE) as u64, PAGE as u64);
            }
            for (k, (page, is)) in step.table.iter().enumerate() {
                put(TABLE_AT + k * 4, &is.to_le_bytes());
                list.CopyBufferRegion(&self.resident, u64::from(*page) * 4, &s.upload, (TABLE_AT + k * 4) as u64, 4);
            }
            list.ResourceBarrier(&[transition(&self.pool, WRITTEN, READ), transition(&self.resident, WRITTEN, READ)]);
        }

        // ---- the walk
        let ring = book.0 % RING;
        let constants = Constants {
            stamp: self.stamp,
            instances: instances.len() as u32,
            queue_room: QUEUE,
            group_room: WANTED,
            visible_room: VISIBLE,
            feedback_room: FEEDBACK,
            vertex_room: VERTICES,
            index_room: INDICES,
            first_vertex: ring as u32 * VERTICES,
            first_index: ring as u32 * INDICES,
            cursor: source.pages * 4 + ring as u32 * 8,
            fresh: (core::mem::replace(&mut self.rings[ring], book.1) != book.1).into(),
        };
        put(0, core::slice::from_raw_parts((&raw const constants).cast::<u8>(), size_of::<Constants>()));
        let mut counters = [0u32; COUNTERS / 4];
        let items = roots.len() as u32 / 2;
        (counters[1], counters[2]) = (items, items);
        put(COUNTERS_AT, words(&counters));
        put(ARGS_AT, words(&[items.div_ceil(64), 1, 1]));
        put(QUEUE_AT, words(&roots));
        put(EACH_AT, core::slice::from_raw_parts(instances.as_ptr().cast::<u8>(), size_of_val(&instances[..])));
        let [queue, wanted, visible, count, stamps, feedback, args] = &self.work[..] else { return None };
        let written = |r: &ID3D12Resource| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: core::mem::transmute_copy(r) }) },
        };
        list.ResourceBarrier(&[
            transition(count, if first_walk { COMMON } else { COPIED }, WRITTEN),
            transition(args, if first_walk { COMMON } else { ARGUMENT }, WRITTEN),
            transition(queue, if first_walk { COMMON } else { OPEN }, WRITTEN),
            transition(&self.each, if first_walk { COMMON } else { READ }, WRITTEN),
        ]);
        list.CopyBufferRegion(queue, 0, &s.upload, QUEUE_AT as u64, size_of_val(&roots[..]) as u64);
        list.CopyBufferRegion(&self.each, 0, &s.upload, EACH_AT as u64, size_of_val(&instances[..]) as u64);
        list.CopyBufferRegion(count, 0, &s.upload, COUNTERS_AT as u64, COUNTERS as u64);
        list.CopyBufferRegion(args, 0, &s.upload, ARGS_AT as u64, 12);
        let mut begin = [
            transition(count, WRITTEN, OPEN),
            transition(args, WRITTEN, ARGUMENT),
            transition(queue, WRITTEN, OPEN),
            transition(&self.each, WRITTEN, READ),
            if first_walk { transition(wanted, COMMON, OPEN) } else { written(wanted) },
            if first_walk { transition(visible, COMMON, OPEN) } else { written(visible) },
            if first_walk { transition(stamps, COMMON, OPEN) } else { written(stamps) },
            transition(feedback, if first_walk { COMMON } else { COPIED }, OPEN),
            transition(&self.vertices, if first_walk { COMMON } else { D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER }, OPEN),
            transition(&self.indices, if first_walk { COMMON } else { D3D12_RESOURCE_STATE_INDEX_BUFFER }, OPEN),
            transition(results.0, results.1, OPEN),
        ];
        list.ResourceBarrier(&begin);
        let _ = &mut begin;
        list.SetComputeRootSignature(&self.root);
        list.SetComputeRootConstantBufferView(1, s.upload.GetGPUVirtualAddress());
        for (i, r) in [&self.pool, &self.nodes, &self.groups, &self.each, &self.resident].into_iter().enumerate() {
            list.SetComputeRootShaderResourceView(2 + i as u32, r.GetGPUVirtualAddress());
        }
        for (i, r) in self.work.iter().chain([&self.vertices, &self.indices, results.0]).enumerate() {
            list.SetComputeRootUnorderedAccessView(7 + i as u32, r.GetGPUVirtualAddress());
        }
        let indirect = |which: usize| {
            list.SetPipelineState(&self.pipelines[which]);
            list.ExecuteIndirect(dispatch, 1, args, 0, None, 0);
        };
        let single = |which: usize| {
            list.ResourceBarrier(&[transition(args, ARGUMENT, OPEN)]);
            list.SetPipelineState(&self.pipelines[which]);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(args, OPEN, ARGUMENT)]);
        };
        for round in 0..ROUNDS {
            if round != 0 {
                single(TURN);
                list.ResourceBarrier(&[written(count)]);
            }
            indirect(NODES);
            list.ResourceBarrier(&[written(queue), written(count)]);
        }
        single(GROUPS);
        list.ResourceBarrier(&[written(wanted), written(count)]);
        indirect(CLUSTERS);
        list.ResourceBarrier(&[written(visible), written(count)]);
        single(DRAWS);
        list.SetPipelineState(&self.pipelines[PLACE]);
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[written(count)]);
        indirect(DECODE);
        list.ResourceBarrier(&[
            transition(&self.vertices, OPEN, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER),
            transition(&self.indices, OPEN, D3D12_RESOURCE_STATE_INDEX_BUFFER),
            transition(results.0, OPEN, READ),
            transition(count, OPEN, COPIED),
            transition(feedback, OPEN, COPIED),
        ]);
        list.CopyBufferRegion(&s.back, 0, count, 0, TOLD as u64);
        list.CopyBufferRegion(&s.back, 256, feedback, 0, u64::from(FEEDBACK) * 4);
        CyberpunkVR_VirtualGeometryGiantState[12].fetch_add(1, Relaxed);
        // (a frame in which the engine records everything itself, to compare, shows the chunks)
        #[cfg(feature = "rust-build")]
        crate::engine_single_pass_rules::postpone(crate::engine_single_pass::frame());
        say(14, instances.len() as u64);
        Some(self.lists())
    }
    unsafe fn lists(&self) -> Lists {
        Lists { indices: self.indices.GetGPUVirtualAddress(), vertices: self.vertices.GetGPUVirtualAddress(), bytes: VERTICES * RING as u32 }
    }
}

/// Which way a file's triangles go round where they are drawn: whether they are turned for it; whether what is turned away from
/// an eye is not drawn, so that its clusters may be left out.
///
/// In every file they go round counterclockwise, seen from outside. Where the chunk they stand for does not, they are turned
/// (`TURNED`): then its pipelines draw of them what they draw of it. Pipelines of `JOB_OTHER_SIDE` draw the side a triangle
/// goes round clockwise on, the others the other one, and a mirrored instance goes round the other way.
fn round(kinds: u32, job: u32, mirrored: bool) -> (bool, bool) {
    let flip = kinds & TURNED != 0;
    (flip, job & super::JOB_BOTH_SIDES == 0 && ((job & super::JOB_OTHER_SIDE != 0) == mirrored) != flip)
}

/// What the shader is told of an instance; None: nothing it can be drawn by.
fn instance(job: &Job, target: &Target, d: &Dense, seen: &Seen, pressure: f32) -> Option<Instance> {
    let fit = if d.kinds & FIT != 0 {
        // all of it within what the chunk's positions can say
        let size = target.scale.iter().copied().fold(f32::INFINITY, f32::min) * 0.98 / d.radius;
        [target.offset[0] - d.center[0] * size, target.offset[1] - d.center[1] * size, target.offset[2] - d.center[2] * size, size]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let view = local(&job.transform, fit, seen)?;
    let l = &target.layout;
    let row = |r: usize| -> f32 { (0..3).map(|k| f32::from_bits(job.transform[4 * r + k]) * (fit[k] + fit[3] * d.center[k])).sum() };
    let (flip, facing) = round(d.kinds, job.flags, view.mirrored);
    Some(Instance {
        planes: view.planes,
        eyes: [
            [view.eyes[0][0], view.eyes[0][1], view.eyes[0][2], seen.axes[2][3] * pressure],
            [view.eyes[1][0], view.eyes[1][1], view.eyes[1][2], 0.02 / view.unit],
        ],
        // (how far an eye is turned away from the held camera is in the last word of the first eye)
        axes: [[0, 1], [1, 1], [2, 0]].map(|[i, own]| [view.axes[i][0], view.axes[i][1], view.axes[i][2], if own == 1 { seen.axes[i][3] } else { seen.eyes[0][3] }]),
        held: [view.held[0], view.held[1], view.held[2], seen.slack / view.unit],
        fit,
        scale: target.scale,
        step: d.step,
        offset: target.offset,
        how: seen.how & super::IN_VIEW | if facing && seen.how & super::FACING != 0 { 2 } else { 0 },
        size: l.size,
        at_position: l.position,
        at_normal: l.normal,
        at_tangent: l.tangent,
        at_texture: l.texture,
        at_colour: l.colour,
        flip: flip.into(),
        middle: core::array::from_fn(|r| (job.transform[4 * r + 3] as i32).wrapping_add((row(r) / UNIT) as i32)),
        radius: d.radius * fit[3] * job.stretch * 1.001,
        cut: job.cut,
        whole: job.whole,
        base: d.base,
        unused: [0; 3],
    })
}

/// The walks of these instances (`MOST` at most), all of one book, into the list; `results`: where it says what it left, and
/// that buffer's state (it is READ afterwards); `book`: which one, and its serial; `fence`: what the queue's fence comes to when
/// the list is over, `done`: what it is at. None: nothing may be drawn by them.
///
/// # Safety
/// An open list of the device's, without a compute root of its own any more.
#[allow(clippy::too_many_arguments)]
pub unsafe fn record(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, dispatch: &ID3D12CommandSignature, results: (&ID3D12Resource, D3D12_RESOURCE_STATES), jobs: &[Job], seen: &Seen, book: (usize, u64), fence: u64, done: u64, first_walk: bool) -> Option<Lists> {
    use windows::core::Interface;
    GONE.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.last > done);
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if live.as_ref().is_none_or(|l| l.device != device.as_raw() as usize) {
        *live = Some(Live::create(device, library()?.clone())?);
    }
    live.as_mut()?.record(device, list, dispatch, results, jobs, seen, book, fence, done, first_walk)
}
/// Whether a submission's walks can be recorded, asked before any of them is: `done` is what the queue's fence is at. When they
/// cannot, for this once the chunks' own trees are what is drawn.
///
/// # Safety
/// The device everything is on.
pub unsafe fn ready(device: &ID3D12Device, done: u64) -> bool {
    use windows::core::Interface;
    let Some(source) = library() else { return false };
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if live.as_ref().is_none_or(|l| l.device != device.as_raw() as usize) {
        *live = Live::create(device, source.clone());
    }
    let Some(l) = live.as_mut() else {
        // (no memory for it: it is not asked for again in every frame)
        drop(live);
        give_up();
        return false;
    };
    let room = l.room(device, done);
    if !room {
        CyberpunkVR_VirtualGeometryGiantState[16].fetch_add(1, Relaxed);
    }
    room
}
/// Whether this job may be one of a submission's that has `already` so many. (Any other is made by the chunk's own tree.)
pub fn takes(job: &Job, already: usize) -> bool {
    already < MOST && job.large != 0
}
/// It could not be recorded: nothing is drawn from a file until it is switched on again.
pub fn give_up() {
    say(0, 3);
    CyberpunkVR_VirtualGeometryGiant.store(0, Relaxed);
}
/// Where the lists of walks made before are.
pub fn lists() -> Lists {
    // SAFETY: an address is asked for.
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(Lists::default(), |l| unsafe { l.lists() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vertex_is_where_the_streams_of_the_chunk_have_it() {
        // position; texture; normal, tangent; colour, second texture; and an instance's transform, which is not a vertex'
        let e = [[13, 1, 0, 0, 0], [4, 5, 0, 1, 0], [28, 2, 0, 2, 0], [28, 3, 0, 2, 0], [22, 6, 0, 3, 0], [4, 5, 1, 3, 0], [2, 9, 0, 7, 1], [0, 0, 0, 0, 0]].concat();
        let l = layout_of(&e, [8, 4, 8, 8]).unwrap();
        assert_eq!(l, Layout { size: 28, position: 0, normal: 12, tangent: 16, texture: [8, 24], colour: 20 });
        // more than its stream holds, a kind that is not known, no position
        assert!(layout_of(&e, [8, 4, 4, 8]).is_none());
        assert!(layout_of(&[99, 5, 0, 0, 0], [8, 0, 0, 0]).is_none());
        assert!(layout_of(&[4, 5, 0, 0, 0], [8, 0, 0, 0]).is_none());
    }

    #[test]
    fn what_faces_an_eye_is_drawn_and_nothing_else_is_left_out() {
        for (kinds, job, mirrored) in (0..16).map(|i| (if i & 1 != 0 { TURNED } else { 0 }, (i >> 1 & 3) as u32, i & 8 != 0)) {
            let (flip, facing) = round(kinds, job, mirrored);
            // a triangle that faces the eye with its outer side: which way it goes round on the screen, and what is drawn
            let clockwise = flip != mirrored;
            let (both, other) = (job & crate::virtual_geometry::groups::JOB_BOTH_SIDES != 0, job & crate::virtual_geometry::groups::JOB_OTHER_SIDE != 0);
            let drawn = both || clockwise == other;
            assert_eq!(facing, !both && drawn, "clusters that are turned away are left out where their triangles are not drawn");
        }
    }

    #[test]
    fn planes_and_eyes_are_the_same_in_its_own_space() {
        // turned about z by 30 degrees, twice as large, mirrored in x or not, 3 m ahead of an origin that is not 0
        for mirror in [1.0f32, -1.0] {
            let (s, c) = 30f32.to_radians().sin_cos();
            let m = [[2.0 * c * mirror, -2.0 * s, 0.0], [2.0 * s * mirror, 2.0 * c, 0.0], [0.0, 0.0, 2.0]];
            let origin = [131_072 * 100, -131_072 * 20, 131_072 * 7];
            let at = [0.5f32, 3.0, -0.25];
            let transform: [u32; 12] = core::array::from_fn(|i| if i % 4 == 3 { (origin[i / 4] + (at[i / 4] * 131_072.0) as i32) as u32 } else { m[i / 4][i % 4].to_bits() });
            let mut seen = Seen { origin, ..Default::default() };
            for e in 0..2 {
                for p in 0..5 {
                    let a = (e * 5 + p) as f32;
                    seen.planes[e][p] = [a.sin() * 0.6, a.cos() * 0.6, 0.8, 0.1 * a - 0.3];
                }
                seen.eyes[e] = [0.03 * e as f32, -0.1, 0.2, 0.0];
            }
            seen.held = [origin[0] + 5000, origin[1] - 9000, origin[2] + 70];
            seen.axes = [[0.8, 0.6, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [-0.6, 0.8, 0.0, 0.0]];
            let fit = [0.1, -0.2, 0.3, 0.4];
            let mut long = transform;
            long[0] = (f32::from_bits(long[0]) * 1.1).to_bits();
            assert!(local(&long, fit, &seen).is_none(), "longer one way than another");
            let l = local(&transform, fit, &seen).unwrap();
            assert_eq!(l.mirrored, mirror < 0.0);
            let world = |p: [f32; 3]| -> [f32; 3] {
                let q: [f32; 3] = core::array::from_fn(|k| p[k] * fit[3] + fit[k]);
                core::array::from_fn(|r| (0..3).map(|k| m[r][k] * q[k]).sum::<f32>() + at[r])
            };
            for p in [[0.0, 0.0, 0.0], [1.0, -0.5, 0.25], [-0.3, 0.9, 1.1]] {
                let w = world(p);
                for i in 0..10 {
                    let (a, b) = (seen.planes[i / 5][i % 5], l.planes[i]);
                    let there = a[0] * w[0] + a[1] * w[1] + a[2] * w[2] + a[3];
                    let here = b[0] * p[0] + b[1] * p[1] + b[2] * p[2] + b[3];
                    // (a unit of its space is 0.8 of the world's)
                    assert!((there - here * 0.8).abs() < 1e-4, "plane {i}: {there} {here}");
                }
            }
            // the camera held for both: where it is, which way it looks, and what a unit is
            let w = world(l.held);
            assert!((0..3).all(|k| (w[k] - (seen.held[k] - origin[k]) as f32 * UNIT).abs() < 1e-4), "{w:?}");
            assert!((l.unit - 0.8).abs() < 1e-5);
            for i in 0..3 {
                let (from, to) = (world([0.2, 0.3, 0.4]), world(core::array::from_fn(|k| [0.2, 0.3, 0.4][k] + l.axes[i][k])));
                let along: f32 = (0..3).map(|k| (to[k] - from[k]) * seen.axes[i][k]).sum();
                assert!((along - 0.8).abs() < 1e-4, "axis {i}: {along}");
            }
            for e in 0..2 {
                let w = world(l.eyes[e]);
                assert!((0..3).all(|k| (w[k] - seen.eyes[e][k]).abs() < 1e-4), "{w:?}");
            }
        }
    }

    fn source(pages: u32, needs: &[&[u32]]) -> Library {
        let mut first = vec![0];
        let mut on = Vec::new();
        for n in needs {
            on.extend_from_slice(n);
            first.push(on.len() as u32);
        }
Library { pages, first, on, ..Default::default() }
    }
    #[test]
    fn a_page_comes_after_what_it_depends_on_and_goes_before_it() {
        // 0 and 1 need 2, which needs 3; 3 is the last; there is room for three
        let s = source(4, &[&[2], &[2], &[3], &[]]);
        let mut r = Residency::new(4, 3);
        let page = || vec![0u32; 1].into_boxed_slice();
        let mut ask = Vec::new();
        r.ask(&s, 0, 1, &mut ask);
        ask.sort_unstable();
        assert_eq!(ask, [0, 2, 3]);
        // the one that needs others is read first: it waits for them
        r.ready.push((0, page()));
        assert!(r.step(&s, &[3], 2).table.is_empty());
        r.ready.extend([(2, page()), (3, page())]);
        assert_eq!(r.step(&s, &[3], 3).table.iter().map(|t| t.0).collect::<Vec<_>>(), [3, 2, 0]);
        // no room: 0 is still used, 2 and 3 are needed by it
        r.ask(&s, 1, 4, &mut ask);
        r.ready.push((1, page()));
        assert!(r.step(&s, &[3], 4).table.is_empty());
        assert!(r.pressure > 1.0 && r.state[1] == State::Absent);
        // and later it is not
        r.ask(&s, 1, 40, &mut ask);
        r.ready.push((1, page()));
        assert_eq!(r.step(&s, &[3], 40).table.iter().map(|t| (t.0, t.1 != 0)).collect::<Vec<_>>(), [(0, false), (1, true)]);
        assert!(r.state[0] == State::Absent && r.holders[2] == 1);
    }
    #[test]
    fn files_are_one_behind_the_other() {
        let file = || std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let head = |mesh: u64, sub: u32, pages: usize, needs: &[u32]| Head {
            dense: Dense { which: ([mesh, 5], sub), roots: 2, last: pages as u32 - 1, ..Default::default() },
            nodes: vec![mesh as u8; NODE * 3],
            groups: vec![mesh as u8 + 100; GROUP * 2],
            begins: (0..=pages as u64).map(|p| 1000 + p * 10).collect(),
            first: (0..=pages as u32).map(|p| p.min(needs.len() as u32)).collect(),
            on: needs.to_vec(),
        };
        let (mut l, mut groups) = (Library::default(), Vec::new());
        assert!(l.add(file(), head(1, 0, 3, &[2, 2]), &mut groups));
        assert!(!l.add(file(), head(1, 0, 3, &[]), &mut groups), "one for a chunk");
        assert!(l.add(file(), head(1, 1, 2, &[1]), &mut groups) && l.add(file(), head(7, 0, 1, &[]), &mut groups));
        assert_eq!(l.dense.iter().map(|d| (d.base, d.last)).collect::<Vec<_>>(), [([0, 0, 0], 2), ([3, 2, 3], 4), ([6, 4, 5], 5)]);
        assert_eq!((0..6).map(|p| l.needs(p).to_vec()).collect::<Vec<_>>(), [vec![2], vec![2], vec![], vec![4], vec![], vec![]]);
        assert_eq!(l.at[4], (1, 1010, 1020));
        assert_eq!((l.of[&([1, 5], 1)], l.of.get(&([7, 5], 1))), (1, None));
        assert_eq!((groups.len(), l.tables.len()), (GROUP * 6, NODE * 9));
    }
}
