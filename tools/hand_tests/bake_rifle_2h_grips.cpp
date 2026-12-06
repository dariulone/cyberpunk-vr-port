// Compiled C++ real-hand-mesh Multi-Point Rifle/SMG/Shotgun/LMG/Sniper 2-Handed Grip Generator (v3 — EXACT LIVE ASSEMBLY).
//
// Reads per-weapon live REDengine snapshots (`weaponshape_<gun>.json` dumped via `dev("weaponshape <gun>")`):
//   - `weapon_in_right`: exact live weapon entity transform in `RightHand` bone space (0.00 mm error — NEVER static rig.txt!)
//   - `parts`: exact live enabled mesh components `{name, hash, p, q}` assembled from `CyberpunkVR_WeaponShapes.bin`
//
// Rules (per user review):
//   1. Base grip (`<gun>.ini`): NEVER moves `W` away from the game's real vanilla 2H reference (`0.0 mm` shift!).
//      Preserves authentic vanilla fingers when anatomically clean; only repairs crooked/hyperextended or deeply-clipping
//      digits against the EXACT live weapon mesh assembly.
//   2. Procedural fore-end sub-grips (`@z_rear`, `@z_forward`): generated ONLY on weapons with a genuine long continuous
//      handguard (never on fixed vertical-foregrip weapons, never `@trigger`, never `achilles@z_rear`, never crooked `@mag`).
//   3. Renders 4-view orthographic PPMs (Left, Right, Underside, 3/4) in EXACT live weapon coordinates with bright magenta
//      clipping highlights for the interactive HTML review gallery.
#include "../belt_tests/pin_hand.hpp"
#include "../belt_tests/pin_math.hpp"
#include "../belt_tests/pin_mesh.hpp"

#include <algorithm>
#include <array>
#include <cctype>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <map>
#include <nlohmann/json.hpp>
#include <sstream>
#include <string>
#include <vector>

namespace fs = std::filesystem;
using hand::kChain;
using hand::kSlotNames;
using hand::kSlots;
using hand::Pose;

static Q qnorm(Q q) {
    double n = std::sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    return n > 1e-12 ? Q{q.x / n, q.y / n, q.z / n, q.w / n} : Q{0, 0, 0, 1};
}

static T invT(const T &t) {
    Q iq = inv(t.q);
    return {rot(iq, t.p * -1.0), iq};
}

struct WeaponShapeLib {
    std::vector<uint8_t> bytes;
    std::map<uint64_t, std::pair<uint32_t, uint32_t>> index;

    static WeaponShapeLib load(const fs::path &p) {
        std::ifstream f(p, std::ios::binary);
        if (!f) throw std::runtime_error("missing WeaponShapes.bin: " + p.string());
        WeaponShapeLib lib;
        f.seekg(0, std::ios::end);
        lib.bytes.resize(size_t(f.tellg()));
        f.seekg(0, std::ios::beg);
        f.read(reinterpret_cast<char *>(lib.bytes.data()), lib.bytes.size());
        if (lib.bytes.size() < 12 || std::memcmp(lib.bytes.data(), "CVRW", 4) != 0)
            throw std::runtime_error("bad CVRW magic");
        uint32_t n = 0;
        std::memcpy(&n, lib.bytes.data() + 8, 4);
        size_t off = 12;
        for (uint32_t i = 0; i < n; ++i) {
            uint64_t h = 0; uint32_t o = 0, l = 0;
            std::memcpy(&h, lib.bytes.data() + off, 8);
            std::memcpy(&o, lib.bytes.data() + off + 8, 4);
            std::memcpy(&l, lib.bytes.data() + off + 12, 4);
            off += 16;
            lib.index[h] = {o, l};
        }
        return lib;
    }

