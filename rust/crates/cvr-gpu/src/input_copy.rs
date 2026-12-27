//! Framegen's copy of one engine input -- the depth or the motion vectors a frame was rendered with -- into a texture
//! of its own (formerly src/Framegen/InputCopy.cpp; the header keeps `InputTag` and `CopyInput`, which forwards the
//! tag and the fields of `Inputs` it fills).
//!
//! Depth is copied as R32_FLOAT; motion keeps its own format (RG16F, RG32F, or the RGBA16F texture ray tracing writes,
//! whose .xy is the 2D motion FidelityFX reads). The copy is the tag's rectangle (the whole texture when it gives none),
//! the source put back in its tagged state, the copy left in NON_PIXEL_SHADER_RESOURCE; the copy is remade when its
//! size, format or flags change, and only on the source's device.
//!
//! DEPTH. A depth-stencil copy takes no box (D3D12 copies its subresources whole), and COPY_SOURCE costs RDNA a HTILE
//! decompress. Where the list's bindings are free to clobber (`DepthCopy::compute`, the upscaler libraries rebind
//! everything) a typeless depth is read by a compute shader through an SRV: no transition when its state already has
//! NON_PIXEL_SHADER_RESOURCE. Elsewhere a sub-rectangle goes through a whole copy into a shared R32_FLOAT staging
//! texture, once per source and recording, and a box copy from there.
#![allow(unsafe_op_in_unsafe_fn)]
use core::ffi::c_void;
use std::sync::Mutex;
use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_ENABLE_STRICTNESS};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// include/Framegen/InputCopy.hpp's InputTag.
#[repr(C)]
pub struct InputTag {
    pub resource: *mut c_void,
    pub state: u32,
    pub kind: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
/// The fields of framegen's `Inputs` a copy fills (each `ComPtr` is one owning pointer).
#[repr(C)]
pub struct InputSlots {
    pub depth: *mut Option<ID3D12Resource>,
    pub motion: *mut Option<ID3D12Resource>,
    pub ready_fence: *mut Option<ID3D12Fence>,
    pub width: *mut u32,
    pub height: *mut u32,
    pub motion_width: *mut u32,
    pub motion_height: *mut u32,
    pub has_depth: *mut bool,
    pub has_motion: *mut bool,
    pub bytes: *mut u64,
}

/// What one recording's depth copies share: whether the list's bindings may be replaced (compute), and the source
/// already staged whole on it.
#[derive(Default)]
pub struct DepthCopy {
    pub compute: bool,
    staged: Option<(usize, ID3D12Resource)>,
}
impl DepthCopy {
    pub fn new(compute: bool) -> Self {
        DepthCopy {
            compute,
            staged: None,
        }
    }
}

const SHADER: &str = r#"
Texture2D<float> source:register(t0);
RWTexture2D<float> target:register(u0);
cbuffer Box:register(b0){uint2 origin;uint2 size;};
[numthreads(8,8,1)]
void main(uint3 id:SV_DispatchThreadID){
    if(id.x<size.x && id.y<size.y)target[id.xy]=source.Load(int3(origin+id.xy,0));
}
"#;
/// SRV/UAV pairs handed out in turn: a pair is rewritten only after RING more depth copies, long after its list ran.
const RING: u32 = 128;

struct Compute {
    device: usize,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
    next: u32,
}
/// The pipeline (None: not made yet), or the device it failed on.
static COMPUTE: Mutex<(Option<Compute>, usize)> = Mutex::new((None, 0));

struct Staging {
    device: usize,
    resource: ID3D12Resource,
}
/// The staging texture and the ones it replaced: a list recorded with an old one may not have run yet, so the last
/// few are kept (a size change is a resolution change, far apart).
static STAGING: Mutex<(Option<Staging>, Vec<ID3D12Resource>)> = Mutex::new((None, Vec::new()));
const RETIRED: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Path {
    #[cfg(test)]
    None,
    Shader,
    Staged,
    Direct,
}
#[cfg(test)]
thread_local! {
    static LAST_PATH: core::cell::Cell<Path> = const { core::cell::Cell::new(Path::None) };
}
#[cfg(test)]
fn took(path: Path) {
    LAST_PATH.with(|p| p.set(path));
}
#[cfg(not(test))]
fn took(_: Path) {}

fn motion_pixel_bytes(format: DXGI_FORMAT) -> u32 {
    match format {
        DXGI_FORMAT_R16G16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
        _ => 0,
    }
}
/// A depth format a copy turns into R32_FLOAT.
fn copies_as_r32(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R32_TYPELESS
            | DXGI_FORMAT_D32_FLOAT
            | DXGI_FORMAT_R32_FLOAT
            | DXGI_FORMAT_R32G8X24_TYPELESS
            | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
    )
}
/// The SRV format of a depth source the shader can read; typed D* resources take no SRV of another format.
fn depth_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R32G8X24_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        DXGI_FORMAT_R24G8_TYPELESS => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}
fn is_depth_stencil(desc: &D3D12_RESOURCE_DESC) -> bool {
    (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) != 0
        || matches!(
            desc.Format,
            DXGI_FORMAT_D32_FLOAT
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                | DXGI_FORMAT_D24_UNORM_S8_UINT
                | DXGI_FORMAT_D16_UNORM
        )
}
/// The state a shader reads `state`'s resource in: `state` itself when it has NON_PIXEL_SHADER_RESOURCE (no barrier),
/// a read-only state plus it, otherwise NON_PIXEL_SHADER_RESOURCE alone.
fn shader_read_state(state: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_STATES {
    const READS: i32 = D3D12_RESOURCE_STATE_DEPTH_READ.0
        | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
        | D3D12_RESOURCE_STATE_COPY_SOURCE.0;
    let non_pixel = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0;
    if (state.0 & non_pixel) != 0 {
        return state;
    }
    if state.0 & !READS == 0 {
        D3D12_RESOURCE_STATES(state.0 | non_pixel)
    } else {
        D3D12_RESOURCE_STATES(non_pixel)
    }
}
unsafe fn transition_barrier(
    resource: &ID3D12Resource,
    a: D3D12_RESOURCE_STATES,
    b: D3D12_RESOURCE_STATES,
    subresource: u32,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: core::mem::transmute_copy(resource),
                Subresource: subresource,
                StateBefore: a,
                StateAfter: b,
            }),
        },
    }
}
fn device_of<T: Interface>(object: &T) -> Option<ID3D12Device> {
    let child: ID3D12DeviceChild = object.cast().ok()?;
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a live device child writing its device.
    unsafe { child.GetDevice(&mut device) }.ok()?;
    device
}
unsafe fn location(resource: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: core::mem::transmute_copy(resource),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    }
}
unsafe fn texture(
    device: &ID3D12Device,
    width: u64,
    height: u32,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let d = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    device
        .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut created)
        .ok()?;
    created
}

