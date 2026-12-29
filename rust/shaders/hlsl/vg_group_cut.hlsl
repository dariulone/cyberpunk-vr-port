// What of a chunk is drawn for one instance, once for both eyes and for every pass (rust/crates/cvr-render/src/
// virtual_geometry/groups/once.rs): the tree of its clusters (tools/virtual_geometry/include/vg_hierarchy.h) is walked from
// its roots; what is fine enough is not taken apart, and, where that is asked for, what neither eye can see -- out of its
// view, or behind what this frame has drawn already -- is left with everything below it. A thread group an instance, its
// nodes a round at a time. The clusters that are left are written down in the tree's order, for vg_group_cut_copy.hlsl to
// copy, and the walk's result says where their indices will be: vg_group_args.hlsl makes the commands of every pass out of
// it. The clusters' vertices and indices are in pages, of which some may not be there (virtual_geometry/pages.rs): then
// they are asked for, and the chunk is drawn whole, from the engine's own buffers. Compiled by
// rust/crates/cvr-render/build.rs.

#define THREADS 32
#define QUEUE 1024
#define WORDS 128
#define ROUNDS 24
#define GROUP 0x80000000u
#define NEVER 3.3e38f

ByteAddressBuffer Pool : register(t0);
ByteAddressBuffer Jobs : register(t1);        // 96 bytes: groups/mod.rs `Job`
RWByteAddressBuffer Results : register(u0);   // 32 bytes a walk: the first index, how many, the byte its pages begin at, 1: whole; the middle and radius
RWByteAddressBuffer Visible : register(u1);   // 16 bytes: the byte in the pages its indices begin at, how many, their first place in the output, what to add to each
RWByteAddressBuffer Copies : register(u2);    // groups/gpu.rs: 12 bytes a book, the arguments of its copy's dispatch; then the words of the output it has used
RWByteAddressBuffer Totals : register(u3);
ByteAddressBuffer Depths : register(t2);      // vg_group_depths.hlsl's levels, of either eye
ByteAddressBuffer Resident : register(t3);    // a word a page: it is there
RWByteAddressBuffer Touched : register(u4);   // 8 bytes a page: when it was drawn from last, and when it was missing
cbuffer Book : register(b0)
{
    uint FirstJob;
    uint FirstVisible;
    uint CopyAt;
    uint UsedAt;
    uint FirstIndex;     // its room in the output
    uint Room;
    uint Stamp;          // this frame, as `Touched` has it
};
// groups/mod.rs `View`: lens.rs' held camera and both eyes' planes.
cbuffer View : register(b1)
{
    float4 Planes[10];   // five an eye, inwards, from the origin
    int3 Origin;         // 1/131072 m
    uint How;            // 1: what no eye's view holds is left out; 2: what is turned away from both; 4: errors are allowed; 8: what is hidden from both;
                         // 16: larger ones away from where the eyes look; 32: a fault, room for 8 nodes only
    int3 Held;
    float Slack;
    float4 Right;        // w: the tangent of the view's side
    float4 Up;
    float4 Ahead;        // w: metres allowed a metre of depth
    float4 Eyes[2];      // from the origin; w of the first: Turn
    uint2 Output;        // the output's address
    uint EyeBytes;       // of an eye's levels
    uint LevelCount;
    float4 Clip[8];      // four an eye: what x, y, z and w of a point from the origin come to
    float4 Gaze;         // where the eyes look, from the held camera
    uint4 Level[12];     // of either eye: the byte it begins at, its width and height; w of the first two: the picture's
};
struct Job
{
    row_major float3x3 axes;
    float3 at, held;     // from the origin, from the held camera
    uint nodes, clusters, members, pages, roots, cluster_count, cut, whole;
    float stretch;
    uint vertex;         // bytes of a vertex in the pages
    uint flags;          // 1: the pipeline draws both sides; 2: the side a triangle goes round clockwise on; 4: nothing is asked; 8: no errors
};

