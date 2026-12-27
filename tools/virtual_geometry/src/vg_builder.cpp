// CyberpunkVRPort Virtual Geometry -- C++20 Meshlet Builder, Hierarchical DAG Simplifier,
// Conservative Stereo+Foveated LOD Cut Solver, Crack Auditor, and Paged .cvg Container.

#include "vg_builder.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <limits>
#include <map>
#include <numeric>
#include <queue>
#include <set>
#include <unordered_map>
#include <unordered_set>

namespace cvr::vg {
namespace {

struct Vec3 {
    float x = 0.0f, y = 0.0f, z = 0.0f;
    Vec3() = default;
    Vec3(float X, float Y, float Z) : x(X), y(Y), z(Z) {}
    explicit Vec3(const float p[3]) : x(p[0]), y(p[1]), z(p[2]) {}
    Vec3 operator+(const Vec3& o) const { return {x + o.x, y + o.y, z + o.z}; }
    Vec3 operator-(const Vec3& o) const { return {x - o.x, y - o.y, z - o.z}; }
    Vec3 operator*(float s) const { return {x * s, y * s, z * s}; }
};

inline float dot3(const Vec3& a, const Vec3& b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
inline Vec3 cross3(const Vec3& a, const Vec3& b) {
    return {a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x};
}
inline float len3(const Vec3& v) { return std::sqrt(dot3(v, v)); }
inline Vec3 norm3(const Vec3& v) {
    float l = len3(v);
    return (l > 1e-20f) ? (v * (1.0f / l)) : Vec3{0.0f, 0.0f, 1.0f};
}

struct PosKey {
    uint32_t x, y, z;
    bool operator==(const PosKey& o) const { return x == o.x && y == o.y && z == o.z; }
    bool operator<(const PosKey& o) const {
        if (x != o.x) return x < o.x;
        if (y != o.y) return y < o.y;
        return z < o.z;
    }
};

inline uint32_t float_bits_canon(float v) {
    if (v == 0.0f) return 0u; // unify -0.0 and +0.0
    uint32_t bits = 0;
    std::memcpy(&bits, &v, 4);
    return bits;
}

inline PosKey pos_key(const float p[3]) {
    return {float_bits_canon(p[0]), float_bits_canon(p[1]), float_bits_canon(p[2])};
}

struct PosKeyHash {
    size_t operator()(const PosKey& k) const {
        uint64_t h = 14695981039346656037ull;
        auto mix = [&](uint32_t v) {
            h ^= v;
            h *= 1099511628211ull;
        };
        mix(k.x); mix(k.y); mix(k.z);
        return static_cast<size_t>(h);
    }
};

struct EdgeKey {
    uint32_t a, b;
    bool operator==(const EdgeKey& o) const { return a == o.a && b == o.b; }
    bool operator<(const EdgeKey& o) const { return a != o.a ? a < o.a : b < o.b; }
};

inline EdgeKey make_edge(uint32_t u, uint32_t v) {
    return (u < v) ? EdgeKey{u, v} : EdgeKey{v, u};
}

struct EdgeKeyHash {
    size_t operator()(const EdgeKey& e) const {
        uint64_t k = (uint64_t(e.a) << 32) | uint64_t(e.b);
        k ^= k >> 33;
        k *= 0xff51afd7ed558ccdull;
        k ^= k >> 33;
        return static_cast<size_t>(k);
    }
};

struct WorkTri {
    uint32_t v[3];
    uint32_t material;
    uint32_t orig_tri; // kInvalidId for simplified triangles
};

struct Sphere {
    Vec3 center;
    float radius = 0.0f;
};

Sphere merge_spheres(const Sphere& a, const Sphere& b) {
    if (a.radius < 0.0f) return b;
    if (b.radius < 0.0f) return a;
    Vec3 d = b.center - a.center;
    float dist = len3(d);
    if (dist + b.radius <= a.radius) return a;
    if (dist + a.radius <= b.radius) return b;
    float new_r = 0.5f * (dist + a.radius + b.radius);
    Vec3 new_c = a.center + d * ((new_r - a.radius) / std::max(dist, 1e-20f));
    return {new_c, new_r};
}

Sphere compute_bounding_sphere(const std::vector<Vec3>& pts, float pad) {
    if (pts.empty()) return {{0, 0, 0}, pad};
    // Ritter's bounding sphere followed by exact enclosing expansion pass
    Vec3 bmin = pts[0], bmax = pts[0];
    for (const auto& p : pts) {
        bmin.x = std::min(bmin.x, p.x); bmin.y = std::min(bmin.y, p.y); bmin.z = std::min(bmin.z, p.z);
        bmax.x = std::max(bmax.x, p.x); bmax.y = std::max(bmax.y, p.y); bmax.z = std::max(bmax.z, p.z);
    }
    Vec3 c = (bmin + bmax) * 0.5f;
    float r2 = 0.0f;
    for (const auto& p : pts) {
        Vec3 d = p - c;
        r2 = std::max(r2, dot3(d, d));
    }
    float r = std::sqrt(r2);
    // Exact Ritter refinement: try extreme points to tighten while remaining strictly enclosing
    Vec3 alt_c = c;
    float alt_r = r;
    {
        size_t i0 = 0, i1 = 0;
        float best = -1.0f;
        for (size_t i = 0; i < pts.size(); ++i) {
            float d2 = dot3(pts[i] - pts[0], pts[i] - pts[0]);
            if (d2 > best) { best = d2; i0 = i; }
        }
        best = -1.0f;
        for (size_t i = 0; i < pts.size(); ++i) {
            float d2 = dot3(pts[i] - pts[i0], pts[i] - pts[i0]);
            if (d2 > best) { best = d2; i1 = i; }
        }
        alt_c = (pts[i0] + pts[i1]) * 0.5f;
        alt_r = 0.5f * len3(pts[i1] - pts[i0]);
        for (const auto& p : pts) {
            Vec3 d = p - alt_c;
            float dist = len3(d);
            if (dist > alt_r) {
                float nr = 0.5f * (alt_r + dist);
                alt_c = alt_c + d * ((nr - alt_r) / std::max(dist, 1e-20f));
                alt_r = nr;
            }
        }
    }
    if (alt_r < r) { c = alt_c; r = alt_r; }
    // Final strict verification pass to eliminate any FP rounding gap
    float max_dist = 0.0f;
    for (const auto& p : pts) {
        max_dist = std::max(max_dist, len3(p - c));
    }
    return {c, std::max(r, max_dist) + pad};
}

// Compute tight cluster bounds + conservative normal cone (meshoptimizer / Nanite proof)
void compute_cluster_bounds(
    VgCluster& cl,
    const std::vector<VgVertex>& verts,
    const std::vector<uint32_t>& remap,
    const std::vector<uint8_t>& local_idx,
    bool two_sided,
    float pad)
{
    std::vector<Vec3> pts;
    pts.reserve(cl.vertex_count);
    Vec3 bmin{1e30f, 1e30f, 1e30f};
    Vec3 bmax{-1e30f, -1e30f, -1e30f};
    for (uint32_t i = 0; i < cl.vertex_count; ++i) {
        const auto& v = verts[remap[cl.vertex_offset + i]];
        Vec3 p(v.pos);
        pts.push_back(p);
        bmin.x = std::min(bmin.x, p.x); bmin.y = std::min(bmin.y, p.y); bmin.z = std::min(bmin.z, p.z);
        bmax.x = std::max(bmax.x, p.x); bmax.y = std::max(bmax.y, p.y); bmax.z = std::max(bmax.z, p.z);
    }
    if (cl.vertex_count == 0) {
        bmin = bmax = {0, 0, 0};
    }
    Sphere sp = compute_bounding_sphere(pts, pad);
    cl.bounds_center[0] = sp.center.x; cl.bounds_center[1] = sp.center.y; cl.bounds_center[2] = sp.center.z;
    cl.bounds_radius = sp.radius;
    cl.aabb_min[0] = bmin.x - pad; cl.aabb_min[1] = bmin.y - pad; cl.aabb_min[2] = bmin.z - pad;
    cl.aabb_max[0] = bmax.x + pad; cl.aabb_max[1] = bmax.y + pad; cl.aabb_max[2] = bmax.z + pad;

    // Default: cone culling disabled
    cl.cone_apex[0] = sp.center.x; cl.cone_apex[1] = sp.center.y; cl.cone_apex[2] = sp.center.z;
    cl.cone_axis[0] = 0.0f; cl.cone_axis[1] = 0.0f; cl.cone_axis[2] = 1.0f;
    cl.cone_cutoff = 1.0f;
    cl.flags &= ~kClusterFlagConeValid;

    if (two_sided || cl.triangle_count == 0) {
        if (two_sided) cl.flags |= kClusterFlagTwoSided;
        return;
    }

    // Collect triangle normals (front-face winding: cross(p1-p0, p2-p0))
    std::vector<Vec3> normals;
    normals.reserve(cl.triangle_count);
    Vec3 n_sum{0, 0, 0};
    for (uint32_t t = 0; t < cl.triangle_count; ++t) {
        uint32_t i0 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 0]];
        uint32_t i1 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 1]];
        uint32_t i2 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 2]];
        Vec3 p0(verts[i0].pos), p1(verts[i1].pos), p2(verts[i2].pos);
        Vec3 cr = cross3(p1 - p0, p2 - p0);
        float area2 = len3(cr);
        if (area2 <= 1e-12f) continue; // degenerate triangle does not orient the cone
        Vec3 n = cr * (1.0f / area2);
        normals.push_back(n);
        n_sum = n_sum + n;
    }
    if (normals.empty()) return;
    float axis_len = len3(n_sum);
    if (axis_len <= 1e-6f) return;
    Vec3 axis = n_sum * (1.0f / axis_len);

    // Minimum dot(axis, n_t) determines cone half-angle
    float min_dp = 1.0f;
    for (const auto& n : normals) {
        min_dp = std::min(min_dp, dot3(axis, n));
    }
    if (min_dp <= 0.1f) {
        // Cone half-angle >= ~84 deg: disable cone cull conservatively
        return;
    }

    // Compute apex P = center - axis * max_p
    float max_p = 0.0f;
    for (uint32_t t = 0; t < cl.triangle_count; ++t) {
        uint32_t i0 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 0]];
        uint32_t i1 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 1]];
        uint32_t i2 = remap[cl.vertex_offset + local_idx[cl.index_offset + t * 3 + 2]];
        Vec3 p0(verts[i0].pos), p1(verts[i1].pos), p2(verts[i2].pos);
        Vec3 cr = cross3(p1 - p0, p2 - p0);
        float area2 = len3(cr);
        if (area2 <= 1e-12f) continue;
        Vec3 n = cr * (1.0f / area2);
        float denom = dot3(axis, n);
        if (denom <= 1e-4f) return;
        float d0 = dot3(p0 - sp.center, n) / denom;
        float d1 = dot3(p1 - sp.center, n) / denom;
        float d2 = dot3(p2 - sp.center, n) / denom;
        max_p = std::max(max_p, std::max(d0, std::max(d1, d2)));
    }
    Vec3 apex = sp.center - axis * (max_p + pad);
    float sin_alpha = std::sqrt(std::max(0.0f, 1.0f - min_dp * min_dp));
    float cutoff = sin_alpha + 2e-3f; // conservative margin against grazing precision
    if (cutoff >= 0.995f) return;

    cl.cone_apex[0] = apex.x; cl.cone_apex[1] = apex.y; cl.cone_apex[2] = apex.z;
    cl.cone_axis[0] = axis.x; cl.cone_axis[1] = axis.y; cl.cone_axis[2] = axis.z;
    cl.cone_cutoff = cutoff;
    cl.flags |= kClusterFlagConeValid;
}

