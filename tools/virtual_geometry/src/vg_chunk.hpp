#pragma once
// A chunk of the engine's as the builders see it: its vertices decoded, what is interpolated between them, and how far
// another list of triangles is from its own surface.
#include "vg_lod_chain.h"

#include "../../../externals/meshoptimizer/src/meshoptimizer.h"

#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstring>
#include <limits>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace vg_chunk {

// GpuWrapApiVertexPacking: the packing types and usages of the elements read here.
enum : uint8_t { kFloat16x2 = 4, kFloat16x4 = 5, kShort4N = 13, kColor = 22, kUByte4 = 25, kUByte4N = 26, kDec4 = 28 };
enum : uint8_t { kPosition = 1, kNormal = 2, kTexCoord = 5, kVertexColor = 6, kSkinIndices = 7, kSkinWeights = 8, kExtraData = 16 };

constexpr size_t kJointCodes = 8;
constexpr size_t kMaxAttributes = 11 + kJointCodes + 4 + 3;  // normal, uv0, uv1, colour, joints, a garment's push
constexpr float kNormalNoise = 0.006f;      // of a unit normal: what its packing alone may do
constexpr float kNormalPatch = 0.25f;
constexpr float kUvShift[2] = {0.5f, 0.25f};
constexpr float kColorNoise = 1 / 128.0f;
constexpr float kColorPatch = 0.12f;
constexpr float kJointReach = 0.5f;         // of the way between two joints: how far apart they may move one point
constexpr float kNormalWeight = 0.15f;   // of the chunk's extent per unit of normal change
constexpr float kUvWeight = 0.5f;        // of the surface distance a texture shift covers
constexpr float kColorWeight = 0.05f;
// A garment's vertex shader pushes a vertex along its extra data: 2.5 times a texel of what is worn with it, then as
// far as each of two sets of capsules asks, once at most.
constexpr float kGarmentPush = 2.5f + 1 + 1;
// How much of its extra data that is, is a number of every vertex' own, which the engine works out from what is worn over it
// and which is not known here. It changes from nothing to all of the 2.5 over two centimetres or more: between the corners of
// a triangle it may be off by half of what it changes over one.
constexpr float kGarmentChange = 0.5f * 2.5f / 0.02f;    // a metre

struct Element {
    uint32_t offset = 0;
    uint8_t type = 0;
    uint8_t stream = 0;
    bool found = false;
};

inline uint32_t packing_size(uint8_t type) {
    switch (type) {
        case kShort4N: return 8;
        case kFloat16x4: return 8;
        case 14: return 4;               // the light-blocker intensity stream's element
        case kFloat16x2: case kColor: case kDec4: case kUByte4: case kUByte4N: case 3: case 7: case 17: return 4;
        default: return 0;
    }
}

inline Element find_element(const CvrVgLodChunk& c, uint8_t usage, uint8_t index) {
    uint32_t offsets[8] = {};
    bool invalid[8] = {};
    for (int i = 0; i < 32; ++i) {
        const uint8_t* e = c.elements + i * 5;
        if (e[0] == 0 || e[0] == 255) break;
        if (e[4] != 0 || e[3] >= 5) continue;
        if (e[1] == usage && e[2] == index) return invalid[e[3]] ? Element{} : Element{offsets[e[3]], e[0], e[3], true};
        const uint32_t sz = packing_size(e[0]);
        if (sz == 0) invalid[e[3]] = true;
        else offsets[e[3]] += sz;
    }
    return {};
}

inline float half_to_float(uint16_t h) {
    const uint32_t sign = uint32_t(h & 0x8000) << 16;
    const uint32_t exponent = (h >> 10) & 31, mantissa = h & 1023;
    uint32_t bits;
    if (exponent == 31) {
        bits = sign | 0x7F800000u | (mantissa << 13);
    } else if (exponent != 0) {
        bits = sign | ((exponent + 112) << 23) | (mantissa << 13);
    } else {
        const float v = std::ldexp(float(mantissa), -24);
        return sign ? -v : v;
    }
    float f;
    std::memcpy(&f, &bits, 4);
    return f;
}

inline const uint8_t* stream_data(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, uint32_t vertices, const Element& e, uint32_t size) {
    const uint32_t stride = c.stream_stride[e.stream];
    if (!e.found || stride == 0 || e.offset + size > stride) return nullptr;
    const uint64_t first = uint64_t(c.stream_offset[e.stream]) + e.offset;
    const uint64_t last = first + uint64_t(stride) * (vertices - 1) + size;
    return last <= bytes ? buffer + first : nullptr;
}

