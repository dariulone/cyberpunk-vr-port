// Stages 6, 7, 8: GPU Hierarchical Crack-Free DAG LOD Cut + Page Streaming Request Emitter (cs_6_6)
// Dispatched top-down per DAG level (from max_dag_level down to 0) so parent closure is 100% deterministic
// and matches solve_dag_cut_cpu() bit-for-bit, even under non-monotonic foveation or missing pages.

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);

StructuredBuffer<VgInstance> t_instances       : register(t0);
StructuredBuffer<VgGroup>    t_groups          : register(t1);
StructuredBuffer<uint>       t_group_deps      : register(t2);
StructuredBuffer<uint>       t_page_resident   : register(t3); // 1 if page resident, 0 if absent

RWStructuredBuffer<uint>          u_group_refined    : register(u0); // [inst * groups_per_inst + gid] -> 0 or 1
RWStructuredBuffer<VgPageRequest> u_page_requests    : register(u1);
RWByteAddressBuffer               u_page_req_counter : register(u2); // [0] count, [4] dropped_overflow
RWStructuredBuffer<uint>          u_page_req_dedup   : register(u3); // per-page frame token to deduplicate requests

[numthreads(64, 1, 1)]
void dag_eval_level(uint3 dtid : SV_DispatchThreadID) {
    uint inst_id = dtid.y;
    if (inst_id >= cb_frame.instance_count) return;

    VgInstance inst = t_instances[inst_id];
    uint local_gid = dtid.x;
    if (local_gid >= inst.group_count) return;

    uint global_gid = inst.group_begin + local_gid;
    VgGroup g = t_groups[global_gid];
    if (g.dag_level != cb_frame.dag_level) return;

    uint state_base = inst_id * cb_frame.group_count;

    // Top-down dependency closure: every parent group of g's parent clusters MUST be refined first
    bool parents_ok = true;
    for (uint k = 0; k < g.parent_group_count; ++k) {
        uint pg = t_group_deps[g.parent_group_begin + k];
        if (u_group_refined[state_base + pg] == 0u) {
            parents_ok = false;
            break;
        }
    }
    if (!parents_ok) {
        u_group_refined[state_base + local_gid] = 0u;
        return;
    }

    bool multi_union = (cb_frame.flags & VG_FRAME_FLAG_MULTI_INST_UNION) != 0u;
    if (multi_union && inst_id > 0u) return;

    bool force_leaf = ((inst.flags & VG_INST_FLAG_FORCE_LEAF) != 0u) || ((cb_frame.flags & VG_FRAME_FLAG_LOD) == 0u);
    float score = 0.0f;
    if (force_leaf) {
        score = 2.0f;
    } else if (multi_union) {
        uint n_inst = min(cb_frame.instance_count, 32u);
        for (uint ii = 0u; ii < n_inst; ++ii) {
            VgInstance ins_i = t_instances[ii];
            if ((ins_i.flags & VG_INST_FLAG_FORCE_LEAF) != 0u) {
                score = 2.0f;
                break;
            }
            score = max(score, vg_stereo_lod_score(cb_frame, ins_i, g.lod_bounds_center, g.lod_bounds_radius, g.lod_error));
            if (score > 1.0f) break;
        }
    } else {
        score = vg_stereo_lod_score(cb_frame, inst, g.lod_bounds_center, g.lod_bounds_radius, g.lod_error);
    }

    // Track exact gaze-driven LOD decision deltas when foveation is enabled (offset 8 = gazeChangedGroups)
    if (!force_leaf && ((cb_frame.flags & VG_FRAME_FLAG_FOVEATION) != 0u)) {
        VgFrameConstants fc_unif = cb_frame;
        fc_unif.flags &= ~VG_FRAME_FLAG_FOVEATION;
        float unif_score = 0.0f;
        if (multi_union) {
            uint n_inst = min(cb_frame.instance_count, 32u);
            for (uint ii = 0u; ii < n_inst; ++ii) {
                unif_score = max(unif_score, vg_stereo_lod_score(fc_unif, t_instances[ii], g.lod_bounds_center, g.lod_bounds_radius, g.lod_error));
                if (unif_score > 1.0f) break;
            }
        } else {
            unif_score = vg_stereo_lod_score(fc_unif, inst, g.lod_bounds_center, g.lod_bounds_radius, g.lod_error);
        }
        if ((score > 1.0f) != (unif_score > 1.0f)) {
            u_page_req_counter.InterlockedAdd(8u, 1u);
        }
    }

    if (score > 1.0f) {
        uint page_idx = (g.child_page_id != VG_INVALID_ID) ? (inst.page_offset + g.child_page_id) : VG_INVALID_ID;
        uint page_ok = (page_idx != VG_INVALID_ID) ? t_page_resident[page_idx] : 1u;
        if (page_ok != 0u) {
            u_group_refined[state_base + local_gid] = 1u;
            u_page_req_counter.InterlockedAdd(16u, 1u); // refinedGroups
        } else {
            u_group_refined[state_base + local_gid] = 0u;
            // Deduplicated async GPU page request emission (overflow drops gracefully, keeping coarse root valid!)
            if (page_idx != VG_INVALID_ID) {
                uint prev_frame = 0u;
                InterlockedExchange(u_page_req_dedup[page_idx], cb_frame.frame_index + 1u, prev_frame);
                if (prev_frame != cb_frame.frame_index + 1u) {
                    uint slot = 0u;
                    u_page_req_counter.InterlockedAdd(0u, 1u, slot);
                    if (slot < cb_frame.max_page_requests) {
                        VgPageRequest req;
                        req.mesh_id = inst.mesh_id;
                        req.page_id = g.child_page_id;
                        req.priority_bits = asuint(min(score, 1e6f));
                        req.generation = inst.generation;
                        u_page_requests[slot] = req;
                    } else {
                        u_page_req_counter.InterlockedAdd(4u, 1u);
                    }
                }
            }
        }
    } else {
        u_group_refined[state_base + local_gid] = 0u;
        if (!force_leaf) {
            u_page_req_counter.InterlockedAdd(12u, 1u); // coarsenedGroups
        }
    }
}
