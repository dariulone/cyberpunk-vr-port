//! The machine's load for framegen's statistics overlay (formerly src/Framegen/HardwareTelemetry.cpp; the header keeps
//! `HardwareStatistics` and its four functions, which forward here with framegen's metrics switch as a callback).
//!
//! A monitor thread samples once a second while the metrics are on and sleeps on a condition variable while they are
//! off: total and per-core CPU load (GetSystemTimes, NtQuerySystemInformation's processor performance table), RAM and
//! the process's working set and commit, the GPU's process budget (IDXGIAdapter3::QueryVideoMemoryInfo) and its load,
//! memory and temperature through NVML (NVIDIA) or ADL (AMD). The vendor device is matched at the adapter's PCI
//! address (D3DKMT); when that lookup fails a unique vendor device is still unambiguous, but an arbitrary one of
//! several is never taken.
#![allow(unsafe_op_in_unsafe_fn)]
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::*;

/// include/Framegen/HardwareTelemetry.hpp's HardwareStatistics.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HardwareStatistics {
    pub sequence: u64,
    pub cpu_usage: f64,
    pub gpu_usage: f64,
    pub gpu_temperature: f64,
    pub core_maximum: f64,
    pub sample_ms: f64,
    pub ram_used: u64,
    pub ram_total: u64,
    pub app_working_set: u64,
    pub app_commit: u64,
    pub gpu_memory_used: u64,
    pub gpu_memory_total: u64,
    pub gpu_process_used: u64,
    pub gpu_process_budget: u64,
    pub gpu_memory_valid: bool,
    pub gpu_process_memory_valid: bool,
    pub core_count: u32,
    pub cores: [f32; 128],
    pub gpu_name: [u8; 96],
    pub cpu_name: [u8; 96],
}
const _: () = assert!(core::mem::size_of::<HardwareStatistics>() == 824);
impl Default for HardwareStatistics {
    fn default() -> Self {
        HardwareStatistics {
            sequence: 0,
            cpu_usage: -1.0,
            gpu_usage: -1.0,
            gpu_temperature: -1.0,
            core_maximum: -1.0,
            sample_ms: 0.0,
            ram_used: 0,
            ram_total: 0,
            app_working_set: 0,
            app_commit: 0,
            gpu_memory_used: 0,
            gpu_memory_total: 0,
            gpu_process_used: 0,
            gpu_process_budget: 0,
            gpu_memory_valid: false,
            gpu_process_memory_valid: false,
            core_count: 0,
            cores: [0.0; 128],
            gpu_name: [0; 96],
            cpu_name: [0; 96],
        }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}
#[repr(C)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page: u64,
    avail_page: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended: u64,
}
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_non_paged: usize,
    quota_non_paged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private_usage: usize,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CoreTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    reserved: [i64; 2],
    reserved2: u32,
}
const _: () = assert!(core::mem::size_of::<CoreTimes>() == 48);
#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    fn WideCharToMultiByte(
        page: u32,
        flags: u32,
        wide: *const u16,
        n: i32,
        out: *mut u8,
        size: i32,
        default: *const u8,
        used: *mut i32,
    ) -> i32;
}
#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        sub: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
}
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const RRF_RT_REG_SZ: u32 = 2;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
const CP_UTF8: u32 = 65001;
/// SystemProcessorPerformanceInformation.
const PROCESSOR_PERFORMANCE: u32 = 8;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
/// framegen's NowMs: QPC in milliseconds.
fn now_ms() -> f64 {
    let (mut f, mut v) = (0i64, 0i64);
    // SAFETY: plain Win32 calls.
    unsafe {
        QueryPerformanceFrequency(&mut f);
        QueryPerformanceCounter(&mut v);
    }
    v as f64 * (1000.0 / f as f64)
}
/// A NUL-terminated wide string into a 96-byte UTF-8 field (WideCharToMultiByte as the C++ called it).
unsafe fn utf8_into(wide: *const u16, out: &mut [u8; 96]) {
    WideCharToMultiByte(
        CP_UTF8,
        0,
        wide,
        -1,
        out.as_mut_ptr(),
        96,
        core::ptr::null(),
        core::ptr::null_mut(),
    );
}
/// snprintf(out, 96, "%s", text).
fn copy_name(out: &mut [u8; 96], text: &[u8; 96]) {
    let n = text.iter().position(|&b| b == 0).unwrap_or(96).min(95);
    *out = [0; 96];
    out[..n].copy_from_slice(&text[..n]);
}
fn ticks(t: FileTime) -> u64 {
    ((t.high as u64) << 32) | t.low as u64
}

