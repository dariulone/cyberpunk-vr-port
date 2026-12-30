//! VR Finishers 2.0 (#13 Savage Sling, #26 Bladerunner, #34 Live Wire, #50 Act of Mercy) +
//! #49 Pounce (NO vignette, NO hard horizon, NO camera rotation!) + #27 Flash of Steel + #28 Opportunist.
//!
//! 100% Native enemy diegetic cues (ZERO custom inkHUDLayer widgets, ZERO screen_point head-turn jitter!):
//! 1. Pure-geometric 5-state 3D chest marker (`vrport\ui\vr_finisher_marker.ent`, `MARKER_SCALE = 0.50`,
//!    `hud_markers_notxaa.mt`) glued directly to the eligible enemy's live `Chest` bone.
//! 2. Native Kenney controller hint (`vrFinisherHint` injected directly into Cyberpunk's own
//!    `base\gameplay\gui\widgets\mappins\stealth\stealth_default_mappin.inkwidget`, sitting directly above
//!    the enemy's red overhead arrow `objectMarker` on the exact same stereo-lifted enemy mappin layer!).
//!
//! Strike VR finishers open a 4.0 s interactive execution window with gentle slow-mo (0.50x), directional
//! native `ForcedHitReactionEvent` stagger animations matching each strike's travel vector, free follow-up
//! slashing/dismemberment, and a clean on-spot collapse (no ragdoll launch into orbit).

use super::{
    apply_status_effect, cname, enemy_search_filter, fast_is_a, fast_is_friendly,
    fast_part_component, play_sound_on, remove_status_effect, set_time_dilation, tdb_id,
    unset_time_dilation, PerkId, VrPerkContext, WeaponClass, V3,
};
use super::super::lobby_ink as ink;
use super::super::lobby_rtti::{self as rt, Val, A};
use super::super::lobby_spawn::{add, cross, dot, mul, norm, quat_from_basis, sub};
use super::super::menu_rt as r;
use crate::script_call::{self as sc, Value};
use crate::script_hooks::Call;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const MARKER_ENT: &str = "vrport\\ui\\vr_finisher_marker.ent";
const MARKER_PARTS: [&str; 5] = [
    "strike_ready",
    "strike_armed",
    "grab_ready",
    "grab_held",
    "pounce_ready",
];
const MARKER_IDLE_DESPAWN_SECS: f64 = 25.0;
const HEAD_HINT_OFFSET_Z: f64 = 0.24;

const SCAN_INTERVAL_LOCKED: f64 = 0.20; // 5 Hz rescan when already locked on a live eligible target
const SCAN_INTERVAL_COMBAT: f64 = 0.10; // 10 Hz search in combat / dev_force when no target locked yet
const SCAN_INTERVAL_IDLE: f64 = 1.00;   // 1 Hz out of combat
const STRIKE_RANGE: f64 = 3.6;
const SLING_GRAB_RANGE: f64 = 1.85;
const SLING_RELEASE_THRESH: f32 = 0.35;
const SLING_FAST_SWING_SINGLE_RELEASE: f64 = 1.8;
const SLING_MIN_THROW_SPEED: f64 = 1.15; // below this on grip release -> gentle native ForceDropBody at feet!
const SLING_HISTORY_WINDOW: f64 = 0.22; // matches belt_grenade.rs 0.20 s peak-with-neighbours window (+ small margin)
const POUNCE_MIN_RANGE: f64 = 1.0;
const POUNCE_MAX_RANGE: f64 = 10.5;
const POUNCE_STANDOFF: f64 = 0.25;
const POUNCE_WALL_CLEARANCE: f64 = 0.26;
const POUNCE_DASH_DUR: f64 = 0.14;
const POUNCE_SLOWMO_DUR: f64 = 0.40;
const EXEC_WINDOW_SECS: f64 = 4.0;      // 4.0 s free-slashing execution window before enemy collapses
const EXEC_DECAP_TAIL_SECS: f64 = 0.28; // short collapse delay after decapitating mid-window
const EXEC_SLOWMO_SCALE: f64 = 0.50;    // gentle 50% time dilation during execution window
const FLASH_OF_STEEL_DUR: f64 = 6.0;
pub(super) const MIN_STRIKE_FINISHER_SPEED: f64 = 1.5;

// Lock-free flags eliminating redundant `FIN.lock()` acquisitions every frame.
static VR_HANDLES_FINISHER: AtomicBool = AtomicBool::new(false);
static ACTION_ACTIVE: AtomicBool = AtomicBool::new(false);
static FLASH_OF_STEEL_ACTIVE: AtomicBool = AtomicBool::new(false);
static PENDING_ASYNC: AtomicBool = AtomicBool::new(false);
static HAS_ACTIVE_CUE: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_NATIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_EXEC_TID: AtomicU64 = AtomicU64::new(0);
static SLING_NATIVE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SLING_RELEASE_THROW: AtomicBool = AtomicBool::new(false);
static SLING_FORCE_DROP: AtomicBool = AtomicBool::new(false);
static SLING_THROW_ARMED: AtomicBool = AtomicBool::new(false);
static SLING_THROW_EXIT_TICKS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinisherKind {
    Bladerunner, // #26 Blade / Mantis
    SavageSling, // #13 Blunt / Gorilla / Fists
    LiveWire,    // #34 Monowire
    ActOfMercy,  // #50 Knife / Axe
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum CueMode {
    StrikeReady = 0,
    StrikeArmed = 1,
    GrabReady = 2,
    #[allow(dead_code)]
    GrabHeld = 3,
    PounceReady = 4,
}

#[derive(Clone)]
struct EligibleTarget {
    eid: u64,
    handle: WeakHandle,
    slot_comp: WeakHandle,
    kind: FinisherKind,
    world_pos: V3,
    chest_pos: V3,
    head_pos: V3,
    dist: f64,
    pounce_only: bool,
}

#[derive(Clone, Copy)]
struct TwoHandSample {
    t: f64,
    pos_model: V3,
    ema_vel: V3,
}

/// Active native two-grip #13 Savage Sling carry (`CarriedObject` `PickUp -> Aim -> Throw` state machine).
struct NativeSlingHold {
    eid: u64,
    target: WeakHandle,
    started: f64,
    seen_mounted: bool,
    desc_bound: bool,
    release_requested_at: Option<f64>,
    prev_pos_model: Option<V3>,
    ema_vel: V3,
    samples: VecDeque<TwoHandSample>,
}

/// Captured physical VR two-hand swing throw payload consumed by `ThrowEvents::OnExit`.
struct ArmedSlingThrow {
    eid: u64,
    target: WeakHandle,
    origin: V3,
    dir: V3,
    impulse: f64,
    swing_speed: f64,
    vanilla_min: f64,
    vanilla_max: f64,
}

struct PounceDash {
    start: V3,
    dest: V3,
    orig_target: V3,
    target: WeakHandle,
    yaw: f32,
    elapsed: f64,
}

struct DeferredImpulse {
    target: WeakHandle,
    at: [f32; 4],
    impulse: [f32; 4],
    radius: f32,
    frames_left: u8,
}

/// Confirmed native hit from `DamageSystem::SendDamageEvents` awaiting immediate handling
/// right after `SendDamageEvents` unwinds (in `ScriptedPuppet::OnDamageReceived` or next tick).
struct PendingNativeFinisher {
    tid: u64,
    target: WeakHandle,
    weapon: WeakHandle,
    kind: FinisherKind,
    hit_pos: V3,
    hit_dir: V3,
    shape_name: Option<String>,
    speed: f64,
    hand_mask: i32,
    has_flash: bool,
    thrown: bool,
    is_followup: bool,
    queued_at: f64,
}

/// Active 4.0 s interactive VR finisher execution window: enemy stays upright & staggered under gentle
/// slow-mo (0.50x) so the player can freely slash & dismember from any angle before natural collapse.
struct ActiveExecution {
    tid: u64,
    target: WeakHandle,
    weapon: WeakHandle,
    kind: FinisherKind,
    ends_at: f64,
    hand_mask: i32,
    slashes: u32,
    anchor_pos: V3,
    dismembered_parts: Vec<&'static str>,
    last_hit_pos: V3,
    last_hit_dir: V3,
    last_shape: Option<String>,
}

/// Pure-geometric 5-state chest marker entity (`vrport\ui\vr_finisher_marker.ent`).
#[derive(Default)]
struct ChestMarker {
    id: Option<u64>,
    entity: Handle,
    comps: Option<[Handle; 5]>,
    active_part: Option<usize>,
    active_pulse: bool,
    visible: bool,
    hidden_since: f64,
    spawned_at: f64,
    last_alive_check: f64,
}

/// Native enemy stealth-mappin hint (`vrFinisherHint` child inside `stealth_default_mappin.inkwidget`).
/// Sits directly above the enemy's red overhead arrow (`objectMarker`) on the exact same stereo-lifted mappin layer —
/// ZERO head-turn jitter and ZERO per-frame VM calls while steady!
#[derive(Default)]
struct MappinHintCue {
    active_eid: Option<u64>,
    ctrl: WeakHandle,
    root: WeakHandle,
    icon1: WeakHandle,
    plus: WeakHandle,
    plus_h: WeakHandle,
    plus_v: WeakHandle,
    icon2: WeakHandle,
    last_mode: Option<(CueMode, bool)>,
    visible: bool,
}

#[derive(Default)]
struct CueVisual {
    chest: ChestMarker,
    hint: MappinHintCue,
}

struct FinisherState {
    clock: f64,
    scan_timer: f64,
    target: Option<EligibleTarget>,
    stealth_mappins: HashMap<u64, WeakHandle>,
    last_announced_eid: u64,
    completed: HashMap<u64, f64>,
    active_exec: Option<ActiveExecution>,
    exec_slowmo_on: bool,
    sling: Option<NativeSlingHold>,
    armed_throw: Option<ArmedSlingThrow>,
    last_thrown: Option<(u64, WeakHandle, V3, V3)>, // (eid, npc, launch_pos, launch_dir)
    pounce_dash: Option<PounceDash>,
    pounce_slowmo_until: f64,
    pounce_slowmo_on: bool,
    flash_of_steel_until: f64,
    deferred_impulses: Vec<DeferredImpulse>,
    pending_native: Vec<PendingNativeFinisher>,
    cue: CueVisual,
    prev_pounce_chord: bool,
    prev_both_grips: bool,
    prev_hand_pos: Option<V3>,
    executions: u32,
    slings_thrown: u32,
    pounces: u32,
    /// Dev override to treat nearby hostile NPCs as finisher-ready during automated simulator demos.
    dev_force_eligible: bool,
}

// SAFETY: all Handle/WeakHandle values are created and accessed exclusively on the game's main thread.
unsafe impl Send for FinisherState {}

impl Default for FinisherState {
    fn default() -> Self {
        Self {
            clock: 0.0,
            scan_timer: 0.0,
            target: None,
            stealth_mappins: HashMap::new(),
            last_announced_eid: 0,
            completed: HashMap::new(),
            active_exec: None,
            exec_slowmo_on: false,
            sling: None,
            armed_throw: None,
            last_thrown: None,
            pounce_dash: None,
            pounce_slowmo_until: -10.0,
            pounce_slowmo_on: false,
            flash_of_steel_until: -10.0,
            deferred_impulses: Vec::new(),
            pending_native: Vec::new(),
            cue: CueVisual::default(),
            prev_pounce_chord: false,
            prev_both_grips: false,
            prev_hand_pos: None,
            executions: 0,
            slings_thrown: 0,
            pounces: 0,
            dev_force_eligible: false,
        }
    }
}

static FIN: Mutex<Option<FinisherState>> = Mutex::new(None);

fn with_fin<T>(f: impl FnOnce(&mut FinisherState) -> T) -> T {
    let mut g = FIN.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(FinisherState::default);
    f(s)
}

#[inline]
fn sync_async_flags(s: &FinisherState, now: f64) {
    let act = s.sling.is_some() || s.pounce_dash.is_some();
    if ACTION_ACTIVE.load(Ordering::Relaxed) != act {
        ACTION_ACTIVE.store(act, Ordering::Relaxed);
    }
    let fos = now < s.flash_of_steel_until;
    if FLASH_OF_STEEL_ACTIVE.load(Ordering::Relaxed) != fos {
        FLASH_OF_STEEL_ACTIVE.store(fos, Ordering::Relaxed);
    }
    let pend = !s.deferred_impulses.is_empty()
        || !s.pending_native.is_empty()
        || s.armed_throw.is_some()
        || s.active_exec.is_some()
        || s.exec_slowmo_on
        || s.pounce_slowmo_on
        || s.sling.is_some()
        || s.pounce_dash.is_some()
        || fos;
    if PENDING_ASYNC.load(Ordering::Relaxed) != pend {
        PENDING_ASYNC.store(pend, Ordering::Relaxed);
    }
    let has_pn = !s.pending_native.is_empty();
    if HAS_PENDING_NATIVE.load(Ordering::Relaxed) != has_pn {
        HAS_PENDING_NATIVE.store(has_pn, Ordering::Relaxed);
    }
    let exec_tid = s.active_exec.as_ref().map_or(0, |e| e.tid);
    let prev_tid = ACTIVE_EXEC_TID.swap(exec_tid, Ordering::Relaxed);
    if prev_tid != exec_tid {
        if prev_tid != 0 {
            super::super::blade_protocol::register_finisher_execution(prev_tid, false);
        }
        if exec_tid != 0 {
            super::super::blade_protocol::register_finisher_execution(exec_tid, true);
        }
    }
    let cue_live = s.cue.chest.id.is_some() || s.cue.hint.visible || s.target.is_some();
    if HAS_ACTIVE_CUE.load(Ordering::Relaxed) != cue_live {
        HAS_ACTIVE_CUE.store(cue_live, Ordering::Relaxed);
    }
}

#[inline]
fn dist3(a: V3, b: V3) -> f64 {
    let d = sub(a, b);
    dot(d, d).sqrt()
}

fn npc_world_pos(npc: &Handle) -> Option<V3> {
    let p = super::super::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]).ok()?;
    Some([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
}

/// Resolve an NPC's skeleton/hit slot component once (CDPR's exact spelling `GetHitRepresantationSlotComponent` first).
fn npc_slot_component(npc: &Handle) -> Handle {
    for getter in ["GetHitRepresantationSlotComponent", "GetSlotComponent"] {
        let comp = super::super::belt::h(npc, getter, &[]);
        if !comp.is_null() {
            return comp;
        }
    }
    Handle::null()
}

/// Resolve live enemy `Chest` & `Head` bone world positions (with smooth fallback to root offsets).
fn resolve_npc_bones(npc: &Handle, slot_comp: &Handle, wp: V3) -> (V3, V3) {
    let chest = if !slot_comp.is_null() {
        super::super::reload_core::slot_world(slot_comp, "Chest")
            .or_else(|| super::super::reload_core::slot_world(slot_comp, "ChestLeft"))
            .map(|(p, _)| p)
            .filter(|p| dist3(*p, wp) < 2.8)
    } else {
        None
    }
    .unwrap_or([wp[0], wp[1], wp[2] + 1.24]);

    let head = if !slot_comp.is_null() {
        super::super::reload_core::slot_world(slot_comp, "Head")
            .map(|(p, _)| [p[0], p[1], p[2] + HEAD_HINT_OFFSET_Z])
            .filter(|p| dist3(*p, wp) < 3.4)
    } else {
        None
    }
    .unwrap_or([wp[0], wp[1], wp[2] + 1.92]);

    let _ = npc;
    (chest, head)
}

/// Fast enemy-only NPC scan using `TargetingSet::Visible` + `TSF_EnemyNPC` (skips crowd pedestrians!)
/// and zero-alloc `fast_part_component`, deduplicated by entity pointer.
fn scan_enemy_npcs(player: &Handle, max_range: f64) -> Vec<Handle> {
    let targeting = super::super::game_system("GetTargetingSystem");
    if targeting.is_null() {
        return Vec::new();
    }
    let Some(mut qs) = r::new_struct("TargetSearchQuery") else {
        return Vec::new();
    };
    let qv = r::val(&qs);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Visible"));
    r::set(&qv, "maxDistance", max_range);
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if let (Some(filter), Some(sf)) = (enemy_search_filter(), qv.f("searchFilter")) {
        // SAFETY: same RTTI filter type returned by `TSF_EnemyNPC` / `TSF_NPC`.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let Some((_, outs)) = rt::call_outs(
        &targeting,
        "GetTargetParts",
        &[A::H(player), A::P(qs.as_mut_ptr().cast_const().cast())],
        1,
    ) else {
        return Vec::new();
    };
    let Some(parts) = outs.first() else {
        return Vec::new();
    };
    let mut seen: Vec<usize> = Vec::with_capacity(8);
    let mut out: Vec<Handle> = Vec::with_capacity(8);
    for part in r::items(&Val::of(parts)) {
        let comp = fast_part_component(part.ptr.cast_const());
        if comp.is_null() {
            continue;
        }
        let npc = super::super::belt::h(&comp, "GetEntity", &[]);
        let ptr = npc.instance as usize;
        if ptr == 0 || seen.contains(&ptr) {
            continue;
        }
        seen.push(ptr);
        out.push(npc);
    }
    out
}

/// Read live VR eye world position & gaze forward lock-free from `cvr-rig` (zero VM calls!).
fn eye_world_pose() -> Option<(V3, V3)> {
    // SAFETY: reads published per-frame VR view pose.
    let wp = unsafe { cvr_rig::vrik::hand_body::view_world_pos() };
    if wp[3] > 0.5 {
        let q = unsafe { cvr_rig::vrik::hand_body::view_world_rot() };
        let (qx, qy, qz, qw) = (f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3]));
        let fx = 2.0 * (qx * qy - qw * qz);
        let fy = 1.0 - 2.0 * (qx * qx + qz * qz);
        let fz = 2.0 * (qy * qz + qw * qx);
        return Some(([f64::from(wp[0]), f64::from(wp[1]), f64::from(wp[2])], norm([fx, fy, fz])));
    }
    super::super::view::camera_axes().ok().flatten().map(|(o, f, _)| (o, norm(f)))
}

