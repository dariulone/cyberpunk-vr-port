// CyberpunkVRPort Virtual Geometry -- Shared HLSL SM 6.5 / 6.6 ABI and Stereo Math
// Matches tools/virtual_geometry/include/vg_types.hpp and rust/crates/cvr-render/src/virtual_geometry/types.rs.
// Matrix convention: row-vector multiplication mul(float4(p, 1.0), row_major float4x4).

#ifndef CVR_VG_COMMON_HLSLI
#define CVR_VG_COMMON_HLSLI

static const uint VG_INVALID_ID = 0xFFFFFFFFu;
static const uint VG_CLUSTER_FLAG_CONE_VALID  = 1u << 0;
static const uint VG_CLUSTER_FLAG_IS_LEAF     = 1u << 1;
static const uint VG_CLUSTER_FLAG_IS_ROOT     = 1u << 2;
static const uint VG_CLUSTER_FLAG_TWO_SIDED   = 1u << 3;
static const uint VG_CLUSTER_FLAG_ALPHA_TEST  = 1u << 4;

static const uint VG_INST_FLAG_MIRRORED   = 1u << 0;
static const uint VG_INST_FLAG_TWO_SIDED  = 1u << 1;
static const uint VG_INST_FLAG_ALPHA_TEST = 1u << 2;
static const uint VG_INST_FLAG_DYNAMIC    = 1u << 3;
static const uint VG_INST_FLAG_FORCE_LEAF = 1u << 4;
static const uint VG_INST_FLAG_FRONT_CCW  = 1u << 6;

static const uint VG_FRAME_FLAG_REVERSE_Z    = 1u << 0;
static const uint VG_FRAME_FLAG_FRUSTUM      = 1u << 1;
static const uint VG_FRAME_FLAG_CONE         = 1u << 2;
static const uint VG_FRAME_FLAG_HIZ          = 1u << 3;
static const uint VG_FRAME_FLAG_LOD          = 1u << 4;
static const uint VG_FRAME_FLAG_FOVEATION    = 1u << 5;
static const uint VG_FRAME_FLAG_TWOPASS_2ND      = 1u << 6;
static const uint VG_FRAME_FLAG_SPLIT_MASKS      = 1u << 7;
static const uint VG_FRAME_FLAG_MULTI_INST_UNION = 1u << 8;

struct VgVertex {
    float3 pos;
    float3 normal;
    float2 uv;
    float4 tangent;
};

struct VgCluster {
    float3 bounds_center;
    float  bounds_radius;

    float3 aabb_min;
    uint   vertex_count;

    float3 aabb_max;
    uint   triangle_count;

    float3 cone_apex;
    float  cone_cutoff;

    float3 cone_axis;
    uint   flags;

    float3 lod_bounds_center;
    float  lod_bounds_radius;

    float  lod_error;
    float  parent_lod_error;
    uint   creator_group_id;
    uint   parent_group_id;

    uint   page_id;
    uint   index_offset;
    uint   vertex_offset;
    uint   material_section;
};

struct VgGroup {
    float3 lod_bounds_center;
    float  lod_bounds_radius;

    float  lod_error;
    uint   dag_level;
    uint   child_cluster_begin;
    uint   child_cluster_count;

    uint   parent_cluster_begin;
    uint   parent_cluster_count;
    uint   child_page_id;
    uint   parent_page_id;

    uint   parent_group_begin;
    uint   parent_group_count;
    uint   flags;
    uint   _pad0;
};

struct VgBvhNode {
    float3 aabb_min;
    float  min_lod_error;

    float3 aabb_max;
    float  max_parent_error;

    float3 sphere_center;
    float  sphere_radius;

    uint   child_begin;
    uint   right_or_count;
    uint   is_leaf;
    uint   _pad0;
};

struct VgInstance {
    row_major float4x4 world;
    row_major float4x4 prev_world;
    float4 inv_world_r0;
    float4 inv_world_r1;
    float4 inv_world_r2;
    float  stretch_upper_bound;
    uint   mesh_id;
    uint   material_id;
    uint   flags;
    uint   cluster_begin;
    uint   cluster_count;
    uint   group_begin;
    uint   group_count;
    uint   generation;
    uint   bvh_root_node;
    uint   bvh_node_count;
    uint   page_offset;
};

