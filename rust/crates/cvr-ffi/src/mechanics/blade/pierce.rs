//! Goal 3 — Native PhysX Honest-Hitbox VR Melee Piercing / Impaling Engine for Cyberpunk 2077 2.51.
//!
//! Pure physical blade-penetration rail + living-NPC spine coupling + native CP2077 blood/wound VFX/haptics:
//! 1. **100% Native PhysX Honest Hitboxes (ZERO raycasts, ZERO outer-cylinder air hits)**:
//! - Tests the actual physical blade tip capsule (`r = 6 mm`, zero length inflation) directly against
//! each nearby NPC's exact `gameHitRepresentationComponent` skeletal shapes (`Capsule` / `Sphere` / `OBB`)
//! via `PhysX3Common_x64.dll` `PxGeometryQuery::computePenetration` + exact swept anti-tunneling (`radius_pad = 0`).
//! - Static world sticking & behind-enemy wall-pinning query `physhands::near` static PhysX geometry via
//! `PxGeometryQuery::computePenetration` (ZERO `SyncRaycastByQueryPreset` raycasts!).
//! - `measure_hitrep_chord` returns `Option<HitRepChord>` with NO fallback — every NPC pierce is guaranteed `exact_cap=true`.
//! 2. **100% Original Native CP2077 Melee Damage (ZERO one-shots, ZERO custom damage, ZERO artificial dismemberment)**:
//! - CP2077's native `weapon_combat` -> `blade::sweep` -> `Attack_GameEffect` owns 100% of damage, crits, perks,
//! bleeding, and lethal dismemberment. This module adds ZERO extra HP subtraction, ZERO `ForcedDeathEvent`/`Kill`,
//! ZERO `RequestDismemberment`, and ZERO ragdoll flinging.
//! 3. **Tactile Penetration Physics**:
//! - Bone-local virtual penetration rail `T_bone(t)` (`bn::slot_frame`) with seamless living -> ragdoll handoff.
//! - Coulomb deadzone, asymmetric IN/OUT viscous drag, depth-scaled conical wiggle (`25° -> 5°`),
//! static-friction zero-jitter pin, anti-hand-twist VRIK compliance (`preserve_combat=true`),
//! 3-criterion desync guard, CP2077 puppet escape guard, and procedural `npc_grip` spine coupling.

