// Tests of the LOD chain builder (vg_lod_chain.cpp) on meshes in the engine's own layout.
#include "vg_lod_chain.h"

extern "C" int cvr_vgg_unpack(const uint8_t* packed, uint64_t bytes, uint32_t* page);

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <set>
#include <vector>

namespace {

int failures = 0;
#define CHECK(condition, what)                                                    \
    do {                                                                          \
        if (!(condition)) ++failures, std::printf("[FAIL] line %d: %s\n", __LINE__, what); \
    } while (0)

using Point = std::array<float, 3>;

// A mesh buffer: positions in stream 0 (Short4N over [-1, 1] x the scale), joints and weights in stream 1.
struct Mesh {
    static constexpr float kScale = 10.0f;
    std::vector<uint8_t> bytes;
    std::vector<CvrVgLodChunk> chunks;

    void append(const void* data, size_t n) {
        const auto* p = static_cast<const uint8_t*>(data);
        bytes.insert(bytes.end(), p, p + n);
        bytes.resize((bytes.size() + 15) & ~size_t(15));
    }
    CvrVgLodChunk& add(const std::vector<Point>& points, const std::vector<uint16_t>& indices, const std::vector<std::array<uint8_t, 8>>& skin = {}) {
        CvrVgLodChunk c{};
        c.stream_offset[0] = uint32_t(bytes.size());
        c.stream_stride[0] = 8;
        std::vector<std::array<int16_t, 4>> packed;
        for (const Point& p : points) {
            std::array<int16_t, 4> q{};
            for (int a = 0; a < 3; ++a) q[a] = int16_t(std::lround(p[a] / kScale * 32767.0f));
            packed.push_back(q);
        }
        append(packed.data(), packed.size() * 8);
        const uint8_t position[5] = {13, 1, 0, 0, 0};
        std::memcpy(c.elements, position, 5);
        if (!skin.empty()) {
            c.stream_offset[1] = uint32_t(bytes.size());
            c.stream_stride[1] = 8;
            append(skin.data(), skin.size() * 8);
            const uint8_t joints[10] = {25, 7, 0, 1, 0, 26, 8, 0, 1, 0};
            std::memcpy(c.elements + 5, joints, 10);
        }
        c.index_offset = uint32_t(bytes.size());
        c.index_count = uint32_t(indices.size());
        append(indices.data(), indices.size() * 2);
        for (int a = 0; a < 4; ++a) c.quant_scale[a] = kScale;
        c.lod_mask = 1;
        c.vertex_factory = 2;
        c.wanted = 1;
        chunks.push_back(c);
        return chunks.back();
    }
};

struct Built {
    CvrVgLodResult r{};
    explicit Built(const Mesh& m) { CHECK(cvr_vg_lod_build(m.bytes.data(), m.bytes.size(), m.chunks.data(), uint32_t(m.chunks.size()), &r) == 1, "a result"); }
    ~Built() { cvr_vg_lod_free(r.handle); }
    Built(const Built&) = delete;
    std::vector<uint16_t> level(uint32_t chunk, uint32_t l) const {
        const CvrVgLodLevel& v = r.levels[r.chains[chunk].level_offset + l];
        return {r.indices + v.first_index, r.indices + v.first_index + v.index_count};
    }
    float error(uint32_t chunk, uint32_t l) const { return r.levels[r.chains[chunk].level_offset + l].error; }
};

// (n + 1)^2 points over [x0, x0 + 2] x [-1, 1] with a height.
template <class Height>
void grid(int n, float x0, Height height, std::vector<Point>& points, std::vector<uint16_t>& indices) {
    for (int j = 0; j <= n; ++j)
        for (int i = 0; i <= n; ++i) {
            const float x = x0 + 2.0f * float(i) / float(n), y = -1.0f + 2.0f * float(j) / float(n);
            points.push_back({x, y, height(x, y)});
        }
    for (int j = 0; j < n; ++j)
        for (int i = 0; i < n; ++i) {
            const auto v = [&](int a, int b) { return uint16_t((j + b) * (n + 1) + i + a); };
            for (uint16_t k : {v(0, 0), v(1, 0), v(1, 1), v(0, 0), v(1, 1), v(0, 1)}) indices.push_back(k);
        }
}

float segment(const Point& p, const Point& a, const Point& b) {
    double ab = 0, ap = 0;
    for (int i = 0; i < 3; ++i) ab += double(b[i] - a[i]) * (b[i] - a[i]), ap += double(p[i] - a[i]) * (b[i] - a[i]);
    const double t = ab > 0 ? std::clamp(ap / ab, 0.0, 1.0) : 0;
    double sum = 0;
    for (int i = 0; i < 3; ++i) sum += std::pow(p[i] - a[i] - t * (b[i] - a[i]), 2.0);
    return float(std::sqrt(sum));
}
// An upper bound of the distance to a triangle, close enough for a test: the nearest of many points of it.
float to_surface(const Point& p, const std::vector<Point>& points, const std::vector<uint16_t>& t) {
    float best = 1e9f;
    for (size_t k = 0; k < t.size(); k += 3) {
        const Point &a = points[t[k]], &b = points[t[k + 1]], &c = points[t[k + 2]];
        for (int s = 0; s <= 32; ++s) {
            Point q;
            for (int i = 0; i < 3; ++i) q[i] = b[i] + (c[i] - b[i]) * float(s) / 32.0f;
            best = std::min(best, segment(p, a, q));
        }
    }
    return best;
}

void levels_shrink_and_keep_their_error() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(24, -1, [](float x, float y) { return 0.15f * std::sin(5 * x) * std::cos(4 * y); }, points, indices);
    Mesh m;
    m.add(points, indices);
    const Built b(m);
    CHECK(b.r.chains[0].status == 1 && b.r.chains[0].level_count >= 3, "a curved grid has levels");
    size_t before = indices.size();
    float error = 0;
    for (uint32_t l = 0; l < b.r.chains[0].level_count; ++l) {
        const auto t = b.level(0, l);
        CHECK(t.size() % 3 == 0 && !t.empty() && t.size() < before, "fewer whole triangles a level");
        CHECK(b.error(0, l) >= error, "errors grow");
        before = t.size(), error = b.error(0, l);
        float farthest = 0;
        for (const Point& p : points) farthest = std::max(farthest, to_surface(p, points, t));
        CHECK(farthest <= error * 1.02f + 0.004f, "no vertex is farther from a level than its error");
    }
}

