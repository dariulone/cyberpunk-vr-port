//! DLSS 5 FOVEATED NEURAL RENDERING on each eye after the game's DLSS -- experimental, off at every start.
//!
//! WHERE IT RIDES. A MinHook on the core NGX dispatcher (`_nvngx.dll!NVSDK_NGX_D3D12_EvaluateFeature`): when the
//! game's DLSS evaluate returns, its Output, MotionVectors and Depth are filled and the command list is still
//! recording, so Foveated NR and its colour codec are appended to the same list. Hooks go in only once the switch
//! is enabled (`on_present`); before that nothing here runs.
//!
//! FOVEATED + WORKING-SCALE OPTIMIZATIONS (combining iPowerTech DFR + Vodka DLSS 5 + D3D12 batching):
//! - Spatial foveated crop (`foveated_nr::nr_crop`): runs NR only on a centered/gaze-tracked crop of each eye
//!   (default 50%x50% = 4x fewer pixels) with smooth 4-edge interior feathering; moving the crop keeps constant
//!   dimensions (zero context churn) and shifts cropped motion vectors (`R16G16_FLOAT`) or resets on >60% saccades.
//! - Working resolution scale (`100%/75%/50%/25%`, default 75%): encodes an even-aligned proxy via a 4-tap box
//!   filter and evaluates DLSS 5 at `work_w x work_h` while keeping native render-res Depth & MotionVectors.
//! - Vodka hue-preserving Linear Ratio Resolve codec (`1 / sqrt(m^2 + 1)` encode, `(before+K)*(given+K)/(shown+K)-K`
//!   decode with `K=0.05`): preserves 100% of Cyberpunk's full-res DLSS sharpness & HDR neon hues even at 75%/50%
//!   working scale and 8-bit `RGBA8_UNORM` proxy (half VRAM & half bandwidth, auto-fallback to `RGBA16F`).
//! - Batched D3D12 barriers (`proxy` rests in `SRV`, `result` and `motion_copy` rest in `UAV`), GPU-fence-safe
//!   texture retention (`cvr_gpu::command_resources::keep`), automatic idle/superseded VRAM reclaim with
//!   `FreeMemOnReleaseFeature = 1`, `cvr_nr_shutdown` (`Shutdown1`), menu skip, and auto-rebuild on preset/style change.
#![allow(non_upper_case_globals, unsafe_op_in_unsafe_fn)]
use core::ffi::{c_char, c_void, CStr};
use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory4, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

pub use crate::foveated_nr::EyeArea;

// ---- exports: switch & tuning knobs (start off at every launch for safety) -----------------------------------------

#[no_mangle]
pub static mut CyberpunkVR_NrEnable: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrPreset: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrStyle: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrIntensity: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrLocalTone: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrLocalStructure: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrSkinStructure: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrAutoMask: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrPaperWhite: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrColorStrength: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrMVecScaleMode: i32 = 1;
#[no_mangle]
pub static mut CyberpunkVR_NrMotionScaleX: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrMotionScaleY: f32 = 1.0;
#[no_mangle]
pub static mut CyberpunkVR_NrDepthConversion: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrReset: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrAlternateEyes: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrArmed: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrInited: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrContexts: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrDisabled: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrFault: i32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrCreateResult: u32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrLastResult: u32 = 0;
#[no_mangle]
pub static mut CyberpunkVR_NrEvals: [u32; 2] = [0; 2];
#[no_mangle]
pub static mut CyberpunkVR_NrPassesPerSec: f32 = 0.0;
#[no_mangle]
pub static mut CyberpunkVR_NrFrameStats: [f32; 3] = [0.0; 3];
#[no_mangle]
pub static mut CyberpunkVR_NrGpuMs: [f32; 6] = [0.0; 6];

macro_rules! get {
    ($name:ident) => {{
        // SAFETY: exported static alive for process lifetime.
        #[allow(unused_unsafe)]
        let v = unsafe { core::ptr::read_volatile(&raw const $name) };
        v
    }};
}
macro_rules! put {
    ($name:ident, $value:expr) => {{
        let v = $value;
        // SAFETY: as get!.
        #[allow(unused_unsafe)]
        unsafe {
            core::ptr::write_volatile(&raw mut $name, v)
        }
    }};
}

extern "C" {
    static CyberpunkVR_XrRateLog: i32;
}

#[cfg(feature = "rust-build")]
fn in_menu() -> bool {
    crate::cpp_services::cvr_cpp_menu_mode() != 0
}
#[cfg(not(feature = "rust-build"))]
fn in_menu() -> bool {
    false
}

fn log(text: &str) {
    cvr_host::log::write(text);
}
fn fault(reason: i32) {
    put!(CyberpunkVR_NrFault, reason);
    put!(CyberpunkVR_NrDisabled, 1);
}

const NGX_MODULES: [PCWSTR; 2] = [w!("_nvngx.dll"), w!("nvngx.dll")];
const GUARD_FAULT_CREATE: u32 = 0xDEAD_0003;
const GUARD_FAULT_RELEASE: u32 = 0xDEAD_0004;
/// Presents after a superseded/disabled context's last run before releasing its NGX handle & VRAM.
const IDLE_FRAMES: u32 = 60;
/// Highlight ratio guard for Vodka Linear Ratio Resolve (3.0 preserves Cyberpunk HDR neon brightness without blowup).
const RATIO_MAX_LUMA: f32 = 3.0;
const REINHARD_MAX_LUMA: f32 = 4.0;

fn ngx_failed(r: u32) -> bool {
    r & 0xFFF0_0000 == 0xBAD0_0000
}

// ---- NGX parameter block (measured MSVC vtable order) --------------------------------------------------------------

#[derive(Clone, Copy)]
struct Params(*mut c_void);
impl Params {
    unsafe fn slot(&self, offset: usize) -> usize {
        let vtbl = *(self.0 as *const *const u8);
        *(vtbl.add(offset) as *const usize)
    }
    unsafe fn set_ptr(&self, name: &CStr, v: *mut c_void) {
        let f: extern "C" fn(*mut c_void, *const c_char, *mut c_void) = core::mem::transmute(self.slot(0x00));
        f(self.0, name.as_ptr(), v)
    }
    unsafe fn set_uint(&self, name: &CStr, v: u32) {
        let f: extern "C" fn(*mut c_void, *const c_char, u32) = core::mem::transmute(self.slot(0x18));
        f(self.0, name.as_ptr(), v)
    }
    unsafe fn set_float(&self, name: &CStr, v: f32) {
        let f: extern "C" fn(*mut c_void, *const c_char, f32) = core::mem::transmute(self.slot(0x30));
        f(self.0, name.as_ptr(), v)
    }
    unsafe fn get_float_bits(&self, name: &CStr, out: &mut u64) -> u32 {
        let f: extern "C" fn(*mut c_void, *const c_char, *mut u64) -> u32 = core::mem::transmute(self.slot(0x70));
        f(self.0, name.as_ptr(), out)
    }
}

unsafe fn read_resource(params: *const c_void, key: &CStr) -> Option<(ID3D12Resource, D3D12_RESOURCE_DESC)> {
    if params.is_null() {
        return None;
    }
    let vtbl = cvr_engine::code::read::<usize>(params as usize)?;
    let getter = cvr_engine::code::read::<usize>(vtbl + 0x48)?;
    let mut out: *mut c_void = core::ptr::null_mut();
    cvr_engine::code::guarded_call4(
        getter,
        params.cast_mut(),
        key.as_ptr().cast_mut().cast(),
        (&raw mut out).cast(),
        core::ptr::null_mut(),
    )?;
    let r = ID3D12Resource::from_raw_borrowed(&out)?.clone();
    let d = r.GetDesc();
    (d.Width != 0 && d.Height != 0).then_some((r, d))
}

unsafe fn floats_round_trip(p: Params) -> bool {
    const PROBE: f32 = 0.375;
    p.set_float(c"DLSSNR.CvrFloatProbe", PROBE);
    let mut bits = 0u64;
    let r = p.get_float_bits(c"DLSSNR.CvrFloatProbe", &mut bits);
    !ngx_failed(r) && f32::from_bits(bits as u32) == PROBE
}

// ---- Batched D3D12 barrier helper ----------------------------------------------------------------------------------

unsafe fn transition_batch(
    list: &ID3D12GraphicsCommandList,
    entries: &[(&ID3D12Resource, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)],
) {
    let mut barriers: [MaybeUninitBarrier; 4] = [
        MaybeUninitBarrier::empty(),
        MaybeUninitBarrier::empty(),
        MaybeUninitBarrier::empty(),
        MaybeUninitBarrier::empty(),
    ];
    let mut n = 0usize;
    for &(res, from, to) in entries {
        if from == to || n >= barriers.len() {
            continue;
        }
        let raw = res.as_raw();
        barriers[n].0 = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: core::mem::transmute_copy(&raw),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        };
        n += 1;
    }
    if n > 0 {
        let slice = core::slice::from_raw_parts(barriers.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(), n);
        list.ResourceBarrier(slice);
    }
}

unsafe fn uav_barrier(list: &ID3D12GraphicsCommandList, res: &ID3D12Resource) {
    let raw = res.as_raw();
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: core::mem::transmute_copy(&raw),
            }),
        },
    };
    list.ResourceBarrier(&[barrier]);
}

#[repr(transparent)]
struct MaybeUninitBarrier(D3D12_RESOURCE_BARRIER);
impl MaybeUninitBarrier {
    fn empty() -> Self {
        Self(D3D12_RESOURCE_BARRIER::default())
    }
}

// ---- Colour codec + motion shift (16 root constants, 2 SRVs + 1 UAV, static linear clamp sampler) ------------------

/// 9 descriptors per dispatch (t0..t7, u0) x 256 slots = 2304 descriptors (>40 frames of ring slack).
const CODEC_SLOTS: usize = 256;
const CODEC_STRIDE: usize = 9;
const CODEC_CONSTANTS: u32 = 16;
const REPROJ_CONSTANTS: u32 = 36;

const CROSS_FLAG_HAS_CROSS_EYE: u32 = 1;
const CROSS_FLAG_HAS_OTHER_DEPTH: u32 = 2;
const CROSS_FLAG_TEMPORAL_VALID: u32 = 4;
const CROSS_FLAG_HAS_PREV_DEPTH: u32 = 8;
const CROSS_FLAG_HAS_CURR_DEPTH: u32 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodecKind {
    Encode,
    Decode,
    Shift,
    DepthCopy,
}

#[derive(Clone, Copy)]
struct CodecParams {
    crop: [u32; 2],
    work: [u32; 2],
    offset: [u32; 2],
    paper_white: f32,
    color_strength: f32,
    feather: [f32; 2],
    edges: u32,
    flags: u32,
    max_ratio: f32,
}

struct Codec {
    root: ID3D12RootSignature,
    reproj_root: Option<ID3D12RootSignature>,
    encode: ID3D12PipelineState,
    decode: ID3D12PipelineState,
    shift: Option<ID3D12PipelineState>,
    depth_copy: Option<ID3D12PipelineState>,
    reproject: Option<ID3D12PipelineState>,
    heap: ID3D12DescriptorHeap,
    step: usize,
    ring: usize,
}

