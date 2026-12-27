// Stage 6: GPU Spatial BVH Hierarchical Traversal (instance -> BVH -> candidate clusters) (cs_6_6).
// Prunes entire occluded / off-frustum subtrees without touching their child nodes or leaf clusters,
// proving O(visible) scaling under 10x hidden geometry growth (P06-04).

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);
cbuffer BvhRoot : register(b1) {
    uint max_candidates;
    uint pad_b1;
    uint pad_b2;
    uint pad_b3;
};

StructuredBuffer<VgInstance> t_instances      : register(t0);
StructuredBuffer<VgBvhNode>  t_bvh_nodes      : register(t1);
StructuredBuffer<uint>       t_bvh_order      : register(t2);
StructuredBuffer<VgCluster>  t_clusters       : register(t3);
StructuredBuffer<uint>       t_group_refined  : register(t4);
StructuredBuffer<uint>       t_page_resident  : register(t5);
Texture2D<float>             t_hiz_left       : register(t6);
Texture2D<float>             t_hiz_right      : register(t7);

// Output candidate pairs packed as uint2(inst_id, local_cid)
RWStructuredBuffer<uint2> u_candidates : register(u0);
// u_bvh_stats byte offsets:
//  0: visited_nodes
//  4: pruned_subtrees
//  8: visited_leaves
// 12: emitted_candidates
// 16: overflow_flag
RWByteAddressBuffer       u_bvh_stats  : register(u1);

bool bvh_node_visible_any_eye(VgBvhNode nd, VgInstance inst) {
    bool do_frustum = (cb_frame.flags & VG_FRAME_FLAG_FRUSTUM) != 0u;
    bool do_hiz     = (cb_frame.flags & VG_FRAME_FLAG_HIZ) != 0u;
    bool reverse_z  = (cb_frame.flags & VG_FRAME_FLAG_REVERSE_Z) != 0u;

    [unroll]
    for (uint e = 0; e < 2; ++e) {
        VgEyeCamera eye = cb_frame.eyes[e];
        if (do_frustum && !vg_frustum_visible(eye, nd.aabb_min, nd.aabb_max, inst.world)) {
            continue;
        }
        if (do_hiz) {
            bool occ = (e == 0u)
                ? vg_hiz_culled(eye, nd.aabb_min, nd.aabb_max, inst.world, t_hiz_left,  cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, reverse_z, cb_frame.hiz_epsilon)
                : vg_hiz_culled(eye, nd.aabb_min, nd.aabb_max, inst.world, t_hiz_right, cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, reverse_z, cb_frame.hiz_epsilon);
            if (occ) continue;
        }
        return true;
    }
    return false;
}

[numthreads(64, 1, 1)]
void bvh_traverse_instances(uint3 dtid : SV_DispatchThreadID) {
    uint inst_id = dtid.x;
    if (inst_id >= cb_frame.instance_count) return;

    VgInstance inst = t_instances[inst_id];
    if (inst.bvh_node_count == 0u) return;

    uint stack[64];
    uint sp = 0u;
    stack[sp++] = inst.bvh_root_node;

    uint local_visited = 0u;
    uint local_pruned = 0u;
    uint local_leaves = 0u;

    while (sp > 0u) {
        uint node_idx = stack[--sp];
        VgBvhNode nd = t_bvh_nodes[node_idx];
        local_visited++;

        if (!bvh_node_visible_any_eye(nd, inst)) {
            local_pruned++;
            continue;
        }

        if (nd.is_leaf != 0u) {
            local_leaves++;
            uint base = 0u;
            u_bvh_stats.InterlockedAdd(12u, nd.right_or_count, base);
            if (base + nd.right_or_count > max_candidates) {
                u_bvh_stats.Store(16u, 1u);
                continue;
            }
            for (uint k = 0u; k < nd.right_or_count; ++k) {
                uint local_cid = t_bvh_order[nd.child_begin + k];
                u_candidates[base + k] = uint2(inst_id, local_cid);
            }
        } else {
            if (sp + 2u <= 64u) {
                stack[sp++] = nd.right_or_count; // right child
                stack[sp++] = nd.child_begin;    // left child
            } else {
                u_bvh_stats.Store(16u, 1u);
            }
        }
    }

    if (local_visited > 0u) u_bvh_stats.InterlockedAdd(0u, local_visited);
    if (local_pruned  > 0u) u_bvh_stats.InterlockedAdd(4u, local_pruned);
    if (local_leaves  > 0u) u_bvh_stats.InterlockedAdd(8u, local_leaves);
}