// Partition a list of triangles (grouped by material) into compact meshlet clusters
std::vector<uint32_t> build_clusters_for_triangles(
    const std::vector<WorkTri>& tris,
    const std::vector<VgVertex>& verts,
    const BuilderConfig& cfg,
    bool is_leaf,
    bool two_sided,
    bool alpha_test,
    float pad,
    BuiltAsset& asset)
{
    std::vector<uint32_t> created_ids;
    if (tris.empty()) return created_ids;

    // Group triangles strictly by material section so a cluster never mixes materials
    std::map<uint32_t, std::vector<uint32_t>> by_mat;
    for (uint32_t i = 0; i < tris.size(); ++i) {
        by_mat[tris[i].material].push_back(i);
    }

    const uint32_t max_v = std::clamp(cfg.max_cluster_verts, 16u, kMaxClusterVerts);
    const uint32_t max_t = std::clamp(cfg.max_cluster_tris, 8u, kMaxClusterTris);

    for (auto& [mat, tri_list] : by_mat) {
        const uint32_t n = static_cast<uint32_t>(tri_list.size());
        // Build vertex->local-tri incidence list within this material section
        std::unordered_map<uint32_t, std::vector<uint32_t>> vert_tris;
        vert_tris.reserve(n * 2);
        std::vector<Vec3> centroids(n);
        for (uint32_t li = 0; li < n; ++li) {
            const auto& t = tris[tri_list[li]];
            Vec3 p0(verts[t.v[0]].pos), p1(verts[t.v[1]].pos), p2(verts[t.v[2]].pos);
            centroids[li] = (p0 + p1 + p2) * (1.0f / 3.0f);
            vert_tris[t.v[0]].push_back(li);
            vert_tris[t.v[1]].push_back(li);
            vert_tris[t.v[2]].push_back(li);
        }

        // Spatial ordering for deterministic seed selection (Morton-like axis sort)
        std::vector<uint32_t> seed_order(n);
        std::iota(seed_order.begin(), seed_order.end(), 0u);
        std::sort(seed_order.begin(), seed_order.end(), [&](uint32_t a, uint32_t b) {
            if (centroids[a].x != centroids[b].x) return centroids[a].x < centroids[b].x;
            if (centroids[a].y != centroids[b].y) return centroids[a].y < centroids[b].y;
            return centroids[a].z < centroids[b].z;
        });

        std::vector<uint8_t> used(n, 0);
        std::vector<uint32_t> vert_in_cluster(verts.size(), kInvalidId);
        uint32_t seed_cursor = 0;
        uint32_t remaining = n;

        std::vector<uint32_t> frontier;
        std::vector<uint32_t> cur_verts;
        std::vector<uint32_t> cur_tris;
        frontier.reserve(256);
        cur_verts.reserve(max_v);
        cur_tris.reserve(max_t);

        while (remaining > 0) {
            while (seed_cursor < n && used[seed_order[seed_cursor]]) ++seed_cursor;
            if (seed_cursor >= n) break;

            uint32_t seed = seed_order[seed_cursor];
            cur_verts.clear();
            cur_tris.clear();
            frontier.clear();

            Vec3 cluster_center = centroids[seed];
            auto add_tri = [&](uint32_t li) {
                used[li] = 1;
                --remaining;
                cur_tris.push_back(li);
                const auto& t = tris[tri_list[li]];
                for (int k = 0; k < 3; ++k) {
                    uint32_t gv = t.v[k];
                    if (vert_in_cluster[gv] == kInvalidId) {
                        vert_in_cluster[gv] = static_cast<uint32_t>(cur_verts.size());
                        cur_verts.push_back(gv);
                        for (uint32_t nb : vert_tris[gv]) {
                            if (!used[nb]) frontier.push_back(nb);
                        }
                    }
                }
                float inv_cnt = 1.0f / static_cast<float>(cur_tris.size());
                cluster_center = cluster_center * (1.0f - inv_cnt) + centroids[li] * inv_cnt;
            };

            add_tri(seed);

            while (cur_tris.size() < max_t && remaining > 0) {
                uint32_t best_li = kInvalidId;
                float best_score = -1e30f;

                // Compact frontier and score candidates by shared vertices + spatial proximity
                size_t write_idx = 0;
                for (size_t fi = 0; fi < frontier.size(); ++fi) {
                    uint32_t li = frontier[fi];
                    if (used[li]) continue;
                    frontier[write_idx++] = li;

                    const auto& t = tris[tri_list[li]];
                    uint32_t new_v = 0;
                    uint32_t shared_v = 0;
                    for (int k = 0; k < 3; ++k) {
                        if (vert_in_cluster[t.v[k]] != kInvalidId) {
                            ++shared_v;
                        } else {
                            // avoid double counting duplicate vertex within same degenerate tri
                            bool dup = false;
                            for (int j = 0; j < k; ++j) if (t.v[j] == t.v[k]) dup = true;
                            if (!dup) ++new_v;
                        }
                    }
                    if (cur_verts.size() + new_v > max_v) continue;

                    Vec3 d = centroids[li] - cluster_center;
                    float dist2 = dot3(d, d);
                    float score = float(shared_v) * 4.0f - std::sqrt(dist2 + 1e-6f);
                    if (score > best_score) {
                        best_score = score;
                        best_li = li;
                    }
                }
                frontier.resize(write_idx);

                if (best_li == kInvalidId) {
                    // Check if we can pull nearest disconnected triangle when cluster is very small
                    if (cur_tris.size() < max_t / 4 && cur_verts.size() + 3 <= max_v) {
                        float near_d2 = 1e30f;
                        uint32_t near_li = kInvalidId;
                        uint32_t scan_limit = std::min(n, seed_cursor + 64u);
                        for (uint32_t s = seed_cursor; s < scan_limit; ++s) {
                            uint32_t cand = seed_order[s];
                            if (used[cand]) continue;
                            Vec3 d = centroids[cand] - cluster_center;
                            float d2 = dot3(d, d);
                            if (d2 < near_d2) { near_d2 = d2; near_li = cand; }
                        }
                        if (near_li != kInvalidId) {
                            best_li = near_li;
                        }
                    }
                }

                if (best_li == kInvalidId) break;
                add_tri(best_li);
            }

            // Emit VgCluster
            VgCluster cl{};
            cl.vertex_count = static_cast<uint32_t>(cur_verts.size());
            cl.triangle_count = static_cast<uint32_t>(cur_tris.size());
            cl.vertex_offset = static_cast<uint32_t>(asset.cluster_remap.size());
            cl.index_offset = static_cast<uint32_t>(asset.cluster_indices.size());
            cl.material_section = mat;
            cl.creator_group_id = kInvalidId;
            cl.parent_group_id = kInvalidId;
            cl.lod_error = 0.0f;
            cl.parent_lod_error = std::numeric_limits<float>::max();
            cl.flags = (is_leaf ? kClusterFlagIsLeaf : 0u)
                     | (two_sided ? kClusterFlagTwoSided : 0u)
                     | (alpha_test ? kClusterFlagAlphaTest : 0u);

            for (uint32_t gv : cur_verts) {
                asset.cluster_remap.push_back(gv);
            }
            for (uint32_t li : cur_tris) {
                const auto& t = tris[tri_list[li]];
                for (int k = 0; k < 3; ++k) {
                    asset.cluster_indices.push_back(static_cast<uint8_t>(vert_in_cluster[t.v[k]]));
                }
                asset.cluster_orig_tri.push_back(t.orig_tri);
            }

            compute_cluster_bounds(cl, verts, asset.cluster_remap, asset.cluster_indices, two_sided, pad);
            cl.lod_bounds_center[0] = cl.bounds_center[0];
            cl.lod_bounds_center[1] = cl.bounds_center[1];
            cl.lod_bounds_center[2] = cl.bounds_center[2];
            cl.lod_bounds_radius = cl.bounds_radius;

            uint32_t cl_id = static_cast<uint32_t>(asset.clusters.size());
            asset.clusters.push_back(cl);
            created_ids.push_back(cl_id);

            // Reset scratch table
            for (uint32_t gv : cur_verts) vert_in_cluster[gv] = kInvalidId;
        }
    }

    return created_ids;
}

// Garland-Heckbert symmetric 4x4 quadric matrix (10 unique doubles for numerical stability)
struct Quadric {
    double a00 = 0, a01 = 0, a02 = 0, a03 = 0;
    double          a11 = 0, a12 = 0, a13 = 0;
    double                   a22 = 0, a23 = 0;
    double                            a33 = 0;

    void add_plane(double a, double b, double c, double d, double w = 1.0) {
        a00 += w * a * a; a01 += w * a * b; a02 += w * a * c; a03 += w * a * d;
        a11 += w * b * b; a12 += w * b * c; a13 += w * b * d;
        a22 += w * c * c; a23 += w * c * d;
        a33 += w * d * d;
    }

    Quadric operator+(const Quadric& o) const {
        return {
            a00 + o.a00, a01 + o.a01, a02 + o.a02, a03 + o.a03,
            a11 + o.a11, a12 + o.a12, a13 + o.a13,
            a22 + o.a22, a23 + o.a23,
            a33 + o.a33
        };
    }

    double eval(double x, double y, double z) const {
        double v = a00*x*x + 2*a01*x*y + 2*a02*x*z + 2*a03*x
                 + a11*y*y + 2*a12*y*z + 2*a13*y
                 + a22*z*z + 2*a23*z + a33;
        return std::max(0.0, v);
    }

    bool solve_optimal(Vec3& out) const {
        double det = a00 * (a11 * a22 - a12 * a12)
                   - a01 * (a01 * a22 - a12 * a02)
                   + a02 * (a01 * a12 - a11 * a02);
        if (std::abs(det) < 1e-10) return false;
        double inv = 1.0 / det;
        double c00 =  (a11 * a22 - a12 * a12);
        double c01 = -(a01 * a22 - a12 * a02);
        double c02 =  (a01 * a12 - a11 * a02);
        double c11 =  (a00 * a22 - a02 * a02);
        double c12 = -(a00 * a12 - a01 * a02);
        double c22 =  (a00 * a11 - a01 * a01);
        out.x = static_cast<float>(-(c00 * a03 + c01 * a13 + c02 * a23) * inv);
        out.y = static_cast<float>(-(c01 * a03 + c11 * a13 + c12 * a23) * inv);
        out.z = static_cast<float>(-(c02 * a03 + c12 * a13 + c22 * a23) * inv);
        return std::isfinite(out.x) && std::isfinite(out.y) && std::isfinite(out.z);
    }
};

// Boundary-locked QEM simplifier for one DAG group.
// Guarantees:
//   1. Every external boundary vertex (shared with any cluster outside this group,
//      open mesh boundary, material boundary, or non-manifold seam) NEVER moves and NEVER vanishes.
//   2. No triangle flips (normal dot > 0.25) and no new non-manifold edges.
//   3. Returns conservative geometric error (max(sqrt(qem_err), vertex_displacement_bound)).
struct GroupSimplifyOutput {
    std::vector<WorkTri> tris;
    float conservative_error = 0.0f;
    bool  made_progress = false;
};

// Exact point-to-triangle Euclidean distance (Ericson, Real-Time Collision Detection §5.1.5)
float point_to_triangle_dist(const Vec3& p, const Vec3& a, const Vec3& b, const Vec3& c) {
    Vec3 ab = b - a, ac = c - a, ap = p - a;
    float d1 = dot3(ab, ap), d2 = dot3(ac, ap);
    if (d1 <= 0.0f && d2 <= 0.0f) return len3(p - a);

    Vec3 bp = p - b;
    float d3 = dot3(ab, bp), d4 = dot3(ac, bp);
    if (d3 >= 0.0f && d4 <= d3) return len3(p - b);

    float vc = d1 * d4 - d3 * d2;
    if (vc <= 0.0f && d1 >= 0.0f && d3 <= 0.0f) {
        float v = d1 / std::max(d1 - d3, 1e-20f);
        return len3(p - (a + ab * v));
    }

    Vec3 cp = p - c;
    float d5 = dot3(ab, cp), d6 = dot3(ac, cp);
    if (d6 >= 0.0f && d5 <= d6) return len3(p - c);

    float vb = d5 * d2 - d1 * d6;
    if (vb <= 0.0f && d2 >= 0.0f && d6 <= 0.0f) {
        float w = d2 / std::max(d2 - d6, 1e-20f);
        return len3(p - (a + ac * w));
    }

    float va = d3 * d6 - d5 * d4;
    if (va <= 0.0f && (d4 - d3) >= 0.0f && (d5 - d6) >= 0.0f) {
        float w = (d4 - d3) / std::max((d4 - d3) + (d5 - d6), 1e-20f);
        return len3(p - (b + (c - b) * w));
    }

    float denom = 1.0f / std::max(va + vb + vc, 1e-20f);
    float v = vb * denom;
    float w = vc * denom;
    return len3(p - (a + ab * v + ac * w));
}

// Stage 6 (P06-02): Rigorous adaptive branch-and-bound two-sided Hausdorff surface error.
// For any subtriangle T=(p0,p1,p2) with centroid c and circum-centroid radius r = max_i |pi - c|:
//   By triangle inequality, EVERY point x in T satisfies d(x, Target) <= d(c, Target) + r.
//   Meanwhile max(d(p0), d(p1), d(p2), d(c)) is an empirical lower bound.
// Subdividing the highest-upper-bound subtriangle into 4 congruent quarters halves r each step
// until the proven global upper bound is tight; even if max_subdivs caps out, the heap top U
// remains a 100% mathematically conservative upper bound!
struct TriDistResult {
    float lower_bound = 0.0f;
    float upper_bound = 0.0f;
    uint32_t subdivs = 0;
};

TriDistResult compute_one_sided_hausdorff_adaptive(
    const std::vector<std::array<Vec3, 3>>& src_tris,
    const std::vector<std::array<Vec3, 3>>& dst_tris,
    float rel_tol,
    float abs_tol,
    uint32_t max_subdivs,
    float initial_lb = 0.0f)
{
    TriDistResult res{};
    if (src_tris.empty() || dst_tris.empty()) return res;

    // Precompute target triangle AABBs for fast exact pruning
    struct DstTri {
        Vec3 a, b, c;
        Vec3 bmin, bmax;
    };
    std::vector<DstTri> dst;
    dst.reserve(dst_tris.size());
    for (const auto& t : dst_tris) {
        DstTri dt{t[0], t[1], t[2], t[0], t[0]};
        for (int k = 1; k < 3; ++k) {
            dt.bmin.x = std::min(dt.bmin.x, t[k].x); dt.bmin.y = std::min(dt.bmin.y, t[k].y); dt.bmin.z = std::min(dt.bmin.z, t[k].z);
            dt.bmax.x = std::max(dt.bmax.x, t[k].x); dt.bmax.y = std::max(dt.bmax.y, t[k].y); dt.bmax.z = std::max(dt.bmax.z, t[k].z);
        }
        dst.push_back(dt);
    }

    auto point_to_dst = [&](const Vec3& p, size_t* out_idx = nullptr) -> float {
        float best = 1e30f;
        size_t best_i = 0;
        for (size_t i = 0; i < dst.size(); ++i) {
            const auto& dt = dst[i];
            float dx = std::max({dt.bmin.x - p.x, 0.0f, p.x - dt.bmax.x});
            float dy = std::max({dt.bmin.y - p.y, 0.0f, p.y - dt.bmax.y});
            float dz = std::max({dt.bmin.z - p.z, 0.0f, p.z - dt.bmax.z});
            if (dx*dx + dy*dy + dz*dz >= best * best) continue;
            float d = point_to_triangle_dist(p, dt.a, dt.b, dt.c);
            if (d < best) {
                best = d;
                best_i = i;
                if (best <= 1e-7f) {
                    if (out_idx) *out_idx = best_i;
                    return 0.0f;
                }
            }
        }
        if (out_idx) *out_idx = best_i;
        return (best < 1e29f) ? best : 0.0f;
    };

    struct SubTri {
        Vec3 p0, p1, p2;
        float upper;
        bool operator<(const SubTri& o) const { return upper < o.upper; } // max-heap
    };

    std::priority_queue<SubTri> pq;
    float global_lb = initial_lb;

    auto push_sub = [&](const Vec3& p0, const Vec3& p1, const Vec3& p2) {
        Vec3 c = (p0 + p1 + p2) * (1.0f / 3.0f);
        float r = std::max({len3(p0 - c), len3(p1 - c), len3(p2 - c)});
        size_t ic = 0, i0 = 0, i1 = 0, i2 = 0;
        float dc = point_to_dst(c, &ic);
        float d0 = point_to_dst(p0, &i0);
        float d1 = point_to_dst(p1, &i1);
        float d2 = point_to_dst(p2, &i2);
        global_lb = std::max({global_lb, dc, d0, d1, d2});

        // Proven Bound 1 (triangle inequality): d(x, B) <= d(c, B) + r for all x in T.
        float ub = dc + r;

        // Proven Bound 2 (convexity of distance to a single convex triangle D in B):
        //   sup_{x in T} d(x, B) <= sup_{x in T} d(x, D) = max(d(p0, D), d(p1, D), d(p2, D))!
        const size_t cands[4] = {ic, i0, i1, i2};
        for (int ci = 0; ci < 4; ++ci) {
            bool dup = false;
            for (int pj = 0; pj < ci; ++pj) if (cands[pj] == cands[ci]) dup = true;
            if (dup) continue;
            const auto& dt = dst[cands[ci]];
            float u_conv = std::max({
                point_to_triangle_dist(p0, dt.a, dt.b, dt.c),
                point_to_triangle_dist(p1, dt.a, dt.b, dt.c),
                point_to_triangle_dist(p2, dt.a, dt.b, dt.c)
            });
            ub = std::min(ub, u_conv);
        }

        if (ub > global_lb + std::max(global_lb * rel_tol, abs_tol)) {
            pq.push({p0, p1, p2, ub});
        }
    };

    for (const auto& t : src_tris) {
        push_sub(t[0], t[1], t[2]);
    }

    uint32_t used = 0;
    while (!pq.empty() && used < max_subdivs) {
        SubTri top = pq.top();
        float tol = std::max(global_lb * rel_tol, abs_tol);
        if (top.upper <= global_lb + tol) break;
        pq.pop();
        ++used;
        Vec3 m01 = (top.p0 + top.p1) * 0.5f;
        Vec3 m12 = (top.p1 + top.p2) * 0.5f;
        Vec3 m20 = (top.p2 + top.p0) * 0.5f;
        push_sub(top.p0, m01, m20);
        push_sub(m01, top.p1, m12);
        push_sub(m20, m12, top.p2);
        push_sub(m01, m12, m20);
    }

    res.lower_bound = global_lb;
    res.upper_bound = pq.empty() ? (global_lb * (1.0f + rel_tol) + abs_tol) : std::max(global_lb, pq.top().upper);
    res.subdivs = used;
    return res;
}