groupshared uint Queue[QUEUE];
groupshared uint Bits[WORDS];
groupshared uint Before[WORDS];   // clusters and indices, then those of the words before
groupshared uint IndicesBefore[WORDS];
groupshared uint Begin, End, Tail, Base, First;
groupshared uint Missing;
groupshared uint Count[9];        // nodes visited, left out; clusters looked at, outside, turned away, hidden, coarse, seen by one eye, by the left alone

uint room() { return How & 32 ? 8 : QUEUE; }
// A cluster's last words but one: where in the pages it begins, its indices and (from bit 16 on) its vertices.
#define PLACE 36
float metres(int a, int b) { return (float)(a - b) * (1.0f / 131072.0f); }

// The metres a sphere's points may be moved: Lens::allowed of Lens::extent (lens.rs), whose reach is its radius.
float allowed(float3 to, float radius)
{
    const float depth_there = dot(Ahead.xyz, to) - radius;
    const float2 across = float2(abs(dot(Right.xyz, to)), abs(dot(Up.xyz, to))) + radius;
    const float off = (length(to) + radius + Slack) * Eyes[0].w + Slack;
    float depth = depth_there - off;
    if (!(depth > 0.02f))
        return 0;
    const float depth_new = depth / (1.0f + Ahead.w);
    const float moved = depth - depth_new;
    depth = depth_new;
    const float2 t = min((across + off + moved) / depth, float2(Right.w, Up.w));
    return Ahead.w * depth / sqrt(1 + dot(t, t));
}
// How many times the error may be larger for where it is from the gaze: once more outside of each of three cones around it
// (15, 25 and 35 degrees, wider by what the eyes are apart from the held camera and by 5 degrees for where they look by
// the time it is seen). dot(p, g) - c |p| changes by no more than 1 + c a metre: a sphere within another never gets more.
float beside(float3 to, float radius)
{
    if (!(How & 16))
        return 1;
    const float along = dot(Gaze.xyz, to), away = length(to), reach = radius + Slack;
    precise float times = 1;
    times += along - 0.9397f * away + 1.9397f * reach < 0 ? 1 : 0;
    times += along - 0.8660f * away + 1.8660f * reach < 0 ? 1 : 0;
    times += along - 0.7660f * away + 1.7660f * reach < 0 ? 1 : 0;
    return times;
}
// Something finer is needed than what is this far off. (Asked with the same sphere and error, it is the same answer.)
bool over(Job j, float4 sphere, float error)
{
    if (error < 0 || error > NEVER || !(How & 4) || (j.flags & 8))
        return error >= 0;
    precise const float3 to = mul(j.axes, sphere.xyz) + j.held;
    precise const float most = allowed(to, sphere.w * j.stretch) * beside(to, sphere.w * j.stretch);
    precise const float is = error * j.stretch;
    return !(is <= most);
}
uint seen(Job j, float4 sphere)
{
    if (!(How & 1))
        return 3;
    const float3 c = mul(j.axes, sphere.xyz) + j.at;
    const float r = sphere.w * j.stretch;
    uint mask = 3;
    for (uint p = 0; p < 10; ++p)
        if (dot(Planes[p].xyz, c) + Planes[p].w + r < 0)
            mask &= p < 5 ? 2 : 1;
    return mask;
}
// The eyes the sphere is hidden from: all it may cover of an eye's picture is nearer already than it can be.
uint hidden(Job j, float4 sphere)
{
    if (!(How & 8))
        return 0;
    const float3 c = mul(j.axes, sphere.xyz) + j.at;
    const float r = sphere.w * j.stretch;
    const float2 size = float2(Level[0].w, Level[1].w);
    uint mask = 0;
    for (uint e = 0; e < 2; ++e)
    {
        const float4 x = Clip[e * 4], y = Clip[e * 4 + 1], z = Clip[e * 4 + 2], w = Clip[e * 4 + 3];
        const float at = dot(w.xyz, c) + w.w, reach = r * length(w.xyz);
        const float nearest = at - reach, farthest = at + reach;
        if (!(nearest > 1e-3f))
            continue;
        const float2 middle = float2(dot(x.xyz, c) + x.w, dot(y.xyz, c) + y.w), side = r * float2(length(x.xyz), length(y.xyz));
        const float2 low = min((middle - side) / nearest, (middle - side) / farthest), high = max((middle + side) / nearest, (middle + side) / farthest);
        // in pixels, and one more to every side
        const float2 from = float2(low.x * 0.5f + 0.5f, 0.5f - high.y * 0.5f) * size - 1, to = float2(high.x * 0.5f + 0.5f, 0.5f - low.y * 0.5f) * size + 1;
        if (!(all(to > 0) && all(from < size)))
            continue;
        const uint2 a = (uint2)clamp(from, 0, size - 1), b = (uint2)clamp(to, 0, size - 1);
        uint l = 0;
        while (l + 1 < LevelCount && any((b >> (l + 1)) - (a >> (l + 1)) > 1))
            ++l;
        const uint2 first = a >> (l + 1), last = b >> (l + 1);
        float behind = 1;
        for (uint v = first.y; v <= last.y; ++v)
            for (uint u = first.x; u <= last.x; ++u)
                behind = min(behind, asfloat(Depths.Load(e * EyeBytes + Level[l].x + (v * Level[l].y + u) * 4)));
        const float most = dot(z.xyz, c) + z.w + r * length(z.xyz);
        // (the matrix is of 32 bits: its depth is off by as much as a bit of 1)
        if (max(most, 0) / nearest * 1.0001f + 2.4e-7f < behind)
            mask |= 1u << e;
    }
    return mask;
}
void count(uint what, uint n) { uint ignored; if (n) InterlockedAdd(Count[what], n, ignored); }

