// Tests of the trees of clusters (vg_hierarchy.cpp).  vg_tree_tests [FOLDER of vg_raw]
//
// Without a folder: made-up meshes in the engine's layout. With one: the meshes the running game wrote there
// (CyberpunkVR_VirtualGeometryLodRaw=1). --write FILE: a tree for the shader's tests. Every cut, from near, far and in the middle of a mesh, has to be whole: no edge is
// open that the source does not have at its border, no triangle is drawn twice. The controls -- a cluster left out, one
// drawn twice, clusters judged by their own spheres instead of their group's -- have to be found.
#include "vg_hierarchy.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <map>
#include <numeric>
#include <random>
#include <string>
#include <unordered_map>
#include <vector>

namespace {

size_t failures = 0;
#define CHECK(condition, ...)                                                            \
    do {                                                                                 \
        if (!(condition) && ++failures <= 20) std::printf("[FAIL] line %d: ", __LINE__), std::printf(__VA_ARGS__), std::puts(""); \
    } while (0)

using Point = std::array<float, 3>;

struct Mesh {
    std::vector<uint8_t> bytes;
    std::vector<CvrVgLodChunk> chunks;
    void append(const void* data, size_t n) {
        const auto* p = static_cast<const uint8_t*>(data);
        bytes.insert(bytes.end(), p, p + n);
        bytes.resize((bytes.size() + 15) & ~size_t(15));
    }
    void add(const std::vector<Point>& points, const std::vector<uint16_t>& indices, float scale) {
        CvrVgLodChunk c{};
        c.stream_offset[0] = uint32_t(bytes.size());
        c.stream_stride[0] = 8;
        std::vector<std::array<int16_t, 4>> packed;
        for (const Point& p : points) {
            std::array<int16_t, 4> q{};
            for (int a = 0; a < 3; ++a) q[a] = int16_t(std::lround(p[a] / scale * 32767.0f));
            packed.push_back(q);
        }
        append(packed.data(), packed.size() * 8);
        const uint8_t position[5] = {13, 1, 0, 0, 0};
        std::memcpy(c.elements, position, 5);
        c.index_offset = uint32_t(bytes.size());
        c.index_count = uint32_t(indices.size());
        append(indices.data(), indices.size() * 2);
        for (int a = 0; a < 4; ++a) c.quant_scale[a] = scale;
        c.lod_mask = 1, c.vertex_factory = 2, c.wanted = 1;
        chunks.push_back(c);
    }
};

struct Built {
    CvrVgTreeResult r{};
    std::vector<CvrVgStreams> streams;
    explicit Built(const Mesh& m) {
        for (const CvrVgLodChunk& c : m.chunks) {
            CvrVgStreams s{};
            for (int i = 0; i < 32; ++i) {
                const uint8_t* e = c.elements + 5 * i;    // type, usage, its number, stream, per instance
                if (e[0] != 0 && e[3] < 4 && e[4] == 0) s.offset[e[3]] = c.stream_offset[e[3]], s.stride[e[3]] = c.stream_stride[e[3]];
            }
            streams.push_back(s);
        }
        CHECK(cvr_vg_tree_build(m.bytes.data(), m.bytes.size(), m.chunks.data(), uint32_t(m.chunks.size()), streams.data(), &r) == 1, "no result");
    }
    ~Built() { cvr_vg_tree_free(r.handle); }
    Built(const Built&) = delete;
};

// A chunk as its triangles are welded: the vertex every index stands for, and whether that is on an open edge.
struct Chunk {
    std::vector<uint16_t> indices;
    std::vector<uint32_t> weld;
    std::vector<uint8_t> border, twice;   // `twice`: an edge there is drawn more than once in the source, too
    std::vector<Point> points;
    std::unordered_map<uint64_t, int> open;   // how much oftener an edge is drawn one way round (low to high) than the other
};
using Edges = std::unordered_map<uint64_t, uint32_t>;
uint64_t edge(uint32_t a, uint32_t b) { return uint64_t(a) << 32 | b; }
void count_edges(const std::vector<uint16_t>& t, const std::vector<uint32_t>& weld, Edges& edges) {
    for (size_t i = 0; i < t.size(); i += 3) {
        const uint32_t v[3] = {weld[t[i]], weld[t[i + 1]], weld[t[i + 2]]};
        if (v[0] == v[1] || v[1] == v[2] || v[0] == v[2]) continue;
        for (int k = 0; k < 3; ++k) ++edges[edge(v[k], v[(k + 1) % 3])];
    }
}
Chunk read(const Mesh& m, const CvrVgLodChunk& c) {
    Chunk out;
    out.indices.resize(c.index_count);
    std::memcpy(out.indices.data(), &m.bytes[c.index_offset], size_t(c.index_count) * 2);
    const uint32_t vertices = *std::max_element(out.indices.begin(), out.indices.end()) + 1u;
    uint32_t offset[8] = {}, at = 0, stream = 0;
    for (int i = 0; i < 32; ++i) {
        const uint8_t* e = c.elements + i * 5;
        if (e[0] == 0 || e[0] == 255) break;
        if (e[1] == 1 && e[2] == 0) at = offset[e[3]], stream = e[3];
        if (e[4] == 0) offset[e[3]] += e[0] == 13 || e[0] == 5 ? 8 : 4;
    }
    std::map<std::array<int16_t, 3>, uint32_t> seen;
    for (uint32_t v = 0; v < vertices; ++v) {
        std::array<int16_t, 3> k;
        std::memcpy(k.data(), &m.bytes[c.stream_offset[stream] + size_t(v) * c.stream_stride[stream] + at], 6);
        out.weld.push_back(seen.emplace(k, v).first->second);
        Point p;
        for (int a = 0; a < 3; ++a) p[a] = std::max(float(k[a]) / 32767.0f, -1.0f) * c.quant_scale[a] + c.quant_offset[a];
        out.points.push_back(p);
    }
    Edges edges;
    count_edges(out.indices, out.weld, edges);
    out.border.assign(vertices, 0), out.twice.assign(vertices, 0);
    for (const auto& [key, n] : edges) {
        const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
        if (!edges.count(edge(b, a))) out.border[a] = out.border[b] = 1;
        if (n > 1) out.twice[a] = out.twice[b] = 1;
        out.open[edge(std::min(a, b), std::max(a, b))] += a < b ? int(n) : -int(n);
    }
    // a sheet with its back on the same vertices: every edge of its outline is closed by the back's, and each side is
    // made coarser by itself
    std::map<std::array<uint32_t, 3>, uint8_t> sides;
    for (int pass = 0; pass < 2; ++pass)
        for (size_t t = 0; t < out.indices.size(); t += 3) {
            const uint32_t v[3] = {out.weld[out.indices[t]], out.weld[out.indices[t + 1]], out.weld[out.indices[t + 2]]};
            std::array<uint32_t, 3> k = {v[0], v[1], v[2]};
            std::sort(k.begin(), k.end());
            const bool turned = (v[0] == k[0]) + (v[1] == k[1]) + (v[2] == k[2]) == 1;   // (one corner in place: two changed)
            uint8_t& s = sides[k];
            if (pass == 0) s |= turned ? 2 : 1;
            else if (s == 3)
                for (uint32_t i : v) out.border[i] = 1;
        }
    return out;
}

// `cracks`: open edges inside of the source's surface. `doubles`: edges drawn more than once the same way round by
// clusters that were not made together (where a coarse one touches itself, it does so in one piece).
struct Whole {
    uint32_t cracks = 0, doubles = 0;
    size_t triangles = 0;
};
bool show = false;
Whole check(const CvrVgTreeResult& r, uint32_t tree, const Chunk& c, const std::vector<uint8_t>& selected) {
    struct Drawn { uint32_t by = ~0u; bool twice = false; };
    std::unordered_map<uint64_t, Drawn> edges;
    std::unordered_map<uint64_t, int> open;
    std::map<std::array<float, 5>, uint32_t> made;
    const CvrVgTree& t = r.trees[tree];
    Whole w;
    uint32_t again = 1u << 30;
    for (uint32_t i = 0; i < t.cluster_count; ++i) {
        const CvrVgCluster& k = r.clusters[t.cluster_offset + i];
        const uint16_t* from = r.indices + t.index_offset + k.first_index;
        const uint32_t by = i < t.own_count ? 0 : made.emplace(std::array<float, 5>{k.finer_center[0], k.finer_center[1], k.finer_center[2], k.finer_radius, k.finer_error}, uint32_t(made.size()) + 1).first->second;
        for (uint8_t n = 0; n < selected[i]; ++n) {
            Edges mine;
            count_edges({from, from + k.index_count}, c.weld, mine);
            for (const auto& [key, m] : mine) {
                const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
                open[edge(std::min(a, b), std::max(a, b))] += a < b ? int(m) : -int(m);
                Drawn& d = edges[key];
                d.twice = d.twice || (d.by != ~0u && d.by != (n ? again : by));
                d.by = n ? again : by;
            }
            w.triangles += k.index_count / 3;
        }
        again += selected[i] > 1;
    }
    for (const auto& [key, d] : edges) {
        const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
        w.doubles += d.twice && !c.twice[a] && !c.twice[b];
    }
    // open: drawn oftener one way round than the other, by another number than in the source
    for (const auto& [key, n] : c.open) open[key] -= n;
    for (const auto& [key, n] : open) {
        const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
        if (n == 0 || (c.border[a] && c.border[b])) continue;
        ++w.cracks;
        if (show) std::printf("   open %u-%u: %+d against the source\n", a, b, n);
    }
    return w;
}

struct Sums {
    size_t trees = 0, cuts = 0, mixed = 0, clusters = 0, own = 0, levels = 0, touches = 0, touched = 0, most_touches = 0, cracked = 0, owners = 0, not_due = 0, triangles = 0;
    std::map<int, uint64_t> left;           // triangles by the error allowed: 10 to the power of a quarter of this, of the extent
    size_t left_out = 0, left_out_found = 0, twice = 0, twice_found = 0, own_sphere = 0, own_sphere_found = 0, seams = 0, seams_found = 0, flat = 0, flat_found = 0;
    std::map<uint32_t, uint64_t> by_size;   // triangles in chunks of so many rows
};

struct Pages {
    size_t trees = 0, pages = 0, small = 0, found = 0;
    uint64_t bytes = 0, used = 0;
} paged;
// Every cluster is in the pages with its own vertices, bit for bit, within one page, and nowhere on another one's bytes.
void check_pages(const Mesh& m, const Built& b, uint32_t tree) {
    const CvrVgTreeResult& r = b.r;
    const CvrVgTree& t = r.trees[tree];
    const CvrVgStreams& s = b.streams[tree];
    uint32_t size = 0;
    for (uint32_t w : s.stride) size += w;
    CHECK(t.page_bytes != 0 && t.vertex_bytes == size && t.page_offset + t.page_bytes <= r.page_bytes, "no pages (%u bytes a vertex)", size);
    if (t.page_bytes == 0) return;
    const uint8_t* pages = r.pages + t.page_offset;
    const auto wrong = [&](const uint8_t* page, uint32_t i) {
        const CvrVgCluster& k = r.clusters[t.cluster_offset + i];
        const CvrVgPlace& p = r.places[t.cluster_offset + i];
        const uint8_t* local = page + p.at + p.vertices * size;
        for (uint32_t n = 0; n < k.index_count; ++n) {
            const uint32_t v = r.indices[t.index_offset + k.first_index + n];
            if (local[n] >= p.vertices) return true;
            const uint8_t* got = page + p.at + local[n] * size;
            for (int j = 0; j < 4; ++j) {
                if (std::memcmp(got, m.bytes.data() + s.offset[j] + size_t(v) * s.stride[j], s.stride[j])) return true;
                got += s.stride[j];
            }
        }
        return false;
    };
    std::vector<std::array<uint32_t, 2>> taken;
    for (uint32_t i = 0; i < t.cluster_count; ++i) {
        const CvrVgCluster& k = r.clusters[t.cluster_offset + i];
        const CvrVgPlace& p = r.places[t.cluster_offset + i];
        const uint32_t end = p.at + p.vertices * size + k.index_count;
        CHECK(p.at % size == 0 && end <= t.page_bytes && p.at / CVR_VG_PAGE == (end - 1) / CVR_VG_PAGE, "cluster %u at %u..%u of %u", i, p.at, end, t.page_bytes);
        CHECK(!wrong(pages, i), "cluster %u has other vertices in its page", i);
        taken.push_back({p.at, end});
        paged.used += end - p.at;
    }
    std::sort(taken.begin(), taken.end());
    for (size_t i = 1; i < taken.size(); ++i) CHECK(taken[i - 1][1] <= taken[i][0], "two clusters on the same bytes");
    // the control: one bit of a vertex, or one index
    std::vector<uint8_t> other(pages, pages + t.page_bytes);
    const CvrVgPlace& p = r.places[t.cluster_offset + t.cluster_count / 2];
    other[p.at + size * p.vertices / 2] ^= 1;
    paged.found += wrong(other.data(), t.cluster_count / 2);
    ++paged.trees, paged.pages += (t.page_bytes + CVR_VG_PAGE - 1) / CVR_VG_PAGE, paged.small += t.page_bytes <= CVR_VG_PAGE, paged.bytes += t.page_bytes;
}

void check_tree(const CvrVgTreeResult& r, uint32_t tree, const Chunk& c, std::mt19937& random, Sums& sums, const std::string& name = {}) {
    const CvrVgTree& t = r.trees[tree];
    const CvrVgCluster* k = r.clusters + t.cluster_offset;
    ++sums.trees, sums.clusters += t.cluster_count, sums.own += t.own_count, sums.levels += t.root_count;
    float extent = 0;
    for (int a = 0; a < 3; ++a) extent = std::max(extent, t.bounds_max[a] - t.bounds_min[a]);
    // the rows are the chunk's own list
    uint32_t at = 0;
    for (uint32_t i = 0; i < t.own_count; ++i) {
        CHECK(k[i].first_index == at && k[i].finer_error < 0, "row %u does not follow", i);
        at += k[i].index_count;
    }
    CHECK(at == c.indices.size() && std::equal(c.indices.begin(), c.indices.end(), r.indices + t.index_offset), "%u of %zu indices in rows", at, c.indices.size());
    for (uint32_t i = 0; i < t.cluster_count; ++i) {
        const uint16_t* from = r.indices + t.index_offset + k[i].first_index;
        std::vector<uint16_t> v(from, from + k[i].index_count);
        for (uint16_t j : v) {
            const Point& p = c.points[j];
            const float d = std::sqrt(std::pow(p[0] - k[i].center[0], 2.f) + std::pow(p[1] - k[i].center[1], 2.f) + std::pow(p[2] - k[i].center[2], 2.f));
            CHECK(d <= k[i].radius, "a vertex %g outside of its cluster's sphere", d - k[i].radius);
        }
        std::sort(v.begin(), v.end());
        CHECK(std::unique(v.begin(), v.end()) - v.begin() <= 64 && k[i].index_count <= 124 * 3, "a cluster too large");
    }
    // the tree: each node within its parent, each error not above it
    const CvrVgNode* nodes = r.nodes + t.node_offset;
    for (uint32_t i = 0; i < t.node_count; ++i) {
        const auto inside = [&](const float* center, float radius, float error) {
            const float d = std::sqrt(std::pow(center[0] - nodes[i].center[0], 2.f) + std::pow(center[1] - nodes[i].center[1], 2.f) + std::pow(center[2] - nodes[i].center[2], 2.f));
            CHECK(d + radius <= nodes[i].radius * 1.00001f + 1e-6f && error <= nodes[i].error, "node %u does not hold what is below it", i);
        };
        for (uint32_t j = 0; j < (nodes[i].count & ~CVR_VG_GROUP); ++j)
            if (nodes[i].count & CVR_VG_GROUP) {
                const CvrVgCluster& m = k[r.members[t.member_offset + nodes[i].first + j]];
                inside(m.finer_center, m.finer_radius, m.finer_error);
            } else {
                const CvrVgNode& m = nodes[nodes[i].first + j];
                inside(m.center, m.radius, m.error);
            }
    }

    std::vector<uint8_t> selected(t.cluster_count);
    CvrVgView view{};
    view.allowed = -1;
    CHECK(cvr_vg_tree_cut(&r, tree, &view, selected.data(), nullptr) == t.triangles && std::accumulate(selected.begin(), selected.begin() + t.own_count, 0u) == t.own_count, "not all of the source");
    sums.triangles += t.triangles;
    for (int q = -14; q <= -2; q += 2) {
        view.scale = 0, view.allowed = extent * std::pow(10.0f, float(q) / 4);
        sums.left[q] += cvr_vg_tree_cut(&r, tree, &view, selected.data(), nullptr);
    }
    std::uniform_real_distribution<float> unit(0, 1);
    for (int n = 0; n < 24; ++n) {
        view.allowed = n < 8 ? extent * std::pow(10.0f, -4.0f + 0.5f * float(n)) : 1.0f;
        view.scale = n < 8 ? 0.0f : 1.0f / std::pow(10.0f, -3.5f + 2.5f * unit(random));   // so many screens an extent's error
        view.near_plane = extent * 1e-3f;
        for (int a = 0; a < 3; ++a) view.eye[a] = t.bounds_min[a] + (t.bounds_max[a] - t.bounds_min[a]) * (unit(random) * 1.6f - 0.3f);
        const auto over = [&](const float* q, float radius, float error) {
            if (error < 0 || error >= CVR_VG_NEVER) return error >= 0;
            if (view.scale == 0) return error > view.allowed;
            const float d = std::sqrt(std::pow(q[0] - view.eye[0], 2.f) + std::pow(q[1] - view.eye[1], 2.f) + std::pow(q[2] - view.eye[2], 2.f));
            return error * view.scale > view.allowed * std::max(d - radius, view.near_plane);
        };
        uint32_t visited = 0;
        const uint32_t count = cvr_vg_tree_cut(&r, tree, &view, selected.data(), &visited);
        show = getenv("VG_TREE_SHOW") != nullptr;
        const Whole w = check(r, tree, c, selected);
        show = false;
        const bool some = std::any_of(selected.begin(), selected.begin() + t.own_count, [](uint8_t s) { return s != 0; }), coarse = std::any_of(selected.begin() + t.own_count, selected.end(), [](uint8_t s) { return s != 0; });
        ++sums.cuts, sums.mixed += some && coarse;
        CHECK(count != 0 && count <= t.triangles && w.triangles == count, "%u triangles of %u", count, t.triangles);
        // (A coarse surface may touch another part of itself along some edges: two sheets a hair apart that both lost the
        // points between them. That is told, and it is no triangle drawn twice: nothing of the source has two owners, which is
        // what `owners` below counts by the clusters' decisions, and the control that draws a cluster twice by the edges.)
        sums.touches += w.doubles, sums.touched += w.doubles != 0, sums.most_touches = std::max<size_t>(sums.most_touches, w.doubles);
        sums.cracked += w.cracks != 0;
        CHECK(w.cracks == 0, "view %d: %u open edges (%u rows, %u levels)", n, w.cracks, t.own_count, t.root_count);
        if ((w.cracks || w.doubles) && getenv("VG_TREE_SHOW")) std::printf("   allowed %g of %g, scale %g; %u of %u triangles, status %s\n", view.allowed, extent, view.scale, count, t.triangles, name.c_str());
        if (w.cracks) continue;
        // whoever is too coarse where it was made is so where it is part of the next: what a triangle of the source is drawn
        // by is one of the row of clusters made of it, and only one
        for (uint32_t i = 0; i < t.node_count; ++i)
            if ((nodes[i].count & CVR_VG_GROUP) && !over(nodes[i].center, nodes[i].radius, nodes[i].error))
                for (uint32_t j = 0; j < (nodes[i].count & ~CVR_VG_GROUP); ++j) {
                    const CvrVgCluster& m = k[r.members[t.member_offset + nodes[i].first + j]];
                    const bool two = over(m.finer_center, m.finer_radius, m.finer_error);
                    sums.owners += two;
                    CHECK(!two, "view %d: a group that will do has a cluster made of one that will not", n);
                }
        // ... and that row is what was chosen: with the errors growing along every way from a row of the source to the root,
        // a cluster whose own error will do and whose group's will not is there once on each way, no more and no less
        std::vector<uint8_t> due(t.cluster_count);
        for (uint32_t i = 0; i < t.node_count; ++i)
            if (nodes[i].count & CVR_VG_GROUP)
                for (uint32_t j = 0; j < (nodes[i].count & ~CVR_VG_GROUP); ++j) {
                    const uint32_t m = r.members[t.member_offset + nodes[i].first + j];
                    due[m] = uint8_t(due[m] + (over(nodes[i].center, nodes[i].radius, nodes[i].error) && !over(k[m].finer_center, k[m].finer_radius, k[m].finer_error)));
                }
        const bool as_due = std::equal(due.begin(), due.end(), selected.begin(), selected.end());
        sums.not_due += !as_due;
        CHECK(as_due, "view %d: not the clusters the rule asks for (%u rows, %u levels)", n, t.own_count, t.root_count);
        // the controls, on a cluster that has an edge of its own inside of the chunk
        std::vector<uint32_t> in;
        for (uint32_t i = 0; i < t.cluster_count; ++i)
            if (selected[i]) in.push_back(i);
        if (in.size() < 2) continue;
        const uint32_t one = in[std::uniform_int_distribution<size_t>(0, in.size() - 1)(random)];
        selected[one] = 0;
        ++sums.left_out, sums.left_out_found += check(r, tree, c, selected).cracks != 0;
        selected[one] = 2;
        ++sums.twice, sums.twice_found += check(r, tree, c, selected).doubles > w.doubles;
        // one of a cluster's points that others have, too, taken for the one beside it: as if it had been stored otherwise there
        if (selected[one] == 2) selected[one] = 1;
        {
            const CvrVgCluster& q = k[one];
            std::unordered_map<uint32_t, uint32_t> others;
            for (uint32_t i : in)
                if (i != one)
                    for (uint32_t e = 0; e < k[i].index_count; ++e) ++others[c.weld[r.indices[t.index_offset + k[i].first_index + e]]];
            std::vector<uint16_t> kept(r.indices + t.index_offset + q.first_index, r.indices + t.index_offset + q.first_index + q.index_count);
            uint32_t moved = ~0u;
            for (uint16_t v : kept)
                if (others.count(c.weld[v]) && !c.border[c.weld[v]]) moved = v;
            if (moved != ~0u) {
                Chunk apart = c;
                const uint32_t anew = uint32_t(apart.weld.size());   // a place of its own, for this cluster alone
                apart.weld.push_back(anew), apart.border.push_back(0), apart.twice.push_back(0);
                if (anew < 65536) {
                    std::vector<uint16_t> all(r.indices + t.index_offset, r.indices + t.index_offset + t.index_count);
                    for (uint32_t e = 0; e < q.index_count; ++e)
                        if (all[q.first_index + e] == moved) all[q.first_index + e] = uint16_t(anew);
                    CvrVgTreeResult other = r;
                    CvrVgTree own = t;
                    own.index_offset = 0;
                    std::vector<CvrVgTree> trees(tree + 1, own);
                    other.indices = all.data(), other.trees = trees.data();
                    ++sums.seams, sums.seams_found += check(other, tree, apart, selected).cracks != 0;
                }
            }
        }
        // every cluster for itself
        if (view.scale == 0) continue;
        // the whole mesh at one level, whichever: where the right cut has a group near by finer than one far away whose error is
        // larger, none is what the rule asks for
        float finest_over = CVR_VG_NEVER, coarsest_good = 0;
        for (uint32_t i = 0; i < t.node_count; ++i)
            if ((nodes[i].count & CVR_VG_GROUP) && nodes[i].error < CVR_VG_NEVER) {
                if (over(nodes[i].center, nodes[i].radius, nodes[i].error)) finest_over = std::min(finest_over, nodes[i].error);
                else coarsest_good = std::max(coarsest_good, nodes[i].error);
            }
        if (coarsest_good > finest_over) {
            bool refused = true;
            for (int e = -16; e <= -1; ++e) {
                CvrVgView flat{};
                flat.allowed = extent * std::pow(10.0f, float(e) / 4);
                std::vector<uint8_t> same(t.cluster_count);
                cvr_vg_tree_cut(&r, tree, &flat, same.data(), nullptr);
                refused = refused && same != due;
            }
            ++sums.flat, sums.flat_found += refused;
        }
        std::vector<uint8_t> alone(t.cluster_count);
        for (uint32_t i = 0; i < t.node_count; ++i)
            if (nodes[i].count & CVR_VG_GROUP)
                for (uint32_t j = 0; j < (nodes[i].count & ~CVR_VG_GROUP); ++j) {
                    const uint32_t m = r.members[t.member_offset + nodes[i].first + j];
                    alone[m] = over(k[m].center, k[m].radius, nodes[i].error) && !over(k[m].center, k[m].radius, k[m].finer_error);
                }
        const Whole a = check(r, tree, c, alone);
        if (alone != selected) ++sums.own_sphere, sums.own_sphere_found += a.cracks != 0 || a.doubles > w.doubles;
    }
}

// A closed surface over a (u, v) grid that meets itself both ways.
void torus(int n, int m, float bumps, std::vector<Point>& points, std::vector<uint16_t>& indices) {
    constexpr float kTurn = 6.2831853f;
    for (int j = 0; j < m; ++j)
        for (int i = 0; i < n; ++i) {
            const float u = kTurn * float(i) / float(n), v = kTurn * float(j) / float(m), r = 1.0f + bumps * std::sin(9 * u) * std::cos(7 * v);
            points.push_back({(4 + r * std::cos(v)) * std::cos(u), (4 + r * std::cos(v)) * std::sin(u), r * std::sin(v)});
        }
    for (int j = 0; j < m; ++j)
        for (int i = 0; i < n; ++i) {
            const auto v = [&](int a, int b) { return uint16_t((j + b) % m * n + (i + a) % n); };
            for (uint16_t k : {v(0, 0), v(1, 0), v(1, 1), v(0, 0), v(1, 1), v(0, 1)}) indices.push_back(k);
        }
}

void report(const char* what, const Sums& s) {
    std::printf("%s: %zu trees, %zu clusters (%zu rows), %.1f levels each; %zu cuts, %zu of rows and coarser clusters together\n", what, s.trees, s.clusters, s.own,
                s.trees ? double(s.levels) / double(s.trees) : 0, s.cuts, s.mixed);
    std::printf("  cuts with an open edge %zu, not the clusters the rule asks for %zu, groups with two owners %zu; %zu cuts where a coarse surface touches itself, along %zu edges, %zu at most\n", s.cracked, s.not_due, s.owners,
                s.touched, s.touches, s.most_touches);
    std::printf("  controls found: %zu of %zu clusters left out, %zu of %zu drawn twice, %zu of %zu cuts by the clusters' own spheres\n", s.left_out_found, s.left_out, s.twice_found, s.twice, s.own_sphere_found,
                s.own_sphere);
    std::printf("  and: %zu of %zu points of a seam stored otherwise on one side, %zu of %zu meshes at one level where near and far ask for others\n", s.seams_found, s.seams, s.flat_found, s.flat);
    std::printf("  triangles left of %zu when an error of so much of the extent is allowed:", s.triangles);
    for (const auto& [q, n] : s.left) std::printf(" %.4f: %.0f%%", std::pow(10.0, q / 4.0), 100.0 * double(n) / double(s.triangles));
    std::puts("");
}

void made_up() {
    std::mt19937 random(1);
    Sums sums;
    Mesh m;
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    torus(192, 96, 0.12f, points, indices);
    m.add(points, indices, 6);
    points.clear(), indices.clear();
    torus(64, 40, 0.0f, points, indices);
    m.add(points, indices, 6);
    for (CvrVgLodChunk& c : m.chunks) c.lod_mask = 1u << (&c - m.chunks.data());
    const Built b(m);
    for (uint32_t i = 0; i < 2; ++i) {
        CHECK(b.r.trees[i].status == 1 && b.r.trees[i].root_count >= 4, "a torus has levels: %u", b.r.trees[i].root_count);
        check_tree(b.r, i, read(m, m.chunks[i]), random, sums);
        check_pages(m, b, i);
    }
    report("made up", sums);
    CHECK(sums.mixed > 8, "no cut of several levels");
    // (closed, every edge once: nothing can hide)
    CHECK(sums.left_out_found == sums.left_out && sums.twice_found == sums.twice && sums.left_out > 20, "a control was not found");
    CHECK(sums.own_sphere != 0 && sums.own_sphere_found != 0, "clusters judged alone are whole, too?");
    CHECK(sums.seams > 20 && sums.seams_found == sums.seams, "a point of a seam that moved was not found");
    CHECK(sums.flat > 8 && sums.flat_found == sums.flat, "one level for the whole mesh went for the cut");
    // the same again: byte for byte
    const Built again(m);
    CHECK(again.r.node_count == b.r.node_count && again.r.cluster_count == b.r.cluster_count && again.r.index_count == b.r.index_count, "another tree the second time");
    CHECK(!std::memcmp(again.r.nodes, b.r.nodes, size_t(b.r.node_count) * sizeof(CvrVgNode)) && !std::memcmp(again.r.clusters, b.r.clusters, size_t(b.r.cluster_count) * sizeof(CvrVgCluster)) &&
              !std::memcmp(again.r.indices, b.r.indices, size_t(b.r.index_count) * 2), "another tree the second time");
}

uint16_t half(float f) {  // (of small numbers that are not tiny)
    uint32_t b;
    std::memcpy(&b, &f, 4);
    const int e = int(b >> 23 & 255) - 127 + 15;
    return e <= 0 ? 0 : uint16_t((b >> 16 & 0x8000) | uint32_t(e) << 10 | (b >> 13 & 1023));
}
// A flat sheet with a texture that is stretched here and pushed together there. How far the coarser one shifts it, measured
// here by its own means, is within what the tree says of itself. Built without the texture's coordinates nothing is said to
// change at all: the control.
void a_texture_counts() {
    constexpr int n = 72;
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    std::vector<std::array<uint16_t, 2>> uv;
    std::vector<std::array<float, 2>> at;
    for (int j = 0; j < n; ++j)
        for (int i = 0; i < n; ++i) {
            const float x = float(i) / (n - 1), y = float(j) / (n - 1);
            points.push_back({x, y, 0});
            at.push_back({1 + x + 0.03f * std::sin(9 * x) * std::cos(7 * y), 1 + y + 0.03f * std::sin(8 * y + 3 * x)});
            uv.push_back({half(at.back()[0]), half(at.back()[1])});
        }
    for (int j = 0; j + 1 < n; ++j)
        for (int i = 0; i + 1 < n; ++i) {
            const auto v = [&](int a, int b) { return uint16_t(b * n + a); };
            for (uint16_t k : {v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j), v(i + 1, j + 1), v(i, j + 1)}) indices.push_back(k);
        }
    for (const bool lost : {false, true}) {
        Mesh m;
        m.add(points, indices, 1);
        CvrVgLodChunk& c = m.chunks[0];
        c.stream_offset[1] = uint32_t(m.bytes.size()), c.stream_stride[1] = 4;
        m.append(uv.data(), uv.size() * 4);
        const uint8_t element[5] = {4, 5, 0, 1, 0};
        if (!lost) std::memcpy(c.elements + 5, element, 5);
        const Built b(m);
        const CvrVgTree& t = b.r.trees[0];
        CHECK(t.status == 1 && t.root_count > 2, "a sheet has levels");
        std::vector<uint8_t> selected(t.cluster_count);
        size_t beyond = 0, coarser = 0;
        float worst = 0;
        for (const float allowed : {0.001f, 0.003f, 0.01f, 0.03f}) {
            CvrVgView view{};
            view.allowed = allowed;
            const uint32_t count = cvr_vg_tree_cut(&b.r, 0, &view, selected.data(), nullptr);
            if (count == t.triangles) continue;
            ++coarser;
            float shift = 0;
            for (size_t v = 0; v < points.size(); ++v) {
                bool found = false;
                for (uint32_t i = 0; i < t.cluster_count && !found; ++i) {
                    const CvrVgCluster& k = b.r.clusters[t.cluster_offset + i];
                    const float dx = k.center[0] - points[v][0], dy = k.center[1] - points[v][1];
                    if (!selected[i] || dx * dx + dy * dy > k.radius * k.radius * 1.01f) continue;
                    const uint16_t* q = b.r.indices + t.index_offset + k.first_index;
                    for (uint32_t e = 0; e < k.index_count && !found; e += 3) {
                        const Point &A = points[q[e]], &B = points[q[e + 1]], &C = points[q[e + 2]], &P = points[v];
                        const float area = (B[0] - A[0]) * (C[1] - A[1]) - (B[1] - A[1]) * (C[0] - A[0]);
                        if (std::fabs(area) < 1e-9f) continue;
                        const float w1 = ((P[0] - A[0]) * (C[1] - A[1]) - (P[1] - A[1]) * (C[0] - A[0])) / area, w2 = ((B[0] - A[0]) * (P[1] - A[1]) - (B[1] - A[1]) * (P[0] - A[0])) / area;
                        if (w1 < -1e-4f || w2 < -1e-4f || w1 + w2 > 1.0001f) continue;
                        found = true;
                        const auto mix = [&](int a) { return at[q[e]][a] * (1 - w1 - w2) + at[q[e + 1]][a] * w1 + at[q[e + 2]][a] * w2 - at[v][a]; };
                        shift = std::max(shift, std::sqrt(mix(0) * mix(0) + mix(1) * mix(1)));
                    }
                }
                CHECK(found, "a point of the sheet is not covered");
            }
            // (one unit of the texture is about as long as the sheet. A shift by s is as good as half of it, for a texture may be
            // off by twice what an edge may, or as going a third of the way to where it matches: no less than s / 3.)
            worst = std::max(worst, shift / allowed);
            beyond += shift > 3.3f * allowed + 0.002f;
            CHECK(lost || shift <= 3.3f * allowed + 0.002f, "a texture shifted by %g where %g is allowed", shift, allowed);
        }
        std::printf("a texture %s: %zu coarser cuts, shifted by %.2f times what is allowed at most, too far in %zu\n", lost ? "the builder was not told of" : "that counts", coarser, worst, beyond);
        CHECK(coarser >= 2 && (!lost || beyond >= 2), "a lost texture was not found");
    }
}