void a_spike_is_not_free() {
    // A needle on a plate: its vertices lie in the planes of its own faces, a plane metric prunes it for nothing.
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(12, -1, [](float, float) { return 0.0f; }, points, indices);
    const auto base = uint16_t(points.size());
    for (Point p : {Point{0, 0, 0}, Point{0.01f, 0, 0}, Point{0, 0.01f, 0}, Point{0, 0, 3}}) points.push_back(p);
    for (int k : {0, 1, 3, 1, 2, 3, 2, 0, 3}) indices.push_back(uint16_t(base + k));
    Mesh m;
    m.add(points, indices);
    const Built b(m);
    for (uint32_t l = 0; l < b.r.chains[0].level_count; ++l) {
        const auto t = b.level(0, l);
        const bool kept = std::find(t.begin(), t.end(), uint16_t(base + 3)) != t.end();
        CHECK(kept || b.error(0, l) >= 2.9f, "a level without the needle says so");
    }
}

void shared_borders_stay() {
    // Two chunks of one LOD that meet at x = 1.
    const auto height = [](float x, float y) { return 0.1f * std::sin(6 * x + 3 * y); };
    Mesh m;
    std::vector<std::vector<Point>> points(2);
    for (int k = 0; k < 2; ++k) {
        std::vector<uint16_t> indices;
        grid(16, k == 0 ? -1.0f : 1.0f, height, points[k], indices);
        m.add(points[k], indices);
    }
    const Built b(m);
    for (uint32_t k = 0; k < 2; ++k) {
        std::set<uint16_t> seam;
        for (uint16_t v = 0; v < points[k].size(); ++v)
            if (std::fabs(points[k][v][0] - 1.0f) < 1e-4f) seam.insert(v);
        CHECK(seam.size() == 17 && b.r.chains[k].level_count > 0, "the seam and levels");
        for (uint32_t l = 0; l < b.r.chains[k].level_count; ++l) {
            const auto t = b.level(k, l);
            const std::set<uint16_t> drawn(t.begin(), t.end());
            CHECK(std::includes(drawn.begin(), drawn.end(), seam.begin(), seam.end()), "every level keeps the seam's vertices");
        }
    }
}

void two_sided_halves() {
    std::vector<Point> points;
    std::vector<uint16_t> front;
    grid(16, -1, [](float x, float) { return 0.05f * x * x; }, points, front);
    std::vector<uint16_t> both = front;
    for (size_t t = 0; t < front.size(); t += 3)
        for (size_t k : {t, t + 2, t + 1}) both.push_back(front[k]);
    Mesh m;
    m.add(points, both).two_sided = 1;
    std::vector<uint16_t> other = front;
    other.insert(other.end(), front.begin(), front.end());
    m.add(points, other).two_sided = 1;
    const Built b(m);
    CHECK(b.r.chains[0].status == 1 && b.r.chains[0].mirrored_half == 1, "mirrored halves are found");
    for (uint32_t l = 0; l < b.r.chains[0].level_count; ++l) {
        const auto t = b.level(0, l);
        const size_t half = t.size() / 2;
        bool same = t.size() % 6 == 0;
        for (size_t k = 0; same && k < half; k += 3) same = t[k] == t[half + k] && t[k + 1] == t[half + k + 2] && t[k + 2] == t[half + k + 1];
        CHECK(same, "half a level is one side of it");
    }
    CHECK(b.r.chains[1].status == 3, "halves that are not each other's back are left alone");
}

