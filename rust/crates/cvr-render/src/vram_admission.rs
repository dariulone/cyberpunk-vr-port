use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;

const MIB: u64 = 1024 * 1024;
const RESERVE: u64 = 768 * MIB;
const REOPEN: u64 = 1024 * MIB;
const RECOVERY: Duration = Duration::from_secs(2);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
const NGX_OUT_OF_GPU_MEMORY: u32 = 0xbad0_000d;

type AdapterKey = (i32, u32);
type Adapters = HashMap<AdapterKey, Adapter>;
static HAVE_PENDING_RESIDENCY: AtomicBool = AtomicBool::new(false);
static ADAPTERS: LazyLock<Mutex<Adapters>> = LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    // Callers use this to distinguish pressure from a backend failure on this thread.
    static DENIALS: Cell<u64> = const { Cell::new(0) };
}

#[derive(Default)]
struct Gate {
    blocked: bool,
    healthy_since: Option<Instant>,
}

impl Gate {
    fn admit(&mut self, at: Instant, headroom: Option<u64>, bytes: u64) -> bool {
        let enough = headroom.is_some_and(|available| available >= RESERVE.saturating_add(bytes));
        if !self.blocked && !enough {
            self.blocked = true;
            return false;
        }
        if self.blocked {
            if headroom.unwrap_or_default() < REOPEN {
                self.healthy_since = None;
                return false;
            }
            let since = *self.healthy_since.get_or_insert(at);
            if at.saturating_duration_since(since) < RECOVERY {
                return false;
            }
            if enough {
                *self = Self::default();
            }
        }
        enough
    }
}

struct Residency {
    fence: ID3D12Fence,
    _resource: ID3D12Resource,
    bytes: u64,
}

#[derive(Default)]
struct Adapter {
    adapter: Option<IDXGIAdapter3>,
    sampled: Option<Instant>,
    headroom: Option<u64>,
    open_bytes: u64,
    finished_bytes: u64,
    residency: Vec<Residency>,
    gate: Gate,
}

impl Adapter {
    fn available(&self) -> Option<u64> {
        let pending = self.residency.iter().fold(0u64, |total, r| total.saturating_add(r.bytes));
        self.headroom.map(|n| n.saturating_sub(self.open_bytes)
            .saturating_sub(self.finished_bytes).saturating_sub(pending))
    }
}

fn adapters() -> std::sync::MutexGuard<'static, Adapters> {
    ADAPTERS.lock().unwrap_or_else(|p| p.into_inner())
}

fn key(device: &ID3D12Device) -> AdapterKey {
    let luid = unsafe { device.GetAdapterLuid() };
    (luid.HighPart, luid.LowPart)
}

fn update(state: &mut Adapter, at: Instant, device: &ID3D12Device) {
    if state.sampled.is_some_and(|previous| at.saturating_duration_since(previous) < SAMPLE_INTERVAL) {
        return;
    }
    state.sampled = Some(at);
    // Retain asynchronous residency requests until their fence is complete, even if the consumer
    // abandoned the allocation. A completed request is covered by the following DXGI sample.
    state.residency.retain(|r| unsafe { r.fence.GetCompletedValue() } == 0);
    if state.adapter.is_none() {
        let luid = unsafe { device.GetAdapterLuid() };
        state.adapter = unsafe {
            CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumAdapterByLuid(luid))
        }.ok();
    }
    state.headroom = state.adapter.as_ref().and_then(|adapter| {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
        (info.Budget != 0).then(|| info.Budget.saturating_sub(info.CurrentUsage))
    });
    state.finished_bytes = 0;
}

pub(crate) fn poll_residency() {
    if !HAVE_PENDING_RESIDENCY.load(Ordering::Acquire) {
        return;
    }
    let Ok(mut all) = ADAPTERS.try_lock() else { return };
    let mut pending = false;
    for state in all.values_mut() {
        let count = state.residency.len();
        state.residency.retain(|r| unsafe { r.fence.GetCompletedValue() } == 0);
        if count != state.residency.len() {
            // The next admission must sample DXGI again before reclaiming these charges.
            state.sampled = None;
        }
        pending |= !state.residency.is_empty();
    }
    HAVE_PENDING_RESIDENCY.store(pending, Ordering::Release);
}

