#pragma once
// A mesh of any size as pages of clusters (tools/virtual_geometry/src/vg_giant.cpp): built a part at a time, drawn with no
// more in memory than what is looked at. Only the tree over the groups is always there; clusters, vertices and indices are in
// pages, which are read when a walk asks for them.
//
// The file: the header; the pages, packed (src/vg_giant_page.hpp), CVR_VGG_PAGE bytes each when they are not; the nodes, the
// groups, the pages' dependencies, where each page begins. Offsets in bytes.
// A group is what is taken apart together: its clusters are drawn where its error is too much, and what they were made of
// (`finer_group`) is not needed or not there. A page may be there only when all pages it depends on are, which all come
// behind it in the file: then every cut is closed, whatever is missing. The last page is always there.
#include <stdint.h>

#define CVR_VGG_MAGIC 0x31474756u   // "VGG1"
#define CVR_VGG_PAGE 65536u
#define CVR_VGG_NEVER 3.4e38f
#define CVR_VGG_NONE 0xFFFFFFFFu
#define CVR_VGG_LEAF 0x80000000u
#define CVR_VGG_VERTICES 64u
#define CVR_VGG_TRIANGLES 124u
#define CVR_VGG_VERSION 3u
#define CVR_VGG_TEXTURE 32768.0f    // a texture's place is in units of 1/32768
// `kinds`: what a vertex has beside its position, its normal and its place in the first texture.
#define CVR_VGG_TANGENT 1u
#define CVR_VGG_SECOND 2u
#define CVR_VGG_COLOUR 4u
// And of the whole: it is put into the chunk's box, whatever its own size; its triangles go round the other way than the chunk's
// (counterclockwise, seen from outside: the engine's go the other way).
#define CVR_VGG_FIT 8u
#define CVR_VGG_TURNED 16u

typedef struct CvrVggHeader {
    uint32_t magic, version;
    uint64_t triangles;              // of the source
    uint64_t drawn_triangles;        // of all levels together
    uint64_t file_bytes;
    float    step;                   // metres a unit of the positions' grid, a power of two: every vertex is on it
    uint32_t page_count, group_count, cluster_count, node_count, root_count, dependency_count, kinds;
    uint64_t nodes_at, groups_at, dependency_first_at, dependencies_at;
    uint64_t page_at_at;             // 64 bits a page and one more: from the file's beginning
    float    center[3], radius;
    // What it stands for in the game: the mesh, by its contents (rust/crates/cvr-render/src/virtual_geometry/lod/made.rs
    // `mesh_key`), and which of its chunks; it lies where that lies (but for CVR_VGG_FIT). All 0: nothing.
    uint64_t mesh[2];
    uint32_t chunk, indices;         // (of that chunk)
    float    relief;                 // metres it is off that chunk's surface, at most
    uint32_t reserved;
} CvrVggHeader;

// The sphere holds everything below; the error is the largest below.
typedef struct CvrVggNode {
    float    center[3], radius;
    float    error;
    uint32_t first;                  // the first child, or the group
    uint32_t count;                  // CVR_VGG_LEAF: a group
    uint32_t reserved;
} CvrVggNode;

typedef struct CvrVggGroup {
    uint32_t page;
    uint16_t at, count;              // words from the page's beginning; clusters, one behind the other
} CvrVggGroup;

// Its vertices are bit fields without gaps: x, y, z (`bits`, five each, from bit 0 on), the normal's two octahedral numbers of
// 12 bits, u and v (`bits`, five each, from bit 15 on), the tangent (`more` bit 10: how far it is turned about the normal, in
// 1024ths, and 1: the other tangent goes the other way), u and v of the second texture (`more`, five each, from bit 0 on), the
// colour (`more` bit 11; without it all have `colour`); then, at a whole word, three times six bits a triangle.
typedef struct CvrVggCluster {
    float    center[3], radius;
    float    finer_center[3], finer_radius;
    float    finer_error;            // below 0: the source's own triangles
    uint32_t finer_group;
    int32_t  base[3];                // of the positions, in units of the grid
    uint32_t bits;
    int32_t  uv_base[2];
    uint32_t counts;                 // vertices, triangles from bit 8 on, the level from bit 16 on
    uint32_t vertices_at, triangles_at;   // words from the page's beginning
    int8_t   cone[4];                // axis and cutoff, by 127; cutoff 127: faces every way
    uint32_t more;
    int32_t  uv1_base[2];
    uint32_t colour;
} CvrVggCluster;

#ifdef __cplusplus
extern "C" {
#endif
// A page of the file, `bytes` long, into CVR_VGG_PAGE bytes as the GPU reads them; 0: it is damaged.
int cvr_vgg_unpack(const uint8_t* packed, uint64_t bytes, uint32_t* page);
#ifdef __cplusplus
}
static_assert(sizeof(CvrVggNode) == 32 && sizeof(CvrVggGroup) == 8 && sizeof(CvrVggCluster) == 96, "read by the GPU as they are");
#endif
