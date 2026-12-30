//! Blade Protocol VR 1-to-1 Traversal Driver (`init.lua:1021-1760` + `air_dive.lua` + `backflip_camera.lua`).
//!
//! Thin Red4ext/raycast/FX/AirDive driver over `cvr_rig::vrik::climb_traversal`:
//! - 3-tier `climb_ray` (`Static` -> `Bullet logic` staticOnly -> `Interaction` staticOnly)
//! - `climb_impact` + `refine_wall_hold` (prefers other hand's wall face, corner recentering, rejects edges < 13 cm, supports ceilings)
//! - `slide_surface`, `climb_grounded`, `native_climbing` handoff, `ledge_landing` (native `GetCurrentClimbInfo` + 3x6 ray scan)
//! - 7-ray `probe_climb_foot` -> `climb_traversal::submit_foot_probes` for live wall-climb/wall-run/backflip Leg IK
//! - Native stereo-locked 360-degree Backflip camera (`set_backflip_camera(2π u²(3-2u), fx, fy)`)
//! - Single-target `AirDive` driven through `climb_traversal::{begin_air_dive, keep_air_dive_alive, cancel_air_dive}`
//! - `OnAction` (`Dodge*`, `Jump`, `MoveX`, `MoveY`), `LocomotionAirEvents.OnUpdate`, `FallEvents.OnEnter`, `LocomotionAirDecisions.To*Land`.

