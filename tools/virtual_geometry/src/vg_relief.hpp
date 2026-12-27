// A chunk of the game's with the relief its normal map only pretends: part of vg_giant.cpp.
//
// Every triangle of the chunk is cut until no edge is longer than asked for, the same way on both sides of an edge. The map
// says how the surface it was baked from is turned at every point: so how much higher one end of a small edge is than the
// other is known (the slope along it, summed over the map's texels), and the heights are what fits all edges best -- found
// over the surface itself, so that a seam of the texture is nothing to it. The chunk's own corners are where the surface it was
// made from is: relief larger than its triangles is none, but the sum of small errors, and is pulled back (`kReach`).
//
// Where another chunk of the mesh lies on it -- a sticker, a pane -- it stays as it is: relief would come through.
//
// Everything else a vertex has is the chunk's own, interpolated: the engine's materials draw it as they draw the chunk. Where
// the chunk ends its edges stay whole and where they are: the neighbours' edges are the same to the bit.
namespace relief {

constexpr float kReach = 0.5f;               // of a triangle of the chunk's: how far apart two places may be whose heights are compared
constexpr float kDoubt = 0.2f;               // a slope that is off by so much counts half
constexpr float kSteepest = 0.2f;            // of a slope: the cosine to the way it is moved
constexpr float kUnder = 0.004f;             // metres to another chunk's surface: what is nearer lies under it
constexpr float kWorth = 0.9f;               // of the degrees it was off the map before: with more left no relief was found
constexpr int kDeepest = 14;                 // times an edge may be halved

// 128 bits of any bytes (rust/crates/cvr-render/src/virtual_geometry/lod/cache.rs `Hasher`).
class Hasher {
public:
    explicit Hasher(uint64_t seed) : a_(seed ^ K[0]), b_((seed << 32 | seed >> 32) ^ K[2]) {}
    void bytes(const uint8_t* p, size_t n) {
        uint64_t x[2];
        size_t i = 0;
        for (; i + 16 <= n; i += 16) std::memcpy(x, p + i, 16), two(x[0], x[1]);
        x[0] = x[1] = 0;
        if (n != i) std::memcpy(x, p + i, n - i);
        two(x[0], x[1]);
        number(n);
    }
    void number(uint64_t n) { ++n_, two(n, n_); }
    std::array<uint64_t, 2> key() {
        two(n_, K[1]);
        two(K[3], a_);
        return {a_, b_};
    }

private:
    static constexpr uint64_t K[4] = {0xA0761D6478BD642Full, 0xE7037ED1A0B428DBull, 0x8EBC6AF09C88C6E3ull, 0x589965CC75374CC3ull};
    static uint64_t fold(uint64_t a, uint64_t b) {
        uint64_t high;
        const uint64_t low = _umul128(a, b, &high);
        return low ^ high;
    }
    void two(uint64_t x, uint64_t y) {
        const uint64_t a = a_, b = b_;
        a_ = fold(a ^ x ^ K[0], y ^ K[1]) + b;
        b_ = fold(b ^ y ^ K[2], x ^ K[3]) + (a << 23 | a >> 41);
    }
    uint64_t a_, b_, n_ = 0;
};

// What the game wrote of a mesh (service.rs `write_raw`).
struct Mesh {
    std::vector<CvrVgLodChunk> chunks;
    std::vector<uint8_t> bytes;
    std::array<uint64_t, 2> key{};
    bool read(const char* name) {
        std::FILE* f = std::fopen(name, "rb");
        if (!f) return false;
        std::vector<uint8_t> all;
        std::fseek(f, 0, SEEK_END);
        all.resize(size_t(std::ftell(f)));
        std::fseek(f, 0, SEEK_SET);
        const bool whole = std::fread(all.data(), 1, all.size(), f) == all.size();
        std::fclose(f);
        uint32_t count = 0, size = 0;
        if (!whole || all.size() < 16 || std::memcmp(all.data(), "CVRVGRAW", 8)) return false;
        std::memcpy(&count, &all[8], 4), std::memcpy(&size, &all[12], 4);
        if (size != sizeof(CvrVgLodChunk) || count > 4096 || all.size() < 16 + size_t(count) * size) return false;
        chunks.resize(count);
        std::memcpy(chunks.data(), &all[16], size_t(count) * size);
        bytes.assign(all.begin() + 16 + ptrdiff_t(count) * size, all.end());
        // (index lists that stand in for the mesh's own lie behind its chunks, and are not among what the key is of)
        while (!chunks.empty() && chunks.back().replaces) chunks.pop_back();
        // made.rs `mesh_key`
        Hasher h(2);
        for (const CvrVgLodChunk& c : chunks) {
            if (uint64_t(c.index_offset) + uint64_t(c.index_count) * 2 > bytes.size()) return false;
            const uint8_t* list = bytes.data() + c.index_offset;
            size_t vertices = 0;
            for (uint32_t i = 0; i < c.index_count; ++i) {
                uint16_t v;
                std::memcpy(&v, list + i * 2, 2);
                vertices = std::max<size_t>(vertices, v + 1u);
            }
            h.bytes(c.elements, sizeof c.elements);
            const auto number = [&](float q) { uint32_t n; std::memcpy(&n, &q, 4), h.number(n); };
            for (float q : c.quant_scale) number(q);
            for (float q : c.quant_offset) number(q);
            h.number(c.lod_mask), h.number(c.two_sided), h.number(c.replaces != 0);
            h.bytes(list, size_t(c.index_count) * 2);
            for (int s = 0; s < 5; ++s) {
                const size_t stride = c.stream_stride[s], at = c.stream_offset[s];
                h.number(stride);
                if (stride) h.bytes(bytes.data() + std::min(at, bytes.size()), at <= bytes.size() ? std::min(stride * vertices, bytes.size() - at) : 0);
            }
        }
        key = h.key();
        return !chunks.empty();
    }
};

// A normal map: a .tga of 24 or 32 bits a pixel. The blue of it is not looked at.
struct Map {
    int width = 0, height = 0;
    std::vector<float> xy;
    float flip = 1, scale[2] = {1, 1}, strength = 1;   // times it is repeated over the chunk's texture; of its slopes
    bool read(const char* name) {
        std::FILE* f = std::fopen(name, "rb");
        if (!f) return false;
        std::vector<uint8_t> all;
        std::fseek(f, 0, SEEK_END);
        all.resize(size_t(std::ftell(f)));
        std::fseek(f, 0, SEEK_SET);
        const bool whole = std::fread(all.data(), 1, all.size(), f) == all.size();
        std::fclose(f);
        if (!whole || all.size() < 18 || (all[2] != 2 && all[2] != 10) || (all[16] != 24 && all[16] != 32)) return false;
        width = all[12] | all[13] << 8, height = all[14] | all[15] << 8;
        const size_t size = all[16] / 8, pixels = size_t(width) * height;
        std::vector<uint8_t> raw;
        size_t at = 18 + all[0];
        if (all[2] == 2) {
            raw.assign(all.begin() + ptrdiff_t(std::min(at, all.size())), all.end());
        } else {
            while (raw.size() < pixels * size && at < all.size()) {
                const size_t n = (all[at] & 127) + 1u;
                const bool same = all[at++] & 128;
                if (at + (same ? 1 : n) * size > all.size()) return false;
                for (size_t k = 0; k < n; ++k) raw.insert(raw.end(), all.begin() + ptrdiff_t(at + (same ? 0 : k * size)), all.begin() + ptrdiff_t(at + (same ? 0 : k * size) + size));
                at += (same ? 1 : n) * size;
            }
        }
        if (raw.size() < pixels * size || !pixels) return false;
        xy.resize(pixels * 2);
        for (int y = 0; y < height; ++y)
            for (int x = 0; x < width; ++x) {
                // (from the bottom up, but for bit 5; and the engine's textures begin at the other end of what WolvenKit writes)
                const uint8_t* p = &raw[(size_t(all[17] & 32 ? height - 1 - y : y) * width + x) * size];
                float* to = &xy[(size_t(y) * width + x) * 2];
                to[0] = (float(p[2]) - 128) / 127, to[1] = (float(p[1]) - 128) / 127;
            }
        return true;
    }
    void at(float u, float v, float* out) const {
        u *= scale[0], v *= scale[1];
        u = (u - std::floor(u)) * float(width) - 0.5f, v = (v - std::floor(v)) * float(height) - 0.5f;
        const float fx = std::floor(u), fy = std::floor(v), a = u - fx, b = v - fy;
        const int x0 = (int(fx) + width) % width, y0 = (int(fy) + height) % height, x1 = (x0 + 1) % width, y1 = (y0 + 1) % height;
        for (int k = 0; k < 2; ++k) {
            const auto t = [&](int x, int y) { return xy[(size_t(y) * width + x) * 2 + k]; };
            out[k] = ((t(x0, y0) * (1 - a) + t(x1, y0) * a) * (1 - b) + (t(x0, y1) * (1 - a) + t(x1, y1) * a) * b) * strength;
        }
        out[1] *= flip;
    }
};

inline float dot(const float* a, const float* b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
inline void cross(const float* a, const float* b, float* o) { o[0] = a[1] * b[2] - a[2] * b[1], o[1] = a[2] * b[0] - a[0] * b[2], o[2] = a[0] * b[1] - a[1] * b[0]; }
inline bool unit(float* v) {
    const float l = std::sqrt(dot(v, v));
    if (!(l > 1e-12f)) return false;
    for (int i = 0; i < 3; ++i) v[i] /= l;
    return true;
}

// The chunk as it is.
struct Base {
    vg_chunk::Decoded d;
    std::vector<float> normal, tangent, uv[2], way;   // `way`: where a point is moved to: one for all vertices at a place
    std::vector<float> side;
    std::vector<uint32_t> colour;
    float density[2] = {0, 0};
    uint32_t kinds = 0;
    bool inward = false;                     // its triangles go round the other way than its normals say
    size_t triangles() const { return d.indices.size() / 3; }

    const char* read(const Mesh& m, uint32_t which) {
        if (which >= m.chunks.size()) return "it has no such chunk";
        const CvrVgLodChunk& c = m.chunks[which];
        d = vg_chunk::decode(m.bytes.data(), m.bytes.size(), c);
        if (!d.valid) return "its vertices are not known";
        if (vg_chunk::find_element(c, vg_chunk::kSkinIndices, 0).found) return "it has a skeleton";
        const auto ten = [&](uint8_t usage, std::vector<float>& out, std::vector<float>* w) {
            const vg_chunk::Element e = vg_chunk::find_element(c, usage, 0);
            const uint8_t* p = e.type == vg_chunk::kDec4 ? vg_chunk::stream_data(m.bytes.data(), m.bytes.size(), c, d.vertices, e, 4) : nullptr;
            if (!p) return false;
            out.resize(size_t(d.vertices) * 3);
            if (w) w->resize(d.vertices);
            for (uint32_t v = 0; v < d.vertices; ++v) {
                uint32_t raw;
                std::memcpy(&raw, p + size_t(v) * c.stream_stride[e.stream], 4);
                for (int a = 0; a < 3; ++a) out[size_t(v) * 3 + a] = float(raw >> (10 * a) & 1023) / 511.5f - 1;
                unit(&out[size_t(v) * 3]);
                if (w) (*w)[v] = raw >> 30 >= 2 ? 1.0f : -1.0f;
            }
            return true;
        };
        if (!ten(vg_chunk::kNormal, normal, nullptr)) return "it has no normals";
        if (ten(3, tangent, &side)) kinds |= CVR_VGG_TANGENT;
        for (uint8_t set = 0; set < 2; ++set) {
            const vg_chunk::Element e = vg_chunk::find_element(c, vg_chunk::kTexCoord, set);
            const uint8_t* p = e.type == vg_chunk::kFloat16x2 ? vg_chunk::stream_data(m.bytes.data(), m.bytes.size(), c, d.vertices, e, 4) : nullptr;
            if (!p) {
                if (!set) return "it has no texture coordinates";
                continue;
            }
            uv[set].resize(size_t(d.vertices) * 2);
            for (uint32_t v = 0; v < d.vertices; ++v) {
                uint16_t raw[2];
                std::memcpy(raw, p + size_t(v) * c.stream_stride[e.stream], 4);
                for (int a = 0; a < 2; ++a)
                    if (!std::isfinite(uv[set][size_t(v) * 2 + a] = vg_chunk::half_to_float(raw[a]))) return "a texture coordinate is no number";
            }
            density[set] = vg_chunk::uv_density(d.indices, d.positions, uv[set]);
            if (set) kinds |= CVR_VGG_SECOND;
        }
        const vg_chunk::Element e = vg_chunk::find_element(c, vg_chunk::kVertexColor, 0);
        if (const uint8_t* p = e.type == vg_chunk::kColor ? vg_chunk::stream_data(m.bytes.data(), m.bytes.size(), c, d.vertices, e, 4) : nullptr) {
            colour.resize(d.vertices);
            for (uint32_t v = 0; v < d.vertices; ++v) std::memcpy(&colour[v], p + size_t(v) * c.stream_stride[e.stream], 4);
            kinds |= CVR_VGG_COLOUR;
        }
        // where a place is moved to: between the faces around it, by the angle each has there
        std::vector<float> sum(size_t(d.vertices) * 3, 0.0f);
        for (size_t t = 0; t < d.indices.size(); t += 3) {
            const float* p[3];
            for (int k = 0; k < 3; ++k) p[k] = &d.positions[size_t(d.indices[t + k]) * 3];
            float n[3], x[3], y[3];
            for (int a = 0; a < 3; ++a) x[a] = p[1][a] - p[0][a], y[a] = p[2][a] - p[0][a];
            cross(x, y, n);
            if (!unit(n)) continue;
            for (int k = 0; k < 3; ++k) {
                for (int a = 0; a < 3; ++a) x[a] = p[(k + 1) % 3][a] - p[k][a], y[a] = p[(k + 2) % 3][a] - p[k][a];
                unit(x), unit(y);
                const float angle = std::acos(std::clamp(dot(x, y), -1.0f, 1.0f));
                for (int a = 0; a < 3; ++a) sum[size_t(d.weld[d.indices[t + k]]) * 3 + a] += n[a] * angle;
            }
        }
        // (which side of a triangle is its front is the engine's to say: the normals do)
        double with = 0;
        way.resize(sum.size());
        for (uint32_t v = 0; v < d.vertices; ++v) {
            float* w = &way[size_t(v) * 3];
            std::memcpy(w, &sum[size_t(d.weld[v]) * 3], 12);
            if (!unit(w)) w[0] = w[1] = w[2] = 0;
            with += dot(w, &normal[size_t(v) * 3]);
        }
        inward = with < 0;
        if (inward)
            for (float& w : way) w = -w;
        return nullptr;
    }
};

struct Point {                               // on a triangle of the base's
    float v, w;                              // of its second and its third corner: halves of halves, exact
};
// One triangle cut up: points, and triangles of them.
struct Cut {
    std::vector<Point> points;
    std::vector<uint32_t> triangles, patches;   // `patches`: where in `triangles` one begins: what one larger triangle was cut into
};
constexpr float kPatch = 12;                 // edges its longest side has, at most
// Every edge that is longer than `edge` is halved, and its halves, whatever triangle it is looked at from.
inline Cut cut(const float* const p[3], const uint32_t* order, float edge) {
    Cut out;
    out.points = {{0, 0}, {1, 0}, {0, 1}};
    struct Three { uint32_t c[3]; int depth; bool inside; };
    std::vector<Three> open = {{{0, 1, 2}, 0, false}};
    std::unordered_map<uint64_t, uint32_t> halves;
    // (the three edges' lengths as both sides work them out: from the lower of the two places)
    float side[3];
    for (int k = 0; k < 3; ++k) {
        const int a = order[k] < order[(k + 1) % 3] ? k : (k + 1) % 3, b = a == k ? (k + 1) % 3 : k;
        side[k] = distance(p[a], p[b]);
    }
    const auto weight = [&](uint32_t i, int k) { const Point& x = out.points[i]; return k == 0 ? 1 - x.v - x.w : k == 1 ? x.v : x.w; };
    const auto length = [&](uint32_t a, uint32_t b) {
        for (int k = 0; k < 3; ++k)
            if (weight(a, (k + 2) % 3) == 0 && weight(b, (k + 2) % 3) == 0) return std::fabs(weight(a, k) - weight(b, k)) * side[k];
        const float v = out.points[a].v - out.points[b].v, w = out.points[a].w - out.points[b].w;
        float d[3];
        for (int i = 0; i < 3; ++i) d[i] = (p[1][i] - p[0][i]) * v + (p[2][i] - p[0][i]) * w;
        return std::sqrt(dot(d, d));
    };
    const auto half = [&](uint32_t a, uint32_t b) {
        const auto [it, fresh] = halves.emplace(uint64_t(std::min(a, b)) << 32 | std::max(a, b), uint32_t(out.points.size()));
        if (fresh) out.points.push_back({(out.points[a].v + out.points[b].v) * 0.5f, (out.points[a].w + out.points[b].w) * 0.5f});
        return it->second;
    };
    while (!open.empty()) {
        Three t = open.back();
        open.pop_back();
        // (what it is cut into comes before whatever else is still to be done)
        if (!t.inside && std::max({length(t.c[0], t.c[1]), length(t.c[1], t.c[2]), length(t.c[2], t.c[0])}) <= edge * kPatch) t.inside = true, out.patches.push_back(uint32_t(out.triangles.size()));
        uint32_t m[3];
        int split = 0, last = 0;
        for (int k = 0; k < 3; ++k) {
            const bool is = t.depth < kDeepest && length(t.c[k], t.c[(k + 1) % 3]) > edge;
            m[k] = is ? half(t.c[k], t.c[(k + 1) % 3]) : ~0u;
            split += is, last = is ? k : last;
        }
        const auto add = [&](uint32_t a, uint32_t b, uint32_t c) { open.push_back({{a, b, c}, t.depth + 1, t.inside}); };
        if (split == 0) {
            out.triangles.insert(out.triangles.end(), t.c, t.c + 3);
        } else if (split == 3) {
            add(t.c[0], m[0], m[2]), add(m[0], t.c[1], m[1]), add(m[2], m[1], t.c[2]), add(m[0], m[1], m[2]);
        } else if (split == 1) {
            const uint32_t a = t.c[last], b = t.c[(last + 1) % 3], c = t.c[(last + 2) % 3];
            add(a, m[last], c), add(m[last], b, c);
        } else {
            const int whole = m[0] == ~0u ? 0 : m[1] == ~0u ? 1 : 2;
            const uint32_t a = t.c[whole], b = t.c[(whole + 1) % 3], c = t.c[(whole + 2) % 3], bc = m[(whole + 1) % 3], ca = m[(whole + 2) % 3];
            add(ca, bc, c);
            if (length(a, bc) < length(b, ca)) add(a, b, bc), add(a, bc, ca);
            else add(a, b, ca), add(b, bc, ca);
        }
    }
    return out;
}

// All of it.
struct Dense {
    struct Corner { uint32_t base; Point at; uint32_t place; };
    std::vector<Corner> corners;             // what a triangle's corner has: several at a place where the chunk has a seam
    std::vector<uint32_t> triangles;         // three corners each
    std::vector<uint32_t> patches;           // of triangles beside each other: the first of each, and how many there are
    std::vector<float> places, way, height;
    std::vector<uint8_t> fixed;              // 1: where the chunk ends; 2: one of its own vertices there
};

struct EdgeKey {
    uint32_t a, b, t;
    bool operator==(const EdgeKey& o) const { return a == o.a && b == o.b && t == o.t; }
};
struct EdgeHash {
    size_t operator()(const EdgeKey& k) const {
        uint64_t h = (uint64_t(k.a) << 32 | k.b) * 0x9E3779B97F4A7C15ull;
        h = (h ^ h >> 29 ^ k.t) * 0xBF58476D1CE4E5B9ull;
        return size_t(h ^ h >> 32);
    }
};

inline Dense dense(const Base& b, float edge, unsigned threads) {
    const std::vector<uint32_t>&index = b.d.indices, &weld = b.d.weld;
    std::vector<Cut> cuts(b.triangles());
    each(cuts.size(), threads, nullptr, [&](size_t t) {
        const float* p[3];
        uint32_t order[3];
        for (int k = 0; k < 3; ++k) p[k] = &b.d.positions[size_t(index[t * 3 + k]) * 3], order[k] = weld[index[t * 3 + k]];
        if (order[0] != order[1] && order[1] != order[2] && order[2] != order[0]) cuts[t] = cut(p, order, edge);
    });
    // an edge that has not exactly one triangle on either side is where the chunk ends
    std::unordered_map<uint64_t, std::array<int, 2>> sides;
    for (size_t t = 0; t < index.size(); t += 3)
        for (int k = 0; k < 3; ++k) {
            const uint32_t x = weld[index[t + k]], y = weld[index[t + (k + 1) % 3]];
            if (!cuts[t / 3].points.empty()) ++sides[uint64_t(std::min(x, y)) << 32 | std::max(x, y)][x < y];
        }
    const auto ends = [&](uint32_t x, uint32_t y) { const auto& s = sides.at(uint64_t(std::min(x, y)) << 32 | std::max(x, y)); return s[0] != 1 || s[1] != 1; };

    Dense out;
    std::unordered_map<EdgeKey, uint32_t, EdgeHash> places, corners;
    std::vector<uint32_t> own(b.d.vertices, ~0u), whole(b.d.vertices, ~0u);
    const auto place = [&](const float* at, const float* way, uint8_t fixed) {
        out.places.insert(out.places.end(), at, at + 3);
        out.way.insert(out.way.end(), way, way + 3);
        unit(&out.way[out.way.size() - 3]);
        out.fixed.push_back(fixed);
        return uint32_t(out.fixed.size() - 1);
    };
    for (size_t t = 0; t < cuts.size(); ++t) {
        Cut& c = cuts[t];
        if (c.points.empty()) continue;
        const uint32_t* i = &index[t * 3];
        bool end[3];
        for (int k = 0; k < 3; ++k) end[k] = ends(weld[i[k]], weld[i[(k + 1) % 3]]);
        std::vector<uint32_t> is(c.points.size());
        for (size_t n = 0; n < is.size(); ++n) {
            const Point x = c.points[n];
            const float w[3] = {1 - x.v - x.w, x.v, x.w};
            const int zeros = (w[0] == 0) + (w[1] == 0) + (w[2] == 0);
            const auto vertex = [&](int k) {
                const uint32_t v = i[k], p = weld[v];
                if (whole[p] == ~0u) whole[p] = place(&b.d.positions[size_t(v) * 3], &b.way[size_t(v) * 3], 0);
                if (end[k] || end[(k + 2) % 3]) out.fixed[whole[p]] = 2;
                if (own[v] == ~0u) own[v] = uint32_t(out.corners.size()), out.corners.push_back({uint32_t(t), {k == 1 ? 1.0f : 0.0f, k == 2 ? 1.0f : 0.0f}, whole[p]});
                return own[v];
            };
            if (zeros == 2) {
                is[n] = vertex(w[0] != 0 ? 0 : w[1] != 0 ? 1 : 2);
            } else if (zeros == 1) {
                const int k = w[2] == 0 ? 0 : w[0] == 0 ? 1 : 2, e = (k + 1) % 3;
                // where the chunk ends an edge stays whole: what is on it goes to the nearer of its ends
                if (end[k]) {
                    is[n] = vertex((weld[i[k]] < weld[i[e]] ? w[k] >= 0.5f : w[k] > 0.5f) ? k : e);
                    continue;
                }
                const int a = weld[i[k]] < weld[i[e]] ? k : e, z = a == k ? e : k;
                uint32_t bits;
                std::memcpy(&bits, &w[z], 4);
                const auto [at, fresh] = places.emplace(EdgeKey{weld[i[a]], weld[i[z]], bits}, 0);
                if (fresh) {
                    float p[3], d[3];
                    for (int q = 0; q < 3; ++q) {
                        p[q] = b.d.positions[size_t(i[a]) * 3 + q] * w[a] + b.d.positions[size_t(i[z]) * 3 + q] * w[z];
                        d[q] = b.way[size_t(i[a]) * 3 + q] * w[a] + b.way[size_t(i[z]) * 3 + q] * w[z];
                    }
                    at->second = place(p, d, 0);
                }
                const auto [corner, first] = corners.emplace(EdgeKey{i[a], i[z], bits}, uint32_t(out.corners.size()));
                if (first) out.corners.push_back({uint32_t(t), x, at->second});
                is[n] = corner->second;
            } else {
                float p[3], d[3];
                for (int q = 0; q < 3; ++q) {
                    p[q] = d[q] = 0;
                    for (int k = 0; k < 3; ++k) p[q] += b.d.positions[size_t(i[k]) * 3 + q] * w[k], d[q] += b.way[size_t(i[k]) * 3 + q] * w[k];
                }
                is[n] = uint32_t(out.corners.size());
                out.corners.push_back({uint32_t(t), x, place(p, d, 0)});
            }
        }
        for (size_t n = 0, patch = 0; n < c.triangles.size(); n += 3) {
            if (n == 0 || (patch < c.patches.size() && n >= c.patches[patch])) {
                out.patches.push_back(uint32_t(out.triangles.size() / 3));
                while (patch < c.patches.size() && n >= c.patches[patch]) ++patch;
            }
            const uint32_t x = is[c.triangles[n]], y = is[c.triangles[n + 1]], z = is[c.triangles[n + 2]];
            const uint32_t p = out.corners[x].place, q = out.corners[y].place, r = out.corners[z].place;
            if (p == q || q == r || r == p) continue;
            if (b.inward) out.triangles.insert(out.triangles.end(), {x, z, y});
            else out.triangles.insert(out.triangles.end(), {x, y, z});
        }
        c = {};
    }
    out.patches.push_back(uint32_t(out.triangles.size() / 3));
    out.height.assign(out.fixed.size(), 0.0f);
    return out;
}

// What a corner of the dense one has of the chunk's.
inline Vertex vertex(const Base& b, const Dense::Corner& c) {
    const uint32_t* i = &b.d.indices[size_t(c.base) * 3];
    const float w[3] = {1 - c.at.v - c.at.w, c.at.v, c.at.w};
    Vertex x{};
    float colour[4] = {};
    for (int k = 0; k < 3; ++k) {
        const size_t v = i[k];
        for (int a = 0; a < 3; ++a) x.n[a] += b.normal[v * 3 + a] * w[k];
        if (b.kinds & CVR_VGG_TANGENT) {
            for (int a = 0; a < 3; ++a) x.t[a] += b.tangent[v * 3 + a] * w[k];
            x.side += b.side[v] * w[k];
        }
        for (int a = 0; a < 2; ++a) {
            x.uv[a] += b.uv[0][v * 2 + a] * w[k];
            if (b.kinds & CVR_VGG_SECOND) x.uv1[a] += b.uv[1][v * 2 + a] * w[k];
        }
        if (b.kinds & CVR_VGG_COLOUR)
            for (int a = 0; a < 4; ++a) colour[a] += float(b.colour[v] >> (8 * a) & 255) * w[k];
    }
    if (!unit(x.n)) x.n[2] = 1;
    unit(x.t);
    x.side = x.side < 0 ? -1.0f : 1.0f;
    for (int a = 0; a < 4; ++a) x.colour |= uint32_t(std::clamp(std::lround(colour[a]), 0l, 255l)) << (8 * a);
    return x;
}

template <class F>
void ranges(size_t n, unsigned threads, F&& f) {
    const size_t size = 1 << 16;
    each((n + size - 1) / size, threads, nullptr, [&](size_t k) { f(k * size, std::min(n, (k + 1) * size), k); });
}

// How the surface the map was baked from is turned, `f` of the way from one corner to another.
inline void turned_as(const Base& b, const Map* map, const Vertex& p, const Vertex& q, float f, float* m) {
    const float g = 1 - f;
    float n[3];
    for (int i = 0; i < 3; ++i) n[i] = p.n[i] * g + q.n[i] * f;
    unit(n);
    std::memcpy(m, n, 12);
    if (!map || !(b.kinds & CVR_VGG_TANGENT)) return;
    float tangent[3], other[3], xy[2];
    for (int i = 0; i < 3; ++i) tangent[i] = p.t[i] * g + q.t[i] * f;
    const float off = dot(tangent, n);
    for (int i = 0; i < 3; ++i) tangent[i] -= n[i] * off;
    unit(tangent);
    cross(n, tangent, other);
    map->at(p.uv[0] * g + q.uv[0] * f, p.uv[1] * g + q.uv[1] * f, xy);
    const float up = std::sqrt(std::max(1 - xy[0] * xy[0] - xy[1] * xy[1], 0.01f));
    for (int i = 0; i < 3; ++i) m[i] = tangent[i] * xy[0] + other[i] * xy[1] * p.side + n[i] * up;
    unit(m);
}
// What is known of the heights: how much every place is above every other beside it.
struct Heights {
    std::vector<uint32_t> first, to;
    std::vector<float> rise, weight;         // from here to there; how much it is believed
    std::vector<float> pull;                 // of a place, back to the chunk's surface
};
inline Heights rises(const Base& b, const Dense& d, const Map* map, unsigned threads) {
    const size_t places = d.fixed.size();
    struct Edge { uint32_t a, b; float rise; };
    std::vector<Edge> edges(d.triangles.size());
    ranges(d.triangles.size() / 3, threads, [&](size_t from, size_t end, size_t) {
        for (size_t t = from; t < end; ++t) {
            const Dense::Corner* c[3];
            for (int k = 0; k < 3; ++k) c[k] = &d.corners[d.triangles[t * 3 + k]];
            for (int k = 0; k < 3; ++k) {
                const Dense::Corner &x = *c[k], &y = *c[(k + 1) % 3];
                const Vertex p = vertex(b, x), q = vertex(b, y);
                const float *a = &d.places[size_t(x.place) * 3], *z = &d.places[size_t(y.place) * 3], *u = &d.way[size_t(x.place) * 3], *v = &d.way[size_t(y.place) * 3];
                const float along[3] = {z[0] - a[0], z[1] - a[1], z[2] - a[2]};
                const float texels = map ? std::hypot((q.uv[0] - p.uv[0]) * map->scale[0] * float(map->width), (q.uv[1] - p.uv[1]) * map->scale[1] * float(map->height)) : 0;
                const int steps = std::clamp(int(std::ceil(texels)), 1, 16);
                float rise = 0;
                for (int s = 0; s < steps; ++s) {
                    const float f = (float(s) + 0.5f) / float(steps), g = 1 - f;
                    float m[3], way[3];
                    for (int i = 0; i < 3; ++i) way[i] = u[i] * g + v[i] * f;
                    unit(way);
                    turned_as(b, map, p, q, f, m);
                    rise -= dot(m, along) / std::max(dot(m, way), kSteepest);
                }
                const bool turned = x.place > y.place;
                edges[t * 3 + k] = {std::min(x.place, y.place), std::max(x.place, y.place), (turned ? -rise : rise) / float(steps)};
            }
        }
    });
    std::sort(edges.begin(), edges.end(), [](const Edge& x, const Edge& y) { return x.a != y.a ? x.a < y.a : x.b < y.b; });
    size_t n = 0;
    for (size_t i = 0; i < edges.size();) {
        size_t j = i;
        double sum = 0;
        for (; j < edges.size() && edges[j].a == edges[i].a && edges[j].b == edges[i].b; ++j) sum += edges[j].rise;
        edges[n++] = {edges[i].a, edges[i].b, float(sum / double(j - i))};
        i = j;
    }
    edges.resize(n);
    Heights h;
    h.first.assign(places + 1, 0);
    for (const Edge& e : edges) ++h.first[e.a + 1], ++h.first[e.b + 1];
    for (size_t i = 0; i < places; ++i) h.first[i + 1] += h.first[i];
    h.to.resize(n * 2), h.rise.resize(n * 2), h.weight.assign(n * 2, 1.0f);
    std::vector<uint32_t> at(h.first.begin(), h.first.end() - 1);
    for (const Edge& e : edges) h.to[at[e.a]] = e.b, h.rise[at[e.a]++] = e.rise, h.to[at[e.b]] = e.a, h.rise[at[e.b]++] = -e.rise;
    return h;
}
inline void pulls(Heights& h, const Base& b, const Dense& d, float edge) {
    std::vector<float> size(b.triangles());
    for (size_t t = 0; t < size.size(); ++t) {
        const float* p[3];
        for (int k = 0; k < 3; ++k) p[k] = &b.d.positions[size_t(b.d.indices[t * 3 + k]) * 3];
        size[t] = std::max(vg_chunk::Surface::size(p[0], p[1], p[2]) * 1.41421f * kReach, edge * 2);
    }
    h.pull.assign(d.fixed.size(), 0.0f);
    for (const uint32_t c : d.triangles) {
        const Dense::Corner& k = d.corners[c];
        h.pull[k.place] = std::max(h.pull[k.place], 1.5f * edge * edge / (size[k.base] * size[k.base]));
    }
}
// Conjugate gradients, by what a place's neighbours count together.
inline int solve(Heights& h, const Dense& d, std::vector<float>& x, unsigned threads) {
    const size_t n = d.fixed.size();
    std::vector<float> r(n), p(n), q(n), own(n);
    const size_t parts = (n + 65535) >> 16;
    const auto sum = [&](auto&& f) {
        std::vector<double> part(parts, 0.0);
        ranges(n, threads, [&](size_t from, size_t end, size_t k) {
            double s = 0;
            for (size_t i = from; i < end; ++i) s += f(i);
            part[k] = s;
        });
        double all = 0;
        for (double s : part) all += s;
        return all;
    };
    const auto times = [&](const std::vector<float>& in, size_t i) {
        double s = double(own[i]) * in[i];
        for (uint32_t k = h.first[i]; k < h.first[i + 1]; ++k) s -= double(h.weight[k]) * in[h.to[k]];
        return float(s);
    };
    const auto free = [&](size_t i) { return !d.fixed[i] && own[i] > 0; };
    ranges(n, threads, [&](size_t from, size_t end, size_t) { for (size_t i = from; i < end; ++i) { own[i] = h.pull[i]; for (uint32_t k = h.first[i]; k < h.first[i + 1]; ++k) own[i] += h.weight[k]; } });
    double rr = sum([&](size_t i) {
        double s = 0;
        for (uint32_t k = h.first[i]; k < h.first[i + 1]; ++k) s -= double(h.weight[k]) * h.rise[k];
        r[i] = free(i) ? float(s) - times(x, i) : 0;
        p[i] = r[i] / own[i];
        return double(r[i]) * p[i];
    });
    const double begin = rr;
    int round = 0;
    for (; round < 4000 && rr > begin * 1e-9; ++round) {
        const double pq = sum([&](size_t i) { q[i] = free(i) ? times(p, i) : 0; return double(p[i]) * q[i]; });
        if (!(pq > 0)) break;
        const double a = rr / pq;
        const double next = sum([&](size_t i) { x[i] += float(a * p[i]), r[i] -= float(a * q[i]); return double(r[i]) * r[i] / own[i]; });
        const double b = next / rr;
        rr = next;
        ranges(n, threads, [&](size_t from, size_t end, size_t) { for (size_t i = from; i < end; ++i) p[i] = r[i] / own[i] + float(b) * p[i]; });
    }
    return round;
}
// How far the surface's triangles are turned away from what the map says, in degrees: the mean, as it is with these heights.
inline double unlike(const Base& b, const Dense& d, const Map* map, const std::vector<float>& height, unsigned threads) {
    const size_t n = d.triangles.size() / 3;
    std::vector<double> part((n + 65535) >> 16, 0.0), area(part.size(), 0.0);
    ranges(n, threads, [&](size_t from, size_t end, size_t which) {
        for (size_t t = from; t < end; ++t) {
            float p[3][3], x[3], y[3], normal[3], m[3];
            Vertex v[3], half;
            for (int k = 0; k < 3; ++k) {
                const Dense::Corner& c = d.corners[d.triangles[t * 3 + k]];
                v[k] = vertex(b, c);
                for (int a = 0; a < 3; ++a) p[k][a] = d.places[size_t(c.place) * 3 + a] + d.way[size_t(c.place) * 3 + a] * height[c.place];
            }
            for (int a = 0; a < 3; ++a) x[a] = p[1][a] - p[0][a], y[a] = p[2][a] - p[0][a];
            cross(x, y, normal);
            const double size = std::sqrt(dot(normal, normal));
            if (!unit(normal)) continue;
            half = v[1];
            for (int a = 0; a < 3; ++a) half.n[a] = (v[1].n[a] + v[2].n[a]) / 2, half.t[a] = (v[1].t[a] + v[2].t[a]) / 2;
            for (int a = 0; a < 2; ++a) half.uv[a] = (v[1].uv[a] + v[2].uv[a]) / 2;
            turned_as(b, map, v[0], half, 2 / 3.0f, m);
            const float* w = &d.way[size_t(d.corners[d.triangles[t * 3]].place) * 3];
            part[which] += size * std::acos(std::clamp(dot(normal, m) * (dot(normal, w) < 0 ? -1.0f : 1.0f), -1.0f, 1.0f)) * 57.29578;
            area[which] += size;
        }
    });
    double sum = 0, all = 0;
    for (size_t i = 0; i < part.size(); ++i) sum += part[i], all += area[i];
    return sum / std::max(all, 1e-30);
}
// The heights: what does not fit the others (a hard edge the map knows nothing of, what was baked from another part) is
// believed less, and all of it is worked out again.
inline int settle(Heights& h, const Dense& d, float edge, std::vector<float>& x, unsigned threads) {
    int rounds = solve(h, d, x, threads);
    for (int again = 0; again < 3; ++again) {
        ranges(d.fixed.size(), threads, [&](size_t from, size_t end, size_t) {
            for (size_t i = from; i < end; ++i)
                for (uint32_t k = h.first[i]; k < h.first[i + 1]; ++k) {
                    const float off = (x[h.to[k]] - x[i] - h.rise[k]) / (edge * kDoubt);
                    h.weight[k] = 1 / (1 + off * off);
                }
        });
        rounds += solve(h, d, x, threads);
    }
    return rounds;
}

// A texture coordinate as the engine's vertices can have it: a dense vertex is put where its own is one of these.
inline float half(float v) {
    if (v == 0 || !std::isfinite(v)) return v;
    const int e = std::max(std::ilogb(v), -14);
    const float unit = std::ldexp(1.0f, e - 10);
    return std::nearbyint(v / unit) * unit;
}

// A mesh of anybody's: .obj (v and f are read) or .ply (binary, little endian).
struct Soup {
    std::vector<float> at;
    std::vector<uint32_t> index;
    void face(const std::vector<uint32_t>& f) {
        for (size_t k = 2; k < f.size(); ++k) index.insert(index.end(), {f[0], f[k - 1], f[k]});
    }
    bool obj(const char* p) {
        std::vector<uint32_t> f;
        while (*p) {
            if (p[0] == 'v' && p[1] == ' ') {
                char* q = const_cast<char*>(p) + 2;
                for (int a = 0; a < 3; ++a) at.push_back(std::strtof(q, &q));
                p = q;
            } else if (p[0] == 'f' && p[1] == ' ') {
                char* q = const_cast<char*>(p) + 2;
                f.clear();
                for (;;) {
                    while (*q == ' ' || *q == '\t') ++q;
                    if ((*q < '0' || *q > '9') && *q != '-') break;
                    const long i = std::strtol(q, &q, 10);
                    f.push_back(uint32_t(i < 0 ? long(at.size() / 3) + i : i - 1));
                    while (*q && *q != ' ' && *q != '\t' && *q != '\n' && *q != '\r') ++q;
                }
                face(f), p = q;
            }
            while (*p && *p != '\n') ++p;
            if (*p) ++p;
        }
        return true;
    }
    bool ply(const std::vector<char>& all) {
        struct Field { size_t size; int axis; size_t count; };      // `count`: bytes of a list's length; 0: no list
        const auto size_of = [](const std::string& t) -> size_t {
            return t == "char" || t == "uchar" || t == "int8" || t == "uint8" ? 1 : t == "short" || t == "ushort" || t == "int16" || t == "uint16" ? 2 : t == "double" || t == "float64" ? 8 : 4;
        };
        const std::string text(all.data(), std::min<size_t>(all.size(), 65536));
        const size_t end = text.find("end_header\n");
        if (end == std::string::npos || text.find("binary_little_endian") == std::string::npos) return false;
        size_t p = end + 11;
        std::vector<std::pair<size_t, std::vector<Field>>> elements;
        std::vector<std::string> names;
        for (size_t line = 0; line < end;) {
            const size_t stop = text.find('\n', line);
            std::vector<std::string> w;
            for (size_t q = line; q < stop;) {
                const size_t to = std::min(text.find_first_of(" \r", q), stop);
                if (to > q) w.push_back(text.substr(q, to - q));
                q = to + 1;
            }
            if (w.size() == 3 && w[0] == "element") elements.push_back({std::stoull(w[2]), {}}), names.push_back(w[1]);
            if (w.size() == 3 && w[0] == "property" && !elements.empty()) elements.back().second.push_back({size_of(w[1]), w[2] == "x" ? 0 : w[2] == "y" ? 1 : w[2] == "z" ? 2 : -1, 0});
            if (w.size() == 5 && w[0] == "property" && w[1] == "list" && !elements.empty()) elements.back().second.push_back({size_of(w[3]), -1, size_of(w[2])});
            line = stop + 1;
        }
        std::vector<uint32_t> f;
        for (size_t e = 0; e < elements.size(); ++e)
            for (size_t n = 0; n < elements[e].first; ++n) {
                float xyz[3] = {};
                for (const Field& field : elements[e].second) {
                    uint32_t count = 1;
                    if (field.count) {
                        if (p + field.count > all.size()) return false;
                        count = 0, std::memcpy(&count, &all[p], std::min<size_t>(field.count, 4)), p += field.count;
                    }
                    if (p + count * field.size > all.size()) return false;
                    if (field.count && names[e] == "face") {
                        f.resize(count);
                        for (uint32_t k = 0; k < count; ++k) f[k] = 0, std::memcpy(&f[k], &all[p + k * field.size], std::min<size_t>(field.size, 4));
                        face(f);
                    } else if (field.axis >= 0) {
                        double wide;
                        if (field.size == 8) std::memcpy(&wide, &all[p], 8), xyz[field.axis] = float(wide);
                        else std::memcpy(&xyz[field.axis], &all[p], 4);
                    }
                    p += count * field.size;
                }
                if (names[e] == "vertex") at.insert(at.end(), xyz, xyz + 3);
            }
        return true;
    }
    bool read(const char* name) {
        std::FILE* f = std::fopen(name, "rb");
        if (!f) return false;
        std::vector<char> all;
        _fseeki64(f, 0, SEEK_END);
        all.resize(size_t(_ftelli64(f)));
        _fseeki64(f, 0, SEEK_SET);
        const bool whole = std::fread(all.data(), 1, all.size(), f) == all.size();
        std::fclose(f);
        if (!whole || all.size() < 4) return false;
        const bool ply_ = !std::memcmp(all.data(), "ply", 3);
        all.push_back(0);
        if (!(ply_ ? ply(all) : obj(all.data())) || index.empty()) return false;
        for (float& v : at) {
            if (!std::isfinite(v)) return false;
            v += 0.0f;  // (no -0: places are compared by their bits)
        }
        return *std::max_element(index.begin(), index.end()) < at.size() / 3;
    }
    // One vertex for all at the very same place (many a program has one for every side of a seam); no triangle without a surface.
    void weld() {
        const size_t vertices = at.size() / 3;
        std::vector<uint32_t> to(vertices);
        const size_t left = meshopt_generateVertexRemap(to.data(), index.data(), index.size(), at.data(), vertices, 12);
        std::vector<float> places(left * 3);
        meshopt_remapVertexBuffer(places.data(), at.data(), vertices, 12, to.data());
        meshopt_remapIndexBuffer(index.data(), index.data(), index.size(), to.data());
        at.swap(places);
        size_t n = 0;
        for (size_t i = 0; i < index.size(); i += 3) {
            const uint32_t x = index[i], y = index[i + 1], z = index[i + 2];
            if (x != y && y != z && z != x) index[n] = x, index[n + 1] = y, index[n + 2] = z, n += 3;
        }
        if (vertices != left || n != index.size()) std::printf("%zu vertices at %zu places, %zu triangles without a surface\n", vertices, left, (index.size() - n) / 3);
        index.resize(n);
    }
};

// A chunk as an .obj, to be worked on where it lies and given to `import`: metres, z up, counterclockwise from outside.
inline int export_(const char* mesh, uint32_t which, const char* name) {
    Mesh m;
    Base b;
    if (!m.read(mesh)) return std::fprintf(stderr, "%s is no mesh of the game's\n", mesh), 2;
    if (const char* why = b.read(m, which)) return std::fprintf(stderr, "chunk %u: %s\n", which, why), 2;
    std::FILE* f = std::fopen(name, "wb");
    if (!f) return std::fprintf(stderr, "%s cannot be written\n", name), 2;
    std::vector<uint32_t> number(b.d.vertices, 0);
    uint32_t places = 0;
    for (uint32_t v = 0; v < b.d.vertices; ++v)
        if (b.d.weld[v] == v) number[v] = ++places, std::fprintf(f, "v %.9g %.9g %.9g\n", b.d.positions[size_t(v) * 3], b.d.positions[size_t(v) * 3 + 1], b.d.positions[size_t(v) * 3 + 2]);
    for (uint32_t v = 0; v < b.d.vertices; ++v) std::fprintf(f, "vt %.9g %.9g\nvn %.6g %.6g %.6g\n", b.uv[0][size_t(v) * 2], 1 - b.uv[0][size_t(v) * 2 + 1], b.normal[size_t(v) * 3], b.normal[size_t(v) * 3 + 1], b.normal[size_t(v) * 3 + 2]);
    for (size_t i = 0; i < b.d.indices.size(); i += 3) {
        std::fprintf(f, "f");
        for (int k = 0; k < 3; ++k) {
            const uint32_t v = b.d.indices[i + k];
            std::fprintf(f, " %u/%u/%u", number[b.d.weld[v]], v + 1, v + 1);
        }
        std::fprintf(f, "\n");
    }
    const bool written = !std::ferror(f);
    if (std::fclose(f) || !written) return std::fprintf(stderr, "%s cannot be written\n", name), 2;
    std::printf("%zu triangles, %u places\n", b.triangles(), places);
    return 0;
}

int write(const char* name, const Mesh& m, uint32_t which, const Base& b, const Dense& d, float edge, float relief, unsigned threads);
// A dense mesh made by anybody, that lies where the chunk does (its space: metres, z up; triangles counterclockwise from
// outside), with what the chunk's vertices have at the nearest point: its material draws it.
inline int import(const char* name, const char* mesh, uint32_t which, const char* source, unsigned threads) {
    const auto begin = std::chrono::steady_clock::now();
    const auto seconds = [&] { return std::chrono::duration<double>(std::chrono::steady_clock::now() - begin).count(); };
    Mesh m;
    Base b;
    Soup soup;
    if (!m.read(mesh)) return std::fprintf(stderr, "%s is no mesh of the game's\n", mesh), 2;
    if (const char* why = b.read(m, which)) return std::fprintf(stderr, "chunk %u: %s\n", which, why), 2;
    if (!soup.read(source)) return std::fprintf(stderr, "%s is no .obj and no binary .ply\n", source), 2;
    soup.weld();
    if (soup.index.empty()) return std::fprintf(stderr, "%s has no surface\n", source), 2;

    // the chunk's surface by the pieces of its texture: a triangle has to be on one of them with all of its corners
    std::vector<uint32_t> piece(b.d.vertices);
    for (uint32_t v = 0; v < b.d.vertices; ++v) piece[v] = v;
    const auto of = [&](uint32_t v) { while (piece[v] != v) v = piece[v] = piece[piece[v]]; return v; };
    for (size_t t = 0; t < b.d.indices.size(); t += 3)
        for (int k = 1; k < 3; ++k) piece[of(b.d.indices[t + k])] = of(b.d.indices[t]);
    std::unordered_map<uint32_t, uint32_t> number;
    std::vector<std::vector<uint32_t>> lists, base;
    std::vector<uint32_t> owner(b.triangles());
    for (size_t t = 0; t < b.triangles(); ++t) {
        const auto [it, fresh] = number.emplace(of(b.d.indices[t * 3]), uint32_t(lists.size()));
        if (fresh) lists.emplace_back(), base.emplace_back();
        lists[it->second].insert(lists[it->second].end(), &b.d.indices[t * 3], &b.d.indices[t * 3] + 3);
        base[it->second].push_back(uint32_t(t)), owner[t] = it->second;
    }
    const vg_chunk::Surface all(b.d.indices.data(), b.d.indices.size(), b.d.positions);
    std::vector<vg_chunk::Surface> pieces;
    for (const auto& l : lists) pieces.emplace_back(l.data(), l.size(), b.d.positions);

    const size_t triangles = soup.index.size() / 3, vertices = soup.at.size() / 3;
    std::vector<uint32_t> on(triangles), sorted(soup.index.size());
    // (side by side in space, side by side in the tiles)
    meshopt_spatialSortTriangles(sorted.data(), soup.index.data(), soup.index.size(), soup.at.data(), vertices, 12);
    std::vector<Dense::Corner> corner(sorted.size());
    std::atomic<uint32_t> farthest{0};
    std::vector<double> edges((triangles + 65535) >> 16, 0.0), away(edges.size(), 0.0);
    ranges(triangles, threads, [&](size_t from, size_t end, size_t part) {
        for (size_t t = from; t < end; ++t) {
            const float* p[3];
            float middle[3];
            for (int k = 0; k < 3; ++k) p[k] = &soup.at[size_t(sorted[t * 3 + k]) * 3];
            for (int a = 0; a < 3; ++a) middle[a] = (p[0][a] + p[1][a] + p[2][a]) / 3;
            uint32_t nearest = 0;
            const float off = all.distance(middle, nearest);
            uint32_t bits, was = farthest;
            std::memcpy(&bits, &off, 4);
            while (bits > was && !farthest.compare_exchange_weak(was, bits)) {}
            away[part] += off, edges[part] += distance(p[0], p[1]);
            on[t] = owner[nearest];
            for (int k = 0; k < 3; ++k) {
                pieces[on[t]].distance(p[k], nearest);
                const uint32_t which_ = base[on[t]][nearest], *i = &b.d.indices[size_t(which_) * 3];
                const float *x = &b.d.positions[size_t(i[0]) * 3], *y = &b.d.positions[size_t(i[1]) * 3], *z = &b.d.positions[size_t(i[2]) * 3];
                float ab[3], ac[3], ap[3];
                for (int a = 0; a < 3; ++a) ab[a] = y[a] - x[a], ac[a] = z[a] - x[a], ap[a] = p[k][a] - x[a];
                const float d00 = dot(ab, ab), d01 = dot(ab, ac), d11 = dot(ac, ac), d20 = dot(ap, ab), d21 = dot(ap, ac), det = d00 * d11 - d01 * d01;
                float v = det > 1e-20f ? (d11 * d20 - d01 * d21) / det : 0, w = det > 1e-20f ? (d00 * d21 - d01 * d20) / det : 0;
                // (beside the triangle: its nearest point, near enough)
                v = std::clamp(v, 0.0f, 1.0f), w = std::clamp(w, 0.0f, 1.0f);
                if (v + w > 1) v /= v + w, w = 1 - v;
                corner[t * 3 + k] = {which_, {v, w}, sorted[t * 3 + k]};
            }
        }
    });
    float relief = 0, extent = 0;
    const uint32_t bits = farthest;
    std::memcpy(&relief, &bits, 4);
    double sum = 0, off = 0;
    for (size_t i = 0; i < edges.size(); ++i) sum += edges[i], off += away[i];
    for (int a = 0; a < 3; ++a) extent = std::max(extent, m.chunks[which].quant_scale[a]);
    const float edge = float(sum / double(triangles));
    std::printf("%zu triangles, edges of %.2f mm, %.2f mm off the chunk (%.1f at most), %zu pieces of texture, %.1f s\n", triangles, edge * 1000, off / double(triangles) * 1000, relief * 1000, pieces.size(), seconds());
    if (off / double(triangles) > extent * 0.1) return std::fprintf(stderr, "it does not lie where the chunk does\n"), 2;

    // a corner is one for all triangles of one piece that meet there
    Dense d;
    d.places = std::move(soup.at);
    d.way.assign(d.places.size(), 0.0f), d.height.assign(vertices, 0.0f), d.fixed.assign(vertices, 0);
    std::vector<uint32_t> known(vertices, ~0u), next, where;
    d.triangles.resize(sorted.size());
    for (size_t i = 0; i < sorted.size(); ++i) {
        uint32_t c = known[sorted[i]];
        while (c != ~0u && where[c] != on[i / 3]) c = next[c];
        if (c == ~0u) {
            c = uint32_t(d.corners.size());
            d.corners.push_back(corner[i]), where.push_back(on[i / 3]), next.push_back(known[sorted[i]]);
            known[sorted[i]] = c;
        }
        d.triangles[i] = c;
    }
    // where it ends it stays as it is
    std::vector<uint64_t> sides(sorted.size());
    for (size_t t = 0; t < sorted.size(); t += 3)
        for (int k = 0; k < 3; ++k) {
            const uint32_t x = sorted[t + k], y = sorted[t + (k + 1) % 3];
            sides[t + k] = uint64_t(std::min(x, y)) << 32 | std::max(x, y);
        }
    std::sort(sides.begin(), sides.end());
    size_t ends = 0;
    for (size_t i = 0; i < sides.size();) {
        size_t j = i;
        while (j < sides.size() && sides[j] == sides[i]) ++j;
        if (j - i != 2) d.fixed[size_t(sides[i] >> 32)] = d.fixed[size_t(sides[i] & 0xFFFFFFFF)] = 2, ++ends;
        i = j;
    }
    if (ends) std::printf("%zu edges at its ends\n", ends);
    for (size_t t = 0; t < triangles; t += 128) d.patches.push_back(uint32_t(t));
    d.patches.push_back(uint32_t(triangles));
    return write(name, m, which, b, d, edge, relief, threads);
}

// Any file of vg_giant's in the place of a chunk, within its box.
inline int assign(const char* name, const char* mesh, uint32_t which) {
    Mesh m;
    Base b;
    if (!m.read(mesh)) return std::fprintf(stderr, "%s is no mesh of the game's\n", mesh), 2;
    if (const char* why = b.read(m, which)) return std::fprintf(stderr, "chunk %u: %s\n", which, why), 2;
    std::FILE* f = std::fopen(name, "rb+");
    CvrVggHeader h;
    if (!f || std::fread(&h, sizeof h, 1, f) != 1 || h.magic != CVR_VGG_MAGIC || h.version != CVR_VGG_VERSION) return std::fprintf(stderr, "%s cannot be read\n", name), 2;
    h.mesh[0] = m.key[0], h.mesh[1] = m.key[1], h.chunk = which, h.indices = m.chunks[which].index_count, h.kinds = (h.kinds & ~CVR_VGG_TURNED) | CVR_VGG_FIT | (b.inward ? CVR_VGG_TURNED : 0);  // (it goes round as the chunk does)
    const bool written = std::fseek(f, 0, SEEK_SET) == 0 && std::fwrite(&h, sizeof h, 1, f) == 1;
    return std::fclose(f) == 0 && written ? 0 : 2;
}

inline int info(const char* name) {
    Mesh m;
    if (!m.read(name)) return std::fprintf(stderr, "%s is no mesh of the game's\n", name), 2;
    std::printf("%016llx%016llx\n", (unsigned long long)m.key[0], (unsigned long long)m.key[1]);
    for (uint32_t i = 0; i < m.chunks.size(); ++i) {
        const CvrVgLodChunk& c = m.chunks[i];
        Base b;
        const char* why = b.read(m, i);
        std::printf("chunk %2u: levels %02x, %6u triangles, %6u vertices, factory %u%s", i, c.lod_mask, c.index_count / 3, b.d.vertices, c.vertex_factory, c.two_sided ? ", two-sided" : b.inward ? ", INWARD" : "");
        if (why) {
            std::printf(": %s\n", why);
            continue;
        }
        float low[2] = {1e30f, 1e30f}, high[2] = {-1e30f, -1e30f};
        for (size_t v = 0; v < b.uv[0].size(); ++v) low[v & 1] = std::min(low[v & 1], b.uv[0][v]), high[v & 1] = std::max(high[v & 1], b.uv[0][v]);
        double area = 0;
        size_t open = 0;
        for (size_t t = 0; t < b.d.indices.size(); t += 3) area += std::pow(vg_chunk::Surface::size(&b.d.positions[size_t(b.d.indices[t]) * 3], &b.d.positions[size_t(b.d.indices[t + 1]) * 3], &b.d.positions[size_t(b.d.indices[t + 2]) * 3]), 2);
        for (uint8_t o : b.d.border) open += o;
        std::printf(", %.3f m2, %zu vertices at its ends, texture %.2f..%.2f %.2f..%.2f, %.2f m a texture, box %.3f %.3f %.3f\n", area, open, low[0], high[0], low[1], high[1], b.density[0], c.quant_scale[0] * 2, c.quant_scale[1] * 2, c.quant_scale[2] * 2);
    }
    return 0;
}

// Places that lie under another chunk of the same level are held where they are; how many.
inline size_t hold(const Mesh& m, uint32_t which, Dense& d, unsigned threads) {
    std::vector<float> positions;
    std::vector<uint32_t> indices;
    for (uint32_t i = 0; i < m.chunks.size(); ++i) {
        if (i == which || !(m.chunks[i].lod_mask & m.chunks[which].lod_mask)) continue;
        const vg_chunk::Decoded o = vg_chunk::decode(m.bytes.data(), m.bytes.size(), m.chunks[i]);
        const uint32_t from = uint32_t(positions.size() / 3);
        positions.insert(positions.end(), o.positions.begin(), o.positions.end());
        for (uint32_t v : o.indices) indices.push_back(from + v);
    }
    if (indices.empty()) return 0;
    const vg_chunk::Surface over(indices.data(), indices.size(), positions);
    std::atomic<size_t> held{0};
    ranges(d.fixed.size(), threads, [&](size_t from, size_t end, size_t) {
        size_t n = 0;
        for (size_t i = from; i < end; ++i) {
            uint32_t nearest = 0;
            if (!d.fixed[i] && over.distance(&d.places[i * 3], nearest) < kUnder) d.fixed[i] = 1, ++n;
        }
        held += n;
    });
    return held;
}

// The file of a dense mesh whose corners are on the chunk's triangles; `edge`: about how long its own are.
inline int write(const char* name, const Mesh& m, uint32_t which, const Base& b, const Dense& d, float edge, float relief, unsigned threads) {
    const CvrVgLodChunk& c = m.chunks[which];
    const size_t places = d.fixed.size();
    // tiles: halves of halves, by whole patches: the outline of one is as short as it can be
    const size_t patches = d.patches.size() - 1;
    std::vector<uint32_t> order(patches);
    std::vector<std::array<float, 3>> middles(patches);
    for (uint32_t p = 0; p < patches; ++p) {
        order[p] = p;
        std::array<float, 3> m = {0, 0, 0};
        for (size_t c = size_t(d.patches[p]) * 3; c < size_t(d.patches[p + 1]) * 3; ++c)
            for (int a = 0; a < 3; ++a) m[a] += d.places[size_t(d.corners[d.triangles[c]].place) * 3 + a];
        for (float& v : m) v /= std::max(float(d.patches[p + 1] - d.patches[p]) * 3, 1.0f);
        middles[p] = m;
    }
    std::vector<std::pair<size_t, size_t>> tiles, open = {{0, patches}};
    while (!open.empty()) {
        const auto [from, end] = open.back();
        open.pop_back();
        size_t triangles = 0;
        float low[3] = {3e30f, 3e30f, 3e30f}, high[3] = {-3e30f, -3e30f, -3e30f};
        for (size_t i = from; i < end; ++i) {
            triangles += d.patches[order[i] + 1] - d.patches[order[i]];
            for (int a = 0; a < 3; ++a) low[a] = std::min(low[a], middles[order[i]][a]), high[a] = std::max(high[a], middles[order[i]][a]);
        }
        if (triangles <= kTile || end - from < 2) {
            if (triangles) tiles.push_back({from, end});
            continue;
        }
        const int axis = high[0] - low[0] >= std::max(high[1] - low[1], high[2] - low[2]) ? 0 : high[1] - low[1] >= high[2] - low[2] ? 1 : 2;
        const size_t half = from + (end - from) / 2;
        std::nth_element(order.begin() + ptrdiff_t(from), order.begin() + ptrdiff_t(half), order.begin() + ptrdiff_t(end), [&](uint32_t x, uint32_t y) { return middles[x][axis] < middles[y][axis]; });
        open.push_back({from, half}), open.push_back({half, end});
    }

    CvrVggHeader h{};
    // (a vertex of the chunk's own has to come out where it is: the engine's grid is no finer than 2.5 of these)
    h.step = 1;
    while (h.step > std::min({c.quant_scale[0], c.quant_scale[1], c.quant_scale[2]}) / 32767 / 2.5f && h.step > 1e-6f) h.step /= 2;
    h.kinds = b.kinds | (b.inward ? CVR_VGG_TURNED : 0), h.mesh[0] = m.key[0], h.mesh[1] = m.key[1], h.chunk = which, h.indices = c.index_count, h.relief = relief;
    // a place inside one triangle of the chunk's goes where its texture coordinate is one the engine's vertices can have
    std::vector<uint8_t> inside(places, 0);
    std::vector<float> to(b.triangles() * 6, 0.0f);
    for (size_t t = 0; t < b.triangles(); ++t) {
        const uint32_t* i = &b.d.indices[t * 3];
        float x[3], y[3], u[2], v[2];
        for (int a = 0; a < 3; ++a) x[a] = b.d.positions[size_t(i[1]) * 3 + a] - b.d.positions[size_t(i[0]) * 3 + a], y[a] = b.d.positions[size_t(i[2]) * 3 + a] - b.d.positions[size_t(i[0]) * 3 + a];
        for (int a = 0; a < 2; ++a) u[a] = b.uv[0][size_t(i[1]) * 2 + a] - b.uv[0][size_t(i[0]) * 2 + a], v[a] = b.uv[0][size_t(i[2]) * 2 + a] - b.uv[0][size_t(i[0]) * 2 + a];
        const float det = u[0] * v[1] - u[1] * v[0];
        for (int a = 0; a < 3 && std::fabs(det) > 1e-14f; ++a) to[t * 6 + a] = (x[a] * v[1] - y[a] * u[1]) / det, to[t * 6 + 3 + a] = (y[a] * u[0] - x[a] * v[0]) / det;
    }
    for (const Dense::Corner& k : d.corners) {
        const float w = 1 - k.at.v - k.at.w;
        // (a place of several corners is on a seam)
        inside[k.place] = !inside[k.place] && k.at.v != 0 && k.at.w != 0 && w != 0 ? 1 : 2;
    }
    std::atomic<uint64_t> far{0};
    const auto made = [&](uint32_t corner) {
        const Dense::Corner& k = d.corners[corner];
        Vertex x = vertex(b, k);
        const float *p = &d.places[size_t(k.place) * 3], *w = &d.way[size_t(k.place) * 3];
        float moved[3] = {0, 0, 0};
        if (inside[k.place] == 1) {
            const float du = half(x.uv[0]) - x.uv[0], dv = half(x.uv[1]) - x.uv[1], *j = &to[size_t(k.base) * 6];
            for (int a = 0; a < 3; ++a) moved[a] = j[a] * du + j[3 + a] * dv;
            // (more than a part of an edge would turn triangles over: it is the texture that is off by a little, then)
            if (dot(moved, moved) < edge * edge / 16) x.uv[0] += du, x.uv[1] += dv;
            else moved[0] = moved[1] = moved[2] = 0, ++far;
        }
        for (int a = 0; a < 3; ++a) x.q[a] = int32_t(std::lround((p[a] + moved[a] + w[a] * d.height[k.place]) / h.step));
        x.edge = d.fixed[k.place] == 2;
        return x;
    };
    const int done = assemble(name, h, b.density, tiles.size(), threads, [&](size_t i) {
        const auto [from, end] = tiles[i];
        std::vector<uint32_t> used;
        for (size_t p = from; p < end; ++p) used.insert(used.end(), d.triangles.begin() + ptrdiff_t(d.patches[order[p]]) * 3, d.triangles.begin() + ptrdiff_t(d.patches[order[p] + 1]) * 3);
        std::vector<uint32_t> own = used;
        std::sort(own.begin(), own.end());
        own.erase(std::unique(own.begin(), own.end()), own.end());
        Part part;
        for (uint32_t v : own) part.vertices.push_back(made(v));
        Cluster all;
        for (uint32_t v : used) all.indices.push_back(uint32_t(std::lower_bound(own.begin(), own.end(), v) - own.begin()));
        part.clusters.push_back(std::move(all));
        return part;
    });
    if (far) std::printf("%llu vertices whose texture coordinate the engine rounds by more than is made up for\n", (unsigned long long)far.load());
    return done;
}

// `repeat`: of the normal map over the chunk's texture, both ways, and its strength.
inline int build(const char* name, const char* mesh, uint32_t which, float edge, const char* normals, float depth, unsigned threads, const float* repeat) {
    const auto begin = std::chrono::steady_clock::now();
    const auto seconds = [&] { return std::chrono::duration<double>(std::chrono::steady_clock::now() - begin).count(); };
    Mesh m;
    Map map;
    Base b;
    if (!m.read(mesh)) return std::fprintf(stderr, "%s is no mesh of the game's\n", mesh), 2;
    const bool mapped = std::strcmp(normals, "-") != 0;
    if (mapped && !map.read(normals)) return std::fprintf(stderr, "%s is no picture that can be read (.tga)\n", normals), 2;
    if (const char* why = b.read(m, which)) return std::fprintf(stderr, "chunk %u: %s\n", which, why), 2;
    if (mapped && !(b.kinds & CVR_VGG_TANGENT)) return std::fprintf(stderr, "chunk %u has no tangents\n", which), 2;
    const CvrVgLodChunk& c = m.chunks[which];
    map.scale[0] = repeat[0], map.scale[1] = repeat[1], map.strength = repeat[2];
    Dense d = dense(b, edge, threads);
    const size_t places = d.fixed.size();
    size_t ends = 0;
    for (uint8_t f : d.fixed) ends += f != 0;
    const size_t held = hold(m, which, d, threads);
    std::printf("a texture covers %.2f m, the second %.2f; %zu places lie under another chunk\n", b.density[0], b.density[1], held);
    std::printf("%zu triangles into %zu, %zu places (%zu where it ends), %.1f s\n", b.triangles(), d.triangles.size() / 3, places, ends, seconds()), std::fflush(stdout);

    // which way the second number of the map goes is what makes a surface of it
    float relief = 0;
    if (depth != 0) {
        std::vector<float> x[2], none(places, 0.0f);
        double off[2] = {}, before[2] = {};
        int best = 0;
        for (int way = 0; way < (mapped ? 2 : 1); ++way) {
            map.flip = way ? -1.0f : 1.0f;
            const Map* from = mapped ? &map : nullptr;
            Heights h = rises(b, d, from, threads);
            pulls(h, b, d, edge);
            x[way].assign(places, 0.0f);
            const int rounds = settle(h, d, edge, x[way], threads);
            off[way] = unlike(b, d, from, x[way], threads), before[way] = unlike(b, d, from, none, threads);
            std::printf("heights%s: the surface is turned %.2f degrees away from what the map says, %.2f without them; %d rounds, %.1f s\n", way ? ", the map's second number the other way" : "", off[way], before[way], rounds,
                        seconds());
            std::fflush(stdout);
            if (off[way] < off[best]) best = way;
        }
        if (mapped && off[best] > before[best] * kWorth) return std::fprintf(stderr, "chunk %u: the map has no relief for it\n", which), 3;
        d.height.swap(x[best]);
        std::vector<float> sorted(places);
        for (size_t i = 0; i < places; ++i) d.height[i] *= depth, sorted[i] = d.height[i], relief = std::max(relief, std::fabs(d.height[i]));
        std::sort(sorted.begin(), sorted.end());
        const auto at = [&](double p) { return sorted[size_t(p * double(places - 1))] * 1000; };
        std::printf("heights, mm: least %.2f, 1 %% %.2f, 10 %% %.2f, half %.2f, 90 %% %.2f, 99 %% %.2f, most %.2f\n", at(0), at(0.01), at(0.1), at(0.5), at(0.9), at(0.99), at(1));
    }

    return write(name, m, which, b, d, edge, relief, threads);
}

}  // namespace relief