HausdorffBounds compute_two_sided_hausdorff_bounds(
    const std::vector<WorkTri>& orig_tris,
    const std::vector<WorkTri>& simp_tris,
    const std::vector<VgVertex>& verts)
{
    HausdorffBounds hb{};
    if (orig_tris.empty() || simp_tris.empty()) return hb;
    std::vector<std::array<Vec3, 3>> a, b;
    a.reserve(orig_tris.size());
    b.reserve(simp_tris.size());
    for (const auto& t : orig_tris) a.push_back({Vec3(verts[t.v[0]].pos), Vec3(verts[t.v[1]].pos), Vec3(verts[t.v[2]].pos)});
    for (const auto& t : simp_tris) b.push_back({Vec3(verts[t.v[0]].pos), Vec3(verts[t.v[1]].pos), Vec3(verts[t.v[2]].pos)});
    uint32_t budget_a = std::min<uint32_t>(1536u, std::max<uint32_t>(128u, static_cast<uint32_t>(a.size()) * 4u));
    uint32_t budget_b = std::min<uint32_t>(1536u, std::max<uint32_t>(128u, static_cast<uint32_t>(b.size()) * 4u));
    auto ab = compute_one_sided_hausdorff_adaptive(a, b, 0.08f, 1e-4f, budget_a, 0.0f);
    auto ba = compute_one_sided_hausdorff_adaptive(b, a, 0.08f, 1e-4f, budget_b, ab.lower_bound);
    hb.empirical_lower_bound = std::max(ab.lower_bound, ba.lower_bound);
    hb.conservative_upper_bound = std::max(ab.upper_bound, ba.upper_bound);
    hb.subdivisions_used = ab.subdivs + ba.subdivs;
    return hb;
}

GroupSimplifyOutput simplify_group_boundary_locked(
    const std::vector<WorkTri>& group_tris,
    std::vector<VgVertex>& global_verts,
    const std::unordered_set<PosKey, PosKeyHash>& external_locked_positions,
    const BuilderConfig& cfg,
    bool preserve_orig_vertices)
{
    GroupSimplifyOutput out;
    out.tris = group_tris;
    if (group_tris.size() < 4) return out;

    // Build local vertex table for this group (by global vertex index)
    std::unordered_map<uint32_t, uint32_t> g2l;
    std::vector<uint32_t> l2g;
    std::vector<VgVertex> lverts;
    for (const auto& t : group_tris) {
        for (int k = 0; k < 3; ++k) {
            uint32_t gv = t.v[k];
            if (g2l.find(gv) == g2l.end()) {
                uint32_t lv = static_cast<uint32_t>(l2g.size());
                g2l[gv] = lv;
                l2g.push_back(gv);
                lverts.push_back(global_verts[gv]);
            }
        }
    }

    const uint32_t nv = static_cast<uint32_t>(lverts.size());
    const uint32_t nt = static_cast<uint32_t>(group_tris.size());

    struct LocalTri {
        uint32_t v[3];
        uint32_t material;
        bool     alive = true;
    };
    std::vector<LocalTri> ltris(nt);
    for (uint32_t i = 0; i < nt; ++i) {
        ltris[i] = {{g2l[group_tris[i].v[0]], g2l[group_tris[i].v[1]], g2l[group_tris[i].v[2]]}, group_tris[i].material, true};
    }

    // Identify locked vertices:
    // - any vertex whose position is in external_locked_positions
    // - any vertex on a local open edge (edge count == 1), non-manifold edge (count > 2),
    //   material seam, or duplicated-position attribute seam (UV/normal split)
    std::vector<uint8_t> locked(nv, 0);
    std::unordered_map<PosKey, uint32_t, PosKeyHash> pos_count;
    for (uint32_t v = 0; v < nv; ++v) {
        PosKey pk = pos_key(lverts[v].pos);
        pos_count[pk]++;
        if (external_locked_positions.count(pk)) {
            locked[v] = 1;
        }
    }
    // Lock attribute seam vertices (multiple local verts sharing exact position with different UV/normal)
    for (uint32_t v = 0; v < nv; ++v) {
        if (pos_count[pos_key(lverts[v].pos)] > 1) {
            locked[v] = 1;
        }
    }

    std::unordered_map<EdgeKey, std::vector<uint32_t>, EdgeKeyHash> edge_tris;
    for (uint32_t ti = 0; ti < nt; ++ti) {
        const auto& t = ltris[ti];
        for (int k = 0; k < 3; ++k) {
            uint32_t a = t.v[k], b = t.v[(k + 1) % 3];
            if (a != b) edge_tris[make_edge(a, b)].push_back(ti);
        }
    }
    for (const auto& [e, list] : edge_tris) {
        bool lock_edge = (list.size() != 2);
        if (!lock_edge && ltris[list[0]].material != ltris[list[1]].material) {
            lock_edge = true;
        }
        if (lock_edge) {
            locked[e.a] = 1;
            locked[e.b] = 1;
        }
    }

    // Compute initial vertex quadrics & triangle adjacency
    std::vector<Quadric> quadrics(nv);
    std::vector<std::vector<uint32_t>> v_tris(nv);
    for (uint32_t ti = 0; ti < nt; ++ti) {
        const auto& t = ltris[ti];
        v_tris[t.v[0]].push_back(ti);
        v_tris[t.v[1]].push_back(ti);
        v_tris[t.v[2]].push_back(ti);
        Vec3 p0(lverts[t.v[0]].pos), p1(lverts[t.v[1]].pos), p2(lverts[t.v[2]].pos);
        Vec3 cr = cross3(p1 - p0, p2 - p0);
        double area2 = len3(cr);
        if (area2 <= 1e-12) continue;
        Vec3 n = cr * static_cast<float>(1.0 / area2);
        double d = -dot3(n, p0);
        // Weight by triangle area for scale-consistent QEM
        double w = 0.5 * area2;
        for (int k = 0; k < 3; ++k) {
            quadrics[t.v[k]].add_plane(n.x, n.y, n.z, d, w);
        }
    }

    // Collapse priority queue
    struct CollapseCand {
        double   cost;
        uint32_t u;
        uint32_t v;
        uint32_t ver_u;
        uint32_t ver_v;
        bool operator>(const CollapseCand& o) const { return cost > o.cost; }
    };
    std::priority_queue<CollapseCand, std::vector<CollapseCand>, std::greater<CollapseCand>> pq;
    std::vector<uint32_t> v_ver(nv, 0);
    std::vector<uint8_t>  v_alive(nv, 1);

    // Track per-vertex conservative displacement radius accumulated during collapses
    std::vector<float> v_disp(nv, 0.0f);

    auto eval_collapse = [&](uint32_t u, uint32_t v, VgVertex& merged, double& out_cost, float& out_disp) -> bool {
        if (u == v || !v_alive[u] || !v_alive[v]) return false;
        if (locked[u] && locked[v]) return false;
        // Direction rule: never move a locked vertex!
        if (locked[u]) return false; // caller will test (v, u) if !locked[v]

        Quadric q = quadrics[u] + quadrics[v];
        Vec3 pu(lverts[u].pos), pv(lverts[v].pos);
        Vec3 best_p = pv;

        if (locked[v] || preserve_orig_vertices) {
            // Collapse u directly onto v (preserving v's exact position and attributes!)
            best_p = pv;
            merged = lverts[v];
        } else {
            Vec3 opt_p;
            double c_u = q.eval(pu.x, pu.y, pu.z);
            double c_v = q.eval(pv.x, pv.y, pv.z);
            Vec3 mid = (pu + pv) * 0.5f;
            double c_m = q.eval(mid.x, mid.y, mid.z);
            double best_c = c_v;
            float t_blend = 1.0f;
            if (c_u < best_c) { best_c = c_u; best_p = pu; t_blend = 0.0f; }
            if (c_m < best_c) { best_c = c_m; best_p = mid; t_blend = 0.5f; }
            if (q.solve_optimal(opt_p)) {
                // Clamp optimal point to edge bounding radius to prevent wild extrapolations
                float edge_len = len3(pv - pu);
                if (len3(opt_p - mid) <= edge_len * 1.25f + 1e-5f) {
                    double c_o = q.eval(opt_p.x, opt_p.y, opt_p.z);
                    if (c_o < best_c) {
                        best_p = opt_p;
                        float denom = std::max(dot3(pv - pu, pv - pu), 1e-12f);
                        t_blend = std::clamp(dot3(opt_p - pu, pv - pu) / denom, 0.0f, 1.0f);
                    }
                }
            }
            merged.pos[0] = best_p.x; merged.pos[1] = best_p.y; merged.pos[2] = best_p.z;
            Vec3 n = norm3(Vec3(lverts[u].normal) * (1.0f - t_blend) + Vec3(lverts[v].normal) * t_blend);
            merged.normal[0] = n.x; merged.normal[1] = n.y; merged.normal[2] = n.z;
            merged.uv[0] = lverts[u].uv[0] * (1.0f - t_blend) + lverts[v].uv[0] * t_blend;
            merged.uv[1] = lverts[u].uv[1] * (1.0f - t_blend) + lverts[v].uv[1] * t_blend;
            Vec3 tg = norm3(Vec3(lverts[u].tangent) * (1.0f - t_blend) + Vec3(lverts[v].tangent) * t_blend);
            merged.tangent[0] = tg.x; merged.tangent[1] = tg.y; merged.tangent[2] = tg.z;
            merged.tangent[3] = lverts[v].tangent[3];
        }

        // Compute geometric + attribute cost & verify no triangle flips
        double q_err = q.eval(best_p.x, best_p.y, best_p.z);
        Vec3 nu(lverts[u].normal), nv_n(lverts[v].normal);
        double norm_pen = (1.0 - std::clamp(double(dot3(nu, nv_n)), -1.0, 1.0)) * cfg.max_normal_weight;
        double du = lverts[u].uv[0] - lverts[v].uv[0];
        double dv = lverts[u].uv[1] - lverts[v].uv[1];
        double uv_pen = (du * du + dv * dv) * cfg.max_uv_weight;

        // Flip & fold check on all surviving triangles incident to u or v
        auto check_tris = [&](uint32_t vert_idx) -> bool {
            for (uint32_t ti : v_tris[vert_idx]) {
                const auto& t = ltris[ti];
                if (!t.alive) continue;
                bool has_u = (t.v[0] == u || t.v[1] == u || t.v[2] == u);
                bool has_v = (t.v[0] == v || t.v[1] == v || t.v[2] == v);
                if (has_u && has_v) continue; // this triangle collapses away
                Vec3 op[3] = {Vec3(lverts[t.v[0]].pos), Vec3(lverts[t.v[1]].pos), Vec3(lverts[t.v[2]].pos)};
                Vec3 np[3] = {
                    (t.v[0] == u || t.v[0] == v) ? best_p : op[0],
                    (t.v[1] == u || t.v[1] == v) ? best_p : op[1],
                    (t.v[2] == u || t.v[2] == v) ? best_p : op[2]
                };
                Vec3 old_cr = cross3(op[1] - op[0], op[2] - op[0]);
                Vec3 new_cr = cross3(np[1] - np[0], np[2] - np[0]);
                float old_l = len3(old_cr);
                float new_l = len3(new_cr);
                if (new_l <= 1e-12f) return false;
                if (old_l > 1e-12f) {
                    if (dot3(old_cr, new_cr) < 0.25f * old_l * new_l) return false;
                }
            }
            return true;
        };
        if (!check_tris(u) || !check_tris(v)) return false;

        // Link condition (topological manifold preservation):
        // Common neighbors of u and v must equal exactly the vertices opposite edge (u, v)
        std::unordered_set<uint32_t> nu_set, nv_set, opp_set;
        for (uint32_t ti : v_tris[u]) {
            if (!ltris[ti].alive) continue;
            const auto& t = ltris[ti];
            bool has_v = (t.v[0] == v || t.v[1] == v || t.v[2] == v);
            for (int k = 0; k < 3; ++k) {
                if (t.v[k] != u && t.v[k] != v) {
                    nu_set.insert(t.v[k]);
                    if (has_v) opp_set.insert(t.v[k]);
                }
            }
        }
        for (uint32_t ti : v_tris[v]) {
            if (!ltris[ti].alive) continue;
            const auto& t = ltris[ti];
            for (int k = 0; k < 3; ++k) {
                if (t.v[k] != u && t.v[k] != v) nv_set.insert(t.v[k]);
            }
        }
        uint32_t shared_nb = 0;
        for (uint32_t nb : nu_set) {
            if (nv_set.count(nb)) {
                ++shared_nb;
                if (!opp_set.count(nb)) return false; // non-manifold pinch!
            }
        }
        if (shared_nb != opp_set.size()) return false;

        // Conservative surface displacement upper bound
        float disp_u = len3(best_p - pu) + v_disp[u];
        float disp_v = len3(best_p - pv) + v_disp[v];
        out_disp = std::max(disp_u, disp_v);
        // Combine QEM error + squared edge displacement + normal/UV penalties
        float edge_len = len3(pv - pu);
        out_cost = q_err + double(edge_len * edge_len) * 1e-4 * (1.0 + norm_pen + uv_pen);
        return true;
    };

    auto push_edge = [&](uint32_t a, uint32_t b) {
        VgVertex m{};
        double c = 0.0;
        float d = 0.0f;
        if (eval_collapse(a, b, m, c, d)) {
            pq.push({c, a, b, v_ver[a], v_ver[b]});
        }
        if (eval_collapse(b, a, m, c, d)) {
            pq.push({c, b, a, v_ver[b], v_ver[a]});
        }
    };

    for (const auto& [e, _] : edge_tris) {
        push_edge(e.a, e.b);
    }

    uint32_t alive_tris = nt;
    const uint32_t target_tris = std::max(2u, static_cast<uint32_t>(std::round(nt * cfg.target_reduction)));
    float max_error = 0.0f;

    while (!pq.empty() && alive_tris > target_tris) {
        CollapseCand top = pq.top();
        pq.pop();
        if (!v_alive[top.u] || !v_alive[top.v]) continue;
        if (v_ver[top.u] != top.ver_u || v_ver[top.v] != top.ver_v) continue;

        VgVertex merged{};
        double cur_cost = 0.0;
        float cur_disp = 0.0f;
        if (!eval_collapse(top.u, top.v, merged, cur_cost, cur_disp)) continue;

        // Commit collapse u -> v
        v_alive[top.u] = 0;
        lverts[top.v] = merged;
        quadrics[top.v] = quadrics[top.u] + quadrics[top.v];
        v_disp[top.v] = cur_disp;
        v_ver[top.v]++;

        // Conservative error: max of perpendicular distance estimate and displacement bound
        // Compute max distance of original vertices u,v to surviving triangle planes is bounded by cur_disp
        float qem_dist = static_cast<float>(std::sqrt(std::max(0.0, cur_cost)));
        // Tight yet strictly conservative upper bound: displacement of collapsed vertex bounded by cur_disp
        max_error = std::max(max_error, std::max(cur_disp, qem_dist));

        std::unordered_set<uint32_t> affected_nb;
        for (uint32_t ti : v_tris[top.u]) {
            auto& t = ltris[ti];
            if (!t.alive) continue;
            for (int k = 0; k < 3; ++k) {
                if (t.v[k] == top.u) t.v[k] = top.v;
            }
            if (t.v[0] == t.v[1] || t.v[1] == t.v[2] || t.v[2] == t.v[0]) {
                t.alive = false;
                --alive_tris;
            } else {
                v_tris[top.v].push_back(ti);
                for (int k = 0; k < 3; ++k) {
                    if (t.v[k] != top.v) affected_nb.insert(t.v[k]);
                }
            }
        }
        for (uint32_t ti : v_tris[top.v]) {
            if (!ltris[ti].alive) continue;
            for (int k = 0; k < 3; ++k) {
                if (ltris[ti].v[k] != top.v) affected_nb.insert(ltris[ti].v[k]);
            }
        }

        // Re-enqueue affected edges
        for (uint32_t nb : affected_nb) {
            if (v_alive[nb]) push_edge(top.v, nb);
        }
    }

    if (alive_tris >= nt) {
        return out; // no progress
    }

    // Emit simplified vertices into global_verts (reusing original global indices when unmodified!)
    std::vector<uint32_t> final_global(nv, kInvalidId);
    for (uint32_t lv = 0; lv < nv; ++lv) {
        if (!v_alive[lv]) continue;
        if (locked[lv] || preserve_orig_vertices || v_ver[lv] == 0) {
            final_global[lv] = l2g[lv];
        } else {
            final_global[lv] = static_cast<uint32_t>(global_verts.size());
            global_verts.push_back(lverts[lv]);
        }
    }

    out.tris.clear();
    out.tris.reserve(alive_tris);
    for (const auto& t : ltris) {
        if (!t.alive) continue;
        out.tris.push_back({{final_global[t.v[0]], final_global[t.v[1]], final_global[t.v[2]]}, t.material, kInvalidId});
    }
    // Rigorous adaptive branch-and-bound conservative two-sided Hausdorff upper bound (P06-02)
    auto hb = compute_two_sided_hausdorff_bounds(group_tris, out.tris, global_verts);
    out.conservative_error = std::max(hb.conservative_upper_bound, 1e-5f);
    out.made_progress = true;
    return out;
}

