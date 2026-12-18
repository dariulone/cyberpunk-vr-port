// Compiled C++ real-hand-mesh VR door touch panel pose & wrist-alignment baker.
//
// Fits a collision-free 19-bone Cyberpunk 2077 FPP hand pose + exact Left/Right wrist-to-panel transforms
// (open-hand 3-finger press onto the glowing vertical touch screen), verified against BOTH real skinned
// Cyberpunk FPP hand meshes (`hand_l.bin` and `hand_r.bin`, bindError = 0.00 mm) against the exact 3D
// `vr_door_panel.mesh` housing + door leaf geometry.
//
// Panel local space (matching Cyberpunk `vr_door_panel.mesh`):
//   +X = panel right (looking at panel from player side), width 94 mm [-0.047, +0.047]
//   -Y = outward panel normal toward player (back flush on door leaf at y = 0.000, front face at y = -0.011)
//   +Z = world up, height 176 mm [-0.088, +0.088]
//   Glowing touch screen: x in [-0.0385, +0.0385], z in [-0.0795, +0.0795], front face y = -0.0115.
#include "../belt_tests/pin_hand.hpp"
#include "../belt_tests/pin_math.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <limits>
#include <string>
#include <vector>

namespace fs = std::filesystem;
using hand::kChain;
using hand::kDeg;
using hand::kSlotNames;
using hand::kSlots;
using hand::Pose;

static Q qnorm(Q q) {
    double n = std::sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    return n > 1e-12 ? Q{q.x / n, q.y / n, q.z / n, q.w / n} : Q{0, 0, 0, 1};
}

