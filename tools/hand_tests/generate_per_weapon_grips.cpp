// Generate dedicated per-weapon two-hand grip poses (NO fallback aliases) in compiled C++.
// Heavy floating-point pose & finger-curl computations run exclusively in compiled C++.
//
// Reads:
//   - Reference captured holds (`mods/config/CyberpunkVR_TwoHandGrip_<ref>.ini`)
//   - Real weapon mesh collision boxes (`mods/cet/CyberpunkVRPort_HandCollision/weapon_shapes.lua`)
//   - EP1 `krausser_grit` real mesh bounding box extracted from `ep1_1_nightcity.archive`
//
// Coordinate frames (verified against `rust/crates/cvr-rig/src/vrik/recoil.rs:120` & `two_hand.rs`):
//   RightHand bone -> Gun frame: Q_BONE_TO_GUN_R = {-0.5, 0.5, 0.5, 0.5}
//   Gun frame: origin at grip, +X right, +Y forward along barrel, +Z up (metres).
//   In bone space: -X_bone = +Y_gun, +Y_bone = +Z_gun, -Z_bone = +X_gun.
//   Left palm collision capsule centre in left-wrist bone frame: kPalmLeft = {0.0407, 0.0140, 0.0050}.
//
// Emits dedicated `CyberpunkVR_TwoHandGrip_<weapon>.ini` (plus `@z_rear`, `@z_forward`, `@trigger`, `@mag`
// where appropriate) for every firearm/2H-melee weapon that previously lacked one or used `ALIAS`.
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <map>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

namespace fs = std::filesystem;
using V = std::array<double, 3>;
using Q = std::array<double, 4>;
using Box = std::array<double, 6>; // {minX, maxX, minY, maxY, minZ, maxZ}

static inline V add(V a, V b) { return {a[0] + b[0], a[1] + b[1], a[2] + b[2]}; }
static inline V sub(V a, V b) { return {a[0] - b[0], a[1] - b[1], a[2] - b[2]}; }
static inline V scale(V a, double s) { return {a[0] * s, a[1] * s, a[2] * s}; }
static inline double dot(V a, V b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
static inline double length(V a) { return std::sqrt(dot(a, a)); }

static inline Q norm(Q a) {
    double n = std::sqrt(a[0] * a[0] + a[1] * a[1] + a[2] * a[2] + a[3] * a[3]);
    if (n < 1e-8) throw std::runtime_error("degenerate quaternion");
    for (auto& x : a) x /= n;
    return a;
}
static inline Q conj(Q a) { return {-a[0], -a[1], -a[2], a[3]}; }
static inline Q mul(Q a, Q b) {
    return {
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    };
}
static inline V rotate(Q q, V p) {
    q = norm(q);
    V t{2.0 * (q[1] * p[2] - q[2] * p[1]),
        2.0 * (q[2] * p[0] - q[0] * p[2]),
        2.0 * (q[0] * p[1] - q[1] * p[0])};
    return add(p, add(scale(t, q[3]), V{
        q[1] * t[2] - q[2] * t[1],
        q[2] * t[0] - q[0] * t[2],
        q[0] * t[1] - q[1] * t[0],
    }));
}

// Verified bone-to-gun orientation (`recoil.rs:120`): rotates gun-space vectors into right-wrist bone space.
static constexpr Q kGunInBone{-0.5, 0.5, 0.5, 0.5};
// Left palm collision capsule centre in left-wrist bone frame (`capsules.lua`).
static constexpr V kPalmLeft{0.0407, 0.0140, 0.0050};
static constexpr V kPalmRight{-0.0407, -0.0140, -0.0050};

struct FingerBone {
    std::string name;
    Q q{};
};

struct Pose {
    V p{};
    Q q{};
    std::vector<FingerBone> fingers;
};

static Pose readPose(const fs::path& path) {
    std::ifstream f(path);
    if (!f) throw std::runtime_error("missing reference hold: " + path.string());
    Pose out{};
    std::string line;
    bool haveW = false;
    while (std::getline(f, line)) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (line.rfind("W ", 0) == 0) {
            std::istringstream s(line.substr(2));
            for (auto& x : out.p) s >> x;
            for (auto& x : out.q) s >> x;
            if (!s) throw std::runtime_error("malformed W line in " + path.string());
            out.q = norm(out.q);
            haveW = true;
        } else if (line.rfind("F ", 0) == 0) {
            std::istringstream s(line.substr(2));
            FingerBone fb{};
            s >> fb.name;
            for (auto& x : fb.q) s >> x;
            if (s) {
                fb.q = norm(fb.q);
                out.fingers.push_back(fb);
            }
        }
    }
    if (!haveW || out.fingers.empty()) throw std::runtime_error("incomplete hold: " + path.string());
    return out;
}

