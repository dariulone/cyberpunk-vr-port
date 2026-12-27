// Stages 4 & 5: Stereo Frustum + Normal Cone + 2-Pass Independent L/R Hi-Z Culling,
// Compact Index Buffer Scatter, and ExecuteIndirect / DispatchMesh Argument Publication (cs_6_6).

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);

StructuredBuffer<VgInstance> t_instances      : register(t0);
StructuredBuffer<VgCluster>  t_clusters       : register(t1);
StructuredBuffer<uint>       t_group_refined  : register(t2);
StructuredBuffer<uint>       t_page_resident  : register(t3);
StructuredBuffer<uint>       t_cluster_remap  : register(t4);
ByteAddressBuffer            t_local_indices  : register(t5); // packed uint8 local indices
Texture2D<float>             t_hiz_left       : register(t6);
Texture2D<float>             t_hiz_right      : register(t7);

RWStructuredBuffer<VgVisibleCluster> u_visible_clusters : register(u0);
RWStructuredBuffer<uint>             u_compact_ib       : register(u1);
RWByteAddressBuffer                  u_counters         : register(u2);
// u_counters layout (byte offsets):
//  0: visible_cluster_count (union / all masks)
//  4: compact_index_count
//  8: overflow_flag (0 = ok, 1 = fallback required)
// 12: stat_visible_both (11)
// 16: stat_visible_left_only (01)
// 20: stat_visible_right_only (10)
// 24: stat_culled_frustum
// 28: stat_culled_cone
// 32: stat_culled_hiz
// 36: stat_lod_inactive
// 40: stat_page_missing
// 44: sw_raster_cluster_count (Stage 11 micro-tri clusters)
// 48: hw_raster_cluster_count (Stage 11 large/near clusters)

RWStructuredBuffer<VgDrawIndexedArgs> u_draw_args       : register(u3); // [0] union, [1] L-only, [2] R-only, [3] Both
RWStructuredBuffer<VgDispatchArgs>    u_dispatch_mesh   : register(u4); // [0] DispatchMesh(visible_clusters, 1, 1)
RWStructuredBuffer<uint>              u_prev_culled     : register(u5); // 2-pass occlusion bitset (0=not drawn in pass1, 1=drawn in pass1)

uint load_local_index_u8(uint byte_idx) {
    uint word = t_local_indices.Load(byte_idx & ~3u);
    uint shift = (byte_idx & 3u) * 8u;
    return (word >> shift) & 0xFFu;
}

