// Stages 2 & 5: Indexed Geometry Reference G-Buffer Pass (vs_6_5 + ps_6_5) with SV_ViewID Stereo View Instancing.
// Used as the exact bit-level reference against Stage 2 replay, Stage 5 ExecuteIndirect(DRAW_INDEXED),
// Stage 9 Mesh Shader (vg_mesh_shader.hlsl), and Stages 10-11 Visibility Buffer Resolve (vg_material_resolve.hlsl).

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer DrawRoot : register(b1) {
    uint instance_id;
    uint material_id;
    uint cluster_id;
    uint pad0;
};

StructuredBuffer<VgInstance> t_instances : register(t0);

struct VsIn {
    float3 pos     : POSITION;
    float3 normal  : NORMAL;
    float2 uv      : TEXCOORD0;
    float4 tangent : TANGENT;
};

struct VsOut {
    float4 pos_clip   : SV_Position;
    float3 world_nrm  : NORMAL0;
    float2 uv         : TEXCOORD0;
    float4 prev_clip  : TEXCOORD1;
    float4 curr_clip  : TEXCOORD2;
    nointerpolation uint material_id : TEXCOORD3;
    nointerpolation uint cluster_id  : TEXCOORD4;
};

VsOut vs_gbuffer(VsIn vin, uint view_id : SV_ViewID) {
    VgInstance inst = t_instances[instance_id];
    VgEyeCamera eye = cb_frame.eyes[min(view_id, 1u)];

    float3 wp = vg_mul_world(vin.pos, inst.world);
    float3 prev_wp = vg_mul_world(vin.pos, inst.prev_world);
    float4 clip = mul(float4(wp, 1.0f), eye.view_proj);
    float4 prev_clip = mul(float4(prev_wp, 1.0f), eye.prev_view_proj);
    float3 wn = normalize(mul(float4(vin.normal, 0.0f), inst.world).xyz);

    VsOut o;
    o.pos_clip    = clip;
    o.world_nrm   = wn;
    o.uv          = vin.uv;
    o.prev_clip   = prev_clip;
    o.curr_clip   = clip;
    o.material_id = material_id;
    o.cluster_id  = cluster_id;
    return o;
}

struct GBufferOut {
    float4 mrt0_albedo_metal : SV_Target0;
    float4 mrt1_normal_rough : SV_Target1;
    float4 mrt2_emissive_id  : SV_Target2;
    float2 mrt3_velocity     : SV_Target3;
};

GBufferOut ps_gbuffer(VsOut pin) {
    float3 n = normalize(pin.world_nrm);
    float checker = ((uint(floor(pin.uv.x * 4.0f)) ^ uint(floor(pin.uv.y * 4.0f))) & 1u) ? 0.82f : 0.42f;
    float3 base_col = (pin.material_id == 1u)
        ? float3(0.14f, 0.55f, 0.85f) * checker
        : float3(0.62f, 0.58f, 0.54f) * checker;
    float metal = (pin.material_id == 1u) ? 0.8f : 0.15f;
    float rough = (pin.material_id == 1u) ? 0.22f : 0.65f;

    float2 cur_ndc  = pin.curr_clip.xy / max(abs(pin.curr_clip.w), 1e-6f);
    float2 prev_ndc = pin.prev_clip.xy / max(abs(pin.prev_clip.w), 1e-6f);
    float2 velocity = (cur_ndc - prev_ndc) * float2(0.5f, -0.5f);

    GBufferOut o;
    o.mrt0_albedo_metal = float4(base_col, metal);
    o.mrt1_normal_rough = float4(n * 0.5f + 0.5f, rough);
    o.mrt2_emissive_id  = float4(float(pin.material_id & 255u) / 255.0f, float(pin.cluster_id & 255u) / 255.0f, 0.0f, 1.0f);
    o.mrt3_velocity     = velocity;
    return o;
}
