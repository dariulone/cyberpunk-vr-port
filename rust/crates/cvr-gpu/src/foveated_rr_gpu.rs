//! Foveated DLSS Ray Reconstruction GPU passes: `PrepareRr` crops the full-resolution centre (1:1 exact texel loads)
//! or downscales the full eye for the periphery across up to 12 RR inputs (Color, Depth, MotionVectors, DiffuseAlbedo,
//! SpecularAlbedo, Normals+packed Roughness, SpecularHitDistance, BiasCurrentColorMask, ColorBeforeParticles,
//! SssGuide, RefractionGuide, ColorAfterParticles), and `CompositeRr` blends the centre's 1:1 RR output over the
//! Catmull-Rom upscaled peripheral RR output into the eye target. Compiled via FXC `cs_5_1` (>8 UAVs in one dispatch).
use core::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use cvr_host::log;
use windows::core::{Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub use crate::foveated_gpu::{CompositeOpts, Region};

const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;
pub const RR_INPUT_COUNT: usize = 12;
const SRV_COUNT: usize = RR_INPUT_COUNT + 2; // 12 inputs + Center + Peripheral
const UAV_COUNT: usize = RR_INPUT_COUNT + 1; // 12 inputs + Output
const HEAP_DESC_COUNT: usize = SRV_COUNT + 2 * UAV_COUNT;

const SHADER: &str = r#"
Texture2D<float4> Color : register(t0);
Texture2D<float> Depth : register(t1);
Texture2D<float4> Motion : register(t2);
Texture2D<float4> DiffuseAlbedo : register(t3);
Texture2D<float4> SpecularAlbedo : register(t4);
Texture2D<float4> Normals : register(t5);
Texture2D<float> SpecHitDist : register(t6);
Texture2D<float> BiasMask : register(t7);
Texture2D<float4> ColorPrePart : register(t8);
Texture2D<float4> SssGuide : register(t9);
Texture2D<float4> RefractionGuide : register(t10);
Texture2D<float4> ColorPostPart : register(t11);
Texture2D<float4> Center : register(t12);
Texture2D<float4> Peripheral : register(t13);

RWTexture2D<float4> ColorOut : register(u0);
RWTexture2D<float> DepthOut : register(u1);
RWTexture2D<float4> MotionOut : register(u2);
RWTexture2D<float4> DiffuseAlbedoOut : register(u3);
RWTexture2D<float4> SpecularAlbedoOut : register(u4);
RWTexture2D<float4> NormalsOut : register(u5);
RWTexture2D<float> SpecHitDistOut : register(u6);
RWTexture2D<float> BiasMaskOut : register(u7);
RWTexture2D<float4> ColorPrePartOut : register(u8);
RWTexture2D<float4> SssGuideOut : register(u9);
RWTexture2D<float4> RefractionGuideOut : register(u10);
RWTexture2D<float4> ColorPostPartOut : register(u11);
RWTexture2D<float4> Output : register(u12);

SamplerState LinearClamp : register(s0);

cbuffer Constants : register(b0) {
    float4 sourceRect;   // crop origin & span in render pixels
    uint4 dimensions;    // prepared input w/h, original render w/h
    uint4 bases0;        // color.xy, depth.xy
    uint4 bases1;        // motion.xy, diffAlbedo.xy
    uint4 bases2;        // specAlbedo.xy, normals.xy
    uint4 bases3;        // hitDist.xy, biasMask.xy
    uint4 bases4;        // colorPrePart.xy, sssGuide.xy
    uint4 bases5;        // refractionGuide.xy, colorPostPart.xy
    float2 pixelScale;
    float2 cropShift;
    uint4 flags;         // low-res motion, inverted depth, original output w/h
    uint4 region;        // composite output x/y/w/h
    uint4 extra;         // presentMask, reserved...
}

float4 SampleBox(Texture2D<float4> tex, uint2 base, float2 pixel, float2 step, float2 minP, float2 maxP) {
    uint w, h;
    tex.GetDimensions(w, h);
    const float2 inv = 1.0 / float2(max(w, 1u), max(h, 1u));
    if (any(step > 2.01)) {
        const float2 off = max(float2(0.0, 0.0), (step - 1.0) / 3.0);
        const float2 p0 = clamp(pixel - off, minP, maxP);
        const float2 p1 = clamp(pixel + off, minP, maxP);
        return 0.25 * (
            tex.SampleLevel(LinearClamp, (float2(base) + float2(p0.x, p0.y)) * inv, 0) +
            tex.SampleLevel(LinearClamp, (float2(base) + float2(p1.x, p0.y)) * inv, 0) +
            tex.SampleLevel(LinearClamp, (float2(base) + float2(p0.x, p1.y)) * inv, 0) +
            tex.SampleLevel(LinearClamp, (float2(base) + float2(p1.x, p1.y)) * inv, 0)
        );
    }
    const float2 clamped = clamp(pixel, minP, maxP);
    return tex.SampleLevel(LinearClamp, (float2(base) + clamped) * inv, 0);
}

[numthreads(8,8,1)]
void PrepareRr(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= dimensions.xy)) return;
    const float2 step = sourceRect.zw / float2(dimensions.xy);
    const uint mask = extra.x;

    if (all(step <= 1.001)) {
        // 1:1 exact foveal center crop: zero bilinear softening across all active RR inputs.
        const int2 p = clamp(int2(sourceRect.xy) + int2(id.xy), int2(0, 0), int2(dimensions.zw) - 1);
        ColorOut[id.xy] = Color.Load(int3(int2(bases0.xy) + p, 0));
        DepthOut[id.xy] = Depth.Load(int3(int2(bases0.zw) + p, 0));
        const float2 mpos = (float2(p) + 0.5) / float2(dimensions.zw) * (flags.x ? float2(dimensions.zw) : float2(flags.zw));
        float4 mv = Motion.Load(int3(int2(bases1.xy) + int2(mpos), 0));
        mv.xy = mv.xy * pixelScale + cropShift;
        MotionOut[id.xy] = mv;
        if (mask & (1u << 3))  DiffuseAlbedoOut[id.xy]   = DiffuseAlbedo.Load(int3(int2(bases1.zw) + p, 0));
        if (mask & (1u << 4))  SpecularAlbedoOut[id.xy]  = SpecularAlbedo.Load(int3(int2(bases2.xy) + p, 0));
        if (mask & (1u << 5))  NormalsOut[id.xy]         = Normals.Load(int3(int2(bases2.zw) + p, 0));
        if (mask & (1u << 6))  SpecHitDistOut[id.xy]     = SpecHitDist.Load(int3(int2(bases3.xy) + p, 0));
        if (mask & (1u << 7))  BiasMaskOut[id.xy]        = BiasMask.Load(int3(int2(bases3.zw) + p, 0));
        if (mask & (1u << 8))  ColorPrePartOut[id.xy]    = ColorPrePart.Load(int3(int2(bases4.xy) + p, 0));
        if (mask & (1u << 9))  SssGuideOut[id.xy]        = SssGuide.Load(int3(int2(bases4.zw) + p, 0));
        if (mask & (1u << 10)) RefractionGuideOut[id.xy] = RefractionGuide.Load(int3(int2(bases5.xy) + p, 0));
        if (mask & (1u << 11)) ColorPostPartOut[id.xy]   = ColorPostPart.Load(int3(int2(bases5.zw) + p, 0));
        return;
    }

    // Peripheral downscale: energy-conserving box filter on radiance/albedo/guides, surface-consistent
    // closest-depth selection on Depth/Motion/Normals/HitDistance, conservative max on BiasMask.
    const float2 uv = (float2(id.xy) + 0.5) / float2(dimensions.xy);
    const float2 pixel = sourceRect.xy + uv * sourceRect.zw;
    const float2 minP = sourceRect.xy + 0.5;
    const float2 maxP = sourceRect.xy + sourceRect.zw - 0.5;

    ColorOut[id.xy] = SampleBox(Color, bases0.xy, pixel, step, minP, maxP);
    if (mask & (1u << 3))  DiffuseAlbedoOut[id.xy]   = SampleBox(DiffuseAlbedo, bases1.zw, pixel, step, minP, maxP);
    if (mask & (1u << 4))  SpecularAlbedoOut[id.xy]  = SampleBox(SpecularAlbedo, bases2.xy, pixel, step, minP, maxP);
    if (mask & (1u << 8))  ColorPrePartOut[id.xy]    = SampleBox(ColorPrePart, bases4.xy, pixel, step, minP, maxP);
    if (mask & (1u << 9))  SssGuideOut[id.xy]        = SampleBox(SssGuide, bases4.zw, pixel, step, minP, maxP);
    if (mask & (1u << 10)) RefractionGuideOut[id.xy] = SampleBox(RefractionGuide, bases5.xy, pixel, step, minP, maxP);
    if (mask & (1u << 11)) ColorPostPartOut[id.xy]   = SampleBox(ColorPostPart, bases5.zw, pixel, step, minP, maxP);

    const bool wide = any(step > 2.01);
    const float2 d0 = wide ? (pixel - step / 3.0) : (pixel - 0.5);
    const float2 dStep = wide ? (step * (2.0 / 3.0)) : float2(1.0, 1.0);
    int2 p = clamp(int2(floor(d0)), int2(0, 0), int2(dimensions.zw) - 1);
    float depth = Depth.Load(int3(int2(bases0.zw) + p, 0));
    float bmax = (mask & (1u << 7)) ? BiasMask.Load(int3(int2(bases3.zw) + p, 0)) : 0.0;
    [unroll] for (int y = 0; y < 2; ++y) {
        [unroll] for (int x = 0; x < 2; ++x) {
            if (x == 0 && y == 0) continue;
            int2 q = clamp(int2(floor(d0 + float2(x, y) * dStep)), int2(0, 0), int2(dimensions.zw) - 1);
            float d = Depth.Load(int3(int2(bases0.zw) + q, 0));
            if (flags.y ? d > depth : d < depth) {
                depth = d;
                p = q;
            }
            if (mask & (1u << 7)) {
                bmax = max(bmax, BiasMask.Load(int3(int2(bases3.zw) + q, 0)));
            }
        }
    }
    if (wide) {
        int2 q = clamp(int2(floor(pixel)), int2(0, 0), int2(dimensions.zw) - 1);
        float d = Depth.Load(int3(int2(bases0.zw) + q, 0));
        if (flags.y ? d > depth : d < depth) {
            depth = d;
            p = q;
        }
        if (mask & (1u << 7)) {
            bmax = max(bmax, BiasMask.Load(int3(int2(bases3.zw) + q, 0)));
        }
    }

    DepthOut[id.xy] = depth;
    const float2 mpos = (float2(p) + 0.5) / float2(dimensions.zw) * (flags.x ? float2(dimensions.zw) : float2(flags.zw));
    float4 mv = Motion.Load(int3(int2(bases1.xy) + int2(mpos), 0));
    mv.xy = mv.xy * pixelScale + cropShift;
    MotionOut[id.xy] = mv;
    if (mask & (1u << 5)) NormalsOut[id.xy]     = Normals.Load(int3(int2(bases2.zw) + p, 0));
    if (mask & (1u << 6)) SpecHitDistOut[id.xy] = SpecHitDist.Load(int3(int2(bases3.xy) + p, 0));
    if (mask & (1u << 7)) BiasMaskOut[id.xy]    = bmax;
}

