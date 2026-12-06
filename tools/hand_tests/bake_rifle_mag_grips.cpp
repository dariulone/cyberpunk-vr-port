// Compiled C++ offline verifier & exporter for `@mag` two-hand holds built from each weapon's
// last magazine-seat frame (`reload_data.json` poseStages[-1] + `*_mag_left_seat.lua` fingers +
// exact REDengine `mag_slot` bone from `.rig` + live `boneBuf` `WR`).
// Preserves the 19 existing 0.1.9 `@mag.ini` untouched and builds & verifies the missing ones
// (LMGs `defender`/`ma70`, `umbra`, `nowaki`, plus candidates `zhuo`/`shingen`/`warden`/`rasetsu`)
// against the real skinned FPP left hand (`hand_l.bin`, bindError = 0.00 mm) and exact weapon meshes.
#include "../belt_tests/pin_hand.hpp"
#include "../belt_tests/pin_math.hpp"
#include "../belt_tests/pin_mesh.hpp"

#include <algorithm>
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
        if (!f) throw std::runtime_error("missing WeaponShapes.bin");
        WeaponShapeLib lib;
        f.seekg(0, std::ios::end);
        lib.bytes.resize(size_t(f.tellg()));
        f.seekg(0, std::ios::beg);
        f.read(reinterpret_cast<char *>(lib.bytes.data()), lib.bytes.size());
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

    bool addMesh(uint64_t h, const T &xf, PinBody &out) const {
        auto it = index.find(h);
        if (it == index.end()) return false;
        const uint8_t *b = bytes.data() + it->second.first;
        float lo[3], step[3];
        std::memcpy(lo, b, 12); std::memcpy(step, b + 12, 12);
        uint16_t nv = 0, nt = 0;
        std::memcpy(&nv, b + 376, 2); std::memcpy(&nt, b + 378, 2);
        std::vector<V> verts(nv);
        size_t p = 380;
        for (uint16_t i = 0; i < nv; ++i) {
            uint16_t q[3]; std::memcpy(q, b + p, 6); p += 6;
            V lv{double(lo[0]) + double(step[0]) * q[0], double(lo[1]) + double(step[1]) * q[1],
                 double(lo[2]) + double(step[2]) * q[2]};
            verts[i] = xf.p + rot(xf.q, lv);
        }
        PinMesh mesh;
        mesh.triangles.reserve(nt);
        for (uint16_t i = 0; i < nt; ++i) {
            uint16_t t[3]; std::memcpy(t, b + p, 6); p += 6;
            if (t[0] >= nv || t[1] >= nv || t[2] >= nv) continue;
            V a = verts[t[0]], bb = verts[t[1]], c = verts[t[2]];
            if (dot(cross(bb - a, c - a), cross(bb - a, c - a)) < 1e-18) continue;
            mesh.triangles.push_back({a, bb, c});
        }
        if (mesh.triangles.empty()) return false;
        mesh.build(0, int(mesh.triangles.size()));
        out.meshes.push_back(std::move(mesh));
        return true;
    }
};