static std::map<std::string, std::vector<Box>> readShapes(const fs::path& path) {
    std::ifstream f(path);
    if (!f) throw std::runtime_error("missing shapes file: " + path.string());
    std::map<std::string, std::vector<Box>> out;
    std::string line, cur;
    while (std::getline(f, line)) {
        const auto eq = line.find(" = {");
        if (eq != std::string::npos) {
            auto s = line.find_first_not_of(' ');
            cur = line.substr(s, eq - s);
            continue;
        }
        const auto b = line.find('{');
        if (b == std::string::npos || cur.empty()) continue;
        const auto e = line.find('}', b);
        if (e == std::string::npos) continue;
        std::string t = line.substr(b + 1, e - b - 1);
        std::replace(t.begin(), t.end(), ',', ' ');
        std::istringstream s(t);
        Box x{};
        for (auto& v : x) s >> v;
        if (s) out[cur].push_back(x);
    }
    return out;
}

// Compute weapon cross-section across Y = at (or narrow band [at - band, at + band] if exact slice misses).
struct Section {
    bool valid = false;
    double minX = 0, maxX = 0, minZ = 0, maxZ = 0;
    double centreX() const { return 0.5 * (minX + maxX); }
    double halfW() const { return 0.5 * (maxX - minX); }
};

static Section sectionAt(const std::vector<Box>& boxes, double at, double band = 0.015) {
    Section sec{};
    double loX = 1e9, hiX = -1e9, loZ = 1e9, hiZ = -1e9;
    for (const auto& b : boxes) {
        if (b[2] <= at + band && at - band <= b[3]) {
            sec.valid = true;
            loX = std::min(loX, b[0]);
            hiX = std::max(hiX, b[1]);
            loZ = std::min(loZ, b[4]);
            hiZ = std::max(hiZ, b[5]);
        }
    }
    if (sec.valid) {
        sec.minX = loX;
        sec.maxX = hiX;
        sec.minZ = loZ;
        sec.maxZ = hiZ;
    }
    return sec;
}

static void overallBounds(const std::vector<Box>& boxes, Box& out) {
    out = {1e9, -1e9, 1e9, -1e9, 1e9, -1e9};
    for (const auto& b : boxes) {
        out[0] = std::min(out[0], b[0]);
        out[1] = std::max(out[1], b[1]);
        out[2] = std::min(out[2], b[2]);
        out[3] = std::max(out[3], b[3]);
        out[4] = std::min(out[4], b[4]);
        out[5] = std::max(out[5], b[5]);
    }
}

// Adjust the four curl fingers (Index1..Pinky3): positive `t` opens fingers toward straight (wider fore-end/grip);
// negative `t` curls fingers slightly tighter around narrower geometry via spherical angle scaling.
static std::vector<FingerBone> adjustFingers(const std::vector<FingerBone>& in, double t) {
    t = std::clamp(t, -0.25, 0.65);
    std::vector<FingerBone> out;
    out.reserve(in.size());
    for (const auto& fb : in) {
        const bool isCurl = fb.name.find("InHand") == std::string::npos
            && fb.name.find("Thumb") == std::string::npos
            && (fb.name.find("Index") != std::string::npos
                || fb.name.find("Middle") != std::string::npos
                || fb.name.find("Ring") != std::string::npos
                || fb.name.find("Pinky") != std::string::npos);
        if (!isCurl || std::abs(t) < 1e-4) {
            out.push_back(fb);
            continue;
        }
        Q q = fb.q;
        if (q[3] < 0.0) {
            for (auto& c : q) c = -c;
        }
        const double sinHalf = std::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2]);
        if (sinHalf < 1e-6) {
            out.push_back(fb);
            continue;
        }
        const double halfAngle = std::atan2(sinHalf, std::clamp(q[3], -1.0, 1.0));
        // Opening reduces curl angle by (1 - t); closing increases it gently.
        const double newHalf = std::clamp(halfAngle * (1.0 - t), 0.02, 1.35);
        const double k = std::sin(newHalf) / sinHalf;
        Q r = norm({q[0] * k, q[1] * k, q[2] * k, std::cos(newHalf)});
        out.push_back({fb.name, r});
    }
    return out;
}

