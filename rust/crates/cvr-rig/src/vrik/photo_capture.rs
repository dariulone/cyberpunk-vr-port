//! PhotoModeCapture (formerly src/Hooks/PhotoModeCapture.cpp; the policy's C++ header stays for
//! tools/photo_capture_tests): a Photo Mode capture is taken at the size the VR view renders at, and its readback is not
//! clamped to 3840x2160 when it is exactly that size.
//!
//! IN 2.5 A CAPTURE RENDERS ONLY ONCE ITS VIEW HAS THE CAPTURE'S SIZE: the view producer (sub_140E2F330) compares the
//! size query's answer with its frame's size and, while they differ, asks the viewport to resize and renders nothing.
//! The VR view keeps its own size, so a photo at the game's size (1920x1080 for mode 7) never rendered: no frame was
//! presented again and the photo's file stayed empty -- the game locked on "take a photo" (2026-11-30). The producer is
//! detoured to note its frame's size for its thread, and the size query (sub_1420B5AE0, through
//! src/Hooks/PhotoCaptureClampThunk.asm's register-neutral CvrPhotoSizeDetour: the native query first, then
//! `CvrPhotoSizePolicy`) answers an active capture with it. Only the readback's call of the clamp (exe+0x20B5BDD) goes
//! through CvrPhotoClampDetour (`CvrPhotoClampSkip`, else the native clamp): the clamp's own entry stays untouched for
//! the world widgets that call it with live R8/R9. The exports and the registration (Boot, 86) stay in
//! src/Hooks/PhotoModeCapture.cpp.
//!
//! Also PatchBuffer (formerly src/Hooks/PatchBuffer.cpp): an observer of the engine's float buffer copy, registered but
//! off (its tracer constant is 0).
use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering};
use cvr_engine::addresses::rva::VIEW_PRODUCER_RVA;
use cvr_engine::code::{find_pattern, image_base, read, read_bytes};
use cvr_engine::hooks::{install_chain, Detour};
use cvr_engine::trampoline::{allocate, patch_bytes, patch_jump, write_code, Code};

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_PhotoCaptureSizeOverrides: AtomicU64;
    static CyberpunkVR_PhotoCaptureClampOverrides: AtomicU64;
    static CyberpunkVR_RuntimeDiagnostics: i32;
    fn GetForcedWindowWidth() -> u32;
    fn GetForcedWindowHeight() -> u32;
    fn CvrPhotoClampDetour();
    fn CvrPhotoSizeDetour();
}
#[link(name = "kernel32")]
extern "system" {
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, address: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

/// The thunks' targets (their EXTERNs).
#[no_mangle]
pub static mut CvrPhotoClampOriginal: usize = 0;
#[no_mangle]
pub static mut CvrPhotoClampSkipTarget: usize = 0;
#[no_mangle]
pub static mut CvrPhotoSizeOriginal: *mut c_void = core::ptr::null_mut();
static mut VIEW_PRODUCER_ORIGINAL: *mut c_void = core::ptr::null_mut();

/// The capture's type (+1C4): the savegame screenshot (3) takes its own path, at the queried size and without a resize.
const SAVEGAME_REQUEST: u32 = 3;
/// 2.51: capture size query and inlined readback clamp (`cmp r12d, 0F00h; ja +9`) inside sub_140E2F330.
const SIZE_QUERY_RVA: usize = 0xE321C0;
const SIZE_QUERY_BYTES: [u8; 19] = [
    0x80, 0xB9, 0xC0, 0x01, 0x00, 0x00, 0x00, 0x0F, 0x84, 0x6E, 0x01, 0x00, 0x00, 0x8B, 0x81, 0x10, 0x02, 0x00, 0x00,
];
const CLAMP_SITE_RVA: usize = 0xE30810;
const CLAMP_SITE_BYTES: [u8; 9] = [0x41, 0x81, 0xFC, 0x00, 0x0F, 0x00, 0x00, 0x77, 0x09];
const CLAMP_BODY_RVA: usize = 0xE30822;
const CLAMP_SKIP_RVA: usize = 0xE30860;
const VIEW_PRODUCER_BYTES: &str = "48 89 5C 24 10 4C 89 44 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8D AC";

thread_local! {
    /// The frame size of the view the producer on this thread is rendering ([0, 0] outside it).
    static VIEW_SIZE: Cell<[u32; 2]> = const { Cell::new([0, 0]) };
}

fn diagnostics() -> bool {
    // SAFETY: a plain read of the C++ half's flag.
    unsafe { CyberpunkVR_RuntimeDiagnostics != 0 }
}

/// The view producer sub_140E2F330 (viewport, frame, context): the frame's size (its first two words) noted for the
/// size query and the readback's clamp it calls.
unsafe extern "C" fn view_producer(viewport: usize, frame: usize, context: usize) -> u64 {
    // SAFETY: the trampoline the install wrote, called with the engine's own arguments.
    let original: unsafe extern "C" fn(usize, usize, usize) -> u64 = unsafe { core::mem::transmute(VIEW_PRODUCER_ORIGINAL) };
    let size = read::<[u32; 2]>(frame).unwrap_or([0, 0]);
    let outer = VIEW_SIZE.replace(size);
    // SAFETY: as above.
    let result = unsafe { original(viewport, frame, context) };
    VIEW_SIZE.set(outer);
    result
}

/// From CvrPhotoClampDetour with the clamp's width and height: true skips the clamp (a capture's readback of exactly the
/// size its view renders at).
#[no_mangle]
pub unsafe extern "C" fn CvrPhotoClampSkip(width: *mut u32, height: *mut u32) -> bool {
    // SAFETY: the clamp's two operands, or null.
    let (Some(w), Some(h)) = (unsafe { width.as_ref() }, unsafe { height.as_ref() }) else {
        return false;
    };
    let [vw, vh] = VIEW_SIZE.get();
    let preserve = vw != 0 && vh != 0 && *w == vw && *h == vh;
    if preserve && diagnostics() {
        // SAFETY: an exported counter.
        unsafe { CyberpunkVR_PhotoCaptureClampOverrides.fetch_add(1, Ordering::Relaxed) };
    }
    preserve
}
/// From CvrPhotoSizeDetour after the native query: an active capture's size becomes the size its view renders at (the VR
/// window's outside the producer), so the producer renders it instead of waiting for a resize that never comes.
#[no_mangle]
pub unsafe extern "C" fn CvrPhotoSizePolicy(capture: usize, size: *mut [u32; 2], requested: bool) {
    if !requested || size.is_null() {
        return;
    }
    let (Some(active), Some(ty)) = (read::<u8>(capture + 0x1C0), read::<u32>(capture + 0x1C4)) else {
        return;
    };
    if active == 0 || ty == SAVEGAME_REQUEST {
        return;
    }
    let [w, h] = match VIEW_SIZE.get() {
        [w, h] if w != 0 && h != 0 => [w, h],
        // SAFETY: the C++ half's size queries.
        _ => unsafe { [GetForcedWindowWidth(), GetForcedWindowHeight()] },
    };
    // SAFETY: the query's out value, checked above.
    unsafe {
        if w != 0 && h != 0 && ((*size)[0] != w || (*size)[1] != h) {
            *size = [w, h];
            if diagnostics() {
                CyberpunkVR_PhotoCaptureSizeOverrides.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// The size query detoured, the 2.51 inlined readback clamp (`cmp r12d, 0F00h; ja +9` at exe+0xE30810) patched to a
/// relay into the clamp thunk.
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_photo_mode_capture_install() -> bool {
    let base = image_base();
    if base == 0 {
        return false;
    }
    let target = base + SIZE_QUERY_RVA;
    let mut size_bytes = [0u8; 19];
    if !read_bytes(target, &mut size_bytes) || size_bytes != SIZE_QUERY_BYTES {
        return false;
    }
    let site = base + CLAMP_SITE_RVA;
    let mut site_bytes = [0u8; 9];
    if !read_bytes(site, &mut site_bytes) || site_bytes != CLAMP_SITE_BYTES {
        return false;
    }
    let Some(relay) = allocate(site, 14) else { return false };
    let relative = relay as i64 - (site as i64 + 5);
    if relative < i32::MIN as i64 || relative > i32::MAX as i64 {
        return false;
    }
    let mut jump = [0u8; 14];
    jump[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    jump[6..].copy_from_slice(&(CvrPhotoClampDetour as *const () as u64).to_le_bytes());
    write_code(relay, &jump);
    CvrPhotoClampOriginal = base + CLAMP_BODY_RVA;
    CvrPhotoClampSkipTarget = base + CLAMP_SKIP_RVA;
    let detours = [
        Detour {
            name: "capture size query sub_140E321C0",
            target,
            absolute: true,
            detour: CvrPhotoSizeDetour as *const c_void,
            original: &raw mut CvrPhotoSizeOriginal,
            expect: None,
        },
        Detour {
            name: "view producer sub_140E2F330",
            target: VIEW_PRODUCER_RVA,
            absolute: false,
            detour: view_producer as *const c_void,
            original: &raw mut VIEW_PRODUCER_ORIGINAL,
            expect: Some(VIEW_PRODUCER_BYTES),
        },
    ];
    if install_chain("photo-mode-capture", &detours).is_err() {
        return false;
    }
    let mut after = [0xE8u8, 0, 0, 0, 0, 0x90, 0x90, 0x90, 0x90];
    after[1..5].copy_from_slice(&(relative as i32).to_le_bytes());
    if !patch_bytes(site, &after) {
        cvr_engine::hooks::uninstall_chain("photo-mode-capture");
        return false;
    }
    super::env::log("[photo-capture] captures at the view's size, readback-only clamp installed (2.51); native UI clamp untouched\n");
    true
}

// ---- PatchBuffer ----

static PATCH_BUFFER_HITS: AtomicU64 = AtomicU64::new(0);
/// rcx = dest, rdx = src, r8 = count.
#[no_mangle]
pub extern "C" fn OnPatchBufferCallback(_dest: *mut f32, _src: *mut f32, _count: usize) {
    PATCH_BUFFER_HITS.fetch_add(1, Ordering::Relaxed);
}
/// Off: the tracer constant is 0 (the registry reports it skipped).
#[no_mangle]
pub extern "C" fn cvr_hook_patch_buffer_wanted() -> bool {
    false
}
/// mov rax,rcx / lea r10,[rip+x] / cmp r8,0Fh: the callback, then the three with the LEA made absolute.
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_patch_buffer_install() -> bool {
    let pattern = b"\x48\x8B\xC1\x4C\x8D\x15\x00\x00\x00\x00\x49\x83\xF8\x0F";
    let Some(found) = find_pattern("Cyberpunk2077.exe", pattern, b"xxxxxx????xxxx") else {
        return false;
    };
    const REPLACE: usize = 14;
    let Some(tramp) = allocate(found, 512) else { return false };
    let lea = read::<i32>(found + 6).unwrap_or(0);
    let target = (found as i64 + 10 + lea as i64) as u64;
    let mut c = Code::new(tramp);
    c.volatile_call(4, &[], OnPatchBufferCallback as *const () as u64)
        .bytes(&[0x48, 0x8B, 0xC1]) // mov rax, rcx
        .bytes(&[0x49, 0xBA]) // mov r10, imm64
        .bytes(&target.to_le_bytes())
        .bytes(&[0x49, 0x83, 0xF8, 0x0F]) // cmp r8, 0Fh
        .jmp(found + REPLACE);
    c.commit();
    patch_jump(found, REPLACE, tramp);
    true
}
