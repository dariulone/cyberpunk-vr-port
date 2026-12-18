//! FOVEATED DLSS RAY RECONSTRUCTION (`nvngx_dlssd.dll`, NGX feature 13): while `xr_foveated_dlss > 0` and
//! `CyberpunkVR_FoveatedRrEnable != 0`, intercepts per-eye `NVSDK_NGX_D3D12_EvaluateFeature` on `nvngx_dlssd.dll`
//! (both shipped and NGX OTA `.bin` modules) and runs two private RR evaluates — full-resolution centre crop (with
//! sub-frustum `ViewToClipMatrix`) at the game's quality and downsampled periphery (DLAA 1:1 by default, or upscaled
//! when `CyberpunkVR_FoveatedRrPeriphUpscale != 0`) — then composites into the game's eye output (`cvr_gpu::foveated_rr_gpu`).
use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, c_void, CStr};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, Ordering::*};
use std::sync::{Mutex, MutexGuard};

use cvr_gpu::foveated_rr_gpu::{CompositeOpts, Region as GpuRegion, RrGpu, RrSource, RR_INPUT_COUNT};
use cvr_host::fast::FastMap;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use crate::foveated::{self, Region, RrFeatureConfig, RrFeatureRegistry, Settings};
use crate::framegen_inputs::NodePose;

/// Live switch: 1 = enable foveated DLSS Ray Reconstruction when `xr_foveated_dlss > 0` (default), 0 = native RR.
#[no_mangle]
pub static CyberpunkVR_FoveatedRrEnable: AtomicU32 = AtomicU32::new(1);
/// Live switch: 1 = apply sub-frustum `ViewToClipMatrix` to center crop (default), 0 = pass unmodified matrix.
#[no_mangle]
pub static CyberpunkVR_FoveatedRrCropProj: AtomicU32 = AtomicU32::new(1);
/// Live switch: 0 = 1:1 DLAA periphery (default, fastest), 1 = game-quality upscaled periphery.
#[no_mangle]
pub static CyberpunkVR_FoveatedRrPeriphUpscale: AtomicU32 = AtomicU32::new(0);

extern "C" {
    static CyberpunkVR_MainIsRightEye: i32;
    fn GetMenuMode() -> i32;
    fn cvr_cpp_framegen_node_pose(out: *mut NodePose);
}
#[allow(non_snake_case)]
extern "system" {
    fn MH_CreateHook(target: *mut c_void, detour: *mut c_void, original: *mut *mut c_void) -> i32;
    fn MH_EnableHook(target: *mut c_void) -> i32;
    fn MH_RemoveHook(target: *mut c_void) -> i32;
}
const MH_OK: i32 = 0;
const MH_ERROR_MEMORY_ALLOC: i32 = 9;
const MAX_MODULES: usize = 2;
const INSTALL_ATTEMPTS: u32 = 3;
const NGX_FEATURE_RAY_RECONSTRUCTION: u32 = 13;

type Result = u32;
fn success(r: Result) -> bool {
    r & 0xFFF0_0000 != 0xBAD0_0000
}
#[repr(C)]
struct ParamsVtbl {
    set_ptr: unsafe extern "system" fn(*mut Parameters, *const c_char, *mut c_void),
    set_d3d12: unsafe extern "system" fn(*mut Parameters, *const c_char, *mut c_void),
    set_d3d11: unsafe extern "system" fn(*mut Parameters, *const c_char, *mut c_void),
    set_i32: unsafe extern "system" fn(*mut Parameters, *const c_char, i32),
    set_u32: unsafe extern "system" fn(*mut Parameters, *const c_char, u32),
    set_f64: unsafe extern "system" fn(*mut Parameters, *const c_char, f64),
    set_f32: unsafe extern "system" fn(*mut Parameters, *const c_char, f32),
    set_u64: unsafe extern "system" fn(*mut Parameters, *const c_char, u64),
    get_ptr: unsafe extern "system" fn(*const Parameters, *const c_char, *mut *mut c_void) -> Result,
    get_d3d12: unsafe extern "system" fn(*const Parameters, *const c_char, *mut *mut c_void) -> Result,
    get_d3d11: unsafe extern "system" fn(*const Parameters, *const c_char, *mut *mut c_void) -> Result,
    get_i32: unsafe extern "system" fn(*const Parameters, *const c_char, *mut i32) -> Result,
    get_u32: unsafe extern "system" fn(*const Parameters, *const c_char, *mut u32) -> Result,
    get_f64: unsafe extern "system" fn(*const Parameters, *const c_char, *mut f64) -> Result,
    get_f32: unsafe extern "system" fn(*const Parameters, *const c_char, *mut f32) -> Result,
    get_u64: unsafe extern "system" fn(*const Parameters, *const c_char, *mut u64) -> Result,
    reset: unsafe extern "system" fn(*mut Parameters),
}
#[repr(C)]
struct Parameters {
    vtbl: *const ParamsVtbl,
}
fn vt(p: *const Parameters) -> &'static ParamsVtbl {
    // SAFETY: live NGX parameter object.
    unsafe { &*(*p).vtbl }
}
unsafe fn read_ptr(p: *const Parameters, name: &CStr) -> *mut c_void {
    let mut v = core::ptr::null_mut();
    if !p.is_null() && success(unsafe { (vt(p).get_ptr)(p, name.as_ptr(), &mut v) }) {
        v
    } else {
        core::ptr::null_mut()
    }
}
unsafe fn read_resource(p: *const Parameters, name: &CStr) -> *mut c_void {
    let mut v = core::ptr::null_mut();
    if !p.is_null() && success(unsafe { (vt(p).get_d3d12)(p, name.as_ptr(), &mut v) }) {
        v
    } else {
        core::ptr::null_mut()
    }
}
unsafe fn read_f32(p: *const Parameters, name: &CStr, fallback: f32) -> f32 {
    let mut v = 0.0f32;
    if !p.is_null() && success(unsafe { (vt(p).get_f32)(p, name.as_ptr(), &mut v) }) {
        v
    } else {
        fallback
    }
}
unsafe fn integer(p: *const Parameters, name: &CStr, fallback: u32) -> u32 {
    if p.is_null() {
        return fallback;
    }
    let mut u = 0u32;
    if success(unsafe { (vt(p).get_u32)(p, name.as_ptr(), &mut u) }) {
        return u;
    }
    let mut s = 0i32;
    if success(unsafe { (vt(p).get_i32)(p, name.as_ptr(), &mut s) }) {
        s as u32
    } else {
        fallback
    }
}
unsafe fn signed(p: *const Parameters, name: &CStr, fallback: i32) -> i32 {
    if p.is_null() {
        return fallback;
    }
    let mut s = 0i32;
    if success(unsafe { (vt(p).get_i32)(p, name.as_ptr(), &mut s) }) {
        return s;
    }
    let mut u = 0u32;
    if success(unsafe { (vt(p).get_u32)(p, name.as_ptr(), &mut u) }) {
        u as i32
    } else {
        fallback
    }
}

#[derive(Clone, Copy)]
enum Value {
    U(u32),
    I(i32),
    F(f32),
    R(*mut c_void),
    P(*mut c_void),
}
struct Override {
    p: *mut Parameters,
    entries: Vec<(&'static CStr, Value)>,
}
impl Override {
    fn new(p: *mut Parameters) -> Self {
        Override {
            p,
            entries: Vec::with_capacity(48),
        }
    }
    fn remember_opt(&mut self, name: &'static CStr, now: impl FnOnce() -> Option<Value>) {
        if !self.entries.iter().any(|(n, _)| *n == name) {
            if let Some(v) = now() {
                self.entries.push((name, v));
            }
        }
    }
    unsafe fn set_u32(&mut self, name: &'static CStr, value: u32, restore_if_absent: Option<u32>) {
        let p = self.p;
        unsafe {
            self.remember_opt(name, || {
                let mut u = 0u32;
                if success((vt(p).get_u32)(p, name.as_ptr(), &mut u)) {
                    return Some(Value::U(u));
                }
                let mut s = 0i32;
                if success((vt(p).get_i32)(p, name.as_ptr(), &mut s)) {
                    return Some(Value::I(s));
                }
                restore_if_absent.map(Value::U)
            });
            (vt(p).set_u32)(p, name.as_ptr(), value);
        }
    }
    unsafe fn set_i32(&mut self, name: &'static CStr, value: i32, restore_if_absent: Option<i32>) {
        let p = self.p;
        unsafe {
            self.remember_opt(name, || {
                let mut s = 0i32;
                if success((vt(p).get_i32)(p, name.as_ptr(), &mut s)) {
                    return Some(Value::I(s));
                }
                let mut u = 0u32;
                if success((vt(p).get_u32)(p, name.as_ptr(), &mut u)) {
                    return Some(Value::U(u));
                }
                restore_if_absent.map(Value::I)
            });
            (vt(p).set_i32)(p, name.as_ptr(), value);
        }
    }
    unsafe fn set_f32(&mut self, name: &'static CStr, value: f32, restore_if_absent: f32) {
        let p = self.p;
        unsafe {
            self.remember_opt(name, || {
                let mut f = 0.0f32;
                if success((vt(p).get_f32)(p, name.as_ptr(), &mut f)) {
                    Some(Value::F(f))
                } else {
                    Some(Value::F(restore_if_absent))
                }
            });
            (vt(p).set_f32)(p, name.as_ptr(), value);
        }
    }
    unsafe fn set_resource(&mut self, name: &'static CStr, value: *mut c_void) {
        let p = self.p;
        unsafe {
            self.remember_opt(name, || Some(Value::R(read_resource(p, name))));
            (vt(p).set_d3d12)(p, name.as_ptr(), value);
        }
    }
    unsafe fn set_ptr(&mut self, name: &'static CStr, value: *mut c_void) {
        let p = self.p;
        unsafe {
            self.remember_opt(name, || Some(Value::P(read_ptr(p, name))));
            (vt(p).set_ptr)(p, name.as_ptr(), value);
        }
    }
}
impl Drop for Override {
    fn drop(&mut self) {
        let p = self.p;
        for (name, value) in self.entries.iter().rev() {
            unsafe {
                match *value {
                    Value::U(v) => (vt(p).set_u32)(p, name.as_ptr(), v),
                    Value::I(v) => (vt(p).set_i32)(p, name.as_ptr(), v),
                    Value::F(v) => (vt(p).set_f32)(p, name.as_ptr(), v),
                    Value::R(v) => (vt(p).set_d3d12)(p, name.as_ptr(), v),
                    Value::P(v) => (vt(p).set_ptr)(p, name.as_ptr(), v),
                }
            }
        }
    }
}

type CreateFn = unsafe extern "system" fn(*mut c_void, u32, *mut Parameters, *mut *mut c_void) -> Result;
type EvaluateFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Parameters, *mut c_void) -> Result;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> Result;

