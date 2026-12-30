//! Pure-Rust 6DoF VR Perks Overhaul (`vr_perks`): adapts Cyberpunk 2077 2.x + Phantom Liberty perks
//! natively to physical VR motion, haptics, diegetic cues, early magwell seating, 3D cover detection,
//! 5° LoS-checked Deadeye Silent Aim, and no-camera-takeover VR Finishers.
//!
//! Zero Redscript, Lua, ArchiveXL, or TweakXL dependencies. Ticks strictly once per real game frame
//! from `mechanics::update` (never duplicated on FrameGen synthetic frames). All session handles and
//! time-dilation locks are cleanly released in `detach()` and `shutdown()`.

pub(super) mod notes;
mod bolt;
mod shooting;
mod reload_cover;
mod finishers;
mod melee_perks;

use super::lobby_rtti::{self as rt, Val, A};
use super::menu_rt as r;
use crate::script_call::{self as sc, Value};
use crate::script_hooks::{Call, HookFn, Kind};
use red4ext_abi::cname::CName;
use red4ext_abi::function::BaseFunction;
use red4ext_abi::handle::Handle;
use red4ext_abi::tweakdbid;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub(crate) type V3 = [f64; 3];

/// Live ABBA profiling switch (`0` = disabled, `1` = enabled). Exported for benchmark tooling & `vrperks enable`.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static CyberpunkVR_VrPerksEnable: AtomicI32 = AtomicI32::new(1);

// ------------------------------------------------------------------ Perk IDs & Cache
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum PerkId {
    DieDieDie = 0,          // #1  Body_Left_Milestone_2
    BulletBallet,           // #2  Body_Left_Perk_2_1
    RushOfBlood,            // #3  Body_Left_Perk_3_1
    Skullcracker,           // #4  Body_Left_Perk_3_2
    KineticAbsorption,      // #7  Body_Right_Perk_2_2
    Clapback,               // #8  Body_Right_Perk_2_3
    Breakthrough,           // #9  Body_Right_Perk_2_4
    Quake,                  // #10 Body_Right_Milestone_3
    Epicenter,              // #11 Body_Right_Perk_3_1
    RipAndTear,             // #12 Body_Master_Perk_1
    SavageSling,            // #13 Body_Master_Perk_5
    ReadyRestedReloaded,    // #15 Reflexes_Left_Milestone_2
    SpiceOfLife,            // #16 Reflexes_Left_Perk_2_2
    MindOverMatter,         // #17 Reflexes_Left_Perk_2_3
    TunnelVision,           // #18 Reflexes_Left_Perk_2_4
    Sharpshooter,           // #19 Reflexes_Left_Milestone_3
    MuscleMemory,           // #20 Reflexes_Central_Perk_1_2
    Multitasker,            // #21 Reflexes_Central_Perk_1_4
    SeeingDouble,           // #25 Reflexes_Right_Perk_2_2
    Bladerunner,            // #26 Reflexes_Right_Milestone_3
    FlashOfSteel,           // #27 Reflexes_Right_Perk_3_1
    Opportunist,            // #28 Reflexes_Right_Perk_3_3
    SubmachineFun,          // #29 Reflexes_Master_Perk_2
    Pyromania,              // #30 Tech_Left_Milestone_3
    Bolt,                   // #31 Tech_Right_Milestone_3
    InCharge,               // #32 Tech_Right_Perk_3_1
    InternalClock,          // #33 Tech_Right_Perk_3_2
    LiveWire,               // #34 Intelligence_Left_Perk_3_4
    Carhacker,              // #35 Intelligence_Right_Milestone_1
    PrecisionSubroutines,   // #36 Intelligence_Right_Perk_2_2
    TargetingPrism,         // #37 Intelligence_Right_Perk_3_1
    RoadWarrior,            // #38 Cool_Left_Milestone_1
    Focus,                  // #39 Cool_Left_Milestone_2
    DeepBreath,             // #40 Cool_Inbetween_Left_2
    RinseAndReload,         // #41 Cool_Left_Perk_2_2
    Deadeye,                // #42 Cool_Left_Milestone_3
    QuickDraw,              // #43 Cool_Left_Perk_3_1
    HighNoon,               // #44 Cool_Left_Perk_3_2
    Unexposed,              // #45 Cool_Central_Perk_1_1
    KillerInstinct,         // #46 Cool_Right_Milestone_1
    AcceleratedToxin,       // #47 Cool_Right_Perk_2_3
    Juggler,                // #48 Cool_Right_Milestone_3
    Pounce,                 // #49 Cool_Inbetween_Right_3
    ActOfMercy,             // #50 Cool_Right_Perk_3_2
    RunNGun,                // #51 Cool_Master_Perk_2
    LimiterRemoval,         // #54 Espionage_Central_Perk_1_2
    DataTunneling,          // #55 Espionage_Central_Perk_1_3
    SpatialMapping,         // #56 Espionage_Central_Perk_1_4
    Count,
}

const PERK_COUNT: usize = PerkId::Count as usize;

