//! Builds the chains: a mesh's buffer read back on a command list of ours at Present, simplified on low-priority
//! threads, the index lists copied into one pool. Nothing here runs inside the engine's command lists.

use super::made::{key_of, BuildChunk, Chain, Grown, Made, Streams};
use super::engine::{self, Chunk, BINDING_BYTES, CHUNK_BYTES};
use super::ranges::Ranges;
use super::table::{self, Bounds, Entry, Joint, Level, Tree};
use super::*;
use crate::virtual_geometry::groups::giant;
use core::ffi::c_void;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT;

#[repr(C)]
struct BuildLevel {
    first_index: u32,
    index_count: u32,
    error: f32,
    reserved: u32,
}
#[repr(C)]
struct BuildChain {
    status: u32,
    level_offset: u32,
    level_count: u32,
    mirrored_half: u32,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    joint_offset: u32,
    joint_count: u32,
}
#[repr(C)]
struct BuildResult {
    handle: *mut c_void,
    chains: *const BuildChain,
    levels: *const BuildLevel,
    indices: *const u16,
    joints: *const Joint,
    chain_count: u32,
    level_count: u32,
    index_count: u32,
    reserved: u32,
    source_triangles: u64,
    milliseconds: f64,
}
/// tools/virtual_geometry/include/vg_hierarchy.h.
#[repr(C)]
#[derive(Clone, Copy)]
struct BuildTree {
    status: u32,
    node_offset: u32,
    node_count: u32,
    root_count: u32,
    cluster_offset: u32,
    cluster_count: u32,
    own_count: u32,
    member_offset: u32,
    member_count: u32,
    index_offset: u32,
    index_count: u32,
    triangles: u32,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    page_offset: u64,
    page_bytes: u32,
    vertex_bytes: u32,
    source_bytes: u32,
    reserved: u32,
}
#[repr(C)]
struct BuildTrees {
    handle: *mut c_void,
    trees: *const BuildTree,
    nodes: *const [u16; 16],
    clusters: *const [u16; 24],
    members: *const [u16; 2],
    indices: *const u16,
    tree_count: u32,
    node_count: u32,
    cluster_count: u32,
    member_count: u32,
    index_count: u32,
    reserved: u32,
    milliseconds: f64,
    places: *const [u32; 2],
    pages: *const u8,
    page_bytes: u64,
}
extern "C" {
    fn cvr_vg_tree_build(buffer: *const u8, bytes: u64, chunks: *const BuildChunk, chunk_count: u32, streams: *const Streams, out: *mut BuildTrees) -> i32;
    fn cvr_vg_tree_free(handle: *mut c_void);
    fn cvr_vg_lod_build(buffer: *const u8, bytes: u64, chunks: *const BuildChunk, chunk_count: u32, out: *mut BuildResult) -> i32;
    fn cvr_vg_lod_free(handle: *mut c_void);
    fn cvr_vg_lod_errors(buffer: *const u8, bytes: u64, chunks: *const BuildChunk, chunk_count: u32, errors: *mut f32) -> i32;
}

// ---- requests, from the recording threads

/// A chunk asked for: its place in the mesh when it draws its own index list, its number, its entry.
type Wanted = (Option<usize>, u16, Arc<Entry>);
struct Request {
    handle: u32,
    chunks: Vec<BuildChunk>,
    /// For trees: as `chunks`.
    streams: Vec<Streams>,
    /// `engine::mesh` of it.
    of: (u32, usize),
    wanted: Vec<Wanted>,
}
/// Requests by mesh (and one more for its trees), in the order they came.
#[derive(Default)]
struct Requests {
    by_mesh: HashMap<usize, Request>,
    order: VecDeque<usize>,
}
static REQUESTS: Mutex<Option<Requests>> = Mutex::new(None);

unsafe fn describe(mesh: usize, sub: u16) -> Option<BuildChunk> {
    let d = core::slice::from_raw_parts(engine::description(mesh, sub)?, CHUNK_BYTES);
    let b = core::slice::from_raw_parts(engine::binding(mesh, sub)?, BINDING_BYTES);
    let u = |s: &[u8], at: usize| u32::from_le_bytes(s[at..at + 4].try_into().unwrap());
    let f = |s: &[u8], at: usize| f32::from_bits(u32::from_le_bytes(s[at..at + 4].try_into().unwrap()));
    Some(BuildChunk {
        index_offset: u(b, 120),
        index_count: u(d, 232),
        stream_offset: core::array::from_fn(|i| u(b, 28 + 4 * i)),
        stream_stride: core::array::from_fn(|i| d[164 + i]),
        elements: d[..160].try_into().unwrap(),
        quant_scale: core::array::from_fn(|i| f(b, 48 + 4 * i)),
        quant_offset: core::array::from_fn(|i| f(b, 64 + 4 * i)),
        lod_mask: u32::from(d[245]),
        vertex_factory: u32::from(d[244]),
        two_sided: u32::from(d[242] & engine::CHUNK_TWO_SIDED != 0),
        replaces: 0,
        wanted: 0,
    })
}
/// The vertex buffers of a chunk as engine.rs' `placed` has them, where all of them are in the mesh's own buffer.
unsafe fn streams(mesh: usize, sub: u16) -> Streams {
    let Some(ptr) = engine::binding(mesh, sub) else { return Streams::default() };
    let b = core::slice::from_raw_parts(ptr, BINDING_BYTES);
    let u = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let (n, one_buffer) = (usize::from(b[141] >> 2 & 0xF), b[141] & 2 != 0);
    if n > 4 || !(one_buffer || (0..n).all(|i| u(4 * i) == u(116) || u(4 * i).wrapping_sub(1) > 0x7FFF_FFFE)) {
        return Streams::default();
    }
    let is = |i: usize| i < n && (one_buffer || u(4 * i) == u(116));
    Streams { offset: core::array::from_fn(|i| if is(i) { u(28 + 4 * i) } else { 0 }), stride: core::array::from_fn(|i| if is(i) { u32::from(b[20 + i]) } else { 0 }) }
}
/// Asks for a chunk's chain (once: the table keeps the entry).
///
/// # Safety
/// The mesh is the one the engine is drawing on this thread.
pub unsafe fn request(c: &Chunk, binding: *const u8, frame: u64) {
    let Some(entry) = table::insert(c, binding, frame, device_epoch()) else { return };
    let handle = core::ptr::read_unaligned(binding.add(116).cast::<u32>());
    if engine::buffer(handle).is_none() || engine::buffer(c.index_buffer).is_none() {
        return entry.nothing(table::REASON_BUFFER);
    }
    let Some(own_desc) = describe(c.mesh, c.sub) else {
        return entry.nothing(table::REASON_INPUT);
    };
    if c.own_indices && own_desc.index_count != c.indices {
        return entry.nothing(table::REASON_COUNT);
    }
    let mut guard = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    let requests = guard.get_or_insert_with(Requests::default);
    let key = c.mesh + usize::from(c.tree);
    if requests.by_mesh.get(&key).is_some_and(|r| r.handle != handle) {
        if let Some(old) = requests.by_mesh.remove(&key) {
            for (_, _, e) in old.wanted {
                e.give_up(table::CANCELLED, frame);
            }
        }
        requests.order.retain(|m| *m != key);
    }
    let count = engine::chunk_count(c.mesh).min(4096) as u16;
    if !requests.by_mesh.contains_key(&key) {
        let Some(chunks) = (0..count).map(|i| describe(c.mesh, i)).collect::<Option<Vec<_>>>() else {
            return entry.nothing(table::REASON_INPUT);
        };
        let streams = if c.tree { (0..count).map(|i| streams(c.mesh, i)).collect() } else { Vec::new() };
        requests.order.push_back(key);
        requests.by_mesh.insert(key, Request { handle, chunks, streams, of: engine::mesh(c.mesh), wanted: Vec::new() });
    }
    let Some(r) = requests.by_mesh.get_mut(&key) else {
        return entry.nothing(table::REASON_INPUT);
    };
    if (c.sub as usize) < r.chunks.len() {
        let own = c.own_indices.then_some(c.sub as usize);
        r.wanted.push((own, c.sub, entry));
    } else {
        entry.nothing(table::REASON_INPUT);
    }
}

