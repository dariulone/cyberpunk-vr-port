//! REDengine 2.51's mesh chunk structures (IDA: sub_1434EF0C0, sub_1434EBBF0, sub_1434EC880, sub_1434ED6E0,
//! sub_143546100; checked against the live process 2026-12-22).

use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

const RENDER_SYSTEM: usize = 0x4FC_2BE0;
const ELEMENT_MANAGER: usize = 0x4628;
const PROXIES: usize = 0x27_0248;
const POSES: usize = 216;
const POSE_MEMORY: usize = 942_144;
const RESOURCES: usize = 0x4FD_3DB8;
/// The pipelines behind the packets' numbers: 32 bytes each in the element manager, the engine's own handle first.
const PIPELINE_RECORDS: usize = 0x24_0110;
/// By that handle, 40 bytes each: the vertex shader's object (its code, its size) at the start.
const PIPELINE_SHADERS: usize = 12_577_576;
const RESOURCE_STRIDE: usize = 176;
const RESOURCE_SIZE: usize = 6_032_120;
const RESOURCE_VA: usize = 6_032_128;

/// The packet's flags: the persistent transform table is drawn from directly; half of a two-sided index list.
pub const PACKET_PERSISTENT: u64 = 1 << 59;
pub const PACKET_HALF: u64 = 1 << 53;
pub const CHUNK_TWO_SIDED: u8 = 4;

pub const CHUNK_BYTES: usize = 248;
pub const BINDING_BYTES: usize = 144;

/// A mesh chunk as a render packet names it.
#[derive(Clone, Copy)]
pub struct Chunk {
    pub mesh: usize,
    pub sub: u16,
    pub indices: u32,
    pub two_sided: bool,
    /// The chunk's own index list, or the one the engine made for this proxy (the triangles clothes hide left out):
    /// a buffer handle and the offset in bytes.
    pub index_buffer: u32,
    pub index_offset: u32,
    pub own_indices: bool,
    /// Its tree of clusters is meant (mode 7), not its chain (mode 6): another entry of the table.
    pub tree: bool,
}

#[cfg(feature = "rust-build")]
#[inline]
fn exe_base() -> usize {
    // SAFETY: written once, before the engine draws.
    unsafe { crate::stereo_shared::g_exe_base as usize }
}
/// The tests' builds have no engine: nothing in them reads its structures.
#[cfg(not(feature = "rust-build"))]
fn exe_base() -> usize {
    unreachable!("no engine in this build")
}
#[inline]
unsafe fn read<T: Copy>(at: usize) -> T {
    core::ptr::read_unaligned(at as *const T)
}

