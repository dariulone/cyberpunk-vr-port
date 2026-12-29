//! The engine's own targets as a stage leaves them, in files, in any mode: for a check of what two modes make of the same
//! view (tools/virtual_geometry/quality.py). Asked for by CyberpunkVR_VirtualGeometryPictures; costs a look at that otherwise.
//!
//! log/vg_pictures_FRAME.bin, words: `MAGIC`, frame, stage, N, parts, mode, either eye's view (left, top, width, height),
//! the bytes of all of this; either eye's matrix (rows for x, y, z, w of a point from the left eye) and place from there; the
//! left eye's place in the world (1/131072 m);
//! of every part its format, width, height, bytes from row to row, bytes of a row, rows, where it begins; the parts, depth
//! first. A stage is recorded in several spans, on several threads: every one of them copies, and the copy that came last in the
//! queue's order is what the frame has. It alone is written; N: how many there were.
//!
//! With `PAIRS` added to the stage it is not the frame's targets but the two sets of a proof (proof.rs), depth alone: what the
//! engine draws of a span and what the groups draw, in one frame and with one camera, in vg_pictures_FRAME_engine.bin (mode 0)
//! and vg_pictures_FRAME_groups.bin. Nothing that moves or blinks from one frame to the next can come between those.

use super::gpu::{buffer, transition};
use super::proof::{copy, footprint, planes};
use crate::virtual_geometry::live_gpu::lookup_target_desc;
use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, Ordering::*};
use std::io::Write;
use std::sync::Mutex;
use windows::core::{w, Interface};
use windows::Win32::Graphics::Direct3D12::*;

pub const MAGIC: u32 = 0x5447_5643;
/// Frames still wanted, and the stage; while there are any, a capture of framegen_inputs.rs has the motion vectors, too.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPictures: AtomicU32 = AtomicU32::new(0);
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryPicturesStage: AtomicU32 = AtomicU32::new(6);

struct Dump {
    /// The list it is recorded in, until that is given to a queue; then what the fence says when it is over.
    list: usize,
    over: u64,
    /// Its place among all that was given to the queue.
    order: u64,
    frame: u32,
    back: ID3D12Resource,
    bytes: usize,
    head: Vec<u32>,
    /// Of `PAIRS`: whose it is, as its file's name has it.
    whose: &'static str,
}
#[derive(Default)]
struct State {
    device: usize,
    dumps: Vec<Dump>,
    fence: Option<ID3D12Fence>,
    next: u64,
    frame: u32,
    part: u32,
    /// Something was recorded since the last present.
    any: bool,
}
// SAFETY: free-threaded objects under one lock.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);
static WAITING: AtomicU32 = AtomicU32::new(0);
/// The frame's cameras: either eye's matrix, its place, the place all of it is from.
static CAMERAS: Mutex<Cameras> = Mutex::new(([[[0.0; 4]; 4]; 2], [[0.0; 3]; 2], [0; 3]));
pub type Cameras = ([[[f32; 4]; 4]; 2], [[f32; 3]; 2], [i32; 3]);
thread_local! {
    static LIST: Cell<usize> = const { Cell::new(0) };
    /// The cameras when this thread's span began: before it is over the next frame may have its own.
    static BEGAN: Cell<Cameras> = const { Cell::new(([[[0.0; 4]; 4]; 2], [[0.0; 3]; 2], [0; 3])) };
}

