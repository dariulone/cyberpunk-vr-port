//! The DLSS model each quality mode runs: the presets of sl::DLSSOptions.
//!
//! The engine leaves every preset at eDefault, so the DLSS library picks one per mode. Its current defaults (the NGX
//! hints logged at the first evaluate, "[foveated-native] ... presets=": K, K, K, M, L, K for DLAA, Quality, Balanced,
//! Performance, Ultra Performance, Ultra Quality) put the second-generation Transformer on the low-resolution modes --
//! M on Performance, L on Ultra Performance -- and K on the others. M and L are built for FP8 tensor math, which GPUs
//! before Ada do not have: on an RTX 3060 at 1864x2016 per eye an M evaluate cost 5.5 ms against 2.5 ms for K at
//! Quality and Balanced (vr_bench lod-dlss-perf / dlss-quality, 2026-11-28), so Performance ran at 42 fps, below
//! Quality's 46 and Balanced's 52: the mode meant to be fastest was the slowest.
//!
//! `xr_dlss_preset` (vrport.ini, read when the file changes):
//! * 0 auto (default): on a GPU without FP8 (NVAPI's architecture before Ada) Performance and Ultra Performance get K;
//!   elsewhere the library's choice stands;
//! * 1 the library's defaults everywhere;
//! * 2 K for every mode.
//!
//! Only presets the engine left at eDefault are replaced. Streamline re-creates the feature when the options' presets
//! change, so the setting takes effect at the next options call (every frame the engine sets them).
use core::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

use crate::streamline::DlssOptions;

/// sl::DLSSPreset::ePresetK.
pub const PRESET_K: u32 = 11;
/// NV_GPU_ARCHITECTURE_AD100 (nvapi.h): Ada, the first consumer architecture with FP8 tensor cores.
const ARCH_ADA: u32 = 0x190;

pub const AUTO: i32 = 0;
pub const LIBRARY: i32 = 1;
pub const K_EVERYWHERE: i32 = 2;
static POLICY: AtomicI32 = AtomicI32::new(AUTO);

/// What a policy does to one options struct, given whether the GPU has FP8 (a pure function, tested below).
pub fn rewrite(o: &mut DlssOptions, policy: i32, fp8: bool) -> bool {
    let before = (o.performance_preset, o.ultra_performance_preset, o.dlaa_preset, o.quality_preset, o.balanced_preset, o.ultra_quality_preset);
    let k = |p: &mut u32| {
        if *p == 0 {
            *p = PRESET_K;
        }
    };
    match policy {
        LIBRARY => {}
        K_EVERYWHERE => {
            for p in [
                &mut o.dlaa_preset,
                &mut o.quality_preset,
                &mut o.balanced_preset,
                &mut o.performance_preset,
                &mut o.ultra_performance_preset,
                &mut o.ultra_quality_preset,
            ] {
                k(p);
            }
        }
        _ if !fp8 => {
            k(&mut o.performance_preset);
            k(&mut o.ultra_performance_preset);
        }
        _ => {}
    }
    before != (o.performance_preset, o.ultra_performance_preset, o.dlaa_preset, o.quality_preset, o.balanced_preset, o.ultra_quality_preset)
}

/// The options the engine (or the port, for its eyes' viewports) hands Streamline, with the policy applied.
pub fn apply(o: &mut DlssOptions) {
    let policy = POLICY.load(Ordering::Relaxed);
    let fp8 = architecture().is_none_or(|a| a >= ARCH_ADA);
    if rewrite(o, policy, fp8) {
        static LOGGED: AtomicI32 = AtomicI32::new(-1);
        if LOGGED.swap(policy, Ordering::Relaxed) != policy {
            cvr_host::log!(
                "[dlss-presets] xr_dlss_preset={} on GPU architecture 0x{:X}: presets DLAA/Q/B/P/UP/UQ {}/{}/{}/{}/{}/{} (11 = K)\n",
                policy,
                architecture().unwrap_or(0),
                o.dlaa_preset,
                o.quality_preset,
                o.balanced_preset,
                o.performance_preset,
                o.ultra_performance_preset,
                o.ultra_quality_preset
            );
        }
    }
}

/// The policy now in force.
pub fn policy() -> i32 {
    POLICY.load(Ordering::Relaxed)
}

/// `xr_dlss_preset=<n>` from the ini's text (the poller calls this when the file changed); a missing key is auto.
pub fn read_ini(path: *const c_char) {
    if path.is_null() {
        return;
    }
    // SAFETY: the poller's NUL-terminated path.
    let path = unsafe { core::ffi::CStr::from_ptr(path) }.to_string_lossy().into_owned();
    let Ok(text) = std::fs::read(&path) else { return };
    POLICY.store(parse(&String::from_utf8_lossy(&text)), Ordering::Relaxed);
}
fn parse(text: &str) -> i32 {
    let mut value = AUTO;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once('=') else { continue };
        if key.trim() == "xr_dlss_preset" {
            if let Ok(v) = rest.trim().parse::<i32>() {
                value = if (AUTO..=K_EVERYWHERE).contains(&v) { v } else { AUTO };
            }
        }
    }
    value
}