fn hand_world_pos(ctx: &VrPerkContext) -> Option<V3> {
    if !ctx.weapon.is_null() {
        if let Ok(p) = super::super::belt::m::<[f32; 4]>(&ctx.weapon, "GetWorldPosition", &[]) {
            return Some([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]);
        }
    }
    let pp = npc_world_pos(&ctx.player)?;
    let pf = super::super::belt::m::<[f32; 4]>(&ctx.player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
    Some([pp[0] + f64::from(pf[0]) * 0.45, pp[1] + f64::from(pf[1]) * 0.45, pp[2] + 1.25])
}

/// Which VR finisher kind applies for the currently equipped weapon + owned perks.
fn active_finisher_kind(ctx: &VrPerkContext) -> Option<FinisherKind> {
    match ctx.weapon_class {
        WeaponClass::Blade if ctx.has(PerkId::Bladerunner, 3) => Some(FinisherKind::Bladerunner),
        WeaponClass::Blunt if ctx.has(PerkId::SavageSling, 1) => Some(FinisherKind::SavageSling),
        WeaponClass::Monowire if ctx.has(PerkId::LiveWire, 1) => Some(FinisherKind::LiveWire),
        WeaponClass::Throwable if ctx.has(PerkId::ActOfMercy, 1) => Some(FinisherKind::ActOfMercy),
        WeaponClass::None if ctx.has(PerkId::SavageSling, 1) => Some(FinisherKind::SavageSling),
        _ => None,
    }
}

/// Cached `gamedataNPCType` integer values for `Human` and `Android` (zero `enum_name` heap String allocs!).
fn is_humanoid_npc(npc: &Handle) -> bool {
    static HUMANOID_IDS: OnceLock<(i32, i32)> = OnceLock::new();
    let &(human, android) = HUMANOID_IDS.get_or_init(|| {
        (
            sc::enum_value("gamedataNPCType", "Human").unwrap_or(0) as i32,
            sc::enum_value("gamedataNPCType", "Android").unwrap_or(-1) as i32,
        )
    });
    let ty = super::super::belt::m::<i32>(npc, "GetNPCType", &[]).unwrap_or(human);
    ty == human || ty == android
}

/// Exact vanilla finisher eligibility check ordered cheapest/highest-rejection FIRST:
/// 1. `fast_is_a(NPCPuppet)` (~5 ns, zero VM)
/// 2. `IsDead` / `IsCrowd` / `IsInFinisherHealthThreshold` (eliminates 98%+ of healthy/crowd NPCs immediately!)
/// 3. `IsActive` / `IsFriendlyTowardsPlayer` / `IsRagdolling` / `IsBoss` / `IsMaxTac` / `BlockWorkspotFinishers`
/// 4. Humanoid `NPCType` (cached ints) + `!IsInKnockdown`.
fn is_npc_vr_finisher_eligible(player: &Handle, npc: &Handle, dev_force: bool) -> bool {
    if npc.is_null() || !fast_is_a(npc, "NPCPuppet") {
        return false;
    }
    if super::super::belt::m::<bool>(npc, "IsDead", &[]).unwrap_or(true)
        || super::super::belt::m::<bool>(npc, "IsCrowd", &[]).unwrap_or(true)
    {
        return false;
    }
    if !dev_force {
        // Exact native game check — honors #28 Opportunist, #49 Pounce stacks, #34 Live Wire quickhack queues!
        // Placed BEFORE boss/type/knockdown queries because 95%+ of live combat enemies are above threshold!
        if !super::super::belt::m::<bool>(npc, "IsInFinisherHealthThreshold", &[Value::Handle(player)]).unwrap_or(false) {
            return false;
        }
    }
    if !super::super::belt::m::<bool>(npc, "IsActive", &[]).unwrap_or(false)
        || fast_is_friendly(npc)
        || super::super::belt::m::<bool>(npc, "IsRagdolling", &[]).unwrap_or(false)
        || super::super::belt::m::<bool>(npc, "IsBoss", &[]).unwrap_or(false)
        || super::super::belt::m::<bool>(npc, "IsMaxTac", &[]).unwrap_or(false)
        || super::super::belt::m::<bool>(npc, "BlockWorkspotFinishers", &[]).unwrap_or(false)
    {
        return false;
    }
    if !is_humanoid_npc(npc) {
        return false;
    }
    let reaction = super::super::belt::h(npc, "GetHitReactionComponent", &[]);
    if !reaction.is_null() && super::super::belt::m::<bool>(&reaction, "IsInKnockdown", &[]).unwrap_or(false) {
        return false;
    }
    true
}

/// Targeted suppression hook (`NewPerkFinisherCondition::Test`): suppresses vanilla workspot camera-takeover
/// ONLY when our VR Finisher owns this exact weapon + perk + non-boss NPC.
pub(super) fn on_vanilla_finisher_condition(call: &mut Call) {
    if VR_HANDLES_FINISHER.load(Ordering::Relaxed) {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

// ------------------------------------------------------------------ Unified Atomic Finisher Completion
/// Map a native REDengine `gameShapeData.hitShapeName` (from `hitRepresentationResult.hitShapes`)
/// directly to the exact `gameDismBodyPart` enum name so dismemberment matches the real physical impact.
fn dismember_part_from_shape(shape_name: &str) -> Option<&'static str> {
    let s = shape_name.trim();
    if s.is_empty() {
        return None;
    }
    let lo = s.to_ascii_lowercase();
    if lo.contains("head") || lo.contains("neck") || lo.contains("jaw") || lo.contains("face") {
        Some("HEAD")
    } else if lo.contains("left") && (lo.contains("arm") || lo.contains("shoulder") || lo.contains("hand") || lo.contains("elbow")) {
        Some("LEFT_ARM")
    } else if lo.contains("right") && (lo.contains("arm") || lo.contains("shoulder") || lo.contains("hand") || lo.contains("elbow")) {
        Some("RIGHT_ARM")
    } else if lo.contains("left") && (lo.contains("leg") || lo.contains("thigh") || lo.contains("calf") || lo.contains("foot") || lo.contains("knee")) {
        Some("LEFT_LEG")
    } else if lo.contains("right") && (lo.contains("leg") || lo.contains("thigh") || lo.contains("calf") || lo.contains("foot") || lo.contains("knee")) {
        Some("RIGHT_LEG")
    } else if lo.contains("chest") || lo.contains("torso") || lo.contains("abdomen") || lo.contains("spine") || lo.contains("pelvis") || lo.contains("belly") {
        Some("BODY")
    } else {
        None
    }
}

fn compute_dismemberment(
    kind: FinisherKind,
    shape_name: Option<&str>,
    hit_pos: V3,
    npc_pos: V3,
    head_z: Option<f64>,
    chest_z: Option<f64>,
    swing_dir: V3,
    npc_fwd: V3,
) -> Option<(&'static str, &'static str)> {
    let wound = match kind {
        FinisherKind::Bladerunner | FinisherKind::LiveWire | FinisherKind::ActOfMercy => "CLEAN",
        FinisherKind::SavageSling => "COARSE",
    };
    if let Some(part) = shape_name.and_then(dismember_part_from_shape) {
        return Some((part, wound));
    }
    let head_cut_z = head_z.map(|hz| hz - 0.24).unwrap_or(npc_pos[2] + 1.38);
    if hit_pos[2] >= head_cut_z {
        return Some(("HEAD", wound));
    }
    let npc_right = [npc_fwd[1], -npc_fwd[0], 0.0];
    let lat = dot(swing_dir, npc_right);
    let arm_min_z = chest_z.map(|cz| cz - 0.28).unwrap_or(npc_pos[2] + 0.95);
    if hit_pos[2] >= arm_min_z {
        if lat > 0.35 {
            return Some(("RIGHT_ARM", wound));
        } else if lat < -0.35 {
            return Some(("LEFT_ARM", wound));
        }
    }
    Some(("BODY", wound))
}

fn queue_ragdoll_with_deferred_impulse(s: &mut FinisherState, target: &Handle, hit_pos: V3, impulse: V3, radius: f32) {
    if let Some(ev) = rt::global_call("CreateForceRagdollEvent", &[A::Name(cname("vr_finisher"))]) {
        let h = Val::of(&ev).handle();
        if !h.is_null() {
            rt::call(target, "QueueEvent", &[A::H(&h)]);
        }
    }
    s.deferred_impulses.push(DeferredImpulse {
        target: WeakHandle::from_handle(target),
        at: [hit_pos[0] as f32, hit_pos[1] as f32, hit_pos[2] as f32, 1.0],
        impulse: [impulse[0] as f32, impulse[1] as f32, impulse[2] as f32, 0.0],
        radius,
        frames_left: 2,
    });
}

fn body_part_for_reaction(shape_name: Option<&str>, hit_pos: V3, npc_pos: V3, head_z: Option<f64>, chest_z: Option<f64>) -> i32 {
    if let Some(part) = shape_name.and_then(dismember_part_from_shape) {
        return match part {
            "HEAD" => 1,
            "LEFT_ARM" => 2,
            "RIGHT_ARM" => 3,
            "LEFT_LEG" => 5,
            "RIGHT_LEG" => 6,
            _ => 4,
        };
    }
    let head_cut_z = head_z.map(|hz| hz - 0.24).unwrap_or(npc_pos[2] + 1.38);
    if hit_pos[2] >= head_cut_z {
        1
    } else if hit_pos[2] >= chest_z.map(|cz| cz - 0.35).unwrap_or(npc_pos[2] + 0.90) {
        4
    } else {
        5
    }
}

/// Read concise live posture/health/drift diagnostics for an NPC inside the execution window (logs/dev_status only).
fn exec_target_diag(npc: &Handle, anchor_pos: Option<V3>) -> String {
    if npc.is_null() {
        return String::from("null");
    }
    let tid = super::super::frame_entity_id(npc).unwrap_or(0);
    let dead = super::super::belt::m::<bool>(npc, "IsDead", &[]).unwrap_or(false);
    let defeated = super::super::belt::m::<bool>(npc, "IsDefeated", &[]).unwrap_or(false);
    let ragdoll = super::super::belt::m::<bool>(npc, "IsRagdolling", &[]).unwrap_or(false);
    let hrc = r::o(npc, "GetHitReactionComponent", &[]);
    let kd = !hrc.is_null() && r::b(&hrc, "IsInKnockdown", &[]);
    let hp_pct = {
        let pools = super::super::game_system("GetStatPoolsSystem");
        if !pools.is_null() && tid != 0 {
            let sid = [tid, 0u64];
            rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(r::ev("gamedataStatPoolType", "Health")), A::B(true)])
                .unwrap_or(-1.0)
        } else {
            -1.0
        }
    };
    let pos_opt = npc_world_pos(npc);
    let drift = match (pos_opt, anchor_pos) {
        (Some(p), Some(a)) => ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt(),
        _ => 0.0,
    };
    let head_dz = {
        let slot_comp = npc_slot_component(npc);
        let head_z = if !slot_comp.is_null() {
            super::super::reload_core::slot_world(&slot_comp, "Head").map(|(p, _)| p[2])
        } else {
            None
        };
        match (head_z, pos_opt) {
            (Some(hz), Some(p)) => hz - p[2],
            _ => -1.0,
        }
    };
    format!("hp={hp_pct:.0}% headDz={head_dz:.2}m drift={drift:.2}m dead={dead} def={defeated} kd={kd} rag={ragdoll}")
}

/// Trigger an IN-PLACE additive directional `Twitch` hit reaction (`hitType = 1`, `AnimFeature_HitReactionsData`)
/// directly on top of the standing stunned pose — enemy stays planted on their exact spot (ZERO backward stagger
/// step-back!) while head/shoulders/torso whip sharply in the exact strike direction (`dir_code 1..4`).
fn play_directional_hit_reaction(
    target: &Handle,
    kind: FinisherKind,
    shape_name: Option<&str>,
    hit_pos: V3,
    hit_dir: V3,
    slash_index: u32,
) -> i32 {
    let npc_pos = npc_world_pos(target).unwrap_or(hit_pos);
    let slot_comp = npc_slot_component(target);
    let (head_z, chest_z) = if !slot_comp.is_null() {
        (
            super::super::reload_core::slot_world(&slot_comp, "Head").map(|(p, _)| p[2]),
            super::super::reload_core::slot_world(&slot_comp, "Chest").map(|(p, _)| p[2]),
        )
    } else {
        (None, None)
    };
    let npc_fwd = super::super::belt::m::<[f32; 4]>(target, "GetWorldForward", &[])
        .map(|f| [f64::from(f[0]), f64::from(f[1]), 0.0])
        .unwrap_or([0.0, 1.0, 0.0]);
    let dir_code = super::super::melee::hit_direction_int(hit_dir, npc_fwd);
    let body_part = body_part_for_reaction(shape_name, hit_pos, npc_pos, head_z, chest_z);
    let hit_source = match kind {
        FinisherKind::SavageSling => 2, // EAIHitSource.MeleeBlunt
        _ => 1,                         // EAIHitSource.MeleeSharp
    };
    let anim_var = (slash_index % 3) as i32;
    super::super::melee::queue_inplace_twitch_reaction(
        target,
        2, // EAIHitIntensity.Heavy (crisp in-place directional flinch; Twitch never knocks down or steps back!)
        hit_source,
        body_part,
        dir_code,
        anim_var,
    );
    dir_code
}

fn request_dismember_part(target: &Handle, part_name: &str, wound_name: &str, hit_pos: V3) {
    super::super::blade_protocol::combat_guards::allow_cut(super::super::melee::entity_id(target));
    let hp4 = [hit_pos[0] as f32, hit_pos[1] as f32, hit_pos[2] as f32, 1.0];
    rt::static_call(
        "DismembermentComponent",
        "RequestDismemberment",
        &[
            A::H(target),
            A::N(r::ev("gameDismBodyPart", part_name)),
            A::N(r::ev("gameDismWoundType", wound_name)),
            A::P(hp4.as_ptr().cast()),
            A::B(true),
        ],
    );
}

/// Queue a native directional `ForcedDeathEvent` (`forceRagdoll = false`) so an enemy killed at the end
/// of the 4.0 s execution window (or by a thrown-knife finisher) plays Cyberpunk's natural directional
/// death-collapse animation right on the spot instead of freezing upright or launching into ragdoll orbit.
fn queue_natural_death_collapse(
    target: &Handle,
    kind: FinisherKind,
    shape_name: Option<&str>,
    hit_pos: V3,
    hit_dir: V3,
) {
    if target.is_null() {
        return;
    }
    let ev = ink::new("ForcedDeathEvent");
    if ev.is_null() {
        return;
    }
    let npc_pos = npc_world_pos(target).unwrap_or(hit_pos);
    let slot_comp = npc_slot_component(target);
    let (head_z, chest_z) = if !slot_comp.is_null() {
        (
            super::super::reload_core::slot_world(&slot_comp, "Head").map(|(p, _)| p[2]),
            super::super::reload_core::slot_world(&slot_comp, "Chest").map(|(p, _)| p[2]),
        )
    } else {
        (None, None)
    };
    let npc_fwd = super::super::belt::m::<[f32; 4]>(target, "GetWorldForward", &[])
        .map(|f| [f64::from(f[0]), f64::from(f[1]), 0.0])
        .unwrap_or([0.0, 1.0, 0.0]);
    let dir_code = super::super::melee::hit_direction_int(hit_dir, npc_fwd);
    let body_part = body_part_for_reaction(shape_name, hit_pos, npc_pos, head_z, chest_z);
    let hit_source = match kind {
        FinisherKind::SavageSling => 2, // EAIHitSource.MeleeBlunt
        _ => 1,                         // EAIHitSource.MeleeSharp
    };
    r::hset(&ev, "hitIntensity", 1.0); // EAIHitIntensity.Medium
    r::hset(&ev, "hitSource", f64::from(hit_source));
    r::hset(&ev, "hitBodyPart", f64::from(body_part));
    r::hset(&ev, "hitDirection", f64::from(dir_code));
    r::hset(&ev, "hitNpcMovementSpeed", 0.0);
    r::hset(&ev, "hitNpcMovementDirection", 0.0);
    if let Some(f) = rt::field(&ev, "forceRagdoll") {
        // SAFETY: forceRagdoll is a Bool field on ForcedDeathEvent.
        unsafe { *(f.ptr as *mut bool) = false };
    }
    rt::call(target, "QueueEvent", &[A::H(&ev)]);
}

#[allow(clippy::too_many_arguments)]
fn execute_atomic_finisher(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    real_hit: Option<&Handle>,
    shape_name: Option<&str>,
    kind: FinisherKind,
    hit_pos: V3,
    swing_dir: V3,
    ragdoll_impulse: Option<V3>,
    dismember: bool,
    hand_mask: i32,
    has_flash_of_steel: bool,
    now: f64,
    native_damage: f64,
) -> bool {
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 || player.is_null() || target.is_null() {
        return false;
    }

    let already = with_fin(|s| {
        s.completed.retain(|_, &mut t| now - t < 10.0);
        if s.completed.contains_key(&tid) {
            true
        } else {
            s.completed.insert(tid, now);
            false
        }
    });
    if already {
        return false;
    }

    // 1. Register finisher XP & native event.
    if let Some(hit) = real_hit {
        if !hit.is_null() {
            rt::static_call("RPGManager", "AwardExperienceFromDamage", &[A::H(hit), A::N(25.0)]);
        }
    } else {
        let fake_rec = r::so("TweakDBInterface", "GetAttackRecord", &[A::Name(tdb_id("Attacks.Finisher_Fake_Attack"))]);
        if !fake_rec.is_null() {
            if let Some(ctx_s) = r::new_struct("AttackInitContext") {
                let cv = r::val(&ctx_s);
                r::set_h(&cv, "record", &fake_rec);
                r::set_h(&cv, "instigator", player);
                r::set_h(&cv, "source", player);
                if !weapon.is_null() {
                    r::set_h(&cv, "weapon", weapon);
                }
                let fake_att = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx_s))]);
                if !fake_att.is_null() {
                    let evt = ink::new("gameHitEvent");
                    let data = ink::new("AttackData");
                    if !evt.is_null() && !data.is_null() {
                        let pos4 = [hit_pos[0] as f32, hit_pos[1] as f32, hit_pos[2] as f32, 1.0];
                        let dir = norm(swing_dir);
                        let dir4 = [dir[0] as f32, dir[1] as f32, dir[2] as f32, 0.0];
                        super::super::menu_main::set_handle_prop(&evt, "attackData", &data);
                        super::super::menu_main::set_handle_prop(&evt, "target", target);
                        if let Some(f) = rt::field(&evt, "hitPosition") {
                            // SAFETY: hitPosition is a Vector4.
                            unsafe { *(f.ptr as *mut [f32; 4]) = pos4 };
                        }
                        if let Some(f) = rt::field(&evt, "hitDirection") {
                            // SAFETY: hitDirection on gameHitEvent is a Vector4.
                            unsafe { *(f.ptr as *mut [f32; 4]) = dir4 };
                        }
                        rt::call(&data, "SetAttackDefinition", &[A::H(&fake_att)]);
                        rt::call(&data, "AddFlag", &[A::N(r::ev("hitFlag", "DealNoDamage")), A::Name(cname("Finisher"))]);
                        rt::call(&data, "AddFlag", &[A::N(r::ev("hitFlag", "FinisherTriggered")), A::Name(cname("Finisher"))]);
                        rt::call(&data, "SetSource", &[A::H(player)]);
                        rt::call(&data, "SetInstigator", &[A::H(player)]);
                        if !weapon.is_null() {
                            rt::call(&data, "SetWeapon", &[A::H(weapon)]);
                        }
                        let dmg_sys = super::super::game_system("GetDamageSystem");
                        if !dmg_sys.is_null() {
                            rt::call(&dmg_sys, "QueueHitEvent", &[A::H(&evt), A::H(target)]);
                        }
                        rt::static_call("RPGManager", "AwardExperienceFromDamage", &[A::H(&evt), A::N(25.0)]);
                    }
                }
            }
        }
    }

    // 2. Apply exact native finisher buffs
    apply_status_effect(player, "BaseStatusEffect.BlockFinisherStatusEffect");
    rt::static_call("FinisherEndEvents", "ApplyFinisherBuffs", &[A::H(player), A::B(true)]);

    // 3. Kill cleanly & request directional dismemberment (NO ragdoll launch unless explicitly requested, e.g. Savage Sling throw!)
    remove_status_effect(target, "BaseStatusEffect.NewPerkFinisherStun");
    super::super::melee::set_npc_knockdown_immunity(target, false);
    if !super::super::belt::m::<bool>(target, "IsDead", &[]).unwrap_or(false) {
        let skip_death_anim = ragdoll_impulse.is_some();
        rt::call(target, "Kill", &[A::H(player), A::B(skip_death_anim), A::B(false)]);
        if !skip_death_anim {
            queue_natural_death_collapse(target, kind, shape_name, hit_pos, swing_dir);
        }
    }

    let npc_pos = npc_world_pos(target).unwrap_or(hit_pos);
    let slot_comp = npc_slot_component(target);
    let (head_z, chest_z) = if !slot_comp.is_null() {
        let hz = super::super::reload_core::slot_world(&slot_comp, "Head").map(|(p, _)| p[2]);
        let cz = super::super::reload_core::slot_world(&slot_comp, "Chest").map(|(p, _)| p[2]);
        (hz, cz)
    } else {
        (None, None)
    };
    let npc_fwd = super::super::belt::m::<[f32; 4]>(target, "GetWorldForward", &[])
        .map(|f| [f64::from(f[0]), f64::from(f[1]), 0.0])
        .unwrap_or([0.0, 1.0, 0.0]);
    let mut dism_part: Option<&'static str> = None;
    if dismember {
        if let Some((part_name, wound_name)) = compute_dismemberment(kind, shape_name, hit_pos, npc_pos, head_z, chest_z, swing_dir, npc_fwd) {
            dism_part = Some(part_name);
            request_dismember_part(target, part_name, wound_name, hit_pos);
        }
    }

    // 4. First-person impact audio + haptic crescendo (ragdoll impulse ONLY for Savage Sling throws).
    let snd = match kind {
        FinisherKind::Bladerunner => "w_cyb_finisher_mantis01_hit_final",
        FinisherKind::LiveWire => "w_cyb_monowire_attack_heavy",
        FinisherKind::ActOfMercy => "w_melee_knife_hit_flesh_heavy",
        FinisherKind::SavageSling => "w_melee_blunt_hit_flesh_heavy",
    };
    play_sound_on(target, snd);
    cvr_rig::vrik::haptics::play_envelope(hand_mask, 10, [(0.85, 34.0), (0.28, 24.0), (0.90, 50.0)]);

    with_fin(|s| {
        if let Some(imp) = ragdoll_impulse {
            queue_ragdoll_with_deferred_impulse(s, target, hit_pos, imp, 1.15);
        }
        s.executions += 1;
        if s.pounce_slowmo_on {
            unset_time_dilation("VRPerk_Pounce");
            s.pounce_slowmo_on = false;
        }
        if has_flash_of_steel && kind == FinisherKind::Bladerunner {
            s.flash_of_steel_until = now + FLASH_OF_STEEL_DUR;
        }
        if s.target.as_ref().is_some_and(|t| t.eid == tid) {
            s.target = None;
        }
        sync_async_flags(s, now);
    });

    cvr_host::log!(
        "[vr_perks] {}VR finisher completed: kind={kind:?} target={tid:#x} shape={:?} dism={:?} hit_pos=({:.2},{:.2},{:.2}) dmg={native_damage:.1}\n",
        if real_hit.is_some() { "native " } else { "" },
        shape_name.unwrap_or("none"),
        dism_part.unwrap_or("none"),
        hit_pos[0],
        hit_pos[1],
        hit_pos[2]
    );
    true
}

