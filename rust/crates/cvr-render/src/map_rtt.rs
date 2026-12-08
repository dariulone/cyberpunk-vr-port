//! Identity check shared by the embedded map's camera registration and view creation.
use cvr_engine::{addresses::rva::RTT_HOST_VTABLE_RVA, code::peek};
use cvr_settings::map_resolution::MapResolution;
use red4ext_abi::cname::CName;
use std::sync::LazyLock;

const CAMERA_NAME_OFFSET: usize = 0x270;
const NO_EMBEDDED_RESOLUTION: u8 = u8::MAX;
static EMBEDDED_RESOLUTION: AtomicU8 = AtomicU8::new(NO_EMBEDDED_RESOLUTION);
static WORLD_MAP_FEED: LazyLock<u64> = LazyLock::new(|| CName::hashed("mesh_to_screen_comp").0);

pub fn is_world_map_camera(component: usize, exe_base: usize) -> bool {
    if component == 0 || exe_base == 0 {
        return false;
    }
    exe_base.checked_add(RTT_HOST_VTABLE_RVA).is_some_and(|vtable| {
        peek::<usize>(component) == Some(vtable)
            && component.checked_add(CAMERA_NAME_OFFSET).and_then(peek::<u64>) == Some(*WORLD_MAP_FEED)
    })
}

const MAP_TEXTURE_PATH: u64 = red4ext_abi::fnv::fnv1a64(b"base\\gameplay\\gui\\fullscreen\\world_map\\world_map_texture.dtex");
const RESOURCE_PATH: usize = 0x30;
const DTEX_AUTHORED_EXTENT: usize = 0x40;
const DTEX_SCALE_TO_VIEWPORT: usize = 0x48;
const DTEX_VIEWPORT_EXTENT: usize = 0x50;
const AUX_VIEW_TEXTURE: usize = 0x1E8;
const AUX_VIEW_EXTENT: usize = 0x1F8;

const DTEX_SET_VIEWPORT_RVA: usize = 0x490148;
const DTEX_CREATE_BACKING_RVA: usize = 0x5E9E34;
const AUX_RTT_PREPARE_RVA: usize = 0x2E59EEC;
const TEXTURE_HOOKS: &str = "world-map-texture";
const UI_CACHE_HEIGHT_CALL: usize = 0x1F584A;
const CLAMP_FLOAT: usize = 0x1F4B50;
const UI_CACHE_CALL_BYTES: &[u8] = b"\xE8\x01\xF3\xFF\xFF\x4D\x8B\xB1\xE8\x04\x00\x00\x0F\x28\xF8\x4D\x85\xF6";
const CLAMP_FLOAT_BYTES: &[u8] = b"\xF3\x0F\x10\x01\xF3\x0F\x5F\x02\xF3\x41\x0F\x5D\x00\xC3";
static UI_CACHE_RELAY: AtomicUsize = AtomicUsize::new(0);
static UI_CACHE_LIMIT: AtomicU64 = AtomicU64::new(0);
static UI_CACHE_LIMIT_HIT: AtomicU8 = AtomicU8::new(0);
static UI_CACHE_INPUTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

// The verified Ink caller saves XMM8, puts the width there, and takes the height from XMM0.
// Both registers feed its reuse comparison and the new texture descriptor. The renderer
// subsequently takes the actual texture dimensions when constructing its virtual window.
// This leaf preserves R9 (the caller reads it immediately) and uses only dead scratch GPRs.
// The following native test defines the flags before the conditional branch.
core::arch::global_asm!(
    ".text",
    ".globl cvr_map_ui_cache_extent",
    "cvr_map_ui_cache_extent:",
    "movss xmm0, dword ptr [rcx]",
    "maxss xmm0, dword ptr [rdx]",
    "minss xmm0, dword ptr [r8]",
    "mov r10, qword ptr [rip + {limit}]",
    "test r10, r10",
    "je 2f",
    "movd r11d, xmm8",
    "cmp r11d, 0x46000000",
    "jne 2f",
    "movd r11d, xmm0",
    "cmp r11d, 0x45800000",
    "jne 2f",
    "movd xmm8, r10d",
    "shr r10, 32",
    "movd xmm0, r10d",
    "cmp byte ptr [rip + {hit}], 0",
    "jne 2f",
    "mov r11d, dword ptr [rbp + 0xe8]",
    "mov dword ptr [rip + {inputs}], r11d",
    "mov r11d, dword ptr [rcx]",
    "mov dword ptr [rip + {inputs} + 4], r11d",
    "mov r11d, dword ptr [rbp + 0xe0]",
    "mov dword ptr [rip + {inputs} + 8], r11d",
    "mov r11d, dword ptr [r8]",
    "mov dword ptr [rip + {inputs} + 12], r11d",
    "mov byte ptr [rip + {hit}], 1",
    "2:",
    "ret",
    limit = sym UI_CACHE_LIMIT,
    hit = sym UI_CACHE_LIMIT_HIT,
    inputs = sym UI_CACHE_INPUTS,
);

