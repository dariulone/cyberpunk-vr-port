#include "vg_hierarchy.h"

#include "vg_chunk.hpp"

#include <memory>

namespace {
using namespace vg_chunk;

constexpr uint32_t kClusterVertices = 64;
constexpr uint32_t kClusterTriangles = 124;
constexpr uint32_t kGroupClusters = 8;       // of a group, about: a third more at most
constexpr uint32_t kNodeChildren = 8;
constexpr float kReduction = 0.5f;           // of a group's triangles are to be left
constexpr float kStuck = 0.85f;              // more than this left: the group stays as it is
constexpr float kLoosest = 1 / 3.0f;         // of the chunk's extent: a coarser cluster is of no use
constexpr uint32_t kMinClusters = 2;

struct Sphere {
    float c[3] = {0, 0, 0}, r = 0;
};
struct Cluster {
    std::vector<uint32_t> indices;
    Sphere own, finer;               // `finer`: of the group it was made of; of a row of the chunk's own list, its own
    float finer_error = -1;
    uint32_t first_index = 0;
    int8_t cone[4] = {0, 0, 0, 127};
    int made_of = -1;                // the group
};
struct Group {
    Sphere sphere;
    float error = CVR_VG_NEVER;
    uint32_t level = 0;
    std::vector<uint32_t> clusters;
};
struct Result {
    std::vector<CvrVgTree> trees;
    std::vector<CvrVgNode> nodes;
    std::vector<CvrVgCluster> clusters;
    std::vector<uint32_t> members;
    std::vector<uint16_t> indices;
    std::vector<CvrVgPlace> places;
    std::vector<uint8_t> pages;
};

// Rounding must not leave a vertex outside of its sphere.
float grown(float r, const float* c) { return r * 1.0001f + 1e-6f * (std::fabs(c[0]) + std::fabs(c[1]) + std::fabs(c[2])); }

Sphere around(const std::vector<Sphere>& spheres) {
    if (spheres.size() == 1) return spheres[0];
    const meshopt_Bounds b = meshopt_computeSphereBounds(spheres[0].c, spheres.size(), sizeof(Sphere), &spheres[0].r, sizeof(Sphere));
    Sphere s;
    std::memcpy(s.c, b.center, 12);
    // (theirs is right to its own rounding; this one has to hold every one of them)
    for (const Sphere& o : spheres) {
        const float d = std::sqrt((o.c[0] - s.c[0]) * (o.c[0] - s.c[0]) + (o.c[1] - s.c[1]) * (o.c[1] - s.c[1]) + (o.c[2] - s.c[2]) * (o.c[2] - s.c[2]));
        s.r = std::max(s.r, d + o.r);
    }
    s.r = grown(s.r, s.c);
    return s;
}

void bound(Cluster& c, const std::vector<float>& positions) {
    const meshopt_Bounds b = meshopt_computeClusterBounds(c.indices.data(), c.indices.size(), positions.data(), positions.size() / 3, 12);
    std::memcpy(c.own.c, b.center, 12);
    c.own.r = 0;
    for (uint32_t i : c.indices) {
        const float* p = &positions[size_t(i) * 3];
        c.own.r = std::max(c.own.r, std::sqrt((p[0] - b.center[0]) * (p[0] - b.center[0]) + (p[1] - b.center[1]) * (p[1] - b.center[1]) + (p[2] - b.center[2]) * (p[2] - b.center[2])));
    }
    c.own.r = grown(c.own.r, c.own.c);
    for (int a = 0; a < 3; ++a) c.cone[a] = b.cone_axis_s8[a];
    c.cone[3] = b.cone_cutoff_s8;
}

// The chunk's own list cut into rows, in its own order: drawn all, they are what the engine draws, tie for tie.
std::vector<Cluster> rows(const std::vector<uint32_t>& indices, const std::vector<float>& positions, uint32_t vertices) {
    std::vector<Cluster> out;
    std::vector<uint32_t> last(vertices, 0);
    uint32_t used = 0, begin = 0;
    const auto close = [&](uint32_t end) {
        Cluster c;
        c.first_index = begin;
        c.indices.assign(indices.begin() + begin, indices.begin() + end);
        bound(c, positions);
        c.finer = c.own;
        out.push_back(std::move(c));
        begin = end, used = 0;
    };
    for (uint32_t t = 0; t < indices.size(); t += 3) {
        const uint32_t mark = uint32_t(out.size()) + 1;
        uint32_t fresh = 0;
        for (int k = 0; k < 3; ++k) {
            bool twice = false;
            for (int j = 0; j < k; ++j) twice = twice || indices[t + j] == indices[t + k];
            fresh += !twice && last[indices[t + k]] != mark;
        }
        if (used + fresh > kClusterVertices || (t - begin) / 3 == kClusterTriangles) {
            close(t);
            fresh = 0;
            for (int k = 0; k < 3; ++k) {
                bool twice = false;
                for (int j = 0; j < k; ++j) twice = twice || indices[t + j] == indices[t + k];
                fresh += !twice;
            }
        }
        for (int k = 0; k < 3; ++k) last[indices[t + k]] = uint32_t(out.size()) + 1;
        used += fresh;
    }
    if (begin < indices.size()) close(uint32_t(indices.size()));
    return out;
}

std::vector<Cluster> clusters_of(const std::vector<uint32_t>& indices, const std::vector<float>& positions, uint32_t vertices) {
    const size_t bound_count = meshopt_buildMeshletsBound(indices.size(), kClusterVertices, kClusterTriangles / 3);
    std::vector<meshopt_Meshlet> lets(bound_count);
    std::vector<unsigned int> local(indices.size());
    std::vector<unsigned char> corners(indices.size());
    lets.resize(meshopt_buildMeshletsFlex(lets.data(), local.data(), corners.data(), indices.data(), indices.size(), positions.data(), vertices, 12, kClusterVertices,
                                          kClusterTriangles / 3, kClusterTriangles, 0.0f, 2.0f));
    std::vector<Cluster> out;
    for (const meshopt_Meshlet& m : lets) {
        Cluster c;
        for (size_t i = 0; i < size_t(m.triangle_count) * 3; ++i) c.indices.push_back(local[m.vertex_offset + corners[m.triangle_offset + i]]);
        meshopt_optimizeVertexCache(c.indices.data(), c.indices.data(), c.indices.size(), vertices);
        bound(c, positions);
        out.push_back(std::move(c));
    }
    return out;
}

struct Tree {
    std::vector<Cluster> clusters;
    std::vector<Group> groups;
    uint32_t own = 0, levels = 0, own_indices = 0;
};

Tree make(const Decoded& d, const std::vector<uint32_t>& source, std::vector<uint8_t> locks, const Attributes& attributes, const std::array<float, kMaxAttributes>& weights, float extent) {
    Tree tree;
    tree.clusters = rows(source, d.positions, d.vertices);
    tree.own = uint32_t(tree.clusters.size());
    tree.own_indices = uint32_t(source.size());
    std::vector<uint8_t> stays(d.vertices, 0);
    std::vector<uint32_t> open(tree.own);
    for (uint32_t i = 0; i < tree.own; ++i) open[i] = i;
    while (!open.empty()) {
        // clusters that touch, about kGroupClusters together
        std::vector<uint32_t> part(open.size(), 0);
        size_t parts = 1;
        if (open.size() > kGroupClusters) {
            std::vector<uint32_t> all, counts;
            for (uint32_t c : open) {
                for (uint32_t i : tree.clusters[c].indices) all.push_back(d.weld[i]);
                counts.push_back(uint32_t(tree.clusters[c].indices.size()));
            }
            parts = meshopt_partitionClusters(part.data(), all.data(), all.size(), counts.data(), counts.size(), d.positions.data(), d.vertices, 12, kGroupClusters);
        }
        std::vector<Group> made(parts);
        for (size_t i = 0; i < open.size(); ++i) made[part[i]].clusters.push_back(open[i]);
        // what two groups share stays where it is
        constexpr uint32_t kNobody = ~0u, kShared = ~1u;
        std::vector<uint32_t> owner(d.vertices, kNobody);
        for (uint32_t g = 0; g < parts; ++g)
            for (uint32_t c : made[g].clusters)
                for (uint32_t i : tree.clusters[c].indices) {
                    uint32_t& o = owner[d.weld[i]];
                    o = o == kNobody || o == g ? g : kShared;
                }
        std::vector<uint8_t> held = locks;
        for (uint32_t v = 0; v < d.vertices; ++v)
            if (owner[d.weld[v]] == kShared) held[v] = meshopt_SimplifyVertex_Lock;

        std::vector<uint32_t> next;
        for (Group& g : made) {
            g.level = tree.levels;
            const uint32_t number = uint32_t(tree.groups.size());
            std::vector<Sphere> spheres;
            std::vector<uint32_t> merged;
            float finer = 0;
            for (uint32_t c : g.clusters) {
                const Cluster& k = tree.clusters[c];
                spheres.push_back(k.finer);
                merged.insert(merged.end(), k.indices.begin(), k.indices.end());
                finer = std::max(finer, k.finer_error);
            }
            g.sphere = around(spheres);

            std::vector<uint32_t> coarse(merged.size());
            bool closed = false;
            if (open.size() > 1 && tree.levels + 1 < CVR_VG_TREE_ROOTS) {
                const size_t target = size_t(float(merged.size() / 3) * kReduction) * 3;
                // Seams and hard edges hold many a group together: only where they do, collapses across them are allowed. (What
                // that does to the light and to the textures is in the deviation measured below.)
                for (unsigned int options : {unsigned(meshopt_SimplifySparse), unsigned(meshopt_SimplifySparse | meshopt_SimplifyPermissive)}) {
                    coarse.resize(merged.size());
                    coarse.resize(meshopt_simplifyWithAttributes(coarse.data(), merged.data(), merged.size(), d.positions.data(), d.vertices, 12, attributes.values.data(),
                                                                 sizeof(float) * kMaxAttributes, weights.data(), attributes.used, held.data(), target, kLoosest, options, nullptr));
                    closed = coarse.size() >= 3 && float(coarse.size()) <= float(merged.size()) * kStuck && outline_kept(merged, coarse.data(), coarse.size(), d.weld, d.border);
                    if (closed) break;
                }
                if (closed) {
                    // How far it is from what it is made of, measured both ways, and how far that is from the source: together
                    // no less than from the source itself.
                    const float measured = finer + deviation(Source(merged, d.positions, attributes), coarse.data(), coarse.size(), extent * kLoosest);
                    if (std::isfinite(measured) && measured <= extent * kLoosest) {
                        // (and by more than what rounding does to either: who is asked whether one will do gets the same
                        // answer for the other)
                        g.error = std::max(measured, finer * 1.0001f);
                        for (Cluster& c : clusters_of(coarse, d.positions, d.vertices)) {
                            c.finer = g.sphere, c.finer_error = g.error, c.made_of = int(number);
                            next.push_back(uint32_t(tree.clusters.size()));
                            tree.clusters.push_back(std::move(c));
                        }
                    }
                }
            }
            // Nothing coarser will stand in for it: whoever lies beside it keeps to its outline from now on, at every level.
            if (g.error >= CVR_VG_NEVER)
                for (uint32_t i : merged) stays[d.weld[i]] = 1;
            tree.groups.push_back(std::move(g));
        }
        for (uint32_t v = 0; v < d.vertices; ++v)
            if (stays[d.weld[v]]) locks[v] = meshopt_SimplifyVertex_Lock;
        ++tree.levels;
        open.swap(next);
    }
    return tree;
}

// One tree of nodes a level of detail over its groups: a level nobody needs any more is left at its root.
void write(const Tree& tree, const std::vector<uint32_t>& source, CvrVgTree& out, Result& result) {
    out.node_offset = uint32_t(result.nodes.size());
    out.cluster_offset = uint32_t(result.clusters.size());
    out.member_offset = uint32_t(result.members.size());
    out.index_offset = uint32_t(result.indices.size());
    for (uint32_t i : source) result.indices.push_back(uint16_t(i));
    out.root_count = tree.levels;
    out.own_count = tree.own;
    for (const Cluster& c : tree.clusters) {
        CvrVgCluster k{};
        std::memcpy(k.center, c.own.c, 12), k.radius = c.own.r;
        std::memcpy(k.finer_center, c.finer.c, 12), k.finer_radius = c.finer.r;
        k.finer_error = c.finer_error;
        k.index_count = uint32_t(c.indices.size());
        std::memcpy(k.cone, c.cone, 4);
        if (c.made_of < 0) {
            k.first_index = c.first_index;
        } else {
            k.first_index = uint32_t(result.indices.size()) - out.index_offset;
            for (uint32_t i : c.indices) result.indices.push_back(uint16_t(i));
        }
        result.clusters.push_back(k);
    }
    std::vector<CvrVgNode> nodes(tree.levels);
    const auto over = [](const CvrVgNode* children, size_t count) {
        std::vector<Sphere> spheres(count);
        CvrVgNode n{};
        for (size_t i = 0; i < count; ++i) {
            std::memcpy(spheres[i].c, children[i].center, 12), spheres[i].r = children[i].radius;
            n.error = std::max(n.error, children[i].error);
        }
        const Sphere s = around(spheres);
        std::memcpy(n.center, s.c, 12), n.radius = s.r;
        return n;
    };
    for (uint32_t level = 0; level < tree.levels; ++level) {
        std::vector<CvrVgNode> row;
        for (const Group& g : tree.groups) {
            if (g.level != level) continue;
            CvrVgNode n{};
            std::memcpy(n.center, g.sphere.c, 12), n.radius = g.sphere.r;
            n.error = g.error;
            n.first = uint32_t(result.members.size()) - out.member_offset;
            n.count = uint32_t(g.clusters.size()) | CVR_VG_GROUP;
            result.members.insert(result.members.end(), g.clusters.begin(), g.clusters.end());
            row.push_back(n);
        }
        while (row.size() > 1) {
            std::vector<unsigned int> order(row.size());
            meshopt_spatialClusterPoints(order.data(), row[0].center, row.size(), sizeof(CvrVgNode), kNodeChildren);
            const size_t at = nodes.size();
            for (unsigned int i : order) nodes.push_back(row[i]);
            const size_t count = row.size();
            row.clear();
            for (size_t i = 0; i < count; i += kNodeChildren) {
                const size_t n = std::min<size_t>(kNodeChildren, count - i);
                CvrVgNode parent = over(&nodes[at + i], n);
                parent.first = uint32_t(at + i);
                parent.count = uint32_t(n);
                row.push_back(parent);
            }
        }
        nodes[level] = row[0];
    }
    result.nodes.insert(result.nodes.end(), nodes.begin(), nodes.end());
    out.node_count = uint32_t(result.nodes.size()) - out.node_offset;
    out.cluster_count = uint32_t(result.clusters.size()) - out.cluster_offset;
    out.member_count = uint32_t(result.members.size()) - out.member_offset;
    out.index_count = uint32_t(result.indices.size()) - out.index_offset;
}

// The tree's clusters with their vertices, whole ones into every page: the coarsest first, and what is taken apart together
// side by side. False: a stream is not where it is said to be; the tree has no pages then.
bool put_in_pages(const uint8_t* buffer, uint64_t bytes, const Tree& tree, uint32_t vertices, const CvrVgStreams& s, CvrVgTree& out, Result& result) {
    uint64_t size = 0;
    for (int i = 0; i < 4; ++i) {
        if (s.stride[i] % 4 != 0 || s.offset[i] % 4 != 0 || (s.stride[i] && uint64_t(s.offset[i]) + uint64_t(s.stride[i]) * vertices > bytes)) return false;
        size += s.stride[i];
    }
    if (size == 0 || size > CVR_VG_PAGE) return false;
    std::vector<uint32_t> order;
    for (uint32_t level = tree.levels; level-- > 0;)
        for (const Group& g : tree.groups)
            if (g.level == level) order.insert(order.end(), g.clusters.begin(), g.clusters.end());
    if (order.size() != tree.clusters.size()) return false;
    std::vector<uint8_t> data;
    std::vector<CvrVgPlace> places(order.size());
    std::vector<uint32_t> number(vertices, 0), mark(vertices, ~0u), used;
    for (int way = 0; way < 2; ++way) {
        // (without a gap at the pages' ends first: it may all fit into one)
        data.clear();
        uint64_t at = 0;
        std::fill(mark.begin(), mark.end(), ~0u);
        for (uint32_t k : order) {
            const Cluster& c = tree.clusters[k];
            used.clear();
            for (uint32_t i : c.indices)
                if (mark[i] != k) mark[i] = k, number[i] = uint32_t(used.size()), used.push_back(i);
            const uint64_t need = uint64_t(used.size()) * size + (c.indices.size() + 3) / 4 * 4;
            if (used.size() > 256 || need == 0 || need > CVR_VG_PAGE) return false;
            const auto aligned = [&](uint64_t a) { return (a + size - 1) / size * size; };
            at = aligned(at);
            if (way == 1 && at / CVR_VG_PAGE != (at + need - 1) / CVR_VG_PAGE) {
                at = aligned((at / CVR_VG_PAGE + 1) * CVR_VG_PAGE);
                if (at / CVR_VG_PAGE != (at + need - 1) / CVR_VG_PAGE) return false;
            }
            if (at + need > (1u << 30)) return false;
            places[k] = {uint32_t(at), uint32_t(used.size())};
            data.resize(size_t(at + need), 0);
            uint8_t* to = data.data() + at;
            for (uint32_t v : used)
                for (int i = 0; i < 4; ++i) {
                    if (!s.stride[i]) continue;
                    std::memcpy(to, buffer + s.offset[i] + size_t(v) * s.stride[i], s.stride[i]);
                    to += s.stride[i];
                }
            for (uint32_t i : c.indices) *to++ = uint8_t(number[i]);
            at += need;
        }
        if (data.size() <= CVR_VG_PAGE) break;
    }
    const uint64_t source_bytes = uint64_t(vertices) * size + uint64_t(tree.own_indices) * 2;
    out.page_offset = result.pages.size();
    out.page_bytes = uint32_t(data.size());
    out.vertex_bytes = uint32_t(size);
    out.source_bytes = uint32_t(std::min<uint64_t>(source_bytes, UINT32_MAX));
    result.pages.insert(result.pages.end(), data.begin(), data.end());
    std::copy(places.begin(), places.end(), result.places.begin() + out.cluster_offset);
    return true;
}

void build_chunk(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, const Decoded& d, const std::vector<uint8_t>& locks, const CvrVgStreams* streams, CvrVgTree& out, Result& result) {
    for (int a = 0; a < 3; ++a) out.bounds_min[a] = std::numeric_limits<float>::max(), out.bounds_max[a] = -std::numeric_limits<float>::max();
    for (uint32_t i : d.indices)
        for (int a = 0; a < 3; ++a) {
            out.bounds_min[a] = std::min(out.bounds_min[a], d.positions[size_t(i) * 3 + a]);
            out.bounds_max[a] = std::max(out.bounds_max[a], d.positions[size_t(i) * 3 + a]);
        }
    float extent = 0;
    for (int a = 0; a < 3; ++a) extent = std::max(extent, out.bounds_max[a] - out.bounds_min[a]);
    out.triangles = c.index_count / 3;
    out.status = 2;
    // skinned, garments, trees: their vertices are not where the mesh has them; vehicles: some of their shaders ask for a
    // vertex' number, which is another one in a page
    if (find_element(c, kSkinIndices, 0).found || (c.vertex_factory >= 5 && c.vertex_factory <= 7) || (c.vertex_factory >= 22 && c.vertex_factory <= 24)) {
        out.status = 3;
        return;
    }
    if (d.indices.size() / 3 >= CVR_VG_TREE_CLUSTERS * 60) return;    // (more than the GPU's walk has room for)
    // (a list with both windings one after another would have to be cut twice)
    if (!std::isfinite(extent) || !(extent > 0.0f) || c.two_sided || reversed_halves(d.indices)) return;
    std::array<float, kMaxAttributes> weights{};
    const Attributes attributes = read_attributes(buffer, bytes, c, d, d.indices, extent, weights);
    Tree tree = make(d, d.indices, locks, attributes, weights, extent);
    if (tree.own < kMinClusters || tree.clusters.size() > CVR_VG_TREE_CLUSTERS || tree.levels == 0 || tree.levels > CVR_VG_TREE_ROOTS) return;
    write(tree, d.indices, out, result);
    result.places.resize(result.clusters.size());
    if (streams) put_in_pages(buffer, bytes, tree, d.vertices, *streams, out, result);
    out.status = 1;
}

}  // namespace

