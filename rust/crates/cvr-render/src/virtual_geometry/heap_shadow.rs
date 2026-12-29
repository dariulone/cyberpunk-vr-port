//! The flight recorder's notes on the engine's shader-visible descriptor heap (a handle is a number here, not an address:
//! nobody can read a descriptor): which descriptor every place of it was last filled from, and whether a place is filled
//! anew while a draw that uses it is not through. On with the recorder only.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;

struct Shadow {
    heap: usize,
    cpu: usize,
    gpu: u64,
    stride: usize,
    count: usize,
    source: Vec<AtomicU64>,
    /// The last draw that uses a place, and the recorder's slot of its list.
    used: Vec<AtomicU64>,
}
static SHADOW: OnceLock<Shadow> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);
/// Places filled at all, and those of them a draw had used that was through by then: what shows that EARLY would be seen.
static FILLED: AtomicU64 = AtomicU64::new(0);
static AGAIN: AtomicU64 = AtomicU64::new(0);
/// Places filled while a draw was not through with them: by the caller, how often and the first.
static EARLY: Mutex<BTreeMap<usize, (u64, String)>> = Mutex::new(BTreeMap::new());

/// The place a GPU handle names in the heap that is followed.
#[inline]
fn place(s: &Shadow, gpu: u64) -> Option<usize> {
    let i = gpu.wrapping_sub(s.gpu) / s.stride as u64;
    ((i as usize) < s.count).then_some(i as usize)
}
/// Descriptor handle increment size for the followed CBV/SRV/UAV heap (falls back to 32 before follow).
#[inline]
pub fn descriptor_stride() -> u64 {
    SHADOW.get().map_or(32, |s| s.stride as u64)
}
/// Follows the first shader-visible heap of views a recorded draw has.
pub unsafe fn follow(heaps: &[usize]) {
    if ON.load(Relaxed) {
        return;
    }
    for &heap in heaps {
        let raw = heap as *mut core::ffi::c_void;
        let Some(h) = <ID3D12DescriptorHeap as windows::core::Interface>::from_raw_borrowed(&raw) else { continue };
        let desc = h.GetDesc();
        if desc.Type != D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV {
            continue;
        }
        let mut device: Option<ID3D12Device> = None;
        let _ = h.GetDevice(&mut device);
        let stride = device.map_or(32, |d| d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize).max(1);
        let n = desc.NumDescriptors as usize;
        SHADOW.get_or_init(|| Shadow {
            heap,
            cpu: h.GetCPUDescriptorHandleForHeapStart().ptr,
            gpu: h.GetGPUDescriptorHandleForHeapStart().ptr,
            stride,
            count: n,
            source: (0..n).map(|_| AtomicU64::new(0)).collect(),
            used: (0..n).map(|_| AtomicU64::new(0)).collect(),
        });
        ON.store(true, Release);
        return;
    }
}
/// A draw on the list of `slot` uses what `gpu` names. Returns where that came from.
pub fn uses(gpu: u64, draw: u32, slot: usize) -> Option<u64> {
    let s = SHADOW.get()?;
    let i = place(s, gpu)?;
    s.used[i].store(u64::from(draw) << 32 | slot as u64, Relaxed);
    Some(s.source[i].load(Relaxed))
}
pub fn now(gpu: u64) -> Option<u64> {
    let s = SHADOW.get()?;
    let i = place(s, gpu)?;
    Some(s.source[i].load(Relaxed))
}
/// A copy of views (the device's CopyDescriptors): ranges of places, filled from ranges of others.
///
/// # Safety
/// The arguments of CopyDescriptors.
pub unsafe fn copied(n: u32, dest: *const D3D12_CPU_DESCRIPTOR_HANDLE, sizes: *const u32, m: u32, source: *const D3D12_CPU_DESCRIPTOR_HANDLE, counts: *const u32) {
    if !ON.load(Acquire) || !super::flight::on() {
        return;
    }
    let Some(s) = SHADOW.get() else { return };
    let size = |p: *const u32, i: u32| if p.is_null() { 1 } else { *p.add(i as usize) as usize };
    let (mut from, mut within) = (0, 0);
    for d in 0..n {
        let start = (*dest.add(d as usize)).ptr;
        for k in 0..size(sizes, d) {
            while from < m && within >= size(counts, from) {
                (from, within) = (from + 1, 0);
            }
            if from >= m {
                return;
            }
            let at = (*source.add(from as usize)).ptr + s.stride * within;
            within += 1;
            let i = (start + s.stride * k).wrapping_sub(s.cpu) / s.stride;
            if i >= s.count {
                continue;
            }
            FILLED.fetch_add(1, Relaxed);
            let used = s.used[i].swap(0, Relaxed);
            if used != 0 {
                if super::flight::through((used & 0xFFFF_FFFF) as usize, (used >> 32) as u32) {
                    AGAIN.fetch_add(1, Relaxed);
                } else {
                    early(i, (used >> 32) as u32, at);
                }
            }
            s.source[i].store(at as u64, Relaxed);
        }
    }
}
fn early(place: usize, draw: u32, source: usize) {
    use windows::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut stack = [core::ptr::null_mut(); 12];
    // SAFETY: this thread's own stack.
    let n = unsafe { RtlCaptureStackBackTrace(2, &mut stack, None) } as usize;
    let key = stack[2.min(n.saturating_sub(1))] as usize;
    let mut all = EARLY.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() < 64 || all.contains_key(&key) {
        all.entry(key)
            .or_insert_with(|| (0, format!("place {place}, draw {draw}, now draw {}, source {source:X}, stack {:X?}", super::flight::drawn(), stack[..n].iter().map(|p| *p as usize).collect::<Vec<_>>())))
            .0 += 1;
    }
}
pub fn report() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    if let Some(s) = SHADOW.get() {
        let _ = writeln!(out, "heap {:X}: {} places, from {:X} for the GPU; {} filled, {} of them after a draw that was through", s.heap, s.count, s.gpu, FILLED.load(Relaxed), AGAIN.load(Relaxed));
    }
    if let Ok(all) = EARLY.try_lock() {
        let _ = writeln!(out, "places filled before a draw was through with them: {} callers", all.len());
        for (n, first) in all.values() {
            let _ = writeln!(out, "  {n} times: {first}");
        }
    }
    out
}