// ---- the build threads

struct Job {
    memory: Arc<Readback>,
    offset: usize,
    bytes: usize,
    chunks: Vec<BuildChunk>,
    streams: Vec<Streams>,
    /// The mesh's own chunks and where their bindings are (`engine::mesh`).
    of: (u32, usize),
    /// The chunks to build and their entries.
    wanted: Vec<(usize, Arc<Entry>)>,
    handle: u32,
    /// The mesh's bytes as they were read the first time: this job only compares (LodRaw 2).
    before: Option<Vec<u8>>,
}
/// Meshes to read again (LodRaw 2): the frame, the buffer's handle, an entry that tells whether it still is drawn, the
/// bytes.
static AGAIN: Mutex<Vec<(u64, u32, Arc<Entry>, Vec<u8>)>> = Mutex::new(Vec::new());
struct Built {
    entry: Arc<Entry>,
    /// For a tree: `indices` are its lists, and this is where in them they begin.
    tree: Option<Tree>,
    levels: Vec<Level>,
    indices: Vec<u16>,
}
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static JOBS_READY: Condvar = Condvar::new();
/// What the builder does. Now: meshes asked for and not read back yet, jobs that wait for it, one it is at, what it made and
/// nobody has taken over yet. Since the start: levels and trees taken over, made by it, taken from the file (cache.rs), of
/// the made ones those that had been made before in this process, resources that are another every time they are looked at,
/// microseconds the processor spent in its thread. The file's bytes, and what of it could not be read or written.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryBuilds: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const B_ASKED: usize = 0;
const B_JOBS: usize = 1;
const B_ACTIVE: usize = 2;
const B_READY: usize = 3;
const B_TAKEN: usize = 4;
const B_MADE: usize = 5;
const B_FILE: usize = 6;
const B_AGAIN: usize = 7;
const B_UNSTABLE: usize = 8;
const B_CPU_US: usize = 9;
const B_BYTES: usize = 10;
const B_FAILED: usize = 11;
fn built(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryBuilds[what].fetch_add(n, Relaxed);
}
static BUILT: Mutex<Vec<Built>> = Mutex::new(Vec::new());
/// (Until a chunk's tree is there it is drawn as it is, and nobody can tell: there is no hurry. Three of them took a tenth of
/// the processor away from the frame for as long as there was something new to be seen.)
const BUILD_THREADS: usize = 1;

fn start_threads() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for i in 0..BUILD_THREADS {
            let _ = std::thread::Builder::new().name(format!("cvr-vg-lod-{i}")).spawn(|| {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
                // SAFETY: this thread's own priority.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
                loop {
                    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
                    let job = loop {
                        match jobs.pop_front() {
                            Some(job) => {
                                // (under the lock: it is in one of the two at any time)
                                CyberpunkVR_VirtualGeometryBuilds[B_ACTIVE].store(1, Relaxed);
                                break job;
                            }
                            None => jobs = JOBS_READY.wait(jobs).unwrap_or_else(|e| e.into_inner()),
                        }
                    };
                    drop(jobs);
                    build(job);
                    let (mut made, mut gone, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
                    // SAFETY: this thread's own times, into four numbers of 64 bits.
                    if unsafe { windows_sys::Win32::System::Threading::GetThreadTimes(GetCurrentThread(), (&raw mut made).cast(), (&raw mut gone).cast(), (&raw mut kernel).cast(), (&raw mut user).cast()) } != 0 {
                        CyberpunkVR_VirtualGeometryBuilds[B_CPU_US].store((kernel + user) / 10, Relaxed);
                    }
                    CyberpunkVR_VirtualGeometryBuilds[B_ACTIVE].store(0, Relaxed);
                }
            });
        }
    });
}
/// The entry still waits for what is being made: not given up, of this device.
fn awaited(e: &Entry) -> bool {
    e.state.load(Acquire) == table::BUILDING && e.device == device_epoch()
}
fn raw_folder() -> std::path::PathBuf {
    let folder = crate::virtual_geometry::diagnostics::mapping_log_path().with_file_name("vg_raw");
    let _ = std::fs::create_dir_all(&folder);
    folder
}
/// The joints' matrices of one instance as a file beside its mesh's; a few for each chunk, some frames apart.
pub unsafe fn write_pose(e: &Entry, joints: usize, pose: *const [f32; 12], frame: u64) {
    static WRITTEN: Mutex<Vec<(usize, u16, u64, u32)>> = Mutex::new(Vec::new());
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let i = written.iter().position(|w| (w.0, w.1) == (e.mesh, e.sub)).unwrap_or_else(|| {
        written.push((e.mesh, e.sub, 0, 0));
        written.len() - 1
    });
    let w = &mut written[i];
    if w.3 < 4 && w.2 <= frame {
        let bytes = core::slice::from_raw_parts(pose.cast::<u8>(), joints * 48);
        let _ = std::fs::write(raw_folder().join(format!("{:016x}_{}_{}.pose", e.mesh, e.sub, w.3)), bytes);
        *w = (w.0, w.1, frame + 200, w.3 + 1);
    }
}
/// The builder's input as a file: the chunk records and the mesh's bytes.
fn write_raw(job: &Job) {
    let folder = raw_folder();
    // SAFETY: plain records and the job's own readback range.
    let (records, bytes) = unsafe {
        (
            core::slice::from_raw_parts(job.chunks.as_ptr().cast::<u8>(), core::mem::size_of_val(job.chunks.as_slice())),
            core::slice::from_raw_parts(job.memory.data.add(job.offset), job.bytes),
        )
    };
    let mut file = Vec::with_capacity(16 + records.len() + bytes.len());
    file.extend_from_slice(b"CVRVGRAW");
    file.extend_from_slice(&(job.chunks.len() as u32).to_le_bytes());
    file.extend_from_slice(&(core::mem::size_of::<BuildChunk>() as u32).to_le_bytes());
    file.extend_from_slice(records);
    file.extend_from_slice(bytes);
    let (mesh, sub, offset) = job.wanted.first().map_or((0, 0, 0), |w| (w.1.mesh, w.1.sub, w.1.index_offset));
    let _ = std::fs::write(folder.join(format!("{mesh:016x}_{sub}_{offset}.bin")), file);
}
fn build(job: Job) {
    // SAFETY: the job's own readback range.
    let bytes = unsafe { core::slice::from_raw_parts(job.memory.data.add(job.offset), job.bytes) };
    if let Some(before) = &job.before {
        let n = before.len().min(bytes.len());
        let differ = (0..n).filter(|&i| before[i] != bytes[i]).count();
        add(STAT_READ_AGAIN, 1);
        if differ != 0 {
            add(STAT_READ_DIFFERS, 1);
            let zero = |b: &[u8]| b[..n].iter().filter(|&&v| v == 0).count();
            let first = (0..n).find(|&i| before[i] != bytes[i]).unwrap_or(0);
            cvr_host::log!(
                "[vg-again] mesh {:X} {n} bytes: {differ} differ from byte {first}; zero bytes before {} now {}\n",
                job.wanted[0].1.mesh, zero(before), zero(bytes)
            );
        }
        return;
    }
    match CyberpunkVR_VirtualGeometryLodRaw.load(Relaxed) {
        1 => write_raw(&job),
        2 => {
            if let Some((_, e)) = job.wanted.first() {
                AGAIN.lock().unwrap_or_else(|e| e.into_inner()).push((frame() + 150, job.handle, e.clone(), bytes.to_vec()));
            }
        }
        _ => {}
    }
    if job.wanted.iter().all(|(_, e)| !awaited(e)) {
        return; // another device's, or given up
    }
    make(job, bytes);
}

