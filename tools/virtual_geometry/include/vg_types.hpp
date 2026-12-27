#pragma once
// CyberpunkVRPort Virtual Geometry -- Shared C++20 / Rust / HLSL SM 6.5-6.6 ABI contract.
// All GPU-visible structs are 16-byte aligned and verified by static_assert.
// Matches rust/crates/cvr-render/src/virtual_geometry/types.rs and rust/shaders/hlsl/vg_common.hlsli.

#include <cstdint>
#include <cstddef>
#include <cmath>
#include <cstring>

namespace cvr::vg {

constexpr uint32_t kCvgMagic = 0x31475643u; // "CVG1"
constexpr uint32_t kCvgVersion = 1u;
constexpr uint32_t kInvalidId = 0xFFFFFFFFu;
constexpr uint32_t kMaxClusterVerts = 128u;
constexpr uint32_t kMaxClusterTris = 128u;
constexpr uint32_t kDefaultMaxVerts = 64u;
constexpr uint32_t kDefaultMaxTris = 124u;
constexpr uint32_t kMaxDagLevels = 16u;
constexpr uint32_t kMaxPageBytes = 128u * 1024u;
constexpr uint32_t kMaxClustersPerAsset = 1u << 20;
constexpr uint32_t kMaxGroupsPerAsset = 1u << 19;

// Cluster flags
constexpr uint32_t kClusterFlagConeValid  = 1u << 0;
constexpr uint32_t kClusterFlagIsLeaf     = 1u << 1;
constexpr uint32_t kClusterFlagIsRoot     = 1u << 2;
constexpr uint32_t kClusterFlagTwoSided   = 1u << 3;
constexpr uint32_t kClusterFlagAlphaTest  = 1u << 4;
constexpr uint32_t kClusterFlagThinLocked = 1u << 5;

// Instance flags
constexpr uint32_t kInstanceFlagMirrored  = 1u << 0;
constexpr uint32_t kInstanceFlagTwoSided  = 1u << 1;
constexpr uint32_t kInstanceFlagAlphaTest = 1u << 2;
constexpr uint32_t kInstanceFlagDynamic   = 1u << 3;
constexpr uint32_t kInstanceFlagForceLeaf = 1u << 4;
constexpr uint32_t kInstanceFlagShadow    = 1u << 5;

// Cull rejection reason codes (for visibility.csv diagnostics)
enum class CullReason : uint32_t {
    VisibleBoth = 0,
    VisibleLeftOnly = 1,
    VisibleRightOnly = 2,
    FrustumCulled = 3,
    ConeCulled = 4,
    HiZCulled = 5,
    LodCutInactive = 6,
    PageNotResident = 7,
    OverflowFallback = 8,
};

// Page residency state machine (Stage 7)
enum class PageState : uint32_t {
    Absent = 0,
    Requested = 1,
    Reading = 2,
    Verified = 3,
    Uploading = 4,
    Resident = 5,
    Evicting = 6,
    Free = 7,
};

struct alignas(16) VgVertex {
    float pos[3];
    float normal[3];
    float uv[2];
    float tangent[4]; // xyz + sign w
};
static_assert(sizeof(VgVertex) == 48, "VgVertex ABI mismatch");

struct alignas(16) VgMeshKey {
    uint32_t format_version;
    uint32_t lod_index;
    uint32_t material_section;
    uint32_t vb_stride;
    uint32_t ib_format; // 16 or 32
    uint32_t index_count;
    int32_t  base_vertex;
    uint32_t flags;
    uint64_t source_hash_lo;
    uint64_t source_hash_hi;
    uint64_t content_hash;
    uint64_t builder_params_hash;
};
static_assert(sizeof(VgMeshKey) == 64, "VgMeshKey ABI mismatch");

// GPU Cluster descriptor (128 bytes, 8 x float4 / uint4)
struct alignas(16) VgCluster {
    float    bounds_center[3];
    float    bounds_radius;

    float    aabb_min[3];
    uint32_t vertex_count;

    float    aabb_max[3];
    uint32_t triangle_count;

    float    cone_apex[3];
    float    cone_cutoff; // >= 1.0 disables cone cull

    float    cone_axis[3];
    uint32_t flags;

    float    lod_bounds_center[3];
    float    lod_bounds_radius;

    float    lod_error;        // own creator group error (0 for leaves)
    float    parent_lod_error; // parent group error (FLT_MAX for roots)
    uint32_t creator_group_id; // kInvalidId for leaves
    uint32_t parent_group_id;  // kInvalidId for roots