void replaced_lists() {
    std::vector<Point> points;
    std::vector<uint16_t> own;
    grid(16, -1, [](float x, float y) { return 0.05f * x * y; }, points, own);
    const auto with = [&](std::vector<uint16_t> list) {
        Mesh m;
        m.add(points, own).wanted = 0;
        CvrVgLodChunk c = m.chunks[0];
        c.index_offset = uint32_t(m.bytes.size());
        c.index_count = uint32_t(list.size());
        c.replaces = 1;
        c.wanted = 1;
        m.append(list.data(), list.size() * 2);
        m.chunks.push_back(c);
        return Built(m).r.chains[1].status;
    };
    std::vector<uint16_t> part(own.begin(), own.begin() + own.size() / 2);
    CHECK(with(part) == 1, "a part of the chunk's triangles");
    std::vector<uint16_t> room = part;
    room.resize(own.size(), 0);
    CHECK(with(room) == 3, "a list with room to spare is left alone");
    std::vector<uint16_t> foreign = part;
    foreign[0] = uint16_t(points.size() - 1);
    CHECK(with(foreign) == 3, "a triangle the chunk does not have");
}

void bad_input() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(8, -1, [](float, float) { return 0.0f; }, points, indices);
    const auto status = [&](auto&& break_it) {
        Mesh m;
        m.add(points, indices);
        break_it(m);
        return Built(m).r.chains[0].status;
    };
    CHECK(status([](Mesh& m) { m.chunks[0].index_count -= 1; }) == 3, "not whole triangles");
    CHECK(status([](Mesh& m) { m.chunks[0].index_offset = uint32_t(m.bytes.size()); }) == 3, "indices past the buffer");
    CHECK(status([](Mesh& m) { m.chunks[0].stream_offset[0] = uint32_t(m.bytes.size()) - 64; }) == 3, "vertices past the buffer");
    CHECK(status([](Mesh& m) { m.chunks[0].elements[0] = 1; }) == 3, "another position format");
    CHECK(status([](Mesh& m) { m.chunks[0].quant_scale[1] = INFINITY; }) == 3, "positions that are not numbers");
    CHECK(status([](Mesh& m) { m.chunks[0].wanted = 0; }) == 0, "a chunk nobody asked for");
}

// Every triangle is a point: the simplifier leaves none of them.
void triangles_without_an_area() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    for (int t = 0; t < 32; ++t)
        for (int k = 0; k < 3; ++k) {
            indices.push_back(uint16_t(points.size()));
            points.push_back({0, t * 0.1f, 1});
        }
    Mesh m;
    m.add(points, indices);
    const Built b(m);
    CHECK(b.r.chains[0].status == 2 && b.r.chains[0].level_count == 0, "nothing to gain where nothing has an area");
}

void joints_hold_their_vertices() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(16, -1, [](float x, float y) { return 0.2f * x * y; }, points, indices);
    std::vector<std::array<uint8_t, 8>> skin;
    for (const Point& p : points) {
        const uint8_t w = uint8_t(std::lround((p[0] + 1) * 127.0f));
        skin.push_back({3, 9, 200, 0, w, uint8_t(255 - w), 0, 0});  // joint 200 moves nothing
    }
    Mesh m;
    m.add(points, indices, skin);
    // a list in the chunk's place, of one of its triangles and room for all others: they are as far as all of them are
    CvrVgLodChunk list = m.chunks[0];
    std::vector<uint16_t> room(indices.begin(), indices.begin() + 3);
    room.resize(indices.size(), 0);
    list.index_offset = uint32_t(m.bytes.size());
    list.replaces = 1;
    m.append(room.data(), room.size() * 2);
    m.chunks.push_back(list);
    const Built b(m);
    CHECK(b.r.chains[1].status == 3 && b.r.chains[1].level_count == 0 && b.r.chains[1].joint_count == 2, "a list with room to spare has joints and no levels");
    for (uint32_t j = 0; j < std::min(b.r.chains[0].joint_count, b.r.chains[1].joint_count); ++j)
        CHECK(b.r.joints[b.r.chains[1].joint_offset + j].radius == b.r.joints[b.r.chains[0].joint_offset + j].radius, "which hold all the chunk's vertices");
    for (int a = 0; a < 3; ++a) CHECK(b.r.chains[1].bounds_min[a] == b.r.chains[0].bounds_min[a] && b.r.chains[1].bounds_max[a] == b.r.chains[0].bounds_max[a], "as its box does");
    const CvrVgLodChain& c = b.r.chains[0];
    CHECK(c.joint_count == 2, "the joints with a weight");
    for (uint32_t j = c.joint_offset; j < c.joint_offset + c.joint_count; ++j) {
        const CvrVgLodJoint& joint = b.r.joints[j];
        CHECK(joint.joint == 3 || joint.joint == 9, "a joint of the mesh");
        for (size_t v = 0; v < points.size(); ++v) {
            if (skin[v][joint.joint == 3 ? 4 : 5] == 0) continue;
            float sum = 0;
            for (int a = 0; a < 3; ++a) sum += (points[v][a] - joint.center[a]) * (points[v][a] - joint.center[a]);
            CHECK(std::sqrt(sum) <= joint.radius + 1e-3f, "a vertex outside its joint's sphere");
        }
    }
}

