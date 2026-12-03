// Static-mesh variant of sight_reflex_vs.hlsl for sight attachments (reflex/holo sights are
// separate static meshes). The engine's static reticle VS (game 2.5: 1197D4B617D23877, 6230 bytes)
// is the skinned one without bone skinning; everything else, including the outputs, is the same.

cbuffer MaterialModifiers  : register(b7, space0) { float4 _15_m0[32]; };
cbuffer GlobalShaderConsts : register(b0, space0) { float4 _20_m0[33]; };
cbuffer CameraShaderConsts : register(b1, space0) { float4 _25_m0[53]; };
cbuffer FrequentVertex     : register(b5, space0) { float4 _30_m0[7];  };

struct VSIn {
    float3 POSITION                 : POSITION0;
    float2 TEXCOORD                 : TEXCOORD0;
    float3 NORMAL                   : NORMAL0;
    float4 TANGENT                  : TANGENT0;
    float4 COLOR                    : COLOR0;
    float2 TEXCOORD_1               : TEXCOORD1;
    float4 INSTANCE_TRANSFORM[3]    : INSTANCE_TRANSFORM0;
    uint   vertexId                 : SV_VertexID;
};

struct VSOut {
    float4 pos  : SV_Position;
    float4 t0   : TEXCOORD0;
    float4 t1   : TEXCOORD1;
    float4 t2   : TEXCOORD2;
    float4 t3   : TEXCOORD3;
    float4 t4   : TEXCOORD4;
    float  clip : SV_ClipDistance0;
};