// Partition a level's clusters into compact adjacent groups of ~target_group_size
std::vector<std::vector<uint32_t>> partition_clusters_into_groups(
    const std::vector<uint32_t>& level_clusters,
    const BuiltAsset& asset,
    uint32_t target_group_size)
{
    std::vector<std::vector<uint32_t>> groups;
    if (level_clusters.empty()) return groups;

    // Group strictly within the same material section
    std::map<uint32_t, std::vector<uint32_t>> by_mat;
    for (uint32_t cid : level_clusters) {
        by_mat[asset.clusters[cid].material_section].push_back(cid);
    }

    for (auto& [mat, cids] : by_mat) {
        const uint32_t nc = static_cast<uint32_t>(cids.size());
        if (nc <= target_group_size) {
            groups.push_back(cids);
            continue;
        }

        // Build cluster-to-cluster boundary-edge adjacency graph using exact canonical positions
        std::unordered_map<uint64_t, std::vector<uint32_t>> edge_to_local_clusters;
        auto hash_pos_edge = [](const PosKey& a, const PosKey& b) -> uint64_t {
            PosKey lo = (a < b) ? a : b;
            PosKey hi = (a < b) ? b : a;
            uint32_t arr[6] = {lo.x, lo.y, lo.z, hi.x, hi.y, hi.z};
            return fnv1a64(arr, sizeof(arr));
        };

        for (uint32_t li = 0; li < nc; ++li) {
            const auto& cl = asset.clusters[cids[li]];
            std::unordered_set<uint64_t> seen;
            for (uint32_t t = 0; t < cl.triangle_count; ++t) {
                uint32_t g0 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 0]];
                uint32_t g1 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 1]];
                uint32_t g2 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 2]];
                PosKey p[3] = {
                    pos_key(asset.vertices[g0].pos),
                    pos_key(asset.vertices[g1].pos),
                    pos_key(asset.vertices[g2].pos)
                };
                for (int k = 0; k < 3; ++k) {
                    uint64_t eh = hash_pos_edge(p[k], p[(k + 1) % 3]);
                    if (seen.insert(eh).second) {
                        edge_to_local_clusters[eh].push_back(li);
                    }
                }
            }
        }

        std::vector<std::unordered_map<uint32_t, uint32_t>> adj(nc);
        for (const auto& [eh, list] : edge_to_local_clusters) {
            if (list.size() == 2) {
                adj[list[0]][list[1]]++;
                adj[list[1]][list[0]]++;
            }
        }

        // Greedy balanced grouping maximizing shared boundary edges
        std::vector<uint8_t> assigned(nc, 0);
        uint32_t remaining = nc;
        while (remaining > 0) {
            // Seed with lowest-degree unassigned cluster to avoid orphans
            uint32_t seed = kInvalidId;
            uint32_t best_deg = kInvalidId;
            for (uint32_t i = 0; i < nc; ++i) {
                if (assigned[i]) continue;
                uint32_t deg = 0;
                for (const auto& [nb, w] : adj[i]) if (!assigned[nb]) deg += w;
                if (deg < best_deg) { best_deg = deg; seed = i; }
            }
            std::vector<uint32_t> grp_local;
            grp_local.push_back(seed);
            assigned[seed] = 1;
            --remaining;

            uint32_t want = target_group_size;
            if (remaining <= target_group_size / 2) {
                want = static_cast<uint32_t>(grp_local.size()) + remaining; // absorb tiny tail
            }

            while (grp_local.size() < want && remaining > 0) {
                uint32_t best_nb = kInvalidId;
                int32_t  best_gain = -1;
                for (uint32_t i = 0; i < nc; ++i) {
                    if (assigned[i]) continue;
                    int32_t shared = 0;
                    for (uint32_t m : grp_local) {
                        auto it = adj[i].find(m);
                        if (it != adj[i].end()) shared += static_cast<int32_t>(it->second);
                    }
                    if (shared > best_gain) {
                        best_gain = shared;
                        best_nb = i;
                    }
                }
                if (best_nb == kInvalidId || best_gain == 0) {
                    // Only join spatially adjacent cluster if disconnected; never weld separate parts!
                    break;
                }
                grp_local.push_back(best_nb);
                assigned[best_nb] = 1;
                --remaining;
            }

            std::vector<uint32_t> grp;
            grp.reserve(grp_local.size());
            for (uint32_t li : grp_local) grp.push_back(cids[li]);
            groups.push_back(std::move(grp));
        }
    }

    return groups;
}

// Build top-down spatial BVH over all clusters (Stage 6)
uint32_t build_bvh_recursive(
    std::vector<uint32_t>& order,
    uint32_t begin,
    uint32_t end,
    const std::vector<VgCluster>& clusters,
    std::vector<VgBvhNode>& nodes)
{
    uint32_t node_idx = static_cast<uint32_t>(nodes.size());
    nodes.push_back({});

    Vec3 bmin{1e30f, 1e30f, 1e30f}, bmax{-1e30f, -1e30f, -1e30f};
    float min_err = std::numeric_limits<float>::max();
    float max_perr = 0.0f;
    Sphere sp{{0, 0, 0}, -1.0f};

    for (uint32_t i = begin; i < end; ++i) {
        const auto& cl = clusters[order[i]];
        for (int a = 0; a < 3; ++a) {
            (&bmin.x)[a] = std::min((&bmin.x)[a], cl.aabb_min[a]);
            (&bmax.x)[a] = std::max((&bmax.x)[a], cl.aabb_max[a]);
        }
        min_err = std::min(min_err, cl.lod_error);
        max_perr = std::max(max_perr, cl.parent_lod_error);
        sp = merge_spheres(sp, {Vec3(cl.lod_bounds_center), cl.lod_bounds_radius});
    }

    const uint32_t count = end - begin;
    VgBvhNode nd{};
    nd.aabb_min[0] = bmin.x; nd.aabb_min[1] = bmin.y; nd.aabb_min[2] = bmin.z;
    nd.aabb_max[0] = bmax.x; nd.aabb_max[1] = bmax.y; nd.aabb_max[2] = bmax.z;
    nd.min_lod_error = min_err;
    nd.max_parent_error = max_perr;
    nd.sphere_center[0] = sp.center.x; nd.sphere_center[1] = sp.center.y; nd.sphere_center[2] = sp.center.z;
    nd.sphere_radius = std::max(0.0f, sp.radius);

    if (count <= 8) {
        nd.child_begin = begin;
        nd.right_or_count = count;
        nd.is_leaf = 1;
        nodes[node_idx] = nd;
        return node_idx;
    }

    // Split along longest centroid axis
    Vec3 ext = bmax - bmin;
    int axis = (ext.x >= ext.y && ext.x >= ext.z) ? 0 : ((ext.y >= ext.z) ? 1 : 2);
    uint32_t mid = begin + count / 2;
    std::nth_element(order.begin() + begin, order.begin() + mid, order.begin() + end,
        [&](uint32_t a, uint32_t b) {
            return clusters[a].bounds_center[axis] < clusters[b].bounds_center[axis];
        });

    uint32_t left = build_bvh_recursive(order, begin, mid, clusters, nodes);
    uint32_t right = build_bvh_recursive(order, mid, end, clusters, nodes);
    nd.child_begin = left;
    nd.right_or_count = right;
    nd.is_leaf = 0;
    nodes[node_idx] = nd;
    return node_idx;
}

} // anonymous namespace

