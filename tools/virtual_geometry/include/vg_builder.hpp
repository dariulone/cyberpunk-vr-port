#pragma once
// CyberpunkVRPort Virtual Geometry -- C++20 Meshlet Builder, Hierarchical DAG Simplifier,
// Conservative Error Estimator, CPU Reference Cut Solver, and Paged .cvg Disk Cache.

#include "vg_types.hpp"

#include <string>
#include <vector>

namespace cvr::vg {

struct RawMeshInput {
    VgMeshKey key{};
    std::vector<VgVertex> vertices;
    std::vector<uint32_t> indices;          // logical indices (orig_index = index + base_vertex when signed)
    std::vector<uint32_t> tri_materials;    // optional per-triangle material section (empty => all 0)
    int32_t  base_vertex = 0;               // signed BaseVertexLocation support
    bool     two_sided = false;
    bool     alpha_test = false;
    bool     preserve_orig_vertices = false; // Stage 6a: collapse strictly to existing vertices (IB-only path)
    float    decode_error_margin = 1e-4f;   // conservative padding on bounds
};

struct BuilderConfig {
    uint32_t max_cluster_verts = kDefaultMaxVerts; // 64 or 128
    uint32_t max_cluster_tris  = kDefaultMaxTris;  // 64, 124, or 128
    uint32_t target_group_size = 4;                // clusters per DAG simplification group (4..8)
    uint32_t page_size_bytes   = 64u * 1024u;      // 32 KiB, 64 KiB, or 128 KiB
    float    target_reduction  = 0.5f;             // ~2x triangle reduction per DAG level
    float    max_normal_weight = 1.0f;
    float    max_uv_weight     = 0.5f;
    float    boundary_lock_weight = 1e6f;          // hard lock on group external boundary & seams
    bool     enable_dag_lod    = true;
    uint32_t max_dag_levels    = 10;
};

struct BuiltAsset {
    CvgFileHeader header{};
    std::vector<VgVertex>  vertices;        // original vertices (0..orig_vert_count) + simplified vertices (if !preserve_orig)
    std::vector<uint32_t>  cluster_remap;   // local vertex -> global vertex index in `vertices`
    std::vector<uint8_t>   cluster_indices; // local triangle indices [0..vertex_count-1]
    std::vector<uint32_t>  cluster_orig_tri;// original triangle ordinal (leaf clusters) or kInvalidId
    std::vector<VgCluster> clusters;
    std::vector<VgGroup>   groups;
    std::vector<uint32_t>  group_parent_deps; // flattened parent group IDs for every group
    std::vector<VgBvhNode> bvh_nodes;
    std::vector<uint32_t>  bvh_cluster_order; // leaf slice indexing into clusters[]
    std::vector<CvgPageDesc> pages;
    std::vector<uint8_t>   page_blobs;        // physical packed per-page payloads (remap + local indices) indexed by CvgPageDesc