// Shared per-(instance, cluster) evaluation routine used by both flat dispatch and BVH-fed candidate culling.
void evaluate_cluster_candidate(uint inst_id, uint local_cid) {
    VgInstance inst = t_instances[inst_id];
    uint cid = inst.cluster_begin + local_cid;
    VgCluster cl = t_clusters[cid];
    uint group_state_base = inst_id * cb_frame.group_count;
    uint prev_slot = inst_id * cb_frame.cluster_count + local_cid;

    // 1. Check DAG LOD cut membership (if LOD enabled)
    bool active = true;
    if ((cb_frame.flags & VG_FRAME_FLAG_LOD) != 0u) {
        bool p_open = (cl.parent_group_id == VG_INVALID_ID) || (t_group_refined[group_state_base + cl.parent_group_id] != 0u);
        bool s_closed = (cl.creator_group_id == VG_INVALID_ID) || (t_group_refined[group_state_base + cl.creator_group_id] == 0u);
        active = p_open && s_closed;
    } else {
        active = ((cl.flags & VG_CLUSTER_FLAG_IS_LEAF) != 0u);
    }
    if (!active) {
        u_counters.InterlockedAdd(36u, 1u);
        return;
    }

    // 2. Check residency (roots are always resident; safety guard!)
    uint page_idx = (cl.page_id != VG_INVALID_ID) ? (inst.page_offset + cl.page_id) : VG_INVALID_ID;
    uint page_entry = (page_idx != VG_INVALID_ID) ? t_page_resident[page_idx] : 1u;
    if (page_entry == 0u) {
        u_counters.InterlockedAdd(40u, 1u);
        return;
    }

    // 3. Two-pass guard: in pass 2, skip clusters already emitted in pass 1
    bool second_pass = (cb_frame.flags & VG_FRAME_FLAG_TWOPASS_2ND) != 0u;
    uint already_drawn_mask = second_pass ? u_prev_culled[prev_slot] : 0u;
    if (second_pass && already_drawn_mask == 3u) return;

    bool do_frustum = (cb_frame.flags & VG_FRAME_FLAG_FRUSTUM) != 0u;
    bool do_cone    = (cb_frame.flags & VG_FRAME_FLAG_CONE) != 0u;
    bool do_hiz     = (cb_frame.flags & VG_FRAME_FLAG_HIZ) != 0u;
    bool reverse_z  = (cb_frame.flags & VG_FRAME_FLAG_REVERSE_Z) != 0u;

    bool multi_union = (cb_frame.flags & VG_FRAME_FLAG_MULTI_INST_UNION) != 0u;
    if (multi_union && inst_id > 0u) return;

    uint vis_mask = 0u;
    uint fail_frustum = 0u;
    uint fail_cone = 0u;
    uint fail_hiz = 0u;
    uint rep_inst_id = inst_id;
    VgInstance rep_inst = inst;

    uint n_check = multi_union ? min(cb_frame.instance_count, 32u) : 1u;
    for (uint ii = 0u; ii < n_check; ++ii) {
        uint cur_id = multi_union ? ii : inst_id;
        VgInstance cur_inst = inst;
        if (cur_id != inst_id) {
            cur_inst = t_instances[cur_id];
        }
        uint inst_vis = 0u;
        [unroll]
        for (uint e = 0; e < 2; ++e) {
            if (second_pass && ((already_drawn_mask & (1u << e)) != 0u)) {
                continue; // already rendered in pass 1 for this eye
            }
            if ((vis_mask & (1u << e)) != 0u) {
                continue; // already visible in this eye from an earlier instance in the union
            }
            VgEyeCamera eye = cb_frame.eyes[e];
            if (do_frustum && !vg_frustum_visible(eye, cl.aabb_min, cl.aabb_max, cur_inst.world)) {
                fail_frustum |= (1u << e);
                continue;
            }
            if (do_cone && vg_cone_culled(eye, cl, cur_inst)) {
                fail_cone |= (1u << e);
                continue;
            }
            if (do_hiz) {
                bool occ = (e == 0u)
                    ? vg_hiz_culled(eye, cl.aabb_min, cl.aabb_max, cur_inst.world, t_hiz_left,  cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, reverse_z, cb_frame.hiz_epsilon)
                    : vg_hiz_culled(eye, cl.aabb_min, cl.aabb_max, cur_inst.world, t_hiz_right, cb_frame.hiz_width, cb_frame.hiz_height, cb_frame.hiz_mips, reverse_z, cb_frame.hiz_epsilon);
                if (occ) {
                    fail_hiz |= (1u << e);
                    continue;
                }
            }
            inst_vis |= (1u << e);
        }
        if (inst_vis != 0u) {
            if (vis_mask == 0u) {
                rep_inst_id = cur_id;
                rep_inst = cur_inst;
            }
            vis_mask |= inst_vis;
            if (vis_mask == 3u) break;
        }
    }

    if (vis_mask == 0u) {
        if (!second_pass) {
            if (fail_frustum == 3u)                         u_counters.InterlockedAdd(24u, 1u);
            else if ((fail_cone != 0u) && (fail_hiz == 0u)) u_counters.InterlockedAdd(28u, 1u);
            else if (fail_hiz != 0u)                        u_counters.InterlockedAdd(32u, 1u);
            else                                            u_counters.InterlockedAdd(24u, 1u);
        }
        return;
    }

    if (!second_pass) {
        u_prev_culled[prev_slot] = vis_mask;
    } else {
        u_prev_culled[prev_slot] = already_drawn_mask | vis_mask;
    }

    if (vis_mask == 3u)      u_counters.InterlockedAdd(12u, 1u);
    else if (vis_mask == 1u) u_counters.InterlockedAdd(16u, 1u);
    else if (vis_mask == 2u) u_counters.InterlockedAdd(20u, 1u);

    uint out_slot = 0u;
    u_counters.InterlockedAdd(0u, 1u, out_slot);
    uint idx_count = cl.triangle_count * 3u;
    uint out_idx_base = 0u;
    u_counters.InterlockedAdd(4u, idx_count, out_idx_base);

    // Wrap-safe capacity check including max_output_indices == 0
    bool cap_exceeded = (out_slot >= cb_frame.max_visible_clusters)
                     || (idx_count > cb_frame.max_output_indices)
                     || (out_idx_base > (cb_frame.max_output_indices - idx_count));
    if (cap_exceeded) {
        u_counters.Store(8u, 1u); // atomic overflow -> fallback to untouched pre-initialized full draw!
        return;
    }

    // Track non-root streamed payload bytes actually consumed by visible clusters (offset 52)
    if ((cl.flags & VG_CLUSTER_FLAG_IS_ROOT) == 0u && cl.page_id != VG_INVALID_ID) {
        uint payload_bytes = cl.vertex_count * 4u + cl.triangle_count * 3u;
        u_counters.InterlockedAdd(52u, payload_bytes);
    }

    // Classify micro-triangle vs large-triangle cluster for Stage 11 hybrid rasterization
    float3 cw = vg_mul_world(cl.bounds_center, rep_inst.world);
    float r_w = cl.bounds_radius * max(rep_inst.stretch_upper_bound, 1e-6f);
    float jac = max(vg_projection_jacobian_bound(cb_frame.eyes[0], cw, r_w),
                    vg_projection_jacobian_bound(cb_frame.eyes[1], cw, r_w));
    float avg_tri_px = (jac >= 1e29f) ? 1e6f : (r_w * jac / max(1.0f, sqrt(float(cl.triangle_count))));
    uint raster_flag = (avg_tri_px <= cb_frame.sw_raster_max_px && jac < 1e29f) ? 1u : 0u;
    if (raster_flag != 0u) u_counters.InterlockedAdd(44u, 1u);
    else                   u_counters.InterlockedAdd(48u, 1u);

    VgVisibleCluster vc;
    vc.instance_id = rep_inst_id;
    vc.cluster_id = cid;
    vc.eye_mask = vis_mask;
    vc.page_slot = page_entry;
    vc.material_id = (rep_inst.material_id != VG_INVALID_ID) ? rep_inst.material_id : cl.material_section;
    vc.flags = raster_flag;
    vc.first_output_index = out_idx_base;
    vc._pad0 = 0u;
    u_visible_clusters[out_slot] = vc;
}

