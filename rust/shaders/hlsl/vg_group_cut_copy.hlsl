// The indices of the clusters vg_group_cut.hlsl left, a thread group a cluster: a byte each in the pages, where they count
// the cluster's own vertices, 32 bits each in the output, where they count from the tree's first page. Compiled by
// rust/crates/cvr-render/build.rs.

ByteAddressBuffer Pages : register(t0);
RWByteAddressBuffer Visible : register(u0);
RWByteAddressBuffer Output : register(u1);
cbuffer Book : register(b0)
{
    uint FirstVisible;
};
#define EACH 8   // indices a thread

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    const uint4 v = Visible.Load4((FirstVisible + group.x) * 16);   // the first index' byte, how many, the output's first, the first vertex
    const uint from = t * EACH;
    if (from >= v.y)
        return;
    // (a cluster's indices begin at a whole word; avoid reading 4 bytes past the last page's end)
    const uint2 words = v.y - from > 4 ? Pages.Load2(v.x + from) : uint2(Pages.Load(v.x + from), 0);
    uint4 low = v.w + uint4(words.x & 0xFF, words.x >> 8 & 0xFF, words.x >> 16 & 0xFF, words.x >> 24);
    const uint4 high = v.w + uint4(words.y & 0xFF, words.y >> 8 & 0xFF, words.y >> 16 & 0xFF, words.y >> 24);
    for (uint i = 0; i < min(EACH, v.y - from); ++i)
        Output.Store((v.z + from + i) * 4, i < 4 ? low[i] : high[i - 4]);
}