type NvDevice = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct NvMemory {
    total: u64,
    free: u64,
    used: u64,
}
#[repr(C)]
#[derive(Default)]
struct NvUsage {
    gpu: u32,
    memory: u32,
}
struct Nvml {
    module: *mut c_void,
    initialized: bool,
    shutdown: Option<unsafe extern "C" fn() -> i32>,
    by_pci: Option<unsafe extern "C" fn(*const c_char, *mut NvDevice) -> i32>,
    count: Option<unsafe extern "C" fn(*mut u32) -> i32>,
    by_index: Option<unsafe extern "C" fn(u32, *mut NvDevice) -> i32>,
    usage: Option<unsafe extern "C" fn(NvDevice, *mut NvUsage) -> i32>,
    memory: Option<unsafe extern "C" fn(NvDevice, *mut NvMemory) -> i32>,
    temperature: Option<unsafe extern "C" fn(NvDevice, u32, *mut u32) -> i32>,
}
unsafe fn symbol<T>(module: *mut c_void, name: &core::ffi::CStr) -> Option<T> {
    let p = GetProcAddress(module, name.as_ptr());
    (!p.is_null()).then(|| core::mem::transmute_copy(&p))
}
#[repr(C)]
struct OpenAdapterFromLuid {
    luid: LUID,
    adapter: u32,
}
#[repr(C)]
struct QueryAdapterInfo {
    adapter: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}
#[repr(C)]
#[derive(Default)]
struct AdapterAddress {
    bus: u32,
    device: u32,
    function: u32,
}
/// KMTQAITYPE_ADAPTERADDRESS.
const ADAPTER_ADDRESS: u32 = 6;
/// Query an adapter's PCI bus/device/function from its DXGI LUID via D3DKMT.
unsafe fn pci_address(luid: LUID) -> Option<AdapterAddress> {
    let gdi = GetModuleHandleW(wide("gdi32.dll").as_ptr());
    let open: Option<unsafe extern "system" fn(*mut OpenAdapterFromLuid) -> i32> =
        symbol(gdi, c"D3DKMTOpenAdapterFromLuid");
    let query: Option<unsafe extern "system" fn(*mut QueryAdapterInfo) -> i32> =
        symbol(gdi, c"D3DKMTQueryAdapterInfo");
    let close: Option<unsafe extern "system" fn(*mut u32) -> i32> =
        symbol(gdi, c"D3DKMTCloseAdapter");
    let (Some(open), Some(query), Some(close)) = (open, query, close) else {
        return None;
    };
    let mut handle = OpenAdapterFromLuid { luid, adapter: 0 };
    if open(&mut handle) < 0 {
        return None;
    }
    let mut address = AdapterAddress::default();
    let mut info = QueryAdapterInfo {
        adapter: handle.adapter,
        kind: ADAPTER_ADDRESS,
        data: (&mut address as *mut AdapterAddress).cast(),
        size: core::mem::size_of::<AdapterAddress>() as u32,
    };
    let result = query(&mut info);
    let mut cleanup = handle.adapter;
    close(&mut cleanup);
    (result >= 0).then_some(address)
}

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
}
/// Standard ADL memory allocator callback (official ADL SDK uses CRT `malloc`).
unsafe extern "system" fn adl_malloc(size: i32) -> *mut c_void {
    if size <= 0 {
        core::ptr::null_mut()
    } else {
        malloc(size as usize)
    }
}
type AdlMalloc = unsafe extern "system" fn(i32) -> *mut c_void;
type AdlContext = *mut c_void;
const ADL_MAX_PATH: usize = 256;
const ADL_PMLOG_MAX_SENSORS: usize = 256;
const ADL_PMLOG_TEMPERATURE_EDGE: usize = 8;
const ADL_PMLOG_INFO_ACTIVITY_GFX: usize = 19;
const ADL_PMLOG_TEMPERATURE_HOTSPOT: usize = 27;