extern "C" {
    fn cvr_map_ui_cache_extent();
}

fn standard_ui_extent(preset: MapResolution) -> (u32, u32) {
    // Scale the observed 2:1 backing uniformly within the selected map bounds.
    let (width, height) = preset.dimensions();
    let width = width.min(height * 2);
    (width, width / 2)
}

fn pack_ui_extent(width: u32, height: u32) -> u64 {
    u64::from((width as f32).to_bits()) | (u64::from((height as f32).to_bits()) << 32)
}

fn install_ui_cache_limit() {
    use cvr_engine::{code, trampoline};
    use cvr_host::paths::{self, Folder};

    if !paths::file(Folder::Config, UI_CACHE_CONFIG).is_file() {
        return;
    }
    let site = code::rva(UI_CACHE_HEIGHT_CALL);
    if code::peek::<[u8; UI_CACHE_CALL_BYTES.len()]>(site).as_ref().map(|bytes| bytes.as_slice()) != Some(UI_CACHE_CALL_BYTES)
        || code::peek::<[u8; CLAMP_FLOAT_BYTES.len()]>(code::rva(CLAMP_FLOAT)).as_ref().map(|bytes| bytes.as_slice()) != Some(CLAMP_FLOAT_BYTES)
    {
        cvr_host::log!("[VRMap] UI backing limit unavailable on this executable\n");
        return;
    }
    let Some(relay) = trampoline::allocate(site, 14) else {
        cvr_host::log!("[VRMap] no relay for UI backing limit\n");
        return;
    };
    let mut jump = [0; 14];
    jump[..2].copy_from_slice(&[0xFF, 0x25]);
    jump[6..].copy_from_slice(&(cvr_map_ui_cache_extent as *const () as u64).to_le_bytes());
    // SAFETY: this is an unused relay and the verified early-boot call site whose special
    // register contract is reproduced by the leaf above.
    unsafe { trampoline::write_code(relay, &jump) };
    if unsafe { trampoline::patch_call(site, relay) } {
        UI_CACHE_RELAY.store(relay, Ordering::Release);
        cvr_host::log!("[VRMap] standard UI backing limit installed\n");
    } else {
        cvr_host::log!("[VRMap] could not install standard UI backing limit\n");
    }
}

fn uninstall_ui_cache_limit() {
    use cvr_engine::{code, trampoline};

    UI_CACHE_LIMIT.store(0, Ordering::Release);
    let relay = UI_CACHE_RELAY.swap(0, Ordering::AcqRel);
    if relay == 0 {
        return;
    }
    let site = code::rva(UI_CACHE_HEIGHT_CALL);
    if code::peek::<u8>(site) == Some(0xE8)
        && code::peek::<i32>(site + 1).is_some_and(|delta| (site + 5).wrapping_add_signed(delta as isize) == relay)
    {
        // SAFETY: restoration is during plugin shutdown and the call still points to this relay.
        let _ = unsafe { trampoline::patch_call(site, code::rva(CLAMP_FLOAT)) };
    }
}

pub fn native_map_opened() {
    if UI_CACHE_RELAY.load(Ordering::Acquire) != 0 {
        let (width, height) = standard_ui_extent(cvr_settings::map_resolution::selected());
        UI_CACHE_LIMIT_HIT.store(0, Ordering::Relaxed);
        UI_CACHE_LIMIT.store(pack_ui_extent(width, height), Ordering::Release);
        cvr_host::log!("[VRMap] standard UI backing target {width}x{height}\n");
    }
    if VIEWPORT_POOL_RELAY.load(Ordering::Acquire) != 0 {
        cvr_host::log!(
            "[VRMap] viewport pool limit active: calls={} applied={}\n",
            VIEWPORT_POOL_CALLS.load(Ordering::Relaxed),
            VIEWPORT_POOL_APPLIED.load(Ordering::Relaxed),
        );
    }
}