struct Key {
    int16_t x, y, z;
    bool operator==(const Key& o) const { return x == o.x && y == o.y && z == o.z; }
};
struct KeyHash {
    size_t operator()(const Key& k) const {
        return size_t((uint64_t(uint16_t(k.x)) | uint64_t(uint16_t(k.y)) << 16 | uint64_t(uint16_t(k.z)) << 32) * 0x9E3779B97F4A7C15ull >> 20);
    }
};

struct Decoded {
    bool valid = false;
    uint32_t vertices = 0;             // the highest index and one
    std::vector<uint32_t> indices;
    std::vector<float> positions;      // 3 per vertex, mesh units
    std::vector<uint32_t> weld;        // the first vertex at the same position
    std::vector<uint8_t> border;       // per vertex: on an open edge of this chunk
};

// Per vertex: on an edge of these triangles that none of them has the other way round.
inline std::vector<uint8_t> border_of(const std::vector<uint32_t>& indices, const std::vector<uint32_t>& weld) {
    std::unordered_map<uint64_t, int> edges;
    edges.reserve(indices.size());
    auto edge = [](uint32_t a, uint32_t b) { return uint64_t(a) << 32 | b; };
    for (size_t t = 0; t < indices.size(); t += 3)
        for (int e = 0; e < 3; ++e) ++edges[edge(weld[indices[t + e]], weld[indices[t + (e + 1) % 3]])];
    std::vector<uint8_t> open(weld.size(), 0), border(weld.size(), 0);
    for (const auto& [key, n] : edges) {
        const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
        if (a != b && !edges.count(edge(b, a))) open[a] = open[b] = 1;
    }
    for (size_t v = 0; v < weld.size(); ++v) border[v] = open[weld[v]];
    return border;
}

inline Decoded decode(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c) {
    Decoded d;
    const Element position = find_element(c, kPosition, 0);
    if (c.index_count < 3 || c.index_count % 3 != 0 || uint64_t(c.index_offset) + uint64_t(c.index_count) * 2 > bytes || position.type != kShort4N) return d;
    d.indices.resize(c.index_count);
    for (uint32_t i = 0; i < c.index_count; ++i) {
        uint16_t v;
        std::memcpy(&v, buffer + c.index_offset + size_t(i) * 2, 2);
        d.vertices = std::max<uint32_t>(d.vertices, v + 1u);
        d.indices[i] = v;
    }
    const uint8_t* p = stream_data(buffer, bytes, c, d.vertices, position, 8);
    if (!p) return d;
    d.positions.resize(size_t(d.vertices) * 3);
    d.weld.resize(d.vertices);
    std::unordered_map<Key, uint32_t, KeyHash> seen;
    seen.reserve(d.vertices);
    const uint32_t stride = c.stream_stride[position.stream];
    for (uint32_t v = 0; v < d.vertices; ++v) {
        Key k;
        std::memcpy(&k, p + size_t(v) * stride, 6);
        const int16_t raw[3] = {k.x, k.y, k.z};
        for (int a = 0; a < 3; ++a) {
            const float value = std::max(float(raw[a]) / 32767.0f, -1.0f) * c.quant_scale[a] + c.quant_offset[a];
            if (!std::isfinite(value) || std::fabs(value) > 1e8f) return d;
            d.positions[size_t(v) * 3 + a] = value;
        }
        d.weld[v] = seen.emplace(k, v).first->second;
    }
    d.border = border_of(d.indices, d.weld);
    d.valid = true;
    return d;
}

// How far along the surface one unit of a texture coordinate reaches (area weighted).
inline float uv_density(const std::vector<uint32_t>& indices, const std::vector<float>& p, const std::vector<float>& uv) {
    double world = 0, texture = 0;
    for (size_t t = 0; t < indices.size(); t += 3) {
        const float *a = &p[size_t(indices[t]) * 3], *b = &p[size_t(indices[t + 1]) * 3], *c = &p[size_t(indices[t + 2]) * 3];
        const float *u = &uv[size_t(indices[t]) * 2], *v = &uv[size_t(indices[t + 1]) * 2], *w = &uv[size_t(indices[t + 2]) * 2];
        const double e1[3] = {b[0] - a[0], b[1] - a[1], b[2] - a[2]}, e2[3] = {c[0] - a[0], c[1] - a[1], c[2] - a[2]};
        const double n[3] = {e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]};
        world += std::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]);
        texture += std::fabs(double(v[0] - u[0]) * (w[1] - u[1]) - double(v[1] - u[1]) * (w[0] - u[0]));
    }
    return texture > 1e-12 ? float(std::sqrt(world / texture)) : 0.0f;
}