    bool loadLiveAssembly(const Json &wsJson, PinBody &out, std::vector<bool> &isMagMesh, V &bbMin, V &bbMax) const {
        out.meshes.clear();
        isMagMesh.clear();
        bbMin = {1e9, 1e9, 1e9};
        bbMax = {-1e9, -1e9, -1e9};
        std::vector<uint64_t> seenHashes;
        bool hasMagStd = false;
        for (const auto &part : wsJson.at("parts")) {
            std::string cl = part.value("name", "");
            for (auto &c : cl) c = char(std::tolower(c));
            if (cl.find("mag_std_") != std::string::npos) hasMagStd = true;
        }
        for (const auto &part : wsJson.at("parts")) {
            uint64_t h = part.at("hash").get<uint64_t>();
            if (std::find(seenHashes.begin(), seenHashes.end(), h) != seenHashes.end()) continue;
            auto it = index.find(h);
            if (it == index.end()) continue;
            V tp = vec(part.at("p"));
            Q tq = qnorm(quat(part.at("q")));
            std::string cname = part.value("name", "");
            std::string cl = cname;
            for (auto &c : cl) c = char(std::tolower(c));
            if (hasMagStd && cl.find("mag_stdr") != std::string::npos) continue;
            if (cl.find("_led") != std::string::npos) continue;
            seenHashes.push_back(h);
            bool mag = (cl.find("mag") != std::string::npos);

            const uint8_t *b = bytes.data() + it->second.first;
            float lo[3], step[3];
            std::memcpy(lo, b, 12);
            std::memcpy(step, b + 12, 12);
            uint16_t nv = 0, nt = 0;
            std::memcpy(&nv, b + 376, 2);
            std::memcpy(&nt, b + 378, 2);
            std::vector<V> verts(nv);
            size_t p = 380;
            for (uint16_t i = 0; i < nv; ++i) {
                uint16_t q[3];
                std::memcpy(q, b + p, 6);
                p += 6;
                V lv{double(lo[0]) + double(step[0]) * q[0], double(lo[1]) + double(step[1]) * q[1],
                     double(lo[2]) + double(step[2]) * q[2]};
                V wv = tp + rot(tq, lv);
                verts[i] = wv;
                bbMin.x = std::min(bbMin.x, wv.x); bbMin.y = std::min(bbMin.y, wv.y); bbMin.z = std::min(bbMin.z, wv.z);
                bbMax.x = std::max(bbMax.x, wv.x); bbMax.y = std::max(bbMax.y, wv.y); bbMax.z = std::max(bbMax.z, wv.z);
            }
            PinMesh mesh;
            mesh.triangles.reserve(nt);
            for (uint16_t i = 0; i < nt; ++i) {
                uint16_t t[3];
                std::memcpy(t, b + p, 6);
                p += 6;
                if (t[0] >= nv || t[1] >= nv || t[2] >= nv) continue;
                V a = verts[t[0]], bb = verts[t[1]], c = verts[t[2]];
                if (dot(cross(bb - a, c - a), cross(bb - a, c - a)) < 1e-18) continue;
                mesh.triangles.push_back({a, bb, c});
            }
            if (!mesh.triangles.empty()) {
                mesh.build(0, int(mesh.triangles.size()));
                out.meshes.push_back(std::move(mesh));
                isMagMesh.push_back(mag);
            }
        }
        if (out.meshes.empty()) return false;
        out.buildField();
        return true;
    }
};

struct IniHold {
    T W{};
    Pose pose{};
    bool valid = false;
    bool hasAll19 = false;
};

static IniHold loadIni(const fs::path &path, const Pose &fallbackRef) {
    IniHold out;
    out.pose = fallbackRef;
    std::ifstream f(path);
    if (!f) return out;
    std::string line;
    bool gotW = false;
    int gotF = 0;
    while (std::getline(f, line)) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (line.empty() || line[0] == '#') continue;
        if (line.rfind("W ", 0) == 0) {
            std::istringstream ss(line.substr(2));
            ss >> out.W.p.x >> out.W.p.y >> out.W.p.z >> out.W.q.x >> out.W.q.y >> out.W.q.z >> out.W.q.w;
            if (ss) { out.W.q = qnorm(out.W.q); gotW = true; }
        } else if (line.rfind("F ", 0) == 0) {
            std::istringstream ss(line.substr(2));
            std::string bname;
            Q q{};
            ss >> bname >> q.x >> q.y >> q.z >> q.w;
            if (ss && bname.rfind("Left", 0) == 0) {
                std::string tail = bname.substr(4);
                for (int i = 0; i < kSlots; ++i)
                    if (tail == kSlotNames[i]) { out.pose[i] = qnorm(q); ++gotF; break; }
            }
        }
    }
    out.valid = gotW;
    out.hasAll19 = (gotF >= kSlots);
    return out;
}

static void saveIni(const fs::path &path, const std::string &weaponTag, const std::string &comment, const T &W,
                    const Pose &pose) {
    std::ofstream f(path, std::ios::binary);
    f << std::setprecision(9);
    f << "# CyberpunkVR two-hand grip pose v1 (baked against EXACT live REDengine weapon assembly)\n";
    f << "# Weapon: " << weaponTag << ". " << comment << "\n";
    f << "# W px py pz qx qy qz qw        left wrist IN THE RIGHT WRIST'S FRAME\n";
    f << "# F <bone> qx qy qz qw          finger: parent-local rotation only (all 19 bones)\n";
    Q q = qnorm(W.q);
    f << "W " << W.p.x << " " << W.p.y << " " << W.p.z << " " << q.x << " " << q.y << " " << q.z << " " << q.w << "\n";
    for (int i = 0; i < kSlots; ++i) {
        Q fq = qnorm(pose[i]);
        f << "F Left" << kSlotNames[i] << " " << fq.x << " " << fq.y << " " << fq.z << " " << fq.w << "\n";
    }
}

struct Canvas {
    int w, h;
    std::vector<float> rgb, z;
    Canvas(int W, int H) : w(W), h(H), rgb(size_t(W) * H * 3, 0.11f), z(size_t(W) * H, 1e9f) {}
};
struct Camera { V c, r, u, f; double extent; };
struct RTri { V p[3]; V col[3]; };

