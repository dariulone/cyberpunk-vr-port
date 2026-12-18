//! FSR3's and Neural Rendering's passes as main compiled them (main's 2e123a4a3: src/Framegen/Fsr3Dilate.cpp,
//! Fsr3Extrapolate.cpp and src/Render/NeuralRender.cpp, HLSL through D3DCompile at first use, cs_5_0, flags 0): the
//! reference of the WARP bench below for the DXIL made from Rust (rust/shaders/passes/src/fsr3.rs, neural_render.rs),
//! built with the tests only.

/// Fsr3Dilate.cpp's kDilateHLSL: Clear, ReconstructAndDilate, Resolve.
/// `source`'s entry compiled as the C++ build did (D3DCompile at first use, cs_5_0, flags 0).
pub(crate) fn compile_cs(source: &str, entry: &str, what: &str) -> Option<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    let entry_c = std::ffi::CString::new(entry).ok()?;
    let mut code = None;
    let mut error = None;
    // SAFETY: the source and the names live through the call; the blobs come back owned.
    let ok = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr().cast()),
            windows::core::s!("cs_5_0"),
            1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
            0,
            &mut code,
            Some(&mut error),
        )
    }
    .is_ok();
    if !ok {
        let text = error
            .map(|e| {
                // SAFETY: the error blob's own text.
                unsafe { String::from_utf8_lossy(core::slice::from_raw_parts(e.GetBufferPointer() as *const u8, e.GetBufferSize())).into_owned() }
            })
            .unwrap_or_default();
        cvr_host::log!("[{what}] compile {entry} failed: {text}\n");
        return None;
    }
    code
}
pub(crate) const DILATE: &str = r#"
cbuffer K : register(b0) {
    uint2 RenderSize;
    float2 MvScale;
    uint InvertedDepth;
    float ClearValue;
};
Texture2D<float>  Depth          : register(t0);
Texture2D<float2> MotionVectors  : register(t1);
RWTexture2D<float>  DilatedDepthOut   : register(u0);
RWTexture2D<float2> DilatedMvOut      : register(u1);
RWTexture2D<uint>   PrevDepthScratch  : register(u2);
RWTexture2D<float>  PrevDepthOut      : register(u3);

bool IsOnScreen(int2 p, int2 size) { return all(p >= 0) && all(p < size); }
bool DepthCloser(float a, float b) { return InvertedDepth != 0 ? (a > b) : (a < b); }

static const int2 kTaps[9] = {
    int2(0,0), int2(1,0), int2(0,1), int2(0,-1), int2(-1,0),
    int2(-1,1), int2(1,1), int2(-1,-1), int2(1,-1)
};

[numthreads(8,8,1)]
void Clear(uint3 id : SV_DispatchThreadID) {
    if (id.x >= RenderSize.x || id.y >= RenderSize.y) return;
    PrevDepthScratch[id.xy] = asuint(ClearValue);
}

[numthreads(8,8,1)]
void Resolve(uint3 id : SV_DispatchThreadID) {
    if (id.x >= RenderSize.x || id.y >= RenderSize.y) return;
    PrevDepthOut[id.xy] = asfloat(PrevDepthScratch[id.xy]);
}

