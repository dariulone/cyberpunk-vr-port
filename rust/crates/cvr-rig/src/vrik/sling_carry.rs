//! Seamless VR #13 Savage Sling carry bridge:
//! 1. Blends V's arms smoothly from live VR controllers into Cyberpunk's native overhead lift (`PickUp`, `0 -> 1` in
//!    0.18 s), then smoothly unlocks BOTH hand **positions** into 100% free 6DoF VR tracking (`1 -> 0` over 0.30 s) as
//!    `Aim` begins — while keeping V's **wrists (`hand_rot`) and fingers** smoothly aligned to the native palm-up carry
//!    grip until release!
//! 2. **True Two-Hand Coupling**: Because `MountingFacility.Mount('leftShoulder')` natively binds the carried NPC to V's
//!    left carry socket, we drive the left hand from the **two-hand midpoint** (`raw_mid - 0.5 * span`) so moving EITHER
//!    hand (or both together) moves the carried body, and pin the right hand directly to `solved_left + span` (the exact
//!    native hand-to-hand offset on the carried body's hips/legs!) — zero right-hand lag, zero separation even at full
//!    reach, and smooth `0.10 s` decoupling back to independent VR controllers on release!
//! 3. Publishes `raw_mid_model` in **player entity model space** (just like `belt_grenade.rs`'s `VRHandRawModel`) so
//!    throw velocity is 100% invariant to walking, sprinting, and turning while holding an NPC!
use super::env::*;
use super::reload_handoff::{clock_qpc, clock_qpc_frequency};
use super::*;
use crate::math::{quat_conj, quat_mul, quat_norm, quat_rotate_vec};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use cvr_body::cmath::clamp;
use cvr_engine::code::read;
use std::sync::Mutex;

const LIFT_IN_SEC: f32 = 0.18;
const LIFT_UNLOCK_LEAD_SEC: f32 = 0.96; // begin unlocking hand positions near top of 1.30 s PickUp arc -> seamless Aim!
const UNLOCK_OUT_SEC: f32 = 0.30;
const FINGER_IN_SEC: f32 = 0.14;
const FINGER_OUT_SEC: f32 = 0.10;
const RELEASE_MAX_SEC: f32 = 0.85;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Idle = 0,
    /// Native `PickUp` lift plays seamlessly (`pos_w: 0 -> 1`, `rot_w/finger_w: 0 -> 1`).
    Lifting = 1,
    /// Hand positions smoothly unlock (`pos_w: 1 -> 0`) into coupled two-hand 6DoF VR control while wrists (`rot_w = 1`)
    /// and fingers (`finger_w = 1`) hold the stable palm-up carry grip so the carried enemy stays level & right-side-up!
    Holding = 2,
    /// Grip released: hands stay unlocked & decouple smoothly (`0.10 s`) back to independent VR controllers for natural
    /// physical follow-through while VRIK remains live across native `Throw`/`Release`/`Drop` exit frames until `BodyCarrying == 0`.
    Releasing = 3,
}

impl Phase {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Lifting,
            2 => Self::Holding,
            3 => Self::Releasing,
            _ => Self::Idle,
        }
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static HOLDS_NPC: AtomicBool = AtomicBool::new(false);
static PHASE: AtomicU8 = AtomicU8::new(0);
static TARGET_DESCRIPTOR: AtomicUsize = AtomicUsize::new(0);
static TARGET_ENTITY_PTR: AtomicUsize = AtomicUsize::new(0);
static LIFT_START_QPC: AtomicI64 = AtomicI64::new(0);
static RELEASE_START_QPC: AtomicI64 = AtomicI64::new(0);
static ARM_WEIGHT_BITS: AtomicU32 = AtomicU32::new(0);
static FINGER_WEIGHT_BITS: AtomicU32 = AtomicU32::new(0);
static APPLIED_PASSES: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
struct AnimHand {
    chest: i32,
    pos: V3,
    rot: Q,
    valid: bool,
}
const HAND0: AnimHand = AnimHand { chest: -1, pos: [0.0; 3], rot: ID, valid: false };

