//! Bit-for-bit native Rust port of Blade Protocol VR 0.9.33 `physx_probe.cpp`:
//! - Dynamic 6-box compound PhysX blade actors (Mantis Blades, Hybrid arm, Katana/Knife profiles)
//! - Disjoint private-bit `BladeCensus` (`[32..=61]` upward) + continuous enrichment (excluding ragdolls & PhysHands)
//! - Anti-bounce PD `BladeMotor` stepping + physical blade-to-blade clash (220 ms bilateral jam break)
//! - Wall body push (70 ms exponential smooth) & wall joystick block normals (`read_body_push_world`)
//! - Living-NPC kinematic capsule pool (32 capsules, private filter `group=0, mask=bitL|bitR`)
//! - Multi-slot `PxD6Joint` corpse impale rails (`MAX_IMPALE_SLOTS = 3`) + `CorpsePin` wall-nailing + `CorpseRecall`
//! - Radial ragdoll impulse (`request_impulse`)
//! - Model-space One-Euro `BladeVrikFilter` VRIK feedback with `<4 ms` shadow-pass freeze and `350 ms` calm recalibration
//!
//! Runs directly inside CyberpunkVRPort's existing `physhands/step.rs` PhysX step hooks (zero duplicate vtable hooks!).

#![allow(unsafe_op_in_unsafe_fn, static_mut_refs, clippy::too_many_arguments, clippy::needless_range_loop)]

use super::blade::d6_factory_fn;
use super::census;
use super::px::{self, at, BoxGeometry, CapsuleGeometry, PxTransform as PxTf, P};
use super::seq::Seq;
use super::{qpc, tick_ms};
use crate::vrik::mantis_playback::{self, Articulation};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use cvr_physhands::bp_blade_math::{
    build_blade_rail_frames, build_katana_compound_spec, build_mantis_compound_spec, calibrate_forearm_blade_rig,
    clamp_len3, compute_capsule_pose, compute_raw_blade3_model, compute_raw_impale_slide, compute_wrist_from_blade3_model,
    corpse_part, corpse_pin_frames, corpse_pin_gap, corpse_pin_slide, corpse_rail_brake, corpse_rail_speed, corpse_slide,
    corpse_upright, damp_impale_slide, dot3, evaluate_impale_slide, finite3, finite_q, human_corpse_part, human_limb,
    impale_entry_damping, impale_withdrawn, len3, norm3, q_angle_rad, qconj, qfrom_unit_x_to, qmul, qnorm, qrot,
    score_corpse_body, score_impale_candidate, should_detach_slid_off_tip, vadd, vmul, vsub, BladeCensus,
    BladeCompoundSpec, BladeMotor, BladeVrikFilter, CorpseRail, CorpseRecall, CorpseShape, ForearmBladeRig,
    ImpaleDrive, ImpaleHandRetreat, NpcCapsuleSpec, PxBounds as BpBounds, PxJointLinearLimit, PxTransform as BpTf, Quat,
    Vec3, BLADE_SEGMENT_COUNT, HUMAN_CORPSE_PARTS, MAX_IMPALE_SLOTS,
};
use cvr_physhands::corpse_tow::{share, Tow};
use std::sync::Mutex;

pub const MAX_NPC_CAPSULES: usize = 32;
const CENSUS_ACTOR_SLICE: u32 = 300;
const CENSUS_ENRICH_SLICE: u32 = 150;
const CENSUS_AGGREGATE_SLICE: u32 = 36;
const CENSUS_RADIUS_M: f32 = 15.0;
const NEAR_PLAYER_RADIUS_M: f32 = 0.5;
const ENRICH_MOVE_THRESHOLD_M: f32 = 12.0;
const ENRICH_INTERVAL_MS: u64 = 8000;
const MAX_ENRICH_PASSES: u32 = 30;
const PHYS_HANDS_LEAD_MS: u64 = 5200;
const PHYS_HANDS_MIN_LEAD_MS: u64 = 1500;
const BLADE_CONTACT_OFFSET_M: f32 = 0.010;
const RECALIBRATE_CALM_MS: u64 = 350;

// D6Joint vtable slots (verified in `blade.rs::retail_d6()` for Cyberpunk 2.51).
const D6_SLOT_RELEASE: usize = 0;
const D6_SLOT_GET_ACTORS: usize = 6;
const D6_SLOT_SET_FLAG: usize = 15;
const D6_SLOT_GET_FLAGS: usize = 16;
const D6_SLOT_SET_INV_MASS_SCALE0: usize = 17;
const D6_SLOT_SET_INV_INERTIA_SCALE0: usize = 19;
const D6_SLOT_GET_SCENE: usize = 28;
const D6_SLOT_SET_MOTION: usize = 29;
const D6_SLOT_GET_MOTION: usize = 30;
const D6_SLOT_SET_LINEAR_LIMIT: usize = 34;
const D6_SLOT_SET_PROJ_LIN_TOL: usize = 46;
const D6_SLOT_SET_PROJ_ANG_TOL: usize = 48;

const D6_MOTION_LOCKED: i32 = 0;
const D6_MOTION_LIMITED: i32 = 1;
const D6_MOTION_FREE: i32 = 2;
const D6_FLAG_PROJECT_TO_ACTOR0: u16 = 2;
const D6_FLAG_PROJECT_TO_ACTOR1: u16 = 4;

#[inline]
fn to_bp_tf(t: PxTf) -> BpTf {
    BpTf {
        q: Quat::from_arr(t.q),
        p: Vec3::from_arr(t.p),
    }
}

#[inline]
fn from_bp_tf(t: BpTf) -> PxTf {
    PxTf {
        q: t.q.to_arr(),
        p: t.p.to_arr(),
    }
}

#[inline]
fn to_bp_bounds(b: px::PxBounds) -> BpBounds {
    BpBounds { lo: b.lo, hi: b.hi }
}

#[inline]
fn out_of_range(c: f32, lo: f32, hi: f32) -> f32 {
    if c < lo {
        lo - c
    } else if c > hi {
        c - hi
    } else {
        0.0
    }
}

fn now_seconds_qpc() -> f64 {
    let (now, freq) = qpc();
    if freq > 0 {
        now as f64 / freq as f64
    } else {
        tick_ms() as f64 * 0.001
    }
}

// ------------------------------------------------------------------ Inter-Thread Snapshots & Seqlocks

#[derive(Clone, Copy, Debug, Default)]
pub struct ProbeSnapshot {
    pub sim_steps: u64,
    pub fetch_steps: u64,
    pub world_scene_changes: u32,
    pub active_actors: u32,
    pub active_npc_capsules: u32,
    pub contacts_l: u32,
    pub contacts_r: u32,
    pub filter_group_bit_l: u32,
    pub filter_group_bit_r: u32,
    pub census_passes: u32,
    pub world_mask_low: u32,
    pub census_statics: i32,
    pub census_ready: bool,
    pub enabled: bool,
    pub feedback_off_l: f32,
    pub feedback_off_r: f32,
    pub feedback_ang_l: f32,
    pub feedback_ang_r: f32,
}