void the_engines_levels_say_what_they_lost() {
    // a plate of 2 x 2 m with a stud of 0.3 m on it, in two chunks; its second level has no stud, its third a corner less
    const std::vector<Point> plate = {{-1, -1, 0}, {1, -1, 0}, {1, 1, 0}, {-1, 1, 0}};
    const std::vector<uint16_t> square = {0, 1, 2, 0, 2, 3};
    const std::vector<Point> stud = {{-0.1f, -0.1f, 0}, {0.1f, -0.1f, 0}, {0, 0.1f, 0}, {0, 0, 0.3f}};
    const std::vector<uint16_t> cone = {0, 1, 3, 1, 2, 3, 2, 0, 3};
    Mesh m;
    m.add(plate, square).lod_mask = 1 | 2;
    m.add(stud, cone).lod_mask = 1;
    m.add(plate, {0, 1, 2}).lod_mask = 4;
    float e[8];
    const auto ask = [&](const Mesh& mesh) { return cvr_vg_lod_errors(mesh.bytes.data(), mesh.bytes.size(), mesh.chunks.data(), uint32_t(mesh.chunks.size()), e); };
    const float radius = 0.5f * std::sqrt(4 + 4 + 0.09f);
    CHECK(ask(m) == 0 && e[0] == 0 && e[3] == 0, "the finest one, and what is none");
    // (more than a 20th of the radius is not told apart)
    CHECK(std::fabs(e[1] - radius * 0.05f) < 1e-4f && e[2] == e[1], "a stud and a corner are missed");
    // a stud of 3 cm is told as it is, from either side it is missing
    for (int side = 0; side < 2; ++side) {
        Mesh low;
        std::vector<Point> small = stud;
        small[3][2] = 0.03f;
        low.add(plate, square).lod_mask = 1 | 2;
        low.add(small, cone).lod_mask = side ? 2 : 1;
        CHECK(ask(low) == 0 && e[1] > 0.0299f && e[1] < 0.0312f, "a small one is as large as it is");
    }
    // the same surface cut in another way, in other chunks, is the same
    Mesh same;
    same.add(plate, square).lod_mask = 1;
    same.add(plate, {0, 1, 3}).lod_mask = 2;
    same.add(plate, {1, 2, 3}).lod_mask = 2;
    CHECK(ask(same) == 0 && e[1] <= 1e-5f, "another triangulation");
    // a hollow of 4 cm in the middle of a plate that the level goes straight across: none of its corners is off
    Mesh hollow;
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    for (int y = 0; y <= 20; ++y)
        for (int x = 0; x <= 20; ++x) points.push_back({-1 + x * 0.1f, -1 + y * 0.1f, x > 5 && x < 15 && y > 5 && y < 15 ? -0.04f : 0.0f});
    for (int y = 0; y < 20; ++y)
        for (int x = 0; x < 20; ++x) {
            const auto at = [&](int i, int j) { return uint16_t((y + j) * 21 + x + i); };
            indices.insert(indices.end(), {at(0, 0), at(1, 0), at(1, 1), at(0, 0), at(1, 1), at(0, 1)});
        }
    hollow.add(points, indices).lod_mask = 1;
    hollow.add(plate, square).lod_mask = 2;
    CHECK(ask(hollow) == 0 && std::fabs(e[1] - 0.04f) < 1e-3f, "what lies under a level's triangles");
    // a list with both sides; a level that begins at the second; one that cannot be read; no level at all
    Mesh both;
    both.add(plate, {0, 1, 2, 0, 2, 3, 0, 2, 1, 0, 3, 2}).lod_mask = 2;
    both.chunks.back().two_sided = 1;
    both.add(plate, square).lod_mask = 4;
    CHECK(ask(both) == 1 && e[2] <= 1e-5f, "both sides, from the second level on");
    m.chunks[2].index_count = 4;
    CHECK(ask(m) == 0 && e[1] > 0 && e[2] < 0, "a level that cannot be read is not known");
    m.chunks[1].index_offset = uint32_t(m.bytes.size());
    CHECK(ask(m) == 0 && e[1] < 0 && e[2] < 0, "nor is anything without the finest");
    for (auto& c : m.chunks) c.lod_mask = 0;
    CHECK(ask(m) == -1, "no level");
}

}  // namespace