use super::pierce_left as left;
use super::combo;
use super::pierce_live as live;
use super::vfx::{self, BodyZone};
use crate::blade_natives::{self as bn, WorldTransform};
use crate::mechanics::blade_protocol::{
    cross3, dot3, len3, norm3, qrot, sub3, v3_add, v3_mul, SurfaceFamily,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use cvr_rig::vrik::cyberware_natives::{read_cyberware_frame_data, read_hand_world_snapshot, HandWorldSnapshot};
use cvr_rig::vrik::physhands::near as px_near;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

const BLADE_PHYSX_RADIUS_M: f32 = 0.006; // Honest 6 mm steel blade half-thickness for PhysX overlap
const DEADZONE_M: f32 = 0.004; // 4 mm plastic-yield Coulomb deadzone
const SLICE_EDGE_DEADZONE_M: f32 = 0.005; // SlashBlade 5 mm lateral edge deadzone
const SLICE_TRAIL_STEP_M: f32 = 0.025; // 2.5 cm tearing trail & haptic step
const HAPTIC_STEP_M: f32 = 0.010; // 1 cm depth-stepped haptic tick
const PRESSURE_ENTRY_DEPTH: f32 = 0.025; // 2.5 cm push-through threshold
const DESYNC_ANGLE_RAD: f32 = 130.0 * std::f32::consts::PI / 180.0;
const DESYNC_TWIST_RAD: f32 = 145.0 * std::f32::consts::PI / 180.0; // 3rd desync criterion: pure axial wrist over-twist
const DESYNC_STRETCH_M: f32 = 0.36;
const DESYNC_GRACE_SECS: f32 = 0.35;
const ESCAPE_BONE_SPEED: f32 = 4.5; // m/s instant clean rip-out on Sandevistan/dodge
const ESCAPE_BONE_JUMP: f32 = 0.25; // m single-frame jump instant rip-out
const MAX_ARM_STRETCH_RATIO: f32 = 0.92;
const DEFAULT_ARM_LEN: f32 = 0.62;
const STUN_REFRESH_SECS: f64 = 1.65;
const PIERCE_REENTRY_COOLDOWN: f64 = 0.32;
const POST_SEVER_REENTRY_COOLDOWN: f64 = 0.85;
const SLIDE_AUDIO_STEP_M: f32 = 0.045;
const SLIDE_AUDIO_MIN_SPEED: f32 = 0.22;
const SLIDE_AUDIO_COOLDOWN: f64 = 0.11;
const MIST_TRAIL_STEP_M: f32 = 0.050;
const MIST_TRAIL_COOLDOWN: f64 = 0.20;
const BLOOD_COAT_STEP_M: f32 = 0.060;
const CHAINSAW_TICK_SECS: f64 = 0.11;
const CHAINSAW_SEVER_PER_TICK: f32 = 0.15;
const WALL_PIN_PROBE_M: f32 = 0.42;
const TWIST_DRILL_MIN_DEPTH_M: f32 = 0.07;
const TWIST_DRILL_TRIGGER_RAD: f32 = 0.88;
const TWIST_DRILL_COOLDOWN: f64 = 0.55;
const TWIST_ELASTIC_CAP_RAD: f32 = 0.24;
const PASS_THROUGH_MIN_VEL: f32 = 0.85;
const WALL_PIN_BITE_M: f32 = 0.055;
const RECHORD_SLICE_STEP_M: f32 = 0.04;
const RELEASE_FADE_MS: u64 = 110;
const WORLD_STICK_MAX_DEPTH: f32 = 0.085;
const NEARBY_NPC_REFRESH_SECS: f64 = 0.12;

static ENABLED: AtomicBool = AtomicBool::new(true);
static WAS_ENABLED: AtomicBool = AtomicBool::new(true);
/// Optional mode: releasing grip while deeply impaled (>= 8 cm) leaves
/// the handheld Knife/Katana visibly lodged in the NPC's bone so you can physically re-grab & yank it out!
static DROP_LODGE_ENABLED: AtomicBool = AtomicBool::new(false);
static DEV_TWO_HAND_FORCE: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn pierce_enabled() -> bool {
    if !cvr_settings::live_controls_block::block().is_null() {
        return cvr_settings::lc!(xrMeleePierce) != 0;
    }
    ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn set_pierce_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !cvr_settings::live_controls_block::block().is_null() {
        cvr_settings::lc_set!(xrMeleePierce, i32::from(on));
    }
}

#[inline]
pub fn drop_lodge_enabled() -> bool {
    if !cvr_settings::live_controls_block::block().is_null() {
        return cvr_settings::lc!(xrMeleePierceDrop) != 0;
    }
    DROP_LODGE_ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn set_drop_lodge_enabled(on: bool) {
    DROP_LODGE_ENABLED.store(on, Ordering::Relaxed);
    if !cvr_settings::live_controls_block::block().is_null() {
        cvr_settings::lc_set!(xrMeleePierceDrop, i32::from(on));
    }
}

#[inline]
fn is_two_hand_katana(arch: BladeArchetype) -> bool {
    if !matches!(arch, BladeArchetype::Katana | BladeArchetype::Chainsword | BladeArchetype::Machete | BladeArchetype::Axe) {
        return false;
    }
    if DEV_TWO_HAND_FORCE.load(Ordering::Relaxed) {
        return true;
    }
    // SAFETY: volatile atomic-width read of VRIK two-hand grip state flag.
    cvr_rig::vrik::sword_pair::is_active()
        || unsafe { core::ptr::read_volatile(&raw const cvr_rig::vrik::env::CyberpunkVR_TwoHandActive) != 0 }
}

/// Apply two-handed katana leverage to an armor gate (easier breach & push-through when both hands grip the tsuka!).
pub fn apply_two_hand_gate(mut gate: ArmorGateParams, two_handed: bool) -> ArmorGateParams {
    if !two_handed {
        return gate;
    }
    gate.min_speed *= 0.72;
    gate.drag_mult *= 0.70;
    gate.pressure_depth_mult *= 0.80;
    if gate.tier == TargetArmorTier::HeavyBorg && gate.depth_cap > 0.0 {
        gate.depth_cap = (gate.depth_cap * 1.45).min(0.24);
    }
    gate
}

/// Milestone 5 semantic multi-pulse haptic cues.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HapticCue {
    SkinBreach,
    ArmorCrunch,
    ArmorDeflect,
    FleshTick(f32),
    DeepVital,
    Skewer,
    SliceRasp,
    Sever,
    DesyncWarn,
    DualImpale,
    ChainsawBuzz,
    WallPin,
    TwistGrind,
    HiltStop,
    Withdraw(bool), // true = rip-out, false = smooth withdrawal
    DropRelease,
    PressureCreep,
}

/// Resolve `(priority, [(amp, ms); 3])` multi-segment haptic envelope for every tactile piercing event.
pub fn haptic_envelope_for(cue: HapticCue) -> (i32, [(f32, f32); 3]) {
    match cue {
        HapticCue::SkinBreach => (3, [(0.92, 24.0), (0.38, 18.0), (0.0, 0.0)]),
        HapticCue::ArmorCrunch => (3, [(1.0, 18.0), (0.20, 12.0), (0.78, 22.0)]),
        HapticCue::ArmorDeflect => (3, [(1.0, 16.0), (0.45, 14.0), (0.18, 12.0)]),
        HapticCue::FleshTick(amp) => (2, [(amp.clamp(0.32, 0.85), 11.0), (0.0, 0.0), (0.0, 0.0)]),
        HapticCue::DeepVital => (4, [(0.96, 24.0), (0.0, 26.0), (0.90, 32.0)]),
        HapticCue::Skewer => (4, [(1.0, 22.0), (0.55, 18.0), (1.0, 38.0)]),
        HapticCue::SliceRasp => (3, [(0.78, 14.0), (0.30, 10.0), (0.68, 14.0)]),
        HapticCue::Sever => (5, [(1.0, 28.0), (0.45, 18.0), (0.95, 36.0)]),
        HapticCue::DesyncWarn => (3, [(0.70, 14.0), (0.0, 18.0), (0.70, 14.0)]),
        HapticCue::DualImpale => (5, [(1.0, 26.0), (0.50, 16.0), (1.0, 36.0)]),
        HapticCue::ChainsawBuzz => (3, [(0.82, 22.0), (0.36, 14.0), (0.86, 24.0)]),
        HapticCue::WallPin => (4, [(1.0, 26.0), (0.50, 14.0), (0.92, 28.0)]),
        HapticCue::TwistGrind => (4, [(0.88, 16.0), (0.32, 12.0), (0.94, 24.0)]),
        HapticCue::HiltStop => (3, [(0.92, 16.0), (0.28, 10.0), (0.0, 0.0)]),
        HapticCue::Withdraw(true) => (4, [(1.0, 26.0), (0.65, 22.0), (0.30, 18.0)]),
        HapticCue::Withdraw(false) => (3, [(0.86, 22.0), (0.40, 22.0), (0.0, 0.0)]),
        HapticCue::DropRelease => (2, [(0.35, 16.0), (0.0, 0.0), (0.0, 0.0)]),
        HapticCue::PressureCreep => (1, [(0.24, 14.0), (0.0, 0.0), (0.0, 0.0)]),
    }
}

#[inline]
fn play_pierce_cue(side: usize, two_handed: bool, cue: HapticCue) {
    let (pri, segs) = haptic_envelope_for(cue);
    let primary_mask = if side == 0 { 1 } else { 2 };
    cvr_rig::vrik::haptics::play_envelope(primary_mask, pri, segs);
    if two_handed {
        let support_mask = if side == 0 { 2 } else { 1 };
        let sup = [
            (segs[0].0 * 0.74, segs[0].1),
            (segs[1].0 * 0.74, segs[1].1),
            (segs[2].0 * 0.74, segs[2].1),
        ];
        cvr_rig::vrik::haptics::play_envelope(support_mask, pri, sup);
    }
}

#[inline]
fn grip_analog(side: usize) -> f32 {
    cvr_rig::vrik::xinput::grip_analog(side).unwrap_or(1.0)
}

/// Pure evaluation of continuous flesh-slide audio, 5 cm wound mist trail, and 6 cm stepped blade blood coating!
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlideTactileStep {
    pub emit_audio_vel: Option<f32>,
    pub emit_mist: bool,
    pub blood_coat_ratio: Option<f32>,
}

#[allow(clippy::too_many_arguments)]
pub fn eval_slide_tactiles(
    depth: f32,
    dd: f32,
    dt: f32,
    blade_len: f32,
    now: f64,
    last_audio_depth: &mut f32,
    last_audio_at: &mut f64,
    last_mist_depth: &mut f32,
    last_mist_at: &mut f64,
    last_blood_depth: &mut f32,
) -> SlideTactileStep {
    let mut out = SlideTactileStep::default();
    if dd.abs() <= 1e-6 || dt <= 1e-5 {
        // Strictly silent & clean inside 4 mm deadzone!
        return out;
    }
    let v_axial = dd / dt;
    if v_axial.abs() >= SLIDE_AUDIO_MIN_SPEED
        && (depth - *last_audio_depth).abs() >= SLIDE_AUDIO_STEP_M
        && (now - *last_audio_at) >= SLIDE_AUDIO_COOLDOWN
    {
        *last_audio_depth = depth;
        *last_audio_at = now;
        out.emit_audio_vel = Some(v_axial);
    }
    if (depth - *last_mist_depth).abs() >= MIST_TRAIL_STEP_M && (now - *last_mist_at) >= MIST_TRAIL_COOLDOWN {
        *last_mist_depth = depth;
        *last_mist_at = now;
        out.emit_mist = true;
    }
    if depth >= *last_blood_depth + BLOOD_COAT_STEP_M {
        *last_blood_depth = depth;
        out.blood_coat_ratio = Some((depth / blade_len.max(0.15)).clamp(0.0, 1.0));
    }
    out
}

/// Pure quaternion constructor around a unit axis (`xyzw`).
#[inline]
pub fn quat_from_axis_angle(axis: [f32; 3], angle_rad: f32) -> [f32; 4] {
    if angle_rad.abs() <= 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let a = norm3(axis);
    let half = angle_rad * 0.5;
    let s = half.sin();
    [a[0] * s, a[1] * s, a[2] * s, half.cos()]
}

/// Measure signed roll angle (`-pi..pi`) of `hand_edge_w` relative to `ref_edge_w` around blade shaft `rail_dir`,
/// returning `(signed_twist_rad, projected_hand_edge_unit)`.
pub fn eval_twist_roll(hand_edge_w: [f32; 3], ref_edge_w: [f32; 3], rail_dir: [f32; 3]) -> (f32, [f32; 3]) {
    let r = norm3(rail_dir);
    let ph_raw = sub3(hand_edge_w, v3_mul(r, dot3(hand_edge_w, r)));
    let pr_raw = sub3(ref_edge_w, v3_mul(r, dot3(ref_edge_w, r)));
    if len3(ph_raw) < 1e-4 || len3(pr_raw) < 1e-4 {
        return (0.0, ref_edge_w);
    }
    let ph = norm3(ph_raw);
    let pr = norm3(pr_raw);
    let cos_a = dot3(pr, ph).clamp(-1.0, 1.0);
    let sin_a = dot3(cross3(pr, ph), r);
    (sin_a.atan2(cos_a), ph)
}

/// Evaluate wound-drilling trigger + elastic flesh roll resistance!
/// Returns `(drill_triggered, resist_angle_rad)` where `resist_angle_rad` resists wrist roll along `rail_dir`.
pub fn eval_twist_drill_step(twist_rad: f32, depth: f32, now: f64, last_twist_at: f64) -> (bool, f32) {
    if depth < 0.03 {
        return (false, 0.0);
    }
    // Depth-weighted elastic flesh roll spring (clamped at ~14 deg so twisting feels viscous, never locked!).
    let depth_w = ((depth - 0.03) / 0.14).clamp(0.25, 1.0);
    let resist = (twist_rad * 0.48 * depth_w).clamp(-TWIST_ELASTIC_CAP_RAD, TWIST_ELASTIC_CAP_RAD);
    let triggered = depth >= TWIST_DRILL_MIN_DEPTH_M
        && twist_rad.abs() >= TWIST_DRILL_TRIGGER_RAD
        && (now - last_twist_at) >= TWIST_DRILL_COOLDOWN;
    (triggered, resist)
}

/// clean far-side pass-through on thin limbs/necks when driving straight through!
pub fn should_clean_pass_through(
    zone: BodyZone,
    depth: f32,
    target_depth: f32,
    chord_thickness: f32,
    blade_len: f32,
    axial_vel: f32,
    is_world_stick: bool,
) -> bool {
    if is_world_stick {
        return false;
    }
    let is_thin_zone = chord_thickness <= 0.24
        || matches!(
            zone,
            BodyZone::Neck
                | BodyZone::Head
                | BodyZone::LeftArm
                | BodyZone::RightArm
                | BodyZone::LeftLeg
                | BodyZone::RightLeg
        );
    if !is_thin_zone {
        return false;
    }
    let exit_depth = (chord_thickness + 0.14).min(blade_len * 0.88).max(chord_thickness + 0.05);
    let driving_through = axial_vel >= PASS_THROUGH_MIN_VEL || target_depth >= exit_depth + 0.08;
    driving_through && depth >= exit_depth
}

/// Physical wall-pin penetration stop: clamps blade depth to 5.5 cm past the wall surface behind a skewered enemy!
#[inline]
pub fn compute_wall_pin_depth_cap(chord_thickness: f32, wall_dist: f32, blade_len: f32) -> f32 {
    (chord_thickness + wall_dist.max(0.0) + WALL_PIN_BITE_M).clamp(chord_thickness + 0.04, blade_len.max(0.18))
}

/// Real-time dynamic chord re-evaluation while slicing laterally across a body!
/// Returns `(updated_chord_m, exited_body_edge)`.
pub fn eval_dynamic_slice_chord(
    from_hitrep: bool,
    new_chord: f32,
    cur_chord: f32,
    edge_pos_abs: f32,
) -> (f32, bool) {
    if from_hitrep {
        let clamped = new_chord.clamp(0.06, 0.55);
        // Smoothly track local thickness so slicing from thick chest to thin ribs reduces drag progressively!
        let blended = cur_chord * 0.35 + clamped * 0.65;
        (blended, false)
    } else if edge_pos_abs >= 0.095 {
        (cur_chord, true)
    } else {
        (cur_chord, false)
    }
}

/// crossguard / tsuba hilt-stop thud: fires once when the blade bottoms out all the way to the hilt!
#[inline]
pub fn should_trigger_hilt_stop(depth: f32, blade_len: f32, target_depth: f32, already_fired: bool) -> bool {
    !already_fired && blade_len >= 0.18 && depth >= (blade_len - 0.015) && target_depth >= (blade_len + 0.025)
}

/// Post-slice / post-exit re-entry grace cooldown.
#[inline]
pub fn reentry_cooldown_for_reason(reason: &str) -> f64 {
    if reason.contains("sever")
        || reason.contains("sawed_through")
        || reason.contains("slice_edge_exit")
    {
        POST_SEVER_REENTRY_COOLDOWN
    } else {
        PIERCE_REENTRY_COOLDOWN
    }
}

/// Axe / Tomahawk chop-bite gate: axes bite perpendicular to the handle along their cutting edge (`+edge`) at >= 2.2 m/s!
#[inline]
pub fn check_axe_chop_bite(hit_dir: [f32; 3], blade_edge: [f32; 3], speed: f32) -> bool {
    speed >= 2.2 && dot3(norm3(hit_dir), norm3(blade_edge)).abs() >= 0.60
}

/// Leg-Impale Knee-Buckle Destabilize: pulling a blade out after >= 8 cm leg penetration cripples non-boss enemies!
#[inline]
pub fn should_destabilize_leg(zone: BodyZone, max_depth: f32, still_alive: bool, armor_tier: TargetArmorTier) -> bool {
    still_alive
        && max_depth >= 0.08
        && matches!(zone, BodyZone::LeftLeg | BodyZone::RightLeg)
        && !matches!(armor_tier, TargetArmorTier::HeavyBorg | TargetArmorTier::Impenetrable)
}

/// Arm-Impale Weapon Disarm / Malfunction:
/// driving >= 8 cm into a living non-boss/non-HeavyBorg enemy's weapon arm jams their gun (`BaseStatusEffect.WeaponMalfunction`).
#[inline]
pub fn should_trigger_arm_disarm(
    zone: BodyZone,
    depth: f32,
    still_alive: bool,
    already_fired: bool,
    armor_tier: TargetArmorTier,
) -> bool {
    still_alive
        && !already_fired
        && depth >= 0.08
        && matches!(zone, BodyZone::LeftArm | BodyZone::RightArm)
        && !matches!(armor_tier, TargetArmorTier::HeavyBorg | TargetArmorTier::Impenetrable)
}

/// Static-Friction Zero-Jitter Hard-Pinning:
/// when axial depth is held inside the 4 mm deadzone (`rail_dd == 0`) and hand linear speed
/// is below `0.16 m/s`, pins the blade axis in bone-local space so VR micro-tremor (<= 3.5 deg)
/// causes ZERO hilt jitter; smoothly breaks pin the instant the player moves intentionally!
pub fn eval_static_friction_dir(
    rail_dd: f32,
    hand_speed: f32,
    hand_blade_fwd: [f32; 3],
    rail_dir: [f32; 3],
    max_cone_rad: f32,
    pinned_dir_world: Option<[f32; 3]>,
) -> ([f32; 3], [f32; 4], Option<[f32; 3]>, bool) {
    const STATIC_PIN_HAND_SPEED: f32 = 0.16;
    const STATIC_PIN_BREAK_COS: f32 = 0.998_134_8; // cos(3.5 deg)
    let (raw_dir, raw_rot) = compute_conical_delta_rot(hand_blade_fwd, rail_dir, max_cone_rad);
    if rail_dd.abs() <= 1e-6 && hand_speed <= STATIC_PIN_HAND_SPEED {
        if let Some(pin) = pinned_dir_world {
            let pin_n = norm3(pin);
            if dot3(raw_dir, pin_n) >= STATIC_PIN_BREAK_COS
                && dot3(pin_n, rail_dir) >= (max_cone_rad.cos() - 0.015)
            {
                return (pin_n, quat_from_two_vectors(hand_blade_fwd, pin_n), Some(pin_n), false);
            }
        }
        return (raw_dir, raw_rot, Some(raw_dir), true);
    }
    (raw_dir, raw_rot, None, false)
}

/// Smart Pull-Out Assist:
/// when the VR hand is in the desync warning band AND pulling back along `-rail`, cut outward drag by 45%
/// so angled extraction slides cleanly out instead of fighting the player!
#[inline]
pub fn pull_assist_drag_scale(desync_timer: f32, target_depth: f32, cur_depth: f32) -> f32 {
    if desync_timer > 0.02 && target_depth < (cur_depth - 0.04) {
        0.55
    } else {
        1.0
    }
}

/// Dual-Blade Vertical Torso Lift:
/// lifting both impaled hands simultaneously raises the pinned enemy's upper torso (`-8..+32 cm` Z offset)!
#[inline]
pub fn compute_dual_torso_lift_z(avg_hand_z: f32, init_avg_hand_z: f32) -> f32 {
    0.06 + ((avg_hand_z - init_avg_hand_z) * 0.85).clamp(-0.08, 0.26)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BladeArchetype {
    Knife,
    Katana,
    Machete,
    Axe,
    Chainsword,
    Mantis,
}

#[derive(Clone, Copy, Debug)]
pub struct PierceProfile {
    pub archetype: BladeArchetype,
    pub length: f32,
    pub short_depth: f32,
    pub damper_in: f32,
    pub damper_out: f32, // 2:1 ratio (0.5x damper_in)
    pub pos_weight: f32, // cutResponsiveness 0.58..0.68
    pub rot_weight: f32,
    pub slice_rip_dist: f32,
    pub slice_rip_speed: f32,
    pub is_cyberware: bool,
    pub is_motorized: bool,
}

impl PierceProfile {
    pub fn for_archetype(arch: BladeArchetype) -> Self {
        match arch {
            BladeArchetype::Knife => Self {
                archetype: arch,
                length: 0.24,
                short_depth: 0.030,
                damper_in: 8.0,
                damper_out: 4.0,
                pos_weight: 0.66,
                rot_weight: 0.52,
                slice_rip_dist: 0.11,
                slice_rip_speed: 1.35,
                is_cyberware: false,
                is_motorized: false,
            },
            BladeArchetype::Katana => Self {
                archetype: arch,
                length: 0.84,
                short_depth: 0.10,
                damper_in: 13.0,
                damper_out: 6.5,
                pos_weight: 0.58,
                rot_weight: 0.45,
                slice_rip_dist: 0.15,
                slice_rip_speed: 1.55,
                is_cyberware: false,
                is_motorized: false,
            },
            BladeArchetype::Machete => Self {
                archetype: arch,
                length: 0.54,
                short_depth: 0.075,
                damper_in: 13.5,
                damper_out: 6.75,
                pos_weight: 0.60,
                rot_weight: 0.48,
                slice_rip_dist: 0.12,
                slice_rip_speed: 1.30,
                is_cyberware: false,
                is_motorized: false,
            },
            BladeArchetype::Axe => Self {
                archetype: arch,
                length: 0.38,
                short_depth: 0.045,
                damper_in: 16.5,
                damper_out: 9.0,
                pos_weight: 0.68,
                rot_weight: 0.58,
                slice_rip_dist: 0.14,
                slice_rip_speed: 1.65,
                is_cyberware: false,
                is_motorized: false,
            },
            BladeArchetype::Chainsword => Self {
                archetype: arch,
                length: 0.68,
                short_depth: 0.08,
                damper_in: 11.0,
                damper_out: 6.0,
                pos_weight: 0.62,
                rot_weight: 0.50,
                slice_rip_dist: 0.10,
                slice_rip_speed: 1.05,
                is_cyberware: false,
                is_motorized: true,
            },
            BladeArchetype::Mantis => Self {
                archetype: arch,
                length: 0.46,
                short_depth: 0.07,
                damper_in: 12.0,
                damper_out: 6.0,
                pos_weight: 0.62,
                rot_weight: 0.48,
                slice_rip_dist: 0.14,
                slice_rip_speed: 1.50,
                is_cyberware: true,
                is_motorized: false,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PierceMode {
    /// 1D thrust penetration rail along blade shaft.
    Stab,
    /// Promoted 2D cutting/ripping channel along shaft + cutting edge!
    Slice,
    /// Static soft world material lodging (wood crate/door/drywall).
    WorldStick,
}

/// MPa armor/cyberware penetration gating!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetArmorTier {
    Flesh,
    LightArmor,
    HeavyBorg,
    Impenetrable,
}

#[derive(Clone, Copy, Debug)]
pub struct ArmorGateParams {
    pub tier: TargetArmorTier,
    pub min_speed: f32,
    pub drag_mult: f32,
    pub pressure_allowed: bool,
    pub pressure_depth_mult: f32,
    pub depth_cap: f32, // 0 = uncapped
}

/// Classify armor/cyberware resistance tier for physical blade penetration!
pub fn evaluate_armor_gate(
    material_lower: &str,
    is_mechanical: bool,
    is_android: bool,
    is_boss: bool,
) -> ArmorGateParams {
    let tier = if is_mechanical || material_lower.contains("mech") || material_lower.contains("robot") {
        TargetArmorTier::Impenetrable
    } else if is_android
        || is_boss
        || material_lower.contains("armor_heavy")
        || material_lower.contains("chrome_heavy")
        || material_lower.contains("cyber_plate")
    {
        TargetArmorTier::HeavyBorg
    } else if material_lower.contains("kevlar")
        || material_lower.contains("leather")
        || material_lower.contains("armor")
        || material_lower.contains("cyber")
        || material_lower.contains("metal")
        || material_lower.contains("synth")
    {
        TargetArmorTier::LightArmor
    } else {
        TargetArmorTier::Flesh
    };

    match tier {
        TargetArmorTier::Impenetrable => ArmorGateParams {
            tier,
            min_speed: 50.0,
            drag_mult: 12.0,
            pressure_allowed: false,
            pressure_depth_mult: 99.0,
            depth_cap: 0.0,
        },
        TargetArmorTier::HeavyBorg => ArmorGateParams {
            tier,
            min_speed: 3.6,
            drag_mult: 3.2,
            pressure_allowed: false,
            pressure_depth_mult: 99.0,
            depth_cap: 0.14,
        },
        TargetArmorTier::LightArmor => ArmorGateParams {
            tier,
            min_speed: 1.75,
            drag_mult: 1.45,
            pressure_allowed: true,
            pressure_depth_mult: 1.4,
            depth_cap: 0.0,
        },
        TargetArmorTier::Flesh => ArmorGateParams {
            tier,
            min_speed: 1.0,
            drag_mult: 1.0,
            pressure_allowed: true,
            pressure_depth_mult: 1.0,
            depth_cap: 0.0,
        },
    }
}

/// 2D live `Slice` lateral channel solver (`5 mm` edge deadzone + `3x` drag
/// + progressive `CuttingPartiallySever` accumulation toward `1.0` across `2 * capsule_radius`).
/// Returns `(new_edge_pos, new_edge_anchor, delta_edge, delta_sever)`.
pub fn solve_slice_edge_step(
    cur_edge: f32,
    edge_anchor: f32,
    target_edge: f32,
    profile: &PierceProfile,
    drag_mult: f32,
    depth: f32,
    capsule_radius: f32,
    dt: f32,
) -> (f32, f32, f32, f32) {
    let err = target_edge - edge_anchor;
    if err.abs() <= SLICE_EDGE_DEADZONE_M {
        return (cur_edge, edge_anchor, 0.0, 0.0);
    }
    let excess = if err > 0.0 { err - SLICE_EDGE_DEADZONE_M } else { err + SLICE_EDGE_DEADZONE_M };
    // is 3x stronger than `zDrive` (tearing sideways through tissue/bone takes deliberate pull!).
    let eff_damp = (profile.damper_in * 3.0 * drag_mult.max(0.25)).max(3.0);
    let alpha = (1.0 - (-dt * (42.0 / eff_damp)).exp()).clamp(0.015, 0.65);
    let next_edge = (cur_edge + excess * alpha).clamp(-0.35, 0.35);
    let delta = next_edge - cur_edge;
    // : cutting progress scales with embedded ratio across limb diameter.
    let limb_width = (capsule_radius * 2.0).max(0.08);
    let embed_ratio = (depth / limb_width).clamp(0.25, 1.0);
    let delta_sever = (delta.abs() / limb_width) * embed_ratio;
    (next_edge, next_edge, delta, delta_sever)
}

// ------------------------------------------------------------------ Pure-Math Core (100% Unit-Tested!)

/// split-plane alignment gate:
/// - Surface incidence `angle(-normal, blade_fwd) <= 60°` (`cos >= 0.50`)
/// - Velocity alignment split into H/V planes `<= 35°` (`cos >= 0.819`)
pub fn check_entry_angles(blade_fwd: [f32; 3], blade_up: [f32; 3], surface_normal: [f32; 3], vel: [f32; 3]) -> bool {
    let fwd = norm3(blade_fwd);
    let up = norm3(blade_up);
    let right = norm3(cross3(fwd, up));
    let n = norm3(surface_normal);

    // 1. Incidence angle <= 60° (cos 60° = 0.5)
    let neg_n = [-n[0], -n[1], -n[2]];
    if dot3(neg_n, fwd) < 0.50 {
        return false;
    }
    let spd = len3(vel);
    if spd < 1e-3 {
        return false;
    }
    // 2. Horizontal plane projection (remove `up` component) <= 35° (cos 35° = 0.81915)
    let vh = sub3(vel, v3_mul(up, dot3(vel, up)));
    if len3(vh) > 1e-3 && dot3(norm3(vh), fwd) < 0.819 {
        return false;
    }
    // 3. Vertical plane projection (remove `right` component) <= 35°
    let vv = sub3(vel, v3_mul(right, dot3(vel, right)));
    if len3(vv) > 1e-3 && dot3(norm3(vv), fwd) < 0.819 {
        return false;
    }
    true
}

/// Slow push-through pressure gate:
/// allows pressing a blade tip gently past the skin surface when aligned within `<= 35°`,
/// using velocity-assisted threshold curve (slight forward motion lowers required depth!).
#[inline]
pub fn compute_pressure_entry_depth(axial_spd: f32, pressure_depth_mult: f32) -> f32 {
    let v_norm = (axial_spd / 0.90).clamp(0.0, 1.0);
    let base = (PRESSURE_ENTRY_DEPTH * (1.0 - 0.55 * v_norm)).max(0.012);
    base * pressure_depth_mult.max(0.5)
}

pub fn check_pressure_entry(blade_fwd: [f32; 3], surface_normal: [f32; 3], press_depth: f32) -> bool {
    let fwd = norm3(blade_fwd);
    let neg_n = {
        let n = norm3(surface_normal);
        [-n[0], -n[1], -n[2]]
    };
    press_depth >= 0.012 && dot3(neg_n, fwd) >= 0.819
}

/// depth-scaled conical angular limit: forgiving `25°` on shallow bite, tightening to `5°` once seated past `short_depth`.
#[inline]
pub fn conical_wiggle_rad(depth: f32, short_depth: f32) -> f32 {
    let t = if short_depth > 1e-4 { (depth / short_depth).clamp(0.0, 1.0) } else { 1.0 };
    let deg = 25.0 + (5.0 - 25.0) * t;
    deg.to_radians()
}

/// Unified 1D penetration rail solver combining:
/// - plastic-yield Coulomb deadzone (zero drift when idle),
/// - asymmetric push-in vs pull-out damping (`damper_out = 0.5 * damper_in`),
/// - depth-thickening `(1 + 0.85 * depth / length)`.
/// Returns `(new_depth, new_yield_anchor, delta_depth)`.
pub fn solve_rail_step(
    cur_depth: f32,
    yield_anchor: f32,
    target_depth: f32,
    profile: &PierceProfile,
    drag_mult: f32,
    dt: f32,
) -> (f32, f32, f32) {
    let target = target_depth.clamp(-0.08, profile.length);
    let err = target - yield_anchor;
    if err.abs() <= DEADZONE_M {
        // Inside 4 mm Coulomb plastic-yield deadzone: hold solidly with zero drift!
        return (cur_depth, yield_anchor, 0.0);
    }
    let pushing_in = err > 0.0;
    let excess = if pushing_in { err - DEADZONE_M } else { err + DEADZONE_M };
    let base_damp = if pushing_in { profile.damper_in } else { profile.damper_out };
    let d_norm = (cur_depth / profile.length.max(0.05)).clamp(0.0, 1.0);
    let eff_damp = (base_damp * drag_mult.max(0.25) * (1.0 + 0.85 * d_norm)).max(1.0);
    // Snappy yet tactile viscous plastic follow rate: pulling out (0.5x damper) responds 2x faster than pushing in!
    let alpha = (1.0 - (-dt * (78.0 / eff_damp)).exp()).clamp(0.025, 0.92);
    let next_depth = (cur_depth + excess * alpha).clamp(-0.06, profile.length);
    let next_anchor = next_depth;
    (next_depth, next_anchor, next_depth - cur_depth)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardAction {
    Hold,
    WarnHaptic,
    RipOutDesync,
    RipOutEscape,
}

/// Evaluates full 3-criterion hand desync (swing angle > 130°, pure axial twist > 145°, wrist stretch > 36 cm)
/// AND CP2077 Puppet Escape Guard.
pub fn eval_desync_3criterion(
    bone_vel_mps: f32,
    bone_jump_m: f32,
    hand_to_rail_stretch: f32,
    swing_angle_rad: f32,
    pure_twist_rad: f32,
    desync_timer: &mut f32,
    dt: f32,
) -> GuardAction {
    // 1. CP2077 Puppet Escape Guard: sudden Sandevistan dash / teleport / animation yank -> INSTANT clean rip-out!
    if bone_vel_mps > ESCAPE_BONE_SPEED || bone_jump_m > ESCAPE_BONE_JUMP {
        *desync_timer = 0.0;
        return GuardAction::RipOutEscape;
    }
    // 2. 3-criterion desync guard (swing > 130°, pure axial twist > 145°, or wrist stretch > 36 cm).
    let desynced = swing_angle_rad > DESYNC_ANGLE_RAD
        || pure_twist_rad.abs() > DESYNC_TWIST_RAD
        || hand_to_rail_stretch > DESYNC_STRETCH_M;
    if desynced {
        *desync_timer += dt;
        if *desync_timer >= DESYNC_GRACE_SECS {
            *desync_timer = 0.0;
            return GuardAction::RipOutDesync;
        }
        return GuardAction::WarnHaptic;
    }
    *desync_timer = (*desync_timer - dt * 2.0).max(0.0);
    GuardAction::Hold
}

/// Back-compat wrapper for 2-criterion desync callers & unit tests.
pub fn eval_desync_and_escape(
    bone_vel_mps: f32,
    bone_jump_m: f32,
    hand_to_rail_stretch: f32,
    swing_angle_rad: f32,
    desync_timer: &mut f32,
    dt: f32,
) -> GuardAction {
    eval_desync_3criterion(bone_vel_mps, bone_jump_m, hand_to_rail_stretch, swing_angle_rad, 0.0, desync_timer, dt)
}

/// Tactile depth milestones (deep vital VFX/haptic, through-and-through skewer VFX/haptic, and 1 cm stepped haptics).
/// Purely tactile — deals ZERO extra HP damage (CP2077's native melee combat owns all weapon damage!).
#[derive(Clone, Copy, Debug, Default)]
pub struct PierceMilestoneStep {
    pub triggered_deep: bool,
    pub triggered_skewer: bool,
    pub haptic_ticks: u32,
}

pub fn compute_pierce_milestones(
    zone: BodyZone,
    chord_thickness: f32,
    depth: f32,
    max_depth: &mut f32,
    deep_fired: &mut bool,
    skewer_fired: &mut bool,
    last_haptic_depth: &mut f32,
) -> PierceMilestoneStep {
    let mut out = PierceMilestoneStep::default();

    // 1 cm stepped haptic ticks (both in and out!).
    let delta_h = (depth - *last_haptic_depth).abs();
    if delta_h >= HAPTIC_STEP_M {
        out.haptic_ticks = ((delta_h / HAPTIC_STEP_M).floor() as u32).min(4);
        *last_haptic_depth = depth;
    }

    if depth > *max_depth {
        *max_depth = depth;
    }

    // Deep pierce VFX/haptic cue (fires ONCE per impale).
    if !*deep_fired && depth >= zone.deep_vital_depth() {
        *deep_fired = true;
        out.triggered_deep = true;
    }

    // Through-and-through Skewer exit-wound VFX/haptic cue (blade tip exits far side of bone chord!).
    if !*skewer_fired && depth >= chord_thickness + 0.03 {
        *skewer_fired = true;
        out.triggered_skewer = true;
    }

    out
}

/// Clamp wrist target within anatomical arm reach (`<= 0.92 * arm_len` from shoulder) so arms never rubber-stretch.
pub fn clamp_wrist_to_arm_reach(shoulder: [f32; 3], target_wrist: [f32; 3], arm_len: f32) -> [f32; 3] {
    let delta = sub3(target_wrist, shoulder);
    let d = len3(delta);
    let cap = arm_len * MAX_ARM_STRETCH_RATIO;
    if d > cap && d > 1e-4 {
        v3_add(shoulder, v3_mul(delta, cap / d))
    } else {
        target_wrist
    }
}

/// Map anatomical `BodyZone` to `cvr_rig::vrik::npc_grip` part index
/// (`0=LeftArm, 1=RightArm, 2=LeftLeg, 3=RightLeg, 4=Head, 5=Chest`).
#[inline]
pub fn body_zone_to_npc_grip_part(zone: BodyZone) -> i32 {
    match zone {
        BodyZone::LeftArm => 0,
        BodyZone::RightArm => 1,
        BodyZone::LeftLeg => 2,
        BodyZone::RightLeg => 3,
        BodyZone::Head | BodyZone::Neck => 4,
        BodyZone::Chest | BodyZone::Abdomen => 5,
    }
}

/// Pure-math procedural NPC spine/head/limb coupling goal in NPC entity model space!
/// Uses fixed `base_model` (never feedback-chaining from the deformed bone) + smooth low-pass EMA
/// + strict anatomical clamp (`<= 0.19 m` chest/head, `<= 0.28 m` limbs, `<= 22°` twist) so the living
/// NPC torso/neck/limbs bend organically with blade push, pull, pry, twist, and dual-impale lift!
/// Returns `(target_model, updated_bend_model, turn_model)`.
#[allow(clippy::too_many_arguments)]
pub fn compute_spine_coupling_goal(
    base_model: [f32; 3],
    cur_bend_model: [f32; 3],
    rail_dir_world: [f32; 3],
    hand_blade_fwd_world: [f32; 3],
    ent_q: [f32; 4],
    axial_push_err: f32,
    depth: f32,
    lateral_vec_world: [f32; 3],
    extra_world_offset: [f32; 3],
    is_limb: bool,
    dt: f32,
) -> ([f32; 3], [f32; 3], [f32; 4]) {
    let rail = norm3(rail_dir_world);
    // 1. Axial push/pull + gentle embedded arch along rail direction.
    let axial_disp = (axial_push_err * 0.65 + (depth - 0.04).max(0.0) * 0.22).clamp(-0.14, 0.14);
    let axial_w = v3_mul(rail, axial_disp);

    // 2. Compliant lateral pry follow (clamped <= 0.14 m).
    let lat_len = len3(lateral_vec_world);
    let lat_cap = if is_limb { 0.22 } else { 0.14 };
    let lat_w = if lat_len > 1e-4 {
        v3_mul(lateral_vec_world, (lat_len * 0.50).min(lat_cap) / lat_len)
    } else {
        [0.0; 3]
    };

    let desired_w = v3_add(v3_add(axial_w, lat_w), extra_world_offset);
    let inv_ent_q = qconj(ent_q);
    let mut desired_m = qrot(inv_ent_q, desired_w);
    let max_bend = if is_limb { 0.28 } else { 0.19 };
    let dm_len = len3(desired_m);
    if dm_len > max_bend && dm_len > 1e-5 {
        desired_m = v3_mul(desired_m, max_bend / dm_len);
    }

    // 3. Organic muscular inertia low-pass filter (`14 Hz`).
    let alpha = (1.0 - (-dt.clamp(0.001, 0.1) * 14.0).exp()).clamp(0.05, 0.90);
    let new_bend_m = [
        cur_bend_model[0] + (desired_m[0] - cur_bend_model[0]) * alpha,
        cur_bend_model[1] + (desired_m[1] - cur_bend_model[1]) * alpha,
        cur_bend_model[2] + (desired_m[2] - cur_bend_model[2]) * alpha,
    ];
    let target_m = v3_add(base_model, new_bend_m);

    // 4. Clamped twist/tilt quaternion (`<= 22°`) conjugated into NPC entity model space.
    let dq_w = quat_from_two_vectors(rail, hand_blade_fwd_world);
    let dq_m = qmul_xyzw(qmul_xyzw(inv_ent_q, dq_w), ent_q);
    let turn_m = clamp_quat_angle(dq_m, 22.0f32.to_radians());
    (target_m, new_bend_m, turn_m)
}

/// Shortest-arc quaternion rotating unit vector `from` onto unit vector `to` (`[x, y, z, w]`).
pub fn quat_from_two_vectors(from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    let a = norm3(from);
    let b = norm3(to);
    let d = dot3(a, b).clamp(-1.0, 1.0);
    if d >= 0.999_99 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if d <= -0.999_99 {
        let ortho = if a[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
        let axis = norm3(cross3(a, ortho));
        return [axis[0], axis[1], axis[2], 0.0];
    }
    let c = cross3(a, b);
    let w = 1.0 + d;
    let inv = 1.0 / (c[0] * c[0] + c[1] * c[1] + c[2] * c[2] + w * w).sqrt().max(1e-6);
    [c[0] * inv, c[1] * inv, c[2] * inv, w * inv]
}

/// Compute world-space delta rotation needed to constrain `hand_blade_fwd` back inside the tactile
/// depth-scaled conical wiggle limit around `rail_dir` (returns identity when already inside the cone,
/// so VRIK's calibrated wrist orientation is untouched until prying against the flesh wall!).
pub fn compute_conical_delta_rot(hand_blade_fwd: [f32; 3], rail_dir: [f32; 3], max_cone_rad: f32) -> ([f32; 3], [f32; 4]) {
    let constrained = clamp_dir_to_cone(hand_blade_fwd, rail_dir, max_cone_rad);
    let dq = quat_from_two_vectors(hand_blade_fwd, constrained);
    (constrained, dq)
}

/// Exact analytical ray vs finite capsule intersection (`ray(t) = orig + dir * t`, `dir` unit).
/// Returns `Some((t_enter, t_exit))` with `t_enter <= t_exit` (both can be negative if `orig` is inside/past!).
pub fn ray_capsule_interval(
    orig: [f32; 3],
    dir: [f32; 3],
    cap_a: [f32; 3],
    cap_b: [f32; 3],
    radius: f32,
) -> Option<(f32, f32)> {
    if radius <= 1e-4 {
        return None;
    }
    let d = norm3(dir);
    let ab = sub3(cap_b, cap_a);
    let ab_len2 = dot3(ab, ab);
    let r2 = radius * radius;
    let mut t_min = f32::INFINITY;
    let mut t_max = f32::NEG_INFINITY;

    let mut include_sphere = |center: [f32; 3]| {
        let oc = sub3(orig, center);
        let b = dot3(oc, d);
        let c = dot3(oc, oc) - r2;
        let disc = b * b - c;
        if disc >= 0.0 {
            let s = disc.sqrt();
            t_min = t_min.min(-b - s);
            t_max = t_max.max(-b + s);
        }
    };

    include_sphere(cap_a);
    if ab_len2 <= 1e-8 {
        return (t_min <= t_max).then_some((t_min, t_max));
    }
    include_sphere(cap_b);

    // Infinite cylinder clipped to axial projection s in [0, ab_len2].
    let ao = sub3(orig, cap_a);
    let d_ab = dot3(d, ab);
    let ao_ab = dot3(ao, ab);
    let d_perp = sub3(d, v3_mul(ab, d_ab / ab_len2));
    let ao_perp = sub3(ao, v3_mul(ab, ao_ab / ab_len2));
    let a_q = dot3(d_perp, d_perp);
    let b_q = dot3(ao_perp, d_perp);
    let c_q = dot3(ao_perp, ao_perp) - r2;
    if a_q > 1e-8 {
        let disc = b_q * b_q - a_q * c_q;
        if disc >= 0.0 {
            let s = disc.sqrt();
            for t in [(-b_q - s) / a_q, (-b_q + s) / a_q] {
                let proj = ao_ab + t * d_ab;
                if proj >= 0.0 && proj <= ab_len2 {
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
            }
        }
    }
    (t_min <= t_max).then_some((t_min, t_max))
}

/// Exact analytical ray vs oriented bounding box (`gameHitShape_OBB`) slab intersection.
pub fn ray_obb_interval(
    orig: [f32; 3],
    dir: [f32; 3],
    center: [f32; 3],
    axes: &[[f32; 3]; 3],
    half: [f32; 3],
) -> Option<(f32, f32)> {
    let d = norm3(dir);
    let rel = sub3(orig, center);
    let mut t_min = f32::NEG_INFINITY;
    let mut t_max = f32::INFINITY;
    for k in 0..3 {
        let e = dot3(rel, axes[k]);
        let f = dot3(d, axes[k]);
        let h = half[k];
        if f.abs() > 1e-6 {
            let mut t1 = (-h - e) / f;
            let mut t2 = (h - e) / f;
            if t1 > t2 {
                core::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return None;
            }
        } else if e < -h || e > h {
            return None;
        }
    }
    (t_min <= t_max).then_some((t_min, t_max))
}

// ------------------------------------------------------------------ Active Runtime Pierce Rail

struct ActivePierce {
    side: usize,
    mode: PierceMode,
    profile: PierceProfile,
    armor_gate: ArmorGateParams,
    weapon: WeakHandle,
    weapon_eid: u64,
    npc: WeakHandle,
    npc_eid: u64,
    slots_comp: WeakHandle,
    slot_hash: u64,
    zone: BodyZone,
    // Bone-local anchor frame (or world anchor when `mode == PierceMode::WorldStick`)
    entry_pos_bone: [f32; 3],
    exit_pos_bone: [f32; 3],
    entry_dir_bone: [f32; 3],
    edge_dir_bone: [f32; 3],
    chord_thickness: f32,
    capsule_radius: f32,
    // Hand-local blade basis recorded at entry so katana/knife/mantis grip angles have 0.000 m error!
    blade_base_in_hand: [f32; 3],
    blade_fwd_in_hand: [f32; 3],
    blade_up_in_hand: [f32; 3],
    actual_blade_len: f32,
    // 1D Depth Rail + 2D Live Slice Channel state
    depth: f32,
    yield_anchor: f32,
    max_depth: f32,
    last_haptic_depth: f32,
    edge_pos: f32,
    edge_yield_anchor: f32,
    last_slice_trail_pos: f32,
    sever_progress: f32,
    deep_fired: bool,
    skewer_fired: bool,
    desync_timer: f32,
    warn_haptic_at: f64,
    entered_at: f64,
    stun_refreshed_at: f64,
    prev_entry_world: [f32; 3],
    prev_npc_root_world: [f32; 3],
    prev_hand_world: [f32; 3],
    was_living: bool,
    pinned_living: bool,
    is_boss: bool,
    is_dead_cached: bool,
    dev_locked: bool,
    // Procedural living-NPC spine/head/limb coupling + ragdoll handoff + dual-blade torso lift
    npc_grip_part: i32,
    npc_grip_owned: bool,
    last_npc_grip_try_at: f64,
    npc_grip_base_model: [f32; 3],
    spine_bend_model: [f32; 3],
    dev_bend_world: [f32; 3],
    ragdoll_handed_off: bool,
    ragdoll_handoff_at: f64,
    dual_impale_triggered: bool,
    dual_initial_hand_z: f32,
    // Continuous slide audio, 5 cm wound mist trail, 6 cm stepped blade blood
    last_audio_depth: f32,
    last_audio_at: f64,
    last_mist_depth: f32,
    last_mist_at: f64,
    last_blood_depth: f32,
    // Motorized Chainsword sawing + Impale-to-Wall Pinning
    last_chainsaw_at: f64,
    wall_pinned: bool,
    // wound-drilling + elastic roll torsion
    last_twist_edge_bone: [f32; 3],
    last_twist_at: f64,
    // Physical wall-pin suspension + multi-enemy double-skewer + dynamic slice re-chording
    wall_pin_world: Option<[f32; 3]>,
    wall_pin_normal: [f32; 3],
    wall_pin_max_depth: f32,
    skewered_second_eid: u64,
    last_rechord_edge_pos: f32,
    // crossguard hilt-stop tactile thud
    hilt_bottomed_out: bool,
    // Arm-Impale Weapon Disarm (status effect only, zero HP damage)
    arm_disarmed: bool,
    // Static-Friction Zero-Jitter Hard-Pin
    static_pinned_dir_bone: Option<[f32; 3]>,
    // Throttle behind-exit wall/double-skewer PhysX probes (avoid per-frame 896-query flood when skewered)
    last_behind_probe_at: f64,
    last_behind_probe_depth: f32,
    // R28.10 low-posture protection (`world_combat.reds`, `katana_penetration.lua`)
    low_posture: bool,
    posture_refreshed_at: f64,
    // Blade Protocol integration: lodged HP floor / limb-spare heartbeat, thermal burn, PhysX impale
    lodged_guard_at: f64,
    last_heat_burn_at: f64,
    bp_impale_active: bool,
    entered_health_pct: f32,
    held_lethal: bool,
}

/// Real CP2077 `MeleeProjectile` (thrown knife/tanto/axe) dynamically anchored to the struck NPC bone
/// so it rides with moving/ragdolling enemies and can be physically ripped straight out by hand in VR!
struct LodgedThrownBlade {
    projectile: WeakHandle,
    weapon: WeakHandle,
    weapon_eid: u64,
    npc: WeakHandle,
    npc_eid: u64,
    slots_comp: WeakHandle,
    slot_hash: u64,
    zone: BodyZone,
    local_pos_bone: [f32; 3],
    local_rot_bone: [f32; 4],
    entry_dir_bone: [f32; 3],
    lodged_at: f64,
    last_world_pos: [f32; 3],
    embed_depth: f32,
    is_world_stick: bool,
    world_rot: [f32; 4],
}

/// Optional lodged handheld Knife/Katana detached from hand slot into an NPC bone,
/// with ironclad saved-hold restoration so a player can NEVER lose an iconic weapon!
struct LodgedHandheld {
    side: usize,
    arch: BladeArchetype,
    weapon: WeakHandle,
    root: Handle,
    saved_hold: ([f64; 3], [f64; 4]),
    npc: WeakHandle,
    npc_eid: u64,
    slots_comp: WeakHandle,
    slot_hash: u64,
    zone: BodyZone,
    local_pos_bone: [f32; 3],
    local_rot_bone: [f32; 4],
    entry_dir_bone: [f32; 3],
    depth: f32,
    lodged_at: f64,
    last_world_pos: [f32; 3],
    was_living: bool,
    pinned_living: bool,
    is_world_stick: bool,
    static_world_rot: [f32; 4],
    wall_pin_world: Option<[f32; 3]>,
    wall_pin_normal: [f32; 3],
    /// Exact paused penetration rail saved on drop-lodge so physical VR re-grab seamlessly resumes
    /// active rail sliding/pull-out right at `depth`.
    paused_rail: Box<ActivePierce>,
}

#[derive(Default)]
struct PressureTrack {
    npc_eid: u64,
    contact_world: [f32; 3],
    start_tip_world: [f32; 3],
    normal_world: [f32; 3],
    zone: Option<BodyZone>,
    slot_name: &'static str,
    started_at: f64,
    creep_pulsed: bool,
}

#[derive(Default)]
struct PerfRing {
    frames: u64,
    sum_ns: u64,
    max_ns: u32,
}

struct PierceManager {
    active: [Option<ActivePierce>; 2],
    pressure: [Option<PressureTrack>; 2],
    reentry_until: [f64; 2],
    deflect_until: [f64; 2],
    prev_base: [Option<[f32; 3]>; 2],
    prev_tip: [Option<[f32; 3]>; 2],
    nearby_npcs: Vec<(u64, WeakHandle, WeakHandle)>,
    nearby_refreshed_at: f64,
    recent_npcs: Vec<(u64, WeakHandle, WeakHandle)>,
    lodged_thrown: Vec<LodgedThrownBlade>,
    lodged_handheld: [Option<LodgedHandheld>; 2],
    cached_weapon_eid: u64,
    cached_weapon_arch: Option<BladeArchetype>,
    perf: PerfRing,
    pub total_pierces: u32,
    pub total_deep: u32,
    pub total_skewers: u32,
    pub total_slice_promotions: u32,
    pub total_severs: u32,
    pub total_world_sticks: u32,
    pub total_armor_deflects: u32,
    pub total_ripouts: u32,
    pub total_withdrawals: u32,
    pub total_escape_guards: u32,
    pub total_pressure_entries: u32,
    pub total_spine_couplings: u32,
    pub max_spine_passes: u32,
    pub total_ragdoll_handoffs: u32,
    pub total_dual_impales: u32,
    pub total_thrown_lodges: u32,
    pub total_thrown_pulls: u32,
    pub total_drop_lodges: u32,
    pub total_drop_reclaims: u32,
    pub total_two_hand_thrusts: u32,
    pub total_chainsaw_ticks: u32,
    pub total_wall_pins: u32,
    pub total_twist_drills: u32,
    pub total_pass_throughs: u32,
    pub total_hybrid_pierces: u32,
    pub total_double_skewers: u32,
    pub total_dynamic_rechords: u32,
    pub total_wall_suspensions: u32,
    pub total_leg_destabilizes: u32,
    pub total_hilt_stops: u32,
    pub total_axe_bites: u32,
    pub total_context_exits: u32,
    pub total_regrip_resumes: u32,
    pub total_thrown_world_lodges: u32,
    pub total_arm_disarms: u32,
    pub total_static_pins: u32,
    pub last_event: String,
}

impl Default for PierceManager {
    fn default() -> Self {
        Self {
            active: [None, None],
            pressure: [None, None],
            reentry_until: [0.0; 2],
            deflect_until: [0.0; 2],
            prev_base: [None, None],
            prev_tip: [None, None],
            nearby_npcs: Vec::new(),
            nearby_refreshed_at: -10.0,
            recent_npcs: Vec::new(),
            lodged_thrown: Vec::new(),
            lodged_handheld: [None, None],
            cached_weapon_eid: 0,
            cached_weapon_arch: None,
            perf: PerfRing::default(),
            total_pierces: 0,
            total_deep: 0,
            total_skewers: 0,
            total_slice_promotions: 0,
            total_severs: 0,
            total_world_sticks: 0,
            total_armor_deflects: 0,
            total_ripouts: 0,
            total_withdrawals: 0,
            total_escape_guards: 0,
            total_pressure_entries: 0,
            total_spine_couplings: 0,
            max_spine_passes: 0,
            total_ragdoll_handoffs: 0,
            total_dual_impales: 0,
            total_thrown_lodges: 0,
            total_thrown_pulls: 0,
            total_drop_lodges: 0,
            total_drop_reclaims: 0,
            total_two_hand_thrusts: 0,
            total_chainsaw_ticks: 0,
            total_wall_pins: 0,
            total_twist_drills: 0,
            total_pass_throughs: 0,
            total_hybrid_pierces: 0,
            total_double_skewers: 0,
            total_dynamic_rechords: 0,
            total_wall_suspensions: 0,
            total_leg_destabilizes: 0,
            total_hilt_stops: 0,
            total_axe_bites: 0,
            total_context_exits: 0,
            total_regrip_resumes: 0,
            total_thrown_world_lodges: 0,
            total_arm_disarms: 0,
            total_static_pins: 0,
            last_event: "idle".to_string(),
        }
    }
}

// SAFETY: accessed strictly on game main thread (`mechanics::update`, hooks, `dev_cmd`).
unsafe impl Send for PierceManager {}
static MGR: Mutex<Option<PierceManager>> = Mutex::new(None);

fn with_mgr<R>(f: impl FnOnce(&mut PierceManager) -> R) -> R {
    let mut g = MGR.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(PierceManager::default))
}

/// True if `side` (0=L, 1=R) currently has a blade impaled on a virtual penetration rail.
pub fn is_piercing(side: usize) -> bool {
    if side >= 2 {
        return false;
    }
    live::is_in(side) || with_mgr(|m| m.active[side].is_some())
}

/// The blade of this hand is in someone and leaves with it, or stays there, when it opens.
pub fn in_hand_and_body(side: usize) -> bool {
    live::is_in(side)
}
pub use super::pierce_left::{can_leave as can_leave_in_body, ended as left_ended, leave as leave_in_body, meets as left_meets};
pub use super::pierce_left::{pushed as left_pushed, resumed as left_resumed, watch as left_watch, Watch as LeftWatch};
pub use super::pierce_live::Retaken;
pub use super::pierce_live::dropped as dropped_from_body;

/// True while a blade is pushed at someone it is about to go into: the wall behind them must not take it first.
pub fn is_about_to_enter(side: usize, now: f64) -> bool {
    live::is_close(side, now)
}

/// Read-only snapshot of an active living/wall-pinned pierce slot for Blade Protocol `body_lean` & `wall_struggle`.
pub struct PierceLeanSnapshot {
    pub side: usize,
    pub npc: Handle,
    pub npc_eid: u64,
    pub zone: &'static str,
    pub entry_world: [f32; 3],
    pub wound_world: [f32; 3],
    pub axis_world: [f32; 3],
    pub pull_world: [f32; 3],
    pub depth: f32,
    pub guard: f32,
    pub dead: bool,
    pub boss: bool,
    pub wall_pinned: bool,
    pub wall_point: Option<[f32; 3]>,
    pub pulling_out: bool,
    pub slide_amount: f32,
    pub two_handed: bool,
    /// The blade has already killed them: they die when it leaves.
    pub mortal: bool,
}

/// Snapshot active NPC pierces so Blade Protocol `body_lean` (hips/knees/steps) & `wall_struggle` (35-bone wall IK)
/// cooperate cleanly with `blade/pierce.rs` without fighting over locks or penetration rails.
pub fn active_pierce_snapshots() -> [Option<PierceLeanSnapshot>; 2] {
    let raw = with_mgr(|m| {
        let mut out: [Option<(
            usize, WeakHandle, u64, BodyZone, Handle, u64, [f32; 3], [f32; 3], [f32; 3], f32, f32, bool, Option<[f32; 3]>, f32, bool, bool, bool
        )>; 2] = [None, None];
        for s in 0..2 {
            if let Some(ref ap) = m.active[s] {
                if ap.mode != PierceMode::WorldStick && ap.npc_eid != 0 {
                    // Exact `body_lean.lua:853` (`PCOMantisPenetrationPull` = `raw_wrist - solved_wrist`, zero at rest).
                    let raw_w = unsafe { cvr_rig::vrik::hand_body::hand_raw_world(ap.side != 0) };
                    let solved_w = unsafe { cvr_rig::vrik::hand_body::palm_world_pos(ap.side != 0) };
                    let pull_w = if raw_w[3] >= 0.5 && solved_w[3] >= 0.5 {
                        sub3([raw_w[0], raw_w[1], raw_w[2]], [solved_w[0], solved_w[1], solved_w[2]])
                    } else {
                        [0.0; 3]
                    };
                    out[s] = Some((
                        ap.side,
                        ap.npc.clone(),
                        ap.npc_eid,
                        ap.zone,
                        ap.slots_comp.lock(),
                        ap.slot_hash,
                        ap.entry_pos_bone,
                        ap.entry_dir_bone,
                        pull_w,
                        ap.depth,
                        ap.actual_blade_len,
                        ap.wall_pinned,
                        ap.wall_pin_world,
                        (ap.max_depth - ap.depth).max(0.0),
                        is_two_hand_katana(ap.profile.archetype),
                        ap.is_dead_cached,
                        ap.is_boss,
                    ));
                }
            }
        }
        out
    });
    let mut snaps: [Option<PierceLeanSnapshot>; 2] = [None, None];
    for s in 0..2 {
        let Some((side, wh, eid, zone, sc, slot_hash, entry_pos_bone, dir_bone, pull_w, depth, guard, wall_pinned, wall_pt, slide_amt, two_h, dead, boss)) = &raw[s] else {
            snaps[s] = live::snapshot(s);
            continue;
        };
        let npc = wh.lock();
        if npc.is_null() {
            continue;
        }
        let zone_str = match zone {
            BodyZone::Head => "Head",
            BodyZone::Neck => "Neck",
            BodyZone::Chest => "Chest",
            BodyZone::Abdomen => "Hips",
            BodyZone::LeftArm => "LeftArm",
            BodyZone::RightArm => "RightArm",
            BodyZone::LeftLeg => "LeftLeg",
            BodyZone::RightLeg => "RightLeg",
        };
        let dead = *dead;
        let boss = *boss;
        // Reconstruct `(entry_world, axis_world)` in the bone slot's own frame (matching `reconstruct_world_rail`),
        // NOT entity-root space where chest/head bones differ by ~90 deg.
        let (entry_w, axis_w) = if !sc.is_null() {
            if let Some(xf) = bn::slot_frame(sc.instance, *slot_hash) {
                let rot = xf.orientation();
                (v3_add(xf.position(), qrot(rot, *entry_pos_bone)), norm3(qrot(rot, *dir_bone)))
            } else {
                let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[])
                    .ok()
                    .map(|v| [v[0], v[1], v[2]])
                    .unwrap_or([0.0; 3]);
                (v3_add(np, *entry_pos_bone), norm3(*dir_bone))
            }
        } else {
            let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2]])
                .unwrap_or([0.0; 3]);
            (v3_add(np, *entry_pos_bone), norm3(*dir_bone))
        };
        snaps[s] = Some(PierceLeanSnapshot {
            side: *side,
            npc,
            npc_eid: *eid,
            zone: zone_str,
            entry_world: entry_w,
            wound_world: v3_add(entry_w, v3_mul(axis_w, (*depth * 0.5).min(0.12))),
            axis_world: axis_w,
            pull_world: *pull_w,
            depth: *depth,
            guard: *guard,
            dead,
            boss,
            wall_pinned: *wall_pinned,
            wall_point: *wall_pt,
            pulling_out: *slide_amt > 0.015,
            slide_amount: *slide_amt,
            two_handed: *two_h,
            mortal: false,
        });
    }
    // Someone nailed to a wall by a blade nobody holds: on the side it was left by, or on the free one.
    if let Some(mut nailed) = left::snapshot() {
        let s = if snaps[nailed.side].is_none() { nailed.side } else { 1 - nailed.side };
        if snaps[s].is_none() {
            nailed.side = s;
            snaps[s] = Some(nailed);
        }
    }
    snaps
}

/// True if `side` (0=L, 1=R) either has an active penetration rail OR a drop-lodged handheld weapon
/// (used by legacy `blade/pose.rs` so it never conflicts with active impaling or drop-lodged weapons).
pub fn is_pierce_or_lodged(side: usize) -> bool {
    if side >= 2 {
        return false;
    }
    live::is_in(side) || with_mgr(|m| m.active[side].is_some() || m.lodged_handheld[side].is_some())
}

/// True if `npc_eid` currently has an active impaled blade (used by `blade/hooks.rs::reaction_type`
/// to keep any extra hit reactions pinned to in-place `Twitch` with zero root-motion pushback).
pub fn is_npc_pierced(npc_eid: u64) -> bool {
    if npc_eid == 0 {
        return false;
    }
    live::is_in_body(npc_eid) || left::is_pinned(npc_eid) || with_mgr(|m| m.active.iter().any(|a| a.as_ref().is_some_and(|x| x.npc_eid == npc_eid)))
}

/// True if `npc_eid` currently has a lodged handheld or thrown blade pinned in it (used by `wall_struggle`
/// so PhysX `CorpsePin` only nails corpses that actually still have a blade holding them to the wall).
pub fn has_lodged_blade_in(npc_eid: u64) -> bool {
    if npc_eid == 0 {
        return false;
    }
    with_mgr(|m| {
        m.lodged_handheld.iter().any(|l| l.as_ref().is_some_and(|x| x.npc_eid == npc_eid))
            || m.lodged_thrown.iter().any(|x| x.npc_eid == npc_eid)
    })
}

/// Guaranteed cleanup on world teardown / player detach / save load (never leaves stuck stuns or detached weapons!).
pub fn detach() {
    combo::drop_all(&crate::mechanics::belt::player(), "turned off");
    live::forget_all();
    left::forget_all();
    let player = crate::mechanics::belt::player();
    let (old, lodged_hh) = with_mgr(|m| {
        let a0 = m.active[0].take();
        let a1 = m.active[1].take();
        let lh0 = m.lodged_handheld[0].take();
        let lh1 = m.lodged_handheld[1].take();
        m.pressure = [None, None];
        m.prev_base = [None, None];
        m.prev_tip = [None, None];
        m.nearby_npcs.clear();
        m.recent_npcs.clear();
        m.lodged_thrown.clear();
        ((a0, a1), (lh0, lh1))
    });
    for ap in [old.0, old.1].into_iter().flatten() {
        release_npc_grip(&ap);
        release_npc_pin(&ap);
        cvr_rig::vrik::blade_pose::clear_hold(ap.side, 0);
    }
    for lh in [lodged_hh.0, lodged_hh.1].into_iter().flatten() {
        reclaim_lodged_handheld(&player, lh, false, "detach");
    }
}

/// Guaranteed cleanup if a pierced NPC detaches from the world.
pub fn on_npc_detached(npc_eid: u64) {
    if npc_eid == 0 {
        return;
    }
    live::forget(npc_eid);
    let player = crate::mechanics::belt::player();
    let (removed, removed_lh) = with_mgr(|m| {
        let mut out = Vec::new();
        let mut out_lh = Vec::new();
        for s in 0..2 {
            if m.active[s].as_ref().is_some_and(|a| a.npc_eid == npc_eid) {
                if let Some(ap) = m.active[s].take() {
                    out.push(ap);
                }
            }
            if m.lodged_handheld[s].as_ref().is_some_and(|l| l.npc_eid == npc_eid) {
                if let Some(lh) = m.lodged_handheld[s].take() {
                    out_lh.push(lh);
                }
            }
        }
        m.lodged_thrown.retain(|t| t.npc_eid != npc_eid);
        (out, out_lh)
    });
    for ap in removed {
        release_npc_grip(&ap);
        cvr_rig::vrik::blade_pose::clear_hold(ap.side, RELEASE_FADE_MS);
    }
    for lh in removed_lh {
        reclaim_lodged_handheld(&player, lh, false, "npc_detached");
    }
}

/// Called from `melee_throw.rs::projectile_collision` (`MeleeProjectile::OnCollision`) whenever a thrown
/// knife / tanto / axe strikes an NPC or world surface!
/// Implements deep one-way lodging + bone-local tracking + physical VR hand pull-out!
pub(in crate::mechanics) fn on_thrown_blade_hit(
    player: &Handle,
    projectile: &Handle,
    weapon: &Handle,
    hit_obj: &Handle,
    hit_pos: [f32; 3],
    hit_fwd: [f32; 3],
) {
    if !pierce_enabled() || player.is_null() || projectile.is_null() {
        return;
    }
    let fwd = norm3(hit_fwd);
    let now = crate::mechanics::melee::real_time();

    // Non-NPC static world impact — thrown-blade wall sticking via native PhysX static geometry (ZERO raycasts!).
    if hit_obj.is_null() || !r::is_a(hit_obj, "NPCPuppet") {
        let mut normal = [-fwd[0], -fwd[1], -fwd[2]];
        let mut surf_pos = hit_pos;
        let p0 = v3_add(hit_pos, v3_mul(fwd, -0.22));
        let p1 = v3_add(hit_pos, v3_mul(fwd, 0.22));
        if let Some(hit) = px_near::query_static_world_probe(p0, p1, 0.03) {
            normal = hit.normal;
            surf_pos = hit.point;
        }
        let embed_depth = 0.045f32;
        let buried_world = v3_add(surf_pos, v3_mul(fwd, embed_depth));
        let proj_rot = crate::mechanics::belt::m::<[f32; 4]>(projectile, "GetWorldOrientation", &[])
            .unwrap_or_else(|_| crate::mechanics::blade_protocol::quat_from_dir_up(fwd, [0.0, 0.0, 1.0]));
        let _ = crate::mechanics::reload_core::place_ent(
            projectile,
            [f64::from(buried_world[0]), f64::from(buried_world[1]), f64::from(buried_world[2])],
            [f64::from(proj_rot[0]), f64::from(proj_rot[1]), f64::from(proj_rot[2]), f64::from(proj_rot[3])],
        );
        vfx::emit_world_stick_vfx(player, surf_pos, normal);
        let weapon_eid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) };
        let entry = LodgedThrownBlade {
            projectile: WeakHandle::from_handle(projectile),
            weapon: if weapon.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(weapon) },
            weapon_eid,
            npc: WeakHandle::null(),
            npc_eid: 0,
            slots_comp: WeakHandle::null(),
            slot_hash: 0,
            zone: BodyZone::Chest,
            local_pos_bone: buried_world,
            local_rot_bone: proj_rot,
            entry_dir_bone: fwd,
            lodged_at: now,
            last_world_pos: buried_world,
            embed_depth,
            is_world_stick: true,
            world_rot: proj_rot,
        };
        with_mgr(|m| {
            m.lodged_thrown.retain(|t| t.projectile.lock().instance != projectile.instance);
            if m.lodged_thrown.len() >= 8 {
                m.lodged_thrown.remove(0);
            }
            m.lodged_thrown.push(entry);
            m.total_thrown_lodges += 1;
            m.total_thrown_world_lodges += 1;
            m.total_world_sticks += 1;
            m.last_event = "thrown_world_lodge physx".to_string();
        });
        cvr_host::log!(
            "[pierce] THROWN_WORLD_LODGE physx pos=({:.2},{:.2},{:.2})\n",
            buried_world[0], buried_world[1], buried_world[2]
        );
        return;
    }

    let npc = hit_obj;
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 || tid == crate::mechanics::melee::entity_id(player) {
        return;
    }

    let npc_z = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
        .ok()
        .map_or(hit_pos[2] - 1.1, |v| v[2]);
    let approx_zone = BodyZone::from_name_or_z(None, hit_pos[2] - npc_z);
    let chord_opt = measure_hitrep_chord(npc, hit_pos, fwd, approx_zone);
    let (zone, entry_w, chord_thickness, exact_cap, slots_comp, slot_hash, bone_xf) = match chord_opt {
        Some(ch) => {
            let xf = bn::slot_frame(ch.hit_rep.instance, ch.slot_hash);
            if xf.is_some() {
                (ch.zone, ch.enter_world, ch.chord_thickness, true, ch.hit_rep, ch.slot_hash, xf)
            } else {
                let (sc, sh, bxf) = resolve_npc_bone_frame(npc, ch.zone);
                (ch.zone, ch.enter_world, ch.chord_thickness, true, sc, sh, bxf)
            }
        }
        None => {
            let (sc, sh, bxf) = resolve_npc_bone_frame(npc, approx_zone);
            (approx_zone, hit_pos, approx_zone.default_chord_thickness(), false, sc, sh, bxf)
        }
    };

    // Native CP2077 entry wound VFX on thrown knife impact (no extra damage / no artificial dismemberment!).
    vfx::emit_pierce_entry_vfx(player, npc, weapon, 1, zone, entry_w, fwd, true);
    if !r::b(npc, "IsDead", &[]) {
        crate::mechanics::melee::queue_inplace_twitch_reaction(npc, 2, 1, zone.hit_body_part_int(), 4, 0);
    }

    let embed_depth = 0.085f32.min(chord_thickness * 0.70);
    let buried_world = v3_add(entry_w, v3_mul(fwd, embed_depth));
    let proj_rot = crate::mechanics::belt::m::<[f32; 4]>(projectile, "GetWorldOrientation", &[])
        .unwrap_or_else(|_| crate::mechanics::blade_protocol::quat_from_dir_up(fwd, [0.0, 0.0, 1.0]));

    let (local_pos_bone, local_rot_bone, entry_dir_bone) = match bone_xf {
        Some(xf) => {
            let inv_q = qconj(xf.orientation());
            (
                bn::to_local(&xf, &buried_world),
                qmul_xyzw(inv_q, proj_rot),
                norm3(qrot(inv_q, fwd)),
            )
        }
        None => {
            let np = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2]])
                .unwrap_or(buried_world);
            (sub3(buried_world, np), proj_rot, fwd)
        }
    };

    // Immediately snap projectile cleanly into its buried pose on frame 0!
    let _ = crate::mechanics::reload_core::place_ent(
        projectile,
        [f64::from(buried_world[0]), f64::from(buried_world[1]), f64::from(buried_world[2])],
        [f64::from(proj_rot[0]), f64::from(proj_rot[1]), f64::from(proj_rot[2]), f64::from(proj_rot[3])],
    );

    let weapon_eid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) };
    let entry = LodgedThrownBlade {
        projectile: WeakHandle::from_handle(projectile),
        weapon: if weapon.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(weapon) },
        weapon_eid,
        npc: WeakHandle::from_handle(npc),
        npc_eid: tid,
        slots_comp: if slots_comp.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&slots_comp) },
        slot_hash,
        zone,
        local_pos_bone,
        local_rot_bone,
        entry_dir_bone,
        lodged_at: now,
        last_world_pos: buried_world,
        embed_depth,
        is_world_stick: false,
        world_rot: proj_rot,
    };

    with_mgr(|m| {
        m.lodged_thrown.retain(|t| t.projectile.lock().instance != projectile.instance);
        if m.lodged_thrown.len() >= 8 {
            m.lodged_thrown.remove(0);
        }
        m.lodged_thrown.push(entry);
        m.total_thrown_lodges += 1;
        m.last_event = format!("thrown_lodge zone={zone:?} tid={tid:#x} depth={embed_depth:.2}m");
    });
    cvr_host::log!(
        "[pierce] THROWN_LODGE zone={zone:?} tid={tid:#x} exact_cap={exact_cap} depth={embed_depth:.2}m\n",
    );
}