unsafe fn make_compute(device: &ID3D12Device) -> Option<Compute> {
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 1,
        },
    ];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 2,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 2,
        pParameters: params.as_ptr(),
        ..Default::default()
    };
    let (mut blob, mut error, mut code): (Option<ID3DBlob>, Option<ID3DBlob>, Option<ID3DBlob>) =
        (None, None, None);
    D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error)).ok()?;
    let blob = blob?;
    let bytes = core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
    let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).ok()?;
    D3DCompile(
        SHADER.as_ptr().cast(),
        SHADER.len(),
        None,
        None,
        None,
        s!("main"),
        s!("cs_5_0"),
        D3DCOMPILE_ENABLE_STRICTNESS,
        0,
        &mut code,
        Some(&mut error),
    )
    .ok()?;
    let code = code?;
    let state = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: core::mem::transmute_copy(&root),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.GetBufferPointer(),
            BytecodeLength: code.GetBufferSize(),
        },
        ..Default::default()
    };
    let pso: ID3D12PipelineState = device.CreateComputePipelineState(&state).ok()?;
    let heap: ID3D12DescriptorHeap = device
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 2 * RING,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
        .ok()?;
    let _ = pso.SetName(w!("CVR_Framegen_DepthCopy"));
    Some(Compute {
        device: device.as_raw() as usize,
        root,
        pso,
        heap,
        step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
        next: 0,
    })
}
/// The device's pipeline and the next descriptor pair (its index), made at first use; None where it failed.
unsafe fn compute_pipeline(
    device: &ID3D12Device,
) -> Option<(ID3D12RootSignature, ID3D12PipelineState, ID3D12DescriptorHeap, u32, u32)> {
    let raw = device.as_raw() as usize;
    let mut guard = COMPUTE.lock().unwrap_or_else(|p| p.into_inner());
    if guard.1 == raw {
        return None;
    }
    if guard.0.as_ref().is_none_or(|c| c.device != raw) {
        match make_compute(device) {
            Some(c) => guard.0 = Some(c),
            None => {
                guard.1 = raw;
                return None;
            }
        }
    }
    let c = guard.0.as_mut()?;
    let pair = c.next;
    c.next = (c.next + 1) % RING;
    Some((c.root.clone(), c.pso.clone(), c.heap.clone(), c.step, pair))
}
/// The R32_FLOAT staging texture of a `width` x `height` depth, resting in COPY_SOURCE.
unsafe fn staging(device: &ID3D12Device, width: u64, height: u32) -> Option<ID3D12Resource> {
    let raw = device.as_raw() as usize;
    let mut guard = STAGING.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(s) = guard.0.as_ref() {
        let d = s.resource.GetDesc();
        if s.device == raw && d.Width == width && d.Height == height {
            return Some(s.resource.clone());
        }
    }
    let resource = texture(
        device,
        width,
        height,
        DXGI_FORMAT_R32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    )?;
    let _ = resource.SetName(w!("CVR_Framegen_DepthStaging"));
    if let Some(old) = guard.0.take() {
        guard.1.push(old.resource);
        if guard.1.len() > RETIRED {
            guard.1.remove(0);
        }
    }
    guard.0 = Some(Staging {
        device: raw,
        resource: resource.clone(),
    });
    Some(resource)
}

