//! The books' (ledger.rs) eyes on the device: a fence for every queue our draws are given to, and a word when a command
//! list is freed.

use super::ledger;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12Object, D3D12_FENCE_FLAG_NONE};

struct Queue {
    fence: ID3D12Fence,
    last: u64,
}
static QUEUES: Mutex<Option<HashMap<usize, Queue>>> = Mutex::new(None);

/// Lists were given to a queue (the engine's submission, just made).
///
/// # Safety
/// The submission's own queue and lists.
pub unsafe fn executed(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    if !ledger::any() || lists.is_null() || queue.is_null() {
        return;
    }
    let lists: Vec<usize> = core::slice::from_raw_parts(lists, count as usize).iter().map(|l| *l as usize).collect();
    ledger::books(|b| b.executed(queue as usize, &lists, || signal(queue)));
}
/// The queue's fence, one further; None when it cannot be asked for.
unsafe fn signal(queue: *mut c_void) -> Option<u64> {
    let _own = cvr_host::probe::Internal::new();
    let q = ID3D12CommandQueue::from_raw_borrowed(&queue)?;
    let mut guard = QUEUES.lock().unwrap_or_else(|e| e.into_inner());
    let queues = guard.get_or_insert_with(HashMap::new);
    if !queues.contains_key(&(queue as usize)) {
        let mut device: Option<ID3D12Device> = None;
        q.GetDevice(&mut device).ok()?;
        queues.insert(queue as usize, Queue { fence: device?.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?, last: 0 });
    }
    let known = queues.get_mut(&(queue as usize))?;
    if super::fault(super::FAULT_ENGINE_SIGNAL) || q.Signal(&known.fence, known.last + 1).is_err() {
        return None;
    }
    known.last += 1;
    Some(known.last)
}
/// What the GPU has finished, in every queue.
pub fn poll() {
    let reached: HashMap<usize, u64> = {
        let guard = QUEUES.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: live fences. (A lost device's say u64::MAX, which is no value of ours: nothing of it was completed.)
        guard.iter().flatten().map(|(q, s)| (*q, unsafe { s.fence.GetCompletedValue() })).filter(|(_, v)| *v != u64::MAX).collect()
    };
    ledger::books(|b| b.poll(|q| reached.get(&q).copied().unwrap_or(0)));
}
/// Another device: its queues are not these.
pub fn forget() {
    *QUEUES.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

// ---- a list's own end

static MARKED: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static MARKS: AtomicU64 = AtomicU64::new(0);
const KEY: GUID = GUID::from_u128(0x6d0f2c51_7f0e_4a7c_9d0b_5a1f3c2e8b46);
#[repr(C)]
struct Mark {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    list: usize,
    attached: AtomicBool,
}
unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const NO_INTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    if out.is_null() {
        return HRESULT(0x8000_4003_u32 as i32);
    }
    *out = core::ptr::null_mut();
    if iid.is_null() || *iid != IUnknown::IID {
        return NO_INTERFACE;
    }
    add_ref(this);
    *out = this;
    HRESULT(0)
}
unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    (*this.cast::<Mark>()).refs.fetch_add(1, Relaxed) + 1
}
unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    let left = (*this.cast::<Mark>()).refs.fetch_sub(1, AcqRel) - 1;
    if left == 0 {
        let mark = Box::from_raw(this.cast::<Mark>());
        if let Some(marked) = MARKED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            marked.remove(&mark.list);
        }
        if mark.attached.load(Acquire) {
            ledger::reset(mark.list);
            crate::virtual_geometry::groups::list_reset(mark.list);
        }
    }
    left
}
static VTBL: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: query, AddRef: add_ref, Release: release };
/// The list's address stands for it until it is freed: told by the interface it holds for us.
///
/// # Safety
/// A live command list.
pub unsafe fn mark(list: usize) {
    if !MARKED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(list) {
        return;
    }
    let raw = list as *mut c_void;
    let mark_ptr = Box::into_raw(Box::new(Mark { vtbl: &VTBL, refs: AtomicU32::new(1), list, attached: AtomicBool::new(false) }));
    let mark = IUnknown::from_raw(mark_ptr.cast());
    if ID3D12Object::from_raw_borrowed(&raw).is_some_and(|o| o.SetPrivateDataInterface(&KEY, &mark).is_ok()) {
        (*mark_ptr).attached.store(true, Release);
        MARKS.fetch_add(1, Relaxed);
    }
}
