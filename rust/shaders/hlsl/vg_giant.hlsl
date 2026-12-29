// Meshes of any size (tools/virtual_geometry/include/vg_giant.h), once for both eyes: the tree over the groups is walked a
// round at a time, the clusters of the groups that are needed are looked at, and what is left is drawn by mesh shaders. A page
// that is missing is asked for, and what its groups were made into is drawn instead. Nothing here depends on how large the
// mesh is but the depth of the walk.

#define LEAF 0x80000000u
#define NEVER 3.3e38f
#define NODE 32
#define CLUSTER 96
// Of a cluster (vg_giant.h `CvrVggCluster`):
#define BASE 40
#define BITS 52
#define TEXTURE_AT 56
#define COUNTS 64
#define VERTICES_AT 68
#define TRIANGLES_AT 72
#define CONE 76
#define MORE 80
#define TEXTURE1_AT 84
#define COLOUR 92

// With LIVE (rust/crates/cvr-render/src/virtual_geometry/groups/giant.rs) these are instances in the game, each in its mesh's
// own space, and what is left is written out for the engine's pipelines (`decode`): the vertices of the chunk it stands for.
#ifdef LIVE
cbuffer Frame : register(b1)
{
    uint Stamp;
    uint Instances, QueueRoom, GroupRoom;
    uint VisibleRoom, FeedbackRoom;
    uint VertexRoom, IndexRoom;      // of a frame: bytes, indices
    uint FirstVertex, FirstIndex;    // where that is
    uint Cursor;                     // where in `Stamps` it is said how much of it the frame's walks have used
    uint Fresh;                      // 1: none so far
};
// An instance (giant.rs `Instance`).
#define INSTANCE 384
static float4 Planes[10];            // as below
static float4 Eye[2];
static float4 Right, Up, Ahead, Held;
static uint How;
#define FIT 256                      // into the chunk's space: where, and how large
#define SCALE 272                    // the chunk's quantization; metres a unit of the grid
#define OFFSET 288                   // the same; and `How`
#define SIZE 304                     // bytes of a vertex, and where in it what is; ~0: it has none
#define TEXTURES 320                 // both, the colour; whether its triangles go round the other way
#define MIDDLE 336                   // of all of it in the world, 1/131072 m; its radius
#define CUT 352                      // the walk's number; the indices of the chunk itself; the file's first node, group
#define PAGES 368                    // and page
#else
cbuffer Frame : register(b0)
{
    row_major float4x4 Clip[2];
    float4 Planes[10];           // five an eye, inwards
    float4 Eye[2];               // w: metres allowed a metre of depth, straight ahead; the nearest there is
    float4 Right, Up, Ahead;     // of a camera held for both eyes (lens.rs); w: the tangents of the view's sides, Lens::turn
    float4 Held;                 // where it is; w: how far an eye may be from it
    float Step;
    uint Stamp;
    uint How;                    // 1: what neither eye's view holds is left out, 2: what is turned away; 4: clusters in colours; 8: flat
    uint Roots;
    uint Instances, QueueRoom, GroupRoom, VisibleRoom;
    uint FeedbackRoom;
    uint3 Unused;
};
#endif

ByteAddressBuffer Pool : register(t0);
ByteAddressBuffer Nodes : register(t1);
ByteAddressBuffer Groups : register(t2);
ByteAddressBuffer Places : register(t3);      // 16 bytes an instance: where, and how large; LIVE: INSTANCE bytes
ByteAddressBuffer Resident : register(t4);    // a word a page: its place in the pool and one, or 0
RWByteAddressBuffer Queue : register(u0);     // 8 bytes: instance, node
RWByteAddressBuffer Wanted : register(u1);    // 8 bytes: instance, group
RWByteAddressBuffer Visible : register(u2);   // 8 bytes: instance and, in bit 31, the eye; the cluster's word in the pool; behind all of them, how many
RWByteAddressBuffer Counters : register(u3);
RWByteAddressBuffer Stamps : register(u4);    // a word a page: the frame it was last told of
RWByteAddressBuffer Feedback : register(u5);  // a word: a page that was used; bit 31: that was missing
RWByteAddressBuffer Args : register(u6);