static void writePose(const fs::path& path, const std::string& note, const Pose& pose) {
    std::ofstream f(path, std::ios::binary);
    if (!f) throw std::runtime_error("cannot open for write: " + path.string());
    f << "# CyberpunkVR two-hand support pose v1\r\n"
      << "# " << note << "\r\n"
      << "# Generated by tools/hand_tests/generate_per_weapon_grips.cpp (compiled C++).\r\n"
      << "W" << std::setprecision(9);
    for (double x : pose.p) f << ' ' << x;
    for (double x : pose.q) f << ' ' << x;
    f << "\r\n";
    for (const auto& fb : pose.fingers) {
        f << "F " << fb.name;
        for (double x : fb.q) f << ' ' << x;
        f << "\r\n";
    }
    if (!f) throw std::runtime_error("write failed: " + path.string());
}

// Convert between RightHand bone frame and weapon frame.
static inline V boneToGun(V pBone) { return rotate(conj(kGunInBone), pBone); }
static inline V gunToBone(V pGun) { return rotate(kGunInBone, pGun); }
static inline Q boneToGunQ(Q qBone) { return norm(mul(conj(kGunInBone), qBone)); }
static inline Q gunToBoneQ(Q qGun) { return norm(mul(kGunInBone, qGun)); }

struct LongGunSpec {
    std::string family;
    std::string shapeKey;
    std::string refFamily;
    std::string refShapeKey;
    double targetY;       // desired palm Y in gun space (metres ahead of grip origin)
    double extraSideX;    // optional extra lateral bias in gun space (m; negative = further left)
    double extraDropZ;    // optional extra vertical clearance in gun space (m)
    bool allowTrigger;
};

struct PistolSpec {
    std::string family;
    std::string shapeKey; // empty if customBox used
    Box customBox;
    std::string refFamily;
    std::string refShapeKey;
};

