#include "vg_lod_chain.h"

#include "vg_chunk.hpp"

#include <memory>
#include <numeric>

namespace {
using namespace vg_chunk;

constexpr uint32_t kMinTriangles = 24;
constexpr uint32_t kMaxLevels = 13;
constexpr float kFinest = 1 / 4000.0f;     // of the chunk's extent: the first level's deviation
constexpr float kCoarsest = 1 / 3.0f;
constexpr float kErrorStep = 2.0f;
constexpr int kAttempts = 5;
struct Result {
    std::vector<CvrVgLodChain> chains;
    std::vector<CvrVgLodLevel> levels;
    std::vector<uint16_t> indices;
    std::vector<CvrVgLodJoint> joints;
};

// A list that stands in for a chunk's own draws some of its triangles, in one winding or the other. (Lists with room to
// spare end in empty triangles the engine may fill later: a chain of those would miss what comes.)
bool part_of(const std::vector<uint32_t>& list, const std::vector<uint32_t>& own) {
    auto key = [](const uint32_t* t) {
        std::array<uint32_t, 3> k = {t[0], t[1], t[2]};
        std::sort(k.begin(), k.end());
        return uint64_t(k[0]) << 32 | uint64_t(k[1]) << 16 | k[2];
    };
    std::unordered_set<uint64_t> triangles;
    triangles.reserve(own.size() / 3);
    for (size_t t = 0; t < own.size(); t += 3) triangles.insert(key(&own[t]));
    for (size_t t = 0; t < list.size(); t += 3) {
        if (list[t] == list[t + 1] || list[t] == list[t + 2] || list[t + 1] == list[t + 2]) return false;
        if (!triangles.count(key(&list[t]))) return false;
    }
    return true;
}

// The vectors a garment's vertices are pushed along, three numbers a vertex, in mesh units; empty for any other mesh and where
// there are none (or some that are no numbers).
std::vector<float> garment_vectors(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, uint32_t vertices) {
    if (c.vertex_factory != 5 && c.vertex_factory != 6) return {};
    const Element e = find_element(c, kExtraData, 0);
    const uint8_t* p = e.type == kFloat16x4 ? stream_data(buffer, bytes, c, vertices, e, 8) : nullptr;
    if (!p) return {};
    std::vector<float> out(size_t(vertices) * 3);
    for (uint32_t v = 0; v < vertices; ++v) {
        uint16_t raw[3];
        std::memcpy(raw, p + size_t(v) * c.stream_stride[e.stream], 6);
        for (int a = 0; a < 3; ++a)
            if (!std::isfinite(out[size_t(v) * 3 + a] = half_to_float(raw[a]))) return {};
    }
    return out;
}
// How far that may be.
std::vector<float> garment_push(const std::vector<float>& vectors) {
    std::vector<float> push(vectors.size() / 3);
    for (size_t v = 0; v < push.size(); ++v) {
        const float* x = &vectors[v * 3];
        push[v] = kGarmentPush * std::sqrt(x[0] * x[0] + x[1] * x[1] + x[2] * x[2]);
    }
    return push;
}

// Every joint's vertices in a sphere around the middle of their box, wherever they are pushed to.
// The error of a level is measured in the mesh's own pose; joints that bend pull the two surfaces further apart. In 1211
// looks at the levels in 450 poses the game drew, 42 were over it, the worst 2.85 times (docs/virtual-geometry-lod-chains-
// 20261222.md): what is claimed for a skinned chunk is as much more. (Measured, not proved: another pose may be worse.
// vg_lod_tool with the poses beside the meshes fails when one is.)
constexpr float kPosed = 3.0f;

void joint_spheres(const Skin& skin, const Decoded& d, const std::vector<float>& push, CvrVgLodChain& chain, Result& result) {
    if (skin.sets.empty()) return;
    struct Box { float lo[3], hi[3]; bool used = false; };
    std::vector<Box> boxes(256);
    std::vector<uint8_t> drawn(d.vertices, 0);
    for (uint32_t i : d.indices) drawn[i] = 1;
    auto each = [&](auto&& f) {
        for (uint32_t v = 0; v < d.vertices; ++v)
            if (drawn[v]) skin.each(v, [&](uint8_t joint, float) { f(joint, &d.positions[size_t(v) * 3], push.empty() ? 0.0f : push[v]); });
    };
    each([&](uint8_t joint, const float* p, float) {
        Box& b = boxes[joint];
        for (int a = 0; a < 3; ++a) {
            b.lo[a] = b.used ? std::min(b.lo[a], p[a]) : p[a];
            b.hi[a] = b.used ? std::max(b.hi[a], p[a]) : p[a];
        }
        b.used = true;
    });
    std::vector<float> radius(256, 0.0f);
    each([&](uint8_t joint, const float* p, float pushed) {
        const Box& b = boxes[joint];
        float sum = 0;
        for (int a = 0; a < 3; ++a) {
            const float delta = p[a] - 0.5f * (b.lo[a] + b.hi[a]);
            sum += delta * delta;
        }
        radius[joint] = std::max(radius[joint], std::sqrt(sum) + pushed);
    });
    chain.joint_offset = uint32_t(result.joints.size());
    for (uint32_t j = 0; j < 256; ++j)
        if (boxes[j].used) {
            CvrVgLodJoint out{j, {}, radius[j]};
            for (int a = 0; a < 3; ++a) out.center[a] = 0.5f * (boxes[j].lo[a] + boxes[j].hi[a]);
            result.joints.push_back(out);
        }
    chain.joint_count = uint32_t(result.joints.size()) - chain.joint_offset;
}

// What moves a vertex, as numbers that can be interpolated and compared: a triangle straight across a joint is flat as
// the mesh is stored and cuts the corner once it bends (a rail along a curve is a straight one with a joint for every
// tie). Every joint has one of kJointCodes numbers, another than the joints around it, where a vertex has the joint's
// weight; then the mean of its joints' places and of their squared distance from the middle. Returns how far a joint is
// from those it meets, on average.
float joint_codes(const Skin& skin, const std::vector<uint32_t>& source, const CvrVgLodJoint* joints, uint32_t count, uint32_t vertices, Attributes& attributes) {
    if (skin.sets.empty() || count < 2) return 0;
    using Set = std::array<uint64_t, 4>;
    const auto add = [](Set& s, uint32_t j) { s[j >> 6] |= uint64_t(1) << (j & 63); };
    const auto has = [](const Set& s, uint32_t j) { return (s[j >> 6] >> (j & 63) & 1) != 0; };
    std::vector<Set> meets(256, Set{}), near(256, Set{});
    for (size_t t = 0; t < source.size(); t += 3) {
        Set s{};
        for (int k = 0; k < 3; ++k) skin.each(source[t + k], [&](uint8_t j, float) { add(s, j); });
        for (uint32_t j = 0; j < 256; ++j)
            if (has(s, j))
                for (int w = 0; w < 4; ++w) meets[j][w] |= s[w];
    }
    float middle[3] = {0, 0, 0}, reach = 0;
    for (uint32_t i = 0; i < count; ++i)
        for (int a = 0; a < 3; ++a) middle[a] += joints[i].center[a] / float(count);
    std::vector<std::array<float, 4>> place(256, std::array<float, 4>{});
    std::vector<int> code(256, -1);
    for (uint32_t i = 0; i < count; ++i) {
        const uint32_t j = joints[i].joint;
        for (int a = 0; a < 3; ++a) place[j][a] = joints[i].center[a] - middle[a], place[j][3] += place[j][a] * place[j][a];
        float farthest = 0;
        for (uint32_t o = 0; o < count; ++o) {
            const uint32_t k = joints[o].joint;
            if (!has(meets[j], k)) continue;
            for (int w = 0; w < 4; ++w) near[j][w] |= meets[k][w];
            float sum = 0;
            for (int a = 0; a < 3; ++a) sum += (joints[i].center[a] - joints[o].center[a]) * (joints[i].center[a] - joints[o].center[a]);
            farthest = std::max(farthest, std::sqrt(sum));
        }
        reach += farthest / float(count);
    }
    for (uint32_t i = 0; i < count; ++i) {
        const uint32_t j = joints[i].joint;
        std::array<int, kJointCodes> taken{};
        for (uint32_t k = 0; k < 256; ++k)
            if (code[k] >= 0) taken[code[k]] += has(meets[j], k) ? 1000 : has(near[j], k) ? 10 : 0;
        code[j] = int(std::min_element(taken.begin(), taken.end()) - taken.begin());
        // the next joint starts from the next number: in a long row even those far apart differ
        if (i != 0 && taken[(code[joints[i - 1].joint] + 1) % kJointCodes] == taken[code[j]]) code[j] = (code[joints[i - 1].joint] + 1) % int(kJointCodes);
    }
    attributes.joints = int(attributes.used);
    attributes.used += kJointCodes + 4;
    for (uint32_t v = 0; v < vertices; ++v)
        skin.each(v, [&](uint8_t j, float w) {
            if (code[j] < 0) return;
            float* to = &attributes.values[size_t(v) * kMaxAttributes + attributes.joints];
            to[code[j]] += w;
            for (int a = 0; a < 4; ++a) to[kJointCodes + a] += w * place[j][a];
        });
    return reach;
}

// A list that may get other triangles later has no levels, but wherever they are, they are of the chunk's vertices: where all
// of those are, for a list nobody sees any of. (Of the 17906 triangles of one such list 228 had an area: it had room for more.)
void bound_chunk(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, const Decoded& list, const Decoded& own, CvrVgLodChain& chain, Result& result) {
    chain.status = 3;
    Decoded all = list.vertices > own.vertices ? list : own;
    all.indices.resize(all.vertices);
    std::iota(all.indices.begin(), all.indices.end(), 0u);
    const std::vector<float> vectors = garment_vectors(buffer, bytes, c, all.vertices);
    if ((c.vertex_factory == 5 || c.vertex_factory == 6) && vectors.empty()) return;    // pushed nobody knows where to
    const Skin skin(buffer, bytes, c, all.vertices);
    joint_spheres(skin, all, garment_push(vectors), chain, result);
    if (chain.joint_count == 0) return;
    for (int a = 0; a < 3; ++a) chain.bounds_min[a] = std::numeric_limits<float>::max(), chain.bounds_max[a] = -std::numeric_limits<float>::max();
    for (uint32_t v = 0; v < all.vertices; ++v)
        for (int a = 0; a < 3; ++a) {
            chain.bounds_min[a] = std::min(chain.bounds_min[a], all.positions[size_t(v) * 3 + a]);
            chain.bounds_max[a] = std::max(chain.bounds_max[a], all.positions[size_t(v) * 3 + a]);
        }
}

void build_chunk(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, const Decoded& d, const std::vector<uint8_t>& locks,
                 CvrVgLodChain& chain, Result& result) {
    for (int a = 0; a < 3; ++a) chain.bounds_min[a] = std::numeric_limits<float>::max(), chain.bounds_max[a] = -std::numeric_limits<float>::max();
    for (uint32_t i : d.indices)
        for (int a = 0; a < 3; ++a) {
            chain.bounds_min[a] = std::min(chain.bounds_min[a], d.positions[size_t(i) * 3 + a]);
            chain.bounds_max[a] = std::max(chain.bounds_max[a], d.positions[size_t(i) * 3 + a]);
        }
    float extent = 0;
    for (int a = 0; a < 3; ++a) extent = std::max(extent, chain.bounds_max[a] - chain.bounds_min[a]);
    chain.status = 2;
    const Skin skin(buffer, bytes, c, d.vertices);
    const std::vector<float> vectors = garment_vectors(buffer, bytes, c, d.vertices);
    joint_spheres(skin, d, garment_push(vectors), chain, result);
    if (!std::isfinite(extent) || !(extent * kFinest > 0.0f)) return;
    // a tree's shaders move every vertex by data of its own (vertex_shaders.py), no level would be drawn; nor would one of a
    // garment that is pushed along nobody knows what
    if (c.vertex_factory == 7 || ((c.vertex_factory == 5 || c.vertex_factory == 6) && vectors.empty())) return;

    chain.mirrored_half = reversed_halves(d.indices);
    if (c.two_sided && !chain.mirrored_half) {
        chain.status = 3;
        return;
    }
    std::vector<uint32_t> source = d.indices;
    if (chain.mirrored_half) source.resize(source.size() / 2);
    if (source.size() / 3 < kMinTriangles) return;

    std::array<float, kMaxAttributes> weights{};
    Attributes attributes = read_attributes(buffer, bytes, c, d, source, extent, weights);
    const size_t& used = attributes.used;
    const float reach = joint_codes(skin, source, result.joints.data() + chain.joint_offset, chain.joint_count, d.vertices, attributes);
    if (attributes.joints >= 0)
        for (size_t i = 0; i < kJointCodes; ++i) weights[attributes.joints + i] = kJointReach * reach / extent;
    if (!vectors.empty()) {
        attributes.push = int(attributes.used);
        attributes.used += 3;
        for (int a = 0; a < 3; ++a) weights[attributes.push + a] = kGarmentPush / extent;
        for (size_t v = 0; v < d.vertices; ++v) std::memcpy(&attributes.values[v * kMaxAttributes + attributes.push], &vectors[v * 3], 12);
    }

    const Source measured(source, d.positions, attributes);
    if (measured.drawn.empty()) return;
    const std::vector<uint8_t> border = chain.mirrored_half ? border_of(source, d.weld) : d.border;

    // One level for each allowed deviation. The simplifier's own error lets a few collapses go far past it; the vertices
    // they left behind are held in place and the level made again.
    chain.level_offset = uint32_t(result.levels.size());
    size_t previous = source.size();
    float error_floor = 0;
    std::vector<uint32_t> lod(source.size());
    std::vector<uint8_t> held(d.vertices), strays(d.vertices);
    for (float allowed = extent * kFinest; allowed > 0.0f && allowed < extent * kCoarsest && chain.level_count < kMaxLevels; allowed *= kErrorStep) {
        std::copy(locks.begin(), locks.end(), held.begin());
        std::fill(strays.begin(), strays.end(), uint8_t(0));
        size_t n = 0;
        float error = std::numeric_limits<float>::infinity();
        bool kept = false;
        for (int attempt = 0; attempt < kAttempts; ++attempt) {
            n = meshopt_simplifyWithAttributes(lod.data(), source.data(), source.size(), d.positions.data(), d.vertices, sizeof(float) * 3,
                                               attributes.values.data(), sizeof(float) * kMaxAttributes, weights.data(), used, held.data(), 3,
                                               allowed / extent, attempt == 0 ? meshopt_SimplifyPrune : 0, nullptr);
            if (n < 3) {
                n = 0;
                if (attempt == 0) continue;   // meshopt_SimplifyPrune removed everything; retry without it
                break;
            }
            if (n > previous * 85 / 100) break;
            const bool within = deviation(measured, lod.data(), n, allowed, &strays) <= allowed;
            error = deviation(measured, lod.data(), n, allowed * kErrorStep);
            kept = outline_kept(source, lod.data(), n, d.weld, border, &strays);
            if (kept && (within || error <= allowed * kErrorStep)) break;    // a few just past it: the level says how far
            // held with ever more of what is around them: one place left over would spoil the level. (Pruning small parts
            // away pays no heed to what is held: only the first attempt does it.)
            for (int ring = 0; ring < attempt; ++ring) {
                const std::vector<uint8_t> before = strays;
                for (size_t t = 0; t < source.size(); t += 3)
                    if (before[source[t]] | before[source[t + 1]] | before[source[t + 2]]) strays[source[t]] = strays[source[t + 1]] = strays[source[t + 2]] = 1;
            }
            for (uint32_t v = 0; v < d.vertices; ++v)
                if (strays[v]) held[v] = meshopt_SimplifyVertex_Lock;
        }
        if (n == 0) break;                                     // this level would remove the chunk
        if (n > previous * 85 / 100 || !(error <= allowed * kErrorStep) || !kept) continue;
        error = std::max(error, error_floor);
        meshopt_optimizeVertexCache(lod.data(), lod.data(), n, d.vertices);
        CvrVgLodLevel out{};
        out.first_index = uint32_t(result.indices.size());
        out.error = skin.sets.empty() ? error : error * kPosed;
        for (size_t i = 0; i < n; ++i) result.indices.push_back(uint16_t(lod[i]));
        if (chain.mirrored_half)
            for (size_t t = 0; t < n; t += 3)
                for (size_t i : {t, t + 2, t + 1}) result.indices.push_back(uint16_t(lod[i]));
        out.index_count = uint32_t(result.indices.size()) - out.first_index;
        result.levels.push_back(out);
        ++chain.level_count;
        previous = n;
        error_floor = error;
        if (n <= 12) break;
    }
    chain.status = chain.level_count ? 1 : 2;
}

}  // namespace