// What is interpolated over a triangle besides its position: kMaxAttributes numbers a vertex, and which are what.
struct Attributes {
    std::vector<float> values;
    int normal = -1, uv[2] = {-1, -1}, color = -1, joints = -1, push = -1;
    size_t used = 0;
    float density[2] = {0, 0};         // mesh units one unit of a texture coordinate covers
    const float* at(uint32_t vertex) const { return &values[size_t(vertex) * kMaxAttributes]; }
    // How far apart two points of a surface look, in mesh units: a texture by the distance it is shifted; light and
    // vertex colour by how much of them differs over how large a patch (the root of its area); joints by how far they
    // may move it (see joint_codes).
    float differ(const float* a, const float* b, float patch) const {
        float worst = 0;
        if (normal >= 0) {
            float x[3], y[3], xx = 0, yy = 0, sum = 0;
            for (int i = 0; i < 3; ++i) x[i] = a[normal + i], y[i] = b[normal + i], xx += x[i] * x[i], yy += y[i] * y[i];
            const float lx = std::sqrt(std::max(xx, 1e-12f)), ly = std::sqrt(std::max(yy, 1e-12f));
            for (int i = 0; i < 3; ++i) sum += (x[i] / lx - y[i] / ly) * (x[i] / lx - y[i] / ly);
            worst = std::max(worst, std::max(std::sqrt(sum) - kNormalNoise, 0.0f) * patch * kNormalPatch);
        }
        for (int set = 0; set < 2; ++set)
            if (uv[set] >= 0) worst = std::max(worst, std::hypot(a[uv[set]] - b[uv[set]], a[uv[set] + 1] - b[uv[set] + 1]) * density[set] * kUvShift[set]);
        if (color >= 0)
            for (int i = 0; i < 4; ++i) worst = std::max(worst, std::max(std::fabs(a[color + i] - b[color + i]) - kColorNoise, 0.0f) * patch * kColorPatch);
        if (push >= 0) {
            float apart = 0, far = 0;
            for (int i = 0; i < 3; ++i) apart += (a[push + i] - b[push + i]) * (a[push + i] - b[push + i]), far += std::max(a[push + i] * a[push + i], b[push + i] * b[push + i]);
            worst = std::max(worst, kGarmentPush * std::sqrt(apart) + kGarmentChange * patch * std::sqrt(far));
        }
        if (joints >= 0) {
            // the share of the weight that lies with other joints, and how far away those are: the spread of either set of
            // joints around the middle of the other
            float moved = 0, x[2] = {0, 0};
            for (size_t i = 0; i < kJointCodes; ++i) moved += std::fabs(a[joints + i] - b[joints + i]);
            const float *m = a + joints + kJointCodes, *n = b + joints + kJointCodes;
            for (int i = 0; i < 3; ++i) x[0] += m[i] * (m[i] - n[i]), x[1] += n[i] * (n[i] - m[i]);
            const float spread = std::max(std::fabs(n[3] - m[3] + 2 * x[0]), std::fabs(m[3] - n[3] + 2 * x[1]));
            worst = std::max(worst, kJointReach * std::sqrt(0.5f * moved * spread));
        }
        return worst;
    }
};

