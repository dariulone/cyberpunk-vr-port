//! Hybrid Mode (Blade Protocol 0.9.33 / `d0aad66` 1:1 port of `hybrid_visual.lua` + `hybrid_combat.reds`):
//! deploy an independent Mantis Blade on the free arm while holding a firearm, katana, or knife in the
//! primary hand, or carry an already-open Hybrid blade cleanly when unarmed.
//!
//! - Zero CET/Lua/Redscript/ArchiveXL runtime dependencies: all 8 pose meshes (`pco_mantis_hybrid_{edge,mech,skin}_{left,right}`)
//!   and slot bindings (`pco_mantis_hybrid_slots`) are packed into `cyberpunkvrport.archive`.
//! - Never calls `Toggle(false)` on hybrid components; hides cleanly via `chunkMask = 0` + proxy refresh,
//!   uses bitmath for pose/blood/30-stage friction heat (`edgeMask` zero-reload bit swap), and swaps closed
//!   arm skin layers (`STOWED_MESHES`) with dissolve staging and safe restoration on fold/clear.
//! - Computes exact world blade geometry from `Wrist_2_JNT` (`hybrid_twist_{left,right}` + `BLADE3_POSE` +
//!   `BASE_LOCAL`/`TIP_LOCAL`), drives Y-pitch/Z-yaw `moveEdge` dynamic articulation via `BladeSpring`, and
//!   synchronizes with native PhysX (`bp_blade::push_hybrid_target` / `read_external_pose`).
//! - Targeted `Attack_GameEffect` strikes use the installed `ArmsCW` `WeaponItemRecord` attacks, real
//!   `Physical/Thermal/Electric/Chemical` item stats + speed scaling + friction heat bonus & Burning ignite.

use super::deploy::FlickDetector;
use super::gun_press::{GunPress, HeldGun};
use super::{
    cross3, dot3, len3, norm3, play_haptic, play_sound, qmul, qrot, sub3, v3_add, v3_mul,
    BladeGeom, Config, HandWorldSnapshot,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const HYBRID_OPEN_SECS: f32 = 0.28;
const HYBRID_CLOSE_SECS: f32 = 0.32;
const HYBRID_REARM_WAIT: f32 = 0.28;
const HYBRID_SWING_SPEED: f32 = 1.85;
const HYBRID_STRONG_SPEED: f32 = 4.6;
const HYBRID_HIT_COOLDOWN: f64 = 0.24;
const TWO_HAND_GUARD_M: f32 = 0.18;
const FOREARM_FALLBACK_M: f32 = 0.265;
const FOLD_ANGLE_RAD: f32 = 108.0 * std::f32::consts::PI / 180.0;
const TRIGGER_PRESS_THRESH: f32 = 0.55;
pub(super) const TRIGGER_RELEASE_THRESH: f32 = 0.35;
const MAX_STROKE_HOLD_SECS: f32 = 0.85;

/// Exact blade endpoints in `blade03_JNT` (`hybrid_visual.lua:50-57`).
pub const BASE_LOCAL: [[f32; 3]; 2] = [[-0.180, 0.0, -0.041], [0.180, 0.0, 0.041]];
pub const TIP_LOCAL: [[f32; 3]; 2] = [[0.391, 0.0, -0.016], [-0.391, 0.0, 0.016]];

/// Exact dorsal vectors & canonical axes from `player_man_fpp_deformations.rig.json` (`hybrid_visual.lua:19-37`).
const DORSAL_HAND: [[f32; 3]; 2] = [[-0.01113, 0.02129, 0.99971], [0.01113, -0.02129, -0.99971]];
const DORSAL_FOREARM: [[f32; 3]; 2] = [[-0.01113, 0.08126, 0.99663], [0.01113, -0.08127, -0.99663]];
const HAND_ALONG_AXIS: [[f32; 3]; 2] = [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]];
const BLADE3_MOUNT_ROT: [[f32; 4]; 2] = [
    [0.081_602_28, 0.086_741_38, -0.687_213_2, -0.716_627_54],
    [-0.716_629_04, 0.687_214_4, 0.086_732_11, -0.081_589_05],
];
const OPEN_OFFSET: [[f32; 3]; 2] = [[-0.048, 0.032, 0.200], [0.046, 0.031, 0.199]];
const STOWED_OFFSET: [[f32; 3]; 2] = [[-0.018, -0.165, 0.028], [0.018, -0.165, 0.028]];

/// Exact `init.lua:48-51` vanilla stowed closed-arm skin mesh hashes replaced while Hybrid arm is open.
const STOWED_MESHES_LEFT: [u64; 2] = [6_425_049_843_978_974_652, 6_221_173_500_735_319_214];
const STOWED_MESHES_RIGHT: [u64; 2] = [15_245_066_974_529_976_177, 12_719_771_951_750_588_747];

const DRAW_SOUND_CUES: [&[&str]; 3] = [
    &["w_cyb_mantis_mechanical"],
    &["w_cyb_mantis_whoosh_synth"],
    &["w_cyb_mantis_scrape_medium", "w_cyb_mantis_whoosh_fast"],
];
const FOLD_SOUNDS: [&str; 3] = [
    "w_cyb_mantis_unequip",
    "w_cyb_mantis_whoosh_synth",
    "w_cyb_mantis_ring",
];

/// Exact non-uniform keyframe schedule from `hybrid_visual.lua::poseIndex` (`{24,48,72,96,120,144,192,240}`).
pub fn hybrid_pose_index(progress: f32) -> Option<usize> {
    if progress <= 0.01 {
        return None;
    }
    const FRAMES: [f32; 8] = [24.0, 48.0, 72.0, 96.0, 120.0, 144.0, 192.0, 240.0];
    let want = 24.0 + progress.clamp(0.0, 1.0) * (240.0 - 24.0);
    let mut best = 0usize;
    let mut best_d = f32::MAX;
    for (i, &f) in FRAMES.iter().enumerate() {
        let d = (f - want).abs();
        if d < best_d {
            best_d = d;
            best = i;
        }
    }
    Some(best)
}

/// Exact 8-keyframe chunkMasks from Blade Protocol `hybrid_bone_poses.lua`.
const HYBRID_MECH_MASKS: [u64; 8] = [
    2047,
    63_551,
    2_031_679,
    65_011_775,
    2_080_374_847,
    66_571_993_151,
    2_130_303_778_879,
    68_169_720_922_175,
];
const HYBRID_EDGE_MASKS: [u64; 8] = [
    7,
    56,
    448,
    3_584,
    28_672,
    229_376,
    1_835_008,
    14_680_064,
];
const HYBRID_SKIN_MASKS: [u64; 8] = [
    127,
    911,
    7_183,
    57_359,
    458_767,
    3_670_031,
    29_360_143,
    234_881_039,
];

/// Exact 1:1 `edgeMask` bitmath (`hybrid_visual.lua:723-730`):
/// - Clears each pose's blood submesh bit (`4 << (3 * idx)`) when unstained.
/// - On pose 7 (`idx == 7`), replaces base metal bit `1 << 21` with baked friction heat bit `1 << (23 + stage)`.
#[inline]
pub fn hybrid_edge_mask(idx: usize, element: MantisElement, heat_stage: u32, bloody: bool) -> u64 {
    let k = idx.min(7);
    let mut mask = HYBRID_EDGE_MASKS[k] - if bloody { 0 } else { 4u64 << (3 * k) };
    if k == 7 && element != MantisElement::Thermal && heat_stage > 0 {
        let stage = heat_stage.clamp(1, 30);
        mask = mask - (1u64 << 21) + (1u64 << (23 + stage));
    }
    mask
}

/// Exact `blade03_JNT` offsets (x, y, z) and orientations (i, j, k, r) in `Wrist_2_JNT` (`hybrid_bone_poses.lua`).
const BLADE3_POSE: [[([f32; 3], [f32; 4]); 8]; 2] = [
    [
        ([-0.085014, 0.080850, 0.087952], [-0.1395805, 0.0151673, -0.1537378, 0.9780858]),
        ([-0.062086, 0.140630, 0.020627], [-0.5710343, 0.0179805, -0.1032952, 0.8142031]),
        ([-0.048669, 0.150161, 0.022606], [-0.5391563, -0.0687525, -0.1834425, 0.8191047]),
        ([-0.034815, 0.153913, 0.044913], [-0.4891222, -0.1186981, -0.2324100, 0.8322595]),
        ([-0.034782, 0.135150, 0.092443], [-0.4270616, -0.0376628, -0.1216002, 0.8952169]),
        ([-0.019250, 0.100543, 0.132415], [-0.3309674, 0.0206412, -0.0306776, 0.9429175]),
        ([0.024209, 0.073087, 0.179366], [-0.1899587, 0.0025919, -0.0008034, 0.9817883]),
        ([0.037260, 0.064608, 0.194095], [-0.1593044, -0.0044767, -0.0206341, 0.9870037]),
    ],
    [
        ([0.086952, -0.082251, -0.086100], [-0.1395730, 0.0151613, -0.1537384, 0.9780869]),
        ([0.064024, -0.142028, -0.018777], [-0.5710278, 0.0179759, -0.1032947, 0.8142078]),
        ([0.050607, -0.151559, -0.020755], [-0.5391500, -0.0687589, -0.1834400, 0.8191088]),
        ([0.036754, -0.155311, -0.043062], [-0.4891159, -0.1187059, -0.2324065, 0.8322630]),
        ([0.036721, -0.136549, -0.090592], [-0.4270545, -0.0376680, -0.1215988, 0.8952202]),
        ([0.021188, -0.101943, -0.130564], [-0.3309597, 0.0206382, -0.0306779, 0.9429202]),
        ([-0.022270, -0.074488, -0.177514], [-0.1899507, 0.0025896, -0.0008036, 0.9817899]),
        ([-0.035322, -0.066009, -0.192243], [-0.1592964, -0.0044796, -0.0206342, 0.9870050]),
    ],
];

/// Lock-free flag read by `vr_healing.rs::hand_free()` so healing never spawns inside an open Hybrid blade.
static LEFT_HYBRID_OPEN: AtomicBool = AtomicBool::new(false);
/// The same for the right hand (healing with the right hand in left-handed mode).
static RIGHT_HYBRID_OPEN: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn left_hybrid_open() -> bool {
    LEFT_HYBRID_OPEN.load(Ordering::Acquire)
}

#[inline]
pub fn right_hybrid_open() -> bool {
    RIGHT_HYBRID_OPEN.load(Ordering::Acquire)
}

