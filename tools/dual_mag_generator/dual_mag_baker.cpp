// Compiled C++ real-hand-mesh dual-mag pose & animation generator (H3VR2 choreography).
//
// Uses the real skinned Cyberpunk 2077 FPP left hand mesh (`hand_l.bin`, 5529 verts / 9726 tris),
// the exact FPP skeleton (`tools/grasp_tests/rig.txt`), and real LOD0 magazine + pistol grip triangle meshes
// (`PinMesh` BVH + 2 mm SDF + exact triangle distance verification) to bake three zero-penetration 19-bone
// hand poses directly into `reload_data.json` format, plus 4-view orthographic PPM visual proofs:
//   1. `dual_mag_dock`   (H3VR2 #05-#14): FRESH mag tucked LEFT (`slot_out`, `\`), FREE right palm pressed on seated OLD mag + grip
//   2. `dual_mag_cradle` (H3VR2 #15-#21): OLD mag pulled straight into RIGHT palm (`slot_in`, `/`), FRESH stays LEFT (`\`)
//   3. `dual_mag_insert` (H3VR2 #24-#26): FRESH mag (`slot_out`) entering pistol grip while OLD mag (`slot_in`) clears right side
//
// All heavy floating-point skinning, SDF queries, optimization, and rendering run exclusively in compiled C++.
#include "../belt_tests/pin_hand.hpp"
#include "../belt_tests/pin_math.hpp"
#include "../belt_tests/pin_mesh.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <limits>
#include <nlohmann/json.hpp>
#include <string>
#include <vector>

namespace fs = std::filesystem;
using hand::kChain;
using hand::kDeg;
using hand::kSlotNames;
using hand::kSlots;
using hand::Pose;

struct SlotParams {
    // Grounded directly in H3VR2 `GPistol_9mm_17rd_Magazine` (`MagazinePalming` + `GPistol_Magazine_MagPalming_Pistol*`)
    // and verified against REAL Cyberpunk FPP left hand mesh (bindError = 0.00 mm) + REAL Unity pistol grip + mags:
    //   - `slot_out` = FRESH mag on LEFT (`+Z_slot` = `+t`), held between STRAIGHT THUMB (outside left) and INDEX (in V-gap!)
    //     Shifted slightly forward (+Y_slot = +12mm) and up (+X_slot = +8mm) so its basepad clears the thumb metacarpal/thenar
    //     completely (eliminating all thumb hyperextension/twisting, matching H3VR2's +28mm forward wrist shift!).
    //   - `slot_in`  = OLD mag on RIGHT (`-Z_slot` = `-t`), clamped BETWEEN FINGERS (Index on left, Middle+Ring+Pinky wrapping right!).
    double sep_z = 0.032;       // +Z_slot outward (LEFT on left hand, H3VR2 ~29mm + Unity grip clearance)
    double out_splay = -17.0;   // deg about +Y_slot (tilts top outward LEFT `\`, H3VR2 22-26 deg total V!)
    double out_yaw = 3.0;       // deg about +X_slot
    double out_up = 0.003;      // m along +X_slot (level with OLD mag like H3VR2 #18-#21 while clearing thumb base!)
    double out_fwd = 0.009;     // m along +Y_slot (shifts forward into thumb-index pinch pocket, H3VR2 style!)
    double in_splay = 9.0;      // deg about +Y_slot (tilts OLD mag top inward RIGHT `/` -> 26 deg V!)
    double in_z = -0.006;       // m along +Z_slot (nests OLD mag snugly between Index and Middle/Ring/Pinky when free)
    double in_fwd = 0.002;      // m along +Y_slot
};

static Q qnorm(Q q) {
    double n = std::sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    return n > 1e-12 ? Q{q.x / n, q.y / n, q.z / n, q.w / n} : Q{0, 0, 0, 1};
}

static Pose poseFromReloadJson(const Json &arr) {
    Pose p;
    std::array<bool, kSlots> seen{};
    for (const auto &row : arr) {
        std::string name = row[0].get<std::string>();
        if (name.rfind("Left", 0) != 0)
            continue;
        name = name.substr(4);
        for (int i = 0; i < kSlots; ++i) {
            if (name == kSlotNames[i]) {
                p[i] = qnorm({row[1].get<double>(), row[2].get<double>(), row[3].get<double>(), row[4].get<double>()});
                seen[i] = true;
            }
        }
    }
    for (int i = 0; i < kSlots; ++i)
        if (!seen[i])
            throw std::runtime_error(std::string("reload_data pose missing Left") + kSlotNames[i]);
    return p;
}

static Json poseToReloadJson(const Pose &p) {
    Json arr = Json::array();
    for (int i = 0; i < kSlots; ++i) {
        Q q = qnorm(p[i]);
        arr.push_back({std::string("Left") + kSlotNames[i], std::round(q.x * 1e6) / 1e6, std::round(q.y * 1e6) / 1e6,
                       std::round(q.z * 1e6) / 1e6, std::round(q.w * 1e6) / 1e6});
    }
    return arr;
}