// A garment is pushed out over what is under it: its joints' spheres hold it there too, and no other mesh's grow.
void garments_are_held_where_they_are_pushed() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(16, -1, [](float, float) { return 0.0f; }, points, indices);
    const std::vector<std::array<uint8_t, 8>> skin(points.size(), {3, 0, 0, 0, 255, 0, 0, 0});
    std::vector<std::array<uint16_t, 4>> extra(points.size());
    for (size_t v = 0; v < extra.size(); ++v) extra[v] = {0, 0, uint16_t(v % 2 ? 0xB400 : 0x3000), 0x3C00};  // -0.25 and 0.125 along z
    float radius[2];
    for (const uint32_t factory : {5u, 3u}) {
        Mesh m;
        CvrVgLodChunk& c = m.add(points, indices, skin);
        c.vertex_factory = factory;
        c.stream_offset[4] = uint32_t(m.bytes.size());
        c.stream_stride[4] = 8;
        const uint8_t element[5] = {5, 16, 0, 4, 0};
        std::memcpy(c.elements + 15, element, 5);
        m.append(extra.data(), extra.size() * 8);
        const Built b(m);
        CHECK(b.r.chains[0].joint_count == 1, "one joint");
        const CvrVgLodJoint& joint = b.r.joints[b.r.chains[0].joint_offset];
        radius[factory == 3] = joint.radius;
        for (size_t v = 0; v < points.size() && factory == 5; ++v) {
            const float z = points[v][2] + 4.5f * (v % 2 ? -0.25f : 0.125f) - joint.center[2];
            const float x = points[v][0] - joint.center[0], y = points[v][1] - joint.center[1];
            CHECK(std::sqrt(x * x + y * y + z * z) <= joint.radius + 1e-3f, "a pushed vertex outside its joint's sphere");
        }
    }
    CHECK(radius[0] > radius[1] + 1.0f, "only the garment's sphere grows");
}

// Levels for a garment: of a flat sheet pushed out evenly as few triangles are left as without the push; where neighbours are
// pushed ever so differently every level says by how much that is off; and one whose push nobody can read has none.
void garments_count_what_pushes_them() {
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    grid(32, -1, [](float, float) { return 0.0f; }, points, indices);
    const std::vector<std::array<uint8_t, 8>> skin(points.size(), {3, 0, 0, 0, 255, 0, 0, 0});
    const auto build = [&](int kind) {
        std::vector<std::array<uint16_t, 4>> extra(points.size());
        for (size_t v = 0; v < extra.size(); ++v) extra[v] = {0, 0, uint16_t(kind == 0 ? 0 : kind == 1 ? 0x1400 : v % 2 ? 0x9400 : 0x1400), 0};    // 0.00098 along z, or against it
        if (kind == 4) extra[7][0] = 0x7E00;    // no number
        Mesh m;
        CvrVgLodChunk& c = m.add(points, indices, skin);
        c.vertex_factory = kind == 5 ? 3 : 6;
        c.stream_offset[4] = uint32_t(m.bytes.size());
        c.stream_stride[4] = 8;
        const uint8_t element[5] = {5, uint8_t(kind == 3 ? 17 : 16), 0, 4, 0};
        std::memcpy(c.elements + 15, element, 5);
        m.append(extra.data(), extra.size() * 8);
        const Built b(m);
        const CvrVgLodChain& chain = b.r.chains[0];
        std::vector<std::pair<uint32_t, float>> out;
        for (uint32_t l = 0; l < chain.level_count; ++l) out.push_back({b.r.levels[chain.level_offset + l].index_count, b.error(0, l)});
        CHECK((chain.status == 1) == !out.empty() && chain.joint_count == 1, "levels or none, and where it is");
        return out;
    };
    const auto flat = build(0), even = build(1), uneven = build(2);
    CHECK(!flat.empty() && !even.empty() && !uneven.empty(), "levels");
    CHECK(even.back().first <= indices.size() / 20 && flat.back().first <= indices.size() / 20, "a flat sheet needs few triangles");
    CHECK(flat == build(5), "nothing pushes it: the levels of any other mesh");
    // half of 2.5 pushes over 2 cm: an edge of a level moves that much of its length apart
    CHECK(even.front().second > flat.front().second, "how much of the push it gets is not known");
    for (const auto& l : uneven) CHECK(l.second >= 3 * 4.5f * 0.00098f * 0.9f, "neighbours that are pushed apart");
    CHECK(build(3).empty() && build(4).empty(), "a push nobody can read");
}

// A straight strip with a joint for every tie is flat as it is stored, and a curve once its joints turn.
void joints_keep_a_bend() {
    Mesh m;
    std::vector<Point> points;
    std::vector<uint16_t> indices;
    std::vector<std::array<uint8_t, 8>> skin;
    constexpr int kTies = 33;
    for (int i = 0; i < kTies; ++i)
        for (float x : {-0.1f, 0.1f}) {
            points.push_back({x, -1.0f + 2.0f * float(i) / (kTies - 1), 0});
            skin.push_back({uint8_t(i), 0, 0, 0, 255, 0, 0, 0});
        }
    for (uint16_t i = 0; i + 1 < kTies; ++i)
        for (uint16_t k : {0, 1, 2, 1, 3, 2}) indices.push_back(uint16_t(i * 2 + k));
    m.add(points, indices, skin);
    Mesh stiff;
    stiff.add(points, indices);
    const Built b(m), flat(stiff);
    const CvrVgLodChain &bent = b.r.chains[0], &rigid = flat.r.chains[0];
    CHECK(rigid.status == 1 && flat.r.levels[rigid.level_offset].index_count <= 12, "a flat strip without joints is two triangles");
    // turned about the start of the strip, further with every tie
    std::vector<Point> curve;
    float at[2] = {0, 0};
    for (int i = 0; i < kTies; ++i) {
        const float angle = 0.05f * float(i), step = 2.0f / (kTies - 1);
        for (float x : {-0.1f, 0.1f}) curve.push_back({at[0] + x * std::cos(angle), at[1] + x * std::sin(angle), 0});
        at[0] -= step * std::sin(angle + 0.025f), at[1] += step * std::cos(angle + 0.025f);
    }
    for (uint32_t l = 0; l < bent.level_count; ++l) {
        const std::vector<uint16_t> level = b.level(0, l);
        float farthest = 0;
        for (const Point& p : curve) farthest = std::max(farthest, to_surface(p, curve, level));
        CHECK(farthest <= b.error(0, l) * 1.5f, "a bend is part of the error");
    }
}

