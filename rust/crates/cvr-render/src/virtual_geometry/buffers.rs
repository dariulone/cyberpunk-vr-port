//! Stages 2–11: Unbounded Engine Buffer VA Registry (COM-Receipt Safe) & Fenced Per-Mesh GPU Asset Registry.
//!
//! - Tracks EVERY engine D3D12 buffer created via `CreateCommittedResource` / `CreatePlacedResource`
//!   with ZERO 512-entry cap, attaching a tiny COM `IUnknown` private-data receipt so destroyed
//!   engine resources automatically remove themselves from the VA map (zero dangling pointers!).
//! - Holds real owned D3D12 GPU buffers (`exact_ib`, `unified_ib`, `clusters`, `groups`, `bvh_nodes`,
//!   `remap`, `local_idx`, `page_res`, `vis_clusters`, `draw_args`, `mesh_args`, `counters`, etc.)
//!   per verified `.cvg` asset, indexed by canonical content hash (`VgMeshKey::content_hash`).

#![allow(unsafe_op_in_unsafe_fn)]
use crate::virtual_geometry::types::{CvgFileHeader, CvgPageDesc, VgMeshKey};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use cvr_host::fast::{fast_map, FastMap};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(feature = "rust-build")]
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

static REGISTRY_NON_EMPTY: AtomicBool = AtomicBool::new(false);
static NEXT_BUF_GEN: AtomicU64 = AtomicU64::new(1);

// ============================================================================
// 1. Unbounded Engine Buffer VA -> (ID3D12Resource*, size, generation) Map
// ============================================================================

#[derive(Debug)]
pub struct EngineBufferEntry {
    pub base_va: u64,
    pub size_bytes: u64,
    pub raw_ptr: usize,
    pub generation: u64,
    pub cpu_accessible: bool,
    pub mapped_ptr: AtomicUsize,
}

static ENGINE_BUFFERS: LazyLock<RwLock<BTreeMap<u64, EngineBufferEntry>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Registers a newly created engine D3D12 buffer (committed or placed) with automatic COM destruction cleanup.
#[cfg(feature = "rust-build")]
pub unsafe fn note_engine_buffer(resource: *mut core::ffi::c_void, base_va: u64, size_bytes: u64) {
    use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
    use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};

    if resource.is_null() || base_va == 0 || size_bytes < 64 {
        return;
    }
    let Some(res) = ID3D12Resource::from_raw_borrowed(&resource) else {
        return;
    };
    let desc = res.GetDesc();
    let mut hp = D3D12_HEAP_PROPERTIES::default();
    let mut hflags = D3D12_HEAP_FLAGS::default();
    let cpu_accessible = res.GetHeapProperties(Some(&mut hp), Some(&mut hflags)).is_ok()
        && (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) == 0
        && (hp.Type == D3D12_HEAP_TYPE_UPLOAD
            || hp.Type == D3D12_HEAP_TYPE_GPU_UPLOAD
            || (hp.Type == D3D12_HEAP_TYPE_CUSTOM
                && (hp.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE
                    || hp.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_BACK)));
    let gen = NEXT_BUF_GEN.fetch_add(1, Relaxed);

    // Tiny COM receipt stored in resource private data; D3D12 calls Release() -> Drop when buffer dies!
    const RECEIPT_GUID: GUID = GUID::from_u128(0x9b5a_74d2_8c3e_4f11_a06b_7e2d_51c9_0042);

    #[repr(C)]
    struct Receipt {
        vtable: *const IUnknown_Vtbl,
        refs: core::sync::atomic::AtomicU32,
        base_va: u64,
        generation: u64,
    }
    unsafe extern "system" fn qi(
        this: *mut core::ffi::c_void,
        iid: *const GUID,
        out: *mut *mut core::ffi::c_void,
    ) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        if !iid.is_null() && *iid == IUnknown::IID {
            add_ref(this);
            *out = this;
            return S_OK;
        }
        *out = core::ptr::null_mut();
        E_NOINTERFACE
    }
    unsafe extern "system" fn add_ref(this: *mut core::ffi::c_void) -> u32 {
        let r = &*(this as *const Receipt);
        r.refs.fetch_add(1, Relaxed) + 1
    }
    unsafe extern "system" fn release(this: *mut core::ffi::c_void) -> u32 {
        let r = &*(this as *const Receipt);
        let prev = r.refs.fetch_sub(1, AcqRel);
        if prev == 1 {
            let boxed = Box::from_raw(this as *mut Receipt);
            let mut map = ENGINE_BUFFERS.write().unwrap_or_else(|e| e.into_inner());
            if map
                .get(&boxed.base_va)
                .is_some_and(|e| e.generation == boxed.generation)
            {
                map.remove(&boxed.base_va);
            }
            drop(boxed);
            return 0;
        }
        prev - 1
    }
    static VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: qi,
        AddRef: add_ref,
        Release: release,
    };

    let receipt = Box::into_raw(Box::new(Receipt {
        vtable: &VTBL,
        refs: core::sync::atomic::AtomicU32::new(1),
        base_va,
        generation: gen,
    }));
    let unk = IUnknown::from_raw(receipt.cast());
    if res.SetPrivateDataInterface(&RECEIPT_GUID, &unk).is_ok() {
        let mut map = ENGINE_BUFFERS.write().unwrap_or_else(|e| e.into_inner());
        map.insert(
            base_va,
            EngineBufferEntry {
                base_va,
                size_bytes,
                raw_ptr: resource as usize,
                generation: gen,
                cpu_accessible,
                mapped_ptr: AtomicUsize::new(0),
            },
        );
    }
    // `unk` drops our local ref; D3D12 holds the single private-data ref until buffer destruction!
}