struct VgEyeCamera {
    row_major float4x4 view_proj;
    row_major float4x4 prev_view_proj;
    float4 frustum_planes[6];
    float4 eye_pos;  // xyz = world pos, w = near plane
    float4 viewport; // x, y, width, height
    float4 gaze_dir; // xyz = normalized world gaze dir, w = valid (0 or 1)
};

struct VgFrameConstants {
    VgEyeCamera eyes[2];
    float  error_threshold_px;
    float  fovea_inner_rad;
    float  fovea_outer_rad;
    float  fovea_max_scale;

    uint   instance_count;
    uint   cluster_count;
    uint   group_count;
    uint   dag_level;

    uint   hiz_width;
    uint   hiz_height;
    uint   hiz_mips;
    uint   flags;

    float  hiz_epsilon;
    float  sw_raster_max_px;
    uint   max_visible_clusters;
    uint   max_output_indices;

    uint   max_page_requests;
    uint   frame_index;
    uint   page_table_version;
    uint   compact_ib_start_index;
};

struct VgVisibleCluster {
    uint instance_id;
    uint cluster_id;
    uint eye_mask;
    uint page_slot;
    uint material_id;
    uint flags;
    uint first_output_index;
    uint _pad0;
};

struct VgPageRequest {
    uint mesh_id;
    uint page_id;
    uint priority_bits;
    uint generation;
};

struct VgDrawIndexedArgs {
    uint index_count_per_instance;
    uint instance_count;
    uint start_index_location;
    int  base_vertex_location;
    uint start_instance_location;
};

struct VgDispatchArgs {
    uint x;
    uint y;
    uint z;
};

float3 vg_mul_world(float3 p, row_major float4x4 w) {
    return mul(float4(p, 1.0f), w).xyz;
}

float3 vg_mul_inv_world(float3 p_world, VgInstance inst) {
    float4 p = float4(p_world, 1.0f);
    return float3(dot(p, inst.inv_world_r0), dot(p, inst.inv_world_r1), dot(p, inst.inv_world_r2));
}

// Exact conservative projection Jacobian bound (identical to C++ compute_projection_jacobian_bound)
float vg_projection_jacobian_bound(VgEyeCamera eye, float3 center_world, float radius_world) {
    float3 vx = float3(eye.view_proj._11, eye.view_proj._21, eye.view_proj._31);
    float3 vy = float3(eye.view_proj._12, eye.view_proj._22, eye.view_proj._32);
    float3 vw = float3(eye.view_proj._14, eye.view_proj._24, eye.view_proj._34);

    float xc = dot(center_world, vx) + eye.view_proj._41;
    float yc = dot(center_world, vy) + eye.view_proj._42;
    float wc = dot(center_world, vw) + eye.view_proj._44;

    float len_vw = length(vw);
    float w_min = wc - radius_world * len_vw;
    float near_guard = max(eye.eye_pos.w * 0.5f, 1e-4f);
    if (w_min <= near_guard) {
        return 1e30f;
    }

    float gx_num = length(vx * wc - vw * xc) + radius_world * length(cross(vx, vw));
    float gy_num = length(vy * wc - vw * yc) + radius_world * length(cross(vy, vw));
    float inv_w2 = 1.0f / (w_min * w_min);

    float jx = 0.5f * eye.viewport.z * gx_num * inv_w2;
    float jy = 0.5f * eye.viewport.w * gy_num * inv_w2;
    return sqrt(jx * jx + jy * jy);
}

// Conservative minimum angular distance from eye gaze ray to world sphere
float vg_min_gaze_angle_rad(VgEyeCamera eye, float3 center_world, float radius_world) {
    if (eye.gaze_dir.w < 0.5f) return 0.0f;
    float3 to_c = center_world - eye.eye_pos.xyz;
    float dist = length(to_c);
    if (dist <= radius_world + 1e-4f) return 0.0f;
    float3 dir = to_c / dist;
    float3 gaze = normalize(eye.gaze_dir.xyz);
    float center_angle = acos(clamp(dot(dir, gaze), -1.0f, 1.0f));
    float angular_radius = asin(clamp(radius_world / dist, 0.0f, 1.0f));
    return max(0.0f, center_angle - angular_radius);
}

