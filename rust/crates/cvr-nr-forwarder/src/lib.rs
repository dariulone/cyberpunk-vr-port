//! DLSS 5 NEURAL RENDERING'S CALLER: <game>\cyberpunkvrport\nvngx.dll_dlssnr.dll (cargo builds it as
//! nvngx_dlssnr_forwarder.dll; xtask copies it under that name). The port drives NVIDIA's DLSS 5 runtime,
//! nvngx_dlssnr.dll, directly rather than through the driver's NGX core: the core loads a feature only from a signed
//! snippet and only for an application it knows, and asked for feature 18 in this game it answers 0xBAD0000B.
//!
//! The runtime's entry points look up the module that owns their return address and refuse any whose path does not
//! contain "nvngx.dll" (the driver's core is _nvngx.dll), before they read an argument. So the four calls are made from
//! here, a module whose own file name carries that text, and the port reaches them through the exports below. Each call
//! keeps its result for one more instruction (`black_box`): a tail call would be a jump, the runtime would then see the
//! port's own frame as its caller and refuse it.
//!
//! The runtime's ABI as the driver's core calls it (and as OptiScaler's DLSS-NR forwarder, tig3rmast3r/
//! OptiScaler_DLSSNR_VR, drives it): Init_Ext(application id, data path, device, SDK version 0x15, the parameter block),
//! CreateFeature(command list, 18, the parameter block, &handle), EvaluateFeature(command list, handle, the parameter
//! block, null), ReleaseFeature(handle); NGX's results (1 = success, 0xBAD000xx a failure). The parameter block is the
//! core's own capability block, written by the port through its methods (they check no caller).
#![allow(clippy::missing_safety_doc)]
use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

/// NGX's "the feature is not there" (FAIL_FeatureNotSupported), for a call made before the runtime was loaded.
const NOT_LOADED: i32 = 0xBAD0_0001_u32 as i32;
/// The SDK version the runtime is initialised at (the one its driver-side callers pass).
const SDK_VERSION: i32 = 0x15;
/// The feature: DLSS Neural Rendering.
const FEATURE_NR: i32 = 18;

static MODULE: AtomicUsize = AtomicUsize::new(0);
static INIT: AtomicUsize = AtomicUsize::new(0);
static CREATE: AtomicUsize = AtomicUsize::new(0);
static EVALUATE: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static SHUTDOWN1: AtomicUsize = AtomicUsize::new(0);

type InitExt = unsafe extern "C" fn(u64, *const u16, *mut c_void, i32, *mut c_void) -> i32;
type Create = unsafe extern "C" fn(*mut c_void, i32, *mut c_void, *mut *mut c_void) -> i32;
type Evaluate = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32;
type Release = unsafe extern "C" fn(*mut c_void) -> i32;
type Shutdown1 = unsafe extern "C" fn(*mut c_void) -> i32;

/// The runtime from `path` (a NUL-terminated full path), its four entries resolved: 1 when all four are there, 0 when
/// the file would not load, -1 when it loaded without them. Once; a later call answers from the first.
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_load(path: *const u16) -> i32 {
    if MODULE.load(Relaxed) == 0 {
        if path.is_null() {
            return 0;
        }
        // SAFETY: the caller's NUL-terminated path.
        let module = unsafe { LoadLibraryExW(path, core::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return 0;
        }
        // SAFETY: the module just loaded, NUL-terminated names.
        let entry = |name: &[u8]| unsafe { GetProcAddress(module, name.as_ptr()) }.map_or(0, |f| f as usize);
        INIT.store(entry(b"NVSDK_NGX_D3D12_Init_Ext\0"), Relaxed);
        CREATE.store(entry(b"NVSDK_NGX_D3D12_CreateFeature\0"), Relaxed);
        EVALUATE.store(entry(b"NVSDK_NGX_D3D12_EvaluateFeature\0"), Relaxed);
        RELEASE.store(entry(b"NVSDK_NGX_D3D12_ReleaseFeature\0"), Relaxed);
        SHUTDOWN1.store(entry(b"NVSDK_NGX_D3D12_Shutdown1\0"), Relaxed);
        MODULE.store(module as usize, Relaxed);
    }
    let all = [&INIT, &CREATE, &EVALUATE, &RELEASE].iter().all(|f| f.load(Relaxed) != 0);
    if all {
        1
    } else {
        -1
    }
}

/// The runtime initialised on `device` with the core's parameter block, as `application` (its NGX application id) with
/// `data_path` (a NUL-terminated folder it may write to).
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_init(device: *mut c_void, params: *mut c_void, data_path: *const u16, application: u64) -> i32 {
    let f = INIT.load(Relaxed);
    if f == 0 {
        return NOT_LOADED;
    }
    // SAFETY: the runtime's entry of this signature.
    let r = unsafe { core::mem::transmute::<usize, InitExt>(f)(application, data_path, device, SDK_VERSION, params) };
    core::hint::black_box(r)
}

/// A Neural Rendering feature recorded into `list` from the parameter block; its handle into `handle`. The handle's
/// set-up work is in `list`: the handle must outlive that list's execution.
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_create(list: *mut c_void, params: *mut c_void, handle: *mut *mut c_void) -> i32 {
    let f = CREATE.load(Relaxed);
    if f == 0 {
        return NOT_LOADED;
    }
    // SAFETY: as above.
    let r = unsafe { core::mem::transmute::<usize, Create>(f)(list, FEATURE_NR, params, handle) };
    core::hint::black_box(r)
}

/// One evaluation of `handle` recorded into `list`, its inputs and outputs read from the parameter block.
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_evaluate(list: *mut c_void, handle: *mut c_void, params: *mut c_void) -> i32 {
    let f = EVALUATE.load(Relaxed);
    if f == 0 {
        return NOT_LOADED;
    }
    // SAFETY: as above.
    let r = unsafe { core::mem::transmute::<usize, Evaluate>(f)(list, handle, params, core::ptr::null_mut()) };
    core::hint::black_box(r)
}

/// `handle` released (once the GPU is past every list that used it).
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_release(handle: *mut c_void) -> i32 {
    let f = RELEASE.load(Relaxed);
    if f == 0 || handle.is_null() {
        return NOT_LOADED;
    }
    // SAFETY: as above.
    let r = unsafe { core::mem::transmute::<usize, Release>(f)(handle) };
    core::hint::black_box(r)
}

/// Shut down the DLSS 5 runtime on `device` (once every feature and in-flight list have retired).
#[no_mangle]
pub unsafe extern "C" fn cvr_nr_shutdown(device: *mut c_void) -> i32 {
    let f = SHUTDOWN1.load(Relaxed);
    if f == 0 {
        return 1;
    }
    // SAFETY: the runtime's NVSDK_NGX_D3D12_Shutdown1 entry.
    let r = unsafe { core::mem::transmute::<usize, Shutdown1>(f)(device) };
    core::hint::black_box(r)
}
