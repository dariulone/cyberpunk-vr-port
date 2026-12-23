//! WeaponAim (formerly src/Hooks/WeaponAim.cpp): the native hitscan from the muzzle, and the two engine functions the
//! camera code needs this family to own.
//!
//!   PhysicalRay   gameEffectObjectProvider_PhysicalRay::Execute's origin and forward: bullets from the muzzle, along
//!                 the barrel, the sight line with the eye on a sight, the left gun of two, the hitscan hand recoil, and
//!                 the cast ray published back into the shot's shared data. The shot path itself.
//!   0x5E3530      a transform copy the camera pose bookkeeping (Camera/PoseIdentity) follows across.
//!   0x24F79A0      the targeting update: re-aimed at the device camera the player looks through, and the head gaze
//!                 centred on the binocular view, after the engine's own update.
//!
//! The long notes on every decision (whose ray it is, the check order that once cost 50 fps near turrets, the cone
//! centre, one shot one impact) are at the C++ original's lines; this port keeps the decisions and their order.
use super::env::g_pSharedHands;
use super::pose_identity::{cvr_pose_capture, cvr_pose_transfer, PoseReceipt};
use super::roomscale_move::cvr_roomscale_player_identity;
use core::ffi::c_void;
use cvr_body::cmath::{atan2, hypot, sqrt};
use cvr_engine::code::{image_base, read, read_bytes};
use cvr_engine::hooks::{install_chain, Detour};
use cvr_engine::trampoline::{allocate, patch_bytes, write_code};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

const TARGETING_UPDATE: usize = 0x24F79A0;
const POSE_COPY: usize = 0x5E3530;
/// 2.51 SmartGunHandler::Update(this, dt) and SmartGunHandler::UpdateLockTimers(this, targets, dt).
const SMART_GUN_UPDATE: usize = 0x254B270;
const SMART_GUN_UPDATE_EXPECT: &str = "48 89 4C 24 08 55 53 41 54 41 55";
const SMART_GUN_UPDATE_LOCK_TIMERS: usize = 0x254D8E0;
const SMART_GUN_UPDATE_LOCK_TIMERS_EXPECT: &str = "48 89 74 24 18 48 89 7C 24 20 41 56 48 83 EC 50";
/// SmartGunHandler EulerAngles (roll=0, pitch=+4, yaw=+8) for Hip/ADS Targetable & Locking rectangles (degrees).
const SMART_ANGLE_OFFSETS: [usize; 8] = [
    68,  // Hip Targetable Pitch (+0x44)
    72,  // Hip Targetable Yaw   (+0x48)
    80,  // Hip Locking Pitch    (+0x50)
    84,  // Hip Locking Yaw      (+0x54)
    124, // ADS Targetable Pitch (+0x7C)
    128, // ADS Targetable Yaw   (+0x80)
    136, // ADS Locking Pitch    (+0x88)
    140, // ADS Locking Yaw      (+0x8C)
];
const SMART_ANGLE_MAX_DEG: f32 = 35.0;
/// `SmartGunHandler + 0xE8` (`SmartGunSpreadMultiplier`, read by `Attack_Projectile::StartAttack` @ `0x14242BEF0`):
/// vanilla multiplies `AngleDistance(HMD_camFwd, VR_projFwd)` by this value directly into world-space target
/// displacement (`Sidewinder_Default` / `Shingen` / `Dian` have `5.0`, throwing locked bullets 1.7-3.5m off target
/// whenever the VR barrel points away from HMD gaze!). Clamping to `<= 0.08` matches `Divided We Stand` (`0.1`)
/// and keeps locked VR shots homing accurately even when hip-firing off-gaze.
const SMART_SPREAD_MULT_OFFSET: usize = 0xE8;
const SMART_VR_MAX_SPREAD_MULT: f32 = 0.08;
const SMART_TARGET_STRIDE: usize = 80;
const SMART_STATE_VISIBLE: u32 = 1;
const SMART_STATE_TARGETABLE: u32 = 2;
const SMART_STATE_LOCKING: u32 = 4;
const SMART_STATE_UNLOCKING: u32 = 8;
const SMART_STATE_LOCKED: u32 = 16;
/// Sticky VR target-score hysteresis bonuses (applied right before `SortTargets`/`Bucket`/`PublishUI`):
/// vanilla `previouslyLockedBonusSq = 1.0` loses to `506 pts/deg^2` (Hip) and the `+10,000` ADS 1.414° cliff,
/// causing rapid multi-target lock ping-pong and ADS UI jumping.
const SMART_SCORE_BONUS_HELD_LOCKED: f32 = 20_000.0;
const SMART_SCORE_BONUS_NEW_OR_UNLOCKING: f32 = 12_000.0;
const SMART_SCORE_BONUS_LOCKING_PER_SEC: f32 = 1_800.0;
/// 2.51 `gameAttack_GameEffect::SetPreviewActive` / `Update` per-frame preview aim callback (`sub_1420C5D40`).
/// Vanilla queries `TargetingSystem` (headset crosshair ray) and writes `"position"` + `"forward"` to the preview
/// `EffectInstance` blackboard; hooking it redirects ricochet, tech-pierce, and stealth-damage previews to the VR gun.
const PREVIEW_AIM_UPDATE: usize = 0x20C5D40;
const PREVIEW_AIM_UPDATE_EXPECT: &str = "4C 89 74 24 20 55 48 8D 6C 24 A9 48 81 EC 00 01 00 00";
/// 2.51 inlined PhysicalRay evaluator wrapper into sub_141E33050 as virtual calls `call qword ptr [rax+0D8h]`.
const PHYSICAL_RAY_ORIGIN_CALLSITE: usize = 0x1E330C8;
const PHYSICAL_RAY_FORWARD_CALLSITE: usize = 0x1E33161;
const PLAYER_OWNED_WEAPON: u64 = 0x8CB4_C089_1BD2_55ED; // FNV1a64
const WEAPON_ITEM_RECORD: u64 = 0x8DBD_D925_7C33_612F; // FNV1a64
const RICOCHETED: u64 = 0x0379_0556_130F_7635; // FNV1a64("ricocheted")
/// The blackboard's typed Vector4 setter, sub_141A04580 (blackboard, &key, &value, flag); refused if a game update
/// moved it.
const SHARED_VECTOR4_SET: usize = 0x1A04580;
const SHARED_VECTOR4_SET_BYTES: [u8; 7] = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89];
const POSITION: u64 = 0x4CBF_3A26_FCA1_D74A; // FNV1a64("position")
const FORWARD: u64 = 0x1E65_942E_132F_4F7A; // FNV1a64("forward")
const MUZZLE_POSITION: u64 = 0x7500_7048_3EDC_488F; // FNV1a64("muzzlePosition")
const MUZZLE_POSITION_ORIGINAL: u64 = 0x453B_367B_F93B_BE64; // FNV1a64("muzzlePositionOriginal")
// Utils/SharedSlots.hpp
const K_DUAL_WIELD_ACTIVE: usize = 165;
const K_DUAL_WIELD_LEFT_FIRES: i32 = 2;
const K_DUAL_WIELD_RIGHT_FIRES: i32 = 4;
const K_LEFT_MUZZLE_POS: usize = 166;
const K_LEFT_MUZZLE_FWD: usize = 169;
const K_LEFT_MUZZLE_VALID: usize = 172;
// Camera/TakeoverTargeting.hpp
const TARGETING_CAMERA_TRANSFORM: usize = 0x31100;
const TARGETING_DEFAULT_POSITION: usize = 0x311F0;
const TARGETING_DEFAULT_FORWARD: usize = 0x31200;
const TARGETING_DEFAULT_ANGLES: usize = 0x31210;
const TARGETING_SOURCE_CACHE: usize = 0x30CC8;
const SOURCE_CACHE_FORWARD: usize = 0x280;

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_RuntimeDiagnostics: i32;
    static CyberpunkVR_WeaponClassLeft: i32;
    static mut CyberpunkVR_DebugWaInstalled: i32;
    static mut CyberpunkVR_GazeTargetState: usize;
    static mut CyberpunkVR_GazeTargetUpdates: u64;
    static CyberpunkVR_HitscanFromMuzzle: i32;
    static mut CyberpunkVR_DebugPhysicalRayPatched: i32;
    static CyberpunkVR_DebugPhysicalRayCalls: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayMine: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayOriginWrites: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayForwardWrites: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayConeRays: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayRecoil: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayForeign: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayLeftGun: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayStaleMuzzle: AtomicU64;
    static CyberpunkVR_DebugPhysicalRaySightLine: AtomicU64;
    static CyberpunkVR_DebugPhysicalRayShared: AtomicU64;
    static CyberpunkVR_DebugPhysicalRaySharedMissing: AtomicU64;
    static CyberpunkVR_DebugConeFirstRay: AtomicU64;
    static mut CyberpunkVR_DebugDualShot: [f32; 4];
    static mut CyberpunkVR_DebugDualShotRecord: [u32; 3];
    static mut CyberpunkVR_DebugPhysicalRaySightLift: [f32; 4];
    static mut CyberpunkVR_DebugPhysicalRayRawForward: [f32; 4];
    static mut CyberpunkVR_DebugPhysicalRayOutForward: [f32; 4];
    static mut CyberpunkVR_DebugPhysicalRayKeys: [u64; 64];
    static CyberpunkVR_ConeCentreFromCamera: i32;
    static CyberpunkVR_HitscanSharedRay: i32;
    static CyberpunkVR_DualWieldRecords: [u32; 2];
    static CyberpunkVR_SightLineOffset: [f32; 3];
    static CyberpunkVR_SightLineTick: u64;
    static CyberpunkVR_HitscanFromSightLine: i32;
    static CyberpunkVR_WeaponClass: i32;
    static g_lastLocateQuat: [f32; 4];
    static g_provMuzzleSeq: u32;
    static g_provRecoilSeqSeen: AtomicI32;
    fn RecoilOnShot();
    fn RecoilOnShotLeft();
    fn cvr_cpp_remote_cam_on() -> bool;
    fn cvr_cpp_takeover_entity_id() -> u64;
    fn cvr_cpp_device_cam_active() -> bool;
    fn cvr_cpp_menu_mode() -> i32;
    fn cvr_cpp_vrui_captures_input() -> bool;
    fn cvr_cpp_gaze_tangent_y() -> f32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount64() -> u64;
}

fn diagnostics() -> bool {
    // SAFETY: a plain exported int.
    unsafe { CyberpunkVR_RuntimeDiagnostics != 0 }
}
/// A counter read from six threads is incremented from six threads (one PhysicalRay per pellet, each on its own
/// worker): an interlocked increment, only with diagnostics on.
fn count(counter: &AtomicU64) {
    if diagnostics() {
        counter.fetch_add(1, Ordering::SeqCst);
    }
}
fn volatile<T: Copy>(p: *const T) -> T {
    // SAFETY: the plugin's own globals.
    unsafe { core::ptr::read_volatile(p) }
}

// ---- the original functions (MinHook trampolines and the evaluator), and the image the setter is checked in ----
static mut TARGETING_ORIG: *mut c_void = core::ptr::null_mut();
static mut POSE_COPY_ORIG: *mut c_void = core::ptr::null_mut();
static mut SMART_GUN_UPDATE_ORIG: *mut c_void = core::ptr::null_mut();
static mut SMART_GUN_LOCK_TIMERS_ORIG: *mut c_void = core::ptr::null_mut();
static mut PREVIEW_AIM_UPDATE_ORIG: *mut c_void = core::ptr::null_mut();
static EVAL: AtomicUsize = AtomicUsize::new(0);
static EXE: AtomicUsize = AtomicUsize::new(0);
/// -1 unknown, 0 no, 1 yes: the setter's prologue, checked on its first use.
static SETTER_MATCHES: AtomicI8 = AtomicI8::new(-1);
static POSE_COPY_INSTALLED: AtomicBool = AtomicBool::new(false);
static TARGETING_INSTALLED: AtomicBool = AtomicBool::new(false);
static SMART_GUN_ASSIST_INSTALLED: AtomicBool = AtomicBool::new(false);
static PREVIEW_AIM_INSTALLED: AtomicBool = AtomicBool::new(false);
/// One-shot diagnostic latches so live VR tests confirm pitch sign and spread axis once per session.
static LOGGED_PITCH_SIGN: AtomicBool = AtomicBool::new(false);
static LOGGED_SPREAD_AXIS: AtomicBool = AtomicBool::new(false);
/// Last barrel vector written by `aim_targeting_along` so >11.5 deg off-gaze aim does not self-invalidate as AIM_SCRIPTED_RAY.
/// Stored lock-free so `Hooked_WaTargetingUpdate` never contends on a Mutex on every targeting refresh.
#[repr(align(64))]
struct LastBarrelLockFree {
    valid: AtomicBool,
    x: core::sync::atomic::AtomicU32,
    y: core::sync::atomic::AtomicU32,
    z: core::sync::atomic::AtomicU32,
}
static LAST_SMART_BARREL: LastBarrelLockFree = LastBarrelLockFree {
    valid: AtomicBool::new(false),
    x: core::sync::atomic::AtomicU32::new(0),
    y: core::sync::atomic::AtomicU32::new(0),
    z: core::sync::atomic::AtomicU32::new(0),
};
#[inline]
fn load_last_smart_barrel() -> Option<[f32; 3]> {
    if !LAST_SMART_BARREL.valid.load(Ordering::Acquire) {
        return None;
    }
    Some([
        f32::from_bits(LAST_SMART_BARREL.x.load(Ordering::Relaxed)),
        f32::from_bits(LAST_SMART_BARREL.y.load(Ordering::Relaxed)),
        f32::from_bits(LAST_SMART_BARREL.z.load(Ordering::Relaxed)),
    ])
}
#[inline]
fn store_last_smart_barrel(v: Option<[f32; 3]>) {
    match v {
        Some(b) => {
            LAST_SMART_BARREL.x.store(b[0].to_bits(), Ordering::Relaxed);
            LAST_SMART_BARREL.y.store(b[1].to_bits(), Ordering::Relaxed);
            LAST_SMART_BARREL.z.store(b[2].to_bits(), Ordering::Relaxed);
            LAST_SMART_BARREL.valid.store(true, Ordering::Release);
        }
        None => {
            if LAST_SMART_BARREL.valid.load(Ordering::Relaxed) {
                LAST_SMART_BARREL.valid.store(false, Ordering::Release);
            }
        }
    }
}
/// Last targeting default forward written by `Hooked_WaTargetingUpdate` (for one-shot spread-axis diagnostics).
static LAST_TARGETING_FWD: Mutex<[f32; 3]> = Mutex::new([0.0; 3]);
#[derive(Clone, Copy, Default)]
struct PreviewAimDiag {
    orig_pos: [f32; 3],
    orig_fwd: [f32; 3],
    vr_origin: [f32; 3],
    vr_fwd: [f32; 3],
    vr_muzzle: [f32; 3],
    left_gun: bool,
    wrote_muzzle: bool,
}
static LAST_PREVIEW_DIAG: Mutex<PreviewAimDiag> = Mutex::new(PreviewAimDiag {
    orig_pos: [0.0; 3],
    orig_fwd: [0.0; 3],
    vr_origin: [0.0; 3],
    vr_fwd: [0.0; 3],
    vr_muzzle: [0.0; 3],
    left_gun: false,
    wrote_muzzle: false,
});
type Fn4 = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
type EvalFn = unsafe extern "C" fn(usize, usize, *mut f32) -> i8;
type SmartUpdateFn = unsafe extern "C" fn(usize, f32);
type SmartLockTimersFn = unsafe extern "C" fn(usize, usize, f32) -> usize;
type PreviewAimUpdateFn = unsafe extern "C" fn(usize, usize);