extern "C" int cvr_vg_tree_build(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, const CvrVgStreams* streams, CvrVgTreeResult* out) {
    if (!buffer || !chunks || !out || chunk_count == 0) return 0;
    try {
        const auto begin = std::chrono::steady_clock::now();
        auto result = std::make_unique<Result>();
        result->trees.resize(chunk_count);
        std::vector<Decoded> decoded(chunk_count);
        uint32_t wanted_mask = 0;
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (chunks[i].wanted) wanted_mask |= chunks[i].lod_mask;
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (chunks[i].wanted || (chunks[i].lod_mask & wanted_mask)) decoded[i] = decode(buffer, bytes, chunks[i]);
        for (uint32_t i = 0; i < chunk_count; ++i) {
            if (!chunks[i].wanted) continue;
            if (!decoded[i].valid || chunks[i].replaces) {
                result->trees[i].status = 3;
                continue;
            }
            build_chunk(buffer, bytes, chunks[i], decoded[i], border_locks(buffer, bytes, chunks, decoded, i), streams ? &streams[i] : nullptr, result->trees[i], *result);
        }
        *out = CvrVgTreeResult{};
        out->trees = result->trees.data();
        out->nodes = result->nodes.data();
        out->clusters = result->clusters.data();
        out->members = result->members.data();
        out->indices = result->indices.data();
        out->tree_count = chunk_count;
        out->node_count = uint32_t(result->nodes.size());
        out->cluster_count = uint32_t(result->clusters.size());
        out->member_count = uint32_t(result->members.size());
        out->index_count = uint32_t(result->indices.size());
        out->places = result->places.data();
        out->pages = result->pages.data();
        out->page_bytes = result->pages.size();
        out->milliseconds = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - begin).count();
        out->handle = result.release();
        return 1;
    } catch (...) {
        return 0;
    }
}

