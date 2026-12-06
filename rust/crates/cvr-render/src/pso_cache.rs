//! PIPELINE CACHE: the driver's compiled pipelines kept on disk by the port (ID3D12PipelineState::GetCachedBlob), all
//! in one pack file (cache\pipelines\pso_cache.pack, see "the pack" below), and handed back as the description's
//! CachedPSO when the same pipeline is made in a later session, so the driver loads it instead of compiling it again.
//! The pack is read with one read at the first creation; before it, every pipeline was a file of its own
//! (cache\pipelines\<key>.pso, 8,000+ on Radeon, where the engine's pipeline library is refused), each opened at its
//! creation. Those files are still served while the writer copies them into the pack, and are left in place for a
//! build that reads them.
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
//! only hashes the same) is forgotten (a tombstone in the pack) and the pipeline compiled and stored again.
#![allow(unsafe_op_in_unsafe_fn)]

use core::ffi::{c_void, CStr};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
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

// ---- the pack

/// One file: a header ("CVRPSOPK", version u32, 0 u32), then records: the key (u128), the payload's length (u32), a
/// check (u64: FNV-1a over the key, the length and the payload), the payload. A record of length 0 is a tombstone: the
/// key's blob was refused and stays forgotten (a legacy file of that key included). The last record of a key wins.
///
/// A load stops at the first record that is short, longer than any blob, or fails its check: a crash mid-append tears
/// only the tail, and the writer cuts the file back there before it appends again (records written behind a torn one
/// would never be read). Only the writer thread touches the file; creations read the blobs from memory, so a
/// compaction (a fresh file renamed over the old one, at start once a quarter is dead) never meets a reader.
///
/// Only std: the module is self-contained, so its tests run without the plugin (pso_cache itself is built with
/// rust-build alone).
mod pack {
    use std::collections::{HashMap, HashSet};
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    pub(super) const PACK_NAME: &str = "pso_cache.pack";
    const PACK_MAGIC: &[u8; 8] = b"CVRPSOPK";
    const PACK_VERSION: u32 = 1;
    const PACK_HEADER: usize = 16;
    /// key, length, check.
    const RECORD_HEADER: usize = 16 + 4 + 8;
    /// No pipeline blob comes near this (Radeon's are 1-9 KB); a longer length is a torn or foreign record.
    const MAX_BLOB: usize = 16 << 20;
    /// A compaction at start once the dead records pass both.
    const COMPACT_DEAD_BYTES: u64 = 1 << 20;
    const COMPACT_DEAD_SHARE: u64 = 4;

    fn record_check(key: u128, payload: &[u8]) -> u64 {
        let mut h = 0xCBF2_9CE4_8422_2325u64;
        for &c in key.to_le_bytes().iter().chain(&(payload.len() as u32).to_le_bytes()).chain(payload) {
            h = (h ^ c as u64).wrapping_mul(0x0000_0100_0000_01B3);
        }
        h
    }
    fn pack_header() -> [u8; PACK_HEADER] {
        let mut h = [0u8; PACK_HEADER];
        h[..8].copy_from_slice(PACK_MAGIC);
        h[8..12].copy_from_slice(&PACK_VERSION.to_le_bytes());
        h
    }
    fn encode_record(key: u128, payload: &[u8]) -> Vec<u8> {
        let mut r = Vec::with_capacity(RECORD_HEADER + payload.len());
        r.extend_from_slice(&key.to_le_bytes());
        r.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        r.extend_from_slice(&record_check(key, payload).to_le_bytes());
        r.extend_from_slice(payload);
        r
    }