/// For tools/vrik_tests: the evaluator, the image the setter lives in, and the two originals the detours call.
#[no_mangle]
pub unsafe extern "C" fn cvr_weapon_aim_bind(eval: usize, exe: usize, pose_copy: usize, targeting: usize) {
    EVAL.store(eval, Ordering::Relaxed);
    EXE.store(exe, Ordering::Relaxed);
    SETTER_MATCHES.store(-1, Ordering::Relaxed);
    // SAFETY: the slots the detours read, set before any call.
    unsafe {
        POSE_COPY_ORIG = pose_copy as *mut c_void;
        TARGETING_ORIG = targeting as *mut c_void;
    }
}

/// A drawn smart gun notices along the head's (or the eyes') gaze and locks only what its barrel points at; other guns
/// aim the targeting ray along the barrel (0 = none of it: every ray along the head gaze, as before main's 2026-11-16).
#[no_mangle]
pub static CyberpunkVR_SmartLockBarrel: AtomicI32 = AtomicI32::new(1);
/// VR Smart Gun cone scale in percent (140 = 1.4x vanilla yaw/pitch cone, 100 = vanilla; 0 never grants lock without Smart Link).
/// Only while the lock cone sits on the barrel: with the noticing on the head it isn't applied (smart_cone_pct).
#[no_mangle]
pub static CyberpunkVR_SmartConeScalePct: AtomicI32 = AtomicI32::new(140);
/// VR Smart Gun `Locking` jitter grace buffer in milliseconds (450 ms pauses lock progress instead of resetting on brief wrist shake; 0 = vanilla).
#[no_mangle]
pub static CyberpunkVR_SmartLockGraceMs: AtomicI32 = AtomicI32::new(450);
/// Set by the weapon mechanic once a frame with the muzzle: the drawn smart gun's magazine is empty.
static SMART_MAG_EMPTY: AtomicBool = AtomicBool::new(false);
#[no_mangle]
pub static CyberpunkVR_SmartBarrelUpdates: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_SmartConeUpdates: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_SmartLockGraceHolds: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_SmartSpreadClamps: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_SmartStickyScoreBoosts: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_RicochetPreviewCalls: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_RicochetPreviewRedirected: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
pub static CyberpunkVR_RicochetBounceRaysSkipped: AtomicU64 = AtomicU64::new(0);

/// Diagnostic summary for `dev_cmd ricochet`.
pub fn ricochet_preview_status() -> String {
    let installed = PREVIEW_AIM_INSTALLED.load(Ordering::Relaxed);
    let calls = CyberpunkVR_RicochetPreviewCalls.load(Ordering::Relaxed);
    let redirected = CyberpunkVR_RicochetPreviewRedirected.load(Ordering::Relaxed);
    let bounces_skipped = CyberpunkVR_RicochetBounceRaysSkipped.load(Ordering::Relaxed);
    let d = LAST_PREVIEW_DIAG.lock().map(|g| *g).unwrap_or_default();
    let dot = d.orig_fwd[0] * d.vr_fwd[0] + d.orig_fwd[1] * d.vr_fwd[1] + d.orig_fwd[2] * d.vr_fwd[2];
    format!(
        "installed={installed} calls={calls} redirected={redirected} bounces_skipped={bounces_skipped} \
         left={} wrote_muzzle={} dot={dot:.4} \
         cam_pos=({:.3},{:.3},{:.3}) cam_fwd=({:.3},{:.3},{:.3}) \
         vr_pos=({:.3},{:.3},{:.3}) vr_fwd=({:.3},{:.3},{:.3}) vr_muzzle=({:.3},{:.3},{:.3})",
        d.left_gun,
        d.wrote_muzzle,
        d.orig_pos[0],
        d.orig_pos[1],
        d.orig_pos[2],
        d.orig_fwd[0],
        d.orig_fwd[1],
        d.orig_fwd[2],
        d.vr_origin[0],
        d.vr_origin[1],
        d.vr_origin[2],
        d.vr_fwd[0],
        d.vr_fwd[1],
        d.vr_fwd[2],
        d.vr_muzzle[0],
        d.vr_muzzle[1],
        d.vr_muzzle[2],
    )
}

/// Snapshot for `dev_cmd smartlock`: (installed, cone_pct, grace_ms, cone_updates, grace_holds, spread_clamps, sticky_boosts).
pub fn smart_gun_assist_stats() -> (bool, i32, i32, u64, u64, u64, u64) {
    (
        SMART_GUN_ASSIST_INSTALLED.load(Ordering::Relaxed),
        smart_cone_pct(),
        CyberpunkVR_SmartLockGraceMs.load(Ordering::Relaxed),
        CyberpunkVR_SmartConeUpdates.load(Ordering::Relaxed),
        CyberpunkVR_SmartLockGraceHolds.load(Ordering::Relaxed),
        CyberpunkVR_SmartSpreadClamps.load(Ordering::Relaxed),
        CyberpunkVR_SmartStickyScoreBoosts.load(Ordering::Relaxed),
    )
}

/// The weapon mechanic's report, once a frame beside SetVRSmartWeapon: the drawn smart gun's magazine is empty.
pub fn set_smart_mag_empty(empty: bool) {
    if SMART_MAG_EMPTY.load(Ordering::Relaxed) != empty {
        SMART_MAG_EMPTY.store(empty, Ordering::Relaxed);
    }
}

/// A smart gun is drawn (reported with the muzzle, once a frame) and the barrel decides what it locks: what the targeting
/// ray, the cone's size and the barrel check all go by, so they agree.
fn smart_gun_live() -> bool {
    let smart_at = super::provider::SMART_WEAPON_STAMP_MS.load(Ordering::Relaxed);
    // SAFETY: a plain clock read.
    let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    CyberpunkVR_SmartLockBarrel.load(Ordering::Relaxed) != 0 && smart_at != 0 && now.wrapping_sub(smart_at) < 250
}

/// How much the smart gun's angles are widened, in percent. The perk's bonus (Precision Subroutines) always counts; the
/// VR widening, there for a hand-held cone, doesn't while the head does the noticing.
fn smart_cone_pct() -> i32 {
    let base = if smart_gun_live() { 100 } else { CyberpunkVR_SmartConeScalePct.load(Ordering::Relaxed) };
    base + PERK_SCALES.smart_cone_bonus_pct.load(Ordering::Relaxed)
}

fn scale_smart_angle(angle: f32, scale: f32) -> f32 {
    if !angle.is_finite() || angle <= 0.0 || !scale.is_finite() || scale <= 1.0 {
        return angle;
    }
    angle.max((angle * scale).min(SMART_ANGLE_MAX_DEG))
}

/// Clamp `SmartGunSpreadMultiplier` (`handler + 0xE8`) so decoupled VR barrel-vs-HMD angle does not blow up
/// `smartGunSpreadOnHitPlane` in `Attack_Projectile::StartAttack` (`Sidewinder_Default` has `5.0`, displacing locked
/// shots by 1.7-3.5m in world space!). Returns `Some(clamped)` when the value was over the VR ceiling.
#[inline]
fn clamp_smart_spread_mult(raw: f32) -> Option<f32> {
    if raw.is_finite() && raw > SMART_VR_MAX_SPREAD_MULT && raw <= 25.0 {
        Some(SMART_VR_MAX_SPREAD_MULT)
    } else {
        None
    }
}

/// Add sticky hysteresis to `SmartGunTarget::score` (`entry + 64`) after `UpdateLockTimers` and before
/// `SortTargets` / `Bucket` / `PublishUI`.
/// - Already-locked targets (`prev == Locked && cur == Locked` with LOS) get `+20,000`, beating both the `+10,000`
///   ADS center-angle cliff and newly-promoted excess targets so existing locks never ping-pong (`16 <-> 4`) and
///   ADS UI stays pinned to the locked enemy.
/// - Newly locked / unlocking targets with LOS get `+12,000`.
/// - Actively in-cone locking targets (`time_unlocking <= 0`, `time_locking > 0.10`) get steady momentum without
///   letting out-of-cone grace-held targets (`time_unlocking > 0`) steal slots from aimed-at enemies.
#[inline]
fn apply_sticky_target_score(
    state: u32,
    prev_state: u32,
    time_locking: f32,
    time_unlocking: f32,
    has_los: u8,
    score: f32,
) -> Option<f32> {
    if !score.is_finite() || has_los == 0 {
        return None;
    }
    let bonus = if state == SMART_STATE_LOCKED && prev_state == SMART_STATE_LOCKED {
        SMART_SCORE_BONUS_HELD_LOCKED
    } else if state == SMART_STATE_LOCKED || state == SMART_STATE_UNLOCKING {
        SMART_SCORE_BONUS_NEW_OR_UNLOCKING
    } else if state == SMART_STATE_LOCKING
        && (!time_unlocking.is_finite() || time_unlocking <= 0.0)
        && time_locking.is_finite()
        && time_locking > 0.10
    {
        time_locking.min(1.5) * SMART_SCORE_BONUS_LOCKING_PER_SEC
    } else {
        0.0
    };
    (bonus > 0.0).then_some(score + bonus)
}

/// Keeps an in-progress `Locking (4)` target from immediately dropping to `Visible (1)` when free-hand VR aim
/// briefly shakes outside the cone. Never promotes `Locking` to `Locked (16)` or `Unlocking (8)` (no early homing).
fn apply_locking_grace_entry(
    state: &mut u32,
    prev_state: u32,
    time_locking: f32,
    time_unlocking: &mut f32,
    has_los: u8,
    dt: f32,
    grace_secs: f32,
) -> bool {
    if !grace_secs.is_finite() || grace_secs <= 0.0 {
        return false;
    }
    match *state {
        SMART_STATE_LOCKING => {
            *time_unlocking = 0.0;
            false
        }
        SMART_STATE_VISIBLE | SMART_STATE_TARGETABLE
            if prev_state == SMART_STATE_LOCKING && time_locking.is_finite() && time_locking > 0.0 && has_los != 0 =>
        {
            let step = if dt.is_finite() { dt.clamp(0.0, 0.25) } else { 0.0 };
            let prev_grace = if time_unlocking.is_finite() && *time_unlocking > 0.0 { *time_unlocking } else { 0.0 };
            let next_grace = prev_grace + step;
            if next_grace < grace_secs {
                *time_unlocking = next_grace;
                *state = SMART_STATE_LOCKING;
                true
            } else {
                *time_unlocking = 0.0;
                false
            }
        }
        _ => false,
    }
}

unsafe fn smart_handler_is_player(handler: usize) -> bool {
    if handler == 0 || !super::xr_calls::session_running() {
        return false;
    }
    let player = cvr_roomscale_player_identity();
    player != 0 && read::<usize>(handler) == Some(player)
}

// ---- VR Perks lock-free shooting hooks (cache-line separated + seqlock for Deadeye to prevent false sharing & torn reads) ----
#[repr(align(64))]
struct DeadeyeShared {
    seq: core::sync::atomic::AtomicU32, // even = stable, odd = writer updating
    dir_x: core::sync::atomic::AtomicU32,
    dir_y: core::sync::atomic::AtomicU32,
    dir_z: core::sync::atomic::AtomicU32,
    cos_min: core::sync::atomic::AtomicU32,
    side: core::sync::atomic::AtomicU8,
    stamp_ms: core::sync::atomic::AtomicU64,
    hit_seq: core::sync::atomic::AtomicU32,
}
static DEADEYE: DeadeyeShared = DeadeyeShared {
    seq: core::sync::atomic::AtomicU32::new(0),
    dir_x: core::sync::atomic::AtomicU32::new(0),
    dir_y: core::sync::atomic::AtomicU32::new(0),
    dir_z: core::sync::atomic::AtomicU32::new(0),
    cos_min: core::sync::atomic::AtomicU32::new(0x3F7F_0638), // cos(5 deg)
    side: core::sync::atomic::AtomicU8::new(0),
    stamp_ms: core::sync::atomic::AtomicU64::new(0),
    hit_seq: core::sync::atomic::AtomicU32::new(0),
};

#[repr(align(64))]
struct PerkReadMostly {
    spread_scale: core::sync::atomic::AtomicU32,
    smart_cone_bonus_pct: core::sync::atomic::AtomicI32,
    barrel_target_stamp_ms: core::sync::atomic::AtomicU64,
}
static PERK_SCALES: PerkReadMostly = PerkReadMostly {
    spread_scale: core::sync::atomic::AtomicU32::new(1.0f32.to_bits()),
    smart_cone_bonus_pct: core::sync::atomic::AtomicI32::new(0),
    barrel_target_stamp_ms: core::sync::atomic::AtomicU64::new(0),
};

/// Publish a validated Deadeye Silent Aim target unit direction (from main thread, after LoS check).
pub fn set_deadeye_silent_aim(dir: Option<[f32; 3]>, left_gun: bool, max_deg: f32) {
    match dir {
        Some(d) => {
            let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if n > 1e-4 && n.is_finite() {
                // SAFETY: GetTickCount64 is a plain Win32 clock call.
                let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
                let s = DEADEYE.seq.load(Ordering::Relaxed);
                DEADEYE.seq.store(s.wrapping_add(1), Ordering::Release);
                DEADEYE.dir_x.store((d[0] / n).to_bits(), Ordering::Relaxed);
                DEADEYE.dir_y.store((d[1] / n).to_bits(), Ordering::Relaxed);
                DEADEYE.dir_z.store((d[2] / n).to_bits(), Ordering::Relaxed);
                DEADEYE.side.store(u8::from(left_gun), Ordering::Relaxed);
                DEADEYE.cos_min.store(max_deg.to_radians().cos().to_bits(), Ordering::Relaxed);
                DEADEYE.stamp_ms.store(now, Ordering::Relaxed);
                DEADEYE.seq.store(s.wrapping_add(2), Ordering::Release);
            }
        }
        None => {
            if DEADEYE.stamp_ms.load(Ordering::Relaxed) != 0 {
                DEADEYE.stamp_ms.store(0, Ordering::Release);
            }
        }
    }
}

/// Monotonic sequence incremented each time a shot is adjusted by Deadeye Silent Aim (drives micro-haptics).
pub fn deadeye_hit_seq() -> u32 {
    DEADEYE.hit_seq.load(Ordering::Acquire)
}