#define BEGIN 0
#define END 4
#define TAIL 8
#define WANTED 12
#define VISIBLE 16
#define TOLD 20
#define VISITED 24
#define LOOKED 28
#define TRIANGLES 32
#define MISSING 36
#define LOST 40
#define VERTICES 44
#define INDICES 48
#ifdef LIVE
// Of each instance, behind all these: vertices, indices, groups missing, 1: something of it was lost. After `place`: where its
// vertices (bytes) and its indices begin, and whether they are to be written.
#define OWN 64
RWByteAddressBuffer Vertices : register(u7);
RWByteAddressBuffer Indices : register(u8);
RWByteAddressBuffer Results : register(u9);   // vg_group_cut.hlsl's; its fourth word is 2 here
#endif

#ifdef LIVE
// What follows is about this instance.
void look(uint instance)
{
    const uint at = instance * INSTANCE;
    for (uint p = 0; p < 10; ++p)
        Planes[p] = asfloat(Places.Load4(at + p * 16));
    Eye[0] = asfloat(Places.Load4(at + 160)), Eye[1] = asfloat(Places.Load4(at + 176));
    Right = asfloat(Places.Load4(at + 192)), Up = asfloat(Places.Load4(at + 208)), Ahead = asfloat(Places.Load4(at + 224));
    Held = asfloat(Places.Load4(at + 240));
    How = Places.Load(at + OFFSET + 12);
}
float4 place_of(uint instance) { return float4(0, 0, 0, 1); }
uint3 bases(uint instance) { return Places.Load3(instance * INSTANCE + CUT + 8); }     // node, group, page
#else
void look(uint instance) {}
float4 place_of(uint instance) { return asfloat(Places.Load4(instance * 16)); }
uint3 bases(uint instance) { return 0; }
#endif
void lose(uint instance, uint what)
{
    Counters.InterlockedOr(LOST, what);
#ifdef LIVE
    Counters.InterlockedOr(OWN + instance * 16 + 12, 1);
#endif
}

float4 placed(float4 sphere, float4 place) { return float4(sphere.xyz * place.w + place.xyz, sphere.w * place.w); }
// Something finer is needed than what is this far off: Lens::allowed (lens.rs), as vg_group_cut.hlsl has it. What a point may
// be moved falls with its depth and with how far to the side it is, not with its distance from an eye.
bool over(float4 sphere, float error, float4 place)
{
    if (error < 0 || error > NEVER)
        return error >= 0;
    precise const float4 at = placed(sphere, place);
    precise const float3 to = at.xyz - Held.xyz;
    precise const float off = (length(to) + at.w + Held.w) * Ahead.w + Held.w;
    precise float depth = dot(Ahead.xyz, to) - at.w - off;
    if (!(depth > Eye[1].w))
        return true;
    precise const float depth_new = depth / (1.0f + Eye[0].w);
    precise const float moved = depth - depth_new;
    depth = depth_new;
    precise const float2 across = float2(abs(dot(Right.xyz, to)), abs(dot(Up.xyz, to))) + at.w;
    precise const float2 t = min((across + off + moved) / depth, float2(Right.w, Up.w));
    precise const float is = error * place.w;
    return !(is <= Eye[0].w * depth / sqrt(1 + dot(t, t)));
}
uint seen(float4 at)
{
    if (!(How & 1))
        return 3;
    uint mask = 3;
    for (uint p = 0; p < 10; ++p)
        if (dot(Planes[p].xyz, at.xyz) + Planes[p].w + at.w < 0)
            mask &= p < 5 ? 2 : 1;
    return mask;
}
void tell(uint page, bool missing)
{
    uint before;
    Stamps.InterlockedExchange(page * 4, Stamp, before);
    if (before == Stamp)
        return;
    uint to;
    Counters.InterlockedAdd(TOLD, 1, to);
    if (to < FeedbackRoom)
        Feedback.Store(to * 4, page | (missing ? 0x80000000u : 0));
}