    /// What a pack held.
    #[derive(Default)]
    pub(super) struct Loaded {
        pub(super) blobs: HashMap<u128, Arc<[u8]>>,
        /// Keys whose last record is a tombstone.
        pub(super) removed: HashSet<u128>,
        /// Where the good records end; 0 when the file is no pack of this version (it is started again).
        pub(super) good: u64,
        /// The bytes of records a later one replaced, and of tombstones.
        pub(super) dead: u64,
        /// The bytes after `good` (a torn or corrupt tail, cut by the writer).
        pub(super) torn: u64,
        /// True when the pack existed (or failed to open with an error other than NotFound) so the
        /// writer must NOT truncate/overwrite it this session.
        pub(super) unreadable: bool,
    }
    impl Loaded {
        /// Each live key's record size, as the writer counts them.
        fn sizes(&self) -> HashMap<u128, u64> {
            self.blobs.iter().map(|(&k, b)| (k, (RECORD_HEADER + b.len()) as u64)).collect()
        }
    }
    fn parse_pack(bytes: &[u8]) -> Loaded {
        let mut l = Loaded::default();
        if bytes.len() < PACK_HEADER || bytes[..PACK_HEADER] != pack_header() {
            l.torn = bytes.len() as u64;
            return l;
        }
        let mut at = PACK_HEADER;
        let mut sizes: HashMap<u128, u64> = HashMap::new();
        while bytes.len() - at >= RECORD_HEADER {
            let key = u128::from_le_bytes(bytes[at..at + 16].try_into().unwrap());
            let len = u32::from_le_bytes(bytes[at + 16..at + 20].try_into().unwrap()) as usize;
            let check = u64::from_le_bytes(bytes[at + 20..at + 28].try_into().unwrap());
            if len > MAX_BLOB || bytes.len() - at - RECORD_HEADER < len {
                break;
            }
            let payload = &bytes[at + RECORD_HEADER..at + RECORD_HEADER + len];
            if record_check(key, payload) != check {
                break;
            }
            let size = (RECORD_HEADER + len) as u64;
            l.dead += sizes.remove(&key).unwrap_or(0);
            if len == 0 {
                l.blobs.remove(&key);
                l.removed.insert(key);
                l.dead += size;
            } else {
                l.blobs.insert(key, Arc::from(payload));
                l.removed.remove(&key);
                sizes.insert(key, size);
            }
            at += RECORD_HEADER + len;
        }
        l.good = at as u64;
        l.torn = (bytes.len() - at) as u64;
        l
    }
    /// The pack at `path`. Missing (`NotFound`) yields an empty `Loaded`; any other I/O error marks
    /// `unreadable = true` so the writer leaves the existing file untouched instead of truncating it.
    pub(super) fn load_pack(path: &Path) -> Loaded {
        match std::fs::read(path) {
            Ok(b) => parse_pack(&b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
            Err(_) => Loaded { unreadable: true, ..Loaded::default() },
        }
    }

    /// The pack's appending side (the writer thread's alone).
    pub(super) struct PackWriter {
        path: PathBuf,
        file: Option<File>,
        /// Where the next record goes.
        end: u64,
        /// Each live key's record size.
        pub(super) live: HashMap<u128, u64>,
        pub(super) dead: u64,
    }
    impl PackWriter {
        /// Opens (or makes) the pack `loaded` was read from, its torn tail cut.
        pub(super) fn open(path: &Path, loaded: &Loaded) -> std::io::Result<PackWriter> {
            if loaded.unreadable {
                return Err(std::io::Error::other("pack was unreadable at load"));
            }
            let mut w = PackWriter { path: path.to_path_buf(), file: None, end: 0, live: loaded.sizes(), dead: loaded.dead };
            if loaded.good < PACK_HEADER as u64 {
                w.live.clear();
                w.dead = 0;
            }
            w.reopen(loaded.good)?;
            Ok(w)
        }
        /// The file opened again at `good` (anything after it cut; below a header, a new header written).
        fn reopen(&mut self, good: u64) -> std::io::Result<()> {
            self.file = None;
            let mut o = OpenOptions::new();
            o.read(true).write(true).create(true).truncate(false);
            // One writer per pack: other handles may read it, never write it. A second game process (one still
            // closing) fails here and keeps to the per-pipeline files, instead of cutting this one's tail under it.
            #[cfg(windows)]
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0x1 /* FILE_SHARE_READ */);
            let mut f = o.open(&self.path)?;
            let good = if good >= PACK_HEADER as u64 { good } else { 0 };
            if f.metadata()?.len() != good {
                f.set_len(good)?;
            }
            f.seek(SeekFrom::Start(good))?;
            self.end = good;
            if good == 0 {
                f.write_all(&pack_header())?;
                self.end = PACK_HEADER as u64;
            }
            self.file = Some(f);
            Ok(())
        }
        fn write(&mut self, key: u128, payload: &[u8]) -> std::io::Result<()> {
            let record = encode_record(key, payload);
            let f = self.file.as_mut().ok_or_else(|| std::io::Error::other("pack closed"))?;
            // One write per record on an unbuffered file: a hard exit loses nothing written, a crash tears one record.
            if let Err(e) = f.write_all(&record) {
                // a part written: cut it, so the next record starts where a load stops reading
                let _ = f.set_len(self.end).and_then(|_| f.seek(SeekFrom::Start(self.end)).map(|_| ()));
                return Err(e);
            }
            self.end += record.len() as u64;
            let size = record.len() as u64;
            if payload.is_empty() {
                self.dead += self.live.remove(&key).unwrap_or(0) + size;
            } else {
                self.dead += self.live.insert(key, size).unwrap_or(0);
            }
            Ok(())
        }
        pub(super) fn append(&mut self, key: u128, payload: &[u8]) -> std::io::Result<()> {
            if payload.is_empty() || payload.len() > MAX_BLOB {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
            }
            self.write(key, payload)
        }
        /// A tombstone: the key's blob refused.
        pub(super) fn remove(&mut self, key: u128) -> std::io::Result<()> {
            self.write(key, &[])
        }
        fn live_bytes(&self) -> u64 {
            self.live.values().sum()
        }
        pub(super) fn is_open(&self) -> bool {
            self.file.is_some()
        }
        pub(super) fn wants_compaction(&self) -> bool {
            self.dead > COMPACT_DEAD_BYTES && self.dead * COMPACT_DEAD_SHARE > self.live_bytes() + self.dead
        }
        /// The pack written again with `blobs` alone (a new file renamed over the old one; the old one stays if that fails).
        pub(super) fn compact(&mut self, blobs: &[(u128, Arc<[u8]>)]) -> std::io::Result<()> {
            let mut name = self.path.file_name().unwrap_or_default().to_os_string();
            name.push(".tmp");
            let tmp = self.path.with_file_name(name);
            let written = (|| {
                let mut f = File::create(&tmp)?;
                let mut out = Vec::with_capacity(PACK_HEADER + blobs.iter().map(|(_, b)| RECORD_HEADER + b.len()).sum::<usize>());
                out.extend_from_slice(&pack_header());
                for (key, blob) in blobs {
                    out.extend_from_slice(&encode_record(*key, blob));
                }
                f.write_all(&out)?;
                f.sync_all()?;
                Ok::<u64, std::io::Error>(out.len() as u64)
            })();
            let end = match written {
                Ok(end) => end,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            };
            self.file = None; // the rename replaces the file: no handle of ours on it
            if let Err(e) = std::fs::rename(&tmp, &self.path) {
                let _ = std::fs::remove_file(&tmp);
                self.reopen(self.end)?;
                return Err(e);
            }
            self.live = blobs.iter().map(|(k, b)| (*k, (RECORD_HEADER + b.len()) as u64)).collect();
            self.dead = 0;
            self.reopen(end)
        }
    }

