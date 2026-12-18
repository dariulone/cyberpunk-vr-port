//! Blade Protocol 1.5.1 Physical & Visual Effects:
//! - Unified World Surface Scratching (256-entry FIFO decal pool across 9 vanilla material families,
//!   sparks on metal/concrete, audio, haptics, destructibles/glass/cameras, vehicle tire popping).
//! - Blade-to-Blade Clash (L/R Mantis or Katana + Hybrid proximity & relative velocity -> sparks, clang, heat, haptics).
//! - Progressive Blade Friction Heat (30 stages Mantis/Hybrid, 8 stages Katana, water quenching,
//!   blood evaporation, Errata/Thermal exclusion, holster real-time cooling, thermal bonus damage + Burning ignition).
//! - Arterial Blade Blood, passive dripping + ground blood decals, Samurai Chiburi flick-cleaning, holster persistence.
//! - Post-mortem Corpse Dismemberment (slashes >= 2.0 m/s on dead NPCs with native retry queue).

use super::{
    closest_segments, cross3, dot3, len3, norm3, play_haptic, play_sound, raycast_preset,
    spawn_fx_oriented, spawn_fx_simple, sub3, v3_add, v3_mul, BladeGeom, Config, SurfaceFamily,
    TraceHit, WorldContact,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

const MAX_SCRATCH_MARKS: usize = 256;
const MAX_BLOOD_DECALS: usize = 36;
const BLOOD_DECAL_TTL: f32 = 28.0;
const MARK_SPACING: f32 = 0.032;
const SCRAPE_MIN_SPEED: f32 = 0.20;
const STRIKE_SPEED: f32 = 1.05;
const STRIKE_COOLDOWN: f64 = 0.22;
const SPARK_COOLDOWN: f64 = 0.24;
const SOUND_COOLDOWN: f64 = 0.24;
const HAPTIC_COOLDOWN: f64 = 0.11;

const COOL_DURATION: f32 = 66.0;
const WATER_COOL_RATE: f32 = 4.0;
const HEAT_BURN_MIN: f32 = 0.32;
const BLOOD_DRY_RATE: f32 = 0.012;
const DRIP_MIN_LEVEL: f32 = 0.08;
const DRIP_COST: f32 = 0.018;
const DRIP_MAX_SPEED: f32 = 1.85;

const CHIBURI_MIN_LEVEL: f32 = 0.12;
const CHIBURI_ARM_SPEED: f32 = 2.4;
const CHIBURI_PEAK_SPEED: f32 = 4.4;
const CHIBURI_MAX_SPEED: f32 = 11.5;
const CHIBURI_MIN_TRAVEL: f32 = 0.21;
const CHIBURI_STOP_RATIO: f32 = 0.38;
const CHIBURI_COOLDOWN: f64 = 0.55;
const CHIBURI_CLEAN: f32 = 0.96;

const CLASH_DIST: f32 = 0.085;
const CLASH_SPEED: f32 = 1.15;
const CLASH_COOLDOWN: f64 = 0.22;

const CORPSE_SLASH_SPEED: f32 = 2.0;
const CORPSE_COOLDOWN: f64 = 0.24;

/// Active `world_only` destructible attack filters (`attack_ptr -> (target_eid, created_at)`).
static WORLD_ATTACKS: Mutex<Option<HashMap<usize, (u64, f64)>>> = Mutex::new(None);

/// Lock-free / mutex strike heat snapshot read by `DamageSystem.DealDamages` hook.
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

/// Vanilla memory-resident scratch decals verified in CP2077 2.50/2.51 (`world_surface.lua`).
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

/// Minimum scrape speed for sparks on spark-capable materials.
#[inline]
pub fn spark_min_speed(fam: SurfaceFamily) -> Option<f32> {
    match fam {
        SurfaceFamily::MetalCar => Some(1.05),
        SurfaceFamily::Metal => Some(1.00),
        SurfaceFamily::Concrete => Some(1.45),
        _ => None,
    }
}

/// Pure-math friction thermal bonus damage (`min(total * 10%, 12.0)` scaled by `heat` above `0.32`).
#[inline]
pub fn thermal_bonus_damage(total_health_damage: f32, heat: f32) -> f32 {
    if heat <= HEAT_BURN_MIN || total_health_damage <= 0.0 {
        return 0.0;
    }
    let scale = ((heat - HEAT_BURN_MIN) / (1.0 - HEAT_BURN_MIN)).clamp(0.0, 1.0);
    (total_health_damage * 0.10).min(12.0) * scale
}

/// Pure-math Burning ignition probability (8% at `0.38` heat up to 35% at `1.0` white-hot).
#[inline]
pub fn thermal_ignite_chance(heat: f32) -> f32 {
    if heat < 0.38 {
        0.0
    } else {
        0.08 + ((heat - 0.38) / 0.62).clamp(0.0, 1.0) * 0.27
    }
}

/// Applied inside `DamageSystem.DealDamages` (Before) — strictly BEFORE `melee.rs` execution HP clamp,
/// and strictly skipped on active VR finisher execution targets!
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
    for flag in ["DealNoDamage", "DamageNullified", "WasDodged", "WasEvaded", "FriendlyFireIgnored"] {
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
        let mut best_heat = 0.0f32;
        for s in sh.iter() {
            if !s.active || (now - s.sampled_at) > 0.25 || s.heat <= HEAT_BURN_MIN {
                continue;
            }
            let (d, _, _) = closest_segments(hit_pos, hit_pos, s.base, s.tip);
            if d <= 0.65 && s.heat > best_heat {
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

#[derive(Default)]
struct ChiburiTrack {
    armed: bool,
    start_pos: [f32; 3],
    peak_speed: f32,
    peak_dir: [f32; 3],
    started_at: f64,
}

#[derive(Default)]
struct HandSurfaceState {
    last_mark_pos: Option<[f32; 3]>,
    strike_at: f64,
    spark_at: f64,
    sound_at: f64,
    haptic_at: f64,
    corpse_at: f64,
}

#[derive(Default)]
struct HandThermalBlood {
    pub heat: f32,
    pub blood: f32,
    water_poll_at: f64,
    drip_at: f64,
    chiburi: ChiburiTrack,
    chiburi_at: f64,
    last_stage_applied: i32,
    last_blood_applied: bool,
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
    holster_store: HashMap<u64, (f32, f32, f64)>, // tdbid -> (heat, blood, saved_at)
    active_weapon_tdbid: u64,
    clash_at: f64,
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
            tb: [HandThermalBlood::default(), HandThermalBlood::default()],
            scratch_marks: VecDeque::with_capacity(MAX_SCRATCH_MARKS + 4),
            blood_decals: VecDeque::with_capacity(MAX_BLOOD_DECALS + 4),
            holster_store: HashMap::new(),
            active_weapon_tdbid: 0,
            clash_at: -10.0,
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
            self.tb[side].blood = val.clamp(0.0, 1.0);
        }
    }

    pub fn add_flesh_blood(&mut self, side: usize, amount: f32) {
        if side < 2 {
            self.tb[side].blood = (self.tb[side].blood + amount).clamp(0.0, 1.0);
        }
    }

    pub fn raise_blood(&mut self, side: usize, min_val: f32) -> f32 {
        if side < 2 {
            self.tb[side].blood = self.tb[side].blood.max(min_val.clamp(0.0, 1.0));
            return self.tb[side].blood;
        }
        0.0
    }

    pub fn force_chiburi(&mut self, player: &Handle, blade: &BladeGeom, side: usize, now: f64) {
        self.tb[side].blood = self.tb[side].blood.max(0.65);
        self.execute_chiburi(player, blade, side, blade.edge, now);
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
        self.surface[side].last_mark_pos = Some(contact.pos);
        self.surface[side].spark_at = now;
        self.surface[side].sound_at = now;
    }

    /// Save/restore heat & blood across weapon holstering with real-time cooling decay.
    pub fn sync_weapon_persistence(&mut self, weapon: &Handle, now: f64) {
        let cur_tdb = if weapon.is_null() {
            0
        } else {
            r::id16(weapon, "GetItemID", &[]).tdbid()
        };
        if cur_tdb == self.active_weapon_tdbid {
            return;
        }
        // Save outgoing weapon's primary-hand heat & blood.
        if self.active_weapon_tdbid != 0 {
            let h = self.tb[0].heat.max(self.tb[1].heat);
            let b = self.tb[0].blood.max(self.tb[1].blood);
            if h > 0.005 || b > 0.005 {
                self.holster_store.insert(self.active_weapon_tdbid, (h, b, now));
            }
        }
        self.active_weapon_tdbid = cur_tdb;
        // Restore incoming weapon's decayed heat & blood.
        if let Some(&(saved_h, saved_b, saved_at)) = self.holster_store.get(&cur_tdb) {
            let elapsed = (now - saved_at).max(0.0) as f32;
            let cooled = (saved_h - elapsed / COOL_DURATION).max(0.0);
            let dried = (saved_b - elapsed * BLOOD_DRY_RATE * 0.35).max(0.0);
            self.tb[1].heat = cooled;
            self.tb[1].blood = dried;
        }
    }

    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        weapon: &Handle,
        blades: &[Option<BladeGeom>; 2],
        contacts: &[Option<WorldContact>; 2],
        slide_heat: [f32; 2],
        parry_heat: [f32; 2],
        dt: f32,
        now: f64,
    ) {
        self.sync_weapon_persistence(weapon, now);

        // Age timed blood decals & run pending corpse dismemberment retries.
        self.tick_blood_decal_ttl(dt);
        self.tick_corpse_retries(now);

        let scratch_on = cfg.surface_scratch_enabled.load(Ordering::Relaxed);
        let heat_on = cfg.heat_enabled.load(Ordering::Relaxed);
        let blood_on = cfg.blood_enabled.load(Ordering::Relaxed);
        let corpse_on = cfg.corpse_dismember_enabled.load(Ordering::Relaxed);

        // 1. Blade-to-Blade Clash (left vs right open blades).
        if let (Some(bl), Some(br)) = (blades[0], blades[1]) {
            let (dist, c1, c2) = closest_segments(bl.base, bl.tip, br.base, br.tip);
            let rel_speed = len3(sub3(bl.vel, br.vel));
            if dist <= CLASH_DIST && rel_speed >= CLASH_SPEED && (now - self.clash_at) >= CLASH_COOLDOWN {
                self.clash_at = now;
                self.clash_count += 1;
                let mid = v3_mul(v3_add(c1, c2), 0.5);
                let dir = norm3(v3_add(bl.normal, br.normal));
                spawn_fx_simple(
                    "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect",
                    mid,
                    dir,
                );
                play_sound(player, "w_cyb_mantis_ring");
                play_sound(player, "w_melee_katana_bending_sparks");
                play_haptic(3, (0.45 + rel_speed * 0.12).min(0.95), 32.0);
                if heat_on {
                    if !bl.heat_exempt {
                        self.tb[0].heat = (self.tb[0].heat + 0.08).min(1.0);
                    }
                    if !br.heat_exempt {
                        self.tb[1].heat = (self.tb[1].heat + 0.08).min(1.0);
                    }
                }
            }
        }

        // 2. Per-hand world surface scratching, destructibles, tire popping, corpse dismemberment, heat, and blood!
        for side in 0..2 {
            let mut heat_add = slide_heat[side] + parry_heat[side];

            if let Some(blade) = blades[side] {
                if let Some(contact) = contacts[side].as_ref() {
                    if contact.is_flesh {
                        // Corpse dismemberment on dead NPCs when slashing >= 2.0 m/s!
                        if corpse_on && blade.speed >= CORPSE_SLASH_SPEED && (now - self.surface[side].corpse_at) >= CORPSE_COOLDOWN {
                            if self.try_corpse_dismember(contact, now) {
                                self.surface[side].corpse_at = now;
                                if blood_on {
                                    self.tb[side].blood = (self.tb[side].blood + 0.35).min(1.0);
                                }
                                play_haptic(if side == 0 { 1 } else { 2 }, 0.78, 34.0);
                            }
                        }
                    } else if scratch_on {
                        heat_add += self.tick_world_surface(player, weapon, side, &blade, contact, now);
                    }
                } else {
                    self.surface[side].last_mark_pos = None;
                }

                // Heat accumulation, cooling, water quenching & blood evaporation.
                if heat_on && !blade.heat_exempt {
                    self.tick_hand_heat(player, side, &blade, heat_add, dt, now);
                } else {
                    self.tb[side].heat = 0.0;
                }

                // Arterial blood drying, passive dripping & Samurai Chiburi flick-cleaning.
                if blood_on {
                    self.tick_hand_blood(player, side, &blade, dt, now);
                } else {
                    self.tb[side].blood = 0.0;
                }

                // Sync visual appearance / katana chunkMask overlays if mounted archives exist.
                self.sync_visual_overlays(player, weapon, side, &blade);
            } else {
                // Blade stowed: passively cool and slowly dry.
                self.tb[side].heat = (self.tb[side].heat - dt / COOL_DURATION).max(0.0);
                self.tb[side].blood = (self.tb[side].blood - dt * BLOOD_DRY_RATE * 0.5).max(0.0);
                self.tb[side].chiburi.armed = false;
                self.surface[side].last_mark_pos = None;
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

    fn tick_world_surface(
        &mut self,
        player: &Handle,
        weapon: &Handle,
        side: usize,
        blade: &BladeGeom,
        contact: &WorldContact,
        now: f64,
    ) -> f32 {
        let mut heat_gain = 0.0f32;
        let into = -dot3(blade.vel, contact.normal);
        let tangent_v = sub3(blade.vel, v3_mul(contact.normal, -into));
        let tang_speed = len3(tangent_v);

        // 1. Destructibles, glass, cameras, turrets & vehicle tire popping on deliberate strikes.
        if blade.speed >= STRIKE_SPEED && into >= 0.35 && (now - self.surface[side].strike_at) >= STRIKE_COOLDOWN {
            let outcome = self.try_world_strike(player, weapon, blade, contact, blade.speed >= 3.2, now);
            if outcome > 0 {
                self.surface[side].strike_at = now;
                if outcome == 3 {
                    self.tire_pop_count += 1;
                    play_sound(player, "v_car_tire_pop");
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.80, 38.0);
                } else {
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.65, 28.0);
                }
            }
        }

        // 2. Continuous surface scratching decal trail (256 FIFO pool).
        if tang_speed >= SCRAPE_MIN_SPEED {
            let spaced = match self.surface[side].last_mark_pos {
                Some(prev) => len3(sub3(contact.pos, prev)) >= MARK_SPACING,
                None => true,
            };
            if spaced {
                let tang_dir = norm3(tangent_v);
                self.spawn_scratch_decal(contact.family, contact.pos, contact.normal, tang_dir);
                self.surface[side].last_mark_pos = Some(contact.pos);
            }

            if (now - self.surface[side].spark_at) >= SPARK_COOLDOWN {
                if self.spawn_spark_if_applicable(contact.family, contact.pos, contact.normal, norm3(tangent_v), tang_speed) {
                    self.surface[side].spark_at = now;
                }
            }
            if tang_speed >= 0.30 && (now - self.surface[side].sound_at) >= SOUND_COOLDOWN {
                self.surface[side].sound_at = now;
                play_sound(
                    player,
                    if tang_speed >= 1.6 { "w_cyb_mantis_scrape_fast" } else { "w_cyb_mantis_scrape_medium" },
                );
            }
            if tang_speed >= 0.30 && (now - self.surface[side].haptic_at) >= HAPTIC_COOLDOWN {
                self.surface[side].haptic_at = now;
                play_haptic(if side == 0 { 1 } else { 2 }, (0.20 + tang_speed * 0.14).min(0.65), 18.0);
            }
            if spark_min_speed(contact.family).is_some() && tang_speed >= 0.85 {
                heat_gain += (tang_speed * 0.045).min(0.18) * 0.016;
            }
        }
        heat_gain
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
            // Vehicle tire popping!
            if contact.family != SurfaceFamily::Glass && r::is_a(&ent, "WheeledObject") {
                if try_pop_vehicle_tire(&ent, contact.pos, contact.family == SurfaceFamily::Rubber) {
                    return 3;
                }
            }
            // Direct PhysicalDestructionComponent fracture (fast path for glass/props).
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

        // Targeted `world_only` Attack_GameEffect (breaks cameras, turrets, glass panes, crates cleanly).
        let rec_name = if strong {
            "MantisBladesAttacks.MantisBladesStrongAttack1"
        } else {
            "MantisBladesAttacks.MantisBladesComboAttack1"
        };
        let weapon_opt = (!weapon.is_null() && !blade.is_hybrid).then_some(weapon);
        let attack = super::create_game_effect_attack(rec_name, player, weapon_opt);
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
        let dir = norm3(sub3(blade.tip, blade.base));
        let sweep_start = v3_add(contact.pos, v3_mul(dir, -0.16));
        let sptr = shared.as_ptr().cast();
        super::ed_set_variant(sptr, &defs, "attack", &attack);
        super::ed_set_vec4(sptr, &defs, "box", [0.24, 0.24, 0.24, 0.0]);
        super::ed_set_f32(sptr, &defs, "duration", 0.06);
        super::ed_set_vec4(sptr, &defs, "position", [sweep_start[0], sweep_start[1], sweep_start[2], 1.0]);
        super::ed_set_quat_from_dir(sptr, &defs, "rotation", dir);
        super::ed_set_vec4(sptr, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
        super::ed_set_f32(sptr, &defs, "range", 0.45);
        super::ed_set_bool(sptr, &defs, "meleeCleave", false);
        if let Some(w) = weapon_opt {
            super::ed_set_fx_package(sptr, &defs, w);
        }
        super::ed_set_bool(sptr, &defs, "playerOwnedWeapon", true);
        if r::b(&attack, "StartAttack", &[]) {
            2
        } else {
            0
        }
    }

    fn tick_hand_heat(
        &mut self,
        player: &Handle,
        side: usize,
        blade: &BladeGeom,
        heat_add: f32,
        dt: f32,
        now: f64,
    ) {
        let tb = &mut self.tb[side];
        if heat_add > 0.0 {
            tb.heat = (tb.heat + heat_add).clamp(0.0, 1.0);
        } else if tb.heat > 0.0 {
            tb.heat = (tb.heat - dt / COOL_DURATION).max(0.0);
        }
        if tb.heat < 0.001 {
            tb.heat = 0.0;
            return;
        }
        // High heat evaporates blood off the blade!
        if tb.heat >= HEAT_BURN_MIN && tb.blood > 0.0 {
            tb.blood = (tb.blood - dt * 0.28 * tb.heat).max(0.0);
        }
        // Water quenching poll every 70 ms.
        if now >= tb.water_poll_at {
            tb.water_poll_at = now + 0.07;
            if is_point_underwater(blade.tip) {
                let prev = tb.heat;
                tb.heat = (tb.heat - WATER_COOL_RATE * 0.07).max(0.0);
                if prev >= 0.25 && (prev - tb.heat) > 0.05 {
                    self.quench_count += 1;
                    play_sound(player, "w_gun_warden_mag_in_steam");
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.48, 28.0);
                    if super::depot_has("pco_vr\\mantis\\pco_mantis_wall_smoke.effect") {
                        spawn_fx_simple("pco_vr\\mantis\\pco_mantis_wall_smoke.effect", blade.tip, [0.0, 0.0, 1.0]);
                    }
                }
            }
        }
    }

    fn tick_hand_blood(
        &mut self,
        player: &Handle,
        side: usize,
        blade: &BladeGeom,
        dt: f32,
        now: f64,
    ) {
        let mut do_chiburi: Option<[f32; 3]> = None;
        let mut do_drip = false;
        {
            let tb = &mut self.tb[side];
            if tb.blood <= 0.001 {
                tb.blood = 0.0;
                tb.chiburi.armed = false;
                return;
            }
            tb.blood = (tb.blood - dt * BLOOD_DRY_RATE).max(0.0);

            // Passive blood dripping when calm (`speed < 1.85 m/s`).
            if tb.blood >= DRIP_MIN_LEVEL && blade.speed <= DRIP_MAX_SPEED && now >= tb.drip_at {
                let interval = 1.20 - tb.blood * 0.75; // 0.45..1.20 s
                tb.drip_at = now + f64::from(interval.clamp(0.45, 1.20));
                tb.blood = (tb.blood - DRIP_COST).max(0.0);
                do_drip = true;
            }

            // Samurai Chiburi flick-cleaning detector!
            if tb.blood >= CHIBURI_MIN_LEVEL && (now - tb.chiburi_at) >= CHIBURI_COOLDOWN {
                let spd = blade.speed;
                if !tb.chiburi.armed {
                    if spd >= CHIBURI_ARM_SPEED && spd <= CHIBURI_MAX_SPEED {
                        tb.chiburi = ChiburiTrack {
                            armed: true,
                            start_pos: blade.tip,
                            peak_speed: spd,
                            peak_dir: norm3(blade.vel),
                            started_at: now,
                        };
                    }
                } else {
                    if spd > tb.chiburi.peak_speed && spd <= CHIBURI_MAX_SPEED {
                        tb.chiburi.peak_speed = spd;
                        tb.chiburi.peak_dir = norm3(blade.vel);
                    }
                    let elapsed = now - tb.chiburi.started_at;
                    let travel = len3(sub3(blade.tip, tb.chiburi.start_pos));
                    if elapsed > 0.28 || spd > CHIBURI_MAX_SPEED {
                        tb.chiburi.armed = false;
                    } else if elapsed >= 0.035
                        && tb.chiburi.peak_speed >= CHIBURI_PEAK_SPEED
                        && travel >= CHIBURI_MIN_TRAVEL
                        && spd <= tb.chiburi.peak_speed * CHIBURI_STOP_RATIO
                    {
                        do_chiburi = Some(tb.chiburi.peak_dir);
                        tb.chiburi.armed = false;
                    }
                }
            } else {
                tb.chiburi.armed = false;
            }
        }

        if do_drip {
            self.spawn_passive_blood_drop(blade.tip);
        }
        if let Some(dir) = do_chiburi {
            self.execute_chiburi(player, blade, side, dir, now);
        }
    }

    fn spawn_passive_blood_drop(&mut self, tip: [f32; 3]) {
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return;
        }
        let end = [tip[0], tip[1], tip[2] - 2.80];
        let mut tr = TraceHit::default();
        if raycast_preset(&sq, tip, end, "Bullet logic", false, &mut tr) && !tr.is_flesh {
            let path = if super::depot_has("pco_vr\\mantis\\pco_mantis_blood_dot.effect") {
                "pco_vr\\mantis\\pco_mantis_blood_dot.effect"
            } else {
                "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_ground.effect"
            };
            if let Some(fx) = spawn_fx_simple(path, v3_add(tr.pos, v3_mul(tr.normal, 0.01)), tr.normal) {
                self.push_blood_decal(fx);
                self.drip_count += 1;
            }
        }
    }

    fn execute_chiburi(&mut self, player: &Handle, blade: &BladeGeom, side: usize, flick_dir: [f32; 3], now: f64) {
        self.tb[side].blood *= 1.0 - CHIBURI_CLEAN;
        self.tb[side].chiburi_at = now;
        self.chiburi_count += 1;
        play_sound(player, "w_cyb_mantis_whoosh_fast");
        play_haptic(if side == 0 { 1 } else { 2 }, 0.62, 26.0);

        // Cast 3 parabolic droplets along the flick arc to place real floor/wall blood splatter decals!
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return;
        }
        let dir = norm3(flick_dir);
        for i in 0..3 {
            let reach = 1.4 + (i as f32) * 0.85;
            let drop_z = 0.55 + (i as f32) * 0.65;
            let start = v3_add(blade.base, v3_mul(sub3(blade.tip, blade.base), 0.5 + (i as f32) * 0.25));
            let end = [start[0] + dir[0] * reach, start[1] + dir[1] * reach, start[2] + dir[2] * reach - drop_z];
            let mut tr = TraceHit::default();
            if raycast_preset(&sq, start, end, "Bullet logic", false, &mut tr) && !tr.is_flesh {
                let is_wall = tr.normal[2].abs() < 0.55;
                let path = if is_wall {
                    "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_wall.effect"
                } else {
                    "base\\fx\\quest\\q001\\00cc_boss\\boss_blood_ground.effect"
                };
                if let Some(fx) = spawn_fx_simple(path, v3_add(tr.pos, v3_mul(tr.normal, 0.012)), tr.normal) {
                    self.push_blood_decal(fx);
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

    /// Update cached native Mantis blade edge appearance (30 heat stages + `_blood`) or Katana overlay chunkMask (8 heat + 3 blood).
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
        if self.tb[side].last_stage_applied == stage && self.tb[side].last_blood_applied == stained {
            return;
        }
        self.tb[side].last_stage_applied = stage;
        self.tb[side].last_blood_applied = stained;

        if blade.is_katana {
            if self.cached_katana_eid != wid {
                self.cached_katana_eid = wid;
                let overlay = rt::obj(weapon, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_finish").0)]);
                self.cached_katana_overlay = if overlay.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&overlay) };
            }
            let ov = self.cached_katana_overlay.lock();
            if !ov.is_null() {
                let blood_tier = if self.tb[side].blood >= 0.65 { 3 } else if self.tb[side].blood >= 0.35 { 2 } else if stained { 1 } else { 0 };
                let mut mask: u64 = 0;
                if blood_tier > 0 {
                    mask |= 1u64 << (blood_tier - 1);
                }
                if stage > 0 {
                    mask |= 1u64 << (2 + stage as u32);
                }
                rt::call(&ov, "Toggle", &[A::B(mask != 0)]);
                if let Some(f) = rt::field(&ov, "chunkMask") {
                    unsafe { *(f.ptr as *mut u64) = mask };
                }
            }
        } else {
            // Native Mantis Blades edge appearances (`pco_heat_default_{1..30}[_blood]` if Hybrid.archive mounted).
            // Match exact vanilla Mantis edge mesh resource hashes across weapon + player + arm slot items (zero strings!).
            const LEFT_EDGE_HASH: u64 = 12_670_533_389_191_713_348;
            const RIGHT_EDGE_HASH: u64 = 6_428_493_069_994_195_059;
            if self.cached_mantis_eid != wid || (self.cached_mantis_edges[0].lock().is_null() && self.cached_mantis_edges[1].lock().is_null()) {
                self.cached_mantis_eid = wid;
                self.cached_mantis_edges = [WeakHandle::null(), WeakHandle::null()];
                let mut extra_owners: Vec<Handle> = Vec::new();
                for slot in ["AttachmentSlots.WeaponRight", "AttachmentSlots.WeaponLeft", "AttachmentSlots.LeftArm", "AttachmentSlots.RightArm"] {
                    let it = crate::mechanics::belt::in_slot(player, slot);
                    if !it.is_null() {
                        extra_owners.push(it);
                    }
                }
                for owner in [weapon, player].into_iter().chain(extra_owners.iter()) {
                    // SAFETY: live entity component array on main thread.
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
                let app = if stage > 0 {
                    if stained {
                        format!("pco_heat_default_{stage}_blood")
                    } else {
                        format!("pco_heat_default_{stage}")
                    }
                } else if stained {
                    "pco_blood_default".to_string()
                } else {
                    "default".to_string()
                };
                crate::engine_objects::component_change_appearance(&comp, CName::hashed(&app).0, false);
            }
        }
    }

    fn try_corpse_dismember(&mut self, contact: &WorldContact, now: f64) -> bool {
        let npc = contact.entity.lock();
        if npc.is_null() || !r::is_a(&npc, "NPCPuppet") || !r::b(&npc, "IsDead", &[]) {
            return false;
        }
        let dcomp = rt::obj(&npc, "GetDismembermentComponent", &[]);
        if dcomp.is_null() {
            return false;
        }
        let baseline = dismembered_count(&dcomp);
        let part_name = closest_corpse_body_part(&npc, contact.pos);
        let part_enum = r::ev("gameDismBodyPart", part_name);
        let wound_clean = r::ev("gameDismWoundType", "CLEAN");
        let hp4 = [contact.pos[0], contact.pos[1], contact.pos[2], 1.0f32];
        rt::static_call(
            "DismembermentComponent",
            "RequestDismemberment",
            &[A::H(&npc), A::N(part_enum), A::N(wound_clean), A::P(hp4.as_ptr().cast()), A::B(true)],
        );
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
                let hole = r::ev("gameDismWoundType", "HOLE");
                rt::static_call(
                    "DismembermentComponent",
                    "RequestDismemberment",
                    &[A::H(&npc), A::N(self.corpse_retries[i].part_enum), A::N(hole), A::P(hp4.as_ptr().cast()), A::B(false)],
                );
                self.corpse_retries.swap_remove(i);
            }
        }
    }
}

fn dismembered_count(dcomp: &Handle) -> i32 {
    let Some(res) = rt::call(dcomp, "GetDismemberedLimbCount", &[]) else { return 0 };
    let v = Val::of(&res);
    let f = v.f("fleshDismemberments").and_then(|x| x.num()).unwrap_or(0.0) as i32;
    let c = v.f("cyberDismemberments").and_then(|x| x.num()).unwrap_or(0.0) as i32;
    f + c
}

fn closest_corpse_body_part(npc: &Handle, hit_pos: [f32; 3]) -> &'static str {
    let slots = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed("Slots").0)]);
    if slots.is_null() {
        return "BODY";
    }
    const CANDIDATES: [(&str, &str); 6] = [
        ("Head", "HEAD"),
        ("LeftArm", "LEFT_ARM"),
        ("RightArm", "RIGHT_ARM"),
        ("LeftLeg", "LEFT_LEG"),
        ("RightLeg", "RIGHT_LEG"),
        ("Chest", "BODY"),
    ];
    let mut best_part = "BODY";
    let mut best_d = 999.0f32;
    for (slot_name, part_name) in CANDIDATES {
        if let Some(frame) = crate::blade_natives::slot_frame(slots.instance, CName::hashed(slot_name).0) {
            let p = frame.position();
            let d = len3(sub3(hit_pos, p));
            if d < best_d {
                best_d = d;
                best_part = part_name;
            }
        }
    }
    best_part
}