/// Read active Deadeye Silent Aim direction if fresh (< 90 ms), matching side, and within cone of `live_fwd`.
pub(super) fn sample_deadeye_aim(live_fwd: [f32; 3], left_gun: bool) -> Option<[f32; 3]> {
    if DEADEYE.stamp_ms.load(Ordering::Relaxed) == 0 {
        return None;
    }
    // Seqlock read: at most 2 fast retries so worker threads never see a torn vector.
    for _ in 0..2 {
        let s1 = DEADEYE.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            continue;
        }
        let stamp = DEADEYE.stamp_ms.load(Ordering::Relaxed);
        if stamp == 0 || DEADEYE.side.load(Ordering::Relaxed) != u8::from(left_gun) {
            return None;
        }
        let d = [
            f32::from_bits(DEADEYE.dir_x.load(Ordering::Relaxed)),
            f32::from_bits(DEADEYE.dir_y.load(Ordering::Relaxed)),
            f32::from_bits(DEADEYE.dir_z.load(Ordering::Relaxed)),
        ];
        let cos_min = f32::from_bits(DEADEYE.cos_min.load(Ordering::Relaxed));
        core::sync::atomic::fence(Ordering::Acquire);
        if DEADEYE.seq.load(Ordering::Relaxed) != s1 {
            continue;
        }
        // SAFETY: plain Win32 clock query.
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        if now.wrapping_sub(stamp) > 90 {
            return None;
        }
        let dot = d[0] * live_fwd[0] + d[1] * live_fwd[1] + d[2] * live_fwd[2];
        if dot >= cos_min && dot.is_finite() {
            DEADEYE.hit_seq.fetch_add(1, Ordering::Release);
            return Some(d);
        }
        return None;
    }
    None
}

/// Set VR perk spread cone multiplier (`1.0` = vanilla, `0.80` = Tunnel Vision / Bullet Ballet / Spice of Life).
pub fn set_perk_spread_scale(scale: f32) {
    let bits = scale.clamp(0.25, 1.5).to_bits();
    if PERK_SCALES.spread_scale.load(Ordering::Relaxed) != bits {
        PERK_SCALES.spread_scale.store(bits, Ordering::Relaxed);
    }
}

/// Set bonus smart-weapon lock cone percentage (Precision Subroutines per Max RAM).
pub fn set_perk_smart_cone_bonus_pct(bonus_pct: i32) {
    let v = bonus_pct.clamp(0, 80);
    if PERK_SCALES.smart_cone_bonus_pct.load(Ordering::Relaxed) != v {
        PERK_SCALES.smart_cone_bonus_pct.store(v, Ordering::Relaxed);
    }
}

/// Stamp when a ranged/throwing weapon is held outside scanner/menu so `TargetingSystem` (and thus
/// `NpcNameplateGameController` + Killer Instinct stealth damage preview) follows the weapon barrel, not HMD center.
/// Throttles heartbeat writes to 100 ms (staleness window is 250 ms) to avoid cache-line churn.
pub fn stamp_barrel_targeting(active: bool) {
    if active {
        // SAFETY: plain Win32 clock call.
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        let prev = PERK_SCALES.barrel_target_stamp_ms.load(Ordering::Relaxed);
        if prev == 0 || now.wrapping_sub(prev) >= 100 {
            PERK_SCALES.barrel_target_stamp_ms.store(now, Ordering::Relaxed);
        }
    } else if PERK_SCALES.barrel_target_stamp_ms.load(Ordering::Relaxed) != 0 {
        PERK_SCALES.barrel_target_stamp_ms.store(0, Ordering::Relaxed);
    }
}

#[no_mangle]
pub unsafe extern "C" fn Hooked_SmartGunUpdate(handler: usize, dt: f32) {
    // SAFETY: `SMART_GUN_UPDATE_ORIG` is populated by `install_chain` before the hook is enabled.
    unsafe {
        let original: SmartUpdateFn = core::mem::transmute::<*mut c_void, SmartUpdateFn>(SMART_GUN_UPDATE_ORIG);
        let is_player = smart_handler_is_player(handler);
        let pct = smart_cone_pct();
        if is_player {
            let raw_spread: f32 = rd(handler + SMART_SPREAD_MULT_OFFSET);
            if let Some(clamped) = clamp_smart_spread_mult(raw_spread) {
                wr(handler + SMART_SPREAD_MULT_OFFSET, clamped);
                CyberpunkVR_SmartSpreadClamps.fetch_add(1, Ordering::Relaxed);
            }
        }
        // widened for the length of the update: the noticing area, the barrel's locking box and the frame's size, all
        // read from these fields inside it, grow together
        if pct > 100 && is_player {
            let scale = (pct as f32 * 0.01).min(3.0);
            let mut saved = [0.0f32; SMART_ANGLE_OFFSETS.len()];
            let mut any_scaled = false;
            for (i, &off) in SMART_ANGLE_OFFSETS.iter().enumerate() {
                let orig_val: f32 = rd(handler + off);
                saved[i] = orig_val;
                let widened = scale_smart_angle(orig_val, scale);
                if widened != orig_val {
                    wr(handler + off, widened);
                    any_scaled = true;
                }
            }
            if any_scaled {
                CyberpunkVR_SmartConeUpdates.fetch_add(1, Ordering::Relaxed);
            }
            original(handler, dt);
            for (i, &off) in SMART_ANGLE_OFFSETS.iter().enumerate() {
                wr(handler + off, saved[i]);
            }
        } else {
            original(handler, dt);
        }
        // Re-clamp AFTER `original` (and do NOT restore) because `SmartGunHandler::Update` may refresh
        // `handler + 0xE8` from stats and `Attack_Projectile::StartAttack` reads it outside `Update`.
        if is_player {
            let post_spread: f32 = rd(handler + SMART_SPREAD_MULT_OFFSET);
            if let Some(clamped) = clamp_smart_spread_mult(post_spread) {
                wr(handler + SMART_SPREAD_MULT_OFFSET, clamped);
                CyberpunkVR_SmartSpreadClamps.fetch_add(1, Ordering::Relaxed);
            }
            publish_smart_points(handler);
        }
    }
}

/// The targets the engine keeps for the crosshair (handler + 0x178, count + 0x184, the list `0x254F1C0` builds the HUD
/// from): each one's entity id (+0x30), its targeting component's bone name (component + 0x1A8, the HUD's
/// attachedBoneName) and the component's world position (+0xE0, fixed point): the point the engine itself aims at.
/// The reticles are placed on these, not guessed from the bone name (a robot's "l_leg_IK_02" isn't a slot the port
/// can find, and every such point fell back to one spot).
static SMART_POINTS: Mutex<Vec<(u64, u64, [f32; 3])>> = Mutex::new(Vec::new());
const SMART_KEPT_TARGETS: usize = 0x178;
const SMART_KEPT_COUNT: usize = 0x184;
const COMPONENT_BONE_NAME: usize = 0x1A8;
/// The handler's own spinlock (a byte, 1 = held): its Update and the functions that change its targets exchange 1 into
/// it (`0x254B2B5`, `0x254C0D5`) and 0 back.
const SMART_HANDLER_LOCK: usize = 0x221;

/// The handler's spinlock, held until dropped.
struct HandlerLock<'a>(&'a core::sync::atomic::AtomicU8);
impl<'a> HandlerLock<'a> {
    /// Taken only if free: never waited for.
    ///
    /// # Safety
    /// `handler` is a live smart-gun handler that outlives the lock.
    unsafe fn try_take(handler: usize) -> Option<Self> {
        // SAFETY: the lock's byte in the caller's live handler, which the engine too only touches with an exchange.
        let byte: &'a core::sync::atomic::AtomicU8 = unsafe { core::sync::atomic::AtomicU8::from_ptr((handler + SMART_HANDLER_LOCK) as *mut u8) };
        (byte.swap(1, Ordering::Acquire) == 0).then_some(Self(byte))
    }
}
impl Drop for HandlerLock<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Release);
    }
}

unsafe fn publish_smart_points(handler: usize) {
    // never wait on the HUD's reader from inside the engine's update: skip this frame instead
    let Ok(mut points) = SMART_POINTS.try_lock() else { return };
    // SAFETY: the player's smart-gun handler after its own Update, which has given its lock back; the list is read with
    // that lock held, so nothing moves it meanwhile (busy: last update's points stay). Each component is read through
    // the guarded reader while its weak handle is alive (target_point).
    unsafe {
        let Some(_held) = HandlerLock::try_take(handler) else { return };
        points.clear();
        let data: usize = rd(handler + SMART_KEPT_TARGETS);
        let count: u32 = rd(handler + SMART_KEPT_COUNT);
        if data < 0x10000 || count > 64 {
            return;
        }
        for i in 0..count as usize {
            let entry = data + i * SMART_TARGET_STRIDE;
            let Some(p) = target_point(entry) else { continue };
            let entity: u64 = rd(entry + 0x30);
            let component: usize = rd(entry + SMART_TARGET_COMPONENT);
            let Some(bone) = read::<u64>(component + COMPONENT_BONE_NAME) else { continue };
            points.push((entity, bone, p));
        }
    }
}

/// Where the engine aims at a reticle's point (its entity id and attachedBoneName), as of the last smart-gun update.
pub fn smart_point(entity: u64, bone: u64) -> Option<[f32; 3]> {
    // held only while the short list is copied in: worth the wait, as the reticle would jump to a guessed point
    let points = SMART_POINTS.lock().unwrap_or_else(|p| p.into_inner());
    points.iter().find(|(e, b, _)| *e == entity && *b == bone).map(|(_, _, p)| *p)
}

/// `SmartGunHandler`: the ADS flag (+0x1FA) picks the locking angles, Hip (+0x50 pitch, +0x54 yaw) or ADS (+0x88, +0x8C),
/// and +0x3C is the view's zoom, which the game multiplies them by against its zoom-magnified angles (`0x254CEB0`).
const SMART_HANDLER_ADS: usize = 0x1FA;
const SMART_HANDLER_ZOOM: usize = 0x3C;
/// `SmartGunTarget` (80 bytes, built by `0x254A690`): +0x10 a weak handle to the target's `gameTargetingComponent`
/// (instance, then its reference count at +0x18), whose world position is fixed point (1/131072 m) at +0xE0.
const SMART_TARGET_COMPONENT: usize = 0x10;
const SMART_TARGET_COMPONENT_REFS: usize = 0x18;
const COMPONENT_WORLD_POSITION: usize = 0xE0;

/// THE BARREL DECIDES (before the engine's `UpdateLockTimers`). The engine has just rated every target by the head ray:
/// Locking inside the head's locking box, Targetable inside its targetable box (`0x254CEB0`), and its timers advance only
/// Locking ones. Here each target the head noticed is rated again from the muzzle along the barrel, with the same
/// weapon's locking angles; only a target inside that box (and a round in the magazine) may lock. Range needs no second
/// test: targets beyond the acquisition range (`handler + 0xC8`) never reach this list (`0x254FCC0`). Left alone while
/// no smart gun is reported with a fresh muzzle.
unsafe fn apply_barrel_gate(handler: usize, targets: usize) {
    if !smart_gun_live() {
        return;
    }
    let (muzzle, seq) = super::provider::muzzle_world();
    let q = super::provider::muzzle_q();
    if seq == 0 || q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3] < 0.5 {
        return;
    }
    let barrel = [2.0 * (q[0] * q[1] - q[2] * q[3]), 1.0 - 2.0 * (q[0] * q[0] + q[2] * q[2]), 2.0 * (q[1] * q[2] + q[0] * q[3])];
    let empty = SMART_MAG_EMPTY.load(Ordering::Relaxed);
    // SAFETY (whole body): the handler and target array the engine passes its lock timers; the component behind each
    // weak handle is read through the guarded reader only while its reference count is alive.
    unsafe {
        let ads = rd::<u8>(handler + SMART_HANDLER_ADS) != 0;
        let (pitch_at, yaw_at) = if ads { (0x88, 0x8C) } else { (0x50, 0x54) };
        let lock_pitch: f32 = rd(handler + pitch_at);
        let lock_yaw: f32 = rd(handler + yaw_at);
        if !lock_pitch.is_finite() || !lock_yaw.is_finite() {
            return;
        }
        let data: usize = rd(targets);
        let count: u32 = rd(targets + 12);
        if data < 0x10000 || count == 0 || count > 128 {
            return;
        }
        for i in 0..count as usize {
            let entry = data + i * SMART_TARGET_STRIDE;
            let state: u32 = rd(entry + 32);
            if state != SMART_STATE_TARGETABLE && state != SMART_STATE_LOCKING {
                continue;
            }
            let prev_state: u32 = rd(entry + 36);
            let reaches = !empty && target_point(entry).is_some_and(|p| {
                crate::smart_reach::barrel_angles(muzzle, barrel, p)
                    .is_some_and(|(yaw, pitch)| crate::smart_reach::inside_locking_box(yaw, pitch, lock_yaw, lock_pitch))
            });
            let gated = crate::smart_reach::gate_state(state, prev_state, reaches);
            if gated != state {
                wr(entry + 32, gated);
            }
        }
    }
}

/// A smart target's lock point: its targeting component's world position, while the weak handle is alive.
unsafe fn target_point(entry: usize) -> Option<[f32; 3]> {
    // SAFETY: the entry is the engine's; the instance and its reference count go through the guarded reader.
    unsafe {
        let component: usize = rd(entry + SMART_TARGET_COMPONENT);
        let refs: usize = rd(entry + SMART_TARGET_COMPONENT_REFS);
        if component < 0x10000 || refs < 0x10000 || read::<u32>(refs)? == 0 {
            return None;
        }
        let fixed = read::<[i32; 3]>(component + COMPONENT_WORLD_POSITION)?;
        let p = fixed.map(|v| v as f32 / 131072.0);
        (p[0] * p[0] + p[1] * p[1] + p[2] * p[2] > 1.0).then_some(p)
    }
}

// ---- THE SMART AIM: where smart guns notice targets and draw their targeting frame (the head, or the eyes) ----
/// Smoothing of the smart aim while it follows the eyes, time constant in ms: a hair (mostly jumpy, as eyes are). The
/// head's aim isn't smoothed.
#[no_mangle]
pub static CyberpunkVR_SmartAimEyesMs: AtomicI32 = AtomicI32::new(10);

/// A few floats written by one thread and read by others without a lock (the targeting update, the projectile spawn
/// and the HUD all touch the smart aim): a sequence count, odd while the writer is mid-way, and a stamp (µs since the
/// plugin's clock started, 0 = nothing written).
#[repr(align(64))]
struct SeqLanes<const N: usize> {
    seq: AtomicU32,
    lanes: [AtomicU32; N],
    stamp_us: AtomicU64,
}
#[allow(clippy::declare_interior_mutable_const)]
const LANE: AtomicU32 = AtomicU32::new(0);
impl<const N: usize> SeqLanes<N> {
    const fn new() -> Self {
        Self { seq: AtomicU32::new(0), lanes: [LANE; N], stamp_us: AtomicU64::new(0) }
    }
    fn write(&self, v: [f32; N], stamp_us: u64) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        for (lane, x) in self.lanes.iter().zip(v) {
            lane.store(x.to_bits(), Ordering::Relaxed);
        }
        self.stamp_us.store(stamp_us, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
    /// The values and their stamp, if written within `max_age_us` of `now_us`.
    fn read_fresh(&self, now_us: u64, max_age_us: u64) -> Option<[f32; N]> {
        for _ in 0..32 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let v: [f32; N] = core::array::from_fn(|i| f32::from_bits(self.lanes[i].load(Ordering::Relaxed)));
            let stamp = self.stamp_us.load(Ordering::Relaxed);
            core::sync::atomic::fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) != s1 {
                continue;
            }
            // saturating: a write that lands after the caller read the clock is fresh, not ages old
            let fresh = stamp != 0 && now_us.saturating_sub(stamp) < max_age_us;
            return fresh.then_some(v).filter(|v| v.iter().all(|x| x.is_finite()));
        }
        None
    }
    fn stamp(&self) -> u64 {
        self.stamp_us.load(Ordering::Acquire)
    }
}
/// The latest eye-gaze direction in OpenXR view space, from the weapon mechanic once a frame (`set_smart_eye_dir`).
static SMART_EYE: SeqLanes<3> = SeqLanes::new();
/// The smart aim as last computed: its direction relative to the head (3, OpenXR view space), the same direction in the
/// game world (3).
static SMART_AIM: SeqLanes<6> = SeqLanes::new();
/// The view's zoom as the smart gun has it (handler +0x3C: 1 at the hip, 2 to 4 through the Ashura's scope), from its
/// last update: the aim is brought that much closer to the view's centre (smart_reach::aim_view).
static SMART_ZOOM: AtomicU32 = AtomicU32::new(0x3F80_0000);
/// The weapon's targetable angles (real degrees, yaw and pitch): the frame's size.
static SMART_FRAME_ANGLES: SeqLanes<2> = SeqLanes::new();
/// How fresh the smart aim and the frame's angles must be to be used: a quarter second (menus stop them).
const SMART_FRESH_US: u64 = 250_000;