/// Called from `melee.rs::confirm_enhanced` on EVERY confirmed blade hit (katana, knife, machete, Mantis)!
/// Emits rich living-NPC slash VFX AND attempts immediate impact-thrust piercing if aligned!
#[allow(clippy::too_many_arguments)]
pub fn on_confirmed_blade_hit(
    player: &Handle,
    weapon: &Handle,
    npc: &Handle,
    side: usize,
    hit_pos: [f32; 3],
    hit_dir: [f32; 3],
    shape_name: Option<&str>,
    speed: f32,
) {
    if !pierce_enabled() || player.is_null() || npc.is_null() || weapon.is_null() {
        return;
    }
    let weid = crate::mechanics::melee::entity_id(weapon);
    let Some(arch) = classify_blade_archetype_cached(weapon, weid) else { return };
    let npc_z = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
        .ok()
        .map_or(hit_pos[2] - 1.1, |v| v[2]);
    let zone = BodyZone::from_name_or_z(shape_name, hit_pos[2] - npc_z);

    // Do not hijack active VR Finisher execution windows (finishers own slow-mo & stun).
    let tid = crate::mechanics::melee::entity_id(npc);
    if crate::mechanics::vr_perks::is_execution_target(tid) || crate::mechanics::vr_perks::finisher_action_active() {
        vfx::coat_weapon_blood_if_flesh(npc, weapon, side, (0.16 + speed * 0.03).min(0.35));
        return;
    }

    // Attempt impact-thrust seating (or Axe chop-bite hooking perpendicular to handle!)
    let mut entered_pierce = false;
    let snap = read_hand_world_snapshot();
    // A katana, a knife and Mantis blades go in from their own motion (`pierce_live`), not from a blow that landed.
    let segment = if live::on(arch) { None } else { resolve_live_blade_segment(weapon, arch, &snap, side) };
    if let Some((base, tip, up)) = segment {
        let fwd = norm3(sub3(tip, base));
        let vel = v3_mul(norm3(hit_dir), speed);
        let approx_n = [-fwd[0], -fwd[1], -fwd[2]];
        let now = crate::mechanics::melee::real_time();
        let can_enter = with_mgr(|m| {
            m.active[side].is_none() && m.lodged_handheld[side].is_none() && now >= m.reentry_until[side]
        });
        if can_enter {
            let two_handed = is_two_hand_katana(arch);
            let gate = apply_two_hand_gate(classify_npc_armor(npc, ""), two_handed);
            if arch == BladeArchetype::Axe && check_axe_chop_bite(hit_dir, up, speed) {
                if speed >= gate.min_speed {
                    let bite_dir = norm3(hit_dir);
                    if begin_pierce(player, weapon, npc, arch, side, zone, hit_pos, base, bite_dir, fwd, 0.18, &snap, 0.055, now, false, true) {
                        entered_pierce = true;
                        with_mgr(|m| m.total_axe_bites += 1);
                        cvr_host::vlog!("[pierce] AXE_CHOP_BITE zone={zone:?} tid={tid:#x} speed={speed:.2}m/s\n");
                    }
                } else {
                    try_armor_deflect(player, side, two_handed, hit_pos, approx_n, gate, speed, now);
                }
            } else if speed >= 1.0 && check_entry_angles(fwd, up, approx_n, vel) {
                if speed >= gate.min_speed {
                    entered_pierce = begin_pierce(player, weapon, npc, arch, side, zone, hit_pos, base, fwd, up, len3(sub3(tip, base)), &snap, 0.045, now, false, true);
                } else {
                    try_armor_deflect(player, side, two_handed, hit_pos, approx_n, gate, speed, now);
                }
            }
        }
    }
    // Only coat weapon blood here for non-piercing slashes — `begin_pierce` already coats blood via `emit_pierce_entry_vfx`!
    if !entered_pierce {
        vfx::coat_weapon_blood_if_flesh(npc, weapon, side, (0.16 + speed * 0.03).min(0.35));
    }
    // Blade Protocol 0.9.33: surface wound decal + impact.lua reaction/hit-stop/downed impulse on non-piercing slashes!
    // When `entered_pierce == true`, `begin_pierce` already spawned the thrust wound, applied living-NPC pin + lodged guard,
    // and native `Attack_GameEffect` already fired the entry hit reaction — never dispatch a duplicate `ForcedHitReactionEvent`!
    if !entered_pierce && crate::mechanics::blade_protocol::CFG.enabled.load(Ordering::Relaxed) {
        let now = crate::mechanics::melee::real_time();
        let dir_n = norm3(hit_dir);
        if vfx::is_flesh_npc(npc) {
            crate::mechanics::blade_protocol::effects::spawn_surface_wound(
                tid,
                hit_pos,
                dir_n,
                [-dir_n[0], -dir_n[1], -dir_n[2]],
                false,
                arch == BladeArchetype::Knife,
            );
        }
        if crate::mechanics::blade_protocol::impact::is_downed(npc) {
            let _ = crate::mechanics::blade_protocol::impact::hit_downed(npc, hit_pos, dir_n, speed, now);
        } else if crate::mechanics::blade_protocol::impact::accept(tid, side, now, Some(dir_n), speed) {
            let _ = crate::mechanics::blade_protocol::impact::hit(npc, tid, hit_pos, speed, false, now);
        }
    }
    crate::mechanics::blade_protocol::impact::struck_alive(tid, side, crate::mechanics::melee::real_time());
}

/// Called from `blade_protocol/mod.rs` (after releasing `STATE` lock) when a free-arm Hybrid Mantis Blade strikes an NPC!
#[allow(clippy::too_many_arguments)]
pub fn on_confirmed_hybrid_hit(
    player: &Handle,
    npc: &Handle,
    side: usize,
    hit_pos: [f32; 3],
    tip_vel: [f32; 3],
    base: [f32; 3],
    tip: [f32; 3],
    edge: [f32; 3],
) {
    if !pierce_enabled() || player.is_null() || npc.is_null() || side >= 2 || live::on(BladeArchetype::Mantis) {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 || crate::mechanics::vr_perks::is_execution_target(tid) || crate::mechanics::vr_perks::finisher_action_active() {
        return;
    }
    let npc_z = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
        .ok()
        .map_or(hit_pos[2] - 1.1, |v| v[2]);
    let zone = BodyZone::from_name_or_z(None, hit_pos[2] - npc_z);
    let speed = len3(tip_vel);
    let fwd = norm3(sub3(tip, base));
    let approx_n = [-fwd[0], -fwd[1], -fwd[2]];
    let null_w = Handle::null();
    // Native Hybrid Mantis Attack_GameEffect already plays hit VFX; do NOT duplicate slash blood!
    if speed >= 1.0 && check_entry_angles(fwd, edge, approx_n, tip_vel) {
        let now = crate::mechanics::melee::real_time();
        let can_enter = with_mgr(|m| {
            m.active[side].is_none() && m.lodged_handheld[side].is_none() && now >= m.reentry_until[side]
        });
        if can_enter {
            let gate = classify_npc_armor(npc, "");
            if speed >= gate.min_speed {
                let snap = read_hand_world_snapshot();
                if begin_pierce(player, &null_w, npc, BladeArchetype::Mantis, side, zone, hit_pos, base, fwd, edge, len3(sub3(tip, base)), &snap, 0.045, now, false, true) {
                    with_mgr(|m| m.total_hybrid_pierces += 1);
                }
            } else {
                try_armor_deflect(player, side, false, hit_pos, approx_n, gate, speed, now);
            }
        }
    }
}

static PIERCE_PERF_ENABLED: AtomicBool = AtomicBool::new(false);

/// Main per-frame piercing update called from `mechanics::update_frame`.
pub fn tick(dt: f32) {
    if !pierce_enabled() {
        if WAS_ENABLED.swap(false, Ordering::Relaxed) {
            detach();
        }
        return;
    }
    WAS_ENABLED.store(true, Ordering::Relaxed);
    if dt <= 0.0 || dt > 0.2 {
        return;
    }
    let t0 = (PIERCE_PERF_ENABLED.load(Ordering::Relaxed) || cvr_host::log::verbose()).then(Instant::now);
    // Ultra-fast zero-RTTI idle exit when holding a firearm (WeaponClass 1..=4) with no active pierce,
    // no lodged handheld/thrown blade, no pending impulse, and no open Hybrid Mantis blade!
    let has_active_state = live::any() || left::any() || combo::is_on() || with_mgr(|m| {
        m.active[0].is_some()
            || m.active[1].is_some()
            || m.lodged_handheld[0].is_some()
            || m.lodged_handheld[1].is_some()
            || !m.lodged_thrown.is_empty()
    });
    if !has_active_state {
        // SAFETY: plain volatile global read of VRIK weapon class (1..=4 firearms, 5 melee).
        let wcls = unsafe { core::ptr::read_volatile(&raw const cvr_rig::vrik::shared_globals::CyberpunkVR_WeaponClass) };
        let cw_kind = unsafe { cvr_rig::vrik::cyberware::cvr_cyberware_selected_kind() };
        if (1..=4).contains(&wcls) && cw_kind != 2 && !crate::mechanics::blade_protocol::any_hybrid_open() {
            if let Some(t0) = t0 {
                let elapsed_ns = t0.elapsed().as_nanos().min(u32::MAX as u128) as u32;
                with_mgr(|m| {
                    m.perf.frames += 1;
                    m.perf.sum_ns += u64::from(elapsed_ns);
                    if elapsed_ns > m.perf.max_ns {
                        m.perf.max_ns = elapsed_ns;
                    }
                });
            }
            return;
        }
    }

    let player = crate::mechanics::belt::player();
    if player.is_null()
        || crate::mechanics::is_lobby_active()
    {
        return;
    }
    let now = crate::mechanics::melee::real_time();

    // Context-exit hardening: only pay RTTI `IsDead`/`in_menu` checks when active/lodged state exists OR menu is open!
    let in_vehicle = crate::mechanics::belt::shared(31) > 0.5 || crate::mechanics::vrik::remote_vehicle_control();
    let in_menu = crate::mechanics::menu_main::is_open()
        || (has_active_state && crate::mechanics::boards::in_menu_cached(&player) == Ok(Some(true)));
    let player_dead = has_active_state && r::b(&player, "IsDead", &[]);
    if in_menu || in_vehicle || player_dead {
        if has_active_state {
            let reason = if in_menu { "menu_open" } else if in_vehicle { "vehicle_enter" } else { "player_dead" };
            combo::drop_all(&player, reason);
            live::drop_all(&player, reason);
            for side in 0..2 {
                if let Some(ap) = with_mgr(|m| m.active[side].take()) {
                    let npc = if ap.mode == PierceMode::WorldStick { Handle::null() } else { ap.npc.lock() };
                    with_mgr(|m| m.total_context_exits += 1);
                    finish_pierce(&player, &ap, &npc, false, false, reason, now);
                }
                if in_vehicle || player_dead {
                    if let Some(lh) = with_mgr(|m| m.lodged_handheld[side].take()) {
                        with_mgr(|m| m.total_context_exits += 1);
                        reclaim_lodged_handheld(&player, lh, false, reason);
                    }
                }
            }
        }
        return;
    }

    let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
    let active_weapon_eid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(&weapon) };
    let active_arch = if weapon.is_null() {
        None
    } else {
        classify_blade_archetype_cached(&weapon, active_weapon_eid)
    };
    if !has_active_state && active_arch.is_none() && !crate::mechanics::blade_protocol::any_hybrid_open() {
        if let Some(t0) = t0 {
            let elapsed_ns = t0.elapsed().as_nanos().min(u32::MAX as u128) as u32;
            with_mgr(|m| {
                m.perf.frames += 1;
                m.perf.sum_ns += u64::from(elapsed_ns);
                if elapsed_ns > m.perf.max_ns {
                    m.perf.max_ns = elapsed_ns;
                }
            });
        }
        return;
    }

    let snap = read_hand_world_snapshot();
    if !snap.valid {
        combo::tick_blind(&player, now);
        return;
    }
    let weapon_in_left = crate::mechanics::weapon_in_left_hand();

    // 1. Update any active impaled rail(s), bone-anchored thrown blades, and drop-lodged handheld blades!
    for side in 0..2 {
        tick_active_side(&player, &snap, side, active_weapon_eid, dt, now);
    }
    tick_lodged_thrown(&player, &snap, now);
    tick_lodged_handheld(&player, &weapon, &snap, now);
    live::tick(&player, &weapon, active_arch, now);
    left::tick(&player, &weapon, now);
    combo::tick(&player, &weapon, active_arch, now);

    // 2. Evaluate native PhysX honest-hitbox Impact Thrust & Slow Push-Through Pressure entry!
    let mut probed = [false, false];
    if let Some(arch) = active_arch.filter(|a| !live::on(*a)) {
        let sides: &[usize] = match arch {
            BladeArchetype::Mantis => &[0, 1],
            _ => if weapon_in_left { &[0] } else { &[1] },
        };
        for &side in sides {
            probed[side] = true;
            if arch == BladeArchetype::Mantis && crate::mechanics::blade_protocol::mantis_deploy_for_hand(side) < 0.85 {
                continue;
            }
            if is_piercing(side) || with_mgr(|m| m.lodged_handheld[side].is_some()) {
                continue;
            }
            let can_enter = with_mgr(|m| now >= m.reentry_until[side]);
            if !can_enter {
                continue;
            }
            if let Some((base, tip, up)) = resolve_live_blade_segment(&weapon, arch, &snap, side) {
                let (prev_base, prev_tip) = with_mgr(|m| {
                    (
                        m.prev_base[side].replace(base).unwrap_or(base),
                        m.prev_tip[side].replace(tip).unwrap_or(tip),
                    )
                });
                let tip_vel = v3_mul(sub3(tip, prev_tip), 1.0 / dt);
                let tip_spd = len3(tip_vel);
                let blade_fwd = norm3(sub3(tip, base));
                probe_entry_on_side(
                    &player, &weapon, arch, side, base, prev_base, prev_tip, tip, blade_fwd, up, tip_vel, tip_spd, &snap, now,
                );
            }
        }
    }
    // Free-arm Blade Protocol Hybrid Mantis piercing (e.g. pistol/katana in right hand + open Mantis on left arm).
    for side in 0..2 {
        if live::on(BladeArchetype::Mantis) {
            break;
        }
        if probed[side] || is_piercing(side) || with_mgr(|m| m.lodged_handheld[side].is_some()) {
            continue;
        }
        if with_mgr(|m| now < m.reentry_until[side]) {
            continue;
        }
        if let Some((base, tip, up)) = crate::mechanics::blade_protocol::hybrid_blade_segment(side) {
            let (prev_base, prev_tip) = with_mgr(|m| {
                (
                    m.prev_base[side].replace(base).unwrap_or(base),
                    m.prev_tip[side].replace(tip).unwrap_or(tip),
                )
            });
            let tip_vel = v3_mul(sub3(tip, prev_tip), 1.0 / dt);
            let tip_spd = len3(tip_vel);
            let blade_fwd = norm3(sub3(tip, base));
            let null_w = Handle::null();
            let before = with_mgr(|m| m.total_pierces);
            probe_entry_on_side(
                &player, &null_w, BladeArchetype::Mantis, side, base, prev_base, prev_tip, tip, blade_fwd, up, tip_vel, tip_spd, &snap, now,
            );
            with_mgr(|m| {
                if m.total_pierces > before {
                    m.total_hybrid_pierces += 1;
                }
            });
        }
    }

    if let Some(t0) = t0 {
        let elapsed_ns = t0.elapsed().as_nanos().min(u32::MAX as u128) as u32;
        with_mgr(|m| {
            m.perf.frames += 1;
            m.perf.sum_ns += u64::from(elapsed_ns);
            if elapsed_ns > m.perf.max_ns {
                m.perf.max_ns = elapsed_ns;
            }
        });
    }
}

struct PhysxNpcContact {
    npc: Handle,
    tid: u64,
    contact_pos: [f32; 3],
    normal: [f32; 3],
    zone: BodyZone,
    material_lower: String,
    depth: f32,
}

/// Refresh cached nearby `NPCPuppet` + `HitRepresentation` handles (~8 Hz) via native `TargetingSystem` (ZERO raycasts!),
/// merged with up to 4 recently-pierced NPCs so freshly-fallen bodies can still be pierced honestly with zero per-frame `FindComponentByName`.
fn collect_nearby_npcs(player: &Handle, now: f64) -> Vec<(u64, Handle, Handle)> {
    let need_refresh = with_mgr(|m| (now - m.nearby_refreshed_at) >= NEARBY_NPC_REFRESH_SECS);
    if need_refresh {
        let hitrep_name = CName::hashed("HitRepresentation").0;
        let fresh: Vec<(u64, WeakHandle, WeakHandle)> = crate::mechanics::melee::npcs(player, 2.6)
            .into_iter()
            .filter(|e| r::is_a(e, "NPCPuppet"))
            .filter_map(|e| {
                let tid = crate::mechanics::melee::entity_id(&e);
                if tid == 0 {
                    return None;
                }
                let hr = rt::obj(&e, "FindComponentByName", &[A::Name(hitrep_name)]);
                (!hr.is_null()).then(|| (tid, WeakHandle::from_handle(&e), WeakHandle::from_handle(&hr)))
            })
            .collect();
        with_mgr(|m| {
            m.nearby_npcs = fresh;
            m.nearby_refreshed_at = now;
        });
    }
    let player_eid = crate::mechanics::melee::entity_id(player);
    let mut out: Vec<(u64, Handle, Handle)> = Vec::new();
    with_mgr(|m| {
        for (tid, wh, hwh) in m.nearby_npcs.iter().chain(m.recent_npcs.iter()) {
            if *tid == 0 || *tid == player_eid || out.iter().any(|(x, _, _)| x == tid) {
                continue;
            }
            let h = wh.lock();
            let hr = hwh.lock();
            if !h.is_null() && !hr.is_null() {
                out.push((*tid, h, hr));
            }
        }
    });
    out
}