#[repr(C)]
#[derive(Clone, Copy)]
struct AdlAdapterInfo {
    size: i32,
    adapter_index: i32,
    udid: [u8; ADL_MAX_PATH],
    bus: i32,
    device: i32,
    function: i32,
    vendor_id: i32,
    adapter_name: [u8; ADL_MAX_PATH],
    display_name: [u8; ADL_MAX_PATH],
    present: i32,
    exist: i32,
    driver_path: [u8; ADL_MAX_PATH],
    driver_path_ext: [u8; ADL_MAX_PATH],
    pnp_string: [u8; ADL_MAX_PATH],
    os_display_index: i32,
}
const _: () = assert!(core::mem::size_of::<AdlAdapterInfo>() == 1572);
impl Default for AdlAdapterInfo {
    fn default() -> Self {
        // SAFETY: plain integer/byte fields.
        unsafe { core::mem::zeroed() }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AdlSingleSensorData {
    supported: i32,
    value: i32,
}
#[repr(C)]
struct AdlPmLogDataOutput {
    size: i32,
    sensors: [AdlSingleSensorData; ADL_PMLOG_MAX_SENSORS],
}
const _: () = assert!(core::mem::size_of::<AdlPmLogDataOutput>() == 2052);
impl Default for AdlPmLogDataOutput {
    fn default() -> Self {
        Self {
            size: core::mem::size_of::<Self>() as i32,
            sensors: [AdlSingleSensorData::default(); ADL_PMLOG_MAX_SENSORS],
        }
    }
}

struct Adl {
    module: *mut c_void,
    ctx: AdlContext,
    destroy: Option<unsafe extern "system" fn(AdlContext) -> i32>,
    num_adapters: Option<unsafe extern "system" fn(AdlContext, *mut i32) -> i32>,
    adapter_info: Option<unsafe extern "system" fn(AdlContext, *mut AdlAdapterInfo, i32) -> i32>,
    pmlog: Option<unsafe extern "system" fn(AdlContext, i32, *mut AdlPmLogDataOutput) -> i32>,
    vram_usage: Option<unsafe extern "system" fn(AdlContext, i32, *mut i32) -> i32>,
}
impl Adl {
    fn empty() -> Self {
        Self {
            module: core::ptr::null_mut(),
            ctx: core::ptr::null_mut(),
            destroy: None,
            num_adapters: None,
            adapter_info: None,
            pmlog: None,
            vram_usage: None,
        }
    }
    unsafe fn load() -> Self {
        let module = LoadLibraryExW(
            wide("atiadlxx.dll").as_ptr(),
            core::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        let mut a = Self::empty();
        a.module = module;
        if module.is_null() {
            return a;
        }
        let create: Option<unsafe extern "system" fn(AdlMalloc, i32, *mut AdlContext) -> i32> =
            symbol(module, c"ADL2_Main_Control_Create");
        a.destroy = symbol(module, c"ADL2_Main_Control_Destroy");
        a.num_adapters = symbol(module, c"ADL2_Adapter_NumberOfAdapters_Get");
        a.adapter_info = symbol(module, c"ADL2_Adapter_AdapterInfo_Get");
        a.pmlog = symbol(module, c"ADL2_New_QueryPMLogData_Get");
        a.vram_usage = symbol(module, c"ADL2_Adapter_DedicatedVRAMUsage_Get");
        if let Some(create) = create {
            let mut ctx: AdlContext = core::ptr::null_mut();
            // 0 = enumerate all adapters (including headless VR dGPUs with no display attached).
            if create(adl_malloc, 0, &mut ctx) == 0 && !ctx.is_null() {
                a.ctx = ctx;
            }
        }
        a
    }
    unsafe fn select(&self, luid: LUID) -> i32 {
        if self.ctx.is_null() {
            return -1;
        }
        let (Some(num_adapters), Some(adapter_info)) = (self.num_adapters, self.adapter_info)
        else {
            return -1;
        };
        let mut count = 0i32;
        if num_adapters(self.ctx, &mut count) != 0 || count <= 0 || count > 256 {
            return -1;
        }
        let mut infos = vec![AdlAdapterInfo::default(); count as usize];
        let bytes = (infos.len() * core::mem::size_of::<AdlAdapterInfo>()) as i32;
        if adapter_info(self.ctx, infos.as_mut_ptr(), bytes) != 0 {
            return -1;
        }
        let is_amd = |vid: i32| vid == 1002 || vid == 0x1002;
        if let Some(addr) = pci_address(luid) {
            let mut fallback = -1;
            for info in &infos {
                if is_amd(info.vendor_id)
                    && info.bus == addr.bus as i32
                    && info.device == addr.device as i32
                    && info.function == addr.function as i32
                {
                    if info.present != 0 && info.exist != 0 {
                        return info.adapter_index;
                    }
                    if fallback < 0 {
                        fallback = info.adapter_index;
                    }
                }
            }
            return fallback;
        }
        // Only fall back to a unique AMD GPU when D3DKMT BDF lookup itself failed.
        let mut unique_bdf: Option<(i32, i32, i32)> = None;
        let mut selected = -1;
        let mut selected_present = false;
        for info in &infos {
            if !is_amd(info.vendor_id) {
                continue;
            }
            let bdf = (info.bus, info.device, info.function);
            let active = info.present != 0 && info.exist != 0;
            match unique_bdf {
                None => {
                    unique_bdf = Some(bdf);
                    selected = info.adapter_index;
                    selected_present = active;
                }
                Some(first) if first == bdf => {
                    if active && !selected_present {
                        selected = info.adapter_index;
                        selected_present = true;
                    }
                }
                Some(_) => return -1,
            }
        }
        selected
    }
    unsafe fn sample(&self, adapter: i32, out: &mut HardwareStatistics) {
        if self.ctx.is_null() || adapter < 0 {
            return;
        }
        if let Some(pmlog) = self.pmlog {
            let mut data = AdlPmLogDataOutput::default();
            if pmlog(self.ctx, adapter, &mut data) == 0 {
                let gfx = data.sensors[ADL_PMLOG_INFO_ACTIVITY_GFX];
                if gfx.supported != 0 {
                    out.gpu_usage = (gfx.value as f64).clamp(0.0, 100.0);
                }
                let edge = data.sensors[ADL_PMLOG_TEMPERATURE_EDGE];
                let hot = data.sensors[ADL_PMLOG_TEMPERATURE_HOTSPOT];
                if edge.supported != 0 {
                    out.gpu_temperature = edge.value as f64;
                } else if hot.supported != 0 {
                    out.gpu_temperature = hot.value as f64;
                }
            }
        }
        if let Some(vram_usage) = self.vram_usage {
            let mut vram_mb = 0i32;
            if vram_usage(self.ctx, adapter, &mut vram_mb) == 0 && vram_mb >= 0 {
                out.gpu_memory_valid = true;
                out.gpu_memory_used = (vram_mb as u64).saturating_mul(1024 * 1024);
            }
        }
    }
}
impl Drop for Adl {
    fn drop(&mut self) {
        // SAFETY: the ADL context and library this instance created.
        unsafe {
            if !self.ctx.is_null() {
                if let Some(destroy) = self.destroy {
                    destroy(self.ctx);
                }
                self.ctx = core::ptr::null_mut();
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
                self.module = core::ptr::null_mut();
            }
        }
    }
}
impl Nvml {
    unsafe fn load() -> Nvml {
        let module = LoadLibraryExW(
            wide("nvml.dll").as_ptr(),
            core::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        let mut n = Nvml {
            module,
            initialized: false,
            shutdown: None,
            by_pci: None,
            count: None,
            by_index: None,
            usage: None,
            memory: None,
            temperature: None,
        };
        if module.is_null() {
            return n;
        }
        let init: Option<unsafe extern "C" fn() -> i32> = symbol(module, c"nvmlInit_v2");
        n.shutdown = symbol(module, c"nvmlShutdown");
        n.by_pci = symbol(module, c"nvmlDeviceGetHandleByPciBusId_v2");
        n.count = symbol(module, c"nvmlDeviceGetCount_v2");
        n.by_index = symbol(module, c"nvmlDeviceGetHandleByIndex_v2");
        n.usage = symbol(module, c"nvmlDeviceGetUtilizationRates");
        n.memory = symbol(module, c"nvmlDeviceGetMemoryInfo");
        n.temperature = symbol(module, c"nvmlDeviceGetTemperature");
        n.initialized = init.is_some_and(|init| init() == 0);
        n
    }
    unsafe fn select(&self, luid: LUID) -> NvDevice {
        if !self.initialized {
            return core::ptr::null_mut();
        }
        if let (Some(address), Some(by_pci)) = (pci_address(luid), self.by_pci) {
            let pci = format!(
                "00000000:{:02X}:{:02X}.{:X}\0",
                address.bus, address.device, address.function
            );
            let mut selected: NvDevice = core::ptr::null_mut();
            if by_pci(pci.as_ptr().cast(), &mut selected) == 0 {
                return selected;
            }
        }
        // A unique NVIDIA device is unambiguous; never an arbitrary GPU of several.
        let (mut n, mut selected) = (0u32, core::ptr::null_mut());
        match (self.count, self.by_index) {
            (Some(count), Some(by_index))
                if count(&mut n) == 0 && n == 1 && by_index(0, &mut selected) == 0 =>
            {
                selected
            }
            _ => core::ptr::null_mut(),
        }
    }
}
impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: the library this loaded.
        unsafe {
            if self.initialized {
                if let Some(shutdown) = self.shutdown {
                    shutdown();
                }
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
        }
    }
}

struct Sampler {
    nvml: Nvml,
    nv: NvDevice,
    adl: Option<Adl>,
    amd_adapter: i32,
    adapter: Option<IDXGIAdapter3>,
    luid: u64,
    last_idle: u64,
    last_total: u64,
    cpu_known: bool,
    previous_cores: [CoreTimes; 128],
    previous_core_count: u32,
    cpu_name: [u8; 96],
    gpu_name: [u8; 96],
    gpu_total: u64,
}
impl Sampler {
    unsafe fn new() -> Sampler {
        let mut s = Sampler {
            nvml: Nvml::load(),
            nv: core::ptr::null_mut(),
            adl: None,
            amd_adapter: -1,
            adapter: None,
            luid: 0,
            last_idle: 0,
            last_total: 0,
            cpu_known: false,
            previous_cores: [CoreTimes::default(); 128],
            previous_core_count: 0,
            cpu_name: [0; 96],
            gpu_name: [0; 96],
            gpu_total: 0,
        };
        let mut name = [0u16; 128];
        let mut size = core::mem::size_of_val(&name) as u32;
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0").as_ptr(),
            wide("ProcessorNameString").as_ptr(),
            RRF_RT_REG_SZ,
            core::ptr::null_mut(),
            name.as_mut_ptr().cast(),
            &mut size,
        ) == 0
        {
            utf8_into(name.as_ptr(), &mut s.cpu_name);
        }
        s
    }
    unsafe fn read(&mut self) -> HardwareStatistics {
        let start = now_ms();
        let mut out = HardwareStatistics::default();
        copy_name(&mut out.cpu_name, &self.cpu_name);
        let wanted = REQUESTED_ADAPTER.load(Acquire);
        if wanted != self.luid {
            self.adapter = None;
            self.nv = core::ptr::null_mut();
            self.amd_adapter = -1;
            self.gpu_total = 0;
            self.gpu_name[0] = 0;
            self.luid = wanted;
            if wanted != 0 {
                let luid = LUID {
                    LowPart: wanted as u32,
                    HighPart: (wanted >> 32) as i32,
                };
                let adapter = CreateDXGIFactory1::<IDXGIFactory4>()
                    .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(luid));
                if let Ok(adapter) = adapter {
                    if let Ok(desc) = adapter.GetDesc() {
                        self.gpu_total = desc.DedicatedVideoMemory as u64;
                        utf8_into(desc.Description.as_ptr(), &mut self.gpu_name);
                        if desc.VendorId == 0x10de {
                            self.nv = self.nvml.select(desc.AdapterLuid);
                        } else if desc.VendorId == 0x1002 {
                            let adl = self.adl.get_or_insert_with(|| Adl::load());
                            self.amd_adapter = adl.select(desc.AdapterLuid);
                        }
                    }
                    self.adapter = Some(adapter);
                }
            }
        }
        copy_name(&mut out.gpu_name, &self.gpu_name);
        out.gpu_memory_total = self.gpu_total;
        let (mut idle, mut kernel, mut user) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 {
            let (i, total) = (ticks(idle), ticks(kernel) + ticks(user));
            if self.cpu_known && total > self.last_total && i >= self.last_idle {
                out.cpu_usage = (100.0
                    * (1.0 - (i - self.last_idle) as f64 / (total - self.last_total) as f64))
                    .clamp(0.0, 100.0);
            }
            self.last_idle = i;
            self.last_total = total;
            self.cpu_known = true;
        }
        type NtQuery = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;
        let query: Option<NtQuery> = symbol(
            GetModuleHandleW(wide("ntdll.dll").as_ptr()),
            c"NtQuerySystemInformation",
        );
        let mut current = [CoreTimes::default(); 128];
        let mut bytes = 0u32;
        if let Some(query) = query {
            if query(
                PROCESSOR_PERFORMANCE,
                current.as_mut_ptr().cast(),
                core::mem::size_of_val(&current) as u32,
                &mut bytes,
            ) >= 0
            {
                let n = (bytes / core::mem::size_of::<CoreTimes>() as u32).min(128);
                out.core_count = n;
                if n == self.previous_core_count {
                    out.core_maximum = 0.0;
                    for index in 0..n as usize {
                        let (a, b) = (&self.previous_cores[index], &current[index]);
                        let total = b.kernel - a.kernel + b.user - a.user;
                        let idle_ticks = b.idle - a.idle;
                        out.cores[index] = if total > 0 {
                            (100.0 * (1.0 - idle_ticks as f64 / total as f64)).clamp(0.0, 100.0)
                                as f32
                        } else {
                            0.0
                        };
                        out.core_maximum = out.core_maximum.max(out.cores[index] as f64);
                    }
                }
                self.previous_cores = current;
                self.previous_core_count = n;
            }
        }
        let mut memory: MemoryStatus = core::mem::zeroed();
        memory.length = core::mem::size_of::<MemoryStatus>() as u32;
        if GlobalMemoryStatusEx(&mut memory) != 0 {
            out.ram_total = memory.total_phys;
            out.ram_used = memory.total_phys - memory.avail_phys;
        }
        let mut process = ProcessMemoryCounters {
            cb: core::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut process, process.cb) != 0 {
            out.app_working_set = process.working_set as u64;
            out.app_commit = process.private_usage as u64;
        }
        if let Some(adapter) = &self.adapter {
            let mut video = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut video)
                .is_ok()
            {
                out.gpu_process_memory_valid = true;
                out.gpu_process_used = video.CurrentUsage;
                out.gpu_process_budget = video.Budget;
            }
        }
        if !self.nv.is_null() {
            let (mut usage, mut memory, mut temperature) =
                (NvUsage::default(), NvMemory::default(), 0u32);
            if self.nvml.usage.is_some_and(|f| f(self.nv, &mut usage) == 0) {
                out.gpu_usage = usage.gpu as f64;
            }
            if self
                .nvml
                .memory
                .is_some_and(|f| f(self.nv, &mut memory) == 0)
            {
                out.gpu_memory_valid = true;
                out.gpu_memory_used = memory.used;
                out.gpu_memory_total = memory.total;
            }
            if self
                .nvml
                .temperature
                .is_some_and(|f| f(self.nv, 0, &mut temperature) == 0)
            {
                out.gpu_temperature = temperature as f64;
            }
        } else if self.amd_adapter >= 0 {
            if let Some(adl) = &self.adl {
                adl.sample(self.amd_adapter, &mut out);
            }
        }
        out.sample_ms = now_ms() - start;
        out
    }
}