pub fn native_map_closed() {
    if UI_CACHE_LIMIT.swap(0, Ordering::AcqRel) != 0 {
        let hit = UI_CACHE_LIMIT_HIT.swap(0, Ordering::Relaxed) != 0;
        cvr_host::log!("[VRMap] standard UI backing limit applied={hit}\n");
        if hit {
            let [raw_w, raw_h, canvas_w, canvas_h] =
                std::array::from_fn(|i| f32::from_bits(UI_CACHE_INPUTS[i].load(Ordering::Relaxed)));
            cvr_host::log!("[VRMap] standard UI requested {raw_w}x{raw_h}, canvas {canvas_w}x{canvas_h}\n");
        }
    }
    if VIEWPORT_POOL_RELAY.load(Ordering::Acquire) != 0 {
        cvr_host::log!(
            "[VRMap] viewport pool limit on close: calls={} applied={}\n",
            VIEWPORT_POOL_CALLS.load(Ordering::Relaxed),
            VIEWPORT_POOL_APPLIED.load(Ordering::Relaxed),
        );
    }
}

pub(crate) const UI_CACHE_CONFIG: &str = "vrport_limit_large_map_targets.txt";

pub(crate) fn ui_cache_limit_active() -> bool {
    UI_CACHE_RELAY.load(Ordering::Acquire) != 0
}

pub(crate) fn viewport_pool_limit_active() -> bool {
    VIEWPORT_POOL_RELAY.load(Ordering::Acquire) != 0
}

pub(crate) const VIEWPORT_POOL_CONFIG: &str = "vrport_limit_viewport_pool.txt";
const VIEWPORT_POOL_CONTEXT_START: usize = 0x18503AE;
const VIEWPORT_POOL_CALL: usize = 0x18503BC;
const VIEWPORT_POOL_TARGET: usize = 0x5EA5C8;
const VIEWPORT_POOL_CONTEXT_BYTES: &[u8] = b"\x48\x8D\x4B\x50\xC6\x44\x24\x37\x01\x48\x8D\x54\x24\x30\xE8\x07\xA2\xD9\xFE\x48\x83\xC4\x20\x5B\xC3";
const VIEWPORT_POOL_TARGET_BYTES: &[u8] = b"\x48\x8B\xC4\x48\x89\x50\x10\x48\x89\x48\x08\x55\x53\x56\x57\x41";
static VIEWPORT_POOL_RELAY: AtomicUsize = AtomicUsize::new(0);
static VIEWPORT_POOL_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static VIEWPORT_POOL_CALLS: AtomicU32 = AtomicU32::new(0);
static VIEWPORT_POOL_APPLIED: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewportPoolDesc {
    width: u16,
    height: u16,
    counts: [u8; 3],
    flag: u8,
}

type ViewportPoolPopulate = unsafe extern "C" fn(usize, *const ViewportPoolDesc);

fn cap_viewport_pool_desc(desc: ViewportPoolDesc) -> (ViewportPoolDesc, bool) {
    if desc.width == 8192 && desc.height == 4096 && desc.flag == 1 {
        (ViewportPoolDesc { width: 4096, height: 2048, ..desc }, true)
    } else {
        (desc, false)
    }
}

