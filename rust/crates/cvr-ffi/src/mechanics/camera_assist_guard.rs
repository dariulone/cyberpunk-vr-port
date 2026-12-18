//! Suppresses native CP2077 combat camera auto-aim, AimAssist magnetism/soft-lock, AimSnap,
//! free-gameplay `TargetingSystem::LookAt`, and target-entity `PlayerAdjust` camera rotation in VR.
//!
//! Root causes addressed:
//! 1. Vanilla CP2077 startup bug: `gameaimAssistAimAssist` constructs with `AimAssistConfigPreset_Default`
//!    (`sub_142453B40` / `sub_140127130`), while `AimAssistSettingsListener.m_currentConfig` defaults to `0`
//!    (`AimAssistSettingConfig.Default`), causing `PlayerPuppet.ApplyAimAssistSettings(Default)` to early-return
//!    without ever applying `AimAssistConfigPreset_Off`. Because VR emulates an XInput gamepad
//!    (`isUsingGamepad == true`) and `AimAssist.DefaultTargetFilters` filters for `Att_Hostile`, the moment
//!    combat starts enemies flip hostile and `AimAssistMagnetism_Default` (`disableWithNoInput = False`) +
//!    `AimAssistAimSnap_Default` (`maxDuration = 2.0s`) yank `PhysicalMoveController + 0x9C` ->
//!    `CyberpunkVR_BodyTrackingYawRad` -> VR headset yaw toward the enemy for 1-2 seconds.
//! 2. `TargetingSystem::LookAt` (`StartLookAt` / `ApplyLookAt`) ignores all user AimAssist/AimSnap settings
//!    (combat callers: `AdjustPlayerPosition`, `EvaluateAimSnap` `PerfectAim`, `RotateCameraToFinisherTarget`,
//!    `EnableLockOnTarget`, `LookAtTargetExecutor`, `ActivateFocusedShootingAim`).
//! 3. `PlayerAdjust::Update` (`AdjustTransformWithDurations`, `sub_143A4ADF0`) writes per-frame yaw delta toward
//!    a target entity directly to `[PhysicalMoveController + 0x9C]` (`0x3A4AFD8`) during its rotation phase.
//!
//! Quest/cutscene `LookAt` and workspot alignments (`scene_tier >= 2`, braindance, vehicles, device takeovers,
//! `VRSceneOwnsBody`) remain intact, and `PlayerAdjust` keeps its position-translation phase untouched.
use super::belt::{native, player};
use super::lobby_rtti::{self as rt, A};
use super::menu_rt::tdb;
use crate::script_hooks::{Call, HookFn, Kind};
use core::ffi::c_void;
use cvr_host::log;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};

// CP2077 2.51 verified RVAs and prologues (checked before patching).
const APPLY_AIM_ASSIST_RVA: usize = 0x245_5C20;
const APPLY_AIM_ASSIST_PROLOGUE: &str = "48 8B C4 4C 89 48 20 4C 89 40 18 48 89 50 10";

const START_AIM_SNAP_RVA: usize = 0x245_7080;
const START_AIM_SNAP_PROLOGUE: &str = "48 89 5C 24 18 57 48 81 EC 20 01 00 00";

const START_LOOK_AT_RVA: usize = 0x245_7250;
const START_LOOK_AT_PROLOGUE: &str = "48 89 5C 24 08 48 89 74 24 10 57 48 83 EC 20";

const APPLY_LOOK_AT_RVA: usize = 0x245_4EC0;
const APPLY_LOOK_AT_PROLOGUE: &str = "48 89 5C 24 10 48 89 6C 24 18 48 89 74 24 20 41 56 48 83 EC 50";

const PLAYER_ADJUST_UPDATE_RVA: usize = 0x3A4_ADF0;
const PLAYER_ADJUST_UPDATE_PROLOGUE: &str = "48 8B C4 48 89 58 10 48 89 78 18 55 48 8D 68 C8";

const AIM_ASSIST_OFF_PRESET: &str = "AimAssist.AimAssistConfigPreset_Off";

#[allow(non_upper_case_globals)]
extern "C" {
    static g_sceneTier: AtomicI32;
    static g_bdActive: AtomicI32;
    static g_isInVehicle: AtomicBool;
}

type ApplyAimAssistFn = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
type StartAimSnapFn = unsafe extern "C" fn(usize) -> usize;
type StartLookAtFn = unsafe extern "C" fn(usize, usize) -> usize;
type ApplyLookAtFn = unsafe extern "C" fn(usize, *mut f32, *mut f32, usize, usize);
type PlayerAdjustUpdateFn = unsafe extern "C" fn(usize, f32);

