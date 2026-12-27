// vg_giant -- meshes of any size as pages of clusters (include/vg_giant.h).
//
//     vg_giant build <file> <tiles a side> <quads a tile's side> [threads]     a rock of 12 * (tiles * quads)^2 triangles
//     vg_giant chunk <file> <mesh> <chunk> <edge, mm> <normals> [depth] [threads]     a chunk of the game's (src/vg_relief.hpp)
//     vg_giant check <file> [views]                                            every cut of it has to be closed
//     vg_giant export <mesh> <chunk> <.obj>                                    the chunk itself, to be worked on
//     vg_giant import <file> <mesh> <chunk> <model .obj or .ply> [threads]     anybody's model in that chunk's place, where it lies
//     vg_giant assign <file> <mesh> <chunk>                                    drawn in that chunk's place, as large as its box
//     vg_giant mesh <mesh>                                                     the chunks of one
//     vg_giant errors <file>                                                   how far cuts are from the source, and claim to be
//
// The source comes in tiles. A tile's triangles are made into clusters, and these, a group at a time, into half as many, the
// tile's outline kept, until a sixteenth is left. What is left of all tiles is cut into new ones, along other lines, and so
// on to the root: no outline is kept for longer than one round. No more than the tiles at work and what is left of the
// others is in memory at a time.
#include "vg_chunk.hpp"
#include "vg_giant_page.hpp"

#include "../../../externals/meshoptimizer/src/meshoptimizer.h"

#include <immintrin.h>
#include <intrin.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <mutex>
#include <random>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

namespace {

constexpr uint32_t kGroupClusters = 16;      // of a group, about: a third more at most
constexpr uint32_t kNodeChildren = 8;
constexpr float kReduction = 0.5f;
constexpr float kStuck = 0.85f;              // more than this left: the clusters wait for other neighbours
constexpr float kEasy = 0.75f;               // so few are few enough where the rest would cost many times the error
constexpr float kDear = 16;                  // times the error of most groups: whoever costs more waits for other neighbours, too
// A normal that is another one altogether counts as much as so many edges' lengths: relief finer than the triangles is not seen.
float g_normal_weight = 0.5f;
// How the errors of two levels come together: 0 the larger, 1 the root of their squares, 2 their sum.
int g_together = 1;
constexpr uint32_t kHandOver = 16;           // a part of a tile's triangles is left when it is given on
constexpr size_t kTile = 600000;              // triangles of a tile that is made of what others left, at most
constexpr uint64_t kDiskLeft = 10ull << 30;  // is never used up

struct Vertex {
    int32_t q[3];
    float n[3];
    float uv[2];
    // Of a chunk of the game's (CVR_VGG_TANGENT, ...); else 0.
    float t[3] = {0, 0, 0}, side = 0;        // the tangent, and which way the other one goes
    float uv1[2] = {0, 0};
    uint32_t colour = 0;
    uint32_t edge = 0;                       // 1: where the source itself ends: it stays where it is in all levels
};
struct Sphere {
    float c[3] = {0, 0, 0}, r = 0;
};
struct Cluster {
    std::vector<uint32_t> indices;
    Sphere own, finer;
    float finer_error = -1;
    uint32_t finer_group = CVR_VGG_NONE, level = 0;
    int8_t cone[4] = {0, 0, 0, 127};
};
struct Part {                                // what is left of a tile
    std::vector<Vertex> vertices;
    std::vector<Cluster> clusters;
};
struct GroupRecord {
    Sphere sphere;
    float error = CVR_VGG_NEVER;
    uint32_t id = 0, level = 0, page = 0;
    uint16_t at = 0, count = 0;
};
struct Pair {
    uint32_t coarse, fine;                   // groups: the first has clusters made of the second
};

float grown(float r, const float* c) { return r * 1.0001f + 1e-6f * (std::fabs(c[0]) + std::fabs(c[1]) + std::fabs(c[2])); }
float distance(const float* a, const float* b) { return std::sqrt((a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1]) + (a[2] - b[2]) * (a[2] - b[2])); }

Sphere around(const std::vector<Sphere>& spheres) {
    if (spheres.size() == 1) return spheres[0];
    const meshopt_Bounds b = meshopt_computeSphereBounds(spheres[0].c, spheres.size(), sizeof(Sphere), &spheres[0].r, sizeof(Sphere));
    Sphere s;
    std::memcpy(s.c, b.center, 12);
    for (const Sphere& o : spheres) s.r = std::max(s.r, distance(o.c, s.c) + o.r);
    s.r = grown(s.r, s.c);
    return s;
}

// ---- the source: a cube's lattice blown up into a ball, with relief of every size down to its own

struct Rock {
    uint32_t tiles, quads;                   // a face's side in tiles, a tile's in quads
    float step;
    uint32_t side() const { return tiles * quads; }
    uint64_t triangles() const { return 12ull * side() * side(); }

    static __m256 corner(__m256i x, __m256i y, __m256i z) {
        __m256i h = _mm256_xor_si256(_mm256_xor_si256(x, y), z);
        h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 13));
        h = _mm256_mullo_epi32(h, _mm256_set1_epi32(0x5BD1E995));
        h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 15));
        return _mm256_mul_ps(_mm256_cvtepi32_ps(h), _mm256_set1_ps(1.0f / 2147483648.0f));
    }
    // Value noise and its slope, added to `value` and `slope`.
    static void octave(const __m256 d[3], float frequency, float amplitude, float shift, __m256& value, __m256 slope[3]) {
        const __m256 one = _mm256_set1_ps(1);
        const int primes[3] = {int(0x8DA6B343u), int(0xD8163841u), int(0xCB1AB31Fu)};
        __m256 u[3], du[3];
        __m256i low[3], high[3];
        for (int a = 0; a < 3; ++a) {
            const __m256 p = _mm256_fmadd_ps(d[a], _mm256_set1_ps(frequency), _mm256_set1_ps(shift + 17.0f * a));
            const __m256 whole = _mm256_floor_ps(p), f = _mm256_sub_ps(p, whole);
            const __m256i i = _mm256_cvtps_epi32(whole), prime = _mm256_set1_epi32(primes[a]);
            low[a] = _mm256_mullo_epi32(i, prime), high[a] = _mm256_add_epi32(low[a], prime);
            const __m256 ff = _mm256_mul_ps(f, f);
            u[a] = _mm256_mul_ps(_mm256_mul_ps(ff, f), _mm256_fmadd_ps(f, _mm256_fmsub_ps(f, _mm256_set1_ps(6), _mm256_set1_ps(15)), _mm256_set1_ps(10)));
            du[a] = _mm256_mul_ps(_mm256_mul_ps(_mm256_set1_ps(30), ff), _mm256_fmadd_ps(f, _mm256_sub_ps(f, _mm256_set1_ps(2)), one));
        }
        const __m256 a = corner(low[0], low[1], low[2]), b = corner(high[0], low[1], low[2]), c = corner(low[0], high[1], low[2]), e = corner(low[0], low[1], high[2]);
        const __m256 dd = corner(high[0], high[1], low[2]), f = corner(high[0], low[1], high[2]), g = corner(low[0], high[1], high[2]), h = corner(high[0], high[1], high[2]);
        const auto sub = [](__m256 x, __m256 y) { return _mm256_sub_ps(x, y); };
        const auto add = [](__m256 x, __m256 y) { return _mm256_add_ps(x, y); };
        const auto mul = [](__m256 x, __m256 y) { return _mm256_mul_ps(x, y); };
        const __m256 k1 = sub(b, a), k2 = sub(c, a), k3 = sub(e, a);
        const __m256 k4 = add(sub(a, b), sub(dd, c)), k5 = add(sub(a, c), sub(g, e)), k6 = add(sub(a, b), sub(f, e));
        const __m256 k7 = add(add(sub(b, a), sub(c, dd)), add(sub(e, f), sub(h, g)));
        const __m256 xy = mul(u[0], u[1]), yz = mul(u[1], u[2]), zx = mul(u[2], u[0]);
        const __m256 size = _mm256_set1_ps(amplitude), steep = _mm256_set1_ps(amplitude * frequency);
        __m256 v = add(a, add(mul(k1, u[0]), add(mul(k2, u[1]), mul(k3, u[2]))));
        v = add(v, add(mul(k4, xy), add(mul(k5, yz), add(mul(k6, zx), mul(k7, mul(xy, u[2]))))));
        value = add(value, mul(size, v));
        slope[0] = add(slope[0], mul(steep, mul(du[0], add(k1, add(mul(k4, u[1]), add(mul(k6, u[2]), mul(k7, yz)))))));
        slope[1] = add(slope[1], mul(steep, mul(du[1], add(k2, add(mul(k5, u[2]), add(mul(k4, u[0]), mul(k7, zx)))))));
        slope[2] = add(slope[2], mul(steep, mul(du[2], add(k3, add(mul(k6, u[0]), add(mul(k5, u[1]), mul(k7, xy)))))));
    }

    // Everything of a vertex but its texture's place comes from its point of the cube's lattice alone: the same on every tile.
    void points(const int32_t (*lattice)[3], size_t count, Vertex* out) const {
        const float n = float(side());
        for (size_t at = 0; at < count; at += 8) {
            const size_t lanes = std::min<size_t>(8, count - at);
            alignas(32) float c[3][8] = {};
            for (size_t l = 0; l < 8; ++l)
                for (int a = 0; a < 3; ++a) c[a][l] = std::tan(float((double(lattice[at + std::min(l, lanes - 1)][a]) / n * 2 - 1) * 0.78539816339744831));
            __m256 d[3] = {_mm256_load_ps(c[0]), _mm256_load_ps(c[1]), _mm256_load_ps(c[2])};
            const __m256 length = _mm256_sqrt_ps(_mm256_fmadd_ps(d[0], d[0], _mm256_fmadd_ps(d[1], d[1], _mm256_mul_ps(d[2], d[2]))));
            for (__m256& x : d) x = _mm256_div_ps(x, length);
            __m256 r = _mm256_set1_ps(1), slope[3] = {_mm256_setzero_ps(), _mm256_setzero_ps(), _mm256_setzero_ps()};
            float frequency = 2.3f, amplitude = 0.13f;
            for (int o = 0; frequency < n * 0.3f; ++o, frequency *= 2.03f, amplitude *= 0.5f) octave(d, frequency, amplitude, 31.7f * o, r, slope);
            const __m256 out_of = _mm256_fmadd_ps(d[0], slope[0], _mm256_fmadd_ps(d[1], slope[1], _mm256_mul_ps(d[2], slope[2])));
            alignas(32) float p[3][8], normal[3][8];
            for (int a = 0; a < 3; ++a) {
                _mm256_store_ps(p[a], _mm256_mul_ps(d[a], r));
                _mm256_store_ps(normal[a], _mm256_sub_ps(d[a], _mm256_div_ps(_mm256_sub_ps(slope[a], _mm256_mul_ps(d[a], out_of)), r)));
            }
            for (size_t l = 0; l < lanes; ++l) {
                Vertex& v = out[at + l];
                const float size = std::sqrt(normal[0][l] * normal[0][l] + normal[1][l] * normal[1][l] + normal[2][l] * normal[2][l]);
                for (int a = 0; a < 3; ++a) v.q[a] = int32_t(std::lround(p[a][l] / step)), v.n[a] = normal[a][l] / size;
                v.colour = ~0u;
            }
        }
    }

    Part tile(uint32_t face, uint32_t tx, uint32_t ty) const {
        const uint32_t row = quads + 1;
        const int32_t n = int32_t(side());
        std::vector<std::array<int32_t, 3>> lattice(size_t(row) * row);
        Part part;
        part.vertices.resize(lattice.size());
        for (uint32_t y = 0; y < row; ++y)
            for (uint32_t x = 0; x < row; ++x) {
                const int32_t u = int32_t(tx * quads + x), v = int32_t(ty * quads + y);
                const uint32_t axis = face / 2;
                std::array<int32_t, 3>& l = lattice[size_t(y) * row + x];
                l[axis] = face & 1 ? n : 0;
                l[(axis + 1) % 3] = u, l[(axis + 2) % 3] = v;
                part.vertices[size_t(y) * row + x].uv[0] = float(u) / n * 4, part.vertices[size_t(y) * row + x].uv[1] = float(v) / n * 4;
            }
        points(reinterpret_cast<const int32_t(*)[3]>(lattice.data()), lattice.size(), part.vertices.data());
        std::vector<uint32_t> indices;
        indices.reserve(size_t(quads) * quads * 6);
        for (uint32_t y = 0; y < quads; ++y)
            for (uint32_t x = 0; x < quads; ++x) {
                const uint32_t a = y * row + x, b = a + 1, c = a + row, d = c + 1;
                if (face & 1) indices.insert(indices.end(), {a, b, d, a, d, c});
                else indices.insert(indices.end(), {a, d, b, a, c, d});
            }
        Cluster all;
        all.indices = std::move(indices);
        part.clusters.push_back(std::move(all));
        return part;
    }
};