float4 Upscaled(float2 uv) {
    uint pw, ph;
    Peripheral.GetDimensions(pw, ph);
    const float2 size = float2(pw, ph);
    const float2 position = uv * size;
    const float2 p1 = floor(position - 0.5) + 0.5;
    const float2 f = position - p1;
    const float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    const float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    const float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    const float2 w3 = f * f * (-0.5 + 0.5 * f);
    const float2 w12 = w1 + w2;
    const float2 t0 = (p1 - 1.0) / size;
    const float2 t12 = (p1 + w2 / w12) / size;
    const float2 t3 = (p1 + 2.0) / size;
    // 5-tap cross Catmull-Rom (omits the 4 tiny corner taps, normalized for exact unity DC gain).
    const float k0 = w12.x * w0.y;
    const float k1 = w0.x * w12.y;
    const float k2 = w12.x * w12.y;
    const float k3 = w3.x * w12.y;
    const float k4 = w12.x * w3.y;
    float4 c = Peripheral.SampleLevel(LinearClamp, float2(t12.x, t0.y), 0) * k0;
    c += Peripheral.SampleLevel(LinearClamp, float2(t0.x, t12.y), 0) * k1;
    c += Peripheral.SampleLevel(LinearClamp, float2(t12.x, t12.y), 0) * k2;
    c += Peripheral.SampleLevel(LinearClamp, float2(t3.x, t12.y), 0) * k3;
    c += Peripheral.SampleLevel(LinearClamp, float2(t12.x, t3.y), 0) * k4;
    c /= (k0 + k1 + k2 + k3 + k4);
    const int2 q = int2(p1 - 0.5);
    const int2 last = int2(pw, ph) - 1;
    const float4 a = Peripheral.Load(int3(clamp(q, int2(0, 0), last), 0));
    const float4 b = Peripheral.Load(int3(clamp(q + int2(1, 0), int2(0, 0), last), 0));
    const float4 d = Peripheral.Load(int3(clamp(q + int2(0, 1), int2(0, 0), last), 0));
    const float4 e = Peripheral.Load(int3(clamp(q + int2(1, 1), int2(0, 0), last), 0));
    return clamp(c, min(min(a, b), min(d, e)), max(max(a, b), max(d, e)));
}

[numthreads(8,8,1)]
void CompositeRr(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= dimensions.zw)) return;
    const float2 local = float2(id.xy) + 0.5 - float2(region.xy);
    const float2 rawEdge = min(local, float2(region.zw) - local);
    // Skip feathering on any edge that sits on the eye's output boundary (e.g. nasal edge on asymmetric FOV).
    const float left = region.x == 0u ? 1e9 : local.x;
    const float right = (region.x + region.z >= dimensions.z) ? 1e9 : (float(region.z) - local.x);
    const float top = region.y == 0u ? 1e9 : local.y;
    const float bottom = (region.y + region.w >= dimensions.w) ? 1e9 : (float(region.w) - local.y);
    const float minEdge = min(min(left, right), min(top, bottom));
    const float blend = saturate(minEdge / max(1.0, 0.04 * min(region.z, region.w)));
    const int2 texel = clamp(int2(id.xy) - int2(region.xy), int2(0, 0), int2(region.zw) - 1);
    float4 value;
    [branch] if (blend >= 1.0) {
        value = Center.Load(int3(texel, 0));
    } else {
        const float2 uv = (float2(id.xy) + 0.5) / float2(dimensions.zw);
        const float minDim = float(min(dimensions.z, dimensions.w));
        const float farMargin = 0.15 * minDim;
        const float farBand = 0.03 * minDim;
        [branch] if (flags.y != 0u && minEdge < -(farMargin + farBand)) {
            value = Peripheral.SampleLevel(LinearClamp, uv, 0);
        } else {
            value = Upscaled(uv);
            if (flags.y != 0u && minEdge < -farMargin) {
                const float t = saturate((-minEdge - farMargin) / max(1.0, farBand));
                value = lerp(value, Peripheral.SampleLevel(LinearClamp, uv, 0), t);
            }
        }
        if (blend > 0.0) value = lerp(value, Center.Load(int3(texel, 0)), blend);
    }
    if (flags.x && all(rawEdge >= 0) && min(rawEdge.x, rawEdge.y) < 3) value = float4(1, 0, 0, 1);
    Output[id.xy + bases0.xy] = value;
}
"#;

/// Input bundle passed from `foveated_rr.rs` into `RrGpu::prepare` / `composite`.
#[derive(Clone, Copy)]
pub struct RrSource {
    /// Order: 0=Color, 1=Depth, 2=Motion, 3=DiffuseAlbedo, 4=SpecularAlbedo,
    ///        5=Normals, 6=SpecHitDist, 7=BiasMask, 8=ColorBeforeParticles,
    ///        9=SssGuide, 10=RefractionGuide, 11=ColorAfterParticles.
    pub inputs: [*mut c_void; RR_INPUT_COUNT],
    pub sub_xy: [[u32; 2]; RR_INPUT_COUNT],
    pub output: *mut c_void,
    pub render_w: u32,
    pub render_h: u32,
    pub output_w: u32,
    pub output_h: u32,
    pub motion_scale_x: f32,
    pub motion_scale_y: f32,
    pub low_motion: bool,
    pub inverted: bool,
}