const RR_PRESETS: [&CStr; 6] = [
    c"RayReconstruction.Hint.Render.Preset.DLAA",
    c"RayReconstruction.Hint.Render.Preset.Quality",
    c"RayReconstruction.Hint.Render.Preset.Balanced",
    c"RayReconstruction.Hint.Render.Preset.Performance",
    c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
    c"RayReconstruction.Hint.Render.Preset.UltraQuality",
];

const RR_HANDLED_INPUTS: [(&CStr, &CStr, &CStr); RR_INPUT_COUNT] = [
    (c"Color", c"DLSS.Input.Color.Subrect.Base.X", c"DLSS.Input.Color.Subrect.Base.Y"),
    (c"Depth", c"DLSS.Input.Depth.Subrect.Base.X", c"DLSS.Input.Depth.Subrect.Base.Y"),
    (c"MotionVectors", c"DLSS.Input.MV.Subrect.Base.X", c"DLSS.Input.MV.Subrect.Base.Y"),
    (c"DLSS.Input.DiffuseAlbedo", c"DLSS.Input.DiffuseAlbedo.Subrect.Base.X", c"DLSS.Input.DiffuseAlbedo.Subrect.Base.Y"),
    (c"DLSS.Input.SpecularAlbedo", c"DLSS.Input.SpecularAlbedo.Subrect.Base.X", c"DLSS.Input.SpecularAlbedo.Subrect.Base.Y"),
    (c"GBuffer.Normals", c"DLSS.Input.Normals.Subrect.Base.X", c"DLSS.Input.Normals.Subrect.Base.Y"),
    (c"DLSSD.SpecularHitDistance", c"DLSSD.SpecularHitDistance.Subrect.Base.X", c"DLSSD.SpecularHitDistance.Subrect.Base.Y"),
    (c"DLSS.Input.Bias.Current.Color.Mask", c"DLSS.Input.Bias.Current.Color.Subrect.Base.X", c"DLSS.Input.Bias.Current.Color.Subrect.Base.Y"),
    (c"DLSSD.ColorBeforeParticles", c"DLSSD.ColorBeforeParticles.Subrect.Base.X", c"DLSSD.ColorBeforeParticles.Subrect.Base.Y"),
    (
        c"DLSSD.ScreenSpaceSubsurfaceScatteringGuide",
        c"DLSSD.ScreenSpaceSubsurfaceScatteringGuide.Subrect.Base.X",
        c"DLSSD.ScreenSpaceSubsurfaceScatteringGuide.Subrect.Base.Y",
    ),
    (
        c"DLSSD.ScreenSpaceRefractionGuide",
        c"DLSSD.ScreenSpaceRefractionGuide.Subrect.Base.X",
        c"DLSSD.ScreenSpaceRefractionGuide.Subrect.Base.Y",
    ),
    (
        c"DLSSD.ColorAfterParticles",
        c"DLSSD.ColorAfterParticles.Subrect.Base.X",
        c"DLSSD.ColorAfterParticles.Subrect.Base.Y",
    ),
];

const RR_UNHANDLED_INPUTS: [(&str, &CStr); 36] = [
    ("Roughness", c"GBuffer.Roughness"),
    ("DiffuseHitDistance", c"DLSSD.DiffuseHitDistance"),
    ("RayTracingHitDistance", c"RayTracingHitDistance"),
    ("SpecularRayDirHitDist", c"DLSSD.SpecularRayDirectionHitDistance"),
    ("DiffuseRayDirHitDist", c"DLSSD.DiffuseRayDirectionHitDistance"),
    ("DiffuseRayDirection", c"DLSSD.DiffuseRayDirection"),
    ("SpecularRayDirection", c"DLSSD.SpecularRayDirection"),
    ("TransparencyLayer", c"DLSS.TransparencyLayer"),
    ("TransparencyLayerOpacity", c"DLSS.TransparencyLayerOpacity"),
    ("TransparencyLayerMvecs", c"DLSS.TransparencyLayerMvecs"),
    ("ColorBeforeTransparency", c"DLSSD.ColorBeforeTransparency"),
    ("ColorAfterTransparency", c"DLSSD.ColorAfterTransparency"),
    ("ColorBeforeFog", c"DLSSD.ColorBeforeFog"),
    ("ColorAfterFog", c"DLSSD.ColorAfterFog"),
    ("ColorBeforeDoF", c"DLSSD.ColorBeforeDepthOfField"),
    ("ColorAfterDoF", c"DLSSD.ColorAfterDepthOfField"),
    ("DepthOfFieldGuide", c"DLSSD.DepthOfFieldGuide"),
    ("ColorBeforeSss", c"DLSSD.ColorBeforeScreenSpaceSubsurfaceScattering"),
    ("ColorAfterSss", c"DLSSD.ColorAfterScreenSpaceSubsurfaceScattering"),
    ("ColorBeforeRefraction", c"DLSSD.ColorBeforeScreenSpaceRefraction"),
    ("ColorAfterRefraction", c"DLSSD.ColorAfterScreenSpaceRefraction"),
    ("SpecularMvec", c"GBuffer.SpecularMvec"),
    ("MotionVectorsReflection", c"MotionVectorsReflection"),
    ("MotionVectors3D", c"MotionVectors3D"),
    ("PositionViewSpace", c"Position.ViewSpace"),
    ("DepthHighRes", c"DepthHighRes"),
    ("ReflectedAlbedo", c"DLSSD.ReflectedAlbedo"),
    ("Emissive", c"GBuffer.Emissive"),
    ("DisocclusionMask", c"DLSS.DisocclusionMask"),
    ("ResponsivityMask", c"DLSSD.ResponsivityMask"),
    ("DlssResponsivityMask", c"DLSS.ResponsivityMask"),
    ("TransparencyMask", c"TransparencyMask"),
    ("IsParticleMask", c"IsParticleMask"),
    ("AnimatedTextureMask", c"AnimatedTextureMask"),
    ("Alpha", c"DLSSD.Alpha"),
    ("OutputAlpha", c"DLSSD.OutputAlpha"),
];

// ---- COM lifetime & GPU timestamp queries (identical pattern to foveated_dlss.rs) -------------------------------

/// Serializes all `NVSDK_NGX_D3D12_{Create,Evaluate,Release}Feature` calls across render & Present threads so
/// `nvngx_dlssd.dll` never suffers concurrent heap/handle corruption during fast travel or settings rebuilds.
/// Lock order is strictly `CORE -> NGX_LOCK` (never acquire `CORE` while holding `NGX_LOCK`).
static NGX_LOCK: Mutex<()> = Mutex::new(());
static PRESENT_SEQ: AtomicU64 = AtomicU64::new(0);
static RETIRED: Mutex<Vec<(usize, usize, u64, u64)>> = Mutex::new(Vec::new());
static HAS_RETIRED: AtomicBool = AtomicBool::new(false);
static HAS_VIEWS: AtomicBool = AtomicBool::new(false);
static RR_ACTIVE_SEEN: AtomicBool = AtomicBool::new(false);
static EYE_READY: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
const ZERO_COPY_FAULT_LIMIT: u32 = 3;
static ZERO_COPY_FAULTS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

pub fn note_rr_active() {
    RR_ACTIVE_SEEN.store(true, Ordering::Release);
}

struct State {
    /// The engine render-target generation it was built against (device_creation).
    target_generation: u64,
    gpu: RrGpu,
    device_raw: usize,
    handles: [*mut c_void; 2],
    release: Option<ReleaseFn>,
    original: usize,
    render_w: u32,
    render_h: u32,
    output_w: u32,
    output_h: u32,
    config: RrFeatureConfig,
    input_formats: [DXGI_FORMAT; RR_INPUT_COUNT],
    output_format: DXGI_FORMAT,
    periph_upscale: bool,
    settings: Settings,
    center_region: Region,
    effective_offset: [f32; 2],
    evaluations: u64,
    resets: u64,
    first: bool,
}
impl Drop for State {
    fn drop(&mut self) {
        // Defer NGX releases for >= 1000 ms AND >= 12 Present frames (mirroring foveated_dlss.rs) so the GPU has
        // finished every in-flight command list before ReleaseFeature runs under NGX_LOCK.
        if let Some(release) = self.release {
            let now = now_ms();
            let present = PRESENT_SEQ.load(SeqCst);
            let mut r = RETIRED.lock().unwrap_or_else(|p| p.into_inner());
            let mut added = false;
            for h in self.handles {
                if !h.is_null() {
                    r.push((release as usize, h as usize, now, present));
                    added = true;
                }
            }
            if added {
                HAS_RETIRED.store(true, Ordering::Release);
            }
        }
    }
}

/// Reusable timestamp query heap + readback buffer so 3 Hz sampling never hits WDDM alloc/free.
struct TimerSlot {
    device_raw: usize,
    device: ID3D12Device,
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    in_use: AtomicBool,
}
// SAFETY: free-threaded D3D12 objects; only one in-flight Timed owns a slot at a time via `in_use`.
unsafe impl Send for TimerSlot {}
unsafe impl Sync for TimerSlot {}

const TIMER_POOL_SIZE: usize = 4;
static TIMER_POOL: Mutex<Vec<std::sync::Arc<TimerSlot>>> = Mutex::new(Vec::new());

