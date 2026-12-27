// CyberpunkVRPort Virtual Geometry -- C ABI bridge to C++20 vg_builder & .cvg cache.

#include "vg_c_api.h"
#include "vg_builder.hpp"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <limits>
#include <memory>
#include <vector>

using namespace cvr::vg;

namespace {

struct BuiltMeshHolder {
    BuiltAsset asset;
    std::vector<uint32_t> fallback_ib_u32;
};

struct PageReadHolder {
    StreamedPagePayload payload;
};

// IEEE-754 half-float (DXGI_FORMAT_R16G16B16A16_FLOAT = 10) to float32
inline float half_to_float(uint16_t h) {
    uint32_t s = uint32_t(h >> 15) << 31;
    uint32_t e = (h >> 10) & 0x1Fu;
    uint32_t m = h & 0x3FFu;
    uint32_t bits = 0;
    if (e == 0) {
        if (m == 0) {
            bits = s;
        } else {
            e = 127 - 14;
            while ((m & 0x400u) == 0) { m <<= 1; --e; }
            m &= 0x3FFu;
            bits = s | (e << 23) | (m << 13);
        }
    } else if (e == 31) {
        bits = s | 0x7F800000u | (m << 13);
    } else {
        bits = s | ((e + (127 - 15)) << 23) | (m << 13);
    }
    float f = 0.0f;
    std::memcpy(&f, &bits, 4);
    return f;
}

inline bool decode_position(const uint8_t* ptr, uint32_t avail, uint32_t dxgi_fmt, float out_pos[3]) {
    // Common DXGI_FORMAT values:
    //   2  = R32G32B32A32_FLOAT
    //   6  = R32G32B32_FLOAT
    //   10 = R16G16B16A16_FLOAT
    //   11 = R16G16B16A16_UNORM
    //   13 = R16G16B16A16_SNORM  (REDengine 2.51 quantized static mesh default!)
    //   14 = R16G16B16A16_SINT
    switch (dxgi_fmt) {
        case 2:
        case 6: {
            if (avail < 12) return false;
            std::memcpy(out_pos, ptr, 12);
            break;
        }
        case 10: {
            if (avail < 6) return false;
            uint16_t h[3]{};
            std::memcpy(h, ptr, 6);
            out_pos[0] = half_to_float(h[0]);
            out_pos[1] = half_to_float(h[1]);
            out_pos[2] = half_to_float(h[2]);
            break;
        }
        case 11: {
            if (avail < 6) return false;
            uint16_t u[3]{};
            std::memcpy(u, ptr, 6);
            out_pos[0] = float(u[0]) / 65535.0f;
            out_pos[1] = float(u[1]) / 65535.0f;
            out_pos[2] = float(u[2]) / 65535.0f;
            break;
        }
        case 13: {
            if (avail < 6) return false;
            int16_t s[3]{};
            std::memcpy(s, ptr, 6);
            out_pos[0] = std::max(-1.0f, float(s[0]) / 32767.0f);
            out_pos[1] = std::max(-1.0f, float(s[1]) / 32767.0f);
            out_pos[2] = std::max(-1.0f, float(s[2]) / 32767.0f);
            break;
        }
        case 14: {
            if (avail < 6) return false;
            int16_t s[3]{};
            std::memcpy(s, ptr, 6);
            out_pos[0] = float(s[0]) / 32767.0f;
            out_pos[1] = float(s[1]) / 32767.0f;
            out_pos[2] = float(s[2]) / 32767.0f;
            break;
        }
        default: {
            // Auto-detect: try R16G16B16A16_SNORM when stride == 8, else float3 when finite & bounded
            if (avail >= 12) {
                float f[3]{};
                std::memcpy(f, ptr, 12);
                if (std::isfinite(f[0]) && std::isfinite(f[1]) && std::isfinite(f[2]) &&
                    std::abs(f[0]) < 1e6f && std::abs(f[1]) < 1e6f && std::abs(f[2]) < 1e6f) {
                    out_pos[0] = f[0]; out_pos[1] = f[1]; out_pos[2] = f[2];
                    return true;
                }
            }
            if (avail >= 6) {
                int16_t s[3]{};
                std::memcpy(s, ptr, 6);
                out_pos[0] = std::max(-1.0f, float(s[0]) / 32767.0f);
                out_pos[1] = std::max(-1.0f, float(s[1]) / 32767.0f);
                out_pos[2] = std::max(-1.0f, float(s[2]) / 32767.0f);
                return true;
            }
            return false;
        }
    }
    return std::isfinite(out_pos[0]) && std::isfinite(out_pos[1]) && std::isfinite(out_pos[2]);
}

} // namespace