[numthreads(8,8,1)]
void ReconstructAndDilate(uint3 id : SV_DispatchThreadID) {
    int2 pos = int2(id.xy);
    if (pos.x >= (int)RenderSize.x || pos.y >= (int)RenderSize.y) return;

    float nearestDepth = Depth.Load(int3(pos, 0));
    int2 nearestCoord = pos;
    [unroll]
    for (int i = 1; i < 9; ++i) {
        int2 p = pos + kTaps[i];
        if (!IsOnScreen(p, (int2)RenderSize)) continue;
        float d = Depth.Load(int3(p, 0));
        if (DepthCloser(d, nearestDepth)) { nearestDepth = d; nearestCoord = p; }
    }

    float2 mv = MotionVectors.Load(int3(nearestCoord, 0)) * MvScale;
    DilatedDepthOut[pos] = nearestDepth;
    DilatedMvOut[pos] = mv;

    float2 mvPixels = mv * float2(RenderSize);
    if (length(mvPixels) <= 0.1) mv = float2(0, 0);
    float2 uv = (float2(pos) + 0.5) / float2(RenderSize);
    float2 reprojPx = (uv + mv) * float2(RenderSize) - 0.5;
    int2 basePos = int2(floor(reprojPx));
    float2 frac = reprojPx - float2(basePos);
    const int2 offs[4] = { int2(0,0), int2(1,0), int2(0,1), int2(1,1) };
    float weights[4] = {
        (1 - frac.x) * (1 - frac.y), frac.x * (1 - frac.y),
        (1 - frac.x) * frac.y,       frac.x * frac.y
    };
    uint depthBits = asuint(nearestDepth);
    [unroll]
    for (int j = 0; j < 4; ++j) {
        if (weights[j] <= 0.01) continue;
        int2 storePos = basePos + offs[j];
        if (!IsOnScreen(storePos, (int2)RenderSize)) continue;
        if (InvertedDepth != 0) {
            InterlockedMax(PrevDepthScratch[storePos], depthBits);
        } else {
            InterlockedMin(PrevDepthScratch[storePos], depthBits);
        }
    }
}
"#;

/// Fsr3Extrapolate.cpp's kWarpHLSL.
pub(crate) const WARP: &str = r#"
cbuffer K : register(b0) {
    uint2 DisplaySize;
    uint2 RenderSize;
    float Factor;
};
Texture2D<float4> Color   : register(t0);
Texture2D<float2> Motion  : register(t1);
RWTexture2D<float4> Output : register(u0);
SamplerState Linear : register(s0);

[numthreads(8,8,1)]
void Warp(uint3 id : SV_DispatchThreadID) {
    if (id.x >= DisplaySize.x || id.y >= DisplaySize.y) return;
    const float2 q = (float2(id.xy) + 0.5) / float2(DisplaySize);
    float2 s = q;
    [unroll]
    for (int i = 0; i < 3; ++i) {
        const int2 m = clamp(int2(s * float2(RenderSize)), int2(0, 0), int2(RenderSize) - 1);
        s = q + Factor * Motion.Load(int3(m, 0));
    }
    Output[id.xy] = Color.SampleLevel(Linear, saturate(s), 0);
}
"#;

/// DLSS 5 Neural Rendering codec (Encode + Decode) with:
/// - Vodka hue-preserving `1 / sqrt(m^2 + 1)` 4-tap box Encode and Linear Ratio Resolve Decode
///   (`(before + K) * (given + K) / (shown + K) - K`, preserving full DLSS sharpness & HDR neon hues
///   even at 75%/50% working scale and 8-bit `RGBA8_UNORM` proxy).
/// - Legacy Reinhard mode (`Flags & 1`) for A/B compatibility.
/// - 4-edge smoothstep foveated feather (`Edges & 1/2/4/8`, `FeatherX/Y`) and optional 2 px debug border (`Flags & 4`).
/// Exact parity with `rust/shaders/passes/src/neural_render.rs` (tested on WARP).
pub(crate) const CODEC: &str = r#"
cbuffer K : register(b0) {
    uint CropW;
    uint CropH;
    uint WorkW;
    uint WorkH;
    uint OffX;
    uint OffY;
    float PaperWhite;
    float ColorStrength;
    float FeatherX;
    float FeatherY;
    uint Edges;
    uint Flags;
    float MaxRatio;
    uint Pad0;
    uint Pad1;
    uint Pad2;
};
Texture2D<float4>   Src     : register(t0);
Texture2D<float4>   Proxy   : register(t1);
RWTexture2D<float4> Dst     : register(u0);
SamplerState        Linear  : register(s0);

static const float K_FLOOR = 0.05;

