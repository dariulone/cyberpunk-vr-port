// Early GPU-Driven Upstream Path: Batched Persistent Scene Visibility + LOD + Command Generation (cs_6_6)
// Evaluates ALL persistent registered static scene instances in ONE batched GPU dispatch:
//   - Independent Left & Right eye 6-plane Frustum Culling
//   - Independent Left & Right eye Reverse-Z Stereo Hi-Z Occlusion Culling
//   - Stereo Foveated LOD error score
//   - Direct GPU Multi-Draw ExecuteIndirect command generation (with GPU pCountBuffer) for Stage 3 Depth Prepass!

#include "vg_common.hlsli"

struct VgSceneInstance {
    row_major float4x4 world;
    float3 aabb_min;
    float  bounding_radius;
    float3 aabb_max;
    float  lod_error_max;
    uint   mega_index_start;
    uint   mega_index_count;
    uint   mega_base_vertex;
    uint   flags; // bit0=active, bit1=stage3_depth_mega, bit2=mirrored
    uint   slot_id;
    uint   cluster_count;
    uint   _pad0;
    uint   _pad1;
};

struct VgDepthIndirectCmd {
    uint              instance_slot;
    VgDrawIndexedArgs draw;
};

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer SceneVisRoot : register(b1) {
    uint instance_count;
    uint max_depth_cmds;
    uint emit_depth_cmds;
    uint _pad_root;
};

StructuredBuffer<VgSceneInstance> t_scene_instances : register(t0);
Texture2D<float>                  t_hiz_left        : register(t6);
Texture2D<float>                  t_hiz_right       : register(t7);

RWStructuredBuffer<uint>               u_vis_flags    : register(u0);
RWStructuredBuffer<VgDepthIndirectCmd> u_depth_cmds   : register(u1);
RWByteAddressBuffer                    u_scene_counts : register(u2);
// u_scene_counts offsets:
//   [0]  depth_cmd_count (used directly as ExecuteIndirect pCountBuffer!)
//   [4]  frustum_culled_both
//   [8]  hiz_culled_both
//   [12] visible_both
//   [16] visible_left_only
//   [20] visible_right_only
//   [24] lod_coarsened
//   [28] total_tested

// Uses exact conservative `vg_frustum_visible` & `vg_hiz_culled` from `vg_common.hlsli`
// (including 2x2 texel boundary mip step-up so wide foreground meshes can never self-occlude!).

