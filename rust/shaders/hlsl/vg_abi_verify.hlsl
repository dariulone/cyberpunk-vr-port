// Stage 0 (P00-03): GPU Shared Struct ABI Stride & Offset Parity Verification Shader (cs_6_6).
// Reads BOTH element [0] and element [1] of every shared GPU struct (VgVertex, VgCluster, VgGroup,
// VgBvhNode, VgInstance, VgVisibleCluster, VgPageRequest) and writes sentinel fields to u_out so
// CPU verifies 100% stride/offset alignment on real GPU hardware (catches D3D12 Error ID 1387!).

#include "vg_common.hlsli"

ConstantBuffer<VgFrameConstants> cb_frame : register(b0);

StructuredBuffer<VgVertex>         t_verts     : register(t0);
StructuredBuffer<VgCluster>        t_clusters  : register(t1);
StructuredBuffer<VgGroup>          t_groups    : register(t2);
StructuredBuffer<VgBvhNode>        t_bvh       : register(t3);
StructuredBuffer<VgInstance>       t_instances : register(t4);
StructuredBuffer<VgVisibleCluster> t_vis       : register(t5);
StructuredBuffer<VgPageRequest>    t_reqs      : register(t6);

RWStructuredBuffer<uint> u_out : register(u0); // 32 uints of element [0] & [1] readback sentinels

[numthreads(1, 1, 1)]
void abi_verify_structs(uint3 dtid : SV_DispatchThreadID) {
    // Element [0] & [1] of VgVertex (48B)
    u_out[0]  = asuint(t_verts[0].pos.x);
    u_out[1]  = asuint(t_verts[0].tangent.w);
    u_out[2]  = asuint(t_verts[1].pos.x);
    u_out[3]  = asuint(t_verts[1].tangent.w);

    // Element [0] & [1] of VgCluster (128B)
    u_out[4]  = t_clusters[0].vertex_count;
    u_out[5]  = t_clusters[0].material_section;
    u_out[6]  = t_clusters[1].vertex_count;
    u_out[7]  = t_clusters[1].material_section;

    // Element [0] & [1] of VgGroup (64B)
    u_out[8]  = t_groups[0].dag_level;
    u_out[9]  = t_groups[0]._pad0;
    u_out[10] = t_groups[1].dag_level;
    u_out[11] = t_groups[1]._pad0;

    // Element [0] & [1] of VgBvhNode (64B)
    u_out[12] = t_bvh[0].child_begin;
    u_out[13] = t_bvh[0].right_or_count;
    u_out[14] = t_bvh[1].child_begin;
    u_out[15] = t_bvh[1].right_or_count;

    // Element [0] & [1] of VgInstance (224B exact -- regression gate for D3D12 ID 1387!)
    u_out[16] = t_instances[0].mesh_id;
    u_out[17] = t_instances[0].page_offset;
    u_out[18] = t_instances[1].mesh_id;
    u_out[19] = t_instances[1].page_offset;
    u_out[20] = asuint(t_instances[1].world._41);
    u_out[21] = t_instances[1].bvh_root_node;

    // Element [0] & [1] of VgVisibleCluster (32B)
    u_out[22] = t_vis[0].cluster_id;
    u_out[23] = t_vis[0].first_output_index;
    u_out[24] = t_vis[1].cluster_id;
    u_out[25] = t_vis[1].first_output_index;

    // Element [0] & [1] of VgPageRequest (16B)
    u_out[26] = t_reqs[0].mesh_id;
    u_out[27] = t_reqs[0].generation;
    u_out[28] = t_reqs[1].mesh_id;
    u_out[29] = t_reqs[1].generation;

    // FrameConstants tail sentinel
    u_out[30] = cb_frame.page_table_version;
    u_out[31] = cb_frame.compact_ib_start_index;
}
