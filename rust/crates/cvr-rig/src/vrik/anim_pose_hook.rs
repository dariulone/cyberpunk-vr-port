//! The animation pose-apply hook (formerly src/Hooks/AnimPose.cpp): the engine's apply first, then the player's work
//! (pose_hook.rs's cvr_anim_pose_apply) inside an SEH frame (cvr-engine's native/seh.c) with the player-state lock it
//! may leave held released afterwards, then the mirror double. Installed when script asks (the InstallVRAnimPoseHook
//! native, through cvr_cpp_install_anim_pose_hook), not at boot.
//!
//! With it (main's 0aa233e0a), an animated object's update: the object and its pose descriptor are this thread's scope
//! while the update runs, so a pose pass knows whose object it is (the Osprey's hinge, optic_hinge.rs). And the NPC
//! grips' completed pose (npc_grip.rs, main's NpcArmGrip): the final LocalToModel of that object's own descriptor --
//! told by its return address, the one call that comes after all its graph controllers -- or, when that call did not
//! come, the update's return.

use core::ffi::c_void;
use core::ptr::null_mut;

#[allow(non_snake_case)]
unsafe extern "system" {
    fn MH_Initialize() -> i32;
    fn MH_CreateHook(target: *mut c_void, detour: *mut c_void, original: *mut *mut c_void) -> i32;
    fn MH_EnableHook(target: *mut c_void) -> i32;
    fn MH_DisableHook(target: *mut c_void) -> i32;
    fn MH_RemoveHook(target: *mut c_void) -> i32;
}
unsafe extern "C" {
    /// cpp_services.rs: g_PlayerPoseStateLock released (taken by the work).
    fn cvr_cpp_pose_unlock();
}
const MH_OK: i32 = 0;
/// 2.5: the animation pose-apply.
const ANIM_POSE_RVA: usize = 0x38A_C3B0;

/// 2.51: an animated object's update, its entry verified with the pose-copy target.
const ANIM_OBJECT_UPDATE_RVA: usize = 0x38A_6360;
const ANIM_OBJECT_UPDATE_ENTRY: [u8; 7] = [0x48, 0x8B, 0xC4, 0x55, 0x56, 0x41, 0x56];
/// The function's own bytes at +16, past any jump another plugin's hook writes over its entry.
const ANIM_OBJECT_UPDATE_BODY: [u8; 12] = [0xEC, 0x90, 0x06, 0x00, 0x00, 0x48, 0x89, 0x58, 0x18, 0x45, 0x33, 0xF6];
/// 2.51: a pose descriptor's local-to-model conversion, and the return address of its call at the end of an object's
/// update (the same conversion also resets an object at the START of its update).
const POSE_LOCAL_TO_MODEL_RVA: usize = 0x38B_5130;
const POSE_LOCAL_TO_MODEL_ENTRY: [u8; 6] = [0x48, 0x83, 0xEC, 0x38, 0x4C, 0x8B];
const POSE_LOCAL_TO_MODEL_BODY: [u8; 12] = [0x4C, 0x8B, 0xD9, 0x8B, 0x79, 0x0C, 0x85, 0xFF, 0x0F, 0x84, 0x74, 0x01];
const BODY_AT: usize = 16;
const COMPLETED_CONVERSION_RETURN_RVA: usize = 0x38A_714F;

/// The engine's own apply, written by the install.
static mut ORIGINAL: *mut c_void = null_mut();
type AnimPose = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, u32) -> *mut c_void;
/// The engine's own object update.
static mut ORIGINAL_OBJECT_UPDATE: *mut c_void = null_mut();
type ObjectUpdate = unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize;
/// The engine's own conversion.
static mut ORIGINAL_LOCAL_TO_MODEL: *mut c_void = null_mut();
static COMPLETED_CONVERSION_RETURN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

