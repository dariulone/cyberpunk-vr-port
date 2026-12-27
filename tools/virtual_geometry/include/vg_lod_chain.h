#pragma once
// LOD chains over the game's own vertices: every level is an index list into the vertex streams the engine already
// binds, so skinning, shading, velocity and material state stay the engine's. One call builds the chunks of one mesh.
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// One chunk of a REDengine 2.51 CRenderMesh, as its 248-byte chunk record and 144-byte binding record describe it.
typedef struct CvrVgLodChunk {
    uint32_t index_offset;       // bytes into the mesh buffer; 16-bit indices
    uint32_t index_count;
    uint32_t stream_offset[5];   // bytes into the mesh buffer
    uint8_t  stream_stride[8];
    uint8_t  elements[160];      // 32 x { type, usage, usage index, stream, per instance }
    float    quant_scale[4];
    float    quant_offset[4];
    uint32_t lod_mask;           // chunks that share a bit are drawn together
    uint32_t vertex_factory;
    uint32_t two_sided;          // the engine may draw the first half of the index list alone
    uint32_t replaces;           // 1 + the chunk whose index list the engine replaced by this one; 0: the mesh's own
    uint32_t wanted;             // 1: build this chunk; 0: only its border positions matter
} CvrVgLodChunk;

typedef struct CvrVgLodLevel {
    uint32_t first_index;        // into the result's index list
    uint32_t index_count;
    float    error;              // mesh units: position deviation, with attribute deviation folded in
    uint32_t reserved;
} CvrVgLodLevel;

// The vertices a joint moves, as the mesh stores them: a skinned chunk lies in the hull of its joints' moved spheres.
typedef struct CvrVgLodJoint {
    uint32_t joint;
    float    center[3];
    float    radius;
} CvrVgLodJoint;

typedef struct CvrVgLodChain {
    uint32_t status;             // 0 not wanted, 1 levels, 2 nothing to gain, 3 rejected input
    uint32_t level_offset;       // into the result's level list; level 0 (the engine's own indices) is not listed
    uint32_t level_count;
    uint32_t mirrored_half;      // 1: the second half of the source is the first with its winding reversed
    float    bounds_min[3];
    float    bounds_max[3];
    uint32_t joint_offset;       // into the result's joint list; none for a chunk without a skeleton
    uint32_t joint_count;
} CvrVgLodChain;

typedef struct CvrVgLodResult {
    void*                handle;
    const CvrVgLodChain* chains;       // one per input chunk
    const CvrVgLodLevel* levels;
    const uint16_t*      indices;
    const CvrVgLodJoint* joints;
    uint32_t             chain_count;
    uint32_t             level_count;
    uint32_t             index_count;
    uint32_t             reserved;
    uint64_t             source_triangles;
    double               milliseconds;
} CvrVgLodResult;

// Returns 1 when `out` holds a result (freed with cvr_vg_lod_free).
int  cvr_vg_lod_build(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, CvrVgLodResult* out);
void cvr_vg_lod_free(void* handle);

// How far the engine's own levels of a mesh are from its finest one, all chunks of a level together: `errors[l]` is in mesh
// units, the farthest of the points looked at from the other surface, both ways: every corner of either, and of its triangles
// what is not settled to a tenth by those, down to an 80th of the mesh's radius. (Positions alone; no bound, but near one.) 0 for the finest and what is
// no level of the mesh. Below 0: not known, a chunk of the level or of the finest one could not be read. No more than a 20th
// of the radius is told apart. Returns the finest level, or -1.
int  cvr_vg_lod_errors(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, float errors[8]);

#ifdef __cplusplus
}
#endif
