// vg_quality.cpp -- what one mode makes of a view against what another does, in pixels of the engine's own targets.
//
//   vg_quality head FILE                         the file's head as JSON (its cameras, to find the same view and jitter)
//   vg_quality compare REFERENCE[;REFERENCE...] OTHER... [--fault eye:1|eye:2|wire|normal|hole]    a line for every OTHER
//   vg_quality motion VIEW [--fault slower|none|jump]
//
// The files are the port's vg_pictures_*.bin (rust/.../virtual_geometry/groups/pictures.rs): depth, stencil and the
// material targets as a stage has left them, both eyes, before any upscaling. Every eye by itself:
//   outline   where the depth jumps by more than a plane could; from every such pixel of one picture to the nearest of the
//             other, both ways. What jumps by 5 % has to be found again at 2 %, so that nothing hangs on one threshold.
//   disparity a pixel's point, by either picture's depth, seen from the other eye: how far apart the two are there.
//             Away from the outlines of both pictures, where both show the same surface.
//   holes     pixels more than a pixel from any outline whose depth is another surface's.
//   thin      what is one or two pixels wide and in front of what is on both sides of it; lost when nothing in front is left
//             within a pixel.
//   normals   the angle between them, on the same surface.
// Some things blink in a world that stands still, in the engine's own frames too. With several references what all of them
// have has to be there, and what is there has to be in one of them; how many pixels they do not agree in is said.
// With --where FILE only what is another depth in that picture than in the first reference is looked at, and 4 pixels around it.
// With --all nothing is left out (within_frame.py: what is compared has no arms in it). Otherwise
// the player's own arms are left out, everything nearer than 1.2 m in either picture and 2 pixels around it: they swing after
// the head for some frames in any mode. How many pixels that is, is said ("the_players").
// No morphological filter anywhere. --fault spoils the other picture first: the comparison has to refuse it.
//
// `motion`: the motion vectors and the depth of a frame against what its own camera and the one before say, for one eye of a
// capture of the port (frame_capture.rs) whose numbers quality.py writes to VIEW. Every pixel farther than 3 m (the hands
// are the player's) is put into the world and into the frame before: how far that is from where its vector points, and
// whether the surface there is the same one. --fault: vectors a tenth too short, none at all, the frame before a little off.
//
// Exit code: 0 it holds (docs/virtual-geometry-v2 EVIDENCE.md 4.5), 1 it does not, 2 the files are not comparable.
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

