// Stage 10: Hardware Visibility Buffer Pass (vs_6_6 + ps_6_6)
// Writes 64-bit Visibility Word = (uint64_t(asuint(reverseZ_depth)) << 32) | ((vis_cluster_idx + 1) << 8) | local_tri_id
// atomically via SM 6.6 InterlockedMax so Hardware and Stage 11 Software Rasterizer merge seamlessly!

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer VisPassRoot : register(b1) {
    uint eye_index;
    uint vis_width;
    uint vis_height;
    uint filter_hw_only; // 1 = skip clusters tagged for SW raster (vc.flags == 1)
};

StructuredBuffer<VgInstance>       t_instances        : register(t0);
StructuredBuffer<VgCluster>        t_clusters         : register(t1);
StructuredBuffer<VgVisibleCluster> t_visible_clusters : register(t2);
StructuredBuffer<VgVertex>         t_vertices         : register(t3);
StructuredBuffer<uint>             t_cluster_remap    : register(t4);
ByteAddressBuffer                  t_local_indices    : register(t5);

// 64-bit visibility buffer in mandatory SM 6.6 RWByteAddressBuffer (8 bytes/pixel: (y * vis_width + x) * 8)
RWByteAddressBuffer u_vis_buffer : register(u0);

uint vb_load_u8(uint byte_idx) {
    uint word = t_local_indices.Load(byte_idx & ~3u);
    return (word >> ((byte_idx & 3u) * 8u)) & 0xFFu;
}

struct VisVsOut {
    float4 pos_clip        : SV_Position;
    nointerpolation uint vis_cluster_idx : TEXCOORD0;
    nointerpolation uint local_tri_id    : TEXCOORD1;
};

// Drawn with DrawInstanced(124 * 3, visible_cluster_count, 0, 0) -- one instance per visible cluster!
VisVsOut vs_visbuffer(uint vertex_id : SV_VertexID, uint instance_id : SV_InstanceID) {
    VisVsOut o;
    o.pos_clip = float4(0.0f, 0.0f, 0.0f, 0.0f);
    o.vis_cluster_idx = instance_id;
    o.local_tri_id = vertex_id / 3u;

    VgVisibleCluster vc = t_visible_clusters[instance_id];
    if (((vc.eye_mask & (1u << eye_index)) == 0u) || (filter_hw_only != 0u && vc.flags != 0u)) {
        // Degenerate discard outside clip volume
        o.pos_clip = float4(2.0f, 2.0f, 2.0f, 1.0f);
        return o;
    }

    VgCluster cl = t_clusters[vc.cluster_id];
    uint tri = vertex_id / 3u;
    if (tri >= cl.triangle_count) {
        o.pos_clip = float4(2.0f, 2.0f, 2.0f, 1.0f);
        return o;
    }

    uint local_v = vb_load_u8(cl.index_offset + vertex_id);
    uint gv = t_cluster_remap[cl.vertex_offset + local_v];
    VgVertex v = t_vertices[gv];
    VgInstance inst = t_instances[vc.instance_id];
    float3 wp = vg_mul_world(v.pos, inst.world);
    o.pos_clip = mul(float4(wp, 1.0f), cb_frame.eyes[eye_index].view_proj);
    return o;
}

void ps_visbuffer(VisVsOut pin) {
    uint2 px = uint2(pin.pos_clip.xy);
    if (px.x >= vis_width || px.y >= vis_height) return;

    float z = saturate(pin.pos_clip.z);
    // Reverse-Z: larger float z = closer -> unsigned asuint(z) preserves exact numeric order for z in [0, 1]!
    // Bit 7 of low byte = 0 => Hardware rasterizer winner (tri_id uses bits 0..6, supporting up to 128 tris/cluster).
    uint64_t depth_hi = uint64_t(asuint(z)) << 32;
    uint64_t payload  = (uint64_t(pin.vis_cluster_idx + 1u) << 8) | uint64_t(pin.local_tri_id & 0x7Fu);
    uint64_t packed   = depth_hi | payload;

    uint byte_off = (px.y * vis_width + px.x) * 8u;
    u_vis_buffer.InterlockedMax64(byte_off, packed);
}
