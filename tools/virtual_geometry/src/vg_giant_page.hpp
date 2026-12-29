#pragma once
// A page of vg_giant.h's as it is in the file: about half of what it is in the pool. The clusters' heads and all vertices
// are two streams of meshoptimizer's vertex codec, the triangles are its meshlet codec's; `unpack` puts the page together as
// the GPU reads it, word for word.
#include "vg_giant.h"

#include "../../../externals/meshoptimizer/src/meshoptimizer.h"

#include <cstdint>
#include <cstring>
#include <vector>

namespace vg_page {

// The fields of a vertex as they are, from the cluster's bases, in the order they have in the page.
enum : int { kX, kY, kZ, kNormal, kU, kV, kTangent, kU1, kV1, kColour, kFields };
struct Vertex {
    uint32_t f[kFields];
};
struct Widths {
    uint32_t bits[kFields], stride = 0;
    explicit Widths(const CvrVggCluster& h)
        : bits{h.bits & 31, h.bits >> 5 & 31, h.bits >> 10 & 31, 24, h.bits >> 15 & 31, h.bits >> 20 & 31, h.more & 1u << 10 ? 11u : 0u, h.more & 31, h.more >> 5 & 31, h.more & 1u << 11 ? 32u : 0u} {
        for (uint32_t b : bits) stride += b;
    }
};
struct Head {
    uint16_t groups, clusters;
    uint32_t vertices, head_bytes, vertex_bytes;
};

struct Reader {
    const uint32_t* words;
    uint64_t at;
    uint32_t get(uint32_t bits) {
        uint32_t value = 0;
        for (uint32_t done = 0; done < bits;) {
            const uint32_t room = 32 - uint32_t(at % 32) < bits - done ? 32 - uint32_t(at % 32) : bits - done;
            value |= (words[at / 32] >> (at % 32) & (room == 32 ? ~0u : (1u << room) - 1)) << done;
            at += room, done += room;
        }
        return value;
    }
};
// Into words that are 0.
struct Writer {
    uint32_t* words;
    uint64_t at;
    void put(uint32_t value, uint32_t bits) {
        if (!bits) return;
        if (bits < 32) value &= (1u << bits) - 1;
        const uint64_t v = uint64_t(value) << (at % 32);
        words[at / 32] |= uint32_t(v);
        if (at % 32 + bits > 32) words[at / 32 + 1] |= uint32_t(v >> 32);
        at += bits;
    }
};

// `counts`: the clusters of each of its groups, which lie one behind the other from the first word on.
inline bool pack(const uint32_t* page, const std::vector<uint16_t>& counts, std::vector<uint8_t>& out) {
    if (!page || counts.size() > 65535) return false;
    constexpr uint32_t kWords = CVR_VGG_PAGE / 4;
    std::vector<CvrVggCluster> heads;
    std::vector<Vertex> vertices;
    std::vector<uint8_t> triangles, sizes;
    uint32_t at = 0;
    for (uint16_t count : counts) {
        if (count > 255) return false;
        const uint32_t head_words = uint32_t(count * sizeof(CvrVggCluster) / 4);
        if (at + head_words > kWords) return false;
        const size_t first = heads.size();
        heads.resize(first + count);
        if (count) std::memcpy(&heads[first], page + at, count * sizeof(CvrVggCluster));
        at += head_words;
        for (size_t k = first; k < heads.size(); ++k) {
            CvrVggCluster& h = heads[k];
            const uint32_t vcount = h.counts & 255, n = h.counts >> 8 & 255;
            if (h.vertices_at != at || vcount > CVR_VGG_VERTICES || n > CVR_VGG_TRIANGLES) return false;
            const Widths w(h);
            const uint32_t t_end = h.triangles_at + (n * 18 + 31) / 32;
            if (h.triangles_at < at + (vcount * w.stride + 31) / 32 || t_end > kWords) return false;
            Reader from{page, uint64_t(h.vertices_at) * 32};
            for (uint32_t v = 0; v < vcount; ++v) {
                Vertex x;
                for (int a = 0; a < kFields; ++a) x.f[a] = from.get(w.bits[a]);
                vertices.push_back(x);
            }
            uint8_t corners[3 * 256];
            from = {page, uint64_t(h.triangles_at) * 32};
            for (uint32_t i = 0; i < n * 3; ++i) corners[i] = uint8_t(from.get(6));
            const size_t begin = triangles.size(), most = meshopt_encodeMeshletBound(0, n);
            triangles.resize(begin + most);
            const size_t bytes = meshopt_encodeMeshlet(triangles.data() + begin, most, nullptr, 0, corners, n);
            if (!bytes || bytes > 65535) return false;
            triangles.resize(begin + bytes);
            sizes.push_back(uint8_t(bytes)), sizes.push_back(uint8_t(bytes >> 8));
            at = t_end;
            h.vertices_at = h.triangles_at = 0;
        }
    }
    const auto stream = [](const void* data, size_t count, size_t size) {
        std::vector<uint8_t> to(meshopt_encodeVertexBufferBound(count, size));
        to.resize(meshopt_encodeVertexBufferLevel(to.data(), to.size(), data, count, size, 3, 1));
        return to;
    };
    const std::vector<uint8_t> a = stream(heads.data(), heads.size(), sizeof(CvrVggCluster)), b = stream(vertices.data(), vertices.size(), sizeof(Vertex));
    if (a.empty() || b.empty() || heads.size() > 65535) return false;
    const Head head{uint16_t(counts.size()), uint16_t(heads.size()), uint32_t(vertices.size()), uint32_t(a.size()), uint32_t(b.size())};
    const auto add = [&](const void* p, size_t n) { out.insert(out.end(), static_cast<const uint8_t*>(p), static_cast<const uint8_t*>(p) + n); };
    add(&head, sizeof head);
    for (uint16_t c : counts) out.push_back(uint8_t(c));
    add(sizes.data(), sizes.size()), add(a.data(), a.size()), add(b.data(), b.size()), add(triangles.data(), triangles.size());
    return true;
}

// `page`: CVR_VGG_PAGE bytes.
inline bool unpack(const uint8_t* in, size_t bytes, uint32_t* page) {
    Head head;
    if (!in || !page || bytes < sizeof head) return false;
    std::memcpy(&head, in, sizeof head);
    const size_t fixed = sizeof head + size_t(head.groups) + size_t(head.clusters) * 2;
    if (head.vertices > CVR_VGG_PAGE || fixed > bytes || head.head_bytes > bytes - fixed || head.vertex_bytes > bytes - fixed - head.head_bytes) return false;
    const uint8_t *counts = in + sizeof head, *sizes = counts + head.groups, *a = in + fixed, *b = a + head.head_bytes, *triangles = b + head.vertex_bytes;
    const uint8_t* const end = in + bytes;
    std::vector<CvrVggCluster> heads(head.clusters);
    std::vector<Vertex> vertices(head.vertices);
    if (meshopt_decodeVertexBuffer(heads.data(), heads.size(), sizeof(CvrVggCluster), a, head.head_bytes) || meshopt_decodeVertexBuffer(vertices.data(), vertices.size(), sizeof(Vertex), b, head.vertex_bytes))
        return false;
    constexpr uint32_t kWords = CVR_VGG_PAGE / 4;
    std::memset(page, 0, CVR_VGG_PAGE);
    uint32_t at = 0;
    size_t k = 0;
    size_t vi = 0;
    for (uint32_t g = 0; g < head.groups; ++g) {
        const uint32_t heads_at = at;
        at += uint32_t(counts[g] * sizeof(CvrVggCluster) / 4);
        if (k + counts[g] > heads.size() || at > kWords) return false;
        for (uint32_t c = 0; c < counts[g]; ++c, ++k) {
            CvrVggCluster& h = heads[k];
            const uint32_t count = h.counts & 255, n = h.counts >> 8 & 255;
            if (count > CVR_VGG_VERTICES || n > CVR_VGG_TRIANGLES) return false;
            const Widths w(h);
            h.vertices_at = at;
            h.triangles_at = at + (count * w.stride + 31) / 32;
            at = h.triangles_at + (n * 18 + 31) / 32;
            if (at > kWords || count > vertices.size() - vi) return false;
            Writer to{page, uint64_t(h.vertices_at) * 32};
            for (uint32_t i = 0; i < count; ++i, ++vi)
                for (int f = 0; f < kFields; ++f) to.put(vertices[vi].f[f], w.bits[f]);
            const size_t size = sizes[k * 2] | size_t(sizes[k * 2 + 1]) << 8;
            uint32_t corners[256];
            if (size > size_t(end - triangles) || meshopt_decodeMeshlet(nullptr, 0, 4, corners, n, 4, triangles, size)) return false;
            triangles += size;
            to = {page, uint64_t(h.triangles_at) * 32};
            for (uint32_t t = 0; t < n; ++t) {
                const uint32_t c0 = corners[t] & 255, c1 = corners[t] >> 8 & 255, c2 = corners[t] >> 16 & 255;
                if (c0 >= count || c1 >= count || c2 >= count) return false;
                to.put(c0 | c1 << 6 | c2 << 12, 18);
            }
            std::memcpy(page + heads_at + c * sizeof(CvrVggCluster) / 4, &h, sizeof h);
        }
    }
    return true;
}

}  // namespace vg_page