// The distance to a triangle (Ericson, Real-Time Collision Detection 5.1.5), and to the nearest of a list.
double to_triangle(const std::array<double, 3>& p, const Point& a, const Point& b, const Point& c) {
    std::array<double, 3> ab, ac, ap;
    for (int i = 0; i < 3; ++i) ab[i] = double(b[i]) - a[i], ac[i] = double(c[i]) - a[i], ap[i] = p[i] - a[i];
    const auto dot = [](const auto& x, const auto& y) { return x[0] * y[0] + x[1] * y[1] + x[2] * y[2]; };
    const auto from = [&](double v, double w) {
        double sum = 0;
        for (int i = 0; i < 3; ++i) sum += std::pow(ap[i] - v * ab[i] - w * ac[i], 2.0);
        return std::sqrt(sum);
    };
    const double d1 = dot(ab, ap), d2 = dot(ac, ap), aa = dot(ab, ab), bb = dot(ac, ac), m = dot(ab, ac);
    if (d1 <= 0 && d2 <= 0) return from(0, 0);
    const double d3 = d1 - aa, d4 = d2 - m, d5 = d1 - m, d6 = d2 - bb;
    if (d3 >= 0 && d4 <= d3) return from(1, 0);
    const double vc = d1 * d4 - d3 * d2;
    if (vc <= 0 && d1 >= 0 && d3 <= 0) return from(d1 / (d1 - d3), 0);
    if (d6 >= 0 && d5 <= d6) return from(0, 1);
    const double vb = d5 * d2 - d1 * d6;
    if (vb <= 0 && d2 >= 0 && d6 <= 0) return from(0, d2 / (d2 - d6));
    const double va = d3 * d6 - d5 * d4;
    if (va <= 0 && d4 - d3 >= 0 && d5 - d6 >= 0) {
        const double w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return from(1 - w, w);
    }
    const double all = va + vb + vc;
    return all > 0 ? from(vb / all, vc / all) : from(0, 0);
}
// The farthest any of many points of `from`'s triangles is from `to`: n (n + 1) / 2 points a triangle, its corners among them.
double one_way(const std::vector<Point>& points, const std::vector<uint16_t>& from, const std::vector<uint16_t>& to, int n) {
    double farthest = 0;
    for (size_t t = 0; t < from.size(); t += 3)
        for (int i = 0; i < n; ++i)
            for (int j = 0; j < n - i; ++j) {
                const double v = double(i) / (n - 1), w = double(j) / (n - 1);
                std::array<double, 3> q;
                for (int k = 0; k < 3; ++k) q[k] = points[from[t]][k] * (1 - v - w) + points[from[t + 1]][k] * v + points[from[t + 2]][k] * w;
                double nearest = 1e9;
                for (size_t k = 0; k < to.size() && nearest > farthest; k += 3) nearest = std::min(nearest, to_triangle(q, points[to[k]], points[to[k + 1]], points[to[k + 2]]));
                farthest = std::max(farthest, nearest);
            }
    return farthest;
}