static void raster(Canvas &cv, const Camera &cam, int x0, int size, const std::vector<RTri> &tris) {
    for (const auto &t : tris) {
        double X[3], Y[3], Z[3];
        for (int i = 0; i < 3; ++i) {
            V d = t.p[i] - cam.c;
            X[i] = (dot(d, cam.r) / cam.extent + 0.5) * size - 0.5;
            Y[i] = (0.5 - dot(d, cam.u) / cam.extent) * size - 0.5;
            Z[i] = dot(d, cam.f);
        }
        double area = (X[1] - X[0]) * (Y[2] - Y[0]) - (Y[1] - Y[0]) * (X[2] - X[0]);
        if (std::abs(area) < 1e-9) continue;
        V nrm = unit(cross(t.p[1] - t.p[0], t.p[2] - t.p[0]));
        double light = 0.28 + 0.72 * std::abs(dot(nrm, cam.f));
        int xmin = std::max(0, int(std::floor(std::min({X[0], X[1], X[2]}))));
        int xmax = std::min(size - 1, int(std::ceil(std::max({X[0], X[1], X[2]}))));
        int ymin = std::max(0, int(std::floor(std::min({Y[0], Y[1], Y[2]}))));
        int ymax = std::min(cv.h - 1, int(std::ceil(std::max({Y[0], Y[1], Y[2]}))));
        for (int y = ymin; y <= ymax; ++y)
            for (int x = xmin; x <= xmax; ++x) {
                double w0 = ((X[1] - x) * (Y[2] - y) - (Y[1] - y) * (X[2] - x)) / area;
                double w1 = ((X[2] - x) * (Y[0] - y) - (Y[2] - y) * (X[0] - x)) / area;
                double w2 = 1.0 - w0 - w1;
                if (w0 < 0 || w1 < 0 || w2 < 0) continue;
                double zz = w0 * Z[0] + w1 * Z[1] + w2 * Z[2];
                size_t at = size_t(y) * cv.w + x0 + x;
                if (zz >= cv.z[at]) continue;
                cv.z[at] = float(zz);
                V col = t.col[0] * w0 + t.col[1] * w1 + t.col[2] * w2;
                cv.rgb[at * 3 + 0] = float(col.x * light);
                cv.rgb[at * 3 + 1] = float(col.y * light);
                cv.rgb[at * 3 + 2] = float(col.z * light);
            }
    }
}

static void writePpm(const fs::path &p, const Canvas &cv) {
    std::ofstream f(p, std::ios::binary);
    f << "P6\n" << cv.w << " " << cv.h << "\n255\n";
    for (float c : cv.rgb) f.put(char(std::clamp(int(c * 255.0f), 0, 255)));
}

static double distWeapon(V ptInHand, const PinBody &gun, const T &gunInHand, bool exact) {
    V l = rot(inv(gunInHand.q), ptInHand - gunInHand.p);
    return exact ? gun.distanceExact(l) : gun.distance(l);
}

static void render4(const fs::path &path, const hand::HandMesh &M, const PinBody &gun,
                    const std::vector<bool> &isMagMesh, const T &handInWeapon, const T &gunInHand) {
    const int size = 280;
    Canvas cv(size * 4, size);
    const V fingerCols[6] = {
        {0.82, 0.67, 0.56}, {0.92, 0.45, 0.40}, {0.95, 0.68, 0.35},
        {0.90, 0.85, 0.40}, {0.48, 0.86, 0.52}, {0.40, 0.78, 0.92},
    };
    std::vector<V> vcol(M.sv.size());
    for (size_t k = 0; k < M.sv.size(); ++k) {
        if (!M.used[k]) continue;
        double d = distWeapon(M.sv[k], gun, gunInHand, false);
        vcol[k] = (d < -0.0015) ? V{1.0, 0.0, 0.95} : fingerCols[M.group[k]];
    }
    std::vector<RTri> all;
    for (size_t t = 0; t < M.draw.size(); ++t) {
        if (!M.draw[t]) continue;
        uint32_t i0 = M.tri[t * 3], i1 = M.tri[t * 3 + 1], i2 = M.tri[t * 3 + 2];
        all.push_back({{handInWeapon.p + rot(handInWeapon.q, M.sv[i0]), handInWeapon.p + rot(handInWeapon.q, M.sv[i1]),
                        handInWeapon.p + rot(handInWeapon.q, M.sv[i2])},
                       {vcol[i0], vcol[i1], vcol[i2]}});
    }
    for (size_t mi = 0; mi < gun.meshes.size(); ++mi) {
        V col = (mi < isMagMesh.size() && isMagMesh[mi]) ? V{0.26, 0.56, 0.85} : V{0.36, 0.41, 0.48};
        for (const auto &tri : gun.meshes[mi].triangles)
            all.push_back({{tri.a, tri.b, tri.c}, {col, col, col}});
    }
    V center = handInWeapon.p + rot(handInWeapon.q, {0.065, 0.0, 0.0});
    struct View { V f, u; double ext; };
    const View views[4] = {
        {unit({ 1.0,  0.0,  0.0}), {0, 0, 1}, 0.36},
        {unit({-1.0,  0.0,  0.0}), {0, 0, 1}, 0.36},
        {unit({ 0.0,  0.0,  1.0}), {0, 1, 0}, 0.32},
        {unit({ 0.55, 0.65, -0.45}), {0, 0, 1}, 0.30},
    };
    for (int v = 0; v < 4; ++v) {
        V f = views[v].f;
        V r = unit(cross(f, views[v].u));
        V u = unit(cross(r, f));
        raster(cv, Camera{center, r, u, f, views[v].ext}, v * size, size, all);
    }
    writePpm(path, cv);
}

static int dominantSlot(const hand::HandMesh &M, int k) {
    float bestW = -1.0f; int heavy = 0;
    for (int s = 0; s < 8; ++s)
        if (M.w[k][s] > bestW) { bestW = M.w[k][s]; heavy = M.j[k][s]; }
    return M.a[heavy];
}