struct Timed {
    slot: std::sync::Arc<TimerSlot>,
    native: bool,
    frequency: AtomicU64,
}
impl Drop for Timed {
    fn drop(&mut self) {
        let frequency = self.frequency.load(SeqCst);
        if frequency != 0 && unsafe { self.slot.device.GetDeviceRemovedReason() }.is_ok() {
            let mut p = core::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: 32 };
            if unsafe { self.slot.readback.Map(0, Some(&range), Some(&mut p)) }.is_ok() && !p.is_null() {
                let t = unsafe { core::slice::from_raw_parts(p as *const u64, 4) };
                let ms = |a: u64, b: u64| -> Option<f32> {
                    (b >= a && b - a < frequency).then(|| ((b - a) as f64 * 1000.0 / frequency as f64) as f32)
                };
                if self.native {
                    if let Some(n) = ms(t[0], t[1]) {
                        STATS.lock().unwrap_or_else(|p| p.into_inner()).native_ms = n;
                    }
                } else if let (Some(periph), Some(center), Some(_comp), Some(total)) =
                    (ms(t[0], t[1]), ms(t[1], t[2]), ms(t[2], t[3]), ms(t[0], t[3]))
                {
                    let mut s = STATS.lock().unwrap_or_else(|p| p.into_inner());
                    s.peripheral_ms = periph;
                    s.foveated_ms = center;
                    s.total_ms = total;
                }
                let none = D3D12_RANGE::default();
                unsafe { self.slot.readback.Unmap(0, Some(&none)) };
            }
        }
        self.slot.in_use.store(false, Release);
    }
}

enum Payload {
    State(UnsafeCell<State>),
    Timed(Timed),
}
#[repr(C)]
struct Owned {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    payload: Payload,
}
unsafe extern "system" fn qi(this: *mut c_void, id: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return HRESULT(-2147467261);
    }
    unsafe { *out = core::ptr::null_mut() };
    if !id.is_null() && unsafe { *id == IUnknown::IID } {
        unsafe { *out = this };
        unsafe { add_ref(this) };
        HRESULT(0)
    } else {
        HRESULT(-2147467262)
    }
}
unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    unsafe { (*(this as *const Owned)).refs.fetch_add(1, SeqCst) + 1 }
}
unsafe extern "system" fn release_com(this: *mut c_void) -> u32 {
    let n = unsafe { (*(this as *const Owned)).refs.fetch_sub(1, SeqCst) - 1 };
    if n == 0 {
        drop(unsafe { Box::from_raw(this as *mut Owned) });
    }
    n
}
static OWNED_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: qi,
    AddRef: add_ref,
    Release: release_com,
};
struct Ref(*mut Owned);
unsafe impl Send for Ref {}
impl Ref {
    fn new(payload: Payload) -> Self {
        Ref(Box::into_raw(Box::new(Owned {
            vtbl: &OWNED_VTBL,
            refs: AtomicU32::new(1),
            payload,
        })))
    }
    fn as_raw(&self) -> *mut c_void {
        self.0 as *mut c_void
    }
    unsafe fn state(&self) -> &mut State {
        match unsafe { &(*self.0).payload } {
            Payload::State(c) => unsafe { &mut *c.get() },
            _ => unreachable!(),
        }
    }
    fn timed(&self) -> &Timed {
        match unsafe { &(*self.0).payload } {
            Payload::Timed(t) => t,
            _ => unreachable!(),
        }
    }
}
impl Clone for Ref {
    fn clone(&self) -> Self {
        unsafe { add_ref(self.0 as *mut c_void) };
        Ref(self.0)
    }
}
impl Drop for Ref {
    fn drop(&mut self) {
        unsafe { release_com(self.0 as *mut c_void) };
    }
}

fn keep(list: &ID3D12GraphicsCommandList, item: &Ref) -> bool {
    cvr_gpu::command_resources::keep(list, &[item.as_raw()])
}

static TIMINGS: Mutex<Option<FastMap<usize, Vec<Ref>>>> = Mutex::new(None);
static HAS_TIMINGS: AtomicU32 = AtomicU32::new(0);
fn start_timer(list: &ID3D12GraphicsCommandList, native: bool) -> Option<Ref> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if COUNT.fetch_add(1, SeqCst) % 30 != 0 || (native && ACTIVE.load(SeqCst) == 0) {
        return None;
    }
    let mut device: Option<ID3D12Device> = None;
    unsafe { list.GetDevice(&mut device) }.ok()?;
    let device = device?;
    let device_raw = device.as_raw() as usize;
    let slot = {
        let mut pool = TIMER_POOL.lock().unwrap_or_else(|p| p.into_inner());
        if pool.first().is_some_and(|s| s.device_raw != device_raw) {
            pool.clear();
        }
        if let Some(existing) = pool
            .iter()
            .find(|s| s.in_use.compare_exchange(false, true, Ordering::AcqRel, Relaxed).is_ok())
        {
            existing.clone()
        } else if pool.len() < TIMER_POOL_SIZE {
            let mut heap: Option<ID3D12QueryHeap> = None;
            let desc = D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 4,
                NodeMask: 0,
            };
            unsafe { device.CreateQueryHeap(&desc, &mut heap) }.ok()?;
            let heap = heap?;
            let mut readback: Option<ID3D12Resource> = None;
            let props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let buf = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 32,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &buf, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback)
            }
            .ok()?;
            let s = std::sync::Arc::new(TimerSlot {
                device_raw,
                device,
                heap,
                readback: readback?,
                in_use: AtomicBool::new(true),
            });
            pool.push(s.clone());
            s
        } else {
            return None;
        }
    };
    let r = Ref::new(Payload::Timed(Timed {
        slot,
        native,
        frequency: AtomicU64::new(0),
    }));
    if !keep(list, &r) {
        return None;
    }
    unsafe { list.EndQuery(&r.timed().slot.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
    Some(r)
}
fn stamp(list: &ID3D12GraphicsCommandList, t: &Option<Ref>, index: u32) {
    if let Some(t) = t {
        unsafe { list.EndQuery(&t.timed().slot.heap, D3D12_QUERY_TYPE_TIMESTAMP, index) };
    }
}
fn finish_timer(list: &ID3D12GraphicsCommandList, t: Option<Ref>, count: u32) {
    let Some(t) = t else { return };
    let timed = t.timed();
    unsafe {
        list.ResolveQueryData(&timed.slot.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count, &timed.slot.readback, 0);
    }
    let mut map = TIMINGS.lock().unwrap_or_else(|p| p.into_inner());
    let m = map.get_or_insert_with(Default::default);
    m.entry(list.as_raw() as usize).or_default().push(t);
    HAS_TIMINGS.store(m.len() as u32, Ordering::Release);
}

// ---- Core state & telemetry snapshot ---------------------------------------------------------------------------

#[derive(Default)]
struct Core {
    game_features: RrFeatureRegistry,
    views: [Option<Ref>; 2],
    native_reset: [bool; 2],
    view_calls: [u64; 2],
}
#[derive(Clone, Default)]
struct Stats {
    native_ms: f32,
    foveated_ms: f32,
    peripheral_ms: f32,
    total_ms: f32,
    message: String,
}

static CORE: Mutex<Option<Core>> = Mutex::new(None);
static STATS: Mutex<Stats> = Mutex::new(Stats {
    native_ms: 0.0,
    foveated_ms: 0.0,
    peripheral_ms: 0.0,
    total_ms: 0.0,
    message: String::new(),
});
static INSTALLED: AtomicBool = AtomicBool::new(false);
static NEXT_INSTALL: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static LAST_CALL: AtomicU64 = AtomicU64::new(0);
static LAST_ACTIVE_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_MSG_PTR: AtomicUsize = AtomicUsize::new(0);
static UNHANDLED_LOGGED: AtomicBool = AtomicBool::new(false);
static SLOT_MODULE: [AtomicUsize; MAX_MODULES] = [const { AtomicUsize::new(0) }; MAX_MODULES];
static SLOT_ATTEMPT: [AtomicU32; MAX_MODULES] = [const { AtomicU32::new(0) }; MAX_MODULES];
static SLOT_INSTALLED: [AtomicBool; MAX_MODULES] = [const { AtomicBool::new(false) }; MAX_MODULES];
static ORIGINAL_CREATE: [AtomicUsize; MAX_MODULES] = [const { AtomicUsize::new(0) }; MAX_MODULES];
static ORIGINAL_RELEASE: [AtomicUsize; MAX_MODULES] = [const { AtomicUsize::new(0) }; MAX_MODULES];
/// NGX's own ReleaseFeature export per slot: the module check before a deferred release looks at it, never at the
/// hook's trampoline (MinHook's executable memory belongs to no module, so the check on it always failed and every
/// retired private feature was leaked with its VRAM).
static RELEASE_EXPORT: [AtomicUsize; MAX_MODULES] = [const { AtomicUsize::new(0) }; MAX_MODULES];
/// 1: the private features are rebuilt once the engine has rebuilt its render targets (a settings apply); 0: off.
#[no_mangle]
pub static CyberpunkVR_FoveatedRebuildOnTargets: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
/// 1: retired private features are released (the module check on NGX's export); 0: as upstream (never). Live, dev.
#[no_mangle]
pub static CyberpunkVR_FoveatedReleaseFix: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
fn release_module_address(release: usize) -> usize {
    if CyberpunkVR_FoveatedReleaseFix.load(SeqCst) == 0 {
        return release;
    }
    for s in 0..MAX_MODULES {
        if release != 0 && ORIGINAL_RELEASE[s].load(SeqCst) == release {
            let export = RELEASE_EXPORT[s].load(SeqCst);
            if export != 0 {
                return export;
            }
        }
    }
    release
}
/// Per route: [original_evaluate, original_create, release_fn, target_addr].
static ROUTES: [[AtomicUsize; 4]; MAX_MODULES * 2] = [const { [const { AtomicUsize::new(0) }; 4] }; MAX_MODULES * 2];

thread_local! {
    static INTERNAL: Cell<bool> = const { Cell::new(false) };
    /// Explicit TLS scope set by `engine_stereo_dlss` ONLY while an eye evaluates zero-copy on raw SBS resources.
    static ZERO_COPY_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Set by `process()` when zero-copy handled the call (prevents silent pass-through on unhooked NGX).
    static ZERO_COPY_HANDLED: Cell<bool> = const { Cell::new(false) };
    /// Set by `process()` when zero-copy needs `engine_stereo_dlss` to retry with copies this frame.
    static ZERO_COPY_RETRY: Cell<bool> = const { Cell::new(false) };
}

fn in_flat_menu() -> bool {
    unsafe { GetMenuMode() != 0 && !crate::menu_lobby::cvr_menu_lobby_world_shown() }
}

pub fn zero_copy_ready(eye: usize) -> bool {
    eye < 2
        && INSTALLED.load(Acquire)
        && EYE_READY[eye].load(Acquire)
        && ZERO_COPY_FAULTS[eye].load(Acquire) < ZERO_COPY_FAULT_LIMIT
        && CyberpunkVR_FoveatedRrEnable.load(Relaxed) != 0
        && foveated::enabled(foveated::cvr_foveated_get_applied_settings())
        && !in_flat_menu()
}
pub fn begin_zero_copy_eval() {
    ZERO_COPY_ACTIVE.with(|c| c.set(true));
    ZERO_COPY_HANDLED.with(|c| c.set(false));
    ZERO_COPY_RETRY.with(|c| c.set(false));
}
pub fn end_zero_copy_eval() -> (bool, bool) {
    ZERO_COPY_ACTIVE.with(|c| c.set(false));
    let handled = ZERO_COPY_HANDLED.with(|c| c.replace(false));
    let retry = ZERO_COPY_RETRY.with(|c| c.replace(false));
    (handled, retry)
}
pub fn fault_zero_copy(eye: usize) {
    if eye < 2 {
        EYE_READY[eye].store(false, Release);
        let faults = ZERO_COPY_FAULTS[eye].fetch_add(1, AcqRel).saturating_add(1);
        if faults == ZERO_COPY_FAULT_LIMIT {
            log(&format!(
                "[foveated-rr] eye {eye} zero-copy faulted {faults}x consecutively; falling back to per-eye copies until rebuild\n"
            ));
        }
    }
}
struct Recursion(bool);
impl Recursion {
    fn new() -> Self {
        let prev = INTERNAL.with(|c| c.replace(true));
        Recursion(prev)
    }
}
impl Drop for Recursion {
    fn drop(&mut self) {
        INTERNAL.with(|c| c.set(self.0));
    }
}

fn core_lock() -> MutexGuard<'static, Option<Core>> {
    CORE.lock().unwrap_or_else(|p| p.into_inner())
}
fn now_ms() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
fn log(text: &str) {
    cvr_host::log::write(text);
}
fn set_message(text: &'static str) {
    let ptr = text.as_ptr() as usize;
    if LAST_MSG_PTR.load(Relaxed) == ptr {
        return;
    }
    let mut s = STATS.lock().unwrap_or_else(|p| p.into_inner());
    s.message.clear();
    s.message.push_str(text);
    LAST_MSG_PTR.store(ptr, Release);
}