// Shared worst-eye stereo + eye-tracked foveated LOD score (> 1.0 means refine)
float vg_stereo_lod_score(
    VgFrameConstants fc,
    VgInstance inst,
    float3 lod_center_local,
    float lod_radius_local,
    float lod_error_local)
{
    if (lod_error_local <= 0.0f) return 0.0f;
    if (lod_error_local >= 1e29f) return 1e30f;

    float3 cw = vg_mul_world(lod_center_local, inst.world);
    float scale = max(inst.stretch_upper_bound, 1e-6f);
    float error_world = lod_error_local * scale;
    float radius_world = lod_radius_local * scale + error_world;
    float base_tol = max(fc.error_threshold_px, 1e-4f);
    bool use_foveation = (fc.flags & VG_FRAME_FLAG_FOVEATION) != 0;

    float worst_score = 0.0f;
    [unroll]
    for (uint e = 0; e < 2; ++e) {
        float jac = vg_projection_jacobian_bound(fc.eyes[e], cw, radius_world);
        float px_err = error_world * jac;
        float tol = base_tol;
        if (use_foveation && fc.eyes[e].gaze_dir.w >= 0.5f) {
            float angle = vg_min_gaze_angle_rad(fc.eyes[e], cw, radius_world);
            float t = saturate((angle - fc.fovea_inner_rad) / max(fc.fovea_outer_rad - fc.fovea_inner_rad, 1e-4f));
            float mult = 1.0f + t * (max(1.0f, fc.fovea_max_scale) - 1.0f);
            tol = base_tol * mult;
        }
        worst_score = max(worst_score, px_err / tol);
    }
    return worst_score;
}

// Conservative frustum test against 6 inward planes for transformed AABB (via abs-matrix half-extents)
bool vg_frustum_visible(VgEyeCamera eye, float3 aabb_min, float3 aabb_max, row_major float4x4 world) {
    float3 local_c = 0.5f * (aabb_min + aabb_max);
    float3 local_e = 0.5f * (aabb_max - aabb_min);
    float3 world_c = vg_mul_world(local_c, world);

    // World AABB half-extents using absolute rows of linear 3x3
    float3 world_e;
    world_e.x = abs(world._11) * local_e.x + abs(world._21) * local_e.y + abs(world._31) * local_e.z;
    world_e.y = abs(world._12) * local_e.x + abs(world._22) * local_e.y + abs(world._32) * local_e.z;
    world_e.z = abs(world._13) * local_e.x + abs(world._23) * local_e.y + abs(world._33) * local_e.z;

    [unroll]
    for (uint i = 0; i < 6; ++i) {
        float4 pl = eye.frustum_planes[i];
        float dist = dot(pl.xyz, world_c) + pl.w;
        float proj_r = dot(abs(pl.xyz), world_e);
        if (dist + proj_r < 0.0f) {
            return false;
        }
    }
    return true;
}

// Conservative object-space normal cone culling (disabled for mirrored/two-sided/wide cones)
bool vg_cone_culled(VgEyeCamera eye, VgCluster cl, VgInstance inst) {
    if ((cl.flags & VG_CLUSTER_FLAG_CONE_VALID) == 0) return false;
    if ((cl.flags & VG_CLUSTER_FLAG_TWO_SIDED) != 0) return false;
    if ((inst.flags & (VG_INST_FLAG_MIRRORED | VG_INST_FLAG_TWO_SIDED)) != 0) return false;
    if (cl.cone_cutoff >= 0.995f) return false;

    float3 eye_local = vg_mul_inv_world(eye.eye_pos.xyz, inst);
    float3 v = cl.cone_apex - eye_local;
    float len_v = length(v);
    if (len_v <= 1e-5f) return false;
    return (dot(v, cl.cone_axis) >= cl.cone_cutoff * len_v);
}