    /// The per-pipeline files of earlier builds in `dir`: their keys (empty files and .tmp leftovers skipped).
    pub(super) fn legacy_keys(dir: &Path) -> Vec<u128> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let key = u128::from_str_radix(name.to_str()?.strip_suffix(".pso")?, 16).ok()?;
                e.metadata().ok().filter(|m| m.len() != 0).map(|_| key)
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        struct Dir(PathBuf);
        impl Dir {
            fn new(name: &str) -> Dir {
                let d = std::env::temp_dir().join(format!("cvr-pso-pack-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&d);
                std::fs::create_dir_all(&d).unwrap();
                Dir(d)
            }
            fn pack(&self) -> PathBuf {
                self.0.join(PACK_NAME)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        fn blob(seed: u8, len: usize) -> Vec<u8> {
            (0..len).map(|i| seed.wrapping_add(i as u8).wrapping_mul(31)).collect()
        }
        fn get(l: &Loaded, key: u128) -> Option<Vec<u8>> {
            l.blobs.get(&key).map(|b| b.to_vec())
        }

        #[test]
        fn pack_round_trip() {
            let d = Dir::new("round-trip");
            let mut w = PackWriter::open(&d.pack(), &load_pack(&d.pack())).unwrap();
            w.append(1, &blob(1, 954)).unwrap();
            w.append(u128::MAX, &blob(2, 8894)).unwrap();
            w.append(0x0123_4567_89ab_cdef_0011_2233_4455_6677, &blob(3, 1)).unwrap();
            drop(w);
            let l = load_pack(&d.pack());
            assert_eq!(l.blobs.len(), 3);
            assert_eq!(get(&l, 1), Some(blob(1, 954)));
            assert_eq!(get(&l, u128::MAX), Some(blob(2, 8894)));
            assert_eq!(get(&l, 0x0123_4567_89ab_cdef_0011_2233_4455_6677), Some(blob(3, 1)));
            assert_eq!((l.dead, l.torn), (0, 0));
            assert_eq!(l.good, std::fs::metadata(d.pack()).unwrap().len());
            // an empty or oversized blob is never written (length 0 is the tombstone)
            let mut w = PackWriter::open(&d.pack(), &l).unwrap();
            assert!(w.append(9, &[]).is_err());
            assert!(w.append(9, &vec![0u8; MAX_BLOB + 1]).is_err());
            drop(w);
            assert_eq!(load_pack(&d.pack()).blobs.len(), 3);
        }

        #[test]
        fn one_writer_per_pack_while_readers_still_read() {
            let d = Dir::new("one-writer");
            let mut w = PackWriter::open(&d.pack(), &Loaded::default()).unwrap();
            w.append(1, &blob(1, 40)).unwrap();
            // another process's load reads the pack, its writer is refused (it keeps to the per-pipeline files)
            let l = load_pack(&d.pack());
            assert_eq!(get(&l, 1), Some(blob(1, 40)));
            assert!(PackWriter::open(&d.pack(), &l).is_err());
            // the first writer is untouched and goes on appending
            w.append(2, &blob(2, 40)).unwrap();
            drop(w);
            let l = load_pack(&d.pack());
            assert_eq!((l.blobs.len(), l.torn), (2, 0));
            // with the first writer gone, a new one opens
            assert!(PackWriter::open(&d.pack(), &l).is_ok());
        }

        #[test]
        fn a_missing_or_foreign_file_starts_a_new_pack() {
            let d = Dir::new("foreign");
            let l = load_pack(&d.pack());
            assert!(l.blobs.is_empty() && l.good == 0);
            std::fs::write(d.pack(), b"not a pack at all, some other build's file").unwrap();
            let l = load_pack(&d.pack());
            assert!(l.blobs.is_empty() && l.good == 0 && l.torn > 0);
            let mut w = PackWriter::open(&d.pack(), &l).unwrap();
            w.append(5, &blob(5, 100)).unwrap();
            drop(w);
            let l = load_pack(&d.pack());
            assert_eq!(get(&l, 5), Some(blob(5, 100)));
            assert_eq!(l.torn, 0);
            // another version's header is not read either
            let mut bytes = std::fs::read(d.pack()).unwrap();
            bytes[8] = 2;
            assert!(parse_pack(&bytes).blobs.is_empty());
        }

        #[test]
        fn a_torn_tail_is_cut_and_later_records_survive() {
            let d = Dir::new("torn");
            let mut w = PackWriter::open(&d.pack(), &Loaded::default()).unwrap();
            w.append(1, &blob(1, 500)).unwrap();
            w.append(2, &blob(2, 700)).unwrap();
            drop(w);
            let whole = std::fs::read(d.pack()).unwrap();
            // every cut inside the second record keeps the first, and a write after the recovery is read back
            for cut in [whole.len() - 1, whole.len() - 700, whole.len() - 700 - RECORD_HEADER + 3] {
                std::fs::write(d.pack(), &whole[..cut]).unwrap();
                let l = load_pack(&d.pack());
                assert_eq!(l.blobs.len(), 1, "cut at {cut}");
                assert_eq!(get(&l, 1), Some(blob(1, 500)));
                assert!(l.torn > 0);
                let mut w = PackWriter::open(&d.pack(), &l).unwrap();
                w.append(3, &blob(3, 300)).unwrap();
                drop(w);
                let l = load_pack(&d.pack());
                assert_eq!(l.torn, 0, "cut at {cut}");
                assert_eq!(get(&l, 1), Some(blob(1, 500)));
                assert_eq!(get(&l, 3), Some(blob(3, 300)));
                assert_eq!(get(&l, 2), None);
            }
            // a header torn short starts the pack again
            std::fs::write(d.pack(), &whole[..PACK_HEADER - 3]).unwrap();
            let l = load_pack(&d.pack());
            assert_eq!(l.good, 0);
            let mut w = PackWriter::open(&d.pack(), &l).unwrap();
            w.append(4, &blob(4, 10)).unwrap();
            drop(w);
            assert_eq!(get(&load_pack(&d.pack()), 4), Some(blob(4, 10)));
        }

        #[test]
        fn a_corrupt_record_stops_the_load_there() {
            let d = Dir::new("corrupt");
            let mut w = PackWriter::open(&d.pack(), &Loaded::default()).unwrap();
            w.append(1, &blob(1, 64)).unwrap();
            w.append(2, &blob(2, 64)).unwrap();
            w.append(3, &blob(3, 64)).unwrap();
            drop(w);
            let mut bytes = std::fs::read(d.pack()).unwrap();
            let second = PACK_HEADER + RECORD_HEADER + 64;
            // a flipped payload bit in the second record: the first alone is kept
            bytes[second + RECORD_HEADER + 10] ^= 0x40;
            let l = parse_pack(&bytes);
            assert_eq!((l.blobs.len(), l.good as usize), (1, second));
            assert_eq!(get(&l, 1), Some(blob(1, 64)));
            // a length past any blob, too
            let mut bytes = std::fs::read(d.pack()).unwrap();
            bytes[second + 16..second + 20].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(parse_pack(&bytes).good as usize, second);
            // a flipped key bit fails the check as well
            let mut bytes = std::fs::read(d.pack()).unwrap();
            bytes[second] ^= 1;
            assert_eq!(parse_pack(&bytes).good as usize, second);
        }

        #[test]
        fn the_last_record_wins_and_tombstones_persist() {
            let d = Dir::new("tombstone");
            let mut w = PackWriter::open(&d.pack(), &Loaded::default()).unwrap();
            w.append(1, &blob(1, 100)).unwrap();
            w.append(2, &blob(2, 100)).unwrap();
            w.append(1, &blob(9, 50)).unwrap();
            w.remove(2).unwrap();
            w.remove(77).unwrap(); // a key never stored: a tombstone all the same (a legacy file of it stays forgotten)
            let dead = w.dead;
            drop(w);
            let l = load_pack(&d.pack());
            assert_eq!(get(&l, 1), Some(blob(9, 50)));
            assert_eq!(get(&l, 2), None);
            assert!(l.removed.contains(&2) && l.removed.contains(&77) && !l.removed.contains(&1));
            assert_eq!(l.dead, dead);
            assert_eq!(l.dead, (RECORD_HEADER + 100) as u64 * 2 + RECORD_HEADER as u64 * 2);
            // stored again after its refusal: back
            let mut w = PackWriter::open(&d.pack(), &l).unwrap();
            w.append(2, &blob(4, 30)).unwrap();
            drop(w);
            let l = load_pack(&d.pack());
            assert_eq!(get(&l, 2), Some(blob(4, 30)));
            assert!(!l.removed.contains(&2));
        }

        #[test]
        fn compaction_keeps_the_live_blobs_alone() {
            let d = Dir::new("compact");
            let mut w = PackWriter::open(&d.pack(), &Loaded::default()).unwrap();
            // a driver update: every blob refused and stored again
            for k in 0..200u128 {
                w.append(k, &blob(k as u8, 8000)).unwrap();
            }
            for k in 0..200u128 {
                w.remove(k).unwrap();
                if k % 2 == 0 {
                    w.append(k, &blob(k as u8 ^ 0x55, 6000)).unwrap();
                }
            }
            assert!(w.wants_compaction());
            let before = std::fs::metadata(d.pack()).unwrap().len();
            let l = load_pack(&d.pack());
            let live: Vec<(u128, Arc<[u8]>)> = l.blobs.iter().map(|(&k, b)| (k, b.clone())).collect();
            w.compact(&live).unwrap();
            assert!(!w.wants_compaction());
            // appending after the compaction goes to the new file
            w.append(1000, &blob(7, 77)).unwrap();
            drop(w);
            assert!(!d.0.join(format!("{PACK_NAME}.tmp")).exists());
            let after = load_pack(&d.pack());
            assert!(std::fs::metadata(d.pack()).unwrap().len() < before / 2);
            assert_eq!(after.blobs.len(), 101);
            assert_eq!(after.dead, 0);
            for k in (0..200u128).step_by(2) {
                assert_eq!(get(&after, k), Some(blob(k as u8 ^ 0x55, 6000)));
            }
            assert_eq!(get(&after, 1000), Some(blob(7, 77)));
            // (tombstones go with a compaction: a refused key's legacy file is deleted at its refusal)
            assert!(after.removed.is_empty());
        }

        #[test]
        fn legacy_files_are_found_and_copied_in() {
            let d = Dir::new("legacy");
            let files = [(0xabcu128, blob(1, 954)), (u128::MAX, blob(2, 3000))];
            for (k, b) in &files {
                std::fs::write(d.0.join(format!("{k:032x}.pso")), b).unwrap();
            }
            // not pipelines: an empty file, a writer's leftover, another name
            std::fs::write(d.0.join(format!("{:032x}.pso", 7u128)), b"").unwrap();
            std::fs::write(d.0.join(format!("{:032x}.tmp", 8u128)), b"x").unwrap();
            std::fs::write(d.0.join("notes.pso"), b"x").unwrap();
            let mut keys = legacy_keys(&d.0);
            keys.sort();
            assert_eq!(keys, vec![0xabc, u128::MAX]);
            // the fallback: no pack yet, the legacy files serve; the writer copies them in and leaves them in place
            let l = load_pack(&d.pack());
            assert!(l.blobs.is_empty());
            let mut w = PackWriter::open(&d.pack(), &l).unwrap();
            for k in &keys {
                w.append(*k, &std::fs::read(d.0.join(format!("{k:032x}.pso"))).unwrap()).unwrap();
            }
            drop(w);
            let l = load_pack(&d.pack());
            for (k, b) in &files {
                assert_eq!(get(&l, *k), Some(b.clone()));
                assert!(d.0.join(format!("{k:032x}.pso")).exists());
            }
            // the pack itself is not a legacy file
            assert_eq!(legacy_keys(&d.0).len(), 2);
        }
    }
}
use pack::{legacy_keys, load_pack, Loaded, PackWriter, PACK_NAME};

// ---- the files

fn folder() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = cvr_host::paths::dir(cvr_host::paths::Folder::Root).join("cache").join("pipelines");
        let _ = std::fs::create_dir_all(&d);
        d
    })
}
/// A legacy pipeline file (an earlier build's, or one written while the pack cannot be opened).
fn path(key: u128) -> PathBuf {
    folder().join(format!("{key:032x}.pso"))
}