/// Microseconds since the plugin's clock started (never 0): fine enough to smooth frame by frame, unlike the
/// 16 ms steps of GetTickCount64.
fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64 + 1
}
/// xr_smart_link_eyes: 1 = smart guns follow the eyes.
fn smart_link_eyes_setting() -> bool {
    !cvr_settings::live_controls_block::block().is_null() && cvr_settings::lc!(xrSmartLinkEyes) != 0
}
/// The weapon mechanic's eye-gaze sample each frame (OpenXR view space), None while the tracker has no valid sample
/// (a blink, a bad fit, no tracker): the aim then falls back to the head.
pub fn set_smart_eye_dir(dir: Option<[f32; 3]>) {
    match dir {
        Some(d) => SMART_EYE.write(d, now_us()),
        None if SMART_EYE.stamp() != 0 => SMART_EYE.write([0.0; 3], 0),
        None => {}
    }
}
/// The smart aim and the frame's angles, both fresh, for the frame drawn in the HUD: the aim relative to the head in
/// the camera's own axes (x right, y up, z forward), and the noticing area's half-width and half-height in real degrees
/// about the aim.
pub fn smart_frame() -> Option<([f32; 3], f32, f32)> {
    let now = now_us();
    let a = SMART_AIM.read_fresh(now, SMART_FRESH_US)?;
    let [yaw, pitch] = SMART_FRAME_ANGLES.read_fresh(now, SMART_FRESH_US)?;
    // the game rates points by compass direction: the area is narrower across when the aim points up or down
    Some(([a[0], a[1], -a[2]], crate::smart_reach::seen_yaw(yaw, a[5]), pitch))
}
/// The smart aim's direction in the world while fresh: the projectile spawn turns a smart round's launch from it onto
/// the barrel.
pub fn smart_aim_dir() -> Option<[f32; 3]> {
    SMART_AIM.read_fresh(now_us(), SMART_FRESH_US).map(|a| [a[3], a[4], a[5]])
}

/// The direction smart guns notice along this frame, in the world: the one smart aim (smart_reach::aim_view: the head's
/// gaze, or with xr_smart_link_eyes the eyes') turned by the targeting camera. Kept relative to the head too, for the
/// frame the HUD draws on it. None without a usable camera pose.
unsafe fn smart_aim(state: usize, player: usize, entity: u64) -> Option<[f32; 3]> {
    // SAFETY: the targeting state the original just refreshed.
    let pose: [f32; 8] = unsafe {
        if !targeting_owned(state, player, entity) {
            return None;
        }
        rd(state + TARGETING_CAMERA_TRANSFORM)
    };
    if pose.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let n = pose[4] * pose[4] + pose[5] * pose[5] + pose[6] * pose[6] + pose[7] * pose[7];
    if !(0.5..=1.5).contains(&n) {
        return None;
    }
    let inv = 1.0 / sqrt(n);
    let q = [pose[4] * inv, pose[5] * inv, pose[6] * inv, pose[7] * inv];
    let now = now_us();
    let follow_eyes = smart_link_eyes_setting();
    let eye = if follow_eyes { SMART_EYE.read_fresh(now, 100_000) } else { None };
    // one writer (this update); the previous value and its stamp are this thread's own
    let prev = SMART_AIM.read_fresh(now, SMART_FRESH_US).map(|a| [a[0], a[1], a[2]]);
    let dt = if prev.is_some() { now.saturating_sub(SMART_AIM.stamp()) as f32 * 1e-6 } else { 0.0 };
    let tau = CyberpunkVR_SmartAimEyesMs.load(Ordering::Relaxed).max(0) as f32 * 0.001;
    // SAFETY: a C++ service returning a float.
    let ty = unsafe { cvr_cpp_gaze_tangent_y() };
    let zoom = f32::from_bits(SMART_ZOOM.load(Ordering::Relaxed));
    let view = crate::smart_reach::aim_view(ty, follow_eyes, eye, prev, dt, tau, zoom);
    let dir = crate::smart_reach::eye_world_dir(q, view)?;
    SMART_AIM.write([view[0], view[1], view[2], dir[0], dir[1], dir[2]], now);
    Some(dir)
}

/// The frame's size, and the zoom the aim needs: the weapon's targetable angles as the engine tests them (`0x254CEB0`:
/// Hip +0x44 pitch, +0x48 yaw or ADS +0x7C, +0x80), in real degrees: the zoom at +0x3C is not applied, the HUD the frame
/// is drawn in is magnified by it already (inside_locking_box has the measurements).
unsafe fn publish_frame_angles(handler: usize) {
    // SAFETY: the player's smart-gun handler, inside its own Update.
    let (pitch, yaw, zoom) = unsafe {
        let ads = rd::<u8>(handler + SMART_HANDLER_ADS) != 0;
        let (pitch_at, yaw_at) = if ads { (0x7C, 0x80) } else { (0x44, 0x48) };
        (rd::<f32>(handler + pitch_at), rd::<f32>(handler + yaw_at), rd::<f32>(handler + SMART_HANDLER_ZOOM))
    };
    SMART_ZOOM.store((if zoom.is_finite() && zoom >= 1.0 { zoom } else { 1.0 }).to_bits(), Ordering::Relaxed);
    let (yaw, pitch) = (yaw.abs(), pitch.abs());
    if yaw.is_finite() && pitch.is_finite() && yaw > 0.1 && pitch > 0.1 && yaw < 89.0 && pitch < 89.0 {
        SMART_FRAME_ANGLES.write([yaw, pitch], now_us());
    }
}

#[no_mangle]
pub unsafe extern "C" fn Hooked_SmartGunUpdateLockTimers(handler: usize, targets: usize, dt: f32) -> usize {
    // SAFETY: `SMART_GUN_LOCK_TIMERS_ORIG` is populated by `install_chain` before the hook is enabled;
    // `targets` is a valid `DynArray<SmartGunTarget>` (80-byte elements) owned by `SmartGunHandler::Update`.
    unsafe {
        let original: SmartLockTimersFn =
            core::mem::transmute::<*mut c_void, SmartLockTimersFn>(SMART_GUN_LOCK_TIMERS_ORIG);
        if targets != 0 && smart_handler_is_player(handler) {
            publish_frame_angles(handler);
            apply_barrel_gate(handler, targets);
        }
        let res = original(handler, targets, dt);
        if targets != 0 && smart_handler_is_player(handler) {
            let grace_ms = CyberpunkVR_SmartLockGraceMs.load(Ordering::Relaxed);
            let grace_secs = if grace_ms > 0 { (grace_ms as f32 * 0.001).min(2.0) } else { 0.0 };
            let data: usize = rd(targets);
            let count: u32 = rd(targets + 12);
            if data >= 0x10000 && count > 0 && count <= 128 {
                let mut holds = 0u64;
                let mut sticky_boosts = 0u64;
                for i in 0..count as usize {
                    let entry = data + i * SMART_TARGET_STRIDE;
                    let mut state: u32 = rd(entry + 32);
                    let prev_state: u32 = rd(entry + 36);
                    let time_locking: f32 = rd(entry + 56);
                    let mut time_unlocking: f32 = rd(entry + 60);
                    let score: f32 = rd(entry + 64);
                    let has_los: u8 = rd(entry + 72);
                    let orig_state = state;
                    let orig_unlocking = time_unlocking;
                    if grace_secs > 0.0
                        && apply_locking_grace_entry(
                            &mut state,
                            prev_state,
                            time_locking,
                            &mut time_unlocking,
                            has_los,
                            dt,
                            grace_secs,
                        )
                    {
                        holds += 1;
                    }
                    if state != orig_state {
                        wr(entry + 32, state);
                    }
                    if time_unlocking.to_bits() != orig_unlocking.to_bits() {
                        wr(entry + 60, time_unlocking);
                    }
                    if let Some(boosted) =
                        apply_sticky_target_score(state, prev_state, time_locking, time_unlocking, has_los, score)
                    {
                        wr(entry + 64, boosted);
                        sticky_boosts += 1;
                    }
                }
                if holds > 0 {
                    CyberpunkVR_SmartLockGraceHolds.fetch_add(holds, Ordering::Relaxed);
                }
                if sticky_boosts > 0 {
                    CyberpunkVR_SmartStickyScoreBoosts.fetch_add(sticky_boosts, Ordering::Relaxed);
                }
            }
        }
        res
    }
}
/// Last frame's outcome: -20 the gate closed (a menu, the VR UI's input, no session), -21 no player, 0 no smart gun
/// drawn, 2 a bad muzzle quaternion, 3 a smart gun drawn with the ray left on the head (the eyes choose),
/// otherwise AimAlong.
#[no_mangle]
pub static CyberpunkVR_SmartBarrelState: AtomicI32 = AtomicI32::new(0);
const SMART_HEAD_GAZE: i32 = 3;
const TARGETING_FRUSTUM: usize = 0x31130;
const TARGETING_FRUSTUM_PLANES: usize = 6;
/// cvr::camera::AimAlong.
const AIM_APPLIED: i32 = 1;
const AIM_BAD_INPUT: i32 = -1;
const AIM_NOT_PLAYER: i32 = -2;
const AIM_BAD_POSE: i32 = -3;
const AIM_SCRIPTED_RAY: i32 = -4;
const AIM_OPPOSITE: i32 = -5;
const AIM_BAD_FRUSTUM: i32 = -6;

