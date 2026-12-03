//! Foveated FSR 3/4 (`xr_foveated_fsr`: 0 off, 1..3 periphery at 100/75/50% render size).
//! Splits each eye's FidelityFX upscale dispatch into a full-quality centre crop and a lower-resolution
//! periphery pass, composited via `cvr_gpu::foveated_gpu` using the shared `crate::foveated` region.
#![allow(unsafe_op_in_unsafe_fn)]
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::*};
use std::sync::Mutex;

use cvr_crt::{ptr, scan};
use cvr_gpu::foveated_gpu::{Gpu, Region as GpuRegion, Source};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D12::*;

use crate::foveated;

extern "C" {
    static CyberpunkVR_MainIsRightEye: i32;
    fn GetMenuMode() -> i32;
}

static MODE: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicI32 = AtomicI32::new(-1);

pub fn mode() -> i32 {
    MODE.load(Relaxed)
}
pub fn set_mode(value: i32) {
    let clamped = value.clamp(0, 3);
    if MODE.swap(clamped, SeqCst) != clamped {
        log(&format!("[foveated-fsr] mode {clamped}\n"));
    }
}
pub struct Status {
    pub engine_present: bool,
    pub text: &'static core::ffi::CStr,
}
pub fn status() -> Status {
    let m = mode();
    let s = state();
    let engine_present = s.create_flags.is_some();
    let text = if !engine_present {
        if m == 0 {
            c"Foveated FSR: Off"
        } else {
            c"Foveated FSR: waiting for FSR 3/4 upscaler"
        }
    } else if m == 0 {
        c"Foveated FSR: Off"
    } else if s.broken {
        c"Foveated FSR: disabled after error (toggle FSR in Video settings)"
    } else if s.periphery_contexts[0].is_none() {
        c"Foveated FSR: restart or toggle FSR in Video settings to activate"
    } else if s.active == 0 {
        c"Foveated FSR: warming up..."
    } else {
        match m {
            1 => c"Foveated FSR: Active (Quality, 100% periphery)",
            2 => c"Foveated FSR: Active (Balanced, 75% periphery)",
            _ => c"Foveated FSR: Active (Performance, 50% periphery)",
        }
    };
    Status { engine_present, text }
}
pub fn shutdown() {
    let (eyes, contexts) = {
        let mut s = state();
        HAS_EYES.store(false, SeqCst);
        (core::mem::take(&mut s.eyes), s.periphery_contexts.each_mut().map(Option::take))
    };
    // Command resources hold an eye until the GPU has run its lists; wait (bounded) for ours to be the last reference.
    for _ in 0..250 {
        cvr_gpu::command_resources::collect_all();
        if eyes.iter().flatten().all(|r| unsafe { r.0.as_ref() }.refs.load(SeqCst) == 1) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    drop(eyes);
    for c in contexts.into_iter().flatten() {
        retire(c);
    }
    unsafe { flush_retired() };
}
pub fn seed_pending() {
    PENDING.store(0, SeqCst);
}
pub fn clear_pending() {
    PENDING.store(-1, SeqCst);
}
pub unsafe fn parse_setting(line: *const c_char) -> bool {
    let mut number = 0i32;
    if unsafe { scan(line, c"xr_foveated_fsr = %d", &[ptr(&mut number)]) } == 1 {
        PENDING.store(number.clamp(0, 3), SeqCst);
        return true;
    }
    false
}
pub fn apply_pending() {
    let p = PENDING.swap(-1, SeqCst);
    if p >= 0 {
        if MODE.swap(p, SeqCst) != p {
            log(&format!("[foveated-fsr] mode {p}\n"));
        }
    }
}
pub unsafe fn write_current_settings(file: *mut c_void) {
    unsafe { write_settings(file, mode()) };
}
pub unsafe fn write_settings(file: *mut c_void, mode: i32) {
    let text = format!("xr_foveated_fsr={mode}\n");
    if let Ok(c) = std::ffi::CString::new(text) {
        unsafe { cvr_crt::fputs_to(file, &c) };
    }
}

fn log(text: &str) {
    cvr_host::log::write(text);
}

// FidelityFX API ABI (ffx_api.h / ffx_upscale.h, x64)
const CREATE_UPSCALE: u64 = 0x0001_0000;
const FLAG_DISPLAY_RESOLUTION_MOTION: u32 = 2;
const FLAG_DEPTH_INVERTED: u32 = 8;
const STATE_UNORDERED_ACCESS: u32 = 2;
const STATE_COMPUTE_READ: u32 = 4;
const STATE_PIXEL_READ: u32 = 8;
const TYPE_TEXTURE2D: u32 = 2;
const USAGE_READ_ONLY: u32 = 0;
const USAGE_UAV: u32 = 2;
const FORMAT_R16G16B16A16_FLOAT: u32 = 4;
const FORMAT_R32G32_FLOAT: u32 = 6;
const FORMAT_R32_FLOAT: u32 = 28;
const FORMAT_R8_UNORM: u32 = 25;
const READY_DELAY_MS: u64 = 3000;
fn tick() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
// Match FSR Quality's 1.5x ratio so periphery contexts reuse the primed ML preset.
const PERIPHERY_RATIO: f32 = 1.5;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ResourceDescription {
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mip_count: u32,
    flags: u32,
    usage: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: ResourceDescription,
    state: u32,
}
#[repr(C)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: *mut c_void,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    color: Resource,
    depth: Resource,
    motion: Resource,
    exposure: Resource,
    reactive: Resource,
    transparency: Resource,
    output: Resource,
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    enable_sharpening: bool,
    sharpness: f32,
    frame_time_delta: f32,
    pre_exposure: f32,
    reset: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov: f32,
    view_space_to_meters: f32,
    flags: u32,
}
const _: () = {
    assert!(core::mem::size_of::<Header>() == 16);
    assert!(core::mem::size_of::<Resource>() == 48);
    assert!(core::mem::size_of::<CreateUpscale>() == 48);
    assert!(core::mem::offset_of!(CreateUpscale, max_render) == 20);
    assert!(core::mem::offset_of!(CreateUpscale, message) == 40);
    assert!(core::mem::offset_of!(DispatchUpscale, color) == 24);
    assert!(core::mem::offset_of!(DispatchUpscale, output) == 312);
    assert!(core::mem::offset_of!(DispatchUpscale, jitter) == 360);
    assert!(core::mem::offset_of!(DispatchUpscale, render_size) == 376);
    assert!(core::mem::offset_of!(DispatchUpscale, enable_sharpening) == 392);
    assert!(core::mem::offset_of!(DispatchUpscale, reset) == 408);
    assert!(core::mem::offset_of!(DispatchUpscale, flags) == 428);
    assert!(core::mem::size_of::<DispatchUpscale>() == 432);
};

