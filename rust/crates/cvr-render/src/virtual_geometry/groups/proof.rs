//! What a span's groups draw against what the engine draws for the same packets, bit for bit: both into targets of the
//! port's own, in the game's frame and list, with the game's pipelines, tables and views. Asked for by
//! CyberpunkVR_VirtualGeometryGroupProof; the frame itself is drawn as always.
//!
//! The first set of targets gets the engine's draws, one by one; the second the groups'. Both start alike: the colours
//! empty, the depth empty in the depth pass and a copy of the frame's in the others (their pipelines test against it).
//! Behind the list a list of ours compares them as bytes (vg_group_proof.hlsl).

use super::gpu::{self, buffer, transition, Execute};
use super::super::live_gpu::{lookup_target_desc, TargetDescriptorInfo};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

/// Proofs still wanted; one a frame is made while there are.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupProof: AtomicU32 = AtomicU32::new(0);
/// Only spans of this stage; u32::MAX: of any. With `NOTHING_DRAWN` nothing is drawn: the two sets are the same copies of
/// the frame's depth, and what differs in them is not the port's or the game's doing.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupProofStage: AtomicU32 = AtomicU32::new(u32::MAX);
/// Proofs recorded, over, over with a difference; words that differed; words drawn, left and right; proofs that could not be
/// made.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupProofs: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
fn add(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryGroupProofs[what].fetch_add(n, Relaxed);
}

pub const NOTHING_DRAWN: u32 = 1 << 30;
/// The engine's own draws go into both sets, and no group: what differs then is what the GPU makes of the same work twice.
pub const ENGINE_TWICE: u32 = 1 << 29;
/// The last group's packets are the engine's own in both sets: in the second it draws them right behind the groups' commands.
pub const ENGINE_LAST: u32 = 1 << 28;
pub fn engine_last() -> bool {
    Some(CyberpunkVR_VirtualGeometryGroupProofStage.load(Relaxed)).is_some_and(|s| s != u32::MAX && s & ENGINE_LAST != 0)
}
/// Changes made to the second set's copy, which a proof has to find: from bit 0 on one more than the target one bit is
/// changed in (the word in the middle of the left eye's half), from bit 8 on the pixels the right eye's half of the colours is
/// moved to the right by.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupProofFault: AtomicU32 = AtomicU32::new(0);
/// The stage whose pipelines write depth (the others find it there).
const DEPTH_STAGE: u32 = 3;
const TARGETS: usize = 8;
/// Of vg_group_proof.hlsl: every target is compared twice, the second time through each other's buffer. A difference in the
/// targets is there both times.
const OUT_WORDS: usize = 2 * TARGETS * 3 + 2 * 6;
const FLYING: usize = 8;

static SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vg_group_proof.dxil"));

#[derive(Clone)]
struct Set {
    depth: ID3D12Resource,
    colours: Vec<ID3D12Resource>,
    dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
}
struct Comparison {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    back: ID3D12Resource,
    fence: u64,
    what: What,
}
#[derive(Clone, Copy, Default)]
struct What {
    frame: u32,
    stage: u32,
    groups: usize,
    draws: usize,
    /// Of the draws, those whose clusters were chosen on the GPU.
    walks: usize,
    /// Groups that went back to the engine when the frame itself was drawn.
    back: usize,
}
struct Rig {
    device: ID3D12Device,
    /// The frame's targets these are like.
    like: Vec<(i32, i32, u64, u32)>,
    sets: [Set; 2],
    _heaps: (ID3D12DescriptorHeap, ID3D12DescriptorHeap),
    /// A target's bytes, of either set.
    bytes: [ID3D12Resource; 2],
    out: ID3D12Resource,
    zeros: ID3D12Resource,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    fence: ID3D12Fence,
    next: u64,
    flying: VecDeque<Comparison>,
    spare: Vec<Comparison>,
    /// Recorded in a list that was not given to a queue yet.
    waiting: Vec<(usize, What)>,
}
// SAFETY: free-threaded objects under one lock.
unsafe impl Send for Rig {}
static RIG: Mutex<Option<Rig>> = Mutex::new(None);
static LAST: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicU32 = AtomicU32::new(0);

