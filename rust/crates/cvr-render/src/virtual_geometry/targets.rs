//! What the engine's render target and depth descriptors stand for: the texture behind a descriptor's CPU address, as it
//! was when the view was made.
//!
//! A view is made once and may be bound for hours after: an entry stays for as long as its texture does. The table has a
//! reference to it (whoever looks a bound target up gets a texture that is there), so it has to see for itself when it is
//! the last one that has: `sweep`, every so often, gives those up. It is never emptied for having grown: the scene's depth
//! would be gone with the rest, and nobody makes its view again.

use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::collections::HashMap;
use std::sync::Mutex;
use windows::core::{IUnknown, Interface};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

#[derive(Clone)]
pub struct TargetDescriptorInfo {
    pub resource: ID3D12Resource,
    pub format: DXGI_FORMAT,
    pub width: u64,
    pub height: u32,
    pub is_dsv: bool,
}
static TARGETS: Mutex<Option<HashMap<usize, TargetDescriptorInfo>>> = Mutex::new(None);
fn with<R>(f: impl FnOnce(&mut HashMap<usize, TargetDescriptorInfo>) -> R) -> R {
    f(TARGETS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}
/// Entries there are; given up since the start for nobody else had their texture; sweeps.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTargets: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Views made between two sweeps.
const SWEEP: u32 = 512;

/// A view of `resource` was made at `handle`. Only textures that may be a view's own targets are kept; whatever the handle
/// stood for before it does not any more.
///
/// # Safety
/// The arguments of the device's call: a live resource, or null.
pub unsafe fn note(resource: *mut c_void, format: u32, handle: usize, is_dsv: bool) {
    static MADE: AtomicU32 = AtomicU32::new(0);
    if handle == 0 {
        return;
    }
    let new = ID3D12Resource::from_raw_borrowed(&resource).and_then(|r| {
        let d = r.GetDesc();
        let kept = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Width >= 256 && d.Height >= 256 && d.SampleDesc.Count == 1;
        kept.then(|| TargetDescriptorInfo { resource: r.clone(), format: if format != 0 { DXGI_FORMAT(format as i32) } else { d.Format }, width: d.Width, height: d.Height, is_dsv })
    });
    // (what it was is released out of the lock: a texture's end may call anyone)
    let old = with(|t| match new {
        Some(new) => t.insert(handle, new),
        None => t.remove(&handle),
    });
    drop(old);
    if MADE.fetch_add(1, Relaxed) % SWEEP == SWEEP - 1 {
        sweep();
    }
}
/// The views at `from` were copied to `to`, one each: those stand for the same now, or for nothing that is known.
fn copy(from: &[usize], to: &[usize]) {
    let old: Vec<_> = with(|t| {
        let what: Vec<_> = from.iter().map(|h| t.get(h).cloned()).collect();
        to.iter().zip(what).filter_map(|(h, w)| match w {
            Some(w) => t.insert(*h, w),
            None => t.remove(h),
        }).collect()
    });
    drop(old);
}
/// The device's CopyDescriptors was called.
///
/// # Safety
/// Its arguments.
#[allow(clippy::too_many_arguments)]
pub unsafe fn copied(device: *mut c_void, n: u32, to: *const D3D12_CPU_DESCRIPTOR_HANDLE, sizes: *const u32, m: u32, from: *const D3D12_CPU_DESCRIPTOR_HANDLE, counts: *const u32, kind: D3D12_DESCRIPTOR_HEAP_TYPE) {
    const MOST: usize = 1 << 16;
    if !matches!(kind, D3D12_DESCRIPTOR_HEAP_TYPE_RTV | D3D12_DESCRIPTOR_HEAP_TYPE_DSV) || to.is_null() || from.is_null() || cvr_host::probe::internal() {
        return;
    }
    let Some(device) = ID3D12Device::from_raw_borrowed(&device) else { return };
    let step = device.GetDescriptorHandleIncrementSize(kind) as usize;
    // SAFETY: `n` ranges, and their lengths (none: each is of one).
    let all = |n: u32, ranges: *const D3D12_CPU_DESCRIPTOR_HANDLE, lengths: *const u32| -> Vec<usize> {
        (0..n as usize).flat_map(|i| unsafe {
            let (at, count) = ((*ranges.add(i)).ptr, if lengths.is_null() { 1 } else { *lengths.add(i) as usize });
            (0..count).map(move |k| at + k * step)
        }).take(MOST).collect()
    };
    copy(&all(m, from, counts), &all(n, to, sizes));
}
pub fn lookup(handle: usize) -> Option<TargetDescriptorInfo> {
    if handle == 0 { None } else { with(|t| t.get(&handle).cloned()) }
}
/// How many references there are.
fn references(r: &ID3D12Resource) -> u32 {
    // SAFETY: every COM interface begins with IUnknown's three.
    let unknown: &IUnknown = unsafe { core::mem::transmute::<&ID3D12Resource, &IUnknown>(r) };
    // SAFETY: one more and one less of a live object.
    unsafe {
        (unknown.vtable().AddRef)(unknown.as_raw());
        (unknown.vtable().Release)(unknown.as_raw())
    }
}
/// Gives up the textures nobody but this table has any more.
pub fn sweep() {
    let dead = with(|t| {
        let mut ours: HashMap<usize, u32> = HashMap::new();
        t.values().for_each(|i| *ours.entry(i.resource.as_raw() as usize).or_default() += 1);
        // (nobody can get another reference to one that has ours alone: only from here, and this is under the lock)
        let dead: Vec<usize> = t.iter().filter(|(_, i)| references(&i.resource) <= ours[&(i.resource.as_raw() as usize)]).map(|(h, _)| *h).collect();
        let dead: Vec<_> = dead.iter().filter_map(|h| t.remove(h)).collect();
        CyberpunkVR_VirtualGeometryTargets[0].store(t.len() as u64, Relaxed);
        dead
    });
    CyberpunkVR_VirtualGeometryTargets[1].fetch_add(dead.len() as u64, Relaxed);
    CyberpunkVR_VirtualGeometryTargets[2].fetch_add(1, Relaxed);
    drop(dead);
}
/// Once a frame, in every mode: what is given up while no views are made does not wait for the next one.
pub fn present() {
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    if FRAMES.fetch_add(1, Relaxed) % SWEEP == SWEEP - 1 {
        sweep();
    }
}
/// Swapchain resize: releases every RTV (including backbuffers) and sweeps dead DSVs while preserving live scene DSVs.
pub fn clear_rtvs() {
    let removed: Vec<_> = with(|t| {
        let keys: Vec<usize> = t.iter().filter(|(_, info)| !info.is_dsv).map(|(&h, _)| h).collect();
        keys.into_iter().filter_map(|h| t.remove(&h)).collect()
    });
    drop(removed);
    sweep();
}
/// The device is another one.
pub fn clear() {
    let all = with(core::mem::take);
    drop(all);
}

#[cfg(test)]
mod tests {
    use super::super::groups::gpu::tests::Rig;
    use super::*;

    unsafe fn texture(device: &ID3D12Device, side: u32) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: side.into(),
            Height: side,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r).unwrap();
        r.unwrap()
    }

    #[test]
    fn a_target_is_known_for_as_long_as_its_texture_is_there_and_no_longer() {
        // SAFETY: a device of its own; the handles are only numbers here.
        unsafe {
            let _one = super::super::groups::tests::alone();
            let rig = Rig::new();
            let device = &rig.gpu.device;
            clear();
            let depth = texture(device, 512);
            note(depth.as_raw(), 0, 7, true);
            // twice as many views as the table was once emptied at, of a few textures that live and many that do not
            let mut lives = Vec::new();
            for i in 0..8200usize {
                let t = if i % 100 == 0 { texture(device, 256) } else { lives.last().cloned().unwrap() };
                note(t.as_raw(), 0, 1000 + i, false);
                if i % 100 == 0 {
                    lives.push(t);
                }
            }
            assert!(lookup(7).is_some_and(|t| t.resource == depth && t.is_dsv && t.width == 512), "the first one is still there");
            sweep();
            assert_eq!(with(|t| t.len()), 8201, "every texture is somebody's");
            // two views of one texture that its owner gives up: both go, and the texture with them
            let kept = lives.split_off(41);
            drop(lives);
            sweep();
            assert_eq!(with(|t| t.len()), 1 + 41 * 100, "{} textures left", kept.len());
            assert!(lookup(1000).is_none() && lookup(1000 + 8199).is_some_and(|t| t.resource == *kept.last().unwrap()));
            assert_eq!(references(kept.last().unwrap()), 1 + 100);
            // a handle that is made another view of stands for nothing of before: too small, none, another one
            let small = texture(device, 64);
            note(small.as_raw(), 0, 1000 + 8199, false);
            note(core::ptr::null_mut(), 0, 1000 + 8198, false);
            note(depth.as_raw(), 0, 1000 + 8197, false);
            assert!(lookup(1000 + 8199).is_none() && lookup(1000 + 8198).is_none());
            assert!(lookup(1000 + 8197).is_some_and(|t| t.resource == depth));
            // copies of views: of one that is known, and of one that is not
            copy(&[1000 + 8197, 5], &[31, 1000 + 8195]);
            assert!(lookup(31).is_some_and(|t| t.resource == depth) && lookup(1000 + 8195).is_none());
            copy(&[5], &[31]);
            assert!(lookup(31).is_none());
            // what is looked up is there, whoever gives it up meanwhile
            let found = lookup(1000 + 8196).unwrap();
            drop(kept);
            sweep();
            assert!(lookup(1000 + 8196).is_some(), "whoever looked it up has it");
            drop(found);
            sweep();
            assert_eq!(with(|t| t.len()), 2, "the depth's two");
            clear();
            assert_eq!(references(&depth), 1);
        }
    }

    #[test]
    fn clear_rtvs_drops_rtvs_and_preserves_live_dsvs() {
        unsafe {
            let _one = super::super::groups::tests::alone();
            let rig = Rig::new();
            let device = &rig.gpu.device;
            clear();
            let live_dsv = texture(device, 512);
            let dead_dsv = texture(device, 512);
            let live_rtv = texture(device, 512);
            note(live_dsv.as_raw(), 0, 101, true);
            note(dead_dsv.as_raw(), 0, 102, true);
            note(live_rtv.as_raw(), 0, 103, false);
            drop(dead_dsv);
            clear_rtvs();
            assert!(lookup(101).is_some_and(|t| t.resource == live_dsv && t.is_dsv), "live DSV must survive swapchain resize");
            assert!(lookup(102).is_none(), "dead DSV must be swept");
            assert!(lookup(103).is_none(), "RTV must be released before ResizeBuffers");
            assert_eq!(references(&live_rtv), 1, "RTV texture has no remaining table reference");
            clear();
        }
    }
}