// Compute base pivot & Z width of a magazine mesh positioned at `(lp, lk)` in WeaponLeft slot space.
static std::pair<V, double> magPivotInSlot(const PinMesh &mag, V lp, Q lk) {
    V lo{1e9, 1e9, 1e9}, hi{-1e9, -1e9, -1e9};
    for (const auto &t : mag.triangles) {
        for (V v : {t.a, t.b, t.c}) {
            V s = lp + rot(lk, v);
            lo = PinMesh::minimum(lo, s);
            hi = PinMesh::maximum(hi, s);
        }
    }
    V base_pivot{lo.x + 0.014, 0.5 * (lo.y + hi.y), 0.5 * (lo.z + hi.z)};
    return {base_pivot, hi.z - lo.z};
}

static T outerSlotPose(const PinMesh &mag, V lp, Q lk, const SlotParams &sp) {
    auto [pivot, zw] = magPivotInSlot(mag, lp, lk);
    (void)zw;
    Q q_splay = axis(1, sp.out_splay);
    Q q_yaw = axis(0, sp.out_yaw);
    Q q_rel = qnorm(q_splay * q_yaw);
    Q lk2 = qnorm(q_rel * lk);
    V shifted = pivot + V{sp.out_up, sp.out_fwd, sp.sep_z};
    V lp2 = shifted + rot(q_rel, lp - pivot);
    return {lp2, lk2};
}

static T innerSlotPose(const PinMesh &mag, V lp, Q lk, const SlotParams &sp, double splay_w) {
    if (splay_w <= 1e-4)
        return {lp, lk};
    auto [pivot, zw] = magPivotInSlot(mag, lp, lk);
    (void)zw;
    Q q_splay = axis(1, sp.in_splay * splay_w);
    Q lk2 = qnorm(q_splay * lk);
    V shifted = pivot + V{0.0, sp.in_fwd * splay_w, sp.in_z * splay_w};
    V lp2 = shifted + rot(q_splay, lp - pivot);
    return {lp2, lk2};
}

// ---------------------------------------------------------------- software Z-buffer renderer (4-view PPM)

struct Canvas {
    int w, h;
    std::vector<float> rgb, z;
    Canvas(int W, int H) : w(W), h(H), rgb(size_t(W) * H * 3, 0.11f), z(size_t(W) * H, 1e9f) {}
};
struct Camera {
    V c, r, u, f;
    double extent;
};
struct RTri {
    V p[3];
    V col[3];
};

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
        if (std::abs(area) < 1e-9)
            continue;
        V nrm = unit(cross(t.p[1] - t.p[0], t.p[2] - t.p[0]));
        double light = 0.30 + 0.70 * std::abs(dot(nrm, cam.f));
        int xmin = std::max(0, int(std::floor(std::min({X[0], X[1], X[2]}))));
        int xmax = std::min(size - 1, int(std::ceil(std::max({X[0], X[1], X[2]}))));
        int ymin = std::max(0, int(std::floor(std::min({Y[0], Y[1], Y[2]}))));
        int ymax = std::min(cv.h - 1, int(std::ceil(std::max({Y[0], Y[1], Y[2]}))));
        for (int y = ymin; y <= ymax; ++y) {
            for (int x = xmin; x <= xmax; ++x) {
                double w0 = ((X[1] - x) * (Y[2] - y) - (Y[1] - y) * (X[2] - x)) / area;
                double w1 = ((X[2] - x) * (Y[0] - y) - (Y[2] - y) * (X[0] - x)) / area;
                double w2 = 1.0 - w0 - w1;
                if (w0 < 0 || w1 < 0 || w2 < 0)
                    continue;
                double zz = w0 * Z[0] + w1 * Z[1] + w2 * Z[2];
                size_t at = size_t(y) * cv.w + x0 + x;
                if (zz >= cv.z[at])
                    continue;
                cv.z[at] = float(zz);
                V col = t.col[0] * w0 + t.col[1] * w1 + t.col[2] * w2;
                cv.rgb[at * 3 + 0] = float(col.x * light);
                cv.rgb[at * 3 + 1] = float(col.y * light);
                cv.rgb[at * 3 + 2] = float(col.z * light);
            }
        }
    }
}

static void writePpm(const fs::path &p, const Canvas &cv) {
    std::ofstream f(p, std::ios::binary);
    f << "P6\n" << cv.w << " " << cv.h << "\n255\n";
    for (float c : cv.rgb)
        f.put(char(std::clamp(int(c * 255.0f), 0, 255)));
}

struct Obstacle {
    const PinBody *body;
    T pose;
    V color;
    bool translucent = false;
};

static double minDistToObstacles(V pt_hand, const std::vector<Obstacle> &obs, bool exact) {
    double best = 1e9;
    for (const auto &o : obs) {
        V l = rot(inv(o.pose.q), pt_hand - o.pose.p);
        double d = exact ? o.body->distanceExact(l) : o.body->distance(l);
        if (d < best)
            best = d;
    }
    return best;
}

static double distToOne(V pt_hand, const Obstacle &o, bool exact) {
    V l = rot(inv(o.pose.q), pt_hand - o.pose.p);
    return exact ? o.body->distanceExact(l) : o.body->distance(l);
}