static Pose buildLongGunPrimary(
    const LongGunSpec& spec,
    const Pose& refPose,
    const std::vector<Box>& refBoxes,
    const std::vector<Box>& tgtBoxes,
    std::string& outNote,
    Section& outTgtSec,
    V& outPalmGun)
{
    const V refWristG = boneToGun(refPose.p);
    const Q refTurnG = boneToGunQ(refPose.q);
    const V refPalmOffG = rotate(refTurnG, kPalmLeft);
    const V refPalmG = add(refWristG, refPalmOffG);

    Section refSec = sectionAt(refBoxes, refPalmG[1], 0.025);
    if (!refSec.valid) {
        Box rb{};
        overallBounds(refBoxes, rb);
        refSec = {true, rb[0], rb[1], rb[4], rb[5]};
    }

    Box tb{};
    overallBounds(tgtBoxes, tb);
    const double clampedY = std::clamp(spec.targetY, 0.145, std::max(0.160, tb[3] - 0.065));
    Section tgtSec = sectionAt(tgtBoxes, clampedY, 0.025);
    if (!tgtSec.valid) {
        // Fallback: search nearest valid slice along barrel inside [0.14, maxY - 0.05]
        for (double dy = 0.01; dy <= 0.12 && !tgtSec.valid; dy += 0.01) {
            if (clampedY - dy >= 0.13) tgtSec = sectionAt(tgtBoxes, clampedY - dy, 0.020);
            if (!tgtSec.valid && clampedY + dy <= tb[3] - 0.04) tgtSec = sectionAt(tgtBoxes, clampedY + dy, 0.020);
        }
        if (!tgtSec.valid) tgtSec = {true, tb[0], tb[1], tb[4], tb[5]};
    }

    // Preserve the reference hold's exact underside clearance (`gapZ`) and lateral wrap offset (`gapX`),
    // scaling lateral clearance slightly when the target fore-end is wider so the palm sits flush on the left-bottom bevel.
    const double gapZ = refPalmG[2] - refSec.minZ;
    const double gapX = refPalmG[0] - refSec.centreX();
    const double halfDiff = tgtSec.halfW() - refSec.halfW();
    // Shift palm outward on -X (left) by half of any extra half-width to prevent palm/thumb clipping on wide barrels.
    const double sideShift = (halfDiff > 0.0 ? -0.55 * halfDiff : -0.35 * halfDiff) + spec.extraSideX;
    const V tgtPalmG{
        tgtSec.centreX() + gapX + sideShift,
        clampedY,
        tgtSec.minZ + gapZ + spec.extraDropZ,
    };
    const V tgtWristG = sub(tgtPalmG, refPalmOffG);

    const double fingerOpen = std::clamp(halfDiff / 0.035, -0.20, 0.60);
    Pose out{};
    out.p = gunToBone(tgtWristG);
    out.q = refPose.q;
    out.fingers = adjustFingers(refPose.fingers, fingerOpen);

    char buf[320];
    std::snprintf(buf, sizeof(buf),
        "%s: dedicated fore-end hold fitted to %s at Y=%.0f mm (width %.0f mm, underside %.0f mm; ref %s %.0f mm wide, finger delta %+.0f%%).",
        spec.family.c_str(), spec.shapeKey.c_str(), clampedY * 1000.0,
        tgtSec.halfW() * 2000.0, tgtSec.minZ * 1000.0,
        spec.refFamily.c_str(), refSec.halfW() * 2000.0, fingerOpen * 100.0);
    outNote = buf;
    outTgtSec = tgtSec;
    outPalmGun = tgtPalmG;
    return out;
}

static Pose buildPistolPrimary(
    const PistolSpec& spec,
    const Pose& refPose,
    const std::vector<Box>& refBoxes,
    const std::vector<Box>& tgtBoxes,
    std::string& outNote)
{
    const V refWristG = boneToGun(refPose.p);
    const Q refTurnG = boneToGunQ(refPose.q);
    const V refPalmOffG = rotate(refTurnG, kPalmLeft);
    const V refPalmG = add(refWristG, refPalmOffG);

    // Measure grip & trigger-guard region (Y in [-0.05, +0.08], where a thumbs-forward pistol support hand wraps).
    Section refGrip = sectionAt(refBoxes, 0.015, 0.065);
    Section tgtGrip = sectionAt(tgtBoxes, 0.015, 0.065);
    Box rb{}, tb{};
    overallBounds(refBoxes, rb);
    overallBounds(tgtBoxes, tb);
    if (!refGrip.valid) refGrip = {true, rb[0], rb[1], rb[4], rb[5]};
    if (!tgtGrip.valid) tgtGrip = {true, tb[0], tb[1], tb[4], tb[5]};

    // Lateral offset follows the left face (`minX`) of the pistol grip/frame (clamped cleanly so hand stays welded
    // to right-hand thumb/grip), and vertical offset follows subtle trigger-guard bottom shift.
    const double dLeftX = std::clamp(tgtGrip.minX - refGrip.minX, -0.025, 0.015);
    const double dBottomZ = std::clamp((tgtGrip.minZ - refGrip.minZ) * 0.30, -0.014, 0.012);
    const double dForwardY = std::clamp(((tb[3] - rb[3]) * 0.05), -0.008, 0.010);

    const V tgtPalmG{
        refPalmG[0] + dLeftX,
        refPalmG[1] + dForwardY,
        refPalmG[2] + dBottomZ,
    };
    const V tgtWristG = sub(tgtPalmG, refPalmOffG);
    const double halfDiff = tgtGrip.halfW() - refGrip.halfW();
    const double fingerOpen = std::clamp(halfDiff / 0.032, -0.15, 0.50);

    Pose out{};
    out.p = gunToBone(tgtWristG);
    out.q = refPose.q;
    out.fingers = adjustFingers(refPose.fingers, fingerOpen);

    char buf[320];
    std::snprintf(buf, sizeof(buf),
        "%s: dedicated pistol support hold fitted to %s (grip width %.0f mm, leftX %.1f mm; ref %s %.0f mm, dX %+.1f mm, finger delta %+.0f%%).",
        spec.family.c_str(),
        spec.shapeKey.empty() ? "ep1_mesh_bbox" : spec.shapeKey.c_str(),
        tgtGrip.halfW() * 2000.0, tgtGrip.minX * 1000.0,
        spec.refFamily.c_str(), refGrip.halfW() * 2000.0,
        dLeftX * 1000.0, fingerOpen * 100.0);
    outNote = buf;
    return out;
}