/// True when foveated DLSS Ray Reconstruction has actively processed a frame within the last 2 seconds.
pub fn is_foveating() -> bool {
    let last = LAST_ACTIVE_TICK.load(Relaxed);
    last != 0
        && now_ms().wrapping_sub(last) < 2000
        && CyberpunkVR_FoveatedRrEnable.load(Relaxed) != 0
        && foveated::enabled(foveated::cvr_foveated_get_applied_settings())
}
fn node_pose() -> NodePose {
    let mut p = NodePose::default();
    unsafe { cvr_cpp_framegen_node_pose(&mut p) };
    p
}
fn dimension(v: f32) -> u32 {
    if v.is_finite() && v > 0.0 {
        (v.round() as u32).max(32)
    } else {
        32
    }
}
fn gpu_region(r: Region) -> GpuRegion {
    GpuRegion {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
        input_w: r.input_w,
        input_h: r.input_h,
        source_x: r.source_x,
        source_y: r.source_y,
    }
}
unsafe fn texture_bounds(p: *mut c_void, x: u32, y: u32, w: u32, h: u32) -> Option<DXGI_FORMAT> {
    let r = unsafe { ID3D12Resource::from_raw_borrowed(&p) }?;
    let d = unsafe { r.GetDesc() };
    if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1
        && d.SampleDesc.Count == 1
        && u64::from(x) + u64::from(w) <= d.Width
        && u64::from(y) + u64::from(h) <= u64::from(d.Height)
    {
        Some(d.Format)
    } else {
        None
    }
}