/// The builder's kMinTriangles.
const MIN_INDICES: u32 = 24 * 3;
/// The size of the joints' matrices of the frame.
pub unsafe fn pose_bytes() -> u32 {
    let system = read::<usize>(exe_base() + RENDER_SYSTEM);
    let poses = if system == 0 { 0 } else { read::<usize>(system + POSES) };
    if poses == 0 { 0 } else { read::<u32>(poses + 8) }
}
/// The chunk of a packet's 64-byte record, when it is a CRenderMesh chunk (kind 0).
///
/// # Safety
/// `record` is the element manager's chunk record the engine is about to draw.
#[inline]
pub unsafe fn chunk(record: *const u8) -> Option<Chunk> {
    let r = record as usize;
    // (fewer triangles than the builder takes: nothing to gain, and no need to read the mesh)
    if record.is_null() || *record != 0 || read::<u32>(r + 32) < MIN_INDICES {
        return None;
    }
    let mesh = read::<usize>(r + 8);
    let sub = read::<u16>(r + 42);
    if mesh == 0 || u32::from(sub) >= chunk_count(mesh) {
        return None;
    }
    let binding = binding(mesh, sub)? as usize;
    let own_indices = read::<u32>(r + 16).wrapping_sub(1) > 0x7FFF_FFFE;
    let (index_buffer, index_offset) = if own_indices { (read::<u32>(binding + 116), read::<u32>(binding + 120)) } else { (read::<u32>(r + 16), read::<u32>(r + 28)) };
    Some(Chunk { mesh, sub, indices: read::<u32>(r + 32), two_sided: two_sided(record), index_buffer, index_offset, own_indices, tree: false })
}
/// The engine may draw the first half of the chunk's index list alone.
#[inline]
pub unsafe fn two_sided(record: *const u8) -> bool {
    *record.add(40) & CHUNK_TWO_SIDED != 0
}
#[inline]
pub unsafe fn chunk_count(mesh: usize) -> u32 {
    read::<u32>(mesh + 0xA8)
}
/// A mesh's chunks, and where their bindings are.
#[inline]
pub unsafe fn mesh(mesh: usize) -> (u32, usize) {
    (chunk_count(mesh), read::<usize>(mesh + 0xC0))
}
/// The levels of detail a chunk is drawn in, a bit each.
#[inline]
pub unsafe fn lod_mask(mesh: usize, sub: u16) -> u32 {
    description(mesh, sub).map_or(0, |d| u32::from(*d.add(245)))
}
/// The vertex factory a chunk of a mesh asks for; `RIGID`: that of what neither bends nor is a vehicle's.
#[inline]
pub unsafe fn factory(mesh: usize, sub: u16) -> u8 {
    description(mesh, sub).map_or(0, |d| *d.add(244))
}
pub const RIGID: u8 = 2;
/// A chunk of a mesh that need not be drawn: with its own index list, for its tree.
pub unsafe fn of_mesh(mesh: usize, sub: u16) -> Option<Chunk> {
    let (d, b) = (description(mesh, sub)? as usize, binding(mesh, sub)? as usize);
    Some(Chunk { mesh, sub, indices: read::<u32>(d + 232), two_sided: read::<u8>(d + 242) & CHUNK_TWO_SIDED != 0, index_buffer: read::<u32>(b + 116), index_offset: read::<u32>(b + 120), own_indices: true, tree: true })
}
/// The chunk's 248-byte record: vertex elements, strides, index and vertex counts, LOD mask, vertex factory.
#[inline]
pub unsafe fn description(mesh: usize, sub: u16) -> Option<*const u8> {
    let base = read::<usize>(mesh + 0xA0);
    (base >= 0x10000).then(|| (base + CHUNK_BYTES * sub as usize) as *const u8)
}
/// The chunk's 144-byte binding record: stream offsets, quantization, buffer handle, index offset.
#[inline]
pub unsafe fn binding(mesh: usize, sub: u16) -> Option<*const u8> {
    let base = read::<usize>(mesh + 0xC0);
    (base >= 0x10000).then(|| (base + BINDING_BYTES * sub as usize) as *const u8)
}
/// The GPU address and size of the engine's buffer behind a resource handle.
#[inline]
pub unsafe fn buffer(handle: u32) -> Option<(u64, u64)> {
    let table = read::<usize>(exe_base() + RESOURCES);
    if table == 0 || handle == 0 || handle > 0x7FFF_FFFF {
        return None;
    }
    let entry = table + RESOURCE_STRIDE * (handle as usize - 1);
    let (size, va) = (read::<u32>(entry + RESOURCE_SIZE), read::<u64>(entry + RESOURCE_VA));
    (va != 0 && size != 0).then_some((va, u64::from(size)))
}
/// The D3D12 views, constants and vertex layout sub_143546100 binds for a chunk of the plain kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Placed {
    /// D3D12_VERTEX_BUFFER_VIEWs and the D3D12_INDEX_BUFFER_VIEW.
    pub vertices: [[u32; 4]; 4],
    pub indices: [u32; 4],
    pub count: u32,
    pub two_sided: bool,
    pub quantization: [u32; 8],
    /// What the engine's pipelines are found by, of the vertex layout.
    pub layout: u32,
    /// The buffers' handles; 0: none.
    pub buffers: [u32; 5],
}
const CHUNK_RECORDS: usize = 0x50;
const RESOURCE_KIND: usize = 6_032_126;
const LAYOUT_STRIDE: usize = 1224;
const LAYOUT_HASH: usize = 12_921_844;
#[inline]
fn is_handle(h: u32) -> bool {
    h.wrapping_sub(1) <= 0x7FFF_FFFE
}
/// The 64-byte record behind a packet's chunk number.
#[inline]
pub fn record(manager: usize, chunk: usize) -> *const u8 {
    (manager + CHUNK_RECORDS + 64 * chunk) as *const u8
}
/// The indices of a chunk, as `placed` has them.
///
/// # Safety
/// As `placed`.
#[inline]
pub unsafe fn count(manager: usize, chunk: usize) -> u32 {
    read::<u32>(manager + CHUNK_RECORDS + 64 * chunk + 32)
}
/// What `placed` and `stencil` will read of these chunks and objects is asked for, a link of the chain at a time: each of
/// them waits for memory three times over, and none for another.
///
/// # Safety
/// As `placed`; the chunks and objects are those of the manager's packets.
pub unsafe fn records_soon(manager: usize, chunk: usize, object: usize) {
    use core::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
    _mm_prefetch::<_MM_HINT_T0>((manager + CHUNK_RECORDS + 64 * chunk) as *const i8);
    _mm_prefetch::<_MM_HINT_T0>((manager + PROXIES + 24 * object) as *const i8);
}
/// And what their records name (`records_soon` first), a link of the chain at a time.
///
/// # Safety
/// As above.
pub unsafe fn placed_soon(manager: usize, chunks: &[usize]) {
    use core::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
    let ask = |at: usize| _mm_prefetch::<_MM_HINT_T0>(at as *const i8);
    let mesh = |chunk: usize| {
        let record = manager + CHUNK_RECORDS + 64 * chunk;
        (read::<u8>(record) == 0).then(|| (read::<usize>(record + 8), read::<u16>(record + 42))).filter(|m| m.0 != 0)
    };
    let bound = |chunk: usize| mesh(chunk).filter(|(mesh, sub)| u32::from(*sub) < chunk_count(*mesh)).and_then(|(mesh, sub)| binding(mesh, sub).map(|b| b as usize));
    for &chunk in chunks {
        if let Some((mesh, _)) = mesh(chunk) {
            ask(mesh + 0xA8);
            ask(mesh + 0xE0);
        }
    }
    for &chunk in chunks {
        if let Some(b) = bound(chunk) {
            ask(b);
            ask(b + 64);
            ask(b + 128);
        }
    }
    let resources = read::<usize>(exe_base() + RESOURCES);
    if resources == 0 {
        return;
    }
    // (a buffer's size and its address are in two lines)
    let entry = |handle: u32| {
        if is_handle(handle) {
            let at = resources + RESOURCE_STRIDE * (handle as usize - 1) + RESOURCE_SIZE;
            ask(at);
            ask(at + 8);
        }
    };
    for &chunk in chunks {
        if let Some(b) = bound(chunk) {
            entry(read::<u32>(b + 116));
            let flags = read::<u8>(b + 141);
            if flags & 2 == 0 {
                (0..usize::from(flags >> 2 & 0xF).min(4)).for_each(|i| entry(read::<u32>(b + 4 * i)));
            }
        }
    }
}
/// A chunk by the packets' number, when nothing but the mesh itself says how it is drawn: no index list or vertices of the
/// object's own, no stream of its own beside the vertex buffers, four of them at most.
///
/// # Safety
/// `manager` is the element manager, one of whose packets names the chunk.
pub unsafe fn placed(manager: usize, chunk: usize) -> Option<Placed> {
    let record = manager + CHUNK_RECORDS + 64 * chunk;
    let resources = read::<usize>(exe_base() + RESOURCES);
    let (kind, mesh, sub, count) = (read::<u8>(record), read::<usize>(record + 8), read::<u16>(record + 42), read::<u32>(record + 32));
    if kind != 0 || mesh == 0 || resources == 0 || count == 0 || is_handle(read::<u32>(record + 16)) || is_handle(read::<u32>(record + 20)) || u32::from(sub) >= chunk_count(mesh) {
        return None;
    }
    // vertices made anew every frame, for objects that have some
    let made = read::<usize>(mesh + 0xE0);
    if made != 0 && is_handle(read::<u32>(made + 8 * sub as usize)) {
        return None;
    }
    let b = binding(mesh, sub)? as usize;
    let flags = read::<u8>(b + 141);
    let (streams, one_buffer) = (usize::from(flags >> 2 & 0xF), flags & 2 != 0);
    let (layout, own, index_offset) = (read::<u32>(b + 112), read::<u32>(b + 116), read::<u32>(b + 120));
    if streams > 4 || !is_handle(layout) || !is_handle(own) || is_handle(read::<u32>(b + 132)) {
        return None;
    }
    let mut p = Placed {
        count,
        two_sided: two_sided(record as *const u8),
        quantization: read(b + 48),
        layout: read(resources + LAYOUT_STRIDE * (layout as usize - 1) + LAYOUT_HASH),
        ..Default::default()
    };
    let view = |handle: u32, offset: u32| {
        let (va, size) = buffer(handle)?;
        let (va, size) = (va + u64::from(offset), size.checked_sub(u64::from(offset))?);
        Some([va as u32, (va >> 32) as u32, size as u32])
    };
    let [low, high, size] = view(own, index_offset)?;
    let wide = !one_buffer && (read::<u8>(resources + RESOURCE_STRIDE * (own as usize - 1) + RESOURCE_KIND) & 0xF).wrapping_sub(3) & 0xFD != 0;
    p.indices = [low, high, size, if wide { 42 } else { 57 }]; // DXGI_FORMAT_R32_UINT, R16_UINT
    p.buffers[4] = own;
    for i in 0..streams {
        let handle = if one_buffer { own } else { read::<u32>(b + 4 * i) };
        if !is_handle(handle) {
            continue;
        }
        let [low, high, size] = view(handle, read::<u32>(b + 28 + 4 * i))?;
        p.vertices[i] = [low, high, size, u32::from(read::<u8>(b + 20 + i))];
        if !one_buffer {
            p.buffers[i] = handle;
        }
    }
    Some(p)
}
/// The object's stencil value (sub_1434EE4E0, for a chunk of the plain kind).
///
/// # Safety
/// `manager` is the element manager, one of whose packets names the object.
#[inline]
pub unsafe fn stencil(manager: usize, object: usize) -> u8 {
    read::<u8>(manager + PROXIES + 24 * object + 7)
}
/// The transforms of `n` instances out of the frame's table, as sub_1434ECCF0 collects them.
///
/// # Safety
/// `manager` is the element manager, one of whose packets names them.
#[inline]
pub unsafe fn frame_instances(manager: usize, first: usize) -> *const [u8; 48] {
    (manager + FRAME_INSTANCES + 48 * first) as *const [u8; 48]
}
const FRAME_INSTANCES: usize = 0x57_0280;
type UseBuffer = unsafe extern "C" fn(usize, u32, u32) -> i64;
const USE_BUFFER_RVA: usize = 0x390_2660;
/// Its first bytes: what is called is what was read.
const USE_BUFFER_CODE: [u8; 32] = [
    0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x6C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83, 0xEC, 0x30, 0x8B, 0xDA, 0x41, 0x8B, 0xE8, 0xFF, 0xCA, 0x48, 0x8B, 0xF9, 0x48, 0x69,
];
/// sub_143902660 for a vertex and index buffer: the engine keeps the buffer in video memory while the list may run, and
/// follows its state. The engine does so for every draw it makes itself.
pub struct UseBuffers(UseBuffer);
impl UseBuffers {
    pub fn find() -> Option<Self> {
        let at = exe_base() + USE_BUFFER_RVA;
        // SAFETY: the game's code.
        unsafe { (read::<[u8; 32]>(at) == USE_BUFFER_CODE).then(|| Self(core::mem::transmute::<usize, UseBuffer>(at))) }
    }
    /// # Safety
    /// `context` is the render context this thread records with, `handle` a live buffer's.
    #[inline]
    pub unsafe fn note(&self, context: usize, handle: u32) {
        const VERTICES_AND_INDICES: u32 = 3;
        (self.0)(context, handle, VERTICES_AND_INDICES);
    }
}
/// The table everything a frame draws is in; 0: none yet.
pub unsafe fn element_manager() -> usize {
    let system = read::<usize>(exe_base() + RENDER_SYSTEM);
    if system == 0 { 0 } else { read::<usize>(system + ELEMENT_MANAGER) }
}
/// The engine's pipeline a packet's number stands for (sub_1434EF0C0 binds it with sub_1438EB560); 0: none.
///
/// # Safety
/// `manager` is the element manager, `number` one it gave.
pub unsafe fn pipeline_handle(manager: usize, number: usize) -> u32 {
    read::<u32>(manager + PIPELINE_RECORDS + 32 * number)
}
/// What a pipeline's vertex shader does with the vertices; None when the engine has no code for it (yet).
///
/// # Safety
/// `handle` is a live pipeline's.
pub unsafe fn pipeline_motion(handle: u32) -> Option<super::motion::Motion> {
    let table = read::<usize>(exe_base() + RESOURCES);
    if table == 0 || handle == 0 || handle > 0x7FFF_FFFF {
        return None;
    }
    let shader = read::<usize>(table + PIPELINE_SHADERS + 40 * (handle as usize - 1));
    if shader == 0 {
        return None;
    }
    let (code, size) = (read::<usize>(shader), read::<u32>(shader + 8) as usize);
    if code == 0 || !(32..1 << 20).contains(&size) || read::<u32>(code) != u32::from_le_bytes(*b"DXBC") {
        return None;
    }
    Some(super::motion::Motion::of_code(core::slice::from_raw_parts(code as *const u8, size)))
}
/// The persistent transforms (packets with `PACKET_PERSISTENT`): a GPU buffer of the engine's, 131072 x 48 bytes, whose
/// index the packet holds where others name the frame's own table (em+0x570280 -- NOT the same numbers). The engine has
/// no CPU copy of it; this one follows its uploads. Nothing uploaded yet: zeros, a transform nothing is chosen by.
pub const PERSISTENT: usize = 0x2_0000;
static PERSISTENT_COPY: [[AtomicU32; 12]; PERSISTENT] = [const { [const { AtomicU32::new(0) }; 12] }; PERSISTENT];

