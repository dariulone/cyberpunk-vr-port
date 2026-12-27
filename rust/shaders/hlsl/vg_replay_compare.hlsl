// Stage 2 (P02-01): Independent GPU Bit-Exact Replay Comparator (cs_6_6).
// Compares Branch A (game original IB) vs Branch B (VG owned independent IB copy) across BOTH Left & Right eyes
// on Depth (R32_FLOAT) + MRT0..MRT3 (bit-exact uint comparison), AND checks non-zero pixel contribution vs PreDraw!

cbuffer ReplayCompareRoot : register(b0) {
    uint width;
    uint height;
    uint half_w;
    uint mrt_count; // 0..4
};

Texture2D<float>  t_depth_a    : register(t0);
Texture2D<float>  t_depth_b    : register(t1);
Texture2D<float>  t_depth_pre  : register(t2);
Texture2D<float4> t_mrt0_a     : register(t3);
Texture2D<float4> t_mrt0_b     : register(t4);
Texture2D<float4> t_mrt0_pre   : register(t5);
Texture2D<float4> t_mrt1_a     : register(t6);
Texture2D<float4> t_mrt1_b     : register(t7);
Texture2D<float4> t_mrt2_a     : register(t8);
Texture2D<float4> t_mrt2_b     : register(t9);
Texture2D<float2> t_mrt3_a     : register(t10);
Texture2D<float2> t_mrt3_b     : register(t11);

// u_out byte offsets (32 bytes):
//  0: mismatched_bits
//  4: left_changed_px
//  8: right_changed_px
// 12: first_bad_xy ((y << 16) | x)
// 16: first_bad_plane (0=depth, 1..4=MRT0..3)
// 20: first_expected_bits
// 24: first_actual_bits
// 28: completed_magic (0x56475232 = "VGR2")
RWByteAddressBuffer u_out : register(u0);

void record_mismatch(uint2 xy, uint plane, uint exp_bits, uint act_bits) {
    uint prev = 0u;
    u_out.InterlockedAdd(0u, 1u, prev);
    if (prev == 0u) {
        u_out.Store(12u, (xy.y << 16) | (xy.x & 0xFFFFu));
        u_out.Store(16u, plane);
        u_out.Store(20u, exp_bits);
        u_out.Store(24u, act_bits);
    }
}

[numthreads(8, 8, 1)]
void replay_compare(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x == 0u && dtid.y == 0u) {
        u_out.Store(28u, 0x56475232u); // "VGR2"
    }
    if (dtid.x >= width || dtid.y >= height) return;

    int3 p = int3(dtid.xy, 0);
    uint da   = asuint(t_depth_a.Load(p));
    uint db   = asuint(t_depth_b.Load(p));
    uint dpre = asuint(t_depth_pre.Load(p));

    if (da != db) {
        record_mismatch(dtid.xy, 0u, da, db);
    }

    bool changed = (db != dpre);

    if (mrt_count >= 1u) {
        uint4 a0 = asuint(t_mrt0_a.Load(p));
        uint4 b0 = asuint(t_mrt0_b.Load(p));
        uint4 p0 = asuint(t_mrt0_pre.Load(p));
        if (any(a0 != b0)) {
            record_mismatch(dtid.xy, 1u, a0.x, b0.x);
        }
        if (any(b0 != p0)) changed = true;
    }
    if (mrt_count >= 2u) {
        uint4 a1 = asuint(t_mrt1_a.Load(p));
        uint4 b1 = asuint(t_mrt1_b.Load(p));
        if (any(a1 != b1)) record_mismatch(dtid.xy, 2u, a1.x, b1.x);
    }
    if (mrt_count >= 3u) {
        uint4 a2 = asuint(t_mrt2_a.Load(p));
        uint4 b2 = asuint(t_mrt2_b.Load(p));
        if (any(a2 != b2)) record_mismatch(dtid.xy, 3u, a2.x, b2.x);
    }
    if (mrt_count >= 4u) {
        uint2 a3 = asuint(t_mrt3_a.Load(p));
        uint2 b3 = asuint(t_mrt3_b.Load(p));
        if (any(a3 != b3)) record_mismatch(dtid.xy, 4u, a3.x, b3.x);
    }

    if (changed) {
        uint eye_off = (dtid.x < half_w) ? 4u : 8u;
        u_out.InterlockedAdd(eye_off, 1u);
    }
}
