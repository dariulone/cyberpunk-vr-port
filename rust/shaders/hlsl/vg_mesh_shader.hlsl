// Stage 9: Native D3D12 Amplification Shader (as_6_5) + Mesh Shader (ms_6_5) + G-Buffer Pixel Shader (ps_6_5).
// Strictly adheres to Microsoft DirectX Mesh Shader + View Instancing spec:
//   - SV_ViewID is used ONLY in the Mesh Shader (disallowed in AS).
//   - SetMeshOutputCounts and triangle connectivity indices are 100% view-invariant across eyes.
//   - Vertex clip positions use cb_frame.eyes[view_id].view_proj and per-primitive SV_CullPrimitive
//     suppresses clusters invisible in that eye (eye_mask).

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer MeshRoot : register(b1) {
    uint vis_cluster_count;
    uint pad_m1;
    uint pad_m2;
    uint pad_m3;
};

StructuredBuffer<VgInstance>       t_instances        : register(t0);
StructuredBuffer<VgCluster>        t_clusters         : register(t1);
StructuredBuffer<VgVisibleCluster> t_visible_clusters : register(t2);
StructuredBuffer<VgVertex>         t_vertices         : register(t3);
StructuredBuffer<uint>             t_cluster_remap    : register(t4);
ByteAddressBuffer                  t_local_indices    : register(t5);

static const uint AS_GROUP_SIZE = 32u;
static const uint MS_MAX_VERTS  = 64u;
static const uint MS_MAX_TRIS   = 124u;

struct AmpPayload {
    uint vis_indices[AS_GROUP_SIZE];
};

groupshared AmpPayload s_payload;

// Optional Amplification Shader: compacts a batch of 32 visible cluster candidates into exact surviving Mesh groups.
[numthreads(AS_GROUP_SIZE, 1, 1)]
void amp_main(uint3 dtid : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID) {
    bool valid = (dtid.x < vis_cluster_count);
    uint visible = 0u;
    if (valid) {
        VgVisibleCluster vc = t_visible_clusters[dtid.x];
        visible = (vc.eye_mask != 0u) ? 1u : 0u;
    }
    uint lane_offset = WavePrefixCountBits(visible != 0u);
    if (visible != 0u) {
        s_payload.vis_indices[lane_offset] = dtid.x;
    }
    uint total = WaveActiveCountBits(visible != 0u);
    DispatchMesh(total, 1u, 1u, s_payload);
}

struct MsVertexOut {
    float4 pos_clip   : SV_Position;
    float3 world_nrm  : NORMAL0;
    float2 uv         : TEXCOORD0;
    float4 prev_clip  : TEXCOORD1;
    float4 curr_clip  : TEXCOORD2;
    nointerpolation uint material_id : TEXCOORD3;
    nointerpolation uint cluster_id  : TEXCOORD4;
};

struct MsPrimOut {
    bool cull : SV_CullPrimitive;
};

uint ms_load_u8(uint byte_idx) {
    uint word = t_local_indices.Load(byte_idx & ~3u);
    return (word >> ((byte_idx & 3u) * 8u)) & 0xFFu;
}