// ---- clusters

void bound(Cluster& c, const float* positions, size_t vertices) {
    const meshopt_Bounds b = meshopt_computeClusterBounds(c.indices.data(), c.indices.size(), positions, vertices, 12);
    std::memcpy(c.own.c, b.center, 12);
    c.own.r = 0;
    for (uint32_t i : c.indices) c.own.r = std::max(c.own.r, distance(positions + size_t(i) * 3, b.center));
    c.own.r = grown(c.own.r, c.own.c);
    for (int a = 0; a < 3; ++a) c.cone[a] = b.cone_axis_s8[a];
    c.cone[3] = b.cone_cutoff_s8;
}

std::vector<Cluster> clusters_of(const std::vector<uint32_t>& indices, const std::vector<float>& positions) {
    const size_t vertices = positions.size() / 3;
    const size_t most = meshopt_buildMeshletsBound(indices.size(), CVR_VGG_VERTICES, CVR_VGG_TRIANGLES / 3);
    std::vector<meshopt_Meshlet> lets(most);
    std::vector<unsigned int> local(indices.size());
    std::vector<unsigned char> corners(indices.size());
    lets.resize(meshopt_buildMeshletsFlex(lets.data(), local.data(), corners.data(), indices.data(), indices.size(), positions.data(), vertices, 12, CVR_VGG_VERTICES,
                                          CVR_VGG_TRIANGLES / 3, CVR_VGG_TRIANGLES, 0.0f, 2.0f));
    std::vector<Cluster> out(lets.size());
    for (size_t m = 0; m < lets.size(); ++m) {
        const meshopt_Meshlet& let = lets[m];
        meshopt_optimizeMeshletLevel(&local[let.vertex_offset], let.vertex_count, &corners[let.triangle_offset], let.triangle_count, 3);
        out[m].indices.resize(size_t(let.triangle_count) * 3);
        for (size_t i = 0; i < out[m].indices.size(); ++i) out[m].indices[i] = local[let.vertex_offset + corners[let.triangle_offset + i]];
        bound(out[m], positions.data(), vertices);
    }
    return out;
}

// ---- the file

struct Pages {
    std::FILE* file = nullptr;
    std::filesystem::path path;
    std::mutex lock;
    std::vector<uint64_t> begins{CVR_VGG_PAGE};   // of every page, and where the next one will
    bool full = false;
    uint32_t put(const std::vector<uint8_t>& bytes, const std::vector<uint32_t>& sizes) {
        std::lock_guard<std::mutex> hold(lock);
        const uint32_t first = uint32_t(begins.size() - 1);
        std::error_code error;
        if (std::filesystem::space(path.parent_path(), error).available < kDiskLeft + bytes.size()) full = true;
        if (!full && std::fwrite(bytes.data(), 1, bytes.size(), file) != bytes.size()) full = true;
        for (uint32_t size : sizes) begins.push_back(begins.back() + size);
        return first;
    }
};

struct Bits {
    std::vector<uint32_t>& words;
    uint64_t at;
    explicit Bits(std::vector<uint32_t>& w) : words(w), at(uint64_t(w.size()) * 32) {}
    void put(uint32_t value, uint32_t bits) {
        words.resize(std::max(words.size(), size_t((at + bits + 31) / 32)), 0);
        vg_page::Writer to{words.data(), at};
        to.put(value, bits);
        at = to.at;
    }
};
uint32_t width(uint32_t most) {
    uint32_t bits = 0;
    while (bits < 32 && most >> bits) ++bits;
    return bits;
}
// 12 bits each; the tangent from it: vg_giant.hlsl `basis`, and rust's walk of it, come to the same axes.
uint32_t octahedral(const float* n) {
    const float sum = std::fabs(n[0]) + std::fabs(n[1]) + std::fabs(n[2]);
    float x = n[0] / sum, y = n[1] / sum;
    if (n[2] < 0) {
        const float ox = x;
        x = (1 - std::fabs(y)) * (x < 0 ? -1.0f : 1.0f), y = (1 - std::fabs(ox)) * (y < 0 ? -1.0f : 1.0f);
    }
    const auto twelve = [](float v) { return uint32_t(std::clamp(std::lround((v * 0.5f + 0.5f) * 4095), 0l, 4095l)); };
    return twelve(x) | twelve(y) << 12;
}
// The normal as the page has it, and two axes across it, by whole numbers alone where there is a choice: the same everywhere.
void basis(uint32_t packed, float* n, float* a, float* b) {
    const int32_t x = int32_t(packed & 4095) * 2 - 4095, y = int32_t(packed >> 12) * 2 - 4095, z = 4095 - std::abs(x) - std::abs(y);
    n[0] = float(x) / 4095, n[1] = float(y) / 4095, n[2] = float(z) / 4095;
    if (z < 0) {
        const float ox = n[0];
        n[0] = (1 - std::fabs(n[1])) * (x < 0 ? -1.0f : 1.0f), n[1] = (1 - std::fabs(ox)) * (y < 0 ? -1.0f : 1.0f);
    }
    float size = std::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]);
    for (int i = 0; i < 3; ++i) n[i] /= size;
    // (across the axis it is farther from)
    if (std::abs(z) < 2048) a[0] = -n[1], a[1] = n[0], a[2] = 0;
    else a[0] = 0, a[1] = -n[2], a[2] = n[1];
    size = std::sqrt(a[0] * a[0] + a[1] * a[1] + a[2] * a[2]);
    for (int i = 0; i < 3; ++i) a[i] /= size;
    b[0] = n[1] * a[2] - n[2] * a[1], b[1] = n[2] * a[0] - n[0] * a[2], b[2] = n[0] * a[1] - n[1] * a[0];
}
uint32_t turned(uint32_t normal, const float* t, float side) {
    float n[3], a[3], b[3];
    basis(normal, n, a, b);
    const float x = t[0] * a[0] + t[1] * a[1] + t[2] * a[2], y = t[0] * b[0] + t[1] * b[1] + t[2] * b[2];
    const long turn = std::lround(std::atan2(y, x) / 6.28318530718f * 1024);
    return uint32_t(turn & 1023) | (side < 0 ? 1024u : 0u);
}