BuiltAsset build_virtual_geometry(const RawMeshInput& input, const BuilderConfig& cfg) {
    auto t0 = std::chrono::steady_clock::now();

    BuiltAsset asset;
    asset.vertices = input.vertices;
    asset.orig_vertex_count = static_cast<uint32_t>(input.vertices.size());

    const uint32_t tri_count = static_cast<uint32_t>(input.indices.size() / 3);
    asset.orig_triangle_count = tri_count;

    // Decode signed BaseVertexLocation indices safely and validate ranges
    std::vector<WorkTri> leaf_tris;
    leaf_tris.reserve(tri_count);
    for (uint32_t t = 0; t < tri_count; ++t) {
        WorkTri wt{};
        wt.material = (t < input.tri_materials.size()) ? input.tri_materials[t] : input.key.material_section;
        wt.orig_tri = t;
        bool valid = true;
        for (int k = 0; k < 3; ++k) {
            int64_t idx = static_cast<int64_t>(input.indices[t * 3 + k]) + static_cast<int64_t>(input.base_vertex);
            if (idx < 0 || idx >= static_cast<int64_t>(asset.vertices.size())) {
                valid = false;
                break;
            }
            wt.v[k] = static_cast<uint32_t>(idx);
        }
        if (valid) leaf_tris.push_back(wt);
    }

    // Detect pre-existing open / non-manifold edges in source mesh (so crack auditor doesn't blame simplification!)
    {
        std::unordered_map<uint64_t, uint32_t> edge_counts;
        auto hash_pe = [](const PosKey& a, const PosKey& b) {
            PosKey lo = (a < b) ? a : b;
            PosKey hi = (a < b) ? b : a;
            uint32_t arr[6] = {lo.x, lo.y, lo.z, hi.x, hi.y, hi.z};
            return fnv1a64(arr, sizeof(arr));
        };
        for (const auto& t : leaf_tris) {
            PosKey p[3] = {
                pos_key(asset.vertices[t.v[0]].pos),
                pos_key(asset.vertices[t.v[1]].pos),
                pos_key(asset.vertices[t.v[2]].pos)
            };
            for (int k = 0; k < 3; ++k) {
                if (!(p[k] == p[(k + 1) % 3])) {
                    edge_counts[hash_pe(p[k], p[(k + 1) % 3])]++;
                }
            }
        }
        for (const auto& [_, c] : edge_counts) {
            if (c == 1) asset.detected_source_open_edges++;
            else if (c > 2) asset.detected_source_nonmanifold_edges++;
        }
    }

    // Stage 3: Build leaf clusters (level 0)
    std::vector<uint32_t> current_level = build_clusters_for_triangles(
        leaf_tris, asset.vertices, cfg, /*is_leaf=*/true, input.two_sided, input.alpha_test, input.decode_error_margin, asset);
    asset.leaf_cluster_count = static_cast<uint32_t>(current_level.size());

    // Stage 6: Build Hierarchical Crack-Free DAG bottom-up
    uint32_t dag_level = 0;
    if (cfg.enable_dag_lod && current_level.size() > 1) {
        while (current_level.size() > 1 && dag_level < cfg.max_dag_levels) {
            auto cluster_groups = partition_clusters_into_groups(current_level, asset, std::max(2u, cfg.target_group_size));

            // Map every canonical vertex position to the set of groups that touch it
            std::unordered_map<PosKey, std::vector<uint32_t>, PosKeyHash> pos_to_groups;
            for (uint32_t gi = 0; gi < cluster_groups.size(); ++gi) {
                std::unordered_set<PosKey, PosKeyHash> seen;
                for (uint32_t cid : cluster_groups[gi]) {
                    const auto& cl = asset.clusters[cid];
                    for (uint32_t vi = 0; vi < cl.vertex_count; ++vi) {
                        uint32_t gv = asset.cluster_remap[cl.vertex_offset + vi];
                        PosKey pk = pos_key(asset.vertices[gv].pos);
                        if (seen.insert(pk).second) {
                            pos_to_groups[pk].push_back(gi);
                        }
                    }
                }
            }

            std::vector<uint32_t> next_level;
            bool any_progress = false;

            for (uint32_t gi = 0; gi < cluster_groups.size(); ++gi) {
                const auto& grp_cids = cluster_groups[gi];
                if (grp_cids.size() <= 1 && asset.clusters[grp_cids[0]].triangle_count <= 8) {
                    // Already minimal; keep as root at this level
                    next_level.push_back(grp_cids[0]);
                    continue;
                }

                // Gather group triangles and external locked positions
                std::vector<WorkTri> gtris;
                std::unordered_set<PosKey, PosKeyHash> ext_locked;
                Sphere group_lod_sp{{0, 0, 0}, -1.0f};
                float max_child_error = 0.0f;

                for (uint32_t cid : grp_cids) {
                    const auto& cl = asset.clusters[cid];
                    group_lod_sp = merge_spheres(group_lod_sp, {Vec3(cl.lod_bounds_center), cl.lod_bounds_radius});
                    max_child_error = std::max(max_child_error, cl.lod_error);

                    for (uint32_t vi = 0; vi < cl.vertex_count; ++vi) {
                        uint32_t gv = asset.cluster_remap[cl.vertex_offset + vi];
                        PosKey pk = pos_key(asset.vertices[gv].pos);
                        auto it = pos_to_groups.find(pk);
                        if (it != pos_to_groups.end() && it->second.size() > 1) {
                            ext_locked.insert(pk);
                        }
                    }
                    for (uint32_t t = 0; t < cl.triangle_count; ++t) {
                        WorkTri wt{};
                        wt.v[0] = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 0]];
                        wt.v[1] = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 1]];
                        wt.v[2] = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 2]];
                        wt.material = cl.material_section;
                        wt.orig_tri = kInvalidId;
                        gtris.push_back(wt);
                    }
                }

                auto simp = simplify_group_boundary_locked(gtris, asset.vertices, ext_locked, cfg, input.preserve_orig_vertices);
                // Require genuine reduction (at least 10% fewer triangles or fewer clusters)
                if (!simp.made_progress || simp.tris.size() >= (gtris.size() * 9) / 10) {
                    // Could not simplify this group further; propagate clusters directly
                    for (uint32_t cid : grp_cids) next_level.push_back(cid);
                    continue;
                }

                any_progress = true;
                std::vector<uint32_t> parent_cids = build_clusters_for_triangles(
                    simp.tris, asset.vertices, cfg, /*is_leaf=*/false, input.two_sided, input.alpha_test, input.decode_error_margin, asset);

                // Strictly monotonic conservative error and enclosing LOD sphere (Karis SIGGRAPH 2021 p. 66)
                const float group_error = max_child_error + simp.conservative_error + input.decode_error_margin + 1e-5f;
                for (uint32_t pcid : parent_cids) {
                    const auto& pcl = asset.clusters[pcid];
                    group_lod_sp = merge_spheres(group_lod_sp, {Vec3(pcl.bounds_center), pcl.bounds_radius});
                }
                group_lod_sp.radius += group_error; // expand LOD sphere by max surface displacement

                const uint32_t group_id = static_cast<uint32_t>(asset.groups.size());
                VgGroup grp{};
                grp.lod_bounds_center[0] = group_lod_sp.center.x;
                grp.lod_bounds_center[1] = group_lod_sp.center.y;
                grp.lod_bounds_center[2] = group_lod_sp.center.z;
                grp.lod_bounds_radius = group_lod_sp.radius;
                grp.lod_error = group_error;
                grp.dag_level = dag_level;
                grp.child_cluster_begin = grp_cids.front();
                grp.child_cluster_count = static_cast<uint32_t>(grp_cids.size());
                grp.parent_cluster_begin = parent_cids.front();
                grp.parent_cluster_count = static_cast<uint32_t>(parent_cids.size());
                grp.child_page_id = kInvalidId;
                grp.parent_page_id = kInvalidId;
                asset.groups.push_back(grp);

                // Link children -> parent_group, and parents -> creator_group
                for (uint32_t cid : grp_cids) {
                    auto& cl = asset.clusters[cid];
                    cl.parent_group_id = group_id;
                    cl.parent_lod_error = group_error;
                }
                for (uint32_t pcid : parent_cids) {
                    auto& pcl = asset.clusters[pcid];
                    pcl.creator_group_id = group_id;
                    pcl.lod_error = group_error;
                    pcl.lod_bounds_center[0] = group_lod_sp.center.x;
                    pcl.lod_bounds_center[1] = group_lod_sp.center.y;
                    pcl.lod_bounds_center[2] = group_lod_sp.center.z;
                    pcl.lod_bounds_radius = group_lod_sp.radius;
                    next_level.push_back(pcid);
                }
            }

            if (!any_progress) break;
            current_level = std::move(next_level);
            ++dag_level;
        }
    }

    // Mark root clusters (any cluster with no parent_group_id)
    asset.root_cluster_count = 0;
    for (auto& cl : asset.clusters) {
        if (cl.parent_group_id == kInvalidId) {
            cl.flags |= kClusterFlagIsRoot;
            cl.parent_lod_error = std::numeric_limits<float>::max();
            asset.root_cluster_count++;
        }
    }

    // Build flattened parent-group dependency list for every group (so GPU/CPU top-down closure is O(1))
    // For each group G, its parent clusters P = {c | c.creator_group_id == G} each belong to some
    // coarser group H = c.parent_group_id (if != kInvalidId). G may refine ONLY if all such H are refined!
    std::vector<std::vector<uint32_t>> group_created_clusters(asset.groups.size());
    std::vector<std::vector<uint32_t>> group_child_clusters(asset.groups.size());
    for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
        const auto& cl = asset.clusters[cid];
        if (cl.creator_group_id != kInvalidId) group_created_clusters[cl.creator_group_id].push_back(cid);
        if (cl.parent_group_id != kInvalidId) group_child_clusters[cl.parent_group_id].push_back(cid);
    }
    for (uint32_t gid = 0; gid < asset.groups.size(); ++gid) {
        std::set<uint32_t> parent_deps;
        for (uint32_t pcid : group_created_clusters[gid]) {
            uint32_t pg = asset.clusters[pcid].parent_group_id;
            if (pg != kInvalidId) parent_deps.insert(pg);
        }
        asset.groups[gid].parent_group_begin = static_cast<uint32_t>(asset.group_parent_deps.size());
        asset.groups[gid].parent_group_count = static_cast<uint32_t>(parent_deps.size());
        for (uint32_t pg : parent_deps) asset.group_parent_deps.push_back(pg);
    }

    // Stage 7: Pack clusters into logical pages (root page(s) guaranteed resident + streamable refinement pages)
    const uint32_t page_budget = std::clamp(cfg.page_size_bytes, 4096u, kMaxPageBytes);
    auto cluster_payload_bytes = [](const VgCluster& cl) -> uint32_t {
        return sizeof(VgCluster) + cl.vertex_count * sizeof(uint32_t) + cl.triangle_count * 3u;
    };

    // Page 0..R-1: Root clusters (always pinned resident)
    {
        CvgPageDesc cur{};
        cur.page_id = 0;
        cur.is_root = 1;
        cur.parent_page_id = kInvalidId;
        cur.cluster_begin = 0;
        uint32_t used_bytes = 0;
        for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
            if ((asset.clusters[cid].flags & kClusterFlagIsRoot) == 0) continue;
            uint32_t cb = cluster_payload_bytes(asset.clusters[cid]);
            if (cur.cluster_count > 0 && used_bytes + cb > page_budget) {
                cur.byte_size = used_bytes;
                asset.pages.push_back(cur);
                cur = {};
                cur.page_id = static_cast<uint32_t>(asset.pages.size());
                cur.is_root = 1;
                cur.parent_page_id = kInvalidId;
                cur.cluster_begin = cid;
                used_bytes = 0;
            }
            if (cur.cluster_count == 0) cur.cluster_begin = cid;
            asset.clusters[cid].page_id = cur.page_id;
            cur.cluster_count++;
            cur.vertex_count += asset.clusters[cid].vertex_count;
            cur.index_count += asset.clusters[cid].triangle_count * 3;
            used_bytes += cb;
        }
        if (cur.cluster_count > 0) {
            cur.byte_size = used_bytes;
            asset.pages.push_back(cur);
        }
    }
    const uint32_t root_pages = static_cast<uint32_t>(asset.pages.size());

    // Streamable refinement pages: pack groups from coarsest DAG level down to level 0
    // so every child page has a strictly smaller parent_page_id!
    if (!asset.groups.empty()) {
        std::vector<uint32_t> group_order(asset.groups.size());
        std::iota(group_order.begin(), group_order.end(), 0u);
        std::sort(group_order.begin(), group_order.end(), [&](uint32_t a, uint32_t b) {
            if (asset.groups[a].dag_level != asset.groups[b].dag_level)
                return asset.groups[a].dag_level > asset.groups[b].dag_level;
            return a < b;
        });

        CvgPageDesc cur{};
        cur.page_id = static_cast<uint32_t>(asset.pages.size());
        cur.is_root = 0;
        cur.parent_page_id = 0;
        uint32_t used_bytes = 0;

        for (uint32_t gid : group_order) {
            uint32_t grp_bytes = 0;
            for (uint32_t cid : group_child_clusters[gid]) {
                grp_bytes += cluster_payload_bytes(asset.clusters[cid]);
            }
            if (cur.cluster_count > 0 && used_bytes + grp_bytes > page_budget) {
                cur.byte_size = used_bytes;
                asset.pages.push_back(cur);
                cur = {};
                cur.page_id = static_cast<uint32_t>(asset.pages.size());
                cur.is_root = 0;
                cur.parent_page_id = 0;
                used_bytes = 0;
            }
            // Parent page of this group is the page of its created parent cluster(s)
            uint32_t parent_page = 0;
            if (!group_created_clusters[gid].empty()) {
                parent_page = asset.clusters[group_created_clusters[gid][0]].page_id;
            }
            asset.groups[gid].parent_page_id = parent_page;
            asset.groups[gid].child_page_id = cur.page_id;
            if (cur.cluster_count == 0) {
                cur.cluster_begin = group_child_clusters[gid].empty() ? 0u : group_child_clusters[gid][0];
                cur.parent_page_id = parent_page;
            }
            for (uint32_t cid : group_child_clusters[gid]) {
                asset.clusters[cid].page_id = cur.page_id;
                cur.cluster_count++;
                cur.vertex_count += asset.clusters[cid].vertex_count;
                cur.index_count += asset.clusters[cid].triangle_count * 3;
            }
            used_bytes += grp_bytes;
        }
        if (cur.cluster_count > 0) {
            cur.byte_size = used_bytes;
            asset.pages.push_back(cur);
        }
    }

    // Build physical per-page streaming payload blobs (each page self-contained for direct offset disk I/O + CRC32!)
    // Binary format per page blob:
    //   uint32_t cluster_count
    //   for each cluster in page:
    //     uint32_t cluster_id, uint32_t vertex_offset, uint32_t vertex_count, uint32_t index_offset, uint32_t index_count
    //     uint32_t remap[vertex_count]
    //     uint8_t  local_indices[index_count]
    asset.page_blobs.clear();
    for (auto& pg : asset.pages) {
        std::vector<uint32_t> pg_cids;
        for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
            if (asset.clusters[cid].page_id == pg.page_id) pg_cids.push_back(cid);
        }
        size_t blob_start = asset.page_blobs.size();
        auto emit_raw = [&](const void* src, size_t n) {
            if (n == 0) return;
            size_t o = asset.page_blobs.size();
            asset.page_blobs.resize(o + n);
            std::memcpy(asset.page_blobs.data() + o, src, n);
        };
        uint32_t cnt = static_cast<uint32_t>(pg_cids.size());
        emit_raw(&cnt, sizeof(cnt));
        for (uint32_t cid : pg_cids) {
            const auto& cl = asset.clusters[cid];
            uint32_t meta[5] = { cid, cl.vertex_offset, cl.vertex_count, cl.index_offset, cl.triangle_count * 3u };
            emit_raw(meta, sizeof(meta));
            if (cl.vertex_count > 0) {
                emit_raw(&asset.cluster_remap[cl.vertex_offset], cl.vertex_count * sizeof(uint32_t));
            }
            if (cl.triangle_count > 0) {
                emit_raw(&asset.cluster_indices[cl.index_offset], cl.triangle_count * 3u);
            }
        }
        // Pad blob to 4-byte boundary for clean DMA / copy alignment
        while ((asset.page_blobs.size() & 3u) != 0u) asset.page_blobs.push_back(0u);
        size_t blob_size = asset.page_blobs.size() - blob_start;
        pg.file_offset = static_cast<uint32_t>(blob_start); // relative offset inside page_blobs; save_cvg_atomic adds absolute file base!
        pg.byte_size = static_cast<uint32_t>(blob_size);
        pg.crc32 = crc32_compute(asset.page_blobs.data() + blob_start, blob_size);
    }

    // Build spatial BVH over all clusters (retaining exact cluster order for GPU BVH traversal!)
    if (!asset.clusters.empty()) {
        std::vector<uint32_t> order(asset.clusters.size());
        std::iota(order.begin(), order.end(), 0u);
        build_bvh_recursive(order, 0, static_cast<uint32_t>(order.size()), asset.clusters, asset.bvh_nodes);
        asset.bvh_cluster_order = std::move(order);
    }

    // Fill header & diagnostics
    asset.header.magic = kCvgMagic;
    asset.header.version = kCvgVersion;
    asset.header.vertex_count = static_cast<uint32_t>(asset.vertices.size());
    asset.header.orig_index_count = static_cast<uint32_t>(input.indices.size());
    asset.header.cluster_count = static_cast<uint32_t>(asset.clusters.size());
    asset.header.group_count = static_cast<uint32_t>(asset.groups.size());
    asset.header.bvh_node_count = static_cast<uint32_t>(asset.bvh_nodes.size());
    asset.header.page_count = static_cast<uint32_t>(asset.pages.size());
    asset.header.root_page_count = root_pages;
    asset.header.max_dag_level = dag_level;
    asset.header.page_size_bytes = page_budget;
    asset.header.max_cluster_verts = cfg.max_cluster_verts;
    asset.header.max_cluster_tris = cfg.max_cluster_tris;
    asset.header.key = input.key;
    asset.header.key.format_version = kCvgVersion;
    asset.header.key.content_hash = fnv1a64(input.vertices.data(), input.vertices.size() * sizeof(VgVertex));
    asset.header.key.content_hash = fnv1a64(input.indices.data(), input.indices.size() * sizeof(uint32_t), asset.header.key.content_hash);

    double sum_fill = 0.0, sum_cone = 0.0;
    uint32_t leaf_remap_verts = 0, cone_valid_cnt = 0;
    for (uint32_t i = 0; i < asset.leaf_cluster_count; ++i) {
        const auto& cl = asset.clusters[i];
        sum_fill += double(cl.triangle_count) / double(cfg.max_cluster_tris);
        leaf_remap_verts += cl.vertex_count;
        if (cl.flags & kClusterFlagConeValid) {
            sum_cone += cl.cone_cutoff;
            cone_valid_cnt++;
        }
    }
    asset.avg_cluster_fill_ratio = asset.leaf_cluster_count ? (sum_fill / asset.leaf_cluster_count) : 0.0;
    asset.vertex_duplication_ratio = asset.orig_vertex_count ? (double(leaf_remap_verts) / double(asset.orig_vertex_count)) : 0.0;
    asset.avg_cone_cutoff = cone_valid_cnt ? (sum_cone / cone_valid_cnt) : 1.0;

    auto t1 = std::chrono::steady_clock::now();
    asset.build_ms = std::chrono::duration<double, std::milli>(t1 - t0).count();
    return asset;
}

