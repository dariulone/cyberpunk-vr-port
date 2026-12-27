//! Single-Pass Global Scene GPU Compute Pipeline (Early GPU-Driven Path).
//!
//! Moves Stage 4/5/6/8 cluster DAG LOD evaluation, Stereo L/R Frustum + Cone + Reverse-Z Hi-Z culling,
//! compact index buffer scatter, and `ExecuteIndirect(DRAW_INDEXED)` argument publication OUT of the
//! per-draw loop into a single 3-dispatch global GPU compute pass per active `RenderPackets` span:
//!
//!   1. `vg_global_dag_eval_cs`     : Multi-level crack-free Stereo + Foveated DAG LOD cut across all instances
//!   2. `vg_global_cull_scatter_cs` : Fused 1-TG-per-cluster cull + cooperative 64-thread direct compact IB scatter
//!   3. `vg_global_publish_args_cs` : Per-instance `ExecuteIndirect(DRAW_INDEXED)` args + atomic overflow fallback
//!
//! Every visible draw inside the span then executes ONLY:
//!   `IASetIndexBuffer(&global_ib_view)` -> `ExecuteIndirect(sig_draw_indexed, 1, buf_draw_args, inst_id * 20)` -> `IASetIndexBuffer(orig_ib)`
//! with ZERO per-draw barriers, ZERO per-draw compute dispatches, ZERO per-draw `SetDescriptorHeaps`,
//! and ZERO per-draw `restore_engine_graphics()`!

#![allow(unsafe_op_in_unsafe_fn, unused_imports)]

use crate::virtual_geometry::buffers::MeshAssetRecord;
use crate::virtual_geometry::frame::LiveStereoEyes;
#[cfg(feature = "rust-build")]
use crate::virtual_geometry::live_gpu::{create_buf, transition_res, uav_barrier, upload_copy_queue_sync};
use crate::virtual_geometry::telemetry::VgDrawGpuResult;
use crate::virtual_geometry::types::*;
use core::cell::RefCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use cvr_host::fast::{fast_map, FastMap};
use std::sync::{Arc, LazyLock, Mutex};

#[cfg(feature = "rust-build")]
use cvr_gpu::virtual_geometry::VgGpuPipelines;
#[cfg(feature = "rust-build")]
use windows::core::Interface;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Dxgi::Common::*;

const POOL_MAX_CLUSTERS: u32 = 131_072; // 12 MB
const POOL_MAX_GROUPS: u32 = 32_768; // 2 MB
const POOL_MAX_DEPS: u32 = 131_072; // 512 KB
const POOL_MAX_REMAP: u32 = 2_097_152; // 8 MB
const POOL_MAX_LIDX_BYTES: u32 = 8_388_608; // 8 MB
const POOL_MAX_FB_INDICES: u32 = 2_097_152; // [0..2M) immutable fallback IBs (8 MB)
const POOL_MAX_COMPACT_INDICES: u32 = 4_194_304; // [2M..6M) per-instance compact output slices (16 MB)
const POOL_TOTAL_IB_INDICES: u32 = POOL_MAX_FB_INDICES + POOL_MAX_COMPACT_INDICES; // 24 MB

const GLOBAL_MAX_INSTS: usize = 1024;
const GLOBAL_MAX_GWORK: usize = 16_384;
const GLOBAL_MAX_CWORK: usize = 32_768;
const GLOBAL_MAX_REFINED: usize = 16_384;

const RING_SLOTS: usize = 64;
const CB_STRIDE: usize = 768;
const _: () = assert!(core::mem::size_of::<VgFrameConstants>() <= CB_STRIDE && CB_STRIDE % 256 == 0);

// Per-ring upload slice layout (aligned):
//   [0 .. 1024)                 : VgFrameConstants (640B)
//   [1024 .. 1024 + 512KB)      : VgGlobalInstance[2048] (256B each = 512KB)
//   [513KB .. 1025KB)           : group_work[65536] (8B each = 512KB)
//   [1025KB .. 2049KB)          : cluster_work[131072] (8B each = 1MB)
//   [2049KB .. 2305KB)          : zeros (256KB) for buf_inst_stats & buf_global_refined
const OFF_GINST: usize = 1024;
const OFF_GWORK: usize = OFF_GINST + GLOBAL_MAX_INSTS * 256;
const OFF_CWORK: usize = OFF_GWORK + GLOBAL_MAX_GWORK * 8;
const OFF_ZEROS: usize = OFF_CWORK + GLOBAL_MAX_CWORK * 8;
const RING_UP_STRIDE: usize = OFF_ZEROS + GLOBAL_MAX_REFINED * 4;
const RING_RB_STRIDE: usize = GLOBAL_MAX_INSTS * 32; // 64 KB per ring slot

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct VgGlobalInstance {
    pub inst: VgInstance,          // 224B
    pub ib_compact_offset: u32,    // u32 offset inside buf_global_ib
    pub ib_fallback_offset: u32,   // u32 offset inside buf_global_ib
    pub orig_index_count: u32,     // per-instance compact capacity & exact fallback index count
    pub draw_start_instance: u32,  // preserved REDengine StartInstanceLocation
    pub mesh_remap_offset: u32,    // u32 offset inside buf_pool_remap
    pub mesh_lidx_offset: u32,     // byte offset inside buf_pool_lidx
    pub mesh_dep_offset: u32,      // u32 offset inside buf_pool_deps
    pub inst_flags: u32,           // bit0 = active, bit1 = enable_hiz
}
const _: () = assert!(core::mem::size_of::<VgGlobalInstance>() == 256);