struct Work {
    Pages pages;
    float step = 0;
    uint32_t kinds = 0;
    float density[2] = {0, 0};               // metres one unit of a texture's covers; 0: nobody minds where it lies
    std::atomic<uint32_t> groups{0}, clusters{0};
    std::atomic<uint64_t> triangles{0};
    std::mutex lock;
    std::vector<GroupRecord> records;
    std::vector<Pair> pairs;
};

// The groups of one tile, whole ones into every page, in the order they come in: the finest first.
struct Writer {
    Work& work;
    std::vector<uint8_t> bytes;
    std::vector<uint32_t> page;              // the words of the one that is open
    std::vector<uint16_t> counts;            // of its groups' clusters
    std::vector<uint32_t> sizes;             // of the pages in `bytes`
    std::vector<GroupRecord> records;
    std::vector<Pair> pairs;
    explicit Writer(Work& w) : work(w) {}

    void close() {
        if (page.empty()) return;
        page.resize(CVR_VGG_PAGE / 4, 0);
        const size_t before = bytes.size();
        std::vector<uint32_t> again(page.size());
        if (!vg_page::pack(page.data(), counts, bytes) || !vg_page::unpack(bytes.data() + before, bytes.size() - before, again.data()) || !same(again)) {
            std::fprintf(stderr, "a page is another one when it is unpacked\n");
            std::exit(2);
        }
        sizes.push_back(uint32_t(bytes.size() - before));
        page.clear(), counts.clear();
    }
    // Word for word but for the triangles, which may begin with another of their corners.
    bool same(const std::vector<uint32_t>& other) const {
        uint32_t at = 0;
        for (uint16_t count : counts) {
            const uint32_t heads = at;
            at += uint32_t(count * sizeof(CvrVggCluster) / 4);
            if (std::memcmp(&page[heads], &other[heads], (at - heads) * 4)) return false;
            for (uint32_t c = 0; c < count; ++c) {
                CvrVggCluster h;
                std::memcpy(&h, &page[heads + c * sizeof(CvrVggCluster) / 4], sizeof h);
                if (std::memcmp(&page[h.vertices_at], &other[h.vertices_at], size_t(h.triangles_at - h.vertices_at) * 4)) return false;
                vg_page::Reader a{page.data(), uint64_t(h.triangles_at) * 32}, b{other.data(), uint64_t(h.triangles_at) * 32};
                const uint32_t n = h.counts >> 8 & 255;
                for (uint32_t t = 0; t < n; ++t) {
                    uint32_t x = a.get(18);
                    const uint32_t y = b.get(18);
                    for (int turn = 0; turn < 3 && x != y; ++turn) x = x >> 6 | (x & 63) << 12;
                    if (x != y) return false;
                }
                at = h.triangles_at + (n * 18 + 31) / 32;
            }
        }
        return true;
    }
    void put(GroupRecord g, const std::vector<const Cluster*>& clusters, const std::vector<Vertex>& vertices) {
        for (int way = 0;; ++way) {
            const size_t before = page.size();
            write(clusters, vertices);
            if (page.size() * 4 <= CVR_VGG_PAGE) {
                g.page = uint32_t(sizes.size()), g.at = uint16_t(before), g.count = uint16_t(clusters.size());
                counts.push_back(g.count);
                break;
            }
            if (way == 1) {
                std::fprintf(stderr, "a group of %zu clusters does not fit into a page\n", clusters.size());
                std::exit(2);
            }
            page.resize(before);
            close();
        }
        for (const Cluster* c : clusters) {
            work.triangles += c->indices.size() / 3;
            if (c->finer_group != CVR_VGG_NONE && (pairs.empty() || pairs.back().coarse != g.id || pairs.back().fine != c->finer_group)) pairs.push_back({g.id, c->finer_group});
        }
        work.clusters += uint32_t(clusters.size());
        records.push_back(g);
    }
    void write(const std::vector<const Cluster*>& clusters, const std::vector<Vertex>& vertices) {
        const size_t heads = page.size();
        page.resize(heads + clusters.size() * sizeof(CvrVggCluster) / 4, 0);
        std::vector<uint32_t> used, corners;
        for (size_t k = 0; k < clusters.size(); ++k) {
            const Cluster& c = *clusters[k];
            used.clear(), corners.clear();
            for (uint32_t i : c.indices) {
                size_t n = 0;
                while (n < used.size() && used[n] != i) ++n;
                if (n == used.size()) used.push_back(i);
                corners.push_back(uint32_t(n));
            }
            CvrVggCluster h{};
            std::memcpy(h.center, c.own.c, 12), h.radius = c.own.r;
            std::memcpy(h.finer_center, c.finer.c, 12), h.finer_radius = c.finer.r;
            h.finer_error = c.finer_error, h.finer_group = c.finer_group;
            std::memcpy(h.cone, c.cone, 4);
            // x, y, z, u, v, u and v of the second texture
            int32_t low[7], high[7];
            const auto field = [&](uint32_t v, int a) {
                const Vertex& x = vertices[v];
                return a < 3 ? x.q[a] : int32_t(std::lround((a < 5 ? x.uv[a - 3] : x.uv1[a - 5]) * CVR_VGG_TEXTURE));
            };
            bool colours = false;
            for (int a = 0; a < 7; ++a) low[a] = high[a] = field(used[0], a);
            for (uint32_t v : used) {
                for (int a = 0; a < 7; ++a) low[a] = std::min(low[a], field(v, a)), high[a] = std::max(high[a], field(v, a));
                colours |= vertices[v].colour != vertices[used[0]].colour;
            }
            for (int a = 0; a < 7; ++a) (a < 5 ? h.bits : h.more) |= width(uint32_t(high[a] - low[a])) << (a % 5 * 5);
            std::memcpy(h.base, low, 12), std::memcpy(h.uv_base, low + 3, 8), std::memcpy(h.uv1_base, low + 5, 8);
            h.more |= (work.kinds & CVR_VGG_TANGENT ? 1u << 10 : 0) | (colours ? 1u << 11 : 0);
            h.colour = vertices[used[0]].colour;
            h.counts = uint32_t(used.size()) | uint32_t(c.indices.size() / 3) << 8 | c.level << 16;
            h.vertices_at = uint32_t(page.size());
            {
                Bits to(page);
                const vg_page::Widths w(h);
                for (uint32_t v : used) {
                    uint32_t f[vg_page::kFields] = {};
                    const auto from = [&](int a) { return uint32_t(field(v, a) - low[a]); };
                    f[vg_page::kX] = from(0), f[vg_page::kY] = from(1), f[vg_page::kZ] = from(2), f[vg_page::kU] = from(3), f[vg_page::kV] = from(4);
                    f[vg_page::kU1] = from(5), f[vg_page::kV1] = from(6), f[vg_page::kNormal] = octahedral(vertices[v].n);
                    if (w.bits[vg_page::kTangent]) f[vg_page::kTangent] = turned(f[vg_page::kNormal], vertices[v].t, vertices[v].side);
                    if (w.bits[vg_page::kColour]) f[vg_page::kColour] = vertices[v].colour;
                    for (int a = 0; a < vg_page::kFields; ++a) to.put(f[a], w.bits[a]);
                }
            }
            h.triangles_at = uint32_t(page.size());
            {
                Bits to(page);
                for (uint32_t i : corners) to.put(i, 6);
            }
            std::memcpy(&page[heads + k * sizeof(CvrVggCluster) / 4], &h, sizeof h);
        }
    }
    void done() {
        close();
        const uint32_t first = work.pages.put(bytes, sizes);
        for (GroupRecord& g : records) g.page += first;
        std::lock_guard<std::mutex> hold(work.lock);
        work.records.insert(work.records.end(), records.begin(), records.end());
        work.pairs.insert(work.pairs.end(), pairs.begin(), pairs.end());
    }
};

// ---- a tile, or some that are one now

struct PositionHash {
    size_t operator()(const std::array<int32_t, 3>& k) const {
        uint64_t h = uint32_t(k[0]) * 0x9E3779B97F4A7C15ull;
        h = (h ^ h >> 29 ^ uint32_t(k[1])) * 0xBF58476D1CE4E5B9ull;
        h = (h ^ h >> 32 ^ uint32_t(k[2])) * 0x94D049BB133111EBull;
        return size_t(h ^ h >> 31);
    }
};