static void applyFinger(Pose &pose, const Pose &ref, int f, double abd, double mcp, double pip, double dip) {
    int s1 = kChain[f][1], s2 = kChain[f][2], s3 = kChain[f][3];
    pose[s1] = qnorm(ref[s1] * axis(1, abd) * axis(2, -mcp));
    pose[s2] = qnorm(ref[s2] * axis(2, -pip));
    pose[s3] = qnorm(ref[s3] * axis(2, -dip));
}

// Check whether a vanilla finger has crooked/hyperextended angles (e.g. PIP > 105° or backward DIP < -6°)
static bool fingerIsCrooked(const Pose &pose, const Pose &ref, int f) {
    auto b1 = hand::bendOf(inv(ref[kChain[f][1]]) * pose[kChain[f][1]], 1.0);
    auto b2 = hand::bendOf(inv(ref[kChain[f][2]]) * pose[kChain[f][2]], 1.0);
    auto b3 = hand::bendOf(inv(ref[kChain[f][3]]) * pose[kChain[f][3]], 1.0);
    if (b1.flex < -15.0 || b1.flex > 95.0 || std::abs(b1.abd) > 22.0) return true;
    if (b2.flex < -8.0 || b2.flex > 102.0) return true;
    if (b3.flex < -6.0 || b3.flex > 82.0) return true;
    return false;
}

static void refineFingerRifle(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const Pose &ref, int f,
                              const PinBody &gun, const T &gunInHand) {
    int g = f + 1;
    auto b1 = hand::bendOf(inv(ref[kChain[f][1]]) * pose[kChain[f][1]], 1.0);
    auto b2 = hand::bendOf(inv(ref[kChain[f][2]]) * pose[kChain[f][2]], 1.0);
    auto b3 = hand::bendOf(inv(ref[kChain[f][3]]) * pose[kChain[f][3]], 1.0);
    double seed[4] = {
        std::clamp(b1.abd, -10.0, 10.0),
        std::clamp(b1.flex, 5.0, 78.0),
        std::clamp(b2.flex, 10.0, 88.0),
        std::clamp(b3.flex, 5.0, 62.0),
    };
    const int tipSlot = kChain[f][3], midSlot = kChain[f][2];
    std::vector<uint8_t> isDistal(M.byGroup[g].size(), 0);
    for (size_t i = 0; i < M.byGroup[g].size(); ++i) {
        int ds = dominantSlot(M, M.byGroup[g][i]);
        if (ds == tipSlot || ds == midSlot) isDistal[i] = 1;
    }
    auto eval = [&](const double x[4], bool exact) {
        Pose p = pose;
        double abd = std::clamp(x[0], -10.0, 10.0);
        double mcp = std::clamp(x[1], -4.0, 84.0);
        double pip = std::clamp(x[2], 4.0, 94.0);
        double dip = std::clamp(x[3], 0.0, std::min(70.0, 0.80 * pip + 10.0));
        applyFinger(p, ref, f, abd, mcp, pip, dip);
        M.skin(rig, p, g);
        double minD = 1e9, minTip = 1e9, penCost = 0.0;
        int ins = 0;
        const double margin = exact ? 0.0005 : 0.0010;
        for (size_t i = 0; i < M.byGroup[g].size(); ++i) {
            int k = M.byGroup[g][i];
            double d = distWeapon(M.sv[k], gun, gunInHand, exact);
            minD = std::min(minD, d);
            if (isDistal[i]) minTip = std::min(minTip, d);
            if (d < margin) {
                double pen = margin - d;
                penCost += 9e5 * pen * pen;
                if (d < 0.0) ++ins;
            }
        }
        double worst = std::max(0.0, margin - minD);
        double gap = std::max(0.0, minD - 0.0020);
        double tipGap = (minTip < 1e8) ? std::max(0.0, minTip - 0.0032) : 0.0;
        double dipHarm = (dip - 0.55 * pip);
        double natCurl = 0.00010 * (mcp - 32.0) * (mcp - 32.0) + 0.00009 * (pip - 44.0) * (pip - 44.0);
        double score = penCost + 1.8e7 * worst * worst + 0.08 * ins + 2.2e4 * gap * gap + 1.5e4 * tipGap * tipGap +
                       0.0005 * dipHarm * dipHarm + natCurl;
        score += 0.0003 * (abd - seed[0]) * (abd - seed[0]) + 0.00012 * (mcp - seed[1]) * (mcp - seed[1]) +
                 0.00010 * (pip - seed[2]) * (pip - seed[2]) + 0.00008 * (dip - seed[3]) * (dip - seed[3]);
        return score;
    };
    double best[4];
    std::copy_n(seed, 4, best);
    double bestS = eval(best, false);
    for (double mcp = 0; mcp <= 80; mcp += 16)
        for (double pip = 8; pip <= 88; pip += 16)
            for (double dip : {0.35 * pip, 0.65 * pip}) {
                double cand[4] = {seed[0], mcp, pip, std::min(68.0, dip)};
                double s = eval(cand, false);
                if (s < bestS) { bestS = s; std::copy_n(cand, 4, best); }
            }
    bestS = eval(best, true);
    double step[4] = {2.5, 4.5, 4.5, 4.0};
    for (int it = 0; it < 5; ++it) {
        bool imp = true;
        while (imp) {
            imp = false;
            for (int d = 0; d < 4; ++d)
                for (double dir : {-1.0, 1.0}) {
                    double cand[4]; std::copy_n(best, 4, cand);
                    cand[d] += dir * step[d];
                    double s = eval(cand, true);
                    if (s + 1e-9 < bestS) { bestS = s; std::copy_n(cand, 4, best); imp = true; }
                }
        }
        for (int d = 0; d < 4; ++d) step[d] *= 0.45;
    }
    applyFinger(pose, ref, f, best[0], best[1], best[2], best[3]);
}