#[derive(Clone, Copy, Debug)]
struct PoolMeshEntry {
    cluster_begin: u32,
    cluster_count: u32,
    group_begin: u32,
    group_count: u32,
    dep_begin: u32,
    remap_begin: u32,
    lidx_begin: u32,
    fb_ib_begin: u32,
    fb_ib_count: u32,
    max_dag_level: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct InstKey {
    mesh_hash: u64,
    raw48: [u8; 48],
    start_instance: u32,
    stage_id: u32,
}

#[derive(Clone)]
struct GlobalInstEntry {
    inst_id: u32,
    key: InstKey,
    mesh_id: u32,
    device_gen: u32,
    bvh_node_count: u32,
    q_scale: [f32; 3],
    q_offset: [f32; 3],
    front_ccw: bool,
    pool: PoolMeshEntry,
    ib_compact_offset: u32,
    refined_base: u32,
    upstream_slot_idx: Option<u32>,
    last_seen_frame: u64,
}

#[cfg(feature = "rust-build")]
pub(crate) struct GlobalPoolGpu {
    buf_clusters: ID3D12Resource,
    buf_groups: ID3D12Resource,
    buf_deps: ID3D12Resource,
    buf_remap: ID3D12Resource,
    buf_lidx: ID3D12Resource,
    buf_global_ib: ID3D12Resource,
    global_ib_view: D3D12_INDEX_BUFFER_VIEW,
    buf_cb: ID3D12Resource,
    buf_ginst: ID3D12Resource,
    buf_gwork: ID3D12Resource,
    buf_cwork: ID3D12Resource,
    buf_refined: ID3D12Resource,
    buf_stats: ID3D12Resource,
    buf_draw_args: ID3D12Resource,
    up_ring: ID3D12Resource,
    up_ptr: *mut u8,
    rb_ring: ID3D12Resource,
    rb_ptr: *const u8,
    heap: ID3D12DescriptorHeap,
    inc: u32,
    hiz_bound_gen: AtomicU64,
}
#[cfg(feature = "rust-build")]
unsafe impl Send for GlobalPoolGpu {}
#[cfg(feature = "rust-build")]
unsafe impl Sync for GlobalPoolGpu {}

struct GlobalPoolState {
    meshes: FastMap<u64, PoolMeshEntry>,
    cluster_cur: u32,
    group_cur: u32,
    dep_cur: u32,
    remap_cur: u32,
    lidx_cur: u32,
    fb_ib_cur: u32,
    compact_ib_cur: u32,
    refined_cur: u32,
    inst_by_key: FastMap<InstKey, u32>,
    insts: Vec<GlobalInstEntry>,
    #[cfg(feature = "rust-build")]
    gpu: Option<Arc<GlobalPoolGpu>>,
}

static POOL: LazyLock<Mutex<GlobalPoolState>> = LazyLock::new(|| {
    Mutex::new(GlobalPoolState {
        meshes: fast_map(),
        cluster_cur: 0,
        group_cur: 0,
        dep_cur: 0,
        remap_cur: 0,
        lidx_cur: 0,
        fb_ib_cur: 0,
        compact_ib_cur: 0,
        refined_cur: 0,
        inst_by_key: fast_map(),
        insts: Vec::with_capacity(1024),
        #[cfg(feature = "rust-build")]
        gpu: None,
    })
});

static RING_CURSOR: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "rust-build")]
#[derive(Default)]
struct ThreadSpanGlobal {
    list_raw: usize,
    stage_id: u32,
    rslot: usize,
    active: bool,
    gpu: Option<Arc<GlobalPoolGpu>>,
    /// Maps `(mesh_hash, raw48, start_instance)` -> `(inst_id, upstream_slot_idx)` for draws prepared in THIS span!
    prepared: Vec<(u64, [u8; 48], u32, u32, Option<u32>)>,
}

#[cfg(feature = "rust-build")]
thread_local! {
    static THREAD_GLOBAL: RefCell<ThreadSpanGlobal> = RefCell::new(ThreadSpanGlobal::default());
}