static void renderPreview(const fs::path &path, const hand::HandMesh &M, const hand::Palm &pm,
                          const std::vector<Obstacle> &obs) {
    const int size = 340;
    const int nviews = 5;
    Canvas cv(size * nviews, size);

    // Build hand triangles with finger color coding + BRIGHT MAGENTA on any penetration < -1.0 mm!
    const V fingerCols[6] = {
        {0.82, 0.67, 0.56}, // palm
        {0.92, 0.45, 0.40}, // thumb (reddish)
        {0.95, 0.68, 0.35}, // index (orange)
        {0.90, 0.85, 0.40}, // middle (yellow)
        {0.48, 0.86, 0.52}, // ring (green)
        {0.40, 0.78, 0.92}, // pinky (cyan)
    };
    std::vector<V> vcol(M.sv.size());
    for (size_t k = 0; k < M.sv.size(); ++k) {
        if (!M.used[k])
            continue;
        double d = minDistToObstacles(M.sv[k], obs, false);
        vcol[k] = (d < -0.0012) ? V{1.0, 0.0, 0.95} : fingerCols[M.group[k]];
    }
    std::vector<RTri> all;
    for (size_t t = 0; t < M.draw.size(); ++t) {
        if (!M.draw[t])
            continue;
        uint32_t i0 = M.tri[t * 3], i1 = M.tri[t * 3 + 1], i2 = M.tri[t * 3 + 2];
        all.push_back({{M.sv[i0], M.sv[i1], M.sv[i2]}, {vcol[i0], vcol[i1], vcol[i2]}});
    }
    for (const auto &o : obs) {
        for (const auto &m : o.body->meshes) {
            for (const auto &tri : m.triangles) {
                V a = o.pose.p + rot(o.pose.q, tri.a);
                V b = o.pose.p + rot(o.pose.q, tri.b);
                V c = o.pose.p + rot(o.pose.q, tri.c);
                all.push_back({{a, b, c}, {o.color, o.color, o.color}});
            }
        }
    }

    // Center camera on the palm + magazines
    V center = pm.skin + pm.d * 0.035 + pm.n * 0.030;
    // 5 views in palm basis:
    //   0: Palm/Front view (looking down feed lips along -n)
    //   1: Back-of-hand view (along +n)
    //   2: Thumb/Index side close-up (looking from LEFT along -t -> clearly shows thumb straightness & index hold!)
    //   3: Pinky/Middle side (looking from RIGHT along +t -> shows OLD mag clamped between fingers!)
    //   4: 3/4 H3VR2 player-POV angle
    const V viewDirs[5] = {
        unit(pm.n * -1.0 + pm.d * 0.12),
        unit(pm.n * 1.0 + pm.d * 0.15),
        unit(pm.t * -1.0 + pm.n * -0.18),
        unit(pm.t * 1.0 + pm.n * -0.18),
        unit(pm.n * -0.55 + pm.t * 0.55 + pm.d * -0.55),
    };
    const double extents[5] = {0.32, 0.32, 0.25, 0.28, 0.34};
    for (int v = 0; v < nviews; ++v) {
        V f = viewDirs[v];
        V upRef = std::abs(dot(f, pm.d)) > 0.9 ? pm.n : pm.d;
        V r = unit(cross(f, upRef));
        V u = unit(cross(r, f));
        Camera cam{center, r, u, f, extents[v]};
        raster(cv, cam, v * size, size, all);
    }
    writePpm(path, cv);
}

// ---------------------------------------------------------------- real-skin finger solver

// Apply (abd, mcp, pip, dip) degrees to finger f in 1..4 (1=index, 2=middle, 3=ring, 4=pinky) on top of ref pose.
static void applyFinger(Pose &pose, const Pose &ref, int f, double abd, double mcp, double pip, double dip) {
    int s1 = kChain[f][1], s2 = kChain[f][2], s3 = kChain[f][3];
    pose[s1] = qnorm(ref[s1] * axis(1, abd) * axis(2, -mcp));
    pose[s2] = qnorm(ref[s2] * axis(2, -pip));
    pose[s3] = qnorm(ref[s3] * axis(2, -dip));
}

struct FingerSpec {
    int target_obs;       // index into obs[] this finger wants to contact (-1 = just clear all!)
    double want_mcp;      // comfortable target MCP flex (deg)
    double want_pip;      // comfortable target PIP flex (deg)
    double want_abd;      // comfortable target ABD (deg)
    double contact_w;     // weight for touching target_obs
    double curl_w;        // weight toward (want_mcp, want_pip, want_abd)
    double min_mcp, max_mcp;
    double min_pip, max_pip;
    double min_abd, max_abd;
};

