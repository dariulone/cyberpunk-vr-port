#pragma once
// A chunk's triangles as clusters under a tree the GPU walks (rust/shaders/hlsl/vg_group_cut.hlsl, mode 7), in the game's
// own vertices: every cluster is a list of indices into the vertex streams the engine binds. The first clusters are the
// chunk's own index list cut into rows; every coarser one was made of a whole group of finer ones, whose outline it keeps.
#include "vg_lod_chain.h"

#ifdef __cplusplus
extern "C" {
#endif

// A node of the tree. The sphere holds everything below it, at every detail; the error is the largest below it.
typedef struct CvrVgNode {
    float    center[3];
    float    radius;
    float    error;              // mesh units; CVR_VG_NEVER: nothing coarser stands in for it
    uint32_t first;              // inner: the first child in the tree's nodes; a group: the first of its clusters in `members`
    uint32_t count;              // bit 31: a group
    uint32_t reserved;
} CvrVgNode;

// Drawn when its group's error is over what is allowed and that of the group it was made of is not.
typedef struct CvrVgCluster {
    float    center[3];          // of its own vertices
    float    radius;
    float    finer_center[3];    // the group it was made of
    float    finer_radius;
    float    finer_error;        // below 0: made of none, a row of the chunk's own list
    uint32_t first_index;        // into the tree's indices, which begin with the chunk's own list
    uint32_t index_count;
    int8_t   cone[4];            // axis and cutoff, by 127; cutoff 127: faces every way
} CvrVgCluster;
// The same cluster in the tree's pages: its own vertices, every stream of them one behind the other in each vertex, at a
// multiple of the vertex' size; behind them its indices, a byte each, which count those vertices. All of it is in one page of
// CVR_VG_PAGE bytes, counted from the first of the tree's; a tree of no more than one page may lie anywhere within one.
typedef struct CvrVgPlace {
    uint32_t at;                 // bytes from the tree's first
    uint32_t vertices;
} CvrVgPlace;
#define CVR_VG_PAGE 65536u
// The chunk's vertex streams, as the engine binds them: slots 0..3, all in the mesh buffer; a stride of 0: there is none.
typedef struct CvrVgStreams {
    uint32_t offset[4];
    uint32_t stride[4];
} CvrVgStreams;
#define CVR_VG_TREE_CLUSTERS 4096u   // of a tree, at most: a bit each in the shader
#define CVR_VG_TREE_ROOTS 32u        // of a tree, at most: one thread per root in vg_group_cut.hlsl
#define CVR_VG_NEVER 3.4e38f
#define CVR_VG_GROUP 0x80000000u

typedef struct CvrVgTree {
    uint32_t status;             // 0 not wanted, 1 a tree, 2 nothing to gain, 3 rejected input
    uint32_t node_offset, node_count;
    uint32_t root_count;         // the first nodes: one tree a level of detail
    uint32_t cluster_offset, cluster_count;
    uint32_t own_count;          // the first clusters: the chunk's own list, in its order
    uint32_t member_offset, member_count;
    uint32_t index_offset, index_count;    // the chunk's own list first
    uint32_t triangles;          // of the chunk's own list
    float    bounds_min[3], bounds_max[3];
    uint64_t page_offset;        // into the result's page bytes
    uint32_t page_bytes;         // 0: the tree has none (no streams were given)
    uint32_t vertex_bytes;       // a vertex of theirs
    uint32_t source_bytes;       // of the same chunk in the mesh buffer: its vertices and its own list
    uint32_t reserved;
} CvrVgTree;

typedef struct CvrVgTreeResult {
    void*               handle;
    const CvrVgTree*    trees;   // one per input chunk
    const CvrVgNode*    nodes;
    const CvrVgCluster* clusters;
    const uint32_t*     members;
    const uint16_t*     indices;
    uint32_t            tree_count, node_count, cluster_count, member_count, index_count, reserved;
    double              milliseconds;
    const CvrVgPlace*   places;  // one per cluster
    const uint8_t*      pages;
    uint64_t            page_bytes;
} CvrVgTreeResult;

// Returns 1 when `out` holds a result (freed with cvr_vg_tree_free). `streams`: one per chunk, or null: the trees have no pages.
int  cvr_vg_tree_build(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, const CvrVgStreams* streams, CvrVgTreeResult* out);
void cvr_vg_tree_free(void* handle);

// Where a tree is looked at from: an error e in a sphere (c, r) comes to e * scale / max(|c - eye| - r, near), and as much
// as `allowed` of that may be left out. A scale of 0: errors as they are, the same everywhere. An `allowed` below 0: the
// chunk's own list, whole.
typedef struct CvrVgView {
    float eye[3];
    float scale;
    float near_plane;
    float allowed;
} CvrVgView;
// What is drawn of a tree (the reference for the GPU's walk and for the tests). `selected`: a byte for every cluster.
// `visited`: the nodes looked at, or null. Returns the triangles.
uint32_t cvr_vg_tree_cut(const CvrVgTreeResult* result, uint32_t tree, const CvrVgView* view, uint8_t* selected, uint32_t* visited);

#ifdef __cplusplus
}
static_assert(sizeof(CvrVgNode) == 32 && sizeof(CvrVgCluster) == 48 && sizeof(CvrVgTree) == 96, "read by the GPU as they are");
#endif