/// Uploads the copy does not have yet: while mode 6 draws, it changes between two frames only, so that every pass of a
/// frame reads the same transform.
struct Waiting {
    drawing: bool,
    uploads: Vec<(usize, Vec<u32>)>,
}
static WAITING: std::sync::Mutex<Waiting> = std::sync::Mutex::new(Waiting { drawing: false, uploads: Vec::new() });
/// The frame a transform was last written in, and last chosen by in, by a count of their own (0: never). The engine queues
/// its uploads and gives the queue to the GPU twice a frame: as the frame begins, and in front of the view's passes. What it
/// writes between the frame's begin and the view's passes the GPU has for this frame's draws, the copy for the next one's:
/// whoever chooses by the copy has to ask `persistent_written`, or a thing that has just come is judged by the place of what
/// had its number before.
static WRITTEN: [AtomicU32; PERSISTENT] = [const { AtomicU32::new(0) }; PERSISTENT];
static CHOSEN: [AtomicU32; PERSISTENT] = [const { AtomicU32::new(0) }; PERSISTENT];
static FRAME: AtomicU32 = AtomicU32::new(1);
/// The last frame whose view gave the queue to the GPU: what is written later in it is the next one's.
static GIVEN: AtomicU32 = AtomicU32::new(0);
/// Transforms this frame had chosen by when they were written, which no part of the queue has taken yet.
static LATE: AtomicU32 = AtomicU32::new(0);
/// Since the start: 0 uploads within a frame that is drawn; 1 transforms in them; 2 of those the ones the frame had chosen
/// by before; 3 walks and batches left whole for a transform written in their frame, 4 for being asked before the view gave
/// the queue; 5, 6 the queue given to the GPU by a view, as a frame begins; 7 of 2 the ones a view of the same frame still
/// gave to the GPU: chosen by another place than they are drawn at, which must never be.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPersistent: [core::sync::atomic::AtomicU64; 8] = [const { core::sync::atomic::AtomicU64::new(0) }; 8];
/// The engine gave the queue to the GPU (after it has): in front of a view's passes, or as a frame begins, or where there is
/// no frame, to let go of what waits (sub_1434CE020). The last two are jobs of the frames' own chain: they wait for the frame
/// before and never come in the middle of one.
pub fn persistent_given(by_view: bool) {
    use core::sync::atomic::Ordering::SeqCst;
    let late = LATE.swap(0, SeqCst);
    CyberpunkVR_VirtualGeometryPersistent[if by_view { 5 } else { 6 }].fetch_add(1, Relaxed);
    if by_view {
        CyberpunkVR_VirtualGeometryPersistent[7].fetch_add(u64::from(late), Relaxed);
        GIVEN.store(FRAME.load(SeqCst), SeqCst);
    }
}
const ROW_SEQS: usize = 4096;
static ROW_SEQ: [AtomicU32; ROW_SEQS] = [const { AtomicU32::new(0) }; ROW_SEQS];