#[derive(Clone, Copy, Default)]
struct SyncData {
    active: [bool; 2],
    player_valid: bool,
    time_scale_ok: bool,
    hybrid_side: i32,
    katana_side: i32,
    player_pos: Vec3,
    stamp_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct HandTargetData {
    blade3_world: Vec3,
    blade3_rot_world: Quat,
    wrist_world: Vec3,
    deploy_scale: f32,
    stamp_ms: u64,
    motion: Articulation,
}

#[derive(Clone, Copy, Default)]
struct RawHandModelData {
    wrist_model: Vec3,
    hand_rot_model: Quat,
    stamp_ms: u64,
    free_of_phys_hands: bool,
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct ForearmRigData {
    rig: ForearmBladeRig,
    stamp_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct TimedArticulation {
    value: Articulation,
    stamp: u64,
}

#[derive(Clone, Copy, Default)]
struct SolvedPoseData {
    active: bool,
    touching: bool,
    impaling: bool,
    blade3_world: Vec3,
    blade3_rot_world: Quat,
    stamp_ms: u64,
    hybrid: bool,
    katana: bool,
    motion: Articulation,
}

#[derive(Clone, Copy)]
struct NpcCapsulesData {
    count: u32,
    stamp_ms: u64,
    caps: [NpcCapsuleSpec; MAX_NPC_CAPSULES],
}

impl Default for NpcCapsulesData {
    fn default() -> Self {
        Self {
            count: 0,
            stamp_ms: 0,
            caps: [NpcCapsuleSpec::default(); MAX_NPC_CAPSULES],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ImpaleRequestData {
    seq: u32,
    side: i32,
    world_point: Vec3,
    world_dir: Vec3,
    max_slots: i32,
    proxy: u32,
    body: u32,
    stamp_ms: u64,
    unimpale: bool,
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct ImpulseRequestData {
    seq: u32,
    world_point: Vec3,
    impulse: Vec3,
    radius: f32,
    stamp_ms: u64,
    valid: bool,
}

/// A dead body the blade of a hand moves: whose, the middle of its wound and the bone there (world), what is asked.
#[derive(Clone, Copy)]
struct TowRequest {
    key: u64,
    wound_id: u64,
    wound: Vec3,
    bone: Vec3,
    trunk: bool,
    tow: Tow,
    stamp_ms: u64,
}
const TOW0: TowRequest = TowRequest {
    key: 0,
    wound_id: 0,
    wound: Vec3::ZERO,
    bone: Vec3::ZERO,
    trunk: false,
    tow: Tow { strain: Vec3::ZERO, lean: Vec3::ZERO, axis: Vec3::ZERO, depth: 0.0, both_hands: false },
    stamp_ms: 0,
};
/// The body each blade is in, the part it went through first.
#[derive(Clone, Copy)]
struct TowedBody {
    wound_id: u64,
    parts: [(P, u64); MOST_TOWED],
    count: usize,
    look_at_ms: u64,
}
const MOST_TOWED: usize = 32;
const TOWED0: TowedBody = TowedBody { wound_id: 0, parts: [(core::ptr::null_mut(), 0); MOST_TOWED], count: 0, look_at_ms: 0 };

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum CorpsePinCode {
    #[default]
    Idle = 0,
    Seeking = 1,
    Held = 2,
    Missing = 3,
    Torn = 4,
    Lost = 5,
}

#[derive(Clone, Copy, Default)]
struct CorpsePinRequest {
    seq: u32,
    point: Vec3,
    axis: Vec3,
    bone: Vec3,
    release: bool,
    fresh: bool,
    lift: f32,
    rail: CorpseRail,
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct CorpseRecallRequest {
    seq: u32,
    from: Vec3,
    to: Vec3,
    turn: Quat,
    stamp_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct CorpsePinReport {
    seq: u32,
    code: CorpsePinCode,
    proxy: u32,
    gap: f32,
    slid: f32,
}

#[derive(Clone, Copy, Default)]
struct BodyPushData {
    vel: Vec3,
    block_normal: [Vec3; 2],
    block_count: u8,
    stamp_ms: u64,
    valid: bool,
}

const SYNC0: SyncData = SyncData {
    active: [false; 2],
    player_valid: false,
    time_scale_ok: false,
    hybrid_side: -1,
    katana_side: -1,
    player_pos: Vec3::ZERO,
    stamp_ms: 0,
};
const HT0: HandTargetData = HandTargetData {
    blade3_world: Vec3::ZERO,
    blade3_rot_world: Quat::IDENTITY,
    wrist_world: Vec3::ZERO,
    deploy_scale: 1.0,
    stamp_ms: 0,
    motion: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
};
const RAW0: RawHandModelData = RawHandModelData {
    wrist_model: Vec3::ZERO,
    hand_rot_model: Quat::IDENTITY,
    stamp_ms: 0,
    free_of_phys_hands: false,
    valid: false,
};
const RIG0: ForearmRigData = ForearmRigData {
    rig: ForearmBladeRig {
        shoulder_model: Vec3::ZERO,
        forearm_model: Vec3::ZERO,
        elbow_pole_model: Vec3 { x: 0.0, y: -1.0, z: 0.0 },
        upper_arm_len: 0.28,
        fore_arm_len: 0.26,
        has_shoulder: false,
        dorsal_in_hand: Vec3 { x: 0.0, y: 0.0, z: 1.0 },
        mount_bias: Quat::IDENTITY,
        wrist_offset_in_mount: Vec3::ZERO,
        deploy_scale: 1.0,
        calibrated: false,
    },
    stamp_ms: 0,
};
const SOLVED0: SolvedPoseData = SolvedPoseData {
    active: false,
    touching: false,
    impaling: false,
    blade3_world: Vec3::ZERO,
    blade3_rot_world: Quat::IDENTITY,
    stamp_ms: 0,
    hybrid: false,
    katana: false,
    motion: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
};
const NPC_CAPS0: NpcCapsulesData = NpcCapsulesData {
    count: 0,
    stamp_ms: 0,
    caps: [NpcCapsuleSpec { a: Vec3::ZERO, b: Vec3::ZERO, radius: 0.0, meet_mask: 0 }; MAX_NPC_CAPSULES],
};
const IMPALE_REQ0: ImpaleRequestData = ImpaleRequestData {
    seq: 0,
    side: 0,
    world_point: Vec3::ZERO,
    world_dir: Vec3::ZERO,
    max_slots: 1,
    proxy: 0,
    body: 0,
    stamp_ms: 0,
    unimpale: false,
    valid: false,
};
const IMPULSE_REQ0: ImpulseRequestData = ImpulseRequestData {
    seq: 0,
    world_point: Vec3::ZERO,
    impulse: Vec3::ZERO,
    radius: 0.45,
    stamp_ms: 0,
    valid: false,
};
const CPIN_REQ0: CorpsePinRequest = CorpsePinRequest {
    seq: 0,
    point: Vec3::ZERO,
    axis: Vec3::ZERO,
    bone: Vec3::ZERO,
    release: false,
    fresh: false,
    lift: 0.0,
    rail: CorpseRail { guard: 0.0, wall: 0.0 },
    valid: false,
};
const CRECALL0: CorpseRecallRequest = CorpseRecallRequest {
    seq: 0,
    from: Vec3::ZERO,
    to: Vec3::ZERO,
    turn: Quat::IDENTITY,
    stamp_ms: 0,
};
const CPIN_REP0: CorpsePinReport = CorpsePinReport {
    seq: 0,
    code: CorpsePinCode::Idle,
    proxy: 0,
    gap: 0.0,
    slid: 0.0,
};
const BODY_PUSH0: BodyPushData = BodyPushData {
    vel: Vec3::ZERO,
    block_normal: [Vec3::ZERO; 2],
    block_count: 0,
    stamp_ms: 0,
    valid: false,
};
const MOTION0: TimedArticulation = TimedArticulation {
    value: Articulation { pitch: 0.0, yaw: 0.0, travel: 0.0 },
    stamp: 0,
};

static ENABLED: AtomicBool = AtomicBool::new(false);
static HAS_LIVE_ACTORS: AtomicBool = AtomicBool::new(false);
static FEEDBACK_ACTIVE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static LAST_FEEDBACK_END_MS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static IMPALE_COUNT: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static IMPALE_SEQ_GEN: AtomicU32 = AtomicU32::new(0);
static IMPULSE_SEQ_GEN: AtomicU32 = AtomicU32::new(0);
static CORPSE_PIN_SEQ_GEN: AtomicU32 = AtomicU32::new(0);

// Stats atomics
static STAT_SIM_STEPS: AtomicU64 = AtomicU64::new(0);
static STAT_FETCH_STEPS: AtomicU64 = AtomicU64::new(0);
static STAT_SCENE_CHANGES: AtomicU32 = AtomicU32::new(0);
static STAT_LAST_SCENE: AtomicUsize = AtomicUsize::new(0);
static STAT_ACTIVE_ACTORS: AtomicU32 = AtomicU32::new(0);
static STAT_ACTIVE_NPC: AtomicU32 = AtomicU32::new(0);
static STAT_CONTACTS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static STAT_BIT_L: AtomicU32 = AtomicU32::new(0);
static STAT_BIT_R: AtomicU32 = AtomicU32::new(0);
static STAT_CENSUS_PASSES: AtomicU32 = AtomicU32::new(0);
static STAT_WORLD_MASK_LOW: AtomicU32 = AtomicU32::new(0);
static STAT_CENSUS_STATICS: AtomicI32 = AtomicI32::new(0);
static STAT_CENSUS_READY: AtomicBool = AtomicBool::new(false);
static STAT_FEEDBACK_OFF: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static STAT_FEEDBACK_ANG: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

// Lock-free inter-thread channels
static SYNC_CH: Seq<SyncData> = Seq::new(SYNC0);
static HAND_TARGET_CH: [Seq<HandTargetData>; 2] = [Seq::new(HT0), Seq::new(HT0)];
static HYBRID_TARGET_CH: [Seq<HandTargetData>; 2] = [Seq::new(HT0), Seq::new(HT0)];
static KATANA_TARGET_CH: [Seq<HandTargetData>; 2] = [Seq::new(HT0), Seq::new(HT0)];
static RAW_HAND_CH: [Seq<RawHandModelData>; 2] = [Seq::new(RAW0), Seq::new(RAW0)];
static FOREARM_RIG_CH: [Seq<ForearmRigData>; 2] = [Seq::new(RIG0), Seq::new(RIG0)];
static MOTION_CH: [Seq<TimedArticulation>; 2] = [Seq::new(MOTION0), Seq::new(MOTION0)];
static SOLVED_POSE_CH: [Seq<SolvedPoseData>; 2] = [Seq::new(SOLVED0), Seq::new(SOLVED0)];
static NPC_CAPSULES_CH: Seq<NpcCapsulesData> = Seq::new(NPC_CAPS0);
static IMPALE_REQ_CH: [Seq<ImpaleRequestData>; 2] = [Seq::new(IMPALE_REQ0), Seq::new(IMPALE_REQ0)];
static IMPULSE_REQ_CH: Seq<ImpulseRequestData> = Seq::new(IMPULSE_REQ0);
static TOW_CH: [Seq<TowRequest>; 2] = [Seq::new(TOW0), Seq::new(TOW0)];
static CORPSE_PIN_CH: Seq<CorpsePinRequest> = Seq::new(CPIN_REQ0);
static CORPSE_RECALL_CH: Seq<CorpseRecallRequest> = Seq::new(CRECALL0);
static CORPSE_PIN_REPORT_CH: Seq<CorpsePinReport> = Seq::new(CPIN_REP0);
static BODY_PUSH_CH: Seq<BodyPushData> = Seq::new(BODY_PUSH0);

// Animation worker threads share VRIK filter state per side
struct VrikSideState {
    filter: BladeVrikFilter,
    rig_cache: ForearmBladeRig,
    raw_mount_cache: Quat,
    eval_valid: bool,
    last_qpc_sec: f64,
}

impl VrikSideState {
    const fn new() -> Self {
        Self {
            filter: BladeVrikFilter::new(),
            rig_cache: RIG0.rig,
            raw_mount_cache: Quat::IDENTITY,
            eval_valid: false,
            last_qpc_sec: -1.0,
        }
    }
}

static VRIK_STATE: [Mutex<VrikSideState>; 2] = [
    Mutex::new(VrikSideState::new()),
    Mutex::new(VrikSideState::new()),
];

// ------------------------------------------------------------------ Physics-Thread-Only State

#[derive(Clone, Copy)]
struct ImpaleSlot {
    joint: P,
    body: P,
    saved_user_data: u64,
    suppressed_group_bits: u64,
    body_mass: f32,
    half_span: f32,
    deepest_solved_slide: f32,
    hand_retreat: ImpaleHandRetreat,
    blade_frame: BpTf,
    body_frame: BpTf,
    attached_at_ms: u64,
    lateral_stress_since_ms: u64,
    articulated: bool,
    active: bool,
}

impl ImpaleSlot {
    const EMPTY: Self = Self {
        joint: core::ptr::null_mut(),
        body: core::ptr::null_mut(),
        saved_user_data: 0,
        suppressed_group_bits: 0,
        body_mass: 5.0,
        half_span: 0.256,
        deepest_solved_slide: 0.0,
        hand_retreat: ImpaleHandRetreat {
            prev_wrist: Vec3::ZERO,
            advance: 0.0,
            furthest_advance: 0.0,
            tracked: false,
        },
        blade_frame: BpTf { q: Quat::IDENTITY, p: Vec3::ZERO },
        body_frame: BpTf { q: Quat::IDENTITY, p: Vec3::ZERO },
        attached_at_ms: 0,
        lateral_stress_since_ms: 0,
        articulated: false,
        active: false,
    };
}

#[derive(Clone, Copy)]
struct CorpsePinState {
    anchor: P,
    joint: P,
    body: P,
    saved_user_data: u64,
    want: CorpsePinRequest,
    body_frame: BpTf,
    origin: Vec3,
    seq: u32,
    code: CorpsePinCode,
    seeking: f32,
    next_seek_at: f32,
    brake_accum: f32,
    strained: f32,
    slid: f32,
}

impl CorpsePinState {
    const EMPTY: Self = Self {
        anchor: core::ptr::null_mut(),
        joint: core::ptr::null_mut(),
        body: core::ptr::null_mut(),
        saved_user_data: 0,
        want: CPIN_REQ0,
        body_frame: BpTf { q: Quat::IDENTITY, p: Vec3::ZERO },
        origin: Vec3::ZERO,
        seq: 0,
        code: CorpsePinCode::Idle,
        seeking: 0.0,
        next_seek_at: 0.0,
        brake_accum: 0.0,
        strained: 0.0,
        slid: 0.0,
    };
}

struct EngineState {
    active_scene: P,
    material: P,
    blade_actor: [P; 2],
    blade_shapes: [[P; BLADE_SEGMENT_COUNT]; 2],
    simulating: [bool; 2],
    hybrid_target_used: [bool; 2],
    motion_used: [Articulation; 2],
    last_touching: [bool; 2],
    has_made_spec: [bool; 2],
    made_spec: [BladeCompoundSpec; 2],
    motor: [BladeMotor; 2],
    active_origin: Vec3,

    npc_actor: [P; MAX_NPC_CAPSULES],
    npc_shape: [P; MAX_NPC_CAPSULES],
    npc_live: [bool; MAX_NPC_CAPSULES],
    npc_radius: [f32; MAX_NPC_CAPSULES],
    npc_half: [f32; MAX_NPC_CAPSULES],
    npc_filter: [[u32; 4]; MAX_NPC_CAPSULES],
    npc_pool_logged: bool,

    impale: [[ImpaleSlot; MAX_IMPALE_SLOTS]; 2],
    impale_active_count: [i32; 2],
    handled_impale_seq: [u32; 2],
    last_impale_scan_ms: [u64; 2],
    handled_impulse_seq: u32,

    corpse_pin: CorpsePinState,
    towed: [TowedBody; 2],
    thrust_pierce_until_ms: [u64; 2],
    thrust_pierce_applied: [bool; 2],

    census: BladeCensus,
    census_phase: i32,
    census_next: u32,
    census_retries: i32,
    census_passes: u32,
    enriching: bool,
    scene_entered_ms: u64,
    census_steady_since_ms: u64,
    census_retry_after_ms: u64,
    last_foreign_poll_ms: u64,
    last_census_done_ms: u64,
    census_at: Vec3,
    last_census_player_pos: Vec3,

    filter_ready: bool,
    active_filter: [[u32; 4]; 2],
    active_group_bit_l: u32,
    active_group_bit_r: u32,
    active_world_mask: u64,
    static_world_mask: u64,
    ragdoll_world_mask: u64,
    body_push_smooth: Vec3,
    wall_block_normal: [Vec3; 2],
    wall_block_until_ms: [u64; 2],
    blades_meet: bool,
    blades_meet_logged: bool,
    clash_cooldown_until_ms: u64,
    both_jam_since_ms: u64,
    last_gap_m: [f32; 2],
    has_last_player: bool,
    last_player_pos: Vec3,
    player_pace: Vec3,
    last_player_ms: u64,
    census_logged: bool,
    blade_logged: [bool; 2],
}

static mut ENGINE: Option<EngineState> = None;

unsafe fn engine_mut() -> &'static mut EngineState {
    ENGINE.get_or_insert_with(|| EngineState {
        active_scene: core::ptr::null_mut(),
        material: core::ptr::null_mut(),
        blade_actor: [core::ptr::null_mut(); 2],
        blade_shapes: [[core::ptr::null_mut(); BLADE_SEGMENT_COUNT]; 2],
        simulating: [false; 2],
        hybrid_target_used: [false; 2],
        motion_used: [Articulation::default(); 2],
        last_touching: [false; 2],
        has_made_spec: [false; 2],
        made_spec: [BladeCompoundSpec::default(); 2],
        motor: [BladeMotor::new(), BladeMotor::new()],
        active_origin: Vec3::ZERO,

        npc_actor: [core::ptr::null_mut(); MAX_NPC_CAPSULES],
        npc_shape: [core::ptr::null_mut(); MAX_NPC_CAPSULES],
        npc_live: [false; MAX_NPC_CAPSULES],
        npc_radius: [0.0; MAX_NPC_CAPSULES],
        npc_half: [0.0; MAX_NPC_CAPSULES],
        npc_filter: [[0; 4]; MAX_NPC_CAPSULES],
        npc_pool_logged: false,

        impale: [[ImpaleSlot::EMPTY; MAX_IMPALE_SLOTS]; 2],
        impale_active_count: [0; 2],
        handled_impale_seq: [0; 2],
        last_impale_scan_ms: [0; 2],
        handled_impulse_seq: 0,

        corpse_pin: CorpsePinState::EMPTY,
        towed: [TOWED0; 2],
        thrust_pierce_until_ms: [0; 2],
        thrust_pierce_applied: [false; 2],

        census: BladeCensus::new(),
        census_phase: 0,
        census_next: 0,
        census_retries: 0,
        census_passes: 0,
        enriching: false,
        scene_entered_ms: 0,
        census_steady_since_ms: 0,
        census_retry_after_ms: 0,
        last_foreign_poll_ms: 0,
        last_census_done_ms: 0,
        census_at: Vec3::ZERO,
        last_census_player_pos: Vec3::ZERO,

        filter_ready: false,
        active_filter: [[0; 4]; 2],
        active_group_bit_l: 0,
        active_group_bit_r: 0,
        active_world_mask: 0,
        static_world_mask: 0,
        ragdoll_world_mask: 0,
        body_push_smooth: Vec3::ZERO,
        wall_block_normal: [Vec3::ZERO; 2],
        wall_block_until_ms: [0; 2],
        blades_meet: false,
        blades_meet_logged: false,
        clash_cooldown_until_ms: 0,
        both_jam_since_ms: 0,
        last_gap_m: [0.0; 2],
        has_last_player: false,
        last_player_pos: Vec3::ZERO,
        player_pace: Vec3::ZERO,
        last_player_ms: 0,
        census_logged: false,
        blade_logged: [false; 2],
    })
}

// ------------------------------------------------------------------ Typed PhysX Calls (Shared Proved Table)

#[inline]
unsafe fn px_create_material(physics: P, sf: f32, df: f32, rest: f32) -> P {
    at::<unsafe extern "C" fn(P, f32, f32, f32) -> P>(physics, px::CREATE_MATERIAL)(physics, sf, df, rest)
}
#[inline]
unsafe fn px_create_rigid_dynamic(physics: P, pose: &PxTf) -> P {
    at::<unsafe extern "C" fn(P, *const PxTf) -> P>(physics, px::CREATE_RIGID_DYNAMIC)(physics, pose)
}
#[inline]
unsafe fn px_create_sim_shape(physics: P, geom: *const c_void, mat: P) -> P {
    let mats = [mat];
    let flags: u8 = 1; // eSIMULATION_SHAPE only: invisible to raycasts/camera/AI/CCT
    at::<unsafe extern "C" fn(P, *const c_void, *const P, u16, bool, *const u8) -> P>(physics, px::CREATE_SHAPE)(
        physics,
        geom,
        mats.as_ptr(),
        1,
        true,
        &flags,
    )
}
#[inline]
unsafe fn px_shape_flags(sh: P) -> u8 {
    let mut f = 0u8;
    at::<unsafe extern "C" fn(P, *mut u8) -> P>(sh, px::SHAPE_GET_FLAGS)(sh, &mut f);
    f
}
#[inline]
unsafe fn px_global_pose(a: P) -> BpTf {
    let mut t = PxTf::default();
    at::<unsafe extern "C" fn(P, *mut PxTf)>(a, px::GET_GLOBAL_POSE)(a, &mut t);
    to_bp_tf(t)
}
#[inline]
unsafe fn px_set_global_pose(a: P, pose: BpTf, wake: bool) {
    let p = from_bp_tf(pose);
    at::<unsafe extern "C" fn(P, *const PxTf, bool)>(a, px::SET_GLOBAL_POSE)(a, &p, wake);
}
#[inline]
unsafe fn px_lin_vel(a: P) -> Vec3 {
    let mut v = [0.0f32; 3];
    at::<unsafe extern "C" fn(P, *mut f32)>(a, px::GET_LINEAR_VELOCITY)(a, v.as_mut_ptr());
    Vec3::from_arr(v)
}
#[inline]
unsafe fn px_set_lin_vel(a: P, v: Vec3, wake: bool) {
    let arr = v.to_arr();
    at::<unsafe extern "C" fn(P, *const f32, bool)>(a, px::SET_LINEAR_VELOCITY)(a, arr.as_ptr(), wake);
}
#[inline]
unsafe fn px_ang_vel(a: P) -> Vec3 {
    let mut w = [0.0f32; 3];
    at::<unsafe extern "C" fn(P, *mut f32)>(a, px::GET_ANGULAR_VELOCITY)(a, w.as_mut_ptr());
    Vec3::from_arr(w)
}
#[inline]
unsafe fn px_set_ang_vel(a: P, w: Vec3, wake: bool) {
    let arr = w.to_arr();
    at::<unsafe extern "C" fn(P, *const f32, bool)>(a, px::SET_ANGULAR_VELOCITY)(a, arr.as_ptr(), wake);
}
#[inline]
unsafe fn px_wake_up(a: P) {
    at::<unsafe extern "C" fn(P)>(a, px::WAKE_UP)(a);
}
#[inline]
unsafe fn px_actor_user_data(a: P) -> u64 {
    *((a as *const u8).add(0x10) as *const u64)
}
#[inline]
unsafe fn px_set_actor_user_data(a: P, val: usize) {
    *((a as *mut u8).add(0x10) as *mut usize) = val;
}
#[inline]
unsafe fn is_dynamic_actor(a: P) -> bool {
    !a.is_null() && px::dll() != 0 && *(a as *const usize) == px::dll() + px::DYNAMIC_TABLE
}
#[inline]
unsafe fn impaled_actor_alive(a: P, saved_ud: u64) -> bool {
    saved_ud != 0 && saved_ud != !0u64 && is_dynamic_actor(a) && px_actor_user_data(a) == saved_ud
}

// D6Joint helpers
#[inline]
unsafe fn px_joint_release(j: P) {
    at::<unsafe extern "C" fn(P)>(j, D6_SLOT_RELEASE)(j);
}
#[inline]
unsafe fn px_joint_actors(j: P) -> (P, P) {
    let (mut a0, mut a1) = (core::ptr::null_mut(), core::ptr::null_mut());
    at::<unsafe extern "C" fn(P, *mut P, *mut P)>(j, D6_SLOT_GET_ACTORS)(j, &mut a0, &mut a1);
    (a0, a1)
}
#[inline]
unsafe fn px_joint_set_flag(j: P, flag: u16, val: bool) {
    at::<unsafe extern "C" fn(P, u16, bool)>(j, D6_SLOT_SET_FLAG)(j, flag, val);
}
#[inline]
unsafe fn px_joint_flags(j: P) -> u16 {
    let mut f = 0u16;
    at::<unsafe extern "C" fn(P, *mut u16) -> P>(j, D6_SLOT_GET_FLAGS)(j, &mut f);
    f
}
#[inline]
unsafe fn px_joint_scene(j: P) -> P {
    at::<unsafe extern "C" fn(P) -> P>(j, D6_SLOT_GET_SCENE)(j)
}
#[inline]
unsafe fn px_d6_set_motion(j: P, axis: i32, motion: i32) {
    at::<unsafe extern "C" fn(P, i32, i32)>(j, D6_SLOT_SET_MOTION)(j, axis, motion);
}
#[inline]
unsafe fn px_d6_get_motion(j: P, axis: i32) -> i32 {
    at::<unsafe extern "C" fn(P, i32) -> i32>(j, D6_SLOT_GET_MOTION)(j, axis)
}
#[inline]
unsafe fn px_d6_set_linear_limit(j: P, limit: &PxJointLinearLimit) {
    at::<unsafe extern "C" fn(P, *const PxJointLinearLimit)>(j, D6_SLOT_SET_LINEAR_LIMIT)(j, limit);
}

// ------------------------------------------------------------------ Physics-Thread Ownership Helper

/// True if `a` belongs to Blade Protocol's PhysX engine (used by PhysHands `census.rs` to stay mutually exclusive).
pub unsafe fn is_own_actor(a: P) -> bool {
    if a.is_null() {
        return true;
    }
    let Some(e) = ENGINE.as_ref() else { return false };
    if a == e.blade_actor[0] || a == e.blade_actor[1] || a == e.corpse_pin.anchor {
        return true;
    }
    e.npc_actor.iter().any(|&n| n == a)
}

unsafe fn ensure_material(e: &mut EngineState) -> bool {
    if !e.material.is_null() {
        return true;
    }
    let physics = px::physics();
    if physics.is_null() {
        return false;
    }
    e.material = px_create_material(physics, 0.06, 0.05, 0.0);
    if e.material.is_null() {
        return false;
    }
    if *(e.material as *const usize) == px::dll() + px::MATERIAL_TABLE {
        at::<unsafe extern "C" fn(P, i32)>(e.material, px::MATERIAL_SET_FRICTION_COMBINE)(e.material, px::COMBINE_MIN);
        at::<unsafe extern "C" fn(P, i32)>(e.material, px::MATERIAL_SET_RESTITUTION_COMBINE)(e.material, px::COMBINE_MIN);
    }
    true
}

fn clear_published_poses(now_ms: u64) {
    let off = SolvedPoseData { stamp_ms: now_ms, ..SOLVED0 };
    SOLVED_POSE_CH[0].write(&off);
    SOLVED_POSE_CH[1].write(&off);
    BODY_PUSH_CH.write(&BodyPushData { stamp_ms: now_ms, ..BODY_PUSH0 });
}

unsafe fn update_engine_stats(e: &EngineState) {
    let mut actors = 0u32;
    let mut any_alloc = !e.corpse_pin.anchor.is_null();
    for s in 0..2 {
        if !e.blade_actor[s].is_null() {
            any_alloc = true;
            if e.simulating[s] {
                actors += 1;
            }
        }
    }
    let mut npc_active = 0u32;
    for i in 0..MAX_NPC_CAPSULES {
        if !e.npc_actor[i].is_null() {
            any_alloc = true;
            if e.npc_live[i] {
                npc_active += 1;
            }
        }
    }
    HAS_LIVE_ACTORS.store(any_alloc, Release);
    STAT_CENSUS_READY.store(e.filter_ready, Relaxed);
    STAT_ACTIVE_ACTORS.store(actors, Relaxed);
    STAT_ACTIVE_NPC.store(npc_active, Relaxed);
    STAT_BIT_L.store(e.active_group_bit_l, Relaxed);
    STAT_BIT_R.store(e.active_group_bit_r, Relaxed);
    STAT_CENSUS_STATICS.store(e.census.static_count(), Relaxed);
    STAT_CENSUS_PASSES.store(e.census_passes, Relaxed);
    STAT_WORLD_MASK_LOW.store((e.active_world_mask & 0xFFFF_FFFF) as u32, Relaxed);
}

/// Abandon stale actors belonging to a destroyed REDengine PhysX scene (never call removeActor/release on them).
pub unsafe fn on_scene_change(new_scene: P) {
    let now_ms = tick_ms();
    let e = engine_mut();
    if new_scene == e.active_scene {
        return;
    }
    abandon_scene(e, new_scene, now_ms);
}

unsafe fn abandon_scene(e: &mut EngineState, new_scene: P, now_ms: u64) {
    e.active_scene = new_scene;
    e.towed = [TOWED0; 2];
    for s in 0..2 {
        e.impale[s] = [ImpaleSlot::EMPTY; MAX_IMPALE_SLOTS];
        e.impale_active_count[s] = 0;
        IMPALE_COUNT[s].store(0, Relaxed);
        e.thrust_pierce_until_ms[s] = 0;
        e.thrust_pierce_applied[s] = false;
        e.blade_actor[s] = core::ptr::null_mut();
        e.blade_shapes[s] = [core::ptr::null_mut(); BLADE_SEGMENT_COUNT];
        e.simulating[s] = false;
        e.hybrid_target_used[s] = false;
        e.last_touching[s] = false;
        e.has_made_spec[s] = false;
        e.motor[s].reset();
        e.blade_logged[s] = false;
    }
    e.npc_actor = [core::ptr::null_mut(); MAX_NPC_CAPSULES];
    e.npc_shape = [core::ptr::null_mut(); MAX_NPC_CAPSULES];
    e.npc_live = [false; MAX_NPC_CAPSULES];
    e.npc_radius = [0.0; MAX_NPC_CAPSULES];
    e.npc_half = [0.0; MAX_NPC_CAPSULES];
    e.npc_filter = [[0; 4]; MAX_NPC_CAPSULES];
    e.npc_pool_logged = false;

    let pin_seq = e.corpse_pin.seq;
    let was_pinned = e.corpse_pin.code != CorpsePinCode::Idle;
    e.corpse_pin = CorpsePinState::EMPTY;
    e.corpse_pin.seq = pin_seq;
    if was_pinned {
        CORPSE_PIN_REPORT_CH.write(&CorpsePinReport {
            seq: pin_seq,
            code: CorpsePinCode::Torn,
            proxy: 0,
            gap: 0.0,
            slid: 0.0,
        });
    }
    e.census.reset();
    e.census_phase = 0;
    e.census_next = 0;
    e.census_retries = 0;
    e.census_passes = 0;
    e.enriching = false;
    e.scene_entered_ms = now_ms;
    e.census_steady_since_ms = 0;
    e.census_retry_after_ms = 0;
    e.last_foreign_poll_ms = 0;
    e.last_census_done_ms = 0;
    e.filter_ready = false;
    e.active_filter = [[0; 4]; 2];
    e.active_group_bit_l = 0;
    e.active_group_bit_r = 0;
    e.active_world_mask = 0;
    e.static_world_mask = 0;
    e.ragdoll_world_mask = 0;
    e.body_push_smooth = Vec3::ZERO;
    e.wall_block_normal = [Vec3::ZERO; 2];
    e.wall_block_until_ms = [0; 2];
    e.blades_meet = false;
    e.blades_meet_logged = false;
    e.clash_cooldown_until_ms = 0;
    e.both_jam_since_ms = 0;
    e.last_gap_m = [0.0; 2];
    e.has_last_player = false;
    e.last_player_pos = Vec3::ZERO;
    e.player_pace = Vec3::ZERO;
    e.last_player_ms = 0;
    e.census_logged = false;
    clear_published_poses(now_ms);
    update_engine_stats(e);
}

unsafe fn rebuild_and_apply_blade_filters(e: &mut EngineState, sc: P) {
    let now_ms = tick_ms();
    let dynamic_non_static = e.active_world_mask & !e.static_world_mask;
    let mut exclude = [0u64; 2];
    for side in 0..2 {
        for k in 0..MAX_IMPALE_SLOTS {
            if e.impale[side][k].active {
                exclude[side] |= e.impale[side][k].suppressed_group_bits;
            }
        }
        let piercing = e.thrust_pierce_until_ms[side] != 0 && now_ms < e.thrust_pierce_until_ms[side];
        e.thrust_pierce_applied[side] = piercing;
        if piercing {
            exclude[side] |= dynamic_non_static;
        }
    }
    let mask_l = (e.active_world_mask & !exclude[0])
        | if e.blades_meet { 1u64 << e.active_group_bit_r } else { 0 };
    let mask_r = (e.active_world_mask & !exclude[1])
        | if e.blades_meet { 1u64 << e.active_group_bit_l } else { 0 };
    e.active_filter[0][2] = (mask_l & 0xFFFF_FFFF) as u32;
    e.active_filter[0][3] = (mask_l >> 32) as u32;
    e.active_filter[1][2] = (mask_r & 0xFFFF_FFFF) as u32;
    e.active_filter[1][3] = (mask_r >> 32) as u32;
    for side in 0..2 {
        if e.blade_actor[side].is_null() {
            continue;
        }
        let mut any = false;
        for i in 0..BLADE_SEGMENT_COUNT {
            let sh = e.blade_shapes[side][i];
            if !sh.is_null() {
                px::set_sim_filter(sh, &e.active_filter[side]);
                any = true;
            }
        }
        if any {
            px::reset_filtering(sc, e.blade_actor[side]);
        }
    }
}

unsafe fn release_impale_slot(e: &mut EngineState, sc: P, side: usize, idx: usize, refresh_filter: bool) {
    if side >= 2 || idx >= MAX_IMPALE_SLOTS {
        return;
    }
    let had_suppressed = e.impale[side][idx].suppressed_group_bits != 0;
    let joint = e.impale[side][idx].joint;
    if !joint.is_null() {
        if !sc.is_null() && sc == e.active_scene && px_joint_scene(joint) == sc {
            px_joint_release(joint);
        }
    }
    e.impale[side][idx] = ImpaleSlot::EMPTY;
    if refresh_filter && had_suppressed && !sc.is_null() && sc == e.active_scene && e.filter_ready {
        rebuild_and_apply_blade_filters(e, sc);
    }
}

unsafe fn release_blade_impales(e: &mut EngineState, sc: P, side: usize, refresh_filter: bool) {
    if side >= 2 {
        return;
    }
    let mut had_suppressed = false;
    for k in 0..MAX_IMPALE_SLOTS {
        if e.impale[side][k].active || !e.impale[side][k].joint.is_null() {
            if e.impale[side][k].suppressed_group_bits != 0 {
                had_suppressed = true;
            }
            release_impale_slot(e, sc, side, k, false);
        }
    }
    e.impale_active_count[side] = 0;
    IMPALE_COUNT[side].store(0, Relaxed);
    if refresh_filter && had_suppressed && !sc.is_null() && sc == e.active_scene && e.filter_ready {
        rebuild_and_apply_blade_filters(e, sc);
    }
}

unsafe fn release_corpse_pin(e: &mut EngineState, sc: P, keep_anchor: bool) {
    let here = !sc.is_null() && sc == e.active_scene;
    if !e.corpse_pin.joint.is_null() {
        let mut a1 = core::ptr::null_mut();
        if here && px_joint_scene(e.corpse_pin.joint) == sc {
            let (_, body) = px_joint_actors(e.corpse_pin.joint);
            a1 = body;
        }
        let alive = !a1.is_null() && a1 == e.corpse_pin.body && impaled_actor_alive(a1, e.corpse_pin.saved_user_data);
        if here {
            px_joint_release(e.corpse_pin.joint);
        }
        if alive && (px::rigid_body_flags(a1) & 1) == 0 {
            px_wake_up(a1);
        }
    }
    e.corpse_pin.joint = core::ptr::null_mut();
    e.corpse_pin.body = core::ptr::null_mut();
    e.corpse_pin.saved_user_data = 0;
    e.corpse_pin.strained = 0.0;
    if !keep_anchor && !e.corpse_pin.anchor.is_null() {
        if here {
            at::<unsafe extern "C" fn(P, P, bool)>(sc, px::REMOVE_ACTOR)(sc, e.corpse_pin.anchor, true);
            at::<unsafe extern "C" fn(P)>(e.corpse_pin.anchor, px::RELEASE)(e.corpse_pin.anchor);
        }
        e.corpse_pin.anchor = core::ptr::null_mut();
    }
}

unsafe fn destroy_all_actors(e: &mut EngineState, sc: P, now_ms: u64) {
    if e.corpse_pin.code != CorpsePinCode::Idle {
        release_corpse_pin(e, sc, false);
        e.corpse_pin.code = CorpsePinCode::Idle;
        CORPSE_PIN_REPORT_CH.write(&CorpsePinReport {
            seq: e.corpse_pin.seq,
            code: CorpsePinCode::Torn,
            proxy: 0,
            gap: 0.0,
            slid: 0.0,
        });
    }
    for s in 0..2 {
        release_blade_impales(e, sc, s, false);
        if !e.blade_actor[s].is_null() {
            at::<unsafe extern "C" fn(P, P, bool)>(sc, px::REMOVE_ACTOR)(sc, e.blade_actor[s], true);
            at::<unsafe extern "C" fn(P)>(e.blade_actor[s], px::RELEASE)(e.blade_actor[s]);
            e.blade_actor[s] = core::ptr::null_mut();
            e.blade_shapes[s] = [core::ptr::null_mut(); BLADE_SEGMENT_COUNT];
            e.simulating[s] = false;
            e.last_touching[s] = false;
            e.has_made_spec[s] = false;
            e.motor[s].reset();
        }
    }
    for i in 0..MAX_NPC_CAPSULES {
        if !e.npc_actor[i].is_null() {
            at::<unsafe extern "C" fn(P, P, bool)>(sc, px::REMOVE_ACTOR)(sc, e.npc_actor[i], true);
            at::<unsafe extern "C" fn(P)>(e.npc_actor[i], px::RELEASE)(e.npc_actor[i]);
            e.npc_actor[i] = core::ptr::null_mut();
            e.npc_shape[i] = core::ptr::null_mut();
            e.npc_live[i] = false;
            e.npc_radius[i] = 0.0;
            e.npc_half[i] = 0.0;
            e.npc_filter[i] = [0; 4];
        }
    }
    e.blades_meet = false;
    e.clash_cooldown_until_ms = 0;
    e.both_jam_since_ms = 0;
    e.last_gap_m = [0.0; 2];
    e.body_push_smooth = Vec3::ZERO;
    e.wall_block_normal = [Vec3::ZERO; 2];
    e.wall_block_until_ms = [0; 2];
    e.has_last_player = false;
    e.player_pace = Vec3::ZERO;
    clear_published_poses(now_ms);
    update_engine_stats(e);
}

unsafe fn set_blade_mass_and_inertia(a: P, spec: &BladeCompoundSpec) {
    let cmass = from_bp_tf(BpTf { q: Quat::IDENTITY, p: spec.local_com });
    at::<unsafe extern "C" fn(P, *const PxTf)>(a, px::SET_CMASS_LOCAL_POSE)(a, &cmass);
    at::<unsafe extern "C" fn(P, f32)>(a, px::SET_MASS)(a, BladeMotor::MASS_KG);
    // Isotropic inertia + zero damping -> zero free-air gyroscopic torque -> zero false contacts!
    let s2 = spec.scale * spec.scale;
    let iso = (0.028 * s2).max(0.024);
    let inertia = [iso, iso, iso];
    at::<unsafe extern "C" fn(P, *const f32)>(a, px::SET_INERTIA)(a, inertia.as_ptr());
}

unsafe fn ensure_blade_actor(e: &mut EngineState, sc: P, side: usize, start_pose: BpTf, spec: &BladeCompoundSpec) -> bool {
    if !e.blade_actor[side].is_null() {
        return true;
    }
    if !ensure_material(e) || !spec.valid {
        return false;
    }
    let physics = px::physics();
    let start_px = from_bp_tf(start_pose);
    let a = px_create_rigid_dynamic(physics, &start_px);
    if a.is_null() {
        return false;
    }
    let mut created_shapes = [core::ptr::null_mut(); BLADE_SEGMENT_COUNT];
    for i in 0..BLADE_SEGMENT_COUNT {
        let geom = BoxGeometry { kind: px::GEOM_BOX, half: spec.boxes[i].half };
        let sh = px_create_sim_shape(physics, (&geom as *const BoxGeometry).cast(), e.material);
        if sh.is_null() {
            at::<unsafe extern "C" fn(P)>(a, px::RELEASE)(a);
            return false;
        }
        let lp = from_bp_tf(BpTf { q: Quat::IDENTITY, p: spec.boxes[i].center });
        at::<unsafe extern "C" fn(P, *const PxTf)>(sh, px::SHAPE_SET_LOCAL_POSE)(sh, &lp);
        at::<unsafe extern "C" fn(P, f32)>(sh, px::SHAPE_SET_CONTACT_OFFSET)(sh, BLADE_CONTACT_OFFSET_M);
        px::set_sim_filter(sh, &e.active_filter[side]);
        let attached = at::<unsafe extern "C" fn(P, P) -> bool>(a, px::ATTACH_SHAPE)(a, sh);
        at::<unsafe extern "C" fn(P)>(sh, px::SHAPE_RELEASE)(sh);
        if !attached {
            at::<unsafe extern "C" fn(P)>(a, px::RELEASE)(a);
            return false;
        }
        created_shapes[i] = sh;
    }
    set_blade_mass_and_inertia(a, spec);
    at::<unsafe extern "C" fn(P, i32, bool)>(a, px::SET_ACTOR_FLAG)(a, px::DISABLE_GRAVITY, true);
    at::<unsafe extern "C" fn(P, i32, bool)>(a, px::SET_RIGID_BODY_FLAG)(a, px::ENABLE_CCD, true);
    at::<unsafe extern "C" fn(P, f32)>(a, px::SET_LINEAR_DAMPING)(a, 0.0);
    at::<unsafe extern "C" fn(P, f32)>(a, px::SET_ANGULAR_DAMPING)(a, 0.0);
    at::<unsafe extern "C" fn(P, f32)>(a, px::SET_MAX_ANGULAR_VELOCITY)(a, 200.0);
    at::<unsafe extern "C" fn(P, f32)>(a, px::SET_MAX_DEPENETRATION)(a, 2.5);
    at::<unsafe extern "C" fn(P, u32, u32)>(a, px::SET_SOLVER_ITERATIONS)(a, 24, 8);
    px_set_actor_user_data(a, !0usize);
    at::<unsafe extern "C" fn(P, P, *const c_void)>(sc, px::ADD_ACTOR)(sc, a, core::ptr::null());

    e.blade_actor[side] = a;
    e.blade_shapes[side] = created_shapes;
    e.simulating[side] = true;
    e.has_made_spec[side] = true;
    e.made_spec[side] = *spec;
    e.motor[side].reset();
    if !e.blade_logged[side] {
        e.blade_logged[side] = true;
        cvr_host::vlog!(
            "[bp_blade] compound blade created: side={} scale={:.3} bit={} mask={:08x}{:08x}\n",
            if side == 0 { "L" } else { "R" },
            spec.scale,
            if side == 0 { e.active_group_bit_l } else { e.active_group_bit_r },
            e.active_filter[side][3],
            e.active_filter[side][2]
        );
    }
    true
}

unsafe fn update_blade_profile(e: &mut EngineState, side: usize, spec: &BladeCompoundSpec, now_ms: u64) {
    if e.blade_actor[side].is_null() || e.motor[side].is_touching(now_ms) {
        return;
    }
    let prior = &e.made_spec[side];
    if !spec.valid || (prior.katana == spec.katana && (spec.scale - prior.scale).abs() < 0.02) {
        return;
    }
    for i in 0..BLADE_SEGMENT_COUNT {
        let sh = e.blade_shapes[side][i];
        if sh.is_null() {
            continue;
        }
        let geom = BoxGeometry { kind: px::GEOM_BOX, half: spec.boxes[i].half };
        at::<unsafe extern "C" fn(P, *const c_void)>(sh, px::SHAPE_SET_GEOMETRY)(sh, (&geom as *const BoxGeometry).cast());
        let lp = from_bp_tf(BpTf { q: Quat::IDENTITY, p: spec.boxes[i].center });
        at::<unsafe extern "C" fn(P, *const PxTf)>(sh, px::SHAPE_SET_LOCAL_POSE)(sh, &lp);
    }
    set_blade_mass_and_inertia(e.blade_actor[side], spec);
    e.made_spec[side] = *spec;
    e.motor[side].clear_gave();
}

fn update_player_pace(e: &mut EngineState, sync: &SyncData, sync_fresh: bool, now_ms: u64) {
    if !sync_fresh || !sync.player_valid {
        e.has_last_player = false;
        e.player_pace = Vec3::ZERO;
        return;
    }
    if !e.has_last_player {
        e.last_player_pos = sync.player_pos;
        e.last_player_ms = now_ms;
        e.has_last_player = true;
        e.player_pace = Vec3::ZERO;
        return;
    }
    let delta = vsub(sync.player_pos, e.last_player_pos);
    let dist = len3(delta);
    let elapsed_ms = now_ms.saturating_sub(e.last_player_ms);
    if dist < 1e-4 {
        if elapsed_ms > 120 {
            e.player_pace = Vec3::ZERO;
        }
        return;
    }
    e.last_player_pos = sync.player_pos;
    e.last_player_ms = now_ms;
    if dist > 1.0 || !(4..=120).contains(&elapsed_ms) {
        e.player_pace = Vec3::ZERO;
        return;
    }
    e.player_pace = clamp_len3(vmul(delta, 1000.0 / elapsed_ms as f32), 15.0);
}

unsafe fn step_blade_clash(e: &mut EngineState, sc: P, now_ms: u64) {
    let both_live = e.filter_ready
        && !e.blade_actor[0].is_null()
        && !e.blade_actor[1].is_null()
        && e.simulating[0]
        && e.simulating[1];
    let mut next_meet = e.blades_meet;
    if !both_live {
        next_meet = false;
        e.both_jam_since_ms = 0;
    } else {
        let pl = px_global_pose(e.blade_actor[0]);
        let pr = px_global_pose(e.blade_actor[1]);
        let cl = vadd(pl.p, qrot(pl.q, e.made_spec[0].local_com));
        let cr = vadd(pr.p, qrot(pr.q, e.made_spec[1].local_com));
        let center_dist = if finite3(cl) && finite3(cr) { len3(vsub(cl, cr)) } else { 0.0 };
        if !e.blades_meet {
            e.both_jam_since_ms = 0;
            if now_ms >= e.clash_cooldown_until_ms && center_dist >= 0.06 {
                next_meet = true;
            }
        } else {
            let jammed = e.last_touching[0] && e.last_touching[1] && e.last_gap_m[0] > 0.22 && e.last_gap_m[1] > 0.22;
            if jammed {
                if e.both_jam_since_ms == 0 {
                    e.both_jam_since_ms = now_ms;
                }
                if now_ms.saturating_sub(e.both_jam_since_ms) >= 220 {
                    next_meet = false;
                    e.both_jam_since_ms = 0;
                    e.clash_cooldown_until_ms = now_ms + 220;
                }
            } else {
                e.both_jam_since_ms = 0;
            }
        }
    }
    if next_meet != e.blades_meet {
        e.blades_meet = next_meet;
        rebuild_and_apply_blade_filters(e, sc);
        if next_meet && !e.blades_meet_logged {
            e.blades_meet_logged = true;
            cvr_host::vlog!("[bp_blade] physical blade-to-blade clash enabled\n");
        }
    }
}

unsafe fn note_physhands_foreign_bits(e: &mut EngineState) {
    if census::filter_ready {
        e.census.note_foreign_shape(super::body::hand_filter);
        let extra = census::bit_left
            | census::bit_right
            | census::bit_self_left
            | census::bit_self_right
            | census::bit_person_left
            | census::bit_person_right;
        if extra != 0 {
            e.census.note_foreign_shape([(extra & 0xFFFF_FFFF) as u32, (extra >> 32) as u32, 0, 0]);
        }
    }
}

unsafe fn sample_census_actor(e: &mut EngineState, a: P, is_ragdoll_agg: bool) {
    if is_own_actor(a) {
        return;
    }
    let mut kind = px::actor_type(a);
    if kind != 0 && kind != 1 && kind != 4 {
        return;
    }
    if kind == 4 {
        kind = 1;
    }
    if px_actor_user_data(a) == !0u64 {
        let mut shapes = [core::ptr::null_mut(); 8];
        let n = px::shapes(a, &mut shapes).min(8) as usize;
        for &sh in &shapes[..n] {
            if !sh.is_null() {
                e.census.note_foreign_shape(px::sim_filter(sh));
            }
        }
        return;
    }
    let b = px::world_bounds(a);
    let dx = out_of_range(e.census_at.x, b.lo[0], b.hi[0]);
    let dy = out_of_range(e.census_at.y, b.lo[1], b.hi[1]);
    let dz = out_of_range(e.census_at.z, b.lo[2], b.hi[2]);
    if !(dx * dx + dy * dy + dz * dz <= CENSUS_RADIUS_M * CENSUS_RADIUS_M) {
        return;
    }
    let mut shapes = [core::ptr::null_mut(); 8];
    let n = px::shapes(a, &mut shapes).min(8) as usize;
    if n == 0 {
        return;
    }
    let h2 = dx * dx + dy * dy;
    let by_player = h2 <= NEAR_PLAYER_RADIUS_M * NEAR_PLAYER_RADIUS_M
        && b.hi[2] >= e.census_at.z - 0.2
        && b.lo[2] <= e.census_at.z + 2.1;
    let (mut is_kin, mut is_heavy) = (false, false);
    if kind == 1 {
        is_kin = (px::rigid_body_flags(a) & 1) != 0;
        is_heavy = px::mass(a) > BladeCensus::HEAVY_MASS_KG;
    }
    let is_ragdoll = is_ragdoll_agg && kind == 1 && !is_kin;
    for &sh in &shapes[..n] {
        if sh.is_null() {
            continue;
        }
        let w = px::sim_filter(sh);
        let mut is_cap = false;
        let (mut rad, mut half) = (0.0, 0.0);
        if is_kin && px::geometry_type(sh) == px::GEOM_CAPSULE {
            if let Some(c) = px::capsule(sh) {
                is_cap = true;
                rad = c.radius;
                half = c.half_height;
            }
        }
        e.census.record_shape(w, kind == 0, is_kin, is_heavy, by_player, is_cap, rad, half, is_ragdoll);
    }
}

unsafe fn step_census(e: &mut EngineState, sc: P, sync: &SyncData, sync_fresh: bool, now_ms: u64) {
    if e.census_phase == 3 {
        if !e.filter_ready || !sync_fresh || !sync.player_valid || e.census_passes >= MAX_ENRICH_PASSES {
            return;
        }
        let moved = len3(vsub(sync.player_pos, e.last_census_player_pos));
        let since = now_ms.saturating_sub(e.last_census_done_ms);
        if moved >= ENRICH_MOVE_THRESHOLD_M || since >= ENRICH_INTERVAL_MS {
            e.census_at = vsub(sync.player_pos, e.active_origin);
            e.last_census_player_pos = sync.player_pos;
            e.census_next = 0;
            e.enriching = true;
            e.census_phase = 1;
        }
        return;
    }
    if e.census_phase == 0 {
        if !sync_fresh || !sync.player_valid {
            e.census_steady_since_ms = 0;
            return;
        }
        if e.census_retry_after_ms != 0 && now_ms < e.census_retry_after_ms {
            return;
        }
        if e.census_steady_since_ms == 0 {
            e.census_steady_since_ms = now_ms;
        }
        let steady_ms = now_ms.saturating_sub(e.census_steady_since_ms);
        let scene_ms = now_ms.saturating_sub(e.scene_entered_ms);
        if steady_ms < PHYS_HANDS_MIN_LEAD_MS || scene_ms < PHYS_HANDS_MIN_LEAD_MS {
            return;
        }
        if steady_ms < PHYS_HANDS_LEAD_MS && !census::filter_ready {
            if now_ms.saturating_sub(e.last_foreign_poll_ms) < 200 {
                return;
            }
            e.last_foreign_poll_ms = now_ms;
            let dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0);
            let mut ph_live = false;
            for i in 0..dyn_count as usize {
                let a = census::listed[i];
                if a.is_null() || is_own_actor(a) {
                    continue;
                }
                if px_actor_user_data(a) == !0u64 {
                    ph_live = true;
                    break;
                }
            }
            if !ph_live {
                return;
            }
        }
        e.census.reset();
        note_physhands_foreign_bits(e);
        e.census_at = vsub(sync.player_pos, e.active_origin);
        e.last_census_player_pos = sync.player_pos;
        e.census_next = 0;
        e.enriching = false;
        e.census_phase = 1;
        return;
    }
    let slice = if e.enriching { CENSUS_ENRICH_SLICE } else { CENSUS_ACTOR_SLICE };
    if e.census_phase == 1 {
        let count = px::scene_actors(sc, 1 | 2, &mut census::listed, 0);
        let end = (e.census_next + slice).min(count);
        for i in e.census_next..end {
            sample_census_actor(e, census::listed[i as usize], false);
        }
        e.census_next = end;
        if end >= count {
            e.census_next = 0;
            e.census_phase = 2;
        }
        return;
    }
    if e.census_phase == 2 {
        let count = px::scene_aggregates(sc, &mut census::listed, 0);
        let end = (e.census_next + CENSUS_AGGREGATE_SLICE).min(count);
        let mut members = [core::ptr::null_mut(); 64];
        for i in e.census_next..end {
            let ag = census::listed[i as usize];
            if ag.is_null() {
                continue;
            }
            let n = px::aggregate_actors(ag, &mut members).min(64) as usize;
            let mut dyn_non_kin = 0u32;
            for &mem in &members[..n] {
                if mem.is_null() || is_own_actor(mem) {
                    continue;
                }
                let k = px::actor_type(mem);
                if (k == 1 || k == 4) && (px::rigid_body_flags(mem) & 1) == 0 {
                    dyn_non_kin += 1;
                }
            }
            let is_ragdoll_agg = dyn_non_kin >= 3;
            for &mem in &members[..n] {
                sample_census_actor(e, mem, is_ragdoll_agg);
            }
        }
        e.census_next = end;
        if end < count {
            return;
        }
        note_physhands_foreign_bits(e);
        let res = e.census.build_filter(e.active_group_bit_l, e.active_group_bit_r);
        if e.enriching {
            e.census_phase = 3;
            e.enriching = false;
            e.last_census_done_ms = now_ms;
            e.census_passes += 1;
            if res.ok {
                let next_ragdoll = e.ragdoll_world_mask | res.ragdoll_world_mask;
                let next_static = e.static_world_mask | res.static_world_mask;
                let next_world = (e.active_world_mask | res.world_mask) & !next_ragdoll;
                if next_world != e.active_world_mask
                    || next_static != e.static_world_mask
                    || next_ragdoll != e.ragdoll_world_mask
                {
                    e.ragdoll_world_mask = next_ragdoll;
                    e.static_world_mask = next_static;
                    e.active_world_mask = next_world;
                    rebuild_and_apply_blade_filters(e, sc);
                }
            }
            update_engine_stats(e);
            return;
        }
        if res.ok && (e.census.static_count() >= 10 || e.census_retries >= 5) {
            e.active_filter[0] = res.filter_l;
            e.active_filter[1] = res.filter_r;
            e.active_group_bit_l = res.group_bit_l;
            e.active_group_bit_r = res.group_bit_r;
            e.active_world_mask = res.world_mask;
            e.static_world_mask = res.static_world_mask;
            e.ragdoll_world_mask = res.ragdoll_world_mask;
            e.filter_ready = true;
            e.census_phase = 3;
            e.last_census_done_ms = now_ms;
            e.census_passes = 1;
            if !e.census_logged {
                e.census_logged = true;
                cvr_host::vlog!(
                    "[bp_blade] census ready: statics={} lights={} groups={} bits={}/{} mask={:016x} ragdoll_excl={:016x}\n",
                    e.census.static_count(),
                    e.census.light_count(),
                    e.census.group_count(),
                    e.active_group_bit_l,
                    e.active_group_bit_r,
                    e.active_world_mask,
                    e.ragdoll_world_mask
                );
            }
        } else if e.census_retries < 5 {
            e.census_retries += 1;
            e.census_phase = 0;
            e.census_steady_since_ms = 0;
            e.census_retry_after_ms = now_ms + 2500;
        } else {
            e.census_phase = 3;
            e.filter_ready = false;
        }
        update_engine_stats(e);
    }
}

unsafe fn park_npc_capsule(e: &mut EngineState, i: usize) {
    if !e.npc_actor[i].is_null() && e.npc_live[i] {
        at::<unsafe extern "C" fn(P, i32, bool)>(e.npc_actor[i], px::SET_ACTOR_FLAG)(
            e.npc_actor[i],
            px::DISABLE_SIMULATION,
            true,
        );
        e.npc_live[i] = false;
    }
}

unsafe fn step_npc_capsules(e: &mut EngineState, sc: P, allow_people: bool, now_ms: u64) {
    let data = if allow_people && e.filter_ready {
        NPC_CAPSULES_CH.read().filter(|d| now_ms < d.stamp_ms || now_ms - d.stamp_ms <= 220)
    } else {
        None
    };
    let n = data.map_or(0, |d| (d.count as usize).min(MAX_NPC_CAPSULES));
    if n > 0 && !ensure_material(e) {
        for i in 0..MAX_NPC_CAPSULES {
            park_npc_capsule(e, i);
        }
        return;
    }
    let bit_l = 1u64 << e.active_group_bit_l;
    let bit_r = 1u64 << e.active_group_bit_r;
    let physics = px::physics();

    for i in 0..MAX_NPC_CAPSULES {
        let Some(d) = data.filter(|_| i < n) else {
            park_npc_capsule(e, i);
            continue;
        };
        let spec = d.caps[i];
        let meet = spec.meet_mask & 3;
        if meet == 0 {
            park_npc_capsule(e, i);
            continue;
        }
        let a_px = vsub(spec.a, e.active_origin);
        let b_px = vsub(spec.b, e.active_origin);
        let Some((pose, half)) = compute_capsule_pose(a_px, b_px, spec.radius) else {
            park_npc_capsule(e, i);
            continue;
        };
        let mask = (if meet & 1 != 0 { bit_l } else { 0 }) | (if meet & 2 != 0 { bit_r } else { 0 });
        let filter = [0u32, 0u32, (mask & 0xFFFF_FFFF) as u32, (mask >> 32) as u32];
        let geom = CapsuleGeometry { kind: px::GEOM_CAPSULE, radius: spec.radius, half_height: half };

        if e.npc_actor[i].is_null() {
            let px_pose = from_bp_tf(pose);
            let a = px_create_rigid_dynamic(physics, &px_pose);
            if a.is_null() {
                break;
            }
            at::<unsafe extern "C" fn(P, i32, bool)>(a, px::SET_RIGID_BODY_FLAG)(a, 1, true); // eKINEMATIC
            let sh = px_create_sim_shape(physics, (&geom as *const CapsuleGeometry).cast(), e.material);
            if sh.is_null() {
                at::<unsafe extern "C" fn(P)>(a, px::RELEASE)(a);
                break;
            }
            at::<unsafe extern "C" fn(P, f32)>(sh, px::SHAPE_SET_CONTACT_OFFSET)(sh, BLADE_CONTACT_OFFSET_M);
            px::set_sim_filter(sh, &filter);
            let attached = at::<unsafe extern "C" fn(P, P) -> bool>(a, px::ATTACH_SHAPE)(a, sh);
            at::<unsafe extern "C" fn(P)>(sh, px::SHAPE_RELEASE)(sh);
            if !attached {
                at::<unsafe extern "C" fn(P)>(a, px::RELEASE)(a);
                break;
            }
            px_set_actor_user_data(a, !0usize);
            at::<unsafe extern "C" fn(P, P, *const c_void)>(sc, px::ADD_ACTOR)(sc, a, core::ptr::null());
            e.npc_actor[i] = a;
            e.npc_shape[i] = sh;
            e.npc_live[i] = true;
            e.npc_radius[i] = spec.radius;
            e.npc_half[i] = half;
            e.npc_filter[i] = filter;
            if !e.npc_pool_logged {
                e.npc_pool_logged = true;
                cvr_host::vlog!("[bp_blade] living-NPC capsules active (count={})\n", n);
            }
        } else {
            if (spec.radius - e.npc_radius[i]).abs() > 1.5e-2 || (half - e.npc_half[i]).abs() > 1.5e-2 {
                at::<unsafe extern "C" fn(P, *const c_void)>(e.npc_shape[i], px::SHAPE_SET_GEOMETRY)(
                    e.npc_shape[i],
                    (&geom as *const CapsuleGeometry).cast(),
                );
                e.npc_radius[i] = spec.radius;
                e.npc_half[i] = half;
            }
            if e.npc_filter[i] != filter {
                px::set_sim_filter(e.npc_shape[i], &filter);
                e.npc_filter[i] = filter;
                px::reset_filtering(sc, e.npc_actor[i]);
            }
            if !e.npc_live[i] {
                at::<unsafe extern "C" fn(P, i32, bool)>(e.npc_actor[i], px::SET_ACTOR_FLAG)(
                    e.npc_actor[i],
                    px::DISABLE_SIMULATION,
                    false,
                );
                e.npc_live[i] = true;
            }
            px_set_global_pose(e.npc_actor[i], pose, true);
        }
    }
}

fn is_body_already_impaled(e: &EngineState, a: P) -> bool {
    for s in 0..2 {
        for k in 0..MAX_IMPALE_SLOTS {
            if e.impale[s][k].active && e.impale[s][k].body == a {
                return true;
            }
        }
    }
    false
}

unsafe fn read_actor_groups(e: &EngineState, a: P) -> u64 {
    if a.is_null() || is_own_actor(a) {
        return 0;
    }
    let mut shapes = [core::ptr::null_mut(); 4];
    let ns = px::shapes(a, &mut shapes).min(4) as usize;
    let mut bits = 0u64;
    let foreign = e.census.foreign_group_mask();
    for &sh in &shapes[..ns] {
        if sh.is_null() || (px_shape_flags(sh) & 1) == 0 {
            continue;
        }
        let w = px::sim_filter(sh);
        let grp = u64::from(w[0]) | (u64::from(w[1]) << 32);
        if grp == 0 || grp == !0u64 || (grp & foreign) != 0 {
            continue;
        }
        bits |= grp;
    }
    bits
}

unsafe fn find_impale_candidate(
    e: &EngineState,
    sc: P,
    side: usize,
    blade_pose: BpTf,
    req: &ImpaleRequestData,
) -> Option<(P, u64, f32, u64, bool)> {
    let sc_scale = e.made_spec[side].scale;
    let sx = if side == 0 { 1.0 } else { -1.0 };
    let axis = qrot(blade_pose.q, Vec3::new(sx, 0.0, 0.0));
    let min_align = if req.proxy != 0 { 0.45 } else { 0.25 };
    if dot3(axis, req.world_dir) < min_align {
        return None;
    }
    let seg_a = vadd(blade_pose.p, qrot(blade_pose.q, Vec3::new(-0.105 * sx * sc_scale, 0.0, 0.0)));
    let seg_b = vadd(blade_pose.p, qrot(blade_pose.q, Vec3::new(0.408 * sx * sc_scale, 0.0, 0.0)));
    let mut prefer_px = vsub(req.world_point, e.active_origin);
    if req.proxy == 0 {
        let ab = vsub(seg_b, seg_a);
        let ab2 = dot3(ab, ab);
        let t = if ab2 > 1e-6 { (dot3(vsub(prefer_px, seg_a), ab) / ab2).clamp(0.0, 1.0) } else { 0.72 };
        let on_blade = vadd(seg_a, vmul(ab, t));
        if len3(vsub(prefer_px, on_blade)) > 0.14 {
            prefer_px = vadd(seg_a, vmul(ab, 0.72));
        }
    }

    let mut best_actor = core::ptr::null_mut();
    let mut best_agg = core::ptr::null_mut();
    let mut best_agg_count = 0u32;
    let mut best_score = 1e9f32;
    let mut best_ud = 0u64;
    let mut best_mass = 5.0f32;
    let mut best_groups = 0u64;

    let mut inspect = |a: P, agg_ptr: P, agg_members: u32| -> bool {
        if a.is_null() || is_own_actor(a) || is_body_already_impaled(e, a) || !is_dynamic_actor(a) {
            return false;
        }
        let ud = px_actor_user_data(a);
        if ud == 0 || ud == !0u64 {
            return false;
        }
        let traced = req.proxy != 0;
        if traced && ((ud as u32) != req.proxy || (((ud >> 32) & 0xFFFF) as u32) != req.body) {
            return false;
        }
        for slot in &e.impale[side] {
            if slot.active && (slot.saved_user_data as u32) == (ud as u32) {
                return false;
            }
        }
        let is_kin = (px::rigid_body_flags(a) & 1) != 0;
        let m = px::mass(a);
        let b = to_bp_bounds(px::world_bounds(a));
        let is_agg_ragdoll = !agg_ptr.is_null() && agg_members >= 4;
        let max_dist = if traced { 0.18 } else if is_agg_ragdoll { 0.30 } else { 0.15 };
        let Some(mut score) = score_impale_candidate(m, b, is_kin, seg_a, seg_b, prefer_px, max_dist) else {
            return false;
        };
        if is_agg_ragdoll {
            score -= 0.055;
        }
        if (2.5..=10.0).contains(&m) {
            score -= 0.022;
        }
        if score >= best_score {
            return false;
        }
        let body_groups = read_actor_groups(e, a);
        if body_groups == 0 {
            return false;
        }
        let met = traced || !agg_ptr.is_null() || (body_groups & (e.active_world_mask | e.ragdoll_world_mask)) != 0;
        if !met {
            return false;
        }
        best_actor = a;
        best_agg = agg_ptr;
        best_agg_count = agg_members;
        best_score = score;
        best_ud = ud;
        best_mass = m;
        best_groups = body_groups;
        true
    };

    let mut found_agg = false;
    let agg_count = px::scene_aggregates(sc, &mut census::listed, 0);
    let mut members = [core::ptr::null_mut(); 64];
    for i in 0..agg_count as usize {
        let ag = census::listed[i];
        if ag.is_null() {
            continue;
        }
        let n = px::aggregate_actors(ag, &mut members).min(64);
        for &m in &members[..n as usize] {
            if inspect(m, ag, n) {
                found_agg = true;
            }
        }
    }
    let mut dyn_count = 0u32;
    if !found_agg || req.proxy == 0 {
        dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0);
        for i in 0..dyn_count as usize {
            inspect(census::listed[i], core::ptr::null_mut(), 0);
        }
    }
    drop(inspect);

    if best_actor.is_null() {
        return None;
    }
    let best_proxy = best_ud as u32;
    let mut proxy_bone_count = 0u32;
    if !best_agg.is_null() {
        let n = px::aggregate_actors(best_agg, &mut members).min(64) as usize;
        for &m in &members[..n] {
            if !m.is_null() && !is_own_actor(m) && is_dynamic_actor(m) && (px_actor_user_data(m) as u32) == best_proxy {
                proxy_bone_count += 1;
            }
            best_groups |= read_actor_groups(e, m);
        }
    } else if best_proxy != 0 && dyn_count > 0 {
        // Reuse the dynamic actor list already fetched in `census::listed[..dyn_count]` (zero redundant full-scene scans).
        for i in 0..dyn_count as usize {
            let a = census::listed[i];
            if a.is_null() || is_own_actor(a) || !is_dynamic_actor(a) {
                continue;
            }
            if (px_actor_user_data(a) as u32) == best_proxy {
                proxy_bone_count += 1;
                best_groups |= read_actor_groups(e, a);
            }
        }
    }
    Some((best_actor, best_ud, best_mass, best_groups, best_agg_count >= 4 || proxy_bone_count >= 4))
}

unsafe fn step_impale_rails(e: &mut EngineState, sc: P, dt: f32, now_ms: u64) {
    let safe_dt = dt.clamp(0.004, 0.05);
    let d6_factory = d6_factory_fn();
    for side in 0..2 {
        let blade = e.blade_actor[side];
        let blade_live = !blade.is_null() && e.simulating[side] && e.has_made_spec[side];
        if !blade_live || d6_factory.is_none() {
            release_blade_impales(e, sc, side, true);
            continue;
        }
        let factory = d6_factory.unwrap();
        if e.thrust_pierce_applied[side] && now_ms >= e.thrust_pierce_until_ms[side] {
            e.thrust_pierce_until_ms[side] = 0;
            rebuild_and_apply_blade_filters(e, sc);
        }
        if let Some(req) = IMPALE_REQ_CH[side].read().filter(|r| r.valid && r.seq != e.handled_impale_seq[side]) {
            if req.unimpale {
                e.thrust_pierce_until_ms[side] = 0;
                release_blade_impales(e, sc, side, true);
                e.handled_impale_seq[side] = req.seq;
            } else if now_ms < req.stamp_ms || now_ms - req.stamp_ms <= 950 {
                if e.thrust_pierce_until_ms[side] < now_ms + 280 {
                    e.thrust_pierce_until_ms[side] = now_ms + 280;
                    if !e.thrust_pierce_applied[side] && e.filter_ready {
                        rebuild_and_apply_blade_filters(e, sc);
                    }
                }
                let cap = req.max_slots.clamp(1, MAX_IMPALE_SLOTS as i32);
                let mut live_now = 0i32;
                let mut free_idx = None;
                for k in 0..MAX_IMPALE_SLOTS {
                    if e.impale[side][k].active {
                        live_now += 1;
                    } else if free_idx.is_none() {
                        free_idx = Some(k);
                    }
                }
                if live_now >= cap || free_idx.is_none() {
                    e.handled_impale_seq[side] = req.seq;
                } else if let Some(slot_idx) = free_idx {
                    if now_ms.saturating_sub(e.last_impale_scan_ms[side]) >= 100 {
                    e.last_impale_scan_ms[side] = now_ms;
                    let blade_pose = px_global_pose(blade);
                    if let Some((cand, ud, body_mass, body_groups, articulated)) =
                        find_impale_candidate(e, sc, side, blade_pose, &req)
                    {
                        let body_pose = px_global_pose(cand);
                        let mut prefer_px = vsub(req.world_point, e.active_origin);
                        if req.proxy == 0 && len3(vsub(prefer_px, body_pose.p)) > 0.16 {
                            prefer_px = body_pose.p;
                        }
                        let mut frames = build_blade_rail_frames(side, e.made_spec[side].scale, blade_pose, body_pose, prefer_px);
                        if frames.is_none() && req.proxy == 0 && articulated && finite3(body_pose.p) && finite_q(body_pose.q) {
                            let mut bq = blade_pose.q;
                            let mut tq = body_pose.q;
                            if qnorm(&mut bq) && qnorm(&mut tq) {
                                let sc_s = e.made_spec[side].scale.clamp(0.5, 2.0);
                                let sx = if side == 0 { 1.0 } else { -1.0 };
                                let (min_x, max_x) = (-0.105 * sc_s, 0.408 * sc_s);
                                let half_span = 0.5 * (max_x - min_x);
                                let bf = BpTf {
                                    p: Vec3::new(0.5 * (min_x + max_x) * sx, 0.0, 0.0),
                                    q: if side == 0 { Quat::IDENTITY } else { Quat::new(0.0, 1.0, 0.0, 0.0) },
                                };
                                let bfw_q = qmul(bq, bf.q);
                                let b_mid = vadd(blade_pose.p, qrot(bq, bf.p));
                                let r_ax = norm3(qrot(bfw_q, Vec3::new(1.0, 0.0, 0.0)), Vec3::new(1.0, 0.0, 0.0));
                                let raw_proj = dot3(vsub(body_pose.p, b_mid), r_ax);
                                let clamped = raw_proj.clamp(-half_span + 0.025, half_span - 0.130);
                                let perp_gap = len3(vsub(body_pose.p, vadd(b_mid, vmul(r_ax, clamped))));
                                let mut bof_q = qmul(qconj(tq), bfw_q);
                                if qnorm(&mut bof_q) && perp_gap <= 0.24 && raw_proj >= -half_span - 0.08 && raw_proj <= half_span + 0.12 {
                                    frames = Some((bf, BpTf { p: Vec3::ZERO, q: bof_q }, half_span, clamped));
                                }
                            }
                        }
                        if let Some((blade_frame, body_frame, half_span, initial_slide)) = frames {
                            let bf_px = from_bp_tf(blade_frame);
                            let bof_px = from_bp_tf(body_frame);
                            let joint = factory(px::physics(), blade, &bf_px, cand, &bof_px);
                            if !joint.is_null() {
                                px_d6_set_motion(joint, 0, D6_MOTION_LIMITED);
                                for ax in 1..=5 {
                                    px_d6_set_motion(joint, ax, D6_MOTION_LOCKED);
                                }
                                let mut motion_ok = px_d6_get_motion(joint, 0) == D6_MOTION_LIMITED;
                                for ax in 1..=5 {
                                    motion_ok = motion_ok && px_d6_get_motion(joint, ax) == D6_MOTION_LOCKED;
                                }
                                if motion_ok {
                                    let lim = PxJointLinearLimit::new(half_span);
                                    px_d6_set_linear_limit(joint, &lim);
                                    let heavy = articulated || body_mass >= 3.5;
                                    px_joint_set_flag(joint, D6_FLAG_PROJECT_TO_ACTOR0, true);
                                    px_joint_set_flag(joint, D6_FLAG_PROJECT_TO_ACTOR1, false);
                                    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_PROJ_LIN_TOL)(joint, if heavy { 0.012 } else { 0.010 });
                                    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_PROJ_ANG_TOL)(joint, if heavy { 0.06 } else { 0.05 });
                                    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_INV_MASS_SCALE0)(joint, if heavy { 0.03 } else { 0.12 });
                                    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_INV_INERTIA_SCALE0)(joint, if heavy { 0.04 } else { 0.16 });
                                    px_wake_up(cand);
                                    e.impale[side][slot_idx] = ImpaleSlot {
                                        joint,
                                        body: cand,
                                        saved_user_data: ud,
                                        suppressed_group_bits: body_groups & !e.static_world_mask,
                                        body_mass,
                                        half_span,
                                        deepest_solved_slide: initial_slide,
                                        hand_retreat: ImpaleHandRetreat::default(),
                                        blade_frame,
                                        body_frame,
                                        attached_at_ms: now_ms,
                                        lateral_stress_since_ms: 0,
                                        articulated,
                                        active: true,
                                    };
                                    e.thrust_pierce_until_ms[side] = 0;
                                    rebuild_and_apply_blade_filters(e, sc);
                                    e.handled_impale_seq[side] = req.seq;
                                } else {
                                    px_joint_release(joint);
                                }
                            }
                        }
                    }
                    }
                }
            } else {
                e.handled_impale_seq[side] = req.seq;
            }
        }

        // Maintain, damp, and release existing slots
        let blade_pose = px_global_pose(blade);
        let blade_vel = px_lin_vel(blade);
        let blade_ang = px_ang_vel(blade);
        let blade_com = qrot(blade_pose.q, e.made_spec[side].local_com);
        let hand_ch = if e.made_spec[side].katana {
            &KATANA_TARGET_CH[side]
        } else if e.hybrid_target_used[side] {
            &HYBRID_TARGET_CH[side]
        } else {
            &HAND_TARGET_CH[side]
        };
        let hand = hand_ch.read().filter(|h| {
            finite3(h.blade3_world) && finite3(h.wrist_world) && now_ms >= h.stamp_ms && now_ms - h.stamp_ms <= 150
        });
        let mut active_count = 0i32;
        for k in 0..MAX_IMPALE_SLOTS {
            if !e.impale[side][k].active || e.impale[side][k].joint.is_null() {
                continue;
            }
            let (a0, a1) = px_joint_actors(e.impale[side][k].joint);
            let flags = px_joint_flags(e.impale[side][k].joint);
            let alive = a0 == blade
                && a1 == e.impale[side][k].body
                && (flags & 1) == 0
                && px_joint_scene(e.impale[side][k].joint) == sc
                && impaled_actor_alive(e.impale[side][k].body, e.impale[side][k].saved_user_data);
            if !alive {
                release_impale_slot(e, sc, side, k, true);
                continue;
            }
            let body_pose = px_global_pose(e.impale[side][k].body);
            let held_ms = now_ms.saturating_sub(e.impale[side][k].attached_at_ms);
            let Some((slide_from_mid, perp_dist, axis_world, align_cos)) = evaluate_impale_slide(
                blade_pose,
                e.impale[side][k].blade_frame,
                body_pose,
                e.impale[side][k].body_frame,
            ) else {
                release_impale_slot(e, sc, side, k, true);
                continue;
            };
            if held_ms >= 260 && (perp_dist > 0.18 || align_cos < 0.55) {
                release_impale_slot(e, sc, side, k, true);
                continue;
            }
            let mut body_vel = px_lin_vel(e.impale[side][k].body);
            e.impale[side][k].deepest_solved_slide = e.impale[side][k].deepest_solved_slide.min(slide_from_mid);
            let hand_retreat = hand.map_or(0.0, |h| e.impale[side][k].hand_retreat.update(h.wrist_world, axis_world));
            let mut hand_slide = slide_from_mid;
            if let Some(h) = hand {
                let hand_blade_pose = BpTf { q: h.blade3_rot_world, p: vsub(h.blade3_world, e.active_origin) };
                if let Some(raw_slide) = compute_raw_impale_slide(
                    hand_blade_pose,
                    e.impale[side][k].blade_frame,
                    body_pose,
                    e.impale[side][k].body_frame,
                ) {
                    hand_slide = raw_slide;
                }
                let hand_gap = vsub(hand_blade_pose.p, blade_pose.p);
                let hand_perp = len3(vsub(hand_gap, vmul(axis_world, dot3(hand_gap, axis_world))));
                if held_ms >= 320 && hand_perp > 0.58 {
                    if e.impale[side][k].lateral_stress_since_ms == 0 {
                        e.impale[side][k].lateral_stress_since_ms = now_ms;
                    }
                    if now_ms.saturating_sub(e.impale[side][k].lateral_stress_since_ms) >= 350 {
                        release_impale_slot(e, sc, side, k, true);
                        continue;
                    }
                } else {
                    e.impale[side][k].lateral_stress_since_ms = 0;
                }
            }
            if hand.is_some()
                && held_ms >= 160
                && impale_withdrawn(slide_from_mid, hand_slide, hand_retreat, e.impale[side][k].half_span)
            {
                release_impale_slot(e, sc, side, k, true);
                continue;
            }
            let rail_arm = vsub(
                vadd(qrot(blade_pose.q, e.impale[side][k].blade_frame.p), vmul(axis_world, slide_from_mid)),
                blade_com,
            );
            let rail_vel = vadd(blade_vel, cvr_physhands::bp_blade_math::cross3(blade_ang, rail_arm));
            if should_detach_slid_off_tip(
                held_ms,
                slide_from_mid,
                e.impale[side][k].half_span,
                dot3(vsub(body_vel, rail_vel), axis_world),
                axis_world.z,
                hand_retreat,
            ) {
                release_impale_slot(e, sc, side, k, true);
                continue;
            }
            let heavy = e.impale[side][k].articulated || e.impale[side][k].body_mass >= 3.5;
            let damping_rate = impale_entry_damping(
                slide_from_mid,
                e.impale[side][k].half_span,
                dot3(vsub(rail_vel, body_vel), axis_world),
                e.impale[side][k].body_mass,
            );
            let mut blade_lin_out = blade_vel;
            let mut body_vel_changed = false;
            if damping_rate > 0.0
                && damp_impale_slide(
                    &mut blade_lin_out,
                    &mut body_vel,
                    axis_world,
                    BladeMotor::MASS_KG,
                    e.impale[side][k].body_mass,
                    damping_rate,
                    safe_dt,
                    false,
                    heavy,
                )
            {
                body_vel_changed = true;
                if heavy {
                    px_set_lin_vel(blade, blade_lin_out, true);
                    e.motor[side].sync_given_lin_vel(blade_lin_out);
                }
            }
            if heavy {
                if let Some(h) = hand {
                    let hand_z = h.blade3_world.z - e.active_origin.z;
                    let lift_pull = hand_z - blade_pose.p.z;
                    if lift_pull > 0.02 || blade_lin_out.z > 0.15 {
                        let assist = (lift_pull * 32.0 + blade_lin_out.z.max(0.0) * 4.0).clamp(0.0, 9.2);
                        let target_z = (blade_lin_out.z + 0.7).min(3.6);
                        if body_vel.z < target_z {
                            body_vel.z = target_z.min(body_vel.z + assist * safe_dt);
                            body_vel_changed = true;
                        }
                    }
                }
            }
            if body_vel_changed {
                px_set_lin_vel(e.impale[side][k].body, body_vel, true);
            }
            active_count += 1;
        }
        e.impale_active_count[side] = active_count;
        IMPALE_COUNT[side].store(active_count, Relaxed);
    }
}

unsafe fn each_actor_body<F: FnMut(P, u64, bool)>(sc: P, mut f: F) {
    let mut visit = |a: P| {
        if a.is_null() || is_own_actor(a) || !is_dynamic_actor(a) {
            return;
        }
        let ud = px_actor_user_data(a);
        if ud != 0 && ud != !0u64 {
            f(a, ud, (px::rigid_body_flags(a) & 1) != 0);
        }
    };
    let mut members = [core::ptr::null_mut(); 64];
    let agg_count = px::scene_aggregates(sc, &mut census::listed, 0);
    for i in 0..agg_count as usize {
        let ag = census::listed[i];
        if ag.is_null() {
            continue;
        }
        let n = px::aggregate_actors(ag, &mut members).min(64) as usize;
        for &m in &members[..n] {
            visit(m);
        }
    }
    let dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0);
    for i in 0..dyn_count as usize {
        visit(census::listed[i]);
    }
}

unsafe fn find_corpse_body(sc: P, point_px: Vec3, bone_px: Vec3, max_gap: f32, trunk_wound: bool) -> Option<(P, u64)> {
    let mut best = core::ptr::null_mut();
    let mut best_score = 1e9f32;
    let mut best_ud = 0u64;
    let usable = |a: P| -> Option<u64> {
        if a.is_null() || is_own_actor(a) || !is_dynamic_actor(a) {
            return None;
        }
        let ud = px_actor_user_data(a);
        (ud != 0 && ud != !0u64 && (px::rigid_body_flags(a) & 1) == 0).then_some(ud)
    };
    let mut inspect = |a: P, ud: u64| -> bool {
        let Some(mut score) = score_corpse_body(
            px::mass(a),
            to_bp_bounds(px::world_bounds(a)),
            px_global_pose(a).p,
            point_px,
            bone_px,
            max_gap,
        ) else {
            return false;
        };
        if trunk_wound && human_limb(((ud >> 32) & 0xFFFF) as u32) {
            score += 0.35;
        }
        if score < best_score {
            best = a;
            best_score = score;
            best_ud = ud;
            return true;
        }
        false
    };
    let mut found_agg = false;
    let mut members = [core::ptr::null_mut(); 64];
    let agg_count = px::scene_aggregates(sc, &mut census::listed, 0);
    for i in 0..agg_count as usize {
        let ag = census::listed[i];
        if ag.is_null() {
            continue;
        }
        let n = px::aggregate_actors(ag, &mut members).min(64) as usize;
        if n < 4 {
            continue;
        }
        for &m in &members[..n] {
            if let Some(ud) = usable(m) {
                if inspect(m, ud) {
                    found_agg = true;
                }
            }
        }
    }
    if found_agg {
        drop(inspect);
        return Some((best, best_ud));
    }
    // O(N) pass: collect nearby usable candidates first, then count proxy multiplicity linearly (never O(N^2)!).
    let dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0) as usize;
    let mut nearby: [(P, u64); 64] = [(core::ptr::null_mut(), 0); 64];
    let mut nearby_n = 0usize;
    let mut proxy_counts: [(u32, u32); 64] = [(0, 0); 64];
    let mut proxy_n = 0usize;
    for i in 0..dyn_count {
        let a = census::listed[i];
        let Some(ud) = usable(a) else { continue };
        let b = px::world_bounds(a);
        if out_of_range(point_px.x, b.lo[0], b.hi[0]) > max_gap + 1.5
            || out_of_range(point_px.y, b.lo[1], b.hi[1]) > max_gap + 1.5
            || out_of_range(point_px.z, b.lo[2], b.hi[2]) > max_gap + 1.5
        {
            continue;
        }
        let px_id = ud as u32;
        if let Some(slot) = proxy_counts[..proxy_n].iter_mut().find(|s| s.0 == px_id) {
            slot.1 += 1;
        } else if proxy_n < 64 {
            proxy_counts[proxy_n] = (px_id, 1);
            proxy_n += 1;
        }
        if nearby_n < 64
            && out_of_range(point_px.x, b.lo[0], b.hi[0]) <= max_gap
            && out_of_range(point_px.y, b.lo[1], b.hi[1]) <= max_gap
            && out_of_range(point_px.z, b.lo[2], b.hi[2]) <= max_gap
        {
            nearby[nearby_n] = (a, ud);
            nearby_n += 1;
        }
    }
    for &(a, ud) in &nearby[..nearby_n] {
        let px_id = ud as u32;
        if proxy_counts[..proxy_n].iter().any(|&(p, c)| p == px_id && c >= 4) {
            inspect(a, ud);
        }
    }
    drop(inspect);
    (!best.is_null()).then_some((best, best_ud))
}