extern "C" int cvr_vg_lod_build(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, CvrVgLodResult* out) {
    if (!buffer || !chunks || !out || chunk_count == 0) return 0;
    try {
        const auto begin = std::chrono::steady_clock::now();
        auto result = std::make_unique<Result>();
        result->chains.resize(chunk_count);
        std::vector<Decoded> decoded(chunk_count);
        uint32_t wanted_mask = 0;
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (chunks[i].wanted) wanted_mask |= chunks[i].lod_mask;
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (chunks[i].wanted || (chunks[i].lod_mask & wanted_mask)) decoded[i] = decode(buffer, bytes, chunks[i]);
        for (uint32_t i = 0; i < chunk_count; ++i) {
            const uint32_t own = chunks[i].replaces - 1;
            if (!chunks[i].replaces || !decoded[i].valid) continue;
            const bool known = own < chunk_count && decoded[own].valid;
            if (known && part_of(decoded[i].indices, decoded[own].indices)) continue;
            if (known && chunks[i].wanted) bound_chunk(buffer, bytes, chunks[i], decoded[i], decoded[own], result->chains[i], *result);
            decoded[i].valid = false;
        }

        uint64_t triangles = 0;
        for (uint32_t i = 0; i < chunk_count; ++i) {
            const CvrVgLodChunk& c = chunks[i];
            if (!c.wanted) continue;
            CvrVgLodChain& chain = result->chains[i];
            if (!decoded[i].valid) {
                chain.status = 3;
                continue;
            }
            triangles += c.index_count / 3;
            const std::vector<uint8_t> locks = border_locks(buffer, bytes, chunks, decoded, i);
            build_chunk(buffer, bytes, c, decoded[i], locks, chain, *result);
        }
        *out = CvrVgLodResult{};
        out->chains = result->chains.data();
        out->levels = result->levels.data();
        out->indices = result->indices.data();
        out->joints = result->joints.data();
        out->chain_count = chunk_count;
        out->level_count = uint32_t(result->levels.size());
        out->index_count = uint32_t(result->indices.size());
        out->source_triangles = triangles;
        out->milliseconds = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - begin).count();
        out->handle = result.release();
        return 1;
    } catch (...) {
        return 0;
    }
}