const PERK_ENUM_NAMES: [&str; PERK_COUNT] = [
    "Body_Left_Milestone_2",
    "Body_Left_Perk_2_1",
    "Body_Left_Perk_3_1",
    "Body_Left_Perk_3_2",
    "Body_Right_Perk_2_2",
    "Body_Right_Perk_2_3",
    "Body_Right_Perk_2_4",
    "Body_Right_Milestone_3",
    "Body_Right_Perk_3_1",
    "Body_Master_Perk_1",
    "Body_Master_Perk_5",
    "Reflexes_Left_Milestone_2",
    "Reflexes_Left_Perk_2_2",
    "Reflexes_Left_Perk_2_3",
    "Reflexes_Left_Perk_2_4",
    "Reflexes_Left_Milestone_3",
    "Reflexes_Central_Perk_1_2",
    "Reflexes_Central_Perk_1_4",
    "Reflexes_Right_Perk_2_2",
    "Reflexes_Right_Milestone_3",
    "Reflexes_Right_Perk_3_1",
    "Reflexes_Right_Perk_3_3",
    "Reflexes_Master_Perk_2",
    "Tech_Left_Milestone_3",
    "Tech_Right_Milestone_3",
    "Tech_Right_Perk_3_1",
    "Tech_Right_Perk_3_2",
    "Intelligence_Left_Perk_3_4",
    "Intelligence_Right_Milestone_1",
    "Intelligence_Right_Perk_2_2",
    "Intelligence_Right_Perk_3_1",
    "Cool_Left_Milestone_1",
    "Cool_Left_Milestone_2",
    "Cool_Inbetween_Left_2",
    "Cool_Left_Perk_2_2",
    "Cool_Left_Milestone_3",
    "Cool_Left_Perk_3_1",
    "Cool_Left_Perk_3_2",
    "Cool_Central_Perk_1_1",
    "Cool_Right_Milestone_1",
    "Cool_Right_Perk_2_3",
    "Cool_Right_Milestone_3",
    "Cool_Inbetween_Right_3",
    "Cool_Right_Perk_3_2",
    "Cool_Master_Perk_2",
    "Espionage_Central_Perk_1_2",
    "Espionage_Central_Perk_1_3",
    "Espionage_Central_Perk_1_4",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum WeaponClass {
    #[default]
    None,
    Handgun,     // Pistol / Revolver
    RiflePrec,   // Precision Rifle / Sniper Rifle
    AssaultRifle,
    Smg,
    Shotgun,
    Lmg,
    Blade,       // Katana / Chainsword / Machete / Mantis Blades
    Blunt,       // Hammer / Bat / Baton / Gorilla Arms / Fists
    Throwable,   // Knife / Axe (throwable)
    Monowire,
    OtherRanged,
    OtherMelee,
}

impl WeaponClass {
    pub(super) fn is_ranged(self) -> bool {
        matches!(
            self,
            Self::Handgun | Self::RiflePrec | Self::AssaultRifle | Self::Smg | Self::Shotgun | Self::Lmg | Self::OtherRanged
        )
    }
    pub(super) fn is_cool_gun(self) -> bool {
        matches!(self, Self::Handgun | Self::RiflePrec)
    }
    pub(super) fn is_ar_or_smg(self) -> bool {
        matches!(self, Self::AssaultRifle | Self::Smg)
    }
    pub(super) fn is_shotgun_or_lmg(self) -> bool {
        matches!(self, Self::Shotgun | Self::Lmg)
    }
    pub(super) fn is_melee(self) -> bool {
        matches!(self, Self::Blade | Self::Blunt | Self::Throwable | Self::Monowire | Self::OtherMelee)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum WeaponEvo {
    #[default]
    None,
    Power,
    Tech,
    Smart,
    Blade,
    Blunt,
}

/// Unified per-frame read-only snapshot built once per real game tick and shared across all `vr_perks` submodules.
pub(super) struct VrPerkContext {
    pub player: Handle,
    pub player_eid: u64,
    pub weapon: Handle,
    pub weapon_eid: u64,
    pub weapon_item_id: [u64; 2],
    pub weapon_class: WeaponClass,
    pub weapon_evo: WeaponEvo,
    pub cyber_kind: i32, // 0 ordinary, 1 Gorilla, 2 Mantis, 3 Monowire, 4 Launcher
    pub is_throwable: bool,
    pub is_silenced: bool,
    pub left_handed: bool,
    pub weapon_hand_mask: i32,  // 1 left, 2 right
    pub support_hand_mask: i32, // 1 left, 2 right
    pub weapon_trigger: f32,
    pub support_trigger: f32,
    pub weapon_grip: f32,
    pub support_grip: f32,
    pub two_handed: bool,
    pub eye_ads: bool,
    pub vr_ads: bool,
    pub time_since_equip: f64,
    pub equip_changed_this_frame: bool,
    pub stamina_pct: f32, // 0.0..=1.0
    pub in_combat: bool,
    pub in_vehicle: bool,
    pub in_menu_or_scene: bool,
    pub in_scanner: bool,
    pub moving: bool,
    pub sprinting: bool,
    pub sliding: bool,
    pub airborne: bool,
    pub crouched: bool,
    pub now: f64,
    pub dt: f64,
    pub levels: [u8; PERK_COUNT],
}

impl VrPerkContext {
    #[inline]
    pub(super) fn perk(&self, id: PerkId) -> u8 {
        self.levels[id as usize]
    }
    #[inline]
    pub(super) fn has(&self, id: PerkId, min_level: u8) -> bool {
        self.levels[id as usize] >= min_level
    }
    #[inline]
    pub(super) fn weapon_trigger_held(&self) -> bool {
        self.weapon_trigger > 0.55
    }
    #[inline]
    pub(super) fn support_trigger_held(&self) -> bool {
        self.support_trigger > 0.55
    }
    #[inline]
    pub(super) fn weapon_grip_held(&self) -> bool {
        self.weapon_grip > 0.55
    }
    #[inline]
    pub(super) fn support_grip_held(&self) -> bool {
        self.support_grip > 0.55
    }
    #[inline]
    pub(super) fn is_gameplay_active(&self) -> bool {
        !self.player.is_null() && !self.in_menu_or_scene
    }
}

// ------------------------------------------------------------------ Built-in QPC Submodule Profiler
const PERF_RING: usize = 512;
const PERF_STAGES: usize = 7; // core, bolt, shooting, reload_cover, finishers, melee_perks, total
const PERF_NAMES: [&str; PERF_STAGES] = ["core", "bolt", "shoot", "reload_cover", "finishers", "melee", "total"];

struct PerfStats {
    ring: [[u32; PERF_STAGES]; PERF_RING], // nanoseconds per stage
    sum_ns: [u64; PERF_STAGES],
    max_ns: [u32; PERF_STAGES],
    cursor: usize,
    filled: usize,
    frames: u64,
    over_500us: u64,
    over_1000us: u64,
}

impl Default for PerfStats {
    fn default() -> Self {
        Self {
            ring: [[0; PERF_STAGES]; PERF_RING],
            sum_ns: [0; PERF_STAGES],
            max_ns: [0; PERF_STAGES],
            cursor: 0,
            filled: 0,
            frames: 0,
            over_500us: 0,
            over_1000us: 0,
        }
    }
}

impl PerfStats {
    fn record(&mut self, ns: [u32; PERF_STAGES]) {
        self.ring[self.cursor] = ns;
        self.cursor = (self.cursor + 1) % PERF_RING;
        if self.filled < PERF_RING {
            self.filled += 1;
        }
        self.frames += 1;
        for i in 0..PERF_STAGES {
            self.sum_ns[i] += u64::from(ns[i]);
            if ns[i] > self.max_ns[i] {
                self.max_ns[i] = ns[i];
            }
        }
        let tot = ns[PERF_STAGES - 1];
        if tot >= 500_000 {
            self.over_500us += 1;
        }
        if tot >= 1_000_000 {
            self.over_1000us += 1;
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn format_report(&self) -> String {
        if self.frames == 0 || self.filled == 0 {
            return "vrperks perf: 0 samples".into();
        }
        let mut parts = Vec::with_capacity(PERF_STAGES + 1);
        parts.push(format!(
            "frames={} win={} >0.5ms={} >1ms={}",
            self.frames, self.filled, self.over_500us, self.over_1000us
        ));
        let mut scratch = Vec::with_capacity(self.filled);
        for s in 0..PERF_STAGES {
            scratch.clear();
            for i in 0..self.filled {
                scratch.push(self.ring[i][s]);
            }
            scratch.sort_unstable();
            let avg_us = (self.sum_ns[s] as f64 / self.frames as f64) / 1000.0;
            let p50_us = f64::from(scratch[scratch.len() / 2]) / 1000.0;
            let p95_us = f64::from(scratch[(scratch.len() * 95 / 100).min(scratch.len() - 1)]) / 1000.0;
            let p99_us = f64::from(scratch[(scratch.len() * 99 / 100).min(scratch.len() - 1)]) / 1000.0;
            let max_us = f64::from(self.max_ns[s]) / 1000.0;
            parts.push(format!(
                "{}={avg_us:.1}/{p50_us:.1}/{p95_us:.1}/{p99_us:.1}/{max_us:.1}us",
                PERF_NAMES[s]
            ));
        }
        parts.join(" | ")
    }
}

struct CoreState {
    enum_vals: [Option<i32>; PERK_COUNT],
    enums_resolved: bool,
    levels: [u8; PERK_COUNT],
    any_perk_owned: bool,
    need_stamina: bool,
    need_combat: bool,
    need_airborne_bb: bool,
    need_moving_bb: bool,
    dirty: bool,
    refresh_timer: f64,
    last_player_ptr: usize,
    last_weapon_eid: u64,
    last_weapon_item: [u64; 2],
    last_weapon_class: WeaponClass,
    last_weapon_evo: WeaponEvo,
    last_weapon_cyber: i32,
    last_weapon_throwable: bool,
    last_weapon_silenced: bool,
    equip_initialized: bool,
    equip_stamp: f64,
    clock: f64,
    last_stamina_pct: f32,
    stamina_timer: f64,
    last_combat: bool,
    combat_timer: f64,
    bb_loco_timer: f64,
    last_bb_airborne: bool,
    last_bb_moving: bool,
    pause_scene_timer: f64,
    last_paused_or_scene: bool,
    in_menu_prev: bool,
    enabled_prev: bool,
    reported: bool,
    perf: PerfStats,
}

impl Default for CoreState {
    fn default() -> Self {
        Self {
            enum_vals: [None; PERK_COUNT],
            enums_resolved: false,
            levels: [0; PERK_COUNT],
            any_perk_owned: false,
            need_stamina: false,
            need_combat: false,
            need_airborne_bb: false,
            need_moving_bb: false,
            dirty: true,
            refresh_timer: 0.0,
            last_player_ptr: 0,
            last_weapon_eid: 0,
            last_weapon_item: [0; 2],
            last_weapon_class: WeaponClass::None,
            last_weapon_evo: WeaponEvo::None,
            last_weapon_cyber: 0,
            last_weapon_throwable: false,
            last_weapon_silenced: false,
            equip_initialized: false,
            equip_stamp: -10.0,
            clock: 0.0,
            last_stamina_pct: 1.0,
            stamina_timer: 0.0,
            last_combat: false,
            combat_timer: 0.0,
            bb_loco_timer: 1.0,
            last_bb_airborne: false,
            last_bb_moving: false,
            pause_scene_timer: 1.0,
            last_paused_or_scene: false,
            in_menu_prev: false,
            enabled_prev: true,
            reported: false,
            perf: PerfStats::default(),
        }
    }
}

static CORE: Mutex<Option<CoreState>> = Mutex::new(None);
static DIRTY_FLAG: AtomicBool = AtomicBool::new(true);

// Lock-free published values for cross-module fast reads (weapon_combat, melee, reload_mag, reload_shotgun, weapon)
static RELOAD_SPEED_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static AUTO_RACK_ON_MOVE: AtomicBool = AtomicBool::new(false);
static MELEE_COOLDOWN_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static MELEE_SPEED_DMG_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static SKULLCRACKER_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static STRONG_VELOCITY_BLUNT: AtomicBool = AtomicBool::new(false);
static STRONG_VELOCITY_KNIFE: AtomicBool = AtomicBool::new(false);
static DATA_TUNNELING_ACTIVE: AtomicBool = AtomicBool::new(false);
static SPATIAL_MAPPING_ACTIVE: AtomicBool = AtomicBool::new(false);
static FINISHER_TRIGGER_HELD: AtomicBool = AtomicBool::new(false);
static PYROMANIA_OWNED: AtomicBool = AtomicBool::new(false);
static GUARD_PARRY_CYBERWARE: AtomicBool = AtomicBool::new(false);

fn with_core<T>(f: impl FnOnce(&mut CoreState) -> T) -> T {
    let mut guard = CORE.lock().unwrap_or_else(|p| p.into_inner());
    let state = guard.get_or_insert_with(CoreState::default);
    f(state)
}

#[inline]
fn store_bool_dirty(atom: &AtomicBool, v: bool) {
    if atom.load(Ordering::Relaxed) != v {
        atom.store(v, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ Shared Fast RTTI Helpers
#[inline]
pub(super) fn cname(s: &str) -> u64 {
    CName::hashed(s).0
}

#[inline]
pub(super) fn tdb_id(name: &str) -> u64 {
    tweakdbid::from_name(name)
}

/// Zero-VM ~5 ns RTTI class hierarchy check (replaces `r::is_a`).
pub(super) fn fast_is_a(obj: &Handle, class_name: &str) -> bool {
    if obj.is_null() {
        return false;
    }
    let target = CName::hashed(class_name);
    // SAFETY: live ISerializable handle.
    let Some(cls) = (unsafe { red4ext_abi::rtti::object_class(obj.instance) }) else {
        return false;
    };
    if cls.is_a(target) {
        return true;
    }
    red4ext_abi::rtti::RttiSystem::get()
        .and_then(|rtti| rtti.get_class_by_script_name(target))
        .is_some_and(|resolved| cls.is_a(resolved.class_name()))
}

fn cached_fn_ptr(slot: &'static OnceLock<usize>, init: impl FnOnce() -> Option<&'static BaseFunction>) -> Option<&'static BaseFunction> {
    let p = *slot.get_or_init(|| init().map_or(0, |f| f as *const BaseFunction as usize));
    // SAFETY: registered RTTI BaseFunction pointer lives for the entire game process.
    unsafe { (p as *const BaseFunction).as_ref() }
}

fn cached_static_fn(slot: &'static OnceLock<usize>, class: &str, name: &str, values: &[Value]) -> Option<&'static BaseFunction> {
    cached_fn_ptr(slot, || sc::static_function_for(class, name, values))
}

/// Cached direct invoke for `StatusEffectSystem.ObjectHasStatusEffect(obj, tdb_id)` (zero heap allocs).
pub(super) fn has_status_effect(obj: &Handle, tdb_name: &str) -> bool {
    if obj.is_null() {
        return false;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Handle(obj), Value::U64(tdb_id(tdb_name))];
    let Some(f) = cached_static_fn(&FN, "StatusEffectSystem", "ObjectHasStatusEffect", &values) else {
        return false;
    };
    // SAFETY: static call with live handle & TweakDBID.
    unsafe { sc::invoke::<bool>(core::ptr::null_mut(), f, &values) }.unwrap_or(false)
}

/// Cached direct invoke for `StatusEffectSystem.ObjectHasStatusEffectWithTag(obj, tag)` (zero heap allocs).
pub(super) fn has_status_tag(obj: &Handle, tag: &str) -> bool {
    if obj.is_null() {
        return false;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Handle(obj), Value::U64(cname(tag))];
    let Some(f) = cached_static_fn(&FN, "StatusEffectSystem", "ObjectHasStatusEffectWithTag", &values) else {
        return false;
    };
    // SAFETY: static call with live handle & CName tag.
    unsafe { sc::invoke::<bool>(core::ptr::null_mut(), f, &values) }.unwrap_or(false)
}

/// Cached direct invoke for `GameObject.IsFriendlyTowardsPlayer(obj)` (zero heap allocs).
pub(super) fn fast_is_friendly(obj: &Handle) -> bool {
    if obj.is_null() {
        return false;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Handle(obj)];
    let Some(f) = cached_static_fn(&FN, "GameObject", "IsFriendlyTowardsPlayer", &values) else {
        return false;
    };
    // SAFETY: static call with live handle.
    unsafe { sc::invoke::<bool>(core::ptr::null_mut(), f, &values) }.unwrap_or(false)
}

/// Cached direct invoke for `WeaponObject.GetWeaponChargeNormalized(weapon)` -> `[0.0, 1.0]`.
pub(super) fn fast_weapon_charge_norm(weapon: &Handle) -> f32 {
    if weapon.is_null() {
        return 0.0;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Handle(weapon)];
    let Some(f) = cached_static_fn(&FN, "WeaponObject", "GetWeaponChargeNormalized", &values) else {
        return 0.0;
    };
    // SAFETY: static call with live weapon handle.
    unsafe { sc::invoke::<f32>(core::ptr::null_mut(), f, &values) }
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
}

/// Cached direct invoke for `TS_TargetPartInfo.GetComponent(part)` (zero `Owned` heap alloc!).
pub(super) fn fast_part_component(part_ptr: *const core::ffi::c_void) -> Handle {
    if part_ptr.is_null() {
        return Handle::null();
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Ptr(part_ptr)];
    let Some(f) = cached_static_fn(&FN, "TS_TargetPartInfo", "GetComponent", &values) else {
        return Handle::null();
    };
    // SAFETY: static call with live `TS_TargetPartInfo` struct pointer.
    unsafe { sc::invoke_handle(core::ptr::null_mut(), f, &values) }.unwrap_or_else(Handle::null)
}

/// Cached direct invoke for `ProjectileTargetingHelper.GetTargetingComponentsWorldPosition(comp)`.
pub(super) fn fast_comp_world_pos(comp: &Handle) -> Option<V3> {
    if comp.is_null() {
        return None;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let values = [Value::Handle(comp)];
    let f = cached_static_fn(&FN, "ProjectileTargetingHelper", "GetTargetingComponentsWorldPosition", &values)?;
    // SAFETY: static call with live targeting component handle returning Vector4.
    let v = unsafe { sc::invoke::<[f32; 4]>(core::ptr::null_mut(), f, &values) }?;
    Some([f64::from(v[0]), f64::from(v[1]), f64::from(v[2])])
}

/// Build a `TargetSearchFilter` matching enemy NPCs (`TSF_EnemyNPC`, fallback `TSF_NPC`) so targeting
/// queries skip night-city crowd pedestrians completely.
pub(super) fn enemy_search_filter() -> Option<sc::Owned> {
    static USE_ENEMY_FILTER: OnceLock<bool> = OnceLock::new();
    if let Some(&use_enemy) = USE_ENEMY_FILTER.get() {
        return rt::global_call(if use_enemy { "TSF_EnemyNPC" } else { "TSF_NPC" }, &[]);
    }
    if let Some(f) = rt::global_call("TSF_EnemyNPC", &[]) {
        let _ = USE_ENEMY_FILTER.set(true);
        return Some(f);
    }
    let _ = USE_ENEMY_FILTER.set(false);
    rt::global_call("TSF_NPC", &[])
}

pub(super) fn apply_status_effect(obj: &Handle, tdb_name: &str) {
    if obj.is_null() {
        return;
    }
    let id = tdb_id(tdb_name);
    rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(obj), A::Name(id)]);
}

pub(super) fn remove_status_effect(obj: &Handle, tdb_name: &str) {
    if obj.is_null() {
        return;
    }
    let id = tdb_id(tdb_name);
    rt::static_call("StatusEffectHelper", "RemoveStatusEffect", &[A::H(obj), A::Name(id)]);
}

static PERK_DILATION_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn set_time_dilation(reason: &str, scale: f64) {
    let ts = super::game_system("GetTimeSystem");
    if !ts.is_null() {
        PERK_DILATION_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        rt::call(&ts, "SetTimeDilation", &[A::Name(cname(reason)), A::N(scale)]);
    }
}

pub(super) fn unset_time_dilation(reason: &str) {
    let ts = super::game_system("GetTimeSystem");
    if !ts.is_null() {
        rt::call(&ts, "UnsetTimeDilation", &[A::Name(cname(reason)), A::Name(0)]);
    }
}

pub(super) fn play_sound_on(obj: &Handle, event: &str) {
    if obj.is_null() {
        return;
    }
    rt::static_call("GameObject", "PlaySound", &[A::H(obj), A::Name(cname(event))]);
}

pub(super) fn start_effect_on(obj: &Handle, effect: &str) {
    if obj.is_null() {
        return;
    }
    rt::static_call("GameObjectEffectHelper", "StartEffectEvent", &[A::H(obj), A::Name(cname(effect))]);
}

pub(super) fn stop_effect_on(obj: &Handle, effect: &str) {
    if obj.is_null() {
        return;
    }
    rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(obj), A::Name(cname(effect))]);
}

/// Create and add a non-saved `gameStatModifierData_Deprecated` on `stats_obj_id` (entity id hash).
/// Returns the modifier handle so the caller MUST remove and drop it on deactivation / `detach()`.
pub(super) fn add_temp_stat_modifier(entity_id: u64, stat_name: &str, mod_type: &str, value: f64) -> Option<Handle> {
    if entity_id == 0 {
        return None;
    }
    let stats = super::game_system("GetStatsSystem");
    if stats.is_null() {
        return None;
    }
    let stat = r::ev("gamedataStatType", stat_name);
    let mtype = r::ev("gameStatModifierType", mod_type);
    let modifier = r::so("RPGManager", "CreateStatModifier", &[A::N(stat), A::N(mtype), A::N(value)]);
    if modifier.is_null() {
        return None;
    }
    let sid = [entity_id, 0u64];
    rt::call(&stats, "AddModifier", &[A::P(sid.as_ptr().cast()), A::H(&modifier)])?;
    Some(modifier)
}

/// Remove a previously added temporary stat modifier cleanly (safe if `entity_id == 0` or handle is null).
pub(super) fn remove_temp_stat_modifier(entity_id: u64, modifier: Handle) {
    if entity_id != 0 && !modifier.is_null() {
        let stats = super::game_system("GetStatsSystem");
        if !stats.is_null() {
            let sid = [entity_id, 0u64];
            rt::call(&stats, "RemoveModifier", &[A::P(sid.as_ptr().cast()), A::H(&modifier)]);
        }
    }
    drop(modifier);
}

pub(super) fn get_stat_value(entity_id: u64, stat_name: &str) -> f64 {
    if entity_id == 0 {
        return 0.0;
    }
    let stats = super::game_system("GetStatsSystem");
    if stats.is_null() {
        return 0.0;
    }
    static FN: OnceLock<usize> = OnceLock::new();
    let sid = [entity_id, 0u64];
    let stat = sc::enum_value("gamedataStatType", stat_name).unwrap_or(0) as i32;
    if let Some(f) = cached_fn_ptr(&FN, || sc::native_class_function("gameStatsSystem", "GetStatValue")) {
        // SAFETY: member call on live gameStatsSystem.
        if let Some(v) = unsafe { sc::invoke::<f32>(stats.instance, f, &[Value::Ptr(sid.as_ptr().cast()), Value::Int32(stat)]) } {
            return f64::from(v);
        }
    }
    r::n(&stats, "GetStatValue", &[A::P(sid.as_ptr().cast()), A::N(f64::from(stat))])
}

pub(super) fn shared(slot: i32) -> f32 {
    // SAFETY: reads lock-free shared float slot maintained by cvr-rig.
    unsafe { cvr_rig::vrik::provider::shared_slot(slot) }
}

// ------------------------------------------------------------------ Weapon Classification (Runs ONLY on Weapon Swap!)
fn classify_weapon(weapon: &Handle) -> (WeaponClass, WeaponEvo, i32, bool, bool) {
    if weapon.is_null() {
        return (WeaponClass::None, WeaponEvo::None, 0, false, false);
    }
    let id = super::belt::m::<[u64; 2]>(weapon, "GetItemID", &[]).unwrap_or([0; 2]);
    let wtype_num = rt::static_call("WeaponObject", "GetWeaponType", &[A::P(id.as_ptr().cast())])
        .and_then(|o| Val::of(&o).num())
        .unwrap_or(-1.0);
    let wtype = r::enum_name("gamedataItemType", wtype_num);

    let cyber_kind = match wtype.as_str() {
        "Cyb_StrongArms" => 1,
        "Cyb_MantisBlades" => 2,
        "Cyb_NanoWires" => 3,
        "Cyb_Launcher" => 4,
        _ => 0,
    };

    let is_throwable = r::b(weapon, "WeaponHasTag", &[A::Name(cname("Throwable"))]);
    let is_silenced = r::b(weapon, "IsSilenced", &[]);

    let class = match wtype.as_str() {
        "Wea_Handgun" | "Wea_Revolver" => WeaponClass::Handgun,
        "Wea_PrecisionRifle" | "Wea_SniperRifle" => WeaponClass::RiflePrec,
        "Wea_AssaultRifle" | "Wea_Rifle" => WeaponClass::AssaultRifle,
        "Wea_SubmachineGun" => WeaponClass::Smg,
        "Wea_Shotgun" | "Wea_ShotgunDual" => WeaponClass::Shotgun,
        "Wea_LightMachineGun" | "Wea_HeavyMachineGun" => WeaponClass::Lmg,
        "Wea_Katana" | "Wea_Chainsword" | "Wea_Machete" | "Wea_LongBlade" | "Wea_ShortBlade" | "Cyb_MantisBlades" => WeaponClass::Blade,
        "Wea_Knife" | "Wea_Axe" => WeaponClass::Throwable,
        "Wea_Hammer" | "Wea_OneHandedClub" | "Wea_TwoHandedClub" | "Wea_Fists" | "Wea_Melee" | "Cyb_StrongArms" => WeaponClass::Blunt,
        "Cyb_NanoWires" => WeaponClass::Monowire,
        _ => {
            if is_throwable {
                WeaponClass::Throwable
            } else if r::b(weapon, "IsRanged", &[]) {
                WeaponClass::OtherRanged
            } else if r::b(weapon, "IsMelee", &[]) {
                WeaponClass::OtherMelee
            } else {
                WeaponClass::None
            }
        }
    };

    let record = rt::obj(weapon, "GetWeaponRecord", &[]);
    let mut evo = WeaponEvo::None;
    if !record.is_null() {
        let evo_rec = rt::obj(&record, "Evolution", &[]);
        if !evo_rec.is_null() {
            if let Some(ty) = rt::num(&evo_rec, "Type", &[]) {
                if ty == rt::enum_value("gamedataWeaponEvolution", "Tech") {
                    evo = WeaponEvo::Tech;
                } else if ty == rt::enum_value("gamedataWeaponEvolution", "Smart") {
                    evo = WeaponEvo::Smart;
                } else if ty == rt::enum_value("gamedataWeaponEvolution", "Power") {
                    evo = WeaponEvo::Power;
                } else if ty == rt::enum_value("gamedataWeaponEvolution", "Blade") {
                    evo = WeaponEvo::Blade;
                } else if ty == rt::enum_value("gamedataWeaponEvolution", "Blunt") {
                    evo = WeaponEvo::Blunt;
                }
            }
        }
    }
    if evo == WeaponEvo::None {
        if r::b(weapon, "WeaponHasTag", &[A::Name(cname("TechWeapon"))]) {
            evo = WeaponEvo::Tech;
        } else if r::b(weapon, "WeaponHasTag", &[A::Name(cname("SmartWeapon"))]) {
            evo = WeaponEvo::Smart;
        } else if r::b(weapon, "WeaponHasTag", &[A::Name(cname("PowerWeapon"))]) {
            evo = WeaponEvo::Power;
        }
    }

    (class, evo, cyber_kind, is_throwable, is_silenced)
}

fn resolve_enums(c: &mut CoreState) {
    if c.enums_resolved {
        return;
    }
    let mut any = false;
    for (i, name) in PERK_ENUM_NAMES.iter().enumerate() {
        if let Some(v) = sc::enum_value("gamedataNewPerkType", name) {
            c.enum_vals[i] = Some(v as i32);
            any = true;
        }
    }
    c.enums_resolved = any;
}

fn refresh_perks(c: &mut CoreState, player: &Handle) {
    resolve_enums(c);
    let data = rt::static_obj("PlayerDevelopmentSystem", "GetData", &[A::H(player)]);
    if data.is_null() {
        return;
    }
    static FN_BOUGHT: OnceLock<usize> = OnceLock::new();
    let f_bought = cached_fn_ptr(&FN_BOUGHT, || {
        // SAFETY: live PlayerDevelopmentData handle.
        unsafe { sc::find_function(data.instance, "IsNewPerkBought", 1) }
    });
    let mut any = false;
    for i in 0..PERK_COUNT {
        let lvl = match c.enum_vals[i] {
            Some(ev) => {
                let n = if let Some(f) = f_bought {
                    // SAFETY: member call on live PlayerDevelopmentData.
                    unsafe { sc::invoke::<i32>(data.instance, f, &[Value::Int32(ev)]) }.unwrap_or(0)
                } else {
                    rt::num(&data, "IsNewPerkBought", &[A::N(f64::from(ev))]).unwrap_or(0.0) as i32
                };
                n.max(0) as u8
            }
            None => 0,
        };
        c.levels[i] = lvl;
        if lvl > 0 {
            any = true;
        }
    }
    let has = |id: PerkId, min: u8| c.levels[id as usize] >= min;
    c.any_perk_owned = any;
    c.need_stamina = has(PerkId::DieDieDie, 2)
        || has(PerkId::Skullcracker, 1)
        || has(PerkId::DeepBreath, 1)
        || has(PerkId::Deadeye, 3);
    c.need_combat = has(PerkId::Unexposed, 1)
        || has(PerkId::Deadeye, 3)
        || has(PerkId::Bladerunner, 3)
        || has(PerkId::SavageSling, 1)
        || has(PerkId::LiveWire, 1)
        || has(PerkId::ActOfMercy, 1)
        || has(PerkId::Pounce, 1);
    c.need_airborne_bb = has(PerkId::Multitasker, 1);
    c.need_moving_bb = has(PerkId::BulletBallet, 1) || has(PerkId::MuscleMemory, 1);
    c.dirty = false;
    c.refresh_timer = 0.0;
    DIRTY_FLAG.store(false, Ordering::Relaxed);
}

fn read_stamina_pct(player_eid: u64) -> f32 {
    if player_eid == 0 {
        return 1.0;
    }
    let pools = super::game_system("GetStatPoolsSystem");
    if pools.is_null() {
        return 1.0;
    }
    static STAMINA_ENUM: OnceLock<i32> = OnceLock::new();
    let st = *STAMINA_ENUM.get_or_init(|| sc::enum_value("gamedataStatPoolType", "Stamina").unwrap_or(0) as i32);
    static FN: OnceLock<usize> = OnceLock::new();
    let sid = [player_eid, 0u64];
    let pct = if let Some(f) = cached_fn_ptr(&FN, || sc::native_class_function("gameStatPoolsSystem", "GetStatPoolValue")) {
        // SAFETY: member call on live gameStatPoolsSystem.
        unsafe { sc::invoke::<f32>(pools.instance, f, &[Value::Ptr(sid.as_ptr().cast()), Value::Int32(st), Value::Bool(true)]) }
            .map(f64::from)
            .unwrap_or(100.0)
    } else {
        rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(f64::from(st)), A::B(true)]).unwrap_or(100.0)
    };
    (pct / 100.0).clamp(0.0, 1.0) as f32
}

fn check_paused_or_high_scene(player: &Handle) -> bool {
    if super::requests_handler()
        .ok()
        .filter(|h| !h.is_null())
        .is_some_and(|h| super::belt::m::<bool>(&h, "IsGamePaused", &[]).unwrap_or(false))
    {
        return true;
    }
    if let Ok(bb) = super::boards::psm_board(player) {
        if !bb.is_null() {
            if let Ok(f) = super::boards::cached_field("PlayerStateMachine", "SceneTier") {
                if super::boards::get::<i32>(&bb, "GetInt", f).unwrap_or(0) >= 3 {
                    return true;
                }
            }
        }
    }
    false
}

/// Read locomotion flags lock-free from `vrik::locomotion_snapshot()` + `g_isInVehicle`.
/// `IsOnGround` / `IsMoving*` PSM blackboard queries are weapon-class-gated AND throttled to 20 Hz!
fn read_locomotion_flags(
    player: &Handle,
    in_menu: bool,
    poll_airborne: bool,
    poll_moving: bool,
    prev_bb_airborne: bool,
    prev_bb_moving: bool,
) -> (bool, bool, bool, bool, bool, bool, bool, bool, bool) {
    // Returns (moving, sprinting, sliding, airborne, crouched, in_scanner, in_vehicle, new_bb_airborne, new_bb_moving)
    let (loco, loco_det, vision) = super::vrik::locomotion_snapshot();
    // SAFETY: volatile global updated once per frame by player_camera_state.
    let in_vehicle = unsafe { core::ptr::read_volatile(&raw const cvr_rig::vrik::env::g_isInVehicle) };
    let sprinting = loco == 2 || loco_det == 4;
    let sliding = loco == 10 || loco == 11 || loco_det == 10;
    let crouched = loco == 1 || loco == 4;
    let in_scanner = vision != 0;
    let loco_airborne = matches!(loco, 5 | 6 | 7 | 8 | 12 | 13);

    let mut bb_air = prev_bb_airborne;
    let mut bb_mov = prev_bb_moving;
    if !in_menu && !in_vehicle && ((poll_airborne && !loco_airborne) || (poll_moving && !sprinting && !sliding && !loco_airborne)) {
        if let Ok(bb) = super::boards::psm_board(player) {
            if !bb.is_null() {
                if poll_airborne && !loco_airborne {
                    bb_air = super::boards::cached_field("PlayerStateMachine", "IsOnGround")
                        .and_then(|f| super::boards::get::<bool>(&bb, "GetBool", f))
                        .is_ok_and(|on_ground| !on_ground);
                }
                if poll_moving && !sprinting && !sliding && !loco_airborne {
                    let mh = super::boards::cached_field("PlayerStateMachine", "IsMovingHorizontally")
                        .and_then(|f| super::boards::get::<bool>(&bb, "GetBool", f))
                        .unwrap_or(false);
                    let mv = !mh
                        && super::boards::cached_field("PlayerStateMachine", "IsMovingVertically")
                            .and_then(|f| super::boards::get::<bool>(&bb, "GetBool", f))
                            .unwrap_or(false);
                    bb_mov = mh || mv;
                }
            }
        }
    } else if in_menu || in_vehicle {
        bb_air = false;
        bb_mov = false;
    }

    let airborne = loco_airborne || bb_air;
    let moving = sprinting || sliding || airborne || bb_mov;
    (moving, sprinting, sliding, airborne, crouched, in_scanner, in_vehicle, bb_air, bb_mov)
}

// ------------------------------------------------------------------ Public Lifecycle & Hooks
/// Hook callback fired when a perk is bought or refunded in either the flatscreen or VR character screen.
pub(in crate::mechanics) fn invalidate() {
    DIRTY_FLAG.store(true, Ordering::Relaxed);
}

fn on_perk_changed(_call: &mut Call) {
    invalidate();
}

/// Hook table installed once by `reds_hooks::install_all()`.
pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 16] = [
    ("PlayerDevelopmentData", "BuyNewPerk", Kind::After, on_perk_changed),
    ("PlayerDevelopmentData", "SellNewPerk", Kind::After, on_perk_changed),
    ("WeaponObject", "PlayPerfectChargeUIEvent", Kind::After, bolt::on_perfect_charge_ui_event),
    ("WeaponObject", "OnUpdateWeaponCharge", Kind::After, bolt::on_update_weapon_charge),
    ("NewPerkFinisherCondition", "Test", Kind::Override, finishers::on_vanilla_finisher_condition),
    ("StealthMappinController", "SetGameInstance", Kind::After, finishers::on_stealth_mappin_update),
    ("StealthMappinController", "OnUpdate", Kind::After, finishers::on_stealth_mappin_update),
    ("StealthMappinController", "OnUninitialize", Kind::Before, finishers::on_stealth_mappin_uninit),
    ("PickUpEvents", "OnEnter", Kind::After, finishers::on_carry_pickup_enter),
    ("CanTransitionToThrowDecisions", "ValidThrowNPCActionReleased", Kind::Override, finishers::on_valid_throw_npc_released),
    ("AimDecisions", "ToThrow", Kind::Override, finishers::on_aim_to_throw),
    ("CarriedObjectDecisions", "ToForceDropBody", Kind::Override, finishers::on_carry_force_drop),
    ("ThrowDecisions", "ExitCondition", Kind::Override, finishers::on_throw_exit_condition),
    ("ThrowEvents", "OnExit", Kind::Override, finishers::on_throw_events_exit),
    ("MeleeGroundSlamAttackEvents", "OnEnter", Kind::After, melee_perks::on_ground_slam_enter),
    ("SuperheroLandEvents", "SpawmGroundSlamAoEAttack", Kind::After, melee_perks::on_ground_slam_aoe),
];

/// Scripted static hooks installed once by `reds_hooks::install_all()`.
pub(super) const STATIC_HOOKS: [(&str, &str, Kind, HookFn); 2] = [
    ("MeleeTransition", "WantsToQuickMelee", Kind::Override, melee_perks::on_wants_quick_melee),
    ("MeleeTransition", "QuickMeleeTapped", Kind::Override, melee_perks::on_quick_melee_tapped),
];

/// Called once per real game frame from `mechanics::update` right after `vrik::tick(dt)`.
pub(in crate::mechanics) fn tick(dt: f32) {
    let enabled = CyberpunkVR_VrPerksEnable.load(Ordering::Relaxed) != 0;
    if !enabled {
        let was_enabled = with_core(|c| {
            let w = c.enabled_prev;
            c.enabled_prev = false;
            w
        });
        if was_enabled {
            detach();
        }
        return;
    }

    let perf_on = cvr_host::log::verbose();
    let t0 = perf_on.then(Instant::now);
    let dt64 = f64::from(dt).clamp(0.0, 0.1);
    let player = super::belt::player();
    if player.is_null() {
        return;
    }
    let player_ptr = player.instance as usize;
    let player_eid = super::frame_entity_id(&player).unwrap_or(0);

    // Zero-VM lock-free menu / lobby fast check FIRST; throttle IsGamePaused + SceneTier to 10 Hz outside CORE lock.
    let fast_menu = cvr_render::vrcore_exports::g_menuModeValue.load(Ordering::Relaxed) != 0
        || super::menu_main::is_open()
        || cvr_render::menu_lobby::active();

    let weapon = super::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
    let weapon_eid = super::frame_entity_id(&weapon).unwrap_or(0);

    // Phase 1 under CORE lock: check which periodic/event-driven RTTI refreshes are due (perform ALL RTTI outside lock!).
    let (
        need_pause_poll,
        cached_paused,
        need_perk_refresh,
        weapon_changed,
        prev_weapon_item,
        equip_init,
        need_stam_poll,
        need_combat_poll,
        in_menu_prev,
    ) = with_core(|c| {
        c.enabled_prev = true;
        c.clock += dt64;
        if c.last_player_ptr != player_ptr {
            c.last_player_ptr = player_ptr;
            c.dirty = true;
            c.equip_initialized = false;
            c.last_weapon_eid = 0;
            c.last_weapon_item = [0; 2];
        }
        c.pause_scene_timer += dt64;
        let need_pause = !fast_menu && c.pause_scene_timer >= 0.10;
        if need_pause {
            c.pause_scene_timer = 0.0;
        }
        // Event-driven perk refresh ONLY (BuyNewPerk / SellNewPerk hooks, player swap, or menu exit — ZERO periodic combat stalls!).
        let menu_exited_fast = !fast_menu && c.in_menu_prev;
        let need_perks = c.dirty || DIRTY_FLAG.load(Ordering::Relaxed) || menu_exited_fast;
        let w_chg = weapon_eid != c.last_weapon_eid;
        c.stamina_timer += dt64;
        let need_stam = !fast_menu && c.need_stamina && c.stamina_timer >= 0.05;
        if need_stam {
            c.stamina_timer = 0.0;
        }
        c.combat_timer += dt64;
        let need_comb = !fast_menu && c.need_combat && c.combat_timer >= 0.10;
        if need_comb {
            c.combat_timer = 0.0;
        }
        (
            need_pause,
            c.last_paused_or_scene,
            need_perks,
            w_chg,
            c.last_weapon_item,
            c.equip_initialized,
            need_stam,
            need_comb,
            c.in_menu_prev,
        )
    });

    // Perform slow RTTI calls strictly outside CORE lock!
    let paused_or_scene = if fast_menu {
        true
    } else if need_pause_poll {
        check_paused_or_high_scene(&player)
    } else {
        cached_paused
    };
    let in_menu = fast_menu || paused_or_scene || super::vrik::remote_vehicle_control();

    let new_weapon_info = if weapon_changed {
        let item_id = if weapon.is_null() {
            [0; 2]
        } else {
            super::belt::m::<[u64; 2]>(&weapon, "GetItemID", &[]).unwrap_or([0; 2])
        };
        let (cl, ev, cy, th, si) = classify_weapon(&weapon);
        let real_swap = equip_init && !in_menu && !weapon.is_null() && item_id != [0; 2] && item_id != prev_weapon_item;
        Some((item_id, cl, ev, cy, th, si, real_swap))
    } else {
        None
    };

    let sampled_stam = if need_stam_poll && !in_menu {
        Some(read_stamina_pct(player_eid))
    } else {
        None
    };
    let sampled_combat = if need_combat_poll && !in_menu {
        Some(super::belt::m::<bool>(&player, "IsInCombat", &[]).unwrap_or(false))
    } else {
        None
    };

    // Phase 2 under CORE lock: commit snapshots & run perk refresh only when actually due.
    let (
        levels,
        now,
        menu_entered,
        weapon_item_id,
        wclass,
        wevo,
        wcyber,
        wthrow,
        wsil,
        time_since_equip,
        equip_changed,
        stamina_pct,
        in_combat,
        need_airborne_bb,
        need_moving_bb,
        poll_bb_loco,
        prev_bb_air,
        prev_bb_mov,
    ) = with_core(|c| {
        if need_pause_poll {
            c.last_paused_or_scene = paused_or_scene;
        }
        let menu_exited = !in_menu && in_menu_prev;
        if need_perk_refresh || menu_exited {
            refresh_perks(c, &player);
        }
        let menu_entered = in_menu && !c.in_menu_prev;
        c.in_menu_prev = in_menu;

        let mut equip_changed = false;
        if let Some((item_id, cl, ev, cy, th, si, real_swap)) = new_weapon_info {
            c.last_weapon_eid = weapon_eid;
            c.last_weapon_item = item_id;
            c.last_weapon_class = cl;
            c.last_weapon_evo = ev;
            c.last_weapon_cyber = cy;
            c.last_weapon_throwable = th;
            c.last_weapon_silenced = si;
            if !c.equip_initialized && !in_menu {
                c.equip_initialized = true;
            } else if real_swap {
                c.equip_stamp = c.clock;
                equip_changed = true;
            }
        }
        if let Some(st) = sampled_stam {
            c.last_stamina_pct = st;
        }
        if let Some(cb) = sampled_combat {
            c.last_combat = cb;
        }
        c.bb_loco_timer += dt64;
        let poll_bb = !in_menu && c.bb_loco_timer >= 0.05;
        if poll_bb {
            c.bb_loco_timer = 0.0;
        }
        if !c.reported {
            c.reported = true;
            let bought: usize = c.levels.iter().filter(|&&l| l > 0).count();
            cvr_host::log!("[vr_perks] pure-Rust VR perks engine active ({bought}/{PERK_COUNT} tracked perks unlocked)\n");
        }
        (
            c.levels,
            c.clock,
            menu_entered,
            c.last_weapon_item,
            c.last_weapon_class,
            c.last_weapon_evo,
            c.last_weapon_cyber,
            c.last_weapon_throwable,
            c.last_weapon_silenced,
            (c.clock - c.equip_stamp).max(0.0),
            equip_changed,
            c.last_stamina_pct,
            c.last_combat,
            c.need_airborne_bb,
            c.need_moving_bb,
            poll_bb,
            c.last_bb_airborne,
            c.last_bb_moving,
        )
    });

    // Zero-VM lock-free reads for handedness, two-hand grip, shared controller triggers/grips, and locomotion!
    // SAFETY: reads lock-free atomic/volatile globals published every frame by cvr-rig.
    let left_handed = crate::mechanics::weapon_in_left_hand();
    let two_handed = cvr_rig::vrik::sword_pair::is_active()
        || unsafe { core::ptr::read_volatile(&raw const cvr_rig::vrik::env::CyberpunkVR_TwoHandActive) != 0 };
    // Shared slots: 154 = Left Trigger, 160 = Right Trigger, 155 = Left Grip, 49 = Right Grip
    let (lt, rt_tr, lg, rg) = (shared(154), shared(160), shared(155), shared(49));
    let (weapon_trigger, support_trigger, weapon_grip, support_grip, weapon_hand_mask, support_hand_mask) = if left_handed {
        (lt, rt_tr, lg, rg, 1, 2)
    } else {
        (rt_tr, lt, rg, lg, 2, 1)
    };
    let eye_ads = super::optics::is_vr_ads();
    let vr_ads = !weapon.is_null() && wclass.is_ranged() && (two_handed || eye_ads);
    // Only poll PSM IsOnGround/IsMoving* when the currently equipped weapon class actually uses those perks!
    let want_air_now = poll_bb_loco
        && need_airborne_bb
        && wclass.is_ranged()
        && levels[PerkId::Multitasker as usize] >= 1;
    let want_mov_now = poll_bb_loco
        && need_moving_bb
        && ((wclass.is_shotgun_or_lmg() && levels[PerkId::BulletBallet as usize] >= 1)
            || (wclass.is_ranged() && levels[PerkId::MuscleMemory as usize] >= 1));
    let (moving, sprinting, sliding, airborne, crouched, in_scanner, in_vehicle, new_bb_air, new_bb_mov) =
        read_locomotion_flags(&player, in_menu, want_air_now, want_mov_now, prev_bb_air, prev_bb_mov);
    if want_air_now || want_mov_now {
        with_core(|c| {
            c.last_bb_airborne = new_bb_air;
            c.last_bb_moving = new_bb_mov;
        });
    }

    let ctx = VrPerkContext {
        player,
        player_eid,
        weapon,
        weapon_eid,
        weapon_item_id,
        weapon_class: wclass,
        weapon_evo: wevo,
        cyber_kind: wcyber,
        is_throwable: wthrow,
        is_silenced: wsil,
        left_handed,
        weapon_hand_mask,
        support_hand_mask,
        weapon_trigger,
        support_trigger,
        weapon_grip,
        support_grip,
        two_handed,
        eye_ads,
        vr_ads,
        time_since_equip,
        equip_changed_this_frame: equip_changed,
        stamina_pct,
        in_combat,
        in_vehicle,
        in_menu_or_scene: in_menu,
        in_scanner,
        moving,
        sprinting,
        sliding,
        airborne,
        crouched,
        now,
        dt: dt64,
        levels,
    };

    // Dirty-checked lock-free publications (zero cache-line invalidations when unchanged!).
    store_bool_dirty(&FINISHER_TRIGGER_HELD, ctx.weapon_trigger_held());
    store_bool_dirty(&PYROMANIA_OWNED, ctx.has(PerkId::Pyromania, 1));
    store_bool_dirty(&DATA_TUNNELING_ACTIVE, ctx.has(PerkId::DataTunneling, 1) && ctx.cyber_kind == 3);
    store_bool_dirty(&SPATIAL_MAPPING_ACTIVE, ctx.has(PerkId::SpatialMapping, 1) && ctx.cyber_kind == 2);
    store_bool_dirty(
        &GUARD_PARRY_CYBERWARE,
        ctx.has(PerkId::KineticAbsorption, 1) || ctx.has(PerkId::Clapback, 1) || ctx.has(PerkId::SeeingDouble, 1),
    );

    if menu_entered {
        bolt::on_menu_or_pause();
        shooting::on_menu_or_pause(&ctx);
        reload_cover::on_menu_or_pause(&ctx);
        finishers::on_menu_or_pause(&ctx);
        melee_perks::on_menu_or_pause(&ctx);
    }

    let t1 = perf_on.then(Instant::now);
    bolt::tick(&ctx);
    let t2 = perf_on.then(Instant::now);
    shooting::tick(&ctx);
    let t3 = perf_on.then(Instant::now);
    reload_cover::tick(&ctx);
    let t4 = perf_on.then(Instant::now);
    finishers::tick(&ctx);
    let t5 = perf_on.then(Instant::now);
    melee_perks::tick(&ctx);
    if let (Some(t0), Some(t1), Some(t2), Some(t3), Some(t4), Some(t5)) = (t0, t1, t2, t3, t4, t5) {
        let t6 = Instant::now();
        let ns = [
            t1.duration_since(t0).as_nanos().min(u32::MAX as u128) as u32,
            t2.duration_since(t1).as_nanos().min(u32::MAX as u128) as u32,
            t3.duration_since(t2).as_nanos().min(u32::MAX as u128) as u32,
            t4.duration_since(t3).as_nanos().min(u32::MAX as u128) as u32,
            t5.duration_since(t4).as_nanos().min(u32::MAX as u128) as u32,
            t6.duration_since(t5).as_nanos().min(u32::MAX as u128) as u32,
            t6.duration_since(t0).as_nanos().min(u32::MAX as u128) as u32,
        ];
        with_core(|c| c.perf.record(ns));
    }
}

/// Drop all cached session handles and clear any active TimeSystem dilations BEFORE `gameStatsSystem` tears down.
pub(in crate::mechanics) fn detach() {
    bolt::detach();
    shooting::detach();
    reload_cover::detach();
    finishers::detach();
    melee_perks::detach();

    if PERK_DILATION_ACTIVE.swap(false, std::sync::atomic::Ordering::Relaxed) {
        unset_time_dilation("VRPerk_DeepBreath");
        unset_time_dilation("VRPerk_HighNoon");
        unset_time_dilation("VRPerk_Pounce");
        unset_time_dilation("VRPerk_FinisherSlow");
        unset_time_dilation("VRPerk_Hitstop");
    }

    cvr_rig::vrik::recoil::set_perk_recoil_scale(0, 1.0);
    cvr_rig::vrik::recoil::set_perk_recoil_scale(1, 1.0);
    cvr_rig::vrik::two_hand::set_perk_steady_aim(false);
    cvr_rig::vrik::weapon_aim::set_deadeye_silent_aim(None, false, 5.0);
    cvr_rig::vrik::weapon_aim::set_perk_spread_scale(1.0);
    cvr_rig::vrik::weapon_aim::set_perk_smart_cone_bonus_pct(0);
    cvr_rig::vrik::weapon_aim::stamp_barrel_targeting(false);
    cvr_rig::vrik::xinput::set_vr_ads_smart_aim(false);
    cvr_rig::vrik::xinput::set_perk_lt_override(false, false);
    cvr_rig::vrik::xinput::set_road_warrior_vehicle_dodge(false);
    cvr_rig::vrik::cyberware_chord::set_road_warrior_drive_cyberware(false);

    RELOAD_SPEED_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    AUTO_RACK_ON_MOVE.store(false, Ordering::Relaxed);
    MELEE_COOLDOWN_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    MELEE_SPEED_DMG_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    SKULLCRACKER_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    STRONG_VELOCITY_BLUNT.store(false, Ordering::Relaxed);
    STRONG_VELOCITY_KNIFE.store(false, Ordering::Relaxed);
    DATA_TUNNELING_ACTIVE.store(false, Ordering::Relaxed);
    SPATIAL_MAPPING_ACTIVE.store(false, Ordering::Relaxed);
    FINISHER_TRIGGER_HELD.store(false, Ordering::Relaxed);
    PYROMANIA_OWNED.store(false, Ordering::Relaxed);
    GUARD_PARRY_CYBERWARE.store(false, Ordering::Relaxed);

    with_core(|c| {
        c.dirty = true;
        c.last_player_ptr = 0;
        c.last_weapon_eid = 0;
        c.last_weapon_item = [0; 2];
        c.equip_initialized = false;
    });
    DIRTY_FLAG.store(true, Ordering::Relaxed);
}

pub(in crate::mechanics) fn shutdown() {
    detach();
}

// ------------------------------------------------------------------ Cross-Module Bridges
/// Shared VR reload rule (#3, #15, #41, #44): adjusted magwell/shotgun `seat_frac`.
#[inline]
pub(in crate::mechanics) fn magwell_seat_frac(base_seat_frac: f64) -> f64 {
    let mult = f64::from(f32::from_bits(RELOAD_SPEED_MULT_BITS.load(Ordering::Relaxed))).clamp(1.0, 3.0);
    if mult <= 1.05 {
        return base_seat_frac;
    }
    (base_seat_frac / mult.powf(0.85)).clamp(0.42, base_seat_frac)
}

/// Shared VR reload rule: faster snap-in glide duration (`lock_dur`) once mag locks early.
#[inline]
pub(in crate::mechanics) fn magwell_lock_speed_mult() -> f64 {
    f64::from(f32::from_bits(RELOAD_SPEED_MULT_BITS.load(Ordering::Relaxed))).clamp(1.0, 2.2)
}

/// #20 Muscle Memory: automatically rack/release slide when seating a mag while moving/sprinting/sliding.
#[inline]
pub(in crate::mechanics) fn auto_rack_on_move() -> bool {
    AUTO_RACK_ON_MOVE.load(Ordering::Relaxed)
}

/// Called by `reload_mag::well_unlock` when the player ejects a magazine (#44 High Noon slow-mo start).
pub(in crate::mechanics) fn notify_mag_eject() {
    reload_cover::on_mag_eject();
}

/// Called by `reload_mag::seat_mag` when a magazine locks in (#44 High Noon slow-mo end).
pub(in crate::mechanics) fn notify_mag_seated() {
    reload_cover::on_mag_seated();
}

/// #10 Quake Lv2, #26 Bladerunner Lv2, #27 Flash of Steel: physical melee hit-cooldown multiplier (e.g. 0.80..1.0).
#[inline]
pub(in crate::mechanics) fn melee_cooldown_mult() -> f64 {
    f64::from(f32::from_bits(MELEE_COOLDOWN_MULT_BITS.load(Ordering::Relaxed))).clamp(0.65, 1.0)
}

/// #10 Quake Lv2, #26 Bladerunner Lv2, #27 Flash of Steel: bonus damage multiplier for fast physical melee swings.
#[inline]
pub(in crate::mechanics) fn melee_speed_damage_mult() -> f64 {
    f64::from(f32::from_bits(MELEE_SPEED_DMG_MULT_BITS.load(Ordering::Relaxed))).clamp(1.0, 1.45)
}

/// #4 Skullcracker: stamina-scaled physical QuickMelee (firearm bash) damage multiplier.
#[inline]
pub(in crate::mechanics) fn skullcracker_quickmelee_mult() -> f64 {
    f64::from(f32::from_bits(SKULLCRACKER_MULT_BITS.load(Ordering::Relaxed))).clamp(1.0, 1.85)
}

/// Lock-free gate so `weapon_combat` skips RTTI weapon tag queries when no velocity-strong perk is active.
#[inline]
pub(in crate::mechanics) fn any_velocity_strong_enabled() -> bool {
    STRONG_VELOCITY_BLUNT.load(Ordering::Relaxed) || STRONG_VELOCITY_KNIFE.load(Ordering::Relaxed)
}

/// #9 Breakthrough / #47 Accelerated Toxin Absorption: velocity-based automatic strong attack trigger.
#[inline]
pub(in crate::mechanics) fn velocity_strong_attack(speed: f64, is_blunt: bool, is_knife: bool) -> bool {
    (is_blunt && STRONG_VELOCITY_BLUNT.load(Ordering::Relaxed) && speed >= 4.5)
        || (is_knife && STRONG_VELOCITY_KNIFE.load(Ordering::Relaxed) && speed >= 4.2)
}

/// #55 Data Tunneling: Monowire multi-target cleave enabled.
#[inline]
pub(in crate::mechanics) fn monowire_cleave_active() -> bool {
    DATA_TUNNELING_ACTIVE.load(Ordering::Relaxed)
}

/// #56 Spatial Mapping: Relic Mantis Blades post-leap cripple & dismemberment bonus active.
#[inline]
pub(in crate::mechanics) fn spatial_mapping_active() -> bool {
    SPATIAL_MAPPING_ACTIVE.load(Ordering::Relaxed)
}

/// #7 Kinetic Absorption / #8 Clapback / #25 Seeing Double: notify physical block/parry hit on player.
pub(in crate::mechanics) fn notify_player_guard_hit(kind: i32, hands: i32) {
    melee_perks::on_player_guard_hit(kind, hands);
}

/// True while the weapon-hand Trigger (`RT` / `LT`) is held to arm a VR strike finisher (lock-free atomic!).
#[inline]
pub(in crate::mechanics) fn is_finisher_trigger_held() -> bool {
    FINISHER_TRIGGER_HELD.load(Ordering::Relaxed)
}

/// Minimum physical swing speed (m/s) required for a confirmed native melee hit to trigger a VR finisher.
pub(in crate::mechanics) const MIN_STRIKE_FINISHER_SPEED: f64 = finishers::MIN_STRIKE_FINISHER_SPEED;

/// Called from `melee::apply_enhanced` / `melee::calculate_damage` (`DamageSystem::CalculateDamageVariants`,
/// `Kind::Before`), BEFORE damage reduces enemy HP, to record whether the struck target is finisher-eligible.
pub(in crate::mechanics) fn check_native_finisher_candidate(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    thrown: bool,
) -> bool {
    finishers::check_native_finisher_candidate(player, weapon, target, thrown)
}

/// Called from `melee::confirm_enhanced` / `melee::send_damage` (`DamageSystem::SendDamageEvents`,
/// `Kind::Before`) ONLY after the native damage pipeline confirmed real unblocked health damage.
#[allow(clippy::too_many_arguments)]
pub(in crate::mechanics) fn queue_native_finisher_hit(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    hit_pos: Option<V3>,
    hit_dir: V3,
    shape_name: Option<String>,
    speed: f64,
    thrown: bool,
) -> bool {
    finishers::queue_native_finisher_hit(player, weapon, target, hit_pos, hit_dir, shape_name, speed, thrown)
}

/// Called from `melee::damage_received` (`ScriptedPuppet::OnDamageReceived`, `Kind::After`) to complete
/// any confirmed native finisher immediately on the same frame with zero `DamageSystem` re-entrancy.
pub(in crate::mechanics) fn flush_native_finisher_on_damage(
    player: &Handle,
    target: &Handle,
    hit: &Handle,
    total_damage: f64,
) -> bool {
    finishers::flush_native_finisher_on_damage(player, target, hit, total_damage)
}

/// Lock-free check: true while `tid` is inside the active 4.0 s interactive VR finisher execution window.
#[inline]
pub(in crate::mechanics) fn is_execution_target(tid: u64) -> bool {
    finishers::is_execution_target(tid)
}

/// Called from `melee::confirm_enhanced` when the player lands a confirmed follow-up native melee slash
/// against the enemy currently inside the 4.0 s interactive VR finisher execution window.
pub(in crate::mechanics) fn queue_execution_followup_hit(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    hit_pos: Option<V3>,
    hit_dir: V3,
    shape_name: Option<String>,
    speed: f64,
) -> bool {
    finishers::queue_execution_followup_hit(player, weapon, target, hit_pos, hit_dir, shape_name, speed)
}

/// Blade Protocol's combo may be played on this enemy: the blade finisher perk is owned, the game says they can be
/// finished, and no finisher is on them.
pub(in crate::mechanics) fn blades_may_finish(player: &Handle, npc: &Handle) -> bool {
    with_core(|c| c.levels[PerkId::Bladerunner as usize] >= 3) && finishers::may_take(player, npc)
}

const COMBO_STUN: &str = "BaseStatusEffect.NewPerkFinisherStun";

pub(in crate::mechanics) fn is_held_for_combo(npc: &Handle) -> bool {
    has_status_effect(npc, COMBO_STUN)
}

/// Held on their feet where they stand, or let go.
pub(in crate::mechanics) fn hold_for_combo(npc: &Handle, on: bool) {
    super::melee::set_npc_knockdown_immunity(npc, on);
    if !on {
        remove_status_effect(npc, COMBO_STUN);
    } else if !is_held_for_combo(npc) {
        apply_status_effect(npc, COMBO_STUN);
    }
}

/// The end of Blade Protocol's combo: the death, the experience and the perks of the other finishers.
pub(in crate::mechanics) fn finish_with_blades(player: &Handle, weapon: &Handle, npc: &Handle, at: [f32; 3], way: [f32; 3]) {
    let flash = with_core(|c| c.levels[PerkId::FlashOfSteel as usize] >= 1);
    finishers::finish_combo(player, weapon, npc, at.map(f64::from), way.map(f64::from), flash);
}

pub(in crate::mechanics) fn sound_on(npc: &Handle, event: &str) {
    play_sound_on(npc, event);
}

/// True while a Savage Sling grab or Pounce dash is actively running (lock-free atomic!).
#[inline]
pub(in crate::mechanics) fn finisher_action_active() -> bool {
    finishers::action_active()
}

/// #27 Flash of Steel active check (lock-free atomic!).
#[inline]
pub(super) fn flash_of_steel_active(now: f64) -> bool {
    finishers::flash_of_steel_active(now)
}

/// Called by `dev_cmd.rs` (`vrperks [status|perf|perf reset|enable 0|1|grant_all|finisher ...|bolt ...|cover ...|quake ...]`).
pub(in crate::mechanics) fn dev(arg: &str) -> String {
    let arg = arg.trim();
    if arg.is_empty() || arg == "status" {
        let core_desc = with_core(|c| {
            let bought: Vec<&str> = (0..PERK_COUNT)
                .filter(|&i| c.levels[i] > 0)
                .map(|i| PERK_ENUM_NAMES[i])
                .collect();
            format!(
                "perks={} class={:?} evo={:?} cyber={} stam={:.0}% combat={} reloadMult={:.2} seat0.86={:.2} autoRack={} meleeCd={:.2} meleeDmg={:.2} skull={:.2} [{}]",
                bought.len(),
                c.last_weapon_class,
                c.last_weapon_evo,
                c.last_weapon_cyber,
                c.last_stamina_pct * 100.0,
                c.last_combat,
                f32::from_bits(RELOAD_SPEED_MULT_BITS.load(Ordering::Relaxed)),
                magwell_seat_frac(0.86),
                auto_rack_on_move(),
                melee_cooldown_mult(),
                melee_speed_damage_mult(),
                skullcracker_quickmelee_mult(),
                bought.join(",")
            )
        });
        format!(
            "{core_desc} | {} | {} | {} | {}",
            shooting::dev_status(),
            bolt::dev_status(),
            reload_cover::dev_status(),
            finishers::dev_status()
        )
    } else if arg == "perf" {
        with_core(|c| c.perf.format_report())
    } else if arg == "perf reset" {
        with_core(|c| c.perf.reset());
        "vrperks perf reset".into()
    } else if let Some(rest) = arg.strip_prefix("enable") {
        let val = rest.trim();
        let on = if val == "0" || val.eq_ignore_ascii_case("off") || val.eq_ignore_ascii_case("false") { 0 } else { 1 };
        CyberpunkVR_VrPerksEnable.store(on, Ordering::Relaxed);
        format!("CyberpunkVR_VrPerksEnable={on}")
    } else if arg == "grant_all" {
        let player = super::belt::player();
        let data = rt::static_obj("PlayerDevelopmentSystem", "GetData", &[A::H(&player)]);
        if data.is_null() {
            return "no PlayerDevelopmentData".into();
        }
        // 1. Raise all 5 core attributes to 20 so every tier (Rookie/Pro/Expert/Master) is unlocked.
        for attr in ["Strength", "Reflexes", "TechnicalAbility", "Intelligence", "Cool"] {
            let st = r::ev("gamedataStatType", attr);
            rt::call(&data, "SetAttribute", &[A::N(st), A::N(20.0)]);
        }
        // 2. Buy all prerequisite branch milestones & tree perks in ascending tier order (up to 8 passes).
        let mut granted = 0usize;
        for _pass in 0..8 {
            let mut pass_added = 0usize;
            for attr in ["Strength", "Reflexes", "TechnicalAbility", "Intelligence", "Cool", "Espionage"] {
                let aty = super::menu_gpdata::stat(attr);
                let perks = super::menu_gpdata::perks(aty);
                for pk in perks {
                    let mut cur = rt::num(&data, "IsNewPerkBought", &[A::N(pk.ty)]).unwrap_or(0.0);
                    while cur < pk.max {
                        let before = cur;
                        rt::call(&data, "BuyNewPerk", &[A::N(pk.ty), A::B(true)]);
                        cur = rt::num(&data, "IsNewPerkBought", &[A::N(pk.ty)]).unwrap_or(0.0);
                        if cur <= before {
                            break;
                        }
                        granted += 1;
                        pass_added += 1;
                    }
                }
            }
            if pass_added == 0 {
                break;
            }
        }
        invalidate();
        let tracked = with_core(|c| {
            refresh_perks(c, &player);
            c.levels.iter().filter(|&&l| l > 0).count()
        });
        format!("granted {granted} perk ranks; tracked={tracked}/{PERK_COUNT}")
    } else if let Some(rest) = arg.strip_prefix("menu_perk") {
        let mut parts = rest.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some(attr), Some(perk)) => super::menu_main::dev_focus_perk(attr, perk),
            _ => "usage: vrperks menu_perk <Attr> <PerkEnum>".into(),
        }
    } else if let Some(rest) = arg.strip_prefix("finisher") {
        finishers::dev(rest.trim())
    } else if let Some(rest) = arg.strip_prefix("bolt") {
        bolt::dev(rest.trim())
    } else if let Some(rest) = arg.strip_prefix("cover") {
        reload_cover::dev(rest.trim())
    } else if let Some(rest) = arg.strip_prefix("quake") {
        melee_perks::dev(rest.trim())
    } else {
        "vrperks [status|perf|perf reset|enable 0|1|grant_all|finisher ...|bolt ...|cover ...|quake ...]".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perk_enum_table_matches_count_and_is_unique() {
        assert_eq!(PERK_ENUM_NAMES.len(), PERK_COUNT);
        let mut seen = std::collections::HashSet::new();
        for name in PERK_ENUM_NAMES {
            assert!(seen.insert(name), "duplicate perk enum name: {name}");
        }
    }

    #[test]
    fn early_magwell_snap_scales_monotonically_and_clamps() {
        RELOAD_SPEED_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
        assert!((magwell_seat_frac(0.86) - 0.86).abs() < 1e-6);

        RELOAD_SPEED_MULT_BITS.store(1.5f32.to_bits(), Ordering::Relaxed);
        let s15 = magwell_seat_frac(0.86);
        assert!(s15 < 0.70 && s15 > 0.50, "expected earlier snap at 1.5x, got {s15}");

        RELOAD_SPEED_MULT_BITS.store(2.8f32.to_bits(), Ordering::Relaxed);
        let s28 = magwell_seat_frac(0.86);
        assert!(s28 >= 0.42 && s28 < s15, "expected clamped early snap at 2.8x, got {s28}");

        RELOAD_SPEED_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    }
}