/// What the frames on their way ask for.
fn give(made: Made, entry: Arc<Entry>) {
    match made {
        Made::Chain(c) => give_chain(c, entry),
        Made::Tree(t) => give_tree(t, entry),
    }
}

/// The builder's own: the file, the keys made in this process, and what every chunk was the last time.
struct Kept {
    file: Option<cache::Cache>,
    made: std::collections::HashSet<cache::Key>,
    #[allow(clippy::type_complexity)]
    was: HashMap<(usize, u16, u32, bool), (cache::Key, bool)>,
}
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
fn kept<R>(f: impl FnOnce(&mut Kept) -> R) -> R {
    let mut guard = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| {
        let path = crate::virtual_geometry::diagnostics::mapping_log_path().with_file_name("..").join("cache").join("vg_built.bin");
        let builder = u64::from_str_radix(env!("CVR_VG_BUILDER"), 16).unwrap_or(0);
        let file = cache::Cache::open(&path, builder, cache::LIMIT);
        match &file {
            Ok(c) => cvr_host::log!("[virtual-geometry] {}: {} levels and trees, {} MB\n", path.display(), c.len(), c.bytes() >> 20),
            Err(error) => cvr_host::log!("[virtual-geometry] {}: {error}; everything is built anew\n", path.display()),
        }
        Kept { file: file.ok(), made: Default::default(), was: HashMap::new() }
    }))
}
/// All of the job's chunks: out of the file, or built.
fn make(mut job: Job, bytes: &[u8]) {
    let tree = job.wanted.first().is_some_and(|(_, e)| e.is_tree);
    // (index lists that stand in for the mesh's own have no trees, and no streams: they lie behind the mesh's chunks)
    job.streams.resize(job.chunks.len(), Streams::default());
    if let Some((_, e)) = job.wanted.first().filter(|_| tree) {
        measure(&job, bytes, e.mesh);
        if giant::any() {
            if let Some(key) = job.chunks.get(..job.of.0 as usize).and_then(|c| made::mesh_key(bytes, c)) {
                job.wanted.iter().for_each(|(sub, e)| giant::known(e, key, &job.chunks[*sub], &job.streams[*sub]));
            }
        }
    }
    let mut open = Vec::new();
    for (sub, entry) in core::mem::take(&mut job.wanted) {
        let key = key_of(bytes, &job.chunks, &job.streams, sub, tree);
        let found = key.and_then(|k| {
            kept(|kept| {
                let of = (entry.mesh, entry.sub, entry.indices, tree);
                let unstable = match kept.was.insert(of, (k, false)) {
                    Some((before, unstable)) => unstable || before != k,
                    None => false,
                };
                if unstable {
                    kept.was.insert(of, (k, true));
                    built(B_UNSTABLE, 1);
                }
                let packed = kept.file.as_mut()?.get(k)?;
                Made::unpack(&packed, tree)
            })
        });
        match found {
            Some(made) => {
                built(B_FILE, 1);
                give(made, entry);
                job.chunks[sub].wanted = 0;
            }
            None => open.push((sub, entry, key)),
        }
    }
    if !open.is_empty() {
        let made = if tree { grow(&job, bytes, &open) } else { chains(&job, bytes, &open) };
        for ((_, entry, key), made) in open.into_iter().zip(made) {
            built(B_MADE, 1);
            if let Some(k) = key {
                kept(|kept| {
                    built(B_AGAIN, u64::from(!kept.made.insert(k)));
                    // (what is another every time would fill the file with what nobody asks for again)
                    let unstable = kept.was.get(&(entry.mesh, entry.sub, entry.indices, tree)).is_some_and(|w| w.1);
                    if let Some(f) = kept.file.as_mut().filter(|_| !unstable) {
                        f.put(k, &made.pack());
                    }
                });
            }
            give(made, entry);
        }
    }
    kept(|k| {
        if let Some(f) = &k.file {
            CyberpunkVR_VirtualGeometryBuilds[B_BYTES].store(f.bytes(), Relaxed);
            CyberpunkVR_VirtualGeometryBuilds[B_FAILED].store(f.failed, Relaxed);
        }
    });
}
/// How far the engine's own levels of the mesh are from its finest one (finer.rs), once for a mesh; kept in the file, too.
fn measure(job: &Job, bytes: &[u8], mesh: usize) {
    let (count, bindings) = job.of;
    if !finer::missing(mesh, count, bindings) || job.chunks.len() < count as usize {
        return;
    }
    let chunks = &job.chunks[..count as usize];
    let key = made::mesh_key(bytes, chunks);
    let kept_errors = key.and_then(|k| kept(|kept| kept.file.as_mut()?.get(k))).and_then(|b| {
        let mut u = cache::Unpack(&b);
        let (finest, e) = (u.word()?, u.list::<f32>()?);
        Some((finest as i32, <[f32; 8]>::try_from(e).ok()?)).filter(|_| u.over())
    });
    let (finest, mut errors) = kept_errors.unwrap_or_else(|| {
        let mut errors = [0f32; 8];
        // SAFETY: the bytes and the chunks, for the call; eight numbers.
        let finest = unsafe { cvr_vg_lod_errors(bytes.as_ptr(), bytes.len() as u64, chunks.as_ptr(), count, errors.as_mut_ptr()) };
        if let Some(k) = key {
            let mut p = cache::Pack::default();
            p.word(finest as u32);
            p.list(&errors);
            kept(|kept| {
                if let Some(f) = kept.file.as_mut() {
                    f.put(k, &p.0);
                }
            });
        }
        (finest, errors)
    });
    let finest = u8::try_from(finest).unwrap_or(0);
    // (what the finest one is drawn from may be farther from the others than it is itself)
    if let Some(k) = key.filter(|_| giant::any()) {
        let relief = (0u32..).zip(chunks).filter(|c| c.1.lod_mask >> finest & 1 != 0).map(|c| giant::relief(k, c.0)).fold(0.0, f32::max);
        errors.iter_mut().enumerate().filter(|(l, e)| *l != usize::from(finest) && **e >= 0.0).for_each(|(_, e)| *e += relief);
    }
    let triangles = core::array::from_fn(|l| chunks.iter().filter(|c| c.replaces == 0 && c.lod_mask >> l & 1 != 0).map(|c| c.index_count / 3).sum());
    finer::publish(mesh, finer::Errors { count, bindings, finest, errors, triangles });
}
type Open = (usize, Arc<Entry>, Option<cache::Key>);
fn chains(job: &Job, bytes: &[u8], open: &[Open]) -> Vec<Made> {
    let mut result: BuildResult = unsafe { core::mem::zeroed() };
    // SAFETY: the bytes and the chunks, for the call.
    let ok = unsafe { cvr_vg_lod_build(bytes.as_ptr(), bytes.len() as u64, job.chunks.as_ptr(), job.chunks.len() as u32, &mut result) } != 0;
    if ok {
        add(STAT_BUILD_US, (result.milliseconds * 1000.0) as u64);
        add(STAT_BUILD_TRIANGLES, result.source_triangles);
    }
    let list = |from: *const u16, at: usize, n: usize| -> Vec<u16> {
        // SAFETY: the result's own list, valid until it is freed below.
        if n == 0 { Vec::new() } else { unsafe { core::slice::from_raw_parts(from.add(at), n) }.to_vec() }
    };
    let made = open.iter().map(|(sub, ..)| {
        if !ok {
            return Made::Chain(Chain { status: 3, ..Default::default() });
        }
        // SAFETY: as above.
        let c = unsafe { &*result.chains.add(*sub) };
        let [a, b] = [c.bounds_min, c.bounds_max];
        let mut out = Chain { status: c.status.max(1), bounds: [a[0], a[1], a[2], b[0], b[1], b[2]], ..Default::default() };
        if c.status == 0 {
            out.status = 3;
        }
        if c.joint_count != 0 {
            // SAFETY: as above.
            out.joints = unsafe { core::slice::from_raw_parts(result.joints.add(c.joint_offset as usize), c.joint_count as usize) }.to_vec();
        }
        if c.status == 1 {
            for i in 0..c.level_count {
                // SAFETY: as above.
                let l = unsafe { &*result.levels.add((c.level_offset + i) as usize) };
                out.levels.push(Level { first: out.indices.len() as u32, count: l.index_count, error: l.error });
                out.indices.extend(list(result.indices, l.first_index as usize, l.index_count as usize));
            }
        }
        if out.levels.is_empty() && out.status == 1 {
            out.status = 2;
        }
        Made::Chain(out)
    }).collect();
    if ok {
        // SAFETY: the result's handle, once.
        unsafe { cvr_vg_lod_free(result.handle) };
    }
    made
}