fn try_pop_vehicle_tire(wheeled: &Handle, hit_pos: [f32; 3], is_tire_mat: bool) -> bool {
    let max_dist = if is_tire_mat { 0.90 } else { 0.52 };
    const NAMES: [&str; 4] = ["front_left_tire", "front_right_tire", "back_left_tire", "back_right_tire"];
    let mut best_idx: i32 = -1;
    let mut best_d = max_dist;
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
    if best_idx >= 0 {
        rt::call(wheeled, "ToggleBrokenTire", &[A::N(f64::from(best_idx)), A::B(true)])
            .is_some_and(|o| Val::of(&o).bool())
    } else {
        false
    }
}

fn is_point_underwater(pt: [f32; 3]) -> bool {
    // Check player PSM Swimming state first (zero audit risk; water level query only when actually near/in water).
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
    // Also probe SpatialQueriesSystem with `Water` preset (0.05m down ray) for submerged blade tip while standing in shallow water.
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
    fn thermal_damage_and_ignition_match_bp151_curve() {
        assert_eq!(thermal_bonus_damage(100.0, 0.30), 0.0);
        assert!((thermal_bonus_damage(100.0, 1.0) - 10.0).abs() < 1e-4);
        assert!((thermal_bonus_damage(500.0, 1.0) - 12.0).abs() < 1e-4, "capped at 12.0");
        assert_eq!(thermal_ignite_chance(0.35), 0.0);
        assert!((thermal_ignite_chance(0.38) - 0.08).abs() < 1e-4);
        assert!((thermal_ignite_chance(1.0) - 0.35).abs() < 1e-4);
    }

    #[test]
    fn spark_materials_match_bp151_policy() {
        assert!(spark_min_speed(SurfaceFamily::Metal).is_some());
        assert!(spark_min_speed(SurfaceFamily::MetalCar).is_some());
        assert!(spark_min_speed(SurfaceFamily::Concrete).is_some());
        assert!(spark_min_speed(SurfaceFamily::Wood).is_none());
        assert!(spark_min_speed(SurfaceFamily::Glass).is_none());
        assert!(spark_min_speed(SurfaceFamily::Fabric).is_none());
    }
}
