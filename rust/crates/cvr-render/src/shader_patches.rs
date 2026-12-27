//! Shader twins and the shader census (formerly src/Render/HiddenAreaShaders.cpp; docs/hidden-area-mask-20261009.md).
//!
//! Patched shaders live beside the plugin, named by the FNV-1a of the original: `hidden_area\` holds signed containers
//! followed by 'HAM1', a count and the bit offsets of four placeholder constants (the visible ellipse), and every other
//! group's folder (`asym\`, `view_dir\`, `stereo_merge\`, ...) holds a signed container used as it is. Under engine
//! stereo, `hidden_area_es\<set>\` holds side-by-side hidden-area patches built on the twin of that set: 'HAM2' and
//! eight placeholders (each eye's ellipse), bound in place of that twin while the mask is on. A pipeline the
//! engine creates with such a shader is registered with a creator that rebuilds its description around other bytecode;
//! its twins hang off the pipeline itself (private data), so a reused address never inherits another pipeline's twins,
//! and Bind hands out the twin while its group (or the mask) is on.
//!
//! The census: with `cvr_shader_census.txt` in the log folder at startup, every shader a pipeline is created with is
//! kept, so the dispatches and draws of each render-graph node can be logged (CyberpunkVR_ShaderCensusLog) and their
//! shaders dumped once.
//!
//! The counters stay exported by the C++ half (the DLL's export table); it hands this module their addresses.
use cvr_host::fast::{FastMap, FastSet};
use core::ffi::c_void;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use cvr_host::paths::{self, Folder};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;

use crate::dxil_patch;

// ---- the exported counters (Render/HiddenAreaShaders.cpp)

/// CensusRecord: one row of CyberpunkVR_ShaderCensusLog.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CensusRecord {
    node: u32,
    side: i32,
    kind: u32,
    x: u32,
    y: u32,
    z: u32,
    hash: u64,
    count: u32,
    bytes: u32,
    pso: u64,
}
const _: () = assert!(core::mem::size_of::<CensusRecord>() == 48);
impl CensusRecord {
    pub const ZERO: CensusRecord = CensusRecord { node: 0, side: 0, kind: 0, x: 0, y: 0, z: 0, hash: 0, count: 0, bytes: 0, pso: 0 };
}

/// One fixed group's switch and counters.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupCounters {
    enabled: *const AtomicU32,
    loaded: *const AtomicU32,
    built: *const AtomicU32,
    failed: *const AtomicU32,
    binds: *const AtomicU64,
}
/// CvrShaderPatchCounters: the addresses of every exported switch and counter.
#[repr(C)]
pub struct Counters {
    hidden_area_enabled: *const AtomicU32,
    census: *const AtomicU32,
    census_recording: *const AtomicU32,
    census_pipelines: *const AtomicU64,
    census_log: *mut CensusRecord,
    census_log_len: u32,
    ham_patch: *const AtomicU32,
    ham_loaded: *const AtomicU32,
    ham_registered: *const AtomicU32,
    ham_built: *const AtomicU32,
    ham_failed: *const AtomicU32,
    ham_binds: *const AtomicU64,
    groups: [GroupCounters; GROUPS],
}

// In the plugin the table is PLUGIN (the Rust exports) and the two queries are called directly; a program without the
// plugin's exports (the unit tests) reads every switch off and its counters go nowhere, with no link-time reference to
// C++. A table attached through cvr_shader_patches_attach takes precedence.
#[cfg(not(feature = "rust-build"))]
static SWITCH_OFF: AtomicU32 = AtomicU32::new(0);
#[cfg(not(feature = "rust-build"))]
static SINK32: AtomicU32 = AtomicU32::new(0);
#[cfg(not(feature = "rust-build"))]
static SINK64: AtomicU64 = AtomicU64::new(0);
struct Detached(Counters);
// SAFETY: the pointers name the statics above.
unsafe impl Sync for Detached {}
#[cfg(not(feature = "rust-build"))]
static DETACHED: Detached = Detached(Counters {
    hidden_area_enabled: &SWITCH_OFF,
    census: &SWITCH_OFF,
    census_recording: &SINK32,
    census_pipelines: &SINK64,
    census_log: core::ptr::null_mut(),
    census_log_len: 0,
    ham_patch: &SWITCH_OFF,
    ham_loaded: &SINK32,
    ham_registered: &SINK32,
    ham_built: &SINK32,
    ham_failed: &SINK32,
    ham_binds: &SINK64,
    groups: [GroupCounters {
        enabled: &SWITCH_OFF,
        loaded: &SINK32,
        built: &SINK32,
        failed: &SINK32,
        binds: &SINK64,
    }; GROUPS],
});
static COUNTERS: AtomicPtr<Counters> = AtomicPtr::new(core::ptr::null_mut());
static ENGINE_STEREO: AtomicUsize = AtomicUsize::new(0);
static MENU_MODE: AtomicUsize = AtomicUsize::new(0);

/// The plugin's table: the exported switches and counters shader_patch_exports.rs defines (the census log with them).
#[cfg(feature = "rust-build")]
static PLUGIN: Detached = {
    use crate::shader_patch_exports as e;
    macro_rules! group {
        ($on:ident, $loaded:ident, $built:ident, $failed:ident, $binds:ident) => {
            GroupCounters { enabled: &e::$on, loaded: &e::$loaded, built: &e::$built, failed: &e::$failed, binds: &e::$binds }
        };
    }
    Detached(Counters {
        hidden_area_enabled: &crate::used_moved_exports_rest::CyberpunkVR_HiddenAreaEnabled,
        census: &e::CyberpunkVR_ShaderCensus,
        census_recording: &e::CyberpunkVR_ShaderCensusRecording,
        census_pipelines: &e::CyberpunkVR_ShaderCensusPipelines,
        census_log: e::CyberpunkVR_ShaderCensusLog.0.get().cast(),
        census_log_len: e::CENSUS_LOG_LENGTH as u32,
        ham_patch: &e::CyberpunkVR_HiddenAreaPatch,
        ham_loaded: &e::CyberpunkVR_HiddenAreaPatchLoaded,
        ham_registered: &e::CyberpunkVR_HiddenAreaPatchRegistered,
        ham_built: &e::CyberpunkVR_HiddenAreaPatchBuilt,
        ham_failed: &e::CyberpunkVR_HiddenAreaPatchFailed,
        ham_binds: &e::CyberpunkVR_HiddenAreaPatchBinds,
        groups: [
            group!(CyberpunkVR_AsymFogPatch, CyberpunkVR_AsymFogPatchLoaded, CyberpunkVR_AsymFogPatchBuilt, CyberpunkVR_AsymFogPatchFailed, CyberpunkVR_AsymFogPatchBinds),
            group!(CyberpunkVR_AsymSsrPatch, CyberpunkVR_AsymSsrPatchLoaded, CyberpunkVR_AsymSsrPatchBuilt, CyberpunkVR_AsymSsrPatchFailed, CyberpunkVR_AsymSsrPatchBinds),
            group!(CyberpunkVR_AsymAoPatch, CyberpunkVR_AsymAoPatchLoaded, CyberpunkVR_AsymAoPatchBuilt, CyberpunkVR_AsymAoPatchFailed, CyberpunkVR_AsymAoPatchBinds),
            group!(CyberpunkVR_ParticleFacing, CyberpunkVR_ParticleFacingLoaded, CyberpunkVR_ParticleFacingBuilt, CyberpunkVR_ParticleFacingFailed, CyberpunkVR_ParticleFacingBinds),
            group!(CyberpunkVR_ExposureCentre, CyberpunkVR_ExposureCentreLoaded, CyberpunkVR_ExposureCentreBuilt, CyberpunkVR_ExposureCentreFailed, CyberpunkVR_ExposureCentreBinds),
            group!(CyberpunkVR_AsymShadowPatch, CyberpunkVR_AsymShadowPatchLoaded, CyberpunkVR_AsymShadowPatchBuilt, CyberpunkVR_AsymShadowPatchFailed, CyberpunkVR_AsymShadowPatchBinds),
            group!(CyberpunkVR_ViewDirPatch, CyberpunkVR_ViewDirPatchLoaded, CyberpunkVR_ViewDirPatchBuilt, CyberpunkVR_ViewDirPatchFailed, CyberpunkVR_ViewDirPatchBinds),
            group!(CyberpunkVR_ScreenFxPatch, CyberpunkVR_ScreenFxPatchLoaded, CyberpunkVR_ScreenFxPatchBuilt, CyberpunkVR_ScreenFxPatchFailed, CyberpunkVR_ScreenFxPatchBinds),
            group!(CyberpunkVR_StereoMergePatch, CyberpunkVR_StereoMergePatchLoaded, CyberpunkVR_StereoMergePatchBuilt, CyberpunkVR_StereoMergePatchFailed, CyberpunkVR_StereoMergePatchBinds),
            group!(CyberpunkVR_StereoEyePatch, CyberpunkVR_StereoEyePatchLoaded, CyberpunkVR_StereoEyePatchBuilt, CyberpunkVR_StereoEyePatchFailed, CyberpunkVR_StereoEyePatchBinds),
            group!(CyberpunkVR_StereoBloomPatch, CyberpunkVR_StereoBloomPatchLoaded, CyberpunkVR_StereoBloomPatchBuilt, CyberpunkVR_StereoBloomPatchFailed, CyberpunkVR_StereoBloomPatchBinds),
            group!(CyberpunkVR_StereoParticleLightingPatch, CyberpunkVR_StereoParticleLightingPatchLoaded, CyberpunkVR_StereoParticleLightingPatchBuilt, CyberpunkVR_StereoParticleLightingPatchFailed, CyberpunkVR_StereoParticleLightingPatchBinds),
            group!(CyberpunkVR_StereoLightCullPatch, CyberpunkVR_StereoLightCullPatchLoaded, CyberpunkVR_StereoLightCullPatchBuilt, CyberpunkVR_StereoLightCullPatchFailed, CyberpunkVR_StereoLightCullPatchBinds),
            group!(CyberpunkVR_StereoDistantLightPatch, CyberpunkVR_StereoDistantLightPatchLoaded, CyberpunkVR_StereoDistantLightPatchBuilt, CyberpunkVR_StereoDistantLightPatchFailed, CyberpunkVR_StereoDistantLightPatchBinds),
            group!(CyberpunkVR_StereoProbeCullPatch, CyberpunkVR_StereoProbeCullPatchLoaded, CyberpunkVR_StereoProbeCullPatchBuilt, CyberpunkVR_StereoProbeCullPatchFailed, CyberpunkVR_StereoProbeCullPatchBinds),
            group!(CyberpunkVR_StereoRtPatch, CyberpunkVR_StereoRtPatchLoaded, CyberpunkVR_StereoRtPatchBuilt, CyberpunkVR_StereoRtPatchFailed, CyberpunkVR_StereoRtPatchBinds),
            group!(CyberpunkVR_StereoLightMergePatch, CyberpunkVR_StereoLightMergePatchLoaded, CyberpunkVR_StereoLightMergePatchBuilt, CyberpunkVR_StereoLightMergePatchFailed, CyberpunkVR_StereoLightMergePatchBinds),
            group!(CyberpunkVR_StereoAmbientEyePatch, CyberpunkVR_StereoAmbientEyePatchLoaded, CyberpunkVR_StereoAmbientEyePatchBuilt, CyberpunkVR_StereoAmbientEyePatchFailed, CyberpunkVR_StereoAmbientEyePatchBinds),
        ],
    })
};
#[cfg(feature = "rust-build")]
extern "C" {
    fn GetMenuMode() -> i32;
}

fn counters() -> &'static Counters {
    let p = COUNTERS.load(Ordering::Acquire);
    if p.is_null() {
        #[cfg(feature = "rust-build")]
        return &PLUGIN.0;
        #[cfg(not(feature = "rust-build"))]
        &DETACHED.0
    } else {
        // SAFETY: the C++ half's table of its exports, alive for the process.
        unsafe { &*p }
    }
}
fn a32(p: *const AtomicU32) -> &'static AtomicU32 {
    // SAFETY: an exported std::atomic<uint32_t> (same layout) or a static here, alive for the process.
    unsafe { &*p }
}
fn a64(p: *const AtomicU64) -> &'static AtomicU64 {
    // SAFETY: an exported std::atomic<uint64_t> or a static here, alive for the process.
    unsafe { &*p }
}
/// cvr::engine_stereo::Enabled.
fn engine_stereo() -> bool {
    match ENGINE_STEREO.load(Ordering::Acquire) {
        #[cfg(feature = "rust-build")]
        0 => crate::engine_stereo::cvr_engine_stereo_enabled(),
        #[cfg(not(feature = "rust-build"))]
        0 => false,
        // SAFETY: the function the C++ half attached.
        f => unsafe { core::mem::transmute::<usize, extern "C" fn() -> bool>(f)() },
    }
}
/// GetMenuMode.
fn menu_mode() -> i32 {
    match MENU_MODE.load(Ordering::Acquire) {
        // SAFETY: the plugin's VrCore.cpp export.
        #[cfg(feature = "rust-build")]
        0 => unsafe { GetMenuMode() },
        #[cfg(not(feature = "rust-build"))]
        0 => 0,
        // SAFETY: the function the C++ half attached.
        f => unsafe { core::mem::transmute::<usize, extern "C" fn() -> i32>(f)() },
    }
}