#[repr(C)]
#[derive(Default)]
struct Constants {
    rect: [f32; 4],
    dimensions: [u32; 4],
    bases0: [u32; 4],
    bases1: [u32; 4],
    bases2: [u32; 4],
    bases3: [u32; 4],
    bases4: [u32; 4],
    bases5: [u32; 4],
    pixel_scale: [f32; 2],
    crop_shift: [f32; 2],
    flags: [u32; 4],
    region: [u32; 4],
    extra: [u32; 4],
}
const _: () = assert!(core::mem::size_of::<Constants>() == 192);

fn srv_format(f: DXGI_FORMAT, is_depth: bool) -> DXGI_FORMAT {
    match f {
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM => DXGI_FORMAT_R16_UNORM,
        // R16_TYPELESS is UNORM for hardware depth (slot 1) and FP16 for non-depth guides like SpecularHitDistance.
        DXGI_FORMAT_R16_TYPELESS => {
            if is_depth {
                DXGI_FORMAT_R16_UNORM
            } else {
                DXGI_FORMAT_R16_FLOAT
            }
        }
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R8G8_TYPELESS => DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R8_TYPELESS => DXGI_FORMAT_R8_UNORM,
        other => other,
    }
}

/// True when `f` resolves to a float/unorm/snorm SRV format safe to sample with `Texture2D<float*>` + `LinearClamp`.
/// Rejects integer (`_UINT`/`_SINT`) and unknown formats so unsupported guides fall back cleanly to native RR.
pub fn valid_input_format(f: DXGI_FORMAT, is_depth: bool) -> bool {
    matches!(
        srv_format(f, is_depth),
        DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32_FLOAT
            | DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R32_FLOAT
            | DXGI_FORMAT_R16_FLOAT
            | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
            | DXGI_FORMAT_R24_UNORM_X8_TYPELESS
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            | DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8_UNORM
            | DXGI_FORMAT_R16_UNORM
            | DXGI_FORMAT_R8G8_UNORM
            | DXGI_FORMAT_R16G16_UNORM
            | DXGI_FORMAT_R8G8B8A8_SNORM
            | DXGI_FORMAT_R16G16B16A16_SNORM
    )
}

/// Resolves a D3D12 resource format to a valid typed UAV view format, rejecting `_SRGB` and non-UAV-writable formats.
pub fn uav_view_format(f: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    if matches!(f, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB) {
        return None;
    }
    let v = srv_format(f, false);
    matches!(
        v,
        DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32_FLOAT
            | DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R32_FLOAT
            | DXGI_FORMAT_R16_FLOAT
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8_UNORM
            | DXGI_FORMAT_R16_UNORM
            | DXGI_FORMAT_R8G8_UNORM
            | DXGI_FORMAT_R16G16_UNORM
            | DXGI_FORMAT_R8G8B8A8_SNORM
            | DXGI_FORMAT_R16G16B16A16_SNORM
    )
    .then_some(v)
}

/// Maps any RR input/output DXGI format to a typed UAV-capable format for private textures, preserving bit layout when supported.
pub fn uav_format_for_slot(f: DXGI_FORMAT, is_depth: bool, fallback: DXGI_FORMAT) -> DXGI_FORMAT {
    let v = srv_format(f, is_depth);
    match v {
        DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R32_FLOAT
        | DXGI_FORMAT_R16_FLOAT
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R10G10B10A2_UNORM
        | DXGI_FORMAT_R8_UNORM
        | DXGI_FORMAT_R16_UNORM
        | DXGI_FORMAT_R8G8_UNORM
        | DXGI_FORMAT_R16G16_UNORM
        | DXGI_FORMAT_R8G8B8A8_SNORM
        | DXGI_FORMAT_R16G16B16A16_SNORM => v,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_B8G8R8A8_UNORM => DXGI_FORMAT_R8G8B8A8_UNORM,
        _ => fallback,
    }
}

pub fn uav_format(f: DXGI_FORMAT, fallback: DXGI_FORMAT) -> DXGI_FORMAT {
    uav_format_for_slot(f, false, fallback)
}

/// True when `device` supports typed UAV stores from a compute shader for `format`.
fn typed_store(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: live device and stack query struct.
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

fn pick_uav_format(device: &ID3D12Device, f: DXGI_FORMAT, default: DXGI_FORMAT) -> DXGI_FORMAT {
    let chosen = uav_format(f, default);
    if typed_store(device, chosen) {
        chosen
    } else if typed_store(device, default) {
        default
    } else {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    }
}

const DEFAULT_FORMATS: [DXGI_FORMAT; RR_INPUT_COUNT] = [
    DXGI_FORMAT_R11G11B10_FLOAT,      // 0: Color
    DXGI_FORMAT_R32_FLOAT,            // 1: Depth
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 2: MotionVectors
    DXGI_FORMAT_R8G8B8A8_UNORM,       // 3: DiffuseAlbedo
    DXGI_FORMAT_R8G8B8A8_UNORM,       // 4: SpecularAlbedo
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 5: Normals (+ packed Roughness)
    DXGI_FORMAT_R32_FLOAT,            // 6: SpecularHitDistance
    DXGI_FORMAT_R8_UNORM,             // 7: BiasCurrentColorMask
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 8: ColorBeforeParticles
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 9: SssGuide
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 10: RefractionGuide
    DXGI_FORMAT_R16G16B16A16_FLOAT,   // 11: ColorAfterParticles
];

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: same pointer without AddRef; ManuallyDrop never releases it.
                pResource: unsafe { core::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

#[cfg(test)]
fn barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    let b = transition(resource, before, after);
    // SAFETY: live recording list.
    unsafe { list.ResourceBarrier(&[b]) };
}

fn texture(device: &ID3D12Device, w: u32, h: u32, format: DXGI_FORMAT, initial: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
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
    // SAFETY: live device; stack descriptions.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, initial, None, &mut r) }.ok()?;
    r
}

fn hlsl(entry: &core::ffi::CStr) -> Option<ID3DBlob> {
    let (mut code, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: NUL-terminated entry and cs_5_1 target.
    let hr = unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr() as *const u8),
            PCSTR(c"cs_5_1".as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut error),
        )
    };
    if hr.is_err() {
        let text = match &error {
            Some(e) => unsafe {
                let ptr = e.GetBufferPointer();
                let len = e.GetBufferSize();
                if !ptr.is_null() && len > 0 {
                    let bytes = core::slice::from_raw_parts(ptr as *const u8, len);
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    String::from_utf8_lossy(&bytes[..end]).into_owned()
                } else {
                    "compile failed".to_string()
                }
            },
            None => "compile failed".to_string(),
        };
        log!("[foveated-rr] {}: {}\n", entry.to_string_lossy(), text);
        return None;
    }
    code
}

fn hlsl_bytes(entry: &core::ffi::CStr) -> Option<Vec<u8>> {
    let blob = hlsl(entry)?;
    // SAFETY: valid D3DCompile output blob.
    Some(unsafe { core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) }.to_vec())
}

/// Cached FXC bytecode for `PrepareRr` and `CompositeRr` (uses `foveated_gpu::COMPILE_LOCK` so SR and RR never race inside `D3DCompile`).
static PREPARE_DXBC: OnceLock<Vec<u8>> = OnceLock::new();
static COMPOSITE_DXBC: OnceLock<Vec<u8>> = OnceLock::new();

fn cached_bytecode(entry: &core::ffi::CStr) -> Option<&'static [u8]> {
    let slot = if entry == c"PrepareRr" {
        &PREPARE_DXBC
    } else if entry == c"CompositeRr" {
        &COMPOSITE_DXBC
    } else {
        return None;
    };
    if let Some(cached) = slot.get() {
        return Some(cached.as_slice());
    }
    let _guard = crate::foveated_gpu::COMPILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(cached) = slot.get() {
        return Some(cached.as_slice());
    }
    let bytes = hlsl_bytes(entry)?;
    if bytes.is_empty() {
        return None;
    }
    let _ = slot.set(bytes);
    slot.get().map(Vec::as_slice)
}

fn compile(device: &ID3D12Device, root: &ID3D12RootSignature, entry: &core::ffi::CStr) -> Option<ID3D12PipelineState> {
    let bytes = cached_bytecode(entry)?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: same pointer without AddRef; ManuallyDrop field.
        pRootSignature: unsafe { core::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr() as *const c_void,
            BytecodeLength: bytes.len(),
        },
        ..Default::default()
    };
    // SAFETY: live device and stack desc.
    unsafe { device.CreateComputePipelineState(&desc) }.ok()
}

