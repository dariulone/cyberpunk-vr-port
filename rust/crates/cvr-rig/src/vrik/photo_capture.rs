//! PhotoModeCapture (formerly src/Hooks/PhotoModeCapture.cpp; the policy's C++ header stays for
//! tools/photo_capture_tests): a Photo Mode capture is taken at the size the VR view renders at, and its readback is not
//! clamped to 3840x2160 when it is exactly that size.
//!
//! IN 2.5 A CAPTURE RENDERS ONLY ONCE ITS VIEW HAS THE CAPTURE'S SIZE: the view producer (sub_1403D6EB0) compares the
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
use cvr_engine::trampoline::{allocate, patch_jump, Code};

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
pub static mut CvrPhotoSizeOriginal: *mut c_void = core::ptr::null_mut();
static mut VIEW_PRODUCER_ORIGINAL: *mut c_void = core::ptr::null_mut();

/// The capture's type (+1C4): the savegame screenshot (3) takes its own path, at the queried size and without a resize.
const SAVEGAME_REQUEST: u32 = 3;
/// The readback's call of the clamp returns here.
const READBACK_CLAMP_RETURN: usize = 0x20B5BE2;
const CLAMP_RVA: usize = 0x27FEB44;
const VIEW_PRODUCER_BYTES: &str = "48 8B C4 48 89 58 10 55 56 57 41 54 41 55 41 56 41 57";

thread_local! {
    /// The frame size of the view the producer on this thread is rendering ([0, 0] outside it).
    static VIEW_SIZE: Cell<[u32; 2]> = const { Cell::new([0, 0]) };
}

fn diagnostics() -> bool {
    // SAFETY: a plain read of the C++ half's flag.
    unsafe { CyberpunkVR_RuntimeDiagnostics != 0 }
}

/// The view producer sub_1403D6EB0 (viewport, frame, context): the frame's size (its first two words) noted for the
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

/// The size query detoured, the readback's clamp call pointed at a relay to the clamp thunk.
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_photo_mode_capture_install() -> bool {
    let pattern = b"\x48\x83\xEC\x28\x80\xB9\xC0\x01\x00\x00\x00\x4C\x8B\xCA\x74\x2B\x8B\x89\x10";
    let Some(target) = find_pattern("Cyberpunk2077.exe", pattern, &[b'x'; 19]) else {
        return false;
    };
    let base = image_base();
    let clamp = base + CLAMP_RVA;
    let call = base + READBACK_CLAMP_RETURN - 5;
    let mut clamp_bytes = [0u8; 16];
    let mut call_bytes = [0u8; 5];
    if !read_bytes(clamp, &mut clamp_bytes) || !read_bytes(call, &mut call_bytes) {
        return false;
    }
    let displacement = i32::from_le_bytes([call_bytes[1], call_bytes[2], call_bytes[3], call_bytes[4]]);
    if &clamp_bytes != b"\x81\x39\x00\x0F\x00\x00\x77\x08\x81\x3A\x70\x08\x00\x00\x76\x50"
        || call_bytes[0] != 0xE8
        || (base + READBACK_CLAMP_RETURN) as i64 + displacement as i64 != clamp as i64
    {
        return false;
    }
    let Some(relay) = allocate(call, 14) else { return false };
    let relative = relay as i64 - (call as i64 + 5);
    if relative < i32::MIN as i64 || relative > i32::MAX as i64 {
        return false;
    }
    let mut jump = [0u8; 14];
    jump[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    jump[6..].copy_from_slice(&(CvrPhotoClampDetour as *const () as u64).to_le_bytes());
    core::ptr::copy_nonoverlapping(jump.as_ptr(), relay as *mut u8, jump.len());
    FlushInstructionCache(GetCurrentProcess(), relay as *const c_void, 14);
    CvrPhotoClampOriginal = clamp;
    let detours = [
        Detour {
            name: "capture size query sub_1420B5AE0",
            target,
            absolute: true,
            detour: CvrPhotoSizeDetour as *const c_void,
            original: &raw mut CvrPhotoSizeOriginal,
            expect: None,
        },
        Detour {
            name: "view producer sub_1403D6EB0",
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
    let mut after = [0xE8u8, 0, 0, 0, 0];
    after[1..].copy_from_slice(&(relative as i32).to_le_bytes());
    let mut protection = 0u32;
    if VirtualProtect(call as *mut c_void, 5, 0x40, &mut protection) == 0 {
        cvr_engine::hooks::uninstall_chain("photo-mode-capture");
        return false;
    }
    core::ptr::copy_nonoverlapping(after.as_ptr(), call as *mut u8, 5);
    let mut ignored = 0u32;
    if VirtualProtect(call as *mut c_void, 5, protection, &mut ignored) == 0 {
        core::ptr::copy_nonoverlapping(call_bytes.as_ptr(), call as *mut u8, 5);
        VirtualProtect(call as *mut c_void, 5, protection, &mut ignored);
        FlushInstructionCache(GetCurrentProcess(), call as *const c_void, 5);
        cvr_engine::hooks::uninstall_chain("photo-mode-capture");
        return false;
    }
    FlushInstructionCache(GetCurrentProcess(), call as *const c_void, 5);
    super::env::log("[photo-capture] captures at the view's size, readback-only clamp call installed; native UI clamp untouched\n");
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
