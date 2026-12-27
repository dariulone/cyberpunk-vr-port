// vg_cache_tests.exe [FOLDER] -- the builder of modes 3 to 5 and its files (.cvg), through the very function the plugin
// calls (vg_c_api.h): made-up meshes, and with FOLDER the game's own as CyberpunkVR_VirtualGeometryLodRaw=1 writes them.
//
// Of every mesh: two builds into two empty folders are the same file, byte for byte; read back from it, every triangle of
// the source is there once, at its place, its corners in their order, by the engine's own numbers of its vertices, whose
// positions are the source's; a file with one byte changed, cut short, of another version, or another mesh's under its
// name is not taken, and what is made instead is the first file again; a half-written one is not looked at. Another index,
// position, format, stride, base or shader is another key; the same bytes elsewhere in memory are the same.
// The check itself is checked: a triangle taken out, one twice and a corner of another vertex are found.
#include "vg_c_api.h"
#include "vg_builder.hpp"
#include "vg_chunk.hpp"

#include <atomic>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <random>
#include <string>
#include <thread>

namespace fs = std::filesystem;
using Bytes = std::vector<uint8_t>;
namespace {

std::atomic<int> failures = 0;
void check(bool ok, const std::string& what) {
    if (ok) return;
    if (++failures <= 20) std::printf("FAILED: %s\n", what.c_str());
}

struct Raw {
    std::string name;
    Bytes ib, vb;
    uint32_t bits = 16, count = 0;
    int32_t base = 0;
    uint32_t stride = 0, format = 0, at = 0;
    uint64_t vs = 0x1122334455667788, ps = 0x99AABBCCDDEEFF00;
    uint32_t index(uint32_t i) const {
        if (bits == 16) {
            uint16_t v;
            std::memcpy(&v, ib.data() + size_t(i) * 2, 2);
            return uint32_t(int32_t(v) + base);
        }
        uint32_t v;
        std::memcpy(&v, ib.data() + size_t(i) * 4, 4);
        return uint32_t(int32_t(v) + base);
    }
    uint32_t vertices() const { return uint32_t(vb.size() / stride); }
    // the position as the format says, written down here a second time
    std::array<float, 3> position(uint32_t v) const {
        const uint8_t* p = vb.data() + size_t(v) * stride + at;
        std::array<float, 3> r{};
        for (int k = 0; k < 3; ++k) {
            int16_t s;
            if (format == 6 || format == 2) std::memcpy(&r[k], p + k * 4, 4);
            else {
                std::memcpy(&s, p + k * 2, 2);
                r[k] = format == 10 ? vg_chunk::half_to_float(uint16_t(s)) : format == 11 ? float(uint16_t(s)) / 65535.0f : format == 13 ? std::max(-1.0f, float(s) / 32767.0f) : float(s) / 32767.0f;
            }
        }
        return r;
    }
};

struct Made {
    bool ok = false, from_disk = false;
    uint64_t key = 0;
};
Made make(const Raw& m, const fs::path& folder) {
    CvrVgBuiltMeshView v{};
    Made r;
    r.ok = cvr_vg_build_mesh_from_raw(m.ib.data(), uint32_t(m.ib.size()), m.bits, m.count, m.base, m.vb.data(), uint32_t(m.vb.size()), m.stride, m.format, m.at, m.vs, m.ps, folder.string().c_str(), 1, &v) != 0;
    if (r.ok) r.from_disk = v.from_disk_cache != 0, r.key = v.content_hash, cvr_vg_free_built_mesh(v.opaque_handle);
    return r;
}
fs::path file_of(const fs::path& folder, uint64_t key) {
    char n[32];
    std::snprintf(n, sizeof n, "%016llx.cvg", static_cast<unsigned long long>(key));
    return folder / n;
}
Bytes read(const fs::path& p) {
    std::ifstream f(p, std::ios::binary);
    return Bytes((std::istreambuf_iterator<char>(f)), {});
}
void write(const fs::path& p, const Bytes& b) {
    std::ofstream(p, std::ios::binary | std::ios::trunc).write(reinterpret_cast<const char*>(b.data()), std::streamsize(b.size()));
}

// What of the source the file's leaves do not give back: triangles missing, there twice, with other corners; positions.
struct Wrong {
    uint64_t missing = 0, twice = 0, corners = 0, positions = 0;
    bool any() const { return missing || twice || corners || positions; }
};
Wrong against(const Raw& m, const cvr::vg::BuiltAsset& a) {
    Wrong w;
    std::vector<uint8_t> seen(m.count / 3, 0);
    for (const auto& c : a.clusters) {
        if (!(c.flags & cvr::vg::kClusterFlagIsLeaf)) continue;
        for (uint32_t t = 0; t < c.triangle_count; ++t) {
            const uint32_t from = a.cluster_orig_tri.at(c.index_offset / 3 + t);
            if (from >= seen.size()) {
                ++w.twice;
                continue;
            }
            if (seen[from]++) ++w.twice;
            uint32_t got[3], want[3];
            for (int k = 0; k < 3; ++k) {
                got[k] = a.cluster_remap.at(c.vertex_offset + a.cluster_indices.at(c.index_offset + t * 3 + k));
                want[k] = m.index(from * 3 + k);
                if (got[k] >= a.vertices.size() || got[k] >= m.vertices()) {
                    ++w.positions;
                    continue;
                }
                const auto p = m.position(got[k]);
                w.positions += std::memcmp(a.vertices[got[k]].pos, p.data(), 12) != 0;
            }
            // (which corner is the first is no matter to the picture; which way round is)
            bool same = false;
            for (int r = 0; r < 3; ++r) same |= got[0] == want[r] && got[1] == want[(r + 1) % 3] && got[2] == want[(r + 2) % 3];
            w.corners += !same;
        }
    }
    for (uint8_t s : seen) w.missing += !s;
    return w;
}

struct Sums {
    std::atomic<uint64_t> meshes = 0, triangles = 0, clusters = 0, bytes = 0, refused = 0, spoilt = 0, left = 0, controls = 0;
};

void whole(const Raw& m, const fs::path& work, std::mt19937& random, Sums& s, int spoils) {
    const fs::path one = work / "one", two = work / "two";
    const Made a = make(m, one), b = make(m, two);
    if (!a.ok) {
        ++s.left;
        check(!b.ok && !fs::exists(two) | fs::is_empty(two), m.name + ": refused once and made once");
        return;
    }
    const fs::path file = file_of(one, a.key);
    const Bytes first = read(file);
    check(b.ok && a.key == b.key && !a.from_disk && !b.from_disk && !first.empty() && first == read(file_of(two, b.key)), m.name + ": two builds are one file");
    const Made again = make(m, one);
    check(again.ok && again.from_disk && again.key == a.key, m.name + ": the second time it is read");
    cvr::vg::BuiltAsset asset;
    std::string why;
    check(cvr::vg::load_cvg_validated(file.string(), asset, &why), m.name + ": " + why);
    const Wrong w = against(m, asset);
    check(!w.any(), m.name + ": missing " + std::to_string(w.missing) + ", twice " + std::to_string(w.twice) + ", other corners " + std::to_string(w.corners) + ", positions " + std::to_string(w.positions));
    for (auto& c : asset.clusters)
        if ((c.flags & cvr::vg::kClusterFlagIsLeaf) && c.triangle_count > 1) {  // the check checked
            cvr::vg::BuiltAsset less = asset, more = asset, other = asset;
            const size_t n = size_t(&c - asset.clusters.data());
            --less.clusters[n].triangle_count;
            more.cluster_orig_tri[c.index_offset / 3] = more.cluster_orig_tri[c.index_offset / 3 + 1];
            uint32_t& v = other.cluster_remap[c.vertex_offset + other.cluster_indices[c.index_offset]];
            v = v ? v - 1 : 1;
            check(against(m, less).missing == 1 && against(m, more).twice > 0 && against(m, other).corners > 0, m.name + ": a spoilt list was not found");
            s.controls += 3;
            break;
        }
    // files that must not be taken
    for (int i = 0; i < spoils; ++i) {
        Bytes bad = first;
        std::string how;
        switch (i % 4) {
            case 0: { const size_t at = random() % bad.size(); bad[at] ^= uint8_t(1u << random() % 8); how = "a bit of byte " + std::to_string(at); break; }
            case 1: bad.resize(random() % bad.size()); how = "cut to " + std::to_string(bad.size()); break;
            case 2: bad[4] += 1; how = "another version"; break;
            default: bad.insert(bad.end(), 16, 0); how = "16 bytes more"; break;
        }
        write(file, bad);
        const Made r = make(m, one);
        ++s.spoilt;
        const bool good = r.ok && !r.from_disk && read(file) == first;
        s.refused += good;
        check(good, m.name + ": taken with " + how);
    }
    // a write that was broken off leaves its .tmp: nobody reads it, and the next build is whole
    fs::remove(file);
    write(fs::path(file) += ".tmp", Bytes(first.begin(), first.begin() + first.size() / 2));
    const Made r = make(m, one);
    check(r.ok && !r.from_disk && read(file) == first && !fs::exists(fs::path(file) += ".tmp"), m.name + ": after a write that was broken off");
    ++s.meshes, s.triangles += m.count / 3, s.clusters += asset.clusters.size(), s.bytes += first.size();
}

// ---- made up
struct Shape {
    std::vector<std::array<float, 3>> points;
    std::vector<uint32_t> indices;
    uint32_t at(float x, float y, float z) {
        points.push_back({x, y, z});
        return uint32_t(points.size() - 1);
    }
    void triangle(uint32_t a, uint32_t b, uint32_t c) { indices.insert(indices.end(), {a, b, c}); }
};
Shape sheet(int n, float bend) {
    Shape s;
    for (int j = 0; j <= n; ++j)
        for (int i = 0; i <= n; ++i) s.at(float(i) / n - .5f, float(j) / n - .5f, bend * std::sin(i * .4f) * std::cos(j * .3f));
    for (int j = 0; j < n; ++j)
        for (int i = 0; i < n; ++i) {
            const uint32_t a = uint32_t(j * (n + 1) + i), b = a + 1, c = a + uint32_t(n) + 1, d = c + 1;
            s.triangle(a, b, c), s.triangle(b, d, c);
        }
    return s;
}
Shape seams(int n) {  // every square has corners of its own: as at the seams of a texture, points stored more than once
    Shape s;
    const auto z = [](int i, int j) { return .1f * std::sin(i * .7f) * std::cos(j * .5f); };
    for (int j = 0; j < n; ++j)
        for (int i = 0; i < n; ++i) {
            const auto p = [&](int u, int v) { return s.at(float(u) / n - .5f, float(v) / n - .5f, z(u, v)); };
            const uint32_t a = p(i, j), b = p(i + 1, j), c = p(i, j + 1), d = p(i + 1, j + 1);
            s.triangle(a, b, c), s.triangle(b, d, c);
        }
    return s;
}
Shape odd() {  // T-junctions, triangles without a surface, the same ones again, both ways round, wires
    Shape s = sheet(10, .05f);
    const uint32_t a = s.at(-.9f, 0, 0), b = s.at(-.7f, 0, 0), m = s.at(-.8f, 0, 0), c = s.at(-.8f, .2f, 0), d = s.at(-.8f, -.2f, 0);
    s.triangle(a, b, c), s.triangle(a, d, m), s.triangle(m, d, b);          // m lies on an edge that has no point there
    s.triangle(a, m, b), s.triangle(a, a, b), s.triangle(c, c, c);          // no surface
    for (int i = 0; i < 5; ++i) s.triangle(a, b, c);                        // again and again
    s.triangle(a, c, b), s.triangle(b, a, c);                               // the other way round, and begun elsewhere
    for (int i = 0; i < 60; ++i) {                                          // wires 0.0002 thick
        const float x = .6f + i * .004f;
        const uint32_t p = s.at(x, -.5f, .3f), q = s.at(x + .0002f, -.5f, .3f), r = s.at(x, .5f, .3f), t = s.at(x + .0002f, .5f, .3f);
        s.triangle(p, q, r), s.triangle(q, t, r);
    }
    return s;
}
Shape mirrored(Shape s) {
    for (auto& p : s.points) p[0] = -p[0];
    return s;
}
Raw raw(const std::string& name, const Shape& s, uint32_t bits, int32_t base, uint32_t format) {
    Raw m;
    m.name = name + ", " + std::to_string(bits) + " bits, base " + std::to_string(base) + ", format " + std::to_string(format);
    m.bits = bits, m.base = base, m.format = format, m.count = uint32_t(s.indices.size());
    m.at = format == 6 ? 4 : 0, m.stride = format == 6 ? 24 : 8;
    const uint32_t before = base > 0 ? uint32_t(base) : 0;  // vertices of others in front
    m.vb.assign(size_t(before + s.points.size()) * m.stride, 0xA5);
    for (size_t v = 0; v < s.points.size(); ++v)
        for (int k = 0; k < 3; ++k) {
            uint8_t* p = m.vb.data() + (before + v) * m.stride + m.at;
            const float x = s.points[v][k];
            if (format == 6) std::memcpy(p + k * 4, &x, 4);
            else {
                const int16_t q = int16_t(std::lround(std::clamp(x, -1.f, 1.f) * 32767));
                std::memcpy(p + k * 2, &q, 2);
            }
        }
    for (uint32_t i : s.indices) {
        const uint32_t stored = uint32_t(int32_t(i + before) - base);
        const uint8_t* p = reinterpret_cast<const uint8_t*>(&stored);
        m.ib.insert(m.ib.end(), p, p + bits / 8);
    }
    return m;
}

void keys(const Raw& m, const fs::path& work) {
    const uint64_t key = make(m, work).key;
    Raw c = m;                                              // (a copy: the same bytes elsewhere)
    check(make(c, work).key == key, "the same bytes elsewhere are another key");
    const auto other = [&](const char* what, auto change) {
        Raw o = m;
        change(o);
        const Made r = make(o, work);
        check(!r.ok || (r.key != key && !r.from_disk), std::string("another ") + what + " is the same key");
    };
    other("index", [](Raw& o) { std::swap(o.ib[0], o.ib[o.bits / 8]), std::swap(o.ib[1], o.ib[o.bits / 8 + 1]); });
    other("position", [](Raw& o) { o.vb[size_t(o.index(3)) * o.stride + o.at] ^= 1; });
    other("byte of a vertex that is no position", [](Raw& o) { o.vb[size_t(o.index(3)) * o.stride + o.stride - 1] ^= 1; });
    other("format", [](Raw& o) { o.format = 14; });
    other("vertex shader", [](Raw& o) { o.vs ^= 1; });
    other("pixel shader", [](Raw& o) { o.ps ^= 1; });
    other("number of indices", [](Raw& o) { o.count -= 3; });
    other("base", [](Raw& o) {
        o.base -= 1;
        for (size_t i = 0; i < o.ib.size(); i += 2) { uint16_t v; std::memcpy(&v, &o.ib[i], 2); ++v; std::memcpy(&o.ib[i], &v, 2); }
    });
    // indices beyond the vertices, a number of them that is no triangle: nothing is made
    Raw bad = m;
    bad.vb.resize(bad.vb.size() - bad.stride);
    check(!make(bad, work).ok, "an index beyond the vertices was taken");
    bad = m, bad.count -= 1;
    check(!make(bad, work).ok, "two thirds of a triangle were taken");
}

}  // namespace