pub(crate) fn denials() -> u64 {
    DENIALS.with(Cell::get)
}

fn deny() {
    DENIALS.with(|count| count.set(count.get().wrapping_add(1)));
}

pub(crate) fn pressure(device: &ID3D12Device) {
    let mut all = adapters();
    let state = all.entry(key(device)).or_default();
    state.gate.blocked = true;
    state.gate.healthy_since = None;
    state.sampled = None;
}

pub(crate) unsafe fn record_ngx_oom(list: *mut core::ffi::c_void, result: u32) -> bool {
    if result != NGX_OUT_OF_GPU_MEMORY {
        return false;
    }
    deny();
    let mut device = None;
    if let Some(list) = unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) } {
        if unsafe { list.GetDevice::<ID3D12Device>(&mut device) }.is_ok() {
            if let Some(device) = device {
                pressure(&device);
            }
        }
    }
    true
}

pub(crate) struct Reservation {
    adapter: AdapterKey,
    bytes: u64,
}

pub(crate) fn reserve(device: &ID3D12Device, bytes: u64) -> Option<Reservation> {
    let at = Instant::now();
    let adapter = key(device);
    let mut all = adapters();
    let state = all.entry(adapter).or_default();
    update(state, at, device);
    let available = state.available();
    let previously_blocked = state.gate.blocked;
    if !state.gate.admit(at, available, bytes) {
        deny();
        if !previously_blocked {
            cvr_host::log!("[vram] optional allocation deferred: requested {} MiB, available {:?} MiB\n",
                bytes.div_ceil(MIB), available.map(|n| n / MIB));
        }
        return None;
    }
    if previously_blocked {
        cvr_host::log!("[vram] optional allocations allowed after recovery\n");
    }
    state.open_bytes = state.open_bytes.saturating_add(bytes);
    Some(Reservation { adapter, bytes })
}

impl Reservation {
    fn retain_until_resident(mut self, fence: ID3D12Fence, resource: ID3D12Resource) {
        let mut all = adapters();
        let state = all.entry(self.adapter).or_default();
        state.open_bytes = state.open_bytes.saturating_sub(self.bytes);
        state.residency.push(Residency { fence, _resource: resource, bytes: self.bytes });
        HAVE_PENDING_RESIDENCY.store(true, Ordering::Release);
        self.bytes = 0;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.bytes != 0 {
            let mut all = adapters();
            let state = all.entry(self.adapter).or_default();
            state.open_bytes = state.open_bytes.saturating_sub(self.bytes);
            // The last snapshot predates this call. Keep its worst-case charge until refreshed.
            state.finished_bytes = state.finished_bytes.saturating_add(self.bytes);
        }
    }
}

pub(crate) fn texture_bytes(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> u64 {
    unsafe { device.GetResourceAllocationInfo(0, &[*desc]) }.SizeInBytes
}

/// Use strict admission for private textures with a known consumer queue. For engine lists whose
/// queue is selected later, keep normal resource creation and apply the same preflight accounting.
pub(crate) fn texture(
    device: &ID3D12Device,
    queue: Option<&ID3D12CommandQueue>,
    desc: &D3D12_RESOURCE_DESC,
    initial: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY};

    let bytes = texture_bytes(device, desc);
    let reservation = reserve(device, bytes).ok_or(E_OUTOFMEMORY)?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let strict = queue.and_then(|q| device.cast::<ID3D12Device3>().ok().map(|d| (q, d)));
    let mut resource = None;
    let flags = if strict.is_some() { D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT } else { D3D12_HEAP_FLAG_NONE };
    unsafe { device.CreateCommittedResource(&heap, flags, desc, initial, None, &mut resource) }.map_err(|e| {
        if e.code() == E_OUTOFMEMORY {
            pressure(device);
            deny();
        }
        e
    })?;
    let resource: ID3D12Resource = resource.ok_or(E_FAIL)?;
    if let Some((queue, residency)) = strict {
        let fence = unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }?;
        let pageable = resource.cast::<ID3D12Pageable>()?;
        unsafe { residency.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET, &[Some(pageable)], &fence, 1) }.map_err(|e| {
            if e.code() == E_OUTOFMEMORY {
                pressure(device);
                deny();
            }
            e
        })?;
        let ready = unsafe { queue.Wait(&fence, 1) };
        reservation.retain_until_resident(fence, resource.clone());
        ready?;
    }
    Ok(resource)
}