/// True when `format` can be read through an SRV by the 1-pass depth compute copy shader (zero HTILE decompress).
pub fn can_compute_copy_depth(format: DXGI_FORMAT) -> bool {
    depth_view(format).is_some()
}

/// Copies a sub-rectangle of a typeless depth texture `source` into an `R32_FLOAT` `ALLOW_UNORDERED_ACCESS` target
/// via the 1-pass compute shader (zero depth decompress, zero full-frame staging), leaving `source` in `source_state`
/// and `dst` in `dst_state`.
///
/// # Safety
/// `list` is an open direct command list whose compute bindings may be clobbered (e.g. immediately before DLSS);
/// `source` is in `source_state` and `dst` is in `dst_state`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn copy_depth_subrect_compute(
    list: &ID3D12GraphicsCommandList,
    source: &ID3D12Resource,
    source_state: D3D12_RESOURCE_STATES,
    src_x: u32,
    src_y: u32,
    width: u32,
    height: u32,
    dst: &ID3D12Resource,
    dst_state: D3D12_RESOURCE_STATES,
) -> bool {
    let desc = source.GetDesc();
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.DepthOrArraySize != 1
        || (desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0) != 0
        || width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || src_x as u64 + width as u64 > desc.Width
        || src_y as u64 + height as u64 > desc.Height as u64
    {
        return false;
    }
    let Some(view) = depth_view(desc.Format) else {
        return false;
    };
    let Some(device) = device_of(list) else {
        return false;
    };
    let Some((root, pso, heap, step, pair)) = compute_pipeline(&device) else {
        return false;
    };
    let read = shader_read_state(source_state);
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let all = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    let mut pre = Vec::with_capacity(2);
    if dst_state != uav {
        pre.push(transition_barrier(dst, dst_state, uav, all));
    }
    if read != source_state {
        pre.push(transition_barrier(source, source_state, read, 0));
    }
    if !pre.is_empty() {
        list.ResourceBarrier(&pre);
    }
    let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (2 * pair * step) as usize;
    let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (2 * pair * step) as u64;
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: view,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    device.CreateShaderResourceView(source, Some(&srv), cpu);
    cpu.ptr += step as usize;
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_FLOAT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    device.CreateUnorderedAccessView(dst, None, Some(&uav_desc), cpu);
    list.SetDescriptorHeaps(&[Some(heap.clone())]);
    list.SetComputeRootSignature(&root);
    list.SetPipelineState(&pso);
    list.SetComputeRootDescriptorTable(0, gpu);
    let constants = [src_x, src_y, width, height];
    list.SetComputeRoot32BitConstants(1, 4, constants.as_ptr().cast(), 0);
    list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
    let _ = crate::command_resources::keep(list, &[root.as_raw(), pso.as_raw(), heap.as_raw()]);
    took(Path::Shader);
    let mut post = Vec::with_capacity(2);
    if dst_state != uav {
        post.push(transition_barrier(dst, uav, dst_state, all));
    }
    if read != source_state {
        post.push(transition_barrier(source, read, source_state, 0));
    }
    if !post.is_empty() {
        list.ResourceBarrier(&post);
    }
    true
}