#[derive(Clone, Copy)]
pub struct Api {
    pub create: unsafe extern "C" fn(*mut *mut c_void, *mut u64, *const c_void) -> u32,
    pub destroy: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32,
    pub dispatch: unsafe extern "C" fn(*mut *mut c_void, *const u64) -> u32,
    pub configure: unsafe extern "C" fn(*mut *mut c_void, *const u64) -> u32,
}

// ffxAllocationCallbacks (user data, alloc, dealloc), copied so destroy never reads the engine's temporary.
#[repr(C)]
#[derive(Clone, Copy)]
struct Allocation([*const c_void; 3]);
struct Context {
    handle: Box<*mut c_void>,
    primed: bool,
    allocation: Option<Allocation>,
}
unsafe impl Send for Context {}
impl Context {
    unsafe fn from_live(api: &Api, description: *const u64, allocation: *const c_void, label: &str) -> Option<Context> {
        let mut handle: Box<*mut c_void> = Box::new(core::ptr::null_mut());
        let started = std::time::Instant::now();
        let result = (api.create)(&mut *handle, description as *mut u64, allocation);
        log(&format!("[foveated-fsr] create {label}: result {result} in {} ms\n", started.elapsed().as_millis()));
        if result != 0 || handle.is_null() {
            return None;
        }
        let allocation = (!allocation.is_null()).then(|| *(allocation as *const Allocation));
        Some(Context { handle, primed: false, allocation })
    }
}

struct Retired {
    destroy: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32,
    context: Context,
}
unsafe impl Send for Retired {}
static RETIRED: Mutex<Vec<Retired>> = Mutex::new(Vec::new());
static DESTROY: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn retire(c: Context) {
    let destroy = DESTROY.load(Relaxed);
    if destroy == 0 {
        core::mem::forget(c);
        return;
    }
    let destroy = unsafe { core::mem::transmute::<usize, unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32>(destroy) };
    RETIRED.lock().unwrap_or_else(|p| p.into_inner()).push(Retired { destroy, context: c });
}
unsafe fn flush_retired() {
    let all: Vec<Retired> = core::mem::take(&mut *RETIRED.lock().unwrap_or_else(|p| p.into_inner()));
    for mut r in all {
        let allocation = r.context.allocation.as_ref().map_or(core::ptr::null(), |a| a as *const Allocation as *const c_void);
        (r.destroy)(&mut *r.context.handle, allocation);
    }
}

