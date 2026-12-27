// Stage 10: GPU-Driven Visibility Buffer Material Classification & Analytical-Derivative G-Buffer Resolve (cs_6_6)
// Computes perspective-correct barycentrics and analytical screen-space derivatives (ddx/ddy for SampleGrad)
// per triangle, eliminating 2x2 pixel-quad over-shading on micro-triangles!

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer ResolveRoot : register(b1) {
    uint eye_index;
    uint vis_width;
    uint vis_height;
    uint material_id_target; // for per-material indirect resolve (or 0xFFFFFFFF for all)
};

StructuredBuffer<VgInstance>       t_instances        : register(t0);
StructuredBuffer<VgCluster>        t_clusters         : register(t1);
StructuredBuffer<VgVisibleCluster> t_visible_clusters : register(t2);
StructuredBuffer<VgVertex>         t_vertices         : register(t3);
StructuredBuffer<uint>             t_cluster_remap    : register(t4);
ByteAddressBuffer                  t_local_indices    : register(t5);
ByteAddressBuffer                  t_vis_buffer       : register(t6);

uint64_t load_vis64(uint2 px) {
    uint byte_off = (px.y * vis_width + px.x) * 8u;
    return t_vis_buffer.Load<uint64_t>(byte_off);
}

// Material classification bins (up to 4 material families for prototype; expandable table-driven)
static const uint MAX_MATERIALS = 4u;
RWByteAddressBuffer           u_mat_counts   : register(u0); // [mat * 4] pixel count
RWStructuredBuffer<uint>      u_mat_pixels   : register(u1); // packed (y << 16) | x per bin slice
RWStructuredBuffer<VgDispatchArgs> u_mat_dispatch : register(u2);

// Output G-buffer UAVs (matching REDengine MRT0..MRT3 + resolved linear depth)
RWTexture2D<float4> u_mrt0_albedo_metal : register(u3);
RWTexture2D<float4> u_mrt1_normal_rough : register(u4);
RWTexture2D<float4> u_mrt2_emissive_id  : register(u5);
RWTexture2D<float2> u_mrt3_velocity     : register(u6);
RWTexture2D<float>  u_out_depth         : register(u7);

uint mr_load_u8(uint byte_idx) {
    uint word = t_local_indices.Load(byte_idx & ~3u);
    return (word >> ((byte_idx & 3u) * 8u)) & 0xFFu;
}

// Pass 1: Classify every visible pixel by material_id, count final HW vs SW winners, and scatter into per-material lists
[numthreads(8, 8, 1)]
void classify_material_pixels(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= vis_width || dtid.y >= vis_height) return;

    uint64_t vis = load_vis64(dtid.xy);
    if (vis == 0ull) return;

    uint vis_cluster_idx = uint((vis >> 8) & 0xFFFFFFull) - 1u;
    VgVisibleCluster vc = t_visible_clusters[vis_cluster_idx];
    uint mat = min(vc.material_id, MAX_MATERIALS - 1u);

    // Count final visibility-test winner path (offset 16 = HW winners, 20 = SW winners, 24 = total resolved)
    bool won_by_sw = ((vis & 0x80ull) != 0ull);
    u_mat_counts.InterlockedAdd(won_by_sw ? 20u : 16u, 1u);
    u_mat_counts.InterlockedAdd(24u, 1u);

    uint stride = vis_width * vis_height; // safe upper bound per material bin
    uint slot = 0u;
    u_mat_counts.InterlockedAdd(mat * 4u, 1u, slot);
    if (slot < stride) {
        u_mat_pixels[mat * stride + slot] = (dtid.y << 16) | dtid.x;
    }
}

// Pass 2: Build indirect Compute Dispatch arguments per material family
[numthreads(4, 1, 1)]
void build_material_dispatch(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= MAX_MATERIALS) return;
    uint count = u_mat_counts.Load(dtid.x * 4u);
    VgDispatchArgs d;
    d.x = (count + 63u) / 64u;
    d.y = (count > 0u) ? 1u : 0u;
    d.z = (count > 0u) ? 1u : 0u;
    u_mat_dispatch[dtid.x] = d;
}

// Analytical perspective-correct barycentric coordinates & exact screen-space derivatives (ddx, ddy)
// Reference: Schied & Dachsbacher / Brian Karis Nanite SIGGRAPH 2021 p. 105
struct BaryDerivs {
    float3 lambda;
    float3 ddx;
    float3 ddy;
};

