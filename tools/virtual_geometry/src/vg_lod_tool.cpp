// Checks the LOD chain builder on meshes the running game handed to it (CyberpunkVR_VirtualGeometryLodRaw=1 writes them
// to <game>/cyberpunkvrport/log/vg_raw).  vg_lod_tool FOLDER [max files]
//
// Every level: whole triangles, only vertices the chunk's own list draws, fewer triangles than the level before, an
// error that does not shrink, both halves of a two-sided list the same triangles. And the measured distance from the
// chunk's vertices to the level's surface against the error the level claims.
#include "vg_hierarchy.h"
#include "vg_lod_chain.h"

#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <map>
#include <string>
#include <vector>

namespace {
using Point = std::array<float, 3>;
using Real = std::array<double, 3>;
Real sub(const Real& a, const Real& b) { return {a[0] - b[0], a[1] - b[1], a[2] - b[2]}; }
double dot(const Real& a, const Real& b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
Real real(const Point& p) { return {p[0], p[1], p[2]}; }

// Squared distances from p to a segment and to a triangle: the nearest of its edges and, over its face, its plane.
double segment_distance2(const Real& p, const Real& a, const Real& b) {
    const Real ab = sub(b, a), ap = sub(p, a);
    const double length = dot(ab, ab), t = length > 0 ? std::clamp(dot(ab, ap) / length, 0.0, 1.0) : 0.0;
    const Real d = {ap[0] - ab[0] * t, ap[1] - ab[1] * t, ap[2] - ab[2] * t};
    return dot(d, d);
}
float triangle_distance2(const Point& p_, const Point& a_, const Point& b_, const Point& c_) {
    const Real p = real(p_), a = real(a_), b = real(b_), c = real(c_);
    double best = std::min({segment_distance2(p, a, b), segment_distance2(p, b, c), segment_distance2(p, c, a)});
    const Real ab = sub(b, a), ac = sub(c, a), ap = sub(p, a);
    const double abab = dot(ab, ab), abac = dot(ab, ac), acac = dot(ac, ac), abap = dot(ab, ap), acap = dot(ac, ap);
    const double area = abab * acac - abac * abac;
    if (area > 1e-12 * abab * acac) {
        const double v = (acac * abap - abac * acap) / area, w = (abab * acap - abac * abap) / area;
        if (v >= 0 && w >= 0 && v + w <= 1) {
            const Real d = {ap[0] - ab[0] * v - ac[0] * w, ap[1] - ab[1] * v - ac[1] * w, ap[2] - ab[2] * v - ac[2] * w};
            best = std::min(best, dot(d, d));
        }
    }
    return float(best);
}

// The positions as the builder decodes them: the first element of stream 0 is always the packed position.
std::vector<Point> positions(const std::vector<uint8_t>& mesh, const CvrVgLodChunk& c, uint32_t vertices) {
    std::vector<Point> out(vertices);
    const uint32_t stream = c.elements[3], stride = c.stream_stride[stream];
    for (uint32_t v = 0; v < vertices; ++v) {
        int16_t raw[3];
        std::memcpy(raw, &mesh[c.stream_offset[stream] + size_t(v) * stride], 6);
        for (int a = 0; a < 3; ++a) out[v][a] = std::max(raw[a] / 32767.0f, -1.0f) * c.quant_scale[a] + c.quant_offset[a];
    }
    return out;
}
// The same positions as the joints of a pose (3x4 row-major matrices) carry them.
std::vector<Point> posed(const std::vector<uint8_t>& mesh, const CvrVgLodChunk& c, const std::vector<Point>& points, const std::vector<std::array<float, 12>>& pose) {
    uint32_t offsets[8] = {}, joints[2] = {}, weights[2] = {}, stream = 0, sets = 0, found = 0;
    for (int i = 0; i < 32; ++i) {
        const uint8_t* e = c.elements + i * 5;
        if (e[0] == 0 || e[0] == 255) break;
        if (e[4] != 0 || e[3] >= 5) continue;
        if (e[1] == 7 && e[0] == 25 && e[2] < 2) joints[e[2]] = offsets[e[3]], stream = e[3], sets = std::max(sets, e[2] + 1u), ++found;
        if (e[1] == 8 && e[0] == 26 && e[2] < 2) weights[e[2]] = offsets[e[3]], ++found;
        offsets[e[3]] += e[0] == 13 ? 8 : 4;
    }
    std::vector<Point> out;
    if (sets == 0 || found != sets * 2) return out;
    out.resize(points.size());
    for (size_t v = 0; v < points.size(); ++v) {
        const uint8_t* vertex = &mesh[c.stream_offset[stream] + v * c.stream_stride[stream]];
        double sum[3] = {}, total = 0;
        for (uint32_t s = 0; s < sets; ++s)
            for (int k = 0; k < 4; ++k) {
                const double w = vertex[weights[s] + k] / 255.0;
                if (w == 0) continue;
                if (vertex[joints[s] + k] >= pose.size()) return {};
                const auto& m = pose[vertex[joints[s] + k]];
                for (int a = 0; a < 3; ++a) sum[a] += w * (double(m[a * 4]) * points[v][0] + double(m[a * 4 + 1]) * points[v][1] + double(m[a * 4 + 2]) * points[v][2] + m[a * 4 + 3]);
                total += w;
            }
        for (int a = 0; a < 3; ++a) out[v][a] = total > 0 ? float(sum[a] / total) : points[v][a];
    }
    return out;
}
// The farthest of the marked points from an index list's surface.
float farthest_from(const std::vector<Point>& points, const std::vector<uint8_t>& marked, const uint16_t* index, uint32_t count) {
    float farthest = 0;
    for (size_t v = 0; v < points.size(); ++v) {
        if (!marked[v]) continue;
        float nearest = INFINITY;
        for (uint32_t k = 0; k < count && nearest > farthest; k += 3)
            nearest = std::min(nearest, triangle_distance2(points[v], points[index[k]], points[index[k + 1]], points[index[k + 2]]));
        farthest = std::max(farthest, nearest);
    }
    return std::sqrt(farthest);
}
// Edges a list draws oftener one way round than the other, by another number than the list it stands for, away from where that
// one ends: a hole nobody made. (Points at the same place are one.)
struct Outline {
    std::map<Point, uint32_t> at;
    std::vector<uint32_t> weld;
    std::vector<uint8_t> border;
    std::map<std::pair<uint32_t, uint32_t>, int> open;
    void count(const uint16_t* index, uint32_t n, int sign, std::map<std::pair<uint32_t, uint32_t>, int>& edges) const {
        for (uint32_t t = 0; t < n; t += 3) {
            const uint32_t v[3] = {weld[index[t]], weld[index[t + 1]], weld[index[t + 2]]};
            if (v[0] == v[1] || v[1] == v[2] || v[0] == v[2]) continue;
            for (int k = 0; k < 3; ++k) {
                const uint32_t a = v[k], b = v[(k + 1) % 3];
                edges[{std::min(a, b), std::max(a, b)}] += a < b ? sign : -sign;
            }
        }
    }
    Outline(const std::vector<Point>& points, const std::vector<uint16_t>& source) : border(points.size(), 0) {
        for (uint32_t v = 0; v < points.size(); ++v) weld.push_back(at.emplace(points[v], v).first->second);
        std::map<std::pair<uint32_t, uint32_t>, int> ways;
        for (size_t t = 0; t < source.size(); t += 3) {
            const uint32_t v[3] = {weld[source[t]], weld[source[t + 1]], weld[source[t + 2]]};
            if (v[0] != v[1] && v[1] != v[2] && v[0] != v[2])
                for (int k = 0; k < 3; ++k) ++ways[{v[k], v[(k + 1) % 3]}];
        }
        for (const auto& [e, n] : ways)
            if (!ways.count({e.second, e.first})) border[e.first] = border[e.second] = 1;
        count(source.data(), uint32_t(source.size()), -1, open);
    }
    uint32_t holes(const uint16_t* index, uint32_t n) const {
        auto edges = open;
        count(index, n, 1, edges);
        uint32_t found = 0;
        for (const auto& [e, k] : edges) found += k != 0 && !(border[e.first] && border[e.second]);
        return found;
    }
};
void quantiles(const char* what, std::vector<float>& v) {
    if (v.empty()) return;
    std::sort(v.begin(), v.end());
    auto at = [&](double q) { return v[size_t(q * double(v.size() - 1))]; };
    std::printf("%s over %zu: median %.3f p90 %.3f p99 %.3f max %.3f; %zu above 1.01\n", what, v.size(), at(.5), at(.9), at(.99), v.back(), size_t(v.end() - std::upper_bound(v.begin(), v.end(), 1.01f)));
}

// The engine's own levels of every mesh: triangles, how far off, from how many metres on that is less than a pixel of `focal`
// pixels a radian -- straight ahead, without what a head may move: what is allowed in the game is less --, how long it took.
// And what the finest one comes to when its chunks of 500 triangles and more are drawn by their trees, to half a pixel, the
// others whole, from so many metres off its middle.
int engines_levels(const char* folder, float focal) {
    double all = 0;
    for (const auto& entry : std::filesystem::directory_iterator(folder)) {
        std::ifstream in(entry.path(), std::ios::binary);
        char magic[8];
        uint32_t count = 0, size = 0;
        in.read(magic, 8).read(reinterpret_cast<char*>(&count), 4).read(reinterpret_cast<char*>(&size), 4);
        if (!in || std::memcmp(magic, "CVRVGRAW", 8) || size != sizeof(CvrVgLodChunk)) continue;
        std::vector<CvrVgLodChunk> chunks(count);
        in.read(reinterpret_cast<char*>(chunks.data()), std::streamsize(size) * count);
        const std::vector<uint8_t> mesh((std::istreambuf_iterator<char>(in)), {});
        float errors[8];
        const auto begin = std::chrono::steady_clock::now();
        const int finest = cvr_vg_lod_errors(mesh.data(), mesh.size(), chunks.data(), count, errors);
        const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - begin).count();
        all += ms;
        std::printf("%-44s %7.1f ms ", entry.path().stem().string().c_str(), ms);
        for (int l = 0; l < 8; ++l) {
            uint32_t triangles = 0;
            for (const auto& c : chunks) triangles += c.lod_mask >> l & 1 ? c.index_count / 3 : 0;
            if (!triangles) continue;
            std::printf(" | %u: %u", l, triangles);
            if (l != finest) std::printf(" off %.1f mm, a pixel at %.0f m", errors[l] * 1000, errors[l] * focal);
        }
        std::printf("\n");
        if (finest < 0) continue;
        std::vector<CvrVgLodChunk> own = chunks;
        float low[3] = {INFINITY, INFINITY, INFINITY}, high[3] = {-INFINITY, -INFINITY, -INFINITY};
        for (auto& c : own) c.wanted = (c.lod_mask >> finest & 1) && c.index_count >= 1500;
        CvrVgTreeResult trees{};
        if (!cvr_vg_tree_build(mesh.data(), mesh.size(), own.data(), count, nullptr, &trees)) continue;
        for (const auto& c : chunks)
            for (int a = 0; a < 3; ++a) low[a] = std::min(low[a], c.quant_offset[a] - c.quant_scale[a]), high[a] = std::max(high[a], c.quant_offset[a] + c.quant_scale[a]);
        std::printf("    the finest by its trees:");
        for (const float metres : {5.f, 10.f, 15.f, 20.f, 30.f, 45.f, 75.f, 100.f}) {
            const CvrVgView view = {{0.5f * (low[0] + high[0]) + metres, 0.5f * (low[1] + high[1]), 0.5f * (low[2] + high[2])}, focal, 0.05f, 0.5f};
            uint32_t drawn = 0, whole = 0;
            for (uint32_t i = 0; i < count; ++i) {
                if (!(own[i].lod_mask >> finest & 1)) continue;
                std::vector<uint8_t> selected(trees.trees[i].cluster_count);
                if (trees.trees[i].status == 1) drawn += cvr_vg_tree_cut(&trees, i, &view, selected.data(), nullptr);
                else whole += own[i].index_count / 3;
            }
            std::printf(" %.0f m %u+%u", metres, drawn, whole);
        }
        std::printf(" | %.0f ms, %u clusters\n", trees.milliseconds, trees.cluster_count);
        cvr_vg_tree_free(trees.handle);
    }
    std::printf("%.0f ms in all\n", all);
    return 0;
}
}  // namespace