/// Player-pose-thread arm handoff & two-hand coupling state (guarded by `g_PlayerPoseStateLock` inside `pose_hook.rs`).
static mut ANIM_HANDS: [AnimHand; 2] = [HAND0; 2]; // 0 right, 1 left
static mut ARM_BLEND: f32 = 0.0;
static mut ARM_WEIGHT: f32 = 0.0;
static mut FINGER_BLEND: f32 = 0.0;
static mut FINGER_WEIGHT: f32 = 0.0;
static mut LAST_QPC: i64 = 0;
static mut FRAME_RAW_L: V3 = [0.0; 3];
static mut FRAME_RAW_R: V3 = [0.0; 3];
static mut FRAME_RAW_VALID: bool = false;
static mut SOLVED_LEFT_MODEL: V3 = [0.0; 3];
static mut SOLVED_LEFT_VALID: bool = false;

/// Cross-thread hand/NPC carry telemetry shared between `pose_hook` (player) and `anim_pose_hook` (NPC).
#[derive(Clone, Copy, Default)]
struct CarryBridge {
    raw_mid_valid: bool,
    raw_mid_model: V3,
    palms_valid: bool,
    solved_l_w: V3,
    solved_r_w: V3,
    live_body_w: V3,
    live_body_valid: bool,
    applied_passes: u32,
}

static BRIDGE: Mutex<CarryBridge> = Mutex::new(CarryBridge {
    raw_mid_valid: false,
    raw_mid_model: [0.0; 3],
    palms_valid: false,
    solved_l_w: [0.0; 3],
    solved_r_w: [0.0; 3],
    live_body_w: [0.0; 3],
    live_body_valid: false,
    applied_passes: 0,
});