/// First confirmed native strike with Trigger held: opens the 4.0 s interactive execution window
/// with gentle slow-mo (0.50x), directional native hit-reaction animation, and free follow-up slashing.
#[allow(clippy::too_many_arguments)]
fn start_execution_window(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    real_hit: Option<&Handle>,
    shape_name: Option<String>,
    kind: FinisherKind,
    hit_pos: V3,
    hit_dir: V3,
    hand_mask: i32,
    has_flash_of_steel: bool,
    now: f64,
    native_damage: f64,
) -> bool {
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 || player.is_null() || target.is_null() {
        return false;
    }
    let already = with_fin(|s| {
        s.completed.retain(|_, &mut t| now - t < 10.0);
        if s.completed.contains_key(&tid) || s.active_exec.is_some() {
            true
        } else {
            s.completed.insert(tid, now);
            false
        }
    });
    if already {
        return false;
    }

    // 1. Award finisher XP on the authentic native hit event & apply finisher buffs once.
    if let Some(hit) = real_hit {
        if !hit.is_null() {
            rt::static_call("RPGManager", "AwardExperienceFromDamage", &[A::H(hit), A::N(25.0)]);
        }
    }
    apply_status_effect(player, "BaseStatusEffect.BlockFinisherStatusEffect");
    rt::static_call("FinisherEndEvents", "ApplyFinisherBuffs", &[A::H(player), A::B(true)]);

    // 2. Keep enemy standing IN PLACE & helpless (immune to Knockdown, in-place standing stun + additive Twitch recoil!).
    let anchor_pos = npc_world_pos(target).unwrap_or(hit_pos);
    super::super::melee::set_npc_knockdown_immunity(target, true);
    apply_status_effect(target, "BaseStatusEffect.NewPerkFinisherStun");
    let dir_code = play_directional_hit_reaction(target, kind, shape_name.as_deref(), hit_pos, hit_dir, 0);
    let diag = exec_target_diag(target, Some(anchor_pos));

    let snd = match kind {
        FinisherKind::Bladerunner => "w_cyb_finisher_mantis01_hit_final",
        FinisherKind::LiveWire => "w_cyb_monowire_attack_heavy",
        FinisherKind::ActOfMercy => "w_melee_knife_hit_flesh_heavy",
        FinisherKind::SavageSling => "w_melee_blunt_hit_flesh_heavy",
    };
    play_sound_on(target, snd);
    cvr_rig::vrik::haptics::play_envelope(hand_mask, 10, [(0.82, 30.0), (0.35, 36.0), (0.0, 0.0)]);

    with_fin(|s| {
        if s.pounce_slowmo_on {
            unset_time_dilation("VRPerk_Pounce");
            s.pounce_slowmo_on = false;
        }
        set_time_dilation("VRPerk_FinisherSlow", EXEC_SLOWMO_SCALE);
        s.exec_slowmo_on = true;
        s.executions += 1;
        if has_flash_of_steel && kind == FinisherKind::Bladerunner {
            s.flash_of_steel_until = now + FLASH_OF_STEEL_DUR;
        }
        s.target = None;
        s.active_exec = Some(ActiveExecution {
            tid,
            target: WeakHandle::from_handle(target),
            weapon: WeakHandle::from_handle(weapon),
            kind,
            ends_at: now + EXEC_WINDOW_SECS,
            hand_mask,
            slashes: 1,
            anchor_pos,
            dismembered_parts: Vec::with_capacity(4),
            last_hit_pos: hit_pos,
            last_hit_dir: hit_dir,
            last_shape: shape_name.clone(),
        });
        sync_async_flags(s, now);
    });

    cvr_host::log!(
        "[vr_perks] native VR finisher window started: kind={kind:?} target={tid:#x} shape={:?} dirCode={dir_code} hit_pos=({:.2},{:.2},{:.2}) dmg={native_damage:.1} slowmo={EXEC_SLOWMO_SCALE:.2} dur={EXEC_WINDOW_SECS:.1}s [{diag}]\n",
        shape_name.as_deref().unwrap_or("none"),
        hit_pos[0],
        hit_pos[1],
        hit_pos[2]
    );
    true
}

/// Follow-up native slash during the 4.0 s execution window: plays fresh directional hit reaction,
/// dismembers struck limbs immediately, and triggers prompt collapse upon decapitation.
fn apply_execution_followup_slash(
    target: &Handle,
    shape_name: Option<String>,
    hit_pos: V3,
    hit_dir: V3,
    dealt_damage: f64,
    now: f64,
) -> bool {
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 || target.is_null() {
        return false;
    }
    let meta = with_fin(|s| {
        let ex = s.active_exec.as_mut()?;
        if ex.tid != tid {
            return None;
        }
        ex.slashes += 1;
        ex.last_hit_pos = hit_pos;
        ex.last_hit_dir = hit_dir;
        ex.last_shape = shape_name.clone();
        Some((ex.kind, ex.hand_mask, ex.slashes, ex.anchor_pos, ex.dismembered_parts.clone()))
    });
    let Some((kind, hand_mask, slashes, anchor_pos, already_dism)) = meta else {
        return false;
    };

    let dir_code = play_directional_hit_reaction(target, kind, shape_name.as_deref(), hit_pos, hit_dir, slashes);

    let wound = match kind {
        FinisherKind::SavageSling => "COARSE",
        _ => "CLEAN",
    };
    let mut dism_now: Option<&'static str> = None;
    if let Some(part) = shape_name.as_deref().and_then(dismember_part_from_shape) {
        // Never dismember legs mid-window (would drop the standing enemy off their feet before expiry).
        let is_upper_limb_or_head = matches!(part, "HEAD" | "LEFT_ARM" | "RIGHT_ARM");
        if is_upper_limb_or_head && !already_dism.contains(&part) {
            request_dismember_part(target, part, wound, hit_pos);
            dism_now = Some(part);
            with_fin(|s| {
                if let Some(ex) = s.active_exec.as_mut().filter(|e| e.tid == tid) {
                    ex.dismembered_parts.push(part);
                    if part == "HEAD" {
                        ex.ends_at = ex.ends_at.min(now + EXEC_DECAP_TAIL_SECS);
                    }
                }
            });
        }
    }

    let diag = exec_target_diag(target, Some(anchor_pos));
    cvr_rig::vrik::haptics::play_envelope(hand_mask, 9, [(0.75, 22.0), (0.30, 18.0), (0.0, 0.0)]);
    cvr_host::log!(
        "[vr_perks] native VR finisher slash #{slashes}: target={tid:#x} shape={:?} dirCode={dir_code} dism={:?} dmg={dealt_damage:.1} [{diag}]\n",
        shape_name.as_deref().unwrap_or("none"),
        dism_now.unwrap_or("none")
    );
    true
}

/// End the 4.0 s execution window: restore time dilation, remove stun, apply final dismemberment if none
/// happened yet, and kill cleanly on the spot (ZERO ragdoll launch!).
fn finish_execution_window(player: &Handle, exec: ActiveExecution, now: f64) {
    with_fin(|s| {
        if s.exec_slowmo_on {
            unset_time_dilation("VRPerk_FinisherSlow");
            s.exec_slowmo_on = false;
        }
        sync_async_flags(s, now);
    });

    let npc = exec.target.lock();
    if npc.is_null() {
        return;
    }
    let diag_before = exec_target_diag(&npc, Some(exec.anchor_pos));
    remove_status_effect(&npc, "BaseStatusEffect.NewPerkFinisherStun");
    super::super::melee::set_npc_knockdown_immunity(&npc, false);

    let mut final_dism: Option<&'static str> = None;
    if exec.dismembered_parts.is_empty() {
        let npc_pos = npc_world_pos(&npc).unwrap_or(exec.last_hit_pos);
        let slot_comp = npc_slot_component(&npc);
        let (head_z, chest_z) = if !slot_comp.is_null() {
            (
                super::super::reload_core::slot_world(&slot_comp, "Head").map(|(p, _)| p[2]),
                super::super::reload_core::slot_world(&slot_comp, "Chest").map(|(p, _)| p[2]),
            )
        } else {
            (None, None)
        };
        let npc_fwd = super::super::belt::m::<[f32; 4]>(&npc, "GetWorldForward", &[])
            .map(|f| [f64::from(f[0]), f64::from(f[1]), 0.0])
            .unwrap_or([0.0, 1.0, 0.0]);
        if let Some((part, wound)) = compute_dismemberment(
            exec.kind,
            exec.last_shape.as_deref(),
            exec.last_hit_pos,
            npc_pos,
            head_z,
            chest_z,
            exec.last_hit_dir,
            npc_fwd,
        ) {
            final_dism = Some(part);
            request_dismember_part(&npc, part, wound, exec.last_hit_pos);
        }
    }

    if !super::super::belt::m::<bool>(&npc, "IsDead", &[]).unwrap_or(false) {
        rt::call(&npc, "Kill", &[A::H(player), A::B(false), A::B(false)]);
        queue_natural_death_collapse(
            &npc,
            exec.kind,
            exec.last_shape.as_deref(),
            exec.last_hit_pos,
            exec.last_hit_dir,
        );
    }
    let _ = &exec.weapon;
    cvr_host::log!(
        "[vr_perks] native VR finisher window ended: kind={:?} target={:#x} slashes={} final_dism={:?} before=[{diag_before}] (natural collapse, no launch)\n",
        exec.kind,
        exec.tid,
        exec.slashes,
        final_dism.unwrap_or("none")
    );
}

#[inline]
pub(super) fn is_execution_target(tid: u64) -> bool {
    tid != 0 && ACTIVE_EXEC_TID.load(Ordering::Relaxed) == tid
}

/// An enemy Blade Protocol's combo may be played on (`blade::combo`).
pub(super) fn may_take(player: &Handle, npc: &Handle) -> bool {
    let tid = super::super::frame_entity_id(npc).unwrap_or(0);
    let free = with_fin(|s| s.active_exec.is_none() && !s.completed.get(&tid).is_some_and(|&t| s.clock - t < 10.0));
    tid != 0 && free && is_npc_vr_finisher_eligible(player, npc, false)
}

/// The end of that combo.
pub(super) fn finish_combo(player: &Handle, weapon: &Handle, npc: &Handle, at: V3, way: V3, flash: bool) {
    let now = with_fin(|s| s.clock);
    execute_atomic_finisher(player, weapon, npc, None, None, FinisherKind::Bladerunner, at, way, None, false, 3, flash, now, 0.0);
}

/// Queue a confirmed follow-up native melee hit against the enemy currently inside the 4.0 s execution window.
pub(super) fn queue_execution_followup_hit(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    hit_pos: Option<V3>,
    hit_dir: V3,
    shape_name: Option<String>,
    speed: f64,
) -> bool {
    if player.is_null() || target.is_null() {
        return false;
    }
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if !is_execution_target(tid) {
        return false;
    }
    let resolved_pos = hit_pos
        .or_else(|| {
            let slot_comp = npc_slot_component(target);
            npc_world_pos(target).map(|wp| resolve_npc_bones(target, &slot_comp, wp).0)
        })
        .unwrap_or([0.0; 3]);
    let dir = {
        let n = norm(hit_dir);
        if dot(n, n) > 0.25 { n } else { [0.0, 1.0, 0.0] }
    };
    with_fin(|s| {
        let Some(ex) = s.active_exec.as_ref().filter(|e| e.tid == tid) else {
            return false;
        };
        let now = s.clock;
        s.pending_native.push(PendingNativeFinisher {
            tid,
            target: WeakHandle::from_handle(target),
            weapon: WeakHandle::from_handle(weapon),
            kind: ex.kind,
            hit_pos: resolved_pos,
            hit_dir: dir,
            shape_name,
            speed,
            hand_mask: ex.hand_mask,
            has_flash: false,
            thrown: false,
            is_followup: true,
            queued_at: now,
        });
        sync_async_flags(s, now);
        true
    })
}

/// Resolve the active `FinisherKind` for a weapon + owned perks (used during native `DamageSystem` hooks).
fn finisher_kind_for_hit(weapon: &Handle, thrown: bool) -> Option<(FinisherKind, bool)> {
    super::with_core(|c| {
        let has_flash = c.levels[PerkId::FlashOfSteel as usize] >= 1;
        if thrown {
            return (c.levels[PerkId::ActOfMercy as usize] >= 1).then_some((FinisherKind::ActOfMercy, has_flash));
        }
        // Fast path: match cached WeaponClass for active weapon (zero VM calls!).
        let kind = match c.last_weapon_class {
            WeaponClass::Blade if c.levels[PerkId::Bladerunner as usize] >= 3 => Some(FinisherKind::Bladerunner),
            WeaponClass::Blunt if c.levels[PerkId::SavageSling as usize] >= 1 => Some(FinisherKind::SavageSling),
            WeaponClass::Monowire if c.levels[PerkId::LiveWire as usize] >= 1 => Some(FinisherKind::LiveWire),
            WeaponClass::Throwable if c.levels[PerkId::ActOfMercy as usize] >= 1 => Some(FinisherKind::ActOfMercy),
            WeaponClass::None if c.levels[PerkId::SavageSling as usize] >= 1 => Some(FinisherKind::SavageSling),
            _ => None,
        };
        if let Some(k) = kind {
            return Some((k, has_flash));
        }
        let _ = weapon;
        None
    })
}

/// Called from `DamageSystem::CalculateDamageVariants` (`Kind::Before`), BEFORE the native hit subtracts HP.
/// Verifies that the struck NPC is genuinely finisher-eligible at the moment of impact.
pub(super) fn check_native_finisher_candidate(player: &Handle, weapon: &Handle, target: &Handle, thrown: bool) -> bool {
    if player.is_null() || target.is_null() || finisher_kind_for_hit(weapon, thrown).is_none() {
        return false;
    }
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 || super::super::blade::combo::owns(tid) {
        return false;
    }
    let (already_done, locked_ok, dev_force) = with_fin(|s| {
        let done = s.completed.get(&tid).is_some_and(|&t| s.clock - t < 10.0);
        let locked = s.target.as_ref().is_some_and(|t| t.eid == tid && (thrown || !t.pounce_only));
        (done, locked, s.dev_force_eligible)
    });
    if already_done {
        return false;
    }
    if locked_ok {
        return true;
    }
    // Secondary eligible enemy in range (e.g. player swung at or threw a knife into a second low-HP enemy nearby).
    is_npc_vr_finisher_eligible(player, target, dev_force)
}

