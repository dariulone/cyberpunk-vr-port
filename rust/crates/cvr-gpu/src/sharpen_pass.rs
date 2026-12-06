//! CAS sharpening (formerly src/Render/SharpenPass.cpp): the colour copied into a private scratch (which also takes a
//! source denied to shaders), filtered through AMD's contrast-adaptive sharpening onto the destination -- in place for
//! an exclusively owned capture, restoring COPY_SOURCE -- and an sRGB target re-encoded by hand. Everything the draw
//! uses is kept alive until the GPU has run it (command_resources). The shaders stay HLSL, compiled at first use as the
//! C++ did.
//!
//! The amount (0..1, `xr_sharpmix`) is CAS as AMD defines it, never pushed past it: up to 0.5 it fades the filter in at
//! CAS's lowest sharpness, above 0.5 it raises CAS's sharpness to its maximum at 1 (the emphasis, `xr_sharpness`, is a
//! floor for that sharpness). The filtered colour is never extrapolated (the filter limits itself per pixel by the local
//! contrast; mixing past it brings back the halos it avoids). On a side-by-side image of both eyes the 3x3 taps stay
//! inside the pixel's own eye.
use core::ffi::c_void;
use std::sync::Mutex;

use cvr_host::log;
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;

const VERTEX_SHADER: &str = r#"
struct VSOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

VSOut VSMain(uint vid : SV_VertexID) {
    static const float2 positions[3] = {
        float2(-1.0,  1.0),
        float2( 3.0,  1.0),
        float2(-1.0, -3.0)
    };
    static const float2 uvs[3] = {
        float2(0.0, 0.0),
        float2(2.0, 0.0),
        float2(0.0, 2.0)
    };
    VSOut o;
    o.position = float4(positions[vid], 0.0, 1.0);
    o.uv = uvs[vid];
    return o;
}
"#;

const PIXEL_SHADER: &str = r#"
cbuffer FilterCB : register(b0) {
    float4 filterParam; // x=CAS sharpness, y=share of the filtered colour, z=typed sRGB RTV, w=second eye's first column (0: none)
}
Texture2D<float4> g_source : register(t0);
SamplerState g_sampler : register(s0);

struct VSOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

float4 PSMain(VSOut input) : SV_Target {
    uint w, h;
    g_source.GetDimensions(w, h);
    const int2 centre = int2(input.position.xy);
    // The taps stay inside the pixel's own eye: x in [lo, hi].
    const int split = int(filterParam.w);
    int lo = 0, hi = int(w) - 1;
    if (split > 0) {
        if (centre.x >= split) lo = split; else hi = split - 1;
    }
    #define TAP(dx, dy) g_source.Load(int3(clamp(centre.x + (dx), lo, hi), clamp(centre.y + (dy), 0, int(h) - 1), 0)).rgb
    float3 a = TAP(-1, -1);
    float3 b = TAP( 0, -1);
    float3 c = TAP( 1, -1);
    float3 d = TAP(-1,  0);
    float3 e = TAP( 0,  0);
    float3 f = TAP( 1,  0);
    float3 g = TAP(-1,  1);
    float3 hh= TAP( 0,  1);
    float3 i = TAP( 1,  1);
    #undef TAP

    float3 mn = min(min(min(d, e), min(f, b)), hh);
    mn += min(mn, min(min(a, c), min(g, i)));
    float3 mx = max(max(max(d, e), max(f, b)), hh);
    mx += max(mx, max(max(a, c), max(g, i)));

    float3 rcpMx = rcp(max(mx, 1e-5));
    float3 amp = saturate(min(mn, 2.0 - mx) * rcpMx);
    amp = sqrt(amp);

    float peak = -1.0 / (8.0 - 3.0 * saturate(filterParam.x));
    float3 wt = amp * peak;
    float3 rcpW = rcp(1.0 + 4.0 * wt);
    float3 sharp = saturate((b * wt + d * wt + f * wt + hh * wt + e) * rcpW);

    float3 outc = saturate(lerp(e, sharp, filterParam.y));
    if (filterParam.z > 0.5) {
        outc = float3(outc.r <= 0.04045 ? outc.r / 12.92 : pow((outc.r + 0.055) / 1.055, 2.4),
                      outc.g <= 0.04045 ? outc.g / 12.92 : pow((outc.g + 0.055) / 1.055, 2.4),
                      outc.b <= 0.04045 ? outc.b / 12.92 : pow((outc.b + 0.055) / 1.055, 2.4));
    }
    return float4(outc, 1.0);
}
"#;