static mut ORIG_APPLY_AIM_ASSIST: *mut c_void = core::ptr::null_mut();
static mut ORIG_START_AIM_SNAP: *mut c_void = core::ptr::null_mut();
static mut ORIG_START_LOOK_AT: *mut c_void = core::ptr::null_mut();
static mut ORIG_APPLY_LOOK_AT: *mut c_void = core::ptr::null_mut();
static mut ORIG_PLAYER_ADJUST_UPDATE: *mut c_void = core::ptr::null_mut();

static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
static SCENE_OWNS_BODY: AtomicBool = AtomicBool::new(false);
static LAST_PLAYER: AtomicUsize = AtomicUsize::new(0);

static CNT_APPLY_AIM_ASSIST: AtomicU64 = AtomicU64::new(0);
static CNT_START_AIM_SNAP: AtomicU64 = AtomicU64::new(0);
static CNT_START_LOOK_AT: AtomicU64 = AtomicU64::new(0);
static CNT_APPLY_LOOK_AT: AtomicU64 = AtomicU64::new(0);
static CNT_PLAYER_ADJUST_ROT: AtomicU64 = AtomicU64::new(0);
static CNT_SCRIPT_CONFIG_OFF: AtomicU64 = AtomicU64::new(0);
static CNT_SCRIPT_SNAP_SKIP: AtomicU64 = AtomicU64::new(0);
static CNT_SCRIPT_FINISHER_SKIP: AtomicU64 = AtomicU64::new(0);
static CNT_SCRIPT_EXEC_SKIP: AtomicU64 = AtomicU64::new(0);

#[inline]
fn free_gameplay_policy(session: bool, scene_tier: i32, bd_active: i32, in_vehicle: bool, takeover_ctx: i32, scene_owns_body: bool) -> bool {
    session
        && scene_tier <= 1
        && bd_active == 0
        && !in_vehicle
        && (takeover_ctx & 2) == 0
        && !scene_owns_body
}

#[inline]
fn is_free_gameplay() -> bool {
    let session = cvr_xr::events::session_running();
    // SAFETY: plain Rust-exported atomics in cvr-render::vrcore_exports.
    let (tier, bd, veh) = unsafe {
        (
            g_sceneTier.load(Ordering::Relaxed),
            g_bdActive.load(Ordering::Relaxed),
            g_isInVehicle.load(Ordering::Relaxed),
        )
    };
    let takeover = super::force_fpp::CONTEXT.load(Ordering::Relaxed);
    let scene_body = SCENE_OWNS_BODY.load(Ordering::Relaxed);
    free_gameplay_policy(session, tier, bd, veh, takeover, scene_body)
}

unsafe extern "C" fn detour_apply_aim_assist(this: usize, a2: usize, a3: usize, a4: usize) -> usize {
    if cvr_xr::events::session_running() {
        let n = CNT_APPLY_AIM_ASSIST.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            log!("[CameraAssistGuard] suppressed native AimAssist::ApplyAimAssist in VR\n");
        }
        return 0;
    }
    let orig = unsafe { core::mem::transmute::<*mut c_void, ApplyAimAssistFn>(ORIG_APPLY_AIM_ASSIST) };
    unsafe { orig(this, a2, a3, a4) }
}

unsafe extern "C" fn detour_start_aim_snap(this: usize) -> usize {
    if cvr_xr::events::session_running() {
        let n = CNT_START_AIM_SNAP.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            log!("[CameraAssistGuard] suppressed native AimAssist::StartAimSnap in VR\n");
        }
        return 0;
    }
    let orig = unsafe { core::mem::transmute::<*mut c_void, StartAimSnapFn>(ORIG_START_AIM_SNAP) };
    unsafe { orig(this) }
}

unsafe extern "C" fn detour_start_look_at(this: usize, req: usize) -> usize {
    if is_free_gameplay() {
        let n = CNT_START_LOOK_AT.fetch_add(1, Ordering::Relaxed);
        if n < 5 {
            log!("[CameraAssistGuard] suppressed native AimAssist::StartLookAt in free VR gameplay (#{})\n", n + 1);
        }
        return 0;
    }
    let orig = unsafe { core::mem::transmute::<*mut c_void, StartLookAtFn>(ORIG_START_LOOK_AT) };
    unsafe { orig(this, req) }
}

unsafe extern "C" fn detour_apply_look_at(this: usize, delta: *mut f32, dt: *mut f32, a4: usize, a5: usize) {
    if is_free_gameplay() {
        let n = CNT_APPLY_LOOK_AT.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            log!("[CameraAssistGuard] suppressed native AimAssist::ApplyLookAt in free VR gameplay\n");
        }
        return;
    }
    let orig = unsafe { core::mem::transmute::<*mut c_void, ApplyLookAtFn>(ORIG_APPLY_LOOK_AT) };
    unsafe { orig(this, delta, dt, a4, a5) }
}