// ---- TARGETING UPDATE @0x24F79A0, per frame (this = rcx) ----
#[no_mangle]
pub unsafe extern "C" fn Hooked_WaTargetingUpdate(rcx: usize, rdx: usize, r8: usize, r9: usize) -> usize {
    // SAFETY (whole body): the engine's original, the targeting state it just refreshed, C++ services.
    unsafe {
        let original: Fn4 = core::mem::transmute::<*mut c_void, Fn4>(TARGETING_ORIG);
        let result = original(rcx, rdx, r8, r9);
        if cvr_cpp_remote_cam_on()
            && cvr_cpp_takeover_entity_id() != 0
            && cvr_cpp_device_cam_active()
            && cvr_cpp_menu_mode() == 0
            && !cvr_cpp_vrui_captures_input()
            && super::xr_calls::session_running()
        {
            let player = cvr_roomscale_player_identity();
            if player != 0 {
                if let Some(entity) = read::<u64>(player + 0x48) {
                    refresh_takeover_targeting(rcx, player, entity);
                }
            }
        }
        // stored once, at the end: the projectile spawn reads it
        let mut outcome = -20;
        if cvr_cpp_menu_mode() == 0 && !cvr_cpp_vrui_captures_input() && super::xr_calls::session_running() {
            let player = cvr_roomscale_player_identity();
            outcome = -21;
            if player != 0 {
                if let Some(entity) = read::<u64>(player + 0x48) {
                    // A DRAWN GUN WITH A BARREL RAY AIMS ALONG ITS BARREL (aim_targeting_along). The flag and the muzzle both come
                    // from the weapon mechanic once a frame; a stale pair falls back to the head gaze, so holstering or
                    // a paused mechanic never leaves the cone on the gun.
                    let mut centered = false;
                    let mut smart_state = 0;
                    let barrel_at = PERK_SCALES.barrel_target_stamp_ms.load(Ordering::Relaxed);
                    let now = windows_sys::Win32::System::SystemInformation::GetTickCount64();
                    let smart_live = smart_gun_live();
                    let barrel_live = CyberpunkVR_SmartLockBarrel.load(Ordering::Relaxed) != 0 && barrel_at != 0 && now.wrapping_sub(barrel_at) < 250;
                    // THE EYES CHOOSE: a drawn smart gun leaves the ray on the head, so targets are noticed where V looks;
                    // the barrel decides which may lock (apply_barrel_gate). Every other gun keeps the barrel ray.
                    if smart_live {
                        smart_state = SMART_HEAD_GAZE;
                        // the head's gaze, or the eyes' (xr_smart_link_eyes): the targeting frame is drawn on it too
                        if let Some(aim) = smart_aim(rcx, player, entity) {
                            centered = aim_targeting_along(rcx, player, entity, &aim) == AIM_APPLIED;
                            if centered {
                                CyberpunkVR_SmartBarrelUpdates.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    } else if barrel_live {
                        let q = super::provider::muzzle_q();
                        smart_state = 2;
                        if q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3] > 0.5 {
                            let barrel = [2.0 * (q[0] * q[1] - q[2] * q[3]), 1.0 - 2.0 * (q[0] * q[0] + q[2] * q[2]), 2.0 * (q[1] * q[2] + q[0] * q[3])];
                            let along = aim_targeting_along(rcx, player, entity, &barrel);
                            smart_state = along;
                            centered = along == AIM_APPLIED;
                        }
                    } else {
                        store_last_smart_barrel(None);
                    }
                    outcome = smart_state;
                    if !centered {
                        centered = center_head_gaze(rcx, player, entity, cvr_cpp_gaze_tangent_y());
                    }
                    if !LOGGED_SPREAD_AXIS.load(Ordering::Relaxed) {
                        if let Some(cur_fwd) = read::<[f32; 4]>(rcx + TARGETING_DEFAULT_FORWARD) {
                            if let Ok(mut g) = LAST_TARGETING_FWD.try_lock() {
                                *g = [cur_fwd[0], cur_fwd[1], cur_fwd[2]];
                            }
                        }
                    }
                    if diagnostics() {
                        CyberpunkVR_GazeTargetState = rcx;
                        CyberpunkVR_GazeTargetUpdates += centered as u64;
                    }
                }
            }
        }
        CyberpunkVR_SmartBarrelState.store(outcome, Ordering::Relaxed);
        result
    }
}
unsafe fn rd<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's live object (the C++ memcpy's from it unguarded).
    unsafe { core::ptr::read_unaligned(at as *const T) }
}
unsafe fn wr<T: Copy>(at: usize, v: T) {
    // SAFETY: as rd.
    unsafe { core::ptr::write_unaligned(at as *mut T, v) }
}
const DEGREES: f32 = 180.0 / core::f32::consts::PI;
/// The targeting state's owner (+0), its entity (+8) and its active flag (+24) name this player.
unsafe fn targeting_owned(state: usize, player: usize, entity: u64) -> bool {
    // SAFETY: the targeting state.
    unsafe { rd::<usize>(state) == player && rd::<u64>(state + 8) == entity && rd::<u32>(state + 24) != 0 }
}
/// Camera/TakeoverTargeting.hpp IsSourceCacheForward.
fn is_source_cache_forward(cached: &[f32; 4], f: &[f32; 3], w: f32) -> bool {
    if cached.iter().any(|v| !v.is_finite()) {
        return false;
    }
    let length = cached[0] * cached[0] + cached[1] * cached[1] + cached[2] * cached[2];
    cached[3] == w && (length - 1.0).abs() < 0.01 && cached[0] * f[0] + cached[1] * f[1] + cached[2] * f[2] > 0.5
}
/// Camera/TakeoverTargeting.hpp CenterHeadGaze: re-aim the native head-gaze cache without moving its origin.
unsafe fn center_head_gaze(state: usize, player: usize, entity: u64, tangent_y: f32) -> bool {
    if state == 0 || player == 0 || entity == 0 || !tangent_y.is_finite() || tangent_y.abs() > 1.0 || tangent_y == 0.0 {
        return false;
    }
    // SAFETY (whole body): the targeting state the original just refreshed.
    unsafe {
        if !targeting_owned(state, player, entity) {
            return false;
        }
        let pose: [f32; 8] = rd(state + TARGETING_CAMERA_TRANSFORM);
        let old: [f32; 4] = rd(state + TARGETING_DEFAULT_FORWARD);
        if pose.iter().any(|v| !v.is_finite()) || old.iter().any(|v| !v.is_finite()) {
            return false;
        }
        let n = pose[4] * pose[4] + pose[5] * pose[5] + pose[6] * pose[6] + pose[7] * pose[7];
        if n < 0.5 || n > 1.5 {
            return false;
        }
        let inv = 1.0 / sqrt(n);
        let (x, y, z, w) = (pose[4] * inv, pose[5] * inv, pose[6] * inv, pose[7] * inv);
        let f = [2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w)];
        if old[0] * f[0] + old[1] * f[1] + old[2] * f[2] < 0.98 {
            return false;
        }
        let up = [2.0 * (x * z + y * w), 2.0 * (y * z - x * w), 1.0 - 2.0 * (x * x + y * y)];
        let length = sqrt(1.0 + tangent_y * tangent_y);
        let forward = [(f[0] + tangent_y * up[0]) / length, (f[1] + tangent_y * up[1]) / length, (f[2] + tangent_y * up[2]) / length, old[3]];
        let angles = [0.0f32, -atan2(forward[2], hypot(forward[0], forward[1])) * DEGREES, atan2(-forward[0], forward[1]) * DEGREES];
        wr(state + TARGETING_DEFAULT_FORWARD, forward);
        wr(state + TARGETING_DEFAULT_ANGLES, angles);
        let source_cache: usize = rd(state + TARGETING_SOURCE_CACHE);
        if source_cache >= 0x10000 {
            let cached_at = source_cache + SOURCE_CACHE_FORWARD;
            if let Some(cached) = cvr_engine::code::read::<[f32; 4]>(cached_at) {
                if is_source_cache_forward(&cached, &f, old[3]) {
                    let _ = cvr_engine::code::write(cached_at, forward);
                }
            }
        }
        true
    }
}
/// Camera/TakeoverTargeting.hpp AimTargetingAlong (main's 7b830fd6c): smart guns lock onto targets in a cone around the
/// targeting system's default ray (broadphase stores each target's yaw and pitch against the default angles, +264FD4;
/// the smart handler scores and locks by those, +9115E8). In flat play that ray is the camera, which is also the gun; in
/// VR they are apart. The default ray and the targeting frustum are pointed along `barrel`: a drawn gun's barrel, or for
/// a smart gun the direction it notices targets along (smart_aim; its barrel is checked in apply_barrel_gate). Only
/// directions move: the origin stays the camera's. The frustum turns by the shortest arc from the camera ray to `barrel`
/// about the camera position, so the targets it points at survive broadphase even when the head looks elsewhere. An
/// AimAlong code.
unsafe fn aim_targeting_along(state: usize, player: usize, entity: u64, barrel: &[f32; 3]) -> i32 {
    if state == 0 || player == 0 || entity == 0 {
        return AIM_BAD_INPUT;
    }
    if barrel.iter().any(|v| !v.is_finite()) {
        return AIM_BAD_INPUT;
    }
    let length = sqrt(barrel[0] * barrel[0] + barrel[1] * barrel[1] + barrel[2] * barrel[2]);
    if !(0.5..=1.5).contains(&length) {
        return AIM_BAD_INPUT;
    }
    // SAFETY (whole body): the targeting state the original just refreshed (the C++ memcpy's it unguarded).
    unsafe {
        if !targeting_owned(state, player, entity) {
            return AIM_NOT_PLAYER;
        }
        let pose: [f32; 8] = rd(state + TARGETING_CAMERA_TRANSFORM);
        let old: [f32; 4] = rd(state + TARGETING_DEFAULT_FORWARD);
        if pose.iter().any(|v| !v.is_finite()) || old.iter().any(|v| !v.is_finite()) {
            return AIM_BAD_POSE;
        }
        let n = pose[4] * pose[4] + pose[5] * pose[5] + pose[6] * pose[6] + pose[7] * pose[7];
        if !(0.5..=1.5).contains(&n) {
            return AIM_BAD_POSE;
        }
        let inv = 1.0 / sqrt(n);
        let (x, y, z, w) = (pose[4] * inv, pose[5] * inv, pose[6] * inv, pose[7] * inv);
        let f = [2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w)];
        if old[2].abs() > 0.25 && !LOGGED_PITCH_SIGN.swap(true, Ordering::Relaxed) {
            let orig_angles: [f32; 3] = rd(state + TARGETING_DEFAULT_ANGLES);
            cvr_host::log!(
                "[aim] TargetingDefaultAngles pitch check: orig_fwd=({:.3},{:.3},{:.3}) orig_angles=({:.2},{:.2},{:.2}) neg_atan2={:.2}\n",
                old[0], old[1], old[2], orig_angles[0], orig_angles[1], orig_angles[2],
                -atan2(old[2], hypot(old[0], old[1])) * DEGREES
            );
        }
        // A non-camera ray (a scripted aiming override) is left alone, unless `old` is our own previous-frame
        // smart-gun barrel vector (which differs from head forward whenever the gun is aimed >11.5 deg off gaze).
        let prev_barrel = load_last_smart_barrel();
        let matches_prev_barrel = prev_barrel.is_some_and(|pb| old[0] * pb[0] + old[1] * pb[1] + old[2] * pb[2] >= 0.98);
        if old[0] * f[0] + old[1] * f[1] + old[2] * f[2] < 0.98 && !matches_prev_barrel {
            return AIM_SCRIPTED_RAY;
        }
        let b = [barrel[0] / length, barrel[1] / length, barrel[2] / length];
        // The shortest arc camera ray -> barrel: q = (f x b, 1 + f.b), normalised.
        let dot = f[0] * b[0] + f[1] * b[1] + f[2] * b[2];
        if dot < -0.95 {
            return AIM_OPPOSITE;
        }
        let mut q = [f[1] * b[2] - f[2] * b[1], f[2] * b[0] - f[0] * b[2], f[0] * b[1] - f[1] * b[0], 1.0 + dot];
        let qn = 1.0 / sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
        for v in q.iter_mut() {
            *v *= qn;
        }
        let rotate = |v: &[f32; 4]| -> [f32; 3] {
            let t = [2.0 * (q[1] * v[2] - q[2] * v[1]), 2.0 * (q[2] * v[0] - q[0] * v[2]), 2.0 * (q[0] * v[1] - q[1] * v[0])];
            [
                v[0] + q[3] * t[0] + q[1] * t[2] - q[2] * t[1],
                v[1] + q[3] * t[1] + q[2] * t[0] - q[0] * t[2],
                v[2] + q[3] * t[2] + q[0] * t[1] - q[1] * t[0],
            ]
        };
        let mut planes: [[f32; 4]; TARGETING_FRUSTUM_PLANES] = rd(state + TARGETING_FRUSTUM);
        if planes.iter().flatten().any(|v| !v.is_finite()) {
            return AIM_BAD_FRUSTUM;
        }
        // n' = R n; the plane keeps passing through the camera position p: d' = d + n.p - n'.p.
        let p = &pose;
        for plane in planes.iter_mut() {
            let turned = rotate(plane);
            plane[3] += plane[0] * p[0] + plane[1] * p[1] + plane[2] * p[2] - (turned[0] * p[0] + turned[1] * p[1] + turned[2] * p[2]);
            plane[0] = turned[0];
            plane[1] = turned[1];
            plane[2] = turned[2];
        }
        let forward = [b[0], b[1], b[2], old[3]];
        let angles = [0.0f32, -atan2(forward[2], hypot(forward[0], forward[1])) * DEGREES, atan2(-forward[0], forward[1]) * DEGREES];
        wr(state + TARGETING_FRUSTUM, planes);
        wr(state + TARGETING_DEFAULT_FORWARD, forward);
        wr(state + TARGETING_DEFAULT_ANGLES, angles);
        let source_cache: usize = rd(state + TARGETING_SOURCE_CACHE);
        if source_cache >= 0x10000 {
            let cached_at = source_cache + SOURCE_CACHE_FORWARD;
            if let Some(cached) = cvr_engine::code::read::<[f32; 4]>(cached_at) {
                // Validated against either the camera ray or our own previously written barrel vector.
                let valid = is_source_cache_forward(&cached, &f, old[3])
                    || prev_barrel.is_some_and(|pb| is_source_cache_forward(&cached, &pb, old[3]));
                if valid {
                    let _ = cvr_engine::code::write(cached_at, forward);
                }
            }
        }
        store_last_smart_barrel(Some(b));
        AIM_APPLIED
    }
}
/// Camera/TakeoverTargeting.hpp RefreshTakeoverTargeting: the default ray from the active (device) camera.
unsafe fn refresh_takeover_targeting(state: usize, player: usize, entity: u64) -> bool {
    if state == 0 || player == 0 || entity == 0 {
        return false;
    }
    // SAFETY (whole body): as center_head_gaze.
    unsafe {
        if !targeting_owned(state, player, entity) {
            return false;
        }
        let pose: [f32; 8] = rd(state + TARGETING_CAMERA_TRANSFORM);
        if pose.iter().any(|v| !v.is_finite()) {
            return false;
        }
        let n = pose[4] * pose[4] + pose[5] * pose[5] + pose[6] * pose[6] + pose[7] * pose[7];
        if n < 0.5 || n > 1.5 {
            return false;
        }
        let inv = 1.0 / sqrt(n);
        let (x, y, z, w) = (pose[4] * inv, pose[5] * inv, pose[6] * inv, pose[7] * inv);
        let position = [pose[0], pose[1], pose[2], 1.0f32];
        let forward = [2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + x * w), 1.0f32];
        let angles = [0.0f32, -atan2(forward[2], hypot(forward[0], forward[1])) * DEGREES, atan2(-forward[0], forward[1]) * DEGREES];
        wr(state + TARGETING_DEFAULT_POSITION, position);
        wr(state + TARGETING_DEFAULT_FORWARD, forward);
        wr(state + TARGETING_DEFAULT_ANGLES, angles);
        true
    }
}

// ---- POSE COPY @0x5E3530 (dest = rcx, source = rdx) ----
#[no_mangle]
pub unsafe extern "C" fn Hooked_WaPoseCopy(rcx: usize, rdx: usize, r8: usize, r9: usize) -> usize {
    let mut source = PoseReceipt::default();
    // SAFETY: the pose ledger and the engine's original copy.
    unsafe {
        cvr_pose_capture(rdx, &mut source);
        let original: Fn4 = core::mem::transmute::<*mut c_void, Fn4>(POSE_COPY_ORIG);
        let result = original(rcx, rdx, r8, r9);
        cvr_pose_transfer(&source, rcx);
        result
    }
}

// ---- NATIVE HITSCAN, FROM THE MUZZLE ----
/// The barrel as the rest of the port publishes it: the muzzle slot's world position (shared[200..202], valid at
/// [203]) and the muzzle transform's world +Y axis (shared[24..26], valid at [27]).
unsafe fn muzzle() -> Option<([f32; 3], [f32; 3])> {
    // SAFETY: the shared block.
    unsafe {
        let sh = g_pSharedHands;
        if sh.is_null() || *sh.add(203) < 0.5 || *sh.add(27) < 0.5 {
            return None;
        }
        let pos = [*sh.add(200), *sh.add(201), *sh.add(202)];
        let (fx, fy, fz) = (*sh.add(24), *sh.add(25), *sh.add(26));
        let l2 = fx * fx + fy * fy + fz * fz;
        if l2 < 0.25 {
            return None;
        }
        let inv = 1.0 / sqrt(l2);
        Some((pos, [fx * inv, fy * inv, fz * inv]))
    }
}
#[derive(Clone, Copy)]
struct Ray {
    mine: bool,
    left_gun: bool,
    muzzle_seq: u32,
    context: usize,
    origin: [f32; 3],
    physical_muzzle: [f32; 3],
    muzzle_forward: [f32; 3],
    cone_centre: [f32; 3],
    have_centre: bool,
}
thread_local! {
    static RAY: Cell<Ray> = const {
        Cell::new(Ray {
            mine: false,
            left_gun: false,
            muzzle_seq: u32::MAX,
            context: 0,
            origin: [0.0; 3],
            physical_muzzle: [0.0; 3],
            muzzle_forward: [0.0; 3],
            cone_centre: [0.0; 3],
            have_centre: false,
        })
    };
}
/// The left gun's round latch while two guns are in hand.
static RECOIL_SEEN_LEFT: AtomicI32 = AtomicI32::new(-1);
/// FNV1a64("attackData"): the shot's AttackData, its weapon the firing entity (EffectPreAction_PreAttack writes it
/// from EffectScriptContext.GetWeapon before PhysicalRay runs).
const ATTACK_DATA: u64 = red4ext_abi::fnv::fnv1a64(b"attackData");
/// The RTTI type a typed AttackData handle carries in the shared data (a typed handle, not a pointer guessed at).
fn attack_data_type() -> usize {
    static TYPE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TYPE.get_or_init(|| {
        red4ext_abi::rtti::RttiSystem::get()
            .and_then(|r| r.get_type(red4ext_abi::cname::CName::hashed("handle:gamedamageAttackData")))
            .map_or(0, |t| t as *const _ as usize)
    })
}
/// The shot's first ray, keyed by the muzzle sequence (the cone centre).
static CONE: Mutex<[(u32, [f32; 3]); 2]> = Mutex::new([(u32::MAX, [0.0; 3]); 2]);

