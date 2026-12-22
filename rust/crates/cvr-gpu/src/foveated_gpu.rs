//! Foveated DLSS's own GPU passes (formerly src/Render/FoveatedGpu.cpp): Prepare crops the full-resolution centre (or
//! scales the whole frame for the periphery) out of the engine's colour, depth and motion into private inputs -- depth
//! and motion chosen together at discontinuities when downsampling, motion rescaled to the region's pixels -- and
//! Composite writes the eye image: the centre's DLSS output copied pixel for pixel (its crop is aligned to the output's
//! pixels, crate foveated::center_region of cvr-render), the periphery's upscaled with a Catmull-Rom filter clamped to
//! its four nearest texels (sharp without ringing), the two blended over a soft edge. Without a periphery pass
//! (initialize_with, composite_dispatch_direct) the periphery is the engine's colour itself, read within its own half
//! of a side-by-side frame at the frame's jitter. The private textures may take the engine's own formats
//! (matched_formats). The shader stays HLSL, compiled once per entry and cached in `OnceLock`.
use core::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use cvr_host::log;
use windows::core::{Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;
const SHADER: &str = r#"
Texture2D<float4> Color : register(t0);
Texture2D<float> Depth : register(t1);
Texture2D<float2> Motion : register(t2);
Texture2D<float4> Center : register(t3);
Texture2D<float4> Peripheral : register(t4);
Texture2D<float> Reactive : register(t5);
Texture2D<float> Transparency : register(t6);
RWTexture2D<float4> ColorOut : register(u0);
RWTexture2D<float> DepthOut : register(u1);
RWTexture2D<float2> MotionOut : register(u2);
RWTexture2D<float4> Output : register(u3);
RWTexture2D<float> ReactiveOut : register(u4);
RWTexture2D<float> TransparencyOut : register(u5);
SamplerState LinearClamp : register(s0);
cbuffer Constants : register(b0) {
    float4 sourceRect;
    uint4 dimensions; // prepared input width/height, original render width/height
    uint4 bases; // Prepare: original color and depth origins; Composite: output base x/y in xy
    uint2 motionBase;
    float2 pixelScale;
    uint4 flags; // Prepare: low-res motion, bit0 inverted depth / bit1 reactive / bit2 transparency, orig output w/h; Composite: x=boundary, y=bit0 direct | bit1 fast_periph
    uint4 region; // output x/y/width/height
    float2 cropShift;
}
[numthreads(8,8,1)] void Prepare(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= dimensions.xy)) return;
    const float2 uv = (id.xy + 0.5) / dimensions.xy;
    const float2 pixel = sourceRect.xy + uv * sourceRect.zw;
    uint cw,ch; Color.GetDimensions(cw,ch);
    const float2 scale = sourceRect.zw / dimensions.xy;
    const bool2 wide = scale > 2.01;
    float4 color;
    if (any(scale > 1.5)) {
        // 4-tap box filter clamped to this eye's sub-rect (exact 2x2 at scale=2, exact 3x3 at scale=3).
        const float2 delta = wide ? max(float2(0.0, 0.0), (scale - 1.0) / 3.0) : (0.25 * scale);
        const float2 inv = 1.0 / float2(cw, ch);
        const float2 lo = float2(bases.xy) + 0.5;
        const float2 hi = float2(bases.xy + dimensions.zw) - 0.5;
        const float2 center = float2(bases.xy) + pixel;
        color = 0.25 * (
            Color.SampleLevel(LinearClamp, clamp(center + float2(-delta.x, -delta.y), lo, hi) * inv, 0) +
            Color.SampleLevel(LinearClamp, clamp(center + float2( delta.x, -delta.y), lo, hi) * inv, 0) +
            Color.SampleLevel(LinearClamp, clamp(center + float2(-delta.x,  delta.y), lo, hi) * inv, 0) +
            Color.SampleLevel(LinearClamp, clamp(center + float2( delta.x,  delta.y), lo, hi) * inv, 0));
    } else if (all(sourceRect.zw == float2(dimensions.xy))) {
        // 1:1 crop: every sample sits on a texel centre, so one Load equals the bilinear tap.
        color = Color.Load(int3(int2(bases.xy) + clamp(int2(floor(pixel)), int2(0, 0), int2(dimensions.zw) - 1), 0));
    } else {
        const float2 lo = float2(bases.xy) + 0.5;
        const float2 hi = float2(bases.xy + dimensions.zw) - 0.5;
        color = Color.SampleLevel(LinearClamp, clamp(float2(bases.xy) + pixel, lo, hi) / float2(cw, ch), 0);
    }
    ColorOut[id.xy] = color;
    const int2 last = int2(dimensions.zw) - 1;
    const int2 p0 = clamp(int2(floor(pixel)), int2(0, 0), last);
    int2 p = p0;
    float depth = Depth.Load(int3(int2(bases.zw)+p,0));
    const bool inverted = (flags.y & 1u) != 0u;
    // Downsampling selects a surface and its motion together at discontinuities.
    if (any(scale > 1.0)) {
        const float2 d0 = wide ? (pixel - scale / 3.0) : (pixel - 0.5);
        const float2 dStep = wide ? (scale * (2.0 / 3.0)) : float2(1.0, 1.0);
        [unroll] for(int y=0;y<2;++y) [unroll] for(int x=0;x<2;++x) {
            int2 q=clamp(int2(floor(d0 + float2(x,y) * dStep)),int2(0,0),last);
            float d=Depth.Load(int3(int2(bases.zw)+q,0));
            if(inverted ? d>depth : d<depth) {depth=d;p=q;}
        }
    }
    DepthOut[id.xy] = depth;
    float2 mpos = (p+0.5) / dimensions.zw * (flags.x ? dimensions.zw : flags.zw);
    float2 motion = Motion.Load(int3(motionBase+uint2(mpos),0));
    MotionOut[id.xy] = motion * pixelScale + cropShift;
    if ((flags.y & 2u) != 0u) {
        const int2 base = int2(bases.xy);
        float r = Reactive.Load(int3(base + p0, 0));
        if (any(scale > 1.0)) {
            const float2 hs = 0.5 * scale;
            const int2 lo = clamp(int2(floor(pixel - hs)), int2(0, 0), last);
            const int2 hi = clamp(int2(floor(pixel + hs)), int2(0, 0), last);
            const int2 mid = (lo + hi) >> 1;
            r = max(r, Reactive.Load(int3(base + int2(lo.x, lo.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(hi.x, lo.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(lo.x, hi.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(hi.x, hi.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(mid.x, lo.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(mid.x, hi.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(lo.x, mid.y), 0)));
            r = max(r, Reactive.Load(int3(base + int2(hi.x, mid.y), 0)));
        }
        ReactiveOut[id.xy] = r;
    }
    if ((flags.y & 4u) != 0u) {
        const int2 base = int2(bases.xy);
        float t = Transparency.Load(int3(base + p0, 0));
        if (any(scale > 1.0)) {
            const float2 hs = 0.5 * scale;
            const int2 lo = clamp(int2(floor(pixel - hs)), int2(0, 0), last);
            const int2 hi = clamp(int2(floor(pixel + hs)), int2(0, 0), last);
            const int2 mid = (lo + hi) >> 1;
            t = max(t, Transparency.Load(int3(base + int2(lo.x, lo.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(hi.x, lo.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(lo.x, hi.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(hi.x, hi.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(mid.x, lo.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(mid.x, hi.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(lo.x, mid.y), 0)));
            t = max(t, Transparency.Load(int3(base + int2(hi.x, mid.y), 0)));
        }
        TransparencyOut[id.xy] = t;
    }
}
// Catmull-Rom at `position` (texels of `tex`, whose inverse size is `inv`) in five bilinear taps -- the 4x4 kernel
// without its corners, renormalised -- each kept within [lo, hi] and the result clamped to the four nearest texels
// (within [qlo, qhi]) against ringing.
float4 CatmullRom5(Texture2D<float4> tex, float2 position, float2 inv, float2 lo, float2 hi, int2 qlo, int2 qhi) {
    const float2 p1 = floor(position - 0.5) + 0.5;
    const float2 f = position - p1;
    const float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    const float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    const float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    const float2 w3 = f * f * (-0.5 + 0.5 * f);
    const float2 w12 = w1 + w2;
    const float2 t0 = clamp(p1 - 1.0, lo, hi) * inv;
    const float2 t12 = clamp(p1 + w2 / w12, lo, hi) * inv;
    const float2 t3 = clamp(p1 + 2.0, lo, hi) * inv;
    const float k0 = w12.x * w0.y, k1 = w0.x * w12.y, k2 = w12.x * w12.y, k3 = w3.x * w12.y, k4 = w12.x * w3.y;
    float4 c = tex.SampleLevel(LinearClamp, float2(t12.x, t0.y), 0) * k0;
    c += tex.SampleLevel(LinearClamp, float2(t0.x, t12.y), 0) * k1;
    c += tex.SampleLevel(LinearClamp, float2(t12.x, t12.y), 0) * k2;
    c += tex.SampleLevel(LinearClamp, float2(t3.x, t12.y), 0) * k3;
    c += tex.SampleLevel(LinearClamp, float2(t12.x, t3.y), 0) * k4;
    c /= k0 + k1 + k2 + k3 + k4;
    const int2 q = int2(p1 - 0.5);
    const float4 a = tex.Load(int3(clamp(q, qlo, qhi), 0));
    const float4 b = tex.Load(int3(clamp(q + int2(1, 0), qlo, qhi), 0));
    const float4 d = tex.Load(int3(clamp(q + int2(0, 1), qlo, qhi), 0));
    const float4 e = tex.Load(int3(clamp(q + int2(1, 1), qlo, qhi), 0));
    return clamp(c, min(min(a, b), min(d, e)), max(max(a, b), max(d, e)));
}
// The periphery at output `uv`: its own upscaled output, or (flags.y bit 0, direct) the engine's colour itself -- this
// half of it (base motionBase, size dimensions.xy) at the frame's jitter (pixelScale, render pixels: texel centre c holds
// the scene at c - jitter, so the scene at P is read at P + jitter). flags.y bit 1 enables fast-periphery 1-tap bilinear
// beyond 15% outside the fovea.
float4 PeripheryAt(float2 uv, float minEdge) {
    const bool fastPeriph = (flags.y & 2u) != 0u;
    const float minDim = float(min(dimensions.z, dimensions.w));
    const float farMargin = 0.15 * minDim;
    const float farBand = 0.03 * minDim;
    [branch] if ((flags.y & 1u) != 0u) {
        uint cw, ch; Color.GetDimensions(cw, ch);
        const float2 base = float2(motionBase);
        const float2 inv = 1.0 / float2(cw, ch);
        const float2 lo = base + 0.5;
        const float2 hi = base + float2(dimensions.xy) - 0.5;
        const float2 position = base + uv * float2(dimensions.xy) + pixelScale;
        const float2 linUv = clamp(position, lo, hi) * inv;
        [branch] if (any(float2(dimensions.zw) > 2.25 * float2(dimensions.xy)) || (fastPeriph && minEdge < -(farMargin + farBand))) {
            return Color.SampleLevel(LinearClamp, linUv, 0);
        }
        float4 c = CatmullRom5(Color, position, inv, lo, hi, int2(motionBase), int2(motionBase) + int2(dimensions.xy) - 1);
        [branch] if (fastPeriph && minEdge < -farMargin) {
            const float t = saturate((-minEdge - farMargin) / max(1.0, farBand));
            c = lerp(c, Color.SampleLevel(LinearClamp, linUv, 0), t);
        }
        return c;
    }
    uint pw, ph; Peripheral.GetDimensions(pw, ph);
    const float2 size = float2(pw, ph);
    // Bilinear above 2.25x upscale (mode 3/4) or in the far periphery (>15% outside fovea) when fast_periph is on.
    [branch] if (any(float2(dimensions.zw) > 2.25 * size) || (fastPeriph && minEdge < -(farMargin + farBand))) {
        return Peripheral.SampleLevel(LinearClamp, uv, 0);
    }
    float4 c = CatmullRom5(Peripheral, uv * size, 1.0 / size, 0.5, size - 0.5, int2(0, 0), int2(pw, ph) - 1);
    [branch] if (fastPeriph && minEdge < -farMargin) {
        const float t = saturate((-minEdge - farMargin) / max(1.0, farBand));
        c = lerp(c, Peripheral.SampleLevel(LinearClamp, uv, 0), t);
    }
    return c;
}
[numthreads(8,8,1)] void Composite(uint3 id : SV_DispatchThreadID) {
    if(any(id.xy >= dimensions.zw)) return;
    const float2 local = float2(id.xy) + 0.5 - float2(region.xy);
    const float2 rawEdge = min(local, float2(region.zw) - local);
    // Skip feathering on any edge that sits on the eye's output boundary (e.g. nasal edge on asymmetric FOV).
    const float left = region.x == 0u ? 1e9 : local.x;
    const float right = (region.x + region.z >= dimensions.z) ? 1e9 : (float(region.z) - local.x);
    const float top = region.y == 0u ? 1e9 : local.y;
    const float bottom = (region.y + region.w >= dimensions.w) ? 1e9 : (float(region.w) - local.y);
    const float2 edge = float2(min(left, right), min(top, bottom));
    const float minEdge = min(edge.x, edge.y);
    const float blend = saturate(minEdge / max(1.0, 0.04 * min(region.z, region.w)));
    // The centre's output covers exactly the region's output pixels: read, never resampled.
    const int2 texel = clamp(int2(id.xy) - int2(region.xy), int2(0, 0), int2(region.zw) - 1);
    float4 value;
    [branch] if (blend >= 1.0) {
        value = Center.Load(int3(texel, 0));
    } else {
        value = PeripheryAt((float2(id.xy) + 0.5) / float2(dimensions.zw), minEdge);
        if (blend > 0.0) value = lerp(value, Center.Load(int3(texel, 0)), blend);
    }
    if(flags.x && all(rawEdge>=0) && min(rawEdge.x,rawEdge.y)<3) value=float4(1,0,0,1);
    Output[id.xy + bases.xy]=value;
}
"#;

/// cvr::foveated::Region (Render/FoveatedDlss.hpp).
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub input_w: u32,
    pub input_h: u32,
    pub source_x: u32,
    pub source_y: u32,
}
/// cvr::foveated::Source (Render/FoveatedGpu.hpp).
#[repr(C)]
pub struct Source {
    pub color: *mut c_void,
    pub depth: *mut c_void,
    pub motion: *mut c_void,
    pub output: *mut c_void,
    pub render_w: u32,
    pub render_h: u32,
    pub output_w: u32,
    pub output_h: u32,
    pub color_x: u32,
    pub color_y: u32,
    pub depth_x: u32,
    pub depth_y: u32,
    pub motion_x: u32,
    pub motion_y: u32,
    pub motion_scale_x: f32,
    pub motion_scale_y: f32,
    pub low_motion: bool,
    pub inverted: bool,
}
const _: () = assert!(core::mem::size_of::<Source>() == 88 && core::mem::size_of::<Region>() == 32);

/// Per-call composite options: debug boundary and far-periphery 1-tap bilinear fast path.
#[derive(Clone, Copy, Default, Debug)]
pub struct CompositeOpts {
    pub boundary: bool,
    pub fast_periph: bool,
}

#[repr(C)]
#[derive(Default)]
struct Constants {
    rect: [f32; 4],
    dimensions: [u32; 4],
    bases: [u32; 4],
    motion_base: [u32; 2],
    pixel_scale: [f32; 2],
    flags: [u32; 4],
    region: [u32; 4],
    crop_shift: [f32; 2],
}
const _: () = assert!(core::mem::size_of::<Constants>() == 104);

fn view_format(f: DXGI_FORMAT) -> DXGI_FORMAT {
    match f {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R8_TYPELESS => DXGI_FORMAT_R8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}
/// The private textures' formats: colour (prepared input), motion (prepared input) and output (the upscaler's).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Formats {
    pub color: DXGI_FORMAT,
    pub motion: DXGI_FORMAT,
    pub output: DXGI_FORMAT,
}
impl Default for Formats {
    fn default() -> Self {
        Self { color: DXGI_FORMAT_R16G16B16A16_FLOAT, motion: DXGI_FORMAT_R32G32_FLOAT, output: DXGI_FORMAT_R16G16B16A16_FLOAT }
    }
}
/// A source's format, if it is one the private texture may take.
fn colour_format(f: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    matches!(f, DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R11G11B10_FLOAT).then_some(f)
}
fn motion_format(f: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    matches!(f, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT).then_some(f)
}
fn resource_format(r: *mut c_void) -> DXGI_FORMAT {
    // SAFETY: the caller's live resource or null.
    borrowed(&r).map_or(DXGI_FORMAT_UNKNOWN, |t| view_format(unsafe { t.GetDesc() }.Format))
}
/// The formats of the engine's colour, motion and output where the private textures can take them (else the defaults):
/// the upscaler then reads and writes what it reads and writes unfoveated.
pub fn matched_formats(color: *mut c_void, motion: *mut c_void, output: *mut c_void) -> Formats {
    let d = Formats::default();
    Formats {
        color: colour_format(resource_format(color)).unwrap_or(d.color),
        motion: motion_format(resource_format(motion)).unwrap_or(d.motion),
        output: colour_format(resource_format(output)).unwrap_or(d.output),
    }
}
/// The device writes `format` from a compute shader (typed UAV store).
fn typed_store(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: the live device and a correctly sized query on the stack.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            &mut support as *mut _ as *mut c_void,
            core::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
        )
    }
    .is_ok();
    ok && support.Support2.contains(D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE)
}
/// Optional engine reactive and transparency masks (null when unused, e.g. DLSS).
#[derive(Clone, Copy)]
pub struct Masks {
    pub reactive: *mut c_void,
    pub transparency: *mut c_void,
}
impl Default for Masks {
    fn default() -> Self {
        Self {
            reactive: core::ptr::null_mut(),
            transparency: core::ptr::null_mut(),
        }
    }
}

/// Builds a resource-transition barrier borrowing `resource`.
pub fn transition_barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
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
/// Builds a UAV barrier borrowing `resource`.
pub fn uav_barrier(resource: *mut c_void) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            // SAFETY: the same pointer without an AddRef; ManuallyDrop never releases it.
            UAV: core::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { core::mem::transmute_copy(&resource) },
            }),
        },
    }
}
/// A transition of every subresource, borrowing the resource.
#[cfg(test)]
fn barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    let b = transition_barrier(resource, before, after);
    // SAFETY: the recording list.
    unsafe { list.ResourceBarrier(&[b]) };
}
fn texture(device: &ID3D12Device, w: u32, h: u32, format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let d = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w as u64,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: the live device; descriptions on the stack.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut r) }.ok()?;
    r
}
/// A compute entry of `source` compiled by FXC.
fn compile_source(source: &str, entry: &core::ffi::CStr) -> Option<ID3DBlob> {
    let (mut code, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: the source's bytes and length, NUL-terminated entry and target, out-blobs.
    let hr = unsafe {
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr() as *const u8),
            PCSTR(c"cs_5_0".as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut error),
        )
    };
    if hr.is_err() {
        let text = match &error {
            // SAFETY: the blob's own NUL-terminated message.
            Some(e) => unsafe { core::ffi::CStr::from_ptr(e.GetBufferPointer() as *const core::ffi::c_char) }
                .to_string_lossy()
                .into_owned(),
            None => "compile failed".to_string(),
        };
        log!("[foveated] {}: {}\n", entry.to_string_lossy(), text);
        return None;
    }
    code
}
/// Serializes FXC (`d3dcompiler_47.dll`) invocations across foveated SR and RR so concurrent initializers never race inside `D3DCompile`.
pub(crate) static COMPILE_LOCK: Mutex<()> = Mutex::new(());
/// Cached FXC bytecode for `Prepare`, `Composite`, and `Merge` so toggling, resize, or re-init never re-runs `D3DCompile`.
static PREPARE_DXBC: OnceLock<Vec<u8>> = OnceLock::new();
static COMPOSITE_DXBC: OnceLock<Vec<u8>> = OnceLock::new();
static MERGE_DXBC: OnceLock<Vec<u8>> = OnceLock::new();