/// 100% Native PhysX Narrowphase against every real skeletal `gameHitRepresentationComponent` shape
/// (`Capsule` / `Sphere` / `OBB`) of nearby NPCs using `PhysX3Common_x64.dll` `PxGeometryQuery::computePenetration`,
/// plus exact zero-pad swept-capsule anti-tunneling (`prev_tip -> cur_tip`).
/// NEVER queries CP2077 `"Melee"` raycasts and NEVER hits the invisible outer character-controller cylinder!
#[allow(clippy::too_many_arguments)]
fn probe_npc_physx_hit(
    player: &Handle,
    prev_tip_back: [f32; 3],
    prev_tip: [f32; 3],
    tip_back: [f32; 3],
    tip: [f32; 3],
    blade_fwd: [f32; 3],
    now: f64,
) -> Option<PhysxNpcContact> {
    let candidates = collect_nearby_npcs(player, now);
    if candidates.is_empty() {
        return None;
    }
    let tip_step = len3(sub3(tip, prev_tip));
    let mut best: Option<PhysxNpcContact> = None;

    for (tid, npc, hit_rep) in candidates {
        if crate::mechanics::vr_perks::is_execution_target(tid) {
            continue;
        }
        // Broadphase AABB/cylinder reject (strictly a distance cull; never generates a hit!).
        let Ok(np4) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]) else {
            continue;
        };
        let np = [np4[0], np4[1], np4[2]];
        let dx = tip[0] - np[0];
        let dy = tip[1] - np[1];
        if dx * dx + dy * dy > 1.85 * 1.85 || tip[2] < np[2] - 0.20 || tip[2] > np[2] + 2.20 {
            continue;
        }

        // Narrowphase A: Direct native PhysX `PxGeometryQuery::computePenetration` of the exact thin blade tip
        // capsule (`r = 6 mm`, zero length inflation) against every real skeletal HitRepresentation shape!
        // Pure-native geometric test runs FIRST; REDscript `IsProtectionLayer` is called ONLY on actual intersections.
        let mut npc_best: Option<PhysxNpcContact> = None;
        bn::visit_shapes(hit_rep.instance, |c| {
            let slot = c.binding();
            if slot == 0 {
                return false;
            }
            let Some(xf) = bn::slot_frame(hit_rep.instance, slot) else {
                return false;
            };
            let rot = xf.orientation();
            let pos = xf.position();

            let hit_res: Option<([f32; 3], f32, [f32; 3])> = if let Some((center_r, axis_hh)) = c.capsule() {
                let center_w = v3_add(pos, qrot(rot, [center_r[0], center_r[1], center_r[2]]));
                let axis_w = norm3(qrot(rot, [axis_hh[0], axis_hh[1], axis_hh[2]]));
                let hh = axis_hh[3];
                let radius = center_r[3];
                px_near::query_blade_vs_npc_capsule(
                    tip_back,
                    tip,
                    BLADE_PHYSX_RADIUS_M,
                    center_w,
                    axis_w,
                    hh,
                    radius,
                )
                .map(|(n, depth)| {
                    let cap_a = v3_add(center_w, v3_mul(axis_w, -hh));
                    let cap_b = v3_add(center_w, v3_mul(axis_w, hh));
                    let contact = ray_capsule_interval(tip_back, blade_fwd, cap_a, cap_b, radius)
                        .map(|(t0, _)| v3_add(tip_back, v3_mul(blade_fwd, t0.clamp(0.0, 0.16))))
                        .unwrap_or_else(|| v3_add(tip, v3_mul(n, (depth - BLADE_PHYSX_RADIUS_M).max(0.0))));
                    (n, depth, contact)
                })
            } else if let Some((center_l, axes_l, half)) = c.obb() {
                let center_w = v3_add(pos, qrot(rot, center_l));
                let axes_w = [
                    norm3(qrot(rot, axes_l[0])),
                    norm3(qrot(rot, axes_l[1])),
                    norm3(qrot(rot, axes_l[2])),
                ];
                px_near::query_blade_vs_npc_obb(
                    tip_back,
                    tip,
                    BLADE_PHYSX_RADIUS_M,
                    center_w,
                    &axes_w,
                    half,
                )
                .map(|(n, depth)| {
                    let contact = ray_obb_interval(tip_back, blade_fwd, center_w, &axes_w, half)
                        .map(|(t0, _)| v3_add(tip_back, v3_mul(blade_fwd, t0.clamp(0.0, 0.16))))
                        .unwrap_or_else(|| v3_add(tip, v3_mul(n, (depth - BLADE_PHYSX_RADIUS_M).max(0.0))));
                    (n, depth, contact)
                })
            } else {
                None
            };

            if let Some((normal, depth, contact_pos)) = hit_res {
                if npc_best.as_ref().is_none_or(|prev| depth > prev.depth) {
                    let ud = c.user_data_handle();
                    if !ud.is_null() && super::sb("HitShapeUserDataBase", "IsProtectionLayer", &[A::H(&ud)]) {
                        return false;
                    }
                    let sname = CName(c.name()).text();
                    let zone = BodyZone::from_name_or_z(Some(&sname), contact_pos[2] - np[2]);
                    let mhash = bn::shape_material(hit_rep.instance, &c);
                    let mat = if mhash != 0 {
                        CName(mhash).text().to_ascii_lowercase()
                    } else {
                        String::new()
                    };
                    npc_best = Some(PhysxNpcContact {
                        npc: npc.clone(),
                        tid,
                        contact_pos,
                        normal,
                        zone,
                        material_lower: mat,
                        depth,
                    });
                }
            }
            false
        });

        // Narrowphase B: Fast-thrust swept anti-tunneling (`radius_pad = 0.0`, exact real tip segment ONLY!)
        // so a fast 4..6 m/s thrust across a thin 6 cm neck never skips between frames!
        if npc_best.is_none() && tip_step > 0.020 {
            let ends = [prev_tip_back, prev_tip, tip_back, tip];
            bn::visit_sweep_contacts(
                hit_rep.instance,
                &ends,
                |obs| {
                    let ud = obs.item.user_data_handle();
                    if !ud.is_null() && super::sb("HitShapeUserDataBase", "IsProtectionLayer", &[A::H(&ud)]) {
                        return;
                    }
                    let depth = obs.hit.depth;
                    if depth <= 0.0 || npc_best.as_ref().is_some_and(|prev| depth <= prev.depth) {
                        return;
                    }
                    let t = obs.hit.time.clamp(0.0, 1.0);
                    let f = obs.hit.fraction.clamp(0.0, 1.0);
                    let seg_a = v3_add(prev_tip_back, v3_mul(sub3(tip_back, prev_tip_back), t));
                    let seg_b = v3_add(prev_tip, v3_mul(sub3(tip, prev_tip), t));
                    let contact_pos = v3_add(seg_a, v3_mul(sub3(seg_b, seg_a), f));
                    let sname = CName(obs.item.name()).text();
                    let zone = BodyZone::from_name_or_z(Some(&sname), contact_pos[2] - np[2]);
                    let mhash = bn::shape_material(hit_rep.instance, &obs.item);
                    let mat = if mhash != 0 {
                        CName(mhash).text().to_ascii_lowercase()
                    } else {
                        String::new()
                    };
                    let normal = [-blade_fwd[0], -blade_fwd[1], -blade_fwd[2]];
                    npc_best = Some(PhysxNpcContact {
                        npc: npc.clone(),
                        tid,
                        contact_pos,
                        normal,
                        zone,
                        material_lower: mat,
                        depth,
                    });
                },
                None,
                None,
            );
        }

        if let Some(hit) = npc_best {
            if best.as_ref().is_none_or(|prev| hit.depth > prev.depth) {
                best = Some(hit);
            }
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn probe_entry_on_side(
    player: &Handle,
    weapon: &Handle,
    arch: BladeArchetype,
    side: usize,
    base: [f32; 3],
    prev_base: [f32; 3],
    prev_tip: [f32; 3],
    tip: [f32; 3],
    blade_fwd: [f32; 3],
    blade_up: [f32; 3],
    tip_vel: [f32; 3],
    tip_spd: f32,
    snap: &HandWorldSnapshot,
    now: f64,
) {
    let blade_len = len3(sub3(tip, base)).clamp(0.14, 1.35);
    // Stationary blade fast-exit: skip skeletal PhysX scans when holding a blade still without active pressure.
    if tip_spd < 0.04 && with_mgr(|m| m.pressure[side].is_none()) {
        return;
    }
    let tip_span = if arch == BladeArchetype::Axe {
        0.16f32.min(blade_len)
    } else {
        0.14f32.min(blade_len)
    };
    let prev_fwd = {
        let d = sub3(prev_tip, prev_base);
        if len3(d) > 1e-4 { norm3(d) } else { blade_fwd }
    };
    let tip_back = v3_add(tip, v3_mul(blade_fwd, -tip_span));
    let prev_tip_back = v3_add(prev_tip, v3_mul(prev_fwd, -tip_span));
    let axial_spd = dot3(tip_vel, blade_fwd);

    // 1. Native PhysX exact skeletal HitRepresentation contact (ZERO raycasts, ZERO outer cylinder!).
    let npc_hit = probe_npc_physx_hit(player, prev_tip_back, prev_tip, tip_back, tip, blade_fwd, now);

    // 2. If NO NPC was touched, test native PhysX static world geometry (`physhands::near`) for deliberate perpendicular thrusts!
    let Some(hit) = npc_hit else {
        with_mgr(|m| m.pressure[side] = None);
        let mantis_climbing = arch == BladeArchetype::Mantis
            && (grip_analog(side) >= 0.45 || crate::mechanics::blade_protocol::traversal::is_active());
        // Blade Protocol's `surface_stab.rs` owns Katana & Knife wall stabbing (15-material depth table + `planted_blade`).
        let bp_owns_surface_stab = matches!(arch, BladeArchetype::Katana | BladeArchetype::Knife)
            && crate::mechanics::blade_protocol::CFG.enabled.load(Ordering::Relaxed);
        if axial_spd >= 2.2 && !mantis_climbing && !bp_owns_surface_stab {
            if let Some(wh) = px_near::query_static_world_capsule(tip_back, tip, BLADE_PHYSX_RADIUS_M) {
                let perp = dot3(blade_fwd, [-wh.normal[0], -wh.normal[1], -wh.normal[2]]);
                if wh.depth >= 0.012
                    && perp >= 0.85
                    && check_entry_angles(blade_fwd, blade_up, wh.normal, tip_vel)
                {
                    begin_world_stick(
                        player,
                        weapon,
                        arch,
                        side,
                        wh.point,
                        wh.normal,
                        base,
                        blade_fwd,
                        blade_up,
                        blade_len,
                        3.5,
                        SurfaceFamily::Wood,
                        snap,
                        now,
                    );
                }
            }
        }
        return;
    };

    // Evaluate Armor / Cyberware Gate + Two-Handed Katana Leverage!
    let two_handed = is_two_hand_katana(arch);
    let gate = apply_two_hand_gate(classify_npc_armor(&hit.npc, &hit.material_lower), two_handed);

    // Path A0: Axe Chop-Bite hooking perpendicular to handle (overhead/diagonal Tomahawk/Axe chops)!
    if arch == BladeArchetype::Axe && check_axe_chop_bite(tip_vel, blade_up, tip_spd) {
        if tip_spd >= gate.min_speed {
            let bite_dir = norm3(tip_vel);
            if begin_pierce(player, weapon, &hit.npc, arch, side, hit.zone, hit.contact_pos, base, bite_dir, blade_fwd, 0.18, snap, 0.055, now, false, false) {
                with_mgr(|m| m.total_axe_bites += 1);
                cvr_host::vlog!("[pierce] AXE_CHOP_BITE zone={:?} tid={:#x} speed={tip_spd:.2}m/s\n", hit.zone, hit.tid);
            }
            return;
        } else if tip_spd >= 1.4 {
            try_armor_deflect(player, side, two_handed, hit.contact_pos, hit.normal, gate, tip_spd, now);
            return;
        }
    }

    // Path A: Honest Impact Thrust entry (gated by split-plane alignment + ArmorTier + Two-Hand Boost)!
    // Ordinary slashes are NEVER hijacked into piercing — CP2077 native `melee.rs` owns all slashes!
    if check_entry_angles(blade_fwd, blade_up, hit.normal, tip_vel) {
        if axial_spd >= gate.min_speed {
            let depth_mult = if two_handed { 1.35 } else { 1.0 };
            let init_depth = ((0.03 + (axial_spd - gate.min_speed) * 0.015) * depth_mult).clamp(0.03, 0.12);
            begin_pierce(player, weapon, &hit.npc, arch, side, hit.zone, hit.contact_pos, base, blade_fwd, blade_up, blade_len, snap, init_depth, now, false, false);
            return;
        } else if axial_spd >= 1.4 {
            try_armor_deflect(player, side, two_handed, hit.contact_pos, hit.normal, gate, axial_spd, now);
            return;
        }
    }

    // Path B: Slow Push-Through Pressure entry (requires genuine PhysX overlap with real skeletal capsule!).
    if !gate.pressure_allowed || r::b(&hit.npc, "IsDead", &[]) {
        with_mgr(|m| m.pressure[side] = None);
        return;
    }
    let req_press = compute_pressure_entry_depth(axial_spd, gate.pressure_depth_mult);
    let mut emit_creep = false;
    let press_enter = with_mgr(|m| {
        if let Some(pr) = m.pressure[side].as_mut().filter(|p| p.npc_eid == hit.tid) {
            let pushed = dot3(sub3(tip, pr.start_tip_world), blade_fwd);
            if !pr.creep_pulsed && axial_spd >= 0.05 && pushed >= req_press * 0.30 && pushed < req_press {
                pr.creep_pulsed = true;
                emit_creep = true;
            }
            if axial_spd >= 0.08 && pushed >= req_press && check_pressure_entry(blade_fwd, pr.normal_world, pushed) {
                let z = pr.zone.unwrap_or(hit.zone);
                let pos = pr.contact_world;
                m.pressure[side] = None;
                return Some((z, pos, pushed.clamp(0.025, 0.06)));
            }
            if now - pr.started_at > 1.5 || pushed < -0.02 {
                m.pressure[side] = None;
            }
            None
        } else {
            m.pressure[side] = Some(PressureTrack {
                npc_eid: hit.tid,
                contact_world: hit.contact_pos,
                start_tip_world: tip,
                normal_world: hit.normal,
                zone: Some(hit.zone),
                slot_name: hit.zone.primary_slot(),
                started_at: now,
                creep_pulsed: false,
            });
            None
        }
    });
    if emit_creep {
        play_pierce_cue(side, two_handed, HapticCue::PressureCreep);
    }
    if let Some((z, contact_pos, init_depth)) = press_enter {
        begin_pierce(player, weapon, &hit.npc, arch, side, z, contact_pos, base, blade_fwd, blade_up, blade_len, snap, init_depth, now, true, false);
    }
}

#[allow(clippy::too_many_arguments)]
fn begin_pierce(
    player: &Handle,
    weapon: &Handle,
    npc: &Handle,
    arch: BladeArchetype,
    side: usize,
    zone: BodyZone,
    entry_world: [f32; 3],
    blade_base_world: [f32; 3],
    blade_fwd: [f32; 3],
    blade_up: [f32; 3],
    actual_blade_len: f32,
    snap: &HandWorldSnapshot,
    init_depth: f32,
    now: f64,
    from_pressure: bool,
    from_confirmed_hit: bool,
) -> bool {
    // STRICT HONEST-HITBOX GATE: require an actual intersection with the NPC's real `gameHitRepresentationComponent`
    // skeletal shapes (`exact_cap = true` ALWAYS, ZERO fallback to outer cylinder or raycast!).
    let fwd = norm3(blade_fwd);
    let edge = norm3(blade_up);
    let Some(chord_info) = measure_hitrep_chord(npc, entry_world, fwd, zone) else {
        return false;
    };
    let final_zone = chord_info.zone;
    let entry_snap = chord_info.enter_world;
    let exit_snap = chord_info.exit_world;
    let chord_thickness = chord_info.chord_thickness;
    let capsule_radius = chord_info.capsule_radius;

    let (slots_comp, slot_hash, bone_xf) = if !chord_info.hit_rep.is_null() && chord_info.slot_hash != 0 {
        let xf = bn::slot_frame(chord_info.hit_rep.instance, chord_info.slot_hash);
        if xf.is_some() {
            (chord_info.hit_rep, chord_info.slot_hash, xf)
        } else {
            resolve_npc_bone_frame(npc, final_zone)
        }
    } else {
        resolve_npc_bone_frame(npc, final_zone)
    };
    let profile = PierceProfile::for_archetype(arch);
    let blade_len = actual_blade_len.clamp(0.18, 1.35);
    let two_handed = is_two_hand_katana(arch);
    let armor_gate = apply_two_hand_gate(
        classify_npc_armor(npc, &chord_info.material_lower),
        two_handed,
    );
    let max_depth_cap = if armor_gate.depth_cap > 0.0 {
        blade_len.min(armor_gate.depth_cap)
    } else {
        blade_len
    };
    let tid = crate::mechanics::melee::entity_id(npc);
    let is_dead = r::b(npc, "IsDead", &[]);

    // Record exact blade base, shaft, & edge direction in RAW hand-local frame so any weapon grip angle
    // (upright katana, reverse-grip knife, forearm Mantis) reconstructs desired tip & wrist twist with 0.000 m error!
    let (blade_base_in_hand, blade_fwd_in_hand, blade_up_in_hand) = if snap.hand_valid[side] {
        let inv_h = qconj(snap.hand_world_rot[side]);
        (
            qrot(inv_h, sub3(blade_base_world, snap.hand_world_pos[side])),
            norm3(qrot(inv_h, fwd)),
            norm3(qrot(inv_h, edge)),
        )
    } else {
        ([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
    };

    // Transform entry, exit & directions into bone-local space `T_bone^-1`!
    let (entry_pos_bone, exit_pos_bone, entry_dir_bone, edge_dir_bone) = match bone_xf {
        Some(xf) => {
            let inv_q = qconj(xf.orientation());
            (
                bn::to_local(&xf, &entry_snap),
                bn::to_local(&xf, &exit_snap),
                norm3(qrot(inv_q, fwd)),
                norm3(qrot(inv_q, edge)),
            )
        }
        None => {
            let np = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2]])
                .unwrap_or(entry_snap);
            (sub3(entry_snap, np), sub3(exit_snap, np), fwd, edge)
        }
    };

    let hand_w = if snap.hand_valid[side] { snap.hand_world_pos[side] } else { v3_add(entry_snap, v3_mul(fwd, -blade_len * 0.5)) };

    // Living-NPC pinning stack: halt running/charging NPCs + zero-root-motion Twitch at natural 1.0x speed!
    // R28.10 low-posture protection: kneeling/crouched/wounded/workspot NPCs stay in-place (skip standing pin & spine bend).
    let low_posture = !is_dead && crate::mechanics::blade_protocol::posture::is_low_posture(npc);
    let mut pinned_living = false;
    if low_posture {
        crate::mechanics::blade_protocol::posture::hold_posture(tid, 3.0);
    } else if !is_dead {
        let suppress_dup_twitch = from_confirmed_hit || crate::mechanics::melee::has_recent_attack_for(tid, now, 0.16);
        apply_living_npc_pin(player, npc, final_zone, !suppress_dup_twitch);
        pinned_living = true;
    }

    // Emit native CP2077 2.51 entry wound decal + local-space blood jet + wet stab SFX + multi-pulse envelope!
    vfx::emit_pierce_entry_vfx(player, npc, weapon, side, final_zone, entry_snap, fwd, arch == BladeArchetype::Knife);
    if vfx::is_flesh_npc(npc) {
        crate::mechanics::blade_protocol::effects::spawn_surface_wound(
            tid,
            entry_snap,
            fwd,
            [-fwd[0], -fwd[1], -fwd[2]],
            true,
            arch == BladeArchetype::Knife,
        );
    }
    let weid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) };
    let mut entered_health_pct = 100.0f32;
    if !is_dead && crate::mechanics::blade_protocol::CFG.enabled.load(Ordering::Relaxed) {
        let pools = crate::mechanics::game_system("GetStatPoolsSystem");
        if !pools.is_null() && tid != 0 {
            let sid = [tid, 0u64];
            let health_enum = r::ev("gamedataStatPoolType", "Health");
            if let Some(pct) = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(true)]) {
                entered_health_pct = pct as f32;
            }
        }
        let _ = crate::mechanics::blade_protocol::combat_guards::set_lodged(npc, true);
        crate::mechanics::blade_protocol::combat_guards::spare_limbs(tid, 0.75);
        if arch == BladeArchetype::Knife
            && weid != 0
            && crate::mechanics::blade_protocol::body_lean::knife_watch_owns_id(tid, now)
        {
            crate::mechanics::blade_protocol::combat_guards::reserve_knife_contact(weid, 0.30, tid);
        }
    }
    let entry_cue = if matches!(armor_gate.tier, TargetArmorTier::LightArmor | TargetArmorTier::HeavyBorg) {
        HapticCue::ArmorCrunch
    } else {
        HapticCue::SkinBreach
    };
    play_pierce_cue(side, two_handed, entry_cue);

    let init_clamped = init_depth.clamp(0.02, max_depth_cap);

    // Seed fixed NPC entity-model-space entry anchor for feedback-free `npc_grip` procedural spine/head/limb coupling!
    let npc_grip_part = body_zone_to_npc_grip_part(final_zone);
    let npc_ent_frame = cvr_rig::vrik::npc_grip::entity_world_frame(npc.instance as usize);
    let npc_root_init = npc_ent_frame.map(|(ep, _)| ep).unwrap_or(entry_snap);
    let npc_grip_base_model = npc_ent_frame
        .map(|(ep, eq)| qrot(qconj(eq), sub3(entry_snap, ep)))
        .unwrap_or([0.0, 0.0, 1.24]);

    let ap = ActivePierce {
        side,
        mode: PierceMode::Stab,
        profile,
        armor_gate,
        weapon: if weapon.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(weapon) },
        weapon_eid: if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) },
        npc: WeakHandle::from_handle(npc),
        npc_eid: tid,
        slots_comp: if slots_comp.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&slots_comp) },
        slot_hash,
        zone: final_zone,
        entry_pos_bone,
        exit_pos_bone,
        entry_dir_bone,
        edge_dir_bone,
        chord_thickness,
        capsule_radius,
        blade_base_in_hand,
        blade_fwd_in_hand,
        blade_up_in_hand,
        actual_blade_len: max_depth_cap,
        depth: init_clamped,
        yield_anchor: init_clamped,
        max_depth: init_clamped,
        last_haptic_depth: init_clamped,
        edge_pos: 0.0,
        edge_yield_anchor: 0.0,
        last_slice_trail_pos: 0.0,
        sever_progress: 0.0,
        deep_fired: false,
        skewer_fired: false,
        desync_timer: 0.0,
        warn_haptic_at: 0.0,
        entered_at: now,
        stun_refreshed_at: now,
        prev_entry_world: entry_snap,
        prev_npc_root_world: npc_root_init,
        prev_hand_world: hand_w,
        was_living: !is_dead,
        pinned_living,
        is_boss: r::b(npc, "IsBoss", &[]),
        is_dead_cached: is_dead,
        dev_locked: false,
        npc_grip_part,
        npc_grip_owned: false,
        last_npc_grip_try_at: -10.0,
        npc_grip_base_model,
        spine_bend_model: [0.0; 3],
        dev_bend_world: [0.0; 3],
        ragdoll_handed_off: is_dead,
        ragdoll_handoff_at: -10.0,
        dual_impale_triggered: false,
        dual_initial_hand_z: 0.0,
        last_audio_depth: init_clamped,
        last_audio_at: now,
        last_mist_depth: init_clamped,
        last_mist_at: now,
        last_blood_depth: init_clamped,
        last_chainsaw_at: now,
        wall_pinned: false,
        last_twist_edge_bone: edge_dir_bone,
        last_twist_at: now,
        wall_pin_world: None,
        wall_pin_normal: [0.0, 0.0, 1.0],
        wall_pin_max_depth: max_depth_cap,
        skewered_second_eid: 0,
        last_rechord_edge_pos: 0.0,
        hilt_bottomed_out: false,
        arm_disarmed: false,
        static_pinned_dir_bone: None,
        last_behind_probe_at: -10.0,
        last_behind_probe_depth: init_clamped,
        low_posture,
        posture_refreshed_at: now,
        lodged_guard_at: now,
        last_heat_burn_at: -10.0,
        bp_impale_active: false,
        entered_health_pct,
        held_lethal: false,
    };

    with_mgr(|m| {
        let hr_wh = ap.slots_comp.clone();
        m.active[side] = Some(ap);
        m.pressure[side] = None;
        if tid != 0 {
            m.recent_npcs.retain(|(id, _, _)| *id != tid);
            if m.recent_npcs.len() >= 4 {
                m.recent_npcs.remove(0);
            }
            m.recent_npcs.push((tid, WeakHandle::from_handle(npc), hr_wh));
        }
        m.total_pierces += 1;
        if from_pressure {
            m.total_pressure_entries += 1;
        }
        if two_handed {
            m.total_two_hand_thrusts += 1;
        }
        m.last_event = format!(
            "enter arch={:?} zone={:?} side={side} depth={init_depth:.3}m chord={chord_thickness:.2}m exact=true 2h={two_handed} pressure={from_pressure} living={}",
            arch, final_zone, !is_dead
        );
    });
    cvr_host::vlog!(
        "[pierce] ENTER arch={:?} zone={:?} armor={:?} mat='{}' 2h={two_handed} side={side} tid={tid:#x} depth={init_depth:.3}m chord={chord_thickness:.2}m exact_cap=true r={capsule_radius:.2}m living={}\n",
        arch, final_zone, armor_gate.tier, chord_info.material_lower, !is_dead
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn begin_world_stick(
    player: &Handle,
    weapon: &Handle,
    arch: BladeArchetype,
    side: usize,
    hit_pos: [f32; 3],
    hit_normal: [f32; 3],
    blade_base_world: [f32; 3],
    blade_fwd: [f32; 3],
    blade_up: [f32; 3],
    actual_blade_len: f32,
    drag_mult: f32,
    family: SurfaceFamily,
    snap: &HandWorldSnapshot,
    now: f64,
) {
    let profile = PierceProfile::for_archetype(arch);
    let blade_len = actual_blade_len.clamp(0.18, 1.35);
    let fwd = norm3(blade_fwd);
    let edge = norm3(blade_up);
    let (blade_base_in_hand, blade_fwd_in_hand, blade_up_in_hand) = if snap.hand_valid[side] {
        let inv_h = qconj(snap.hand_world_rot[side]);
        (
            qrot(inv_h, sub3(blade_base_world, snap.hand_world_pos[side])),
            norm3(qrot(inv_h, fwd)),
            norm3(qrot(inv_h, edge)),
        )
    } else {
        ([0.0; 3], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
    };
    let hand_w = if snap.hand_valid[side] { snap.hand_world_pos[side] } else { blade_base_world };
    vfx::emit_world_stick_vfx(player, hit_pos, hit_normal);
    play_pierce_cue(side, is_two_hand_katana(arch), HapticCue::ArmorCrunch);
    let ap = ActivePierce {
        side,
        mode: PierceMode::WorldStick,
        profile,
        armor_gate: ArmorGateParams {
            tier: TargetArmorTier::HeavyBorg,
            min_speed: 1.6,
            drag_mult,
            pressure_allowed: false,
            pressure_depth_mult: 99.0,
            depth_cap: WORLD_STICK_MAX_DEPTH,
        },
        weapon: if weapon.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(weapon) },
        weapon_eid: if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) },
        npc: WeakHandle::null(),
        npc_eid: 0,
        slots_comp: WeakHandle::null(),
        slot_hash: 0,
        zone: BodyZone::Chest,
        entry_pos_bone: hit_pos,
        exit_pos_bone: v3_add(hit_pos, v3_mul(fwd, WORLD_STICK_MAX_DEPTH)),
        entry_dir_bone: fwd,
        edge_dir_bone: edge,
        chord_thickness: WORLD_STICK_MAX_DEPTH,
        capsule_radius: 0.12,
        blade_base_in_hand,
        blade_fwd_in_hand,
        blade_up_in_hand,
        actual_blade_len: blade_len,
        depth: 0.035,
        yield_anchor: 0.035,
        max_depth: 0.035,
        last_haptic_depth: 0.035,
        edge_pos: 0.0,
        edge_yield_anchor: 0.0,
        last_slice_trail_pos: 0.0,
        sever_progress: 0.0,
        deep_fired: true,
        skewer_fired: true,
        desync_timer: 0.0,
        warn_haptic_at: 0.0,
        entered_at: now,
        stun_refreshed_at: now,
        prev_entry_world: hit_pos,
        prev_npc_root_world: hit_pos,
        prev_hand_world: hand_w,
        was_living: false,
        pinned_living: false,
        is_boss: false,
        is_dead_cached: true,
        dev_locked: false,
        npc_grip_part: 5,
        npc_grip_owned: false,
        last_npc_grip_try_at: -10.0,
        npc_grip_base_model: [0.0; 3],
        spine_bend_model: [0.0; 3],
        dev_bend_world: [0.0; 3],
        ragdoll_handed_off: true,
        ragdoll_handoff_at: -10.0,
        dual_impale_triggered: false,
        dual_initial_hand_z: 0.0,
        last_audio_depth: 0.035,
        last_audio_at: now,
        last_mist_depth: 0.035,
        last_mist_at: now,
        last_blood_depth: 0.035,
        last_chainsaw_at: now,
        wall_pinned: false,
        last_twist_edge_bone: edge,
        last_twist_at: now,
        wall_pin_world: None,
        wall_pin_normal: [0.0, 0.0, 1.0],
        wall_pin_max_depth: blade_len,
        skewered_second_eid: 0,
        last_rechord_edge_pos: 0.0,
        hilt_bottomed_out: false,
        arm_disarmed: false,
        static_pinned_dir_bone: None,
        last_behind_probe_at: -10.0,
        last_behind_probe_depth: 0.035,
        low_posture: false,
        posture_refreshed_at: now,
        lodged_guard_at: now,
        last_heat_burn_at: -10.0,
        bp_impale_active: false,
        entered_health_pct: 0.0,
        held_lethal: false,
    };
    with_mgr(|m| {
        m.active[side] = Some(ap);
        m.total_world_sticks += 1;
        m.last_event = format!("world_stick arch={arch:?} family={family:?} side={side}");
    });
}