unsafe extern "C" fn viewport_pool_populate(pool: usize, descriptor: *const ViewportPoolDesc) {
    let original = VIEWPORT_POOL_ORIGINAL.load(Ordering::Acquire);
    if original == 0 || descriptor.is_null() {
        return;
    }
    // SAFETY: 0x18503BC passes a valid stack descriptor `[rsp+0x30]` under standard Win64 ABI.
    let raw = unsafe { *descriptor };
    let (capped, applied) = cap_viewport_pool_desc(raw);
    let calls = VIEWPORT_POOL_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    if applied {
        let applied_count = VIEWPORT_POOL_APPLIED.fetch_add(1, Ordering::Relaxed) + 1;
        cvr_host::log!(
            "[VRMap] viewport pool limit applied at 0x{:X}: pool=0x{:X} {}x{} (counts={:?}, flag={}) -> {}x{} (calls={}, applied={})\n",
            VIEWPORT_POOL_CALL, pool, raw.width, raw.height, raw.counts, raw.flag, capped.width, capped.height, calls, applied_count
        );
    } else {
        cvr_host::log!(
            "[VRMap] viewport pool limit pass-through at 0x{:X}: pool=0x{:X} {}x{} (counts={:?}, flag={}) (calls={})\n",
            VIEWPORT_POOL_CALL, pool, raw.width, raw.height, raw.counts, raw.flag, calls
        );
    }
    // SAFETY: `original` is the verified 0x5EA5C8 entry point and receives a local copy with the same layout.
    unsafe { core::mem::transmute::<usize, ViewportPoolPopulate>(original)(pool, &raw const capped) };
}

fn install_viewport_pool_limit() {
    use cvr_engine::{code, trampoline};
    use cvr_host::paths::{self, Folder};

    if !paths::file(Folder::Config, VIEWPORT_POOL_CONFIG).is_file() {
        return;
    }
    let context = code::rva(VIEWPORT_POOL_CONTEXT_START);
    let site = code::rva(VIEWPORT_POOL_CALL);
    let target = code::rva(VIEWPORT_POOL_TARGET);
    if code::peek::<[u8; VIEWPORT_POOL_CONTEXT_BYTES.len()]>(context).as_ref().map(|bytes| bytes.as_slice())
        != Some(VIEWPORT_POOL_CONTEXT_BYTES)
        || code::peek::<[u8; VIEWPORT_POOL_TARGET_BYTES.len()]>(target).as_ref().map(|bytes| bytes.as_slice())
            != Some(VIEWPORT_POOL_TARGET_BYTES)
    {
        cvr_host::log!("[VRMap] viewport pool limit unavailable on this executable\n");
        return;
    }
    let Some(relay) = trampoline::allocate(site, 14) else {
        cvr_host::log!("[VRMap] no relay for viewport pool limit\n");
        return;
    };
    let mut jump = [0u8; 14];
    jump[..2].copy_from_slice(&[0xFF, 0x25]);
    jump[6..].copy_from_slice(&(viewport_pool_populate as *const () as u64).to_le_bytes());
    VIEWPORT_POOL_ORIGINAL.store(target, Ordering::Release);
    // SAFETY: unused relay within +/-2 GB of 0x18503BC forwarding to our Win64 C ABI wrapper.
    unsafe { trampoline::write_code(relay, &jump) };
    if unsafe { trampoline::patch_call(site, relay) } {
        VIEWPORT_POOL_RELAY.store(relay, Ordering::Release);
        cvr_host::log!("[VRMap] viewport pool limit installed at 0x{:X} (8192x4096+1 -> 4096x2048)\n", VIEWPORT_POOL_CALL);
    } else {
        VIEWPORT_POOL_ORIGINAL.store(0, Ordering::Release);
        cvr_host::log!("[VRMap] could not install viewport pool limit\n");
    }
}

fn uninstall_viewport_pool_limit() {
    use cvr_engine::{code, trampoline};

    let relay = VIEWPORT_POOL_RELAY.swap(0, Ordering::AcqRel);
    VIEWPORT_POOL_ORIGINAL.store(0, Ordering::Release);
    if relay == 0 {
        return;
    }
    let site = code::rva(VIEWPORT_POOL_CALL);
    if code::peek::<u8>(site) == Some(0xE8)
        && code::peek::<i32>(site + 1).is_some_and(|delta| (site + 5).wrapping_add_signed(delta as isize) == relay)
    {
        // SAFETY: shutdown restoration and the call at 0x18503BC still points to our relay.
        let _ = unsafe { trampoline::patch_call(site, code::rva(VIEWPORT_POOL_TARGET)) };
    }
}

type SetViewport = unsafe extern "C" fn(usize, u32, u32);
type TextureOperation = unsafe extern "C" fn(usize);
static mut SET_VIEWPORT: *mut core::ffi::c_void = core::ptr::null_mut();
static mut CREATE_BACKING: *mut core::ffi::c_void = core::ptr::null_mut();
static mut PREPARE_AUX_RTT: *mut core::ffi::c_void = core::ptr::null_mut();