#ifndef LIVE
[numthreads(64, 1, 1)]
void roots(uint i : SV_DispatchThreadID)
{
    if (i < Instances * Roots)
        Queue.Store2(i * 8, uint2(i / Roots, i % Roots));
}
#endif

[numthreads(1, 1, 1)]
void turn()
{
    const uint end = Counters.Load(END), tail = min(Counters.Load(TAIL), QueueRoom);
    Counters.Store2(BEGIN, uint2(end, tail));
    Args.Store3(0, uint3((tail - end + 63) / 64, 1, 1));
}

[numthreads(64, 1, 1)]
void nodes(uint i : SV_DispatchThreadID)
{
    const uint at = Counters.Load(BEGIN) + i;
    if (at >= Counters.Load(END))
        return;
    const uint2 item = Queue.Load2(at * 8);
    const float4 place = place_of(item.x);
    const uint3 from = bases(item.x);
    look(item.x);
    const float4 sphere = asfloat(Nodes.Load4(item.y * NODE));
    const uint3 rest = Nodes.Load3(item.y * NODE + 16);
    Counters.InterlockedAdd(VISITED, 1);
    if (!seen(placed(sphere, place)) || !over(sphere, asfloat(rest.x), place))
        return;
    uint to;
    if (rest.z & LEAF)
    {
        const uint which = rest.y + from.y, page = Groups.Load(which * 8) + from.z;
        const bool there = Resident.Load(page * 4) != 0;
        tell(page, !there);
        if (!there)
        {
            Counters.InterlockedAdd(MISSING, 1);
#ifdef LIVE
            Counters.InterlockedAdd(OWN + item.x * 16 + 8, 1);
#endif
            return;
        }
        Counters.InterlockedAdd(WANTED, 1, to);
        if (to < GroupRoom)
            Wanted.Store2(to * 8, uint2(item.x, which));
        else
            lose(item.x, 2);
        return;
    }
    Counters.InterlockedAdd(TAIL, rest.z, to);
    if (to + rest.z > QueueRoom)
        lose(item.x, 1);
    for (uint n = 0; n < rest.z; ++n)
        if (to + n < QueueRoom)
            Queue.Store2((to + n) * 8, uint2(item.x, rest.y + from.x + n));
}

[numthreads(1, 1, 1)]
void groups()
{
    // (no more than 65535 thread groups a side)
    const uint n = min(Counters.Load(WANTED), GroupRoom);
    Args.Store3(0, uint3(min(n, 256), (n + 255) / 256, 1));
}

[numthreads(32, 1, 1)]
void clusters(uint3 group : SV_GroupID, uint k : SV_GroupIndex)
{
    const uint which = group.y * 256 + group.x;
    if (which >= min(Counters.Load(WANTED), GroupRoom))
        return;
    const uint2 item = Wanted.Load2(which * 8);
    const uint2 where = Groups.Load2(item.y * 8);
    if (k >= where.y >> 16)
        return;
    const uint3 from = bases(item.x);
    const uint word = (Resident.Load((where.x + from.z) * 4) - 1) * 16384 + (where.y & 0xFFFF) + k * (CLUSTER / 4);
    const float4 place = place_of(item.x);
    look(item.x);
    const float4 finer = asfloat(Pool.Load4(word * 4 + 16));
    const uint2 made = Pool.Load2(word * 4 + 32);
    Counters.InterlockedAdd(LOOKED, 1);
    if (over(finer, asfloat(made.x), place) && Resident.Load((Groups.Load((made.y + from.y) * 8) + from.z) * 4))
        return;
    const float4 own = placed(asfloat(Pool.Load4(word * 4)), place);
    uint mask = seen(own);
    if (How & 2)
    {
        const uint packed = Pool.Load(word * 4 + CONE);
        const int4 cone = int4(packed << 24, packed << 16, packed << 8, packed) >> 24;
        for (uint e = 0; e < 2 && cone.w != 127; ++e)
        {
            const float3 to = own.xyz - Eye[e].xyz;
            if (dot(to, float3(cone.xyz) / 127.0f) >= cone.w / 127.0f * length(to) + own.w)
                mask &= ~(1u << e);
        }
    }
#ifdef LIVE
    // once for both eyes, with its place in what its instance has
    if (!mask)
        return;
    const uint counts = Pool.Load(word * 4 + COUNTS), own_at = OWN + item.x * 16;
    uint one, vertex, index;
    Counters.InterlockedAdd(VISIBLE, 1, one);
    Counters.InterlockedAdd(own_at, counts & 255, vertex);
    Counters.InterlockedAdd(own_at + 4, (counts >> 8 & 255) * 3, index);
    if (one < VisibleRoom)
        Visible.Store4(one * 16, uint4(word, vertex, index, item.x));
    else
        lose(item.x, 4);
}
#else
    const uint count = countbits(mask);
    if (!count)
        return;
    uint to;
    Counters.InterlockedAdd(VISIBLE, count, to);
    if (to + count > VisibleRoom)
    {
        lose(item.x, 4);
        return;
    }
    Counters.InterlockedAdd(TRIANGLES, (Pool.Load(word * 4 + COUNTS) >> 8 & 255) * count);
    for (uint bits = mask; bits; bits &= bits - 1)
        Visible.Store2(to++ * 8, uint2(item.x | firstbitlow(bits) << 31, word));
}
#endif