// The surface of an index list, for nearest-point queries.
class Surface {
public:
    Surface(const uint32_t* indices, size_t count, const std::vector<float>& positions) {
        triangles_.reserve(count / 3);
        for (size_t t = 0; t + 2 < count; t += 3) {
            Triangle tri;
            for (int k = 0; k < 3; ++k) std::memcpy(tri.p[k], &positions[size_t(indices[t + k]) * 3], 12);
            tri.index = uint32_t(t / 3);
            for (int k = 0; k < 3; ++k) tri.vertex[k] = indices[t + k];
            triangles_.push_back(tri);
        }
        if (!triangles_.empty()) nodes_.reserve(triangles_.size()), split(0, uint32_t(triangles_.size()));
    }
    // How far one has to go from a point on another surface to find its like on this one: the least, over this surface,
    // of the larger of the distance and the difference there. (Where a texture's seam or a hard edge moved a little the
    // nearest point looks quite different; its like is only as far away as the seam moved.) `patch` 0: the triangle's
    // own. Any value not above `enough` will do for a smaller one. `nearest`: the triangle it was found on.
    float away(const float* q, const float* attributes, const Attributes& a, float patch, float enough, uint32_t* nearest = nullptr) const {
        float best = std::numeric_limits<float>::max();
        if (nodes_.empty()) return best;
        uint32_t stack[64];
        uint32_t depth = 0;
        stack[depth++] = 0;
        while (depth != 0) {
            const Node& n = nodes_[stack[--depth]];
            if (box2(n, q) >= best * best) continue;
            if (n.count == 0) {
                const bool left_first = box2(nodes_[n.left], q) <= box2(nodes_[n.right], q);
                stack[depth++] = left_first ? n.right : n.left;
                stack[depth++] = left_first ? n.left : n.right;
                continue;
            }
            for (uint32_t i = n.first; i < n.first + n.count; ++i) {
                const Triangle& t = triangles_[i];
                float v = 0, w = 0;
                const float distance = std::sqrt(triangle2(t, q, &v, &w));
                if (distance >= best) continue;
                const float *x = a.at(t.vertex[0]), *y = a.at(t.vertex[1]), *z = a.at(t.vertex[2]);
                float mixed[kMaxAttributes];
                for (size_t k = 0; k < a.used; ++k) mixed[k] = x[k] * (1 - v - w) + y[k] * v + z[k] * w;
                const float value = std::max(distance, a.differ(attributes, mixed, patch > 0 ? patch : size(t)));
                if (value >= best) continue;
                best = value;
                if (nearest) *nearest = t.index;
                if (best <= enough) return best;
            }
        }
        return best;
    }
    // The place alone: how far a point is from this surface, and the triangle (of `to`) it is nearest to.
    float distance(const float* q, uint32_t& nearest) const {
        float best = std::numeric_limits<float>::max();
        if (nodes_.empty()) return best;
        uint32_t stack[64];
        uint32_t depth = 0;
        stack[depth++] = 0;
        while (depth != 0) {
            const Node& n = nodes_[stack[--depth]];
            if (box2(n, q) >= best) continue;
            if (n.count == 0) {
                const bool left_first = box2(nodes_[n.left], q) <= box2(nodes_[n.right], q);
                stack[depth++] = left_first ? n.right : n.left;
                stack[depth++] = left_first ? n.left : n.right;
                continue;
            }
            for (uint32_t i = n.first; i < n.first + n.count; ++i) {
                const float d = triangle2(triangles_[i], q);
                if (d < best) best = d, nearest = i;
            }
        }
        return std::sqrt(best);
    }
    bool empty() const { return triangles_.empty(); }
    float distance_to(uint32_t triangle, const float* q) const {
        if (triangle >= triangles_.size()) return std::numeric_limits<float>::max();
        return std::sqrt(triangle2(triangles_[triangle], q));
    }
    // The root of a triangle's area.
    static float size(const float* a, const float* b, const float* c) {
        const float x[3] = {b[0] - a[0], b[1] - a[1], b[2] - a[2]}, y[3] = {c[0] - a[0], c[1] - a[1], c[2] - a[2]};
        const float n[3] = {x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0]};
        return std::sqrt(0.5f * std::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]));
    }

private:
    struct Triangle { float p[3][3]; uint32_t index, vertex[3]; };
    struct Node { float lo[3], hi[3]; uint32_t first = 0, count = 0, left = 0, right = 0; };
    std::vector<Triangle> triangles_;
    std::vector<Node> nodes_;

    static float box2(const Node& n, const float* q) {
        float sum = 0;
        for (int a = 0; a < 3; ++a) {
            const float d = std::max(std::max(n.lo[a] - q[a], q[a] - n.hi[a]), 0.0f);
            sum += d * d;
        }
        return sum;
    }
    static float size(const Triangle& t) { return size(t.p[0], t.p[1], t.p[2]); }
    // Median splits: the depth stays under the traversal's stack (2 a level, 2^16 triangles).
    uint32_t split(uint32_t first, uint32_t count) {
        const uint32_t at = uint32_t(nodes_.size());
        nodes_.emplace_back();
        Node n;
        for (int a = 0; a < 3; ++a) n.lo[a] = std::numeric_limits<float>::max(), n.hi[a] = -n.lo[a];
        for (uint32_t i = first; i < first + count; ++i)
            for (const auto& p : triangles_[i].p)
                for (int a = 0; a < 3; ++a) n.lo[a] = std::min(n.lo[a], p[a]), n.hi[a] = std::max(n.hi[a], p[a]);
        if (count <= 4) {
            n.first = first, n.count = count;
        } else {
            int axis = 0;
            for (int a = 1; a < 3; ++a)
                if (n.hi[a] - n.lo[a] > n.hi[axis] - n.lo[axis]) axis = a;
            const auto begin = triangles_.begin() + first;
            std::nth_element(begin, begin + count / 2, begin + count, [axis](const Triangle& a, const Triangle& b) {
                return a.p[0][axis] / 3.0f + a.p[1][axis] / 3.0f + a.p[2][axis] / 3.0f <
                       b.p[0][axis] / 3.0f + b.p[1][axis] / 3.0f + b.p[2][axis] / 3.0f;
            });
            n.left = split(first, count / 2);
            n.right = split(first + count / 2, count - count / 2);
        }
        nodes_[at] = n;
        return at;
    }
    // Ericson, Real-Time Collision Detection 5.1.5.
    static float triangle2(const Triangle& t, const float* q, float* bary_v = nullptr, float* bary_w = nullptr) {
        float ab[3], ac[3], ap[3];
        for (int i = 0; i < 3; ++i) ab[i] = t.p[1][i] - t.p[0][i], ac[i] = t.p[2][i] - t.p[0][i], ap[i] = q[i] - t.p[0][i];
        auto dot = [](const float* a, const float* b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; };
        // always a point of the triangle, whatever a sliver's rounding made of v and w: never nearer than it is
        auto at = [&](float v, float w) {
            v = std::clamp(v, 0.0f, 1.0f);
            w = std::clamp(w, 0.0f, 1.0f - v);
            if (bary_v) *bary_v = v, *bary_w = w;
            float sum = 0;
            for (int i = 0; i < 3; ++i) {
                const float d = ap[i] - ab[i] * v - ac[i] * w;
                sum += d * d;
            }
            return sum;
        };
        const float d1 = dot(ab, ap), d2 = dot(ac, ap);
        if (d1 <= 0 && d2 <= 0) return at(0, 0);
        const float abab = dot(ab, ab), abac = dot(ab, ac), acac = dot(ac, ac);
        const float d3 = d1 - abab, d4 = d2 - abac;
        if (d3 >= 0 && d4 <= d3) return at(1, 0);
        const float vc = d1 * d4 - d3 * d2;
        if (vc <= 0 && d1 >= 0 && d3 <= 0) return at(d1 > d3 ? d1 / (d1 - d3) : 0, 0);
        const float d5 = d1 - abac, d6 = d2 - acac;
        if (d6 >= 0 && d5 <= d6) return at(0, 1);
        const float vb = d5 * d2 - d1 * d6;
        if (vb <= 0 && d2 >= 0 && d6 <= 0) return at(0, d2 > d6 ? d2 / (d2 - d6) : 0);
        const float va = d3 * d6 - d5 * d4;
        if (va <= 0 && d4 - d3 >= 0 && d5 - d6 >= 0) {
            const float sum = (d4 - d3) + (d5 - d6);
            const float w = sum > 0 ? (d4 - d3) / sum : 0;
            return at(1 - w, w);
        }
        const float sum = va + vb + vc;
        return sum != 0 ? at(vb / sum, vc / sum) : at(0, 0);
    }
};