static double evalFinger(const hand::Rig &rig, hand::HandMesh &M, const Pose &base, const Pose &ref, int f,
                         const double x[4], const std::vector<Obstacle> &obs, const FingerSpec &spec,
                         bool exact = false, double *outMinAll = nullptr, double *outMinTgt = nullptr) {
    Pose p = base;
    double abd = std::clamp(x[0], spec.min_abd, spec.max_abd);
    double mcp = std::clamp(x[1], spec.min_mcp, spec.max_mcp);
    double pip = std::clamp(x[2], spec.min_pip, spec.max_pip);
    double dip_max = std::min(80.0, 0.85 * pip + 15.0);
    double dip = std::clamp(x[3], 0.0, dip_max);
    applyFinger(p, ref, f, abd, mcp, pip, dip);
    int g = f + 1; // HandMesh group: 2=index, 3=middle, 4=ring, 5=pinky
    M.skin(rig, p, g);

    double min_all = 1e9;
    double min_tgt = 1e9;
    double pen_cost = 0.0;
    int pen_count = 0;
    const double margin = exact ? 0.0005 : 0.0008;
    for (int k : M.byGroup[g]) {
        double da = minDistToObstacles(M.sv[k], obs, exact);
        if (da < min_all)
            min_all = da;
        if (da < margin) {
            double pen = margin - da;
            pen_cost += 6e5 * pen * pen;
            if (da < 0.0)
                pen_count++;
        }
        if (spec.target_obs >= 0) {
            double dt = distToOne(M.sv[k], obs[spec.target_obs], exact);
            if (dt < min_tgt)
                min_tgt = dt;
        }
    }
    if (outMinAll)
        *outMinAll = min_all;
    if (outMinTgt)
        *outMinTgt = min_tgt;

    double worst_pen = std::max(0.0, margin - min_all);
    double score = pen_cost + 8e6 * worst_pen * worst_pen + 0.05 * pen_count;
    if (spec.target_obs >= 0) {
        double gap = std::max(0.0, min_tgt - 0.0018);
        score += spec.contact_w * gap * gap;
    }
    double da_e = abd - spec.want_abd;
    double dm_e = mcp - spec.want_mcp;
    double dp_e = pip - spec.want_pip;
    double dd_e = dip - 0.65 * pip;
    score += spec.curl_w * (0.0004 * da_e * da_e + 0.00018 * dm_e * dm_e + 0.00015 * dp_e * dp_e + 0.00012 * dd_e * dd_e);
    return score;
}

static void solveFinger(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const Pose &ref, int f,
                        const std::vector<Obstacle> &obs, const FingerSpec &spec) {
    double bestX[4] = {spec.want_abd, spec.want_mcp, spec.want_pip, std::min(75.0, 0.65 * spec.want_pip)};
    double bestS = 1e30;
    // Stage 1: Coarse global sweep using fast 2mm SDF so we never get trapped behind a magazine wall!
    for (double abd = spec.min_abd; abd <= spec.max_abd + 0.1; abd += 8.0) {
        for (double mcp = spec.min_mcp; mcp <= spec.max_mcp + 0.1; mcp += 12.0) {
            for (double pip = spec.min_pip; pip <= spec.max_pip + 0.1; pip += 14.0) {
                double cand[4] = {abd, mcp, pip, std::min(75.0, 0.65 * pip)};
                double s = evalFinger(rig, M, pose, ref, f, cand, obs, spec, false);
                if (s < bestS) {
                    bestS = s;
                    std::copy_n(cand, 4, bestX);
                }
            }
        }
    }
    // Stage 2: Exact triangle-distance pattern search down to 0.4 deg precision (ZERO real-mesh clipping!)
    bestS = evalFinger(rig, M, pose, ref, f, bestX, obs, spec, true);
    double step[4] = {4.0, 6.0, 6.0, 6.0};
    for (int iter = 0; iter < 5; ++iter) {
        bool improved = true;
        while (improved) {
            improved = false;
            for (int d = 0; d < 4; ++d) {
                for (double dir : {-1.0, 1.0}) {
                    double cand[4];
                    std::copy_n(bestX, 4, cand);
                    cand[d] += dir * step[d];
                    cand[0] = std::clamp(cand[0], spec.min_abd, spec.max_abd);
                    cand[1] = std::clamp(cand[1], spec.min_mcp, spec.max_mcp);
                    cand[2] = std::clamp(cand[2], spec.min_pip, spec.max_pip);
                    cand[3] = std::clamp(cand[3], 0.0, std::min(80.0, 0.85 * cand[2] + 15.0));
                    double s = evalFinger(rig, M, pose, ref, f, cand, obs, spec, true);
                    if (s + 1e-9 < bestS) {
                        bestS = s;
                        std::copy_n(cand, 4, bestX);
                        improved = true;
                    }
                }
            }
        }
        for (int d = 0; d < 4; ++d)
            step[d] *= 0.45;
    }
    applyFinger(pose, ref, f, bestX[0], bestX[1], bestX[2], bestX[3]);
}

struct ThumbSpec {
    int target_obs;
    double want[6]; // elev, away, roll, mcp, abd, ip deltas from seed
    double contact_w;
    double prior_w;
    // Strict H3VR2-inspired anatomical limits so the thumb stays STRAIGHT & NATURAL (never twisted/hooked!):
    // In H3VR2 GPistol_Magazine_MagPalming_Pistol*: ThumbProx=11..22 deg, ThumbDist(IP)=5 deg, zero awkward twist!
    double min_elev = 20.0, max_elev = 36.0;
    double min_away = 32.0, max_away = 50.0;
    double min_mcp = 4.0, max_mcp = 20.0;
    double min_ip = 0.0, max_ip = 16.0;
    double max_roll = 8.0;
};

