// Stage 11: Hybrid Compute Micro-Triangle Software Rasterizer (cs_6_6)
// Exact 24.8 fixed-point subpixel rasterization with D3D12 Top-Left Fill Rule,
// strict per-eye scissor clamping (zero cross-eye seam writes!), and SM 6.6 64-bit InterlockedMax
// into the exact same shared Visibility Buffer written by vg_visbuffer_hw.hlsl!

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer SwRasterRoot : register(b1) {
    uint eye_index;
    uint vis_width;
    uint vis_height;
    uint visible_cluster_count;
};

StructuredBuffer<VgInstance>       t_instances        : register(t0);
StructuredBuffer<VgCluster>        t_clusters         : register(t1);
StructuredBuffer<VgVisibleCluster> t_visible_clusters : register(t2);
StructuredBuffer<VgVertex>         t_vertices         : register(t3);
StructuredBuffer<uint>             t_cluster_remap    : register(t4);
ByteAddressBuffer                  t_local_indices    : register(t5);

RWByteAddressBuffer u_vis_buffer : register(u0);
RWByteAddressBuffer u_sw_stats   : register(u1); // [0] sw_tris_rasterized, [4] sw_pixels_written, [8] sw_tris_clipped_fallback

uint sw_load_u8(uint byte_idx) {
    uint word = t_local_indices.Load(byte_idx & ~3u);
    return (word >> ((byte_idx & 3u) * 8u)) & 0xFFu;
}

