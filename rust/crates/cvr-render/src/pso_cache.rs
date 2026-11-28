//! PIPELINE CACHE: the driver's compiled pipelines kept on disk by the port, one file per pipeline
//! (cache\pipelines\<key>.pso, ID3D12PipelineState::GetCachedBlob), and handed back as the description's CachedPSO
//! when the same pipeline is made in a later session, so the driver loads it instead of compiling it again.
//!
//! Every pipeline the device makes passes here: the engine's, the engine-stereo shader twins and engine single pass's
//! view-instanced pipelines (the hooks' "original" slots point at these functions). The driver's own shader cache
//! stopped keeping them (its file stuck at 256 MB): each session compiled them all again, 30-100 ms apiece (3.9 s of
//! single-pass pipelines in five minutes on foot), next to the jobs the frame waits for.
//!
//! The key hashes everything the pipeline is made of: the shaders' bytes, the root signature's serialised blob (as its
//! creation hook kept it), the states, the input layout's names, the formats, the views. A description the key cannot
//! cover (a root signature from before the hooks, stream output, a CachedPSO of the caller's own, an unknown stream
//! part) is made the way the device always made it. A blob the driver refuses (another driver, a description that
//! only hashes the same) is deleted and the pipeline compiled and stored again.
#![allow(unsafe_op_in_unsafe_fn)]

use core::ffi::{c_void, CStr};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D12::*;

type Stream = D3D12_PIPELINE_STATE_STREAM_DESC;
type Graphics = D3D12_GRAPHICS_PIPELINE_STATE_DESC;
type Compute = D3D12_COMPUTE_PIPELINE_STATE_DESC;
pub type CreateStreamFn = unsafe extern "system" fn(*mut c_void, *const Stream, *const GUID, *mut *mut c_void) -> HRESULT;
pub type CreateGraphicsFn = unsafe extern "system" fn(*mut c_void, *const Graphics, *const GUID, *mut *mut c_void) -> HRESULT;
pub type CreateComputeFn = unsafe extern "system" fn(*mut c_void, *const Compute, *const GUID, *mut *mut c_void) -> HRESULT;

/// The functions the hooks call as the device's own (their addresses, read per call like the original slots).
pub static CACHED_STREAM: CreateStreamFn = stream;
pub static CACHED_GRAPHICS: CreateGraphicsFn = graphics;
pub static CACHED_COMPUTE: CreateComputeFn = compute;

/// The switch (live): 0 makes every pipeline the way the device always did.
pub static ENABLED: AtomicU32 = AtomicU32::new(1);
/// Made from a stored blob / compiled with none stored / blobs stored / blobs the driver refused.
static LOADED: AtomicU64 = AtomicU64::new(0);
static COMPILED: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Descriptions the key could not cover (made without the cache).
static UNCOVERED: AtomicU64 = AtomicU64::new(0);

// ---- the key

