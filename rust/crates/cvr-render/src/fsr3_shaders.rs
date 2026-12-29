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

/// Linearized inverse-depth copy at NR working resolution for temporal depth-cliff occlusion checks.
pub(crate) const NR_DEPTH_COPY: &str = r#"
cbuffer K : register(b0) {
    uint CropW;
    uint CropH;
    uint WorkW;
    uint WorkH;
    uint OffX;
    uint OffY;
    float DepthA;
    float DepthB;
    float FeatherX;
    float FeatherY;
    uint Edges;
    uint Flags;
    float MaxRatio;
    uint Pad0;
    uint Pad1;
    uint Pad2;
};
Texture2D<float>    Depth : register(t0);
RWTexture2D<float>  Dst   : register(u0);

[numthreads(8,8,1)]
void DepthCopy(uint3 id : SV_DispatchThreadID) {
    if (id.x >= WorkW || id.y >= WorkH) return;
    float2 uv = (float2(id.xy) + 0.5) / float2(float(WorkW), float(WorkH));
    int2 p = clamp(
        int2(floor(uv * float2(float(CropW), float(CropH)))),
        int2(0, 0),
        int2(max(1, int(CropW)) - 1, max(1, int(CropH)) - 1)
    );
    float d = Depth.Load(int3(int(OffX) + p.x, int(OffY) + p.y, 0));
    float inv_z = isfinite(d) ? clamp(DepthA * d + DepthB, 0.0, 65000.0) : 0.0;
    Dst[id.xy] = inv_z;
}
"#;

/// Alternating-eye hybrid Ratio Resolve reprojection compute shader (cs_5_0):
/// combines temporal reprojection of the same eye's previous low-res NR output (`t0`/`t1`) via
/// `MotionVectors` (`t2`) with same-frame cross-eye depth warp of the other eye's freshly evaluated
/// NR ratio (`t4`/`t5`) via current/other `Depth` (`t3`/`t6`), falling back gracefully to native DLSS
/// pixels (`u0`) when both sources are disoccluded.
pub(crate) const NR_REPROJECT: &str = r#"
cbuffer K : register(b0) {
    uint CropW;
    uint CropH;
    uint MvW;
    uint MvH;
    uint OffX;
    uint OffY;
    float PaperWhite;
    float ColorStrength;
    float FeatherX;
    float FeatherY;
    uint Edges;
    uint Flags;
    float MaxRatio;
    uint MvOffX;
    uint MvOffY;
    float MvScaleCropX;
    float MvScaleCropY;
    float OriginDeltaX;
    float OriginDeltaY;
    uint CrossFlags;
    uint DepthOffX;
    uint DepthOffY;
    uint DepthW;
    uint DepthH;
    uint OtherDepthOffX;
    uint OtherDepthOffY;
    uint OtherDepthW;
    uint OtherDepthH;
    float DepthA;
    float DepthB;
    float CrossAx;
    float CrossBx;
    float CrossCx;
    float CrossAy;
    float CrossBy;
    float Pad0;
};
Texture2D<float4>   Src        : register(t0);
Texture2D<float4>   Proxy      : register(t1);
Texture2D<float4>   Motion     : register(t2);
Texture2D<float>    Depth      : register(t3);
Texture2D<float4>   OtherSrc   : register(t4);
Texture2D<float4>   OtherProxy : register(t5);
Texture2D<float>    OtherDepth : register(t6);
Texture2D<float>    PrevDepth  : register(t7);
RWTexture2D<float4> Dst        : register(u0);
SamplerState        Linear     : register(s0);

static const float K_FLOOR = 0.05;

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
float Smoother(float x, float lo, float hi) {
    float t = saturate((x - lo) / max(1e-5, hi - lo));
    return t * t * (3.0 - 2.0 * t);
}
float3 CompressRatio(float3 raw_rgb, float pw) {
    float3 lin = max(0.0.xxx, raw_rgb) / pw;
    float m = max(lin.x, max(lin.y, lin.z));
    return (m > 1e-6) ? (lin / sqrt(m * m + 1.0)) : lin;
}