struct Left {                                // a cluster of a part's
    uint32_t part, cluster;
};
// Some of the clusters of some of the parts as one part, whose vertices are one where they are the same.
Part joined(const std::vector<Part>& parts, std::vector<Left> which) {
    Part out;
    std::sort(which.begin(), which.end(), [](Left a, Left b) { return a.part != b.part ? a.part < b.part : a.cluster < b.cluster; });
    std::unordered_multimap<std::array<int32_t, 3>, uint32_t, PositionHash> known;
    std::vector<uint32_t> to;
    for (size_t w = 0; w < which.size(); ++w) {
        const Part& p = parts[which[w].part];
        if (w == 0 || which[w].part != which[w - 1].part) to.assign(p.vertices.size(), ~0u);
        out.clusters.push_back(p.clusters[which[w].cluster]);
        for (uint32_t& i : out.clusters.back().indices) {
            uint32_t& is = to[i];
            if (is == ~0u) {
                const Vertex& x = p.vertices[i];
                const std::array<int32_t, 3> key = {x.q[0], x.q[1], x.q[2]};
                auto [it, end] = known.equal_range(key);
                while (it != end && std::memcmp(&out.vertices[it->second], &x, sizeof x) != 0) ++it;
                if (it != end) {
                    is = it->second;
                } else {
                    is = uint32_t(out.vertices.size());
                    known.emplace(key, is);
                    out.vertices.push_back(x);
                }
            }
            i = is;
        }
    }
    return out;
}
// What is left of all parts, in pieces of no more than kTile triangles, cut somewhere else every time.
std::vector<std::vector<Left>> pieces(const std::vector<Part>& parts, std::mt19937& random, size_t& triangles) {
    std::vector<Left> all;
    triangles = 0;
    for (uint32_t p = 0; p < parts.size(); ++p)
        for (uint32_t c = 0; c < parts[p].clusters.size(); ++c) all.push_back({p, c}), triangles += parts[p].clusters[c].indices.size() / 3;
    const auto of = [&](Left l) -> const Cluster& { return parts[l.part].clusters[l.cluster]; };
    std::vector<std::vector<Left>> out;
    std::vector<std::pair<size_t, size_t>> todo{{0, all.size()}};
    while (!todo.empty()) {
        const auto [from, to] = todo.back();
        todo.pop_back();
        size_t sum = 0;
        float low[3] = {3e30f, 3e30f, 3e30f}, high[3] = {-3e30f, -3e30f, -3e30f};
        for (size_t i = from; i < to; ++i) {
            sum += of(all[i]).indices.size() / 3;
            for (int a = 0; a < 3; ++a) low[a] = std::min(low[a], of(all[i]).own.c[a]), high[a] = std::max(high[a], of(all[i]).own.c[a]);
        }
        if (sum <= kTile || to - from < 2) {
            out.emplace_back(all.begin() + from, all.begin() + to);
            continue;
        }
        int axis = 0;
        for (int a = 1; a < 3; ++a)
            if (high[a] - low[a] > high[axis] - low[axis]) axis = a;
        std::sort(all.begin() + from, all.begin() + to, [&](Left a, Left b) { return of(a).own.c[axis] < of(b).own.c[axis]; });
        const size_t enough = size_t(double(sum) * std::uniform_real_distribution<double>(0.35, 0.65)(random));
        size_t at = from, n = 0;
        while (at < to - 1 && (at == from || n < enough)) n += of(all[at++]).indices.size() / 3;
        todo.emplace_back(from, at), todo.emplace_back(at, to);
    }
    return out;
}