impl Codec {
    unsafe fn new(device: &ID3D12Device) -> Option<Self> {
        let ranges = [
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 2, ..Default::default() },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                OffsetInDescriptorsFromTableStart: 2,
                ..Default::default()
            },
        ];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: CODEC_CONSTANTS },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let linear = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            MaxLOD: D3D12_FLOAT32_MAX,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 2,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &linear,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let (mut blob, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        if D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error)).is_err() {
            log("[nr] codec root signature failed\n");
            return None;
        }
        let blob = blob?;
        let Ok(root) = device.CreateRootSignature::<ID3D12RootSignature>(
            0,
            core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()),
        ) else {
            log("[nr] codec CreateRootSignature failed\n");
            return None;
        };
        let make = |dxil: &'static [u8], src: &str, entry: &str| -> Option<ID3D12PipelineState> {
            let code = cvr_gpu::dxil::pick(dxil, || crate::fsr3_shaders::compile_cs(src, entry, "nr"))?;
            let p = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::transmute_copy(&root),
                CS: code.bytecode(),
                ..Default::default()
            };
            device.CreateComputePipelineState::<ID3D12PipelineState>(&p).ok()
        };
        let (Some(encode), Some(decode)) = (
            make(cvr_gpu::dxil::NR_ENCODE_CS, crate::fsr3_shaders::CODEC, "Encode"),
            make(cvr_gpu::dxil::NR_DECODE_CS, crate::fsr3_shaders::CODEC, "Decode"),
        ) else {
            log("[nr] codec PSO failed\n");
            return None;
        };
        let shift = make(cvr_gpu::dxil::NR_MOTION_SHIFT_CS, crate::fsr3_shaders::NR_MOTION_SHIFT, "Shift");
        if shift.is_none() {
            log("[nr] foveated motion shift PSO unavailable: moving gaze region will reset history\n");
        }
        let depth_copy = crate::fsr3_shaders::compile_cs(crate::fsr3_shaders::NR_DEPTH_COPY, "DepthCopy", "nr").and_then(|blob| {
            let p = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: blob.GetBufferPointer(),
                    BytecodeLength: blob.GetBufferSize(),
                },
                ..Default::default()
            };
            device.CreateComputePipelineState::<ID3D12PipelineState>(&p).ok()
        });
        if depth_copy.is_none() {
            log("[nr] alt-eye prev-depth copy PSO unavailable: temporal depth guard disabled\n");
        }
        let reproj_ranges = [
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 8, ..Default::default() },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                OffsetInDescriptorsFromTableStart: 8,
                ..Default::default()
            },
        ];
        let reproj_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: REPROJ_CONSTANTS },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 2,
                        pDescriptorRanges: reproj_ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let reproj_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 2,
            pParameters: reproj_params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &linear,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let (mut rblob, mut rerror): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        let reproj_root = if D3D12SerializeRootSignature(&reproj_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut rblob, Some(&mut rerror)).is_ok() {
            rblob.and_then(|b| {
                device
                    .CreateRootSignature::<ID3D12RootSignature>(
                        0,
                        core::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()),
                    )
                    .ok()
            })
        } else {
            None
        };
        let reproject = reproj_root.as_ref().and_then(|rr| {
            let blob = crate::fsr3_shaders::compile_cs(crate::fsr3_shaders::NR_REPROJECT, "Reproject", "nr")?;
            let p = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::transmute_copy(rr),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: blob.GetBufferPointer(),
                    BytecodeLength: blob.GetBufferSize(),
                },
                ..Default::default()
            };
            device.CreateComputePipelineState::<ID3D12PipelineState>(&p).ok()
        });
        if reproject.is_none() {
            log("[nr] alt-eye hybrid reprojection PSO unavailable: Alternating modes will fall back to full eval\n");
        }
        let hd = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: (CODEC_SLOTS * CODEC_STRIDE) as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let Ok(heap) = device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&hd) else {
            log("[nr] codec heap failed\n");
            return None;
        };
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        log("[nr] foveated codec ready (Ratio Resolve + Legacy Reinhard + Motion Shift + Alt-Eye Hybrid Cross-Eye Reproject)\n");
        Some(Codec { root, reproj_root, encode, decode, shift, depth_copy, reproject, heap, step, ring: 0 })
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn run(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        kind: CodecKind,
        src0: &ID3D12Resource,
        src0_format: DXGI_FORMAT,
        src1: Option<(&ID3D12Resource, DXGI_FORMAT)>,
        dst: &ID3D12Resource,
        dst_format: DXGI_FORMAT,
        p: CodecParams,
    ) {
        let pso = match kind {
            CodecKind::Encode => &self.encode,
            CodecKind::Decode => &self.decode,
            CodecKind::Shift => match &self.shift {
                Some(s) => s,
                None => return,
            },
            CodecKind::DepthCopy => match &self.depth_copy {
                Some(s) => s,
                None => return,
            },
        };
        let slot = (self.ring % CODEC_SLOTS) * CODEC_STRIDE;
        self.ring = self.ring.wrapping_add(1);
        let mut cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
        let mut gpu = self.heap.GetGPUDescriptorHandleForHeapStart();
        cpu.ptr += slot * self.step;
        gpu.ptr += (slot * self.step) as u64;

        let make_srv = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        device.CreateShaderResourceView(src0, Some(&make_srv(src0_format)), cpu);
        let cpu_t1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + self.step };
        if let Some((r1, f1)) = src1 {
            device.CreateShaderResourceView(r1, Some(&make_srv(f1)), cpu_t1);
        } else {
            device.CreateShaderResourceView(src0, Some(&make_srv(src0_format)), cpu_t1);
        }
        let uv = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: dst_format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        device.CreateUnorderedAccessView(
            dst,
            None::<&ID3D12Resource>,
            Some(&uv),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + self.step * 2 },
        );

        list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
        list.SetComputeRootSignature(&self.root);
        list.SetPipelineState(pso);
        let k: [u32; 16] = [
            p.crop[0],
            p.crop[1],
            p.work[0],
            p.work[1],
            p.offset[0],
            p.offset[1],
            p.paper_white.to_bits(),
            p.color_strength.to_bits(),
            p.feather[0].to_bits(),
            p.feather[1].to_bits(),
            p.edges,
            p.flags,
            p.max_ratio.to_bits(),
            0,
            0,
            0,
        ];
        list.SetComputeRoot32BitConstants(0, CODEC_CONSTANTS, k.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, gpu);
        let (dx, dy) = match kind {
            CodecKind::Encode | CodecKind::DepthCopy => (p.work[0], p.work[1]),
            CodecKind::Decode | CodecKind::Shift => (p.crop[0], p.crop[1]),
        };
        list.Dispatch(dx.div_ceil(8), dy.div_ceil(8), 1);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn run_reproject(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        src: (&ID3D12Resource, DXGI_FORMAT),
        proxy: (&ID3D12Resource, DXGI_FORMAT),
        motion: (&ID3D12Resource, DXGI_FORMAT),
        depth: (&ID3D12Resource, DXGI_FORMAT),
        other_src: (&ID3D12Resource, DXGI_FORMAT),
        other_proxy: (&ID3D12Resource, DXGI_FORMAT),
        other_depth: (&ID3D12Resource, DXGI_FORMAT),
        prev_depth: (&ID3D12Resource, DXGI_FORMAT),
        dst: (&ID3D12Resource, DXGI_FORMAT),
        k: &[u32; 36],
        crop: [u32; 2],
    ) -> bool {
        let (Some(root), Some(pso)) = (&self.reproj_root, &self.reproject) else {
            return false;
        };
        let slot = (self.ring % CODEC_SLOTS) * CODEC_STRIDE;
        self.ring = self.ring.wrapping_add(1);
        let mut cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
        let mut gpu = self.heap.GetGPUDescriptorHandleForHeapStart();
        cpu.ptr += slot * self.step;
        gpu.ptr += (slot * self.step) as u64;

        let make_srv = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        for (i, (res, fmt)) in [src, proxy, motion, depth, other_src, other_proxy, other_depth, prev_depth].into_iter().enumerate() {
            let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + self.step * i };
            device.CreateShaderResourceView(res, Some(&make_srv(fmt)), h);
        }
        let uv = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: dst.1,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        device.CreateUnorderedAccessView(
            dst.0,
            None::<&ID3D12Resource>,
            Some(&uv),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + self.step * 8 },
        );

        list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
        list.SetComputeRootSignature(root);
        list.SetPipelineState(pso);
        list.SetComputeRoot32BitConstants(0, REPROJ_CONSTANTS, k.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, gpu);
        list.Dispatch(crop[0].div_ceil(8), crop[1].div_ceil(8), 1);
        true
    }
}

// ---- NGX helper & context management -------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Ngx {
    capability: usize,
    destroy_params: usize,
    init: usize,
    create: usize,
    evaluate: usize,
    release: usize,
    shutdown: usize,
    started: bool,
    device_raw: usize,
}

const NR_APPLICATION_ID: u64 = 0x2448_0451;
const FORWARDER: &str = "nvngx.dll_dlssnr.dll";

#[derive(Default)]
struct Context {
    handle: usize,
    feature: usize,
    params: usize,
    color: Option<ID3D12Resource>,
    output: Option<ID3D12Resource>,
    motion: Option<ID3D12Resource>,
    motion_format: DXGI_FORMAT,
    prev_depth: Option<ID3D12Resource>,
    prev_depth_valid: bool,
    format: DXGI_FORMAT,
    /// Model working dimensions (<= crop dimensions).
    w: u32,
    h: u32,
    preset: i32,
    style: i32,
    broken: bool,
    fresh: bool,
    created: u32,
    last: u32,
    superseded: bool,
    /// Previous crop origin in eye output pixels (for gaze motion shift / saccade reset).
    origin: [u32; 2],
    evals: u32,
    /// Frame number of the most recent successful full NGX DLSS 5 evaluation for this context.
    last_eval: u32,
}

const TIMER_FRAMES: u32 = 16;
const TIMER_STAMPS: u32 = 4;
struct Timer {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    ticks_to_ms: f64,
}
impl Timer {
    fn index(frame: u32, eye: usize, stamp: u32) -> u32 {
        ((frame % TIMER_FRAMES) * 2 + eye as u32) * TIMER_STAMPS + stamp
    }
    unsafe fn new(device: &ID3D12Device) -> Option<Self> {
        let qd = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
        let queue = device.CreateCommandQueue::<ID3D12CommandQueue>(&qd).ok()?;
        let frequency = queue.GetTimestampFrequency().ok().filter(|&f| f != 0)?;
        drop(queue);
        let count = TIMER_FRAMES * 2 * TIMER_STAMPS;
        let hd = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 };
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&hd, &mut heap).ok()?;
        let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let rd = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(count) * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback)
            .ok()?;
        Some(Timer { heap: heap?, readback: readback?, ticks_to_ms: 1000.0 / frequency as f64 })
    }
    unsafe fn stamp(&self, list: &ID3D12GraphicsCommandList, frame: u32, eye: usize, stamp: u32) {
        list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, Self::index(frame, eye, stamp));
    }
    unsafe fn resolve(&self, list: &ID3D12GraphicsCommandList, frame: u32, eye: usize) {
        let first = Self::index(frame, eye, 0);
        list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, TIMER_STAMPS, &self.readback, u64::from(first) * 8);
        WRITTEN[(frame % TIMER_FRAMES) as usize].fetch_or(1 << eye, Relaxed);
    }
}
static WRITTEN: [AtomicU8; TIMER_FRAMES as usize] = [const { AtomicU8::new(0) }; TIMER_FRAMES as usize];

/// Metadata for the eye that ran full NGX DLSS 5 this frame (consumed by the other eye's cross-eye warp).
struct FrameEval {
    frame: u32,
    eye: usize,
    index: usize,
    output_span: [u32; 2],
    origin: [u32; 2],
    crop: [u32; 2],
    depth: ID3D12Resource,
    depth_area: EyeArea,
    depth_format: DXGI_FORMAT,
}

/// Deferred Eye-0 reprojection held until Eye 1 finishes full NGX DLSS 5 on the same command list.
struct PendingReproject {
    list_raw: usize,
    index: usize,
    frame: u32,
    output: ID3D12Resource,
    format: DXGI_FORMAT,
    at: [u32; 2],
    crop: [u32; 2],
    motion: ID3D12Resource,
    motion_area: EyeArea,
    motion_format: DXGI_FORMAT,
    depth: ID3D12Resource,
    depth_area: EyeArea,
    depth_format: DXGI_FORMAT,
    motion_scale: [f32; 2],
    motion_span: [u32; 2],
    output_span: [u32; 2],
    feather: [f32; 2],
    edges: u32,
    origin: [u32; 2],
    show_boundary: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov: f32,
    camera_aspect: f32,
    depth_inverted: bool,
    temporal_valid: bool,
}

struct State {
    ngx: Option<Ngx>,
    contexts: Vec<Context>,
    codec: Option<Codec>,
    codec_tried: bool,
    timer: Option<Timer>,
    timer_tried: bool,
    luid: Option<LUID>,
    adapter: Option<(LUID, IDXGIAdapter3)>,
    gpu_sum: [f64; 6],
    gpu_count: [u32; 2],
    gpu_window: u64,
    frame_window: u64,
    presents: u32,
    passes: u32,
    most: u32,
    evaluate_logs: u32,
    settle: crate::foveated_nr::Settle,
    last_immediate_gen: u64,
    last_vram_mb: [f32; 2],
    frame_eval: Option<FrameEval>,
    pending_reproject: Option<PendingReproject>,
}
// SAFETY: NGX handles & D3D12 COM objects are free-threaded; accessed under STATE mutex.
unsafe impl Send for State {}
static STATE: Mutex<State> = Mutex::new(State {
    ngx: None,
    contexts: Vec::new(),
    codec: None,
    codec_tried: false,
    timer: None,
    timer_tried: false,
    luid: None,
    adapter: None,
    gpu_sum: [0.0; 6],
    gpu_count: [0; 2],
    gpu_window: 0,
    frame_window: 0,
    presents: 0,
    passes: 0,
    most: 0,
    evaluate_logs: 0,
    settle: crate::foveated_nr::Settle::NEW,
    last_immediate_gen: 0,
    last_vram_mb: [0.0; 2],
    frame_eval: None,
    pending_reproject: None,
});
fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}
static PRESENT_FRAME: AtomicU32 = AtomicU32::new(0);
static PASSES_SINCE_PRESENT: AtomicU32 = AtomicU32::new(0);
/// Latched true if the active `nvngx_dlssnr.dll` rejects `RGBA8_UNORM` -> auto-falls back to `RGBA16F`.
static RGBA8_UNSUPPORTED: AtomicBool = AtomicBool::new(false);
static SHIFT_FAIL_LOGGED: AtomicBool = AtomicBool::new(false);
/// Live telemetry for UI & `dev_cmd nr`: `[crop_w, crop_h, work_w, work_h, eye_w, eye_h]` for eye 0.
static LAST_DIMS: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
static LAST_FMT_IS_RGBA8: AtomicBool = AtomicBool::new(true);
static FOVEATED_MOVES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4]; // [moves_L, moves_R, resets_L, resets_R]
static FOVEATED_MOVES_SHOWN: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static REPROJ_EVALS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static CROSS_EYE_EVALS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static HAS_PENDING_REPROJECT: AtomicBool = AtomicBool::new(false);

use crate::foveated_nr::{
    can_reproject_alt_eye, cross_eye_params, depth_linear_params, depth_srv_format, reproject_motion_params,
    CrossEyeParams,
};

fn active_eye_windows(camera_fov: f32, camera_aspect: f32) -> Option<[[f32; 4]; 2]> {
    if crate::eye_windows::projection_active() {
        if let Some(w) = crate::eye_windows::eye_windows(true) {
            return Some([
                [w[0].l, w[0].r, w[0].d, w[0].u],
                [w[1].l, w[1].r, w[1].d, w[1].u],
            ]);
        }
    }
    if camera_fov.is_finite() && camera_fov > 0.05 && camera_fov < 3.0 && camera_aspect.is_finite() && camera_aspect > 0.1 {
        let half_y = (camera_fov * 0.5).tan();
        let half_x = half_y * camera_aspect;
        let sym = [-half_x, half_x, -half_y, half_y];
        return Some([sym, sym]);
    }
    None
}

fn motion_srv_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R16G16_TYPELESS => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        f @ (DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R16G16_SNORM
        | DXGI_FORMAT_R16G16_UNORM
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_SNORM
        | DXGI_FORMAT_R32G32B32A32_FLOAT) => Some(f),
        _ => None,
    }
}

// ---- Detour trampolines --------------------------------------------------------------------------------------------

static mut ORIG_EVALUATE: *mut c_void = core::ptr::null_mut();
static mut ORIG_RELEASE: *mut c_void = core::ptr::null_mut();
static mut ORIG_SHUTDOWN1: *mut c_void = core::ptr::null_mut();
static mut ORIG_SHUTDOWN: *mut c_void = core::ptr::null_mut();
fn original(slot: *const *mut c_void) -> usize {
    unsafe { core::ptr::read_volatile(slot) as usize }
}

unsafe fn module() -> Option<windows::Win32::Foundation::HMODULE> {
    NGX_MODULES.iter().find_map(|&name| GetModuleHandleW(name).ok())
}
unsafe fn export(core: windows::Win32::Foundation::HMODULE, name: &CStr) -> usize {
    GetProcAddress(core, windows::core::PCSTR(name.as_ptr().cast())).map_or(0, |f| f as usize)
}