#[derive(Default)]
struct PreparedRr {
    region: Region,
    inputs: [Option<ID3D12Resource>; RR_INPUT_COUNT],
    output: Option<ID3D12Resource>,
}

/// Evict cached RR descriptor-heap bindings (which hold strong COM references to up to 13 engine targets each)
/// once unused for this many `bind()` calls (~24 frames), so video/gamma target rebuilds never pin old VRAM.
const STALE_BIND_WINDOW: u64 = 48;

struct Binding {
    sources: [Option<ID3D12Resource>; RR_INPUT_COUNT + 1],
    heap: ID3D12DescriptorHeap,
    last_used: u64,
}

#[derive(Default)]
struct State {
    device: Option<ID3D12Device>,
    root: Option<ID3D12RootSignature>,
    prepare: Option<ID3D12PipelineState>,
    composite: Option<ID3D12PipelineState>,
    dummy_rgba: Option<ID3D12Resource>,
    dummy_r32: Option<ID3D12Resource>,
    dummy_uav_rgba: Option<ID3D12Resource>,
    dummy_uav_r32: Option<ID3D12Resource>,
    bindings: Vec<Binding>,
    bind_seq: u64,
    stride: u32,
    center: PreparedRr,
    periphery: PreparedRr,
    center_shift: [f32; 2],
    input_formats: [DXGI_FORMAT; RR_INPUT_COUNT],
    output_format: DXGI_FORMAT,
}
// SAFETY: free-threaded D3D12 objects under mutex.
unsafe impl Send for State {}

#[derive(Default)]
pub struct RrGpu {
    state: Mutex<State>,
}

fn borrowed(p: &*mut c_void) -> Option<&ID3D12Resource> {
    // SAFETY: caller's ID3D12Resource or null.
    unsafe { ID3D12Resource::from_raw_borrowed(p) }
}
fn raw(r: &Option<ID3D12Resource>) -> *mut c_void {
    r.as_ref().map_or(core::ptr::null_mut(), Interface::as_raw)
}

impl State {
    fn bind(&mut self, s: &RrSource) -> Option<usize> {
        let mut wanted = [core::ptr::null_mut(); RR_INPUT_COUNT + 1];
        wanted[..RR_INPUT_COUNT].copy_from_slice(&s.inputs);
        wanted[RR_INPUT_COUNT] = s.output;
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
        // SRV_COUNT SRVs + UAV_COUNT center UAVs + UAV_COUNT periphery UAVs.
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: HEAP_DESC_COUNT as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).ok()?;
            let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let make_srv = |tex: &ID3D12Resource, is_depth: bool, slot: D3D12_CPU_DESCRIPTOR_HANDLE| {
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: srv_format(tex.GetDesc().Format, is_depth),
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(tex, Some(&srv), slot);
            };
            // t0..t11: RR inputs (optional null slots bind 1x1 dummy).
            for i in 0..RR_INPUT_COUNT {
                let tex = match borrowed(&s.inputs[i]) {
                    Some(t) => t,
                    None if i >= 3 => {
                        if matches!(i, 6 | 7) {
                            self.dummy_r32.as_ref()?
                        } else {
                            self.dummy_rgba.as_ref()?
                        }
                    }
                    None => return None,
                };
                make_srv(tex, i == 1, cpu);
                cpu.ptr += self.stride as usize;
            }
            // t12..t13: center & periphery private outputs.
            make_srv(self.center.output.as_ref()?, false, cpu);
            cpu.ptr += self.stride as usize;
            make_srv(self.periphery.output.as_ref()?, false, cpu);
            cpu.ptr += self.stride as usize;