unsafe extern "C" fn detour_player_adjust_update(this: usize, dt: f32) {
    if this != 0 && is_free_gameplay() {
        // In CP2077 2.51 `PlayerAdjust::Update` (sub_143A4ADF0):
        //   +0x70 = rotationDuration (f32)
        //   +0x80 = target entity handle pointer (non-null for enemy/target adjustments)
        //   +0x100 = rotationElapsed (f32); values < 0.0 (-1.0f sentinel) skip rotation and jump straight
        //            to the position-translation phase at +0x104.
        if let (Some(rot_elapsed), Some(rot_dur), Some(target)) = (
            cvr_engine::code::read::<f32>(this.wrapping_add(0x100)),
            cvr_engine::code::read::<f32>(this.wrapping_add(0x70)),
            cvr_engine::code::read::<usize>(this.wrapping_add(0x80)),
        ) {
            if rot_elapsed >= 0.0 && rot_dur > 0.0 && target != 0 {
                if cvr_engine::code::write::<f32>(this.wrapping_add(0x100), -1.0) {
                    let n = CNT_PLAYER_ADJUST_ROT.fetch_add(1, Ordering::Relaxed);
                    if n < 5 {
                        log!(
                            "[CameraAssistGuard] skipped PlayerAdjust target camera rotation (dur={rot_dur:.2}s, #{})\n",
                            n + 1
                        );
                    }
                }
            }
        }
    }
    let orig = unsafe { core::mem::transmute::<*mut c_void, PlayerAdjustUpdateFn>(ORIG_PLAYER_ADJUST_UPDATE) };
    unsafe { orig(this, dt) }
}

fn ensure_native_hooks() {
    if HOOKS_INSTALLED.swap(true, Ordering::AcqRel) || !cvr_engine::game_build::supported() {
        return;
    }
    let base = cvr_engine::code::image_base();
    if base == 0 {
        return;
    }
    let specs: [(&str, usize, &str, *const c_void, *mut *mut c_void); 5] = [
        (
            "AimAssist::ApplyAimAssist",
            base + APPLY_AIM_ASSIST_RVA,
            APPLY_AIM_ASSIST_PROLOGUE,
            detour_apply_aim_assist as *const c_void,
            core::ptr::addr_of_mut!(ORIG_APPLY_AIM_ASSIST),
        ),
        (
            "AimAssist::StartAimSnap",
            base + START_AIM_SNAP_RVA,
            START_AIM_SNAP_PROLOGUE,
            detour_start_aim_snap as *const c_void,
            core::ptr::addr_of_mut!(ORIG_START_AIM_SNAP),
        ),
        (
            "AimAssist::StartLookAt",
            base + START_LOOK_AT_RVA,
            START_LOOK_AT_PROLOGUE,
            detour_start_look_at as *const c_void,
            core::ptr::addr_of_mut!(ORIG_START_LOOK_AT),
        ),
        (
            "AimAssist::ApplyLookAt",
            base + APPLY_LOOK_AT_RVA,
            APPLY_LOOK_AT_PROLOGUE,
            detour_apply_look_at as *const c_void,
            core::ptr::addr_of_mut!(ORIG_APPLY_LOOK_AT),
        ),
        (
            "PlayerAdjust::Update",
            base + PLAYER_ADJUST_UPDATE_RVA,
            PLAYER_ADJUST_UPDATE_PROLOGUE,
            detour_player_adjust_update as *const c_void,
            core::ptr::addr_of_mut!(ORIG_PLAYER_ADJUST_UPDATE),
        ),
    ];
    let mut detours = Vec::with_capacity(specs.len());
    for (name, addr, pat_str, detour, original) in specs {
        let Some(pat) = cvr_engine::code::Pattern::parse(pat_str) else { continue };
        if !cvr_engine::code::expect(addr, &pat) {
            log!("[CameraAssistGuard] prologue mismatch for {name} at {addr:016X}\n");
            continue;
        }
        detours.push(cvr_engine::hooks::Detour {
            name,
            target: addr,
            absolute: true,
            detour,
            original,
            expect: None,
        });
    }
    if detours.is_empty() {
        return;
    }
    // SAFETY: verified CP2077 2.51 function prologues.
    match unsafe { cvr_engine::hooks::install_chain("vr-camera-assist-guard", &detours) } {
        Ok(_) => log!("[CameraAssistGuard] installed {} native guard hook(s)\n", detours.len()),
        Err(e) => log!("[CameraAssistGuard] native hook install failed: {e:?}\n"),
    }
}