constexpr std::array<std::array<float, 3>, 4> kSamples = {{{1 / 3.f, 1 / 3.f, 1 / 3.f}, {.5f, .5f, 0}, {0, .5f, .5f}, {.5f, 0, .5f}}};

// A chunk's source, as every level is measured against it.
struct Source {
    const std::vector<float>& positions;
    const Attributes& attributes;
    const std::vector<uint32_t>& indices;
    std::vector<uint32_t> drawn;                   // the vertices of its triangles that have an area, once each
    std::unordered_set<uint64_t> triangles;
    Surface surface;

    static uint64_t key(const uint32_t* t) {
        std::array<uint32_t, 3> k = {t[0], t[1], t[2]};
        std::sort(k.begin(), k.end());
        return uint64_t(k[0]) << 32 | uint64_t(k[1]) << 16 | k[2];
    }
    Source(const std::vector<uint32_t>& list, const std::vector<float>& p, const Attributes& a)
        : positions(p), attributes(a), indices(list), surface(list.data(), list.size(), p) {
        for (size_t t = 0; t < list.size(); t += 3)
            if (Surface::size(&p[size_t(list[t]) * 3], &p[size_t(list[t + 1]) * 3], &p[size_t(list[t + 2]) * 3]) > 0)
                drawn.insert(drawn.end(), {list[t], list[t + 1], list[t + 2]});
        std::sort(drawn.begin(), drawn.end());
        drawn.erase(std::unique(drawn.begin(), drawn.end()), drawn.end());
        triangles.reserve(list.size() / 3);
        for (size_t t = 0; t < list.size(); t += 3) triangles.insert(key(&list[t]));
    }
};