[numthreads(1, 1, 1)]
void draws()
{
    const uint n = min(Counters.Load(VISIBLE), VisibleRoom);
#ifndef LIVE
    Visible.Store(VisibleRoom * 8, n);   // (`mesh`: the last row of thread groups is not full)
#endif
    Args.Store3(0, uint3(min(n, 256), (n + 255) / 256, 1));
}

// `word`: of the pool; `at`: bits from there on (the pool has more of them than fit into 32).
uint field(uint word, uint at, uint bits)
{
    if (!bits)
        return 0;
    const uint by = at & 31, addr = (word + (at >> 5)) * 4;
    const uint lo = Pool.Load(addr);
    const uint hi = by + bits > 32 ? Pool.Load(addr + 4) : 0;
    return (by ? lo >> by | hi << (32 - by) : lo) & (~0u >> (32 - bits));
}
// The normal as the page has it, and two axes across it (src/vg_giant.cpp `basis`).
void basis(uint packed, out float3 n, out float3 a, out float3 b)
{
    const int x = int(packed & 4095) * 2 - 4095, y = int(packed >> 12 & 4095) * 2 - 4095, z = 4095 - abs(x) - abs(y);
    n = float3(x, y, z) / 4095.0f;
    if (z < 0)
        n.xy = (1 - abs(n.yx)) * float2(x < 0 ? -1.0f : 1.0f, y < 0 ? -1.0f : 1.0f);
    n = normalize(n);
    a = normalize(abs(z) < 2048 ? float3(-n.y, n.x, 0) : float3(0, -n.z, n.y));
    b = cross(n, a);
}
struct Point
{
    float3 at, normal, tangent;
    float side;
    float2 texture, texture1;
    uint colour;
};
Point point_of(uint head, uint page, uint t, float unit)
{
    const int3 base = asint(Pool.Load3(head + BASE));
    const uint bits = Pool.Load(head + BITS), more = Pool.Load(head + MORE);
    const uint3 size = uint3(bits & 31, bits >> 5 & 31, bits >> 10 & 31);
    const uint2 uv = uint2(bits >> 15 & 31, bits >> 20 & 31), uv1 = uint2(more & 31, more >> 5 & 31);
    const uint turn = more >> 10 & 1 ? 11 : 0, colour = more >> 11 & 1 ? 32 : 0;
    const uint word = page + Pool.Load(head + VERTICES_AT);
    uint at = t * (size.x + size.y + size.z + 24 + uv.x + uv.y + turn + uv1.x + uv1.y + colour);
    const int3 q = base + int3(field(word, at, size.x), field(word, at + size.x, size.y), field(word, at + size.x + size.y, size.z));
    at += size.x + size.y + size.z;
    Point p;
    float3 a, b;
    basis(field(word, at, 24), p.normal, a, b);
    at += 24;
    p.at = float3(q) * unit;
    p.texture = float2(asint(Pool.Load2(head + TEXTURE_AT)) + int2(field(word, at, uv.x), field(word, at + uv.x, uv.y))) / 32768.0f;
    at += uv.x + uv.y;
    const uint turned = field(word, at, turn);
    float s, c;
    sincos(float(turned & 1023) * (6.28318530718f / 1024), s, c);
    p.tangent = a * c + b * s;
    p.side = turned >> 10 ? -1.0f : 1.0f;
    at += turn;
    p.texture1 = float2(asint(Pool.Load2(head + TEXTURE1_AT)) + int2(field(word, at, uv1.x), field(word, at + uv1.x, uv1.y))) / 32768.0f;
    at += uv1.x + uv1.y;
    p.colour = colour ? field(word, at, 32) : Pool.Load(head + COLOUR);
    return p;
}