struct Eye {
    gpu: Gpu,
    centre_textures: [*mut c_void; 4],
    periphery_textures: [*mut c_void; 4],
    render: [u32; 2],
    output: [u32; 2],
    mode: i32,
    settings: foveated::Settings,
    centre_region: foveated::Region,
    periphery_size: [u32; 2],
    periphery_input: [u32; 2],
    flags: u32,
    first_centre: bool,
    first_periphery: bool,
    half_output: Option<ID3D12Resource>,
    mask: Option<ID3D12Resource>,
    mask_size: [u32; 2],
    ready_at: u64,
}

// IUnknown wrapper so command_resources keeps Eye alive until GPU execution finishes.
#[repr(C)]
struct Owned {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    eye: UnsafeCell<Eye>,
}
unsafe extern "system" fn owned_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return windows::Win32::Foundation::E_POINTER;
    }
    *out = core::ptr::null_mut();
    if iid.is_null() || *iid != IUnknown::IID {
        return windows::Win32::Foundation::E_NOINTERFACE;
    }
    owned_add_ref(this);
    *out = this;
    HRESULT(0)
}
unsafe extern "system" fn owned_add_ref(this: *mut c_void) -> u32 {
    (*(this as *const Owned)).refs.fetch_add(1, SeqCst) + 1
}
unsafe extern "system" fn owned_release(this: *mut c_void) -> u32 {
    let n = (*(this as *const Owned)).refs.fetch_sub(1, SeqCst) - 1;
    if n == 0 {
        drop(Box::from_raw(this as *mut Owned));
    }
    n
}
static OWNED_VTBL: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: owned_query, AddRef: owned_add_ref, Release: owned_release };

struct Ref(core::ptr::NonNull<Owned>);
unsafe impl Send for Ref {}
impl Ref {
    fn new(eye: Eye) -> Ref {
        let b = Box::new(Owned { vtbl: &OWNED_VTBL, refs: AtomicU32::new(1), eye: UnsafeCell::new(eye) });
        Ref(core::ptr::NonNull::from(Box::leak(b)))
    }
    fn raw(&self) -> *mut c_void {
        self.0.as_ptr() as *mut c_void
    }
    #[allow(clippy::mut_from_ref)]
    unsafe fn eye(&self) -> &mut Eye {
        &mut *self.0.as_ref().eye.get()
    }
}
impl Clone for Ref {
    fn clone(&self) -> Ref {
        unsafe { owned_add_ref(self.raw()) };
        Ref(self.0)
    }
}
impl Drop for Ref {
    fn drop(&mut self) {
        unsafe { owned_release(self.raw()) };
    }
}

struct State {
    create_flags: Option<u32>,
    eyes: [Option<Ref>; 2],
    engine_behind: [bool; 2],
    mismatch: [u32; 2],
    active: u64,
    fallback: u64,
    broken: bool,
    wide: bool,
    periphery_contexts: [Option<Context>; 2],
    second_primed: bool,
    prime_not_before: u64,
}
static STATE: Mutex<State> = Mutex::new(State {
    create_flags: None,
    eyes: [None, None],
    engine_behind: [false; 2],
    mismatch: [0; 2],
    active: 0,
    fallback: 0,
    broken: false,
    wide: false,
    periphery_contexts: [None, None],
    second_primed: false,
    prime_not_before: 0,
});
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}
static PROBED: AtomicBool = AtomicBool::new(false);
static HAS_EYES: AtomicBool = AtomicBool::new(false);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);

pub unsafe fn note_engine_create(api: &Api, description: *const u64, allocation: *const c_void) {
    DESTROY.store(api.destroy as usize, Relaxed);
    let create_flags = if !description.is_null() && *description == CREATE_UPSCALE {
        Some((*(description as *const CreateUpscale)).flags)
    } else {
        None
    };
    let mut s = state();
    s.eyes = [None, None];
    HAS_EYES.store(false, SeqCst);
    s.engine_behind = [false; 2];
    s.mismatch = [0; 2];
    s.broken = false;
    s.create_flags = create_flags;
    s.second_primed = false;
    s.prime_not_before = 0;
    for c in s.periphery_contexts.iter_mut() {
        if let Some(c) = c.take() {
            retire(c);
        }
    }
    if mode() != 0 && create_flags.is_some() {
        s.periphery_contexts = [
            Context::from_live(api, description, allocation, "periphery 0"),
            Context::from_live(api, description, allocation, "periphery 1"),
        ];
    }
}
pub unsafe fn configure_periphery(api: &Api, description: *const u64) {
    let mut s = state();
    for (i, c) in s.periphery_contexts.iter_mut().enumerate() {
        if let Some(c) = c {
            let r = (api.configure)(&mut *c.handle, description);
            if r != 0 {
                log(&format!("[foveated-fsr] configure of periphery {i}: result {r}\n"));
            }
        }
    }
}
pub fn note_engine_destroy() {
    let mut s = state();
    s.eyes = [None, None];
    HAS_EYES.store(false, SeqCst);
    s.create_flags = None;
    for c in s.periphery_contexts.iter_mut() {
        if let Some(c) = c.take() {
            retire(c);
        }
    }
}