// A small tree, and every way there is to say of each of its groups that it will do or not. Where no group will do whose
// members were made of one that will not, the clusters chosen are a whole surface; everywhere else they are not, and that shows.
void every_cut_of_a_small_tree() {
    size_t whole = 0, whole_found = 0, broken = 0, broken_found = 0, shared = 0;
    for (const auto& [n, m] : {std::pair{36, 26}, {40, 32}, {52, 26}}) {
        Mesh mesh;
        std::vector<Point> points;
        std::vector<uint16_t> indices;
        torus(n, m, 0.1f, points, indices);
        mesh.add(points, indices, 6);
        const Built b(mesh);
        const CvrVgTree& t = b.r.trees[0];
        const CvrVgCluster* k = b.r.clusters + t.cluster_offset;
        const CvrVgNode* nodes = b.r.nodes + t.node_offset;
        const Chunk c = read(mesh, mesh.chunks[0]);
        std::vector<uint32_t> groups;                                  // that may do: the others never will
        std::vector<int> part(t.cluster_count, -1), maker(t.cluster_count, -1);
        for (uint32_t i = 0; i < t.node_count; ++i) {
            if (!(nodes[i].count & CVR_VG_GROUP) || nodes[i].error >= CVR_VG_NEVER) continue;
            for (uint32_t j = 0; j < (nodes[i].count & ~CVR_VG_GROUP); ++j) part[b.r.members[t.member_offset + nodes[i].first + j]] = int(groups.size());
            for (uint32_t q = t.own_count; q < t.cluster_count; ++q)
                if (k[q].finer_error == nodes[i].error && !std::memcmp(k[q].finer_center, nodes[i].center, 12)) maker[q] = int(groups.size());
            groups.push_back(i);
        }
        CHECK(groups.size() >= 3 && groups.size() <= 14, "%zu groups are not a small tree", groups.size());
        std::map<int, std::vector<int>> parts_of;   // a group's clusters go into several others: they depend on it together
        for (uint32_t q = t.own_count; q < t.cluster_count; ++q)
            if (maker[q] >= 0) parts_of[maker[q]].push_back(part[q]);
        for (auto& [g, p] : parts_of) std::sort(p.begin(), p.end()), shared += std::unique(p.begin(), p.end()) - p.begin() > 1;
        const auto volume = [&](const uint16_t* q, uint32_t count) {
            double sum = 0;
            for (uint32_t e = 0; e < count; e += 3) {
                const Point &A = c.points[q[e]], &B = c.points[q[e + 1]], &C = c.points[q[e + 2]];
                sum += double(A[0]) * (double(B[1]) * C[2] - double(B[2]) * C[1]) + double(A[1]) * (double(B[2]) * C[0] - double(B[0]) * C[2]) + double(A[2]) * (double(B[0]) * C[1] - double(B[1]) * C[0]);
            }
            return sum;
        };
        const double all = volume(c.indices.data(), uint32_t(c.indices.size()));
        std::vector<uint8_t> selected(t.cluster_count);
        for (uint32_t will = 0; will < 1u << groups.size(); ++will) {
            const auto good = [&](int g) { return g >= 0 && (will >> g & 1); };
            bool allowed = true;
            for (uint32_t q = 0; q < t.cluster_count; ++q) {
                selected[q] = !good(part[q]) && (maker[q] < 0 || good(maker[q]));
                allowed = allowed && !(good(part[q]) && maker[q] >= 0 && !good(maker[q]));
            }
            const Whole w = check(b.r, 0, c, selected);
            // (the whole of it twice, once fine and once coarse, has no edge in common: that is told by what it holds)
            double holds = 0;
            for (uint32_t q = 0; q < t.cluster_count; ++q)
                if (selected[q]) holds += volume(b.r.indices + t.index_offset + k[q].first_index, k[q].index_count);
            const bool is = w.cracks == 0 && w.doubles == 0 && w.triangles != 0 && std::fabs(holds / all - 1) < 0.5;
            if (allowed) ++whole, whole_found += is;
            else ++broken, broken_found += !is;
        }
    }
    std::printf("small trees, every cut: %zu of %zu that are allowed are whole, %zu of %zu others have a hole or something twice; %zu groups' clusters went on into several\n", whole_found, whole, broken_found, broken, shared);
    CHECK(whole > 8 && whole_found == whole, "a cut that is allowed is not whole");
    CHECK(broken > 8 && broken_found == broken, "a cut that is not allowed went unnoticed");
}