/// The C++ half's counters and queries (Render/HiddenAreaShaders.cpp, at its static initialisation).
///
/// # Safety
/// `counters` is a CvrShaderPatchCounters table alive for the process, or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_attach(
    counters: *const Counters,
    engine_stereo: Option<extern "C" fn() -> bool>,
    menu_mode: Option<extern "C" fn() -> i32>,
) {
    ENGINE_STEREO.store(engine_stereo.map_or(0, |f| f as usize), Ordering::Release);
    MENU_MODE.store(menu_mode.map_or(0, |f| f as usize), Ordering::Release);
    COUNTERS.store(counters as *mut Counters, Ordering::Release);
}

// ---- the groups

const GROUPS: usize = 18;
const ASYM_SSR: usize = 1;
const ASYM_AO: usize = 2;
const DPL_GROUP: usize = 11;
const STEREO_RT: usize = 15;
const LIGHT_MERGE: usize = 16;
const AMBIENT_EYE: usize = 17;
/// ScreenSpaceReflections empty-tile fill (2.51): its fixed twin only adds wide_merge, which engine stereo never enables.
const SSR_FILL_KEY: u64 = 0x6400_b9e5_d866_0cec;
/// DecoupledParticleLighting Stage 4 (`ClearDplTexture`): draws.rs clamps Dispatch(128,128,1) -> (8,8,1) when bound.
const DPL_CLEAR_KEY: u64 = 0x59fd_6d65_6dc8_f302;
static DPL_CLEAR_PSO: AtomicUsize = AtomicUsize::new(0);
/// Live switch: 1 = skip the dead DLSS-RR G-buffer guide prep dispatch inside `ApplyDLSS` when DLSS-RR is off.
#[no_mangle]
pub static CyberpunkVR_SkipUnusedDlssRrPrep: AtomicU32 = AtomicU32::new(1);
/// Number of dead `ApplyDLSS` RR guide prep dispatches skipped.
#[no_mangle]
pub static CyberpunkVR_DebugDlssRrPrepSkips: AtomicU64 = AtomicU64::new(0);
/// Compute PSOs whose DXBC `PSV0` resource signature matches CP2077's `ApplyDLSS` DLSS-RR guide prep shader
/// (`0x4d3bfe15a052722c`: Compute stage, space 0 only: CBVs b0+b6+b12, SRVs t0..t6 with t6=SRVStructured, UAVs u0..u2).
static DLSS_RR_PREP_PSOS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static DLSS_RR_PREP_COUNT: AtomicU32 = AtomicU32::new(0);

/// Inspects a DXBC container's `PSV0` chunk and returns true iff it is a Compute shader whose
/// space-0 bindings match CP2077's `ApplyDLSS` RR guide prep shader (b0+b6+b12, t0..t6 with t6 structured, u0..u2).
pub(crate) fn is_dlss_rr_prep_cs(cs: &[u8]) -> bool {
    const WANT_CBV: u64 = (1 << 0) | (1 << 6) | (1 << 12);
    const WANT_SRV: u64 = 0x7F; // t0..=t6
    const WANT_UAV: u64 = 0x07; // u0..=u2
    if cs.len() < 36 || &cs[..4] != b"DXBC" {
        return false;
    }
    let u32_at = |buf: &[u8], off: usize| -> Option<u32> {
        let s = buf.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let Some(parts) = u32_at(cs, 28) else { return false };
    if parts == 0 || parts > 64 {
        return false;
    }
    for i in 0..parts as usize {
        let Some(off) = u32_at(cs, 32 + i * 4).map(|v| v as usize) else { return false };
        let Some(fourcc) = cs.get(off..off.saturating_add(4)) else { return false };
        if fourcc != b"PSV0" {
            continue;
        }
        let Some(sz) = u32_at(cs, off + 4).map(|v| v as usize) else { return false };
        let Some(d) = cs.get(off + 8..off + 8 + sz) else { return false };
        let Some(ri_sz) = u32_at(d, 0).map(|v| v as usize) else { return false };
        if ri_sz >= 25 && *d.get(4 + 24).unwrap_or(&0) != 5 {
            // PSV1+ ShaderStage != Compute (5).
            return false;
        }
        let pos = match 4usize.checked_add(ri_sz) {
            Some(p) => p,
            None => return false,
        };
        let Some(res_count) = u32_at(d, pos).map(|v| v as usize) else { return false };
        if res_count == 0 || res_count > 128 {
            return false;
        }
        let Some(bind_sz) = u32_at(d, pos + 4).map(|v| v as usize) else { return false };
        if bind_sz < 16 {
            return false;
        }
        let table = pos + 8;
        let (mut cbv, mut srv, mut uav) = (0u64, 0u64, 0u64);
        let mut t6_structured = false;
        for r in 0..res_count {
            let base = match table.checked_add(r * bind_sz) {
                Some(b) => b,
                None => return false,
            };
            let (Some(ty), Some(space), Some(lo), Some(hi)) = (
                u32_at(d, base),
                u32_at(d, base + 4),
                u32_at(d, base + 8),
                u32_at(d, base + 12),
            ) else {
                return false;
            };
            if ty == 1 {
                // Sampler: ignore static/dynamic root samplers.
                continue;
            }
            if space != 0 || hi < lo || hi >= 64 {
                return false;
            }
            let width = hi - lo + 1;
            let mask = if width >= 64 { u64::MAX } else { ((1u64 << width) - 1) << lo };
            match ty {
                2 => cbv |= mask,
                3..=5 => {
                    srv |= mask;
                    if ty == 5 && lo == 6 && hi == 6 {
                        t6_structured = true;
                    }
                }
                6..=9 => uav |= mask,
                _ => return false,
            }
        }
        return cbv == WANT_CBV && srv == WANT_SRV && uav == WANT_UAV && t6_structured;
    }
    false
}

/// Fast lock-free check used only inside `ApplyDLSS` (`0x33EE3E0`).
#[inline]
pub fn is_dlss_rr_prep_pso(pso: *mut c_void) -> bool {
    if pso.is_null() || DLSS_RR_PREP_COUNT.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let addr = pso as usize;
    DLSS_RR_PREP_PSOS.iter().any(|s| s.load(Ordering::Relaxed) == addr)
}
/// Each fixed group's folder, and whether its twin is created with the original pipeline (eager) instead of at its
/// first bind. 16 and 17 are alternates: a second twin of a shader another group already twins.
const FOLDERS: [(&str, bool); GROUPS] = [
    ("asym", false),
    ("asym_ssr", false),
    ("asym_ao", false),
    ("asym_particles", true),
    ("asym_expo", false),
    ("asym_shadow", false),
    ("view_dir", true),
    ("screen_fx", false),
    ("stereo_merge", false),
    ("stereo_eye", false),
    ("stereo_bloom", false),
    ("stereo_particle_lighting", false),
    ("stereo_light_cull", false),
    ("stereo_distant_light", false),
    ("stereo_probe_cull", false),
    ("stereo_rt", false),
    ("stereo_light_merge", false),
    ("stereo_ambient_eye", false),
];
fn group_enabled(group: usize) -> bool {
    a32(counters().groups[group].enabled).load(Ordering::Relaxed) != 0
}
fn is_alternate(group: usize) -> bool {
    group == LIGHT_MERGE || group == AMBIENT_EYE
}
/// Whether an alternate twin is bound in place of its shader's fixed twin: its switch on under engine stereo, and for
/// the ambient pass's merge-less twin, no SSR pass running.
fn alternate_wanted(group: usize) -> bool {
    group_enabled(group) && engine_stereo() && (group != AMBIENT_EYE || !ssr_running())
}
/// Optional foveated variants of alternates (`stereo_light_merge_fov` for LIGHT_MERGE, `asym_ssr_es_fov` for ASYM_SSR,
/// `asym_ao_es_fov` for ASYM_AO), bound only while their foveation switch is active so mode 0 runs clean twins with
/// zero foveation ALU/VGPR cost.
const ALT_FOV_FOLDERS: [(&str, usize); 3] = [
    ("stereo_light_merge_fov", LIGHT_MERGE),
    ("asym_ssr_es_fov", ASYM_SSR),
    ("asym_ao_es_fov", ASYM_AO),
];
fn alternate_fov_wanted(group: usize) -> bool {
    #[cfg(feature = "rust-build")]
    match group {
        LIGHT_MERGE => crate::block_rewrites::light_buffers_foveation_enabled(),
        ASYM_SSR => crate::block_rewrites::ssr_foveation_enabled(),
        ASYM_AO => crate::block_rewrites::ao_foveation_cones_enabled(),
        _ => false,
    }
    #[cfg(not(feature = "rust-build"))]
    {
        let _ = group;
        false
    }
}
/// Under engine stereo, SSR empty-tile fill (`6400b9e5d8660cec`) only carries wide_merge, which engine stereo never turns
/// on; keeping the original 37-inst shader avoids binding the dead 544-inst twin.
fn skip_fixed_under_es(group: usize, key: u64) -> bool {
    group == ASYM_SSR && key == SSR_FILL_KEY && engine_stereo()
}
thread_local! {
    /// Set by `bind()` when the returned pipeline is an active LIGHT_MERGE twin (clean, fov, or HAM2 on top of either).
    static LAST_BIND_LIGHT_MERGE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    /// Set by `bind()` when the returned pipeline is an active DPL `ClearDplTexture` (`59fd6d656dc8f302`) twin.
    static LAST_BIND_DPL_CLEAR: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
/// True when the last `shader_patches::bind` call on this thread returned a LIGHT_MERGE twin.
pub fn last_bind_was_light_merge() -> bool {
    LAST_BIND_LIGHT_MERGE.get()
}
/// True when the last `shader_patches::bind` call on this thread returned the DPL `ClearDplTexture` twin.
pub fn last_bind_was_dpl_clear() -> bool {
    LAST_BIND_DPL_CLEAR.get()
}

/// Engine-stereo twins of fixed groups, loaded as those groups' alternates: the twin without the wide merge, which
/// engine stereo never turns on (ssr_merge.rs). Folder, group.
const ES_FOLDERS: [(&str, usize); 2] = [("asym_ssr_es", 1), ("asym_ao_es", 2)];

// ---- whether the SSR pass runs

/// ScreenSpaceReflections (2.5, src/Stereo/NodeNames.inc): it binds its pipelines only while SSR is on.
const SSR_NODE: u32 = 0x341_D690;
/// The tick (ms) the SSR pass last bound a pipeline; 0 never.
static SSR_SEEN: AtomicU64 = AtomicU64::new(0);
/// How long an SSR pass counts as running: a frame at 10 fps and the next one's recording.
const SSR_WINDOW_MS: u64 = 1000;
fn tick() -> u64 {
    // SAFETY: a plain clock read.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
/// NotePipeline: the engine set a pipeline while recording render-graph node `node`.
pub fn note_pipeline_node(node: u32) {
    if node == SSR_NODE {
        SSR_SEEN.store(tick(), Ordering::Relaxed);
    }
}
/// Whether an SSR pass ran within the last second (the merge twin is worth its cost only then).
pub fn ssr_running() -> bool {
    let seen = SSR_SEEN.load(Ordering::Relaxed);
    seen != 0 && tick().wrapping_sub(seen) < SSR_WINDOW_MS
}

#[cfg(test)]
mod ssr_tests {
    use super::*;

    #[test]
    fn only_the_ssr_node_counts_and_it_expires() {
        assert!(!ssr_running());
        note_pipeline_node(0x3401FC); // RenderLightsIntegrate
        assert!(!ssr_running());
        note_pipeline_node(SSR_NODE);
        assert!(ssr_running());
        SSR_SEEN.store(tick().wrapping_sub(SSR_WINDOW_MS + 1), Ordering::Relaxed);
        assert!(!ssr_running());
        // the merge-less ambient twin is an alternate, chosen per bind; the light pass's stays one too
        assert!(is_alternate(AMBIENT_EYE) && is_alternate(LIGHT_MERGE) && !is_alternate(8));
        assert_eq!(FOLDERS[AMBIENT_EYE].0, "stereo_ambient_eye");
    }

    #[test]
    fn the_stereo_ellipses_publish_once_they_hold() {
        let scales = [1.5f32, 2.0, 1.25, 1.75, 2.0, 1.5, 1.25, 1.75];
        let gen0 = ES_GENERATION.load(Ordering::Acquire);
        for _ in 0..STABLE_FRAMES {
            publish_stereo(&scales);
            assert_eq!(ES_GENERATION.load(Ordering::Acquire), gen0, "not before it held");
        }
        publish_stereo(&scales);
        let gen1 = ES_GENERATION.load(Ordering::Acquire);
        assert_ne!(gen1, gen0);
        let published = lock(&ES_PUBLISH).published;
        for (i, &s) in scales.iter().enumerate() {
            assert_eq!(published[i], (1.0f32 + s / 8.0).to_bits());
            assert!(dxil_patch::placeholder_value(f32::from_bits(published[i])));
        }
        // the same ellipses again: no new generation (no new twins)
        for _ in 0..2 * STABLE_FRAMES {
            publish_stereo(&scales);
        }
        assert_eq!(ES_GENERATION.load(Ordering::Acquire), gen1);
        // out of range scales: NaN/negative become 0 (skip nothing), huge positive scales clamp to 7.99 (wider than requested)
        assert_eq!(placeholder(f32::NAN), placeholder(0.0));
        assert_eq!(placeholder(-1.0), placeholder(0.0));
        assert_eq!(placeholder(f32::INFINITY), placeholder(0.0));
        assert_eq!(placeholder(100.0), placeholder(7.99));
        assert!(dxil_patch::placeholder_value(f32::from_bits(placeholder(0.0))));
        assert!(dxil_patch::placeholder_value(f32::from_bits(placeholder(7.99))));
    }

    #[test]
    fn es_twins_belong_to_their_groups() {
        for (folder, group) in ES_FOLDERS {
            assert_eq!(format!("{}_es", FOLDERS[group].0), folder);
            assert!(!is_alternate(group) && !stereo_only(group));
        }
        assert_eq!(
            ALT_FOV_FOLDERS,
            [
                ("stereo_light_merge_fov", LIGHT_MERGE),
                ("asym_ssr_es_fov", ASYM_SSR),
                ("asym_ao_es_fov", ASYM_AO),
            ]
        );
        assert_eq!(FOLDERS[ASYM_SSR].0, "asym_ssr");
        assert_eq!(FOLDERS[ASYM_AO].0, "asym_ao");
    }
}
/// Groups 10 and 12..=14 only make sense under engine stereo. Group 11 (`stereo_particle_lighting`)
/// also carries eye-facing mode-0 DPL geometry (matching `asym_particles`) and the near-plane
/// clamp fix in `SDPLComputeLighting`, both of which apply outside engine stereo too; its stereo
/// Hi-Z branch only runs when the engine's stereo flag (`b0[32].x`) is set.
fn stereo_only(group: usize) -> bool {
    matches!(group, 10 | 12..=14)
}

// ---- the library

struct Patch {
    key: u64,
    container: Vec<u8>,
    offsets: [u32; 4],
    fixed: bool,
    group: usize,
    fallback: Vec<u8>,
    fallback_group: Option<usize>,
    alternate: Vec<u8>,
    alternate_group: Option<usize>,
    /// The set the alternate came from.
    alternate_folder: &'static str,
    /// Optional foveated variant of the alternate (`stereo_light_merge_fov\` or `asym_ssr_es_fov\`), bound only when
    /// that pass's foveation switch is non-zero so mode 0 pays zero foveation ALU/VGPR cost.
    alternate_fov: Vec<u8>,
    /// The set `alternate_fov` came from.
    alternate_fov_folder: &'static str,
    /// Side-by-side hidden-area patches of the fixed twin (ES_ON_FIXED), alternate (ES_ON_ALTERNATE),
    /// and foveated alternate (ES_ON_ALTERNATE_FOV).
    es_ham: [Option<EsHam>; 3],
}
/// A side-by-side hidden-area patch: the twin it was built on, each eye's ellipse in eight placeholders.
struct EsHam {
    container: Vec<u8>,
    offsets: [u32; 8],
}
const ES_ON_FIXED: usize = 0;
const ES_ON_ALTERNATE: usize = 1;
const ES_ON_ALTERNATE_FOV: usize = 2;
const ES_HAM_FOLDER: &str = "hidden_area_es";
impl Patch {
    fn new(container: Vec<u8>) -> Self {
        Patch {
            key: 0,
            container,
            offsets: [0; 4],
            fixed: false,
            group: 0,
            fallback: Vec::new(),
            fallback_group: None,
            alternate: Vec::new(),
            alternate_group: None,
            alternate_folder: "",
            alternate_fov: Vec::new(),
            alternate_fov_folder: "",
            es_ham: [None, None, None],
        }
    }
    fn has_es_ham(&self) -> bool {
        self.es_ham.iter().any(Option::is_some)
    }
}

/// FNV-1a, 64 bit.
fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(1469598103934665603u64, |h, &b| (h ^ b as u64).wrapping_mul(1099511628211))
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
/// wcstoull(name, nullptr, 16): leading blanks, a sign, an optional 0x, then hex digits up to the first other
/// character; 0 without digits, the maximum on overflow, a minus negating.
fn hex_key(name: &str) -> u64 {
    let s = name.trim_start();
    let (negative, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let b = s.as_bytes();
    let s = if b.len() > 2 && b[0] == b'0' && (b[1] | 0x20) == b'x' && b[2].is_ascii_hexdigit() {
        &s[2..]
    } else {
        s
    };
    let (mut value, mut overflow, mut any) = (0u64, false, false);
    for d in s.chars().map_while(|c| c.to_digit(16)) {
        any = true;
        match value.checked_mul(16).and_then(|v| v.checked_add(d as u64)) {
            Some(v) => value = v,
            None => overflow = true,
        }
    }
    match (any, overflow) {
        (false, _) => 0,
        (_, true) => u64::MAX,
        _ if negative => value.wrapping_neg(),
        _ => value,
    }
}
/// The `*.dxil` files of a folder, in the order the file system lists them, with their bytes.
fn dxil_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("dxil")))
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).ok()?)))
        .collect()
}
/// A signed container whose hash matches.
fn signed(container: &[u8]) -> bool {
    dxil_patch::container_hash(container)[..] == container[4..20]
}