extern "C" void cvr_vg_tree_free(void* handle) { delete static_cast<Result*>(handle); }

extern "C" uint32_t cvr_vg_tree_cut(const CvrVgTreeResult* result, uint32_t tree, const CvrVgView* view, uint8_t* selected, uint32_t* visited) {
    if (!result || !result->trees || !view || !selected || tree >= result->tree_count) return 0;
    try {
        const CvrVgTree& t = result->trees[tree];
        if (t.status != 1 || t.root_count == 0 || t.cluster_count == 0) return 0;
        const CvrVgNode* nodes = result->nodes + t.node_offset;
        const CvrVgCluster* clusters = result->clusters + t.cluster_offset;
        const auto over = [&](const float* c, float r, float error) {
            if (error < 0 || error >= CVR_VG_NEVER) return error >= 0;
            if (view->scale == 0) return error > view->allowed;
            const float d[3] = {c[0] - view->eye[0], c[1] - view->eye[1], c[2] - view->eye[2]};
            const float distance = std::max(std::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) - r, view->near_plane);
            return error * view->scale > view->allowed * distance;
        };
        std::fill(selected, selected + t.cluster_count, uint8_t(0));
        std::vector<uint32_t> stack;
        for (uint32_t i = 0; i < t.root_count; ++i) stack.push_back(i);
        uint32_t triangles = 0;
        if (visited) *visited = 0;
        while (!stack.empty()) {
            const CvrVgNode n = nodes[stack.back()];
            stack.pop_back();
            if (visited) ++*visited;
            if (!over(n.center, n.radius, n.error)) continue;
            const uint32_t count = n.count & ~CVR_VG_GROUP;
            for (uint32_t i = 0; i < count; ++i) {
                if (!(n.count & CVR_VG_GROUP)) {
                    stack.push_back(n.first + i);
                    continue;
                }
                const uint32_t c = result->members[t.member_offset + n.first + i];
                if (over(clusters[c].finer_center, clusters[c].finer_radius, clusters[c].finer_error)) continue;
                selected[c] = 1;
                triangles += clusters[c].index_count / 3;
            }
        }
        return triangles;
    } catch (...) {
        return 0;
    }
}