/// Where a stored blob is.
enum Blob {
    Packed(Arc<[u8]>),
    /// Its legacy file, until the writer copies it into the pack.
    Legacy,
}
/// The writer's start: the pack as loaded, and the legacy keys to copy in.
struct Start {
    loaded: Loaded,
    legacy: Vec<u128>,
}
static START: Mutex<Option<Start>> = Mutex::new(None);

/// The blobs stored, read once (the pack, then the legacy files it does not hold). Only the writer changes it.
fn index() -> &'static Mutex<HashMap<u128, Blob>> {
    static INDEX: OnceLock<Mutex<HashMap<u128, Blob>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let t = std::time::Instant::now();
        let mut loaded = load_pack(&folder().join(PACK_NAME));
        let mut blobs: HashMap<u128, Blob> = loaded.blobs.iter().map(|(&k, b)| (k, Blob::Packed(b.clone()))).collect();
        let mut legacy = legacy_keys(folder());
        legacy.retain(|k| !blobs.contains_key(k) && !loaded.removed.contains(k));
        for &k in &legacy {
            blobs.insert(k, Blob::Legacy);
        }
        cvr_host::log::write(&format!(
            "[pso-cache] {} pipelines stored in {} ({} in the pack, {} in legacy files, {} KB dead, {} B torn), {:.1} ms\n",
            blobs.len(),
            folder().display(),
            loaded.blobs.len(),
            legacy.len(),
            loaded.dead / 1024,
            loaded.torn,
            t.elapsed().as_secs_f64() * 1e3
        ));
        loaded.removed.clear();
        *START.lock().unwrap_or_else(|p| p.into_inner()) = Some(Start { loaded, legacy });
        // the writer copies the legacy files in (and compacts) now rather than at the first pipeline compiled
        let _ = writer();
        Mutex::new(blobs)
    })
}
fn stored_blob(key: u128) -> Option<Arc<[u8]>> {
    match index().lock().unwrap_or_else(|p| p.into_inner()).get(&key)? {
        Blob::Packed(b) => return Some(b.clone()),
        Blob::Legacy => {}
    }
    std::fs::read(path(key)).ok().filter(|b| !b.is_empty()).map(Arc::from)
}