/// The first NVIDIA GPU's architecture (NvAPI_GPU_GetArchInfo), once; None without NVAPI.
pub fn architecture() -> Option<u32> {
    static ARCH: OnceLock<Option<u32>> = OnceLock::new();
    if let Some(&arch) = ARCH.get() {
        return arch;
    }
    match nvidia() {
        Some(true) => *ARCH.get_or_init(query_architecture),
        Some(false) => *ARCH.get_or_init(|| None),
        // no device yet: asked again later, nothing latched
        None => None,
    }
}
/// Whether the game's adapter is NVIDIA's; an adapter whose vendor query fails counts as NVIDIA.
#[cfg(all(feature = "rust-build", not(test)))]
fn nvidia() -> Option<bool> {
    if crate::device_creation::game_objects::game_device().is_null() {
        return None;
    }
    Some(crate::single_pass::game_vendor().is_none_or(|v| v == 0x10DE))
}
#[cfg(not(all(feature = "rust-build", not(test))))]
fn nvidia() -> Option<bool> {
    Some(true)
}

#[cfg(not(test))]
fn query_architecture() -> Option<u32> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExA, LOAD_LIBRARY_SEARCH_SYSTEM32};
    type QueryInterface = unsafe extern "C" fn(u32) -> *mut c_void;
    type Initialize = unsafe extern "C" fn() -> i32;
    type EnumGpus = unsafe extern "C" fn(*mut [*mut c_void; 64], *mut u32) -> i32;
    type GetArchInfo = unsafe extern "C" fn(*mut c_void, *mut ArchInfo) -> i32;
    #[repr(C)]
    struct ArchInfo {
        version: u32,
        architecture: u32,
        implementation: u32,
        revision: u32,
    }
    // NVAPI's interface ids (nvapi_interface.h).
    const INITIALIZE: u32 = 0x0150_E828;
    const ENUM_PHYSICAL_GPUS: u32 = 0xE5AC_921F;
    const GET_ARCH_INFO: u32 = 0xD826_5D24;
    // SAFETY: NVAPI's documented entry points, called with their own structures.
    unsafe {
        // System32 only: a wrapper nvapi64.dll beside the game (fakenvapi, OptiScaler) is never taken.
        let module = LoadLibraryExA(
            c"nvapi64.dll".as_ptr() as *const u8,
            core::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return None;
        }
        let qi: QueryInterface = core::mem::transmute(GetProcAddress(module, c"nvapi_QueryInterface".as_ptr() as *const u8)?);
        let init = qi(INITIALIZE);
        let enumerate = qi(ENUM_PHYSICAL_GPUS);
        let arch = qi(GET_ARCH_INFO);
        if init.is_null() || enumerate.is_null() || arch.is_null() {
            return None;
        }
        if core::mem::transmute::<*mut c_void, Initialize>(init)() != 0 {
            return None;
        }
        let mut gpus = [core::ptr::null_mut(); 64];
        let mut count = 0u32;
        if core::mem::transmute::<*mut c_void, EnumGpus>(enumerate)(&mut gpus, &mut count) != 0 || count == 0 {
            return None;
        }
        let mut info = ArchInfo { version: core::mem::size_of::<ArchInfo>() as u32 | (2 << 16), architecture: 0, implementation: 0, revision: 0 };
        if core::mem::transmute::<*mut c_void, GetArchInfo>(arch)(gpus[0], &mut info) != 0 {
            return None;
        }
        cvr_host::log!("[dlss-presets] NVAPI: GPU architecture 0x{:X} (FP8 from 0x{:X})\n", info.architecture, ARCH_ADA);
        Some(info.architecture)
    }
}
#[cfg(test)]
fn query_architecture() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_gives_k_to_the_low_modes_without_fp8_only() {
        let mut o = DlssOptions::default();
        assert!(rewrite(&mut o, AUTO, false));
        assert_eq!((o.performance_preset, o.ultra_performance_preset, o.quality_preset, o.balanced_preset), (PRESET_K, PRESET_K, 0, 0));
        let mut o = DlssOptions::default();
        assert!(!rewrite(&mut o, AUTO, true));
        assert_eq!(o.performance_preset, 0);
        // the library's defaults, and an explicit preset the engine chose, are left alone
        let mut o = DlssOptions { performance_preset: 13, ..DlssOptions::default() };
        assert!(!rewrite(&mut o, LIBRARY, false));
        rewrite(&mut o, AUTO, false);
        assert_eq!((o.performance_preset, o.ultra_performance_preset), (13, PRESET_K));
        let mut o = DlssOptions::default();
        rewrite(&mut o, K_EVERYWHERE, true);
        assert_eq!([o.dlaa_preset, o.quality_preset, o.balanced_preset, o.performance_preset, o.ultra_performance_preset, o.ultra_quality_preset], [PRESET_K; 6]);
    }

    #[test]
    fn the_ini_key_parses_and_bad_values_fall_back_to_auto() {
        assert_eq!(parse("xr_vrs=2\nxr_dlss_preset=1\n"), LIBRARY);
        assert_eq!(parse("xr_dlss_preset = 2\r\n"), K_EVERYWHERE);
        assert_eq!(parse("xr_dlss_preset=7\n"), AUTO);
        assert_eq!(parse("xr_sharpmix=0.5\n"), AUTO);
    }
}