#[cfg(feature = "rust-build")]
unsafe fn ensure_pool_gpu(dev: &ID3D12Device, st: &mut GlobalPoolState) -> Option<Arc<GlobalPoolGpu>> {
    if let Some(ref g) = st.gpu {
        return Some(g.clone());
    }
    let buf_clusters = create_buf(dev, POOL_MAX_CLUSTERS as u64 * core::mem::size_of::<VgCluster>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_groups = create_buf(dev, POOL_MAX_GROUPS as u64 * core::mem::size_of::<VgGroup>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_deps = create_buf(dev, POOL_MAX_DEPS as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_remap = create_buf(dev, POOL_MAX_REMAP as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_lidx = create_buf(dev, POOL_MAX_LIDX_BYTES as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_global_ib = create_buf(dev, POOL_TOTAL_IB_INDICES as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let global_ib_view = D3D12_INDEX_BUFFER_VIEW {
        BufferLocation: buf_global_ib.GetGPUVirtualAddress(),
        SizeInBytes: POOL_TOTAL_IB_INDICES * 4,
        Format: DXGI_FORMAT_R32_UINT,
    };

    let buf_cb = create_buf(dev, CB_STRIDE as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_ginst = create_buf(dev, GLOBAL_MAX_INSTS as u64 * 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_gwork = create_buf(dev, GLOBAL_MAX_GWORK as u64 * 8, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_cwork = create_buf(dev, GLOBAL_MAX_CWORK as u64 * 8, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_refined = create_buf(dev, GLOBAL_MAX_REFINED as u64 * 4, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_stats = create_buf(dev, GLOBAL_MAX_INSTS as u64 * 32, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
    let buf_draw_args = create_buf(dev, GLOBAL_MAX_INSTS as u64 * core::mem::size_of::<VgDrawIndexedArgs>() as u64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;

    let up_ring = create_buf(dev, (RING_SLOTS * RING_UP_STRIDE) as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    let rb_ring = create_buf(dev, (RING_SLOTS * RING_RB_STRIDE) as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let mut up_p: *mut c_void = core::ptr::null_mut();
    let mut rb_p: *mut c_void = core::ptr::null_mut();
    let z = D3D12_RANGE { Begin: 0, End: 0 };
    if up_ring.Map(0, Some(&z), Some(&mut up_p)).is_err() || up_p.is_null() {
        return None;
    }
    if rb_ring.Map(0, None, Some(&mut rb_p)).is_err() || rb_p.is_null() {
        up_ring.Unmap(0, Some(&z));
        return None;
    }
    // Pre-zero the zero tail region in all 16 ring slots once!
    for s in 0..RING_SLOTS {
        core::ptr::write_bytes(up_p.cast::<u8>().add(s * RING_UP_STRIDE + OFF_ZEROS), 0, GLOBAL_MAX_REFINED * 4);
    }

    // 32-descriptor shader-visible heap:
    //   Block 0 (0..7)   : DAG SRVs  (t0=ginst, t1=groups, t2=deps, t3=gwork)
    //   Block 1 (8..15)  : DAG UAVs  (u0=refined, u1=stats)
    //   Block 2 (16..23) : CS SRVs   (t0=ginst, t1=clusters, t2=refined, t3=cwork, t4=remap, t5=lidx, t6=hiz_l, t7=hiz_r)
    //   Block 3 (24..31) : CS UAVs   (u0=global_ib, u1=stats, u2=draw_args)
    let heap: ID3D12DescriptorHeap = dev
        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
        .ok()?;
    let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    let cpu_h = |s: u32| -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let mut h = heap.GetCPUDescriptorHandleForHeapStart();
        h.ptr += (s as usize) * (inc as usize);
        h
    };
    let srv_struct = |s: u32, r: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV { NumElements: cnt, StructureByteStride: stride, ..Default::default() };
        dev.CreateShaderResourceView(r, Some(&d), cpu_h(s));
    };
    let srv_raw = |s: u32, r: &ID3D12Resource, bytes: u32| {
        let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_SRV { NumElements: bytes / 4, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() };
        dev.CreateShaderResourceView(r, Some(&d), cpu_h(s));
    };
    let uav_struct = |s: u32, r: &ID3D12Resource, cnt: u32, stride: u32| {
        let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_UAV { NumElements: cnt, StructureByteStride: stride, ..Default::default() };
        dev.CreateUnorderedAccessView(r, None, Some(&d), cpu_h(s));
    };
    let uav_raw = |s: u32, r: &ID3D12Resource, bytes: u32| {
        let mut d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        d.Anonymous.Buffer = D3D12_BUFFER_UAV { NumElements: bytes / 4, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() };
        dev.CreateUnorderedAccessView(r, None, Some(&d), cpu_h(s));
    };

    // Block 0 (0..7)
    srv_struct(0, &buf_ginst, GLOBAL_MAX_INSTS as u32, 256);
    srv_struct(1, &buf_groups, POOL_MAX_GROUPS, core::mem::size_of::<VgGroup>() as u32);
    srv_struct(2, &buf_deps, POOL_MAX_DEPS, 4);
    srv_struct(3, &buf_gwork, GLOBAL_MAX_GWORK as u32, 8);
    // Block 1 (8..15)
    uav_struct(8, &buf_refined, GLOBAL_MAX_REFINED as u32, 4);
    uav_raw(9, &buf_stats, (GLOBAL_MAX_INSTS * 32) as u32);
    // Block 2 (16..23)
    srv_struct(16, &buf_ginst, GLOBAL_MAX_INSTS as u32, 256);
    srv_struct(17, &buf_clusters, POOL_MAX_CLUSTERS, core::mem::size_of::<VgCluster>() as u32);
    srv_struct(18, &buf_refined, GLOBAL_MAX_REFINED as u32, 4);
    srv_struct(19, &buf_cwork, GLOBAL_MAX_CWORK as u32, 8);
    srv_struct(20, &buf_remap, POOL_MAX_REMAP, 4);
    srv_raw(21, &buf_lidx, POOL_MAX_LIDX_BYTES);
    // Block 3 (24..31)
    uav_struct(24, &buf_global_ib, POOL_TOTAL_IB_INDICES, 4);
    uav_raw(25, &buf_stats, (GLOBAL_MAX_INSTS * 32) as u32);
    uav_struct(26, &buf_draw_args, GLOBAL_MAX_INSTS as u32, core::mem::size_of::<VgDrawIndexedArgs>() as u32);

    let g = Arc::new(GlobalPoolGpu {
        buf_clusters,
        buf_groups,
        buf_deps,
        buf_remap,
        buf_lidx,
        buf_global_ib,
        global_ib_view,
        buf_cb,
        buf_ginst,
        buf_gwork,
        buf_cwork,
        buf_refined,
        buf_stats,
        buf_draw_args,
        up_ring,
        up_ptr: up_p.cast::<u8>(),
        rb_ring,
        rb_ptr: rb_p.cast::<u8>(),
        heap,
        inc,
        hiz_bound_gen: AtomicU64::new(0),
    });
    st.gpu = Some(g.clone());
    Some(g)
}

/// Uploads a built `.cvg` mesh's immutable cluster/DAG/index payloads once into the global scene pool via Copy Queue!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn register_mesh_in_pool(
    dev: &ID3D12Device,
    cq: &ID3D12CommandQueue,
    cf: &ID3D12Fence,
    content_hash: u64,
    clusters_bytes: &[u8],
    cluster_count: u32,
    groups_bytes: &[u8],
    group_count: u32,
    deps_bytes: &[u8],
    dep_count: u32,
    remap_bytes: &[u8],
    remap_count: u32,
    lidx_bytes: &[u8],
    fb_u32_bytes: &[u8],
    fb_idx_count: u32,
    max_dag_level: u32,
) {
    if cluster_count == 0 || fb_idx_count == 0 {
        return;
    }
    let lidx_aligned = ((lidx_bytes.len() as u32) + 3) & !3;
    let (gpu, entry) = {
        let mut st = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if st.meshes.contains_key(&content_hash) {
            return;
        }
        let Some(gpu) = ensure_pool_gpu(dev, &mut st) else {
            return;
        };
        if st.cluster_cur + cluster_count > POOL_MAX_CLUSTERS
            || st.group_cur + group_count > POOL_MAX_GROUPS
            || st.dep_cur + dep_count > POOL_MAX_DEPS
            || st.remap_cur + remap_count > POOL_MAX_REMAP
            || st.lidx_cur + lidx_aligned > POOL_MAX_LIDX_BYTES
            || st.fb_ib_cur + fb_idx_count > POOL_MAX_FB_INDICES
        {
            return;
        }
        let e = PoolMeshEntry {
            cluster_begin: st.cluster_cur,
            cluster_count,
            group_begin: st.group_cur,
            group_count,
            dep_begin: st.dep_cur,
            remap_begin: st.remap_cur,
            lidx_begin: st.lidx_cur,
            fb_ib_begin: st.fb_ib_cur,
            fb_ib_count: fb_idx_count,
            max_dag_level,
        };
        st.cluster_cur += cluster_count;
        st.group_cur += group_count;
        st.dep_cur += dep_count;
        st.remap_cur += remap_count;
        st.lidx_cur += lidx_aligned;
        st.fb_ib_cur += fb_idx_count;
        (gpu, e)
    };

    let mut copies: Vec<(&ID3D12Resource, u64, &[u8])> = Vec::with_capacity(6);
    copies.push((&gpu.buf_clusters, entry.cluster_begin as u64 * core::mem::size_of::<VgCluster>() as u64, clusters_bytes));
    if group_count > 0 {
        copies.push((&gpu.buf_groups, entry.group_begin as u64 * core::mem::size_of::<VgGroup>() as u64, groups_bytes));
    }
    if dep_count > 0 {
        copies.push((&gpu.buf_deps, entry.dep_begin as u64 * 4, deps_bytes));
    }
    if remap_count > 0 {
        copies.push((&gpu.buf_remap, entry.remap_begin as u64 * 4, remap_bytes));
    }
    if !lidx_bytes.is_empty() {
        copies.push((&gpu.buf_lidx, entry.lidx_begin as u64, lidx_bytes));
    }
    copies.push((&gpu.buf_global_ib, entry.fb_ib_begin as u64 * 4, fb_u32_bytes));

    if upload_copy_queue_sync(dev, cq, cf, &copies) {
        let mut st = POOL.lock().unwrap_or_else(|e| e.into_inner());
        st.meshes.insert(content_hash, entry);
    }
}

/// Registers a persistent static instance in the global pool so subsequent spans execute it via 1 global GPU burst!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub fn register_instance(
    rec: &MeshAssetRecord,
    raw48: [u8; 48],
    qs: [f32; 3],
    qo: [f32; 3],
    front_ccw: bool,
    start_instance: u32,
    stage_id: u32,
    upstream_slot_idx: Option<u32>,
    frame_id: u64,
) {
    if stage_id != 3 && stage_id != 6 {
        return;
    }
    let key = InstKey {
        mesh_hash: rec.key.content_hash,
        raw48,
        start_instance,
        stage_id,
    };
    let mut st = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = st.inst_by_key.get(&key) {
        let e = &mut st.insts[id as usize];
        e.last_seen_frame = frame_id;
        if e.upstream_slot_idx.is_none() {
            e.upstream_slot_idx = upstream_slot_idx;
        }
        return;
    }
    let Some(&pm) = st.meshes.get(&rec.key.content_hash) else {
        return;
    };
    if st.insts.len() >= GLOBAL_MAX_INSTS
        || st.compact_ib_cur + pm.fb_ib_count > POOL_MAX_COMPACT_INDICES
        || (st.refined_cur as usize) + (pm.group_count as usize) > GLOBAL_MAX_REFINED
    {
        return;
    }
    let inst_id = st.insts.len() as u32;
    let ib_compact_offset = POOL_MAX_FB_INDICES + st.compact_ib_cur;
    let refined_base = st.refined_cur;
    st.compact_ib_cur += pm.fb_ib_count;
    st.refined_cur += pm.group_count.max(1);
    st.inst_by_key.insert(key, inst_id);
    st.insts.push(GlobalInstEntry {
        inst_id,
        key,
        mesh_id: rec.mesh_id,
        device_gen: rec.device_generation as u32,
        bvh_node_count: rec.header.bvh_node_count,
        q_scale: qs,
        q_offset: qo,
        front_ccw,
        pool: pm,
        ib_compact_offset,
        refined_base,
        upstream_slot_idx,
        last_seen_frame: frame_id,
    });
}

pub fn has_instance(mesh_hash: u64, raw48: [u8; 48], start_instance: u32, stage_id: u32) -> bool {
    let key = InstKey { mesh_hash, raw48, start_instance, stage_id };
    POOL.lock().unwrap_or_else(|e| e.into_inner()).inst_by_key.contains_key(&key)
}

#[cfg(feature = "rust-build")]
pub fn is_span_active(list_raw: *mut c_void) -> bool {
    THREAD_GLOBAL.with(|c| {
        let tg = c.borrow();
        tg.active && tg.list_raw == (list_raw as usize)
    })
}

/// Checks if the current draw is ALREADY prepared in this thread's active single-pass Global Scene GPU burst.
/// If so: records ONLY `IASetIndexBuffer(&global_ib)` + `ExecuteIndirect` + `IASetIndexBuffer(orig_ib)`!
/// ZERO barriers, ZERO compute, ZERO `SetDescriptorHeaps`, ZERO `restore_engine_graphics()`!
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn try_consume_prepared_draw(
    list_raw: *mut c_void,
    mesh_hash: u64,
    raw48: [u8; 48],
    start_instance: u32,
    orig_ib: &D3D12_INDEX_BUFFER_VIEW,
    pipes: &VgGpuPipelines,
    iaib_original: unsafe extern "system" fn(*mut c_void, *const D3D12_INDEX_BUFFER_VIEW),
    indirect_original: usize,
) -> Option<(usize, u32, Option<u32>, Arc<GlobalPoolGpu>)> {
    let hit = THREAD_GLOBAL.with(|c| {
        let mut tg = c.borrow_mut();
        if !tg.active || tg.list_raw != (list_raw as usize) {
            return None;
        }
        let pos = tg.prepared.iter().position(|&(mh, r48, si, _, _)| {
            mh == mesh_hash && r48 == raw48 && si == start_instance
        })?;
        let (_, _, _, inst_id, up_slot) = tg.prepared.swap_remove(pos);
        Some((tg.rslot, inst_id, up_slot, tg.gpu.as_ref()?.clone()))
    })?;

    let (rslot, inst_id, up_slot, gpu) = hit;
    type IndirectFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64);
    let indirect_fn: IndirectFn = core::mem::transmute(indirect_original);
    let _internal = cvr_host::probe::Internal::new();
    iaib_original(list_raw, &gpu.global_ib_view);
    indirect_fn(
        list_raw,
        pipes.sig_draw_indexed.as_raw(),
        1,
        gpu.buf_draw_args.as_raw(),
        (inst_id as u64) * (core::mem::size_of::<VgDrawIndexedArgs>() as u64),
        core::ptr::null_mut(),
        0,
    );
    iaib_original(list_raw, orig_ib);
    Some((rslot, inst_id, up_slot, gpu))
}

/// Runs ONE single 3-dispatch Global Scene GPU Compute pass on `list_raw` for ALL persistent instances
/// belonging to `stage_id` (3 or 6) in the active `RenderPackets` span!
/// Returns `true` if the global pass executed (caller MUST call `restore_engine_graphics()` ONCE,
/// then immediately call `try_consume_prepared_draw` for the current draw!).
#[cfg(feature = "rust-build")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn try_run_global_pass_for_span(
    list_raw: *mut c_void,
    pipes: &VgGpuPipelines,
    dev: &ID3D12Device,
    live_eyes: &LiveStereoEyes,
    stage_id: u32,
    mode: u32,
    foveation: bool,
    error_px: f32,
    hiz_ready: bool,
    frame_id: u64,
    span_cands: &[crate::virtual_geometry::upstream::SpanPrebatchCandidate],
) -> bool {
    if (stage_id != 3 && stage_id != 6) || span_cands.is_empty() {
        return false;
    }
    let already_active = THREAD_GLOBAL.with(|c| {
        let tg = c.borrow();
        tg.active && tg.list_raw == (list_raw as usize)
    });
    if already_active {
        return false;
    }

    let (gpu, ginsts, gwork, cwork, max_lv, max_ref_end, prepared) = {
        let st = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref gpu) = st.gpu else {
            return false;
        };
        let mut ginsts: Vec<VgGlobalInstance> = Vec::with_capacity(span_cands.len());
        let mut gwork: Vec<[u32; 2]> = Vec::with_capacity(span_cands.len() * 8);
        let mut cwork: Vec<[u32; 2]> = Vec::with_capacity(span_cands.len() * 16);
        let mut prepared: Vec<(u64, [u8; 48], u32, u32, Option<u32>)> = Vec::with_capacity(span_cands.len());
        let mut max_lv = 0u32;
        let mut max_ref_end = 1u32;

        for c in span_cands {
            let key = InstKey {
                mesh_hash: c.mesh_hash,
                raw48: c.raw_xform_48b,
                start_instance: c.start_instance,
                stage_id,
            };
            let Some(&gi_idx) = st.inst_by_key.get(&key) else {
                continue;
            };
            let e = &st.insts[gi_idx as usize];
            let Some(inst) = build_inst_for_pool(e, live_eyes.origin_fixed, live_eyes.view_det) else {
                continue;
            };
            let local_slot = ginsts.len() as u32;
            if local_slot as usize >= GLOBAL_MAX_INSTS {
                break;
            }
            if gwork.len() + (e.pool.group_count as usize) > GLOBAL_MAX_GWORK
                || cwork.len() + (e.pool.cluster_count as usize) > GLOBAL_MAX_CWORK
            {
                break;
            }
            for lg in 0..e.pool.group_count {
                gwork.push([local_slot, lg]);
            }
            for lc in 0..e.pool.cluster_count {
                cwork.push([local_slot, lc]);
            }
            max_lv = max_lv.max(e.pool.max_dag_level.min(7));
            max_ref_end = max_ref_end.max(e.refined_base + e.pool.group_count.max(1));
            ginsts.push(VgGlobalInstance {
                inst,
                ib_compact_offset: e.ib_compact_offset,
                ib_fallback_offset: e.pool.fb_ib_begin,
                orig_index_count: e.pool.fb_ib_count,
                draw_start_instance: e.key.start_instance,
                mesh_remap_offset: e.pool.remap_begin,
                mesh_lidx_offset: e.pool.lidx_begin,
                mesh_dep_offset: e.pool.dep_begin,
                inst_flags: 1u32 | if stage_id == 6 && hiz_ready { 2u32 } else { 0u32 },
            });
            prepared.push((c.mesh_hash, c.raw_xform_48b, c.start_instance, local_slot, Some(c.slot_idx)));
        }
        if ginsts.is_empty() {
            return false;
        }
        (gpu.clone(), ginsts, gwork, cwork, max_lv, max_ref_end.min(GLOBAL_MAX_REFINED as u32), prepared)
    };

    let Some(list) = ID3D12GraphicsCommandList::from_raw_borrowed(&list_raw) else {
        return false;
    };

    // Bind latest Stereo Hi-Z SRVs into slots 22 & 23 (t6 & t7 of Block 2) when HIZ_GEN changes!
    let (hiz_w, hiz_h, hiz_mips, hiz_ok) = if hiz_ready && stage_id == 6 {
        crate::virtual_geometry::live_gpu::bind_hiz_srvs_into_heap(dev, &gpu.heap, gpu.inc, &gpu.hiz_bound_gen, 22, 23)
    } else {
        (0, 0, 0, false)
    };

    let mut flags = FRAME_FLAG_REVERSE_Z | FRAME_FLAG_FRUSTUM | FRAME_FLAG_CONE;
    if hiz_ok {
        flags |= FRAME_FLAG_HIZ;
    }
    if mode >= 5 {
        flags |= FRAME_FLAG_LOD;
        if foveation {
            flags |= FRAME_FLAG_FOVEATION;
        }
    }
    let flags = crate::virtual_geometry::cull_flags(flags);
    let fc = VgFrameConstants {
        eyes: live_eyes.eyes,
        error_threshold_px: error_px.clamp(0.10, 4.0),
        fovea_inner_rad: 0.14,
        fovea_outer_rad: 0.52,
        fovea_max_scale: 4.0,
        instance_count: ginsts.len() as u32,
        hiz_width: hiz_w,
        hiz_height: hiz_h,
        hiz_mips,
        flags,
        hiz_epsilon: 2e-4,
        frame_index: frame_id as u32,
        ..Default::default()
    };

    let rslot = RING_CURSOR.fetch_add(1, Relaxed) & (RING_SLOTS - 1);
    let base_off = (rslot * RING_UP_STRIDE) as u64;
    let dst = gpu.up_ptr.add(rslot * RING_UP_STRIDE);
    core::ptr::copy_nonoverlapping((&raw const fc).cast::<u8>(), dst, core::mem::size_of::<VgFrameConstants>());
    let ginst_bytes = ginsts.len() * 256;
    let gwork_bytes = gwork.len() * 8;
    let cwork_bytes = cwork.len() * 8;
    let stats_bytes = ginsts.len() * 32;
    core::ptr::copy_nonoverlapping(ginsts.as_ptr().cast::<u8>(), dst.add(OFF_GINST), ginst_bytes);
    if gwork_bytes > 0 {
        core::ptr::copy_nonoverlapping(gwork.as_ptr().cast::<u8>(), dst.add(OFF_GWORK), gwork_bytes);
    }
    if cwork_bytes > 0 {
        core::ptr::copy_nonoverlapping(cwork.as_ptr().cast::<u8>(), dst.add(OFF_CWORK), cwork_bytes);
    }

    let gpu_h = |s: u32| -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let mut h = gpu.heap.GetGPUDescriptorHandleForHeapStart();
        h.ptr += (s as u64) * (gpu.inc as u64);
        h
    };

    let _internal = cvr_host::probe::Internal::new();

    // 1. ONE barrier batch into COPY_DEST -> 6 copies for the ENTIRE span!
    let b_copy = [
        transition_res(&gpu.buf_cb, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_ginst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_gwork, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cwork, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_stats, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_refined, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_copy);
    list.CopyBufferRegion(&gpu.buf_cb, 0, &gpu.up_ring, base_off, CB_STRIDE as u64);
    list.CopyBufferRegion(&gpu.buf_ginst, 0, &gpu.up_ring, base_off + OFF_GINST as u64, ginst_bytes as u64);
    if gwork_bytes > 0 {
        list.CopyBufferRegion(&gpu.buf_gwork, 0, &gpu.up_ring, base_off + OFF_GWORK as u64, gwork_bytes as u64);
    }
    if cwork_bytes > 0 {
        list.CopyBufferRegion(&gpu.buf_cwork, 0, &gpu.up_ring, base_off + OFF_CWORK as u64, cwork_bytes as u64);
    }
    list.CopyBufferRegion(&gpu.buf_stats, 0, &gpu.up_ring, base_off + OFF_ZEROS as u64, stats_bytes as u64);
    list.CopyBufferRegion(&gpu.buf_refined, 0, &gpu.up_ring, base_off + OFF_ZEROS as u64, (max_ref_end as u64) * 4);
    static LOG_GLOBAL_FIRST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if !LOG_GLOBAL_FIRST.swap(true, Relaxed) {
        cvr_host::log!(
            "[virtual-geometry] Single-Pass Global Scene GPU burst ACTIVE: stage={} insts={} gwork={} cwork={} hiz={}\n",
            stage_id, ginsts.len(), gwork.len(), cwork.len(), hiz_ok
        );
    }

    // 2. ONE barrier batch into compute SRV/CBV/UAV!
    let b_uav = [
        transition_res(&gpu.buf_cb, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_ginst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_gwork, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cwork, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_stats, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_refined, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_global_ib, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_uav);

    // 3. ONE SetDescriptorHeaps + ONE SetComputeRootSignature + 3 global GPU dispatches!
    list.SetDescriptorHeaps(&[Some(gpu.heap.clone())]);
    list.SetComputeRootSignature(&pipes.rs_vg);
    list.SetComputeRootConstantBufferView(0, gpu.buf_cb.GetGPUVirtualAddress());

    let n_insts = ginsts.len() as u32;
    if mode >= 5 && !gwork.is_empty() {
        list.SetPipelineState(&pipes.pso_global_dag_eval);
        list.SetComputeRootDescriptorTable(2, gpu_h(0));
        list.SetComputeRootDescriptorTable(3, gpu_h(8));
        let gx = ((gwork.len() as u32) + 63) / 64;
        for lv in (0..=max_lv).rev() {
            let rc: [u32; 4] = [gwork.len() as u32, n_insts, lv, 0];
            list.SetComputeRoot32BitConstants(1, 4, rc.as_ptr().cast(), 0);
            list.Dispatch(gx, 1, 1);
            list.ResourceBarrier(&[uav_barrier(Some(&gpu.buf_refined))]);
        }
    }

    list.ResourceBarrier(&[transition_res(
        &gpu.buf_refined,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    )]);

    // Fused Global Cull + Direct Compact IB Scatter (1 TG = 64 threads per cluster!)
    list.SetPipelineState(&pipes.pso_global_cull_scatter);
    list.SetComputeRootDescriptorTable(2, gpu_h(16));
    list.SetComputeRootDescriptorTable(3, gpu_h(24));
    let cs_rc: [u32; 4] = [cwork.len() as u32, n_insts, 0, 0];
    list.SetComputeRoot32BitConstants(1, 4, cs_rc.as_ptr().cast(), 0);
    list.Dispatch(cwork.len() as u32, 1, 1);
    list.ResourceBarrier(&[uav_barrier(Some(&gpu.buf_global_ib)), uav_barrier(Some(&gpu.buf_stats))]);

    // Global ExecuteIndirect Args Publication (same descriptor tables!)
    list.SetPipelineState(&pipes.pso_global_publish_args);
    list.Dispatch((n_insts + 63) / 64, 1, 1);
    list.ResourceBarrier(&[uav_barrier(Some(&gpu.buf_draw_args))]);

    // 4. ONE readback copy (N * 32B) + ONE final transition to INDEX_BUFFER / INDIRECT_ARGUMENT / COMMON!
    list.ResourceBarrier(&[transition_res(
        &gpu.buf_stats,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    )]);
    list.CopyBufferRegion(&gpu.rb_ring, (rslot * RING_RB_STRIDE) as u64, &gpu.buf_stats, 0, stats_bytes as u64);

    let b_out = [
        transition_res(&gpu.buf_global_ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_stats, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cb, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_ginst, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_gwork, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_cwork, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        transition_res(&gpu.buf_refined, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
    ];
    list.ResourceBarrier(&b_out);

    THREAD_GLOBAL.with(|c| {
        let mut tg = c.borrow_mut();
        tg.list_raw = list_raw as usize;
        tg.stage_id = stage_id;
        tg.rslot = rslot;
        tg.active = true;
        tg.gpu = Some(gpu);
        tg.prepared = prepared;
    });
    true
}

/// Called from `leave_render_packets_upstream()` at the end of a span while `list_raw` is STILL open:
/// returns `buf_global_ib` & `buf_draw_args` to `COMMON` in ONE 2-entry barrier (100% D3D12 GBV-valid across multi-list ExecuteCommandLists!).
#[cfg(feature = "rust-build")]
pub unsafe fn leave_span_return_to_common() {
    THREAD_GLOBAL.with(|c| {
        let mut tg = c.borrow_mut();
        if !tg.active {
            return;
        }
        let lr = tg.list_raw as *mut c_void;
        let gpu = tg.gpu.take();
        tg.active = false;
        tg.list_raw = 0;
        tg.prepared.clear();
        if lr.is_null() {
            return;
        }
        let (Some(list), Some(gpu)) = (ID3D12GraphicsCommandList::from_raw_borrowed(&lr), gpu) else {
            return;
        };
        let _internal = cvr_host::probe::Internal::new();
        let b = [
            transition_res(&gpu.buf_global_ib, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
            transition_res(&gpu.buf_draw_args, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES),
        ];
        list.ResourceBarrier(&b);
    });
}

/// Reads back completed per-instance GPU counters from the persistently-mapped `rb_ring` after `gfx_fence` retires!
#[cfg(feature = "rust-build")]
pub unsafe fn readback_global_inst_stats(
    gpu: &GlobalPoolGpu,
    rslot: usize,
    inst_id: u32,
    upstream_slot_idx: Option<u32>,
) -> VgDrawGpuResult {
    let mut w = [0u32; 8];
    let base = gpu.rb_ptr.add(rslot * RING_RB_STRIDE + (inst_id as usize) * 32);
    core::ptr::copy_nonoverlapping(base, w.as_mut_ptr().cast::<u8>(), 32);
    let compact_idx = w[1];
    let overflow = w[2] != 0;
    let hiz_culled = w[3] as u64;
    let coarsened = w[4] as u64;
    let gaze_changed = w[5] as u64;
    let is_empty = !overflow && compact_idx == 0;
    if let Some(si) = upstream_slot_idx {
        crate::virtual_geometry::upstream::note_draw_gpu_empty(si, is_empty);
    }
    VgDrawGpuResult {
        issued_tris: (compact_idx / 3) as u64,
        empty: is_empty,
        hiz_rejected_both: hiz_culled,
        coarsened_groups: coarsened,
        streamed_bytes_used: 0,
        gaze_changed_groups: gaze_changed,
        mesh_dispatches: 0,
        resolved_pixels: 0,
        hw_winning_pixels: 0,
        sw_winning_pixels: 0,
        overflow_fallback: overflow,
    }
}

#[cfg(feature = "rust-build")]
fn build_inst_for_pool(e: &GlobalInstEntry, origin_fixed: [i32; 3], view_det: f32) -> Option<VgInstance> {
    let bytes = &e.key.raw48;
    let rf = |i: usize| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let ri = |i: usize| i32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    let m00 = rf(0); let m01 = rf(1); let m02 = rf(2);
    let m10 = rf(4); let m11 = rf(5); let m12 = rf(6);
    let m20 = rf(8); let m21 = rf(9); let m22 = rf(10);
    if ![m00, m01, m02, m10, m11, m12, m20, m21, m22].iter().all(|v| v.is_finite()) {
        return None;
    }
    let t_rel = [
        ((ri(3) as i64 - origin_fixed[0] as i64) as f64 / 131072.0) as f32,
        ((ri(7) as i64 - origin_fixed[1] as i64) as f64 / 131072.0) as f32,
        ((ri(11) as i64 - origin_fixed[2] as i64) as f64 / 131072.0) as f32,
    ];
    if !t_rel.iter().all(|v| v.is_finite() && v.abs() < 1e5) {
        return None;
    }
    let qs = e.q_scale;
    let qo = e.q_offset;
    let tx = m00 * qo[0] + m01 * qo[1] + m02 * qo[2] + t_rel[0];
    let ty = m10 * qo[0] + m11 * qo[1] + m12 * qo[2] + t_rel[1];
    let tz = m20 * qo[0] + m21 * qo[1] + m22 * qo[2] + t_rel[2];
    let world: [f32; 16] = [
        m00 * qs[0], m10 * qs[0], m20 * qs[0], 0.0,
        m01 * qs[1], m11 * qs[1], m21 * qs[1], 0.0,
        m02 * qs[2], m12 * qs[2], m22 * qs[2], 0.0,
        tx,          ty,          tz,          1.0,
    ];
    let det = crate::virtual_geometry::identity::matrix_det3x3(&world);
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    let stretch = crate::virtual_geometry::identity::matrix_stretch_upper_bound(&world);
    let inv_det = 1.0 / det;
    let a = world[0]; let b = world[1]; let c = world[2];
    let d = world[4]; let e0 = world[5]; let f = world[6];
    let g = world[8]; let h = world[9]; let i = world[10];
    let i00 = (e0 * i - f * h) * inv_det;
    let i01 = (c * h - b * i) * inv_det;
    let i02 = (b * f - c * e0) * inv_det;
    let i10 = (f * g - d * i) * inv_det;
    let i11 = (a * i - c * g) * inv_det;
    let i12 = (c * d - a * f) * inv_det;
    let i20 = (d * h - e0 * g) * inv_det;
    let i21 = (b * g - a * h) * inv_det;
    let i22 = (a * e0 - b * d) * inv_det;
    let inv_world: [f32; 12] = [
        i00, i10, i20, -(tx * i00 + ty * i10 + tz * i20),
        i01, i11, i21, -(tx * i01 + ty * i11 + tz * i21),
        i02, i12, i22, -(tx * i02 + ty * i12 + tz * i22),
    ];
    let mut flags = 0u32;
    if det < 0.0 {
        flags |= INSTANCE_FLAG_MIRRORED;
    }
    if e.front_ccw {
        flags |= INSTANCE_FLAG_FRONT_CCW;
    }
    let vdet = if view_det.is_finite() && view_det.abs() > 1e-5 { view_det } else { -1.0 };
    if ((det * vdet) < 0.0) != e.front_ccw {
        flags |= INSTANCE_FLAG_TWO_SIDED;
    }
    Some(VgInstance {
        world,
        prev_world: world,
        inv_world,
        stretch_upper_bound: stretch,
        mesh_id: e.mesh_id,
        material_id: VG_INVALID_ID,
        flags,
        cluster_begin: e.pool.cluster_begin,
        cluster_count: e.pool.cluster_count,
        group_begin: e.pool.group_begin,
        group_count: e.pool.group_count,
        generation: e.device_gen,
        bvh_root_node: 0,
        bvh_node_count: e.bvh_node_count,
        page_offset: e.refined_base,
    })
}

pub fn on_device_reset() {
    let mut st = POOL.lock().unwrap_or_else(|e| e.into_inner());
    st.meshes.clear();
    st.cluster_cur = 0;
    st.group_cur = 0;
    st.dep_cur = 0;
    st.remap_cur = 0;
    st.lidx_cur = 0;
    st.fb_ib_cur = 0;
    st.compact_ib_cur = 0;
    st.refined_cur = 0;
    st.inst_by_key.clear();
    st.insts.clear();
    #[cfg(feature = "rust-build")]
    {
        st.gpu = None;
    }
}