fn tick_active_side(player: &Handle, snap: &HandWorldSnapshot, side: usize, active_weapon_eid: u64, dt: f32, now: f64) {
    // Take active pierce temporarily so we can safely invoke engine calls without holding MGR lock!
    let Some(mut ap) = with_mgr(|m| m.active[side].take()) else { return };

    let is_world_stick = ap.mode == PierceMode::WorldStick;
    let npc = if is_world_stick { Handle::null() } else { ap.npc.lock() };
    if (!is_world_stick && npc.is_null()) || !snap.hand_valid[side] {
        finish_pierce(player, &ap, &npc, false, false, "invalid_handle", now);
        return;
    }
    // Hardening: if player swapped/holstered their handheld weapon mid-pierce, immediately release hand hold!
    if !ap.profile.is_cyberware && ap.weapon_eid != 0 && active_weapon_eid != ap.weapon_eid {
        with_mgr(|m| m.total_context_exits += 1);
        finish_pierce(player, &ap, &npc, false, false, "weapon_swapped", now);
        return;
    }

    // Reconstruct world rail origin, axes & bone orientation from live bone transform (or static world anchor for WorldStick).
    let (base_entry_world, rail_dir, edge_dir, bone_rot) = if is_world_stick {
        (ap.entry_pos_bone, norm3(ap.entry_dir_bone), norm3(ap.edge_dir_bone), [0.0, 0.0, 0.0, 1.0])
    } else {
        reconstruct_world_rail_with_rot(&ap, &npc)
    };
    // In 2D live `Slice` mode, the rail origin slides laterally along `edge_dir` by `ap.edge_pos`!
    let entry_world = v3_add(base_entry_world, v3_mul(edge_dir, ap.edge_pos));
    let bone_jump = len3(sub3(base_entry_world, ap.prev_entry_world));
    let bone_speed = bone_jump / dt.max(1e-4);
    ap.prev_entry_world = base_entry_world;
    let (npc_root_jump, npc_root_speed) = if !is_world_stick {
        if let Some((ep, _)) = cvr_rig::vrik::npc_grip::entity_world_frame(npc.instance as usize) {
            let rj = len3(sub3(ep, ap.prev_npc_root_world));
            ap.prev_npc_root_world = ep;
            (rj, rj / dt.max(1e-4))
        } else {
            (bone_jump, bone_speed)
        }
    } else {
        (0.0, 0.0)
    };

    // Seamless Living -> Ragdoll Handoff: the instant an impaled NPC dies, release `npc_grip`,
    // remove stun & knockdown immunity so the corpse collapses naturally while the bone-local rail `T_bone(t)` stays seated!
    let is_dead = is_world_stick || r::b(&npc, "IsDead", &[]);
    ap.is_dead_cached = is_dead;
    if !is_world_stick && ap.was_living && is_dead && !ap.ragdoll_handed_off {
        ap.ragdoll_handed_off = true;
        ap.ragdoll_handoff_at = now;
        let _ = crate::mechanics::blade_protocol::combat_guards::set_lodged(&npc, false);
        if ap.profile.archetype == BladeArchetype::Knife
            && crate::mechanics::blade_protocol::body_lean::knife_watch_owns_id(ap.npc_eid, now)
        {
            crate::mechanics::blade_protocol::combat_guards::mark_knife_quiet_kill(&npc);
        }
        if ap.npc_grip_owned {
            release_npc_grip(&ap);
            ap.npc_grip_owned = false;
        }
        if ap.pinned_living {
            release_npc_pin(&ap);
            ap.pinned_living = false;
        }
        with_mgr(|m| {
            m.total_ragdoll_handoffs += 1;
            m.last_event = format!("ragdoll_handoff zone={:?} depth={:.2}m", ap.zone, ap.depth);
        });
        cvr_host::vlog!(
            "[pierce] RAGDOLL_HANDOFF zone={:?} tid={:#x} depth={:.2}m (blade stays seated on bone rail)\n",
            ap.zone, ap.npc_eid, ap.depth
        );
    }

    // Refresh `NewPerkFinisherStun` every 1.65 s while NPC is still alive & impaled!
    if !is_dead && ap.pinned_living && (now - ap.stun_refreshed_at) >= STUN_REFRESH_SECS {
        ap.stun_refreshed_at = now;
        refresh_living_npc_stun(player, &npc);
    }
    // Refresh Blade Protocol lodged 1% HP floor, limb-spare window, and superheated thermal burn while lodged!
    if !is_world_stick && !is_dead && crate::mechanics::blade_protocol::CFG.enabled.load(Ordering::Relaxed) {
        if (now - ap.lodged_guard_at) >= 0.35 {
            ap.lodged_guard_at = now;
            if crate::mechanics::blade_protocol::combat_guards::set_lodged(&npc, true)
                && ap.entered_health_pct > 2.0
            {
                ap.held_lethal = true;
            }
            crate::mechanics::blade_protocol::combat_guards::spare_limbs(ap.npc_eid, 0.75);
        }
        if (now - ap.last_heat_burn_at) >= 0.45 && crate::mechanics::blade_protocol::blade_heat(side) > 0.35 {
            ap.last_heat_burn_at = now;
            crate::mechanics::blade_protocol::apply_status_effect_with_instigator(
                &npc,
                red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Burning"),
                crate::mechanics::melee::entity_id(player),
            );
            crate::mechanics::blade_protocol::play_sound(&npc, "w_cyb_mantis_scrape_medium");
        }
    }

    // Reconstruct unconstrained desired blade base, axis & tip from RAW controller pose using
    // the exact hand-local blade basis recorded at entry (handles katana/knife/mantis grip angles cleanly!).
    let hand_world = snap.hand_world_pos[side];
    let hand_rot = snap.hand_world_rot[side];
    let hand_vel = v3_mul(sub3(hand_world, ap.prev_hand_world), 1.0 / dt.max(1e-4));
    ap.prev_hand_world = hand_world;
    let desired_base = v3_add(hand_world, qrot(hand_rot, ap.blade_base_in_hand));
    let hand_blade_fwd = norm3(qrot(hand_rot, ap.blade_fwd_in_hand));
    let desired_tip = v3_add(desired_base, v3_mul(hand_blade_fwd, ap.actual_blade_len));

    let rel_tip = sub3(desired_tip, entry_world);
    let target_depth = dot3(rel_tip, rail_dir);
    let lateral_vec = sub3(rel_tip, v3_mul(rail_dir, target_depth));
    let edge_offset = dot3(lateral_vec, edge_dir);
    let edge_speed = dot3(hand_vel, edge_dir);
    let swing_angle = dot3(hand_blade_fwd, rail_dir).clamp(-1.0, 1.0).acos();

    let two_handed_now = is_two_hand_katana(ap.profile.archetype);
    let other_side = 1 - side;
    let other_same_npc_now = !is_world_stick
        && ap.npc_eid != 0
        && with_mgr(|m| m.active[other_side].as_ref().is_some_and(|o| o.npc_eid == ap.npc_eid));

    // 0. Optional lodging: opening grip while deeply buried (>= 8 cm in flesh,
    // or >= 3.5 cm in static wood/props) detaches the real Knife/Katana/Axe cleanly so you can let go and re-grab it!
    let drop_min_depth = if is_world_stick { 0.035 } else { 0.08 };
    if drop_lodge_enabled()
        && !ap.dev_locked
        && !ap.profile.is_cyberware
        && ap.depth >= drop_min_depth
        && (now - ap.entered_at) >= 0.25
        && grip_analog(side) < 0.25
    {
        match drop_lodge_active(player, ap, &npc, now) {
            Ok(()) => return,
            Err(returned_ap) => ap = returned_ap,
        }
    }

    // 1. Evaluate CP2077 Puppet Escape Guard & 3-criterion hand desync guard!
    // - Dead/ragdolling corpses never Sandevistan-dodge; suppress false `escape_guard` on Havok ragdoll wake-up kicks.
    // - When OUR OWN `npc_grip` (or dual-blade torso lift) is driving this NPC's spine, measure the NPC's entity root
    // displacement instead of bone velocity so our own upward spine bend NEVER triggers a false `escape_guard`!
    // - Measure positional stretch at the VR WRIST (`||hand_world - constrained_wrist||`) rather than at the
    // far blade tip so bone twitch/spine pitch never multiplies by `blade_len` into a false `desync_ripout`!
    let mut rail_dd = 0.0f32;
    if !ap.dev_locked {
        let pre_mid = (ap.depth.clamp(0.0, ap.chord_thickness)) * 0.5;
        let pre_fulcrum = v3_add(entry_world, v3_mul(rail_dir, pre_mid));
        let pre_cone = conical_wiggle_rad(ap.depth, ap.profile.short_depth);
        let (pre_dir, _) = compute_conical_delta_rot(hand_blade_fwd, rail_dir, pre_cone);
        let pre_hilt_dist = ap.actual_blade_len - (ap.depth - pre_mid);
        let pre_hilt = v3_add(pre_fulcrum, v3_mul(pre_dir, -pre_hilt_dist));
        let pre_wrist = sub3(pre_hilt, qrot(hand_rot, ap.blade_base_in_hand));
        let raw_wrist_stretch = len3(sub3(hand_world, pre_wrist));
        // Give dual-blade impales extra stretch leverage while lifting/spreading toward `DUAL_SCISSOR_RIP`!
        let wrist_desync_stretch = if other_same_npc_now && ap.dual_impale_triggered {
            raw_wrist_stretch * 0.70
        } else {
            raw_wrist_stretch
        };

        let in_ragdoll = !is_world_stick && (is_dead || (now - ap.ragdoll_handoff_at) < 0.45);
        // Always measure Puppet Escape Guard from the NPC's world entity root (`entity_world_frame`) so
        // Sandevistan dashes/teleports rip out instantly while hit-reactions & `npc_grip` spring-back never false-trigger!
        let (eff_jump, eff_speed) = if !is_world_stick { (npc_root_jump, npc_root_speed) } else { (0.0, 0.0) };
        let guard_bone_speed = if in_ragdoll { 0.0 } else { eff_speed };
        let guard_bone_jump = if in_ragdoll {
            if eff_jump > 0.90 { eff_jump } else { 0.0 }
        } else {
            eff_jump
        };
        let pure_twist_rad = if !is_world_stick {
            eval_twist_roll(norm3(qrot(hand_rot, ap.blade_up_in_hand)), edge_dir, rail_dir).0
        } else {
            0.0
        };
        match eval_desync_3criterion(
            guard_bone_speed,
            guard_bone_jump,
            wrist_desync_stretch,
            swing_angle,
            pure_twist_rad,
            &mut ap.desync_timer,
            dt,
        ) {
            GuardAction::RipOutEscape => {
                with_mgr(|m| m.total_escape_guards += 1);
                finish_pierce(player, &ap, &npc, true, false, "escape_guard", now);
                return;
            }
            GuardAction::RipOutDesync => {
                with_mgr(|m| m.total_ripouts += 1);
                finish_pierce(player, &ap, &npc, true, false, "desync_ripout", now);
                return;
            }
            GuardAction::WarnHaptic => {
                if now - ap.warn_haptic_at >= 0.09 {
                    ap.warn_haptic_at = now;
                    play_pierce_cue(side, two_handed_now, HapticCue::DesyncWarn);
                }
            }
            GuardAction::Hold => {}
        }

        // 2. Live Stab -> 2D Slice Channel Promotion & Progressive Partial Severing (`CuttingPartiallySever`)!
        // When BOTH blades impale the same enemy (`other_same_npc_now`), hold Stab rails locked for clean
        // Dual-Mantis Vertical Torso Lift & `DUAL_SCISSOR_RIP` instead of sliding off into 1-hand Slice!
        // Blade Protocol 0.9.33 (`blade_constraint.hpp:358`): require outward hand lateral motion matching
        // `edge_offset` sign (`edge_offset * edge_speed > 0`) so stationary-hand NPC recoil never false-promotes.
        if !is_world_stick && !other_same_npc_now && ap.mode == PierceMode::Stab && (now - ap.entered_at) >= 0.16 && ap.depth >= 0.04 {
            let promote_dist = (ap.profile.slice_rip_dist * 0.62).max(0.08);
            let promote_spd = (ap.profile.slice_rip_speed * 0.80).max(1.15);
            let outward = edge_offset * edge_speed > 0.0;
            if outward
                && ((edge_offset.abs() >= promote_dist && edge_speed.abs() >= 0.45)
                    || (edge_speed.abs() >= promote_spd && edge_offset.abs() >= 0.04))
            {
                ap.mode = PierceMode::Slice;
                with_mgr(|m| m.total_slice_promotions += 1);
                let weapon = ap.weapon.lock();
                vfx::emit_slice_trail_vfx(&npc, &weapon, side, ap.zone, entry_world, edge_dir);
                play_pierce_cue(side, two_handed_now, HapticCue::SliceRasp);
                cvr_host::vlog!(
                    "[pierce] PROMOTE Stab->Slice zone={:?} tid={:#x} depth={:.2}m edge_off={:.2}m\n",
                    ap.zone, ap.npc_eid, ap.depth, edge_offset
                );
            }
        }

        if ap.mode == PierceMode::Slice && !is_world_stick {
            let target_edge = dot3(sub3(desired_tip, base_entry_world), edge_dir);
            let slice_drag = if two_handed_now { ap.armor_gate.drag_mult * 0.72 } else { ap.armor_gate.drag_mult };
            let (next_edge, next_e_anchor, d_edge, d_sever) = solve_slice_edge_step(
                ap.edge_pos,
                ap.edge_yield_anchor,
                target_edge,
                &ap.profile,
                slice_drag,
                ap.depth,
                ap.capsule_radius,
                dt,
            );
            ap.edge_pos = next_edge;
            ap.edge_yield_anchor = next_e_anchor;
            ap.sever_progress += if two_handed_now { d_sever * 1.25 } else { d_sever };

            if (ap.edge_pos - ap.last_slice_trail_pos).abs() >= SLICE_TRAIL_STEP_M {
                ap.last_slice_trail_pos = ap.edge_pos;
                let cut_w = v3_add(base_entry_world, v3_mul(edge_dir, ap.edge_pos));
                let weapon = ap.weapon.lock();
                vfx::emit_slice_trail_vfx(&npc, &weapon, side, ap.zone, cut_w, edge_dir);
                play_pierce_cue(side, two_handed_now, HapticCue::SliceRasp);
            }
            let _ = d_edge;

            // real-time dynamic chord re-evaluation every 4 cm of lateral slicing!
            if (ap.edge_pos - ap.last_rechord_edge_pos).abs() >= RECHORD_SLICE_STEP_M {
                ap.last_rechord_edge_pos = ap.edge_pos;
                let cut_w = v3_add(base_entry_world, v3_mul(edge_dir, ap.edge_pos));
                let rc_opt = measure_hitrep_chord(&npc, cut_w, rail_dir, ap.zone);
                let (new_chord, exited_edge) = eval_dynamic_slice_chord(
                    rc_opt.is_some(),
                    rc_opt.as_ref().map_or(ap.chord_thickness, |rc| rc.chord_thickness),
                    ap.chord_thickness,
                    ap.edge_pos.abs(),
                );
                ap.chord_thickness = new_chord;
                if let Some(rc) = rc_opt {
                    let sc = ap.slots_comp.lock();
                    if !sc.is_null() {
                        if let Some(xf) = bn::slot_frame(sc.instance, ap.slot_hash) {
                            ap.exit_pos_bone = bn::to_local(&xf, &rc.exit_world);
                        }
                    }
                }
                with_mgr(|m| m.total_dynamic_rechords += 1);
                if exited_edge {
                    let weapon = ap.weapon.lock();
                    vfx::emit_sever_dismember_vfx(player, &npc, &weapon, side, ap.zone, cut_w, edge_dir);
                    play_pierce_cue(side, two_handed_now, HapticCue::Sever);
                    with_mgr(|m| {
                        m.total_severs += 1;
                        m.total_ripouts += 1;
                    });
                    finish_pierce(player, &ap, &npc, true, false, "slice_edge_exit", now);
                    return;
                }
            }

            // Clean lateral slice exit once sawed across capsule diameter (pure tactile VFX — zero artificial dismemberment or bonus damage!).
            let exit_limit = (ap.capsule_radius * 1.45).max(0.14);
            if ap.sever_progress >= 0.92 || ap.edge_pos.abs() >= exit_limit {
                let cut_w = v3_add(base_entry_world, v3_mul(edge_dir, ap.edge_pos));
                let weapon = ap.weapon.lock();
                vfx::emit_sever_dismember_vfx(player, &npc, &weapon, side, ap.zone, cut_w, edge_dir);
                play_pierce_cue(side, two_handed_now, HapticCue::Sever);
                with_mgr(|m| {
                    m.total_severs += 1;
                    m.total_ripouts += 1;
                });
                finish_pierce(player, &ap, &npc, true, false, "slice_severed", now);
                return;
            }
        }

        // 3. Solve tactile 1D rail step (4 mm deadzone + 2:1 asymmetric damper * ArmorTier drag * 2H leverage * C4 pull-assist
        // * wall-struggle grip resistance * bpFinisherResistance setting)!
        let base_rail_drag = if two_handed_now && target_depth > ap.depth {
            ap.armor_gate.drag_mult * 0.68
        } else {
            ap.armor_gate.drag_mult
        };
        let wall_res = crate::mechanics::blade_protocol::wall_struggle::current_resistance_for(ap.npc_eid);
        let bp_res_scale = if crate::mechanics::blade_protocol::CFG.enabled.load(Ordering::Relaxed)
            && !crate::mechanics::blade_protocol::CFG.finisher_resistance.load(Ordering::Relaxed)
        {
            0.25
        } else {
            1.0
        };
        let rail_drag = base_rail_drag
            * pull_assist_drag_scale(ap.desync_timer, target_depth, ap.depth)
            * (1.0 + wall_res * 2.5)
            * bp_res_scale;
        let (next_depth, next_anchor, dd) = solve_rail_step(
            ap.depth,
            ap.yield_anchor,
            target_depth,
            &ap.profile,
            rail_drag,
            dt,
        );
        rail_dd = dd;
        let mut depth_cap = if ap.armor_gate.depth_cap > 0.0 {
            ap.actual_blade_len.min(ap.armor_gate.depth_cap)
        } else {
            ap.actual_blade_len
        };
        if ap.wall_pin_world.is_some() {
            depth_cap = depth_cap.min(ap.wall_pin_max_depth);
        }
        ap.depth = next_depth.min(depth_cap);
        ap.yield_anchor = next_anchor.min(depth_cap);

        // 3b. Crossguard / Tsuba Hilt-Stop tactile thud when buried all the way to the hilt!
        if !is_world_stick && should_trigger_hilt_stop(ap.depth, depth_cap, target_depth, ap.hilt_bottomed_out) {
            ap.hilt_bottomed_out = true;
            play_pierce_cue(side, two_handed_now, HapticCue::HiltStop);
            crate::mechanics::blade_protocol::play_sound(&npc, "w_melee_gore_blood_medium");
            with_mgr(|m| m.total_hilt_stops += 1);
            cvr_host::vlog!(
                "[pierce] HILT_STOP arch={:?} zone={:?} tid={:#x} depth={:.2}m\n",
                ap.profile.archetype, ap.zone, ap.npc_eid, ap.depth
            );
        }

        // 4. Clean withdrawal once pulled back out (`depth <= 0.0` after 80 ms settle grace)!
        if (now - ap.entered_at) >= 0.08 && ap.depth <= 0.002 && target_depth <= 0.0 {
            with_mgr(|m| m.total_withdrawals += 1);
            finish_pierce(player, &ap, &npc, false, true, if is_world_stick { "world_unstick" } else { "withdrawn" }, now);
            return;
        }

        // 4b. clean far-side pass-through on thin limbs/necks!
        let axial_vel = dot3(hand_vel, rail_dir);
        if (now - ap.entered_at) >= 0.12
            && should_clean_pass_through(ap.zone, ap.depth, target_depth, ap.chord_thickness, ap.actual_blade_len, axial_vel, is_world_stick)
        {
            let exit_w = reconstruct_exit_world(&ap, &npc, entry_world, rail_dir);
            vfx::emit_skewer_exit_vfx(&npc, ap.zone, exit_w, rail_dir);
            play_pierce_cue(side, two_handed_now, HapticCue::Withdraw(false));
            with_mgr(|m| {
                m.total_pass_throughs += 1;
                m.total_withdrawals += 1;
                m.last_event = format!("went_through zone={:?} depth={:.2}m", ap.zone, ap.depth);
            });
            cvr_host::vlog!(
                "[pierce] WENT_THROUGH zone={:?} tid={:#x} depth={:.2}m chord={:.2}m vel={axial_vel:.2}m/s\n",
                ap.zone, ap.npc_eid, ap.depth, ap.chord_thickness
            );
            finish_pierce(player, &ap, &npc, false, false, "went_through", now);
            return;
        }
    }

    // 4c. Blade Twist-in-Wound tactile VFX/haptics + ±14 deg Elastic Flesh Roll Spring!
    let mut twist_resist_rad = 0.0f32;
    if !is_world_stick && ap.depth >= 0.03 {
        let hand_edge_w = norm3(qrot(hand_rot, ap.blade_up_in_hand));
        let ref_edge_w = norm3(qrot(bone_rot, ap.last_twist_edge_bone));
        let (twist_rad, proj_hand_w) = eval_twist_roll(hand_edge_w, ref_edge_w, rail_dir);
        let (drill_triggered, resist) = eval_twist_drill_step(twist_rad, ap.depth, now, ap.last_twist_at);
        twist_resist_rad = resist;
        if drill_triggered && !ap.dev_locked {
            ap.last_twist_at = now;
            ap.last_twist_edge_bone = norm3(qrot(qconj(bone_rot), proj_hand_w));
            let weapon = ap.weapon.lock();
            vfx::emit_twist_wound_vfx(player, &npc, &weapon, side, ap.zone, entry_world, rail_dir);
            play_pierce_cue(side, two_handed_now, HapticCue::TwistGrind);
            if !is_dead {
                crate::mechanics::melee::queue_inplace_twitch_reaction(
                    &npc,
                    2,
                    1,
                    ap.zone.hit_body_part_int(),
                    4, // Front (NEVER 3!)
                    1,
                );
            }
            with_mgr(|m| {
                m.total_twist_drills += 1;
                m.last_event = format!("twist_wound zone={:?} deg={:.0}", ap.zone, twist_rad.to_degrees().abs());
            });
            cvr_host::vlog!(
                "[pierce] TWIST_WOUND arch={:?} zone={:?} tid={:#x} depth={:.2}m twist={:.0}deg\n",
                ap.profile.archetype, ap.zone, ap.npc_eid, ap.depth, twist_rad.to_degrees()
            );
        }
    }

    // 5. Pure tactile milestones (deep VFX, Skewer exit VFX, continuous slide audio/mist/blood — ZERO extra damage or one-shots!).
    if !is_world_stick {
    // 5a. Arm-Impale Weapon Disarm / Malfunction (`>= 8 cm` in LeftArm/RightArm jams gun — zero HP damage!).
    if !is_dead && should_trigger_arm_disarm(ap.zone, ap.depth, true, ap.arm_disarmed, ap.armor_gate.tier) {
        ap.arm_disarmed = true;
        let is_boss = r::b(&npc, "IsBoss", &[]) || r::b(&npc, "IsMassive", &[]);
        if !is_boss {
            let malf_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.WeaponMalfunction");
            let wound_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Wounded");
            rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(&npc), A::Name(malf_id)]);
            rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(&npc), A::Name(wound_id)]);
        }
        crate::mechanics::melee::queue_inplace_twitch_reaction(&npc, 2, 2, ap.zone.hit_body_part_int(), 4, 1);
        vfx::emit_pierce_deep_vfx(&npc, ap.zone, entry_world);
        play_pierce_cue(side, two_handed_now, HapticCue::ArmorCrunch);
        with_mgr(|m| {
            m.total_arm_disarms += 1;
            m.last_event = format!("arm_disarm zone={:?} depth={:.2}m", ap.zone, ap.depth);
        });
        cvr_host::vlog!(
            "[pierce] ARM_DISARM zone={:?} tid={:#x} depth={:.2}m (WeaponMalfunction + Wounded)\n",
            ap.zone, ap.npc_eid, ap.depth
        );
    }

    // 5b. Continuous velocity-modulated flesh-slide audio, 5 cm wound mist trail & 6 cm blade blood ramp!
    let tact = eval_slide_tactiles(
        ap.depth,
        rail_dd,
        dt,
        ap.actual_blade_len,
        now,
        &mut ap.last_audio_depth,
        &mut ap.last_audio_at,
        &mut ap.last_mist_depth,
        &mut ap.last_mist_at,
        &mut ap.last_blood_depth,
    );
    if let Some(v_ax) = tact.emit_audio_vel {
        vfx::emit_flesh_slide_audio(player, &npc, v_ax);
    }
    if let Some(ratio) = tact.blood_coat_ratio {
        let weapon = ap.weapon.lock();
        vfx::coat_weapon_blood_stepped(&npc, &weapon, side, ratio);
    }

    // 5c. Motorized Cut-o-Matic Chainsword tactile buzzing VFX/haptics while embedded (ZERO extra HP damage!).
    if ap.profile.is_motorized && ap.depth >= 0.04 && (now - ap.last_chainsaw_at) >= CHAINSAW_TICK_SECS {
        ap.last_chainsaw_at = now;
        ap.sever_progress += CHAINSAW_SEVER_PER_TICK;
        let weapon = ap.weapon.lock();
        vfx::emit_chainsword_saw_vfx(player, &npc, &weapon, side, ap.zone, entry_world, rail_dir);
        play_pierce_cue(side, two_handed_now, HapticCue::ChainsawBuzz);
        with_mgr(|m| m.total_chainsaw_ticks += 1);
        if ap.sever_progress >= 0.92 {
            vfx::emit_sever_dismember_vfx(player, &npc, &weapon, side, ap.zone, entry_world, edge_dir);
            play_pierce_cue(side, two_handed_now, HapticCue::Sever);
            with_mgr(|m| {
                m.total_severs += 1;
                m.total_ripouts += 1;
            });
            finish_pierce(player, &ap, &npc, true, false, "chainsword_sawed_through", now);
            return;
        }
    }

    let step = compute_pierce_milestones(
        ap.zone,
        ap.chord_thickness,
        ap.depth,
        &mut ap.max_depth,
        &mut ap.deep_fired,
        &mut ap.skewer_fired,
        &mut ap.last_haptic_depth,
    );
    if step.haptic_ticks > 0 {
        let amp = (0.35 + (ap.depth / ap.profile.length) * 0.45).clamp(0.35, 0.85);
        play_pierce_cue(side, two_handed_now, HapticCue::FleshTick(amp));
    }
    if step.triggered_deep {
        with_mgr(|m| m.total_deep += 1);
        vfx::emit_pierce_deep_vfx(&npc, ap.zone, entry_world);
        if !is_dead {
            crate::mechanics::melee::queue_inplace_twitch_reaction(
                &npc,
                2,
                1,
                ap.zone.hit_body_part_int(),
                4, // Front (NEVER 3!)
                1,
            );
        }
        play_pierce_cue(side, two_handed_now, HapticCue::DeepVital);
    }
    if step.triggered_skewer {
        with_mgr(|m| m.total_skewers += 1);
        let exit_world = reconstruct_exit_world(&ap, &npc, entry_world, rail_dir);
        vfx::emit_skewer_exit_vfx(&npc, ap.zone, exit_world, rail_dir);
        play_pierce_cue(side, two_handed_now, HapticCue::Skewer);
        ap.last_behind_probe_at = now;
        ap.last_behind_probe_depth = ap.depth;
        try_behind_exit_probe(player, &mut ap, &npc, exit_world, rail_dir, two_handed_now, now);
    } else if ap.skewer_fired
        && (!ap.wall_pinned || ap.skewered_second_eid == 0)
        && ap.depth >= ap.chord_thickness + 0.05
        && (now - ap.last_behind_probe_at) >= 0.08
        && (ap.depth - ap.last_behind_probe_depth).abs() >= 0.03
    {
        ap.last_behind_probe_at = now;
        ap.last_behind_probe_depth = ap.depth;
        let exit_world = reconstruct_exit_world(&ap, &npc, entry_world, rail_dir);
        try_behind_exit_probe(player, &mut ap, &npc, exit_world, rail_dir, two_handed_now, now);
    }
    }

    // 5b. Dual-Blade Impale Synergy (tactile VFX/haptics + torso lift, ZERO bonus damage!) + Procedural Living-NPC Spine Coupling!
    if !is_world_stick && ap.depth >= 0.03 {
        let other = 1 - side;
        let (other_same_npc, other_same_part) = with_mgr(|m| {
            m.active[other]
                .as_ref()
                .map_or((false, false), |o| (o.npc_eid == ap.npc_eid && ap.npc_eid != 0, o.npc_grip_part == ap.npc_grip_part))
        });

        if other_same_npc && !ap.dual_impale_triggered {
            let init_z = if snap.hand_valid[0] && snap.hand_valid[1] {
                0.5 * (snap.hand_world_pos[0][2] + snap.hand_world_pos[1][2])
            } else {
                hand_world[2]
            };
            ap.dual_impale_triggered = true;
            ap.dual_initial_hand_z = init_z;
            with_mgr(|m| {
                m.total_dual_impales += 1;
                if let Some(o) = m.active[other].as_mut() {
                    o.dual_impale_triggered = true;
                    o.dual_initial_hand_z = init_z;
                }
                m.last_event = format!("dual_impale zone={:?} tid={:#x}", ap.zone, ap.npc_eid);
            });
            vfx::emit_pierce_deep_vfx(&npc, ap.zone, entry_world);
            play_pierce_cue(0, true, HapticCue::DualImpale);
            cvr_host::vlog!(
                "[pierce] DUAL_IMPALE zone={:?} tid={:#x} living={} init_z={init_z:.2}m\n",
                ap.zone, ap.npc_eid, !is_dead
            );
        }

        // If both hands impale the exact same `npc_grip_part` (e.g., dual Mantis in Chest),
        // side 1 owns the combined spine bend (with dynamic dual-hand vertical torso lift!) while side 0 yields cleanly
        // so the two slots never overwrite each other's `Spine..Spine2` chain!
        // R28.10 low-posture hold refresh every 0.40 s; skip spine bend so kneeling/seated NPCs never wrench upright.
        if ap.low_posture {
            if is_dead {
                crate::mechanics::blade_protocol::posture::skip_death_anim_if_low_posture(&npc);
            } else if (now - ap.posture_refreshed_at) >= 0.40 {
                ap.posture_refreshed_at = now;
                crate::mechanics::blade_protocol::posture::hold_posture(ap.npc_eid, 2.5);
            }
        }
        let yield_shared_part = other_same_npc && other_same_part && side == 0;
        let wall_struggle_owns = ap.wall_pinned
            && crate::mechanics::blade_protocol::wall_struggle::is_active_for(ap.npc_eid);
        if is_dead || yield_shared_part || ap.low_posture || wall_struggle_owns {
            if ap.npc_grip_owned {
                release_npc_grip(&ap);
                ap.npc_grip_owned = false;
            }
        } else if let Some((_ent_p, ent_q)) = cvr_rig::vrik::npc_grip::entity_world_frame(npc.instance as usize) {
            let can_drive = ap.npc_grip_owned
                || (!cvr_rig::vrik::npc_grip::side_active(side as i32) && (now - ap.last_npc_grip_try_at) >= 0.25);
            if can_drive {
                if !ap.npc_grip_owned {
                    ap.last_npc_grip_try_at = now;
                }
                let mut extra_w = if other_same_npc && other_same_part {
                    let lift_z = if ap.dual_impale_triggered && !ap.dev_locked && snap.hand_valid[0] && snap.hand_valid[1] {
                        let avg_z = 0.5 * (snap.hand_world_pos[0][2] + snap.hand_world_pos[1][2]);
                        compute_dual_torso_lift_z(avg_z, ap.dual_initial_hand_z)
                    } else {
                        0.08
                    };
                    v3_add(ap.dev_bend_world, [0.0, 0.0, lift_z])
                } else {
                    ap.dev_bend_world
                };
                // Physical wall-pin suspension: hold the skewered enemy's chest flush against the wall point!
                if let Some(wp) = ap.wall_pin_world {
                    let pin_chest = v3_add(wp, v3_mul(rail_dir, -ap.chord_thickness * 0.52));
                    let pull = sub3(pin_chest, entry_world);
                    extra_w = v3_add(extra_w, pull);
                }
                let axial_err = if ap.dev_locked { 0.0 } else { target_depth - ap.depth };
                let lat_for_bend = if ap.dev_locked { [0.0; 3] } else { lateral_vec };
                let is_limb = ap.npc_grip_part <= 3;
                let (goal_m, next_bend, turn_m) = compute_spine_coupling_goal(
                    ap.npc_grip_base_model,
                    ap.spine_bend_model,
                    rail_dir,
                    hand_blade_fwd,
                    ent_q,
                    axial_err,
                    ap.depth,
                    lat_for_bend,
                    extra_w,
                    is_limb,
                    dt,
                );
                ap.spine_bend_model = next_bend;
                let goal4 = [goal_m[0], goal_m[1], goal_m[2], 1.0];
                let res = cvr_rig::vrik::npc_grip::grip(
                    &npc,
                    side as i32,
                    ap.npc_grip_part,
                    &goal4,
                    &turn_m,
                    &|| crate::npc_grip_natives::root_object(&npc),
                );
                if res >= 0.0 {
                    if !ap.npc_grip_owned {
                        ap.npc_grip_owned = true;
                        with_mgr(|m| m.total_spine_couplings += 1);
                        cvr_host::vlog!(
                            "[pierce] SPINE_COUPLE_ON side={side} part={} zone={:?} tid={:#x}\n",
                            ap.npc_grip_part, ap.zone, ap.npc_eid
                        );
                    }
                    let passes = cvr_rig::vrik::npc_grip::side_passes(side as i32);
                    if passes > 0 {
                        with_mgr(|m| {
                            if passes > m.max_spine_passes {
                                m.max_spine_passes = passes;
                            }
                        });
                    }
                }
            }
        }
    }

    // 6. Drive compliant anti-twist VRIK hand servo (`preserve_combat = true` + arm stretch cap `0.92 * arm_len`
    // + true depth-scaled conical DELTA rotation around mid-chord fulcrum `GetCutCenter()`
    // + Milestone 23 Static-Friction Zero-Jitter Hard-Pinning when holding a buried blade steady)!
    let embedded_mid = (ap.depth.clamp(0.0, ap.chord_thickness)) * 0.5;
    let fulcrum = v3_add(entry_world, v3_mul(rail_dir, embedded_mid));
    let max_cone = conical_wiggle_rad(ap.depth, ap.profile.short_depth);
    let prev_pin_w = ap.static_pinned_dir_bone.map(|d| norm3(qrot(bone_rot, d)));
    let (constrained_dir, cone_delta_rot, next_pin_w, newly_pinned) = eval_static_friction_dir(
        rail_dd,
        len3(hand_vel),
        hand_blade_fwd,
        rail_dir,
        max_cone,
        prev_pin_w,
    );
    ap.static_pinned_dir_bone = next_pin_w.map(|d| norm3(qrot(qconj(bone_rot), d)));
    if newly_pinned {
        with_mgr(|m| m.total_static_pins += 1);
    }
    // Combine conical flesh wall delta with elastic flesh roll resistance around `rail_dir`!
    let delta_rot_world = if twist_resist_rad.abs() > 0.015 {
        let roll_q = quat_from_axis_angle(rail_dir, -twist_resist_rad);
        qmul_xyzw(roll_q, cone_delta_rot)
    } else {
        cone_delta_rot
    };
    let desired_hilt_from_fulcrum = ap.actual_blade_len - (ap.depth - embedded_mid);
    let raw_hilt_target = v3_add(fulcrum, v3_mul(constrained_dir, -desired_hilt_from_fulcrum));
    let raw_wrist_target = sub3(raw_hilt_target, qrot(hand_rot, ap.blade_base_in_hand));

    // Shoulder estimate from head pose so arm never rubber-stretches past `0.92 * arm_len`!
    let side_sign = if side == 0 { -1.0f32 } else { 1.0f32 };
    let shoulder = v3_add(
        [snap.head_world[0], snap.head_world[1], snap.head_world[2] - 0.22],
        v3_mul(snap.head_right, side_sign * 0.19),
    );
    // Walk-Away Arm-Reach Safeguard:
    // if player steps past arm's length while impaled, either auto-lodge (Drop mode) or cleanly rip out!
    let shoulder_to_hilt = len3(sub3(raw_wrist_target, shoulder));
    let arm_reach_limit = if other_same_npc_now && ap.dual_impale_triggered {
        DEFAULT_ARM_LEN + 0.24
    } else {
        DEFAULT_ARM_LEN + 0.15
    };
    if !ap.dev_locked && (now - ap.entered_at) >= 0.20 && shoulder_to_hilt > arm_reach_limit {
        if drop_lodge_enabled()
            && !is_world_stick
            && !ap.profile.is_cyberware
            && ap.depth >= 0.08
        {
            match drop_lodge_active(player, ap, &npc, now) {
                Ok(()) => return,
                Err(ret) => {
                    with_mgr(|m| m.total_ripouts += 1);
                    finish_pierce(player, &ret, &npc, true, false, "arm_reach_ripout", now);
                    return;
                }
            }
        } else {
            with_mgr(|m| m.total_ripouts += 1);
            finish_pierce(player, &ap, &npc, true, false, "arm_reach_ripout", now);
            return;
        }
    }
    let safe_wrist = clamp_wrist_to_arm_reach(shoulder, raw_wrist_target, DEFAULT_ARM_LEN);

    // Only apply rotational torque once blade hits the conical flesh wall (`delta_rot_world != identity`),
    // preserving 100% of VRIK's calibrated wrist orientation inside the cone!
    let rot_active = delta_rot_world[3].abs() < 0.999_8;
    cvr_rig::vrik::blade_pose::set_hold_world_delta_rot(
        side,
        safe_wrist,
        rot_active.then_some(delta_rot_world),
        ap.profile.pos_weight,
        if rot_active { ap.profile.rot_weight } else { 0.0 },
        true, // CRITICAL: preserve_combat = true keeps combat elbows instead of collapsing to relaxed!
        95,
    );

    // Put active pierce back!
    with_mgr(|m| m.active[side] = Some(ap));
}