fn cached_hlsl_bytecode(
    cache: &'static OnceLock<Vec<u8>>,
    source: &str,
    entry: &core::ffi::CStr,
) -> Option<&'static [u8]> {
    if let Some(cached) = cache.get() {
        return Some(cached.as_slice());
    }
    let _guard = COMPILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = cache.get() {
        return Some(cached.as_slice());
    }
    let blob = compile_source(source, entry)?;
    // SAFETY: live ID3DBlob returned by D3DCompile.
    let (ptr, len) = unsafe { (blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
    if ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: non-null, non-empty buffer owned by live ID3DBlob.
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    let _ = cache.set(slice.to_vec());
    cache.get().map(|v| v.as_slice())
}

/// Both `Prepare` and `Composite` compile once from the HLSL above (bytecode cached in `OnceLock`) until
/// `foveated_*_cs.dxil` are regenerated (`cargo xtask shaders`) with reactive/transparency resampling, output-origin
/// offset, and boundary-edge feathering.
fn compile(device: &ID3D12Device, root: &ID3D12RootSignature, entry: &core::ffi::CStr) -> Option<ID3D12PipelineState> {
    let cache = match entry.to_bytes() {
        b"Prepare" => &PREPARE_DXBC,
        b"Composite" => &COMPOSITE_DXBC,
        _ => return None,
    };
    let bytes = cached_hlsl_bytecode(cache, SHADER, entry)?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: the same pointer without an AddRef; the field is ManuallyDrop.
        pRootSignature: unsafe { core::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr() as *const c_void,
            BytecodeLength: bytes.len(),
        },
        ..Default::default()
    };
    // SAFETY: the live device and a description whose pointers outlive the call.
    unsafe { device.CreateComputePipelineState(&desc) }.ok()
}

/// PreparedRegion: one pass's region and its private inputs and output.
#[derive(Default)]
pub struct Prepared {
    pub region: Region,
    pub color: Option<ID3D12Resource>,
    pub depth: Option<ID3D12Resource>,
    pub motion: Option<ID3D12Resource>,
    pub output: Option<ID3D12Resource>,
    pub reactive: Option<ID3D12Resource>,
    pub transparency: Option<ID3D12Resource>,
}
/// Evict cached descriptor-heap bindings (which hold strong COM references to the engine's render targets)
/// once unused for this many `bind()` calls (~21-32 frames), so video/gamma target rebuilds never pin old VRAM.
const STALE_BIND_WINDOW: u64 = 64;
struct Binding {
    sources: [Option<ID3D12Resource>; 6],
    heap: ID3D12DescriptorHeap,
    last_used: u64,
}
#[derive(Default)]
struct State {
    device: Option<ID3D12Device>,
    root: Option<ID3D12RootSignature>,
    prepare: Option<ID3D12PipelineState>,
    composite: Option<ID3D12PipelineState>,
    bindings: Vec<Binding>,
    bind_seq: u64,
    stride: u32,
    center: Prepared,
    periphery: Prepared,
    center_shift: [f32; 2],
    /// The periphery pass has its own textures (none when the composite reads the engine's colour directly).
    periphery_pass: bool,
    /// The formats the private textures were made in.
    formats: Formats,
}
// SAFETY: free-threaded D3D12 objects under the mutex.
unsafe impl Send for State {}

/// FoveatedGpu.
#[derive(Default)]
pub struct Gpu {
    state: Mutex<State>,
}

/// Borrowed resources of a Source (None for a null one).
fn borrowed(p: &*mut c_void) -> Option<&ID3D12Resource> {
    // SAFETY: the caller's ID3D12Resource or null.
    unsafe { ID3D12Resource::from_raw_borrowed(p) }
}
fn raw(r: &Option<ID3D12Resource>) -> *mut c_void {
    r.as_ref().map_or(core::ptr::null_mut(), Interface::as_raw)
}

