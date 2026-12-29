//! The groups' commands on the GPU: before the engine's lists are given to a queue, a list of ours writes what is new in
//! the scene's table and makes the commands and counts of every span those lists draw.

use crate::virtual_geometry::memory;
use super::plan::Member;
use super::{once, scene, Item, Job, Seen};
use crate::virtual_geometry::pages;
use core::ffi::c_void;
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

/// The chunk's constants, vertex buffers 0..3, the index buffer, the indexed draw; 4 bytes to spare, so that the next one's
/// addresses are aligned.
pub const COMMAND_BYTES: u32 = 4 * 16 + 16 + 8 + 20 + 4;
/// Commands and counts there is room for, in all lists that are not over.
pub const COMMANDS: u32 = 1 << 16;
pub const COUNTS: u32 = 1 << 14;
/// And instances of a frame, 48 bytes each.
pub const INSTANCES: u32 = 1 << 16;
/// Where in one what the engine's own draw is given begins: its buffers and the draw (`late_signature`).
pub const LATE_AT: u32 = 8;
/// Clusters there is room for between the walks and their copies, 16 bytes each. (A tree has 4096 at most.)
pub const CLUSTERS: u32 = 1 << 18;
/// The `which`th draw of a span, by what it is: the engine gives its draws in another order every frame, and a fault has to
/// stay with one of them.
fn drawn_of(members: &[super::plan::Member], which: u32) -> u32 {
    let mixed = |m: &super::plan::Member| {
        let x = (u64::from(m.slot) << 32 | u64::from(m.instances)).wrapping_add(u64::from(which).wrapping_mul(0xA24B_AED4_963E_E407)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (x ^ x >> 32).wrapping_mul(0x9FB2_1C65_1E98_DF25) >> 16
    };
    (0..members.len()).min_by_key(|i| mixed(&members[*i])).unwrap_or(0) as u32
}
/// Of vg_group_args.hlsl's `Totals`: commands, stale ones, instances (2 words), triangles (2), groups, instances of a walk
/// out of both views. From `CUTS_AT` on of
/// vg_group_cut.hlsl's: walks; nodes looked at, those neither eye sees; clusters looked at, outside of both views, turned
/// away from both eyes, -, drawn ones that are coarser than the chunk, seen by one eye alone; walks without room; triangles
/// of the chunks (2 words) and of what is left of them (2); clusters drawn; of those seen by one eye, the left one's; walks
/// that missed a page, those drawn from pages, the bytes of their clusters (2). At `SPARED_AT` the triangles all draws by
/// walks had less than their chunks, in every pass.
/// Behind it whole draws the GPU was asked about, those neither eye sees, their triangles, those that are out of both views.
/// Then parts of the world, those neither eye sees, the draws that went with them.
pub const TOTALS: usize = SPARED_AT + 8;
pub const ASKED_AT: usize = SPARED_AT + 1;
pub const SPARED_AT: usize = CUTS_AT + CUTS;
const _: () = assert!(SPARED_AT * 4 == 112);
pub const CUTS_AT: usize = 8;
pub const CUTS: usize = 20;
const TOTAL_BYTES: u64 = 4 * TOTALS as u64;

/// shaders/hlsl/vg_group_args.hlsl (build.rs).
static SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_args.dxil"));
static LOOKS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_looks.dxil"));
static CELLS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_cells.dxil"));
static CUT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_cut.dxil"));
static COPY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_cut_copy.dxil"));
static DEPTHS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_depths.dxil"));
/// What was drawn of a frame's depth, as a copy of a texture has it: rows of 32 bits a pixel.
#[derive(Clone)]
pub struct Depth {
    pub pixels: ID3D12Resource,
    pub pitch: u32,
    /// Either eye's picture in it: left, top, width, height. (Of one size.)
    pub eyes: [[u32; 4]; 2],
    /// The frame of lod/mod.rs it is of.
    pub frame: u64,
    /// Monotonic serial for same-frame depth copies (a later copy within the same frame supersedes an earlier one).
    pub serial: u64,
}
/// Where a copy of such a target's depth is in a buffer, and the buffer's bytes; None: it is no depth of 32 bits with one
/// sample a pixel, and hides nothing.
pub unsafe fn place_of(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64)> {
    if desc.SampleDesc.Count != 1 {
        return None;
    }
    let (mut at, mut row, mut total) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0);
    device.GetCopyableFootprints(desc, 0, 1, 0, Some(&mut at), None, Some(&mut row), Some(&mut total));
    // (the first plane is the depth, 32 bits of it)
    (row == desc.Width * 4).then_some((at, total))
}
/// The levels of a picture: the byte each begins at, its width and height; the bytes of all.
pub fn levels(width: u32, height: u32) -> (Vec<[u32; 4]>, u32) {
    let (mut all, mut bytes, mut size) = (Vec::new(), 0, [width, height]);
    while all.len() < 12 && (size != [1, 1] || all.is_empty()) {
        size = size.map(|s| s.div_ceil(2));
        all.push([bytes, size[0], size[1], 0]);
        bytes += size[0] * size[1] * 4;
    }
    (all, bytes)
}
/// What nobody is to name any more, kept for as long as the GPU may read it. That is a fact and no number of frames: when
/// the last one who names it is gone the queue is asked for its word (`mark`), and it is given up when that has come.
pub struct Retired<T>(Vec<(Option<u64>, T)>);
impl<T> Default for Retired<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<T> Retired<T> {
    pub fn put(&mut self, what: T) {
        self.0.push((None, what));
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// `named`: a list or somebody else may still use it. `mark`: a value the fence reaches behind everything the queue has
    /// been given until now; None: the queue does not take it, and is asked again the next time. `done`: what it has reached.
    pub fn look(&mut self, named: impl Fn(&T) -> bool, mut mark: impl FnMut() -> Option<u64>, done: u64) {
        let mut now = None;
        self.0.retain_mut(|(at, what)| match *at {
            // (a lost device says u64::MAX, and runs nothing)
            Some(at) => done < at,
            None => {
                if !named(what) {
                    now = now.or_else(&mut mark);
                    *at = now;
                }
                true
            }
        });
    }
}
/// A draw of a submission, whichever span it is of (vg_group_args.hlsl): the member, where its command goes, its group's count,
/// and `DRAW_*`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Draw {
    member: Member,
    command: u32,
    count: u32,
    how: u32,
    /// The part of the world it is in, or 0.
    cell: u32,
}
/// Above the number of the view it is looked at by: an instance of a walk is asked for whether that view holds it; the last
/// triangle is lost (a fault).
const DRAW_LOOK: u32 = 1 << 8;
const DRAW_LESS: u32 = 1 << 9;
/// And whole draws are asked about, for what the frame has drawn is known.
const DRAW_HIDES: u32 = 1 << 10;
/// Constant buffers begin at so many bytes.
const PLACE: usize = 256;
const SEEN_BYTES: usize = core::mem::size_of::<Seen>().next_multiple_of(PLACE);
/// (vg_group_args.hlsl `View`)
const _: () = assert!(SEEN_BYTES == 768);
/// Views of frames a submission's commands look by.
const VIEWS: usize = 3;
/// What the commands of a submission are made from, in its upload: the shader's constants and behind them the dispatch's
/// arguments (`Head`), the views, the draws.
const HEAD_BYTES: usize = PLACE + VIEWS * SEEN_BYTES;
/// Words of vg_group_args.hlsl's `Submission`.
const CONSTANTS: usize = 13;
/// Where in it the dispatch's three words are.
const GROUPS_AT: usize = 64;
/// A root's constants have no end of their own: a device may read as far as constants go, for threads too that are over and
/// have any number for a row. The software one does, and is lost when nothing is there.
const CONSTANTS_REACH: usize = 1 << 16;
const _: () = assert!(CONSTANTS * 4 <= GROUPS_AT && HEAD_BYTES % 32 == 0);
/// Bytes of a walk's result.
const RESULT_BYTES: usize = 32;
/// `Trees::copies`: a dispatch's arguments for every book, then the indices of its room that are used.
const COPIES_BYTES: usize = once::BOOKS * 16;
const fn used_at(book: usize) -> usize {
    once::BOOKS * 12 + book * 4
}

/// What the walks through the chunks' trees need.
pub struct Trees {
    cut: (ID3D12RootSignature, ID3D12PipelineState),
    copy: (ID3D12RootSignature, ID3D12PipelineState),
    dispatch: ID3D12CommandSignature,
    visible: ID3D12Resource,
    pub output: ID3D12Resource,
    copies: ID3D12Resource,
    depths: (ID3D12RootSignature, ID3D12PipelineState),
    /// Both eyes' levels of depth and the room there is for them, in bytes; the frame and copy serial they are of. (Always
    /// there: the walks' root names it.)
    pub pyramid: (ID3D12Resource, u32),
    pub built: u64,
    pub built_serial: u64,
    /// Those that were too small.
    outgrown: Retired<ID3D12Resource>,
    /// The trees (lod/service.rs), and their pages.
    pub pool: ID3D12Resource,
    pub paging: pages::Paging,
    /// By book: the serial of the one whose walks `walked` tells of, a bit each: they were given to the queue, their results
    /// are there for every pass that comes after. And whether the use of its room begins anew with the next one.
    books: [(u64, bool); once::BOOKS],
    walked: Vec<u64>,
    /// The last frame whose first list has seen to the pages.
    stepped: u32,
}
/// Walks a submission is the first to need: of a book, in an order of their own.
struct Walks {
    book: usize,
    serial: u64,
    jobs: Vec<Job>,
}

pub type Execute = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