fn library() -> &'static FastMap<u64, Patch> {
    static LIBRARY: OnceLock<FastMap<u64, Patch>> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let c = counters();
        let root = paths::dir(Folder::Shaders);
        let mut l: FastMap<u64, Patch> = cvr_host::fast::fast_map();
        for (name, mut bytes) in dxil_files(&root.join("hidden_area")) {
            let Some((size, found)) = dxil_patch::ham_trailer(&bytes, dxil_patch::HAM1, 4) else { continue };
            let offsets = core::array::from_fn(|i| found[i]);
            bytes.truncate(size);
            if !signed(&bytes) {
                continue;
            }
            l.entry(hex_key(&name)).or_insert(Patch { offsets, ..Patch::new(bytes) });
        }
        a32(c.ham_loaded).store(l.len() as u32, Ordering::Relaxed);
        // Fixed patches: a signed container, nothing appended. The alternate group goes last: it attaches to the fixed
        // twin already loaded for its shader.
        for (group, (folder, _)) in FOLDERS.iter().enumerate() {
            let alternate = is_alternate(group);
            let mut count = 0u32;
            for (name, bytes) in dxil_files(&root.join(folder)) {
                if bytes.len() < 32 || &bytes[..4] != b"DXBC" || word(&bytes, 24) as usize != bytes.len() || !signed(&bytes) {
                    continue;
                }
                let key = hex_key(&name);
                if let Some(p) = l.get_mut(&key) {
                    if alternate && p.fixed && p.alternate.is_empty() {
                        p.alternate = bytes;
                        p.alternate_group = Some(group);
                        p.alternate_folder = folder;
                        count += 1;
                    } else if !alternate && !p.fixed && p.fallback.is_empty() {
                        p.fallback = bytes;
                        p.fallback_group = Some(group);
                        count += 1;
                    }
                    continue;
                }
                l.insert(
                    key,
                    Patch {
                        key,
                        fixed: true,
                        group,
                        ..Patch::new(bytes)
                    },
                );
                count += 1;
            }
            a32(c.groups[group].loaded).store(count, Ordering::Relaxed);
        }
        // An ES twin attaches to its own group's fixed twin (or a hidden-area entry's fallback for that group).
        for (folder, group) in ES_FOLDERS {
            for (name, bytes) in dxil_files(&root.join(folder)) {
                if bytes.len() < 32 || &bytes[..4] != b"DXBC" || word(&bytes, 24) as usize != bytes.len() || !signed(&bytes) {
                    continue;
                }
                if let Some(p) = l.get_mut(&hex_key(&name)).filter(|p| {
                    p.alternate.is_empty() && ((p.fixed && p.group == group) || (!p.fixed && p.fallback_group == Some(group)))
                }) {
                    p.alternate = bytes;
                    p.alternate_group = Some(group);
                    p.alternate_folder = folder;
                }
            }
        }
        // Optional foveated variants of alternates (`stereo_light_merge_fov\`, `asym_ssr_es_fov\`), attached alongside the clean alternate.
        for (folder, group) in ALT_FOV_FOLDERS {
            for (name, bytes) in dxil_files(&root.join(folder)) {
                if bytes.len() < 32 || &bytes[..4] != b"DXBC" || word(&bytes, 24) as usize != bytes.len() || !signed(&bytes) {
                    continue;
                }
                if let Some(p) = l.get_mut(&hex_key(&name)).filter(|p| p.alternate_group == Some(group) && p.alternate_fov.is_empty()) {
                    p.alternate_fov = bytes;
                    p.alternate_fov_folder = folder;
                }
            }
        }
        // Side-by-side hidden-area patches, each kept only beside the twin it was built on.
        let mut es = 0u32;
        let sets = FOLDERS
            .iter()
            .map(|f| f.0)
            .chain(ES_FOLDERS.iter().map(|f| f.0))
            .chain(ALT_FOV_FOLDERS.iter().map(|f| f.0));
        for set in sets {
            for (name, mut bytes) in dxil_files(&root.join(ES_HAM_FOLDER).join(set)) {
                let Some((size, found)) = dxil_patch::ham_trailer(&bytes, dxil_patch::HAM2, 8) else { continue };
                bytes.truncate(size);
                let Some(p) = l.get_mut(&hex_key(&name)).filter(|p| p.fixed || p.fallback_group.is_some()) else { continue };
                let base_group = if p.fixed { Some(p.group) } else { p.fallback_group };
                let on = if base_group.is_some_and(|g| FOLDERS[g].0 == set) {
                    ES_ON_FIXED
                } else if !p.alternate.is_empty() && p.alternate_folder == set {
                    ES_ON_ALTERNATE
                } else if !p.alternate_fov.is_empty() && p.alternate_fov_folder == set {
                    ES_ON_ALTERNATE_FOV
                } else {
                    continue;
                };
                if p.es_ham[on].is_none() && signed(&bytes) {
                    p.es_ham[on] = Some(EsHam { container: bytes, offsets: core::array::from_fn(|i| found[i]) });
                    es += 1;
                }
            }
        }
        a32(c.ham_loaded).fetch_add(es, Ordering::Relaxed);
        l
    })
}
fn patch_for(code: &[u8]) -> Option<&'static Patch> {
    if code.is_empty() {
        return None;
    }
    let library = library();
    if library.is_empty() {
        return None;
    }
    library.get(&fnv(code))
}

// ---- the ellipse each view publishes

/// Placeholder values for one view: 1 + scale/8, so every value stays in [1, 2). Compared bit for bit.
type Params = [u32; 4];
/// A view's ellipse is published only after it held for this many frames, so dragging the slider does not build a
/// twin per intermediate value.
const STABLE_FRAMES: u32 = 30;
struct PublishState {
    pending: [Params; 2],
    published: [Params; 2],
    stable: [u32; 2],
}
static PUBLISH: Mutex<PublishState> = Mutex::new(PublishState {
    pending: [[0; 4]; 2],
    published: [[0; 4]; 2],
    stable: [0; 2],
});
static PUBLISHED_GENERATION: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static GENERATIONS: AtomicU64 = AtomicU64::new(0);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Publish: view `side`'s visible ellipse (a*x*x + b*y*y <= 1 in NDC, y down; x<0, x>=0, y<0, y>=0).
pub fn publish(side: i32, scales: &[f32; 4]) {
    if !(0..=1).contains(&side) {
        return;
    }
    let side = side as usize;
    let params: Params = core::array::from_fn(|i| placeholder(scales[i]));
    let mut p = lock(&PUBLISH);
    if params != p.pending[side] {
        p.pending[side] = params;
        p.stable[side] = 0;
        return;
    }
    p.stable[side] = p.stable[side].wrapping_add(1);
    if p.stable[side] < STABLE_FRAMES || (PUBLISHED_GENERATION[side].load(Ordering::Relaxed) != 0 && p.published[side] == params) {
        return;
    }
    p.published[side] = params;
    PUBLISHED_GENERATION[side].store(GENERATIONS.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Release);
}
/// A scale as its placeholder value 1 + scale/8, in [1, 2); non-finite or negative scales become 0 (skips nothing),
/// and large positive scales clamp to 7.99 (wider ellipse than requested, still safe).
fn placeholder(scale: f32) -> u32 {
    let s = if scale.is_finite() && scale >= 0.0 {
        scale.min(7.99)
    } else {
        0.0
    };
    (1.0f32 + s / 8.0).to_bits()
}