impl State {
    fn ensure_transparency(&mut self) -> bool {
        let Some(device) = self.device.clone() else { return false };
        let passes = if self.periphery_pass { 2 } else { 1 };
        for pass in [&mut self.center, &mut self.periphery].into_iter().take(passes) {
            if pass.transparency.is_none() {
                let r = pass.region;
                pass.transparency = texture(&device, r.input_w, r.input_h, DXGI_FORMAT_R8_UNORM);
                if pass.transparency.is_none() {
                    return false;
                }
            }
        }
        true
    }
    fn bind(&mut self, s: &Source, masks: Masks) -> Option<usize> {
        let distinct_transparency = !masks.transparency.is_null() && masks.transparency != masks.reactive;
        if distinct_transparency && !self.ensure_transparency() {
            return None;
        }
        let reactive_src = if masks.reactive.is_null() { s.color } else { masks.reactive };
        let transparency_src = if distinct_transparency { masks.transparency } else { s.color };
        let wanted = [s.color, s.depth, s.motion, s.output, reactive_src, transparency_src];
        self.bind_seq = self.bind_seq.wrapping_add(1);
        let seq = self.bind_seq;
        if let Some(i) = self
            .bindings
            .iter()
            .position(|b| b.sources.iter().zip(wanted).all(|(have, want)| raw(have) == want))
        {
            self.bindings[i].last_used = seq;
            let last = self.bindings.len() - 1;
            if i != last {
                let hit = self.bindings.remove(i);
                self.bindings.push(hit);
            }
            if self.bindings.len() > 1 && seq.wrapping_sub(self.bindings[0].last_used) > STALE_BIND_WINDOW {
                self.bindings.retain(|b| seq.wrapping_sub(b.last_used) <= STALE_BIND_WINDOW);
            }
            return Some(self.bindings.len() - 1);
        }
        self.bindings.retain(|b| seq.wrapping_sub(b.last_used) <= STALE_BIND_WINDOW);
        let device = self.device.clone()?;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 19,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY (whole block): the live device; the sources are the caller's live resources.
        unsafe {
            let heap: ID3D12DescriptorHeap = match device.CreateDescriptorHeap(&desc) {
                Ok(h) => h,
                Err(e) => {
                    log!("[foveated] bind: CreateDescriptorHeap failed hr=0x{:08X}\n", e.code().0 as u32);
                    return None;
                }
            };
            let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let srvs = [
                s.color,
                s.depth,
                s.motion,
                raw(&self.center.output),
                raw(&self.periphery.output),
                reactive_src,
                transparency_src,
            ];
            for (i, t) in srvs.into_iter().enumerate() {
                // Only the periphery's output may be missing (no periphery pass): a null view, never read.
                let texture = borrowed(&t);
                if texture.is_none() && i != 4 {
                    return None;
                }
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: texture.map_or(DXGI_FORMAT_R16G16B16A16_FLOAT, |t| view_format(t.GetDesc().Format)),
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(texture, Some(&srv), cpu);
                cpu.ptr += self.stride as usize;
            }
            for (central, pass) in [(true, &self.center), (false, &self.periphery)] {
                let trans_uav = if pass.transparency.is_some() {
                    raw(&pass.transparency)
                } else {
                    raw(&pass.reactive)
                };
                for (t, null_format) in [
                    (raw(&pass.color), DXGI_FORMAT_R16G16B16A16_FLOAT),
                    (raw(&pass.depth), DXGI_FORMAT_R32_FLOAT),
                    (raw(&pass.motion), DXGI_FORMAT_R32G32_FLOAT),
                    (s.output, DXGI_FORMAT_R16G16B16A16_FLOAT),
                    (raw(&pass.reactive), DXGI_FORMAT_R8_UNORM),
                    (trans_uav, DXGI_FORMAT_R8_UNORM),
                ] {
                    // A periphery without a pass: null views, never written.
                    let texture = borrowed(&t);
                    if texture.is_none() && (central || self.periphery_pass) {
                        return None;
                    }
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: texture.map_or(null_format, |t| view_format(t.GetDesc().Format)),
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    device.CreateUnorderedAccessView(texture, None, Some(&uav), cpu);
                    cpu.ptr += self.stride as usize;
                }
            }
            if self.bindings.len() >= 16 {
                self.bindings.remove(0);
            }
            self.bindings.push(Binding {
                sources: wanted.map(|p| borrowed(&p).cloned()),
                heap,
                last_used: seq,
            });
        }
        Some(self.bindings.len() - 1)
    }
}

impl Gpu {
    /// Drops cached descriptor-heap bindings and their strong references to engine render targets
    /// (in-flight GPU lists retain their own references via `command_resources::keep`).
    pub fn clear_bindings(&self) {
        self.lock().bindings.clear();
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
    /// Initialize: the passes for `center` and `periphery` on `device` (the textures made so far stay on failure).
    pub fn initialize(&self, device: &ID3D12Device, center: Region, periphery: Region) -> bool {
        self.initialize_with(device, center, periphery, Formats::default(), true)
    }
    /// Initialize with the private textures in `formats` (each one the device cannot store from a compute shader falls
    /// back to the default), and without the periphery's textures unless `periphery_pass` (the composite then reads the
    /// engine's colour: composite_dispatch_direct).
    pub fn initialize_with(&self, device: &ID3D12Device, center: Region, periphery: Region, formats: Formats, periphery_pass: bool) -> bool {
        let d = Formats::default();
        let pick = |f: DXGI_FORMAT, fallback: DXGI_FORMAT| if f == fallback || typed_store(device, f) { f } else { fallback };
        let formats = Formats {
            color: pick(formats.color, d.color),
            motion: pick(formats.motion, d.motion),
            output: pick(formats.output, d.output),
        };
        let mut s = self.lock();
        s.device = Some(device.clone());
        s.center.region = center;
        s.periphery = Prepared { region: if periphery_pass { periphery } else { Region::default() }, ..Default::default() };
        s.periphery_pass = periphery_pass;
        s.formats = formats;
        s.center_shift = [0.0; 2];
        // SAFETY: the live device.
        s.stride = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let passes: &[bool] = if periphery_pass { &[true, false] } else { &[true] };
        for &central in passes {
            let pass = if central { &mut s.center } else { &mut s.periphery };
            let r = pass.region;
            pass.color = texture(device, r.input_w, r.input_h, formats.color);
            if pass.color.is_none() {
                return false;
            }
            pass.depth = texture(device, r.input_w, r.input_h, DXGI_FORMAT_R32_FLOAT);
            if pass.depth.is_none() {
                return false;
            }
            pass.motion = texture(device, r.input_w, r.input_h, formats.motion);
            if pass.motion.is_none() {
                return false;
            }
            pass.output = texture(device, r.width, r.height, formats.output);
            if pass.output.is_none() {
                return false;
            }
            pass.reactive = texture(device, r.input_w, r.input_h, DXGI_FORMAT_R8_UNORM);
            if pass.reactive.is_none() {
                return false;
            }
            pass.transparency = None;
        }
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 7,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 6,
                ..Default::default()
            },
        ];
        let table = |range: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let params = [
            table(&ranges[0]),
            table(&ranges[1]),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: (core::mem::size_of::<Constants>() / 4) as u32,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: D3D12_FLOAT32_MAX,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 3,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let (mut blob, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        // SAFETY (whole block): the description's arrays outlive the calls; the live device.
        let root: Option<ID3D12RootSignature> = unsafe {
            if D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error)).is_err() {
                return false;
            }
            let Some(blob) = blob else { return false };
            device
                .CreateRootSignature(0, core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()))
                .ok()
        };
        let Some(root) = root else { return false };
        s.root = Some(root.clone());
        s.prepare = compile(device, &root, c"Prepare");
        if s.prepare.is_none() {
            return false;
        }
        s.composite = compile(device, &root, c"Composite");
        s.composite.is_some()
    }

    /// Dispatches `Prepare` without emitting barriers so callers can batch transitions across regions and eyes.
    pub fn prepare_dispatch(&self, list: &ID3D12GraphicsCommandList, src: &Source, masks: Masks, central: bool) -> bool {
        let mut s = self.lock();
        if !central && !s.periphery_pass {
            return false;
        }
        let Some(index) = s.bind(src, masks) else {
            log!("[foveated] prepare(central={central}): bind failed\n");
            return false;
        };
        let (Some(root), Some(prepare)) = (s.root.clone(), s.prepare.clone()) else {
            log!("[foveated] prepare(central={central}): missing root or pipeline\n");
            return false;
        };
        let heap = s.bindings[index].heap.clone();
        let pass = if central { &s.center } else { &s.periphery };
        let r = pass.region;
        let write_reactive = !masks.reactive.is_null();
        let write_transparency = !masks.transparency.is_null() && masks.transparency != masks.reactive;
        let mut keep = Vec::with_capacity(15);
        keep.extend_from_slice(&[
            heap.as_raw(),
            src.color,
            src.depth,
            src.motion,
            src.output,
            root.as_raw(),
            prepare.as_raw(),
            raw(&pass.color),
            raw(&pass.depth),
            raw(&pass.motion),
            raw(&pass.output),
            raw(&pass.reactive),
        ]);
        for opt in [masks.reactive, masks.transparency, raw(&pass.transparency)] {
            keep.push(opt);
        }
        keep.retain(|p| !p.is_null());
        if !crate::command_resources::keep(list, &keep) {
            log!("[foveated] prepare(central={central}): command_resources::keep failed\n");
            return false;
        }
        // Periphery's source is the whole frame even when its private output is smaller.
        let rect = if central {
            [r.source_x as f32, r.source_y as f32, r.input_w as f32, r.input_h as f32]
        } else {
            [0.0, 0.0, src.render_w as f32, src.render_h as f32]
        };
        let motion_w = if src.low_motion { rect[2] } else if central { r.width as f32 } else { src.output_w as f32 };
        let motion_h = if src.low_motion { rect[3] } else if central { r.height as f32 } else { src.output_h as f32 };
        let flag_bits = (src.inverted as u32) | ((write_reactive as u32) << 1) | ((write_transparency as u32) << 2);
        let data = Constants {
            rect,
            dimensions: [r.input_w, r.input_h, src.render_w, src.render_h],
            bases: [src.color_x, src.color_y, src.depth_x, src.depth_y],
            motion_base: [src.motion_x, src.motion_y],
            pixel_scale: [src.motion_scale_x * r.input_w as f32 / motion_w, src.motion_scale_y * r.input_h as f32 / motion_h],
            flags: [src.low_motion as u32, flag_bits, src.output_w, src.output_h],
            region: [0; 4],
            crop_shift: if central { s.center_shift } else { [0.0; 2] },
        };
        // SAFETY (whole block): the recording list and live objects.
        unsafe {
            let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&prepare);
            list.SetComputeRootDescriptorTable(0, gpu);
            gpu.ptr += (if central { 7 } else { 13 }) as u64 * s.stride as u64;
            list.SetComputeRootDescriptorTable(1, gpu);
            list.SetComputeRoot32BitConstants(2, (core::mem::size_of::<Constants>() / 4) as u32, &data as *const Constants as *const c_void, 0);
            list.Dispatch(r.input_w.div_ceil(8), r.input_h.div_ceil(8), 1);
        }
        true
    }

    /// Appends transitions for one pass's prepared inputs (`color`, `depth`, `motion`, `reactive`, optional `transparency`).
    pub fn push_prepared_transitions(
        &self,
        central: bool,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
        out: &mut Vec<D3D12_RESOURCE_BARRIER>,
    ) {
        let s = self.lock();
        let pass = if central { &s.center } else { &s.periphery };
        for t in [&pass.color, &pass.depth, &pass.motion, &pass.reactive, &pass.transparency].into_iter().flatten() {
            out.push(transition_barrier(t, before, after));
        }
    }

    /// Appends transitions for both passes' upscaler outputs (`center.output`, `periphery.output`).
    pub fn push_output_transitions(
        &self,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
        out: &mut Vec<D3D12_RESOURCE_BARRIER>,
    ) {
        let s = self.lock();
        for t in [&s.center.output, &s.periphery.output].into_iter().flatten() {
            out.push(transition_barrier(t, before, after));
        }
    }

    /// Dispatches `Composite` into `src.output` at `output_origin` without emitting barriers.
    pub fn composite_dispatch(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &Source,
        masks: Masks,
        output_origin: [u32; 2],
        boundary: bool,
    ) -> bool {
        self.composite_dispatch_ex(list, src, masks, output_origin, CompositeOpts { boundary, ..Default::default() })
    }

    /// Dispatches `Composite` into `src.output` at `output_origin` with optional far-periphery bilinear fast path.
    pub fn composite_dispatch_ex(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &Source,
        masks: Masks,
        output_origin: [u32; 2],
        opts: CompositeOpts,
    ) -> bool {
        self.composite_impl(list, src, masks, output_origin, opts, None)
    }

    /// `composite_dispatch` with the periphery read from the engine's colour itself (`src.color` at its colour base,
    /// readable in compute) at the frame's `jitter` (render pixels), in place of a periphery pass.
    pub fn composite_dispatch_direct(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &Source,
        masks: Masks,
        output_origin: [u32; 2],
        boundary: bool,
        jitter: [f32; 2],
    ) -> bool {
        self.composite_impl(
            list,
            src,
            masks,
            output_origin,
            CompositeOpts { boundary, fast_periph: false },
            Some(jitter),
        )
    }

    fn composite_impl(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &Source,
        masks: Masks,
        output_origin: [u32; 2],
        opts: CompositeOpts,
        direct: Option<[f32; 2]>,
    ) -> bool {
        let mut s = self.lock();
        if direct.is_none() && !s.periphery_pass {
            return false;
        }
        let Some(index) = s.bind(src, masks) else { return false };
        let (Some(root), Some(composite)) = (s.root.clone(), s.composite.clone()) else {
            return false;
        };
        let heap = s.bindings[index].heap.clone();
        let mut keep = vec![
            heap.as_raw(),
            src.output,
            src.color,
            root.as_raw(),
            composite.as_raw(),
            raw(&s.center.output),
            raw(&s.periphery.output),
        ];
        keep.retain(|p| !p.is_null());
        if !crate::command_resources::keep(list, &keep) {
            return false;
        }
        let c = s.center.region;
        // Composite flags.y bitfield: bit 0 = direct periphery (Color), bit 1 = fast_periph far bilinear.
        let y_flags = (direct.is_some() as u32) | ((opts.fast_periph as u32) << 1);
        let data = Constants {
            dimensions: [src.render_w, src.render_h, src.output_w, src.output_h],
            bases: [output_origin[0], output_origin[1], 0, 0],
            motion_base: if direct.is_some() { [src.color_x, src.color_y] } else { [0; 2] },
            pixel_scale: direct.unwrap_or([0.0; 2]),
            flags: [opts.boundary as u32, y_flags, 0, 0],
            rect: [c.source_x as f32, c.source_y as f32, c.input_w as f32, c.input_h as f32],
            region: [c.x, c.y, c.width, c.height],
            ..Default::default()
        };
        // SAFETY (whole block): the recording list and live objects.
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&composite);
            let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
            list.SetComputeRootDescriptorTable(0, gpu);
            gpu.ptr += 7 * s.stride as u64;
            list.SetComputeRootDescriptorTable(1, gpu);
            list.SetComputeRoot32BitConstants(2, (core::mem::size_of::<Constants>() / 4) as u32, &data as *const Constants as *const c_void, 0);
            list.Dispatch(src.output_w.div_ceil(8), src.output_h.div_ceil(8), 1);
        }
        true
    }

    /// Prepare: the centre's (or periphery's) private colour, depth and motion from the engine's, left readable.
    pub fn prepare(&self, list: &ID3D12GraphicsCommandList, src: &Source, central: bool) -> bool {
        if !self.prepare_dispatch(list, src, Masks::default(), central) {
            return false;
        }
        let mut barriers = Vec::with_capacity(5);
        self.push_prepared_transitions(
            central,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            &mut barriers,
        );
        if !barriers.is_empty() {
            // SAFETY: the recording list and borrowed live resources.
            unsafe { list.ResourceBarrier(&barriers) };
        }
        true
    }

    /// Composite: the centre's output over the periphery's into the source's output (a red edge when `boundary`).
    pub fn composite(&self, list: &ID3D12GraphicsCommandList, src: &Source, boundary: bool) -> bool {
        self.composite_at(list, src, [0, 0], CompositeOpts { boundary, ..Default::default() })
    }

    /// Composite at an explicit `[x, y]` output origin with optional far-periphery bilinear fast path.
    pub fn composite_at(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &Source,
        output_origin: [u32; 2],
        opts: CompositeOpts,
    ) -> bool {
        let mut pre = Vec::with_capacity(2);
        self.push_output_transitions(
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            &mut pre,
        );
        if !pre.is_empty() {
            // SAFETY: the recording list and borrowed live resources.
            unsafe { list.ResourceBarrier(&pre) };
        }
        if !self.composite_dispatch_ex(list, src, Masks::default(), output_origin, opts) {
            // PR #361 audit fix: restore center/periphery outputs back to UNORDERED_ACCESS if dispatch bailed
            // early (e.g. bind/keep failure) so subsequent frames never see stale NON_PIXEL_SHADER_RESOURCE state.
            let mut undo = Vec::with_capacity(2);
            self.push_output_transitions(
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                &mut undo,
            );
            if !undo.is_empty() {
                unsafe { list.ResourceBarrier(&undo) };
            }
            return false;
        }
        let mut post = Vec::with_capacity(13);
        post.push(uav_barrier(src.output));
        self.push_output_transitions(
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &mut post,
        );
        self.push_prepared_transitions(
            true,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &mut post,
        );
        self.push_prepared_transitions(
            false,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &mut post,
        );
        // SAFETY: the recording list and borrowed live resources.
        unsafe { list.ResourceBarrier(&post) };
        true
    }

    /// The formats the private textures were made in (the requested ones, or the defaults the device fell back to).
    pub fn formats(&self) -> Formats {
        self.lock().formats
    }

    /// Updates the central crop's origin and render-pixel motion shift (`cropShift`) without reallocating resources.
    pub fn move_center(&self, center: Region, shift: [f32; 2]) {
        let mut s = self.lock();
        if center.input_w == s.center.region.input_w
            && center.input_h == s.center.region.input_h
            && center.width == s.center.region.width
            && center.height == s.center.region.height
        {
            s.center.region = center;
            s.center_shift = shift;
        }
    }

    /// The pass's region and resources (each one more reference, or null).
    pub fn prepared(&self, central: bool) -> (Region, [*mut c_void; 4]) {
        let s = self.lock();
        let pass = if central { &s.center } else { &s.periphery };
        let take = |r: &Option<ID3D12Resource>| r.clone().map_or(core::ptr::null_mut(), Interface::into_raw);
        (pass.region, [take(&pass.color), take(&pass.depth), take(&pass.motion), take(&pass.output)])
    }

    /// Raw pointers to the pass's private reactive and transparency textures (borrowed from `Gpu`).
    /// When no separate transparency texture was allocated, returns the reactive pointer for both.
    pub fn prepared_masks_raw(&self, central: bool) -> (*mut c_void, *mut c_void) {
        let s = self.lock();
        let pass = if central { &s.center } else { &s.periphery };
        let r = raw(&pass.reactive);
        let t = if pass.transparency.is_some() { raw(&pass.transparency) } else { r };
        (r, t)
    }
}