/// The 8-bit (or 10-bit) colour view a texture is filtered through.
fn color_view_format(f: DXGI_FORMAT) -> DXGI_FORMAT {
    match f {
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => DXGI_FORMAT_R10G10B10A2_UNORM,
        _ => DXGI_FORMAT_UNKNOWN,
    }
}
fn is_srgb(f: DXGI_FORMAT) -> bool {
    f == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB || f == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
}
fn compatible(d: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT, width: u32, height: u32) -> bool {
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && color_view_format(d.Format) == format
        && d.Width == width as u64
        && d.Height == height
        && d.DepthOrArraySize == 1
        && d.MipLevels == 1
        && d.SampleDesc.Count == 1
}

fn blob_text(b: &Option<ID3DBlob>) -> String {
    match b {
        // SAFETY: the blob's own buffer.
        Some(b) => unsafe { String::from_utf8_lossy(core::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned() },
        None => String::new(),
    }
}
fn compile(source: &str, entry: &core::ffi::CStr, target: &core::ffi::CStr) -> Option<ID3DBlob> {
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: the source's bytes and length, NUL-terminated entry and target, out-blobs.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr() as *const u8),
            PCSTR(target.as_ptr() as *const u8),
            D3DCOMPILE_ENABLE_STRICTNESS,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = hr {
        log!(
            "SharpenPass: shader compile failed {}/{} hr=0x{:08X} {}\n",
            entry.to_string_lossy(),
            target.to_string_lossy(),
            e.code().0 as u32,
            blob_text(&errors)
        );
        return None;
    }
    code
}

/// A transition of every subresource, borrowing the resource (the barrier holds no reference of its own).
fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: the same pointer without an AddRef; ManuallyDrop never releases it.
                pResource: unsafe { core::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

struct State {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    srv_heap: ID3D12DescriptorHeap,
    rtv_heap: ID3D12DescriptorHeap,
    scratch: ID3D12Resource,
    color_format: DXGI_FORMAT,
    width: u32,
    height: u32,
}
// SAFETY: free-threaded D3D12 objects, used under the pass's mutex.
unsafe impl Send for State {}

/// SharpenPass.
#[derive(Default)]
pub struct Pass {
    state: Mutex<Option<State>>,
}

fn build(device: &ID3D12Device, color_format: DXGI_FORMAT, scratch_format: DXGI_FORMAT, width: u32, height: u32) -> Option<State> {
    // SAFETY (whole body): the live device; descriptions on the stack outliving the calls that read them.
    unsafe {
        let Ok(srv_heap) = device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        }) else {
            log!("SharpenPass: failed to create SRV heap\n");
            return None;
        };
        let _ = srv_heap.SetName(windows::core::w!("SharpenPass_SRV_heap"));
        let Ok(rtv_heap) = device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        }) else {
            log!("SharpenPass: failed to create RTV heap\n");
            return None;
        };
        let _ = rtv_heap.SetName(windows::core::w!("SharpenPass_RTV_heap"));
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width as u64,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: scratch_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut scratch: Option<ID3D12Resource> = None;
        if device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut scratch)
            .is_err()
        {
            log!("SharpenPass: failed to create SRV scratch\n");
            return None;
        }
        let scratch = scratch?;
        let _ = scratch.SetName(windows::core::w!("CAS_Sharpening_SRV_scratch"));
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: scratch_format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        device.CreateShaderResourceView(&scratch, Some(&srv), srv_heap.GetCPUDescriptorHandleForHeapStart());
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            ..Default::default()
        };
        let parameters = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ShaderRegister: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            MaxLOD: D3D12_FLOAT32_MAX,
            ..Default::default()
        };
        let root_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 2,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let (mut blob, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        if D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut errors)).is_err() {
            log!("SharpenPass: root sig serialize failed {}\n", blob_text(&errors));
            return None;
        }
        let blob = blob?;
        let bytes = core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
        let Ok(root) = device.CreateRootSignature::<ID3D12RootSignature>(0, bytes) else {
            log!("SharpenPass: failed to create root sig\n");
            return None;
        };
        let _ = root.SetName(windows::core::w!("SharpenPass_RootSig"));
        // the shaders made from Rust (rust/shaders/passes/src/fullscreen.rs); the HLSL above with CVR_SHADER_HLSL
        let vs = crate::dxil::pick(crate::dxil::FULLSCREEN_UV_VS, || compile(VERTEX_SHADER, c"VSMain", c"vs_5_0"))?;
        let ps = crate::dxil::pick(crate::dxil::SHARPEN_PS, || compile(PIXEL_SHADER, c"PSMain", c"ps_5_0"))?;
        let mut pso = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: core::mem::transmute_copy(&root),
            VS: vs.bytecode(),
            PS: ps.bytecode(),
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            SampleMask: u32::MAX,
            ..Default::default()
        };
        pso.RTVFormats[0] = color_format;
        pso.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        pso.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        pso.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        let made: windows::core::Result<ID3D12PipelineState> = device.CreateGraphicsPipelineState(&pso);
        let Ok(pso) = made else {
            log!("SharpenPass: PSO create failed\n");
            return None;
        };
        let _ = pso.SetName(windows::core::w!("SharpenPass_PSO"));
        log!("SharpenPass: initialized {}x{} colorFmt={}\n", width, height, color_format.0);
        Some(State {
            device: device.clone(),
            root,
            pso,
            srv_heap,
            rtv_heap,
            scratch,
            color_format,
            width,
            height,
        })
    }
}