impl State {
    unsafe fn init(&mut self) {
        if self.ngx.is_some() {
            return;
        }
        let Some((capability, destroy_params)) = NGX_MODULES.iter().find_map(|&name| {
            let core = GetModuleHandleW(name).ok()?;
            let entries = (
                export(core, c"NVSDK_NGX_D3D12_GetCapabilityParameters"),
                export(core, c"NVSDK_NGX_D3D12_DestroyParameters"),
            );
            (entries.0 != 0 && entries.1 != 0).then_some(entries)
        }) else {
            log("[nr] the NGX core has no GetCapabilityParameters / DestroyParameters\n");
            fault(2);
            return;
        };
        let helper = cvr_host::paths::file(cvr_host::paths::Folder::Root, FORWARDER);
        let wide = |p: &std::path::Path| -> Vec<u16> { p.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect() };
        let module = windows::Win32::System::LibraryLoader::LoadLibraryExW(
            PCWSTR(wide(&helper).as_ptr()),
            None,
            windows::Win32::System::LibraryLoader::LOAD_WITH_ALTERED_SEARCH_PATH,
        );
        let Ok(module) = module else {
            log(&format!("[nr] the port's DLSS 5 helper {} is missing or would not load\n", helper.display()));
            fault(9);
            return;
        };
        let load = export(module, c"cvr_nr_load");
        let n = Ngx {
            capability,
            destroy_params,
            init: export(module, c"cvr_nr_init"),
            create: export(module, c"cvr_nr_create"),
            evaluate: export(module, c"cvr_nr_evaluate"),
            release: export(module, c"cvr_nr_release"),
            shutdown: export(module, c"cvr_nr_shutdown"),
            started: false,
            device_raw: 0,
        };
        if load == 0 || n.init == 0 || n.create == 0 || n.evaluate == 0 || n.release == 0 {
            log(&format!("[nr] the helper {} lacks its entries (not this release's)\n", helper.display()));
            fault(9);
            return;
        }
        let Some(runtime) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("nvngx_dlssnr.dll"))) else {
            fault(1);
            return;
        };
        let path = wide(&runtime);
        let loaded = cvr_engine::code::guarded_call4(
            load,
            path.as_ptr().cast_mut().cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
        .map_or(0, |r| r as usize as u32 as i32);
        match loaded {
            1 => {
                log(&format!("[nr] DLSS 5 runtime {} loaded through {}\n", runtime.display(), helper.display()));
                self.ngx = Some(n);
                put!(CyberpunkVR_NrInited, 1);
            }
            0 => {
                log(&format!("[nr] DLSS 5 runtime {} would not load\n", runtime.display()));
                fault(1);
            }
            _ => {
                log(&format!("[nr] {} has no NGX D3D12 entries: not a DLSS 5 runtime\n", runtime.display()));
                fault(2);
            }
        }
    }

    fn live(&self) -> i32 {
        self.contexts.iter().filter(|c| c.handle != 0).count() as i32
    }

    unsafe fn destroy_params(&self, params: usize) {
        if let (Some(n), true) = (self.ngx, params != 0) {
            let _ = cvr_engine::code::guarded_call4(
                n.destroy_params,
                params as *mut c_void,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            );
        }
    }

    unsafe fn release_context(&mut self, index: usize, why: &str) {
        if self.frame_eval.as_ref().is_some_and(|fe| fe.index == index) {
            self.frame_eval = None;
        }
        if self.pending_reproject.as_ref().is_some_and(|p| p.index == index) {
            self.pending_reproject = None;
            HAS_PENDING_REPROJECT.store(false, Release);
        }
        let c = core::mem::take(&mut self.contexts[index]);
        let before = self.luid.and_then(|l| self.vram(l));
        let mut released = 0u32;
        if let (Some(n), true) = (self.ngx, c.feature != 0) {
            released = cvr_engine::code::guarded_call4(
                n.release,
                c.feature as *mut c_void,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
            .map_or(GUARD_FAULT_RELEASE, |r| r as usize as u32);
        }
        self.destroy_params(c.params);
        drop(c.color);
        drop(c.output);
        drop(c.motion);
        drop(c.prev_depth);
        let after = self.luid.and_then(|l| self.vram(l));
        let vram_note = match (before, after) {
            (Some((b, _)), Some((a, _))) => format!(" VRAM {b:.0}->{a:.0} MB"),
            _ => String::new(),
        };
        log(&format!("[nr] context handle {:#x} ({}x{}) released ({why}): 0x{released:08X}{vram_note}\n", c.handle, c.w, c.h));
        put!(CyberpunkVR_NrContexts, self.live());
    }

    /// Release idle contexts when NR is turned off or superseded by a new crop/scale/format/preset.
    unsafe fn reap_idle(&mut self, frame: u32) {
        let off = get!(CyberpunkVR_NrEnable) == 0;
        for i in 0..self.contexts.len() {
            let c = &self.contexts[i];
            if c.handle != 0 && (off || c.superseded) && frame.wrapping_sub(c.last) > IDLE_FRAMES {
                let why = if off { "NR off" } else { "superseded size/format/preset" };
                self.release_context(i, why);
            }
        }
    }

    unsafe fn vram(&mut self, luid: LUID) -> Option<(f64, f64)> {
        let same = |a: &LUID| a.LowPart == luid.LowPart && a.HighPart == luid.HighPart;
        if !self.adapter.as_ref().is_some_and(|(l, _)| same(l)) {
            self.adapter = None;
            let factory = CreateDXGIFactory1::<IDXGIFactory4>().ok()?;
            let adapter = factory.EnumAdapterByLuid::<IDXGIAdapter3>(luid).ok()?;
            self.adapter = Some((luid, adapter));
        }
        let (_, adapter) = self.adapter.as_ref()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
        let used = info.CurrentUsage as f64 / 1_048_576.0;
        let budget = info.Budget as f64 / 1_048_576.0;
        self.last_vram_mb = [used as f32, budget as f32];
        Some((used, budget))
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn context_for(
        &mut self,
        handle: usize,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        preset: i32,
        style: i32,
    ) -> Option<usize> {
        let frame = PRESENT_FRAME.load(Relaxed);
        let mut free = None;
        for (i, c) in self.contexts.iter_mut().enumerate() {
            if c.handle == handle && c.w == w && c.h == h && c.format == format && c.preset == preset && c.style == style {
                c.superseded = false;
                if frame.wrapping_sub(c.last) > 2 {
                    c.fresh = true;
                    c.prev_depth_valid = false;
                }
                return Some(i);
            }
            if c.handle == 0 && free.is_none() {
                free = Some(i);
            }
        }
        // Mark any older context of this handle as superseded so it frees VRAM cleanly once idle.
        for c in self.contexts.iter_mut() {
            if c.handle == handle {
                c.superseded = true;
            }
        }
        let index = match free {
            Some(i) => i,
            None if self.contexts.len() < 12 => {
                self.contexts.push(Context::default());
                self.contexts.len() - 1
            }
            None => return None,
        };
        let n = self.ngx?;
        let before = self.vram(device.GetAdapterLuid());
        if let Some((used, budget)) = before {
            if budget > 0.0 && used > budget * 0.98 {
                log(&format!("[nr] warning: VRAM {used:.0}/{budget:.0} MB tight before creating {w}x{h} context\n"));
            }
        }
        let mut params: *mut c_void = core::ptr::null_mut();
        let capability: unsafe extern "C" fn(*mut *mut c_void) -> u32 = core::mem::transmute(n.capability);
        let got = capability(&mut params);
        if ngx_failed(got) || params.is_null() {
            log(&format!("[nr] NGX core gave no capability parameters: 0x{got:08X}\n"));
            fault(2);
            return None;
        }
        static FLOATS_CHECKED: AtomicU8 = AtomicU8::new(0);
        if FLOATS_CHECKED.swap(1, Relaxed) == 0 {
            let ok = floats_round_trip(Params(params));
            log(&format!("[nr] capability block float round-trip: {}\n", if ok { "yes" } else { "NO" }));
        }
        if !self.ngx.is_some_and(|n| n.started) {
            let data = cvr_host::paths::dir(cvr_host::paths::Folder::Log);
            let data: Vec<u16> = data.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
            let r = cvr_engine::code::guarded_call4(
                n.init,
                device.as_raw(),
                params,
                data.as_ptr().cast_mut().cast(),
                NR_APPLICATION_ID as usize as *mut c_void,
            )
            .map_or(GUARD_FAULT_CREATE, |r| r as usize as u32);
            log(&format!("[nr] DLSS 5 runtime Init_Ext: 0x{r:08X}\n"));
            if r != 1 {
                self.destroy_params(params as usize);
                put!(CyberpunkVR_NrCreateResult, r);
                fault(if r == GUARD_FAULT_CREATE { 5 } else { 10 });
                return None;
            }
            if let Some(ngx) = self.ngx.as_mut() {
                ngx.started = true;
                ngx.device_raw = device.as_raw() as usize;
            }
        }
        fill_create_params(Params(params), w, h, preset, style);
        let mut feature: *mut c_void = core::ptr::null_mut();
        let r = cvr_engine::code::guarded_call4(
            n.create,
            list.as_raw(),
            params,
            (&raw mut feature).cast(),
            core::ptr::null_mut(),
        )
        .map_or(GUARD_FAULT_CREATE, |r| r as usize as u32);
        put!(CyberpunkVR_NrCreateResult, r);
        if r == GUARD_FAULT_CREATE {
            self.contexts[index] = Context { handle, params: params as usize, w, h, format, preset, style, broken: true, last: frame, ..Default::default() };
            fault(5);
            log(&format!("[nr] CreateFeature(18) FAULTED (handle {handle:#x})\n"));
            return Some(index);
        }
        if ngx_failed(r) || feature.is_null() {
            self.destroy_params(params as usize);
            fault(3);
            log(&format!("[nr] CreateFeature(18) failed 0x{r:08X} (handle {handle:#x}, {w}x{h})\n"));
            if r == 0xBAD0_000C {
                log("[nr] 0xBAD0000C = OutOfDate: NVIDIA driver with DLSS 5 (610.88/616.64 or newer) required\n");
            }
            return None;
        }
        // Proxy rests in SRV (ready for NGX Color read + Decode Ratio Resolve); Result rests in UAV (ready for NGX Output).
        let color = texture_of(device, w, h, format, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, w!("CVR_NR_Proxy"));
        let output = texture_of(device, w, h, format, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, w!("CVR_NR_Result"));
        if self.codec.is_none() && !self.codec_tried {
            self.codec_tried = true;
            self.codec = Codec::new(device);
        }
        let broken = color.is_none() || output.is_none() || self.codec.is_none();
        self.contexts[index] = Context {
            handle,
            feature: feature as usize,
            params: params as usize,
            color,
            output,
            motion: None,
            motion_format: DXGI_FORMAT_UNKNOWN,
            prev_depth: None,
            prev_depth_valid: false,
            format,
            w,
            h,
            preset,
            style,
            broken,
            fresh: true,
            created: frame,
            last: frame,
            superseded: false,
            origin: [0, 0],
            evals: 0,
            last_eval: 0,
        };
        put!(CyberpunkVR_NrContexts, self.live());
        let after = self.vram(device.GetAdapterLuid());
        let (b, (a, budget)) = (before.map_or(-1.0, |v| v.0), after.unwrap_or((-1.0, -1.0)));
        let fmt_name = if format == DXGI_FORMAT_R8G8B8A8_UNORM { "RGBA8" } else { "RGBA16F" };
        log(&format!(
            "[nr] context {} live: handle {handle:#x} work={w}x{h} {fmt_name} preset={preset} style={style} | VRAM {b:.0}->{a:.0}/{budget:.0} MB{}\n",
            self.live(),
            if broken { " BROKEN" } else { "" }
        ));
        Some(index)
    }
}

unsafe fn fill_create_params(p: Params, w: u32, h: u32, preset: i32, style: i32) {
    for (name, v) in [
        (c"Width", w),
        (c"Height", h),
        (c"OutWidth", w),
        (c"OutHeight", h),
        (c"DLSSNR.Width", w),
        (c"DLSSNR.Height", h),
        (c"DLSSNR.InputWidth", w),
        (c"DLSSNR.InputHeight", h),
        (c"DLSSNR.OutputWidth", w),
        (c"DLSSNR.OutputHeight", h),
    ] {
        p.set_uint(name, v);
    }
    p.set_float(c"DLSSNR.ScalingRatio", 1.0);
    p.set_float(c"DLSSNR.Scale", 1.0);
    p.set_uint(c"DLSSNR.Upscaling", 0);
    // HDR + low-res inverted-depth motion + auto exposure
    p.set_uint(c"DLSS.Feature.Create.Flags", 0x4B);
    // Ensure NVIDIA releases TensorRT/scratch allocations immediately when ReleaseFeature runs!
    p.set_uint(c"FreeMemOnReleaseFeature", 1);
    p.set_float(c"DLSS.Pre.Exposure", 1.0);
    p.set_float(c"DLSS.Exposure.Scale", 1.0);
    p.set_uint(c"DLSS.Indicator.Invert.X.Axis", 0);
    p.set_uint(c"DLSS.Indicator.Invert.Y.Axis", 0);
    p.set_uint(c"DLSSNR.Enabled", 1);
    p.set_uint(c"CreationNodeMask", 1);
    p.set_uint(c"VisibilityNodeMask", 1);
    p.set_uint(c"DLSSNR.Hint.Render.Preset", preset.max(0) as u32);
    set_tuning(p, style);
    p.set_uint(c"DLSSNR.UICorrection", 0);
}

unsafe fn set_tuning(p: Params, style: i32) {
    let unit = |v: f32| v.clamp(0.0, 1.0);
    p.set_float(c"DLSSNR.Intensity", unit(get!(CyberpunkVR_NrIntensity)));
    p.set_float(c"DLSSNR.LocalToneStrength", unit(get!(CyberpunkVR_NrLocalTone)));
    p.set_float(c"DLSSNR.LocalStructureStrength", unit(get!(CyberpunkVR_NrLocalStructure)));
    p.set_float(c"DLSSNR.SkinStructureStrength", unit(get!(CyberpunkVR_NrSkinStructure)));
    p.set_uint(c"DLSSNR.UseAutoMask", u32::from(get!(CyberpunkVR_NrAutoMask) != 0));
    p.set_uint(c"DLSSNR.Style", style.max(0) as u32);
}

unsafe fn texture_of(
    device: &ID3D12Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    initial: D3D12_RESOURCE_STATES,
    name: PCWSTR,
) -> Option<ID3D12Resource> {
    let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let rd = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, initial, None, &mut r).ok()?;
    let r = r?;
    let _ = r.SetName(name);
    Some(r)
}

unsafe fn codec_reads(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        return true;
    }
    if format != DXGI_FORMAT_R11G11B10_FLOAT {
        return false;
    }
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT_R11G11B10_FLOAT, ..Default::default() };
        let need = D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 | D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0;
        device
            .CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut s).cast(), core::mem::size_of_val(&s) as u32)
            .is_ok()
            && s.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
            && s.Support2.0 & need == need
    })
}

/// The eye's output, depth and motion areas (in pixels of each resource), motion scale, and projection scalars.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct EyeAreas {
    pub color: EyeArea,
    pub output: EyeArea,
    pub depth: EyeArea,
    pub motion: EyeArea,
    pub motion_scale: [f32; 2],
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov: f32,
    pub camera_aspect: f32,
    pub depth_inverted: bool,
}