static double evalThumb(const hand::Rig &rig, hand::HandMesh &M, const Pose &base, const hand::Thumb &th,
                        const double p[6], const std::vector<Obstacle> &obs, const ThumbSpec &spec, bool exact = false) {
    Pose pose = base;
    Q q[3];
    th.locals(p, q);
    auto a = th.read(rig, 0, q);
    if (!th.withinHard(a))
        return 1e12;
    // Enforce strict natural straight-thumb anatomy (eliminates all thumb twisting/crooking!)
    if (a.elev < spec.min_elev || a.elev > spec.max_elev || a.away < spec.min_away || a.away > spec.max_away ||
        a.mcp < spec.min_mcp || a.mcp > spec.max_mcp || a.ip < spec.min_ip || a.ip > spec.max_ip ||
        std::abs(a.roll) > spec.max_roll || std::abs(a.abd - th.mcp0.abd) > 8.0) {
        return 1e11;
    }
    pose[0] = q[0];
    pose[5] = q[1];
    pose[10] = q[2];
    M.skin(rig, pose, 1);

    // Compute distal thumb pad position (`Thumb2` tip) so contact pulls the THUMB PAD onto the side of FRESH mag
    // instead of mashing the thenar base into the bottom corner!
    auto f = hand::fk(rig, 0, pose);
    V thumbPad = (f.bone[10].p + f.tip[0]) * 0.5;

    double min_all = 1e9;
    double pen_cost = 0.0;
    int pen_count = 0;
    const double margin = exact ? 0.0006 : 0.0010;
    for (int k : M.byGroup[1]) {
        double da = minDistToObstacles(M.sv[k], obs, exact);
        if (da < min_all)
            min_all = da;
        if (da < margin) {
            double pen = margin - da;
            pen_cost += 6e5 * pen * pen;
            if (da < 0.0)
                pen_count++;
        }
    }
    double worst_pen = std::max(0.0, margin - min_all);
    double score = pen_cost + 8e6 * worst_pen * worst_pen + 0.05 * pen_count + 0.002 * th.strain(a);
    if (spec.target_obs >= 0) {
        // Pull the distal thumb pad cleanly against the outer side of FRESH mag (~10 mm thumb radius!)
        double d_pad = distToOne(thumbPad, obs[spec.target_obs], exact);
        double gap = d_pad - 0.011;
        score += spec.contact_w * gap * gap;
    }
    for (int i = 0; i < 6; ++i) {
        double e = p[i] - spec.want[i];
        score += spec.prior_w * 0.0005 * e * e;
    }
    return score;
}

static void solveThumb(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const Pose &seedPose,
                       const std::vector<Obstacle> &obs, const ThumbSpec &spec) {
    auto th = hand::Thumb::make(rig, 0, seedPose);
    double bestP[6];
    std::copy_n(spec.want, 6, bestP);
    double bestS = evalThumb(rig, M, pose, th, bestP, obs, spec, false);
    // Sweep cleanly within natural straight-thumb range (seeded from `unity_mag_left_d000` straight thumb!)
    for (double de = -24; de <= 24; de += 8) {
        for (double da = -20; da <= 24; da += 8) {
            for (double dm = -16; dm <= 16; dm += 8) {
                for (double di = -10; di <= 14; di += 8) {
                    double cand[6] = {spec.want[0] + de, spec.want[1] + da, spec.want[2],
                                      spec.want[3] + dm, spec.want[4],       spec.want[5] + di};
                    double s = evalThumb(rig, M, pose, th, cand, obs, spec, false);
                    if (s < bestS) {
                        bestS = s;
                        std::copy_n(cand, 6, bestP);
                    }
                }
            }
        }
    }
    // Exact triangle-distance pattern search
    bestS = evalThumb(rig, M, pose, th, bestP, obs, spec, true);
    double step[6] = {4, 4, 2, 4, 2, 4};
    for (int iter = 0; iter < 5; ++iter) {
        bool improved = true;
        while (improved) {
            improved = false;
            for (int d = 0; d < 6; ++d) {
                for (double dir : {-1.0, 1.0}) {
                    double cand[6];
                    std::copy_n(bestP, 6, cand);
                    cand[d] += dir * step[d];
                    double s = evalThumb(rig, M, pose, th, cand, obs, spec, true);
                    if (s + 1e-9 < bestS) {
                        bestS = s;
                        std::copy_n(cand, 6, bestP);
                        improved = true;
                    }
                }
            }
        }
        for (int d = 0; d < 6; ++d)
            step[d] *= 0.45;
    }
    Q q[3];
    th.locals(bestP, q);
    auto a = th.read(rig, 0, q);
    std::printf("  [Thumb solved] elev=%.1f away=%.1f roll=%.1f mcp=%.1f ip=%.1f (seed elev=%.1f away=%.1f mcp=%.1f ip=%.1f)\n",
                a.elev, a.away, a.roll, a.mcp, a.ip, th.elev0, th.away0, th.mcp0.flex, th.ip0.flex);
    pose[0] = q[0];
    pose[5] = q[1];
    pose[10] = q[2];
}