unsafe fn bind_corpse_pin(e: &mut EngineState, sc: P, body: P, ud: u64) -> bool {
    let Some(factory) = d6_factory_fn() else { return false };
    let Some((anchor_pose, body_frame)) = corpse_pin_frames(
        px_global_pose(body),
        vsub(e.corpse_pin.want.point, e.active_origin),
        e.corpse_pin.want.axis,
        e.corpse_pin.want.rail,
        e.corpse_pin.slid,
    ) else {
        return false;
    };
    if e.corpse_pin.anchor.is_null() {
        let px_pose = from_bp_tf(anchor_pose);
        let a = px_create_rigid_dynamic(px::physics(), &px_pose);
        if a.is_null() {
            return false;
        }
        at::<unsafe extern "C" fn(P, i32, bool)>(a, px::SET_RIGID_BODY_FLAG)(a, 1, true);
        px_set_actor_user_data(a, !0usize);
        at::<unsafe extern "C" fn(P, P, *const c_void)>(sc, px::ADD_ACTOR)(sc, a, core::ptr::null());
        e.corpse_pin.anchor = a;
    } else {
        px_set_global_pose(e.corpse_pin.anchor, anchor_pose, true);
    }
    e.corpse_pin.origin = e.active_origin;
    let centre = PxTf::default();
    let bf_px = from_bp_tf(body_frame);
    let joint = factory(px::physics(), e.corpse_pin.anchor, &centre, body, &bf_px);
    if joint.is_null() {
        return false;
    }
    let slides = e.corpse_pin.want.rail.slides();
    let mut ok = true;
    for ax in 0..=5 {
        let motion = if ax == 3 {
            D6_MOTION_FREE
        } else if ax == 0 && slides {
            D6_MOTION_LIMITED
        } else {
            D6_MOTION_LOCKED
        };
        px_d6_set_motion(joint, ax, motion);
        ok = ok && px_d6_get_motion(joint, ax) == motion;
    }
    if !ok {
        px_joint_release(joint);
        return false;
    }
    if slides {
        let lim = PxJointLinearLimit::new(e.corpse_pin.want.rail.half());
        px_d6_set_linear_limit(joint, &lim);
    }
    px_joint_set_flag(joint, D6_FLAG_PROJECT_TO_ACTOR0, true);
    px_joint_set_flag(joint, D6_FLAG_PROJECT_TO_ACTOR1, false);
    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_PROJ_LIN_TOL)(joint, 0.03);
    at::<unsafe extern "C" fn(P, f32)>(joint, D6_SLOT_SET_PROJ_ANG_TOL)(joint, 0.12);
    e.corpse_pin.body_frame = body_frame;
    e.corpse_pin.joint = joint;
    e.corpse_pin.body = body;
    e.corpse_pin.saved_user_data = ud;
    e.corpse_pin.strained = 0.0;
    px_wake_up(body);
    true
}