// Standalone Mesh Shader (works with direct/indirect DispatchMesh(vis_count, 1, 1) without AS double-cull)
[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void mesh_main(
    uint3 gid  : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    uint  view_id : SV_ViewID,
    out vertices   MsVertexOut verts[MS_MAX_VERTS],
    out indices    uint3       tris[MS_MAX_TRIS],
    out primitives MsPrimOut   prims[MS_MAX_TRIS])
{
    VgVisibleCluster vc = t_visible_clusters[gid.x];
    VgCluster cl = t_clusters[vc.cluster_id];
    VgInstance inst = t_instances[vc.instance_id];

    // Strict Mesh Shader output limit contract: never silently truncate an oversized cluster!
    bool valid_cluster = (cl.vertex_count <= MS_MAX_VERTS && cl.triangle_count <= MS_MAX_TRIS
                       && cl.vertex_count > 0u && cl.triangle_count > 0u);
    uint v_cnt = valid_cluster ? cl.vertex_count : 0u;
    uint t_cnt = valid_cluster ? cl.triangle_count : 0u;
    // View-invariant single SetMeshOutputCounts per D3D12 Mesh Shader View Instancing spec
    SetMeshOutputCounts(v_cnt, t_cnt);
    if (!valid_cluster) return;

    VgEyeCamera eye = cb_frame.eyes[min(view_id, 1u)];
    bool cull_eye = ((vc.eye_mask & (1u << min(view_id, 1u))) == 0u);

    if (gtid.x < v_cnt) {
        uint gv = t_cluster_remap[cl.vertex_offset + gtid.x];
        VgVertex v = t_vertices[gv];
        float3 wp = vg_mul_world(v.pos, inst.world);
        float3 prev_wp = vg_mul_world(v.pos, inst.prev_world);
        float4 clip = mul(float4(wp, 1.0f), eye.view_proj);
        float4 prev_clip = mul(float4(prev_wp, 1.0f), eye.prev_view_proj);

        // Normal transform (upper 3x3)
        float3 wn = normalize(mul(float4(v.normal, 0.0f), inst.world).xyz);

        MsVertexOut vo;
        vo.pos_clip    = clip;
        vo.world_nrm   = wn;
        vo.uv          = v.uv;
        vo.prev_clip   = prev_clip;
        vo.curr_clip   = clip;
        vo.material_id = vc.material_id;
        vo.cluster_id  = vc.cluster_id;
        verts[gtid.x]  = vo;
    }

    if (gtid.x < t_cnt) {
        uint base = cl.index_offset + gtid.x * 3u;
        uint i0 = min(ms_load_u8(base + 0u), v_cnt - 1u);
        uint i1 = min(ms_load_u8(base + 1u), v_cnt - 1u);
        uint i2 = min(ms_load_u8(base + 2u), v_cnt - 1u);
        // View-invariant index connectivity
        tris[gtid.x] = uint3(i0, i1, i2);
        prims[gtid.x].cull = cull_eye;
    }
}

// Amplification-fed Mesh Shader variant
[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void mesh_from_amp(
    uint3 gid  : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    uint  view_id : SV_ViewID,
    in  payload    AmpPayload  payload,
    out vertices   MsVertexOut verts[MS_MAX_VERTS],
    out indices    uint3       tris[MS_MAX_TRIS],
    out primitives MsPrimOut   prims[MS_MAX_TRIS])
{
    uint vis_idx = payload.vis_indices[gid.x];
    VgVisibleCluster vc = t_visible_clusters[vis_idx];
    VgCluster cl = t_clusters[vc.cluster_id];
    VgInstance inst = t_instances[vc.instance_id];

    bool valid_cluster = (cl.vertex_count <= MS_MAX_VERTS && cl.triangle_count <= MS_MAX_TRIS
                       && cl.vertex_count > 0u && cl.triangle_count > 0u);
    uint v_cnt = valid_cluster ? cl.vertex_count : 0u;
    uint t_cnt = valid_cluster ? cl.triangle_count : 0u;
    SetMeshOutputCounts(v_cnt, t_cnt);
    if (!valid_cluster) return;

    VgEyeCamera eye = cb_frame.eyes[min(view_id, 1u)];
    bool cull_eye = ((vc.eye_mask & (1u << min(view_id, 1u))) == 0u);

    if (gtid.x < v_cnt) {
        uint gv = t_cluster_remap[cl.vertex_offset + gtid.x];
        VgVertex v = t_vertices[gv];
        float3 wp = vg_mul_world(v.pos, inst.world);
        float3 prev_wp = vg_mul_world(v.pos, inst.prev_world);
        float4 clip = mul(float4(wp, 1.0f), eye.view_proj);
        float4 prev_clip = mul(float4(prev_wp, 1.0f), eye.prev_view_proj);
        float3 wn = normalize(mul(float4(v.normal, 0.0f), inst.world).xyz);

        MsVertexOut vo;
        vo.pos_clip    = clip;
        vo.world_nrm   = wn;
        vo.uv          = v.uv;
        vo.prev_clip   = prev_clip;
        vo.curr_clip   = clip;
        vo.material_id = vc.material_id;
        vo.cluster_id  = vc.cluster_id;
        verts[gtid.x]  = vo;
    }

    if (gtid.x < t_cnt) {
        uint base = cl.index_offset + gtid.x * 3u;
        uint i0 = min(ms_load_u8(base + 0u), v_cnt - 1u);
        uint i1 = min(ms_load_u8(base + 1u), v_cnt - 1u);
        uint i2 = min(ms_load_u8(base + 2u), v_cnt - 1u);
        tris[gtid.x] = uint3(i0, i1, i2);
        prims[gtid.x].cull = cull_eye;
    }
}

struct GBufferOut {
    float4 mrt0_albedo_metal : SV_Target0; // R10G10B10A2_UNORM (REDengine G-buffer 0)
    float4 mrt1_normal_rough : SV_Target1; // R10G10B10A2_UNORM (REDengine G-buffer 1)
    float4 mrt2_emissive_id  : SV_Target2; // R8G8B8A8_UNORM    (REDengine G-buffer 2)
    float2 mrt3_velocity     : SV_Target3; // R16G16_FLOAT      (REDengine Velocity)
};

GBufferOut ps_gbuffer(MsVertexOut pin) {
    float3 n = normalize(pin.world_nrm);
    // Deterministic procedural PBR albedo matching Stage 10 Visibility Buffer resolve bit-for-bit!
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