extern "C" int cvr_vg_lod_errors(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, uint32_t chunk_count, float errors[8]) {
    if (!errors) return -1;
    std::fill(errors, errors + 8, 0.0f);
    if (!buffer || !chunks || chunk_count == 0) return -1;
    try {
        uint32_t mask = 0;
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (!chunks[i].replaces) mask |= chunks[i].lod_mask & 0xFF;
        if (!mask) return -1;
        int finest = 0;
        while (!(mask >> finest & 1)) ++finest;
        // a level is one surface, whatever it is cut into: its own points, 32 bits an index
        struct Level {
            bool valid = true;
            std::vector<uint32_t> indices;
            std::vector<float> positions;
        };
        std::vector<Decoded> decoded(chunk_count);
        for (uint32_t i = 0; i < chunk_count; ++i)
            if (!chunks[i].replaces && (chunks[i].lod_mask & 0xFF)) decoded[i] = decode(buffer, bytes, chunks[i]);
        const auto gather = [&](int l) {
            Level level;
            for (uint32_t i = 0; i < chunk_count; ++i) {
                if (chunks[i].replaces || !(chunks[i].lod_mask >> l & 1)) continue;
                const Decoded& d = decoded[i];
                if (!d.valid) return level.valid = false, level;
                const uint32_t first = uint32_t(level.positions.size() / 3);
                // (a list that has both sides is one surface twice)
                const size_t count = chunks[i].two_sided && reversed_halves(d.indices) ? d.indices.size() / 2 : d.indices.size();
                level.positions.insert(level.positions.end(), d.positions.begin(), d.positions.end());
                for (size_t k = 0; k < count; ++k) level.indices.push_back(first + d.indices[k]);
            }
            return level;
        };
        const Level own = gather(finest);
        if (!own.valid || own.indices.size() < 3) {
            for (int l = finest + 1; l < 8; ++l)
                if (mask >> l & 1) errors[l] = -1;
            return finest;
        }
        float low[3], high[3];
        for (int a = 0; a < 3; ++a) low[a] = std::numeric_limits<float>::max(), high[a] = -low[a];
        for (uint32_t i : own.indices)
            for (int a = 0; a < 3; ++a) low[a] = std::min(low[a], own.positions[size_t(i) * 3 + a]), high[a] = std::max(high[a], own.positions[size_t(i) * 3 + a]);
        const float radius = 0.5f * std::sqrt((high[0] - low[0]) * (high[0] - low[0]) + (high[1] - low[1]) * (high[1] - low[1]) + (high[2] - low[2]) * (high[2] - low[2]));
        if (!std::isfinite(radius) || !(radius > 0.0f)) {
            for (int l = finest + 1; l < 8; ++l)
                if (mask >> l & 1) errors[l] = -1;
            return finest;
        }
        const Surface surface(own.indices.data(), own.indices.size(), own.positions);
        const float useless = radius * 0.05f;
        // A triangle is looked at by its corners, and taken apart where they do not settle it: not when one triangle of the other
        // surface will do for all three (how far off a triangle's points are from ONE triangle is largest at a corner), not when
        // none of it can be a tenth farther off than what is known already, and not below an 80th of the radius.
        const auto farthest = [&](const Level& from, const Surface& to, float known) {
            if (from.indices.size() < 3) return known;
            if (to.empty()) return std::numeric_limits<float>::max();
            constexpr int kDeepest = 8;
            struct Corner { float at[3], off; uint32_t nearest; };
            struct Part { Corner c[3]; int depth; };
            const auto look = [&](Corner& c) {
                c.nearest = 0, c.off = to.distance(c.at, c.nearest);
                known = std::max(known, c.off);
            };
            const auto apart = [](const Corner& a, const Corner& b) {
                float sum = 0;
                for (int i = 0; i < 3; ++i) sum += (a.at[i] - b.at[i]) * (a.at[i] - b.at[i]);
                return std::sqrt(sum);
            };
            std::vector<Corner> corners(from.positions.size() / 3);
            std::vector<uint8_t> seen(corners.size(), 0);
            for (uint32_t i : from.indices) {
                if (seen[i]++) continue;
                std::memcpy(corners[i].at, &from.positions[size_t(i) * 3], 12);
                look(corners[i]);
                if (known > useless) return known;
            }
            std::vector<Part> parts;
            for (size_t t = 0; t + 2 < from.indices.size(); t += 3) {
                parts.push_back({{corners[from.indices[t]], corners[from.indices[t + 1]], corners[from.indices[t + 2]]}, 0});
                for (bool whole = true; !parts.empty(); whole = false) {
                    const Part p = parts.back();
                    parts.pop_back();
                    const float edge[3] = {apart(p.c[0], p.c[1]), apart(p.c[1], p.c[2]), apart(p.c[2], p.c[0])};
                    float most = std::numeric_limits<float>::max();
                    for (int k = 0; k < 3; ++k) {
                        float all = p.c[k].off;
                        for (int o = 1; o < 3; ++o) all = std::max(all, to.distance_to(p.c[k].nearest, p.c[(k + o) % 3].at));
                        most = std::min({most, all, p.c[k].off + std::max(edge[k], edge[(k + 2) % 3])});
                    }
                    if (most <= known * 1.1f + radius * 1e-3f || p.depth >= kDeepest || (!whole && std::max({edge[0], edge[1], edge[2]}) <= useless * 0.25f)) continue;
                    Corner middle[3];
                    for (int k = 0; k < 3; ++k) {
                        for (int a = 0; a < 3; ++a) middle[k].at[a] = 0.5f * (p.c[k].at[a] + p.c[(k + 1) % 3].at[a]);
                        look(middle[k]);
                    }
                    if (known > useless) return known;
                    parts.push_back({{middle[0], middle[1], middle[2]}, p.depth + 1});
                    for (int k = 0; k < 3; ++k) parts.push_back({{p.c[k], middle[k], middle[(k + 2) % 3]}, p.depth + 1});
                }
            }
            return known;
        };
        for (int l = finest + 1; l < 8; ++l) {
            if (!(mask >> l & 1)) continue;
            const Level level = gather(l);
            if (!level.valid || level.indices.size() < 3) {
                errors[l] = -1;
                continue;
            }
            // what the finest one has and this one lost, then what this one has where the finest is not
            const Surface other(level.indices.data(), level.indices.size(), level.positions);
            float e = farthest(own, other, 0);
            if (e <= useless) e = farthest(level, surface, e);
            errors[l] = std::min(e, useless);
        }
        return finest;
    } catch (...) {
        std::fill(errors, errors + 8, -1.0f);
        return -1;
    }
}

extern "C" void cvr_vg_lod_free(void* handle) { delete static_cast<Result*>(handle); }