unsafe fn brake_corpse(sc: P, proxy: u32, axis: Vec3, change: f32) {
    let slow = |a: P, parts: &mut u32| {
        if a.is_null() || is_own_actor(a) || !is_dynamic_actor(a) {
            return;
        }
        let ud = px_actor_user_data(a);
        if ud == 0 || ud == !0u64 || (ud as u32) != proxy || (px::rigid_body_flags(a) & 1) != 0 {
            return;
        }
        *parts += 1;
        let vel = px_lin_vel(a);
        let along = dot3(vel, axis);
        let kept = corpse_rail_brake(along, change);
        if kept != along {
            px_set_lin_vel(a, vadd(vel, vmul(axis, kept - along)), false);
        }
    };
    let mut parts = 0u32;
    let mut members = [core::ptr::null_mut(); 64];
    let agg_count = px::scene_aggregates(sc, &mut census::listed, 0);
    for i in 0..agg_count as usize {
        if parts >= 4 {
            return;
        }
        let ag = census::listed[i];
        if ag.is_null() {
            continue;
        }
        let n = px::aggregate_actors(ag, &mut members).min(64) as usize;
        for &m in &members[..n] {
            slow(m, &mut parts);
        }
    }
    if parts >= 4 {
        return;
    }
    let dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0);
    for i in 0..dyn_count as usize {
        slow(census::listed[i], &mut parts);
    }
}