/// A reference to a registered buffer. The registry holds none of its own, and a buffer leaves it from inside its
/// destruction (the receipt's release waits for the lock this is called under): one that is already on its way out
/// gives the first reference again, and giving that back would destroy it a second time.
///
/// # Safety
/// `raw` is an entry's pointer, read under the registry's lock.
#[cfg(feature = "rust-build")]
unsafe fn still_alive(raw: usize) -> Option<ID3D12Resource> {
    use windows::core::Interface;
    let raw = raw as *mut core::ffi::c_void;
    let resource = ID3D12Resource::from_raw_borrowed(&raw)?;
    let references = (resource.vtable().base__.base__.base__.base__.AddRef)(raw);
    (references > 1).then(|| ID3D12Resource::from_raw(raw))
}

/// Looks up the live engine D3D12 buffer containing `[gpu_va, gpu_va + need_bytes)`.
/// Returns a cloned COM `ID3D12Resource`, byte offset inside it, total buffer size, and its unique generation.
#[cfg(feature = "rust-build")]
pub unsafe fn lookup_engine_buffer(
    gpu_va: u64,
    need_bytes: u64,
) -> Option<(ID3D12Resource, u64, u64, u64)> {
    if gpu_va == 0 || need_bytes == 0 {
        return None;
    }
    let map = ENGINE_BUFFERS.read().unwrap_or_else(|e| e.into_inner());
    let (&base_va, entry) = map.range(..=gpu_va).next_back()?;
    let off = gpu_va.checked_sub(base_va)?;
    if off.checked_add(need_bytes)? > entry.size_bytes {
        return None;
    }
    Some((still_alive(entry.raw_ptr)?, off, entry.size_bytes, entry.generation))
}