unsafe fn read_rr_source(
    p: *const Parameters,
    out: &mut RrSource,
    output_origin: &mut [u32; 2],
    in_fmts: &mut [DXGI_FORMAT; RR_INPUT_COUNT],
    out_fmt: &mut DXGI_FORMAT,
    cfg: &mut RrFeatureConfig,
) -> bool {
    if p.is_null() {
        return false;
    }
    unsafe {
        // Reject if any unhandled render-sized RR guide buffer is bound (never silently mix full + cropped inputs).
        let mut unhandled = Vec::new();
        for &(name, key) in &RR_UNHANDLED_INPUTS {
            let extra = read_resource(p, key);
            if !extra.is_null() {
                if !UNHANDLED_LOGGED.load(Relaxed) {
                    let info = ID3D12Resource::from_raw_borrowed(&extra).map(|r| {
                        let d = r.GetDesc();
                        format!("{}x{} fmt={}", d.Width, d.Height, d.Format.0)
                    });
                    unhandled.push(format!("{name}={extra:p}({})", info.as_deref().unwrap_or("?")));
                } else {
                    return false;
                }
            }
        }
        if !unhandled.is_empty() {
            if !UNHANDLED_LOGGED.swap(true, Relaxed) {
                log(&format!(
                    "[foveated-rr] unhandled non-null RR inputs: {}; falling back to native RR\n",
                    unhandled.join(", ")
                ));
            }
            return false;
        }
        let mut inputs = [core::ptr::null_mut(); RR_INPUT_COUNT];
        let mut sub_xy = [[0u32; 2]; RR_INPUT_COUNT];
        for i in 0..RR_INPUT_COUNT {
            inputs[i] = read_resource(p, RR_HANDLED_INPUTS[i].0);
            sub_xy[i][0] = integer(p, RR_HANDLED_INPUTS[i].1, 0);
            sub_xy[i][1] = integer(p, RR_HANDLED_INPUTS[i].2, 0);
        }
        let output = read_resource(p, c"Output");
        let render_w = integer(p, c"DLSS.Render.Subrect.Dimensions.Width", integer(p, c"Width", 0));
        let render_h = integer(p, c"DLSS.Render.Subrect.Dimensions.Height", integer(p, c"Height", 0));
        let output_w = integer(p, c"OutWidth", 0);
        let output_h = integer(p, c"OutHeight", 0);
        let flags = integer(p, c"DLSS.Feature.Create.Flags", 0);
        let quality = integer(p, c"PerfQualityValue", 0);
        let low_motion = flags & 2 != 0;
        let inverted = flags & 8 != 0;
        let mv_sx = read_f32(p, c"MV.Scale.X", 1.0);
        let mv_sy = read_f32(p, c"MV.Scale.Y", 1.0);
        output_origin[0] = integer(p, c"DLSS.Output.Subrect.Base.X", 0);
        output_origin[1] = integer(p, c"DLSS.Output.Subrect.Base.Y", 0);
        if let Some(areas) = crate::engine_stereo_dlss::evaluating_areas() {
            let fill = |xy: &mut [u32; 2], a: crate::neural_render::EyeArea| {
                if *xy == [0, 0] && (a.left != 0 || a.top != 0) {
                    *xy = [a.left, a.top];
                }
            };
            fill(output_origin, areas.output);
            fill(&mut sub_xy[0], areas.color);
            fill(&mut sub_xy[1], areas.depth);
            fill(&mut sub_xy[2], areas.motion);
            if areas.color.left != 0 || areas.color.top != 0 {
                for i in 3..RR_INPUT_COUNT {
                    if !inputs[i].is_null()
                        && sub_xy[i] == [0, 0]
                        && texture_bounds(inputs[i], areas.color.left, areas.color.top, render_w, render_h).is_some()
                    {
                        sub_xy[i] = [areas.color.left, areas.color.top];
                    }
                }
            }
        }

        if render_w < 64
            || render_h < 64
            || render_w > 16384
            || render_h > 16384
            || output_w < render_w
            || output_h < render_h
            || output_w > 16384
            || output_h > 16384
            || !mv_sx.is_finite()
            || !mv_sy.is_finite()
        {
            return false;
        }
        let Some(ofmt) = texture_bounds(output, output_origin[0], output_origin[1], output_w, output_h) else {
            return false;
        };
        let out_uav = ID3D12Resource::from_raw_borrowed(&output)
            .is_some_and(|o| o.GetDesc().Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        if !out_uav || cvr_gpu::foveated_rr_gpu::uav_view_format(ofmt).is_none() {
            return false;
        }
        *out_fmt = cvr_gpu::foveated_rr_gpu::uav_format(ofmt, ofmt);

        for i in 0..RR_INPUT_COUNT {
            if inputs[i].is_null() {
                if i < 3 {
                    return false;
                }
                in_fmts[i] = DXGI_FORMAT(0);
                continue;
            }
            let (ew, eh) = if i == 2 && !low_motion {
                (output_w, output_h)
            } else {
                (render_w, render_h)
            };
            let Some(fmt) = texture_bounds(inputs[i], sub_xy[i][0], sub_xy[i][1], ew, eh) else {
                return false;
            };
            if !cvr_gpu::foveated_rr_gpu::valid_input_format(fmt, i == 1) {
                return false;
            }
            in_fmts[i] = cvr_gpu::foveated_rr_gpu::uav_format_for_slot(fmt, i == 1, fmt);
        }

        *out = RrSource {
            inputs,
            sub_xy,
            output,
            render_w,
            render_h,
            output_w,
            output_h,
            motion_scale_x: mv_sx,
            motion_scale_y: mv_sy,
            low_motion,
            inverted,
        };
        cfg.output_w = output_w;
        cfg.output_h = output_h;
        cfg.flags = flags;
        cfg.quality = quality;
        cfg.denoise_mode = signed(p, c"DLSS.Denoise.Mode", 1);
        cfg.roughness_mode = signed(p, c"DLSS.Roughness.Mode", 1);
        cfg.use_hw_depth = signed(p, c"DLSS.Use.HW.Depth", 1);
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn create_state(
    list: &ID3D12GraphicsCommandList,
    src: &RrSource,
    in_fmts: [DXGI_FORMAT; RR_INPUT_COUNT],
    out_fmt: DXGI_FORMAT,
    settings: Settings,
    center_region: Region,
    effective_offset: [f32; 2],
    original: usize,
    config: &RrFeatureConfig,
    periph_upscale: bool,
    release: Option<ReleaseFn>,
) -> Option<Ref> {
    let mut device: Option<ID3D12Device> = None;
    unsafe { list.GetDevice(&mut device) }.ok()?;
    let device = device?;
    let device_raw = device.as_raw() as usize;
    let center = gpu_region(center_region);
    let scale = foveated::rr_peripheral_scale(settings.mode);
    let mut peripheral = GpuRegion::default();
    peripheral.input_w = dimension(src.render_w as f32 * scale);
    peripheral.input_h = dimension(src.render_h as f32 * scale);
    if periph_upscale {
        peripheral.width = dimension(src.output_w as f32 * scale);
        peripheral.height = dimension(src.output_h as f32 * scale);
    } else {
        peripheral.width = peripheral.input_w;
        peripheral.height = peripheral.input_h;
    }
    let gpu = RrGpu::default();
    if !gpu.initialize(&device, center, peripheral, in_fmts, out_fmt) {
        return None;
    }
    log(&format!(
        "[foveated-rr] center {}x{} -> {}x{} at {},{} quality={} peripheral={}x{} -> {}x{} (upscale={})\n",
        center.input_w,
        center.input_h,
        center.width,
        center.height,
        center.x,
        center.y,
        config.quality,
        peripheral.input_w,
        peripheral.input_h,
        peripheral.width,
        peripheral.height,
        periph_upscale as u32
    ));
    Some(Ref::new(Payload::State(UnsafeCell::new(State {
        target_generation: crate::device_creation::engine_target_generation(),
        gpu,
        device_raw,
        handles: [core::ptr::null_mut(); 2],
        release,
        original,
        render_w: src.render_w,
        render_h: src.render_h,
        output_w: src.output_w,
        output_h: src.output_h,
        config: *config,
        input_formats: in_fmts,
        output_format: out_fmt,
        periph_upscale,
        settings,
        center_region,
        effective_offset,
        evaluations: 0,
        resets: 0,
        first: true,
    }))))
}

#[allow(clippy::too_many_arguments)]
unsafe fn evaluate_region(
    list: &ID3D12GraphicsCommandList,
    p: *mut Parameters,
    source: &RrSource,
    state: &mut State,
    route_idx: usize,
    central: bool,
    reset: bool,
) -> Result {
    let (r, prepared_inputs, prepared_output) = state.gpu.prepared_raw(central);
    unsafe {
        // Declared before `change` so `Override::drop` restores `ViewToClipMatrix` before `crop_proj` leaves scope.
        let mut crop_proj;
        let mut change = Override::new(p);
        for i in 0..RR_INPUT_COUNT {
            if !source.inputs[i].is_null() {
                change.set_resource(RR_HANDLED_INPUTS[i].0, prepared_inputs[i]);
                change.set_u32(RR_HANDLED_INPUTS[i].1, 0, Some(0));
                change.set_u32(RR_HANDLED_INPUTS[i].2, 0, Some(0));
            }
        }
        change.set_resource(c"Output", prepared_output);
        change.set_u32(c"DLSS.Output.Subrect.Base.X", 0, Some(0));
        change.set_u32(c"DLSS.Output.Subrect.Base.Y", 0, Some(0));
        change.set_i32(c"DLSS.Enable.Output.Subrects", 0, Some(0));

        // Always restore absent dimension keys to the caller's render/output dimensions so reused parameter bags
        // never inherit periphery dimensions on the next frame.
        change.set_u32(c"Width", r.input_w, Some(source.render_w));
        change.set_u32(c"Height", r.input_h, Some(source.render_h));
        change.set_u32(c"OutWidth", r.width, Some(source.output_w));
        change.set_u32(c"OutHeight", r.height, Some(source.output_h));
        change.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", r.input_w, Some(source.render_w));
        change.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", r.input_h, Some(source.render_h));

        let pq = if central || state.periph_upscale {
            state.config.quality as i32
        } else {
            5 // NVSDK_NGX_PerfQuality_Value_DLAA (1:1)
        };
        change.set_i32(c"PerfQualityValue", pq, Some(state.config.quality as i32));
        change.set_i32(
            c"DLSS.Feature.Create.Flags",
            (state.config.flags | 2) as i32,
            Some(state.config.flags as i32),
        );
        change.set_i32(c"DLSS.Denoise.Mode", state.config.denoise_mode, Some(state.config.denoise_mode));
        change.set_u32(
            c"DLSS.Roughness.Mode",
            state.config.roughness_mode as u32,
            Some(state.config.roughness_mode as u32),
        );
        change.set_u32(
            c"DLSS.Use.HW.Depth",
            state.config.use_hw_depth as u32,
            Some(state.config.use_hw_depth as u32),
        );
        for (i, key) in RR_PRESETS.iter().enumerate() {
            if state.config.presets[i] != 0 {
                change.set_u32(key, state.config.presets[i], Some(state.config.presets[i]));
            }
        }
        let route = &ROUTES[route_idx];
        let slot = &mut state.handles[if central { 0 } else { 1 }];
        let _ngx = NGX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_null() {
            let create: CreateFn = core::mem::transmute(route[1].load(SeqCst));
            let result = create(list.as_raw(), NGX_FEATURE_RAY_RECONSTRUCTION, p, slot);
            log(&format!(
                "[foveated-rr] create {} {}x{}->{}x{} pq={pq} result=0x{result:08X} handle={:016X}\n",
                if central { "center" } else { "periphery" },
                r.input_w,
                r.input_h,
                r.width,
                r.height,
                *slot as usize
            ));
            if !success(result) || slot.is_null() {
                *slot = core::ptr::null_mut();
                return 0xBAD0_0005;
            }
        }
        change.set_f32(c"MV.Scale.X", 1.0, 1.0);
        change.set_f32(c"MV.Scale.Y", 1.0, 1.0);
        if !central {
            change.set_f32(
                c"Jitter.Offset.X",
                read_f32(p, c"Jitter.Offset.X", 0.0) * r.input_w as f32 / source.render_w as f32,
                0.0,
            );
            change.set_f32(
                c"Jitter.Offset.Y",
                read_f32(p, c"Jitter.Offset.Y", 0.0) * r.input_h as f32 / source.render_h as f32,
                0.0,
            );
        }

        // Sub-frustum ViewToClipMatrix for the center crop (stack-copied by nvngx_dlssd inside EvaluateFeature).
        if central && CyberpunkVR_FoveatedRrCropProj.load(Relaxed) != 0 {
            let proj_ptr = read_ptr(p, c"ViewToClipMatrix");
            if !proj_ptr.is_null() {
                let mut raw_m = [0u8; 64];
                if cvr_engine::code::read_bytes(proj_ptr as usize, &mut raw_m) {
                    let mut orig = [0.0f32; 16];
                    for i in 0..16 {
                        orig[i] = f32::from_le_bytes(raw_m[i * 4..i * 4 + 4].try_into().unwrap());
                    }
                    crop_proj = foveated::crop_view_to_clip(
                        &orig,
                        state.center_region,
                        source.render_w,
                        source.render_h,
                    );
                    change.set_ptr(c"ViewToClipMatrix", crop_proj.as_mut_ptr().cast());
                }
            }
        }

        change.set_i32(c"Reset", reset as i32, Some(0));

        let evaluate: EvaluateFn = core::mem::transmute(route[0].load(SeqCst));
        evaluate(list.as_raw(), *slot, p, core::ptr::null_mut())
    }
}

unsafe fn process(
    index: usize,
    list: *mut c_void,
    handle: *mut c_void,
    params: *mut Parameters,
    callback: *mut c_void,
) -> Result {
    let route = &ROUTES[index];
    let evaluate = route[0].load(SeqCst);
    if evaluate == 0 {
        return 0xBAD0_0007;
    }
    let evaluate: EvaluateFn = unsafe { core::mem::transmute(evaluate) };
    let original = || unsafe { evaluate(list, handle, params, callback) };
    if INTERNAL.with(Cell::get) {
        return original();
    }
    let zero_copy_in_flight = ZERO_COPY_ACTIVE.with(Cell::get);
    let abort_zero_copy = |eye_opt: Option<usize>, fault: bool| -> Result {
        if let Some(e) = eye_opt.filter(|&e| e < 2) {
            EYE_READY[e].store(false, Release);
            if fault {
                fault_zero_copy(e);
            }
        } else {
            EYE_READY[0].store(false, Release);
            EYE_READY[1].store(false, Release);
            if fault {
                fault_zero_copy(0);
                fault_zero_copy(1);
            }
        }
        ZERO_COPY_RETRY.with(|c| c.set(true));
        0xBAD0_0001
    };
    if params.is_null() || handle.is_null() {
        return if zero_copy_in_flight { abort_zero_copy(None, true) } else { original() };
    }
    let Some(l) = (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }) else {
        return if zero_copy_in_flight { abort_zero_copy(None, true) } else { original() };
    };
    let _recursion = Recursion::new();
    let pose = node_pose();
    if !pose.valid
        || pose.view < 1
        || pose.view > 2
        || unsafe { l.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT
    {
        return if zero_copy_in_flight { abort_zero_copy(None, false) } else { original() };
    }
    let stereo_eye = if crate::engine_stereo::enabled() {
        crate::engine_stereo_dlss::cvr_engine_stereo_dlss_evaluating_eye()
    } else {
        -1
    };
    let eye = if stereo_eye >= 0 {
        stereo_eye as usize
    } else {
        pose.view as usize - 1
    };
    let mut guard = core_lock();
    let g = guard.get_or_insert_with(Core::default);
    let settings = foveated::cvr_foveated_get_applied_settings();
    let rr_on = CyberpunkVR_FoveatedRrEnable.load(Relaxed) != 0;
    let now = now_ms();
    CALLS.fetch_add(1, SeqCst);
    LAST_CALL.store(now, SeqCst);
    crate::xr_manager_services::cvr_cpp_observe_game_quality(pose.view, unsafe { integer(params, c"PerfQualityValue", 0) });

    let native = |g: &mut Core| unsafe {
        let mut change = Override::new(params);
        if g.native_reset[eye] {
            change.set_i32(c"Reset", 1, Some(0));
            g.native_reset[eye] = false;
        }
        let timer = start_timer(l, true);
        let res = {
            let _ngx = NGX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            original()
        };
        stamp(l, &timer, 1);
        finish_timer(l, timer, 2);
        res
    };
    let fallback_native = |g: &mut Core, fault: bool| -> Result {
        if eye < 2 {
            EYE_READY[eye].store(false, Release);
        }
        if zero_copy_in_flight {
            return abort_zero_copy(Some(eye), fault);
        }
        native(g)
    };

    if !rr_on || !foveated::enabled(settings) {
        g.views[eye] = None;
        if g.views[0].is_none() && g.views[1].is_none() {
            HAS_VIEWS.store(false, Release);
        }
        set_message("Off");
        return fallback_native(g, false);
    }
    if in_flat_menu() || (crate::engine_stereo::enabled() && stereo_eye < 0) {
        // Keep private RR textures & NGX contexts resident across menu open/close (matching foveated_dlss.rs)
        // and only mark `first = true` so temporal history resets cleanly on return.
        if let Some(v) = &g.views[eye] {
            unsafe { v.state() }.first = true;
        }
        g.native_reset[eye] = true;
        set_message("Native RR");
        return fallback_native(g, false);
    }

    let mut source = RrSource {
        inputs: [core::ptr::null_mut(); RR_INPUT_COUNT],
        sub_xy: [[0; 2]; RR_INPUT_COUNT],
        output: core::ptr::null_mut(),
        render_w: 0,
        render_h: 0,
        output_w: 0,
        output_h: 0,
        motion_scale_x: 0.0,
        motion_scale_y: 0.0,
        low_motion: false,
        inverted: false,
    };
    let mut output_origin = [0u32; 2];
    let mut in_fmts = [DXGI_FORMAT(0); RR_INPUT_COUNT];
    let mut out_fmt = DXGI_FORMAT(0);
    let mut config = RrFeatureConfig::default();
    if !unsafe { read_rr_source(params, &mut source, &mut output_origin, &mut in_fmts, &mut out_fmt, &mut config) } {
        if let Some(v) = &g.views[eye] {
            unsafe { v.state() }.first = true;
        }
        set_message("Unsupported RR inputs; native rendering");
        return fallback_native(g, true);
    }
    if !g.game_features.find(handle as usize, params as usize, pose.view, &mut config) {
        if g.game_features.has_matching_config(&config) {
            if let Some(v) = &g.views[eye] {
                unsafe { v.state() }.first = true;
            }
            set_message("Waiting for game RR configuration; native rendering");
            return fallback_native(g, false);
        }
        for (i, key) in RR_PRESETS.iter().enumerate() {
            config.presets[i] = unsafe { integer(params, key, 0) };
        }
        g.game_features.remember(handle as usize, params as usize, pose.view, config);
    }

    // Free idle SR views when RR becomes active so we don't keep both private NGX context sets resident.
    crate::foveated_dlss::drop_views();

    let physical = if stereo_eye >= 0 {
        stereo_eye as usize
    } else {
        let main_right = unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_MainIsRightEye) } != 0;
        (pose.view as usize - 1) ^ main_right as usize
    };
    let base_axis = foveated::eye_axis(physical);
    let (gaze_axis, eff_ox, eff_oy, _driving) = crate::eye_gaze::resolve_eye_center(
        physical,
        base_axis,
        settings.width_percent,
        settings.height_percent,
        settings.offset_x_percent,
        settings.offset_y_percent,
    );
    let wanted = match gaze_axis {
        Some(axis) => {
            let mut zero_offset = settings;
            zero_offset.offset_x_percent = 0.0;
            zero_offset.offset_y_percent = 0.0;
            foveated::center_region(zero_offset, source.render_w, source.render_h, source.output_w, source.output_h, axis)
        }
        None => foveated::center_region(settings, source.render_w, source.render_h, source.output_w, source.output_h, base_axis),
    };
    let mut list_device: Option<ID3D12Device> = None;
    let device_raw = if unsafe { l.GetDevice(&mut list_device) }.is_ok() {
        list_device.as_ref().map_or(0, |d| d.as_raw() as usize)
    } else {
        0
    };
    let periph_upscale = CyberpunkVR_FoveatedRrPeriphUpscale.load(Relaxed) != 0;
    let stale = match &g.views[eye] {
        None => true,
        Some(r) => {
            let s = unsafe { r.state() };
            let targets_rebuilt = CyberpunkVR_FoveatedRebuildOnTargets.load(SeqCst) != 0
                && crate::device_creation::engine_targets_rebuilt_since(s.target_generation);
            if targets_rebuilt {
                log("[foveated-rr] engine render targets rebuilt: rebuilding the private features (frees the old inputs)\n");
            }
            let dims_or_cfg_changed = targets_rebuilt
                || (device_raw != 0 && s.device_raw != device_raw)
                || s.render_w != source.render_w
                || s.render_h != source.render_h
                || s.output_w != source.output_w
                || s.output_h != source.output_h
                || s.config != config
                || s.input_formats != in_fmts
                || s.output_format != out_fmt
                || s.periph_upscale != periph_upscale
                || !s.settings.same_allocation(&settings)
                || s.center_region.width != wanted.width
                || s.center_region.height != wanted.height
                || s.center_region.input_w != wanted.input_w
                || s.center_region.input_h != wanted.input_h;
            if !dims_or_cfg_changed && s.original != handle as usize {
                s.original = handle as usize;
                s.first = true;
            }
            dims_or_cfg_changed
        }
    };
    if stale {
        if eye < 2 {
            ZERO_COPY_FAULTS[eye].store(0, Release);
        }
        let release = match route[2].load(SeqCst) {
            0 => None,
            f => Some(unsafe { core::mem::transmute::<usize, ReleaseFn>(f) }),
        };
        g.views[eye] = unsafe {
            create_state(
                l,
                &source,
                in_fmts,
                out_fmt,
                settings,
                wanted,
                [eff_ox, eff_oy],
                handle as usize,
                &config,
                periph_upscale,
                release,
            )
        };
        if g.views[eye].is_some() {
            HAS_VIEWS.store(true, Ordering::Release);
        }
    }
    let Some(state_ref) = g.views[eye].clone().filter(|s| keep(l, s)) else {
        set_message("Foveated RR resource init failed");
        return fallback_native(g, true);
    };
    let _private_commands = cvr_host::probe::Internal::new();
    let state = unsafe { state_ref.state() };
    state.settings = settings;
    state.effective_offset = [eff_ox, eff_oy];
    let reset = state.first || unsafe { integer(params, c"Reset", 0) } != 0;
    let (moved, center_reset, saccade_reset, crop_shift) =
        foveated::compute_crop_step(reset, state.center_region, wanted);
    if moved {
        state.center_region = wanted;
        state.gpu.move_center(gpu_region(wanted), crop_shift);
    } else {
        state.gpu.move_center(gpu_region(state.center_region), [0.0, 0.0]);
    }
    unsafe {
        let timer = start_timer(l, false);
        let mut result = if state.gpu.prepare_both(l, &source) {
            evaluate_region(l, params, &source, state, index, false, reset)
        } else {
            0xBAD0_0005
        };
        stamp(l, &timer, 1);
        if success(result) {
            result = evaluate_region(l, params, &source, state, index, true, center_reset);
        }
        stamp(l, &timer, 2);
        let comp_opts = CompositeOpts {
            boundary: settings.show_boundary,
            fast_periph: crate::foveated_dlss::CyberpunkVR_FoveatedFastComposite.load(Relaxed) != 0,
        };
        if success(result) && state.gpu.composite_at(l, &source, output_origin, comp_opts) {
            stamp(l, &timer, 3);
            finish_timer(l, timer, 4);
            state.first = false;
            state.evaluations += 1;
            state.resets += (reset || saccade_reset) as u64;
            g.view_calls[eye] += 1;
            ACTIVE.fetch_add(1, SeqCst);
            LAST_ACTIVE_TICK.store(now, Relaxed);
            g.native_reset[eye] = true;
            if eye < 2 {
                ZERO_COPY_FAULTS[eye].store(0, Release);
                EYE_READY[eye].store(true, Release);
            }
            if zero_copy_in_flight {
                ZERO_COPY_HANDLED.with(|c| c.set(true));
            }
            set_message("Active");
            return result;
        }
        FAILED.fetch_add(1, SeqCst);
        log(&format!(
            "[foveated-rr] evaluation failed result=0x{result:08X}; native fallback\n"
        ));
        drop(state_ref);
        g.views[eye] = None;
        g.native_reset[eye] = true;
        set_message("Foveated RR failed; native rendering");
        fallback_native(g, true)
    }
}

unsafe extern "system" fn create_hook<const S: usize>(
    list: *mut c_void,
    feature: u32,
    parameters: *mut Parameters,
    out_handle: *mut *mut c_void,
) -> Result {
    let orig = ORIGINAL_CREATE[S].load(SeqCst);
    if orig == 0 {
        return 0xBAD0_0007;
    }
    let original: CreateFn = unsafe { core::mem::transmute(orig) };
    if INTERNAL.with(Cell::get) || feature != NGX_FEATURE_RAY_RECONSTRUCTION || parameters.is_null() {
        return unsafe { original(list, feature, parameters, out_handle) };
    }
    let _recursion = Recursion::new();
    unsafe {
        let mut cfg = RrFeatureConfig {
            output_w: integer(parameters, c"OutWidth", 0),
            output_h: integer(parameters, c"OutHeight", 0),
            flags: integer(parameters, c"DLSS.Feature.Create.Flags", 0),
            quality: integer(parameters, c"PerfQualityValue", 0),
            denoise_mode: signed(parameters, c"DLSS.Denoise.Mode", 1),
            roughness_mode: signed(parameters, c"DLSS.Roughness.Mode", 1),
            use_hw_depth: signed(parameters, c"DLSS.Use.HW.Depth", 1),
            presets: [0; 6],
        };
        for (i, key) in RR_PRESETS.iter().enumerate() {
            cfg.presets[i] = integer(parameters, key, 0);
        }
        let pose = node_pose();
        let r = {
            let _ngx = NGX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            original(list, feature, parameters, out_handle)
        };
        if success(r) && !out_handle.is_null() && !(*out_handle).is_null() {
            let h = *out_handle as usize;
            let view = if pose.valid { pose.view } else { 0 };
            let mut guard = core_lock();
            guard
                .get_or_insert_with(Core::default)
                .game_features
                .remember(h, parameters as usize, view, cfg);
        }
        r
    }
}

unsafe extern "system" fn release_hook<const S: usize>(handle: *mut c_void) -> Result {
    let orig = ORIGINAL_RELEASE[S].load(SeqCst);
    if orig == 0 {
        return 0xBAD0_0007;
    }
    let original: ReleaseFn = unsafe { core::mem::transmute(orig) };
    if INTERNAL.with(Cell::get) {
        return unsafe { original(handle) };
    }
    let _recursion = Recursion::new();
    let _ngx = NGX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    unsafe { original(handle) }
}

unsafe extern "system" fn eval_hook<const R: usize>(
    list: *mut c_void,
    handle: *mut c_void,
    parameters: *mut Parameters,
    callback: *mut c_void,
) -> Result {
    unsafe { process(R, list, handle, parameters, callback) }
}

// ---- Module discovery & MinHook installation -------------------------------------------------------------------

struct PinnedModule(windows::Win32::Foundation::HMODULE);
impl Drop for PinnedModule {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 .0 as _) };
    }
}
impl PinnedModule {
    fn base(&self) -> usize {
        self.0 .0 as usize
    }
    fn readable_slice(&self, offset: usize, len: usize) -> Option<&[u8]> {
        use windows_sys::Win32::System::Memory::{
            VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS,
            PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
        };
        let base = self.base();
        if base == 0 {
            return None;
        }
        let start = base.checked_add(offset)?;
        let end = start.checked_add(len)?;
        let mut cur = start;
        while cur < end {
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
            if unsafe { VirtualQuery(cur as *const c_void, &mut mbi, core::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                return None;
            }
            let readable = mbi.State == MEM_COMMIT
                && (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) == 0
                && matches!(
                    mbi.Protect & 0xFF,
                    PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
                );
            let region_end = (mbi.BaseAddress as usize).checked_add(mbi.RegionSize)?;
            if !readable || region_end <= cur {
                return None;
            }
            cur = region_end;
        }
        Some(unsafe { core::slice::from_raw_parts(start as *const u8, len) })
    }
}

unsafe fn pin_module(raw: *mut c_void) -> Option<PinnedModule> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    };
    if raw.is_null() {
        return None;
    }
    let mut out = core::ptr::null_mut();
    let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, raw as *const u16, &mut out) != 0 };
    (ok && !out.is_null()).then(|| PinnedModule(windows::Win32::Foundation::HMODULE(out as _)))
}

