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

use super::blade_film::BladeFilm;
use super::body_blow::{Arm, Crush};
use super::corpse_cut::{self, is_across, is_slash, limb_within, longest_step, swing_velocity, touch_body, LimbCut, Pose, SeveredLimbs, Skeleton, Touch};
use super::{
    closest_segments, cross3, dot3, len3, norm3, play_haptic, play_haptic_pattern, play_sound,
    raycast_group, raycast_preset, spawn_fx_oriented, spawn_fx_simple, sub3, v3_add, v3_mul,
    BladeGeom, Config, SurfaceFamily, TraceHit, WorldContact,
};
use crate::mechanics::blade::vfx;
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

// Exact `world_surface.lua` constants
const MAX_SCRATCH_MARKS: usize = 256;
const MAX_SPARKS: usize = 2;
const SPARK_LIFE: f32 = 0.20;
const MARK_SPACING: f32 = 0.032;
const START_TRAVEL: f32 = 0.032;
const SAME_FACE_DOT: f32 = 0.90;
const SAME_FACE_PLANE: f32 = 0.055;
const CONTACT_REACH: f32 = 0.095;
const HAND_RELEASE: f32 = 0.016;
const HAND_RELEASE_TOUCH: f32 = 0.028;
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
const MAX_GLOW: f32 = 0.28;
const MATERIAL_RESUME_TIME: f64 = 0.18;
const DROP_MESH_ENT: &str = "pco_vr\\mantis\\blood_drop_red.ent";
const FLICK_MESH_ENT: &str = "pco_vr\\mantis\\blood_flick_red.ent";
const HEAT_SMOKE_MANTIS: &str = "pco_vr\\mantis\\pco_mantis_wall_smoke.effect";
const HEAT_SMOKE_KATANA: [&str; 3] = [
    "pco_vr\\katana\\tip_smoke.effect",
    "pco_vr\\katana\\mid_smoke.effect",
    "pco_vr\\katana\\edge_smoke.effect",
];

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
const CORPSE_COOLDOWN: f64 = 0.28;
/// Blood a blade takes from a corpse it only touches.
const TOUCH_STAIN: f32 = 0.28;
/// The corpses near the player: how often they are looked for, how long one stays known once it has left the targeting
/// system's list, how many at most, and how far from the blade its hips are when it is out of reach (m).
const CORPSE_POLL: f64 = 0.25;
const CORPSE_MEMORY: f64 = 90.0;
const MOST_CORPSES: usize = 12;
const CORPSE_REACH: f32 = 1.8;

/// Active `world_only` destructible attack filters (`attack_ptr -> (target_eid, created_at)`).
static WORLD_ATTACKS: Mutex<Option<HashMap<usize, (u64, f64)>>> = Mutex::new(None);
/// Per-`gameHitEvent` dedup (`hybrid_combat.reds:146 pcoMantisHeatApplied`) so thermal bonus never double-applies.
static APPLIED_HEAT_HITS: Mutex<Option<HashMap<usize, f64>>> = Mutex::new(None);

#[derive(Clone, Copy, Default)]
struct StrikeHeatSample {
    heat: f32,
    base: [f32; 3],
    tip: [f32; 3],
    sampled_at: f64,
    weapon_eid: u64,
    is_hybrid: bool,
    heat_exempt: bool,
    active: bool,
}

static STRIKE_HEAT: Mutex<[StrikeHeatSample; 2]> = Mutex::new([
    StrikeHeatSample { heat: 0.0, base: [0.0; 3], tip: [0.0; 3], sampled_at: -10.0, weapon_eid: 0, is_hybrid: false, heat_exempt: false, active: false },
    StrikeHeatSample { heat: 0.0, base: [0.0; 3], tip: [0.0; 3], sampled_at: -10.0, weapon_eid: 0, is_hybrid: false, heat_exempt: false, active: false },
]);

const MAX_WOUNDS_PER_NPC: usize = 8;
const MAX_WOUNDS_GLOBAL: usize = 16;
const WOUND_TTL_SECS: f32 = 16.0;

struct ActiveWound {
    npc_eid: u64,
    handle: Handle,
    ttl: f32,
}
// SAFETY: FxInstance handles are created/killed strictly on game main thread.
unsafe impl Send for ActiveWound {}
static ACTIVE_WOUNDS: Mutex<VecDeque<ActiveWound>> = Mutex::new(VecDeque::new());

/// Spawn a directional surface wound decal (`pco_vr\mantis\wound_{slash,thrust}{,_short}.effect`,
/// matching `finisher_wounds.lua`, capped at 8/NPC, 16 global, 16 s TTL).
pub fn spawn_surface_wound(
    npc_eid: u64,
    pos: [f32; 3],
    dir: [f32; 3],
    normal: [f32; 3],
    is_thrust: bool,
    is_short: bool,
) {
    if npc_eid == 0 || !super::CFG.blood_enabled.load(Ordering::Relaxed) {
        return;
    }
    let path = match (is_thrust, is_short) {
        (true, true) => "pco_vr\\mantis\\wound_thrust_short.effect",
        (true, false) => "pco_vr\\mantis\\wound_thrust.effect",
        (false, true) => "pco_vr\\mantis\\wound_slash_short.effect",
        (false, false) => "pco_vr\\mantis\\wound_slash.effect",
    };
    if !super::depot_has(path) {
        return;
    }
    let n = if len3(normal) > 0.1 { norm3(normal) } else { [0.0, 1.0, 0.0] };
    let proj = sub3(dir, v3_mul(n, dot3(dir, n)));
    let tangent = if len3(proj) > 0.05 {
        norm3(proj)
    } else if n[2].abs() < 0.9 {
        norm3(cross3(n, [0.0, 0.0, 1.0]))
    } else {
        [1.0, 0.0, 0.0]
    };
    let placed = v3_add(pos, v3_mul(n, 0.008));
    let Some(fx) = spawn_fx_oriented(path, placed, tangent, n) else {
        return;
    };
    if let Ok(mut list) = ACTIVE_WOUNDS.lock() {
        let npc_cnt = list.iter().filter(|w| w.npc_eid == npc_eid).count();
        if npc_cnt >= MAX_WOUNDS_PER_NPC {
            if let Some(idx) = list.iter().position(|w| w.npc_eid == npc_eid) {
                if let Some(old) = list.remove(idx) {
                    if !old.handle.is_null() {
                        rt::call(&old.handle, "Kill", &[]);
                    }
                }
            }
        }
        while list.len() >= MAX_WOUNDS_GLOBAL {
            if let Some(old) = list.pop_front() {
                if !old.handle.is_null() {
                    rt::call(&old.handle, "Kill", &[]);
                }
            }
        }
        list.push_back(ActiveWound { npc_eid, handle: fx, ttl: WOUND_TTL_SECS });
    }
}

/// An effect that would go on by itself, stopped after `runs` seconds.
fn spawn_fx_for(path: &str, at: [f32; 3], normal: [f32; 3], runs: f32) {
    let Some(handle) = spawn_fx_simple(path, at, normal) else { return };
    if let Ok(mut list) = ACTIVE_WOUNDS.lock() {
        list.push_back(ActiveWound { npc_eid: 0, handle, ttl: runs });
    }
}

fn tick_active_wounds(dt: f32) {
    if let Ok(mut list) = ACTIVE_WOUNDS.lock() {
        let mut i = 0;
        while i < list.len() {
            list[i].ttl -= dt;
            if list[i].ttl <= 0.0 {
                if let Some(old) = list.remove(i) {
                    if !old.handle.is_null() {
                        rt::call(&old.handle, "Kill", &[]);
                    }
                }
            } else {
                i += 1;
            }
        }
    }
}

fn clear_active_wounds() {
    if let Ok(mut list) = ACTIVE_WOUNDS.lock() {
        for old in list.drain(..) {
            if !old.handle.is_null() {
                rt::call(&old.handle, "Kill", &[]);
            }
        }
    }
}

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
    if let Ok(mut g) = APPLIED_HEAT_HITS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
    if let Ok(mut sh) = STRIKE_HEAT.lock() {
        *sh = [StrikeHeatSample::default(); 2];
    }
    clear_active_wounds();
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
    if hit.is_null() {
        return;
    }
    // Fast lock-only exit (~10 ns): skip ~25 RTTI queries on every melee hit whenever neither blade is hot!
    let any_hot = STRIKE_HEAT
        .lock()
        .map(|sh| sh.iter().any(|s| s.active && !s.heat_exempt && s.heat > HEAT_BURN_MIN))
        .unwrap_or(false);
    if !any_hot || rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let hit_ptr = hit.instance as usize;
    let now = crate::mechanics::melee::real_time();
    {
        let g = APPLIED_HEAT_HITS.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().and_then(|m| m.get(&hit_ptr)).is_some_and(|&at| (now - at) < 1.5) {
            return;
        }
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
    let atk_def = r::o(&data, "GetAttackDefinition", &[]);
    if atk_def.is_null() || !r::is_a(&atk_def, "Attack_GameEffect") {
        return;
    }
    let instigator = r::o(&data, "GetInstigator", &[]);
    if instigator.is_null() || !r::is_a(&instigator, "PlayerPuppet") {
        return;
    }
    let rinfo = r::static_gi("GameInstance", "GetRuntimeInfo", &[])
        .map(|o| Val::of(&o).handle())
        .unwrap_or_else(Handle::null);
    if !rinfo.is_null() && r::b(&rinfo, "IsClient", &[]) {
        return;
    }
    let hostile = r::ev("EAIAttitude", "AIA_Hostile");
    let is_hostile = rt::static_call("GameObject", "GetAttitudeTowards", &[A::H(&target), A::H(&instigator)])
        .and_then(|o| Val::of(&o).num())
        .is_some_and(|att| (att - hostile).abs() < 0.5);
    if !is_hostile {
        return;
    }
    if r::b(&data, "WasBlocked", &[]) || r::b(&data, "WasDeflectedAny", &[]) {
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
        "DeterministicDamage",
        "ImmortalTarget",
        "FriendlyFireIgnored",
        "TargetWasAlreadyDeadNoStatPool",
    ] {
        let fv = r::ev("hitFlag", flag);
        if fv >= 0.0 && rt::call(&data, "HasFlag", &[A::N(fv)]).is_some_and(|o| Val::of(&o).bool()) {
            return;
        }
    }
    let hit_weapon = r::o(&data, "GetWeapon", &[]);
    let hit_weapon_eid = if hit_weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(&hit_weapon) };
    let weapon_eligible = if hit_weapon.is_null() {
        // Hybrid Mantis strikes fire `Attack_GameEffect` without a weapon handle (verified against `is_hybrid` sample below).
        true
    } else {
        let id = r::id16(&hit_weapon, "GetItemID", &[]);
        let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
        let katana_ty = r::ev("gamedataItemType", "Wea_Katana");
        rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)]).is_some_and(|o| Val::of(&o).bool())
            || rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(katana_ty)]).is_some_and(|o| Val::of(&o).bool())
    };
    if !weapon_eligible {
        return;
    }
    let hit_pos = rt::field(hit, "hitPosition")
        .map(|v| {
            let a = unsafe { *(v.ptr as *const [f32; 4]) };
            [a[0], a[1], a[2]]
        })
        .unwrap_or([0.0; 3]);
    // Exact `hybrid_combat.reds:123-163`: pick the CLOSEST deployed blade (including cold blades!), with a 0.055 m
    // margin when 2 blades are deployed, so a cold right blade never steals a hot left blade's burn!
    let heat = {
        let sh = STRIKE_HEAT.lock().unwrap_or_else(|e| e.into_inner());
        let mut cands: [(f32, f32); 2] = [(999.0, 0.0); 2];
        let mut active_count = 0usize;
        for (i, s) in sh.iter().enumerate() {
            if !s.active || (now - s.sampled_at) > 0.18 {
                continue;
            }
            if hit_weapon.is_null() && !s.is_hybrid {
                continue;
            }
            if !hit_weapon.is_null() && s.weapon_eid != 0 && s.weapon_eid != hit_weapon_eid && !s.is_hybrid {
                continue;
            }
            active_count += 1;
            let (d, _, _) = closest_segments(hit_pos, hit_pos, s.base, s.tip);
            let h = if s.heat_exempt { 0.0 } else { s.heat };
            cands[i] = (d, h);
        }
        if active_count >= 2 {
            let (dl, hl) = cands[0];
            let (dr, hr) = cands[1];
            if dl <= 0.28 && dl + 0.055 < dr {
                hl
            } else if dr <= 0.28 && dr + 0.055 < dl {
                hr
            } else if dl.min(dr) <= 0.28 {
                if dl <= dr { hl } else { hr }
            } else {
                0.0
            }
        } else if active_count == 1 {
            let (d, h) = if cands[0].0 < cands[1].0 { cands[0] } else { cands[1] };
            if d <= 0.60 { h } else { 0.0 }
        } else {
            0.0
        }
    };
    if heat <= HEAT_BURN_MIN {
        return;
    }
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    let total = rt::num(&computed, "GetTotalAttackValue", &[A::N(health_enum)]).unwrap_or(0.0) as f32;
    let bonus = thermal_bonus_damage(total, heat);
    if bonus >= 0.05 {
        {
            let mut g = APPLIED_HEAT_HITS.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(HashMap::new);
            if map.len() > 64 {
                map.retain(|_, &mut at| (now - at) < 1.5);
            }
            map.insert(hit_ptr, now);
        }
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
                    super::apply_status_effect_with_instigator(&target, burn_id, pid);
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
    mesh_id: Option<u64>,
    mesh_ent: WeakHandle,
    fx: Option<Handle>,
    origin: [f32; 3],
    elapsed: f32,
    remaining: f32,
    hit: Option<SurfaceHit>,
    side: usize,
}