/// Active targeted Hybrid strikes (`attack_ptr -> (target_eid, created_time, claimed)`) filtered in `ProcessPipeline`.
static HYBRID_STRIKES: Mutex<Option<HashMap<usize, (u64, f64, bool)>>> = Mutex::new(None);

pub fn register_hybrid_attack(attack_ptr: usize, target_eid: u64, now: f64) {
    let mut g = HYBRID_STRIKES.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.retain(|_, &mut (_, t, _)| now - t < 1.5);
    map.insert(attack_ptr, (target_eid, now, false));
}

/// Returns `None` if `attack_ptr` is not a Hybrid strike, `Some(true)` on the single allowed hit against
/// its intended `target_eid`, or `Some(false)` for any wrong target or duplicate sub-tick hit.
pub fn claim_hybrid_hit(attack_ptr: usize, target_eid: u64) -> Option<bool> {
    let mut g = HYBRID_STRIKES.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.as_mut()?;
    let entry = map.get_mut(&attack_ptr)?;
    if target_eid != 0 && target_eid == entry.0 && !entry.2 {
        entry.2 = true;
        Some(true)
    } else {
        Some(false)
    }
}

pub fn clear_hybrid_attacks() {
    if let Ok(mut g) = HYBRID_STRIKES.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MantisElement {
    Physical,
    Thermal,
    Electric,
    Chemical,
}

impl MantisElement {
    pub fn prefix(self, max_tac: bool) -> &'static str {
        if max_tac {
            "max_tac"
        } else {
            match self {
                Self::Physical => "default",
                Self::Thermal => "thermal",
                Self::Electric => "electric",
                Self::Chemical => "chemical",
            }
        }
    }
}

#[inline]
pub(super) fn qconj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

#[inline]
fn qnorm(q: [f32; 4]) -> Option<[f32; 4]> {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !n.is_finite() || n < 1e-6 {
        return None;
    }
    Some([q[0] / n, q[1] / n, q[2] / n, q[3] / n])
}