#ifdef LIVE
// The nearest there is (what `f32tof16` does with the rest is not said).
uint half_of(float v)
{
    const uint h = f32tof16(v);
    return abs(f16tof32(h + 1) - v) < abs(f16tof32(h) - v) ? h + 1 : h;
}
uint halves(float2 v) { return half_of(v.x) | half_of(v.y) << 16; }
uint dec4(float3 v, uint last) { const uint3 q = (uint3)round(saturate(v * 0.5f + 0.5f) * 1023); return q.x | q.y << 10 | q.z << 20 | last << 30; }
// Where each instance's lists go; what has no room, or of which not even the coarsest is there yet, is the chunk itself.
[numthreads(1, 1, 1)]
void place()
{
    // (what the frame's walks before these wrote is drawn by its later passes, too)
    uint2 used = Fresh ? 0 : Stamps.Load2(Cursor);
    uint2 all = 0;
    for (uint i = 0; i < Instances; ++i)
    {
        const uint4 is = Counters.Load4(OWN + i * 16), of = Places.Load4(i * INSTANCE + CUT), middle = Places.Load4(i * INSTANCE + MIDDLE);
        const uint bytes = is.x * Places.Load(i * INSTANCE + SIZE);
        const bool fits = used.x + bytes <= VertexRoom && used.y + is.y <= IndexRoom;
        const bool whole = is.w || !fits || (!is.y && is.z);
        if (!fits)
            Counters.InterlockedOr(LOST, 8);
        Results.Store4(of.x * 32, whole ? uint4(0, of.y, 0, 1) : is.y == 0 ? uint4(FirstIndex, 0, FirstVertex, 2) : uint4(FirstIndex + used.y, is.y, FirstVertex + used.x, 2));
        Results.Store4(of.x * 32 + 16, middle);
        Counters.Store4(OWN + i * 16, uint4(FirstVertex + used.x, FirstIndex + used.y, !whole, 0));
        all += is.xy;
        if (!whole)
            used += uint2(bytes, is.y);
    }
    Stamps.Store2(Cursor, used);
    Counters.Store2(VERTICES, all);
}
[numthreads(128, 1, 1)]
void decode(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    const uint which = group.y * 256 + group.x;
    if (which >= min(Counters.Load(VISIBLE), VisibleRoom))
        return;
    const uint4 item = Visible.Load4(which * 16);
    const uint3 to = Counters.Load3(OWN + item.w * 16);
    if (!to.z)
        return;
    const uint head = item.x * 4, page = item.x & ~16383u, counts = Pool.Load(head + COUNTS), of = item.w * INSTANCE;
    if (t < (counts & 255))
    {
        const float4 fit = asfloat(Places.Load4(of + FIT)), scale = asfloat(Places.Load4(of + SCALE));
        const float3 offset = asfloat(Places.Load3(of + OFFSET));
        const uint4 layout = Places.Load4(of + SIZE);
        const uint3 textures = Places.Load3(of + TEXTURES);
        const Point p = point_of(head, page, t, scale.w);
        const uint at = to.x + (item.y + t) * layout.x;
        for (uint w = 0; w < layout.x; w += 4)
            Vertices.Store(at + w, 0);
        const int3 q = (int3)round(clamp((p.at * fit.w + fit.xyz - offset) / scale.xyz, -1, 1) * 32767);
        Vertices.Store2(at + layout.y, uint2((q.x & 0xFFFF) | q.y << 16, (q.z & 0xFFFF) | 32767u << 16));
        if (layout.z != ~0u)
            Vertices.Store(at + layout.z, dec4(p.normal, 3));
        if (layout.w != ~0u)
            Vertices.Store(at + layout.w, dec4(p.tangent, p.side < 0 ? 0 : 3));
        if (textures.x != ~0u)
            Vertices.Store(at + textures.x, halves(p.texture));
        if (textures.y != ~0u)
            Vertices.Store(at + textures.y, halves(p.texture1));
        if (textures.z != ~0u)
            Vertices.Store(at + textures.z, p.colour);
    }
    if (t < (counts >> 8 & 255))
    {
        const uint three = field(page + Pool.Load(head + TRIANGLES_AT), t * 18, 18);
        const uint3 i = item.y + uint3(three & 63, three >> 6 & 63, three >> 12);
        Indices.Store3((to.y + item.z + t * 3) * 4, Places.Load(of + TEXTURES + 12) ? i.xzy : i);
    }
}
#else
// ---- the picture