extern "C" int cvr_vg_build_mesh_from_raw(
    const uint8_t*      ib_bytes,
    uint32_t            ib_byte_len,
    uint32_t            ib_format_bits,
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
    CvrVgBuiltMeshView* out_view)
{
    if (!ib_bytes || !vb0_bytes || !out_view || index_count < 3 || (index_count % 3) != 0 || vb0_stride == 0) {
        return 0;
    }
    const uint32_t idx_elem_bytes = (ib_format_bits == 16) ? 2u : 4u;
    if (uint64_t(index_count) * idx_elem_bytes > ib_byte_len) {
        return 0;
    }
    const uint32_t num_verts = vb0_byte_len / vb0_stride;
    if (num_verts < 3 || num_verts > (1u << 22)) {
        return 0;
    }

    // Decode exact indices (preserving original signed base_vertex semantics!)
    std::vector<uint32_t> raw_indices(index_count);
    int64_t min_v = std::numeric_limits<int64_t>::max();
    int64_t max_v = std::numeric_limits<int64_t>::min();
    for (uint32_t i = 0; i < index_count; ++i) {
        uint32_t raw_i = 0;
        if (idx_elem_bytes == 2) {
            uint16_t v16 = 0;
            std::memcpy(&v16, ib_bytes + size_t(i) * 2, 2);
            raw_i = v16;
        } else {
            std::memcpy(&raw_i, ib_bytes + size_t(i) * 4, 4);
        }
        int64_t eff = int64_t(raw_i) + int64_t(base_vertex);
        if (eff < 0 || eff >= int64_t(num_verts)) {
            return 0; // out-of-range vertex index -> leave safely on stock!
        }
        raw_indices[i] = static_cast<uint32_t>(eff);
        min_v = std::min(min_v, eff);
        max_v = std::max(max_v, eff);
    }

    // Compute canonical content hash over exact raw IB subrange + referenced VB0 byte span + format
    uint64_t h = fnv1a64(ib_bytes, size_t(index_count) * idx_elem_bytes);
    const size_t vb_span_begin = size_t(min_v) * vb0_stride;
    const size_t vb_span_bytes = size_t(max_v - min_v + 1) * vb0_stride;
    if (vb_span_begin + vb_span_bytes <= vb0_byte_len) {
        h = fnv1a64(vb0_bytes + vb_span_begin, vb_span_bytes, h);
    }
    uint64_t meta[5] = {
        vs_hash, ps_hash,
        (uint64_t(vb0_stride) << 32) | uint64_t(pos_dxgi_format),
        (uint64_t(pos_byte_offset) << 32) | uint64_t(ib_format_bits),
        uint64_t(int64_t(base_vertex))
    };
    h = fnv1a64(meta, sizeof(meta), h);

    // Build cache filename if cache_dir_utf8 provided
    std::string cvg_path;
    if (cache_dir_utf8 && cache_dir_utf8[0] != '\0') {
        char fname[64];
        std::snprintf(fname, sizeof(fname), "%016llx.cvg", static_cast<unsigned long long>(h));
        std::filesystem::path p = std::filesystem::path(cache_dir_utf8) / fname;
        cvg_path = p.string();
    }

    auto holder = std::make_unique<BuiltMeshHolder>();
    holder->fallback_ib_u32 = raw_indices;

    bool loaded_from_disk = false;
    bool exact_eq = true;
    std::string err;

    if (!cvg_path.empty() && std::filesystem::exists(cvg_path)) {
        BuiltAsset cached{};
        if (load_cvg_validated(cvg_path, cached, &err) &&
            cached.header.orig_index_count == index_count &&
            cached.header.key.content_hash == h &&
            !cached.clusters.empty()) {
            holder->asset = std::move(cached);
            loaded_from_disk = true;
        }
    }

    if (!loaded_from_disk) {
        // Decode vertex array up to max_v + 1 so global vertex indices match REDengine VB0 1:1!
        RawMeshInput raw{};
        raw.vertices.resize(size_t(max_v) + 1);
        for (size_t vi = size_t(min_v); vi <= size_t(max_v); ++vi) {
            const uint8_t* vptr = vb0_bytes + vi * vb0_stride + pos_byte_offset;
            const uint32_t avail = (pos_byte_offset < vb0_stride) ? (vb0_stride - pos_byte_offset) : 0u;
            float p[3] = {0, 0, 0};
            if (!decode_position(vptr, avail, pos_dxgi_format, p)) {
                return 0;
            }
            VgVertex v{};
            v.pos[0] = p[0]; v.pos[1] = p[1]; v.pos[2] = p[2];
            v.normal[2] = 1.0f;
            v.tangent[0] = 1.0f; v.tangent[3] = 1.0f;
            raw.vertices[vi] = v;
        }
        // Derive smooth geometric normals from triangle faces so cone culling & VisBuffer shading have real normals
        for (uint32_t t = 0; t < index_count / 3; ++t) {
            uint32_t i0 = raw_indices[t * 3 + 0];
            uint32_t i1 = raw_indices[t * 3 + 1];
            uint32_t i2 = raw_indices[t * 3 + 2];
            const float* a = raw.vertices[i0].pos;
            const float* b = raw.vertices[i1].pos;
            const float* c = raw.vertices[i2].pos;
            float ux = b[0] - a[0], uy = b[1] - a[1], uz = b[2] - a[2];
            float vx = c[0] - a[0], vy = c[1] - a[1], vz = c[2] - a[2];
            float nx = uy * vz - uz * vy;
            float ny = uz * vx - ux * vz;
            float nz = ux * vy - uy * vx;
            for (uint32_t vi : {i0, i1, i2}) {
                raw.vertices[vi].normal[0] += nx;
                raw.vertices[vi].normal[1] += ny;
                raw.vertices[vi].normal[2] += nz;
            }
        }
        for (size_t vi = size_t(min_v); vi <= size_t(max_v); ++vi) {
            float* n = raw.vertices[vi].normal;
            float l = std::sqrt(n[0]*n[0] + n[1]*n[1] + n[2]*n[2]);
            if (l > 1e-8f) { n[0] /= l; n[1] /= l; n[2] /= l; }
            else { n[0] = 0.0f; n[1] = 0.0f; n[2] = 1.0f; }
        }

        raw.indices = raw_indices;
        raw.base_vertex = 0; // already resolved into absolute VB0 indices
        raw.preserve_orig_vertices = true; // CRITICAL: indices point directly into REDengine live VB0!
        raw.key.format_version = kCvgVersion;
        raw.key.vb_stride = vb0_stride;
        raw.key.ib_format = ib_format_bits;
        raw.key.index_count = index_count;
        raw.key.base_vertex = base_vertex;
        raw.key.source_hash_lo = vs_hash;
        raw.key.source_hash_hi = ps_hash;
        raw.key.material_section = static_cast<uint32_t>(ps_hash & 0xFFFFFFFFu);

        BuilderConfig cfg{};
        cfg.max_cluster_verts = 64;
        cfg.max_cluster_tris = 124;
        cfg.target_group_size = 4;
        cfg.page_size_bytes = 32u * 1024u;
        cfg.enable_dag_lod = (enable_dag_lod != 0u);
        cfg.max_dag_levels = 6;

        holder->asset = build_virtual_geometry(raw, cfg);
        // Pin the exact shared content hash so disk cache & runtime key agree 100%
        holder->asset.header.key.content_hash = h;
        auto eq = verify_leaf_equivalence(raw, holder->asset);
        exact_eq = eq.exact_match;
        if (!exact_eq || holder->asset.clusters.empty()) {
            return 0;
        }
        if (!cvg_path.empty()) {
            (void)save_cvg_atomic(holder->asset, cvg_path, &err);
        }
    }

    float bmin[3] = {1e30f, 1e30f, 1e30f};
    float bmax[3] = {-1e30f, -1e30f, -1e30f};
    for (const auto& cl : holder->asset.clusters) {
        for (int a = 0; a < 3; ++a) {
            bmin[a] = std::min(bmin[a], cl.aabb_min[a]);
            bmax[a] = std::max(bmax[a], cl.aabb_max[a]);
        }
    }

    std::memset(out_view, 0, sizeof(*out_view));
    const auto& a = holder->asset;
    out_view->content_hash      = h;
    out_view->from_disk_cache   = loaded_from_disk ? 1u : 0u;
    out_view->exact_equivalence = exact_eq ? 1u : 0u;
    out_view->header_ptr        = &a.header;
    out_view->vertices_ptr      = a.vertices.data();
    out_view->vertex_count      = static_cast<uint32_t>(a.vertices.size());
    out_view->clusters_ptr      = a.clusters.data();
    out_view->cluster_count     = static_cast<uint32_t>(a.clusters.size());
    out_view->groups_ptr        = a.groups.data();
    out_view->group_count       = static_cast<uint32_t>(a.groups.size());
    out_view->group_deps_ptr    = a.group_parent_deps.data();
    out_view->group_dep_count   = static_cast<uint32_t>(a.group_parent_deps.size());
    out_view->bvh_nodes_ptr     = a.bvh_nodes.data();
    out_view->bvh_node_count    = static_cast<uint32_t>(a.bvh_nodes.size());
    out_view->bvh_order_ptr     = a.bvh_cluster_order.data();
    out_view->bvh_order_count   = static_cast<uint32_t>(a.bvh_cluster_order.size());
    out_view->remap_ptr         = a.cluster_remap.data();
    out_view->remap_count       = static_cast<uint32_t>(a.cluster_remap.size());
    out_view->local_idx_ptr     = a.cluster_indices.data();
    out_view->local_idx_count   = static_cast<uint32_t>(a.cluster_indices.size());
    out_view->pages_ptr         = a.pages.data();
    out_view->page_count        = static_cast<uint32_t>(a.pages.size());
    out_view->fallback_ib_u32   = holder->fallback_ib_u32.data();
    out_view->fallback_ib_count = static_cast<uint32_t>(holder->fallback_ib_u32.size());
    std::memcpy(out_view->aabb_min, bmin, sizeof(bmin));
    std::memcpy(out_view->aabb_max, bmax, sizeof(bmax));
    out_view->build_ms          = a.build_ms;
    out_view->opaque_handle     = holder.release();
    return 1;
}