BaryDerivs compute_bary_derivs(float4 c0, float4 c1, float4 c2, float2 pixel_ndc, float2 inv_viewport) {
    float3 inv_w = rcp(float3(c0.w, c1.w, c2.w));
    float2 ndc0 = c0.xy * inv_w.x;
    float2 ndc1 = c1.xy * inv_w.y;
    float2 ndc2 = c2.xy * inv_w.z;

    float inv_det = rcp(determinant(float2x2(ndc2 - ndc1, ndc0 - ndc1)));
    float3 d_x = float3(ndc1.y - ndc2.y, ndc2.y - ndc0.y, ndc0.y - ndc1.y) * inv_det * inv_w;
    float3 d_y = float3(ndc2.x - ndc1.x, ndc0.x - ndc2.x, ndc1.x - ndc0.x) * inv_det * inv_w;

    float d_x_sum = d_x.x + d_x.y + d_x.z;
    float d_y_sum = d_y.x + d_y.y + d_y.z;

    float2 delta = pixel_ndc - ndc0;
    // Actually evaluate unnormalized homogeneous barycentrics at pixel_ndc:
    float3 w_num;
    w_num.x = determinant(float2x2(ndc1 - pixel_ndc, ndc2 - pixel_ndc)) * inv_det * inv_w.x;
    w_num.y = determinant(float2x2(ndc2 - pixel_ndc, ndc0 - pixel_ndc)) * inv_det * inv_w.y;
    w_num.z = determinant(float2x2(ndc0 - pixel_ndc, ndc1 - pixel_ndc)) * inv_det * inv_w.z;

    float inv_sum = rcp(max(abs(w_num.x + w_num.y + w_num.z), 1e-12f));
    float3 lambda = w_num * inv_sum;

    // Quotient rule: d(w_num / sum)/dx = (d_x * sum - w_num * d_x_sum) / sum^2
    // Scale from NDC units to 1-pixel step: d_ndc_x = 2 / width, d_ndc_y = -2 / height
    float2 ndc_per_px = float2(2.0f * inv_viewport.x, -2.0f * inv_viewport.y);
    BaryDerivs res;
    res.lambda = lambda;
    res.ddx = (d_x - lambda * d_x_sum) * inv_sum * ndc_per_px.x;
    res.ddy = (d_y - lambda * d_y_sum) * inv_sum * ndc_per_px.y;
    return res;
}