unsafe fn module_is_dlss_rr(module: &PinnedModule) -> bool {
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    foveated::pe_export_name_is_dlss_rr(|off, len| module.readable_slice(off, len))
        && unsafe {
            GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_CreateFeature")).is_some()
                && GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_ReleaseFeature")).is_some()
                && (GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_EvaluateFeature")).is_some()
                    || GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_EvaluateFeature_C")).is_some())
        }
}

unsafe fn find_unhooked_dlss_rr_module() -> Option<(PinnedModule, usize, String)> {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let skip_base = |base: usize| {
        (0..MAX_MODULES).any(|s| {
            SLOT_MODULE[s].load(SeqCst) == base
                && (SLOT_INSTALLED[s].load(SeqCst) || SLOT_ATTEMPT[s].load(SeqCst) >= INSTALL_ATTEMPTS)
        })
    };
    let assign_slot = |pinned: PinnedModule, path: String| {
        let base = pinned.base();
        let slot = (0..MAX_MODULES)
            .find(|&s| SLOT_MODULE[s].load(SeqCst) == base)
            .or_else(|| (0..MAX_MODULES).find(|&s| SLOT_MODULE[s].load(SeqCst) == 0))?;
        Some((pinned, slot, path))
    };

    let process = unsafe { GetCurrentProcess() };
    let mut modules: Vec<*mut c_void> = vec![core::ptr::null_mut(); 512];
    let mut count = 0usize;
    let mut enumerated = false;
    for attempt in 0..3 {
        let cap = u32::try_from(modules.len() * core::mem::size_of::<*mut c_void>()).ok()?;
        let mut needed = 0u32;
        if unsafe { EnumProcessModules(process, modules.as_mut_ptr(), cap, &mut needed) } == 0 {
            break;
        }
        let elem = core::mem::size_of::<*mut c_void>();
        if needed as usize % elem != 0 {
            break;
        }
        let n = needed as usize / elem;
        if n <= modules.len() {
            count = n;
            enumerated = true;
            break;
        }
        if attempt < 2 {
            modules.resize(n + 64, core::ptr::null_mut());
        }
    }
    if !enumerated {
        let m = unsafe { GetModuleHandleW(w!("nvngx_dlssd.dll")) }.ok()?;
        if skip_base(m.0 as usize) {
            return None;
        }
        let pinned = unsafe { pin_module(m.0) }?;
        if skip_base(pinned.base()) || !unsafe { module_is_dlss_rr(&pinned) } {
            return None;
        }
        let mut buf = [0u16; 1024];
        let len = unsafe { GetModuleFileNameW(Some(pinned.0), &mut buf) } as usize;
        let path = if len > 0 && len < buf.len() {
            String::from_utf16_lossy(&buf[..len])
        } else {
            "nvngx_dlssd.dll".into()
        };
        return assign_slot(pinned, path);
    }

    // Fast-path skip when loaded module set has not changed since the previous scan (avoids loader-lock churn on Present).
    static LAST_MOD_SIG: AtomicU64 = AtomicU64::new(0);
    let mut sig = (count as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for &raw in &modules[..count] {
        sig ^= (raw as usize as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        sig = sig.rotate_left(13);
    }
    if sig != 0 && LAST_MOD_SIG.load(Relaxed) == sig {
        return None;
    }

    let (mut shipped, mut external) = (None, None);
    for &raw in &modules[..count] {
        if raw.is_null() || skip_base(raw as usize) {
            continue;
        }
        let Some(pinned) = (unsafe { pin_module(raw) }) else {
            continue;
        };
        if skip_base(pinned.base()) || !unsafe { module_is_dlss_rr(&pinned) } {
            continue;
        }
        let mut buf = [0u16; 1024];
        let len = unsafe { GetModuleFileNameW(Some(pinned.0), &mut buf) } as usize;
        if len == 0 || len >= buf.len() {
            continue;
        }
        let path = String::from_utf16_lossy(&buf[..len]);
        if foveated::is_shipped_game_dlss_rr_path(&path) {
            shipped = Some((pinned, path));
        } else {
            external = Some((pinned, path));
        }
    }
    let Some((pinned, path)) = external.or(shipped) else {
        LAST_MOD_SIG.store(sig, Relaxed);
        return None;
    };
    assign_slot(pinned, path)
}

unsafe fn hook_ngx(
    target: *mut c_void,
    detour: *mut c_void,
    original: *mut *mut c_void,
    what: &str,
    attempt: u32,
) -> bool {
    unsafe {
        let mut status = MH_CreateHook(target, detour, original);
        if status == MH_OK {
            status = MH_EnableHook(target);
            if status == MH_OK {
                return true;
            }
            MH_RemoveHook(target);
            *original = core::ptr::null_mut();
        }
        if status == MH_ERROR_MEMORY_ALLOC {
            let distant = cvr_engine::far_hook::far_inline_hook(target, detour, original);
            log(&format!(
                "[foveated-rr] {what}: no free memory near nvngx_dlssd.dll for MinHook; far hook {}\n",
                distant.text()
            ));
            if distant == cvr_engine::far_hook::FarHookResult::Ok {
                return true;
            }
        }
        log(&format!(
            "[foveated-rr] {what} failed: {} (attempt {attempt}/{INSTALL_ATTEMPTS})\n",
            cvr_engine::hooks::status_name(status)
        ));
        false
    }
}

fn install() {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // Not an NVIDIA adapter: DLSS-RR never loads, so avoid any module walk under the loader lock.
    if crate::single_pass::game_vendor().is_some_and(|v| v != 0x10DE) {
        return;
    }
    unsafe {
        let Some((module, slot, module_label)) = find_unhooked_dlss_rr_module() else {
            return;
        };
        if GetModuleHandleW(w!("CheekyFoveatedDLSSRuntime.dll")).is_ok() {
            set_message("Another foveated backend is loaded; restart required");
            return;
        }
        let create = GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_CreateFeature")).map_or(0, |f| f as usize);
        let release = GetProcAddress(module.0, s!("NVSDK_NGX_D3D12_ReleaseFeature")).map_or(0, |f| f as usize);
        if create == 0 || release == 0 {
            return;
        }
        SLOT_MODULE[slot].store(module.base(), SeqCst);
        if SLOT_ATTEMPT[slot].load(SeqCst) >= INSTALL_ATTEMPTS {
            return;
        }
        let attempt = SLOT_ATTEMPT[slot].fetch_add(1, SeqCst) + 1;
        if ORIGINAL_CREATE[slot].load(SeqCst) == 0 {
            let create_detour = match slot {
                0 => create_hook::<0> as *mut c_void,
                _ => create_hook::<1> as *mut c_void,
            };
            if !hook_ngx(
                create as *mut c_void,
                create_detour,
                ORIGINAL_CREATE[slot].as_ptr() as *mut *mut c_void,
                "CreateFeature hook",
                attempt,
            ) {
                return;
            }
        }
        if ORIGINAL_RELEASE[slot].load(SeqCst) == 0 {
            let release_detour = match slot {
                0 => release_hook::<0> as *mut c_void,
                _ => release_hook::<1> as *mut c_void,
            };
            let _ = hook_ngx(
                release as *mut c_void,
                release_detour,
                ORIGINAL_RELEASE[slot].as_ptr() as *mut *mut c_void,
                "ReleaseFeature hook",
                attempt,
            );
        }
        let orig_create = ORIGINAL_CREATE[slot].load(SeqCst);
        let orig_release = ORIGINAL_RELEASE[slot].load(SeqCst);
        RELEASE_EXPORT[slot].store(release, SeqCst);
        let release_fn = if orig_release != 0 { orig_release } else { release };
        let names = [
            c"NVSDK_NGX_D3D12_EvaluateFeature",
            c"NVSDK_NGX_D3D12_EvaluateFeature_C",
        ];
        let eval_hooks = [
            eval_hook::<0> as *const () as usize,
            eval_hook::<1> as *const () as usize,
            eval_hook::<2> as *const () as usize,
            eval_hook::<3> as *const () as usize,
        ];
        for i in 0..2 {
            let r = slot * 2 + i;
            let target = GetProcAddress(module.0, windows::core::PCSTR(names[i].as_ptr() as *const u8))
                .map_or(0, |f| f as usize);
            if target == 0 || (i == 1 && target == ROUTES[slot * 2][3].load(SeqCst)) {
                continue;
            }
            if ROUTES[r][0].load(SeqCst) != 0 {
                continue;
            }
            ROUTES[r][1].store(orig_create, SeqCst);
            ROUTES[r][2].store(release_fn, SeqCst);
            ROUTES[r][3].store(target, SeqCst);
            if hook_ngx(
                target as *mut c_void,
                eval_hooks[r] as *mut c_void,
                ROUTES[r][0].as_ptr() as *mut *mut c_void,
                &names[i].to_string_lossy(),
                attempt,
            ) {
                SLOT_INSTALLED[slot].store(true, SeqCst);
                INSTALLED.store(true, SeqCst);
                log(&format!(
                    "[foveated-rr] hooked {} slot={slot} ({module_label})\n",
                    names[i].to_string_lossy()
                ));
            } else {
                ROUTES[r][1].store(0, SeqCst);
                ROUTES[r][2].store(0, SeqCst);
                ROUTES[r][3].store(0, SeqCst);
            }
        }
    }
}

// ---- Lifecycle hooks called from foveated_dlss.rs --------------------------------------------------------------

pub struct ReportSnapshot {
    pub state: String,
    pub evaluations: u64,
    pub active: u64,
    pub failures: u64,
    pub native_ms: f32,
    pub foveated_ms: f32,
    pub peripheral_ms: f32,
    pub total_ms: f32,
    pub views: u32,
    pub view_details: Vec<ViewDetail>,
}
pub struct ViewDetail {
    pub id: usize,
    pub evaluations: u64,
    pub resets: u64,
    pub render_w: u32,
    pub render_h: u32,
    pub output_w: u32,
    pub output_h: u32,
    pub center: Region,
    pub quality: u32,
    pub offset: [f32; 2],
    pub presets: [u32; 6],
}

pub enum SnapshotStatus {
    Inactive,
    Busy,
    Ready(ReportSnapshot),
}

/// Returns a report snapshot when RR evaluated within the last 2 seconds and is at least as recent as DLSS SR.
pub fn recent_snapshot(enabled: bool, sr_last_call: u64) -> SnapshotStatus {
    let last = LAST_CALL.load(SeqCst);
    if last == 0 || now_ms().wrapping_sub(last) > 2000 || last < sr_last_call {
        return SnapshotStatus::Inactive;
    }
    let guard = match CORE.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return SnapshotStatus::Busy,
    };
    let st = STATS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let mut details = Vec::new();
    let mut view_count = 0u32;
    if let Some(g) = guard.as_ref() {
        for (i, view) in g.views.iter().enumerate() {
            let Some(r) = view else { continue };
            view_count += 1;
            let state = unsafe { r.state() };
            details.push(ViewDetail {
                id: i,
                evaluations: g.view_calls[i],
                resets: state.resets,
                render_w: state.render_w,
                render_h: state.render_h,
                output_w: state.output_w,
                output_h: state.output_h,
                center: state.center_region,
                quality: state.config.quality,
                offset: state.effective_offset,
                presets: state.config.presets,
            });
        }
    }
    let state = if !enabled || CyberpunkVR_FoveatedRrEnable.load(Relaxed) == 0 {
        "Off".to_string()
    } else if st.message.is_empty() {
        "Active".to_string()
    } else {
        st.message
    };
    SnapshotStatus::Ready(ReportSnapshot {
        state,
        evaluations: CALLS.load(SeqCst),
        active: ACTIVE.load(SeqCst),
        failures: FAILED.load(SeqCst),
        native_ms: st.native_ms,
        foveated_ms: st.foveated_ms,
        peripheral_ms: st.peripheral_ms,
        total_ms: st.total_ms,
        views: view_count,
        view_details: details,
    })
}

pub fn drop_views() {
    if !HAS_VIEWS.load(Ordering::Acquire) {
        return;
    }
    EYE_READY[0].store(false, Release);
    EYE_READY[1].store(false, Release);
    if let Ok(mut guard) = CORE.try_lock() {
        if let Some(g) = guard.as_mut() {
            g.views = [None, None];
        }
        HAS_VIEWS.store(false, Ordering::Release);
    }
}

pub fn tick() {
    let now = now_ms();
    // Only scan loaded modules for nvngx_dlssd.dll once DLSS-RR has actually been seen, or under legacy
    // non-engine-stereo on NVIDIA GPUs (throttled to NEXT_INSTALL so we never hit LdrpLoaderLock at 90 Hz
    // or walk EnumProcessModules forever when RR is unused).
    let rr_seen = RR_ACTIVE_SEEN.load(Ordering::Acquire);
    let can_poll = now >= NEXT_INSTALL.load(SeqCst);
    let legacy_loaded = !rr_seen
        && can_poll
        && !crate::engine_stereo::enabled()
        && !SLOT_INSTALLED[0].load(SeqCst)
        && crate::single_pass::game_vendor().is_none_or(|v| v == 0x10DE)
        && unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!("nvngx_dlssd.dll")) }
            .is_ok();
    if (rr_seen || legacy_loaded) && can_poll {
        let slots_available = (0..MAX_MODULES)
            .any(|s| !SLOT_INSTALLED[s].load(SeqCst) && SLOT_ATTEMPT[s].load(SeqCst) < INSTALL_ATTEMPTS);
        if (!INSTALLED.load(SeqCst) || (rr_seen && CALLS.load(SeqCst) == 0))
            && slots_available
        {
            NEXT_INSTALL.store(now + 2000, SeqCst);
            install();
        }
    }
    let present = PRESENT_SEQ.fetch_add(1, SeqCst) + 1;
    if HAS_RETIRED.load(Ordering::Acquire) {
        let mut ready = Vec::new();
        {
            let mut retired = RETIRED.lock().unwrap_or_else(|p| p.into_inner());
            let mut keep = Vec::new();
            for entry in retired.drain(..) {
                if now.saturating_sub(entry.2) >= 1000 && present.saturating_sub(entry.3) >= 12 {
                    ready.push((entry.0, entry.1));
                } else {
                    keep.push(entry);
                }
            }
            *retired = keep;
            HAS_RETIRED.store(!retired.is_empty(), Ordering::Release);
        }
        if !ready.is_empty() {
            let _recursion = Recursion::new();
            let _ngx = NGX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            for (release, handle) in ready {
                use windows_sys::Win32::System::LibraryLoader::{
                    GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                };
                let mut module = core::ptr::null_mut();
                unsafe {
                    if GetModuleHandleExW(
                        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                        release_module_address(release) as *const u16,
                        &mut module,
                    ) != 0
                    {
                        core::mem::transmute::<usize, ReleaseFn>(release)(handle as *mut c_void);
                    }
                }
            }
        }
    }
}