fn give_chain(c: Chain, entry: Arc<Entry>) {
    let (low, high) = ([c.bounds[0], c.bounds[1], c.bounds[2]], [c.bounds[3], c.bounds[4], c.bounds[5]]);
    if (0..3).all(|a| low[a] <= high[a]) && low != high {
        let _ = entry.bounds.set(Bounds {
            center: core::array::from_fn(|a| 0.5 * (low[a] + high[a])),
            half: core::array::from_fn(|a| 0.5 * (high[a] - low[a])),
            pose: c.joints.iter().map(|j| j.joint as usize + 1).max().unwrap_or(0),
            joints: c.joints,
        });
    }
    if c.status != 1 {
        if c.status != 2 {
            add(STAT_REJECTED, 1);
        }
        if awaited(&entry) {
            entry.nothing(if c.status == 2 { table::REASON_NO_GAIN } else { table::REASON_INPUT });
            life::show(entry);
        }
        return;
    }
    BUILT.lock().unwrap_or_else(|e| e.into_inner()).push(Built { entry, tree: None, levels: c.levels, indices: c.indices });
}
fn grow(job: &Job, bytes: &[u8], open: &[Open]) -> Vec<Made> {
    // SAFETY: plain numbers and pointers.
    let mut result: BuildTrees = unsafe { core::mem::zeroed() };
    // SAFETY: the bytes, the chunks and as many streams, for the call.
    let ok = unsafe { cvr_vg_tree_build(bytes.as_ptr(), bytes.len() as u64, job.chunks.as_ptr(), job.chunks.len() as u32, job.streams.as_ptr(), &mut result) } != 0;
    if ok {
        add(STAT_BUILD_US, (result.milliseconds * 1000.0) as u64);
    }
    /// # Safety
    /// `n` of them from `at` on are there.
    unsafe fn list<T, U: Copy>(from: *const T, at: usize, n: usize) -> Vec<U> {
        const { assert!(size_of::<T>() == size_of::<U>()) };
        if n == 0 { Vec::new() } else { (0..n).map(|i| from.add(at + i).cast::<U>().read_unaligned()).collect() }
    }
    let made = open.iter().map(|(sub, ..)| {
        if !ok {
            return Made::Tree(Grown { status: 3, ..Default::default() });
        }
        // SAFETY: the result's own lists, valid until it is freed below.
        let t = unsafe { *result.trees.add(*sub) };
        // (without pages there is nothing to draw it from)
        if t.status != 1 || t.page_bytes == 0 {
            return Made::Tree(Grown { status: if t.status == 2 { 2 } else { 3 }, ..Default::default() });
        }
        add(STAT_BUILD_TRIANGLES, u64::from(t.triangles));
        // SAFETY: as above.
        unsafe {
            Made::Tree(Grown {
                status: 1,
                head: [t.triangles, t.vertex_bytes, t.source_bytes, t.root_count, t.own_count],
                nodes: list(result.nodes, t.node_offset as usize, t.node_count as usize),
                clusters: list(result.clusters, t.cluster_offset as usize, t.cluster_count as usize),
                members: list(result.members, t.member_offset as usize, t.member_count as usize),
                places: list(result.places, t.cluster_offset as usize, t.cluster_count as usize),
                pages: core::slice::from_raw_parts(result.pages.add(t.page_offset as usize), t.page_bytes as usize).to_vec(),
            })
        }
    }).collect();
    if ok {
        // SAFETY: the result's handle, once.
        unsafe { cvr_vg_tree_free(result.handle) };
    }
    made
}
fn give_tree(mut t: Grown, entry: Arc<Entry>) {
    if t.status != 1 {
        if awaited(&entry) {
            entry.nothing(if t.status == 2 { table::REASON_NO_GAIN } else { table::REASON_INPUT });
        }
        return;
    }
    let [_, vertex, source_bytes, roots, rows] = t.head;
    // its pages into the file first: the clusters say where in it they are
    let Some(place) = crate::virtual_geometry::pages::put(&t.pages, source_bytes) else {
        if awaited(&entry) {
            entry.nothing(table::REASON_BUFFER);
        }
        return;
    };
    for (c, p) in t.clusters.iter_mut().zip(&t.places) {
        table::put_in_pages(c, place.at + p[0], p[1]);
    }
    let mut lists: Vec<u16> = Vec::new();
    let mut put = |words: &[u32]| {
        let at = lists.len() as u32 * 2;
        lists.extend(words.iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]));
        at
    };
    let at = [put(t.nodes.as_flattened()), put(t.clusters.as_flattened()), put(&t.members)];
    let tree = Tree { nodes: at[0], clusters: at[1], members: at[2], pages: place.at, vertex, roots, cluster_count: t.clusters.len() as u32, rows, ..Default::default() }.measured(&t.nodes, &t.clusters);
    let _ = entry.pages.set(place);
    BUILT.lock().unwrap_or_else(|e| e.into_inner()).push(Built { entry, tree: Some(tree), levels: Vec::new(), indices: lists });
}

