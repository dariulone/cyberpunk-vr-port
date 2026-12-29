// The commands of virtual geometry's groups of draws (rust/crates/cvr-render/src/virtual_geometry/groups): from the
// scene's table of chunks, what the walks through their trees left (vg_group_cut.hlsl) and the draws of all spans of a
// submission, one ExecuteIndirect command a draw and, a group, how many there are. Compiled by rust/crates/cvr-render/build.rs.

ByteAddressBuffer Chunks : register(t0);    // 96 bytes: 4 vertex views, the index view, the constants' address, indices, generation
ByteAddressBuffer Draws : register(t1);     // 32 bytes: groups/gpu.rs `Draw`, which begins with groups/plan.rs `Member`
ByteAddressBuffer Results : register(t2);   // 32 bytes a walk: vg_group_cut.hlsl
ByteAddressBuffer Constants : register(t3); // 256 bytes a chunk: at 64 what its positions are scaled by, at 80 what is added then
ByteAddressBuffer Table : register(t4);     // 48 bytes: the engine's persistent instances (groups/table.rs)
ByteAddressBuffer Frames : register(t5);    // and the frame's: three rows, the fourth word of each a place in 1/131072 m
ByteAddressBuffer Boxes : register(t7);     // 32 bytes a part of the world (groups/cells.rs): its least and its greatest corner, 1/131072 m
ByteAddressBuffer Depths : register(t6);    // vg_group_depths.hlsl's levels, of either eye
RWByteAddressBuffer Commands : register(u0); // 112 bytes: groups/gpu.rs `COMMAND_BYTES`; the constants come first, a draw of the engine's needs none
RWByteAddressBuffer Counts : register(u1);
RWByteAddressBuffer Gone : register(u3);     // a bit a command: nobody sees its draw. (Of those that were looked at in this list.)
                                            // Behind them, from GONE_CELLS on, a bit a part of the world
RWByteAddressBuffer Totals : register(u2);  // commands, of them stale, instances (2 words), triangles (2 words), groups, of a walk out of view; at SPARED triangles the walks spare
#define SPARED 112          // groups/gpu.rs `SPARED_AT`, behind what vg_group_cut.hlsl counts; then whole draws asked about,
                            // those nobody sees, their triangles, those of them that are out of both views
cbuffer Submission : register(b2)
{
    uint Count;
    uint OutputLow, OutputHigh;   // the address of the walks' index lists
    uint PagesLow, PagesHigh;     // of the pages (virtual_geometry/pages.rs), and all there may be
    uint PageBytes;
    uint LargeIndicesLow, LargeIndicesHigh, LargeLow, LargeHigh, LargeBytes;   // of a walk whose fourth word is 2 (vg_giant.hlsl)
    uint CellCount, CellView;     // parts of the world, with 0, which is none; and the view they are looked at by
};
// Of groups/mod.rs `Seen`, one behind the other for each frame the draws are of: both eyes' planes, inwards, from the origin.
struct View
{
    float4 planes[10];
    int3 origin;
    uint how;
    float4 held[4], eyes[2];
    uint2 output;
    uint eyeBytes, levels;        // of an eye's levels; 0: there are none
    float4 clip[8];               // four an eye: what x, y, z and w of a point from the origin come to
    float4 gaze;
    uint4 level[12];              // of either eye: the byte it begins at, its width and height; w of the first two: the picture's
    float4 rest[9];
};
cbuffer Views : register(b1)
{
    View Of[3];
};
#define LOOK 0x100u         // an instance of a walk that neither eye's view holds is not drawn
#define LESS 0x200u         // a fault: the last triangle is lost
#define HIDES 0x400u        // whole draws are asked about: the view, and what the frame has drawn, are known
#define SLOT 0x07FFFFFFu
#define HALF 0x80000000u    // half of the chunk's index list
#define CUT 0x40000000u     // one instance, by the walk of the number where the others have how many
#define LATE 0x20000000u    // a draw of the engine's: `place` is its first instance, and it is of no group
#define ASKED 0x10000000u   // whether anybody sees it may be asked: its instances are in Table, or, with FRAMES, in Frames
#define FRAMES 0x08000000u
#define MOST 8              // instances of a draw that is asked about