// Taken on until a sixteenth is left; `root`: to the end, and nothing is given on.
Part reduce(Work& work, Part in, bool root) {
    Writer writer(work);
    const std::vector<Vertex>& vertices = in.vertices;
    std::vector<float> positions(vertices.size() * 3);
    for (size_t v = 0; v < vertices.size(); ++v)
        for (int a = 0; a < 3; ++a) positions[v * 3 + a] = float(vertices[v].q[a]) * work.step;
    std::vector<uint32_t> weld(vertices.size());
    {
        std::unordered_map<std::array<int32_t, 3>, uint32_t, PositionHash> first;
        first.reserve(vertices.size());
        for (uint32_t v = 0; v < vertices.size(); ++v) weld[v] = first.emplace(std::array<int32_t, 3>{vertices[v].q[0], vertices[v].q[1], vertices[v].q[2]}, v).first->second;
    }
    std::vector<Cluster> open = std::move(in.clusters);
    if (open.size() == 1 && open[0].indices.size() > CVR_VGG_TRIANGLES * 3) {
        open = clusters_of(open[0].indices, positions);
        for (Cluster& c : open) c.finer = c.own;
    }
    size_t triangles = 0;
    for (const Cluster& c : open) triangles += c.indices.size() / 3;
    const size_t enough = root ? 0 : triangles / kHandOver;

    // what is open towards other tiles stays where it is until they are there
    std::vector<uint8_t> outline(vertices.size(), 0);
    if (!root) {
        std::vector<uint64_t> edges;
        edges.reserve(triangles * 3);
        for (const Cluster& c : open)
            for (size_t t = 0; t < c.indices.size(); t += 3)
                for (int e = 0; e < 3; ++e) {
                    const uint32_t a = weld[c.indices[t + e]], b = weld[c.indices[t + (e + 1) % 3]];
                    if (a != b && !(vertices[a].edge && vertices[b].edge)) edges.push_back(uint64_t(std::min(a, b)) << 33 | uint64_t(std::max(a, b)) << 1 | (a < b));
                }
        std::sort(edges.begin(), edges.end());
        for (size_t i = 0; i < edges.size();) {
            size_t j = i;
            int balance = 0;
            for (; j < edges.size() && edges[j] >> 1 == edges[i] >> 1; ++j) balance += edges[j] & 1 ? 1 : -1;
            if (balance != 0) outline[size_t(edges[i] >> 33)] = outline[size_t(edges[i] >> 1 & 0xFFFFFFFF)] = 1;
            i = j;
        }
    }

    constexpr uint32_t kNobody = ~0u, kShared = ~1u;
    std::vector<uint32_t> owner(vertices.size()), local(vertices.size(), ~0u);
    int idle = 0;
    while (open.size() > 1 && triangles > enough) {
        std::vector<uint32_t> part(open.size(), 0);
        size_t parts = 1;
        if (open.size() > kGroupClusters) {
            std::vector<uint32_t> all, counts;
            for (const Cluster& c : open) {
                for (uint32_t i : c.indices) all.push_back(weld[i]);
                counts.push_back(uint32_t(c.indices.size()));
            }
            // (who found no better neighbours the last time gets others)
            parts = meshopt_partitionClusters(part.data(), all.data(), all.size(), counts.data(), counts.size(), positions.data(), vertices.size(), 12, idle ? kGroupClusters / 2 : kGroupClusters);
        }
        std::vector<std::vector<uint32_t>> groups(parts);
        for (uint32_t i = 0; i < open.size(); ++i) groups[part[i]].push_back(i);
        std::fill(owner.begin(), owner.end(), kNobody);
        for (uint32_t g = 0; g < parts; ++g)
            for (uint32_t c : groups[g])
                for (uint32_t i : open[c].indices) {
                    uint32_t& o = owner[weld[i]];
                    o = o == kNobody || o == g ? g : kShared;
                }
        // side by side in space, side by side in the pages
        std::vector<float> middles;
        for (const auto& g : groups) {
            float m[3] = {};
            for (uint32_t c : g)
                for (int a = 0; a < 3; ++a) m[a] += open[c].own.c[a] / float(g.size());
            middles.insert(middles.end(), m, m + 3);
        }
        std::vector<unsigned int> rank(parts), order(parts);
        meshopt_spatialSortRemap(rank.data(), middles.data(), parts, 12);
        for (uint32_t g = 0; g < parts; ++g) order[rank[g]] = g;

        std::vector<Cluster> next;
        size_t left = 0;
        struct Fewer { std::vector<uint32_t> own, coarse; std::vector<float> at; std::vector<Sphere> spheres; float finer = 0, error = 0; uint32_t level = 0; bool is = false; };
        std::vector<Fewer> all(parts);
        for (uint32_t number : order) {
            const std::vector<uint32_t>& g = groups[number];
            std::vector<uint32_t> own, merged;
            std::vector<Sphere> spheres;
            float finer = 0;
            uint32_t level = 0;
            for (uint32_t c : g) {
                for (uint32_t i : open[c].indices) {
                    if (local[i] == ~0u) local[i] = uint32_t(own.size()), own.push_back(i);
                    merged.push_back(local[i]);
                }
                spheres.push_back(open[c].finer);
                finer = std::max(finer, open[c].finer_error);
                level = std::max(level, open[c].level);
            }
            // (normal; where the textures lie; the colour)
            const size_t kinds = 3 + (work.density[0] > 0 ? 2 : 0) + (work.density[1] > 0 ? 2 : 0) + (work.kinds & CVR_VGG_COLOUR ? 4 : 0);
            std::vector<float> at(own.size() * 3), minded(own.size() * kinds);
            std::vector<uint8_t> held(own.size());
            for (size_t v = 0; v < own.size(); ++v) {
                std::memcpy(&at[v * 3], &positions[size_t(own[v]) * 3], 12);
                const Vertex& x = vertices[own[v]];
                float* to = &minded[v * kinds];
                to = std::copy(x.n, x.n + 3, to);
                if (work.density[0] > 0) to = std::copy(x.uv, x.uv + 2, to);
                if (work.density[1] > 0) to = std::copy(x.uv1, x.uv1 + 2, to);
                if (work.kinds & CVR_VGG_COLOUR)
                    for (int k = 0; k < 4; ++k) *to++ = float(x.colour >> (8 * k) & 255) / 255;
                held[v] = owner[weld[own[v]]] == kShared || outline[weld[own[v]]] || x.edge ? meshopt_SimplifyVertex_Lock : 0;
                local[own[v]] = ~0u;
            }
            // (the simplifier's attributes are in units of what it is given's size)
            float low[3] = {3e30f, 3e30f, 3e30f}, high[3] = {-3e30f, -3e30f, -3e30f}, size = 0, edges = 0;
            for (size_t v = 0; v < own.size(); ++v)
                for (int a = 0; a < 3; ++a) low[a] = std::min(low[a], at[v * 3 + a]), high[a] = std::max(high[a], at[v * 3 + a]);
            for (int a = 0; a < 3; ++a) size = std::max(size, high[a] - low[a]);
            for (size_t i = 0; i < merged.size(); i += 3) edges += distance(&at[size_t(merged[i]) * 3], &at[size_t(merged[i + 1]) * 3]);
            const float weight = size > 0 ? g_normal_weight * edges / float(merged.size() / 3) / size : 0;
            std::vector<float> weights(3, weight);
            for (int set = 0; set < 2; ++set)
                if (work.density[set] > 0) weights.insert(weights.end(), 2, size > 0 ? (set ? 0.25f : 0.5f) * work.density[set] / size : 0);
            if (work.kinds & CVR_VGG_COLOUR) weights.insert(weights.end(), 4, weight * 0.25f);
            const size_t target = size_t(float(merged.size() / 3) * kReduction) * 3;
            std::vector<uint32_t> coarse;
            float error = 0;
            bool fewer = false;
            for (unsigned int options : {unsigned(meshopt_SimplifyErrorAbsolute), unsigned(meshopt_SimplifyErrorAbsolute | meshopt_SimplifyPermissive)}) {
                coarse.resize(merged.size());
                coarse.resize(meshopt_simplifyWithAttributes(coarse.data(), merged.data(), merged.size(), at.data(), own.size(), 12, minded.data(), kinds * 4, weights.data(), kinds, held.data(), target,
                                                             3e30f, options, &error));
                fewer = !coarse.empty() && float(coarse.size()) <= float(merged.size()) * kStuck;
                if (fewer) break;
            }
            // (a group whose outline is long has little inside: the last of what it is to give up is what it is made of)
            for (float part : {1 / 64.0f, 1 / 8.0f}) {
                if (!fewer || error <= work.step * 4) break;
                std::vector<uint32_t> easy(merged.size());
                float less = 0;
                easy.resize(meshopt_simplifyWithAttributes(easy.data(), merged.data(), merged.size(), at.data(), own.size(), 12, minded.data(), kinds * 4, weights.data(), kinds, held.data(), target, error * part,
                                                           meshopt_SimplifyErrorAbsolute, &less));
                if (easy.empty() || float(easy.size()) > float(merged.size()) * kEasy) continue;
                coarse.swap(easy), error = less;
                break;
            }
            all[number] = {std::move(own), std::move(coarse), std::move(at), std::move(spheres), finer, error, level, fewer};
        }
        // (its error would be that of everything it is made into, too)
        float dear = 3e30f;
        if (parts >= 8 && !idle) {
            std::vector<float> errors;
            for (const Fewer& f : all)
                if (f.is) errors.push_back(f.error);
            if (errors.size() >= 8) {
                std::nth_element(errors.begin(), errors.begin() + ptrdiff_t(errors.size() * 3 / 4), errors.end());
                dear = std::max(errors[errors.size() * 3 / 4], work.step) * kDear;
            }
        }
        for (uint32_t number : order) {
            const std::vector<uint32_t>& g = groups[number];
            auto& [own, coarse, at, spheres, finer, error, level, fewer] = all[number];
            if (!fewer || error > dear) {
                for (uint32_t c : g) left += open[c].indices.size() / 3, next.push_back(std::move(open[c]));
                continue;
            }
            GroupRecord record;
            record.sphere = around(spheres);
            finer = std::max(finer, 0.0f);
            const float both = g_together == 2 ? finer + error : g_together == 1 ? std::sqrt(finer * finer + error * error) : std::max(finer, error);
            record.error = std::max(both, std::max(finer, work.step) * 1.0001f);
            record.level = level;
            record.id = work.groups++;
            std::vector<const Cluster*> members;
            for (uint32_t c : g) members.push_back(&open[c]);
            writer.put(record, members, vertices);
            for (Cluster& c : clusters_of(coarse, at)) {
                for (uint32_t& i : c.indices) i = own[i];
                c.finer = record.sphere, c.finer_error = record.error, c.finer_group = record.id, c.level = level + 1;
                left += c.indices.size() / 3;
                next.push_back(std::move(c));
            }
        }
        idle = float(left) > float(triangles) * 0.98f ? idle + 1 : 0;
        open.swap(next);
        triangles = left;
        if (idle == 3) break;
    }
    Part out;
    if (root) {
        // nothing coarser stands in for these
        for (size_t from = 0; from < open.size(); from += kGroupClusters) {
            std::vector<const Cluster*> members;
            std::vector<Sphere> spheres;
            GroupRecord record;
            for (size_t c = from; c < std::min(open.size(), from + kGroupClusters); ++c) {
                members.push_back(&open[c]), spheres.push_back(open[c].finer);
                record.level = std::max(record.level, open[c].level);
            }
            record.sphere = around(spheres);
            record.id = work.groups++;
            writer.put(record, members, vertices);
        }
    } else {
        for (Cluster& c : open) {
            for (uint32_t& i : c.indices) {
                if (local[i] == ~0u) local[i] = uint32_t(out.vertices.size()), out.vertices.push_back(vertices[i]);
                i = local[i];
            }
            out.clusters.push_back(std::move(c));
        }
    }
    writer.done();
    return out;
}

template <class F>
void each(size_t count, unsigned threads, const char* what, F&& f) {
    std::atomic<size_t> next{0}, ready{0};
    const auto begin = std::chrono::steady_clock::now();
    std::vector<std::thread> all;
    for (unsigned t = 0; t < std::min<size_t>(threads, count); ++t)
        all.emplace_back([&] {
            for (size_t i; (i = next++) < count;) {
                f(i);
                const size_t n = ++ready;
                if (what && count >= 40 && n % (count / 10) == 0)
                    std::printf("  %s: %zu of %zu, %.0f s\n", what, n, count, std::chrono::duration<double>(std::chrono::steady_clock::now() - begin).count()), std::fflush(stdout);
            }
        });
    for (std::thread& t : all) t.join();
}