struct TrailParticle {
    mesh_id: u64,
    entity: WeakHandle,
    delay: f32,
}

struct BloodTrail {
    origin: [f32; 3],
    velocity: [f32; 3],
    rotation: [f32; 4],
    duration: f32,
    elapsed: f32,
    hit: Option<SurfaceHit>,
    spawned: usize,
    particles: Vec<TrailParticle>,
    spawn_failed: bool,
    fx: Option<Handle>,
    fx_active: bool,
    fx_checked: bool,
    side: usize,
}

/// A weapon's way against the dead between two frames.
#[derive(Clone, Copy)]
pub struct Swing {
    pub arm: Arm,
    /// 0 the left hand, 1 the right.
    pub side: usize,
    pub both_hands: bool,
    pub blade: Pose,
    pub old: Option<Pose>,
    /// Its end's velocity, without the player's own movement.
    pub vel: [f32; 3],
    pub dt: f32,
}
impl Swing {
    fn hands(&self) -> u8 {
        if self.both_hands { 3 } else { 1 << self.side }
    }
}

/// Per-frame context passed from `blade_protocol/mod.rs` to `EffectsState::tick` (`init.lua:4967-4990`).
pub struct BloodTickCtx<'a> {
    pub raw_hands: [Option<[f32; 3]>; 2],
    pub prev_raw_hands: [Option<[f32; 3]>; 2],
    pub blade_wrists: [Option<[f32; 3]>; 2],
    pub physx_touch: [bool; 2],
    pub blocked: [bool; 2],
    pub katana_busy: [bool; 2],
    pub two_handed: bool,
    pub near_npcs: &'a [[f32; 3]],
    pub element: &'a str,
}