unsafe fn catch_corpse(e: &EngineState, sc: P) -> Option<(P, u64)> {
    let pin = &e.corpse_pin;
    let bone = vsub(pin.want.bone, e.active_origin);
    let nail = vsub(pin.want.point, e.active_origin);
    let back = CORPSE_RECALL_CH.read().filter(|r| r.seq == pin.seq);
    let from = back.map_or(bone, |b| vsub(b.from, e.active_origin));

    let mut seen = [(0u32, 0u32); 24];
    let mut kinds = 0usize;
    each_actor_body(sc, |a, ud, kin| {
        if kin {
            return;
        }
        let at = px_global_pose(a).p;
        if len3(vsub(at, bone)) > 1.2 && len3(vsub(at, from)) > 1.2 {
            return;
        }
        let p = ud as u32;
        if let Some(slot) = seen[..kinds].iter_mut().find(|s| s.0 == p) {
            slot.1 += 1;
        } else if kinds < 24 {
            seen[kinds] = (p, 1);
            kinds += 1;
        }
    });
    let mut proxy = 0u32;
    for &(p, cnt) in &seen[..kinds] {
        if cnt >= 10 {
            proxy = proxy.max(p);
        }
    }
    if proxy == 0 {
        return None;
    }

    let mut parts = [core::ptr::null_mut(); 64];
    let mut ids = [0u64; 64];
    let mut middles = [Vec3::ZERO; 64];
    let mut boxes = [BpBounds::default(); 64];
    let mut count = 0usize;
    each_actor_body(sc, |a, ud, kin| {
        if kin || (ud as u32) != proxy || count >= 64 || parts[..count].contains(&a) {
            return;
        }
        let b = to_bp_bounds(px::world_bounds(a));
        let mid = Vec3::new(0.5 * (b.lo[0] + b.hi[0]), 0.5 * (b.lo[1] + b.hi[1]), 0.5 * (b.lo[2] + b.hi[2]));
        if !finite3(mid) {
            return;
        }
        boxes[count] = b;
        middles[count] = mid;
        ids[count] = ud;
        parts[count] = a;
        count += 1;
    });
    if count == 0 {
        return None;
    }
    let shape = CorpseShape::of(&middles[..count]);
    let mut trunk = corpse_part(&boxes[..count], &middles[..count], shape, pin.want.lift);
    if count as u32 == HUMAN_CORPSE_PARTS {
        let wanted = human_corpse_part(pin.want.lift);
        for i in 0..count {
            if (((ids[i] >> 32) & 0xFFFF) as u32) == wanted {
                trunk = i;
            }
        }
    }
    if trunk >= count {
        return None;
    }
    let middle = middles[trunk];
    let lying = shape.lying();
    let mut put = CorpseRecall {
        from: middle,
        to: vadd(middle, corpse_slide(middle, nail, pin.want.axis)),
        turn: Quat::IDENTITY,
    };
    if lying {
        put.turn = corpse_upright(
            vmul(shape.up, -1.0),
            pin.want.axis,
            back.map_or(Quat::IDENTITY, |b| b.turn),
        );
    }
    if !put.valid() {
        return None;
    }
    for i in 0..count {
        let mut t = put.apply(px_global_pose(parts[i]));
        if !finite3(t.p) || !qnorm(&mut t.q) {
            continue;
        }
        px_set_global_pose(parts[i], t, true);
        px_set_lin_vel(parts[i], Vec3::ZERO, true);
        px_set_ang_vel(parts[i], Vec3::ZERO, true);
    }
    Some((parts[trunk], ids[trunk]))
}