// `h`: what it stands for, `kinds`, `step`. `tile(i)`: a part of the source, as one list of triangles; counted into `source`.
template <class F>
int assemble(const char* name, CvrVggHeader h, const float* density, size_t tiles, unsigned threads, F&& tile) {
    const auto begin = std::chrono::steady_clock::now();
    const auto seconds = [&] { return std::chrono::duration<double>(std::chrono::steady_clock::now() - begin).count(); };
    Work work;
    work.step = h.step, work.kinds = h.kinds, work.density[0] = density[0], work.density[1] = density[1];
    std::atomic<uint64_t> source{0};
    work.pages.path = std::filesystem::absolute(name);
    std::filesystem::create_directories(work.pages.path.parent_path());
    work.pages.file = std::fopen(name, "wb+");
    if (!work.pages.file) return std::fprintf(stderr, "%s cannot be written\n", name), 2;
    std::vector<uint8_t> nothing(CVR_VGG_PAGE, 0);
    std::fwrite(nothing.data(), 1, nothing.size(), work.pages.file);

    std::vector<Part> parts(tiles);
    each(parts.size(), threads, "tiles", [&](size_t i) {
        Part part = tile(i);
        source += part.clusters[0].indices.size() / 3;
        parts[i] = reduce(work, std::move(part), false);
    });
    std::printf("tiles: %.1f s\n", seconds()), std::fflush(stdout);
    std::mt19937 random(1);
    for (size_t before = ~size_t(0);;) {
        size_t triangles = 0;
        const auto next = pieces(parts, random, triangles);
        const bool last = next.size() == 1 || triangles > before / 10 * 9;
        before = triangles;
        std::vector<Part> made(last ? 1 : next.size());
        if (last) {
            std::vector<Left> all;
            for (const auto& n : next) all.insert(all.end(), n.begin(), n.end());
            reduce(work, joined(parts, all), true);
            break;
        }
        each(next.size(), threads, "joined", [&](size_t i) { made[i] = reduce(work, joined(parts, next[i]), false); });
        parts.swap(made);
    }

    // the tree over the groups: one a level of detail
    std::vector<GroupRecord>& records = work.records;
    std::sort(records.begin(), records.end(), [](const GroupRecord& a, const GroupRecord& b) { return a.id < b.id; });
    uint32_t levels = 0;
    for (const GroupRecord& g : records) levels = std::max(levels, g.level + 1);
    std::vector<std::vector<CvrVggNode>> rows(levels);
    for (const GroupRecord& g : records) {
        CvrVggNode n{};
        std::memcpy(n.center, g.sphere.c, 12), n.radius = g.sphere.r;
        n.error = g.error, n.first = g.id, n.count = CVR_VGG_LEAF;
        rows[g.level].push_back(n);
    }
    rows.erase(std::remove_if(rows.begin(), rows.end(), [](const auto& r) { return r.empty(); }), rows.end());
    std::vector<CvrVggNode> nodes(rows.size());
    for (size_t level = 0; level < rows.size(); ++level) {
        std::vector<CvrVggNode>& row = rows[level];
        while (row.size() > 1) {
            std::vector<unsigned int> order(row.size());
            meshopt_spatialClusterPoints(order.data(), row[0].center, row.size(), sizeof(CvrVggNode), kNodeChildren);
            const size_t at = nodes.size(), count = row.size();
            for (unsigned int i : order) nodes.push_back(row[i]);
            row.clear();
            for (size_t i = 0; i < count; i += kNodeChildren) {
                const size_t n = std::min<size_t>(kNodeChildren, count - i);
                std::vector<Sphere> spheres(n);
                CvrVggNode parent{};
                for (size_t k = 0; k < n; ++k) {
                    std::memcpy(spheres[k].c, nodes[at + i + k].center, 12), spheres[k].r = nodes[at + i + k].radius;
                    parent.error = std::max(parent.error, nodes[at + i + k].error);
                }
                const Sphere s = around(spheres);
                std::memcpy(parent.center, s.c, 12), parent.radius = s.r;
                parent.first = uint32_t(at + i), parent.count = uint32_t(n);
                row.push_back(parent);
            }
        }
        nodes[level] = row[0];
    }
    std::vector<CvrVggGroup> groups(records.size());
    for (const GroupRecord& g : records) groups[g.id] = {g.page, g.at, g.count};
    std::vector<std::pair<uint32_t, uint32_t>> needs;
    needs.reserve(work.pairs.size());
    uint32_t backwards = 0;
    for (const Pair& p : work.pairs) {
        const uint32_t page = groups[p.fine].page, on = groups[p.coarse].page;
        backwards += on < page;
        if (page != on) needs.emplace_back(page, on);
    }
    std::sort(needs.begin(), needs.end());
    needs.erase(std::unique(needs.begin(), needs.end()), needs.end());
    std::vector<uint32_t> first(uint32_t(work.pages.begins.size() - 1) + 1, 0), on(needs.size());
    for (size_t i = 0; i < needs.size(); ++i) ++first[needs[i].first + 1], on[i] = needs[i].second;
    for (size_t p = 0; p < uint32_t(work.pages.begins.size() - 1); ++p) first[p + 1] += first[p];

    h.magic = CVR_VGG_MAGIC, h.version = CVR_VGG_VERSION;
    h.triangles = source, h.drawn_triangles = work.triangles;
    h.page_count = uint32_t(work.pages.begins.size() - 1), h.group_count = uint32_t(groups.size()), h.cluster_count = work.clusters, h.node_count = uint32_t(nodes.size());
    h.root_count = uint32_t(rows.size()), h.dependency_count = uint32_t(on.size());
    std::vector<Sphere> tops;
    for (size_t i = 0; i < rows.size(); ++i) {
        Sphere s;
        std::memcpy(s.c, nodes[i].center, 12), s.r = nodes[i].radius;
        tops.push_back(s);
    }
    const Sphere whole = around(tops);
    std::memcpy(h.center, whole.c, 12), h.radius = whole.r;
    std::FILE* file = work.pages.file;
    uint64_t end = work.pages.begins.back();
    const auto append = [&](uint64_t& at, const void* data, size_t bytes) {
        at = end, end += bytes;
        if (std::fwrite(data, 1, bytes, file) != bytes) work.pages.full = true;
    };
    append(h.nodes_at, nodes.data(), nodes.size() * sizeof(CvrVggNode));
    append(h.groups_at, groups.data(), groups.size() * sizeof(CvrVggGroup));
    append(h.dependency_first_at, first.data(), first.size() * 4);
    append(h.dependencies_at, on.data(), on.size() * 4);
    append(h.page_at_at, work.pages.begins.data(), work.pages.begins.size() * 8);
    h.file_bytes = end;
    _fseeki64(file, 0, SEEK_SET);
    std::fwrite(&h, sizeof h, 1, file);
    std::fclose(file);
    if (work.pages.full || backwards) {
        std::filesystem::remove(work.pages.path);
        std::fprintf(stderr, work.pages.full ? "the disk would have less than 10 GB left: nothing was kept\n" : "%u groups come behind what is made of them\n", backwards);
        return 2;
    }
    std::printf("%.1f M triangles: %u levels, %u clusters (%.1f triangles each), %u groups, %u pages, %.1f MB (%.2f bytes a source triangle), always there %.1f MB, %.1f s\n",
                double(h.triangles) / 1e6, h.root_count, h.cluster_count, double(h.drawn_triangles) / h.cluster_count, h.group_count, h.page_count, double(end) / 1048576,
                double(end) / double(h.triangles), double(nodes.size() * sizeof(CvrVggNode) + groups.size() * sizeof(CvrVggGroup)) / 1048576, seconds());
    return 0;
}

int build(const char* name, uint32_t tiles, uint32_t quads, unsigned threads) {
    Rock rock{tiles, quads, 1};
    while (rock.step > 1.5f / float(rock.side()) / 16) rock.step /= 2;
    CvrVggHeader h{};
    h.step = rock.step;
    const float density[2] = {0, 0};
    return assemble(name, h, density, size_t(tiles) * tiles * 6, threads, [&](size_t i) {
        const uint32_t face = uint32_t(i / (size_t(tiles) * tiles)), at = uint32_t(i % (size_t(tiles) * tiles));
        return rock.tile(face, at % tiles, at / tiles);
    });
}

#include "vg_relief.hpp"

// ---- the reference cut, and whether it is closed

struct File {
    CvrVggHeader h{};
    std::vector<uint8_t> pages;
    std::vector<CvrVggNode> nodes;
    std::vector<CvrVggGroup> groups;
    std::vector<uint32_t> first, on;
    bool read(const char* name) {
        std::FILE* f = std::fopen(name, "rb");
        if (!f) return false;
        const auto load = [&](uint64_t at, void* to, size_t bytes) { return _fseeki64(f, int64_t(at), SEEK_SET) == 0 && std::fread(to, 1, bytes, f) == bytes; };
        bool ok = load(0, &h, sizeof h) && h.magic == CVR_VGG_MAGIC && h.version == CVR_VGG_VERSION;
        if (ok) {
            std::vector<uint64_t> at(size_t(h.page_count) + 1);
            pages.resize(size_t(h.page_count) * CVR_VGG_PAGE), nodes.resize(h.node_count), groups.resize(h.group_count), first.resize(size_t(h.page_count) + 1), on.resize(h.dependency_count);
            ok = load(h.page_at_at, at.data(), at.size() * 8) && load(h.nodes_at, nodes.data(), nodes.size() * sizeof(CvrVggNode)) &&
                 load(h.groups_at, groups.data(), groups.size() * sizeof(CvrVggGroup)) && load(h.dependency_first_at, first.data(), first.size() * 4) &&
                 (on.empty() || load(h.dependencies_at, on.data(), on.size() * 4));
            std::vector<uint8_t> packed(ok ? size_t(at.back() - at[0]) : 0);
            ok = ok && load(at[0], packed.data(), packed.size());
            std::atomic<bool> good{ok};
            if (ok)
                each(h.page_count, 8, nullptr, [&](size_t p) {
                    if (!vg_page::unpack(packed.data() + (at[p] - at[0]), size_t(at[p + 1] - at[p]), reinterpret_cast<uint32_t*>(pages.data() + p * CVR_VGG_PAGE))) good = false;
                });
            ok = good;
        }
        std::fclose(f);
        return ok;
    }
    const uint32_t* page(uint32_t p) const { return reinterpret_cast<const uint32_t*>(pages.data() + size_t(p) * CVR_VGG_PAGE); }
};
uint32_t field(const uint32_t* words, uint64_t at, uint32_t bits) {
    uint32_t value = 0;
    for (uint32_t done = 0; done < bits;) {
        const uint32_t room = std::min<uint32_t>(32 - uint32_t(at % 32), bits - done);
        value |= (words[at / 32] >> (at % 32) & (room == 32 ? ~0u : (1u << room) - 1)) << done;
        at += room, done += room;
    }
    return value;
}