struct Canvas {
    int w, h; std::vector<float> rgb, z;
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

static double distBody(V ptInHand, const PinBody &body, const T &gunInHand) {
    V l = rot(inv(gunInHand.q), ptInHand - gunInHand.p);
    return body.distanceExact(l);
}

static void render4(const fs::path &path, const hand::HandMesh &M, const PinBody &body, const PinBody &magBody,
                    const T &handInWeapon, const T &gunInHand, const std::vector<double> &vDist) {
    const int size = 280;
    Canvas cv(size * 4, size);
    const V fingerCols[6] = {
        {0.82, 0.67, 0.56}, {0.92, 0.45, 0.40}, {0.95, 0.68, 0.35},
        {0.90, 0.85, 0.40}, {0.48, 0.86, 0.52}, {0.40, 0.78, 0.92},
    };
    std::vector<V> vcol(M.sv.size());
    for (size_t k = 0; k < M.sv.size(); ++k) {
        if (!M.used[k]) continue;
        vcol[k] = (vDist[k] < -0.0020) ? V{1.0, 0.0, 0.95} : fingerCols[M.group[k]];
    }
    std::vector<RTri> all;
    for (size_t t = 0; t < M.draw.size(); ++t) {
        if (!M.draw[t]) continue;
        uint32_t i0 = M.tri[t * 3], i1 = M.tri[t * 3 + 1], i2 = M.tri[t * 3 + 2];
        all.push_back({{handInWeapon.p + rot(handInWeapon.q, M.sv[i0]), handInWeapon.p + rot(handInWeapon.q, M.sv[i1]),
                        handInWeapon.p + rot(handInWeapon.q, M.sv[i2])}, {vcol[i0], vcol[i1], vcol[i2]}});
    }
    for (const auto &m : body.meshes)
        for (const auto &tri : m.triangles)
            all.push_back({{tri.a, tri.b, tri.c}, {{0.35, 0.40, 0.46}, {0.35, 0.40, 0.46}, {0.35, 0.40, 0.46}}});
    for (const auto &m : magBody.meshes)
        for (const auto &tri : m.triangles)
            all.push_back({{tri.a, tri.b, tri.c}, {{0.24, 0.58, 0.90}, {0.24, 0.58, 0.90}, {0.24, 0.58, 0.90}}});
    V center = handInWeapon.p + rot(handInWeapon.q, {0.065, 0.0, 0.0});
    struct View { V f, u; double ext; };
    const View views[4] = {
        {unit({ 1.0,  0.0,  0.0}), {0, 0, 1}, 0.40},
        {unit({-1.0,  0.0,  0.0}), {0, 0, 1}, 0.40},
        {unit({ 0.0,  0.0,  1.0}), {0, 1, 0}, 0.36},
        {unit({ 0.55, 0.65, -0.45}), {0, 0, 1}, 0.34},
    };
    for (int v = 0; v < 4; ++v) {
        V f = views[v].f;
        V r = unit(cross(f, views[v].u));
        V u = unit(cross(r, f));
        raster(cv, Camera{center, r, u, f, views[v].ext}, v * size, size, all);
    }
    writePpm(path, cv);
}

static void saveNewIni(const fs::path &path, const std::string &gun, const std::string &poseName, const T &W, const Pose &pose) {
    std::ofstream f(path, std::ios::binary);
    f << std::setprecision(9);
    f << "# CyberpunkVR two-hand grip pose v1\n";
    f << "# Weapon: " << gun << ", its second hold (@mag): the support hand ON THE MAGAZINE. Grip there is the two-hand hold, grip + trigger takes the magazine out (pullTrigger); with no magazine in the well this hold is taken away (mag.holdAlt). The plain " << gun << ".ini is the fore-end.\n";
    f << "# Derived from the last magazine seat frame (reload_data.json poseStages[-1] + " << poseName << ".lua) around the seated magazine bone (mag_slot) over live WeaponRight; verified offline on real hand_l mesh.\n";
    f << "# W px py pz qx qy qz qw        left wrist IN THE RIGHT WRIST'S FRAME\n";
    f << "# F <bone> qx qy qz qw          finger: parent-local rotation only\n";
    Q q = qnorm(W.q);
    f << "W " << W.p.x << " " << W.p.y << " " << W.p.z << " " << q.x << " " << q.y << " " << q.z << " " << q.w << "\n";
    for (int i = 0; i < kSlots; ++i) {
        Q fq = qnorm(pose[i]);
        f << "F Left" << kSlotNames[i] << " " << fq.x << " " << fq.y << " " << fq.z << " " << fq.w << "\n";
    }
}

int main(int argc, char **argv) {
    try {
        auto rig = hand::Rig::load(argv[1]);
        auto M0 = hand::HandMesh::load(argv[2], 0, rig);
        double berr = M0.bindError(rig) * 1000.0;
        std::printf("hand_l bindError=%.2f mm\n", berr);
        if (berr > 1.0) throw std::runtime_error("bindError too high");

        auto lib = WeaponShapeLib::load(argv[3]);
        fs::path dumpsDir = argv[4];
        Json inputs; { std::ifstream f(argv[5]); f >> inputs; }
        fs::path outDir = argv[6];
        fs::create_directories(outDir / "ini");
        fs::create_directories(outDir / "ppm");

        const Pose refPose = rig.reference(0);
        std::vector<Json> reps(inputs.size());

#pragma omp parallel for schedule(dynamic)
        for (int i = 0; i < int(inputs.size()); ++i) {
            const auto &it = inputs[i];
            std::string gun = it.at("gun").get<std::string>();
            bool isLmg = it.at("is_lmg").get<bool>();
            bool hasOrig = it.at("has_orig").get<bool>();
            std::string poseName = it.at("pose_name").get<std::string>();

            hand::HandMesh M = M0;
            Json wsJson; { std::ifstream f(dumpsDir / ("weaponshape_" + gun + ".json")); f >> wsJson; }
            const auto &wr = wsJson.at("weapon_in_right");
            T weaponInRight{{wr[0].get<double>(), wr[1].get<double>(), wr[2].get<double>()},
                            qnorm({wr[3].get<double>(), wr[4].get<double>(), wr[5].get<double>(), wr[6].get<double>()})};

            T magSlot{{it["mag_slot_p"][0].get<double>(), it["mag_slot_p"][1].get<double>(), it["mag_slot_p"][2].get<double>()},
                      qnorm({it["mag_slot_q"][0].get<double>(), it["mag_slot_q"][1].get<double>(), it["mag_slot_q"][2].get<double>(), it["mag_slot_q"][3].get<double>()})};

            PinBody body, magBody;
            std::vector<uint64_t> seen;
            for (const auto &pt : wsJson.at("parts")) {
                uint64_t h = pt.at("hash").get<uint64_t>();
                if (std::find(seen.begin(), seen.end(), h) != seen.end()) continue;
                std::string cl = pt.value("name", "");
                for (auto &c : cl) c = char(std::tolower(c));
                if (cl.find("_led") != std::string::npos) continue;
                T partXf{vec(pt.at("p")), qnorm(quat(pt.at("q")))};
                bool isMagPart = false;
                bool skipPart = false;
                if (isLmg) {
                    if (cl.find("mag_stdr") != std::string::npos || cl.find("mag_std_") != std::string::npos) isMagPart = true;
                } else {
                    if (cl.find("mag_std_") != std::string::npos) isMagPart = true;
                    else if (cl.find("mag_stdr") != std::string::npos) skipPart = true;
                }
                if (skipPart) continue;
                if (isMagPart) {
                    // Transform magazine mesh into the weapon's real `mag_slot` bone frame!
                    T xf = isLmg ? partXf : compose(magSlot, partXf);
                    if (lib.addMesh(h, xf, magBody)) seen.push_back(h);
                } else {
                    if (lib.addMesh(h, partXf, body)) seen.push_back(h);
                }
            }

            const auto &wv = it.at("W_use");
            T W{{wv[0].get<double>(), wv[1].get<double>(), wv[2].get<double>()},
                qnorm({wv[3].get<double>(), wv[4].get<double>(), wv[5].get<double>(), wv[6].get<double>()})};

            Pose pose = refPose;
            const auto &fmap = it.at("fingers");
            for (int s = 0; s < kSlots; ++s) {
                std::string key = std::string("Left") + kSlotNames[s];
                if (fmap.contains(key)) {
                    const auto &fq = fmap.at(key);
                    pose[s] = qnorm({fq[0].get<double>(), fq[1].get<double>(), fq[2].get<double>(), fq[3].get<double>()});
                }
            }

            T handInWeapon = compose(invT(weaponInRight), W);
            T gunInHand = invT(handInWeapon);
            M.skin(rig, pose);

            std::vector<double> vDist(M.sv.size(), 1e9);
            double palmMag = 1e9, worstMag = 1e9, worstBody = 1e9;
            int insMag = 0, insBody = 0;
            for (int g = 0; g < 6; ++g)
                for (int k : M.byGroup[g]) {
                    double dm = magBody.meshes.empty() ? 1e9 : distBody(M.sv[k], magBody, gunInHand);
                    double db = body.meshes.empty() ? 1e9 : distBody(M.sv[k], body, gunInHand);
                    double d = std::min(dm, db);
                    vDist[k] = d;
                    if (g == 0 && dm < palmMag) palmMag = dm;
                    if (dm < worstMag) worstMag = dm;
                    if (db < worstBody) worstBody = db;
                    if (dm < -0.0020) ++insMag;
                    if (db < -0.0020) ++insBody;
                }

            fs::path iniOut = outDir / "ini" / ("CyberpunkVR_TwoHandGrip_" + gun + "@mag.ini");
            if (hasOrig) {
                std::ofstream f(iniOut, std::ios::binary);
                f << it.at("orig_ini").get<std::string>();
            } else {
                saveNewIni(iniOut, gun, poseName, W, pose);
            }
            render4(outDir / "ppm" / (gun + "_mag.ppm"), M, body, magBody, handInWeapon, gunInHand, vDist);

            reps[i] = {{"gun", gun}, {"orig", hasOrig}, {"is_lmg", isLmg},
                       {"palm_mag_mm", std::round(palmMag * 10000.0) / 10.0},
                       {"worst_mag_mm", std::round(worstMag * 10000.0) / 10.0}, {"ins_mag", insMag},
                       {"worst_body_mm", std::round(worstBody * 10000.0) / 10.0}, {"ins_body", insBody}};
#pragma omp critical
            {
                std::printf("%-11s [%s] | palm_mag=%+5.1fmm | mag=%+5.1fmm(%3dv) | body=%+5.1fmm(%3dv)\n",
                            gun.c_str(), hasOrig ? "ORIG" : "NEW ",
                            palmMag * 1000.0, worstMag * 1000.0, insMag, worstBody * 1000.0, insBody);
                std::fflush(stdout);
            }
        }

        Json arr = Json::array();
        for (const auto &r : reps) if (!r.is_null()) arr.push_back(r);
        std::ofstream of(outDir / "mag_verify_audit.json");
        of << std::setw(2) << arr << "\n";
        std::printf("[DONE] Verified %zu @mag grips.\n", arr.size());
        return 0;
    } catch (const std::exception &e) {
        std::fprintf(stderr, "ERROR: %s\n", e.what());
        return 1;
    }
}