// ---- the scope's reactive mask (AMD): FidelityFX takes no separate history hint, so the eyes' scope history masks
// (optics.rs, the glass redrawn into an R8 mask at the velocity target's size) join the engine's reactive mask, the
// pixel's maximum, in a private R8 texture the upscaler is handed in its place. Reactive 1 is FidelityFX's "take the
// current frame", the same request DLSS's colour-bias hint makes.

const MERGE_SHADER: &str = r#"
Texture2D<float> Reactive : register(t0);
Texture2D<float> Scope0 : register(t1);
Texture2D<float> Scope1 : register(t2);
RWTexture2D<float> Merged : register(u0);
cbuffer Constants : register(b0) { uint2 size; uint flags; uint unused; }
[numthreads(8,8,1)] void Merge(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    const int3 p = int3(id.xy, 0);
    float r = (flags & 1u) != 0u ? Reactive.Load(p) : 0.0;
    if ((flags & 2u) != 0u) r = max(r, Scope0.Load(p));
    if ((flags & 4u) != 0u) r = max(r, Scope1.Load(p));
    Merged[id.xy] = r;
}
"#;

const MERGE_STALE_BIND_WINDOW: u64 = 32;
struct MergeBinding {
    sources: [usize; 4],
    _held: Vec<ID3D12Resource>,
    heap: ID3D12DescriptorHeap,
    last_used: u64,
}
#[derive(Default)]
struct MergeState {
    device: Option<ID3D12Device>,
    root: Option<ID3D12RootSignature>,
    pipeline: Option<ID3D12PipelineState>,
    /// Per unit (an eye, or both halves of a side-by-side frame as unit 0): the merged mask, resting in
    /// NON_PIXEL_SHADER_RESOURCE between uses, and its size.
    merged: [Option<(ID3D12Resource, u32, u32)>; 2],
    bindings: Vec<MergeBinding>,
    bind_seq: u64,
    stride: u32,
    failed: bool,
}
// SAFETY: free-threaded D3D12 objects under the mutex.
unsafe impl Send for MergeState {}

/// The scope masks merged into the engine's reactive mask for one FidelityFX dispatch.
#[derive(Default)]
pub struct ReactiveMerge {
    state: Mutex<MergeState>,
}

impl MergeState {
    fn initialize(&mut self, device: &ID3D12Device) -> bool {
        if self.device.as_ref().is_some_and(|d| d.as_raw() == device.as_raw()) && self.pipeline.is_some() {
            return true;
        }
        if self.failed {
            return false;
        }
        *self = MergeState::default();
        self.failed = true;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 3, ..Default::default() },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                OffsetInDescriptorsFromTableStart: 3,
                ..Default::default()
            },
        ];
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 2,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: core::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let (mut blob, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        // SAFETY (whole block): the description's arrays outlive the calls; the live device.
        let root: Option<ID3D12RootSignature> = unsafe {
            if D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error)).is_err() {
                log!("[foveated] reactive merge: root signature failed\n");
                return false;
            }
            let Some(blob) = blob else { return false };
            device
                .CreateRootSignature(0, core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()))
                .ok()
        };
        let Some(root) = root else { return false };
        let Some(bytes) = cached_hlsl_bytecode(&MERGE_DXBC, MERGE_SHADER, c"Merge") else { return false };
        let pso = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: the same pointer without an AddRef; the field is ManuallyDrop.
            pRootSignature: unsafe { core::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr() as *const c_void,
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        };
        // SAFETY: the live device and a description whose pointers outlive the call.
        let Ok(pipeline) = (unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&pso) }) else {
            log!("[foveated] reactive merge: pipeline failed\n");
            return false;
        };
        self.device = Some(device.clone());
        self.root = Some(root);
        self.pipeline = Some(pipeline);
        // SAFETY: the live device.
        self.stride = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        self.failed = false;
        true
    }
    /// The unit's merged mask at `w` x `h`, made (or remade) in NON_PIXEL_SHADER_RESOURCE.
    fn merged(&mut self, unit: usize, w: u32, h: u32) -> Option<ID3D12Resource> {
        if let Some((r, mw, mh)) = &self.merged[unit] {
            if (*mw, *mh) == (w, h) {
                return Some(r.clone());
            }
        }
        // A replaced mask lives on in the lists that used it (command_resources); its views go.
        if let Some((old, _, _)) = self.merged[unit].take() {
            let old = old.as_raw() as usize;
            self.bindings.retain(|b| b.sources[3] != old);
        }
        let device = self.device.clone()?;
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: w as u64,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: the live device; descriptions on the stack.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, None, &mut r)
                .ok()?;
        }
        let r = r?;
        // SAFETY: a live resource.
        let _ = unsafe { r.SetName(windows::core::w!("CVR scope reactive mask")) };
        self.merged[unit] = Some((r.clone(), w, h));
        Some(r)
    }
    fn bind(&mut self, reactive: *mut c_void, scopes: [*mut c_void; 2], merged: &ID3D12Resource) -> Option<ID3D12DescriptorHeap> {
        let key = [reactive as usize, scopes[0] as usize, scopes[1] as usize, merged.as_raw() as usize];
        self.bind_seq = self.bind_seq.wrapping_add(1);
        let seq = self.bind_seq;
        if let Some(i) = self.bindings.iter().position(|b| b.sources == key) {
            self.bindings[i].last_used = seq;
            let last = self.bindings.len() - 1;
            if i != last {
                let hit = self.bindings.remove(i);
                self.bindings.push(hit);
            }
            if self.bindings.len() > 1 && seq.wrapping_sub(self.bindings[0].last_used) > MERGE_STALE_BIND_WINDOW {
                self.bindings.retain(|b| seq.wrapping_sub(b.last_used) <= MERGE_STALE_BIND_WINDOW);
            }
            return Some(self.bindings.last()?.heap.clone());
        }
        self.bindings.retain(|b| seq.wrapping_sub(b.last_used) <= MERGE_STALE_BIND_WINDOW);
        let device = self.device.clone()?;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let mut held = Vec::with_capacity(4);
        // SAFETY (whole block): the live device; the sources are the caller's live resources or null.
        unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).ok()?;
            let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for t in [reactive, scopes[0], scopes[1]] {
                let texture = borrowed(&t);
                // A null view reads 0.
                let format = texture.map_or(DXGI_FORMAT_R8_UNORM, |t| view_format(t.GetDesc().Format));
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                device.CreateShaderResourceView(texture, Some(&srv), cpu);
                if let Some(t) = texture {
                    held.push(t.clone());
                }
                cpu.ptr += self.stride as usize;
            }
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateUnorderedAccessView(merged, None, Some(&uav), cpu);
            held.push(merged.clone());
            if self.bindings.len() >= 8 {
                self.bindings.remove(0);
            }
            self.bindings.push(MergeBinding { sources: key, _held: held, heap: heap.clone(), last_used: seq });
            Some(heap)
        }
    }
}