struct Job<'a> {
    list: &'a ID3D12GraphicsCommandList,
    device: &'a ID3D12Device,
    output: &'a ID3D12Resource,
    format: DXGI_FORMAT,
    at: [u32; 2],
    crop: [u32; 2],
    motion: &'a ID3D12Resource,
    motion_area: EyeArea,
    motion_format: DXGI_FORMAT,
    depth: &'a ID3D12Resource,
    depth_area: EyeArea,
    depth_format: DXGI_FORMAT,
    motion_scale: [f32; 2],
    motion_span: [u32; 2],
    output_span: [u32; 2],
    feather: [f32; 2],
    edges: u32,
    origin: [u32; 2],
    reinhard: bool,
    show_boundary: bool,
    eye: usize,
    frame: u32,
    camera_near: f32,
    camera_far: f32,
    camera_fov: f32,
    camera_aspect: f32,
    depth_inverted: bool,
}

impl State {
    unsafe fn shift_motion(&mut self, index: usize, j: &Job, add: [f32; 2]) -> Option<ID3D12Resource> {
        let source = motion_srv_format(j.motion_format)?;
        // Use R16G16_FLOAT when source is 16-bit (half VRAM & half bandwidth), else R32G32_FLOAT!
        let dst_fmt = match source {
            DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R16G16_SNORM
            | DXGI_FORMAT_R16G16_UNORM
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R16G16B16A16_SNORM => DXGI_FORMAT_R16G16_FLOAT,
            _ => DXGI_FORMAT_R32G32_FLOAT,
        };
        if !self.codec.as_ref().is_some_and(|c| c.shift.is_some()) {
            return None;
        }
        let m = j.motion_area;
        if self.contexts[index].motion.is_none() {
            self.contexts[index].motion = texture_of(
                j.device,
                m.width + 2,
                m.height + 2,
                dst_fmt,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                w!("CVR_NR_Motion"),
            );
            self.contexts[index].motion_format = dst_fmt;
        }
        let copy = self.contexts[index].motion.clone()?;
        let cd = copy.GetDesc();
        if cd.Format != dst_fmt || cd.Width < u64::from(m.width) || cd.Height < m.height {
            return None;
        }
        let codec = self.codec.as_mut()?;
        codec.run(
            j.device,
            j.list,
            CodecKind::Shift,
            j.motion,
            source,
            None,
            &copy,
            dst_fmt,
            CodecParams {
                crop: [m.width, m.height],
                work: [m.width, m.height],
                offset: [m.left, m.top],
                paper_white: add[0],
                color_strength: add[1],
                feather: [0.0; 2],
                edges: 0,
                flags: 0,
                max_ratio: 1.0,
            },
        );
        Some(copy)
    }

    /// Alternating-eye hybrid reprojection: combines temporal Ratio Resolve reprojection (`color` + `result` via
    /// `MotionVectors`) with same-frame cross-eye depth warp (`other_color` + `other_result` via per-eye `Depth`).
    unsafe fn run_reproject(&mut self, index: usize, j: &Job, want_cross_eye: bool, temporal_valid: bool) -> bool {
        let Some(mv_fmt) = motion_srv_format(j.motion_format) else { return false };
        if !self.codec.as_ref().is_some_and(|c| c.reproject.is_some() && c.reproj_root.is_some()) {
            return false;
        }
        let (Some(color), Some(result)) = (
            self.contexts[index].color.clone(),
            self.contexts[index].output.clone(),
        ) else {
            return false;
        };
        let (proxy_fmt, prev_origin) = (self.contexts[index].format, self.contexts[index].origin);

        let depth_inv = match get!(CyberpunkVR_NrDepthConversion) {
            1 => false,
            2 => true,
            _ => j.depth_inverted,
        };
        let curr_depth_info = depth_srv_format(j.depth_format)
            .and_then(|dfmt| depth_linear_params(j.camera_near, j.camera_far, depth_inv).map(|ab| (dfmt, ab)));

        // Optional same-frame cross-eye source (must be the opposite eye on this exact frame).
        let cross_info = if want_cross_eye {
            self.frame_eval.as_ref().and_then(|fe| {
                if fe.frame != j.frame || fe.eye == j.eye || fe.index == index {
                    return None;
                }
                let oc = self.contexts.get(fe.index)?;
                let (other_color, other_result) = (oc.color.clone()?, oc.output.clone()?);
                let (d_fmt, _) = curr_depth_info?;
                let od_fmt = depth_srv_format(fe.depth_format);
                let windows = active_eye_windows(j.camera_fov, j.camera_aspect)?;
                let raw_sep = crate::engine_stereo::eye_separation();
                let eye_sep = if raw_sep.is_finite() && (0.02..=0.12).contains(&raw_sep) { raw_sep } else { 0.064 };
                let xp = cross_eye_params(
                    windows,
                    eye_sep,
                    j.camera_near,
                    j.camera_far,
                    depth_inv,
                    j.eye,
                    j.output_span,
                    j.origin,
                    j.crop,
                    fe.output_span,
                    fe.origin,
                    fe.crop,
                )?;
                Some((
                    other_color,
                    other_result,
                    oc.format,
                    fe.depth.clone(),
                    fe.depth_area,
                    d_fmt,
                    od_fmt,
                    xp,
                ))
            })
        } else {
            None
        };

        let prev_depth_res = if temporal_valid && curr_depth_info.is_some() && self.contexts[index].prev_depth_valid {
            self.contexts[index].prev_depth.clone()
        } else {
            None
        };

        if !temporal_valid && cross_info.is_none() {
            return false;
        }

        let _ = cvr_gpu::command_resources::keep(j.list, &[color.as_raw(), result.as_raw(), j.motion.as_raw(), j.depth.as_raw()]);
        if let Some((ref oc, ref or, _, ref od, _, _, _, _)) = cross_info {
            let _ = cvr_gpu::command_resources::keep(j.list, &[oc.as_raw(), or.as_raw(), od.as_raw()]);
        }
        if let Some(ref pd) = prev_depth_res {
            let _ = cvr_gpu::command_resources::keep(j.list, &[pd.as_raw()]);
        }

        let time_this = self.timer.is_some()
            && (core::ptr::read_volatile(&raw const CyberpunkVR_XrRateLog) != 0 || (j.frame & 3) == 0);
        let stamp = |s: &State, slot: u32| {
            if time_this {
                if let Some(t) = &s.timer {
                    t.stamp(j.list, j.frame, j.eye, slot);
                }
            }
        };

        let (uav, srv) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        // Zero enc/NR intervals; attribute reprojection compute time to slot 2..3 (dec).
        stamp(self, 0);
        stamp(self, 1);
        stamp(self, 2);
        // Flush prior UAV writes to j.output (slEvaluateFeature or Eye 1 Decode on shared zero-copy SBS atlas).
        uav_barrier(j.list, j.output);
        // `color` & `other_color` rest in SRV; `result` & `other_result` transition UAV->SRV->UAV together.
        if let Some((_, ref or, _, _, _, _, _, _)) = cross_info {
            transition_batch(j.list, &[(&result, uav, srv), (or, uav, srv)]);
        } else {
            transition_batch(j.list, &[(&result, uav, srv)]);
        }

        let paper_white = get!(CyberpunkVR_NrPaperWhite);
        let intensity = get!(CyberpunkVR_NrIntensity).clamp(0.0, 2.0);
        let blend = get!(CyberpunkVR_NrColorStrength).clamp(0.0, 1.0)
            * if intensity <= 0.0 { 0.0 } else { intensity.max(1.0) };
        let moved = [j.origin[0] as i32 - prev_origin[0] as i32, j.origin[1] as i32 - prev_origin[1] as i32];
        let (mv_scale_crop, origin_delta) = reproject_motion_params(
            get!(CyberpunkVR_NrMVecScaleMode),
            j.motion_scale,
            j.motion_span,
            j.output_span,
            j.crop,
            [get!(CyberpunkVR_NrMotionScaleX), get!(CyberpunkVR_NrMotionScaleY)],
            moved,
        );

        let mut cross_flags = u32::from(temporal_valid) * CROSS_FLAG_TEMPORAL_VALID;
        if curr_depth_info.is_some() {
            cross_flags |= CROSS_FLAG_HAS_CURR_DEPTH;
        }
        let (depth_srv, other_src_srv, other_proxy_srv, other_depth_srv, od_area, xp) =
            if let Some((ref oc, ref or, ofmt, ref od, oda, dfmt, odfmt, xp)) = cross_info {
                cross_flags |= CROSS_FLAG_HAS_CROSS_EYE;
                let od_srv = if let Some(f) = odfmt {
                    cross_flags |= CROSS_FLAG_HAS_OTHER_DEPTH;
                    (od, f)
                } else {
                    (j.depth, dfmt)
                };
                ((j.depth, dfmt), (or, ofmt), (oc, ofmt), od_srv, oda, xp)
            } else if let Some((dfmt, (depth_a, depth_b))) = curr_depth_info {
                // Temporal-only with valid current depth (enables previous-frame temporal occlusion guard).
                (
                    (j.depth, dfmt),
                    (&result, proxy_fmt),
                    (&color, proxy_fmt),
                    (j.depth, dfmt),
                    j.depth_area,
                    CrossEyeParams {
                        depth_a,
                        depth_b,
                        cross_ax: 1.0,
                        cross_bx: 0.0,
                        cross_cx: 0.0,
                        cross_ay: 1.0,
                        cross_by: 0.0,
                    },
                )
            } else {
                // Safe dummy SRV bindings (never sampled when CrossFlags bits 0 and 4 are 0).
                let dummy_depth_fmt = depth_srv_format(j.depth_format).unwrap_or(proxy_fmt);
                let dummy_depth_res = if dummy_depth_fmt == proxy_fmt { &color } else { j.depth };
                (
                    (dummy_depth_res, dummy_depth_fmt),
                    (&result, proxy_fmt),
                    (&color, proxy_fmt),
                    (dummy_depth_res, dummy_depth_fmt),
                    j.depth_area,
                    CrossEyeParams {
                        depth_a: 0.0,
                        depth_b: 0.0,
                        cross_ax: 1.0,
                        cross_bx: 0.0,
                        cross_cx: 0.0,
                        cross_ay: 1.0,
                        cross_by: 0.0,
                    },
                )
            };
        let prev_depth_srv = if let Some(ref pd) = prev_depth_res {
            cross_flags |= CROSS_FLAG_HAS_PREV_DEPTH;
            (pd, DXGI_FORMAT_R16_FLOAT)
        } else {
            (&color, proxy_fmt)
        };

        let k: [u32; 36] = [
            j.crop[0],
            j.crop[1],
            j.motion_area.width,
            j.motion_area.height,
            j.at[0],
            j.at[1],
            paper_white.to_bits(),
            blend.to_bits(),
            j.feather[0].to_bits(),
            j.feather[1].to_bits(),
            j.edges,
            u32::from(j.show_boundary) << 2,
            RATIO_MAX_LUMA.to_bits(),
            j.motion_area.left,
            j.motion_area.top,
            mv_scale_crop[0].to_bits(),
            mv_scale_crop[1].to_bits(),
            origin_delta[0].to_bits(),
            origin_delta[1].to_bits(),
            cross_flags,
            j.depth_area.left,
            j.depth_area.top,
            j.depth_area.width,
            j.depth_area.height,
            od_area.left,
            od_area.top,
            od_area.width,
            od_area.height,
            xp.depth_a.to_bits(),
            xp.depth_b.to_bits(),
            xp.cross_ax.to_bits(),
            xp.cross_bx.to_bits(),
            xp.cross_cx.to_bits(),
            xp.cross_ay.to_bits(),
            xp.cross_by.to_bits(),
            0,
        ];

        let dispatched = self.codec.as_mut().is_some_and(|codec| {
            codec.run_reproject(
                j.device,
                j.list,
                (&result, proxy_fmt),
                (&color, proxy_fmt),
                (j.motion, mv_fmt),
                depth_srv,
                other_src_srv,
                other_proxy_srv,
                other_depth_srv,
                prev_depth_srv,
                (j.output, j.format),
                &k,
                j.crop,
            )
        });
        uav_barrier(j.list, j.output);
        if let Some((_, ref or, _, _, _, _, _, _)) = cross_info {
            transition_batch(j.list, &[(&result, srv, uav), (or, srv, uav)]);
        } else {
            transition_batch(j.list, &[(&result, srv, uav)]);
        }
        stamp(self, 3);
        if time_this {
            if let Some(t) = &self.timer {
                t.resolve(j.list, j.frame, j.eye);
            }
        }
        if dispatched {
            self.contexts[index].last = j.frame;
            REPROJ_EVALS[j.eye].fetch_add(1, Relaxed);
            if cross_info.is_some() {
                CROSS_EYE_EVALS[j.eye].fetch_add(1, Relaxed);
            }
        }
        dispatched
    }

    unsafe fn run_reproject_pending(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        p: PendingReproject,
        want_cross_eye: bool,
    ) -> bool {
        let job = Job {
            list,
            device,
            output: &p.output,
            format: p.format,
            at: p.at,
            crop: p.crop,
            motion: &p.motion,
            motion_area: p.motion_area,
            motion_format: p.motion_format,
            depth: &p.depth,
            depth_area: p.depth_area,
            depth_format: p.depth_format,
            motion_scale: p.motion_scale,
            motion_span: p.motion_span,
            output_span: p.output_span,
            feather: p.feather,
            edges: p.edges,
            origin: p.origin,
            reinhard: false,
            show_boundary: p.show_boundary,
            eye: 0,
            frame: p.frame,
            camera_near: p.camera_near,
            camera_far: p.camera_far,
            camera_fov: p.camera_fov,
            camera_aspect: p.camera_aspect,
            depth_inverted: p.depth_inverted,
        };
        self.run_reproject(p.index, &job, want_cross_eye, p.temporal_valid)
    }