fn texture_bounds(resource: *mut c_void, w: u32, h: u32) -> bool {
    let Some(r) = (unsafe { ID3D12Resource::from_raw_borrowed(&resource) }) else {
        return false;
    };
    if w == 0 || h == 0 {
        return false;
    }
    let d = unsafe { r.GetDesc() };
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1
        && d.MipLevels == 1
        && d.SampleDesc.Count == 1
        && u64::from(w) <= d.Width
        && h <= d.Height
}
fn dimension(v: f32) -> u32 {
    ((v.round() as i32) as u32).max(32)
}
fn gpu_region(r: foveated::Region) -> GpuRegion {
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
fn periphery_scale(mode: i32) -> f32 {
    [1.0f32, 1.0, 0.75, 0.5][mode.clamp(0, 3) as usize]
}
unsafe fn source_of(d: &DispatchUpscale, flags: u32) -> Option<Source> {
    let s = Source {
        color: d.color.resource,
        depth: d.depth.resource,
        motion: d.motion.resource,
        output: d.output.resource,
        render_w: d.render_size[0],
        render_h: d.render_size[1],
        output_w: d.upscale_size[0],
        output_h: d.upscale_size[1],
        color_x: 0,
        color_y: 0,
        depth_x: 0,
        depth_y: 0,
        motion_x: 0,
        motion_y: 0,
        motion_scale_x: d.motion_scale[0],
        motion_scale_y: d.motion_scale[1],
        low_motion: flags & FLAG_DISPLAY_RESOLUTION_MOTION == 0,
        inverted: flags & FLAG_DEPTH_INVERTED != 0,
    };
    let readable = |r: &Resource| r.state & (STATE_COMPUTE_READ | STATE_PIXEL_READ) != 0;
    let ok = s.render_w >= 64
        && s.render_h >= 64
        && s.output_w <= 16384
        && s.output_h <= 16384
        && s.output_w >= s.render_w
        && s.output_h >= s.render_h
        && s.motion_scale_x.is_finite()
        && s.motion_scale_y.is_finite()
        && readable(&d.color)
        && readable(&d.depth)
        && readable(&d.motion)
        && d.output.state == STATE_UNORDERED_ACCESS
        && texture_bounds(s.color, s.render_w, s.render_h)
        && texture_bounds(s.depth, s.render_w, s.render_h)
        && texture_bounds(
            s.motion,
            if s.low_motion { s.render_w } else { s.output_w },
            if s.low_motion { s.render_h } else { s.output_h },
        )
        && texture_bounds(s.output, s.output_w, s.output_h)
        && ID3D12Resource::from_raw_borrowed(&s.output)
            .is_some_and(|o| o.GetDesc().Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
    ok.then_some(s)
}

fn probe(d: &DispatchUpscale, flags: u32, eye: i32) {
    let r = |name: &str, r: &Resource| {
        format!(
            "{name}={:p} {}x{} fmt={} state={} usage={}",
            r.resource, r.description.width, r.description.height, r.description.format, r.state, r.description.usage
        )
    };
    log(&format!(
        "[foveated-fsr] first dispatch (side {eye}, engine stereo {}): render {}x{} upscale {}x{} createFlags={flags:#X} dispatchFlags={:#X} jitter=({:.4},{:.4}) mvScale=({:.3},{:.3}) fov={:.4} near={:.3} far={:.1} preExposure={:.3} dt={:.3} sharpen={} {:.2} reset={} next={:p}\n  {}\n  {}\n  {}\n  {}\n  {}\n  {}\n  {}\n",
        crate::engine_stereo::enabled(),
        d.render_size[0],
        d.render_size[1],
        d.upscale_size[0],
        d.upscale_size[1],
        d.flags,
        d.jitter[0],
        d.jitter[1],
        d.motion_scale[0],
        d.motion_scale[1],
        d.camera_fov,
        d.camera_near,
        d.camera_far,
        d.pre_exposure,
        d.frame_time_delta,
        d.enable_sharpening,
        d.sharpness,
        d.reset,
        d.header.next,
        r("color", &d.color),
        r("depth", &d.depth),
        r("motion", &d.motion),
        r("exposure", &d.exposure),
        r("reactive", &d.reactive),
        r("transparency", &d.transparency),
        r("output", &d.output),
    ));
}

fn physical_eye(side: usize) -> usize {
    let main_right = unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_MainIsRightEye) } != 0;
    side ^ main_right as usize
}