#[inline]
pub fn on() -> bool {
    CyberpunkVR_VirtualGeometryPictures.load(Relaxed) != 0
}
/// The jitter of the frames stands still meanwhile, so that frames of two modes have the same cameras: `STILL` added to the
/// stage. (engine_stereo.rs `cvr_engine_stereo_camera_build`)
pub const STILL: u32 = 1 << 16;
pub const PAIRS: u32 = 1 << 17;
#[inline]
pub fn held() -> bool {
    CyberpunkVR_VirtualGeometryPicturesStage.load(Relaxed) & STILL != 0
}
pub fn cameras(now: Cameras) {
    *CAMERAS.lock().unwrap_or_else(|e| e.into_inner()) = now;
}
/// This thread's span draws into this list.
#[inline]
pub fn drawn(list: usize) {
    if on() {
        if LIST.replace(list) == 0 {
            BEGAN.set(*CAMERAS.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}
/// The span is recorded: what the pass has drawn so far is copied, where its targets' states are known.
///
/// # Safety
/// On the thread that records, before the list is closed.
pub unsafe fn over(stage: u32, frame: u32) {
    let list = LIST.replace(0);
    // (with `PAIRS` it is no stage's number)
    if list == 0 || !on() || stage != CyberpunkVR_VirtualGeometryPicturesStage.load(Relaxed) & !STILL {
        return;
    }
    let (targets, depth) = crate::single_pass::targets_of(list as *mut c_void);
    let depths = lookup_target_desc(depth).map(|t| (t.resource.clone(), D3D12_RESOURCE_STATE_DEPTH_WRITE));
    let all: Vec<_> = depths.into_iter().chain(targets.iter().filter_map(|t| lookup_target_desc(*t)).map(|t| (t.resource.clone(), D3D12_RESOURCE_STATE_RENDER_TARGET))).collect();
    record(list, stage, frame, &all, crate::virtual_geometry::mode(), "");
}
/// A proof's two depth targets, the engine's and the groups', which are to be copied from.
///
/// # Safety
/// On the thread that records the proof, before the list is closed.
pub unsafe fn pair(list: usize, stage: u32, frame: u32, [engine, groups]: [&ID3D12Resource; 2]) {
    if on() && CyberpunkVR_VirtualGeometryPicturesStage.load(Relaxed) & !STILL == stage | PAIRS {
        let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
        record(list, stage, frame, &[(engine.clone(), source)], 0, "_engine");
        record(list, stage, frame, &[(groups.clone(), source)], crate::virtual_geometry::mode(), "_groups");
    }
}
unsafe fn record(list: usize, stage: u32, frame: u32, all: &[(ID3D12Resource, D3D12_RESOURCE_STATES)], mode: u32, whose: &'static str) {
    let raw = list as *mut c_void;
    let (Some(l), Some(views)) = (ID3D12GraphicsCommandList::from_raw_borrowed(&raw), crate::single_pass::eye_views(raw)) else { return };
    let mut device: Option<ID3D12Device> = None;
    let Some(device) = l.GetDevice(&mut device).ok().and(device) else { return };
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let mut parts = Vec::new();
    let mut bytes = 0u64;
    for (which, (target, _)) in all.iter().enumerate() {
        let desc = target.GetDesc();
        for plane in 0..planes(target, &device) {
            let sub = plane * u32::from(desc.MipLevels) * u32::from(desc.DepthOrArraySize);
            let (mut at, rows, row, total) = footprint(&device, target, sub);
            at.Offset = bytes;
            bytes = (bytes + total).next_multiple_of(512);
            parts.push((which, sub, at, rows, row));
        }
    }
    if parts.is_empty() || bytes > 1 << 30 {
        return;
    }
    let _own = cvr_host::probe::Internal::new();
    let Some(back) = buffer(&device, D3D12_HEAP_TYPE_READBACK, bytes as usize, D3D12_RESOURCE_FLAG_NONE, w!("CVR VG targets")) else { return };
    let begin: Vec<_> = all.iter().filter(|(_, s)| *s != source).map(|(t, s)| transition(t, *s, source)).collect();
    let end: Vec<_> = all.iter().filter(|(_, s)| *s != source).map(|(t, s)| transition(t, source, *s)).collect();
    if !begin.is_empty() {
        l.ResourceBarrier(&begin);
    }
    for (which, sub, at, ..) in &parts {
        copy(l, &back, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *at }, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, &all[*which].0, *sub);
    }
    if !end.is_empty() {
        l.ResourceBarrier(&end);
    }

    let dev = device.as_raw() as usize;
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(State::default);
    if s.device != 0 && s.device != dev {
        *s = State::default();
    }
    s.device = dev;
    if s.fence.is_none() {
        s.fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok();
    }
    s.part = if s.frame == frame { s.part + 1 } else { 0 };
    (s.frame, s.any) = (frame, true);
    let mut head = vec![MAGIC, frame, stage, s.part, parts.len() as u32, mode];
    head.extend(views.iter().flatten());
    head.push(0);
    let (clip, at, origin) = BEGAN.get();
    head.extend(clip.iter().flatten().flatten().chain(at.iter().flatten()).map(|v| v.to_bits()));
    head.extend(origin.map(|v| v as u32));
    for (_, _, at, rows, row) in &parts {
        let f = &at.Footprint;
        head.extend([f.Format.0 as u32, f.Width, f.Height, f.RowPitch, *row as u32, *rows, at.Offset as u32]);
    }
    head[14] = head.len() as u32 * 4;
    s.dumps.push(Dump { list, over: 0, order: 0, frame, back, bytes: bytes as usize, head, whose });
    WAITING.store(s.dumps.len() as u32, Release);
}
/// The lists were given to the queue.
///
/// # Safety
/// The submission, just made.
pub unsafe fn submitted(queue: *mut c_void, lists: &[usize]) {
    if WAITING.load(Acquire) == 0 {
        return;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_mut() else { return };
    let Some(fence) = s.fence.clone() else { return };
    if s.dumps.iter().any(|d| d.list != 0 && lists.contains(&d.list)) {
        s.next += 1;
        if ID3D12CommandQueue::from_raw_borrowed(&queue).is_some_and(|q| q.Signal(&fence, s.next).is_ok()) {
            let next = s.next;
            for d in s.dumps.iter_mut().filter(|d| d.list != 0) {
                if let Some(at) = lists.iter().position(|l| *l == d.list) {
                    (d.list, d.over, d.order) = (0, next, next << 16 | at as u64);
                }
            }
        }
    }
}
/// The list will not be given to a queue as it is.
pub fn list_reset(list: usize) {
    if WAITING.load(Relaxed) == 0 {
        return;
    }
    if let Some(s) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.dumps.retain(|d| d.list != list);
        WAITING.store(s.dumps.len() as u32, Release);
    }
}
/// Once a frame: what is over is written down.
pub fn present() {
    if !on() && WAITING.load(Relaxed) == 0 {
        return;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_mut() else { return };
    if core::mem::take(&mut s.any) {
        let _ = CyberpunkVR_VirtualGeometryPictures.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
    }
    // SAFETY: its own fence.
    let done = s.fence.as_ref().map_or(0, |f| unsafe { f.GetCompletedValue() });
    let ready = |d: &Dump| d.list == 0 && d.over <= done && done != u64::MAX;
    // (a frame is whole when all of its lists are over: this present ends it, so there are no more of them)
    let late: Vec<u32> = s.dumps.iter().filter(|d| !ready(d)).map(|d| d.frame).collect();
    let (over, rest): (Vec<_>, Vec<_>) = core::mem::take(&mut s.dumps).into_iter().partition(|d| !late.contains(&d.frame));
    s.dumps = rest;
    WAITING.store(s.dumps.len() as u32, Release);
    let last = |d: &Dump| over.iter().all(|o| o.frame != d.frame || o.whose != d.whose || o.order <= d.order);
    for d in over.iter().filter(|d| last(d)) {
        let path = super::super::diagnostics::mapping_log_path().with_file_name(format!("vg_pictures_{}{}.bin", d.frame, d.whose));
        let written = std::fs::File::create(&path).and_then(|mut f| {
            let head: Vec<u8> = d.head.iter().flat_map(|w| w.to_le_bytes()).collect();
            f.write_all(&head)?;
            let mut data: *mut c_void = core::ptr::null_mut();
            // SAFETY: a readback buffer of that many bytes the GPU is through with.
            unsafe {
                d.back.Map(0, None, Some(&mut data))?;
                let result = f.write_all(core::slice::from_raw_parts(data.cast(), d.bytes));
                d.back.Unmap(0, Some(&D3D12_RANGE::default()));
                result
            }
        });
        if written.is_err() {
            cvr_host::log!("[virtual-geometry] the targets are NOT written to {}\n", path.display());
        }
    }
}