/// Where the scratch's picture comes from: a whole texture of the pass's size, or the pass-sized region of a larger one
/// at a column (one eye's half of a side-by-side backbuffer).
enum Source<'a> {
    Whole(&'a ID3D12Resource),
    Region(&'a ID3D12Resource, u32),
}

impl State {
    /// The source copied into the scratch and filtered onto `dst` (in `dst_state` before and after; RENDER_TARGET while
    /// drawn). `keep_source`: the source joins the list's kept objects.
    #[allow(clippy::too_many_arguments)]
    unsafe fn sharpen(
        &self,
        list: &ID3D12GraphicsCommandList,
        source: Source,
        dst: &ID3D12Resource,
        dst_state: D3D12_RESOURCE_STATES,
        sharpness: f32,
        amount: f32,
        split: u32,
        keep_source: bool,
    ) -> bool {
        // SAFETY (whole body): the caller's recording list and live resources.
        unsafe {
            let st = self;
            let dd = dst.GetDesc();
            let view = color_view_format(st.color_format);
            if !sharpness.is_finite()
                || !amount.is_finite()
                || !compatible(&dd, view, st.width, st.height)
                || (is_srgb(dd.Format) && dd.Format != st.color_format)
                || !dd.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
            {
                return false;
            }
            let src = match source {
                Source::Whole(r) | Source::Region(r, _) => r,
            };
            let mut keep = vec![
                dst.as_raw(),
                st.scratch.as_raw(),
                st.srv_heap.as_raw(),
                st.rtv_heap.as_raw(),
                st.root.as_raw(),
                st.pso.as_raw(),
            ];
            if keep_source {
                keep.insert(0, src.as_raw());
            }
            if !crate::command_resources::keep(list, &keep) {
                return false;
            }
            let (cas_sharpness, share) = strength(sharpness, amount);
            let constants = [
                cas_sharpness,
                share,
                if is_srgb(st.color_format) { 1.0 } else { 0.0 },
                if split > 0 && split < st.width { split as f32 } else { 0.0 },
            ];
            match source {
                Source::Whole(src) => list.CopyResource(&st.scratch, src),
                Source::Region(src, x) => {
                    let location = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                        // SAFETY: a borrowed reference for the copy's recording, not released by it.
                        pResource: core::mem::transmute_copy(r),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let region = D3D12_BOX { left: x, top: 0, front: 0, right: x + st.width, bottom: st.height, back: 1 };
                    list.CopyTextureRegion(&location(&st.scratch), 0, 0, 0, &location(src), Some(&region));
                }
            }
            let to_read = transition(&st.scratch, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            let retarget = dst_state != D3D12_RESOURCE_STATE_RENDER_TARGET;
            if retarget {
                let to_rt = transition(dst, dst_state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                list.ResourceBarrier(&[to_read, to_rt]);
            } else {
                list.ResourceBarrier(&[to_read]);
            }
            let rtv_cpu = st.rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let rtv = D3D12_RENDER_TARGET_VIEW_DESC {
                Format: st.color_format,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            st.device.CreateRenderTargetView(dst, Some(&rtv), rtv_cpu);
            let vp = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: st.width as f32,
                Height: st.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            list.RSSetViewports(&[vp]);
            list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: st.width as i32,
                bottom: st.height as i32,
            }]);
            list.OMSetRenderTargets(1, Some(&rtv_cpu), false, None);
            list.SetGraphicsRootSignature(&st.root);
            list.SetPipelineState(&st.pso);
            list.SetDescriptorHeaps(&[Some(st.srv_heap.clone())]);
            list.SetGraphicsRoot32BitConstants(0, 4, constants.as_ptr() as *const c_void, 0);
            list.SetGraphicsRootDescriptorTable(1, st.srv_heap.GetGPUDescriptorHandleForHeapStart());
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);
            let to_copy = transition(&st.scratch, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
            if retarget {
                let dst_back = transition(dst, D3D12_RESOURCE_STATE_RENDER_TARGET, dst_state);
                list.ResourceBarrier(&[dst_back, to_copy]);
            } else {
                list.ResourceBarrier(&[to_copy]);
            }
            true
        }
    }
}

impl Pass {
    /// EnsureInitialized: the pass for `device`, the output colour format (an sRGB one kept, the others taken as their
    /// colour view) and the size; multi-call safe.
    pub fn ensure(&self, device: &ID3D12Device, color_format: DXGI_FORMAT, width: u32, height: u32) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let scratch_format = color_view_format(color_format);
        let color_format = if is_srgb(color_format) { color_format } else { scratch_format };
        if width == 0 || height == 0 || color_format == DXGI_FORMAT_UNKNOWN {
            return false;
        }
        if let Some(st) = s.as_ref() {
            if st.device.as_raw() == device.as_raw() && st.color_format == color_format && st.width == width && st.height == height {
                return true;
            }
        }
        *s = None;
        *s = build(device, color_format, scratch_format, width, height);
        s.is_some()
    }

    /// RecordSharpen: the source (in COPY_SOURCE) sharpened onto the destination (in RENDER_TARGET, or the source itself,
    /// returned to COPY_SOURCE) -- `sharpness` the emphasis, `amount` the strength (module doc), `split` the first column
    /// of the second eye of a side-by-side image (0: one image); false records no commands.
    pub fn record(&self, list: &ID3D12GraphicsCommandList, src: &ID3D12Resource, dst: &ID3D12Resource, sharpness: f32, amount: f32, split: u32) -> bool {
        let s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(st) = s.as_ref() else { return false };
        // SAFETY: live resources.
        let sd = unsafe { src.GetDesc() };
        if !compatible(&sd, color_view_format(st.color_format), st.width, st.height) {
            return false;
        }
        let in_place = src.as_raw() == dst.as_raw();
        let dst_state = if in_place { D3D12_RESOURCE_STATE_COPY_SOURCE } else { D3D12_RESOURCE_STATE_RENDER_TARGET };
        // SAFETY: the live objects and the recording list.
        unsafe { st.sharpen(list, Source::Whole(src), dst, dst_state, sharpness, amount, split, true) }
    }

    /// RecordSharpenFrom: the capture's copy and its sharpening in one -- the destination-sized region of `src` (in
    /// COPY_SOURCE) whose left edge is column `src_x` copied straight into the private scratch and filtered onto `dst`,
    /// which is in `dst_state` before and after. The picture is the one `record` makes after the region was first copied
    /// into `dst` (the same bits reach the scratch), minus that copy. `src` is not kept alive here (a swapchain buffer
    /// must not outlive its swapchain's resize): it must live until the list has run, as the presented backbuffer does.
    /// `src` and `dst` are different resources; false records no commands (the caller then copies as before).
    #[allow(clippy::too_many_arguments)]
    pub fn record_from(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &ID3D12Resource,
        src_x: u32,
        dst: &ID3D12Resource,
        dst_state: D3D12_RESOURCE_STATES,
        sharpness: f32,
        amount: f32,
        split: u32,
    ) -> bool {
        if src.as_raw() == dst.as_raw() {
            return false;
        }
        let s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(st) = s.as_ref() else { return false };
        // SAFETY: live resources.
        let sd = unsafe { src.GetDesc() };
        let fits = sd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && color_view_format(sd.Format) == color_view_format(st.color_format)
            && u64::from(src_x) + u64::from(st.width) <= sd.Width
            && st.height <= sd.Height
            && sd.DepthOrArraySize == 1
            && sd.MipLevels == 1
            && sd.SampleDesc.Count == 1;
        if !fits {
            return false;
        }
        let source = if src_x == 0 && sd.Width == u64::from(st.width) && sd.Height == st.height {
            Source::Whole(src)
        } else {
            Source::Region(src, src_x)
        };
        // SAFETY: the live objects and the recording list.
        unsafe { st.sharpen(list, source, dst, dst_state, sharpness, amount, split, false) }
    }

    pub fn shutdown(&self) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

/// CAS's sharpness and the share of its filtered colour for an emphasis and an amount (module doc).
pub fn strength(emphasis: f32, amount: f32) -> (f32, f32) {
    let a = cpp_clamp(amount, 0.0, 1.0);
    let share = (2.0 * a).min(1.0);
    let sharpness = cpp_clamp(cpp_clamp(emphasis, 0.0, 1.0).max(2.0 * a - 1.0), 0.0, 1.0);
    (sharpness, share)
}

/// std::clamp(v, lo, hi) (a NaN passes through; callers have checked finiteness).
fn cpp_clamp(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if hi < v {
        hi
    } else {
        v
    }
}

// ---- the C ABI (include/Render/SharpenPass.hpp)

#[no_mangle]
pub extern "C" fn cvr_gpu_sharpen_pass_new() -> *mut Pass {
    Box::into_raw(Box::default())
}
/// # Safety
/// `pass` came from cvr_gpu_sharpen_pass_new (freed once) or is null.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_sharpen_pass_free(pass: *mut Pass) {
    if !pass.is_null() {
        // SAFETY: the caller's pass, freed once.
        drop(unsafe { Box::from_raw(pass) });
    }
}
/// # Safety
/// `pass` is live; `device` an ID3D12Device or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_sharpen_pass_ensure(pass: *const Pass, device: *mut c_void, format: i32, width: u32, height: u32) -> bool {
    // SAFETY: the caller's pass and device.
    unsafe {
        match (pass.as_ref(), ID3D12Device::from_raw_borrowed(&device)) {
            (Some(p), Some(d)) => p.ensure(d, DXGI_FORMAT(format), width, height),
            _ => false,
        }
    }
}
/// # Safety
/// `pass` is live; the others are a recording ID3D12GraphicsCommandList and two ID3D12Resource, or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_sharpen_pass_record(
    pass: *const Pass,
    list: *mut c_void,
    src: *mut c_void,
    dst: *mut c_void,
    sharpness: f32,
    amount: f32,
    split: u32,
) -> bool {
    // SAFETY: the caller's objects.
    unsafe {
        match (
            pass.as_ref(),
            ID3D12GraphicsCommandList::from_raw_borrowed(&list),
            ID3D12Resource::from_raw_borrowed(&src),
            ID3D12Resource::from_raw_borrowed(&dst),
        ) {
            (Some(p), Some(l), Some(s), Some(d)) => p.record(l, s, d, sharpness, amount, split),
            _ => false,
        }
    }
}
/// # Safety
/// `pass` is live or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_sharpen_pass_shutdown(pass: *const Pass) {
    // SAFETY: the caller's pass.
    if let Some(p) = unsafe { pass.as_ref() } {
        p.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::strength;

    #[test]
    fn the_amount_is_cas_never_past_it() {
        assert_eq!(strength(0.0, 0.0), (0.0, 0.0));
        assert_eq!(strength(0.0, 0.25), (0.0, 0.5));
        assert_eq!(strength(0.0, 0.5), (0.0, 1.0));
        assert_eq!(strength(0.0, 1.0), (1.0, 1.0));
        assert_eq!(strength(0.6, 0.5), (0.6, 1.0));
        let (s, m) = strength(0.0, 0.75);
        assert!((s - 0.5).abs() < 1e-6 && m == 1.0);
    }

    /// The capture's fused copy + CAS (record_from) against the old order (a plain copy into the image, then the image
    /// filtered in place): byte for byte, for a whole image and for one eye's half of a side-by-side source.
    #[test]
    fn record_from_matches_copy_then_in_place() {
        use super::Pass;
        use core::ffi::c_void;
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        const W: u32 = 64;
        const H: u32 = 32;
        const PITCH: u32 = W * 4;
        // SAFETY (whole test): local WARP D3D12 resources created, executed, fenced, and unmapped here.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else { return };
            let Ok(adapter) = factory.EnumWarpAdapter::<IDXGIAdapter>() else { return };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                return;
            }
            let Some(device) = device else { return };
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let make_tex = |w: u32, h: u32, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: w as u64,
                    Height: h,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: flags,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut r: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut r).unwrap();
                r.unwrap()
            };
            let make_buf = |kind: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES| {
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
                let mut r: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut r).unwrap();
                r.unwrap()
            };
            let tex_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: core::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let buf_loc = |r: &ID3D12Resource, fmt: DXGI_FORMAT, w: u32, h: u32, pitch: u32, offset: u64| D3D12_TEXTURE_COPY_LOCATION {
                pResource: core::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };

            let barrier = |r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES| {
                list.ResourceBarrier(&[super::transition(r, before, after)]);
            };
            let pattern = |w: u32, salt: u32| -> Vec<u8> {
                (0..w * H * 4).map(|i| ((i.wrapping_mul(2654435761).wrapping_add(salt)) >> 13) as u8 ^ (i as u8)).collect()
            };
            for (format, wide) in [
                (DXGI_FORMAT_R8G8B8A8_UNORM, false),
                (DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, false),
                (DXGI_FORMAT_R8G8B8A8_UNORM, true),
            ] {
                let src_w = if wide { 2 * W } else { W };
                let x = if wide { W } else { 0 };
                let rt = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
                // The backbuffer, the old image (copied, then filtered in place) and the fused one.
                let src = make_tex(src_w, H, format, rt, D3D12_RESOURCE_STATE_COPY_DEST);
                let old = make_tex(W, H, format, rt, D3D12_RESOURCE_STATE_COPY_DEST);
                let fused = make_tex(W, H, format, rt, D3D12_RESOURCE_STATE_COPY_DEST);
                let bytes = pattern(src_w, x);
                let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut mapped: *mut c_void = core::ptr::null_mut();
                upload.Map(0, None, Some(&mut mapped)).unwrap();
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
                upload.Unmap(0, None);
                list.CopyTextureRegion(&tex_loc(&src), 0, 0, 0, &buf_loc(&upload, format, src_w, H, src_w * 4, 0), None);
                barrier(&src, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);

                let pass = Pass::default();
                assert!(pass.ensure(&device, format, W, H));
                // The old order: the capture's copy, then the submission's in-place CAS (COPY_SOURCE in and out).
                let region = D3D12_BOX { left: x, top: 0, front: 0, right: x + W, bottom: H, back: 1 };
                list.CopyTextureRegion(&tex_loc(&old), 0, 0, 0, &tex_loc(&src), Some(&region));
                barrier(&old, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
                assert!(pass.record(&list, &old, &old, 0.3, 0.5, 0));
                // The fused order: straight from the backbuffer, the image in COPY_DEST in and out.
                assert!(!pass.record_from(&list, &fused, 0, &fused, D3D12_RESOURCE_STATE_COPY_DEST, 0.3, 0.5, 0), "never in place");
                assert!(pass.record_from(&list, &src, x, &fused, D3D12_RESOURCE_STATE_COPY_DEST, 0.3, 0.5, 0));
                barrier(&fused, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);

                let size = (PITCH * H) as u64;
                let rb = make_buf(D3D12_HEAP_TYPE_READBACK, 2 * size, D3D12_RESOURCE_STATE_COPY_DEST);
                list.CopyTextureRegion(&buf_loc(&rb, format, W, H, PITCH, 0), 0, 0, 0, &tex_loc(&old), None);
                list.CopyTextureRegion(&buf_loc(&rb, format, W, H, PITCH, size), 0, 0, 0, &tex_loc(&fused), None);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                let value = fence.GetCompletedValue() + 1;
                queue.Signal(&fence, value).unwrap();
                while fence.GetCompletedValue() < value {
                    std::thread::yield_now();
                }
                rb.Map(0, None, Some(&mut mapped)).unwrap();
                let out = core::slice::from_raw_parts(mapped.cast::<u8>(), 2 * size as usize);
                let (a, b) = out.split_at(size as usize);
                assert!(a == b, "fused CAS differs from copy + in-place CAS ({format:?}, wide {wide})");
                // The filter did something: the image is not the source's region.
                let mut plain = Vec::with_capacity(size as usize);
                for y in 0..H as usize {
                    let row = y * src_w as usize * 4 + x as usize * 4;
                    plain.extend_from_slice(&bytes[row..row + PITCH as usize]);
                }
                assert!(a != plain.as_slice(), "CAS left the image unchanged");
                rb.Unmap(0, None);
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
            }
        }
    }
}