// AN UPPER BOUND of how far any point of these triangles is from `to`, the place alone; no more than a 50th above what it
// is, but where a triangle is still undecided after so many halvings of its edges. `known`: nothing smaller is of interest.
//
// How far the points of a triangle are from ONE triangle is a convex function: it is largest at a corner. So where one
// triangle of the other surface will do for all three corners, theirs is the bound; where none does, the triangle is taken
// apart. (Nor is a point farther off than a corner is and that corner from it.)
inline float bound(const uint32_t* from, size_t count, const std::vector<float>& positions, const Surface& to, const std::unordered_set<uint64_t>& same, uint64_t (*key)(const uint32_t*), float known,
                   float useless) {
    if (count < 3) return known;
    constexpr int kDeepest = 7;
    struct Corner { float at[3], off; uint32_t nearest; };
    const auto look = [&](Corner& c) { c.nearest = 0, c.off = to.distance(c.at, c.nearest); };
    const auto apart = [](const Corner& a, const Corner& b) { return std::sqrt((a.at[0] - b.at[0]) * (a.at[0] - b.at[0]) + (a.at[1] - b.at[1]) * (a.at[1] - b.at[1]) + (a.at[2] - b.at[2]) * (a.at[2] - b.at[2])); };
    struct Part { Corner c[3]; int depth; };
    std::vector<Part> parts;
    for (size_t t = 0; t + 2 < count; t += 3) {
        if (same.count(key(from + t))) continue;
        if (to.empty()) return std::numeric_limits<float>::max();
        Part whole{};
        for (int k = 0; k < 3; ++k) {
            std::memcpy(whole.c[k].at, &positions[size_t(from[t + k]) * 3], 12);
            look(whole.c[k]);
        }
        parts.push_back(whole);
        while (!parts.empty()) {
            const Part p = parts.back();
            parts.pop_back();
            const float is = std::max({p.c[0].off, p.c[1].off, p.c[2].off});
            float most = std::numeric_limits<float>::max();
            for (int k = 0; k < 3; ++k) {
                float all = p.c[k].off;
                for (int o = 1; o < 3; ++o) all = std::max(all, to.distance_to(p.c[k].nearest, p.c[(k + o) % 3].at));
                most = std::min({most, all, p.c[k].off + std::max(apart(p.c[k], p.c[(k + 1) % 3]), apart(p.c[k], p.c[(k + 2) % 3]))});
            }
            if (most <= std::max(known, is * 1.02f) || p.depth == kDeepest) {
                known = std::max(known, most);
                if (known > useless) return known;
                continue;
            }
            Corner middle[3];
            for (int k = 0; k < 3; ++k) {
                for (int a = 0; a < 3; ++a) middle[k].at[a] = 0.5f * (p.c[k].at[a] + p.c[(k + 1) % 3].at[a]);
                look(middle[k]);
            }
            parts.push_back({{middle[0], middle[1], middle[2]}, p.depth + 1});
            for (int k = 0; k < 3; ++k) parts.push_back({{p.c[k], middle[k], middle[(k + 2) % 3]}, p.depth + 1});
        }
    }
    return known;
}

// How far a level is from its source, both ways. The place: no point of either is farther from the other than this says (an
// upper bound, `bound`). What is interpolated there -- light, textures, joints -- is a SAMPLE and no bound: the source's
// vertices from the level, the middles of the level's triangles and edges from the source (its vertices are the source's own).
// The simplifier's own error is a mean distance to PLANES: a corner cut off along its faces costs it nothing.
//
// With `strays`: only whether it stays within `allowed` -- no more or more than it -- and the source's vertices at every
// place where it does not are marked there. Without: `allowed` is where a level is of no use any more, and the first place
// past it ends the search.
inline float deviation(const Source& source, const uint32_t* level, size_t count, float allowed, std::vector<uint8_t>* strays = nullptr) {
    if (source.surface.empty()) return 0.0f;
    const std::vector<float>& positions = source.positions;
    const Attributes& attributes = source.attributes;
    const Surface surface(level, count, positions);
    if (count < 3 || surface.empty()) {
        if (strays)
            for (uint32_t v : source.drawn) (*strays)[v] = 1;
        return std::numeric_limits<float>::max();
    }
    std::vector<uint8_t> kept(attributes.values.size() / kMaxAttributes, 0);
    for (size_t i = 0; i < count; ++i) kept[level[i]] = 1;
    float farthest = 0;
    // up to here nothing needs to be known exactly
    const auto enough = [&] { return strays ? allowed : farthest; };
    const auto note = [&](float value, auto&& mark) {
        if (strays && value > allowed) mark();
        farthest = std::max(farthest, value);
    };
    for (uint32_t v : source.drawn) {
        if (kept[v]) continue;
        const float* p = &positions[size_t(v) * 3];
        note(surface.away(p, attributes.at(v), attributes, 0, enough()), [&] { (*strays)[v] = 1; });
        if (!strays && farthest > allowed) return farthest;
    }
    for (size_t t = 0; t < count; t += 3) {
        if (source.triangles.count(Source::key(level + t))) continue;
        const float* corner[3];
        for (int k = 0; k < 3; ++k) corner[k] = &positions[size_t(level[t + k]) * 3];
        const float patch = Surface::size(corner[0], corner[1], corner[2]);
        for (const auto& w : kSamples) {
            float q[3], mixed[kMaxAttributes];
            for (int a = 0; a < 3; ++a) q[a] = corner[0][a] * w[0] + corner[1][a] * w[1] + corner[2][a] * w[2];
            for (size_t a = 0; a < attributes.used; ++a)
                mixed[a] = attributes.at(level[t])[a] * w[0] + attributes.at(level[t + 1])[a] * w[1] + attributes.at(level[t + 2])[a] * w[2];
            uint32_t nearest = 0;
            const float value = source.surface.away(q, mixed, attributes, patch, enough(), &nearest);
            // a triangle across a hollow, or one whose light turns another way: the corners of the source's nearest one
            note(value, [&] {
                for (int k = 0; k < 3; ++k) (*strays)[source.indices[size_t(nearest) * 3 + k]] = 1;
            });
            if (!strays && farthest > allowed) return farthest;
        }
    }
    if (strays) return farthest;
    std::unordered_set<uint64_t> left;
    for (size_t t = 0; t < count; t += 3) left.insert(Source::key(level + t));
    farthest = bound(level, count, positions, source.surface, source.triangles, Source::key, farthest, allowed);
    return farthest > allowed ? farthest : bound(source.indices.data(), source.indices.size(), positions, surface, left, Source::key, farthest, allowed);
}