pub unsafe fn before_submit(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    if count == 0 || lists.is_null() || HAS_TIMINGS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut timings = TIMINGS.lock().unwrap_or_else(|p| p.into_inner());
    let Some(map) = timings.as_mut() else { return };
    let mut frequency = 0u64;
    unsafe {
        for &list in core::slice::from_raw_parts(lists, count as usize) {
            if let Some(found) = map.remove(&(list as usize)) {
                if frequency == 0 {
                    if let Some(q) = ID3D12CommandQueue::from_raw_borrowed(&queue) {
                        frequency = q.GetTimestampFrequency().unwrap_or(0);
                    }
                }
                for t in &found {
                    t.timed().frequency.store(frequency, SeqCst);
                }
            }
        }
    }
    HAS_TIMINGS.store(map.len() as u32, Ordering::Release);
}

pub fn reset_list(list: *mut c_void) {
    if HAS_TIMINGS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut timings = TIMINGS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = timings.as_mut() {
        map.remove(&(list as usize));
        HAS_TIMINGS.store(map.len() as u32, Ordering::Release);
    }
}

pub fn shutdown() {
    EYE_READY[0].store(false, Release);
    EYE_READY[1].store(false, Release);
    ZERO_COPY_FAULTS[0].store(0, Release);
    ZERO_COPY_FAULTS[1].store(0, Release);
    {
        let mut guard = core_lock();
        if let Some(g) = guard.as_mut() {
            g.views = [None, None];
        }
        HAS_VIEWS.store(false, Ordering::Release);
    }
    {
        let mut timings = TIMINGS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(map) = timings.as_mut() {
            map.clear();
        }
        HAS_TIMINGS.store(0, Ordering::Release);
    }
    TIMER_POOL.lock().unwrap_or_else(|p| p.into_inner()).clear();
}