    /// Encode crop -> proxy (at working scale), evaluate DLSS 5 NR, decode/ratio-resolve back onto eye crop.
    unsafe fn run(&mut self, index: usize, j: &Job) -> bool {
        let (Some(n), Some(color), Some(result)) = (
            self.ngx,
            self.contexts[index].color.clone(),
            self.contexts[index].output.clone(),
        ) else {
            return true;
        };
        let (w, h, proxy_fmt, feature, params, style) = {
            let c = &mut self.contexts[index];
            c.last = j.frame;
            (c.w, c.h, c.format, c.feature, Params(c.params as *mut c_void), c.style)
        };
        // Retain private textures on the game's command list until the GPU finishes executing it!
        let _ = cvr_gpu::command_resources::keep(j.list, &[color.as_raw(), result.as_raw()]);

        let time_this = self.timer.is_some()
            && (core::ptr::read_volatile(&raw const CyberpunkVR_XrRateLog) != 0 || (j.frame & 3) == 0);
        let stamp = |s: &State, slot: u32| {
            if time_this {
                if let Some(t) = &s.timer {
                    t.stamp(j.list, j.frame, j.eye, slot);
                }
            }
        };

        let (uav, srv) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let paper_white = get!(CyberpunkVR_NrPaperWhite);
        let same_size = w == j.crop[0] && h == j.crop[1];
        let base_flags = u32::from(j.reinhard)
            | (u32::from(same_size) << 1)
            | (u32::from(j.show_boundary) << 2);
        let max_ratio = if j.reinhard { REINHARD_MAX_LUMA } else { RATIO_MAX_LUMA };

        // Compute motion scale and optional foveated gaze shift BEFORE barriers so Shift runs alongside Encode!
        let (render_x, render_y) = (
            j.motion_scale[0] * j.motion_span[0] as f32,
            j.motion_scale[1] * j.motion_span[1] as f32,
        );
        let mv_mode = get!(CyberpunkVR_NrMVecScaleMode);
        let (base_x, base_y) = match mv_mode {
            1 => (render_x, render_y),
            2 => (-render_x, -render_y),
            3 => (
                j.output_span[0] as f32 * (w as f32 / j.crop[0].max(1) as f32),
                j.output_span[1] as f32 * (h as f32 / j.crop[1].max(1) as f32),
            ),
            _ => (1.0, 1.0),
        };
        let mv_scale = [base_x * get!(CyberpunkVR_NrMotionScaleX), base_y * get!(CyberpunkVR_NrMotionScaleY)];

        let fresh = self.contexts[index].fresh;
        let prev_origin = self.contexts[index].origin;
        self.contexts[index].origin = j.origin;
        let moved = [j.origin[0] as i32 - prev_origin[0] as i32, j.origin[1] as i32 - prev_origin[1] as i32];
        let per_output = if mv_mode == 3 {
            [w as f32 / j.crop[0].max(1) as f32, h as f32 / j.crop[1].max(1) as f32]
        } else {
            [
                j.motion_span[0] as f32 / j.output_span[0].max(1) as f32,
                j.motion_span[1] as f32 / j.output_span[1].max(1) as f32,
            ]
        };
        let mut reset = fresh;
        let mut shift_add: Option<[f32; 2]> = None;
        if !fresh && moved != [0, 0] {
            FOVEATED_MOVES[j.eye].fetch_add(1, Relaxed);
            if crate::foveated_nr::is_large_saccade(moved, j.crop) {
                // Large saccade (>60% crop jump): skip motion shift and cleanly reset NR temporal history!
                reset = true;
                FOVEATED_MOVES[2 + j.eye].fetch_add(1, Relaxed);
            } else {
                shift_add = crate::foveated_nr::motion_shift(moved, per_output, mv_scale);
                if shift_add.is_none() {
                    reset = true;
                    FOVEATED_MOVES[2 + j.eye].fetch_add(1, Relaxed);
                }
            }
        }

        // Optionally snapshot linearized inv_z into `prev_depth` (R16_FLOAT @ work res) for alt-eye temporal occlusion guard.
        let alt_mode = get!(CyberpunkVR_NrAlternateEyes);
        let want_prev_depth = (alt_mode == crate::foveated_nr::ALT_EYES_REPROJECT
            || alt_mode == crate::foveated_nr::ALT_EYES_TEMPORAL)
            && !j.reinhard;
        let depth_copy_info = if want_prev_depth
            && self.codec.as_ref().is_some_and(|c| c.depth_copy.is_some())
        {
            depth_srv_format(j.depth_format).and_then(|dfmt| {
                let depth_inv = match get!(CyberpunkVR_NrDepthConversion) {
                    1 => false,
                    2 => true,
                    _ => j.depth_inverted,
                };
                let (depth_a, depth_b) = depth_linear_params(j.camera_near, j.camera_far, depth_inv)?;
                if self.contexts[index].prev_depth.is_none() {
                    self.contexts[index].prev_depth = texture_of(
                        j.device,
                        w,
                        h,
                        DXGI_FORMAT_R16_FLOAT,
                        srv,
                        w!("CVR_NR_PrevDepth"),
                    );
                }
                let pd = self.contexts[index].prev_depth.clone()?;
                let _ = cvr_gpu::command_resources::keep(j.list, &[pd.as_raw(), j.depth.as_raw()]);
                Some((pd, dfmt, (depth_a, depth_b)))
            })
        } else {
            None
        };

        // ---- BATCH 1 (pre-Encode): j.output UAV->SRV, proxy SRV->UAV (+ prev_depth SRV->UAV) ----
        if depth_copy_info.is_some() {
            self.contexts[index].prev_depth_valid = false;
        }
        stamp(self, 0);
        if let Some((ref pd, _, _)) = depth_copy_info {
            transition_batch(j.list, &[(j.output, uav, srv), (&color, srv, uav), (pd, srv, uav)]);
        } else {
            transition_batch(j.list, &[(j.output, uav, srv), (&color, srv, uav)]);
        }
        {
            let Some(codec) = self.codec.as_mut() else { return true };
            codec.run(
                j.device,
                j.list,
                CodecKind::Encode,
                j.output,
                j.format,
                None,
                &color,
                proxy_fmt,
                CodecParams {
                    crop: j.crop,
                    work: [w, h],
                    offset: j.at,
                    paper_white,
                    color_strength: 1.0,
                    feather: [0.0; 2],
                    edges: 0,
                    flags: base_flags & !4u32,
                    max_ratio,
                },
            );
            if let Some((ref pd, dfmt, (depth_a, depth_b))) = depth_copy_info {
                codec.run(
                    j.device,
                    j.list,
                    CodecKind::DepthCopy,
                    j.depth,
                    dfmt,
                    None,
                    pd,
                    DXGI_FORMAT_R16_FLOAT,
                    CodecParams {
                        crop: [j.depth_area.width, j.depth_area.height],
                        work: [w, h],
                        offset: [j.depth_area.left, j.depth_area.top],
                        paper_white: depth_a,
                        color_strength: depth_b,
                        feather: [0.0; 2],
                        edges: 0,
                        flags: 0,
                        max_ratio: 1.0,
                    },
                );
            }
        }
        // Run optional motion shift in the SAME pre-NR phase (disjoint resources -> zero barrier between Encode & Shift!)
        let shifted = if let Some(add) = shift_add {
            let copy = self.shift_motion(index, j, add);
            if let Some(ref c) = copy {
                let _ = cvr_gpu::command_resources::keep(j.list, &[c.as_raw()]);
            } else {
                reset = true;
                FOVEATED_MOVES[2 + j.eye].fetch_add(1, Relaxed);
                if !SHIFT_FAIL_LOGGED.swap(true, Relaxed) {
                    log(&format!("[nr] foveated motion shift failed for format {}: resetting history on move\n", j.motion_format.0));
                }
            }
            copy
        } else {
            None
        };

        // ---- BATCH 2 (pre-NR): j.output SRV->UAV, proxy UAV->SRV (+ prev_depth/motion_copy UAV->SRV) ----
        match (&depth_copy_info, &shifted) {
            (Some((pd, _, _)), Some(copy)) => {
                transition_batch(j.list, &[(j.output, srv, uav), (&color, uav, srv), (pd, uav, srv), (copy, uav, srv)]);
            }
            (Some((pd, _, _)), None) => {
                transition_batch(j.list, &[(j.output, srv, uav), (&color, uav, srv), (pd, uav, srv)]);
            }
            (None, Some(copy)) => {
                transition_batch(j.list, &[(j.output, srv, uav), (&color, uav, srv), (copy, uav, srv)]);
            }
            (None, None) => {
                transition_batch(j.list, &[(j.output, srv, uav), (&color, uav, srv)]);
            }
        }
        stamp(self, 1);

        let p = params;
        p.set_ptr(c"DLSSNR.Color", color.as_raw());
        p.set_ptr(c"DLSSNR.Output", result.as_raw());
        p.set_ptr(c"DLSSNR.MVec", shifted.as_ref().unwrap_or(j.motion).as_raw());
        p.set_ptr(c"DLSSNR.Depth", j.depth.as_raw());
        let d = j.depth_area;
        let m = if shifted.is_some() { EyeArea { left: 0, top: 0, ..j.motion_area } } else { j.motion_area };
        for (name, v) in [
            (c"Width", w),
            (c"Height", h),
            (c"OutWidth", w),
            (c"OutHeight", h),
            (c"DLSSNR.Width", w),
            (c"DLSSNR.Height", h),
            (c"DLSSNR.ColorSubrectBaseX", 0),
            (c"DLSSNR.ColorSubrectBaseY", 0),
            (c"DLSSNR.ColorSubrectWidth", w),
            (c"DLSSNR.ColorSubrectHeight", h),
            (c"DLSSNR.OutputSubrectBaseX", 0),
            (c"DLSSNR.OutputSubrectBaseY", 0),
            (c"DLSSNR.OutputSubrectWidth", w),
            (c"DLSSNR.OutputSubrectHeight", h),
            (c"DLSSNR.DepthSubrectBaseX", d.left),
            (c"DLSSNR.DepthSubrectBaseY", d.top),
            (c"DLSSNR.DepthSubrectWidth", d.width),
            (c"DLSSNR.DepthSubrectHeight", d.height),
            (c"DLSSNR.MVecSubrectBaseX", m.left),
            (c"DLSSNR.MVecSubrectBaseY", m.top),
            (c"DLSSNR.MVecSubrectWidth", m.width),
            (c"DLSSNR.MVecSubrectHeight", m.height),
            (c"DLSSNR.InputWidth", w),
            (c"DLSSNR.InputHeight", h),
            (c"DLSSNR.OutputWidth", w),
            (c"DLSSNR.OutputHeight", h),
        ] {
            p.set_uint(name, v);
        }
        p.set_float(c"DLSSNR.ScalingRatio", 1.0);
        p.set_float(c"DLSSNR.Scale", 1.0);
        p.set_uint(c"DLSSNR.Upscaling", 0);
        p.set_float(c"DLSSNR.MVecScaleX", mv_scale[0]);
        p.set_float(c"DLSSNR.MVecScaleY", mv_scale[1]);
        p.set_uint(c"DLSSNR.DepthInverted", u32::from(get!(CyberpunkVR_NrDepthConversion) != 1));
        p.set_uint(c"DLSSNR.Enabled", 1);
        p.set_uint(c"DLSSNR.Reset", u32::from(get!(CyberpunkVR_NrReset) != 0 || reset));
        self.contexts[index].fresh = false;
        set_tuning(p, style);
        p.set_uint(c"DLSSNR.UICorrection", 0);
        p.set_uint(c"DLSS.Indicator.Invert.X.Axis", 0);
        p.set_uint(c"DLSS.Indicator.Invert.Y.Axis", 0);

        let r = cvr_engine::code::guarded_call4(
            n.evaluate,
            j.list.as_raw(),
            feature as *mut c_void,
            params.0,
            core::ptr::null_mut(),
        );
        let Some(r) = r.map(|r| r as usize as u32) else {
            if let Some(ref copy) = shifted {
                transition_batch(j.list, &[(copy, srv, uav)]);
            }
            return false;
        };
        stamp(self, 2);
        put!(CyberpunkVR_NrLastResult, r);
        if self.evaluate_logs < 8 {
            self.evaluate_logs += 1;
            let fmt_s = if proxy_fmt == DXGI_FORMAT_R8G8B8A8_UNORM { "RGBA8" } else { "RGBA16F" };
            log(&format!(
                "[nr] evaluate handle {:#x} -> 0x{r:08X} (crop {}x{} at {},{}, work {w}x{h} {fmt_s}, mv {}x{} scale {:.2},{:.2})\n",
                self.contexts[index].handle, j.crop[0], j.crop[1], j.at[0], j.at[1], m.width, m.height, mv_scale[0], mv_scale[1]
            ));
        }
        if ngx_failed(r) {
            if let Some(ref copy) = shifted {
                transition_batch(j.list, &[(copy, srv, uav)]);
            }
            // Auto-fallback RGBA8 -> RGBA16F if this runtime build rejects 8-bit proxy on first eval!
            if proxy_fmt == DXGI_FORMAT_R8G8B8A8_UNORM && self.contexts[index].evals == 0 && r == 0xBAD0_0005 {
                if !RGBA8_UNSUPPORTED.swap(true, Relaxed) {
                    log("[nr] RGBA8 proxy rejected (0xBAD00005) — auto-falling back to RGBA16F\n");
                }
                self.contexts[index].superseded = true;
            }
            return true;
        }
        self.contexts[index].evals = self.contexts[index].evals.saturating_add(1);
        self.contexts[index].last_eval = j.frame;
        self.contexts[index].prev_depth_valid = depth_copy_info.is_some();

        // ---- BATCH 3 (pre-Decode): result UAV->SRV (+ motion_copy SRV->UAV if shifted); proxy already in SRV! ----
        if let Some(ref copy) = shifted {
            transition_batch(j.list, &[(&result, uav, srv), (copy, srv, uav)]);
        } else {
            transition_batch(j.list, &[(&result, uav, srv)]);
        }
        let intensity = get!(CyberpunkVR_NrIntensity).clamp(0.0, 2.0);
        let blend = get!(CyberpunkVR_NrColorStrength).clamp(0.0, 1.0)
            * if intensity <= 0.0 { 0.0 } else { intensity.max(1.0) };
        if let Some(codec) = self.codec.as_mut() {
            codec.run(
                j.device,
                j.list,
                CodecKind::Decode,
                &result,
                proxy_fmt,
                Some((&color, proxy_fmt)),
                j.output,
                j.format,
                CodecParams {
                    crop: j.crop,
                    work: [w, h],
                    offset: j.at,
                    paper_white,
                    color_strength: blend,
                    feather: j.feather,
                    edges: j.edges,
                    flags: base_flags,
                    max_ratio,
                },
            );
        }
        // ---- BATCH 4 (post-Decode): result SRV->UAV (returns all resources to exact rest states!) ----
        transition_batch(j.list, &[(&result, srv, uav)]);
        stamp(self, 3);
        if time_this {
            if let Some(t) = &self.timer {
                t.resolve(j.list, j.frame, j.eye);
            }
        }
        true
    }