/// Conservative preflight for opaque SDK allocations, scaled to the output surface, without
/// pretending the estimate constrains allocations performed inside the SDK.
pub(crate) fn sdk_bytes(width: u64, height: u32, bytes_per_pixel: u64, minimum_mib: u64) -> u64 {
    width.saturating_mul(height as u64).saturating_mul(bytes_per_pixel).max(minimum_mib * MIB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_growth_at_the_budget_and_reopens_after_sustained_recovery() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.admit(now, Some(RESERVE + 16 * MIB), 16 * MIB));
        assert!(!gate.admit(now, Some(RESERVE + 15 * MIB), 16 * MIB));
        assert!(!gate.admit(now, Some(REOPEN), 16 * MIB));
        assert!(!gate.admit(now + Duration::from_secs(1), Some(REOPEN - 1), 16 * MIB));
        assert!(!gate.admit(now + Duration::from_secs(2), Some(REOPEN), 16 * MIB));
        assert!(gate.admit(now + Duration::from_secs(4), Some(REOPEN), 16 * MIB));
    }

    #[test]
    fn unknown_budget_and_arithmetic_overflow_defer() {
        let now = Instant::now();
        assert!(!Gate::default().admit(now, None, 0));
        assert!(!Gate::default().admit(now, Some(REOPEN), u64::MAX));
    }
    #[test]
    fn two_requests_cannot_spend_the_same_headroom() {
        let now = Instant::now();
        let mut adapter = Adapter { headroom: Some(RESERVE + 128 * MIB), ..Adapter::default() };
        let available = adapter.available();
        assert!(adapter.gate.admit(now, available, 96 * MIB));
        adapter.open_bytes += 96 * MIB;
        let available = adapter.available();
        assert!(!adapter.gate.admit(now, available, 64 * MIB));
    }

    #[test]
    #[ignore = "requires a hardware NVIDIA Direct3D 12 adapter"]
    fn nvidia_residency_and_preallocation_denial() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory4>().unwrap();
            let adapter = (0..16).map_while(|n| factory.EnumAdapters1(n).ok())
                .find(|a| a.GetDesc1().is_ok_and(|d| d.VendorId == 0x10de))
                .expect("NVIDIA adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4096,
                Height: 4096,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let memory: IDXGIAdapter3 = adapter.cast().unwrap();
            let usage = || {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                memory.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).unwrap();
                info.CurrentUsage
            };
            let bytes = texture_bytes(&device, &desc);
            let resource = texture(&device, Some(&queue), &desc, D3D12_RESOURCE_STATE_COMMON).unwrap();
            assert_eq!(resource.GetDesc().Width, 4096);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while fence.GetCompletedValue() == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(fence.GetCompletedValue(), 1, "the consumer queue passed the residency fence");
            poll_residency();
            let before = usage();
            {
                // Inject pressure in the policy snapshot. The real adapter remains comfortably under its budget.
                let mut all = adapters();
                let state = all.get_mut(&key(&device)).unwrap();
                state.sampled = Some(Instant::now());
                state.headroom = Some(RESERVE + bytes / 4);
            }
            let rejected = denials();
            let result = texture(&device, Some(&queue), &desc, D3D12_RESOURCE_STATE_COMMON);
            assert!(result.is_err());
            assert_eq!(denials(), rejected + 1);
            let after = usage();
            eprintln!("D3D12 texture {} MiB deferred before creation; DXGI usage {} -> {} MiB",
                bytes / MIB, before / MIB, after / MIB);
            assert!(after.saturating_sub(before) < bytes);
            drop(resource);
        }
    }

}
