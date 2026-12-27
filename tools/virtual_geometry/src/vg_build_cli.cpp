// CyberpunkVRPort Virtual Geometry -- Compiled C++20 Meshlet/DAG/Page Builder CLI (`vg_build.exe`)
// Invoked offline or asynchronously by the Rust runtime worker to build versioned .cvg disk caches.
// Supports:
//   vg_build --bench-configs <out_csv>     Compare 64/64, 64/124, 128/128 cluster configs & 32/64/128 KiB pages
//   vg_build --raw <in.rawmesh> --out <out.cvg> [--max-verts 64] [--max-tris 124] [--page-kib 64] [--preserve-verts]
//   vg_build --inspect <in.cvg>            Validate CRC32/limits and print asset summary JSON

#include "vg_builder.hpp"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <string>
#include <vector>

using namespace cvr::vg;

namespace {

bool load_raw_mesh(const std::string& path, RawMeshInput& out) {
    // Simple deterministic raw mesh exchange binary from Rust runtime capture:
    // magic "VGRW" (4), version u32 (1), vcount u32, icount u32, base_vertex i32, flags u32,
    // VgMeshKey (64 bytes), VgVertex[vcount], uint32_t[icount]
    std::ifstream ifs(path, std::ios::binary);
    if (!ifs) return false;
    uint32_t magic = 0, ver = 0, vc = 0, ic = 0, flags = 0;
    int32_t bv = 0;
    ifs.read(reinterpret_cast<char*>(&magic), 4);
    ifs.read(reinterpret_cast<char*>(&ver), 4);
    ifs.read(reinterpret_cast<char*>(&vc), 4);
    ifs.read(reinterpret_cast<char*>(&ic), 4);
    ifs.read(reinterpret_cast<char*>(&bv), 4);
    ifs.read(reinterpret_cast<char*>(&flags), 4);
    if (!ifs || magic != 0x57524756u || ver != 1u || vc > (1u << 23) || ic > (1u << 25)) return false;
    ifs.read(reinterpret_cast<char*>(&out.key), sizeof(VgMeshKey));
    out.base_vertex = bv;
    out.two_sided = (flags & 1u) != 0;
    out.alpha_test = (flags & 2u) != 0;
    out.preserve_orig_vertices = (flags & 4u) != 0;
    out.vertices.resize(vc);
    out.indices.resize(ic);
    if (vc > 0) ifs.read(reinterpret_cast<char*>(out.vertices.data()), std::streamsize(vc) * sizeof(VgVertex));
    if (ic > 0) ifs.read(reinterpret_cast<char*>(out.indices.data()), std::streamsize(ic) * sizeof(uint32_t));
    return ifs.good();
}

int run_bench_configs(const std::string& csv_path) {
    auto facade = make_building_facade_mesh(12, 12, 8); // 18,432 tris
    auto sphere = make_uv_sphere_mesh(48, 64, 3.0f, 0.06f); // 6,016 tris

    std::filesystem::path p(csv_path);
    if (p.has_parent_path()) std::filesystem::create_directories(p.parent_path());
    std::ofstream ofs(csv_path, std::ios::trunc);
    ofs << "mesh,max_verts,max_tris,page_kib,orig_tris,leaf_clusters,total_clusters,root_clusters,groups,dag_levels,pages,root_pages,fill_ratio,vdup_ratio,avg_cone,build_ms,cvg_bytes,exact_leaf\n";

    struct Case { const char* name; const RawMeshInput* mesh; };
    Case cases[2] = {{"facade_18k", &facade}, {"sphere_6k", &sphere}};
    const std::pair<uint32_t, uint32_t> cfigs[3] = {{64, 64}, {64, 124}, {128, 128}};
    const uint32_t page_kibs[3] = {32, 64, 128};

    for (const auto& cs : cases) {
        for (auto [mv, mt] : cfigs) {
            for (uint32_t pk : page_kibs) {
                BuilderConfig cfg{};
                cfg.max_cluster_verts = mv;
                cfg.max_cluster_tris = mt;
                cfg.page_size_bytes = pk * 1024u;
                cfg.enable_dag_lod = true;
                auto asset = build_virtual_geometry(*cs.mesh, cfg);
                auto eq = verify_leaf_equivalence(*cs.mesh, asset);
                std::string tmp = "build/vg_bin/tmp_bench.cvg";
                save_cvg_atomic(asset, tmp);
                uint64_t bytes = std::filesystem::file_size(tmp);
                std::error_code ec;
                std::filesystem::remove(tmp, ec);

                ofs << cs.name << ',' << mv << ',' << mt << ',' << pk << ','
                    << asset.orig_triangle_count << ',' << asset.leaf_cluster_count << ','
                    << asset.clusters.size() << ',' << asset.root_cluster_count << ','
                    << asset.groups.size() << ',' << asset.header.max_dag_level << ','
                    << asset.pages.size() << ',' << asset.header.root_page_count << ','
                    << asset.avg_cluster_fill_ratio << ',' << asset.vertex_duplication_ratio << ','
                    << asset.avg_cone_cutoff << ',' << asset.build_ms << ',' << bytes << ','
                    << (eq.exact_match ? 1 : 0) << '\n';
            }
        }
    }
    std::printf("Wrote Stage 3/7 cluster & page config comparison to %s\n", csv_path.c_str());
    return 0;
}

} // namespace