// In the mesh's own space, where which side of a triangle an eye is on is the same: `eyes` were brought there.
uint turned(float4 sphere, uint cone, float3 eyes[2], float side)
{
    const int4 c = int4(cone << 24, cone << 16, cone << 8, cone) >> 24;
    if (c.w == 127)
        return 0;
    const float4 axis = float4(c) / 127.0f;
    uint mask = 0;
    for (uint e = 0; e < 2; ++e)
    {
        const float3 to = sphere.xyz - eyes[e];   // (`axis` is that of the counterclockwise sides)
        if (side * dot(to, axis.xyz) >= axis.w * length(to) + sphere.w)
            mask |= 1u << e;
    }
    return mask;
}

void visit(Job j, float3 eyes[2], float side, uint index)
{
    const uint at = j.nodes + index * 32;
    const float4 sphere = asfloat(Pool.Load4(at));
    const uint4 rest = Pool.Load4(at + 16);
    count(0, 1);
    if (!over(j, sphere, asfloat(rest.x)))
        return;
    const uint in_view = seen(j, sphere);
    if (!in_view || !(in_view & ~hidden(j, sphere)))
    {
        count(1, 1);
        return;
    }
    const uint n = rest.z & ~GROUP;
    if (!(rest.z & GROUP))
    {
        uint to;
        InterlockedAdd(Tail, n, to);
        for (uint i = 0; i < n; ++i)
            if (to + i < room())
                Queue[to + i] = rest.y + i;
        return;
    }
    for (uint i = 0; i < n; ++i)
    {
        const uint k = Pool.Load(j.members + (rest.y + i) * 4);
        const uint c = j.clusters + k * 48;
        const float4 finer = asfloat(Pool.Load4(c + 16));
        if (over(j, finer, asfloat(Pool.Load(c + 32))))
            continue;
        count(2, 1);
        const float4 own = asfloat(Pool.Load4(c));
        uint eye = seen(j, own);
        if (!eye)
        {
            count(3, 1);
            continue;
        }
        if (side != 0)
        {
            eye &= ~turned(own, Pool.Load(c + 44), eyes, side);
            if (!eye)
            {
                count(4, 1);
                continue;
            }
        }
        eye &= ~hidden(j, own);
        if (!eye)
        {
            count(5, 1);
            continue;
        }
        count(7, eye != 3);
        count(8, eye == 1);
        count(6, asfloat(Pool.Load(c + 32)) >= 0);
        uint ignored;
        InterlockedOr(Bits[k >> 5], 1u << (k & 31), ignored);
    }
}