    unsafe fn read_times(&mut self, present: u32) {
        let Some(t) = &self.timer else { return };
        let frame = present.wrapping_sub(8);
        let eyes = WRITTEN[(frame % TIMER_FRAMES) as usize].swap(0, Relaxed);
        if eyes != 0 {
            let first = Timer::index(frame, 0, 0) as usize;
            let range = D3D12_RANGE { Begin: first * 8, End: (first + 2 * TIMER_STAMPS as usize) * 8 };
            let mut data = core::ptr::null_mut();
            if t.readback.Map(0, Some(&range), Some(&mut data)).is_ok() && !data.is_null() {
                let all = core::slice::from_raw_parts((data as *const u64).add(first), 2 * TIMER_STAMPS as usize);
                for eye in 0..2 {
                    let s = &all[eye * TIMER_STAMPS as usize..(eye + 1) * TIMER_STAMPS as usize];
                    if eyes & (1 << eye) == 0 || s[1] < s[0] || s[2] < s[1] || s[3] < s[2] {
                        continue;
                    }
                    for phase in 0..3 {
                        self.gpu_sum[eye * 3 + phase] += (s[phase + 1] - s[phase]) as f64 * t.ticks_to_ms;
                    }
                    self.gpu_count[eye] += 1;
                }
                t.readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
        }
        let now = windows::Win32::System::SystemInformation::GetTickCount64();
        if self.gpu_window == 0 {
            self.gpu_window = now;
        }
        if now - self.gpu_window < 1000 {
            return;
        }
        let mut ms = [0.0f32; 6];
        for (i, v) in ms.iter_mut().enumerate() {
            let n = self.gpu_count[i / 3];
            *v = if n != 0 { (self.gpu_sum[i] / f64::from(n)) as f32 } else { 0.0 };
            self.gpu_sum[i] = 0.0;
        }
        put!(CyberpunkVR_NrGpuMs, ms);
        self.gpu_count = [0; 2];
        self.gpu_window = now;
    }

    unsafe fn count_frame(&mut self) {
        let n = PASSES_SINCE_PRESENT.swap(0, Relaxed);
        self.presents += 1;
        self.passes += n;
        self.most = self.most.max(n);
        let now = windows::Win32::System::SystemInformation::GetTickCount64();
        if self.frame_window == 0 {
            self.frame_window = now;
        }
        if now - self.frame_window < 1000 {
            return;
        }
        let seconds = (now - self.frame_window) as f64 / 1000.0;
        let stats = [
            (f64::from(self.presents) / seconds) as f32,
            (f64::from(self.passes) / f64::from(self.presents)) as f32,
            self.most as f32,
        ];
        put!(CyberpunkVR_NrPassesPerSec, (f64::from(self.passes) / seconds) as f32);
        put!(CyberpunkVR_NrFrameStats, stats);
        for (shown, counted) in FOVEATED_MOVES_SHOWN.iter().zip(&FOVEATED_MOVES) {
            shown.store(counted.swap(0, Relaxed), Relaxed);
        }
        if core::ptr::read_volatile(&raw const CyberpunkVR_XrRateLog) != 0 && get!(CyberpunkVR_NrEnable) != 0 {
            let (used, budget) = match self.luid {
                Some(l) => self.vram(l).unwrap_or((-1.0, -1.0)),
                None => (-1.0, -1.0),
            };
            let g = get!(CyberpunkVR_NrGpuMs);
            let cw = LAST_DIMS[0].load(Relaxed);
            let ch = LAST_DIMS[1].load(Relaxed);
            let ww = LAST_DIMS[2].load(Relaxed);
            let wh = LAST_DIMS[3].load(Relaxed);
            let fmt = if LAST_FMT_IS_RGBA8.load(Relaxed) { "RGBA8" } else { "RGBA16F" };
            log(&format!(
                "[nr] fps {:.1} ({:.2} pass/f) | crop {cw}x{ch} work {ww}x{wh} {fmt} | GPU ms L:{:.2} ({:.2}+{:.2}+{:.2}) R:{:.2} ({:.2}+{:.2}+{:.2}) | ctx {} VRAM {used:.0}/{budget:.0} MB\n",
                stats[0],
                stats[1],
                g[0] + g[1] + g[2],
                g[0],
                g[1],
                g[2],
                g[3] + g[4] + g[5],
                g[3],
                g[4],
                g[5],
                get!(CyberpunkVR_NrContexts)
            ));
        }
        self.frame_window = now;
        self.presents = 0;
        self.passes = 0;
        self.most = 0;
    }

    fn teardown(&mut self, why: &str) {
        self.frame_eval = None;
        self.pending_reproject = None;
        HAS_PENDING_REPROJECT.store(false, Release);
        for i in 0..self.contexts.len() {
            if self.contexts[i].handle != 0 {
                unsafe { self.release_context(i, why) };
            }
        }
        if let Some(n) = self.ngx {
            if n.started && n.shutdown != 0 && n.device_raw != 0 {
                let r = unsafe {
                    cvr_engine::code::guarded_call4(
                        n.shutdown,
                        n.device_raw as *mut c_void,
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                    )
                }
                .map_or(0, |r| r as usize as u32);
                log(&format!("[nr] DLSS 5 runtime Shutdown1: 0x{r:08X}\n"));
            }
        }
        self.ngx = None;
        put!(CyberpunkVR_NrInited, 0);
    }
}

unsafe fn after_evaluate(list: *mut c_void, handle: *const c_void, params: *const c_void) {
    if in_menu() {
        return;
    }
    let eye = crate::engine_stereo_dlss::cvr_engine_stereo_dlss_evaluating_eye();
    let areas = if eye >= 0 { crate::engine_stereo_dlss::evaluating_areas() } else { None };
    let per_eye = areas.is_some();
    if !per_eye && crate::engine_stereo::cvr_engine_stereo_enabled() {
        return;
    }
    let (Some((output, od)), Some((motion, md)), Some((depth, dd))) = (
        read_resource(params, c"Output"),
        read_resource(params, c"MotionVectors"),
        read_resource(params, c"Depth"),
    ) else {
        return;
    };
    let whole = |d: &D3D12_RESOURCE_DESC| EyeArea { left: 0, top: 0, width: d.Width as u32, height: d.Height };
    let full = areas.unwrap_or(EyeAreas {
        color: EyeArea::default(),
        output: whole(&od),
        motion: whole(&md),
        depth: whole(&dd),
        motion_scale: [1.0; 2],
        camera_near: 0.0,
        camera_far: 0.0,
        camera_fov: 0.0,
        camera_aspect: 0.0,
        depth_inverted: true,
    });
    let inside = |a: &EyeArea, d: &D3D12_RESOURCE_DESC| {
        a.width != 0 && a.height != 0 && u64::from(a.left + a.width) <= d.Width && a.top + a.height <= d.Height
    };
    if !inside(&full.output, &od) || !inside(&full.motion, &md) || !inside(&full.depth, &dd) {
        return;
    }
    let frame = PRESENT_FRAME.load(Relaxed);
    let alt_mode = get!(CyberpunkVR_NrAlternateEyes);
    let is_off_eye = per_eye && (eye == 1) != (frame & 1 != 0);
    if alt_mode == crate::foveated_nr::ALT_EYES_SKIP && is_off_eye {
        return;
    }
    let mut device: Option<ID3D12Device> = None;
    if output.GetDevice(&mut device).is_err() {
        return;
    }
    let Some(device) = device else { return };
    let Some(list) = ID3D12GraphicsCommandList::from_raw_borrowed(&list) else { return };
    let eye_idx = usize::from(eye == 1);

    let fnr = crate::foveated_nr::get_settings();
    let imm_gen = crate::foveated_nr::immediate_generation();
    let now_ms = windows::Win32::System::SystemInformation::GetTickCount64();

    let mut s = state();
    if s.luid.is_none() {
        s.luid = Some(device.GetAdapterLuid());
    }
    if !codec_reads(&device, od.Format) {
        log(&format!("[nr] DLSS output format {} unsupported by codec\n", od.Format.0));
        fault(7);
        return;
    }
    s.init();
    if s.ngx.is_none() {
        return;
    }

    let immediate = imm_gen != s.last_immediate_gen;
    s.last_immediate_gen = imm_gen;
    let want_w = if fnr.enabled != 0 { fnr.width_percent } else { 100.0 };
    let want_h = if fnr.enabled != 0 { fnr.height_percent } else { 100.0 };
    let (eff_w_pct, eff_h_pct, eff_scale) = s.settle.update((want_w, want_h, fnr.scale_mode), now_ms, immediate);

    let base_axis = crate::foveated::eye_axis(eye_idx);
    let (axis, _) = if fnr.enabled != 0 && fnr.gaze != 0 {
        crate::eye_gaze::nr_centre(eye_idx, base_axis)
    } else {
        (base_axis, false)
    };
    let (out_area, depth_area, motion_area, feather, edges, origin) =
        if let Some(crop) = crate::foveated_nr::nr_crop(full.output, full.depth, full.motion, [eff_w_pct, eff_h_pct], axis) {
            let fpx = crate::foveated_nr::feather_px(crop.output, fnr.feather_percent);
            (
                crop.output,
                crop.depth,
                crop.motion,
                fpx,
                crop.interior,
                [crop.output.left - full.output.left, crop.output.top - full.output.top],
            )
        } else {
            (full.output, full.depth, full.motion, [0.0; 2], 0, [0, 0])
        };

    let work = crate::foveated_nr::work_size([out_area.width, out_area.height], eff_scale);
    let want_rgba8 = fnr.proxy_format == crate::foveated_nr::PROXY_FMT_RGBA8 && !RGBA8_UNSUPPORTED.load(Relaxed);
    let proxy_fmt = if want_rgba8 { DXGI_FORMAT_R8G8B8A8_UNORM } else { DXGI_FORMAT_R16G16B16A16_FLOAT };
    let preset = get!(CyberpunkVR_NrPreset);
    let style = get!(CyberpunkVR_NrStyle);

    if eye_idx == 0 {
        LAST_DIMS[0].store(out_area.width, Relaxed);
        LAST_DIMS[1].store(out_area.height, Relaxed);
        LAST_DIMS[2].store(work[0], Relaxed);
        LAST_DIMS[3].store(work[1], Relaxed);
        LAST_DIMS[4].store(full.output.width, Relaxed);
        LAST_DIMS[5].store(full.output.height, Relaxed);
        LAST_FMT_IS_RGBA8.store(want_rgba8, Relaxed);
    }

    let Some(index) = s.context_for(handle as usize, &device, list, work[0], work[1], proxy_fmt, preset, style) else {
        return;
    };
    let c = &s.contexts[index];
    if c.broken || c.w != work[0] || c.h != work[1] || c.created == frame {
        return;
    }
    if s.timer.is_none() && !s.timer_tried {
        s.timer_tried = true;
        s.timer = Timer::new(&device);
    }
    let depth_srv_fmt = if (dd.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0) != 0 {
        DXGI_FORMAT_UNKNOWN
    } else {
        dd.Format
    };
    let job = Job {
        list,
        device: &device,
        output: &output,
        format: od.Format,
        at: [out_area.left, out_area.top],
        crop: [out_area.width, out_area.height],
        motion: &motion,
        motion_area,
        motion_format: md.Format,
        depth: &depth,
        depth_area,
        depth_format: depth_srv_fmt,
        motion_scale: full.motion_scale,
        motion_span: [full.motion.width, full.motion.height],
        output_span: [full.output.width, full.output.height],
        feather,
        edges,
        origin,
        reinhard: fnr.codec_mode == crate::foveated_nr::CODEC_LEGACY_REINHARD,
        show_boundary: fnr.show_boundary != 0 && edges != 0,
        eye: eye_idx,
        frame,
        camera_near: full.camera_near,
        camera_far: full.camera_far,
        camera_fov: full.camera_fov,
        camera_aspect: full.camera_aspect,
        depth_inverted: full.depth_inverted,
    };
    let moved = {
        let c = &s.contexts[index];
        [job.origin[0] as i32 - c.origin[0] as i32, job.origin[1] as i32 - c.origin[1] as i32]
    };
    let want_cross_eye = alt_mode == crate::foveated_nr::ALT_EYES_REPROJECT;
    let reproj_plan = {
        let c = &s.contexts[index];
        can_reproject_alt_eye(
            alt_mode,
            per_eye,
            is_off_eye,
            job.reinhard,
            get!(CyberpunkVR_NrReset) != 0,
            c.evals,
            c.fresh,
            frame,
            c.last_eval,
            moved,
            job.crop,
        )
    };
    if let Some(temporal_valid) = reproj_plan {
        if want_cross_eye
            && eye_idx == 0
            && s.frame_eval.as_ref().is_none_or(|fe| fe.frame != frame || fe.eye != 1)
        {
            s.pending_reproject = Some(PendingReproject {
                list_raw: list.as_raw() as usize,
                index,
                frame,
                output: output.clone(),
                format: od.Format,
                at: job.at,
                crop: job.crop,
                motion: motion.clone(),
                motion_area: job.motion_area,
                motion_format: job.motion_format,
                depth: depth.clone(),
                depth_area: job.depth_area,
                depth_format: job.depth_format,
                motion_scale: job.motion_scale,
                motion_span: job.motion_span,
                output_span: job.output_span,
                feather: job.feather,
                edges: job.edges,
                origin: job.origin,
                show_boundary: job.show_boundary,
                camera_near: job.camera_near,
                camera_far: job.camera_far,
                camera_fov: job.camera_fov,
                camera_aspect: job.camera_aspect,
                depth_inverted: job.depth_inverted,
                temporal_valid,
            });
            HAS_PENDING_REPROJECT.store(true, Release);
            return;
        }
        if s.run_reproject(index, &job, want_cross_eye, temporal_valid) {
            return;
        }
    }
    if s.run(index, &job) {
        if !ngx_failed(get!(CyberpunkVR_NrLastResult)) {
            let mut evals = get!(CyberpunkVR_NrEvals);
            evals[eye_idx] = evals[eye_idx].wrapping_add(1);
            put!(CyberpunkVR_NrEvals, evals);
            PASSES_SINCE_PRESENT.fetch_add(1, Relaxed);
            if per_eye && want_cross_eye {
                s.frame_eval = Some(FrameEval {
                    frame,
                    eye: eye_idx,
                    index,
                    output_span: job.output_span,
                    origin: job.origin,
                    crop: job.crop,
                    depth: depth.clone(),
                    depth_area: job.depth_area,
                    depth_format: job.depth_format,
                });
                if eye_idx == 1
                    && s.pending_reproject
                        .as_ref()
                        .is_some_and(|p| p.list_raw == list.as_raw() as usize && p.frame == frame)
                {
                    if let Some(p) = s.pending_reproject.take() {
                        HAS_PENDING_REPROJECT.store(false, Release);
                        s.run_reproject_pending(&device, list, p, want_cross_eye);
                    }
                }
            }
        }
    } else {
        s.pending_reproject = None;
        s.frame_eval = None;
        HAS_PENDING_REPROJECT.store(false, Release);
        log("[nr] evaluate FAULTED -- NR stopped\n");
        fault(6);
    }
}

/// Flushes a deferred Eye-0 cross-eye reprojection on the same command list if Eye 1 skipped or failed NR.
pub(crate) unsafe fn flush_pending_reproject(list: *mut c_void) {
    if !HAS_PENDING_REPROJECT.load(Acquire) {
        return;
    }
    let mut s = state();
    let matches = s.pending_reproject.as_ref().is_some_and(|p| p.list_raw == list as usize);
    if !matches {
        return;
    }
    let Some(p) = s.pending_reproject.take() else {
        HAS_PENDING_REPROJECT.store(false, Release);
        return;
    };
    HAS_PENDING_REPROJECT.store(false, Release);
    if get!(CyberpunkVR_NrEnable) == 0 || get!(CyberpunkVR_NrDisabled) != 0 || in_menu() {
        return;
    }
    if !p.temporal_valid || list.is_null() {
        return;
    }
    let Some(cmd) = ID3D12GraphicsCommandList::from_raw_borrowed(&list) else { return };
    let mut device: Option<ID3D12Device> = None;
    if p.output.GetDevice(&mut device).is_err() {
        return;
    }
    let Some(device) = device else { return };
    s.run_reproject_pending(&device, cmd, p, false);
}

// ---- Detours -------------------------------------------------------------------------------------------------------

unsafe extern "C" fn hooked_evaluate(
    list: *mut c_void,
    handle: *const c_void,
    params: *const c_void,
    callback: *mut c_void,
) -> u32 {
    let f: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut c_void) -> u32 =
        core::mem::transmute(original(&raw const ORIG_EVALUATE));
    let r = f(list, handle, params, callback);
    if get!(CyberpunkVR_NrEnable) != 0
        && get!(CyberpunkVR_NrDisabled) == 0
        && !ngx_failed(r)
        && !list.is_null()
        && !params.is_null()
    {
        after_evaluate(list, handle, params);
    }
    r
}