/// Safely reads `dst.len()` bytes from any CPU-accessible (UPLOAD / GPU_UPLOAD / WC/WB) engine buffer at `gpu_va`.
/// Uses a shared `RwLock::read()` + COM-ref-cloned `ID3D12Resource` + lazy persistent `Map(0, None)` per Microsoft D3D12 spec
/// (zero per-draw `Map`/`Unmap`, zero reader contention across REDengine worker threads, zero use-after-free!).
#[cfg(feature = "rust-build")]
pub unsafe fn read_engine_upload_bytes(gpu_va: u64, dst: &mut [u8]) -> bool {
    if gpu_va == 0 || dst.is_empty() {
        return false;
    }
    let found: Option<(ID3D12Resource, usize, u64)> = {
        let map = ENGINE_BUFFERS.read().unwrap_or_else(|e| e.into_inner());
        map.range(..=gpu_va).next_back().and_then(|(&base_va, entry)| {
            if !entry.cpu_accessible {
                return None;
            }
            let off = gpu_va.checked_sub(base_va)?;
            if off.checked_add(dst.len() as u64)? > entry.size_bytes {
                return None;
            }
            let res = still_alive(entry.raw_ptr)?;
            let mut mptr = entry.mapped_ptr.load(Acquire);
            if mptr == 0 {
                let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
                if res.Map(0, None, Some(&mut ptr)).is_ok() && !ptr.is_null() {
                    let new_p = ptr as usize;
                    if entry.mapped_ptr.compare_exchange(0, new_p, AcqRel, Acquire).is_err() {
                        // Another worker thread already established the persistent mapping; release our duplicate Map ref.
                        let none = D3D12_RANGE { Begin: 0, End: 0 };
                        res.Unmap(0, Some(&none));
                    }
                    mptr = entry.mapped_ptr.load(Acquire);
                }
            }
            (mptr != 0).then_some((res, mptr, off))
        })
    };
    if let Some((_res, mptr, off)) = found {
        core::ptr::copy_nonoverlapping(
            (mptr as *const u8).add(off as usize),
            dst.as_mut_ptr(),
            dst.len(),
        );
        return true;
    }
    crate::upload_registry::cvr_upload_read(gpu_va, dst.as_mut_ptr().cast(), dst.len(), false)
}

/// Fast generation-only query for an engine buffer VA (no AddRef).
pub fn engine_buffer_generation(gpu_va: u64) -> u64 {
    if gpu_va == 0 {
        return 0;
    }
    let map = ENGINE_BUFFERS.read().unwrap_or_else(|e| e.into_inner());
    map.range(..=gpu_va)
        .next_back()
        .and_then(|(&base, e)| (gpu_va < base.saturating_add(e.size_bytes)).then_some(e.generation))
        .unwrap_or(0)
}

pub fn engine_buffer_count() -> usize {
    ENGINE_BUFFERS.read().unwrap_or_else(|e| e.into_inner()).len()
}

// ============================================================================
// 2. Owned Live GPU Mesh Asset Record & Hot Binding Cache
// ============================================================================

#[cfg(feature = "rust-build")]
pub struct LiveMeshGpuBuffers {
    /// Mode 2 & 3: Owned independent exact copy of the game draw's IB subrange (native 16/32-bit format).
    pub exact_ib: ID3D12Resource,
    pub exact_ib_view: D3D12_INDEX_BUFFER_VIEW,
    /// Modes 4 & 5: Unified 32-bit IB = `[0..index_count)` untouched fallback | `[index_count..2*index_count)` compact scratch!
    pub unified_ib: ID3D12Resource,
    pub unified_ib_view: D3D12_INDEX_BUFFER_VIEW,
    pub orig_index_count: u32,
    pub unified_total_indices: u32,
    pub vertex_count: u32,
    pub cluster_count: u32,
    pub max_vis_clusters: u32,
    pub remap_count: u32,
    pub local_idx_bytes: u32,
    /// Decoded vertices + cluster/DAG/BVH/page metadata for GPU culling, Mesh Shaders, and VisBuffer.
    pub buf_verts: ID3D12Resource,
    pub buf_clusters: ID3D12Resource,
    pub buf_groups: ID3D12Resource,
    pub buf_group_deps: ID3D12Resource,
    pub buf_bvh_nodes: ID3D12Resource,
    pub buf_bvh_order: ID3D12Resource,
    pub buf_remap: ID3D12Resource,
    pub buf_local_idx: ID3D12Resource,
    pub buf_page_res: ID3D12Resource,
    pub buf_instances: ID3D12Resource,
    /// Per-mesh UAV scratch buffers & indirect argument buffers.
    pub buf_group_refined: ID3D12Resource,
    pub buf_page_reqs: ID3D12Resource,
    pub buf_page_req_cnt: ID3D12Resource,
    pub buf_page_dedup: ID3D12Resource,
    pub buf_vis_clusters: ID3D12Resource,
    pub buf_counters: ID3D12Resource,
    pub buf_draw_args: ID3D12Resource,
    pub buf_mesh_args: ID3D12Resource,
    pub buf_prev_culled: ID3D12Resource,
    pub buf_cb_frame: ID3D12Resource,
    /// Shared global shader-visible CBV/SRV/UAV heap + 64-slot base offset (eliminates per-mesh SetDescriptorHeaps flushes!).
    pub srv_uav_heap: ID3D12DescriptorHeap,
    pub heap_base_slot: u32,
    pub cbv_srv_uav_inc: u32,
    /// Last Hi-Z generation bound into slots 22 & 23 (mutex-free refresh guard).
    pub hiz_bound_gen: AtomicU64,
    /// Page residency bitmask (1 = resident, 0 = absent on GPU until streamed from `.cvg` on disk!).
    pub page_res_cpu: Mutex<Vec<u32>>,
    /// Fast lock-free flag: true when ALL pages of this mesh are resident on GPU (eligible for global_scene!).
    pub all_pages_resident: AtomicBool,
}