EquivalenceReport verify_leaf_equivalence(const RawMeshInput& input, const BuiltAsset& asset) {
    EquivalenceReport rep{};
    const uint32_t tri_count = static_cast<uint32_t>(input.indices.size() / 3);

    struct TriKey {
        uint32_t v0, v1, v2, mat;
        bool operator<(const TriKey& o) const {
            if (v0 != o.v0) return v0 < o.v0;
            if (v1 != o.v1) return v1 < o.v1;
            if (v2 != o.v2) return v2 < o.v2;
            return mat < o.mat;
        }
    };

    std::map<TriKey, int64_t> expected;
    for (uint32_t t = 0; t < tri_count; ++t) {
        int64_t a = int64_t(input.indices[t * 3 + 0]) + int64_t(input.base_vertex);
        int64_t b = int64_t(input.indices[t * 3 + 1]) + int64_t(input.base_vertex);
        int64_t c = int64_t(input.indices[t * 3 + 2]) + int64_t(input.base_vertex);
        if (a < 0 || b < 0 || c < 0 ||
            a >= int64_t(input.vertices.size()) || b >= int64_t(input.vertices.size()) || c >= int64_t(input.vertices.size())) {
            continue;
        }
        uint32_t mat = (t < input.tri_materials.size()) ? input.tri_materials[t] : input.key.material_section;
        expected[{uint32_t(a), uint32_t(b), uint32_t(c), mat}]++;
        rep.expected_tris++;
    }

    for (const auto& cl : asset.clusters) {
        if ((cl.flags & kClusterFlagIsLeaf) == 0) continue;
        for (uint32_t t = 0; t < cl.triangle_count; ++t) {
            uint32_t g0 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 0]];
            uint32_t g1 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 1]];
            uint32_t g2 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 2]];
            // Verify vertex attributes bit-identical to original
            auto check_attr = [&](uint32_t gv) {
                if (gv >= input.vertices.size() ||
                    std::memcmp(&asset.vertices[gv], &input.vertices[gv], sizeof(VgVertex)) != 0) {
                    rep.attribute_mismatches++;
                }
            };
            check_attr(g0); check_attr(g1); check_attr(g2);
            expected[{g0, g1, g2, cl.material_section}]--;
            rep.reconstructed_tris++;
        }
    }

    for (const auto& [k, count] : expected) {
        if (count > 0) rep.missing_tris += static_cast<uint32_t>(count);
        else if (count < 0) rep.extra_tris += static_cast<uint32_t>(-count);
    }

    rep.exact_match = (rep.expected_tris == rep.reconstructed_tris)
                   && (rep.missing_tris == 0)
                   && (rep.extra_tris == 0)
                   && (rep.winding_mismatches == 0)
                   && (rep.attribute_mismatches == 0);
    return rep;
}

float compute_matrix_stretch_bound(const float m[16]) {
    // Upper bound on spectral norm of linear 3x3 part (handles arbitrary non-uniform scale & shear!)
    // Exact upper bound: min(Frobenius norm, sqrt(norm1 * normInf)) -- strictly >= spectral norm sigma_max!
    double frob2 = 0.0;
    double row_sums[3] = {0, 0, 0};
    double col_sums[3] = {0, 0, 0};
    for (int r = 0; r < 3; ++r) {
        for (int c = 0; c < 3; ++c) {
            double v = m[r * 4 + c];
            frob2 += v * v;
            row_sums[r] += std::abs(v);
            col_sums[c] += std::abs(v);
        }
    }
    double norm_frob = std::sqrt(frob2);
    double norm_1 = std::max({col_sums[0], col_sums[1], col_sums[2]});
    double norm_inf = std::max({row_sums[0], row_sums[1], row_sums[2]});
    double bound = std::min(norm_frob, std::sqrt(norm_1 * norm_inf));
    // For rigid / orthogonal transforms (rows orthonormal), bound == 1.0 when checked
    double r0 = m[0]*m[0] + m[1]*m[1] + m[2]*m[2];
    double r1 = m[4]*m[4] + m[5]*m[5] + m[6]*m[6];
    double r2 = m[8]*m[8] + m[9]*m[9] + m[10]*m[10];
    double d01 = std::abs(m[0]*m[4] + m[1]*m[5] + m[2]*m[6]);
    double d02 = std::abs(m[0]*m[8] + m[1]*m[9] + m[2]*m[10]);
    double d12 = std::abs(m[4]*m[8] + m[5]*m[9] + m[6]*m[10]);
    double max_r = std::max({r0, r1, r2});
    if (d01 + d02 + d12 <= 1e-4 * std::max(1.0, max_r)) {
        // Orthogonal rows (pure rotation + scale + optional reflection): spectral norm is exact max row length!
        return static_cast<float>(std::sqrt(max_r));
    }
    return static_cast<float>(bound);
}

float compute_matrix_det3x3(const float m[16]) {
    return m[0] * (m[5] * m[10] - m[6] * m[9])
         - m[1] * (m[4] * m[10] - m[6] * m[8])
         + m[2] * (m[4] * m[9]  - m[5] * m[8]);
}

float compute_projection_jacobian_bound(const VgEyeCamera& eye, const float center_world[3], float radius_world) {
    // Row-vector convention: clip = mul(float4(p, 1), eye.view_proj)
    const float* m = eye.view_proj;
    Vec3 vx{m[0], m[4], m[8]};
    Vec3 vy{m[1], m[5], m[9]};
    Vec3 vw{m[3], m[7], m[11]};
    Vec3 c(center_world);

    float xc = dot3(c, vx) + m[12];
    float yc = dot3(c, vy) + m[13];
    float wc = dot3(c, vw) + m[15];

    float len_vw = len3(vw);
    float w_min = wc - radius_world * len_vw;
    float near_guard = std::max(eye.eye_pos[3] * 0.5f, 1e-4f);
    if (w_min <= near_guard) {
        return 1e30f; // intersects near plane or w=0 -> conservatively force max detail
    }

    // Exact interval gradient bound using Lagrange identity:
    // |(p-c).vw * vx - (p-c).vx * vw| <= r * |vx x vw|
    float gx_num = len3(vx * wc - vw * xc) + radius_world * len3(cross3(vx, vw));
    float gy_num = len3(vy * wc - vw * yc) + radius_world * len3(cross3(vy, vw));
    float inv_w2 = 1.0f / (w_min * w_min);

    float jx = 0.5f * eye.viewport[2] * gx_num * inv_w2;
    float jy = 0.5f * eye.viewport[3] * gy_num * inv_w2;
    return std::sqrt(jx * jx + jy * jy);
}

float compute_min_gaze_angle_rad(const VgEyeCamera& eye, const float center_world[3], float radius_world) {
    if (eye.gaze_dir[3] < 0.5f) return 0.0f; // gaze invalid -> conservative uniform full detail
    Vec3 to_c = Vec3(center_world) - Vec3(eye.eye_pos);
    float dist = len3(to_c);
    if (dist <= radius_world + 1e-4f) return 0.0f; // eye inside sphere -> angle 0
    Vec3 dir = to_c * (1.0f / dist);
    Vec3 gaze = norm3(Vec3(eye.gaze_dir));
    float center_angle = std::acos(std::clamp(dot3(dir, gaze), -1.0f, 1.0f));
    float angular_radius = std::asin(std::clamp(radius_world / dist, 0.0f, 1.0f));
    return std::max(0.0f, center_angle - angular_radius);
}

float compute_stereo_lod_score(
    const VgFrameConstants& frame,
    const VgInstance& inst,
    const float lod_center_local[3],
    float lod_radius_local,
    float lod_error_local)
{
    if (lod_error_local <= 0.0f) return 0.0f;
    if (lod_error_local >= 1e29f) return 1e30f;

    // Transform local LOD sphere center to world space (row-vector mul)
    const float* w = inst.world;
    float cx = lod_center_local[0] * w[0] + lod_center_local[1] * w[4] + lod_center_local[2] * w[8]  + w[12];
    float cy = lod_center_local[0] * w[1] + lod_center_local[1] * w[5] + lod_center_local[2] * w[9]  + w[13];
    float cz = lod_center_local[0] * w[2] + lod_center_local[1] * w[6] + lod_center_local[2] * w[10] + w[14];
    float cw[3] = {cx, cy, cz};

    float scale = std::max(inst.stretch_upper_bound, 1e-6f);
    float error_world = lod_error_local * scale;
    float radius_world = lod_radius_local * scale + error_world;

    float base_tol = std::max(frame.error_threshold_px, 1e-4f);
    const bool use_foveation = (frame.flags & (1u << 5)) != 0;

    float worst_score = 0.0f;
    for (int e = 0; e < 2; ++e) {
        float jac = compute_projection_jacobian_bound(frame.eyes[e], cw, radius_world);
        float px_err = error_world * jac;
        float tol = base_tol;
        if (use_foveation && frame.eyes[e].gaze_dir[3] >= 0.5f) {
            float angle = compute_min_gaze_angle_rad(frame.eyes[e], cw, radius_world);
            float t = std::clamp((angle - frame.fovea_inner_rad) / std::max(frame.fovea_outer_rad - frame.fovea_inner_rad, 1e-4f), 0.0f, 1.0f);
            float scale_mult = 1.0f + t * (std::max(1.0f, frame.fovea_max_scale) - 1.0f);
            tol = base_tol * scale_mult;
        }
        worst_score = std::max(worst_score, px_err / tol);
    }
    return worst_score;
}

CutResult solve_dag_cut_cpu(
    const BuiltAsset& asset,
    const VgFrameConstants& frame,
    const VgInstance& inst,
    const std::vector<uint8_t>& page_resident)
{
    CutResult res;
    const uint32_t ng = static_cast<uint32_t>(asset.groups.size());
    res.group_refined.assign(ng, 0);

    auto is_page_ok = [&](uint32_t pid) -> bool {
        if (page_resident.empty()) return true;
        return pid < page_resident.size() && page_resident[pid] != 0;
    };

    const bool force_leaf = (inst.flags & kInstanceFlagForceLeaf) != 0 || ((frame.flags & (1u << 4)) == 0);

    // Evaluate groups top-down (highest dag_level down to 0) so parent dependencies are finalized first!
    std::vector<uint32_t> order(ng);
    std::iota(order.begin(), order.end(), 0u);
    std::sort(order.begin(), order.end(), [&](uint32_t a, uint32_t b) {
        return asset.groups[a].dag_level > asset.groups[b].dag_level;
    });

    std::unordered_set<uint32_t> requested_pages;
    for (uint32_t gid : order) {
        const auto& g = asset.groups[gid];
        // Parent closure: ALL parent groups of this group's parent clusters must already be refined!
        bool parents_refined = true;
        for (uint32_t k = 0; k < g.parent_group_count; ++k) {
            uint32_t pg = asset.group_parent_deps[g.parent_group_begin + k];
            if (!res.group_refined[pg]) {
                parents_refined = false;
                break;
            }
        }
        if (!parents_refined) {
            res.group_refined[gid] = 0;
            continue;
        }

        float score = force_leaf ? 2.0f : compute_stereo_lod_score(frame, inst, g.lod_bounds_center, g.lod_bounds_radius, g.lod_error);
        if (score > 1.0f) {
            if (is_page_ok(g.child_page_id)) {
                res.group_refined[gid] = 1;
            } else {
                res.group_refined[gid] = 0;
                if (g.child_page_id != kInvalidId && requested_pages.insert(g.child_page_id).second) {
                    res.missing_pages.push_back(g.child_page_id);
                }
            }
        } else {
            res.group_refined[gid] = 0;
        }
    }

    // Select active clusters:
    // A cluster C is active iff:
    //   (C.parent_group_id == kInvalidId || group_refined[C.parent_group_id])
    //   && (C.creator_group_id == kInvalidId || !group_refined[C.creator_group_id])
    for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
        const auto& cl = asset.clusters[cid];
        bool parent_open = (cl.parent_group_id == kInvalidId) || (res.group_refined[cl.parent_group_id] != 0);
        bool self_closed = (cl.creator_group_id == kInvalidId) || (res.group_refined[cl.creator_group_id] == 0);
        if (parent_open && self_closed) {
            res.selected_clusters.push_back(cid);
            res.selected_triangles += cl.triangle_count;
            if (cl.lod_error > 0.0f) {
                float sc = compute_stereo_lod_score(frame, inst, cl.lod_bounds_center, cl.lod_bounds_radius, cl.lod_error);
                res.max_active_error_px = std::max(res.max_active_error_px, sc * frame.error_threshold_px);
            }
        }
    }
    return res;
}

CutAudit audit_dag_cut(const BuiltAsset& asset, const CutResult& cut, const std::vector<uint8_t>& page_resident) {
    CutAudit audit{};

    std::unordered_set<uint32_t> selected(cut.selected_clusters.begin(), cut.selected_clusters.end());

    // 1. Check residency
    if (!page_resident.empty()) {
        for (uint32_t cid : cut.selected_clusters) {
            uint32_t pid = asset.clusters[cid].page_id;
            if (pid >= page_resident.size() || page_resident[pid] == 0) {
                audit.non_resident_selected++;
            }
        }
    }

    // 2. Check DAG partition invariant:
    // Every cluster has a unique root-to-leaf ownership chain via groups.
    // Verify that for every group G:
    // - If group_refined[G] == 1: NONE of G's created parent clusters are selected, and all parent deps are refined.
    // - If group_refined[G] == 0: NONE of G's child clusters are selected.
    for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
        const auto& cl = asset.clusters[cid];
        bool is_sel = selected.count(cid) > 0;
        bool parent_open = (cl.parent_group_id == kInvalidId) || (cut.group_refined[cl.parent_group_id] != 0);
        bool self_closed = (cl.creator_group_id == kInvalidId) || (cut.group_refined[cl.creator_group_id] == 0);
        bool should_sel = parent_open && self_closed;
        if (is_sel && !should_sel) audit.double_owners++;
        if (!is_sel && should_sel) audit.missing_coverage++;
    }
    for (uint32_t gid = 0; gid < asset.groups.size(); ++gid) {
        if (!cut.group_refined[gid]) continue;
        const auto& g = asset.groups[gid];
        for (uint32_t k = 0; k < g.parent_group_count; ++k) {
            uint32_t pg = asset.group_parent_deps[g.parent_group_begin + k];
            if (!cut.group_refined[pg]) {
                audit.double_owners++; // illegal cut: child group refined without parent group!
            }
        }
    }

    // 3. Topological crack check: count canonical open edges in the selected cut
    // and verify no NEW open edges exist compared to the original leaf set!
    auto hash_pe = [](const PosKey& a, const PosKey& b) {
        PosKey lo = (a < b) ? a : b;
        PosKey hi = (a < b) ? b : a;
        uint32_t arr[6] = {lo.x, lo.y, lo.z, hi.x, hi.y, hi.z};
        return fnv1a64(arr, sizeof(arr));
    };

    std::unordered_set<uint64_t> source_open;
    {
        std::unordered_map<uint64_t, uint32_t> leaf_edges;
        for (uint32_t cid = 0; cid < asset.clusters.size(); ++cid) {
            const auto& cl = asset.clusters[cid];
            if ((cl.flags & kClusterFlagIsLeaf) == 0) continue;
            for (uint32_t t = 0; t < cl.triangle_count; ++t) {
                uint32_t g0 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 0]];
                uint32_t g1 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 1]];
                uint32_t g2 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 2]];
                PosKey p[3] = {pos_key(asset.vertices[g0].pos), pos_key(asset.vertices[g1].pos), pos_key(asset.vertices[g2].pos)};
                for (int k = 0; k < 3; ++k) {
                    if (!(p[k] == p[(k + 1) % 3])) leaf_edges[hash_pe(p[k], p[(k + 1) % 3])]++;
                }
            }
        }
        for (const auto& [eh, cnt] : leaf_edges) {
            if (cnt == 1) source_open.insert(eh);
        }
    }

    std::unordered_map<uint64_t, uint32_t> cut_edges;
    for (uint32_t cid : cut.selected_clusters) {
        const auto& cl = asset.clusters[cid];
        for (uint32_t t = 0; t < cl.triangle_count; ++t) {
            uint32_t g0 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 0]];
            uint32_t g1 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 1]];
            uint32_t g2 = asset.cluster_remap[cl.vertex_offset + asset.cluster_indices[cl.index_offset + t * 3 + 2]];
            PosKey p[3] = {pos_key(asset.vertices[g0].pos), pos_key(asset.vertices[g1].pos), pos_key(asset.vertices[g2].pos)};
            for (int k = 0; k < 3; ++k) {
                if (!(p[k] == p[(k + 1) % 3])) cut_edges[hash_pe(p[k], p[(k + 1) % 3])]++;
            }
        }
    }
    for (const auto& [eh, cnt] : cut_edges) {
        if (cnt == 1 && source_open.find(eh) == source_open.end()) {
            audit.boundary_cracks++;
        }
    }

    audit.valid = (audit.double_owners == 0)
               && (audit.missing_coverage == 0)
               && (audit.boundary_cracks == 0)
               && (audit.non_resident_selected == 0);
    return audit;
}