extern "C" void cvr_vg_free_built_mesh(void* opaque_handle) {
    delete static_cast<BuiltMeshHolder*>(opaque_handle);
}

extern "C" int cvr_vg_read_page_from_disk(
    const char*        cvg_path_utf8,
    const void*        page_desc_48b,
    CvrVgPageReadView* out_view)
{
    if (!cvg_path_utf8 || !page_desc_48b || !out_view) return 0;
    CvgPageDesc desc{};
    std::memcpy(&desc, page_desc_48b, sizeof(desc));
    auto holder = std::make_unique<PageReadHolder>();
    std::string err;
    if (!read_cvg_page_from_disk(cvg_path_utf8, desc, holder->payload, &err)) {
        return 0;
    }
    const auto& p = holder->payload;
    std::memset(out_view, 0, sizeof(*out_view));
    out_view->page_id           = p.page_id;
    out_view->crc32             = p.crc32;
    out_view->byte_size         = p.byte_size;
    out_view->cluster_count     = static_cast<uint32_t>(p.cluster_ids.size());
    out_view->cluster_ids       = p.cluster_ids.data();
    out_view->remap_offsets     = p.remap_offsets.data();
    out_view->remap_counts      = p.remap_counts.data();
    out_view->index_offsets     = p.index_offsets.data();
    out_view->index_counts      = p.index_counts.data();
    out_view->remap_data        = p.remap_data.data();
    out_view->remap_total       = static_cast<uint32_t>(p.remap_data.size());
    out_view->local_index_data  = p.local_index_data.data();
    out_view->local_index_total = static_cast<uint32_t>(p.local_index_data.size());
    out_view->opaque_handle     = holder.release();
    return 1;
}

extern "C" void cvr_vg_free_page_read(void* opaque_handle) {
    delete static_cast<PageReadHolder*>(opaque_handle);
}