inline bool reversed_halves(const std::vector<uint32_t>& indices) {
    if (indices.size() < 6 || indices.size() % 6 != 0) return false;
    const size_t half = indices.size() / 2;
    for (size_t t = 0; t < half; t += 3) {
        const uint32_t *a = &indices[t], *b = &indices[half + t];
        const bool reversed = (b[0] == a[0] && b[1] == a[2] && b[2] == a[1]) || (b[0] == a[2] && b[1] == a[1] && b[2] == a[0]) ||
                              (b[0] == a[1] && b[1] == a[0] && b[2] == a[2]);
        if (!reversed) return false;
    }
    return true;
}

// The joints and weights of a skinned chunk's vertices; empty for any other.
struct Skin {
    struct Set {
        const uint8_t* pi;
        const uint8_t* pw;
        uint32_t stride;
    };
    std::vector<Set> sets;
    Skin(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, uint32_t vertices) {
        for (uint8_t set = 0; set < 2; ++set) {
            const Element ei = find_element(c, kSkinIndices, set), ew = find_element(c, kSkinWeights, set);
            if (ei.type != kUByte4 || ew.type != kUByte4N || ei.stream != ew.stream) continue;
            const uint8_t *pi = stream_data(buffer, bytes, c, vertices, ei, 4), *pw = stream_data(buffer, bytes, c, vertices, ew, 4);
            if (pi && pw) sets.push_back(Set{pi, pw, c.stream_stride[ei.stream]});
        }
    }
    template <class F> void each(uint32_t v, F&& f) const {
        for (const Set& s : sets)
            for (int k = 0; k < 4; ++k)
                if (const uint8_t w = s.pw[size_t(v) * s.stride + k]) f(s.pi[size_t(v) * s.stride + k], float(w) / 255.0f);
    }
};