/// Two FNV-1a lanes (different bases, the second rotated): a 128-bit name for a pipeline's description.
struct Hasher {
    a: u64,
    b: u64,
}
impl Hasher {
    fn new(kind: u32) -> Hasher {
        let mut h = Hasher { a: 0xCBF2_9CE4_8422_2325, b: 0x8422_2325_CBF2_9CE4 };
        h.u32(kind);
        h
    }
    fn bytes(&mut self, s: &[u8]) {
        for &c in s {
            self.a = (self.a ^ c as u64).wrapping_mul(0x0000_0100_0000_01B3);
            self.b = ((self.b ^ c as u64).wrapping_mul(0x0000_0100_0000_01B3)).rotate_left(7);
        }
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.u32(v as u32);
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn len(&mut self, n: usize) {
        self.bytes(&(n as u64).to_le_bytes());
    }
    fn key(&self) -> u128 {
        ((self.a as u128) << 64) | self.b as u128
    }

    unsafe fn code(&mut self, c: &D3D12_SHADER_BYTECODE) {
        if c.pShaderBytecode.is_null() || c.BytecodeLength == 0 {
            self.len(0);
            return;
        }
        self.len(c.BytecodeLength);
        self.bytes(core::slice::from_raw_parts(c.pShaderBytecode as *const u8, c.BytecodeLength));
    }
    /// The root signature's serialised blob; false when its creation predates the hook.
    unsafe fn root(&mut self, rs: *mut c_void) -> bool {
        if rs.is_null() {
            self.len(0);
            return true;
        }
        let n = crate::device_creation::cvr_root_signature_blob(rs, core::ptr::null_mut(), 0);
        if n == 0 {
            return false;
        }
        let mut blob = vec![0u8; n];
        if crate::device_creation::cvr_root_signature_blob(rs, blob.as_mut_ptr(), n) != n {
            return false;
        }
        self.len(n);
        self.bytes(&blob);
        true
    }
    fn blend(&mut self, b: &D3D12_BLEND_DESC) {
        self.i32(b.AlphaToCoverageEnable.0);
        self.i32(b.IndependentBlendEnable.0);
        for t in &b.RenderTarget {
            self.i32(t.BlendEnable.0);
            self.i32(t.LogicOpEnable.0);
            self.i32(t.SrcBlend.0);
            self.i32(t.DestBlend.0);
            self.i32(t.BlendOp.0);
            self.i32(t.SrcBlendAlpha.0);
            self.i32(t.DestBlendAlpha.0);
            self.i32(t.BlendOpAlpha.0);
            self.i32(t.LogicOp.0);
            self.u32(t.RenderTargetWriteMask as u32);
        }
    }
    fn rasterizer(&mut self, r: &D3D12_RASTERIZER_DESC) {
        self.i32(r.FillMode.0);
        self.i32(r.CullMode.0);
        self.i32(r.FrontCounterClockwise.0);
        self.i32(r.DepthBias);
        self.f32(r.DepthBiasClamp);
        self.f32(r.SlopeScaledDepthBias);
        self.i32(r.DepthClipEnable.0);
        self.i32(r.MultisampleEnable.0);
        self.i32(r.AntialiasedLineEnable.0);
        self.u32(r.ForcedSampleCount);
        self.i32(r.ConservativeRaster.0);
    }
    fn stencil_op(&mut self, s: &D3D12_DEPTH_STENCILOP_DESC) {
        self.i32(s.StencilFailOp.0);
        self.i32(s.StencilDepthFailOp.0);
        self.i32(s.StencilPassOp.0);
        self.i32(s.StencilFunc.0);
    }
    fn depth(&mut self, d: &D3D12_DEPTH_STENCIL_DESC) {
        self.i32(d.DepthEnable.0);
        self.i32(d.DepthWriteMask.0);
        self.i32(d.DepthFunc.0);
        self.i32(d.StencilEnable.0);
        self.u32(d.StencilReadMask as u32);
        self.u32(d.StencilWriteMask as u32);
        self.stencil_op(&d.FrontFace);
        self.stencil_op(&d.BackFace);
    }
    fn depth1(&mut self, d: &D3D12_DEPTH_STENCIL_DESC1) {
        self.i32(d.DepthEnable.0);
        self.i32(d.DepthWriteMask.0);
        self.i32(d.DepthFunc.0);
        self.i32(d.StencilEnable.0);
        self.u32(d.StencilReadMask as u32);
        self.u32(d.StencilWriteMask as u32);
        self.stencil_op(&d.FrontFace);
        self.stencil_op(&d.BackFace);
        self.i32(d.DepthBoundsTestEnable.0);
    }
    unsafe fn input(&mut self, l: &D3D12_INPUT_LAYOUT_DESC) -> bool {
        self.u32(l.NumElements);
        if l.NumElements == 0 {
            return true;
        }
        if l.pInputElementDescs.is_null() {
            return false;
        }
        for e in core::slice::from_raw_parts(l.pInputElementDescs, l.NumElements as usize) {
            if e.SemanticName.0.is_null() {
                return false;
            }
            self.bytes(CStr::from_ptr(e.SemanticName.0.cast()).to_bytes_with_nul());
            self.u32(e.SemanticIndex);
            self.i32(e.Format.0);
            self.u32(e.InputSlot);
            self.u32(e.AlignedByteOffset);
            self.i32(e.InputSlotClass.0);
            self.u32(e.InstanceDataStepRate);
        }
        true
    }
    fn targets(&mut self, count: u32, formats: &[windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT; 8]) {
        self.u32(count);
        for f in formats.iter().take((count as usize).min(8)) {
            self.i32(f.0);
        }
    }
    unsafe fn views(&mut self, v: &D3D12_VIEW_INSTANCING_DESC) -> bool {
        self.u32(v.ViewInstanceCount);
        self.i32(v.Flags.0);
        if v.ViewInstanceCount == 0 {
            return true;
        }
        if v.pViewInstanceLocations.is_null() {
            return false;
        }
        for l in core::slice::from_raw_parts(v.pViewInstanceLocations, v.ViewInstanceCount as usize) {
            self.u32(l.ViewportArrayIndex);
            self.u32(l.RenderTargetArrayIndex);
        }
        true
    }
}

fn root_of(p: &core::mem::ManuallyDrop<Option<ID3D12RootSignature>>) -> *mut c_void {
    p.as_ref().map_or(core::ptr::null_mut(), |r| r.as_raw())
}

unsafe fn graphics_key(d: &Graphics) -> Option<u128> {
    if d.CachedPSO.CachedBlobSizeInBytes != 0 || d.StreamOutput.NumEntries != 0 {
        return None;
    }
    let mut h = Hasher::new(1);
    if !h.root(root_of(&d.pRootSignature)) {
        return None;
    }
    for c in [&d.VS, &d.PS, &d.DS, &d.HS, &d.GS] {
        h.code(c);
    }
    h.blend(&d.BlendState);
    h.u32(d.SampleMask);
    h.rasterizer(&d.RasterizerState);
    h.depth(&d.DepthStencilState);
    if !h.input(&d.InputLayout) {
        return None;
    }
    h.i32(d.IBStripCutValue.0);
    h.i32(d.PrimitiveTopologyType.0);
    h.targets(d.NumRenderTargets, &d.RTVFormats);
    h.i32(d.DSVFormat.0);
    h.u32(d.SampleDesc.Count);
    h.u32(d.SampleDesc.Quality);
    h.u32(d.NodeMask);
    h.i32(d.Flags.0);
    Some(h.key())
}

unsafe fn compute_key(d: &Compute) -> Option<u128> {
    if d.CachedPSO.CachedBlobSizeInBytes != 0 {
        return None;
    }
    let mut h = Hasher::new(2);
    if !h.root(root_of(&d.pRootSignature)) {
        return None;
    }
    h.code(&d.CS);
    h.u32(d.NodeMask);
    h.i32(d.Flags.0);
    Some(h.key())
}

/// A stream's key, and where its CACHED_PSO part's payload sits (None: absent).
unsafe fn stream_key(d: &Stream) -> Option<(u128, Option<usize>)> {
    let mut h = Hasher::new(3);
    let mut covered = true;
    let mut cached_at = None;
    let walked = crate::pipeline_stream::walk(d, |ty, offset, value| {
        h.i32(ty);
        match D3D12_PIPELINE_STATE_SUBOBJECT_TYPE(ty) {
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE => covered &= h.root(read::<*mut c_void>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS => h.code(&read::<D3D12_SHADER_BYTECODE>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT => covered &= read::<D3D12_STREAM_OUTPUT_DESC>(value).NumEntries == 0,
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND => h.blend(&read::<D3D12_BLEND_DESC>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT
            | D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS => h.u32(read::<u32>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER => h.rasterizer(&read::<D3D12_RASTERIZER_DESC>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL => h.depth(&read::<D3D12_DEPTH_STENCIL_DESC>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1 => h.depth1(&read::<D3D12_DEPTH_STENCIL_DESC1>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT => covered &= h.input(&read::<D3D12_INPUT_LAYOUT_DESC>(value)),
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS => {
                let t = read::<D3D12_RT_FORMAT_ARRAY>(value);
                h.targets(t.NumRenderTargets, &t.RTFormats);
            }
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC => {
                let s = read::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(value);
                h.u32(s.Count);
                h.u32(s.Quality);
            }
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO => {
                covered &= read::<D3D12_CACHED_PIPELINE_STATE>(value).CachedBlobSizeInBytes == 0;
                cached_at = Some(offset);
            }
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING => covered &= h.views(&read::<D3D12_VIEW_INSTANCING_DESC>(value)),
            _ => covered = false,
        }
        covered
    });
    (walked && covered).then(|| (h.key(), cached_at))
}

unsafe fn read<T>(p: *const u8) -> T {
    core::ptr::read_unaligned(p as *const T)
}

// ---- the files

fn folder() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = cvr_host::paths::dir(cvr_host::paths::Folder::Root).join("cache").join("pipelines");
        let _ = std::fs::create_dir_all(&d);
        d
    })
}
fn path(key: u128) -> PathBuf {
    folder().join(format!("{key:032x}.pso"))
}
/// The keys stored, read from the folder once.
fn index() -> &'static Mutex<HashSet<u128>> {
    static INDEX: OnceLock<Mutex<HashSet<u128>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut keys = HashSet::new();
        if let Ok(dir) = std::fs::read_dir(folder()) {
            for e in dir.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if let Some(hex) = name.strip_suffix(".pso") {
                    if let Ok(k) = u128::from_str_radix(hex, 16) {
                        keys.insert(k);
                    }
                }
            }
        }
        cvr_host::log::write(&format!("[pso-cache] {} pipelines stored in {}\n", keys.len(), folder().display()));
        Mutex::new(keys)
    })
}
fn stored_blob(key: u128) -> Option<Vec<u8>> {
    if !index().lock().unwrap_or_else(|p| p.into_inner()).contains(&key) {
        return None;
    }
    std::fs::read(path(key)).ok().filter(|b| !b.is_empty())
}

enum Job {
    /// The pipeline's blob to write (one reference held for the writer).
    Store(u128, ID3D12PipelineState),
    Remove(u128),
}
// SAFETY: pipeline states are free-threaded.
unsafe impl Send for Job {}

/// The writer: blobs fetched and written off the creating threads, below normal priority; a summary line now and then.
fn writer() -> &'static Mutex<Sender<Job>> {
    static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let _ = std::thread::Builder::new().name("cvr pso cache".into()).spawn(move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let mut reported = [0u64; 5];
            loop {
                match rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(Job::Store(key, pso)) => {
                        // SAFETY: the live pipeline this job holds.
                        if let Ok(blob) = unsafe { pso.GetCachedBlob() } {
                            // SAFETY: the blob's own bytes.
                            let bytes = unsafe { core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
                            let at = path(key);
                            let tmp = at.with_extension("tmp");
                            if !bytes.is_empty() && std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &at).is_ok() {
                                index().lock().unwrap_or_else(|p| p.into_inner()).insert(key);
                                STORED.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    Ok(Job::Remove(key)) => {
                        index().lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
                        let _ = std::fs::remove_file(path(key));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let now = [LOADED.load(Relaxed), COMPILED.load(Relaxed), STORED.load(Relaxed), REFUSED.load(Relaxed), UNCOVERED.load(Relaxed)];
                if now != reported && (now[0] + now[1]) / 200 != (reported[0] + reported[1]) / 200 {
                    reported = now;
                    cvr_host::vlog_to!(cvr_host::log::write,
                        "[pso-cache] loaded {}, compiled {} (stored {}), refused {}, made without the cache {}\n",
                        now[0], now[1], now[2], now[3], now[4]
                    );
                }
            }
        });
        Mutex::new(tx)
    })
}
fn send(job: Job) {
    let _ = writer().lock().unwrap_or_else(|p| p.into_inner()).send(job);
}
/// A pipeline compiled now: its blob stored for the next session.
unsafe fn compiled(key: u128, hr: HRESULT, out: *mut *mut c_void) {
    COMPILED.fetch_add(1, Relaxed);
    if hr.is_err() || out.is_null() || (*out).is_null() {
        return;
    }
    let raw = *out;
    if let Some(pso) = ID3D12PipelineState::from_raw_borrowed(&raw) {
        send(Job::Store(key, pso.clone()));
    }
}
fn wanted(riid: *const GUID, out: *mut *mut c_void) -> bool {
    // SAFETY: the caller's IID.
    ENABLED.load(Relaxed) != 0 && !out.is_null() && !riid.is_null() && unsafe { *riid } == ID3D12PipelineState::IID
}
fn uncovered() {
    UNCOVERED.fetch_add(1, Relaxed);
}

// ---- the creations

fn original_stream() -> CreateStreamFn {
    // SAFETY: set at install, before any hook calls here.
    unsafe { core::mem::transmute(crate::pso_hooks::cvr_pso_original_stream.load(Acquire)) }
}
fn original_graphics() -> CreateGraphicsFn {
    // SAFETY: as above.
    unsafe { core::mem::transmute(crate::pso_hooks::cvr_pso_original_graphics.load(Acquire)) }
}
fn original_compute() -> CreateComputeFn {
    // SAFETY: as above.
    unsafe { core::mem::transmute(crate::pso_hooks::cvr_pso_original_compute.load(Acquire)) }
}

/// CreateGraphicsPipelineState through the cache.
///
/// # Safety
/// As the device's own.
pub unsafe extern "system" fn graphics(device: *mut c_void, desc: *const Graphics, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let original = original_graphics();
    let Some(d) = desc.as_ref().filter(|_| wanted(riid, out)) else { return original(device, desc, riid, out) };
    let Some(key) = graphics_key(d) else {
        uncovered();
        return original(device, desc, riid, out);
    };
    if let Some(blob) = stored_blob(key) {
        let mut with = core::mem::ManuallyDrop::new(core::ptr::read(d));
        with.CachedPSO = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: blob.as_ptr().cast(), CachedBlobSizeInBytes: blob.len() };
        let hr = original(device, &*with, riid, out);
        if hr.is_ok() {
            LOADED.fetch_add(1, Relaxed);
            return hr;
        }
        REFUSED.fetch_add(1, Relaxed);
        send(Job::Remove(key));
    }
    let hr = original(device, desc, riid, out);
    compiled(key, hr, out);
    hr
}