unsafe fn step_corpse_pin(e: &mut EngineState, sc: P, dt: f32) {
    const SEEK_FOR: f32 = 1.60;
    const TORN_GAP: f32 = 0.30;
    const TORN_FOR: f32 = 0.30;
    let step = dt.clamp(0.0, 0.05);
    let report = |pin: &mut CorpsePinState, code: CorpsePinCode, gap: f32| {
        pin.code = code;
        CORPSE_PIN_REPORT_CH.write(&CorpsePinReport {
            seq: pin.seq,
            code,
            proxy: pin.saved_user_data as u32,
            gap,
            slid: pin.slid,
        });
    };

    if let Some(req) = CORPSE_PIN_CH.read().filter(|r| r.valid && r.seq != e.corpse_pin.seq) {
        release_corpse_pin(e, sc, false);
        e.corpse_pin.seq = req.seq;
        e.corpse_pin.want = req;
        e.corpse_pin.seeking = 0.0;
        e.corpse_pin.next_seek_at = 0.0;
        e.corpse_pin.brake_accum = 0.0;
        e.corpse_pin.slid = 0.0;
        report(
            &mut e.corpse_pin,
            if req.release { CorpsePinCode::Idle } else { CorpsePinCode::Seeking },
            0.0,
        );
    }

    if matches!(e.corpse_pin.code, CorpsePinCode::Seeking | CorpsePinCode::Lost) {
        e.corpse_pin.seeking += step;
        let waiting = e.corpse_pin.code == CorpsePinCode::Lost;
        if waiting && e.corpse_pin.seeking < 0.10 {
            return;
        }
        if !waiting && e.corpse_pin.seeking < e.corpse_pin.next_seek_at {
            return;
        }
        e.corpse_pin.next_seek_at = e.corpse_pin.seeking + 0.10;
        let has_d6 = d6_factory_fn().is_some();
        let fresh = e.corpse_pin.want.fresh && !waiting;
        let mut found = if fresh && has_d6 { catch_corpse(e, sc) } else { None };
        if found.is_none() && has_d6 && (!fresh || e.corpse_pin.seeking > 0.60) {
            let along = vsub(vmul(e.corpse_pin.want.axis, e.corpse_pin.slid), e.active_origin);
            found = find_corpse_body(
                sc,
                vadd(e.corpse_pin.want.point, along),
                vadd(e.corpse_pin.want.bone, along),
                if waiting { 0.12 } else { 0.30 },
                e.corpse_pin.want.lift > 0.0,
            );
        }
        if let Some((body, ud)) = found {
            if bind_corpse_pin(e, sc, body, ud) {
                report(&mut e.corpse_pin, CorpsePinCode::Held, 0.0);
                return;
            }
        }
        if waiting {
            e.corpse_pin.seeking = 0.0;
        } else if e.corpse_pin.seeking >= SEEK_FOR || !has_d6 {
            release_corpse_pin(e, sc, false);
            report(&mut e.corpse_pin, CorpsePinCode::Missing, 0.0);
        }
        return;
    }

    if e.corpse_pin.code != CorpsePinCode::Held {
        return;
    }
    let (a0, a1) = px_joint_actors(e.corpse_pin.joint);
    if a0 != e.corpse_pin.anchor
        || a1 != e.corpse_pin.body
        || (px_joint_flags(e.corpse_pin.joint) & 1) != 0
        || px_joint_scene(e.corpse_pin.joint) != sc
        || !impaled_actor_alive(e.corpse_pin.body, e.corpse_pin.saved_user_data)
    {
        release_corpse_pin(e, sc, true);
        e.corpse_pin.seeking = 0.0;
        report(&mut e.corpse_pin, CorpsePinCode::Lost, 0.0);
        return;
    }
    let rail = e.corpse_pin.want.rail;
    let anchor_pose = BpTf {
        q: qfrom_unit_x_to(e.corpse_pin.want.axis),
        p: vsub(vadd(e.corpse_pin.want.point, vmul(e.corpse_pin.want.axis, rail.mid())), e.active_origin),
    };
    if len3(vsub(e.active_origin, e.corpse_pin.origin)) > 1e-4 {
        e.corpse_pin.origin = e.active_origin;
        px_set_global_pose(e.corpse_pin.anchor, anchor_pose, false);
        return;
    }
    let body_pose = px_global_pose(e.corpse_pin.body);
    let gap = corpse_pin_gap(anchor_pose, body_pose, e.corpse_pin.body_frame, rail);
    if rail.slides() {
        e.corpse_pin.slid = corpse_pin_slide(anchor_pose, body_pose, e.corpse_pin.body_frame, rail)
            .clamp(-rail.guard, rail.wall);
        let vel = px_lin_vel(e.corpse_pin.body);
        let along = dot3(vel, e.corpse_pin.want.axis);
        let change = corpse_rail_speed(along, step) - along;
        if change.abs() > 1e-4 {
            let kept = corpse_rail_brake(along, change);
            if kept != along {
                px_set_lin_vel(
                    e.corpse_pin.body,
                    vadd(vel, vmul(e.corpse_pin.want.axis, kept - along)),
                    false,
                );
            }
            e.corpse_pin.brake_accum += step;
            if e.corpse_pin.brake_accum >= 0.05 {
                let batch_change = corpse_rail_speed(along, e.corpse_pin.brake_accum) - along;
                e.corpse_pin.brake_accum = 0.0;
                if batch_change.abs() > 1e-4 {
                    brake_corpse(sc, e.corpse_pin.saved_user_data as u32, e.corpse_pin.want.axis, batch_change);
                }
            }
        }
    }
    if (px::rigid_body_flags(e.corpse_pin.body) & 1) != 0 || !(gap > TORN_GAP) {
        e.corpse_pin.strained = 0.0;
    } else {
        e.corpse_pin.strained += step;
        if e.corpse_pin.strained >= TORN_FOR {
            release_corpse_pin(e, sc, false);
            report(&mut e.corpse_pin, CorpsePinCode::Torn, gap);
            return;
        }
    }
    report(&mut e.corpse_pin, CorpsePinCode::Held, gap);
}

/// The dead bodies held on a blade are drawn after the hands (`corpse_tow`).
unsafe fn step_tow(e: &mut EngineState, sc: P, dt: f32, now_ms: u64) {
    for side in 0..2 {
        let Some(req) = TOW_CH[side].read().filter(|r| r.key != 0 && now_ms.saturating_sub(r.stamp_ms) <= 100) else {
            // (kept: the hand may only rest)
            continue;
        };
        let (wound, bone) = (vsub(req.wound, e.active_origin), vsub(req.bone, e.active_origin));
        let known = e.towed[side].wound_id == req.wound_id;
        let whole = |t: &TowedBody| t.count > 0 && t.parts[..t.count].iter().all(|&(a, ud)| impaled_actor_alive(a, ud));
        let found = !known || !whole(&e.towed[side]);
        if found {
            if known && now_ms < e.towed[side].look_at_ms {
                continue;
            }
            let mut body = TowedBody { wound_id: req.wound_id, look_at_ms: now_ms + 100, ..TOWED0 };
            if let Some((part, ud)) = find_corpse_body(sc, wound, bone, 0.25, req.trunk) {
                (body.parts[0], body.count) = ((part, ud), 1);
                each_actor_body(sc, |a, other, _| {
                    if other as u32 == ud as u32 && body.count < MOST_TOWED && body.parts[..body.count].iter().all(|p| p.0 != a) {
                        body.parts[body.count] = (a, other);
                        body.count += 1;
                    }
                });
            }
            e.towed[side] = body;
        }
        let body = e.towed[side];
        // What each part shares of the wound's own movement; a part the game holds still has none.
        let (mut shares, mut kg, mut lin) = ([0.0f32; MOST_TOWED], 0.0f32, Vec3::ZERO);
        for (s, &(a, _)) in shares.iter_mut().zip(&body.parts[..body.count]) {
            let vel = px_lin_vel(a);
            if (px::rigid_body_flags(a) & 1) != 0 || !finite3(vel) {
                continue;
            }
            *s = if a == body.parts[0].0 { 1.0 } else { share(len3(vsub(px_global_pose(a).p, wound))) };
            let m = *s * px::mass(a);
            (kg, lin) = (kg + m, vadd(lin, vmul(vel, m)));
        }
        if found && body.count > 0 {
            let ud = body.parts[0].1;
            cvr_host::log!(
                "[bp] a body held on the blade of hand {side}: part {} of {}, {} in all, {kg:.0} kg drawn\n",
                (ud >> 32) & 0xFFFF, ud as u32, body.count
            );
        }
        if kg < 0.1 || shares[0] == 0.0 {
            continue;
        }
        lin = vmul(lin, 1.0 / kg);
        let part = body.parts[0].0;
        let ang = px_ang_vel(part);
        let (to_lin, to_ang) = req.tow.step(kg, lin, ang, dt.clamp(0.0, 0.05));
        let change = vsub(to_lin, lin);
        for (&s, &(a, _)) in shares.iter().zip(&body.parts[..body.count]) {
            if s > 0.0 {
                px_wake_up(a);
                px_set_lin_vel(a, vadd(px_lin_vel(a), vmul(change, s)), true);
            }
        }
        if finite3(to_ang) {
            px_set_ang_vel(part, to_ang, true);
        }
    }
}

unsafe fn step_impulse_request(e: &mut EngineState, sc: P, now_ms: u64) {
    let Some(req) = IMPULSE_REQ_CH.read().filter(|r| r.valid && r.seq != e.handled_impulse_seq) else {
        return;
    };
    e.handled_impulse_seq = req.seq;
    if now_ms >= req.stamp_ms && now_ms - req.stamp_ms > 160 {
        return;
    }
    if !finite3(req.world_point) || !finite3(req.impulse) || !(req.radius > 0.05 && req.radius <= 1.8) {
        return;
    }
    let center_px = vsub(req.world_point, e.active_origin);
    let imp = clamp_len3(req.impulse, 14.0);
    let r2 = req.radius * req.radius;

    let mut closest = core::ptr::null_mut();
    let mut best_d2 = r2;
    let mut closest_mass = 0.0f32;
    let mut consider = |a: P| {
        if a.is_null() || is_own_actor(a) || is_body_already_impaled(e, a) || !is_dynamic_actor(a) {
            return;
        }
        let ud = px_actor_user_data(a);
        if ud == 0 || ud == !0u64 || (px::rigid_body_flags(a) & 1) != 0 {
            return;
        }
        let m = px::mass(a);
        if !(0.15..=48.0).contains(&m) {
            return;
        }
        let b = px::world_bounds(a);
        let dx = out_of_range(center_px.x, b.lo[0], b.hi[0]);
        let dy = out_of_range(center_px.y, b.lo[1], b.hi[1]);
        let dz = out_of_range(center_px.z, b.lo[2], b.hi[2]);
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best_d2 {
            closest = a;
            best_d2 = d2;
            closest_mass = m;
        }
    };
    let mut members = [core::ptr::null_mut(); 64];
    let agg_count = px::scene_aggregates(sc, &mut census::listed, 0);
    for i in 0..agg_count as usize {
        let ag = census::listed[i];
        if ag.is_null() {
            continue;
        }
        let n = px::aggregate_actors(ag, &mut members).min(64) as usize;
        for &m in &members[..n] {
            consider(m);
        }
    }
    let dyn_count = px::scene_actors(sc, 2, &mut census::listed, 0);
    for i in 0..dyn_count as usize {
        consider(census::listed[i]);
    }
    if !closest.is_null() {
        let falloff = 1.0 - 0.6 * best_d2.sqrt() / req.radius;
        let scale = (falloff / closest_mass.max(1.2)).min(0.6);
        px_wake_up(closest);
        px_set_lin_vel(closest, vadd(px_lin_vel(closest), vmul(imp, scale)), true);
    }
}

