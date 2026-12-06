// weapon_shapes: the collision shapes of the game's weapon meshes -- closed, concave, as drawn -- for the loose guns and
// magazines (rust/crates/cvr-physhands/src/part_shape.rs reads the file; gun_flight.rs uses it).
//
// Usage: weapon_shapes OODLE_DLL LIST.txt OUT.bin [threads]
//        weapon_shapes --obj OODLE_DLL FILE.mesh OUT.obj
// LIST.txt: a line "<extracted .mesh file>|<depot path>" per mesh (tools/weapon_shapes/list.py writes it).
//
// WHY NOT THE MESH ITSELF. A drawn mesh is not a solid: shells cut into each other, backs left open where another part
// covers them, one-sided plates. So each mesh is made solid first:
//   1. its LOD 0 triangles are put into a grid of 1 mm cells (1.5 mm for the long ones): every cell a triangle touches;
//   2. the outside is flooded in from the border through the cells farther than kClose from any of those, and grown
//      back by kClose: a slit narrower than 2 x kClose (a seam, an open back) is shut, a trigger guard's hole is not;
//   3. what the outside did not reach is the solid; the signed distance to its border is taken both ways (exact
//      Euclidean transform) and the surface is drawn out of it (surface nets): one closed mesh;
//   4. the mesh is simplified by quadric edge collapses while the mean error stays under kError.
// The volume, the centre of mass and the inertia tensor are the solid cells'.
//
// OUT.bin, little-endian: "CVRW", u32 version (1), u32 count, count x {u64 hash (FNV-1a 64 of the depot path), u32
// offset, u32 size} sorted by hash, then the records:
//   f32 lo[3], f32 step[3]: a vertex is lo + step * u16; f32 volume (m^3); f32 com[3]; f32 inertia[6] (xx yy zz xy xz
//   yz per unit mass, m^2, about the centre of mass); f32 support[26][3]: the farthest point along each of 26 directions;
//   u16 vertices, u16 triangles; vertices x u16[3]; triangles x u16[3] (counter-clockwise from outside).
#include "../grip_generator/cr2w_mesh.hpp"
#include <atomic>
#include <cstdio>
#include <iostream>
#include <map>
#include <mutex>
#include <queue>
#include <set>
#include <thread>
#include <unordered_map>

using namespace gripgen;