impl ReactiveMerge {
    /// The scope masks (in RENDER_TARGET, returned to it) merged with the engine's reactive mask (`reactive`, readable by
    /// compute, or null) into the unit's private mask at `width` x `height`, which is left in NON_PIXEL_SHADER_RESOURCE
    /// (FidelityFX's COMPUTE_READ) and returned; None records nothing. Every texture is read at the merged pixel's own
    /// coordinates (the masks and the reactive mask share the colour's pixel grid); outside a texture it reads 0.
    pub fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        unit: usize,
        reactive: *mut c_void,
        scopes: [Option<&ID3D12Resource>; 2],
        width: u32,
        height: u32,
    ) -> Option<ID3D12Resource> {
        if unit > 1 || width == 0 || height == 0 || scopes.iter().all(Option::is_none) {
            return None;
        }
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: the recording list.
        unsafe { list.GetDevice(&mut device) }.ok()?;
        let device = device?;
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !s.initialize(&device) {
            return None;
        }
        let merged = s.merged(unit, width, height)?;
        let scope_raw = scopes.map(|m| m.map_or(core::ptr::null_mut(), Interface::as_raw));
        let heap = s.bind(reactive, scope_raw, &merged)?;
        let (Some(root), Some(pipeline)) = (s.root.clone(), s.pipeline.clone()) else { return None };
        let mut keep = vec![heap.as_raw(), merged.as_raw(), root.as_raw(), pipeline.as_raw()];
        keep.extend([reactive, scope_raw[0], scope_raw[1]].into_iter().filter(|p| !p.is_null()));
        if !crate::command_resources::keep(list, &keep) {
            return None;
        }
        let flags = (!reactive.is_null() as u32) | ((scopes[0].is_some() as u32) << 1) | ((scopes[1].is_some() as u32) << 2);
        let constants = [width, height, flags, 0u32];
        let mut before = vec![transition_barrier(
            &merged,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )];
        let mut after = vec![transition_barrier(
            &merged,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )];
        for m in scopes.into_iter().flatten() {
            before.push(transition_barrier(m, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
            after.push(transition_barrier(m, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET));
        }
        // SAFETY (whole block): the recording list and live objects.
        unsafe {
            list.ResourceBarrier(&before);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pipeline);
            list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
            list.SetComputeRoot32BitConstants(1, 4, constants.as_ptr() as *const c_void, 0);
            list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
            list.ResourceBarrier(&after);
        }
        Some(merged)
    }
}

// ---- the C ABI (include/Render/FoveatedGpu.hpp)

#[no_mangle]
pub extern "C" fn cvr_foveated_gpu_new() -> *mut Gpu {
    Box::into_raw(Box::default())
}
/// # Safety
/// `gpu` came from cvr_foveated_gpu_new (freed once) or is null.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_free(gpu: *mut Gpu) {
    if !gpu.is_null() {
        // SAFETY: the caller's object, freed once.
        drop(unsafe { Box::from_raw(gpu) });
    }
}
/// # Safety
/// `gpu` is live; `device` an ID3D12Device or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_initialize(gpu: *const Gpu, device: *mut c_void, center: Region, periphery: Region) -> bool {
    // SAFETY: the caller's objects.
    unsafe {
        match (gpu.as_ref(), ID3D12Device::from_raw_borrowed(&device)) {
            (Some(g), Some(d)) => g.initialize(d, center, periphery),
            _ => false,
        }
    }
}
/// # Safety
/// `gpu` is live; `list` a recording ID3D12GraphicsCommandList or null; `source` a Source or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_prepare(gpu: *const Gpu, list: *mut c_void, source: *const Source, central: bool) -> bool {
    // SAFETY: the caller's objects.
    unsafe {
        match (gpu.as_ref(), ID3D12GraphicsCommandList::from_raw_borrowed(&list), source.as_ref()) {
            (Some(g), Some(l), Some(s)) => g.prepare(l, s, central),
            _ => false,
        }
    }
}
/// # Safety
/// As cvr_foveated_gpu_prepare.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_composite(gpu: *const Gpu, list: *mut c_void, source: *const Source, boundary: bool) -> bool {
    // SAFETY: the caller's objects.
    unsafe {
        match (gpu.as_ref(), ID3D12GraphicsCommandList::from_raw_borrowed(&list), source.as_ref()) {
            (Some(g), Some(l), Some(s)) => g.composite(l, s, boundary),
            _ => false,
        }
    }
}
/// The pass's region into `region` and its colour, depth, motion and output (one reference each, or null) into
/// `resources`.
///
/// # Safety
/// `gpu` is live; `region` one Region and `resources` four pointers, writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_prepared(gpu: *const Gpu, central: bool, region: *mut Region, resources: *mut *mut c_void) {
    // SAFETY: the caller's objects.
    unsafe {
        let Some(g) = gpu.as_ref() else { return };
        let (r, list) = g.prepared(central);
        if let Some(out) = region.as_mut() {
            *out = r;
        }
        if !resources.is_null() {
            for (i, p) in list.into_iter().enumerate() {
                *resources.add(i) = p;
            }
        } else {
            for p in list {
                if !p.is_null() {
                    drop(ID3D12Resource::from_raw(p));
                }
            }
        }
    }
}