/// Range and alignment only (ProvPlausiblePtr in src/Natives/OrientationProvider.cpp).
fn plausible_ptr(p: usize) -> bool {
    (0x10000..0x0000_7FFF_FFFF_FFFF).contains(&p) && p & 7 == 0
}
/// The shot's shared-data container: its keys, count and values (blackboard vtable +0x108's fields).
fn container(bb: usize) -> Option<(usize, u32, usize)> {
    Some((read::<usize>(bb + 0x48)?, read::<u32>(bb + 0x54)?, read::<usize>(bb + 0x58)?))
}
/// WHOSE RAY IS THIS: the effect's own playerOwnedWeapon flag, next to weaponItemRecord.
fn player_owned_weapon(bb: usize) -> bool {
    if bb == 0 || !plausible_ptr(bb) {
        return false;
    }
    let Some((keys, count, vals)) = container(bb) else { return false };
    if keys == 0 || vals == 0 || count == 0 || count > 256 || !plausible_ptr(keys) || !plausible_ptr(vals) {
        return false;
    }
    let (mut from_weapon, mut player_owned) = (false, false);
    for i in 0..count as usize {
        let Some(key) = read::<u64>(keys + i * 8) else { return false };
        if key != PLAYER_OWNED_WEAPON && key != WEAPON_ITEM_RECORD {
            continue;
        }
        let entry = vals + i * 24;
        let Some(tag) = read::<u64>(entry) else { return false };
        if tag & !1 == 0 {
            continue; // empty slot
        }
        if key == WEAPON_ITEM_RECORD {
            from_weapon = true;
        } else {
            let Some(v) = read::<u8>(entry + 8) else { return false };
            player_owned = v != 0;
        }
    }
    from_weapon && player_owned
}
/// True when the effect's blackboard marks a secondary/tertiary ricochet bounce (`ricocheted == true`).
/// Bounced rays originate on the impact surface along the reflected/snapped vector; hijacking them back to the
/// muzzle whenever the wall is within 3 m would break close-range ricochets.
fn is_ricocheted(bb: usize) -> bool {
    if bb == 0 || !plausible_ptr(bb) {
        return false;
    }
    let Some((keys, count, vals)) = container(bb) else { return false };
    if keys == 0 || vals == 0 || count == 0 || count > 256 || !plausible_ptr(keys) || !plausible_ptr(vals) {
        return false;
    }
    for i in 0..count as usize {
        let Some(key) = read::<u64>(keys + i * 8) else { return false };
        if key != RICOCHETED {
            continue;
        }
        let entry = vals + i * 24;
        let Some(tagged) = read::<u64>(entry) else { return false };
        if tagged & !1 == 0 {
            return false;
        }
        let data = if tagged & 1 != 0 {
            entry + 8
        } else {
            let Some(p) = read::<usize>(entry + 8) else { return false };
            if !plausible_ptr(p) {
                return false;
            }
            p
        };
        return read::<u8>(data).is_some_and(|v| v != 0);
    }
    false
}
/// Read a finite `Vector4` entry from an `EffectSharedData` blackboard without mutating it.
fn read_shared_vector4(bb: usize, want_key: u64) -> Option<[f32; 4]> {
    if bb == 0 || !plausible_ptr(bb) {
        return None;
    }
    let (keys, count, vals) = container(bb)?;
    if keys == 0 || vals == 0 || count == 0 || count > 256 || !plausible_ptr(keys) || !plausible_ptr(vals) {
        return None;
    }
    for i in 0..count as usize {
        if read::<u64>(keys + i * 8)? != want_key {
            continue;
        }
        let entry = vals + i * 24;
        let tagged = read::<u64>(entry)?;
        if tagged & !1 == 0 {
            return None;
        }
        let data = if tagged & 1 != 0 { entry + 8 } else { read::<usize>(entry + 8)? };
        if !plausible_ptr(data) {
            return None;
        }
        let v = read::<[f32; 4]>(data)?;
        return v.iter().all(|c| c.is_finite()).then_some(v);
    }
    None
}
/// Resolve the active VR gun muzzle and unit barrel forward for a preview effect callback.
unsafe fn preview_muzzle(weak_weapon: usize) -> Option<([f32; 3], [f32; 3], bool)> {
    // SAFETY: reads exported shared hands block and compares the weak handle's raw weapon pointer without dereferencing it.
    unsafe {
        let sh = g_pSharedHands;
        if !sh.is_null() && *sh.add(K_DUAL_WIELD_ACTIVE) >= 0.5 && *sh.add(K_LEFT_MUZZLE_VALID) >= 0.5 {
            if let Some(weapon_ptr) = read::<usize>(weak_weapon) {
                if super::provider::shot_weapon_side(weapon_ptr) == Some(true) {
                    let m = [*sh.add(K_LEFT_MUZZLE_POS), *sh.add(K_LEFT_MUZZLE_POS + 1), *sh.add(K_LEFT_MUZZLE_POS + 2)];
                    let f = [*sh.add(K_LEFT_MUZZLE_FWD), *sh.add(K_LEFT_MUZZLE_FWD + 1), *sh.add(K_LEFT_MUZZLE_FWD + 2)];
                    let l2 = f[0] * f[0] + f[1] * f[1] + f[2] * f[2];
                    if l2 > 0.25 && m.iter().all(|v| v.is_finite()) && f.iter().all(|v| v.is_finite()) {
                        let inv = 1.0 / sqrt(l2);
                        return Some((m, [f[0] * inv, f[1] * inv, f[2] * inv], true));
                    }
                }
            }
        }
        let (m, f) = muzzle()?;
        if !m.iter().all(|v| v.is_finite()) || !f.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some((m, f, false))
    }
}
/// Validate a candidate VR preview muzzle against the engine's camera-crosshair origin and apply any sight-line lift.
fn compute_preview_origin(orig_pos: &[f32; 3], physical_muzzle: &[f32; 3], lift: Option<[f32; 3]>) -> Option<[f32; 3]> {
    let dx = orig_pos[0] - physical_muzzle[0];
    let dy = orig_pos[1] - physical_muzzle[1];
    let dz = orig_pos[2] - physical_muzzle[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() || dist_sq > 3.0 * 3.0 {
        return None;
    }
    let l = lift.unwrap_or([0.0; 3]);
    let out = [physical_muzzle[0] + l[0], physical_muzzle[1] + l[1], physical_muzzle[2] + l[2]];
    out.iter().all(|v| v.is_finite()).then_some(out)
}
/// Per-frame preview aim updater (`sub_1420C5D40`, attached by `SetPreviewActive` and `Update`):
/// after vanilla populates `"position"`/`"forward"` from the headset crosshair ray, overwrite them with the VR gun
/// muzzle and barrel forward (plus sight-line lift) so ricochet/pierce/damage previews track the held weapon and match
/// where fired hitscan bullets actually land.
#[no_mangle]
pub unsafe extern "C" fn Hooked_PreviewAimUpdate(weak_weapon: usize, effect_ctx: usize) {
    // SAFETY: `PREVIEW_AIM_UPDATE_ORIG` is initialized by `install_chain` before the hook is active.
    unsafe {
        let original: PreviewAimUpdateFn = core::mem::transmute::<*mut c_void, PreviewAimUpdateFn>(PREVIEW_AIM_UPDATE_ORIG);
        original(weak_weapon, effect_ctx);
        CyberpunkVR_RicochetPreviewCalls.fetch_add(1, Ordering::Relaxed);
        if CyberpunkVR_HitscanFromMuzzle == 0 || !super::xr_calls::session_running() {
            return;
        }
        if weak_weapon == 0 || effect_ctx == 0 || !plausible_ptr(weak_weapon) || !plausible_ptr(effect_ctx) {
            return;
        }
        let player = cvr_roomscale_player_identity();
        if player == 0 || read::<usize>(effect_ctx + 0x08) != Some(player) {
            return;
        }
        let Some(shared_data) = read::<usize>(effect_ctx + 0x48) else { return };
        if !plausible_ptr(shared_data) {
            return;
        }
        let Some((physical_muzzle, forward, left_gun)) = preview_muzzle(weak_weapon) else { return };
        let Some(orig_pos4) = read_shared_vector4(shared_data, POSITION) else { return };
        let orig_fwd4 = read_shared_vector4(shared_data, FORWARD).unwrap_or([0.0; 4]);
        let lift = if !left_gun { sight_line_offset(&forward) } else { None };
        let Some(final_origin) = compute_preview_origin(&[orig_pos4[0], orig_pos4[1], orig_pos4[2]], &physical_muzzle, lift) else {
            return;
        };
        let keys = shared_ray_keys_impl(shared_data, false);
        if !keys.has_pos_fwd {
            return;
        }
        if write_shared_vector4(shared_data, POSITION, &final_origin, 1.0)
            && write_shared_vector4(shared_data, FORWARD, &forward, 0.0)
        {
            let mut wrote_muzzle = false;
            if keys.has_muzzle {
                wrote_muzzle |= write_shared_vector4(shared_data, MUZZLE_POSITION, &physical_muzzle, 1.0);
            }
            if keys.has_muzzle_orig {
                wrote_muzzle |= write_shared_vector4(shared_data, MUZZLE_POSITION_ORIGINAL, &physical_muzzle, 1.0);
            }
            CyberpunkVR_RicochetPreviewRedirected.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut d) = LAST_PREVIEW_DIAG.try_lock() {
                *d = PreviewAimDiag {
                    orig_pos: [orig_pos4[0], orig_pos4[1], orig_pos4[2]],
                    orig_fwd: [orig_fwd4[0], orig_fwd4[1], orig_fwd4[2]],
                    vr_origin: final_origin,
                    vr_fwd: forward,
                    vr_muzzle: physical_muzzle,
                    left_gun,
                    wrote_muzzle,
                };
            }
        }
    }
}
/// WHICH GUN FIRED, WITH TWO IN HAND (main's 66872b5a7): the shot's AttackData weapon against the two published guns,
/// then its weaponItemRecord against the two records (two guns of one model have the same record); unknown is the right
/// gun. The triggers and alternation no longer decide: Hurricane fires after the triggers are released.
unsafe fn left_gun_fired(bb: usize) -> Option<([f32; 3], [f32; 3])> {
    // SAFETY (whole body): the shared block, the blackboard through SEH reads, the exported diagnostics.
    unsafe {
        let sh = g_pSharedHands;
        if sh.is_null() || *sh.add(K_DUAL_WIELD_ACTIVE) < 0.5 || *sh.add(K_LEFT_MUZZLE_VALID) < 0.5 {
            return None;
        }
        let (keys, count, vals) = container(bb)?;
        if keys == 0 || vals == 0 || count == 0 || count > 256 {
            return None;
        }
        let mut record = 0u32;
        let mut side: Option<bool> = None;
        for i in 0..count as usize {
            let key = read::<u64>(keys + i * 8)?;
            if key != WEAPON_ITEM_RECORD && key != ATTACK_DATA {
                continue;
            }
            let entry = vals + i * 24;
            let tagged = read::<u64>(entry)?;
            if key == ATTACK_DATA {
                // a Variant: its type (low bit: the value inline), then the value or a pointer to it
                let ty = (tagged & !1) as usize;
                let expected = attack_data_type();
                if ty != 0 && ty == expected {
                    let data = if tagged & 1 != 0 { entry + 8 } else { read::<usize>(entry + 8)? };
                    let attack = read::<usize>(data)?;
                    if plausible_ptr(attack) {
                        // AttackData.weapon, a weak handle at +0x68: its instance
                        side = super::provider::shot_weapon_side(read::<usize>(attack + 0x68)?);
                    }
                }
                continue;
            }
            let instance = read::<usize>(entry + 8)?;
            if tagged & !1 != 0 && plausible_ptr(instance) {
                record = read::<u32>(instance + 0x40)?;
            }
        }
        let records = volatile(&raw const CyberpunkVR_DualWieldRecords);
        let (left_record, right_record) = (records[0], records[1]);
        let hands = *sh.add(K_DUAL_WIELD_ACTIVE) as i32;
        let left_trigger = hands & K_DUAL_WIELD_LEFT_FIRES != 0;
        let right_trigger = hands & K_DUAL_WIELD_RIGHT_FIRES != 0;
        let (mut left, mut path) = (false, 0);
        if let Some(l) = side {
            (left, path) = (l, 4);
        } else if record != 0 && left_record != 0 && right_record != 0 && left_record != right_record {
            left = record == left_record;
            path = 1;
        }
        if diagnostics() {
            CyberpunkVR_DebugDualShot =
                [if left { 1.0 } else { 0.0 }, path as f32, if left_trigger { 1.0 } else { 0.0 }, if right_trigger { 1.0 } else { 0.0 }];
            CyberpunkVR_DebugDualShotRecord = [record, left_record, right_record];
        }
        if !left {
            return None;
        }
        let m = [*sh.add(K_LEFT_MUZZLE_POS), *sh.add(K_LEFT_MUZZLE_POS + 1), *sh.add(K_LEFT_MUZZLE_POS + 2)];
        let f = [*sh.add(K_LEFT_MUZZLE_FWD), *sh.add(K_LEFT_MUZZLE_FWD + 1), *sh.add(K_LEFT_MUZZLE_FWD + 2)];
        let l2 = f[0] * f[0] + f[1] * f[1] + f[2] * f[2];
        if !(l2 > 0.25) {
            return None;
        }
        let inv = 1.0 / sqrt(l2);
        Some((m, [f[0] * inv, f[1] * inv, f[2] * inv]))
    }
}
/// Safe public wrapper around [`sight_line_offset`] so consumers like the H10 shooting range
/// apply the exact same bore-to-sight-line lift as `Hooked_WaPhysicalRayOrigin`.
pub fn current_sight_line_offset(forward: &[f32; 3]) -> Option<[f32; 3]> {
    // SAFETY: reads exported sight-line globals with staleness/finiteness guards.
    unsafe { sight_line_offset(forward) }
}
/// Hooks/SightLine.hpp SightLineOffset: the bore-to-sight-line offset for a shot along `forward`.
pub(crate) unsafe fn sight_line_offset(forward: &[f32; 3]) -> Option<[f32; 3]> {
    // SAFETY: the exported offset and its tick.
    unsafe {
        if CyberpunkVR_HitscanFromSightLine == 0 {
            return None;
        }
        let tick = volatile(&raw const CyberpunkVR_SightLineTick);
        if tick == 0 || GetTickCount64().wrapping_sub(tick) > 250 {
            return None;
        }
        let o = volatile(&raw const CyberpunkVR_SightLineOffset);
        let (mut x, mut y, mut z) = (o[0], o[1], o[2]);
        let fl2 = forward[0] * forward[0] + forward[1] * forward[1] + forward[2] * forward[2];
        if !fl2.is_finite() || fl2 < 0.25 {
            return None;
        }
        let along = (x * forward[0] + y * forward[1] + z * forward[2]) / fl2;
        x -= along * forward[0];
        y -= along * forward[1];
        z -= along * forward[2];
        let l2 = x * x + y * y + z * z;
        if !l2.is_finite() || l2 > 0.3 * 0.3 {
            return None;
        }
        Some([x, y, z])
    }
}
/// The cone centre: the game camera's forward as the locate site published it (game forward is +Y).
fn camera_forward(out: &mut [f32; 3]) -> bool {
    let q = volatile(&raw const g_lastLocateQuat);
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let n = x * x + y * y + z * z + w * w;
    if !n.is_finite() || n < 0.98 || n > 1.02 {
        return false;
    }
    out[0] = 2.0 * (x * y - z * w);
    out[1] = 1.0 - 2.0 * (x * x + z * z);
    out[2] = 2.0 * (y * z + x * w);
    out.iter().all(|v| v.is_finite())
}
fn rotation_between(from: &[f32; 3], to: &[f32; 3]) -> Option<[f32; 4]> {
    let (mut ax, mut ay, mut az) = (from[0], from[1], from[2]);
    let (mut bx, mut by, mut bz) = (to[0], to[1], to[2]);
    let al2 = ax * ax + ay * ay + az * az;
    let bl2 = bx * bx + by * by + bz * bz;
    if al2 < 1e-6 || bl2 < 1e-6 {
        return None;
    }
    let ai = 1.0 / sqrt(al2);
    let bi = 1.0 / sqrt(bl2);
    ax *= ai;
    ay *= ai;
    az *= ai;
    bx *= bi;
    by *= bi;
    bz *= bi;
    // std::clamp(v, -1, 1)
    let d = ax * bx + ay * by + az * bz;
    let dot = if d < -1.0 {
        -1.0
    } else if 1.0 < d {
        1.0
    } else {
        d
    };
    if dot > 0.999_999 {
        return Some([0.0, 0.0, 0.0, 1.0]);
    }
    if dot < -0.999_999 {
        let rx = if ax.abs() < 0.9 { 1.0f32 } else { 0.0 };
        let ry = if rx == 0.0 { 1.0f32 } else { 0.0 };
        let rz = 0.0f32;
        let qx = ay * rz - az * ry;
        let qy = az * rx - ax * rz;
        let qz = ax * ry - ay * rx;
        let qi = 1.0 / sqrt(qx * qx + qy * qy + qz * qz);
        return Some([qx * qi, qy * qi, qz * qi, 0.0]);
    }
    let mut q = [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx, 1.0 + dot];
    let qi = 1.0 / sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
    for v in q.iter_mut() {
        *v *= qi;
    }
    Some(q)
}
fn rotate_vector(q: &[f32; 4], v: &[f32; 3]) -> [f32; 3] {
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [v[0] + q[3] * tx + (q[1] * tz - q[2] * ty), v[1] + q[3] * ty + (q[2] * tx - q[0] * tz), v[2] + q[3] * tz + (q[0] * ty - q[1] * tx)]
}
#[derive(Clone, Copy, Default)]
struct SharedRayKeys {
    has_pos_fwd: bool,
    has_muzzle: bool,
    has_muzzle_orig: bool,
}
/// Inspect which ray keys the shot's container already holds (nothing is ever ADDED to it).
unsafe fn shared_ray_keys(bb: usize) -> SharedRayKeys {
    // SAFETY: delegated to `shared_ray_keys_impl`.
    unsafe { shared_ray_keys_impl(bb, true) }
}
unsafe fn shared_ray_keys_impl(bb: usize, record_diag: bool) -> SharedRayKeys {
    let Some((keys, count, _)) = container(bb) else { return SharedRayKeys::default() };
    if keys == 0 || count == 0 || count > 256 || !plausible_ptr(keys) {
        return SharedRayKeys::default();
    }
    let mut list = [0u64; 256];
    for (i, k) in list.iter_mut().take(count as usize).enumerate() {
        let Some(v) = read::<u64>(keys + i * 8) else { return SharedRayKeys::default() };
        *k = v;
    }
    if record_diag && diagnostics() {
        let n = count.min(63) as usize;
        // SAFETY: the exported key census.
        unsafe {
            for i in 0..n {
                CyberpunkVR_DebugPhysicalRayKeys[1 + i] = list[i];
            }
            CyberpunkVR_DebugPhysicalRayKeys[0] = count as u64;
        }
    }
    let list = &list[..count as usize];
    SharedRayKeys {
        has_pos_fwd: list.contains(&POSITION) && list.contains(&FORWARD),
        has_muzzle: list.contains(&MUZZLE_POSITION),
        has_muzzle_orig: list.contains(&MUZZLE_POSITION_ORIGINAL),
    }
}
#[repr(C, align(16))]
struct Vector4([f32; 4]);
/// Through the engine's own typed setter, only while its prologue is the one the port was written against.
unsafe fn write_shared_vector4(bb: usize, key: u64, value: &[f32; 3], w: f32) -> bool {
    let exe = EXE.load(Ordering::Relaxed);
    if bb == 0 || exe == 0 {
        return false;
    }
    if !value.iter().all(|v| v.is_finite()) {
        return false;
    }
    if SETTER_MATCHES.load(Ordering::Relaxed) < 0 {
        let mut bytes = [0u8; 7];
        let matches = read_bytes(exe + SHARED_VECTOR4_SET, &mut bytes) && bytes == SHARED_VECTOR4_SET_BYTES;
        SETTER_MATCHES.store(matches as i8, Ordering::Relaxed);
    }
    if SETTER_MATCHES.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let v = Vector4([value[0], value[1], value[2], w]);
    type Setter = unsafe extern "C" fn(usize, *const u64, *const f32, u8) -> bool;
    // SAFETY: the engine's setter, checked above, with the blackboard its own evaluator has just used.
    unsafe { core::mem::transmute::<usize, Setter>(exe + SHARED_VECTOR4_SET)(bb, &key, v.0.as_ptr(), 0) }
}
unsafe fn evaluate(rcx: usize, rdx: usize, out: *mut f32) -> i8 {
    let eval = EVAL.load(Ordering::Relaxed);
    if eval != 0 {
        // SAFETY: explicit evaluator bound by tests.
        return unsafe { core::mem::transmute::<usize, EvalFn>(eval)(rcx, rdx, out) };
    }
    if rcx == 0 {
        return 0;
    }
    // SAFETY: 2.51 inlined the wrapper into `call qword ptr [rax+0D8h]` where rax = *(usize*)rcx.
    unsafe {
        let vt = *(rcx as *const *const usize);
        let f = *vt.add(0xD8 / 8);
        core::mem::transmute::<usize, EvalFn>(f)(rcx, rdx, out)
    }
}