// ---- the GPU side, on the present thread

struct Readback {
    _resource: ID3D12Resource,
    data: *const u8,
}
// SAFETY: a mapped readback buffer nobody writes on the CPU.
unsafe impl Send for Readback {}
unsafe impl Sync for Readback {}

struct Submission {
    allocator: ID3D12CommandAllocator,
    fence: u64,
    jobs: Vec<Job>,
    /// The entries whose index lists it writes: drawn when it is over, not before.
    uploads: Vec<Arc<Entry>>,
    /// Buffers the GPU still reads or writes.
    _held: Vec<ID3D12Resource>,
}
struct Gpu {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// None after it could not be closed.
    list: Option<ID3D12GraphicsCommandList>,
    pool: ID3D12Resource,
    submitted: VecDeque<Submission>,
    /// Given to the queue without a word when they will be over: nothing of theirs is used before a later one is.
    lost: Vec<Submission>,
    spare: Vec<ID3D12CommandAllocator>,
    next_fence: u64,
    ranges: Ranges,
    leaving: life::Leaving,
    ticks: u64,
    /// Presents since mode 6 was left.
    idle: u32,
}
// SAFETY: used by the present thread under the mutex.
unsafe impl Send for Gpu {}
static GPU: Mutex<Option<Gpu>> = Mutex::new(None);
static DEVICE_EPOCH: AtomicU64 = AtomicU64::new(1);
/// The pool the trees are in, while there is one.
pub fn pool() -> Option<ID3D12Resource> {
    GPU.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|g| g.pool.clone())
}
/// Counts the devices: what was made for one is nothing to another.
pub fn device_epoch() -> u64 {
    DEVICE_EPOCH.load(Acquire)
}
/// Failures by what failed: a buffer, a map, a close, a signal.
pub static FAILURES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
fn failed(what: usize) {
    FAILURES[what].fetch_add(1, Relaxed);
}

/// The pool: 16 M indices. (The trees' own are in their pages: pages.rs.)
const POOL_INDICES: u32 = 16 << 20;
/// Read back in one frame, and waiting for the build threads at most.
const FRAME_READBACK: usize = 12 << 20;
const PENDING_READBACK: usize = 96 << 20;
/// Copied into the pool in one frame.
const FRAME_UPLOAD: usize = 6 << 20;
/// Frames a chain may go undrawn before its range can be taken.
const IDLE_FRAMES: u64 = 900;
/// Presents after which a mode that was left gives its memory back.
const LEFT_FRAMES: u32 = 7200;

unsafe fn buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: usize) -> Option<ID3D12Resource> {
    use super::super::{groups::gpu::buffer_for, memory::Kind};
    let kind = if heap == D3D12_HEAP_TYPE_DEFAULT { Kind::Lists } else { Kind::of_heap(heap) };
    buffer_for(kind, device, heap, bytes, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG meshes"))
}
unsafe fn new_list(device: &ID3D12Device, allocator: &ID3D12CommandAllocator) -> Option<ID3D12GraphicsCommandList> {
    let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, None).ok()?;
    list.Close().ok()?;
    Some(list)
}
unsafe fn create() -> Option<Gpu> {
    let (raw_device, raw_queue) = (crate::device_creation::game_objects::game_device(), crate::swapchain::game_present_queue());
    let device = ID3D12Device::from_raw_borrowed(&raw_device)?.clone();
    let queue = ID3D12CommandQueue::from_raw_borrowed(&raw_queue)?.clone();
    if queue.GetDesc().Type != D3D12_COMMAND_LIST_TYPE_DIRECT || device.GetDeviceRemovedReason().is_err() {
        return None;
    }
    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
    let list = new_list(&device, &allocator)?;
    let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
    let pool = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, POOL_INDICES as usize * 2)?;
    let _ = pool.SetName(windows::core::w!("CVR VG index pool"));
    Some(Gpu {
        device,
        queue,
        fence,
        list: Some(list),
        pool,
        submitted: VecDeque::new(),
        lost: Vec::new(),
        spare: vec![allocator],
        next_fence: 1,
        ranges: Ranges::new(POOL_INDICES),
        leaving: life::Leaving::default(),
        ticks: 0,
        idle: 0,
    })
}
/// Everything that was asked for and not made yet is given up: the meshes may be gone.
fn cancel_requests(now: u64) {
    if let Some(r) = REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        for (_, _, e) in r.by_mesh.into_values().flat_map(|r| r.wanted) {
            e.give_up(table::CANCELLED, now);
        }
    }
    for j in JOBS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        j.wanted.iter().filter(|(_, e)| awaited(e)).for_each(|(_, e)| e.give_up(table::CANCELLED, now));
    }
    for b in BUILT.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        b.entry.give_up(table::CANCELLED, now);
    }
    AGAIN.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