/// Spans of fewer draws are passed over: a stage has several, and a fault has to be looked for in the same one every frame.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGroupProofLeast: AtomicU32 = AtomicU32::new(0);
/// Whether this span is to be proven (one a frame is).
pub fn wanted(stage: u32, frame: u32, draws: usize) -> bool {
    let only = CyberpunkVR_VirtualGeometryGroupProofStage.load(Relaxed);
    CyberpunkVR_VirtualGeometryGroupProof.load(Relaxed) != 0
        && (only == u32::MAX || only & !(NOTHING_DRAWN | ENGINE_TWICE | ENGINE_LAST) == stage)
        && draws >= CyberpunkVR_VirtualGeometryGroupProofLeast.load(Relaxed) as usize
        && LAST.swap(frame, Relaxed) != frame
}

unsafe fn texture(device: &ID3D12Device, like: &TargetDescriptorInfo, flags: D3D12_RESOURCE_FLAGS) -> Option<ID3D12Resource> {
    let mut desc = like.resource.GetDesc();
    (desc.MipLevels, desc.DepthOrArraySize, desc.Flags, desc.Alignment) = (1, 1, flags, 0);
    let mut resource: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_SOURCE, None, &mut resource).ok()?;
    resource
}
/// The bytes of a texture's subresource in a buffer: its layout, the rows and their bytes.
pub(super) unsafe fn footprint(device: &ID3D12Device, of: &ID3D12Resource, sub: u32) -> (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64) {
    let (mut at, mut rows, mut row, mut total) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0, 0);
    device.GetCopyableFootprints(&of.GetDesc(), sub, 1, 0, Some(&mut at), Some(&mut rows), Some(&mut row), Some(&mut total));
    (at, rows, row, total)
}
pub(super) fn planes(depth: &ID3D12Resource, device: &ID3D12Device) -> u32 {
    // SAFETY: a live resource and device; a local output.
    unsafe {
        let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: depth.GetDesc().Format, PlaneCount: 0 };
        let _ = device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, (&raw mut info).cast(), core::mem::size_of_val(&info) as u32);
        u32::from(info.PlaneCount.max(1))
    }
}
pub(super) unsafe fn copy(list: &ID3D12GraphicsCommandList, to: &ID3D12Resource, to_at: D3D12_TEXTURE_COPY_LOCATION_0, to_type: D3D12_TEXTURE_COPY_TYPE, from: &ID3D12Resource, sub: u32) {
    let mut to = D3D12_TEXTURE_COPY_LOCATION { pResource: core::mem::ManuallyDrop::new(Some(to.clone())), Type: to_type, Anonymous: to_at };
    let mut from = D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::ManuallyDrop::new(Some(from.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
    };
    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    core::mem::ManuallyDrop::drop(&mut to.pResource);
    core::mem::ManuallyDrop::drop(&mut from.pResource);
}

/// Of vg_group_proof.hlsl `Index`: not a comparison.
const CHANGE_A_BIT: u32 = 1 << 31;
/// The right eye's half of a colour target into its copy once more, `by` pixels further to the right.
unsafe fn shift(list: &ID3D12GraphicsCommandList, to: &ID3D12Resource, at: D3D12_PLACED_SUBRESOURCE_FOOTPRINT, from: &ID3D12Resource, by: u32) {
    let (half, width) = (at.Footprint.Width / 2, at.Footprint.Width);
    let mut to = D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::ManuallyDrop::new(Some(to.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at },
    };
    let mut from = D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::ManuallyDrop::new(Some(from.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let part = D3D12_BOX { left: half, top: 0, front: 0, right: width - by, bottom: at.Footprint.Height, back: 1 };
    list.CopyTextureRegion(&to, half + by, 0, 0, &from, Some(&part));
    core::mem::ManuallyDrop::drop(&mut to.pResource);
    core::mem::ManuallyDrop::drop(&mut from.pResource);
}

/// What a proof draws to.
struct Drawn {
    sets: [Set; 2],
    device: ID3D12Device,
}
impl Drawn {
    fn textures(&self) -> impl Iterator<Item = (&ID3D12Resource, D3D12_RESOURCE_STATES)> {
        self.sets.iter().flat_map(|s| s.colours.iter().map(|c| (c, D3D12_RESOURCE_STATE_RENDER_TARGET)).chain([(&s.depth, D3D12_RESOURCE_STATE_DEPTH_WRITE)]))
    }
}

impl Rig {
    unsafe fn new(device: &ID3D12Device, depth: &TargetDescriptorInfo, colours: &[TargetDescriptorInfo]) -> Option<Self> {
        use windows::core::w;
        let heap = |kind, n| device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: n, ..Default::default() }).ok();
        let (dsvs, rtvs) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 2)?, heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 2 * colours.len().max(1) as u32)?);
        let place = |heap: &ID3D12DescriptorHeap, kind, i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i * device.GetDescriptorHandleIncrementSize(kind) as usize };
        let mut most = 0;
        let mut set = |which: usize| -> Option<Set> {
            let own = texture(device, depth, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)?;
            let dsv = place(&dsvs, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, which);
            let view = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: depth.format, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
            device.CreateDepthStencilView(&own, Some(&view), dsv);
            for sub in 0..planes(&own, device) {
                most = most.max(footprint(device, &own, sub).3);
            }
            let mut s = Set { depth: own, colours: Vec::new(), dsv, rtvs: Vec::new() };
            for (i, like) in colours.iter().enumerate() {
                let own = texture(device, like, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)?;
                let rtv = place(&rtvs, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, which * colours.len() + i);
                let view = D3D12_RENDER_TARGET_VIEW_DESC { Format: like.format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateRenderTargetView(&own, Some(&view), rtv);
                most = most.max(footprint(device, &own, 0).3);
                s.colours.push(own);
                s.rtvs.push(rtv);
            }
            Some(s)
        };
        let sets = [set(0)?, set(1)?];
        let none = D3D12_RESOURCE_FLAG_NONE;
        let open = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let bytes = [buffer(device, D3D12_HEAP_TYPE_DEFAULT, most as usize, open, w!("CVR VG proof a"))?, buffer(device, D3D12_HEAP_TYPE_DEFAULT, most as usize, open, w!("CVR VG proof b"))?];
        let out = buffer(device, D3D12_HEAP_TYPE_DEFAULT, OUT_WORDS * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, w!("CVR VG proof"))?;
        let zeros = buffer(device, D3D12_HEAP_TYPE_UPLOAD, OUT_WORDS * 4, none, w!("CVR VG proof zeros"))?;
        let (root, pipeline) = gpu::compute(device, SHADER, 4, 0, 2, 1)?;
        let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        Some(Rig {
            device: device.clone(),
            like: likeness(depth, colours),
            sets,
            _heaps: (dsvs, rtvs),
            bytes,
            out,
            zeros,
            root,
            pipeline,
            fence,
            next: 1,
            flying: VecDeque::new(),
            spare: Vec::new(),
            waiting: Vec::new(),
        })
    }
    unsafe fn comparison(&mut self) -> Option<Comparison> {
        if let Some(c) = self.spare.pop() {
            return Some(c);
        }
        if self.flying.len() >= FLYING {
            return None;
        }
        let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        list.Close().ok()?;
        let back = buffer(&self.device, D3D12_HEAP_TYPE_READBACK, OUT_WORDS * 4, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG proof back"))?;
        Some(Comparison { allocator, list, back, fence: 0, what: What::default() })
    }
    unsafe fn compare(&self, c: &Comparison) -> windows::core::Result<()> {
        c.allocator.Reset()?;
        let list = &c.list;
        list.Reset(&c.allocator, &self.pipeline)?;
        let (common, written, read, open) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        list.ResourceBarrier(&[transition(&self.out, common, written), transition(&self.bytes[0], common, written), transition(&self.bytes[1], common, written)]);
        list.CopyBufferRegion(&self.out, 0, &self.zeros, 0, OUT_WORDS as u64 * 4);
        list.ResourceBarrier(&[transition(&self.out, written, open)]);
        list.SetComputeRootSignature(&self.root);
        list.SetComputeRootShaderResourceView(1, self.bytes[0].GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(2, self.bytes[1].GetGPUVirtualAddress());
        let fault = CyberpunkVR_VirtualGeometryGroupProofFault.load(Relaxed);
        let (bit_of, moved) = (fault as usize & 0xFF, fault >> 8 & 0xFF);
        let depths = (0..planes(&self.sets[0].depth, &self.device)).map(|plane| (usize::MAX, plane));
        for (index, (colour, sub)) in depths.chain((0..self.sets[0].colours.len()).map(|c| (c, 0))).enumerate().take(TARGETS) {
            let of = |s: usize| if colour == usize::MAX { &self.sets[s].depth } else { &self.sets[s].colours[colour] };
            let (at, rows, row, _) = footprint(&self.device, of(0), sub);
            for pass in 0..2 {
                for s in 0..2 {
                    copy(list, &self.bytes[s ^ pass], D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at }, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, of(s), sub);
                }
                let second = &self.bytes[1 ^ pass];
                if moved != 0 && colour != usize::MAX {
                    shift(list, second, at, of(1), moved);
                }
                if bit_of == index + 1 {
                    list.ResourceBarrier(&[transition(second, written, open)]);
                    list.SetComputeRootUnorderedAccessView(3, second.GetGPUVirtualAddress());
                    let constants = [at.Footprint.RowPitch, (row / 4) as u32, rows, CHANGE_A_BIT];
                    list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    list.Dispatch(1, 1, 1);
                    list.ResourceBarrier(&[transition(second, open, written)]);
                }
                list.SetComputeRootUnorderedAccessView(3, self.out.GetGPUVirtualAddress());
                list.ResourceBarrier(&[transition(&self.bytes[0], written, read), transition(&self.bytes[1], written, read)]);
                let constants = [at.Footprint.RowPitch, (row / 4) as u32, rows, (index + pass * TARGETS) as u32];
                list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                list.Dispatch(constants[1].div_ceil(16), rows.div_ceil(8), 1);
                list.ResourceBarrier(&[transition(&self.bytes[0], read, written), transition(&self.bytes[1], read, written)]);
            }
        }
        list.ResourceBarrier(&[transition(&self.out, open, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&c.back, 0, &self.out, 0, OUT_WORDS as u64 * 4);
        list.Close()
    }
    unsafe fn harvest(&mut self) {
        let done = self.fence.GetCompletedValue();
        while done != u64::MAX && self.flying.front().is_some_and(|c| c.fence <= done) {
            let Some(c) = self.flying.pop_front() else { break };
            let mut data: *mut c_void = core::ptr::null_mut();
            if c.back.Map(0, None, Some(&mut data)).is_ok() {
                let words: [u32; OUT_WORDS] = core::ptr::read_unaligned(data.cast());
                c.back.Unmap(0, Some(&D3D12_RANGE::default()));
                report(&c.what, &words, planes(&self.sets[0].depth, &self.device) as usize + self.sets[0].colours.len(), &self.like);
            }
            self.spare.push(c);
        }
    }
}
fn likeness(depth: &TargetDescriptorInfo, colours: &[TargetDescriptorInfo]) -> Vec<(i32, i32, u64, u32)> {
    // SAFETY: live resources.
    [depth].into_iter().chain(colours).map(|t| (t.format.0, unsafe { t.resource.GetDesc() }.Format.0, t.width, t.height)).collect()
}
fn report(what: &What, words: &[u32; OUT_WORDS], targets: usize, like: &[(i32, i32, u64, u32)]) {
    let sum = |k: usize| words[..TARGETS * 3].iter().skip(k).step_by(3).map(|w| u64::from(*w)).sum::<u64>();
    add(1, 1);
    add(2, u64::from(sum(0) != 0));
    add(3, sum(0));
    add(4, sum(1));
    add(5, sum(2));
    let each = |pass: usize| -> String {
        let rows: Vec<String> = (0..targets.min(TARGETS)).map(|t| 3 * (pass * TARGETS + t)).map(|t| format!("[{},{},{}]", words[t], words[t + 1], words[t + 2])).collect();
        rows.join(",")
    };
    // (the second time the sets are in each other's buffers)
    let first = |pass: usize| -> String {
        let f = &words[2 * TARGETS * 3 + 6 * pass..][..6];
        let (engine, groups) = if pass == 0 { (f[4], f[5]) } else { (f[5], f[4]) };
        if f[0] == 0 { "null".into() } else { format!("{{\"target\":{},\"word\":{},\"row\":{},\"engine\":\"{engine:08X}\",\"groups\":\"{groups:08X}\"}}", f[1] as usize % TARGETS, f[2], f[3]) }
    };
    let formats: Vec<String> = like.iter().map(|l| l.0.to_string()).collect();
    let line = format!(
        "{{\"formats\":[{}],\"width\":{},\"height\":{},\"fault\":{},\"frame\":{},\"stage\":{},\"groups\":{},\"draws\":{},\"walks\":{},\"back\":{},\"different\":{},\"targets_different_left_right\":[{}],\"first\":{},\"again\":{},\"first_again\":{}}}\n",
        formats.join(","),
        like.first().map_or(0, |l| l.2),
        like.first().map_or(0, |l| l.3),
        CyberpunkVR_VirtualGeometryGroupProofFault.load(Relaxed),
        what.frame,
        what.stage,
        what.groups,
        what.draws,
        what.walks,
        what.back,
        sum(0),
        each(0),
        first(0),
        words[TARGETS * 3..2 * TARGETS * 3].iter().step_by(3).map(|w| u64::from(*w)).sum::<u64>(),
        first(1),
    );
    let path = super::super::diagnostics::mapping_log_path().with_file_name("vg_proof.jsonl");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// The rig for targets like these, and the depth target's description.
unsafe fn like_targets<'a>(rig: &'a mut Option<Rig>, targets: &[usize], depth: usize) -> Option<(TargetDescriptorInfo, &'a mut Rig)> {
    let depth = lookup_target_desc(depth)?;
    let colours: Vec<_> = targets.iter().map(|t| lookup_target_desc(*t)).collect::<Option<_>>()?;
    if colours.iter().any(|c| (c.width, c.height) != (depth.width, depth.height)) {
        return None;
    }
    let raw = crate::device_creation::game_objects::game_device();
    let device = ID3D12Device::from_raw_borrowed(&raw)?;
    if let Some(old) = rig.as_mut().filter(|r| r.device.as_raw() != raw || r.like != likeness(&depth, &colours)) {
        // (other targets: the old ones may still be drawn to)
        old.harvest();
        if !old.flying.is_empty() || !old.waiting.is_empty() {
            return None;
        }
        *rig = None;
    }
    if rig.is_none() {
        *rig = Rig::new(device, &depth, &colours);
    }
    Some((depth, rig.as_mut()?))
}
/// Draws a span's groups both ways into targets of our own; `targets`, `depth`: what the engine has bound to the list.
/// `draw` draws the groups' packets one by one, or (true) as groups. The engine's targets are bound again behind it.
///
/// # Safety
/// The list this thread records, with the engine's targets bound and its barriers made.
pub unsafe fn prove(list: *mut c_void, stage: u32, frame: u32, (groups, draws, walks, back): (usize, usize, usize, usize), targets: &[usize], depth: usize, mut draw: impl FnMut(bool)) {
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    let l = ID3D12GraphicsCommandList::from_raw_borrowed(&list);
    let (Some((depth_info, rig)), Some(l)) = (like_targets(&mut guard, targets, depth), l) else {
        add(6, 1);
        return;
    };
    // The lock is not held while the engine records: it waits for the present there, which asks for it. Whoever has an
    // entry here keeps the rig.
    rig.waiting.push((list as usize, What { frame, stage, groups, draws, walks, back }));
    let rig = Drawn { sets: rig.sets.clone(), device: rig.device.clone() };
    drop(guard);
    let bind = |set: &Set| {
        let _own = cvr_host::probe::Internal::new();
        l.OMSetRenderTargets(set.rtvs.len() as u32, (!set.rtvs.is_empty()).then(|| set.rtvs.as_ptr()), false, Some(&set.dsv));
    };
    {
        let _own = cvr_host::probe::Internal::new();
        let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let begin: Vec<_> = rig.textures().map(|(t, s)| transition(t, source, s)).collect();
        if stage == DEPTH_STAGE {
            l.ResourceBarrier(&begin);
        } else {
            let (written, to) = (D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_DEST);
            let desc = depth_info.resource.GetDesc();
            l.ResourceBarrier(&[transition(&depth_info.resource, written, source), transition(&rig.sets[0].depth, source, to), transition(&rig.sets[1].depth, source, to)]);
            for plane in 0..planes(&depth_info.resource, &rig.device) {
                let from = plane * u32::from(desc.MipLevels) * u32::from(desc.DepthOrArraySize);
                for s in &rig.sets {
                    copy(l, &s.depth, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane }, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, &depth_info.resource, from);
                }
            }
            l.ResourceBarrier(&[transition(&depth_info.resource, source, written), transition(&rig.sets[0].depth, to, source), transition(&rig.sets[1].depth, to, source)]);
            l.ResourceBarrier(&begin);
        }
        for s in &rig.sets {
            if stage == DEPTH_STAGE {
                l.ClearDepthStencilView(s.dsv, D3D12_CLEAR_FLAG_DEPTH | if planes(&s.depth, &rig.device) > 1 { D3D12_CLEAR_FLAG_STENCIL } else { D3D12_CLEAR_FLAGS(0) }, 0.0, 0, None);
            }
            s.rtvs.iter().for_each(|r| l.ClearRenderTargetView(*r, &[0.0; 4], None));
        }
    }
    let how = Some(CyberpunkVR_VirtualGeometryGroupProofStage.load(Relaxed)).filter(|s| *s != u32::MAX).unwrap_or(0);
    if how & NOTHING_DRAWN == 0 {
        bind(&rig.sets[0]);
        draw(false);
        bind(&rig.sets[1]);
        draw(how & ENGINE_TWICE == 0);
    }
    let _own = cvr_host::probe::Internal::new();
    let end: Vec<_> = rig.textures().map(|(t, s)| transition(t, s, D3D12_RESOURCE_STATE_COPY_SOURCE)).collect();
    l.ResourceBarrier(&end);
    super::pictures::pair(list as usize, stage, frame, [&rig.sets[0].depth, &rig.sets[1].depth]);
    let handles: Vec<_> = targets.iter().map(|t| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: *t }).collect();
    l.OMSetRenderTargets(handles.len() as u32, (!handles.is_empty()).then(|| handles.as_ptr()), false, Some(&D3D12_CPU_DESCRIPTOR_HANDLE { ptr: depth }));
    WAITING.store(RIG.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |r| r.waiting.len()) as u32, Release);
    let _ = CyberpunkVR_VirtualGeometryGroupProof.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
    add(0, 1);
}