void Add64(uint at, uint n)
{
    uint before;
    Totals.InterlockedAdd(at, n, before);
    if (before + n < before)
        Totals.InterlockedAdd(at + 4, 1);
}
bool outside(uint cut, uint view)
{
    const int4 at = asint(Results.Load4(cut * 32 + 16));
    const float3 c = float3(at.xyz - Of[view].origin) * (1.0f / 131072.0f);
    const float r = asfloat(at.w);
    uint mask = 3;
    for (uint p = 0; p < 10; ++p)
        if (dot(Of[view].planes[p].xyz, c) + Of[view].planes[p].w + r < 0)
            mask &= p < 5 ? 2 : 1;
    return !mask;
}
// The eyes that may see an instance's box: it is within their view, and somewhere no farther than what this frame has drawn
// there already. `middle` from the origin, `half`: its half edges. (vg_group_cut.hlsl asks the same of a sphere.)
uint seen(uint view, float3 middle, float3 half0, float3 half1, float3 half2, out bool within)
{
    uint mask = 0;
    within = false;
    const float2 size = float2(Of[view].level[0].w, Of[view].level[1].w);
#define REACH(v) (abs(dot((v).xyz, half0)) + abs(dot((v).xyz, half1)) + abs(dot((v).xyz, half2)))
    for (uint e = 0; e < 2; ++e)
    {
        bool out_ = false;
        for (uint p = 0; p < 5; ++p)
        {
            const float4 q = Of[view].planes[e * 5 + p];
            out_ = out_ || dot(q.xyz, middle) + q.w + REACH(q) < 0;
        }
        if (out_)
            continue;
        within = true;
        mask |= 1u << e;
        if (!Of[view].levels)
            continue;
        const float4 x = Of[view].clip[e * 4], y = Of[view].clip[e * 4 + 1], z = Of[view].clip[e * 4 + 2], w = Of[view].clip[e * 4 + 3];
        const float at = dot(w.xyz, middle) + w.w, reach = REACH(w), nearest = at - reach, farthest = at + reach;
        if (!(nearest > 1e-3f))
            continue;
        const float2 centre = float2(dot(x.xyz, middle) + x.w, dot(y.xyz, middle) + y.w), side = float2(REACH(x), REACH(y));
        const float2 low = min((centre - side) / nearest, (centre - side) / farthest), high = max((centre + side) / nearest, (centre + side) / farthest);
        // in pixels, and one more to every side
        const float2 from = float2(low.x * 0.5f + 0.5f, 0.5f - high.y * 0.5f) * size - 1, to = float2(high.x * 0.5f + 0.5f, 0.5f - low.y * 0.5f) * size + 1;
        if (!(all(to > 0) && all(from < size)))
            continue;
        const uint2 a = (uint2)clamp(from, 0, size - 1), b = (uint2)clamp(to, 0, size - 1);
        uint l = 0;
        while (l + 1 < Of[view].levels && any((b >> (l + 1)) - (a >> (l + 1)) > 1))
            ++l;
        const uint2 first = a >> (l + 1), last = b >> (l + 1);
        float behind = 1;
        for (uint v = first.y; v <= last.y; ++v)
            for (uint u = first.x; u <= last.x; ++u)
                behind = min(behind, asfloat(Depths.Load(e * Of[view].eyeBytes + Of[view].level[l].x + (v * Of[view].level[l].y + u) * 4)));
        const float most = dot(z.xyz, middle) + z.w + REACH(z);
        // (the matrix is of 32 bits: its depth is off by as much as a bit of 1)
        if (max(most, 0) / nearest * 1.0001f + 2.4e-7f < behind)
            mask &= ~(1u << e);
    }
    return mask;
}
// Neither eye sees any instance of this whole draw. `within`: one is in somebody's view, and hidden.
bool gone(uint4 m, uint view, out bool within)
{
    within = false;
    const uint n = m.y >> 17, first = m.y & 0x1FFFF, at = (m.x & SLOT) * 256 + 64;
    if (n == 0 || n > MOST)
        return false;
    const float3 edge = abs(asfloat(Constants.Load3(at))), centre = asfloat(Constants.Load3(at + 16));
    for (uint i = 0; i < n; ++i)
    {
        const uint row = (first + i) * 48;
        uint4 r[3];
        for (uint k = 0; k < 3; ++k)
            r[k] = m.x & FRAMES ? Frames.Load4(row + k * 16) : Table.Load4(row + k * 16);
        const float3x3 axes = float3x3(asfloat(r[0].xyz), asfloat(r[1].xyz), asfloat(r[2].xyz));
        const float3 place = float3(asint(uint3(r[0].w, r[1].w, r[2].w)) - Of[view].origin) * (1.0f / 131072.0f);
        const float3 x = float3(axes[0][0], axes[1][0], axes[2][0]) * edge.x, y = float3(axes[0][1], axes[1][1], axes[2][1]) * edge.y, z = float3(axes[0][2], axes[1][2], axes[2][2]) * edge.z;
        bool in_;
        // (what is no number is seen)
        const float3 middle = mul(axes, centre) + place;
        if (!all(abs(middle) + abs(x) + abs(y) + abs(z) < 1e7f) || seen(view, middle, x, y, z, in_))
            return false;
        within = within || in_;
    }
    return true;
}