int main(int argc, char** argv) {
    std::string raw_in, cvg_out, inspect_path, bench_csv;
    BuilderConfig cfg{};
    bool preserve_verts = false;

    for (int i = 1; i < argc; ++i) {
        std::string a = argv[i];
        if (a == "--raw" && i + 1 < argc) raw_in = argv[++i];
        else if (a == "--out" && i + 1 < argc) cvg_out = argv[++i];
        else if (a == "--inspect" && i + 1 < argc) inspect_path = argv[++i];
        else if (a == "--bench-configs" && i + 1 < argc) bench_csv = argv[++i];
        else if (a == "--max-verts" && i + 1 < argc) cfg.max_cluster_verts = std::stoul(argv[++i]);
        else if (a == "--max-tris" && i + 1 < argc) cfg.max_cluster_tris = std::stoul(argv[++i]);
        else if (a == "--page-kib" && i + 1 < argc) cfg.page_size_bytes = std::stoul(argv[++i]) * 1024u;
        else if (a == "--preserve-verts") preserve_verts = true;
    }

    if (!bench_csv.empty()) return run_bench_configs(bench_csv);

    if (!inspect_path.empty()) {
        BuiltAsset asset{};
        std::string err;
        if (!load_cvg_validated(inspect_path, asset, &err)) {
            std::fprintf(stderr, "INVALID .cvg: %s\n", err.c_str());
            return 2;
        }
        std::printf("{\"valid\":true,\"vertices\":%u,\"clusters\":%u,\"leaves\":%u,\"roots\":%u,\"groups\":%u,\"pages\":%u,\"rootPages\":%u,\"dagLevels\":%u,\"contentHash\":\"0x%016llx\"}\n",
            asset.header.vertex_count, asset.header.cluster_count, asset.leaf_cluster_count,
            asset.root_cluster_count, asset.header.group_count, asset.header.page_count,
            asset.header.root_page_count, asset.header.max_dag_level,
            (unsigned long long)asset.header.key.content_hash);
        return 0;
    }

    if (!raw_in.empty() && !cvg_out.empty()) {
        RawMeshInput raw{};
        if (!load_raw_mesh(raw_in, raw)) {
            std::fprintf(stderr, "Failed to read raw mesh: %s\n", raw_in.c_str());
            return 1;
        }
        if (preserve_verts) raw.preserve_orig_vertices = true;
        auto asset = build_virtual_geometry(raw, cfg);
        auto eq = verify_leaf_equivalence(raw, asset);
        if (!eq.exact_match) {
            std::fprintf(stderr, "Leaf equivalence check FAILED (missing=%u extra=%u attr=%u)\n",
                eq.missing_tris, eq.extra_tris, eq.attribute_mismatches);
            return 3;
        }
        std::string err;
        if (!save_cvg_atomic(asset, cvg_out, &err)) {
            std::fprintf(stderr, "Failed to save .cvg: %s\n", err.c_str());
            return 4;
        }
        std::printf("Built %s: tris=%u clusters=%u (leaves=%u roots=%u) groups=%u pages=%u build=%.2fms\n",
            cvg_out.c_str(), asset.orig_triangle_count, asset.header.cluster_count,
            asset.leaf_cluster_count, asset.root_cluster_count, asset.header.group_count,
            asset.header.page_count, asset.build_ms);
        return 0;
    }

    std::fprintf(stderr, "Usage: vg_build --bench-configs <csv> | --inspect <file.cvg> | --raw <in.rawmesh> --out <out.cvg>\n");
    return 1;
}