// One threadgroup per visible micro-triangle cluster, 1 thread per triangle (up to 128 tris/cluster)
[numthreads(128, 1, 1)]
void sw_raster_micro_tris(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint vis_idx = gid.x;
    if (vis_idx >= visible_cluster_count) return;

    VgVisibleCluster vc = t_visible_clusters[vis_idx];
    // Only process clusters classified for SW micro-triangle rasterization AND visible to this eye!
    if (vc.flags == 0u || ((vc.eye_mask & (1u << eye_index)) == 0u)) return;

    VgCluster cl = t_clusters[vc.cluster_id];
    uint tri_id = gtid.x;
    if (tri_id >= cl.triangle_count) return;

    VgInstance inst = t_instances[vc.instance_id];
    VgEyeCamera eye = cb_frame.eyes[eye_index];

    uint base = cl.index_offset + tri_id * 3u;
    uint gv0 = t_cluster_remap[cl.vertex_offset + sw_load_u8(base + 0u)];
    uint gv1 = t_cluster_remap[cl.vertex_offset + sw_load_u8(base + 1u)];
    uint gv2 = t_cluster_remap[cl.vertex_offset + sw_load_u8(base + 2u)];

    float4 c0 = mul(float4(vg_mul_world(t_vertices[gv0].pos, inst.world), 1.0f), eye.view_proj);
    float4 c1 = mul(float4(vg_mul_world(t_vertices[gv1].pos, inst.world), 1.0f), eye.view_proj);
    float4 c2 = mul(float4(vg_mul_world(t_vertices[gv2].pos, inst.world), 1.0f), eye.view_proj);

    // Near-plane guard: any triangle crossing w <= near is left to HW rasterizer
    float near_g = max(eye.eye_pos.w * 0.5f, 1e-4f);
    if (c0.w <= near_g || c1.w <= near_g || c2.w <= near_g) {
        u_sw_stats.InterlockedAdd(8u, 1u);
        return;
    }

    float3 ndc0 = c0.xyz / c0.w;
    float3 ndc1 = c1.xyz / c1.w;
    float3 ndc2 = c2.xyz / c2.w;

    // Convert NDC to pixel coordinates (D3D12 pixel center at integer + 0.5)
    float2 s0 = float2((ndc0.x * 0.5f + 0.5f) * float(vis_width),  (0.5f - ndc0.y * 0.5f) * float(vis_height));
    float2 s1 = float2((ndc1.x * 0.5f + 0.5f) * float(vis_width),  (0.5f - ndc1.y * 0.5f) * float(vis_height));
    float2 s2 = float2((ndc2.x * 0.5f + 0.5f) * float(vis_width),  (0.5f - ndc2.y * 0.5f) * float(vis_height));

    // Snap vertices to exact 24.8 subpixel fixed-point grid (identical to D3D12 hardware 8-bit subpixel precision!)
    // Shift by -0.5 pixel so integer pixel centers map to exact integer coordinates (px << 8).
    int2 p0 = int2(round((s0 - 0.5f) * 256.0f));
    int2 p1 = int2(round((s1 - 0.5f) * 256.0f));
    int2 p2 = int2(round((s2 - 0.5f) * 256.0f));

    // Edge vectors (clockwise in D3D screen space with Y down => positive signed area for front-facing CW)
    int2 e01 = p1 - p0;
    int2 e12 = p2 - p1;
    int2 e20 = p0 - p2;

    // 64-bit exact integer cross product (avoids 32-bit overflow even on huge off-screen triangles!)
    int64_t area2 = int64_t(e01.x) * int64_t(p2.y - p0.y) - int64_t(e01.y) * int64_t(p2.x - p0.x);

    // Handle winding: respect CW vs CCW front-face convention, mirrored instances, and two-sided materials!
    bool two_sided = ((cl.flags & VG_CLUSTER_FLAG_TWO_SIDED) != 0u) || ((inst.flags & VG_INST_FLAG_TWO_SIDED) != 0u);
    bool mirrored  = ((inst.flags & VG_INST_FLAG_MIRRORED) != 0u);
    bool front_ccw = ((inst.flags & VG_INST_FLAG_FRONT_CCW) != 0u);
    bool expect_neg = front_ccw ^ mirrored;
    if (area2 == 0) return;
    if (!two_sided) {
        if (expect_neg && area2 > 0) return;
        if (!expect_neg && area2 < 0) return;
    }
    if (area2 < 0) {
        // Swap p1 <-> p2 to normalize positive area for top-left edge functions
        int2 tp = p1; p1 = p2; p2 = tp;
        float tz = ndc1.z; ndc1.z = ndc2.z; ndc2.z = tz;
        e01 = p1 - p0; e12 = p2 - p1; e20 = p0 - p2;
        area2 = -area2;
    }

    // Tight pixel bounding box clamped strictly to THIS eye's scissor [0, vis_width-1] x [0, vis_height-1]
    int min_x = max(0, (min(min(p0.x, p1.x), p2.x) + 255) >> 8);
    int min_y = max(0, (min(min(p0.y, p1.y), p2.y) + 255) >> 8);
    int max_x = min(int(vis_width) - 1,  max(max(p0.x, p1.x), p2.x) >> 8);
    int max_y = min(int(vis_height) - 1, max(max(p0.y, p1.y), p2.y) >> 8);
    if (min_x > max_x || min_y > max_y) return;

    // Guard against unexpectedly large triangles in compute rasterizer
    if ((max_x - min_x) > 64 || (max_y - min_y) > 64) {
        u_sw_stats.InterlockedAdd(8u, 1u);
        return;
    }

    // D3D12 Top-Left Fill Rule bias (exact shared-edge watertightness!)
    // Top edge: dy == 0 && dx > 0 (since Y goes down and CW interior is to the right of e = p_next - p_cur)
    // Left edge: dy < 0 (going upward in screen Y-down coordinates)
    int64_t bias0 = ((e12.y < 0) || (e12.y == 0 && e12.x > 0)) ? 0 : -1;
    int64_t bias1 = ((e20.y < 0) || (e20.y == 0 && e20.x > 0)) ? 0 : -1;
    int64_t bias2 = ((e01.y < 0) || (e01.y == 0 && e01.x > 0)) ? 0 : -1;

    float inv_area = 1.0f / float(area2);
    // Bit 7 of low byte = 1 (0x80) => Compute Software rasterizer winner (tri_id uses bits 0..6).
    uint64_t payload = (uint64_t(vis_idx + 1u) << 8) | 0x80ull | uint64_t(tri_id & 0x7Fu);

    uint written = 0u;
    for (int py = min_y; py <= max_y; ++py) {
        int fy = py << 8;
        for (int px = min_x; px <= max_x; ++px) {
            int fx = px << 8;
            // Edge functions for CW triangle in Y-down screen space:
            // E(a->b, p) = (b.x - a.x)*(p.y - a.y) - (b.y - a.y)*(p.x - a.x) >= 0 inside
            int64_t w0 = int64_t(e12.x) * int64_t(fy - p1.y) - int64_t(e12.y) * int64_t(fx - p1.x);
            int64_t w1 = int64_t(e20.x) * int64_t(fy - p2.y) - int64_t(e20.y) * int64_t(fx - p2.x);
            int64_t w2 = int64_t(e01.x) * int64_t(fy - p0.y) - int64_t(e01.y) * int64_t(fx - p0.x);

            if ((w0 + bias0) >= 0 && (w1 + bias1) >= 0 && (w2 + bias2) >= 0) {
                // Screen-space linear interpolation of ndc.z (exact in D3D12 because z_ndc = a + b/w is screen-linear!)
                float b0 = float(w0) * inv_area;
                float b1 = float(w1) * inv_area;
                float b2 = 1.0f - b0 - b1;
                float z = saturate(b0 * ndc0.z + b1 * ndc1.z + b2 * ndc2.z);

                uint64_t packed = (uint64_t(asuint(z)) << 32) | payload;
                uint byte_off = (uint(py) * vis_width + uint(px)) * 8u;
                u_vis_buffer.InterlockedMax64(byte_off, packed);
                written++;
            }
        }
    }

    u_sw_stats.InterlockedAdd(0u, 1u);
    if (written > 0u) u_sw_stats.InterlockedAdd(4u, written);
}
