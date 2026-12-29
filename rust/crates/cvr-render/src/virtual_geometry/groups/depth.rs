//! What a frame has of its depth when its depth pass is over: copied out of the engine's target by the pass' own lists,
//! where the target's state is known, for the walks of the passes behind it (gpu.rs `Depth`, vg_group_depths.hlsl).
//!
//! Depth of the same frame and the same cameras hides nothing by mistake, however little of it there is: a walk asks for it
//! only when the lists that copy it were given to the queue before its own.

use super::gpu::{self, buffer, transition, Depth, Gpu, Retired};
use super::of_depth;
use crate::virtual_geometry::live_gpu::lookup_target_desc;
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::collections::HashMap;
use std::sync::Mutex;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;

/// Whether this frame's depth is asked for: in one frame of every `ASKED`, and in all of them while what it hides was more
/// than its copy and its levels cost.
pub fn worth_it(frame: u64) -> bool {
    let is = look(frame);
    let of = |what: usize| &CyberpunkVR_VirtualGeometryHidden[what];
    of(if is { 0 } else { 1 }).fetch_add(1, Relaxed);
    is
}
/// Triangles depth has to hide in a frame, those of whole draws and of clusters; 0: it is always asked for.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryHiddenWorth: AtomicU32 = AtomicU32::new(150_000);
/// Since the start: the times depth was asked for and the times it was not, for it hid too little; the frames it was tried in,
/// and those trials after which it was asked for in every frame; the triangles it hid in a frame, by the last trial.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryHidden: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
fn look(frame: u64) -> bool {
    const ASKED: u64 = 128;
    /// Triangles of a cluster, as many as those of the game's meshes have.
    const CLUSTER: u32 = 64;
    let enough = CyberpunkVR_VirtualGeometryHiddenWorth.load(Relaxed);
    static HID: AtomicU32 = AtomicU32::new(0);
    static ON: AtomicU32 = AtomicU32::new(0);
    // (what the last frame that asked has hidden is known by the next time)
    let hid = (super::CyberpunkVR_VirtualGeometryGroupCuts[6].load(Relaxed) as u32).wrapping_mul(CLUSTER).wrapping_add(super::CyberpunkVR_VirtualGeometryAsked[2].load(Relaxed) as u32);
    if frame % ASKED == 0 {
        let frames = if ON.load(Relaxed) != 0 { ASKED as u32 } else { 1 };
        let hidden = hid.wrapping_sub(HID.swap(hid, Relaxed)) / frames;
        ON.store(u32::from(hidden >= enough), Relaxed);
        CyberpunkVR_VirtualGeometryHidden[2].fetch_add(1, Relaxed);
        CyberpunkVR_VirtualGeometryHidden[3].fetch_add(u64::from(hidden >= enough), Relaxed);
        CyberpunkVR_VirtualGeometryHidden[4].store(hidden.into(), Relaxed);
        return true;
    }
    enough == 0 || ON.load(Relaxed) != 0
}

#[derive(Default)]
struct Copies {
    /// The buffer copied to, and what the target was like: format, width, height.
    to: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, (i32, u64, u32))>,
    /// Buffers of targets that are gone.
    old: Retired<ID3D12Resource>,
    /// The lists with a copy, until they are reset; and whether they were given to a queue.
    lists: HashMap<usize, (Depth, bool)>,
    /// The last one that was.
    given: Option<Depth>,
}
static COPIES: Mutex<Option<Copies>> = Mutex::new(None);
/// The lists there are, and those of them that wait for the queue.
static ALL: AtomicU32 = AtomicU32::new(0);
static WAITING: AtomicU32 = AtomicU32::new(0);
static SERIAL: AtomicU64 = AtomicU64::new(1);
fn with<R>(f: impl FnOnce(&mut Copies) -> R) -> R {
    let mut guard = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let c = guard.get_or_insert_with(Copies::default);
    let r = f(c);
    WAITING.store(c.lists.values().filter(|(_, given)| !given).count() as u32, Release);
    ALL.store((c.lists.len() + usize::from(!c.old.is_empty())) as u32, Release);
    r
}