// The error a level says is an upper bound of how far it is off: a much closer look finds nothing farther, 190 points a
// triangle, both ways, on surfaces with narrow peaks and pits. (It was a sample once, the source's vertices and the middles
// of the new triangles and of their edges: 49 of these 85 levels were farther off in between, by up to 1.5 times.)
void a_closer_look_at_what_was_sampled() {
    double worst = 0, worst_peak = 0;
    int levels = 0, over = 0;
    for (int seed = 0; seed < 12; ++seed) {
        std::vector<Point> points;
        std::vector<uint16_t> indices;
        uint32_t state = 77u + uint32_t(seed) * 7919u;
        const auto next = [&] { return float((state = state * 1664525u + 1013904223u) >> 8) / float(1u << 24); };
        // some a grid step wide, up and down, on a plate that is bent more or less
        std::vector<std::array<float, 4>> peaks;
        for (int i = 0; i < 6; ++i) peaks.push_back({next() * 1.6f - 0.8f, next() * 1.6f - 0.8f, (next() - 0.5f) * 0.5f, 0.05f + 0.1f * next()});
        const float bend = 0.02f * float(seed);
        grid(20, -1, [&](float x, float y) {
            float z = bend * std::sin(3 * x) * std::cos(2 * y);
            for (const auto& p : peaks) z += p[2] * std::max(0.0f, 1 - std::hypot(x - p[0], y - p[1]) / p[3]);
            return z;
        }, points, indices);
        // where the mesh has them (what 16 bits round off is not the level's)
        for (Point& p : points)
            for (float& x : p) x = float(std::lround(x / Mesh::kScale * 32767.0f)) / 32767.0f * Mesh::kScale;
        Mesh m;
        m.add(points, indices);
        const Built b(m);
        for (uint32_t l = 0; l < b.r.chains[0].level_count; ++l) {
            const auto t = b.level(0, l);
            const double says = b.error(0, l), source = one_way(points, indices, t, 19), level = one_way(points, t, indices, 19);
            ++levels;
            over += std::max(source, level) > says * 1.001;
            worst = std::max(worst, std::max(source, level) / says);
            // the peaks themselves are vertices of the source: none is lost between the samples
            double peak = 0;
            for (uint16_t v : indices) {
                double nearest = 1e9;
                const std::array<double, 3> q{points[v][0], points[v][1], points[v][2]};
                for (size_t k = 0; k < t.size() && nearest > peak; k += 3) nearest = std::min(nearest, to_triangle(q, points[t[k]], points[t[k + 1]], points[t[k + 2]]));
                peak = std::max(peak, nearest);
            }
            worst_peak = std::max(worst_peak, peak / says);
        }
    }
    std::printf("a closer look at %d levels (190 points a triangle, both ways): %d are farther off somewhere than they say, by up to %.3f times; a peak of the source by up to %.3f times\n", levels, over, worst, worst_peak);
    CHECK(levels >= 24, "there are levels to look at");
    CHECK(worst_peak <= 1.0005 && worst <= 1.0005 && over == 0, "nothing of a level or its source is farther off than the level says");
    CHECK(worst > 0.9, "and it does not say much more than it is");
    // the closer look would tell: a level without the needle of a_spike_is_not_free, said to be a tenth of that off
    std::vector<Point> plate{{-1, -1, 0}, {1, -1, 0}, {0, 1, 0}, {0.21f, -0.42f, 0.3f}, {0.19f, -0.45f, 0}, {0.23f, -0.45f, 0}, {0.21f, -0.40f, 0}};
    const std::vector<uint16_t> flat{0, 1, 2}, with{0, 1, 2, 4, 5, 3, 5, 6, 3, 6, 4, 3};
    CHECK(one_way(plate, with, flat, 19) > 0.299 && one_way(plate, flat, with, 19) < 1e-6, "a peak between the middles is found from the side it is on");
}