// The sphere of the whole anew: that of the build is made of spheres of spheres, three times as large as a mesh of a billion.
// The last page has the coarsest level of all of it; what it was made of is no farther from that than its error.
int tighten(const char* name) {
    std::FILE* f = std::fopen(name, "rb+");
    if (!f) return std::fprintf(stderr, "%s cannot be written\n", name), 2;
    CvrVggHeader h{};
    const auto load = [&](uint64_t at, void* to, size_t bytes) { return _fseeki64(f, int64_t(at), SEEK_SET) == 0 && std::fread(to, 1, bytes, f) == bytes; };
    bool ok = load(0, &h, sizeof h) && h.magic == CVR_VGG_MAGIC && h.version == CVR_VGG_VERSION && h.page_count;
    std::vector<CvrVggGroup> groups(ok ? h.group_count : 0);
    std::vector<uint32_t> words(CVR_VGG_PAGE / 4);
    uint64_t at[2] = {};
    ok = ok && load(h.groups_at, groups.data(), groups.size() * sizeof(CvrVggGroup)) && load(h.page_at_at + uint64_t(h.page_count - 1) * 8, at, sizeof at) && at[1] > at[0] && at[1] - at[0] <= CVR_VGG_PAGE * 2;
    std::vector<uint8_t> packed(ok ? size_t(at[1] - at[0]) : 0);
    ok = ok && load(at[0], packed.data(), packed.size()) && vg_page::unpack(packed.data(), packed.size(), words.data());
    std::vector<float> points;
    float error = 0;
    for (const CvrVggGroup& g : groups)
        for (uint32_t k = 0; ok && g.page == h.page_count - 1 && k < g.count; ++k) {
            CvrVggCluster c;
            std::memcpy(&c, &words[g.at + k * sizeof(CvrVggCluster) / 4], sizeof c);
            const vg_page::Widths w(c);
            if (c.finer_error < CVR_VGG_NEVER) error = std::max(error, c.finer_error);
            for (uint32_t v = 0; v < (c.counts & 255); ++v) {
                uint64_t bit = uint64_t(c.vertices_at) * 32 + uint64_t(v) * w.stride;
                for (int a = 0; a < 3; ++a) points.push_back(float(c.base[a] + int32_t(field(words.data(), bit, w.bits[a]))) * h.step), bit += w.bits[a];
            }
        }
    if (ok && !points.empty()) {
        float low[3] = {1e30f, 1e30f, 1e30f}, high[3] = {-1e30f, -1e30f, -1e30f}, middle[3], radius = 0;
        for (size_t i = 0; i < points.size(); ++i) low[i % 3] = std::min(low[i % 3], points[i]), high[i % 3] = std::max(high[i % 3], points[i]);
        for (int a = 0; a < 3; ++a) middle[a] = (low[a] + high[a]) / 2;
        for (size_t i = 0; i < points.size(); i += 3) radius = std::max(radius, distance(&points[i], middle));
        radius += error;
        std::printf("a radius of %.3f, not %.3f\n", std::min(radius, h.radius), h.radius);
        if (radius < h.radius) {
            std::memcpy(h.center, middle, 12), h.radius = radius;
            ok = _fseeki64(f, 0, SEEK_SET) == 0 && std::fwrite(&h, sizeof h, 1, f) == 1;
        }
    }
    return std::fclose(f) == 0 && ok ? 0 : (std::fprintf(stderr, "%s cannot be read\n", name), 2);
}

int check(const char* name, int views) {
    File f;
    if (!f.read(name)) return std::fprintf(stderr, "%s cannot be read\n", name), 2;
    std::mt19937 random(7);
    std::uniform_real_distribution<float> unit(0, 1);
    int bad = 0;
    std::vector<uint64_t> ends;              // positions on an edge that is open in the source: a chunk ends somewhere
    for (int view = 0; view < views; ++view) {
        // from far away to close by; every other time with a part of the pages gone
        float eye[3], size = 0;
        for (float& e : eye) e = unit(random) * 2 - 1, size += e * e;
        const float away = 1.02f + 6 * std::pow(unit(random), 3.0f);
        for (int a = 0; a < 3; ++a) eye[a] = f.h.center[a] + eye[a] * away * f.h.radius / std::sqrt(size);
        const float allowed = view == 0 ? 0 : view == 1 ? 1e30f : 0.0005f * std::pow(8.0f, unit(random) * 2 - 1);
        std::vector<uint8_t> there(f.h.page_count, 1);
        if (view & 1)
            for (uint32_t p = 0; p + 1 < f.h.page_count; ++p) there[p] = unit(random) > 0.1f;
        for (uint32_t p = f.h.page_count; p-- > 0;)
            for (uint32_t i = f.first[p]; i < f.first[p + 1]; ++i) there[p] = there[p] && there[f.on[i]];
        const auto over = [&](const float* c, float r, float error) { return error >= CVR_VGG_NEVER || (error >= 0 && error > allowed * std::max(distance(c, eye) - r, 0.01f * f.h.radius)); };
        std::vector<uint32_t> stack;
        for (uint32_t i = 0; i < f.h.root_count; ++i) stack.push_back(i);
        uint64_t triangles = 0, visited = 0, clusters = 0, asked = 0;
        std::vector<uint64_t> edges;
        while (!stack.empty()) {
            const CvrVggNode& n = f.nodes[stack.back()];
            stack.pop_back();
            ++visited;
            if (!over(n.center, n.radius, n.error)) continue;
            if (!(n.count & CVR_VGG_LEAF)) {
                for (uint32_t i = 0; i < n.count; ++i) stack.push_back(n.first + i);
                continue;
            }
            const CvrVggGroup& g = f.groups[n.first];
            if (!there[g.page]) {
                ++asked;
                continue;
            }
            const uint32_t* words = f.page(g.page);
            for (uint32_t k = 0; k < g.count; ++k) {
                CvrVggCluster c;
                std::memcpy(&c, words + g.at + k * sizeof(CvrVggCluster) / 4, sizeof c);
                if (over(c.finer_center, c.finer_radius, c.finer_error) && there[f.groups[c.finer_group].page]) continue;
                ++clusters;
                const uint32_t vertices = c.counts & 255, count = c.counts >> 8 & 255;
                uint64_t key[CVR_VGG_VERTICES];
                const vg_page::Widths w(c);
                for (uint32_t v = 0; v < vertices; ++v) {
                    uint64_t at = uint64_t(c.vertices_at) * 32 + uint64_t(v) * w.stride;
                    std::array<int32_t, 3> q;
                    float p[3];
                    for (int a = 0; a < 3; ++a) q[a] = c.base[a] + int32_t(field(words, at, w.bits[a])), at += w.bits[a], p[a] = float(q[a]) * f.h.step;
                    if (distance(p, c.center) > c.radius) ++bad;
                    key[v] = PositionHash{}(q) & 0x7FFFFFFF;
                }
                for (uint32_t t = 0; t < count; ++t, ++triangles) {
                    uint64_t corner[3];
                    for (int e = 0; e < 3; ++e) corner[e] = key[field(words, uint64_t(c.triangles_at) * 32 + (t * 3 + e) * 6, 6)];
                    for (int e = 0; e < 3; ++e) {
                        const uint64_t a = corner[e], b = corner[(e + 1) % 3];
                        if (a != b) edges.push_back(std::min(a, b) << 32 | std::max(a, b) << 1 | (a < b));
                    }
                }
            }
        }
        std::sort(edges.begin(), edges.end());
        uint64_t open = 0, more = 0;
        for (size_t i = 0; i < edges.size();) {
            size_t j = i;
            int64_t balance = 0;
            for (; j < edges.size() && edges[j] >> 1 == edges[i] >> 1; ++j) balance += edges[j] & 1 ? 1 : -1;
            const uint64_t a = edges[i] >> 32, b = edges[i] >> 1 & 0x7FFFFFFF;
            if (balance != 0 && view == 0 && f.h.mesh[0]) ends.push_back(a), ends.push_back(b);
            else if (balance != 0 && !(std::binary_search(ends.begin(), ends.end(), a) && std::binary_search(ends.begin(), ends.end(), b))) open += uint64_t(balance < 0 ? -balance : balance);
            more += j - i > 2;
            i = j;
        }
        if (view == 0) std::sort(ends.begin(), ends.end());
        const bool whole = view != 0 || triangles == f.h.triangles;
        bad += open != 0 || !whole;
        if (view == 0 && !ends.empty()) std::printf("the source has %zu open edges of its own\n", ends.size() / 2);
        std::printf("view %2d: %4.1f away, %s, %9llu triangles, %7llu clusters, %7llu nodes looked at, %5llu groups missing: %llu edges open, %llu of more than two%s\n", view, away,
                    view & 1 ? "pages gone" : "all there ", (unsigned long long)triangles, (unsigned long long)clusters, (unsigned long long)visited, (unsigned long long)asked,
                    (unsigned long long)open, (unsigned long long)more, whole ? "" : ", NOT the source");
    }
    std::printf(bad ? "FAILED: %d\n" : "all closed\n", bad);
    return bad ? 1 : 0;
}

// ---- what the errors are worth: how far the source's vertices are from a cut that claims to be no farther than so much