unsafe fn park_blade(e: &mut EngineState, sc: P, side: usize, now_ms: u64) {
    e.thrust_pierce_until_ms[side] = 0;
    e.thrust_pierce_applied[side] = false;
    release_blade_impales(e, sc, side, true);
    if !e.blade_actor[side].is_null() && e.simulating[side] {
        at::<unsafe extern "C" fn(P, i32, bool)>(e.blade_actor[side], px::SET_ACTOR_FLAG)(
            e.blade_actor[side],
            px::DISABLE_SIMULATION,
            true,
        );
        e.simulating[side] = false;
    }
    e.last_touching[side] = false;
    e.hybrid_target_used[side] = false;
    e.motor[side].reset();
    SOLVED_POSE_CH[side].write(&SolvedPoseData { stamp_ms: now_ms, ..SOLVED0 });
}

// ------------------------------------------------------------------ Shared PhysX Hook Entrypoints (step.rs)

/// Runs on the PhysX thread right before `PxScene::simulate` inside `physhands/step.rs`.
pub unsafe fn before_simulate(sc: P, origin: &[f32; 3], dt: f32) {
    if sc.is_null() || !px::prove() {
        return;
    }
    let enabled = ENABLED.load(Acquire);
    if !enabled && !HAS_LIVE_ACTORS.load(Acquire) {
        return;
    }
    let now_ms = tick_ms();
    let e = engine_mut();
    if sc != e.active_scene {
        abandon_scene(e, sc, now_ms);
        let ptr = sc as usize;
        if ptr != 0 && STAT_LAST_SCENE.swap(ptr, Relaxed) != ptr {
            STAT_SCENE_CHANGES.fetch_add(1, Relaxed);
        }
    }
    e.active_origin = Vec3::from_arr(*origin);

    if !enabled {
        if HAS_LIVE_ACTORS.load(Relaxed) {
            destroy_all_actors(e, sc, now_ms);
        }
        return;
    }
    STAT_SIM_STEPS.fetch_add(1, Relaxed);

    let sync_opt = SYNC_CH.read();
    let sync = sync_opt.unwrap_or(SYNC0);
    let sync_fresh = sync_opt.is_some() && (now_ms < sync.stamp_ms || now_ms - sync.stamp_ms <= 250);

    step_census(e, sc, &sync, sync_fresh, now_ms);
    update_player_pace(e, &sync, sync_fresh, now_ms);
    step_corpse_pin(e, sc, dt);
    step_tow(e, sc, dt, now_ms);

    if !e.filter_ready {
        for s in 0..2 {
            park_blade(e, sc, s, now_ms);
        }
        step_npc_capsules(e, sc, false, now_ms);
        update_engine_stats(e);
        return;
    }

    let mut any_blade_active = false;
    let mut body_push_want = Vec3::ZERO;
    for side in 0..2 {
        let want_side = sync_fresh && sync.player_valid && sync.time_scale_ok && sync.active[side];
        let katana = sync.katana_side == side as i32;
        let hybrid = sync.hybrid_side == side as i32 || katana;
        let ch = if katana {
            &KATANA_TARGET_CH[side]
        } else if hybrid {
            &HYBRID_TARGET_CH[side]
        } else {
            &HAND_TARGET_CH[side]
        };
        let ht_opt = ch.read().filter(|ht| {
            (now_ms < ht.stamp_ms || now_ms - ht.stamp_ms <= 150)
                && finite3(ht.blade3_world)
                && finite_q(ht.blade3_rot_world)
        });
        let Some(ht) = ht_opt.filter(|_| want_side) else {
            park_blade(e, sc, side, now_ms);
            continue;
        };
        let mut target_pose = BpTf {
            p: vsub(ht.blade3_world, e.active_origin),
            q: ht.blade3_rot_world,
        };
        if !qnorm(&mut target_pose.q) || !finite3(target_pose.p) {
            park_blade(e, sc, side, now_ms);
            continue;
        }
        let created_now = e.blade_actor[side].is_null();
        let prior_spec = e.made_spec[side];
        let sc_val = if katana { ht.deploy_scale / 0.643 } else { ht.deploy_scale };
        let reshape = created_now || prior_spec.katana != katana || (prior_spec.scale - sc_val).abs() >= 0.02;
        let spec = if !reshape {
            prior_spec
        } else if katana {
            build_katana_compound_spec(side as i32, ht.deploy_scale)
        } else {
            build_mantis_compound_spec(side as i32, ht.deploy_scale)
        };
        if !spec.valid || (created_now && !ensure_blade_actor(e, sc, side, target_pose, &spec)) {
            park_blade(e, sc, side, now_ms);
            continue;
        }

        any_blade_active = true;
        if !created_now && e.made_spec[side].katana != katana {
            park_blade(e, sc, side, now_ms);
        }
        e.hybrid_target_used[side] = hybrid;
        e.motion_used[side] = ht.motion;

        let a = e.blade_actor[side];
        let was_parked = !e.simulating[side];
        if was_parked {
            update_blade_profile(e, side, &spec, now_ms);
            px_set_global_pose(a, target_pose, true);
            px_set_lin_vel(a, Vec3::ZERO, true);
            px_set_ang_vel(a, Vec3::ZERO, true);
            at::<unsafe extern "C" fn(P, i32, bool)>(a, px::SET_ACTOR_FLAG)(a, px::DISABLE_SIMULATION, false);
            e.simulating[side] = true;
            e.last_touching[side] = false;
            e.motor[side].reset();
            continue;
        }
        if created_now {
            e.last_touching[side] = false;
            continue;
        }

        let now_pose = px_global_pose(a);
        e.last_gap_m[side] = len3(vsub(target_pose.p, now_pose.p));
        update_blade_profile(e, side, &spec, now_ms);
        let cur_lin = px_lin_vel(a);
        let cur_ang = px_ang_vel(a);
        let carrying = e.impale_active_count[side] > 0;
        let mut impale_drive = ImpaleDrive::default();
        if carrying {
            impale_drive.active = true;
            let sx = if side == 0 { 1.0 } else { -1.0 };
            impale_drive.rail_axis = norm3(qrot(now_pose.q, Vec3::new(sx, 0.0, 0.0)), Vec3::new(1.0, 0.0, 0.0));
            for k in 0..MAX_IMPALE_SLOTS {
                if e.impale[side][k].active && (e.impale[side][k].articulated || e.impale[side][k].body_mass >= 3.5) {
                    impale_drive.heavy = true;
                    break;
                }
            }
        }
        let made = e.made_spec[side];
        let cmd = e.motor[side].compute_steer(
            now_pose,
            target_pose,
            cur_lin,
            cur_ang,
            made.local_com,
            dt,
            now_ms,
            false,
            e.player_pace,
            carrying,
            Some(&made),
            carrying.then_some(&impale_drive),
        );
        if cmd.teleport {
            release_blade_impales(e, sc, side, true);
            px_set_global_pose(a, target_pose, true);
            px_set_lin_vel(a, Vec3::ZERO, true);
            px_set_ang_vel(a, Vec3::ZERO, true);
            e.last_touching[side] = false;
            e.last_gap_m[side] = 0.0;
            e.wall_block_until_ms[side] = 0;
        } else {
            px_set_lin_vel(a, cmd.linear_vel, true);
            px_set_ang_vel(a, cmd.angular_vel, true);
            e.last_touching[side] = cmd.touching;
            if cmd.new_contact {
                STAT_CONTACTS[side].fetch_add(1, Relaxed);
            }
            let contact_n = e.motor[side].contact_normal();
            body_push_want = vadd(
                body_push_want,
                BladeMotor::compute_wall_body_push(cmd.touching, carrying, now_pose.p, target_pose.p, contact_n),
            );
            let block_n = BladeMotor::compute_wall_block_normal(cmd.touching, carrying, now_pose.p, target_pose.p, contact_n);
            if len3(block_n) > 0.5 {
                e.wall_block_normal[side] = block_n;
                e.wall_block_until_ms[side] = now_ms + 80;
            } else if !cmd.touching || carrying {
                e.wall_block_until_ms[side] = 0;
            }
        }
    }

    // 70 ms exponential smooth wall body push + joystick wall block normals
    {
        let safe_dt = dt.clamp(0.004, 0.05);
        let mag = (body_push_want.x * body_push_want.x + body_push_want.y * body_push_want.y).sqrt();
        if mag > BladeMotor::BODY_PUSH_MAX_SPEED_MPS {
            let s = BladeMotor::BODY_PUSH_MAX_SPEED_MPS / mag;
            body_push_want.x *= s;
            body_push_want.y *= s;
        }
        let w = 1.0 - (-safe_dt / 0.070).exp();
        e.body_push_smooth.x += (body_push_want.x - e.body_push_smooth.x) * w;
        e.body_push_smooth.y += (body_push_want.y - e.body_push_smooth.y) * w;
        e.body_push_smooth.z = 0.0;
        let mut pub_push = BodyPushData { stamp_ms: now_ms, ..BODY_PUSH0 };
        for s in 0..2 {
            if e.simulating[s]
                && e.wall_block_until_ms[s] != 0
                && now_ms < e.wall_block_until_ms[s]
                && len3(e.wall_block_normal[s]) > 0.5
            {
                let idx = pub_push.block_count as usize;
                if idx < 2 {
                    pub_push.block_normal[idx] = e.wall_block_normal[s];
                    pub_push.block_count += 1;
                }
            }
        }
        let active_push = (e.body_push_smooth.x * e.body_push_smooth.x + e.body_push_smooth.y * e.body_push_smooth.y) > 1e-4;
        pub_push.vel = if active_push { e.body_push_smooth } else { Vec3::ZERO };
        pub_push.valid = active_push || pub_push.block_count > 0;
        BODY_PUSH_CH.write(&pub_push);
    }

    step_impale_rails(e, sc, dt, now_ms);
    step_impulse_request(e, sc, now_ms);
    step_blade_clash(e, sc, now_ms);
    step_npc_capsules(e, sc, any_blade_active, now_ms);
    update_engine_stats(e);
}

/// Runs on the PhysX thread right after `PxScene::fetchResults` inside `physhands/step.rs`.
pub unsafe fn after_fetch(sc: P) {
    let Some(e) = ENGINE.as_mut() else { return };
    if sc.is_null() || sc != e.active_scene {
        return;
    }
    let now_ms = tick_ms();
    if !ENABLED.load(Acquire) {
        if HAS_LIVE_ACTORS.load(Relaxed) {
            clear_published_poses(now_ms);
        }
        return;
    }
    STAT_FETCH_STEPS.fetch_add(1, Relaxed);
    for side in 0..2 {
        if !e.blade_actor[side].is_null() && e.simulating[side] {
            let mut solved = px_global_pose(e.blade_actor[side]);
            if finite3(solved.p) && qnorm(&mut solved.q) {
                let impaling = e.impale_active_count[side] > 0;
                let immediate_stop = !e.last_touching[side]
                    && e.motor[side].detect_stop_immediate(
                        px_lin_vel(e.blade_actor[side]),
                        px_ang_vel(e.blade_actor[side]),
                        impaling,
                    );
                SOLVED_POSE_CH[side].write(&SolvedPoseData {
                    active: true,
                    touching: e.last_touching[side] || immediate_stop || impaling,
                    impaling,
                    blade3_world: vadd(solved.p, e.active_origin),
                    blade3_rot_world: solved.q,
                    stamp_ms: now_ms,
                    hybrid: e.hybrid_target_used[side],
                    katana: e.made_spec[side].katana,
                    motion: e.motion_used[side],
                });
                continue;
            }
        }
        SOLVED_POSE_CH[side].write(&SolvedPoseData { stamp_ms: now_ms, ..SOLVED0 });
    }
}

// ------------------------------------------------------------------ Public Cross-Thread API

pub fn available() -> bool {
    px::prove()
}

pub fn set_enabled(on: bool) -> bool {
    let active = available() && on;
    ENABLED.store(active, Release);
    active
}

pub fn is_enabled() -> bool {
    ENABLED.load(Acquire)
}

pub fn is_feedback_active(side: usize) -> bool {
    side < 2 && FEEDBACK_ACTIVE[side].load(Relaxed)
}

pub fn census_ready() -> bool {
    STAT_CENSUS_READY.load(Relaxed)
}

pub fn is_touching_world(side: usize) -> bool {
    if side >= 2 {
        return false;
    }
    let now = tick_ms();
    SOLVED_POSE_CH[side]
        .read()
        .is_some_and(|s| s.active && s.touching && (now < s.stamp_ms || now - s.stamp_ms <= 120))
}

/// True while Blade Protocol's solid blade simulation owns `side` (0=L, 1=R), used to keep `physhands`
/// free-hand ledge grabbing from conflicting with deployed Mantis / blade traversal.
pub fn is_active_side(side: usize) -> bool {
    if side >= 2 {
        return false;
    }
    let now = tick_ms();
    SYNC_CH
        .read()
        .is_some_and(|s| s.active[side] && (now < s.stamp_ms || now - s.stamp_ms <= 150))
}

/// Push up to 32 living-NPC kinematic capsules using raw `[f32; 3]` tuples `(a, b, radius, meet_mask)`.
pub fn push_npc_capsules_raw(capsules: &[([f32; 3], [f32; 3], f32, u32)]) -> i32 {
    if !available() {
        return 0;
    }
    let mut specs = [NpcCapsuleSpec::default(); MAX_NPC_CAPSULES];
    let n = capsules.len().min(MAX_NPC_CAPSULES);
    for i in 0..n {
        let (a, b, radius, meet_mask) = capsules[i];
        specs[i] = NpcCapsuleSpec {
            a: Vec3::from_arr(a),
            b: Vec3::from_arr(b),
            radius,
            meet_mask: (meet_mask & 3) as u8,
        };
    }
    push_npc_capsules(&specs[..n])
}

pub fn is_impaling(side: usize) -> bool {
    side < 2 && IMPALE_COUNT[side].load(Relaxed) > 0
}

pub fn impale_count(side: i32) -> i32 {
    if side == 0 || side == 1 {
        IMPALE_COUNT[side as usize].load(Relaxed)
    } else if side < 0 {
        IMPALE_COUNT[0].load(Relaxed) + IMPALE_COUNT[1].load(Relaxed)
    } else {
        0
    }
}

/// Sync active blades, player world position, time scale, and hybrid/katana side from game thread.
/// `hybrid_side`: `-1` dual Mantis, `0`/`1` hybrid Mantis arm only, `2`/`3` katana side (0/1) + optional hybrid other arm.
pub fn sync_state(left_active: bool, right_active: bool, player_pos: [f32; 3], time_scale: f32, hybrid_side: i32) -> bool {
    if !available() {
        return false;
    }
    let mut data = SYNC0;
    data.active = [left_active, right_active];
    if (0..=1).contains(&hybrid_side) && data.active[hybrid_side as usize] {
        data.hybrid_side = hybrid_side;
    }
    if hybrid_side == 2 || hybrid_side == 3 {
        data.katana_side = hybrid_side - 2;
        if data.active[1 - data.katana_side as usize] {
            data.hybrid_side = 1 - data.katana_side;
        }
    }
    let p = Vec3::from_arr(player_pos);
    data.player_pos = p;
    data.player_valid = time_scale > 0.0 && finite3(p);
    data.time_scale_ok = time_scale >= 0.95;
    data.stamp_ms = tick_ms();
    SYNC_CH.write(&data);
    true
}

/// Push up to 32 living-NPC kinematic capsules for PhysX blade blocking.
pub fn push_npc_capsules(capsules: &[NpcCapsuleSpec]) -> i32 {
    if !available() {
        return 0;
    }
    let mut data = NPC_CAPS0;
    let mut dst = 0usize;
    for &c in capsules.iter().take(MAX_NPC_CAPSULES) {
        let mask = c.meet_mask & 3;
        if mask != 0 && finite3(c.a) && finite3(c.b) && c.radius.is_finite() && (0.015..=0.45).contains(&c.radius) {
            data.caps[dst] = NpcCapsuleSpec { meet_mask: mask, ..c };
            dst += 1;
        }
    }
    data.count = dst as u32;
    data.stamp_ms = tick_ms();
    NPC_CAPSULES_CH.write(&data);
    dst as i32
}

pub fn push_hybrid_target(side: usize, wrist_world: [f32; 3], blade_world: [f32; 3], rot_world: [f32; 4]) -> bool {
    if !available() || side >= 2 {
        return false;
    }
    let w = Vec3::from_arr(wrist_world);
    let p = Vec3::from_arr(blade_world);
    let mut q = Quat::from_arr(rot_world);
    let ok = finite3(w) && finite3(p) && len3(vsub(p, w)) < 0.75 && qnorm(&mut q);
    if ok {
        HYBRID_TARGET_CH[side].write(&HandTargetData {
            blade3_world: p,
            blade3_rot_world: q,
            wrist_world: w,
            deploy_scale: 1.0,
            stamp_ms: tick_ms(),
            motion: Articulation::default(),
        });
    }
    ok
}

pub fn push_katana_target(side: usize, wrist_world: [f32; 3], anchor_world: [f32; 3], rot_world: [f32; 4], length: f32) -> bool {
    if !available() || side >= 2 || !build_katana_compound_spec(side as i32, length).valid {
        return false;
    }
    let w = Vec3::from_arr(wrist_world);
    let p = Vec3::from_arr(anchor_world);
    let mut q = Quat::from_arr(rot_world);
    let ok = finite3(w) && finite3(p) && len3(vsub(p, w)) < 0.90 && qnorm(&mut q);
    if ok {
        KATANA_TARGET_CH[side].write(&HandTargetData {
            blade3_world: p,
            blade3_rot_world: q,
            wrist_world: w,
            deploy_scale: length,
            stamp_ms: tick_ms(),
            motion: Articulation::default(),
        });
    }
    ok
}

/// Read the latest PhysX solved world pose for Hybrid (`katana = false`) or Katana (`katana = true`) when touching.
pub fn read_external_pose(side: usize, katana: bool) -> Option<([f32; 3], [f32; 4])> {
    if side >= 2 {
        return None;
    }
    let now = tick_ms();
    let sync = SYNC_CH.read()?;
    let target_side = if katana { sync.katana_side } else { sync.hybrid_side };
    if target_side != side as i32 || !sync.active[side] || now < sync.stamp_ms || now - sync.stamp_ms > 150 {
        return None;
    }
    let solved = SOLVED_POSE_CH[side].read()?;
    if !solved.hybrid
        || solved.katana != katana
        || !solved.active
        || !solved.touching
        || now < solved.stamp_ms
        || now - solved.stamp_ms > 100
    {
        return None;
    }
    Some((solved.blade3_world.to_arr(), solved.blade3_rot_world.to_arr()))
}