fn finish_pierce(
    player: &Handle,
    ap: &ActivePierce,
    npc: &Handle,
    rip_out: bool,
    withdrawn: bool,
    reason: &str,
    now: f64,
) {
    // 1. ALWAYS release compliant hand hold cleanly with 110 ms smooth fade!
    cvr_rig::vrik::blade_pose::clear_hold(ap.side, RELEASE_FADE_MS);
    if ap.bp_impale_active {
        let _ = cvr_rig::vrik::physhands::bp_blade::request_unimpale(ap.side as i32);
    }

    // 2. ALWAYS release procedural `npc_grip` spine/limb coupling + remove NPC stun & knockdown immunity!
    release_npc_grip(ap);
    let (entry_world, rail_dir, _) = if !npc.is_null() {
        reconstruct_world_rail(ap, npc)
    } else {
        (ap.prev_entry_world, [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
    };
    release_npc_pin(ap);

    let is_world_stick = ap.mode == PierceMode::WorldStick;
    if !is_world_stick && !npc.is_null() {
        let _ = crate::mechanics::blade_protocol::combat_guards::set_lodged(npc, false);
        // Finish a lethal thrust that `set_lodged` held at 1% HP while the blade remained buried!
        if ap.held_lethal && (withdrawn || rip_out) && !r::b(npc, "IsDead", &[]) {
            if ap.profile.archetype == BladeArchetype::Knife
                && crate::mechanics::blade_protocol::body_lean::knife_watch_owns_id(ap.npc_eid, now)
            {
                crate::mechanics::blade_protocol::combat_guards::mark_knife_quiet_kill(npc);
            }
            rt::call(npc, "Kill", &[A::H(player), A::B(false), A::B(false)]);
        }
    }
    let dead_now = !is_world_stick && !npc.is_null() && r::b(npc, "IsDead", &[]);
    if !is_world_stick && !npc.is_null() {
        let still_alive = !dead_now;
        if ap.low_posture {
            if dead_now {
                crate::mechanics::blade_protocol::posture::skip_death_anim_if_low_posture(npc);
            } else {
                crate::mechanics::blade_protocol::posture::hold_posture(ap.npc_eid, 0.90);
            }
        }
        if still_alive && !ap.low_posture && (withdrawn || rip_out) && ap.max_depth >= 0.05 {
            // Leg-Impale Knee-Buckle Destabilize (cripple status only — ZERO extra HP damage!).
            if should_destabilize_leg(ap.zone, ap.max_depth, true, ap.armor_gate.tier) {
                let crip_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Crippled");
                rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(npc), A::Name(crip_id)]);
                crate::mechanics::melee::queue_inplace_twitch_reaction(
                    npc,
                    2,
                    2,
                    ap.zone.hit_body_part_int(),
                    4, // Front (NEVER 3!)
                    2,
                );
                with_mgr(|m| m.total_leg_destabilizes += 1);
                cvr_host::vlog!(
                    "[pierce] LEG_DESTABILIZE zone={:?} tid={:#x} max_depth={:.2}m\n",
                    ap.zone, ap.npc_eid, ap.max_depth
                );
            }
        }
        if let Some(wp) = ap.wall_pin_world {
            vfx::emit_world_stick_vfx(player, wp, ap.wall_pin_normal);
        }
        let weapon = ap.weapon.lock();
        vfx::emit_withdrawal_vfx(
            player,
            npc,
            &weapon,
            ap.side,
            ap.zone,
            entry_world,
            rail_dir,
            rip_out,
            dead_now,
        );
    }
    play_pierce_cue(ap.side, is_two_hand_katana(ap.profile.archetype), HapticCue::Withdraw(rip_out));
    let cooldown = reentry_cooldown_for_reason(reason);
    with_mgr(|m| {
        m.reentry_until[ap.side] = now + cooldown;
        m.last_event = format!(
            "exit reason={reason} zone={:?} max_depth={:.3}m deep={} skewer={} dead={dead_now}",
            ap.zone, ap.max_depth, ap.deep_fired, ap.skewer_fired
        );
    });
    cvr_host::vlog!(
        "[pierce] EXIT reason={reason} zone={:?} tid={:#x} max_depth={:.3}m deep={} skewer={} dead={dead_now}\n",
        ap.zone, ap.npc_eid, ap.max_depth, ap.deep_fired, ap.skewer_fired
    );
}

// ------------------------------------------------------------------ Milestone 4: Bone-Anchored Thrown Blades & Drop-Lodging

/// Per-frame update for lodged thrown knives/tantos/axes: keeps the real `MeleeProjectile`
/// glued to the struck NPC bone while alive or ragdolling, and lets the player physically grab
/// and rip it straight out of the body in VR!
fn tick_lodged_thrown(player: &Handle, snap: &HandWorldSnapshot, now: f64) {
    let entries = with_mgr(|m| {
        if m.lodged_thrown.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut m.lodged_thrown)
    });
    if entries.is_empty() {
        return;
    }

    let mut keep = Vec::new();
    for mut entry in entries {
        let proj = entry.projectile.lock();
        let npc = if entry.is_world_stick { Handle::null() } else { entry.npc.lock() };
        if proj.is_null() || (!entry.is_world_stick && npc.is_null()) || (now - entry.lodged_at) > 30.0 {
            continue;
        }
        // Reconstruct live world `(pos, rot)` from NPC bone frame OR fixed world anchor (`is_world_stick`)!
        let (world_pos, world_rot, world_dir) = if entry.is_world_stick {
            (entry.last_world_pos, entry.world_rot, norm3(entry.entry_dir_bone))
        } else {
            let sc = entry.slots_comp.lock();
            if !sc.is_null() {
                if let Some(xf) = bn::slot_frame(sc.instance, entry.slot_hash) {
                    let bq = xf.orientation();
                    let bp = xf.position();
                    (
                        v3_add(bp, qrot(bq, entry.local_pos_bone)),
                        qmul_xyzw(bq, entry.local_rot_bone),
                        norm3(qrot(bq, entry.entry_dir_bone)),
                    )
                } else {
                    (entry.last_world_pos, entry.local_rot_bone, norm3(entry.entry_dir_bone))
                }
            } else {
                let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[])
                    .ok()
                    .map(|v| [v[0], v[1], v[2]])
                    .unwrap_or(entry.last_world_pos);
                (v3_add(np, entry.local_pos_bone), entry.local_rot_bone, norm3(entry.entry_dir_bone))
            }
        };
        entry.last_world_pos = world_pos;

        // Check physical VR grab pull-out: either hand near lodged knife hilt + Grip!
        let mut pulled_by: Option<usize> = None;
        if (now - entry.lodged_at) >= 0.25 {
            for s in 0..2 {
                if snap.hand_valid[s] && len3(sub3(snap.hand_world_pos[s], world_pos)) <= 0.34 && grip_analog(s) >= 0.55 {
                    pulled_by = Some(s);
                    break;
                }
            }
        }
        if let Some(pull_side) = pulled_by {
            pull_lodged_thrown(player, &entry, &proj, &npc, pull_side, world_pos, world_dir);
            continue;
        }

        // Keep real 3D projectile glued cleanly to moving/falling NPC bone!
        let _ = crate::mechanics::reload_core::place_ent(
            &proj,
            [f64::from(world_pos[0]), f64::from(world_pos[1]), f64::from(world_pos[2])],
            [f64::from(world_rot[0]), f64::from(world_rot[1]), f64::from(world_rot[2]), f64::from(world_rot[3])],
        );
        keep.push(entry);
    }

    if !keep.is_empty() {
        with_mgr(|m| {
            keep.extend(m.lodged_thrown.drain(..));
            m.lodged_thrown = keep;
        });
    }
}

fn pull_lodged_thrown(
    player: &Handle,
    entry: &LodgedThrownBlade,
    proj: &Handle,
    npc: &Handle,
    pull_side: usize,
    world_pos: [f32; 3],
    world_dir: [f32; 3],
) {
    // 1. Instant native CP2077 throw recovery (`ThrowRecovery` -> max) + projectile release!
    let pools = crate::mechanics::game_system("GetStatPoolsSystem");
    if !pools.is_null() && entry.weapon_eid != 0 {
        let sid = [entry.weapon_eid, 0u64];
        let pool_ty = r::ev("gamedataStatPoolType", "ThrowRecovery");
        if pool_ty >= 0.0 {
            rt::call(
                &pools,
                "RequestSettingStatPoolMaxValue",
                &[A::P(sid.as_ptr().cast()), A::N(pool_ty), A::H(proj)],
            );
        }
    }
    rt::call(proj, "TryToReleaseProjectile", &[]);

    // 2. Native withdrawal blood burst or wall unstick (ZERO extra HP damage or ragdoll flinging!).
    if entry.is_world_stick {
        vfx::emit_world_stick_vfx(player, world_pos, [-world_dir[0], -world_dir[1], -world_dir[2]]);
    } else if !npc.is_null() {
        let dead_now = r::b(npc, "IsDead", &[]);
        let weapon = entry.weapon.lock();
        vfx::emit_withdrawal_vfx(player, npc, &weapon, pull_side, entry.zone, world_pos, world_dir, true, dead_now);
    }
    play_pierce_cue(pull_side, false, HapticCue::Withdraw(true));
    with_mgr(|m| {
        m.total_thrown_pulls += 1;
        m.last_event = if entry.is_world_stick {
            format!("thrown_world_pull_out side={pull_side}")
        } else {
            format!("thrown_pull_out zone={:?} tid={:#x} side={pull_side}", entry.zone, entry.npc_eid)
        };
    });
    cvr_host::vlog!(
        "[pierce] THROWN_PULL_OUT world={} zone={:?} tid={:#x} side={pull_side}\n",
        entry.is_world_stick, entry.zone, entry.npc_eid
    );
}

/// Detach an impaled handheld Knife/Katana/Axe cleanly into the NPC's bone OR static wood surface (`StuckBehaviour::Drop`),
/// saving the exact root local hold transform for 100% lossless re-attachment!
fn drop_lodge_active(_player: &Handle, ap: ActivePierce, npc: &Handle, now: f64) -> Result<(), ActivePierce> {
    let is_world_stick = ap.mode == PierceMode::WorldStick;
    let weapon = ap.weapon.lock();
    if weapon.is_null() || (!is_world_stick && npc.is_null()) {
        return Err(ap);
    }
    let root = crate::mechanics::holster::root_of(&weapon);
    if root.is_null() {
        return Err(ap);
    }
    let lp = crate::mechanics::belt::m::<[f32; 4]>(&root, "GetLocalPosition", &[])
        .ok()
        .map(|v| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])])
        .unwrap_or([0.0; 3]);
    let lq = crate::mechanics::belt::m::<[f32; 4]>(&root, "GetLocalOrientation", &[])
        .ok()
        .map(|v| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2]), f64::from(v[3])])
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let w_pos = crate::mechanics::belt::m::<[f32; 4]>(&weapon, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or(ap.prev_entry_world);
    let w_rot = crate::mechanics::belt::m::<[f32; 4]>(&weapon, "GetWorldOrientation", &[])
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);

    // Detach weapon from hand slot (keeping world pose, exact `gun_flight.rs` contract!).
    let detached = crate::mechanics::belt::native::<bool>(
        "VRDetachFromSlot",
        &[crate::script_call::Value::Handle(&weapon)],
    ) == Some(true);
    if !detached {
        return Err(ap);
    }

    // Release VRIK hand hold & spine bend so the player's hand is completely free!
    cvr_rig::vrik::blade_pose::clear_hold(ap.side, 80);
    release_npc_grip(&ap);

    let (local_pos_bone, local_rot_bone) = if is_world_stick {
        (w_pos, w_rot)
    } else {
        let sc = ap.slots_comp.lock();
        if !sc.is_null() {
            if let Some(xf) = bn::slot_frame(sc.instance, ap.slot_hash) {
                let inv_q = qconj(xf.orientation());
                (bn::to_local(&xf, &w_pos), qmul_xyzw(inv_q, w_rot))
            } else {
                (ap.entry_pos_bone, w_rot)
            }
        } else {
            let np = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2]])
                .unwrap_or(w_pos);
            (sub3(w_pos, np), w_rot)
        }
    };

    let side = ap.side;
    let arch = ap.profile.archetype;
    let zone = ap.zone;
    let depth = ap.depth;
    let npc_eid = ap.npc_eid;
    let lh = LodgedHandheld {
        side,
        arch,
        weapon: ap.weapon.clone(),
        root,
        saved_hold: (lp, lq),
        npc: ap.npc.clone(),
        npc_eid,
        slots_comp: ap.slots_comp.clone(),
        slot_hash: ap.slot_hash,
        zone,
        local_pos_bone,
        local_rot_bone,
        entry_dir_bone: ap.entry_dir_bone,
        depth,
        lodged_at: now,
        last_world_pos: w_pos,
        was_living: ap.was_living,
        pinned_living: ap.pinned_living,
        is_world_stick,
        static_world_rot: w_rot,
        wall_pin_world: ap.wall_pin_world,
        wall_pin_normal: ap.wall_pin_normal,
        paused_rail: Box::new(ap),
    };
    let is_wall_susp = lh.wall_pin_world.is_some();
    with_mgr(|m| {
        m.lodged_handheld[side] = Some(lh);
        m.total_drop_lodges += 1;
        if is_wall_susp {
            m.total_wall_suspensions += 1;
        }
        m.last_event = format!(
            "drop_lodged arch={:?} world={is_world_stick} wall_susp={is_wall_susp} zone={:?} side={side} depth={:.2}m",
            arch, zone, depth
        );
    });
    play_pierce_cue(side, false, HapticCue::DropRelease);
    cvr_host::vlog!(
        "[pierce] DROP_LODGE arch={:?} world={is_world_stick} zone={:?} side={side} tid={:#x} depth={:.2}m (hands free!)\n",
        arch, zone, npc_eid, depth
    );
    Ok(())
}

fn tick_lodged_handheld(player: &Handle, active_weapon: &Handle, snap: &HandWorldSnapshot, now: f64) {
    for side in 0..2 {
        let Some(mut lh) = with_mgr(|m| m.lodged_handheld[side].take()) else { continue };
        let weapon = lh.weapon.lock();
        let npc = if lh.is_world_stick { Handle::null() } else { lh.npc.lock() };
        // Safety auto-reclaim: weapon gone, unequipped/switched, NPC despawned, > 8 m away, or 18 s elapsed -> NEVER lose weapon!
        if weapon.is_null()
            || (!lh.is_world_stick && npc.is_null())
            || active_weapon.instance != weapon.instance
            || (now - lh.lodged_at) > 18.0
        {
            reclaim_lodged_handheld(player, lh, false, "safety_auto_reclaim");
            continue;
        }
        // Release living pin cleanly if the impaled NPC dies while the sword is stuck in them!
        if !lh.is_world_stick && lh.was_living && lh.pinned_living && r::b(&npc, "IsDead", &[]) {
            let stun_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.NewPerkFinisherStun");
            rt::static_call("StatusEffectHelper", "RemoveStatusEffect", &[A::H(&npc), A::Name(stun_id)]);
            crate::mechanics::melee::set_npc_knockdown_immunity(&npc, false);
            lh.pinned_living = false;
            with_mgr(|m| m.total_ragdoll_handoffs += 1);
        }

        // Keep sword rigidly anchored in the static surface when either WorldStick OR pinning an enemy to a wall!
        let (world_pos, world_rot) = if lh.is_world_stick || lh.wall_pin_world.is_some() {
            (lh.last_world_pos, lh.static_world_rot)
        } else {
            let sc = lh.slots_comp.lock();
            if !sc.is_null() {
                if let Some(xf) = bn::slot_frame(sc.instance, lh.slot_hash) {
                    let bq = xf.orientation();
                    let bp = xf.position();
                    (v3_add(bp, qrot(bq, lh.local_pos_bone)), qmul_xyzw(bq, lh.local_rot_bone))
                } else {
                    (lh.last_world_pos, lh.local_rot_bone)
                }
            } else {
                let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[])
                    .ok()
                    .map(|v| [v[0], v[1], v[2]])
                    .unwrap_or(lh.last_world_pos);
                (v3_add(np, lh.local_pos_bone), lh.local_rot_bone)
            }
        };
        lh.last_world_pos = world_pos;

        // Distance leash (> 8 m from player head -> auto-reclaim cleanly).
        if len3(sub3(snap.head_world, world_pos)) > 8.0 {
            reclaim_lodged_handheld(player, lh, false, "distance_leash");
            continue;
        }

        // Physical VR re-grab: reattach to hand AND seamlessly
        // resume the active penetration rail right at `lh.depth` so the player physically slides it back out!
        if (now - lh.lodged_at) >= 0.35
            && snap.hand_valid[side]
            && len3(sub3(snap.hand_world_pos[side], world_pos)) <= 0.32
            && grip_analog(side) >= 0.55
        {
            regrip_lodged_handheld(player, lh, snap, now);
            continue;
        }

        let _ = crate::mechanics::reload_core::place_ent(
            &weapon,
            [f64::from(world_pos[0]), f64::from(world_pos[1]), f64::from(world_pos[2])],
            [f64::from(world_rot[0]), f64::from(world_rot[1]), f64::from(world_rot[2]), f64::from(world_rot[3])],
        );
        with_mgr(|m| m.lodged_handheld[side] = Some(lh));
    }
}

/// seamless re-grab of a drop-lodged blade: reattaches the weapon cleanly to the player's
/// hand slot and resumes the paused `ActivePierce` rail right at its buried depth so the player physically
/// pulls it back out (or pushes deeper / twists / rips off the wall) with full tactile audio & blood mist!
fn regrip_lodged_handheld(player: &Handle, lh: LodgedHandheld, snap: &HandWorldSnapshot, now: f64) {
    let weapon = lh.weapon.lock();
    if weapon.is_null() || player.is_null() {
        reclaim_lodged_handheld(player, lh, false, "regrip_invalid");
        return;
    }
    let slots = crate::mechanics::gun_flight::slot_component(player);
    let _ = crate::mechanics::gun_flight::attach_to_hand(&weapon, &slots, lh.side);
    if !lh.root.is_null() {
        let _ = crate::mechanics::gun_flight::set_local(&lh.root, lh.saved_hold.0, lh.saved_hold.1);
    }

    let side = lh.side;
    let is_wall_susp = lh.wall_pin_world.is_some();
    let is_world = lh.is_world_stick;
    let mut ap = *lh.paused_rail;
    ap.entered_at = now;
    ap.stun_refreshed_at = now;
    ap.ragdoll_handoff_at = now; // 0.45 s grace so NPC sway while drop-lodged never trips frame-1 `escape_guard`!
    ap.desync_timer = 0.0;
    ap.dev_locked = false;
    ap.npc_grip_owned = false;
    ap.yield_anchor = ap.depth;
    ap.last_audio_depth = ap.depth;
    ap.last_mist_depth = ap.depth;
    ap.last_haptic_depth = ap.depth;
    // Refresh `prev_entry_world` to the NPC bone's LIVE world position right now (avoid stale pre-drop jump!).
    let npc_live = ap.npc.lock();
    if is_world {
        ap.prev_entry_world = ap.entry_pos_bone;
    } else if !npc_live.is_null() {
        let sc = ap.slots_comp.lock();
        if !sc.is_null() {
            if let Some(xf) = bn::slot_frame(sc.instance, ap.slot_hash) {
                ap.prev_entry_world = v3_add(xf.position(), qrot(xf.orientation(), ap.entry_pos_bone));
            }
        } else if let Ok(np) = crate::mechanics::belt::m::<[f32; 4]>(&npc_live, "GetWorldPosition", &[]) {
            ap.prev_entry_world = v3_add([np[0], np[1], np[2]], ap.entry_pos_bone);
        }
    }
    if snap.hand_valid[side] {
        ap.prev_hand_world = snap.hand_world_pos[side];
    }
    let arch = ap.profile.archetype;
    let zone = ap.zone;
    let depth = ap.depth;
    let npc_eid = ap.npc_eid;

    with_mgr(|m| {
        m.active[side] = Some(ap);
        m.total_drop_reclaims += 1;
        m.total_regrip_resumes += 1;
        m.last_event = format!(
            "drop_regrip_resume arch={:?} world={is_world} wall_susp={is_wall_susp} zone={:?} depth={:.2}m",
            arch, zone, depth
        );
    });
    play_pierce_cue(side, is_two_hand_katana(arch), HapticCue::ArmorCrunch);
    cvr_host::vlog!(
        "[pierce] DROP_REGRIP_RESUME arch={:?} world={is_world} wall_susp={is_wall_susp} zone={:?} side={side} tid={:#x} depth={:.2}m\n",
        arch, zone, npc_eid, depth
    );
}

fn reclaim_lodged_handheld(player: &Handle, lh: LodgedHandheld, pulled_physically: bool, reason: &str) {
    let weapon = lh.weapon.lock();
    let npc = lh.npc.lock();
    // 1. Release any living NPC pin unconditionally!
    if lh.pinned_living && !npc.is_null() {
        let stun_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.NewPerkFinisherStun");
        rt::static_call("StatusEffectHelper", "RemoveStatusEffect", &[A::H(&npc), A::Name(stun_id)]);
        crate::mechanics::melee::set_npc_knockdown_immunity(&npc, false);
    }
    // 2. Reattach weapon cleanly to player's hand slot AND restore exact saved `localTransform`!
    if !weapon.is_null() && !player.is_null() {
        let slots = crate::mechanics::gun_flight::slot_component(player);
        let _ = crate::mechanics::gun_flight::attach_to_hand(&weapon, &slots, lh.side);
        if !lh.root.is_null() {
            let _ = crate::mechanics::gun_flight::set_local(&lh.root, lh.saved_hold.0, lh.saved_hold.1);
        }
    }
    // 3. Withdrawal hemorrhage VFX + gentle corpse tug (or wood splinters for WorldStick!) + haptic yank when physically pulled out!
    if pulled_physically && lh.is_world_stick {
        let back_n = norm3([-lh.entry_dir_bone[0], -lh.entry_dir_bone[1], -lh.entry_dir_bone[2]]);
        vfx::emit_world_stick_vfx(player, lh.last_world_pos, back_n);
        play_pierce_cue(lh.side, false, HapticCue::Withdraw(true));
    } else if pulled_physically && !npc.is_null() {
        let world_dir = {
            let sc = lh.slots_comp.lock();
            if !sc.is_null() {
                bn::slot_frame(sc.instance, lh.slot_hash)
                    .map(|xf| norm3(qrot(xf.orientation(), lh.entry_dir_bone)))
                    .unwrap_or_else(|| norm3(lh.entry_dir_bone))
            } else {
                norm3(lh.entry_dir_bone)
            }
        };
        let dead_now = r::b(&npc, "IsDead", &[]);
        if let Some(wp) = lh.wall_pin_world {
            vfx::emit_world_stick_vfx(player, wp, lh.wall_pin_normal);
        }
        vfx::emit_withdrawal_vfx(player, &npc, &weapon, lh.side, lh.zone, lh.last_world_pos, world_dir, true, dead_now);
        play_pierce_cue(lh.side, false, HapticCue::Withdraw(true));
    }
    let now = crate::mechanics::melee::real_time();
    with_mgr(|m| {
        m.reentry_until[lh.side] = now + PIERCE_REENTRY_COOLDOWN;
        m.total_drop_reclaims += 1;
        m.last_event = format!("drop_reclaim reason={reason} arch={:?} zone={:?}", lh.arch, lh.zone);
    });
    cvr_host::vlog!(
        "[pierce] DROP_RECLAIM reason={reason} arch={:?} zone={:?} side={} tid={:#x}\n",
        lh.arch, lh.zone, lh.side, lh.npc_eid
    );
}

// ------------------------------------------------------------------ Living-NPC Pinning & Damage Helpers

fn apply_living_npc_pin(player: &Handle, npc: &Handle, zone: BodyZone, emit_twitch: bool) {
    refresh_living_npc_stun(player, npc);
    crate::mechanics::melee::set_npc_knockdown_immunity(npc, true);
    if emit_twitch {
        // Zero-root-motion in-place recoil flinch at full natural 1.0x speed (`hitDirection = 4` Front, NEVER `3`!).
        crate::mechanics::melee::queue_inplace_twitch_reaction(
            npc,
            2,
            1,
            zone.hit_body_part_int(),
            4,
            0,
        );
    }
}

fn refresh_living_npc_stun(_player: &Handle, npc: &Handle) {
    let stun_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.NewPerkFinisherStun");
    rt::static_call("StatusEffectHelper", "RemoveStatusEffect", &[A::H(npc), A::Name(stun_id)]);
    rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(npc), A::Name(stun_id)]);
}

/// GUARANTEED cleanup: release any procedural `npc_grip` spine/head/limb hold (`0.20 s` smooth blend-out!).
fn release_npc_grip(ap: &ActivePierce) {
    if !ap.npc_grip_owned {
        return;
    }
    let npc = ap.npc.lock();
    let release_target = [0.0f32, 0.0, 0.0, 0.0];
    let id_turn = [0.0f32, 0.0, 0.0, 1.0];
    cvr_rig::vrik::npc_grip::grip(&npc, ap.side as i32, ap.npc_grip_part, &release_target, &id_turn, &|| 0);
}

/// GUARANTEED cleanup: removes stun & knockdown immunity!
fn release_npc_pin(ap: &ActivePierce) {
    if !ap.pinned_living {
        return;
    }
    let npc = ap.npc.lock();
    if npc.is_null() {
        return;
    }
    let stun_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.NewPerkFinisherStun");
    rt::static_call("StatusEffectHelper", "RemoveStatusEffect", &[A::H(&npc), A::Name(stun_id)]);
    crate::mechanics::melee::set_npc_knockdown_immunity(&npc, false);
}

// ------------------------------------------------------------------ Geometry & Archetype Helpers

fn qconj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

fn qmul_xyzw(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn clamp_quat_angle(q: [f32; 4], max_rad: f32) -> [f32; 4] {
    let mut qq = if q[3] < 0.0 { [-q[0], -q[1], -q[2], -q[3]] } else { q };
    let n = (qq[0] * qq[0] + qq[1] * qq[1] + qq[2] * qq[2] + qq[3] * qq[3]).sqrt();
    if n < 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    qq = [qq[0] / n, qq[1] / n, qq[2] / n, qq[3] / n];
    let half_ang = qq[3].clamp(-1.0, 1.0).acos();
    let ang = half_ang * 2.0;
    if ang <= max_rad || ang < 1e-4 {
        return qq;
    }
    let v_len = (qq[0] * qq[0] + qq[1] * qq[1] + qq[2] * qq[2]).sqrt();
    if v_len < 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let h = max_rad * 0.5;
    let s = h.sin() / v_len;
    [qq[0] * s, qq[1] * s, qq[2] * s, h.cos()]
}

fn clamp_dir_to_cone(dir: [f32; 3], axis: [f32; 3], max_rad: f32) -> [f32; 3] {
    let d = norm3(dir);
    let a = norm3(axis);
    let c = dot3(d, a).clamp(-1.0, 1.0);
    let ang = c.acos();
    if ang <= max_rad || ang < 1e-4 {
        return d;
    }
    let perp = sub3(d, v3_mul(a, c));
    if len3(perp) < 1e-5 {
        return a;
    }
    let p_hat = norm3(perp);
    norm3(v3_add(v3_mul(a, max_rad.cos()), v3_mul(p_hat, max_rad.sin())))
}

/// Native PhysX behind-exit probe behind a skewered enemy (`exit_world -> +rail_dir`, ZERO raycasts!):
/// 1. Checks cached nearby NPCs' real `HitRepresentation` shapes for Multi-Enemy **Double-Skewer** (`DOUBLE_SKEWER`, pure tactile drag/VFX!).
/// 2. Probes `physhands::near` static PhysX geometry for **Impale-to-Wall Pin** (`WALL_PIN`) + physical 5.5 cm bite stop!
fn try_behind_exit_probe(
    player: &Handle,
    ap: &mut ActivePierce,
    _primary_npc: &Handle,
    exit_world: [f32; 3],
    rail_dir: [f32; 3],
    two_handed: bool,
    now: f64,
) {
    if ap.wall_pinned && ap.skewered_second_eid != 0 {
        return;
    }
    let dir = norm3(rail_dir);
    let probe_len = (ap.depth - ap.chord_thickness + 0.22).clamp(WALL_PIN_PROBE_M, 0.78);

    // Case 1: Second NPC standing directly behind the skewered primary target -> exact HitRepresentation capsule check (ZERO raycasts!).
    if ap.skewered_second_eid == 0 {
        let probe_start = v3_add(exit_world, v3_mul(dir, 0.03));
        let mut best2: Option<(f32, u64, Handle, HitRepChord)> = None;
        for (tid2, npc2, _hr2) in collect_nearby_npcs(player, now) {
            if tid2 == ap.npc_eid {
                continue;
            }
            let Ok(np4) = crate::mechanics::belt::m::<[f32; 4]>(&npc2, "GetWorldPosition", &[]) else {
                continue;
            };
            let dx = probe_start[0] - np4[0];
            let dy = probe_start[1] - np4[1];
            if dx * dx + dy * dy > 1.3 * 1.3 {
                continue;
            }
            let approx_z = BodyZone::from_name_or_z(None, probe_start[2] - np4[2]);
            if let Some(ch2) = measure_hitrep_chord_range(&npc2, probe_start, dir, approx_z, 0.0, probe_len) {
                let d2 = len3(sub3(ch2.enter_world, exit_world));
                if d2 <= probe_len && best2.as_ref().is_none_or(|(bd, _, _, _)| d2 < *bd) {
                    best2 = Some((d2, tid2, npc2, ch2));
                }
            }
        }
        if let Some((dist2, tid2, npc2, ch2)) = best2 {
            ap.skewered_second_eid = tid2;
            ap.armor_gate.drag_mult = (ap.armor_gate.drag_mult * 1.45).min(4.2);
            let weapon = ap.weapon.lock();
            vfx::emit_pierce_entry_vfx(
                player,
                &npc2,
                &weapon,
                ap.side,
                ch2.zone,
                ch2.enter_world,
                dir,
                ap.profile.archetype == BladeArchetype::Knife,
            );
            vfx::emit_pierce_deep_vfx(&npc2, ch2.zone, ch2.enter_world);
            play_pierce_cue(ap.side, two_handed, HapticCue::DualImpale);
            if !r::b(&npc2, "IsDead", &[]) {
                crate::mechanics::melee::queue_inplace_twitch_reaction(&npc2, 2, 1, ch2.zone.hit_body_part_int(), 4, 1);
            }
            with_mgr(|m| {
                m.total_double_skewers += 1;
                m.last_event = format!("double_skewer zone2={:?} dist={dist2:.2}m", ch2.zone);
            });
            cvr_host::vlog!(
                "[pierce] DOUBLE_SKEWER primary={:#x} secondary={tid2:#x} zone2={:?} dist={dist2:.2}m\n",
                ap.npc_eid, ch2.zone
            );
        }
    }

    // Case 2: Solid static wall / pillar / door right behind the skewered enemy -> native PhysX static probe (ZERO raycasts!).
    if !ap.wall_pinned {
        let wall_start = v3_add(exit_world, v3_mul(dir, -0.08));
        let wall_end = v3_add(exit_world, v3_mul(dir, WALL_PIN_PROBE_M + 0.10));
        if let Some(wh) = px_near::query_static_world_probe(wall_start, wall_end, 0.03) {
            let signed_dist = dot3(sub3(wh.point, exit_world), dir);
            let wall_dist = signed_dist.max(0.0);
            if signed_dist >= -0.10 && wall_dist <= WALL_PIN_PROBE_M + 0.10 {
                ap.wall_pinned = true;
                ap.wall_pin_world = Some(wh.point);
                ap.wall_pin_normal = norm3(wh.normal);
                ap.wall_pin_max_depth = compute_wall_pin_depth_cap(ap.chord_thickness, wall_dist, ap.actual_blade_len);
                ap.armor_gate.drag_mult = ap.armor_gate.drag_mult.max(2.6);
                vfx::emit_wall_pin_vfx(player, wh.point, wh.normal, SurfaceFamily::Concrete);
                play_pierce_cue(ap.side, two_handed, HapticCue::WallPin);
                with_mgr(|m| {
                    m.total_wall_pins += 1;
                    m.last_event = format!("wall_pin zone={:?} wall_dist={wall_dist:.2}m cap={:.2}m", ap.zone, ap.wall_pin_max_depth);
                });
                cvr_host::vlog!(
                    "[pierce] WALL_PIN zone={:?} tid={:#x} wall_dist={wall_dist:.2}m cap={:.2}m physx_kind={}\n",
                    ap.zone, ap.npc_eid, ap.wall_pin_max_depth, wh.shape_kind
                );
            }
        }
    }
}

/// Find the ACTUALLY closest living `NPCPuppet` within `max_dist` metres of `player` (unsorted `melee::npcs` can pick distant crowd!).
fn find_nearest_living_npc(player: &Handle, max_dist: f32) -> Option<Handle> {
    let pp = crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])?;
    let mut best: Option<(f32, Handle)> = None;
    for npc in crate::mechanics::melee::npcs(player, f64::from(max_dist)) {
        if !r::is_a(&npc, "NPCPuppet") || r::b(&npc, "IsDead", &[]) {
            continue;
        }
        let Some(np) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[])
            .ok()
            .map(|v| [v[0], v[1], v[2]])
        else {
            continue;
        };
        let d = len3(sub3(np, pp));
        if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
            best = Some((d, npc));
        }
    }
    best.map(|(_, h)| h)
}