/// Engine stereo: both eyes' ellipses side by side (left eye's four scales, then the right's).
type EsParams = [u32; 8];
struct EsPublishState {
    pending: EsParams,
    published: EsParams,
    stable: u32,
}
static ES_PUBLISH: Mutex<EsPublishState> = Mutex::new(EsPublishState { pending: [0; 8], published: [0; 8], stable: 0 });
static ES_GENERATION: AtomicU64 = AtomicU64::new(0);

/// PublishStereo: each eye's visible ellipse in its own half's NDC (y down), the left eye first; held for
/// STABLE_FRAMES like a view's.
pub fn publish_stereo(scales: &[f32; 8]) {
    let params: EsParams = core::array::from_fn(|i| placeholder(scales[i]));
    let mut p = lock(&ES_PUBLISH);
    if params != p.pending {
        p.pending = params;
        p.stable = 0;
        return;
    }
    p.stable = p.stable.wrapping_add(1);
    if p.stable < STABLE_FRAMES || (ES_GENERATION.load(Ordering::Relaxed) != 0 && p.published == params) {
        return;
    }
    p.published = params;
    ES_GENERATION.store(GENERATIONS.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Release);
}

// ---- the creator a registration carries

/// The engine's pipeline description rebuilt around other bytecode (C++: a std::function the header boxes); the
/// answer is a new pipeline (one reference) or null.
pub struct Creator {
    ctx: *mut c_void,
    call: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}
// SAFETY: the C++ callable is used under the entry's mutex only, and freed once.
unsafe impl Send for Creator {}
impl Creator {
    /// A creator from its parts (the same contract as cvr_shader_patches_register's).
    ///
    /// # Safety
    /// `call` and `free` are valid for `ctx`; the creator owns `ctx` and frees it once, when dropped.
    pub(crate) unsafe fn from_raw(ctx: *mut c_void, call: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> *mut c_void, free: unsafe extern "C" fn(*mut c_void)) -> Creator {
        Creator { ctx, call, free }
    }
    fn create(&self, code: &[u8]) -> *mut c_void {
        // SAFETY: the C++ callable with bytes that outlive the call.
        unsafe { (self.call)(self.ctx, code.as_ptr(), code.len()) }
    }
}
impl Drop for Creator {
    fn drop(&mut self) {
        // SAFETY: the callable is freed once, here.
        unsafe { (self.free)(self.ctx) }
    }
}

// ---- a pipeline's twins: a COM object owned by the pipeline (private data)

const MAX_TWINS_PER_PIPELINE: usize = 16;
const ENTRY_KEY: GUID = GUID::from_values(0x9b9c51a9, 0x78bd, 0x4dc7, [0x9f, 0xf5, 0x58, 0x54, 0x62, 0x32, 0x31, 0x7c]);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

struct Inner {
    /// Twins built per ellipse (null: creation failed).
    built: Vec<(Params, *mut c_void)>,
    /// Side-by-side twins built per pair of ellipses, by the twin they replace.
    built_es: Vec<(usize, EsParams, *mut c_void)>,
    create: Option<Creator>,
}
#[repr(C)]
struct Entry {
    vtbl: *const IUnknown_Vtbl,
    refs: AtomicU32,
    original: usize,
    patch: &'static Patch,
    inner: Mutex<Inner>,
    generation: [AtomicU64; 2],
    twin: [AtomicPtr<c_void>; 2],
    fixed_done: AtomicU32,
    fixed_twin: AtomicPtr<c_void>,
    alternate_done: AtomicU32,
    alternate_twin: AtomicPtr<c_void>,
    alternate_fov_done: AtomicU32,
    alternate_fov_twin: AtomicPtr<c_void>,
    /// Per ES_ON_*: the stereo generation the side-by-side twin is for, the twin, and the generation last queued.
    es_generation: [AtomicU64; 3],
    es_twin: [AtomicPtr<c_void>; 3],
    es_queued: [AtomicU64; 3],
}
// SAFETY: the raw twins are owned references to free-threaded pipelines; the rest is atomics and a mutex.
unsafe impl Sync for Entry {}
unsafe impl Send for Entry {}

// ---- lock-free hot-path caches for bind() (avoids COM GetPrivateData on every SetPipelineState)

const BLOOM_WORDS: usize = 1024; // 8 KB (65,536 bits): ~0.06% false-positive rate at 830 registered pipelines.
static REGISTERED_BLOOM: [AtomicU64; BLOOM_WORDS] = [const { AtomicU64::new(0) }; BLOOM_WORDS];

#[inline]
fn hash_addr(addr: usize) -> (u64, u64) {
    let mut x = addr as u64;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    let y = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    (x, y ^ (y >> 33))
}
#[inline]
fn bloom_insert(addr: usize) {
    let (h1, h2) = hash_addr(addr);
    let b1 = (h1 as usize) & (BLOOM_WORDS * 64 - 1);
    let b2 = (h2 as usize) & (BLOOM_WORDS * 64 - 1);
    REGISTERED_BLOOM[b1 >> 6].fetch_or(1u64 << (b1 & 63), Ordering::Release);
    REGISTERED_BLOOM[b2 >> 6].fetch_or(1u64 << (b2 & 63), Ordering::Release);
}
#[inline]
fn bloom_may_contain(addr: usize) -> bool {
    let (h1, h2) = hash_addr(addr);
    let b1 = (h1 as usize) & (BLOOM_WORDS * 64 - 1);
    let b2 = (h2 as usize) & (BLOOM_WORDS * 64 - 1);
    (REGISTERED_BLOOM[b1 >> 6].load(Ordering::Acquire) & (1u64 << (b1 & 63))) != 0
        && (REGISTERED_BLOOM[b2 >> 6].load(Ordering::Acquire) & (1u64 << (b2 & 63))) != 0
}

const FAST_SLOTS: usize = 4096;
const FAST_PROBES: usize = 4;

struct FastSlot {
    seq: AtomicU32, // even = stable, odd = writer active
    pso: AtomicUsize,
    twin: AtomicPtr<c_void>,
    group: AtomicU8,
}
impl FastSlot {
    const fn empty() -> Self {
        Self {
            seq: AtomicU32::new(0),
            pso: AtomicUsize::new(0),
            twin: AtomicPtr::new(core::ptr::null_mut()),
            group: AtomicU8::new(0),
        }
    }
}

struct FastFixedTable {
    slots: [FastSlot; FAST_SLOTS],
    write_lock: Mutex<()>,
}
impl FastFixedTable {
    const fn new() -> Self {
        Self {
            slots: [const { FastSlot::empty() }; FAST_SLOTS],
            write_lock: Mutex::new(()),
        }
    }
    /// Wait-free read of a cached `(twin, group)` for `addr`, or `None` on miss/contention.
    #[inline]
    fn get(&self, addr: usize) -> Option<(*mut c_void, usize)> {
        if addr == 0 {
            return None;
        }
        let (h1, _) = hash_addr(addr);
        let base = (h1 as usize) & (FAST_SLOTS - 1);
        for probe in 0..FAST_PROBES {
            let slot = &self.slots[(base + probe) & (FAST_SLOTS - 1)];
            let s0 = slot.seq.load(Ordering::Acquire);
            if (s0 & 1) != 0 {
                continue;
            }
            let pso = slot.pso.load(Ordering::Relaxed);
            if pso != addr {
                continue;
            }
            let twin = slot.twin.load(Ordering::Relaxed);
            let group = slot.group.load(Ordering::Relaxed) as usize;
            std::sync::atomic::fence(Ordering::Acquire);
            if slot.seq.load(Ordering::Relaxed) == s0 && !twin.is_null() {
                return Some((twin, group));
            }
        }
        None
    }
    fn insert(&self, addr: usize, twin: *mut c_void, group: usize) {
        if addr == 0 || twin.is_null() || group > u8::MAX as usize {
            return;
        }
        let _guard = lock(&self.write_lock);
        let (h1, _) = hash_addr(addr);
        let base = (h1 as usize) & (FAST_SLOTS - 1);
        let mut free_idx = None;
        for probe in 0..FAST_PROBES {
            let idx = (base + probe) & (FAST_SLOTS - 1);
            let cur = self.slots[idx].pso.load(Ordering::Relaxed);
            if cur == addr {
                free_idx = Some(idx);
                break;
            }
            if cur == 0 && free_idx.is_none() {
                free_idx = Some(idx);
            }
        }
        let Some(idx) = free_idx else { return };
        let slot = &self.slots[idx];
        let s = slot.seq.load(Ordering::Relaxed);
        slot.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        slot.pso.store(addr, Ordering::Relaxed);
        slot.twin.store(twin, Ordering::Relaxed);
        slot.group.store(group as u8, Ordering::Relaxed);
        slot.seq.store(s.wrapping_add(2), Ordering::Release);
    }
    fn remove(&self, addr: usize) {
        if addr == 0 {
            return;
        }
        let (h1, _) = hash_addr(addr);
        let base = (h1 as usize) & (FAST_SLOTS - 1);
        // Fast check without taking the write lock (the common case for unpatched pipeline_created calls).
        let mut present = false;
        for probe in 0..FAST_PROBES {
            if self.slots[(base + probe) & (FAST_SLOTS - 1)].pso.load(Ordering::Acquire) == addr {
                present = true;
                break;
            }
        }
        if !present {
            return;
        }
        let _guard = lock(&self.write_lock);
        for probe in 0..FAST_PROBES {
            let slot = &self.slots[(base + probe) & (FAST_SLOTS - 1)];
            if slot.pso.load(Ordering::Relaxed) == addr {
                let s = slot.seq.load(Ordering::Relaxed);
                slot.seq.store(s.wrapping_add(1), Ordering::Relaxed);
                std::sync::atomic::fence(Ordering::Release);
                slot.pso.store(0, Ordering::Relaxed);
                slot.twin.store(core::ptr::null_mut(), Ordering::Relaxed);
                slot.seq.store(s.wrapping_add(2), Ordering::Release);
            }
        }
    }
}

static FAST_FIXED: FastFixedTable = FastFixedTable::new();