#[inline]
fn ease(b: f32) -> f32 {
    let x = clamp(b, 0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[inline]
unsafe fn qpc_dt(now: i64, prev: i64) -> f32 {
    if prev == 0 || now <= prev {
        return 0.016;
    }
    let freq = clock_qpc_frequency();
    if freq > 0.0 {
        clamp(((now - prev) as f64 / freq) as f32, 0.0, 0.1)
    } else {
        0.016
    }
}

#[inline]
unsafe fn qpc_elapsed(now: i64, start: i64) -> f32 {
    if start == 0 || now <= start {
        return 0.0;
    }
    let freq = clock_qpc_frequency();
    if freq > 0.0 {
        ((now - start) as f64 / freq) as f32
    } else {
        0.0
    }
}

/// Fast lock-free check used in `pose_hook.rs` to keep VRIK live (not suspended) during VR Savage Sling
/// including its post-throw `Release`/`Drop` exit frames so arms never snap to canned carry animations.
#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// True while the carried NPC is still actively held in V's hands (`Lifting`/`Holding`/pre-detach `Releasing`),
/// suspending PhysHands collision capsules so V's hands never bounce off the held body.
#[inline]
pub fn holds_npc() -> bool {
    HOLDS_NPC.load(Ordering::Acquire)
}

#[inline]
pub fn current_phase() -> Phase {
    Phase::from_u8(PHASE.load(Ordering::Acquire))
}

/// Thread-safe read of the current hand-position animation weight (`1.0` = native lift, `0.0` = 100% unlocked VR position).
#[inline]
pub fn current_arm_weight() -> f32 {
    f32::from_bits(ARM_WEIGHT_BITS.load(Ordering::Relaxed))
}

/// Total NPC pose passes tracked during the current (or most recent) Savage Sling carry.
#[inline]
pub fn applied_passes() -> u32 {
    APPLIED_PASSES.load(Ordering::Relaxed)
}

/// Read the `PoseDescriptor*` (`AnimatedObject + 0x18`) of an NPC's root animated object.
#[inline]
pub fn descriptor_of_animated_object(object: usize) -> usize {
    if object == 0 { 0 } else { read::<usize>(object + 0x18).unwrap_or(0) }
}

/// Begin seamless VR Savage Sling lift (`Lifting` phase) on `npc_entity_ptr`.
pub fn begin(npc_entity_ptr: usize, npc_descriptor: usize) {
    // SAFETY: QueryPerformanceCounter is thread-safe.
    let now = unsafe { clock_qpc() };
    TARGET_ENTITY_PTR.store(npc_entity_ptr, Ordering::Release);
    TARGET_DESCRIPTOR.store(npc_descriptor, Ordering::Release);
    LIFT_START_QPC.store(now, Ordering::Release);
    RELEASE_START_QPC.store(0, Ordering::Release);
    APPLIED_PASSES.store(0, Ordering::Release);
    PHASE.store(Phase::Lifting as u8, Ordering::Release);
    HOLDS_NPC.store(true, Ordering::Release);
    ACTIVE.store(true, Ordering::Release);
    if let Ok(mut b) = BRIDGE.lock() {
        *b = CarryBridge::default();
    }
}

/// Bind (or refresh) the carried NPC's pose descriptor (`AnimatedObject + 0x18`) if it wasn't ready on frame 0.
pub fn bind_descriptor(npc_entity_ptr: usize, npc_descriptor: usize) {
    if !ACTIVE.load(Ordering::Acquire) || !HOLDS_NPC.load(Ordering::Acquire) {
        return;
    }
    if npc_entity_ptr != 0 {
        TARGET_ENTITY_PTR.store(npc_entity_ptr, Ordering::Release);
    }
    if npc_descriptor != 0 {
        TARGET_DESCRIPTOR.store(npc_descriptor, Ordering::Release);
    }
}

/// Advance phase (`Lifting` -> `Holding` -> `Releasing`).
pub fn set_phase(phase: Phase) {
    if !ACTIVE.load(Ordering::Acquire) && phase != Phase::Idle {
        return;
    }
    if phase == Phase::Releasing {
        // SAFETY: QueryPerformanceCounter is thread-safe.
        let now = unsafe { clock_qpc() };
        let _ = RELEASE_START_QPC.compare_exchange(0, now, Ordering::AcqRel, Ordering::Relaxed);
    }
    PHASE.store(phase as u8, Ordering::Release);
    if phase == Phase::Idle {
        end();
    }
}

/// Stop holding the NPC (ragdoll is now free and PhysHands resumes!) while keeping `ACTIVE = true` in `Phase::Releasing`
/// until `g_VRBodyCarryingState == 0` so VRIK never snaps to canned `Release`/`Drop` arm animations.
pub fn detach_npc() {
    TARGET_DESCRIPTOR.store(0, Ordering::Release);
    TARGET_ENTITY_PTR.store(0, Ordering::Release);
    HOLDS_NPC.store(false, Ordering::Release);
    if ACTIVE.load(Ordering::Acquire) {
        set_phase(Phase::Releasing);
    }
}

/// End seamless VR Savage Sling completely and return to `Idle`.
pub fn end() {
    ACTIVE.store(false, Ordering::Release);
    HOLDS_NPC.store(false, Ordering::Release);
    PHASE.store(Phase::Idle as u8, Ordering::Release);
    TARGET_DESCRIPTOR.store(0, Ordering::Release);
    TARGET_ENTITY_PTR.store(0, Ordering::Release);
    RELEASE_START_QPC.store(0, Ordering::Release);
    if let Ok(mut b) = BRIDGE.lock() {
        b.raw_mid_valid = false;
        b.palms_valid = false;
    }
}

/// Raw unclamped two-hand controller midpoint in **player entity model space** (identical frame to `VRHandRawModel`
/// in `belt_grenade.rs` — 100% invariant to player walking, sprinting, and turning!).
pub fn raw_mid_model() -> Option<V3> {
    let b = BRIDGE.lock().ok()?;
    b.raw_mid_valid.then_some(b.raw_mid_model)
}

/// Latest live world-space position of the carried enemy (plus total pose passes).
pub fn live_body_world_pos() -> Option<([f64; 3], u32)> {
    let b = BRIDGE.lock().ok()?;
    if b.live_body_valid {
        return Some((
            [f64::from(b.live_body_w[0]), f64::from(b.live_body_w[1]), f64::from(b.live_body_w[2])],
            b.applied_passes,
        ));
    }
    b.palms_valid.then(|| {
        (
            [
                f64::from((b.solved_l_w[0] + b.solved_r_w[0]) * 0.5),
                f64::from((b.solved_l_w[1] + b.solved_r_w[1]) * 0.5),
                f64::from((b.solved_l_w[2] + b.solved_r_w[2]) * 0.5),
            ],
            b.applied_passes,
        )
    })
}

/// Current finger & wrist carry-grip weight `[0.0..=1.0]` for `pose_hook.rs`.
#[inline]
pub unsafe fn finger_weight() -> f32 {
    FINGER_WEIGHT
}

/// The chest bone both clavicles hang from (mirrors `reload_handoff::chest_of`).
unsafe fn chest_of(upper_arm: i32) -> i32 {
    if !(0..MAXB).contains(&upper_arm) {
        return -1;
    }
    let clavicle = g_VRBoneParent[upper_arm as usize] as i32;
    if !(0..MAXB).contains(&clavicle) {
        return -1;
    }
    let chest = g_VRBoneParent[clavicle as usize] as i32;
    if (0..MAXB).contains(&chest) { chest } else { -1 }
}

unsafe fn capture_one(h: &mut AnimHand, hand_idx: i32, upper_arm: i32) {
    h.valid = false;
    h.chest = chest_of(upper_arm);
    if h.chest < 0 || !(0..MAXB).contains(&hand_idx) {
        return;
    }
    let (cu, hu) = (h.chest as usize, hand_idx as usize);
    let inv = quat_conj(&g_fkRot[cu]);
    let d = sub3(&g_fkPos[hu], &g_fkPos[cu]);
    h.pos = quat_rotate_vec(&inv, &d);
    h.rot = quat_mul(&inv, &g_fkRot[hu]);
    quat_norm(&mut h.rot);
    h.valid = (h.pos[0] + h.pos[1] + h.pos[2] + h.rot[0] + h.rot[1] + h.rot[2] + h.rot[3]).is_finite();
}

/// Called inside `pose_hook.rs` right after initial `VRIK_ComputeFK` on the pure engine animation!
pub unsafe fn capture_player_anim_hands() {
    if !ACTIVE.load(Ordering::Acquire) && ARM_BLEND <= 0.0 && FINGER_BLEND <= 0.0 {
        return;
    }
    capture_one(&mut ANIM_HANDS[0], g_VRRightBoneIdx, g_VRRightUpperArmIdx);
    capture_one(&mut ANIM_HANDS[1], g_VRLeftBoneIdx, g_VRLeftUpperArmIdx);
}

/// Advance seamless hand-position & wrist/finger blend ramps inside `pose_hook.rs`.
pub unsafe fn update_player_handoff(carry_state: i32) {
    FRAME_RAW_VALID = false;
    SOLVED_LEFT_VALID = false;
    let now = clock_qpc();
    let dt = qpc_dt(now, LAST_QPC);
    LAST_QPC = now;

    if ACTIVE.load(Ordering::Acquire)
        && current_phase() == Phase::Releasing
        && !HOLDS_NPC.load(Ordering::Acquire)
    {
        let rel_elapsed = qpc_elapsed(now, RELEASE_START_QPC.load(Ordering::Acquire));
        if carry_state == 0 || rel_elapsed >= RELEASE_MAX_SEC {
            end();
        }
    }

    if !ACTIVE.load(Ordering::Acquire) {
        if ARM_BLEND > 0.0 {
            ARM_BLEND = clamp(ARM_BLEND - dt / UNLOCK_OUT_SEC, 0.0, 1.0);
            ARM_WEIGHT = ease(ARM_BLEND);
        } else {
            ARM_WEIGHT = 0.0;
        }
        if FINGER_BLEND > 0.0 {
            FINGER_BLEND = clamp(FINGER_BLEND - dt / FINGER_OUT_SEC, 0.0, 1.0);
            FINGER_WEIGHT = ease(FINGER_BLEND);
        } else {
            FINGER_WEIGHT = 0.0;
        }
        ARM_WEIGHT_BITS.store(ARM_WEIGHT.to_bits(), Ordering::Relaxed);
        FINGER_WEIGHT_BITS.store(FINGER_WEIGHT.to_bits(), Ordering::Relaxed);
        return;
    }

    let mut phase = current_phase();
    // Auto-begin unlocking hand positions near the top of the 1.30 s PickUp arc so arms are fluidly unlocked in Aim!
    if phase == Phase::Lifting && qpc_elapsed(now, LIFT_START_QPC.load(Ordering::Acquire)) >= LIFT_UNLOCK_LEAD_SEC {
        phase = Phase::Holding;
        PHASE.store(Phase::Holding as u8, Ordering::Release);
    }

    let (want_pos_anim, want_grip_rot_and_fingers) = match phase {
        Phase::Lifting => (true, true),
        Phase::Holding => (false, true), // POSITIONS 100% UNLOCKED & COUPLED! WRISTS & FINGERS HOLD PALM-UP GRIP!
        Phase::Releasing | Phase::Idle => (false, false),
    };

    let arm_step = dt / if want_pos_anim { LIFT_IN_SEC } else { UNLOCK_OUT_SEC };
    ARM_BLEND = clamp(ARM_BLEND + if want_pos_anim { arm_step } else { -arm_step }, 0.0, 1.0);
    ARM_WEIGHT = ease(ARM_BLEND);

    let finger_step = dt / if want_grip_rot_and_fingers { FINGER_IN_SEC } else { FINGER_OUT_SEC };
    FINGER_BLEND = clamp(FINGER_BLEND + if want_grip_rot_and_fingers { finger_step } else { -finger_step }, 0.0, 1.0);
    FINGER_WEIGHT = ease(FINGER_BLEND);

    ARM_WEIGHT_BITS.store(ARM_WEIGHT.to_bits(), Ordering::Relaxed);
    FINGER_WEIGHT_BITS.store(FINGER_WEIGHT.to_bits(), Ordering::Relaxed);
}

/// Record BOTH raw VR controller targets in player model space BEFORE either arm solves in `pose_hook.rs`,
/// enabling zero-lag two-hand coupling AND walk-immune model-space throw velocity!
pub unsafe fn set_frame_raw_hands(raw_l_model: V3, raw_r_model: V3) {
    if !(raw_l_model.iter().all(|v| v.is_finite()) && raw_r_model.iter().all(|v| v.is_finite())) {
        return;
    }
    FRAME_RAW_L = raw_l_model;
    FRAME_RAW_R = raw_r_model;
    FRAME_RAW_VALID = true;
    let mid = [
        (raw_l_model[0] + raw_r_model[0]) * 0.5,
        (raw_l_model[1] + raw_r_model[1]) * 0.5,
        (raw_l_model[2] + raw_r_model[2]) * 0.5,
    ];
    if let Ok(mut b) = BRIDGE.try_lock() {
        b.raw_mid_model = mid;
        b.raw_mid_valid = true;
    }
}

/// Called in `pose_hook.rs` immediately after Left Arm solves (`left_first == true` during Savage Sling!) so Right Arm
/// can pin directly onto `solved_left + carry_span` with 0.000 mm lag or stretch separation!
pub unsafe fn note_solved_left(solved_l_model: V3) {
    if solved_l_model.iter().all(|v| v.is_finite()) {
        SOLVED_LEFT_MODEL = solved_l_model;
        SOLVED_LEFT_VALID = true;
    }
}

/// Compute the animated hand's current position & rotation on V's solved chest (`hand`: `0` right, `1` left).
unsafe fn anim_hand_on_solved_chest(hand: usize) -> Option<(V3, Q)> {
    let h = ANIM_HANDS[hand];
    if !h.valid || h.chest < 0 {
        return None;
    }
    let cu = h.chest as usize;
    let rp = quat_rotate_vec(&g_fkRot[cu], &h.pos);
    let pos = [g_fkPos[cu][0] + rp[0], g_fkPos[cu][1] + rp[1], g_fkPos[cu][2] + rp[2]];
    let mut rot = quat_mul(&g_fkRot[cu], &h.rot);
    quat_norm(&mut rot);
    Some((pos, rot))
}

/// Blend V's IK arm target (`hand`: `0` right, `1` left) with true two-hand coupling:
/// - **Left hand (`hand == 1`, solved first)**: driven from the two-hand VR midpoint (`raw_mid - 0.5 * span`) while
///   gripping so moving EITHER controller moves the carried NPC cleanly, smoothly blending from native `PickUp` lift
///   (`pos_w: 1 -> 0`) and decoupling back to independent `vr_l` on release (`couple_w: 1 -> 0` in 0.10 s).
/// - **Right hand (`hand == 0`, solved second)**: pinned directly to `solved_left + span` (exact native offset on the
///   carried NPC's hips/legs!) while gripping — ZERO lag, ZERO separation even at full arm stretch — and smoothly
///   decoupling back to independent `vr_r` on release!
/// - **Wrist rotations (`hand_rot`)**: held on the native palm-up carry grip (`rot_w = FINGER_WEIGHT.max(ARM_WEIGHT)`)
///   so the carried body stays level & right-side-up, then smoothly releasing in 0.10 s.
pub unsafe fn blend_arm_target(hand: i32, target: *mut f32, hand_rot: *mut f32) {
    if !(0..=1).contains(&hand) || target.is_null() || hand_rot.is_null() {
        return;
    }
    let pos_w = ARM_WEIGHT;
    let couple_w = FINGER_WEIGHT;
    let rot_w = FINGER_WEIGHT.max(ARM_WEIGHT);
    if pos_w <= 0.0 && couple_w <= 0.0 && rot_w <= 0.0 {
        return;
    }
    let Some((anim_pos, mut anim_rot)) = anim_hand_on_solved_chest(hand as usize) else {
        return;
    };

    // Native hand-to-hand carry span on the carried body (`LeftHand -> RightHand`).
    let span_opt = match (anim_hand_on_solved_chest(1), anim_hand_on_solved_chest(0)) {
        (Some((al, _)), Some((ar, _))) => Some([ar[0] - al[0], ar[1] - al[1], ar[2] - al[2]]),
        _ => None,
    };

    let raw_t = a3(target);
    let final_pos = if hand == 1 {
        // Left hand (socket owner): move from two-hand midpoint so BOTH controllers steer the enemy!
        let mut free_t = raw_t;
        if couple_w > 0.0 && FRAME_RAW_VALID {
            if let Some(span) = span_opt {
                let raw_mid = [
                    (FRAME_RAW_L[0] + FRAME_RAW_R[0]) * 0.5,
                    (FRAME_RAW_L[1] + FRAME_RAW_R[1]) * 0.5,
                    (FRAME_RAW_L[2] + FRAME_RAW_R[2]) * 0.5,
                ];
                let coupled = [
                    raw_mid[0] - 0.5 * span[0],
                    raw_mid[1] - 0.5 * span[1],
                    raw_mid[2] - 0.5 * span[2],
                ];
                for k in 0..3 {
                    free_t[k] += (coupled[k] - free_t[k]) * couple_w;
                }
            }
        }
        [
            free_t[0] + (anim_pos[0] - free_t[0]) * pos_w,
            free_t[1] + (anim_pos[1] - free_t[1]) * pos_w,
            free_t[2] + (anim_pos[2] - free_t[2]) * pos_w,
        ]
    } else {
        // Right hand (support grip on enemy's hips/legs): pin directly to `solved_left + span`!
        // Because `solved_left` already carries the exact `pos_w` lift blend and IK reach pin,
        // `solved_left + span` stays glued 0.000 mm to the carried body throughout Lifting & Holding!
        let w = couple_w.max(pos_w);
        if SOLVED_LEFT_VALID {
            if let Some(span) = span_opt {
                let anchored = [
                    SOLVED_LEFT_MODEL[0] + span[0],
                    SOLVED_LEFT_MODEL[1] + span[1],
                    SOLVED_LEFT_MODEL[2] + span[2],
                ];
                [
                    raw_t[0] + (anchored[0] - raw_t[0]) * w,
                    raw_t[1] + (anchored[1] - raw_t[1]) * w,
                    raw_t[2] + (anchored[2] - raw_t[2]) * w,
                ]
            } else {
                [
                    raw_t[0] + (anim_pos[0] - raw_t[0]) * pos_w,
                    raw_t[1] + (anim_pos[1] - raw_t[1]) * pos_w,
                    raw_t[2] + (anim_pos[2] - raw_t[2]) * pos_w,
                ]
            }
        } else {
            [
                raw_t[0] + (anim_pos[0] - raw_t[0]) * pos_w,
                raw_t[1] + (anim_pos[1] - raw_t[1]) * pos_w,
                raw_t[2] + (anim_pos[2] - raw_t[2]) * pos_w,
            ]
        }
    };
    put3(target, &final_pos);

    if rot_w > 0.0 {
        let r = a4(hand_rot);
        if r[0] * anim_rot[0] + r[1] * anim_rot[1] + r[2] * anim_rot[2] + r[3] * anim_rot[3] < 0.0 {
            for c in anim_rot.iter_mut() {
                *c = -*c;
            }
        }
        let mut out = r;
        for k in 0..4 {
            out[k] += (anim_rot[k] - out[k]) * rot_w;
        }
        quat_norm(&mut out);
        put4(hand_rot, &out);
    }
}

/// Publish this frame's VRIK-solved world-space palms right after both arms solve in `pose_hook.rs`.
pub unsafe fn publish_player_palms(
    solved_r_model: V3,
    solved_l_model: V3,
    player_ent_p: V3,
    player_ent_q: Q,
    _eye_world: V3,
) {
    if !ACTIVE.load(Ordering::Acquire) || !HOLDS_NPC.load(Ordering::Acquire) {
        return;
    }
    let to_world = |m: V3| -> V3 {
        let w = quat_rotate_vec(&player_ent_q, &m);
        [player_ent_p[0] + w[0], player_ent_p[1] + w[1], player_ent_p[2] + w[2]]
    };

    let solved_l_w = to_world(solved_l_model);
    let solved_r_w = to_world(solved_r_model);

    if let Ok(mut b) = BRIDGE.try_lock() {
        b.solved_l_w = solved_l_w;
        b.solved_r_w = solved_r_w;
        b.palms_valid = true;
    }
}

/// Called from `anim_pose_hook.rs` on completed animated object passes: tracks live carried NPC world coordinates
/// (`ent_p`) driven natively by V's unlocked carry hand socket for exact release-point launch telemetry.
pub fn pose_completed(descriptor: usize, _before_l2m: bool) {
    if descriptor == 0 || !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    if TARGET_DESCRIPTOR.load(Ordering::Acquire) != descriptor {
        return;
    }
    let phase = current_phase();
    if phase == Phase::Idle || phase == Phase::Lifting {
        return;
    }
    let entity_ptr = TARGET_ENTITY_PTR.load(Ordering::Acquire);
    let Some((ent_p, _ent_q)) = super::npc_grip::entity_frame(entity_ptr) else {
        return;
    };
    let Ok(mut b) = BRIDGE.try_lock() else {
        return;
    };
    b.live_body_w = ent_p;
    b.live_body_valid = true;
    b.applied_passes = b.applied_passes.saturating_add(1);
    APPLIED_PASSES.store(b.applied_passes, Ordering::Relaxed);
}