int main(int argc, char** argv) {
    const fs::path work = fs::temp_directory_path() / ("vg-cache-tests-" + std::to_string(std::random_device{}()));
    std::mt19937 random(251);
    {
        Sums s;
        const std::pair<const char*, Shape> shapes[] = {{"a sheet", sheet(24, .1f)}, {"seams", seams(20)}, {"odd things", odd()}, {"odd things mirrored", mirrored(odd())}, {"one triangle", sheet(1, 0)}};
        for (const auto& [name, shape] : shapes)
            for (uint32_t bits : {16u, 32u})
                for (int32_t base : {0, 7, -5})
                    for (uint32_t format : {6u, 13u}) {
                        fs::remove_all(work);
                        whole(raw(name, shape, bits, base, format), work, random, s, 12);
                    }
        keys(raw("keys", odd(), 16, 0, 13), work / "keys");
        check(s.meshes == 60 && s.refused == s.spoilt, "every made-up mesh went through");
        std::printf("made up: %llu meshes, %llu triangles, all there once and as they were; %llu of %llu spoilt files refused and made again the same; %llu spoilt lists found\n", s.meshes.load(), s.triangles.load(), s.refused.load(), s.spoilt.load(), s.controls.load());
    }
    if (argc > 1) {
        Sums s;
        std::atomic<uint64_t> others = 0;
        std::vector<fs::path> files;
        for (const auto& entry : fs::directory_iterator(argv[1])) files.push_back(entry.path());
        std::sort(files.begin(), files.end());
        std::atomic<size_t> next = 0;
        const auto some = [&](const fs::path& work) {
          std::mt19937 random(251);
          for (size_t n; (n = next++) < files.size();) {
            const fs::path& path = files[n];
            std::ifstream in(path, std::ios::binary);
            char magic[8];
            uint32_t count = 0, size = 0;
            in.read(magic, 8).read(reinterpret_cast<char*>(&count), 4).read(reinterpret_cast<char*>(&size), 4);
            if (!in || std::memcmp(magic, "CVRVGRAW", 8) || size != sizeof(CvrVgLodChunk)) continue;
            std::vector<CvrVgLodChunk> chunks(count);
            in.read(reinterpret_cast<char*>(chunks.data()), std::streamsize(size) * count);
            const Bytes bytes((std::istreambuf_iterator<char>(in)), {});
            for (uint32_t i = 0; i < count; ++i) {
                const CvrVgLodChunk& c = chunks[i];
                const vg_chunk::Decoded d = vg_chunk::decode(bytes.data(), bytes.size(), c);
                const vg_chunk::Element p = vg_chunk::find_element(c, vg_chunk::kPosition, 0);
                if (!c.wanted || !d.valid || p.type != vg_chunk::kShort4N) {
                    ++others;
                    continue;
                }
                Raw m;
                m.name = path.filename().string() + " " + std::to_string(i);
                m.count = c.index_count, m.stride = c.stream_stride[p.stream], m.format = 13, m.at = p.offset;
                m.ib.assign(bytes.begin() + c.index_offset, bytes.begin() + c.index_offset + size_t(c.index_count) * 2);
                const size_t from = c.stream_offset[p.stream];
                m.vb.assign(bytes.begin() + from, bytes.begin() + std::min(bytes.size(), from + size_t(d.vertices) * m.stride));
                m.vb.resize(size_t(d.vertices) * m.stride);
                fs::remove_all(work);
                whole(m, work, random, s, 2);
            }
          }
        };
        std::vector<std::thread> threads;
        for (unsigned i = 0; i < std::max(1u, std::thread::hardware_concurrency() / 2); ++i) threads.emplace_back(some, work / std::to_string(i));
        for (std::thread& t : threads) t.join();
        check(s.meshes > 0 && s.refused == s.spoilt, "every mesh of the game went through");
        std::printf("the game's: %llu meshes, %llu triangles in %llu clusters, %.1f MB of files: all there once and as they were; %llu left to the engine by the builder, %llu not wanted or of another kind; %llu of %llu spoilt files refused and made again the same; %llu spoilt lists found\n",
                    s.meshes.load(), s.triangles.load(), s.clusters.load(), double(s.bytes) / 1048576, s.left.load(), others.load(), s.refused.load(), s.spoilt.load(), s.controls.load());
    }
    fs::remove_all(work);
    if (failures) std::printf("%d checks FAILED\n", failures.load());
    else std::puts("all cache tests passed");
    return failures ? 1 : 0;
}