fn persistent_write(first: usize, words: impl ExactSizeIterator<Item = u32>) {
    let len = words.len();
    let rows = (first / 12)..((first + len).div_ceil(12)).min(PERSISTENT);
    let mut at = first;
    let mut it = words;
    while let Some(word) = it.next() {
        let r = at / 12;
        if r >= PERSISTENT {
            break;
        }
        let seq = &ROW_SEQ[r & (ROW_SEQS - 1)];
        let s = seq.load(Relaxed);
        seq.store(s.wrapping_add(1), Relaxed);
        core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
        PERSISTENT_COPY[r][at % 12].store(word, Relaxed);
        at += 1;
        while at / 12 == r {
            let Some(next) = it.next() else { break };
            PERSISTENT_COPY[r][at % 12].store(next, Relaxed);
            at += 1;
        }
        seq.store(s.wrapping_add(2), core::sync::atomic::Ordering::Release);
    }
    super::super::groups::table::changed(rows);
}
/// While `then` runs the copy does not change.
pub fn persistent_still<R>(then: impl FnOnce() -> R) -> R {
    let _waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    then()
}
/// Atomically reads row `row` (12 words) without torn 3x4 transforms.
#[inline]
pub fn persistent_words(row: usize) -> Option<[u32; 12]> {
    let copy = PERSISTENT_COPY.get(row)?;
    let seq = &ROW_SEQ[row & (ROW_SEQS - 1)];
    for _ in 0..64 {
        let s = seq.load(core::sync::atomic::Ordering::Acquire);
        if s & 1 != 0 {
            core::hint::spin_loop();
            continue;
        }
        let words: [u32; 12] = core::array::from_fn(|i| copy[i].load(Relaxed));
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        if seq.load(Relaxed) == s {
            return Some(words);
        }
    }
    Some(core::array::from_fn(|i| copy[i].load(Relaxed)))
}
/// Atomically reads the `i`th persistent transform from the one a packet names on, if in range.
#[inline]
pub fn persistent_words_of(packet_word: u64, i: u32) -> Option<[u32; 12]> {
    let index = ((packet_word >> 33) as usize & (PERSISTENT - 1)) + i as usize;
    persistent_words(index)
}
/// A row of the copy (safe both inside and outside `persistent_still`).
#[inline]
pub fn persistent_row(row: usize) -> [u8; 48] {
    let words = persistent_words(row).unwrap_or([0; 12]);
    // SAFETY: numbers.
    unsafe { core::mem::transmute(words) }
}
/// The row a packet's persistent instances begin at.
pub fn persistent_index(packet_word: u64) -> usize {
    (packet_word >> 33) as usize & (PERSISTENT - 1)
}
/// An upload into the persistent transforms: `words` numbers from `first` on.
///
/// # Safety
/// The engine's array (sub_1434EE170's argument).
pub unsafe fn persistent_uploaded(data: *const u32, words: u32, first: u32) {
    let (first, words) = (first as usize * 12, (0..words as usize).map(|i| core::ptr::read_unaligned(data.add(i))));
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    if waiting.drawing {
        let (now, rows) = (FRAME.load(Relaxed), first / 12..(first + words.len()).div_ceil(12));
        let mut late = 0;
        for i in rows.clone().take_while(|i| *i < PERSISTENT) {
            WRITTEN[i].store(now, core::sync::atomic::Ordering::SeqCst);
            late += u32::from(CHOSEN[i].load(core::sync::atomic::Ordering::SeqCst) == now);
        }
        LATE.fetch_add(late, core::sync::atomic::Ordering::SeqCst);
        for (to, n) in CyberpunkVR_VirtualGeometryPersistent.iter().zip([1, rows.len() as u64, u64::from(late)]) {
            to.fetch_add(n, Relaxed);
        }
        waiting.uploads.push((first, words.collect()));
    } else {
        persistent_write(first, words);
    }
}
/// A frame is about to begin; `drawing`: mode 6 draws it.
pub fn persistent_settle(drawing: bool) {
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    waiting.drawing = drawing;
    // (0 is never a frame's)
    FRAME.store(FRAME.load(Relaxed).wrapping_add(1).max(1), Relaxed);
    for (first, words) in core::mem::take(&mut waiting.uploads) {
        persistent_write(first, words.into_iter());
    }
}
/// Whether any of `n` persistent transforms from the one a packet names on was written in this frame, or still may be for
/// this frame's draws: then the copy may have another one than the GPU, and nothing may be chosen by it.
#[inline]
pub fn persistent_written(packet_word: u64, n: u32) -> bool {
    use core::sync::atomic::Ordering::SeqCst;
    let index = (packet_word >> 33) as usize & (PERSISTENT - 1);
    let now = FRAME.load(Relaxed);
    if GIVEN.load(SeqCst) != now {
        CyberpunkVR_VirtualGeometryPersistent[4].fetch_add(1, Relaxed);
        return true;
    }
    let mut any = false;
    for i in index..(index + n as usize).min(PERSISTENT) {
        CHOSEN[i].store(now, SeqCst);
        any |= WRITTEN[i].load(SeqCst) == now;
    }
    if any {
        CyberpunkVR_VirtualGeometryPersistent[3].fetch_add(1, Relaxed);
    }
    any
}
/// What this frame's first pass that asked was told of a persistent transform (`persistent_written`), for all of them: the
/// frame, and below it the word.
static SAID: [AtomicU32; PERSISTENT] = [const { AtomicU32::new(0) }; PERSISTENT];
/// Whether nothing is chosen by the `i`th transform from the one a packet names on in this frame: the same for every pass.
pub fn persistent_late(packet_word: u64, i: u32) -> bool {
    use core::sync::atomic::Ordering::SeqCst;
    let index = ((packet_word >> 33) as usize & (PERSISTENT - 1)) + i as usize;
    let Some(said) = SAID.get(index) else { return true };
    let (now, was) = (FRAME.load(Relaxed) << 1, said.load(SeqCst));
    if was & !1 == now {
        return was & 1 != 0;
    }
    let late = persistent_written((index as u64) << 33, 1);
    match said.compare_exchange(was, now | u32::from(late), SeqCst, SeqCst) {
        Err(other) if other & !1 == now => other & 1 != 0,
        _ => late,
    }
}
/// `n` persistent transforms from the one a packet names on.
#[inline]
pub fn persistent_transforms(packet_word: u64, n: u32) -> Option<*const [u8; 48]> {
    let index = (packet_word >> 33) as usize & (PERSISTENT - 1);
    (index + n as usize <= PERSISTENT).then(|| PERSISTENT_COPY[index].as_ptr().cast())
}