void add64(uint at, uint n)
{
    uint before;
    Totals.InterlockedAdd(at, n, before);
    if (before + n < before)
        Totals.InterlockedAdd(at + 4, 1);
}

[numthreads(THREADS, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    const uint at = (FirstJob + group.x) * 96;
    const uint4 r0 = Jobs.Load4(at), r1 = Jobs.Load4(at + 16), r2 = Jobs.Load4(at + 32), r3 = Jobs.Load4(at + 48), r4 = Jobs.Load4(at + 64), r5 = Jobs.Load4(at + 80);
    Job j;
    j.axes = float3x3(asfloat(r0.xyz), asfloat(r1.xyz), asfloat(r2.xyz));
    const int3 place = int3(r0.w, r1.w, r2.w);
    j.at = float3(metres(place.x, Origin.x), metres(place.y, Origin.y), metres(place.z, Origin.z));
    j.held = float3(metres(place.x, Held.x), metres(place.y, Held.y), metres(place.z, Held.z));
    j.nodes = r3.x, j.clusters = r3.y, j.members = r3.z, j.pages = r3.w;
    j.roots = r4.x, j.cluster_count = r4.y, j.cut = r4.z, j.whole = r4.w;
    j.stretch = asfloat(r5.x), j.flags = r5.y, j.vertex = r5.z;
    // the eyes where the mesh is
    const float3 a = float3(j.axes._11, j.axes._21, j.axes._31), b = float3(j.axes._12, j.axes._22, j.axes._32), c = float3(j.axes._13, j.axes._23, j.axes._33);
    const float3 bc = cross(b, c), ca = cross(c, a), ab = cross(a, b);
    const float determinant = dot(a, bc);
    float3 eyes[2];
    for (uint e = 0; e < 2; ++e)
    {
        const float3 to = Eyes[e].xyz - j.at;
        eyes[e] = float3(dot(bc, to), dot(ca, to), dot(ab, to)) / determinant;
    }
    // (a mirrored instance shows its other side)
    float side = (How & 2) && !(j.flags & 1) && abs(determinant) > 1e-12f ? 1 : 0;
    if ((j.flags & 2) != 0)
        side = -side;
    if (determinant < 0)
        side = -side;
    const uint words = (j.cluster_count + 31) / 32;

    uint w;
    for (w = t; w < WORDS; w += THREADS)
        Bits[w] = 0, Before[w] = 0, IndicesBefore[w] = 0;
    const uint roots_fit = min(j.roots, room());
    for (uint r = t; r < roots_fit; r += THREADS)
        Queue[r] = r;
    if (t < 9)
        Count[t] = 0;
    if (t == 0)
        Begin = 0, Tail = j.flags & 4 ? 0 : j.roots, End = min(Tail, room()), Base = 0, Missing = 0;
    GroupMemoryBarrierWithGroupSync();
    for (uint round = 0; round < ROUNDS; ++round)
    {
        const uint begin = Begin, end = End;
        for (uint i = begin + t; i < end; i += THREADS)
            visit(j, eyes, side, Queue[i]);
        GroupMemoryBarrierWithGroupSync();
        if (t == 0)
            Begin = end, End = max(end, min(Tail, room()));
        GroupMemoryBarrierWithGroupSync();
        if (Begin == End)
            break;
    }
    // No room for the nodes, or more rounds than there are: the chunk's own list, whole. (The builder makes no such tree.)
    const bool lost = Tail > room() || Begin != End;
    if (lost || (j.flags & 4))
    {
        for (w = t; w < words; w += THREADS)
        {
            uint bits = 0;
            for (uint i = w * 32; i < min(w * 32 + 32, j.cluster_count); ++i)
                if (asfloat(Pool.Load(j.clusters + i * 48 + 32)) < 0)
                    bits |= 1u << (i & 31);
            Bits[w] = bits;
        }
        GroupMemoryBarrierWithGroupSync();
    }

    // (where nothing is left out it is the chunk's own list: no page is needed)
    const bool all = lost || (j.flags & 4) || !(Count[1] | Count[3] | Count[4] | Count[5] | Count[6]);
    for (w = t; w < words; w += THREADS)
    {
        uint sum = 0, last = ~0u;
        for (uint bits = Bits[w]; bits; bits &= bits - 1)
        {
            const uint2 what = Pool.Load2(j.clusters + (w * 32 + firstbitlow(bits)) * 48 + PLACE);
            const uint page = what.x >> 16;
            sum += what.y & 0xFFFF;
            if (all || page == last)
                continue;
            last = page;
            const bool there = Resident.Load(page * 4) != 0;
            Touched.Store(page * 8 + (there ? 0 : 4), Stamp);
            uint ignored;
            if (!there)
                InterlockedOr(Missing, 1, ignored);
        }
        Before[w] = countbits(Bits[w]);
        IndicesBefore[w] = sum;
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0)
    {
        uint clusters = 0, indices = 0;
        for (w = 0; w < words; ++w)
        {
            const uint2 here = uint2(Before[w], IndicesBefore[w]);
            Before[w] = clusters, IndicesBefore[w] = indices;
            clusters += here.x, indices += here.y;
        }
        // the chunk's own list, whole: it is there already. Nor is there anything to copy where the room is used up, or before
        // all of its pages are there.
        bool whole = all || (Missing && clusters);
        const uint left = clusters;
        uint first = 0;
        if (!whole && indices)
        {
            Copies.InterlockedAdd(UsedAt, indices, first);
            whole = first > Room || indices > Room - first;
        }
        if (whole)
            clusters = 0, indices = j.whole;
        uint base = 0;
        if (clusters)
            Copies.InterlockedAdd(CopyAt, clusters, base);
        Base = whole ? ~0u : base;
        First = FirstIndex + first;
        // where all of it is: what the roots hold
        const float4 root = asfloat(Pool.Load4(j.nodes));
        float radius = root.w;
        for (uint n = 1; n < j.roots; ++n)
        {
            const float4 other = asfloat(Pool.Load4(j.nodes + n * 32));
            radius = max(radius, length(other.xyz - root.xyz) + other.w);
        }
        const float3 middle = mul(j.axes, root.xyz) * 131072.0f;
        Results.Store4(j.cut * 32, uint4(First, indices, j.pages, whole));
        Results.Store4(j.cut * 32 + 16, uint4(place + int3(round(middle)), asuint(j.flags & 4 ? 1e30f : radius * j.stretch * 1.0001f + 2.0f / 131072.0f)));
        for (uint i = 0; i < 8; ++i)
            if (Count[i])
                Totals.InterlockedAdd(36 + i * 4, Count[i]);
        Totals.InterlockedAdd(32, 1);
        if (lost)
            Totals.InterlockedAdd(68, 1);
        add64(72, j.whole / 3);
        add64(80, indices / 3);
        Totals.InterlockedAdd(88, left);
        if (Count[8])
            Totals.InterlockedAdd(92, Count[8]);
        if (!all && Missing && left)
            Totals.InterlockedAdd(96, 1);
        else if (!whole && indices)
            Totals.InterlockedAdd(100, 1);
    }
    GroupMemoryBarrierWithGroupSync();
    if (Base == ~0u)
        return;
    for (w = t; w < words; w += THREADS)
    {
        uint k = FirstVisible + Base + Before[w], first = First + IndicesBefore[w], bytes = 0;
        for (uint bits = Bits[w]; bits; bits &= bits - 1)
        {
            const uint2 what = Pool.Load2(j.clusters + (w * 32 + firstbitlow(bits)) * 48 + PLACE);
            const uint n = what.y & 0xFFFF, vertices = (what.y >> 16) * j.vertex;
            Visible.Store4(k * 16, uint4(what.x + vertices, n, first, (what.x - j.pages) / j.vertex));
            ++k, first += n, bytes += vertices + n;
        }
        if (bytes)
            add64(104, bytes);
    }
}