[numthreads(64, 1, 1)]
void cull_clusters(uint3 dtid : SV_DispatchThreadID) {
    uint inst_id = dtid.y;
    if (inst_id >= cb_frame.instance_count) return;
    VgInstance inst = t_instances[inst_id];
    if (dtid.x >= inst.cluster_count) return;
    evaluate_cluster_candidate(inst_id, dtid.x);
}

// Scatter compact IB for Stage 5 ExecuteIndirect(DRAW_INDEXED): one threadgroup per visible cluster!
// Writes strictly into [cb_frame.compact_ib_start_index ..), never touching fallback [0 .. compact_ib_start_index).
[numthreads(128, 1, 1)]
void scatter_compact_ib(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint vis_count = u_counters.Load(0u);
    uint overflow  = u_counters.Load(8u);
    if (overflow != 0u || gid.x >= vis_count) return;

    VgVisibleCluster vc = u_visible_clusters[gid.x];
    VgCluster cl = t_clusters[vc.cluster_id];
    uint total_idx = cl.triangle_count * 3u;
    uint dst_base = cb_frame.compact_ib_start_index + vc.first_output_index;

    for (uint i = gtid.x; i < total_idx; i += 128u) {
        uint local_v = load_local_index_u8(cl.index_offset + i);
        uint global_v = t_cluster_remap[cl.vertex_offset + local_v];
        u_compact_ib[dst_base + i] = global_v;
    }
}

// Final single-thread publication of ExecuteIndirect & DispatchMesh args (preserves pre-initialized fallback on overflow!)
[numthreads(1, 1, 1)]
void publish_indirect_args(uint3 dtid : SV_DispatchThreadID) {
    uint overflow = u_counters.Load(8u);
    if (overflow != 0u) {
        // Keep the pre-initialized full fallback DrawIndexedArgs intact (StartIndexLocation = 0)!
        return;
    }
    uint vis_count = u_counters.Load(0u);
    uint idx_count = u_counters.Load(4u);

    VgDrawIndexedArgs prev = u_draw_args[0];
    VgDrawIndexedArgs args;
    args.index_count_per_instance = idx_count;
    args.instance_count = (idx_count > 0u) ? max(prev.instance_count, 1u) : 0u;
    args.start_index_location = cb_frame.compact_ib_start_index;
    args.base_vertex_location = prev.base_vertex_location;
    args.start_instance_location = prev.start_instance_location;
    u_draw_args[0] = args;

    VgDispatchArgs margs;
    margs.x = vis_count;
    margs.y = (vis_count > 0u) ? 1u : 0u;
    margs.z = (vis_count > 0u) ? 1u : 0u;
    u_dispatch_mesh[0] = margs;
}