fn private_resource(raw: *mut c_void, w: u32, h: u32, format: u32, state: u32, usage: u32) -> Resource {
    Resource {
        resource: raw,
        description: ResourceDescription { kind: TYPE_TEXTURE2D, format, width: w, height: h, depth: 1, mip_count: 1, flags: 0, usage },
        state,
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_region(
    api: &Api,
    handle: *mut *mut c_void,
    d: &DispatchUpscale,
    textures: [*mut c_void; 4],
    input: [u32; 2],
    output: [u32; 2],
    jitter_scale: [f32; 2],
    fov: f32,
    reset: bool,
    mask: (*mut c_void, [u32; 2]),
) -> u32 {
    let mut p = *d;
    p.header.next = core::ptr::null_mut();
    p.color = private_resource(textures[0], input[0], input[1], FORMAT_R16G16B16A16_FLOAT, STATE_COMPUTE_READ, USAGE_READ_ONLY);
    p.depth = private_resource(textures[1], input[0], input[1], FORMAT_R32_FLOAT, STATE_COMPUTE_READ, USAGE_READ_ONLY);
    p.motion = private_resource(textures[2], input[0], input[1], FORMAT_R32G32_FLOAT, STATE_COMPUTE_READ, USAGE_READ_ONLY);
    p.reactive = private_resource(mask.0, mask.1[0], mask.1[1], FORMAT_R8_UNORM, STATE_COMPUTE_READ | STATE_PIXEL_READ, USAGE_UAV);
    p.transparency = p.reactive;
    p.output = private_resource(textures[3], output[0], output[1], FORMAT_R16G16B16A16_FLOAT, STATE_UNORDERED_ACCESS, USAGE_UAV);
    p.jitter = [d.jitter[0] * jitter_scale[0], d.jitter[1] * jitter_scale[1]];
    p.motion_scale = [1.0, 1.0];
    p.render_size = input;
    p.upscale_size = output;
    p.camera_fov = fov;
    p.reset = d.reset || reset;
    p.flags = d.flags;
    (api.dispatch)(handle, &p as *const DispatchUpscale as *const u64)
}

unsafe fn transition(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    let b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: core::mem::transmute_copy(resource),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    };
    list.ResourceBarrier(&[b]);
}
unsafe fn half_texture(device: &ID3D12Device, w: u32, h: u32) -> Option<ID3D12Resource> {
    let d = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut r).ok()?;
    r
}
unsafe fn mask_texture(device: &ID3D12Device, w: u32, h: u32) -> Option<ID3D12Resource> {
    let d = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    device
        .CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &d,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            None,
            &mut r,
        )
        .ok()?;
    r
}
unsafe fn copy_half(list: &ID3D12GraphicsCommandList, half: &ID3D12Resource, output: *mut c_void, x: u32) -> bool {
    let Some(out) = ID3D12Resource::from_raw_borrowed(&output) else {
        return false;
    };
    transition(list, half, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transition(list, out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
    let location = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::transmute_copy(r),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    list.CopyTextureRegion(&location(out), x, 0, 0, &location(half), None);
    transition(list, out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    transition(list, half, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn eye_state(
    s: &mut State,
    api: &Api,
    list: &ID3D12GraphicsCommandList,
    src: &Source,
    flags: u32,
    index: usize,
    wide: bool,
    mode: i32,
    settings: foveated::Settings,
    wanted: foveated::Region,
) -> Option<Ref> {
    let stale = match &s.eyes[index] {
        None => true,
        Some(r) => {
            let e = r.eye();
            e.render != [src.render_w, src.render_h]
                || e.output != [src.output_w, src.output_h]
                || e.half_output.is_some() != wide
                || e.mode != mode
                || e.flags != flags
                || !e.settings.same_allocation(&settings)
                || e.centre_region.width != wanted.width
                || e.centre_region.height != wanted.height
                || e.centre_region.input_w != wanted.input_w
                || e.centre_region.input_h != wanted.input_h
        }
    };
    if !stale {
        return s.eyes[index].clone();
    }
    s.eyes[index] = None;
    flush_retired();
    let _ = api;
    let mut device: Option<ID3D12Device> = None;
    list.GetDevice(&mut device).ok()?;
    let device = device?;
    let scale = periphery_scale(mode);
    let periphery = [dimension(src.render_w as f32 * scale), dimension(src.render_h as f32 * scale)];
    let periphery_in = [dimension(periphery[0] as f32 / PERIPHERY_RATIO), dimension(periphery[1] as f32 / PERIPHERY_RATIO)];
    let centre_gpu = gpu_region(wanted);
    let periphery_gpu = GpuRegion {
        width: periphery[0],
        height: periphery[1],
        input_w: periphery_in[0],
        input_h: periphery_in[1],
        ..Default::default()
    };
    let gpu = Gpu::default();
    if !gpu.initialize(&device, centre_gpu, periphery_gpu) {
        log("[foveated-fsr] the private textures or passes could not be made\n");
        return None;
    }
    let half_output = if wide { Some(half_texture(&device, src.output_w, src.output_h)?) } else { None };
    let mask_size = [wanted.input_w.max(periphery_in[0]), wanted.input_h.max(periphery_in[1])];
    let mask = mask_texture(&device, mask_size[0], mask_size[1])?;
    let textures = |central: bool| {
        let (_, r) = gpu.prepared(central);
        // `prepared` hands out one more reference of each; the GPU object keeps its own for as long as it lives.
        for p in r {
            if !p.is_null() {
                drop(ID3D12Resource::from_raw(p));
            }
        }
        r
    };
    let (centre_textures, periphery_textures) = (textures(true), textures(false));
    log(&format!(
        "[foveated-fsr] unit {index}{}: centre {}x{} -> {}x{} at {},{} periphery {}x{} (mode {mode})\n",
        if wide { " (half of a side-by-side frame)" } else { "" },
        wanted.input_w, wanted.input_h, wanted.width, wanted.height, wanted.x, wanted.y, periphery[0], periphery[1]
    ));
    log(&format!("[foveated-fsr] unit {index}: periphery {}x{} -> {}x{}\n", periphery_in[0], periphery_in[1], periphery[0], periphery[1]));
    let r = Ref::new(Eye {
        gpu,
        centre_textures,
        periphery_textures,
        render: [src.render_w, src.render_h],
        output: [src.output_w, src.output_h],
        mode,
        settings,
        centre_region: wanted,
        periphery_size: periphery,
        periphery_input: periphery_in,
        flags,
        first_centre: true,
        first_periphery: true,
        half_output,
        mask: Some(mask),
        mask_size,
        ready_at: tick() + READY_DELAY_MS,
    });
    s.eyes[index] = Some(r.clone());
    HAS_EYES.store(true, SeqCst);
    Some(r)
}

fn layout_differs(s: &mut State, index: usize, src: &Source) -> bool {
    if let Some(r) = &s.eyes[index] {
        let e = unsafe { r.eye() };
        if e.render != [src.render_w, src.render_h] || e.output != [src.output_w, src.output_h] {
            s.mismatch[index] += 1;
            if s.mismatch[index] < 90 {
                return true;
            }
        }
    }
    s.mismatch[index] = 0;
    false
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_unit(
    s: &mut State,
    api: &Api,
    list: &ID3D12GraphicsCommandList,
    d: &DispatchUpscale,
    mut src: Source,
    game_output: *mut c_void,
    shared: *mut *mut c_void,
    flags: u32,
    index: usize,
    physical: usize,
    wide: bool,
    mode: i32,
) -> bool {
    let settings = foveated::normalize(foveated::cvr_foveated_get_settings());
    let axis = foveated::eye_axis(physical);
    let wanted = foveated::center_region(settings, src.render_w, src.render_h, src.output_w, src.output_h, axis);
    let Some(eye_ref) = eye_state(s, api, list, &src, flags, index, wide, mode, settings, wanted) else {
        log("[foveated-fsr] the unit's state could not be made; turned off until the engine recreates its context\n");
        s.broken = true;
        return false;
    };
    if !cvr_gpu::command_resources::keep(list, &[eye_ref.raw()]) {
        s.fallback += 1;
        return false;
    }
    let eye = eye_ref.eye();
    if let Some(h) = &eye.half_output {
        src.output = h.as_raw();
    }
    eye.settings = settings;
    let prev = eye.centre_region;
    let reset_all = d.reset;
    let (moved, centre_reset, _saccade, shift) = foveated::compute_crop_step(reset_all, prev, wanted);
    if moved {
        eye.centre_region = wanted;
        eye.gpu.move_center(gpu_region(wanted), shift);
    } else {
        eye.gpu.move_center(gpu_region(prev), [0.0, 0.0]);
    }
    let fov_centre = 2.0 * ((d.camera_fov * 0.5).tan() * wanted.input_h as f32 / src.render_h as f32).atan();
    let periphery_size = eye.periphery_size;
    let periphery_input = eye.periphery_input;
    let mask = (eye.mask.as_ref().map_or(core::ptr::null_mut(), |m| m.as_raw()), eye.mask_size);
    let mut result = 1u32;
    let centre_handle = shared;
    // SAFETY: under STATE's lock; the handle's box lives as long as the context.
    let periphery_handle: *mut *mut c_void =
        s.periphery_contexts[index].as_mut().map_or(core::ptr::null_mut(), |c| &mut *c.handle as *mut *mut c_void);
    if !centre_handle.is_null() && !periphery_handle.is_null() {
        let jitter_periphery = [periphery_input[0] as f32 / src.render_w as f32, periphery_input[1] as f32 / src.render_h as f32];
        let prepared_centre = eye.gpu.prepare(list, &src, true);
        if !prepared_centre {
            log(&format!("[foveated-fsr] unit {index}: the centre's prepare failed\n"));
        }
        result = if prepared_centre {
            dispatch_region(
                api,
                centre_handle,
                d,
                eye.centre_textures,
                [wanted.input_w, wanted.input_h],
                [wanted.width, wanted.height],
                [1.0, 1.0],
                fov_centre,
                eye.first_centre || centre_reset,
                mask,
            )
        } else {
            1
        };
        if result == 0 {
            let prepared_periphery = eye.gpu.prepare(list, &src, false);
            if !prepared_periphery {
                log(&format!("[foveated-fsr] unit {index}: the periphery's prepare failed\n"));
            }
            result = if prepared_periphery {
                dispatch_region(
                    api,
                    periphery_handle,
                    d,
                    eye.periphery_textures,
                    periphery_input,
                    periphery_size,
                    jitter_periphery,
                    d.camera_fov,
                    eye.first_periphery || reset_all,
                    mask,
                )
            } else {
                1
            };
        }
    } else {
        static NO_CONTEXT: AtomicU32 = AtomicU32::new(0);
        if NO_CONTEXT.fetch_add(1, Relaxed) < 3 {
            log("[foveated-fsr] no context for this unit (the key was off when the engine created its upscaler?); the engine's dispatch\n");
        }
    }
    let composited = result == 0 && eye.gpu.composite(list, &src, settings.show_boundary);
    let copied = composited
        && match &eye.half_output {
            Some(h) => copy_half(list, h, game_output, index as u32 * src.output_w),
            None => true,
        };
    if !composited {
        log(&format!("[foveated-fsr] unit {index}: not composited (result {result})\n"));
    }
    if copied {
        eye.first_centre = false;
        eye.first_periphery = false;
        return true;
    }
    log(&format!("[foveated-fsr] the private dispatch of unit {index} failed (result {result}); the engine's dispatch, turned off until the engine recreates its context\n"));
    s.eyes[index] = None;
    s.broken = true;
    s.fallback += 1;
    false
}

/// A half of a side-by-side frame as a source of its own: the engine's textures with the half's base offsets.
fn half_source(full: &Source, eye: usize, low_motion: bool) -> Source {
    let (rw, ow) = (full.render_w / 2, full.output_w / 2);
    let e = eye as u32;
    Source {
        color: full.color,
        depth: full.depth,
        motion: full.motion,
        output: full.output,
        render_w: rw,
        render_h: full.render_h,
        output_w: ow,
        output_h: full.output_h,
        color_x: e * rw,
        color_y: 0,
        depth_x: e * rw,
        depth_y: 0,
        motion_x: e * if low_motion { rw } else { ow },
        motion_y: 0,
        motion_scale_x: full.motion_scale_x,
        motion_scale_y: full.motion_scale_y,
        low_motion,
        inverted: full.inverted,
    }
}

pub unsafe fn dispatch(api: &Api, description: *const u64, engine: *mut *mut c_void, second: *mut *mut c_void) -> bool {
    let m = mode();
    let flat_menu = GetMenuMode() != 0 && !crate::menu_lobby::cvr_menu_lobby_world_shown();
    if m == 0 || flat_menu {
        return false;
    }
    let side = crate::render_tls::view_side();
    let d = &*(description as *const DispatchUpscale);
    let list_raw = d.command_list;
    let Some(list) = ID3D12GraphicsCommandList::from_raw_borrowed(&list_raw) else {
        return false;
    };
    if list.GetType() != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return false;
    }
    let mut s = state();
    let Some(flags) = s.create_flags else {
        return false;
    };
    if !PROBED.swap(true, SeqCst) {
        probe(d, flags, side);
    }
    if s.broken || flags & FLAG_DISPLAY_RESOLUTION_MOTION != 0 {
        return false;
    }
    let Some(full) = source_of(d, flags) else {
        if DISPATCHES.fetch_add(1, Relaxed) % 600 == 0 {
            log("[foveated-fsr] unsupported inputs; the engine's dispatch\n");
        }
        s.fallback += 1;
        return false;
    };
    let wide = crate::engine_stereo::enabled() && full.output_w as f32 >= 1.4 * full.output_h as f32;
    if !wide && !(0..=1).contains(&side) {
        return false;
    }
    let _private_commands = cvr_host::probe::Internal::new();
    s.wide = wide;
    let game_output = full.output;
    let low_motion = full.low_motion;
    let units: Vec<(usize, usize, Source)> = if wide {
        (0..2usize).map(|e| (e, e, half_source(&full, e, low_motion))).collect()
    } else {
        let side = side as usize;
        vec![(side, physical_eye(side), full)]
    };
    // Prime unprimed contexts one per frame (1.5 s apart) using the engine's full-size description;
    // concurrent lazy first-dispatch setup in the same command list crashes amd_fidelityfx_upscaler_dx12.
    enum Prime {
        Periphery(usize),
        Second,
    }
    let next = units
        .iter()
        .find_map(|(i, _, _)| s.periphery_contexts[*i].as_ref().filter(|c| !c.primed).map(|_| Prime::Periphery(*i)))
        .or_else(|| (units.iter().any(|(i, _, _)| *i == 1) && !second.is_null() && !s.second_primed).then_some(Prime::Second));
    if let Some(next) = next {
        if tick() >= s.prime_not_before {
            let (handle, label): (*mut *mut c_void, String) = match &next {
                Prime::Periphery(i) => (
                    s.periphery_contexts[*i].as_mut().map_or(core::ptr::null_mut(), |c| &mut *c.handle as *mut *mut c_void),
                    format!("periphery {i}"),
                ),
                Prime::Second => (second, "the second eye's".to_string()),
            };
            log(&format!("[foveated-fsr] first dispatch of {label} context (the engine's description): before\n"));
            let r = (api.dispatch)(handle, description);
            log(&format!("[foveated-fsr] first dispatch of {label} context: result {r}\n"));
            match next {
                Prime::Periphery(i) => {
                    if let Some(c) = s.periphery_contexts[i].as_mut() {
                        c.primed = true;
                    }
                }
                Prime::Second => s.second_primed = true,
            }
            s.prime_not_before = tick() + 1500;
        }
        s.fallback += 1;
        return false;
    }
    let settings = foveated::normalize(foveated::cvr_foveated_get_settings());
    let mut waiting = false;
    for (index, physical, src) in &units {
        if layout_differs(&mut s, *index, src) {
            s.fallback += 1;
            return false;
        }
        let wanted = foveated::center_region(settings, src.render_w, src.render_h, src.output_w, src.output_h, foveated::eye_axis(*physical));
        let Some(r) = eye_state(&mut s, api, list, src, flags, *index, wide, m, settings, wanted) else {
            log("[foveated-fsr] the unit's state could not be made; turned off until the engine recreates its context\n");
            s.broken = true;
            return false;
        };
        waiting |= tick() < unsafe { r.eye() }.ready_at;
    }
    if waiting {
        s.fallback += 1;
        return false;
    }
    let mut ok = true;
    for (index, physical, src) in units {
        let shared = if index == 0 { engine } else { second };
        ok = ok && run_unit(&mut s, api, list, d, src, game_output, shared, flags, index, physical, wide, m);
    }
    if ok {
        s.engine_behind[if wide { 0 } else { side.max(0) as usize }] = true;
        s.active += 1;
        let n = s.active;
        if n == 1 || n % 4000 == 0 {
            log(&format!("[foveated-fsr] {n} private frames, {} fell back\n", s.fallback));
        }
    }
    ok
}

/// Returns a copy of `description` with `reset = true` when the engine's context needs a history reset.
pub unsafe fn native_prepare(description: *const u64) -> Option<NativeCopy> {
    if mode() == 0 && !HAS_EYES.load(Relaxed) {
        return None;
    }
    let mut s = state();
    let side = if s.wide { 0 } else { crate::render_tls::view_side() };
    if !(0..=1).contains(&side) {
        return None;
    }
    let side = side as usize;
    let units: &[usize] = if s.wide { &[0, 1] } else { core::slice::from_ref(&side) };
    for &i in units {
        if mode() == 0 {
            s.eyes[i] = None;
        } else if let Some(r) = &s.eyes[i] {
            let e = r.eye();
            e.first_centre = true;
            e.first_periphery = true;
        }
    }
    HAS_EYES.store(s.eyes.iter().any(Option::is_some), SeqCst);
    if !s.engine_behind[side] {
        return None;
    }
    s.engine_behind[side] = false;
    let mut copy = *(description as *const DispatchUpscale);
    copy.reset = true;
    Some(NativeCopy(copy))
}
pub struct NativeCopy(DispatchUpscale);
impl NativeCopy {
    pub fn as_ptr(&self) -> *const u64 {
        &self.0 as *const DispatchUpscale as *const u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_clamps_and_reports_status() {
        let prev = mode();
        set_mode(-5);
        assert_eq!(mode(), 0);
        assert_eq!(status().text, c"Foveated FSR: Off");

        set_mode(9);
        assert_eq!(mode(), 3);
        assert!(!status().engine_present);
        assert_eq!(status().text, c"Foveated FSR: waiting for FSR 3/4 upscaler");

        set_mode(prev);
    }
}
