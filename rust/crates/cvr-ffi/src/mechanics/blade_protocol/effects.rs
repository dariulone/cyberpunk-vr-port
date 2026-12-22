//! Blade Protocol VR 1-to-1 Physical & Visual Effects
//! (`world_surface.lua` + `blade_heat.lua` + `blade_blood.lua` + `blade_wipe.lua` + `world_combat.reds`):
//! - World Surface Scratching: 256-entry FIFO pool across 9 vanilla material families, tremor-rejecting
//!   vector EMA (`tau = 50 ms`) + reversal detector + 6-decal gap fill, per-face `struck_face` latch,
//!   per-material audio cues, destructibles & `VehicleDestruction_Record` tire popping (4/6-wheel & bikes).
//! - Blade-to-Blade Clash & Sustained Rub (`0.036 m` enter / `0.052 m` exit hysteresis).
//! - Progressive Blade Friction Heat: warmup delay (`0.45 s` Mantis / `0.12 s` Katana), nonlinear air cooling,
//!   exponential water quenching + Katana mid-blade check, blood boiling + steam SFX, preserved non-default
//!   Mantis appearances, hostile-only thermal bonus damage + Burning ignition.
//! - Arterial Blade Blood, separate wet/stain on Katana/Knife, passive dripping, Samurai Chiburi flick-cleaning
//!   (bodyDelta-subtracted, axis-dot filter, combat grace), and Knife flat-wipe along opposite forearm / thighs.
//! - Post-mortem Corpse Dismemberment (real CP2077 `LegLeft`/`LegRight`/`LeftForeArm`/`RightForeArm` slots,
//!   axial-thrust rejection, per-corpse severed bitmask, retry queue).

use super::{
    closest_segments, cross3, dot3, len3, norm3, play_haptic, play_haptic_pattern, play_sound,
    raycast_group, raycast_preset, spawn_fx_oriented, spawn_fx_simple, sub3, v3_add, v3_mul,
    BladeGeom, Config, SurfaceFamily, TraceHit, WorldContact,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

// Exact `world_surface.lua` constants
const MAX_SCRATCH_MARKS: usize = 256;
const MARK_SPACING: f32 = 0.032;
const START_TRAVEL: f32 = 0.032;
const SAME_FACE_DOT: f32 = 0.90;
const SAME_FACE_PLANE: f32 = 0.055;
const SCRAPE_MIN_SPEED: f32 = 0.20;
const SCRAPE_STOP_SPEED: f32 = 0.11;
const SCRAPE_STOP_HOLD: f32 = 0.09;
const AUDIO_MIN_SPEED: f32 = 0.30;
const STRIKE_SPEED: f32 = 1.05;
const STRIKE_INTO_MIN: f32 = 0.35;
const STRIKE_COOLDOWN: f64 = 0.22;
const SPARK_COOLDOWN: f64 = 0.24;
const SOUND_COOLDOWN: f64 = 0.34;
const HAPTIC_COOLDOWN: f64 = 0.11;

// Exact `blade_heat.lua` constants
const HEAT_WARMUP_MANTIS: f32 = 0.45;
const HEAT_WARMUP_KATANA: f32 = 0.12;
const HEAT_MIN_SPEED_MANTIS: f32 = 1.20;
const HEAT_MIN_SPEED_KATANA: f32 = 0.42;
const HEAT_RATE_BASE: f32 = 0.36;
const HEAT_GRACE_RESET: f32 = 0.35;
const COOL_DURATION: f32 = 66.0;
const WATER_COOL_RATE: f32 = 4.0;
const HEAT_BURN_MIN: f32 = 0.32;

// Exact `blade_blood.lua` 0.9.33 (d0aad66) constants
const MAX_BLOOD_DECALS: usize = 36;
const BLOOD_DECAL_TTL: f32 = 28.0;
const BLOOD_DRY_RATE: f32 = 0.012;
const DRIP_MIN_LEVEL: f32 = 0.08;
const DRIP_COST: f32 = 0.018;
const DRIP_MAX_SPEED: f32 = 1.85;
const DRIP_RAY_DROP: f32 = 2.80;
const DROP_GRAVITY: f32 = 9.81;
const CHIBURI_MIN_LEVEL: f32 = 0.12;
const CHIBURI_ARM_SPEED: f32 = 2.4;
const CHIBURI_PEAK_SPEED: f32 = 4.4;
const CHIBURI_MAX_SPEED: f32 = 11.5;
const CHIBURI_MIN_TRAVEL: f32 = 0.21;
const CHIBURI_MIN_DURATION: f32 = 0.035;
const CHIBURI_WINDOW: f64 = 0.28;
const CHIBURI_STOP_RATIO: f32 = 0.38;
const CHIBURI_AXIS_MAX_DOT: f32 = 0.78;
const CHIBURI_COOLDOWN: f64 = 0.55;
const CHIBURI_CLEAN: f32 = 0.96;

// Sword / Knife Chiburi 0.9.33 (`blade_blood.lua:45-62`)
const SWORD_ARM: f32 = 1.60;
const SWORD_PEAK: f32 = 2.85;
const SWORD_TRAVEL: f32 = 0.120;
const SWORD_PIVOT_PEAK: f32 = 3.30;
const SWORD_PIVOT_TRAVEL: f32 = 0.200;
const SWORD_PIVOT_SHORT: f32 = 0.135;
const SWORD_STOP: f32 = 0.90;
const SWORD_STOP_RATIO: f32 = 0.40;
const SWORD_DRAW_GRACE: f64 = 0.85;
const SWORD_COMBAT_GRACE: f64 = 1.00;
const SWORD_BUSY_GRACE: f64 = 0.14;
const SWORD_UNBLOCKED_GRACE: f64 = 0.35;
const SWORD_MAX_UP_Z: f32 = 0.40;
const SWORD_MAX_SPEED: f32 = 19.0;
const SWORD_WINDOW: f64 = 0.46;
const TRAIL_TIME: f32 = 0.52;
const TRAIL_STEP: f32 = 0.04;
const TRAIL_SPEED: f32 = 3.1;
const TRAIL_DROPLETS: usize = 4;
const TRAIL_INTERVAL: f32 = 0.017;

// Exact blade-to-blade clash & rub hysteresis (`init.lua`)
const CLASH_ENTER_DIST: f32 = 0.036;
const CLASH_EXIT_DIST: f32 = 0.052;
const CLASH_HARD_SPEED: f32 = 1.25;
const CLASH_RUB_SPEED: f32 = 0.65;
const CLASH_COOLDOWN: f64 = 0.22;

// Exact `impale.lua` 0.9.33 corpse dismemberment constants
const CORPSE_SLASH_SPEED: f32 = 3.00;
const CORPSE_CUT_RADIUS: f32 = 0.18;
const CORPSE_COOLDOWN: f64 = 0.28;

/// Active `world_only` destructible attack filters (`attack_ptr -> (target_eid, created_at)`).
static WORLD_ATTACKS: Mutex<Option<HashMap<usize, (u64, f64)>>> = Mutex::new(None);

#[derive(Clone, Copy, Default)]
struct StrikeHeatSample {
    heat: f32,
    base: [f32; 3],
    tip: [f32; 3],
    sampled_at: f64,
    active: bool,
}

static STRIKE_HEAT: Mutex<[StrikeHeatSample; 2]> = Mutex::new([
    StrikeHeatSample { heat: 0.0, base: [0.0; 3], tip: [0.0; 3], sampled_at: -10.0, active: false },
    StrikeHeatSample { heat: 0.0, base: [0.0; 3], tip: [0.0; 3], sampled_at: -10.0, active: false },
]);

pub fn register_world_attack(attack_ptr: usize, target_eid: u64, now: f64) {
    let mut g = WORLD_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.retain(|_, &mut (_, t)| now - t < 1.5);
    map.insert(attack_ptr, (target_eid, now));
}

pub fn lookup_world_attack(attack_ptr: usize) -> Option<u64> {
    let g = WORLD_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().and_then(|m| m.get(&attack_ptr).copied().map(|(eid, _)| eid))
}

pub fn clear_world_attacks() {
    if let Ok(mut g) = WORLD_ATTACKS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
    if let Ok(mut sh) = STRIKE_HEAT.lock() {
        *sh = [StrikeHeatSample::default(); 2];
    }
}

/// Vanilla memory-resident scratch decals verified in CP2077 2.50/2.51 (`world_surface.lua:29-66`).
pub fn scratch_decal_path(fam: SurfaceFamily) -> &'static str {
    match fam {
        SurfaceFamily::MetalCar => "base\\fx\\weapons\\impacts\\metal_car\\melee\\imp_metal_car_decal_knife.effect",
        SurfaceFamily::Metal => "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_decal_knife.effect",
        SurfaceFamily::Concrete => "base\\fx\\weapons\\impacts\\concrete\\melee\\imp_concrete_decal_knife.effect",
        SurfaceFamily::Wood => "base\\fx\\weapons\\impacts\\wood\\melee\\imp_wood_decal_knife.effect",
        SurfaceFamily::Glass => "base\\fx\\weapons\\impacts\\glass\\imp_glass_decal.effect",
        SurfaceFamily::Plastic => "base\\fx\\weapons\\impacts\\plastic\\melee\\imp_plastic_decal_knife.effect",
        SurfaceFamily::Rubber => "base\\fx\\weapons\\impacts\\rubber\\imp_rubber_decal.effect",
        SurfaceFamily::Fabric => "base\\fx\\weapons\\impacts\\upholstery_car\\melee\\imp_upholstery_car_decal_katana.effect",
        SurfaceFamily::Default => "base\\fx\\weapons\\impacts\\default\\melee\\imp_default_decal_katana.effect",
    }
}

#[inline]
pub fn spark_min_speed(fam: SurfaceFamily) -> Option<f32> {
    match fam {
        SurfaceFamily::MetalCar => Some(1.05),
        SurfaceFamily::Metal => Some(1.00),
        SurfaceFamily::Concrete => Some(1.45),
        _ => None,
    }
}

#[inline]
pub fn thermal_bonus_damage(total_health_damage: f32, heat: f32) -> f32 {
    if heat <= HEAT_BURN_MIN || total_health_damage <= 0.0 {
        return 0.0;
    }
    let scale = ((heat - HEAT_BURN_MIN) / (1.0 - HEAT_BURN_MIN)).clamp(0.0, 1.0);
    (total_health_damage * 0.10).min(12.0) * scale
}

#[inline]
pub fn thermal_ignite_chance(heat: f32) -> f32 {
    if heat < 0.38 {
        0.0
    } else {
        0.08 + ((heat - 0.38) / 0.62).clamp(0.0, 1.0) * 0.27
    }
}

