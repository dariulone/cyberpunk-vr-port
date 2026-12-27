#pragma once
// CyberpunkVRPort Virtual Geometry -- C ABI bridge to compiled C++20 vg_core builder & .cvg cache.
// Linked directly into cyberpunkvrport_stereo so all heavy floating-point geometry/DAG/Hausdorff/BVH
// computation runs in compiled C++20 (never in scripts or unoptimized glue).

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct CvrVgBuiltMeshView {
    void*       opaque_handle;      // pass to cvr_vg_free_built_mesh()
    uint64_t    content_hash;
    uint32_t    from_disk_cache;    // 1 = loaded validated .cvg from disk, 0 = freshly built & saved
    uint32_t    exact_equivalence;  // 1 = verify_leaf_equivalence passed bit-exact

    const void* header_ptr;         // CvgFileHeader* (128 bytes)
    const void* vertices_ptr;       // VgVertex* (48B each)
    uint32_t    vertex_count;
    const void* clusters_ptr;       // VgCluster* (128B each)
    uint32_t    cluster_count;
    const void* groups_ptr;         // VgGroup* (64B each)
    uint32_t    group_count;
    const void* group_deps_ptr;     // uint32_t*
    uint32_t    group_dep_count;
    const void* bvh_nodes_ptr;      // VgBvhNode* (64B each)
    uint32_t    bvh_node_count;
    const void* bvh_order_ptr;      // uint32_t*
    uint32_t    bvh_order_count;
    const void* remap_ptr;          // uint32_t*
    uint32_t    remap_count;
    const void* local_idx_ptr;      // uint8_t*
    uint32_t    local_idx_count;
    const void* pages_ptr;          // CvgPageDesc* (48B each)
    uint32_t    page_count;
    const void* fallback_ib_u32;    // uint32_t[index_count] (decoded absolute vertex indices for ExecuteIndirect)
    uint32_t    fallback_ib_count;

    float       aabb_min[3];
    float       aabb_max[3];
    double      build_ms;
} CvrVgBuiltMeshView;

typedef struct CvrVgPageReadView {
    void*           opaque_handle;  // pass to cvr_vg_free_page_read()
    uint32_t        page_id;
    uint32_t        crc32;
    uint32_t        byte_size;
    uint32_t        cluster_count;
    const uint32_t* cluster_ids;
    const uint32_t* remap_offsets;
    const uint32_t* remap_counts;
    const uint32_t* index_offsets;
    const uint32_t* index_counts;
    const uint32_t* remap_data;
    uint32_t        remap_total;
    const uint8_t*  local_index_data;
    uint32_t        local_index_total;
} CvrVgPageReadView;

// Build (or load validated from disk cache) a Virtual Geometry .cvg asset from captured game IB + VB0 bytes.
// pos_dxgi_format: DXGI_FORMAT of POSITION element (0 => auto-detect R32G32B32_FLOAT vs R16G16B16A16_SNORM).
// Returns 1 on success (out_view populated), 0 on invalid/degenerate input.
int cvr_vg_build_mesh_from_raw(
    const uint8_t*      ib_bytes,
    uint32_t            ib_byte_len,
    uint32_t            ib_format_bits, // 16 or 32
    uint32_t            index_count,
    int32_t             base_vertex,
    const uint8_t*      vb0_bytes,
    uint32_t            vb0_byte_len,
    uint32_t            vb0_stride,
    uint32_t            pos_dxgi_format,
    uint32_t            pos_byte_offset,
    uint64_t            vs_hash,
    uint64_t            ps_hash,
    const char*         cache_dir_utf8,
    uint32_t            enable_dag_lod,
    CvrVgBuiltMeshView* out_view);

void cvr_vg_free_built_mesh(void* opaque_handle);

// Stage 7: Read and CRC32-verify a single physical page directly from an on-disk .cvg file by CvgPageDesc.
int cvr_vg_read_page_from_disk(
    const char*        cvg_path_utf8,
    const void*        page_desc_48b,
    CvrVgPageReadView* out_view);

void cvr_vg_free_page_read(void* opaque_handle);

#ifdef __cplusplus
}
#endif
