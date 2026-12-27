// Early GPU-Driven Upstream Path: Stereo View-Instanced Depth-Only Mega-Buffer Vertex Shader (vs_6_6)
// Draws ALL visible persistent Stage 3 Depth-Prepass static objects in ONE ExecuteIndirect call
// (2 views via SV_ViewID -> Left & Right SBS viewports simultaneously, zero PS, zero per-object CPU draws!).

#include "vg_common.hlsli"

struct VgSceneInstance {
    row_major float4x4 world;
    float3 aabb_min;
    float  bounding_radius;
    float3 aabb_max;
    float  lod_error_max;
    uint   mega_index_start;
    uint   mega_index_count;
    uint   mega_base_vertex;
    uint   flags;
    uint   slot_id;
    uint   cluster_count;
    uint   _pad0;
    uint   _pad1;
};

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer DepthIndirectRoot : register(b1) {
    uint instance_slot;
    uint _pad0;
    uint _pad1;
    uint _pad2;
};

StructuredBuffer<VgSceneInstance> t_scene_instances : register(t0);
StructuredBuffer<VgVertex>        t_mega_verts      : register(t1);

float4 vs_depth_only(uint vertex_id : SV_VertexID, uint view_id : SV_ViewID) : SV_Position {
    VgSceneInstance inst = t_scene_instances[instance_slot];
    VgVertex v = t_mega_verts[vertex_id];
    float3 wp = vg_mul_world(v.pos, inst.world);
    return mul(float4(wp, 1.0f), cb_frame.eyes[view_id & 1u].view_proj);
}