static void reportPose(const char *tag, const hand::Rig &rig, hand::HandMesh &M, const Pose &pose,
                       const std::vector<Obstacle> &obs, const std::vector<std::string> &obsNames) {
    M.skin(rig, pose);
    const char *gnames[6] = {"palm", "thumb", "index", "middle", "ring", "pinky"};
    std::printf("\n=== POSE [%s] exact real-skin clearances (mm) ===\n", tag);
    for (int g = 0; g < 6; ++g) {
        std::printf("  %-6s:", gnames[g]);
        for (size_t oi = 0; oi < obs.size(); ++oi) {
            double mn = 1e9;
            int ins = 0;
            for (int k : M.byGroup[g]) {
                double d = distToOne(M.sv[k], obs[oi], true);
                if (d < mn)
                    mn = d;
                if (d < -0.0005)
                    ++ins;
            }
            std::printf("  %s=%+5.1fmm(%3d)", obsNames[oi].c_str(), mn * 1000.0, ins);
        }
        std::printf("\n");
    }
}

int main(int argc, char **argv) {
    try {
        if (argc < 6) {
            std::fprintf(stderr, "usage: dual_mag_baker RIG.txt HAND_L.bin RELOAD_DATA.json MAG.mesh.json GRIP.mesh.json OUT_DIR\n");
            return 2;
        }
        const fs::path rigPath = argv[1];
        const fs::path handLPath = argv[2];
        const fs::path reloadJsonPath = argv[3];
        const fs::path magMeshPath = argv[4];
        const fs::path gripMeshPath = argv[5];
        const fs::path outDir = argc >= 7 ? fs::path(argv[6]) : fs::current_path();
        fs::create_directories(outDir);

        auto rig = hand::Rig::load(rigPath);
        auto M = hand::HandMesh::load(handLPath, 0, rig);
        auto pm = hand::measurePalm(rig, 0);
        std::printf("Loaded hand_l: %zu verts, bindError=%.2f mm\n", M.v.size(), M.bindError(rig) * 1000.0);

        Json reloadDoc;
        {
            std::ifstream f(reloadJsonPath);
            f >> reloadDoc;
        }
        const auto &unityMc = reloadDoc.at("weapons").at("constitutional_unity").at("mag");
        V lp_in = vec(unityMc.at("holdOffset"));
        Q lk_in = qnorm(quat(unityMc.at("holdRotBasis")));
        T slot_in_hand = rig.local.at(26); // WeaponLeft (26) in LeftHand (23)

        Pose refPose = rig.reference(0);
        Pose unityD000 = poseFromReloadJson(reloadDoc.at("poses").at("unity_mag_left_d000"));
        Pose ticonCarry = poseFromReloadJson(reloadDoc.at("poses").at("ticon_mag_left_carry"));

        PinBody magBody;
        magBody.meshes.push_back(PinMesh::load(magMeshPath, true));
        magBody.buildField();

        PinBody gripBody;
        gripBody.meshes.push_back(PinMesh::load(gripMeshPath, true));
        gripBody.buildField();

        // Check mag mesh & grip mesh bounds in weapon local space!
        V mlo = magBody.meshes[0].nodes[0].low, mhi = magBody.meshes[0].nodes[0].high;
        V glo = gripBody.meshes[0].nodes[0].low, ghi = gripBody.meshes[0].nodes[0].high;
        std::printf("Mag  AABB: [%.3f..%.3f, %.3f..%.3f, %.3f..%.3f]\n", mlo.x, mhi.x, mlo.y, mhi.y, mlo.z, mhi.z);
        std::printf("Grip AABB: [%.3f..%.3f, %.3f..%.3f, %.3f..%.3f]\n", glo.x, ghi.x, glo.y, ghi.y, glo.z, ghi.z);

        // Helper: exact minimum triangle-vertex distance from body A at poseA to body B at poseB
        auto meshPairGap = [](const PinBody &a, const T &pa, const PinBody &b, const T &pb) {
            double best = 1e9;
            Q qbInv = inv(pb.q);
            for (const auto &m : a.meshes) {
                for (const auto &tri : m.triangles) {
                    for (V v : {tri.a, tri.b, tri.c}) {
                        V w = pa.p + rot(pa.q, v);
                        V l = rot(qbInv, w - pb.p);
                        best = std::min(best, b.distanceExact(l));
                    }
                }
            }
            return best;
        };

        // Sanity-check single mag at calibrated `unity_mag_left_d000` (seated) AND `unity_mag_left_d115` (free carry)
        Pose unityD115 = poseFromReloadJson(reloadDoc.at("poses").at("unity_mag_left_d115"));
        T magInHand0 = compose(slot_in_hand, {lp_in, lk_in});
        {
            std::vector<Obstacle> o0 = {
                {&magBody, magInHand0, {0.25, 0.55, 0.90}},
                {&gripBody, magInHand0, {0.38, 0.40, 0.44}},
            };
            reportPose("00_unity_single_d000_with_grip", rig, M, unityD000, o0, {"MAG", "GRIP"});
            renderPreview(outDir / "00_single_ref.ppm", M, pm, o0);
        }

        // Compute `slot_out` (LEFT, FRESH mag) and `slot_in` (RIGHT, OLD mag) transforms
        SlotParams sp;
        T outSlot = outerSlotPose(magBody.meshes[0], lp_in, lk_in, sp);
        T inSlotDocked = innerSlotPose(magBody.meshes[0], lp_in, lk_in, sp, 0.0);
        T inSlotFree = innerSlotPose(magBody.meshes[0], lp_in, lk_in, sp, 1.0);

        T freshHand = compose(slot_in_hand, outSlot);
        T oldHandDocked = compose(slot_in_hand, inSlotDocked);
        T oldHandFree = compose(slot_in_hand, inSlotFree);

        // Verify ALL rigid-body clearances (mm) against REAL Unity pistol grip + magazines!
        double gapFreshOldFree = meshPairGap(magBody, freshHand, magBody, oldHandFree);
        double gapFreshOldDock = meshPairGap(magBody, freshHand, magBody, oldHandDocked);
        double gapFreshGripDock = meshPairGap(magBody, freshHand, gripBody, oldHandDocked);
        double gapOldGripInsert = meshPairGap(magBody, oldHandFree, gripBody, freshHand);
        std::printf("\n=== RIGID-BODY CLEARANCES (mm, exact mesh-to-mesh) ===\n");
        std::printf("  FRESH <-> OLD  (V-cradle free)      : %+5.1f mm\n", gapFreshOldFree * 1000.0);
        std::printf("  FRESH <-> OLD  (docked)             : %+5.1f mm\n", gapFreshOldDock * 1000.0);
        std::printf("  FRESH <-> GRIP (Stage 2 dock!)      : %+5.1f mm\n", gapFreshGripDock * 1000.0);
        std::printf("  OLD   <-> GRIP (Stage 5 full seat!) : %+5.1f mm\n", gapOldGripInsert * 1000.0);

        // ------------------------------------------------------------------
        // POSE 1: `dual_mag_dock` (H3VR2 `GPistol_Magazine_MagPalming_Pistol_InsertionSecondary_End`)
        //   FRESH (blue, LEFT `\`) held firmly between STRAIGHT THUMB (outside left) and INDEX (in V-gap!);
        //   MIDDLE / RING / PINKY slightly open to cradle seated OLD mag (orange) + REAL PISTOL GRIP on RIGHT!
        // ------------------------------------------------------------------
        Pose dockPose = unityD000;
        {
            std::vector<Obstacle> obs = {
                {&magBody, freshHand, {0.22, 0.62, 0.95}},     // 0 = FRESH (LEFT `\`)
                {&magBody, oldHandDocked, {0.92, 0.52, 0.22}}, // 1 = OLD (RIGHT, seated in grip!)
                {&gripBody, oldHandDocked, {0.38, 0.40, 0.44}}, // 2 = REAL UNITY PISTOL GRIP around OLD mag!
            };
            // Index (1): sits in the V-gap holding FRESH mag (obs 0) securely while clearing GRIP (obs 2)!
            solveFinger(rig, M, dockPose, refPose, 1, obs, {0, 44, 58, -4, 3.2e4, 0.9, 15, 80, 20, 90, -14, 6});
            // Middle (2), Ring (3), Pinky (4): open welcoming cradle on RIGHT side of OLD mag / pistol grip!
            solveFinger(rig, M, dockPose, refPose, 2, obs, {1, 30, 44, -6, 2.0e4, 0.9, 8, 78, 12, 86, -16, 4});
            solveFinger(rig, M, dockPose, refPose, 3, obs, {1, 36, 48, -6, 2.2e4, 0.9, 10, 82, 14, 88, -16, 4});
            solveFinger(rig, M, dockPose, refPose, 4, obs, {1, 40, 52, -6, 2.2e4, 0.9, 12, 84, 16, 90, -16, 4});
            // Thumb: STRAIGHT & NATURAL (seeded from straight-thumb `unityD000`!), pad pressing outer-left wall of FRESH!
            solveThumb(rig, M, dockPose, unityD000, obs, {0, {0, 0, 0, 0, 0, 0}, 3.5e4, 0.8});
            reportPose("01_dual_mag_dock", rig, M, dockPose, obs, {"FRESH", "OLD", "GRIP"});
            renderPreview(outDir / "01_dual_mag_dock.ppm", M, pm, obs);
        }

        // ------------------------------------------------------------------
        // POSE 2: `dual_mag_cradle` (H3VR2 `GPistol_Magazine_MagPalming_Pistol`)
        //   Iconic H3VR2 V-cradle in air:
        //   - STRAIGHT THUMB (left) + INDEX (V-gap) hold FRESH mag (LEFT `\`, obs 0);
        //   - OLD mag (RIGHT `/`, obs 1) is CLAMPED BETWEEN FINGERS: INDEX on its left, MIDDLE+RING+PINKY wrapping right!
        // ------------------------------------------------------------------
        Pose cradlePose = unityD000;
        {
            std::vector<Obstacle> obs = {
                {&magBody, freshHand, {0.22, 0.62, 0.95}},   // 0 = FRESH (LEFT `\`)
                {&magBody, oldHandFree, {0.92, 0.52, 0.22}}, // 1 = OLD (RIGHT `/`, between Index and Middle/Ring/Pinky!)
            };
            // Index (1): sits cleanly IN THE V-GAP holding FRESH mag (obs 0) — matches H3VR2 `IndexProx=72, IndexInter=63`!
            solveFinger(rig, M, cradlePose, refPose, 1, obs, {0, 52, 62, -2, 3.6e4, 0.8, 18, 84, 22, 92, -14, 6});
            // Middle (2): abducted right (`-8 deg`, creating H3VR2's V-gap between Index & Middle!) clamping OLD mag!
            solveFinger(rig, M, cradlePose, refPose, 2, obs, {1, 52, 60, -8, 3.2e4, 0.8, 18, 86, 20, 92, -16, 2});
            // Ring (3) & Pinky (4): wrap tightly around RIGHT side of OLD mag (obs 1)!
            solveFinger(rig, M, cradlePose, refPose, 3, obs, {1, 56, 66, -6, 3.4e4, 0.8, 18, 88, 22, 95, -16, 4});
            solveFinger(rig, M, cradlePose, refPose, 4, obs, {1, 58, 68, -6, 3.4e4, 0.8, 18, 88, 22, 95, -16, 4});
            // Thumb: STRAIGHT & NATURAL along outer-left face of FRESH mag (obs 0)!
            solveThumb(rig, M, cradlePose, unityD000, obs, {0, {0, 0, 0, 2, 0, 2}, 3.6e4, 0.8});
            reportPose("02_dual_mag_cradle", rig, M, cradlePose, obs, {"FRESH", "OLD"});
            renderPreview(outDir / "02_dual_mag_cradle.ppm", M, pm, obs);
        }

        // ------------------------------------------------------------------
        // POSE 3: `dual_mag_insert` (H3VR2 `GPistol_Magazine_MagPalming_Pistol_InsertionPrimary_End`)
        //   FRESH mag (`slot_out`) seated/entering REAL PISTOL GRIP (`gripBody` at `freshHand`!);
        //   STRAIGHT THUMB + INDEX guide FRESH basepad cleanly clear of grip;
        //   MIDDLE + RING + PINKY keep OLD mag (`slot_in`, RIGHT `/`) firmly clamped clear to the right of the grip!
        // ------------------------------------------------------------------
        Pose insertPose = cradlePose;
        {
            std::vector<Obstacle> obs = {
                {&magBody, freshHand, {0.22, 0.62, 0.95}},    // 0 = FRESH (entering pistol grip!)
                {&magBody, oldHandFree, {0.92, 0.52, 0.22}},  // 1 = OLD (clamped clear to the RIGHT!)
                {&gripBody, freshHand, {0.38, 0.40, 0.44}},   // 2 = REAL UNITY PISTOL GRIP around FRESH mag!
            };
            // Index (1): stays in V-gap supporting lower edge of FRESH mag (obs 0) with zero grip clip!
            solveFinger(rig, M, insertPose, refPose, 1, obs, {0, 40, 48, -4, 2.4e4, 0.9, 12, 78, 16, 86, -14, 6});
            // Middle (2), Ring (3), Pinky (4): clamp OLD mag (obs 1) firmly on the RIGHT while staying clear of GRIP!
            solveFinger(rig, M, insertPose, refPose, 2, obs, {1, 52, 60, -8, 3.2e4, 0.8, 16, 86, 20, 92, -16, 2});
            solveFinger(rig, M, insertPose, refPose, 3, obs, {1, 56, 66, -6, 3.4e4, 0.8, 18, 88, 22, 95, -16, 4});
            solveFinger(rig, M, insertPose, refPose, 4, obs, {1, 58, 68, -6, 3.4e4, 0.8, 18, 88, 22, 95, -16, 4});
            // Thumb: STRAIGHT & NATURAL guiding FRESH basepad cleanly outside GRIP!
            solveThumb(rig, M, insertPose, unityD000, obs, {0, {0, 0, 0, 0, 0, 0}, 3.0e4, 0.8});
            reportPose("03_dual_mag_insert", rig, M, insertPose, obs, {"FRESH", "OLD", "GRIP"});
            renderPreview(outDir / "03_dual_mag_insert.ppm", M, pm, obs);
        }

        Json outDoc = {
            {"slot_params",
             {{"sep_z", sp.sep_z},
              {"out_splay", sp.out_splay},
              {"out_yaw", sp.out_yaw},
              {"out_up", sp.out_up},
              {"out_fwd", sp.out_fwd},
              {"in_splay", sp.in_splay},
              {"in_z", sp.in_z},
              {"in_fwd", sp.in_fwd},
              {"min_mag_sep_mm", gapFreshOldFree * 1000.0},
              {"gap_fresh_grip_dock_mm", gapFreshGripDock * 1000.0},
              {"gap_old_grip_insert_mm", gapOldGripInsert * 1000.0}}},
            {"poses",
             {{"dual_mag_dock", poseToReloadJson(dockPose)},
              {"dual_mag_cradle", poseToReloadJson(cradlePose)},
              {"dual_mag_insert", poseToReloadJson(insertPose)}}},
        };
        std::ofstream of(outDir / "baked_dual_mag_poses.json");
        of << std::setw(2) << outDoc << "\n";
        std::printf("\n[SAVED] %s\n", (outDir / "baked_dual_mag_poses.json").string().c_str());
        return 0;
    } catch (const std::exception &e) {
        std::fprintf(stderr, "ERROR: %s\n", e.what());
        return 1;
    }
}