// Build quaternion whose columns (image of local X, Y, Z) are orthonormal right-handed basis (bx, by, bz).
static Q quatFromBasis(V bx, V by, V bz) {
    double m00 = bx.x, m01 = by.x, m02 = bz.x;
    double m10 = bx.y, m11 = by.y, m12 = bz.y;
    double m20 = bx.z, m21 = by.z, m22 = bz.z;
    double tr = m00 + m11 + m22;
    Q q{};
    if (tr > 0.0) {
        double s = std::sqrt(tr + 1.0) * 2.0;
        q = {(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s};
    } else if (m00 > m11 && m00 > m22) {
        double s = std::sqrt(1.0 + m00 - m11 - m22) * 2.0;
        q = {0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s};
    } else if (m11 > m22) {
        double s = std::sqrt(1.0 + m11 - m00 - m22) * 2.0;
        q = {(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s};
    } else {
        double s = std::sqrt(1.0 + m22 - m00 - m11) * 2.0;
        q = {(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s};
    }
    return qnorm(q);
}

// ---------------------------------------------------------------- exact panel + wall SDF

struct PanelGeom {
    double half_w = 0.047;     // 94 mm wide
    double half_h = 0.088;     // 176 mm tall
    double depth = 0.011;      // 11 mm slim profile proud of door leaf (y in [-0.011, 0.0])
    double bevel = 0.0025;     // 2.5 mm corner/edge bevel
    double bar_half_w = 0.0385; // 77 mm wide glowing touch screen
    double bar_half_h = 0.0795; // 159 mm tall glowing touch screen
    double bar_y = -0.0115;    // front face of glowing screen

    // Exact signed distance in panel space (< 0 = inside panel housing OR inside mounting wall y > 0).
    double sdf(V p) const {
        double d_wall = -p.y;
        // Rounded box centered at (0, -depth/2, 0) with half-extents (half_w, depth/2, half_h)
        double r = bevel;
        V c{0.0, -0.5 * depth, 0.0};
        V b{half_w - r, 0.5 * depth - r, half_h - r};
        V q{std::abs(p.x - c.x) - b.x, std::abs(p.y - c.y) - b.y, std::abs(p.z - c.z) - b.z};
        V qp{std::max(q.x, 0.0), std::max(q.y, 0.0), std::max(q.z, 0.0)};
        double outside = std::sqrt(dot(qp, qp));
        double inside = std::min(std::max({q.x, q.y, q.z}), 0.0);
        double d_box = outside + inside - r;
        // Thin glowing bar pad protruding 0.5 mm on front face
        V bc{0.0, -0.5 * (depth + 0.0005), 0.0};
        V bb{bar_half_w, 0.5 * (depth + 0.0005), bar_half_h};
        V bq{std::abs(p.x - bc.x) - bb.x, std::abs(p.y - bc.y) - bb.y, std::abs(p.z - bc.z) - bb.z};
        V bqp{std::max(bq.x, 0.0), std::max(bq.y, 0.0), std::max(bq.z, 0.0)};
        double d_bar = std::sqrt(dot(bqp, bqp)) + std::min(std::max({bq.x, bq.y, bq.z}), 0.0);
        return std::min({d_wall, d_box, d_bar});
    }

    // Distance to the glowing touch bar front surface rectangle at y = bar_y.
    double distToTouchBar(V p) const {
        double dx = std::max(0.0, std::abs(p.x) - bar_half_w);
        double dy = p.y - bar_y;
        double dz = std::max(0.0, std::abs(p.z) - bar_half_h);
        return std::sqrt(dx * dx + dy * dy + dz * dz);
    }
};

// ---------------------------------------------------------------- wrist transform in panel space

// Given a hand's measured palm basis `(pm.d, pm.t, pm.n)` in hand-bone local space, compute `T_hand_in_panel`
// (world=panel transform of the hand bone) so that:
//   - Palm fingers direction `pm.d` tilts `tilt_deg` INTO the panel (`+Y_panel`) from `+Z_panel` (up),
//     plus `yaw_deg` toward center (`+X_panel` for left hand, `-X_panel` for right hand)
//   - Palm normal `pm.n` faces INTO the panel (`+Y_panel`), tilted down by `tilt_deg`
//   - Thumb-side `pm.t` points `+X_panel` for Left (`side=0`) and `-X_panel` for Right (`side=1`)
static T computeHandInPanel(const hand::Palm &pm, int side, double tilt_deg, double yaw_deg, double roll_deg,
                            V wrist_panel_pos) {
    double sgn = (side == 0) ? 1.0 : -1.0; // Left: thumb toward +X; Right: thumb toward -X
    double tr = tilt_deg * kDeg;
    double yr = (yaw_deg * sgn) * kDeg;   // inward yaw: Left tilts +X, Right tilts -X
    double rr = (roll_deg * sgn) * kDeg;

    // Start upright against panel: d0 = +Z, n0 = +Y (into wall), t0 = sgn * +X
    // 1. Tilt fingers into wall around lateral axis (+X): d -> cos(t)*Z + sin(t)*Y, n -> cos(t)*Y - sin(t)*Z
    V d = unit(V{0.0, std::sin(tr), std::cos(tr)});
    V n = unit(V{0.0, std::cos(tr), -std::sin(tr)});
    V t = V{sgn, 0.0, 0.0};

    // 2. Yaw in panel plane (rotate around panel outward axis -Y): positive yr turns +Z toward +X
    Q qy = hand::axisAngle({0.0, -1.0, 0.0}, yr);
    d = unit(rot(qy, d));
    n = unit(rot(qy, n));
    t = unit(rot(qy, t));

    // 3. Subtle forearm roll about finger axis d
    Q qr = hand::axisAngle(d, rr);
    n = unit(rot(qr, n));
    t = unit(rot(qr, t));

    // Re-orthogonalize (d, t, n) preserving exact chirality of hand's palm basis!
    // Left hand (side=0): cross(pm.d, pm.t) == +pm.n (det = +1)
    // Right hand (side=1): cross(pm.d, pm.t) == -pm.n (det = -1)
    V b_hand_z = unit(cross(pm.d, pm.t)); // +pm.n on left, -pm.n on right
    V b_pan_z = (dot(b_hand_z, pm.n) > 0.0) ? n : (n * -1.0);
    // Ensure right-handed orthonormal triples in BOTH spaces:
    V h_x = unit(pm.d);
    V h_y = unit(pm.t - h_x * dot(pm.t, h_x));
    V h_z = unit(cross(h_x, h_y));
    if (dot(h_z, b_hand_z) < 0.0) {
        h_y = h_y * -1.0;
        h_z = h_z * -1.0;
    }

    V p_x = unit(d);
    V p_y = unit(t - p_x * dot(t, p_x));
    V p_z = unit(cross(p_x, p_y));
    if (dot(p_z, b_pan_z) < 0.0) {
        p_y = p_y * -1.0;
        p_z = p_z * -1.0;
    }

    // R_panel_from_hand maps h_i -> p_i: R = P * H^T
    Q q_h = quatFromBasis(h_x, h_y, h_z);
    Q q_p = quatFromBasis(p_x, p_y, p_z);
    Q q_hand_in_panel = qnorm(q_p * inv(q_h));
    return {wrist_panel_pos, q_hand_in_panel};
}

// ---------------------------------------------------------------- software Z-buffer renderer (5-view PPM)

struct Canvas {
    int w, h;
    std::vector<float> rgb, z;
    Canvas(int W, int H) : w(W), h(H), rgb(size_t(W) * H * 3, 0.10f), z(size_t(W) * H, 1e9f) {}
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
        double light = 0.35 + 0.65 * std::abs(dot(nrm, cam.f));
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

static void addBox(std::vector<RTri> &out, V mn, V mx, V col) {
    V p[8] = {
        {mn.x, mn.y, mn.z}, {mx.x, mn.y, mn.z}, {mx.x, mx.y, mn.z}, {mn.x, mx.y, mn.z},
        {mn.x, mn.y, mx.z}, {mx.x, mn.y, mx.z}, {mx.x, mx.y, mx.z}, {mn.x, mx.y, mx.z},
    };
    int faces[6][4] = {
        {0, 1, 5, 4}, {2, 3, 7, 6}, {1, 2, 6, 5}, {3, 0, 4, 7}, {4, 5, 6, 7}, {3, 2, 1, 0},
    };
    for (auto &f : faces) {
        out.push_back({{p[f[0]], p[f[1]], p[f[2]]}, {col, col, col}});
        out.push_back({{p[f[0]], p[f[2]], p[f[3]]}, {col, col, col}});
    }
}

static void writePpm(const fs::path &p, const Canvas &cv) {
    std::ofstream f(p, std::ios::binary);
    f << "P6\n" << cv.w << " " << cv.h << "\n255\n";
    for (float c : cv.rgb)
        f.put(char(std::clamp(int(c * 255.0f), 0, 255)));
}

static void renderPanelPreview(const fs::path &path, const hand::HandMesh &M, const T &handInPanel,
                               const PanelGeom &pg) {
    const int size = 340;
    const int nviews = 5;
    Canvas cv(size * nviews, size);

    const V fingerCols[6] = {
        {0.82, 0.67, 0.56}, // palm
        {0.92, 0.45, 0.40}, // thumb
        {0.95, 0.68, 0.35}, // index
        {0.90, 0.85, 0.40}, // middle
        {0.48, 0.86, 0.52}, // ring
        {0.40, 0.78, 0.92}, // pinky
    };

    std::vector<V> vp(M.sv.size()), vc(M.sv.size());
    for (size_t k = 0; k < M.sv.size(); ++k) {
        if (!M.used[k])
            continue;
        V pw = handInPanel.p + rot(handInPanel.q, M.sv[k]);
        vp[k] = pw;
        double d = pg.sdf(pw);
        vc[k] = (d < -0.0005) ? V{1.0, 0.0, 0.95} : fingerCols[M.group[k]];
    }

    std::vector<RTri> all;
    for (size_t t = 0; t < M.draw.size(); ++t) {
        if (!M.draw[t])
            continue;
        uint32_t i0 = M.tri[t * 3], i1 = M.tri[t * 3 + 1], i2 = M.tri[t * 3 + 2];
        all.push_back({{vp[i0], vp[i1], vp[i2]}, {vc[i0], vc[i1], vc[i2]}});
    }
    // Draw dark housing, bright green screen, and subtle door leaf backing plate
    addBox(all, {-pg.half_w, -pg.depth, -pg.half_h}, {pg.half_w, 0.0, pg.half_h}, {0.22, 0.24, 0.27});
    addBox(all, {-pg.bar_half_w, pg.bar_y - 0.0006, -pg.bar_half_h}, {pg.bar_half_w, -pg.depth, pg.bar_half_h},
           {0.25, 0.98, 0.10});
    addBox(all, {-0.14, 0.0, -0.18}, {0.14, 0.008, 0.14}, {0.16, 0.17, 0.20});

    V center{0.0, -0.055, -0.035};
    // 5 views in panel space (+X right, -Y toward player, +Z up):
    //   0: Player POV (looking into panel along +Y)
    //   1: Right side profile (looking from +X along -X -> clearly shows wrist tilt & fingertip flush contact!)
    //   2: Left side profile (looking from -X along +X -> thumb/pinky clearance!)
    //   3: Top-down (looking from +Z along -Z -> lateral centering on glowing bar!)
    //   4: 3/4 player-POV angle
    const V viewDirs[5] = {
        unit(V{0.0, 1.0, -0.08}),
        unit(V{-1.0, 0.0, 0.0}),
        unit(V{1.0, 0.0, 0.0}),
        unit(V{0.0, 0.08, -1.0}),
        unit(V{-0.55, 0.72, -0.42}),
    };
    const double extents[5] = {0.32, 0.28, 0.28, 0.28, 0.34};
    for (int v = 0; v < nviews; ++v) {
        V f = viewDirs[v];
        V upRef = (std::abs(f.z) > 0.9) ? V{0.0, 1.0, 0.0} : V{0.0, 0.0, 1.0};
        V r = unit(cross(f, upRef));
        V u = unit(cross(r, f));
        Camera cam{center, r, u, f, extents[v]};
        raster(cv, cam, v * size, size, all);
    }
    writePpm(path, cv);
}

// ---------------------------------------------------------------- finger & thumb solvers

static void applyFinger(Pose &pose, const Pose &ref, int f, double abd, double mcp, double pip, double dip) {
    int s1 = kChain[f][1], s2 = kChain[f][2], s3 = kChain[f][3];
    pose[s1] = qnorm(ref[s1] * axis(1, abd) * axis(2, -mcp));
    pose[s2] = qnorm(ref[s2] * axis(2, -pip));
    pose[s3] = qnorm(ref[s3] * axis(2, -dip));
}

struct FingerGoal {
    bool touch_bar;       // index, middle, ring press gently flush on glowing bar; pinky clears slightly back
    double want_abd;
    double want_mcp;
    double want_pip;
    double want_dip;
    double target_gap;    // desired fingertip distance to panel bar (m)
    double contact_w;
    double min_abd, max_abd;
    double min_mcp, max_mcp;
    double min_pip, max_pip;
};

static double evalFinger(const hand::Rig &rig, hand::HandMesh &M, const Pose &base, const Pose &ref, int f,
                         const double x[4], const T &handInPanel, const PanelGeom &pg, const FingerGoal &goal) {
    Pose p = base;
    double abd = std::clamp(x[0], goal.min_abd, goal.max_abd);
    double mcp = std::clamp(x[1], goal.min_mcp, goal.max_mcp);
    double pip = std::clamp(x[2], goal.min_pip, goal.max_pip);
    double dip = std::clamp(x[3], -10.0, 35.0);
    applyFinger(p, ref, f, abd, mcp, pip, dip);
    int g = f + 1;
    M.skin(rig, p, g);

    double min_d = 1e9;
    double min_bar = 1e9;
    double pen_cost = 0.0;
    int pen_count = 0;
    const double margin = 0.0006; // +0.6 mm safety margin -> ZERO penetration!
    for (int k : M.byGroup[g]) {
        V pw = handInPanel.p + rot(handInPanel.q, M.sv[k]);
        double d = pg.sdf(pw);
        if (d < min_d)
            min_d = d;
        if (d < margin) {
            double pen = margin - d;
            pen_cost += 6e5 * pen * pen;
            if (d < 0.0)
                pen_count++;
        }
        if (goal.touch_bar) {
            double db = pg.distToTouchBar(pw);
            if (db < min_bar)
                min_bar = db;
        }
    }
    double worst_pen = std::max(0.0, margin - min_d);
    double score = pen_cost + 8e6 * worst_pen * worst_pen + 0.05 * pen_count;
    if (goal.touch_bar) {
        // Pull the distal fingertip pad flush onto the glowing touch bar!
        double gap = min_bar - goal.target_gap;
        score += goal.contact_w * gap * gap;
    } else {
        // Pinky hovers gently ~6-10 mm off panel surface
        double gap = min_d - goal.target_gap;
        score += goal.contact_w * gap * gap;
    }
    double da = abd - goal.want_abd;
    double dm = mcp - goal.want_mcp;
    double dp = pip - goal.want_pip;
    double dd = dip - goal.want_dip;
    score += 0.0005 * da * da + 0.00025 * dm * dm + 0.00025 * dp * dp + 0.00025 * dd * dd;
    return score;
}

static void solveFinger(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const Pose &ref, int f,
                        const T &handInPanel, const PanelGeom &pg, const FingerGoal &goal) {
    double bestX[4] = {goal.want_abd, goal.want_mcp, goal.want_pip, goal.want_dip};
    double bestS = 1e30;
    for (double abd = goal.min_abd; abd <= goal.max_abd + 0.1; abd += 4.0) {
        for (double mcp = goal.min_mcp; mcp <= goal.max_mcp + 0.1; mcp += 6.0) {
            for (double pip = goal.min_pip; pip <= goal.max_pip + 0.1; pip += 6.0) {
                for (double dip = -6.0; dip <= 24.0; dip += 6.0) {
                    double cand[4] = {abd, mcp, pip, dip};
                    double s = evalFinger(rig, M, pose, ref, f, cand, handInPanel, pg, goal);
                    if (s < bestS) {
                        bestS = s;
                        std::copy_n(cand, 4, bestX);
                    }
                }
            }
        }
    }
    double step[4] = {2.0, 3.0, 3.0, 3.0};
    for (int iter = 0; iter < 5; ++iter) {
        bool improved = true;
        while (improved) {
            improved = false;
            for (int d = 0; d < 4; ++d) {
                for (double dir : {-1.0, 1.0}) {
                    double cand[4];
                    std::copy_n(bestX, 4, cand);
                    cand[d] += dir * step[d];
                    cand[0] = std::clamp(cand[0], goal.min_abd, goal.max_abd);
                    cand[1] = std::clamp(cand[1], goal.min_mcp, goal.max_mcp);
                    cand[2] = std::clamp(cand[2], goal.min_pip, goal.max_pip);
                    cand[3] = std::clamp(cand[3], -10.0, 35.0);
                    double s = evalFinger(rig, M, pose, ref, f, cand, handInPanel, pg, goal);
                    if (s + 1e-10 < bestS) {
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
    std::printf("  finger %d: abd=%+.1f mcp=%+.1f pip=%+.1f dip=%+.1f score=%.6f\n", f, bestX[0], bestX[1], bestX[2],
                bestX[3], bestS);
}

static double evalThumb(const hand::Rig &rig, hand::HandMesh &M, const Pose &base, const hand::Thumb &th,
                        const double p[6], const T &handInPanel, const PanelGeom &pg) {
    Pose pose = base;
    Q q[3];
    th.locals(p, q);
    auto a = th.read(rig, 0, q);
    if (!th.withinHard(a))
        return 1e12;
    // Strict relaxed button-press thumb tucked gently beside palm/index (NOT splayed wide like a high-five!)
    if (a.elev < 6.0 || a.elev > 26.0 || a.away < 15.0 || a.away > 34.0 || a.mcp < 4.0 || a.mcp > 24.0 ||
        a.ip < 0.0 || a.ip > 20.0 || std::abs(a.roll) > 10.0 || std::abs(a.abd - th.mcp0.abd) > 10.0) {
        return 1e11;
    }
    pose[0] = q[0];
    pose[5] = q[1];
    pose[10] = q[2];
    M.skin(rig, pose, 1);

    auto f = hand::fk(rig, 0, pose);
    V tip_panel = handInPanel.p + rot(handInPanel.q, (f.bone[10].p + f.tip[0]) * 0.5);

    double min_d = 1e9;
    double pen_cost = 0.0;
    int pen_count = 0;
    const double margin = 0.0008;
    for (int k : M.byGroup[1]) {
        V pw = handInPanel.p + rot(handInPanel.q, M.sv[k]);
        double d = pg.sdf(pw);
        if (d < min_d)
            min_d = d;
        if (d < margin) {
            double pen = margin - d;
            pen_cost += 6e5 * pen * pen;
            if (d < 0.0)
                pen_count++;
        }
    }
    double worst_pen = std::max(0.0, margin - min_d);
    double score = pen_cost + 8e6 * worst_pen * worst_pen + 0.05 * pen_count + 0.002 * th.strain(a);
    // Keep thumb pad softly grazing/hovering ~8 mm in front of the panel edge
    double d_pad = pg.sdf(tip_panel);
    double gap = d_pad - 0.014;
    score += 35.0 * gap * gap;
    // Prefer natural relaxed thumb tucked gently beside index near (elev=14, away=22, mcp=12, ip=8)
    double e_el = a.elev - 14.0;
    double e_aw = a.away - 22.0;
    double e_mc = a.mcp - 12.0;
    double e_ip = a.ip - 8.0;
    score += 0.0005 * (e_el * e_el + e_aw * e_aw + e_mc * e_mc + e_ip * e_ip);
    return score;
}

static void solveThumb(const hand::Rig &rig, hand::HandMesh &M, Pose &pose, const Pose &seedPose, const T &handInPanel,
                       const PanelGeom &pg) {
    auto th = hand::Thumb::make(rig, 0, seedPose);
    double bestP[6] = {0, 0, 0, 0, 0, 0};
    double bestS = evalThumb(rig, M, pose, th, bestP, handInPanel, pg);
    for (double de = -20; de <= 20; de += 6) {
        for (double da = -20; da <= 20; da += 6) {
            for (double dm = -14; dm <= 16; dm += 6) {
                for (double di = -10; di <= 14; di += 6) {
                    double cand[6] = {de, da, 0.0, dm, 0.0, di};
                    double s = evalThumb(rig, M, pose, th, cand, handInPanel, pg);
                    if (s < bestS) {
                        bestS = s;
                        std::copy_n(cand, 6, bestP);
                    }
                }
            }
        }
    }
    double step[6] = {3.0, 3.0, 2.0, 3.0, 2.0, 3.0};
    for (int iter = 0; iter < 5; ++iter) {
        bool improved = true;
        while (improved) {
            improved = false;
            for (int d = 0; d < 6; ++d) {
                for (double dir : {-1.0, 1.0}) {
                    double cand[6];
                    std::copy_n(bestP, 6, cand);
                    cand[d] += dir * step[d];
                    double s = evalThumb(rig, M, pose, th, cand, handInPanel, pg);
                    if (s + 1e-10 < bestS) {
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
    pose[0] = q[0];
    pose[5] = q[1];
    pose[10] = q[2];
    auto a = th.read(rig, 0, q);
    std::printf("  thumb: elev=%.1f away=%.1f roll=%+.1f mcp=%.1f ip=%.1f score=%.6f\n", a.elev, a.away, a.roll, a.mcp,
                a.ip, bestS);
}

struct Report {
    double min_all_mm = 1e9;
    int pen_total = 0;
    std::array<double, 6> min_grp_mm{};
    std::array<int, 6> pen_grp{};
    std::array<double, 5> tip_bar_mm{};
};

static Report verifyHand(const hand::Rig &rig, hand::HandMesh &M, const Pose &pose, const T &handInPanel,
                         const PanelGeom &pg) {
    M.skin(rig, pose, -1);
    Report r;
    r.min_grp_mm.fill(1e9);
    r.pen_grp.fill(0);
    r.tip_bar_mm.fill(1e9);
    for (int g = 0; g < 6; ++g) {
        for (int k : M.byGroup[g]) {
            V pw = handInPanel.p + rot(handInPanel.q, M.sv[k]);
            double d = pg.sdf(pw);
            r.min_grp_mm[g] = std::min(r.min_grp_mm[g], d * 1000.0);
            r.min_all_mm = std::min(r.min_all_mm, d * 1000.0);
            if (d < 0.0) {
                r.pen_grp[g]++;
                r.pen_total++;
            }
            if (g >= 1) {
                r.tip_bar_mm[g - 1] = std::min(r.tip_bar_mm[g - 1], pg.distToTouchBar(pw) * 1000.0);
            }
        }
    }
    return r;
}

int main(int argc, char **argv) {
    fs::path repo = (argc > 1) ? fs::path(argv[1]) : fs::current_path();
    fs::path outDir = (argc > 2) ? fs::path(argv[2]) : (repo / "scratch/door_pose_bake");
    fs::create_directories(outDir);

    auto rig = hand::Rig::load(repo / "tools/grasp_tests/rig.txt");
    auto ML = hand::HandMesh::load(repo / "tools/grasp_tests/mesh/hand_l.bin", 0, rig);
    auto MR = hand::HandMesh::load(repo / "tools/grasp_tests/mesh/hand_r.bin", 1, rig);

    double errL = ML.bindError(rig);
    double errR = MR.bindError(rig);
    std::printf("Loaded hand_l (bindError=%.4f mm) and hand_r (bindError=%.4f mm)\n", errL * 1000.0, errR * 1000.0);
    if (errL > 0.001 || errR > 0.001) {
        std::cerr << "FATAL: bindError too high!\n";
        return 1;
    }

    auto pmL = hand::measurePalm(rig, 0);
    auto pmR = hand::measurePalm(rig, 1);
    auto refL = rig.reference(0);
    PanelGeom pg;

    // VR door touch wrist ergonomics:
    //   - Hand approaches naturally from its own shoulder side: Left hand angled gently inward-right (-6 deg),
    //     Right hand mirrored inward-left (+6 deg), tilted ~22 deg from panel plane so the FINGER PADS of
    //     Index, Middle, and Ring press naturally flat against the glowing green vertical strip!
    const double tilt_deg = 22.0;
    const double yaw_deg = -6.0;
    const double roll_deg = 3.0;
    V wristL{-0.018, -0.095, -0.140};

    // First auto-tune wristL so at the natural open-finger target pose, Index/Middle/Ring finger pads press right onto bar
    Pose pose = refL;
    applyFinger(pose, refL, 1, 3.0, 2.0, 6.0, 4.0);
    applyFinger(pose, refL, 2, 0.0, 2.0, 6.0, 4.0);
    applyFinger(pose, refL, 3, -2.0, 4.0, 8.0, 6.0);
    applyFinger(pose, refL, 4, -3.0, 14.0, 18.0, 14.0);

    T handL = computeHandInPanel(pmL, 0, tilt_deg, yaw_deg, roll_deg, wristL);
    ML.skin(rig, pose, -1);
    double maxMidY = -1e9;
    for (int k : ML.byGroup[3]) {
        V pw = handL.p + rot(handL.q, ML.sv[k]);
        if (pw.y > maxMidY)
            maxMidY = pw.y;
    }
    auto f0 = hand::fk(rig, 0, pose);
    V midTipW = handL.p + rot(handL.q, f0.tip[2]);
    // Shift wrist so middle finger pad sits flush 1.0 mm off the glowing green bar at x = -2 mm (so index+middle+ring
    // span symmetrically across the 34 mm bar!), z = +24 mm (upper-middle of glowing strip).
    wristL.x += (-0.002 - midTipW.x);
    wristL.y += ((pg.bar_y - 0.0010) - maxMidY);
    wristL.z += (0.024 - midTipW.z);
    handL = computeHandInPanel(pmL, 0, tilt_deg, yaw_deg, roll_deg, wristL);

    std::printf("Tuned Left wrist in panel: p=(%+.5f, %+.5f, %+.5f) q=(%+.6f, %+.6f, %+.6f, %+.6f)\n", handL.p.x,
                handL.p.y, handL.p.z, handL.q.x, handL.q.y, handL.q.z, handL.q.w);

    // Solve all 4 fingers + thumb on real skinned left hand mesh!
    // Fingers neatly together (natural press, NOT splayed high-five!), pads flush against glowing green strip!
    const FingerGoal goals[4] = {
        // Index: adducted neatly toward middle (+abd = toward pinky), pad flush on glowing green bar
        {true, 8.0, 2.0, 8.0, 5.0, 0.0008, 320.0, 2.0, 12.0, -6.0, 20.0, 0.0, 22.0},
        // Middle: primary flush pad contact dead-center on green bar
        {true, 0.0, 2.0, 8.0, 5.0, 0.0008, 340.0, -3.0, 3.0, -6.0, 20.0, 0.0, 22.0},
        // Ring: adducted neatly toward middle (-abd = toward thumb), pad flush on green bar
        {true, -6.5, 4.0, 10.0, 6.0, 0.0008, 320.0, -12.0, -2.0, -6.0, 22.0, 0.0, 24.0},
        // Pinky: adducted gently alongside ring (-abd closes rig's outward splay) & softly curled back off panel
        {false, -11.5, 16.0, 24.0, 16.0, 0.0110, 80.0, -16.0, -6.0, 6.0, 38.0, 8.0, 40.0},
    };
    for (int f = 1; f <= 4; ++f) {
        solveFinger(rig, ML, pose, refL, f, handL, pg, goals[f - 1]);
    }
    solveThumb(rig, ML, pose, refL, handL, pg);

    // Compute exact mirrored Right-hand wrist in panel space (same tilt/yaw/roll with sgn=-1, x mirrored!)
    V wristR{-wristL.x, wristL.y, wristL.z};
    T handR = computeHandInPanel(pmR, 1, tilt_deg, yaw_deg, roll_deg, wristR);

    auto repL = verifyHand(rig, ML, pose, handL, pg);
    auto repR = verifyHand(rig, MR, pose, handR, pg);

    auto printRep = [](const char *tag, const Report &r) {
        std::printf(
            "[%s] pen_total=%d min_all=%.2f mm | grp_min_mm=(palm=%.2f th=%.2f in=%.2f mi=%.2f ri=%.2f pi=%.2f) | "
            "bar_dist_mm=(th=%.1f in=%.1f mi=%.1f ri=%.1f pi=%.1f)\n",
            tag, r.pen_total, r.min_all_mm, r.min_grp_mm[0], r.min_grp_mm[1], r.min_grp_mm[2], r.min_grp_mm[3],
            r.min_grp_mm[4], r.min_grp_mm[5], r.tip_bar_mm[0], r.tip_bar_mm[1], r.tip_bar_mm[2], r.tip_bar_mm[3],
            r.tip_bar_mm[4]);
    };
    printRep("LEFT ", repL);
    printRep("RIGHT", repR);

    renderPanelPreview(outDir / "door_touch_left.ppm", ML, handL, pg);
    renderPanelPreview(outDir / "door_touch_right.ppm", MR, handR, pg);

    // Write Rust pose module data preview JSON/Rust snippet to outDir
    std::ofstream rs(outDir / "door_panel_poses_baked.rs");
    rs << std::fixed << std::setprecision(6);
    rs << "// Auto-generated by tools/door_pose_generator/door_pose_baker.cpp\n";
    rs << "pub(super) const WRIST_IN_PANEL_LEFT_POS: [f64; 3] = [" << handL.p.x << ", " << handL.p.y << ", " << handL.p.z
       << "];\n";
    rs << "pub(super) const WRIST_IN_PANEL_LEFT_ROT: [f64; 4] = [" << handL.q.x << ", " << handL.q.y << ", " << handL.q.z
       << ", " << handL.q.w << "];\n";
    rs << "pub(super) const WRIST_IN_PANEL_RIGHT_POS: [f64; 3] = [" << handR.p.x << ", " << handR.p.y << ", "
       << handR.p.z << "];\n";
    rs << "pub(super) const WRIST_IN_PANEL_RIGHT_ROT: [f64; 4] = [" << handR.q.x << ", " << handR.q.y << ", "
       << handR.q.z << ", " << handR.q.w << "];\n";
    rs << "pub(super) const TOUCH_POSE: &[(&str, [f64; 4])] = &[\n";
    for (int i = 0; i < kSlots; ++i) {
        Q q = qnorm(pose[i]);
        rs << "    (\"Left" << kSlotNames[i] << "\", [" << q.x << ", " << q.y << ", " << q.z << ", " << q.w << "]),\n";
    }
    rs << "];\n";
    std::printf("Wrote previews & Rust pose data to %s\n", outDir.string().c_str());

    if (repL.pen_total > 0 || repR.pen_total > 0) {
        std::cerr << "WARNING: penetration detected! Needs tuning.\n";
        return 2;
    }
    return 0;
}