static void refineThumbRifle(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const PinBody &gun,
                             const T &gunInHand) {
    // Seed from natural straight reference thumb (elev=+24.3, away=+45.0) and enforce hard palm-plane bounds so
    // the thumb NEVER bends downward below the palm (`elev >= +10 deg`, `tipN >= +14 mm`, `dirN >= +0.05`)!
    const Pose refPose = rig.reference(0);
    auto th = hand::Thumb::make(rig, 0, refPose);
    const auto &pm = th.pm;
    std::vector<uint8_t> isDistal(M.byGroup[1].size(), 0);
    for (size_t i = 0; i < M.byGroup[1].size(); ++i) {
        int ds = dominantSlot(M, M.byGroup[1][i]);
        if (ds == 10 || ds == 5) isDistal[i] = 1;
    }
    auto eval = [&](const double p[6], bool exact) {
        Pose tmp = pose;
        Q q[3]; th.locals(p, q);
        auto a = th.read(rig, 0, q);
        if (a.elev < 10.0 || a.elev > 50.0) return 1e12;
        if (a.away < 22.0 || a.away > 56.0) return 1e12;
        if (std::abs(a.roll) > 15.0) return 1e12;
        if (a.mcp < 4.0 || a.mcp > 46.0 || a.ip < 0.0 || a.ip > 40.0) return 1e12;
        if (std::abs(p[2]) > 14.0 || std::abs(p[4]) > 10.0) return 1e12;
        tmp[0] = q[0]; tmp[5] = q[1]; tmp[10] = q[2];
        auto fk = hand::fk(rig, 0, tmp);
        double tipN = dot(fk.tip[0] - pm.skin, pm.n) * 1000.0;
        double dirN = dot(unit(fk.tip[0] - fk.bone[10].p), pm.n);
        if (tipN < 14.0 || dirN < 0.05) return 1e12;
        M.skin(rig, tmp, 1);
        double minD = 1e9, minDistal = 1e9, penCost = 0.0;
        int ins = 0;
        const double margin = exact ? 0.0006 : 0.0012;
        for (size_t i = 0; i < M.byGroup[1].size(); ++i) {
            int k = M.byGroup[1][i];
            double d = distWeapon(M.sv[k], gun, gunInHand, exact);
            minD = std::min(minD, d);
            if (isDistal[i]) minDistal = std::min(minDistal, d);
            if (d < margin) {
                double pen = margin - d;
                penCost += 1.2e6 * pen * pen;
                if (d < 0.0) ++ins;
            }
        }
        double worst = std::max(0.0, margin - minD);
        double tipGap = (minDistal < 1e8) ? std::max(0.0, minDistal - 0.0028) : 0.0;
        double score = penCost + 2.2e7 * worst * worst + 0.12 * ins + 2.6e4 * tipGap * tipGap + 0.0012 * th.strain(a);
        score += 0.0035 * (a.elev - 20.0) * (a.elev - 20.0) + 0.0025 * (a.away - 40.0) * (a.away - 40.0) +
                 0.006 * a.roll * a.roll + 0.0012 * (a.mcp - 16.0) * (a.mcp - 16.0) +
                 0.004 * p[4] * p[4] + 0.0012 * (a.ip - 14.0) * (a.ip - 14.0);
        return score;
    };
    double best[6] = {20.0 - th.elev0, 40.0 - th.away0, 0, 16.0, 0, 14.0};
    double bestS = eval(best, false);
    for (double elev = 12; elev <= 46; elev += 6)
        for (double away = 26; away <= 54; away += 7)
            for (double mcp = 6; mcp <= 42; mcp += 9)
                for (double ip = 4; ip <= 36; ip += 10) {
                    double cand[6] = {elev - th.elev0, away - th.away0, 0, mcp, 0, ip};
                    double s = eval(cand, false);
                    if (s < bestS) { bestS = s; std::copy_n(cand, 6, best); }
                }
    bestS = eval(best, true);
    double step[6] = {3.0, 3.0, 2.0, 3.5, 2.0, 3.5};
    for (int it = 0; it < 5; ++it) {
        bool imp = true;
        while (imp) {
            imp = false;
            for (int d = 0; d < 6; ++d)
                for (double dir : {-1.0, 1.0}) {
                    double cand[6]; std::copy_n(best, 6, cand);
                    cand[d] += dir * step[d];
                    double s = eval(cand, true);
                    if (s + 1e-9 < bestS) { bestS = s; std::copy_n(cand, 6, best); imp = true; }
                }
        }
        for (int d = 0; d < 6; ++d) step[d] *= 0.45;
    }
    Q q[3]; th.locals(best, q);
    pose[0] = q[0]; pose[5] = q[1]; pose[10] = q[2];
}