namespace {
constexpr uint32_t MAGIC = 0x54475643;
constexpr int REACH = 16;
constexpr double ARMS = 1.2;
struct Part {
    uint32_t format, width, height, pitch, row, rows, offset;
};
struct File {
    std::vector<uint8_t> bytes;
    uint32_t frame = 0, stage = 0, number = 0, mode = 0, head = 0;
    uint32_t view[2][4]{};
    double clip[2][4][4]{}, at[2][3]{};
    int32_t origin[3]{};
    std::vector<Part> parts;
};
[[noreturn]] void bad(const std::string& why) {
    std::fprintf(stderr, "%s\n", why.c_str());
    std::exit(2);
}
File load(const char* path) {
    File f;
    FILE* in = std::fopen(path, "rb");
    if (!in) bad(std::string("cannot open ") + path);
    std::fseek(in, 0, SEEK_END);
    f.bytes.resize(size_t(std::ftell(in)));
    std::fseek(in, 0, SEEK_SET);
    const bool whole = std::fread(f.bytes.data(), 1, f.bytes.size(), in) == f.bytes.size();
    std::fclose(in);
    if (!whole || f.bytes.size() < 256) bad(std::string("not whole: ") + path);
    std::vector<uint32_t> w(64);
    std::memcpy(w.data(), f.bytes.data(), w.size() * 4);
    if (w[0] != MAGIC) bad(std::string("not a picture: ") + path);
    f.frame = w[1], f.stage = w[2], f.number = w[3], f.mode = w[5], f.head = w[14];
    std::memcpy(f.view, &w[6], 32);
    float c[38];
    std::memcpy(c, f.bytes.data() + 60, sizeof c);
    for (int i = 0; i < 32; i++) f.clip[i / 16][i / 4 % 4][i % 4] = c[i];
    for (int i = 0; i < 6; i++) f.at[i / 3][i % 3] = c[32 + i];
    f.parts.resize(w[4]);
    std::memcpy(f.origin, f.bytes.data() + 212, 12);
    if (f.parts.size() > 16 || 224 + f.parts.size() * 28 != f.head || f.head > f.bytes.size()) bad(std::string("a head that does not add up: ") + path);
    std::memcpy(f.parts.data(), f.bytes.data() + 224, f.parts.size() * 28);
    for (const Part& p : f.parts)
        if (uint64_t(f.head) + p.offset + uint64_t(p.pitch) * (p.rows - 1) + p.row > f.bytes.size()) bad(std::string("a part that is not there: ") + path);
    return f;
}
// One eye of one file.
struct Eye {
    int w = 0, h = 0;
    std::vector<float> depth;
    std::vector<float> normal;  // 3 a pixel; empty: no such target
    float d(int x, int y) const { return depth[size_t(y) * w + x]; }
};
const uint8_t* texel(const File& f, const Part& p, uint32_t x, uint32_t y, uint32_t size) { return f.bytes.data() + f.head + p.offset + size_t(y) * p.pitch + size_t(x) * size; }
// (stretched, as the engine does, until its largest part is 1: that is how such a target is known)
bool vectors(uint32_t v, float n[3]) {
    for (int i = 0; i < 3; i++) n[i] = float(v >> (10 * i) & 1023) / 1023.0f * 2 - 1;
    const float l = std::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]);
    const float most = std::max({std::fabs(n[0]), std::fabs(n[1]), std::fabs(n[2])});
    if (!(l > 0.5f)) return false;
    for (int i = 0; i < 3; i++) n[i] /= l;
    return most > 0.985f;
}
// The target whose texels are such vectors nearly everywhere is that of the normals.
int normals_of(const File& f) {
    int best = -1;
    double most = 0.8;
    for (size_t i = 0; i < f.parts.size(); i++) {
        const Part& p = f.parts[i];
        if (p.format != 24 && p.format != 23) continue;  // R10G10B10A2
        size_t all = 0, unit = 0;
        for (uint32_t y = 3; y < p.height; y += 17)
            for (uint32_t x = 3; x < p.width; x += 17) {
                uint32_t v;
                std::memcpy(&v, texel(f, p, x, y, 4), 4);
                if ((v & 0x3FFFFFFF) == 0) continue;
                float n[3];
                all++, unit += vectors(v, n);
            }
        const double share = all > 500 ? double(unit) / double(all) : 0;
        if (share > most) most = share, best = int(i);
    }
    return best;
}
Eye eye_of(const File& f, int e, int normals) {
    const Part& p = f.parts[0];
    if (p.row != p.width * 4) bad("the first part is no 32 bit depth");
    Eye o;
    const uint32_t* v = f.view[e];
    o.w = int(v[2]), o.h = int(v[3]);
    if (!o.w || !o.h || v[0] + v[2] > p.width || v[1] + v[3] > p.height) bad("an eye outside of its target");
    o.depth.resize(size_t(o.w) * o.h);
    for (int y = 0; y < o.h; y++) std::memcpy(&o.depth[size_t(y) * o.w], texel(f, p, v[0], v[1] + y, 4), size_t(o.w) * 4);
    if (normals >= 0) {
        o.normal.resize(o.depth.size() * 3);
        for (int y = 0; y < o.h; y++)
            for (int x = 0; x < o.w; x++) {
                uint32_t t;
                std::memcpy(&t, texel(f, f.parts[size_t(normals)], v[0] + x, v[1] + y, 4), 4);
                float* n = &o.normal[(size_t(y) * o.w + x) * 3];
                if ((t & 0x3FFFFFFF) == 0 || !vectors(t, n)) n[0] = n[1] = n[2] = 0;
            }
    }
    return o;
}
// Where the depth jumps by more than the share `t`, and by more than the surface on either side goes on to: the nearer pixel.
std::vector<uint8_t> outlines(const Eye& e, float t) {
    std::vector<uint8_t> out(e.depth.size());
    const auto line = [&](int n, auto at, auto mark) {
        for (int i = 0; i + 1 < n; i++) {
            const float a = at(i), b = at(i + 1), jump = std::fabs(a - b);
            const float before = i ? std::fabs(a - at(i - 1)) : 0, behind = i + 2 < n ? std::fabs(at(i + 2) - b) : 0;
            if (jump - 1.5f * std::min(before, behind) > t * std::max(a, b)) mark(a > b ? i : i + 1);
        }
    };
    for (int y = 0; y < e.h; y++) line(e.w, [&](int x) { return e.d(x, y); }, [&](int x) { out[size_t(y) * e.w + x] = 1; });
    for (int x = 0; x < e.w; x++) line(e.h, [&](int y) { return e.d(x, y); }, [&](int y) { out[size_t(y) * e.w + x] = 1; });
    return out;
}
double nearest(const std::vector<uint8_t>& map, int w, int h, int x, int y, int reach) {
    double best = 1e9;
    for (int r = 0; r <= reach && r <= best; r++)
        for (int dy = -r; dy <= r; dy++) {
            const int step = std::abs(dy) == r ? 1 : std::max(1, 2 * r);
            for (int dx = -r; dx <= r; dx += step) {
                const int u = x + dx, v = y + dy;
                if (u >= 0 && v >= 0 && u < w && v < h && map[size_t(v) * w + u]) best = std::min(best, std::sqrt(double(dx * dx + dy * dy)));
            }
        }
    return best;
}
struct Spread {
    std::vector<double> v;
    double at(double q) {
        if (v.empty()) return 0;
        const size_t k = std::min(v.size() - 1, size_t(std::ceil(q * double(v.size()))) - (q > 0));
        std::nth_element(v.begin(), v.begin() + ptrdiff_t(k), v.end());
        return v[k];
    }
    double most() const { return v.empty() ? 0 : *std::max_element(v.begin(), v.end()); }
    size_t above(double x) const { return size_t(std::count_if(v.begin(), v.end(), [&](double a) { return a > x; })); }
};
// The place, from the left eye, of what a pixel of eye `e` shows at this depth.
bool place(const double m[4][4], double u, double v, double d, double out[3]) {
    double a[3][4];
    const double k[3] = {u, v, d};
    for (int i = 0; i < 3; i++)
        for (int j = 0; j < 4; j++) a[i][j] = m[i][j] - k[i] * m[3][j];
    for (int i = 0; i < 3; i++) {
        int p = i;
        for (int r = i + 1; r < 3; r++)
            if (std::fabs(a[r][i]) > std::fabs(a[p][i])) p = r;
        if (std::fabs(a[p][i]) < 1e-14) return false;
        for (int j = 0; j < 4; j++) std::swap(a[i][j], a[p][j]);
        for (int r = 0; r < 3; r++)
            if (r != i) {
                const double s = a[r][i] / a[i][i];
                for (int j = i; j < 4; j++) a[r][j] -= s * a[i][j];
            }
    }
    for (int i = 0; i < 3; i++) out[i] = -a[i][3] / a[i][i];
    return true;
}
bool seen(const double m[4][4], const double p[3], int w, int h, double& x, double& y) {
    double c[4];
    for (int i = 0; i < 4; i++) c[i] = m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3];
    if (!(c[3] > 1e-3)) return false;
    x = (c[0] / c[3] * 0.5 + 0.5) * w, y = (0.5 - 0.5 * c[1] / c[3]) * h;
    return true;
}
struct Thin {
    int x, y;
    float back;
};
// One or two pixels wide, across or along, and 5 % in front of both sides.
std::vector<Thin> thin(const Eye& e) {
    std::vector<Thin> out;
    const auto front = [](float a, float b) { return a - b > 0.05f * a; };
    for (int y = 2; y + 3 < e.h; y++)
        for (int x = 2; x + 3 < e.w; x++) {
            const float c = e.d(x, y);
            for (int along = 0; along < 2; along++) {
                const float l = along ? e.d(x, y - 1) : e.d(x - 1, y), r = along ? e.d(x, y + 1) : e.d(x + 1, y), s = along ? e.d(x, y + 2) : e.d(x + 2, y);
                if (front(c, l) && (front(c, r) || (!front(r, c) && front(c, s)))) {
                    out.push_back({x, y, std::max(l, front(c, r) ? r : s)});
                    break;
                }
            }
        }
    return out;
}
void spoil(Eye& e, int eye, const std::string& fault, const std::vector<Thin>& wires) {
    const auto moved = [&](int by) {
        for (int y = 0; y < e.h; y++)
            for (int x = e.w - 1; x >= by; x--) {
                const size_t to = size_t(y) * e.w + x;
                e.depth[to] = e.depth[to - by];
                if (!e.normal.empty()) std::copy_n(&e.normal[(to - by) * 3], 3, &e.normal[to * 3]);
            }
    };
    if (fault == "eye:1" && eye == 1) moved(1);
    if (fault == "eye:2" && eye == 1) moved(2);
    if (fault == "wire" && eye == 1) {
        // the longest upright one: what is behind it is there instead
        int best = 0;
        std::vector<Thin> line;
        for (int x = 0; x < e.w; x++) {
            std::vector<Thin> run;
            for (const Thin& t : wires)
                if (t.x == x) {
                    if (!run.empty() && t.y != run.back().y + 1) run.clear();
                    run.push_back(t);
                    if (int(run.size()) > best) best = int(run.size()), line = run;
                }
        }
        for (const Thin& t : line)
            for (int dx = -2; dx <= 2; dx++)
                if (float& d = e.depth[size_t(t.y) * e.w + size_t(std::clamp(t.x + dx, 0, e.w - 1))]; d > t.back * 1.02f) d = t.back;
    }
    if (fault == "normal" && eye == 1)
        for (size_t i = 0; i + 2 < e.normal.size(); i += 3) {
            const float c = 0.99255f, s = 0.12187f, x = e.normal[i], y = e.normal[i + 1];  // 7 degrees
            e.normal[i] = c * x - s * y, e.normal[i + 1] = s * x + c * y;
        }
    if (fault == "hole" && eye == 0) {
        // 4 by 4 pixels of something 3 to 100 m away, with nothing else for 12 around them
        const std::vector<uint8_t> edge = outlines(e, 0.02f);
        for (int y = 16; y < e.h - 20; y += 4)
            for (int x = 16; x < e.w - 20; x += 4) {
                bool good = true;
                for (int v = y - 12; good && v < y + 16; v++)
                    for (int u = x - 12; good && u < x + 16; u++) good = !edge[size_t(v) * e.w + u] && e.d(u, v) < 0.02f / 3 && e.d(u, v) > 0.02f / 100;
                if (!good) continue;
                for (int v = y; v < y + 4; v++)
                    for (int u = x; u < x + 4; u++) e.depth[size_t(v) * e.w + u] *= 0.5f;
                return;
            }
    }
}
// What the reference pictures of an eye have in common, and what any of them has.
struct Reference {
    std::vector<Eye> all;
    std::vector<uint8_t> strict, loose;  // outlines: in the first and in every other, too; in any
    std::vector<Thin> wires;             // there in every one
    std::vector<uint8_t> near_;          // the player's arms in any
    size_t unsure = 0;
    float arms = 0;
};
bool wire_in(const Eye& e, const Thin& t, float front) {
    for (int dy = -1; dy <= 1; dy++)
        for (int dx = -1; dx <= 1; dx++)
            if (e.d(t.x + dx, t.y + dy) - t.back > 0.02f * front) return true;
    return false;
}
bool g_all = false;  // --all: nothing is left out for being near
// --where FILE: only where that picture's depth is another than the first reference's, and WHERE pixels around it
const char* g_where = nullptr;
std::vector<uint8_t> g_elsewhere[2];
constexpr int WHERE = 4;
void elsewhere(const File& reference, const char* name) {
    const File other = load(name);
    if (std::memcmp(reference.view, other.view, sizeof other.view)) bad("other targets");
    for (int e = 0; e < 2; e++) {
        const Eye a = eye_of(reference, e, -1), b = eye_of(other, e, -1);
        g_elsewhere[e].assign(a.depth.size(), 1);
        for (int y = 0; y < a.h; y++)
            for (int x = 0; x < a.w; x++)
                if (std::fabs(a.d(x, y) - b.d(x, y)) > 1e-4f * std::max(a.d(x, y), b.d(x, y)))
                    for (int v = std::max(0, y - WHERE); v <= std::min(a.h - 1, y + WHERE); v++)
                        for (int u = std::max(0, x - WHERE); u <= std::min(a.w - 1, x + WHERE); u++) g_elsewhere[e][size_t(v) * a.w + u] = 0;
    }
}
Reference reference(const std::vector<File>& files, int e, int normals) {
    Reference r;
    for (const File& f : files) r.all.push_back(eye_of(f, e, normals));
    const Eye& a = r.all[0];
    // depth over the distance ahead: part + first / w, of the camera's rows
    const auto& m = files[0].clip[e];
    const double len = m[3][0] * m[3][0] + m[3][1] * m[3][1] + m[3][2] * m[3][2];
    const double part = (m[2][0] * m[3][0] + m[2][1] * m[3][1] + m[2][2] * m[3][2]) / len;
    r.arms = g_all ? 1e30f : float(part + (m[2][3] - part * m[3][3]) / ARMS);
    r.strict = outlines(a, 0.05f), r.loose = outlines(a, 0.02f), r.wires = thin(a);
    r.near_.assign(a.depth.size(), 0);
    for (const Eye& o : r.all)
        for (size_t i = 0; i < o.depth.size(); i++) r.near_[i] |= o.depth[i] > r.arms;
    for (size_t k = 1; k < r.all.size(); k++) {
        const Eye& o = r.all[k];
        const std::vector<uint8_t> theirs = outlines(o, 0.02f);
        for (int y = 0; y < a.h; y++)
            for (int x = 0; x < a.w; x++) {
                const size_t i = size_t(y) * a.w + x;
                if (r.strict[i] && nearest(theirs, a.w, a.h, x, y, 1) > 1.5) r.strict[i] = 0;
                r.loose[i] |= theirs[i];
            }
        std::erase_if(r.wires, [&](const Thin& t) { return !wire_in(o, t, a.d(t.x, t.y)); });
    }
    for (size_t i = 0; i < a.depth.size(); i++) {
        float low = a.depth[i], high = low;
        for (const Eye& o : r.all) low = std::min(low, o.depth[i]), high = std::max(high, o.depth[i]);
        r.unsure += !r.near_[i] && high - low > 0.001f * high;
    }
    return r;
}
bool compare(const std::vector<File>& refs, const Reference ref[2], const char* b, const std::string& fault, int normals) {
    const File &f = refs[0], g = load(b);
    if (std::memcmp(f.view, g.view, sizeof f.view) || f.parts.size() != g.parts.size()) bad("other targets");
    double off = 0;
    const auto apart_ = [&](const File& h) {
        for (int i = 0; i < 32; i++) off = std::max(off, std::fabs(h.clip[i / 16][i / 4 % 4][i % 4] - g.clip[i / 16][i / 4 % 4][i % 4]));
        for (int i = 0; i < 3; i++) off = std::max(off, std::fabs(double(h.origin[i]) - g.origin[i]) / 131072);
    };
    for (const File& h : refs) apart_(h);
    bool ok = true;
    std::printf("{\"reference\":%u,\"references\":%zu,\"other\":%u,\"modes\":[%u,%u],\"stage\":%u,\"fault\":\"%s\",\"cameras_apart\":%.3g,\"normals_in\":%d,\"eyes\":[", f.frame, refs.size(), g.frame, f.mode, g.mode, f.stage, fault.c_str(), off, normals);
    for (int e = 0; e < 2; e++) {
        const Reference& r = ref[e];
        const int w = r.all[0].w, h = r.all[0].h;
        Eye o = eye_of(g, e, normals);
        spoil(o, e, fault, r.wires);
        const std::vector<uint8_t> strict[2] = {r.strict, outlines(o, 0.05f)};
        std::vector<uint8_t> loose[2] = {r.loose, outlines(o, 0.02f)};
        std::vector<uint8_t> own(o.depth.size());
        size_t players = 0;
        for (int y = 0; y < h; y++)
            for (int x = 0; x < w; x++)
                if (r.near_[size_t(y) * w + x] || o.d(x, y) > r.arms)
                    for (int v = std::max(0, y - 2); v <= std::min(h - 1, y + 2); v++)
                        for (int u = std::max(0, x - 2); u <= std::min(w - 1, x + 2); u++) own[size_t(v) * w + u] = 1;
        for (size_t i = 0; i < g_elsewhere[e].size(); i++) own[i] |= g_elsewhere[e][i];
        for (size_t i = 0; i < own.size(); i++)
            if (own[i]) players++, loose[0][i] = loose[1][i] = 1;  // (what ends there ends in both)
        Spread away, apart, turned;
        size_t lost = 0, holes = 0, same = 0, unlike = 0, edge = 0;
        int far_x = -1, far_y = -1;
        double farthest = 0;
        for (int y = 0; y < h; y++)
            for (int x = 0; x < w; x++) {
                const size_t i = size_t(y) * w + x;
                if (own[i]) continue;
                // the reference that shows here what is most like it
                const float q = o.depth[i];
                size_t best = 0;
                for (size_t k = 1; k < r.all.size(); k++)
                    if (std::fabs(r.all[k].depth[i] - q) < std::fabs(r.all[best].depth[i] - q)) best = k;
                const Eye& t = r.all[best];
                const float p = t.depth[i];
                unlike += p != q;
                for (int k = 0; k < 2; k++)
                    if (strict[k][i] && x > 1 && y > 1 && x < w - 2 && y < h - 2) {
                        const double d = std::min(double(REACH), nearest(loose[1 - k], w, h, x, y, REACH));
                        away.v.push_back(d);
                        if (d > farthest) farthest = d, far_x = x, far_y = y;
                    }
                if (nearest(loose[0], w, h, x, y, 1) <= 1.5 || nearest(loose[1], w, h, x, y, 1) <= 1.5) {
                    edge++;
                    continue;
                }
                if (std::fabs(p - q) > 0.05f * std::max(p, q)) {
                    holes++;
                    continue;
                }
                if (p < 1e-7f) continue;  // the sky
                same++;
                double at[3], other[3], x0, y0, x1, y1;
                const double u = (x + 0.5) / w * 2 - 1, v = 1 - (y + 0.5) / h * 2;
                if (place(f.clip[e], u, v, p, at) && place(f.clip[e], u, v, q, other) && seen(f.clip[1 - e], at, w, h, x0, y0) && seen(f.clip[1 - e], other, w, h, x1, y1)) apart.v.push_back(std::hypot(x0 - x1, y0 - y1));
                if (normals >= 0) {
                    const float *m = &t.normal[i * 3], *n = &o.normal[i * 3];
                    const double c = double(m[0]) * n[0] + double(m[1]) * n[1] + double(m[2]) * n[2];
                    if (m[0] || m[1] || m[2]) turned.v.push_back(m[0] == n[0] && m[1] == n[1] && m[2] == n[2] ? 0 : std::acos(std::clamp(c, -1.0, 1.0)) * 57.29578);
                }
            }
        size_t looked = 0;
        for (const Thin& t : r.wires) {
            if (own[size_t(t.y) * w + t.x]) continue;
            looked++;
            lost += !wire_in(o, t, r.all[0].d(t.x, t.y));
        }
        const double o99 = away.at(0.99), d99 = apart.at(0.99), n99 = turned.at(0.99);
        const bool good = !away.v.empty() && !apart.v.empty() && looked != 0 && o99 <= 0.5 && farthest <= 1.0 && d99 <= 0.5 && holes == 0 && lost == 0 && (normals < 0 || n99 <= 5);
        ok &= good;
        std::printf("%s{\"holds\":%s,\"size\":[%d,%d],\"depths_unlike\":%zu,\"outline\":{\"pixels\":%zu,\"p50\":%.3f,\"p99\":%.3f,\"max\":%.3f,\"beyond_1\":%zu,\"at\":[%d,%d]},\"disparity\":{\"pixels\":%zu,\"p50\":%.4f,\"p99\":%.4f,\"max\":%.3f,\"beyond_half\":%zu},\"holes\":%zu,\"thin\":{\"pixels\":%zu,\"lost\":%zu},\"normals\":{\"pixels\":%zu,\"p50\":%.3f,\"p99\":%.3f},\"by_outlines\":%zu,\"the_players\":%zu,\"references_differ\":%zu}",
                    e ? "," : "", good ? "true" : "false", w, h, unlike, away.v.size(), away.at(0.5), o99, farthest, away.above(1.0), far_x, far_y, apart.v.size(), apart.at(0.5), d99, apart.most(), apart.above(0.5), holes, looked, lost, turned.v.size(), turned.at(0.5), n99, edge, players, r.unsure);
    }
    std::printf("],\"holds\":%s}\n", ok ? "true" : "false");
    return ok;
}
int compare(const char* list, const std::vector<const char*>& others, const std::string& fault) {
    std::vector<File> refs;
    for (std::string left = list; !left.empty();) {
        const size_t cut = left.find(';');
        refs.push_back(load(left.substr(0, cut).c_str()));
        left = cut == std::string::npos ? "" : left.substr(cut + 1);
        if (std::memcmp(refs[0].view, refs.back().view, sizeof refs[0].view) || refs[0].parts.size() != refs.back().parts.size()) bad("references that are not alike");
    }
    if (g_where) elsewhere(refs[0], g_where);
    const int normals = normals_of(refs[0]);
    const Reference both[2] = {reference(refs, 0, normals), reference(refs, 1, normals)};
    bool ok = true;
    for (const char* o : others) ok &= compare(refs, both, o, fault, normals);
    return ok ? 0 : 1;
}
struct Camera {
    double at[3], right[3], up[3], ahead[3], side[4], near_, far_;  // side: the tangents left, right, up, down
};
std::vector<uint8_t> raw(const std::string& path, size_t least) {
    std::vector<uint8_t> v;
    FILE* in = std::fopen(path.c_str(), "rb");
    if (!in) bad("cannot open " + path);
    std::fseek(in, 0, SEEK_END);
    v.resize(size_t(std::ftell(in)));
    std::fseek(in, 0, SEEK_SET);
    const bool whole = std::fread(v.data(), 1, v.size(), in) == v.size();
    std::fclose(in);
    if (!whole || v.size() < least) bad("not whole: " + path);
    return v;
}
double half(uint16_t h) {
    const int e = h >> 10 & 31, m = h & 1023;
    const double v = e == 0 ? std::ldexp(double(m), -24) : e == 31 ? 0 : std::ldexp(double(m + 1024), e - 25);
    return h & 0x8000 ? -v : v;
}
int motion(const char* path, const std::string& fault) {
    FILE* in = std::fopen(path, "r");
    if (!in) bad(std::string("cannot open ") + path);
    int w, h;
    double scale[2];
    Camera c[2];
    char files[3][1024];
    bool read = std::fscanf(in, "%d %d %lf %lf", &w, &h, &scale[0], &scale[1]) == 4;
    for (Camera& k : c) {
        double* all[] = {k.at, k.right, k.up, k.ahead};
        for (double* v : all) read = read && std::fscanf(in, "%lf %lf %lf", v, v + 1, v + 2) == 3;
        read = read && std::fscanf(in, "%lf %lf %lf %lf %lf %lf", &k.side[0], &k.side[1], &k.side[2], &k.side[3], &k.near_, &k.far_) == 6;
    }
    for (auto& f : files) read = read && std::fscanf(in, " %1023[^\n]", f) == 1;
    std::fclose(in);
    if (!read || w < 16 || h < 16) bad("a view that does not add up");
    const std::vector<uint8_t> now = raw(files[0], size_t(w) * h * 4), before = raw(files[1], size_t(w) * h * 4), vectors_ = raw(files[2], size_t(w) * h * 4);
    const auto depth = [&](const std::vector<uint8_t>& v, int x, int y) {
        float d;
        std::memcpy(&d, &v[(size_t(y) * w + x) * 4], 4);
        return double(d);
    };
    // (reversed depth)
    const auto distance = [](const Camera& k, double d) { return d > 1e-7 ? k.near_ * k.far_ / (k.far_ - k.near_) / (d + k.near_ / (k.far_ - k.near_)) : 0; };
    if (fault == "jump") c[1].at[0] += 0.02 * c[1].right[0], c[1].at[1] += 0.02 * c[1].right[1], c[1].at[2] += 0.02 * c[1].right[2];
    Spread off, moved;
    size_t same = 0, other = 0;
    for (int y = 2; y < h - 2; y++)
        for (int x = 2; x < w - 2; x++) {
            const double z = distance(c[0], depth(now, x, y));
            if (z <= 3) continue;
            // (no outline beside it: the vectors there are of the nearer surface)
            bool edge = false;
            for (int k = 0; k < 4; k++) {
                const double o = distance(c[0], depth(now, x + (k == 0) - (k == 1), y + (k == 2) - (k == 3)));
                edge |= !(std::fabs(o - z) < 0.02 * z);
            }
            if (edge) continue;
            const double u = (x + 0.5) / w, v = (y + 0.5) / h;
            const double tx = c[0].side[0] + (c[0].side[1] - c[0].side[0]) * u, ty = c[0].side[2] - (c[0].side[2] - c[0].side[3]) * v;
            double to[3];
            for (int i = 0; i < 3; i++) to[i] = c[0].at[i] + z * (c[0].ahead[i] + tx * c[0].right[i] + ty * c[0].up[i]) - c[1].at[i];
            const auto along = [&](const double* a) { return to[0] * a[0] + to[1] * a[1] + to[2] * a[2]; };
            const double ahead = along(c[1].ahead);
            if (ahead < 0.1) continue;
            const double u1 = (along(c[1].right) / ahead - c[1].side[0]) / (c[1].side[1] - c[1].side[0]), v1 = (c[1].side[2] - along(c[1].up) / ahead) / (c[1].side[2] - c[1].side[3]);
            uint16_t m[2];
            std::memcpy(m, &vectors_[(size_t(y) * w + x) * 4], 4);
            double mu = half(m[0]) * scale[0], mv = half(m[1]) * scale[1];
            if (fault == "slower") mu *= 0.9, mv *= 0.9;
            if (fault == "none") mu = mv = 0;
            moved.v.push_back(std::hypot((u1 - u) * w, (v1 - v) * h));
            off.v.push_back(std::hypot((mu - (u1 - u)) * w, (mv - (v1 - v)) * h));
            const int px = int(std::floor(u1 * w)), py = int(std::floor(v1 * h));
            if (px < 1 || py < 1 || px >= w - 1 || py >= h - 1) continue;
            // some pixel around there is of that distance
            bool there = false;
            for (int dy = -1; dy <= 1; dy++)
                for (int dx = -1; dx <= 1; dx++) there |= std::fabs(distance(c[1], depth(before, px + dx, py + dy)) - ahead) < 0.02 * ahead;
            (there ? same : other)++;
        }
    std::printf("{\"fault\":\"%s\",\"pixels\":%zu,\"camera_moved_px\":%.3f,\"off_p50\":%.4f,\"off_p99\":%.4f,\"off_beyond_half\":%.6f,\"another_surface_before\":%.6f}\n", fault.c_str(), off.v.size(), moved.at(0.5), off.at(0.5), off.at(0.99),
                off.v.empty() ? 0 : double(off.above(0.5)) / double(off.v.size()), same + other ? double(other) / double(same + other) : 0);
    return 0;
}
}  // namespace