fn is_world_map_texture(texture: usize) -> bool {
    texture != 0 && peek::<u64>(texture + RESOURCE_PATH) == Some(MAP_TEXTURE_PATH)
}

fn cap_extent([width, height]: [u32; 2], preset: MapResolution) -> [u32; 2] {
    let (max_width, max_height) = preset.dimensions();
    if width == 0 || height == 0 || (width <= max_width && height <= max_height) {
        return [width, height];
    }
    [max_width, max_height]
}

pub(crate) fn set_embedded_resolution(preset: Option<MapResolution>) {
    EMBEDDED_RESOLUTION.store(preset.map_or(NO_EMBEDDED_RESOLUTION, |value| value as u8), Ordering::Release);
}

pub(crate) fn embedded_resolution() -> Option<MapResolution> {
    let preset = EMBEDDED_RESOLUTION.load(Ordering::Acquire);
    (preset != NO_EMBEDDED_RESOLUTION).then(|| MapResolution::from_setting(i32::from(preset)))
}

fn requested_resolution() -> MapResolution {
    embedded_resolution().unwrap_or_else(cvr_settings::map_resolution::selected)
}

unsafe extern "C" fn set_viewport(texture: usize, width: u32, height: u32) {
    let [width, height] = if is_world_map_texture(texture) {
        cap_extent([width, height], requested_resolution())
    } else {
        [width, height]
    };
    // SAFETY: the verified native setter owns the texture lock and applies the extent before a rebuild.
    unsafe { core::mem::transmute::<_, SetViewport>(SET_VIEWPORT)(texture, width, height) };
}

unsafe extern "C" fn create_backing(texture: usize) {
    if is_world_map_texture(texture) {
        // The native callers hold the texture lock. The lazy getters can build without calling the setter.
        // Match the native choice of authored versus viewport dimensions, including zero-sized authored textures.
        let authored = peek::<[u32; 2]>(texture + DTEX_AUTHORED_EXTENT);
        let extent_offset = if authored.is_some_and(|size| !size.contains(&0))
            && peek::<u8>(texture + DTEX_SCALE_TO_VIEWPORT) == Some(0)
        {
            DTEX_AUTHORED_EXTENT
        } else {
            DTEX_VIEWPORT_EXTENT
        };
        if let Some(size) = peek::<[u32; 2]>(texture + extent_offset) {
            let capped = cap_extent(size, requested_resolution());
            if capped != size {
                cvr_engine::code::write(texture + extent_offset, capped);
            }
        }
    }
    // SAFETY: the original creator receives the same texture under the caller's lock.
    unsafe { core::mem::transmute::<_, TextureOperation>(CREATE_BACKING)(texture) };
}

unsafe extern "C" fn prepare_aux_rtt(view: usize) {
    // This native preparer copies its extent into the view descriptor before touching the texture.
    // Keep that descriptor and the color backing at the same size for the world map.
    if peek::<usize>(view + AUX_VIEW_TEXTURE).is_some_and(is_world_map_texture) {
        if let Some(size) = peek::<[u32; 2]>(view + AUX_VIEW_EXTENT) {
            let capped = cap_extent(size, requested_resolution());
            if capped != size {
                let _ = cvr_engine::code::write(view + AUX_VIEW_EXTENT, capped);
            }
        }
    }
    // SAFETY: this is a native RTT preparation call, and no part of the view is retained.
    unsafe { core::mem::transmute::<_, TextureOperation>(PREPARE_AUX_RTT)(view) };
}