    uint32_t page_id;
    uint32_t index_offset;     // offset in mesh local-index array (triangles * 3)
    uint32_t vertex_offset;    // offset in mesh cluster-vertex remap / packed vertex array
    uint32_t material_section;
};
static_assert(sizeof(VgCluster) == 128, "VgCluster ABI mismatch");

// GPU DAG Group descriptor (64 bytes, 4 x float4 / uint4)
struct alignas(16) VgGroup {
    float    lod_bounds_center[3];
    float    lod_bounds_radius;

    float    lod_error;        // strictly monotonic conservative error in object units
    uint32_t dag_level;        // 0 = simplifies leaf clusters into level-1 clusters
    uint32_t child_cluster_begin;
    uint32_t child_cluster_count;

    uint32_t parent_cluster_begin;
    uint32_t parent_cluster_count;
    uint32_t child_page_id;    // page containing child clusters needed to refine this group
    uint32_t parent_page_id;   // page containing parent clusters (must be resident first)

    uint32_t parent_group_begin; // slice in group_parent_deps[] (all parent groups of parent clusters)
    uint32_t parent_group_count;
    uint32_t flags;
    uint32_t _pad0;
};
static_assert(sizeof(VgGroup) == 64, "VgGroup ABI mismatch");

// Spatial BVH node for fast hierarchical traversal (64 bytes)
struct alignas(16) VgBvhNode {
    float    aabb_min[3];
    float    min_lod_error;

    float    aabb_max[3];
    float    max_parent_error;

    float    sphere_center[3];
    float    sphere_radius;

    uint32_t child_begin;    // left child node index (internal) or start in bvh_cluster_order (leaf)
    uint32_t right_or_count; // right child node index (internal) or cluster count (leaf)
    uint32_t is_leaf;        // 1 = leaf clusters, 0 = internal BVH nodes
    uint32_t _pad0;
};
static_assert(sizeof(VgBvhNode) == 64, "VgBvhNode ABI mismatch");

// GPU Instance descriptor (224 bytes exact, zero implicit tail padding across C++/Rust/HLSL)
struct alignas(16) VgInstance {
    float    world[16];          // row-vector mul: clip = mul(float4(p, 1), world)
    float    prev_world[16];     // previous frame transform for motion vectors
    float    inv_world[12];      // upper 3x4 inverse for local-space eye/cone testing
    float    stretch_upper_bound;// Frobenius/spectral upper bound on linear stretch
    uint32_t mesh_id;
    uint32_t material_id;        // kInvalidId => use per-cluster material_section
    uint32_t flags;
    uint32_t cluster_begin;
    uint32_t cluster_count;
    uint32_t group_begin;
    uint32_t group_count;
    uint32_t generation;
    uint32_t bvh_root_node;
    uint32_t bvh_node_count;
    uint32_t page_offset;
};
static_assert(sizeof(VgInstance) == 224, "VgInstance ABI mismatch");
static_assert(offsetof(VgInstance, page_offset) == 220, "VgInstance tail layout mismatch");

// Stereo Eye Camera (272 bytes)
struct alignas(16) VgEyeCamera {
    float    view_proj[16];      // clip = mul(worldPos, view_proj) (row-major matrix, row-vector convention)
    float    prev_view_proj[16]; // previous frame view_proj for motion vectors
    float    frustum_planes[6][4]; // normalized inward planes: dot(plane.xyz, p) + plane.w >= 0 inside
    float    eye_pos[4];         // xyz = world pos, w = near plane
    float    viewport[4];        // x=originX, y=originY, z=width, w=height (in pixels)
    float    gaze_dir[4];        // xyz = normalized world gaze dir, w = gaze_valid (1.0 or 0.0)
};
static_assert(sizeof(VgEyeCamera) == 272, "VgEyeCamera ABI mismatch");

// Frame constants passed to compute / mesh / visbuffer shaders (624 bytes)
struct alignas(16) VgFrameConstants {
    VgEyeCamera eyes[2];         // 544 bytes (0 = Left, 1 = Right)
    float    error_threshold_px; // base pixel error tolerance (e.g., 0.5 px)
    float    fovea_inner_rad;    // inner full-detail fovea half-angle (radians)
    float    fovea_outer_rad;    // outer periphery angle (radians)
    float    fovea_max_scale;    // max periphery tolerance multiplier (e.g., 4.0 -> 2.0 px)

    uint32_t instance_count;
    uint32_t cluster_count;
    uint32_t group_count;
    uint32_t dag_level;