thread_local! {
    /// The animated object whose update this thread runs, its pose descriptor (object+0x18), and whether its completed
    /// conversion has been seen.
    static OBJECT_SCOPE: core::cell::Cell<(usize, usize, bool)> = const { core::cell::Cell::new((0, 0, false)) };
}
/// The object scope of the pass running on this thread: (object, its descriptor), or zeros outside an object update.
pub fn object_scope() -> (usize, usize) {
    let (object, descriptor, _) = OBJECT_SCOPE.with(|c| c.get());
    (object, descriptor)
}
/// Hooked_AnimObjectUpdate: the object and its descriptor this thread's scope for the update (the previous restored);
/// the NPC grips told the object is done when its completed conversion did not tell them already.
unsafe extern "C" fn hooked_anim_object_update(object: *mut c_void, context: *mut c_void) -> usize {
    // SAFETY: written by the install before the hook was enabled.
    let original: ObjectUpdate = unsafe { core::mem::transmute(ORIGINAL_OBJECT_UPDATE) };
    let descriptor = cvr_engine::code::read::<usize>(object as usize + 0x18).unwrap_or(0);
    let previous = OBJECT_SCOPE.with(|c| c.replace((object as usize, descriptor, false)));
    // SAFETY: the engine's own call.
    let result = unsafe { original(object, context) };
    let (_, _, converted) = OBJECT_SCOPE.with(|c| c.get());
    if !converted {
        super::npc_grip::object_updated(object as usize);
        super::vehicle_doors::pose_completed(descriptor);
        super::sling_carry::pose_completed(descriptor, false);
    }
    OBJECT_SCOPE.with(|c| c.set(previous));
    result
}
type LocalToModel = unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize;
// Hooked_PoseLocalToModel's entry: the caller's return address (main's _ReturnAddress()) handed to the work as its third
// argument, and a jump, so the work returns straight to the caller.
core::arch::global_asm!(
    ".globl cvr_pose_local_to_model_detour",
    "cvr_pose_local_to_model_detour:",
    "mov r8, [rsp]",
    "jmp {work}",
    work = sym pose_local_to_model,
);
unsafe extern "C" {
    fn cvr_pose_local_to_model_detour();
}
/// Hooked_PoseLocalToModel: only the verified final call of the scope's own descriptor has completed all graph
/// controllers -- the NPC grips solved on it, before the engine converts it.
unsafe extern "C" fn pose_local_to_model(descriptor: *mut c_void, rig: *mut c_void, returns_to: usize) -> usize {
    let (object, scope_descriptor, converted) = OBJECT_SCOPE.with(|c| c.get());
    if object != 0
        && descriptor as usize == scope_descriptor
        && returns_to == COMPLETED_CONVERSION_RETURN.load(core::sync::atomic::Ordering::Relaxed)
    {
        super::body_pose::before_conversion(descriptor as usize, rig as usize);
        super::npc_grip::pose_completed(descriptor as usize, true);
        super::vehicle_doors::pose_completed(descriptor as usize);
        super::sling_carry::pose_completed(descriptor as usize, true);
        if !converted {
            OBJECT_SCOPE.with(|c| c.set((object, scope_descriptor, true)));
        }
    }
    // SAFETY: written by the install before the hook was enabled; the engine's own call.
    let original: LocalToModel = unsafe { core::mem::transmute(ORIGINAL_LOCAL_TO_MODEL) };
    unsafe { original(descriptor, rig) }
}

/// Hooked_AnimPoseApply: the engine's apply, the guarded work (a fault in it ends it, the lock it held released), then
/// the mirror double over the pose's bone and track buffers.
unsafe extern "C" fn hooked_anim_pose_apply(a1: *mut c_void, a2: *mut c_void, a3: *mut c_void, a4: u32) -> *mut c_void {
    // SAFETY: written by the install before the hook was enabled.
    let original: AnimPose = unsafe { core::mem::transmute(ORIGINAL) };
    // SAFETY: the engine's own call.
    let result = unsafe { original(a1, a2, a3, a4) };
    let mut locked = false;
    // SAFETY: the work's arguments; a fault inside it ends the call.
    let _ = unsafe {
        cvr_engine::code::guarded_call4(
            super::pose_hook::cvr_anim_pose_apply as *const () as usize,
            a1,
            a2,
            a4 as usize as *mut c_void,
            (&raw mut locked).cast(),
        )
    };
    if locked {
        // SAFETY: taken by this thread's work.
        unsafe { cvr_cpp_pose_unlock() };
    }
    if !super::vrik_arming::VRIK_MirrorDoubleActive() {
        return result;
    }
    // poseDesc = a2[7]; its bone buffer [0], track buffer [3] and slot count (+8), each read where a fault ends it.
    use cvr_engine::code::read;
    let Some(desc) = read::<usize>(a2 as usize + 7 * 8).filter(|&d| d != 0) else { return result };
    let (Some(bones), Some(tracks), Some(slots)) = (read::<usize>(desc), read::<usize>(desc + 3 * 8), read::<u32>(desc + 8))
    else {
        return result;
    };
    if bones != 0 && tracks != 0 {
        // SAFETY: the pose's buffers; a fault inside the pass ends it.
        let _ = unsafe {
            cvr_engine::code::guarded_call4(
                super::vrik_arming::VRIK_MirrorDoublePass as *const () as usize,
                bones as *mut c_void,
                tracks as *mut c_void,
                slots as usize as *mut c_void,
                null_mut(),
            )
        };
    }
    result
}