/// A list of ours with what it needs: used again when the GPU is through with it.
struct Prelude {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// The commands alone, recorded once and for all: of what stands at the beginning of the upload. For a submission that
    /// brings nothing else (recording that anew takes 66 us, and the engine's lists wait for it).
    again: (ID3D12CommandAllocator, ID3D12GraphicsCommandList),
    /// That one was given, and `list` is as it was.
    kept: bool,
    upload: ID3D12Resource,
    data: *mut u8,
    size: usize,
    totals: ID3D12Resource,
    totals_data: *const u32,
    /// What the walks have written down of the pages, and of how many: none where the list has no walks.
    touched: ID3D12Resource,
    touched_data: *const u32,
    touched_pages: u32,
    fence: u64,
    /// Draws of the engine's lists behind it.
    draws: u64,
    /// The depth its walks read.
    depth: Option<ID3D12Resource>,
    /// Spans whose instance/tree/slot ranges this prelude's commands reference, kept alive until the fence completes.
    items: Vec<Arc<Item>>,
    /// When its parts were over on the GPU, while that is asked (`super::timing`).
    clock: Option<Clock>,
    /// The list is open, and nothing is in it (`Tidy`).
    fresh: bool,
}
impl Prelude {
    unsafe fn renew(&mut self, pipeline: &ID3D12PipelineState) -> windows::core::Result<()> {
        self.fresh = false;
        self.allocator.Reset()?;
        self.list.Reset(&self.allocator, pipeline)?;
        self.fresh = true;
        Ok(())
    }
}
/// The lists the GPU is through with are opened again by a thread of their own: the driver takes 20 us for one, and those who
/// give the engine's lists to the queue wait for each other.
struct Tidy {
    to: std::sync::mpsc::Sender<Prelude>,
    ready: Arc<Mutex<Vec<Prelude>>>,
    /// Given and not taken yet.
    count: usize,
}
impl Tidy {
    fn new(pipeline: &ID3D12PipelineState) -> Self {
        struct Of(ID3D12PipelineState);
        // SAFETY: a free-threaded object.
        unsafe impl Send for Of {}
        let (to, from) = std::sync::mpsc::channel::<Prelude>();
        let ready = Arc::new(Mutex::new(Vec::new()));
        let (out, pipeline) = (ready.clone(), Of(pipeline.clone()));
        // (it ends with the sender; without a thread `give` finds that nobody listens)
        let _ = std::thread::Builder::new().name("cvr-vg-lists".into()).spawn(move || {
            let pipeline = pipeline;
            for mut p in from {
                let _own = cvr_host::probe::Internal::new();
                // SAFETY: the GPU is through with it, and nobody else has it.
                if unsafe { p.renew(&pipeline.0) }.is_ok() {
                    out.lock().unwrap_or_else(|e| e.into_inner()).push(p);
                }
            }
        });
        Tidy { to, ready, count: 0 }
    }
    fn give(&mut self, mut p: Prelude) {
        self.count += 1;
        if core::mem::take(&mut p.kept) && p.fresh {
            return self.ready.lock().unwrap_or_else(|e| e.into_inner()).push(p); // (its own list is open still)
        }
        if let Err(back) = self.to.send(p) {
            self.ready.lock().unwrap_or_else(|e| e.into_inner()).push(back.0);
        }
    }
    fn take(&mut self, size: usize) -> Option<Prelude> {
        let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        let at = ready.iter().position(|p| p.size >= size)?;
        self.count = self.count.saturating_sub(1);
        Some(ready.swap_remove(at))
    }
}
/// Stamps of the GPU's between the parts of a list of ours.
struct Clock {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    data: *const u64,
}
/// What a submission's list takes the graphics card, in ticks since the start: what is new in the scene, the pages' copies,
/// the depth's levels, the walks, the copies of what they leave, the large meshes' walks (giant.rs), the commands; then the
/// lists that were timed and the ticks of a second.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupClock: [AtomicU64; PARTS + 2] = [const { AtomicU64::new(0) }; PARTS + 2];
const PARTS: usize = 6;
/// And the processor, in its own ticks, while `super::timing`: from the lists being known to the walks they need, the pages, a
/// list to record in, its reset, what is new in the scene, (nothing), the pages' copies, the walks, the table of draws, their
/// commands and the rest, its closing.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupMaking: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
struct Watch(core::cell::Cell<u64>);
impl Watch {
    fn new() -> Self {
        Watch(core::cell::Cell::new(if super::timing() { super::super::lod::cycles() } else { 0 }))
    }
    fn part(&self, which: usize) {
        if self.0.get() != 0 {
            let now = super::super::lod::cycles();
            CyberpunkVR_VirtualGeometryGroupMaking[which].fetch_add(now.wrapping_sub(self.0.replace(now)), Relaxed);
        }
    }
}
impl Clock {
    unsafe fn new(device: &ID3D12Device) -> Option<Self> {
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: PARTS as u32 + 1, NodeMask: 0 };
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&desc, &mut heap).ok()?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, (PARTS + 1) * 8, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG group clock"))?;
        let mut data: *mut c_void = core::ptr::null_mut();
        back.Map(0, None, Some(&mut data)).ok()?;
        Some(Clock { heap: heap?, back, data: data.cast() })
    }
    unsafe fn heard(&self) {
        let t: [u64; PARTS + 1] = core::array::from_fn(|i| core::ptr::read_volatile(self.data.add(i)));
        for i in 0..PARTS {
            CyberpunkVR_VirtualGeometryGroupClock[i].fetch_add(t[i + 1].saturating_sub(t[i]), Relaxed);
        }
        CyberpunkVR_VirtualGeometryGroupClock[PARTS].fetch_add(1, Relaxed);
    }
}
impl Prelude {
    unsafe fn stamp(&self, part: usize) {
        if let Some(c) = &self.clock {
            self.list.EndQuery(&c.heap, D3D12_QUERY_TYPE_TIMESTAMP, part as u32);
        }
    }
}
// SAFETY: free-threaded objects; the mapped memory is written by whoever has the prelude.
unsafe impl Send for Prelude {}

/// The same commands made here, for a submission whose own list cannot be made: a picture of all the ranges spans are given
/// (commands, counts, a chunk's constants by its slot), and lists recorded long ago that copy it whole. Room in it
/// is a span's from the moment it takes its packets from the engine (mod.rs `Item::new`: its ranges, its slots, one of the
/// lists), so that nothing is left that may fail when it is needed. What a span's trees would leave out is drawn: the chunks
/// whole.
struct Reserve {
    data: *mut u8,
    _upload: ID3D12Resource,
    /// The draws read a chunk's constants long after the processor may write them anew: they are copied, too.
    constants: ID3D12Resource,
    _allocator: ID3D12CommandAllocator,
    /// And the submission each was last given to a queue behind.
    lists: Vec<(ID3D12GraphicsCommandList, u64)>,
    /// Spans that were written into it, until the GPU has copied them: their ranges and slots are nobody else's before.
    held: std::collections::VecDeque<(u64, Vec<Arc<Item>>)>,
    /// Generation of each slot last written into `RESERVE_CONSTANTS` (avoids rewriting live identical constants while GPU copies).
    slot_gen: Vec<u32>,
}
// SAFETY: as `Prelude`.
unsafe impl Send for Reserve {}
/// Spans there may be at a time, from their recording until their list is reset and what is held of them is over.
pub const RESERVES: usize = 512;
/// Where in its upload things are.
const RESERVE_COUNTS: usize = (COMMANDS * COMMAND_BYTES) as usize;
const RESERVE_CONSTANTS: usize = (RESERVE_COUNTS + COUNTS as usize * 4).next_multiple_of(PLACE);
const RESERVE_BYTES: usize = RESERVE_CONSTANTS + scene::SLOTS * scene::CONSTANT_BYTES;
enum Open {
    Prelude(Prelude),
    /// Of the reserve, with its spans.
    Reserve(usize, Vec<Arc<Item>>),
}
/// What became of a submission's commands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Made {
    ByTheGpu,
    /// By the processor: the picture is the same.
    Here,
}

pub struct Gpu {
    pub device: ID3D12Device,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    pub chunks: ID3D12Resource,
    pub constants: ID3D12Resource,
    /// Written by the threads that record, each its span's (mod.rs `Item::place`), and read by the vertex shader from there:
    /// copied by the submission's list they were 25 us of its time, out of the other processors' caches.
    pub instances: ID3D12Resource,
    pub instance_data: *mut [u8; 48],
    pub commands: ID3D12Resource,
    pub counts: ID3D12Resource,
    /// What every walk has left (`RESULT_BYTES` each).
    pub results: ID3D12Resource,
    totals: ID3D12Resource,
    fence: ID3D12Fence,
    next: u64,
    /// In the order they were given to the queue.
    flying: std::collections::VecDeque<Prelude>,
    spare: Tidy,
    /// For a list that cannot be made: there before any group is.
    reserve: Reserve,
    pub queue: Option<ID3D12CommandQueue>,
    /// A list that is on its way to the queue (`prepare`): nothing of it is over before `given` has said that it is there.
    open: Option<Open>,
    /// The queue was given lists whose end it was not asked to tell of.
    untold: bool,
    /// The queue's own ExecuteCommandLists, once something was given to it.
    pub given_by: Option<Execute>,
    pub audit: Option<super::audit::Audit>,
    pub trees: Option<Trees>,
    /// Walks of the submission through a file of their own, their books, and those books' serials.
    giants: Vec<(Job, usize, u64)>,
    pub late: ID3D12CommandSignature,
    dispatch: ID3D12CommandSignature,
    /// The engine's persistent instances, once a frame asked about whole draws.
    pub table: Option<super::table::Table>,
    /// What finds the draws nobody sees (the same root), and a bit a command for them.
    looks: ID3D12PipelineState,
    /// And the parts of the world nobody sees, whose bits are behind the commands'.
    cells: ID3D12PipelineState,
    gone: ID3D12Resource,
}
// SAFETY: free-threaded objects, used under the lock around the whole.
unsafe impl Send for Gpu {}

pub unsafe fn buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: usize, flags: D3D12_RESOURCE_FLAGS, name: windows::core::PCWSTR) -> Option<ID3D12Resource> {
    buffer_for(memory::Kind::of_heap(heap), device, heap, bytes, flags, name)
}
/// The same, counted as `kind` (memory.rs).
pub unsafe fn buffer_for(kind: memory::Kind, device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: usize, flags: D3D12_RESOURCE_FLAGS, name: windows::core::PCWSTR) -> Option<ID3D12Resource> {
    if !memory::take(kind, bytes as u64) {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let state = match heap {
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        _ => D3D12_RESOURCE_STATE_COMMON,
    };
    let mut resource: Option<ID3D12Resource> = None;
    let made = device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource);
    let Some(resource) = resource.filter(|_| made.is_ok()) else {
        memory::gone(kind, bytes as u64);
        return None;
    };
    memory::until_gone(&resource, kind, bytes as u64);
    let _ = resource.SetName(name);
    #[cfg(test)]
    tests::faults::made(&resource, heap, bytes, name);
    Some(resource)
}
/// A compute pipeline of `constants` words (b0), `views` constant buffers (b1..), raw buffers t0.. and u0..: its root's
/// parameters in that order.
pub unsafe fn compute(device: &ID3D12Device, shader: &[u8], constants: u32, views: u32, read: u32, written: u32) -> Option<(ID3D12RootSignature, ID3D12PipelineState)> {
    let view = |kind, register| D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let mut params = vec![D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: constants } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }];
    params.extend((0..views).map(|i| view(D3D12_ROOT_PARAMETER_TYPE_CBV, i + 1)));
    params.extend((0..read).map(|i| view(D3D12_ROOT_PARAMETER_TYPE_SRV, i)));
    params.extend((0..written).map(|i| view(D3D12_ROOT_PARAMETER_TYPE_UAV, i)));
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
    let mut blob = None;
    D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).ok()?;
    let blob = blob?;
    let root: ID3D12RootSignature = device.CreateRootSignature(0, core::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())).ok()?;
    let pipeline = pipeline_of(device, &root, shader)?;
    Some((root, pipeline))
}
unsafe fn pipeline_of(device: &ID3D12Device, root: &ID3D12RootSignature, shader: &[u8]) -> Option<ID3D12PipelineState> {
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: core::mem::transmute_copy(root),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: shader.as_ptr().cast(), BytecodeLength: shader.len() },
        ..Default::default()
    };
    device.CreateComputePipelineState(&desc).ok()
}
/// A frame's view with what it has drawn already.
fn look_at(seen: &mut Seen, d: &Depth, levels: &[[u32; 4]], bytes: u32) {
    seen.depths = [bytes, levels.len() as u32];
    seen.levels[..levels.len()].copy_from_slice(levels);
    (seen.levels[0][3], seen.levels[1][3]) = (d.eyes[0][2], d.eyes[0][3]);
}
/// Levels a group of vg_group_depths.hlsl makes, of a square of 32 of the first.
const LEVELS_AT_ONCE: usize = 6;
fn written(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        // SAFETY: as in `transition`.
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: unsafe { core::mem::transmute_copy(resource) } }) },
    }
}
pub fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed for the call: the wrapper is never dropped, so the reference is not given back either.
                pResource: unsafe { core::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn vertices(slot: u32) -> D3D12_INDIRECT_ARGUMENT_DESC {
    D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE_VERTEX_BUFFER_VIEW,
        Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 { VertexBuffer: D3D12_INDIRECT_ARGUMENT_DESC_0_0 { Slot: slot } },
    }
}
/// What a command changes under `root`, whose parameter `constants` is the chunk's.
pub unsafe fn signature(device: &ID3D12Device, root: &ID3D12RootSignature, constants: u32) -> Option<ID3D12CommandSignature> {
    let arguments = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 { ConstantBufferView: D3D12_INDIRECT_ARGUMENT_DESC_0_2 { RootParameterIndex: constants } },
        },
        vertices(0),
        vertices(1),
        vertices(2),
        vertices(3),
        D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_INDEX_BUFFER_VIEW, ..Default::default() },
        D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, ..Default::default() },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: COMMAND_BYTES, NumArgumentDescs: arguments.len() as u32, pArgumentDescs: arguments.as_ptr(), NodeMask: 0 };
    let mut commands: Option<ID3D12CommandSignature> = None;
    device.CreateCommandSignature(&desc, root, &mut commands).ok()?;
    commands
}
/// What a command is to a draw of the engine's, whose state is all bound: other vertices and another index list, and its own
/// instance. It changes nothing of the root, and goes with any.
unsafe fn late_signature(device: &ID3D12Device) -> Option<ID3D12CommandSignature> {
    let arguments = [
        vertices(0),
        vertices(1),
        vertices(2),
        vertices(3),
        D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_INDEX_BUFFER_VIEW, ..Default::default() },
        D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, ..Default::default() },
    ];
    let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: COMMAND_BYTES, NumArgumentDescs: arguments.len() as u32, pArgumentDescs: arguments.as_ptr(), NodeMask: 0 };
    let mut commands: Option<ID3D12CommandSignature> = None;
    device.CreateCommandSignature(&desc, None, &mut commands).ok()?;
    commands
}