/// Called from `DamageSystem::SendDamageEvents` (`Kind::Before`) ONLY AFTER `DamageSystem` confirmed real
/// health damage (`damage > 0.0`, unblocked, undeflected, undodged, and for blades `blade::publish_hit == true`).
/// Queues completion for immediate execution right after `SendDamageEvents` unwinds (zero re-entrancy!).
#[allow(clippy::too_many_arguments)]
pub(super) fn queue_native_finisher_hit(
    player: &Handle,
    weapon: &Handle,
    target: &Handle,
    hit_pos: Option<V3>,
    hit_dir: V3,
    shape_name: Option<String>,
    speed: f64,
    thrown: bool,
) -> bool {
    if player.is_null() || target.is_null() {
        return false;
    }
    if !thrown && speed < MIN_STRIKE_FINISHER_SPEED {
        return false;
    }
    let Some((kind, has_flash)) = finisher_kind_for_hit(weapon, thrown) else {
        return false;
    };
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 {
        return false;
    }
    let resolved_pos = hit_pos
        .or_else(|| {
            let slot_comp = npc_slot_component(target);
            npc_world_pos(target).map(|wp| resolve_npc_bones(target, &slot_comp, wp).0)
        })
        .unwrap_or([0.0; 3]);
    let dir = {
        let n = norm(hit_dir);
        if dot(n, n) > 0.25 {
            n
        } else {
            super::super::belt::m::<[f32; 4]>(player, "GetWorldForward", &[])
                .map(|f| norm([f64::from(f[0]), f64::from(f[1]), 0.15]))
                .unwrap_or([0.0, 1.0, 0.15])
        }
    };
    let left = crate::mechanics::weapon_in_left_hand();
    let hand_mask = if left { 1 } else { 2 };

    with_fin(|s| {
        if s.completed.get(&tid).is_some_and(|&t| s.clock - t < 10.0)
            || s.active_exec.is_some()
            || s.pending_native.iter().any(|p| p.tid == tid && !p.is_followup)
        {
            return false;
        }
        let now = s.clock;
        s.pending_native.push(PendingNativeFinisher {
            tid,
            target: WeakHandle::from_handle(target),
            weapon: WeakHandle::from_handle(weapon),
            kind,
            hit_pos: resolved_pos,
            hit_dir: dir,
            shape_name,
            speed: if thrown { speed.max(6.0) } else { speed },
            hand_mask,
            has_flash,
            thrown,
            is_followup: false,
            queued_at: now,
        });
        sync_async_flags(s, now);
        true
    })
}

fn finish_pending_native(player: &Handle, pending: PendingNativeFinisher, real_hit: Option<&Handle>, dealt_damage: f64, now: f64) -> bool {
    let npc = pending.target.lock();
    if npc.is_null() {
        return false;
    }
    if pending.is_followup {
        return apply_execution_followup_slash(&npc, pending.shape_name, pending.hit_pos, pending.hit_dir, dealt_damage, now);
    }
    let wpn = pending.weapon.lock();
    if pending.thrown {
        // Thrown knife #50 Act of Mercy completes cleanly on impact with zero ragdoll launch!
        return execute_atomic_finisher(
            player,
            &wpn,
            &npc,
            real_hit,
            pending.shape_name.as_deref(),
            pending.kind,
            pending.hit_pos,
            pending.hit_dir,
            None,
            true,
            pending.hand_mask,
            pending.has_flash,
            now,
            dealt_damage,
        );
    }
    // Physical melee strike finisher: opens the 4.0 s interactive execution window with gentle slow-mo & directional reaction!
    start_execution_window(
        player,
        &wpn,
        &npc,
        real_hit,
        pending.shape_name,
        pending.kind,
        pending.hit_pos,
        pending.hit_dir,
        pending.hand_mask,
        pending.has_flash,
        now,
        dealt_damage,
    )
}

/// Called from `ScriptedPuppet::OnDamageReceived` (`Kind::After`) right after `DamageSystem::SendDamageEvents`
/// finishes broadcasting the native hit event. Executes confirmed native finisher completion on the exact same frame!
pub(super) fn flush_native_finisher_on_damage(player: &Handle, target: &Handle, hit: &Handle, total_damage: f64) -> bool {
    if !HAS_PENDING_NATIVE.load(Ordering::Relaxed) || player.is_null() || target.is_null() {
        return false;
    }
    let tid = super::super::frame_entity_id(target).unwrap_or(0);
    if tid == 0 {
        return false;
    }
    let taken = with_fin(|s| {
        let idx = s.pending_native.iter().position(|p| p.tid == tid)?;
        let item = s.pending_native.swap_remove(idx);
        let now = s.clock;
        sync_async_flags(s, now);
        Some((item, now))
    });
    let Some((pending, now)) = taken else {
        return false;
    };
    let hit_ref = if hit.is_null() { None } else { Some(hit) };
    finish_pending_native(player, pending, hit_ref, total_damage, now)
}

// ------------------------------------------------------------------ Native Geometric Chest Marker + Overhead Kenney Icon
fn app_off() -> u64 {
    static H: OnceLock<u64> = OnceLock::new();
    *H.get_or_init(|| CName::hashed("off").0)
}
fn app_on() -> u64 {
    static H: OnceLock<u64> = OnceLock::new();
    *H.get_or_init(|| CName::hashed("on").0)
}
fn app_pulse() -> u64 {
    static H: OnceLock<u64> = OnceLock::new();
    *H.get_or_init(|| CName::hashed("pulse").0)
}

fn chest_billboard(eye: V3, pos: V3) -> [f64; 4] {
    // Identical to Reach (`reach.rs`): local -Y faces straight toward the player's eyes, local Z up, local X right.
    let n = norm(sub(eye, pos));
    let mut u = sub([0.0, 0.0, 1.0], mul(n, n[2]));
    if dot(u, u) < 1e-6 {
        u = [1.0, 0.0, 0.0];
    } else {
        u = norm(u);
    }
    let r = cross(u, n);
    quat_from_basis(r, mul(n, -1.0), u)
}

fn despawn_chest_marker(m: &mut ChestMarker) {
    if let Some(id) = m.id.take() {
        if let Ok(e) = super::super::find_entity(id) {
            if !e.is_null() {
                super::super::ent_spawn::despawn(&e);
            }
        } else if !m.entity.is_null() {
            super::super::ent_spawn::despawn(&m.entity);
        }
    }
    m.entity = Handle::null();
    m.comps = None;
    m.active_part = None;
    m.active_pulse = false;
    m.visible = false;
}

fn set_chest_part(m: &mut ChestMarker, target_part: Option<usize>, pulse: bool) {
    let Some(comps) = &m.comps else { return };
    if m.active_part == target_part && (!target_part.is_some() || m.active_pulse == pulse) {
        return;
    }
    let off = app_off();
    let active_app = if pulse { app_pulse() } else { app_on() };
    for (i, comp) in comps.iter().enumerate() {
        let want_on = target_part == Some(i);
        let was_on = m.active_part == Some(i);
        if want_on {
            if !was_on || m.active_pulse != pulse {
                crate::engine_objects::component_change_appearance(comp, active_app, false);
            }
        } else if was_on || m.active_part.is_none() {
            crate::engine_objects::component_change_appearance(comp, off, false);
        }
    }
    m.active_part = target_part;
    m.active_pulse = pulse;
}

fn hide_chest_marker(m: &mut ChestMarker, now: f64) {
    if m.visible {
        set_chest_part(m, None, false);
        if !m.entity.is_null() {
            super::super::reload_core::place_ent(&m.entity, [0.0, 0.0, -500.0], [0.0, 0.0, 0.0, 1.0]);
        }
        m.visible = false;
        m.hidden_since = now;
    } else if m.id.is_some() && now - m.hidden_since >= MARKER_IDLE_DESPAWN_SECS {
        despawn_chest_marker(m);
    }
}

fn update_chest_marker(m: &mut ChestMarker, eye: V3, chest_pos: V3, mode: CueMode, now: f64) {
    // Compute world pose glued directly onto the front surface of the enemy's live Chest bone.
    let delta = sub(eye, chest_pos);
    let d = dot(delta, delta).sqrt().max(0.25);
    let to_eye = mul(delta, 1.0 / d);
    // 36 cm forward of Chest bone toward player eyes clears aiming forearms/rifles while staying glued to chest!
    let forward_pull = if d > 0.72 { 0.36 } else { (d - 0.36).max(0.12) };
    let pos = add(chest_pos, mul(to_eye, forward_pull));
    let rot = chest_billboard(eye, pos);

    // Lazy spawn on first eligible enemy (respawn cleanly if engine ever culled the entity).
    if m.id.is_none() {
        m.id = super::super::ent_spawn::spawn(MARKER_ENT, pos, rot, 0);
        m.spawned_at = now;
        m.hidden_since = now;
        return;
    }
    let Some(id) = m.id else { return };

    if m.comps.is_none() {
        if let Ok(e) = super::super::find_entity(id) {
            if !e.is_null() {
                let mut comps: [Handle; 5] = Default::default();
                let mut all_ok = true;
                for (i, part) in MARKER_PARTS.iter().enumerate() {
                    let c = super::super::belt::h(&e, "FindComponentByName", &[Value::U64(CName::hashed(part).0)]);
                    if c.is_null() {
                        all_ok = false;
                        break;
                    }
                    comps[i] = c;
                }
                if all_ok {
                    // Explicitly turn all 5 parts off before activating the target state.
                    let off = app_off();
                    for c in &comps {
                        crate::engine_objects::component_change_appearance(c, off, false);
                    }
                    m.entity = e;
                    m.comps = Some(comps);
                    m.active_part = None;
                    m.last_alive_check = now;
                }
            }
        }
        if m.comps.is_none() {
            if now - m.spawned_at > 4.0 {
                despawn_chest_marker(m);
            }
            return;
        }
    } else if now - m.last_alive_check >= 1.0 {
        m.last_alive_check = now;
        if super::super::find_entity(id).map_or(true, |e| e.is_null()) {
            // World reloaded or entity streamed out; drop stale handles so next frame respawns cleanly.
            m.id = None;
            m.entity = Handle::null();
            m.comps = None;
            m.active_part = None;
            m.visible = false;
            return;
        }
    }

    super::super::reload_core::place_ent(&m.entity, pos, rot);
    let pulse_hz = match mode {
        CueMode::StrikeArmed | CueMode::GrabHeld => 4.2,
        CueMode::PounceReady => 2.8,
        CueMode::StrikeReady | CueMode::GrabReady => 2.0,
    };
    let pulse = ((now * pulse_hz) as i64 & 1) == 1;
    set_chest_part(m, Some(mode as usize), pulse);
    m.visible = true;
}

// ---- Native Enemy Mappin Hint (`vrFinisherHint` inside `stealth_default_mappin.inkwidget`)
fn hint_color(mode: CueMode) -> ink::C3 {
    match mode {
        CueMode::StrikeReady => [0.22, 0.94, 1.00], // Kiroshi Cyan
        CueMode::StrikeArmed => [1.00, 0.24, 0.22], // Blazing Crimson
        CueMode::GrabReady => [1.00, 0.72, 0.16],   // Cybernetic Amber
        CueMode::GrabHeld => [1.00, 0.94, 0.65],    // Hot White-Gold
        CueMode::PounceReady => [1.00, 0.88, 0.24], // Electric Gold
    }
}

/// Hook (`StealthMappinController::SetGameInstance` & `OnUpdate`, `Kind::After`):
/// registers every enemy's native stealth mappin controller by NPC `EntityID` and preserves visibility
/// while our native `vrFinisherHint` child is active above their arrow.
pub(super) fn on_stealth_mappin_update(call: &mut Call) {
    let ctrl = call.this();
    if ctrl.is_null() {
        return;
    }
    let mappin = rt::obj(&ctrl, "GetMappin", &[]);
    if mappin.is_null() {
        return;
    }
    let Ok(eid) = super::super::belt::m::<u64>(&mappin, "GetEntityID", &[]) else {
        return;
    };
    if eid == 0 {
        return;
    }
    let keep_visible = with_fin(|s| {
        if s.stealth_mappins.len() > 64 {
            s.stealth_mappins.retain(|_, wh| !wh.lock().is_null());
        }
        s.stealth_mappins.insert(eid, WeakHandle::from_handle(&ctrl));
        s.cue.hint.visible && s.cue.hint.active_eid == Some(eid)
    });
    if keep_visible {
        rt::call(&mappin, "SetVisibleIn3D", &[A::B(true)]);
        rt::call(&ctrl, "SetRootVisible", &[A::B(true)]);
    }
}

/// Hook (`StealthMappinController::OnUninitialize`, `Kind::Before`): cleans up destroyed mappin controller references.
pub(super) fn on_stealth_mappin_uninit(call: &mut Call) {
    let ctrl = call.this();
    if ctrl.is_null() {
        return;
    }
    let ptr = ctrl.instance as usize;
    with_fin(|s| {
        s.stealth_mappins.retain(|_, wh| {
            let h = wh.lock();
            !h.is_null() && (h.instance as usize) != ptr
        });
        if s.cue.hint.ctrl.lock().instance as usize == ptr {
            s.cue.hint = MappinHintCue::default();
        }
    });
}

fn hide_mappin_hint(h: &mut MappinHintCue) {
    if h.visible {
        let root = h.root.lock();
        if !root.is_null() {
            ink::visible(&root, false);
        }
        h.visible = false;
    }
    h.last_mode = None;
    h.active_eid = None;
}

fn clear_mappin_hint(h: &mut MappinHintCue) {
    hide_mappin_hint(h);
    *h = MappinHintCue::default();
}