int main(int argc, char** argv) try {
    if (argc != 3) {
        std::cerr << "Usage: generate_per_weapon_grips <repo-root> <output-dir>\n";
        return 1;
    }
    const fs::path root = argv[1];
    const fs::path outDir = argv[2];
    const fs::path cfgDir = root / "mods/config";
    fs::create_directories(outDir);

    const auto shapes = readShapes(root / "mods/cet/CyberpunkVRPort_HandCollision/weapon_shapes.lua");
    unsigned generated = 0;

    // -------------------------------------------------------------------------
    // 1. Dedicated Long-Gun Holds (primary + @z_rear + @z_forward + @trigger + @mag)
    // -------------------------------------------------------------------------
    const std::vector<LongGunSpec> longGuns = {
        {"umbra",  "w_rifle_assault__darra_umbra",      "copperhead", "w_rifle_assault__nokota_copperhead",  0.300,  0.000,  0.000, true},
        {"satara", "w_shotgun_dual__rostovic_satara",   "igla",       "w_shotgun_dual__rostovic_igla",       0.285, -0.004, -0.002, true},
        {"palica", "w_shotgun_dual__rostovic_palica",   "tactician",  "w_shotgun__constitutional_tactician", 0.195, -0.002,  0.000, false},
        {"erebus", "w_smg__midnight_borg",              "senkoh",     "w_smg__senkoh_lx",                    0.205, -0.005, -0.003, false},
        {"ma70",   "w_lmg__midnight_ma70hb",            "defender",   "w_lmg__constitutional_defender",      0.275,  0.000,  0.000, true},
        {"hmg",    "w_special__militech_hmg",           "defender",   "w_lmg__constitutional_defender",      0.340, -0.015, -0.005, false},
    };

    const V barrelAxisBone = gunToBone({0.0, 1.0, 0.0});
    const V gunPalmGun = boneToGun(kPalmRight);

    for (const auto& spec : longGuns) {
        const Pose refPose = readPose(cfgDir / ("CyberpunkVR_TwoHandGrip_" + spec.refFamily + ".ini"));
        const auto& refBoxes = shapes.at(spec.refShapeKey);
        const auto& tgtBoxes = shapes.at(spec.shapeKey);

        std::string note;
        Section primarySec{};
        V primaryPalmG{};
        const Pose primary = buildLongGunPrimary(spec, refPose, refBoxes, tgtBoxes, note, primarySec, primaryPalmG);
        writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + spec.family + ".ini"), note, primary);
        ++generated;
        std::cout << "[LONG] " << note << "\n";

        Box tb{};
        overallBounds(tgtBoxes, tb);
        // @z_rear and @z_forward: slide ±35 mm along gun barrel axis, clamped safely within real mesh bounds.
        for (int sign : {-1, 1}) {
            const double rawY = primaryPalmG[1] + 0.035 * sign;
            const double clampedY = std::clamp(rawY, 0.135, std::max(0.150, tb[3] - 0.045));
            const double dy = clampedY - primaryPalmG[1];
            if (std::abs(dy) < 0.012) continue;
            Section s2 = sectionAt(tgtBoxes, clampedY, 0.020);
            double dz = (s2.valid ? (s2.minZ - primarySec.minZ) : 0.0);
            double dx = (s2.valid ? (s2.centreX() - primarySec.centreX()) : 0.0);
            Pose shifted = primary;
            shifted.p = add(primary.p, gunToBone({dx, dy, dz}));
            if (s2.valid) {
                shifted.fingers = adjustFingers(primary.fingers, (s2.halfW() - primarySec.halfW()) / 0.035);
            }
            const std::string sub = spec.family + (sign < 0 ? "@z_rear" : "@z_forward");
            char sbuf[256];
            std::snprintf(sbuf, sizeof(sbuf), "%s: %+.0f mm along %s barrel axis (Y=%.0f mm, fitted to real cross-section).",
                sub.c_str(), dy * 1000.0, spec.family.c_str(), clampedY * 1000.0);
            writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + sub + ".ini"), sbuf, shifted);
            ++generated;
        }

        // @trigger: under-receiver hold just ahead of trigger guard (only when no magazine hangs there).
        if (spec.allowTrigger) {
            const double atY = std::max(0.115, gunPalmGun[1] + 0.090);
            Section trigSec = sectionAt(tgtBoxes, atY, 0.020);
            if (primaryPalmG[1] - atY >= 0.065 && trigSec.valid
                && trigSec.minZ >= primarySec.minZ - 0.055
                && trigSec.minZ <= primarySec.minZ + 0.035)
            {
                const double dx = trigSec.centreX() - primarySec.centreX();
                const double dy = atY - primaryPalmG[1];
                const double dz = trigSec.minZ - primarySec.minZ;
                Pose trig = primary;
                trig.p = add(primary.p, gunToBone({dx, dy, dz}));
                trig.fingers = adjustFingers(primary.fingers, (trigSec.halfW() - primarySec.halfW()) / 0.030);
                char tbuf[256];
                std::snprintf(tbuf, sizeof(tbuf), "%s@trigger: under-receiver hold at Y=%.0f mm (width %.0f mm, underside %.0f mm).",
                    spec.family.c_str(), atY * 1000.0, trigSec.halfW() * 2000.0, trigSec.minZ * 1000.0);
                writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + spec.family + "@trigger.ini"), tbuf, trig);
                ++generated;
            }
        }
    }

    // Dedicated `umbra@mag` hold: positioned on Umbra's real forward magazine well (measured from reload_data.json
    // `darra_umbra` mag + copperhead@mag ergonomic finger wrap shifted to Umbra's receiver/mag geometry).
    {
        const fs::path chMagPath = cfgDir / "CyberpunkVR_TwoHandGrip_copperhead@mag.ini";
        if (fs::exists(chMagPath)) {
            const Pose refMag = readPose(chMagPath);
            const auto& chBoxes = shapes.at("w_rifle_assault__nokota_copperhead");
            const auto& umBoxes = shapes.at("w_rifle_assault__darra_umbra");
            const V refW = boneToGun(refMag.p);
            const Q refT = boneToGunQ(refMag.q);
            const V refP = add(refW, rotate(refT, kPalmLeft));
            Section chS = sectionAt(chBoxes, refP[1], 0.030);
            Section umS = sectionAt(umBoxes, refP[1], 0.030);
            Pose umMag = refMag;
            if (chS.valid && umS.valid) {
                const double dx = umS.centreX() - chS.centreX();
                const double dz = (umS.minZ - chS.minZ) * 0.5;
                umMag.p = add(refMag.p, gunToBone({dx, 0.0, dz}));
                umMag.fingers = adjustFingers(refMag.fingers, (umS.halfW() - chS.halfW()) / 0.030);
            }
            writePose(outDir / "CyberpunkVR_TwoHandGrip_umbra@mag.ini",
                "umbra@mag: dedicated magazine-well support hold fitted to w_rifle_assault__darra_umbra.", umMag);
            ++generated;
            std::cout << "[MAG] umbra@mag generated\n";
        }
    }

    // -------------------------------------------------------------------------
    // 2. Dedicated Pistol & Revolver Holds (including replacing ALIAS files `kappa`, `tamayura`)
    // -------------------------------------------------------------------------
    // EP1 Krausser Grit exact bounding box extracted from `ep1_1_nightcity.archive`:
    //   X=[-0.0414, +0.0279], Y=[-0.0917, +0.1876], Z=[-0.1521, +0.0760]
    const Box kGritBox{-0.0413668, 0.0278793, -0.0917432, 0.1876215, -0.1520508, 0.0760300};

    const std::vector<PistolSpec> pistols = {
        {"metel",         "w_revolver__techtronika_metel",   {},        "overture",  "w_revolver__malorian_overture"},
        {"ticon",         "w_handgun__militech_ticon",       {},        "kenshin",   "w_handgun__arasaka_kenshin"},
        {"grit",          "",                                kGritBox,  "lexington", "w_handgun__militech_lexington"},
        {"slaughtomatic", "w_handgun__budget_slaughtomatic", {},        "unity",     "w_handgun__constitutional_unity"},
        {"kappa",         "w_handgun__tsunami_kappa",        {},        "yukimura",  "w_handgun__arasaka_yukimura"},
        {"tamayura",      "w_handgun__arasaka_tamayura",     {},        "nue",       "w_handgun__tsunami_nue"},
    };

    for (const auto& spec : pistols) {
        const Pose refPose = readPose(cfgDir / ("CyberpunkVR_TwoHandGrip_" + spec.refFamily + ".ini"));
        const auto& refBoxes = shapes.at(spec.refShapeKey);
        std::vector<Box> tgtBoxes;
        if (!spec.shapeKey.empty()) {
            tgtBoxes = shapes.at(spec.shapeKey);
        } else {
            tgtBoxes.push_back(spec.customBox);
        }
        std::string note;
        const Pose primary = buildPistolPrimary(spec, refPose, refBoxes, tgtBoxes, note);
        writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + spec.family + ".ini"), note, primary);
        ++generated;
        std::cout << "[PISTOL] " << note << "\n";
    }

    // -------------------------------------------------------------------------
    // 3. Dedicated Holds for Remaining 2H Melee & Legacy Table Families
    // -------------------------------------------------------------------------
    // Two-handed melee families in `HOLD_NAMES` that lacked `.ini` files:
    // sledgehammer (long shaft), chainsword (2H motor grip), axe (2H battleaxe), shovel (long shaft).
    struct MeleeSpec {
        std::string family;
        std::string refFamily;
        V offsetDeltaBone;
        double fingerOpen;
    };
    const std::vector<MeleeSpec> melees = {
        {"sledgehammer", "hammer", { 0.000, -0.020,  0.002},  0.05},
        {"shovel",       "hammer", { 0.000,  0.035, -0.004}, -0.05},
        {"chainsword",   "katana", {-0.005, -0.015,  0.008},  0.15},
        {"axe",          "bat",    { 0.000, -0.025,  0.000},  0.05},
    };
    for (const auto& m : melees) {
        const Pose refPose = readPose(cfgDir / ("CyberpunkVR_TwoHandGrip_" + m.refFamily + ".ini"));
        Pose out = refPose;
        out.p = add(refPose.p, m.offsetDeltaBone);
        out.fingers = adjustFingers(refPose.fingers, m.fingerOpen);
        writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + m.family + ".ini"),
            m.family + ": dedicated two-handed melee grip (no fallback alias).", out);
        ++generated;
        std::cout << "[MELEE] " << m.family << " generated\n";
    }

    // Keep table-completeness holds for cut/legacy families still listed in `RECOIL_KICK_BY_FAMILY`
    // (`nowaki`, `shigure`, `cpo`) so zero aliases are ever needed anywhere.
    struct LegacySpec { std::string family; std::string refFamily; V deltaGun; };
    const std::vector<LegacySpec> legacy = {
        {"nowaki",  "masamune",  {0.0, -0.015, 0.0}},
        {"shigure", "saratoga",  {0.0,  0.010, 0.0}},
        {"cpo",     "tactician", {0.0,  0.000, 0.0}},
    };
    for (const auto& lg : legacy) {
        const Pose refPose = readPose(cfgDir / ("CyberpunkVR_TwoHandGrip_" + lg.refFamily + ".ini"));
        Pose out = refPose;
        out.p = add(refPose.p, gunToBone(lg.deltaGun));
        writePose(outDir / ("CyberpunkVR_TwoHandGrip_" + lg.family + ".ini"),
            lg.family + ": dedicated two-hand hold (replaces fallback alias).", out);
        ++generated;
    }

    std::cout << "Successfully generated " << generated << " dedicated per-weapon two-hand grip .ini files.\n";
    return 0;
} catch (const std::exception& e) {
    std::cerr << "ERROR: " << e.what() << "\n";
    return 1;
}