/// Where the code at `address` goes when it begins with a jump (a hook's E9 or FF 25), followed through its relays;
/// None when it is not a jump or does not end in readable code.
fn jump_target(address: usize) -> Option<usize> {
    use cvr_engine::code::read;
    let mut at = address;
    for hop in 0..8 {
        at = match read::<[u8; 2]>(at)? {
            [0xE9, _] => (at + 5).wrapping_add_signed(read::<i32>(at + 1)? as isize),
            [0xFF, 0x25] => read::<usize>((at + 6).wrapping_add_signed(read::<i32>(at + 2)? as isize))?,
            _ if hop == 0 => return None,
            _ => return Some(at),
        };
    }
    None
}
/// The file name of the module `address` is in.
fn module_at(address: usize) -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT};
    let mut module = null_mut();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut path = [0u16; 512];
    // SAFETY: an address looked up and a path read into a buffer of the length given.
    let n = unsafe {
        if GetModuleHandleExW(flags, address as *const u16, &mut module) == 0 || module.is_null() {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    let path = String::from_utf16_lossy(&path[..n.min(path.len())]);
    path.rsplit('\\').next().map(str::to_string).filter(|f| !f.is_empty())
}
/// An engine function the auxiliary hooks take: its own entry, or another plugin's hook on it -- a jump into a loaded
/// module over a function whose body is the expected one. MinHook goes over such a jump (its trampoline calls on into
/// that hook), as the player's hook does already. Refused there, every AMM player (its AppearanceRuntimePlugin holds
/// both functions) was left without the object scope: the reload's rig writes went to every copy of the gun (the
/// Malorian's slide, held, stood beside the gun in another copy's place), the NPC grips and the car doors had no
/// completed pose (2026-11-29).
fn hookable(target: usize, entry: &[u8], body: &[u8], what: &str) -> bool {
    let mut have = vec![0u8; entry.len()];
    if !cvr_engine::code::read_bytes(target, &mut have) {
        return false;
    }
    if have == entry {
        return true;
    }
    let mut own = vec![0u8; body.len()];
    let body_ok = cvr_engine::code::read_bytes(target + BODY_AT, &mut own) && own == body;
    let Some(owner) = jump_target(target).filter(|_| body_ok).and_then(module_at) else {
        super::env::log(&format!("[npcgrip] {what}: its entry is changed and not by a hook known to chain\n"));
        return false;
    };
    super::env::log(&format!("[npcgrip] {what}: hooked by {owner}, chained over it\n"));
    true
}

/// Install the player's pose-apply hook. The auxiliary hooks are left out when an engine function they use is not the
/// one this was written for.
#[no_mangle]
pub extern "C" fn cvr_cpp_install_anim_pose_hook() -> bool {
    static INSTALLED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut installed = INSTALLED.lock().unwrap_or_else(|p| p.into_inner());
    if !*installed {
        *installed = install();
    }
    *installed
}

fn install() -> bool {
    let name: Vec<u16> = "Cyberpunk2077.exe".encode_utf16().chain(Some(0)).collect();
    // SAFETY: a terminated name.
    let module = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return false;
    }
    let player = [(
        (module as usize + ANIM_POSE_RVA) as *mut c_void,
        hooked_anim_pose_apply as *const () as *mut c_void,
        (&raw mut ORIGINAL).cast(),
    )];
    if !install_sites(&player) {
        super::env::log("[vrik] player pose apply hook failed\n");
        return false;
    }
    super::env::log("[vrik] player pose apply hook active\n");

    let object_target = (module as usize + ANIM_OBJECT_UPDATE_RVA) as *mut c_void;
    let conversion_target = (module as usize + POSE_LOCAL_TO_MODEL_RVA) as *mut c_void;
    let object_ok = hookable(object_target as usize, &ANIM_OBJECT_UPDATE_ENTRY, &ANIM_OBJECT_UPDATE_BODY, "the animated object's update");
    let conversion_ok = hookable(conversion_target as usize, &POSE_LOCAL_TO_MODEL_ENTRY, &POSE_LOCAL_TO_MODEL_BODY, "the pose's model conversion");
    if !object_ok || !conversion_ok {
        super::env::log("[npcgrip] auxiliary pose hooks skipped: an engine entry is already changed\n");
        return true;
    }

    COMPLETED_CONVERSION_RETURN.store(module as usize + COMPLETED_CONVERSION_RETURN_RVA, core::sync::atomic::Ordering::Relaxed);
    let auxiliary = [
        (object_target, hooked_anim_object_update as *const () as *mut c_void, (&raw mut ORIGINAL_OBJECT_UPDATE).cast()),
        (conversion_target, cvr_pose_local_to_model_detour as *const () as *mut c_void, (&raw mut ORIGINAL_LOCAL_TO_MODEL).cast()),
    ];
    if install_sites(&auxiliary) {
        super::env::log("[npcgrip] complete object pose hook active after all native graph controllers\n");
    } else {
        super::env::log("[npcgrip] auxiliary pose hooks failed\n");
    }
    true
}

type HookSite = (*mut c_void, *mut c_void, *mut *mut c_void);

fn install_sites(sites: &[HookSite]) -> bool {
    // SAFETY: MinHook on the engine's functions (initialising it is a no-op when done).
    unsafe {
        MH_Initialize();
        for (i, &(target, detour, original)) in sites.iter().enumerate() {
            if MH_CreateHook(target, detour, original) != MH_OK {
                for &(created, _, _) in &sites[..i] {
                    MH_RemoveHook(created);
                }
                return false;
            }
        }
        if sites.iter().any(|&(target, _, _)| MH_EnableHook(target) != MH_OK) {
            for &(target, _, _) in sites {
                MH_DisableHook(target);
                MH_RemoveHook(target);
            }
            return false;
        }
    }
    true
}