namespace {
constexpr double kClose = 0.0026;    // m: half the widest slit that is shut
constexpr double kError = 0.00035;   // m: the mean distance the simplified surface may be off
constexpr int kMostTriangles = 7000; // and no more triangles than this, whatever the error
constexpr double kIso = -0.3;        // cells: the surface among the signed distances (a touched cell counts as solid)

struct V3 {
    double x{}, y{}, z{};
};
V3 operator+(V3 a, V3 b) { return {a.x + b.x, a.y + b.y, a.z + b.z}; }
V3 operator-(V3 a, V3 b) { return {a.x - b.x, a.y - b.y, a.z - b.z}; }
V3 operator*(V3 a, double s) { return {a.x * s, a.y * s, a.z * s}; }
double Dot(V3 a, V3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
V3 Cross(V3 a, V3 b) { return {a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x}; }
double Len(V3 a) { return std::sqrt(Dot(a, a)); }

// ---------------------------------------------------------------- the grid
struct Grid {
    int n[3]{};
    double h{};
    V3 lo;
    size_t Size() const { return size_t(n[0]) * n[1] * n[2]; }
    size_t At(int x, int y, int z) const { return (size_t(z) * n[1] + y) * n[0] + x; }
    V3 Centre(int x, int y, int z) const { return {lo.x + (x + 0.5) * h, lo.y + (y + 0.5) * h, lo.z + (z + 0.5) * h}; }
};

// The triangle and the box of half size `e` at `c` overlap (Akenine-Moeller's separating axes).
bool Overlaps(V3 c, double e, V3 a, V3 b, V3 d) {
    const V3 v[3] = {a - c, b - c, d - c};
    const V3 f[3] = {v[1] - v[0], v[2] - v[1], v[0] - v[2]};
    for (int k = 0; k < 3; ++k) {
        const double p0 = k == 0 ? v[0].x : k == 1 ? v[0].y : v[0].z, p1 = k == 0 ? v[1].x : k == 1 ? v[1].y : v[1].z,
                     p2 = k == 0 ? v[2].x : k == 1 ? v[2].y : v[2].z;
        if (std::min({p0, p1, p2}) > e || std::max({p0, p1, p2}) < -e) return false;
    }
    const V3 n = Cross(f[0], f[1]);
    if (std::abs(Dot(n, v[0])) > e * (std::abs(n.x) + std::abs(n.y) + std::abs(n.z))) return false;
    for (const V3& g : f)
        for (int k = 0; k < 3; ++k) {
            const V3 u = k == 0 ? V3{0, -g.z, g.y} : k == 1 ? V3{g.z, 0, -g.x} : V3{-g.y, g.x, 0};
            const double p0 = Dot(u, v[0]), p1 = Dot(u, v[1]), p2 = Dot(u, v[2]);
            const double r = e * (std::abs(u.x) + std::abs(u.y) + std::abs(u.z));
            if (std::min({p0, p1, p2}) > r || std::max({p0, p1, p2}) < -r) return false;
        }
    return true;
}

// The exact squared distance (cells) from every cell to the nearest one `mask` holds (Felzenszwalb and Huttenlocher).
void Distance(const Grid& g, const std::vector<uint8_t>& mask, uint8_t want, std::vector<float>& d) {
    const float inf = 1e12f;
    d.resize(g.Size());
    for (size_t i = 0; i < d.size(); ++i) d[i] = mask[i] == want ? 0.f : inf;
    const int m = std::max({g.n[0], g.n[1], g.n[2]});
    std::vector<float> f(m), out(m);
    std::vector<int> v(m);
    std::vector<double> z(size_t(m) + 1);
    auto pass = [&](size_t start, size_t stride, int n) {
        for (int q = 0; q < n; ++q) f[q] = d[start + q * stride];
        int k = 0;
        v[0] = 0;
        z[0] = -1e30;
        z[1] = 1e30;
        for (int q = 1; q < n; ++q) {
            double s;
            while (true) {
                s = ((double(f[q]) + double(q) * q) - (double(f[v[k]]) + double(v[k]) * v[k])) / (2.0 * q - 2.0 * v[k]);
                if (s > z[k] || k == 0) break;
                --k;
            }
            if (s <= z[k]) {
                v[0] = q;
                k = 0;
                z[0] = -1e30;
                z[1] = 1e30;
                continue;
            }
            ++k;
            v[k] = q;
            z[k] = s;
            z[k + 1] = 1e30;
        }
        k = 0;
        for (int q = 0; q < n; ++q) {
            while (z[k + 1] < q) ++k;
            const double t = double(q) - v[k];
            out[q] = float(t * t + f[v[k]]);
        }
        for (int q = 0; q < n; ++q) d[start + q * stride] = out[q];
    };
    for (int zc = 0; zc < g.n[2]; ++zc)
        for (int y = 0; y < g.n[1]; ++y) pass(g.At(0, y, zc), 1, g.n[0]);
    for (int zc = 0; zc < g.n[2]; ++zc)
        for (int x = 0; x < g.n[0]; ++x) pass(g.At(x, 0, zc), size_t(g.n[0]), g.n[1]);
    for (int y = 0; y < g.n[1]; ++y)
        for (int x = 0; x < g.n[0]; ++x) pass(g.At(x, y, 0), size_t(g.n[0]) * g.n[1], g.n[2]);
}

struct Solid {
    std::vector<V3> v;
    std::vector<std::array<int, 3>> t;
    double volume{};
    V3 com;
    double inertia[6]{};
    int raw{};
    double h{}, error{};
};

// ---------------------------------------------------------------- the simplification
struct Quadric {
    double a[10]{};
    double area{};
    void Add(const Quadric& o) {
        for (int i = 0; i < 10; ++i) a[i] += o.a[i];
        area += o.area;
    }
    static Quadric Plane(V3 n, double d, double w) {
        Quadric q;
        const double p[4] = {n.x, n.y, n.z, d};
        int k = 0;
        for (int i = 0; i < 4; ++i)
            for (int j = i; j < 4; ++j) q.a[k++] = w * p[i] * p[j];
        q.area = w;
        return q;
    }
    double At(V3 p) const {
        return a[0] * p.x * p.x + 2 * a[1] * p.x * p.y + 2 * a[2] * p.x * p.z + 2 * a[3] * p.x + a[4] * p.y * p.y + 2 * a[5] * p.y * p.z + 2 * a[6] * p.y + a[7] * p.z * p.z +
               2 * a[8] * p.z + a[9];
    }
    bool Best(V3& out) const {
        const double m00 = a[0], m01 = a[1], m02 = a[2], m11 = a[4], m12 = a[5], m22 = a[7];
        const double det = m00 * (m11 * m22 - m12 * m12) - m01 * (m01 * m22 - m12 * m02) + m02 * (m01 * m12 - m11 * m02);
        const double s = std::max({m00, m11, m22});
        if (std::abs(det) < 1e-6 * s * s * s) return false;
        const double bx = -a[3], by = -a[6], bz = -a[8];
        out.x = (bx * (m11 * m22 - m12 * m12) - m01 * (by * m22 - m12 * bz) + m02 * (by * m12 - m11 * bz)) / det;
        out.y = (m00 * (by * m22 - m12 * bz) - bx * (m01 * m22 - m12 * m02) + m02 * (m01 * bz - by * m02)) / det;
        out.z = (m00 * (m11 * bz - by * m12) - m01 * (m01 * bz - by * m02) + bx * (m01 * m12 - m11 * m02)) / det;
        return true;
    }
};

double Simplify(std::vector<V3>& v, std::vector<std::array<int, 3>>& t, double error, int most) {
    const int n = int(v.size());
    std::vector<Quadric> q(n);
    std::vector<std::vector<int>> at(n);
    std::vector<uint8_t> dead(t.size(), 0), gone(n, 0);
    std::vector<int> stamp(n, 0);
    for (int i = 0; i < int(t.size()); ++i) {
        const V3 a = v[t[i][0]], c = Cross(v[t[i][1]] - a, v[t[i][2]] - a);
        const double l = Len(c);
        for (int k : t[i]) at[k].push_back(i);
        if (l < 1e-14) continue;
        const V3 nn = c * (1 / l);
        const Quadric p = Quadric::Plane(nn, -Dot(nn, a), 0.5 * l);
        for (int k : t[i]) q[k].Add(p);
    }
    struct Item {
        double cost;
        int a, b, sa, sb;
        V3 p;
        bool operator<(const Item& o) const { return cost > o.cost; }
    };
    std::priority_queue<Item> heap;
    auto push = [&](int a, int b) {
        Quadric s = q[a];
        s.Add(q[b]);
        V3 best = (v[a] + v[b]) * 0.5;
        V3 p;
        double cost = s.At(best);
        for (V3 c : {v[a], v[b]}) {
            const double e = s.At(c);
            if (e < cost) cost = e, best = c;
        }
        if (s.Best(p) && Len(p - v[a]) < 4 * Len(v[b] - v[a]) && s.At(p) < cost) cost = s.At(p), best = p;
        // the mean squared distance; a length's share keeps flat parts' triangles from turning into needles
        const double mean = std::max(cost, 0.0) / std::max(s.area, 1e-12) + 1e-6 * Dot(v[a] - v[b], v[a] - v[b]);
        heap.push({mean, a, b, stamp[a], stamp[b], best});
    };
    for (const auto& f : t)
        for (int k = 0; k < 3; ++k)
            if (f[k] < f[(k + 1) % 3]) push(f[k], f[(k + 1) % 3]);
    int left = int(t.size());
    double worst = 0;
    std::vector<int> na, nb;
    while (!heap.empty() && left > 24) {
        const Item it = heap.top();
        heap.pop();
        if (gone[it.a] || gone[it.b] || stamp[it.a] != it.sa || stamp[it.b] != it.sb) continue;
        if (std::sqrt(it.cost) > error && left <= most) break;
        // the link condition: exactly two common neighbours (the surface stays closed and a manifold)
        auto ring = [&](int c, std::vector<int>& out) {
            out.clear();
            for (int f : at[c])
                if (!dead[f])
                    for (int k : t[f])
                        if (k != c) out.push_back(k);
            std::sort(out.begin(), out.end());
            out.erase(std::unique(out.begin(), out.end()), out.end());
        };
        ring(it.a, na);
        ring(it.b, nb);
        int common = 0;
        for (int k : na) common += std::binary_search(nb.begin(), nb.end(), k);
        if (common != 2) continue;
        bool flips = false;
        for (int side = 0; side < 2 && !flips; ++side) {
            const int c = side ? it.b : it.a, o = side ? it.a : it.b;
            for (int f : at[c]) {
                if (dead[f]) continue;
                const auto& tr = t[f];
                if (tr[0] == o || tr[1] == o || tr[2] == o) continue;
                V3 p[3], w[3];
                for (int k = 0; k < 3; ++k) p[k] = v[tr[k]], w[k] = tr[k] == c ? it.p : v[tr[k]];
                const V3 n0 = Cross(p[1] - p[0], p[2] - p[0]), n1 = Cross(w[1] - w[0], w[2] - w[0]);
                const double l0 = Len(n0), l1 = Len(n1);
                if (l1 < 1e-13 || (l0 > 1e-13 && Dot(n0, n1) < 0.25 * l0 * l1)) {
                    flips = true;
                    break;
                }
                // no needles: a sliver's height a hundredth of its longest side at least
                const double longest = std::max({Len(w[1] - w[0]), Len(w[2] - w[1]), Len(w[0] - w[2])});
                if (l1 < 0.01 * longest * longest) {
                    flips = true;
                    break;
                }
            }
        }
        if (flips) continue;
        worst = std::max(worst, it.cost);
        v[it.a] = it.p;
        q[it.a].Add(q[it.b]);
        gone[it.b] = 1;
        for (int f : at[it.b]) {
            if (dead[f]) continue;
            auto& tr = t[f];
            if (tr[0] == it.a || tr[1] == it.a || tr[2] == it.a) {
                dead[f] = 1;
                --left;
                continue;
            }
            for (int& k : tr)
                if (k == it.b) k = it.a;
            at[it.a].push_back(f);
        }
        at[it.b].clear();
        auto& la = at[it.a];
        la.erase(std::remove_if(la.begin(), la.end(), [&](int f) { return dead[f] != 0; }), la.end());
        ++stamp[it.a];
        ring(it.a, na);
        for (int k : na) push(it.a, k);
    }
    std::vector<int> map(n, -1);
    std::vector<V3> v2;
    std::vector<std::array<int, 3>> t2;
    for (int i = 0; i < int(t.size()); ++i) {
        if (dead[i]) continue;
        std::array<int, 3> f{};
        for (int k = 0; k < 3; ++k) {
            int& m = map[t[i][k]];
            if (m < 0) m = int(v2.size()), v2.push_back(v[t[i][k]]);
            f[k] = m;
        }
        t2.push_back(f);
    }
    v.swap(v2);
    t.swap(t2);
    return std::sqrt(worst);
}

// ---------------------------------------------------------------- one mesh made solid
Solid Make(const Mesh& mesh) {
    V3 lo{1e9, 1e9, 1e9}, hi{-1e9, -1e9, -1e9};
    for (const auto& t : mesh.triangles)
        for (uint32_t i : t) {
            const Vec3 p = mesh.vertices[i];
            lo = {std::min<double>(lo.x, p.x), std::min<double>(lo.y, p.y), std::min<double>(lo.z, p.z)};
            hi = {std::max<double>(hi.x, p.x), std::max<double>(hi.y, p.y), std::max<double>(hi.z, p.z)};
        }
    const V3 size = hi - lo;
    const double longest = std::max({size.x, size.y, size.z});
    Require(longest > 0.004 && longest < 2.6, "size out of range");
    Grid g;
    g.h = longest > 0.5 ? 0.0015 : 0.001;
    const int pad = int(std::ceil(2 * kClose / g.h)) + 3;
    g.lo = {lo.x - pad * g.h, lo.y - pad * g.h, lo.z - pad * g.h};
    g.n[0] = int(std::ceil(size.x / g.h)) + 2 * pad;
    g.n[1] = int(std::ceil(size.y / g.h)) + 2 * pad;
    g.n[2] = int(std::ceil(size.z / g.h)) + 2 * pad;
    Require(g.Size() < 400ull * 1000 * 1000, "grid too large");
    std::vector<uint8_t> cell(g.Size(), 0);   // 1 touched, 2 outside
    for (const auto& t : mesh.triangles) {
        V3 p[3];
        for (int k = 0; k < 3; ++k) p[k] = {mesh.vertices[t[k]].x, mesh.vertices[t[k]].y, mesh.vertices[t[k]].z};
        int a[3], b[3];
        for (int k = 0; k < 3; ++k) {
            const double pmin = k == 0 ? std::min({p[0].x, p[1].x, p[2].x}) : k == 1 ? std::min({p[0].y, p[1].y, p[2].y}) : std::min({p[0].z, p[1].z, p[2].z});
            const double pmax = k == 0 ? std::max({p[0].x, p[1].x, p[2].x}) : k == 1 ? std::max({p[0].y, p[1].y, p[2].y}) : std::max({p[0].z, p[1].z, p[2].z});
            const double l = k == 0 ? g.lo.x : k == 1 ? g.lo.y : g.lo.z;
            a[k] = std::clamp(int(std::floor((pmin - l) / g.h)), 0, g.n[k] - 1);
            b[k] = std::clamp(int(std::floor((pmax - l) / g.h)), 0, g.n[k] - 1);
        }
        for (int z = a[2]; z <= b[2]; ++z)
            for (int y = a[1]; y <= b[1]; ++y)
                for (int x = a[0]; x <= b[0]; ++x) {
                    uint8_t& c = cell[g.At(x, y, z)];
                    if (!c && Overlaps(g.Centre(x, y, z), 0.5 * g.h, p[0], p[1], p[2])) c = 1;
                }
    }
    std::vector<float> d;
    Distance(g, cell, 1, d);
    const float far2 = float((kClose / g.h) * (kClose / g.h));
    std::vector<uint8_t> reach(g.Size(), 0);
    std::vector<size_t> stack;
    auto seed = [&](int x, int y, int z) {
        const size_t i = g.At(x, y, z);
        if (!reach[i] && d[i] > far2) reach[i] = 1, stack.push_back(i);
    };
    for (int z = 0; z < g.n[2]; ++z)
        for (int y = 0; y < g.n[1]; ++y)
            for (int x = 0; x < g.n[0]; ++x)
                if (!x || !y || !z || x == g.n[0] - 1 || y == g.n[1] - 1 || z == g.n[2] - 1) seed(x, y, z);
    while (!stack.empty()) {
        const size_t i = stack.back();
        stack.pop_back();
        const int x = int(i % g.n[0]), y = int(i / g.n[0] % g.n[1]), z = int(i / g.n[0] / g.n[1]);
        if (x) seed(x - 1, y, z);
        if (y) seed(x, y - 1, z);
        if (z) seed(x, y, z - 1);
        if (x + 1 < g.n[0]) seed(x + 1, y, z);
        if (y + 1 < g.n[1]) seed(x, y + 1, z);
        if (z + 1 < g.n[2]) seed(x, y, z + 1);
    }
    Distance(g, reach, 1, d);
    // the outside: within kClose of what was reached, and not touched by a triangle
    const float back2 = float((kClose / g.h + 0.5) * (kClose / g.h + 0.5));
    std::vector<uint8_t> solid(g.Size());
    for (size_t i = 0; i < solid.size(); ++i) solid[i] = cell[i] == 1 || d[i] > back2;
    std::vector<float> in;
    Distance(g, solid, 1, d);    // outside: to the solid
    Distance(g, solid, 0, in);   // inside: to the outside
    for (size_t i = 0; i < d.size(); ++i) d[i] = solid[i] ? -(std::sqrt(in[i]) - 0.5f) : std::sqrt(d[i]) - 0.5f;
    std::vector<float>().swap(in);
    Solid s;
    s.h = g.h;
    // the mass
    double m = 0, mx = 0, my = 0, mz = 0;
    for (int z = 0; z < g.n[2]; ++z)
        for (int y = 0; y < g.n[1]; ++y)
            for (int x = 0; x < g.n[0]; ++x)
                if (solid[g.At(x, y, z)]) {
                    const V3 c = g.Centre(x, y, z);
                    m += 1, mx += c.x, my += c.y, mz += c.z;
                }
    Require(m > 8, "nothing solid");
    s.com = {mx / m, my / m, mz / m};
    s.volume = m * g.h * g.h * g.h;
    for (int z = 0; z < g.n[2]; ++z)
        for (int y = 0; y < g.n[1]; ++y)
            for (int x = 0; x < g.n[0]; ++x)
                if (solid[g.At(x, y, z)]) {
                    const V3 r = g.Centre(x, y, z) - s.com;
                    s.inertia[0] += r.y * r.y + r.z * r.z;
                    s.inertia[1] += r.x * r.x + r.z * r.z;
                    s.inertia[2] += r.x * r.x + r.y * r.y;
                    s.inertia[3] -= r.x * r.y;
                    s.inertia[4] -= r.x * r.z;
                    s.inertia[5] -= r.y * r.z;
                }
    for (double& k : s.inertia) k /= m;
    // surface nets: a vertex in each cube of eight centres the surface passes through, at its edges' mean crossing
    std::unordered_map<size_t, int> made;
    auto vertex = [&](int x, int y, int z) -> int {
        const size_t key = g.At(x, y, z);
        auto [it, fresh] = made.emplace(key, int(s.v.size()));
        if (!fresh) return it->second;
        double f[8];
        for (int k = 0; k < 8; ++k) f[k] = d[g.At(x + (k & 1), y + (k >> 1 & 1), z + (k >> 2 & 1))] - kIso;
        V3 sum;
        int n = 0;
        for (int k = 0; k < 8; ++k)
            for (int b = 1; b < 8; b <<= 1) {
                const int o = k | b;
                if (o == k || (f[k] < 0) == (f[o] < 0)) continue;
                const double u = f[k] / (f[k] - f[o]);
                V3 p{double(k & 1), double(k >> 1 & 1), double(k >> 2 & 1)};
                if (b == 1) p.x += u;
                else if (b == 2) p.y += u;
                else p.z += u;
                sum = sum + p;
                ++n;
            }
        const V3 c = g.Centre(x, y, z);
        s.v.push_back(c + sum * (g.h / std::max(n, 1)));
        return it->second;
    };
    for (int z = 1; z + 1 < g.n[2]; ++z)
        for (int y = 1; y + 1 < g.n[1]; ++y)
            for (int x = 1; x + 1 < g.n[0]; ++x) {
                const bool a = d[g.At(x, y, z)] < kIso;
                const bool bs[3] = {d[g.At(x + 1, y, z)] < kIso, d[g.At(x, y + 1, z)] < kIso, d[g.At(x, y, z + 1)] < kIso};
                for (int k = 0; k < 3; ++k) {
                    if (a == bs[k]) continue;
                    int q[4];
                    if (k == 0) q[0] = vertex(x, y - 1, z - 1), q[1] = vertex(x, y, z - 1), q[2] = vertex(x, y, z), q[3] = vertex(x, y - 1, z);
                    else if (k == 1) q[0] = vertex(x - 1, y, z - 1), q[1] = vertex(x - 1, y, z), q[2] = vertex(x, y, z), q[3] = vertex(x, y, z - 1);
                    else q[0] = vertex(x - 1, y - 1, z), q[1] = vertex(x, y - 1, z), q[2] = vertex(x, y, z), q[3] = vertex(x - 1, y, z);
                    if (!a) std::swap(q[1], q[3]);
                    s.t.push_back({q[0], q[1], q[2]});
                    s.t.push_back({q[0], q[2], q[3]});
                }
            }
    Require(s.t.size() >= 12, "no surface");
    // shells the size of a screw's head and the bubbles inside the solid: only the parts with a volume of their own
    {
        std::vector<int> up(s.v.size());
        for (size_t i = 0; i < up.size(); ++i) up[i] = int(i);
        auto root = [&](int i) {
            while (up[i] != i) i = up[i] = up[up[i]];
            return i;
        };
        for (const auto& f : s.t) {
            up[root(f[0])] = root(f[1]);
            up[root(f[1])] = root(f[2]);
        }
        std::unordered_map<int, double> vol;
        for (const auto& f : s.t) vol[root(f[0])] += Dot(s.v[f[0]], Cross(s.v[f[1]], s.v[f[2]])) / 6;
        std::vector<std::array<int, 3>> kept;
        for (const auto& f : s.t)
            if (vol[root(f[0])] > 2e-9) kept.push_back(f);
        s.t.swap(kept);
        Require(s.t.size() >= 12, "no body");
    }
    s.raw = int(s.t.size());
    s.error = Simplify(s.v, s.t, kError, kMostTriangles);
    return s;
}

uint64_t Hash(const std::string& path) {
    uint64_t h = 0xcbf29ce484222325ull;
    for (char c : path) h = (h ^ uint8_t(c)) * 0x100000001b3ull;
    return h;
}
template <class T>
void Put(std::vector<uint8_t>& out, T v) {
    const auto* p = reinterpret_cast<const uint8_t*>(&v);
    out.insert(out.end(), p, p + sizeof(T));
}
std::vector<uint8_t> Record(const Solid& s) {
    Require(s.v.size() < 65536 && s.t.size() < 65536, "too many triangles");
    V3 lo{1e9, 1e9, 1e9}, hi{-1e9, -1e9, -1e9};
    for (const V3& p : s.v) {
        lo = {std::min(lo.x, p.x), std::min(lo.y, p.y), std::min(lo.z, p.z)};
        hi = {std::max(hi.x, p.x), std::max(hi.y, p.y), std::max(hi.z, p.z)};
    }
    const V3 step = (hi - lo) * (1.0 / 65535);
    std::vector<uint8_t> out;
    for (double k : {lo.x, lo.y, lo.z, step.x, step.y, step.z, s.volume, s.com.x, s.com.y, s.com.z}) Put(out, float(k));
    for (double k : s.inertia) Put(out, float(k));
    for (int x = -1; x <= 1; ++x)
        for (int y = -1; y <= 1; ++y)
            for (int z = -1; z <= 1; ++z) {
                if (!x && !y && !z) continue;
                const V3 dir{double(x), double(y), double(z)};
                const V3* best = &s.v[0];
                for (const V3& p : s.v)
                    if (Dot(p, dir) > Dot(*best, dir)) best = &p;
                Put(out, float(best->x)), Put(out, float(best->y)), Put(out, float(best->z));
            }
    Put(out, uint16_t(s.v.size())), Put(out, uint16_t(s.t.size()));
    auto q = [](double v, double l, double st) { return uint16_t(std::clamp(st > 0 ? std::round((v - l) / st) : 0.0, 0.0, 65535.0)); };
    for (const V3& p : s.v) Put(out, q(p.x, lo.x, step.x)), Put(out, q(p.y, lo.y, step.y)), Put(out, q(p.z, lo.z, step.z));
    for (const auto& f : s.t)
        for (int k : f) Put(out, uint16_t(k));
    return out;
}
}  // namespace

int main(int argc, char** argv) try {
    if (argc >= 11 && std::string(argv[1]) == "--strip-box") {
        // Strip connected mesh pieces whose AABB lies strictly inside [x0..x1, y0..y1, z0..z1] across ALL LOD chunks,
        // compacting each chunk's index buffer in-place (preserving all vertex/index offsets) and writing the patched
        // renderBuffer bytes to OUT_BUF. Optional argv[12]: minimum Z-extent in mm (e.g. to keep a thin follower).
        Oodle oodle(argv[2]);
        const Cr2w cooked(argv[3]);
        const std::string outBuf = argv[4];
        const double bLo[3] = {std::stod(argv[5]), std::stod(argv[6]), std::stod(argv[7])};
        const double bHi[3] = {std::stod(argv[8]), std::stod(argv[9]), std::stod(argv[10])};
        const double minZmm = argc >= 12 ? std::stod(argv[11]) : 0.0;
        const auto blob = cooked.Chunk("rendRenderMeshBlob");
        const auto& header = blob.at("header");
        Bytes buffer = cooked.Buffer(blob.at("renderBuffer").at("buffer").get<uint32_t>(), oodle);
        const auto& chunks = header.at("renderChunkInfos");
        Require(chunks.is_array() && !chunks.empty(), "no render chunks");
        const auto& scale = header.at("quantizationScale");
        const auto& offset = header.at("quantizationOffset");
        const std::array<float, 3> scales{scale.value("X", 0.f), scale.value("Y", 0.f), scale.value("Z", 0.f)};
        const std::array<float, 3> offsets{offset.value("X", 0.f), offset.value("Y", 0.f), offset.value("Z", 0.f)};
        const size_t ibBase = header.at("indexBufferOffset").get<uint32_t>();
        Json report = Json::array();
        size_t totalRemoved = 0;
        for (size_t ci = 0; ci < chunks.size(); ++ci) {
            const auto& c = chunks[ci];
            const uint32_t count = c.value("numVertices", 0u), indexCount = c.value("numIndices", 0u);
            const unsigned lodMask = c.value("lodMask", 1u);
            if (!count || !indexCount) {
                report.push_back({{"index", ci}, {"lodMask", lodMask}, {"oldIndices", indexCount}, {"newIndices", indexCount}, {"removedTris", 0}});
                continue;
            }
            const auto& vertex = c.at("chunkVertices");
            const auto& layout = vertex.at("vertexLayout");
            unsigned stream = 0, positionOffset = 0;
            std::string type;
            std::array<unsigned, 8> running{};
            for (const auto& element : layout.at("elements")) {
                const auto packing = element.value("type", std::string("PT_Invalid"));
                if (packing == "PT_Invalid") break;
                const auto si = element.value("streamIndex", 0u);
                if (element.value("usage", std::string{}) == "PS_Position" && element.value("usageIndex", 0u) == 0) {
                    stream = si;
                    positionOffset = running[si];
                    type = packing;
                    break;
                }
                running[si] += PackingSize(packing);
            }
            Require(!type.empty(), "no position vertex element");
            const auto& strides = layout.at("slotStrides");
            const auto& starts = vertex.at("byteOffsets");
            const size_t stride = strides.at(stream).get<unsigned>();
            const size_t start = starts.at(stream).get<unsigned>() + positionOffset;
            std::vector<Vec3> verts(count);
            for (uint32_t i = 0; i < count; ++i) {
                const size_t at = start + size_t(i) * stride;
                std::array<float, 3> v{};
                for (size_t axis = 0; axis < 3; ++axis) {
                    if (type == "PT_Short4N") v[axis] = std::max(-1.f, float(Read<int16_t>(buffer, at + axis * 2)) / 32767.f) * scales[axis] + offsets[axis];
                    else if (type == "PT_Float3" || type == "PT_Float4") v[axis] = Read<float>(buffer, at + axis * 4);
                    else if (type == "PT_Float16_4") v[axis] = Half(Read<uint16_t>(buffer, at + axis * 2));
                    else throw std::runtime_error("unsupported position encoding " + type);
                }
                verts[i] = {v[0], v[1], v[2]};
            }
            const auto& indices = c.at("chunkIndices");
            const auto encoding = indices.value("pe", std::string("IBCT_IndexUShort"));
            const size_t width = encoding == "IBCT_IndexUShort" ? 2 : encoding == "IBCT_IndexUInt" ? 4 : 0;
            Require(width != 0, "unsupported index format");
            const size_t indexStart = ibBase + indices.value("teOffset", 0u);
            Require(indexCount % 3 == 0, "non-triangle index buffer");
            const uint32_t triCount = indexCount / 3;
            std::vector<std::array<uint32_t, 3>> tris(triCount);
            for (uint32_t t = 0; t < triCount; ++t) {
                for (unsigned k = 0; k < 3; ++k) {
                    const size_t at = indexStart + size_t(t * 3 + k) * width;
                    tris[t][k] = width == 2 ? Read<uint16_t>(buffer, at) : Read<uint32_t>(buffer, at);
                }
            }
            // Weld vertices at 0.05 mm and build connected components in this chunk
            std::map<std::array<long long, 3>, int> weld;
            std::vector<int> vid(count);
            for (uint32_t i = 0; i < count; ++i) {
                const auto& p = verts[i];
                const std::array<long long, 3> k{std::llround(p.x / 5e-5), std::llround(p.y / 5e-5), std::llround(p.z / 5e-5)};
                vid[i] = weld.emplace(k, int(weld.size())).first->second;
            }
            std::vector<int> up(weld.size());
            for (size_t i = 0; i < up.size(); ++i) up[i] = int(i);
            auto root = [&](int a) {
                while (up[a] != a) a = up[a] = up[up[a]];
                return a;
            };
            for (const auto& tr : tris) {
                if (tr[0] == tr[1] || tr[1] == tr[2] || tr[0] == tr[2]) continue;
                const int a = root(vid[tr[0]]), b = root(vid[tr[1]]), cc = root(vid[tr[2]]);
                up[b] = a;
                up[root(cc)] = a;
            }
            struct PieceBox { double lo[3]{1e9, 1e9, 1e9}, hi[3]{-1e9, -1e9, -1e9}; };
            std::unordered_map<int, PieceBox> boxes;
            for (const auto& tr : tris) {
                if (tr[0] == tr[1] || tr[1] == tr[2] || tr[0] == tr[2]) continue;
                auto& pb = boxes[root(vid[tr[0]])];
                for (uint32_t idx : tr) {
                    const double v[3]{verts[idx].x, verts[idx].y, verts[idx].z};
                    for (int a = 0; a < 3; ++a) pb.lo[a] = std::min(pb.lo[a], v[a]), pb.hi[a] = std::max(pb.hi[a], v[a]);
                }
            }
            std::unordered_map<int, bool> stripPiece;
            for (const auto& [r, pb] : boxes) {
                const bool inside = pb.lo[0] >= bLo[0] && pb.hi[0] <= bHi[0] &&
                                    pb.lo[1] >= bLo[1] && pb.hi[1] <= bHi[1] &&
                                    pb.lo[2] >= bLo[2] && pb.hi[2] <= bHi[2];
                const double zmm = 1000.0 * (pb.hi[2] - pb.lo[2]);
                stripPiece[r] = inside && zmm >= minZmm;
            }
            std::vector<std::array<uint32_t, 3>> kept;
            kept.reserve(triCount);
            size_t removed = 0;
            for (const auto& tr : tris) {
                bool drop = false;
                if (tr[0] != tr[1] && tr[1] != tr[2] && tr[0] != tr[2]) {
                    drop = stripPiece[root(vid[tr[0]])];
                }
                if (drop) ++removed;
                else kept.push_back(tr);
            }
            // Write compacted index buffer in-place and zero-pad the unused tail so all subsequent offsets stay valid.
            // If every triangle in a dedicated sub-chunk (e.g. a rounds-only material chunk) was stripped, emit a single
            // degenerate (0,0,0) triangle so numIndices stays >= 3 while rendering zero pixels.
            const bool wipedChunk = kept.empty() && indexCount >= 3;
            const uint32_t newIndices = wipedChunk ? 3u : uint32_t(kept.size() * 3);
            for (size_t t = 0; t < kept.size(); ++t) {
                for (unsigned k = 0; k < 3; ++k) {
                    const size_t at = indexStart + (t * 3 + k) * width;
                    if (width == 2) {
                        const uint16_t v = uint16_t(kept[t][k]);
                        std::memcpy(buffer.data() + at, &v, 2);
                    } else {
                        const uint32_t v = kept[t][k];
                        std::memcpy(buffer.data() + at, &v, 4);
                    }
                }
            }
            if (wipedChunk) {
                std::memset(buffer.data() + indexStart, 0, size_t(indexCount) * width);
            } else if (newIndices < indexCount) {
                std::memset(buffer.data() + indexStart + size_t(newIndices) * width, 0, size_t(indexCount - newIndices) * width);
            }
            totalRemoved += removed;
            report.push_back({{"index", ci}, {"lodMask", lodMask}, {"oldIndices", indexCount}, {"newIndices", newIndices}, {"removedTris", removed}, {"wipedChunk", wipedChunk}});
        }
        std::ofstream o(outBuf, std::ios::binary);
        o.write(reinterpret_cast<const char*>(buffer.data()), std::streamsize(buffer.size()));
        Require(bool(o), "cannot write stripped renderBuffer");
        Json out = {{"totalRemoved", totalRemoved}, {"bufferSize", buffer.size()}, {"chunks", report}};
        std::printf("%s\n", out.dump().c_str());
        return 0;
    }
    if (argc == 4 && std::string(argv[1]) == "--parts") {
        // the mesh's connected pieces (its vertices welded at 0.05 mm, as the render buffer splits them at seams): the
        // triangles, the bounds and the size of each -- a magazine's modelled top round is a piece of its own
        Oodle oodle(argv[2]);
        const Mesh m = DecodeMesh(Cr2w(argv[3]), oodle);
        std::map<std::array<long long, 3>, int> weld;
        std::vector<int> id(m.vertices.size());
        for (size_t i = 0; i < m.vertices.size(); ++i) {
            const auto& p = m.vertices[i];
            const std::array<long long, 3> k{std::llround(p.x / 5e-5), std::llround(p.y / 5e-5), std::llround(p.z / 5e-5)};
            id[i] = weld.emplace(k, int(weld.size())).first->second;
        }
        std::vector<int> up(weld.size());
        for (size_t i = 0; i < up.size(); ++i) up[i] = int(i);
        auto root = [&](int a) {
            while (up[a] != a) a = up[a] = up[up[a]];
            return a;
        };
        for (const auto& t : m.triangles) {
            const int a = root(id[t[0]]), b = root(id[t[1]]), c = root(id[t[2]]);
            up[b] = a;
            up[root(c)] = a;
        }
        struct Piece { int tris = 0; double lo[3]{1e9, 1e9, 1e9}, hi[3]{-1e9, -1e9, -1e9}; };
        std::map<int, Piece> pieces;
        for (const auto& t : m.triangles) {
            Piece& pc = pieces[root(id[t[0]])];
            ++pc.tris;
            for (int k : t) {
                const auto& p = m.vertices[k];
                const double v[3]{p.x, p.y, p.z};
                for (int a = 0; a < 3; ++a) pc.lo[a] = std::min(pc.lo[a], v[a]), pc.hi[a] = std::max(pc.hi[a], v[a]);
            }
        }
        std::printf("%zu vertices, %zu triangles, %zu pieces (lod %u, %u chunks)\n", m.vertices.size(), m.triangles.size(), pieces.size(), m.lod, m.chunks);
        for (const auto& [r, pc] : pieces)
            std::printf("  %5d tris  lo %.4f %.4f %.4f  hi %.4f %.4f %.4f  size %.1f x %.1f x %.1f mm\n", pc.tris, pc.lo[0], pc.lo[1], pc.lo[2], pc.hi[0], pc.hi[1], pc.hi[2],
                        1000 * (pc.hi[0] - pc.lo[0]), 1000 * (pc.hi[1] - pc.lo[1]), 1000 * (pc.hi[2] - pc.lo[2]));
        return 0;
    }
    if (argc == 5 && std::string(argv[1]) == "--obj") {
        Oodle oodle(argv[2]);
        const Solid s = Make(DecodeMesh(Cr2w(argv[3]), oodle));
        std::ofstream o(argv[4]);
        for (const V3& p : s.v) o << "v " << p.x << ' ' << p.y << ' ' << p.z << '\n';
        for (const auto& f : s.t) o << "f " << f[0] + 1 << ' ' << f[1] + 1 << ' ' << f[2] + 1 << '\n';
        std::printf("%d cells of surface -> %zu triangles, %zu vertices, %.2f mm mean error, %.1f cm3, com %.4f %.4f %.4f\n", s.raw / 2, s.t.size(), s.v.size(), 1000 * s.error,
                    1e6 * s.volume, s.com.x, s.com.y, s.com.z);
        return 0;
    }
    if (argc < 4) {
        std::fprintf(stderr, "usage: weapon_shapes OODLE_DLL LIST.txt OUT.bin [threads]\n       weapon_shapes --obj OODLE_DLL FILE.mesh OUT.obj\n");
        return 2;
    }
    Oodle oodle(argv[1]);
    std::ifstream list(argv[2]);
    Require(bool(list), "cannot open the list");
    std::vector<std::pair<std::string, std::string>> jobs;
    for (std::string line; std::getline(list, line);) {
        while (!line.empty() && (line.back() == '\r' || line.back() == ' ')) line.pop_back();
        const size_t bar = line.find('|');
        if (bar != std::string::npos) jobs.emplace_back(line.substr(0, bar), line.substr(bar + 1));
    }
    std::mutex lock;
    std::map<uint64_t, std::vector<uint8_t>> records;
    std::atomic<size_t> next{0};
    size_t failed = 0, triangles = 0;
    auto work = [&] {
        while (true) {
            const size_t i = next++;
            if (i >= jobs.size()) return;
            try {
                Mesh mesh;
                {
                    std::lock_guard<std::mutex> hold(lock);
                    mesh = DecodeMesh(Cr2w(jobs[i].first), oodle);
                }
                const Solid s = Make(mesh);
                auto r = Record(s);
                std::lock_guard<std::mutex> hold(lock);
                std::printf("%zu/%zu %s: %zu triangles, %.2f mm, %.1f cm3, %zu KB\n", i + 1, jobs.size(), jobs[i].second.c_str(), s.t.size(), 1000 * s.error, 1e6 * s.volume,
                            r.size() / 1024);
                std::fflush(stdout);
                triangles += s.t.size();
                records[Hash(jobs[i].second)] = std::move(r);
            } catch (const std::exception& e) {
                std::lock_guard<std::mutex> hold(lock);
                ++failed;
                std::printf("%zu/%zu %s: FAILED %s\n", i + 1, jobs.size(), jobs[i].second.c_str(), e.what());
            }
        }
    };
    std::vector<std::thread> pool;
    const int threads = argc > 4 ? std::max(1, std::atoi(argv[4])) : 6;
    for (int k = 0; k < threads; ++k) pool.emplace_back(work);
    for (auto& t : pool) t.join();
    std::vector<uint8_t> out = {'C', 'V', 'R', 'W'};
    Put(out, uint32_t(1));
    Put(out, uint32_t(records.size()));
    uint32_t at = uint32_t(12 + 16 * records.size());
    for (const auto& [h, r] : records) Put(out, h), Put(out, at), Put(out, uint32_t(r.size())), at += uint32_t(r.size());
    for (const auto& [h, r] : records) out.insert(out.end(), r.begin(), r.end());
    std::ofstream o(argv[3], std::ios::binary);
    o.write(reinterpret_cast<const char*>(out.data()), std::streamsize(out.size()));
    Require(bool(o), "cannot write the shapes");
    std::printf("%zu shapes, %zu failed, %zu triangles, %.1f MB\n", records.size(), failed, triangles, out.size() / 1048576.0);
    return 0;
} catch (const std::exception& e) {
    std::fprintf(stderr, "%s\n", e.what());
    return 1;
}