/// What was made for a device that is not the game's any more, and the frame it was left in: lists written before may still
/// be read by it.
static LEFT: Mutex<Vec<(u64, Gpu)>> = Mutex::new(Vec::new());
fn clear_orphans() {
    for e in table::ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        e.give_up(table::CANCELLED, 0);
    }
}
/// The device is another one, or gone: nothing made for it is drawn from now on.
unsafe fn leave_device(gpu: Gpu) {
    DEVICE_EPOCH.fetch_add(1, AcqRel);
    table::clear(frame());
    clear_orphans();
    life::forget();
    cancel_requests(0);
    let gone = gpu.device.GetDeviceRemovedReason().is_err();
    if gone {
        // nothing it was given will ever be over
        fences::forget();
        ledger::books(ledger::Books::device_lost);
    } else {
        ledger::books(ledger::Books::new_epoch);
    }
    cvr_host::log!("[virtual-geometry] LOD service: another device (epoch {}, the old one {}), {} submissions on their way\n", device_epoch(), if gone { "gone" } else { "still there" }, gpu.submitted.len() + gpu.lost.len());
    LEFT.lock().unwrap_or_else(|e| e.into_inner()).push((frame(), gpu));
}
/// Frees what was left when nobody reads it any more.
unsafe fn free_left() {
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    if left.is_empty() {
        return;
    }
    let (now, oldest) = (frame(), ledger::oldest_frame());
    left.retain_mut(|(at, gpu)| {
        let gone = gpu.device.GetDeviceRemovedReason().is_err();
        if !gone && !gpu.lost.is_empty() {
            let f = gpu.next_fence;
            if gpu.queue.Signal(&gpu.fence, f).is_ok() {
                gpu.next_fence += 1;
                gpu.lost.clear();
            }
        }
        let done = gpu.fence.GetCompletedValue();
        let over = gone || done == u64::MAX || (gpu.lost.is_empty() && done.saturating_add(1) >= gpu.next_fence);
        !(over && (now > *at || snapshot().enabled == 0) && oldest > *at)
    });
}