HausdorffBounds compute_triangle_mesh_hausdorff_bounds(
    const std::vector<VgVertex>& verts_a, const std::vector<uint32_t>& idx_a,
    const std::vector<VgVertex>& verts_b, const std::vector<uint32_t>& idx_b,
    float rel_tol, float abs_tol, uint32_t max_subdivs)
{
    HausdorffBounds hb{};
    std::vector<std::array<Vec3, 3>> a, b;
    for (size_t i = 0; i + 2 < idx_a.size(); i += 3) {
        a.push_back({Vec3(verts_a[idx_a[i]].pos), Vec3(verts_a[idx_a[i + 1]].pos), Vec3(verts_a[idx_a[i + 2]].pos)});
    }
    for (size_t i = 0; i + 2 < idx_b.size(); i += 3) {
        b.push_back({Vec3(verts_b[idx_b[i]].pos), Vec3(verts_b[idx_b[i + 1]].pos), Vec3(verts_b[idx_b[i + 2]].pos)});
    }
    if (a.empty() || b.empty()) return hb;
    auto ab = compute_one_sided_hausdorff_adaptive(a, b, rel_tol, abs_tol, max_subdivs);
    auto ba = compute_one_sided_hausdorff_adaptive(b, a, rel_tol, abs_tol, max_subdivs);
    hb.empirical_lower_bound = std::max(ab.lower_bound, ba.lower_bound);
    hb.conservative_upper_bound = std::max(ab.upper_bound, ba.upper_bound);
    hb.subdivisions_used = ab.subdivs + ba.subdivs;
    return hb;
}

// ---- Stage 3 & Stage 7 atomic validated .cvg binary serialization ----

struct CvgSectionTable {
    uint32_t remap_count;
    uint32_t local_index_count;
    uint32_t orig_tri_count;
    uint32_t group_dep_count;
    uint32_t bvh_order_count;
    uint32_t page_blobs_bytes;
    uint32_t page_blobs_file_offset;
    uint32_t _pad0;
};

bool save_cvg_atomic(const BuiltAsset& asset, const std::string& path, std::string* err) {
    namespace fs = std::filesystem;
    std::error_code ec;
    fs::path dst(path);
    if (dst.has_parent_path()) fs::create_directories(dst.parent_path(), ec);
    fs::path tmp = dst;
    tmp += ".tmp";

    // Compute exact absolute file offset where page_blobs starts so CvgPageDesc::file_offset is directly seekable!
    const size_t pre_blob_payload_bytes =
        sizeof(CvgSectionTable) +
        asset.vertices.size() * sizeof(VgVertex) +
        asset.cluster_remap.size() * sizeof(uint32_t) +
        asset.cluster_indices.size() * sizeof(uint8_t) +
        asset.cluster_orig_tri.size() * sizeof(uint32_t) +
        asset.clusters.size() * sizeof(VgCluster) +
        asset.groups.size() * sizeof(VgGroup) +
        asset.group_parent_deps.size() * sizeof(uint32_t) +
        asset.bvh_nodes.size() * sizeof(VgBvhNode) +
        asset.bvh_cluster_order.size() * sizeof(uint32_t) +
        asset.pages.size() * sizeof(CvgPageDesc);
    const uint32_t blobs_abs_offset = static_cast<uint32_t>(sizeof(CvgFileHeader) + pre_blob_payload_bytes);

    std::vector<CvgPageDesc> disk_pages = asset.pages;
    // Normalize relative offsets (in case asset was loaded from disk and re-saved)
    uint32_t min_off = disk_pages.empty() ? 0u : disk_pages[0].file_offset;
    for (const auto& p : disk_pages) min_off = std::min(min_off, p.file_offset);
    for (auto& p : disk_pages) {
        p.file_offset = blobs_abs_offset + (p.file_offset - min_off);
    }

    CvgSectionTable sec{
        static_cast<uint32_t>(asset.cluster_remap.size()),
        static_cast<uint32_t>(asset.cluster_indices.size()),
        static_cast<uint32_t>(asset.cluster_orig_tri.size()),
        static_cast<uint32_t>(asset.group_parent_deps.size()),
        static_cast<uint32_t>(asset.bvh_cluster_order.size()),
        static_cast<uint32_t>(asset.page_blobs.size()),
        blobs_abs_offset,
        0u,
    };

    // Serialize payload into contiguous buffer to compute exact CRC32
    std::vector<uint8_t> payload;
    auto append = [&](const void* data, size_t bytes) {
        if (bytes == 0) return;
        size_t off = payload.size();
        payload.resize(off + bytes);
        std::memcpy(payload.data() + off, data, bytes);
    };
    append(&sec, sizeof(sec));
    append(asset.vertices.data(), asset.vertices.size() * sizeof(VgVertex));
    append(asset.cluster_remap.data(), asset.cluster_remap.size() * sizeof(uint32_t));
    append(asset.cluster_indices.data(), asset.cluster_indices.size() * sizeof(uint8_t));
    append(asset.cluster_orig_tri.data(), asset.cluster_orig_tri.size() * sizeof(uint32_t));
    append(asset.clusters.data(), asset.clusters.size() * sizeof(VgCluster));
    append(asset.groups.data(), asset.groups.size() * sizeof(VgGroup));
    append(asset.group_parent_deps.data(), asset.group_parent_deps.size() * sizeof(uint32_t));
    append(asset.bvh_nodes.data(), asset.bvh_nodes.size() * sizeof(VgBvhNode));
    append(asset.bvh_cluster_order.data(), asset.bvh_cluster_order.size() * sizeof(uint32_t));
    append(disk_pages.data(), disk_pages.size() * sizeof(CvgPageDesc));
    append(asset.page_blobs.data(), asset.page_blobs.size());

    CvgFileHeader hdr = asset.header;
    hdr.magic = kCvgMagic;
    hdr.version = kCvgVersion;
    hdr.payload_crc32 = crc32_compute(payload.data(), payload.size());
    hdr.header_crc32 = 0;
    hdr.header_crc32 = crc32_compute(&hdr, sizeof(hdr));

    {
        std::ofstream ofs(tmp, std::ios::binary | std::ios::trunc);
        if (!ofs) {
            if (err) *err = "failed to open temp file for write";
            return false;
        }
        ofs.write(reinterpret_cast<const char*>(&hdr), sizeof(hdr));
        if (!payload.empty()) ofs.write(reinterpret_cast<const char*>(payload.data()), static_cast<std::streamsize>(payload.size()));
        ofs.flush();
        if (!ofs.good()) {
            if (err) *err = "failed to write .cvg bytes";
            fs::remove(tmp, ec);
            return false;
        }
    }

    fs::rename(tmp, dst, ec);
    if (ec) {
        fs::remove(dst, ec);
        ec.clear();
        fs::rename(tmp, dst, ec);
    }
    if (ec) {
        if (err) *err = "atomic rename failed: " + ec.message();
        fs::remove(tmp, ec);
        return false;
    }
    return true;
}

bool load_cvg_validated(const std::string& path, BuiltAsset& out, std::string* err) {
    auto fail = [&](const char* msg) {
        if (err) *err = msg;
        return false;
    };

    std::ifstream ifs(path, std::ios::binary | std::ios::ate);
    if (!ifs) return fail("cannot open .cvg file");
    std::streamoff total_size = ifs.tellg();
    if (total_size < static_cast<std::streamoff>(sizeof(CvgFileHeader) + sizeof(CvgSectionTable))) {
        return fail("truncated .cvg header");
    }
    ifs.seekg(0, std::ios::beg);

    CvgFileHeader hdr{};
    if (!ifs.read(reinterpret_cast<char*>(&hdr), sizeof(hdr))) return fail("failed reading header");
    if (hdr.magic != kCvgMagic) return fail("invalid .cvg magic");
    if (hdr.version != kCvgVersion) return fail("unsupported .cvg version");

    // Verify header CRC32 before trusting ANY counts or allocating memory!
    uint32_t expected_hcrc = hdr.header_crc32;
    hdr.header_crc32 = 0;
    if (crc32_compute(&hdr, sizeof(hdr)) != expected_hcrc) return fail("header CRC32 mismatch");
    hdr.header_crc32 = expected_hcrc;

    // Bounds check counts before allocating
    if (hdr.cluster_count > kMaxClustersPerAsset || hdr.group_count > kMaxGroupsPerAsset ||
        hdr.vertex_count > (1u << 24) || hdr.bvh_node_count > kMaxClustersPerAsset * 2 ||
        hdr.page_count > (1u << 18)) {
        return fail("header count exceeds safety limits");
    }

    const size_t payload_bytes = static_cast<size_t>(total_size) - sizeof(CvgFileHeader);
    if (payload_bytes > 512ull * 1024ull * 1024ull) return fail("payload exceeds 512 MiB limit");

    std::vector<uint8_t> payload(payload_bytes);
    if (!ifs.read(reinterpret_cast<char*>(payload.data()), static_cast<std::streamsize>(payload_bytes))) {
        return fail("failed reading payload");
    }
    if (crc32_compute(payload.data(), payload.size()) != hdr.payload_crc32) {
        return fail("payload CRC32 mismatch");
    }

    size_t cursor = 0;
    auto read_slice = [&](void* dst, size_t count, size_t elem_size) -> bool {
        if (count > 0 && elem_size > (SIZE_MAX / count)) return false;
        size_t bytes = count * elem_size;
        if (bytes > payload.size() - cursor) return false;
        if (bytes > 0) std::memcpy(dst, payload.data() + cursor, bytes);
        cursor += bytes;
        return true;
    };

    CvgSectionTable sec{};
    if (!read_slice(&sec, 1, sizeof(sec))) return fail("truncated section table");

    BuiltAsset tmp{};
    tmp.header = hdr;
    tmp.vertices.resize(hdr.vertex_count);
    tmp.cluster_remap.resize(sec.remap_count);
    tmp.cluster_indices.resize(sec.local_index_count);
    tmp.cluster_orig_tri.resize(sec.orig_tri_count);
    tmp.clusters.resize(hdr.cluster_count);
    tmp.groups.resize(hdr.group_count);
    tmp.group_parent_deps.resize(sec.group_dep_count);
    tmp.bvh_nodes.resize(hdr.bvh_node_count);
    tmp.bvh_cluster_order.resize(sec.bvh_order_count);
    tmp.pages.resize(hdr.page_count);
    tmp.page_blobs.resize(sec.page_blobs_bytes);

    if (!read_slice(tmp.vertices.data(), tmp.vertices.size(), sizeof(VgVertex)) ||
        !read_slice(tmp.cluster_remap.data(), tmp.cluster_remap.size(), sizeof(uint32_t)) ||
        !read_slice(tmp.cluster_indices.data(), tmp.cluster_indices.size(), sizeof(uint8_t)) ||
        !read_slice(tmp.cluster_orig_tri.data(), tmp.cluster_orig_tri.size(), sizeof(uint32_t)) ||
        !read_slice(tmp.clusters.data(), tmp.clusters.size(), sizeof(VgCluster)) ||
        !read_slice(tmp.groups.data(), tmp.groups.size(), sizeof(VgGroup)) ||
        !read_slice(tmp.group_parent_deps.data(), tmp.group_parent_deps.size(), sizeof(uint32_t)) ||
        !read_slice(tmp.bvh_nodes.data(), tmp.bvh_nodes.size(), sizeof(VgBvhNode)) ||
        !read_slice(tmp.bvh_cluster_order.data(), tmp.bvh_cluster_order.size(), sizeof(uint32_t)) ||
        !read_slice(tmp.pages.data(), tmp.pages.size(), sizeof(CvgPageDesc)) ||
        !read_slice(tmp.page_blobs.data(), tmp.page_blobs.size(), sizeof(uint8_t)) ||
        cursor != payload.size()) {
        return fail("payload section size mismatch");
    }

    // Validate all internal offsets and indices
    for (const auto& cl : tmp.clusters) {
        if (cl.vertex_count > kMaxClusterVerts || cl.triangle_count > kMaxClusterTris) return fail("cluster limits exceeded");
        if (uint64_t(cl.vertex_offset) + cl.vertex_count > tmp.cluster_remap.size()) return fail("cluster remap OOB");
        if (uint64_t(cl.index_offset) + uint64_t(cl.triangle_count) * 3 > tmp.cluster_indices.size()) return fail("cluster indices OOB");
        for (uint32_t i = 0; i < cl.vertex_count; ++i) {
            if (tmp.cluster_remap[cl.vertex_offset + i] >= tmp.vertices.size()) return fail("remap vertex OOB");
        }
        for (uint32_t i = 0; i < cl.triangle_count * 3; ++i) {
            if (tmp.cluster_indices[cl.index_offset + i] >= cl.vertex_count) return fail("local index OOB");
        }
        if (cl.flags & kClusterFlagIsLeaf) tmp.leaf_cluster_count++;
        if (cl.flags & kClusterFlagIsRoot) tmp.root_cluster_count++;
    }
    for (const auto& g : tmp.groups) {
        if (uint64_t(g.parent_group_begin) + g.parent_group_count > tmp.group_parent_deps.size()) return fail("group deps OOB");
        for (uint32_t k = 0; k < g.parent_group_count; ++k) {
            if (tmp.group_parent_deps[g.parent_group_begin + k] >= tmp.groups.size()) return fail("group dep ID OOB");
        }
    }

    out = std::move(tmp);
    return true;
}