#define GONE_CELLS 8192     // groups/gpu.rs `COMMANDS` / 8
#ifdef CELLS
// Before the draws: the parts of the world nobody sees. All that is in one is within its box.
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID)
{
    if (i >= CellCount || i == 0)
        return;
    const int3 low = asint(Boxes.Load3(i * 32)), high = asint(Boxes.Load3(i * 32 + 16));
    bool is = false;
    if (all(low <= high))
    {
        const float3 a = float3(low - Of[CellView].origin) * (1.0f / 131072.0f), b = float3(high - Of[CellView].origin) * (1.0f / 131072.0f);
        const float3 half_ = (b - a) * 0.5f;
        bool within;
        is = !seen(CellView, (a + b) * 0.5f, float3(half_.x, 0, 0), float3(0, half_.y, 0), float3(0, 0, half_.z), within);
        Totals.InterlockedAdd(SPARED + 20, 1);
        Totals.InterlockedAdd(SPARED + 24, is ? 1 : 0);
    }
    const uint bit = 1u << (i & 31);
    if (is)
        Gone.InterlockedOr(GONE_CELLS + i / 32 * 4, bit);
    else
        Gone.InterlockedAnd(GONE_CELLS + i / 32 * 4, ~bit);
}
#elif defined(LOOKS)
// Before the commands are made: whom nobody sees.
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID)
{
    if (i >= Count)
        return;
    const uint4 m = Draws.Load4(i * 32);
    const uint4 to = Draws.Load4(i * 32 + 16);   // the last: the part of the world it is in, or 0
    if (!(to.z & HIDES) || (m.x & LATE))
        return;
    bool is = false;
    const uint2 what = Chunks.Load2((m.x & SLOT) * 96 + 88);
    if ((m.x & ASKED) && ((what.y ^ m.w) & 0x7FFFFFFF) == 0)
    {
        bool within = true;
        const bool all_ = to.w && to.w < CellCount && (Gone.Load(GONE_CELLS + to.w / 32 * 4) >> (to.w & 31) & 1);
        if (all_)
            Totals.InterlockedAdd(SPARED + 28, 1);
        is = true;
        [branch] if (!all_)
            is = gone(m, to.z & 0xFF, within);
        Totals.InterlockedAdd(SPARED + 4, 1);
        if (is)
        {
            Totals.InterlockedAdd(SPARED + 8, 1);
            Totals.InterlockedAdd(SPARED + 12, (m.y >> 17) * ((what.x >> (m.x & HALF ? 1 : 0)) / 3));
            Totals.InterlockedAdd(SPARED + 16, within ? 0 : 1);
        }
    }
    const uint bit = 1u << (to.x & 31);
    if (is)
        Gone.InterlockedOr(to.x / 32 * 4, bit);
    else
        Gone.InterlockedAnd(to.x / 32 * 4, ~bit);
}
#else
// How many of these commands are gone.
uint gone_of(uint first, uint n)
{
    uint sum = 0;
    for (uint w = first / 32; w * 32 < first + n; ++w)
    {
        uint bits = Gone.Load(w * 4);
        if (w * 32 < first)
            bits &= ~0u << (first & 31);
        if (first + n < w * 32 + 32)
            bits &= (1u << ((first + n) & 31)) - 1;
        sum += countbits(bits);
    }
    return sum;
}