// Regression tests for the 0.3.3 crash dump (empty Surface after SimplifyPrune / degenerate chunks),
// extreme/subnormal quantization scales, multi-stride skinning sets, lod_errors ULP stagnation, and cvr_vgg_unpack bounds.
void regression_degenerate_extreme_and_skin_strides() {
    // 1. All-degenerate chunk with 36 triangles and non-zero vertex extent (reproduces Surface::triangle2 null deref).
    {
        std::vector<Point> points(40);
        for (size_t i = 0; i < points.size(); ++i) points[i] = {float(i) * 0.1f, 0.0f, 0.0f};
        std::vector<uint16_t> indices;
        for (uint16_t i = 0; i < 36; ++i) {
            indices.push_back(i);
            indices.push_back(uint16_t(i + 1));
            indices.push_back(uint16_t(i + 2));  // collinear => zero-area triangles
        }
        Mesh m;
        m.add(points, indices);
        const Built b(m);
        CHECK(b.r.chains[0].status == 2 && b.r.chains[0].level_count == 0, "all-degenerate chunk returns cleanly with status 2");
    }
    // 2. Chunk with tiny triangles pruned completely by SimplifyPrune while having non-zero extent.
    {
        std::vector<Point> points;
        std::vector<uint16_t> indices;
        for (uint16_t i = 0; i < 30; ++i) {
            const float x = float(i) * 0.2f;
            const auto base = uint16_t(points.size());
            points.push_back({x, 0.0f, 0.0f});
            points.push_back({x + 0.0005f, 0.0f, 0.0f});
            points.push_back({x, 0.0005f, 0.0f});
            indices.insert(indices.end(), {base, uint16_t(base + 1), uint16_t(base + 2)});
        }
        Mesh m;
        m.add(points, indices);
        const Built b(m);
        CHECK(b.r.chains[0].status == 1 || b.r.chains[0].status == 2, "tiny disjoint triangles never crash when SimplifyPrune returns 0");
    }
    // 3. Subnormal and extreme quantization scales terminate cleanly without infinite loop or NaN sort crash.
    {
        std::vector<Point> points;
        std::vector<uint16_t> indices;
        grid(8, -1, [](float x, float y) { return 0.1f * x * y; }, points, indices);
        Mesh tiny;
        CvrVgLodChunk& ct = tiny.add(points, indices);
        for (int a = 0; a < 4; ++a) ct.quant_scale[a] = 1e-42f;
        const Built bt(tiny);
        CHECK(bt.r.chains[0].status == 2 || bt.r.chains[0].status == 3, "subnormal extent does not infinite-loop");

        Mesh huge;
        CvrVgLodChunk& ch = huge.add(points, indices);
        for (int a = 0; a < 4; ++a) ch.quant_scale[a] = 1e38f;
        const Built bh(huge);
        CHECK(bh.r.chains[0].status == 3, "extreme 1e38 positions are rejected cleanly");
    }
    // 4. Two skinning sets in different streams with DIFFERENT strides (stream 1 = 8B, stream 2 = 16B).
    {
        std::vector<Point> points;
        std::vector<uint16_t> indices;
        grid(8, -1, [](float x, float y) { return 0.05f * x * y; }, points, indices);
        std::vector<std::array<uint8_t, 8>> skin0(points.size(), {2, 0, 0, 0, 128, 0, 0, 0});
        std::vector<std::array<uint8_t, 16>> skin1(points.size(), {0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 127, 0, 0, 0});
        Mesh m;
        CvrVgLodChunk& c = m.add(points, indices, skin0);
        c.stream_offset[2] = uint32_t(m.bytes.size());
        c.stream_stride[2] = 16;
        m.append(skin1.data(), skin1.size() * 16);
        // Set 1: pad 8 bytes (element packing 13 at stream 2), then indices(25,7,1,2,0) and weights(26,8,1,2,0)
        const uint8_t extra[15] = {13, 0, 0, 2, 0, 25, 7, 1, 2, 0, 26, 8, 1, 2, 0};
        std::memcpy(c.elements + 15, extra, 15);
        const Built b(m);
        CHECK(b.r.chains[0].joint_count == 2, "both skin sets with distinct strides are decoded accurately");
        if (b.r.chains[0].joint_count == 2) {
            const uint16_t j0 = b.r.joints[b.r.chains[0].joint_offset].joint;
            const uint16_t j1 = b.r.joints[b.r.chains[0].joint_offset + 1].joint;
            CHECK((j0 == 2 && j1 == 5) || (j0 == 5 && j1 == 2), "exact joints 2 and 5 from different-stride sets");
        }
    }
    // 5. cvr_vg_lod_errors terminates cleanly under float32 ULP stagnation (large offset + tiny radius).
    {
        const std::vector<Point> tri0 = {{0, 0, 0}, {0.01f, 0, 0}, {0, 0.01f, 0}};
        const std::vector<Point> tri1 = {{0, 0, 0.002f}, {0.01f, 0, 0.002f}, {0, 0.01f, 0.002f}};
        Mesh m;
        CvrVgLodChunk& c0 = m.add(tri0, {0, 1, 2});
        c0.lod_mask = 1;
        c0.quant_offset[0] = 1e6f;
        c0.quant_scale[0] = c0.quant_scale[1] = c0.quant_scale[2] = 1.0f;
        CvrVgLodChunk& c1 = m.add(tri1, {0, 1, 2});
        c1.lod_mask = 2;
        c1.quant_offset[0] = 1e6f;
        c1.quant_scale[0] = c1.quant_scale[1] = c1.quant_scale[2] = 1.0f;
        float e[8] = {};
        CHECK(cvr_vg_lod_errors(m.bytes.data(), m.bytes.size(), m.chunks.data(), uint32_t(m.chunks.size()), e) == 0, "lod_errors terminates under ULP stagnation");
        CHECK(std::isfinite(e[1]) && e[1] >= 0.0f, "lod_errors returns finite non-negative error");
    }
    // 6. cvr_vgg_unpack rejects null/empty/malformed inputs safely.
    {
        std::vector<uint32_t> page(16384, 0);
        uint8_t bad[32] = {};
        CHECK(cvr_vgg_unpack(nullptr, 16, page.data()) == 0, "vgg_unpack rejects null input");
        CHECK(cvr_vgg_unpack(bad, 16, nullptr) == 0, "vgg_unpack rejects null output");
        CHECK(cvr_vgg_unpack(bad, 2, page.data()) == 0, "vgg_unpack rejects truncated header");
        // Malformed cluster with vcount = 200 (> 64) and n = 200 (> 124)
        bad[0] = 1;  // 1 cluster
        bad[1] = 0;
        bad[2] = 200;  // vcount > 64
        bad[3] = 200;  // n > 124
        CHECK(cvr_vgg_unpack(bad, sizeof(bad), page.data()) == 0, "vgg_unpack rejects out-of-range cluster counts");
    }
}

int main() {
    the_engines_levels_say_what_they_lost();
    levels_shrink_and_keep_their_error();
    a_closer_look_at_what_was_sampled();
    a_spike_is_not_free();
    shared_borders_stay();
    two_sided_halves();
    replaced_lists();
    bad_input();
    triangles_without_an_area();
    joints_hold_their_vertices();
    garments_are_held_where_they_are_pushed();
    garments_count_what_pushes_them();
    joints_keep_a_bend();
    regression_degenerate_extreme_and_skin_strides();
    std::printf(failures ? "%d failures\n" : "all LOD chain tests passed\n", failures);
    return failures != 0;
}