/// The origin evaluator's callsite: the camera-space origin becomes the muzzle (or the sight line).
#[no_mangle]
pub unsafe extern "C" fn Hooked_WaPhysicalRayOrigin(rcx: usize, rdx: usize, out: *mut f32) -> i8 {
    let mut ray = RAY.with(Cell::get);
    ray.mine = false;
    ray.muzzle_seq = u32::MAX;
    ray.context = 0;
    ray.have_centre = false;
    ray.muzzle_forward = [0.0; 3];
    RAY.with(|r| r.set(ray));
    // SAFETY (whole body): the engine's evaluator and its out-buffer, the shared block, the plugin's globals.
    unsafe {
        let result = evaluate(rcx, rdx, out);
        count(&CyberpunkVR_DebugPhysicalRayCalls);
        if result == 0 || out.is_null() || CyberpunkVR_HitscanFromMuzzle == 0 {
            return result;
        }
        // THE FREE CHECKS COME FIRST: the muzzle and the staleness bound, then whose ray it is.
        let Some((mut muzzle, mut forward)) = muzzle() else { return result };
        let dx = *out - muzzle[0];
        let dy = *out.add(1) - muzzle[1];
        let dz = *out.add(2) - muzzle[2];
        let distance_sq = dx * dx + dy * dy + dz * dz;
        if !distance_sq.is_finite() || distance_sq > 3.0 * 3.0 {
            count(&CyberpunkVR_DebugPhysicalRayStaleMuzzle);
            return result;
        }
        if !player_owned_weapon(rdx) {
            count(&CyberpunkVR_DebugPhysicalRayForeign);
            return result;
        }
        // Secondary/tertiary ricochet bounces copy `playerOwnedWeapon` from the parent shot, but already originate at
        // the bounce impact surface along the reflected/snapped vector. Never hijack them back to the gun muzzle.
        if is_ricocheted(rdx) {
            CyberpunkVR_RicochetBounceRaysSkipped.fetch_add(1, Ordering::Relaxed);
            return result;
        }
        let left = left_gun_fired(rdx);
        let left_gun = left.is_some();
        if let Some((m, f)) = left {
            muzzle = m;
            forward = f;
            count(&CyberpunkVR_DebugPhysicalRayLeftGun);
        }
        ray.mine = true;
        ray.left_gun = left_gun;
        ray.muzzle_seq = volatile(&raw const g_provMuzzleSeq);
        // Both bases sampled HERE, on the same instant, and carried to the forward callsite.
        ray.muzzle_forward = forward;
        ray.have_centre = camera_forward(&mut ray.cone_centre);
        count(&CyberpunkVR_DebugPhysicalRayMine);
        let mut lift = [0.0f32; 3];
        if !left_gun {
            if let Some(l) = sight_line_offset(&forward) {
                lift = l;
                count(&CyberpunkVR_DebugPhysicalRaySightLine);
                CyberpunkVR_DebugPhysicalRaySightLift = [l[0], l[1], l[2], sqrt(l[0] * l[0] + l[1] * l[1] + l[2] * l[2])];
            }
        }
        *out = muzzle[0] + lift[0];
        *out.add(1) = muzzle[1] + lift[1];
        *out.add(2) = muzzle[2] + lift[2];
        *out.add(3) = 1.0;
        ray.context = rdx;
        ray.origin = [*out, *out.add(1), *out.add(2)];
        ray.physical_muzzle = muzzle;
        RAY.with(|r| r.set(ray));
        count(&CyberpunkVR_DebugPhysicalRayOriginWrites);
        let recoil_seq = ray.muzzle_seq as i32;
        let recoil_seen = g_provRecoilSeqSeen.load(Ordering::SeqCst);
        if !left_gun
            && recoil_seen != recoil_seq
            && g_provRecoilSeqSeen.compare_exchange(recoil_seen, recoil_seq, Ordering::SeqCst, Ordering::SeqCst).is_ok()
        {
            RecoilOnShot();
            count(&CyberpunkVR_DebugPhysicalRayRecoil);
        }
        // ...and a round out of the LEFT gun kicks the left hand.
        let left_seen = RECOIL_SEEN_LEFT.load(Ordering::SeqCst);
        if left_gun && left_seen != recoil_seq && RECOIL_SEEN_LEFT.compare_exchange(left_seen, recoil_seq, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            RecoilOnShotLeft();
            count(&CyberpunkVR_DebugPhysicalRayRecoil);
        }
        result
    }
}

/// The forward evaluator's callsite: the ray rotated from the cone axis onto the barrel, then published back.
#[no_mangle]
pub unsafe extern "C" fn Hooked_WaPhysicalRayForward(rcx: usize, rdx: usize, out: *mut f32) -> i8 {
    // SAFETY (whole body): as Hooked_WaPhysicalRayOrigin.
    unsafe {
        let result = evaluate(rcx, rdx, out);
        let mut ray = RAY.with(Cell::get);
        let (redirect, left_gun, have_centre, centre, forward, shared_context, final_origin, physical_muzzle) =
            (ray.mine, ray.left_gun, ray.have_centre, ray.cone_centre, ray.muzzle_forward, ray.context, ray.origin, ray.physical_muzzle);
        ray.mine = false;
        ray.left_gun = false;
        ray.muzzle_seq = u32::MAX;
        ray.context = 0;
        ray.have_centre = false;
        RAY.with(|r| r.set(ray));
        if result == 0 || !redirect || out.is_null() || CyberpunkVR_HitscanFromMuzzle == 0 {
            return result;
        }
        let raw = [*out, *out.add(1), *out.add(2)];
        CyberpunkVR_DebugPhysicalRayRawForward = [raw[0], raw[1], raw[2], *out.add(3)];
        if have_centre && !LOGGED_SPREAD_AXIS.swap(true, Ordering::Relaxed) {
            let tgt = LAST_TARGETING_FWD.lock().map(|g| *g).unwrap_or([0.0; 3]);
            let dot_cam = raw[0] * centre[0] + raw[1] * centre[1] + raw[2] * centre[2];
            let dot_tgt = raw[0] * tgt[0] + raw[1] * tgt[1] + raw[2] * tgt[2];
            cvr_host::log!(
                "[aim] hitscan spread axis check: dot_cam={:.5} dot_tgt={:.5} raw=({:.3},{:.3},{:.3}) cam=({:.3},{:.3},{:.3}) tgt=({:.3},{:.3},{:.3})\n",
                dot_cam, dot_tgt, raw[0], raw[1], raw[2], centre[0], centre[1], centre[2], tgt[0], tgt[1], tgt[2]
            );
        }
        // Single-ray firearms zero out vanilla bloom by latching the first ray; shotguns (class 3) emit a
        // multi-pellet buckshot cone around the game camera forward, so centering shotguns on `camera_forward`
        // prevents Pellet #0's random spread from shifting the entire buckshot cloud off the sights.
        let mut cone_centre = centre;
        let mut have_cone = have_centre;
        let active_class = if left_gun && CyberpunkVR_WeaponClassLeft > 0 {
            CyberpunkVR_WeaponClassLeft
        } else {
            CyberpunkVR_WeaponClass
        };
        let use_camera_centre = CyberpunkVR_ConeCentreFromCamera != 0
            || (active_class == 3 && have_centre);
        if !use_camera_centre {
            let shot = volatile(&raw const g_provMuzzleSeq);
            let mut cones = CONE.lock().unwrap_or_else(|p| p.into_inner());
            let cone = &mut cones[usize::from(left_gun)];
            if cone.0 != shot {
                cone.0 = shot;
                cone.1 = raw;
                count(&CyberpunkVR_DebugConeFirstRay);
            }
            cone_centre = cone.1;
            have_cone = cone_centre[0] * cone_centre[0] + cone_centre[1] * cone_centre[1] + cone_centre[2] * cone_centre[2] > 1e-6;
        }
        // Deadeye 5° Silent Aim cone (worker-thread safe; LoS pre-verified on main thread).
        let aim_forward = sample_deadeye_aim(forward, left_gun).unwrap_or(forward);
        // Optional VR perk spread reduction (Tunnel Vision -20%, Bullet Ballet, Spice of Life): shrink angular
        // spread around `cone_centre` before mapping onto `aim_forward`.
        let mut eff_raw = raw;
        let spread_scale = f32::from_bits(PERK_SCALES.spread_scale.load(Ordering::Relaxed)).clamp(0.25, 1.5);
        if have_cone && (spread_scale - 1.0).abs() > 0.01 {
            let dot = (raw[0] * cone_centre[0] + raw[1] * cone_centre[1] + raw[2] * cone_centre[2]).clamp(-1.0, 1.0);
            if dot > 0.90 && dot < 0.999_999 {
                let bx = cone_centre[0] + (raw[0] - cone_centre[0]) * spread_scale;
                let by = cone_centre[1] + (raw[1] - cone_centre[1]) * spread_scale;
                let bz = cone_centre[2] + (raw[2] - cone_centre[2]) * spread_scale;
                let bl = sqrt(bx * bx + by * by + bz * bz);
                if bl > 1e-5 && bl.is_finite() {
                    eff_raw = [bx / bl, by / bl, bz / bl];
                }
            }
        }
        // ONE ROTATION, CONE AXIS -> BARREL AXIS, APPLIED TO THE PELLET AS IT CAME.
        let spread_delta = if have_cone {
            let Some(q) = rotation_between(&cone_centre, &aim_forward) else { return result };
            count(&CyberpunkVR_DebugPhysicalRayConeRays);
            q
        } else {
            let Some(q) = rotation_between(&eff_raw, &aim_forward) else { return result };
            q
        };
        let redirected = rotate_vector(&spread_delta, &eff_raw);
        let length_sq = redirected[0] * redirected[0] + redirected[1] * redirected[1] + redirected[2] * redirected[2];
        if length_sq < 1e-6 || !length_sq.is_finite() {
            return result;
        }
        let inv_length = 1.0 / sqrt(length_sq);
        *out = redirected[0] * inv_length;
        *out.add(1) = redirected[1] * inv_length;
        *out.add(2) = redirected[2] * inv_length;
        *out.add(3) = 0.0;
        CyberpunkVR_DebugPhysicalRayOutForward = [*out, *out.add(1), *out.add(2), *out.add(3)];
        count(&CyberpunkVR_DebugPhysicalRayForwardWrites);
        // The same effect, the same ray: what the impact and tracer consumers read is what was cast.
        if CyberpunkVR_HitscanSharedRay != 0 && shared_context != 0 && shared_context == rdx {
            let keys = shared_ray_keys(shared_context);
            if !keys.has_pos_fwd {
                count(&CyberpunkVR_DebugPhysicalRaySharedMissing);
            } else if write_shared_vector4(shared_context, POSITION, &final_origin, 1.0)
                && write_shared_vector4(shared_context, FORWARD, &[*out, *out.add(1), *out.add(2)], 0.0)
            {
                if keys.has_muzzle {
                    let _ = write_shared_vector4(shared_context, MUZZLE_POSITION, &physical_muzzle, 1.0);
                }
                if keys.has_muzzle_orig {
                    let _ = write_shared_vector4(shared_context, MUZZLE_POSITION_ORIGINAL, &physical_muzzle, 1.0);
                }
                count(&CyberpunkVR_DebugPhysicalRayShared);
            }
        }
        result
    }
}