unsafe extern "C" fn hooked_release(handle: *mut c_void) -> u32 {
    if !handle.is_null() {
        let mut s = state();
        for i in 0..s.contexts.len() {
            if s.contexts[i].handle == handle as usize {
                s.release_context(i, "the game released its DLSS feature");
            }
        }
    }
    let f: unsafe extern "C" fn(*mut c_void) -> u32 = core::mem::transmute(original(&raw const ORIG_RELEASE));
    f(handle)
}

unsafe extern "C" fn hooked_shutdown1(device: *mut c_void) -> u32 {
    state().teardown("game shuts NGX down");
    let f: unsafe extern "C" fn(*mut c_void) -> u32 = core::mem::transmute(original(&raw const ORIG_SHUTDOWN1));
    f(device)
}

unsafe extern "C" fn hooked_shutdown() -> u32 {
    state().teardown("game shuts NGX down");
    let f: unsafe extern "C" fn() -> u32 = core::mem::transmute(original(&raw const ORIG_SHUTDOWN));
    f()
}

fn pe_has_signature(path: &std::path::Path) -> Option<bool> {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    let at = |o: usize, len: usize| head.get(o..o + len).filter(|_| o + len <= n);
    let u16_at = |o: usize| at(o, 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| at(o, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u16_at(0)? != 0x5A4D {
        return None;
    }
    let pe = u32_at(0x3C)? as usize;
    if u32_at(pe)? != 0x0000_4550 {
        return None;
    }
    let optional = pe + 24;
    let directories = match u16_at(optional)? {
        0x20B => optional + 112,
        0x10B => optional + 96,
        _ => return None,
    };
    let security_size = u32_at(directories + 4 * 8 + 4)?;
    Some(security_size != 0)
}

fn runtime_check() -> Result<(), i32> {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else {
        return Ok(());
    };
    let path = dir.join("nvngx_dlssnr.dll");
    let Ok(m) = std::fs::metadata(&path) else {
        log(&format!("[neural-render] no DLSS 5 runtime: {} is missing\n", path.display()));
        return Err(1);
    };
    let signed = pe_has_signature(&path);
    log(&format!(
        "[neural-render] DLSS 5 runtime {} ({:.1} MB, {})\n",
        path.display(),
        m.len() as f64 / 1_048_576.0,
        match signed {
            Some(true) => "signed by NVIDIA",
            Some(false) => "not signed",
            None => "unreadable headers",
        }
    ));
    let helper = cvr_host::paths::file(cvr_host::paths::Folder::Root, FORWARDER);
    if std::fs::metadata(&helper).is_err() {
        log(&format!("[neural-render] DLSS 5 helper {} is missing\n", helper.display()));
        return Err(9);
    }
    Ok(())
}

unsafe fn arm() {
    let Some(core) = module() else { return };
    let evaluate = export(core, c"NVSDK_NGX_D3D12_EvaluateFeature");
    let release = export(core, c"NVSDK_NGX_D3D12_ReleaseFeature");
    if evaluate == 0 {
        return;
    }
    if release == 0 {
        fault(8);
        return;
    }
    let detour = |name: &'static str, target: usize, detour: *const c_void, original: *mut *mut c_void| {
        cvr_engine::hooks::Detour { name, target, absolute: true, detour, original, expect: None }
    };
    let mut detours = vec![detour("NVSDK_NGX_D3D12_ReleaseFeature", release, hooked_release as *const c_void, &raw mut ORIG_RELEASE)];
    let shutdown1 = export(core, c"NVSDK_NGX_D3D12_Shutdown1");
    if shutdown1 != 0 {
        detours.push(detour("NVSDK_NGX_D3D12_Shutdown1", shutdown1, hooked_shutdown1 as *const c_void, &raw mut ORIG_SHUTDOWN1));
    }
    let shutdown = export(core, c"NVSDK_NGX_D3D12_Shutdown");
    if shutdown != 0 {
        detours.push(detour("NVSDK_NGX_D3D12_Shutdown", shutdown, hooked_shutdown as *const c_void, &raw mut ORIG_SHUTDOWN));
    }
    detours.push(detour("NVSDK_NGX_D3D12_EvaluateFeature", evaluate, hooked_evaluate as *const c_void, &raw mut ORIG_EVALUATE));
    match cvr_engine::hooks::install_chain_on_any_build("neural-render", &detours) {
        Ok(()) => {
            for d in &detours {
                log(&format!("[neural-render] hooked {} at {:#x}\n", d.name, d.target));
            }
            put!(CyberpunkVR_NrArmed, 1);
        }
        Err(e) => {
            log(&format!("[neural-render] NGX hooks failed: {e}\n"));
            fault(8);
        }
    }
}

pub fn on_present() {
    let (armed, enabled) = (get!(CyberpunkVR_NrArmed) != 0, get!(CyberpunkVR_NrEnable) != 0);
    if !armed && !enabled {
        return;
    }
    let frame = PRESENT_FRAME.fetch_add(1, Relaxed).wrapping_add(1);
    {
        let mut s = state();
        s.frame_eval = None;
        s.pending_reproject = None;
        HAS_PENDING_REPROJECT.store(false, Release);
        unsafe {
            s.read_times(frame);
            s.count_frame();
            s.reap_idle(frame);
        }
    }
    if enabled && !armed && get!(CyberpunkVR_NrDisabled) == 0 {
        static ASKED: AtomicU8 = AtomicU8::new(0);
        if ASKED.swap(1, Relaxed) == 0 {
            if let Err(reason) = runtime_check() {
                ASKED.store(0, Relaxed);
                fault(reason);
                return;
            }
        }
        unsafe { arm() };
    }
}

// ---- dev_cmd & diagnostics -----------------------------------------------------------------------------------------

pub fn dev_switch(on: bool) {
    if on {
        put!(CyberpunkVR_NrFault, 0);
        put!(CyberpunkVR_NrDisabled, 0);
    }
    put!(CyberpunkVR_NrEnable, i32::from(on));
}

pub fn dev_cmd(rest: &str) -> String {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if let Some(&first) = parts.first() {
        let mut fnr = crate::foveated_nr::get_settings();
        match first {
            "0" | "off" => dev_switch(false),
            "1" | "on" => dev_switch(true),
            "fov" | "foveated" => {
                if let Some(v) = parts.get(1) {
                    fnr.enabled = i32::from(*v != "0" && *v != "off");
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "size" => {
                if let Some(w) = parts.get(1).and_then(|v| v.parse::<f32>().ok()) {
                    let h = parts.get(2).and_then(|v| v.parse::<f32>().ok()).unwrap_or(w);
                    fnr.width_percent = w;
                    fnr.height_percent = h;
                    fnr.enabled = i32::from(w < 100.0 || h < 100.0);
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "scale" => {
                if let Some(v) = parts.get(1) {
                    fnr.scale_mode = match *v {
                        "100" | "0" => 0,
                        "75" | "1" => 1,
                        "50" | "2" => 2,
                        "25" | "3" => 3,
                        _ => fnr.scale_mode,
                    };
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "codec" => {
                if let Some(v) = parts.get(1) {
                    fnr.codec_mode = match *v {
                        "reinhard" | "1" => crate::foveated_nr::CODEC_LEGACY_REINHARD,
                        _ => crate::foveated_nr::CODEC_RATIO_RESOLVE,
                    };
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "fmt" | "format" => {
                if let Some(v) = parts.get(1) {
                    fnr.proxy_format = match *v {
                        "rgba16f" | "16" | "1" => crate::foveated_nr::PROXY_FMT_RGBA16F,
                        _ => crate::foveated_nr::PROXY_FMT_RGBA8,
                    };
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "feather" => {
                if let Some(f) = parts.get(1).and_then(|v| v.parse::<f32>().ok()) {
                    fnr.feather_percent = f;
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "boundary" => {
                if let Some(v) = parts.get(1) {
                    fnr.show_boundary = i32::from(*v != "0" && *v != "off");
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "preset" => {
                if let Some(v) = parts.get(1).and_then(|v| v.parse::<i32>().ok()) {
                    put!(CyberpunkVR_NrPreset, v.clamp(0, 6));
                }
            }
            "style" => {
                if let Some(v) = parts.get(1).and_then(|v| v.parse::<i32>().ok()) {
                    put!(CyberpunkVR_NrStyle, v.clamp(0, 2));
                }
            }
            "alt" => {
                if let Some(v) = parts.get(1) {
                    let mode = match *v {
                        "1" | "hybrid" | "cross" | "reproj" | "on" => crate::foveated_nr::ALT_EYES_REPROJECT,
                        "2" | "skip" => crate::foveated_nr::ALT_EYES_SKIP,
                        "3" | "temporal" | "temp" => crate::foveated_nr::ALT_EYES_TEMPORAL,
                        _ => crate::foveated_nr::ALT_EYES_OFF,
                    };
                    fnr.alt_eyes = mode;
                    crate::foveated_nr::set_settings_immediate(fnr);
                }
            }
            "status" => {}
            _ => {}
        }
    }
    status()
}

pub fn status() -> String {
    let fnr = crate::foveated_nr::get_settings();
    let g = get!(CyberpunkVR_NrGpuMs);
    let cw = LAST_DIMS[0].load(Relaxed);
    let ch = LAST_DIMS[1].load(Relaxed);
    let ww = LAST_DIMS[2].load(Relaxed);
    let wh = LAST_DIMS[3].load(Relaxed);
    let ew = LAST_DIMS[4].load(Relaxed);
    let eh = LAST_DIMS[5].load(Relaxed);
    let fmt = if LAST_FMT_IS_RGBA8.load(Relaxed) { "RGBA8" } else { "RGBA16F" };
    let vram = {
        let mut s = state();
        if let Some(l) = s.luid {
            unsafe { s.vram(l) };
        }
        s.last_vram_mb
    };
    format!(
        "enable {} armed {} inited {} ctx {} dis {} fault {} create 0x{:08X} last 0x{:08X} evals {:?} alt={} reproj=[{}, {}] xeye=[{}, {}] passes/s {:.1} | fov={} size={:.0}x{:.0}% scale={:.0}% codec={} fmt={} eye={}x{} crop={}x{} work={}x{} | gpu_ms L={:.2}({:.2}+{:.2}+{:.2}) R={:.2}({:.2}+{:.2}+{:.2}) | vram={:.0}/{:.0}MB",
        get!(CyberpunkVR_NrEnable),
        get!(CyberpunkVR_NrArmed),
        get!(CyberpunkVR_NrInited),
        get!(CyberpunkVR_NrContexts),
        get!(CyberpunkVR_NrDisabled),
        get!(CyberpunkVR_NrFault),
        get!(CyberpunkVR_NrCreateResult),
        get!(CyberpunkVR_NrLastResult),
        get!(CyberpunkVR_NrEvals),
        get!(CyberpunkVR_NrAlternateEyes),
        REPROJ_EVALS[0].load(Relaxed),
        REPROJ_EVALS[1].load(Relaxed),
        CROSS_EYE_EVALS[0].load(Relaxed),
        CROSS_EYE_EVALS[1].load(Relaxed),
        get!(CyberpunkVR_NrPassesPerSec),
        fnr.enabled,
        fnr.width_percent,
        fnr.height_percent,
        crate::foveated_nr::scale_factor(fnr.scale_mode) * 100.0,
        if fnr.codec_mode == crate::foveated_nr::CODEC_LEGACY_REINHARD { "reinhard" } else { "ratio" },
        fmt,
        ew,
        eh,
        cw,
        ch,
        ww,
        wh,
        g[0] + g[1] + g[2],
        g[0],
        g[1],
        g[2],
        g[3] + g[4] + g[5],
        g[3],
        g[4],
        g[5],
        vram[0],
        vram[1],
    )
}

// ---- UI: Page 6 (FOVEATED) section & Page 9 (ADVANCED) section -----------------------------------------------------

/// Compact Foveated Neural Rendering section drawn on the `FOVEATED` page (Page 6).
pub fn draw_foveated_controls() -> bool {
    use crate::ui;
    use cvr_crt::Arg;
    let nr_on = get!(CyberpunkVR_NrEnable) != 0;
    if !ui::collapsing_header(c"FOVEATED NEURAL RENDER (DLSS 5)", if nr_on { 1 << 5 } else { 0 }) {
        return false;
    }
    let mut s = crate::foveated_nr::get_settings();
    let mut changed = false;

    ui::text_wrapped(
        c"Runs DLSS 5 Neural Rendering only on a foveated region (and optional working scale) of each eye, blending seamlessly into the game's DLSS picture. Saves 4x-8x GPU time and VRAM. Enable DLSS 5 NR under ADVANCED.",
        &[],
    );
    let mut fov_on = s.enabled != 0;
    if ui::checkbox(c"Foveated NR region", &mut fov_on) {
        s.enabled = i32::from(fov_on);
        changed = true;
    }
    ui::tooltip(c"Off = run DLSS 5 Neural Rendering over the whole eye.");

    let mut scale_mode = s.scale_mode;
    if ui::combo(c"NR working scale", &mut scale_mode, &[c"100% (Native)", c"75% (Recommended)", c"50% (Fast)", c"25% (Ultra Fast)"]) {
        s.scale_mode = scale_mode;
        changed = true;
    }
    ui::tooltip(c"Model resolution inside the NR region. Paired with Linear Ratio Resolve, 75%% and 50%% preserve full DLSS sharpness while cutting neural GPU cost dramatically.");

    let mut alt_eyes = s.alt_eyes.clamp(0, crate::foveated_nr::ALT_EYES_TEMPORAL);
    let alt_items: &[&CStr] = if alt_eyes == crate::foveated_nr::ALT_EYES_TEMPORAL {
        &[
            c"Both eyes (Full)",
            c"Alternating (Hybrid Cross-Eye)",
            c"Alternating (Skip, Debug)",
            c"Alternating (Temporal, Debug)",
        ]
    } else {
        &[
            c"Both eyes (Full)",
            c"Alternating (Hybrid Cross-Eye)",
            c"Alternating (Skip, Debug)",
        ]
    };
    if ui::combo(c"NR eye cadence", &mut alt_eyes, alt_items) {
        s.alt_eyes = alt_eyes;
        changed = true;
    }
    ui::tooltip(c"Alternating (Hybrid Cross-Eye) runs DLSS 5 on one eye per frame and blends temporal reprojection with same-frame cross-eye depth warp on the other eye, cutting NR GPU cost nearly in half.");

    ui::begin_disabled(!fov_on);
    changed |= ui::slider_float(c"NR region width", &mut s.width_percent, 20.0, 100.0, c"%.0f %%");
    changed |= ui::slider_float(c"NR region height", &mut s.height_percent, 20.0, 100.0, c"%.0f %%");
    ui::tooltip(c"Size of the foveated NR region in percent of the eye. Rebuilds 1 second after dragging stops.");
    changed |= ui::slider_float(c"NR edge blend", &mut s.feather_percent, 0.0, 100.0, c"%.0f %%");
    ui::tooltip(c"Smoothstep fade-in width from interior edges (0%% = hard border). Applies immediately.");
    let mut gaze_on = s.gaze != 0;
    if ui::checkbox(c"Follow eye gaze", &mut gaze_on) {
        s.gaze = i32::from(gaze_on);
        changed = true;
    }
    ui::tooltip(c"Moves the NR region where you look when eye tracking is active; otherwise stays on the lens axis.");
    ui::begin_disabled(!gaze_on);
    let mut smooth_on = s.gaze_smooth != 0;
    if ui::checkbox(c"Smooth gaze hold", &mut smooth_on) {
        s.gaze_smooth = i32::from(smooth_on);
        changed = true;
    }
    if smooth_on {
        changed |= ui::slider_float(c"Gaze smoothing", &mut s.gaze_smoothing, 0.0, 100.0, c"%.0f %%");
    }
    ui::end_disabled();
    let mut show_b = s.show_boundary != 0;
    if ui::checkbox(c"Show NR boundary", &mut show_b) {
        s.show_boundary = i32::from(show_b);
        changed = true;
    }
    ui::end_disabled();

    if nr_on {
        let cw = LAST_DIMS[0].load(Relaxed);
        let ch = LAST_DIMS[1].load(Relaxed);
        let ww = LAST_DIMS[2].load(Relaxed);
        let wh = LAST_DIMS[3].load(Relaxed);
        let g = get!(CyberpunkVR_NrGpuMs);
        let fmt = if LAST_FMT_IS_RGBA8.load(Relaxed) { c"RGBA8" } else { c"RGBA16F" };
        ui::text_disabled(
            c"Active: crop %ux%u -> work %ux%u (%s) | GPU L %.2f ms  R %.2f ms",
            &[
                Arg::U(cw.into()),
                Arg::U(ch.into()),
                Arg::U(ww.into()),
                Arg::U(wh.into()),
                Arg::S(fmt.as_ptr()),
                Arg::F((g[0] + g[1] + g[2]).into()),
                Arg::F((g[3] + g[4] + g[5]).into()),
            ],
        );
    } else {
        ui::text_disabled(c"DLSS 5 NR is off (enable it under ADVANCED).", &[]);
    }
    if changed {
        crate::foveated_nr::set_settings(s);
    }
    ui::rec_section_end();
    changed
}

/// The ADVANCED page's DLSS 5 NEURAL RENDERING section.
pub fn draw_controls() -> bool {
    use crate::ui;
    use cvr_crt::Arg;
    let checkbox = |label: &CStr, value: *mut i32| {
        let mut on = unsafe { core::ptr::read_volatile(value) } != 0;
        if ui::checkbox(label, &mut on) {
            unsafe { core::ptr::write_volatile(value, i32::from(on)) };
        }
    };
    let slider = |label: &CStr, value: *mut f32, min: f32, max: f32, fmt: &CStr| {
        let mut v = unsafe { core::ptr::read_volatile(value) };
        if ui::slider_float(label, &mut v, min, max, fmt) {
            unsafe { core::ptr::write_volatile(value, v) };
        }
    };
    let combo = |label: &CStr, value: *mut i32, items: &[&CStr]| {
        let mut v = unsafe { core::ptr::read_volatile(value) };
        if ui::combo(label, &mut v, items) {
            unsafe { core::ptr::write_volatile(value, v) };
        }
    };
    if !ui::collapsing_header(
        c"DLSS 5 NEURAL RENDERING",
        if get!(CyberpunkVR_NrEnable) != 0 { 1 << 5 } else { 0 },
    ) {
        return false;
    }
    ui::text_wrapped(
        c"Turn DLSS on in the game's graphics settings, then tick DLSS 5 Neural Render here. Needs an RTX GPU, a DLSS 5 driver (610.88/616.64+) and nvngx_dlssnr.dll in bin\\x64. Starts off at every launch; configure Foveated NR crop & scale on the FOVEATED tab.",
        &[],
    );
    ui::separator();
    checkbox(c"DLSS 5 Neural Render", &raw mut CyberpunkVR_NrEnable);
    ui::tooltip(c"Runs DLSS 5 neural rendering on both eyes (foveated crop + working scale configurable on FOVEATED tab).");
    const FAULTS: [&CStr; 11] = [
        c"",
        c"nvngx_dlssnr.dll (the DLSS 5 runtime) is not in the game's bin\\x64 folder.",
        c"An NGX function is missing.",
        c"The installed NGX runtime does not expose DLSS 5 NR for this game.",
        c"NGX crashed while starting.",
        c"Creating the neural render crashed.",
        c"The neural render pass crashed.",
        c"The game's DLSS picture is in a format this cannot read.",
        c"The DLSS hook could not be put in.",
        c"The port's DLSS 5 helper (cyberpunkvrport\\nvngx.dll_dlssnr.dll) is missing.",
        c"The DLSS 5 runtime would not start on this GPU and driver.",
    ];
    let (red, amber, green) = ([1.0, 0.4, 0.4, 1.0], [1.0, 0.8, 0.35, 1.0], [0.45, 0.9, 0.5, 1.0]);
    if get!(CyberpunkVR_NrDisabled) != 0 {
        let f = get!(CyberpunkVR_NrFault);
        let mut reason: &CStr = if f > 0 && (f as usize) < FAULTS.len() { FAULTS[f as usize] } else { c"NGX error." };
        if f == 3 && get!(CyberpunkVR_NrCreateResult) == 0xBAD0_000C {
            reason = c"NVIDIA driver too old for DLSS 5 (NGX: out of date). Update to 610.88 / 616.64 or newer.";
        }
        ui::text_colored(red, c"Stopped: %s", &[Arg::S(reason.as_ptr())]);
        if ui::button(c"Retry") {
            put!(CyberpunkVR_NrFault, 0);
            put!(CyberpunkVR_NrDisabled, 0);
        }
    } else if get!(CyberpunkVR_NrEnable) == 0 {
        ui::text_disabled(c"Off.", &[]);
    } else if get!(CyberpunkVR_NrArmed) == 0 {
        ui::text_colored(amber, c"Waiting for the game's DLSS.", &[]);
    } else if get!(CyberpunkVR_NrInited) == 0 {
        ui::text_colored(amber, c"Waiting for the first DLSS frame.", &[]);
    } else {
        let n = get!(CyberpunkVR_NrContexts);
        ui::text_colored(green, c"Running: %d eye context%s", &[Arg::I(n), Arg::S(if n == 1 { c"".as_ptr() } else { c"s".as_ptr() })]);
    }
    if get!(CyberpunkVR_NrEnable) == 0 {
        ui::rec_section_end();
        return false;
    }
    let evals = get!(CyberpunkVR_NrEvals);
    ui::text_disabled(
        c"passes/s %.1f   left %u  right %u   last 0x%08X   create 0x%08X",
        &[
            Arg::F(get!(CyberpunkVR_NrPassesPerSec).into()),
            Arg::U(evals[0].into()),
            Arg::U(evals[1].into()),
            Arg::U(get!(CyberpunkVR_NrLastResult).into()),
            Arg::U(get!(CyberpunkVR_NrCreateResult).into()),
        ],
    );
    let stats = get!(CyberpunkVR_NrFrameStats);
    ui::text(
        c"Game frames/s %.1f   NR passes per frame %.2f (most %.0f)",
        &[Arg::F(stats[0].into()), Arg::F(stats[1].into()), Arg::F(stats[2].into())],
    );
    let g = get!(CyberpunkVR_NrGpuMs);
    ui::text(
        c"GPU ms  left: enc %.2f  NR %.2f  dec %.2f   right: enc %.2f  NR %.2f  dec %.2f",
        &g.map(|v| Arg::F(v.into())),
    );
    let mut fnr = crate::foveated_nr::get_settings();
    let mut fnr_changed = false;
    let mut alt_eyes = fnr.alt_eyes.clamp(0, crate::foveated_nr::ALT_EYES_TEMPORAL);
    let alt_items: &[&CStr] = if alt_eyes == crate::foveated_nr::ALT_EYES_TEMPORAL {
        &[
            c"Both eyes (Full)",
            c"Alternating (Hybrid Cross-Eye)",
            c"Alternating (Skip, Debug)",
            c"Alternating (Temporal, Debug)",
        ]
    } else {
        &[
            c"Both eyes (Full)",
            c"Alternating (Hybrid Cross-Eye)",
            c"Alternating (Skip, Debug)",
        ]
    };
    if ui::combo(c"NR eye cadence", &mut alt_eyes, alt_items) {
        fnr.alt_eyes = alt_eyes;
        fnr_changed = true;
    }
    ui::tooltip(c"Alternating (Hybrid Cross-Eye) runs DLSS 5 on one eye per frame and blends temporal reprojection with same-frame cross-eye depth warp on the other eye, cutting NR GPU cost nearly in half.");

    crate::vr_widgets::section(c"OPTIMIZATION & CODEC");
    let mut codec_mode = fnr.codec_mode;
    if ui::combo(c"HDR codec", &mut codec_mode, &[c"Ratio Resolve (Vodka, Sharp)", c"Legacy Reinhard"]) {
        fnr.codec_mode = codec_mode;
        fnr_changed = true;
    }
    ui::tooltip(c"Ratio Resolve preserves full DLSS sharpness and neon hues even at 75%%/50%% working scale and 8-bit proxy.");
    let mut proxy_fmt = fnr.proxy_format;
    if ui::combo(c"Proxy format", &mut proxy_fmt, &[c"RGBA8 (Fast, 50% VRAM)", c"RGBA16F"]) {
        fnr.proxy_format = proxy_fmt;
        fnr_changed = true;
    }
    if fnr_changed {
        crate::foveated_nr::set_settings_immediate(fnr);
    }

    crate::vr_widgets::section(c"MODEL");
    combo(
        c"NR preset",
        &raw mut CyberpunkVR_NrPreset,
        &[c"Default", c"Preset #1", c"Preset #2", c"Preset #3", c"Preset #4", c"Preset #5", c"Preset #6"],
    );
    ui::tooltip(c"Rebuilds automatically when changed.");
    combo(c"NR style", &raw mut CyberpunkVR_NrStyle, &[c"Natural", c"Cinematic", c"Style 2"]);
    slider(c"NR intensity", &raw mut CyberpunkVR_NrIntensity, 0.0, 2.0, c"%.2f");
    slider(c"Local tone strength", &raw mut CyberpunkVR_NrLocalTone, 0.0, 1.0, c"%.2f");
    slider(c"Local structure strength", &raw mut CyberpunkVR_NrLocalStructure, 0.0, 1.0, c"%.2f");
    checkbox(c"Automatic mask", &raw mut CyberpunkVR_NrAutoMask);
    ui::begin_disabled(get!(CyberpunkVR_NrAutoMask) == 0);
    slider(c"Skin structure strength", &raw mut CyberpunkVR_NrSkinStructure, 0.0, 1.0, c"%.2f");
    ui::end_disabled();

    crate::vr_widgets::section(c"MOTION / DEPTH");
    combo(
        c"Motion scale",
        &raw mut CyberpunkVR_NrMVecScaleMode,
        &[c"As given", c"As DLSS (render size)", c"As DLSS, inverted", c"Output size"],
    );
    slider(c"Motion scale X", &raw mut CyberpunkVR_NrMotionScaleX, -2.0, 2.0, c"%.3f");
    slider(c"Motion scale Y", &raw mut CyberpunkVR_NrMotionScaleY, -2.0, 2.0, c"%.3f");
    combo(c"Depth", &raw mut CyberpunkVR_NrDepthConversion, &[c"Game (reversed)", c"Not inverted", c"Inverted"]);
    checkbox(c"Reset the history every frame", &raw mut CyberpunkVR_NrReset);

    crate::vr_widgets::section(c"COLOUR");
    slider(c"Colour strength", &raw mut CyberpunkVR_NrColorStrength, 0.0, 1.0, c"%.2f");
    slider(c"Scene paper white", &raw mut CyberpunkVR_NrPaperWhite, 0.1, 4.0, c"%.2f");
    ui::rec_section_end();
    fnr_changed
}

#[cfg(test)]
mod tests {
    #[test]
    fn ngx_failures_are_the_bad_range() {
        assert!(super::ngx_failed(0xBAD0_0005));
        assert!(super::ngx_failed(0xBAD0_000C));
        assert!(!super::ngx_failed(1));
        assert!(!super::ngx_failed(0xDEAD_0003));
    }
    #[test]
    fn timer_ring_indices() {
        use super::Timer;
        assert_eq!(Timer::index(0, 0, 0), 0);
        assert_eq!(Timer::index(0, 1, 3), 7);
        assert_eq!(Timer::index(16, 0, 0), 0);
        assert_eq!(Timer::index(15, 1, 3), (15 * 2 + 1) * 4 + 3);
    }
}