enum Job {
    /// The pipeline's blob to write (one reference held for the writer).
    Store(u128, ID3D12PipelineState),
    Remove(u128),
}
// SAFETY: pipeline states are free-threaded.
unsafe impl Send for Job {}

/// The writer's start: the pack opened (its torn tail cut), the legacy files copied in, a compaction if due.
fn open_pack() -> Option<PackWriter> {
    let _ = index(); // the load (it may be this thread that runs it)
    let start = START.lock().unwrap_or_else(|p| p.into_inner()).take()?;
    let at = folder().join(PACK_NAME);
    let mut w = match PackWriter::open(&at, &start.loaded) {
        Ok(w) => w,
        Err(e) => {
            cvr_host::log::write(&format!("[pso-cache] the pack {} cannot be opened ({e}): one file per pipeline\n", at.display()));
            return None;
        }
    };
    drop(start.loaded);
    let mut copied = 0usize;
    for key in start.legacy {
        let Ok(bytes) = std::fs::read(path(key)) else { continue };
        if bytes.is_empty() || w.append(key, &bytes).is_err() {
            continue;
        }
        let mut index = index().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(b @ Blob::Legacy) = index.get_mut(&key) {
            *b = Blob::Packed(Arc::from(bytes));
        }
        copied += 1;
    }
    if w.wants_compaction() {
        let dead = w.dead;
        let blobs: Vec<(u128, Arc<[u8]>)> = {
            let index = index().lock().unwrap_or_else(|p| p.into_inner());
            w.live.keys().filter_map(|k| match index.get(k) {
                Some(Blob::Packed(b)) => Some((*k, b.clone())),
                _ => None,
            }).collect()
        };
        match w.compact(&blobs) {
            Ok(()) => cvr_host::log::write(&format!("[pso-cache] pack compacted: {} KB dead dropped, {} pipelines\n", dead / 1024, blobs.len())),
            Err(e) => {
                cvr_host::log::write(&format!("[pso-cache] pack compaction failed ({e}); the pack kept as it was\n"));
                if !w.is_open() {
                    return None;
                }
            }
        }
    }
    if copied != 0 {
        cvr_host::log::write(&format!("[pso-cache] {copied} legacy pipeline files copied into the pack\n"));
    }
    Some(w)
}