use super::{
    cross3, dot3, len3, norm3, play_haptic, play_sound, qrot, raycast_group, raycast_static,
    spawn_fx_oriented, sub3, v3_add, v3_mul, BladeGeom, Config, HandWorldSnapshot, TraceHit,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::Call;
use cvr_rig::vrik::climb_traversal::{
    self as ct, Action, ApproachPhase, ClimbStepInput, HandInput, Loss, MountEvent, Surface, Vec3,
};
use cvr_rig::vrik::cyberware_natives::read_cyberware_frame_data;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const GRIP_PRESS: f32 = 0.62;
const GRIP_RELEASE: f32 = 0.42;
const SLIDE_TRIG_PRESS: f32 = 0.57;
const SLIDE_TRIG_RELEASE: f32 = 0.40;
const WALL_MARK_CAP: usize = 72;

// Exact `air_dive.lua` constants
const DIVE_MIN_DROP: f32 = 1.10;
const DIVE_MIN_SUPPORT_DROP: f32 = 1.00;
const DIVE_MAX_DROP: f32 = 18.0;
const DIVE_MIN_HORIZ: f32 = 0.25;
const DIVE_MAX_HORIZ: f32 = 11.5;
const DIVE_SHALLOW_REACH: f32 = 3.5;
const DIVE_SCAN_RANGE: f32 = 13.0;
const DIVE_MIN_AIM_DOT: f32 = 0.68;
const DIVE_LOCK_HOLD: f64 = 0.30;
const DIVE_LAND_GAP: f32 = 0.85;
const DIVE_ARRIVE_HORIZ: f32 = 1.25;
const DIVE_ARRIVE_VERT: f32 = 1.15;
const DIVE_GRIP_POINT_DOT: f32 = 0.60;
const DIVE_GESTURE_SPEED: f32 = 1.25;
const DIVE_GESTURE_TRAVEL: f32 = 0.10;
const DIVE_GESTURE_WINDOW: f64 = 0.24;
const DIVE_PRESS_WINDOW: f64 = 0.14;
const DIVE_TIMEOUT: f64 = 0.90;
const DIVE_COOLDOWN: f64 = 0.85;
const DIVE_POST_FALL_GRACE: f64 = 0.55;

// Exact `air_dive.lua:24-40` Ground Dash / Charged Leap constants
const LEAP_FREE_DISTANCE: f32 = 1.60;
const LEAP_FREE_FALLBACKS: [f32; 3] = [1.60, 1.25, 0.90];
const LEAP_CHARGE_HOLD: f64 = 0.28;
const LEAP_GRIP_CHARGE_HOLD: f64 = 0.24;
const LEAP_SEARCH_TIME: f64 = 1.20;
const LEAP_STAGGER_WINDOW: f64 = 0.25;
const LEAP_THRUST_TRAVEL: f32 = 0.072;
const LEAP_THRUST_WINDOW: f64 = 0.24;
const LEAP_THRUST_CONE: f32 = 0.35;
const LEAP_FOLD_HOLD: f32 = 0.22;
const LEAP_PRE_WINDOW: f64 = 0.095;
const LEAP_CONTACT_GRACE: f64 = 0.28;
const LEAP_TRIG_PRESS: f32 = 0.55;
const LEAP_TRIG_RELEASE: f32 = 0.35;

// Exact `init.lua:8836-8870` FX & Sound paths
const FX_IMPACT_SPARKS: &str = "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect";
const FX_SLIDE_SPARKS: &str = "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect";
const FX_ELEM_THERMAL: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_thermal_trail.effect";
const FX_ELEM_ELECTRIC: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_electric_trail.effect";
const FX_ELEM_CHEMICAL: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_chemical_trail.effect";
const FX_MARK_CONCRETE_IMP: &str = "base\\fx\\weapons\\impacts\\concrete\\imp_concrete_decal.effect";
const FX_MARK_CONCRETE_SLIDE: &str = "base\\fx\\weapons\\impacts\\concrete\\melee\\imp_concrete_decal_katana.effect";
const FX_MARK_METAL_IMP: &str = "base\\fx\\weapons\\impacts\\metal\\large_cal\\imp_metal_decal_lc.effect";
const FX_MARK_METAL_SLIDE: &str = "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_decal_chainsword.effect";

const CLIMB_SOUNDS: [&str; 3] = [
    "w_cyb_mantis_scrape_fast",
    "w_cyb_mantis_scrape_medium",
    "w_cyb_mantis_mechanical_back",
];

/// Shared lock-free flags read by `LocomotionAirEvents`, `FallEvents`, `LocomotionAirDecisions`, and `vr_healing.rs`.
static NO_FALL_FX: AtomicBool = AtomicBool::new(false);
static WALL_AIR_RESET: AtomicBool = AtomicBool::new(false);
static LEFT_CLIMBING: AtomicBool = AtomicBool::new(false);
static RIGHT_CLIMBING: AtomicBool = AtomicBool::new(false);
static TRAVERSAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Dive-strike attack deduplication map (`attack_ptr -> (target_eid, hit_consumed, created_at)`).
static DIVE_ATTACKS: Mutex<Option<HashMap<usize, (u64, bool, f64)>>> = Mutex::new(None);

/// Input state captured from `PlayerPuppet.OnAction` (`Dodge*`, `Jump`, `MoveX`, `MoveY`).
#[derive(Default)]
struct ActionInput {
    dodge_until: f64,
    jump_pending: Option<f64>,
    jump_last: f64,
    move_x: (f32, f64),
    move_y: (f32, f64),
}

static ACTION_INPUT: Mutex<ActionInput> = Mutex::new(ActionInput {
    dodge_until: -10.0,
    jump_pending: None,
    jump_last: -10.0,
    move_x: (0.0, -10.0),
    move_y: (0.0, -10.0),
});

#[inline]
pub fn left_climbing() -> bool {
    LEFT_CLIMBING.load(Ordering::Acquire)
}

#[inline]
pub fn right_climbing() -> bool {
    RIGHT_CLIMBING.load(Ordering::Acquire)
}

#[inline]
pub fn is_active() -> bool {
    TRAVERSAL_ACTIVE.load(Ordering::Acquire)
}

pub fn is_dodge_active(now: f64) -> bool {
    ACTION_INPUT
        .lock()
        .map_or(false, |a| now < a.dodge_until)
}

pub fn consume_dive_attack(attack_ptr: usize, target_eid: u64) -> Option<bool> {
    let mut g = DIVE_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.as_mut()?;
    let entry = map.get_mut(&attack_ptr)?;
    if entry.1 || (entry.0 != 0 && entry.0 != target_eid) {
        return Some(false);
    }
    entry.1 = true;
    Some(true)
}

fn register_dive_attack(attack_ptr: usize, target_eid: u64, now: f64) {
    let mut g = DIVE_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.retain(|_, &mut (_, _, t)| now - t < 1.5);
    map.insert(attack_ptr, (target_eid, false, now));
}

pub fn clear_dive_attacks() {
    if let Ok(mut g) = DIVE_ATTACKS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

/// Cubic Hermite 360-degree backflip pitch curve (`2π * u² * (3 - 2u)` from `backflip_camera.lua:115`).
#[inline]
pub fn backflip_hermite_rad(u: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    TAU * t * t * (3.0 - 2.0 * t)
}

/// Maps `climb_slide_speed` (25..100, default 55) to wall-slide terminal speed (`2.5..10.0 m/s`, exact `init.lua:1627`).
#[inline]
pub fn slide_speed_mps(setting: i32) -> f32 {
    ((setting as f32) * 0.1).clamp(2.5, 10.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClimbMode {
    None,
    Cling,
    Slide,
    WallRun,
    Mantle,
    Backflip,
    AirDive,
    GroundDash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BladeElement {
    Physical,
    Thermal,
    Electric,
    Chemical,
}

#[derive(Clone, Copy, Default)]
struct PriorHand {
    wrist: [f32; 3],
    wrist_valid: bool,
    rotation: [f32; 4],
    tip: [f32; 3],
    tip_valid: bool,
    grabbed: bool,
    slide_requested: bool,
    intent: f32,
}

#[derive(Clone, Copy)]
struct PriorHold {
    point: [f32; 3],
    normal: [f32; 3],
    speed: f32,
    is_metal: bool,
    scrape_vel: Option<[f32; 3]>,
    scrape_timer: f32,
    sound_timer: f32,
    mark_station: [f32; 3],
}

struct WallSparkSlot {
    fx: Handle,
    remaining: f32,
}

#[derive(Clone, Copy, Default)]
struct BackflipSpin {
    active: bool,
    elapsed: f32,
    duration: f32,
    fx: f32,
    fy: f32,
    /// Only set when triggered synthetically via `bp backflip` dev_cmd (real wall backflip uses `climb_traversal::step_cct`).
    manual_vel: Option<[f32; 3]>,
}

#[derive(Clone, Copy)]
struct PlungeSample {
    at: f64,
    key: u64,
    hand_rel: [f32; 3],
    tip_rel: [f32; 3],
    start: Option<f64>,
    travel: f32,
    down: f32,
}

struct LockedTarget {
    actor: WeakHandle,
    key: u64,
    seen_at: f64,
    chest: [f32; 3],
    drop: f32,
}

struct ActiveDive {
    actor: WeakHandle,
    key: u64,
    started_at: f64,
    last_chest: [f32; 3],
    deployed_mask: [bool; 2],
    side: usize,
    native_weapon: bool,
    ground: bool,
    free: bool,
    origin: [f32; 3],
    distance: f32,
    last_support: f64,
}

#[derive(Clone, Copy)]
struct PreHandSample {
    at: f64,
    body: [f32; 3],
    hands: [Option<[f32; 3]>; 2],
}

#[derive(Default)]
struct HandImpulseTrack {
    samples: VecDeque<(f64, [f32; 3])>,
    raw_max: f32,
    best: f32,
    until_time: Option<f64>,
}

impl HandImpulseTrack {
    fn advance(&mut self, hand: [f32; 3], aim: [f32; 3], at: f64) -> Option<f64> {
        if let Some(&(last_at, _)) = self.samples.back() {
            if (at - last_at).abs() < 1e-9 {
                self.samples.pop_back();
            }
        }
        let last = self.samples.back().copied();
        if let Some((last_at, last_hand)) = last {
            let dt = at - last_at;
            if dt < 0.0 || dt > 0.125 || len3(sub3(hand, last_hand)) >= (dt as f32 * 11.0).min(0.36) {
                self.samples.clear();
                self.until_time = None;
            }
        }
        while self.samples.len() >= 36
            || self.samples.front().is_some_and(|&(t, _)| at - t > LEAP_THRUST_WINDOW)
        {
            self.samples.pop_front();
        }
        let mut best = 0.0f32;
        for &(_, p) in &self.samples {
            let motion = sub3(hand, p);
            let dist = len3(motion);
            let fwd = dot3(motion, aim);
            self.raw_max = self.raw_max.max(dist);
            if fwd >= LEAP_THRUST_CONE * dist {
                best = best.max(fwd);
            }
        }
        self.best = self.best.max(best);
        if let Some((_, last_hand)) = self.samples.back().copied() {
            if best >= LEAP_THRUST_TRAVEL && dot3(sub3(hand, last_hand), aim) >= -0.004 {
                self.until_time = Some(at + 0.18);
            }
        }
        self.samples.push_back((at, hand));
        self.until_time
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeapButton {
    Trigger,
    Grip,
}

#[derive(Clone, Copy)]
struct LeapOnset {
    at: f64,
    side: usize,
    button: LeapButton,
}

struct LeapSeekOrCharge {
    side: usize,
    start: f64,
    at: f64,
    next_scan: f64,
    paired: bool,
    solo: bool,
    button: LeapButton,
    armed: bool,
    using_raw: bool,
    first: HandImpulseTrack,
    other: HandImpulseTrack,
    forward_until: Option<f64>,
    second_until: Option<f64>,
    actor: Option<(WeakHandle, u64)>,
}

impl LeapSeekOrCharge {
    fn record_impulse(&mut self, hand: [f32; 3], second: Option<[f32; 3]>, aim: [f32; 3], at: f64) {
        self.forward_until = self.first.advance(hand, aim, at);
        if self.paired {
            if let Some(s) = second {
                self.second_until = self.other.advance(s, aim, at);
            }
        }
        self.at = at;
    }

    fn pushed(&self, now: f64) -> bool {
        self.forward_until.is_some_and(|t| t >= now)
            && (!self.paired || self.second_until.is_some_and(|t| t >= now))
    }
}

#[derive(Default)]
struct AirDiveState {
    support_z: Option<f32>,
    airborne: bool,
    grounded: bool,
    was_grounded: bool,
    position: [f32; 3],
    scan_at: f64,
    cooldown_until: f64,
    no_fall_until: f64,
    contacts_until: f64,
    locked: Option<LockedTarget>,
    active: Option<ActiveDive>,
    gesture: [Option<PlungeSample>; 2],
    early_grip: [Option<f64>; 2],
    grip_ready: [bool; 2],
    grip_down: [bool; 2],
    grip_free: [bool; 2],
    grip_pressed: [bool; 2],
    grip_owned: [bool; 2],
    trigger_ready: [bool; 2],
    trigger_down: [bool; 2],
    trigger_edge: [bool; 2],
    trigger_owned: [bool; 2],
    deferred_fold: [Option<f32>; 2],
    pre_hands: VecDeque<PreHandSample>,
    onset: Option<LeapOnset>,
    seek: Option<LeapSeekOrCharge>,
}

/// Summary returned each tick from `TraversalState::tick` for `effects.rs` & `deploy.rs`.
#[derive(Clone, Copy, Default)]
pub struct TraversalTickOut {
    pub slide_heat: [f32; 2],
    pub dive_blood: [f32; 2],
}

struct ClimbSurfaceHit {
    point: [f32; 3],
    normal: [f32; 3],
    is_metal: bool,
}

pub struct TraversalState {
    pub mode: ClimbMode,
    prior_origin: Option<[f32; 3]>,
    prior_stamp: Option<u32>,
    prior_stale: f32,
    prior_hands: [PriorHand; 2],
    prior_holds: [Option<PriorHold>; 2],
    prior_body_vel: [f32; 3],
    prior_wall_speed: f32,
    prior_run_weight: f32,
    prior_mounting: bool,
    foot_clock: f32,
    ledge_clock: f32,
    ledge_intent: f32,
    release_time: f32,
    no_fall_grace: f32,
    jump_btn_prev: bool,
    prev_track_pos: [Option<[f32; 3]>; 2],
    sparks: [Option<WallSparkSlot>; 2],
    marks: VecDeque<Handle>,
    backflip: BackflipSpin,
    dive: AirDiveState,
    cached_weapon_eid: u64,
    cached_element: BladeElement,
    pub climb_count: u32,
    pub backflip_count: u32,
    pub dive_count: u32,
}

impl Default for TraversalState {
    fn default() -> Self {
        Self {
            mode: ClimbMode::None,
            prior_origin: None,
            prior_stamp: None,
            prior_stale: 0.0,
            prior_hands: [PriorHand::default(); 2],
            prior_holds: [None, None],
            prior_body_vel: [0.0; 3],
            prior_wall_speed: 0.0,
            prior_run_weight: 0.0,
            prior_mounting: false,
            foot_clock: 0.0,
            ledge_clock: 0.0,
            ledge_intent: 0.0,
            release_time: 0.0,
            no_fall_grace: 0.0,
            jump_btn_prev: false,
            prev_track_pos: [None, None],
            sparks: [None, None],
            marks: VecDeque::with_capacity(WALL_MARK_CAP),
            backflip: BackflipSpin::default(),
            dive: AirDiveState::default(),
            cached_weapon_eid: 0,
            cached_element: BladeElement::Physical,
            climb_count: 0,
            backflip_count: 0,
            dive_count: 0,
        }
    }
}

/// Nothing stands in the way of a dash on the ground, and the ground goes on.
pub fn ground_is_clear(from: [f32; 3], way: [f32; 3], far: f32) -> bool {
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    TraversalState::dash_path_clear(&sq, from, way, far, false)
}

impl TraversalState {
    pub fn reset(&mut self) {
        self.stop_climb_internal();
        self.clear_all_marks();
        ct::reset_all();
        cvr_rig::vrik::roomscale_move::clear_blade_traversal();
        cvr_rig::vrik::patch_camera::set_backflip_camera(0.0, 0.0, 1.0);
        NO_FALL_FX.store(false, Ordering::Release);
        WALL_AIR_RESET.store(false, Ordering::Release);
        LEFT_CLIMBING.store(false, Ordering::Release);
        RIGHT_CLIMBING.store(false, Ordering::Release);
        TRAVERSAL_ACTIVE.store(false, Ordering::Release);
        clear_dive_attacks();
        if let Ok(mut a) = ACTION_INPUT.lock() {
            *a = ActionInput {
                dodge_until: -10.0,
                jump_pending: None,
                jump_last: -10.0,
                move_x: (0.0, -10.0),
                move_y: (0.0, -10.0),
            };
        }
        *self = Self::default();
    }

    pub fn hand_anchored(&self, side: usize) -> bool {
        side < 2 && self.prior_holds[side].is_some()
    }

    pub fn anchored_sides(&self) -> [bool; 2] {
        [self.prior_holds[0].is_some(), self.prior_holds[1].is_some()]
    }

    pub fn was_gripping_sides(&self) -> [bool; 2] {
        [self.prior_hands[0].grabbed, self.prior_hands[1].grabbed]
    }

    pub fn is_mounting(&self) -> bool {
        self.prior_mounting
    }

    pub fn is_dive_active(&self) -> bool {
        self.dive.active.is_some()
    }

    pub fn is_ground_dash_active(&self) -> bool {
        self.dive.active.as_ref().is_some_and(|a| a.ground)
    }

    pub fn owns_grip(&self, side: usize) -> bool {
        side < 2 && self.dive.grip_owned[side]
    }

    pub fn owns_trigger(&self, side: usize) -> bool {
        side < 2 && self.dive.trigger_owned[side]
    }

    pub fn is_grounded_for_leap(&self) -> bool {
        self.dive.grounded
    }

    pub fn protects_contacts(&self, now: f64) -> bool {
        self.dive.active.is_some() || now < self.dive.contacts_until
    }

    /// Exact `air_dive.lua:356-386`: defer retract flick for `LEAP_FOLD_HOLD` while detecting a forward ground-dash thrust.
    /// Returns `true` when the fold should proceed now, `false` when deferred or suppressed by a leap.
    pub fn filter_fold(&mut self, side: usize, retract_now: bool, dt: f32) -> bool {
        if side >= 2 {
            return retract_now;
        }
        if self.dive.trigger_owned[side] || self.dive.active.is_some() || !self.dive.grounded {
            self.dive.deferred_fold[side] = None;
            return retract_now;
        }
        let mut remaining = self.dive.deferred_fold[side];
        let trigger_active = self.dive.seek.as_ref().is_some_and(|s| s.paired || s.side == side)
            || self.dive.onset.is_some()
            || self.dive.trigger_edge[0]
            || self.dive.trigger_edge[1];
        if remaining.is_none() && retract_now && trigger_active {
            remaining = Some(LEAP_FOLD_HOLD);
        }
        let Some(rem) = remaining else {
            return retract_now;
        };
        if self.dive.trigger_down[side] && rem > 0.0 {
            self.dive.deferred_fold[side] = Some(rem - dt);
            return false;
        }
        self.dive.deferred_fold[side] = None;
        if let Some(ref seek) = self.dive.seek {
            if seek.paired || seek.side == side {
                let side_best = if side == seek.side { seek.first.best } else { seek.other.best };
                if seek.armed || side_best >= 0.045 {
                    if !seek.armed {
                        self.dive.seek = None;
                    }
                    return false;
                }
                self.dive.seek = None;
            }
        }
        true
    }

    /// Force-trigger a native 360-degree backflip (used by `bp backflip` dev_cmd).
    pub fn start_backflip(&mut self, player: &Handle, away_dir: [f32; 3], _now: f64) {
        self.stop_climb_internal();
        let flat = [away_dir[0], away_dir[1], 0.0];
        let away = if len3(flat) > 0.05 { norm3(flat) } else { [0.0, -1.0, 0.0] };
        let fwd_xy = [-away[0], -away[1]];
        let duration = (5.6 / ct::BACKFLIP_GRAVITY + ct::BACKFLIP_CARRY).clamp(0.60, 1.00);
        self.mode = ClimbMode::Backflip;
        self.backflip = BackflipSpin {
            active: true,
            elapsed: 0.0,
            duration,
            fx: fwd_xy[0],
            fy: fwd_xy[1],
            manual_vel: Some([away[0] * 4.4, away[1] * 4.4, 5.6]),
        };
        self.no_fall_grace = self.no_fall_grace.max(duration + 0.90);
        self.backflip_count += 1;
        WALL_AIR_RESET.store(true, Ordering::Release);
        NO_FALL_FX.store(true, Ordering::Release);
        play_sound(player, "ono_v_effort_short");
        play_sound(player, "w_cyb_mantis_whoosh_fast");
        play_haptic(3, 0.78, 40.0);
    }

    fn stop_wall_spark(&mut self, side: usize) {
        if let Some(slot) = self.sparks[side].take() {
            if !slot.fx.is_null() {
                rt::call(&slot.fx, "Kill", &[]);
            }
        }
    }

    fn age_wall_sparks(&mut self, dt: f32) {
        for side in 0..2 {
            let expired = if let Some(ref mut slot) = self.sparks[side] {
                slot.remaining -= dt;
                slot.remaining <= 0.0
            } else {
                false
            };
            if expired {
                self.stop_wall_spark(side);
            }
        }
    }

    fn clear_all_marks(&mut self) {
        while let Some(m) = self.marks.pop_front() {
            if !m.is_null() {
                rt::call(&m, "Kill", &[]);
            }
        }
    }

    fn stop_climb_internal(&mut self) {
        self.stop_wall_spark(0);
        self.stop_wall_spark(1);
        self.prior_origin = None;
        self.prior_stamp = None;
        self.prior_stale = 0.0;
        self.prior_holds = [None, None];
        self.prior_mounting = false;
        self.prior_wall_speed = 0.0;
        self.prior_run_weight = 0.0;
        self.ledge_intent = 0.0;
        let stop_in = ClimbStepInput {
            dt: 0.0,
            allowed: false,
            grounded: false,
            slide_cruise: ct::DEFAULT_SLIDE_CRUISE,
            backflip: false,
            strafe: 0.0,
            forward: 0.0,
            jump_requested: false,
            hands: [HandInput::default(); 2],
            ledge: None,
        };
        let _ = ct::step_climb(&stop_in);
    }

    fn track_vel_to_world(track_v: [f32; 3], tracking_yaw: f32) -> [f32; 3] {
        let cy = tracking_yaw.cos();
        let sy = tracking_yaw.sin();
        let gx = track_v[0];
        let gy = -track_v[2];
        let gz = track_v[1];
        [gx * cy - gy * sy, gx * sy + gy * cy, gz]
    }

    pub fn cached_element_str(&self) -> &'static str {
        match self.cached_element {
            BladeElement::Thermal => "thermal",
            BladeElement::Electric => "electric",
            BladeElement::Chemical => "chemical",
            BladeElement::Physical => "physical",
        }
    }

    /// Actively cancel ongoing climb, backflip camera, and air dive on pause/menu/scene/BD/vehicle/gap (`init.lua:72-95`).
    pub fn cancel_active(&mut self) {
        if self.backflip.active {
            self.backflip.active = false;
            self.backflip.manual_vel = None;
            cvr_rig::vrik::patch_camera::set_backflip_camera(0.0, 0.0, 1.0);
        }
        if self.mode != ClimbMode::None || self.dive.active.is_some() {
            self.dive.active = None;
            self.stop_climb_internal();
            ct::reset_all();
            cvr_rig::vrik::roomscale_move::clear_blade_traversal();
            NO_FALL_FX.store(false, Ordering::Release);
        }
        self.prev_track_pos = [None, None];
    }

    fn update_blade_element(&mut self, player: &Handle, weapon: &Handle) {
        if weapon.is_null() {
            self.cached_weapon_eid = 0;
            self.cached_element = BladeElement::Physical;
            return;
        }
        let eid = crate::mechanics::frame_entity_id(weapon).unwrap_or(0);
        if eid == self.cached_weapon_eid {
            return;
        }
        self.cached_weapon_eid = eid;
        let id = r::id16(weapon, "GetItemID", &[]);
        // Exact `init.lua:748-770`: check `itemData.GetStatValueByType` -> `RPGManager.GetDominatingDamageType(gi, itemData)` -> record name fallback.
        let mut item_data = r::o(weapon, "GetItemData", &[]);
        if item_data.is_null() && !player.is_null() {
            let ts = crate::mechanics::game_system("GetTransactionSystem");
            if !ts.is_null() {
                item_data = rt::obj(&ts, "GetItemData", &[A::H(player), id.a()]);
            }
        }
        if !item_data.is_null() {
            let t_v = rt::num(&item_data, "GetStatValueByType", &[A::N(r::ev("gamedataStatType", "ThermalDamage"))]).unwrap_or(0.0);
            let e_v = rt::num(&item_data, "GetStatValueByType", &[A::N(r::ev("gamedataStatType", "ElectricDamage"))]).unwrap_or(0.0);
            let c_v = rt::num(&item_data, "GetStatValueByType", &[A::N(r::ev("gamedataStatType", "ChemicalDamage"))]).unwrap_or(0.0);
            let max_el = t_v.max(e_v).max(c_v);
            if max_el > 0.01 {
                self.cached_element = if t_v >= e_v && t_v >= c_v {
                    BladeElement::Thermal
                } else if e_v >= c_v {
                    BladeElement::Electric
                } else {
                    BladeElement::Chemical
                };
                return;
            }
            if let Some(dom) = r::static_gi("RPGManager", "GetDominatingDamageType", &[A::H(&item_data)])
                .and_then(|o| Val::of(&o).num())
            {
                let d = dom as i32;
                if d == r::ev("gamedataDamageType", "Thermal") as i32 {
                    self.cached_element = BladeElement::Thermal;
                    return;
                } else if d == r::ev("gamedataDamageType", "Electric") as i32 {
                    self.cached_element = BladeElement::Electric;
                    return;
                } else if d == r::ev("gamedataDamageType", "Chemical") as i32 {
                    self.cached_element = BladeElement::Chemical;
                    return;
                }
            }
        }
        let rec = crate::mechanics::belt::record_name(id.tdbid()).unwrap_or_default().to_ascii_lowercase();
        self.cached_element = if rec.contains("thermal") {
            BladeElement::Thermal
        } else if rec.contains("electric") {
            BladeElement::Electric
        } else if rec.contains("chemical") || rec.contains("toxic") {
            BladeElement::Chemical
        } else {
            BladeElement::Physical
        };
    }

    /// Main per-frame traversal update (1-to-1 with `init.lua:1478-1735` + `air_dive.lua` + `backflip_camera.lua`).
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        weapon: &Handle,
        is_mantis: bool,
        deploy_ready: [bool; 2],
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        grips: [f32; 2],
        triggers: [f32; 2],
        airborne: bool,
        blade_heat: [f32; 2],
        dt: f32,
        now: f64,
    ) -> TraversalTickOut {
        let mut out = TraversalTickOut::default();
        self.age_wall_sparks(dt);
        self.update_blade_element(player, weapon);

        // 1. Advance active 360-degree Backflip camera rotation (`backflip_camera.lua:104-137`).
        if self.backflip.active {
            self.backflip.elapsed += dt;
            let u = (self.backflip.elapsed / self.backflip.duration.max(0.15)).clamp(0.0, 1.0);
            let rad = backflip_hermite_rad(u);
            cvr_rig::vrik::patch_camera::set_backflip_camera(rad, self.backflip.fx, self.backflip.fy);
            if let Some(mv) = self.backflip.manual_vel {
                let vz = mv[2] - ct::BACKFLIP_GRAVITY * self.backflip.elapsed;
                cvr_rig::vrik::roomscale_move::set_blade_traversal([mv[0], mv[1], vz], true, true, 80);
            }
            if u >= 1.0 {
                let was_manual = self.backflip.manual_vel.is_some();
                self.backflip.active = false;
                self.backflip.manual_vel = None;
                cvr_rig::vrik::patch_camera::set_backflip_camera(0.0, 0.0, 1.0);
                if was_manual {
                    cvr_rig::vrik::roomscale_move::clear_blade_traversal();
                    self.mode = ClimbMode::None;
                }
            }
        }

        // Compute live world tracking velocity for each hand (using finite-diff guarded against tracking recenter).
        let mut live_hand_vel = [None; 2];
        for side in 0..2 {
            if snap.valid && snap.hand_valid[side] && dt > 1e-4 && dt <= 0.12 {
                let cur = snap.hand_track_pos[side];
                if let Some(prev) = self.prev_track_pos[side] {
                    let step_len = len3(sub3(cur, prev));
                    // Reject instantaneous recenter / origin teleport jumps (> 0.35 m in one frame).
                    if step_len < 0.35 {
                        let wv = Self::track_vel_to_world(v3_mul(sub3(cur, prev), 1.0 / dt), snap.tracking_yaw);
                        if len3(wv).is_finite() && len3(wv) < 12.0 {
                            live_hand_vel[side] = Some(Vec3::from_arr(wv));
                        }
                    }
                }
                self.prev_track_pos[side] = Some(cur);
            } else {
                self.prev_track_pos[side] = None;
            }
        }

        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        let climb_on = cfg.climb_enabled.load(Ordering::Relaxed);
        let dive_active_now = self.dive.active.is_some();
        let hybrid_blade_side = if !is_mantis {
            blades
                .iter()
                .enumerate()
                .find_map(|(s, b)| b.filter(|g| g.is_hybrid).map(|_| s))
        } else {
            None
        };
        let can_climb = climb_on
            && snap.valid
            && !sq.is_null()
            && !dive_active_now
            && !crate::mechanics::blade::combo::stands()
            && dt > 0.0
            && dt <= 0.10
            && (is_mantis || hybrid_blade_side.is_some());

        // 2. Step 1-to-1 Climb / WallSlide / WallRun / LedgeMount / WallJump / Backflip solver.
        if can_climb {
            self.step_climb_driver(
                cfg,
                player,
                &sq,
                is_mantis,
                hybrid_blade_side,
                deploy_ready,
                snap,
                blades,
                grips,
                triggers,
                &live_hand_vel,
                blade_heat,
                dt,
                now,
                &mut out.slide_heat,
            );
        } else if self.prior_origin.is_some() || self.prior_holds[0].is_some() || self.prior_holds[1].is_some() {
            self.stop_climb_internal();
            if !self.backflip.active && !dive_active_now {
                self.mode = ClimbMode::None;
            }
        }

        // 3. Single-target AirDive + Ground Dash / Charged Leap (`air_dive.lua`), strictly gated off while climbing or executing finishers.
        let climbing_now = self.prior_mounting || self.prior_holds[0].is_some() || self.prior_holds[1].is_some();
        let leap_or_finisher =
            crate::mechanics::melee::is_leap_movement(player) || crate::mechanics::vr_perks::finisher_action_active();
        let grounded_now = !airborne && !climbing_now;
        let player_pos = crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[])
            .map(|p| [p[0], p[1], p[2]])
            .unwrap_or(snap.body_origin);
        self.observe_air_dive(player_pos, grounded_now, climbing_now, grips, triggers);
        let has_katana_or_knife = blades.iter().flatten().any(|b| b.is_katana || b.is_knife);
        let has_only_katana = blades.iter().flatten().any(|b| b.is_katana);
        let dive_enabled = cfg.air_dive_enabled.load(Ordering::Relaxed)
            && !climbing_now
            && !leap_or_finisher
            && (is_mantis || hybrid_blade_side.is_some() || has_katana_or_knife);
        let leap_enabled = cfg.charged_leap.load(Ordering::Relaxed)
            && !climbing_now
            && !leap_or_finisher
            && !is_dodge_active(now)
            && (is_mantis || hybrid_blade_side.is_some() || has_katana_or_knife);
        let allow_grip_dash = !has_only_katana;
        self.tick_air_dive(
            player,
            weapon,
            &sq,
            snap,
            blades,
            deploy_ready,
            dive_enabled,
            leap_enabled,
            allow_grip_dash,
            hybrid_blade_side.is_some() && !is_mantis,
            now,
            &mut out.dive_blood,
        );

        if let Some(ref act) = self.dive.active {
            self.mode = if act.ground { ClimbMode::GroundDash } else { ClimbMode::AirDive };
        } else if self.backflip.active {
            self.mode = ClimbMode::Backflip;
        } else if self.prior_mounting {
            self.mode = ClimbMode::Mantle;
        } else if self.prior_wall_speed.abs() > 0.4 {
            self.mode = ClimbMode::WallRun;
        } else if self.prior_holds.iter().flatten().any(|h| h.speed > 0.0) {
            self.mode = ClimbMode::Slide;
        } else if self.prior_holds[0].is_some() || self.prior_holds[1].is_some() {
            self.mode = ClimbMode::Cling;
        } else {
            self.mode = ClimbMode::None;
        }

        let dive_no_fall = self.dive.active.as_ref().is_some_and(|a| !a.ground) || now < self.dive.no_fall_until;
        let suppress_fall = climbing_now || self.no_fall_grace > 0.0 || dive_no_fall || self.backflip.active;
        NO_FALL_FX.store(suppress_fall, Ordering::Release);
        LEFT_CLIMBING.store(self.prior_holds[0].is_some(), Ordering::Release);
        RIGHT_CLIMBING.store(self.prior_holds[1].is_some(), Ordering::Release);
        TRAVERSAL_ACTIVE.store(self.mode != ClimbMode::None || ct::is_cct_owned(), Ordering::Release);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn step_climb_driver(
        &mut self,
        cfg: &Config,
        player: &Handle,
        sq: &Handle,
        is_mantis: bool,
        hybrid_side: Option<usize>,
        deploy_ready: [bool; 2],
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        grips: [f32; 2],
        triggers: [f32; 2],
        live_hand_vel: &[Option<Vec3>; 2],
        blade_heat: [f32; 2],
        dt: f32,
        now: f64,
        slide_heat_out: &mut [f32; 2],
    ) {
        // Native CP2077 climb/vault handoff (`init.lua:1513-1517`).
        if (self.prior_mounting || self.prior_holds[0].is_some() || self.prior_holds[1].is_some())
            && Self::native_climbing(player)
        {
            self.stop_climb_internal();
            return;
        }

        // Read cyberware frame (for exact stamp, wrists, hand_rotation, base/tip) or fall back to snapshot/hybrid.
        let cw_frame = if is_mantis {
            read_cyberware_frame_data(false).filter(|f| f.family == 2)
        } else {
            None
        };

        let (origin, frame_stamp) = if let Some(ref f) = cw_frame {
            ([f.body_origin[0], f.body_origin[1], f.body_origin[2]], Some((f.body_origin[3] as u32) & 0x00ff_ffff))
        } else {
            (snap.body_origin, None)
        };

        // Frame cadence & stale guard matching `init.lua:1518-1530`.
        let delta = if let (Some(cur_s), Some(prev_s)) = (frame_stamp, self.prior_stamp) {
            let age_ms = cur_s.wrapping_sub(prev_s) & 0x00ff_ffff;
            if age_ms == 0 {
                self.prior_stale += dt;
                if self.prior_stale > 0.085 {
                    self.stop_climb_internal();
                }
                return;
            }
            if age_ms > 90 {
                self.stop_climb_internal();
                dt.min(0.09)
            } else {
                (age_ms as f32 * 0.001).clamp(0.001, 0.09)
            }
        } else {
            dt.min(0.09)
        };
        self.prior_stale = 0.0;

        let prior_origin = self.prior_origin;
        let body_delta = prior_origin.map(|po| sub3(origin, po));
        self.foot_clock -= delta;
        self.ledge_clock = (self.ledge_clock - delta).max(0.0);
        self.release_time = (self.release_time - delta).max(0.0);

        // Read Jump edge & MoveX/MoveY (combines `PlayerPuppet.OnAction` + direct XR controller state!).
        let jump_btn = cvr_rig::vrik::xinput::face_buttons_held(0x1000);
        let btn_jump_edge = jump_btn && !self.jump_btn_prev;
        self.jump_btn_prev = jump_btn;
        let (action_jump, mut strafe, mut forward) = {
            let mut a = ACTION_INPUT.lock().unwrap_or_else(|e| e.into_inner());
            let je = a.jump_pending.is_some_and(|t| now - t <= 0.14);
            if je {
                a.jump_pending = None;
            }
            let mx = if now - a.move_x.1 <= 0.25 { a.move_x.0 } else { 0.0 };
            let my = if now - a.move_y.1 <= 0.25 { a.move_y.0 } else { 0.0 };
            (je, mx, my)
        };
        // Fallback to live XR left thumbstick if `OnAction` hasn't reported stick movement yet.
        let mut ctrl_state = cvr_rig::vrik::xinput::VrController::default();
        // SAFETY: plain snapshot read of XR controller struct.
        if unsafe { cvr_rig::vrik::xr_calls::controller_state(&mut ctrl_state) } {
            if strafe.abs() < 0.05 && ctrl_state.left_thumb_x.abs() > 0.08 {
                strafe = ctrl_state.left_thumb_x.clamp(-1.0, 1.0);
            }
            if forward.abs() < 0.05 && ctrl_state.left_thumb_y.abs() > 0.08 {
                forward = ctrl_state.left_thumb_y.clamp(-1.0, 1.0);
            }
        }
        let jump_edge = action_jump || btn_jump_edge;

        let mut needs_ground = self.release_time > 0.0;
        let mut next_hands = [PriorHand::default(); 2];
        let mut hand_inputs = [HandInput::default(); 2];
        let mut hand_impacts: [Option<ClimbSurfaceHit>; 2] = [None, None];
        let mut hand_slides: [Option<ClimbSurfaceHit>; 2] = [None, None];

        let mut body_pos = [0.0f32; 3];
        let mut body_rot = [0.0f32; 4];
        let mut body_yaw = 0.0f32;
        let has_body_frame = unsafe { cvr_rig::vrik::body_frame_read(&mut body_pos, &mut body_rot, &mut body_yaw) };

        for side in 0..2 {
            let old = self.prior_hands[side];
            let hold = self.prior_holds[side];

            let (raw_wrist, wrist_rot, base_opt, tip_opt) = if let Some(ref f) = cw_frame {
                let pts = &f.points[side];
                let (b, t) = if pts.len() >= 2 {
                    (Some([pts[0][0], pts[0][1], pts[0][2]]), Some([pts[pts.len() - 1][0], pts[pts.len() - 1][1], pts[pts.len() - 1][2]]))
                } else {
                    (None, None)
                };
                // Stay in the single `VRIK_ReadCurrentBodyFrame` basis (`init.lua:1543`) so `raw_wrist` agrees with `WallPin`!
                let raw_m = unsafe { cvr_rig::vrik::hand_body::hand_raw_model(side != 0) };
                let w = if has_body_frame && raw_m[3] >= 0.5 {
                    v3_add(body_pos, qrot(body_rot, [raw_m[0], raw_m[1], raw_m[2]]))
                } else if snap.hand_valid[side] {
                    snap.hand_world_pos[side]
                } else {
                    f.wrists[side]
                };
                (w, f.hand_rotation[side], b, t)
            } else {
                let b = blades[side].filter(|g| g.is_hybrid && hybrid_side == Some(side));
                // Include VRIK bone-local `wristCorr` (`quat_mul(body_rot, hand_raw_rot)`) matching native Mantis
                // (`cyberware.rs:811`) so `blade_pose::apply_wall_pin` never twists the Hybrid wrist by 90-180 deg!
                let raw_m = unsafe { cvr_rig::vrik::hand_body::hand_raw_model(side != 0) };
                let raw_q = unsafe { cvr_rig::vrik::hand_body::hand_raw_rot(side != 0) };
                let w = if has_body_frame && raw_m[3] >= 0.5 {
                    v3_add(body_pos, qrot(body_rot, [raw_m[0], raw_m[1], raw_m[2]]))
                } else {
                    snap.hand_world_pos[side]
                };
                let wrot = if has_body_frame && (raw_q[0] * raw_q[0] + raw_q[1] * raw_q[1] + raw_q[2] * raw_q[2] + raw_q[3] * raw_q[3]) > 0.25 {
                    super::qmul(body_rot, raw_q)
                } else {
                    snap.hand_world_rot[side]
                };
                (w, wrot, b.map(|g| g.base), b.map(|g| g.tip))
            };

            let tracked = snap.hand_valid[side] && finite3(raw_wrist) && finite4(wrist_rot);
            let grabbed = grips[side] >= if old.grabbed { GRIP_RELEASE } else { GRIP_PRESS };
            let sliding = grabbed && triggers[side] >= if old.slide_requested { SLIDE_TRIG_RELEASE } else { SLIDE_TRIG_PRESS };
            let deployed = if is_mantis {
                tracked && base_opt.is_some() && tip_opt.is_some() && deploy_ready[side]
            } else {
                tracked && hybrid_side == Some(side) && ((base_opt.is_some() && tip_opt.is_some()) || hold.is_some())
            };

            let mut rel_vel = [0.0f32; 3];
            if let (Some(bd), true) = (body_delta, tracked && old.wrist_valid) {
                let mv = sub3(sub3(raw_wrist, old.wrist), bd);
                if dot3(mv, mv) < 0.22 * 0.22 {
                    rel_vel = v3_mul(mv, 1.0 / delta);
                }
            }
            let new_intent = (!old.grabbed) || (sliding && !old.slide_requested);
            let intent = if grabbed {
                if sliding {
                    0.73
                } else if new_intent {
                    0.56
                } else {
                    (old.intent - delta).max(0.0)
                }
            } else {
                0.0
            };

            let mut impact_hit: Option<ClimbSurfaceHit> = None;
            let mut slide_hit: Option<ClimbSurfaceHit> = None;
            if deployed && grabbed {
                if let Some(h) = hold {
                    if (sliding || h.speed > 0.0) && h.normal[2].abs() <= 0.36 {
                        if h.speed > 0.0 {
                            slide_hit = Self::slide_surface(sq, &h, delta, body_delta);
                        }
                        needs_ground = true;
                    }
                } else if intent > 0.0 {
                    if let (Some(base), Some(tip)) = (base_opt, tip_opt) {
                        let prior_tip = old.tip_valid.then_some(old.tip);
                        let other_normal = self.prior_holds[1 - side].map(|oh| oh.normal);
                        impact_hit = Self::climb_impact(sq, base, tip, prior_tip, other_normal);
                        if impact_hit.is_some() {
                            needs_ground = true;
                        }
                    }
                }
            }

            next_hands[side] = PriorHand {
                wrist: raw_wrist,
                wrist_valid: tracked,
                rotation: wrist_rot,
                tip: tip_opt.unwrap_or([0.0; 3]),
                tip_valid: tip_opt.is_some(),
                grabbed,
                slide_requested: sliding,
                intent,
            };
            hand_inputs[side] = HandInput {
                tracked,
                deployed,
                grip: grabbed,
                slide_requested: sliding,
                base: Vec3::from_arr(base_opt.unwrap_or([0.0; 3])),
                tip: Vec3::from_arr(tip_opt.unwrap_or([0.0; 3])),
                tip_valid: tip_opt.is_some(),
                raw_wrist: Vec3::from_arr(raw_wrist),
                wrist_rot,
                velocity: Vec3::from_arr(rel_vel),
                impact: impact_hit.as_ref().map(|h| Surface {
                    point: Vec3::from_arr(h.point),
                    normal: Vec3::from_arr(h.normal),
                }),
                slide_surface: slide_hit.as_ref().map(|h| Surface {
                    point: Vec3::from_arr(h.point),
                    normal: Vec3::from_arr(h.normal),
                }),
                controller_velocity: if tracked && (grabbed || hold.is_some()) {
                    live_hand_vel[side]
                } else {
                    None
                },
            };
            hand_impacts[side] = impact_hit;
            hand_slides[side] = slide_hit;
        }

        // Ledge intent & throttled `ledge_landing` probe (55 ms cadence, exact `init.lua:1607-1626`).
        if self.prior_body_vel[2] > 0.18 {
            self.ledge_intent = 0.26;
        } else {
            self.ledge_intent = (self.ledge_intent - delta).max(0.0);
        }
        let mut ledge_cmd: Option<(Vec3, f32)> = None;
        if self.ledge_intent > 0.0 && !self.prior_mounting && self.ledge_clock <= 0.0 {
            self.ledge_clock = 0.055;
            let ctrl = ct::controller_state();
            let feet = if ctrl.valid {
                ctrl.position.to_arr()
            } else {
                crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[])
                    .map(|p| [p[0], p[1], p[2]])
                    .unwrap_or(origin)
            };
            for side in 0..2 {
                if let Some(h) = self.prior_holds[side] {
                    if h.speed <= 0.0
                        && h.normal[2].abs() <= 0.36
                        && next_hands[side].grabbed
                        && !next_hands[side].slide_requested
                    {
                        if let Some((landing, clearance)) = Self::ledge_landing(sq, feet, h.point, h.normal, player) {
                            ledge_cmd = Some((Vec3::from_arr(landing), clearance));
                            break;
                        }
                    }
                }
            }
        }

        let grounded = needs_ground && Self::climb_grounded(sq, player);
        let slide_cruise = slide_speed_mps(cfg.climb_slide_speed.load(Ordering::Relaxed));
        let backflip_en = cfg.climb_backflip.load(Ordering::Relaxed);

        let step_in = ClimbStepInput {
            dt: delta,
            allowed: true,
            grounded,
            slide_cruise,
            backflip: backflip_en,
            strafe,
            forward,
            jump_requested: jump_edge,
            hands: hand_inputs,
            ledge: ledge_cmd,
        };
        let step_out = ct::step_climb(&step_in);
        let m = step_out.motion;

        // Track wall-run transitions (`init.lua:1640-1648`).
        let running = m.wall_speed.abs() > 0.4;
        let was_running = self.prior_wall_speed.abs() > 0.4;
        if was_running && !running {
            self.release_time = 0.24;
        }
        if step_out.mount_event == MountEvent::Started {
            play_sound(player, "ono_v_effort_short");
            play_haptic(3, 0.55, 28.0);
        }

        // Update holds, feedback, sparks, wall marks, and slide heat (`init.lua:1663-1676`).
        let mut next_holds: [Option<PriorHold>; 2] = [None, None];
        let had_any_hold = self.prior_holds[0].is_some() || self.prior_holds[1].is_some();
        for side in 0..2 {
            let old = self.prior_holds[side];
            let next_hold = m.anchors[side].map(|anc| {
                let speed = if m.sliding[side] { m.slide_speed } else { 0.0 };
                let pt = anc.point.to_arr();
                let n = anc.normal.to_arr();
                let is_metal = hand_impacts[side]
                    .as_ref()
                    .map(|h| h.is_metal)
                    .or_else(|| old.map(|o| o.is_metal))
                    .unwrap_or(false);
                let scrape_vel = if speed > 0.0 && (m.run_weight > 0.0 || running) {
                    let t = m.scrape.to_arr();
                    Some(sub3(t, v3_mul(n, dot3(t, n))))
                } else {
                    None
                };
                PriorHold {
                    point: pt,
                    normal: n,
                    speed,
                    is_metal,
                    scrape_vel,
                    scrape_timer: old.map_or(0.0, |o| (o.scrape_timer - delta).max(0.0)),
                    sound_timer: old.map_or(0.0, |o| (o.sound_timer - delta).max(0.0)),
                    mark_station: old
                        .filter(|o| o.speed > 0.0)
                        .map(|o| o.mark_station)
                        .or_else(|| old.map(|o| o.point))
                        .unwrap_or(pt),
                }
            });
            next_holds[side] = next_hold;
            if let Some(ref mut h) = next_holds[side] {
                if h.speed > 0.0 {
                    // Exact `init.lua:8345-8389`: pass actual wall-slide / wall-run friction speed (m/s)
                    // into `blade_heat`'s warmup/speed curve instead of bypassing warmup.
                    slide_heat_out[side] = slide_heat_out[side].max(h.speed.max(if running { 5.5 } else { 4.2 }));
                }
            }
            self.climb_feedback(
                player,
                sq,
                side,
                next_holds[side].as_mut(),
                old.as_ref(),
                m.actions[side],
                m.losses[side],
                hand_slides[side].is_some(),
                blade_heat[side],
            );
        }
        if !had_any_hold && (next_holds[0].is_some() || next_holds[1].is_some()) {
            self.climb_count += 1;
        }

        // Handle WallJump / Backflip / Fall-FX grace (`init.lua:1678-1732`).
        let on_wall_now = step_out.mantle_active || next_holds[0].is_some() || next_holds[1].is_some();
        let sliding_now = next_holds.iter().flatten().any(|h| h.speed > 0.0);
        if on_wall_now || m.launch.is_some() {
            WALL_AIR_RESET.store(true, Ordering::Release);
        }
        if let Some(launch) = m.launch {
            if m.backflip {
                // Exact `init.lua:8731`: clamp backflip spin duration to `[0.60, 1.00] s`.
                let dur = (launch.z.max(0.0) / ct::BACKFLIP_GRAVITY + ct::BACKFLIP_CARRY).clamp(0.60, 1.00);
                self.no_fall_grace = self.no_fall_grace.max(dur + 0.90);
                let flat_fwd = [snap.head_fwd[0], snap.head_fwd[1]];
                let fn_len = flat_fwd[0].hypot(flat_fwd[1]);
                let (fx, fy) = if fn_len > 0.35 {
                    (flat_fwd[0] / fn_len, flat_fwd[1] / fn_len)
                } else {
                    (0.0, 1.0)
                };
                self.backflip = BackflipSpin {
                    active: true,
                    elapsed: 0.0,
                    duration: dur,
                    fx,
                    fy,
                    manual_vel: None,
                };
                self.backflip_count += 1;
                play_sound(player, "ono_v_effort_short");
                play_sound(player, "w_cyb_mantis_whoosh_fast");
                play_haptic(3, 0.78, 40.0);
            } else if m.wall_jump {
                self.no_fall_grace = self.no_fall_grace.max(0.35);
                play_sound(player, "ono_v_effort_short");
                let hmask = (if self.prior_holds[0].is_some() { 1 } else { 0 })
                    | (if self.prior_holds[1].is_some() { 2 } else { 0 });
                play_haptic(if hmask != 0 { hmask } else { 3 }, 0.58, 28.0);
            }
        }
        if sliding_now {
            self.no_fall_grace = 0.45;
        } else if on_wall_now {
            self.no_fall_grace = self.no_fall_grace.max(0.20);
        } else if jump_edge && !m.wall_jump {
            self.no_fall_grace = 0.0;
        } else {
            self.no_fall_grace = (self.no_fall_grace - delta).max(0.0);
        }

        // Update wall-climb / wall-run Foot IK probes (30 ms running / 45 ms climbing, exact `init.lua:1336-1361`).
        let left_wall = next_holds[0].filter(|h| h.normal[2].abs() <= 0.36);
        let right_wall = next_holds[1].filter(|h| h.normal[2].abs() <= 0.36);
        if (left_wall.is_some() || right_wall.is_some())
            && self.foot_clock <= 0.0
            && (step_out.foot_hips[0].is_some() || step_out.foot_hips[1].is_some())
        {
            self.foot_clock = if m.run_weight > 0.1 { 0.030 } else { 0.045 };
            let move_v = m.body_velocity.map(|v| v.to_arr());
            let mut pref = [Vec3::ZERO; 2];
            let mut probes_l: Vec<Surface> = Vec::with_capacity(7);
            let mut probes_r: Vec<Surface> = Vec::with_capacity(7);
            if let (Some((hip, reach)), Some(wall)) = (step_out.foot_hips[0], left_wall.or(right_wall)) {
                pref[0] = Self::probe_climb_foot(sq, hip.to_arr(), reach, wall.point, wall.normal, 0, move_v, &mut probes_l);
            }
            if let (Some((hip, reach)), Some(wall)) = (step_out.foot_hips[1], right_wall.or(left_wall)) {
                pref[1] = Self::probe_climb_foot(sq, hip.to_arr(), reach, wall.point, wall.normal, 1, move_v, &mut probes_r);
            }
            ct::submit_foot_probes(pref, [&probes_l, &probes_r]);
        }

        self.prior_origin = Some(origin);
        self.prior_stamp = frame_stamp;
        self.prior_hands = next_hands;
        self.prior_holds = next_holds;
        self.prior_body_vel = m.body_velocity.map_or([0.0; 3], |v| v.to_arr());
        self.prior_wall_speed = m.wall_speed;
        self.prior_run_weight = m.run_weight;
        self.prior_mounting = step_out.mantle_active;
    }

    // ------------------------------------------------------------------ Climb Raycast & Geometry Helpers

    /// Exact 3-tier `climbRay` (`init.lua:1021-1041`):
    /// 1. `SyncRaycastByCollisionGroup("Static", false, false)`
    /// 2. (if `extra`) `SyncRaycastByQueryPreset("Bullet logic", true, false)`
    /// 3. (if `extra`) `SyncRaycastByCollisionGroup("Interaction", true, false)`
    fn climb_ray<F>(
        sq: &Handle,
        origin: [f32; 3],
        dest: [f32; 3],
        accept: F,
        extra: bool,
    ) -> Option<ClimbSurfaceHit>
    where
        F: Fn([f32; 3], [f32; 3]) -> bool,
    {
        let mut tr = TraceHit::default();
        let check = |tr: &TraceHit| -> Option<ClimbSurfaceHit> {
            if !finite3(tr.pos) || !finite3(tr.normal) {
                return None;
            }
            let n = norm3(tr.normal);
            if accept(n, tr.pos) {
                Some(ClimbSurfaceHit {
                    point: tr.pos,
                    normal: n,
                    is_metal: matches!(tr.family, super::SurfaceFamily::Metal | super::SurfaceFamily::MetalCar),
                })
            } else {
                None
            }
        };
        if raycast_group(sq, origin, dest, "Static", false, false, &mut tr) {
            if let Some(hit) = check(&tr) {
                return Some(hit);
            }
        }
        if !extra {
            return None;
        }
        tr = TraceHit::default();
        if raycast_static(sq, origin, dest, "Bullet logic", &mut tr) {
            if let Some(hit) = check(&tr) {
                return Some(hit);
            }
        }
        tr = TraceHit::default();
        if raycast_group(sq, origin, dest, "Interaction", true, false, &mut tr) {
            if let Some(hit) = check(&tr) {
                return Some(hit);
            }
        }
        None
    }

    /// Exact `init.lua:1043-1118` `climbImpact` + `refineWallHold`.
    fn climb_impact(
        sq: &Handle,
        base: [f32; 3],
        tip: [f32; 3],
        prior_tip: Option<[f32; 3]>,
        other_hold_normal: Option<[f32; 3]>,
    ) -> Option<ClimbSurfaceHit> {
        let raw_axis = sub3(tip, base);
        if len3(raw_axis) < 1e-4 {
            return None;
        }
        let axis = norm3(raw_axis);
        let front = v3_add(tip, v3_mul(axis, 0.16));
        let accepts = |n: [f32; 3], pt: [f32; 3]| -> bool {
            let r = sub3(pt, tip);
            n[2] <= 0.36 && dot3(axis, n) < -0.43 && dot3(r, r) <= 0.21 * 0.21
        };
        let same_wall_face = |pt: [f32; 3], ref_n: [f32; 3]| -> Option<ClimbSurfaceHit> {
            Self::climb_ray(
                sq,
                v3_add(pt, v3_mul(ref_n, 0.09)),
                v3_add(pt, v3_mul(ref_n, -0.08)),
                |n, p| n[2].abs() <= 0.36 && dot3(n, ref_n) >= 0.90 && dot3(sub3(p, pt), ref_n).abs() <= 0.04,
                true,
            )
        };
        let refine_wall_hold = |cand_opt: Option<ClimbSurfaceHit>| -> Option<ClimbSurfaceHit> {
            let cand = cand_opt?;
            if cand.normal[2].abs() > 0.36 {
                return Some(cand);
            }
            let across_raw = [-cand.normal[1], cand.normal[0], 0.0];
            if len3(across_raw) < 1e-4 {
                return Some(cand);
            }
            let across = norm3(across_raw);

            // Prefer other hand's wall face when already planted (`init.lua:1062-1084`).
            if let Some(on) = other_hold_normal {
                if on[2].abs() <= 0.36 && dot3(cand.normal, on) < 0.50 {
                    let pref = Self::climb_ray(
                        sq,
                        v3_add(tip, v3_mul(on, 0.14)),
                        v3_add(tip, v3_mul(on, -0.14)),
                        |n, p| {
                            let r = sub3(p, tip);
                            n[2].abs() <= 0.36
                                && dot3(n, on) >= 0.78
                                && dot3(axis, n) < -0.32
                                && dot3(r, r) <= 0.21 * 0.21
                        },
                        true,
                    );
                    if let Some(p) = pref {
                        let pa_raw = [-p.normal[1], p.normal[0], 0.0];
                        if len3(pa_raw) < 1e-4 {
                            return Some(p);
                        }
                        let pa = norm3(pa_raw);
                        if same_wall_face(v3_add(p.point, v3_mul(pa, -0.065)), p.normal).is_some()
                            || same_wall_face(v3_add(p.point, v3_mul(pa, 0.065)), p.normal).is_some()
                        {
                            return Some(p);
                        }
                    }
                    if dot3(cand.normal, on) < 0.35 {
                        if !(same_wall_face(v3_add(cand.point, v3_mul(across, -0.11)), cand.normal).is_some()
                            && same_wall_face(v3_add(cand.point, v3_mul(across, 0.11)), cand.normal).is_some())
                        {
                            return None;
                        }
                    }
                }
            }

            // Anti-corner / anti-thin-edge check at +/- 6.8 cm (`init.lua:1086-1100`).
            let left_ok = same_wall_face(v3_add(cand.point, v3_mul(across, -0.068)), cand.normal).is_some();
            let right_ok = same_wall_face(v3_add(cand.point, v3_mul(across, 0.068)), cand.normal).is_some();
            if left_ok && right_ok {
                return Some(cand);
            }
            if left_ok || right_ok {
                let inward = if left_ok { -0.055 } else { 0.055 };
                if let Some(shifted) = same_wall_face(v3_add(cand.point, v3_mul(across, inward)), cand.normal) {
                    let r = sub3(shifted.point, tip);
                    if dot3(r, r) <= 0.21 * 0.21 {
                        return Some(shifted);
                    }
                }
                return Some(cand);
            }
            None
        };

        if let Some(pr) = prior_tip {
            let travel = sub3(front, pr);
            if dot3(travel, axis) > 0.018 && dot3(travel, travel) < 0.36 * 0.36 {
                if let Some(hit) = refine_wall_hold(Self::climb_ray(sq, pr, front, accepts, true)) {
                    return Some(hit);
                }
            }
        }
        let start = v3_add(tip, v3_mul(axis, -0.18));
        if let Some(hit) = refine_wall_hold(Self::climb_ray(sq, start, front, accepts, true)) {
            return Some(hit);
        }
        for offset in [-0.035f32, 0.035] {
            let lo = [start[0], start[1], start[2] + offset];
            let hi = [front[0], front[1], front[2] + offset];
            if let Some(hit) = refine_wall_hold(Self::climb_ray(sq, lo, hi, accepts, true)) {
                return Some(hit);
            }
        }
        None
    }

    /// Exact `init.lua:1120-1138` `slideSurface`.
    fn slide_surface(
        sq: &Handle,
        hold: &PriorHold,
        dt: f32,
        body_delta: Option<[f32; 3]>,
    ) -> Option<ClimbSurfaceHit> {
        let n = hold.normal;
        let down_raw = [n[0] * n[2], n[1] * n[2], n[2] * n[2] - 1.0];
        if len3(down_raw) < 1e-4 {
            return None;
        }
        let down = norm3(down_raw);
        let mut travel = v3_mul(hold.scrape_vel.unwrap_or_else(|| v3_mul(down, hold.speed)), dt);
        if let (Some(_), Some(bd)) = (hold.scrape_vel, body_delta) {
            let actual = sub3(bd, v3_mul(n, dot3(bd, n)));
            let lim = hold.speed * dt + 0.13;
            if dot3(actual, travel) > 0.0 && dot3(actual, actual) < lim * lim {
                travel = actual;
            }
        }
        let next_pt = v3_add(hold.point, travel);
        let across = norm3([-n[1], n[0], 0.0]);
        let accepts = |other: [f32; 3], _: [f32; 3]| other[2].abs() <= 0.36 && dot3(n, other) >= 0.63;
        let sample = |pt: [f32; 3]| {
            Self::climb_ray(sq, v3_add(pt, v3_mul(n, 0.25)), v3_add(pt, v3_mul(n, -0.19)), accepts, true)
        };
        sample(next_pt)
            .or_else(|| sample(v3_add(next_pt, v3_mul(across, -0.045))))
            .or_else(|| sample(v3_add(next_pt, v3_mul(across, 0.045))))
    }

    /// Exact `init.lua:1363-1371` `climbGrounded`.
    fn climb_grounded(sq: &Handle, player: &Handle) -> bool {
        let Ok(p) = crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[]) else {
            return false;
        };
        if !finite3([p[0], p[1], p[2]]) {
            return false;
        }
        Self::climb_ray(
            sq,
            [p[0], p[1], p[2] + 0.095],
            [p[0], p[1], p[2] - 0.10],
            |n, _| n[2] >= 0.58,
            true,
        )
        .is_some()
    }

    /// Exact `init.lua:1373-1380` `nativeClimbing`.
    fn native_climbing(player: &Handle) -> bool {
        let Some(eid) = crate::mechanics::frame_entity_id(player) else { return false };
        let Ok(def) = crate::mechanics::boards::cached_definition("PlayerStateMachine") else { return false };
        let Ok(bb) = crate::mechanics::boards::local_board(eid, &def) else { return false };
        if bb.is_null() {
            return false;
        }
        let Ok(id) = crate::mechanics::boards::cached_field("PlayerStateMachine", "LocomotionDetailed") else { return false };
        let mode = rt::num(&bb, "GetInt", &[A::P(id)]).unwrap_or(0.0) as i32;
        mode == 8 || mode == 9
    }

    /// Exact `init.lua:1382-1454` `ledgeLanding` (native `GetCurrentClimbInfo` + 3 lanes x 6 depths).
    fn ledge_landing(
        sq: &Handle,
        origin: [f32; 3],
        hold_point: [f32; 3],
        hold_normal: [f32; 3],
        player: &Handle,
    ) -> Option<([f32; 3], f32)> {
        let flat_n = [hold_normal[0], hold_normal[1], 0.0];
        if len3(flat_n) < 1e-4 {
            return None;
        }
        let n = norm3(flat_n);
        let distance = dot3(sub3(origin, hold_point), n);
        if !(0.06..=1.04).contains(&distance) {
            return None;
        }
        let up = [0.0f32, 0.0, 1.0];
        let mut rim = v3_add(origin, v3_mul(n, -distance));
        rim[2] = hold_point[2];
        let sideways = [-n[1], n[0], 0.0];
        let flat = |norm: [f32; 3]| norm[2] >= 0.68;
        let top_allowed = |norm: [f32; 3], pt: [f32; 3]| {
            let rise = pt[2] - origin[2];
            flat(norm) && (0.10..=1.60).contains(&rise)
        };

        let check_landing = |top_pt: [f32; 3], depth: f32| -> Option<([f32; 3], f32)> {
            let lane = dot3(sub3(top_pt, rim), sideways).clamp(-0.31, 0.31);
            let mut lip = v3_add(rim, v3_mul(sideways, lane));
            lip[2] = top_pt[2];
            let mut landing = v3_add(lip, v3_mul(n, -depth));
            let floor = Self::climb_ray(
                sq,
                v3_add(landing, v3_mul(up, 0.27)),
                v3_add(landing, v3_mul(up, -0.32)),
                |nr, _| flat(nr),
                true,
            )?;
            if (floor.point[2] - lip[2]).abs() > 0.24 {
                return None;
            }
            landing[2] = floor.point[2];
            for off in [-0.19f32, 0.19] {
                let st = v3_add(landing, v3_mul(sideways, off));
                let sup = Self::climb_ray(
                    sq,
                    v3_add(st, v3_mul(up, 0.19)),
                    v3_add(st, v3_mul(up, -0.19)),
                    |nr, _| flat(nr),
                    true,
                )?;
                if (sup.point[2] - landing[2]).abs() > 0.13 {
                    return None;
                }
            }
            let clearance = lip[2].max(landing[2]);
            let launch = [origin[0], origin[1], clearance];
            let cross_end = [landing[0], landing[1], clearance];
            for h in [0.28f32, 0.95, 1.61] {
                if Self::climb_ray(sq, v3_add(launch, v3_mul(up, h)), v3_add(cross_end, v3_mul(up, h)), |_, _| true, true)
                    .is_some()
                {
                    return None;
                }
            }
            let head = v3_add(origin, v3_mul(up, 1.66));
            if Self::climb_ray(
                sq,
                head,
                v3_add(head, v3_mul(up, clearance - origin[2] + 0.24)),
                |_, _| true,
                true,
            )
            .is_some()
            {
                return None;
            }
            Some((landing, clearance - landing[2]))
        };

        // 1. Native PlayerObstacleSystem::GetCurrentClimbInfo probe (`init.lua:1398-1407`).
        let obs = rt::obj(sq, "GetPlayerObstacleSystem", &[]);
        if !obs.is_null() {
            let native = rt::obj(&obs, "GetCurrentClimbInfo", &[A::H(player)]);
            if !native.is_null() {
                let c_ok = rt::field(&native, "climbValid").is_some_and(|v| v.bool());
                let v_ok = rt::field(&native, "vaultValid").is_some_and(|v| v.bool());
                if c_ok || v_ok {
                    if let Some(geo) = rt::field(&native, "descResult") {
                        let read_v3 = |name: &str| -> Option<[f32; 3]> {
                            let v = geo.f(name)?;
                            let p = [v.f("X")?.num()? as f32, v.f("Y")?.num()? as f32, v.f("Z")?.num()? as f32];
                            finite3(p).then_some(p)
                        };
                        if let (Some(pos), Some(face), Some(tn)) =
                            (read_v3("topPoint"), read_v3("collisionNormal"), read_v3("topNormal"))
                        {
                            if top_allowed(tn, pos)
                                && dot3(sub3(pos, rim), n).abs() <= 0.65
                                && dot3(face, n) > 0.52
                                && dot3(sub3(pos, rim), sideways).abs() <= 0.40
                            {
                                let depth = (0.42 - dot3(sub3(pos, rim), n)).clamp(0.42, 0.75);
                                if let Some(res) = check_landing(pos, depth) {
                                    return Some(res);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Fallback 3 lanes x 6 depths ray scan (`init.lua:1438-1452`).
        let hand_lane = dot3(sub3(hold_point, rim), sideways).clamp(-0.28, 0.28);
        for lane in [hand_lane, hand_lane + 0.17, hand_lane - 0.17] {
            for depth in [0.16f32, 0.31, 0.48, 0.62, 0.08, 0.77] {
                let close = v3_add(v3_add(rim, v3_mul(n, -depth)), v3_mul(sideways, lane));
                let high = [close[0], close[1], origin[2] + 1.77];
                let low = [close[0], close[1], origin[2] + 0.08];
                if let Some(top) = Self::climb_ray(sq, high, low, top_allowed, true) {
                    let top_depth = (1.63 - distance).min((depth + 0.12).max(0.44));
                    if let Some(res) = check_landing(top.point, top_depth) {
                        return Some(res);
                    }
                }
            }
        }
        None
    }

    /// Exact 7-ray `probeClimbFoot` (`init.lua:1298-1334`).
    #[allow(clippy::too_many_arguments)]
    fn probe_climb_foot(
        sq: &Handle,
        mut hip: [f32; 3],
        reach: f32,
        hold_point: [f32; 3],
        n: [f32; 3],
        side: usize,
        movement: Option<[f32; 3]>,
        out: &mut Vec<Surface>,
    ) -> Vec3 {
        let across = norm3([-n[1], n[0], 0.0]);
        let down = [0.0f32, 0.0, -1.0];
        if let Some(mv) = movement {
            let tangent = sub3(mv, v3_mul(n, dot3(mv, n)));
            let pace = len3(tangent);
            if pace > 0.01 {
                hip = v3_add(hip, v3_mul(tangent, 0.17f32.min(0.36 / pace)));
            }
        }
        let wall_gap = (dot3(sub3(hip, hold_point), n) - 0.105).max(0.0);
        let stride = reach * 0.77;
        let drop = ((stride * stride - wall_gap * wall_gap).max(0.0).sqrt() + 0.035).clamp(0.42, 0.84);
        let mut preferred = v3_add(hip, v3_mul(down, drop));
        preferred = v3_add(preferred, v3_mul(n, -dot3(sub3(preferred, hold_point), n)));
        preferred = v3_add(preferred, v3_mul(across, if side == 0 { -0.07 } else { 0.07 }));

        let mut add = |a: [f32; 3], b: [f32; 3]| {
            if let Some(hit) = Self::climb_ray(sq, a, b, |_, _| true, true) {
                out.push(Surface { point: Vec3::from_arr(hit.point), normal: Vec3::from_arr(hit.normal) });
            }
        };
        add(v3_add(preferred, v3_mul(n, 0.50)), v3_add(preferred, v3_mul(n, -0.24)));
        let lower = v3_add(preferred, v3_mul(down, 0.10));
        add(v3_add(lower, v3_mul(n, 0.50)), v3_add(lower, v3_mul(n, -0.24)));
        let upper = v3_add(preferred, v3_mul(down, -0.13));
        add(v3_add(upper, v3_mul(n, 0.50)), v3_add(upper, v3_mul(n, -0.24)));
        add(
            v3_add(v3_add(preferred, v3_mul(n, 0.38)), v3_mul(across, -0.22)),
            v3_add(v3_add(preferred, v3_mul(n, -0.16)), v3_mul(across, 0.10)),
        );
        add(
            v3_add(v3_add(preferred, v3_mul(n, 0.38)), v3_mul(across, 0.22)),
            v3_add(v3_add(preferred, v3_mul(n, -0.16)), v3_mul(across, -0.10)),
        );
        let outer = v3_add(preferred, v3_mul(n, 0.07));
        add(v3_add(outer, v3_mul(down, -0.32)), v3_add(outer, v3_mul(down, 0.16)));
        let outer_toe = v3_add(outer, v3_mul(across, if side == 0 { -0.10 } else { 0.10 }));
        add(v3_add(outer_toe, v3_mul(down, -0.29)), v3_add(outer_toe, v3_mul(down, 0.17)));
        Vec3::from_arr(preferred)
    }

    // ------------------------------------------------------------------ Climb Sparks, Marks & Sound Feedback

    fn wall_spark(&mut self, side: usize, point: [f32; 3], normal: [f32; 3], tangent: Option<[f32; 3]>, elemental: bool) {
        self.stop_wall_spark(side);
        let pos = v3_add(point, v3_mul(normal, 0.025));
        let dir = tangent
            .map(|t| norm3(v3_add(normal, v3_mul(t, 1.15))))
            .unwrap_or(normal);
        let elem_fx = if elemental {
            match self.cached_element {
                BladeElement::Thermal => Some(FX_ELEM_THERMAL),
                BladeElement::Electric => Some(FX_ELEM_ELECTRIC),
                BladeElement::Chemical => Some(FX_ELEM_CHEMICAL),
                BladeElement::Physical => None,
            }
        } else {
            None
        };
        let path = elem_fx.unwrap_or(if tangent.is_some() { FX_SLIDE_SPARKS } else { FX_IMPACT_SPARKS });
        let up = if dir[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        if let Some(fx) = spawn_fx_oriented(path, pos, dir, up) {
            self.sparks[side] = Some(WallSparkSlot { fx, remaining: if elem_fx.is_some() { 0.34 } else { 0.26 } });
        }
    }

    fn wall_mark(&mut self, point: [f32; 3], normal: [f32; 3], is_metal: bool, slide: bool, direction: Option<[f32; 3]>) {
        let axis = direction.unwrap_or(if normal[2].abs() > 0.8 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, -1.0] });
        let trans_raw = cross3(normal, axis);
        if len3(trans_raw) < 1e-4 {
            return;
        }
        let transverse = norm3(trans_raw);
        let pos = v3_add(point, v3_mul(normal, 0.009));
        let path = match (is_metal, slide) {
            (false, false) => FX_MARK_CONCRETE_IMP,
            (false, true) => FX_MARK_CONCRETE_SLIDE,
            (true, false) => FX_MARK_METAL_IMP,
            (true, true) => FX_MARK_METAL_SLIDE,
        };
        if let Some(mark) = spawn_fx_oriented(path, pos, transverse, normal) {
            if self.marks.len() >= WALL_MARK_CAP {
                if let Some(old) = self.marks.pop_front() {
                    if !old.is_null() {
                        rt::call(&old, "Kill", &[]);
                    }
                }
            }
            self.marks.push_back(mark);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn climb_feedback(
        &mut self,
        player: &Handle,
        sq: &Handle,
        side: usize,
        hold: Option<&mut PriorHold>,
        previous: Option<&PriorHold>,
        action: Action,
        _loss: Loss,
        has_slide_surface: bool,
        heat: f32,
    ) {
        let loc_pt_n = hold
            .as_deref()
            .or(previous)
            .map(|h| (h.point, h.normal, h.is_metal));
        if action != Action::None && action != Action::LostContact {
            if let Some((pt, n, is_metal)) = loc_pt_n {
                let idx = match action {
                    Action::Plant => 0,
                    Action::StartSlide => 1,
                    Action::PullOut => 2,
                    _ => 0,
                };
                play_sound(player, CLIMB_SOUNDS[idx]);
                play_haptic(if side == 0 { 1 } else { 2 }, if action == Action::Plant { 0.65 } else { 0.45 }, 30.0);
                if action == Action::Plant || (action == Action::StartSlide && previous.is_none()) {
                    self.wall_spark(side, pt, n, None, action == Action::StartSlide);
                    self.wall_mark(pt, n, is_metal, false, None);
                }
            }
        }
        let Some(h) = hold else {
            self.stop_wall_spark(side);
            return;
        };
        if h.speed <= 0.0 {
            if previous.is_some_and(|p| p.speed > 0.0) {
                self.stop_wall_spark(side);
            }
            return;
        }
        if !has_slide_surface {
            h.mark_station = h.point;
            if previous.is_some_and(|p| p.speed > 0.0) {
                self.stop_wall_spark(side);
            }
            return;
        }
        let station = h.mark_station;
        let travel = sub3(h.point, station);
        let dist = len3(travel);
        let tangent = if dist > 0.02 {
            let t = sub3(travel, v3_mul(h.normal, dot3(travel, h.normal)));
            (len3(t) > 1e-4).then(|| norm3(t))
        } else {
            None
        };
        let same_face = previous.map_or(true, |p| {
            dot3(p.normal, h.normal) > 0.94 && dot3(sub3(h.point, p.point), h.normal).abs() <= 0.055
        });
        if !same_face || dist > 0.62 {
            h.mark_station = h.point;
            self.stop_wall_spark(side);
            return;
        }
        if let Some(tan) = tangent {
            if dist >= 0.14 && dot3(travel, h.normal).abs() <= 0.05 {
                let mid = v3_add(station, v3_mul(travel, 0.5));
                if let Some(traced) = Self::climb_ray(
                    sq,
                    v3_add(mid, v3_mul(h.normal, 0.055)),
                    v3_add(mid, v3_mul(h.normal, -0.05)),
                    |n, p| dot3(h.normal, n) >= 0.94 && dot3(sub3(p, mid), h.normal).abs() <= 0.025,
                    true,
                ) {
                    self.wall_mark(traced.point, traced.normal, traced.is_metal, true, Some(tan));
                }
                h.mark_station = h.point;
            } else if dot3(travel, h.normal).abs() > 0.05 {
                h.mark_station = h.point;
            }
        }
        if h.scrape_timer <= 0.0 {
            if self.sparks[side].is_none() {
                self.wall_spark(side, h.point, h.normal, Some(tangent.unwrap_or([0.0, 0.0, -1.0])), true);
            }
            let hot = heat >= 0.50;
            h.scrape_timer = if hot {
                if h.speed >= 5.5 { 0.14 } else { 0.22 }
            } else if h.speed >= 5.5 {
                0.22
            } else {
                0.32
            };
        }
        if h.sound_timer <= 0.0 {
            if action == Action::None {
                play_sound(player, CLIMB_SOUNDS[1]);
                play_haptic(if side == 0 { 1 } else { 2 }, 0.42, 22.0);
            }
            h.sound_timer = 0.62;
        }
    }

    // ------------------------------------------------------------------ Single-Target AirDive & Ground Dash (`air_dive.lua`)

    fn observe_air_dive(&mut self, pos: [f32; 3], grounded: bool, wall_support: bool, grips: [f32; 2], triggers: [f32; 2]) {
        self.dive.was_grounded = self.dive.grounded;
        self.dive.position = pos;
        self.dive.airborne = !grounded;
        self.dive.grounded = grounded && !wall_support;
        if !finite3(pos) {
            self.dive.support_z = None;
        }
        if !self.dive.airborne || wall_support || !finite3(pos) {
            self.dive.gesture = [None, None];
            self.dive.early_grip = [None, None];
            if self.dive.active.is_none() {
                self.dive.locked = None;
            }
        }
        if finite3(pos) && (grounded || wall_support) {
            self.dive.support_z = Some(pos[2]);
        }
        for s in 0..2 {
            let t = triggers[s];
            self.dive.trigger_edge[s] = t >= LEAP_TRIG_PRESS && self.dive.trigger_ready[s];
            if t < LEAP_TRIG_RELEASE {
                self.dive.trigger_ready[s] = true;
                self.dive.trigger_down[s] = false;
                self.dive.trigger_owned[s] = false;
            } else if t >= LEAP_TRIG_PRESS {
                self.dive.trigger_ready[s] = false;
                self.dive.trigger_down[s] = true;
            }
            let v = grips[s];
            self.dive.grip_free[s] = v < GRIP_RELEASE;
            if self.dive.grip_free[s] {
                self.dive.early_grip[s] = None;
            }
            self.dive.grip_pressed[s] = v >= GRIP_PRESS && self.dive.grip_ready[s];
            if v < GRIP_RELEASE {
                self.dive.grip_ready[s] = true;
                self.dive.grip_down[s] = false;
                self.dive.grip_owned[s] = false;
            } else if v >= GRIP_PRESS {
                self.dive.grip_ready[s] = false;
                self.dive.grip_down[s] = true;
            }
        }
    }

    /// Exact `air_dive.lua:169-189` ground target scoring (`1.35..6.00 m` fresh, `1.25..6.30 m` locked, `|dz| <= 0.65`).
    pub fn ground_score_candidate(
        pos: [f32; 3],
        eye: [f32; 3],
        forward: [f32; 3],
        feet: [f32; 3],
        chest: [f32; 3],
        locked: bool,
    ) -> Option<(f32, f32)> {
        if !finite3(feet) || !finite3(chest) || !finite3(eye) || !finite3(forward) {
            return None;
        }
        if (feet[2] - pos[2]).abs() > 0.65 {
            return None;
        }
        let dist = (feet[0] - pos[0]).hypot(feet[1] - pos[1]);
        let (min_d, max_d) = if locked { (1.25, 6.30) } else { (1.35, 6.00) };
        if dist < min_d || dist > max_d {
            return None;
        }
        let gaze = norm3(forward);
        let to_chest = sub3(chest, eye);
        if len3(to_chest) < 1e-4 {
            return None;
        }
        let proj = dot3(to_chest, gaze);
        let sight = [
            chest[0],
            chest[1],
            (eye[2] + proj * gaze[2]).clamp(chest[2] - 0.45, chest[2] + 0.55),
        ];
        let aim = norm3(sub3(sight, eye));
        let align = dot3(gaze, aim);
        let need = if locked { 0.72 } else { 0.78 };
        if align < need {
            return None;
        }
        Some((align - 0.005 * dist, dist))
    }

    /// Exact `init.lua:2541-2588`: obstacle + floor clearance check for horizontal Ground Dash / Charged Leap.
    fn dash_path_clear(sq: &Handle, pos: [f32; 3], forward: [f32; 3], length: f32, free: bool) -> bool {
        if sq.is_null() || !finite3(pos) || !finite3(forward) || length <= 0.05 {
            return false;
        }
        let solid_ray = |from: [f32; 3], to: [f32; 3]| -> Option<TraceHit> {
            let mut tr = TraceHit::default();
            if raycast_group(sq, from, to, "Static", false, false, &mut tr) && finite3(tr.pos) {
                return Some(tr);
            }
            tr = TraceHit::default();
            if raycast_group(sq, from, to, "Interaction", true, false, &mut tr) && finite3(tr.pos) {
                return Some(tr);
            }
            None
        };
        for lift in [0.52f32, 1.15] {
            let from = [pos[0], pos[1], pos[2] + lift];
            let to = v3_add(from, v3_mul(forward, length));
            if solid_ray(from, to).is_some() {
                return false;
            }
        }
        let floor_at = |at: [f32; 3]| solid_ray([at[0], at[1], at[2] + 0.65], [at[0], at[1], at[2] - 1.15]);
        let cur = floor_at(pos);
        let ref_z = cur.as_ref().map_or(pos[2], |h| h.pos[2]);
        let steps: &[f32] = if length >= 1.4 { &[0.5, 1.0] } else { &[1.0] };
        for &f in steps {
            let probe = v3_add(pos, v3_mul(forward, length * f));
            match floor_at(probe) {
                None => {
                    if cur.is_some() || free {
                        return false;
                    }
                }
                Some(landing) => {
                    if landing.normal[2] < 0.45 {
                        return false;
                    }
                    let dz = landing.pos[2] - ref_z;
                    if dz < -0.78 || dz > 0.58 {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn ground_path(sq: &Handle, pos: [f32; 3], target_feet: [f32; 3]) -> Option<([f32; 3], f32)> {
        let mut delta = sub3(target_feet, pos);
        if delta[2].abs() > 0.65 {
            return None;
        }
        delta[2] = 0.0;
        let dist = len3(delta);
        if dist < 1e-4 || dist > 6.30 {
            return None;
        }
        let dir = v3_mul(delta, 1.0 / dist);
        let travel = (dist - 0.90).max(0.0);
        if !Self::dash_path_clear(sq, pos, dir, travel, false) {
            return None;
        }
        Some(([dir[0] * travel, dir[1] * travel, 0.0], dist))
    }

    fn scan_ground_target(
        &self,
        player: &Handle,
        sq: &Handle,
        player_pos: [f32; 3],
        head_pos: [f32; 3],
        head_fwd: [f32; 3],
        now: f64,
    ) -> Option<LockedTarget> {
        let prior_key = self.dive.locked.as_ref().map(|l| l.key);
        let mut best: Option<(f32, LockedTarget)> = None;
        for npc in crate::mechanics::melee::npcs(player, 6.5) {
            if !Self::npc_eligible_for_dive(player, &npc) {
                continue;
            }
            let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]) else {
                continue;
            };
            let feet = [tp[0], tp[1], tp[2]];
            let chest = [feet[0], feet[1], feet[2] + 1.10];
            let Some((mut score, dist)) =
                Self::ground_score_candidate(player_pos, head_pos, head_fwd, feet, chest, false)
            else {
                continue;
            };
            let key = crate::mechanics::melee::entity_id(&npc);
            if prior_key == Some(key) {
                score += 0.12;
            }
            if best.as_ref().is_none_or(|(bs, _)| score > *bs)
                && Self::climb_ray(sq, head_pos, chest, |_, _| true, true).is_none()
            {
                best = Some((
                    score,
                    LockedTarget {
                        actor: WeakHandle::from_handle(&npc),
                        key,
                        seen_at: now,
                        chest,
                        drop: dist,
                    },
                ));
            }
        }
        best.map(|(_, t)| t)
    }

    fn reserve_leap(&mut self, side: usize, paired: bool, button: LeapButton) {
        let other = 1 - side;
        match button {
            LeapButton::Grip => {
                self.dive.grip_owned[side] = true;
                if paired {
                    self.dive.grip_owned[other] = true;
                }
            }
            LeapButton::Trigger => {
                self.dive.trigger_owned[side] = true;
                self.dive.deferred_fold[side] = None;
                if paired {
                    self.dive.trigger_owned[other] = true;
                    self.dive.deferred_fold[other] = None;
                }
            }
        }
    }

    fn leap_button_held(&self, button: LeapButton, side: usize, paired: bool) -> bool {
        let other = 1 - side;
        match button {
            LeapButton::Grip => self.dive.grip_down[side] && (!paired || self.dive.grip_down[other]),
            LeapButton::Trigger => self.dive.trigger_down[side] && (!paired || self.dive.trigger_down[other]),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_ground_dash(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        deployed: [bool; 2],
        side: usize,
        paired: bool,
        actor: Option<(WeakHandle, u64)>,
        disp: [f32; 3],
        dist: f32,
        chest: Option<[f32; 3]>,
        now: f64,
    ) {
        let origin = self.dive.position;
        let goal = v3_add(origin, disp);
        if !ct::begin_ground_dash(Vec3::from_arr(origin), Vec3::from_arr(goal), side) {
            return;
        }
        self.dive.contacts_until = now + LEAP_CONTACT_GRACE;
        let (act_wh, key, free) = match actor {
            Some((wh, k)) => (wh, k, false),
            None => (WeakHandle::null(), 0, true),
        };
        self.dive.active = Some(ActiveDive {
            actor: act_wh,
            key,
            started_at: now,
            last_chest: chest.unwrap_or(goal),
            deployed_mask: deployed,
            side,
            native_weapon: !weapon.is_null(),
            ground: true,
            free,
            origin,
            distance: dist,
            last_support: now,
        });
        self.dive_count += 1;
        // Exact `world_combat.reds:1275-1277`: `PlayerStaminaHelpers.ModifyStaminaBasedOnLeapAttackDistance(player, true, dist, 5.0)`.
        rt::static_call(
            "PlayerStaminaHelpers",
            "ModifyStaminaBasedOnLeapAttackDistance",
            &[A::H(player), A::B(true), A::N(f64::from(dist)), A::N(5.0)],
        );
        play_sound(player, "w_cyb_mantis_whoosh_fast");
        play_haptic(if side == 0 { 1 } else { 2 }, 0.58, 48.0);
        if paired {
            play_haptic(if side == 0 { 2 } else { 1 }, 0.58, 48.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_ground_leap(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        sq: &Handle,
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        deployed: [bool; 2],
        leap_enabled: bool,
        allow_grip_dash: bool,
        hybrid_active: bool,
        now: f64,
    ) {
        let pos = self.dive.position;
        let raw_hands: [Option<[f32; 3]>; 2] = [0usize, 1].map(|s| {
            if !deployed[s] {
                return None;
            }
            let v = unsafe { cvr_rig::vrik::hand_body::hand_raw_world(s != 0) };
            (v[3] >= 0.5 && finite3([v[0], v[1], v[2]])).then_some([v[0], v[1], v[2]])
        });
        let wrist_of = |s: usize| -> Option<[f32; 3]> {
            raw_hands[s].or_else(|| blades[s].map(|b| b.base))
        };

        let cur = self.dive.seek.take();
        let onset = self.dive.onset.take();

        let (side, btn, solo) = if let Some(ref st) = cur {
            (st.side, st.button, st.solo)
        } else {
            let trig_side = (0..2).find(|&s| {
                deployed[s] && self.dive.trigger_edge[s] && (!deployed[1 - s] || self.dive.trigger_down[1 - s])
            });
            if let Some(s) = trig_side {
                (s, LeapButton::Trigger, false)
            } else if allow_grip_dash {
                if let Some(s) = (0..2).find(|&s| deployed[s] && self.dive.grip_pressed[s]) {
                    (s, LeapButton::Grip, true)
                } else if let Some(on) = onset.filter(|on| {
                    on.button == LeapButton::Trigger
                        && self.dive.trigger_down[on.side]
                        && !self.dive.trigger_down[1 - on.side]
                        && now - on.at >= LEAP_STAGGER_WINDOW
                        && self.dive.deferred_fold[on.side].is_none()
                }) {
                    (on.side, LeapButton::Trigger, true)
                } else {
                    // Record pre-trigger hand history & track staggered dual-trigger onset (`air_dive.lua:758-769`).
                    if leap_enabled && self.dive.grounded && finite3(pos) {
                        while self.dive.pre_hands.len() >= 16
                            || self.dive.pre_hands.front().is_some_and(|p| now - p.at > LEAP_STAGGER_WINDOW + 0.04)
                        {
                            self.dive.pre_hands.pop_front();
                        }
                        self.dive.pre_hands.push_back(PreHandSample { at: now, body: pos, hands: raw_hands });
                        if deployed[0] && deployed[1] {
                            if self.dive.trigger_edge[0] || self.dive.trigger_edge[1] {
                                self.dive.onset = Some(LeapOnset {
                                    at: now,
                                    side: if self.dive.trigger_edge[0] { 0 } else { 1 },
                                    button: LeapButton::Trigger,
                                });
                            } else if let Some(on) = onset {
                                if self.dive.trigger_down[on.side] && now - on.at < LEAP_STAGGER_WINDOW {
                                    self.dive.onset = Some(on);
                                }
                            }
                        }
                    }
                    return;
                }
            } else {
                return;
            }
        };

        if !leap_enabled || !deployed[side] || !self.dive.grounded || !finite3(pos) || now < self.dive.cooldown_until {
            return;
        }
        let other = 1 - side;
        let paired = !solo && !hybrid_active && btn == LeapButton::Trigger && deployed[other];
        if cur.as_ref().is_some_and(|st| st.paired != paired) {
            return;
        }
        let gaze = snap.head_fwd;
        let aim_flat = [gaze[0], gaze[1], 0.0];
        let aim = (len3(aim_flat) > 1e-4).then(|| norm3(aim_flat));

        // Button released -> fire armed charge (`air_dive.lua:791-817`)!
        if !self.leap_button_held(btn, side, paired) {
            let Some(st) = cur else { return };
            if !st.armed || now - st.start > 4.5 || now < st.start {
                return;
            }
            if let Some((ref wh, key)) = st.actor {
                let actor = wh.lock();
                if !actor.is_null() && Self::npc_eligible_for_dive(player, &actor) {
                    if let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&actor, "GetWorldPosition", &[]) {
                        let feet = [tp[0], tp[1], tp[2]];
                        let chest = [feet[0], feet[1], feet[2] + 1.10];
                        if Self::ground_score_candidate(pos, snap.head_world, gaze, feet, chest, true).is_some()
                            && Self::climb_ray(sq, snap.head_world, chest, |_, _| true, true).is_none()
                        {
                            if let Some((disp, dist)) = Self::ground_path(sq, pos, feet) {
                                self.launch_ground_dash(
                                    player,
                                    weapon,
                                    deployed,
                                    side,
                                    paired,
                                    Some((wh.clone(), key)),
                                    disp,
                                    dist,
                                    Some(chest),
                                    now,
                                );
                                return;
                            }
                        }
                    }
                }
                return;
            }
            if let Some(found) = self.scan_ground_target(player, sq, pos, snap.head_world, gaze, now) {
                let a = found.actor.lock();
                if let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&a, "GetWorldPosition", &[]) {
                    let feet = [tp[0], tp[1], tp[2]];
                    if let Some((disp, dist)) = Self::ground_path(sq, pos, feet) {
                        self.launch_ground_dash(
                            player,
                            weapon,
                            deployed,
                            side,
                            paired,
                            Some((found.actor, found.key)),
                            disp,
                            dist,
                            Some(found.chest),
                            now,
                        );
                        return;
                    }
                }
            }
            // Free ground dash fallback (`LEAP_FREE_FALLBACKS = [1.60, 1.25, 0.90]`).
            if finite3(gaze) && gaze[2].abs() < 0.88 {
                if let Some(a_dir) = aim {
                    for &d in &LEAP_FREE_FALLBACKS {
                        if Self::dash_path_clear(sq, pos, a_dir, d, true) {
                            self.launch_ground_dash(
                                player,
                                weapon,
                                deployed,
                                side,
                                paired,
                                None,
                                v3_mul(a_dir, d),
                                d,
                                None,
                                now,
                            );
                            return;
                        }
                    }
                }
            }
            return;
        }

        // Initialize seeking state & seed from `pre_hands` (`air_dive.lua:820-860`).
        let mut st = cur.unwrap_or_else(|| {
            let start_at = onset
                .filter(|_| solo && btn == LeapButton::Trigger)
                .map_or(now, |on| on.at);
            let mut s = LeapSeekOrCharge {
                side,
                start: start_at,
                at: now,
                next_scan: now,
                paired,
                solo,
                button: btn,
                armed: false,
                using_raw: raw_hands[side].is_some(),
                first: HandImpulseTrack::default(),
                other: HandImpulseTrack::default(),
                forward_until: None,
                second_until: None,
                actor: None,
            };
            if let Some(a_dir) = aim {
                let since = onset
                    .filter(|on| paired && on.side == other && now > on.at && now - on.at <= LEAP_STAGGER_WINDOW)
                    .map_or(now - LEAP_PRE_WINDOW, |on| on.at);
                for sample in &self.dive.pre_hands {
                    if sample.at >= since - 1e-4 && sample.at < now {
                        if let Some(a) = sample.hands[side] {
                            let b = if paired { sample.hands[other] } else { None };
                            if !paired || b.is_some() {
                                s.record_impulse(sub3(a, sample.body), b.map(|v| sub3(v, sample.body)), a_dir, sample.at);
                            }
                        }
                    }
                }
            }
            s
        });

        let limit = if st.armed { 4.5 } else { LEAP_SEARCH_TIME };
        if now - st.start > limit || now < st.start {
            return;
        }
        let (Some(w_a), Some(a_dir)) = (wrist_of(side), aim) else {
            self.dive.seek = Some(st);
            return;
        };
        let w_b = if paired { wrist_of(other) } else { None };
        if paired && w_b.is_none() {
            self.dive.seek = Some(st);
            return;
        }
        st.record_impulse(sub3(w_a, pos), w_b.map(|b| sub3(b, pos)), a_dir, now);

        // Arm charge hold (`CHARGE_HOLD = 0.28 s` / `GRIP_CHARGE_HOLD = 0.24 s`).
        let hold = if st.button == LeapButton::Grip { LEAP_GRIP_CHARGE_HOLD } else { LEAP_CHARGE_HOLD };
        if !st.armed && now - st.start >= hold {
            st.armed = true;
            self.reserve_leap(side, paired, btn);
            let (amp, ms) = if st.actor.is_some() { (0.44, 34.0) } else { (0.34, 28.0) };
            play_haptic(if side == 0 { 1 } else { 2 }, amp, ms);
            if paired || (btn == LeapButton::Grip && self.dive.grip_down[other]) {
                play_haptic(if other == 0 { 1 } else { 2 }, amp, ms);
            }
        }
        if st.pushed(now) {
            self.reserve_leap(side, paired, btn);
        }

        // Scan target if not yet locked (`air_dive.lua:875-898`).
        if st.actor.is_none() && (now >= st.next_scan || st.pushed(now)) {
            if let Some(found) = self.scan_ground_target(player, sq, pos, snap.head_world, gaze, now) {
                st.actor = Some((found.actor, found.key));
                self.reserve_leap(side, paired, btn);
                play_haptic(if side == 0 { 1 } else { 2 }, 0.28, 24.0);
                if paired {
                    play_haptic(if other == 0 { 1 } else { 2 }, 0.28, 24.0);
                }
            } else if st.pushed(now) {
                if finite3(gaze) && gaze[2].abs() < 0.88 {
                    for &d in &LEAP_FREE_FALLBACKS {
                        if Self::dash_path_clear(sq, pos, a_dir, d, true) {
                            self.launch_ground_dash(
                                player,
                                weapon,
                                deployed,
                                side,
                                paired,
                                None,
                                v3_mul(a_dir, d),
                                d,
                                None,
                                now,
                            );
                            return;
                        }
                    }
                }
                return;
            } else {
                st.next_scan = now + 0.06;
            }
        }

        // If locked and pushed forward -> launch targeted Charged Leap immediately!
        if let Some((ref wh, key)) = st.actor {
            let actor = wh.lock();
            if actor.is_null() || !Self::npc_eligible_for_dive(player, &actor) {
                return;
            }
            if let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&actor, "GetWorldPosition", &[]) {
                let feet = [tp[0], tp[1], tp[2]];
                let chest = [feet[0], feet[1], feet[2] + 1.10];
                if Self::ground_score_candidate(pos, snap.head_world, gaze, feet, chest, true).is_none()
                    || Self::climb_ray(sq, snap.head_world, chest, |_, _| true, true).is_some()
                {
                    return;
                }
                if st.pushed(now) {
                    if let Some((disp, dist)) = Self::ground_path(sq, pos, feet) {
                        self.launch_ground_dash(
                            player,
                            weapon,
                            deployed,
                            side,
                            paired,
                            Some((wh.clone(), key)),
                            disp,
                            dist,
                            Some(chest),
                            now,
                        );
                    }
                    return;
                }
            }
        }
        self.dive.seek = Some(st);
    }

    fn dive_landing_goal(player_pos: [f32; 3], target_pos: [f32; 3]) -> [f32; 3] {
        let dx = target_pos[0] - player_pos[0];
        let dy = target_pos[1] - player_pos[1];
        let horiz = dx.hypot(dy);
        let (gx, gy) = if horiz > DIVE_LAND_GAP {
            let scale = (horiz - DIVE_LAND_GAP) / horiz;
            (player_pos[0] + dx * scale, player_pos[1] + dy * scale)
        } else if horiz > 0.05 {
            let back = (DIVE_LAND_GAP - horiz).min(0.35);
            (player_pos[0] - (dx / horiz) * back, player_pos[1] - (dy / horiz) * back)
        } else {
            (target_pos[0], target_pos[1])
        };
        [gx, gy, target_pos[2] + 0.04]
    }

    fn dive_score_candidate(
        player_pos: [f32; 3],
        head_pos: [f32; 3],
        head_fwd: [f32; 3],
        target_feet: [f32; 3],
        support_z: f32,
    ) -> Option<(f32, f32, [f32; 3])> {
        if support_z - target_feet[2] < DIVE_MIN_SUPPORT_DROP {
            return None;
        }
        let drop = player_pos[2] - target_feet[2];
        if !(DIVE_MIN_DROP..=DIVE_MAX_DROP).contains(&drop) {
            return None;
        }
        let horiz = (target_feet[0] - player_pos[0]).hypot(target_feet[1] - player_pos[1]);
        let reach = DIVE_MAX_HORIZ.min(DIVE_SHALLOW_REACH + (drop - DIVE_MIN_DROP) * 1.25);
        if horiz < DIVE_MIN_HORIZ || horiz > reach {
            return None;
        }
        let chest = [target_feet[0], target_feet[1], target_feet[2] + 1.10];
        let to = sub3(chest, head_pos);
        let dist3d = len3(to);
        if dist3d < 1e-4 {
            return None;
        }
        let align = dot3(norm3(head_fwd), v3_mul(to, 1.0 / dist3d));
        if align < DIVE_MIN_AIM_DOT {
            return None;
        }
        Some((align * 2.0 - dist3d * 0.05, drop, chest))
    }

    fn npc_eligible_for_dive(player: &Handle, npc: &Handle) -> bool {
        if npc.is_null() || !r::is_a(npc, "NPCPuppet") || !r::b(npc, "IsHumanoid", &[]) {
            return false;
        }
        if r::b(npc, "IsDead", &[]) || !r::b(npc, "IsActive", &[]) {
            return false;
        }
        if r::b(npc, "IsIncapacitated", &[]) || r::b(npc, "IsRagdolling", &[]) {
            return false;
        }
        // Exclude mirror/cutscene player doubles (`air_dive.lua:147`).
        let tid = r::id(npc, "GetRecordID", &[]);
        if tid != 0 {
            if let Some(rec) = crate::mechanics::belt::record_name(tid) {
                let low = rec.to_ascii_lowercase();
                if low.contains("q110_tpp_male_v") || low.contains("q110_tpp_female_v") || low.contains("johnny_mirror") {
                    return false;
                }
            }
        }
        let hostile = r::ev("EAIAttitude", "AIA_Hostile");
        rt::static_call("GameObject", "GetAttitudeTowards", &[A::H(npc), A::H(player)])
            .and_then(|o| Val::of(&o).num())
            .is_some_and(|att| (att - hostile).abs() < 0.5)
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_air_dive(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        sq: &Handle,
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        deploy_ready: [bool; 2],
        enabled: bool,
        leap_enabled: bool,
        allow_grip_dash: bool,
        hybrid_active: bool,
        now: f64,
        dive_blood_out: &mut [f32; 2],
    ) {
        if !enabled && !leap_enabled {
            if self.dive.active.is_some() {
                let was_ground = self.dive.active.as_ref().is_some_and(|a| a.ground);
                ct::cancel_air_dive();
                self.dive.active = None;
                if !was_ground {
                    self.dive.no_fall_until = self.dive.no_fall_until.max(now + 0.45);
                }
                self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
            }
            self.dive.locked = None;
            self.dive.seek = None;
            self.dive.onset = None;
            self.dive.deferred_fold = [None, None];
            self.dive.gesture = [None, None];
            return;
        }

        let deployed = [
            blades[0].is_some() && (deploy_ready[0] || blades[0].is_some_and(|b| b.is_hybrid || b.is_katana || b.is_knife)),
            blades[1].is_some() && (deploy_ready[1] || blades[1].is_some_and(|b| b.is_hybrid || b.is_katana || b.is_knife)),
        ];
        let any_blade = deployed[0] || deployed[1];
        let player_pos = self.dive.position;

        // 1. Track active AirDive OR Ground Dash (`air_dive.lua:923-1045`).
        if let Some(ref mut act) = self.dive.active {
            let is_ground = act.ground;
            let is_free = act.free;
            let act_side = act.side;
            let act_origin = act.origin;
            let act_dist = act.distance;
            if act.native_weapon != (!weapon.is_null())
                || !any_blade
                || !finite3(player_pos)
                || now - act.started_at > DIVE_TIMEOUT
                || (is_ground && (!leap_enabled || !deployed[act_side]))
            {
                ct::cancel_air_dive();
                self.dive.active = None;
                if !is_ground {
                    self.dive.no_fall_until = self.dive.no_fall_until.max(now + 0.45);
                }
                self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                return;
            }
            self.dive.contacts_until = now + LEAP_CONTACT_GRACE;

            if is_ground {
                let shift = sub3(player_pos, act_origin);
                if len3(shift) > 5.80 {
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                    return;
                }
                if self.dive.grounded {
                    act.last_support = now;
                } else {
                    let supported = Self::climb_grounded(sq, player);
                    if supported {
                        act.last_support = now;
                    }
                    if !self.dive.airborne
                        || shift[2] < -0.25
                        || shift[2] > 0.45
                        || (!supported && (shift[2].abs() > 0.085 || now - act.last_support > 0.075))
                    {
                        ct::cancel_air_dive();
                        self.dive.active = None;
                        self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                        return;
                    }
                }
                if is_free {
                    if len3(shift) > act_dist + 0.28 || shift[2] < -0.30 || shift[2] > 0.55 {
                        ct::cancel_air_dive();
                        self.dive.active = None;
                        self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                        return;
                    }
                    let phase = ct::keep_approach_alive(None);
                    if phase != ApproachPhase::Moving {
                        ct::cancel_air_dive();
                        self.dive.active = None;
                        self.dive.cooldown_until = now + DIVE_COOLDOWN;
                    }
                    return;
                }
                let actor = act.actor.lock();
                if actor.is_null() || !Self::npc_eligible_for_dive(player, &actor) {
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                    return;
                }
                let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&actor, "GetWorldPosition", &[]) else {
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    return;
                };
                let t_pos = [tp[0], tp[1], tp[2]];
                act.last_chest = [t_pos[0], t_pos[1], t_pos[2] + 1.10];
                let Some((disp, dist)) = Self::ground_path(sq, player_pos, t_pos) else {
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                    return;
                };
                let goal = v3_add(player_pos, disp);
                let phase = ct::keep_approach_alive(Some(Vec3::from_arr(goal)));
                if dist <= 1.00 || (phase == ApproachPhase::Arrived && dist <= 1.17) {
                    let chest = act.last_chest;
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    self.dive.locked = None;
                    self.dive.cooldown_until = now + DIVE_COOLDOWN;
                    if fire_dive_or_leap_attack(player, weapon, &actor, chest, false, now) {
                        play_haptic(if act_side == 0 { 1 } else { 2 }, 0.94, 90.0);
                        dive_blood_out[act_side] += 0.55;
                        let dir = norm3(sub3(t_pos, player_pos));
                        super::posture::trigger_stumble(&actor, dir);
                    }
                    return;
                }
                if phase == ApproachPhase::Blocked || phase == ApproachPhase::Idle || phase == ApproachPhase::Arrived {
                    ct::cancel_air_dive();
                    self.dive.active = None;
                    self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                }
                return;
            }

            // Airborne AirDive follow
            let actor = act.actor.lock();
            if actor.is_null() || r::b(&actor, "IsDead", &[]) || !r::b(&actor, "IsActive", &[]) {
                ct::cancel_air_dive();
                self.dive.active = None;
                self.dive.no_fall_until = self.dive.no_fall_until.max(now + 0.45);
                self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
                return;
            }
            let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&actor, "GetWorldPosition", &[]) else {
                ct::cancel_air_dive();
                self.dive.active = None;
                return;
            };
            let t_pos = [tp[0], tp[1], tp[2]];
            act.last_chest = [t_pos[0], t_pos[1], t_pos[2] + 1.10];
            let horiz = (t_pos[0] - player_pos[0]).hypot(t_pos[1] - player_pos[1]);
            let dz = (player_pos[2] - t_pos[2]).abs();
            let goal = Self::dive_landing_goal(player_pos, t_pos);
            let phase = ct::keep_air_dive_alive(Some(Vec3::from_arr(goal)));
            if (horiz <= DIVE_ARRIVE_HORIZ && dz <= DIVE_ARRIVE_VERT) || phase == ApproachPhase::Arrived {
                let chest = act.last_chest;
                let mask = act.deployed_mask;
                ct::cancel_air_dive();
                self.dive.active = None;
                self.dive.locked = None;
                self.dive.no_fall_until = self.dive.no_fall_until.max(now + DIVE_POST_FALL_GRACE);
                self.dive.cooldown_until = now + DIVE_COOLDOWN;
                if fire_dive_or_leap_attack(player, weapon, &actor, chest, true, now) {
                    let dir = norm3(sub3(t_pos, player_pos));
                    super::posture::trigger_stumble(&actor, dir);
                }
                for s in 0..2 {
                    if mask[s] {
                        play_haptic(if s == 0 { 1 } else { 2 }, 0.95, 110.0);
                        dive_blood_out[s] += 0.75;
                    }
                }
                play_sound(player, "w_cyb_finisher_mantis01_hit_final");
                return;
            }
            if phase == ApproachPhase::Blocked || phase == ApproachPhase::Idle {
                ct::cancel_air_dive();
                self.dive.active = None;
                self.dive.no_fall_until = self.dive.no_fall_until.max(now + 0.45);
                self.dive.cooldown_until = self.dive.cooldown_until.max(now + 0.40);
            }
            return;
        }

        // 1b. Grounded -> run Ground Dash / Charged Leap state machine (`air_dive.lua:1049-1067`).
        if self.dive.airborne
            && !self.dive.grounded
            && leap_enabled
            && (self.dive.seek.is_some() || (self.dive.was_grounded && (self.dive.trigger_edge[0] || self.dive.trigger_edge[1])))
            && self.dive.support_z.is_some_and(|sz| (player_pos[2] - sz).abs() <= 0.10)
            && Self::climb_grounded(sq, player)
        {
            self.dive.grounded = true;
        }
        if self.dive.grounded {
            if snap.valid {
                self.tick_ground_leap(
                    player,
                    weapon,
                    sq,
                    snap,
                    blades,
                    deployed,
                    leap_enabled,
                    allow_grip_dash,
                    hybrid_active,
                    now,
                );
            }
            return;
        }
        self.dive.onset = None;
        self.dive.pre_hands.clear();
        self.dive.seek = None;

        if !enabled {
            self.dive.locked = None;
            self.dive.gesture = [None, None];
            return;
        }

        // 2. Airborne aim & target lock (`air_dive.lua:1068-1180`).
        let Some(support_z) = self.dive.support_z else {
            self.dive.locked = None;
            return;
        };
        if !self.dive.airborne || !any_blade || now < self.dive.cooldown_until || !snap.valid {
            self.dive.locked = None;
            self.dive.gesture = [None, None];
            return;
        }

        let prior_key = self.dive.locked.as_ref().map(|l| l.key);
        let any_pressed = (deployed[0] && self.dive.grip_pressed[0]) || (deployed[1] && self.dive.grip_pressed[1]);
        if now - self.dive.scan_at >= 0.085 || (prior_key.is_none() && any_pressed) {
            self.dive.scan_at = now;
            let mut best: Option<(f32, LockedTarget)> = None;
            for npc in crate::mechanics::melee::npcs(player, DIVE_SCAN_RANGE as f64) {
                if !Self::npc_eligible_for_dive(player, &npc) {
                    continue;
                }
                let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]) else {
                    continue;
                };
                let feet = [tp[0], tp[1], tp[2]];
                let Some((mut score, drop, chest)) =
                    Self::dive_score_candidate(player_pos, snap.head_world, snap.head_fwd, feet, support_z)
                else {
                    continue;
                };
                let key = crate::mechanics::melee::entity_id(&npc);
                if prior_key == Some(key) {
                    score += 0.12;
                }
                if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                    // LOS check (`Static` ray between head and target chest).
                    let clear = Self::climb_ray(sq, snap.head_world, chest, |_, _| true, false).is_none();
                    if clear {
                        best = Some((
                            score,
                            LockedTarget {
                                actor: WeakHandle::from_handle(&npc),
                                key,
                                seen_at: now,
                                chest,
                                drop,
                            },
                        ));
                    }
                }
            }
            if let Some((_, found)) = best {
                let is_new = prior_key != Some(found.key);
                self.dive.locked = Some(found);
                if is_new {
                    for s in 0..2 {
                        if deployed[s] {
                            play_haptic(if s == 0 { 1 } else { 2 }, 0.22, 22.0);
                        }
                    }
                }
            } else if let Some(ref l) = self.dive.locked {
                let a = l.actor.lock();
                if now - l.seen_at > DIVE_LOCK_HOLD || !Self::npc_eligible_for_dive(player, &a) {
                    self.dive.locked = None;
                }
            }
        }

        let Some(ref mut locked) = self.dive.locked else {
            for s in 0..2 {
                self.dive.gesture[s] = None;
                if deployed[s] && self.dive.grip_pressed[s] {
                    self.dive.early_grip[s] = Some(now);
                }
            }
            return;
        };

        let actor = locked.actor.lock();
        if actor.is_null() || !Self::npc_eligible_for_dive(player, &actor) {
            self.dive.locked = None;
            return;
        }
        let Ok(tp) = crate::mechanics::belt::m::<[f32; 4]>(&actor, "GetWorldPosition", &[]) else {
            return;
        };
        let t_pos = [tp[0], tp[1], tp[2]];
        let live_chest = [t_pos[0], t_pos[1], t_pos[2] + 1.10];
        locked.chest = live_chest;
        let lock_key = locked.key;
        let _drop = locked.drop;

        // Trigger A: grip-press with blade aimed at chest (`dot >= 0.60`, `PRESS_WINDOW = 0.14s`).
        let mut trig_side: Option<usize> = None;
        for s in 0..2 {
            let early = self.dive.early_grip[s].take();
            let pressed = (self.dive.grip_pressed[s] && (prior_key.is_none() || prior_key == Some(lock_key)))
                || early.is_some_and(|t| now >= t && now - t <= DIVE_PRESS_WINDOW);
            if pressed && deployed[s] {
                if let Some(b) = blades[s] {
                    let axis = norm3(sub3(b.tip, b.base));
                    let to = norm3(sub3(live_chest, b.base));
                    if dot3(axis, to) >= DIVE_GRIP_POINT_DOT {
                        trig_side = Some(s);
                        break;
                    }
                }
            }
        }

        // Trigger B: downward plunge gesture (`air_dive.lua:459-496`).
        if trig_side.is_none() && (!deployed[0] || self.dive.grip_free[0]) && (!deployed[1] || self.dive.grip_free[1]) {
            for s in 0..2 {
                let old = self.dive.gesture[s].take();
                if !(deployed[s] && self.dive.grip_free[s]) {
                    continue;
                }
                let Some(b) = blades[s] else { continue };
                let hand_pt = if snap.hand_valid[s] { snap.hand_world_pos[s] } else { b.base };
                let cur = PlungeSample {
                    at: now,
                    key: lock_key,
                    hand_rel: sub3(hand_pt, player_pos),
                    tip_rel: sub3(b.tip, player_pos),
                    start: None,
                    travel: 0.0,
                    down: 0.0,
                };
                self.dive.gesture[s] = Some(cur);
                if let Some(o) = old {
                    let dt_g = (now - o.at) as f32;
                    let to = norm3(sub3(live_chest, b.base));
                    let axis = norm3(sub3(b.tip, b.base));
                    if o.key == lock_key && dt_g > 0.001 && dt_g <= 0.10 && dot3(axis, to) >= DIVE_GRIP_POINT_DOT {
                        let mv = sub3(cur.hand_rel, o.hand_rel);
                        let travel = len3(mv);
                        let spd = travel / dt_g;
                        let advance = dot3(sub3(cur.tip_rel, o.tip_rel), to);
                        if travel > 1e-4
                            && spd >= DIVE_GESTURE_SPEED
                            && spd <= 10.0
                            && travel < 0.30
                            && dot3(v3_mul(mv, 1.0 / travel), to) >= 0.55
                            && advance > 0.002
                            && mv[2] < -0.002
                        {
                            let keep = o.start.is_some_and(|st| now - st <= DIVE_GESTURE_WINDOW);
                            let total_travel = (if keep { o.travel } else { 0.0 }) + dot3(mv, to);
                            let total_down = (if keep { o.down } else { 0.0 }) - mv[2];
                            let coherent = advance >= 0.085 && advance <= 0.32 && (advance - total_travel).abs() <= 0.09;
                            if let Some(ref mut slot) = self.dive.gesture[s] {
                                slot.start = if keep { o.start } else { Some(o.at) };
                                slot.travel = total_travel;
                                slot.down = total_down;
                            }
                            if (keep || coherent) && total_travel >= DIVE_GESTURE_TRAVEL && total_down >= 0.035 {
                                trig_side = Some(s);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let Some(side) = trig_side else { return };
        self.dive.gesture = [None, None];
        let goal = Self::dive_landing_goal(player_pos, t_pos);
        if ct::begin_air_dive(Vec3::from_arr(player_pos), Vec3::from_arr(goal)) {
            self.dive.contacts_until = now + LEAP_CONTACT_GRACE;
            self.dive.active = Some(ActiveDive {
                actor: WeakHandle::from_handle(&actor),
                key: lock_key,
                started_at: now,
                last_chest: live_chest,
                deployed_mask: deployed,
                side,
                native_weapon: !weapon.is_null(),
                ground: false,
                free: false,
                origin: player_pos,
                distance: len3(sub3(goal, player_pos)),
                last_support: now,
            });
            self.dive.no_fall_until = now + 1.50;
            self.dive_count += 1;
            play_sound(player, "w_cyb_mantis_whoosh_fast");
            play_haptic(if side == 0 { 1 } else { 2 }, 0.45, 32.0);
        }
    }
}

#[inline]
fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn finite4(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

/// Exact `world_combat.reds:1343-1404` (`PCOMantisLeapImpact` / `PCOMantisAirDiveImpact`).
fn fire_dive_or_leap_attack(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    hit_pos: [f32; 3],
    plunge: bool,
    now: f64,
) -> bool {
    if target.is_null() || r::b(target, "IsDead", &[]) {
        return false;
    }
    let rec = if !weapon.is_null() {
        let mut att = rt::obj(weapon, "GetAttack", &[A::Name(CName::hashed("MeleeStrongAttack0").0)]);
        if att.is_null() {
            att = rt::obj(weapon, "GetAttack", &[A::Name(CName::hashed("MeleeComboAttack0").0)]);
        }
        if att.is_null() {
            att = rt::obj(weapon, "GetCurrentAttack", &[]);
        }
        if !att.is_null() {
            rt::obj(&att, "GetRecord", &[])
        } else {
            super::hybrid::pick_arms_attack_record(player, true)
        }
    } else {
        super::hybrid::pick_arms_attack_record(player, true)
    };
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
    if !weapon.is_null() {
        r::set_h(&cv, "weapon", weapon);
    }
    let attack = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&attack, "Attack_GameEffect") {
        return false;
    }
    register_dive_attack(attack.instance as usize, crate::mechanics::melee::entity_id(target), now);
    let stat_mods_owned = super::get_attack_stat_mod_list(&attack);
    let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
    if effect.is_null() {
        return false;
    }
    let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else {
        return false;
    };
    let defs = super::effect_shared_defs();
    if defs.is_null() {
        return false;
    }
    let p_pos = crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[])
        .map(|p| [p[0], p[1], p[2]])
        .unwrap_or([0.0; 3]);
    let t_pos = crate::mechanics::belt::m::<[f32; 4]>(target, "GetWorldPosition", &[])
        .map(|p| [p[0], p[1], p[2]])
        .unwrap_or(hit_pos);
    let mut raw_dir = sub3(t_pos, p_pos);
    raw_dir[2] = if plunge { -0.35 } else { 0.0 };
    let dir = if len3(raw_dir) > 0.05 { norm3(raw_dir) } else { [0.0, 1.0, 0.0] };
    let sweep_start = v3_add(hit_pos, v3_mul(dir, -0.24));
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
    super::ed_set_vec4(sptr, &defs, "box", [0.45, 0.45, 0.45, 0.0]);
    super::ed_set_f32(sptr, &defs, "duration", 0.08);
    super::ed_set_vec4(sptr, &defs, "position", [sweep_start[0], sweep_start[1], sweep_start[2], 1.0]);
    super::ed_set_quat_from_dir(sptr, &defs, "rotation", dir);
    super::ed_set_vec4(sptr, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
    super::ed_set_f32(sptr, &defs, "range", 0.90);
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

// ------------------------------------------------------------------ Script Hooks (`OnAction`, `LocomotionAir`, `FallEvents`)

/// `PlayerPuppet.OnAction` (After): exact 1-to-1 port of `init.lua:8701-8728` capturing
/// `Dodge*` (0.38s fold protection), `Jump` (0.14s pending window, 0.10s debounce), and `MoveX`/`MoveY`.
pub fn on_player_action(call: &mut Call) {
    let action = rt::listener_arg(call, 0);
    if action.is_null() {
        return;
    }
    let name_hash = rt::listener_name(action);
    if name_hash == 0 {
        return;
    }
    let now = crate::mechanics::melee::real_time();
    if name_hash == CName::hashed("MoveX").0 || name_hash == CName::hashed("MoveY").0 {
        if let Some(val) = rt::listener_static(false, "GetValue", action)
            .and_then(|o| Val::of(&o).num())
            .map(|v| (v as f32).clamp(-1.0, 1.0))
        {
            if val.is_finite() {
                if let Ok(mut a) = ACTION_INPUT.lock() {
                    if name_hash == CName::hashed("MoveX").0 {
                        a.move_x = (val, now);
                    } else {
                        a.move_y = (val, now);
                    }
                }
            }
        }
        return;
    }
    if name_hash == CName::hashed("Jump").0 {
        let just_pressed = rt::listener_static(false, "IsButtonJustPressed", action)
            .is_some_and(|o| Val::of(&o).bool());
        if just_pressed {
            if let Ok(mut a) = ACTION_INPUT.lock() {
                if now - a.jump_last >= 0.10 {
                    a.jump_pending = Some(now);
                    a.jump_last = now;
                }
            }
        }
        return;
    }
    if name_hash == CName::hashed("Dodge").0
        || name_hash == CName::hashed("DodgeForward").0
        || name_hash == CName::hashed("DodgeBack").0
        || name_hash == CName::hashed("DodgeLeft").0
        || name_hash == CName::hashed("DodgeRight").0
    {
        if let Ok(mut a) = ACTION_INPUT.lock() {
            a.dodge_until = now + 0.38;
        }
    }
}

/// `LocomotionAirEvents.OnUpdate` (Override):
/// 1. Resets `currentNumberOfJumps = 1` on wall-jump / backflip so the player gets a fresh air jump.
/// 2. Suppresses fall wind/VFX and landing impact speed while wall-clinging, wall-sliding, wall-running, or diving.
pub fn on_locomotion_air_update(call: &mut Call) {
    let sc = call.arg_handle(1);
    let si = call.arg_handle(2);
    if WALL_AIR_RESET.swap(false, Ordering::AcqRel) && !sc.is_null() {
        rt::call(&sc, "SetPermanentIntParameter", &[A::Name(CName::hashed("currentNumberOfJumps").0), A::N(1.0), A::B(true)]);
    }
    if NO_FALL_FX.load(Ordering::Acquire) && !sc.is_null() && !si.is_null() {
        let this = call.this();
        r::hset(&this, "m_resetFallingParametersOnExit", 1.0);
        rt::call(&this, "ResetFallingParameters", &[A::H(&sc)]);
        rt::call(&sc, "SetPermanentFloatParameter", &[A::Name(CName::hashed("ImpactSpeed").0), A::N(0.0), A::B(true)]);
        rt::call(&sc, "SetPermanentFloatParameter", &[A::Name(CName::hashed("InAirDuration").0), A::N(0.0), A::B(true)]);
        rt::call(&sc, "SetPermanentIntParameter", &[A::Name(CName::hashed("LandingType").0), A::N(0.0), A::B(true)]);
        if let Some(owner) = rt::field(&si, "executionOwner").map(|v| v.handle()).filter(|h| !h.is_null()) {
            // Clear PlayerStateMachine Fall/Landing blackboard ints & audio landing RTPCs (`world_combat.reds:1439-1455`).
            rt::static_call("GameObject", "SetAudioParameter", &[A::H(&owner), A::Name(CName::hashed("RTPC_Vertical_Velocity").0), A::N(0.0)]);
            rt::static_call("GameObject", "SetAudioParameter", &[A::H(&owner), A::Name(CName::hashed("RTPC_Landing_Type").0), A::N(0.0)]);
            if let Some(owner_eid) = crate::mechanics::frame_entity_id(&owner) {
                if let Ok(def) = crate::mechanics::boards::cached_definition("PlayerStateMachine") {
                    if let Ok(bb) = crate::mechanics::boards::local_board(owner_eid, &def) {
                        if !bb.is_null() {
                            if let Ok(fid) = crate::mechanics::boards::cached_field("PlayerStateMachine", "Fall") {
                                let _ = crate::mechanics::boards::set_int(&bb, fid, 0, false);
                            }
                            if let Ok(fid) = crate::mechanics::boards::cached_field("PlayerStateMachine", "Landing") {
                                let _ = crate::mechanics::boards::set_int(&bb, fid, 0, false);
                            }
                        }
                    }
                }
            }
            rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
            rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
            rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("Player_falling_wind_loop").0)]);
            play_sound(&owner, "lcm_falling_wind_loop_end");
        }
        call.skip();
        return;
    }
    call.original();
}

/// `FallEvents.OnEnter` (After): immediately silence falling wind/VFX and Fall BB if climbing/diving.
pub fn on_fall_enter(call: &mut Call) {
    if !NO_FALL_FX.load(Ordering::Acquire) {
        return;
    }
    let si = call.arg_handle(1);
    if let Some(owner) = rt::field(&si, "executionOwner").map(|v| v.handle()).filter(|h| !h.is_null()) {
        if let Some(owner_eid) = crate::mechanics::frame_entity_id(&owner) {
            if let Ok(def) = crate::mechanics::boards::cached_definition("PlayerStateMachine") {
                if let Ok(bb) = crate::mechanics::boards::local_board(owner_eid, &def) {
                    if !bb.is_null() {
                        if let Ok(fid) = crate::mechanics::boards::cached_field("PlayerStateMachine", "Fall") {
                            let _ = crate::mechanics::boards::set_int(&bb, fid, 0, false);
                        }
                    }
                }
            }
        }
        rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
        rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
        rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("Player_falling_wind_loop").0)]);
        play_sound(&owner, "lcm_falling_wind_loop_end");
    }
}

/// `LocomotionAirDecisions.{ToHardLand, ToVeryHardLand, ToDeathLand}` (Override): prevent fall damage during traversal.
pub fn on_to_hard_land(call: &mut Call) {
    if NO_FALL_FX.load(Ordering::Acquire) {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backflip_hermite_starts_zero_ends_tau_smoothly() {
        assert!((backflip_hermite_rad(0.0)).abs() < 1e-6);
        assert!((backflip_hermite_rad(0.5) - std::f32::consts::PI).abs() < 1e-5);
        assert!((backflip_hermite_rad(1.0) - TAU).abs() < 1e-5);
        assert!(backflip_hermite_rad(0.1) < backflip_hermite_rad(0.5) * 0.1);
        assert!(backflip_hermite_rad(0.9) > TAU - backflip_hermite_rad(0.5) * 0.1);
    }

    #[test]
    fn slide_speed_maps_full_bp_range() {
        assert!((slide_speed_mps(0) - 2.5).abs() < 1e-5);
        assert!((slide_speed_mps(25) - 2.5).abs() < 1e-5);
        assert!((slide_speed_mps(55) - 5.5).abs() < 1e-4);
        assert!((slide_speed_mps(100) - 10.0).abs() < 1e-5);
    }

    #[test]
    fn air_dive_landing_goal_places_v_in_front_of_target() {
        let g = TraversalState::dive_landing_goal([0.0, 0.0, 5.0], [0.0, 4.0, 1.0]);
        assert!((g[1] - (4.0 - DIVE_LAND_GAP)).abs() < 1e-4);
        assert!((g[2] - 1.04).abs() < 1e-4);
    }

    #[test]
    fn air_dive_score_enforces_drop_and_cone() {
        // Looking directly down-forward at enemy 3 m below, 3 m ahead -> valid!
        let head = [0.0, 0.0, 6.5];
        let fwd = norm3([0.0, 3.0, -3.4]);
        assert!(TraversalState::dive_score_candidate([0.0, 0.0, 5.0], head, fwd, [0.0, 3.0, 2.0], 5.0).is_some());
        // Too shallow drop (0.5 m < 1.10 m) -> rejected.
        assert!(TraversalState::dive_score_candidate([0.0, 0.0, 2.5], head, fwd, [0.0, 3.0, 2.0], 2.5).is_none());
        // Looking away -> rejected.
        assert!(TraversalState::dive_score_candidate([0.0, 0.0, 5.0], head, [0.0, -1.0, 0.0], [0.0, 3.0, 2.0], 5.0).is_none());
    }

    #[test]
    fn ground_leap_score_and_thrust_tracker_match_bp() {
        let pos = [0.0, 0.0, 0.0];
        let eye = [0.0, 0.0, 1.65];
        let fwd = [0.0, 1.0, 0.0];
        // Valid 3.5 m straight ahead
        assert!(TraversalState::ground_score_candidate(pos, eye, fwd, [0.0, 3.5, 0.0], [0.0, 3.5, 1.1], false).is_some());
        // Too close (< 1.35 m unlocked, valid locked at 1.30 m)
        assert!(TraversalState::ground_score_candidate(pos, eye, fwd, [0.0, 1.30, 0.0], [0.0, 1.30, 1.1], false).is_none());
        assert!(TraversalState::ground_score_candidate(pos, eye, fwd, [0.0, 1.30, 0.0], [0.0, 1.30, 1.1], true).is_some());
        // Height diff > 0.65 m rejected
        assert!(TraversalState::ground_score_candidate(pos, eye, fwd, [0.0, 3.5, 0.80], [0.0, 3.5, 1.9], false).is_none());

        // Forward thrust >= 7.2 cm within 240 ms triggers until_time
        let mut tr = HandImpulseTrack::default();
        let aim = [0.0, 1.0, 0.0];
        assert!(tr.advance([0.0, 0.00, 0.0], aim, 1.00).is_none());
        assert!(tr.advance([0.0, 0.04, 0.0], aim, 1.03).is_none());
        let fired = tr.advance([0.0, 0.09, 0.0], aim, 1.06);
        assert!(fired.is_some_and(|t| t > 1.20), "9 cm forward thrust should arm leap");
    }
}