[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID)
{
    if (i >= Count)
        return;
    const uint4 m = Draws.Load4(i * 32);
    const uint3 to = Draws.Load3(i * 32 + 16);   // the command, the count, how
    const uint chunk = (m.x & SLOT) * 96;
    const uint2 what = Chunks.Load2(chunk + 88);
    // a slot that holds another chunk by now: the draw is there, and draws nothing
    const bool stale = ((what.y ^ m.w) & 0x7FFFFFFF) != 0;
    uint indices = what.x >> (m.x & HALF ? 1 : 0), instances = m.y >> 17;
    uint4 list = Chunks.Load4(chunk + 64);
    uint4 vertices[4] = {Chunks.Load4(chunk), Chunks.Load4(chunk + 16), Chunks.Load4(chunk + 32), Chunks.Load4(chunk + 48)};
    if (m.x & CUT)
    {
        const uint4 cut = Results.Load4(instances * 32);
        if ((to.z & LOOK) && outside(instances, to.z & 0xFF))
        {
            indices = 0;
            Totals.InterlockedAdd(28, 1);
        }
        // (0: out of the pages, 2: out of a large mesh's lists, when there are any; whatever else it says, the chunk as it is)
        else if (cut.w == 0 || (cut.w == 2 && LargeBytes != 0))
        {
            if (cut.y == 0)
            {
                indices = 0;
            }
            else
            {
                const bool large = cut.w == 2;
                const uint2 from = large ? uint2(LargeIndicesLow, LargeIndicesHigh) : uint2(OutputLow, OutputHigh);
                const uint2 stored = large ? uint2(LargeLow, LargeHigh) : uint2(PagesLow, PagesHigh);
                const uint bytes = large ? LargeBytes : PageBytes;
                // (D3D12_INDEX_BUFFER_VIEW of 32 bits an index)
                const uint low = from.x + cut.x * 4;
                list = uint4(low, from.y + (low < from.x), cut.y * 4, 42);
                indices = cut.y;
                // the same streams, one behind the other in each vertex
                const uint size = vertices[0].w + vertices[1].w + vertices[2].w + vertices[3].w;
                uint at = cut.z;
                for (uint s = 0; s < 4; ++s)
                    if (vertices[s].w)
                    {
                        const uint begin = stored.x + at, stride = vertices[s].w;
                        vertices[s] = uint4(begin, stored.y + (begin < stored.x), bytes - at, size);
                        at += stride;
                    }
            }
        }
        instances = 1;
        if (!stale && indices < what.x)
            Totals.InterlockedAdd(SPARED, (what.x - indices) / 3);
    }
    indices -= (to.z & LESS) && indices ? 3 : 0;
    if (stale)
        instances = 0;

    // Those that are seen close up, in their order: a command's place is what it is less those gone before it in its group.
    uint n = (m.z >> 16) + 1, place = to.x;
    bool left = true;
    if ((to.z & HIDES) && !(m.x & LATE))
    {
        const uint before = gone_of(to.x + 1 - n, n - 1);
        left = !(Gone.Load(to.x / 32 * 4) >> (to.x & 31) & 1);
        place -= before, n -= before + (left ? 0 : 1);
    }
    if (m.w >> 31)
    {
        Counts.Store(to.y * 4, n);
        Totals.InterlockedAdd(24, 1);
    }
    if (!left)
        return;
    const uint command = place * 112;
    Commands.Store2(command, Chunks.Load2(chunk + 80));
    for (uint v = 0; v < 4; ++v)
        Commands.Store4(command + 8 + v * 16, vertices[v]);
    Commands.Store4(command + 72, list);
    Commands.Store4(command + 88, uint4(indices, instances, 0, 0));
    Commands.Store2(command + 104, uint2(m.x & LATE ? m.z : m.y & 0x1FFFF, 0));
    Totals.InterlockedAdd(0, 1);
    if (stale)
        Totals.InterlockedAdd(4, 1);
    Add64(8, instances);
    Add64(16, instances * (indices / 3));
}
#endif