/// Applied inside `DamageSystem.DealDamages` (Before) — strictly hardened (`AIA_Hostile` + guard/immortal flags).
pub fn apply_friction_heat_damage(hit: &Handle) {
    if hit.is_null() || rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if target.is_null() || !r::is_a(&target, "NPCPuppet") || r::b(&target, "IsDead", &[]) {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(&target);
    if crate::mechanics::vr_perks::is_execution_target(tid) {
        return;
    }
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let computed = rt::field(hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() || computed.is_null() {
        return;
    }
    let atk_ty = rt::call(&data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
    if !rt::static_call("AttackData", "IsMelee", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool()) {
        return;
    }
    let instigator = r::o(&data, "GetInstigator", &[]);
    if instigator.is_null() || !r::is_a(&instigator, "PlayerPuppet") {
        return;
    }
    let hostile = r::ev("EAIAttitude", "AIA_Hostile");
    let is_hostile = rt::static_call("GameObject", "GetAttitudeTowards", &[A::H(&target), A::H(&instigator)])
        .and_then(|o| Val::of(&o).num())
        .is_some_and(|att| (att - hostile).abs() < 0.5);
    if !is_hostile {
        return;
    }
    for flag in [
        "DealNoDamage",
        "DamageNullified",
        "WasDodged",
        "WasEvaded",
        "WasBlocked",
        "WasDeflected",
        "WasBulletDeflected",
        "CannotModifyDamage",
        "ImmortalTarget",
        "FriendlyFireIgnored",
    ] {
        let fv = r::ev("hitFlag", flag);
        if fv >= 0.0 && rt::call(&data, "HasFlag", &[A::N(fv)]).is_some_and(|o| Val::of(&o).bool()) {
            return;
        }
    }
    let hit_pos = rt::field(hit, "hitPosition")
        .map(|v| {
            let a = unsafe { *(v.ptr as *const [f32; 4]) };
            [a[0], a[1], a[2]]
        })
        .unwrap_or([0.0; 3]);
    let now = crate::mechanics::melee::real_time();
    let heat = {
        let sh = STRIKE_HEAT.lock().unwrap_or_else(|e| e.into_inner());
        let active_count = sh.iter().filter(|s| s.active && (now - s.sampled_at) <= 0.18).count();
        let max_d = if active_count >= 2 { 0.28 + 0.055 } else { 0.60 };
        let mut best_heat = 0.0f32;
        for s in sh.iter() {
            if !s.active || (now - s.sampled_at) > 0.18 || s.heat <= HEAT_BURN_MIN {
                continue;
            }
            let (d, _, _) = closest_segments(hit_pos, hit_pos, s.base, s.tip);
            if d <= max_d && s.heat > best_heat {
                best_heat = s.heat;
            }
        }
        best_heat
    };
    if heat <= HEAT_BURN_MIN {
        return;
    }
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    let total = rt::num(&computed, "GetTotalAttackValue", &[A::N(health_enum)]).unwrap_or(0.0) as f32;
    let bonus = thermal_bonus_damage(total, heat);
    if bonus >= 0.05 {
        let therm_enum = r::ev("gamedataDamageType", "Thermal");
        rt::call(&computed, "AddAttackValue", &[A::N(f64::from(bonus)), A::N(therm_enum)]);
        let chance = thermal_ignite_chance(heat);
        if chance > 0.0 {
            let roll = ((now.to_bits().wrapping_mul(6364136223846793005) >> 32) as u32) as f32 / (u32::MAX as f32);
            if roll < chance {
                let burn_id = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Burning");
                let has_burn = rt::static_call("StatusEffectSystem", "ObjectHasStatusEffect", &[A::H(&target), A::Name(burn_id)])
                    .is_some_and(|o| Val::of(&o).bool());
                if !has_burn {
                    let pid = crate::mechanics::melee::entity_id(&instigator);
                    let pid_buf = [pid, 0u64];
                    rt::static_call(
                        "StatusEffectHelper",
                        "ApplyStatusEffect",
                        &[A::H(&target), A::Name(burn_id), A::P(pid_buf.as_ptr().cast())],
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ChiburiTrack {
    armed: bool,
    sword: bool,
    pivot: bool,
    direction: [f32; 3],
    outgoing: [f32; 3],
    net: [f32; 3],
    peak_speed: f32,
    start: f64,
    last_at: f64,
    travel: f32,
    duration: f32,
    frames: u32,
    stopped: bool,
    target_near: bool,
    pending_origin: Option<[f32; 3]>,
}

#[derive(Clone, Copy)]
struct WipeTrack {
    since: f64,
    face: u8,
    start_s: f32,
    prev_s: f32,
    done: bool,
}

#[derive(Clone, Copy)]
struct ClothContact {
    limb_idx: usize,
    normal: [f32; 3],
    depth: f32,
    prev_s: f32,
    slip: f32,
    at: f64,
    applied: bool,
    local_base: Option<[f32; 3]>,
}

#[derive(Clone, Copy)]
struct ApproachCache {
    limb_idx: usize,
    normal: [f32; 3],
    gap: f32,
    at: f64,
}

#[derive(Clone, Copy)]
struct SurfaceHit {
    pos: [f32; 3],
    normal: [f32; 3],
}

struct FallingDrop {
    remaining: f32,
    hit: Option<SurfaceHit>,
    side: usize,
}

struct BloodTrail {
    origin: [f32; 3],
    velocity: [f32; 3],
    duration: f32,
    elapsed: f32,
    hit: Option<SurfaceHit>,
    spawned: usize,
    fx: Option<Handle>,
    fx_active: bool,
    side: usize,
}

/// Per-frame context passed from `blade_protocol/mod.rs` to `EffectsState::tick` (`init.lua:4967-4990`).
pub struct BloodTickCtx<'a> {
    pub raw_hands: [Option<[f32; 3]>; 2],
    pub prev_raw_hands: [Option<[f32; 3]>; 2],
    pub blocked: [bool; 2],
    pub katana_busy: [bool; 2],
    pub near_npcs: &'a [[f32; 3]],
}

impl Default for BloodTickCtx<'static> {
    fn default() -> Self {
        Self {
            raw_hands: [None, None],
            prev_raw_hands: [None, None],
            blocked: [false, false],
            katana_busy: [false, false],
            near_npcs: &[],
        }
    }
}

#[derive(Default)]
struct HandSurfaceState {
    active: bool,
    scratching: bool,
    struck_face: bool,
    still_time: f32,
    had_vel: bool,
    smooth_vel: [f32; 3],
    rev_dir: Option<[f32; 3]>,
    rev_dist: f32,
    rev_count: u32,
    normal: [f32; 3],
    material_fam: Option<SurfaceFamily>,
    last_tip: Option<[f32; 3]>,
    mark_anchor: Option<[f32; 3]>,
    friction_speed: f32,
    strike_at: f64,
    spark_at: f64,
    sound_at: f64,
    haptic_at: f64,
    corpse_at: f64,
}

impl HandSurfaceState {
    fn reset_contact(&mut self) {
        self.active = false;
        self.scratching = false;
        self.struck_face = false;
        self.still_time = 0.0;
        self.had_vel = false;
        self.smooth_vel = [0.0; 3];
        self.rev_dir = None;
        self.rev_dist = 0.0;
        self.rev_count = 0;
        self.last_tip = None;
        self.mark_anchor = None;
        self.friction_speed = 0.0;
    }
}

#[derive(Default)]
struct HandThermalBlood {
    pub heat: f32,
    pub blood: f32,
    pub wet: f32,
    pub faces: u8, // bit 0 = face 1, bit 1 = face 2 (3 = both bloody)
    slide_time: f32,
    idle_since: f32,
    submerged: bool,
    water_poll_at: f64,
    steam_at: f64,
    boil_sound_at: f64,
    drip_at: f64,
    drip_step: u32,
    last_blood_at: f64,
    unblocked_at: f64,
    draw_at: Option<f64>,
    busy_until: f64,
    wait_stop_until: Option<f64>,
    chiburi: ChiburiTrack,
    chiburi_at: f64,
    wipe: Option<WipeTrack>,
    cloth: Option<ClothContact>,
    approach: Option<ApproachCache>,
    cloth_pulse_at: f64,
    last_stage_applied: i32,
    last_blood_applied: bool,
    last_faces_applied: u8,
    base_appearance: Option<String>,
}

struct TimedFx {
    handle: Handle,
    ttl: f32,
}

struct CorpseDismRetry {
    npc: WeakHandle,
    part_enum: f64,
    hit_pos: [f32; 3],
    baseline: i32,
    tries: u8,
    due_at: f64,
}

pub struct EffectsState {
    surface: [HandSurfaceState; 2],
    tb: [HandThermalBlood; 2],
    scratch_marks: VecDeque<Handle>,
    blood_decals: VecDeque<TimedFx>,
    pending_drops: Vec<FallingDrop>,
    trails: [Option<BloodTrail>; 2],
    detached_trails: [Option<BloodTrail>; 2],
    step_seq: u32,
    holster_store: HashMap<u64, (f32, f32, f32, u8, f64)>, // tdbid -> (heat, blood, wet, faces, saved_at)
    corpse_severed: HashMap<u64, (u32, f64)>,              // npc_eid -> (part_mask, last_at)
    active_weapon_tdbid: u64,
    clash_touching: bool,
    clash_at: f64,
    rub_spark_at: f64,
    rub_haptic_at: f64,
    rub_sound_at: f64,
    corpse_retries: Vec<CorpseDismRetry>,
    cached_katana_overlay: WeakHandle,
    cached_katana_eid: u64,
    cached_mantis_edges: [WeakHandle; 2],
    cached_mantis_eid: u64,
    pub scratch_count: u32,
    pub tire_pop_count: u32,
    pub clash_count: u32,
    pub chiburi_count: u32,
    pub drip_count: u32,
    pub quench_count: u32,
    pub corpse_dismember_count: u32,
}

impl Default for EffectsState {
    fn default() -> Self {
        Self {
            surface: [HandSurfaceState::default(), HandSurfaceState::default()],
            tb: [
                HandThermalBlood { faces: 3, last_blood_at: -10.0, unblocked_at: -10.0, chiburi_at: -10.0, ..Default::default() },
                HandThermalBlood { faces: 3, last_blood_at: -10.0, unblocked_at: -10.0, chiburi_at: -10.0, ..Default::default() },
            ],
            scratch_marks: VecDeque::with_capacity(MAX_SCRATCH_MARKS + 4),
            blood_decals: VecDeque::with_capacity(MAX_BLOOD_DECALS + 4),
            pending_drops: Vec::new(),
            trails: [None, None],
            detached_trails: [None, None],
            step_seq: 0,
            holster_store: HashMap::new(),
            corpse_severed: HashMap::new(),
            active_weapon_tdbid: 0,
            clash_touching: false,
            clash_at: -10.0,
            rub_spark_at: -10.0,
            rub_haptic_at: -10.0,
            rub_sound_at: -10.0,
            corpse_retries: Vec::new(),
            cached_katana_overlay: WeakHandle::null(),
            cached_katana_eid: 0,
            cached_mantis_edges: [WeakHandle::null(), WeakHandle::null()],
            cached_mantis_eid: 0,
            scratch_count: 0,
            tire_pop_count: 0,
            clash_count: 0,
            chiburi_count: 0,
            drip_count: 0,
            quench_count: 0,
            corpse_dismember_count: 0,
        }
    }
}

impl EffectsState {
    pub fn reset(&mut self) {
        for side in 0..2 {
            release_cloth_contact(&mut self.tb[side], side);
            if let Some(t) = self.trails[side].take() {
                clear_blood_trail(t);
            }
            if let Some(t) = self.detached_trails[side].take() {
                clear_blood_trail(t);
            }
        }
        self.pending_drops.clear();
        for fx in self.scratch_marks.drain(..) {
            if !fx.is_null() {
                rt::call(&fx, "Kill", &[]);
            }
        }
        for fx in self.blood_decals.drain(..) {
            if !fx.handle.is_null() {
                rt::call(&fx.handle, "Kill", &[]);
            }
        }
        clear_world_attacks();
        *self = Self::default();
    }

    /// 1:1 `blade_blood.lua::setLevel(side, level, now, faces, wet, fromPass)`:
    /// `from_pass = true` skips the 0.85 s sheath-draw lock and allows immediate Chiburi after a 2H pass/pickup.
    pub fn set_blood_level(&mut self, side: usize, level: f32, now: f64, faces: u8, wet: f32, from_pass: bool) {
        if side >= 2 {
            return;
        }
        let tb = &mut self.tb[side];
        let clamped = level.clamp(0.0, 1.0);
        tb.blood = if clamped > 0.02 { clamped } else { 0.0 };
        tb.faces = if tb.blood > 0.0 { faces } else { 0 };
        tb.wet = wet.clamp(0.0, 1.0);
        tb.wipe = None;
        tb.chiburi = ChiburiTrack::default();
        if from_pass {
            tb.draw_at = None;
            tb.unblocked_at = now - 0.15;
        } else {
            tb.unblocked_at = now;
            tb.draw_at = Some(now);
        }
        if tb.blood >= DRIP_MIN_LEVEL {
            tb.drip_at = now + 0.45;
        }
    }

    pub fn note_sword_busy(&mut self, side: usize, now: f64, duration: f64) {
        if side < 2 {
            self.tb[side].busy_until = self.tb[side].busy_until.max(now + duration);
        }
    }

    pub fn detach_trail(&mut self, side: usize) {
        if side < 2 {
            if let Some(tr) = self.trails[side].take() {
                if let Some(old) = self.detached_trails[side].replace(tr) {
                    clear_blood_trail(old);
                }
            }
        }
    }

    pub fn tick_detached_trails(&mut self, dt: f32, playing: bool) {
        for side in 0..2 {
            if !playing {
                if let Some(old) = self.detached_trails[side].take() {
                    clear_blood_trail(old);
                }
            } else {
                self.advance_trail_slot(side, dt, true);
            }
        }
    }

    pub fn release_cloth(&mut self, side: usize) {
        if side < 2 {
            release_cloth_contact(&mut self.tb[side], side);
        }
    }

    pub fn cloth_active(&self, side: usize) -> bool {
        side < 2 && self.tb[side].cloth.is_some()
    }

    /// 1:1 `blade_blood.lua:setLevel(..., fromPass=true)`: transfers blade blood/wet/faces/heat
    /// seamlessly when passing a katana from `from` hand to `to` hand without resetting Chiburi draw grace.
    pub fn transfer_blood_pass(&mut self, from: usize, to: usize, now: f64) {
        if from >= 2 || to >= 2 || from == to {
            return;
        }
        let b = self.tb[from].blood;
        let w = self.tb[from].wet;
        let f = self.tb[from].faces;
        let h = self.tb[from].heat;
        self.tb[from].blood = 0.0;
        self.tb[from].wet = 0.0;
        self.tb[from].faces = 0;
        self.tb[from].heat = 0.0;
        self.tb[from].chiburi = ChiburiTrack::default();
        self.tb[to].heat = h;
        self.set_blood_level(to, b, now, f, w, true);
    }

    pub fn blood_faces(&self, side: usize) -> u8 {
        if side < 2 && self.tb[side].blood > 0.02 {
            self.tb[side].faces
        } else {
            0
        }
    }

    pub fn wet(&self, side: usize) -> f32 {
        self.tb[side.min(1)].wet
    }

    pub fn heat(&self, side: usize) -> f32 {
        self.tb[side.min(1)].heat
    }

    pub fn blood(&self, side: usize) -> f32 {
        self.tb[side.min(1)].blood
    }

    pub fn set_heat(&mut self, side: usize, val: f32) {
        if side < 2 {
            self.tb[side].heat = val.clamp(0.0, 1.0);
        }
    }

    pub fn set_blood(&mut self, side: usize, val: f32) {
        if side < 2 {
            let v = val.clamp(0.0, 1.0);
            self.tb[side].blood = v;
            self.tb[side].wet = v;
            self.tb[side].faces = if v > 0.02 { 3 } else { 0 };
        }
    }

    pub fn add_flesh_blood(&mut self, side: usize, amount: f32) {
        if side < 2 && amount > 0.0 {
            let now = crate::mechanics::melee::real_time();
            let tb = &mut self.tb[side];
            tb.blood = (tb.blood + amount).clamp(0.0, 1.0);
            tb.wet = tb.blood;
            tb.faces = 3;
            tb.wipe = None;
            tb.last_blood_at = now;
        }
    }

    pub fn raise_blood(&mut self, side: usize, min_val: f32) -> f32 {
        if side < 2 {
            let v = min_val.clamp(0.0, 1.0);
            let tb = &mut self.tb[side];
            if v > tb.blood {
                tb.blood = v;
                tb.wet = tb.wet.max(v);
                tb.faces = 3;
                tb.last_blood_at = crate::mechanics::melee::real_time();
            }
            return tb.blood;
        }
        0.0
    }

    pub fn force_chiburi(&mut self, player: &Handle, blade: &BladeGeom, side: usize, now: f64) {
        self.tb[side].blood = self.tb[side].blood.max(0.65);
        self.tb[side].wet = self.tb[side].blood;
        self.execute_chiburi(player, blade, side, blade.edge, None, now);
    }

    pub fn force_scratch(&mut self, player: &Handle, contact: &WorldContact, side: usize, now: f64) {
        let tangent = {
            let t = cross3(contact.normal, [0.0, 0.0, 1.0]);
            if len3(t) > 0.05 { norm3(t) } else { [1.0, 0.0, 0.0] }
        };
        self.spawn_scratch_decal(contact.family, contact.pos, contact.normal, tangent);
        self.spawn_spark_if_applicable(contact.family, contact.pos, contact.normal, tangent, 2.8);
        play_sound(player, "w_cyb_mantis_scrape_fast");
        play_haptic(if side == 0 { 1 } else { 2 }, 0.55, 25.0);
        self.surface[side].mark_anchor = Some(contact.pos);
        self.surface[side].spark_at = now;
        self.surface[side].sound_at = now;
    }

    pub fn sync_weapon_persistence(&mut self, weapon: &Handle, now: f64) {
        let cur_tdb = if weapon.is_null() {
            0
        } else {
            r::id16(weapon, "GetItemID", &[]).tdbid()
        };
        if cur_tdb == self.active_weapon_tdbid {
            return;
        }
        if self.active_weapon_tdbid != 0 {
            for side in 0..2 {
                self.detach_trail(side);
                release_cloth_contact(&mut self.tb[side], side);
            }
            let h = self.tb[0].heat.max(self.tb[1].heat);
            let b = self.tb[0].blood.max(self.tb[1].blood);
            let w = self.tb[0].wet.max(self.tb[1].wet);
            let f = self.tb[0].faces | self.tb[1].faces;
            if h > 0.005 || b > 0.005 {
                self.holster_store.insert(self.active_weapon_tdbid, (h, b, w, f, now));
            }
        }
        self.active_weapon_tdbid = cur_tdb;
        if let Some(&(saved_h, saved_b, saved_w, saved_f, saved_at)) = self.holster_store.get(&cur_tdb) {
            let elapsed = (now - saved_at).max(0.0) as f32;
            let cooled = (saved_h - elapsed * (0.65 + 0.70 * saved_h * 0.5) / COOL_DURATION).max(0.0);
            let dried_w = (saved_w - elapsed * BLOOD_DRY_RATE * 0.35).max(0.0);
            let draw_side = if crate::mechanics::weapon_in_left_hand() { 0 } else { 1 };
            self.tb[draw_side].heat = cooled;
            self.set_blood_level(draw_side, saved_b, now, saved_f, dried_w, false);
        } else if cur_tdb != 0 {
            let draw_side = if crate::mechanics::weapon_in_left_hand() { 0 } else { 1 };
            self.tb[draw_side].draw_at = Some(now);
            self.tb[draw_side].unblocked_at = now;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        weapon: &Handle,
        blades: &[Option<BladeGeom>; 2],
        prev_blades: &[Option<BladeGeom>; 2],
        contacts: &[Option<WorldContact>; 2],
        blood_ctx: &BloodTickCtx<'_>,
        body_delta: [f32; 3],
        slide_heat: [f32; 2],
        parry_heat: [f32; 2],
        dt: f32,
        now: f64,
    ) {
        self.sync_weapon_persistence(weapon, now);
        self.tick_blood_decal_ttl(dt);
        self.tick_falling_drops(dt);
        self.tick_detached_trails(dt, true);
        self.tick_corpse_retries(now);

        let scratch_on = cfg.surface_scratch_enabled.load(Ordering::Relaxed);
        let heat_on = cfg.heat_enabled.load(Ordering::Relaxed);
        let blood_on = cfg.blood_enabled.load(Ordering::Relaxed);
        let corpse_on = cfg.corpse_dismember_enabled.load(Ordering::Relaxed);

        // 1. Blade-to-Blade Clash & Sustained Rub (0.036 m enter / 0.052 m exit hysteresis!).
        let mut clash_active = false;
        if let (Some(bl), Some(br)) = (blades[0], blades[1]) {
            let (dist, c1, c2) = closest_segments(bl.base, bl.tip, br.base, br.tip);
            let rel_v = sub3(bl.vel, br.vel);
            let rel_speed = len3(rel_v);
            let mid = v3_mul(v3_add(c1, c2), 0.5);
            let dir = norm3(v3_add(bl.normal, br.normal));
            if !self.clash_touching && dist <= CLASH_ENTER_DIST {
                self.clash_touching = true;
                clash_active = true;
                if (now - self.clash_at) >= CLASH_COOLDOWN {
                    self.clash_at = now;
                    self.clash_count += 1;
                    if rel_speed >= CLASH_HARD_SPEED {
                        let fx = if rel_speed >= 2.60 {
                            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect"
                        } else {
                            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"
                        };
                        spawn_fx_simple(fx, mid, dir);
                        play_sound(player, "w_cyb_mantis_ring");
                        play_sound(player, "w_melee_katana_bending_sparks");
                        play_haptic(3, (0.44 + rel_speed * 0.12).min(0.95), 38.0);
                        if heat_on {
                            if !bl.heat_exempt {
                                self.tb[0].heat = (self.tb[0].heat + 0.08).min(1.0);
                            }
                            if !br.heat_exempt {
                                self.tb[1].heat = (self.tb[1].heat + 0.08).min(1.0);
                            }
                        }
                    } else {
                        // Gentle touch: quiet click + light haptic, NO sparks!
                        play_sound(player, "w_cyb_mantis_mechanical");
                        play_haptic(3, 0.20, 20.0);
                    }
                }
            } else if self.clash_touching {
                if dist > CLASH_EXIT_DIST {
                    self.clash_touching = false;
                } else {
                    clash_active = true;
                    // Sustained blade-on-blade rub (>= 0.65 m/s relative motion).
                    if rel_speed >= CLASH_RUB_SPEED {
                        if (now - self.rub_spark_at) >= 0.18 {
                            self.rub_spark_at = now;
                            spawn_fx_simple(
                                "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect",
                                mid,
                                dir,
                            );
                        }
                        if (now - self.rub_haptic_at) >= 0.10 {
                            self.rub_haptic_at = now;
                            play_haptic(3, (0.12 + 0.08 * rel_speed).min(0.28), 20.0);
                        }
                        if (now - self.rub_sound_at) >= 0.30 {
                            self.rub_sound_at = now;
                            play_sound(player, "w_cyb_mantis_scrape_medium");
                        }
                    }
                }
            }
        } else {
            self.clash_touching = false;
        }

        // 2. Per-hand world surface scratching, destructibles, tire popping, corpse dismemberment, heat, and blood!
        for side in 0..2 {
            self.surface[side].friction_speed = 0.0;
            let direct_heat_add = slide_heat[side] + parry_heat[side];

            if let Some(blade) = blades[side] {
                if let Some(contact) = contacts[side].as_ref() {
                    if contact.is_flesh {
                        self.surface[side].reset_contact();
                        if corpse_on
                            && transverse_blade_speed(&blade) >= CORPSE_SLASH_SPEED
                            && (now - self.surface[side].corpse_at) >= CORPSE_COOLDOWN
                        {
                            if self.try_corpse_dismember(player, side, &blade, contact, now) {
                                self.surface[side].corpse_at = now;
                                if blood_on {
                                    self.add_flesh_blood(side, 0.80);
                                }
                                play_haptic(if side == 0 { 1 } else { 2 }, 0.72, 55.0);
                            }
                        }
                    } else if scratch_on && !clash_active {
                        self.tick_world_surface(player, weapon, side, &blade, contact, body_delta, dt, now);
                    } else {
                        self.surface[side].reset_contact();
                    }
                } else {
                    self.surface[side].reset_contact();
                }

                // Exact `blade_heat.lua` warmup, nonlinear cooling, water quench, blood boil!
                let friction_spd = self.surface[side].friction_speed
                    .max(if slide_heat[side] > 0.0 { 5.5 } else { 0.0 });
                if heat_on && !blade.heat_exempt {
                    self.tick_hand_heat(player, side, &blade, friction_spd, direct_heat_add, dt, now);
                } else {
                    self.tb[side].heat = 0.0;
                    self.tb[side].slide_time = 0.0;
                }

                // Exact `blade_blood.lua` 0.9.33 + `blade_wipe.lua` 0.9.33!
                let prev_blood = self.tb[side].blood;
                if blood_on {
                    self.tick_hand_blood(
                        player,
                        side,
                        &blade,
                        prev_blades[side].as_ref(),
                        blood_ctx,
                        body_delta,
                        dt,
                        now,
                    );
                } else {
                    release_cloth_contact(&mut self.tb[side], side);
                    self.tb[side].blood = 0.0;
                    self.tb[side].wet = 0.0;
                }
                if prev_blood > 0.02 && self.tb[side].blood <= 0.02 && !weapon.is_null() {
                    stop_vanilla_melee_blood(player, weapon);
                }

                self.sync_visual_overlays(player, weapon, side, &blade);
            } else {
                // Blade stowed: advance active trails, release cloth stop, nonlinear cooling + gentle drying.
                self.advance_trail_slot(side, dt, false);
                release_cloth_contact(&mut self.tb[side], side);
                let h = self.tb[side].heat;
                if h > 0.0 {
                    self.tb[side].heat = (h - dt * (0.65 + 0.70 * h) / COOL_DURATION).max(0.0);
                }
                self.tb[side].slide_time = 0.0;
                self.tb[side].blood = (self.tb[side].blood - dt * BLOOD_DRY_RATE * 0.5).max(0.0);
                self.tb[side].wet = (self.tb[side].wet - dt * BLOOD_DRY_RATE * 0.5).max(0.0);
                self.tb[side].chiburi = ChiburiTrack::default();
                self.tb[side].wait_stop_until = None;
                self.tb[side].wipe = None;
                self.surface[side].reset_contact();
            }
        }

        // 3. Publish current strike heat snapshot for `DamageSystem.DealDamages`.
        if let Ok(mut sh) = STRIKE_HEAT.lock() {
            for side in 0..2 {
                if let Some(blade) = blades[side] {
                    sh[side] = StrikeHeatSample {
                        heat: self.tb[side].heat,
                        base: blade.base,
                        tip: blade.tip,
                        sampled_at: now,
                        active: !blade.heat_exempt && self.tb[side].heat > HEAT_BURN_MIN,
                    };
                } else {
                    sh[side].active = false;
                }
            }
        }
    }

    /// Exact `world_surface.lua:515-690`: vector EMA, tremor rejection, reversal detector, 6-decal gap fill,
    /// per-material audio cues, and per-face `struck_face` latch.
    #[allow(clippy::too_many_arguments)]
    fn tick_world_surface(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        side: usize,
        blade: &BladeGeom,
        contact: &WorldContact,
        body_delta: [f32; 3],
        dt: f32,
        now: f64,
    ) {
        let n = contact.normal;
        let projected = v3_add(blade.tip, v3_mul(n, -dot3(sub3(blade.tip, contact.pos), n)));
        let h = &mut self.surface[side];

        let same_face = h.active
            && h.last_tip.is_some()
            && h.mark_anchor.is_some()
            && h.material_fam == Some(contact.family)
            && dot3(h.normal, n) >= SAME_FACE_DOT
            && dot3(sub3(projected, h.last_tip.unwrap()), n).abs() <= SAME_FACE_PLANE;

        let segment = if same_face {
            let travel = sub3(projected, h.last_tip.unwrap());
            sub3(travel, v3_mul(n, dot3(travel, n)))
        } else {
            [0.0; 3]
        };
        let step_dist = len3(segment);

        let mut decals_to_spawn: Vec<([f32; 3], [f32; 3])> = Vec::new();
        let mut smooth_speed = 0.0f32;
        let mut active_tangent: Option<[f32; 3]> = None;

        if !same_face || step_dist > 0.22 {
            h.mark_anchor = Some(projected);
            h.scratching = false;
            if !same_face {
                h.struck_face = false;
            }
            h.still_time = 0.0;
            h.had_vel = false;
            h.smooth_vel = [0.0; 3];
            h.rev_dir = None;
            h.rev_dist = 0.0;
            h.rev_count = 0;
        } else {
            let inst_vel = if dt > 1e-4 { v3_mul(segment, 1.0 / dt) } else { [0.0; 3] };
            let inst_dir = (step_dist > 0.001).then(|| norm3(segment));
            let mut reversed = false;
            if h.scratching && h.had_vel {
                if let Some(id) = inst_dir {
                    if dot3(inst_vel, h.smooth_vel) < -0.02 {
                        if let Some(rd) = h.rev_dir {
                            if dot3(id, rd) >= 0.70 {
                                h.rev_count += 1;
                                h.rev_dist += step_dist;
                                if h.rev_count >= 2 && h.rev_dist >= 0.016 {
                                    reversed = true;
                                }
                            } else {
                                h.rev_dir = Some(id);
                                h.rev_count = 1;
                                h.rev_dist = step_dist;
                            }
                        } else {
                            h.rev_dir = Some(id);
                            h.rev_count = 1;
                            h.rev_dist = step_dist;
                        }
                    } else {
                        h.rev_dir = None;
                        h.rev_count = 0;
                        h.rev_dist = 0.0;
                    }
                }
            }
            if reversed {
                h.smooth_vel = inst_vel;
                h.still_time = 0.0;
                h.rev_dir = None;
                h.rev_count = 0;
                h.rev_dist = 0.0;
                h.mark_anchor = h.last_tip;
            } else if !h.had_vel && step_dist >= START_TRAVEL {
                h.smooth_vel = inst_vel;
                h.had_vel = true;
            } else {
                let alpha = 1.0 - (-(dt.max(0.004)) / 0.050).exp();
                for k in 0..3 {
                    h.smooth_vel[k] += (inst_vel[k] - h.smooth_vel[k]) * alpha;
                }
                h.had_vel = true;
            }
            smooth_speed = len3(h.smooth_vel);

            let anchor = h.mark_anchor.unwrap_or(projected);
            let anchor_vec = sub3(projected, anchor);
            let anchor_tang = sub3(anchor_vec, v3_mul(n, dot3(anchor_vec, n)));
            let mut anchor_dist = len3(anchor_tang);

            if smooth_speed < SCRAPE_STOP_SPEED {
                h.still_time += dt;
                if h.still_time >= SCRAPE_STOP_HOLD {
                    h.scratching = false;
                    h.mark_anchor = Some(projected);
                    anchor_dist = 0.0;
                }
            } else {
                h.still_time = 0.0;
            }

            let needed = if h.scratching { MARK_SPACING } else { START_TRAVEL };
            if anchor_dist >= needed && (h.scratching || smooth_speed >= SCRAPE_MIN_SPEED) {
                h.scratching = true;
                let chord_dir = norm3(anchor_tang);
                let tan_dir = if step_dist > 0.001 { norm3(segment) } else { chord_dir };
                active_tangent = Some(tan_dir);
                if anchor_dist < MARK_SPACING * 1.85 {
                    decals_to_spawn.push((projected, tan_dir));
                    h.mark_anchor = Some(projected);
                } else {
                    let mut cur_a = anchor;
                    let mut placed = 0u32;
                    while anchor_dist >= MARK_SPACING && placed < 6 {
                        cur_a = v3_add(cur_a, v3_mul(chord_dir, MARK_SPACING));
                        anchor_dist -= MARK_SPACING;
                        decals_to_spawn.push((cur_a, chord_dir));
                        placed += 1;
                    }
                    h.mark_anchor = Some(cur_a);
                }
            } else if h.scratching && smooth_speed >= AUDIO_MIN_SPEED {
                active_tangent = Some(norm3(h.smooth_vel));
            }
        }
        h.last_tip = Some(projected);
        h.active = true;
        h.normal = n;
        h.material_fam = Some(contact.family);

        // Friction speed feeding `tick_hand_heat` (exact `world_surface.lua:628-633`).
        if same_face && step_dist <= 0.22 && contact.family != SurfaceFamily::Rubber {
            if blade.is_katana || (h.scratching && smooth_speed >= AUDIO_MIN_SPEED) {
                h.friction_speed = smooth_speed;
            }
        }

        let do_scrape_fx = same_face && h.scratching && smooth_speed >= AUDIO_MIN_SPEED && step_dist <= 0.22;
        let spark_due = do_scrape_fx && (now - h.spark_at) >= SPARK_COOLDOWN;
        let haptic_due = do_scrape_fx && (now - h.haptic_at) >= HAPTIC_COOLDOWN;
        let sound_due = do_scrape_fx && (now - h.sound_at) >= SOUND_COOLDOWN;
        let tan_for_fx = active_tangent.unwrap_or_else(|| norm3(h.smooth_vel));

        if haptic_due {
            h.haptic_at = now;
            play_haptic(if side == 0 { 1 } else { 2 }, (0.12 + smooth_speed * 0.05).min(0.28), 18.0);
        }
        if sound_due {
            h.sound_at = now;
            play_surface_cue(player, contact.family, smooth_speed);
        }

        // Per-face strike latch (`world_surface.lua:653-690`).
        let tip_move = sub3(blade.tip, blade.prev_tip);
        let strike_move = sub3(tip_move, body_delta);
        let strike_speed = if dt > 1e-4 { len3(strike_move) / dt } else { blade.speed };
        let into_speed = if dt > 1e-4 { -dot3(strike_move, n) / dt } else { -dot3(blade.vel, n) };
        let fresh_impact = !same_face && (into_speed >= STRIKE_INTO_MIN || strike_speed >= 1.85);
        let thrust_on_rest = same_face && !h.struck_face && into_speed >= 0.95 && strike_speed >= 1.40;
        let try_strike = !h.struck_face
            && (fresh_impact || thrust_on_rest)
            && strike_speed >= STRIKE_SPEED
            && (now - h.strike_at) >= STRIKE_COOLDOWN;
        if try_strike {
            h.strike_at = now;
            h.struck_face = true;
        } else if same_face && strike_speed < 0.85 {
            h.struck_face = true;
        }

        // Release borrow on `self.surface[side]` before calling `&mut self` helpers.
        for (pt, tan) in decals_to_spawn {
            self.spawn_scratch_decal(contact.family, pt, n, tan);
        }
        if spark_due {
            if self.spawn_spark_if_applicable(contact.family, contact.pos, n, tan_for_fx, smooth_speed) {
                self.surface[side].spark_at = now;
            }
        }
        if try_strike {
            let outcome = self.try_world_strike(player, weapon, blade, contact, strike_speed >= 2.6, now);
            if outcome == 3 {
                self.tire_pop_count += 1;
                play_sound(player, "v_car_tire_pop");
                play_haptic(if side == 0 { 1 } else { 2 }, 0.72, 55.0);
            } else if outcome >= 2 {
                if contact.family == SurfaceFamily::Glass {
                    play_surface_cue(player, SurfaceFamily::Glass, strike_speed);
                }
                play_haptic(if side == 0 { 1 } else { 2 }, 0.55, 40.0);
            }
        }
    }

    fn spawn_scratch_decal(&mut self, fam: SurfaceFamily, point: [f32; 3], normal: [f32; 3], tangent: [f32; 3]) {
        let mut across = norm3(cross3(normal, tangent));
        if len3(across) < 0.01 {
            return;
        }
        if across[2] < -0.15 {
            across = [-across[0], -across[1], -across[2]];
        }
        let placed = v3_add(point, v3_mul(normal, 0.009));
        if let Some(inst) = spawn_fx_oriented(scratch_decal_path(fam), placed, across, normal) {
            if self.scratch_marks.len() >= MAX_SCRATCH_MARKS {
                if let Some(old) = self.scratch_marks.pop_front() {
                    rt::call(&old, "Kill", &[]);
                }
            }
            self.scratch_marks.push_back(inst);
            self.scratch_count += 1;
        }
    }

    fn spawn_spark_if_applicable(
        &self,
        fam: SurfaceFamily,
        point: [f32; 3],
        normal: [f32; 3],
        tangent: [f32; 3],
        speed: f32,
    ) -> bool {
        let Some(min_spd) = spark_min_speed(fam) else { return false };
        if speed < min_spd {
            return false;
        }
        let path = if speed >= 2.6 {
            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect"
        } else {
            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"
        };
        let dir = norm3(v3_add(normal, v3_mul(tangent, 1.1)));
        spawn_fx_simple(path, v3_add(point, v3_mul(normal, 0.02)), dir).is_some()
    }

    /// Returns 3 if a tire was popped, 2 if a destructible/prop was hit, 0 otherwise.
    pub(super) fn try_world_strike(
        &self,
        player: &Handle,
        weapon: &Handle,
        blade: &BladeGeom,
        contact: &WorldContact,
        strong: bool,
        now: f64,
    ) -> i32 {
        let ent = contact.entity.lock();
        if !ent.is_null() {
            if r::is_a(&ent, "ScriptedPuppet") {
                return 0;
            }
            if contact.family != SurfaceFamily::Glass && r::is_a(&ent, "WheeledObject") {
                if try_pop_vehicle_tire(&ent, contact.pos, contact.family == SurfaceFamily::Rubber) {
                    return 3;
                }
            }
            for comp_name in ["destruction", "physicalDestruction"] {
                let pd = rt::obj(&ent, "FindComponentByName", &[A::Name(CName::hashed(comp_name).0)]);
                if !pd.is_null() && r::is_a(&pd, "PhysicalDestructionComponent") && !r::b(&pd, "IsFractured", &[]) {
                    rt::call(&pd, "TriggerDestruction", &[A::N(if strong { 10.0 } else { 6.5 })]);
                    return 2;
                }
            }
        }
        if !matches!(
            contact.family,
            SurfaceFamily::Glass | SurfaceFamily::Wood | SurfaceFamily::Plastic | SurfaceFamily::MetalCar
        ) && ent.is_null()
        {
            return 0;
        }

        // Prefer active weapon's own Attack_Melee_Record (`world_combat.reds:106-139`), fallback to Mantis record.
        let weapon_opt = (!weapon.is_null() && !blade.is_hybrid).then_some(weapon);
        let attack = weapon_opt
            .and_then(|w| create_weapon_melee_attack(w, player, strong))
            .unwrap_or_else(|| {
                let rec_name = if strong {
                    "MantisBladesAttacks.MantisBladesStrongAttack1"
                } else {
                    "MantisBladesAttacks.MantisBladesComboAttack1"
                };
                super::create_game_effect_attack(rec_name, player, weapon_opt)
            });
        if attack.is_null() {
            return 0;
        }
        let world_tid = if !ent.is_null() {
            crate::mechanics::melee::entity_id(&ent)
        } else {
            0
        };
        register_world_attack(attack.instance as usize, world_tid, now);
        let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
        if effect.is_null() {
            return 0;
        }
        let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else { return 0 };
        let defs = super::effect_shared_defs();
        if defs.is_null() {
            return 0;
        }
        // Traverse along contact normal (`±0.14 m`) matching `world_surface.lua:670-674`!
        let dir = [-contact.normal[0], -contact.normal[1], -contact.normal[2]];
        let sweep_start = v3_add(contact.pos, v3_mul(contact.normal, 0.14));
        let sptr = shared.as_ptr().cast();
        super::ed_set_variant(sptr, &defs, "attack", &attack);
        super::ed_set_vec4(sptr, &defs, "box", [0.24, 0.24, 0.24, 0.0]);
        super::ed_set_f32(sptr, &defs, "duration", 0.06);
        super::ed_set_vec4(sptr, &defs, "position", [sweep_start[0], sweep_start[1], sweep_start[2], 1.0]);
        super::ed_set_quat_from_dir(sptr, &defs, "rotation", dir);
        super::ed_set_vec4(sptr, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
        super::ed_set_f32(sptr, &defs, "range", 0.34);
        super::ed_set_bool(sptr, &defs, "meleeCleave", false);
        if let Some(w) = weapon_opt {
            super::ed_set_fx_package(sptr, &defs, w);
        }
        super::ed_set_bool(sptr, &defs, "playerOwnedWeapon", true);
        if r::b(&attack, "StartAttack", &[]) { 2 } else { 0 }
    }

    /// Exact `blade_heat.lua:398-476`: warmup delay, nonlinear cooling, exponential water quench, blood boil!
    #[allow(clippy::too_many_arguments)]
    fn tick_hand_heat(
        &mut self,
        player: &Handle,
        side: usize,
        blade: &BladeGeom,
        friction_speed: f32,
        direct_heat_add: f32,
        dt: f32,
        now: f64,
    ) {
        let tb = &mut self.tb[side];
        let sword = blade.is_katana;
        let min_spd = if sword { HEAT_MIN_SPEED_KATANA } else { HEAT_MIN_SPEED_MANTIS };
        let warmup = if sword { HEAT_WARMUP_KATANA } else { HEAT_WARMUP_MANTIS };
        let sliding = friction_speed >= min_spd;

        // Water quenching poll every 70 ms (with Katana mid-blade check at 60%, exact `blade_heat.lua:261-284`).
        if (tb.heat > 0.0 || sliding) && now >= tb.water_poll_at {
            tb.water_poll_at = now + 0.07;
            let mut wet = is_point_underwater(blade.tip);
            if !wet && sword {
                let mid = v3_add(blade.base, v3_mul(sub3(blade.tip, blade.base), 0.60));
                wet = is_point_underwater(mid);
            }
            if wet && !tb.submerged && tb.heat >= 0.08 && now >= tb.steam_at {
                tb.steam_at = now + 0.24;
                self.quench_count += 1;
                play_sound(player, "w_gun_warden_mag_in_steam");
                play_haptic(if side == 0 { 1 } else { 2 }, 0.48, 28.0);
                if super::depot_has("pco_vr\\mantis\\pco_mantis_wall_smoke.effect") {
                    spawn_fx_simple("pco_vr\\mantis\\pco_mantis_wall_smoke.effect", blade.tip, [0.0, 0.0, 1.0]);
                }
            }
            tb.submerged = wet;
        } else if tb.heat <= 0.0 && !sliding {
            tb.submerged = false;
        }

        if tb.submerged {
            tb.slide_time = 0.0;
            tb.idle_since = 0.0;
            tb.heat *= (-dt * WATER_COOL_RATE).exp();
        } else if sliding {
            tb.idle_since = 0.0;
            tb.slide_time += dt;
            if tb.slide_time >= warmup {
                let speed_scale = (friction_speed / if sword { 1.8 } else { 5.5 }).clamp(0.55, 1.50);
                tb.heat = (tb.heat + dt * HEAT_RATE_BASE * speed_scale).clamp(0.0, 1.0);
            }
        } else {
            tb.idle_since += dt;
            if tb.idle_since > HEAT_GRACE_RESET {
                tb.slide_time = 0.0;
            }
            if tb.heat > 0.0 {
                tb.heat = (tb.heat - dt * (0.65 + 0.70 * tb.heat) / COOL_DURATION).max(0.0);
            }
        }
        if direct_heat_add > 0.0 && !tb.submerged {
            tb.heat = (tb.heat + direct_heat_add).clamp(0.0, 1.0);
        }
        if tb.heat <= 0.001 {
            tb.heat = 0.0;
            return;
        }

        // Boil blood off blade (`blade_heat.lua:453-462`): dry-only on Katana/Knife!
        if tb.heat >= 0.35 {
            let bl = if sword || blade.is_knife { tb.wet } else { tb.blood };
            if bl >= 0.12 && tb.heat >= 0.45 && !tb.submerged && now >= tb.boil_sound_at {
                tb.boil_sound_at = now + 4.0;
                play_sound(player, "w_gun_warden_mag_in_steam");
            }
            let evap = dt * 0.18 * tb.heat;
            if sword || blade.is_knife {
                tb.wet = (tb.wet - evap).max(0.0);
            } else {
                tb.blood = (tb.blood - evap).max(0.0);
                if tb.blood < DRIP_MIN_LEVEL {
                    tb.blood = 0.0;
                }
                tb.wet = tb.blood;
            }
        }
    }

    /// Exact `blade_blood.lua` 0.9.33 (`d0aad66`) + `blade_wipe.lua` 0.9.33!
    #[allow(clippy::too_many_arguments)]
    fn tick_hand_blood(
        &mut self,
        player: &Handle,
        side: usize,
        blade: &BladeGeom,
        prev_blade: Option<&BladeGeom>,
        blood_ctx: &BloodTickCtx<'_>,
        body_delta: [f32; 3],
        dt: f32,
        now: f64,
    ) {
        self.advance_trail_slot(side, dt, false);

        let sword = blade.is_katana || blade.is_knife;
        let blocked = blood_ctx.blocked[side];
        let katana_busy = blood_ctx.katana_busy[side];
        let mut do_chiburi: Option<([f32; 3], Option<[f32; 3]>)> = None;
        let mut do_drip_origin: Option<[f32; 3]> = None;
        let mut wipe_cleaned = false;

        {
            let tb = &mut self.tb[side];
            if blocked {
                tb.unblocked_at = now;
            }

            // Physical cloth wipe stop runs EVEN WHEN DRY (`blade_blood.lua:804-806`, `blade_wipe.lua:1-2`).
            if blade.is_knife && !blocked && !katana_busy {
                let (touch, cleaned_face) = check_knife_wipe(tb, side, blade, blood_ctx.raw_hands[side], now);
                if touch {
                    tb.unblocked_at = now;
                    if let Some(face) = cleaned_face {
                        let mask = tb.faces;
                        if tb.blood > 0.02 && (mask & face) != 0 {
                            tb.faces = mask & !face;
                            if tb.faces == 0 {
                                tb.blood = 0.0;
                                tb.wet = 0.0;
                            }
                            wipe_cleaned = true;
                        }
                    }
                }
            } else {
                release_cloth_contact(tb, side);
            }

            if tb.blood <= 0.02 {
                tb.wait_stop_until = None;
                tb.blood = 0.0;
                tb.wet = 0.0;
                tb.faces = 0;
                tb.chiburi = ChiburiTrack::default();
                tb.wipe = None;
            } else {
                if sword {
                    tb.wet = (tb.wet - dt * BLOOD_DRY_RATE).max(0.0);
                } else {
                    tb.blood = (tb.blood - dt * BLOOD_DRY_RATE).max(0.0);
                    tb.wet = tb.blood;
                }

                if blocked {
                    tb.chiburi = ChiburiTrack::default();
                } else {
                    let axis = norm3(sub3(blade.tip, blade.base));
                    let tip_speed = if let Some(pb) = prev_blade {
                        if dt > 1e-4 {
                            len3(sub3(sub3(blade.tip, pb.tip), body_delta)) / dt
                        } else {
                            blade.speed
                        }
                    } else {
                        blade.speed
                    };

                    // Raw controller hand movement (`blade_blood.lua:823-851`).
                    let raw_cur = blood_ctx.raw_hands[side];
                    let raw_prev = blood_ctx.prev_raw_hands[side];
                    let mut hand_move = match (raw_cur, raw_prev) {
                        (Some(rc), Some(rp)) => Some(sub3(sub3(rc, rp), body_delta)),
                        _ => {
                            if !sword || (raw_cur.is_none() && raw_prev.is_none()) {
                                prev_blade.map(|pb| sub3(sub3(blade.base, pb.base), body_delta))
                            } else {
                                None
                            }
                        }
                    };

                    // Wrist-pivot vs translation source lock (`blade_blood.lua:831-851`).
                    let mut pivot = false;
                    if sword {
                        if let Some(hm) = hand_move {
                            let rot_move = prev_blade.and_then(|pb| {
                                let before = norm3(sub3(pb.tip, pb.base));
                                if dot3(before, axis) > 0.15 && dt > 0.0 && dt <= 0.085 {
                                    Some(v3_mul(sub3(axis, before), 0.34))
                                } else {
                                    None
                                }
                            });
                            let raw_len = len3(hm);
                            let raw_dir = (raw_len > 1e-5).then(|| v3_mul(hm, 1.0 / raw_len));
                            pivot = if tb.chiburi.armed {
                                tb.chiburi.pivot
                            } else {
                                rot_move.is_some() && raw_len < dt * 0.90
                            };
                            if pivot {
                                hand_move = rot_move;
                            } else if let (Some(rm), Some(rd)) = (rot_move, raw_dir) {
                                let along = dot3(rm, rd);
                                if along > 0.0 {
                                    hand_move = Some(v3_add(hm, v3_mul(rd, along.min(raw_len * 2.2))));
                                }
                            }
                        }
                    }

                    let move_len = hand_move.map_or(0.0, len3);
                    let move_dir = hand_move.and_then(|hm| (move_len > 1e-5).then(|| v3_mul(hm, 1.0 / move_len)));
                    let hand_speed = if dt > 1e-4 { move_len / dt } else { 0.0 };
                    let speed = tip_speed.max(hand_speed);

                    let grace = if sword { SWORD_COMBAT_GRACE } else { 1.55 };
                    if sword && katana_busy {
                        tb.busy_until = tb.busy_until.max(now + SWORD_BUSY_GRACE);
                    }
                    let in_combat_grace = (sword && (katana_busy || now < tb.busy_until))
                        || (sword && tb.draw_at.is_some_and(|d| (now - d) < SWORD_DRAW_GRACE))
                        || (now - tb.last_blood_at) < grace
                        || (now - tb.unblocked_at) < (if sword { SWORD_UNBLOCKED_GRACE } else { 0.20 });

                    let stopped_confirm =
                        sword && tb.chiburi.armed && tb.chiburi.stopped && dt > 0.0 && !in_combat_grace;
                    let max_spd = if sword { SWORD_MAX_SPEED } else { CHIBURI_MAX_SPEED };
                    let min_lvl = if sword { 0.04 } else { CHIBURI_MIN_LEVEL };
                    let eligible = stopped_confirm
                        || (dt > 0.0
                            && hand_move.is_some()
                            && hand_speed <= max_spd
                            && !in_combat_grace
                            && tb.blood >= min_lvl
                            && (now - tb.chiburi_at) >= CHIBURI_COOLDOWN);

                    if !eligible {
                        if sword && tb.chiburi.armed && !in_combat_grace {
                            tb.wait_stop_until = Some(now + 0.25);
                        }
                        tb.chiburi = ChiburiTrack::default();
                    } else if sword {
                        let hm = hand_move.unwrap_or([0.0; 3]);
                        let fired = step_sword_flick(
                            &mut tb.chiburi,
                            &mut tb.wait_stop_until,
                            now,
                            dt,
                            axis,
                            hm,
                            move_dir,
                            hand_speed,
                            move_len,
                            pivot,
                            blade.is_knife,
                        );
                        if tb.chiburi.armed {
                            if near_living_target(blade.base, blade.tip, blood_ctx.near_npcs) {
                                tb.chiburi.target_near = true;
                            }
                            if tb.chiburi.stopped && tb.chiburi.pending_origin.is_none() {
                                tb.chiburi.pending_origin =
                                    Some(v3_add(blade.base, v3_mul(sub3(blade.tip, blade.base), 0.92)));
                            }
                        }
                        if let Some(mut f) = fired {
                            if near_living_target(blade.base, blade.tip, blood_ctx.near_npcs) {
                                f.target_near = true;
                            }
                            if !f.target_near {
                                do_chiburi = Some((f.outgoing, f.pending_origin));
                            }
                        }
                    } else {
                        // Mantis Chiburi (`blade_blood.lua:889-915`).
                        let hm = hand_move.unwrap();
                        if tb.chiburi.armed && (now - tb.chiburi.start) > CHIBURI_WINDOW {
                            tb.chiburi = ChiburiTrack::default();
                        }
                        if tb.chiburi.armed {
                            let forward = dot3(hm, tb.chiburi.direction);
                            tb.chiburi.travel += forward.max(0.0);
                            let braking = hand_speed <= tb.chiburi.peak_speed * CHIBURI_STOP_RATIO
                                || move_dir.is_some_and(|md| dot3(md, tb.chiburi.direction) < -0.5);
                            if braking {
                                if tb.chiburi.travel >= CHIBURI_MIN_TRAVEL
                                    && tb.chiburi.duration >= CHIBURI_MIN_DURATION
                                    && tb.chiburi.frames >= 2
                                    && tb.chiburi.peak_speed >= CHIBURI_PEAK_SPEED
                                {
                                    do_chiburi = Some((tb.chiburi.direction, None));
                                }
                                tb.chiburi = ChiburiTrack::default();
                            } else if forward > 0.0 {
                                tb.chiburi.duration += dt;
                                tb.chiburi.frames += 1;
                                tb.chiburi.peak_speed = tb.chiburi.peak_speed.max(hand_speed);
                            }
                        } else if let Some(md) = move_dir {
                            if hand_speed >= CHIBURI_ARM_SPEED && dot3(md, axis).abs() <= CHIBURI_AXIS_MAX_DOT {
                                tb.chiburi = ChiburiTrack {
                                    armed: true,
                                    sword: false,
                                    pivot: false,
                                    direction: md,
                                    outgoing: md,
                                    net: hm,
                                    peak_speed: hand_speed,
                                    start: now,
                                    last_at: now,
                                    travel: move_len,
                                    duration: dt,
                                    frames: 1,
                                    stopped: false,
                                    target_near: false,
                                    pending_origin: None,
                                };
                            }
                        }
                    }

                    // Passive blood dripping along sliding blade points (`blade_blood.lua:919-933`).
                    let drip_lvl = if sword { tb.wet } else { tb.blood };
                    if do_chiburi.is_none()
                        && drip_lvl >= DRIP_MIN_LEVEL
                        && speed <= DRIP_MAX_SPEED
                        && now >= tb.drip_at
                    {
                        tb.drip_step = tb.drip_step.wrapping_add(1);
                        let t = 0.62 + ((tb.drip_step * 3) % 4) as f32 * 0.11;
                        do_drip_origin = Some(v3_add(blade.base, v3_mul(sub3(blade.tip, blade.base), t)));
                        if sword {
                            tb.wet = (tb.wet - DRIP_COST).max(0.0);
                        } else {
                            tb.blood = (tb.blood - DRIP_COST).max(0.0);
                            tb.wet = tb.blood;
                        }
                        let interval = 0.45 + (1.0 - (if sword { tb.wet } else { tb.blood })) * (1.20 - 0.45);
                        tb.drip_at = now + f64::from(interval.clamp(0.45, 1.20));
                    }
                }
            }
        }

        if wipe_cleaned {
            play_haptic(if side == 0 { 1 } else { 2 }, 0.52, 42.0);
        }
        if let Some(origin) = do_drip_origin {
            self.spawn_passive_blood_drop(side, origin);
        }
        if let Some((dir, cached_origin)) = do_chiburi {
            self.execute_chiburi(player, blade, side, dir, cached_origin, now);
        }
    }

    fn spawn_passive_blood_drop(&mut self, side: usize, origin: [f32; 3]) {
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return;
        }
        let end = [origin[0], origin[1], origin[2] - DRIP_RAY_DROP];
        let hit = ray_world_blood(&sq, origin, end, false);
        let remaining = match hit {
            Some(h) => {
                let depth = (origin[2] - h.pos[2]).max(0.0);
                (2.0 * depth / DROP_GRAVITY).sqrt()
            }
            None => 0.75,
        };
        if super::depot_has("pco_vr\\mantis\\pco_mantis_blood_drop.effect") {
            let _ = spawn_fx_simple("pco_vr\\mantis\\pco_mantis_blood_drop.effect", origin, [0.0, 0.0, 1.0]);
        }
        if self.pending_drops.len() < 32 {
            self.pending_drops.push(FallingDrop { remaining, hit, side });
        }
    }

    fn tick_falling_drops(&mut self, dt: f32) {
        let mut i = 0;
        while i < self.pending_drops.len() {
            self.pending_drops[i].remaining -= dt;
            if self.pending_drops[i].remaining <= 0.0 {
                let drop = self.pending_drops.swap_remove(i);
                if let Some(hit) = drop.hit {
                    let _ = drop.side;
                    self.place_drip_decal(hit.pos, hit.normal);
                }
            } else {
                i += 1;
            }
        }
    }

    fn place_drip_decal(&mut self, pos: [f32; 3], normal: [f32; 3]) -> bool {
        self.step_seq = self.step_seq.wrapping_add(1);
        let at = v3_add(pos, v3_mul(normal, 0.008));
        let path = if super::depot_has("pco_vr\\mantis\\pco_mantis_blood_dot.effect") {
            "pco_vr\\mantis\\pco_mantis_blood_dot.effect"
        } else {
            "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_ground.effect"
        };
        if let Some(fx) = spawn_fx_simple(path, at, normal) {
            self.push_blood_decal(fx);
            self.drip_count += 1;
            return true;
        }
        false
    }

    fn execute_chiburi(
        &mut self,
        player: &Handle,
        blade: &BladeGeom,
        side: usize,
        flick_dir: [f32; 3],
        cached_origin: Option<[f32; 3]>,
        now: f64,
    ) {
        let sword = blade.is_katana || blade.is_knife;
        if sword {
            self.tb[side].blood = 0.0;
            self.tb[side].wet = 0.0;
            self.tb[side].faces = 0;
            self.tb[side].wipe = None;
        } else {
            self.tb[side].blood = (self.tb[side].blood - CHIBURI_CLEAN).max(0.0);
            if self.tb[side].blood < DRIP_MIN_LEVEL {
                self.tb[side].blood = 0.0;
            }
            self.tb[side].wet = self.tb[side].blood;
        }
        self.tb[side].chiburi_at = now;
        self.tb[side].chiburi = ChiburiTrack::default();
        self.tb[side].drip_at = now + 0.45;
        self.chiburi_count += 1;
        play_sound(player, "w_cyb_mantis_whoosh_fast");
        play_haptic(if side == 0 { 1 } else { 2 }, 0.55, 40.0);

        let dir = norm3(flick_dir);
        let origin = cached_origin.unwrap_or_else(|| v3_add(blade.base, v3_mul(sub3(blade.tip, blade.base), 0.92)));
        let velocity = v3_mul(dir, TRAIL_SPEED);
        let mut duration = TRAIL_TIME;
        let mut hit: Option<SurfaceHit> = None;

        // Extended parabolic projection (`blade_blood.lua:731-755`): 13 × 0.04 s + up to 8 × 0.08 s.
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if !sq.is_null() {
            let vz = velocity[2];
            let end_time = (vz + (vz * vz + 2.0 * DROP_GRAVITY * DRIP_RAY_DROP).sqrt()) / DROP_GRAVITY;
            let initial = (TRAIL_TIME / TRAIL_STEP + 0.5).floor() as i32;
            let mut from = origin;
            let mut previous = 0.0f32;
            for step in 1..=(initial + 8) {
                if previous >= end_time {
                    break;
                }
                let t = if step <= initial {
                    (step as f32 * TRAIL_STEP).min(end_time)
                } else {
                    (previous + 0.08).min(end_time)
                };
                let to = [
                    origin[0] + velocity[0] * t,
                    origin[1] + velocity[1] * t,
                    origin[2] + velocity[2] * t - 0.5 * DROP_GRAVITY * t * t,
                ];
                if let Some(h) = ray_world_blood(&sq, from, to, true) {
                    let seg = sub3(to, from);
                    let denom = dot3(seg, seg).max(1e-12);
                    let f = (dot3(sub3(h.pos, from), seg) / denom).clamp(0.0, 1.0);
                    hit = Some(h);
                    duration = previous + f * (t - previous);
                    break;
                }
                from = to;
                previous = t;
            }
        }

        let fx = if !sword && duration >= 0.045 && super::depot_has("pco_vr\\mantis\\pco_mantis_blood_flick.effect") {
            let up = if dir[2].abs() < 0.94 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
            spawn_fx_oriented("pco_vr\\mantis\\pco_mantis_blood_flick.effect", origin, dir, up)
        } else {
            None
        };
        let fx_active = fx.is_some();
        if let Some(old) = self.trails[side].replace(BloodTrail {
            origin,
            velocity,
            duration,
            elapsed: 0.0,
            hit,
            spawned: 0,
            fx,
            fx_active,
            side,
        }) {
            clear_blood_trail(old);
        }
        self.advance_trail_slot(side, 0.0, false);
    }

    fn advance_trail_slot(&mut self, side: usize, dt: f32, detached: bool) {
        let slot = if detached {
            &mut self.detached_trails[side]
        } else {
            &mut self.trails[side]
        };
        let Some(trail) = slot.as_mut() else {
            return;
        };
        trail.elapsed += dt;
        if trail.elapsed < trail.duration {
            // Emit ballistic droplets in flight (`blade_blood.lua:391-412`).
            let limit = if !trail.fx_active {
                TRAIL_DROPLETS
            } else if trail.duration >= 0.09 {
                1
            } else {
                0
            };
            let drop_fx = "pco_vr\\mantis\\pco_mantis_blood_drop.effect";
            let has_drop_fx = super::depot_has(drop_fx);
            while trail.spawned < limit && trail.elapsed >= trail.spawned as f32 * TRAIL_INTERVAL {
                let delay = trail.spawned as f32 * TRAIL_INTERVAL;
                let t = (trail.elapsed - delay).max(0.0);
                let pos = [
                    trail.origin[0] + trail.velocity[0] * t,
                    trail.origin[1] + trail.velocity[1] * t,
                    trail.origin[2] + trail.velocity[2] * t - 0.5 * DROP_GRAVITY * t * t,
                ];
                if has_drop_fx {
                    let _ = spawn_fx_simple(drop_fx, pos, [0.0, 0.0, 1.0]);
                }
                trail.spawned += 1;
            }
            return;
        }

        // Impact time reached: clear flight FX and place landing decal + surface-continuity streak (`blade_blood.lua:430-459`).
        let finished = slot.take().unwrap();
        let hit = finished.hit;
        let vel = finished.velocity;
        let dur = finished.duration;
        let _ = finished.side;
        clear_blood_trail(finished);

        let Some(hit) = hit else {
            return;
        };
        let point = hit.pos;
        let normal = hit.normal;
        let incoming = [vel[0], vel[1], vel[2] - DROP_GRAVITY * dur];
        let proj = sub3(incoming, v3_mul(normal, dot3(incoming, normal)));
        let tangent = (len3(proj) > 1e-4).then(|| norm3(proj));
        let is_floor = normal[2] >= 0.65; // strictly >= 0.65 (excludes ceilings!)
        let primary_path = if is_floor {
            "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_ground.effect"
        } else {
            "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_wall.effect"
        };
        let at = v3_add(point, v3_mul(normal, 0.009));
        let placed = match tangent {
            Some(tg) => spawn_fx_oriented(primary_path, at, tg, normal),
            None => spawn_fx_simple(primary_path, at, normal),
        };
        if let Some(fx) = placed {
            self.push_blood_decal(fx);
        } else {
            self.place_drip_decal(point, normal);
        }

        if let Some(tg) = tangent {
            let streak_path = "pco_vr\\mantis\\pco_mantis_blood_trail.effect";
            if super::depot_has(streak_path) {
                let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
                if !sq.is_null() {
                    let center = sub3(point, v3_mul(tg, 0.33));
                    let from = v3_add(center, v3_mul(normal, 0.08));
                    let to = sub3(center, v3_mul(normal, 0.12));
                    if let Some(surf) = ray_world_blood(&sq, from, to, true) {
                        if dot3(surf.normal, normal) >= 0.85 {
                            if let Some(fx) = spawn_fx_oriented(
                                streak_path,
                                v3_add(surf.pos, v3_mul(normal, 0.009)),
                                tg,
                                normal,
                            ) {
                                self.push_blood_decal(fx);
                            }
                        }
                    }
                }
            }
        }
    }

    fn push_blood_decal(&mut self, handle: Handle) {
        if self.blood_decals.len() >= MAX_BLOOD_DECALS {
            if let Some(old) = self.blood_decals.pop_front() {
                rt::call(&old.handle, "Kill", &[]);
            }
        }
        self.blood_decals.push_back(TimedFx { handle, ttl: BLOOD_DECAL_TTL });
    }

    fn tick_blood_decal_ttl(&mut self, dt: f32) {
        let mut i = 0;
        while i < self.blood_decals.len() {
            self.blood_decals[i].ttl -= dt;
            if self.blood_decals[i].ttl <= 0.0 {
                if let Some(old) = self.blood_decals.remove(i) {
                    rt::call(&old.handle, "Kill", &[]);
                }
            } else {
                i += 1;
            }
        }
    }

    fn sync_visual_overlays(&mut self, player: &Handle, weapon: &Handle, side: usize, blade: &BladeGeom) {
        if weapon.is_null() || blade.is_hybrid {
            return;
        }
        let wid = crate::mechanics::melee::entity_id(weapon);
        let stage = if blade.is_katana {
            ((self.tb[side].heat * 8.0).round() as i32).clamp(0, 8)
        } else {
            ((self.tb[side].heat * 30.0).round() as i32).clamp(0, 30)
        };
        let stained = self.tb[side].blood >= 0.12;
        let faces = self.tb[side].faces;
        if self.tb[side].last_stage_applied == stage
            && self.tb[side].last_blood_applied == stained
            && self.tb[side].last_faces_applied == faces
        {
            return;
        }
        self.tb[side].last_stage_applied = stage;
        self.tb[side].last_blood_applied = stained;
        self.tb[side].last_faces_applied = faces;

        if blade.is_katana || blade.is_knife {
            if self.cached_katana_eid != wid {
                self.cached_katana_eid = wid;
                let overlay = rt::obj(weapon, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_finish").0)]);
                self.cached_katana_overlay = if overlay.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&overlay) };
            }
            let ov = self.cached_katana_overlay.lock();
            if !ov.is_null() {
                let mask = blade_finish_chunk_mask(self.tb[side].blood, stage, faces, blade.is_knife);
                rt::call(&ov, "Toggle", &[A::B(mask != 0)]);
                if let Some(f) = rt::field(&ov, "chunkMask") {
                    unsafe { *(f.ptr as *mut u64) = mask };
                }
            }
        } else {
            const LEFT_EDGE_HASH: u64 = 12_670_533_389_191_713_348;
            const RIGHT_EDGE_HASH: u64 = 6_428_493_069_994_195_059;
            if self.cached_mantis_eid != wid || (self.cached_mantis_edges[0].lock().is_null() && self.cached_mantis_edges[1].lock().is_null()) {
                self.cached_mantis_eid = wid;
                self.cached_mantis_edges = [WeakHandle::null(), WeakHandle::null()];
                self.tb[0].base_appearance = None;
                self.tb[1].base_appearance = None;
                let mut extra_owners: Vec<Handle> = Vec::new();
                for slot in ["AttachmentSlots.WeaponRight", "AttachmentSlots.WeaponLeft", "AttachmentSlots.LeftArm", "AttachmentSlots.RightArm"] {
                    let it = crate::mechanics::belt::in_slot(player, slot);
                    if !it.is_null() {
                        extra_owners.push(it);
                    }
                }
                for owner in [weapon, player].into_iter().chain(extra_owners.iter()) {
                    for &[inst, _] in unsafe { crate::anim_lookup::components(owner.instance as usize) } {
                        if inst == 0 {
                            continue;
                        }
                        let h = unsafe { Handle::from_instance(inst as *mut _) };
                        if h.is_null() || (!r::is_a(&h, "entMeshComponent") && !r::is_a(&h, "entSkinnedMeshComponent")) {
                            continue;
                        }
                        let mh = rt::field(&h, "mesh")
                            .map(|f| unsafe { *(f.ptr as *const u64) })
                            .unwrap_or(0);
                        if mh == LEFT_EDGE_HASH {
                            self.cached_mantis_edges[0] = WeakHandle::from_handle(&h);
                        } else if mh == RIGHT_EDGE_HASH {
                            self.cached_mantis_edges[1] = WeakHandle::from_handle(&h);
                        }
                    }
                }
            }
            let comp = self.cached_mantis_edges[side].lock();
            if !comp.is_null() && super::depot_has("pco_vr\\mantis\\blade_heat.xbm") {
                // Preserve non-default Mantis base appearance (`max_tac`/`electric`/`chemical`) (`blade_heat.lua:207-211`).
                let cold = self.tb[side].base_appearance.get_or_insert_with(|| {
                    let cur = rt::field(&comp, "meshAppearance")
                        .map(|f| CName(unsafe { *(f.ptr as *const u64) }).text())
                        .unwrap_or_default();
                    strip_heat_blood_appearance(&cur)
                });
                let app = if stage > 0 {
                    if stained {
                        format!("pco_heat_{cold}_{stage}_blood")
                    } else {
                        format!("pco_heat_{cold}_{stage}")
                    }
                } else if stained {
                    format!("pco_blood_{cold}")
                } else {
                    cold.clone()
                };
                crate::engine_objects::component_change_appearance(&comp, CName::hashed(&app).0, false);
            }
        }
    }

    /// Post-mortem corpse dismemberment with real CP2077 `LegLeft`/`LegRight`/`LeftForeArm`/`RightForeArm` slots,
    /// axial-thrust rejection (`|dot(dir, axis)| > 0.68`), per-corpse severed bitmask, and SFX!
    fn try_corpse_dismember(
        &mut self,
        player: &Handle,
        side: usize,
        blade: &BladeGeom,
        contact: &WorldContact,
        now: f64,
    ) -> bool {
        let npc = contact.entity.lock();
        if npc.is_null() || !r::is_a(&npc, "NPCPuppet") || !r::b(&npc, "IsDead", &[]) {
            return false;
        }
        // Reject axial thrust (must slash transversely across limb, `|dot(velDir, axis)| <= 0.68`).
        let axis = norm3(sub3(blade.tip, blade.base));
        if len3(blade.vel) > 1e-4 && dot3(norm3(blade.vel), axis).abs() > 0.68 {
            return false;
        }
        let dcomp = rt::obj(&npc, "GetDismembermentComponent", &[]);
        if dcomp.is_null() {
            return false;
        }
        let baseline = dismembered_count(&dcomp);
        let Some((part_idx, part_name)) = closest_corpse_body_part(&npc, contact.pos) else {
            return false;
        };
        let eid = crate::mechanics::melee::entity_id(&npc);
        self.corpse_severed.retain(|_, &mut (_, t)| now - t < 60.0);
        let bit = 1u32 << part_idx;
        if let Some(&(mask, _)) = self.corpse_severed.get(&eid) {
            if (mask & bit) != 0 {
                return false;
            }
        }
        let entry = self.corpse_severed.entry(eid).or_insert((0, now));
        entry.0 |= bit;
        entry.1 = now;

        let part_enum = r::ev("gameDismBodyPart", part_name);
        let wound_clean = r::ev("gameDismWoundType", "CLEAN");
        let hp4 = [contact.pos[0], contact.pos[1], contact.pos[2], 1.0f32];
        rt::static_call(
            "DismembermentComponent",
            "RequestDismemberment",
            &[A::H(&npc), A::N(part_enum), A::N(wound_clean), A::P(hp4.as_ptr().cast()), A::B(true)],
        );
        play_sound(player, if side == 0 { "w_cyb_finisher_mantis01_hit_L" } else { "w_cyb_finisher_mantis01_hit_R" });
        self.corpse_dismember_count += 1;
        self.corpse_retries.push(CorpseDismRetry {
            npc: WeakHandle::from_handle(&npc),
            part_enum,
            hit_pos: contact.pos,
            baseline,
            tries: 0,
            due_at: now + 0.06,
        });
        true
    }

    fn tick_corpse_retries(&mut self, now: f64) {
        let mut i = 0;
        while i < self.corpse_retries.len() {
            if now < self.corpse_retries[i].due_at {
                i += 1;
                continue;
            }
            let npc = self.corpse_retries[i].npc.lock();
            if npc.is_null() || !r::b(&npc, "IsDead", &[]) {
                self.corpse_retries.swap_remove(i);
                continue;
            }
            let dcomp = rt::obj(&npc, "GetDismembermentComponent", &[]);
            if dcomp.is_null() || dismembered_count(&dcomp) > self.corpse_retries[i].baseline {
                self.corpse_retries.swap_remove(i);
                continue;
            }
            let hp = self.corpse_retries[i].hit_pos;
            let hp4 = [hp[0], hp[1], hp[2], 1.0f32];
            if self.corpse_retries[i].tries < 2 {
                self.corpse_retries[i].tries += 1;
                self.corpse_retries[i].due_at = now + 0.06;
                let clean = r::ev("gameDismWoundType", "CLEAN");
                rt::static_call(
                    "DismembermentComponent",
                    "RequestDismemberment",
                    &[A::H(&npc), A::N(self.corpse_retries[i].part_enum), A::N(clean), A::P(hp4.as_ptr().cast()), A::B(true)],
                );
                i += 1;
            } else {
                // 0.9.33 (`world_combat.reds:43-47`): abandon cleanly after 2 failed CLEAN retries (never HOLE).
                self.corpse_retries.swap_remove(i);
            }
        }
    }
}

fn strip_heat_blood_appearance(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("pco_heat_") {
        let rest = rest.strip_suffix("_blood").unwrap_or(rest);
        if let Some((base, _stage)) = rest.rsplit_once('_') {
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    if let Some(base) = name.strip_prefix("pco_blood_") {
        if !base.is_empty() {
            return base.to_string();
        }
    }
    if name.is_empty() || name == "None" { "default".to_string() } else { name.to_string() }
}

fn play_surface_cue(player: &Handle, fam: SurfaceFamily, speed: f32) {
    let cue = match fam {
        SurfaceFamily::Glass => "w_cyb_mantis_ring",
        SurfaceFamily::Fabric | SurfaceFamily::Wood => "w_cyb_mantis_whoosh_fast",
        SurfaceFamily::Metal | SurfaceFamily::MetalCar if speed >= 2.2 => "w_cyb_mantis_scrape_fast",
        _ => "w_cyb_mantis_scrape_medium",
    };
    play_sound(player, cue);
}

/// 1:1 `world_combat.reds:1217-1234` (`PCOMantisStopMeleeBlood`): clears stuck vanilla blood loops & blackboard.
pub fn stop_vanilla_melee_blood(player: &Handle, weapon: &Handle) {
    if weapon.is_null() {
        return;
    }
    let fx_action = r::ev("gamedataFxAction", "MeleeHit");
    if fx_action >= 0.0 && !player.is_null() {
        let bb = crate::mechanics::lobby_ink::new("worldEffectBlackboard");
        if !bb.is_null() {
            rt::call(&bb, "SetValue", &[A::Name(CName::hashed("value").0), A::N(0.0)]);
            rt::static_call(
                "WeaponObject",
                "StopWeaponEffects",
                &[A::H(player), A::H(weapon), A::N(fx_action), A::H(&bb)],
            );
        }
        rt::static_call(
            "WeaponObject",
            "StopWeaponEffects",
            &[A::H(player), A::H(weapon), A::N(fx_action)],
        );
    }
    for ev_name in ["blood", "blood_dripping", "melee_hit", "melee_blood"] {
        let h = CName::hashed(ev_name).0;
        rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(weapon), A::Name(h)]);
        rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(weapon), A::Name(h)]);
    }
    super::set_obj_f32(weapon, "m_meleeHitEffectValue", 0.0);
    if let Some(f) = rt::field(weapon, "m_meleeHitEffectBlackboard") {
        let cur = f.handle();
        if !cur.is_null() {
            rt::call(&cur, "SetValue", &[A::Name(CName::hashed("value").0), A::N(0.0)]);
        }
    }
    super::set_obj_handle(weapon, "m_meleeHitEffectBlackboard", &Handle::null());
}

/// 1:1 `katana.lua:561` + `tests/mantis_blade_wipe.lua:168-174` per-face blood & heat chunkMask.
#[inline]
pub fn blade_finish_chunk_mask(blood: f32, heat_stage: i32, faces: u8, is_knife: bool) -> u64 {
    let blood_tier = if blood >= 0.65 {
        3
    } else if blood >= 0.35 {
        2
    } else if blood >= 0.12 {
        1
    } else {
        0
    };
    let mut mask = 0u64;
    if blood_tier > 0 && faces != 0 {
        let stain = 1u64 << (blood_tier - 1);
        if is_knife {
            let mult = match faces & 3 {
                1 => 1u64,
                2 => 8u64,
                3 => 9u64,
                _ => 0u64,
            };
            mask |= stain * mult;
        } else {
            mask |= stain;
        }
    }
    if !is_knife && heat_stage > 0 {
        mask |= 1u64 << (2 + (heat_stage.clamp(1, 8) as u32));
    }
    mask
}

/// 1:1 `impale.lua:296-298` transverse slash speed (`across = speed * sqrt(max(0, 1 - along^2))`).
#[inline]
pub fn transverse_blade_speed(blade: &BladeGeom) -> f32 {
    let spd = len3(blade.vel);
    if spd <= 1e-4 {
        return 0.0;
    }
    let axis = norm3(sub3(blade.tip, blade.base));
    let along = dot3(v3_mul(blade.vel, 1.0 / spd), axis);
    spd * (1.0 - along * along).max(0.0).sqrt()
}

fn clear_blood_trail(trail: BloodTrail) {
    if let Some(fx) = trail.fx {
        if !fx.is_null() {
            rt::call(&fx, "Kill", &[]);
        }
    }
}

/// 1:1 `blade_blood.lua:247-290`: 3-tier world raycast (`Static` -> `Terrain` -> `Bullet logic` w/ origin guard).
fn ray_world_blood(sq: &Handle, from: [f32; 3], to: [f32; 3], projection: bool) -> Option<SurfaceHit> {
    let mut tr = TraceHit::default();
    if raycast_group(sq, from, to, "Static", false, false, &mut tr) && !tr.is_flesh {
        return Some(SurfaceHit { pos: tr.pos, normal: norm3(tr.normal) });
    }
    tr = TraceHit::default();
    if raycast_group(sq, from, to, "Terrain", false, false, &mut tr) && !tr.is_flesh {
        return Some(SurfaceHit { pos: tr.pos, normal: norm3(tr.normal) });
    }
    tr = TraceHit::default();
    if raycast_preset(sq, from, to, "Bullet logic", false, &mut tr) && !tr.is_flesh {
        if projection {
            let d = sub3(tr.pos, from);
            if dot3(d, d) < 0.001 * 0.001 {
                return None;
            }
        }
        return Some(SurfaceHit { pos: tr.pos, normal: norm3(tr.normal) });
    }
    None
}

/// 1:1 `blade_blood.lua:632-646`: reject sword chiburi when sweeping within 0.48 m XY of a living NPC.
fn near_living_target(base: [f32; 3], tip: [f32; 3], npcs: &[[f32; 3]]) -> bool {
    if npcs.is_empty() {
        return false;
    }
    let dx = tip[0] - base[0];
    let dy = tip[1] - base[1];
    let d2 = (dx * dx + dy * dy).max(1e-6);
    let min_z = base[2].min(tip[2]);
    let max_z = base[2].max(tip[2]);
    for p in npcs {
        if max_z >= p[2] - 0.10 && min_z <= p[2] + 2.10 {
            let x = p[0] - base[0];
            let y = p[1] - base[1];
            let t = ((x * dx + y * dy) / d2).clamp(0.0, 1.0);
            let ex = x - t * dx;
            let ey = y - t * dy;
            if ex * ex + ey * ey <= 0.48 * 0.48 {
                return true;
            }
        }
    }
    false
}

/// Exact 1:1 `blade_blood.lua:651-711` (`swordFlick`).
#[allow(clippy::too_many_arguments)]
fn step_sword_flick(
    f: &mut ChiburiTrack,
    wait_stop_until: &mut Option<f64>,
    now: f64,
    dt: f32,
    axis: [f32; 3],
    move_vec: [f32; 3],
    dir: Option<[f32; 3]>,
    speed: f32,
    distance: f32,
    pivot: bool,
    knife: bool,
) -> Option<ChiburiTrack> {
    if let Some(until) = *wait_stop_until {
        if speed <= SWORD_STOP || now > until {
            *wait_stop_until = None;
        } else {
            return None;
        }
    }
    let reject = |f: &mut ChiburiTrack, wait_stop: &mut Option<f64>, is_turn: bool| {
        *f = ChiburiTrack::default();
        if is_turn && speed > SWORD_STOP {
            *wait_stop = Some(now + 0.30);
        }
    };
    if f.armed && (!f.sword || ((now - f.start) > SWORD_WINDOW && !f.stopped)) {
        reject(f, wait_stop_until, false);
        return None;
    }
    if !f.armed {
        if let Some(d) = dir {
            if speed >= SWORD_ARM && d[2] <= SWORD_MAX_UP_Z && dot3(d, axis).abs() <= CHIBURI_AXIS_MAX_DOT {
                *f = ChiburiTrack {
                    armed: true,
                    sword: true,
                    pivot,
                    direction: d,
                    outgoing: d,
                    net: move_vec,
                    peak_speed: speed,
                    start: now,
                    last_at: now,
                    travel: distance,
                    duration: dt,
                    frames: 1,
                    stopped: false,
                    target_near: false,
                    pending_origin: None,
                };
            }
        }
        return None;
    }
    if (now - f.last_at) > f64::from((dt + 0.04).max(0.095)) {
        reject(f, wait_stop_until, false);
        return None;
    }
    f.last_at = now;
    if !f.stopped {
        let mut travel_req = if f.pivot {
            if f.peak_speed >= 3.55 || knife { SWORD_PIVOT_SHORT } else { SWORD_PIVOT_TRAVEL }
        } else {
            SWORD_TRAVEL
        };
        let min_peak = if f.pivot { SWORD_PIVOT_PEAK } else { SWORD_PEAK };
        let forward = dot3(move_vec, f.outgoing);
        let ready = f.travel >= travel_req && f.peak_speed >= min_peak;
        let rebound_max = if ready {
            (f.peak_speed * 0.55).max(2.10).min(6.0)
        } else {
            2.10
        };
        let rebound = forward < 0.0 && speed <= f.peak_speed * 0.62 && speed <= rebound_max;
        let turn_dot = if ready { -0.15 } else { 0.10 };
        if let Some(d) = dir {
            if speed > SWORD_STOP && !rebound && dot3(d, f.outgoing) < turn_dot {
                reject(f, wait_stop_until, true);
                return None;
            }
        }
        if forward > 0.0 {
            f.net = v3_add(f.net, move_vec);
            f.travel = len3(f.net);
            f.peak_speed = f.peak_speed.max(speed);
            if speed >= 0.60 {
                f.frames += 1;
                f.duration += dt;
            }
            if let Some(d) = dir {
                if speed >= SWORD_ARM.max(f.peak_speed * 0.55) {
                    let a = 1.0 - (-dt / 0.018).exp();
                    let mixed = [
                        f.outgoing[0] + (d[0] - f.outgoing[0]) * a,
                        f.outgoing[1] + (d[1] - f.outgoing[1]) * a,
                        f.outgoing[2] + (d[2] - f.outgoing[2]) * a,
                    ];
                    f.outgoing = if len3(mixed) > 1e-5 { norm3(mixed) } else { d };
                }
            }
        }
        travel_req = if f.pivot {
            if f.peak_speed >= 3.55 || knife { SWORD_PIVOT_SHORT } else { SWORD_PIVOT_TRAVEL }
        } else {
            SWORD_TRAVEL
        };
        let stop_limit = SWORD_STOP.min(f.peak_speed * SWORD_STOP_RATIO);
        if speed > stop_limit && !rebound {
            return None;
        }
        if f.outgoing[2] > SWORD_MAX_UP_Z {
            reject(f, wait_stop_until, false);
            return None;
        }
        let slow_sweep = f.travel > 0.18 && f.duration > 0.14 && f.peak_speed < 3.05;
        let min_frames = if f.pivot { 3 } else { 2 };
        if slow_sweep
            || (f.duration > 0.23 && f.peak_speed < 3.8)
            || f.travel < travel_req
            || f.duration < 0.026
            || f.frames < min_frames
            || f.peak_speed < min_peak
        {
            reject(f, wait_stop_until, false);
            return None;
        }
        if f.travel > 0.14 {
            f.stopped = true;
            return None;
        }
    }
    let done = *f;
    *f = ChiburiTrack::default();
    Some(done)
}

fn release_cloth_contact(tb: &mut HandThermalBlood, side: usize) {
    let was_applied = tb.cloth.is_some_and(|c| c.applied);
    tb.cloth = None;
    tb.wipe = None;
    tb.approach = None;
    if was_applied {
        cvr_rig::vrik::sword_pair::set_wipe_offset(side as i32, None);
    }
}

/// Pure geometry of `blade_wipe.lua:17-43` (`contact`).
/// Returns `(Some((depth, s, normal, face)), None)` on contact, or `(None, Some((gap_over, normal)))` on near approach.
#[allow(clippy::type_complexity)]
fn eval_wipe_limb_contact(
    a: [f32; 3],
    ab: [f32; 3],
    scale: f32,
    n: [f32; 3],
    p: [f32; 3],
    q: [f32; 3],
    radius: f32,
    previous: Option<[f32; 3]>,
    approach: Option<[f32; 3]>,
) -> (Option<(f32, f32, [f32; 3], Option<u8>)>, Option<(f32, [f32; 3])>) {
    let pq = sub3(q, p);
    let f = dot3(pq, pq);
    if !(0.12 * 0.12..=0.65 * 0.65).contains(&f) {
        return (None, None);
    }
    let pa = sub3(a, p);
    let b_dot = dot3(ab, pq);
    let c_dot = dot3(ab, pa);
    let d_dot = dot3(pq, pa);
    let den = scale * f - b_dot * b_dot;
    let mut s = if den > 1e-8 { ((b_dot * d_dot - c_dot * f) / den).clamp(0.0, 1.0) } else { 0.5 };
    let t = ((b_dot * s + d_dot) / f).clamp(0.0, 1.0);
    s = ((b_dot * t - c_dot) / scale).clamp(0.0, 1.0);
    // Outward from limb toward knife (`blade_wipe.lua:27`).
    let delta = sub3(v3_add(a, v3_mul(ab, s)), v3_add(p, v3_mul(pq, t)));
    let gap = len3(delta);
    if gap > radius + 0.060 {
        return (None, None);
    }
    let mut normal = if gap > 1e-5 { v3_mul(delta, 1.0 / gap) } else { n };
    if gap > radius + 0.025 {
        return (None, Some((gap - radius, normal)));
    }
    let entry = previous.or_else(|| (gap < radius * 0.50).then_some(approach).flatten());
    if let Some(en) = entry {
        if gap < radius * 0.25 || dot3(normal, en) < 0.25 {
            normal = en;
        }
    }
    let flat = dot3(normal, n);
    // Elliptical knife cross-section: 4 mm half-thickness on flat, 15 mm on edge (`blade_wipe.lua:38`).
    let limit = radius + (0.004 * 0.004 * flat * flat + 0.015 * 0.015 * (1.0 - flat * flat).max(0.0)).sqrt();
    if gap > limit + (if previous.is_some() { 0.007 } else { 0.002 }) {
        return (None, Some((gap - radius, normal)));
    }
    let depth = (limit - dot3(delta, normal)).clamp(0.0, 0.10);
    let face = if depth < 0.10 && flat.abs() >= 0.65 {
        Some(if flat > 0.0 { 1u8 } else { 2u8 })
    } else {
        None
    };
    (Some((depth, s, normal, face)), None)
}

/// Exact 1:1 `blade_wipe.lua` 0.9.33: physical cloth collision stop (works dry or wet) + per-face blood wipe.
/// Returns `(touching_cloth, cleaned_face)`.
fn check_knife_wipe(
    tb: &mut HandThermalBlood,
    side: usize,
    blade: &BladeGeom,
    raw_hand_world: Option<[f32; 3]>,
    now: f64,
) -> (bool, Option<u8>) {
    let (mut a, z, flat_n, raw_model) = {
        let mut bpos = [0.0f32; 3];
        let mut brot = [0.0f32; 4];
        let mut byaw = 0.0f32;
        if !unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
            release_cloth_contact(tb, side);
            return (false, None);
        }
        let inv = cvr_rig::vrik::mantis_playback::inverse(&brot);
        let to_model_pt = |p: [f32; 3]| cvr_rig::vrik::mantis_playback::rotate(&inv, &sub3(p, bpos));
        let to_model_dir = |d: [f32; 3]| cvr_rig::vrik::mantis_playback::rotate(&inv, &d);
        let a = to_model_pt(blade.base);
        let z = to_model_pt(blade.tip);
        let n = to_model_dir(blade.normal);
        let n2 = dot3(n, n);
        if (n2 - 1.0).abs() >= 0.05 {
            release_cloth_contact(tb, side);
            return (false, None);
        }
        let raw = raw_hand_world.map(to_model_pt);
        (a, z, v3_mul(n, 1.0 / n2.sqrt()), raw)
    };

    let ab = sub3(z, a);
    let scale = dot3(ab, ab);
    if !(0.07 * 0.07..0.28 * 0.28).contains(&scale) {
        release_cloth_contact(tb, side);
        return (false, None);
    }
    let length = scale.sqrt();
    if tb.cloth.is_some_and(|c| now < c.at || (now - c.at) > 0.08) {
        release_cloth_contact(tb, side);
    }

    // Compensate rendered-offset feedback loop (`blade_wipe.lua:71-84`).
    if let Some(c) = tb.cloth {
        if c.applied {
            if let Some(v) = c.local_base {
                let Some(raw) = raw_model else {
                    release_cloth_contact(tb, side);
                    return (false, None);
                };
                let axis = v3_mul(ab, 1.0 / length);
                let side_ax = cross3(axis, flat_n);
                let goal = v3_add(
                    v3_add(v3_add(raw, v3_mul(flat_n, v[0])), v3_mul(side_ax, v[1])),
                    v3_mul(axis, v[2]),
                );
                let err = sub3(a, goal);
                if dot3(err, err) > 0.20 * 0.20 {
                    release_cloth_contact(tb, side);
                    return (false, None);
                }
                a = goal;
            } else {
                a = sub3(a, v3_mul(c.normal, c.depth));
            }
        }
    }

    let prior = tb.approach.filter(|p| now > p.at && (now - p.at) <= 0.08);
    // Upper arms (17->20, 18->21, r=0.065) and thighs (5->8, 6->9, r=0.096).
    const LIMBS: [(usize, usize, f32); 4] = [
        (17, 20, 0.065),
        (18, 21, 0.065),
        (5, 8, 0.096),
        (6, 9, 0.096),
    ];
    let mut best: Option<(f32, f32, [f32; 3], Option<u8>, usize)> = None;
    let mut near: Option<ApproachCache> = None;
    for (i, &(b0, b1, rad)) in LIMBS.iter().enumerate() {
        if i == side {
            continue;
        }
        let Some(p) = cvr_rig::vrik::fk_bone_model_pos(b0) else { continue };
        let Some(q) = cvr_rig::vrik::fk_bone_model_pos(b1) else { continue };
        let same = tb.cloth.is_some_and(|c| c.limb_idx == i);
        let prev_n = same.then(|| tb.cloth.unwrap().normal);
        let app_n = prior.filter(|pr| pr.limb_idx == i).map(|pr| pr.normal);
        let (hit, hover) = eval_wipe_limb_contact(a, ab, scale, flat_n, p, q, rad, prev_n, app_n);
        if let Some((gap_over, u)) = hover {
            if near.is_none_or(|n0| gap_over < n0.gap) {
                near = Some(ApproachCache { limb_idx: i, normal: u, gap: gap_over, at: now });
            }
        }
        if let Some((d, s, u, f)) = hit {
            if same || best.is_none_or(|(bd, _, _, _, _)| d > bd) {
                best = Some((d, s, u, f, i));
                if same {
                    break;
                }
            }
        }
    }

    let Some((depth, s, normal, face, limb_idx)) = best else {
        release_cloth_contact(tb, side);
        tb.approach = near;
        return (false, None);
    };
    tb.approach = None;

    let fresh = tb.cloth.is_none_or(|c| c.limb_idx != limb_idx);
    if fresh {
        if tb.cloth.is_some() {
            release_cloth_contact(tb, side);
        }
        tb.cloth = Some(ClothContact {
            limb_idx,
            normal,
            depth,
            prev_s: s,
            slip: 0.0,
            at: now,
            applied: false,
            local_base: None,
        });
    }
    let c = tb.cloth.as_mut().unwrap();
    c.at = now;
    c.normal = normal;
    c.depth = depth;
    if c.local_base.is_none() {
        if let Some(raw) = raw_model {
            let axis = v3_mul(ab, 1.0 / length);
            let v = sub3(a, raw);
            c.local_base = Some([dot3(v, flat_n), dot3(v, cross3(axis, flat_n)), dot3(v, axis)]);
        }
    }
    c.applied = cvr_rig::vrik::sword_pair::set_wipe_offset(side as i32, Some(v3_mul(normal, depth)));

    // Continuous cloth rub haptics (`blade_wipe.lua:128-138`): pattern 1 = contact, 16 = slide.
    c.slip += (s - c.prev_s).abs() * length;
    c.prev_s = s;
    let pressure = (depth / 0.035).clamp(0.0, 1.0);
    let slide = (c.slip / 0.035).clamp(0.0, 1.0);
    if now >= tb.cloth_pulse_at && (fresh || pressure > 0.08 || slide > 0.20) {
        let amp = if fresh {
            0.23 + 0.10 * pressure
        } else {
            0.10 + 0.29 * pressure + 0.17 * slide
        };
        let dur = if fresh { 25.0 } else { 18.0 };
        let pat = if fresh { 1 } else { 16 };
        play_haptic_pattern(if side == 0 { 1 } else { 2 }, amp, dur, pat);
        tb.cloth_pulse_at = now + f64::from(0.16 - 0.045 * pressure - 0.04 * slide);
        c.slip = 0.0;
    }

    if tb.blood <= 0.02 || (now - tb.last_blood_at) <= 0.35 {
        tb.wipe = None;
        return (true, None);
    }
    let Some(face) = face else {
        if let Some(ref mut w) = tb.wipe {
            w.done = true;
        }
        return (true, None);
    };
    let Some(ref mut w) = tb.wipe else {
        tb.wipe = Some(WipeTrack { since: now, face, start_s: s, prev_s: s, done: false });
        return (true, None);
    };
    if w.face != face || (s - w.prev_s).abs() * length > 0.085 {
        w.done = true;
    }
    w.prev_s = s;
    if w.done {
        return (true, None);
    }
    w.start_s = w.start_s.min(s);
    let dist = (s - w.start_s) * length;
    if (now - w.since) >= 0.07 && dist >= 0.065f32.min(length * 0.42) {
        w.done = true;
        tb.cloth_pulse_at = now + 0.12;
        return (true, Some(face));
    }
    (true, None)
}

fn create_weapon_melee_attack(weapon: &Handle, player: &Handle, strong: bool) -> Option<Handle> {
    let mut att = if strong {
        rt::obj(weapon, "GetAttack", &[A::Name(CName::hashed("MeleeStrongAttack0").0)])
    } else {
        Handle::null()
    };
    if att.is_null() {
        att = rt::obj(weapon, "GetAttack", &[A::Name(CName::hashed("MeleeComboAttack0").0)]);
    }
    if att.is_null() {
        att = r::o(weapon, "GetCurrentAttack", &[]);
    }
    if att.is_null() {
        return None;
    }
    let rec = r::o(&att, "GetRecord", &[]);
    if rec.is_null() || !r::is_a(&rec, "Attack_Melee_Record") {
        return None;
    }
    let ctx = r::new_struct("AttackInitContext")?;
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &rec);
    r::set_h(&cv, "instigator", player);
    r::set_h(&cv, "source", player);
    r::set_h(&cv, "weapon", weapon);
    let created = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    r::is_a(&created, "Attack_GameEffect").then_some(created)
}

fn dismembered_count(dcomp: &Handle) -> i32 {
    let Some(res) = rt::call(dcomp, "GetDismemberedLimbCount", &[]) else { return 0 };
    let v = Val::of(&res);
    let f = v.f("fleshDismemberments").and_then(|x| x.num()).unwrap_or(0.0) as i32;
    let c = v.f("cyberDismemberments").and_then(|x| x.num()).unwrap_or(0.0) as i32;
    f + c
}

/// 0.9.33 (`impale.lua:19, 270`, `world_combat.reds:57`): limbs & head ONLY (`0..=4`, NO `BODY`),
/// strict `CUT_RADIUS = 0.18 m`, anatomical part bias (`Head +0.03`, `LeftArm/RightArm +0.02`).
fn closest_corpse_body_part(npc: &Handle, hit_pos: [f32; 3]) -> Option<(usize, &'static str)> {
    let slots = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed("Slots").0)]);
    if slots.is_null() {
        return None;
    }
    const CANDIDATES: [(&str, usize, &str, f32); 7] = [
        ("Head", 4, "HEAD", 0.03),
        ("LeftArm", 0, "LEFT_ARM", 0.02),
        ("LeftForeArm", 0, "LEFT_ARM", 0.00),
        ("RightArm", 1, "RIGHT_ARM", 0.02),
        ("RightForeArm", 1, "RIGHT_ARM", 0.00),
        ("LegLeft", 2, "LEFT_LEG", 0.00),
        ("LegRight", 3, "RIGHT_LEG", 0.00),
    ];
    let mut best: Option<(usize, &'static str, f32)> = None;
    for (slot_name, idx, part_name, bias) in CANDIDATES {
        if let Some(frame) = crate::blade_natives::slot_frame(slots.instance, CName::hashed(slot_name).0) {
            let d = len3(sub3(hit_pos, frame.position()));
            if d <= CORPSE_CUT_RADIUS {
                let score = d + bias;
                if best.is_none_or(|(_, _, bs)| score < bs) {
                    best = Some((idx, part_name, score));
                }
            }
        }
    }
    best.map(|(idx, name, _)| (idx, name))
}

/// Exact `world_combat.reds:141-201`: queries TweakDB `VehicleDestruction_Record` wheels first (4/6-wheelers & bikes),
/// then falls back to the 4 standard tire targeting components.
fn try_pop_vehicle_tire(wheeled: &Handle, hit_pos: [f32; 3], is_tire_mat: bool) -> bool {
    let max_dist = if is_tire_mat { 0.90 } else { 0.52 };
    let mut best_idx: i32 = -1;
    let mut best_d = max_dist;

    // 1. TweakDB VehicleDestruction_Record (`GetRecord().Destruction().GetWheelsCount()`).
    let vrec = r::o(wheeled, "GetRecord", &[]);
    if !vrec.is_null() {
        let destr = r::o(&vrec, "Destruction", &[]);
        if !destr.is_null() {
            let count = rt::num(&destr, "GetWheelsCount", &[]).unwrap_or(0.0) as i32;
            for i in 0..count.min(12) {
                let w = rt::obj(&destr, "GetWheelsItem", &[A::N(f64::from(i))]);
                if w.is_null() {
                    continue;
                }
                let intact_hash = rt::call(&w, "Intact", &[])
                    .map(|o| unsafe { *(o.as_ptr() as *const u64) })
                    .unwrap_or(0);
                let mut comp = if intact_hash != 0 {
                    rt::obj(wheeled, "FindComponentByName", &[A::Name(intact_hash)])
                } else {
                    Handle::null()
                };
                if comp.is_null() {
                    let name_hash = rt::call(&w, "Name", &[])
                        .map(|o| unsafe { *(o.as_ptr() as *const u64) })
                        .unwrap_or(0);
                    if name_hash != 0 {
                        comp = rt::obj(wheeled, "FindComponentByName", &[A::Name(name_hash)]);
                    }
                }
                if !comp.is_null() {
                    if let Some(xf) = rt::call(&comp, "GetWorldTransform", &[]) {
                        let wt = crate::blade_natives::WorldTransform(unsafe { *(xf.as_ptr() as *const [u32; 8]) });
                        let d = len3(sub3(hit_pos, wt.position()));
                        if d < best_d {
                            best_d = d;
                            let linked = rt::num(&w, "LinkedTire", &[]).unwrap_or(-1.0) as i32;
                            best_idx = if linked >= 0 { linked } else { i };
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback to standard 4 tire components.
    if best_idx < 0 {
        const NAMES: [&str; 4] = ["front_left_tire", "front_right_tire", "back_left_tire", "back_right_tire"];
        for (i, n) in NAMES.iter().enumerate() {
            let comp = rt::obj(wheeled, "FindComponentByName", &[A::Name(CName::hashed(n).0)]);
            if comp.is_null() {
                continue;
            }
            if let Some(xf) = rt::call(&comp, "GetWorldTransform", &[]) {
                let wt = crate::blade_natives::WorldTransform(unsafe { *(xf.as_ptr() as *const [u32; 8]) });
                let d = len3(sub3(hit_pos, wt.position()));
                if d < best_d {
                    best_d = d;
                    best_idx = i as i32;
                }
            }
        }
    }

    if best_idx >= 0 {
        rt::call(wheeled, "ToggleBrokenTire", &[A::N(f64::from(best_idx)), A::B(true)])
            .is_some_and(|o| Val::of(&o).bool())
    } else {
        false
    }
}

fn is_point_underwater(pt: [f32; 3]) -> bool {
    let pl = crate::mechanics::belt::player();
    if pl.is_null() {
        return false;
    }
    let eid = crate::mechanics::melee::entity_id(&pl);
    let Ok(def) = crate::mechanics::boards::cached_definition("PlayerStateMachine") else { return false };
    let Ok(bb) = crate::mechanics::boards::local_board(eid, &def) else { return false };
    if bb.is_null() {
        return false;
    }
    let Ok(f) = crate::mechanics::boards::cached_field("PlayerStateMachine", "Swimming") else { return false };
    let swim = rt::num(&bb, "GetInt", &[A::P(f)]).unwrap_or(0.0) as i32;
    if swim > 0 {
        return true;
    }
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return false;
    }
    let mut tr = TraceHit::default();
    raycast_preset(&sq, [pt[0], pt[1], pt[2] + 0.35], [pt[0], pt[1], pt[2] - 0.02], "Water", false, &mut tr)
        && pt[2] < tr.pos[2] - 0.015
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_damage_and_ignition_match_bp_curve() {
        assert_eq!(thermal_bonus_damage(100.0, 0.30), 0.0);
        assert!((thermal_bonus_damage(100.0, 1.0) - 10.0).abs() < 1e-4);
        assert!((thermal_bonus_damage(500.0, 1.0) - 12.0).abs() < 1e-4);
        assert_eq!(thermal_ignite_chance(0.35), 0.0);
        assert!((thermal_ignite_chance(0.38) - 0.08).abs() < 1e-4);
        assert!((thermal_ignite_chance(1.0) - 0.35).abs() < 1e-4);
    }

    #[test]
    fn strip_heat_blood_preserves_custom_mantis_appearances() {
        assert_eq!(strip_heat_blood_appearance("max_tac"), "max_tac");
        assert_eq!(strip_heat_blood_appearance("pco_heat_max_tac_17_blood"), "max_tac");
        assert_eq!(strip_heat_blood_appearance("pco_heat_electric_4"), "electric");
        assert_eq!(strip_heat_blood_appearance("pco_blood_chemical"), "chemical");
        assert_eq!(strip_heat_blood_appearance("default"), "default");
    }

    #[test]
    fn spark_materials_match_bp_policy() {
        assert!(spark_min_speed(SurfaceFamily::Metal).is_some());
        assert!(spark_min_speed(SurfaceFamily::MetalCar).is_some());
        assert!(spark_min_speed(SurfaceFamily::Concrete).is_some());
        assert!(spark_min_speed(SurfaceFamily::Wood).is_none());
        assert!(spark_min_speed(SurfaceFamily::Glass).is_none());
        assert!(spark_min_speed(SurfaceFamily::Fabric).is_none());
    }

    #[test]
    fn knife_chunk_mask_separates_both_faces() {
        assert_eq!(blade_finish_chunk_mask(0.80, 0, 3, true), 4 * 9);
        assert_eq!(blade_finish_chunk_mask(0.80, 0, 1, true), 4 * 1);
        assert_eq!(blade_finish_chunk_mask(0.80, 0, 2, true), 4 * 8);
        assert_eq!(blade_finish_chunk_mask(0.40, 3, 3, false), (1 << 1) | (1 << 5));
    }

    #[test]
    fn sword_flick_rejects_upward_without_wait_stop_and_accepts_fast_rebound() {
        let axis = [0.0, 1.0, 0.0];
        let mut f = ChiburiTrack::default();
        let mut wait = None;
        // Upward lift (dir.z = 0.65 > 0.40) must NOT arm and must NOT latch waitStop.
        let up_dir = norm3([0.75, 0.0, 0.65]);
        let r = step_sword_flick(&mut f, &mut wait, 1.00, 0.022, axis, v3_mul(up_dir, 0.08), Some(up_dir), 3.6, 0.08, false, false);
        assert!(r.is_none() && !f.armed && wait.is_none());

        // Fast 45 Hz horizontal flick followed by rebound fires cleanly after 1-frame confirm (> 0.14 m).
        let fwd = [1.0, 0.0, -0.1];
        let fwd_n = norm3(fwd);
        assert!(step_sword_flick(&mut f, &mut wait, 2.00, 0.022, axis, v3_mul(fwd_n, 0.075), Some(fwd_n), 3.4, 0.075, false, false).is_none());
        assert!(f.armed);
        assert!(step_sword_flick(&mut f, &mut wait, 2.022, 0.022, axis, v3_mul(fwd_n, 0.080), Some(fwd_n), 3.6, 0.080, false, false).is_none());
        // Rebound backward at 1.4 m/s (<= 3.6 * 0.62) -> latches 1-frame `stopped` confirm since travel=0.155 > 0.14
        let back = v3_mul(fwd_n, -1.0);
        assert!(step_sword_flick(&mut f, &mut wait, 2.044, 0.022, axis, v3_mul(back, 0.031), Some(back), 1.4, 0.031, false, false).is_none());
        assert!(f.armed && f.stopped);
        // Confirmation frame fires immediately!
        let fired = step_sword_flick(&mut f, &mut wait, 2.066, 0.022, axis, [0.0; 3], None, 0.0, 0.0, false, false);
        assert!(fired.is_some());
    }

    #[test]
    fn wipe_contact_uses_elliptical_section_and_retains_entry_normal_across_center() {
        let p = [0.0, 0.0, 0.0];
        let q = [0.0, 0.30, 0.0];
        let rad = 0.065;
        let a = [0.066, 0.10, 0.0];
        let ab = [0.0, 0.16, 0.0];
        // Flat normal aligned with +X -> limit = 0.065 + 0.004 = 0.069, depth = 0.003, face 1
        let (hit_flat, _) = eval_wipe_limb_contact(a, ab, dot3(ab, ab), [1.0, 0.0, 0.0], p, q, rad, None, None);
        let (d, _, n, face) = hit_flat.expect("flat contact");
        assert!((d - 0.003).abs() < 1e-4 && face == Some(1) && n[0] > 0.99);
        // Crossing limb center to -X while keeping previous normal +X must retain +X normal (anti-tunneling)
        let a_crossed = [-0.010, 0.10, 0.0];
        let (hit_cross, _) = eval_wipe_limb_contact(a_crossed, ab, dot3(ab, ab), [1.0, 0.0, 0.0], p, q, rad, Some([1.0, 0.0, 0.0]), None);
        let (d2, _, n2, _) = hit_cross.expect("anti-tunneling contact");
        assert!(n2[0] > 0.99 && d2 > 0.075);
    }
}