/// The frame was presented: finished readbacks go to the build threads, finished chains into the pool, new requests are
/// read back. With the mode off, only what is on its way is seen through.
pub fn tick(on: bool) {
    let _own = cvr_host::probe::Internal::new();
    let mut guard = GPU.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the game's device, and the present thread's own objects.
    unsafe {
        let another = guard.as_ref().is_some_and(|g| {
            let now = crate::device_creation::game_objects::game_device();
            fault(FAULT_DEVICE) || (!now.is_null() && now != g.device.as_raw()) || g.device.GetDeviceRemovedReason().is_err()
        });
        if another {
            if let Some(gpu) = guard.take() {
                leave_device(gpu);
            }
        }
        free_left();
        if guard.is_none() && on {
            *guard = create();
        }
        let Some(gpu) = guard.as_mut() else { return };
        gpu.settle(on);
        if on {
            gpu.idle = 0;
            start_threads();
            if let Err(e) = gpu.tick() {
                static SAID: AtomicU32 = AtomicU32::new(0);
                if SAID.fetch_add(1, Relaxed) < 16 {
                    cvr_host::log!("[virtual-geometry] LOD service: {e}\n");
                }
            }
        } else {
            if !gpu.lost.is_empty() {
                let f = gpu.next_fence;
                if gpu.queue.Signal(&gpu.fence, f).is_ok() {
                    gpu.next_fence += 1;
                    for mut l in gpu.lost.drain(..) {
                        l.fence = f;
                        gpu.submitted.push_back(l);
                    }
                }
            }
            gpu.idle = gpu.idle.saturating_add(1);
            if gpu.idle > LEFT_FRAMES && gpu.submitted.is_empty() && gpu.lost.is_empty() && ledger::oldest_frame() == u64::MAX {
                // nobody draws, nobody reads: the memory goes back
                table::clear(frame());
                clear_orphans();
                life::forget();
                *guard = None;
                put(STAT_POOL_BYTES, 0);
                cvr_host::log!("[virtual-geometry] LOD service: the mode was left, its memory is freed\n");
            }
        }
    }
}
impl Gpu {
    /// What the GPU has finished: read, shown, freed.
    unsafe fn settle(&mut self, on: bool) {
        let now = frame();
        if self.idle == 1 && !on {
            cancel_requests(now);
        }
        let done = self.fence.GetCompletedValue();
        if done == u64::MAX {
            return; // the device is gone; the next tick sees it
        }
        while !fault(FAULT_LATE) && self.submitted.front().is_some_and(|s| s.fence <= done) {
            let Some(mut s) = self.submitted.pop_front() else { break };
            s.jobs.retain(|j| j.before.is_some() || j.wanted.iter().any(|(_, e)| awaited(e)));
            if !s.jobs.is_empty() {
                JOBS.lock().unwrap_or_else(|e| e.into_inner()).extend(s.jobs.drain(..));
                JOBS_READY.notify_all();
            }
            for e in s.uploads.drain(..) {
                if e.state.load(Acquire) == table::FAILED {
                    // given up when the queue could not be asked: now it is known that nothing writes its range
                    if let Some(&(first, count)) = e.range.get() {
                        self.ranges.give(first, count);
                    }
                } else {
                    // written: from the next frame on it may be drawn
                    life::show(e);
                }
            }
            self.spare.push(s.allocator);
        }
        let oldest = ledger::oldest_frame();
        let ranges = &mut self.ranges;
        self.leaving.free(now, oldest, |first, count| ranges.give(first, count));
        table::free(oldest.min(now));
        let epoch = device_epoch();
        let mut orphans = table::ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
        orphans.retain(|e| {
            if e.device != epoch {
                e.give_up(table::CANCELLED, 0);
                return false;
            }
            match e.state.load(Acquire) {
                table::BUILDING => {
                    e.give_up(table::CANCELLED, now);
                    false
                }
                table::UPLOADING => true,
                table::RESIDENT => {
                    self.leaving.retire(e.clone());
                    false
                }
                _ => false,
            }
        });
        drop(orphans);
        self.ticks += 1;
        if self.ticks % 128 == 0 {
            if on {
                table::collect(now, IDLE_FRAMES * 4).into_iter().for_each(|e| self.leaving.retire(e));
            }
            self.report();
        }
    }
    /// A submission that will not be made, or whose end nobody will hear of.
    fn give_up(s: &Submission, now: u64) {
        for e in &s.uploads {
            e.give_up(table::FAILED, now + IDLE_FRAMES);
        }
        for (_, e) in s.jobs.iter().flat_map(|j| &j.wanted) {
            if awaited(e) {
                e.give_up(table::FAILED, now + IDLE_FRAMES);
            }
        }
    }
    unsafe fn tick(&mut self) -> windows::core::Result<()> {
        let now = frame();
        let allocator = match self.spare.pop() {
            Some(a) => {
                a.Reset()?;
                a
            }
            None => self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?,
        };
        if self.list.is_none() {
            self.list = new_list(&self.device, &allocator);
            allocator.Reset()?;
        }
        let Some(list) = self.list.clone() else {
            self.spare.push(allocator);
            return Ok(());
        };
        let mut s = Submission { allocator, fence: u64::MAX, jobs: Vec::new(), uploads: Vec::new(), _held: Vec::new() };
        let mut recording = false;
        let mut taken_ranges = Vec::new();
        let recorded = self.record(&list, now, &mut s, &mut recording, &mut taken_ranges);
        if !recording {
            self.spare.push(s.allocator);
            return recorded;
        }
        let closed = if fault(FAULT_CLOSE) { Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)) } else { recorded.and_then(|()| list.Close()) };
        let given = closed.and_then(|()| Ok([Some(list.cast::<ID3D12CommandList>()?)]));
        let lists = match given {
            Ok(lists) => lists,
            Err(e) => {
                // never given to the queue: its ranges were not written, and nobody reads them
                failed(2);
                Self::give_up(&s, now);
                for (first, count) in taken_ranges {
                    self.ranges.give(first, count);
                }
                self.list = None;
                return Err(e);
            }
        };
        self.queue.ExecuteCommandLists(&lists);
        let fence = self.next_fence;
        self.next_fence += 1;
        let told = if fault(FAULT_SIGNAL) { Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)) } else { self.queue.Signal(&self.fence, fence) };
        if let Err(e) = told {
            // the GPU may be writing the ranges at any time from now on: they are not shown and not given back
            failed(3);
            Self::give_up(&s, now);
            self.lost.push(s);
            self.list = None;
            return Err(e);
        }
        s.fence = fence;
        self.submitted.push_back(s);
        for mut l in self.lost.drain(..) {
            l.fence = fence;
            self.submitted.push_back(l);
        }
        Ok(())
    }
    /// Writes the frame's copies into the list; `recording`: it was opened.
    #[allow(clippy::too_many_arguments)]
    unsafe fn record(&mut self, list: &ID3D12GraphicsCommandList, now: u64, s: &mut Submission, recording: &mut bool, taken_ranges: &mut Vec<(u32, u32)>) -> windows::core::Result<()> {
        let allocator = s.allocator.clone();
        let mut begin = || -> windows::core::Result<()> {
            if !*recording {
                list.Reset(&allocator, None)?;
                *recording = true;
            }
            Ok(())
        };
        // finished chains
        let mut ready = Vec::new();
        {
            let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut bytes = 0;
            while let Some(b) = built.pop() {
                if !awaited(&b.entry) {
                    continue; // given up meanwhile, or made for another device
                }
                bytes += b.indices.len() * 2;
                ready.push(b);
                if bytes >= FRAME_UPLOAD {
                    break;
                }
            }
        }
        let bytes: usize = ready.iter().map(|b| b.indices.len() * 2).sum();
        if bytes != 0 {
            let upload = if fault(FAULT_BUFFER) { None } else { buffer(&self.device, D3D12_HEAP_TYPE_UPLOAD, bytes) };
            let mut data: *mut c_void = core::ptr::null_mut();
            let mapped = upload.filter(|u| {
                let ok = !fault(FAULT_MAP) && u.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).is_ok() && !data.is_null();
                if !ok {
                    failed(1);
                }
                ok
            });
            match mapped {
                None => {
                    failed(0);
                    ready.iter().for_each(|b| b.entry.give_up(table::FAILED, now + IDLE_FRAMES));
                }
                Some(upload) => {
                    if let Err(e) = begin() {
                        upload.Unmap(0, None);
                        ready.iter().for_each(|b| b.entry.give_up(table::FAILED, now + IDLE_FRAMES));
                        return Err(e);
                    }
                    let mut offset = 0;
                    for b in ready {
                        let n = b.indices.len() as u32;
                        // (ranges are even: what a shader reads begins at a whole word)
                        let Some(first) = self.ranges.take(n.next_multiple_of(2)) else {
                            self.evict(now);
                            // asked for again later, when there may be room
                            b.entry.give_up(table::FAILED, now + IDLE_FRAMES);
                            continue;
                        };
                        taken_ranges.push((first, n.next_multiple_of(2)));
                        core::ptr::copy_nonoverlapping(b.indices.as_ptr().cast::<u8>(), data.cast::<u8>().add(offset), n as usize * 2);
                        list.CopyBufferRegion(&self.pool, u64::from(first) * 2, &upload, offset as u64, u64::from(n) * 2);
                        offset += n as usize * 2;
                        let _ = b.entry.range.set((first, n.next_multiple_of(2)));
                        b.entry.pool.store(self.pool.GetGPUVirtualAddress(), Relaxed);
                        b.entry.finest.store(b.levels.first().map_or(f32::INFINITY, |l| l.error).to_bits(), Relaxed);
                        if let Some(t) = b.tree {
                            let at = first * 2;
                            let _ = b.entry.tree.set(Tree { nodes: t.nodes + at, clusters: t.clusters + at, members: t.members + at, ..t });
                        }
                        let _ = b.entry.levels.set(b.levels.into_iter().map(|l| Level { first: l.first + first, ..l }).collect());
                        built(B_TAKEN, 1);
                        b.entry.state.store(table::UPLOADING, Release);
                        s.uploads.push(b.entry);
                    }
                    upload.Unmap(0, None);
                    s._held.push(upload);
                }
            }
        }

        // new meshes
        let waiting: usize = self.submitted.iter().flat_map(|s| &s.jobs).map(|j| j.bytes).sum::<usize>()
            + JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|j| j.bytes).sum::<usize>();
        if waiting < PENDING_READBACK {
            let mut taken = Vec::new();
            let mut bytes = 0usize;
            {
                let mut guard = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(r) = guard.as_mut() {
                    while bytes < FRAME_READBACK {
                        let Some(mesh) = r.order.pop_front() else { break };
                        let Some(request) = r.by_mesh.remove(&mesh) else { continue };
                        // Only what the frames on their way to the GPU draw: the engine keeps those buffers until they
                        // are through, and this copy goes right behind them. Anything else may be freed under it.
                        if request.wanted.iter().any(|(_, _, e)| e.used.load(Relaxed) + 1 < now) {
                            for (_, _, e) in request.wanted {
                                e.give_up(table::CANCELLED, now);
                            }
                            continue;
                        }
                        let source = engine::buffer(request.handle)
                            .and_then(|(va, size)| crate::virtual_geometry::buffers::lookup_engine_buffer(va, size).map(|(res, at, _, _)| (res, at, size)));
                        let Some((resource, at, size)) = source else {
                            for (_, _, e) in request.wanted {
                                e.nothing(table::REASON_BUFFER);
                                add(STAT_REJECTED, 1);
                            }
                            continue;
                        };
                        // the mesh's buffer, and behind it the index lists that are not in it
                        let mut chunks = request.chunks;
                        let mut wanted = Vec::with_capacity(request.wanted.len());
                        let mut copies = vec![(resource, at, 0usize, size as usize)];
                        let mut end = (size as usize + 15) & !15;
                        for (own, sub, e) in request.wanted {
                            if let Some(i) = own {
                                chunks[i].wanted = 1;
                                wanted.push((i, e));
                                continue;
                            }
                            let list = engine::buffer(e.index_buffer).and_then(|(va, _)| {
                                crate::virtual_geometry::buffers::lookup_engine_buffer(va + u64::from(e.index_offset), u64::from(e.indices) * 2)
                            });
                            let Some((resource, at, _, _)) = list else {
                                e.nothing(table::REASON_BUFFER);
                                continue;
                            };
                            chunks.push(BuildChunk { index_offset: end as u32, index_count: e.indices, replaces: u32::from(sub) + 1, wanted: 1, ..chunks[sub as usize] });
                            copies.push((resource, at, end, e.indices as usize * 2));
                            end = (end + e.indices as usize * 2 + 15) & !15;
                            wanted.push((chunks.len() - 1, e));
                        }
                        taken.push((chunks, request.streams, request.of, wanted, copies, end, bytes, request.handle, None));
                        bytes += (end + 255) & !255;
                    }
                }
            }
            {
                let mut again = AGAIN.lock().unwrap_or_else(|e| e.into_inner());
                let mut i = 0;
                while i < again.len() && bytes < FRAME_READBACK {
                    if again[i].0 > now {
                        i += 1;
                        continue;
                    }
                    let (_, handle, entry, before) = again.swap_remove(i);
                    if entry.used.load(Relaxed) + 2 < now {
                        continue; // not drawn any more: its buffer may be another mesh's
                    }
                    let source = engine::buffer(handle).and_then(|(va, size)| crate::virtual_geometry::buffers::lookup_engine_buffer(va, size).map(|(r, at, _, _)| (r, at, size as usize)));
                    let Some((resource, at, size)) = source else { continue };
                    let end = (size + 15) & !15;
                    taken.push((Vec::new(), Vec::new(), (0, 0), vec![(0, entry)], vec![(resource, at, 0usize, size)], size, bytes, handle, Some(before)));
                    bytes += (end + 255) & !255;
                }
            }
            if bytes != 0 {
                let mut data: *mut c_void = core::ptr::null_mut();
                let target = buffer(&self.device, D3D12_HEAP_TYPE_READBACK, bytes).filter(|t| t.Map(0, None, Some(&mut data)).is_ok() && !data.is_null());
                if target.is_none() {
                    failed(0);
                    taken.iter().flat_map(|t| &t.3).filter(|(_, e)| awaited(e)).for_each(|(_, e)| e.give_up(table::FAILED, now + IDLE_FRAMES));
                }
                if let Some(target) = target {
                    if let Err(e) = begin() {
                        taken.iter().flat_map(|t| &t.3).filter(|(_, e)| awaited(e)).for_each(|(_, e)| e.give_up(table::FAILED, now + IDLE_FRAMES));
                        return Err(e);
                    }
                    let memory = Arc::new(Readback { _resource: target.clone(), data: data.cast() });
                    for (chunks, streams, of, wanted, copies, size, offset, handle, before) in taken {
                        for (resource, at, to, n) in copies {
                            list.CopyBufferRegion(&target, (offset + to) as u64, &resource, at, n as u64);
                            s._held.push(resource);
                        }
                        s.jobs.push(Job { memory: memory.clone(), offset, bytes: size, chunks, streams, of, wanted, handle, before });
                    }
                    add(STAT_READBACK_BYTES, bytes as u64);
                }
            }
        }

        Ok(())
    }
    /// Room in the pool: the chains no frame drew lately are not drawn from the next one on, and their ranges come back when
    /// nobody reads them any more.
    fn evict(&mut self, now: u64) {
        let idle = table::collect(now, IDLE_FRAMES / 4);
        add(STAT_EVICTED, idle.len() as u64);
        idle.into_iter().for_each(|e| self.leaving.retire(e));
    }
    fn report(&self) {
        let (mut ready, mut nothing) = (0, 0);
        table::each(|e| match e.state.load(Relaxed) {
            table::RESIDENT => ready += 1,
            table::NOTHING => nothing += 1,
            _ => {}
        });
        put(STAT_ENTRIES, u64::from(table::ENTRIES.load(Relaxed)));
        put(STAT_READY, ready);
        put(STAT_NOTHING, nothing);
        put(STAT_POOL_BYTES, (u64::from(POOL_INDICES) - self.ranges.free()) * 2);
        // (a mesh whose bytes are on their way back from the GPU is asked for still)
        let asked = REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.order.len()) + self.submitted.iter().map(|s| s.jobs.len()).sum::<usize>();
        let (jobs, active) = {
            let jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
            (jobs.len() as u64, CyberpunkVR_VirtualGeometryBuilds[B_ACTIVE].load(Relaxed))
        };
        let ready = BUILT.lock().unwrap_or_else(|e| e.into_inner()).len() as u64 + self.submitted.iter().map(|s| s.uploads.len() as u64).sum::<u64>();
        for (what, n) in [(B_ASKED, asked as u64), (B_JOBS, jobs), (B_READY, ready)] {
            CyberpunkVR_VirtualGeometryBuilds[what].store(n, Relaxed);
        }
        put(STAT_QUEUED, asked as u64 + jobs + active + ready);
    }
}