bool read_cvg_page_from_disk(
    const std::string& path,
    const CvgPageDesc& desc,
    StreamedPagePayload& out,
    std::string* err)
{
    auto fail = [&](const char* msg) {
        if (err) *err = msg;
        return false;
    };
    if (desc.byte_size < sizeof(uint32_t) || desc.byte_size > 16u * 1024u * 1024u) {
        return fail("invalid page byte_size");
    }
    std::ifstream ifs(path, std::ios::binary);
    if (!ifs) return fail("cannot open .cvg for page read");
    ifs.seekg(static_cast<std::streamoff>(desc.file_offset), std::ios::beg);
    if (!ifs) return fail("seek to page file_offset failed");

    std::vector<uint8_t> raw(desc.byte_size);
    if (!ifs.read(reinterpret_cast<char*>(raw.data()), static_cast<std::streamsize>(desc.byte_size))) {
        return fail("short read of page bytes from disk");
    }
    uint32_t actual_crc = crc32_compute(raw.data(), raw.size());
    if (actual_crc != desc.crc32) {
        return fail("page CRC32 mismatch");
    }

    size_t cursor = 0;
    auto take = [&](void* dst, size_t n) -> bool {
        if (n > raw.size() - cursor) return false;
        if (n > 0) std::memcpy(dst, raw.data() + cursor, n);
        cursor += n;
        return true;
    };
    uint32_t cl_count = 0;
    if (!take(&cl_count, sizeof(cl_count))) return fail("truncated page cluster count");

    StreamedPagePayload res{};
    res.page_id = desc.page_id;
    res.crc32 = actual_crc;
    res.byte_size = desc.byte_size;
    for (uint32_t i = 0; i < cl_count; ++i) {
        uint32_t meta[5]{};
        if (!take(meta, sizeof(meta))) return fail("truncated page cluster header");
        uint32_t cid = meta[0], v_off = meta[1], v_cnt = meta[2], i_off = meta[3], i_cnt = meta[4];
        res.cluster_ids.push_back(cid);
        res.remap_offsets.push_back(v_off);
        res.remap_counts.push_back(v_cnt);
        res.index_offsets.push_back(i_off);
        res.index_counts.push_back(i_cnt);
        size_t r_base = res.remap_data.size();
        res.remap_data.resize(r_base + v_cnt);
        if (v_cnt > 0 && !take(res.remap_data.data() + r_base, v_cnt * sizeof(uint32_t))) {
            return fail("truncated page remap payload");
        }
        size_t i_base = res.local_index_data.size();
        res.local_index_data.resize(i_base + i_cnt);
        if (i_cnt > 0 && !take(res.local_index_data.data() + i_base, i_cnt)) {
            return fail("truncated page local_index payload");
        }
    }
    out = std::move(res);
    return true;
}

// ---- Synthetic C++ Mesh Generators ----

RawMeshInput make_subdivided_grid_mesh(uint32_t nx, uint32_t ny, float size, float bump_amp, uint32_t seed) {
    RawMeshInput m{};
    m.key.format_version = kCvgVersion;
    m.key.ib_format = 32;
    m.key.vb_stride = sizeof(VgVertex);
    m.vertices.reserve(size_t(nx + 1) * size_t(ny + 1));

    auto height_fn = [&](float u, float v) -> float {
        float phase = float(seed) * 0.37f;
        return bump_amp * (std::sin(u * 12.56637f + phase) * std::cos(v * 12.56637f)
                         + 0.35f * std::sin(u * 31.4159f) * std::sin(v * 25.1327f));
    };

    for (uint32_t y = 0; y <= ny; ++y) {
        float v = float(y) / float(ny);
        for (uint32_t x = 0; x <= nx; ++x) {
            float u = float(x) / float(nx);
            float px = (u - 0.5f) * size;
            float py = (v - 0.5f) * size;
            float pz = height_fn(u, v);
            float eps = 1.0f / float(std::max(nx, ny));
            float dzdx = (height_fn(u + eps, v) - height_fn(u - eps, v)) / (2.0f * eps * size);
            float dzdy = (height_fn(u, v + eps) - height_fn(u, v - eps)) / (2.0f * eps * size);
            Vec3 n = norm3({dzdx, dzdy, -1.0f});
            VgVertex vert{};
            vert.pos[0] = px; vert.pos[1] = py; vert.pos[2] = pz;
            vert.normal[0] = n.x; vert.normal[1] = n.y; vert.normal[2] = n.z;
            vert.uv[0] = u * 4.0f; vert.uv[1] = v * 4.0f;
            vert.tangent[0] = 1.0f; vert.tangent[1] = 0.0f; vert.tangent[2] = 0.0f; vert.tangent[3] = 1.0f;
            m.vertices.push_back(vert);
        }
    }

    m.indices.reserve(size_t(nx) * size_t(ny) * 6);
    for (uint32_t y = 0; y < ny; ++y) {
        for (uint32_t x = 0; x < nx; ++x) {
            uint32_t i00 = y * (nx + 1) + x;
            uint32_t i10 = i00 + 1;
            uint32_t i01 = i00 + (nx + 1);
            uint32_t i11 = i01 + 1;
            // Clockwise front-facing toward -Z camera in left-handed D3D12 coordinates
            m.indices.push_back(i00); m.indices.push_back(i01); m.indices.push_back(i11);
            m.indices.push_back(i00); m.indices.push_back(i11); m.indices.push_back(i10);
        }
    }
    m.key.index_count = static_cast<uint32_t>(m.indices.size());
    return m;
}

RawMeshInput make_uv_sphere_mesh(uint32_t rings, uint32_t sectors, float radius, float detail_amp) {
    RawMeshInput m{};
    m.key.format_version = kCvgVersion;
    m.key.ib_format = 32;
    m.key.vb_stride = sizeof(VgVertex);
    constexpr float kPi = 3.14159265358979323846f;

    for (uint32_t r = 0; r <= rings; ++r) {
        float v = float(r) / float(rings);
        float phi = v * kPi;
        for (uint32_t s = 0; s <= sectors; ++s) {
            float u = float(s) / float(sectors);
            float theta = (s == sectors) ? 0.0f : (u * 2.0f * kPi);
            Vec3 dir{
                (r == 0 || r == rings) ? 0.0f : std::sin(phi) * std::cos(theta),
                (r == 0) ? 1.0f : ((r == rings) ? -1.0f : std::cos(phi)),
                (r == 0 || r == rings) ? 0.0f : std::sin(phi) * std::sin(theta)
            };
            float disp = detail_amp * std::sin(phi * 14.0f) * std::cos(theta * 14.0f);
            float rr = radius + disp;
            VgVertex vert{};
            vert.pos[0] = dir.x * rr; vert.pos[1] = dir.y * rr; vert.pos[2] = dir.z * rr;
            vert.normal[0] = dir.x; vert.normal[1] = dir.y; vert.normal[2] = dir.z;
            vert.uv[0] = u; vert.uv[1] = v;
            vert.tangent[0] = -std::sin(theta); vert.tangent[1] = 0.0f; vert.tangent[2] = std::cos(theta); vert.tangent[3] = 1.0f;
            m.vertices.push_back(vert);
        }
    }
    for (uint32_t r = 0; r < rings; ++r) {
        for (uint32_t s = 0; s < sectors; ++s) {
            uint32_t i00 = r * (sectors + 1) + s;
            uint32_t i10 = i00 + 1;
            uint32_t i01 = i00 + (sectors + 1);
            uint32_t i11 = i01 + 1;
            if (r > 0) {
                m.indices.push_back(i00); m.indices.push_back(i10); m.indices.push_back(i11);
            }
            if (r + 1 < rings) {
                m.indices.push_back(i00); m.indices.push_back(i11); m.indices.push_back(i01);
            }
        }
    }
    m.key.index_count = static_cast<uint32_t>(m.indices.size());
    return m;
}

RawMeshInput make_building_facade_mesh(uint32_t floors, uint32_t bays, uint32_t detail_subdiv) {
    // High-density cyberpunk architectural facade with recessed windows, structural ribs, and micro-bevels
    const uint32_t nx = bays * detail_subdiv;
    const uint32_t ny = floors * detail_subdiv;
    RawMeshInput m{};
    m.key.format_version = kCvgVersion;
    m.key.ib_format = 32;
    m.key.vb_stride = sizeof(VgVertex);

    const float width = float(bays) * 2.4f;
    const float height = float(floors) * 3.2f;
    m.vertices.reserve(size_t(nx + 1) * size_t(ny + 1));

    auto relief = [&](float u, float v) -> float {
        float fu = std::fmod(u * float(bays), 1.0f);
        float fv = std::fmod(v * float(floors), 1.0f);
        bool window = (fu > 0.18f && fu < 0.82f && fv > 0.22f && fv < 0.78f);
        float rib = (fu < 0.08f || fu > 0.92f) ? 0.14f : 0.0f;
        float ledge = (fv < 0.10f) ? 0.18f : 0.0f;
        float micro = 0.015f * std::sin(u * float(bays) * 24.0f) * std::cos(v * float(floors) * 18.0f);
        return (window ? -0.22f : (rib + ledge)) + micro;
    };

    for (uint32_t y = 0; y <= ny; ++y) {
        float v = float(y) / float(ny);
        for (uint32_t x = 0; x <= nx; ++x) {
            float u = float(x) / float(nx);
            float px = (u - 0.5f) * width;
            float py = v * height;
            float pz = relief(u, v);
            float eu = 0.5f / float(nx), ev = 0.5f / float(ny);
            float dzdx = (relief(std::min(1.0f, u + eu), v) - relief(std::max(0.0f, u - eu), v)) / std::max(1e-4f, 2.0f * eu * width);
            float dzdy = (relief(u, std::min(1.0f, v + ev)) - relief(u, std::max(0.0f, v - ev))) / std::max(1e-4f, 2.0f * ev * height);
            Vec3 n = norm3({dzdx, dzdy, -1.0f});
            VgVertex vert{};
            vert.pos[0] = px; vert.pos[1] = py; vert.pos[2] = pz;
            vert.normal[0] = n.x; vert.normal[1] = n.y; vert.normal[2] = n.z;
            vert.uv[0] = u * float(bays); vert.uv[1] = v * float(floors);
            vert.tangent[0] = 1.0f; vert.tangent[1] = 0.0f; vert.tangent[2] = 0.0f; vert.tangent[3] = 1.0f;
            m.vertices.push_back(vert);
        }
    }

    for (uint32_t y = 0; y < ny; ++y) {
        for (uint32_t x = 0; x < nx; ++x) {
            uint32_t i00 = y * (nx + 1) + x;
            uint32_t i10 = i00 + 1;
            uint32_t i01 = i00 + (nx + 1);
            uint32_t i11 = i01 + 1;
            float u = (float(x) + 0.5f) / float(nx);
            float v = (float(y) + 0.5f) / float(ny);
            float fu = std::fmod(u * float(bays), 1.0f);
            float fv = std::fmod(v * float(floors), 1.0f);
            uint32_t mat = (fu > 0.18f && fu < 0.82f && fv > 0.22f && fv < 0.78f) ? 1u : 0u;
            // Clockwise front-facing toward -Z camera in left-handed D3D12 coordinates
            m.indices.push_back(i00); m.indices.push_back(i01); m.indices.push_back(i11);
            m.tri_materials.push_back(mat);
            m.indices.push_back(i00); m.indices.push_back(i11); m.indices.push_back(i10);
            m.tri_materials.push_back(mat);
        }
    }
    m.key.index_count = static_cast<uint32_t>(m.indices.size());
    return m;
}

RawMeshInput make_adversarial_edge_cases_mesh() {
    // Plan line 458: shared edges, T-junction, duplicate indices, UV seam, thin wire,
    // two coincident surfaces, near-zero area degenerate triangle, huge coordinates
    RawMeshInput m = make_subdivided_grid_mesh(12, 12, 4.0f, 0.15f, 7);
    m.tri_materials.assign(m.indices.size() / 3, 0u);

    auto push_v = [&](float x, float y, float z, float u, float v) -> uint32_t {
        VgVertex vt{};
        vt.pos[0] = x; vt.pos[1] = y; vt.pos[2] = z;
        vt.normal[0] = 0; vt.normal[1] = 0; vt.normal[2] = 1;
        vt.uv[0] = u; vt.uv[1] = v;
        vt.tangent[0] = 1; vt.tangent[3] = 1;
        uint32_t id = static_cast<uint32_t>(m.vertices.size());
        m.vertices.push_back(vt);
        return id;
    };
    auto push_t = [&](uint32_t a, uint32_t b, uint32_t c, uint32_t mat) {
        m.indices.push_back(a); m.indices.push_back(b); m.indices.push_back(c);
        m.tri_materials.push_back(mat);
    };

    // 1. UV seam (identical positions, different UV)
    uint32_t s0 = push_v(5.0f, 0.0f, 0.0f, 0.0f, 0.0f);
    uint32_t s1 = push_v(5.0f, 1.0f, 0.0f, 0.0f, 1.0f);
    uint32_t s2 = push_v(6.0f, 1.0f, 0.0f, 1.0f, 1.0f);
    uint32_t s0b = push_v(5.0f, 0.0f, 0.0f, 0.5f, 0.0f);
    uint32_t s1b = push_v(5.0f, 1.0f, 0.0f, 0.5f, 1.0f);
    uint32_t s3 = push_v(4.0f, 0.5f, 0.0f, 0.0f, 0.5f);
    push_t(s0, s2, s1, 0);
    push_t(s0b, s1b, s3, 0);

    // 2. T-junction
    uint32_t tj0 = push_v(7.0f, 0.0f, 0.0f, 0, 0);
    uint32_t tj1 = push_v(7.0f, 2.0f, 0.0f, 0, 1);
    uint32_t tj2 = push_v(8.0f, 1.0f, 0.0f, 1, 0.5f);
    uint32_t tjm = push_v(7.0f, 1.0f, 0.0f, 0, 0.5f);
    uint32_t tj3 = push_v(6.2f, 1.0f, 0.0f, 0, 0.5f);
    push_t(tj0, tj2, tj1, 1);
    push_t(tj0, tjm, tj3, 1);
    push_t(tjm, tj1, tj3, 1);

    // 3. Duplicate triangle (exact repeated indices)
    push_t(s0, s2, s1, 0);

    // 4. Degenerate & near-zero area triangles
    uint32_t d0 = push_v(9.0f, 0.0f, 0.0f, 0, 0);
    uint32_t d1 = push_v(9.0f + 1e-6f, 0.0f, 0.0f, 0, 0);
    uint32_t d2 = push_v(9.0f, 1e-6f, 0.0f, 0, 0);
    push_t(d0, d0, d1, 0);
    push_t(d0, d1, d2, 0);

    // 5. Thin wire detail (1 mm wide, 2 m long)
    uint32_t w0 = push_v(10.0f, 0.0f, 0.0f, 0, 0);
    uint32_t w1 = push_v(10.001f, 0.0f, 0.0f, 1, 0);
    uint32_t w2 = push_v(10.001f, 2.0f, 0.0f, 1, 1);
    uint32_t w3 = push_v(10.0f, 2.0f, 0.0f, 0, 1);
    push_t(w0, w1, w2, 2);
    push_t(w0, w2, w3, 2);

    // 6. Two coincident opposing faces (separate parts touching in space)
    uint32_t c0 = push_v(11.0f, 0.0f, 0.0f, 0, 0);
    uint32_t c1 = push_v(12.0f, 0.0f, 0.0f, 1, 0);
    uint32_t c2 = push_v(11.5f, 1.0f, 0.0f, 0.5f, 1);
    push_t(c0, c1, c2, 0);
    push_t(c0, c2, c1, 1);

    m.key.index_count = static_cast<uint32_t>(m.indices.size());
    return m;
}

} // namespace cvr::vg