pub fn install_texture_hooks() {
    use cvr_engine::hooks::{install_chain, Detour};
    // SAFETY: these signatures and prologues are from the game's 2.5 DynamicTexture and RTT paths.
    let _ = unsafe {
        install_chain(TEXTURE_HOOKS, &[
            Detour {
                name: "DynamicTexture.SetViewportExtent", target: DTEX_SET_VIEWPORT_RVA, absolute: false,
                detour: set_viewport as *const _, original: &raw mut SET_VIEWPORT,
                expect: Some("48 89 5C 24 10 48 89 6C 24 18 48 89 74 24 20 57 48 83 EC 20 33 FF 41 8B F0"),
            },
            Detour {
                name: "DynamicTexture.CreateBacking", target: DTEX_CREATE_BACKING_RVA, absolute: false,
                detour: create_backing as *const _, original: &raw mut CREATE_BACKING,
                expect: Some("48 89 5C 24 08 55 56 57 48 8B EC 48 83 EC 50 48 83 3D ?? ?? ?? ?? 00 48 8B D9"),
            },
            Detour {
                name: "WorldMapAuxRTT.Prepare", target: AUX_RTT_PREPARE_RVA, absolute: false,
                detour: prepare_aux_rtt as *const _, original: &raw mut PREPARE_AUX_RTT,
                expect: Some("48 89 5C 24 20 55 48 8D AC 24 70 F0 FF FF B8 90 10 00 00 E8 ?? ?? ?? ?? 48 2B E0"),
            },
        ])
    };
    install_ui_cache_limit();
    install_viewport_pool_limit();
}

pub fn uninstall_texture_hooks() {
    uninstall_viewport_pool_limit();
    uninstall_ui_cache_limit();
    cvr_engine::hooks::uninstall_chain(TEXTURE_HOOKS);
}