float to_triangle(const float* p, const float* a, const float* b, const float* c) {
    const auto sub = [](const float* x, const float* y, float* o) { for (int i = 0; i < 3; ++i) o[i] = x[i] - y[i]; };
    const auto dot = [](const float* x, const float* y) { return x[0] * y[0] + x[1] * y[1] + x[2] * y[2]; };
    float ab[3], ac[3], ap[3], bp[3], cp[3], q[3];
    sub(b, a, ab), sub(c, a, ac), sub(p, a, ap), sub(p, b, bp), sub(p, c, cp);
    const float d1 = dot(ab, ap), d2 = dot(ac, ap), d3 = dot(ab, bp), d4 = dot(ac, bp), d5 = dot(ab, cp), d6 = dot(ac, cp);
    const float va = d3 * d6 - d5 * d4, vb = d5 * d2 - d1 * d6, vc = d1 * d4 - d3 * d2;
    float v = 0, w = 0;
    if (d1 <= 0 && d2 <= 0) v = w = 0;
    else if (d3 >= 0 && d4 <= d3) v = 1;
    else if (d6 >= 0 && d5 <= d6) w = 1;
    else if (vc <= 0 && d1 >= 0 && d3 <= 0) v = d1 / (d1 - d3);
    else if (vb <= 0 && d2 >= 0 && d6 <= 0) w = d2 / (d2 - d6);
    else if (va <= 0 && d4 - d3 >= 0 && d5 - d6 >= 0) w = (d4 - d3) / ((d4 - d3) + (d5 - d6)), v = 1 - w;
    else if (va + vb + vc != 0) v = vb / (va + vb + vc), w = vc / (va + vb + vc);
    for (int i = 0; i < 3; ++i) q[i] = a[i] + ab[i] * v + ac[i] * w;
    return distance(p, q);
}

int errors(const char* name) {
    File f;
    if (!f.read(name)) return std::fprintf(stderr, "%s cannot be read\n", name), 2;
    struct Soup { std::vector<float> p; std::vector<uint32_t> i; };
    const auto cut = [&](float allowed) {
        const auto over = [&](float error) { return error >= CVR_VGG_NEVER || (error >= 0 && error > allowed); };
        Soup out;
        std::vector<uint32_t> stack;
        for (uint32_t i = 0; i < f.h.root_count; ++i) stack.push_back(i);
        while (!stack.empty()) {
            const CvrVggNode& n = f.nodes[stack.back()];
            stack.pop_back();
            if (!over(n.error)) continue;
            if (!(n.count & CVR_VGG_LEAF)) {
                for (uint32_t i = 0; i < n.count; ++i) stack.push_back(n.first + i);
                continue;
            }
            const CvrVggGroup& g = f.groups[n.first];
            const uint32_t* words = f.page(g.page);
            for (uint32_t k = 0; k < g.count; ++k) {
                CvrVggCluster c;
                std::memcpy(&c, words + g.at + k * sizeof(CvrVggCluster) / 4, sizeof c);
                if (over(c.finer_error)) continue;
                const uint32_t base = uint32_t(out.p.size() / 3);
                for (uint32_t v = 0; v < (c.counts & 255); ++v) {
                    uint64_t at = uint64_t(c.vertices_at) * 32 + uint64_t(v) * vg_page::Widths(c).stride;
                    for (int a = 0; a < 3; ++a) out.p.push_back(float(c.base[a] + int32_t(field(words, at, c.bits >> (a * 5) & 31))) * f.h.step), at += c.bits >> (a * 5) & 31;
                }
                for (uint32_t i = 0; i < (c.counts >> 8 & 255) * 3; ++i) out.i.push_back(base + field(words, uint64_t(c.triangles_at) * 32 + i * 6, 6));
            }
        }
        return out;
    };
    const Soup source = cut(0);
    std::printf("%12s%12s%14s%12s%12s%12s%16s\n", "claimed", "triangles", "edge", "mean off", "99 %", "most", "claimed / 99 %");
    for (float allowed = 0.0004f * f.h.radius; allowed < 0.03f * f.h.radius; allowed *= 2) {
        const Soup c = cut(allowed);
        const size_t triangles = c.i.size() / 3;
        double edge = 0;
        for (size_t i = 0; i < c.i.size(); i += 3) edge += distance(&c.p[size_t(c.i[i]) * 3], &c.p[size_t(c.i[i + 1]) * 3]);
        edge /= double(triangles);
        const float cell = float(edge) * 1.5f;
        std::unordered_multimap<std::array<int32_t, 3>, uint32_t, PositionHash> grid;
        grid.reserve(triangles * 8);
        const auto in = [&](float x) { return int32_t(std::floor(x / cell)); };
        for (size_t t = 0; t < triangles; ++t) {
            int32_t low[3], high[3];
            for (int a = 0; a < 3; ++a) {
                const float x = c.p[size_t(c.i[t * 3]) * 3 + a], y = c.p[size_t(c.i[t * 3 + 1]) * 3 + a], z = c.p[size_t(c.i[t * 3 + 2]) * 3 + a];
                low[a] = in(std::min({x, y, z})), high[a] = in(std::max({x, y, z}));
            }
            for (int32_t x = low[0]; x <= high[0]; ++x)
                for (int32_t y = low[1]; y <= high[1]; ++y)
                    for (int32_t z = low[2]; z <= high[2]; ++z) grid.emplace(std::array<int32_t, 3>{x, y, z}, uint32_t(t));
        }
        std::vector<float> off;
        const size_t every = std::max<size_t>(1, source.p.size() / 3 / 20000);
        for (size_t v = 0; v < source.p.size() / 3; v += every) {
            const float* p = &source.p[v * 3];
            float best = 3e30f;
            for (int ring = 0; ring < 8 && best > float(ring - 1) * cell; ++ring)
                for (int x = -ring; x <= ring; ++x)
                    for (int y = -ring; y <= ring; ++y)
                        for (int z = -ring; z <= ring; ++z) {
                            if (std::max({std::abs(x), std::abs(y), std::abs(z)}) != ring) continue;
                            const auto [from, end] = grid.equal_range({in(p[0]) + x, in(p[1]) + y, in(p[2]) + z});
                            for (auto it = from; it != end; ++it) {
                                const uint32_t* i = &c.i[size_t(it->second) * 3];
                                best = std::min(best, to_triangle(p, &c.p[size_t(i[0]) * 3], &c.p[size_t(i[1]) * 3], &c.p[size_t(i[2]) * 3]));
                            }
                        }
            off.push_back(best);
        }
        std::sort(off.begin(), off.end());
        double mean = 0;
        for (float o : off) mean += o;
        const float most = off[size_t(double(off.size()) * 0.99)];
        std::printf("%12.5f%12zu%14.5f%12.5f%12.5f%12.5f%16.2f\n", allowed, triangles, edge, mean / double(off.size()), most, off.back(), allowed / most);
    }
    return 0;
}

}  // namespace

int main(int argc, char** argv) {
    const std::string what = argc > 1 ? argv[1] : "";
    if (const char* v = std::getenv("VG_NORMAL")) g_normal_weight = float(std::atof(v));
    if (const char* v = std::getenv("VG_TOGETHER")) g_together = std::atoi(v);
    if (what == "build" && argc >= 5) return build(argv[2], uint32_t(std::atoi(argv[3])), uint32_t(std::atoi(argv[4])), argc > 5 ? unsigned(std::atoi(argv[5])) : 14u);
    if (what == "chunk" && argc >= 7) {
        float repeat[3] = {1, 1, 1};
        for (int i = 0; i < 3 && argc > 9 + i; ++i) repeat[i] = float(std::atof(argv[9 + i]));
        return relief::build(argv[2], argv[3], uint32_t(std::atoi(argv[4])), float(std::atof(argv[5])) / 1000, argv[6], argc > 7 ? float(std::atof(argv[7])) : 1.0f, argc > 8 ? unsigned(std::atoi(argv[8])) : 12u, repeat);
    }
    if (what == "mesh" && argc >= 3) return relief::info(argv[2]);
    if (what == "export" && argc >= 5) return relief::export_(argv[2], uint32_t(std::atoi(argv[3])), argv[4]);
    if (what == "import" && argc >= 6) return relief::import(argv[2], argv[3], uint32_t(std::atoi(argv[4])), argv[5], argc > 6 ? unsigned(std::atoi(argv[6])) : 12u);
    if (what == "assign" && argc >= 5) {
        const int r = tighten(argv[2]);
        return r ? r : relief::assign(argv[2], argv[3], uint32_t(std::atoi(argv[4])));
    }
    if (what == "errors" && argc >= 3) return errors(argv[2]);
    if (what == "check" && argc >= 3) return check(argv[2], argc > 3 ? std::atoi(argv[3]) : 12);
    std::fprintf(stderr, "vg_giant build <file> <tiles a side> <quads a tile's side> [threads]\nvg_giant check <file> [views]\nvg_giant errors <file>\nvg_giant mesh <mesh>\nvg_giant export <mesh> <chunk> <.obj>\nvg_giant import <file> <mesh> <chunk> <.obj or .ply> [threads]\nvg_giant assign <file> <mesh> <chunk>\nvg_giant chunk <file> <mesh> <chunk> <edge, mm> <normals .tga or -> [depth] [threads] [repeat u] [repeat v] [strength]\n");
    return 2;
}