/// The arguments are a dispatch's.
unsafe fn dispatch_signature(device: &ID3D12Device) -> Option<ID3D12CommandSignature> {
    let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, ..Default::default() };
    let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: 12, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
    let mut dispatch: Option<ID3D12CommandSignature> = None;
    device.CreateCommandSignature(&desc, None, &mut dispatch).ok()?;
    dispatch
}

impl Reserve {
    unsafe fn create(device: &ID3D12Device, commands: &ID3D12Resource, counts: &ID3D12Resource) -> Option<Self> {
        use windows::core::w;
        use D3D12_RESOURCE_STATE_COMMON as COMMON;
        use D3D12_RESOURCE_STATE_COPY_DEST as WRITTEN;
        let upload = buffer(device, D3D12_HEAP_TYPE_UPLOAD, RESERVE_BYTES, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG group reserve"))?;
        let mut data: *mut c_void = core::ptr::null_mut();
        upload.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
        let constants = buffer(device, D3D12_HEAP_TYPE_DEFAULT, scene::SLOTS * scene::CONSTANT_BYTES, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG group reserve constants"))?;
        let (arguments, read) = (D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
        let all = [
            (commands, 0, RESERVE_COUNTS, arguments),
            (counts, RESERVE_COUNTS, COUNTS as usize * 4, arguments),
            (&constants, RESERVE_CONSTANTS, scene::SLOTS * scene::CONSTANT_BYTES, read),
        ];
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let mut lists = Vec::with_capacity(RESERVES);
        for _ in 0..RESERVES {
            // (one allocator for all: one list is open at a time)
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
            list.ResourceBarrier(&all.map(|(to, ..)| transition(to, COMMON, WRITTEN)));
            for (to, from, bytes, _) in all {
                list.CopyBufferRegion(to, 0, &upload, from as u64, bytes as u64);
            }
            list.ResourceBarrier(&all.map(|(to, _, _, then)| transition(to, WRITTEN, then)));
            list.Close().ok()?;
            lists.push((list, 0));
        }
        Some(Reserve { data: data.cast(), _upload: upload, constants, _allocator: allocator, lists, held: Default::default(), slot_gen: vec![u32::MAX; scene::SLOTS] })
    }
    /// The queue is through with everything up to here.
    fn over(&mut self, done: u64) {
        while self.held.front().is_some_and(|h| h.0 <= done) {
            self.held.pop_front();
        }
    }
    unsafe fn write(&mut self, items: &[Arc<Item>]) {
        let at = self.constants.GetGPUVirtualAddress();
        // (written alone and never read: it is no memory to be read from)
        let put = |to: usize, bytes: &[u8]| core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(to), bytes.len());
        scene::contents(|contents| {
            for item in items {
                for (k, m) in item.members.iter().enumerate() {
                    let slot = m.slot() as usize;
                    let (generation, p) = &contents[slot];
                    let constants = slot * scene::CONSTANT_BYTES;
                    if self.slot_gen[slot] != *generation {
                        self.slot_gen[slot] = *generation;
                        put(RESERVE_CONSTANTS + constants, &scene::constant_bytes(p));
                    }
                    let command = made_here(p, m, *generation, at + constants as u64);
                    put((item.commands.0 as usize + k) * COMMAND_BYTES as usize, core::slice::from_raw_parts(command.as_ptr().cast(), COMMAND_BYTES as usize));
                    if m.generation & super::plan::LAST != 0 {
                        put(RESERVE_COUNTS + (item.counts.0 + (m.place & 0xFFFF)) as usize * 4, &((m.place >> 16) + 1).to_le_bytes());
                    }
                }
            }
        });
    }
}
/// The instances' buffer of a device, and where it is mapped: one for as long as the device is the game's, whatever becomes of
/// the rest, for a thread may be writing into it.
unsafe fn shared_instances(device: &ID3D12Device) -> Option<(ID3D12Resource, *mut [u8; 48])> {
    struct Kept(usize, ID3D12Resource, *mut [u8; 48]);
    // SAFETY: a free-threaded object and its memory.
    unsafe impl Send for Kept {}
    static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = kept.iter().find(|k| k.0 == device.as_raw() as usize) {
        return Some((k.1.clone(), k.2));
    }
    let new = buffer(device, D3D12_HEAP_TYPE_UPLOAD, INSTANCES as usize * 48, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG group instances"))?;
    let mut data: *mut c_void = core::ptr::null_mut();
    new.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
    kept.push(Kept(device.as_raw() as usize, new.clone(), data.cast()));
    Some((new, data.cast()))
}
impl Gpu {
    pub unsafe fn create(device: ID3D12Device) -> Option<Self> {
        let (root, pipeline) = compute(&device, SHADER, 1, 2, 8, 4)?;
        let (looks, cells) = (pipeline_of(&device, &root, LOOKS)?, pipeline_of(&device, &root, CELLS)?);
        let dispatch = dispatch_signature(&device)?;
        use windows::core::w;
        let (default, open) = (D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let counts = buffer(&device, default, COUNTS as usize * 4, open, w!("CVR VG group counts"))?;
        let commands = buffer(&device, default, (COMMANDS * COMMAND_BYTES) as usize, open, w!("CVR VG group commands"))?;
        let (instances, instance_data) = shared_instances(&device)?;
        let reserve = Reserve::create(&device, &commands, &counts)?;
        Some(Gpu {
            root,
            chunks: buffer(&device, default, scene::SLOTS * scene::CHUNK_BYTES, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG chunks"))?,
            constants: buffer(&device, default, scene::SLOTS * scene::CONSTANT_BYTES, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG chunk constants"))?,
            instances,
            instance_data,
            commands,
            counts,
            results: buffer(&device, default, once::CUTS * RESULT_BYTES, open, w!("CVR VG walks' results"))?,
            totals: buffer(&device, default, TOTAL_BYTES as usize, open, w!("CVR VG group totals"))?,
            fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?,
            next: 1,
            flying: Default::default(),
            spare: Tidy::new(&pipeline),
            reserve,
            queue: None,
            open: None,
            untold: false,
            given_by: None,
            audit: None,
            late: late_signature(&device)?,
            dispatch,
            pipeline,
            looks,
            cells,
            gone: buffer(&device, default, (COMMANDS as usize + super::cells::CELLS) / 8, open, w!("CVR VG draws nobody sees"))?,
            device,
            trees: None,
            table: None,
            giants: Vec::new(),
        })
    }
    /// The spans' commands by the processor: the list that copies them. (Commands and counts of other lists are
    /// written over: what was given to the queue before has drawn by then, and what comes after brings its own.)
    unsafe fn from_reserve(&mut self, items: &[Arc<Item>]) -> *mut c_void {
        self.reserve.over(self.fence.GetCompletedValue());
        self.reserve.write(items);
        // (a list for every span there is: one of them is not on its way. The first given is, if the engine gave a list of its
        // own twice.)
        let Some(which) = (0..self.reserve.lists.len()).min_by_key(|i| self.reserve.lists[*i].1) else { return core::ptr::null_mut() };
        self.open = Some(Open::Reserve(which, items.to_vec()));
        self.reserve.lists[which].0.as_raw()
    }
    /// Once a present: the table of the engine's persistent instances is there, and has what changed.
    pub unsafe fn follow(&mut self) {
        let Some(mut t) = self.table.take().or_else(|| super::table::Table::create(&self.device)) else { return };
        let done = self.fence.GetCompletedValue();
        t.follow(|| self.mark(), done);
        self.table = Some(t);
    }
    /// What `prepare` made was given to the queue, before anything that reads it.
    pub fn given(&mut self) {
        let fence = self.next;
        match self.open.take() {
            None => return,
            Some(Open::Prelude(mut p)) => {
                p.fence = fence;
                self.flying.push_back(p);
            }
            Some(Open::Reserve(which, items)) => {
                self.reserve.lists[which].1 = fence;
                self.reserve.held.push_back((fence, items));
            }
        }
        self.untold = true;
    }
    /// A list was prepared, and its thread is about to give it to the queue.
    pub fn preparing(&self) -> bool {
        self.open.is_some()
    }
    /// Once a frame: the queue is asked to say when it is through with what it was given until now. (Untold it is asked again:
    /// everything is over in the order it was given.)
    pub unsafe fn tell(&mut self) {
        if self.untold && self.mark().is_none() {
            super::note_failure(1);
        }
    }
    /// Whether walks through the trees of this pool may be made at once: none were made through another's.
    pub fn walks(&self, pool: &ID3D12Resource) -> bool {
        self.trees.as_ref().is_none_or(|t| t.pool == *pool)
    }
    /// Walks can be made through the trees of this pool: where their output is; None: something of theirs was refused.
    pub unsafe fn trees(&mut self, pool: &ID3D12Resource) -> Option<u64> {
        use windows::core::w;
        if self.trees.as_ref().is_none_or(|t| t.pool != *pool) {
            let device = &self.device;
            let open = |bytes: usize, name| buffer_for(memory::Kind::Output, device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, name);
            self.trees = Some(Trees {
                cut: compute(device, CUT, 7, 1, 4, 5)?,
                depths: compute(device, DEPTHS, 8, 0, 1, 1)?,
                pyramid: (open(256, w!("CVR VG depths"))?, 256),
                built: 0,
                built_serial: 0,
                outgrown: Retired::default(),
                copy: compute(device, COPY, 1, 0, 1, 2)?,
                dispatch: self.dispatch.clone(),
                visible: open(CLUSTERS as usize * 16, w!("CVR VG clusters left"))?,
                output: open(once::INDICES as usize * 4, w!("CVR VG cluster indices"))?,
                copies: open(COPIES_BYTES, w!("CVR VG cluster copies"))?,
                pool: pool.clone(),
                paging: pages::Paging::create(device)?,
                books: [(0, false); once::BOOKS],
                walked: vec![0; once::CUTS.div_ceil(64)],
                stepped: 0,
            });
        }
        self.trees.as_ref().map(|t| t.output.GetGPUVirtualAddress())
    }
    unsafe fn prelude(&self, size: usize) -> Option<Prelude> {
        use windows::core::w;
        let size = size.next_power_of_two().max(1 << 16);
        let upload = buffer(&self.device, D3D12_HEAP_TYPE_UPLOAD, size + CONSTANTS_REACH, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG group upload"))?;
        let mut data: *mut c_void = core::ptr::null_mut();
        upload.Map(0, Some(&D3D12_RANGE::default()), Some(&mut data)).ok()?;
        let totals = buffer(&self.device, D3D12_HEAP_TYPE_READBACK, TOTAL_BYTES as usize, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG group totals back"))?;
        let mut back: *mut c_void = core::ptr::null_mut();
        totals.Map(0, None, Some(&mut back)).ok()?;
        let touched = buffer(&self.device, D3D12_HEAP_TYPE_READBACK, pages::PAGES * 8, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG pages drawn from back"))?;
        let mut words: *mut c_void = core::ptr::null_mut();
        touched.Map(0, None, Some(&mut words)).ok()?;
        let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        list.Close().ok()?;
        let own: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let again: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &own, &self.pipeline).ok()?;
        #[cfg(feature = "rust-build")]
        for l in [&list, &again] {
            crate::list_vtable::plain(l.as_raw());
        }
        self.opened(&again);
        self.commands(&again, &upload, 0, HEAD_BYTES, None, &self.results, false);
        self.closed(&again, &totals);
        again.Close().ok()?;
        Some(Prelude {
            allocator,
            list,
            again: (own, again),
            kept: false,
            upload,
            data: data.cast(),
            size,
            totals,
            totals_data: back.cast(),
            touched,
            touched_data: words.cast(),
            touched_pages: 0,
            fence: 0,
            draws: 0,
            depth: None,
            items: Vec::new(),
            clock: None,
            fresh: false,
        })
    }
    /// The submissions the GPU is through with: their draws, and what its own counters said behind the last of them.
    pub unsafe fn harvest(&mut self) -> (u64, Option<[u32; TOTALS]>) {
        let done = self.fence.GetCompletedValue();
        self.reserve.over(done);
        let (mut draws, mut totals) = (0, None);
        // (a lost device says u64::MAX: nothing was completed)
        while done != u64::MAX && self.flying.front().is_some_and(|p| p.fence <= done) {
            let Some(mut p) = self.flying.pop_front() else { break };
            p.depth = None;
            p.items.clear();
            if let Some(c) = &p.clock {
                c.heard();
            }
            draws += p.draws;
            totals = Some(core::array::from_fn(|i| core::ptr::read_volatile(p.totals_data.add(i))));
            if let Some(t) = self.trees.as_mut().filter(|_| p.touched_pages != 0) {
                t.paging.residency.heard(core::slice::from_raw_parts(p.touched_data, p.touched_pages as usize * 2), p.fence);
            }
            self.spare.give(p);
        }
        if self.trees.as_ref().is_some_and(|t| !t.outgrown.is_empty()) {
            let mut outgrown = core::mem::take(&mut self.trees.as_mut().unwrap().outgrown);
            // (only lists of ours name them, all of which were given to the queue)
            outgrown.look(|_| false, || self.mark(), done);
            self.trees.as_mut().unwrap().outgrown = outgrown;
        }
        (draws, totals)
    }
    /// A value the fence reaches when everything is over that the queue was given until now, the engine's lists too.
    pub unsafe fn mark(&mut self) -> Option<u64> {
        if self.preparing() {
            return None;
        }
        let queue = self.queue.as_ref()?;
        let at = self.next;
        if !queue.Signal(&self.fence, at).is_ok() {
            return None;
        }
        self.next += 1;
        self.untold = false;
        Some(at)
    }
    pub unsafe fn done(&self) -> u64 {
        self.fence.GetCompletedValue()
    }
    pub fn flying(&self) -> usize {
        self.flying.len()
    }
    /// The list that is to be given to the queue right before the engine's with these spans: whatever fails, all of their draws
    /// are made. `given` says that it was.
    pub unsafe fn prepare(&mut self, queue: *mut c_void, original: Execute, items: &[Arc<Item>], depth: Option<&Depth>, broken: bool) -> (*mut c_void, Made) {
        let _own = cvr_host::probe::Internal::new();
        let watch = Watch::new();
        let draws: usize = items.iter().map(|i| i.members.len()).sum();
        let mut new = scene::take_dirty();
        if !new.is_empty() && super::fault(super::FAULT_FORGET) {
            new.remove(0);
        }
        // (without the book they are in, the walks are nobody's: every chunk whole, by the reserve)
        self.giants.clear();
        let walks = self.first_needed(items);
        if let Some(t) = self.trees.as_mut().filter(|_| walks.is_none()) {
            t.books = [(0, false); once::BOOKS];
        }
        let broken = broken || walks.is_none();
        let walks = walks.unwrap_or_default();
        watch.part(0);
        // what the frame's first walks find of the pages
        let mut step = pages::Step::default();
        if let Some((t, w)) = self.trees.as_mut().zip(items.iter().filter(|i| !i.cuts.numbers.is_empty()).map(|i| i.cuts.books).max_by_key(|b| b.own)) {
            if !broken && w.own as u32 > t.stepped {
                t.stepped = w.own as u32;
                let most = t.paging.most();
                let (now, afresh) = t.paging.residency.step(t.stepped, w.held, self.next + 1, most);
                step = now;
                if afresh {
                    once::afresh();
                }
                if t.stepped % 64 == 0 {
                    t.paging.residency.reclaim();
                }
            }
        }
        watch.part(1);
        let need = new.len() * (scene::CONSTANT_BYTES + scene::CHUNK_BYTES)
            + draws * core::mem::size_of::<Draw>()
            + walks.iter().map(|w| w.jobs.len() * core::mem::size_of::<Job>()).sum::<usize>()
            // (a round of walks takes in up to 65535 clusters per book and CLUSTERS overall)
            + walks.len() * (2 + walks.iter().flat_map(|w| &w.jobs).map(|j| j.cluster_count as usize).sum::<usize>() / 32_767) * (SEEN_BYTES + PLACE)
            + HEAD_BYTES + PLACE
            + COPIES_BYTES
            + pages::upload_bytes(&step);
        let ready = self.spare.take(need).or_else(|| self.prelude(need));
        if let Some(q) = ID3D12CommandQueue::from_raw_borrowed(&queue) {
            if self.queue.as_ref().is_none_or(|old| old.as_raw() != queue) {
                self.queue = Some(q.clone());
            }
        }
        self.given_by = Some(original);
        watch.part(2);
        // (nothing but commands: they are recorded already)
        let asks = depth.filter(|d| self.table.is_some() && items.iter().any(|i| i.asks.frame == d.frame)).cloned();
        let only = asks.is_none() && new.is_empty() && walks.is_empty() && self.giants.is_empty() && step.is_empty() && !super::clocked() && !super::faulty();
        if let Some(mut p) = ready.filter(|_| !broken) {
            if only {
                self.head(&p, 0, items, super::giant::lists(), None);
                watch.part(8);
                (p.kept, p.draws, p.touched_pages, p.depth, p.clock) = (true, draws as u64, 0, None, None);
                p.items = items.to_vec();
                let list = p.again.1.as_raw();
                self.open = Some(Open::Prelude(p));
                return (list, Made::ByTheGpu);
            }
            self.room_for(depth);
            if super::clocked() != p.clock.is_some() {
                p.clock = if super::clocked() { Clock::new(&self.device) } else { None };
                if let Some(Ok(ticks)) = ID3D12CommandQueue::from_raw_borrowed(&queue).map(|q| q.GetTimestampFrequency()) {
                    CyberpunkVR_VirtualGeometryGroupClock[PARTS + 1].store(ticks, Relaxed);
                }
            }
            let recorded = self.record(&mut p, &new, items, &walks, depth, &step, &watch).is_ok();
            if let (Some(t), Some(d)) = (self.trees.as_mut(), depth.filter(|d| asks.is_some() || asks_walks(&walks, d).is_some())) {
                // the levels are there for the frame's next submission
                if recorded && levels(d.eyes[0][2], d.eyes[0][3]).1 * 2 <= t.pyramid.1 {
                    t.built = d.frame;
                    t.built_serial = d.serial;
                }
            }
            if recorded {
                if let Some(t) = self.trees.as_mut() {
                    walks.iter().for_each(|w| t.books[w.book].1 = false);
                }
                p.depth = depth.map(|d| d.pixels.clone());
                p.items = items.to_vec();
                if let Some(t) = self.trees.as_ref() {
                    t.paging.map(queue, &step);
                }
                p.draws = draws as u64;
                let list = p.list.as_raw();
                self.open = Some(Open::Prelude(p));
                return (list, Made::ByTheGpu);
            }
            // (its allocator may be in any state: not used again)
        }
        // the chunks that were not written are written by the next list, and its walks are made by it
        scene::still_dirty(new);
        if let Some(t) = self.trees.as_mut() {
            walks.iter().map(|w| w.book).chain(self.giants.iter().map(|g| g.1)).for_each(|book| t.books[book].0 = 0);
            t.paging.residency.undo(step, self.next + 1);
        }
        (self.from_reserve(items), Made::Here)
    }
    /// All of it at once, without lists of the engine's.
    pub unsafe fn submit(&mut self, queue: *mut c_void, original: Execute, items: &[Arc<Item>], depth: Option<&Depth>, broken: bool) -> Made {
        let (list, made) = self.prepare(queue, original, items, depth, broken);
        original(queue, 1, &list);
        self.given();
        self.tell();
        made
    }
    /// The walks these spans draw by that no submission has had yet; from now on they were had. None: one of a book that is not
    /// there any more.
    unsafe fn first_needed(&mut self, items: &[Arc<Item>]) -> Option<Vec<Walks>> {
        let mut walks: Vec<Walks> = Vec::new();
        let (done, mut files) = (self.done(), None);
        for item in items.iter().filter(|i| !i.cuts.numbers.is_empty()) {
            let t = self.trees.as_mut()?;
            for &cut in &item.cuts.numbers {
                let place = once::book_of(cut);
                let (book, serial) = once::at(place);
                if serial != item.cuts.books.of(place) {
                    return None;
                }
                if t.books[place].0 != serial {
                    t.books[place] = (serial, true);
                    let (first, n) = once::numbers(place);
                    t.walked[first / 64..(first + n) / 64].fill(0);
                }
                let (word, bit) = (cut as usize / 64, 1u64 << (cut % 64));
                if t.walked[word] & bit == 0 {
                    t.walked[word] |= bit;
                    let job = book.job_for(serial, cut)?;
                    if super::giant::takes(&job, self.giants.len()) && *files.get_or_insert_with(|| super::giant::ready(&self.device, done)) {
                        self.giants.push((job, place, serial));
                        continue;
                    }
                    match walks.iter_mut().find(|w| w.book == place) {
                        Some(w) => w.jobs.push(job),
                        None => walks.push(Walks { book: place, serial, jobs: vec![job] }),
                    }
                }
            }
        }
        Some(walks)
    }
    /// The levels of this depth have room.
    unsafe fn room_for(&mut self, depth: Option<&Depth>) {
        let (Some(t), Some(d)) = (self.trees.as_mut(), depth) else { return };
        let need = levels(d.eyes[0][2], d.eyes[0][3]).1 * 2;
        if need > t.pyramid.1 {
            if let Some(r) = buffer(&self.device, D3D12_HEAP_TYPE_DEFAULT, need as usize, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, windows::core::w!("CVR VG depths")) {
                t.outgrown.put(core::mem::replace(&mut t.pyramid, (r, need)).0);
            }
        }
    }
    unsafe fn record(&self, p: &mut Prelude, new: &[(u32, u32, super::super::lod::engine::Placed)], items: &[Arc<Item>], walks: &[Walks], depth: Option<&Depth>, step: &pages::Step, watch: &Watch) -> windows::core::Result<()> {
        use D3D12_RESOURCE_STATE_COMMON as COMMON;
        p.touched_pages = if walks.is_empty() { 0 } else { pages::high() };
        if !core::mem::take(&mut p.fresh) {
            p.renew(&self.pipeline)?;
            p.fresh = false;
        }
        let list = &p.list;
        p.stamp(0);
        watch.part(3);
        let mut at = 0usize;
        if !new.is_empty() {
            list.ResourceBarrier(&[transition(&self.chunks, COMMON, D3D12_RESOURCE_STATE_COPY_DEST), transition(&self.constants, COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            let constants = self.constants.GetGPUVirtualAddress();
            let mut copy = |to: &ID3D12Resource, slot: u32, bytes: &[u8]| {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), p.data.add(at), bytes.len());
                list.CopyBufferRegion(to, slot as u64 * bytes.len() as u64, &p.upload, at as u64, bytes.len() as u64);
                at += bytes.len();
            };
            for (slot, generation, placed) in new {
                copy(&self.constants, *slot, &scene::constant_bytes(placed));
                copy(&self.chunks, *slot, &scene::chunk_bytes(placed, *generation, constants + u64::from(*slot) * scene::CONSTANT_BYTES as u64));
            }
            list.ResourceBarrier(&[
                transition(&self.chunks, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.constants, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        }
        watch.part(4);
        watch.part(5);
        if let Some(t) = self.trees.as_ref() {
            t.paging.record(list, step, &p.upload, p.data, &mut at);
        }
        self.opened(list);
        p.stamp(1);
        watch.part(6);
        // what this frame has drawn already, for those that ask for it
        let hides = items.iter().any(|i| depth.is_some_and(|d| self.table.is_some() && i.asks.frame == d.frame));
        let of_depth = self.trees.as_ref().zip(depth.filter(|d| hides || asks_walks(walks, d).is_some())).map(|(t, d)| (t, d, levels(d.eyes[0][2], d.eyes[0][3]))).filter(|(t, _, l)| l.1 * 2 <= t.pyramid.1);
        if let Some((t, d, l)) = of_depth.as_ref().filter(|(t, d, _)| t.built != d.frame || t.built_serial != d.serial) {
            self.farthest(list, t, d, l);
        }
        // the walks first: the commands are made of what they leave
        if walks.is_empty() {
            (2..5).for_each(|i| p.stamp(i));
        } else {
            self.walk(p, &mut at, walks, depth)?;
        }
        let mut large = super::giant::lists();
        let mut books: Vec<(usize, u64)> = self.giants.iter().map(|g| (g.1, g.2)).collect();
        books.sort_unstable();
        books.dedup();
        for (k, &(place, serial)) in books.iter().enumerate() {
            let state = if walks.is_empty() && k == 0 { COMMON } else { D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE };
            let (book, current) = once::at(place);
            let seen = (current == serial).then(|| book.seen_for(serial)).flatten();
            let jobs: Vec<Job> = self.giants.iter().filter(|g| g.1 == place && g.2 == serial).map(|g| g.0).collect();
            let made = self.trees.as_ref().zip(seen.as_ref()).and_then(|(t, seen)| super::giant::record(&self.device, list, &t.dispatch, (&self.results, state), &jobs, seen, (place, serial), self.next, self.done(), k == 0));
            let Some(made) = made else {
                // (this list has a walk nobody makes: the commands come from the processor, and the next one has no such walk)
                super::giant::give_up();
                let _ = list.Close();
                return Err(windows::Win32::Foundation::E_FAIL.into());
            };
            large = made;
        }
        p.stamp(5);
        watch.part(7);
        at = at.next_multiple_of(PLACE);
        let draws = self.head(p, at, items, large, of_depth.as_ref().filter(|_| hides).map(|(_, d, l)| (*d, l)));
        watch.part(8);
        list.SetPipelineState(&self.pipeline);
        self.commands(list, &p.upload, at, at + HEAD_BYTES, Some(draws), self.trees.as_ref().map_or(&self.results, |t| &t.pyramid.0), hides && of_depth.is_some());
        self.closed(list, &p.totals);
        p.stamp(PARTS);
        if let Some(c) = &p.clock {
            list.ResolveQueryData(&c.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, PARTS as u32 + 1, &c.back, 0);
        }
        if super::fault(super::FAULT_CLOSE) || super::fault(super::FAULT_CLOSE_ALL) {
            if !books.is_empty() {
                super::giant::give_up();
            }
            let _ = list.Close();
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
        watch.part(9);
        let closed = list.Close();
        if closed.is_err() && !books.is_empty() {
            super::giant::give_up();
        }
        watch.part(10);
        closed
    }
    /// What the shader makes these spans' commands from, into the upload from `begin` on (`HEAD_BYTES`, and the draws behind
    /// it); how many draws they are.
    unsafe fn head(&self, p: &Prelude, begin: usize, items: &[Arc<Item>], large: super::giant::Lists, known: Option<(&Depth, &(Vec<[u32; 4]>, u32))>) -> u32 {
        // what the frame sees, for the instances of walks made in another one
        // (a submission's spans are of one or two frames: there is room for those and for the one that looks at nothing; what
        // has no place among them is looked at by none, which draws it)
        let mut seen: Vec<(u64, u32)> = Vec::new();
        for serial in core::iter::once(0).chain(items.iter().map(|i| i.view())) {
            if seen.len() == VIEWS || seen.iter().any(|s| s.0 == serial) {
                continue;
            }
            let mut view = once::book(serial, true).and_then(|b| b.seen_for(serial)).unwrap_or_default();
            view.depths = [0; 2];
            let hides = known.filter(|(d, _)| serial != 0 && d.frame == serial && view.how & super::HIDDEN != 0);
            if let Some((d, (levels, bytes))) = hides {
                look_at(&mut view, d, levels, *bytes);
            }
            core::ptr::copy_nonoverlapping((&raw const view).cast::<u8>(), p.data.add(begin + PLACE + seen.len() * SEEN_BYTES), core::mem::size_of::<Seen>());
            seen.push((serial, if view.how & 1 != 0 { DRAW_LOOK } else { 0 } | if hides.is_some() { DRAW_HIDES } else { 0 }));
        }
        // (one after another into memory that is written alone)
        let (mut at, mut draws) = (begin + HEAD_BYTES, 0u32);
        let hiding = seen.iter().position(|s| s.1 & DRAW_HIDES != 0);
        let parts = super::cells::now().filter(|_| hiding.is_some());
        for item in items {
            let own = item.view();
            let k = seen.iter().position(|s| s.0 == own).unwrap_or(0);
            let parts = parts.is_some_and(|p| p.0 == item.asks.epoch && Some(k) == hiding).then_some(&item.asks.cells);
            let less = super::fault(super::FAULT_TRIANGLE).then(|| drawn_of(&item.members, super::CyberpunkVR_VirtualGeometryGroupFaultAt.load(Relaxed)));
            for (i, m) in (0u32..).zip(&item.members) {
                let how = k as u32 | seen[k].1 | if less == Some(i) { DRAW_LESS } else { 0 };
                let draw = Draw { member: *m, command: item.commands.0 + i, count: item.counts.0 + (m.place & 0xFFFF), how, cell: parts.and_then(|p| p.get(i as usize)).copied().unwrap_or(0).into() };
                p.data.add(at).cast::<Draw>().write(draw);
                at += core::mem::size_of::<Draw>();
            }
            draws += item.members.len() as u32;
        }
        let output = self.trees.as_ref().map_or(0, |t| t.output.GetGPUVirtualAddress());
        let stored = self.trees.as_ref().map_or(0, |t| t.paging.pages.GetGPUVirtualAddress());
        let constants: [u32; CONSTANTS] = [draws, output as u32, (output >> 32) as u32, stored as u32, (stored >> 32) as u32, (pages::PAGES * pages::PAGE) as u32, large.indices as u32, (large.indices >> 32) as u32, large.vertices as u32, (large.vertices >> 32) as u32, large.bytes, parts.map_or(0, |p| p.1), hiding.unwrap_or(0) as u32];
        p.data.add(begin).cast::<[u32; CONSTANTS]>().write(constants);
        p.data.add(begin + GROUPS_AT).cast::<[u32; 3]>().write([draws.div_ceil(64), 1, 1]);
        draws
    }
    /// What the commands go to is written from here on.
    unsafe fn opened(&self, list: &ID3D12GraphicsCommandList) {
        let (common, open) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        list.ResourceBarrier(&[&self.commands, &self.counts, &self.totals].map(|b| transition(b, common, open)));
    }
    /// The commands of what `head` wrote at `begin`, its draws at `table`; `draws`: how many, or none for as many as it says.
    unsafe fn commands(&self, list: &ID3D12GraphicsCommandList, upload: &ID3D12Resource, begin: usize, table: usize, draws: Option<u32>, depths: &ID3D12Resource, hides: bool) {
        let at = upload.GetGPUVirtualAddress();
        list.SetComputeRootSignature(&self.root);
        list.SetComputeRootConstantBufferView(1, at + (begin + PLACE) as u64);
        list.SetComputeRootConstantBufferView(2, at + begin as u64);
        list.SetComputeRootShaderResourceView(3, self.chunks.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(4, at + table as u64);
        list.SetComputeRootShaderResourceView(5, self.results.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(6, self.constants.GetGPUVirtualAddress());
        // (a list that asks about no draw reads none of these; never bake a retirable table buffer into reusable lists)
        list.SetComputeRootShaderResourceView(7, self.table.as_ref().filter(|_| hides).map_or(&self.instances, |t| &t.rows).GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(8, self.instances.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(9, depths.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(10, self.table.as_ref().filter(|_| hides).map_or(&self.instances, |t| &t.cells.boxes).GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(11, self.commands.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(12, self.counts.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(13, self.totals.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(14, self.gone.GetGPUVirtualAddress());
        if let Some(n) = draws.filter(|_| hides) {
            list.ResourceBarrier(&[transition(&self.gone, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            // (as many as the list's constants say, or more: the shader looks)
            if let Some((_, parts)) = super::cells::now().filter(|p| p.1 > 1) {
                list.SetPipelineState(&self.cells);
                list.Dispatch(parts.div_ceil(64), 1, 1);
                list.ResourceBarrier(&[written(&self.gone)]);
            }
            list.SetPipelineState(&self.looks);
            list.Dispatch(n.div_ceil(64), 1, 1);
            list.ResourceBarrier(&[written(&self.gone)]);
            list.SetPipelineState(&self.pipeline);
        }
        match draws {
            Some(n) => list.Dispatch(n.div_ceil(64), 1, 1),
            None => list.ExecuteIndirect(&self.dispatch, 1, upload, (begin + GROUPS_AT) as u64, None, 0),
        }
    }
    /// They are read from here on, and what was counted is copied to where it can be.
    unsafe fn closed(&self, list: &ID3D12GraphicsCommandList, totals: &ID3D12Resource) {
        let (open, arguments) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        list.ResourceBarrier(&[transition(&self.commands, open, arguments), transition(&self.counts, open, arguments), transition(&self.totals, open, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(totals, 0, &self.totals, 0, TOTAL_BYTES);
    }
    /// The farthest depth in every square of both eyes' pictures, level by level (vg_group_depths.hlsl).
    unsafe fn farthest(&self, list: &ID3D12GraphicsCommandList, t: &Trees, d: &Depth, (levels, bytes): &(Vec<[u32; 4]>, u32)) {
        let (of, open, read) = (&t.pyramid.0, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        let transition_pixels = d.pixels.GetHeapProperties(Some(&mut heap), None).is_ok() && heap.Type == D3D12_HEAP_TYPE_DEFAULT;
        list.SetPipelineState(&t.depths.1);
        list.SetComputeRootSignature(&t.depths.0);
        if transition_pixels {
            list.ResourceBarrier(&[transition(of, D3D12_RESOURCE_STATE_COMMON, open), transition(&d.pixels, D3D12_RESOURCE_STATE_COMMON, read)]);
        } else {
            list.ResourceBarrier(&[transition(of, D3D12_RESOURCE_STATE_COMMON, open)]);
        }
        list.SetComputeRootShaderResourceView(1, d.pixels.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(2, of.GetGPUVirtualAddress());
        for (n, made) in levels.chunks(LEVELS_AT_ONCE).enumerate() {
            let constants = match (n * LEVELS_AT_ONCE).checked_sub(1).map(|k| levels[k]) {
                None => {
                    let [a, b] = d.eyes.map(|eye| eye[1] * d.pitch + eye[0] * 4);
                    [a, b, d.pitch, d.eyes[0][2], d.eyes[0][3], made[0][0], *bytes, made.len() as u32 | 16]
                }
                Some(b) => [b[0], bytes + b[0], b[1] * 4, b[1], b[2], made[0][0], *bytes, made.len() as u32],
            };
            list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
            list.Dispatch(made[0][1].div_ceil(32), made[0][2].div_ceil(32), 2);
            list.ResourceBarrier(&[written(of)]);
        }
        if transition_pixels {
            list.ResourceBarrier(&[transition(of, open, read), transition(&d.pixels, read, D3D12_RESOURCE_STATE_COMMON)]);
        } else {
            list.ResourceBarrier(&[transition(of, open, read)]);
        }
    }
    /// These walks into the list, and the copies of what they leave; `at`: the first free byte of its upload.
    unsafe fn walk(&self, p: &Prelude, at: &mut usize, walks: &[Walks], depth: Option<&Depth>) -> windows::core::Result<()> {
        use D3D12_RESOURCE_STATE_COMMON as COMMON;
        let (list, open) = (&p.list, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let Some(t) = self.trees.as_ref() else { return Err(windows::Win32::Foundation::E_FAIL.into()) };
        let put = |at: &mut usize, bytes: *const u8, n: usize| -> u64 {
            core::ptr::copy_nonoverlapping(bytes, p.data.add(*at), n);
            *at += n;
            p.upload.GetGPUVirtualAddress() + (*at - n) as u64
        };
        let of_depth = depth.filter(|d| asks_walks(walks, d).is_some()).map(|d| (d, levels(d.eyes[0][2], d.eyes[0][3]))).filter(|(_, l)| l.1 * 2 <= t.pyramid.1);
        p.stamp(2);
        // the copies' arguments, and the rooms that are used anew
        *at = at.next_multiple_of(4);
        let begin = *at as u64;
        for _ in 0..once::BOOKS {
            put(at, [0u32, 1, 1].as_ptr().cast(), 12);
        }
        let zero = *at as u64;
        put(at, [0u32].as_ptr().cast(), 4);
        list.ResourceBarrier(&[transition(&t.copies, COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list.CopyBufferRegion(&t.copies, 0, &p.upload, begin, once::BOOKS as u64 * 12);
        for w in walks.iter().filter(|w| t.books[w.book].1) {
            list.CopyBufferRegion(&t.copies, used_at(w.book) as u64, &p.upload, zero, 4);
        }
        list.ResourceBarrier(&[transition(&t.copies, D3D12_RESOURCE_STATE_COPY_DEST, open), transition(&t.visible, COMMON, open), transition(&t.output, COMMON, open), transition(&self.results, COMMON, open), transition(&t.paging.touched, COMMON, open)]);
        // (as many at a time as there is room for what they may leave, and within D3D12's 65535 dispatch limit per book)
        const MAX_BOOK_CLUSTERS: u32 = 65_535;
        let mut rounds: Vec<Vec<(usize, core::ops::Range<usize>, u32)>> = vec![Vec::new()];
        let mut room = 0u32;
        for (k, w) in walks.iter().enumerate() {
            let mut from = 0;
            while from < w.jobs.len() {
                let (mut to, first, mut book_clusters) = (from, room, 0u32);
                while to < w.jobs.len() {
                    let c = w.jobs[to].cluster_count;
                    if c > MAX_BOOK_CLUSTERS || c > CLUSTERS {
                        return Err(windows::Win32::Foundation::E_FAIL.into());
                    }
                    if room + c > CLUSTERS || book_clusters + c > MAX_BOOK_CLUSTERS {
                        break;
                    }
                    room += c;
                    book_clusters += c;
                    to += 1;
                }
                if to > from {
                    rounds.last_mut().unwrap().push((k, from..to, first));
                }
                if to < w.jobs.len() {
                    rounds.push(Vec::new());
                    room = 0;
                }
                from = to;
            }
        }
        for (n, round) in rounds.iter().enumerate() {
            if n != 0 {
                list.ResourceBarrier(&[transition(&t.copies, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COPY_DEST), written(&t.visible), written(&t.output)]);
                list.CopyBufferRegion(&t.copies, 0, &p.upload, begin, once::BOOKS as u64 * 12);
                list.ResourceBarrier(&[transition(&t.copies, D3D12_RESOURCE_STATE_COPY_DEST, open)]);
            }
            list.SetPipelineState(&t.cut.1);
            list.SetComputeRootSignature(&t.cut.0);
            list.SetComputeRootShaderResourceView(2, t.pool.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(4, t.pyramid.0.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(5, t.paging.table.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(6, self.results.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(7, t.visible.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(8, t.copies.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(9, self.totals.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(10, t.paging.touched.GetGPUVirtualAddress());
            for (k, jobs, first) in round {
                let w = &walks[*k];
                let Some(mut seen) = once::at(w.book).0.seen_for(w.serial) else {
                    return Err(windows::Win32::Foundation::E_FAIL.into());
                };
                let hides = seen.how & super::HIDDEN != 0;
                seen.how &= !super::HIDDEN;
                seen.how |= if super::fault(super::FAULT_ROOM) { 32 } else { 0 };
                if let Some((d, (levels, bytes))) = of_depth.as_ref().filter(|(d, _)| hides && asks_walks(walks, d) == Some(w.book)) {
                    seen.how |= super::HIDDEN;
                    look_at(&mut seen, d, levels, *bytes);
                }
                *at = at.next_multiple_of(PLACE);
                list.SetComputeRootConstantBufferView(1, put(at, (&raw const seen).cast(), core::mem::size_of::<Seen>()));
                let jobs = &w.jobs[jobs.clone()];
                list.SetComputeRootShaderResourceView(3, put(at, jobs.as_ptr().cast(), core::mem::size_of_val(jobs)));
                let (from, room) = once::room(w.book);
                let constants = [0, *first, w.book as u32 * 12, used_at(w.book) as u32, from, room, t.stepped];
                list.SetComputeRoot32BitConstants(0, 7, constants.as_ptr().cast(), 0);
                list.Dispatch(jobs.len() as u32, 1, 1);
            }
            list.ResourceBarrier(&[written(&t.visible), transition(&t.copies, open, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)]);
            if n == 0 {
                p.stamp(3);
            }
            list.SetPipelineState(&t.copy.1);
            list.SetComputeRootSignature(&t.copy.0);
            list.SetComputeRootShaderResourceView(1, t.paging.pages.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(2, t.visible.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, t.output.GetGPUVirtualAddress());
            for (k, _, first) in round {
                list.SetComputeRoot32BitConstant(0, *first, 0);
                list.ExecuteIndirect(&t.dispatch, 1, &t.copies, walks[*k].book as u64 * 12, None, 0);
            }
        }
        list.ResourceBarrier(&[
            transition(&t.output, open, D3D12_RESOURCE_STATE_INDEX_BUFFER),
            transition(&self.results, open, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(&t.paging.touched, open, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        if p.touched_pages != 0 {
            list.CopyBufferRegion(&p.touched, 0, &t.paging.touched, 0, u64::from(p.touched_pages) * 8);
        }
        p.stamp(4);
        Ok(())
    }
    /// Whether everything given to the queue is over, asked when no list with groups is left that was not: also the
    /// engine's lists that read what is here, which come behind the preludes' own signals. `asked` is whose question it is:
    /// 0 begins it, and the queue is told to say so; what it is given later does not count.
    pub unsafe fn over(&mut self, asked: &AtomicU64) -> bool {
        if self.preparing() {
            return false;
        }
        if self.queue.is_none() || self.device.GetDeviceRemovedReason().is_err() {
            return true;
        }
        match asked.load(Relaxed) {
            0 => {
                asked.store(self.mark().unwrap_or(0), Relaxed);
                false
            }
            at => self.done() >= at,
        }
    }
}
/// The book among these walks' whose frame this depth is of, and which asks for it.
fn asks_walks(walks: &[Walks], d: &Depth) -> Option<usize> {
    walks.iter().map(|w| w.book).find(|b| {
        let (book, serial) = once::at(*b);
        once::is_own(*b) && serial == d.frame && book.seen().how & super::HIDDEN != 0
    })
}
/// vg_group_args.hlsl's command, made here.
fn made_here(p: &super::super::lod::engine::Placed, m: &Member, generation: u32, constants: u64) -> [u32; COMMAND_BYTES as usize / 4] {
    let mut c = [0u32; COMMAND_BYTES as usize / 4];
    (c[0], c[1]) = (constants as u32, (constants >> 32) as u32);
    c[2..18].copy_from_slice(p.vertices.as_flattened());
    c[18..22].copy_from_slice(&p.indices);
    c[22] = p.count >> (m.slot >> 31);
    let stale = (generation ^ m.generation) & !super::plan::LAST != 0;
    c[23] = if stale { 0 } else { m.count() };
    c[26] = m.first();
    c
}
/// Submissions made.
pub static SUBMITTED: AtomicU64 = AtomicU64::new(0);
pub fn count_submission() {
    SUBMITTED.fetch_add(1, Relaxed);
}

#[cfg(test)]
pub mod tests {
    //! The shader and the lists around it on the software device: its commands and counts, byte for byte.
    use super::super::super::lod::engine::Placed;
    use super::super::plan::{HALF, LAST};
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

    pub unsafe extern "system" fn execute(queue: *mut c_void, n: u32, lists: *const *mut c_void) {
        let f: Execute = core::mem::transmute(*(*(queue as *const *const usize)).add(10));
        f(queue, n, lists);
    }
    pub struct Rig {
        pub gpu: Gpu,
        pub queue: ID3D12CommandQueue,
    }
    /// With CVR_D3D12_DEBUG=1 the debug layer looks at everything the tests do, on the GPU too, and what it calls an error
    /// or a corruption fails them (docs/virtual-geometry-groups-20261223.md has the command).
    fn debugged() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            if std::env::var_os("CVR_D3D12_DEBUG").is_none() {
                return false;
            }
            // SAFETY: before the first device of these tests (they run one after another then).
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug).expect("the debug layer is not installed");
                let debug = debug.unwrap();
                debug.EnableDebugLayer();
                debug.SetEnableGPUBasedValidation(true);
            }
            true
        })
    }
    /// What the debug layer has said since it was last asked: errors and corruptions, and all of it by number and severity.
    pub unsafe fn told(device: &ID3D12Device) -> (usize, Vec<String>) {
        let Ok(queue) = device.cast::<ID3D12InfoQueue>() else { return (0, Vec::new()) };
        let (mut bad, mut all) = (0, Vec::new());
        for i in 0..queue.GetNumStoredMessages() {
            let mut size = 0usize;
            let _ = queue.GetMessage(i, None, &mut size);
            let mut words = vec![0u64; size.div_ceil(8)];
            let message = words.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                let m = &*message;
                let wrong = m.Severity == D3D12_MESSAGE_SEVERITY_ERROR || m.Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION;
                bad += usize::from(wrong);
                if wrong || m.Severity == D3D12_MESSAGE_SEVERITY_WARNING {
                    let text = core::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    all.push(format!("{} {} {}", if wrong { "ERROR" } else { "warning" }, m.ID.0, String::from_utf8_lossy(text)));
                }
            }
        }
        queue.ClearStoredMessages();
        (bad, all)
    }
    impl Drop for Rig {
        fn drop(&mut self) {
            if debugged() && !std::thread::panicking() {
                // SAFETY: a live device.
                let (bad, all) = unsafe { told(&self.gpu.device) };
                all.iter().for_each(|m| println!("d3d12: {m}"));
                assert_eq!(bad, 0, "the debug layer: {all:#?}");
                println!("d3d12: the debug layer and its look at the GPU found no error, {} warnings", all.len());
            }
        }
    }
    /// The control of all others: a state that is wrong, and a read past a buffer's end, are found.
    #[test]
    fn the_debug_layer_tells_of_a_wrong_state() {
        if !debugged() {
            return;
        }
        // SAFETY: a device of its own, and mistakes the layer keeps from the GPU's work.
        unsafe {
            let rig = Rig::new();
            let device = rig.gpu.device.clone();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            // the counts are said to be arguments while they are written
            list.ResourceBarrier(&[transition(&rig.gpu.counts, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)]);
            list.CopyBufferRegion(&rig.gpu.counts, 0, &rig.gpu.commands, 0, 16);
            let _ = list.Close();
            rig.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            rig.wait();
            let (bad, all) = told(&device);
            assert!(bad > 0, "{all:#?}");
            println!("d3d12: the control: {}", all[0]);
        }
    }
    /// The software device runs its shaders in this process, and says no more of a fault in one than that the device is lost.
    /// Here is where the fault was.
    pub mod faults {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
        static SEEN: [[AtomicUsize; 5]; 16] = [const { [const { AtomicUsize::new(0) }; 5] }; 16];
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        static MADE: std::sync::Mutex<Vec<(String, usize, usize)>> = std::sync::Mutex::new(Vec::new());
        pub unsafe fn made(r: &ID3D12Resource, heap: D3D12_HEAP_TYPE, bytes: usize, name: windows::core::PCWSTR) {
            // (where the processor has it, if it may)
            let mut data: *mut c_void = core::ptr::null_mut();
            let at = if heap != D3D12_HEAP_TYPE_DEFAULT && r.Map(0, None, Some(&mut data)).is_ok() { data as usize } else { r.GetGPUVirtualAddress() as usize };
            MADE.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_string().unwrap_or_default(), at, bytes));
        }
        unsafe extern "system" fn on(e: *mut EXCEPTION_POINTERS) -> i32 {
            let r = &*(*e).ExceptionRecord;
            // (what a debugger is told, and Rust's own panics, are none)
            if r.ExceptionCode as u32 >= 0xC000_0000 {
                let n = COUNT.fetch_add(1, SeqCst);
                if let Some(to) = SEEN.get(n) {
                    for (t, v) in to.iter().zip([r.ExceptionCode as u32 as usize, r.ExceptionAddress as usize, r.ExceptionInformation[0], r.ExceptionInformation[1], windows_sys::Win32::System::Threading::GetCurrentThreadId() as usize]) {
                        t.store(v, SeqCst);
                    }
                }
            }
            0
        }
        pub fn watch() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            // SAFETY: a handler that lives as long as the process.
            ONCE.call_once(|| {
                unsafe { AddVectoredExceptionHandler(1, Some(on)) };
                let before = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |p| {
                    before(p);
                    static TOLD: std::sync::Once = std::sync::Once::new();
                    if COUNT.load(SeqCst) != 0 {
                        TOLD.call_once(|| eprintln!("faults:{}", told()));
                    }
                }));
            });
        }
        pub fn told() -> String {
            let made = MADE.lock().unwrap_or_else(|e| e.into_inner());
            let mut told = format!("\n  {} exceptions", COUNT.load(SeqCst));
            for s in SEEN.iter().take(COUNT.load(SeqCst)) {
                let [code, at, how, what, thread] = core::array::from_fn(|i| s[i].load(SeqCst));
                let (mut module, mut name) = (core::ptr::null_mut(), [0u16; 260]);
                // SAFETY: an address and a buffer of its own; 6: by address, and not held.
                let n = unsafe { GetModuleHandleExW(6, at as *const u16, &mut module); if module.is_null() { 0 } else { GetModuleFileNameW(module, name.as_mut_ptr(), 260) } };
                told += &format!("\n  {code:#x} at {}+{:#x}, {} {what:#x}, thread {thread}", String::from_utf16_lossy(&name[..n as usize]).rsplit('\\').next().unwrap_or(""), at.wrapping_sub(module as usize), ["reads", "writes"].get(how).unwrap_or(&"?"));
                let mut near: Vec<_> = made.iter().filter(|m| what + (1 << 24) > m.1 && what < m.1 + m.2 + (1 << 24)).collect();
                near.sort_by_key(|m| if what < m.1 { m.1 - what } else { what.saturating_sub(m.1 + m.2) });
                near.iter().take(4).for_each(|m| told += &format!("\n    {:?} {:#x} of {:#x} bytes: at {:+#x}", m.0, m.1, m.2, what as i64 - m.1 as i64));
            }
            told
        }
    }
    /// The device is there. (A lost one says that everything is over.) If not: why.
    pub unsafe fn alive(device: &ID3D12Device) {
        let Err(why) = device.GetDeviceRemovedReason() else { return };
        let mut told = format!("the device is lost: {why:?}");
        for m in self::told(device).1 {
            told += &format!("\n  d3d12: {m}");
        }
        panic!("{told}");
    }
    impl Rig {
        pub unsafe fn new() -> Self {
            debugged();
            faults::watch();
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            Rig { gpu: Gpu::create(device).unwrap(), queue }
        }
        pub unsafe fn wait(&self) {
            let fence: ID3D12Fence = self.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            self.queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            alive(&self.gpu.device);
        }
        /// The first bytes of a buffer as they are now.
        pub unsafe fn read(&self, from: &ID3D12Resource, bytes: usize) -> Vec<u32> {
            alive(&self.gpu.device);
            let back = buffer(&self.gpu.device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("back")).unwrap();
            let allocator: ID3D12CommandAllocator = self.gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = self.gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.CopyBufferRegion(&back, 0, from, 0, bytes as u64);
            list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            self.wait();
            let mut data: *mut c_void = core::ptr::null_mut();
            if let Err(e) = back.Map(0, None, Some(&mut data)) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                alive(&self.gpu.device);
                panic!("{e:?}");
            }
            core::slice::from_raw_parts(data.cast::<u32>(), bytes / 4).to_vec()
        }
    }
    fn placed(n: u32) -> Placed {
        Placed { vertices: core::array::from_fn(|i| core::array::from_fn(|k| n * 100 + (i * 4 + k) as u32)), indices: [n * 100 + 50, 0, 7, 57], count: 30 * n, ..Default::default() }
    }

    #[test]
    fn audit_backup_boundary_4097() {
        // Diagnostic fixture only. Write and read arguments on WARP, never rasterize
        // the example VB addresses. No changes to the implementation.
        unsafe {
            let _one = super::super::tests::alone();
            let mut rig = Rig::new();
            let queue = rig.queue.as_raw();
            scene::forget();
            scene::take_dirty();
            let mut results = Vec::new();
            for n in [4096u32, 4097] {
                let members = (0..n).map(|i| {
                    let (slot, generation) = scene::put(placed(i + 1));
                    Member {slot, instances: 1 << 17, place: i << 16,
                            generation: generation | if i + 1 == n { LAST } else { 0 }}
                }).collect();
                // Like the neighbouring test these are synthetic, unallocated ranges.
                let items = ManuallyDrop::new([Arc::new(Item {members, commands: (0,n), counts: (0,1),
                    instances: (0,0), cuts: Default::default(), asks: Default::default()})]);
                for broken in [false, true] {
                    let result = rig.gpu.submit(queue, execute, &items[..], None, broken);
                    rig.wait();
                    let count = rig.read(&rig.gpu.counts, 4)[0];
                    println!("input={n} main_disabled={broken} route={result:?} count={count}");
                    results.push(count);
                    let _ = rig.gpu.harvest();
                }
            }
            scene::forget();
            assert_eq!(results, [4096,4096,4097,4097], "reserve must preserve every draw");
        }
    }

    #[test]
    fn the_kept_list_makes_what_a_recorded_one_does() {
        // SAFETY: a device of its own.
        unsafe {
            let mut rig = Rig::new();
            let _one = super::super::tests::alone();
            scene::forget();
            scene::take_dirty();
            let slots: Vec<(u32, u32)> = (1..=3).map(|n| scene::put(placed(n))).collect();
            // 150 draws in groups of 50, each with instances of its own
            let members = |first: u32| -> Vec<Member> {
                (0..150u32).map(|i| Member { slot: slots[i as usize % 3].0, instances: first + i | (1 + i % 5) << 17, place: i / 50 | (i % 50) << 16, generation: slots[i as usize % 3].1 | if i % 50 == 49 { LAST } else { 0 } }).collect()
            };
            // (ranges that are not out of the room: they are not given back)
            let item = |first: u32, commands: u32, counts: u32| ManuallyDrop::new([Arc::new(Item { members: members(first), commands: (commands, 150), counts: (counts, 3), instances: (0, 0), cuts: Default::default(), asks: Default::default() })]);
            let queue = rig.queue.as_raw();
            let words = COMMAND_BYTES as usize / 4;
            let mut given = |rig: &mut Rig, i: &[Arc<Item>]| {
                assert_eq!(rig.gpu.submit(queue, execute, i, None, false), Made::ByTheGpu);
                rig.gpu.flying.back().unwrap().kept
            };
            let (a, b) = (item(1000, 0, 0), item(1000, 200, 8));
            assert!(!given(&mut rig, &a[..]), "three chunks are new: it is recorded");
            rig.wait();
            let one = rig.gpu.harvest().1.unwrap();
            assert!(given(&mut rig, &b[..]), "nothing is new");
            rig.wait();
            let two = rig.gpu.harvest().1.unwrap();
            assert!(two.iter().zip(one).all(|(two, one)| *two == 2 * one), "counted alike: {one:?} {two:?}");
            // more of them than one after another while the GPU stands still, each with what it was given
            let gate: ID3D12Fence = rig.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            rig.queue.Wait(&gate, 1).unwrap();
            let more: Vec<_> = (0..5u32).map(|k| item(2000 + 500 * k, 400 + 200 * k, 16 + 8 * k)).collect();
            for i in &more {
                assert!(given(&mut rig, &i[..]));
            }
            gate.Signal(1).unwrap();
            rig.wait();
            let (commands, counts) = (rig.read(&rig.gpu.commands, 1400 * COMMAND_BYTES as usize), rig.read(&rig.gpu.counts, 64 * 4));
            let of = |at: usize| &commands[at * words..][..150 * words];
            assert!(of(0) == of(200) && of(0).iter().any(|w| *w != 0));
            for (k, i) in more.iter().enumerate() {
                for (d, (c, m)) in of(400 + 200 * k).chunks_exact(words).zip(&i[0].members).enumerate() {
                    let was = &of(0)[d * words..][..words];
                    assert_eq!((c[..26].to_vec(), c[26]), (was[..26].to_vec(), m.instances & 0x1_FFFF), "submission {k}, draw {d}");
                }
                assert_eq!(counts[16 + 8 * k..][..3], [50; 3]);
            }
            // one with a chunk that is new is recorded again, and the kept ones go on
            let new = scene::put(placed(4));
            let c = ManuallyDrop::new([Arc::new(Item { members: vec![Member { slot: new.0, instances: 7 | 1 << 17, place: 0, generation: new.1 | LAST }], commands: (1400, 1), counts: (60, 1), instances: (0, 0), cuts: Default::default(), asks: Default::default() })]);
            assert_eq!([given(&mut rig, &c[..]), given(&mut rig, &b[..])], [false, true]);
            rig.wait();
            assert_eq!(rig.read(&rig.gpu.counts, 61 * 4)[60], 1);
            rig.gpu.harvest();
            scene::forget();
        }
    }

    #[test]
    fn commands_and_counts_byte_for_byte() {
        // SAFETY: a device of its own.
        unsafe {
            let mut rig = Rig::new();
            // slots 3, 4, 5 with chunks of 30, 60 and 90 indices, written before the first span that names them
            let _one = super::super::tests::alone();
            scene::forget();
            scene::take_dirty();
            let slots: Vec<(u32, u32)> = (1..=3).map(|n| scene::put(placed(n))).collect();
            let member = |n: usize, half: u32, first: u32, count: u32, place: u32, last: u32| Member { slot: slots[n].0 | half, instances: first | count << 17, place, generation: slots[n].1 | last };
            // two groups: of 65 draws (more than a thread group), and of 2; one draw names a chunk that is gone
            let mut members: Vec<Member> = (0..65).map(|i| member(i % 3, 0, 1000 + i as u32, 1 + i as u32 % 4, (i as u32) << 16, if i == 64 { LAST } else { 0 })).collect();
            members.push(member(1, HALF, 0x1_FFFF, 0x7FFF, 1, 0));
            members.push(member(2, 0, 5, 9, 1 | 1 << 16, LAST));
            members[10].generation ^= 1;
            let item = |members: Vec<Member>, commands: u32, counts: u32| Arc::new(ManuallyDrop::new(Item { members, commands: (commands, 67), counts: (counts, 2), instances: (0, 0), cuts: Default::default(), asks: Default::default() }));
            // (the items' ranges are not out of the room: they are not given back)
            let first = item(members.clone(), 7, 3);
            let as_items = |i: &Arc<ManuallyDrop<Item>>| -> Arc<Item> { core::mem::transmute(i.clone()) };
            let queue = rig.queue.as_raw();
            let items = ManuallyDrop::new([as_items(&first)]);
            assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, false), Made::ByTheGpu);
            rig.wait();
            let commands = rig.read(&rig.gpu.commands, 80 * COMMAND_BYTES as usize);
            let counts = rig.read(&rig.gpu.counts, 16 * 4);
            let constants = rig.gpu.constants.GetGPUVirtualAddress();
            let words = COMMAND_BYTES as usize / 4;
            for (i, m) in members.iter().enumerate() {
                let slot = m.slot & !HALF;
                let n = 1 + slots.iter().position(|s| s.0 == slot).unwrap() as u32;
                let p = placed(n);
                let at = constants + u64::from(slot) * 256;
                let mut want: Vec<u32> = [at as u32, (at >> 32) as u32].into_iter().chain(p.vertices.into_iter().flatten()).chain(p.indices).collect();
                want.extend([if m.slot & HALF != 0 { p.count / 2 } else { p.count }, if i == 10 { 0 } else { m.instances >> 17 }, 0, 0, m.instances & 0x1_FFFF]);
                assert_eq!(commands[(7 + i) * words..][..words - 1], want, "draw {i}");
            }
            assert_eq!(counts[..8], [0, 0, 0, 65, 2, 0, 0, 0]);
            assert!(commands[..7 * words].iter().chain(&commands[(7 + 67) * words..]).all(|w| *w == 0), "nothing beside them");
            // what the GPU counted comes back with the submission
            let (draws, totals) = rig.gpu.harvest();
            let instances: u32 = members.iter().enumerate().filter(|(i, _)| *i != 10).map(|(_, m)| m.instances >> 17).sum();
            let totals = totals.unwrap();
            assert_eq!((draws, totals[0], totals[1], totals[2], totals[3], totals[6]), (67, 67, 1, instances, 0, 2));
            // the constants: the quantization at rows 4 and 5
            let quantization = rig.read(&rig.gpu.constants, (slots[0].0 as usize + 1) * 256);
            assert_eq!(quantization[slots[0].0 as usize * 64..][..24], scene::constant_bytes(&placed(1)).chunks(4).take(24).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect::<Vec<_>>()[..]);

            // the list cannot be made: the processor makes the same commands, but for where a chunk's constants are; and what
            // was new and could not be written is written by the next one
            let late = scene::put(placed(4));
            assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, true), Made::Here);
            rig.wait();
            let here = rig.read(&rig.gpu.commands, 80 * COMMAND_BYTES as usize);
            for (i, (a, b)) in commands.chunks_exact(words).zip(here.chunks_exact(words)).enumerate().take(74) {
                assert!(a.iter().zip(b).enumerate().all(|(w, (a, b))| a == b || w < 2), "command {i}: {a:?} {b:?}");
                assert_eq!(a[..2] == [0, 0], b[..2] == [0, 0]);
                let at = u64::from(b[0]) | u64::from(b[1]) << 32;
                let own = rig.gpu.reserve.constants.GetGPUVirtualAddress();
                assert!(at == 0 || (own..own + (scene::SLOTS * scene::CONSTANT_BYTES) as u64).contains(&at), "constants the processor may write while they are read");
            }
            let first = ((u64::from(here[7 * words]) | u64::from(here[7 * words + 1]) << 32) - rig.gpu.reserve.constants.GetGPUVirtualAddress()) as usize / 4;
            assert_eq!(rig.read(&rig.gpu.reserve.constants.clone(), first * 4 + 256)[first..][..24], quantization[slots[0].0 as usize * 64..][..24]);
            assert_eq!(rig.read(&rig.gpu.counts, 16 * 4), counts);
            assert_eq!(scene::take_dirty().iter().map(|d| (d.0, d.1)).collect::<Vec<_>>(), [late]);
            // one after another without an end to any: the reserve has a list for every span there may be, and more
            let gate: ID3D12Fence = rig.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            rig.queue.Wait(&gate, 1).unwrap();
            for _ in 0..RESERVES {
                assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, true), Made::Here);
            }
            let used: std::collections::HashSet<u64> = rig.gpu.reserve.lists.iter().map(|l| l.1).collect();
            assert_eq!((used.len(), rig.gpu.reserve.held.len()), (RESERVES, RESERVES), "none is given twice, and nobody gets the spans' ranges");
            assert_eq!(rig.gpu.harvest().0, 0);
            assert_eq!(rig.gpu.reserve.held.len(), RESERVES);
            gate.Signal(1).unwrap();
            rig.wait();
            assert_eq!(rig.read(&rig.gpu.counts, 16 * 4), counts);
            rig.gpu.harvest();
            assert!(rig.gpu.reserve.held.is_empty());
            scene::forget();
            // and the next one is whole again
            let again = scene::put(placed(1));
            let items = ManuallyDrop::new([as_items(&item(vec![Member { slot: again.0, instances: 1 << 17, place: 0, generation: again.1 | LAST }], 0, 0))]);
            assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, false), Made::ByTheGpu);
            rig.wait();
            assert_eq!(rig.read(&rig.gpu.counts, 8), [1, 0]);
            assert_eq!(rig.read(&rig.gpu.commands, 112)[22..27], [30, 1, 0, 0, 0]);
            rig.gpu.harvest();
            assert_eq!(rig.gpu.flying(), 0);
            // the GPU stands still for as many frames as it likes: nothing of the submission is over or used again
            let (gate, asked, other) = (rig.gpu.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).unwrap(), AtomicU64::new(0), AtomicU64::new(0));
            rig.queue.Wait(&gate, 1).unwrap();
            assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, false), Made::ByTheGpu);
            for frame in 0..100 {
                alive(&rig.gpu.device);
                assert!(!rig.gpu.over(&asked), "frame {frame}");
                assert_eq!(rig.gpu.harvest(), (0, None), "frame {frame}");
                assert_eq!(rig.gpu.flying(), 1);
            }
            // what it is given meanwhile has an upload of its own, and does not keep the question open
            assert_eq!(rig.gpu.submit(queue, execute, &items[..], None, false), Made::ByTheGpu);
            assert_eq!(rig.gpu.flying(), 2);
            let first = asked.load(Relaxed);
            gate.Signal(1).unwrap();
            rig.wait();
            assert!(rig.gpu.over(&asked) && asked.load(Relaxed) == first && first < rig.gpu.next - 1);
            assert!(!rig.gpu.over(&other), "another question is another one");
            rig.wait();
            assert!(rig.gpu.over(&other));
            assert_eq!((rig.gpu.harvest().0, rig.gpu.flying(), rig.gpu.spare.count), (2, 0, 2));
            scene::forget();
            scene::take_dirty();
        }
    }
    #[test]
    fn a_fault_stays_with_its_draw_whatever_the_order() {
        let mut m: Vec<super::super::plan::Member> = (0..500u32).map(|i| super::super::plan::Member { slot: i * 7 % 311, instances: i * 3 | 1 << 17, place: i, generation: 1 }).collect();
        let who = |m: &[super::super::plan::Member], n| { let d = &m[drawn_of(m, n) as usize]; (d.slot, d.instances) };
        let first: Vec<_> = (0..200).map(|n| who(&m, n)).collect();
        m.reverse();
        m.swap(3, 250);
        assert!((0..200).all(|n| who(&m, n) == first[n as usize]));
        let others: std::collections::HashSet<_> = first.iter().collect();
        assert!(others.len() > 120, "{} draws of 200 numbers", others.len());
    }
    #[test]
    fn what_is_given_up_goes_when_the_queue_has_said_so_and_not_a_frame_before() {
        let (mut old, mut next) = (Retired::default(), 10u64);
        old.put('a');
        // a list still names it: the queue is not even asked
        for _ in 0..50 {
            old.look(|_| true, || panic!("asked"), u64::MAX - 1);
        }
        // the queue does not take the question
        old.look(|_| false, || None, 9);
        assert!(!old.is_empty());
        let mut mark = || {
            next += 1;
            Some(next)
        };
        old.look(|_| false, &mut mark, 9);
        old.put('b');
        // any number of frames without the GPU; one question is enough
        for _ in 0..50 {
            old.look(|c| *c == 'b', &mut mark, 10);
            assert_eq!(old.0, [(Some(11), 'a'), (None, 'b')]);
        }
        old.look(|_| false, &mut mark, 11);
        assert_eq!(old.0, [(Some(12), 'b')]);
        // a lost device runs nothing
        old.look(|_| false, &mut mark, u64::MAX);
        assert!(old.is_empty());
        assert_eq!(next, 12);
    }
}