#[cfg(feature = "rust-build")]
unsafe impl Send for LiveMeshGpuBuffers {}
#[cfg(feature = "rust-build")]
unsafe impl Sync for LiveMeshGpuBuffers {}

pub struct MeshAssetRecord {
    pub mesh_id: u32,
    pub key: VgMeshKey,
    pub header: CvgFileHeader,
    pub cvg_path: String,
    pub pages: Vec<CvgPageDesc>,
    pub aabb_min: [f32; 3],
    pub aabb_max: [f32; 3],
    pub from_disk_cache: bool,
    pub root_pinned: bool,
    pub verified_replay_parity: AtomicBool,
    pub gpu_bytes: u64,
    pub device_generation: u64,
    pub last_seen_frame: AtomicU64,
    #[cfg(feature = "rust-build")]
    pub gpu: Option<LiveMeshGpuBuffers>,
}

/// Binding-level lookup key (includes REAL buffer generations so VA reuse invalidates immediately!).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindingCacheKey {
    pub ib_gpu_va: u64,
    pub ib_buf_gen: u64,
    pub start_index: u32,
    pub index_count: u32,
    pub base_vertex: i32,
    pub vb0_gpu_va: u64,
    pub vb0_buf_gen: u64,
    pub vb0_stride: u32,
    pub vs_hash: u64,
    pub ps_hash: u64,
}

struct AssetRegistry {
    next_mesh_id: u32,
    by_content_hash: FastMap<u64, Arc<MeshAssetRecord>>,
    by_binding: FastMap<BindingCacheKey, u64>,
    in_flight_captures: FastMap<BindingCacheKey, u64>,
    total_gpu_bytes: u64,
    cache_disk_hits: u64,
    cache_fresh_builds: u64,
    device_generation: u64,
}

static REGISTRY: LazyLock<Mutex<AssetRegistry>> = LazyLock::new(|| {
    Mutex::new(AssetRegistry {
        next_mesh_id: 1,
        by_content_hash: fast_map(),
        by_binding: fast_map(),
        in_flight_captures: fast_map(),
        total_gpu_bytes: 0,
        cache_disk_hits: 0,
        cache_fresh_builds: 0,
        device_generation: 1,
    })
});

#[inline]
pub fn lookup_by_binding(bkey: &BindingCacheKey, frame: u64) -> Option<Arc<MeshAssetRecord>> {
    if !REGISTRY_NON_EMPTY.load(Acquire) {
        return None;
    }
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let &ch = reg.by_binding.get(bkey)?;
    let rec = reg.by_content_hash.get(&ch)?.clone();
    rec.last_seen_frame.store(frame, Relaxed);
    Some(rec)
}