/// Clears any stale cached twin for `pso` (called on every hooked PSO creation path before returning the PSO).
pub fn invalidate_address(pso: *mut c_void) {
    if !pso.is_null() {
        let addr = pso as usize;
        FAST_FIXED.remove(addr);
        let _ = DPL_CLEAR_PSO.compare_exchange(addr, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// Releases one owned pipeline reference.
fn release(pipeline: *mut c_void) {
    if !pipeline.is_null() {
        // SAFETY: a reference this entry owns, released once.
        drop(unsafe { ID3D12PipelineState::from_raw(pipeline) });
    }
}
impl Drop for Entry {
    fn drop(&mut self) {
        FAST_FIXED.remove(self.original);
        let _ = DPL_CLEAR_PSO.compare_exchange(self.original, 0, Ordering::Relaxed, Ordering::Relaxed);
        let inner = self.inner.get_mut().unwrap_or_else(|p| p.into_inner());
        for &(_, twin) in &inner.built {
            release(twin);
        }
        for &(_, _, twin) in &inner.built_es {
            release(twin);
        }
        release(*self.fixed_twin.get_mut());
        release(*self.alternate_twin.get_mut());
        release(*self.alternate_fov_twin.get_mut());
    }
}
unsafe extern "system" fn entry_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return windows::Win32::Foundation::E_POINTER;
    }
    // SAFETY: the caller's out-pointer and IID; `this` is a live Entry.
    unsafe {
        *out = core::ptr::null_mut();
        if iid.is_null() || *iid != IID_IUNKNOWN {
            return windows::Win32::Foundation::E_NOINTERFACE;
        }
        *out = this;
        entry_add_ref(this);
    }
    HRESULT(0)
}
unsafe extern "system" fn entry_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live Entry.
    unsafe { (*(this as *const Entry)).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}
unsafe extern "system" fn entry_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` is a live Entry; the last release frees it (it came from Box::into_raw).
    unsafe {
        let n = (*(this as *const Entry)).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            drop(Box::from_raw(this as *mut Entry));
        }
        n
    }
}
static ENTRY_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: entry_query,
    AddRef: entry_add_ref,
    Release: entry_release,
};

/// One counted reference to an Entry.
struct EntryRef(*mut Entry);
impl EntryRef {
    fn new(original: usize, patch: &'static Patch, create: Creator) -> Self {
        EntryRef(Box::into_raw(Box::new(Entry {
            vtbl: &ENTRY_VTBL,
            refs: AtomicU32::new(1),
            original,
            patch,
            inner: Mutex::new(Inner {
                built: Vec::new(),
                built_es: Vec::new(),
                create: Some(create),
            }),
            generation: [AtomicU64::new(0), AtomicU64::new(0)],
            twin: [AtomicPtr::new(core::ptr::null_mut()), AtomicPtr::new(core::ptr::null_mut())],
            fixed_done: AtomicU32::new(0),
            fixed_twin: AtomicPtr::new(core::ptr::null_mut()),
            alternate_done: AtomicU32::new(0),
            alternate_twin: AtomicPtr::new(core::ptr::null_mut()),
            alternate_fov_done: AtomicU32::new(0),
            alternate_fov_twin: AtomicPtr::new(core::ptr::null_mut()),
            es_generation: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            es_twin: [AtomicPtr::new(core::ptr::null_mut()), AtomicPtr::new(core::ptr::null_mut()), AtomicPtr::new(core::ptr::null_mut())],
            es_queued: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
        })))
    }
}
impl Entry {
    /// One more counted reference to this live entry.
    fn new_ref(&self) -> EntryRef {
        let raw = self as *const Entry as *mut Entry;
        // SAFETY: the entry is alive (the caller borrows it); the new reference keeps it so.
        unsafe { entry_add_ref(raw.cast()) };
        EntryRef(raw)
    }
}
impl core::ops::Deref for EntryRef {
    type Target = Entry;
    fn deref(&self) -> &Entry {
        // SAFETY: a counted reference keeps the entry alive.
        unsafe { &*self.0 }
    }
}
impl Drop for EntryRef {
    fn drop(&mut self) {
        // SAFETY: the reference this wrapper counts.
        unsafe { entry_release(self.0 as *mut c_void) };
    }
}

/// The entry a pipeline owns, if any. Only private data identifies the object's lifetime: an address can be reused by
/// an unrelated pipeline, including one created outside the device hooks. GetPrivateData adds a reference.
fn find(pso: &ID3D12PipelineState) -> Option<EntryRef> {
    let mut size = core::mem::size_of::<*mut Entry>() as u32;
    let mut entry: *mut Entry = core::ptr::null_mut();
    // SAFETY: the live pipeline and an out-pointer of the announced size.
    let ok = unsafe { pso.GetPrivateData(&ENTRY_KEY, &mut size, Some(&mut entry as *mut *mut Entry as *mut c_void)) }.is_ok();
    (ok && size as usize == core::mem::size_of::<*mut Entry>() && !entry.is_null()).then(|| EntryRef(entry))
}

static REGISTRATION: Mutex<()> = Mutex::new(());
static REGISTERED: AtomicU32 = AtomicU32::new(0);

/// A twin of the hidden-area patch for one ellipse, built once per ellipse (at most 16 per pipeline).
fn build(e: &Entry, inner: &mut Inner, params: Params) -> *mut c_void {
    if let Some(&(_, twin)) = inner.built.iter().find(|(p, _)| *p == params) {
        return twin;
    }
    if inner.built.len() >= MAX_TWINS_PER_PIPELINE {
        return core::ptr::null_mut();
    }
    let mut bytes = e.patch.container.clone();
    let ok = (0..4).all(|i| dxil_patch::write_float(&mut bytes, e.patch.offsets[i] as usize, f32::from_bits(params[i])));
    let twin = match (&inner.create, ok && dxil_patch::sign(&mut bytes)) {
        (Some(create), true) => create.create(&bytes),
        _ => core::ptr::null_mut(),
    };
    inner.built.push((params, twin));
    let c = counters();
    a32(if twin.is_null() { c.ham_failed } else { c.ham_built }).fetch_add(1, Ordering::Relaxed);
    twin
}
thread_local! {
    /// The HRESULT of the twin creation this thread just ran (set by pso_twins::twin_made).
    static TWIN_HR: core::cell::Cell<Option<i32>> = const { core::cell::Cell::new(None) };
}
pub(crate) fn note_twin_hr(hr: HRESULT) {
    TWIN_HR.set(Some(hr.0));
}
/// Counts a group's twin as built or failed; a group's first failure is logged with its HRESULT.
fn count_twin(group: usize, twin: *mut c_void) {
    let g = &counters().groups[group];
    let first = a32(if twin.is_null() { g.failed } else { g.built }).fetch_add(1, Ordering::Relaxed) == 0;
    if twin.is_null() && first {
        let hr = TWIN_HR.get().map_or("unknown".to_string(), |h| format!("0x{:08X}", h as u32));
        cvr_host::log!("[shader-twins] group {} twin PSO creation failed hr={} -- original pipeline kept\n", FOLDERS[group].0, hr);
    }
}
/// The one twin of a fixed patch (or a hidden-area patch's fallback), created once. Its creation is queued to a twin
/// worker when the original pipeline is created (register); a bind before the worker is done waits for it under the
/// entry's lock, or makes the twin itself if the worker has not started it. Under engine stereo the original pipeline
/// is never bound in its place (binding the originals while their twins compiled removed the device at the loading
/// screen).
fn fixed_twin(e: &Entry, container: &[u8], group: usize) -> *mut c_void {
    let twin = e.fixed_twin.load(Ordering::Acquire);
    if !twin.is_null() || e.fixed_done.load(Ordering::Acquire) != 0 {
        return twin;
    }
    let inner = lock(&e.inner);
    if e.fixed_done.load(Ordering::Relaxed) != 0 {
        return e.fixed_twin.load(Ordering::Acquire);
    }
    TWIN_HR.set(None);
    let twin = inner.create.as_ref().map_or(core::ptr::null_mut(), |c| c.create(container));
    count_twin(group, twin);
    if group == STEREO_RT && !twin.is_null() {
        note_stereo_rt_compute_built(e.patch.key);
    }
    e.fixed_twin.store(twin, Ordering::Release);
    e.fixed_done.store(1, Ordering::Release);
    twin
}
/// The alternate twin (groups 16 and 17, the ES twins), created once: queued to a twin worker with the original pipeline while its
/// switch is on (register), else made at its first bind (a bind before the worker is done waits for it).
fn create_alternate(e: &Entry) -> *mut c_void {
    let twin = e.alternate_twin.load(Ordering::Acquire);
    if !twin.is_null() || e.alternate_done.load(Ordering::Acquire) != 0 {
        return twin;
    }
    let Some(group) = e.patch.alternate_group else { return core::ptr::null_mut() };
    let inner = lock(&e.inner);
    if e.alternate_done.load(Ordering::Relaxed) == 0 {
        if let Some(create) = inner.create.as_ref() {
            TWIN_HR.set(None);
            let twin = create.create(&e.patch.alternate);
            count_twin(group, twin);
            e.alternate_twin.store(twin, Ordering::Release);
        }
    }
    e.alternate_done.store(1, Ordering::Release);
    e.alternate_twin.load(Ordering::Acquire)
}
/// The foveated alternate twin (`stereo_light_merge_fov` or `asym_ssr_es_fov`), created lazily on first foveated bind
/// (or queued at registration when that pass's foveation mode is already enabled).
fn create_alternate_fov(e: &Entry) -> *mut c_void {
    let twin = e.alternate_fov_twin.load(Ordering::Acquire);
    if !twin.is_null() || e.alternate_fov_done.load(Ordering::Acquire) != 0 {
        return twin;
    }
    let Some(group) = e.patch.alternate_group else { return core::ptr::null_mut() };
    if e.patch.alternate_fov.is_empty() {
        e.alternate_fov_done.store(1, Ordering::Release);
        return core::ptr::null_mut();
    }
    let inner = lock(&e.inner);
    if e.alternate_fov_done.load(Ordering::Relaxed) == 0 {
        if let Some(create) = inner.create.as_ref() {
            TWIN_HR.set(None);
            let twin = create.create(&e.patch.alternate_fov);
            count_twin(group, twin);
            e.alternate_fov_twin.store(twin, Ordering::Release);
        }
    }
    e.alternate_fov_done.store(1, Ordering::Release);
    e.alternate_fov_twin.load(Ordering::Acquire)
}
/// One twin for every view: the shader reads the view's own shift.
fn bind_fixed(e: &Entry, container: &[u8], group: usize, pso: *mut c_void) -> *mut c_void {
    if !group_enabled(group) || (stereo_only(group) && !engine_stereo()) || skip_fixed_under_es(group, e.patch.key) {
        return pso;
    }
    let twin = fixed_twin(e, container, group);
    if twin.is_null() {
        return pso;
    }
    if group == DPL_GROUP && e.patch.key == DPL_CLEAR_KEY {
        DPL_CLEAR_PSO.store(pso as usize, Ordering::Relaxed);
        LAST_BIND_DPL_CLEAR.set(true);
    }
    // (the fast path would hide a side-by-side hidden-area twin or an ES-skipped fixed twin)
    if e.patch.fixed && e.patch.alternate_group.is_none() && !e.patch.has_es_ham() && !(group == ASYM_SSR && e.patch.key == SSR_FILL_KEY) {
        FAST_FIXED.insert(pso as usize, twin, group);
    }
    a64(counters().groups[group].binds).fetch_add(1, Ordering::Relaxed);
    twin
}
/// Returns `(twin, group, es_ham_slot)` when an alternate twin is wanted and built.
fn bind_alternate(e: &Entry) -> Option<(*mut c_void, usize, usize)> {
    let group = e.patch.alternate_group?;
    if !alternate_wanted(group) {
        return None;
    }
    let (twin, es_slot) = if alternate_fov_wanted(group) && !e.patch.alternate_fov.is_empty() {
        let fov_twin = create_alternate_fov(e);
        if !fov_twin.is_null() {
            (fov_twin, ES_ON_ALTERNATE_FOV)
        } else {
            (create_alternate(e), ES_ON_ALTERNATE)
        }
    } else {
        (create_alternate(e), ES_ON_ALTERNATE)
    };
    if twin.is_null() {
        return None;
    }
    a64(counters().groups[group].binds).fetch_add(1, Ordering::Relaxed);
    Some((twin, group, es_slot))
}
/// The side-by-side hidden-area twin in place of the twin `on` (ES_ON_*) about to be bound, for the published pair of
/// ellipses: made on a twin worker, the twin it replaces is bound until it is there.
fn bind_es_ham(e: &Entry, on: usize) -> Option<*mut c_void> {
    e.patch.es_ham[on].as_ref()?;
    let c = counters();
    if !engine_stereo() || a32(c.ham_patch).load(Ordering::Relaxed) == 0 || a32(c.hidden_area_enabled).load(Ordering::Relaxed) == 0 || menu_mode() != 0 {
        return None;
    }
    let generation = ES_GENERATION.load(Ordering::Acquire);
    if generation == 0 {
        return None;
    }
    if e.es_generation[on].load(Ordering::Acquire) != generation {
        if e.es_queued[on].swap(generation, Ordering::AcqRel) != generation {
            queue_twin(TwinJob::EsHam { entry: e.new_ref(), on });
        }
        return None;
    }
    let twin = e.es_twin[on].load(Ordering::Acquire);
    if twin.is_null() {
        return None;
    }
    a64(c.ham_binds).fetch_add(1, Ordering::Relaxed);
    Some(twin)
}
/// The side-by-side twin for the pair of ellipses published now (twin worker), at most 16 per pipeline and base.
fn make_es_ham(e: &Entry, on: usize) {
    let Some(ham) = e.patch.es_ham[on].as_ref() else { return };
    // Serialize against concurrent workers on the same entry before snapshotting ES_PUBLISH so an older generation
    // can never overwrite a newer one and livelock bind_es_ham.
    let mut inner = lock(&e.inner);
    let (params, generation) = {
        let p = lock(&ES_PUBLISH);
        (p.published, ES_GENERATION.load(Ordering::Acquire))
    };
    if generation == 0 || e.es_generation[on].load(Ordering::Acquire) >= generation {
        return;
    }
    let twin = if let Some(&(_, _, twin)) = inner.built_es.iter().find(|(o, p, _)| *o == on && *p == params) {
        twin
    } else if inner.built_es.iter().filter(|(o, _, _)| *o == on).count() >= MAX_TWINS_PER_PIPELINE {
        core::ptr::null_mut()
    } else {
        let mut bytes = ham.container.clone();
        let ok = dxil_patch::patch_placeholders(&mut bytes, &ham.offsets, &params.map(f32::from_bits));
        TWIN_HR.set(None);
        let twin = match (&inner.create, ok) {
            (Some(create), true) => create.create(&bytes),
            _ => core::ptr::null_mut(),
        };
        inner.built_es.push((on, params, twin));
        let c = counters();
        a32(if twin.is_null() { c.ham_failed } else { c.ham_built }).fetch_add(1, Ordering::Relaxed);
        twin
    };
    e.es_twin[on].store(twin, Ordering::Release);
    e.es_generation[on].store(generation, Ordering::Release);
}
fn fallback(e: Option<&Entry>, pso: *mut c_void) -> *mut c_void {
    let Some(e) = e else { return pso };
    if let Some((alternate, group, es_slot)) = bind_alternate(e) {
        if group == LIGHT_MERGE {
            LAST_BIND_LIGHT_MERGE.set(true);
        }
        return bind_es_ham(e, es_slot).unwrap_or(alternate);
    }
    if let Some(group) = e.patch.fallback_group.filter(|_| !e.patch.fallback.is_empty()) {
        let twin = bind_fixed(e, &e.patch.fallback, group, pso);
        if twin != pso {
            return bind_es_ham(e, ES_ON_FIXED).unwrap_or(twin);
        }
    }
    pso
}

// ---- the twin workers

/// A twin made ahead of its first bind, off the frame: the entry (one counted reference) and which of its twins. Made at
/// the first bind, inside the frame's render jobs, a twin's compile with a cold shader cache froze the frame 300-500 ms
/// while driving.
enum TwinJob {
    Fixed { entry: EntryRef, container: &'static [u8], group: usize, drop_description: bool },
    Alternate(EntryRef),
    AlternateFov(EntryRef),
    EsHam { entry: EntryRef, on: usize },
}
// SAFETY: an EntryRef counts a reference to an entry that is Send and Sync.
unsafe impl Send for TwinJob {}
static TWIN_JOBS: Mutex<VecDeque<TwinJob>> = Mutex::new(VecDeque::new());
static TWIN_WAKE: Condvar = Condvar::new();
static TWIN_WORKERS: OnceLock<()> = OnceLock::new();
/// Four workers below normal priority: drains Radeon's ~830 twins faster on cold cache while keeping engine jobs first.
const TWIN_WORKER_COUNT: usize = 4;

fn queue_twin(job: TwinJob) {
    TWIN_WORKERS.get_or_init(|| {
        for i in 0..TWIN_WORKER_COUNT {
            let _ = std::thread::Builder::new().name(format!("cvr shader twins {i}")).spawn(twin_worker);
        }
    });
    lock(&TWIN_JOBS).push_back(job);
    TWIN_WAKE.notify_one();
}
/// A job whose pipeline is gone: the job holds the entry's only reference (the pipeline's private data held another
/// until the pipeline was released; register's own is dropped before it returns), so no bind will ask for its twin
/// and its compile is skipped. A loading screen's short-lived pipelines no longer hold up the twins wanted next.
/// With two jobs on one entry neither is skipped (two references): a compile more, never one less.
fn orphaned(job: &TwinJob) -> bool {
    let entry = match job {
        TwinJob::Fixed { entry, .. } | TwinJob::Alternate(entry) | TwinJob::AlternateFov(entry) | TwinJob::EsHam { entry, .. } => entry,
    };
    entry.refs.load(Ordering::Acquire) == 1
}
fn twin_worker() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: this thread's own priority.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    loop {
        let job = {
            let mut jobs = lock(&TWIN_JOBS);
            loop {
                if let Some(job) = jobs.pop_front() {
                    break job;
                }
                jobs = TWIN_WAKE.wait(jobs).unwrap_or_else(|p| p.into_inner());
            }
        };
        if orphaned(&job) {
            continue; // dropping the job frees the entry and its description
        }
        match job {
            TwinJob::Fixed { entry, container, group, drop_description } => {
                fixed_twin(&entry, container, group);
                // (an alternate still to be made needs the description)
                if drop_description
                    && !entry.patch.has_es_ham()
                    && (entry.patch.alternate_group.is_none() || entry.alternate_done.load(Ordering::Acquire) != 0)
                    && (entry.patch.alternate_fov.is_empty() || entry.alternate_fov_done.load(Ordering::Acquire) != 0)
                {
                    lock(&entry.inner).create = None; // done for good: drop the owned description
                }
            }
            TwinJob::Alternate(entry) => {
                create_alternate(&entry);
            }
            TwinJob::AlternateFov(entry) => {
                create_alternate_fov(&entry);
            }
            TwinJob::EsHam { entry, on } => make_es_ham(&entry, on),
        }
    }
}

// ---- the calls the device hooks make

pub fn has_patch(code: &[u8]) -> bool {
    patch_for(code).is_some()
}
/// A shader's patch, as the device hooks look it up: one FNV-1a pass over the stage's bytes serves both the question
/// (has_patch) and the registration (register_patch), where has_patch then register hashed the stage twice.
#[derive(Clone, Copy)]
pub(crate) struct PatchRef(&'static Patch);
pub(crate) fn patch_of(code: &[u8]) -> Option<PatchRef> {
    patch_for(code).map(PatchRef)
}
/// Foveated NRD ReLAX compute shader hashes (`RayTracingFilterOutput`, Patch 2.51).
const RT_FILTER_COMPUTE_HASHES: [u64; 4] = [
    0x7fec_4fb5_202d_ad49,
    0x968c_d949_979b_d459,
    0x7344_229b_9c3a_5606,
    0x52f4_0e2d_2f20_236d,
];
/// Foveated RT/PT compute shader hashes consuming `cb6[207]` (`FilterRayTracedLocalShadow` Pass 1 & 2 + RTXDI Spatial CS, Patch 2.51).
const RT_TRACE_COMPUTE_HASHES: [u64; 3] = [
    0x3ed0_bd4a_1957_e0cc,
    0x652d_b2d6_6186_50db,
    0xdaaa_3029_0bfe_1178,
];
/// Stereo-only `stereo_rt` DXR libraries that do NOT consume `cb6[207]` (4 world-space SHARC=UPDATE libs + ReFRACT transparent raygen).
///
/// Invariant: every other DXR library deployed in `shaders/stereo_rt/` (5 RT trace including local shadows,
/// 30 PT `rgs_reference_main`, 9 RTXDI `rgs_shadow_main`) is built with the 3328 B `gCommonConstants` (`cb6[207]` `"FRT\0"`) extension. Any
/// newly added stereo-only DXR library must be added here so `STEREO_RT_TRACE_BUILT` stays exact.
const STEREO_ONLY_RT_LIBRARY_HASHES: [u64; 5] = [
    0x1550_70ef_b90d_d9ba,
    0x5681_4746_85e0_e034,
    0x960d_6dde_d46f_b78f,
    0xb590_d15d_d336_d2ca,
    0x16a3_f056_d8ec_9845,
];

static STEREO_RT_FILTER_BUILT: AtomicBool = AtomicBool::new(false);
static STEREO_RT_TRACE_BUILT: AtomicBool = AtomicBool::new(false);
thread_local! {
    /// Marks whether the current `CreateStateObject` call matched a foveated RT/PT DXR library.
    static PENDING_RT_TRACE_LIB: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

fn note_stereo_rt_compute_built(key: u64) {
    if RT_FILTER_COMPUTE_HASHES.contains(&key) {
        STEREO_RT_FILTER_BUILT.store(true, Ordering::Release);
    } else if RT_TRACE_COMPUTE_HASHES.contains(&key) {
        STEREO_RT_TRACE_BUILT.store(true, Ordering::Release);
    }
}

/// True when group 0 (`asym/` including `asym_fog`) is enabled so VolFog `cb6[32]` rewrites match patched shaders.
pub fn asym_fog_active() -> bool {
    group_enabled(0)
}

/// True when `stereo_rt` is enabled and at least one foveated NRD ReLAX compute twin compiled successfully.
pub fn stereo_rt_filter_active() -> bool {
    group_enabled(STEREO_RT) && STEREO_RT_FILTER_BUILT.load(Ordering::Acquire)
}

/// True when `stereo_rt` is enabled and at least one foveated RT/PT DXR library or compute twin compiled successfully.
pub fn stereo_rt_trace_active() -> bool {
    group_enabled(STEREO_RT) && STEREO_RT_TRACE_BUILT.load(Ordering::Acquire)
}

fn note_pending_rt_trace_library(key: u64) {
    if !STEREO_ONLY_RT_LIBRARY_HASHES.contains(&key) {
        PENDING_RT_TRACE_LIB.set(true);
    }
}

/// LibraryTwin: the stereo_rt twin of a state object's DXIL library while that group is on.
pub fn library_twin(code: &[u8]) -> Option<&'static [u8]> {
    let p = patch_for(code)?;
    if p.fixed && p.group == STEREO_RT && group_enabled(STEREO_RT) {
        note_pending_rt_trace_library(p.key);
        Some(&p.container[..])
    } else {
        None
    }
}
pub fn library_twin_created(ok: bool, libraries: u32) {
    let had_rt_trace = PENDING_RT_TRACE_LIB.replace(false);
    let g = &counters().groups[STEREO_RT];
    if ok {
        if had_rt_trace {
            STEREO_RT_TRACE_BUILT.store(true, Ordering::Release);
        }
        a64(g.binds).fetch_add(1, Ordering::Relaxed);
    }
    a32(if ok { g.built } else { g.failed }).fetch_add(libraries, Ordering::Relaxed);
}
/// BoundCode: under engine stereo, the bytecode Bind puts in place of `code` while the groups stay as they are (its
/// alternate, fixed twin or fallback), or None for `code` itself.
pub fn bound_code(code: &[u8]) -> Option<&'static [u8]> {
    let p = patch_for(code)?;
    let on = |group: Option<usize>| group.is_some_and(|g| group_enabled(g) && (!stereo_only(g) || engine_stereo()));
    let alt_bytes = |p: &'static Patch| -> &'static [u8] {
        if p.alternate_group.is_some_and(alternate_fov_wanted) && !p.alternate_fov.is_empty() {
            &p.alternate_fov
        } else {
            &p.alternate
        }
    };
    if p.fixed {
        if p.alternate_group.is_some_and(alternate_wanted) {
            return Some(alt_bytes(p));
        }
        return (on(Some(p.group)) && !skip_fixed_under_es(p.group, p.key)).then_some(&p.container[..]);
    }
    // A mask-parameterised twin is never bound under engine stereo: its alternate or fallback is. (A side-by-side
    // hidden-area twin replaces the one answered here only at its bind; its bytecode varies with the ellipses.)
    if engine_stereo() {
        if p.alternate_group.is_some_and(alternate_wanted) {
            return Some(alt_bytes(p));
        }
        if !p.fallback.is_empty() && on(p.fallback_group) && !p.fallback_group.is_some_and(|g| skip_fixed_under_es(g, p.key)) {
            return Some(&p.fallback);
        }
    }
    None
}
/// FixedVertexTwin: the fixed twin of a vertex shader whose group is on.
pub fn fixed_vertex_twin(code: &[u8]) -> Option<&'static [u8]> {
    let p = patch_for(code)?;
    (p.fixed && group_enabled(p.group)).then_some(&p.container[..])
}
/// Register: `original` was created with `code`; `create` rebuilds its description around a twin's bytecode.
pub fn register(original: &ID3D12PipelineState, code: &[u8], create: Creator) {
    let Some(patch) = patch_for(code) else { return };
    register_patch(original, PatchRef(patch), create);
}
/// Register with the patch already looked up (patch_of).
pub(crate) fn register_patch(original: &ID3D12PipelineState, patch: PatchRef, create: Creator) {
    let patch = patch.0;
    let addr = original.as_raw() as usize;
    let entry = EntryRef::new(addr, patch, create);
    {
        let _guard = lock(&REGISTRATION);
        // A driver may return an existing immutable pipeline again: keep its current twins alive instead of replacing
        // their owner while recorded commands can still use them.
        if find(original).is_some() {
            return;
        }
        let raw = entry.0 as *mut c_void;
        // SAFETY: the entry is a live COM object (IUnknown vtable first); the pipeline takes its own reference.
        let unknown = unsafe { IUnknown::from_raw_borrowed(&raw) };
        // SAFETY: the live pipeline.
        if unsafe { original.SetPrivateDataInterface(&ENTRY_KEY, unknown) }.is_err() {
            return;
        }
        bloom_insert(addr);
        a32(counters().ham_registered).store(REGISTERED.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
    }
    // the twins a bind would ask for now, made ahead on the twin workers
    let on = |group: usize| group_enabled(group) && (!stereo_only(group) || engine_stereo());
    let alt_wanted = patch.alternate_group.is_some_and(alternate_wanted);
    if alt_wanted {
        queue_twin(TwinJob::Alternate(entry.new_ref()));
        if patch.alternate_group.is_some_and(alternate_fov_wanted) && !patch.alternate_fov.is_empty() {
            queue_twin(TwinJob::AlternateFov(entry.new_ref()));
        }
    }
    let alt_replaces_fixed = alt_wanted && patch.alternate_group == Some(patch.group);
    if patch.fixed && on(patch.group) && !alt_replaces_fixed && !skip_fixed_under_es(patch.group, patch.key) {
        // the eager groups' description is dropped once their twin is made
        let drop_description = FOLDERS[patch.group].1;
        queue_twin(TwinJob::Fixed { entry: entry.new_ref(), container: &patch.container, group: patch.group, drop_description });
    } else if let Some(group) = patch.fallback_group.filter(|&g| !patch.fixed && !patch.fallback.is_empty() && on(g) && !(alt_wanted && patch.alternate_group == Some(g)) && !skip_fixed_under_es(g, patch.key)) {
        queue_twin(TwinJob::Fixed { entry: entry.new_ref(), container: &patch.fallback, group, drop_description: false });
    }
}
/// Serialises tests that attach a counters table or mutate global registration state.
#[cfg(test)]
static TEST_GLOBALS: Mutex<()> = Mutex::new(());

/// Bind: the pipeline to bind for `pso` in view `side`. Neither eye (e.g. the scope's `vr_optics_feed`) keeps the
/// original: every twin assumes an eye's projection or the side-by-side frame.
pub fn bind(pso: &ID3D12PipelineState, side: i32) -> *mut c_void {
    LAST_BIND_LIGHT_MERGE.set(false);
    LAST_BIND_DPL_CLEAR.set(false);
    let raw = pso.as_raw();
    if side < 0 || REGISTERED.load(Ordering::Relaxed) == 0 {
        return raw;
    }
    let addr = raw as usize;
    if !bloom_may_contain(addr) {
        return raw;
    }
    if let Some((twin, group)) = FAST_FIXED.get(addr) {
        if !group_enabled(group) || (stereo_only(group) && !engine_stereo()) {
            return raw;
        }
        if group == DPL_GROUP && addr == DPL_CLEAR_PSO.load(Ordering::Relaxed) {
            LAST_BIND_DPL_CLEAR.set(true);
        }
        a64(counters().groups[group].binds).fetch_add(1, Ordering::Relaxed);
        return twin;
    }
    let owner = find(pso);
    let e = owner.as_deref();
    if let Some(e) = e.filter(|e| e.patch.fixed) {
        if let Some((alternate, group, es_slot)) = bind_alternate(e) {
            if group == LIGHT_MERGE {
                LAST_BIND_LIGHT_MERGE.set(true);
            }
            return bind_es_ham(e, es_slot).unwrap_or(alternate);
        }
        let twin = bind_fixed(e, &e.patch.container, e.patch.group, raw);
        if twin != raw {
            return bind_es_ham(e, ES_ON_FIXED).unwrap_or(twin);
        }
        return twin;
    }
    let c = counters();
    if a32(c.ham_patch).load(Ordering::Relaxed) == 0 {
        return fallback(e, raw);
    }
    let Some(entry) = e else { return raw };
    if !(0..=1).contains(&side) || a32(c.hidden_area_enabled).load(Ordering::Relaxed) == 0 || menu_mode() != 0 || engine_stereo() {
        return fallback(e, raw);
    }
    let side = side as usize;
    let generation = PUBLISHED_GENERATION[side].load(Ordering::Acquire);
    if generation == 0 {
        return fallback(e, raw);
    }
    let twin = if entry.generation[side].load(Ordering::Acquire) == generation {
        entry.twin[side].load(Ordering::Acquire)
    } else {
        let (params, current) = {
            let p = lock(&PUBLISH);
            (p.published[side], PUBLISHED_GENERATION[side].load(Ordering::Relaxed))
        };
        let mut inner = lock(&entry.inner);
        let twin = build(entry, &mut inner, params);
        entry.twin[side].store(twin, Ordering::Release);
        entry.generation[side].store(current, Ordering::Release);
        twin
    };
    if twin.is_null() {
        return fallback(e, raw);
    }
    a64(c.ham_binds).fetch_add(1, Ordering::Relaxed);
    twin
}

// ---- the census

struct Shader {
    hash: u64,
    bytes: Option<Arc<Vec<u8>>>,
}
#[derive(Default)]
struct Census {
    blobs: FastMap<u64, Arc<Vec<u8>>>,
    pipelines: FastMap<usize, (u64, Arc<Vec<u8>>)>,
    vertex_shaders: FastMap<usize, (u64, Arc<Vec<u8>>)>,
    written: FastSet<u64>,
}
static CENSUS: Mutex<Option<Census>> = Mutex::new(None);
static CENSUS_LOG: Mutex<()> = Mutex::new(());

/// The census switch file in the log folder, looked for once.
fn recording() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let folder = paths::dir(Folder::Log);
        let found = !folder.as_os_str().is_empty() && folder.join("cvr_shader_census.txt").exists();
        a32(counters().census_recording).store(found as u32, Ordering::Relaxed);
        found
    })
}

/// PipelineCreated: clears any stale fast-cache entry for a reused PSO address and records shaders while census runs.
pub fn pipeline_created(pso: *mut c_void, cs: &[u8], ps: &[u8], vs: &[u8]) {
    if pso.is_null() {
        return;
    }
    let addr = pso as usize;
    FAST_FIXED.remove(addr);
    let _ = DPL_CLEAR_PSO.compare_exchange(addr, 0, Ordering::Relaxed, Ordering::Relaxed);
    for slot in &DLSS_RR_PREP_PSOS {
        if slot.compare_exchange(addr, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            DLSS_RR_PREP_COUNT.fetch_sub(1, Ordering::Relaxed);
        }
    }
    if !cs.is_empty() && is_dlss_rr_prep_cs(cs) {
        for slot in &DLSS_RR_PREP_PSOS {
            if slot.compare_exchange(0, addr, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                let n = DLSS_RR_PREP_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                cvr_host::vlog!("[pso] tagged ApplyDLSS RR guide prep CS pso={addr:016X} (count={n})\n");
                break;
            }
        }
    }
    if !recording() {
        return;
    }
    let keep = |code: &[u8], vertex: bool| {
        if code.is_empty() {
            return;
        }
        let hash = fnv(code);
        let mut guard = lock(&CENSUS);
        let census = guard.get_or_insert_with(Census::default);
        let blob = census.blobs.entry(hash).or_insert_with(|| Arc::new(code.to_vec())).clone();
        let into = if vertex { &mut census.vertex_shaders } else { &mut census.pipelines };
        into.insert(pso as usize, (hash, blob));
    };
    keep(if cs.is_empty() { ps } else { cs }, false);
    keep(vs, true);
    a64(counters().census_pipelines).fetch_add(1, Ordering::Relaxed);
}

/// The kinds of Command (HiddenAreaShaders.hpp Kind).
const KIND_DRAW: u32 = 3;
const KIND_DRAW_INDEXED: u32 = 4;

/// Command: every dispatch, indirect execution and draw, logged by the census.
#[allow(clippy::too_many_arguments)]
pub fn command(node: u32, side: i32, pso: *mut c_void, kind: u32, x: u32, y: u32, z: u32) {
    let c = counters();
    let mode = a32(c.census).load(Ordering::Relaxed);
    if mode == 0 || !recording() {
        return;
    }
    let draw = kind == KIND_DRAW || kind == KIND_DRAW_INDEXED;
    // Mode 1: full-screen draws and dispatches -- material draws are not screen-space passes.
    // Mode 2: instanced draws only, by vertex shader (particles and the like).
    // Mode 3: every draw by vertex shader, one row per node and shader (counts dropped so it fits).
    // Mode 4: every draw by pixel shader, one row per node and shader (material shaders).
    if mode == 1 && (kind == KIND_DRAW_INDEXED || (kind == KIND_DRAW && !(x <= 4 && y == 1))) {
        return;
    }
    if mode == 2 && !(draw && y > 1) {
        return;
    }
    if mode >= 3 && !draw {
        return;
    }
    let (side, x, y, z) = if mode >= 3 { (-9, 0, 0, 0) } else { (side, x, y, z) };
    let shader = {
        let mut guard = lock(&CENSUS);
        let census = guard.get_or_insert_with(Census::default);
        let from = if mode == 2 || mode == 3 { &census.vertex_shaders } else { &census.pipelines };
        let shader = from.get(&(pso as usize)).map_or(Shader { hash: 0, bytes: None }, |(h, b)| Shader {
            hash: *h,
            bytes: Some(b.clone()),
        });
        if let Some(bytes) = &shader.bytes {
            if census.written.insert(shader.hash) {
                let folder = paths::dir(Folder::Log).join("cvr_shaders");
                let _ = std::fs::create_dir(&folder);
                let _ = std::fs::write(folder.join(format!("{:016x}.dxil", shader.hash)), bytes.as_slice());
            }
        }
        shader
    };
    let key = if mode >= 3 { 0 } else { pso as u64 };
    let bytes = shader.bytes.as_ref().map_or(0, |b| b.len() as u32);
    if c.census_log.is_null() {
        return;
    }
    let _guard = lock(&CENSUS_LOG);
    // SAFETY: the exported log array and its length; every writer holds CENSUS_LOG.
    let log = unsafe { core::slice::from_raw_parts_mut(c.census_log, c.census_log_len as usize) };
    for r in log.iter_mut() {
        if r.count != 0 && r.node == node && r.side == side && r.kind == kind && r.hash == shader.hash && r.x == x && r.y == y && r.z == z && r.pso == key {
            r.count += 1;
            return;
        }
        if r.count == 0 {
            *r = CensusRecord {
                node,
                side,
                kind,
                x,
                y,
                z,
                hash: shader.hash,
                count: 1,
                bytes,
                pso: key,
            };
            return;
        }
    }
}

// ---- the C ABI (include/Render/HiddenAreaShaders.hpp)

/// # Safety
/// `p` is null or `n` readable bytes alive for the call.
unsafe fn code<'a>(p: *const c_void, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: the caller's bytecode.
        unsafe { core::slice::from_raw_parts(p as *const u8, n) }
    }
}
/// # Safety
/// `ptr`/`len` are writable.
unsafe fn answer(found: Option<&'static [u8]>, ptr: *mut *const c_void, len: *mut usize) -> bool {
    let (p, n) = found.map_or((core::ptr::null(), 0), |b| (b.as_ptr() as *const c_void, b.len()));
    // SAFETY: the caller's out-pointers.
    unsafe {
        if let Some(ptr) = ptr.as_mut() {
            *ptr = p;
        }
        if let Some(len) = len.as_mut() {
            *len = n;
        }
    }
    found.is_some()
}

/// # Safety
/// `code` is null or `size` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_has_patch(code_ptr: *const c_void, size: usize) -> bool {
    // SAFETY: the caller's bytecode.
    has_patch(unsafe { code(code_ptr, size) })
}
/// # Safety
/// As cvr_shader_patches_has_patch; `out`/`out_size` writable. The answer points into the library (process lifetime).
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_library_twin(code_ptr: *const c_void, size: usize, out: *mut *const c_void, out_size: *mut usize) -> bool {
    // SAFETY: the caller's buffers.
    unsafe { answer(library_twin(code(code_ptr, size)), out, out_size) }
}
#[no_mangle]
pub extern "C" fn cvr_shader_patches_library_twin_created(ok: bool, libraries: u32) {
    library_twin_created(ok, libraries)
}
/// # Safety
/// As cvr_shader_patches_library_twin.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_bound_code(code_ptr: *const c_void, size: usize, out: *mut *const c_void, out_size: *mut usize) -> bool {
    // SAFETY: the caller's buffers.
    unsafe { answer(bound_code(code(code_ptr, size)), out, out_size) }
}
/// # Safety
/// As cvr_shader_patches_library_twin.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_fixed_vertex_twin(code_ptr: *const c_void, size: usize, out: *mut *const c_void, out_size: *mut usize) -> bool {
    // SAFETY: the caller's buffers.
    unsafe { answer(fixed_vertex_twin(code(code_ptr, size)), out, out_size) }
}
/// Takes ownership of `ctx` (freed through `free`, also when nothing is registered).
///
/// # Safety
/// `original` is an ID3D12PipelineState or null; `code` as cvr_shader_patches_has_patch; `call`/`free` valid for `ctx`.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_register(
    original: *mut c_void,
    code_ptr: *const c_void,
    size: usize,
    ctx: *mut c_void,
    call: unsafe extern "C" fn(*mut c_void, *const u8, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
) {
    let create = Creator { ctx, call, free };
    // SAFETY: the caller's pipeline and bytecode.
    unsafe {
        if let Some(original) = ID3D12PipelineState::from_raw_borrowed(&original) {
            register(original, code(code_ptr, size), create);
        }
    }
}
/// # Safety
/// `scales` is four floats or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_publish(side: i32, scales: *const [f32; 4]) {
    // SAFETY: the caller's floats.
    if let Some(scales) = unsafe { scales.as_ref() } {
        publish(side, scales);
    }
}
/// # Safety
/// `pso` is an ID3D12PipelineState or null.
#[no_mangle]
pub unsafe extern "C" fn cvr_shader_patches_bind(pso: *mut c_void, side: i32) -> *mut c_void {
    // SAFETY: the caller's pipeline.
    match unsafe { ID3D12PipelineState::from_raw_borrowed(&pso) } {
        Some(p) => bind(p, side),
        None => {
            LAST_BIND_LIGHT_MERGE.set(false);
            LAST_BIND_DPL_CLEAR.set(false);
            pso
        }
    }
}
/// # Safety
/// Each bytecode is null or its size in readable bytes.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn cvr_shader_patches_pipeline_created(
    pso: *mut c_void,
    cs: *const c_void,
    cs_size: usize,
    ps: *const c_void,
    ps_size: usize,
    vs: *const c_void,
    vs_size: usize,
) {
    // SAFETY: the caller's bytecode.
    unsafe { pipeline_created(pso, code(cs, cs_size), code(ps, ps_size), code(vs, vs_size)) }
}
#[no_mangle]
pub extern "C" fn cvr_shader_patches_command(node: u32, side: i32, pso: *mut c_void, kind: u32, x: u32, y: u32, z: u32) {
    command(node, side, pso, kind, x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse_like_wcstoull() {
        assert_eq!(hex_key("110db751682e69a1.dxil"), 0x110db751682e69a1);
        assert_eq!(hex_key("ABCDEF.dxil"), 0xabcdef);
        assert_eq!(hex_key("0x1F.dxil"), 0x1f);
        assert_eq!(hex_key("zz.dxil"), 0);
        assert_eq!(hex_key("11111111111111111.dxil"), u64::MAX);
        assert_eq!(hex_key("-1.dxil"), u64::MAX);
    }

    #[test]
    fn bloom_and_fast_fixed_table_round_trip_and_invalidate() {
        let table = FastFixedTable::new();
        let pso_a = 0x0000_016C_6291_8F10usize;
        let pso_b = 0x0000_016C_6291_9A20usize;
        let twin_a = 0x0000_016C_7000_1110usize as *mut c_void;
        let twin_b = 0x0000_016C_7000_2220usize as *mut c_void;

        assert_eq!(table.get(pso_a), None);
        table.insert(pso_a, twin_a, 8);
        table.insert(pso_b, twin_b, 5);
        assert_eq!(table.get(pso_a), Some((twin_a, 8)));
        assert_eq!(table.get(pso_b), Some((twin_b, 5)));

        // Overwriting the same address updates the twin cleanly.
        table.insert(pso_a, twin_b, 9);
        assert_eq!(table.get(pso_a), Some((twin_b, 9)));

        // Removal clears the address (e.g. on Entry::drop or address reuse in pipeline_created).
        table.remove(pso_a);
        assert_eq!(table.get(pso_a), None);
        assert_eq!(table.get(pso_b), Some((twin_b, 5)));

        // Bloom filter never produces false negatives.
        bloom_insert(pso_a);
        assert!(bloom_may_contain(pso_a));
    }

    #[test]
    fn neither_eye_never_binds_a_twin() {
        static ON: AtomicU32 = AtomicU32::new(1);
        static SINK32: AtomicU32 = AtomicU32::new(0);
        static SINK64: AtomicU64 = AtomicU64::new(0);
        extern "C" fn stereo_on() -> bool {
            true
        }
        extern "C" fn no_menu() -> i32 {
            0
        }
        struct Table(Counters);
        // SAFETY: the pointers name the statics above.
        unsafe impl Sync for Table {}
        static TABLE: Table = Table(Counters {
            hidden_area_enabled: &ON,
            census: &SINK32,
            census_recording: &SINK32,
            census_pipelines: &SINK64,
            census_log: core::ptr::null_mut(),
            census_log_len: 0,
            ham_patch: &ON,
            ham_loaded: &SINK32,
            ham_registered: &SINK32,
            ham_built: &SINK32,
            ham_failed: &SINK32,
            ham_binds: &SINK64,
            groups: [GroupCounters { enabled: &ON, loaded: &SINK32, built: &SINK32, failed: &SINK32, binds: &SINK64 }; GROUPS],
        });
        let _g = lock(&TEST_GLOBALS);
        // Back to the detached table, clean registration count and an empty fast table, even when an assertion fails.
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                for n in 1..=4 {
                    FAST_FIXED.remove(0x0000_7FF0_0000_0000usize + n * 0x1000);
                }
                REGISTERED.fetch_sub(1, Ordering::Relaxed);
                // SAFETY: detaching.
                unsafe { cvr_shader_patches_attach(core::ptr::null(), None, None) };
            }
        }
        REGISTERED.fetch_add(1, Ordering::Relaxed);
        let _restore = Restore;
        // SAFETY: a table alive for the process.
        unsafe { cvr_shader_patches_attach(&TABLE.0, Some(stereo_on), Some(no_menu)) };
        let at = |n: usize| (0x0000_7FF0_0000_0000usize + n * 0x1000) as *mut c_void;
        let bind_at = |pso: *mut c_void, side: i32| {
            // SAFETY: never dereferenced: every path here is answered from the fast table.
            let p = unsafe { ID3D12PipelineState::from_raw_borrowed(&pso) }.unwrap();
            bind(p, side)
        };

        // fixed twins cached in the fast table: a stereo-only group, stereo_merge, stereo_rt and asym
        for (n, group) in [(1, 12), (2, 8), (3, STEREO_RT), (4, 0)] {
            let (pso, twin) = (at(n), at(n + 0x100));
            bloom_insert(pso as usize);
            FAST_FIXED.insert(pso as usize, twin, group);
            assert_eq!(bind_at(pso, 0), twin, "group {group} eye 0");
            assert_eq!(bind_at(pso, 1), twin, "group {group} eye 1");
            assert_eq!(bind_at(pso, -1), pso, "group {group} neither eye");
        }
    }

    #[test]
    fn stereo_rt_hash_tables_are_disjoint_and_track_built_state() {
        for h in RT_FILTER_COMPUTE_HASHES {
            assert!(!RT_TRACE_COMPUTE_HASHES.contains(&h));
            assert!(!STEREO_ONLY_RT_LIBRARY_HASHES.contains(&h));
        }
        for h in RT_TRACE_COMPUTE_HASHES {
            assert!(!STEREO_ONLY_RT_LIBRARY_HASHES.contains(&h));
        }
        assert!(RT_TRACE_COMPUTE_HASHES.contains(&0xdaaa_3029_0bfe_1178));

        let _g = lock(&TEST_GLOBALS);
        let prev_filter = STEREO_RT_FILTER_BUILT.swap(false, Ordering::AcqRel);
        let prev_trace = STEREO_RT_TRACE_BUILT.swap(false, Ordering::AcqRel);
        let grp = &counters().groups[STEREO_RT];
        let prev_binds = a64(grp.binds).load(Ordering::Relaxed);
        let prev_built = a32(grp.built).load(Ordering::Relaxed);
        let prev_failed = a32(grp.failed).load(Ordering::Relaxed);
        struct Restore(bool, bool, u64, u32, u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                PENDING_RT_TRACE_LIB.set(false);
                STEREO_RT_FILTER_BUILT.store(self.0, Ordering::Release);
                STEREO_RT_TRACE_BUILT.store(self.1, Ordering::Release);
                let g = &counters().groups[STEREO_RT];
                a64(g.binds).store(self.2, Ordering::Relaxed);
                a32(g.built).store(self.3, Ordering::Relaxed);
                a32(g.failed).store(self.4, Ordering::Relaxed);
            }
        }
        let _restore = Restore(prev_filter, prev_trace, prev_binds, prev_built, prev_failed);

        // Unrelated hash does not flip either built flag.
        note_stereo_rt_compute_built(0xdead_beef_cafe_babe);
        assert!(!STEREO_RT_FILTER_BUILT.load(Ordering::Acquire));
        assert!(!STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));

        // RTXDI Spatial CS flips RT_TRACE_BUILT without touching RT_FILTER_BUILT.
        note_stereo_rt_compute_built(0xdaaa_3029_0bfe_1178);
        assert!(!STEREO_RT_FILTER_BUILT.load(Ordering::Acquire));
        assert!(STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));

        // NRD ReLAX compute flips RT_FILTER_BUILT.
        STEREO_RT_TRACE_BUILT.store(false, Ordering::Release);
        note_stereo_rt_compute_built(RT_FILTER_COMPUTE_HASHES[0]);
        assert!(STEREO_RT_FILTER_BUILT.load(Ordering::Acquire));
        assert!(!STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));

        // Pending foveated DXR library only marks RT_TRACE_BUILT when CreateStateObject succeeds.
        note_pending_rt_trace_library(0x60b2_b9d2_b95e_51e9);
        assert!(PENDING_RT_TRACE_LIB.get());
        library_twin_created(false, 1);
        assert!(!STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));
        assert!(!PENDING_RT_TRACE_LIB.get());

        // Stereo-only DXR libraries (SHARC=UPDATE + specular probe) leave PENDING_RT_TRACE_LIB false.
        for &stereo_only_hash in &STEREO_ONLY_RT_LIBRARY_HASHES {
            note_pending_rt_trace_library(stereo_only_hash);
            assert!(!PENDING_RT_TRACE_LIB.get());
        }
        library_twin_created(true, 1);
        assert!(!STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));

        // Foveated DXR library with ok=true flips RT_TRACE_BUILT.
        note_pending_rt_trace_library(0x60b2_b9d2_b95e_51e9);
        assert!(PENDING_RT_TRACE_LIB.get());
        library_twin_created(true, 1);
        assert!(STEREO_RT_TRACE_BUILT.load(Ordering::Acquire));
    }

    #[test]
    fn dlss_rr_prep_psv0_signature_matches_only_rr_guide_prep() {
        fn synth_dxbc(stage: u8, bindings: &[(u32, u32, u32, u32)]) -> Vec<u8> {
            let ri_sz = 52u32;
            let bind_sz = 24u32;
            let mut psv = Vec::new();
            psv.extend_from_slice(&ri_sz.to_le_bytes());
            let mut ri = vec![0u8; ri_sz as usize];
            ri[24] = stage;
            psv.extend_from_slice(&ri);
            psv.extend_from_slice(&(bindings.len() as u32).to_le_bytes());
            psv.extend_from_slice(&bind_sz.to_le_bytes());
            for &(ty, space, lo, hi) in bindings {
                psv.extend_from_slice(&ty.to_le_bytes());
                psv.extend_from_slice(&space.to_le_bytes());
                psv.extend_from_slice(&lo.to_le_bytes());
                psv.extend_from_slice(&hi.to_le_bytes());
                psv.extend_from_slice(&0u64.to_le_bytes());
            }
            let mut out = Vec::new();
            out.extend_from_slice(b"DXBC");
            out.extend_from_slice(&[0u8; 16]); // hash
            out.extend_from_slice(&1u32.to_le_bytes()); // version
            let part_off = 36u32;
            let total = part_off + 8 + psv.len() as u32;
            out.extend_from_slice(&total.to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes()); // 1 part
            out.extend_from_slice(&part_off.to_le_bytes());
            out.extend_from_slice(b"PSV0");
            out.extend_from_slice(&(psv.len() as u32).to_le_bytes());
            out.extend_from_slice(&psv);
            out
        }
        let rr_prep = synth_dxbc(
            5,
            &[
                (2, 0, 0, 0),
                (2, 0, 6, 6),
                (2, 0, 12, 12),
                (3, 0, 0, 5),
                (5, 0, 6, 6),
                (6, 0, 0, 2),
                (1, 0, 0, 15),
            ],
        );
        assert!(is_dlss_rr_prep_cs(&rr_prep));
        // Pixel shader with same bindings must not match.
        let as_ps = synth_dxbc(
            0,
            &[(2, 0, 0, 0), (2, 0, 6, 6), (2, 0, 12, 12), (3, 0, 0, 5), (5, 0, 6, 6), (6, 0, 0, 2)],
        );
        assert!(!is_dlss_rr_prep_cs(&as_ps));
        // Reactive mask shader (shader 63: b6, t0, u0) must not match.
        let reactive = synth_dxbc(5, &[(2, 0, 6, 6), (3, 0, 0, 0), (6, 0, 0, 0)]);
        assert!(!is_dlss_rr_prep_cs(&reactive));
        assert!(!is_dlss_rr_prep_cs(b"not dxbc"));
    }
}