void shade_pixel_at(uint2 px, uint64_t vis) {
    float depth_z = asfloat(uint(vis >> 32));
    uint vis_cluster_idx = uint((vis >> 8) & 0xFFFFFFull) - 1u;
    uint tri_id = uint(vis & 0x7Full);

    VgVisibleCluster vc = t_visible_clusters[vis_cluster_idx];
    VgCluster cl = t_clusters[vc.cluster_id];
    VgInstance inst = t_instances[vc.instance_id];
    VgEyeCamera eye = cb_frame.eyes[eye_index];

    uint base = cl.index_offset + tri_id * 3u;
    VgVertex v0 = t_vertices[t_cluster_remap[cl.vertex_offset + mr_load_u8(base + 0u)]];
    VgVertex v1 = t_vertices[t_cluster_remap[cl.vertex_offset + mr_load_u8(base + 1u)]];
    VgVertex v2 = t_vertices[t_cluster_remap[cl.vertex_offset + mr_load_u8(base + 2u)]];

    float3 wp0 = vg_mul_world(v0.pos, inst.world);
    float3 wp1 = vg_mul_world(v1.pos, inst.world);
    float3 wp2 = vg_mul_world(v2.pos, inst.world);

    float4 c0 = mul(float4(wp0, 1.0f), eye.view_proj);
    float4 c1 = mul(float4(wp1, 1.0f), eye.view_proj);
    float4 c2 = mul(float4(wp2, 1.0f), eye.view_proj);

    float2 inv_vp = float2(1.0f / float(vis_width), 1.0f / float(vis_height));
    float2 pixel_ndc = float2(
        ((float(px.x) + 0.5f) * inv_vp.x) * 2.0f - 1.0f,
        1.0f - ((float(px.y) + 0.5f) * inv_vp.y) * 2.0f
    );

    BaryDerivs bd = compute_bary_derivs(c0, c1, c2, pixel_ndc, inv_vp);
    float3 b = bd.lambda;

    // Perspective-correct attributes + exact analytical UV gradients (ready for SampleGrad!)
    float2 uv = v0.uv * b.x + v1.uv * b.y + v2.uv * b.z;
    float2 duv_dx = v0.uv * bd.ddx.x + v1.uv * bd.ddx.y + v2.uv * bd.ddx.z;
    float2 duv_dy = v0.uv * bd.ddy.x + v1.uv * bd.ddy.y + v2.uv * bd.ddy.z;

    float3 n_local = v0.normal * b.x + v1.normal * b.y + v2.normal * b.z;
    float3 wn = normalize(mul(float4(n_local, 0.0f), inst.world).xyz);

    // Exact world-position motion vector (current -> previous clip space)
    float3 p_local = v0.pos * b.x + v1.pos * b.y + v2.pos * b.z;
    float4 cur_clip  = mul(float4(vg_mul_world(p_local, inst.world), 1.0f), eye.view_proj);
    float4 prev_clip = mul(float4(vg_mul_world(p_local, inst.prev_world), 1.0f), eye.prev_view_proj);
    float2 cur_ndc   = cur_clip.xy / max(abs(cur_clip.w), 1e-6f);
    float2 prev_ndc  = prev_clip.xy / max(abs(prev_clip.w), 1e-6f);
    float2 velocity  = (cur_ndc - prev_ndc) * float2(0.5f, -0.5f);

    // Filtered procedural material matching vg_mesh_shader.hlsl ps_gbuffer (with mip-aware anti-aliasing via duv_dx/dy!)
    float uv_footprint = max(length(duv_dx), length(duv_dy));
    float checker_raw = ((uint(floor(uv.x * 4.0f)) ^ uint(floor(uv.y * 4.0f))) & 1u) ? 0.82f : 0.42f;
    float checker = lerp(checker_raw, 0.62f, saturate(uv_footprint * 2.0f));
    float3 base_col = (vc.material_id == 1u)
        ? float3(0.14f, 0.55f, 0.85f) * checker
        : float3(0.62f, 0.58f, 0.54f) * checker;
    float metal = (vc.material_id == 1u) ? 0.8f : 0.15f;
    float rough = (vc.material_id == 1u) ? 0.22f : 0.65f;

    u_mrt0_albedo_metal[px] = float4(base_col, metal);
    u_mrt1_normal_rough[px] = float4(wn * 0.5f + 0.5f, rough);
    u_mrt2_emissive_id[px]  = float4(float(vc.material_id & 255u) / 255.0f, float(vc.cluster_id & 255u) / 255.0f, saturate(uv_footprint * 10.0f), 1.0f);
    u_mrt3_velocity[px]     = velocity;
    u_out_depth[px]         = depth_z;
}

// Pass 3a: Reference full-screen Visibility Buffer resolve (no sorting)
[numthreads(8, 8, 1)]
void resolve_gbuffer_full(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= vis_width || dtid.y >= vis_height) return;
    uint64_t vis = load_vis64(dtid.xy);
    if (vis == 0ull) {
        u_mrt0_albedo_metal[dtid.xy] = float4(0.03f, 0.04f, 0.07f, 0.0f);
        u_mrt1_normal_rough[dtid.xy] = float4(0.5f, 0.5f, 1.0f, 1.0f);
        u_mrt2_emissive_id[dtid.xy]  = float4(0.0f, 0.0f, 0.0f, 0.0f);
        u_mrt3_velocity[dtid.xy]     = float2(0.0f, 0.0f);
        u_out_depth[dtid.xy]         = 0.0f;
        return;
    }
    shade_pixel_at(dtid.xy, vis);
}

// Pass 3b: Indirect per-material binned Visibility Buffer resolve (dispatched via u_mat_dispatch[material_id_target])
[numthreads(64, 1, 1)]
void resolve_gbuffer_binned(uint3 dtid : SV_DispatchThreadID) {
    uint mat = min(material_id_target, MAX_MATERIALS - 1u);
    uint count = u_mat_counts.Load(mat * 4u);
    if (dtid.x >= count) return;
    uint stride = vis_width * vis_height;
    uint packed_xy = u_mat_pixels[mat * stride + dtid.x];
    uint2 px = uint2(packed_xy & 0xFFFFu, packed_xy >> 16);
    uint64_t vis = load_vis64(px);
    if (vis == 0ull) return;
    shade_pixel_at(px, vis);
}