int raw(const char* folder) {
    std::mt19937 random(2);
    Sums sums;
    std::map<uint32_t, size_t> statuses;
    std::map<uint32_t, std::array<uint64_t, 2>> sizes;       // chunks and triangles by the number of rows (powers of two)
    std::map<std::string, uint64_t> excluded;
    double milliseconds = 0;
    uint64_t bytes = 0, source = 0;
    for (const auto& entry : std::filesystem::directory_iterator(folder)) {
        std::ifstream in(entry.path(), std::ios::binary);
        char magic[8];
        uint32_t count = 0, size = 0;
        in.read(magic, 8).read(reinterpret_cast<char*>(&count), 4).read(reinterpret_cast<char*>(&size), 4);
        if (!in || std::memcmp(magic, "CVRVGRAW", 8) || size != sizeof(CvrVgLodChunk)) continue;
        Mesh m;
        m.chunks.resize(count);
        in.read(reinterpret_cast<char*>(m.chunks.data()), std::streamsize(size) * count);
        m.bytes.assign((std::istreambuf_iterator<char>(in)), {});
        const Built b(m);
        milliseconds += b.r.milliseconds;
        bytes += b.r.node_count * sizeof(CvrVgNode) + b.r.cluster_count * sizeof(CvrVgCluster) + b.r.member_count * 4ull + b.r.index_count * 2ull;
        for (uint32_t i = 0; i < count; ++i) {
            if (!m.chunks[i].wanted) continue;
            const CvrVgTree& t = b.r.trees[i];
            ++statuses[t.status];
            if (t.status != 1) excluded[t.status == 3 ? "skinned, cloth, trees or unread" : m.chunks[i].two_sided ? "both windings" : m.chunks[i].index_count <= 124 * 3 ? "one row" : "other"] += m.chunks[i].index_count / 3;
            source += m.chunks[i].index_count / 3;
            const uint32_t rows = t.status == 1 ? t.own_count : 0;
            uint32_t key = 0;
            while (rows >> key) ++key;
            ++sizes[key][0], sizes[key][1] += m.chunks[i].index_count / 3;
            if (t.status == 1) check_tree(b.r, i, read(m, m.chunks[i]), random, sums, entry.path().filename().string() + " " + std::to_string(i)), check_pages(m, b, i);
        }
    }
    report(folder, sums);
    std::printf("  %.0f ms, %.1f MB for %llu triangles; statuses", milliseconds, double(bytes) / 1048576, static_cast<unsigned long long>(source));
    for (const auto& [k, n] : statuses) std::printf(" %u: %zu", k, n);
    std::puts("");
    for (const auto& [k, n] : excluded) std::printf("  no tree: %s: %llu triangles\n", k.c_str(), static_cast<unsigned long long>(n));
    for (const auto& [k, n] : sizes) std::printf("  %5u.. rows: %llu chunks, %llu triangles\n", k ? 1u << (k - 1) : 0, static_cast<unsigned long long>(n[0]), static_cast<unsigned long long>(n[1]));
    return 0;
}