ByteAddressBuffer Drawn : register(t5);       // `Visible`
struct Corner
{
    float4 at : SV_Position;
    float3 normal : NORMAL;
    float3 place : PLACE;
};
struct Side
{
    uint eye : SV_ViewportArrayIndex;
    nointerpolation uint cluster : WHICH;
};
[outputtopology("triangle")]
[numthreads(128, 1, 1)]
void mesh(uint3 group : SV_GroupID, uint t : SV_GroupIndex, out vertices Corner corners[64], out indices uint3 triangles[124], out primitives Side sides[124])
{
    const uint2 item = Drawn.Load2((group.y * 256 + group.x) * 8);
    const uint head = item.y * 4, page = item.y & ~16383u, counts = Pool.Load(head + COUNTS);
    uint vertex_count = counts & 255, triangle_count = counts >> 8 & 255;
    // (the last row of thread groups is not full)
    const uint all = Drawn.Load(VisibleRoom * 8);
    if (group.y * 256 + group.x >= min(all, VisibleRoom))
        vertex_count = 0, triangle_count = 0;
    SetMeshOutputCounts(vertex_count, triangle_count);
    const uint eye = item.x >> 31;
    if (t < vertex_count)
    {
        const float4 place = asfloat(Places.Load4((item.x & 0x7FFFFFFF) * 16));
        const Point p = point_of(head, page, t, Step);
        Corner c;
        c.place = p.at * place.w + place.xyz;
        c.at = mul(float4(c.place, 1), Clip[eye]);
        c.normal = p.normal;
        corners[t] = c;
    }
    if (t < triangle_count)
    {
        const uint three = field(page + Pool.Load(head + TRIANGLES_AT), t * 18, 18);
        triangles[t] = uint3(three & 63, three >> 6 & 63, three >> 12);
        Side s;
        s.eye = eye, s.cluster = item.y;
        sides[t] = s;
    }
}

float4 color(Corner c, Side s) : SV_Target
{
    // (8: the triangles as they are, whatever normals their corners have)
    const float3 flat = normalize(cross(ddx(c.place), ddy(c.place)));
    const float3 n = How & 8 ? flat * (dot(flat, c.normal) < 0 ? -1.0f : 1.0f) : normalize(c.normal);
    const float light = saturate(dot(n, normalize(float3(0.5f, 0.7f, 0.4f)))) * 0.9f + 0.1f + 0.08f * n.z;
    float3 of = float3(0.62f, 0.57f, 0.5f);
    if (How & 4)
    {
        const uint h = s.cluster * 2654435761u;
        of = 0.25f + 0.75f * float3(h >> 8 & 255, h >> 16 & 255, h >> 24) / 255.0f;
    }
    return float4(pow(of * light, 1 / 2.2f), 1);
}
#endif