[numthreads(64, 1, 1)]
void scene_vis_and_cmdgen(uint3 dtid : SV_DispatchThreadID) {
    uint idx = dtid.x;
    if (idx >= instance_count) return;

    VgSceneInstance inst = t_scene_instances[idx];
    if ((inst.flags & 1u) == 0u) {
        u_vis_flags[idx] = 0u;
        return;
    }

    u_scene_counts.InterlockedAdd(28u, 1u);

    float3 bmin = inst.aabb_min;
    float3 bmax = inst.aabb_max;

    bool frust_l = ((cb_frame.flags & VG_FRAME_FLAG_FRUSTUM) == 0u) || vg_frustum_visible(cb_frame.eyes[0], bmin, bmax, inst.world);
    bool frust_r = ((cb_frame.flags & VG_FRAME_FLAG_FRUSTUM) == 0u) || vg_frustum_visible(cb_frame.eyes[1], bmin, bmax, inst.world);

    if (!frust_l && !frust_r) {
        u_vis_flags[idx] = 0u;
        u_scene_counts.InterlockedAdd(4u, 1u);
        return;
    }

    bool hiz_vis_l = frust_l;
    bool hiz_vis_r = frust_r;
    if ((cb_frame.flags & VG_FRAME_FLAG_HIZ) != 0u) {
        // Conservative 6m near-field guard for upstream whole-mesh skipping: foreground street/floor props
        // within 6m of the VR player always proceed to exact per-cluster culling (zero near-field self-occlusion!).
        float3 c_w = vg_mul_world(0.5f * (bmin + bmax), inst.world);
        float d_l = length(c_w - cb_frame.eyes[0].eye_pos.xyz);
        float d_r = length(c_w - cb_frame.eyes[1].eye_pos.xyz);
        if (min(d_l, d_r) > 6.0f + inst.bounding_radius) {
            bool rev_z = (cb_frame.flags & VG_FRAME_FLAG_REVERSE_Z) != 0u;
            float up_eps = max(cb_frame.hiz_epsilon, 2e-3f);
            if (hiz_vis_l && vg_hiz_culled(cb_frame.eyes[0], bmin, bmax, inst.world, t_hiz_left,  cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, rev_z, up_eps)) hiz_vis_l = false;
            if (hiz_vis_r && vg_hiz_culled(cb_frame.eyes[1], bmin, bmax, inst.world, t_hiz_right, cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, rev_z, up_eps)) hiz_vis_r = false;
        }
    }

    if (!hiz_vis_l && !hiz_vis_r) {
        u_vis_flags[idx] = (frust_l ? 1u : 0u) | (frust_r ? 2u : 0u);
        u_scene_counts.InterlockedAdd(8u, 1u);
        return;
    }

    if (hiz_vis_l && hiz_vis_r)      u_scene_counts.InterlockedAdd(12u, 1u);
    else if (hiz_vis_l)              u_scene_counts.InterlockedAdd(16u, 1u);
    else                             u_scene_counts.InterlockedAdd(20u, 1u);

    // Stereo LOD coarsening hint (for persistent scene telemetry)
    float3 center = 0.5f * (bmin + bmax);
    VgInstance dummy;
    dummy.world = inst.world;
    dummy.prev_world = inst.world;
    dummy.inv_world_r0 = float4(1,0,0,0);
    dummy.inv_world_r1 = float4(0,1,0,0);
    dummy.inv_world_r2 = float4(0,0,1,0);
    dummy.stretch_upper_bound = 1.0f;
    dummy.mesh_id = 0u;
    dummy.material_id = 0u;
    dummy.flags = 0u;
    dummy.cluster_begin = 0u;
    dummy.cluster_count = inst.cluster_count;
    dummy.group_begin = 0u;
    dummy.group_count = 0u;
    dummy.generation = 0u;
    dummy.bvh_root_node = 0u;
    dummy.bvh_node_count = 0u;
    dummy.page_offset = 0u;

    bool coarsen = false;
    if ((cb_frame.flags & VG_FRAME_FLAG_LOD) != 0u && inst.lod_error_max > 0.0f) {
        float score = vg_stereo_lod_score(cb_frame, dummy, center, max(inst.bounding_radius, 0.01f), inst.lod_error_max);
        if (score <= 1.0f) {
            coarsen = true;
            u_scene_counts.InterlockedAdd(24u, 1u);
        }
    }

    uint flags_out = (frust_l ? 1u : 0u) | (frust_r ? 2u : 0u) | (hiz_vis_l ? 4u : 0u) | (hiz_vis_r ? 8u : 0u) | (coarsen ? 16u : 0u);
    u_vis_flags[idx] = flags_out;

    // GPU Command Generation: emit direct Multi-Draw ExecuteIndirect command for Stage 3 Depth Prepass Mega-Buffer!
    if (emit_depth_cmds != 0u && (inst.flags & 2u) != 0u && inst.mega_index_count > 0u) {
        uint cmd_slot = 0u;
        u_scene_counts.InterlockedAdd(0u, 1u, cmd_slot);
        if (cmd_slot < max_depth_cmds) {
            VgDepthIndirectCmd cmd;
            cmd.instance_slot = idx;
            cmd.draw.index_count_per_instance = inst.mega_index_count;
            cmd.draw.instance_count = 1u;
            cmd.draw.start_index_location = inst.mega_index_start;
            cmd.draw.base_vertex_location = int(inst.mega_base_vertex);
            cmd.draw.start_instance_location = 0u;
            u_depth_cmds[cmd_slot] = cmd;
        }
    }
}