/// CreateComputePipelineState through the cache.
///
/// # Safety
/// As the device's own.
pub unsafe extern "system" fn compute(device: *mut c_void, desc: *const Compute, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let original = original_compute();
    let Some(d) = desc.as_ref().filter(|_| wanted(riid, out)) else { return original(device, desc, riid, out) };
    let Some(key) = compute_key(d) else {
        uncovered();
        return original(device, desc, riid, out);
    };
    if let Some(blob) = stored_blob(key) {
        let mut with = core::mem::ManuallyDrop::new(core::ptr::read(d));
        with.CachedPSO = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: blob.as_ptr().cast(), CachedBlobSizeInBytes: blob.len() };
        let hr = original(device, &*with, riid, out);
        if hr.is_ok() {
            LOADED.fetch_add(1, Relaxed);
            return hr;
        }
        REFUSED.fetch_add(1, Relaxed);
        send(Job::Remove(key));
    }
    let hr = original(device, desc, riid, out);
    compiled(key, hr, out);
    hr
}

/// CreatePipelineState (a stream) through the cache: the blob goes into the stream's CACHED_PSO part, or a part of
/// that type is added at the end.
///
/// # Safety
/// As the device's own.
pub unsafe extern "system" fn stream(device: *mut c_void, desc: *const Stream, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let original = original_stream();
    let Some(d) = desc.as_ref().filter(|_| wanted(riid, out)) else { return original(device, desc, riid, out) };
    let Some((key, cached_at)) = stream_key(d) else {
        uncovered();
        return original(device, desc, riid, out);
    };
    if let Some(blob) = stored_blob(key) {
        let cached = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: blob.as_ptr().cast(), CachedBlobSizeInBytes: blob.len() };
        // A pointer-aligned copy of the stream, with room for one more part (the type, padding, the payload).
        let size = d.SizeInBytes;
        let extra = if cached_at.is_some() { 0 } else { 8 + core::mem::size_of::<D3D12_CACHED_PIPELINE_STATE>() };
        let mut words = vec![0u64; (size + extra).div_ceil(8)];
        let bytes = words.as_mut_ptr() as *mut u8;
        core::ptr::copy_nonoverlapping(d.pPipelineStateSubobjectStream as *const u8, bytes, size);
        match cached_at {
            Some(at) => core::ptr::write_unaligned(bytes.add(at) as *mut D3D12_CACHED_PIPELINE_STATE, cached),
            None => {
                core::ptr::write_unaligned(bytes.add(size) as *mut i32, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO.0);
                core::ptr::write_unaligned(bytes.add(size + 8) as *mut D3D12_CACHED_PIPELINE_STATE, cached);
            }
        }
        let with = Stream { SizeInBytes: size + extra, pPipelineStateSubobjectStream: bytes.cast() };
        let hr = original(device, &with, riid, out);
        if hr.is_ok() {
            LOADED.fetch_add(1, Relaxed);
            return hr;
        }
        REFUSED.fetch_add(1, Relaxed);
        send(Job::Remove(key));
    }
    let hr = original(device, desc, riid, out);
    compiled(key, hr, out);
    hr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_the_shader_bytes_and_states() {
        let vs = [1u8, 2, 3, 4];
        let other = [1u8, 2, 3, 5];
        let mut d = Graphics {
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
            ..Default::default()
        };
        // SAFETY: a description whose parts are alive (no root signature: the key covers a null one).
        let a = unsafe { graphics_key(&d) }.unwrap();
        assert_eq!(Some(a), unsafe { graphics_key(&d) });
        d.VS.pShaderBytecode = other.as_ptr().cast();
        let b = unsafe { graphics_key(&d) }.unwrap();
        assert_ne!(a, b);
        d.VS.pShaderBytecode = vs.as_ptr().cast();
        d.RasterizerState.CullMode = D3D12_CULL_MODE_BACK;
        assert_ne!(Some(a), unsafe { graphics_key(&d) });
        // a description with its own blob is left to the device
        d.CachedPSO.CachedBlobSizeInBytes = 4;
        assert_eq!(None, unsafe { graphics_key(&d) });
    }

    #[test]
    fn a_stream_with_an_unknown_part_is_not_covered() {
        // VS then a part of type 63 (unknown): the walk refuses it
        let mut words = [0u64; 8];
        let b = words.as_mut_ptr() as *mut u8;
        // SAFETY: inside the local buffer.
        unsafe {
            core::ptr::write_unaligned(b as *mut i32, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS.0);
            core::ptr::write_unaligned(b.add(24) as *mut i32, 63);
        }
        let d = Stream { SizeInBytes: 32, pPipelineStateSubobjectStream: b.cast() };
        // SAFETY: the local stream.
        assert!(unsafe { stream_key(&d) }.is_none());
    }
}