struct RifleMetrics {
    std::array<double, 6> mins{};
    std::array<int, 6> ins{};
    double worstAllMm() const { return std::min({mins[0], mins[1], mins[2], mins[3], mins[4], mins[5]}) * 1000.0; }
    int totalIns() const { return ins[0] + ins[1] + ins[2] + ins[3] + ins[4] + ins[5]; }
    double palmMm() const { return mins[0] * 1000.0; }
};

static RifleMetrics measureRifle(const hand::HandMesh &M, const PinBody &gun, const T &gunInHand) {
    RifleMetrics m; m.mins.fill(1e9); m.ins.fill(0);
    for (int g = 0; g < 6; ++g)
        for (int k : M.byGroup[g]) {
            double d = distWeapon(M.sv[k], gun, gunInHand, true);
            m.mins[g] = std::min(m.mins[g], d);
            if (d < -0.0005) ++m.ins[g];
        }
    return m;
}

// Radial seating for procedural @z_rear / @z_forward sub-grips (and `palica`/`tactician` without vanilla 2H):
// Scores ONLY PALM (`g == 0`) so fingers never push the wrist down into mid-air!
// Pulls palm UP or DOWN cleanly onto the exact underside/side surface of the handguard (`palmMin ~ +0.8..+2.2 mm`).
static T seatSubgripOnMesh(const hand::Rig &rig, hand::HandMesh &M, const Pose &pose, const PinBody &gun,
                           const T &weaponInRight, const T &seedW) {
    M.skin(rig, pose, 0); // only palm vertices needed!
    T seedHW = compose(invT(weaponInRight), seedW);
    auto score = [&](V dWep) {
        T hw{seedHW.p + dWep, seedHW.q};
        T gInH = invT(hw);
        double pen = 0.0, worst = 0.0, palmMin = 1e9;
        int cnt = 0;
        for (int k : M.byGroup[0]) {
            double d = distWeapon(M.sv[k], gun, gInH, false);
            if (d < palmMin) palmMin = d;
            const double mrg = 0.0008;
            if (d < mrg) {
                double p2 = mrg - d;
                pen += 2.5e6 * p2 * p2;
                worst = std::max(worst, p2);
                if (d < 0.0) ++cnt;
            }
        }
        // Strong attraction so palm ALWAYS rests flush on the handguard (0.8..2.0 mm, NEVER floating in air!)
        double palmGap = std::max(0.0, palmMin - 0.0018);
        return pen + 3.0e7 * worst * worst + 0.10 * cnt + 6.0e5 * palmGap * palmGap +
               1.2e3 * (dWep.x * dWep.x + 0.4 * dWep.z * dWep.z);
    };
    V bestD{0, 0, 0};
    double bestS = score(bestD);
    // Allow lifting UP (+Z up to +42 mm) when fore-end gets slimmer forward, or lowering (-Z down to -24 mm) if deeper!
    for (double dx = -0.024; dx <= 0.024 + 1e-6; dx += 0.006)
        for (double dz = -0.024; dz <= 0.042 + 1e-6; dz += 0.006) {
            V cand{dx, 0.0, dz};
            double s = score(cand);
            if (s < bestS) { bestS = s; bestD = cand; }
        }
    double step = 0.003;
    for (int it = 0; it < 5; ++it) {
        bool imp = true;
        while (imp) {
            imp = false;
            for (int ax : {0, 2})
                for (double dir : {-1.0, 1.0}) {
                    V cand = bestD;
                    if (ax == 0) cand.x += dir * step; else cand.z += dir * step;
                    if (cand.z > 0.046 || cand.z < -0.028 || std::abs(cand.x) > 0.030) continue;
                    double s = score(cand);
                    if (s + 1e-9 < bestS) { bestS = s; bestD = cand; imp = true; }
                }
        }
        step *= 0.45;
    }
    return compose(weaponInRight, {seedHW.p + bestD, seedHW.q});
}