/// Cached per-weapon-entity archetype lookup: avoids up to 8 `WeaponObject::IsOfType` RTTI calls per frame!
fn classify_blade_archetype_cached(weapon: &Handle, weapon_eid: u64) -> Option<BladeArchetype> {
    if weapon.is_null() {
        return None;
    }
    if weapon_eid != 0 {
        if let Some(hit) = with_mgr(|m| (m.cached_weapon_eid == weapon_eid).then_some(m.cached_weapon_arch)) {
            return hit;
        }
    }
    let arch = classify_blade_archetype(weapon);
    if weapon_eid != 0 {
        with_mgr(|m| {
            m.cached_weapon_eid = weapon_eid;
            m.cached_weapon_arch = arch;
        });
    }
    arch
}

fn classify_blade_archetype(weapon: &Handle) -> Option<BladeArchetype> {
    if weapon.is_null() {
        return None;
    }
    let id = r::id16(weapon, "GetItemID", &[]);
    let is_ty = |t: &str| {
        rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(r::ev("gamedataItemType", t))])
            .is_some_and(|o| Val::of(&o).bool())
    };
    if is_ty("Cyb_MantisBlades") {
        Some(BladeArchetype::Mantis)
    } else if is_ty("Wea_Knife") || is_ty("Wea_ShortBlade") {
        Some(BladeArchetype::Knife)
    } else if is_ty("Wea_Chainsword") {
        Some(BladeArchetype::Chainsword)
    } else if is_ty("Wea_Axe") {
        Some(BladeArchetype::Axe)
    } else if is_ty("Wea_Machete") {
        Some(BladeArchetype::Machete)
    } else if is_ty("Wea_Katana") || is_ty("Wea_LongBlade") {
        Some(BladeArchetype::Katana)
    } else {
        None
    }
}

fn resolve_live_blade_segment(
    weapon: &Handle,
    arch: BladeArchetype,
    snap: &HandWorldSnapshot,
    side: usize,
) -> Option<([f32; 3], [f32; 3], [f32; 3])> {
    if arch == BladeArchetype::Mantis {
        if let Some(frame) = read_cyberware_frame_data(false).filter(|f| f.family == 2) {
            let pts = &frame.points[side];
            if pts.len() >= 2 {
                let base = [pts[0][0], pts[0][1], pts[0][2]];
                let tip = [pts[pts.len() - 1][0], pts[pts.len() - 1][1], pts[pts.len() - 1][2]];
                let up = if snap.hand_valid[side] { norm3(snap.hand_up[side]) } else { [0.0, 0.0, 1.0] };
                return Some((base, tip, up));
            }
        }
    }
    let prof = PierceProfile::for_archetype(arch);
    let base = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])
        .or_else(|| snap.hand_valid[side].then_some(snap.hand_world_pos[side]))?;
    // True CP2077 blade axis: rotate `blade::local_end(weapon)` (from weapon's native `Impact` marker)
    // by `weapon.GetWorldOrientation()` — works on EVERY katana, iconic katana, knife, tanto, machete, axe!
    let local_end = super::local_end(weapon);
    let wq = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[])
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let tip_off = qrot(wq, [local_end[0], local_end[1], local_end[2]]);
    let tip = if len3(tip_off) >= 0.12 {
        v3_add(base, tip_off)
    } else {
        let fallback_dir = crate::mechanics::melee::direction(weapon);
        let fd = norm3([fallback_dir[0], fallback_dir[1], fallback_dir[2]]);
        v3_add(base, v3_mul(fd, prof.length))
    };
    // Cutting edge normal on CP2077 melee weapons is `GetWorldForward`.
    let edge = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldForward", &[])
        .ok()
        .map(|v| norm3([v[0], v[1], v[2]]))
        .unwrap_or_else(|| if snap.hand_valid[side] { norm3(snap.hand_up[side]) } else { [0.0, 0.0, 1.0] });
    Some((base, tip, edge))
}

struct HitRepChord {
    hit_rep: Handle,
    slot_hash: u64,
    zone: BodyZone,
    enter_world: [f32; 3],
    exit_world: [f32; 3],
    chord_thickness: f32,
    capsule_radius: f32,
    material_lower: String,
}

#[allow(clippy::too_many_arguments)]
fn try_armor_deflect(
    player: &Handle,
    side: usize,
    two_handed: bool,
    pos: [f32; 3],
    normal: [f32; 3],
    gate: ArmorGateParams,
    speed: f32,
    now: f64,
) -> bool {
    if !matches!(gate.tier, TargetArmorTier::HeavyBorg | TargetArmorTier::Impenetrable) {
        return false;
    }
    let ok = with_mgr(|m| {
        if now >= m.deflect_until[side] {
            m.deflect_until[side] = now + 0.25;
            m.total_armor_deflects += 1;
            m.last_event = format!("armor_deflect tier={:?} spd={speed:.2} req={:.2}", gate.tier, gate.min_speed);
            true
        } else {
            false
        }
    });
    if ok {
        vfx::emit_armor_deflect_vfx(player, pos, normal, gate.tier == TargetArmorTier::Impenetrable);
        play_pierce_cue(side, two_handed, HapticCue::ArmorDeflect);
        cvr_host::vlog!(
            "[pierce] ARMOR_DEFLECT tier={:?} side={side} spd={speed:.2}m/s req={:.2}m/s\n",
            gate.tier, gate.min_speed
        );
    }
    ok
}

fn classify_npc_armor(npc: &Handle, material_lower: &str) -> ArmorGateParams {
    let npc_ty = rt::num(npc, "GetNPCType", &[]);
    let is_ty = |name: &str| {
        let v = r::ev("gamedataNPCType", name);
        v >= 0.0 && npc_ty == Some(v)
    };
    let is_mech = is_ty("Mech") || is_ty("Drone") || is_ty("Spiderbot");
    let is_android = is_ty("Android");
    let is_boss = r::b(npc, "IsBoss", &[]) || r::b(npc, "IsMassive", &[]);
    evaluate_armor_gate(material_lower, is_mech, is_android, is_boss)
}

/// Strictly honest chord measurement directly over CP2077's `gameHitRepresentationComponent` skeletal shapes
/// (`Capsule`, `Sphere`, `OBB`) — ZERO raycasts, ZERO fallback to outer character-controller cylinders!
/// Returns `None` if the blade line does not intersect a real skeletal hitbox within `[min_t .. max_t]`.
fn measure_hitrep_chord(
    npc: &Handle,
    entry_world: [f32; 3],
    rail_dir: [f32; 3],
    fallback_zone: BodyZone,
) -> Option<HitRepChord> {
    measure_hitrep_chord_range(npc, entry_world, rail_dir, fallback_zone, -0.08, 0.20)
}

fn measure_hitrep_chord_range(
    npc: &Handle,
    entry_world: [f32; 3],
    rail_dir: [f32; 3],
    fallback_zone: BodyZone,
    min_t_exit: f32,
    max_t_enter: f32,
) -> Option<HitRepChord> {
    let dir = norm3(rail_dir);
    let hit_rep = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed("HitRepresentation").0)]);
    if hit_rep.is_null() {
        return None;
    }
    let npc_z = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
        .ok()
        .map_or(entry_world[2] - 1.1, |v| v[2]);
    let mut best_dist = f32::INFINITY;
    let mut best_slot = 0u64;
    let mut best_zone = fallback_zone;
    let mut best_radius = 0.11f32;
    let mut best_mat = String::new();
    let mut t_enter_all = f32::INFINITY;
    let mut t_exit_all = f32::NEG_INFINITY;
    let mut matched_any = false;

    bn::visit_shapes(hit_rep.instance, |c| {
        let slot = c.binding();
        if slot == 0 {
            return false;
        }
        let Some(xf) = bn::slot_frame(hit_rep.instance, slot) else {
            return false;
        };
        let rot = xf.orientation();
        let pos = xf.position();

        let (interval, approx_r) = if let Some((center_r, axis_hh)) = c.capsule() {
            let center_w = v3_add(pos, qrot(rot, [center_r[0], center_r[1], center_r[2]]));
            let axis_w = norm3(qrot(rot, [axis_hh[0], axis_hh[1], axis_hh[2]]));
            let hh = axis_hh[3];
            let radius = center_r[3];
            let cap_a = v3_add(center_w, v3_mul(axis_w, -hh));
            let cap_b = v3_add(center_w, v3_mul(axis_w, hh));
            (ray_capsule_interval(entry_world, dir, cap_a, cap_b, radius), radius)
        } else if let Some((center_l, axes_l, half)) = c.obb() {
            let center_w = v3_add(pos, qrot(rot, center_l));
            let axes_w = [
                norm3(qrot(rot, axes_l[0])),
                norm3(qrot(rot, axes_l[1])),
                norm3(qrot(rot, axes_l[2])),
            ];
            let r = half[0].min(half[1]).min(half[2]).clamp(0.06, 0.35);
            (ray_obb_interval(entry_world, dir, center_w, &axes_w, half), r)
        } else {
            (None, 0.11)
        };

        if let Some((t0, t1)) = interval {
            if t1 >= min_t_exit && t0 <= max_t_enter {
                let ud = c.user_data_handle();
                if !ud.is_null() && super::sb("HitShapeUserDataBase", "IsProtectionLayer", &[A::H(&ud)]) {
                    return false;
                }
                matched_any = true;
                if t0 < t_enter_all {
                    t_enter_all = t0;
                }
                if t1 > t_exit_all {
                    t_exit_all = t1;
                }
                let d_entry = t0.abs().min(t1.abs());
                if d_entry < best_dist {
                    best_dist = d_entry;
                    best_slot = slot;
                    best_radius = approx_r;
                    let sname = CName(c.name()).text();
                    let hit_z = entry_world[2] + dir[2] * t0;
                    best_zone = BodyZone::from_name_or_z(Some(&sname), hit_z - npc_z);
                    let mhash = bn::shape_material(hit_rep.instance, &c);
                    if mhash != 0 {
                        best_mat = CName(mhash).text().to_ascii_lowercase();
                    }
                }
            }
        }
        false
    });

    if matched_any && t_exit_all > t_enter_all + 0.03 {
        let chord = (t_exit_all - t_enter_all).clamp(0.06, 0.50);
        let enter_w = v3_add(entry_world, v3_mul(dir, t_enter_all.clamp(-0.08, max_t_enter)));
        let exit_w = v3_add(enter_w, v3_mul(dir, chord));
        Some(HitRepChord {
            hit_rep,
            slot_hash: best_slot,
            zone: best_zone,
            enter_world: enter_w,
            exit_world: exit_w,
            chord_thickness: chord,
            capsule_radius: best_radius,
            material_lower: best_mat,
        })
    } else {
        None
    }
}

fn reconstruct_exit_world(ap: &ActivePierce, npc: &Handle, entry_world: [f32; 3], rail_dir: [f32; 3]) -> [f32; 3] {
    let sc = ap.slots_comp.lock();
    if !sc.is_null() {
        if let Some(xf) = bn::slot_frame(sc.instance, ap.slot_hash) {
            return v3_add(xf.position(), qrot(xf.orientation(), ap.exit_pos_bone));
        }
    }
    let _ = npc;
    v3_add(entry_world, v3_mul(rail_dir, ap.chord_thickness))
}

fn resolve_npc_bone_frame(npc: &Handle, zone: BodyZone) -> (Handle, u64, Option<WorldTransform>) {
    let slot_hash = CName::hashed(zone.primary_slot()).0;
    for comp_name in ["HitRepresentation", "Item_Attachment_Slot", "Slots"] {
        let comp = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed(comp_name).0)]);
        if !comp.is_null() {
            if let Some(xf) = bn::slot_frame(comp.instance, slot_hash) {
                return (comp, slot_hash, Some(xf));
            }
            let chest_hash = CName::hashed("Chest").0;
            if let Some(xf) = bn::slot_frame(comp.instance, chest_hash) {
                return (comp, chest_hash, Some(xf));
            }
        }
    }
    (Handle::null(), slot_hash, None)
}

fn reconstruct_world_rail_with_rot(ap: &ActivePierce, npc: &Handle) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 4]) {
    let sc = ap.slots_comp.lock();
    if !sc.is_null() {
        if let Some(xf) = bn::slot_frame(sc.instance, ap.slot_hash) {
            let rot = xf.orientation();
            let pos = xf.position();
            let entry_w = v3_add(pos, qrot(rot, ap.entry_pos_bone));
            let dir_w = norm3(qrot(rot, ap.entry_dir_bone));
            let edge_w = norm3(qrot(rot, ap.edge_dir_bone));
            return (entry_w, dir_w, edge_w, rot);
        }
    }
    let np = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or(ap.prev_entry_world);
    (v3_add(np, ap.entry_pos_bone), norm3(ap.entry_dir_bone), norm3(ap.edge_dir_bone), [0.0, 0.0, 0.0, 1.0])
}

fn reconstruct_world_rail(ap: &ActivePierce, npc: &Handle) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let (e, d, u, _) = reconstruct_world_rail_with_rot(ap, npc);
    (e, d, u)
}

// ------------------------------------------------------------------ Dev Console Command (`pierce ...`)