// ---- installation ----
/// 2.51: the virtual evaluator callsite `call qword ptr [rax+0D8h]` (`FF 90 D8 00 00 00`, 6 bytes) redirected to
/// `hook` through a relay (`mov rax, hook; jmp rax`) in the trampoline arena (`E8 rel32 90`).
unsafe fn patch_physical_ray_at(exe: usize, site_rva: usize, hook: usize) -> bool {
    const EXPECTED: [u8; 6] = [0xFF, 0x90, 0xD8, 0x00, 0x00, 0x00];
    let callsite = exe + site_rva;
    let mut call = [0u8; 6];
    if !read_bytes(callsite, &mut call) || call != EXPECTED {
        return false;
    }
    let Some(relay) = allocate(callsite, 16) else { return false };
    let delta = relay as i64 - (callsite as i64 + 5);
    if delta < i32::MIN as i64 || delta > i32::MAX as i64 {
        return false;
    }
    let mut stub = [0x48u8, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0];
    stub[2..10].copy_from_slice(&(hook as u64).to_le_bytes());
    let mut patch = [0xE8u8, 0, 0, 0, 0, 0x90];
    patch[1..5].copy_from_slice(&(delta as i32).to_le_bytes());
    // SAFETY: fresh arena memory, then the verified 6-byte virtual call instruction.
    unsafe {
        write_code(relay, &stub);
        patch_bytes(callsite, &patch)
    }
}
unsafe fn install_physical_ray(exe: usize) -> bool {
    // SAFETY (whole body): the exported state, the game's code.
    unsafe {
        if CyberpunkVR_DebugPhysicalRayPatched == 1 {
            return true;
        }
        EVAL.store(0, Ordering::Relaxed);
        if !patch_physical_ray_at(exe, PHYSICAL_RAY_ORIGIN_CALLSITE, Hooked_WaPhysicalRayOrigin as *const () as usize) {
            CyberpunkVR_DebugPhysicalRayPatched = -1;
            return false;
        }
        if !patch_physical_ray_at(exe, PHYSICAL_RAY_FORWARD_CALLSITE, Hooked_WaPhysicalRayForward as *const () as usize) {
            CyberpunkVR_DebugPhysicalRayPatched = -2;
            return false;
        }
        CyberpunkVR_DebugPhysicalRayPatched = 1;
        true
    }
}
/// The camera pose bookkeeping asks for the copy hook itself (Hooks/CameraPoseTransport), so it must not depend on
/// the rest of this family having installed.
#[no_mangle]
pub unsafe extern "C" fn cvr_weapon_aim_ensure_pose_copy_hook() -> bool {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if POSE_COPY_INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    let detour = Detour {
        name: "PoseCopy",
        target: POSE_COPY,
        absolute: false,
        detour: Hooked_WaPoseCopy as *const c_void,
        original: &raw mut POSE_COPY_ORIG,
        expect: None,
    };
    // SAFETY: the detour has the target's signature and reads its trampoline from POSE_COPY_ORIG.
    let ok = unsafe { install_chain("WeaponAimPoseCopy", &[detour]) }.is_ok();
    POSE_COPY_INSTALLED.store(ok, Ordering::Release);
    ok
}
/// Installed at boot (src/Hooks/WeaponAim.cpp's registration), and again harmlessly from the CET native.
#[no_mangle]
pub unsafe extern "C" fn cvr_weapon_aim_install() -> bool {
    let exe = image_base();
    if exe == 0 {
        return false;
    }
    EXE.store(exe, Ordering::Relaxed);
    // SAFETY (whole body): the hooks above, each with its target's signature.
    unsafe {
        let ok = cvr_weapon_aim_ensure_pose_copy_hook();
        install_physical_ray(exe); // reports itself: CyberpunkVR_DebugPhysicalRayPatched
        if !TARGETING_INSTALLED.load(Ordering::Acquire) {
            let detour = Detour {
                name: "TargetingUpdate",
                target: TARGETING_UPDATE,
                absolute: false,
                detour: Hooked_WaTargetingUpdate as *const c_void,
                original: &raw mut TARGETING_ORIG,
                expect: None,
            };
            TARGETING_INSTALLED.store(install_chain("WeaponAimTargeting", &[detour]).is_ok(), Ordering::Release);
        }
        if !SMART_GUN_ASSIST_INSTALLED.load(Ordering::Acquire) {
            let detours = [
                Detour {
                    name: "SmartGunUpdate",
                    target: SMART_GUN_UPDATE,
                    absolute: false,
                    detour: Hooked_SmartGunUpdate as *const c_void,
                    original: &raw mut SMART_GUN_UPDATE_ORIG,
                    expect: Some(SMART_GUN_UPDATE_EXPECT),
                },
                Detour {
                    name: "SmartGunUpdateLockTimers",
                    target: SMART_GUN_UPDATE_LOCK_TIMERS,
                    absolute: false,
                    detour: Hooked_SmartGunUpdateLockTimers as *const c_void,
                    original: &raw mut SMART_GUN_LOCK_TIMERS_ORIG,
                    expect: Some(SMART_GUN_UPDATE_LOCK_TIMERS_EXPECT),
                },
            ];
            SMART_GUN_ASSIST_INSTALLED.store(install_chain("SmartGunAssist", &detours).is_ok(), Ordering::Release);
        }
        if !PREVIEW_AIM_INSTALLED.load(Ordering::Acquire) {
            let detour = Detour {
                name: "PreviewAimUpdate",
                target: PREVIEW_AIM_UPDATE,
                absolute: false,
                detour: Hooked_PreviewAimUpdate as *const c_void,
                original: &raw mut PREVIEW_AIM_UPDATE_ORIG,
                expect: Some(PREVIEW_AIM_UPDATE_EXPECT),
            };
            PREVIEW_AIM_INSTALLED.store(install_chain("PreviewAimUpdate", &[detour]).is_ok(), Ordering::Release);
        }
        CyberpunkVR_DebugWaInstalled = ok as i32;
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use red4ext_abi::fnv::fnv1a64;

    #[test]
    fn shared_ray_blackboard_hashes_match_engine() {
        assert_eq!(POSITION, fnv1a64(b"position"));
        assert_eq!(FORWARD, fnv1a64(b"forward"));
        assert_eq!(MUZZLE_POSITION, fnv1a64(b"muzzlePosition"));
        assert_eq!(MUZZLE_POSITION_ORIGINAL, fnv1a64(b"muzzlePositionOriginal"));
        assert_eq!(RICOCHETED, fnv1a64(b"ricocheted"));
    }

    #[test]
    fn ricocheted_and_shared_vector4_read_inline_and_heap_variants() {
        #[repr(C, align(8))]
        struct FakeBb {
            _pad0: [u8; 0x48],
            keys: usize,
            _pad1: u32,
            count: u32,
            vals: usize,
        }
        #[repr(C, align(8))]
        struct FakeVariant {
            tagged: u64,
            data: [u8; 16],
        }
        let heap_vec: [f32; 4] = [1.25, -2.5, 3.75, 1.0];
        let heap_bool: u8 = 1;
        let inline_vec: [f32; 4] = [0.0, 1.0, 0.0, 0.0];
        let mut inline_vec_bytes = [0u8; 16];
        for (i, f) in inline_vec.iter().enumerate() {
            inline_vec_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
        }
        let mut heap_vec_bytes = [0u8; 16];
        heap_vec_bytes[..8].copy_from_slice(&(&heap_vec as *const [f32; 4] as usize).to_le_bytes());
        let mut heap_bool_bytes = [0u8; 16];
        heap_bool_bytes[..8].copy_from_slice(&(&heap_bool as *const u8 as usize).to_le_bytes());

        let keys = [POSITION, FORWARD, RICOCHETED];
        let mut vals = [
            FakeVariant { tagged: 0x1000, data: heap_vec_bytes },           // out-of-line Vector4
            FakeVariant { tagged: 0x1001, data: inline_vec_bytes },         // inline Vector4
            FakeVariant { tagged: 0x2001, data: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] }, // inline Bool(true)
        ];
        let bb = FakeBb {
            _pad0: [0; 0x48],
            keys: keys.as_ptr() as usize,
            _pad1: 0,
            count: keys.len() as u32,
            vals: vals.as_ptr() as usize,
        };
        let bb_ptr = &bb as *const FakeBb as usize;
        assert_eq!(read_shared_vector4(bb_ptr, POSITION), Some(heap_vec));
        assert_eq!(read_shared_vector4(bb_ptr, FORWARD), Some(inline_vec));
        assert_eq!(read_shared_vector4(bb_ptr, MUZZLE_POSITION), None);
        assert!(is_ricocheted(bb_ptr));

        // Flip inline Bool -> false.
        vals[2].data[0] = 0;
        assert!(!is_ricocheted(bb_ptr));

        // Out-of-line Bool(true).
        vals[2] = FakeVariant { tagged: 0x2000, data: heap_bool_bytes };
        let _ = core::hint::black_box(&vals);
        assert!(is_ricocheted(bb_ptr));
    }

    #[test]
    fn compute_preview_origin_enforces_staleness_and_applies_lift() {
        let cam = [10.0, 20.0, 1.7];
        let muzzle = [10.3, 20.4, 1.4];
        assert_eq!(compute_preview_origin(&cam, &muzzle, None), Some(muzzle));
        let lifted = compute_preview_origin(&cam, &muzzle, Some([0.0, 0.0, 0.04])).unwrap();
        assert!((lifted[2] - 1.44).abs() < 1e-6);

        // Stale muzzle > 3 m from camera origin is rejected.
        let far_muzzle = [14.0, 20.0, 1.4];
        assert_eq!(compute_preview_origin(&cam, &far_muzzle, None), None);
    }

    #[test]
    fn smart_cone_scaling_respects_zero_and_cap() {
        assert_eq!(scale_smart_angle(0.0, 1.4), 0.0);
        assert!((scale_smart_angle(7.0, 1.4) - 9.8).abs() < 1e-4);
        assert_eq!(scale_smart_angle(30.0, 1.4), SMART_ANGLE_MAX_DEG);
        assert_eq!(scale_smart_angle(45.0, 1.4), 45.0);
        assert_eq!(scale_smart_angle(7.0, 1.0), 7.0);
    }

    #[test]
    fn locking_grace_holds_brief_drift_and_expires_cleanly() {
        let grace = 0.45;
        let mut state = SMART_STATE_VISIBLE;
        let mut unlocking = 0.0;

        // Drift outside cone while Locking (time_locking=0.6s): held in Locking(4) for < 0.45s.
        assert!(apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.6, &mut unlocking, 1, 0.20, grace));
        assert_eq!(state, SMART_STATE_LOCKING);
        assert!((unlocking - 0.20).abs() < 1e-5);

        // Second drift frame: still within 0.45s grace.
        state = SMART_STATE_VISIBLE;
        assert!(apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.6, &mut unlocking, 1, 0.20, grace));
        assert_eq!(state, SMART_STATE_LOCKING);
        assert!((unlocking - 0.40).abs() < 1e-5);

        // Return inside cone: resets grace timer.
        assert!(!apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.65, &mut unlocking, 1, 0.016, grace));
        assert_eq!(state, SMART_STATE_LOCKING);
        assert_eq!(unlocking, 0.0);

        // Drift past grace window: drops cleanly to Visible(1).
        state = SMART_STATE_VISIBLE;
        assert!(apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.65, &mut unlocking, 1, 0.25, grace));
        state = SMART_STATE_VISIBLE;
        assert!(!apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.65, &mut unlocking, 1, 0.25, grace));
        assert_eq!(state, SMART_STATE_VISIBLE);
        assert_eq!(unlocking, 0.0);

        // Never rescues targets without LOS or without prior Locking progress.
        state = SMART_STATE_VISIBLE;
        unlocking = 0.0;
        assert!(!apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.0, &mut unlocking, 1, 0.1, grace));
        assert_eq!(state, SMART_STATE_VISIBLE);
        assert!(!apply_locking_grace_entry(&mut state, SMART_STATE_LOCKING, 0.6, &mut unlocking, 0, 0.1, grace));
        assert_eq!(state, SMART_STATE_VISIBLE);
    }

    #[test]
    fn smart_spread_mult_clamps_sidewinder_and_leaves_low_values_alone() {
        assert_eq!(clamp_smart_spread_mult(5.0), Some(SMART_VR_MAX_SPREAD_MULT));
        assert_eq!(clamp_smart_spread_mult(0.5), Some(SMART_VR_MAX_SPREAD_MULT));
        assert_eq!(clamp_smart_spread_mult(0.08), None);
        assert_eq!(clamp_smart_spread_mult(0.0), None);
        assert_eq!(clamp_smart_spread_mult(-1.0), None);
        assert_eq!(clamp_smart_spread_mult(f32::NAN), None);
        assert_eq!(clamp_smart_spread_mult(100.0), None);
    }

    #[test]
    fn sticky_target_score_prevents_ads_cliff_and_multitarget_pingpong() {
        // Held locked enemy (even far from ADS center, raw score = -500) must beat a newly locked
        // rival sitting dead-center inside the +10,000 ADS cliff (raw score = 10,000 + 0).
        let held = apply_sticky_target_score(SMART_STATE_LOCKED, SMART_STATE_LOCKED, 0.5, 0.0, 1, -500.0).unwrap();
        let rival_locking = apply_sticky_target_score(SMART_STATE_LOCKING, SMART_STATE_LOCKING, 0.4, 0.0, 1, 10_000.0).unwrap();
        assert!(held > rival_locking, "held={held} must beat rival_locking={rival_locking}");

        // Held locked enemy beats newly-promoted excess target (`prev=Locking, state=Locked`) to stop 16<->4 thrash.
        let newly_promoted = apply_sticky_target_score(SMART_STATE_LOCKED, SMART_STATE_LOCKING, 0.5, 0.0, 1, 500.0).unwrap();
        assert!(held > newly_promoted, "held={held} must beat newly_promoted={newly_promoted}");

        // Out-of-cone grace-held locking target (`time_unlocking > 0`) gets NO bonus so it never steals a slot.
        assert_eq!(apply_sticky_target_score(SMART_STATE_LOCKING, SMART_STATE_LOCKING, 0.6, 0.12, 1, 100.0), None);

        // No LOS -> never boosted.
        assert_eq!(apply_sticky_target_score(SMART_STATE_LOCKED, SMART_STATE_LOCKED, 0.5, 0.0, 0, 100.0), None);
    }
}