VSOut main(VSIn IN) {
    VSOut OUT;

    const uint4 rebase = asuint(_25_m0[38]);

    // Dequantise. _30_m0[4] is the bounding box, _30_m0[5] its corner.
    const float3 lp = (_30_m0[4].xyz * IN.POSITION) + _30_m0[5].xyz;

    // Static mesh: no skinning, the bone matrix is the identity.
    const float4 m0 = float4(1.0f, 0.0f, 0.0f, 0.0f);
    const float4 m1 = float4(0.0f, 1.0f, 0.0f, 0.0f);
    const float4 m2 = float4(0.0f, 0.0f, 1.0f, 0.0f);
    const float3 sp = lp;

    // Instance placement. The translation is int32 fixed point at 1/131072, rebased per frame.
    const float3 ip = float3(
        dot(float3(IN.INSTANCE_TRANSFORM[0].x, IN.INSTANCE_TRANSFORM[0].y, IN.INSTANCE_TRANSFORM[0].z), sp)
            + float(int(asuint(IN.INSTANCE_TRANSFORM[0].w) - rebase.x)) * 7.62939453125e-06f,
        dot(float3(IN.INSTANCE_TRANSFORM[1].x, IN.INSTANCE_TRANSFORM[1].y, IN.INSTANCE_TRANSFORM[1].z), sp)
            + float(int(asuint(IN.INSTANCE_TRANSFORM[1].w) - rebase.y)) * 7.62939453125e-06f,
        dot(float3(IN.INSTANCE_TRANSFORM[2].x, IN.INSTANCE_TRANSFORM[2].y, IN.INSTANCE_TRANSFORM[2].z), sp)
            + float(int(asuint(IN.INSTANCE_TRANSFORM[2].w) - rebase.z)) * 7.62939453125e-06f);

    const float3 wp = _25_m0[37].xyz + ip;
    // Keep the short eye-to-lens vector in camera-relative coordinates BEFORE
    // interpolation. Adding the city's large world origin, interpolating, and
    // subtracting the eye again in the PS quantises a 5 cm ray into visible UV
    // steps. `precise` prevents reassociation back into that lossy expression.
    precise float3 eyeOffset = _25_m0[37].xyz - _25_m0[36].xyz;
    precise float3 eyeRay = ip + eyeOffset;

    // The skin+instance rotation, applied to the tangent frame.
    const float3x3 R = float3x3(
        float3(dot(float3(IN.INSTANCE_TRANSFORM[0].x, IN.INSTANCE_TRANSFORM[0].y, IN.INSTANCE_TRANSFORM[0].z), m0.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[0].x, IN.INSTANCE_TRANSFORM[0].y, IN.INSTANCE_TRANSFORM[0].z), m1.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[0].x, IN.INSTANCE_TRANSFORM[0].y, IN.INSTANCE_TRANSFORM[0].z), m2.xyz)),
        float3(dot(float3(IN.INSTANCE_TRANSFORM[1].x, IN.INSTANCE_TRANSFORM[1].y, IN.INSTANCE_TRANSFORM[1].z), m0.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[1].x, IN.INSTANCE_TRANSFORM[1].y, IN.INSTANCE_TRANSFORM[1].z), m1.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[1].x, IN.INSTANCE_TRANSFORM[1].y, IN.INSTANCE_TRANSFORM[1].z), m2.xyz)),
        float3(dot(float3(IN.INSTANCE_TRANSFORM[2].x, IN.INSTANCE_TRANSFORM[2].y, IN.INSTANCE_TRANSFORM[2].z), m0.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[2].x, IN.INSTANCE_TRANSFORM[2].y, IN.INSTANCE_TRANSFORM[2].z), m1.xyz),
               dot(float3(IN.INSTANCE_TRANSFORM[2].x, IN.INSTANCE_TRANSFORM[2].y, IN.INSTANCE_TRANSFORM[2].z), m2.xyz)));

    const float3 nL = (IN.NORMAL  * 2.0f) - 1.0f;
    const float3 tL = (IN.TANGENT.xyz * 2.0f) - 1.0f;
    const float  hL = (IN.TANGENT.w   * 2.0f) - 1.0f;
    const float3 bL = cross(nL, tL) * hL;

    // Keep the UNNORMALISED transformed axes: their length is the skinning scale, and that is
    // exactly the factor between local and world size. Throwing it away (which the first version
    // did, by normalising immediately) is what made the reticle too small -- and, by the same
    // factor, over-reactive to head movement, since the dot travels eye_offset / size.
    const float3 tWraw = mul(R, tL);
    const float3 bWraw = mul(R, bL);
    const float3 nW = normalize(mul(R, nL));
    const float3 bW = normalize(bWraw);
    const float3 tW = normalize(tWraw);

    if ((_15_m0[1].x > 0.5f) && (asuint(_20_m0[31]).y == 2u)) {
        OUT.pos = float4(0.0f, 0.0f, 0.0f, 1.0f);
    } else {
        OUT.pos = float4(dot(_25_m0[28].xyz, ip) + _25_m0[28].w,
                         dot(_25_m0[29].xyz, ip) + _25_m0[29].w,
                         dot(_25_m0[30].xyz, ip) + _25_m0[30].w,
                         dot(_25_m0[31].xyz, ip) + _25_m0[31].w);
    }

    OUT.t0 = float4(IN.TEXCOORD.x, IN.TEXCOORD.y, dot(_25_m0[26].xyz, ip) + _25_m0[26].w, 0.0f);

    // THE ADDITION. The glass, measured along its own uv axes, in world units. The pixel shader
    // reads it from here. This slot carried the vertex colour, which the reticle's pixel shader
    // never reads -- its input signature marks TEXCOORD1 as entirely unused -- and only the one
    // pipeline that pairs this vertex shader with that pixel shader is ever patched, so no other
    // material can be affected by the reuse.
    // World size of ONE UV UNIT along each glass axis. Read off the actual vertex data rather
    // than assumed -- three assumptions in a row were wrong here, and the buffer settles it:
    //
    //   vertex  uv        normalised position        local position (mm)
    //     v1  (0,0)   (-0.996, +1.000, -0.995)   (-12.85, -0.30, +12.97)
    //     v2  (1,0)   (+1.000, -0.923, -1.000)   (+12.70, -0.49, +12.90)
    //     v3  (0,1)   (-1.000, +0.923, +1.000)   (-12.90, -0.31, +39.50)
    //
    // Two facts come out of it. POSITION is SNORM16, so it arrives in [-1,+1] and the box spans
    // TWICE _30_m0[4] -- 25.6 x 26.5 mm, a normal reflex window -- while _30_m0[5] is its CENTRE,
    // not its corner. And the uv does run the full 0..1 across the quad, which is what the
    // ratio-from-centre attempt (the one that came out deformed) was trying to establish.
    //
    // So the size per uv unit is 2 * box, measured along the glass axes, and that is understated
    // by exactly 2.00x by the first version -- the missing factor behind "too small to aim with".
    const float3 extent = 2.0f * _30_m0[4].xyz;

    // THE SIGHT'S OPTICAL AXIS, and it needs no new channel -- it is already in the data.
    //
    // The window mesh is a slab: 25.6 x 0.2 x 26.5 mm. The THIN axis is the one you look along,
    // so it is the optical axis by construction, and which of the three it is comes from the
    // bounding box rather than from a constant. The instance transform (already read here) then
    // carries it into the world.
    //
    // The pixel shader was collimating along the interpolated vertex NORMAL instead. That normal
    // carries the mesh's authored tilt: from the vertex buffer, u runs 25.55 mm while y drifts
    // 0.19 mm, a 0.43 degree rotation about the vertical -- 15 cm sideways at 20 m, which is
    // exactly the "dot sits slightly right of the barrel" that was reported.
    //
    // Only TWO numbers need to travel: the axis expressed in the glass's own tangent frame.
    // Both fit in the half of TEXCOORD1 that the size measurement left free.
    float3 axisL = float3(1.0f, 0.0f, 0.0f);
    const float3 e = _30_m0[4].xyz;
    if (e.y <= e.x && e.y <= e.z)      axisL = float3(0.0f, 1.0f, 0.0f);
    else if (e.z <= e.x && e.z <= e.y) axisL = float3(0.0f, 0.0f, 1.0f);
    if (dot(axisL, nL) < 0.0f) axisL = -axisL;          // point it the same way as the normal
    const float3 boreW = normalize(mul(R, axisL));
    const float  bn = dot(boreW, nW);
    const float2 bore = (abs(bn) > 1e-4f)
        ? float2(dot(boreW, tW) / bn, dot(boreW, bW) / bn)
        : float2(0.0f, 0.0f);                           // degenerate: fall back to the normal

    OUT.t1 = float4(length(extent * tL) * length(tWraw),
                    length(extent * bL) * length(bWraw),
                    bore.x, bore.y);

    OUT.t2 = float4(nW, bW.x);
    OUT.t3 = float4(bW.y, bW.z, tW.x, tW.y);
    OUT.t4 = float4(tW.z, eyeRay);
    OUT.clip = dot(_25_m0[50], float4(wp, 1.0f));
    return OUT;
}