/// Every entry as a line of JSON (the check's counters included), for tools/virtual_geometry.
pub fn dump(path: &std::path::Path) {
    use std::fmt::Write;
    let mut text = String::new();
    table::each(|e| {
        let f = |at: usize| f32::from_le_bytes(e.binding[at..at + 4].try_into().unwrap());
        let levels: Vec<String> = e.levels.get().into_iter().flatten().map(|l| format!("[{},{:e}]", l.count, l.error)).collect();
        let choices: Vec<u32> = e.choices.iter().map(|c| c.swap(0, Relaxed)).collect();
        let _ = writeln!(
            text,
            "{{\"mesh\":{},\"sub\":{},\"indices\":{},\"factory\":{},\"flags\":{},\"lodMask\":{},\"state\":{},\"reason\":{},\"broken\":{},\"stages\":{},\"used\":{},\"half\":[{:e},{:e},{:e}],\"choices\":{:?},\"levels\":[{}]}}",
            e.mesh, e.sub, e.indices, e.factory, e.flags, e.lod_mask, e.state.load(Relaxed), e.reason.load(Relaxed), e.broken.load(Relaxed) != u64::MAX,
            e.stages.swap(0, Relaxed), e.used.load(Relaxed), f(48), f(52), f(56), choices, levels.join(",")
        );
    });
    if let Err(error) = std::fs::write(path, text) {
        cvr_host::log!("[virtual-geometry] {}: {error}\n", path.display());
    }
}