/// The proxy a packet names and its world box: metres, as the engine culls it (the check's reference).
pub unsafe fn proxy_bounds(packet: *const u64) -> Option<(usize, [f32; 6])> {
    let system = read::<usize>(exe_base() + RENDER_SYSTEM);
    let manager = if system == 0 { 0 } else { read::<usize>(system + ELEMENT_MANAGER) };
    if manager == 0 {
        return None;
    }
    let id = (*packet.add(1) & 0x3_FFFF) as usize;
    let proxy = (read::<u64>(manager + PROXIES + 24 * id) & 0x00FF_FFFF_FFFF_FFFF) as usize;
    if proxy < 0x10000 {
        return None;
    }
    let b = read::<[f32; 6]>(proxy + 0x50);
    (b.iter().all(|v| v.is_finite()) && (0..3).all(|a| b[a] <= b[a + 3])).then_some((proxy, b))
}

/// The pose a skinned instance names (its last 16 bytes start with the byte offset): 3x4 matrices from the mesh's
/// space to the instance's, in the animation's own memory (sub_1434FFFC0; sub_1434E5C40 uploads it 48 bytes further).
/// None unless all `joints` of them lie inside it.
#[inline]
pub unsafe fn pose(instance: *const [u8; 64], joints: usize) -> Option<*const [f32; 12]> {
    let offset = read::<u32>(instance as usize + 48) as usize;
    let system = read::<usize>(exe_base() + RENDER_SYSTEM);
    if system == 0 || offset < 48 {
        return None;
    }
    let poses = read::<usize>(system + POSES);
    if poses == 0 {
        return None;
    }
    let (memory, size) = (read::<usize>(poses + POSE_MEMORY), read::<u32>(poses + 8) as usize);
    (memory != 0 && offset - 48 + 48 * joints <= size).then(|| (memory + offset - 48) as *const [f32; 12])
}

/// The batch the packet recorder collects instances into (sub_1434EF0C0's r15).
#[derive(Clone, Copy)]
pub struct Batch(pub *mut c_void);
impl Batch {
    unsafe fn field<T: Copy>(self, offset: usize) -> T {
        read::<T>(self.0 as usize + offset)
    }
    pub unsafe fn record(self) -> *const u8 {
        self.field(72)
    }
    /// The 48-byte instances: transforms alone.
    pub unsafe fn plain(self) -> (*mut [u8; 48], u32) {
        (self.field(0), self.field(12))
    }
    /// The 64-byte instances: a transform and the skinning offsets.
    pub unsafe fn skinned(self) -> (*mut [u8; 64], u32) {
        (self.field(16), self.field(28))
    }
}