[numthreads(8,8,1)]
void Reproject(uint3 id : SV_DispatchThreadID) {
    if (id.x >= CropW || id.y >= CropH) return;
    uint2 g = id.xy + uint2(OffX, OffY);
    float pw = max(1e-4, PaperWhite);
    uint show_border = Flags & 4u;
    bool has_cross_eye = (CrossFlags & 1u) != 0u;
    bool has_other_depth = (CrossFlags & 2u) != 0u;
    bool temporal_valid = (CrossFlags & 4u) != 0u;
    bool has_prev_depth = (CrossFlags & 8u) != 0u;
    bool has_curr_depth = (CrossFlags & 16u) != 0u;

    float4 o = Dst[g];
    float3 original = o.rgb;
    float3 out_rgb = original;

    float2 uv_curr = (float2(id.xy) + 0.5) / float2(float(CropW), float(CropH));
    float2 margin = float2(8.0 / max(1.0, float(CropW)), 8.0 / max(1.0, float(CropH)));
    float3 curr_comp = CompressRatio(original, pw);

    // ---- Shared current-frame depth read (used by both Temporal and Cross-Eye guards) ----
    bool curr_depth_ok = false;
    float inv_z_curr = 0.0;
    if (has_curr_depth) {
        int2 d_local = clamp(
            int2(floor(uv_curr * float2(float(DepthW), float(DepthH)))),
            int2(0, 0),
            int2(max(1, int(DepthW)) - 1, max(1, int(DepthH)) - 1)
        );
        float d_curr = Depth.Load(int3(int(DepthOffX) + d_local.x, int(DepthOffY) + d_local.y, 0));
        if (isfinite(d_curr)) {
            inv_z_curr = max(0.0, DepthA * d_curr + DepthB);
            curr_depth_ok = true;
        }
    }

    // ---- Temporal branch (same eye, previous frame via MotionVectors) ----
    float w_t = 0.0;
    float3 r_temp = float3(1.0, 1.0, 1.0);
    float mv_px = 0.0;
    float c_diff_t = 1.0;

    if (temporal_valid) {
        int2 mv_local = clamp(
            int2(floor(uv_curr * float2(float(MvW), float(MvH)))),
            int2(0, 0),
            int2(max(1, int(MvW)) - 1, max(1, int(MvH)) - 1)
        );
        float2 raw_mv = Motion.Load(int3(int(MvOffX) + mv_local.x, int(MvOffY) + mv_local.y, 0)).xy;
        bool mv_ok = all(isfinite(raw_mv)) && abs(raw_mv.x) <= 1e4 && abs(raw_mv.y) <= 1e4;
        float2 uv_prev = uv_curr + raw_mv * float2(MvScaleCropX, MvScaleCropY) + float2(OriginDeltaX, OriginDeltaY);
        float vtx = saturate(min(uv_prev.x, 1.0 - uv_prev.x) / max(margin.x, 1e-4));
        float vty = saturate(min(uv_prev.y, 1.0 - uv_prev.y) / max(margin.y, 1e-4));
        float valid_t = mv_ok ? (vtx * vty) : 0.0;

        if (valid_t > 1e-4) {
            float2 uv_clamped = saturate(uv_prev);
            float3 t_given = SrgbDecode(Src.SampleLevel(Linear, uv_clamped, 0.0).rgb);
            float3 t_shown = SrgbDecode(Proxy.SampleLevel(Linear, uv_clamped, 0.0).rgb);
            if (Luma(t_given) > 1e-5 || Luma(t_shown) <= 1e-3) {
                mv_px = length(raw_mv * float2(MvScaleCropX * float(CropW), MvScaleCropY * float(CropH)));
                float motion_w = has_cross_eye
                    ? saturate((mv_px - 1.0) / 4.0)
                    : saturate((mv_px - 1.5) / 5.0);

                // Previous-frame depth occlusion guard (blocks disoccluded background from pulling foreground NR ratios)
                float depth_ok_t = 1.0;
                if (has_prev_depth && curr_depth_ok) {
                    uint pd_w = 0u, pd_h = 0u;
                    PrevDepth.GetDimensions(pd_w, pd_h);
                    if (pd_w > 0u && pd_h > 0u) {
                        float2 pd_size = float2(float(pd_w), float(pd_h));
                        float2 p_f = uv_clamped * pd_size - 0.5;
                        int2 pd_max = int2(int(pd_w) - 1, int(pd_h) - 1);
                        int2 pd_c = clamp(int2(floor(uv_clamped * pd_size)), int2(0, 0), pd_max);
                        float iz_c = PrevDepth.Load(int3(pd_c, 0));
                        float z_ref_c = max(max(inv_z_curr, iz_c), 0.02);
                        float z_err_c = abs(inv_z_curr - iz_c) / z_ref_c;
                        float depth_ok_c = 1.0 - Smoother(z_err_c, 0.08, 0.22);

                        // 2x2 bilinear footprint guard (weighted by motion_w so static borders stay rock-solid)
                        int2 q0 = clamp(int2(floor(p_f)), int2(0, 0), pd_max);
                        int2 q1 = min(q0 + int2(1, 1), pd_max);
                        float iz00 = PrevDepth.Load(int3(q0.x, q0.y, 0));
                        float iz10 = PrevDepth.Load(int3(q1.x, q0.y, 0));
                        float iz01 = PrevDepth.Load(int3(q0.x, q1.y, 0));
                        float iz11 = PrevDepth.Load(int3(q1.x, q1.y, 0));
                        float iz_min = min(min(iz00, iz10), min(iz01, iz11));
                        float iz_max = max(max(iz00, iz10), max(iz01, iz11));
                        float e_lo = abs(inv_z_curr - iz_min) / max(max(inv_z_curr, iz_min), 0.02);
                        float e_hi = abs(inv_z_curr - iz_max) / max(max(inv_z_curr, iz_max), 0.02);
                        float z_err_quad = max(e_lo, e_hi);
                        float depth_ok_quad = 1.0 - motion_w * Smoother(z_err_quad, 0.12, 0.28);
                        depth_ok_t = depth_ok_c * depth_ok_quad;
                    }
                }

                c_diff_t = length(curr_comp - t_shown);
                float l_diff_t = abs(Luma(curr_comp) - Luma(t_shown));
                float t_move = has_cross_eye
                    ? Smoother(c_diff_t, 0.08, 0.24)
                    : Smoother(c_diff_t, 0.12, 0.30);
                float t_flash = has_cross_eye
                    ? Smoother(l_diff_t, 0.30, 0.65)
                    : Smoother(l_diff_t, 0.45, 0.85);
                float move_disocc = 1.0 - motion_w * t_move;
                float flash_guard = 1.0 - t_flash;
                w_t = valid_t * depth_ok_t * move_disocc * flash_guard;
                r_temp = (t_given + K_FLOOR) / (t_shown + K_FLOOR);
            }
        }
    }

    // ---- Cross-eye branch (other eye, same frame via Depth + stereo reprojection) ----
    float w_cross = 0.0;
    float3 r_cross = float3(1.0, 1.0, 1.0);

    if (has_cross_eye && curr_depth_ok) {
        {
            float2 uv_other = float2(
                CrossAx * uv_curr.x + CrossBx + CrossCx * inv_z_curr,
                CrossAy * uv_curr.y + CrossBy
            );
            float vxx = saturate(min(uv_other.x, 1.0 - uv_other.x) / max(margin.x, 1e-4));
            float vxy = saturate(min(uv_other.y, 1.0 - uv_other.y) / max(margin.y, 1e-4));
            float valid_x = vxx * vxy;
            if (valid_x > 1e-4) {
                float2 uv_x_clamped = saturate(uv_other);
                float depth_ok = 1.0;
                if (has_other_depth) {
                    int od_max_x = max(1, int(OtherDepthW)) - 1;
                    int od_max_y = max(1, int(OtherDepthH)) - 1;
                    int2 od_local = clamp(
                        int2(floor(uv_x_clamped * float2(float(OtherDepthW), float(OtherDepthH)))),
                        int2(0, 0),
                        int2(od_max_x, od_max_y)
                    );
                    float d_other = OtherDepth.Load(int3(int(OtherDepthOffX) + od_local.x, int(OtherDepthOffY) + od_local.y, 0));
                    if (isfinite(d_other)) {
                        float inv_z_other = max(0.0, DepthA * d_other + DepthB);
                        float z_ref = max(max(inv_z_curr, inv_z_other), 0.02);
                        float z_err = abs(inv_z_curr - inv_z_other) / z_ref;
                        depth_ok = 1.0 - Smoother(z_err, 0.06, 0.18);

                        // 3-tap horizontal depth cliff guard (prevents bilinear bleed across stereo edges)
                        int od_lx = max(0, od_local.x - 1);
                        int od_rx = min(od_max_x, od_local.x + 1);
                        float d_ol = OtherDepth.Load(int3(int(OtherDepthOffX) + od_lx, int(OtherDepthOffY) + od_local.y, 0));
                        float d_or = OtherDepth.Load(int3(int(OtherDepthOffX) + od_rx, int(OtherDepthOffY) + od_local.y, 0));
                        if (isfinite(d_ol) && isfinite(d_or)) {
                            float iz_ol = max(0.0, DepthA * d_ol + DepthB);
                            float iz_or = max(0.0, DepthA * d_or + DepthB);
                            float e_ol = abs(inv_z_curr - iz_ol) / max(max(inv_z_curr, iz_ol), 0.02);
                            float e_or = abs(inv_z_curr - iz_or) / max(max(inv_z_curr, iz_or), 0.02);
                            depth_ok *= (1.0 - Smoother(max(e_ol, e_or), 0.12, 0.28));
                        } else {
                            depth_ok = 0.0;
                        }
                    } else {
                        depth_ok = 0.0;
                    }
                }
                if (depth_ok > 1e-4) {
                    float3 x_given = SrgbDecode(OtherSrc.SampleLevel(Linear, uv_x_clamped, 0.0).rgb);
                    float3 x_shown = SrgbDecode(OtherProxy.SampleLevel(Linear, uv_x_clamped, 0.0).rgb);
                    if (Luma(x_given) > 1e-5 || Luma(x_shown) <= 1e-3) {
                        float c_diff_x = length(curr_comp - x_shown);
                        float color_ok_x = 1.0 - Smoother(c_diff_x, 0.12, 0.30);
                        w_cross = valid_x * depth_ok * color_ok_x;
                        r_cross = (x_given + K_FLOOR) / (x_shown + K_FLOOR);
                    }
                }
            }
        }
    }

    // ---- Hybrid combine: temporal where static, cross-eye where moving/disoccluded ----
    float pref_x = temporal_valid
        ? max(saturate((mv_px - 1.0) / 4.0), Smoother(c_diff_t, 0.06, 0.22))
        : 1.0;
    float wt_eff = w_t * (1.0 - pref_x * w_cross);
    float wx_eff = w_cross * (pref_x + (1.0 - pref_x) * (1.0 - w_t));
    float w_sum = wt_eff + wx_eff;
    float total_conf = saturate(w_t + w_cross - w_t * w_cross);

    if (w_sum > 1e-4 && total_conf > 1e-4) {
        float3 ratio = (r_temp * wt_eff + r_cross * wx_eff) / w_sum;
        float3 before = max(0.0.xxx, original) / pw;
        float3 res = (before + K_FLOOR) * ratio - K_FLOOR;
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
        float strength = max(0.0, ColorStrength) * edge * total_conf;
        out_rgb = max(0.0.xxx, original + (c - original) * strength);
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

#[cfg(test)]
mod shader_parity;