/// One tagged input copied on `list` into `out`'s depth (kind 0) or motion (kind 1) texture; depth by the copy path.
///
/// # Safety
/// `list` is an open command list or null, `tag` and `out` valid, `out`'s pointers framegen's `Inputs` fields.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_framegen_copy_input(
    list: *mut c_void,
    tag: *const InputTag,
    out: *const InputSlots,
) -> bool {
    copy_input(list, tag, out, &mut DepthCopy::default())
}

/// As `cvr_gpu_framegen_copy_input`, the depth copies of one recording sharing `depth`.
///
/// # Safety
/// As `cvr_gpu_framegen_copy_input`; with `depth.compute` the list's bindings are the caller's to lose.
pub unsafe fn copy_input(
    list: *mut c_void,
    tag: *const InputTag,
    out: *const InputSlots,
    depth: &mut DepthCopy,
) -> bool {
    let (tag, out) = (&*tag, &*out);
    let (Some(list), Some(source)) = (
        ID3D12GraphicsCommandList::from_raw_borrowed(&list),
        ID3D12Resource::from_raw_borrowed(&tag.resource),
    ) else {
        return false;
    };
    if tag.kind > 1 {
        return false;
    }
    let desc = source.GetDesc();
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.DepthOrArraySize != 1
    {
        return false;
    }
    let width = if tag.width != 0 {
        tag.width
    } else {
        desc.Width as u32
    };
    let height = if tag.height != 0 {
        tag.height
    } else {
        desc.Height
    };
    if width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || tag.x as u64 + width as u64 > desc.Width
        || tag.y as u64 + height as u64 > desc.Height as u64
    {
        return false;
    }
    let Some(device) = device_of(list) else {
        return false;
    };
    let mut format = desc.Format;
    let mut flags = D3D12_RESOURCE_FLAG_NONE;
    let mut shader = None;
    if tag.kind == 0 {
        let view = depth_view(desc.Format)
            .filter(|_| depth.compute && (desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0) == 0);
        if let Some(view) = view {
            shader = compute_pipeline(&device).map(|p| (view, p));
        }
        if shader.is_none() && !copies_as_r32(desc.Format) {
            return false;
        }
        format = DXGI_FORMAT_R32_FLOAT;
        flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    } else if motion_pixel_bytes(format) == 0 {
        return false;
    }
    let target = &mut *(if tag.kind == 0 { out.depth } else { out.motion });
    if let Some(existing) = target.as_ref() {
        match device_of(existing) {
            Some(b) if device.as_raw() == b.as_raw() => {}
            _ => return false,
        }
    }
    let recreate = match target.as_ref() {
        None => true,
        Some(t) => {
            let d = t.GetDesc();
            d.Width != width as u64 || d.Height != height || d.Format != format || d.Flags != flags
        }
    };
    if recreate {
        let Some(created) = texture(
            &device,
            width as u64,
            height,
            format,
            flags,
            D3D12_RESOURCE_STATE_COPY_DEST,
        ) else {
            return false;
        };
        let name: PCWSTR = if tag.kind == 0 {
            w!("CVR_Framegen_Depth")
        } else {
            w!("CVR_Framegen_Motion")
        };
        let _ = created.SetName(name);
        *target = Some(created);
        let fence = &mut *out.ready_fence;
        if fence.is_none() {
            match device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) {
                Ok(f) => *fence = Some(f),
                Err(_) => return false,
            }
        }
    }
    let Some(copy) = target.as_ref() else {
        return false;
    };
    let state = D3D12_RESOURCE_STATES(tag.state as i32);
    let resting = if recreate {
        D3D12_RESOURCE_STATE_COPY_DEST
    } else {
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    };
    let all = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    let whole = tag.x == 0 && tag.y == 0 && width as u64 == desc.Width && height == desc.Height;
    let bounds = D3D12_BOX {
        left: tag.x,
        top: tag.y,
        front: 0,
        right: tag.x + width,
        bottom: tag.y + height,
        back: 1,
    };
    if let Some((view, (root, pso, heap, step, pair))) = shader {
        let read = shader_read_state(state);
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let mut pre = vec![transition_barrier(copy, resting, uav, all)];
        if read != state {
            pre.push(transition_barrier(source, state, read, 0));
        }
        list.ResourceBarrier(&pre);
        let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
        cpu.ptr += (2 * pair * step) as usize;
        let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
        gpu.ptr += (2 * pair * step) as u64;
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: view,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        device.CreateShaderResourceView(source, Some(&srv), cpu);
        cpu.ptr += step as usize;
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        device.CreateUnorderedAccessView(copy, None, Some(&uav_desc), cpu);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetComputeRootDescriptorTable(0, gpu);
        let constants = [tag.x, tag.y, width, height];
        list.SetComputeRoot32BitConstants(1, 4, constants.as_ptr().cast(), 0);
        list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
        let _ = crate::command_resources::keep(list, &[root.as_raw(), pso.as_raw(), heap.as_raw()]);
        took(Path::Shader);
        let mut post = vec![transition_barrier(
            copy,
            uav,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            all,
        )];
        if read != state {
            post.push(transition_barrier(source, read, state, 0));
        }
        list.ResourceBarrier(&post);
    } else if tag.kind == 0 && !whole && is_depth_stencil(&desc) {
        let src = source.as_raw() as usize;
        let staged = match depth.staged.as_ref() {
            Some((s, staged)) if *s == src => staged.clone(),
            _ => {
                let Some(staged) = staging(&device, desc.Width, desc.Height) else {
                    return false;
                };
                let copy_source = D3D12_RESOURCE_STATE_COPY_SOURCE;
                let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
                let mut pre = vec![transition_barrier(&staged, copy_source, copy_dest, all)];
                if state != copy_source {
                    pre.push(transition_barrier(source, state, copy_source, 0));
                }
                list.ResourceBarrier(&pre);
                list.CopyTextureRegion(&location(&staged), 0, 0, 0, &location(source), None);
                let mut post = vec![transition_barrier(&staged, copy_dest, copy_source, all)];
                if state != copy_source {
                    post.push(transition_barrier(source, copy_source, state, 0));
                }
                list.ResourceBarrier(&post);
                depth.staged = Some((src, staged.clone()));
                staged
            }
        };
        if !recreate {
            list.ResourceBarrier(&[transition_barrier(copy, resting, D3D12_RESOURCE_STATE_COPY_DEST, all)]);
        }
        list.CopyTextureRegion(&location(copy), 0, 0, 0, &location(&staged), Some(&bounds));
        let _ = crate::command_resources::keep(list, &[staged.as_raw()]);
        took(Path::Staged);
        list.ResourceBarrier(&[transition_barrier(
            copy,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            all,
        )]);
    } else {
        let mut pre = Vec::with_capacity(2);
        if !recreate {
            pre.push(transition_barrier(copy, resting, D3D12_RESOURCE_STATE_COPY_DEST, all));
        }
        if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
            pre.push(transition_barrier(source, state, D3D12_RESOURCE_STATE_COPY_SOURCE, 0));
        }
        if !pre.is_empty() {
            list.ResourceBarrier(&pre);
        }
        // a depth copy of the whole subresource takes no box
        let no_box = tag.kind == 0 && whole;
        list.CopyTextureRegion(
            &location(copy),
            0,
            0,
            0,
            &location(source),
            if no_box { None } else { Some(&bounds) },
        );
        took(Path::Direct);
        let mut post = Vec::with_capacity(2);
        if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
            post.push(transition_barrier(source, D3D12_RESOURCE_STATE_COPY_SOURCE, state, 0));
        }
        post.push(transition_barrier(
            copy,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            all,
        ));
        list.ResourceBarrier(&post);
    }
    if tag.kind == 0 {
        *out.width = width;
        *out.height = height;
        *out.has_depth = true;
    } else {
        *out.motion_width = width;
        *out.motion_height = height;
        *out.has_motion = true;
    }
    let motion_bytes = (*out.motion)
        .as_ref()
        .map_or(0, |m| motion_pixel_bytes(m.GetDesc().Format));
    *out.bytes = *out.width as u64 * *out.height as u64 * 4
        + *out.motion_width as u64 * *out.motion_height as u64 * motion_bytes as u64;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{Bench, Texture};

    const W: u32 = 64;
    const H: u32 = 16;
    /// DEPTH_READ | NON_PIXEL | PIXEL, the engine's resting depth.
    const ENGINE_STATE: u32 = 0xE0;

    fn depth_at(x: u32, y: u32) -> f32 {
        (y * W + x) as f32 / (W * H) as f32
    }

    /// Both eyes' halves of a W x H depth (x 0 and W/2) through one recording, read back as R32_FLOAT.
    unsafe fn halves(format: DXGI_FORMAT, compute: bool, path: Path) -> [Vec<f32>; 2] {
        let mut bench = Bench::warp();
        let device = bench.device.clone();
        let source = texture(
            &device,
            W as u64,
            H,
            format,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            D3D12_RESOURCE_STATE_COMMON,
        )
        .expect("depth source");
        let seeded = Texture {
            resource: source.clone(),
            format,
            width: W,
            height: H,
            texel: 4,
            uav: false,
            target: false,
        };
        let bytes: Vec<u8> = (0..H)
            .flat_map(|y| (0..W).flat_map(move |x| depth_at(x, y).to_le_bytes()))
            .collect();
        bench.upload(&seeded, &bytes);
        let mut records: [(Option<ID3D12Resource>, Option<ID3D12Fence>, [u32; 4], [bool; 2], u64); 2] =
            Default::default();
        let mut ok = [false; 2];
        bench.run(|list| {
            let engine = D3D12_RESOURCE_STATES(ENGINE_STATE as i32);
            list.ResourceBarrier(&[transition_barrier(
                &source,
                D3D12_RESOURCE_STATE_COMMON,
                engine,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            )]);
            let mut depth = DepthCopy::new(compute);
            for eye in 0..2 {
                let tag = InputTag {
                    resource: source.as_raw(),
                    state: ENGINE_STATE,
                    kind: 0,
                    x: eye as u32 * W / 2,
                    y: 0,
                    width: W / 2,
                    height: H,
                };
                let mut motion: Option<ID3D12Resource> = None;
                let r = &mut records[eye];
                let slots = InputSlots {
                    depth: &mut r.0,
                    motion: &mut motion,
                    ready_fence: &mut r.1,
                    width: &mut r.2[0],
                    height: &mut r.2[1],
                    motion_width: &mut r.2[2],
                    motion_height: &mut r.2[3],
                    has_depth: &mut r.3[0],
                    has_motion: &mut r.3[1],
                    bytes: &mut r.4,
                };
                LAST_PATH.with(|p| p.set(Path::None));
                ok[eye] = copy_input(list.as_raw(), &tag, &slots, &mut depth);
                assert_eq!(LAST_PATH.with(|p| p.get()), path, "{format:?} compute={compute} eye {eye}");
            }
            let mut back = vec![transition_barrier(
                &source,
                engine,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            )];
            for r in records.iter().filter_map(|r| r.0.as_ref()) {
                back.push(transition_barrier(
                    r,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                ));
            }
            list.ResourceBarrier(&back);
        });
        assert_eq!(ok, [true, true], "{format:?} compute={compute}");
        core::array::from_fn(|eye| {
            let r = &records[eye];
            assert_eq!((r.2[0], r.2[1], r.3[0]), (W / 2, H, true));
            let copy = r.0.clone().expect("the eye's depth");
            assert_eq!(copy.GetDesc().Format, DXGI_FORMAT_R32_FLOAT);
            let t = Texture {
                resource: copy,
                format: DXGI_FORMAT_R32_FLOAT,
                width: W / 2,
                height: H,
                texel: 4,
                uav: false,
                target: false,
            };
            bench
                .read(&t)
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        })
    }
    fn check(format: DXGI_FORMAT, compute: bool, path: Path) {
        // SAFETY: WARP objects of the bench, every submission waited for.
        let eyes = unsafe { halves(format, compute, path) };
        for (eye, texels) in eyes.iter().enumerate() {
            for y in 0..H {
                for x in 0..W / 2 {
                    let got = texels[(y * (W / 2) + x) as usize];
                    let want = depth_at(x + eye as u32 * W / 2, y);
                    assert_eq!(
                        got.to_bits(),
                        want.to_bits(),
                        "{format:?} compute={compute} eye {eye} at ({x},{y})"
                    );
                }
            }
        }
    }

    #[test]
    fn a_typeless_depth_half_is_exact_through_the_shader_on_warp() {
        check(DXGI_FORMAT_R32_TYPELESS, true, Path::Shader);
    }
    #[test]
    fn a_typeless_depth_half_is_exact_through_the_staging_copy_on_warp() {
        check(DXGI_FORMAT_R32_TYPELESS, false, Path::Staged);
    }
    #[test]
    fn a_planar_depth_half_is_exact_on_both_paths_on_warp() {
        check(DXGI_FORMAT_R32G8X24_TYPELESS, true, Path::Shader);
        check(DXGI_FORMAT_R32G8X24_TYPELESS, false, Path::Staged);
    }
    #[test]
    fn a_typed_depth_half_is_exact_through_the_staging_copy_on_warp() {
        // D32_FLOAT takes no R32_FLOAT SRV: compute asked for, the copy path taken
        check(DXGI_FORMAT_D32_FLOAT, true, Path::Staged);
        check(DXGI_FORMAT_D32_FLOAT, false, Path::Staged);
    }
    #[test]
    fn shader_reads_skip_the_engine_depth_barrier() {
        let engine = D3D12_RESOURCE_STATES(ENGINE_STATE as i32);
        assert_eq!(shader_read_state(engine), engine);
        assert_eq!(
            shader_read_state(D3D12_RESOURCE_STATE_DEPTH_READ).0,
            D3D12_RESOURCE_STATE_DEPTH_READ.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
        );
        assert_eq!(
            shader_read_state(D3D12_RESOURCE_STATE_DEPTH_WRITE),
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        );
    }
}