float SrgbEncode1(float v) {
    float c = saturate(v);
    return (c <= 0.0031308) ? (c * 12.92) : (1.055 * pow(c, 1.0 / 2.4) - 0.055);
}
float3 SrgbEncode(float3 c) {
    return float3(SrgbEncode1(c.x), SrgbEncode1(c.y), SrgbEncode1(c.z));
}
float SrgbDecode1(float c) {
    return (c <= 0.04045) ? (c / 12.92) : pow((c + 0.055) / 1.055, 2.4);
}
float3 SrgbDecode(float3 c) {
    float3 s = saturate(c);
    return float3(SrgbDecode1(s.x), SrgbDecode1(s.y), SrgbDecode1(s.z));
}
float Luma(float3 c) {
    return c.x * 0.2126 + c.y * 0.7152 + c.z * 0.0722;
}
float Ramp(float d, float f) {
    if (f <= 0.0) return 1.0;
    float t = saturate(d / f);
    return t * t * (3.0 - 2.0 * t);
}
float3 Compress(float3 raw_rgb, float pw, uint reinhard) {
    float3 lin = max(0.0.xxx, raw_rgb) / pw;
    if (reinhard != 0) {
        return lin / (1.0 + lin);
    }
    float m = max(lin.x, max(lin.y, lin.z));
    return (m > 1e-6) ? (lin / sqrt(m * m + 1.0)) : lin;
}

[numthreads(8,8,1)]
void Encode(uint3 id : SV_DispatchThreadID) {
    if (id.x >= WorkW || id.y >= WorkH) return;
    float pw = max(1e-4, PaperWhite);
    uint reinhard = Flags & 1u;
    uint same_size = Flags & 2u;
    float3 c;
    if (same_size != 0) {
        float4 s = Src.Load(int3(int(id.x + OffX), int(id.y + OffY), 0));
        c = Compress(s.rgb, pw, reinhard);
    } else {
        float2 span = float2(float(CropW) / float(WorkW), float(CropH) / float(WorkH));
        float2 centre = (float2(float(id.x), float(id.y)) + 0.5) * span;
        int max_x = int(CropW) - 1;
        int max_y = int(CropH) - 1;
        int2 p0 = clamp(int2(floor(centre + float2(-0.25, -0.25) * span)), int2(0, 0), int2(max_x, max_y));
        int2 p1 = clamp(int2(floor(centre + float2( 0.25, -0.25) * span)), int2(0, 0), int2(max_x, max_y));
        int2 p2 = clamp(int2(floor(centre + float2(-0.25,  0.25) * span)), int2(0, 0), int2(max_x, max_y));
        int2 p3 = clamp(int2(floor(centre + float2( 0.25,  0.25) * span)), int2(0, 0), int2(max_x, max_y));
        int2 off = int2(int(OffX), int(OffY));
        float3 sum = Compress(Src.Load(int3(p0 + off, 0)).rgb, pw, reinhard)
                   + Compress(Src.Load(int3(p1 + off, 0)).rgb, pw, reinhard)
                   + Compress(Src.Load(int3(p2 + off, 0)).rgb, pw, reinhard)
                   + Compress(Src.Load(int3(p3 + off, 0)).rgb, pw, reinhard);
        c = sum * 0.25;
    }
    Dst[id.xy] = float4(SrgbEncode(c), 1.0);
}