/// The list has drawn its part of the depth pass: what there is now is copied.
///
/// # Safety
/// The list this thread records, with the pass' depth target bound to be written.
pub unsafe fn copy(list: usize, frame: u64) {
    let raw = list as *mut core::ffi::c_void;
    of_depth(2);
    let (_, target) = crate::single_pass::targets_of(raw);
    let Some(info) = lookup_target_desc(target) else { return of_depth(3) };
    let (Some(eyes), Some(l)) = (crate::single_pass::eye_views(raw), ID3D12GraphicsCommandList::from_raw_borrowed(&raw)) else { return of_depth(4) };
    let inside = |e: &[u32; 4]| u64::from(e[0] + e[2]) <= info.width && e[1] + e[3] <= info.height && e[2] != 0 && e[3] != 0;
    if !eyes.iter().all(inside) || eyes[0][2..] != eyes[1][2..] {
        return of_depth(4);
    }
    let _own = cvr_host::probe::Internal::new();
    let desc = info.resource.GetDesc();
    let like = (desc.Format.0, desc.Width, desc.Height);
    let to = with(|c| {
        if c.to.as_ref().is_none_or(|t| t.2 != like) {
            let mut device: Option<ID3D12Device> = None;
            l.GetDevice(&mut device).ok()?;
            let device = device?;
            let (at, total) = gpu::place_of(&device, &desc)?;
            let new = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, total as usize, D3D12_RESOURCE_FLAG_NONE, windows::core::w!("CVR VG depth so far"))?;
            if let Some(old) = c.to.replace((new, at, like)) {
                c.old.put(old.0);
                c.given = None;
            }
        }
        c.to.as_ref().map(|t| (t.0.clone(), t.1))
    });
    let Some((to, at)) = to else { return of_depth(5) };
    let (written, source) = (D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE);
    l.ResourceBarrier(&[transition(&info.resource, written, source), transition(&to, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
    let mut into = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(to.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at },
    };
    let mut from = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(info.resource.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    l.CopyTextureRegion(&into, 0, 0, 0, &from, None);
    ManuallyDrop::drop(&mut into.pResource);
    ManuallyDrop::drop(&mut from.pResource);
    l.ResourceBarrier(&[transition(&info.resource, source, written), transition(&to, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
    of_depth(6);
    let serial = SERIAL.fetch_add(1, Relaxed);
    with(|c| c.lists.insert(list, (Depth { pixels: to, pitch: at.Footprint.RowPitch, eyes, frame, serial }, false)));
}
/// The depth of this frame, if a list that copied it was given to the queue already.
pub fn drawn(frame: Option<u64>) -> Option<gpu::Depth> {
    let frame = frame?;
    of_depth(8);
    with(|c| c.given.clone()).filter(|d| d.frame == frame).inspect(|_| of_depth(9))
}
/// The last of these lists that copies the depth.
pub fn last_copy(lists: &[usize]) -> Option<usize> {
    if WAITING.load(Acquire) == 0 {
        return None;
    }
    with(|c| lists.iter().rposition(|l| c.lists.get(l).is_some_and(|(_, given)| !given)))
}
/// These lists are given to the queue now.
pub fn given(lists: &[usize]) {
    if WAITING.load(Acquire) == 0 {
        return;
    }
    with(|c| {
        for l in lists {
            if let Some((d, given)) = c.lists.get_mut(l).filter(|(_, given)| !given) {
                of_depth(7);
                *given = true;
                // (that of a target that is gone since is not asked for; never clobber a newer depth copy)
                if c.to.as_ref().is_some_and(|t| t.0 == d.pixels)
                    && c.given.as_ref().is_none_or(|g| d.frame > g.frame || (d.frame == g.frame && d.serial >= g.serial))
                {
                    c.given = Some(d.clone());
                }
            }
        }
    });
}
pub fn list_reset(list: usize) {
    if ALL.load(Acquire) != 0 {
        with(|c| c.lists.remove(&list));
    }
}
/// Once a frame. `left`: the mode was left, what there is goes too. Whether nothing is left.
///
/// # Safety
/// The groups' own device and queue.
pub unsafe fn present(g: &mut Gpu, left: bool) -> bool {
    if ALL.load(Acquire) == 0 && !left {
        return true;
    }
    with(|c| {
        if left {
            c.given = None;
            if let Some(t) = c.to.take() {
                c.old.put(t.0);
            }
        }
        let (lists, done) = (&c.lists, g.done());
        c.old.look(|r| lists.values().any(|(d, _)| d.pixels == *r), || g.mark(), done);
        c.old.is_empty()
    })
}
/// The device is gone, and with it everything that ran on it.
pub fn forget() {
    with(|c| *c = Copies::default());
}