fn update_mappin_hint(
    h: &mut MappinHintCue,
    mappins: &mut HashMap<u64, WeakHandle>,
    eid: u64,
    mode: CueMode,
    left_handed: bool,
) {
    let Some(ctrl) = mappins.get(&eid).map(WeakHandle::lock).filter(|c| !c.is_null()) else {
        hide_mappin_hint(h);
        return;
    };

    let need_bind = h.active_eid != Some(eid) || h.root.lock().is_null() || h.ctrl.lock().instance != ctrl.instance;
    if need_bind {
        hide_mappin_hint(h);
        let root_w = rt::obj(&ctrl, "GetRootWidget", &[]);
        if root_w.is_null() {
            return;
        }
        let hint_root = super::super::belt::h(&root_w, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrFinisherHint").0)]);
        if hint_root.is_null() {
            return;
        }
        let icon1 = super::super::belt::h(&hint_root, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrHintIcon1").0)]);
        let plus = super::super::belt::h(&hint_root, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrHintPlus").0)]);
        let plus_h = super::super::belt::h(&plus, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrHintPlusH").0)]);
        let plus_v = super::super::belt::h(&plus, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrHintPlusV").0)]);
        let icon2 = super::super::belt::h(&hint_root, "GetWidgetByPathName", &[Value::U64(CName::hashed("vrHintIcon2").0)]);
        if icon1.is_null() {
            return;
        }
        h.active_eid = Some(eid);
        h.ctrl = WeakHandle::from_handle(&ctrl);
        h.root = WeakHandle::from_handle(&hint_root);
        h.icon1 = WeakHandle::from_handle(&icon1);
        h.plus = WeakHandle::from_handle(&plus);
        h.plus_h = WeakHandle::from_handle(&plus_h);
        h.plus_v = WeakHandle::from_handle(&plus_v);
        h.icon2 = WeakHandle::from_handle(&icon2);
        h.last_mode = None;
        h.visible = false;
    }

    if h.visible && h.last_mode == Some((mode, left_handed)) {
        return;
    }

    let hint_root = h.root.lock();
    let icon1 = h.icon1.lock();
    if hint_root.is_null() || icon1.is_null() {
        clear_mappin_hint(h);
        return;
    }
    let plus = h.plus.lock();
    let plus_h = h.plus_h.lock();
    let plus_v = h.plus_v.lock();
    let icon2 = h.icon2.lock();

    let col = hint_color(mode);
    match mode {
        CueMode::StrikeReady | CueMode::StrikeArmed => {
            let part = if left_handed { "lt" } else { "rt" };
            ink::call(&icon1, "SetTexturePart", &[Value::U64(CName::hashed(part).0)]);
            ink::size(&icon1, 76.0, 76.0);
            ink::margin(&icon1, 0.0, 0.0, 0.0, 0.0);
            ink::tint(&icon1, col);
            ink::visible(&icon1, true);
            if !plus.is_null() { ink::visible(&plus, false); }
            if !icon2.is_null() { ink::visible(&icon2, false); }
        }
        CueMode::GrabReady | CueMode::GrabHeld => {
            ink::call(&icon1, "SetTexturePart", &[Value::U64(CName::hashed("vr_grip_l").0)]);
            ink::size(&icon1, 60.0, 60.0);
            ink::margin(&icon1, -48.0, 0.0, 0.0, 0.0);
            ink::tint(&icon1, col);
            ink::visible(&icon1, true);
            if !plus_h.is_null() { ink::tint(&plus_h, col); }
            if !plus_v.is_null() { ink::tint(&plus_v, col); }
            if !plus.is_null() { ink::visible(&plus, true); }
            if !icon2.is_null() {
                ink::call(&icon2, "SetTexturePart", &[Value::U64(CName::hashed("vr_grip_r").0)]);
                ink::size(&icon2, 60.0, 60.0);
                ink::margin(&icon2, 48.0, 0.0, 0.0, 0.0);
                ink::tint(&icon2, col);
                ink::visible(&icon2, true);
            }
        }
        CueMode::PounceReady => {
            let p1 = if left_handed { "lt" } else { "rt" };
            let p2 = if left_handed { "vr_grip_l" } else { "vr_grip_r" };
            ink::call(&icon1, "SetTexturePart", &[Value::U64(CName::hashed(p1).0)]);
            ink::size(&icon1, 60.0, 60.0);
            ink::margin(&icon1, -48.0, 0.0, 0.0, 0.0);
            ink::tint(&icon1, col);
            ink::visible(&icon1, true);
            if !plus_h.is_null() { ink::tint(&plus_h, col); }
            if !plus_v.is_null() { ink::tint(&plus_v, col); }
            if !plus.is_null() { ink::visible(&plus, true); }
            if !icon2.is_null() {
                ink::call(&icon2, "SetTexturePart", &[Value::U64(CName::hashed(p2).0)]);
                ink::size(&icon2, 60.0, 60.0);
                ink::margin(&icon2, 48.0, 0.0, 0.0, 0.0);
                ink::tint(&icon2, col);
                ink::visible(&icon2, true);
            }
        }
    }

    ink::visible(&hint_root, true);
    let mappin = rt::obj(&ctrl, "GetMappin", &[]);
    if !mappin.is_null() {
        rt::call(&mappin, "SetVisibleIn3D", &[A::B(true)]);
    }
    rt::call(&ctrl, "SetRootVisible", &[A::B(true)]);
    h.visible = true;
    h.last_mode = Some((mode, left_handed));
}

fn hide_cue(cue: &mut CueVisual, now: f64) {
    hide_chest_marker(&mut cue.chest, now);
    hide_mappin_hint(&mut cue.hint);
}

fn update_cue(ctx: &VrPerkContext, s: &mut FinisherState) {
    // Never show chest reticle or overhead hint while slashing inside execution window OR carrying enemy overhead.
    if s.active_exec.is_some() || s.sling.is_some() {
        hide_cue(&mut s.cue, ctx.now);
        return;
    }
    let cue_info: Option<(u64, V3, CueMode)> = if let Some(t) = s.target.as_ref() {
        let mode = if t.pounce_only {
            CueMode::PounceReady
        } else if t.kind == FinisherKind::SavageSling && t.dist <= SLING_GRAB_RANGE {
            if ctx.weapon_trigger_held() { CueMode::StrikeArmed } else { CueMode::GrabReady }
        } else if ctx.weapon_trigger_held() {
            CueMode::StrikeArmed
        } else {
            CueMode::StrikeReady
        };
        Some((t.eid, t.chest_pos, mode))
    } else {
        None
    };

    let Some((target_eid, chest_pos, mode)) = cue_info else {
        hide_cue(&mut s.cue, ctx.now);
        return;
    };
    let Some((eye, _)) = eye_world_pose() else {
        hide_cue(&mut s.cue, ctx.now);
        return;
    };

    update_chest_marker(&mut s.cue.chest, eye, chest_pos, mode, ctx.now);
    update_mappin_hint(&mut s.cue.hint, &mut s.stealth_mappins, target_eid, mode, ctx.left_handed);
}

// ------------------------------------------------------------------ #13 Savage Sling Grab & Throw
fn find_sling_aim_assist(player: &Handle, origin: V3, dir: V3, ignore_eid: u64) -> V3 {
    let cos_15 = 15.0f64.to_radians().cos();
    let sq = super::super::game_system("GetSpatialQueriesSystem");
    let mut best_cos = cos_15;
    let mut best_dir = dir;

    for npc in super::super::melee::npcs(player, 24.0) {
        let eid = super::super::frame_entity_id(&npc).unwrap_or(0);
        if eid == 0
            || eid == ignore_eid
            || super::super::belt::m::<bool>(&npc, "IsDead", &[]).unwrap_or(true)
            || super::super::belt::m::<bool>(&npc, "IsCrowd", &[]).unwrap_or(true)
            || fast_is_friendly(&npc)
        {
            continue;
        }
        let Some(p) = npc_world_pos(&npc) else { continue };
        let chest = [p[0], p[1], p[2] + 1.15];
        let delta = sub(chest, origin);
        let d = dot(delta, delta).sqrt();
        if !(1.5..=24.0).contains(&d) {
            continue;
        }
        let cand = mul(delta, 1.0 / d);
        let c = dot(dir, cand);
        if c <= best_cos {
            continue;
        }
        let blocked = if !sq.is_null() {
            matches!(
                super::super::view::raycast(
                    sq.instance,
                    "SyncRaycastByQueryPreset",
                    origin,
                    chest,
                    "Sight Blocker",
                    &[Value::Bool(true), Value::Bool(false)],
                ),
                Ok(Some(hit)) if dist3(hit, chest) > 0.55
            )
        } else {
            false
        };
        if !blocked {
            best_cos = c;
            best_dir = cand;
        }
    }
    best_dir
}

// ------------------------------------------------------------------ #13 Savage Sling Native Lift + VR Swing Throw
fn clear_sling_atomics() {
    SLING_NATIVE_ACTIVE.store(false, Ordering::Relaxed);
    SLING_RELEASE_THROW.store(false, Ordering::Relaxed);
    SLING_FORCE_DROP.store(false, Ordering::Relaxed);
    SLING_THROW_ARMED.store(false, Ordering::Relaxed);
    SLING_THROW_EXIT_TICKS.store(0, Ordering::Relaxed);
}

#[inline]
fn resolve_npc_descriptor(npc: &Handle) -> usize {
    if npc.is_null() {
        return 0;
    }
    let obj = crate::npc_grip_natives::root_object(npc);
    cvr_rig::vrik::sling_carry::descriptor_of_animated_object(obj)
}

/// Convert an OpenXR head-local vector (`+X` right, `+Y` up, `-Z` forward) into Cyberpunk world space.
#[inline]
fn xr_local_to_world_vec(v_xr: [f32; 3], right: V3, fwd: V3, up: V3) -> V3 {
    add(
        add(mul(right, f64::from(v_xr[0])), mul(fwd, -f64::from(v_xr[2]))),
        mul(up, f64::from(v_xr[1])),
    )
}

/// Convert a player-model-space vector into world space using `player.GetWorldOrientation()` (exact same
/// coordinate conversion used by `belt_grenade.rs:938` so walking/sprinting never pollutes throw velocity!).
fn model_vec_to_world(player: &Handle, v: V3) -> V3 {
    match super::super::belt::m::<[f32; 4]>(player, "GetWorldOrientation", &[]) {
        Ok(q) => super::super::belt::qrot(super::super::belt::f4(q), v),
        Err(_) => v,
    }
}

/// Read the raw two-hand midpoint in **player entity model space** (100% invariant to walking, sprinting, and turning!),
/// plus live world camera `(eye, cam_fwd)` for aim-assist and gaze-aware elevation bounds.
fn both_hands_model_kinematics(player: &Handle) -> Option<(V3, V3, V3)> {
    let (eye, fwd, up) = super::super::view::camera_axes()
        .ok()
        .flatten()
        .or_else(|| eye_world_pose().map(|(e, f)| (e, f, [0.0, 0.0, 1.0])))?;
    let fwd = norm(fwd);

    if let Some(m) = cvr_rig::vrik::sling_carry::raw_mid_model() {
        return Some(([f64::from(m[0]), f64::from(m[1]), f64::from(m[2])], eye, fwd));
    }

    // Fallback (frame 0 before VRIK solve): OpenXR head-relative midpoint converted to player model space.
    let mut right = cross(fwd, up);
    right = if dot(right, right) < 1e-6 { [1.0, 0.0, 0.0] } else { norm(right) };
    let ortho_up = norm(cross(right, fwd));
    let mut sum = [0.0f64; 3];
    let mut n = 0u32;
    for side in 0..2i32 {
        let mut hp = cvr_xr::tracking::HeadPose::EMPTY;
        // SAFETY: valid HeadPose out pointer; thread-safe SRW-locked read inside cvr-xr.
        if unsafe { cvr_xr::tracking::cvr_xr_get_hand_pose(side, &mut hp) } && hp.valid {
            if hp.pos[0].is_finite() && hp.pos[1].is_finite() && hp.pos[2].is_finite() {
                sum = add(sum, xr_local_to_world_vec(hp.pos, right, fwd, ortho_up));
                n += 1;
            }
        }
    }
    let rel_world = if n > 0 { mul(sum, 1.0 / f64::from(n)) } else { mul(fwd, 0.35) };
    let rel_model = match super::super::belt::m::<[f32; 4]>(player, "GetWorldOrientation", &[]) {
        Ok(q) => super::super::belt::qrot(super::super::belt::conj(super::super::belt::f4(q)), rel_world),
        Err(_) => rel_world,
    };
    Some((rel_model, eye, fwd))
}

/// Record the raw player-model-space hand position and unlagged interval velocity (identical to
/// `cvr-physhands/src/throw_velocity.rs:30-35`, avoiding EMA phase lag into the downward follow-through!),
/// rejecting single-frame teleport spikes (> 14 m/s).
fn push_sling_model_sample(
    prev_pos: &mut Option<V3>,
    ema_vel: &mut V3,
    samples: &mut VecDeque<TwoHandSample>,
    pos_model: V3,
    now: f64,
    dt: f64,
) {
    let mut inst = [0.0; 3];
    if let Some(prev) = *prev_pos {
        let inv_dt = 1.0 / dt.clamp(0.004, 0.05);
        let raw = mul(sub(pos_model, prev), inv_dt);
        let spd = dot(raw, raw).sqrt();
        if spd.is_finite() && spd <= 14.0 {
            inst = raw;
            *ema_vel = raw;
        }
    }
    *prev_pos = Some(pos_model);
    samples.push_back(TwoHandSample { t: now, pos_model, ema_vel: inst });
    while samples.len() > 2 && samples.front().is_some_and(|s0| now - s0.t > SLING_HISTORY_WINDOW) {
        samples.pop_front();
    }
}

/// Grenade/throw_velocity-style peak-with-neighbours velocity extraction in **player model space**:
/// - Ranks overhead throw peaks by forward/horizontal+upward launch power (`hypot(vx, vy, vz.max(0))`),
///   so downward arm follow-through (`-Z` drop as fingers open) NEVER outranks the true forward launch apex!
/// - Rejects earlier backward windup spikes that oppose the release stroke horizontally.
/// - Requires at least 9 cm of real hand travel in the last 160 ms so walking, head-nods, and micro-jitter
///   cleanly return `0.00 m/s` -> gentle `ForceDropBody`!
fn compute_vr_sling_velocity(samples: &VecDeque<TwoHandSample>) -> (V3, f64) {
    const PEAK_WINDOW: f64 = 0.16;
    const MIN_STROKE_DIST_M: f64 = 0.09;

    let Some(last) = samples.back() else {
        return ([0.0; 3], 0.0);
    };
    let now = last.t;

    let seq: Vec<&TwoHandSample> = samples.iter().filter(|s| now - s.t <= PEAK_WINDOW).collect();
    if seq.len() < 2 {
        return ([0.0; 3], 0.0);
    }

    // 1. Check real hand travel inside the window (rejects stationary hands, head nods, and walking).
    let mut max_travel = 0.0f64;
    for s in &seq {
        let d = sub(last.pos_model, s.pos_model);
        max_travel = max_travel.max(dot(d, d).sqrt());
    }
    if max_travel < MIN_STROKE_DIST_M {
        return ([0.0; 3], 0.0);
    }

    // 2. Determine the release stroke direction (~35..85 ms before release) to reject backward windup peaks.
    //    Check horizontal XY coherence first so an overhead arc that starts level and ends dipping down stays coherent!
    let mut tail_xy: Option<V3> = None;
    let mut tail_3d: Option<V3> = None;
    for s in seq.iter().rev() {
        let span = now - s.t;
        if span >= 0.030 {
            let d = sub(last.pos_model, s.pos_model);
            let dist = dot(d, d).sqrt();
            if dist >= 0.04 {
                tail_3d = Some(mul(d, 1.0 / dist));
                let h = (d[0] * d[0] + d[1] * d[1]).sqrt();
                if h >= 0.025 {
                    tail_xy = Some([d[0] / h, d[1] / h, 0.0]);
                }
                break;
            }
            if span >= 0.085 {
                break;
            }
        }
    }

    // 3. Pick peak-speed sample coherent with the release stroke, scoring by forward+upward power so downward
    //    follow-through never beats the forward apex (falling back to 3D speed only for pure vertical downward drops).
    let mut best_idx: Option<usize> = None;
    let mut best_score = 0.0f64;
    for (i, s) in seq.iter().enumerate() {
        let v = s.ema_vel;
        let spd = dot(v, v).sqrt();
        if spd < 0.35 || spd > 12.0 {
            continue;
        }
        let h_spd = (v[0] * v[0] + v[1] * v[1]).sqrt();
        if let Some(txy) = tail_xy {
            if h_spd >= 0.25 && (v[0] * txy[0] + v[1] * txy[1]) / h_spd < 0.15 {
                continue; // backward windup opposing horizontal throw direction
            }
        } else if let Some(t3) = tail_3d {
            if dot(mul(v, 1.0 / spd), t3) < 0.05 {
                continue;
            }
        }
        let up_z = v[2].max(0.0);
        let score = if h_spd >= 0.80 {
            (v[0] * v[0] + v[1] * v[1] + up_z * up_z).sqrt()
        } else {
            spd
        };
        if score > best_score {
            best_score = score;
            best_idx = Some(i);
        }
    }
    let Some(peak) = best_idx else {
        return ([0.0; 3], 0.0);
    };

    let peak_dir = norm(seq[peak].ema_vel);
    let mut sum_v = seq[peak].ema_vel;
    let mut cnt = 1.0f64;
    if peak > 0 {
        let a = seq[peak - 1].ema_vel;
        let al = dot(a, a).sqrt();
        if al > 0.25 && dot(mul(a, 1.0 / al), peak_dir) > 0.25 {
            sum_v = add(sum_v, a);
            cnt += 1.0;
        }
    }
    if peak + 1 < seq.len() {
        let b = seq[peak + 1].ema_vel;
        let bl = dot(b, b).sqrt();
        if bl > 0.25 && dot(mul(b, 1.0 / bl), peak_dir) > 0.25 {
            sum_v = add(sum_v, b);
            cnt += 1.0;
        }
    }
    let avg = mul(sum_v, 1.0 / cnt);
    let avg_spd = dot(avg, avg).sqrt();
    if avg_spd < 0.35 {
        return ([0.0; 3], 0.0);
    }

    // 4. Verify real forward displacement along `avg_dir` (blocks tiny back-and-forth jitter).
    let avg_dir = mul(avg, 1.0 / avg_spd);
    let mut min_proj = f64::INFINITY;
    let mut max_proj = f64::NEG_INFINITY;
    for s in &seq {
        let p = dot(s.pos_model, avg_dir);
        min_proj = min_proj.min(p);
        max_proj = max_proj.max(p);
    }
    if max_proj - min_proj < 0.08 {
        return ([0.0; 3], 0.0);
    }
    (avg, avg_spd)
}

/// Convert world throw velocity into a normalized world throw direction with natural ballistic arc compensation
/// and gaze-aware downward protection (prevents overhead follow-through arcs from slamming enemies into the floor
/// on flat ground, while still letting you hurl enemies downward off roofs/balconies when looking down!).
fn compute_vr_sling_throw_dir(best_vel: V3, swing_speed: f64, cam_fwd: V3) -> V3 {
    if swing_speed >= SLING_MIN_THROW_SPEED {
        let raw_dir = norm(best_vel);
        // Gentle ballistic lift (+0.10) for flat/slightly-down swings; zero extra lift on already-upward throws.
        let extra_z = if raw_dir[2] < 0.22 { (0.22 - raw_dir[2]).min(0.10) } else { 0.0 };
        let mut d = norm([raw_dir[0], raw_dir[1], raw_dir[2] + extra_z]);
        // Gaze-aware downward floor: when looking level/up (street level), never dive below +1 deg into your toes;
        // when intentionally looking down (off a roof/stairs, cam_fwd.z <= -0.22), allow throwing down naturally!
        let min_z = if cam_fwd[2] > -0.22 {
            0.02
        } else {
            (cam_fwd[2] - 0.12).max(-0.65)
        };
        let z_clamped = d[2].clamp(min_z, 0.62); // +1 deg (or gaze-down) .. +38 deg
        if (d[2] - z_clamped).abs() > 1e-6 {
            let xy = (d[0] * d[0] + d[1] * d[1]).sqrt();
            let target_xy = (1.0 - z_clamped * z_clamped).max(0.0).sqrt();
            if xy > 1e-5 {
                let s = target_xy / xy;
                d = [d[0] * s, d[1] * s, z_clamped];
            } else {
                let fxy = norm([cam_fwd[0], cam_fwd[1], 0.0]);
                d = [fxy[0] * target_xy, fxy[1] * target_xy, z_clamped];
            }
        }
        return norm(d);
    }
    norm([cam_fwd[0], cam_fwd[1], (cam_fwd[2] + 0.08).clamp(-0.45, 0.55)])
}

/// Apply Cyberpunk's exact vanilla pitch attenuation (`ragdollMaxImpulsePitch = 5 deg -> vmax`,
/// `ragdollMinImpulsePitch = 45 deg -> vmin`) and scale smoothly by real VR swing speed (`1.15..5.5 m/s`),
/// producing weighty, realistic ~6–13 m Savage Sling throws with full native AOE impact damage.
fn scale_sling_impulse(swing_speed: f64, throw_dir_z: f64, vanilla_min: f64, vanilla_max: f64) -> f64 {
    let vmax = vanilla_max.max(vanilla_min).max(80.0);
    let vmin = vanilla_min.clamp(60.0, vmax);
    let pitch_deg = throw_dir_z.clamp(-1.0, 1.0).asin().to_degrees();
    let pitch_t = ((pitch_deg - 5.0) / 40.0).clamp(0.0, 1.0);
    // Vanilla pitch cap: full impulse (~219) when level, reduced (~100) when throwing high upward.
    let pitch_cap = vmax + (vmin - vmax) * pitch_t;
    // Slightly gentler weighty scaling: 0.38x (light toss) .. 0.68x (hard full-arm throw) -> ~6..13 m flight!
    let speed_t = ((swing_speed - SLING_MIN_THROW_SPEED) / 4.35).clamp(0.0, 1.0);
    pitch_cap * (0.38 + 0.30 * speed_t)
}

fn read_vanilla_sling_impulse_bounds() -> (f64, f64) {
    let vmin = rt::static_num(
        "TweakDBInterface",
        "GetFloatDefault",
        &[A::Name(tdb_id("playerStateMachineCarriedObject.throw.ragdollMinImpulse"))],
    )
    .filter(|&v| v > 1.0)
    .unwrap_or(99.58);
    let vmax = rt::static_num(
        "TweakDBInterface",
        "GetFloatDefault",
        &[A::Name(tdb_id("playerStateMachineCarriedObject.throw.ragdollMaxImpulse"))],
    )
    .filter(|&v| v > 1.0)
    .unwrap_or(219.0);
    (vmin, vmax)
}

/// Exact vanilla `gamePuppetMountableComponent::OnInteractionChoice` mount call (`leftShoulder`),
/// which automatically spawns Cyberpunk's native `CarriedObject` state machine!
fn mount_npc_for_savage_sling(player_eid: u64, npc_eid: u64) -> bool {
    let mf = super::super::game_system("GetMountingFacility");
    if mf.is_null() {
        return false;
    }
    let req = ink::new("MountingRequest");
    if req.is_null() {
        return false;
    }
    let mount_data = ink::new("MountEventData");
    let Some(info) = rt::field(&req, "lowLevelMountingInfo") else {
        return false;
    };
    let Some(child_f) = info.f("childId") else { return false };
    let Some(parent_f) = info.f("parentId") else { return false };
    // SAFETY: EntityID is a single 8-byte hash (u64).
    unsafe {
        *(child_f.ptr as *mut u64) = npc_eid;
        *(parent_f.ptr as *mut u64) = player_eid;
    }
    if let Some(slot_f) = info.f("slotId") {
        if let Some(id_f) = slot_f.f("id") {
            // SAFETY: CName is an 8-byte hash (u64).
            unsafe { *(id_f.ptr as *mut u64) = cname("leftShoulder") };
        }
    }
    if let Some(pres) = rt::field(&req, "preservePositionAfterMounting") {
        // SAFETY: Bool property on MountingRequest.
        unsafe { *(pres.ptr as *mut bool) = false };
    }
    if !mount_data.is_null() {
        super::super::menu_main::set_handle_prop(&req, "mountData", &mount_data);
    }
    rt::call(&mf, "Mount", &[A::H(&req)]).is_some()
}

/// Trigger Cyberpunk's authentic native Savage Sling overhead lift (`BaseStatusEffect.ThrownNPC` +
/// `Kill(player, true, true)` + `MountingFacility.Mount('leftShoulder')`), entering `CarriedObject` `PickUp` -> `Aim`.
fn start_native_savage_sling(player: &Handle, npc: &Handle, player_eid: u64, npc_eid: u64, now: f64) -> bool {
    if player.is_null() || npc.is_null() || player_eid == 0 || npc_eid == 0 {
        return false;
    }
    if super::super::vrik::body_carrying_state() != 0 {
        return false;
    }
    if super::super::belt::m::<bool>(npc, "IsDead", &[]).unwrap_or(true) {
        return false;
    }
    let already = with_fin(|s| {
        s.completed.retain(|_, &mut t| now - t < 10.0);
        if s.sling.is_some() || s.completed.contains_key(&npc_eid) {
            true
        } else {
            s.completed.insert(npc_eid, now);
            false
        }
    });
    if already {
        return false;
    }

    // 1. Clear any temporary stun & award exact native finisher buffs.
    remove_status_effect(npc, "BaseStatusEffect.NewPerkFinisherStun");
    super::super::melee::set_npc_knockdown_immunity(npc, false);
    apply_status_effect(player, "BaseStatusEffect.BlockFinisherStatusEffect");
    rt::static_call("FinisherEndEvents", "ApplyFinisherBuffs", &[A::H(player), A::B(true)]);

    // 2. Exact vanilla `TriggerNewPerkFinisherBluntHold`: tag `ThrownNPC` + disable death anim & ragdoll.
    apply_status_effect(npc, "BaseStatusEffect.ThrownNPC");
    rt::call(npc, "Kill", &[A::H(player), A::B(true), A::B(true)]);

    // 3. Arm seamless VR Savage Sling lift bridge + native state BEFORE calling Mount so `pose_hook`
    //    blends arms smoothly into `PickUp` (0 -> 1) and `PickUpEvents::OnEnter` immediately sees it!
    let npc_desc = resolve_npc_descriptor(npc);
    cvr_rig::vrik::sling_carry::begin(npc.instance as usize, npc_desc);

    let mut samples = VecDeque::with_capacity(28);
    let mut prev_pos_model = None;
    let mut ema_vel = [0.0; 3];
    if let Some((mid_model, _, _)) = both_hands_model_kinematics(player) {
        push_sling_model_sample(&mut prev_pos_model, &mut ema_vel, &mut samples, mid_model, now, 0.016);
    }
    SLING_RELEASE_THROW.store(false, Ordering::Relaxed);
    SLING_FORCE_DROP.store(false, Ordering::Relaxed);
    SLING_THROW_ARMED.store(false, Ordering::Relaxed);
    SLING_THROW_EXIT_TICKS.store(0, Ordering::Relaxed);
    SLING_NATIVE_ACTIVE.store(true, Ordering::Relaxed);

    with_fin(|s| {
        s.target = None;
        s.armed_throw = None;
        s.sling = Some(NativeSlingHold {
            eid: npc_eid,
            target: WeakHandle::from_handle(npc),
            started: now,
            seen_mounted: false,
            desc_bound: npc_desc != 0,
            release_requested_at: None,
            prev_pos_model,
            ema_vel,
            samples,
        });
        sync_async_flags(s, now);
    });

    // 4. Mount NPC to `leftShoulder` -> REDengine runs native `CarriedObject` `PickUp` (`pickupAnimation=5`) -> `Aim`!
    if !mount_npc_for_savage_sling(player_eid, npc_eid) {
        clear_sling_atomics();
        cvr_rig::vrik::sling_carry::end();
        rt::call(npc, "SetDisableRagdoll", &[A::B(false), A::B(true)]);
        with_fin(|s| {
            s.sling = None;
            sync_async_flags(s, now);
        });
        cvr_host::log!("[vr_perks] Native Savage Sling Mount() failed for target={npc_eid:#x}\n");
        return false;
    }

    // Dual-hand tactile lift feedback.
    cvr_rig::vrik::haptics::play_envelope(3, 9, [(0.80, 32.0), (0.38, 42.0), (0.0, 0.0)]);
    cvr_host::log!(
        "[vr_perks] Native Savage Sling lift started (LG+RG -> seamless PickUp -> unlocked 6DoF Aim): target={npc_eid:#x} desc={npc_desc:#x}\n"
    );
    true
}

/// Lock in the captured VR swing throw payload and signal `CarriedObject` to enter native `ThrowEvents`.
#[allow(clippy::too_many_arguments)]
fn arm_native_sling_throw(
    player: &Handle,
    eid: u64,
    target: &WeakHandle,
    vel: V3,
    swing_speed: f64,
    eye: V3,
    cam_fwd: V3,
    now: f64,
    reason: &str,
) {
    let (vanilla_min, vanilla_max) = read_vanilla_sling_impulse_bounds();
    let raw_dir = compute_vr_sling_throw_dir(vel, swing_speed, cam_fwd);
    let aim_dir = find_sling_aim_assist(player, eye, raw_dir, eid);
    let impulse = scale_sling_impulse(swing_speed, aim_dir[2], vanilla_min, vanilla_max);

    // Freeze the last live in-hands NPC root pose across `RagdollRequestCollectAnimPoseEvent` while opening V's
    // fingers smoothly and keeping both arms 100% unlocked for natural physical VR throw follow-through!
    cvr_rig::vrik::sling_carry::set_phase(cvr_rig::vrik::sling_carry::Phase::Releasing);
    SLING_THROW_EXIT_TICKS.store(0, Ordering::Relaxed);

    with_fin(|s| {
        if let Some(g) = s.sling.as_mut() {
            g.release_requested_at = Some(now);
        }
        s.armed_throw = Some(ArmedSlingThrow {
            eid,
            target: target.clone(),
            origin: eye,
            dir: aim_dir,
            impulse,
            swing_speed,
            vanilla_min,
            vanilla_max,
        });
        SLING_THROW_ARMED.store(true, Ordering::Relaxed);
        SLING_RELEASE_THROW.store(true, Ordering::Relaxed);
        sync_async_flags(s, now);
    });
    cvr_rig::vrik::haptics::play_envelope(3, 10, [(0.88, 30.0), (0.35, 24.0), (0.92, 46.0)]);
    cvr_host::log!(
        "[vr_perks] Native Savage Sling throw armed ({reason}): target={eid:#x} swing={swing_speed:.2}m/s dir=({:.2},{:.2},{:.2}) imp={impulse:.1} (vanilla={vanilla_min:.1}..{vanilla_max:.1})\n",
        aim_dir[0],
        aim_dir[1],
        aim_dir[2]
    );
}

/// Hook (`PickUpEvents::OnEnter`, `Kind::After`): immediately lift `GameplayRestriction.NoCameraControl`
/// during our VR Savage Sling so HMD tracking & look never lock while the native overhead lift plays!
pub(super) fn on_carry_pickup_enter(_call: &mut Call) {
    if !SLING_NATIVE_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let player = super::super::belt::player();
    if !player.is_null() {
        remove_status_effect(&player, "GameplayRestriction.NoCameraControl");
    }
}

/// Hook (`CanTransitionToThrowDecisions::ValidThrowNPCActionReleased`, `Kind::Override`):
/// holds `PickUp` -> `Aim` cleanly while both VR grips are held, and triggers `Throw` on VR swing-release!
pub(super) fn on_valid_throw_npc_released(call: &mut Call) {
    if !SLING_NATIVE_ACTIVE.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    call.set_result_bool(SLING_RELEASE_THROW.load(Ordering::Relaxed));
}

/// Hook (`AimDecisions::ToThrow`, `Kind::Override`):
/// allows VR swing-throwing in ANY direction even if an ally happens to sit in HMD gaze,
/// and never prematurely throws while grips are held.
pub(super) fn on_aim_to_throw(call: &mut Call) {
    if !SLING_NATIVE_ACTIVE.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    call.set_result_bool(SLING_RELEASE_THROW.load(Ordering::Relaxed));
}

/// Hook (`CarriedObjectDecisions::ToForceDropBody`, `Kind::Override`):
/// prevents accidental trigger (`RangedAttack`) touches from force-dropping the enemy mid-sling,
/// while still allowing clean drop if the player dies or explicit cancel is requested.
pub(super) fn on_carry_force_drop(call: &mut Call) {
    if !SLING_NATIVE_ACTIVE.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    if SLING_FORCE_DROP.load(Ordering::Relaxed) {
        call.set_result_bool(true);
        return;
    }
    let player = super::super::belt::player();
    let dead = !player.is_null() && super::super::belt::m::<bool>(&player, "IsDead", &[]).unwrap_or(false);
    call.set_result_bool(dead);
}

/// Hook (`ThrowDecisions::ExitCondition`, `Kind::Override`):
/// During VR Savage Sling, exits native `Throw` after 2 ticks (~22–33 ms) — just enough for
/// `ThrowEvents::OnEnter`'s `RagdollRequestCollectAnimPoseEvent` to snapshot our live in-hands NPC pose into PhysX —
/// eliminating the 189 ms canned 2D throw animation delay!
pub(super) fn on_throw_exit_condition(call: &mut Call) {
    if !SLING_THROW_ARMED.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    let ticks = SLING_THROW_EXIT_TICKS.fetch_add(1, Ordering::Relaxed);
    call.set_result_bool(ticks >= 2);
}

/// Hook (`ThrowEvents::OnExit`, `Kind::Override`):
/// executes Cyberpunk's exact 4 native throw launch calls using our captured VR two-hand swing vector & impulse,
/// launching right from V's live in-hands release pose and triggering native `OnThrownNPCRagdollImpact`!
pub(super) fn on_throw_events_exit(call: &mut Call) {
    if !SLING_THROW_ARMED.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    let live_body = cvr_rig::vrik::sling_carry::live_body_world_pos();
    // Detach NPC root override immediately so PhysX owns the flying ragdoll, while keeping `sling_carry` active in
    // `Phase::Releasing` until `BodyCarrying == 0` so `ReleaseEvents` never suspends or snaps V's unlocked VR arms!
    cvr_rig::vrik::sling_carry::detach_npc();

    let taken = with_fin(|s| {
        let armed = s.armed_throw.take();
        s.sling = None;
        clear_sling_atomics();
        if armed.is_some() {
            s.slings_thrown += 1;
            s.executions += 1;
        }
        sync_async_flags(s, s.clock);
        armed
    });
    let Some(armed) = taken else {
        call.original();
        return;
    };
    let npc = armed.target.lock();
    if npc.is_null() {
        call.original();
        return;
    }

    // Exact native `ThrowEvents::OnExit` launch (`carriedObject.script:1415-1419`) with VR swing vector!
    rt::call(&npc, "SetDisableRagdoll", &[A::B(false), A::B(true)]);
    if let Some(ev) = rt::global_call("CreateForceRagdollNoPowerPoseEvent", &[A::Name(cname("CarriedObect_Throw"))]) {
        let h = Val::of(&ev).handle();
        if !h.is_null() {
            rt::call(&npc, "QueueEvent", &[A::H(&h)]);
        }
    }
    let (pos, passes) = match live_body {
        Some((p, passes)) => (p, passes),
        None => (npc_world_pos(&npc).unwrap_or(armed.origin), cvr_rig::vrik::sling_carry::applied_passes()),
    };
    with_fin(|s| {
        s.last_thrown = Some((armed.eid, WeakHandle::from_handle(&npc), pos, armed.dir));
    });
    let pos4 = [pos[0] as f32, pos[1] as f32, pos[2] as f32, 1.0];
    let imp4 = [
        (armed.dir[0] * armed.impulse) as f32,
        (armed.dir[1] * armed.impulse) as f32,
        (armed.dir[2] * armed.impulse) as f32,
        0.0,
    ];
    if let Some(ev) = rt::global_call(
        "CreateRagdollApplyImpulseEvent",
        &[A::P(pos4.as_ptr().cast()), A::P(imp4.as_ptr().cast()), A::N(10000.0)],
    ) {
        let h = Val::of(&ev).handle();
        let ds = super::super::game_system("GetDelaySystem");
        if !h.is_null() && !ds.is_null() {
            rt::call(&ds, "DelayEvent", &[A::H(&npc), A::H(&h), A::N(0.06), A::B(false)]);
        }
    }
    rt::call(&npc, "OnNPCThrown", &[A::D]);
    call.skip();

    cvr_host::log!(
        "[vr_perks] Native Savage Sling launched (instant VR ThrowEvents::OnExit): target={:#x} dir=({:.2},{:.2},{:.2}) imp={:.1} swing={:.2}m/s passes={passes} origin=({:.2},{:.2},{:.2}) (vanilla={:.1}..{:.1})\n",
        armed.eid,
        armed.dir[0],
        armed.dir[1],
        armed.dir[2],
        armed.impulse,
        armed.swing_speed,
        pos[0],
        pos[1],
        pos[2],
        armed.vanilla_min,
        armed.vanilla_max
    );
}

/// Trigger native `ForceDropBodyEvents` when grips are released gently without a swing (or on 5 s timeout):
/// removes `BaseStatusEffect.ThrownNPC`, enables ragdoll so the body drops cleanly at V's feet, and unmounts.
fn request_native_sling_drop(eid: u64, target: &WeakHandle, speed: f64, now: f64, reason: &'static str) {
    cvr_rig::vrik::sling_carry::set_phase(cvr_rig::vrik::sling_carry::Phase::Releasing);
    let npc = target.lock();
    let drop_pos = cvr_rig::vrik::sling_carry::live_body_world_pos()
        .map(|(p, _)| p)
        .unwrap_or_else(|| if !npc.is_null() { npc_world_pos(&npc).unwrap_or([0.0; 3]) } else { [0.0; 3] });
    with_fin(|s| {
        if let Some(g) = s.sling.as_mut() {
            g.release_requested_at = Some(now);
        }
        s.armed_throw = None;
        if !npc.is_null() {
            s.last_thrown = Some((eid, target.clone(), drop_pos, [0.0; 3]));
        }
        SLING_THROW_ARMED.store(false, Ordering::Relaxed);
        SLING_RELEASE_THROW.store(false, Ordering::Relaxed);
        SLING_FORCE_DROP.store(true, Ordering::Relaxed);
        sync_async_flags(s, now);
    });
    cvr_rig::vrik::haptics::play_continuous(3, 0.25, 35.0);
    cvr_host::log!(
        "[vr_perks] Native Savage Sling gentle drop ({reason}, speed={speed:.2}m/s < {SLING_MIN_THROW_SPEED:.2}): target={eid:#x} -> ForceDropBody\n"
    );
}

/// Per-frame tracker while native Savage Sling is lifting/holding an enemy overhead:
/// samples both VR hands in world space, monitors `BodyCarrying`, warns at 4.5 s, and either throws on VR swing
/// or drops naturally at V's feet (`ForceDropBody`) when released gently without a swing.
fn drive_active_native_sling(ctx: &VrPerkContext) {
    let carry_state = super::super::vrik::body_carrying_state();
    let kin = both_hands_model_kinematics(&ctx.player);

    enum Action {
        None,
        ArmThrow { eid: u64, target: WeakHandle, vel: V3, speed: f64, eye: V3, fwd: V3, reason: &'static str },
        GentleDrop { eid: u64, target: WeakHandle, speed: f64, reason: &'static str },
        Cleanup(&'static str),
    }

    let action = with_fin(|s| {
        let Some(g) = s.sling.as_mut() else {
            return Action::None;
        };
        if carry_state != 0 {
            g.seen_mounted = true;
        }
        // Retry resolving the NPC's pose descriptor if it wasn't available on frame 0 before Mount settled.
        if !g.desc_bound {
            let npc = g.target.lock();
            if !npc.is_null() {
                let d = resolve_npc_descriptor(&npc);
                if d != 0 {
                    cvr_rig::vrik::sling_carry::bind_descriptor(npc.instance as usize, d);
                    g.desc_bound = true;
                }
            }
        }
        // Enter unlocked 6DoF Holding as soon as native PickUp arrives in Aim (`carry_state == 5`)!
        if carry_state == 5
            && g.release_requested_at.is_none()
            && cvr_rig::vrik::sling_carry::current_phase() == cvr_rig::vrik::sling_carry::Phase::Lifting
        {
            cvr_rig::vrik::sling_carry::set_phase(cvr_rig::vrik::sling_carry::Phase::Holding);
        }
        let elapsed = ctx.now - g.started;

        // If CarriedObject exited cleanly (or failed to start within 1.4 s), clear native sling state.
        let was_mounted = g.seen_mounted;
        if (was_mounted && carry_state == 0) || (!was_mounted && elapsed > 1.4) {
            let npc = g.target.lock();
            if !was_mounted && !npc.is_null() {
                rt::call(&npc, "SetDisableRagdoll", &[A::B(false), A::B(true)]);
            }
            s.sling = None;
            s.armed_throw = None;
            clear_sling_atomics();
            sync_async_flags(s, ctx.now);
            return Action::Cleanup(if was_mounted { "carry_exited" } else { "mount_timeout" });
        }

        // If release/drop was already requested, detach NPC pose buffer once ForceDropBody enters Drop/Release,
        // and wait for ThrowEvents::OnExit or ForceDropBody exit (2.5 s safety net).
        if let Some(rel_t) = g.release_requested_at {
            if !SLING_THROW_ARMED.load(Ordering::Relaxed)
                && cvr_rig::vrik::sling_carry::holds_npc()
                && (carry_state == 4 || (carry_state == 3 && ctx.now - rel_t >= 0.06))
            {
                cvr_rig::vrik::sling_carry::detach_npc();
            }
            if ctx.now - rel_t > 2.5 {
                s.sling = None;
                s.armed_throw = None;
                clear_sling_atomics();
                sync_async_flags(s, ctx.now);
                return Action::Cleanup("throw_exit_timeout");
            }
            return Action::None;
        }

        // Record live two-hand kinematics in player entity model space (100% immune to walking/sprinting/turning!).
        let (eye, fwd) = if let Some((mid_model, eye, fwd)) = kin {
            push_sling_model_sample(&mut g.prev_pos_model, &mut g.ema_vel, &mut g.samples, mid_model, ctx.now, ctx.dt);
            (eye, fwd)
        } else {
            let pf = super::super::belt::m::<[f32; 4]>(&ctx.player, "GetWorldForward", &[])
                .map(|f| norm([f64::from(f[0]), f64::from(f[1]), 0.0]))
                .unwrap_or([0.0, 1.0, 0.0]);
            let pp = npc_world_pos(&ctx.player).unwrap_or([0.0; 3]);
            (add(pp, [0.0, 0.0, 1.55]), pf)
        };

        let (vel_model, speed) = compute_vr_sling_velocity(&g.samples);
        let vel = model_vec_to_world(&ctx.player, vel_model);

        // Release detection (no hold timeout — carry NPC indefinitely while grips remain held):
        // - During a fast physical swing (>= 1.8 m/s): trigger throw the instant EITHER grip releases (0 ms latency!).
        // - Otherwise require BOTH grips released (< 0.35):
        //     * speed >= SLING_MIN_THROW_SPEED (1.15 m/s) -> native VR directional Throw!
        //     * speed <  SLING_MIN_THROW_SPEED            -> native ForceDropBody (drops cleanly at feet!).
        let both_released = ctx.weapon_grip < SLING_RELEASE_THRESH && ctx.support_grip < SLING_RELEASE_THRESH;
        let either_released = ctx.weapon_grip < SLING_RELEASE_THRESH || ctx.support_grip < SLING_RELEASE_THRESH;
        if either_released && speed >= SLING_FAST_SWING_SINGLE_RELEASE {
            return Action::ArmThrow {
                eid: g.eid,
                target: g.target.clone(),
                vel,
                speed,
                eye,
                fwd,
                reason: "vr_swing",
            };
        }
        if both_released {
            if speed >= SLING_MIN_THROW_SPEED {
                return Action::ArmThrow {
                    eid: g.eid,
                    target: g.target.clone(),
                    vel,
                    speed,
                    eye,
                    fwd,
                    reason: "vr_toss",
                };
            }
            return Action::GentleDrop {
                eid: g.eid,
                target: g.target.clone(),
                speed,
                reason: "gentle_release",
            };
        }

        Action::None
    });

    match action {
        Action::ArmThrow { eid, target, vel, speed, eye, fwd, reason } => {
            arm_native_sling_throw(&ctx.player, eid, &target, vel, speed, eye, fwd, ctx.now, reason);
        }
        Action::GentleDrop { eid, target, speed, reason } => {
            request_native_sling_drop(eid, &target, speed, ctx.now, reason);
        }
        Action::Cleanup(why) => {
            cvr_rig::vrik::sling_carry::end();
            cvr_host::log!("[vr_perks] Native Savage Sling state cleared ({why}, carry={carry_state})\n");
        }
        Action::None => {}
    }
}

// ------------------------------------------------------------------ #49 Pounce (NO Vignette, NO Hard Horizon!)
fn compute_pounce_dest(player: &Handle, target_pos: V3) -> Option<(V3, V3, f32)> {
    let p_pos = npc_world_pos(player)?;
    let delta = [target_pos[0] - p_pos[0], target_pos[1] - p_pos[1], 0.0];
    let d_xy = (delta[0] * delta[0] + delta[1] * delta[1]).sqrt();
    if d_xy < 0.55 {
        return None;
    }
    let dir = [delta[0] / d_xy, delta[1] / d_xy, 0.0];
    let stop_dist = (d_xy - POUNCE_STANDOFF).max(0.25);
    let mut dest = [p_pos[0] + dir[0] * stop_dist, p_pos[1] + dir[1] * stop_dist, target_pos[2]];

    let sq = super::super::game_system("GetSpatialQueriesSystem");
    if !sq.is_null() {
        let from_chest = [p_pos[0], p_pos[1], p_pos[2] + 1.0];
        let to_chest = [dest[0], dest[1], dest[2] + 1.0];
        if let Ok(Some(hit)) = super::super::view::raycast(
            sq.instance,
            "SyncRaycastByQueryPreset",
            from_chest,
            to_chest,
            "PlayerBlocker",
            &[Value::Bool(true), Value::Bool(false)],
        ) {
            let d_hit = dist3(from_chest, hit);
            if d_hit < 0.45 {
                return None;
            }
            let safe = (d_hit - POUNCE_WALL_CLEARANCE).max(0.15);
            dest = [p_pos[0] + dir[0] * safe, p_pos[1] + dir[1] * safe, hit[2] - 1.0];
        }
        let g_from = [dest[0], dest[1], dest[2] + 1.2];
        let g_to = [dest[0], dest[1], dest[2] - 2.4];
        match super::super::view::raycast(
            sq.instance,
            "SyncRaycastByCollisionGroup",
            g_from,
            g_to,
            "Static",
            &[Value::Bool(false), Value::Bool(false)],
        ) {
            Ok(Some(ground)) => {
                dest[2] = ground[2] + 0.04;
            }
            _ => return None,
        }
    }

    let yaw = super::super::belt::m::<[f32; 4]>(player, "GetWorldForward", &[])
        .map(|f| (-f[0]).atan2(f[1]).to_degrees())
        .unwrap_or(0.0);
    Some((p_pos, dest, yaw))
}

// ------------------------------------------------------------------ Main Per-Frame Tick
pub(super) fn tick(ctx: &VrPerkContext) {
    let active_play = ctx.is_gameplay_active() && !ctx.in_vehicle && !ctx.in_scanner;
    let kind_opt = if active_play { active_finisher_kind(ctx) } else { None };
    let can_pounce = active_play && ctx.has(PerkId::Pounce, 1) && (ctx.weapon_class == WeaponClass::Throwable || ctx.is_throwable);
    let want_scan = kind_opt.is_some() || can_pounce;

    // Fast-path: zero mutex locks and zero RTTI calls when no finisher perk applies AND no async/cue state is live!
    if !want_scan && !PENDING_ASYNC.load(Ordering::Relaxed) && !HAS_ACTIVE_CUE.load(Ordering::Relaxed) {
        if VR_HANDLES_FINISHER.load(Ordering::Relaxed) {
            VR_HANDLES_FINISHER.store(false, Ordering::Relaxed);
        }
        return;
    }

    // 1. Process fallback pending native finishers, 4.0 s execution window expiry, deferred impulses & slow-mo timers.
    let (pending_native, expired_exec, ready_impulses) = if PENDING_ASYNC.load(Ordering::Relaxed) {
        with_fin(|s| {
            s.clock = ctx.now;
            let pending: Vec<PendingNativeFinisher> = if !s.pending_native.is_empty() {
                s.pending_native.drain(..).filter(|p| ctx.now - p.queued_at < 0.75).collect()
            } else {
                Vec::new()
            };
            let expired = if let Some(ex) = s.active_exec.as_ref() {
                let npc = ex.target.lock();
                let dead_or_gone = npc.is_null() || super::super::belt::m::<bool>(&npc, "IsDead", &[]).unwrap_or(true);
                if !active_play || dead_or_gone || ctx.now >= ex.ends_at {
                    s.active_exec.take()
                } else {
                    None
                }
            } else {
                None
            };
            if s.active_exec.is_none() && s.exec_slowmo_on && expired.is_none() {
                unset_time_dilation("VRPerk_FinisherSlow");
                s.exec_slowmo_on = false;
            }
            if s.pounce_slowmo_on && (!active_play || ctx.now >= s.pounce_slowmo_until) {
                unset_time_dilation("VRPerk_Pounce");
                s.pounce_slowmo_on = false;
            }
            let mut ready = Vec::new();
            if !s.deferred_impulses.is_empty() {
                let mut keep = Vec::new();
                for mut imp in s.deferred_impulses.drain(..) {
                    if imp.frames_left <= 1 {
                        ready.push(imp);
                    } else {
                        imp.frames_left -= 1;
                        keep.push(imp);
                    }
                }
                s.deferred_impulses = keep;
            }
            sync_async_flags(s, ctx.now);
            (pending, expired, ready)
        })
    } else {
        (Vec::new(), None, Vec::new())
    };

    for pending in pending_native {
        finish_pending_native(&ctx.player, pending, None, 0.0, ctx.now);
    }
    if let Some(ex) = expired_exec {
        finish_execution_window(&ctx.player, ex, ctx.now);
    }

    for imp in ready_impulses {
        let npc = imp.target.lock();
        if !npc.is_null() {
            if let Some(ev) = rt::global_call(
                "CreateRagdollApplyImpulseEvent",
                &[A::P(imp.at.as_ptr().cast()), A::P(imp.impulse.as_ptr().cast()), A::N(f64::from(imp.radius))],
            ) {
                let h = Val::of(&ev).handle();
                if !h.is_null() {
                    rt::call(&npc, "QueueEvent", &[A::H(&h)]);
                }
            }
        }
    }

    // 1b. Drive active native Savage Sling carry BEFORE `!want_scan` early exit (weapon is temporarily unequipped during Carry!).
    if active_play && SLING_NATIVE_ACTIVE.load(Ordering::Relaxed) {
        drive_active_native_sling(ctx);
    }

    if !active_play || !want_scan {
        if VR_HANDLES_FINISHER.load(Ordering::Relaxed) {
            VR_HANDLES_FINISHER.store(false, Ordering::Relaxed);
        }
        with_fin(|s| {
            s.clock = ctx.now;
            s.target = None;
            if !active_play {
                s.pounce_dash = None;
            }
            update_cue(ctx, s);
            sync_async_flags(s, ctx.now);
        });
        return;
    }

    // 2. Drive active #49 Pounce dash interpolation (NO vignette, NO hard horizon, NO camera rotation!).
    let live_pounce_target = if ACTION_ACTIVE.load(Ordering::Relaxed) {
        with_fin(|s| s.pounce_dash.as_ref().map(|d| d.target.clone()))
            .and_then(|wh| {
                let h = wh.lock();
                (!h.is_null()).then(|| npc_world_pos(&h)).flatten()
            })
    } else {
        None
    };
    let active_dash = if ACTION_ACTIVE.load(Ordering::Relaxed) {
        with_fin(|s| {
            let Some(d) = s.pounce_dash.as_mut() else { return None };
            let mut cur_dest = d.dest;
            if let Some(tp) = live_pounce_target {
                let sx = tp[0] - d.orig_target[0];
                let sy = tp[1] - d.orig_target[1];
                if (sx * sx + sy * sy).sqrt() <= 0.85 {
                    cur_dest[0] += sx;
                    cur_dest[1] += sy;
                }
            }
            d.elapsed += ctx.dt;
            let u = (d.elapsed / POUNCE_DASH_DUR).clamp(0.0, 1.0);
            let smooth = u * u * (3.0 - 2.0 * u);
            let pos = [
                d.start[0] + (cur_dest[0] - d.start[0]) * smooth,
                d.start[1] + (cur_dest[1] - d.start[1]) * smooth,
                d.start[2] + (cur_dest[2] - d.start[2]) * smooth,
            ];
            let yaw = d.yaw;
            let done = u >= 1.0;
            if done {
                s.pounce_dash = None;
                set_time_dilation("VRPerk_Pounce", 0.35);
                s.pounce_slowmo_on = true;
                s.pounce_slowmo_until = ctx.now + POUNCE_SLOWMO_DUR;
            }
            sync_async_flags(s, ctx.now);
            Some((pos, yaw, done))
        })
    } else {
        None
    };
    if let Some((pos, yaw, done)) = active_dash {
        let tf = super::super::game_system("GetTeleportationFacility");
        if !tf.is_null() {
            let to = [pos[0] as f32, pos[1] as f32, pos[2] as f32, 1.0];
            let rot = [0.0f32, 0.0, yaw];
            ink::call(&tf, "Teleport", &[Value::Handle(&ctx.player), Value::Ptr(to.as_ptr().cast()), Value::Ptr(rot.as_ptr().cast())]);
        }
        if done {
            cvr_rig::vrik::haptics::play_envelope(ctx.weapon_hand_mask, 8, [(0.65, 24.0), (0.35, 32.0), (0.0, 0.0)]);
        }
    }

    // 3. Scan for nearest eligible VR finisher target (skip while actively slashing inside the 4.0 s execution window).
    let (should_scan, dev_force, has_target, has_sling) = with_fin(|s| {
        s.clock = ctx.now;
        let skip_unarmed_idle = ctx.weapon_class == WeaponClass::None && !ctx.in_combat && !s.dev_force_eligible;
        let interval = if s.target.is_some() {
            SCAN_INTERVAL_LOCKED
        } else if ctx.in_combat || s.dev_force_eligible {
            SCAN_INTERVAL_COMBAT
        } else {
            SCAN_INTERVAL_IDLE
        };
        s.scan_timer += ctx.dt;
        let do_scan = s.active_exec.is_none() && s.sling.is_none() && !skip_unarmed_idle && s.scan_timer >= interval;
        if do_scan {
            s.scan_timer = 0.0;
        }
        (do_scan, s.dev_force_eligible, s.target.is_some(), s.sling.is_some())
    });

    if should_scan {
        let max_range = if can_pounce { POUNCE_MAX_RANGE } else { STRIKE_RANGE };
        let player_pos = npc_world_pos(&ctx.player).unwrap_or([0.0; 3]);
        let gaze_dir = eye_world_pose().map(|(_, f)| f).unwrap_or([0.0, 1.0, 0.0]);
        let cos_25 = 25.0f64.to_radians().cos();

        let mut best: Option<EligibleTarget> = None;
        for npc in scan_enemy_npcs(&ctx.player, max_range) {
            let eid = super::super::frame_entity_id(&npc).unwrap_or(0);
            if eid == 0 || !is_npc_vr_finisher_eligible(&ctx.player, &npc, dev_force) {
                continue;
            }
            let Some(wp) = npc_world_pos(&npc) else { continue };
            let d = dist3(player_pos, wp);
            let pounce_only = d > STRIKE_RANGE;
            if pounce_only {
                if !can_pounce || !(POUNCE_MIN_RANGE..=POUNCE_MAX_RANGE).contains(&d) {
                    continue;
                }
                let approx_chest = [wp[0], wp[1], wp[2] + 1.24];
                let to_npc = norm(sub(approx_chest, add(player_pos, [0.0, 0.0, 1.5])));
                if dot(gaze_dir, to_npc) < cos_25 {
                    continue;
                }
            } else if kind_opt.is_none() {
                continue;
            }
            if best.as_ref().is_some_and(|b| d >= b.dist) {
                continue;
            }
            let slot_comp = npc_slot_component(&npc);
            let (chest_pos, head_pos) = resolve_npc_bones(&npc, &slot_comp, wp);
            let k_fin = kind_opt.unwrap_or(FinisherKind::ActOfMercy);
            best = Some(EligibleTarget {
                eid,
                handle: WeakHandle::from_handle(&npc),
                slot_comp: WeakHandle::from_handle(&slot_comp),
                kind: k_fin,
                world_pos: wp,
                chest_pos,
                head_pos,
                dist: d,
                pounce_only,
            });
        }

        let handles_now = best.as_ref().is_some_and(|b| !b.pounce_only);
        if VR_HANDLES_FINISHER.load(Ordering::Relaxed) != handles_now {
            VR_HANDLES_FINISHER.store(handles_now, Ordering::Relaxed);
        }
        let new_target_tick = with_fin(|s| {
            let mut buzz = false;
            if let Some(b) = &best {
                if s.last_announced_eid != b.eid {
                    s.last_announced_eid = b.eid;
                    buzz = true;
                }
            } else {
                s.last_announced_eid = 0;
            }
            s.target = best;
            sync_async_flags(s, ctx.now);
            buzz
        });
        if new_target_tick {
            cvr_rig::vrik::haptics::play_continuous(ctx.weapon_hand_mask, 0.24, 22.0);
        }
    }

    // 4. Check #49 Pounce activation (Trigger + Grip chord).
    let pounce_chord = ctx.weapon_trigger_held() && ctx.weapon_grip_held();
    let trigger_pounce_target = if can_pounce && (has_target || pounce_chord) {
        with_fin(|s| {
            let edge = pounce_chord && !s.prev_pounce_chord;
            s.prev_pounce_chord = pounce_chord;
            if !edge || s.pounce_dash.is_some() {
                return None;
            }
            let t = s.target.as_ref()?;
            if (POUNCE_MIN_RANGE..=POUNCE_MAX_RANGE).contains(&t.dist) {
                Some((t.eid, t.world_pos, t.handle.clone()))
            } else {
                None
            }
        })
    } else {
        None
    };
    if let Some((tid, tpos, thandle)) = trigger_pounce_target {
        if let Some((start, dest, yaw)) = compute_pounce_dest(&ctx.player, tpos) {
            with_fin(|s| {
                s.pounce_dash = Some(PounceDash {
                    start,
                    dest,
                    orig_target: tpos,
                    target: thandle,
                    yaw,
                    elapsed: 0.0,
                });
                s.pounces += 1;
                sync_async_flags(s, ctx.now);
            });
            play_sound_on(&ctx.player, "lcm_player_dash");
            cvr_rig::vrik::haptics::play_envelope(ctx.weapon_hand_mask, 8, [(0.75, 25.0), (0.30, 35.0), (0.0, 0.0)]);
            cvr_host::log!("[vr_perks] Pounce dash started -> target={tid:#x}\n");
        }
    }

    // 5. #50 Act of Mercy: physical knife-yank gesture (Grip held + fast pull away within 1.45 m).
    let hand_pos_opt = if ctx.has(PerkId::ActOfMercy, 1) && ctx.weapon_grip_held() && (has_target || should_scan) {
        hand_world_pos(ctx)
    } else {
        None
    };
    let yank_exec = if ctx.has(PerkId::ActOfMercy, 1) && ctx.weapon_grip_held() && hand_pos_opt.is_some() {
        with_fin(|s| {
            let hp = hand_pos_opt?;
            let prev = s.prev_hand_pos.replace(hp);
            let (Some(pp), Some(t)) = (prev, s.target.as_ref()) else { return None };
            if t.kind != FinisherKind::ActOfMercy || t.pounce_only || t.dist > 1.45 || ctx.dt <= 1e-4 {
                return None;
            }
            let vel = mul(sub(hp, pp), 1.0 / ctx.dt);
            let away = norm(sub(hp, t.chest_pos));
            if dot(vel, away) >= 1.6 {
                Some((t.handle.clone(), t.chest_pos, away))
            } else {
                None
            }
        })
    } else {
        None
    };
    if let Some((wh, chest, away)) = yank_exec {
        let npc = wh.lock();
        if !npc.is_null() {
            execute_atomic_finisher(
                &ctx.player,
                &ctx.weapon,
                &npc,
                None,
                None,
                FinisherKind::ActOfMercy,
                chest,
                away,
                None,
                true,
                ctx.weapon_hand_mask,
                ctx.has(PerkId::FlashOfSteel, 1),
                ctx.now,
                0.0,
            );
        }
    }

    // 6. #13 Savage Sling Native Two-Grip Lift (`LG + RG` rising edge within `SLING_GRAB_RANGE`).
    let both_grips_now = ctx.weapon_grip_held() && ctx.support_grip_held();
    let start_sling_target = if !has_sling && ctx.has(PerkId::SavageSling, 1) {
        with_fin(|s| {
            let edge = both_grips_now && !s.prev_both_grips;
            s.prev_both_grips = both_grips_now;
            if !edge || s.sling.is_some() || s.active_exec.is_some() {
                return None;
            }
            let t = s.target.as_ref()?;
            if t.kind == FinisherKind::SavageSling && !t.pounce_only && t.dist <= SLING_GRAB_RANGE {
                Some((t.eid, t.handle.clone()))
            } else {
                None
            }
        })
    } else {
        with_fin(|s| s.prev_both_grips = both_grips_now);
        None
    };
    if let Some((eid, wh)) = start_sling_target {
        let npc = wh.lock();
        if !npc.is_null() {
            start_native_savage_sling(&ctx.player, &npc, ctx.player_eid, eid, ctx.now);
        }
    }

    // 7. Refresh live Chest & Head bones at 90 FPS ONLY when a target or active cue exists!
    if HAS_ACTIVE_CUE.load(Ordering::Relaxed) {
        with_fin(|s| {
            if let Some(t) = s.target.as_mut() {
                let npc = t.handle.lock();
                if !npc.is_null() && !super::super::belt::m::<bool>(&npc, "IsDead", &[]).unwrap_or(true) {
                    if let Some(wp) = npc_world_pos(&npc) {
                        let slot_comp = t.slot_comp.lock();
                        let (chest, head) = resolve_npc_bones(&npc, &slot_comp, wp);
                        t.world_pos = wp;
                        t.chest_pos = chest;
                        t.head_pos = head;
                    }
                } else {
                    s.target = None;
                }
            }
            update_cue(ctx, s);
            sync_async_flags(s, ctx.now);
        });
    }
}

#[inline]
pub(super) fn action_active() -> bool {
    ACTION_ACTIVE.load(Ordering::Relaxed)
}

#[inline]
pub(super) fn flash_of_steel_active(_now: f64) -> bool {
    FLASH_OF_STEEL_ACTIVE.load(Ordering::Relaxed)
}

pub(super) fn on_menu_or_pause(ctx: &VrPerkContext) {
    VR_HANDLES_FINISHER.store(false, Ordering::Relaxed);
    let stopped_exec = with_fin(|s| {
        if s.exec_slowmo_on {
            unset_time_dilation("VRPerk_FinisherSlow");
            s.exec_slowmo_on = false;
        }
        if s.pounce_slowmo_on {
            unset_time_dilation("VRPerk_Pounce");
            s.pounce_slowmo_on = false;
        }
        s.pounce_dash = None;
        let ex = s.active_exec.take();
        hide_cue(&mut s.cue, ctx.now);
        sync_async_flags(s, ctx.now);
        ex
    });
    if let Some(ex) = stopped_exec {
        finish_execution_window(&ctx.player, ex, ctx.now);
    }
}

pub(super) fn detach() {
    VR_HANDLES_FINISHER.store(false, Ordering::Relaxed);
    ACTION_ACTIVE.store(false, Ordering::Relaxed);
    FLASH_OF_STEEL_ACTIVE.store(false, Ordering::Relaxed);
    PENDING_ASYNC.store(false, Ordering::Relaxed);
    HAS_ACTIVE_CUE.store(false, Ordering::Relaxed);
    HAS_PENDING_NATIVE.store(false, Ordering::Relaxed);
    ACTIVE_EXEC_TID.store(0, Ordering::Relaxed);
    clear_sling_atomics();
    cvr_rig::vrik::sling_carry::end();
    with_fin(|s| {
        if s.exec_slowmo_on {
            unset_time_dilation("VRPerk_FinisherSlow");
        }
        if s.pounce_slowmo_on {
            unset_time_dilation("VRPerk_Pounce");
        }
        despawn_chest_marker(&mut s.cue.chest);
        clear_mappin_hint(&mut s.cue.hint);
        *s = FinisherState::default();
    });
}

pub(super) fn dev_status() -> String {
    let carry = super::super::vrik::body_carrying_state();
    let sling_phase = cvr_rig::vrik::sling_carry::current_phase();
    let sling_arm_w = cvr_rig::vrik::sling_carry::current_arm_weight();
    let sling_passes = cvr_rig::vrik::sling_carry::applied_passes();
    let live_body = cvr_rig::vrik::sling_carry::live_body_world_pos();
    let (base, exec_wh, thrown_info) = with_fin(|s| {
        let base = format!(
            "fin(target={} kind={:?} dist={:.2} chestVis={} hintVis={} execWin={}({}) carry={} slingHeld={} slingPhase={sling_phase:?} armW={sling_arm_w:.2} slingPasses={sling_passes} slingRel={} exec={} sling={} pounce={} force={})",
            s.target.as_ref().map_or(0, |t| t.eid),
            s.target.as_ref().map(|t| t.kind),
            s.target.as_ref().map_or(-1.0, |t| t.dist),
            s.cue.chest.visible,
            s.cue.hint.visible,
            s.active_exec.is_some(),
            s.active_exec.as_ref().map_or(0, |e| e.slashes),
            carry,
            s.sling.is_some(),
            SLING_RELEASE_THROW.load(Ordering::Relaxed),
            s.executions,
            s.slings_thrown,
            s.pounces,
            s.dev_force_eligible
        );
        (
            base,
            s.active_exec.as_ref().map(|e| (e.target.clone(), e.anchor_pos)),
            s.last_thrown.clone(),
        )
    });
    let mut out = base;
    if let Some((lb, _)) = live_body {
        out.push_str(&format!(" liveBody=({:.2},{:.2},{:.2})", lb[0], lb[1], lb[2]));
    }
    if let Some((wh, anchor)) = exec_wh {
        let npc = wh.lock();
        if !npc.is_null() {
            out.push_str(&format!(" execTarget=[{}]", exec_target_diag(&npc, Some(anchor))));
        }
    }
    if let Some((eid, wh, launch_pos, launch_dir)) = thrown_info {
        let npc = wh.lock();
        if !npc.is_null() {
            if let Some(cur) = npc_world_pos(&npc) {
                let d = sub(cur, launch_pos);
                let dist = dot(d, d).sqrt();
                let horiz = [d[0], d[1], 0.0];
                let hdir = [launch_dir[0], launch_dir[1], 0.0];
                let align_xy = if dot(horiz, horiz) > 0.25 && dot(hdir, hdir) > 0.04 {
                    dot(norm(horiz), norm(hdir))
                } else {
                    0.0
                };
                let impacted = super::has_status_effect(&npc, "BaseStatusEffect.ImpactedThrownNPC");
                out.push_str(&format!(
                    " thrown({eid:#x} dist={dist:.2}m alignXY={align_xy:.2} impacted={impacted} pos=({:.1},{:.1},{:.1}))",
                    cur[0], cur[1], cur[2]
                ));
            }
        }
    }
    out
}

pub(super) fn dev(arg: &str) -> String {
    match arg {
        "force on" => {
            with_fin(|s| s.dev_force_eligible = true);
            "dev_force_eligible=true".into()
        }
        "force off" => {
            with_fin(|s| s.dev_force_eligible = false);
            "dev_force_eligible=false".into()
        }
        "exec" => {
            let pl = super::super::belt::player();
            let wpn = super::super::frame_active_weapon(&pl).unwrap_or_else(|_| Handle::null());
            let Some((wh, kind, chest, now)) = with_fin(|s| {
                let t = s.target.as_ref()?;
                Some((t.handle.clone(), t.kind, t.chest_pos, s.clock))
            }) else {
                return "no eligible VR finisher target in range".into();
            };
            let npc = wh.lock();
            if npc.is_null() {
                return "target handle expired".into();
            }
            let fwd = super::super::belt::m::<[f32; 4]>(&pl, "GetWorldForward", &[])
                .map(|f| norm([f64::from(f[0]), f64::from(f[1]), 0.15]))
                .unwrap_or([0.0, 1.0, 0.15]);
            let ok = start_execution_window(&pl, &wpn, &npc, None, Some("Chest".into()), kind, add(chest, [0.0, 0.0, 0.12]), fwd, 2, true, now, 14.0);
            format!("exec window started={ok} kind={kind:?} ({EXEC_WINDOW_SECS:.1}s)")
        }
        "slash" => {
            let Some((wh, slashes, anchor, now)) = with_fin(|s| {
                let ex = s.active_exec.as_ref()?;
                Some((ex.target.clone(), ex.slashes, ex.anchor_pos, s.clock))
            }) else {
                return "no active execution window".into();
            };
            let npc = wh.lock();
            if npc.is_null() {
                return "execution target expired".into();
            }
            let (shape, dir) = match slashes % 3 {
                1 => ("LeftTorso", [1.0, 0.0, 0.0]),
                2 => ("RightArm", [-1.0, 0.0, 0.0]),
                _ => ("Chest", [0.0, 1.0, 0.0]),
            };
            let hit_pos = add(npc_world_pos(&npc).unwrap_or(anchor), [0.0, 0.0, 1.25]);
            let ok = apply_execution_followup_slash(&npc, Some(shape.into()), hit_pos, dir, 14.0, now);
            format!("slash ok={ok} shape={shape} [{}]", exec_target_diag(&npc, Some(anchor)))
        }
        "sling" | "sling grab" => {
            let pl = super::super::belt::player();
            let peid = super::super::frame_entity_id(&pl).unwrap_or(0);
            let Some((eid, wh, now)) = with_fin(|s| {
                let t = s.target.as_ref()?;
                Some((t.eid, t.handle.clone(), s.clock))
            }) else {
                return "no eligible target".into();
            };
            let npc = wh.lock();
            if npc.is_null() {
                return "target handle expired".into();
            }
            let ok = start_native_savage_sling(&pl, &npc, peid, eid, now);
            format!("native sling lift ok={ok} target={eid:#x} carry={}", super::super::vrik::body_carrying_state())
        }
        s_arg if s_arg.starts_with("sling throw") => {
            let pl = super::super::belt::player();
            let Some((eid, target, now)) = with_fin(|s| {
                let g = s.sling.as_ref()?;
                Some((g.eid, g.target.clone(), s.clock))
            }) else {
                return "no active native sling hold".into();
            };
            let (eye, fwd) = eye_world_pose().unwrap_or(([0.0, 0.0, 1.5], [0.0, 1.0, 0.0]));
            let rest = s_arg.strip_prefix("sling throw").unwrap_or("").trim();
            let nums: Vec<f64> = rest.split_whitespace().filter_map(|p| p.parse::<f64>().ok()).collect();
            let (vel, spd) = if nums.len() >= 3 {
                let v = [nums[0], nums[1], nums[2]];
                (v, dot(v, v).sqrt())
            } else {
                (mul(norm([fwd[0], fwd[1], 0.22]), 4.5), 4.5)
            };
            arm_native_sling_throw(&pl, eid, &target, vel, spd, eye, fwd, now, "dev_cmd");
            format!("native sling throw armed target={eid:#x} speed={spd:.2}m/s carry={}", super::super::vrik::body_carrying_state())
        }
        "pounce" => {
            let pl = super::super::belt::player();
            let Some((_tid, tpos, thandle)) = with_fin(|s| s.target.as_ref().map(|t| (t.eid, t.world_pos, t.handle.clone()))) else {
                return "no eligible target".into();
            };
            let Some((start, dest, yaw)) = compute_pounce_dest(&pl, tpos) else {
                return "pounce blocked by obstacle or unsafe ground".into();
            };
            with_fin(|s| {
                s.pounce_dash = Some(PounceDash {
                    start,
                    dest,
                    orig_target: tpos,
                    target: thandle,
                    yaw,
                    elapsed: 0.0,
                });
                s.pounces += 1;
                sync_async_flags(s, s.clock);
            });
            play_sound_on(&pl, "lcm_player_dash");
            format!("pounce dash started -> ({:.2},{:.2},{:.2}) yaw={yaw:.1}", dest[0], dest[1], dest[2])
        }
        _ => dev_status(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_name_maps_to_exact_dismemberment_body_part() {
        assert_eq!(dismember_part_from_shape("Head"), Some("HEAD"));
        assert_eq!(dismember_part_from_shape("Neck"), Some("HEAD"));
        assert_eq!(dismember_part_from_shape("LeftForeArm"), Some("LEFT_ARM"));
        assert_eq!(dismember_part_from_shape("RightShoulder"), Some("RIGHT_ARM"));
        assert_eq!(dismember_part_from_shape("LeftUpLeg"), Some("LEFT_LEG"));
        assert_eq!(dismember_part_from_shape("RightLeg"), Some("RIGHT_LEG"));
        assert_eq!(dismember_part_from_shape("Chest"), Some("BODY"));
        assert_eq!(dismember_part_from_shape(""), None);
    }

    #[test]
    fn compute_dismemberment_prefers_native_shape_and_uses_bone_heights() {
        let npc_pos = [10.0, 20.0, 0.0];
        let npc_fwd = [0.0, 1.0, 0.0];
        // Native shape wins even if Z is lower (e.g. crouched enemy headshot!)
        assert_eq!(
            compute_dismemberment(FinisherKind::Bladerunner, Some("Head"), [10.0, 20.0, 0.9], npc_pos, Some(1.0), Some(0.6), [0.0, 1.0, 0.0], npc_fwd),
            Some(("HEAD", "CLEAN"))
        );
        // SavageSling uses COARSE wound type and maps arm shape cleanly
        assert_eq!(
            compute_dismemberment(FinisherKind::SavageSling, Some("LeftArm"), [10.0, 20.0, 1.2], npc_pos, Some(1.65), Some(1.25), [1.0, 0.0, 0.0], npc_fwd),
            Some(("LEFT_ARM", "COARSE"))
        );
        // Without shape name, uses live head_z bone height (crouched enemy at head_z=1.15 -> cut >= 0.91)
        assert_eq!(
            compute_dismemberment(FinisherKind::ActOfMercy, None, [10.0, 20.0, 1.05], npc_pos, Some(1.15), Some(0.75), [0.0, 1.0, 0.0], npc_fwd),
            Some(("HEAD", "CLEAN"))
        );
        // Lateral arm strike fallback without shape name
        assert_eq!(
            compute_dismemberment(FinisherKind::Bladerunner, None, [10.0, 20.0, 1.10], npc_pos, Some(1.70), Some(1.25), [1.0, 0.0, 0.0], npc_fwd),
            Some(("RIGHT_ARM", "CLEAN"))
        );
    }

    #[test]
    fn inplace_twitch_body_part_covers_all_hit_shapes() {
        let npc_pos = [0.0, 0.0, 0.0];
        assert_eq!(body_part_for_reaction(Some("Head"), [0.0, 0.0, 1.6], npc_pos, Some(1.65), Some(1.25)), 1);
        assert_eq!(body_part_for_reaction(Some("LeftArm"), [0.0, 0.0, 1.2], npc_pos, Some(1.65), Some(1.25)), 2);
        assert_eq!(body_part_for_reaction(Some("RightShoulder"), [0.0, 0.0, 1.3], npc_pos, Some(1.65), Some(1.25)), 3);
        assert_eq!(body_part_for_reaction(Some("Chest"), [0.0, 0.0, 1.2], npc_pos, Some(1.65), Some(1.25)), 4);
        assert_eq!(body_part_for_reaction(Some("LeftLeg"), [0.0, 0.0, 0.5], npc_pos, Some(1.65), Some(1.25)), 5);
        assert_eq!(body_part_for_reaction(Some("RightUpLeg"), [0.0, 0.0, 0.6], npc_pos, Some(1.65), Some(1.25)), 6);
    }

    #[test]
    fn xr_local_to_world_maps_right_up_forward() {
        let right = [1.0, 0.0, 0.0];
        let fwd = [0.0, 1.0, 0.0];
        let up = [0.0, 0.0, 1.0];
        // OpenXR (+X right, +Y up, -Z forward) -> Cyberpunk (+X right, +Y forward, +Z up)
        assert_eq!(xr_local_to_world_vec([0.5, 0.25, -1.0], right, fwd, up), [0.5, 1.0, 0.25]);
    }

    #[test]
    fn vr_sling_velocity_captures_apex_not_downward_tail_and_rejects_windup_or_jitter() {
        // 1. Overhead throw curving downward at release: grenade-style peak+neighbours captures the forward apex!
        let mut samples = VecDeque::new();
        let mut prev = None;
        let mut ema = [0.0; 3];
        // Build realistic 60 Hz overhead arc: forward (+Y) peak at t=1.06, curving down (-Z) at release t=1.12
        let pts = [
            (1.00, [0.0, 0.00, 1.90]),
            (1.02, [0.0, 0.06, 1.94]),
            (1.04, [0.0, 0.15, 1.96]),
            (1.06, [0.0, 0.25, 1.96]), // ~5.0 m/s pure forward apex!
            (1.08, [0.0, 0.34, 1.92]), // ~4.5 m/s slight drop
            (1.10, [0.0, 0.40, 1.84]), // curving down
            (1.12, [0.0, 0.43, 1.74]), // slowing & diving down on finger release
        ];
        for (i, &(t, p)) in pts.iter().enumerate() {
            let dt = if i == 0 { 0.02 } else { t - pts[i - 1].0 };
            push_sling_model_sample(&mut prev, &mut ema, &mut samples, p, t, dt);
        }
        let (vel, spd) = compute_vr_sling_velocity(&samples);
        assert!(spd >= 3.2, "expected overhead apex speed >= 3.2, got {spd}");
        assert!(vel[1] > 3.0 && vel[2] > -1.0, "must capture forward apex, not downward tail: vel={vel:?}");

        // 2. Small 6 cm head-nod jitter (or walking with stationary hands) must NOT trigger a throw!
        let mut jitter = VecDeque::new();
        let (mut jp, mut je) = (None, [0.0; 3]);
        for &(t, p) in &[(2.00, [0.0, 0.3, 1.50]), (2.04, [0.0, 0.3, 1.50]), (2.07, [0.01, 0.35, 1.53])] {
            push_sling_model_sample(&mut jp, &mut je, &mut jitter, p, t, 0.03);
        }
        let (_, spd_jitter) = compute_vr_sling_velocity(&jitter);
        assert!(spd_jitter < SLING_MIN_THROW_SPEED, "6 cm jitter must not trigger throw, got {spd_jitter}");

        // 3. Fast backward windup (-Y) followed by forward (+Y) throw must throw FORWARD (+Y)!
        let mut windup = VecDeque::new();
        let (mut wp, mut we) = (None, [0.0; 3]);
        let wpts = [
            (3.00, [0.0, 0.40, 1.6]),
            (3.02, [0.0, 0.25, 1.6]), // fast -7.5 m/s backward windup!
            (3.04, [0.0, 0.10, 1.6]),
            (3.06, [0.0, 0.08, 1.6]), // turn-around
            (3.08, [0.0, 0.18, 1.6]), // forward throw
            (3.10, [0.0, 0.28, 1.6]),
            (3.12, [0.0, 0.36, 1.6]),
        ];
        for &(t, p) in &wpts {
            push_sling_model_sample(&mut wp, &mut we, &mut windup, p, t, 0.02);
        }
        let (wvel, wspd) = compute_vr_sling_velocity(&windup);
        assert!(wspd >= 2.2 && wvel[1] > 2.2, "must throw forward (+Y), got vel={wvel:?} spd={wspd}");
    }

    #[test]
    fn vr_sling_throw_dir_and_impulse_scale_cleanly() {
        let cam_fwd = [0.0, 1.0, 0.0];
        // Active rightward level swing overrides camera forward with gentle ballistic lift
        let d_right = compute_vr_sling_throw_dir([4.0, 0.0, 0.0], 4.0, cam_fwd);
        assert!(d_right[0] > 0.98 && d_right[2] >= 0.08 && d_right[2] < 0.15, "d_right={d_right:?}");
        // Overhead downward-dipping throw on flat street stays gently above horizontal (never slams into toes!)
        let d_dip = compute_vr_sling_throw_dir([0.0, 3.0, -1.5], 3.35, cam_fwd);
        assert!(d_dip[1] > 0.95 && d_dip[2] >= 0.019, "flat-gaze throw must not dive into floor: d_dip={d_dip:?}");
        // Intentionally looking down off a roof (-35 deg) allows throwing downward!
        let d_roof = compute_vr_sling_throw_dir([0.0, 2.5, -2.0], 3.2, [0.0, 0.82, -0.57]);
        assert!(d_roof[2] < -0.35, "roof-gaze throw should go down: d_roof={d_roof:?}");
        // Impulse applies vanilla pitch attenuation and gentler 0.38..0.68x weighty curve
        let imp_flat_fast = scale_sling_impulse(5.5, 0.08, 99.58, 219.0);
        let imp_high_fast = scale_sling_impulse(5.5, 0.50, 99.58, 219.0);
        let imp_flat_light = scale_sling_impulse(1.15, 0.08, 99.58, 219.0);
        assert!(imp_flat_fast < 155.0 && imp_flat_fast > 135.0, "imp_flat_fast={imp_flat_fast}");
        assert!(imp_high_fast < imp_flat_fast - 30.0, "high arc must attenuate: {imp_high_fast} vs {imp_flat_fast}");
        assert!(imp_flat_light < imp_flat_fast * 0.62, "light toss must be gentler: {imp_flat_light}");
    }
}
