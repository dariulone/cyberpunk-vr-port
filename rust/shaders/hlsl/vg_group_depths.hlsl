// The farthest depth in every square of an eye's picture, level by level (rust/crates/cvr-render/src/virtual_geometry/
// groups): of 2x2 of the level before, the first of 2x2 pixels. Depth is 1 at the near plane and 0 far away: the farthest
// is the smallest, and where nothing was drawn it is 0. A picture of odd size ends in squares of what is there.
// A group makes up to six levels of its square, for one eye: a picture takes two dispatches, and one wait between them.
// Compiled by rust/crates/cvr-render/build.rs.

ByteAddressBuffer Depth : register(t0);
RWByteAddressBuffer Levels : register(u0);
cbuffer Level : register(b0)
{
    uint2 From;     // the byte the source begins at, for either eye
    uint Pitch;     // and a row of it has
    uint FromWidth;
    uint FromHeight;
    uint To;        // the byte the first of these levels begins at; the next one begins where it ends
    uint EyeBytes;  // and the other eye's, so much behind
    uint How;       // how many levels; 16: the source is the picture
};
#define SIDE 32
groupshared float Square[SIDE * SIDE];

float source(uint eye, uint2 p)
{
    const uint at = From[eye] + p.y * Pitch + p.x * 4;
    return asfloat(How & 16 ? Depth.Load(at) : Levels.Load(at));
}

[numthreads(SIDE, SIDE, 1)]
void main(uint3 group : SV_GroupID, uint3 t : SV_GroupThreadID, uint3 id : SV_DispatchThreadID)
{
    uint2 size = (uint2(FromWidth, FromHeight) + 1) / 2;
    uint to = To + group.z * EyeBytes;
    // (beyond the picture's end nothing is far)
    float farthest = 1e30f;
    if (all(id.xy < size))
    {
        const uint2 a = id.xy * 2, b = min(a + 1, uint2(FromWidth, FromHeight) - 1);
        farthest = min(min(source(group.z, a), source(group.z, uint2(b.x, a.y))), min(source(group.z, uint2(a.x, b.y)), source(group.z, b)));
        Levels.Store(to + (id.y * size.x + id.x) * 4, asuint(farthest));
    }
    Square[t.y * SIDE + t.x] = farthest;
    for (uint k = 1; k < 6; ++k)
    {
        GroupMemoryBarrierWithGroupSync();
        to += size.x * size.y * 4;
        size = (size + 1) / 2;
        // the threads at the corners of the squares of this level; what they read is written by the ones of the level before
        const uint step = 1u << k, half_ = step >> 1;
        if (k >= (How & 15) || any(t.xy & (step - 1)))
            continue;
        const uint at = t.y * SIDE + t.x;
        farthest = min(min(Square[at], Square[at + half_]), min(Square[at + half_ * SIDE], Square[at + half_ * SIDE + half_]));
        Square[at] = farthest;
        const uint2 place = id.xy >> k;
        if (all(place < size))
            Levels.Store(to + (place.y * size.x + place.x) * 4, asuint(farthest));
    }
}
