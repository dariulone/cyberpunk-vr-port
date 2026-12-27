// Two targets as the bytes they are (rust/crates/cvr-render/src/virtual_geometry/groups/proof.rs): how many words differ,
// how many are not what they were cleared to, in either eye's half, and the first that differs.
// Compiled by rust/crates/cvr-render/build.rs.

ByteAddressBuffer A : register(t0);
ByteAddressBuffer B : register(t1);
RWByteAddressBuffer Out : register(u0);  // a target: words that differ, words drawn left and right; behind 16 of them the
                                         // first that differs, of the first eight and of the others
cbuffer Target : register(b0)
{
    uint Pitch;     // bytes
    uint Width;     // words
    uint Height;
    uint Index;
};
static const uint FIRST = 16 * 12;

[numthreads(16, 8, 1)]
void main(uint2 at : SV_DispatchThreadID)
{
    if (Index >> 31)
    {
        // a check of this check: Out is the second copy, and one bit of it changes
        uint was;
        if (all(at == 0))
            Out.InterlockedXor(Height / 2 * Pitch + Width / 4 * 4, 1, was);
        return;
    }
    if (at.x >= Width || at.y >= Height)
        return;
    const uint byte = at.y * Pitch + at.x * 4;
    const uint a = A.Load(byte), b = B.Load(byte);
    uint before;
    if ((a | b) != 0)
        Out.InterlockedAdd(Index * 12 + (at.x < Width / 2 ? 4 : 8), 1);
    if (a == b)
        return;
    Out.InterlockedAdd(Index * 12, 1);
    const uint first = FIRST + Index / 8 * 24;
    Out.InterlockedAdd(first, 1, before);
    if (before == 0)
    {
        Out.Store4(first + 4, uint4(Index, at.x, at.y, a));
        Out.Store(first + 20, b);
    }
}