#[inline]
pub fn lookup_mesh(content_hash: u64, frame: u64) -> Option<Arc<MeshAssetRecord>> {
    if !REGISTRY_NON_EMPTY.load(Acquire) {
        return None;
    }
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let rec = reg.by_content_hash.get(&content_hash)?.clone();
    rec.last_seen_frame.store(frame, Relaxed);
    Some(rec)
}

/// Reserves a cold capture slot for `bkey` (returns false if already resident, already queued, or over limit).
pub fn try_begin_cold_capture(bkey: BindingCacheKey, frame: u64, max_pending: usize) -> bool {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if reg.by_binding.contains_key(&bkey) || reg.in_flight_captures.contains_key(&bkey) {
        return false;
    }
    if reg.in_flight_captures.len() >= max_pending || reg.by_content_hash.len() >= 4096 {
        return false;
    }
    reg.in_flight_captures.insert(bkey, frame);
    true
}

pub fn finish_cold_capture_failed(bkey: &BindingCacheKey) {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.in_flight_captures.remove(bkey);
}

#[allow(clippy::too_many_arguments)]
pub fn publish_built_mesh(
    bkey: Option<BindingCacheKey>,
    key: VgMeshKey,
    header: CvgFileHeader,
    cvg_path: String,
    pages: Vec<CvgPageDesc>,
    aabb_min: [f32; 3],
    aabb_max: [f32; 3],
    from_disk_cache: bool,
    gpu_bytes: u64,
    frame: u64,
    #[cfg(feature = "rust-build")] gpu: Option<LiveMeshGpuBuffers>,
) -> Arc<MeshAssetRecord> {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bk) = bkey {
        reg.in_flight_captures.remove(&bk);
        reg.by_binding.insert(bk, key.content_hash);
    }
    if let Some(existing) = reg.by_content_hash.get(&key.content_hash) {
        existing.last_seen_frame.store(frame, Relaxed);
        return existing.clone();
    }
    let id = reg.next_mesh_id;
    reg.next_mesh_id = reg.next_mesh_id.wrapping_add(1).max(1);
    reg.total_gpu_bytes += gpu_bytes;
    if from_disk_cache {
        reg.cache_disk_hits += 1;
    } else {
        reg.cache_fresh_builds += 1;
    }
    let rec = Arc::new(MeshAssetRecord {
        mesh_id: id,
        key,
        header,
        cvg_path,
        pages,
        aabb_min,
        aabb_max,
        from_disk_cache,
        root_pinned: true,
        verified_replay_parity: AtomicBool::new(false),
        gpu_bytes,
        device_generation: reg.device_generation,
        last_seen_frame: AtomicU64::new(frame),
        #[cfg(feature = "rust-build")]
        gpu,
    });
    reg.by_content_hash.insert(key.content_hash, rec.clone());
    REGISTRY_NON_EMPTY.store(true, Release);
    rec
}

pub fn mark_replay_verified(content_hash: u64, verified: bool) {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rec) = reg.by_content_hash.get(&content_hash) {
        rec.verified_replay_parity.store(verified, Release);
    }
}

pub fn registry_stats() -> (usize, u64, u32, u64, u64, u64) {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    (
        reg.by_content_hash.len(),
        reg.total_gpu_bytes,
        reg.in_flight_captures.len() as u32,
        reg.device_generation,
        reg.cache_disk_hits,
        reg.cache_fresh_builds,
    )
}

pub fn current_device_generation() -> u64 {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).device_generation
}

/// Safe teardown on device lost, swapchain resize, or scene unload (P12-02).
pub fn on_device_reset() {
    REGISTRY_NON_EMPTY.store(false, Release);
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.by_content_hash.clear();
    reg.by_binding.clear();
    reg.in_flight_captures.clear();
    reg.total_gpu_bytes = 0;
    reg.device_generation = reg.device_generation.wrapping_add(1);
}