fn force_aim_assist_off(pl: &Handle) {
    if pl.is_null() {
        return;
    }
    let ts = super::game_system("GetTargetingSystem");
    if ts.is_null() {
        return;
    }
    rt::call(&ts, "SetAimAssistConfig", &[A::H(pl), A::Name(tdb(AIM_ASSIST_OFF_PRESET))]);
    CNT_SCRIPT_CONFIG_OFF.fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------- script hooks (reds_hooks.rs)

fn apply_aim_assist_settings(call: &mut Call) {
    if !cvr_xr::events::session_running() {
        return;
    }
    let pl = call.this();
    force_aim_assist_off(&pl);
    call.skip();
}

fn suppress_eval_aim_snap(call: &mut Call) {
    if !cvr_xr::events::session_running() {
        return;
    }
    CNT_SCRIPT_SNAP_SKIP.fetch_add(1, Ordering::Relaxed);
    call.skip();
}

fn suppress_finisher_camera_rot(call: &mut Call) {
    if !cvr_xr::events::session_running() {
        return;
    }
    CNT_SCRIPT_FINISHER_SKIP.fetch_add(1, Ordering::Relaxed);
    call.skip();
}

fn suppress_look_at_executor(call: &mut Call) {
    if !is_free_gameplay() {
        return;
    }
    CNT_SCRIPT_EXEC_SKIP.fetch_add(1, Ordering::Relaxed);
    call.set_result_bool(true);
    call.skip();
}

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 4] = [
    ("PlayerPuppet", "ApplyAimAssistSettings", Kind::Override, apply_aim_assist_settings),
    ("AimingStateEvents", "EvaluateAimSnap", Kind::Override, suppress_eval_aim_snap),
    ("MeleeAttackGenericEvents", "RotateCameraToFinisherTarget", Kind::Override, suppress_finisher_camera_rot),
    ("LookAtTargetExecutor", "Process", Kind::Override, suppress_look_at_executor),
];

// ---------------------------------------------------------------- per-frame tick & cleanup

pub(super) fn tick() {
    ensure_native_hooks();
    let owns_body = native::<bool>("VRSceneOwnsBody", &[]) == Some(true);
    SCENE_OWNS_BODY.store(owns_body, Ordering::Relaxed);

    if !cvr_xr::events::session_running() {
        return;
    }
    let pl = player();
    let ptr = pl.instance as usize;
    if ptr != 0 && LAST_PLAYER.swap(ptr, Ordering::AcqRel) != ptr {
        // Apply AimAssistConfigPreset_Off immediately for every newly attached player instance,
        // fixing the vanilla startup bug where ApplyAimAssistSettings(Default) early-returns.
        force_aim_assist_off(&pl);
        log!("[CameraAssistGuard] forced AimAssistConfigPreset_Off on player {ptr:#x}\n");
    }
}

pub(super) fn detach() {
    LAST_PLAYER.store(0, Ordering::Release);
    SCENE_OWNS_BODY.store(false, Ordering::Release);
}

pub(super) fn dev_status() -> String {
    format!(
        "hooks={} free_play={} apply_aa={} start_snap={} start_look={} apply_look={} adj_rot={} cfg_off={} snap_skip={} fin_skip={} exec_skip={}",
        HOOKS_INSTALLED.load(Ordering::Relaxed),
        is_free_gameplay(),
        CNT_APPLY_AIM_ASSIST.load(Ordering::Relaxed),
        CNT_START_AIM_SNAP.load(Ordering::Relaxed),
        CNT_START_LOOK_AT.load(Ordering::Relaxed),
        CNT_APPLY_LOOK_AT.load(Ordering::Relaxed),
        CNT_PLAYER_ADJUST_ROT.load(Ordering::Relaxed),
        CNT_SCRIPT_CONFIG_OFF.load(Ordering::Relaxed),
        CNT_SCRIPT_SNAP_SKIP.load(Ordering::Relaxed),
        CNT_SCRIPT_FINISHER_SKIP.load(Ordering::Relaxed),
        CNT_SCRIPT_EXEC_SKIP.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_gameplay_policy_guards_combat_and_preserves_scenes() {
        // On-foot Tier 1 VR gameplay -> suppress combat LookAt/PlayerAdjust rotation.
        assert!(free_gameplay_policy(true, 1, 0, false, 0, false));
        assert!(free_gameplay_policy(true, 0, 0, false, 0, false));
        // Flatscreen / no XR session -> never suppress.
        assert!(!free_gameplay_policy(false, 1, 0, false, 0, false));
        // Quest Tier 2 / cutscene Tier 3+ -> preserve native LookAt / workspot alignment.
        assert!(!free_gameplay_policy(true, 2, 0, false, 0, false));
        assert!(!free_gameplay_policy(true, 3, 0, false, 0, false));
        // Braindance, vehicle, device takeover, or scene owning body -> preserve.
        assert!(!free_gameplay_policy(true, 1, 1, false, 0, false));
        assert!(!free_gameplay_policy(true, 1, 0, true, 0, false));
        assert!(!free_gameplay_policy(true, 1, 0, false, 2, false));
        assert!(!free_gameplay_policy(true, 1, 0, false, 0, true));
    }
}