// Conservative Hi-Z occlusion test on an independent per-eye depth pyramid.
// Reverse-Z: mip stores MIN depth; cull iff nearest_max_z < covered_min_z - epsilon.
// Normal-Z:  mip stores MAX depth; cull iff nearest_min_z > covered_max_z + epsilon.
// Any near-plane / w<=0 crossing conservatively returns false (keep visible).
bool vg_hiz_culled(
    VgEyeCamera eye,
    float3 aabb_min,
    float3 aabb_max,
    row_major float4x4 world,
    Texture2D<float> hiz_tex,
    uint hiz_w,
    uint hiz_h,
    uint hiz_mips,
    bool reverse_z,
    float eps)
{
    if (hiz_w == 0 || hiz_h == 0 || hiz_mips == 0) return false;

    float2 uv_min = float2(1e30f, 1e30f);
    float2 uv_max = float2(-1e30f, -1e30f);
    float z_min = 1e30f;
    float z_max = -1e30f;

    [unroll]
    for (uint c = 0; c < 8; ++c) {
        float3 corner = float3(
            (c & 1u) ? aabb_max.x : aabb_min.x,
            (c & 2u) ? aabb_max.y : aabb_min.y,
            (c & 4u) ? aabb_max.z : aabb_min.z
        );
        float3 wp = vg_mul_world(corner, world);
        float4 clip = mul(float4(wp, 1.0f), eye.view_proj);
        if (clip.w <= max(eye.eye_pos.w * 0.5f, 1e-4f)) {
            return false; // crosses near plane -> conservatively visible
        }
        float inv_w = 1.0f / clip.w;
        float3 ndc = clip.xyz * inv_w;
        float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
        uv_min = min(uv_min, uv);
        uv_max = max(uv_max, uv);
        z_min = min(z_min, ndc.z);
        z_max = max(z_max, ndc.z);
    }

    uv_min = saturate(uv_min);
    uv_max = saturate(uv_max);

    // Expand footprint by 1 pixel on each side for conservative TAA/DLSS subpixel jitter & thin-geometry coverage
    float2 px_min = floor(uv_min * float2(hiz_w, hiz_h)) - 1.0f;
    float2 px_max = ceil(uv_max * float2(hiz_w, hiz_h));
    px_min = clamp(px_min, float2(0.0f, 0.0f), float2(hiz_w - 1, hiz_h - 1));
    px_max = clamp(px_max, px_min, float2(hiz_w - 1, hiz_h - 1));

    float2 span = px_max - px_min + 1.0f;
    float max_dim = max(span.x, span.y);
    uint mip = (max_dim <= 1.0f) ? 0u : min(hiz_mips - 1u, uint(ceil(log2(max_dim))));

    // Verify mip covers <= 2x2 texels; step up 1 mip if rounding crossed a 2x2 cell boundary
    uint2 m_min = uint2(px_min) >> mip;
    uint2 m_max = uint2(px_max) >> mip;
    if ((m_max.x - m_min.x > 1u || m_max.y - m_min.y > 1u) && (mip + 1u < hiz_mips)) {
        mip += 1u;
        m_min = uint2(px_min) >> mip;
        m_max = uint2(px_max) >> mip;
    }

    uint mip_w = max(1u, hiz_w >> mip);
    uint mip_h = max(1u, hiz_h >> mip);
    m_min = min(m_min, uint2(mip_w - 1u, mip_h - 1u));
    m_max = min(m_max, uint2(mip_w - 1u, mip_h - 1u));

    // Exact non-filtered point Load() over all covered texels (strictly within this eye's pyramid!)
    float d00 = hiz_tex.Load(int3(m_min.x, m_min.y, mip));
    float d10 = hiz_tex.Load(int3(m_max.x, m_min.y, mip));
    float d01 = hiz_tex.Load(int3(m_min.x, m_max.y, mip));
    float d11 = hiz_tex.Load(int3(m_max.x, m_max.y, mip));

    if (reverse_z) {
        float covered_min = min(min(d00, d10), min(d01, d11));
        float nearest_max = saturate(z_max);
        float z_margin = max(eps, nearest_max * 0.015f);
        return (nearest_max + z_margin < covered_min);
    } else {
        float covered_max = max(max(d00, d10), max(d01, d11));
        float nearest_min = saturate(z_min);
        float z_margin = max(eps, nearest_min * 0.015f);
        return (nearest_min > covered_max + z_margin);
    }
}

#endif // CVR_VG_COMMON_HLSLI