/// # Safety
/// `gpu` is live or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_foveated_gpu_move_center(gpu: *const Gpu, center: Region, shift_x: f32, shift_y: f32) {
    // SAFETY: the caller's object.
    if let Some(g) = unsafe { gpu.as_ref() } {
        g.move_center(center, [shift_x, shift_y]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

    /// Serializes WARP device creation/teardown across all `cvr-gpu` tests (`d3d10warp.dll` crashes on concurrent
    /// singleton-device teardown when tests finish on parallel threads).
    use crate::bench::WARP_SERIAL as WARP_TEST_LOCK;

    #[test]
    fn prepare_adds_crop_shift_to_center_motion_only() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const W: u32 = 64;
        const H: u32 = 48;
        const IN_W: u32 = 32;
        const IN_H: u32 = 24;
        const SRC_PITCH: usize = W as usize * 8;
        const OUT_PITCH: usize = IN_W as usize * 8; // 256 bytes: D3D12_TEXTURE_DATA_PITCH_ALIGNMENT
        const OUT_BYTES: usize = OUT_PITCH * IN_H as usize;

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
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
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

            let src_color = make_tex(W, H, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_depth = make_tex(W, H, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_motion = make_tex(W, H, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let src_output = make_tex(W * 2, H * 2, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

            let upload_bytes = SRC_PITCH * H as usize;
            let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, upload_bytes as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            let floats = core::slice::from_raw_parts_mut(mapped.cast::<f32>(), upload_bytes / 4);
            for texel in floats.chunks_exact_mut(2) {
                texel[0] = 4.0;
                texel[1] = -1.5;
            }
            upload.Unmap(0, None);

            let copy_tex = |dst_res: &ID3D12Resource, src_res: &ID3D12Resource, w: u32, h: u32, pitch: u32, offset: u64, into_buf: bool| {
                let tex_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let buf_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: offset,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32_FLOAT,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                };
                let (dst, src) = if into_buf { (buf_loc(dst_res), tex_loc(src_res)) } else { (tex_loc(dst_res), buf_loc(src_res)) };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            };
            copy_tex(&src_motion, &upload, W, H, SRC_PITCH as u32, 0, false);
            barrier(&list, &src_motion, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

            let center = Region { x: 24, y: 44, width: 64, height: 48, input_w: IN_W, input_h: IN_H, source_x: 12, source_y: 22 };
            let periphery = Region { x: 0, y: 0, width: 64, height: 48, input_w: IN_W, input_h: IN_H, source_x: 0, source_y: 0 };
            let gpu = Gpu::default();
            assert!(gpu.initialize(&device, center, periphery));

            // Verify `FOVEATED_COMPOSITE_CS` DXIL also binds cleanly against the 26-dword root signature.
            {
                let s = gpu.lock();
                let root = s.root.as_ref().unwrap();
                let dxil_code = crate::dxil::Code::Dxil(crate::dxil::FOVEATED_COMPOSITE_CS);
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: core::mem::transmute_copy(root),
                    CS: dxil_code.bytecode(),
                    ..Default::default()
                };
                assert!(device.CreateComputePipelineState::<ID3D12PipelineState>(&desc).is_ok());
            }

            gpu.move_center(center, [7.5, -4.25]);

            let src = Source {
                color: src_color.as_raw(),
                depth: src_depth.as_raw(),
                motion: src_motion.as_raw(),
                output: src_output.as_raw(),
                render_w: W,
                render_h: H,
                output_w: W * 2,
                output_h: H * 2,
                color_x: 0,
                color_y: 0,
                depth_x: 0,
                depth_y: 0,
                motion_x: 0,
                motion_y: 0,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: false,
            };
            assert!(gpu.prepare(&list, &src, true));
            assert!(gpu.prepare(&list, &src, false));

            let take_motion = |central: bool| {
                let (_, [c, d, m, o]) = gpu.prepared(central);
                for p in [c, d, o] {
                    if !p.is_null() {
                        drop(ID3D12Resource::from_raw(p));
                    }
                }
                ID3D12Resource::from_raw(m)
            };
            let c_motion = take_motion(true);
            let p_motion = take_motion(false);
            let readback = make_buf(D3D12_HEAP_TYPE_READBACK, (OUT_BYTES * 2) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            for (i, m) in [&c_motion, &p_motion].iter().enumerate() {
                barrier(&list, m, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
                copy_tex(&readback, m, IN_W, IN_H, OUT_PITCH as u32, (OUT_BYTES * i) as u64, true);
            }

            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            readback.Map(0, None, Some(&mut mapped)).unwrap();
            let out = core::slice::from_raw_parts(mapped.cast::<f32>(), (OUT_BYTES * 2) / 4);
            let stride = OUT_BYTES / 4;
            for y in 0..IN_H as usize {
                for x in 0..IN_W as usize {
                    let i = (y * OUT_PITCH) / 4 + x * 2;
                    assert_eq!([out[i], out[i + 1]], [11.5, -5.75], "center motion mismatch at ({x},{y})");
                    assert_eq!([out[stride + i], out[stride + i + 1]], [2.0, -0.75], "periphery motion mismatch at ({x},{y})");
                }
            }
            readback.Unmap(0, None);
        }
    }

    #[test]
    fn prepare_resamples_reactive_and_composite_writes_sbs_offset_without_boundary_feather() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const W: u32 = 32;
        const H: u32 = 32;
        const C_IN_W: u32 = 16;
        const C_IN_H: u32 = 16;
        const P_IN_W: u32 = 16;
        const P_IN_H: u32 = 16;
        const EYE_OUT_W: u32 = 32;
        const EYE_OUT_H: u32 = 32;
        const PITCH_R8: u32 = 256;
        const PITCH_OUT: u32 = 512; // 64 * 8 bytes (wide SBS: 2 * EYE_OUT_W)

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

            let src_color = make_tex(W, H, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_depth = make_tex(W, H, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_motion = make_tex(W, H, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_reactive = make_tex(W, H, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let wide_output = make_tex(
                EYE_OUT_W * 2,
                EYE_OUT_H,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            // Paint a 1-pixel spark (255) at (3, 5) inside the centre crop and at (25, 25) outside the centre crop.
            let upload_r8 = make_buf(D3D12_HEAP_TYPE_UPLOAD, (PITCH_R8 * H) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            upload_r8.Map(0, None, Some(&mut mapped)).unwrap();
            let bytes = core::slice::from_raw_parts_mut(mapped.cast::<u8>(), (PITCH_R8 * H) as usize);
            bytes.fill(0);
            bytes[5 * PITCH_R8 as usize + 3] = 255;
            bytes[25 * PITCH_R8 as usize + 25] = 200;
            upload_r8.Unmap(0, None);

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
            list.CopyTextureRegion(
                &tex_loc(&src_reactive),
                0,
                0,
                0,
                &buf_loc(&upload_r8, DXGI_FORMAT_R8_UNORM, W, H, PITCH_R8, 0),
                None,
            );
            barrier(&list, &src_reactive, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

            // Centre sits flush against left/top boundary (x=0, y=0) so nasal edge must NOT feather to periphery.
            let center = Region { x: 0, y: 0, width: 24, height: 24, input_w: C_IN_W, input_h: C_IN_H, source_x: 0, source_y: 0 };
            let periphery = Region { x: 0, y: 0, width: 16, height: 16, input_w: P_IN_W, input_h: P_IN_H, source_x: 0, source_y: 0 };
            let gpu = Gpu::default();
            assert!(gpu.initialize(&device, center, periphery));

            // Fill centre output with (1, 0, 0, 1) and periphery output with (0, 1, 0, 1) via Clear/upload.
            let upload_c = make_buf(D3D12_HEAP_TYPE_UPLOAD, (256 * 24) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            upload_c.Map(0, None, Some(&mut mapped)).unwrap();
            let half_one: u16 = 0x3C00; // 1.0 in f16
            let c_u16 = core::slice::from_raw_parts_mut(mapped.cast::<u16>(), (256 * 24) / 2);
            for row in 0..24 {
                for col in 0..24 {
                    let o = row * 128 + col * 4;
                    c_u16[o] = half_one;
                    c_u16[o + 1] = 0;
                    c_u16[o + 2] = 0;
                    c_u16[o + 3] = half_one;
                }
            }
            upload_c.Unmap(0, None);
            let upload_p = make_buf(D3D12_HEAP_TYPE_UPLOAD, (256 * 16) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            upload_p.Map(0, None, Some(&mut mapped)).unwrap();
            let p_u16 = core::slice::from_raw_parts_mut(mapped.cast::<u16>(), (256 * 16) / 2);
            for row in 0..16 {
                for col in 0..16 {
                    let o = row * 128 + col * 4;
                    p_u16[o] = 0;
                    p_u16[o + 1] = half_one;
                    p_u16[o + 2] = 0;
                    p_u16[o + 3] = half_one;
                }
            }
            upload_p.Unmap(0, None);

            let take_out = |central: bool| {
                let (_, [c, d, m, o]) = gpu.prepared(central);
                for p in [c, d, m] {
                    if !p.is_null() {
                        drop(ID3D12Resource::from_raw(p));
                    }
                }
                ID3D12Resource::from_raw(o)
            };
            let c_out = take_out(true);
            let p_out = take_out(false);
            let src = Source {
                color: src_color.as_raw(),
                depth: src_depth.as_raw(),
                motion: src_motion.as_raw(),
                output: wide_output.as_raw(),
                render_w: W,
                render_h: H,
                output_w: EYE_OUT_W,
                output_h: EYE_OUT_H,
                color_x: 0,
                color_y: 0,
                depth_x: 0,
                depth_y: 0,
                motion_x: 0,
                motion_y: 0,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: false,
            };
            let masks = Masks { reactive: src_reactive.as_raw(), transparency: src_reactive.as_raw() };
            assert!(gpu.prepare_dispatch(&list, &src, masks, true));
            assert!(gpu.prepare_dispatch(&list, &src, masks, false));
            let mut b1 = Vec::new();
            gpu.push_prepared_transitions(true, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut b1);
            gpu.push_prepared_transitions(false, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut b1);
            b1.push(transition_barrier(&c_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST));
            b1.push(transition_barrier(&p_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST));
            list.ResourceBarrier(&b1);

            // Seed centre and periphery outputs, then composite directly to right half (x = EYE_OUT_W).
            list.CopyTextureRegion(&tex_loc(&c_out), 0, 0, 0, &buf_loc(&upload_c, DXGI_FORMAT_R16G16B16A16_FLOAT, 24, 24, 256, 0), None);
            list.CopyTextureRegion(&tex_loc(&p_out), 0, 0, 0, &buf_loc(&upload_p, DXGI_FORMAT_R16G16B16A16_FLOAT, 16, 16, 256, 0), None);
            list.ResourceBarrier(&[
                transition_barrier(&c_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition_barrier(&p_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            assert!(gpu.composite_dispatch(&list, &src, masks, [EYE_OUT_W, 0], false));
            list.ResourceBarrier(&[
                uav_barrier(wide_output.as_raw()),
                transition_barrier(&wide_output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);

            let (c_react_raw, _) = gpu.prepared_masks_raw(true);
            let (p_react_raw, _) = gpu.prepared_masks_raw(false);
            let c_react = ID3D12Resource::from_raw_borrowed(&c_react_raw).unwrap();
            let p_react = ID3D12Resource::from_raw_borrowed(&p_react_raw).unwrap();
            let rb_c = make_buf(D3D12_HEAP_TYPE_READBACK, (PITCH_R8 * C_IN_H) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let rb_p = make_buf(D3D12_HEAP_TYPE_READBACK, (PITCH_R8 * P_IN_H) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let rb_out = make_buf(D3D12_HEAP_TYPE_READBACK, (PITCH_OUT * EYE_OUT_H) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            list.CopyTextureRegion(&buf_loc(&rb_c, DXGI_FORMAT_R8_UNORM, C_IN_W, C_IN_H, PITCH_R8, 0), 0, 0, 0, &tex_loc(c_react), None);
            list.CopyTextureRegion(&buf_loc(&rb_p, DXGI_FORMAT_R8_UNORM, P_IN_W, P_IN_H, PITCH_R8, 0), 0, 0, 0, &tex_loc(p_react), None);
            list.CopyTextureRegion(
                &buf_loc(&rb_out, DXGI_FORMAT_R16G16B16A16_FLOAT, EYE_OUT_W * 2, EYE_OUT_H, PITCH_OUT, 0),
                0,
                0,
                0,
                &tex_loc(&wide_output),
                None,
            );

            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            // 1. Centre reactive preserved 1:1 at (3, 5).
            rb_c.Map(0, None, Some(&mut mapped)).unwrap();
            let rc = core::slice::from_raw_parts(mapped.cast::<u8>(), (PITCH_R8 * C_IN_H) as usize);
            assert_eq!(rc[5 * PITCH_R8 as usize + 3], 255);
            assert_eq!(rc[0], 0);
            rb_c.Unmap(0, None);

            // 2. Periphery reactive max-box preserved both sparks at downscaled coords ~(1, 2) and ~(12, 12).
            rb_p.Map(0, None, Some(&mut mapped)).unwrap();
            let rp = core::slice::from_raw_parts(mapped.cast::<u8>(), (PITCH_R8 * P_IN_H) as usize);
            assert_eq!(rp[2 * PITCH_R8 as usize + 1], 255);
            assert_eq!(rp[12 * PITCH_R8 as usize + 12], 200);
            rb_p.Unmap(0, None);

            // 3. Wide output right half (x = EYE_OUT_W + 0, y = 0) sits on nasal edge -> pure centre red (1, 0), NOT feathered!
            //    Right half periphery (x = EYE_OUT_W + 28, y = 28) -> pure periphery green (0, 1).
            //    Left half (x = 0, y = 0) untouched -> (0, 0).
            rb_out.Map(0, None, Some(&mut mapped)).unwrap();
            let ro = core::slice::from_raw_parts(mapped.cast::<u16>(), (PITCH_OUT * EYE_OUT_H) as usize / 2);
            let px = |x: usize, y: usize| {
                let o = y * (PITCH_OUT as usize / 2) + x * 4;
                [ro[o], ro[o + 1], ro[o + 2], ro[o + 3]]
            };
            assert_eq!(px(0, 0), [0, 0, 0, 0], "left eye half must remain untouched");
            assert_eq!(px(EYE_OUT_W as usize, 0), [half_one, 0, 0, half_one], "boundary edge must not feather to periphery");
            assert_eq!(px(EYE_OUT_W as usize + 28, 28), [0, half_one, 0, half_one], "outside region must sample periphery");
            rb_out.Unmap(0, None);
        }
    }

    #[test]
    fn reactive_merge_takes_the_maximum_and_returns_the_scope_masks() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const W: u32 = 32;
        const H: u32 = 32;
        const PITCH: u32 = 256;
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

            let reactive = make_tex(W, H, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let scope0 = make_tex(W, H, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let scope1 = make_tex(W, H, DXGI_FORMAT_R8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, (PITCH * H) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            let bytes = core::slice::from_raw_parts_mut(mapped.cast::<u8>(), (PITCH * H) as usize);
            bytes.fill(0);
            bytes[5 * PITCH as usize + 3] = 255; // the engine's own spark
            bytes[10 * PITCH as usize + 10] = 50; // under the scope: the scope's 255 wins
            upload.Unmap(0, None);
            list.CopyTextureRegion(&tex_loc(&reactive), 0, 0, 0, &buf_loc(&upload, DXGI_FORMAT_R8_UNORM, W, H, PITCH, 0), None);
            barrier(&list, &reactive, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

            // The scope masks as the glass redraw leaves them: 0 with the lens drawn as 1 (scope 1 at half).
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 2, ..Default::default() })
                .unwrap();
            let rtv_stride = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let mut rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            for (scope, rect, value) in [
                (&scope0, RECT { left: 8, top: 8, right: 12, bottom: 12 }, 1.0f32),
                (&scope1, RECT { left: 20, top: 2, right: 22, bottom: 4 }, 0.5f32),
            ] {
                device.CreateRenderTargetView(scope, None, rtv);
                list.ClearRenderTargetView(rtv, &[0.0; 4], None);
                list.ClearRenderTargetView(rtv, &[value, 0.0, 0.0, 0.0], Some(&[rect]));
                rtv.ptr += rtv_stride;
            }

            let merge = ReactiveMerge::default();
            assert!(merge.record(&list, 0, reactive.as_raw(), [None, None], W, H).is_none(), "no scope mask: nothing recorded");
            let merged = merge.record(&list, 0, reactive.as_raw(), [Some(&scope0), Some(&scope1)], W, H).unwrap();
            // The scope masks are back in RENDER_TARGET: clear one again (rect outside every probe below).
            list.ClearRenderTargetView(rtv_heap.GetCPUDescriptorHandleForHeapStart(), &[0.0; 4], Some(&[RECT { left: 30, top: 30, right: 32, bottom: 32 }]));
            // A second use of the unit's mask, without the engine's reactive mask (scope 0 only).
            let only_scope = merge.record(&list, 1, core::ptr::null_mut(), [Some(&scope0), None], W, H).unwrap();

            let rb = make_buf(D3D12_HEAP_TYPE_READBACK, (PITCH * H * 2) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            for (i, m) in [&merged, &only_scope].into_iter().enumerate() {
                barrier(&list, m, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
                list.CopyTextureRegion(&buf_loc(&rb, DXGI_FORMAT_R8_UNORM, W, H, PITCH, (PITCH * H) as u64 * i as u64), 0, 0, 0, &tex_loc(m), None);
                barrier(&list, m, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            rb.Map(0, None, Some(&mut mapped)).unwrap();
            let out = core::slice::from_raw_parts(mapped.cast::<u8>(), (PITCH * H * 2) as usize);
            let at = |i: usize, x: usize, y: usize| out[i * (PITCH * H) as usize + y * PITCH as usize + x];
            assert_eq!(at(0, 3, 5), 255, "the engine's reactive mask kept");
            assert_eq!(at(0, 10, 10), 255, "the scope's 1 over the engine's 50");
            assert_eq!(at(0, 8, 8), 255);
            assert_eq!(at(0, 21, 3), 128, "the second eye's mask");
            assert_eq!(at(0, 0, 0), 0);
            assert_eq!(at(0, 12, 12), 0, "outside the lens");
            assert_eq!(at(1, 3, 5), 0, "no engine reactive mask: the scope alone");
            assert_eq!(at(1, 9, 9), 255);
            assert_eq!(at(1, 21, 3), 0);
            rb.Unmap(0, None);
        }
    }

    #[test]
    fn prepare_three_x_downsample_box_filters_without_sbs_bleed() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const W: u32 = 96;
        const H: u32 = 96;
        const IN_W: u32 = 32;
        const IN_H: u32 = 32;
        // SBS color is 2*W wide (192 * 16 = 3072 bytes/row, 256-aligned).
        const COLOR_SRC_PITCH: usize = (W as usize * 2) * 16;
        const DEPTH_SRC_PITCH: usize = 512; // ceil(96 * 4 / 256) * 256
        const MOTION_SRC_PITCH: usize = W as usize * 8; // 768 bytes/row, 256-aligned
        const DEPTH_OUT_PITCH: usize = 256; // ceil(32 * 4 / 256) * 256
        const MOTION_OUT_PITCH: usize = IN_W as usize * 8; // 256 bytes/row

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
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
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
            let copy_tex = |dst_res: &ID3D12Resource,
                            src_res: &ID3D12Resource,
                            format: DXGI_FORMAT,
                            w: u32,
                            h: u32,
                            pitch: u32,
                            into_buf: bool| {
                let tex_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let buf_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                };
                let (dst, src) = if into_buf { (buf_loc(dst_res), tex_loc(src_res)) } else { (tex_loc(dst_res), buf_loc(src_res)) };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            };

            let src_color = make_tex(W * 2, H, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let src_depth = make_tex(W, H, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let src_motion = make_tex(W, H, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let src_output = make_tex(W * 2, H * 2, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

            // Left eye: 0.0 everywhere except impulse 9.0 at (0,0) -> exact 3x3 average at output (0,0) = 1.0.
            // Right eye (x >= W): poison 100.0 everywhere -> must NOT bleed into left eye's rightmost output column.
            let up_color = make_buf(D3D12_HEAP_TYPE_UPLOAD, (COLOR_SRC_PITCH * H as usize) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            up_color.Map(0, None, Some(&mut mapped)).unwrap();
            let c_floats = core::slice::from_raw_parts_mut(mapped.cast::<f32>(), (COLOR_SRC_PITCH * H as usize) / 4);
            for y in 0..H as usize {
                let row = y * (COLOR_SRC_PITCH / 4);
                for x in 0..(W as usize * 2) {
                    let v = if x >= W as usize {
                        100.0
                    } else if x == 0 && y == 0 {
                        9.0
                    } else {
                        0.0
                    };
                    c_floats[row + x * 4] = v;
                    c_floats[row + x * 4 + 1] = v;
                    c_floats[row + x * 4 + 2] = v;
                    c_floats[row + x * 4 + 3] = 1.0;
                }
            }
            up_color.Unmap(0, None);

            // Depth (inverted=true: larger is nearer): background 0.1, foreground 0.9 at top-left (0,0) of block (0,0).
            let up_depth = make_buf(D3D12_HEAP_TYPE_UPLOAD, (DEPTH_SRC_PITCH * H as usize) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            up_depth.Map(0, None, Some(&mut mapped)).unwrap();
            let d_floats = core::slice::from_raw_parts_mut(mapped.cast::<f32>(), (DEPTH_SRC_PITCH * H as usize) / 4);
            for y in 0..H as usize {
                let row = y * (DEPTH_SRC_PITCH / 4);
                for x in 0..W as usize {
                    d_floats[row + x] = if x == 0 && y == 0 { 0.9 } else { 0.1 };
                }
            }
            up_depth.Unmap(0, None);

            // Motion: background (0, 0), foreground at (0,0) = (9.0, -6.0) -> scaled by 1/3 => (3.0, -2.0).
            let up_motion = make_buf(D3D12_HEAP_TYPE_UPLOAD, (MOTION_SRC_PITCH * H as usize) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            up_motion.Map(0, None, Some(&mut mapped)).unwrap();
            let m_floats = core::slice::from_raw_parts_mut(mapped.cast::<f32>(), (MOTION_SRC_PITCH * H as usize) / 4);
            for y in 0..H as usize {
                let row = y * (MOTION_SRC_PITCH / 4);
                for x in 0..W as usize {
                    let (mx, my) = if x == 0 && y == 0 { (9.0, -6.0) } else { (0.0, 0.0) };
                    m_floats[row + x * 2] = mx;
                    m_floats[row + x * 2 + 1] = my;
                }
            }
            up_motion.Unmap(0, None);

            copy_tex(&src_color, &up_color, DXGI_FORMAT_R32G32B32A32_FLOAT, W * 2, H, COLOR_SRC_PITCH as u32, false);
            copy_tex(&src_depth, &up_depth, DXGI_FORMAT_R32_FLOAT, W, H, DEPTH_SRC_PITCH as u32, false);
            copy_tex(&src_motion, &up_motion, DXGI_FORMAT_R32G32_FLOAT, W, H, MOTION_SRC_PITCH as u32, false);
            barrier(&list, &src_color, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            barrier(&list, &src_depth, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            barrier(&list, &src_motion, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

            let center = Region { x: 0, y: 0, width: 64, height: 64, input_w: 32, input_h: 32, source_x: 0, source_y: 0 };
            let periphery = Region { x: 0, y: 0, width: IN_W, height: IN_H, input_w: IN_W, input_h: IN_H, source_x: 0, source_y: 0 };
            let gpu = Gpu::default();
            assert!(gpu.initialize(&device, center, periphery));

            let src = Source {
                color: src_color.as_raw(),
                depth: src_depth.as_raw(),
                motion: src_motion.as_raw(),
                output: src_output.as_raw(),
                render_w: W,
                render_h: H,
                output_w: W * 2,
                output_h: H * 2,
                color_x: 0,
                color_y: 0,
                depth_x: 0,
                depth_y: 0,
                motion_x: 0,
                motion_y: 0,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: true,
            };
            assert!(gpu.prepare(&list, &src, false));

            let (_, [c, d, m, o]) = gpu.prepared(false);
            let p_color = ID3D12Resource::from_raw(c);
            let p_depth = ID3D12Resource::from_raw(d);
            let p_motion = ID3D12Resource::from_raw(m);
            drop(ID3D12Resource::from_raw(o));

            // Prepared color is R16G16B16A16_FLOAT (8 bytes/texel -> 256 bytes/row for IN_W=32).
            const PREP_COLOR_PITCH: usize = IN_W as usize * 8;
            let rb_color = make_buf(D3D12_HEAP_TYPE_READBACK, (PREP_COLOR_PITCH * IN_H as usize) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let rb_depth = make_buf(D3D12_HEAP_TYPE_READBACK, (DEPTH_OUT_PITCH * IN_H as usize) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let rb_motion = make_buf(D3D12_HEAP_TYPE_READBACK, (MOTION_OUT_PITCH * IN_H as usize) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            barrier(&list, &p_color, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(&list, &p_depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(&list, &p_motion, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            copy_tex(&rb_color, &p_color, DXGI_FORMAT_R16G16B16A16_FLOAT, IN_W, IN_H, PREP_COLOR_PITCH as u32, true);
            copy_tex(&rb_depth, &p_depth, DXGI_FORMAT_R32_FLOAT, IN_W, IN_H, DEPTH_OUT_PITCH as u32, true);
            copy_tex(&rb_motion, &p_motion, DXGI_FORMAT_R32G32_FLOAT, IN_W, IN_H, MOTION_OUT_PITCH as u32, true);

            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            let f16_to_f32 = |h: u16| -> f32 {
                let sign = ((h >> 15) as u32) << 31;
                let exp = ((h >> 10) & 0x1F) as u32;
                let mant = (h & 0x3FF) as u32;
                if exp == 0 {
                    f32::from_bits(sign)
                } else {
                    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
                }
            };
            rb_color.Map(0, None, Some(&mut mapped)).unwrap();
            let halfs = core::slice::from_raw_parts(mapped.cast::<u16>(), (PREP_COLOR_PITCH * IN_H as usize) / 2);
            // Output (0,0): exact 3x3 average of a 9.0 impulse at (0,0) is 1.0 (not 0.0 or 2.25).
            let r00 = f16_to_f32(halfs[0]);
            assert!((r00 - 1.0).abs() < 0.02, "expected exact 3x3 box average ~1.0 at (0,0), got {r00}");
            // Rightmost column of left eye must stay strictly 0 (zero bleed from 100.0 right eye across SBS seam).
            for y in 0..IN_H as usize {
                let idx = (y * PREP_COLOR_PITCH) / 2 + (IN_W as usize - 1) * 4;
                assert_eq!(halfs[idx], 0, "SBS seam bleed at rightmost column y={y}: raw fp16=0x{:04X}", halfs[idx]);
            }
            rb_color.Unmap(0, None);

            rb_depth.Map(0, None, Some(&mut mapped)).unwrap();
            let d_out = core::slice::from_raw_parts(mapped.cast::<f32>(), (DEPTH_OUT_PITCH * IN_H as usize) / 4);
            assert!((d_out[0] - 0.9).abs() < 1e-5, "quincunx depth scan missed top-left (0,0) foreground: {}", d_out[0]);
            assert!((d_out[1] - 0.1).abs() < 1e-5, "unexpected depth at (1,0): {}", d_out[1]);
            rb_depth.Unmap(0, None);

            rb_motion.Map(0, None, Some(&mut mapped)).unwrap();
            let m_out = core::slice::from_raw_parts(mapped.cast::<f32>(), (MOTION_OUT_PITCH * IN_H as usize) / 4);
            assert!(
                (m_out[0] - 3.0).abs() < 1e-4 && (m_out[1] - -2.0).abs() < 1e-4,
                "motion mismatch for selected foreground pixel at (0,0): ({}, {})",
                m_out[0],
                m_out[1]
            );
            rb_motion.Unmap(0, None);
        }
    }

    #[test]
    fn composite_fast_periph_keeps_catmull_rom_near_fovea_and_uses_bilinear_far() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const OUT: u32 = 128;
        const PW: u32 = 64;
        const PERIPH_PITCH: usize = PW as usize * 8; // 512 bytes/row
        const OUT_PITCH: usize = OUT as usize * 8;   // 1024 bytes/row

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
                let mut res: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut res).unwrap();
                res.unwrap()
            };
            let make_buf = |heap_type: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES| {
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
                let mut res: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut res).unwrap();
                res.unwrap()
            };
            let copy_tex = |dst_res: &ID3D12Resource, src_res: &ID3D12Resource, w: u32, h: u32, pitch: u32, into_buf: bool| {
                let tex_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let buf_loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(r),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                };
                let (dst, src) = if into_buf { (buf_loc(dst_res), tex_loc(src_res)) } else { (tex_loc(dst_res), buf_loc(src_res)) };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            };

            let center = Region { x: 48, y: 48, width: 32, height: 32, input_w: 32, input_h: 32, source_x: 0, source_y: 0 };
            let periphery = Region { x: 0, y: 0, width: PW, height: PW, input_w: PW, input_h: PW, source_x: 0, source_y: 0 };
            let gpu = Gpu::default();
            assert!(gpu.initialize(&device, center, periphery));

            let dummy_color = make_tex(OUT, OUT, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let dummy_depth = make_tex(OUT, OUT, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let dummy_motion = make_tex(OUT, OUT, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let out_slow = make_tex(OUT, OUT, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let out_fast = make_tex(OUT, OUT, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

            // Fill periphery output with repeating [0, 0, 1, 1] columns (fp16 0x0000 / 0x3C00):
            // at sub-texel f = 0.25 between 0 and 1, bilinear = 0.25 whereas Catmull-Rom = 0.203125.
            let (_, [pc, pd, pm, po]) = gpu.prepared(false);
            let periph_out = ID3D12Resource::from_raw(po);
            drop((ID3D12Resource::from_raw(pc), ID3D12Resource::from_raw(pd), ID3D12Resource::from_raw(pm)));
            let up = make_buf(D3D12_HEAP_TYPE_UPLOAD, (PERIPH_PITCH * PW as usize) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            up.Map(0, None, Some(&mut mapped)).unwrap();
            let halfs = core::slice::from_raw_parts_mut(mapped.cast::<u16>(), (PERIPH_PITCH * PW as usize) / 2);
            for y in 0..PW as usize {
                for x in 0..PW as usize {
                    let v: u16 = if (x % 4) >= 2 { 0x3C00 } else { 0x0000 };
                    let idx = (y * PERIPH_PITCH) / 2 + x * 4;
                    halfs[idx] = v;
                    halfs[idx + 1] = v;
                    halfs[idx + 2] = v;
                    halfs[idx + 3] = 0x3C00;
                }
            }
            up.Unmap(0, None);
            barrier(&list, &periph_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            copy_tex(&periph_out, &up, PW, PW, PERIPH_PITCH as u32, false);
            barrier(&list, &periph_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

            let make_src = |out: &ID3D12Resource| Source {
                color: dummy_color.as_raw(),
                depth: dummy_depth.as_raw(),
                motion: dummy_motion.as_raw(),
                output: out.as_raw(),
                render_w: OUT,
                render_h: OUT,
                output_w: OUT,
                output_h: OUT,
                color_x: 0, color_y: 0, depth_x: 0, depth_y: 0, motion_x: 0, motion_y: 0,
                motion_scale_x: 1.0, motion_scale_y: 1.0,
                low_motion: true, inverted: true,
            };
            assert!(gpu.composite_at(&list, &make_src(&out_slow), [0, 0], CompositeOpts { boundary: false, fast_periph: false }));
            assert!(gpu.composite_at(&list, &make_src(&out_fast), [0, 0], CompositeOpts { boundary: false, fast_periph: true }));

            let rb_slow = make_buf(D3D12_HEAP_TYPE_READBACK, (OUT_PITCH * OUT as usize) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let rb_fast = make_buf(D3D12_HEAP_TYPE_READBACK, (OUT_PITCH * OUT as usize) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            barrier(&list, &out_slow, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(&list, &out_fast, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            copy_tex(&rb_slow, &out_slow, OUT, OUT, OUT_PITCH as u32, true);
            copy_tex(&rb_fast, &out_fast, OUT, OUT, OUT_PITCH as u32, true);

            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            let f16_to_f32 = |h: u16| -> f32 {
                let sign = ((h >> 15) as u32) << 31;
                let exp = ((h >> 10) & 0x1F) as u32;
                let mant = (h & 0x3FF) as u32;
                if exp == 0 { f32::from_bits(sign) } else { f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13)) }
            };
            let read_r = |rb: &ID3D12Resource, x: usize, y: usize| -> f32 {
                let mut ptr: *mut c_void = core::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).unwrap();
                let s = core::slice::from_raw_parts(ptr.cast::<u16>(), (OUT_PITCH * OUT as usize) / 2);
                let v = f16_to_f32(s[(y * OUT_PITCH) / 2 + x * 4]);
                rb.Unmap(0, None);
                v
            };

            // Near fovea (x=35, minEdge=-12.5 > -19.2): both keep Catmull-Rom (~0.203125).
            let near_slow = read_r(&rb_slow, 35, 64);
            let near_fast = read_r(&rb_fast, 35, 64);
            assert!((near_slow - 0.203125).abs() < 0.01, "expected Catmull-Rom near fovea, got {near_slow}");
            assert!((near_fast - near_slow).abs() < 0.005, "fast_periph altered near-fovea pixel: {near_fast} vs {near_slow}");

            // Far periphery (x=11, minEdge=-36.5 < -23.04): slow stays Catmull-Rom (~0.203), fast switches to bilinear (0.25).
            let far_slow = read_r(&rb_slow, 11, 64);
            let far_fast = read_r(&rb_fast, 11, 64);
            assert!((far_slow - 0.203125).abs() < 0.01, "expected Catmull-Rom in far periphery when off, got {far_slow}");
            assert!((far_fast - 0.25).abs() < 0.01, "expected 1-tap bilinear in far periphery when fast_periph=true, got {far_fast}");
        }
    }

    #[test]
    fn direct_periphery_reads_only_its_own_half_and_needs_no_periphery_pass() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const W: u32 = 32; // one eye's render width; the colour is 2W wide (side by side)
        const H: u32 = 32;
        const OUT: u32 = 48; // 1.5x: the Catmull-Rom path
        const PITCH_SRC: u32 = 2 * W * 8;
        const PITCH_OUT: u32 = 2 * OUT * 8;
        const PITCH_C: u32 = 256;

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
            let buf_loc = |r: &ID3D12Resource, fmt: DXGI_FORMAT, w: u32, h: u32, pitch: u32| D3D12_TEXTURE_COPY_LOCATION {
                pResource: core::mem::transmute_copy(r),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            let one: u16 = 0x3C00;

            // The side-by-side colour: the left eye's half red, the right eye's green.
            let src_color = make_tex(2 * W, H, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let src_depth = make_tex(2 * W, H, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let src_motion = make_tex(2 * W, H, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let wide_output = make_tex(2 * OUT, OUT, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let up = make_buf(D3D12_HEAP_TYPE_UPLOAD, (PITCH_SRC * H) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut mapped: *mut c_void = core::ptr::null_mut();
            up.Map(0, None, Some(&mut mapped)).unwrap();
            let px = core::slice::from_raw_parts_mut(mapped.cast::<u16>(), (PITCH_SRC * H) as usize / 2);
            for y in 0..H as usize {
                for x in 0..(2 * W) as usize {
                    let o = y * (PITCH_SRC as usize / 2) + x * 4;
                    px[o..o + 4].copy_from_slice(&if x < W as usize { [one, 0, 0, one] } else { [0, one, 0, one] });
                }
            }
            up.Unmap(0, None);
            list.CopyTextureRegion(&tex_loc(&src_color), 0, 0, 0, &buf_loc(&up, DXGI_FORMAT_R16G16B16A16_FLOAT, 2 * W, H, PITCH_SRC), None);
            barrier(&list, &src_color, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

            // The right eye: a centre in the middle, no periphery pass, the engine's motion format matched.
            let center = Region { x: 16, y: 16, width: 16, height: 16, input_w: 11, input_h: 11, source_x: 11, source_y: 11 };
            let formats = matched_formats(src_color.as_raw(), src_motion.as_raw(), wide_output.as_raw());
            assert_eq!(formats.motion, DXGI_FORMAT_R16G16_FLOAT);
            let gpu = Gpu::default();
            assert!(gpu.initialize_with(&device, center, Region::default(), formats, false));
            assert_eq!(gpu.formats(), formats);
            let (_, [pc, pd, pm, po]) = gpu.prepared(false);
            assert!([pc, pd, pm, po].iter().all(|p| p.is_null()), "no periphery textures without its pass");
            let (_, [cc, cd, cm, co]) = gpu.prepared(true);
            let c_motion = ID3D12Resource::from_raw(cm);
            assert_eq!(c_motion.GetDesc().Format, DXGI_FORMAT_R16G16_FLOAT);
            for p in [cc, cd] {
                drop(ID3D12Resource::from_raw(p));
            }
            let c_out = ID3D12Resource::from_raw(co);

            let src = Source {
                color: src_color.as_raw(),
                depth: src_depth.as_raw(),
                motion: src_motion.as_raw(),
                output: wide_output.as_raw(),
                render_w: W,
                render_h: H,
                output_w: OUT,
                output_h: OUT,
                color_x: W,
                color_y: 0,
                depth_x: W,
                depth_y: 0,
                motion_x: W,
                motion_y: 0,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: false,
            };
            assert!(gpu.prepare_dispatch(&list, &src, Masks::default(), true));
            assert!(!gpu.prepare_dispatch(&list, &src, Masks::default(), false), "no periphery prepare");
            assert!(!gpu.composite_dispatch(&list, &src, Masks::default(), [OUT, 0], false), "no periphery to composite");

            // The centre's output blue.
            let up_c = make_buf(D3D12_HEAP_TYPE_UPLOAD, (PITCH_C * 16) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            up_c.Map(0, None, Some(&mut mapped)).unwrap();
            let c16 = core::slice::from_raw_parts_mut(mapped.cast::<u16>(), (PITCH_C * 16) as usize / 2);
            for y in 0..16usize {
                for x in 0..16usize {
                    let o = y * (PITCH_C as usize / 2) + x * 4;
                    c16[o..o + 4].copy_from_slice(&[0, 0, one, one]);
                }
            }
            up_c.Unmap(0, None);
            barrier(&list, &c_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            list.CopyTextureRegion(&tex_loc(&c_out), 0, 0, 0, &buf_loc(&up_c, DXGI_FORMAT_R16G16B16A16_FLOAT, 16, 16, PITCH_C), None);
            barrier(&list, &c_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            // A jitter pulling the taps toward the seam.
            assert!(gpu.composite_dispatch_direct(&list, &src, Masks::default(), [OUT, 0], false, [-0.45, 0.3]));
            list.ResourceBarrier(&[
                uav_barrier(wide_output.as_raw()),
                transition_barrier(&wide_output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            let rb = make_buf(D3D12_HEAP_TYPE_READBACK, (PITCH_OUT * OUT) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            list.CopyTextureRegion(&buf_loc(&rb, DXGI_FORMAT_R16G16B16A16_FLOAT, 2 * OUT, OUT, PITCH_OUT), 0, 0, 0, &tex_loc(&wide_output), None);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            rb.Map(0, None, Some(&mut mapped)).unwrap();
            let ro = core::slice::from_raw_parts(mapped.cast::<u16>(), (PITCH_OUT * OUT) as usize / 2);
            let at = |x: usize, y: usize| {
                let o = y * (PITCH_OUT as usize / 2) + x * 4;
                [ro[o], ro[o + 1], ro[o + 2], ro[o + 3]]
            };
            let o = OUT as usize;
            for y in 0..o {
                assert_eq!(at(0, y), [0, 0, 0, 0], "the left eye's half untouched");
                // The right eye's border next to the seam: its own green, never the left half's red.
                for x in 0..4 {
                    assert_eq!(at(o + x, y), [0, one, 0, one], "seam bleed at ({x},{y})");
                }
                assert_eq!(at(2 * o - 1, y), [0, one, 0, one], "outer edge at y {y}");
            }
            assert_eq!(at(o + 24, 24), [0, 0, one, one], "the centre's own output");
            rb.Unmap(0, None);
        }
    }

    #[test]
    fn stale_bindings_evict_and_release_old_target_references() {
        let _warp = WARP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else { return };
            let Ok(adapter) = factory.EnumWarpAdapter::<IDXGIAdapter>() else { return };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                return;
            }
            let Some(device) = device else { return };
            let make_tex = |format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS| {
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: 16,
                    Height: 16,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: flags,
                    ..Default::default()
                };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &d,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut r,
                    )
                    .unwrap();
                r.unwrap()
            };
            let refcount = |r: &ID3D12Resource| -> u32 {
                let vtbl = *(r.as_raw() as *const *const usize);
                let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vtbl.add(1));
                let release: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vtbl.add(2));
                let _ = add_ref(r.as_raw());
                release(r.as_raw())
            };

            let gpu = Gpu::default();
            let center = Region { x: 4, y: 4, width: 8, height: 8, source_x: 4, source_y: 4, input_w: 8, input_h: 8 };
            let periph = Region { x: 0, y: 0, width: 8, height: 8, source_x: 0, source_y: 0, input_w: 8, input_h: 8 };
            assert!(gpu.initialize(&device, center, periph));

            let old_c = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let old_d = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let old_m = make_tex(DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let old_o = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let new_c = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let new_d = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let new_m = make_tex(DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
            let new_o = make_tex(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let mk_src = |c: &ID3D12Resource, d: &ID3D12Resource, m: &ID3D12Resource, o: &ID3D12Resource| Source {
                color: c.as_raw(),
                depth: d.as_raw(),
                motion: m.as_raw(),
                output: o.as_raw(),
                render_w: 16,
                render_h: 16,
                output_w: 16,
                output_h: 16,
                color_x: 0,
                color_y: 0,
                depth_x: 0,
                depth_y: 0,
                motion_x: 0,
                motion_y: 0,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: false,
            };
            let old_src = mk_src(&old_c, &old_d, &old_m, &old_o);
            let new_src = mk_src(&new_c, &new_d, &new_m, &new_o);

            assert_eq!(refcount(&old_o), 1);
            assert!(gpu.lock().bind(&old_src, Masks::default()).is_some());
            assert!(refcount(&old_o) > 1, "cached binding should retain old target while active");

            // Simulate settings apply: engine switches permanently to `new_src`.
            // After STALE_BIND_WINDOW + 1 binds of `new_src`, `old_src` must be evicted and its COM ref dropped.
            for _ in 0..=STALE_BIND_WINDOW {
                assert!(gpu.lock().bind(&new_src, Masks::default()).is_some());
            }
            assert_eq!(gpu.lock().bindings.len(), 1);
            assert_eq!(refcount(&old_o), 1, "stale binding leaked COM ref on old output target");
            assert_eq!(refcount(&old_c), 1, "stale binding leaked COM ref on old color target");

            // Explicit clear_bindings() immediately drops even active cached COM refs.
            assert!(refcount(&new_o) > 1);
            gpu.clear_bindings();
            assert_eq!(gpu.lock().bindings.len(), 0);
            assert_eq!(refcount(&new_o), 1, "clear_bindings did not release cached target ref");
        }
    }
}