            let game_out = borrowed(&s.output)?;
            let game_out_uav_fmt = uav_view_format(game_out.GetDesc().Format)?;
            if !typed_store(&device, game_out_uav_fmt) {
                return None;
            }
            for pass in [&self.center, &self.periphery] {
                for i in 0..RR_INPUT_COUNT {
                    let tex = match &pass.inputs[i] {
                        Some(t) => t,
                        None if i >= 3 => {
                            if matches!(i, 6 | 7) {
                                self.dummy_uav_r32.as_ref()?
                            } else {
                                self.dummy_uav_rgba.as_ref()?
                            }
                        }
                        None => return None,
                    };
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: uav_view_format(tex.GetDesc().Format)?,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    device.CreateUnorderedAccessView(tex, None, Some(&uav), cpu);
                    cpu.ptr += self.stride as usize;
                }
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: game_out_uav_fmt,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                device.CreateUnorderedAccessView(game_out, None, Some(&uav), cpu);
                cpu.ptr += self.stride as usize;
            }
            if self.bindings.len() >= 32 {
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

impl RrGpu {
    /// Drops cached descriptor-heap bindings and their strong references to engine render targets
    /// (in-flight GPU lists retain their own references via `command_resources::keep`).
    pub fn clear_bindings(&self) {
        self.lock().bindings.clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn initialize(
        &self,
        device: &ID3D12Device,
        center: Region,
        periphery: Region,
        input_formats: [DXGI_FORMAT; RR_INPUT_COUNT],
        output_format: DXGI_FORMAT,
    ) -> bool {
        let mut s = self.lock();
        s.device = Some(device.clone());
        s.center.region = center;
        s.periphery.region = periphery;
        s.center_shift = [0.0; 2];
        s.bindings.clear();
        s.stride = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        for i in 0..RR_INPUT_COUNT {
            s.input_formats[i] = if i >= 3 && input_formats[i] == DXGI_FORMAT(0) {
                DXGI_FORMAT(0)
            } else {
                pick_uav_format(device, input_formats[i], DEFAULT_FORMATS[i])
            };
        }
        s.output_format = pick_uav_format(device, output_format, DXGI_FORMAT_R16G16B16A16_FLOAT);

        s.dummy_rgba = texture(device, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        s.dummy_r32 = texture(device, 1, 1, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        s.dummy_uav_rgba = texture(device, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        s.dummy_uav_r32 = texture(device, 1, 1, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        if s.dummy_rgba.is_none()
            || s.dummy_r32.is_none()
            || s.dummy_uav_rgba.is_none()
            || s.dummy_uav_r32.is_none()
        {
            return false;
        }
        let fmts = s.input_formats;
        let out_fmt = s.output_format;
        for central in [true, false] {
            let pass = if central { &mut s.center } else { &mut s.periphery };
            let r = pass.region;
            for i in 0..RR_INPUT_COUNT {
                if fmts[i] == DXGI_FORMAT(0) {
                    pass.inputs[i] = None;
                    continue;
                }
                pass.inputs[i] = texture(device, r.input_w, r.input_h, fmts[i], D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                if pass.inputs[i].is_none() {
                    return false;
                }
            }
            pass.output = texture(device, r.width, r.height, out_fmt, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            if pass.output.is_none() {
                return false;
            }
        }

        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRV_COUNT as u32,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAV_COUNT as u32,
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
        s.prepare = compile(device, &root, c"PrepareRr");
        if s.prepare.is_none() {
            return false;
        }
        s.composite = compile(device, &root, c"CompositeRr");
        s.composite.is_some()
    }

    #[cfg(test)]
    pub fn prepare(&self, list: &ID3D12GraphicsCommandList, src: &RrSource, central: bool) -> bool {
        let mut s = self.lock();
        let Some(index) = s.bind(src) else { return false };
        let (Some(root), Some(prepare)) = (s.root.clone(), s.prepare.clone()) else {
            return false;
        };
        let heap = s.bindings[index].heap.clone();
        let pass = if central { &s.center } else { &s.periphery };
        let r = pass.region;
        let mut keep = [core::ptr::null_mut(); 34];
        let mut n = 0usize;
        let mut push_keep = |ptr: *mut c_void| {
            if !ptr.is_null() {
                keep[n] = ptr;
                n += 1;
            }
        };
        push_keep(heap.as_raw());
        push_keep(root.as_raw());
        push_keep(prepare.as_raw());
        push_keep(src.output);
        push_keep(raw(&s.dummy_rgba));
        push_keep(raw(&s.dummy_r32));
        push_keep(raw(&s.dummy_uav_rgba));
        push_keep(raw(&s.dummy_uav_r32));
        for &p in &src.inputs {
            push_keep(p);
        }
        for t in pass.inputs.iter().flatten() {
            push_keep(t.as_raw());
        }
        push_keep(raw(&pass.output));
        if !crate::command_resources::keep(list, &keep[..n]) {
            return false;
        }

        let mut present_mask = 0u32;
        for i in 0..RR_INPUT_COUNT {
            if !src.inputs[i].is_null() {
                present_mask |= 1u32 << i;
            }
        }
        let rect = if central {
            [r.source_x as f32, r.source_y as f32, r.input_w as f32, r.input_h as f32]
        } else {
            [0.0, 0.0, src.render_w as f32, src.render_h as f32]
        };
        let motion_w = if src.low_motion { rect[2] } else if central { r.width as f32 } else { src.output_w as f32 };
        let motion_h = if src.low_motion { rect[3] } else if central { r.height as f32 } else { src.output_h as f32 };
        let data = Constants {
            rect,
            dimensions: [r.input_w, r.input_h, src.render_w, src.render_h],
            bases0: [src.sub_xy[0][0], src.sub_xy[0][1], src.sub_xy[1][0], src.sub_xy[1][1]],
            bases1: [src.sub_xy[2][0], src.sub_xy[2][1], src.sub_xy[3][0], src.sub_xy[3][1]],
            bases2: [src.sub_xy[4][0], src.sub_xy[4][1], src.sub_xy[5][0], src.sub_xy[5][1]],
            bases3: [src.sub_xy[6][0], src.sub_xy[6][1], src.sub_xy[7][0], src.sub_xy[7][1]],
            bases4: [src.sub_xy[8][0], src.sub_xy[8][1], src.sub_xy[9][0], src.sub_xy[9][1]],
            bases5: [src.sub_xy[10][0], src.sub_xy[10][1], src.sub_xy[11][0], src.sub_xy[11][1]],
            pixel_scale: [src.motion_scale_x * r.input_w as f32 / motion_w, src.motion_scale_y * r.input_h as f32 / motion_h],
            crop_shift: if central { s.center_shift } else { [0.0; 2] },
            flags: [src.low_motion as u32, src.inverted as u32, src.output_w, src.output_h],
            region: [0; 4],
            extra: [present_mask, 0, 0, 0],
        };
        unsafe {
            let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&prepare);
            list.SetComputeRootDescriptorTable(0, gpu);
            gpu.ptr += (if central { SRV_COUNT } else { SRV_COUNT + UAV_COUNT }) as u64 * s.stride as u64;
            list.SetComputeRootDescriptorTable(1, gpu);
            list.SetComputeRoot32BitConstants(2, (core::mem::size_of::<Constants>() / 4) as u32, &data as *const Constants as *const c_void, 0);
            list.Dispatch(r.input_w.div_ceil(8), r.input_h.div_ceil(8), 1);
        }
        let pass = if central { &s.center } else { &s.periphery };
        let mut barriers = [const { unsafe { core::mem::zeroed::<D3D12_RESOURCE_BARRIER>() } }; RR_INPUT_COUNT];
        let mut nb = 0usize;
        for t in pass.inputs.iter().flatten() {
            barriers[nb] = transition(t, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            nb += 1;
        }
        if nb > 0 {
            // SAFETY: live recording list and retained private pass inputs.
            unsafe { list.ResourceBarrier(&barriers[..nb]) };
        }
        true
    }

    /// Dispatches both periphery and center `PrepareRr` passes back-to-back under one root/PSO/heap bind and
    /// transitions all prepared private inputs in a single batched `ResourceBarrier` call.
    pub fn prepare_both(&self, list: &ID3D12GraphicsCommandList, src: &RrSource) -> bool {
        let mut s = self.lock();
        let Some(index) = s.bind(src) else { return false };
        let (Some(root), Some(prepare)) = (s.root.clone(), s.prepare.clone()) else {
            return false;
        };
        let heap = s.bindings[index].heap.clone();
        let mut keep = [core::ptr::null_mut(); 52];
        let mut n = 0usize;
        let mut push_keep = |ptr: *mut c_void| {
            if !ptr.is_null() {
                keep[n] = ptr;
                n += 1;
            }
        };
        push_keep(heap.as_raw());
        push_keep(root.as_raw());
        push_keep(prepare.as_raw());
        push_keep(raw(&s.dummy_rgba));
        push_keep(raw(&s.dummy_r32));
        push_keep(raw(&s.dummy_uav_rgba));
        push_keep(raw(&s.dummy_uav_r32));
        push_keep(src.output);
        push_keep(raw(&s.center.output));
        push_keep(raw(&s.periphery.output));
        for &p in &src.inputs {
            push_keep(p);
        }
        for pass in [&s.periphery, &s.center] {
            for t in pass.inputs.iter().flatten() {
                push_keep(t.as_raw());
            }
        }
        if !crate::command_resources::keep(list, &keep[..n]) {
            return false;
        }

        let mut present_mask = 0u32;
        for i in 0..RR_INPUT_COUNT {
            if !src.inputs[i].is_null() {
                present_mask |= 1u32 << i;
            }
        }
        let bases0 = [src.sub_xy[0][0], src.sub_xy[0][1], src.sub_xy[1][0], src.sub_xy[1][1]];
        let bases1 = [src.sub_xy[2][0], src.sub_xy[2][1], src.sub_xy[3][0], src.sub_xy[3][1]];
        let bases2 = [src.sub_xy[4][0], src.sub_xy[4][1], src.sub_xy[5][0], src.sub_xy[5][1]];
        let bases3 = [src.sub_xy[6][0], src.sub_xy[6][1], src.sub_xy[7][0], src.sub_xy[7][1]];
        let bases4 = [src.sub_xy[8][0], src.sub_xy[8][1], src.sub_xy[9][0], src.sub_xy[9][1]];
        let bases5 = [src.sub_xy[10][0], src.sub_xy[10][1], src.sub_xy[11][0], src.sub_xy[11][1]];
        unsafe {
            let base_gpu = heap.GetGPUDescriptorHandleForHeapStart();
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&prepare);
            list.SetComputeRootDescriptorTable(0, base_gpu);
            for central in [false, true] {
                let pass = if central { &s.center } else { &s.periphery };
                let r = pass.region;
                let rect = if central {
                    [r.source_x as f32, r.source_y as f32, r.input_w as f32, r.input_h as f32]
                } else {
                    [0.0, 0.0, src.render_w as f32, src.render_h as f32]
                };
                let motion_w = if src.low_motion { rect[2] } else if central { r.width as f32 } else { src.output_w as f32 };
                let motion_h = if src.low_motion { rect[3] } else if central { r.height as f32 } else { src.output_h as f32 };
                let data = Constants {
                    rect,
                    dimensions: [r.input_w, r.input_h, src.render_w, src.render_h],
                    bases0,
                    bases1,
                    bases2,
                    bases3,
                    bases4,
                    bases5,
                    pixel_scale: [src.motion_scale_x * r.input_w as f32 / motion_w, src.motion_scale_y * r.input_h as f32 / motion_h],
                    crop_shift: if central { s.center_shift } else { [0.0; 2] },
                    flags: [src.low_motion as u32, src.inverted as u32, src.output_w, src.output_h],
                    region: [0; 4],
                    extra: [present_mask, 0, 0, 0],
                };
                let mut uav_gpu = base_gpu;
                uav_gpu.ptr += (if central { SRV_COUNT } else { SRV_COUNT + UAV_COUNT }) as u64 * s.stride as u64;
                list.SetComputeRootDescriptorTable(1, uav_gpu);
                list.SetComputeRoot32BitConstants(2, (core::mem::size_of::<Constants>() / 4) as u32, &data as *const Constants as *const c_void, 0);
                list.Dispatch(r.input_w.div_ceil(8), r.input_h.div_ceil(8), 1);
            }
        }
        let mut barriers = [const { unsafe { core::mem::zeroed::<D3D12_RESOURCE_BARRIER>() } }; 2 * RR_INPUT_COUNT];
        let mut nb = 0usize;
        for pass in [&s.periphery, &s.center] {
            for t in pass.inputs.iter().flatten() {
                barriers[nb] = transition(t, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                nb += 1;
            }
        }
        if nb > 0 {
            // SAFETY: live recording list and retained private pass inputs.
            unsafe { list.ResourceBarrier(&barriers[..nb]) };
        }
        true
    }

    pub fn composite(&self, list: &ID3D12GraphicsCommandList, src: &RrSource, boundary: bool) -> bool {
        self.composite_at(list, src, [0, 0], CompositeOpts { boundary, ..Default::default() })
    }

    pub fn composite_at(
        &self,
        list: &ID3D12GraphicsCommandList,
        src: &RrSource,
        output_origin: [u32; 2],
        opts: CompositeOpts,
    ) -> bool {
        let mut s = self.lock();
        let Some(index) = s.bind(src) else { return false };
        let (Some(root), Some(composite)) = (s.root.clone(), s.composite.clone()) else {
            return false;
        };
        let heap = s.bindings[index].heap.clone();
        let keep = [
            heap.as_raw(),
            src.output,
            root.as_raw(),
            composite.as_raw(),
            raw(&s.center.output),
            raw(&s.periphery.output),
        ];
        if !crate::command_resources::keep(list, &keep) {
            return false;
        }
        let mut pre = [const { unsafe { core::mem::zeroed::<D3D12_RESOURCE_BARRIER>() } }; 2];
        let mut npre = 0usize;
        for t in [&s.center.output, &s.periphery.output].into_iter().flatten() {
            pre[npre] = transition(t, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            npre += 1;
        }
        if npre > 0 {
            // SAFETY: live recording list and retained private outputs.
            unsafe { list.ResourceBarrier(&pre[..npre]) };
        }
        let c = s.center.region;
        let data = Constants {
            dimensions: [src.render_w, src.render_h, src.output_w, src.output_h],
            bases0: [output_origin[0], output_origin[1], 0, 0],
            flags: [opts.boundary as u32, opts.fast_periph as u32, 0, 0],
            rect: [c.source_x as f32, c.source_y as f32, c.input_w as f32, c.input_h as f32],
            region: [c.x, c.y, c.width, c.height],
            ..Default::default()
        };
        unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&composite);
            let mut gpu = heap.GetGPUDescriptorHandleForHeapStart();
            list.SetComputeRootDescriptorTable(0, gpu);
            gpu.ptr += SRV_COUNT as u64 * s.stride as u64;
            list.SetComputeRootDescriptorTable(1, gpu);
            list.SetComputeRoot32BitConstants(2, (core::mem::size_of::<Constants>() / 4) as u32, &data as *const Constants as *const c_void, 0);
            list.Dispatch(src.output_w.div_ceil(8), src.output_h.div_ceil(8), 1);
        }
        let mut post = [const { unsafe { core::mem::zeroed::<D3D12_RESOURCE_BARRIER>() } }; 2 * RR_INPUT_COUNT + 3];
        let mut npost = 0usize;
        post[npost] = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                // SAFETY: borrowed game output kept alive by `keep`.
                UAV: core::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: unsafe { core::mem::transmute_copy(&src.output) },
                }),
            },
        };
        npost += 1;
        for pass in [&s.center, &s.periphery] {
            if let Some(o) = &pass.output {
                post[npost] = transition(o, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                npost += 1;
            }
            for t in pass.inputs.iter().flatten() {
                post[npost] = transition(t, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                npost += 1;
            }
        }
        // SAFETY: live recording list and retained private/game resources.
        unsafe { list.ResourceBarrier(&post[..npost]) };
        true
    }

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

    /// Returns `(region, inputs[9], output)` as borrowed raw pointers (valid while `self` is alive and pinned).
    pub fn prepared_raw(&self, central: bool) -> (Region, [*mut c_void; RR_INPUT_COUNT], *mut c_void) {
        let s = self.lock();
        let pass = if central { &s.center } else { &s.periphery };
        let mut inputs = [core::ptr::null_mut(); RR_INPUT_COUNT];
        for i in 0..RR_INPUT_COUNT {
            inputs[i] = raw(&pass.inputs[i]);
        }
        (pass.region, inputs, raw(&pass.output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{Bench, Texture};

    fn upload_r32(b: &mut Bench, w: u32, h: u32, vals: &[f32]) -> Texture {
        let t = b.texture(DXGI_FORMAT_R32_FLOAT, w, h, false);
        let mut bytes = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        b.upload(&t, &bytes);
        t
    }

    fn upload_r8(b: &mut Bench, w: u32, h: u32, vals: &[u8]) -> Texture {
        let t = b.texture(DXGI_FORMAT_R8_UNORM, w, h, false);
        b.upload(&t, vals);
        t
    }

    fn upload_rgba8(b: &mut Bench, w: u32, h: u32, vals: &[[u8; 4]]) -> Texture {
        let t = b.texture(DXGI_FORMAT_R8G8B8A8_UNORM, w, h, false);
        let mut bytes = Vec::with_capacity(vals.len() * 4);
        for v in vals {
            bytes.extend_from_slice(v);
        }
        b.upload(&t, &bytes);
        t
    }

    fn upload_rgba32f(b: &mut Bench, w: u32, h: u32, vals: &[[f32; 4]]) -> Texture {
        let t = b.texture(DXGI_FORMAT_R32G32B32A32_FLOAT, w, h, false);
        let mut bytes = Vec::with_capacity(vals.len() * 16);
        for v in vals {
            for &c in v {
                bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        b.upload(&t, &bytes);
        t
    }

    fn read_tex(b: &mut Bench, resource: &ID3D12Resource, format: DXGI_FORMAT, w: u32, h: u32, bpp: u32) -> Vec<u8> {
        // Wrap a prepared UAV texture (currently in UAV state after composite, or SRV after prepare) into Bench::read.
        let copy = b.texture(format, w, h, true);
        b.run(|list| {
            barrier(list, resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(list, &copy.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            unsafe { list.CopyResource(&copy.resource, resource) };
            barrier(list, resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            barrier(list, &copy.resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        });
        let raw = b.read(&copy);
        assert_eq!(raw.len(), (w * h * bpp) as usize);
        raw
    }

    fn to_f32s(bytes: &[u8]) -> Vec<f32> {
        bytes.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    fn prepare_rr_preserves_depth_selected_guides_and_composites_cleanly_on_warp() {
        let mut b = Bench::warp();
        let (rw, rh) = (12u32, 12u32);
        let (ow, oh) = (12u32, 12u32);

        // Foreground thin object at (x=4, y=4) with depth=0.9 (reverse-Z closest), distinct normal/hitdist/MV/bias.
        let mut color = vec![[1.0f32, 2.0, 3.0, 1.0]; (rw * rh) as usize];
        let mut depth = vec![0.1f32; (rw * rh) as usize];
        let mut motion = vec![[0.25f32, -0.5, 0.75, 1.25]; (rw * rh) as usize];
        let diff_alb = vec![[100u8, 120, 140, 255]; (rw * rh) as usize];
        let spec_alb = vec![[50u8, 60, 70, 255]; (rw * rh) as usize];
        let mut normals = vec![[0.0f32, 0.0, 1.0, 0.8]; (rw * rh) as usize];
        let mut hit_dist = vec![50.0f32; (rw * rh) as usize];
        let mut bias = vec![0u8; (rw * rh) as usize];
        let mut pre_part = vec![[0.5f32, 0.5, 0.5, 1.0]; (rw * rh) as usize];
        let mut sss_guide = vec![[20u8, 40, 60, 255]; (rw * rh) as usize];

        let fg = (4 * rw + 4) as usize;
        color[fg] = [9.0, 8.0, 7.0, 1.0];
        depth[fg] = 0.9;
        motion[fg] = [0.5, 0.25, 0.33, 0.66];
        normals[fg] = [1.0, 0.0, 0.0, 0.15];
        hit_dist[fg] = 2.5;
        bias[fg] = 255;
        pre_part[fg] = [4.0, 5.0, 6.0, 1.0];
        sss_guide[fg] = [200, 150, 100, 255];

        let t_color = upload_rgba32f(&mut b, rw, rh, &color);
        let t_depth = upload_r32(&mut b, rw, rh, &depth);
        let t_motion = upload_rgba32f(&mut b, rw, rh, &motion);
        let t_diff = upload_rgba8(&mut b, rw, rh, &diff_alb);
        let t_spec = upload_rgba8(&mut b, rw, rh, &spec_alb);
        let t_norm = upload_rgba32f(&mut b, rw, rh, &normals);
        let t_hit = upload_r32(&mut b, rw, rh, &hit_dist);
        let t_bias = upload_r8(&mut b, rw, rh, &bias);
        let t_pre = upload_rgba32f(&mut b, rw, rh, &pre_part);
        let t_sss = upload_rgba8(&mut b, rw, rh, &sss_guide);
        let t_out = b.texture(DXGI_FORMAT_R32G32B32A32_FLOAT, ow, oh, true);

        let center = Region { x: 2, y: 2, width: 6, height: 6, input_w: 6, input_h: 6, source_x: 2, source_y: 2 };
        let periphery = Region { x: 0, y: 0, width: 4, height: 4, input_w: 4, input_h: 4, source_x: 0, source_y: 0 };

        let fmts = [
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R8_UNORM,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT(0),
            DXGI_FORMAT(0),
        ];
        let gpu = RrGpu::default();
        assert!(gpu.initialize(&b.device, center, periphery, fmts, DXGI_FORMAT_R32G32B32A32_FLOAT));
        gpu.move_center(center, [2.0, -3.0]);

        let src = RrSource {
            inputs: [
                t_color.resource.as_raw(),
                t_depth.resource.as_raw(),
                t_motion.resource.as_raw(),
                t_diff.resource.as_raw(),
                t_spec.resource.as_raw(),
                t_norm.resource.as_raw(),
                t_hit.resource.as_raw(),
                t_bias.resource.as_raw(),
                t_pre.resource.as_raw(),
                t_sss.resource.as_raw(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            ],
            sub_xy: [[0; 2]; RR_INPUT_COUNT],
            output: t_out.resource.as_raw(),
            render_w: rw,
            render_h: rh,
            output_w: ow,
            output_h: oh,
            motion_scale_x: 12.0,
            motion_scale_y: 12.0,
            low_motion: true,
            inverted: true,
        };

        b.run(|list| {
            assert!(gpu.prepare(list, &src, true));
            assert!(gpu.prepare(list, &src, false));
            assert!(gpu.composite(list, &src, false));
        });

        let (c_norm_res, c_hit_res, c_mv_res, c_bias_res, c_sss_res, p_depth_res, p_norm_res, p_hit_res, p_mv_res, p_bias_res) = {
            let s = gpu.lock();
            assert!(s.center.inputs[10].is_none() && s.center.inputs[11].is_none());
            assert!(s.periphery.inputs[10].is_none() && s.periphery.inputs[11].is_none());
            (
                s.center.inputs[5].clone().unwrap(),
                s.center.inputs[6].clone().unwrap(),
                s.center.inputs[2].clone().unwrap(),
                s.center.inputs[7].clone().unwrap(),
                s.center.inputs[9].clone().unwrap(),
                s.periphery.inputs[1].clone().unwrap(),
                s.periphery.inputs[5].clone().unwrap(),
                s.periphery.inputs[6].clone().unwrap(),
                s.periphery.inputs[2].clone().unwrap(),
                s.periphery.inputs[7].clone().unwrap(),
            )
        };

        // Verify center (1:1 exact) foreground pixel at local (2,2) == source (4,4):
        let c_norm = to_f32s(&read_tex(&mut b, &c_norm_res, DXGI_FORMAT_R32G32B32A32_FLOAT, 6, 6, 16));
        let c_hit = to_f32s(&read_tex(&mut b, &c_hit_res, DXGI_FORMAT_R32_FLOAT, 6, 6, 4));
        let c_mv = to_f32s(&read_tex(&mut b, &c_mv_res, DXGI_FORMAT_R32G32B32A32_FLOAT, 6, 6, 16));
        let c_bias = read_tex(&mut b, &c_bias_res, DXGI_FORMAT_R8_UNORM, 6, 6, 1);
        let c_sss = read_tex(&mut b, &c_sss_res, DXGI_FORMAT_R8G8B8A8_UNORM, 6, 6, 4);
        let ci = 2 * 6 + 2;
        assert_eq!(&c_norm[ci * 4..ci * 4 + 4], &[1.0, 0.0, 0.0, 0.15]);
        assert!((c_hit[ci] - 2.5).abs() < 1e-4);
        assert!((c_mv[ci * 4] - 8.0).abs() < 1e-4);
        assert!((c_mv[ci * 4 + 1] - 0.0).abs() < 1e-4);
        assert!((c_mv[ci * 4 + 2] - 0.33).abs() < 1e-4);
        assert_eq!(c_bias[ci], 255);
        assert_eq!(&c_sss[ci * 4..ci * 4 + 4], &[200, 150, 100, 255]);

        // Verify periphery (1/3 downscale, 12->4): tile (1,1) covers [3..6)x[3..6) containing (4,4)!
        let p_depth = to_f32s(&read_tex(&mut b, &p_depth_res, DXGI_FORMAT_R32_FLOAT, 4, 4, 4));
        let p_norm = to_f32s(&read_tex(&mut b, &p_norm_res, DXGI_FORMAT_R32G32B32A32_FLOAT, 4, 4, 16));
        let p_hit = to_f32s(&read_tex(&mut b, &p_hit_res, DXGI_FORMAT_R32_FLOAT, 4, 4, 4));
        let p_mv = to_f32s(&read_tex(&mut b, &p_mv_res, DXGI_FORMAT_R32G32B32A32_FLOAT, 4, 4, 16));
        let p_bias = read_tex(&mut b, &p_bias_res, DXGI_FORMAT_R8_UNORM, 4, 4, 1);
        let pi = 1 * 4 + 1;
        assert!((p_depth[pi] - 0.9).abs() < 1e-4, "depth={}", p_depth[pi]);
        assert_eq!(&p_norm[pi * 4..pi * 4 + 4], &[1.0, 0.0, 0.0, 0.15]);
        assert!((p_hit[pi] - 2.5).abs() < 1e-4);
        assert!((p_mv[pi * 4] - 2.0).abs() < 1e-4);
        assert!((p_mv[pi * 4 + 1] - 1.0).abs() < 1e-4);
        assert_eq!(p_bias[pi], 255);
    }

    #[test]
    fn composite_rr_at_right_eye_origin_leaves_left_half_untouched_on_warp() {
        let mut b = Bench::warp();
        let (rw, rh) = (16u32, 16u32);
        let (ow, oh) = (16u32, 16u32);
        // Side-by-side 32x16 inputs & output: left eye sentinel = (7, 8, 9, 1), right eye = (1, 2, 3, 1).
        let mut sbs_color = vec![[1.0f32, 2.0, 3.0, 1.0]; (2 * rw * rh) as usize];
        let mut sbs_out_init = vec![[0.0f32; 4]; (2 * ow * oh) as usize];
        for y in 0..rh {
            for x in 0..rw {
                sbs_color[(y * 2 * rw + x) as usize] = [7.0, 8.0, 9.0, 1.0];
                sbs_out_init[(y * 2 * ow + x) as usize] = [7.0, 8.0, 9.0, 1.0];
            }
        }
        let sbs_depth = vec![0.5f32; (2 * rw * rh) as usize];
        let sbs_motion = vec![[0.0f32; 4]; (2 * rw * rh) as usize];
        let t_color = upload_rgba32f(&mut b, 2 * rw, rh, &sbs_color);
        let t_depth = upload_r32(&mut b, 2 * rw, rh, &sbs_depth);
        let t_motion = upload_rgba32f(&mut b, 2 * rw, rh, &sbs_motion);
        let t_out = b.texture(DXGI_FORMAT_R32G32B32A32_FLOAT, 2 * ow, oh, true);
        let t_seed = upload_rgba32f(&mut b, 2 * ow, oh, &sbs_out_init);
        b.run(|list| {
            barrier(list, &t_seed.resource, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(list, &t_out.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            unsafe { list.CopyResource(&t_out.resource, &t_seed.resource) };
            barrier(list, &t_out.resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        });

        let center = Region { x: 4, y: 4, width: 8, height: 8, input_w: 8, input_h: 8, source_x: 4, source_y: 4 };
        let periphery = Region { x: 0, y: 0, width: 8, height: 8, input_w: 8, input_h: 8, source_x: 0, source_y: 0 };
        let mut fmts = [DXGI_FORMAT(0); RR_INPUT_COUNT];
        fmts[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        fmts[1] = DXGI_FORMAT_R32_FLOAT;
        fmts[2] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let gpu = RrGpu::default();
        assert!(gpu.initialize(&b.device, center, periphery, fmts, DXGI_FORMAT_R32G32B32A32_FLOAT));

        // Seed private center (0.25, 0.5, 0.75, 1) and periphery (0.1, 0.2, 0.3, 1) outputs directly.
        let c_seed = upload_rgba32f(&mut b, 8, 8, &vec![[0.25f32, 0.5, 0.75, 1.0]; 64]);
        let p_seed = upload_rgba32f(&mut b, 8, 8, &vec![[0.1f32, 0.2, 0.3, 1.0]; 64]);
        let (c_out, p_out) = {
            let s = gpu.lock();
            (s.center.output.clone().unwrap(), s.periphery.output.clone().unwrap())
        };
        let mut sub_xy = [[0u32; 2]; RR_INPUT_COUNT];
        sub_xy[0] = [rw, 0];
        sub_xy[1] = [rw, 0];
        sub_xy[2] = [rw, 0];
        let mut inputs = [core::ptr::null_mut(); RR_INPUT_COUNT];
        inputs[0] = t_color.resource.as_raw();
        inputs[1] = t_depth.resource.as_raw();
        inputs[2] = t_motion.resource.as_raw();
        let src = RrSource {
            inputs,
            sub_xy,
            output: t_out.resource.as_raw(),
            render_w: rw,
            render_h: rh,
            output_w: ow,
            output_h: oh,
            motion_scale_x: 1.0,
            motion_scale_y: 1.0,
            low_motion: true,
            inverted: true,
        };
        b.run(|list| {
            barrier(list, &c_seed.resource, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(list, &p_seed.resource, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            barrier(list, &c_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            barrier(list, &p_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            unsafe {
                list.CopyResource(&c_out, &c_seed.resource);
                list.CopyResource(&p_out, &p_seed.resource);
            }
            barrier(list, &c_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            barrier(list, &p_out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            assert!(gpu.prepare_both(list, &src));
            assert!(gpu.composite_at(list, &src, [ow, 0], CompositeOpts { boundary: false, fast_periph: true }));
        });

        let out = to_f32s(&b.read(&t_out));
        // Left eye [0..ow) must remain untouched (7, 8, 9, 1).
        for y in 0..oh {
            for x in 0..ow {
                let idx = ((y * 2 * ow + x) * 4) as usize;
                assert_eq!(&out[idx..idx + 4], &[7.0, 8.0, 9.0, 1.0], "left eye corrupted at ({x},{y})");
            }
        }
        // Right eye center (ow + 8, 8) must match center seed (0.25, 0.5, 0.75, 1.0).
        let rc = ((8 * 2 * ow + (ow + 8)) * 4) as usize;
        assert!((out[rc] - 0.25).abs() < 1e-4 && (out[rc + 1] - 0.5).abs() < 1e-4 && (out[rc + 2] - 0.75).abs() < 1e-4);
        // Right eye far corner (ow, 0) must match periphery seed (0.1, 0.2, 0.3, 1.0).
        let rp = ((ow) * 4) as usize;
        assert!((out[rp] - 0.1).abs() < 1e-4 && (out[rp + 1] - 0.2).abs() < 1e-4 && (out[rp + 2] - 0.3).abs() < 1e-4);
    }

    #[test]
    fn srv_and_uav_format_mapping_is_d3d12_safe() {
        // Typeless mappings: R16_TYPELESS is R16_UNORM for depth, R16_FLOAT for non-depth guides (e.g. SpecularHitDistance).
        assert_eq!(srv_format(DXGI_FORMAT_B8G8R8A8_TYPELESS, false), DXGI_FORMAT_B8G8R8A8_UNORM);
        assert_eq!(srv_format(DXGI_FORMAT_R16_TYPELESS, true), DXGI_FORMAT_R16_UNORM);
        assert_eq!(srv_format(DXGI_FORMAT_R16_TYPELESS, false), DXGI_FORMAT_R16_FLOAT);
        assert_eq!(srv_format(DXGI_FORMAT_D16_UNORM, true), DXGI_FORMAT_R16_UNORM);
        assert!(!valid_input_format(DXGI_FORMAT_R32_UINT, false));
        assert!(!valid_input_format(DXGI_FORMAT_R16_SINT, false));
        assert!(valid_input_format(DXGI_FORMAT_R16_TYPELESS, false));

        // uav_view_format rejects typed _SRGB and depth-stencil formats (invalid for D3D12 UAVs).
        assert_eq!(uav_view_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), None);
        assert_eq!(uav_view_format(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB), None);
        assert_eq!(uav_view_format(DXGI_FORMAT_D32_FLOAT_S8X24_UINT), None);
        assert_eq!(uav_view_format(DXGI_FORMAT_B8G8R8A8_TYPELESS), Some(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert_eq!(uav_view_format(DXGI_FORMAT_R16_TYPELESS), Some(DXGI_FORMAT_R16_FLOAT));

        // Private texture format mapping preserves common RR guide formats and upgrades sRGB to FP16.
        for f in [
            DXGI_FORMAT_R8G8_UNORM,
            DXGI_FORMAT_R16G16_UNORM,
            DXGI_FORMAT_R8G8B8A8_SNORM,
            DXGI_FORMAT_R16G16B16A16_SNORM,
        ] {
            assert_eq!(uav_format(f, DXGI_FORMAT_R16G16B16A16_FLOAT), f);
        }
        assert_eq!(
            uav_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R11G11B10_FLOAT),
            DXGI_FORMAT_R16G16B16A16_FLOAT
        );
        assert_eq!(
            uav_format(DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_R11G11B10_FLOAT),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
    }

    #[test]
    fn stale_rr_bindings_evict_and_release_old_target_references() {
        let mut b = Bench::warp();
        let refcount = |r: &ID3D12Resource| -> u32 {
            // SAFETY: live D3D12 resource COM AddRef/Release pair to inspect strong reference count.
            unsafe {
                let vtbl = *(r.as_raw() as *const *const usize);
                let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vtbl.add(1));
                let release: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*vtbl.add(2));
                let _ = add_ref(r.as_raw());
                release(r.as_raw())
            }
        };
        let gpu = RrGpu::default();
        let center = Region { x: 2, y: 2, width: 8, height: 8, source_x: 2, source_y: 2, input_w: 8, input_h: 8 };
        let periph = Region { x: 0, y: 0, width: 8, height: 8, source_x: 0, source_y: 0, input_w: 8, input_h: 8 };
        let mut fmts = [DXGI_FORMAT(0); RR_INPUT_COUNT];
        fmts[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
        fmts[1] = DXGI_FORMAT_R32_FLOAT;
        fmts[2] = DXGI_FORMAT_R32G32_FLOAT;
        assert!(gpu.initialize(&b.device, center, periph, fmts, DXGI_FORMAT_R16G16B16A16_FLOAT));

        let mut mk_set = || {
            let c = b.texture(DXGI_FORMAT_R16G16B16A16_FLOAT, 16, 16, false);
            let d = b.texture(DXGI_FORMAT_R32_FLOAT, 16, 16, false);
            let m = b.texture(DXGI_FORMAT_R32G32_FLOAT, 16, 16, false);
            let o = b.texture(DXGI_FORMAT_R16G16B16A16_FLOAT, 16, 16, true);
            let mut inputs = [core::ptr::null_mut(); RR_INPUT_COUNT];
            inputs[0] = c.resource.as_raw();
            inputs[1] = d.resource.as_raw();
            inputs[2] = m.resource.as_raw();
            let src = RrSource {
                inputs,
                sub_xy: [[0; 2]; RR_INPUT_COUNT],
                output: o.resource.as_raw(),
                render_w: 16,
                render_h: 16,
                output_w: 16,
                output_h: 16,
                motion_scale_x: 1.0,
                motion_scale_y: 1.0,
                low_motion: true,
                inverted: false,
            };
            (c, d, m, o, src)
        };
        let (old_c, _old_d, _old_m, old_o, old_src) = mk_set();
        let (_new_c, _new_d, _new_m, new_o, new_src) = mk_set();

        assert_eq!(refcount(&old_o.resource), 1);
        assert!(gpu.lock().bind(&old_src).is_some());
        assert!(refcount(&old_o.resource) > 1);

        for _ in 0..=STALE_BIND_WINDOW {
            assert!(gpu.lock().bind(&new_src).is_some());
        }
        assert_eq!(gpu.lock().bindings.len(), 1);
        assert_eq!(refcount(&old_o.resource), 1, "stale RR binding leaked COM ref on old output");
        assert_eq!(refcount(&old_c.resource), 1, "stale RR binding leaked COM ref on old color");

        assert!(refcount(&new_o.resource) > 1);
        gpu.clear_bindings();
        assert_eq!(gpu.lock().bindings.len(), 0);
        assert_eq!(refcount(&new_o.resource), 1, "clear_bindings did not release cached RR target ref");
    }
}