// A tree as the GPU gets it, for the shader's tests (rust/crates/cvr-render/src/virtual_geometry/groups): five numbers of
// 32 bits -- nodes, roots, clusters, members, indices -- the four lists, and the points.
int write_tree(const char* path) {
    Mesh m;
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    torus(80, 40, 0.12f, points, indices);
    // (its rows of triangles in squares of 8 by 8: long strips have spheres as large as the torus)
    std::vector<uint16_t> squares;
    for (int j = 0; j < 40; j += 8)
        for (int i = 0; i < 80; i += 8)
            for (int k = 0; k < 8; ++k) squares.insert(squares.end(), indices.begin() + ((j + k) * 80 + i) * 6, indices.begin() + ((j + k) * 80 + i + 8) * 6);
    indices = squares;
    m.add(points, indices, 6);
    const Built b(m);
    const CvrVgTree& t = b.r.trees[0];
    std::ofstream out(path, std::ios::binary);
    const uint32_t head[5] = {t.node_count, t.root_count, t.cluster_count, t.member_count, t.index_count};
    out.write(reinterpret_cast<const char*>(head), sizeof(head));
    out.write(reinterpret_cast<const char*>(b.r.nodes), std::streamsize(t.node_count * sizeof(CvrVgNode)));
    out.write(reinterpret_cast<const char*>(b.r.clusters), std::streamsize(t.cluster_count * sizeof(CvrVgCluster)));
    out.write(reinterpret_cast<const char*>(b.r.members), std::streamsize(t.member_count * 4));
    out.write(reinterpret_cast<const char*>(b.r.indices), std::streamsize(t.index_count * 2));
    // (for the tests alone: the points, at a whole word)
    if (t.index_count & 1) out.write("\0", 2);
    // as the vertex shader gets them
    for (size_t i = 0; i < points.size(); ++i) {
        std::array<int16_t, 4> q;
        std::memcpy(q.data(), m.bytes.data() + m.chunks[0].stream_offset[0] + 8 * i, 8);
        for (int a = 0; a < 3; ++a) points[i][a] = float(q[a]) / 32767.0f * 6;
    }
    out.write(reinterpret_cast<const char*>(points.data()), std::streamsize(points.size() * sizeof(Point)));
    std::printf("%s: %u nodes, %u roots, %u clusters (%u rows), %u indices\n", path, head[0], head[1], head[2], t.own_count, head[4]);
    return out ? 0 : 1;
}

}  // namespace

int main(int argc, char** argv) {
    if (argc > 2 && !std::strcmp(argv[1], "--write")) return write_tree(argv[2]);
    if (argc > 1) raw(argv[1]);
    else made_up(), every_cut_of_a_small_tree(), a_texture_counts();
    CHECK(paged.trees > 0 && paged.found == paged.trees, "a changed vertex is not found: %zu of %zu", paged.found, paged.trees);
    std::printf("  %zu trees in %zu pages (%zu within one): %.1f MB, %.1f %% of it clusters\n", paged.trees, paged.pages, paged.small, double(paged.bytes) / 1048576, 100.0 * double(paged.used) / double(paged.bytes));
    std::printf(failures ? "%zu FAILED\n" : "all tree tests passed\n", failures);
    return failures ? 1 : 0;
}