[numthreads(8,8,1)]
void Decode(uint3 id : SV_DispatchThreadID) {
    if (id.x >= CropW || id.y >= CropH) return;
    uint2 g = id.xy + uint2(OffX, OffY);
    float pw = max(1e-4, PaperWhite);
    uint reinhard = Flags & 1u;
    uint same_size = Flags & 2u;
    uint show_border = Flags & 4u;

    float4 o = Dst[g];
    float3 original = o.rgb;
    float3 given_srgb;
    float3 shown_srgb;
    if (same_size != 0) {
        given_srgb = Src.Load(int3(int(id.x), int(id.y), 0)).rgb;
        shown_srgb = (reinhard == 0) ? Proxy.Load(int3(int(id.x), int(id.y), 0)).rgb : 0.0.xxx;
    } else {
        float2 uv = (float2(float(id.x), float(id.y)) + 0.5) / float2(float(CropW), float(CropH));
        given_srgb = Src.SampleLevel(Linear, uv, 0.0).rgb;
        shown_srgb = (reinhard == 0) ? Proxy.SampleLevel(Linear, uv, 0.0).rgb : 0.0.xxx;
    }
    float3 given = SrgbDecode(given_srgb);

    float3 out_rgb = original;
    if (reinhard != 0) {
        if (Luma(given) > 1e-5) {
            float3 c = float3(
                given.x / max(1e-4, 1.0 - given.x),
                given.y / max(1e-4, 1.0 - given.y),
                given.z / max(1e-4, 1.0 - given.z)
            ) * pw;
            float oy = Luma(max(0.0.xxx, original));
            float cy = Luma(max(0.0.xxx, c));
            if (oy > 1e-5 && cy > 1e-5) {
                float lim = max(1.0, MaxRatio);
                float ratio = cy / oy;
                float held = (ratio > lim) ? lim : ratio;
                c *= (held * oy) / cy;
            }
            float edge = 1.0;
            float2 p = float2(float(id.x), float(id.y)) + 0.5;
            if ((Edges & 1u) != 0) edge *= Ramp(p.x, FeatherX);
            if ((Edges & 2u) != 0) edge *= Ramp(float(CropW) - p.x, FeatherX);
            if ((Edges & 4u) != 0) edge *= Ramp(p.y, FeatherY);
            if ((Edges & 8u) != 0) edge *= Ramp(float(CropH) - p.y, FeatherY);
            float strength = max(0.0, ColorStrength) * edge;
            out_rgb = max(0.0.xxx, original + (c - original) * strength);
        }
    } else {
        float3 shown = SrgbDecode(shown_srgb);
        // Black-collapse guard: if model outputs pure black on non-black input, keep game pixel.
        if (Luma(given) > 1e-5 || Luma(shown) <= 1e-3) {
            float3 before = max(0.0.xxx, original) / pw;
            float3 res = (before + K_FLOOR) * (given + K_FLOOR) / (shown + K_FLOOR) - K_FLOOR;
            float was = Luma(before);
            float now = Luma(max(0.0.xxx, res));
            float lim = max(1.0, MaxRatio);
            float most = was * lim + 0.02;
            if (now > most && now > 1e-6) {
                res *= most / now;
            }
            float3 c = max(0.0.xxx, res) * pw;
            float edge = 1.0;
            float2 p = float2(float(id.x), float(id.y)) + 0.5;
            if ((Edges & 1u) != 0) edge *= Ramp(p.x, FeatherX);
            if ((Edges & 2u) != 0) edge *= Ramp(float(CropW) - p.x, FeatherX);
            if ((Edges & 4u) != 0) edge *= Ramp(p.y, FeatherY);
            if ((Edges & 8u) != 0) edge *= Ramp(float(CropH) - p.y, FeatherY);
            float strength = max(0.0, ColorStrength) * edge;
            out_rgb = max(0.0.xxx, original + (c - original) * strength);
        }
    }

    if (show_border != 0) {
        bool on_edge = (((Edges & 1u) != 0) && id.x < 2u)
                    || (((Edges & 2u) != 0) && id.x + 2u >= CropW)
                    || (((Edges & 4u) != 0) && id.y < 2u)
                    || (((Edges & 8u) != 0) && id.y + 2u >= CropH);
        if (on_edge) {
            out_rgb = float3(0.0, 2.0 * pw, 1.4 * pw);
        }
    }
    Dst[g] = float4(out_rgb, o.a);
}
"#;

/// Foveated NR motion-vector shift: copies cropped game MVs at `(OffX, OffY)` with `(AddX, AddY)`
/// (carried in `PaperWhite` / `ColorStrength` slots of the shared 16-dword `K` block) added so NR
/// temporal history stays anchored to the scene across gaze movements.
pub(crate) const NR_MOTION_SHIFT: &str = r#"
cbuffer K : register(b0) {
    uint CropW;
    uint CropH;
    uint WorkW;
    uint WorkH;
    uint OffX;
    uint OffY;
    float AddX;
    float AddY;
    float Unused0;
    float Unused1;
    uint Unused2;
    uint Unused3;
    float Unused4;
    uint Unused5;
    uint Unused6;
    uint Unused7;
};
Texture2D<float4>   Src : register(t0);
RWTexture2D<float2> Dst : register(u0);

[numthreads(8,8,1)]
void Shift(uint3 id : SV_DispatchThreadID) {
    if (id.x >= CropW || id.y >= CropH) return;
    float2 v = Src.Load(int3(int(id.x + OffX), int(id.y + OffY), 0)).xy;
    Dst[id.xy] = v + float2(AddX, AddY);
}
"#;

#[cfg(test)]
mod shader_parity;