#[inline]
fn q_axis_angle(axis: [f32; 3], rad: f32) -> [f32; 4] {
    let h = rad * 0.5;
    let s = h.sin();
    [axis[0] * s, axis[1] * s, axis[2] * s, h.cos()]
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

#[inline]
fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

fn mat_to_quat(m: &[[f32; 4]; 4]) -> Option<[f32; 4]> {
    // REDengine Matrix rows are X, Y, Z basis axes in world space (row-vector convention).
    let (m00, m01, m02) = (m[0][0], m[1][0], m[2][0]);
    let (m10, m11, m12) = (m[0][1], m[1][1], m[2][1]);
    let (m20, m21, m22) = (m[0][2], m[1][2], m[2][2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    qnorm(q)
}

fn orient_mesh(axis: [f32; 3], dorsal: [f32; 3]) -> Option<[f32; 4]> {
    let cy = axis[1];
    let swing = if cy < -0.9999 {
        [1.0, 0.0, 0.0, 0.0]
    } else if cy < 0.9999 {
        let cr = cross3([0.0, 1.0, 0.0], axis);
        qnorm([cr[0], cr[1], cr[2], 1.0 + cy])?
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let normal = qrot(swing, [0.0, 0.0, 1.0]);
    let cr2 = cross3(normal, dorsal);
    let half = 0.5 * dot3(cr2, axis).atan2(dot3(normal, dorsal));
    let sh = half.sin();
    let turn = [axis[0] * sh, axis[1] * sh, axis[2] * sh, half.cos()];
    qnorm(qmul(turn, swing))
}

#[derive(Clone, Copy, Debug)]
struct HybridPose {
    base: [f32; 3],
    tip: [f32; 3],
    blade3_pos: [f32; 3],
    blade3_rot: [f32; 4],
    wrist: [f32; 3],
    forearm: [f32; 3],
}

fn bone_blade_pose(
    side: usize,
    twist_pos: [f32; 3],
    twist_rot: [f32; 4],
    idx: usize,
    wrist: [f32; 3],
    forearm: [f32; 3],
) -> Option<HybridPose> {
    let fq = qnorm(twist_rot)?;
    if !finite3(twist_pos) {
        return None;
    }
    let (rel_p, rel_q) = BLADE3_POSE[side.min(1)][idx.min(7)];
    let blade3_pos = v3_add(twist_pos, qrot(fq, rel_p));
    let blade3_rot = qnorm(qmul(fq, rel_q))?;
    let base = v3_add(blade3_pos, qrot(blade3_rot, BASE_LOCAL[side]));
    let tip = v3_add(blade3_pos, qrot(blade3_rot, TIP_LOCAL[side]));
    Some(HybridPose { base, tip, blade3_pos, blade3_rot, wrist, forearm })
}

fn compute_blade_pose(
    side: usize,
    forearm_pos: Option<[f32; 3]>,
    forearm_rot: Option<[f32; 4]>,
    wrist_pos: [f32; 3],
    hand_rot: [f32; 4],
    progress: f32,
    arm_pos: Option<[f32; 3]>,
) -> Option<HybridPose> {
    let hq = qnorm(hand_rot)?;
    if !finite3(wrist_pos) {
        return None;
    }
    let eff_forearm = match forearm_pos {
        Some(fp) if finite3(fp) && (0.05..=0.75).contains(&len3(sub3(wrist_pos, fp))) => fp,
        _ => match arm_pos {
            Some(ap) if finite3(ap) && (0.12..=0.90).contains(&len3(sub3(wrist_pos, ap))) => {
                let d = sub3(wrist_pos, ap);
                sub3(wrist_pos, v3_mul(d, FOREARM_FALLBACK_M / len3(d)))
            }
            _ => {
                let axis_est = qrot(hq, HAND_ALONG_AXIS[side]);
                sub3(wrist_pos, v3_mul(axis_est, FOREARM_FALLBACK_M))
            }
        },
    };
    let axis_raw = sub3(wrist_pos, eff_forearm);
    let axis_len = len3(axis_raw);
    if !(0.05..=0.90).contains(&axis_len) {
        return None;
    }
    let axis = v3_mul(axis_raw, 1.0 / axis_len);
    let mut dorsal = {
        let d = qrot(hq, DORSAL_HAND[side]);
        let p = sub3(d, v3_mul(axis, dot3(d, axis)));
        (len3(p) >= 1e-3).then(|| v3_mul(p, 1.0 / len3(p)))
    };
    if dorsal.is_none() {
        if let Some(fq) = forearm_rot.and_then(qnorm) {
            let d = qrot(fq, DORSAL_FOREARM[side]);
            let p = sub3(d, v3_mul(axis, dot3(d, axis)));
            if len3(p) >= 1e-3 {
                dorsal = Some(v3_mul(p, 1.0 / len3(p)));
            }
        }
    }
    let mount = orient_mesh(axis, dorsal?)?;
    let p = progress.clamp(0.0, 1.0);
    let (off_mount, anim_mount) = if p >= 0.999 {
        (OPEN_OFFSET[side], mount)
    } else {
        let u = smoothstep(p / 0.45);
        let v = smoothstep((p - 0.18) / 0.82);
        let st = STOWED_OFFSET[side];
        let op = OPEN_OFFSET[side];
        let off = [
            st[0] + (op[0] - st[0]) * u,
            st[1] + (op[1] - st[1]) * u,
            st[2] + (op[2] - st[2]) * u,
        ];
        let fold_rad = (1.0 - v) * FOLD_ANGLE_RAD;
        let am = qnorm(qmul(mount, q_axis_angle([1.0, 0.0, 0.0], fold_rad))).unwrap_or(mount);
        (off, am)
    };
    let blade3_pos = v3_add(wrist_pos, qrot(mount, off_mount));
    let blade3_rot = qnorm(qmul(anim_mount, BLADE3_MOUNT_ROT[side]))?;
    let base = v3_add(blade3_pos, qrot(blade3_rot, BASE_LOCAL[side]));
    let tip = v3_add(blade3_pos, qrot(blade3_rot, TIP_LOCAL[side]));
    Some(HybridPose { base, tip, blade3_pos, blade3_rot, wrist: wrist_pos, forearm: eff_forearm })
}

struct EdgeMotionBackup {
    edge: WeakHandle,
    pos: [f32; 4],
    rot: [f32; 4],
}

#[derive(Default)]
struct BonePairState {
    edge: WeakHandle,
    mech: WeakHandle,
    loaded_edge: bool,
    loaded_mech: bool,
    last_edge_mask: Option<u64>,
    last_mech_mask: Option<u64>,
    last_look: u64,
    next_check: f64,
    motion: Option<EdgeMotionBackup>,
    motion_failed: bool,
}

#[derive(Default)]
struct OpenArmState {
    skin: WeakHandle,
    staged: bool,
    revealed: bool,
    visible: bool,
    fallback: bool,
    retry_at: f64,
    since: f64,
    check_at: f64,
    scan_at: f64,
    mask: u64,
    look: u64,
    hidden: HashMap<u64, (WeakHandle, u64)>,
}

pub struct HybridHitEvent {
    pub npc: Handle,
    pub side: usize,
    pub hit_pos: [f32; 3],
    pub tip_vel: [f32; 3],
    pub base: [f32; 3],
    pub tip: [f32; 3],
    pub edge: [f32; 3],
    pub blood_amount: f32,
}

pub struct HybridTickCtx<'a> {
    pub cfg: &'a Config,
    pub player: &'a Handle,
    pub player_eid: u64,
    pub other_weapon: bool,
    pub unarmed: bool,
    pub mantis_equipped: bool,
    pub throwing_held: bool,
    pub weapon_in_left: bool,
    pub snap: &'a HandWorldSnapshot,
    pub raw_hands: [Option<[f32; 3]>; 2],
    pub triggers: [f32; 2],
    /// The firearm in the other hand, read while the free hand's trigger is pulled.
    pub gun: Option<HeldGun>,
    pub shared_162: f32,
    pub shared_165: f32,
    pub heat_f32: f32,
    pub bloody: bool,
    pub passive: bool,
    pub climbing: bool,
    pub parrying: bool,
    pub dive_active: bool,
    pub touching_world: bool,
    pub dash_protected: bool,
    pub sword_dash_busy: bool,
    pub hand_busy: bool,
    pub two_hand_active: bool,
    pub weapons_forbidden: bool,
    pub dt: f32,
    pub now: f64,
}

pub struct HybridState {
    cached_player_eid: u64,
    last_implant_check: f64,
    pub has_mantis_installed: bool,
    dev_forced: bool,
    pub element: MantisElement,
    pub max_tac: bool,
    pub active_side: Option<usize>,
    pub open: bool,
    pub progress: f32,
    flick: FlickDetector,
    trig_down: bool,
    trig_blocked: bool,
    stroke_active: bool,
    stroke_retract: bool,
    stroke_elapsed: f32,
    rearm_wait: f32,
    lt_block_until: f64,
    reload_slot_live: bool,
    gun_press: GunPress,
    two_hand_suppressed: bool,
    draw_cue: Option<usize>,
    pending_draw: bool,
    prev_track_pos: Option<[f32; 3]>,
    prev_tip_world: Option<[f32; 3]>,
    last_hit_at: f64,
    motion_cooldown: f32,
    hybrid_slots: WeakHandle,
    item_slots: WeakHandle,
    bones: [BonePairState; 2],
    open_arms: [OpenArmState; 2],
    pending_hit: Option<HybridHitEvent>,
    pub strike_count: u32,
    pub toggle_count: u32,
}

impl Default for HybridState {
    fn default() -> Self {
        Self {
            cached_player_eid: 0,
            last_implant_check: -10.0,
            has_mantis_installed: false,
            dev_forced: false,
            element: MantisElement::Physical,
            max_tac: false,
            active_side: None,
            open: false,
            progress: 0.0,
            flick: FlickDetector::default(),
            trig_down: false,
            trig_blocked: false,
            stroke_active: false,
            stroke_retract: false,
            stroke_elapsed: 0.0,
            rearm_wait: 0.0,
            lt_block_until: -10.0,
            reload_slot_live: false,
            gun_press: GunPress::default(),
            two_hand_suppressed: false,
            draw_cue: None,
            pending_draw: false,
            prev_track_pos: None,
            prev_tip_world: None,
            last_hit_at: -10.0,
            motion_cooldown: 0.0,
            hybrid_slots: WeakHandle::null(),
            item_slots: WeakHandle::null(),
            bones: [BonePairState::default(), BonePairState::default()],
            open_arms: [OpenArmState::default(), OpenArmState::default()],
            pending_hit: None,
            strike_count: 0,
            toggle_count: 0,
        }
    }
}

impl HybridState {
    /// Called on menu/map/overlay/pause/vehicle/cutscene suspend so stale pre-menu positions and carried-over
    /// held triggers never fire Hybrid Mantis Blade on the first frame back in gameplay.
    pub fn suspend_input(&mut self) {
        self.prev_track_pos = None;
        self.stroke_active = false;
        self.stroke_elapsed = 0.0;
        self.rearm_wait = 0.0;
        self.lt_block_until = -10.0;
        self.trig_down = true;
        self.trig_blocked = true;
        self.flick.reset();
    }

    pub fn take_pending_hit(&mut self) -> Option<HybridHitEvent> {
        self.pending_hit.take()
    }

    pub fn is_open_fully(&self) -> bool {
        self.active_side.is_some() && self.open && self.progress >= 0.90
    }

    pub fn is_active(&self) -> bool {
        self.active_side.is_some() && (self.open || self.progress > 0.01)
    }

    pub fn active_side(&self) -> Option<usize> {
        self.active_side
    }

    pub fn element_str(&self) -> &'static str {
        match self.element {
            MantisElement::Thermal => "thermal",
            MantisElement::Electric => "electric",
            MantisElement::Chemical => "chemical",
            MantisElement::Physical => "physical",
        }
    }

    /// Seamless handoff when player switches from open native Mantis to another weapon (`hybrid_visual.lua:1077-1090`).
    pub fn handoff_from_native(&mut self, side: usize, player: &Handle, player_eid: u64) {
        if side >= 2 {
            return;
        }
        self.ensure_components(player, player_eid);
        self.active_side = Some(side);
        self.open = true;
        self.progress = 1.0;
        self.draw_cue = None;
        self.pending_draw = false;
        self.stroke_active = false;
        self.rearm_wait = HYBRID_REARM_WAIT;
        self.set_two_hand_suppress(true);
        LEFT_HYBRID_OPEN.store(side == 0, Ordering::Release);
        RIGHT_HYBRID_OPEN.store(side == 1, Ordering::Release);
    }

    pub fn reset(&mut self) {
        self.hide_all_visuals();
        self.set_two_hand_suppress(false);
        *self = Self::default();
        LEFT_HYBRID_OPEN.store(false, Ordering::Release);
        RIGHT_HYBRID_OPEN.store(false, Ordering::Release);
        clear_hybrid_attacks();
    }

    pub fn force_deploy(&mut self, player: &Handle, side: usize, open: bool, instant: bool, _now: f64) {
        let s = side.min(1);
        self.active_side = Some(s);
        self.open = open;
        self.dev_forced = open;
        if instant {
            self.progress = if open { 1.0 } else { 0.0 };
            if !open {
                self.hide_all_visuals();
            }
        }
        self.stroke_active = false;
        self.flick.reset();
        self.toggle_count += 1;
        self.play_cue(player, s, open);
        self.set_two_hand_suppress(open || self.progress > 0.01);
        LEFT_HYBRID_OPEN.store(s == 0 && self.progress > 0.15, Ordering::Release);
        RIGHT_HYBRID_OPEN.store(s == 1 && self.progress > 0.15, Ordering::Release);
    }

    fn set_two_hand_suppress(&mut self, on: bool) {
        if self.two_hand_suppressed == on {
            return;
        }
        self.two_hand_suppressed = on;
        cvr_rig::vrik::two_hand::set_hybrid_two_hand_suppress(on);
    }

    fn play_cue(&mut self, player: &Handle, side: usize, deploy: bool) {
        self.pending_draw = false;
        self.draw_cue = deploy.then_some(1);
        if !deploy {
            for cue in FOLD_SOUNDS {
                play_sound(player, cue);
            }
        }
        play_haptic(if side == 0 { 1 } else { 2 }, if deploy { 0.65 } else { 0.45 }, if deploy { 45.0 } else { 35.0 });
    }

    fn probe_implant(&mut self, player: &Handle, now: f64) {
        if self.dev_forced {
            self.has_mantis_installed = true;
            return;
        }
        if now - self.last_implant_check < 0.8 {
            return;
        }
        self.last_implant_check = now;
        self.has_mantis_installed = false;
        self.element = MantisElement::Physical;
        self.max_tac = false;

        let Some(id) = installed_arms_mantis_id(player) else {
            return;
        };
        self.has_mantis_installed = true;
        let (elem, max_tac) = detect_installed_element_and_maxtac(player, &id);
        self.element = elem;
        self.max_tac = max_tac;
    }

    fn ensure_components(&mut self, player: &Handle, player_eid: u64) {
        if self.cached_player_eid != player_eid {
            self.hide_all_visuals();
            self.cached_player_eid = player_eid;
            self.hybrid_slots = WeakHandle::null();
            self.item_slots = WeakHandle::null();
            self.bones = [BonePairState::default(), BonePairState::default()];
            self.open_arms = [OpenArmState::default(), OpenArmState::default()];
            self.last_implant_check = -10.0;
        }
        if player.is_null() {
            return;
        }
        if self.hybrid_slots.lock().is_null() {
            let c = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed("pco_mantis_hybrid_slots").0)]);
            if !c.is_null() {
                self.hybrid_slots = WeakHandle::from_handle(&c);
            }
        }
        if self.item_slots.lock().is_null() {
            let c = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed("ItemAttachmentSlots").0)]);
            if !c.is_null() {
                self.item_slots = WeakHandle::from_handle(&c);
            }
        }
        const EDGE_NAMES: [&str; 2] = ["pco_mantis_hybrid_edge_left", "pco_mantis_hybrid_edge_right"];
        const MECH_NAMES: [&str; 2] = ["pco_mantis_hybrid_mech_left", "pco_mantis_hybrid_mech_right"];
        for side in 0..2 {
            if self.bones[side].edge.lock().is_null() {
                let c = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(EDGE_NAMES[side]).0)]);
                if !c.is_null() {
                    self.bones[side].edge = WeakHandle::from_handle(&c);
                    self.bones[side].loaded_edge = false;
                }
            }
            if self.bones[side].mech.lock().is_null() {
                let c = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(MECH_NAMES[side]).0)]);
                if !c.is_null() {
                    self.bones[side].mech = WeakHandle::from_handle(&c);
                    self.bones[side].loaded_mech = false;
                }
            }
        }
    }

    fn restore_motion(&mut self, side: usize) {
        if let Some(backup) = self.bones[side].motion.take() {
            let edge = backup.edge.lock();
            if !edge.is_null() {
                let _ = crate::mechanics::belt::m::<()>(
                    &edge,
                    "SetLocalTransform",
                    &[
                        crate::script_call::Value::Ptr(backup.pos.as_ptr().cast()),
                        crate::script_call::Value::Ptr(backup.rot.as_ptr().cast()),
                    ],
                );
            }
        }
    }

    fn release_bones(&mut self, side: usize) {
        self.restore_motion(side);
        let b = &mut self.bones[side];
        let edge = b.edge.lock();
        let mech = b.mech.lock();
        if !edge.is_null() {
            let _ = apply_pose(&edge, 0, None, false);
        }
        if !mech.is_null() {
            let _ = apply_pose(&mech, 0, None, false);
        }
        b.last_edge_mask = Some(0);
        b.last_mech_mask = Some(0);
    }

    fn restore_arm(&mut self, side: usize) {
        let arm = &mut self.open_arms[side];
        for (_, (wh, old_mask)) in arm.hidden.drain() {
            let c = wh.lock();
            if !c.is_null() {
                let _ = set_arm_mask(&c, old_mask, Some(0));
            }
        }
        if arm.staged {
            let skin = arm.skin.lock();
            if !skin.is_null() {
                let _ = set_arm_mask(&skin, 0, None);
                let _ = crate::engine_objects::component_dissolve(&skin, false, 2);
            }
        }
        *arm = OpenArmState::default();
    }

    fn hide_blade(&mut self, side: usize) {
        self.release_bones(side);
        self.restore_arm(side);
    }

    fn hide_all_visuals(&mut self) {
        for side in 0..2 {
            self.hide_blade(side);
        }
    }

    /// Exact `hybrid_visual.lua:675-761` pose mask & appearance update (ZERO `Toggle(false)` calls!).
    fn draw_bones(
        &mut self,
        player: &Handle,
        side: usize,
        idx: usize,
        heat_stage: u32,
        bloody: bool,
        now: f64,
    ) -> bool {
        const EDGE_NAMES: [&str; 2] = ["pco_mantis_hybrid_edge_left", "pco_mantis_hybrid_edge_right"];
        const MECH_NAMES: [&str; 2] = ["pco_mantis_hybrid_mech_left", "pco_mantis_hybrid_mech_right"];
        if idx == 7 && now >= self.bones[side].next_check {
            self.bones[side].next_check = now + 0.16;
            let cur_e = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(EDGE_NAMES[side]).0)]);
            let old_e = self.bones[side].edge.lock();
            if !cur_e.is_null() && crate::engine_objects::component_key(&cur_e) != crate::engine_objects::component_key(&old_e) {
                self.restore_motion(side);
                if !old_e.is_null() {
                    let _ = apply_pose(&old_e, 0, None, false);
                }
                self.bones[side].edge = WeakHandle::from_handle(&cur_e);
                self.bones[side].loaded_edge = false;
                self.bones[side].last_edge_mask = None;
                self.bones[side].motion_failed = false;
            }
            let cur_m = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(MECH_NAMES[side]).0)]);
            let old_m = self.bones[side].mech.lock();
            if !cur_m.is_null() && crate::engine_objects::component_key(&cur_m) != crate::engine_objects::component_key(&old_m) {
                self.restore_motion(side);
                if !old_m.is_null() {
                    let _ = apply_pose(&old_m, 0, None, false);
                }
                self.bones[side].mech = WeakHandle::from_handle(&cur_m);
                self.bones[side].loaded_mech = false;
                self.bones[side].last_mech_mask = None;
                self.bones[side].motion_failed = false;
            }
        }
        let b = &mut self.bones[side];
        let edge = b.edge.lock();
        let mech = b.mech.lock();
        if edge.is_null() || mech.is_null() {
            return false;
        }
        let look = CName::hashed(self.element.prefix(self.max_tac)).0;
        let edge_mask = hybrid_edge_mask(idx, self.element, heat_stage, bloody);
        let mech_mask = HYBRID_MECH_MASKS[idx.min(7)];

        let need_e = b.last_edge_mask != Some(edge_mask)
            || b.last_look != look
            || !b.loaded_edge
            || read_chunk_mask(&edge) != Some(edge_mask);
        let need_m = b.last_mech_mask != Some(mech_mask)
            || b.last_look != look
            || !b.loaded_mech
            || read_chunk_mask(&mech) != Some(mech_mask);

        let ok_e = if need_e {
            let first = !b.loaded_edge || b.last_look != look;
            if apply_pose(&edge, edge_mask, Some(look), first) {
                b.loaded_edge = true;
                b.last_edge_mask = Some(edge_mask);
                true
            } else {
                false
            }
        } else {
            true
        };
        let ok_m = if need_m {
            let first = !b.loaded_mech || b.last_look != look;
            if apply_pose(&mech, mech_mask, Some(look), first) {
                b.loaded_mech = true;
                b.last_mech_mask = Some(mech_mask);
                true
            } else {
                false
            }
        } else {
            true
        };
        if ok_e && ok_m {
            b.last_look = look;
        }
        b.last_edge_mask == Some(edge_mask) && b.last_mech_mask == Some(mech_mask)
    }

    /// Exact `hybrid_visual.lua:851-941`: open forearm skin flap & hide vanilla closed arm mesh cleanly.
    fn draw_arm(&mut self, player: &Handle, side: usize, idx: usize, now: f64) {
        const SKIN_NAMES: [&str; 2] = ["pco_mantis_hybrid_skin_left", "pco_mantis_hybrid_skin_right"];
        let mask = HYBRID_SKIN_MASKS[idx.min(7)];
        if self.open_arms[side].fallback {
            if self.open_arms[side].retry_at <= 0.0 || now < self.open_arms[side].retry_at || !self.open {
                return;
            }
            self.open_arms[side] = OpenArmState::default();
        }

        let mut skin = self.open_arms[side].skin.lock();
        if skin.is_null() || now >= self.open_arms[side].check_at {
            let cur = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(SKIN_NAMES[side]).0)]);
            if !skin.is_null()
                && (cur.is_null()
                    || crate::engine_objects::component_key(&cur) != crate::engine_objects::component_key(&skin))
            {
                self.restore_arm(side);
                self.open_arms[side].fallback = true;
                self.open_arms[side].retry_at = now + 0.35;
                return;
            }
            skin = cur;
            self.open_arms[side].skin = if skin.is_null() {
                WeakHandle::null()
            } else {
                WeakHandle::from_handle(&skin)
            };
            self.open_arms[side].check_at = now + 0.16;
        }
        if skin.is_null() || !r::b(&skin, "IsEnabled", &[]) {
            return;
        }

        if self.open_arms[side].staged && self.open_arms[side].mask != mask {
            if apply_pose(&skin, mask, None, false) {
                self.open_arms[side].mask = mask;
            } else {
                self.restore_arm(side);
                self.open_arms[side].fallback = true;
                self.open_arms[side].retry_at = now + 0.35;
                return;
            }
        }
        if now < self.open_arms[side].scan_at {
            return;
        }

        let layers = closed_arm_layers(player, side);
        if !self.open_arms[side].staged {
            let Some((_, _, first_app)) = layers.first().map(|(c, m, a)| (c, *m, *a)) else {
                return;
            };
            if crate::engine_objects::component_reload_pending(&skin) {
                return;
            }
            if !crate::engine_objects::component_dissolve(&skin, true, 2) {
                return;
            }
            self.open_arms[side].staged = true;
            self.open_arms[side].since = now;
            self.open_arms[side].look = first_app;
            self.open_arms[side].mask = mask;
            if !apply_pose(&skin, mask, Some(first_app), true) {
                self.restore_arm(side);
                self.open_arms[side].fallback = true;
                self.open_arms[side].retry_at = now + 0.35;
            }
            return;
        }

        if !self.open_arms[side].revealed {
            if crate::engine_objects::component_reload_pending(&skin)
                || !crate::engine_objects::component_dissolve_ready(&skin)
            {
                if now - self.open_arms[side].since > 0.65 {
                    self.restore_arm(side);
                    self.open_arms[side].fallback = true;
                    self.open_arms[side].retry_at = now + 0.35;
                }
                return;
            }
            let Some(&(_, _, first_app)) = layers.first() else {
                return;
            };
            if first_app != self.open_arms[side].look {
                self.restore_arm(side);
                self.open_arms[side].fallback = true;
                self.open_arms[side].retry_at = now + 0.35;
                return;
            }
            if !self.open_arms[side].visible {
                let _ = crate::engine_objects::component_dissolve(&skin, false, 2);
                self.open_arms[side].visible = true;
                return;
            }
            self.open_arms[side].revealed = true;
        } else if !crate::engine_objects::component_dissolve_ready(&skin)
            || crate::engine_objects::component_reload_pending(&skin)
        {
            // Skin render proxy lost after reveal (e.g., outfit swap / stream): immediately restore vanilla forearm!
            self.restore_arm(side);
            self.open_arms[side].fallback = true;
            self.open_arms[side].retry_at = now + 0.35;
            return;
        }

        self.open_arms[side].scan_at = now + 0.06;
        for (comp, old_mask, _) in layers {
            let key = crate::engine_objects::component_key(&comp);
            if set_arm_mask(&comp, 0, Some(old_mask)) {
                self.open_arms[side]
                    .hidden
                    .entry(key)
                    .or_insert_with(|| (WeakHandle::from_handle(&comp), old_mask));
            } else {
                self.restore_arm(side);
                self.open_arms[side].fallback = true;
                self.open_arms[side].retry_at = now + 0.35;
                return;
            }
        }
    }

    /// Exact `hybrid_visual.lua:587-642`: Y-pitch + Z-yaw `moveEdge` articulation pivoting around `pose.base`.
    #[allow(clippy::too_many_arguments)]
    fn step_motion(
        &mut self,
        player: &Handle,
        side: usize,
        pose: &mut HybridPose,
        fa_pos: [f32; 3],
        sh_pos: [f32; 3],
        hand_rot: [f32; 4],
        mode: i32,
        amp: f32,
        resp: f32,
    ) {
        if mode == 0 || amp <= 0.0 {
            self.restore_motion(side);
            return;
        }
        let mech = self.bones[side].mech.lock();
        let edge = self.bones[side].edge.lock();
        if mech.is_null() || edge.is_null() {
            self.restore_motion(side);
            return;
        }
        let Ok(l2w) = crate::mechanics::belt::m::<[[f32; 4]; 4]>(&mech, "GetLocalToWorld", &[]) else {
            self.restore_motion(side);
            return;
        };
        let root = [l2w[3][0], l2w[3][1], l2w[3][2]];
        let Some(orientation) = mat_to_quat(&l2w) else {
            self.restore_motion(side);
            return;
        };
        if !finite3(root) || len3(sub3(pose.base, root)) >= 2.8 {
            self.restore_motion(side);
            return;
        }
        let span = len3(sub3(fa_pos, sh_pos)) + len3(sub3(pose.wrist, fa_pos));
        if !(0.3..=1.0).contains(&span) {
            self.restore_motion(side);
            return;
        }
        let inv = qconj(orientation);
        let disp = qrot(inv, sub3(pose.wrist, sh_pos));
        let mount = qmul(pose.blade3_rot, qconj(BLADE3_MOUNT_ROT[side]));
        let bend = dot3(qrot(hand_rot, HAND_ALONG_AXIS[side]), qrot(mount, [0.0, 0.0, 1.0]));
        let m_local = qmul(inv, mount);
        let now_ms = unsafe { cvr_rig::vrik::gestures::now_ms() };
        let impaling = cvr_rig::vrik::physhands::bp_blade::is_impaling(side)
            || crate::mechanics::blade::pierce::is_pierce_or_lodged(side);
        let res = cvr_rig::vrik::mantis_playback::step_hybrid_motion(
            side,
            mode,
            disp,
            len3(disp) / span,
            m_local,
            amp,
            resp,
            bend,
            impaling,
            now_ms,
        );
        if res[3] < 0.5 || res[0].abs() > 0.251 || res[1].abs() > 0.12 || (res[0].abs() + res[1].abs()) < 1e-4 {
            self.restore_motion(side);
            return;
        }
        if self.bones[side].motion.is_none() {
            let p = crate::mechanics::belt::m::<[f32; 4]>(&edge, "GetLocalPosition", &[]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let q = crate::mechanics::belt::m::<[f32; 4]>(&edge, "GetLocalOrientation", &[]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            if len3([p[0], p[1], p[2]]) >= 0.002 || q[3].abs() <= 0.99999 {
                return;
            }
            self.bones[side].motion = Some(EdgeMotionBackup {
                edge: WeakHandle::from_handle(&edge),
                pos: p,
                rot: q,
            });
        }
        // Exact Y-pitch then Z-yaw articulation (`hybrid_visual.lua:597-611`).
        let turn = qmul(q_axis_angle([0.0, 1.0, 0.0], res[0]), q_axis_angle([0.0, 0.0, 1.0], res[1]));
        let Some(next_q) = qnorm(qmul(pose.blade3_rot, turn)) else {
            return;
        };
        let Some(q_local) = qnorm(qmul(qmul(inv, qmul(next_q, qconj(pose.blade3_rot))), orientation)) else {
            return;
        };
        let pivot = qrot(inv, sub3(pose.base, root));
        let offset = sub3(pivot, qrot(q_local, pivot));
        if !finite3(offset) || len3(offset) > 0.55 {
            self.restore_motion(side);
            return;
        }
        let pv = [offset[0], offset[1], offset[2], 1.0f32];
        let set_ok = crate::mechanics::belt::m::<()>(
            &edge,
            "SetLocalTransform",
            &[
                crate::script_call::Value::Ptr(pv.as_ptr().cast()),
                crate::script_call::Value::Ptr(q_local.as_ptr().cast()),
            ],
        )
        .is_ok();
        // Verify readback so a silently rejected `SetLocalTransform` never desyncs hitbox `pose.tip` (`hybrid_visual.lua:604-612`).
        let stuck = if set_ok {
            let rb_p = crate::mechanics::belt::m::<[f32; 4]>(&edge, "GetLocalPosition", &[]).unwrap_or([99.0; 4]);
            let rb_q = crate::mechanics::belt::m::<[f32; 4]>(&edge, "GetLocalOrientation", &[]).unwrap_or([0.0; 4]);
            let dp = len3(sub3([rb_p[0], rb_p[1], rb_p[2]], offset));
            let dq = (rb_q[0] * q_local[0] + rb_q[1] * q_local[1] + rb_q[2] * q_local[2] + rb_q[3] * q_local[3]).abs();
            dp <= 0.015 && dq >= 0.995
        } else {
            false
        };
        if !stuck {
            self.bones[side].motion_failed = true;
            self.restore_motion(side);
            return;
        }
        self.bones[side].motion_failed = false;
        pose.blade3_rot = next_q;
        pose.blade3_pos = sub3(pose.base, qrot(next_q, BASE_LOCAL[side]));
        pose.tip = v3_add(pose.blade3_pos, qrot(next_q, TIP_LOCAL[side]));
        if res[2] > 0.5 && self.motion_cooldown <= 0.0 {
            self.motion_cooldown = 1.1;
            play_sound(player, DRAW_SOUND_CUES[0][0]);
        }
    }

    /// Tick Hybrid Mode and return `(side, BladeGeom)` when open.
    /// `filter_fold` lets Charged Leap defer a retract flick while checking for a forward thrust.
    pub fn tick<F>(&mut self, ctx: &HybridTickCtx<'_>, mut filter_fold: F) -> Option<(usize, BladeGeom)>
    where
        F: FnMut(usize, bool, f32) -> bool,
    {
        self.ensure_components(ctx.player, ctx.player_eid);
        self.probe_implant(ctx.player, ctx.now);

        let dual_wield = !ctx.unarmed
            && (ctx.shared_165 > 0.5
                || rt::static_call("GameObject", "IsDualWielding", &[A::H(ctx.player)])
                    .is_some_and(|o| Val::of(&o).bool()));

        let free_side = if ctx.unarmed {
            self.active_side.unwrap_or(if ctx.weapon_in_left { 1 } else { 0 })
        } else if ctx.weapon_in_left {
            1
        } else {
            0
        };
        let has_visuals = !self.bones[free_side].edge.lock().is_null()
            && !self.bones[free_side].mech.lock().is_null();

        // Keep an already-open Hybrid blade if the primary hand becomes unarmed (`hybrid_visual.lua:1127-1140`).
        let carry_unarmed = ctx.unarmed && self.is_active();
        if !ctx.cfg.hybrid_enabled.load(Ordering::Relaxed)
            || (!ctx.other_weapon && !carry_unarmed)
            || ctx.mantis_equipped
            || dual_wield
            || !self.has_mantis_installed
            || !has_visuals
        {
            if self.is_active() || self.two_hand_suppressed {
                self.open = false;
                self.progress = 0.0;
                self.stroke_active = false;
                self.draw_cue = None;
                self.pending_draw = false;
                self.hide_all_visuals();
                self.set_two_hand_suppress(false);
            }
            self.active_side = None;
            LEFT_HYBRID_OPEN.store(false, Ordering::Release);
            RIGHT_HYBRID_OPEN.store(false, Ordering::Release);
            return None;
        }

        if self.active_side.is_some_and(|old| old != free_side) {
            let old = self.active_side.unwrap();
            self.hide_blade(old);
            self.open = false;
            self.progress = 0.0;
            self.stroke_active = false;
            self.draw_cue = None;
            self.pending_draw = false;
            self.flick.reset();
            self.prev_track_pos = None;
            self.prev_tip_world = None;
        }
        self.active_side = Some(free_side);

        let claimed_by_reload = !ctx.passive
            && !ctx.unarmed
            && ctx.shared_162 >= -0.5
            && (ctx.shared_162.round() as i32) == free_side as i32;
        let heal_busy = crate::mechanics::vr_healing::holding_hand(free_side);
        let throwing = !self.open && !ctx.unarmed && ctx.throwing_held;
        if throwing {
            self.lt_block_until = -10.0;
        }

        let valid = ctx.snap.valid && ctx.snap.hand_valid[free_side];
        let vel = if valid && ctx.dt > 1e-4 && ctx.dt <= 0.12 {
            let cur = ctx.snap.hand_track_pos[free_side];
            let v = match self.prev_track_pos {
                Some(prev) => v3_mul(sub3(cur, prev), 1.0 / ctx.dt),
                None => [0.0; 3],
            };
            self.prev_track_pos = Some(cur);
            v
        } else {
            if !valid {
                self.prev_track_pos = None;
            }
            [0.0; 3]
        };

        // A pump, a slide or a magazine pulled by the free hand (`hybrid_visual.lua` 0.9.41) leaves the blade as it is.
        let working_gun = self.gun_press.holds(
            ctx.triggers[free_side],
            ctx.raw_hands[free_side],
            ctx.gun.as_ref(),
            claimed_by_reload,
            ctx.now,
        );
        // Gesture recognition (hardened against two-hand rifle focus, busy hands, safe zones, and long trigger holds).
        let trigger_deploy_off = !ctx.cfg.trigger_deploy.load(Ordering::Relaxed);
        let suppress_input = trigger_deploy_off
            || ctx.passive
            || ctx.hand_busy
            || (!self.open && (ctx.two_hand_active || ctx.weapons_forbidden))
            || claimed_by_reload
            || working_gun
            || heal_busy
            || throwing
            || ctx.sword_dash_busy;
        if suppress_input {
            self.trig_down = true;
            self.trig_blocked = true;
            self.stroke_active = false;
            self.stroke_elapsed = 0.0;
            self.lt_block_until = -10.0;
            self.flick.reset();
            if heal_busy && self.open {
                self.open = false;
                self.play_cue(ctx.player, free_side, false);
            }
        } else {
            let retract = self.open;
            let trig = ctx.triggers[free_side];
            if !valid {
                self.trig_down = true;
                self.trig_blocked = true;
                self.stroke_active = false;
                self.stroke_elapsed = 0.0;
                self.rearm_wait = 0.0;
                self.flick.reset();
            } else if trig < TRIGGER_RELEASE_THRESH {
                self.trig_down = false;
                self.trig_blocked = false;
                self.stroke_active = false;
                self.stroke_elapsed = 0.0;
                self.rearm_wait = 0.0;
                self.flick.reset();
                if retract && filter_fold(free_side, false, ctx.dt) {
                    self.open = false;
                    self.toggle_count += 1;
                    self.play_cue(ctx.player, free_side, false);
                }
            } else if retract && ctx.dash_protected {
                self.trig_down = true;
                self.trig_blocked = true;
                self.stroke_active = false;
                self.stroke_elapsed = 0.0;
                self.flick.reset();
            } else {
                let mut late_retract = false;
                if retract && filter_fold(free_side, false, ctx.dt) {
                    late_retract = true;
                }
                if late_retract {
                    self.open = false;
                    self.toggle_count += 1;
                    self.play_cue(ctx.player, free_side, false);
                } else {
                    let spd = len3(vel);
                    let hands_too_close = match (ctx.raw_hands[0], ctx.raw_hands[1]) {
                        (Some(a), Some(b)) => len3(sub3(a, b)) < TWO_HAND_GUARD_M,
                        _ => false,
                    };
                    if trig >= TRIGGER_PRESS_THRESH
                        && !self.trig_blocked
                        && !self.stroke_active
                        && !self.trig_down
                        && (retract || !hands_too_close)
                    {
                        self.trig_down = true;
                        self.stroke_active = true;
                        self.stroke_retract = retract;
                        self.stroke_elapsed = 0.0;
                        self.flick.reset();
                    }
                    if self.stroke_active {
                        self.stroke_elapsed += ctx.dt.max(0.0);
                        if self.stroke_elapsed > MAX_STROKE_HOLD_SECS || self.stroke_retract != retract {
                            self.stroke_active = false;
                            self.trig_blocked = true;
                            self.flick.reset();
                        } else {
                            if spd.is_finite() && spd >= 0.35 {
                                self.lt_block_until = self.lt_block_until.max(ctx.now + 0.20);
                            }
                            let sens = if retract {
                                ctx.cfg.close_sensitivity.load(Ordering::Relaxed)
                            } else {
                                ctx.cfg.open_sensitivity.load(Ordering::Relaxed)
                            };
                            if self.flick.advance(vel, ctx.dt, sens) {
                                self.stroke_active = false;
                                self.trig_blocked = true;
                                self.flick.reset();
                                self.lt_block_until = self.lt_block_until.max(ctx.now + 0.25);
                                if !retract && !ctx.unarmed && crate::mechanics::arm_b::melee_arm_allowed(ctx.player) {
                                    self.open = true;
                                    self.pending_draw = true;
                                    self.toggle_count += 1;
                                } else if retract && filter_fold(free_side, true, ctx.dt) {
                                    self.open = false;
                                    self.toggle_count += 1;
                                    self.play_cue(ctx.player, free_side, false);
                                }
                            }
                        }
                    }
                }
            }
        }

        if !ctx.passive && free_side == 0 && ctx.now < self.lt_block_until {
            crate::mechanics::belt::native::<()>(
                "SetVRLeftTriggerBlock",
                &[crate::script_call::Value::Int32(1)],
            );
        }

        let target: f32 = if self.open { 1.0 } else { 0.0 };
        let dur = if self.open { HYBRID_OPEN_SECS } else { HYBRID_CLOSE_SECS };
        let step = if ctx.dt > 0.0 { ctx.dt / dur } else { 0.0 };
        self.progress = target.clamp(self.progress - step, self.progress + step);

        let active_vis = self.progress > 0.01 || self.open;
        self.set_two_hand_suppress(active_vis);
        LEFT_HYBRID_OPEN.store(free_side == 0 && self.progress > 0.15, Ordering::Release);
        RIGHT_HYBRID_OPEN.store(free_side == 1 && self.progress > 0.15, Ordering::Release);

        let other = 1 - free_side;
        self.hide_blade(other);
        if !active_vis {
            self.hide_blade(free_side);
            self.prev_tip_world = None;
            return None;
        }

        let Some(idx) = hybrid_pose_index(self.progress) else {
            self.hide_blade(free_side);
            self.prev_tip_world = None;
            return None;
        };
        let heat_stage = ((ctx.heat_f32 * 30.0).round() as u32).clamp(0, 30);
        let shown = self.draw_bones(ctx.player, free_side, idx, heat_stage, ctx.bloody, ctx.now);
        if shown && self.pending_draw && self.open {
            self.play_cue(ctx.player, free_side, true);
        }
        while let Some(cue) = self.draw_cue {
            if !shown || !self.open || self.progress < (cue as f32 - 1.0) / 23.0 {
                break;
            }
            if cue >= 1 && cue <= DRAW_SOUND_CUES.len() {
                for snd in DRAW_SOUND_CUES[cue - 1] {
                    play_sound(ctx.player, snd);
                }
            }
            self.draw_cue = if cue < DRAW_SOUND_CUES.len() { Some(cue + 1) } else { None };
        }
        self.draw_arm(ctx.player, free_side, idx, ctx.now);

        if !shown || !self.open || self.progress < 0.999 {
            self.restore_motion(free_side);
        }
        if !valid {
            self.prev_tip_world = None;
            return None;
        }

        // Exact `hybrid_visual.lua:1238-1262`: read `hybrid_twist_{left,right}` + forearm + arm + hand slots.
        let hs = self.hybrid_slots.lock();
        let is = self.item_slots.lock();
        let read_slot = |comp: &Handle, name: &str| -> Option<([f32; 3], [f32; 4])> {
            if comp.is_null() {
                return None;
            }
            let wt = crate::blade_natives::slot_frame(comp.instance, CName::hashed(name).0)?;
            let p = wt.position();
            let q = wt.orientation();
            (finite3(p) && q.iter().all(|v| v.is_finite())).then_some((p, q))
        };
        const TWIST_SLOTS: [&str; 2] = ["hybrid_twist_left", "hybrid_twist_right"];
        const FOREARM_SLOTS: [&str; 2] = ["hybrid_forearm_left", "hybrid_forearm_right"];
        const ARM_SLOTS: [&str; 2] = ["hybrid_arm_left", "hybrid_arm_right"];
        const ITEM_ARM_SLOTS: [&str; 2] = ["LeftArm", "RightArm"];
        const HAND_SLOTS: [&str; 2] = ["LeftHand", "RightHand"];

        let (fa_pos, fa_rot) = read_slot(&hs, FOREARM_SLOTS[free_side])
            .map(|(p, q)| (Some(p), Some(q)))
            .unwrap_or((None, None));
        let sh_pos = read_slot(&hs, ARM_SLOTS[free_side])
            .or_else(|| read_slot(&is, ITEM_ARM_SLOTS[free_side]))
            .map(|(p, _)| p);
        let (wrist_pos, hand_rot) = read_slot(&is, HAND_SLOTS[free_side])
            .unwrap_or((ctx.snap.hand_world_pos[free_side], ctx.snap.hand_world_rot[free_side]));

        let mut pose = read_slot(&hs, TWIST_SLOTS[free_side])
            .and_then(|(tp, tq)| bone_blade_pose(free_side, tp, tq, idx, wrist_pos, fa_pos.unwrap_or(wrist_pos)))
            .or_else(|| compute_blade_pose(free_side, fa_pos, fa_rot, wrist_pos, hand_rot, self.progress, sh_pos))?;

        let fully_open = self.open && self.progress >= 0.90 && idx == 7;
        self.motion_cooldown = (self.motion_cooldown - ctx.dt).max(0.0);
        if fully_open
            && shown
            && self.progress >= 0.999
            && !self.bones[free_side].motion_failed
            && !ctx.passive
            && !claimed_by_reload
        {
            let dyn_on = ctx.cfg.dynamic_blades.load(Ordering::Relaxed);
            let amp = (ctx.cfg.blade_amplitude.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
            let resp = (ctx.cfg.blade_response.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
            let mode = if !dyn_on || amp <= 0.0 {
                0
            } else if ctx.climbing || ctx.parrying || ctx.dive_active || crate::mechanics::blade::pierce::is_pierce_or_lodged(free_side) {
                2
            } else if ctx.touching_world {
                3
            } else {
                1
            };
            if let (Some(fa), Some(sh)) = (fa_pos, sh_pos) {
                self.step_motion(ctx.player, free_side, &mut pose, fa, sh, hand_rot, mode, amp, resp);
            }
        }

        // Exact `hybrid_visual.lua:1275-1296`: push live Hybrid blade target to PhysX & accept solved pose within 8cm / 10cm!
        if fully_open && ctx.cfg.physx_enabled.load(Ordering::Relaxed) {
            if cvr_rig::vrik::physhands::bp_blade::push_hybrid_target(
                free_side,
                pose.wrist,
                pose.blade3_pos,
                pose.blade3_rot,
            ) {
                if let Some((p, q)) = cvr_rig::vrik::physhands::bp_blade::read_external_pose(free_side, false) {
                    let solved_tip = v3_add(p, qrot(q, TIP_LOCAL[free_side]));
                    if len3(sub3(p, pose.blade3_pos)) < 0.08 && len3(sub3(solved_tip, pose.tip)) < 0.10 {
                        pose.blade3_pos = p;
                        pose.blade3_rot = q;
                        pose.base = v3_add(p, qrot(q, BASE_LOCAL[free_side]));
                        pose.tip = solved_tip;
                    }
                }
            }
        }

        if !fully_open {
            self.prev_tip_world = None;
            return None;
        }

        let prev_tip = self.prev_tip_world.replace(pose.tip).unwrap_or(pose.tip);
        let tip_vel = if ctx.dt > 1e-4 && ctx.dt <= 0.12 {
            v3_mul(sub3(pose.tip, prev_tip), 1.0 / ctx.dt)
        } else {
            [0.0; 3]
        };
        let speed = len3(tip_vel).max(len3(vel));
        let normal = norm3(qrot(pose.blade3_rot, [0.0, 1.0, 0.0]));
        let edge_dir = norm3(qrot(pose.blade3_rot, [0.0, 0.0, 1.0]));

        // Targeted Hybrid melee strike (suppressed while this arm is already piercing/lodged!).
        if !crate::mechanics::blade::pierce::is_pierce_or_lodged(free_side)
            && speed >= HYBRID_SWING_SPEED
            && (ctx.now - self.last_hit_at) >= HYBRID_HIT_COOLDOWN
        {
            if let Some((npc, hit_pos)) = probe_hybrid_npc_hit(ctx.player, pose.base, pose.tip, prev_tip) {
                let strong = speed >= HYBRID_STRONG_SPEED;
                if fire_hybrid_strike(
                    ctx.player,
                    &npc,
                    hit_pos,
                    pose.base,
                    pose.tip,
                    strong,
                    speed,
                    ctx.heat_f32,
                    self.element,
                    ctx.now,
                ) {
                    self.last_hit_at = ctx.now;
                    self.strike_count += 1;
                    play_haptic(if free_side == 0 { 1 } else { 2 }, if strong { 0.85 } else { 0.58 }, 32.0);
                    self.pending_hit = Some(HybridHitEvent {
                        npc,
                        side: free_side,
                        hit_pos,
                        tip_vel,
                        base: pose.base,
                        tip: pose.tip,
                        edge: edge_dir,
                        blood_amount: if strong { 0.28 } else { 0.18 },
                    });
                }
            }
        }

        Some((
            free_side,
            BladeGeom {
                base: pose.base,
                tip: pose.tip,
                prev_tip,
                normal,
                edge: edge_dir,
                vel: tip_vel,
                speed,
                is_hybrid: true,
                is_katana: false,
                is_knife: false,
                heat_exempt: self.element == MantisElement::Thermal,
            },
        ))
    }
}

pub fn hybrid_appearance_name(element: MantisElement, max_tac: bool, heat_stage: u32, bloody: bool) -> String {
    let base = element.prefix(max_tac);
    if heat_stage > 0 && element != MantisElement::Thermal {
        let s = heat_stage.clamp(1, 30);
        if bloody {
            format!("pco_heat_{base}_{s}_blood")
        } else {
            format!("pco_heat_{base}_{s}")
        }
    } else if bloody {
        format!("pco_blood_{base}")
    } else {
        base.to_string()
    }
}

fn read_chunk_mask(comp: &Handle) -> Option<u64> {
    if comp.is_null() {
        return None;
    }
    rt::field(comp, "chunkMask").map(|f| unsafe { *(f.ptr as *const u64) })
}

fn write_chunk_mask(comp: &Handle, mask: u64) -> bool {
    if comp.is_null() {
        return false;
    }
    if let Some(f) = rt::field(comp, "chunkMask") {
        // SAFETY: `entMeshComponent.chunkMask` is a `Uint64` property on a live component handle.
        unsafe { *(f.ptr as *mut u64) = mask };
        return unsafe { *(f.ptr as *const u64) } == mask;
    }
    false
}

/// Exact `hybrid_visual.lua:557-577`: writes `chunkMask` (and `meshAppearance` on load) and refreshes proxy.
fn apply_pose(comp: &Handle, mask: u64, look: Option<u64>, load: bool) -> bool {
    if comp.is_null() {
        return false;
    }
    let old_mask = read_chunk_mask(comp).unwrap_or(0);
    if !load && old_mask == mask && look.is_none() {
        return true;
    }
    if !write_chunk_mask(comp, mask) {
        return false;
    }
    let ok = if load {
        if let Some(app) = look {
            crate::engine_objects::component_change_appearance(comp, app, false)
        } else {
            crate::engine_objects::component_refresh_appearance(comp)
        }
    } else {
        if let Some(app) = look {
            if let Some(f) = rt::field(comp, "meshAppearance") {
                unsafe { *(f.ptr as *mut u64) = app };
            }
        }
        crate::engine_objects::component_refresh_appearance(comp)
    };
    if !ok && mask != 0 {
        let _ = write_chunk_mask(comp, old_mask);
    }
    ok
}

fn set_arm_mask(comp: &Handle, mask: u64, expected: Option<u64>) -> bool {
    if comp.is_null() {
        return false;
    }
    let Some(old) = read_chunk_mask(comp) else {
        return false;
    };
    if expected.is_some_and(|exp| old != exp) {
        return false;
    }
    if old == mask {
        return true;
    }
    let restoring = expected == Some(0) || (expected.is_none() && mask == 0);
    let ready = r::b(comp, "IsEnabled", &[]) && !crate::engine_objects::component_reload_pending(comp);
    if !ready && !restoring {
        return false;
    }
    if !write_chunk_mask(comp, mask) {
        return false;
    }
    if !ready {
        return restoring;
    }
    if crate::engine_objects::component_refresh_appearance(comp) || restoring {
        true
    } else {
        let _ = write_chunk_mask(comp, old);
        false
    }
}

fn closed_arm_layers(player: &Handle, side: usize) -> Vec<(Handle, u64, u64)> {
    let hashes = if side == 0 { STOWED_MESHES_LEFT } else { STOWED_MESHES_RIGHT };
    let mut out = Vec::new();
    for mesh in crate::engine_objects::entity_components_of(player, CName::hashed("entSkinnedMeshComponent")) {
        let Some(res) = crate::engine_objects::component_resource(&mesh) else {
            continue;
        };
        if !hashes.contains(&res) || !r::b(&mesh, "IsEnabled", &[]) {
            continue;
        }
        let Some(mask) = read_chunk_mask(&mesh) else {
            continue;
        };
        if mask == 0 {
            continue;
        }
        let app = rt::field(&mesh, "meshAppearance")
            .map(|f| unsafe { *(f.ptr as *const u64) })
            .unwrap_or(CName::hashed("default").0);
        out.push((mesh, mask, app));
    }
    out
}

pub fn installed_arms_mantis_id(player: &Handle) -> Option<r::Id16> {
    let eq = rt::static_call("EquipmentSystem", "GetData", &[A::H(player)])
        .map(|o| Val::of(&o).handle())
        .unwrap_or_else(Handle::null);
    if eq.is_null() {
        return None;
    }
    let area = r::ev("gamedataEquipmentArea", "ArmsCW");
    let id = rt::call_typed(&eq, "GetActiveItem", &["gamedataEquipmentArea"], &[A::N(area)])
        .map(|o| r::Id16::of(&Val::of(&o)))
        .unwrap_or_default();
    if !rt::static_call("ItemID", "IsValid", &[id.a()]).is_some_and(|o| Val::of(&o).bool()) {
        return None;
    }
    let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
    let is_mantis = rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)])
        .is_some_and(|o| Val::of(&o).bool());
    is_mantis.then_some(id)
}

fn detect_installed_element_and_maxtac(player: &Handle, id: &r::Id16) -> (MantisElement, bool) {
    let rec_name = crate::mechanics::belt::record_name(id.tdbid()).unwrap_or_default();
    let max_tac = rec_name.contains("MaxTac");
    // Exact `hybrid_combat.reds:233-267`: prefer real item stats over record DamageType/name.
    let ts = crate::mechanics::game_system("GetTransactionSystem");
    if !ts.is_null() {
        let item_data = rt::obj(&ts, "GetItemData", &[A::H(player), id.a()]);
        if !item_data.is_null() {
            let stat = |name: &str| {
                let st = r::ev("gamedataStatType", name);
                rt::call(&item_data, "GetStatValueByType", &[A::N(st)])
                    .and_then(|o| Val::of(&o).num())
                    .unwrap_or(0.0) as f32
            };
            let therm = stat("ThermalDamage");
            let elec = stat("ElectricDamage");
            let chem = stat("ChemicalDamage");
            if therm >= elec && therm >= chem && therm > 0.5 {
                return (MantisElement::Thermal, max_tac);
            }
            if elec >= therm && elec >= chem && elec > 0.5 {
                return (MantisElement::Electric, max_tac);
            }
            if chem >= therm && chem >= elec && chem > 0.5 {
                return (MantisElement::Chemical, max_tac);
            }
        }
    }
    let elem = if rec_name.contains("Thermal") {
        MantisElement::Thermal
    } else if rec_name.contains("Electric") {
        MantisElement::Electric
    } else if rec_name.contains("Chemical") || rec_name.contains("Toxic") {
        MantisElement::Chemical
    } else {
        MantisElement::Physical
    };
    (elem, max_tac)
}

/// Exact `hybrid_combat.reds:270-304`: pick installed ArmsCW `Attack_Melee_Record`.
pub fn pick_arms_attack_record(player: &Handle, strong: bool) -> Handle {
    if let Some(id) = installed_arms_mantis_id(player) {
        let tid = id.tdbid();
        let item_rec = rt::static_obj("TweakDBInterface", "GetWeaponItemRecord", &[A::Name(tid)]);
        if !item_rec.is_null() {
            let count = rt::call(&item_rec, "GetAttacksCount", &[])
                .and_then(|o| Val::of(&o).num())
                .unwrap_or(0.0) as i32;
            let want = CName::hashed(if strong { "MeleeStrongAttack0" } else { "MeleeComboAttack0" }).0;
            let mut fallback = Handle::null();
            for i in 0..count.min(32) {
                let atk = rt::obj(&item_rec, "GetAttacksItem", &[A::N(f64::from(i))]);
                if atk.is_null() || !r::is_a(&atk, "gamedataAttack_Melee_Record") {
                    continue;
                }
                if fallback.is_null() {
                    fallback = atk.clone();
                }
                let aname = rt::call(&atk, "AttackName", &[])
                    .map(|o| unsafe { *(o.as_ptr() as *const u64) })
                    .unwrap_or(0);
                if aname == want {
                    return atk;
                }
            }
            if !fallback.is_null() {
                return fallback;
            }
        }
    }
    let fallback_name = if strong {
        "Attacks.MantisBladesStrongAttack"
    } else {
        "Attacks.MantisBladesComboAttack1"
    };
    let tid = red4ext_abi::tweakdbid::from_name(fallback_name);
    rt::static_obj("TweakDBInterface", "GetAttackRecord", &[A::Name(tid)])
}

/// Exact `hybrid_combat.reds:99-116`: progressive 8%..35% Burning ignition on hostile non-dead NPCs (`heat >= 0.38`).
pub fn try_heat_ignite(player: &Handle, enemy: &Handle, heat: f32) -> bool {
    if player.is_null() || enemy.is_null() || heat < 0.38 || r::b(enemy, "IsDead", &[]) {
        return false;
    }
    let hostile = r::ev("EAIAttitude", "AIA_Hostile");
    let is_hostile = rt::static_call("GameObject", "GetAttitudeTowards", &[A::H(enemy), A::H(player)])
        .and_then(|o| Val::of(&o).num())
        .is_some_and(|att| (att - hostile).abs() < 0.5);
    if !is_hostile {
        return false;
    }
    let burn_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Burning");
    let already = rt::static_call("StatusEffectSystem", "ObjectHasStatusEffect", &[A::H(enemy), A::Name(burn_id)])
        .is_some_and(|o| Val::of(&o).bool());
    if already {
        return false;
    }
    let chance = 0.08 + ((heat - 0.38) / 0.62).clamp(0.0, 1.0) * 0.27;
    // Fast deterministic-entropy xorshift from monotonic clock nanoseconds.
    let t = unsafe { cvr_rig::vrik::gestures::now_ms() } ^ (enemy.instance as u64);
    let roll = ((t.wrapping_mul(6364136223846793005).wrapping_add(1) >> 40) as f32) / (1u32 << 24) as f32;
    if roll >= chance {
        return false;
    }
    let pid = crate::mechanics::melee::entity_id(player);
    super::apply_status_effect_with_instigator(enemy, burn_id, pid);
    true
}

fn probe_hybrid_npc_hit(player: &Handle, base: [f32; 3], tip: [f32; 3], prev_tip: [f32; 3]) -> Option<(Handle, [f32; 3])> {
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return None;
    }
    let player_eid = crate::mechanics::melee::entity_id(player);
    for (a, b) in [(prev_tip, tip), (base, tip)] {
        if len3(sub3(b, a)) < 0.015 {
            continue;
        }
        let mut trace = super::TraceHit::default();
        if super::raycast_preset(&sq, a, b, "Melee", false, &mut trace) {
            if !trace.entity.is_null()
                && r::is_a(&trace.entity, "NPCPuppet")
                && crate::mechanics::melee::entity_id(&trace.entity) != player_eid
                && !r::b(&trace.entity, "IsDead", &[])
            {
                return Some((trace.entity, trace.pos));
            }
        }
    }
    None
}