/// Framegen's metrics switch (src/Framegen/Framegen.cpp MetricsEnabled), handed over by every call that can start the
/// monitor.
pub type MetricsEnabled = unsafe extern "C" fn() -> bool;

static REQUESTED_ADAPTER: AtomicU64 = AtomicU64::new(0);
static MONITOR_RUNNING: AtomicBool = AtomicBool::new(false);
struct State {
    stopping: bool,
    snapshot: HardwareStatistics,
    enabled: Option<MetricsEnabled>,
}
// SAFETY: the snapshot is plain data; the callback is a C function.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn enabled(state: &State) -> bool {
    // SAFETY: framegen's switch.
    state.enabled.is_some_and(|f| unsafe { f() })
}
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let state = guard.get_or_insert_with(|| State {
        stopping: false,
        snapshot: HardwareStatistics::default(),
        enabled: None,
    });
    f(state)
}
fn run() {
    cvr_host::name_this_thread("CVR hardware telemetry");
    // SAFETY: the sampler's Win32/DXGI/NVML calls, all on this thread.
    let mut sampler = unsafe { Sampler::new() };
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        let state = guard
            .as_mut()
            .expect("the state exists while the monitor runs");
        if state.stopping {
            break;
        }
        if !enabled(state) {
            guard = WAKE
                .wait_while(guard, |s| {
                    s.as_ref().is_some_and(|s| !s.stopping && !enabled(s))
                })
                .unwrap_or_else(|p| p.into_inner());
            continue;
        }
        drop(guard);
        // SAFETY: as above.
        let mut next = unsafe { sampler.read() };
        guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let state = guard
            .as_mut()
            .expect("the state exists while the monitor runs");
        next.sequence = state.snapshot.sequence + 1;
        state.snapshot = next;
        guard = WAKE
            .wait_timeout_while(guard, Duration::from_secs(1), |s| {
                s.as_ref().is_some_and(|s| !s.stopping && enabled(s))
            })
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}
fn wake(metrics: MetricsEnabled) {
    let mut thread = THREAD.lock().unwrap_or_else(|p| p.into_inner());
    let start = with_state(|state| {
        state.enabled = Some(metrics);
        if thread.is_none() && enabled(state) {
            state.stopping = false;
            MONITOR_RUNNING.store(true, SeqCst);
            true
        } else {
            false
        }
    });
    if start {
        *thread = Some(std::thread::spawn(run));
    }
    WAKE.notify_all();
}