// A chunk's attributes, interleaved, and what each weighs with the simplifier. `source`: the triangles that count.
inline Attributes read_attributes(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk& c, const Decoded& d, const std::vector<uint32_t>& source, float extent,
                                  std::array<float, kMaxAttributes>& weights) {
    // attributes, interleaved; the weights turn a deviation into a distance relative to the chunk's extent
    Attributes attributes;
    attributes.values.assign(size_t(d.vertices) * kMaxAttributes, 0.0f);
    size_t& used = attributes.used;
    if (const Element e = find_element(c, kNormal, 0); e.type == kDec4)
        if (const uint8_t* p = stream_data(buffer, bytes, c, d.vertices, e, 4)) {
            for (uint32_t v = 0; v < d.vertices; ++v) {
                uint32_t raw;
                std::memcpy(&raw, p + size_t(v) * c.stream_stride[e.stream], 4);
                float n[3] = {float(raw & 1023) / 511.5f - 1.0f, float((raw >> 10) & 1023) / 511.5f - 1.0f, float((raw >> 20) & 1023) / 511.5f - 1.0f};
                const float length = std::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]);
                for (int a = 0; a < 3; ++a) attributes.values[v * kMaxAttributes + used + a] = length > 1e-6f ? n[a] / length : 0.0f;
            }
            for (int a = 0; a < 3; ++a) weights[used + a] = kNormalWeight;
            attributes.normal = int(used);
            used += 3;
        }
    for (uint8_t set = 0; set < 2; ++set)
        if (const Element e = find_element(c, kTexCoord, set); e.type == kFloat16x2)
            if (const uint8_t* p = stream_data(buffer, bytes, c, d.vertices, e, 4)) {
                std::vector<float> uv(size_t(d.vertices) * 2);
                bool finite = true;
                for (uint32_t v = 0; v < d.vertices; ++v) {
                    uint16_t raw[2];
                    std::memcpy(raw, p + size_t(v) * c.stream_stride[e.stream], 4);
                    for (int a = 0; a < 2; ++a) {
                        uv[size_t(v) * 2 + a] = half_to_float(raw[a]);
                        finite = finite && std::isfinite(uv[size_t(v) * 2 + a]);
                    }
                }
                const float density = finite ? uv_density(source, d.positions, uv) : 0.0f;
                if (density > 0) {
                    for (uint32_t v = 0; v < d.vertices; ++v)
                        for (int a = 0; a < 2; ++a) attributes.values[v * kMaxAttributes + used + a] = uv[size_t(v) * 2 + a];
                    weights[used] = weights[used + 1] = kUvWeight * density / extent;
                    attributes.uv[set] = int(used);
                    attributes.density[set] = density;
                    used += 2;
                }
            }
    if (const Element e = find_element(c, kVertexColor, 0); e.type == kColor)
        if (const uint8_t* p = stream_data(buffer, bytes, c, d.vertices, e, 4)) {
            for (uint32_t v = 0; v < d.vertices; ++v)
                for (int a = 0; a < 4; ++a)
                    attributes.values[v * kMaxAttributes + used + a] = float(p[size_t(v) * c.stream_stride[e.stream] + a]) / 255.0f;
            for (int a = 0; a < 4; ++a) weights[used + a] = kColorWeight;
            attributes.color = int(used);
            used += 4;
        }
    return attributes;
}
inline std::vector<uint8_t> border_locks(const uint8_t* buffer, uint64_t bytes, const CvrVgLodChunk* chunks, const std::vector<Decoded>& decoded, uint32_t i) {
    const CvrVgLodChunk& c = chunks[i];
    // An open edge another chunk of the same LOD touches stays where it is: both sides simplify on their own.
    std::vector<uint8_t> locks(decoded[i].vertices, 0);
    std::unordered_map<Key, uint8_t, KeyHash> neighbours;
    for (uint32_t j = 0; j < decoded.size(); ++j) {
        if (j == i || !decoded[j].valid || !(chunks[j].lod_mask & c.lod_mask)) continue;
        const Element e = find_element(chunks[j], kPosition, 0);
        const uint8_t* p = stream_data(buffer, bytes, chunks[j], decoded[j].vertices, e, 8);
        if (!p || std::memcmp(chunks[j].quant_scale, c.quant_scale, 12) || std::memcmp(chunks[j].quant_offset, c.quant_offset, 12)) continue;
        for (uint32_t v = 0; v < decoded[j].vertices; ++v) {
            Key k;
            std::memcpy(&k, p + size_t(v) * chunks[j].stream_stride[e.stream], 6);
            neighbours.emplace(k, uint8_t(1));
        }
    }
    const Element e = find_element(c, kPosition, 0);
    const uint8_t* p = stream_data(buffer, bytes, c, decoded[i].vertices, e, 8);
    for (uint32_t v = 0; v < decoded[i].vertices; ++v) {
        if (!decoded[i].border[v]) continue;
        Key k;
        std::memcpy(&k, p + size_t(v) * c.stream_stride[e.stream], 6);
        if (neighbours.count(k)) locks[v] = meshopt_SimplifyVertex_Lock;
    }
    return locks;
}

// Whether a surface made of fewer triangles has the outline of the one it is made of, but for where the chunk itself ends:
// there it may be drawn in from point to point of it. The simplifier now and then takes a point of an outline into the
// surface, or leaves out one side of a sheet that has two: that is a hole nobody made. (An edge is of an outline where it is
// not drawn as often one way round as the other.) `where`: the points of the edges that are not as they were are marked.
inline bool outline_kept(const std::vector<uint32_t>& source, const uint32_t* coarse, size_t coarse_count, const std::vector<uint32_t>& weld, const std::vector<uint8_t>& border,
                         std::vector<uint8_t>* where = nullptr) {
    std::unordered_map<uint64_t, int> edges;
    edges.reserve(source.size());
    const auto add = [&](const uint32_t* t, size_t count, int sign) {
        for (size_t i = 0; i < count; i += 3) {
            const uint32_t v[3] = {weld[t[i]], weld[t[i + 1]], weld[t[i + 2]]};
            if (v[0] == v[1] || v[1] == v[2] || v[0] == v[2]) continue;
            for (int k = 0; k < 3; ++k) {
                const uint32_t a = v[k], b = v[(k + 1) % 3];
                edges[uint64_t(std::min(a, b)) << 32 | std::max(a, b)] += a < b ? sign : -sign;
            }
        }
    };
    add(source.data(), source.size(), 1);
    add(coarse, coarse_count, -1);
    bool kept = true;
    for (const auto& [key, n] : edges) {
        const uint32_t a = uint32_t(key >> 32), b = uint32_t(key);
        if (n == 0 || (border[a] && border[b])) continue;
        if (!where) return false;
        kept = false, (*where)[a] = (*where)[b] = 1;
    }
    if (!kept)
        for (size_t v = 0; v < weld.size(); ++v) (*where)[v] |= (*where)[weld[v]];
    return kept;
}

}  // namespace vg_chunk