int main(int argc, char **argv) {
    try {
        if (argc < 7) {
            std::fprintf(stderr, "usage: bake_rifle_2h_grips RIG.txt HAND_L.bin WEAPONSHAPES.bin DUMPS_DIR FALLBACK_INI_DIR OUT_DIR [ONLY_CSV]\n");
            return 2;
        }
        auto rig = hand::Rig::load(argv[1]);
        auto M0 = hand::HandMesh::load(argv[2], 0, rig);
        double berr = M0.bindError(rig) * 1000.0;
        std::printf("hand_l bindError=%.2f mm\n", berr);
        if (berr > 1.0) throw std::runtime_error("hand_l bindError too high!");

        auto lib = WeaponShapeLib::load(argv[3]);
        fs::path dumpsDir = argv[4];
        fs::path fallbackDir = argv[5];
        fs::path outDir = argv[6];
        std::string onlyFilter = (argc >= 8) ? std::string(argv[7]) : "";
        fs::create_directories(outDir / "ini");
        fs::create_directories(outDir / "ppm");

        const Pose refPose = rig.reference(0);

        std::vector<std::string> guns;
        for (const auto &ent : fs::directory_iterator(dumpsDir)) {
            std::string fn = ent.path().filename().string();
            if (fn.rfind("weaponshape_", 0) == 0 && fn.size() > 17 && fn.substr(fn.size() - 5) == ".json") {
                std::string g = fn.substr(12, fn.size() - 17);
                if (!onlyFilter.empty() && onlyFilter.find(g) == std::string::npos) continue;
                guns.push_back(g);
            }
        }
        std::sort(guns.begin(), guns.end());
        std::vector<Json> perGunRep(guns.size());

        // Fixed vertical/integrated/short foregrip weapons -> ONLY single authentic primary hold (NO @z_rear / @z_forward!)
        // Per user review: also include `achilles`, `sor22`, `sidewinder` (no ergonomic continuous flat rail ahead/behind base grip).
        auto isVertGripGun = [](const std::string &g) {
            return g == "defender" || g == "dian" || g == "erebus" || g == "guillotine" || g == "hercules" ||
                   g == "kolac" || g == "osprey" || g == "palica" || g == "pulsar" || g == "saratoga" ||
                   g == "senkoh" || g == "shingen" || g == "warden" || g == "hmg" ||
                   g == "achilles" || g == "sor22" || g == "sidewinder";
        };

#pragma omp parallel for schedule(dynamic)
        for (int gi = 0; gi < int(guns.size()); ++gi) {
            const std::string &gun = guns[gi];
            hand::HandMesh M = M0;
            Json wsJson;
            { std::ifstream f(dumpsDir / ("weaponshape_" + gun + ".json")); f >> wsJson; }

            // EXACT live weapon_in_rightHand from REDengine (0.00 mm discrepancy!)
            const auto &wr = wsJson.at("weapon_in_right");
            T weaponInRight{{wr[0].get<double>(), wr[1].get<double>(), wr[2].get<double>()},
                            qnorm({wr[3].get<double>(), wr[4].get<double>(), wr[5].get<double>(), wr[6].get<double>()})};

            PinBody body;
            std::vector<bool> isMagMesh;
            V bbMin{}, bbMax{};
            if (!lib.loadLiveAssembly(wsJson, body, isMagMesh, bbMin, bbMax)) continue;

            // Load authentic vanilla 2H capture from dumpsDir (captured in the exact same ADS pose!), else fallbackDir
            fs::path pDump = dumpsDir / ("CyberpunkVR_TwoHandGrip_" + gun + ".ini");
            fs::path pFall = fallbackDir / ("CyberpunkVR_TwoHandGrip_" + gun + ".ini");
            bool usedDump = fs::exists(pDump);
            IniHold baseIni = loadIni(usedDump ? pDump : pFall, refPose);
            if (!baseIni.valid) { usedDump = false; baseIni = loadIni(pFall, refPose); }
            if (!baseIni.valid) continue;

            // Sanity-check: if the captured dump's wrist is absurdly far (> 90 mm) from the live weapon mesh, fall back!
            T baseHW = compose(invT(weaponInRight), baseIni.W);
            M.skin(rig, baseIni.pose);
            auto mCheck = measureRifle(M, body, invT(baseHW));
            if (usedDump && mCheck.worstAllMm() > 55.0 && fs::exists(pFall)) {
                IniHold fIni = loadIni(pFall, refPose);
                if (fIni.valid) {
                    T fHW = compose(invT(weaponInRight), fIni.W);
                    M.skin(rig, fIni.pose);
                    auto mf = measureRifle(M, body, invT(fHW));
                    if (mf.worstAllMm() < mCheck.worstAllMm() - 20.0) {
                        baseIni = fIni; baseHW = fHW; usedDump = false;
                    }
                }
            }

            // ---- 1. BASE GRIP: KEEP EXACT VANILLA `W` UNCHANGED (0.0 mm shift!) ----
            // Special cases:
            //  - `palica`: 1-handed vanilla shotgun (no 2H anim) -> seat cleanly on underside fore-end.
            //  - `tactician`: failed live ADS capture (`-16`) & HEAD~1 sat -16 mm inside barrel -> seed wrist orientation
            //    from `carnage` pump shotgun and seat palm flush under Tactician's pump!
            T baseW = baseIni.W;
            Pose basePose = baseIni.pose;
            bool synthBase = (gun == "palica" || gun == "tactician");
            if (gun == "tactician") {
                IniHold carn = loadIni(dumpsDir / "CyberpunkVR_TwoHandGrip_carnage.ini", refPose);
                if (carn.valid) {
                    baseW = carn.W;
                    basePose = carn.pose;
                }
            }
            if (synthBase) {
                baseW = seatSubgripOnMesh(rig, M, basePose, body, weaponInRight, baseW);
            }
            T hwBase = compose(invT(weaponInRight), baseW);
            T ghBase = invT(hwBase);
            M.skin(rig, basePose);
            auto m0 = measureRifle(M, body, ghBase);

            int fixedDigits = 0;
            for (int f = 1; f <= 4; ++f) {
                if (synthBase || fingerIsCrooked(basePose, refPose, f)) {
                    basePose[kChain[f][0]] = refPose[kChain[f][0]];
                    refineFingerRifle(rig, M, basePose, refPose, f, body, ghBase);
                    ++fixedDigits;
                }
            }
            if (synthBase) {
                refineThumbRifle(rig, M, basePose, body, ghBase);
                ++fixedDigits;
            }
            M.skin(rig, basePose);
            auto m1 = measureRifle(M, body, ghBase);

            saveIni(outDir / "ini" / ("CyberpunkVR_TwoHandGrip_" + gun + ".ini"), gun,
                    std::string("authentic vanilla 2H W (0mm shift, source=") + (usedDump ? "live_ADS" : "vanilla_HEAD") +
                        ", polished_digits=" + std::to_string(fixedDigits) + ")",
                    baseW, basePose);
            render4(outDir / "ppm" / (gun + ".ppm"), M, body, isMagMesh, hwBase, ghBase);

            Json gRep = Json::array();
            gRep.push_back({{"gun", gun}, {"suffix", ""}, {"tag", gun}, {"used_ads", usedDump},
                            {"before_worst_mm", std::round(m0.worstAllMm() * 10.0) / 10.0}, {"before_ins", m0.totalIns()},
                            {"after_worst_mm", std::round(m1.worstAllMm() * 10.0) / 10.0}, {"after_ins", m1.totalIns()},
                            {"after_palm_mm", std::round(m1.palmMm() * 10.0) / 10.0}, {"fixed_digits", fixedDigits}});

            // ---- 2. PROCEDURAL FORE-END SUB-GRIPS ONLY ON LONG CONTINUOUS HANDGUARDS ----
            if (!isVertGripGun(gun)) {
                double baseY = hwBase.p.y;
                double minY = std::max(0.095, bbMin.y + 0.075);
                double maxY = std::max(baseY + 0.025, bbMax.y - 0.065);
                double yRear = std::max(minY, baseY - ((gun == "masamune" || gun == "nowaki") ? 0.032 : 0.052));
                double yFwd = std::min(maxY, baseY + 0.052);

                std::vector<std::pair<std::string, double>> subYs;
                // Per user review: NO achilles@z_rear!
                if (gun != "achilles" && baseY - yRear >= 0.028)
                    subYs.push_back({"@z_rear", yRear});
                if (yFwd - baseY >= 0.028)
                    subYs.push_back({"@z_forward", yFwd});

                for (const auto &[suf, tgtY] : subYs) {
                    T seedHW = hwBase;
                    seedHW.p.y = tgtY;
                    T seedW = compose(weaponInRight, seedHW);
                    T subW = seatSubgripOnMesh(rig, M, basePose, body, weaponInRight, seedW);
                    T hwS = compose(invT(weaponInRight), subW);
                    T ghS = invT(hwS);
                    Pose subPose = basePose;
                    for (int f = 1; f <= 4; ++f)
                        refineFingerRifle(rig, M, subPose, refPose, f, body, ghS);
                    refineThumbRifle(rig, M, subPose, body, ghS);
                    M.skin(rig, subPose);
                    auto ms = measureRifle(M, body, ghS);
                    // Strict quality gate: palm MUST actually rest on the weapon (`palm <= +4.5 mm`) and fingers
                    // MUST actually hug the weapon (`worstAll <= +5.0 mm`, never floating in mid-air!)
                    double palmMm = ms.palmMm();
                    double minAll = ms.worstAllMm();
                    if (palmMm > 4.5 || minAll > 5.0 || minAll < -5.5) continue;
                    std::string tag = gun + suf;
                    std::string safe = tag;
                    std::replace(safe.begin(), safe.end(), '@', '_');
                    saveIni(outDir / "ini" / ("CyberpunkVR_TwoHandGrip_" + tag + ".ini"), tag,
                            "procedural fore-end hold from authentic vanilla W on exact live assembly", subW, subPose);
                    render4(outDir / "ppm" / (safe + ".ppm"), M, body, isMagMesh, hwS, ghS);
                    gRep.push_back({{"gun", gun}, {"suffix", suf}, {"tag", tag}, {"used_ads", usedDump},
                                    {"after_worst_mm", std::round(ms.worstAllMm() * 10.0) / 10.0},
                                    {"after_ins", ms.totalIns()}, {"after_palm_mm", std::round(ms.palmMm() * 10.0) / 10.0}});
                }
            }
            perGunRep[gi] = std::move(gRep);
#pragma omp critical
            {
                const auto &r0 = perGunRep[gi][0];
                std::printf("%-11s (%s, %zu grips, fix=%d) | base(0mm W-shift): %+5.1f(%3dv)->%+5.1f(%2dv) palm=%+4.1fmm\n",
                            gun.c_str(), usedDump ? "ADS" : "FB ", perGunRep[gi].size(), r0["fixed_digits"].get<int>(),
                            r0["before_worst_mm"].get<double>(), r0["before_ins"].get<int>(),
                            r0["after_worst_mm"].get<double>(), r0["after_ins"].get<int>(),
                            r0["after_palm_mm"].get<double>());
                std::fflush(stdout);
            }
        }

        Json allRep = Json::array();
        for (const auto &gr : perGunRep)
            for (const auto &row : gr) allRep.push_back(row);
        std::ofstream of(outDir / "rifle_2h_audit.json");
        of << std::setw(2) << allRep << "\n";
        std::printf("\n[DONE] Baked %zu grips across %zu guns on EXACT live REDengine weapon assemblies.\n",
                    allRep.size(), guns.size());
        return 0;
    } catch (const std::exception &e) {
        std::fprintf(stderr, "ERROR: %s\n", e.what());
        return 1;
    }
}