/// The adapter of `device` sampled from now on (the monitor woken when it changes or is not running).
///
/// # Safety
/// `device` is a live D3D12 device or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_hw_telemetry_configure(
    device: *mut c_void,
    metrics: MetricsEnabled,
) {
    if device.is_null() || !metrics() {
        return;
    }
    let Some(device) =
        windows::Win32::Graphics::Direct3D12::ID3D12Device::from_raw_borrowed(&device)
    else {
        return;
    };
    let luid = device.GetAdapterLuid();
    let luid = ((luid.HighPart as u32 as u64) << 32) | luid.LowPart as u64;
    if REQUESTED_ADAPTER.swap(luid, AcqRel) != luid || !MONITOR_RUNNING.load(Acquire) {
        wake(metrics);
    }
}
/// The monitor started (when the metrics are on) or woken.
///
/// # Safety
/// `metrics` is framegen's switch.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_hw_telemetry_wake(metrics: MetricsEnabled) {
    wake(metrics);
}
/// The monitor stopped and joined; the snapshot cleared, keeping its sequence.
#[no_mangle]
pub extern "C" fn cvr_gpu_hw_telemetry_stop() {
    let mut thread = THREAD.lock().unwrap_or_else(|p| p.into_inner());
    with_state(|state| state.stopping = true);
    WAKE.notify_all();
    if let Some(handle) = thread.take() {
        let _ = handle.join();
    }
    with_state(|state| {
        let sequence = state.snapshot.sequence;
        state.snapshot = HardwareStatistics {
            sequence,
            ..Default::default()
        };
    });
    MONITOR_RUNNING.store(false, Release);
}
/// The last snapshot.
///
/// # Safety
/// `out` points to a HardwareStatistics.
#[no_mangle]
pub unsafe extern "C" fn cvr_gpu_hw_telemetry_read(out: *mut HardwareStatistics) {
    *out = with_state(|state| state.snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_reads_the_machine() {
        // SAFETY: the sampler's own calls.
        let (first, second) = unsafe {
            let mut sampler = Sampler::new();
            let first = sampler.read();
            std::thread::sleep(Duration::from_millis(200));
            (first, sampler.read())
        };
        assert!(first.cpu_name[0] != 0);
        assert!(first.ram_total > 0 && first.ram_used <= first.ram_total);
        assert!(first.app_working_set > 0);
        assert!(first.core_count > 0 && first.cpu_usage == -1.0);
        assert!(second.cpu_usage >= 0.0 && second.core_maximum >= 0.0);
    }

    #[test]
    fn gpu_telemetry_reads_primary_adapter() {
        // Test AMD ADL directly against the primary hardware DXGI adapter without mutating
        // global REQUESTED_ADAPTER (safe under parallel cargo test).
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else {
                return;
            };
            let Ok(adapter) = factory.EnumAdapters1(0) else {
                return;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                return;
            };
            if desc.VendorId == 0x1002 {
                let adl = Adl::load();
                let idx = adl.select(desc.AdapterLuid);
                if idx >= 0 {
                    let mut stats = HardwareStatistics {
                        gpu_memory_total: desc.DedicatedVideoMemory as u64,
                        ..Default::default()
                    };
                    adl.sample(idx, &mut stats);
                    assert!(
                        (0.0..=100.0).contains(&stats.gpu_usage),
                        "unexpected AMD gpu_usage: {}",
                        stats.gpu_usage
                    );
                    if stats.gpu_temperature >= 0.0 {
                        assert!(
                            stats.gpu_temperature > 0.0 && stats.gpu_temperature < 130.0,
                            "unexpected AMD gpu_temperature: {}",
                            stats.gpu_temperature
                        );
                    }
                    assert!(stats.gpu_memory_valid, "expected AMD gpu_memory_valid");
                    assert!(
                        stats.gpu_memory_used > 0
                            && stats.gpu_memory_used <= stats.gpu_memory_total,
                        "unexpected AMD VRAM: {} / {}",
                        stats.gpu_memory_used,
                        stats.gpu_memory_total
                    );
                }
            }
        }
    }
}