    uint32_t hiz_width;
    uint32_t hiz_height;
    uint32_t hiz_mips;
    uint32_t flags; // bit0=reverseZ, bit1=enableFrustum, bit2=enableCone, bit3=enableHiZ, bit4=enableLod, bit5=enableFoveation, bit6=twoPassSecond, bit7=stereoSplitMasks

    float    hiz_epsilon;
    float    sw_raster_max_px;   // triangles with bbox <= sw_raster_max_px go to SW raster
    uint32_t max_visible_clusters;
    uint32_t max_output_indices;

    uint32_t max_page_requests;
    uint32_t frame_index;
    uint32_t page_table_version;
    uint32_t compact_ib_start_index; // start offset of compact scratch region in unified IB (fallback sits at [0..compact_ib_start_index))
};
static_assert(sizeof(VgFrameConstants) == 624, "VgFrameConstants ABI mismatch");

// Visible cluster instance output by culling (32 bytes)
struct alignas(16) VgVisibleCluster {
    uint32_t instance_id;
    uint32_t cluster_id;
    uint32_t eye_mask;     // bit0=L, bit1=R (1, 2, or 3)
    uint32_t page_slot;    // resident pool slot
    uint32_t material_id;
    uint32_t flags;
    uint32_t first_output_index; // for Stage 5 compact IB
    uint32_t _pad0;
};
static_assert(sizeof(VgVisibleCluster) == 32, "VgVisibleCluster ABI mismatch");

// GPU Page Request entry (16 bytes)
struct alignas(16) VgPageRequest {
    uint32_t mesh_id;
    uint32_t page_id;
    uint32_t priority_bits; // float-as-uint sortable priority (larger = more urgent)
    uint32_t generation;
};
static_assert(sizeof(VgPageRequest) == 16, "VgPageRequest ABI mismatch");

// D3D12 indirect argument structures (exact Microsoft D3D12 spec)
struct VgDrawIndexedArgs {
    uint32_t index_count_per_instance;
    uint32_t instance_count;
    uint32_t start_index_location;
    int32_t  base_vertex_location;
    uint32_t start_instance_location;
};
static_assert(sizeof(VgDrawIndexedArgs) == 20, "VgDrawIndexedArgs ABI mismatch");

struct VgDispatchArgs {
    uint32_t thread_group_count_x;
    uint32_t thread_group_count_y;
    uint32_t thread_group_count_z;
};
static_assert(sizeof(VgDispatchArgs) == 12, "VgDispatchArgs ABI mismatch");

// On-disk .cvg container header (128 bytes)
struct alignas(16) CvgFileHeader {
    uint32_t magic;
    uint32_t version;
    uint32_t header_crc32;
    uint32_t payload_crc32;

    uint32_t vertex_count;
    uint32_t orig_index_count;
    uint32_t cluster_count;
    uint32_t group_count;

    uint32_t bvh_node_count;
    uint32_t page_count;
    uint32_t root_page_count;
    uint32_t max_dag_level;

    uint32_t page_size_bytes;
    uint32_t max_cluster_verts;
    uint32_t max_cluster_tris;
    uint32_t flags;

    VgMeshKey key;
};
static_assert(sizeof(CvgFileHeader) == 128, "CvgFileHeader ABI mismatch");

struct alignas(16) CvgPageDesc {
    uint32_t page_id;
    uint32_t is_root;
    uint32_t file_offset;
    uint32_t byte_size;

    uint32_t cluster_begin;
    uint32_t cluster_count;
    uint32_t parent_page_id; // kInvalidId for root
    uint32_t crc32;

    uint32_t vertex_begin;
    uint32_t vertex_count;
    uint32_t index_begin;
    uint32_t index_count;
};
static_assert(sizeof(CvgPageDesc) == 48, "CvgPageDesc ABI mismatch");

// CRC32 (IEEE 802.3 polynomial 0xEDB88320) & FNV-1a 64
inline uint32_t crc32_compute(const void* data, size_t len, uint32_t seed = 0u) {
    const auto* p = static_cast<const uint8_t*>(data);
    uint32_t crc = ~seed;
    for (size_t i = 0; i < len; ++i) {
        crc ^= p[i];
        for (int b = 0; b < 8; ++b) {
            crc = (crc >> 1) ^ (0xEDB88320u & (0u - (crc & 1u)));
        }
    }
    return ~crc;
}

inline uint64_t fnv1a64(const void* data, size_t len, uint64_t seed = 14695981039346656037ull) {
    const auto* p = static_cast<const uint8_t*>(data);
    uint64_t h = seed;
    for (size_t i = 0; i < len; ++i) {
        h ^= p[i];
        h *= 1099511628211ull;
    }
    return h;
}

} // namespace cvr::vg