/// The lists were given to the queue: what they drew is compared right behind them.
///
/// # Safety
/// The submission, just made; `original`: the queue's own ExecuteCommandLists.
pub unsafe fn submitted(queue: *mut c_void, lists: &[usize], original: Execute) {
    if WAITING.load(Acquire) == 0 {
        return;
    }
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rig) = guard.as_mut() else { return };
    let _own = cvr_host::probe::Internal::new();
    rig.harvest();
    while let Some(i) = rig.waiting.iter().position(|(l, _)| lists.contains(l)) {
        let (_, what) = rig.waiting.remove(i);
        let Some(mut c) = rig.comparison() else {
            add(6, 1);
            continue;
        };
        if rig.compare(&c).is_err() {
            add(6, 1);
            continue;
        }
        original(queue, 1, &c.list.as_raw());
        c.what = what;
        c.fence = rig.next;
        rig.next += 1;
        if !ID3D12CommandQueue::from_raw_borrowed(&queue).is_some_and(|q| q.Signal(&rig.fence, c.fence).is_ok()) {
            add(6, 1);
        }
        rig.flying.push_back(c);
    }
    WAITING.store(rig.waiting.len() as u32, Release);
}
/// The list will not be given to a queue as it is.
pub fn list_reset(list: usize) {
    if WAITING.load(Relaxed) == 0 {
        return;
    }
    if let Some(rig) = RIG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        rig.waiting.retain(|(l, _)| *l != list);
        WAITING.store(rig.waiting.len() as u32, Release);
    }
}
/// Once a frame: what is over is reported; nothing wanted any more, and nothing on its way: the memory is given back.
pub fn present() {
    let mut guard = RIG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rig) = guard.as_mut() else { return };
    // SAFETY: its own objects.
    unsafe { rig.harvest() };
    if CyberpunkVR_VirtualGeometryGroupProof.load(Relaxed) == 0 && rig.flying.is_empty() && rig.waiting.is_empty() {
        *guard = None;
    }
}