    // Diagnostics collected during build
    uint32_t orig_vertex_count = 0;
    uint32_t orig_triangle_count = 0;
    uint32_t leaf_cluster_count = 0;
    uint32_t root_cluster_count = 0;
    uint32_t detected_source_open_edges = 0;
    uint32_t detected_source_nonmanifold_edges = 0;
    double   avg_cluster_fill_ratio = 0.0;
    double   vertex_duplication_ratio = 0.0;
    double   avg_cone_cutoff = 0.0;
    double   build_ms = 0.0;
};

// Stage 6 (P06-02): Distinguishes empirical sample lower bound from mathematically proven adaptive upper bound.
struct HausdorffBounds {
    float    empirical_lower_bound = 0.0f;
    float    conservative_upper_bound = 0.0f;
    uint32_t subdivisions_used = 0;
};
HausdorffBounds compute_triangle_mesh_hausdorff_bounds(
    const std::vector<VgVertex>& verts_a, const std::vector<uint32_t>& idx_a,
    const std::vector<VgVertex>& verts_b, const std::vector<uint32_t>& idx_b,
    float rel_tol = 0.05f, float abs_tol = 1e-4f, uint32_t max_subdivs = 256u);

// Stage 7: Read a single physical page's verified cluster payload directly from an on-disk .cvg file by file_offset.
struct StreamedPagePayload {
    uint32_t page_id = kInvalidId;
    uint32_t crc32 = 0;
    uint32_t byte_size = 0;
    std::vector<uint32_t> cluster_ids;
    std::vector<uint32_t> remap_offsets;
    std::vector<uint32_t> remap_counts;
    std::vector<uint32_t> index_offsets;
    std::vector<uint32_t> index_counts;
    std::vector<uint32_t> remap_data;
    std::vector<uint8_t>  local_index_data;
};
bool read_cvg_page_from_disk(
    const std::string& path,
    const CvgPageDesc& desc,
    StreamedPagePayload& out,
    std::string* err = nullptr);

// Stage 3 + Stage 6 + Stage 7 unified C++ builder
BuiltAsset build_virtual_geometry(const RawMeshInput& input, const BuilderConfig& cfg = {});

// Stage 3 exact lossless leaf-cluster reconstruction verification
struct EquivalenceReport {
    bool     exact_match = false;
    uint32_t expected_tris = 0;
    uint32_t reconstructed_tris = 0;
    uint32_t missing_tris = 0;
    uint32_t extra_tris = 0;
    uint32_t winding_mismatches = 0;
    uint32_t attribute_mismatches = 0;
};
EquivalenceReport verify_leaf_equivalence(const RawMeshInput& input, const BuiltAsset& asset);

// Stage 6 CPU Reference Stereo + Foveated DAG Cut Solver & Crack Auditor
struct CutResult {
    std::vector<uint8_t>  group_refined;     // 0 or 1 per group
    std::vector<uint32_t> selected_clusters; // cluster IDs active in this cut
    std::vector<uint32_t> missing_pages;     // page IDs requested due to residency deficit
    uint32_t selected_triangles = 0;
    float    max_active_error_px = 0.0f;
};

struct CutAudit {
    bool     valid = false;
    uint32_t double_owners = 0;
    uint32_t missing_coverage = 0;
    uint32_t boundary_cracks = 0; // open edges introduced by cut that didn't exist in source
    uint32_t non_resident_selected = 0;
};

// Computes exact conservative projection Jacobian upper bound for a world-space sphere
// under an arbitrary asymmetric stereo projection matrix (accounting for near plane, w division,
// viewport size, and asymmetric off-axis shift).
float compute_projection_jacobian_bound(const VgEyeCamera& eye, const float center_world[3], float radius_world);

// Computes conservative Frobenius/spectral stretch upper bound of a 4x4 transform's linear 3x3 part.
float compute_matrix_stretch_bound(const float m[16]);
float compute_matrix_det3x3(const float m[16]);

// Computes conservative minimum angular distance from eye gaze ray to world sphere [0..pi].
float compute_min_gaze_angle_rad(const VgEyeCamera& eye, const float center_world[3], float radius_world);

// Computes worst-eye normalized LOD score (> 1.0 means refine) matching HLSL vg_dag_lod_cut.hlsl bit-for-bit.
float compute_stereo_lod_score(
    const VgFrameConstants& frame,
    const VgInstance& inst,
    const float lod_center_local[3],
    float lod_radius_local,
    float lod_error_local);

// Reference CPU DAG cut solver: respects exact top-down closure and residency bitmask.
// If `page_resident` is empty, all pages are treated as resident.
CutResult solve_dag_cut_cpu(
    const BuiltAsset& asset,
    const VgFrameConstants& frame,
    const VgInstance& inst,
    const std::vector<uint8_t>& page_resident = {});

// Audits any cut for cracks, double owners, missing regions, and residency violations.
CutAudit audit_dag_cut(const BuiltAsset& asset, const CutResult& cut, const std::vector<uint8_t>& page_resident = {});

// Stage 3 & Stage 7 versioned .cvg binary serialization & strict validation
bool save_cvg_atomic(const BuiltAsset& asset, const std::string& path, std::string* err = nullptr);
bool load_cvg_validated(const std::string& path, BuiltAsset& out, std::string* err = nullptr);

// Stage 3/6 synthetic test mesh generators (in C++ per heavy float data rule)
RawMeshInput make_subdivided_grid_mesh(uint32_t nx, uint32_t ny, float size, float bump_amp, uint32_t seed);
RawMeshInput make_uv_sphere_mesh(uint32_t rings, uint32_t sectors, float radius, float detail_amp);
RawMeshInput make_building_facade_mesh(uint32_t floors, uint32_t bays, uint32_t detail_subdiv);
RawMeshInput make_adversarial_edge_cases_mesh(); // T-junctions, UV seams, thin wires, coincident faces, degenerates, dup indices

} // namespace cvr::vg