int main(int argc, char** argv) {
    if (argc < 2) return std::puts("vg_lod_tool FOLDER [max files]\nvg_lod_tool FOLDER engine FOCAL"), 2;
    if (argc > 3 && !std::strcmp(argv[2], "engine")) return engines_levels(argv[1], std::stof(argv[3]));
    const size_t limit = argc > 2 ? std::stoul(argv[2]) : SIZE_MAX;
    size_t files = 0, wanted = 0, levels = 0, replaced = 0, failures = 0, poses = 0, holed = 0, torn = 0, torn_found = 0;
    std::map<uint32_t, size_t> statuses;
    // triangles left when an error of 1/2000 .. 1/20 of the chunk's extent is allowed
    constexpr float kAllowed[] = {1 / 2000.f, 1 / 1000.f, 1 / 500.f, 1 / 200.f, 1 / 100.f, 1 / 50.f, 1 / 20.f};
    std::array<uint64_t, std::size(kAllowed)> left{};
    uint64_t source = 0;
    double milliseconds = 0;
    std::vector<float> ratios, bent;
    auto fail = [&](const std::filesystem::path& file, uint32_t chunk, uint32_t level, const char* what) {
        if (++failures <= 20) std::printf("FAIL %s chunk %u level %u: %s\n", file.filename().string().c_str(), chunk, level, what);
    };
    for (const auto& entry : std::filesystem::directory_iterator(argv[1])) {
        if (files >= limit) break;
        std::ifstream in(entry.path(), std::ios::binary);
        char magic[8];
        uint32_t count = 0, size = 0;
        in.read(magic, 8).read(reinterpret_cast<char*>(&count), 4).read(reinterpret_cast<char*>(&size), 4);
        if (!in || std::memcmp(magic, "CVRVGRAW", 8) || size != sizeof(CvrVgLodChunk)) continue;
        std::vector<CvrVgLodChunk> chunks(count);
        in.read(reinterpret_cast<char*>(chunks.data()), std::streamsize(size) * count);
        std::vector<uint8_t> mesh((std::istreambuf_iterator<char>(in)), {});
        ++files;
        CvrVgLodResult r{};
        if (!cvr_vg_lod_build(mesh.data(), mesh.size(), chunks.data(), count, &r)) {
            fail(entry.path(), 0, 0, "no result");
            continue;
        }
        milliseconds += r.milliseconds;
        for (uint32_t i = 0; i < count; ++i) {
            const CvrVgLodChunk& c = chunks[i];
            const CvrVgLodChain& chain = r.chains[i];
            if (!c.wanted) continue;
            ++wanted;
            if (chain.status == 1 || chain.status == 2) {
                float extent = 0;
                for (int a = 0; a < 3; ++a) extent = std::max(extent, chain.bounds_max[a] - chain.bounds_min[a]);
                source += c.index_count / 3;
                for (size_t k = 0; k < std::size(kAllowed); ++k) {
                    uint32_t n = c.index_count;
                    for (uint32_t l = 0; l < chain.level_count && r.levels[chain.level_offset + l].error <= kAllowed[k] * extent; ++l) n = r.levels[chain.level_offset + l].index_count;
                    left[k] += n / 3;
                }
            }
            ++statuses[chain.status];
            if (c.vertex_factory == 5 || c.vertex_factory == 6) {  // what they wear, by name: it is close to the eyes
                std::printf("  garment %s chunk %u replaces %u status %u: %u triangles, half %.3f, levels", entry.path().filename().string().c_str(), i, c.replaces, chain.status, c.index_count / 3, c.quant_scale[0]);
                for (uint32_t l = 0; l < chain.level_count; ++l) std::printf(" %u:%.2fmm", r.levels[chain.level_offset + l].index_count / 3, r.levels[chain.level_offset + l].error * 1000);
                std::printf("\n");
            }
            if (chain.status != 1) continue;
            if (c.replaces) ++replaced;
            std::vector<uint8_t> drawn(65536, 0);
            uint32_t vertices = 0;
            for (uint32_t k = 0; k < c.index_count; ++k) {
                uint16_t v;
                std::memcpy(&v, &mesh[c.index_offset + size_t(k) * 2], 2);
                drawn[v] = 1;
                vertices = std::max<uint32_t>(vertices, v + 1u);
            }
            const std::vector<Point> points = positions(mesh, c, vertices);
            // a vertex of nothing but triangles without an area is not to be seen
            std::fill(drawn.begin(), drawn.end(), uint8_t(0));
            std::vector<uint8_t> used(65536, 0);
            for (uint32_t k = 0; k < c.index_count; k += 3) {
                uint16_t v[3];
                std::memcpy(v, &mesh[c.index_offset + size_t(k) * 2], 6);
                for (uint16_t i : v) used[i] = 1;
                if (triangle_distance2(points[v[0]], points[v[1]], points[v[2]], points[v[2]]) > 0 && triangle_distance2(points[v[1]], points[v[0]], points[v[2]], points[v[2]]) > 0 &&
                    triangle_distance2(points[v[2]], points[v[0]], points[v[1]], points[v[1]]) > 0)
                    for (uint16_t i : v) drawn[i] = 1;
            }
            // the poses the game drew it in lie beside it: MESH_CHUNK_n.pose
            std::vector<std::vector<Point>> bodies;
            for (int k = 0; k < 4; ++k) {
                const uint32_t own = c.replaces ? c.replaces - 1 : i;
                std::ifstream file(entry.path().parent_path() / (entry.path().filename().string().substr(0, 16) + "_" + std::to_string(own) + "_" + std::to_string(k) + ".pose"), std::ios::binary);
                const std::vector<char> raw((std::istreambuf_iterator<char>(file)), {});
                std::vector<std::array<float, 12>> pose(raw.size() / 48);
                if (pose.empty()) continue;
                std::memcpy(pose.data(), raw.data(), pose.size() * 48);
                bodies.push_back(posed(mesh, c, points, pose));
                if (bodies.back().empty()) bodies.pop_back();
            }
            poses += bodies.size();
            uint32_t before = c.index_count;
            float error = 0;
            std::vector<uint16_t> own(c.index_count / (chain.mirrored_half ? 2 : 1));
            std::memcpy(own.data(), &mesh[c.index_offset], own.size() * 2);
            const Outline outline(points, own);
            // the control: the chunk without one of its triangles that lies inside of it
            for (size_t t = 0; t < own.size(); t += 3) {
                const uint32_t v[3] = {outline.weld[own[t]], outline.weld[own[t + 1]], outline.weld[own[t + 2]]};
                if (v[0] == v[1] || v[1] == v[2] || v[0] == v[2] || outline.border[v[0]] || outline.border[v[1]] || outline.border[v[2]]) continue;
                std::vector<uint16_t> less = own;
                less.erase(less.begin() + std::ptrdiff_t(t), less.begin() + std::ptrdiff_t(t) + 3);
                ++torn, torn_found += outline.holes(less.data(), uint32_t(less.size())) != 0;
                break;
            }
            for (uint32_t l = 0; l < chain.level_count; ++l) {
                const CvrVgLodLevel& level = r.levels[chain.level_offset + l];
                const uint16_t* index = r.indices + level.first_index;
                ++levels;
                if (level.index_count == 0 || level.index_count % 3 || uint64_t(level.first_index) + level.index_count > r.index_count) {
                    fail(entry.path(), i, l, "index count");
                    continue;
                }
                if (level.index_count >= before) fail(entry.path(), i, l, "not fewer triangles");
                if (!(level.error >= error) || !std::isfinite(level.error)) fail(entry.path(), i, l, "error shrinks");
                before = level.index_count;
                error = level.error;
                if (std::any_of(index, index + level.index_count, [&](uint16_t v) { return !used[v]; })) fail(entry.path(), i, l, "a vertex the chunk does not draw");
                if (c.two_sided) {
                    const uint32_t half = level.index_count / 2;
                    bool same = level.index_count % 6 == 0;
                    for (uint32_t k = 0; same && k < half; k += 3) same = index[k] == index[half + k] && index[k + 1] == index[half + k + 2] && index[k + 2] == index[half + k + 1];
                    if (!same) fail(entry.path(), i, l, "halves differ");
                }
                if (const uint32_t n = outline.holes(index, level.index_count / (chain.mirrored_half ? 2 : 1))) {
                    ++holed;
                    if (holed <= 10) std::printf("  %s chunk %u level %u of %u: %u edges open that are not in the chunk, claimed error %g of %g\n", entry.path().filename().string().c_str(), i, l, chain.level_count, n, level.error, c.quant_scale[0] * 2);
                    fail(entry.path(), i, l, "a hole");
                }
                if (uint64_t(vertices) * level.index_count > 150'000'000 || level.error <= 0) continue;
                const float ratio = farthest_from(points, drawn, index, level.index_count) / level.error;
                if (ratio > 1.01f) std::printf("  %s chunk %u level %u: %u indices, distance %g, claimed %g, extent %g\n", entry.path().filename().string().c_str(), i, l, level.index_count, ratio * level.error, level.error, c.quant_scale[0]);
                ratios.push_back(ratio);
                for (size_t k = 0; k < bodies.size(); ++k) {
                    const float r2 = farthest_from(bodies[k], drawn, index, level.index_count) / level.error;
                    if (r2 > 2) std::printf("  %s chunk %u vf %u pose %zu level %u: %u of %u indices, posed distance %g, claimed %g, extent %g\n", entry.path().filename().string().c_str(), i, c.vertex_factory, k, l, level.index_count, c.index_count, r2 * level.error, level.error, c.quant_scale[0] * 2);
                    bent.push_back(r2);
                    if (r2 > 1.01f) fail(entry.path(), i, l, "further off in a pose than claimed");
                }
            }
        }
        cvr_vg_lod_free(r.handle);
    }
    std::printf("%zu files, %zu chunks (", files, wanted);
    for (auto [s, n] : statuses) std::printf(" status %u: %zu", s, n);
    std::printf(" ), %zu of them replaced lists, %zu levels, %zu failures\n", replaced, levels, failures);
    std::printf("%llu triangles, %.1f s; left with an error of extent /2000 /1000 /500 /200 /100 /50 /20:", (unsigned long long)source, milliseconds / 1000);
    for (uint64_t n : left) std::printf(" %.1f%%", 100.0 * double(n) / double(std::max<uint64_t>(source, 1)));
    std::printf("\n");
    std::printf("%zu levels with an edge open that is not in the chunk; control: %zu of %zu chunks without one triangle found\n", holed, torn_found, torn);
    if (torn_found != torn) ++failures;
    quantiles("largest vertex distance / claimed error, levels as stored", ratios);
    std::printf("%zu poses\n", poses);
    quantiles("the same, levels as posed", bent);
    return failures ? 1 : 0;
}