pub fn publish_articulation(side: usize, value: Articulation, now_ms: u64) {
    if side < 2 {
        MOTION_CH[side].write(&TimedArticulation { value, stamp: now_ms });
    }
}

/// Request a multi-slot 1-DOF PhysX `PxD6Joint` corpse impale rail on `side`.
pub fn request_impale(side: usize, world_point: [f32; 3], world_dir: [f32; 3], max_slots: i32, proxy: u32, body: u32) -> i32 {
    if !available() || side >= 2 || d6_factory_fn().is_none() {
        return 0;
    }
    let pt = Vec3::from_arr(world_point);
    let dir = Vec3::from_arr(world_dir);
    if finite3(pt) && finite3(dir) && body <= 0xFFFF {
        let seq = IMPALE_SEQ_GEN.fetch_add(1, Relaxed) + 1;
        IMPALE_REQ_CH[side].write(&ImpaleRequestData {
            seq,
            side: side as i32,
            world_point: pt,
            world_dir: norm3(dir, Vec3::new(0.0, 1.0, 0.0)),
            max_slots: max_slots.clamp(1, MAX_IMPALE_SLOTS as i32),
            proxy,
            body,
            stamp_ms: tick_ms(),
            unimpale: false,
            valid: true,
        });
    }
    IMPALE_COUNT[side].load(Relaxed)
}

pub fn request_unimpale(side: i32) -> bool {
    if !available() {
        return false;
    }
    let send = |s: usize| {
        let seq = IMPALE_SEQ_GEN.fetch_add(1, Relaxed) + 1;
        IMPALE_REQ_CH[s].write(&ImpaleRequestData {
            seq,
            side: s as i32,
            stamp_ms: tick_ms(),
            unimpale: true,
            valid: true,
            ..IMPALE_REQ0
        });
    };
    if side == 0 || side == 1 {
        send(side as usize);
        true
    } else if side < 0 {
        send(0);
        send(1);
        true
    } else {
        false
    }
}

/// Exact `PCOMantisCorpsePin(mode, point, axis, bone)` native bridge.
/// Returns `[code, proxy, gap, slid]` (or `[-1, 0, 0, 0]` if unavailable).
pub fn request_corpse_pin(
    mode: i32,
    point: [f32; 4],
    axis: [f32; 4],
    bone: [f32; 4],
) -> [f32; 4] {
    if !available() || d6_factory_fn().is_none() || !is_enabled() {
        return [-1.0, 0.0, 0.0, 0.0];
    }
    let mut result = [CorpsePinCode::Seeking as u32 as f32, 0.0, 0.0, 0.0];
    if mode == 0 || mode == 1 || mode == 4 {
        let p = Vec3::new(point[0], point[1], point[2]);
        let ax = norm3(Vec3::new(axis[0], axis[1], axis[2]), Vec3::ZERO);
        let bn = Vec3::new(bone[0], bone[1], bone[2]);
        let release = mode == 0;
        let valid = release || (finite3(p) && finite3(bn) && len3(ax) > 0.5);
        if valid {
            let seq = CORPSE_PIN_SEQ_GEN.fetch_add(1, Relaxed) + 1;
            CORPSE_PIN_CH.write(&CorpsePinRequest {
                seq,
                point: p,
                axis: ax,
                bone: bn,
                release,
                fresh: mode == 4,
                lift: if point[3] > 0.01 && point[3] < 1.0 { point[3] } else { 0.0 },
                rail: CorpseRail::new(axis[3], bone[3]),
                valid: true,
            });
        } else {
            result[0] = -1.0;
        }
    } else {
        if mode == 3 {
            let r2 = 1.0 - axis[0] * axis[0] - axis[1] * axis[1] - axis[2] * axis[2];
            if r2.is_finite() && r2 > -0.01 {
                let req = CorpseRecallRequest {
                    seq: CORPSE_PIN_SEQ_GEN.load(Relaxed),
                    from: Vec3::new(point[0], point[1], point[2]),
                    to: Vec3::new(bone[0], bone[1], bone[2]),
                    turn: Quat::new(axis[0], axis[1], axis[2], r2.max(0.0).sqrt()),
                    stamp_ms: tick_ms(),
                };
                if (CorpseRecall { from: req.from, to: req.to, turn: req.turn }).valid() {
                    CORPSE_RECALL_CH.write(&req);
                }
            }
        }
        if let Some(rep) = CORPSE_PIN_REPORT_CH.read() {
            if rep.seq == CORPSE_PIN_SEQ_GEN.load(Relaxed) {
                result = [rep.code as u32 as f32, rep.proxy as f32, rep.gap, rep.slid];
            }
        }
    }
    result
}

/// The blade of `side` moves the dead body `key`: `wound` the middle of its wound and `bone` the bone there (world),
/// `trunk` when it is no limb, `wound_id` its own for every time a blade goes in. To be told again on every frame it lasts.
pub fn request_tow(side: usize, key: u64, wound_id: u64, wound: [f32; 3], bone: [f32; 3], trunk: bool, tow: Tow) {
    let (wound, bone) = (Vec3::from_arr(wound), Vec3::from_arr(bone));
    if side < 2 && available() && finite3(wound) && finite3(bone) && finite3(tow.strain) && finite3(tow.lean) {
        TOW_CH[side].write(&TowRequest { key, wound_id, wound, bone, trunk, tow, stamp_ms: tick_ms() });
    }
}

/// Apply a radial linear impulse to the nearest dynamic ragdoll/prop body within `radius`.
pub fn request_impulse(world_point: [f32; 3], impulse: [f32; 3], radius: f32) -> bool {
    if !available() {
        return false;
    }
    let pt = Vec3::from_arr(world_point);
    let imp = Vec3::from_arr(impulse);
    if !finite3(pt) || !finite3(imp) || !radius.is_finite() || radius <= 0.05 {
        return false;
    }
    let seq = IMPULSE_SEQ_GEN.fetch_add(1, Relaxed) + 1;
    IMPULSE_REQ_CH.write(&ImpulseRequestData {
        seq,
        world_point: pt,
        impulse: clamp_len3(imp, 14.0),
        radius: radius.clamp(0.10, 1.5),
        stamp_ms: tick_ms(),
        valid: true,
    });
    true
}

/// Read active blade wall body push velocity + horizontal joystick block normals (called by `roomscale_move.rs`).
pub fn read_body_push_world(now_ms: u64) -> Option<([f32; 3], [[f32; 3]; 2], usize)> {
    if !available() || !is_enabled() {
        return None;
    }
    let push = BODY_PUSH_CH.read()?;
    if !push.valid || (now_ms >= push.stamp_ms && now_ms - push.stamp_ms > 120) || !finite3(push.vel) {
        return None;
    }
    let vel = [push.vel.x, push.vel.y, 0.0];
    let mut normals = [[0.0f32; 3]; 2];
    let mut count = 0usize;
    for i in 0..(push.block_count as usize).min(2) {
        let n = push.block_normal[i];
        if finite3(n) && len3(n) > 0.5 {
            normals[count] = n.to_arr();
            count += 1;
        }
    }
    if (vel[0] * vel[0] + vel[1] * vel[1]) > 1e-4 || count > 0 {
        Some((vel, normals, count))
    } else {
        None
    }
}

/// Publish forearm <-> `blade03_JNT` rig calibration from `mantis_playback` after FK.
pub fn publish_forearm_calibration(
    side: usize,
    shoulder_model: [f32; 3],
    forearm_model: [f32; 3],
    blade3_pos_model: [f32; 3],
    blade3_rot_model: [f32; 4],
    deploy_scale: f32,
    fully_open: bool,
    now_ms: u64,
) {
    if side >= 2 || !available() || !finite3(Vec3::from_arr(forearm_model)) {
        return;
    }
    let mut cur = FOREARM_RIG_CH[side].read().unwrap_or(RIG0);
    let end_ms = LAST_FEEDBACK_END_MS[side].load(Relaxed);
    let calm = !FEEDBACK_ACTIVE[side].load(Relaxed)
        && (end_ms == 0 || (now_ms >= end_ms && now_ms - end_ms >= RECALIBRATE_CALM_MS));
    let sh = Vec3::from_arr(shoulder_model);
    let fa = Vec3::from_arr(forearm_model);
    if fully_open && calm {
        let raw_opt = RAW_HAND_CH[side].read().filter(|r| {
            r.valid && (now_ms < r.stamp_ms || now_ms - r.stamp_ms <= 120)
        });
        if let Some(raw) = raw_opt {
            if raw.free_of_phys_hands || !cur.rig.calibrated {
                let mut calibrated = cur.rig;
                if calibrate_forearm_blade_rig(
                    side,
                    sh,
                    fa,
                    raw.wrist_model,
                    raw.hand_rot_model,
                    Vec3::from_arr(blade3_pos_model),
                    Quat::from_arr(blade3_rot_model),
                    deploy_scale,
                    &mut calibrated,
                ) {
                    FOREARM_RIG_CH[side].write(&ForearmRigData { rig: calibrated, stamp_ms: now_ms });
                    return;
                }
            }
        }
        if cur.rig.calibrated {
            cur.rig.forearm_model = fa;
            if finite3(sh) {
                cur.rig.shoulder_model = sh;
            }
            cur.stamp_ms = now_ms;
            FOREARM_RIG_CH[side].write(&cur);
            return;
        }
    }
    if cur.rig.calibrated && finite3(sh) {
        cur.rig.shoulder_model = sh;
        cur.stamp_ms = now_ms;
        FOREARM_RIG_CH[side].write(&cur);
    }
}

/// Publish raw hand target in model space and update world-space PhysX Mantis blade target (`arm.rs`).
pub fn publish_hand_target_model(
    side: usize,
    raw_wrist_model: [f32; 3],
    raw_hand_rot_model: [f32; 4],
    body_origin_world: [f32; 3],
    body_rot_world: [f32; 4],
    free_of_phys_hands: bool,
    now_ms: u64,
) {
    if side >= 2 || !available() {
        return;
    }
    let wrist_m = Vec3::from_arr(raw_wrist_model);
    let mut h_rot = Quat::from_arr(raw_hand_rot_model);
    let body_pos = Vec3::from_arr(body_origin_world);
    let mut b_rot = Quat::from_arr(body_rot_world);
    if !finite3(wrist_m) || !qnorm(&mut h_rot) || !finite3(body_pos) || !qnorm(&mut b_rot) {
        return;
    }
    RAW_HAND_CH[side].write(&RawHandModelData {
        wrist_model: wrist_m,
        hand_rot_model: h_rot,
        stamp_ms: now_ms,
        free_of_phys_hands,
        valid: true,
    });

    let Some(rig_data) = FOREARM_RIG_CH[side].read().filter(|r| r.rig.calibrated) else {
        if let Ok(mut vs) = VRIK_STATE[side].lock() {
            vs.eval_valid = false;
        }
        return;
    };
    let Some((b3_pos_m, b3_rot_m, raw_mount_m)) = compute_raw_blade3_model(side, &rig_data.rig, wrist_m, h_rot) else {
        if let Ok(mut vs) = VRIK_STATE[side].lock() {
            vs.eval_valid = false;
        }
        return;
    };

    let motion = MOTION_CH[side]
        .read()
        .filter(|m| now_ms <= m.stamp || now_ms - m.stamp <= 120)
        .map_or(Articulation::default(), |m| m.value);
    let mut b3_p_arr = b3_pos_m.to_arr();
    let mut b3_q_arr = b3_rot_m.to_arr();
    motion.transform(side, rig_data.rig.deploy_scale, &mut b3_p_arr, &mut b3_q_arr, false);
    let b3_world = vadd(body_pos, qrot(b_rot, Vec3::from_arr(b3_p_arr)));
    let wrist_world = vadd(body_pos, qrot(b_rot, wrist_m));
    let mut b3_rot_world = qmul(b_rot, Quat::from_arr(b3_q_arr));
    if !finite3(b3_world) || !qnorm(&mut b3_rot_world) {
        if let Ok(mut vs) = VRIK_STATE[side].lock() {
            vs.eval_valid = false;
        }
        return;
    }
    if let Ok(mut vs) = VRIK_STATE[side].lock() {
        vs.rig_cache = rig_data.rig;
        vs.raw_mount_cache = raw_mount_m;
        vs.eval_valid = true;
    }
    HAND_TARGET_CH[side].write(&HandTargetData {
        blade3_world: b3_world,
        blade3_rot_world: b3_rot_world,
        wrist_world,
        deploy_scale: rig_data.rig.deploy_scale,
        stamp_ms: now_ms,
        motion,
    });
}

/// Compute One-Euro filtered VRIK wrist feedback from the solved PhysX blade pose (`arm.rs`).
pub fn apply_hand_feedback_model(
    side: usize,
    raw_wrist_model: [f32; 3],
    raw_hand_rot_model: [f32; 4],
    body_origin_world: [f32; 3],
    body_rot_world: [f32; 4],
    now_ms: u64,
) -> Option<([f32; 3], [f32; 4])> {
    if side >= 2 || !available() {
        return None;
    }
    let raw_wrist = Vec3::from_arr(raw_wrist_model);
    let mut h_rot = Quat::from_arr(raw_hand_rot_model);
    let body_pos = Vec3::from_arr(body_origin_world);
    let mut b_rot = Quat::from_arr(body_rot_world);
    if !finite3(raw_wrist) || !qnorm(&mut h_rot) || !finite3(body_pos) || !qnorm(&mut b_rot) {
        return None;
    }

    let mut vs = VRIK_STATE[side].lock().ok()?;
    let solved = SOLVED_POSE_CH[side].read();
    let live = solved.is_some_and(|s| {
        !s.hybrid
            && vs.eval_valid
            && is_enabled()
            && s.active
            && (now_ms < s.stamp_ms || now_ms - s.stamp_ms <= 120)
    });
    let impaling = live && solved.is_some_and(|s| s.impaling);
    let inv_body = qconj(b_rot);

    let mut solved_wrist = raw_wrist;
    let mut solved_rot = h_rot;
    let mut touching = false;
    if let Some(s) = solved.filter(|s| live && s.touching && finite3(s.blade3_world) && finite_q(s.blade3_rot_world)) {
        let mut b3_m = qrot(inv_body, vsub(s.blade3_world, body_pos)).to_arr();
        let mut b3_rq = qmul(inv_body, s.blade3_rot_world).to_arr();
        s.motion.transform(side, vs.rig_cache.deploy_scale, &mut b3_m, &mut b3_rq, true);
        let mut b3_q = Quat::from_arr(b3_rq);
        if qnorm(&mut b3_q) {
            if let Some((w_pos, w_rot)) = compute_wrist_from_blade3_model(
                side,
                &vs.rig_cache,
                Vec3::from_arr(b3_m),
                b3_q,
                vs.raw_mount_cache,
                h_rot,
                impaling,
                if impaling { 1.0 } else { 0.80 },
            ) {
                solved_wrist = w_pos;
                solved_rot = w_rot;
                touching = true;
            }
        }
    }

    let qpc_now = now_seconds_qpc();
    let qpc_dt = if vs.last_qpc_sec > 0.0 {
        (qpc_now - vs.last_qpc_sec).clamp(0.0, 0.05) as f32
    } else {
        0.011
    };
    if vs.last_qpc_sec <= 0.0 || qpc_now - vs.last_qpc_sec >= 0.004 {
        vs.last_qpc_sec = qpc_now;
    }

    let shoulder = vs.rig_cache.has_shoulder.then_some(vs.rig_cache.shoulder_model);
    let result = vs.filter.compute_vrik_feedback(
        live,
        touching,
        raw_wrist,
        h_rot,
        solved_wrist,
        solved_rot,
        now_ms,
        impaling,
        qpc_dt,
        shoulder,
    );
    let applied = result.is_some();
    let prev = FEEDBACK_ACTIVE[side].swap(applied, Relaxed);
    if prev != applied {
        mantis_playback::set_contact_feedback_active(side, applied, now_ms);
    }
    if prev && !applied {
        LAST_FEEDBACK_END_MS[side].store(now_ms, Relaxed);
    }
    if let Some((out_p, mut out_q)) = result {
        if !finite3(out_p) || !qnorm(&mut out_q) {
            return None;
        }
        let off_m = len3(vsub(out_p, raw_wrist));
        let mut dq = qmul(out_q, qconj(h_rot));
        qnorm(&mut dq);
        let ang_deg = q_angle_rad(dq).to_degrees();
        STAT_FEEDBACK_OFF[side].store(off_m.to_bits(), Relaxed);
        STAT_FEEDBACK_ANG[side].store(ang_deg.to_bits(), Relaxed);
        Some((out_p.to_arr(), out_q.to_arr()))
    } else {
        STAT_FEEDBACK_OFF[side].store(0, Relaxed);
        STAT_FEEDBACK_ANG[side].store(0, Relaxed);
        None
    }
}

pub fn stats() -> ProbeSnapshot {
    ProbeSnapshot {
        sim_steps: STAT_SIM_STEPS.load(Relaxed),
        fetch_steps: STAT_FETCH_STEPS.load(Relaxed),
        world_scene_changes: STAT_SCENE_CHANGES.load(Relaxed),
        active_actors: STAT_ACTIVE_ACTORS.load(Relaxed),
        active_npc_capsules: STAT_ACTIVE_NPC.load(Relaxed),
        contacts_l: STAT_CONTACTS[0].load(Relaxed),
        contacts_r: STAT_CONTACTS[1].load(Relaxed),
        filter_group_bit_l: STAT_BIT_L.load(Relaxed),
        filter_group_bit_r: STAT_BIT_R.load(Relaxed),
        census_passes: STAT_CENSUS_PASSES.load(Relaxed),
        world_mask_low: STAT_WORLD_MASK_LOW.load(Relaxed),
        census_statics: STAT_CENSUS_STATICS.load(Relaxed),
        census_ready: STAT_CENSUS_READY.load(Relaxed),
        enabled: ENABLED.load(Acquire),
        feedback_off_l: f32::from_bits(STAT_FEEDBACK_OFF[0].load(Relaxed)),
        feedback_off_r: f32::from_bits(STAT_FEEDBACK_OFF[1].load(Relaxed)),
        feedback_ang_l: f32::from_bits(STAT_FEEDBACK_ANG[0].load(Relaxed)),
        feedback_ang_r: f32::from_bits(STAT_FEEDBACK_ANG[1].load(Relaxed)),
    }
}