/// The writer: the pack's one owner. Blobs fetched and written off the creating threads, below normal priority; a
/// summary line now and then.
fn writer() -> &'static Mutex<Sender<Job>> {
    static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let _ = std::thread::Builder::new().name("cvr pso cache".into()).spawn(move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let mut pack = open_pack();
            let mut reported = [0u64; 5];
            loop {
                match rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(Job::Store(key, pso)) => {
                        // SAFETY: the live pipeline this job holds.
                        if let Ok(blob) = unsafe { pso.GetCachedBlob() } {
                            // SAFETY: the blob's own bytes.
                            let bytes = unsafe { core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
                            let stored = match pack.as_mut() {
                                Some(w) => w.append(key, bytes).is_ok().then(|| Blob::Packed(Arc::from(bytes))),
                                None => {
                                    let at = path(key);
                                    let tmp = at.with_extension("tmp");
                                    (!bytes.is_empty() && std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &at).is_ok()).then_some(Blob::Legacy)
                                }
                            };
                            if let Some(b) = stored {
                                index().lock().unwrap_or_else(|p| p.into_inner()).insert(key, b);
                                STORED.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    Ok(Job::Remove(key)) => {
                        index().lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
                        if let Some(w) = pack.as_mut() {
                            let _ = w.remove(key);
                        }
                        // a refused legacy file goes too (as before the pack), so no compaction brings it back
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
