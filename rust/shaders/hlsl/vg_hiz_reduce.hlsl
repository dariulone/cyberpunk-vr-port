// Stage 4: Stereo Independent Reverse-Z / Normal-Z Hi-Z Pyramid Builder (cs_6_6)
// Strictly clamps to each eye's source rect so side-by-side L/R never bleed across the seam!
// Covers 3x3 conservative footprint whenever source width or height is odd.

cbuffer HiZParams : register(b0) {
    uint src_origin_x;
    uint src_origin_y;
    uint src_width;
    uint src_height;
    uint dst_width;
    uint dst_height;
    uint reverse_z; // 1 = reverse-Z (MIN reduction), 0 = normal-Z (MAX reduction)
    uint pad0;
};

Texture2D<float>   t_src_depth : register(t0);
RWTexture2D<float> u_dst_mip   : register(u0);

float reduce2(float a, float b) {
    return (reverse_z != 0) ? min(a, b) : max(a, b);
}

[numthreads(8, 8, 1)]
void hiz_copy_mip0(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= dst_width || dtid.y >= dst_height) return;
    uint sx = src_origin_x + min(dtid.x, src_width - 1u);
    uint sy = src_origin_y + min(dtid.y, src_height - 1u);
    u_dst_mip[dtid.xy] = t_src_depth.Load(int3(sx, sy, 0));
}

[numthreads(8, 8, 1)]
void hiz_reduce_mip(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= dst_width || dtid.y >= dst_height) return;

    uint base_x = dtid.x * 2u;
    uint base_y = dtid.y * 2u;
    uint max_x = src_width - 1u;
    uint max_y = src_height - 1u;

    float d00 = t_src_depth.Load(int3(min(base_x + 0u, max_x), min(base_y + 0u, max_y), 0));
    float d10 = t_src_depth.Load(int3(min(base_x + 1u, max_x), min(base_y + 0u, max_y), 0));
    float d01 = t_src_depth.Load(int3(min(base_x + 0u, max_x), min(base_y + 1u, max_y), 0));
    float d11 = t_src_depth.Load(int3(min(base_x + 1u, max_x), min(base_y + 1u, max_y), 0));
    float acc = reduce2(reduce2(d00, d10), reduce2(d01, d11));

    // Odd-dimension conservative edge expansion: cover the trailing odd column/row
    bool odd_x = ((src_width & 1u) != 0u) && (dtid.x + 1u == dst_width);
    bool odd_y = ((src_height & 1u) != 0u) && (dtid.y + 1u == dst_height);

    if (odd_x) {
        float d20 = t_src_depth.Load(int3(min(base_x + 2u, max_x), min(base_y + 0u, max_y), 0));
        float d21 = t_src_depth.Load(int3(min(base_x + 2u, max_x), min(base_y + 1u, max_y), 0));
        acc = reduce2(acc, reduce2(d20, d21));
    }
    if (odd_y) {
        float d02 = t_src_depth.Load(int3(min(base_x + 0u, max_x), min(base_y + 2u, max_y), 0));
        float d12 = t_src_depth.Load(int3(min(base_x + 1u, max_x), min(base_y + 2u, max_y), 0));
        acc = reduce2(acc, reduce2(d02, d12));
    }
    if (odd_x && odd_y) {
        float d22 = t_src_depth.Load(int3(min(base_x + 2u, max_x), min(base_y + 2u, max_y), 0));
        acc = reduce2(acc, d22);
    }

    u_dst_mip[dtid.xy] = acc;
}