/// Exact `hybrid_combat.reds:307-440` ArmsCW Hybrid strike with real stats, speed scaling, and friction heat.
#[allow(clippy::too_many_arguments)]
fn fire_hybrid_strike(
    player: &Handle,
    target: &Handle,
    hit_pos: [f32; 3],
    start_pos: [f32; 3],
    end_pos: [f32; 3],
    strong: bool,
    speed: f32,
    friction_heat: f32,
    element: MantisElement,
    now: f64,
) -> bool {
    let Some(id) = installed_arms_mantis_id(player) else {
        return false;
    };
    let rec = pick_arms_attack_record(player, strong);
    if rec.is_null() {
        return false;
    }
    let Some(ctx) = r::new_struct("AttackInitContext") else {
        return false;
    };
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &rec);
    r::set_h(&cv, "instigator", player);
    r::set_h(&cv, "source", player);
    let attack = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&attack, "Attack_GameEffect") {
        return false;
    }
    let tid = crate::mechanics::melee::entity_id(target);
    register_hybrid_attack(attack.instance as usize, tid, now);

    // Exact speed scaling & real installed ArmsCW item damage calculation (`hybrid_combat.reds:339-407`).
    let mut speed_scale = (0.78 + (speed - 1.35) * 0.14).clamp(0.80, 1.45);
    if strong {
        speed_scale = speed_scale.max(1.25);
    }
    let (mut phys, mut therm, mut elec, mut chem) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let ts = crate::mechanics::game_system("GetTransactionSystem");
    let stats = crate::mechanics::game_system("GetStatsSystem");
    if !ts.is_null() {
        let item_data = rt::obj(&ts, "GetItemData", &[A::H(player), id.a()]);
        if !item_data.is_null() {
            let get_st = |name: &str| {
                let st = r::ev("gamedataStatType", name);
                rt::call(&item_data, "GetStatValueByType", &[A::N(st)])
                    .and_then(|o| Val::of(&o).num())
                    .unwrap_or(0.0) as f32
            };
            phys = get_st("PhysicalDamage");
            therm = get_st("ThermalDamage");
            elec = get_st("ElectricDamage");
            chem = get_st("ChemicalDamage");
            if phys + therm + elec + chem <= 1.0 {
                let mut eff = get_st("EffectiveDamagePerHit");
                if eff <= 1.0 && !stats.is_null() {
                    if let Some(soid) = rt::call(&item_data, "GetStatsObjectID", &[]) {
                        let st = r::ev("gamedataStatType", "EffectiveDamagePerHit");
                        eff = rt::call(&stats, "GetStatValue", &[A::P(soid.as_ptr().cast()), A::N(st)])
                            .and_then(|o| Val::of(&o).num())
                            .unwrap_or(0.0) as f32;
                    }
                }
                if eff > 1.0 {
                    match element {
                        MantisElement::Thermal => {
                            therm = eff * 0.45;
                            phys = eff * 0.55;
                        }
                        MantisElement::Electric => {
                            elec = eff * 0.45;
                            phys = eff * 0.55;
                        }
                        MantisElement::Chemical => {
                            chem = eff * 0.45;
                            phys = eff * 0.55;
                        }
                        MantisElement::Physical => phys = eff,
                    }
                }
            }
        }
    }
    if phys + therm + elec + chem <= 1.0 {
        let pid = crate::mechanics::melee::entity_id(player);
        let level = if !stats.is_null() {
            let sid = [pid, 0u64];
            let st = r::ev("gamedataStatType", "PowerLevel");
            rt::call(&stats, "GetStatValue", &[A::P(sid.as_ptr().cast()), A::N(st)])
                .and_then(|o| Val::of(&o).num())
                .unwrap_or(10.0) as f32
        } else {
            10.0
        };
        phys = 75.0 + level.max(1.0) * 4.5;
    }

    // Apply friction heat bonus + Burning ignition (`hybrid_combat.reds:391-398`).
    if friction_heat > 0.32 {
        let hostile = r::ev("EAIAttitude", "AIA_Hostile");
        let is_hostile = rt::static_call("GameObject", "GetAttitudeTowards", &[A::H(target), A::H(player)])
            .and_then(|o| Val::of(&o).num())
            .is_some_and(|att| (att - hostile).abs() < 0.5);
        if is_hostile {
            let total = (phys + therm + elec + chem) * speed_scale;
            let bonus = (total * 0.10).min(12.0) * ((friction_heat - 0.32) / 0.68).clamp(0.0, 1.0);
            if bonus >= 0.05 {
                therm += bonus / speed_scale;
                try_heat_ignite(player, target, friction_heat);
            }
        }
    }

    let add_mode = r::ev("gameStatModifierType", "Additive");
    for (stat_name, val) in [
        ("PhysicalDamage", phys * speed_scale),
        ("ThermalDamage", therm * speed_scale),
        ("ElectricDamage", elec * speed_scale),
        ("ChemicalDamage", chem * speed_scale),
    ] {
        if val > 0.0 {
            let st = r::ev("gamedataStatType", stat_name);
            if st >= 0.0 {
                let sm = rt::static_obj("RPGManager", "CreateStatModifier", &[A::N(st), A::N(add_mode), A::N(f64::from(val))]);
                if !sm.is_null() {
                    rt::call(&attack, "AddStatModifier", &[A::H(&sm)]);
                }
            }
        }
    }

    let stat_mods_owned = super::get_attack_stat_mod_list(&attack);

    let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
    if effect.is_null() {
        return false;
    }
    let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else {
        return false;
    };
    let delta = sub3(end_pos, start_pos);
    let dist = len3(delta);
    let dir = if dist > 0.005 { norm3(delta) } else { [0.0, 1.0, 0.0] };
    let sweep_start = v3_add(hit_pos, v3_mul(dir, -0.18));
    let defs = super::effect_shared_defs();
    if defs.is_null() {
        return false;
    }
    let sptr = shared.as_ptr().cast();
    super::ed_set_variant(sptr, &defs, "attack", &attack);
    if let Some(ref arr) = stat_mods_owned {
        if let (Ok(fid), Some(var)) = (
            crate::mechanics::boards::field(&defs, "attackStatModList"),
            r::variant_of(arr),
        ) {
            rt::static_call("EffectData", "SetVariant", &[A::P(sptr), A::P(fid), A::P(var.as_ptr().cast())]);
        }
    }
    super::ed_set_vec4(sptr, &defs, "box", [0.32, 0.32, 0.32, 0.0]);
    super::ed_set_f32(sptr, &defs, "duration", 0.06);
    super::ed_set_vec4(sptr, &defs, "position", [sweep_start[0], sweep_start[1], sweep_start[2], 1.0]);
    super::ed_set_quat_from_dir(sptr, &defs, "rotation", dir);
    super::ed_set_vec4(sptr, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
    super::ed_set_f32(sptr, &defs, "range", (dist + 0.36).clamp(0.42, 0.95));
    if let Ok(fid) = crate::mechanics::boards::field(&defs, "attackNumber") {
        rt::static_call("EffectData", "SetInt", &[A::P(sptr), A::P(fid), A::N(0.0)]);
    }
    if let Some(slot_cname) = rt::call(&rec, "ImpactFxSlot", &[]).map(|o| unsafe { *(o.as_ptr() as *const u64) }) {
        if let Ok(fid) = crate::mechanics::boards::field(&defs, "impactOrientationSlot") {
            rt::static_call("EffectData", "SetName", &[A::P(sptr), A::P(fid), A::Name(slot_cname)]);
        }
    }
    super::ed_set_bool(sptr, &defs, "meleeCleave", false);
    super::ed_set_bool(sptr, &defs, "ignoreMountedVehicleCollision", true);
    super::ed_set_bool(sptr, &defs, "playerOwnedWeapon", true);
    r::b(&attack, "StartAttack", &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_appearance_naming_matches_archive() {
        assert_eq!(hybrid_appearance_name(MantisElement::Physical, false, 0, false), "default");
        assert_eq!(hybrid_appearance_name(MantisElement::Physical, false, 0, true), "pco_blood_default");
        assert_eq!(hybrid_appearance_name(MantisElement::Electric, false, 15, false), "pco_heat_electric_15");
        assert_eq!(hybrid_appearance_name(MantisElement::Physical, true, 30, true), "pco_heat_max_tac_30_blood");
        assert_eq!(hybrid_appearance_name(MantisElement::Thermal, false, 20, false), "thermal");
        assert_eq!(hybrid_appearance_name(MantisElement::Thermal, false, 20, true), "pco_blood_thermal");
    }

    #[test]
    fn hybrid_edge_mask_bitmath_matches_lua() {
        // Pose 0 unstained removes bit 2 (4); stained keeps all 3 bits (7).
        assert_eq!(hybrid_edge_mask(0, MantisElement::Physical, 0, false), 3);
        assert_eq!(hybrid_edge_mask(0, MantisElement::Physical, 0, true), 7);
        // Pose 7 base = 14_680_064 = 7 << 21. Unstained clears bit 23 (4 << 21 = 8_388_608) -> 6_291_456.
        assert_eq!(hybrid_edge_mask(7, MantisElement::Physical, 0, false), 6_291_456);
        assert_eq!(hybrid_edge_mask(7, MantisElement::Physical, 0, true), 14_680_064);
        // Stage 1 replaces bit 21 with bit 24; stage 30 replaces bit 21 with bit 53.
        assert_eq!(
            hybrid_edge_mask(7, MantisElement::Physical, 1, false),
            6_291_456 - (1u64 << 21) + (1u64 << 24)
        );
        assert_eq!(
            hybrid_edge_mask(7, MantisElement::Electric, 30, true),
            14_680_064 - (1u64 << 21) + (1u64 << 53)
        );
        // Thermal blades never substitute heat bits.
        assert_eq!(hybrid_edge_mask(7, MantisElement::Thermal, 20, false), 6_291_456);
    }

    #[test]
    fn hybrid_chunk_masks_monotonically_increase() {
        for i in 1..8 {
            assert!(HYBRID_MECH_MASKS[i] > HYBRID_MECH_MASKS[i - 1]);
            assert!(HYBRID_EDGE_MASKS[i] > HYBRID_EDGE_MASKS[i - 1]);
            assert!(HYBRID_SKIN_MASKS[i] > HYBRID_SKIN_MASKS[i - 1]);
        }
    }

    #[test]
    fn hybrid_attack_claims_intended_target_once() {
        clear_hybrid_attacks();
        register_hybrid_attack(0xCAFE_1234, 42, 10.0);
        assert_eq!(claim_hybrid_hit(0xDEAD_BEEF, 42), None);
        assert_eq!(claim_hybrid_hit(0xCAFE_1234, 99), Some(false));
        assert_eq!(claim_hybrid_hit(0xCAFE_1234, 0), Some(false));
        assert_eq!(claim_hybrid_hit(0xCAFE_1234, 42), Some(true));
        assert_eq!(claim_hybrid_hit(0xCAFE_1234, 42), Some(false));
        clear_hybrid_attacks();
    }
}