impl Default for BloodTickCtx<'static> {
    fn default() -> Self {
        Self {
            raw_hands: [None, None],
            prev_raw_hands: [None, None],
            blade_wrists: [None, None],
            physx_touch: [false, false],
            blocked: [false, false],
            katana_busy: [false, false],
            two_handed: false,
            near_npcs: &[],
            element: "physical",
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
    point: Option<[f32; 3]>,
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
        self.point = None;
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
    last_flesh_hit: f64,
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
    last_was_sword: bool,
    last_stage_applied: i32,
    last_blood_tier: u8,
    last_faces_applied: u8,
    mantis_next_at: f64,
    base_appearance: Option<String>,
    smoke_fx: Option<Handle>,
    smoke_path: &'static str,
    smoke_age: f32,
    smoke_retry: f32,
    glow_light: WeakHandle,
    glow_owner: u64,
    glow_base: f32,
    glow_last: Option<f32>,
    glow_retry: f32,
    friction_board: Option<Handle>,
    friction_owner: WeakHandle,
    friction_heat: f32,
    friction_start: Option<f64>,
    friction_ready_at: f64,
}

/// Independent overlay entity lifecycle for knives (`pco_vr\katana\knife_*.ent`) and custom/unready katanas
/// (`pco_vr\katana\surface.ent`), matching `katana.lua:449-672`.
struct BladeSurfaceOverlay {
    owner_eid: u64,
    owner: WeakHandle,
    film: BladeFilm,
    spawn_id: Option<u64>,
    entity: WeakHandle,
    created_at: f64,
    spawns: u8,
    asset: &'static str,
    finish_ready: bool,
    verify_at: f64,
    next_finish: f64,
    applied_mask: u64,
    use_fallback: bool,
}

impl Default for BladeSurfaceOverlay {
    fn default() -> Self {
        Self {
            owner_eid: 0,
            owner: WeakHandle::null(),
            film: BladeFilm::default(),
            spawn_id: None,
            entity: WeakHandle::null(),
            created_at: 0.0,
            spawns: 0,
            asset: "",
            finish_ready: false,
            verify_at: 0.0,
            next_finish: 0.0,
            applied_mask: 0,
            use_fallback: false,
        }
    }
}

impl BladeSurfaceOverlay {
    fn drop_entity(&mut self) {
        let ent = self.entity.lock();
        if !ent.is_null() {
            // The engine may delete it later: nothing of it shows until then.
            let vis = crate::mechanics::lobby_spawn::find_comp(&ent, "pco_mantis_visual");
            if let Some(f) = rt::field(&vis, "chunkMask") {
                unsafe { *(f.ptr as *mut u64) = 0 };
                let _ = crate::engine_objects::component_refresh_appearance(&vis);
            }
            self.film.detach(&ent);
        }
        self.film = BladeFilm::default();
        if let Some(id) = self.spawn_id.take() {
            crate::mechanics::lobby_spawn::delete(Some(id));
        }
        self.entity = WeakHandle::null();
        self.finish_ready = false;
        self.verify_at = 0.0;
        self.applied_mask = 0;
    }

    fn reset(&mut self) {
        self.drop_entity();
        *self = Self::default();
    }

    /// The film stays on its blade, in a hand or not.
    fn follow(&mut self, now: f64) {
        if self.spawn_id.is_none() {
            return;
        }
        let mut ent = self.entity.lock();
        if ent.is_null() {
            ent = crate::mechanics::lobby_spawn::find_entity(self.spawn_id);
            if ent.is_null() {
                if (now - self.created_at) > 0.65 {
                    self.drop_entity();
                    self.next_finish = now + 0.55;
                }
                return;
            }
            self.entity = WeakHandle::from_handle(&ent);
        }
        let weapon = self.owner.lock();
        if weapon.is_null() {
            self.drop_entity();
            return;
        }
        let reach = if self.asset.contains("knife") { 0.23 } else { 0.90 };
        self.film.follow(&ent, &weapon, reach, now);
    }
}

struct TimedFx {
    handle: Handle,
    ttl: f32,
}

struct CorpseDismRetry {
    npc: WeakHandle,
    eid: u64,
    part: usize,
    name: &'static str,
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
    sparks: VecDeque<TimedFx>,
    blood_decals: VecDeque<TimedFx>,
    pending_drops: Vec<FallingDrop>,
    trails: [Option<BloodTrail>; 2],
    detached_trails: [Option<BloodTrail>; 2],
    slot_weapon_eid: u64,
    slot_comp: WeakHandle,
    step_seq: u32,
    holster_store: HashMap<u64, (f32, f32, f32, u8, f64)>, // tdbid -> (heat, blood, wet, faces, saved_at)
    corpse_severed: SeveredLimbs,
    /// What blows have broken of each corpse, and when.
    broken: HashMap<u64, (u8, f64)>,
    corpses: Vec<(u64, WeakHandle, f64)>,                  // the corpses near the player: eid, body, last seen
    corpse_poll_at: f64,
    last_swing: [(f32, f64); 2],                         // each hand's weapon: its speed, and when
    recent_severs: HashMap<u64, f64>,                      // npc_eid -> last sever timestamp (14 s window)
    active_weapon_tdbid: u64,
    active_weapon_side: usize,
    active_weapon_is_blade: bool,
    clash_touching: bool,
    clash_at: f64,
    rub_prev_dist: Option<f32>,
    rub_prev_bl: Option<([f32; 3], [f32; 3])>,
    rub_prev_br: Option<([f32; 3], [f32; 3])>,
    rub_near_at: f64,
    rub_spark_at: f64,
    rub_haptic_at: f64,
    rub_sound_at: f64,
    gore_runners_checked: bool,
    has_gore_runners: bool,
    corpse_retries: Vec<CorpseDismRetry>,
    cached_katana_overlay: WeakHandle,
    cached_katana_eid: u64,
    katana_surface: BladeSurfaceOverlay,
    cached_mantis_edges: [WeakHandle; 2],
    cached_mantis_eid: u64,
    cached_mantis_scan_at: f64,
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
                HandThermalBlood { faces: 3, last_stage_applied: -1, last_blood_tier: 255, last_faces_applied: 255, last_blood_at: -10.0, last_flesh_hit: -10.0, unblocked_at: -10.0, chiburi_at: -10.0, ..Default::default() },
                HandThermalBlood { faces: 3, last_stage_applied: -1, last_blood_tier: 255, last_faces_applied: 255, last_blood_at: -10.0, last_flesh_hit: -10.0, unblocked_at: -10.0, chiburi_at: -10.0, ..Default::default() },
            ],
            scratch_marks: VecDeque::with_capacity(MAX_SCRATCH_MARKS + 4),
            sparks: VecDeque::with_capacity(MAX_SPARKS + 2),
            blood_decals: VecDeque::with_capacity(MAX_BLOOD_DECALS + 4),
            pending_drops: Vec::new(),
            trails: [None, None],
            detached_trails: [None, None],
            slot_weapon_eid: 0,
            slot_comp: WeakHandle::null(),
            step_seq: 0,
            holster_store: HashMap::new(),
            corpse_severed: SeveredLimbs::default(),
            broken: HashMap::new(),
            corpses: Vec::new(),
            corpse_poll_at: 0.0,
            last_swing: [(0.0, 0.0); 2],
            recent_severs: HashMap::new(),
            active_weapon_tdbid: 0,
            active_weapon_side: 1,
            active_weapon_is_blade: false,
            clash_touching: false,
            clash_at: -10.0,
            rub_prev_dist: None,
            rub_prev_bl: None,
            rub_prev_br: None,
            rub_near_at: -10.0,
            rub_spark_at: -10.0,
            rub_haptic_at: -10.0,
            rub_sound_at: -10.0,
            gore_runners_checked: false,
            has_gore_runners: false,
            corpse_retries: Vec::new(),
            cached_katana_overlay: WeakHandle::null(),
            cached_katana_eid: 0,
            katana_surface: BladeSurfaceOverlay::default(),
            cached_mantis_edges: [WeakHandle::null(), WeakHandle::null()],
            cached_mantis_eid: 0,
            cached_mantis_scan_at: -10.0,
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
            stop_heat_smoke(&mut self.tb[side]);
            restore_heat_light(&mut self.tb[side]);
            stop_friction_effect(&mut self.tb[side], side);
            if let Some(t) = self.trails[side].take() {
                clear_blood_trail(t);
            }
            if let Some(t) = self.detached_trails[side].take() {
                clear_blood_trail(t);
            }
        }
        for drop in self.pending_drops.drain(..) {
            clear_falling_drop(drop);
        }
        for fx in self.sparks.drain(..) {
            if !fx.handle.is_null() {
                rt::call(&fx.handle, "Kill", &[]);
            }
        }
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
        self.katana_surface.reset();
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

    pub fn overlay_summary(&self) -> String {
        let ov = &self.katana_surface;
        let ent_ok = !ov.entity.lock().is_null();
        let baked_ok = !self.cached_katana_overlay.lock().is_null();
        let m_l = !self.cached_mantis_edges[0].lock().is_null();
        let m_r = !self.cached_mantis_edges[1].lock().is_null();
        format!(
            "baked_katana={baked_ok} mantis_edges=({m_l},{m_r}) dyn_overlay(asset='{}',live={ent_ok},ready={},mask={:#x},fallback={},on={:?},gap_mm={:.1})",
            ov.asset, ov.finish_ready, ov.applied_mask, ov.use_fallback, ov.film.carrier, ov.film.gap * 1000.0
        )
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
            let was = tb.blood;
            tb.blood = (tb.blood + amount).clamp(0.0, 1.0);
            tb.wet = tb.blood;
            tb.faces = 3;
            tb.wipe = None;
            tb.last_blood_at = now;
            tb.last_flesh_hit = now;
            if was <= DRIP_MIN_LEVEL && tb.blood >= DRIP_MIN_LEVEL {
                tb.drip_at = now + 0.45;
            }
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
        self.spawn_scratch_decal(contact.family, contact.pos, contact.normal, tangent, None);
        self.spawn_spark_if_applicable(contact.family, contact.pos, contact.normal, tangent, 2.8, "physical");
        play_sound(player, "w_cyb_mantis_scrape_fast");
        play_haptic(if side == 0 { 1 } else { 2 }, 0.55, 25.0);
        self.surface[side].mark_anchor = Some(contact.pos);
        self.surface[side].spark_at = now;
        self.surface[side].sound_at = now;
    }

    /// 1:1 `world_surface.lua:311-329` (`Surface:stab`): spawn material-specific burst, decal, and cue on surface stab!
    pub fn spawn_surface_stab_fx(&mut self, player: &Handle, point: [f32; 3], normal: [f32; 3], raw_mat: &str) {
        let spec = super::surface_stab::stab_material_of(raw_mat);
        if spec.depth <= 0.0 {
            return;
        }
        let n = norm3(normal);
        if let Some(burst) = spec.burst {
            let _ = spawn_fx_simple(burst, v3_add(point, v3_mul(n, 0.01)), n);
        }
        let up = if n[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        self.spawn_scratch_decal(spec.like_family, point, n, up, spec.mark);
        if let Some(cue) = spec.cue {
            play_sound(player, cue);
        } else {
            play_surface_cue(player, spec.like_family, 1.0);
        }
    }

    pub fn sync_weapon_persistence(&mut self, weapon: &Handle, now: f64) {
        let (cur_tdb, cur_is_blade) = if weapon.is_null() {
            (0u64, false)
        } else {
            let id = r::id16(weapon, "GetItemID", &[]);
            let tdb = id.tdbid();
            let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
            let katana_ty = r::ev("gamedataItemType", "Wea_Katana");
            let knife_ty = r::ev("gamedataItemType", "Wea_Knife");
            let short_ty = r::ev("gamedataItemType", "Wea_ShortBlade");
            let is_b = rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)]).is_some_and(|o| Val::of(&o).bool())
                || rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(katana_ty)]).is_some_and(|o| Val::of(&o).bool())
                || rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(knife_ty)]).is_some_and(|o| Val::of(&o).bool())
                || (short_ty >= 0.0
                    && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(short_ty)]).is_some_and(|o| Val::of(&o).bool()));
            (tdb, is_b)
        };
        if cur_tdb == self.active_weapon_tdbid {
            return;
        }
        // Save ONLY the previous blade weapon's own hand (never mixing Hybrid side or saving firearm TweakDBIDs!).
        if self.active_weapon_tdbid != 0 && self.active_weapon_is_blade {
            let prev_side = self.active_weapon_side.min(1);
            self.detach_trail(prev_side);
            release_cloth_contact(&mut self.tb[prev_side], prev_side);
            let h = self.tb[prev_side].heat;
            let b = self.tb[prev_side].blood;
            let w = self.tb[prev_side].wet;
            let f = self.tb[prev_side].faces;
            if h > 0.005 || b > 0.005 {
                self.holster_store.insert(self.active_weapon_tdbid, (h, b, w, f, now));
            } else {
                self.holster_store.remove(&self.active_weapon_tdbid);
            }
        }
        let draw_side = if crate::mechanics::weapon_in_left_hand() { 0 } else { 1 };
        self.active_weapon_tdbid = cur_tdb;
        self.active_weapon_side = draw_side;
        self.active_weapon_is_blade = cur_is_blade;

        // Always reset visual caches & drop any previous knife/katana surface overlay on weapon change!
        self.cached_katana_eid = 0;
        self.cached_katana_overlay = WeakHandle::null();
        self.katana_surface.reset();
        self.cached_mantis_eid = 0;
        for s in 0..2 {
            self.tb[s].last_stage_applied = -1;
            self.tb[s].last_blood_tier = 255;
            self.tb[s].last_faces_applied = 255;
        }
        // Clear the weapon hand's previous blade state so Katana A never leaks onto Katana B or retracted Mantis.
        self.tb[draw_side].heat = 0.0;
        self.tb[draw_side].blood = 0.0;
        self.tb[draw_side].wet = 0.0;
        self.tb[draw_side].faces = 3;
        self.tb[draw_side].last_was_sword = false;
        self.tb[draw_side].wipe = None;
        self.tb[draw_side].chiburi = ChiburiTrack::default();

        if cur_is_blade {
            if let Some(&(saved_h, saved_b, saved_w, saved_f, saved_at)) = self.holster_store.get(&cur_tdb) {
                let elapsed = (now - saved_at).max(0.0) as f32;
                let cooled = (saved_h - elapsed * (0.65 + 0.70 * saved_h * 0.5) / COOL_DURATION).max(0.0);
                let dried_w = (saved_w - elapsed * BLOOD_DRY_RATE * 0.35).max(0.0);
                self.tb[draw_side].heat = cooled;
                self.set_blood_level(draw_side, saved_b, now, saved_f, dried_w, false);
            } else {
                self.tb[draw_side].draw_at = Some(now);
                self.tb[draw_side].unblocked_at = now;
            }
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
        self.katana_surface.follow(now);
        self.age_sparks(dt);
        self.tick_blood_decal_ttl(dt);
        self.tick_falling_drops(dt);
        self.tick_detached_trails(dt, true);
        self.tick_corpse_retries(now);

        let scratch_on = cfg.surface_scratch_enabled.load(Ordering::Relaxed);
        let heat_on = cfg.heat_enabled.load(Ordering::Relaxed);
        let blood_on = cfg.blood_enabled.load(Ordering::Relaxed);
        let corpse_on = cfg.corpse_dismember_enabled.load(Ordering::Relaxed);
        if blades.iter().any(Option::is_some) {
            self.poll_corpses(player, now);
        }

        // 1. Exact `init.lua:4567-4656` Blade-to-Blade Clash & Sustained Rub (0.036 m enter / 0.052 m exit):
        // locomotion-invariant 3D relative velocity at exact contact points `(s, t)` projected into the two-blade plane.
        let mut clash_active = false;
        if let (Some(bl), Some(br)) = (blades[0], blades[1]) {
            let dl0 = sub3(bl.tip, bl.base);
            let dr0 = sub3(br.tip, br.base);
            let (dist, p_l, p_r, s_param, t_param) = super::closest_segments_st(bl.base, bl.tip, br.base, br.tip);
            let closing_speed = match self.rub_prev_dist {
                Some(prev_d) if dt > 1e-4 => (prev_d - dist) / dt,
                _ => 0.0,
            };
            let rub_speed = match (self.rub_prev_bl, self.rub_prev_br) {
                (Some((pbl_b, pbl_seg)), Some((pbr_b, pbr_seg))) if dt > 1e-4 => {
                    let prev_pl = v3_add(pbl_b, v3_mul(pbl_seg, s_param));
                    let prev_pr = v3_add(pbr_b, v3_mul(pbr_seg, t_param));
                    let mut v_rel = v3_mul(sub3(sub3(p_l, prev_pl), sub3(p_r, prev_pr)), 1.0 / dt);
                    let pn = cross3(dl0, dr0);
                    let pnl = len3(pn);
                    if pnl > 1e-4 {
                        let plane_n = v3_mul(pn, 1.0 / pnl);
                        v_rel = sub3(v_rel, v3_mul(plane_n, dot3(v_rel, plane_n)));
                    } else if len3(dl0) > 1e-4 {
                        let ul = norm3(dl0);
                        v_rel = v3_mul(ul, dot3(v_rel, ul));
                    } else if len3(dr0) > 1e-4 {
                        let ur = norm3(dr0);
                        v_rel = v3_mul(ur, dot3(v_rel, ur));
                    }
                    len3(v_rel)
                }
                _ => 0.0,
            };
            self.rub_prev_dist = Some(dist);
            self.rub_prev_bl = Some((bl.base, dl0));
            self.rub_prev_br = Some((br.base, dr0));

            if dist > CLASH_EXIT_DIST {
                self.clash_touching = false;
            } else if self.clash_touching || dist <= CLASH_ENTER_DIST {
                clash_active = true;
                self.rub_near_at = now;
                let contact = v3_mul(v3_add(p_l, p_r), 0.5);
                let mut spray = {
                    let c = cross3(dl0, dr0);
                    if len3(c) > 1e-4 { norm3(c) } else { [0.0, 0.0, 1.0] }
                };
                if spray[2] < -0.35 {
                    spray = v3_mul(spray, -1.0);
                }
                if !self.clash_touching {
                    self.clash_touching = true;
                    self.clash_count += 1;
                    let impact_speed = closing_speed.max(rub_speed);
                    if impact_speed >= CLASH_HARD_SPEED && (now - self.rub_spark_at) >= 0.18 {
                        self.rub_spark_at = now;
                        let fx = if impact_speed >= 2.60 {
                            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect"
                        } else {
                            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"
                        };
                        spawn_fx_simple(fx, contact, spray);
                    }
                    if (now - self.rub_sound_at) >= 0.22 {
                        self.rub_sound_at = now;
                        play_sound(player, "w_cyb_mantis_scrape_medium");
                    }
                    if (now - self.rub_haptic_at) >= 0.14 {
                        self.rub_haptic_at = now;
                        let (amp, ms) = if impact_speed >= CLASH_HARD_SPEED { (0.44, 38.0) } else { (0.20, 20.0) };
                        play_haptic(3, amp, ms);
                    }
                } else if rub_speed >= CLASH_RUB_SPEED {
                    if (now - self.rub_spark_at) >= 0.18 {
                        self.rub_spark_at = now;
                        spawn_fx_simple(
                            "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect",
                            contact,
                            spray,
                        );
                    }
                    if (now - self.rub_haptic_at) >= 0.10 {
                        self.rub_haptic_at = now;
                        play_haptic(3, (0.12 + 0.08 * rub_speed).min(0.28), 20.0);
                    }
                    if (now - self.rub_sound_at) >= 0.30 {
                        self.rub_sound_at = now;
                        let cue = if rub_speed >= 1.45 {
                            "w_cyb_mantis_scrape_fast"
                        } else {
                            "w_cyb_mantis_scrape_medium"
                        };
                        play_sound(player, cue);
                    }
                }
            }
        } else {
            self.clash_touching = false;
            self.rub_prev_dist = None;
            self.rub_prev_bl = None;
            self.rub_prev_br = None;
        }
        let rub_grace = clash_active || (now - self.rub_near_at) < 0.18;

        // 2. Per-hand world surface scratching, destructibles, tire popping, corpse dismemberment, heat, and blood!
        for side in 0..2 {
            self.surface[side].friction_speed = 0.0;
            let direct_heat_add = parry_heat[side];

            if let Some(blade) = blades[side] {
                let swing = swing_velocity(blade.vel, body_delta, dt);
                self.tb[side].last_was_sword = blade.is_katana || blade.is_knife;
                let blocked_surface = blood_ctx.blocked[side]
                    || rub_grace
                    || (now - self.tb[side].last_flesh_hit) < 0.35;
                let raw_tip = match (blood_ctx.raw_hands[side], blood_ctx.blade_wrists[side]) {
                    (Some(rh), Some(bw)) => {
                        let sh = sub3(rh, bw);
                        if len3(sh) <= 0.55 { Some(v3_add(blade.tip, sh)) } else { None }
                    }
                    _ => None,
                };
                let physx_touch = blood_ctx.physx_touch[side];
                // Exact `world_surface.lua:362-415`: run 5-stage probe (retained face + `raw_tip` push vector) BEFORE
                // falling back to Stage 2's generic raycast so adjacent faces/NPCs never bypass retained surface tracking!
                let effective_contact = if contacts[side].as_ref().is_some_and(|c| c.is_flesh) {
                    contacts[side].clone()
                } else if scratch_on && !blocked_surface {
                    self.probe_world_surface(side, &blade, prev_blades[side].as_ref(), raw_tip, physx_touch, dt)
                        .or_else(|| contacts[side].clone())
                } else {
                    contacts[side].clone()
                };
                if let Some(contact) = effective_contact.as_ref() {
                    if contact.is_flesh {
                        self.surface[side].reset_contact();
                        let body = contact.entity.lock();
                        if !body.is_null() && r::b(&body, "IsDead", &[]) {
                            self.note_corpse(&body, now);
                        }
                    } else if scratch_on && !blocked_surface {
                        self.tick_world_surface(
                            player,
                            weapon,
                            side,
                            &blade,
                            contact,
                            raw_tip,
                            physx_touch,
                            blood_ctx.element,
                            body_delta,
                            dt,
                            now,
                        );
                    } else {
                        self.surface[side].reset_contact();
                    }
                } else {
                    self.surface[side].reset_contact();
                }

                // Corpses against their own bones (`impale.lua`), on every frame of the swing whatever the blade's ray
                // met first: it often enters by the trunk, the ground or another body, and the limb comes after. The
                // ray also misses a body still falling, and meets one where it stood when it died.
                let may_cut = corpse_on && !blade.is_knife && (now - self.surface[side].corpse_at) >= CORPSE_COOLDOWN;
                let swung = Swing {
                    arm: if blade.is_katana { Arm::Katana } else if blade.is_knife { Arm::Knife } else { Arm::Mantis },
                    side,
                    both_hands: blade.is_katana && blood_ctx.two_handed,
                    blade: (blade.base, blade.tip),
                    old: prev_blades[side].map(|p| (p.base, p.tip)),
                    vel: swing,
                    dt,
                };
                if self.swing_gathered(side, len3(swing), now) && !blood_ctx.blocked[side] {
                    if self.strike_corpses(player, &swung, may_cut, corpse_on, blood_on, now) {
                        self.surface[side].corpse_at = now;
                        if blood_on {
                            self.add_flesh_blood(side, 0.80);
                        }
                        play_haptic(if side == 0 { 1 } else { 2 }, 0.72, 55.0);
                    }
                }

                // Exact `blade_heat.lua` warmup, nonlinear cooling, water quench, blood boil, smoke plume & glow light!
                let friction_spd = self.surface[side].friction_speed.max(slide_heat[side]);
                if heat_on && !blade.heat_exempt {
                    self.tick_hand_heat(player, weapon, side, &blade, friction_spd, direct_heat_add, dt, now);
                } else {
                    self.tb[side].heat = 0.0;
                    self.tb[side].slide_time = 0.0;
                    stop_heat_smoke(&mut self.tb[side]);
                    restore_heat_light(&mut self.tb[side]);
                    stop_friction_effect(&mut self.tb[side], side);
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

                self.sync_visual_overlays(player, weapon, side, &blade, now);
            } else {
                // Blade stowed: advance active trails, release cloth stop, stop smoke/light/friction, nonlinear cooling + gentle drying.
                // Exact `blade_blood.lua:496,813`: katanas/knives dry ONLY `wet` (stain persists until wiped/washed!).
                self.advance_trail_slot(side, dt, false);
                release_cloth_contact(&mut self.tb[side], side);
                stop_heat_smoke(&mut self.tb[side]);
                restore_heat_light(&mut self.tb[side]);
                stop_friction_effect(&mut self.tb[side], side);
                let h = self.tb[side].heat;
                if h > 0.0 {
                    self.tb[side].heat = (h - dt * (0.65 + 0.70 * h) / COOL_DURATION).max(0.0);
                }
                self.tb[side].slide_time = 0.0;
                if !self.tb[side].last_was_sword {
                    self.tb[side].blood = (self.tb[side].blood - dt * BLOOD_DRY_RATE * 0.5).max(0.0);
                }
                self.tb[side].wet = (self.tb[side].wet - dt * BLOOD_DRY_RATE * 0.5).max(0.0);
                self.tb[side].chiburi = ChiburiTrack::default();
                self.tb[side].wait_stop_until = None;
                self.tb[side].wipe = None;
                self.surface[side].reset_contact();
            }
        }

        tick_active_wounds(dt);

        // 3. Publish current strike heat snapshot for `DamageSystem.DealDamages` (mark ALL deployed blades active
        //    so `apply_friction_heat_damage` knows when a cold blade is closer than a hot blade!).
        let active_wid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) };
        if let Ok(mut sh) = STRIKE_HEAT.lock() {
            for side in 0..2 {
                if let Some(blade) = blades[side] {
                    sh[side] = StrikeHeatSample {
                        heat: self.tb[side].heat,
                        base: blade.base,
                        tip: blade.tip,
                        sampled_at: now,
                        weapon_eid: if blade.is_hybrid { 0 } else { active_wid },
                        is_hybrid: blade.is_hybrid,
                        heat_exempt: blade.heat_exempt,
                        active: true,
                    };
                } else {
                    sh[side].active = false;
                }
            }
        }
    }

    /// 1:1 `world_surface.lua:436-490`: 5-stage surface probe (retained face plane, `rawTip` push vector + mid70%,
    /// blade base->endPt, `prev.tip -> endPt` sweep, and orthogonal 4-ray probe when PhysX confirms wall contact).
    fn probe_world_surface(
        &self,
        side: usize,
        blade: &BladeGeom,
        prev_blade: Option<&BladeGeom>,
        raw_tip: Option<[f32; 3]>,
        physx_touch: bool,
        dt: f32,
    ) -> Option<WorldContact> {
        let axis_raw = sub3(blade.tip, blade.base);
        let blade_len = len3(axis_raw);
        if blade_len < 1e-4 {
            return None;
        }
        let axis = v3_mul(axis_raw, 1.0 / blade_len);
        let tip_speed = prev_blade
            .filter(|_| dt > 1e-4)
            .map_or(blade.speed, |pb| len3(sub3(blade.tip, pb.tip)) / dt);
        let h = &self.surface[side];
        if !(physx_touch || tip_speed >= 0.55 || h.active) {
            return None;
        }
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return None;
        }
        let ray_non_puppet = |a: [f32; 3], b: [f32; 3]| -> Option<WorldContact> {
            let mut tr = TraceHit::default();
            if raycast_preset(&sq, a, b, "Bullet logic", false, &mut tr)
                && !tr.is_flesh
                && (tr.entity.is_null() || !r::is_a(&tr.entity, "ScriptedPuppet"))
            {
                return Some(WorldContact {
                    pos: tr.pos,
                    normal: tr.normal,
                    family: tr.family,
                    is_flesh: false,
                    entity: if tr.entity.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&tr.entity) },
                });
            }
            tr = TraceHit::default();
            if raycast_group(&sq, a, b, "Static", false, false, &mut tr)
                && !tr.is_flesh
                && (tr.entity.is_null() || !r::is_a(&tr.entity, "ScriptedPuppet"))
            {
                return Some(WorldContact {
                    pos: tr.pos,
                    normal: tr.normal,
                    family: tr.family,
                    is_flesh: false,
                    entity: if tr.entity.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&tr.entity) },
                });
            }
            None
        };

        let release_limit = if physx_touch { HAND_RELEASE_TOUCH } else { HAND_RELEASE };
        let mut hit: Option<WorldContact> = None;
        if h.active {
            if let Some(hp) = h.point {
                let solved_depth = dot3(sub3(blade.tip, hp), h.normal);
                if let Some(rt) = raw_tip {
                    let raw_depth = dot3(sub3(rt, hp), h.normal);
                    if raw_depth <= release_limit && solved_depth.abs() <= CONTACT_REACH {
                        let center = v3_add(rt, v3_mul(h.normal, -raw_depth));
                        hit = ray_non_puppet(
                            v3_add(center, v3_mul(h.normal, 0.035)),
                            v3_add(center, v3_mul(h.normal, -0.035)),
                        );
                    }
                }
                if hit.is_none() {
                    hit = ray_non_puppet(
                        v3_add(blade.tip, v3_mul(h.normal, 0.035)),
                        v3_add(blade.tip, v3_mul(h.normal, -0.035)),
                    );
                }
            }
        }
        if hit.is_none() {
            if let Some(rt) = raw_tip {
                let pv = sub3(rt, blade.tip);
                let pl = len3(pv);
                if pl >= 0.004 {
                    let pd = v3_mul(pv, 1.0 / pl);
                    hit = ray_non_puppet(v3_add(blade.tip, v3_mul(pd, -0.045)), v3_add(blade.tip, v3_mul(pd, 0.095)));
                    if hit.is_none() && blade_len > 0.12 {
                        let mid70 = v3_add(blade.base, v3_mul(axis, blade_len * 0.72));
                        hit = ray_non_puppet(v3_add(mid70, v3_mul(pd, -0.045)), v3_add(mid70, v3_mul(pd, 0.095)));
                    }
                }
            }
        }
        let end_pt = v3_add(blade.tip, v3_mul(axis, 0.045));
        if hit.is_none() {
            hit = ray_non_puppet(blade.base, end_pt);
        }
        if hit.is_none() && tip_speed >= 0.60 {
            if let Some(pb) = prev_blade {
                hit = ray_non_puppet(pb.tip, end_pt);
            }
        }
        if hit.is_none() && physx_touch {
            let ref_v = if axis[2].abs() < 0.85 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
            let u1 = norm3(cross3(axis, ref_v));
            let u2 = norm3(cross3(axis, u1));
            for d in [u1, v3_mul(u1, -1.0), u2, v3_mul(u2, -1.0)] {
                if let Some(c) = ray_non_puppet(v3_add(blade.tip, v3_mul(d, -0.03)), v3_add(blade.tip, v3_mul(d, 0.075))) {
                    hit = Some(c);
                    break;
                }
            }
        }
        hit
    }

    fn age_sparks(&mut self, dt: f32) {
        let mut i = 0;
        while i < self.sparks.len() {
            self.sparks[i].ttl -= dt;
            if self.sparks[i].ttl <= 0.0 {
                if let Some(old) = self.sparks.remove(i) {
                    rt::call(&old.handle, "Kill", &[]);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Exact `world_surface.lua:495-690`: front-edge projection, `rawTip` hold gating, vector EMA, tremor rejection,
    /// reversal detector, 6-decal gap fill, elemental/steel sparks (capped at 2), per-material audio cues, and strike latch.
    #[allow(clippy::too_many_arguments)]
    fn tick_world_surface(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        side: usize,
        blade: &BladeGeom,
        contact: &WorldContact,
        raw_tip: Option<[f32; 3]>,
        physx_touch: bool,
        element: &str,
        body_delta: [f32; 3],
        dt: f32,
        now: f64,
    ) {
        let n = contact.normal;
        let axis_raw = sub3(blade.tip, blade.base);
        let blade_len = len3(axis_raw);
        let mut tip_solved = blade.tip;
        let mut tip_raw = raw_tip;
        let mut depth = dot3(sub3(tip_solved, contact.pos), n);
        if depth.abs() > SAME_FACE_PLANE && blade_len > 0.12 {
            let axis = v3_mul(axis_raw, 1.0 / blade_len);
            let proj_t = (dot3(sub3(contact.pos, blade.base), axis) / blade_len).clamp(0.25, 1.0);
            let blade_pt = v3_add(blade.base, v3_mul(axis, proj_t * blade_len));
            let blade_depth = dot3(sub3(blade_pt, contact.pos), n);
            if blade_depth.abs() < depth.abs() {
                tip_solved = blade_pt;
                depth = blade_depth;
                if let Some(rt) = raw_tip {
                    tip_raw = Some(v3_add(blade_pt, sub3(rt, blade.tip)));
                }
            }
        }
        let release_limit = if physx_touch { HAND_RELEASE_TOUCH } else { HAND_RELEASE };
        let raw_depth = tip_raw.map(|rt| dot3(sub3(rt, contact.pos), n));
        let use_raw = raw_depth.is_some_and(|rd| rd <= release_limit);
        let h_prev_supported = self.surface[side].active
            && self.surface[side].point.is_some_and(|hp| {
                dot3(self.surface[side].normal, n) >= SAME_FACE_DOT
                    && dot3(sub3(contact.pos, hp), self.surface[side].normal).abs() <= SAME_FACE_PLANE
            });
        let close = depth.abs() <= if h_prev_supported { CONTACT_REACH } else { SAME_FACE_PLANE };
        let held = close && (raw_depth.is_none() || use_raw);
        let tip_use = if use_raw { tip_raw.unwrap_or(tip_solved) } else { tip_solved };
        let projected = v3_add(tip_use, v3_mul(n, -dot3(sub3(tip_use, contact.pos), n)));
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

        if !same_face || !held || step_dist > 0.22 {
            h.mark_anchor = held.then_some(projected);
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
        h.last_tip = held.then_some(projected);
        h.active = held;
        h.normal = n;
        h.point = Some(contact.pos);
        h.material_fam = Some(contact.family);

        // Friction speed feeding `tick_hand_heat` (exact `world_surface.lua:628-633`).
        if same_face && held && step_dist <= 0.22 && contact.family != SurfaceFamily::Rubber {
            if blade.is_katana || (h.scratching && smooth_speed >= AUDIO_MIN_SPEED) {
                h.friction_speed = smooth_speed;
            }
        }

        let do_scrape_fx = same_face && held && h.scratching && smooth_speed >= AUDIO_MIN_SPEED && step_dist <= 0.22;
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
            self.spawn_scratch_decal(contact.family, pt, n, tan, None);
        }
        if spark_due {
            if self.spawn_spark_if_applicable(contact.family, contact.pos, n, tan_for_fx, smooth_speed, element) {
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

    fn spawn_scratch_decal(
        &mut self,
        fam: SurfaceFamily,
        point: [f32; 3],
        normal: [f32; 3],
        tangent: [f32; 3],
        override_path: Option<&str>,
    ) {
        let raw_across = cross3(normal, tangent);
        if len3(raw_across) < 0.01 {
            return;
        }
        let mut across = norm3(raw_across);
        if across[2] < -0.15 {
            across = [-across[0], -across[1], -across[2]];
        }
        let placed = v3_add(point, v3_mul(normal, 0.009));
        let path = override_path.unwrap_or_else(|| scratch_decal_path(fam));
        if let Some(inst) = spawn_fx_oriented(path, placed, across, normal) {
            if self.scratch_marks.len() >= MAX_SCRATCH_MARKS {
                if let Some(old) = self.scratch_marks.pop_front() {
                    rt::call(&old, "Kill", &[]);
                }
            }
            self.scratch_marks.push_back(inst);
            self.scratch_count += 1;
        }
    }

    /// 1:1 `world_surface.lua:275-294`: elemental sparks (`speed >= 0.70 m/s`) or steel sparks, capped at `MAX_SPARKS = 2` (`0.20 s` TTL).
    fn spawn_spark_if_applicable(
        &mut self,
        fam: SurfaceFamily,
        point: [f32; 3],
        normal: [f32; 3],
        tangent: [f32; 3],
        speed: f32,
        element: &str,
    ) -> bool {
        let elem_path = match element {
            "thermal" => Some("base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_thermal_trail.effect"),
            "electric" => Some("base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_electric_trail.effect"),
            "chemical" => Some("base\\fx\\weapons\\cyberware\\mantisblades\\trail\\w_mantis_blade_chemical_trail.effect"),
            _ => None,
        };
        let path = if let Some(ep) = elem_path.filter(|_| speed >= 0.70) {
            ep
        } else if let Some(min_spd) = spark_min_speed(fam).filter(|&m| speed >= m) {
            let _ = min_spd;
            if speed >= 2.6 {
                "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect"
            } else {
                "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"
            }
        } else {
            return false;
        };
        let dir = norm3(v3_add(normal, v3_mul(tangent, 1.1)));
        let Some(inst) = spawn_fx_simple(path, v3_add(point, v3_mul(normal, 0.02)), dir) else {
            return false;
        };
        if self.sparks.len() >= MAX_SPARKS {
            if let Some(old) = self.sparks.pop_front() {
                rt::call(&old.handle, "Kill", &[]);
            }
        }
        self.sparks.push_back(TimedFx { handle: inst, ttl: SPARK_LIFE });
        true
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

    /// Exact `blade_heat.lua:307-476`: warmup delay, nonlinear cooling, exponential water quench, blood boil,
    /// dynamic glow light (`Light1L_Heat_Blade` / `Light1R_Heat_Blade`), and continuous smoke plumes (`UpdateTransform`).
    #[allow(clippy::too_many_arguments)]
    fn tick_hand_heat(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        side: usize,
        blade: &BladeGeom,
        friction_speed: f32,
        direct_heat_add: f32,
        dt: f32,
        now: f64,
    ) {
        let sword = blade.is_katana;
        let min_spd = if sword { HEAT_MIN_SPEED_KATANA } else { HEAT_MIN_SPEED_MANTIS };
        let warmup = if sword { HEAT_WARMUP_KATANA } else { HEAT_WARMUP_MANTIS };
        let sliding = friction_speed >= min_spd;

        // Water quenching poll every 70 ms (with Katana mid-blade check at 60%, exact `blade_heat.lua:261-284`).
        {
            let tb = &mut self.tb[side];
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
                    if super::depot_has(HEAT_SMOKE_MANTIS) {
                        spawn_fx_simple(HEAT_SMOKE_MANTIS, blade.tip, [0.0, 0.0, 1.0]);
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

        // Dynamic weapon glow light (`blade_heat.lua:307-339`: `Light1L_Heat_Blade` / `Light1R_Heat_Blade`).
        let heat_now = self.tb[side].heat;
        let wet_now = self.tb[side].submerged;
        update_heat_light(&mut self.tb[side], player, weapon, side, heat_now, dt);

        // Continuous heat smoke plume (`blade_heat.lua:360-396, 466-475`) with 0.25 start / 0.16 stop hysteresis.
        let (along, res_path) = if sword {
            let stage = if heat_now >= 0.81 { 2 } else if heat_now >= 0.56 { 1 } else { 0 };
            let a = match stage {
                2 => 0.74,
                1 => 0.82,
                _ => 0.88,
            };
            (Some(a), HEAT_SMOKE_KATANA[stage])
        } else {
            (None, HEAT_SMOKE_MANTIS)
        };
        let threshold = if self.tb[side].smoke_fx.is_some() { 0.16 } else { 0.25 };
        let smoke_pose = if !wet_now && heat_now >= threshold {
            self.resolve_heat_smoke_pose(weapon, side, blade, along)
        } else {
            None
        };
        update_heat_smoke(&mut self.tb[side], smoke_pose, res_path, dt);
    }

    fn resolve_heat_smoke_pose(
        &mut self,
        weapon: &Handle,
        side: usize,
        blade: &BladeGeom,
        along: Option<f32>,
    ) -> Option<([f32; 3], [f32; 4])> {
        if along.is_none() && !weapon.is_null() && !blade.is_hybrid {
            let wid = crate::mechanics::melee::entity_id(weapon);
            if wid != 0 {
                if self.slot_weapon_eid != wid {
                    self.slot_weapon_eid = wid;
                    self.slot_comp = WeakHandle::null();
                }
                if self.slot_comp.lock().is_null() {
                    let sc = rt::obj(weapon, "FindComponentByName", &[A::Name(CName::hashed("fx_slots").0)]);
                    if !sc.is_null() {
                        self.slot_comp = WeakHandle::from_handle(&sc);
                    }
                }
                let sc = self.slot_comp.lock();
                if !sc.is_null() {
                    let slot = if side == 0 { "mantis_main_L" } else { "mantis_main_R" };
                    if let Some(wt) = crate::blade_natives::slot_frame(sc.instance, CName::hashed(slot).0) {
                        let mut p = wt.position();
                        let q = wt.orientation();
                        if side == 1 {
                            p = v3_add(p, super::qrot(q, [0.025, 0.0, 0.0]));
                        }
                        if p.iter().all(|v| v.is_finite()) {
                            return Some((p, q));
                        }
                    }
                }
            }
        }
        let d = sub3(blade.tip, blade.base);
        if len3(d) < 1e-4 {
            return None;
        }
        let axis = norm3(d);
        let t = along.unwrap_or(0.62);
        let mid = v3_add(blade.base, v3_mul(d, t));
        let up = if axis[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        Some((mid, super::quat_from_dir_up(axis, up)))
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
            None => 0.80,
        };
        // 1:1 `blade_blood.lua:314-321`: spawn 3D world mesh `blood_drop_red.ent`, falling back to `.effect`.
        let mesh_id = if super::depot_has(DROP_MESH_ENT) {
            crate::mechanics::lobby_spawn::spawn_tagged(
                DROP_MESH_ENT,
                "default",
                [f64::from(origin[0]), f64::from(origin[1]), f64::from(origin[2])],
                [0.0, 0.0, 0.0, 1.0],
                &["PCOMantisBlood"],
            )
        } else {
            None
        };
        let fx = if mesh_id.is_none() && super::depot_has("pco_vr\\mantis\\pco_mantis_blood_drop.effect") {
            super::spawn_fx_quat("pco_vr\\mantis\\pco_mantis_blood_drop.effect", origin, [0.0, 0.0, 0.0, 1.0])
        } else {
            None
        };
        if self.pending_drops.len() < 32 {
            self.pending_drops.push(FallingDrop {
                mesh_id,
                mesh_ent: WeakHandle::null(),
                fx,
                origin,
                elapsed: 0.0,
                remaining,
                hit,
                side,
            });
        } else {
            crate::mechanics::lobby_spawn::delete(mesh_id);
            if let Some(h) = fx {
                rt::call(&h, "Kill", &[]);
            }
        }
    }

    fn tick_falling_drops(&mut self, dt: f32) {
        let mut i = 0;
        while i < self.pending_drops.len() {
            self.pending_drops[i].remaining -= dt;
            self.pending_drops[i].elapsed += dt;
            if self.pending_drops[i].remaining > 0.0 {
                if let Some(id) = self.pending_drops[i].mesh_id {
                    let t = self.pending_drops[i].elapsed;
                    let o = self.pending_drops[i].origin;
                    let p = [
                        f64::from(o[0]),
                        f64::from(o[1]),
                        f64::from(o[2] - 0.5 * DROP_GRAVITY * t * t),
                    ];
                    let mut ent = self.pending_drops[i].mesh_ent.lock();
                    if ent.is_null() {
                        ent = crate::mechanics::lobby_spawn::find_entity(Some(id));
                        if !ent.is_null() {
                            self.pending_drops[i].mesh_ent = WeakHandle::from_handle(&ent);
                        }
                    }
                    if !ent.is_null() {
                        let _ = crate::mechanics::lobby_spawn::set_world(&ent, p, [0.0, 0.0, 0.0, 1.0]);
                    }
                }
                i += 1;
            } else {
                let drop = self.pending_drops.swap_remove(i);
                let hit = drop.hit;
                let _ = drop.side;
                clear_falling_drop(drop);
                if let Some(hit) = hit {
                    self.place_drip_decal(hit.pos, hit.normal);
                }
            }
        }
    }

    fn detect_gore_runners(&mut self) -> bool {
        if !self.gore_runners_checked {
            self.gore_runners_checked = true;
            self.has_gore_runners = super::depot_has(
                "base\\fx\\characters\\_damage\\impacts\\gorerunners_droplets_test\\droplet_1.effect",
            );
        }
        self.has_gore_runners
    }

    fn place_drip_decal(&mut self, pos: [f32; 3], normal: [f32; 3]) -> bool {
        self.step_seq = self.step_seq.wrapping_add(1);
        let at = v3_add(pos, v3_mul(normal, 0.008));
        let roll = (self.step_seq as f32 * 1.17) % std::f32::consts::TAU;
        let path = if self.detect_gore_runners() {
            if self.step_seq & 1 == 0 {
                "base\\fx\\characters\\_damage\\impacts\\gorerunners_droplets_test\\droplet_1.effect"
            } else {
                "base\\fx\\characters\\_damage\\impacts\\gorerunners_droplets_test\\droplet_2.effect"
            }
        } else if super::depot_has("pco_vr\\mantis\\pco_mantis_blood_dot.effect") {
            "pco_vr\\mantis\\pco_mantis_blood_dot.effect"
        } else {
            "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_ground.effect"
        };
        if let Some(fx) = spawn_fx_surface(path, at, normal, roll) {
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

        // Exact `blade_blood.lua:757-766`: orient droplets with `surface_quat(dir, 0.0)` (+Z along `dir`), and skip
        // `pco_mantis_blood_flick.effect` on swords so all 4 ballistic `blood_flick_red.ent` droplets track the arc!
        let rotation = surface_quat(dir, 0.0);
        let fx = if !sword && duration >= 0.045 && super::depot_has("pco_vr\\mantis\\pco_mantis_blood_flick.effect") {
            super::spawn_fx_quat("pco_vr\\mantis\\pco_mantis_blood_flick.effect", origin, rotation)
        } else {
            None
        };
        let fx_active = fx.is_some();
        if let Some(old) = self.trails[side].replace(BloodTrail {
            origin,
            velocity,
            rotation,
            duration,
            elapsed: 0.0,
            hit,
            spawned: 0,
            particles: Vec::with_capacity(TRAIL_DROPLETS),
            spawn_failed: false,
            fx,
            fx_active,
            fx_checked: false,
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
            if trail.fx_active && !trail.fx_checked && trail.elapsed >= 0.06 {
                trail.fx_checked = true;
                if let Some(ref fx_h) = trail.fx {
                    if !r::b(fx_h, "IsValid", &[]) {
                        rt::call(fx_h, "Kill", &[]);
                        trail.fx = None;
                        trail.fx_active = false;
                        trail.spawn_failed = false;
                    }
                }
            }
            // 1:1 `blade_blood.lua:391-428`: spawn & move 3D `blood_flick_red.ent` droplets along ballistic arc!
            let limit = if !trail.fx_active {
                TRAIL_DROPLETS
            } else if trail.duration >= 0.09 {
                1
            } else {
                0
            };
            let has_mesh = super::depot_has(FLICK_MESH_ENT);
            let drop_fx = "pco_vr\\mantis\\pco_mantis_blood_drop.effect";
            while trail.particles.len() < limit
                && !trail.spawn_failed
                && trail.elapsed >= trail.particles.len() as f32 * TRAIL_INTERVAL
            {
                let delay = trail.particles.len() as f32 * TRAIL_INTERVAL;
                let t = (trail.elapsed - delay).max(0.0);
                let pos = [
                    trail.origin[0] + trail.velocity[0] * t,
                    trail.origin[1] + trail.velocity[1] * t,
                    trail.origin[2] + trail.velocity[2] * t - 0.5 * DROP_GRAVITY * t * t,
                ];
                let spawned_id = if has_mesh {
                    crate::mechanics::lobby_spawn::spawn_tagged(
                        FLICK_MESH_ENT,
                        "default",
                        [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
                        [
                            f64::from(trail.rotation[0]),
                            f64::from(trail.rotation[1]),
                            f64::from(trail.rotation[2]),
                            f64::from(trail.rotation[3]),
                        ],
                        &["PCOMantisBlood"],
                    )
                } else {
                    None
                };
                if let Some(id) = spawned_id {
                    trail.particles.push(TrailParticle { mesh_id: id, entity: WeakHandle::null(), delay });
                    trail.spawned += 1;
                } else {
                    trail.spawn_failed = true;
                    if !trail.fx_active && trail.particles.is_empty() && super::depot_has(drop_fx) {
                        trail.fx = super::spawn_fx_quat(drop_fx, pos, [0.0, 0.0, 0.0, 1.0]);
                    }
                    break;
                }
            }
            for pt in &mut trail.particles {
                let t = (trail.elapsed - pt.delay).max(0.0);
                let pos = [
                    f64::from(trail.origin[0] + trail.velocity[0] * t),
                    f64::from(trail.origin[1] + trail.velocity[1] * t),
                    f64::from(trail.origin[2] + trail.velocity[2] * t - 0.5 * DROP_GRAVITY * t * t),
                ];
                let mut ent = pt.entity.lock();
                if ent.is_null() {
                    ent = crate::mechanics::lobby_spawn::find_entity(Some(pt.mesh_id));
                    if !ent.is_null() {
                        pt.entity = WeakHandle::from_handle(&ent);
                    }
                }
                if !ent.is_null() {
                    let _ = crate::mechanics::lobby_spawn::set_world(
                        &ent,
                        pos,
                        [
                            f64::from(trail.rotation[0]),
                            f64::from(trail.rotation[1]),
                            f64::from(trail.rotation[2]),
                            f64::from(trail.rotation[3]),
                        ],
                    );
                }
            }
            if !trail.fx_active {
                if let Some(ref fx_h) = trail.fx {
                    let p = [
                        f64::from(trail.origin[0] + trail.velocity[0] * trail.elapsed),
                        f64::from(trail.origin[1] + trail.velocity[1] * trail.elapsed),
                        f64::from(trail.origin[2] + trail.velocity[2] * trail.elapsed),
                    ];
                    let xf = crate::mechanics::reload_core::world_bytes(p, [0.0, 0.0, 0.0, 1.0]);
                    rt::call(fx_h, "UpdateTransform", &[A::P(xf.as_ptr().cast())]);
                }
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
        let primary_path = if self.detect_gore_runners() {
            if is_floor {
                "base\\fx\\characters\\_damage\\impacts\\gorerunners_droplets_test\\ch_floor_blades_splatter_01.effect"
            } else {
                "base\\fx\\characters\\_damage\\impacts\\gorerunners_droplets_test\\ch_wall_splatter_blades_01.effect"
            }
        } else if is_floor {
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
                    if let Some(surf) = ray_world_blood(&sq, from, to, false) {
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

    fn sync_visual_overlays(&mut self, player: &Handle, weapon: &Handle, side: usize, blade: &BladeGeom, now: f64) {
        if weapon.is_null() || blade.is_hybrid {
            stop_friction_effect(&mut self.tb[side], side);
            return;
        }
        let wid = crate::mechanics::melee::entity_id(weapon);
        let stage = if blade.is_katana {
            katana_heat_stage(self.tb[side].heat)
        } else if blade.is_knife {
            0
        } else {
            ((self.tb[side].heat * 30.0).round() as i32).clamp(0, 30)
        };
        let blood_tier = if blade.is_katana || blade.is_knife {
            katana_blood_tier(self.tb[side].blood)
        } else {
            u8::from(self.tb[side].blood >= 0.12)
        };
        let faces = self.tb[side].faces;

        // Continuous native Mantis friction emission track (`pco_friction_left` / `pco_friction_right` via `worldEffectBlackboard("heatValue")`).
        if !blade.is_katana && !blade.is_knife {
            let emission = if stage > 0 { self.tb[side].heat } else { 0.0 };
            update_friction_effect(&mut self.tb[side], weapon, side, emission, now);
        } else {
            stop_friction_effect(&mut self.tb[side], side);
        }

        if blade.is_katana || blade.is_knife {
            let mask = blade_finish_chunk_mask(self.tb[side].blood, stage, faces, blade.is_knife);
            // Reset overlay state if weapon entity changed.
            if self.katana_surface.owner_eid != wid {
                self.katana_surface.reset();
                self.katana_surface.owner_eid = wid;
                self.katana_surface.owner = WeakHandle::from_handle(weapon);
                self.cached_katana_eid = 0;
                self.cached_katana_overlay = WeakHandle::null();
                self.tb[side].last_stage_applied = -1;
                self.tb[side].last_blood_tier = 255;
                self.tb[side].last_faces_applied = 255;
            }

            // The independent overlay (knives & fallback katanas) is on the weapon: `BladeSurfaceOverlay::follow`.
            if self.katana_surface.spawn_id.is_some() {
                if mask == 0 {
                    self.katana_surface.drop_entity();
                    self.katana_surface.spawns = 0;
                    self.tb[side].last_stage_applied = stage;
                    self.tb[side].last_blood_tier = blood_tier;
                    self.tb[side].last_faces_applied = faces;
                    return;
                }
                let ent = self.katana_surface.entity.lock();
                if ent.is_null() {
                    return;
                }
                if self.katana_surface.applied_mask != mask && now >= self.katana_surface.next_finish {
                    let vis = rt::obj(&ent, "FindComponentByName", &[A::Name(CName::hashed("pco_mantis_visual").0)]);
                    if !vis.is_null() {
                        if let Some(f) = rt::field(&vis, "chunkMask") {
                            unsafe { *(f.ptr as *mut u64) = mask };
                        }
                        let applied = if !self.katana_surface.finish_ready {
                            crate::engine_objects::component_change_appearance(&vis, CName::hashed("default").0, false)
                                || crate::engine_objects::component_refresh_appearance(&vis)
                        } else {
                            crate::engine_objects::component_refresh_appearance(&vis)
                        };
                        self.katana_surface.next_finish = now + 0.075;
                        if applied {
                            self.katana_surface.finish_ready = true;
                            self.katana_surface.applied_mask = mask;
                            self.tb[side].last_stage_applied = stage;
                            self.tb[side].last_blood_tier = blood_tier;
                            self.tb[side].last_faces_applied = faces;
                        }
                    }
                }
                return;
            }

            // Knives ALWAYS use independent `pco_vr\katana\knife_*.ent` overlay (exact `katana.lua:447-488`).
            let need_independent = blade.is_knife || self.katana_surface.use_fallback;
            if need_independent {
                if mask == 0 {
                    self.tb[side].last_stage_applied = stage;
                    self.tb[side].last_blood_tier = blood_tier;
                    self.tb[side].last_faces_applied = faces;
                    return;
                }
                if now >= self.katana_surface.next_finish && self.katana_surface.spawns < 3 {
                    let asset = if blade.is_knife {
                        select_knife_overlay_asset(weapon, blade)
                    } else {
                        "pco_vr\\katana\\surface.ent"
                    };
                    if super::depot_has(asset) {
                        if let (Ok(wp), Ok(wq)) = (
                            crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[]),
                            crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[]),
                        ) {
                            self.katana_surface.spawns += 1;
                            self.katana_surface.asset = asset;
                            self.katana_surface.spawn_id = crate::mechanics::lobby_spawn::spawn_tagged(
                                asset,
                                "default",
                                [f64::from(wp[0]), f64::from(wp[1]), f64::from(wp[2])],
                                [f64::from(wq[0]), f64::from(wq[1]), f64::from(wq[2]), f64::from(wq[3])],
                                &["PCOKatanaSurface"],
                            );
                            self.katana_surface.created_at = now;
                            self.katana_surface.next_finish = now;
                            self.katana_surface.finish_ready = false;
                            self.katana_surface.applied_mask = 0;
                        }
                    }
                }
                return;
            }

            // Baked katana component (`pco_katana_root` / `pco_katana_finish`) with render-proxy verification & fallback (`katana.lua:572-665`).
            if self.cached_katana_eid != wid {
                self.cached_katana_eid = wid;
                let mut overlay = rt::obj(weapon, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_root").0)]);
                if overlay.is_null()
                    || (!r::is_a(&overlay, "entMeshComponent") && !r::is_a(&overlay, "entSkinnedMeshComponent"))
                {
                    overlay = rt::obj(weapon, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_finish").0)]);
                }
                self.cached_katana_overlay = if overlay.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&overlay) };
            }
            let ov = self.cached_katana_overlay.lock();
            if ov.is_null() {
                if mask != 0 {
                    self.katana_surface.use_fallback = true;
                }
                return;
            }
            // Verify baked proxy became resident 0.50 s after first non-zero mask; if not, fall back to `surface.ent`.
            if mask != 0 && self.katana_surface.finish_ready && self.katana_surface.verify_at > 0.0 && now >= self.katana_surface.verify_at {
                self.katana_surface.verify_at = 0.0;
                if !crate::engine_objects::component_dissolve_ready(&ov) {
                    if let Some(f) = rt::field(&ov, "chunkMask") {
                        unsafe { *(f.ptr as *mut u64) = 0 };
                    }
                    let _ = crate::engine_objects::component_refresh_appearance(&ov);
                    self.katana_surface.finish_ready = false;
                    self.katana_surface.use_fallback = true;
                    return;
                }
            }
            if self.tb[side].last_stage_applied == stage
                && self.tb[side].last_blood_tier == blood_tier
                && self.tb[side].last_faces_applied == faces
                && self.katana_surface.applied_mask == mask
            {
                return;
            }
            if now < self.katana_surface.next_finish {
                return;
            }
            self.katana_surface.next_finish = now + 0.075;
            if let Some(f) = rt::field(&ov, "chunkMask") {
                unsafe { *(f.ptr as *mut u64) = mask };
            }
            let ok = if mask != 0 && !self.katana_surface.finish_ready {
                crate::engine_objects::component_change_appearance(&ov, CName::hashed("default").0, false)
                    || crate::engine_objects::component_refresh_appearance(&ov)
            } else {
                crate::engine_objects::component_refresh_appearance(&ov)
            };
            if ok {
                if mask != 0 && !self.katana_surface.finish_ready {
                    self.katana_surface.verify_at = now + 0.50;
                }
                self.katana_surface.finish_ready = mask != 0;
                self.katana_surface.applied_mask = mask;
                self.tb[side].last_stage_applied = stage;
                self.tb[side].last_blood_tier = blood_tier;
                self.tb[side].last_faces_applied = faces;
            } else if mask != 0 {
                if let Some(f) = rt::field(&ov, "chunkMask") {
                    unsafe { *(f.ptr as *mut u64) = 0 };
                }
                self.katana_surface.use_fallback = true;
            }
        } else {
            let has_heat_asset = super::depot_has("pco_vr\\mantis\\blade_heat.xbm");
            let eff_stage = if has_heat_asset { stage } else { 0 };
            let stained_tier: u8 = if blood_tier > 0 { 1 } else { 0 };
            if self.tb[side].last_stage_applied == eff_stage
                && self.tb[side].last_blood_tier == stained_tier
            {
                return;
            }
            if now < self.tb[side].mantis_next_at {
                return;
            }
            const LEFT_EDGE_HASH: u64 = 12_670_533_389_191_713_348;
            const RIGHT_EDGE_HASH: u64 = 6_428_493_069_994_195_059;
            let both_missing = self.cached_mantis_edges[0].lock().is_null() && self.cached_mantis_edges[1].lock().is_null();
            if self.cached_mantis_eid != wid || (both_missing && (now - self.cached_mantis_scan_at) >= 1.5) {
                self.cached_mantis_eid = wid;
                self.cached_mantis_scan_at = now;
                self.cached_mantis_edges = [WeakHandle::null(), WeakHandle::null()];
                self.tb[0].base_appearance = None;
                self.tb[1].base_appearance = None;
                let mut found = [false, false];
                let scan_owner = |owner: &Handle, edges: &mut [WeakHandle; 2], found: &mut [bool; 2]| {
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
                            edges[0] = WeakHandle::from_handle(&h);
                            found[0] = true;
                        } else if mh == RIGHT_EDGE_HASH {
                            edges[1] = WeakHandle::from_handle(&h);
                            found[1] = true;
                        }
                        if found[0] && found[1] {
                            break;
                        }
                    }
                };
                scan_owner(weapon, &mut self.cached_mantis_edges, &mut found);
                if !(found[0] && found[1]) {
                    for slot in ["AttachmentSlots.WeaponRight", "AttachmentSlots.WeaponLeft", "AttachmentSlots.LeftArm", "AttachmentSlots.RightArm"] {
                        if found[0] && found[1] {
                            break;
                        }
                        let it = crate::mechanics::belt::in_slot(player, slot);
                        if !it.is_null() && it.instance != weapon.instance {
                            scan_owner(&it, &mut self.cached_mantis_edges, &mut found);
                        }
                    }
                }
                if !(found[0] && found[1]) {
                    scan_owner(player, &mut self.cached_mantis_edges, &mut found);
                }
            }
            let comp = self.cached_mantis_edges[side].lock();
            if !comp.is_null() && crate::engine_objects::component_dissolve_ready(&comp) {
                // Preserve non-default Mantis base appearance (`max_tac`/`electric`/`chemical`) (`blade_heat.lua:207-211`).
                let cold = self.tb[side].base_appearance.get_or_insert_with(|| {
                    let cur = rt::field(&comp, "meshAppearance")
                        .map(|f| CName(unsafe { *(f.ptr as *const u64) }).text())
                        .unwrap_or_default();
                    strip_heat_blood_appearance(&cur)
                });
                let stained = stained_tier > 0;
                let app = if eff_stage > 0 {
                    if stained {
                        format!("pco_heat_{cold}_{eff_stage}_blood")
                    } else {
                        format!("pco_heat_{cold}_{eff_stage}")
                    }
                } else if stained {
                    format!("pco_blood_{cold}")
                } else {
                    cold.clone()
                };
                if crate::engine_objects::component_change_appearance(&comp, CName::hashed(&app).0, false) {
                    self.tb[side].last_stage_applied = eff_stage;
                    self.tb[side].last_blood_tier = stained_tier;
                    self.tb[side].last_faces_applied = faces;
                    self.tb[side].mantis_next_at = now + 0.085;
                    self.tb[side].friction_ready_at = now + 0.085;
                } else {
                    // Back off cleanly on unsupported appearance names so we never retry every frame at 90 Hz.
                    self.tb[side].mantis_next_at = now + 0.35;
                }
            } else {
                // Back off cleanly while dissolve is not ready or mesh variant lacks custom edge hash.
                self.tb[side].mantis_next_at = now + 0.25;
            }
        }
    }

    pub fn known_corpses(&self) -> Vec<(u64, WeakHandle)> {
        self.corpses.iter().map(|(eid, body, _)| (*eid, body.clone())).collect()
    }

    /// A corpse near the player: its id, 0 without one.
    fn note_corpse(&mut self, body: &Handle, now: f64) -> u64 {
        let eid = crate::mechanics::melee::entity_id(body);
        if eid == 0 {
            return 0;
        }
        if let Some(known) = self.corpses.iter_mut().find(|c| c.0 == eid) {
            known.2 = now;
            return eid;
        }
        if self.corpses.len() >= MOST_CORPSES {
            if let Some(oldest) = (0..self.corpses.len()).min_by(|&a, &b| self.corpses[a].2.total_cmp(&self.corpses[b].2)) {
                self.corpses.swap_remove(oldest);
            }
        }
        self.corpses.push((eid, WeakHandle::from_handle(body), now));
        eid
    }

    fn poll_corpses(&mut self, player: &Handle, now: f64) {
        if now - self.corpse_poll_at < CORPSE_POLL {
            return;
        }
        self.corpse_poll_at = now;
        for body in crate::mechanics::hand_collision::corpses_near(player, 3.5) {
            self.note_corpse(&body, now);
        }
    }

    /// Notes how fast this hand's weapon goes; false when it cannot have been swung so (`body_blow::gathered`).
    fn swing_gathered(&mut self, side: usize, speed: f32, now: f64) -> bool {
        let (before, at) = std::mem::replace(&mut self.last_swing[side], (speed, now));
        super::body_blow::gathered(speed, if now - at <= 0.12 { before } else { 0.0 })
    }

    /// The dead in the way of a weapon the blade stages do not follow.
    pub fn strike_the_dead(&mut self, player: &Handle, swings: &[Swing], cuts: bool, now: f64) {
        self.poll_corpses(player, now);
        let Some(side) = swings.first().map(|s| s.side) else { return };
        if !self.swing_gathered(side, swings.iter().map(|s| len3(s.vel)).fold(0.0, f32::max), now) {
            return;
        }
        for s in swings {
            let may_cut = cuts && s.arm.takes_limbs() && now - self.surface[s.side].corpse_at >= CORPSE_COOLDOWN;
            if self.strike_corpses(player, s, may_cut, cuts, false, now) {
                self.surface[s.side].corpse_at = now;
                play_haptic(s.hands(), 0.72, 55.0);
            }
        }
    }

    /// What a hard blow breaks for good: a head, the belly. True when it just did.
    fn break_corpse(&mut self, player: &Handle, s: &Swing, eid: u64, npc: &Handle, met: &Touch, speed: f32, now: f64) -> bool {
        // gameDismBodyPart: the head, the trunk.
        const HEAD: f64 = 1.0;
        const TRUNK: f64 = 8192.0;
        let (part, wound, gone, step) = if met.head() {
            match s.arm.crushes(speed, s.both_hands) {
                Crush::No => return false,
                Crush::Crushed => (HEAD, "HOLE", false, 1),
                Crush::Burst => (HEAD, "COARSE", true, 3),
            }
        } else if met.trunk() && s.arm.opens_trunk(speed) {
            (TRUNK, "HOLE", true, 4)
        } else {
            return false;
        };
        self.broken.retain(|_, b| now - b.1 < CORPSE_MEMORY);
        let known = self.broken.entry(eid).or_insert((0, now));
        if known.0 & step == step {
            return false;
        }
        *known = (known.0 | step, now);
        super::combat_guards::allow_cut(eid);
        let at = [met.at[0], met.at[1], met.at[2], 1.0f32];
        let wound_type = r::ev("gameDismWoundType", wound);
        rt::static_call("DismembermentComponent", "RequestDismemberment", &[A::H(npc), A::N(part), A::N(wound_type), A::P(at.as_ptr().cast()), A::B(gone)]);
        if step == 3 {
            // Nothing is left to strike there.
            self.corpse_severed.cut(eid, WeakHandle::from_handle(npc), 4);
        }
        play_sound(player, "w_melee_gore_blood_squish");
        cvr_host::log!("[bp] a corpse's {} broken by {:?}: {wound}\n", if part == HEAD { "head" } else { "trunk" }, s.arm);
        true
    }

    /// A weapon against a corpse, this frame: the push, and on a new blow the mark it leaves and what the hand gets
    /// back (`body_blow`).
    #[allow(clippy::too_many_arguments)]
    fn blow_on_corpse(&mut self, player: &Handle, s: &Swing, eid: u64, npc: &Handle, met: &Touch, cut: bool, breaks: bool, blood_on: bool, now: f64) {
        let (at, speed) = (met.at, len3(s.vel));
        let stains = blood_on && s.arm.followed();
        let Some(blow) = super::impact::corpse_blow(eid, s.side, now, s.vel, speed) else {
            // `init.lua` stainCorpse: a blade only laid on the body.
            if stains && speed < super::impact::MIN_HIT_SPEED && self.tb[s.side].blood < TOUCH_STAIN && vfx::is_flesh_npc(npc) {
                self.raise_blood(s.side, TOUCH_STAIN);
            }
            return;
        };
        crate::mechanics::hand_collision::wake_corpse(eid);
        let _ = super::impact::hit_corpse(npc, at, s.vel, blow.impulse(|v| s.arm.push(v, s.both_hands)));
        if cut || (s.arm.edged() && !is_across(s.vel, s.blade)) {
            return;
        }
        // (a blow breaks by its fastest, not by its first contact)
        let flesh = vfx::is_flesh_npc(npc);
        let broke = breaks && flesh && self.break_corpse(player, s, eid, npc, met, speed, now);
        if !blow.fresh() {
            return;
        }
        let feel = s.arm.feel(speed);
        play_haptic(s.hands(), feel.shake.0, feel.shake.1);
        let mut scars = 0;
        if flesh {
            let push = s.arm.push(speed, s.both_hands);
            if s.arm == Arm::Saw {
                play_sound(player, "w_melee_gore_blood_squish");
            } else if s.arm.edged() {
                if stains {
                    self.add_flesh_blood(s.side, feel.stain);
                }
                cut_flesh(player, s.side, at, s.vel);
            } else {
                play_sound(player, "w_melee_blunt_hit_flesh_heavy");
            }
            if super::CFG.blood_enabled.load(Ordering::Relaxed) {
                if let Some((path, runs)) = s.arm.spray(push) {
                    spawn_fx_for(path, at, norm3(v3_mul(s.vel, -1.0)), runs);
                }
                if !(broke && met.head()) {
                    let limb = !met.trunk();
                    scars = crate::mechanics::blade::scar_the_dead(npc, met.skin, at, sub3(s.blade.1, s.blade.0), s.vel, s.arm.scar(speed, limb), limb);
                }
            }
        } else if s.arm.edged() {
            vfx::emit_mechanical_spark(Some(player), at, v3_mul(s.vel, -1.0), speed >= 2.5);
        } else {
            play_sound(player, "w_melee_blunt_impact_metal");
        }
        if feel.brake > 0.0 {
            use cvr_rig::vrik::blade_pose::{configure_constraint, ConstraintMode};
            configure_constraint(s.side as i32, ConstraintMode::ImpactDrag, None, norm3(s.vel), feel.brake);
        }
        cvr_host::log!("[bp] a corpse struck: {:?}, hand {}, {speed:.1} m/s, flesh {flesh}, on {}, marks {scars}\n", s.arm, s.side, met.skin[0]);
    }

    /// The corpses in reach the weapon meets on its way: each feels the blow once, and a slash that `may_cut` takes
    /// off the limb it goes through. True when one was cut.
    fn strike_corpses(&mut self, player: &Handle, s: &Swing, may_cut: bool, breaks: bool, blood_on: bool, now: f64) -> bool {
        let Swing { side, blade, old, vel: swing, .. } = *s;
        let longest = longest_step(s.dt);
        self.corpses.retain(|c| now - c.2 < CORPSE_MEMORY && !c.1.lock().is_null());
        self.corpse_severed.forget_gone(|_, body| !body.lock().is_null());
        let severed = &self.corpse_severed;
        let met: Vec<(u64, Handle, Skeleton, u32, Touch)> = self
            .corpses
            .iter()
            .filter_map(|(eid, body, _)| {
                let npc = body.lock();
                let skel = corpse_skeleton(&npc, blade)?;
                let gone = severed.mask(*eid);
                let touch = touch_body(&skel, old, blade, gone, longest, s.arm.girth())?;
                Some((*eid, npc, skel, gone, touch))
            })
            .collect();
        let slash = may_cut && is_slash(swing, blade);
        let mut cut_one = false;
        for (eid, npc, skel, gone, mut touch) in met {
            if len3(swing) >= super::impact::MIN_HIT_SPEED && wall_between(blade.0, touch.at) {
                continue;
            }
            // The game's own blow on this person, not over yet: it may be the one that killed.
            if !s.arm.followed() && crate::mechanics::melee::has_recent_attack_for(eid, now, 0.30) {
                super::impact::note_overlap(eid, side, now);
                continue;
            }
            let mut cut_here = false;
            // The blow that killed this person is not a cut of the corpse too.
            if slash && !cut_one && !super::impact::spent(eid, side, now) {
                let cut = limb_within(&skel, old, blade, gone, longest).filter(|c| !wall_between(blade.0, c.at));
                if let Some(cut) = cut.filter(|c| self.sever(player, side, eid, &npc, c, swing, now)) {
                    touch.at = cut.at;
                    (cut_here, cut_one) = (true, true);
                }
            }
            self.blow_on_corpse(player, s, eid, &npc, &touch, cut_here, breaks, blood_on, now);
        }
        cut_one
    }

    /// Ask the game to take this limb off the corpse.
    #[allow(clippy::too_many_arguments)]
    fn sever(&mut self, player: &Handle, side: usize, eid: u64, npc: &Handle, cut: &LimbCut, swing: [f32; 3], now: f64) -> bool {
        let dcomp = rt::obj(npc, "GetDismembermentComponent", &[]);
        if dcomp.is_null() {
            return false;
        }
        let baseline = dismembered_count(&dcomp);
        self.corpse_severed.cut(eid, WeakHandle::from_handle(npc), cut.part);
        self.recent_severs.retain(|_, &mut t| now - t < 14.0);
        self.recent_severs.insert(eid, now);

        let part_enum = r::ev("gameDismBodyPart", cut.name);
        let wound = r::ev("gameDismWoundType", corpse_cut::wound(0).unwrap_or("CLEAN"));
        let hp4 = [cut.at[0], cut.at[1], cut.at[2], 1.0f32];
        super::combat_guards::allow_cut(eid);
        rt::static_call(
            "DismembermentComponent",
            "RequestDismemberment",
            &[A::H(npc), A::N(part_enum), A::N(wound), A::P(hp4.as_ptr().cast()), A::B(super::corpse_cut::critical(cut.part))],
        );
        cut_flesh(player, side, cut.at, swing);
        self.corpse_dismember_count += 1;
        self.corpse_retries.push(CorpseDismRetry {
            npc: WeakHandle::from_handle(npc),
            eid,
            part: cut.part,
            name: cut.name,
            part_enum,
            hit_pos: cut.at,
            baseline,
            tries: 1,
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
            // (a body the game has just taken away has no limb count left to read)
            if npc.is_null() || !r::b(&npc, "IsAttached", &[]) || !r::b(&npc, "IsDead", &[]) {
                self.corpse_retries.swap_remove(i);
                continue;
            }
            let dcomp = rt::obj(&npc, "GetDismembermentComponent", &[]);
            if dcomp.is_null() || dismembered_count(&dcomp) > self.corpse_retries[i].baseline {
                let done = self.corpse_retries.swap_remove(i);
                cvr_host::log!("[bp] a corpse's {} cut, asked {} time(s)\n", done.name, done.tries);
                continue;
            }
            let hp = self.corpse_retries[i].hit_pos;
            let hp4 = [hp[0], hp[1], hp[2], 1.0f32];
            if let Some(wound) = corpse_cut::wound(self.corpse_retries[i].tries) {
                self.corpse_retries[i].tries += 1;
                self.corpse_retries[i].due_at = now + 0.06;
                let wound = r::ev("gameDismWoundType", wound);
                rt::static_call(
                    "DismembermentComponent",
                    "RequestDismemberment",
                    &[
                        A::H(&npc),
                        A::N(self.corpse_retries[i].part_enum),
                        A::N(wound),
                        A::P(hp4.as_ptr().cast()),
                        A::B(super::corpse_cut::critical(self.corpse_retries[i].part)),
                    ],
                );
                i += 1;
            } else {
                let given_up = self.corpse_retries.swap_remove(i);
                cvr_host::log!("[bp] a corpse's {} not cut: the game refused {} times\n", given_up.name, given_up.tries);
                self.corpse_severed.refused(given_up.eid, given_up.part);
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

/// Exact `katana.lua:559` katana/knife blood stain tier (`0..=3`: `>=0.04 / >=0.22 / >=0.62`).
#[inline]
pub fn katana_blood_tier(blood: f32) -> u8 {
    if blood >= 0.62 {
        3
    } else if blood >= 0.22 {
        2
    } else if blood >= 0.04 {
        1
    } else {
        0
    }
}

/// Exact `katana.lua:560` katana heat stage (`heat >= 0.025 -> clamp(ceil(heat * 8), 1, 8)`).
#[inline]
pub fn katana_heat_stage(heat: f32) -> i32 {
    if heat >= 0.025 {
        (heat * 8.0).ceil().clamp(1.0, 8.0) as i32
    } else {
        0
    }
}

/// 1:1 `katana.lua:559-562` + `tests/mantis_blade_wipe.lua:168-174` per-face blood & heat chunkMask.
#[inline]
pub fn blade_finish_chunk_mask(blood: f32, heat_stage: i32, faces: u8, is_knife: bool) -> u64 {
    let blood_tier = katana_blood_tier(blood);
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

fn clear_falling_drop(drop: FallingDrop) {
    crate::mechanics::lobby_spawn::delete(drop.mesh_id);
    if let Some(fx) = drop.fx {
        if !fx.is_null() {
            rt::call(&fx, "Kill", &[]);
        }
    }
}

fn clear_blood_trail(trail: BloodTrail) {
    for pt in trail.particles {
        crate::mechanics::lobby_spawn::delete(Some(pt.mesh_id));
    }
    if let Some(fx) = trail.fx {
        if !fx.is_null() {
            rt::call(&fx, "Kill", &[]);
        }
    }
}

fn stop_heat_smoke(tb: &mut HandThermalBlood) {
    if let Some(fx) = tb.smoke_fx.take() {
        if !fx.is_null() {
            rt::call(&fx, "BreakLoop", &[]);
        }
    }
    tb.smoke_age = 0.0;
}

fn update_heat_smoke(
    tb: &mut HandThermalBlood,
    pose: Option<([f32; 3], [f32; 4])>,
    res_path: &'static str,
    dt: f32,
) {
    if tb.smoke_path != res_path {
        stop_heat_smoke(tb);
        tb.smoke_path = res_path;
        tb.smoke_retry = 0.0;
    }
    let Some((pos, q)) = pose else {
        stop_heat_smoke(tb);
        return;
    };
    if let Some(ref fx) = tb.smoke_fx {
        tb.smoke_age += dt;
        if tb.smoke_age >= 0.20 && !r::b(fx, "IsValid", &[]) {
            tb.smoke_fx = None;
        }
    }
    if let Some(ref fx) = tb.smoke_fx {
        let xf = crate::mechanics::reload_core::world_bytes(
            [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
            [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
        );
        rt::call(fx, "UpdateTransform", &[A::P(xf.as_ptr().cast())]);
    } else {
        tb.smoke_retry = (tb.smoke_retry - dt).max(0.0);
        if tb.smoke_retry <= 0.0 {
            tb.smoke_retry = 0.25;
            if let Some(fx) = super::spawn_fx_quat(res_path, pos, q) {
                tb.smoke_fx = Some(fx);
                tb.smoke_age = 0.0;
            }
        }
    }
}

fn restore_heat_light(tb: &mut HandThermalBlood) {
    let light = tb.glow_light.lock();
    if !light.is_null() {
        rt::call(&light, "SetIntensity", &[A::N(f64::from(tb.glow_base))]);
    }
    tb.glow_light = WeakHandle::null();
    tb.glow_owner = 0;
    tb.glow_last = None;
}

fn update_heat_light(
    tb: &mut HandThermalBlood,
    player: &Handle,
    weapon: &Handle,
    side: usize,
    heat: f32,
    dt: f32,
) {
    let owner_eid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(weapon) };
    if !tb.glow_light.lock().is_null() && (owner_eid == 0 || owner_eid != tb.glow_owner || heat <= 0.001) {
        restore_heat_light(tb);
    }
    if owner_eid == 0 || heat <= 0.001 {
        return;
    }
    let mut light = tb.glow_light.lock();
    if light.is_null() {
        tb.glow_retry = (tb.glow_retry - dt).max(0.0);
        if tb.glow_retry > 0.0 {
            return;
        }
        tb.glow_retry = 0.15;
        let want_name = CName::hashed(if side == 0 { "Light1L_Heat_Blade" } else { "Light1R_Heat_Blade" }).0;
        let mut found = Handle::null();
        for owner in [weapon, player] {
            if owner.is_null() {
                continue;
            }
            for &[inst, _] in unsafe { crate::anim_lookup::components(owner.instance as usize) } {
                if inst == 0 {
                    continue;
                }
                let h = unsafe { Handle::from_instance(inst as *mut _) };
                if h.is_null() || !r::is_a(&h, "entLightComponent") || !r::b(&h, "IsEnabled", &[]) {
                    continue;
                }
                let nh = rt::field(&h, "name").map(|f| unsafe { *(f.ptr as *const u64) }).unwrap_or(0);
                if nh == want_name {
                    found = h;
                    break;
                }
            }
            if !found.is_null() {
                break;
            }
        }
        if found.is_null() {
            return;
        }
        let base = rt::field(&found, "intensity")
            .and_then(|v| v.num())
            .unwrap_or(0.0) as f32;
        tb.glow_light = WeakHandle::from_handle(&found);
        tb.glow_owner = owner_eid;
        tb.glow_base = base;
        light = found;
    }
    let glow = tb.glow_base + MAX_GLOW * heat.powf(1.55);
    if tb.glow_last.is_none_or(|g| (glow - g).abs() >= 0.0006) {
        rt::call(&light, "SetIntensity", &[A::N(f64::from(glow))]);
        tb.glow_last = Some(glow);
    }
}

fn stop_friction_effect(tb: &mut HandThermalBlood, side: usize) {
    if let Some(board) = tb.friction_board.take() {
        if !board.is_null() {
            rt::call(&board, "SetValue", &[A::Name(CName::hashed("heatValue").0), A::N(0.0)]);
        }
        let owner = tb.friction_owner.lock();
        if !owner.is_null() {
            let ev = crate::mechanics::lobby_ink::new("entKillEffectEvent");
            if !ev.is_null() {
                let name = if side == 0 { "pco_friction_left" } else { "pco_friction_right" };
                if let Some(f) = rt::field(&ev, "effectName") {
                    unsafe { *(f.ptr as *mut u64) = CName::hashed(name).0 };
                }
                rt::call(&owner, "QueueEvent", &[A::H(&ev)]);
            }
        }
    }
    tb.friction_owner = WeakHandle::null();
    tb.friction_heat = 0.0;
    tb.friction_start = None;
}

/// Exact `katana.lua:449-463`: pick knife blood overlay profile from component names or blade length.
fn select_knife_overlay_asset(weapon: &Handle, blade: &BladeGeom) -> &'static str {
    for &[inst, _] in unsafe { crate::anim_lookup::components(weapon.instance as usize) } {
        if inst == 0 {
            continue;
        }
        let h = unsafe { Handle::from_instance(inst as *mut _) };
        if h.is_null() {
            continue;
        }
        let name = rt::field(&h, "name")
            .map(|f| CName(unsafe { *(f.ptr as *const u64) }).text().to_ascii_lowercase())
            .unwrap_or_default();
        if name.contains("tanto") {
            return "pco_vr\\katana\\knife_tanto.ent";
        }
        if name.contains("chef") || name.contains("butcher") {
            return "pco_vr\\katana\\knife_chef.ent";
        }
        if name.contains("toxin") || name.contains("combat__grip1_02") || name.contains("punk") {
            return "pco_vr\\katana\\knife_toxin.ent";
        }
        if name.contains("knife__basic") || name.contains("knife__tw3") {
            return "pco_vr\\katana\\knife_short.ent";
        }
    }
    let tip_len = len3(sub3(blade.tip, blade.base)) + 0.03;
    if tip_len > 0.226 {
        "pco_vr\\katana\\knife_chef.ent"
    } else if tip_len < 0.193 {
        "pco_vr\\katana\\knife_short.ent"
    } else {
        "pco_vr\\katana\\knife_combat.ent"
    }
}

/// 1:1 `hybrid_combat.reds:13-35` (`PCOMantisFrictionEffect`) + `blade_heat.lua:225-252` owner check & resume delay.
fn update_friction_effect(tb: &mut HandThermalBlood, entity: &Handle, side: usize, emission: f32, now: f64) {
    if entity.is_null() || emission <= 0.0 {
        stop_friction_effect(tb, side);
        return;
    }
    if tb.friction_board.is_some() {
        let cur_owner = tb.friction_owner.lock();
        if cur_owner.is_null() || cur_owner.instance != entity.instance {
            stop_friction_effect(tb, side);
        }
    }
    let start = *tb.friction_start.get_or_insert(now);
    let limit = (0.02 + ((now - start) / MATERIAL_RESUME_TIME) as f32).clamp(0.02, 1.0);
    let target = emission.min(limit);
    if let Some(ref board) = tb.friction_board {
        if (target - tb.friction_heat).abs() >= 0.0005 {
            rt::call(board, "SetValue", &[A::Name(CName::hashed("heatValue").0), A::N(f64::from(target))]);
            tb.friction_heat = target;
        }
        return;
    }
    if now < tb.friction_ready_at {
        return;
    }
    let board = crate::mechanics::lobby_ink::new("worldEffectBlackboard");
    let ev = crate::mechanics::lobby_ink::new("entSpawnEffectEvent");
    if board.is_null() || ev.is_null() {
        return;
    }
    rt::call(&board, "SetValue", &[A::Name(CName::hashed("heatValue").0), A::N(f64::from(target))]);
    let name = if side == 0 { "pco_friction_left" } else { "pco_friction_right" };
    if let Some(f) = rt::field(&ev, "effectName") {
        unsafe { *(f.ptr as *mut u64) = CName::hashed(name).0 };
    }
    super::set_obj_handle(&ev, "blackboard", &board);
    rt::call(entity, "QueueEvent", &[A::H(&ev)]);
    tb.friction_board = Some(board);
    tb.friction_owner = WeakHandle::from_handle(entity);
    tb.friction_heat = target;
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

/// Exact `blade_blood.lua:88-130`: orthonormal quaternion aligning local +Z to outgoing surface `normal`
/// with optional roll `roll_rad` around `normal`.
fn surface_quat(normal: [f32; 3], roll_rad: f32) -> [f32; 4] {
    let n = norm3(normal);
    let (zx, zy, zz) = (n[0], n[1], n[2]);
    let (ux, uy, uz) = if zz.abs() > 0.995 { (0.0f32, 1.0, 0.0) } else { (0.0, 0.0, 1.0) };
    let (mut xx, mut xy, mut xz) = (uy * zz - uz * zy, uz * zx - ux * zz, ux * zy - uy * zx);
    let xl = (xx * xx + xy * xy + xz * xz).sqrt();
    if xl < 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    xx /= xl; xy /= xl; xz /= xl;
    let (mut yx, mut yy, mut yz) = (zy * xz - zz * xy, zz * xx - zx * xz, zx * xy - zy * xx);
    if roll_rad != 0.0 {
        let (cs, sn) = (roll_rad.cos(), roll_rad.sin());
        let (nxx, nxy, nxz) = (xx * cs + yx * sn, xy * cs + yy * sn, xz * cs + yz * sn);
        let (nyx, nyy, nyz) = (yx * cs - xx * sn, yy * cs - xy * sn, yz * cs - xz * sn);
        xx = nxx; xy = nxy; xz = nxz;
        yx = nyx; yy = nyy; yz = nyz;
    }
    let (m00, m01, m02) = (xx, yx, zx);
    let (m10, m11, m12) = (xy, yy, zy);
    let (m20, m21, m22) = (xz, yz, zz);
    let tr = m00 + m11 + m22;
    if tr > 0.0 {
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
    }
}

fn spawn_fx_surface(path: &str, pos: [f32; 3], normal: [f32; 3], roll_rad: f32) -> Option<Handle> {
    let q = surface_quat(normal, roll_rad);
    super::spawn_fx_quat(path, pos, q)
}

/// Blood where a blade goes through flesh (`impale.lua:314`), and its sound.
fn cut_flesh(player: &Handle, side: usize, at: [f32; 3], swing: [f32; 3]) {
    let spray = if super::depot_has("pco_vr\\mantis\\pco_mantis_blood_flick.effect") {
        "pco_vr\\mantis\\pco_mantis_blood_flick.effect"
    } else {
        "base\\fx\\characters\\_damage\\impacts\\flesh\\imp_flesh_blades_01.effect"
    };
    let _ = spawn_fx_simple(spray, at, norm3(v3_mul(swing, -1.0)));
    play_sound(player, if side == 0 { "w_cyb_finisher_mantis01_hit_L" } else { "w_cyb_finisher_mantis01_hit_R" });
}

/// A corpse's bones, while the game still has it and it is in the blade's reach.
fn corpse_skeleton(npc: &Handle, blade: Pose) -> Option<Skeleton> {
    if npc.is_null() || !r::b(npc, "IsAttached", &[]) || !r::b(npc, "IsDead", &[]) {
        return None;
    }
    let slots = bone_slots(npc);
    if slots.is_null() || bone_at(&slots, "Hips").is_some_and(|hips| closest_segments(blade.0, blade.1, hips, hips).0 > CORPSE_REACH) {
        return None;
    }
    Some(corpse_cut::BONES.map(|name| bone_at(&slots, name)))
}

/// The component that knows where the bones are. A corpse may only have it under its name.
pub fn bone_slots(npc: &Handle) -> Handle {
    let slots = rt::obj(npc, "GetSlotComponent", &[]);
    if slots.is_null() { rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed("Slots").0)]) } else { slots }
}
fn bone_at(slots: &Handle, name: &str) -> Option<[f32; 3]> {
    crate::blade_natives::slot_frame(slots.instance, CName::hashed(name).0).map(|f| f.position())
}

/// The bones of someone, alive or dead, and the component they come from.
pub fn bones(npc: &Handle) -> Option<(Handle, Skeleton)> {
    let slots = bone_slots(npc);
    if slots.is_null() {
        return None;
    }
    let body = corpse_cut::BONES.map(|name| bone_at(&slots, name));
    Some((slots, body))
}

/// A wall or the ground stands between these two points.
pub fn wall_between(from: [f32; 3], to: [f32; 3]) -> bool {
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    !sq.is_null()
        && ["Static", "Terrain"].iter().any(|group| {
            let mut tr = TraceHit::default();
            raycast_group(&sq, from, to, group, true, false, &mut tr) && !tr.is_flesh
        })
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
    // 1:1 `hybrid_combat.reds:38-41`: `AIScriptUtils.GetWaterLevel(gi, Vector3(tip), out surface)`.
    let gi = rt::game();
    let v3 = [pt[0], pt[1], pt[2]];
    if let Some((ret, outs)) = rt::static_call_outs(
        "AIScriptUtils",
        "GetWaterLevel",
        &[A::P((&gi as *const crate::script_call::GameInstance).cast()), A::P(v3.as_ptr().cast())],
        1,
    ) {
        if ret.as_ref().is_some_and(|o| Val::of(o).bool()) {
            if let Some(surf_o) = outs.first() {
                let surface = unsafe { *(surf_o.as_ptr() as *const f32) };
                if surface.is_finite() {
                    return pt[2] < surface - 0.015;
                }
            }
        }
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
        assert_eq!(katana_blood_tier(0.03), 0);
        assert_eq!(katana_blood_tier(0.04), 1);
        assert_eq!(katana_blood_tier(0.22), 2);
        assert_eq!(katana_blood_tier(0.62), 3);
        assert_eq!(katana_heat_stage(0.02), 0);
        assert_eq!(katana_heat_stage(0.025), 1);
        assert_eq!(katana_heat_stage(0.13), 2);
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