// A one-shot capture drains on the menu thread, away from graph construction.
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_leaf_preserves_other_sizes_and_limits_both_dimensions_before_reuse() {
        fn run(mut width: f32, requested_height: f32, maximum: f32) -> (f32, f32) {
            let minimum = 0.0f32;
            let height: f32;
            let mut caller_frame = [0.0_f32; 59];
            caller_frame[0xE0 / 4] = 8192.0;
            caller_frame[0xE8 / 4] = 9000.0;
            // SAFETY: the three pointers are live during the call. The assembly leaf reads
            // them using the verified register contract, and only clobbers the declared registers.
            unsafe {
                core::arch::asm!(
                    "push rbp",
                    "mov rbp, {frame}",
                    "call {leaf}",
                    "pop rbp",
                    leaf = sym cvr_map_ui_cache_extent,
                    frame = in(reg) caller_frame.as_ptr(),
                    in("rcx") &requested_height, in("rdx") &minimum, in("r8") &maximum,
                    inout("xmm8") width, lateout("xmm0") height,
                    lateout("r10") _, lateout("r11") _,
                );
            }
            (width, height)
        }
        assert_eq!(standard_ui_extent(MapResolution::High), (2560, 1280));
        assert_eq!(standard_ui_extent(MapResolution::Medium), (1920, 960));
        assert_eq!(run(8192.0, 4096.0, 8192.0), (8192.0, 4096.0));
        UI_CACHE_LIMIT.store(pack_ui_extent(1920, 960), Ordering::Release);
        assert_eq!(run(4096.0, 4096.0, 2048.0), (4096.0, 2048.0));
        assert_eq!(run(8192.0, 4096.0, 8192.0), (1920.0, 960.0));
        assert!(capped_ui_target(1920, 960));
        assert_eq!(
            UI_CACHE_INPUTS.each_ref().map(|value| f32::from_bits(value.load(Ordering::Relaxed))),
            [9000.0, 4096.0, 8192.0, 8192.0],
        );
        assert!(!capped_ui_target(1920, 1080));
        UI_CACHE_LIMIT.store(0, Ordering::Release);
        UI_CACHE_LIMIT_HIT.store(0, Ordering::Relaxed);
    }

    #[test]
    fn view_trace_is_bounded_and_keeps_distinct_contexts() {
        let mut trace = ViewTrace { start_ms: Some(10), entries: [None; TRACE_CAPACITY], len: 0, flushed: 0 };
        let event = ViewEvent {
            stage: "flag-compute", context: 1, key: 0, main: 2, known_main: 2, upscaler: 3, map_prepare: true,
        };
        trace.push(11, event);
        trace.push(12, event);
        assert_eq!(trace.len, 1);
        for context in 2..=TRACE_CAPACITY + 1 {
            trace.push(13, ViewEvent { context, ..event });
        }
        assert_eq!(trace.len, TRACE_CAPACITY);
        assert_eq!(trace.entries[TRACE_CAPACITY - 1].unwrap().1.context, TRACE_CAPACITY);
    }

    #[test]
    fn map_extent_is_capped_before_build_and_does_not_increase_small_or_zero_extents() {
        use cvr_settings::map_resolution::MapResolution;
        assert_eq!(cap_extent([5802, 3264], MapResolution::High), [2560, 1440]);
        assert_eq!(cap_extent([5802, 3264], MapResolution::Medium), [1920, 1080]);
        assert_eq!(cap_extent([2560, 1440], MapResolution::Medium), [1920, 1080]);
        assert_eq!(cap_extent([1920, 1080], MapResolution::Medium), [1920, 1080]);
        assert_eq!(cap_extent([1280, 720], MapResolution::High), [1280, 720]);
        assert_eq!(cap_extent([5802, 0], MapResolution::High), [5802, 0]);
        let mut resource = [0u64; RESOURCE_PATH / 8 + 1];
        let object = resource.as_mut_ptr() as usize;
        assert!(!is_world_map_texture(object));
        resource[RESOURCE_PATH / 8] = MAP_TEXTURE_PATH;
        assert!(is_world_map_texture(object));
        std::hint::black_box(resource);
    }

    #[test]
    fn viewport_pool_limit_only_shrinks_exact_8192x4096_with_flag_one() {
        let target = ViewportPoolDesc { width: 8192, height: 4096, counts: [3, 4, 6], flag: 1 };
        let (capped, applied) = cap_viewport_pool_desc(target);
        assert!(applied);
        assert_eq!(capped, ViewportPoolDesc { width: 4096, height: 2048, counts: [3, 4, 6], flag: 1 });

        let pool0 = ViewportPoolDesc { flag: 0, ..target };
        assert_eq!(cap_viewport_pool_desc(pool0), (pool0, false));

        for other in [
            ViewportPoolDesc { width: 4096, height: 2048, counts: [3, 4, 6], flag: 1 },
            ViewportPoolDesc { width: 4096, height: 4096, counts: [3, 4, 6], flag: 1 },
            ViewportPoolDesc { width: 8192, height: 2048, counts: [3, 4, 6], flag: 1 },
        ] {
            assert_eq!(cap_viewport_pool_desc(other), (other, false));
        }

        static SEEN_POOL: AtomicUsize = AtomicUsize::new(0);
        static SEEN_DESC: Mutex<Option<ViewportPoolDesc>> = Mutex::new(None);
        unsafe extern "C" fn mock_populate(pool: usize, desc: *const ViewportPoolDesc) {
            SEEN_POOL.store(pool, Ordering::Relaxed);
            *SEEN_DESC.lock().unwrap() = Some(unsafe { *desc });
        }
        VIEWPORT_POOL_CALLS.store(0, Ordering::Relaxed);
        VIEWPORT_POOL_APPLIED.store(0, Ordering::Relaxed);
        VIEWPORT_POOL_ORIGINAL.store(mock_populate as *const () as usize, Ordering::Release);
        unsafe { viewport_pool_populate(0x1234_5678, &raw const target) };
        assert_eq!(SEEN_POOL.load(Ordering::Relaxed), 0x1234_5678);
        assert_eq!(*SEEN_DESC.lock().unwrap(), Some(capped));
        assert_eq!(VIEWPORT_POOL_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(VIEWPORT_POOL_APPLIED.load(Ordering::Relaxed), 1);
        assert_eq!(target, ViewportPoolDesc { width: 8192, height: 4096, counts: [3, 4, 6], flag: 1 });
        VIEWPORT_POOL_ORIGINAL.store(0, Ordering::Release);
    }

    #[test]
    fn only_the_rtt_component_with_the_map_feed_matches() {
        let base = 0x140000000;
        let mut component = [0u64; CAMERA_NAME_OFFSET / 8 + 1];
        let pointer = component.as_mut_ptr() as usize;
        component[0] = (base + RTT_HOST_VTABLE_RVA) as u64;
        component[CAMERA_NAME_OFFSET / 8] = CName::hashed("other_rtt_camera").0;
        assert!(!is_world_map_camera(pointer, base));

        component[CAMERA_NAME_OFFSET / 8] = *WORLD_MAP_FEED;
        assert!(is_world_map_camera(pointer, base));

        component[0] = 0;
        assert!(!is_world_map_camera(pointer, base));
        assert!(!is_world_map_camera(0, base));
        assert!(!is_world_map_camera(pointer, 0));
        std::hint::black_box(component);
    }
}