int main(int n, char** v) {
    if (n == 3 && !std::strcmp(v[1], "head")) {
        const File f = load(v[2]);
        std::printf("{\"frame\":%u,\"stage\":%u,\"number\":%u,\"mode\":%u,\"clip\":[", f.frame, f.stage, f.number, f.mode);
        for (int i = 0; i < 32; i++) std::printf("%s%.9g", i ? "," : "", f.clip[i / 16][i / 4 % 4][i % 4]);
        std::printf("],\"origin\":[%d,%d,%d],\"parts\":[", f.origin[0], f.origin[1], f.origin[2]);
        for (size_t i = 0; i < f.parts.size(); i++) std::printf("%s[%u,%u,%u]", i ? "," : "", f.parts[i].format, f.parts[i].width, f.parts[i].height);
        std::printf("]}\n");
        return 0;
    }
    if (n >= 4 && !std::strcmp(v[1], "compare")) {
        std::string fault;
        std::vector<const char*> others;
        for (int i = 3; i < n; i++)
            if (!std::strcmp(v[i], "--fault") && i + 1 < n) fault = v[++i];
            else if (!std::strcmp(v[i], "--all")) g_all = true;
            else if (!std::strcmp(v[i], "--where") && i + 1 < n) g_where = v[++i];
            else others.push_back(v[i]);
        return compare(v[2], others, fault);
    }
    if (n >= 3 && !std::strcmp(v[1], "motion")) return motion(v[2], n == 5 && !std::strcmp(v[3], "--fault") ? v[4] : "");
    std::fprintf(stderr, "vg_quality head FILE | motion VIEW [--fault slower|none|jump] | compare REFERENCE[;REFERENCE...] OTHER... [--fault eye:1|eye:2|wire|normal|hole]\n");
    return 2;
}