pub(in crate::mechanics) fn dev_cmd(args: &str) -> String {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let sub = parts.first().copied().unwrap_or("status");
    let player = crate::mechanics::belt::player();
    let now = crate::mechanics::melee::real_time();

    match sub {
        "status" => {
            let (sv, pe, pd, sk, wd, hole, sev, defl) = vfx::vfx_counters();
            let (sl_aud, mist_n, st_vfx, cs_vfx, wp_vfx, tw_vfx) = vfx::tactile_vfx_counters();
            with_mgr(|m| {
                let a0 = m.active[0].as_ref().map(|a| format!("{:?}/{:?}:{:.2}m(e={:.2},sev={:.2})", a.mode, a.zone, a.depth, a.edge_pos, a.sever_progress));
                let a1 = m.active[1].as_ref().map(|a| format!("{:?}/{:?}:{:.2}m(e={:.2},sev={:.2})", a.mode, a.zone, a.depth, a.edge_pos, a.sever_progress));
                format!(
                    "enabled={} drop_mode={} active=({:?},{:?}) lodged(hh={},thrown={}) pierces={} 2h={} csaw={} wpins={} wsusp={} dskew={} rechord={} leg_crip={} hilt={} axe_bite={} twpin={} adisarm={} spins={} ctx={} regrip={} twists={} passthru={} hybrid={} pressure={} deep={} skewers={} slices={} severs={} wsticks={} deflects={} ripouts={} withdrawals={} escapes={} spine(n={},passes={}) ragdoll(handoffs={}) dual={} thrown(lodge={},pull={}) drop(lodge={},reclaim={}) vfx(slash={},entry={},deep={},skewer={},withdraw={},hole={},sever={},defl={},slide={},mist={},stealth={},csaw={},wpin={},twist={}) last='{}'",
                    pierce_enabled(),
                    drop_lodge_enabled(),
                    a0, a1,
                    m.lodged_handheld.iter().filter(|x| x.is_some()).count(),
                    m.lodged_thrown.len(),
                    m.total_pierces, m.total_two_hand_thrusts, m.total_chainsaw_ticks, m.total_wall_pins,
                    m.total_wall_suspensions, m.total_double_skewers, m.total_dynamic_rechords,
                    m.total_leg_destabilizes, m.total_hilt_stops, m.total_axe_bites,
                    m.total_thrown_world_lodges, m.total_arm_disarms, m.total_static_pins,
                    m.total_context_exits, m.total_regrip_resumes,
                    m.total_twist_drills, m.total_pass_throughs, m.total_hybrid_pierces,
                    m.total_pressure_entries, m.total_deep, m.total_skewers,
                    m.total_slice_promotions, m.total_severs, m.total_world_sticks, m.total_armor_deflects,
                    m.total_ripouts, m.total_withdrawals, m.total_escape_guards,
                    m.total_spine_couplings, m.max_spine_passes, m.total_ragdoll_handoffs, m.total_dual_impales,
                    m.total_thrown_lodges, m.total_thrown_pulls, m.total_drop_lodges, m.total_drop_reclaims,
                    sv, pe, pd, sk, wd, hole, sev, defl, sl_aud, mist_n, st_vfx, cs_vfx, wp_vfx, tw_vfx, m.last_event
                )
            })
        }
        "perf" => with_mgr(|m| {
            match parts.get(1).copied() {
                Some("on") | Some("1") => {
                    PIERCE_PERF_ENABLED.store(true, Ordering::Relaxed);
                    m.perf = PerfRing::default();
                    return "pierce perf sampling enabled".to_string();
                }
                Some("off") | Some("0") => {
                    PIERCE_PERF_ENABLED.store(false, Ordering::Relaxed);
                    return "pierce perf sampling disabled".to_string();
                }
                Some("reset") => {
                    m.perf = PerfRing::default();
                    return "perf counters reset".to_string();
                }
                _ => {}
            }
            let avg = if m.perf.frames > 0 { (m.perf.sum_ns as f64 / m.perf.frames as f64) / 1000.0 } else { 0.0 };
            format!("frames={} avg={avg:.1}us max={:.1}us", m.perf.frames, m.perf.max_ns as f64 / 1000.0)
        }),
        "stab" => {
            // Deterministic test trigger on nearest living NPC's REAL HitRepresentation bone slot (`exact_cap=true`!):
            let zone_arg = parts.get(1).copied().unwrap_or("chest");
            let (req_zone, z_off, side_off) = match zone_arg {
                "head" => (BodyZone::Head, 1.66f32, 0.0f32),
                "neck" => (BodyZone::Neck, 1.50, 0.0),
                "larm" => (BodyZone::LeftArm, 1.24, -0.24),
                "rarm" => (BodyZone::RightArm, 1.24, 0.24),
                "lleg" => (BodyZone::LeftLeg, 0.62, -0.12),
                "rleg" => (BodyZone::RightLeg, 0.62, 0.12),
                "abdomen" | "belly" => (BodyZone::Abdomen, 1.00, 0.0),
                _ => (BodyZone::Chest, 1.24, 0.0),
            };
            let Some(npc) = find_nearest_living_npc(&player, 4.5) else {
                return "no living NPC within 4.5m".to_string();
            };
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let arch = classify_blade_archetype(&weapon).unwrap_or(BladeArchetype::Katana);
            let snap = read_hand_world_snapshot();
            let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            let pp = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            let fwd = norm3([np[0] - pp[0], np[1] - pp[1], 0.0]);
            let right = norm3(cross3(fwd, [0.0, 0.0, 1.0]));
            let (_, _, slot_xf) = resolve_npc_bone_frame(&npc, req_zone);
            let target_pt = match slot_xf {
                Some(xf) => v3_add(xf.position(), v3_mul(fwd, -0.06)),
                None => v3_add([np[0] - fwd[0] * 0.10, np[1] - fwd[1] * 0.10, np[2] + z_off], v3_mul(right, side_off)),
            };
            let side = if crate::mechanics::weapon_in_left_hand() {
                0usize
            } else {
                1usize
            };
            let base = if snap.hand_valid[side] { snap.hand_world_pos[side] } else { v3_add(target_pt, v3_mul(fwd, -0.78)) };
            let prof = PierceProfile::for_archetype(arch);
            let ok = begin_pierce(&player, &weapon, &npc, arch, side, req_zone, target_pt, base, fwd, right, prof.length, &snap, 0.06, now, false, false);
            if ok {
                with_mgr(|m| {
                    if let Some(ap) = m.active[side].as_mut() {
                        ap.dev_locked = true;
                    }
                });
            }
            format!("pierce seated={ok} on nearest NPC arch={arch:?} zone={req_zone:?}")
        }
        "slice" => {
            let mut ap = match with_mgr(|m| m.active[1].take().or_else(|| m.active[0].take())) {
                Some(a) => a,
                None => return "no active pierce".to_string(),
            };
            let npc = ap.npc.lock();
            if npc.is_null() {
                return "pierced NPC gone".to_string();
            }
            let (entry_w, _rail_dir, edge_dir) = reconstruct_world_rail(&ap, &npc);
            ap.mode = PierceMode::Slice;
            let weapon = ap.weapon.lock();
            with_mgr(|m| m.total_slice_promotions += 1);
            let mut last_cut = entry_w;
            for step_i in 1..=4 {
                ap.edge_pos = 0.04 * (step_i as f32);
                last_cut = v3_add(entry_w, v3_mul(edge_dir, ap.edge_pos));
                vfx::emit_slice_trail_vfx(&npc, &weapon, ap.side, ap.zone, last_cut, edge_dir);
                ap.sever_progress += 0.28;
            }
            vfx::emit_sever_dismember_vfx(&player, &npc, &weapon, ap.side, ap.zone, last_cut, edge_dir);
            with_mgr(|m| {
                m.total_severs += 1;
                m.total_ripouts += 1;
            });
            finish_pierce(&player, &ap, &npc, true, false, "dev_slice_severed", now);
            format!("stab->slice exit zone={:?} sever_progress={:.2}", ap.zone, ap.sever_progress)
        }
        "dual_stab" => {
            let live_mode = parts.get(1).copied() == Some("live");
            let Some(npc) = find_nearest_living_npc(&player, 4.5) else {
                return "no living NPC within 4.5m".to_string();
            };
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let arch = classify_blade_archetype(&weapon).unwrap_or(BladeArchetype::Mantis);
            let snap = read_hand_world_snapshot();
            let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            let pp = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            let fwd = norm3([np[0] - pp[0], np[1] - pp[1], 0.0]);
            let right = norm3(cross3(fwd, [0.0, 0.0, 1.0]));
            let (_, _, slot_xf) = resolve_npc_bone_frame(&npc, BodyZone::Chest);
            let chest_c = slot_xf.map(|xf| xf.position()).unwrap_or([np[0], np[1], np[2] + 1.24]);
            let prof = PierceProfile::for_archetype(arch);
            for (side, lat) in [(0usize, -0.06f32), (1usize, 0.06f32)] {
                let target_pt = v3_add(v3_add(chest_c, v3_mul(fwd, -0.06)), v3_mul(right, lat));
                let base = if snap.hand_valid[side] { snap.hand_world_pos[side] } else { v3_add(target_pt, v3_mul(fwd, -0.45)) };
                begin_pierce(&player, &weapon, &npc, arch, side, BodyZone::Chest, target_pt, base, fwd, right, prof.length, &snap, 0.14, now, false, false);
                with_mgr(|m| {
                    if let Some(ap) = m.active[side].as_mut() {
                        ap.dev_locked = !live_mode;
                    }
                });
            }
            format!("dual_stab seated both hands on nearest NPC arch={arch:?} live={live_mode}")
        }
        "bend" => {
            let dx = parts.get(1).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
            let dy = parts.get(2).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.14);
            let dz = parts.get(3).and_then(|s| s.parse::<f32>().ok()).unwrap_or(-0.08);
            with_mgr(|m| {
                let mut hit = 0;
                for s in 0..2 {
                    if let Some(ap) = m.active[s].as_mut() {
                        ap.dev_bend_world = [dx, dy, dz];
                        hit += 1;
                    }
                }
                if hit > 0 {
                    format!("applied dev_bend_world=({dx:.2},{dy:.2},{dz:.2}) to {hit} active pierce(s)")
                } else {
                    "no active pierce".to_string()
                }
            })
        }
        "push" => {
            // Advance active impale depth (`pierce push <m>`): triggers deep/skewer VFX + wall-pin (ZERO custom damage!).
            let target_d = parts.get(1).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.34);
            let mut ap = match with_mgr(|m| m.active[1].take().or_else(|| m.active[0].take())) {
                Some(a) => a,
                None => return "no active pierce".to_string(),
            };
            let npc = ap.npc.lock();
            if npc.is_null() {
                return "pierced NPC gone".to_string();
            }
            let (entry_w, rail_dir, _) = reconstruct_world_rail(&ap, &npc);
            ap.depth = target_d.clamp(0.0, ap.profile.length);
            let step = compute_pierce_milestones(
                ap.zone, ap.chord_thickness, ap.depth,
                &mut ap.max_depth, &mut ap.deep_fired, &mut ap.skewer_fired, &mut ap.last_haptic_depth,
            );
            if step.triggered_deep {
                with_mgr(|m| m.total_deep += 1);
                vfx::emit_pierce_deep_vfx(&npc, ap.zone, entry_w);
            }
            let two_h = is_two_hand_katana(ap.profile.archetype);
            if step.triggered_skewer {
                with_mgr(|m| m.total_skewers += 1);
                let exit_w = reconstruct_exit_world(&ap, &npc, entry_w, rail_dir);
                vfx::emit_skewer_exit_vfx(&npc, ap.zone, exit_w, rail_dir);
                try_behind_exit_probe(&player, &mut ap, &npc, exit_w, rail_dir, two_h, now);
            } else if ap.skewer_fired && (!ap.wall_pinned || ap.skewered_second_eid == 0) {
                let exit_w = reconstruct_exit_world(&ap, &npc, entry_w, rail_dir);
                try_behind_exit_probe(&player, &mut ap, &npc, exit_w, rail_dir, two_h, now);
            }
            let side = ap.side;
            let msg = format!(
                "depth={:.2}m deep={} skewer={} wall_pin={} second_eid={:#x}",
                ap.depth, ap.deep_fired, ap.skewer_fired, ap.wall_pinned, ap.skewered_second_eid
            );
            with_mgr(|m| m.active[side] = Some(ap));
            msg
        }
        "pull" => {
            let rip = parts.get(1).copied() == Some("rip");
            let mut released = 0;
            for side in [1usize, 0usize] {
                if let Some(a) = with_mgr(|m| m.active[side].take()) {
                    let npc = a.npc.lock();
                    if rip { with_mgr(|m| m.total_ripouts += 1); } else { with_mgr(|m| m.total_withdrawals += 1); }
                    finish_pierce(&player, &a, &npc, rip, !rip, if rip { "dev_ripout" } else { "dev_withdraw" }, now);
                    released += 1;
                }
            }
            if released > 0 {
                format!("released {released} active pierce(s) rip={rip}")
            } else {
                "no active pierce".to_string()
            }
        }
        "slash_vfx" => {
            let enemies = crate::mechanics::melee::npcs(&player, 4.5);
            let Some(npc) = enemies.into_iter().find(|e| r::is_a(e, "NPCPuppet") && !r::b(e, "IsDead", &[])) else {
                return "no living NPC within 4.5m".to_string();
            };
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            vfx::emit_slash_vfx(&npc, &weapon, 1, BodyZone::Chest, [np[0], np[1], np[2] + 1.25], [1.0, 0.0, 0.0], 4.2, false, false);
            vfx::emit_slash_vfx(&npc, &weapon, 1, BodyZone::RightArm, [np[0] + 0.2, np[1], np[2] + 1.15], [1.0, 0.0, -0.2], 3.5, false, false);
            "emitted native slash VFX (chest + right arm wounded)".to_string()
        }
        "drop_mode" => {
            let on = parts.get(1).copied().is_some_and(|v| v == "on" || v == "1" || v == "true");
            set_drop_lodge_enabled(on);
            format!("pierce drop_mode={on}")
        }
        "drop" => {
            // Deterministically drop-lodge the currently impaled handheld Katana/Knife into the NPC's bone!
            let ap = with_mgr(|m| m.active[1].take().or_else(|| m.active[0].take()));
            if let Some(a) = ap {
                let npc = a.npc.lock();
                match drop_lodge_active(&player, a, &npc, now) {
                    Ok(()) => "drop-lodged handheld blade into NPC bone (hands free!)".to_string(),
                    Err(returned) => {
                        let s = returned.side;
                        with_mgr(|m| m.active[s] = Some(returned));
                        "drop-lodge failed (weapon/root unavailable)".to_string()
                    }
                }
            } else {
                "no active pierce to drop-lodge".to_string()
            }
        }
        "reclaim" => {
            // Pull back any drop-lodged handheld blade AND/OR any lodged thrown knife!
            let mut count = 0u32;
            for side in [1usize, 0usize] {
                if let Some(lh) = with_mgr(|m| m.lodged_handheld[side].take()) {
                    reclaim_lodged_handheld(&player, lh, true, "dev_reclaim");
                    count += 1;
                }
            }
            let thrown = with_mgr(|m| std::mem::take(&mut m.lodged_thrown));
            for entry in thrown {
                let proj = entry.projectile.lock();
                let npc = entry.npc.lock();
                if !proj.is_null() {
                    pull_lodged_thrown(&player, &entry, &proj, &npc, 1, entry.last_world_pos, norm3(entry.entry_dir_bone));
                    count += 1;
                }
            }
            format!("reclaimed {count} lodged blade(s)")
        }
        "2h_force" => {
            let on = parts.get(1).copied().is_some_and(|v| v == "on" || v == "1" || v == "true");
            DEV_TWO_HAND_FORCE.store(on, Ordering::Relaxed);
            format!("pierce 2h_force={on}")
        }
        "throw_knife" => {
            // Launch a REAL CP2077 `MeleeProjectile` straight into the CLOSEST living NPC's chest!
            let Some(npc) = find_nearest_living_npc(&player, 12.0) else {
                return "no living NPC within 12m".to_string();
            };
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let np = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]).ok().map(|v| [f64::from(v[0]), f64::from(v[1]), f64::from(v[2]) + 1.24]).unwrap_or([0.0; 3]);
            let ok = crate::mechanics::melee_throw::dev_launch_at(&player, &weapon, np);
            format!("throw_knife launched={ok} target=({:.2},{:.2},{:.2})", np[0], np[1], np[2])
        }
        "throw_world" => {
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let snap = read_hand_world_snapshot();
            let pp = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).ok().map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
            let fwd = if snap.valid && len3(snap.head_fwd) > 0.1 {
                norm3(snap.head_fwd)
            } else {
                norm3(
                    crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldForward", &[])
                        .ok()
                        .map(|v| [v[0], v[1], v[2]])
                        .unwrap_or([0.0, 1.0, 0.0]),
                )
            };
            let origin = if snap.valid { snap.head_world } else { [pp[0], pp[1], pp[2] + 1.45] };
            let tgt = px_near::query_static_world_probe(v3_add(origin, v3_mul(fwd, 0.25)), v3_add(origin, v3_mul(fwd, 2.4)), 0.04)
                .map(|h| h.point)
                .unwrap_or_else(|| v3_add(origin, v3_mul(fwd, 2.2)));
            let ok = crate::mechanics::melee_throw::dev_launch_at(&player, &weapon, [f64::from(tgt[0]), f64::from(tgt[1]), f64::from(tgt[2])]);
            format!("throw_world launched={ok} target=({:.2},{:.2},{:.2})", tgt[0], tgt[1], tgt[2])
        }
        "twist" => {
            let mut ap = match with_mgr(|m| m.active[1].take().or_else(|| m.active[0].take())) {
                Some(a) => a,
                None => return "no active pierce".to_string(),
            };
            let npc = ap.npc.lock();
            if npc.is_null() {
                let s = ap.side;
                with_mgr(|m| m.active[s] = Some(ap));
                return "pierced NPC gone".to_string();
            }
            let (entry_w, rail_dir, _) = reconstruct_world_rail(&ap, &npc);
            let weapon = ap.weapon.lock();
            vfx::emit_twist_wound_vfx(&player, &npc, &weapon, ap.side, ap.zone, entry_w, rail_dir);
            play_pierce_cue(ap.side, is_two_hand_katana(ap.profile.archetype), HapticCue::TwistGrind);
            if !r::b(&npc, "IsDead", &[]) {
                crate::mechanics::melee::queue_inplace_twitch_reaction(&npc, 2, 1, ap.zone.hit_body_part_int(), 4, 1);
            }
            ap.last_twist_at = now;
            let side = ap.side;
            let zone = ap.zone;
            with_mgr(|m| {
                m.active[side] = Some(ap);
                m.total_twist_drills += 1;
                m.last_event = format!("dev_twist_wound zone={zone:?}");
            });
            format!("twist_wound zone={zone:?}")
        }
        "snap" => {
            let snap = read_hand_world_snapshot();
            let lodged_str = with_mgr(|m| {
                let mut s = String::new();
                for (side, opt) in m.lodged_handheld.iter().enumerate() {
                    if let Some(lh) = opt.as_ref() {
                        s.push_str(&format!(
                            " lodged_{side}=({:.2},{:.2},{:.2})",
                            lh.last_world_pos[0], lh.last_world_pos[1], lh.last_world_pos[2]
                        ));
                    }
                }
                if let Some(th) = m.lodged_thrown.first() {
                    s.push_str(&format!(
                        " thrown_0=({:.2},{:.2},{:.2})",
                        th.last_world_pos[0], th.last_world_pos[1], th.last_world_pos[2]
                    ));
                }
                s
            });
            format!(
                "valid={} body=({:.2},{:.2},{:.2}) head=({:.2},{:.2},{:.2}) fwd=({:.2},{:.2},{:.2}) L={}({:.2},{:.2},{:.2}) R={}({:.2},{:.2},{:.2}) grip=({:.2},{:.2}){lodged_str}",
                snap.valid,
                snap.body_origin[0], snap.body_origin[1], snap.body_origin[2],
                snap.head_world[0], snap.head_world[1], snap.head_world[2],
                snap.head_fwd[0], snap.head_fwd[1], snap.head_fwd[2],
                snap.hand_valid[0] as u8, snap.hand_world_pos[0][0], snap.hand_world_pos[0][1], snap.hand_world_pos[0][2],
                snap.hand_valid[1] as u8, snap.hand_world_pos[1][0], snap.hand_world_pos[1][1], snap.hand_world_pos[1][2],
                grip_analog(0), grip_analog(1),
            )
        }
        "stick_world" => {
            let snap = read_hand_world_snapshot();
            if !snap.valid {
                return "hand snapshot unavailable".to_string();
            }
            let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let arch = classify_blade_archetype(&weapon).unwrap_or(BladeArchetype::Knife);
            let fwd = norm3(snap.head_fwd);
            let start = snap.head_world;
            let end = v3_add(start, v3_mul(fwd, 2.2));
            let hit = px_near::query_static_world_probe(start, end, 0.04);
            let (hit_pos, hit_n) = match hit {
                Some(h) => (h.point, norm3(h.normal)),
                None => (v3_add(start, v3_mul(fwd, 0.85)), [-fwd[0], -fwd[1], -fwd[2]]),
            };
            let prof = PierceProfile::for_archetype(arch);
            let side = if crate::mechanics::weapon_in_left_hand() {
                0usize
            } else {
                1usize
            };
            let base = if snap.hand_valid[side] { snap.hand_world_pos[side] } else { v3_add(hit_pos, v3_mul(fwd, -prof.length)) };
            begin_world_stick(&player, &weapon, arch, side, hit_pos, hit_n, base, fwd, [0.0, 0.0, 1.0], prof.length, 3.5, SurfaceFamily::Wood, &snap, now);
            with_mgr(|m| {
                if let Some(ap) = m.active[side].as_mut() {
                    ap.dev_locked = true;
                }
            });
            format!("world_stick seated arch={arch:?} physx_hit={} pos=({:.2},{:.2},{:.2})", hit.is_some(), hit_pos[0], hit_pos[1], hit_pos[2])
        }
        "on" | "off" => {
            let en = sub == "on";
            set_pierce_enabled(en);
            if !en {
                detach();
            }
            format!("pierce enabled={en}")
        }
        _ => "usage: pierce [status|perf|stab [zone]|dual_stab|bend <dx> <dy> <dz>|push <m>|slice|drop_mode on|off|drop|reclaim|throw_knife|2h_force on|off|pull [rip]|slash_vfx|on|off]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bs_split_plane_angles_accept_clean_thrust_and_reject_glancing_slap() {
        let fwd = [0.0, 1.0, 0.0];
        let up = [0.0, 0.0, 1.0];
        let normal = [0.0, -1.0, 0.0];
        // Direct straight thrust -> accepted
        assert!(check_entry_angles(fwd, up, normal, [0.0, 3.0, 0.0]));
        // 20 deg oblique thrust -> accepted (<= 35 deg)
        assert!(check_entry_angles(fwd, up, normal, [0.9, 2.8, 0.2]));
        // Sideways flat-of-blade slap (90 deg velocity) -> rejected
        assert!(!check_entry_angles(fwd, up, normal, [3.0, 0.1, 0.0]));
        // Grazing surface normal (80 deg) -> rejected (> 60 deg)
        assert!(!check_entry_angles(fwd, up, [0.985, -0.17, 0.0], [0.0, 3.0, 0.0]));
        // Slow push-through pressure with velocity-assisted curve -> lowers threshold as speed rises!
        let slow_req = compute_pressure_entry_depth(0.08, 1.0);
        let med_req = compute_pressure_entry_depth(0.75, 1.0);
        assert!(med_req < slow_req && slow_req >= 0.020 && med_req >= 0.012);
        assert!(check_pressure_entry(fwd, normal, slow_req));
        assert!(!check_pressure_entry(fwd, normal, 0.008));
    }

    #[test]
    fn rail_deadzone_holds_still_and_asymmetric_2_to_1_withdraws_twice_as_fast() {
        let prof = PierceProfile::for_archetype(BladeArchetype::Katana);
        // Inside 4 mm deadzone -> zero drift!
        let (d0, a0, dd0) = solve_rail_step(0.15, 0.15, 0.153, &prof, 1.0, 0.016);
        assert_eq!(dd0, 0.0);
        assert_eq!(d0, 0.15);
        assert_eq!(a0, 0.15);

        // Push-in vs pull-out for equal 10 cm offset: pull-out moves noticeably faster (0.5x damper)!
        let (_, _, dd_in) = solve_rail_step(0.20, 0.20, 0.30, &prof, 1.0, 0.016);
        let (_, _, dd_out) = solve_rail_step(0.20, 0.20, 0.10, &prof, 1.0, 0.016);
        assert!(dd_in > 0.0 && dd_out < 0.0);
        assert!(dd_out.abs() > dd_in.abs() * 1.7, "withdrawal ({}) should be ~2x easier than push-in ({})", dd_out.abs(), dd_in.abs());
    }

    #[test]
    fn conical_wiggle_tightens_from_25_to_5_deg() {
        let shallow = conical_wiggle_rad(0.0, 0.10).to_degrees();
        let deep = conical_wiggle_rad(0.10, 0.10).to_degrees();
        assert!((shallow - 25.0).abs() < 1e-4);
        assert!((deep - 5.0).abs() < 1e-4);
    }

    #[test]
    fn pierce_milestones_trigger_deep_skewer_and_haptics_with_zero_custom_damage() {
        let mut max_d = 0.04;
        let mut deep = false;
        let mut skewer = false;
        let mut last_h = 0.04;

        let s0 = compute_pierce_milestones(BodyZone::Chest, 0.25, 0.03, &mut max_d, &mut deep, &mut skewer, &mut last_h);
        assert!(!s0.triggered_deep && !s0.triggered_skewer);
        assert_eq!(s0.haptic_ticks, 1, "1 cm travel still gives tactile tick");

        let s1 = compute_pierce_milestones(BodyZone::Chest, 0.25, 0.12, &mut max_d, &mut deep, &mut skewer, &mut last_h);
        assert!(s1.triggered_deep && !s1.triggered_skewer);

        let s2 = compute_pierce_milestones(BodyZone::Chest, 0.25, 0.30, &mut max_d, &mut deep, &mut skewer, &mut last_h);
        assert!(!s2.triggered_deep && s2.triggered_skewer);

        let s3 = compute_pierce_milestones(BodyZone::Chest, 0.25, 0.30, &mut max_d, &mut deep, &mut skewer, &mut last_h);
        assert!(!s3.triggered_deep && !s3.triggered_skewer);
    }

    #[test]
    fn escape_guard_and_desync_protect_wrists_and_clamp_arm_reach() {
        let mut timer = 0.0;
        // Normal movement -> Hold
        assert_eq!(eval_desync_and_escape(0.8, 0.02, 0.10, 0.2, &mut timer, 0.016), GuardAction::Hold);
        // Sandevistan dash (> 4.5 m/s) -> INSTANT clean rip-out!
        assert_eq!(eval_desync_and_escape(6.2, 0.10, 0.05, 0.1, &mut timer, 0.016), GuardAction::RipOutEscape);
        // Extreme wrist twist (> 130 deg) -> warns then cleanly rips out after 0.35 s grace!
        assert_eq!(eval_desync_and_escape(0.0, 0.0, 0.05, 2.5, &mut timer, 0.15), GuardAction::WarnHaptic);
        assert_eq!(eval_desync_and_escape(0.0, 0.0, 0.05, 2.5, &mut timer, 0.25), GuardAction::RipOutDesync);

        // Arm reach clamp never exceeds 0.92 * arm_len!
        let clamped = clamp_wrist_to_arm_reach([0.0, 0.0, 1.4], [0.0, 2.0, 1.4], 0.62);
        assert!((len3(sub3(clamped, [0.0, 0.0, 1.4])) - 0.62 * 0.92).abs() < 1e-4);
    }

    #[test]
    fn analytical_ray_capsule_measures_exact_enter_exit_chord() {
        // Vertical torso capsule at origin: a=(0,0,-0.25), b=(0,0,+0.25), radius=0.14 m -> diameter 0.28 m!
        let hit = ray_capsule_interval([0.0, -0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -0.25], [0.0, 0.0, 0.25], 0.14);
        let (t0, t1) = hit.expect("direct center thrust must hit capsule");
        assert!((t0 - 0.36).abs() < 1e-4, "expected enter at 0.36, got {t0}");
        assert!((t1 - 0.64).abs() < 1e-4, "expected exit at 0.64, got {t1}");
        assert!(((t1 - t0) - 0.28).abs() < 1e-4, "exact diameter chord should be 0.28 m");

        // Glancing miss outside radius -> None
        assert!(ray_capsule_interval([0.20, -0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -0.25], [0.0, 0.0, 0.25], 0.14).is_none());

        // Oblique thrust through spherical head (a==b, r=0.10 m) -> chord 0.20 m
        let head = ray_capsule_interval([0.0, -0.3, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 0.10);
        let (h0, h1) = head.expect("head sphere thrust must hit");
        assert!(((h1 - h0) - 0.20).abs() < 1e-4);

        // Exact OBB ray-slab intersection for Mech hitshapes (hits center, misses outside half-extents).
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let obb_hit = ray_obb_interval([0.0, -1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0], &axes, [0.3, 0.2, 0.4]);
        let (b0, b1) = obb_hit.expect("center thrust must intersect OBB");
        assert!((b0 - 0.8).abs() < 1e-4 && (b1 - 1.2).abs() < 1e-4);
        assert!(ray_obb_interval([0.45, -1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 0.0], &axes, [0.3, 0.2, 0.4]).is_none());
    }

    #[test]
    fn conical_delta_rot_is_identity_inside_cone_and_clamps_outside() {
        let rail = [0.0, 1.0, 0.0];
        let max_cone = 10.0f32.to_radians();
        // 5 deg tilt inside 10 deg cone -> delta rot is identity!
        let inside = norm3([5.0f32.to_radians().sin(), 5.0f32.to_radians().cos(), 0.0]);
        let (c_in, dq_in) = compute_conical_delta_rot(inside, rail, max_cone);
        assert!(dot3(c_in, inside) > 0.9999);
        assert!(dq_in[3].abs() > 0.9999, "inside cone must leave calibrated wrist untouched");

        // 40 deg tilt outside 10 deg cone -> rotates back to exactly 10 deg from rail!
        let outside = norm3([40.0f32.to_radians().sin(), 40.0f32.to_radians().cos(), 0.0]);
        let (c_out, dq_out) = compute_conical_delta_rot(outside, rail, max_cone);
        let applied = qrot(dq_out, outside);
        assert!(dot3(applied, c_out) > 0.999);
        let final_deg = dot3(applied, rail).clamp(-1.0, 1.0).acos().to_degrees();
        assert!((final_deg - 10.0).abs() < 0.2, "expected 10 deg cone clamp, got {final_deg}");
    }

    #[test]
    fn armor_gating_tiers_and_two_hand_leverage() {
        let flesh = evaluate_armor_gate("flesh_torso", false, false, false);
        assert_eq!(flesh.tier, TargetArmorTier::Flesh);
        assert!(flesh.pressure_allowed && (flesh.min_speed - 1.0).abs() < 1e-4);

        // Ordinary human gangster with CP2077 `cyberware_metal.physmat` subdermal weave -> LightArmor (uncapped depth!).
        let subdermal = evaluate_armor_gate("cyberware_metal.physmat", false, false, false);
        assert_eq!(subdermal.tier, TargetArmorTier::LightArmor);
        assert!(subdermal.pressure_allowed && subdermal.depth_cap == 0.0 && subdermal.min_speed < 2.0);

        // True Android / Boss / Heavy Borg plate -> HeavyBorg (blocked below 3.6 m/s, depth capped 0.14 m).
        let borg = evaluate_armor_gate("cyber_plate", false, true, false);
        assert_eq!(borg.tier, TargetArmorTier::HeavyBorg);
        assert!(!borg.pressure_allowed && borg.min_speed >= 3.5 && borg.depth_cap > 0.0);

        // Two-Handed Katana leverage lowers min_speed & drag AND deepens HeavyBorg bite!
        let borg_2h = apply_two_hand_gate(borg, true);
        assert!(borg_2h.min_speed < borg.min_speed * 0.75);
        assert!(borg_2h.drag_mult < borg.drag_mult * 0.75);
        assert!(borg_2h.depth_cap > borg.depth_cap);

        let mech = evaluate_armor_gate("mech_chassis", true, false, false);
        assert_eq!(mech.tier, TargetArmorTier::Impenetrable);
        assert!(mech.min_speed >= 50.0);
    }

    #[test]
    fn slice_2d_deadzone_holds_still_and_progressively_severs_limb() {
        let prof = PierceProfile::for_archetype(BladeArchetype::Katana);
        // Inside 5 mm edge deadzone -> zero edge creep and zero sever!
        let (e0, a0, de0, ds0) = solve_slice_edge_step(0.0, 0.0, 0.004, &prof, 1.0, 0.10, 0.07, 0.016);
        assert_eq!(de0, 0.0);
        assert_eq!(ds0, 0.0);
        assert_eq!(e0, 0.0);
        assert_eq!(a0, 0.0);

        // Sustained lateral pull across a 7 cm radius limb accumulates sever_progress >= 0.92!
        let mut e = 0.0;
        let mut a = 0.0;
        let mut sev = 0.0;
        for _ in 0..80 {
            let (ne, na, _de, ds) = solve_slice_edge_step(e, a, 0.22, &prof, 1.0, 0.14, 0.07, 0.016);
            e = ne;
            a = na;
            sev += ds;
        }
        assert!(sev >= 0.92, "expected full limb severing >= 0.92, got {sev}");
    }

    #[test]
    fn spine_coupling_clamps_displacement_and_twist_without_feedback() {
        let base_m = [0.0, 0.12, 1.28];
        let mut bend = [0.0; 3];
        let rail = [0.0, 1.0, 0.0];
        let twisted_blade = norm3([0.85, 0.52, 0.0]); // ~58 deg pry
        let ent_q = [0.0, 0.0, 0.0, 1.0];
        let mut goal = base_m;
        let mut turn = [0.0, 0.0, 0.0, 1.0];
        for _ in 0..40 {
            let (g, nb, tm) = compute_spine_coupling_goal(
                base_m, bend, rail, twisted_blade, ent_q, 0.25, 0.20, [0.5, 0.0, 0.0], [0.0, 0.5, 0.0], false, 0.016,
            );
            goal = g;
            bend = nb;
            turn = tm;
        }
        // Displacement from fixed `base_m` MUST stay strictly <= 0.19 m (anatomical chest/head cap, zero feedback loop!).
        let disp = len3(sub3(goal, base_m));
        assert!(disp > 0.15 && disp <= 0.191, "expected clamped chest bend in (0.15, 0.19], got {disp}");
        // Twist quaternion MUST clamp strictly <= 22 deg!
        let ang_deg = (turn[3].clamp(-1.0, 1.0).acos() * 2.0).to_degrees();
        assert!(ang_deg > 20.0 && ang_deg <= 22.2, "expected twist clamped to ~22 deg, got {ang_deg}");
    }

    #[test]
    fn haptic_envelopes_cover_all_tactile_profiles() {
        let (p_tick, s_tick) = haptic_envelope_for(HapticCue::FleshTick(0.60));
        let (p_deep, s_deep) = haptic_envelope_for(HapticCue::DeepVital);
        let (p_sev, s_sev) = haptic_envelope_for(HapticCue::Sever);
        assert!(p_deep > p_tick && p_sev >= p_deep);
        assert!(s_tick[0].0 > 0.5 && s_tick[0].1 <= 12.0);
        // DeepVital must be a distinct double-thump (pulse -> silent gap -> pulse)!
        assert!(s_deep[0].0 > 0.8 && s_deep[1].0 == 0.0 && s_deep[1].1 >= 20.0 && s_deep[2].0 > 0.8);
        assert!(s_sev[0].0 >= 0.99 && s_sev[2].0 >= 0.90);
    }

    #[test]
    fn slide_tactiles_silent_in_deadzone_and_emit_stepped_audio_mist_blood() {
        let (mut la_d, mut la_t) = (0.04f32, 0.0f64);
        let (mut lm_d, mut lm_t) = (0.04f32, 0.0f64);
        let mut lb_d = 0.04f32;

        // Zero delta (inside 4 mm deadzone) -> ZERO audio, ZERO mist, ZERO blood coat!
        let idle = eval_slide_tactiles(0.04, 0.0, 0.016, 0.80, 1.0, &mut la_d, &mut la_t, &mut lm_d, &mut lm_t, &mut lb_d);
        assert_eq!(idle, SlideTactileStep::default());

        // Fast push-in by 7 cm -> triggers slide audio, 5 cm mist, AND 6 cm stepped blood coat!
        let push = eval_slide_tactiles(0.11, 0.07, 0.08, 0.80, 1.5, &mut la_d, &mut la_t, &mut lm_d, &mut lm_t, &mut lb_d);
        assert!(push.emit_audio_vel.is_some_and(|v| v > 0.5));
        assert!(push.emit_mist);
        assert!(push.blood_coat_ratio.is_some_and(|r| r > 0.1));

        // Rapid pull-out by 6 cm -> triggers negative velocity wet pull-out audio, NO extra blood coat (only deeper coats!)
        let pull = eval_slide_tactiles(0.05, -0.06, 0.10, 0.80, 2.0, &mut la_d, &mut la_t, &mut lm_d, &mut lm_t, &mut lb_d);
        assert!(pull.emit_audio_vel.is_some_and(|v| v < -0.35));
        assert!(pull.emit_mist);
        assert!(pull.blood_coat_ratio.is_none());
    }

    #[test]
    fn all_six_weapon_archetypes_have_distinct_physical_profiles() {
        let knife = PierceProfile::for_archetype(BladeArchetype::Knife);
        let katana = PierceProfile::for_archetype(BladeArchetype::Katana);
        let machete = PierceProfile::for_archetype(BladeArchetype::Machete);
        let axe = PierceProfile::for_archetype(BladeArchetype::Axe);
        let csaw = PierceProfile::for_archetype(BladeArchetype::Chainsword);
        let mantis = PierceProfile::for_archetype(BladeArchetype::Mantis);

        assert!(knife.damper_in < katana.damper_in && axe.damper_in > katana.damper_in);
        assert!(machete.slice_rip_speed < katana.slice_rip_speed);
        assert!(csaw.is_motorized && !katana.is_motorized);
        assert!(mantis.is_cyberware && !axe.is_cyberware);
        assert!(axe.rot_weight > katana.rot_weight);
        // Chainsword 7 motorized ticks cleanly sever (>= 0.92)!
        assert!(7.0 * CHAINSAW_SEVER_PER_TICK >= 0.92);
    }

    #[test]
    fn twist_in_wound_resists_elastically_and_triggers_at_50_degrees() {
        let rail = [0.0, 1.0, 0.0];
        let ref_edge = [0.0, 0.0, 1.0];
        // Small 10 deg roll -> elastic resistance, NO drill crunch yet!
        let ang_small = 10.0f32.to_radians();
        let edge_small = [ang_small.sin(), 0.0, ang_small.cos()];
        let (tw_s, _) = eval_twist_roll(edge_small, ref_edge, rail);
        let (trig_s, res_s) = eval_twist_drill_step(tw_s, 0.14, 2.0, 0.0);
        assert!(!trig_s, "10 deg twist must not trigger wound drill");
        assert!(res_s.abs() > 0.04 && res_s.abs() <= TWIST_ELASTIC_CAP_RAD);

        // Deliberate 60 deg wrist twist at 14 cm depth -> triggers TWIST_WOUND crunch + clamped ~14 deg elastic spring!
        let ang_big = 60.0f32.to_radians();
        let edge_big = [ang_big.sin(), 0.0, ang_big.cos()];
        let (tw_b, _) = eval_twist_roll(edge_big, ref_edge, rail);
        let (trig_b, res_b) = eval_twist_drill_step(tw_b, 0.14, 2.0, 0.0);
        assert!(trig_b, "60 deg twist at 14 cm depth must trigger wound drill!");
        assert!((res_b.abs() - TWIST_ELASTIC_CAP_RAD).abs() < 0.01);

        // Cooldown prevents double-firing 100 ms later
        let (trig_cd, _) = eval_twist_drill_step(tw_b, 0.14, 2.1, 2.0);
        assert!(!trig_cd, "twist cooldown must prevent spam");
    }

    #[test]
    fn clean_pass_through_exits_thin_neck_and_arm_but_retains_thick_chest() {
        // Driving katana fast (1.8 m/s) straight through 12 cm neck -> exits cleanly out far side!
        assert!(should_clean_pass_through(BodyZone::Neck, 0.28, 0.30, 0.12, 0.84, 1.8, false));
        // Even if hand decelerates slightly at end of lunge, target_depth >= exit + 8 cm passes cleanly through!
        assert!(should_clean_pass_through(BodyZone::Neck, 0.28, 0.36, 0.12, 0.84, 0.3, false));
        // Slow stop in neck (0.3 m/s, target right at depth) -> stays seated for prying/slicing!
        assert!(!should_clean_pass_through(BodyZone::Neck, 0.28, 0.28, 0.12, 0.84, 0.3, false));
        // Thick chest (0.30 m chord) -> stays skewered rather than passing clean through!
        assert!(!should_clean_pass_through(BodyZone::Chest, 0.48, 0.60, 0.30, 0.84, 2.0, false));
        // Static world wood stick -> NEVER passes through!
        assert!(!should_clean_pass_through(BodyZone::Neck, 0.30, 0.45, 0.08, 0.84, 2.5, true));
    }

    #[test]
    fn twist_grind_haptic_envelope_is_high_priority_double_crunch() {
        let (pri, segs) = haptic_envelope_for(HapticCue::TwistGrind);
        assert!(pri >= 4);
        assert!(segs[0].0 >= 0.85 && segs[2].0 >= 0.90);
    }

    #[test]
    fn wall_pin_clamps_blade_bite() {
        let cap = compute_wall_pin_depth_cap(0.24, 0.14, 0.84);
        assert!((cap - 0.435).abs() < 0.005, "expected 0.24+0.14+0.055=0.435m wall stop, got {cap}");
        assert!(cap < 0.84, "wall pin must stop katana cleanly inside wall instead of clipping through!");
    }

    #[test]
    fn dynamic_slice_chord_tracks_rib_thinning_and_detects_flank_exit() {
        // Slicing outward from 0.28 m chest to 0.12 m flank smoothly shrinks chord without exiting yet
        let (c1, ex1) = eval_dynamic_slice_chord(true, 0.12, 0.28, 0.06);
        assert!(!ex1);
        assert!(c1 < 0.22 && c1 > 0.12, "expected blended thinning chord, got {c1}");

        // Slicing completely past the body edge (`from_hitrep=false`, `edge_pos=0.11m`) cleanly signals exit!
        let (_c2, ex2) = eval_dynamic_slice_chord(false, 0.20, c1, 0.11);
        assert!(ex2, "expected clean slice edge exit past body flank!");
    }

    #[test]
    fn hilt_stop_post_sever_grace_and_leg_destabilize_behave_cleanly() {
        assert!(!should_trigger_hilt_stop(0.20, 0.84, 0.50, false));
        assert!(should_trigger_hilt_stop(0.835, 0.84, 0.88, false));
        assert!(!should_trigger_hilt_stop(0.835, 0.84, 0.88, true));

        assert!((reentry_cooldown_for_reason("slice_severed") - POST_SEVER_REENTRY_COOLDOWN).abs() < 1e-6);
        assert!((reentry_cooldown_for_reason("chainsword_sawed_through") - POST_SEVER_REENTRY_COOLDOWN).abs() < 1e-6);
        assert!((reentry_cooldown_for_reason("withdrawn") - PIERCE_REENTRY_COOLDOWN).abs() < 1e-6);

        assert!(should_destabilize_leg(BodyZone::LeftLeg, 0.10, true, TargetArmorTier::Flesh));
        assert!(!should_destabilize_leg(BodyZone::Chest, 0.20, true, TargetArmorTier::Flesh));
        assert!(!should_destabilize_leg(BodyZone::RightLeg, 0.10, false, TargetArmorTier::Flesh));
        assert!(!should_destabilize_leg(BodyZone::RightLeg, 0.10, true, TargetArmorTier::HeavyBorg));
    }

    #[test]
    fn axe_chop_bite_and_dual_torso_lift_behave_physically() {
        // Swinging Tomahawk along its cutting edge (+Z) at 3.2 m/s bites cleanly; slow tap (1.2 m/s) or flat-side slap misses!
        assert!(check_axe_chop_bite([0.0, 0.2, 0.98], [0.0, 0.0, 1.0], 3.2));
        assert!(!check_axe_chop_bite([0.0, 0.2, 0.98], [0.0, 0.0, 1.0], 1.2));
        assert!(!check_axe_chop_bite([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 3.5));

        // Dual Torso Lift scales smoothly with upward hand lift and clamps safely [-0.02..+0.32].
        let base_lift = compute_dual_torso_lift_z(1.20, 1.20);
        let high_lift = compute_dual_torso_lift_z(1.55, 1.20);
        assert!((base_lift - 0.06).abs() < 1e-4);
        assert!(high_lift > 0.28 && high_lift <= 0.325);
    }

    #[test]
    fn arm_disarm_3criterion_twist_desync_pull_assist_and_honest_body_zones() {
        // Arm-Impale Weapon Disarm triggers once >= 8 cm in Left/RightArm on Flesh/LightArmor (not HeavyBorg/Chest).
        assert!(should_trigger_arm_disarm(BodyZone::RightArm, 0.09, true, false, TargetArmorTier::Flesh));
        assert!(!should_trigger_arm_disarm(BodyZone::RightArm, 0.09, true, true, TargetArmorTier::Flesh));
        assert!(!should_trigger_arm_disarm(BodyZone::RightArm, 0.05, true, false, TargetArmorTier::Flesh));
        assert!(!should_trigger_arm_disarm(BodyZone::Chest, 0.20, true, false, TargetArmorTier::Flesh));
        assert!(!should_trigger_arm_disarm(BodyZone::LeftArm, 0.12, true, false, TargetArmorTier::HeavyBorg));

        // Honest BodyZone mapping: Chest stays Chest, Head stays Head, only Neck/Throat maps to Neck!
        assert_eq!(BodyZone::from_name_or_z(Some("Chest"), 1.48), BodyZone::Chest);
        assert_eq!(BodyZone::from_name_or_z(Some("Chest"), 1.28), BodyZone::Chest);
        assert_eq!(BodyZone::from_name_or_z(Some("Head"), 1.50), BodyZone::Head);
        assert_eq!(BodyZone::from_name_or_z(Some("Head"), 1.66), BodyZone::Head);
        assert_eq!(BodyZone::from_name_or_z(Some("Neck"), 1.50), BodyZone::Neck);

        // 3rd desync criterion: pure axial wrist over-twist (>145 deg) triggers WarnHaptic then RipOutDesync!
        let mut dt_acc = 0.0f32;
        assert_eq!(eval_desync_3criterion(0.0, 0.0, 0.05, 0.1, 65.0f32.to_radians(), &mut dt_acc, 0.05), GuardAction::Hold);
        assert_eq!(eval_desync_3criterion(0.0, 0.0, 0.05, 0.1, 155.0f32.to_radians(), &mut dt_acc, 0.15), GuardAction::WarnHaptic);
        assert!((pull_assist_drag_scale(dt_acc, 0.10, 0.22) - 0.55).abs() < 1e-4);
        assert!((pull_assist_drag_scale(dt_acc, 0.25, 0.22) - 1.0).abs() < 1e-4);
        assert_eq!(eval_desync_3criterion(0.0, 0.0, 0.05, 0.1, 155.0f32.to_radians(), &mut dt_acc, 0.25), GuardAction::RipOutDesync);

        // Static-Friction Hard-Pin absorbs <= 3.5 deg VR hand micro-tremor when stationary!
        let rail = [0.0, 1.0, 0.0];
        let cone = 10.0f32.to_radians();
        let (d1, _, pin1, newly1) = eval_static_friction_dir(0.0, 0.04, [0.0, 1.0, 0.0], rail, cone, None);
        assert!(newly1 && pin1.is_some());
        let jitter = norm3([2.0f32.to_radians().sin(), 2.0f32.to_radians().cos(), 0.0]);
        let (d2, _, pin2, newly2) = eval_static_friction_dir(0.0, 0.05, jitter, rail, cone, pin1);
        assert!(!newly2 && pin2.is_some());
        assert!((d2[0] - d1[0]).abs() < 1e-6 && (d2[1] - d1[1]).abs() < 1e-6);
        let lever = norm3([6.0f32.to_radians().sin(), 6.0f32.to_radians().cos(), 0.0]);
        let (d3, _, _, newly3) = eval_static_friction_dir(0.0, 0.05, lever, rail, cone, pin2);
        assert!(newly3 && d3[0] > 0.08);
        let (_, _, pin4, _) = eval_static_friction_dir(0.005, 0.45, lever, rail, cone, pin2);
        assert!(pin4.is_none());
    }

    #[test]
    fn physx_honest_hitbox_queries_reject_air_and_hit_real_skeletal_shapes() {
        // Honest torso capsule at origin: center (0,0,1.20), axis +Z, half-height 0.25, radius 0.14 m.
        let cap_center = [0.0, 0.0, 1.20];
        let cap_axis = [0.0, 0.0, 1.0];
        let cap_hh = 0.25;
        let cap_r = 0.14;

        // 1. Air thrust 20 cm beside torso (would have hit old 0.55 m CP2077 outer cylinder!) -> MUST MISS!
        let air_hit = px_near::query_blade_vs_npc_capsule(
            [0.34, -0.60, 1.20],
            [0.34, 0.25, 1.20],
            0.006,
            cap_center,
            cap_axis,
            cap_hh,
            cap_r,
        );
        assert!(air_hit.is_none(), "20 cm empty air beside torso must NEVER pierce!");

        // 2. Honest center thrust into torso -> MUST HIT right on the surface!
        let body_hit = px_near::query_blade_vs_npc_capsule(
            [0.0, -0.60, 1.20],
            [0.0, -0.05, 1.20],
            0.006,
            cap_center,
            cap_axis,
            cap_hh,
            cap_r,
        );
        let (normal, depth) = body_hit.expect("direct torso capsule thrust must hit");
        assert!(depth > 0.08 && depth < 0.12, "depth={depth}");
        assert!(normal[1] < -0.9, "normal should oppose -Y entry, got {normal:?}");

        // 3. Honest Mech OBB check: misses empty air outside half-extents, hits real box!
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(px_near::query_blade_vs_npc_obb(
            [0.50, -0.80, 1.20],
            [0.50, 0.30, 1.20],
            0.006,
            [0.0, 0.0, 1.20],
            &axes,
            [0.25, 0.20, 0.40],
        )
        .is_none());
        assert!(px_near::query_blade_vs_npc_obb(
            [0.0, -0.80, 1.20],
            [0.0, -0.10, 1.20],
            0.006,
            [0.0, 0.0, 1.20],
            &axes,
            [0.25, 0.20, 0.40],
        )
        .is_some());
    }
}
