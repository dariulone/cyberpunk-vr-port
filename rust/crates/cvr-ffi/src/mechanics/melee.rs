//! mods/redscript/CyberpunkVRPort_Melee and the combat half of CyberpunkVRPort_Cyberware: VR motion melee.
//!
//! A swing is the weapon's real motion: the blade (grip to tip, a hit zone around it) or the arm cyberware's points are
//! swept from the last frame to this one against the NPCs the targeting system finds (each body an axis from 0.25 m to
//! 1.65 m), and a touch fires the game's own melee Attack_GameEffect at the touched body -- its reactions, blood, sound,
//! impulse and damage. A swing is begun on the stroke (its record: the combo chain's next light stroke, a strong one,
//! the weapon's own), each target hit once a stroke, the stamina its record costs spent, the strong arms' and mantis
//! blades' muscles pulsed for its duration. Enhanced melee multiplies the native damage of the player's own hits by
//! the combo (1..10 hits on one target within 5 s: x1..x2), two hands on a katana or a club (x2) and a fast stroke
//! (x1.5), matched in CalculateDamageVariants to the attack the swing registered and confirmed by the damage events.
//! The whoosh and the draw sound are the audio configs' events; the melee machine's light and strong attack inputs are
//! refused while physical melee is on; a melee weapon never idle-unequips; a deflected blow on the player counts toward
//! the deflect tutorial.
//!
//! The PlayerPuppet fields of the scripts are [`Combat`], per player; the gameHitEvent's ticket a map by the event.
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_rt as r;
use crate::script_call::{Owned, Value};
use crate::script_hooks::{Call, HookFn, Kind};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::collections::HashMap;
use std::sync::Mutex;

pub(super) type V3 = [f64; 3];
pub(super) type Item = [u64; 2];

#[inline]
pub(super) fn melee_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CVR_MELEE_TRACE").is_ok_and(|v| v == "1"))
}

#[inline]
pub(super) fn blade_combat_test_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CVR_BLADE_COMBAT_TEST").is_ok_and(|v| v == "1"))
}

pub(super) fn n(s: &str) -> A<'static> {
    A::Name(CName::hashed(s).0)
}
pub(super) fn v4(v: V3, w: f64) -> [f32; 4] {
    [v[0] as f32, v[1] as f32, v[2] as f32, w as f32]
}
pub(super) fn f3(v: [f32; 4]) -> V3 {
    [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])]
}
pub(super) fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub(super) fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub(super) fn mul(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub(super) fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn len(a: V3) -> f64 {
    dot(a, a).sqrt()
}
pub(super) fn dist(a: V3, b: V3) -> f64 {
    len(sub(a, b))
}
pub(super) fn norm(a: V3) -> V3 {
    let l = len(a);
    if l > 1e-9 {
        mul(a, 1.0 / l)
    } else {
        [0.0; 3]
    }
}
fn item_of(o: &Owned) -> Item {
    // SAFETY: an ItemID result (16 bytes).
    unsafe { *(o.as_ptr() as *const Item) }
}
pub(super) fn same_item(a: &Item, b: &Item) -> bool {
    a[0] == b[0] && (a[1] & 0xFFFF_FFFF_FFFF) == (b[1] & 0xFFFF_FFFF_FFFF)
}
pub(super) fn item_id(o: &Handle) -> Item {
    rt::call(o, "GetItemID", &[]).map_or([0, 0], |x| item_of(&x))
}
pub(super) fn entity_id(o: &Handle) -> u64 {
    super::belt::entity_hash(o).unwrap_or(0)
}
fn name_of(o: Option<Owned>) -> u64 {
    // SAFETY: a CName / TweakDBID result (8 bytes).
    o.map_or(0, |o| unsafe { *(o.as_ptr() as *const u64) })
}
pub(super) fn world_pos(o: &Handle) -> Option<V3> {
    super::belt::m::<[f32; 4]>(o, "GetWorldPosition", &[]).ok().map(f3)
}
fn native<T: crate::script_call::Ret>(name: &str, values: &[Value]) -> Option<T> {
    super::belt::native::<T>(name, values)
}
pub(super) fn real_time() -> f64 {
    f64::from(cvr_rig::vrik::cyberware_natives::melee_real_time())
}
/// EngineTime.ToFloat(GameInstance.GetSimTime()).
pub(super) fn sim_time() -> f64 {
    r::static_gi("GameInstance", "GetSimTime", &[])
        .and_then(|t| rt::static_num("EngineTime", "ToFloat", &[A::P(t.as_ptr().cast())]))
        .unwrap_or(0.0)
}
pub(super) fn holster_intent(_pl: &Handle) -> bool {
    super::holster::holster_intent_active(1.0)
}
/// VRPortGuardHands (formerly CyberpunkVRPort_Engine's vrport_haptics_shared.reds): which hands a guard or block
/// shakes -- 3 both for fists and arm implants in the right hand, 2 the right for another right weapon, 1 the left for
/// a left weapon alone that is not an implant, else 2.
pub(super) fn guard_hands(pl: &Handle) -> i32 {
    let weapon = super::belt::in_slot(pl, "AttachmentSlots.WeaponRight");
    if r::is_a(&weapon, "WeaponObject") {
        let id = item_id(&weapon);
        return if is_type(&id, "Wea_Fists") || is_type(&id, "Cyb_StrongArms") || is_type(&id, "Cyb_MantisBlades") { 3 } else { 2 };
    }
    let left = super::belt::in_slot(pl, "AttachmentSlots.WeaponLeft");
    if r::is_a(&left, "WeaponObject") {
        let id = item_id(&left);
        if !rt::static_call("WeaponObject", "IsCyberwareWeapon", &[A::P(id.as_ptr().cast())]).is_some_and(|o| Val::of(&o).bool()) {
            return 1;
        }
    }
    2
}
/// The weapon's item is of the type (gamedataItemType member), for the damage self-test.
pub(super) fn weapon_is_type(weapon: &Handle, t: &str) -> bool {
    !weapon.is_null() && is_type(&item_id(weapon), t)
}
fn is_type(item: &Item, t: &str) -> bool {
    rt::static_call("WeaponObject", "IsOfType", &[A::P(item.as_ptr().cast()), A::N(rt::enum_value("gamedataItemType", t))]).is_some_and(|o| Val::of(&o).bool())
}
/// The stat of an object (StatsSystem.GetStatValue(Cast<StatsObjectID>(id), stat)).
pub(super) fn stat(id: u64, s: &str) -> f64 {
    let stats = super::game_system("GetStatsSystem");
    let sid = [id, 0u64];
    rt::num(&stats, "GetStatValue", &[A::P(sid.as_ptr().cast()), A::N(rt::enum_value("gamedataStatType", s))]).unwrap_or(0.0)
}

/// Someone down but not dead.
struct Down {
    hostile: bool,
    boss: bool,
    mounted: bool,
}
fn lands_on(dead: bool, friendly: bool, active: bool, down: impl FnOnce() -> Option<Down>) -> bool {
    !dead && !friendly && (active || down().is_some_and(|d| d.hostile && !d.boss && !d.mounted))
}
/// Whether a melee blow lands on this person: someone `active`, or a hostile one who is down and not dead (defeated,
/// unconscious), whom the game's IsActive leaves out.
pub(super) fn struck(pl: &Handle, npc: &Handle, active: bool) -> bool {
    use super::blade_protocol::impact;
    let friendly = super::blade::sb("GameObject", "IsFriendlyTowardsPlayer", &[A::H(npc)]);
    lands_on(r::b(npc, "IsDead", &[]), friendly, active, || {
        impact::is_downed(npc).then(|| {
            let attitude = rt::static_num("GameObject", "GetAttitudeTowards", &[A::H(npc), A::H(pl)]);
            Down {
                hostile: attitude == Some(rt::enum_value("EAIAttitude", "AIA_Hostile")),
                boss: r::b(npc, "IsBoss", &[]) || r::b(npc, "IsMaxTac", &[]),
                mounted: impact::is_mounted(npc),
            }
        })
    })
}

/// The NPCs (alive, each once) the targeting system finds within `max` of the player.
pub(super) fn npcs(pl: &Handle, max: f64) -> Vec<Handle> {
    let mut found = search(pl, max, false);
    found.retain(|e| !r::b(e, "IsDead", &[]));
    found
}
/// The NPCs, alive or dead, each once, the targeting system finds within `max` of the player.
pub(super) fn people(pl: &Handle, max: f64) -> Vec<Handle> {
    search(pl, max, true)
}
/// `secondary`: the targets the game sets aside too, and a corpse becomes one soon after death.
fn search(pl: &Handle, max: f64, secondary: bool) -> Vec<Handle> {
    let Some(mut q) = r::new_struct("TargetSearchQuery") else { return Vec::new() };
    let qv = r::val(&q);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Complete"));
    r::set(&qv, "maxDistance", max);
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if secondary {
        r::set(&qv, "includeSecondaryTargets", 1.0);
    }
    if let (Some(filter), Some(sf)) = (rt::global_call("TSF_NPC", &[]), qv.f("searchFilter")) {
        // SAFETY: the filter field and the global's result of the same type.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let targeting = super::game_system("GetTargetingSystem");
    let Some((_, outs)) = rt::call_outs(&targeting, "GetTargetParts", &[A::H(pl), A::P(q.as_mut_ptr().cast_const().cast())], 1) else { return Vec::new() };
    let Some(parts) = outs.first() else { return Vec::new() };
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for part in r::items(&Val::of(parts)) {
        let comp = rt::static_call("TS_TargetPartInfo", "GetComponent", &[A::P(part.ptr.cast_const())]).map(|o| Val::of(&o).handle()).unwrap_or_else(Handle::null);
        let e = r::o(&comp, "GetEntity", &[]);
        if e.is_null() || !r::is_a(&e, "GameObject") {
            continue;
        }
        let id = entity_id(&e);
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        out.push(e);
    }
    out
}

// ---------------------------------------------------------------- the state
/// The enhanced melee's ticket of an attack the player started (VrMeleeEnhancedTicket).
struct Enhanced {
    attack: Handle,
    weapon: Item,
    side: usize,
    target: u64,
    created: f64,
    created_sim: f64,
    speed: f64,
    swing_dir: V3,
    finisher_armed: bool,
    finisher_eligible: bool,
    in_execution: bool,
    two_handed: bool,
    claimed: bool,
    confirmed: bool,
    combo: i32,
    multiplier: f64,
    native_damage: f64,
    serial: u64,
}
/// Minimum real-time interval between two distinct physical melee strikes on the SAME `(side, target)`
/// so frame-adjacent `short`->`active` transitions or 1-frame capsule gaps never double-hit one NPC in one swing.
pub(super) const SAME_TARGET_MIN_GAP: f64 = 0.13;

/// A stroke of the arm cyberware or the melee weapon (VrCyberwareSwing).
#[derive(Clone)]
pub(super) struct Swing {
    pub weapon: Handle,
    pub record: Handle,
    pub targets: Vec<u64>,
    /// Targets already struck during THIS swing (`id`); cleared only when a new swing begins (never by 1-frame gaps).
    pub struck: Vec<u64>,
    pub number: i32,
    pub peak_speed: f64,
    pub chain: bool,
    pub landed: bool,
    /// The stroke's number among the player's swings (its identity).
    pub id: i32,
}
/// An attack a swing started (VrCyberwareAttackTicket).
struct AttackTicket {
    attack: Handle,
    time: f64,
    targets: Vec<u64>,
    intended: u64,
    weapon: Item,
}
#[derive(Default)]
pub(super) struct Combat {
    owner: usize,
    enhanced: Vec<Enhanced>,
    serial: u64,
    pub enhanced_disabled: bool,
    combo_target: u64,
    combo_count: i32,
    combo_last: f64,
    pub confirmed_hits: i32,
    pub last_base: f64,
    pub last_multiplier: f64,
    pub last_dealt: f64,
    pub last_speed: f64,
    pub last_two_handed: bool,
    /// The gameHitEvent's claimed ticket (`hit_ptr -> (serial, real_time)`).
    /// Retained briefly after `confirm_enhanced` so `HitReactionComponent::GetReactionType`
    /// (invoked via queued `HitReactionRequest` after `SendDamageEvents`) can still inspect the
    /// confirmed ticket's swing speed.
    hit_ticket: HashMap<usize, (u64, f64)>,
    /// Thrown-weapon (`gamedataAttackType::Thrown`) `gameHitEvent` pointers eligible for `#50 Act of Mercy`.
    thrown_finisher_hits: Vec<(usize, f64)>,
    pub swings: [Option<Swing>; 2],
    /// Real-time timestamp of the most recent physical strike dispatched for `(side, target_eid)`.
    last_target_strike: HashMap<(i32, u64), f64>,
    tickets: Vec<AttackTicket>,
    pub swing_count: i32,
    pub attack_count: i32,
    pub hit_count: i32,
    pub last_native_damage: f64,
    pub last_hit_delay: f64,
    pub damage_events: i32,
    pub last_geometry: Vec<[f32; 4]>,
    chain_number: i32,
    chain_time: f64,
    chain_weapon: Item,
    pub chain_finals: i32,
    leap_active: bool,
    leap_started: f64,
    leap_ended: f64,
    post_leap_active: bool,
    post_leap_until: f64,
    last_leaped_distance: f64,
    leap_count: i32,
}
// SAFETY: the handles are made, used and dropped on the game's main thread (the hooks, the mechanics' tick).
unsafe impl Send for Combat {}
static COMBAT: Mutex<Option<Combat>> = Mutex::new(None);
/// PlayerPuppet.OnDetach: drop all cached melee weapon/attack handles before the old world tears down.
pub(in crate::mechanics) fn detach() {
    cvr_rig::vrik::cyberware::set_fists_equipped(false);
    let old = COMBAT.lock().unwrap_or_else(|p| p.into_inner()).take();
    drop(old);
}
/// The state of `pl` (made anew for another player), the lock released before `f`'s engine calls only when `f` takes
/// care: the closures here read and write fields, the engine calls happen outside.
pub(super) fn with<T>(pl: &Handle, f: impl FnOnce(&mut Combat) -> T) -> T {
    let mut g = COMBAT.lock().unwrap_or_else(|p| p.into_inner());
    let owner = pl.instance as usize;
    if g.as_ref().is_none_or(|c| c.owner != owner) {
        *g = Some(Combat { owner, combo_last: -10.0, chain_time: -10.0, ..Combat::default() });
    }
    f(g.as_mut().expect("the combat state"))
}

// ---------------------------------------------------------------- the weapon's attacks
fn melee_record(a: &Handle) -> bool {
    !a.is_null() && r::is_a(a, "Attack_GameEffect") && r::is_a(&r::o(a, "GetRecord", &[]), "Attack_Melee_Record")
}
fn attack_named(weapon: &Handle, name: &str) -> Handle {
    let a = rt::obj(weapon, "GetAttack", &[n(name)]);
    if r::is_a(&a, "Attack_GameEffect") {
        a
    } else {
        Handle::null()
    }
}
/// WeaponObject.VRGetMeleeAttack: a native melee record (strong, the combo's first, the current, any).
pub(super) fn melee_attack(weapon: &Handle, strong: bool) -> Handle {
    let mut a = Handle::null();
    if strong {
        a = attack_named(weapon, "MeleeStrongAttack0");
    }
    if a.is_null() {
        a = attack_named(weapon, "MeleeComboAttack0");
    }
    if melee_record(&a) {
        return a;
    }
    let cur = rt::obj(weapon, "GetCurrentAttack", &[]);
    if melee_record(&cur) {
        return cur;
    }
    if let Some(all) = rt::call(weapon, "GetAttacks", &[]) {
        for x in r::items(&Val::of(&all)) {
            let h = x.handle();
            if melee_record(&h) {
                return h;
            }
        }
    }
    Handle::null()
}
/// WeaponObject.VRMeleeReach: the Impact marker's physical reach for clubs and blades (VRBladeLocalEnd); a fist's
/// knuckle segment (10 cm), even when its record has a lunge.
pub(super) fn reach(weapon: &Handle) -> f64 {
    if is_type(&item_id(weapon), "Wea_Fists") {
        return 0.10;
    }
    let e = super::blade::local_end(weapon);
    f64::from((e[0] * e[0] + e[1] * e[1] + e[2] * e[2]).sqrt())
}
/// WeaponObject.VRMeleeDirection: along the blade to its Impact marker (the item's turn), a fist's forward.
pub(super) fn direction(weapon: &Handle) -> [f32; 4] {
    if is_type(&item_id(weapon), "Wea_Fists") {
        return super::belt::m::<[f32; 4]>(weapon, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
    }
    let q = super::belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let d = super::blade::rotate(&q, &super::blade::local_end(weapon));
    super::blade::norm(&d)
}
/// Unified VR melee velocity threshold (m/s) for pushback reactions (`Impact` / `Stagger` / `Knockdown`):
/// below this, ordinary melee swings across all melee weapons route to native `animHitReactionType::Twitch`
/// (in-place flinch, zero step-back); at or above this, swings upgrade to `StrongAttack` with full native reactions.
pub(super) const MELEE_PUSHBACK_SPEED: f64 = 7.0;
/// Fast-swing (`x1.5` damage) velocity threshold (m/s) for Gorilla Arms and Fists.
pub(super) const FIST_FAST_SPEED: f64 = MELEE_PUSHBACK_SPEED;
/// Slight radial fist inflation (3.5 cm) applied strictly to Gorilla Arms and Fists hit-capsule sweeps.
const FIST_CONTACT_RADIUS_PAD: f32 = 0.035;

/// PlayerPuppet.VRCyberwareKind: 1 strong arms, 2 mantis blades, 3 monowire, 4 launcher, 0 anything else.
pub(super) fn kind(weapon: &Handle) -> i32 {
    if weapon.is_null() {
        return 0;
    }
    let id = item_id(weapon);
    for (k, t) in [(1, "Cyb_StrongArms"), (2, "Cyb_MantisBlades"), (3, "Cyb_NanoWires"), (4, "Cyb_Launcher")] {
        if is_type(&id, t) {
            return k;
        }
    }
    0
}
/// True strictly for Gorilla Arms (`Cyb_StrongArms`) and plain Fists (`Wea_Fists`).
pub(super) fn is_fist_or_gorilla(weapon: &Handle) -> bool {
    if weapon.is_null() {
        return false;
    }
    let id = item_id(weapon);
    is_type(&id, "Cyb_StrongArms") || is_type(&id, "Wea_Fists")
}

// ---------------------------------------------------------------- the combo chain
const CHAIN_WINDOW: f64 = 1.50;
/// VRMeleeChainLength: the weapon's AttacksNumber, and whether weapon and player combo infinitely.
fn chain_length(pl: &Handle, weapon: &Handle) -> (i32, bool) {
    let w = entity_id(weapon);
    let infinite = stat(w, "CanWeaponInfinitlyCombo") > 0.0 && stat(entity_id(pl), "CanMeleeInfinitelyCombo") > 0.0;
    (stat(w, "AttacksNumber") as i32, infinite)
}
/// VRMeleeChainAttack: the chain's next light stroke (the final one at its end), its number.
fn chain_attack(pl: &Handle, weapon: &Handle) -> (Handle, i32) {
    let now = sim_time();
    let (attacks, infinite) = chain_length(pl, weapon);
    let wid = item_id(weapon);
    let mut number = with(pl, |c| {
        if !same_item(&c.chain_weapon, &wid) || now < c.chain_time || now - c.chain_time > CHAIN_WINDOW {
            c.chain_number = 0;
        }
        c.chain_number
    });
    let mut attack = Handle::null();
    if !infinite && attacks > 1 && number + 1 >= attacks {
        attack = attack_named(weapon, "MeleeFinalAttack0");
    }
    if attack.is_null() {
        attack = attack_named(weapon, &format!("MeleeComboAttack{number}"));
    }
    if attack.is_null() {
        number = 0;
        attack = attack_named(weapon, "MeleeComboAttack0");
    }
    (attack, number)
}
/// VRMeleeChainLanded: the chain moves on once per stroke (a finisher ends it).
fn chain_landed(pl: &Handle, swing: &Swing) {
    let (attacks, infinite) = chain_length(pl, &swing.weapon);
    let subtype = r::o(&swing.record, "AttackSubtype", &[]);
    let mut next = swing.number + 1;
    let final_ = !subtype.is_null() && rt::num(&subtype, "Type", &[]) == Some(rt::enum_value("gamedataAttackSubtype", "FinalAttack"));
    if final_ {
        next = attacks;
    }
    if next >= attacks {
        next = i32::from(infinite);
    }
    let (now, wid) = (sim_time(), item_id(&swing.weapon));
    with(pl, |c| {
        if final_ {
            c.chain_finals += 1;
        }
        c.chain_number = next;
        c.chain_time = now;
        c.chain_weapon = wid;
    });
}

// ---------------------------------------------------------------- swings
fn held_item(pl: &Handle) -> Handle {
    let ts = super::belt::transactions();
    rt::obj(&ts, "GetItemInSlot", &[A::H(pl), A::Name(super::left_handed::held_slot(pl))])
}
/// PlayerPuppet.VRCyberwareBeginSwing: a stroke begun (its record, stamina, the muscles' pulse); false when refused.
pub(super) fn begin_swing(pl: &Handle, weapon: &Handle, side: i32, strong: bool, speed: f64) -> bool {
    if !(0..=1).contains(&side) || weapon.is_null() || holster_intent(pl) {
        return false;
    }
    if super::blade::kind(weapon) > 0 && !super::blade::allowed(pl, weapon) {
        return false;
    }
    let item = held_item(pl);
    if item.is_null() || !same_item(&item_id(&item), &item_id(weapon)) {
        return false;
    }
    let k = kind(weapon);
    let fist_dual = k == 1 || weapon_is_type(weapon, "Wea_Fists");
    let chained = k == 0 && !fist_dual && !strong;
    let mut number = if side == 0 { 1 } else { 0 };
    let mut attack = Handle::null();
    if k == 0 && !fist_dual {
        if strong {
            with(pl, |c| {
                c.chain_number = 0;
                c.chain_time = -10.0;
            });
        } else {
            (attack, number) = chain_attack(pl, weapon);
        }
    }
    if strong {
        attack = attack_named(weapon, &format!("MeleeStrongAttack{number}"));
        if attack.is_null() {
            attack = attack_named(weapon, "MeleeStrongAttack0");
        }
    }
    if attack.is_null() {
        attack = attack_named(weapon, &format!("MeleeComboAttack{number}"));
    }
    if attack.is_null() {
        attack = attack_named(weapon, "MeleeComboAttack0");
    }
    if attack.is_null() {
        attack = melee_attack(weapon, strong);
    }
    if attack.is_null() {
        return false;
    }
    let record = r::o(&attack, "GetRecord", &[]);
    if !r::is_a(&record, "Attack_Melee_Record") {
        return false;
    }
    let mut swing = Swing { weapon: weapon.clone(), record: record.clone(), targets: Vec::new(), struck: Vec::new(), number, peak_speed: speed.clamp(0.0, 30.0), chain: chained, landed: false, id: 0 };
    let wptr = weapon.instance as usize;
    with(pl, |c| {
        if k != 0 || fist_dual {
            if let Some(old) = &c.swings[side as usize] {
                if old.weapon.instance as usize == wptr {
                    swing.targets = old.targets.clone();
                }
            }
        }
        c.swing_count += 1;
        swing.id = c.swing_count;
        c.swings[side as usize] = Some(swing);
    });
    // the stamina the record costs
    if let Some((_, outs)) = rt::call_outs(&record, "StaminaCost", &[], 1) {
        if let Some(costs) = outs.first() {
            let sid = [entity_id(weapon), 0u64];
            let cost = r::static_gi("RPGManager", "CalculateStatModifiers", &[A::P(costs.as_ptr().cast()), A::H(weapon), A::P(sid.as_ptr().cast())])
                .and_then(|o| Val::of(&o).num())
                .unwrap_or(0.0);
            if cost > 0.0 {
                rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(pl), A::N(-cost)]);
            }
        }
    }
    true
}
// ---------------------------------------------------------------- the attack
fn effect_defs() -> Option<Handle> {
    let defs = super::boards::defs().ok()?;
    super::boards::definition(&defs, "EffectSharedData").ok().cloned()
}
/// EffectData.Set<kind>(effect's shared data, EffectSharedData.<field>, value).
fn set_effect(data: &Owned, defs: &Handle, field: &str, setter: &str, value: A) {
    let Ok(id) = super::boards::field(defs, field) else { return };
    rt::static_call("EffectData", setter, &[A::P(data.as_ptr().cast()), A::P(id), value]);
}
/// VRCyberwareAttack: the swing's record as an Attack_GameEffect, a box from the contact along the blow (a blade
/// impact: along its own real segment, or the edge cut's chord from outside), started; its ticket and the enhanced
/// melee's registered, the attack's person and impact noted for the damage pipeline.
/// The half of the attack's box against a target whose hit shapes are boxes (a mech): measured on the Minotaur, 0.08
/// finds no shape, 0.3 does.
pub(super) const WIDE_HALF: f64 = 0.30;
fn attack(pl: &Handle, side: i32, contact: V3, target: V3, target_id: u64, radius: f64, impact: Option<super::blade::Sh<super::blade::Impact>>) -> bool {
    // Only hold `blade::lock()` when touching `Sh<Impact>` (`Rc<RefCell<...>>`); non-blade attacks
    // (Mantis, Gorilla Arms, Fists, Monowire, Blunt) never stall job threads across `Create`/`StartAttack`.
    let _g = impact.is_some().then(super::blade::lock);
    let Some(swing) = with(pl, |c| c.swings.get(side as usize).and_then(|s| s.clone())) else { return false };
    let now = sim_time();
    with(pl, |c| c.tickets.retain(|t| now - t.time <= 2.0));
    let Some(ctx) = r::new_struct("AttackInitContext") else { return false };
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &swing.record);
    r::set_h(&cv, "instigator", pl);
    // the attacking puppet is the source, as in the flat game: hit reactions read its weapon type from it
    r::set_h(&cv, "source", pl);
    r::set_h(&cv, "weapon", &swing.weapon);
    let att = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&att, "Attack_GameEffect") {
        return false;
    }
    let effect = rt::obj(&att, "PrepareAttack", &[A::H(pl)]);
    if effect.is_null() {
        return false;
    }
    let mut target = target;
    let mut dir = norm(sub(target, contact));
    if dist(contact, target) < 0.01 {
        dir = if weapon_is_type(&swing.weapon, "Wea_Fists") {
            match (
                cvr_rig::vrik::cyberware::fist_point(side, 0),
                cvr_rig::vrik::cyberware::fist_point(side, 1),
            ) {
                (Some(a), Some(b)) => norm(sub(
                    [f64::from(b[0]), f64::from(b[1]), f64::from(b[2])],
                    [f64::from(a[0]), f64::from(a[1]), f64::from(a[2])],
                )),
                _ => norm(f3(direction(&swing.weapon))),
            }
        } else if kind(&swing.weapon) == 0 {
            norm(f3(direction(&swing.weapon)))
        } else {
            let p = |i: i32| native::<[f32; 4]>("VRCyberwarePoint", &[Value::Int32(side), Value::Int32(i)]).map_or([0.0; 3], f3);
            norm(sub(p(1), p(0)))
        };
    }
    // the sweep begins outside the touched body, even when the segment crossed its centre between samples
    let mut start = contact;
    let mut radius = radius;
    if let Some(im) = &impact {
        // the real segment in its own direction: a box down the broad proxy normal returns hits away from the blade
        let mut i = im.borrow_mut();
        start = f3(i.a);
        target = f3(i.b);
        if i.edge_stroke != 0 {
            // the clipped chord kept for damage; the hit representation acquired along the shaft from outside
            let Some(cut) = i.cut_shape.clone() else { return false };
            if cut.reverse_query {
                (start, target) = (f3(i.b), f3(i.a));
            }
        } else if i.sweep_from[3] > 0.5 && super::blade::dist(&i.sweep_from, &i.sweep_to) >= 0.02 {
            start = f3(i.sweep_from);
            target = f3(i.sweep_to);
        }
        dir = norm(sub(target, start));
        radius = f64::from(super::blade::box_half_extent());
        i.swing = Some((side, swing.clone()));
    }
    // A MECH'S HIT SHAPES ARE BOXES lying deeper than its armour's surface: a sweep with the blade's few centimetres
    // of box that touches the body finds none of them (the effect hands no hit at all); with a box of WIDE_HALF it
    // reaches them, as the flat game's wide melee box does. Only for a target with box shapes.
    let wide = super::find_entity(target_id).ok().is_some_and(|e| {
        let comp = super::blade::hit_representation(&e);
        !comp.is_null() && crate::blade_natives::has_box_shapes(comp.instance.cast())
    });
    if wide {
        radius = radius.max(WIDE_HALF);
        if let Some(im) = &impact {
            im.borrow_mut().wide = true;
        }
    }
    // tests: the sweep begun CVR_MELEE_EFFECT_BACK metres further back, its box's half CVR_MELEE_EFFECT_HALF
    static EFFECT_OVERRIDES: std::sync::OnceLock<(Option<f64>, Option<f64>)> = std::sync::OnceLock::new();
    let &(env_back, env_half) = EFFECT_OVERRIDES.get_or_init(|| {
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
        (env("CVR_MELEE_EFFECT_BACK"), env("CVR_MELEE_EFFECT_HALF"))
    });
    if let Some(back) = env_back.filter(|b| (0.0..=2.0).contains(b)) {
        start = sub(start, mul(dir, back));
    }
    if let Some(half) = env_half.filter(|h| (0.01..=1.0).contains(h)) {
        radius = half;
    }
    let range = dist(start, target);
    if melee_trace_on() {
        cvr_host::log!("[melee-trace] the attack's sweep: from {start:?} along {dir:?}, {range:.3} m, box half {radius:.3} (box-shaped target {wide})\n");
    }
    let Some(data) = rt::call(&effect, "GetSharedData", &[]) else { return false };
    if let Some(defs) = effect_defs() {
        // ToVariant(attack) of main's ref<Attack_GameEffect>: the Variant typed by the variable's class (the native
        // name of Attack_GameEffect), not by IAttack -- the effect reads the attack out of it by its type
        let rtti = red4ext_abi::rtti::RttiSystem::get();
        let attack_type = rtti
            .and_then(|r| r.get_type(CName::hashed("handle:gameAttack_GameEffect")))
            .or_else(|| rtti.and_then(|r| r.get_type(CName::hashed("handle:IAttack"))));
        if let Some(ty) = attack_type {
            if let Some(mut h) = Owned::of_type(ty) {
                // SAFETY: a handle value of its own type, assigned from ours.
                unsafe { ty.assign(h.as_mut_ptr().cast(), (&att as *const Handle).cast()) };
                if let Some(var) = super::menu_rt::variant_of(&h) {
                    set_effect(&data, &defs, "attack", "SetVariant", A::P(var.as_ptr().cast()));
                }
            }
        }
        let bx = v4([radius * 2.0; 3], 0.0);
        let pos = v4(start, 1.0);
        let fwd = v4(dir, 0.0);
        set_effect(&data, &defs, "box", "SetVector", A::P(bx.as_ptr().cast()));
        set_effect(&data, &defs, "duration", "SetFloat", A::N(0.05));
        set_effect(&data, &defs, "position", "SetVector", A::P(pos.as_ptr().cast()));
        if let Some(q) = rt::static_call("Quaternion", "BuildFromDirectionVector", &[A::P(fwd.as_ptr().cast())]) {
            set_effect(&data, &defs, "rotation", "SetQuat", A::P(q.as_ptr().cast()));
        }
        set_effect(&data, &defs, "forward", "SetVector", A::P(fwd.as_ptr().cast()));
        set_effect(&data, &defs, "range", "SetFloat", A::N(range));
        set_effect(&data, &defs, "attackNumber", "SetInt", A::N(f64::from(swing.number)));
        set_effect(&data, &defs, "impactOrientationSlot", "SetName", A::Name(name_of(rt::call(&swing.record, "ImpactFxSlot", &[]))));
        let charge = rt::static_num("WeaponObject", "GetWeaponChargeNormalized", &[A::H(&swing.weapon)]).unwrap_or(0.0);
        set_effect(&data, &defs, "charge", "SetFloat", A::N(charge));
        let monowire_cleave = super::vr_perks::monowire_cleave_active() && kind(&swing.weapon) == 3;
        set_effect(&data, &defs, "meleeCleave", "SetBool", A::B(monowire_cleave));
        // ToVariant(swing.weapon.GetFxPackage()): the Variant typed by the function's declared result
        let fx = rt::call(&swing.weapon, "GetFxPackage", &[]);
        let fx_set = match fx.as_ref().and_then(super::menu_rt::variant_of) {
            Some(var) => {
                set_effect(&data, &defs, "fxPackage", "SetVariant", A::P(var.as_ptr().cast()));
                true
            }
            None => false,
        };
        if melee_trace_on() {
            cvr_host::log!(
                "[melee-trace] the attack's effect: fxPackage {} (GetFxPackage {}), a blade impact {}\n",
                if fx_set { "set" } else { "NOT set" },
                if fx.is_some() { "answered" } else { "failed" },
                impact.is_some()
            );
        }
        set_effect(&data, &defs, "playerOwnedWeapon", "SetBool", A::B(true));
    }
    super::blade::note_attack(&att, target_id, impact.clone(), swing.chain);
    let geometry = vec![v4(contact, 1.0), v4(target, 1.0), v4(start, 1.0), v4(dir, range)];
    let wid = item_id(&swing.weapon);
    with(pl, |c| {
        c.last_geometry = geometry;
        c.tickets.push(AttackTicket { attack: att.clone(), time: now, targets: Vec::new(), intended: target_id, weapon: wid });
    });
    let hand_side = if side == 0 {
        0usize
    } else if super::weapon_in_left_hand() && !is_type(&wid, "Cyb_MantisBlades") {
        0usize
    } else {
        1usize
    };
    let serial = register_attack(pl, &att, &swing.weapon, hand_side, target_id, swing.peak_speed, dir);
    let started = r::b(&att, "StartAttack", &[]);
    if impact.is_some() && blade_combat_test_on() {
        cvr_host::log!(
            "[blade-combat] the blade's attack {:#x}: the box from {start:?} to {target:?} (half {radius:.3}, range {range:.3}), started {started}\n",
            att.instance as usize
        );
    }
    if !started {
        let a = att.instance as usize;
        with(pl, |c| c.tickets.retain(|t| t.attack.instance as usize != a));
        cancel_attack(pl, serial);
        return false;
    }
    if impact.is_none() && swing.chain && !swing.landed {
        chain_landed_once(pl, side, &swing);
    }
    with(pl, |c| c.attack_count += 1);
    true
}
/// A chained stroke reached a body: marked landed once, the chain moved on (VRMeleeChainLanded).
pub(super) fn chain_landed_once(pl: &Handle, side: i32, swing: &Swing) {
    if !swing.chain {
        return;
    }
    let first = with(pl, |c| match c.swings.get_mut(side as usize).and_then(|s| s.as_mut()) {
        Some(s) if s.id == swing.id && !s.landed => {
            s.landed = true;
            true
        }
        _ => false,
    });
    if first {
        chain_landed(pl, swing);
    }
}
fn mark_target(pl: &Handle, side: i32, id: u64) {
    let now = real_time();
    with(pl, |c| {
        if let Some(s) = c.swings.get_mut(side as usize).and_then(|s| s.as_mut()) {
            if !s.targets.contains(&id) {
                s.targets.push(id);
            }
            if !s.struck.contains(&id) {
                s.struck.push(id);
            }
        }
        if c.last_target_strike.len() > 32 {
            c.last_target_strike.retain(|_, &mut t| now >= t && now - t < 2.0);
        }
        c.last_target_strike.insert((side, id), now);
    });
}
/// Record that a handheld blade sweep struck `id` in the current swing (does not populate `targets` contact lock).
pub(super) fn mark_blade_strike(pl: &Handle, id: u64) {
    let now = real_time();
    with(pl, |c| {
        if let Some(s) = c.swings[1].as_mut() {
            if !s.struck.contains(&id) {
                s.struck.push(id);
            }
        }
        if c.last_target_strike.len() > 32 {
            c.last_target_strike.retain(|_, &mut t| now >= t && now - t < 2.0);
        }
        c.last_target_strike.insert((1, id), now);
    });
}
/// True if `tid` was already struck in this active swing (when `!begin_on_contact`) or within `SAME_TARGET_MIN_GAP`.
pub(super) fn already_struck_recently(pl: &Handle, side: i32, weapon: &Handle, tid: u64, begin_on_contact: bool) -> bool {
    let w = weapon.instance as usize;
    let now = real_time();
    with(pl, |c| {
        let recent = c
            .last_target_strike
            .get(&(side, tid))
            .is_some_and(|&t| now >= t && now - t < SAME_TARGET_MIN_GAP);
        if recent {
            return true;
        }
        if !begin_on_contact {
            if let Some(s) = c.swings.get(side as usize).and_then(|s| s.as_ref()) {
                if s.weapon.instance as usize == w && s.struck.contains(&tid) {
                    return true;
                }
            }
        }
        false
    })
}
/// True if the player dispatched any enhanced melee attack targeting `tid` within `window` seconds of `now_real`.
pub(super) fn has_recent_attack_for(tid: u64, now_real: f64, window: f64) -> bool {
    let Ok(g) = COMBAT.lock() else { return false };
    g.as_ref().is_some_and(|c| {
        c.enhanced
            .iter()
            .any(|t| t.target == tid && now_real >= t.created && now_real - t.created <= window)
    })
}
/// VRCyberwareOrdinaryContact: a melee weapon's touch -- the right hand's stroke, a target once a deliberate stroke
/// (a blade impact may cut again on a new reversal); the hand feels it, a blade only on its damage event.
pub(super) fn ordinary_contact(pl: &Handle, weapon: &Handle, target: &Handle, contact: &[f32; 4], hit: &[f32; 4], passive: bool, impact: Option<super::blade::Sh<super::blade::Impact>>) -> i32 {
    if weapon.is_null() || holster_intent(pl) {
        return 0;
    }
    let w = weapon.instance as usize;
    if target.is_null() {
        return 0;
    }
    let tid = entity_id(target);
    let touched = with(pl, |c| c.swings[1].as_ref().filter(|s| s.weapon.instance as usize == w).map(|s| s.targets.contains(&tid)));
    let Some(touched) = touched else { return 0 };
    if passive || (touched && impact.is_none()) {
        return 0;
    }
    let local = impact.is_some();
    if attack(pl, 1, f3(*contact), f3(*hit), tid, 0.175, impact) {
        if !local {
            mark_target(pl, 1, tid);
            native::<()>("VRHapticEvent", &[Value::Int32(14), Value::Int32(guard_hands(pl))]);
        }
        return 1;
    }
    0
}
/// PlayerPuppet.VRMeleeSweepHit: a blade's sweep (VRBladeSweep); another weapon's segment as the arm's contacts.
#[allow(clippy::too_many_arguments)]
pub(super) fn sweep_hit(pl: &Handle, weapon: &Handle, start: [f32; 4], end: [f32; 4], prev_start: [f32; 4], prev_end: [f32; 4], radius: f64, passive: bool, tracked: [f32; 4], begin_on_contact: bool, strong: bool, speed: f64) -> i32 {
    if weapon.is_null() || holster_intent(pl) {
        return 0;
    }
    if super::blade::kind(weapon) > 0 {
        return super::blade::sweep(pl, weapon, &prev_start, &prev_end, &start, &end, passive, begin_on_contact, tracked, strong, speed);
    }
    contacts(pl, weapon, 1, &[f3(start), f3(end)], &[f3(prev_start), f3(prev_end)], radius, passive, begin_on_contact, strong, speed)
}
/// PlayerPuppet.VRCyberwareContacts: each segment of the arm's (or the weapon's) points swept from the last check by
/// "Melee" rays; a hostile person's hit shape crossed (VRBladeSweptContact) is struck once while it stays in touch --
/// beginning the stroke on that contact when asked.
#[allow(clippy::too_many_arguments)]
pub(super) fn contacts(pl: &Handle, weapon: &Handle, side: i32, points: &[V3], previous: &[V3], radius: f64, passive: bool, mut begin_on_contact: bool, strong: bool, speed: f64) -> i32 {
    if !(0..=1).contains(&side)
        || super::blade::pierce::is_pierce_or_lodged(side as usize)
        || super::blade_protocol::katana::is_real_weapon_loose()
        || super::blade_protocol::katana::is_knife_turning()
        || super::blade_protocol::combat_guards::is_surface_muted()
    {
        return 0;
    }
    let sq = super::game_system("GetSpatialQueriesSystem");
    if weapon.is_null() || points.len() < 2 || points.len() > 46 || previous.len() != points.len() || holster_intent(pl) || sq.is_null() {
        return 0;
    }
    let w = weapon.instance as usize;
    let has_swing = |pl: &Handle| with(pl, |c| c.swings[side as usize].as_ref().is_some_and(|s| s.weapon.instance as usize == w));
    if passive && !with(pl, |c| c.swings[side as usize].as_ref().is_some_and(|s| s.weapon.instance as usize == w && !s.targets.is_empty())) {
        return 0;
    }
    let item = held_item(pl);
    if item.is_null() || item.instance != weapon.instance {
        return 0;
    }
    let p4 = |v: V3| [v[0] as f32, v[1] as f32, v[2] as f32, 1.0f32];
    let fist_pad = if is_fist_or_gorilla(weapon) { FIST_CONTACT_RADIUS_PAD } else { 0.0 };
    let mut nearby_cache: Option<Vec<(u64, Handle)>> = None;
    let (mut touching, mut count) = (Vec::new(), 0);
    for i in 0..points.len() - 1 {
        let (old_a, old_b, a, b) = (p4(previous[i]), p4(previous[i + 1]), p4(points[i]), p4(points[i + 1]));
        let moving = super::blade::dist(&old_a, &a) > 0.001 || super::blade::dist(&old_b, &b) > 0.001;
        let ends = [super::blade::p3(&old_a), super::blade::p3(&old_b), super::blade::p3(&a), super::blade::p3(&b)];
        let trace_on = !passive && melee_trace_on();
        let mut hit_candidate: Option<(u64, [f32; 4])> = None;

        let mut trace = super::blade::Trace::zeroed();
        if super::blade::swept_trace(&sq, &old_a, &old_b, &a, &b, passive || !moving, &mut trace).is_some() {
            let npc = trace.entity();
            if r::is_a(&npc, "NPCPuppet") && struck(pl, &npc, r::b(&npc, "IsActive", &[])) {
                let id = entity_id(&npc);
                let shapes = super::blade::hit_representation(&npc);
                let overlap = crate::blade_natives::swept_contact_padded(shapes.instance.cast(), &ends, None, fist_pad);
                if trace_on {
                    cvr_host::log!("[melee-trace] contacts: segment {i} traced a person (hit shapes {}): overlap {overlap:?}\n", !shapes.is_null());
                }
                if overlap[3] > 0.5 {
                    touching.push(id);
                    hit_candidate = Some((id, overlap));
                }
            } else if trace_on {
                let class = if npc.is_null() { String::from("nothing") } else { super::belt::class_name(&npc) };
                cvr_host::log!("[melee-trace] contacts: segment {i} traced {class}: not a hostile active person\n");
            }
        }
        // Slight radial fist inflation (`fist_pad = 3.5 cm`) for Gorilla Arms & Fists: when the zero-radius ray
        // passes within 3.5 cm of a nearby hostile NPC's hit capsule (e.g. a grazing hook across the jaw/torso),
        // fall back to testing nearby NPCs' real HitRepresentation capsules directly.
        if hit_candidate.is_none() && fist_pad > 0.0 && (moving || passive) {
            let list = nearby_cache.get_or_insert_with(|| {
                npcs(pl, 2.4)
                    .into_iter()
                    .filter(|e| {
                        r::is_a(e, "NPCPuppet") && struck(pl, e, r::b(e, "IsActive", &[]))
                    })
                    .map(|e| (entity_id(&e), e))
                    .collect()
            });
            for (id, npc) in list.iter() {
                let shapes = super::blade::hit_representation(npc);
                if shapes.is_null() {
                    continue;
                }
                let overlap = crate::blade_natives::swept_contact_padded(shapes.instance.cast(), &ends, None, fist_pad);
                if overlap[3] > 0.5 {
                    if !touching.contains(id) {
                        touching.push(*id);
                    }
                    let better = match hit_candidate {
                        None => true,
                        Some((_, prev_ov)) => overlap[0] < prev_ov[0] || (overlap[0] == prev_ov[0] && overlap[2] > prev_ov[2]),
                    };
                    if better {
                        hit_candidate = Some((*id, overlap));
                    }
                }
            }
        }
        if let Some((id, overlap)) = hit_candidate {
            let now_real = real_time();
            let already = with(pl, |c| {
                let in_swing = c.swings[side as usize]
                    .as_ref()
                    .filter(|s| s.weapon.instance as usize == w)
                    .is_some_and(|s| s.targets.contains(&id) || (!begin_on_contact && s.struck.contains(&id)));
                let recent = c
                    .last_target_strike
                    .get(&(side, id))
                    .is_some_and(|&t| now_real >= t && now_real - t < SAME_TARGET_MIN_GAP);
                in_swing || recent
            });
            if overlap[3] > 0.5 && moving && !passive && !already {
                let mut from = super::blade::lerp(&old_a, &old_b, overlap[1]);
                let mut to = super::blade::lerp(&a, &b, overlap[1]);
                if super::blade::dist(&from, &to) < 0.001 {
                    from = super::blade::lerp(&old_a, &a, overlap[0]);
                    to = super::blade::lerp(&old_b, &b, overlap[0]);
                }
                if begin_on_contact {
                    if !begin_swing(pl, weapon, side, strong, speed) {
                        return count;
                    }
                    begin_on_contact = false;
                } else {
                    with(pl, |c| {
                        if let Some(s) = c.swings[side as usize].as_mut().filter(|s| s.weapon.instance as usize == w) {
                            s.peak_speed = s.peak_speed.max(speed.clamp(0.0, 30.0));
                        }
                    });
                }
                if has_swing(pl) && attack(pl, side, f3(from), f3(to), id, radius.clamp(0.02, 0.12), None) {
                    mark_target(pl, side, id);
                    count += 1;
                }
            }
        }
    }
    with(pl, |c| {
        if let Some(s) = c.swings[side as usize].as_mut().filter(|s| s.weapon.instance as usize == w) {
            s.targets.retain(|t| touching.contains(t));
        }
    });
    count
}

// ---------------------------------------------------------------- enhanced melee
fn two_hand_eligible(weapon: &Handle) -> bool {
    let id = item_id(weapon);
    !weapon.is_null() && ["Wea_Katana", "Wea_OneHandedClub", "Wea_TwoHandedClub"].iter().any(|t| is_type(&id, t))
}
fn multiplier(hit: i32, speed: f64, fast: f64, two_handed: bool) -> f64 {
    let combo = 1.0 + f64::from(hit.clamp(1, 10) - 1) / 9.0;
    combo * if two_handed { 2.0 } else { 1.0 } * if speed >= fast { 1.5 } else { 1.0 }
}
/// VRMeleeRegisterAttack: the ticket the hit will be matched to (its serial; 0 for none).
fn register_attack(pl: &Handle, att: &Handle, weapon: &Handle, side: usize, target: u64, speed: f64, swing_dir: V3) -> u64 {
    let (now, sim) = (real_time(), sim_time());
    let two = two_hand_eligible(weapon) && native::<bool>("VRMeleeTwoHandedActive", &[]) == Some(true);
    let finisher_armed = super::vr_perks::is_finisher_trigger_held();
    let wid = item_id(weapon);
    with(pl, |c| {
        c.enhanced.retain(|t| {
            if t.confirmed {
                now >= t.created && now - t.created <= 2.0
            } else {
                now >= t.created && now - t.created <= 10.0 && sim >= t.created_sim && sim - t.created_sim <= 0.50
            }
        });
        c.hit_ticket.retain(|_, &mut (serial, ts)| {
            now >= ts && now - ts <= 2.0 && c.enhanced.iter().any(|t| t.serial == serial)
        });
        if att.is_null() || weapon.is_null() {
            return 0;
        }
        c.serial += 1;
        let serial = c.serial;
        c.enhanced.push(Enhanced {
            attack: att.clone(),
            weapon: wid,
            side: side.min(1),
            target,
            created: now,
            created_sim: sim,
            speed: speed.clamp(0.0, 30.0),
            swing_dir,
            finisher_armed,
            finisher_eligible: false,
            in_execution: false,
            two_handed: two,
            claimed: false,
            confirmed: false,
            combo: 0,
            multiplier: 1.0,
            native_damage: 0.0,
            serial,
        });
        serial
    })
}
fn cancel_attack(pl: &Handle, serial: u64) {
    with(pl, |c| c.enhanced.retain(|t| t.serial != serial));
}
fn record_id(att: &Handle) -> u64 {
    name_of(rt::call(&r::o(att, "GetRecord", &[]), "GetID", &[]))
}
fn is_melee_attack(attack_data: &Handle) -> bool {
    let t = rt::call(attack_data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
    rt::static_call("AttackData", "IsMelee", &[A::N(t)]).is_some_and(|o| Val::of(&o).bool())
}
/// VRMeleeApplyEnhancedHit: a hit matched to the attack it came from gets the combo, two-hand and speed multiplier.
fn apply_enhanced(pl: &Handle, hit: &Handle) {
    // hitEvent.attackData: a field (there is no method of the name: a call of one only missed first)
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let computed = rt::field(hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool()) || data.is_null() || computed.is_null() || target.is_null() {
        return;
    }
    let key = hit.instance as usize;
    if !is_melee_attack(&data) {
        return;
    }
    let already_pending = with(pl, |c| {
        c.hit_ticket.get(&key).is_some_and(|&(serial, _)| {
            c.enhanced.iter().any(|t| t.serial == serial && !t.confirmed)
        })
    });
    if already_pending {
        return;
    }
    let weapon = r::o(&data, "GetWeapon", &[]);
    let definition = r::o(&data, "GetAttackDefinition", &[]);
    if weapon.is_null() || definition.is_null() {
        return;
    }
    let (now, sim) = (real_time(), sim_time());
    let (tid, wid, rid) = (entity_id(&target), item_id(&weapon), record_id(&definition));
    // the candidate tickets' records, read outside the lock
    let candidates: Vec<(u64, u64)> = with(pl, |c| {
        c.enhanced
            .iter()
            .rev()
            .filter(|t| !t.claimed && t.target == tid && same_item(&t.weapon, &wid) && now >= t.created && now - t.created <= 10.0 && sim >= t.created_sim && sim - t.created_sim <= 0.35)
            .map(|t| (t.serial, t.attack.instance as usize as u64))
            .collect()
    });
    let attacks: Vec<(u64, Handle)> = with(pl, |c| c.enhanced.iter().filter(|t| candidates.iter().any(|x| x.0 == t.serial)).map(|t| (t.serial, t.attack.clone())).collect());
    let Some(serial) = candidates.iter().map(|x| x.0).find(|s| attacks.iter().any(|(a, h)| a == s && super::blade::same_attack(h, &definition) && record_id(h) == rid)) else { return };
    let follow = super::blade::attack_is_follow(&definition);
    let native_damage = rt::num(&computed, "GetTotalAttackValue", &[A::N(rt::enum_value("gamedataStatPoolType", "Health"))]).unwrap_or(0.0);
    let fast = if is_fist_or_gorilla(&weapon) { FIST_FAST_SPEED } else { 6.0 };
    let (mult, check_finisher) = with(pl, |c| {
        let (combo_target, combo_count, combo_last, disabled) = (c.combo_target, c.combo_count, c.combo_last, c.enhanced_disabled);
        let Some(t) = c.enhanced.iter_mut().find(|t| t.serial == serial) else { return (None, false) };
        t.claimed = true;
        t.native_damage = native_damage;
        t.combo = 1;
        if t.target == combo_target && now >= combo_last && now - combo_last <= 5.0 {
            t.combo = (combo_count + 1).min(10);
        }
        t.multiplier = if disabled || follow {
            1.0
        } else {
            let base = multiplier(t.combo, t.speed, fast, t.two_handed);
            if t.speed >= 3.2 { base * super::vr_perks::melee_speed_damage_mult() } else { base }
        };
        let (m, speed, two) = (t.multiplier, t.speed, t.two_handed);
        let want_fin = (t.finisher_armed || super::vr_perks::is_finisher_trigger_held())
            && speed >= super::vr_perks::MIN_STRIKE_FINISHER_SPEED;
        c.hit_ticket.retain(|_, &mut (s, ts)| {
            now >= ts && now - ts <= 2.0 && c.enhanced.iter().any(|t| t.serial == s)
        });
        c.hit_ticket.insert(key, (serial, now));
        c.last_base = native_damage;
        c.last_multiplier = m;
        c.last_speed = speed;
        c.last_two_handed = two;
        (Some(m), want_fin)
    });
    let exec_target = super::vr_perks::is_execution_target(tid);
    let mut is_finisher_start = false;
    if exec_target {
        with(pl, |c| {
            if let Some(t) = c.enhanced.iter_mut().find(|t| t.serial == serial) {
                t.in_execution = true;
            }
        });
    } else if check_finisher && super::vr_perks::check_native_finisher_candidate(pl, &weapon, &target, false) {
        is_finisher_start = true;
        with(pl, |c| {
            if let Some(t) = c.enhanced.iter_mut().find(|t| t.serial == serial) {
                t.finisher_eligible = true;
            }
        });
    }
    if let Some(m) = mult {
        rt::call(&computed, "MultAttackValue", &[A::N(m)]);
    }
    if is_finisher_start || exec_target {
        // Strip instant-kill / knockdown / dismember flags BEFORE ModifyHitData -> ProcessInstantKill runs;
        // final post-crit damage clamping & HP floor run in `deal_damages` right before StatPoolsManager::ApplyDamage.
        sanitize_execution_attack_data(&data, &target);
    }
}
/// Strip all engine knockdown / instant-kill / auto-dismember triggers from an attack entering or inside
/// the 4.0 s VR finisher execution window, and grant temporary `KnockdownImmunity` on `HitReactionComponent`
/// so `HitReactionComponent::GetReactionType` (line 2954) can NEVER choose `Knockdown` or `TumbleStagger`.
pub(super) fn set_npc_knockdown_immunity(target: &Handle, immune: bool) {
    if target.is_null() {
        return;
    }
    let hrc = r::o(target, "GetHitReactionComponent", &[]);
    if !hrc.is_null() {
        rt::call(&hrc, "UpdateOwnerKnockdownImmunityData", &[A::N(if immune { 1.0 } else { 0.0 })]);
    }
}
fn sanitize_execution_attack_data(data: &Handle, target: &Handle) {
    if !data.is_null() {
        // Cap native EvaluateHit reaction to Twitch (0): additive in-place directional flinch with ZERO
        // backward root-motion stepping (blocks Impact=1, Stagger=2, and Knockdown=3!).
        rt::call(data, "SetHitReactionSeverityMax", &[A::N(0.0)]);
        rt::call(data, "SetHitReactionSeverityMin", &[A::N(0.0)]);
        rt::call(data, "SetMinimumHealthPercent", &[A::N(20.0)]);
        for flag_name in ["Kill", "ForceKnockdown", "HighSpeedMelee", "ForceDismember", "WasKillingBlow"] {
            let f = r::ev("hitFlag", flag_name);
            if f >= 0.0 {
                rt::call(data, "RemoveFlag", &[A::N(f)]);
            }
        }
    }
    set_npc_knockdown_immunity(target, true);
}
/// DamageSystem.DealDamages (before): runs AFTER all crits, headshots, ProcessInstantKill, and source/target/global
/// modifiers, and RIGHT BEFORE `StatPoolsManager::ApplyDamage` drains Health.
/// Protects both the opening finisher strike AND every hit (melee, follow-through, DoT) on an active execution target
/// so HP never reaches 0, `WasKillingBlow` / `Defeated` / `Death` never trigger, and the enemy stays upright.
fn deal_damages(call: &mut Call) {
    let hit = call.arg_handle(0);
    if hit.is_null() || rt::field(&hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    // Blade Protocol 1.5.1 thermal friction bonus damage & Burning ignition (applied BEFORE the execution
    // HP floor clamp below and strictly skipped on active VR finisher execution targets).
    super::blade::pierce_strike::scale_damage(&hit);
    super::blade_protocol::effects::apply_friction_heat_damage(&hit);
    super::blade_protocol::combat_guards::apply_lodged_health_floor(&hit);
    let target = rt::field(&hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if target.is_null() {
        return;
    }
    if super::dev_cmd::VITALS_TRACE.load(std::sync::atomic::Ordering::Relaxed) && r::is_a(&target, "PlayerPuppet") {
        let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
        let computed = rt::field(&hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
        let health_enum = r::ev("gamedataStatPoolType", "Health");
        let dmg = if computed.is_null() {
            -1.0
        } else {
            rt::num(&computed, "GetTotalAttackValue", &[A::N(health_enum)]).unwrap_or(-1.0)
        };
        let mut flags = Vec::new();
        if let Some(list) = rt::field(&data, "flags") {
            for i in 0..list.len() {
                if let Some(e) = list.at(i) {
                    let f = e.f("flag").and_then(|v| v.num()).unwrap_or(-1.0);
                    let src = e.f("source").map(|v| v.text()).unwrap_or_default();
                    flags.push(format!("{f:.0}:{src}"));
                }
            }
        }
        cvr_host::log!("[vitals-hit] DealDamages(before) dmg={dmg:.2} flags=[{}]\n", flags.join(", "));
    }
    let tid = entity_id(&target);
    if tid == 0 {
        return;
    }
    let exec_target = super::vr_perks::is_execution_target(tid);
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let pl = if !data.is_null() { instigator_player(&data) } else { Handle::null() };
    let key = hit.instance as usize;
    let is_finisher_ticket = if !pl.is_null() {
        with(&pl, |c| {
            c.hit_ticket
                .get(&key)
                .and_then(|&(serial, _)| c.enhanced.iter().find(|t| t.serial == serial && !t.confirmed))
                .is_some_and(|t| t.finisher_eligible || t.in_execution)
        })
    } else {
        false
    };
    if !exec_target && !is_finisher_ticket {
        return;
    }
    sanitize_execution_attack_data(&data, &target);
    let computed = rt::field(&hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if computed.is_null() {
        return;
    }
    // Non-melee ticks (e.g. Bleeding / Burning / Shock DoTs) on an active execution target must not steal the kill
    // or disrupt the standing execution reactions while the player is slashing.
    if exec_target && !is_finisher_ticket {
        if !data.is_null() && !is_melee_attack(&data) {
            rt::call(&computed, "MultAttackValue", &[A::N(0.0)]);
            rt::call(&data, "AddFlag", &[A::N(r::ev("hitFlag", "DealNoDamage")), n("VRFinisherExec")]);
            return;
        }
    }
    let pools = super::game_system("GetStatPoolsSystem");
    if pools.is_null() {
        return;
    }
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    let sid = [tid, 0u64];
    let hp_pct = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(true)]).unwrap_or(0.0);
    let hp_pts = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(false)]).unwrap_or(0.0);
    let max_hp = rt::num(&pools, "GetStatPoolMaxPointValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum)])
        .filter(|&v| v > 1.0)
        .unwrap_or_else(|| if hp_pct > 0.5 && hp_pts > 0.0 { hp_pts / (hp_pct * 0.01) } else { 250.0 });
    let instigator = if !pl.is_null() { pl } else { super::belt::player() };
    let hp_eff = if hp_pct < 38.0 || hp_pts < 60.0 {
        let target_pct = (60.0 / max_hp * 100.0).clamp(45.0, 90.0);
        rt::call(
            &pools,
            "RequestSettingStatPoolValue",
            &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::N(target_pct), A::H(&instigator), A::B(true), A::B(true)],
        );
        (max_hp * target_pct * 0.01).max(hp_pts)
    } else {
        hp_pts
    };
    // Final post-crit clamp: small positive damage so blood VFX, cut marks, audio, and `blade::publish_hit` all fire,
    // while keeping `initialDamageValue << currentHealthValue` so `WasKillingBlow` / `Defeated` NEVER fire!
    let total_final = rt::num(&computed, "GetTotalAttackValue", &[A::N(health_enum)]).unwrap_or(0.0);
    let cap = (hp_eff * 0.06).clamp(2.0, 14.0).min((hp_eff - 20.0).max(1.0));
    if total_final > cap && total_final > 1e-3 {
        rt::call(&computed, "MultAttackValue", &[A::N(cap / total_final)]);
    }
}
/// Read exact engine `hitShapeName`, `hitPosition` (or `shape.enter()`), and `hitDirection` from a real `gameHitEvent`.
fn extract_native_hit_impact(hit: &Handle, fallback_dir: V3) -> (Option<String>, Option<V3>, V3) {
    let (shape_name, shape_enter) = super::blade::hit_primary_shape(hit);
    let hit_pos = shape_enter.or_else(|| {
        let f = rt::field(hit, "hitPosition")?;
        // SAFETY: gameHitEvent.hitPosition is a Vector4 ([f32; 4]).
        let p = unsafe { *(f.ptr as *const [f32; 4]) };
        if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() && (p[0].abs() + p[1].abs() + p[2].abs()) > 1e-3 {
            Some([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
        } else {
            None
        }
    });
    let hit_dir = rt::field(hit, "hitDirection")
        .and_then(|f| {
            // SAFETY: gameHitEvent.hitDirection is a Vector4 ([f32; 4]).
            let d = unsafe { *(f.ptr as *const [f32; 4]) };
            let v = [f64::from(d[0]), f64::from(d[1]), f64::from(d[2])];
            (d[0].is_finite() && d[1].is_finite() && d[2].is_finite() && len(v) > 0.05).then(|| norm(v))
        })
        .unwrap_or(fallback_dir);
    (shape_name, hit_pos, hit_dir)
}
fn try_queue_native_finisher(pl: &Handle, hit: &Handle, speed: f64, fallback_dir: V3, thrown: bool) {
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() || target.is_null() || super::blade::hit_rejected(&data) {
        return;
    }
    let already_flagged = rt::call(&data, "HasFlag", &[A::N(r::ev("hitFlag", "FinisherTriggered"))])
        .is_some_and(|o| Val::of(&o).bool());
    if already_flagged {
        return;
    }
    let weapon = r::o(&data, "GetWeapon", &[]);
    let (shape_name, hit_pos, hit_dir) = extract_native_hit_impact(hit, fallback_dir);
    if super::vr_perks::queue_native_finisher_hit(pl, &weapon, &target, hit_pos, hit_dir, shape_name, speed, thrown) {
        // Stamp the REAL native gameHitEvent BEFORE SendDamageEvents broadcasts it so native listeners
        // (HitReactionComponent, perks, telemetry, quests) see FinisherTriggered on the authentic hit!
        rt::call(&data, "AddFlag", &[A::N(r::ev("hitFlag", "FinisherTriggered")), n("Finisher")]);
    }
}
fn try_queue_execution_followup(pl: &Handle, hit: &Handle, speed: f64, fallback_dir: V3) {
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() || target.is_null() || super::blade::hit_rejected(&data) {
        return;
    }
    let weapon = r::o(&data, "GetWeapon", &[]);
    let (shape_name, hit_pos, hit_dir) = extract_native_hit_impact(hit, fallback_dir);
    super::vr_perks::queue_execution_followup_hit(pl, &weapon, &target, hit_pos, hit_dir, shape_name, speed);
}
/// VRMeleeConfirmEnhancedHit: the damage dealt confirms the ticket (a blade's only once its receipt is published)
/// and carries the combo on (not a follow-through's).
fn confirm_enhanced(pl: &Handle, hit: &Handle, damage: f64) {
    let key = hit.instance as usize;
    let now = real_time();
    if !(damage > 0.0) || rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let Some(view) = ticket_view(hit) else { return };
    if view.confirmed {
        return;
    }
    if super::blade::attack_has_impact(&view.attack) && !super::blade::publish_hit(pl, hit, damage, &view) {
        return;
    }
    let follow = super::blade::attack_is_follow(&view.attack);
    let (consumed_leap, finisher_info, exec_followup_info) = with(pl, |c| {
        let disabled = c.enhanced_disabled;
        let Some(t) = c.enhanced.iter_mut().find(|t| t.serial == view.serial && !t.confirmed) else { return (false, None, None) };
        t.confirmed = true;
        // Keep `hit_ticket[key]` alive past `SendDamageEvents` so `HitReactionComponent::GetReactionType`
        // (queued afterwards via `HitReactionRequest`) can still read this confirmed ticket and cap
        // ordinary swings (< MELEE_PUSHBACK_SPEED) to `Twitch`.
        c.hit_ticket.insert(key, (view.serial, now));
        let (target, combo) = (t.target, t.combo);
        let fin = t.finisher_eligible.then_some((t.speed, t.swing_dir));
        let followup = (!t.finisher_eligible && t.in_execution).then_some((t.speed, t.swing_dir));
        c.confirmed_hits += 1;
        c.last_dealt = damage;
        if !disabled && !follow {
            c.combo_target = target;
            c.combo_count = combo;
            c.combo_last = now;
        }
        let leap = if c.post_leap_active {
            c.post_leap_active = false;
            c.post_leap_until = 0.0;
            true
        } else {
            false
        };
        (leap, fin, followup)
    });
    // Feed Goal 3 living-NPC cut/pierce VFX, blade arterial blood coating, and aligned impact-thrust rail seating!
    if let Some(data) = rt::field(hit, "attackData").map(|v| v.handle()).filter(|h| !h.is_null()) {
        let w = r::o(&data, "GetWeapon", &[]);
        let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
        let side = view.side.min(1);
        if !w.is_null() && !target.is_null() && r::is_a(&target, "NPCPuppet") {
            let hp = rt::field(hit, "hitPosition")
                .map(|v| [v.f("X").and_then(|x| x.num()).unwrap_or(0.0) as f32,
                          v.f("Y").and_then(|x| x.num()).unwrap_or(0.0) as f32,
                          v.f("Z").and_then(|x| x.num()).unwrap_or(0.0) as f32])
                .filter(|p| p[0].abs() + p[1].abs() + p[2].abs() > 0.01)
                .unwrap_or_else(|| {
                    world_pos(&target).map(|p| [p[0] as f32, p[1] as f32, p[2] as f32 + 1.2]).unwrap_or([0.0; 3])
                });
            let hd = rt::field(hit, "hitDirection")
                .map(|v| [v.f("X").and_then(|x| x.num()).unwrap_or(0.0) as f32,
                          v.f("Y").and_then(|x| x.num()).unwrap_or(1.0) as f32,
                          v.f("Z").and_then(|x| x.num()).unwrap_or(0.0) as f32])
                .unwrap_or([0.0, 1.0, 0.0]);
            super::blade::pierce::on_confirmed_blade_hit(pl, &w, &target, side, hp, hd, None, view.speed as f32);
        }
    }
    if let Some((speed, swing_dir)) = finisher_info {
        try_queue_native_finisher(pl, hit, speed, swing_dir, false);
    } else if let Some((speed, swing_dir)) = exec_followup_info {
        try_queue_execution_followup(pl, hit, speed, swing_dir);
    }
    if consumed_leap {
        clear_perk_leaped_distance();
        // #56 Spatial Mapping (Relic Mantis Blades): apply Cripple + boosted dismemberment on post-leap follow-up strike.
        if super::vr_perks::spatial_mapping_active() {
            let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
            if !target.is_null() && !r::b(&target, "IsDead", &[]) {
                rt::static_call(
                    "StatusEffectHelper",
                    "ApplyStatusEffect",
                    &[A::H(&target), A::Name(red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Crippled"))],
                );
            }
        }
    }
}
/// gameHitEvent.vrMeleeEnhancedTicket as the blade reads it.
pub(super) struct TicketView {
    pub serial: u64,
    pub attack: Handle,
    pub weapon: Item,
    pub side: usize,
    pub target: u64,
    pub speed: f64,
    pub confirmed: bool,
}
/// The enhanced ticket the hit claimed (its instigator's).
pub(super) fn ticket_view(hit: &Handle) -> Option<TicketView> {
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let pl = instigator_player(&data);
    if pl.is_null() {
        return None;
    }
    let key = hit.instance as usize;
    if let Some(view) = with(&pl, |c| {
        let &(serial, _) = c.hit_ticket.get(&key)?;
        let t = c.enhanced.iter().find(|t| t.serial == serial)?;
        Some(TicketView { serial, attack: t.attack.clone(), weapon: t.weapon, side: t.side, target: t.target, speed: t.speed, confirmed: t.confirmed })
    }) {
        return Some(view);
    }
    // Fallback if the engine ever cloned/re-wrapped `gameHitEvent` before `HitReactionRequest`:
    // match the newest claimed enhanced ticket for this target, weapon, and attack definition.
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let weapon = r::o(&data, "GetWeapon", &[]);
    let definition = r::o(&data, "GetAttackDefinition", &[]);
    if target.is_null() || weapon.is_null() || definition.is_null() {
        return None;
    }
    let (tid, wid) = (entity_id(&target), item_id(&weapon));
    let candidates: Vec<TicketView> = with(&pl, |c| {
        c.enhanced
            .iter()
            .rev()
            .filter(|t| t.claimed && t.target == tid && same_item(&t.weapon, &wid))
            .map(|t| TicketView { serial: t.serial, attack: t.attack.clone(), weapon: t.weapon, side: t.side, target: t.target, speed: t.speed, confirmed: t.confirmed })
            .collect()
    });
    candidates.into_iter().find(|t| super::blade::same_attack(&t.attack, &definition))
}
fn instigator_player(data: &Handle) -> Handle {
    let i = r::o(data, "GetInstigator", &[]);
    if r::is_a(&i, "PlayerPuppet") {
        i
    } else {
        Handle::null()
    }
}
/// DamageSystem.CalculateDamageVariants (before): the player's melee hit enhanced.
fn calculate_damage(call: &mut Call) {
    let hit = call.arg_handle(0);
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let computed = rt::field(&hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() || computed.is_null() || rt::field(&hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let pl = instigator_player(&data);
    if !pl.is_null() {
        if is_melee_attack(&data) {
            // #4 Skullcracker: stamina-scaled damage boost on physical QuickMelee / firearm bash hits.
            let skull = super::vr_perks::skullcracker_quickmelee_mult();
            if skull > 1.01 {
                let att_type = rt::call(&data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
                if att_type == rt::enum_value("gamedataAttackType", "QuickMelee") {
                    rt::call(&computed, "MultAttackValue", &[A::N(skull)]);
                }
            }
            apply_enhanced(&pl, &hit);
        } else {
            // #50 Act of Mercy: native thrown knife / axe hit on a finisher-eligible target.
            let att_type = rt::call(&data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
            if att_type == rt::enum_value("gamedataAttackType", "Thrown") {
                let target = rt::field(&hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
                let weapon = r::o(&data, "GetWeapon", &[]);
                if !target.is_null() && super::vr_perks::check_native_finisher_candidate(&pl, &weapon, &target, true) {
                    let now = real_time();
                    let key = hit.instance as usize;
                    with(&pl, |c| {
                        c.thrown_finisher_hits.retain(|&(_, t)| now - t <= 2.0);
                        if !c.thrown_finisher_hits.iter().any(|&(k, _)| k == key) {
                            c.thrown_finisher_hits.push((key, now));
                        }
                    });
                }
            }
        }
    }
}
/// DamageSystem.SendDamageEvents (before): the health the enhanced hit took confirms it.
fn send_damage(call: &mut Call) {
    let hit = call.arg_handle(0);
    let key = hit.instance as usize;
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let pl = instigator_player(&data);
    if pl.is_null() {
        return;
    }
    let (has_ticket, has_thrown) = with(&pl, |c| {
        let tk = c.hit_ticket.get(&key).is_some_and(|&(serial, _)| {
            c.enhanced.iter().any(|t| t.serial == serial && !t.confirmed)
        });
        let th = if !c.thrown_finisher_hits.is_empty() {
            if let Some(pos) = c.thrown_finisher_hits.iter().position(|&(k, _)| k == key) {
                c.thrown_finisher_hits.swap_remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        (tk, th)
    });
    if !has_ticket && !has_thrown {
        return;
    }
    // resourcesLost: a script_ref to an array of SDamageDealt
    let Some((p, ty)) = call.arg(1) else { return };
    let (arr, arr_ty) = if ty.name().text().starts_with("script_ref:") {
        // SAFETY: a ScriptRef's inner type and value pointer.
        unsafe {
            let w = p as *const usize;
            (*w.add(3) as *mut core::ffi::c_void, (*w.add(2) as *const red4ext_abi::rtti::IType).as_ref())
        }
    } else {
        (p, Some(ty))
    };
    let Some(arr_ty) = arr_ty else { return };
    let health = rt::enum_value("gamedataStatPoolType", "Health");
    let mut damage = 0.0;
    for e in r::items(&Val { ptr: arr, ty: arr_ty }) {
        if e.f("affectedStatPool").and_then(|v| v.num()) == Some(health) {
            damage += e.f("value").and_then(|v| v.num()).unwrap_or(0.0);
        }
    }
    if has_ticket {
        confirm_enhanced(&pl, &hit, damage);
    }
    if has_thrown && damage > 0.0 && !rt::field(&hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        try_queue_native_finisher(&pl, &hit, 8.0, [0.0; 3], true);
    }
}
/// DamageSystem.ModifyHitData (after): a melee blow the player deflected (not while blocking) counts toward the
/// deflect tutorial.
fn deflect_tutorial(call: &mut Call) {
    let hit = call.arg_handle(0);
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if rt::field(&hit, "projectionPipeline").is_some_and(|v| v.bool()) || data.is_null() || !r::b(&data, "WasDeflected", &[]) || !is_melee_attack(&data) {
        return;
    }
    let pl = rt::field(&hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if !r::is_a(&pl, "PlayerPuppet") {
        return;
    }
    if let Ok(defs) = super::boards::defs() {
        if let Ok(def) = super::boards::definition(&defs, "PlayerStateMachine") {
            if let (Ok(board), Ok(id)) = (super::boards::local_board(entity_id(&pl), def), super::boards::field(def, "Melee")) {
                if !board.is_null() && rt::num(&board, "GetInt", &[A::P(id)]) == Some(2.0) {
                    return;
                }
            }
        }
    }
    let quests = super::game_system("GetQuestsSystem");
    if rt::num(&quests, "GetFact", &[n("disable_tutorials")]) == Some(0.0) {
        let count = rt::num(&quests, "GetFact", &[n("melee_deflect_tutorial")]).unwrap_or(0.0);
        rt::call(&quests, "SetFact", &[n("melee_deflect_tutorial"), A::N(count + 1.0)]);
    }
}
/// ScriptedPuppet.OnDamageReceived (after): an NPC's damage counted, the player's own swing's hit confirmed.
fn damage_received(call: &mut Call) {
    let npc = call.this();
    let ev = call.arg_handle(0);
    let total = rt::field(&ev, "totalDamageReceived").and_then(|v| v.num()).unwrap_or(0.0);
    let hit = rt::field(&ev, "hitEvent").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if r::b(&npc, "IsPlayer", &[]) || total <= 0.0 || data.is_null() {
        return;
    }
    let pl = super::belt::player();
    if pl.is_null() {
        return;
    }
    with(&pl, |c| c.damage_events += 1);
    let instigator = r::o(&data, "GetInstigator", &[]);
    if !instigator.is_null() && entity_id(&instigator) == entity_id(&pl) {
        confirm_hit(&pl, &data, &npc, total);
        super::vr_perks::flush_native_finisher_on_damage(&pl, &npc, &hit, total);
    }
}
/// VRCyberwareConfirmHit: the hit matched to a swing's attack on its intended target, counted once a target.
fn confirm_hit(pl: &Handle, data: &Handle, receiver: &Handle, damage: f64) {
    let weapon = r::o(data, "GetWeapon", &[]);
    let definition = r::o(data, "GetAttackDefinition", &[]);
    if weapon.is_null() || definition.is_null() || !is_melee_attack(data) {
        if melee_trace_on() {
            cvr_host::log!(
                "[melee-trace] the player's hit is not a melee attack (weapon {}, definition {}, melee {})\n",
                !weapon.is_null(),
                !definition.is_null(),
                is_melee_attack(data)
            );
        }
        return;
    }
    let (now, rid, wid, tid) = (sim_time(), record_id(&definition), item_id(&weapon)[0], entity_id(receiver));
    let candidates: Vec<(usize, Handle)> = with(pl, |c| {
        c.tickets
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, t)| t.intended == tid && t.weapon[0] == wid && now >= t.time && now - t.time < 0.35 && !t.targets.contains(&tid))
            .map(|(i, t)| (i, t.attack.clone()))
            .collect()
    });
    let trace = melee_trace_on();
    let open = candidates.len();
    let Some((i, attack)) = candidates.into_iter().find(|(_, a)| super::blade::same_attack(a, &definition) && record_id(a) == rid) else {
        if trace {
            cvr_host::log!("[melee-trace] a melee hit on the NPC not matched to a swing ({open} open ticket(s) for it)\n");
        }
        return;
    };
    with(pl, |c| {
        if let Some(t) = c.tickets.get_mut(i) {
            t.targets.push(tid);
            c.hit_count += 1;
            c.last_native_damage = damage;
            c.last_hit_delay = now - t.time;
        }
    });
    let impact = super::blade::attack_has_impact(&attack);
    if trace {
        cvr_host::log!("[melee-trace] hit confirmed: {damage:.1} damage, {}\n", if impact { "a blade impact (the haptic pulse and the sound)" } else { "the sound" });
    }
    if impact {
        native::<()>("VRHapticEvent", &[Value::Int32(14), Value::Int32(guard_hands(pl))]);
    }
    // The hit's sound for every confirmed stroke, a blade's physical contact as well: main gave a blade impact only the
    // haptic pulse, so a katana's hits were silent while a fist's were heard.
    let played = rt::static_call("GameObject", "PlaySoundEvent", &[A::H(receiver), n("w_feedback_hit_npc")]).is_some();
    if trace {
        cvr_host::log!("[melee-trace] GameObject.PlaySoundEvent(w_feedback_hit_npc) sent (a result value: {played})\n");
    }
}

// ---------------------------------------------------------------- sounds
/// PlayerPuppet.VRMeleeWhoosh: the audio configs' whoosh (and its detail layer) by the weapon family, fast or not.
pub(super) fn whoosh(weapon: &Handle, fast: bool, strong: bool) {
    let t = weapon_type(weapon);
    let pick = |f: &'static str, s: &'static str| if fast { f } else { s };
    let (a, b): (&str, &str) = match t.as_str() {
        "Wea_Katana" | "Wea_Sword" | "Wea_LongBlade" => ("w_melee_katana_whoosh", ""),
        "Wea_ShortBlade" | "Wea_Knife" | "Wea_Machete" => (pick("w_melee_blade_whoosh_fast", "w_melee_blade_whoosh_normal"), "w_melee_detail_knife_ring"),
        "Wea_Axe" => (pick("w_melee_blade_whoosh_fast", "w_melee_blade_whoosh_normal"), "w_melee_detail_tomahawk"),
        "Wea_Chainsword" => (pick("w_melee_blade_whoosh_fast", "w_melee_blade_whoosh_normal"), pick("w_melee_cut_o_matic_whoosh_fast", "w_melee_cut_o_matic_whoosh")),
        "Wea_Hammer" => (pick("w_melee_sledgehammer_whoosh_fast", "w_melee_sledgehammer_whoosh"), pick("w_melee_sledgehammer_detail_ring", "w_melee_sledgehammer_detail_ring_sharp")),
        "Wea_OneHandedClub" | "Wea_TwoHandedClub" | "Wea_Melee" => (
            if strong { "w_melee_blunt_whoosh_heavy" } else { pick("w_melee_blunt_whoosh_fast", "w_melee_blunt_whoosh_low") },
            if loop_family(weapon) == Some(MeleeLoopFamily::Baton) { "w_melee_baton_sparks_loop_stop" } else { "" },
        ),
        "Cyb_MantisBlades" => (if strong { "w_cyb_mantis_whoosh_heavy" } else { pick("w_cyb_mantis_whoosh_fast", "w_cyb_mantis_whoosh") }, "w_cyb_mantis_whoosh_ring"),
        "Cyb_NanoWires" => (pick("w_cyb_nano_wire_whoosh_swirl", "w_cyb_nano_wire_whoosh"), ""),
        "" => return,
        _ => (pick("w_melee_fist_whoosh_fast", "w_melee_fist_whoosh_heavy"), ""),
    };
    for e in [a, b] {
        if !e.is_empty() {
            rt::static_call("GameObject", "PlaySoundEvent", &[A::H(weapon), n(e)]);
        }
    }
}

/// Melee weapon families whose vanilla Wwise events start `isLooping=1` sounds (issue #567):
/// `no_anims.rs` skips `melee_unequip` (`GetWeaponUnEquipDuration = 0`) and physical melee skips
/// `heavy_attack` (`ToMeleeStrongAttack = false`), so these loops must be stopped explicitly on
/// unequip, weapon swap, and charge/hold exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::mechanics) enum MeleeLoopFamily {
    Baton,
    CattleProd,
    Chainsword,
    Dildo,
    Tomahawk,
    Katana,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LoopStopSpec {
    pub loop_events: &'static [&'static str],
    pub silent_stops: &'static [&'static str],
    pub unequip_sound: Option<&'static str>,
    pub loop_vfx: &'static [&'static str],
    pub hold_loop_events: &'static [&'static str],
    pub hold_silent_stops: &'static [&'static str],
    pub hold_vfx: &'static [&'static str],
}

pub(super) fn classify_loop_family(audio_cfg: &str, item_type: &str, record_name: &str) -> Option<MeleeLoopFamily> {
    let cfg = audio_cfg.to_ascii_lowercase();
    let rec = record_name.to_ascii_lowercase();
    if cfg.contains("cattle_prod") || rec.contains("tinker_bell") || rec.contains("cattle_prod") || rec.contains("peter_pan_baton") {
        Some(MeleeLoopFamily::CattleProd)
    } else if cfg.contains("baton") || rec.contains("baton") {
        Some(MeleeLoopFamily::Baton)
    } else if cfg.contains("cutomatic") || cfg.contains("cut_o_matic") || item_type == "Wea_Chainsword" || rec.contains("chainsword") {
        Some(MeleeLoopFamily::Chainsword)
    } else if cfg.contains("dildo") || rec.contains("dildo") {
        Some(MeleeLoopFamily::Dildo)
    } else if cfg.contains("tomahawk") || item_type == "Wea_Axe" {
        Some(MeleeLoopFamily::Tomahawk)
    } else if cfg.contains("katana") || item_type == "Wea_Katana" {
        Some(MeleeLoopFamily::Katana)
    } else {
        None
    }
}

pub(super) fn loop_spec(family: MeleeLoopFamily) -> LoopStopSpec {
    match family {
        MeleeLoopFamily::Baton => LoopStopSpec {
            loop_events: &["w_melee_baton_sparks_start", "w_melee_baton_sparks_loop", "w_melee_baton_equip", "w_melee_baton_first_equip"],
            silent_stops: &["w_melee_baton_sparks_loop_stop"],
            unequip_sound: Some("w_melee_baton_unequip"),
            loop_vfx: &["electric_all_parts_loop", "electric_hold_loop"],
            hold_loop_events: &["w_melee_baton_sparks_start", "w_melee_baton_sparks_loop"],
            hold_silent_stops: &["w_melee_baton_sparks_loop_stop"],
            hold_vfx: &["electric_all_parts_loop", "electric_hold_loop"],
        },
        MeleeLoopFamily::CattleProd => LoopStopSpec {
            loop_events: &["w_melee_cattle_prod_equip", "w_melee_cattle_prod_zap_vfx", "w_melee_cattle_prod_zap_long_vfx"],
            silent_stops: &[],
            unequip_sound: Some("w_melee_cattle_prod_unequip"),
            loop_vfx: &["electric_hold"],
            hold_loop_events: &[],
            hold_silent_stops: &[],
            hold_vfx: &[],
        },
        MeleeLoopFamily::Chainsword => LoopStopSpec {
            loop_events: &["w_melee_cut_o_matic_equip", "w_melee_cut_o_matic_loop", "w_melee_cut_o_matic_charge", "w_melee_cut_o_matic_first_equip"],
            silent_stops: &["w_melee_cut_o_matic_loop_stop"],
            unequip_sound: Some("w_melee_cut_o_matic_unequip"),
            loop_vfx: &["fx_chainsword_idle", "fx_chainsword_start"],
            hold_loop_events: &["w_melee_cut_o_matic_charge"],
            hold_silent_stops: &["w_melee_cut_o_matic_charge_end"],
            hold_vfx: &[],
        },
        MeleeLoopFamily::Dildo => LoopStopSpec {
            loop_events: &["w_melee_dildo_equip", "w_melee_dildo_first_equip_01", "w_melee_dildo_loop"],
            silent_stops: &["w_melee_dildo_loop_stop"],
            unequip_sound: Some("w_melee_dildo_unequip"),
            loop_vfx: &[],
            hold_loop_events: &[],
            hold_silent_stops: &[],
            hold_vfx: &[],
        },
        MeleeLoopFamily::Tomahawk => LoopStopSpec {
            loop_events: &["w_melee_tomahawk_sparks"],
            silent_stops: &["w_melee_tomahawk_sparks_stop"],
            unequip_sound: None,
            loop_vfx: &[],
            hold_loop_events: &["w_melee_tomahawk_sparks"],
            hold_silent_stops: &["w_melee_tomahawk_sparks_stop"],
            hold_vfx: &[],
        },
        MeleeLoopFamily::Katana => LoopStopSpec {
            loop_events: &["w_melee_katana_bending_power_loop", "w_melee_katana_bullet_bending_start"],
            silent_stops: &["w_melee_katana_bending_power_loop_Stop"],
            unequip_sound: None,
            loop_vfx: &[],
            hold_loop_events: &[],
            hold_silent_stops: &[],
            hold_vfx: &[],
        },
    }
}

/// Last weapon EntityID for which the audible unequip SFX was posted (prevents double-play between
/// `HandleWeaponUnequip` and `weapon_frame`'s fallback swap detection).
static LAST_UNEQUIP_SFX_EID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn audio_cfg_of_record(rid: u64) -> String {
    if rid == 0 {
        return String::new();
    }
    super::weapon::flat_u64_of(rid, ".audioWeaponConfiguration")
        .map(|h| CName(h).text().to_string())
        .unwrap_or_default()
}

pub(in crate::mechanics) fn loop_family_for_record(rid: u64, item_type: &str) -> Option<MeleeLoopFamily> {
    if rid == 0 && item_type.is_empty() {
        return None;
    }
    let cfg = audio_cfg_of_record(rid);
    let rec_name = if rid != 0 {
        super::weapon::tdbid_name(rid).unwrap_or_default()
    } else {
        String::new()
    };
    classify_loop_family(&cfg, item_type, &rec_name)
}

pub(in crate::mechanics) fn loop_family(weapon: &Handle) -> Option<MeleeLoopFamily> {
    if weapon.is_null() {
        return None;
    }
    let rid = item_id(weapon)[0];
    let t = weapon_type(weapon);
    loop_family_for_record(rid, &t)
}

fn audio_stop_on(audio: &Handle, event: &str, eid: u64) {
    if audio.is_null() {
        return;
    }
    let ev = CName::hashed(event).0;
    // SAFETY: live AudioSystem handle; Stop(eventName, entityID, emitterName).
    unsafe {
        let _ = crate::script_call::method::<()>(audio.instance, "Stop", &[Value::U64(ev), Value::U64(eid), Value::U64(0)]);
        if eid != 0 {
            let _ = crate::script_call::method::<()>(
                audio.instance,
                "Stop",
                &[Value::U64(ev), Value::U64(eid), Value::U64(CName::hashed("firearm_emitter").0)],
            );
        }
    }
}

fn audio_play_on(audio: &Handle, event: &str, eid: u64) {
    if audio.is_null() {
        return;
    }
    // SAFETY: live AudioSystem handle; Play(eventName, entityID, emitterName).
    unsafe {
        let _ = crate::script_call::method::<()>(
            audio.instance,
            "Play",
            &[Value::U64(CName::hashed(event).0), Value::U64(eid), Value::U64(0)],
        );
    }
}

fn stop_loop_events(
    player: &Handle,
    weapon: Option<&Handle>,
    weapon_eid: Option<u64>,
    loop_events: &[&str],
    silent_stops: &[&str],
    vfx: &[&str],
) {
    let audio = super::game_system("GetAudioSystem");
    let pl_eid = if player.is_null() { 0 } else { entity_id(player) };
    let wpn_eid = weapon_eid.unwrap_or_else(|| weapon.filter(|w| !w.is_null()).map_or(0, entity_id));

    for &ev in loop_events {
        if wpn_eid != 0 {
            audio_stop_on(&audio, ev, wpn_eid);
        }
        if pl_eid != 0 {
            audio_stop_on(&audio, ev, pl_eid);
        }
        audio_stop_on(&audio, ev, 0);
        if let Some(w) = weapon.filter(|w| !w.is_null()) {
            rt::static_call("GameObject", "StopSoundEvent", &[A::H(w), n(ev)]);
        }
        if !player.is_null() {
            rt::static_call("GameObject", "StopSoundEvent", &[A::H(player), n(ev)]);
        }
    }

    for &stop_ev in silent_stops {
        if let Some(w) = weapon.filter(|w| !w.is_null()) {
            rt::static_call("GameObject", "PlaySoundEvent", &[A::H(w), n(stop_ev)]);
        }
        if !player.is_null() {
            rt::static_call("GameObject", "PlaySoundEvent", &[A::H(player), n(stop_ev)]);
        }
        audio_play_on(&audio, stop_ev, 0);
    }

    if let Some(w) = weapon.filter(|w| !w.is_null()) {
        for &fx in vfx {
            rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(w), n(fx)]);
            rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(w), n(fx)]);
        }
    }
}

/// Stop all looping Wwise events and weapon VFX for a looping melee weapon on holster / swap / detach.
pub(in crate::mechanics) fn stop_weapon_loops(
    player: &Handle,
    weapon: Option<&Handle>,
    weapon_eid: Option<u64>,
    family: MeleeLoopFamily,
    play_unequip_sfx: bool,
) {
    let spec = loop_spec(family);
    stop_loop_events(player, weapon, weapon_eid, spec.loop_events, spec.silent_stops, spec.loop_vfx);
    let mut played_unequip = false;
    if play_unequip_sfx {
        if let Some(unequip_ev) = spec.unequip_sound {
            let key = weapon_eid.unwrap_or_else(|| weapon.filter(|w| !w.is_null()).map_or(0, entity_id));
            let already = key != 0 && LAST_UNEQUIP_SFX_EID.swap(key, std::sync::atomic::Ordering::Relaxed) == key;
            if !already {
                if !player.is_null() {
                    rt::static_call("GameObject", "PlaySoundEvent", &[A::H(player), n(unequip_ev)]);
                    played_unequip = true;
                } else if let Some(w) = weapon.filter(|w| !w.is_null()) {
                    rt::static_call("GameObject", "PlaySoundEvent", &[A::H(w), n(unequip_ev)]);
                    played_unequip = true;
                }
            }
        }
    }
    cvr_host::vlog!("[melee-audio] stopped {:?} loops (wpn_eid={:?}, unequip_sfx={})\n", family, weapon_eid, played_unequip);
}

/// Called from `EquipmentBaseTransition::HandleWeaponUnequip` (`Before`) while the weapon object is still attached.
pub(in crate::mechanics) fn on_weapon_unequip(player: &Handle, weapon: &Handle, item_record_id: u64) {
    let fam = loop_family(weapon).or_else(|| loop_family_for_record(item_record_id, ""));
    let Some(family) = fam else { return };
    let eid = if weapon.is_null() { None } else { Some(entity_id(weapon)) };
    stop_weapon_loops(player, (!weapon.is_null()).then_some(weapon), eid, family, true);
}

/// Stop charge/hold-only melee loops (e.g. `w_melee_baton_sparks_start`) when exiting `MeleeHold` / `MeleeChargedHold`.
fn stop_hold_loops(player: &Handle, weapon: &Handle) {
    let Some(family) = loop_family(weapon) else { return };
    let spec = loop_spec(family);
    if spec.hold_loop_events.is_empty() && spec.hold_silent_stops.is_empty() && spec.hold_vfx.is_empty() {
        return;
    }
    stop_loop_events(player, Some(weapon), Some(entity_id(weapon)), spec.hold_loop_events, spec.hold_silent_stops, spec.hold_vfx);
    cvr_host::vlog!("[melee-audio] stopped {:?} hold loops\n", family);
}
/// The weapon record's item type's name ("" without a record).
fn weapon_type(weapon: &Handle) -> String {
    if weapon.is_null() {
        return String::new();
    }
    let rec = r::o(weapon, "GetWeaponRecord", &[]);
    if rec.is_null() {
        return String::new();
    }
    let t = rt::num(&r::o(&rec, "ItemType", &[]), "Type", &[]).unwrap_or(-1.0);
    ITEM_TYPES.iter().find(|n| rt::enum_value("gamedataItemType", n) == t).map_or_else(|| "?".to_string(), |s| (*s).to_string())
}
const ITEM_TYPES: [&str; 26] = [
    "Wea_Katana", "Wea_Sword", "Wea_LongBlade", "Wea_ShortBlade", "Wea_Knife", "Wea_Machete", "Wea_Axe", "Wea_Chainsword", "Wea_Hammer",
    "Wea_OneHandedClub", "Wea_TwoHandedClub", "Wea_Melee", "Cyb_MantisBlades", "Cyb_NanoWires", "Cyb_StrongArms", "Wea_Fists", "Wea_Handgun",
    "Wea_Revolver", "Wea_SubmachineGun", "Wea_SniperRifle", "Wea_LightMachineGun", "Wea_HeavyMachineGun", "Wea_Rifle", "Wea_AssaultRifle",
    "Wea_Shotgun", "Wea_ShotgunDual",
];
const GUN_EQUIPS: [&str; 53] = [
    "w_gun_pistol_power_lexington_equip", "w_gun_pistol_power_liberty_equip", "w_gun_pistol_power_unity_equip", "w_gun_pistol_power_nue_equip",
    "w_gun_pistol_power_slaughtomatic_equip", "w_gun_pistol_power_silverhand_equip", "w_gun_pistol_tech_omaha_equip", "w_gun_pistol_tech_kenshin_equip",
    "w_gun_grit_equip", "w_gun_ticon_equip", "w_gun_pistol_toygun_equip", "w_gun_pistol_smart_chao_equip", "w_gun_pistol_smart_kappa_equip",
    "w_gun_pistol_smart_yukimura_equip", "w_gun_revol_power_overture_equip", "w_gun_revol_power_crusher_equip", "w_gun_revol_power_nova_equip",
    "w_gun_metel_equip", "w_gun_revol_tech_burya_equip", "w_gun_revol_tech_quasar_equip", "w_gun_smg_power_saratoga_equip",
    "w_gun_smg_power_guillotine_equip", "w_gun_smg_power_pulsar_equip", "w_gun_borg4a_equip", "w_gun_warden_equip", "w_gun_smg_tech_senkoh_equip",
    "w_gun_smg_smart_shingen_equip", "w_gun_smg_smart_sidewinder_equip", "w_gun_smg_smart_dian_equip", "w_gun_rifle_power_ajax_equip",
    "w_gun_rifle_power_copperhead_equip", "w_gun_rifle_power_masamune_equip", "w_gun_rifle_power_nowaki_equip", "w_gun_rifle_power_pozhar_equip",
    "w_gun_rifle_power_sor22_equip", "w_gun_rifle_power_kolac_equip", "w_gun_rifle_tech_achilles_equip", "w_gun_shotgun_power_carnage_equip",
    "w_gun_shotgun_power_tactician_equip", "w_gun_shotgun_power_igla_equip", "w_gun_shotgun_power_testera_equip", "w_gun_shotgun_tech_satara_equip",
    "w_gun_shotgun_smart_zhuo_equip", "w_gun_shotgun_smart_palica_equip", "w_gun_sniper_power_grad_equip", "w_gun_osprey_equip",
    "w_gun_sniper_tech_rasetsu_equip", "w_gun_sniper_tech_nekomata_equip", "w_gun_sniper_smart_ashura_equip", "w_gun_lmg_power_ma70_equip",
    "w_gun_lmg_power_defender_equip", "w_gun_hmg_militech_equip", "w_gun_hercules3ax_equip",
];
/// PlayerPuppet.VREquipSound: the draw sound -- melee by family, guns by the record's name token, else by weight.
pub(super) fn equip_sound(weapon: &Handle) {
    if !weapon.is_null() {
        let eid = entity_id(weapon);
        let _ = LAST_UNEQUIP_SFX_EID.compare_exchange(eid, 0, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
    }
    let t = weapon_type(weapon);
    if t.is_empty() {
        return;
    }
    let (a, b): (&str, &str) = match t.as_str() {
        "Wea_Katana" | "Wea_Sword" | "Wea_LongBlade" => ("w_melee_katana_equip", ""),
        "Wea_ShortBlade" | "Wea_Knife" => ("w_melee_knife_additional_equip", "w_melee_detail_knife_ring"),
        "Wea_Machete" => ("w_melee_knife_additional_equip", ""),
        "Wea_Axe" => ("w_melee_detail_tomahawk", "w_melee_knife_additional_equip"),
        "Wea_Chainsword" => ("w_melee_cut_o_matic_equip", ""),
        "Wea_Hammer" => return,
        "Wea_OneHandedClub" | "Wea_TwoHandedClub" | "Wea_Melee" => match loop_family(weapon) {
            Some(MeleeLoopFamily::Baton) => ("w_melee_baton_equip", ""),
            Some(MeleeLoopFamily::CattleProd) => ("w_melee_cattle_prod_zap", ""),
            _ => ("w_melee_detail_bat_equip", ""),
        },
        "Wea_Fists" => ("lcm_mvs_leather_jacket_fast_light", ""),
        "Cyb_MantisBlades" => ("w_cyb_mantis_equip", ""),
        "Cyb_StrongArms" => ("w_cyb_strongarms_equip", ""),
        "Cyb_NanoWires" => ("w_cyb_nano_wire_out", ""),
        _ => ("", ""),
    };
    let play = |e: &str| {
        rt::static_call("GameObject", "PlaySoundEvent", &[A::H(weapon), n(e)]);
    };
    if !a.is_empty() || !b.is_empty() {
        for e in [a, b] {
            if !e.is_empty() {
                play(e);
            }
        }
        return;
    }
    // guns: the record name's token ("Items.Preset_Lexington_Wilson" -> "lexington") against the banks' equips
    let rid = item_id(weapon)[0];
    let text = rt::static_call("TDBID", "ToStringDEBUG", &[A::Name(rid)]).map(|o| Val::of(&o).text()).unwrap_or_default().to_lowercase();
    if let Some(token) = text.split('_').nth(1) {
        let want = format!("_{token}");
        if let Some(e) = GUN_EQUIPS.iter().find(|e| e.contains(&want)) {
            play(e);
            return;
        }
    }
    play(match t.as_str() {
        "Wea_Handgun" | "Wea_Revolver" | "Wea_SubmachineGun" => "w_gun_npc_equip_light",
        "Wea_SniperRifle" | "Wea_LightMachineGun" | "Wea_HeavyMachineGun" => "w_gun_npc_equip_heavy",
        _ => "w_gun_npc_equip_medium",
    });
}

// ---------------------------------------------------------------- the machine's guards
const POST_LEAP_WINDOW: f64 = 1.50;
const LEAP_MOVE_TAIL: f64 = 0.45;

fn si_owner(si: &Handle) -> Handle {
    rt::field(si, "executionOwner").map(|v| v.handle()).unwrap_or_else(Handle::null)
}
/// In the `MeleeWeapon` state machine, `scriptInterface.owner` is the `WeaponObject` itself
/// (`MeleeTransition::GetWeaponObject`), which stays valid even during `OnForcedExit` after unequip.
fn si_weapon(si: &Handle) -> Handle {
    rt::field(si, "owner")
        .map(|v| v.handle())
        .filter(|w| !w.is_null() && r::is_a(w, "WeaponObject"))
        .unwrap_or_else(Handle::null)
}
fn is_player_physical_melee(si: &Handle) -> bool {
    r::is_a(&si_owner(si), "PlayerPuppet") && native::<bool>("VRPhysicalMelee", &[]) == Some(true)
}
fn psm_board(pl: &Handle) -> Option<(Handle, Handle)> {
    let defs = super::boards::defs().ok()?;
    let def = super::boards::definition(&defs, "PlayerStateMachine").ok()?.clone();
    let board = super::boards::local_board(entity_id(pl), &def).ok()?;
    if board.is_null() {
        return None;
    }
    Some((def, board))
}
fn psm_bool(pl: &Handle, field: &str) -> bool {
    let Some((def, board)) = psm_board(pl) else { return false };
    let Ok(id) = super::boards::field(&def, field) else { return false };
    rt::call(&board, "GetBool", &[A::P(id)]).is_some_and(|o| Val::of(&o).bool())
}
fn psm_entity(pl: &Handle, field: &str) -> u64 {
    let Some((def, board)) = psm_board(pl) else { return 0 };
    let Ok(id) = super::boards::field(&def, field) else { return 0 };
    // SAFETY: an EntityID result (8 bytes).
    rt::call(&board, "GetEntityID", &[A::P(id)]).map_or(0, |o| unsafe { *(o.as_ptr() as *const u64) })
}
fn psm_int(pl: &Handle, field: &str) -> i32 {
    let Some((def, board)) = psm_board(pl) else { return -1 };
    let Ok(id) = super::boards::field(&def, field) else { return -1 };
    rt::num(&board, "GetInt", &[A::P(id)]).map_or(-1, |x| x as i32)
}
fn perk_leaped_distance() -> f64 {
    let Ok(defs) = super::boards::defs() else { return 0.0 };
    let Ok(def) = super::boards::definition(&defs, "PlayerPerkData") else { return 0.0 };
    let Ok(board) = super::boards::system_board(def) else { return 0.0 };
    if board.is_null() {
        return 0.0;
    }
    let Ok(id) = super::boards::field(def, "LeapedDistance") else { return 0.0 };
    rt::num(&board, "GetFloat", &[A::P(id)]).unwrap_or(0.0)
}
fn clear_perk_leaped_distance() {
    let Ok(defs) = super::boards::defs() else { return };
    let Ok(def) = super::boards::definition(&defs, "PlayerPerkData") else { return };
    let Ok(board) = super::boards::system_board(def) else { return };
    if board.is_null() {
        return;
    }
    let Ok(id) = super::boards::field(def, "LeapedDistance") else { return };
    rt::call(&board, "SetFloat", &[A::P(id), A::N(0.0), A::B(true)]);
}
/// True while Flash and Thunderclap / Mantis Blades MeleeLeap (or its short deceleration tail) is moving the player,
/// so weapon_combat resets swept geometry without imposing the 0.8 s EQUIP_MUTE.
pub(super) fn is_leap_movement(pl: &Handle) -> bool {
    if pl.is_null() {
        return false;
    }
    let now = real_time();
    with(pl, |c| c.leap_active || (c.leap_ended > 0.0 && now >= c.leap_ended && now - c.leap_ended <= LEAP_MOVE_TAIL))
}
/// True during the post-leap VR swing window so the player's physical swing after releasing RT dispatches
/// `MeleeStrongAttack0` and receives `ModifyDamageWithLeapedDistance`.
pub(super) fn post_leap_strong(pl: &Handle) -> bool {
    if pl.is_null() {
        return false;
    }
    let now = real_time();
    with(pl, |c| c.post_leap_active && now < c.post_leap_until)
}
/// Expire the post-leap strong-swing window and clear `PlayerPerkData.LeapedDistance` if no hit consumed it.
pub(super) fn tick_post_leap(pl: &Handle) {
    if pl.is_null() {
        return;
    }
    let now = real_time();
    let expired = with(pl, |c| {
        if c.post_leap_active && now >= c.post_leap_until {
            c.post_leap_active = false;
            c.post_leap_until = 0.0;
            true
        } else {
            false
        }
    });
    if expired {
        clear_perk_leaped_distance();
    }
}
/// Diagnostic snapshot for the `melee_leap` dev command.
pub(super) fn dev_leap_status() -> String {
    let pl = super::belt::player();
    if pl.is_null() {
        return "no player".into();
    }
    let mw = psm_int(&pl, "MeleeWeapon");
    let ml = psm_bool(&pl, "MeleeLeap");
    let fin = psm_entity(&pl, "FinisherTarget");
    let can_leap = stat(entity_id(&pl), "CanMeleeLeap");
    let can_air = stat(entity_id(&pl), "CanMeleeLeapInAir");
    let bb_dist = perk_leaped_distance();
    let pos = world_pos(&pl).unwrap_or([0.0; 3]);
    let (leaps, active, post, last_d, hits, base, dealt) = with(&pl, |c| {
        (c.leap_count, c.leap_active, c.post_leap_active, c.last_leaped_distance, c.confirmed_hits, c.last_base, c.last_dealt)
    });
    format!(
        "mw={mw} meleeLeap={ml} canLeap={can_leap:.0} canAir={can_air:.0} bbDist={bb_dist:.2} leaps={leaps} active={active} post={post} lastDist={last_d:.2} fin={fin} hits={hits} base={base:.1} dealt={dealt:.1} pos=({:.2},{:.2},{:.2})",
        pos[0], pos[1], pos[2]
    )
}

/// MeleeTransition::WantsToLightAttack / WantsToStrongAttack (scripted statics): refused for the player while physical
/// melee is on (the swing is the attack).
fn wants_attack(call: &mut Call) {
    let si = call.arg_handle(1);
    if is_player_physical_melee(&si) {
        call.set_result_bool(false);
    }
}
/// MeleeTransition::AnyMeleeAttackPressed (scripted static, 1 arg): refused for the player while physical melee is on
/// so RT never triggers MeleeBlockAttack, MeleeDash->SprintAttack, or drops MeleeBlock/MeleeDeflect.
fn any_melee_attack_pressed(call: &mut Call) {
    let si = call.arg_handle(0);
    if is_player_physical_melee(&si) {
        call.set_result_bool(false);
    }
}
/// MeleeEquippingDecisions.ToMeleeEquipAttack / MeleeChargedHoldDecisions.ToMeleeStrongAttack: refused while physical
/// melee is on so holding/releasing RT enters MeleeLeap when a target is in range, or returns to MeleeIdle with no
/// flat-screen attack.
fn block_melee_transition(call: &mut Call) {
    let si = call.arg_handle(1);
    if is_player_physical_melee(&si) {
        call.set_result_bool(false);
    }
}
/// MeleeLeapDecisions.ToMeleeStrongAttack: after Flash & Thunderclap / Relic leap arrives, exit cleanly to MeleeIdle
/// instead of firing a flat-screen MeleeStrongAttack — unless a finisher (`FinisherTarget` / `bossFinisherAttack`) owns
/// the leap.
fn leap_to_strong_attack(call: &mut Call) {
    let (sc, si) = (call.arg_handle(0), call.arg_handle(1));
    if !is_player_physical_melee(&si) {
        return;
    }
    let owner = si_owner(&si);
    let is_finisher = psm_entity(&owner, "FinisherTarget") != 0 || r::b(&sc, "GetBoolParameter", &[n("bossFinisherAttack"), A::B(true)]);
    if !is_finisher {
        call.set_result_bool(false);
    }
}
/// MeleeLeapEvents.OnEnter (after): record active leap movement and arm the strong-swing window when LeapToTarget
/// succeeded so the player's physical swing is never muted by EQUIP_MUTE and gets Flash & Thunderclap's bonus damage.
fn melee_leap_enter(call: &mut Call) {
    let si = call.arg_handle(1);
    if !is_player_physical_melee(&si) {
        return;
    }
    let owner = si_owner(&si);
    if !psm_bool(&owner, "MeleeLeap") {
        return;
    }
    let dist = perk_leaped_distance();
    let now = real_time();
    with(&owner, |c| {
        c.leap_active = true;
        c.leap_started = now;
        c.leap_count += 1;
        if dist > 0.0 {
            c.post_leap_active = true;
            c.post_leap_until = now + 2.0;
            c.last_leaped_distance = dist;
        }
    });
    cvr_host::vlog!("[melee] leap entered: dist={dist:.2} m\n");
}
/// MeleeLeapEvents.OnExit / OnForcedExit (after): clear `IsInMeleeLeapState` (which vanilla only clears in
/// `MeleeAttackGenericEvents.OnExit`, otherwise healing stays blocked) and keep the post-leap strong-swing window live.
fn melee_leap_exit(call: &mut Call) {
    let (sc, si) = (call.arg_handle(0), call.arg_handle(1));
    if !is_player_physical_melee(&si) {
        return;
    }
    let this = call.this();
    let to_strong = rt::field(&this, "m_exitingToMeleeStrongAttack").is_some_and(|v| v.bool());
    if to_strong {
        return;
    }
    rt::call(&sc, "SetPermanentBoolParameter", &[n("IsInMeleeLeapState"), A::B(false), A::B(true)]);
    let owner = si_owner(&si);
    let dist = perk_leaped_distance();
    let now = real_time();
    with(&owner, |c| {
        c.leap_active = false;
        c.leap_ended = now;
        if dist > 0.0 {
            c.post_leap_active = true;
            c.post_leap_until = now + POST_LEAP_WINDOW;
            c.last_leaped_distance = dist;
        }
    });
    cvr_host::vlog!("[melee] leap exited to idle: dist={dist:.2} m\n");
}
/// MeleePublicSafeEvents.OnTick (before): no idle auto-unequip of a melee weapon.
fn no_idle_unequip(call: &mut Call) {
    r::hset(&call.this(), "m_unequipTime", -1.0);
}
/// MeleeHoldEvents.OnExit (after): when exiting hold without advancing into ChargedHold (trigger released),
/// silence charge loops like `w_melee_baton_sparks_start` that vanilla only stops in `heavy_attack` / `melee_unequip`.
fn melee_hold_exit(call: &mut Call) {
    let si = call.arg_handle(1);
    let owner = si_owner(&si);
    if !r::is_a(&owner, "PlayerPuppet") {
        return;
    }
    let still_held = rt::num(&si, "GetActionValue", &[n("MeleeAttack")]).unwrap_or(0.0) > 0.0
        || rt::num(&si, "GetActionValue", &[n("MeleeStrongAttack")]).unwrap_or(0.0) > 0.0;
    if still_held {
        return;
    }
    let mut wpn = si_weapon(&si);
    if wpn.is_null() {
        wpn = super::frame_active_weapon(&owner).unwrap_or_else(|_| Handle::null());
    }
    if !wpn.is_null() {
        stop_hold_loops(&owner, &wpn);
    }
}
/// MeleeChargedHoldEvents.OnExit / OnForcedExit (after): always clear charge/hold loops on exit (issue #567).
fn melee_charged_hold_exit(call: &mut Call) {
    let si = call.arg_handle(1);
    let owner = si_owner(&si);
    if !r::is_a(&owner, "PlayerPuppet") {
        return;
    }
    let mut wpn = si_weapon(&si);
    if wpn.is_null() {
        wpn = super::frame_active_weapon(&owner).unwrap_or_else(|_| Handle::null());
    }
    if !wpn.is_null() {
        stop_hold_loops(&owner, &wpn);
    }
}

/// MeleeChargedHoldDecisions.ExitCondition (after): suppress the 1-frame vanilla clock skew on entry where
/// `ToMeleeChargedHold` (`GetInStateTime() > HoldEnterDuration`) transitions 1 frame before
/// `GetActionStateTime('MeleeAttack') >= HoldEnterDuration` in `ShouldHold`, preventing a spurious 1-frame bounce
/// back to `MeleeIdle` while RT is still held (issue #567).
fn charged_hold_exit_condition(call: &mut Call) {
    if !call.result_bool() {
        return;
    }
    let (sc, si) = (call.arg_handle(0), call.arg_handle(1));
    if !is_player_physical_melee(&si) {
        return;
    }
    let rt_held = rt::num(&si, "GetActionValue", &[n("MeleeAttack")]).unwrap_or(0.0) > 0.5;
    if !rt_held {
        return;
    }
    let block_held = rt::num(&si, "GetActionValue", &[n("MeleeBlock")]).unwrap_or(0.0) > 0.0;
    if block_held {
        return;
    }
    let held_time = rt::num(&si, "GetActionStateTime", &[n("MeleeAttack")]).unwrap_or(1.0);
    if held_time < 0.30 && !r::b(&call.this(), "ShouldInterruptHoldStates", &[A::H(&sc), A::H(&si)]) {
        call.set_result_bool(false);
    }
}

/// The hooks on members, in reds_hooks' table.
pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 16] = [
    ("DamageSystem", "CalculateDamageVariants", Kind::Before, calculate_damage),
    ("DamageSystem", "DealDamages", Kind::Before, deal_damages),
    ("DamageSystem", "SendDamageEvents", Kind::Before, send_damage),
    ("DamageSystem", "ModifyHitData", Kind::After, deflect_tutorial),
    ("ScriptedPuppet", "OnDamageReceived", Kind::After, damage_received),
    ("MeleePublicSafeEvents", "OnTick", Kind::Before, no_idle_unequip),
    ("MeleeEquippingDecisions", "ToMeleeEquipAttack", Kind::Override, block_melee_transition),
    ("MeleeChargedHoldDecisions", "ToMeleeStrongAttack", Kind::Override, block_melee_transition),
    ("MeleeChargedHoldDecisions", "ExitCondition", Kind::After, charged_hold_exit_condition),
    ("MeleeHoldEvents", "OnExit", Kind::After, melee_hold_exit),
    ("MeleeChargedHoldEvents", "OnExit", Kind::After, melee_charged_hold_exit),
    ("MeleeChargedHoldEvents", "OnForcedExit", Kind::After, melee_charged_hold_exit),
    ("MeleeLeapDecisions", "ToMeleeStrongAttack", Kind::Override, leap_to_strong_attack),
    ("MeleeLeapEvents", "OnEnter", Kind::After, melee_leap_enter),
    ("MeleeLeapEvents", "OnExit", Kind::After, melee_leap_exit),
    ("MeleeLeapEvents", "OnForcedExit", Kind::After, melee_leap_exit),
];
/// The hooks on scripted statics.
pub(super) const STATIC_HOOKS: [(&str, &str, Kind, HookFn); 3] = [
    ("MeleeTransition", "WantsToLightAttack", Kind::Override, wants_attack),
    ("MeleeTransition", "WantsToStrongAttack", Kind::Override, wants_attack),
    ("MeleeTransition", "AnyMeleeAttackPressed", Kind::Override, any_melee_attack_pressed),
];

/// A development check (CVR_MELEE_TEST, inherited by the game from the probe session): 45 s into the loaded save the
/// first melee weapon is drawn; at 52 s the weapon's kind, reach and blade, a stroke begun and the blade swept across
/// the player's front are logged, and the weapon put away.
pub(super) fn self_test(dt: f64) {
    thread_local! {
        static T: std::cell::Cell<(f64, u32, usize)> = const { std::cell::Cell::new((0.0, 0, 0)) };
    }
    // the switch read once, at the first tick (it is inherited at launch: set it before the game starts); this runs
    // every frame, and each read took the environment's lock and scanned its block for nothing
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("CVR_MELEE_TEST").is_some()) {
        return;
    }
    let pl = super::belt::player();
    let (t, step, first) = T.with(|c| c.get());
    if pl.is_null() || step >= 3 {
        return;
    }
    let p = pl.instance as usize;
    let first = if first == 0 { p } else { first };
    if p == first || native::<bool>("VRLobbyActive", &[]) == Some(true) {
        T.with(|c| c.set((t, step, first)));
        return;
    }
    let t = t + dt;
    let mut next = step;
    if step == 0 && t > 45.0 {
        super::holster::equip_request(&pl, "RequestFirstMeleeWeapon");
        cvr_host::log!("[melee] self-test: the first melee weapon requested (from Rust)\n");
        next = 1;
    } else if step == 1 && t > 52.0 {
        let w = held_item(&pl);
        let is_weapon = r::is_a(&w, "WeaponObject");
        let d = direction(&w);
        let base = world_pos(&pl).unwrap_or([0.0; 3]);
        let fwd = super::belt::m::<[f32; 4]>(&pl, "GetWorldForward", &[]).map(f3).unwrap_or([0.0, 1.0, 0.0]);
        let start = add(base, [0.0, 0.0, 1.2]);
        let end = add(start, mul(fwd, 1.0));
        let began = is_weapon && begin_swing(&pl, &w, 1, false, 8.0);
        let near_list = npcs(&pl, 30.0);
        let near = near_list.len();
        // through the nearest NPC's chest when there is one (the whole attack path), else across the player's front
        let (s0, e0) = match near_list.first().and_then(world_pos) {
            Some(b) => (add(b, [-0.5, 0.0, 1.1]), add(b, [0.5, 0.0, 1.1])),
            None => (start, end),
        };
        let hits = if began { sweep_hit(&pl, &w, v4(s0, 1.0), v4(e0, 1.0), v4(add(s0, [0.0, 0.3, 0.0]), 1.0), v4(add(e0, [0.0, 0.3, 0.0]), 1.0), 0.08, false, [0.0; 4], false, false, 4.0) } else { 0 };
        if let Some(npc) = near_list.first() {
            let friendly = rt::static_call("GameObject", "IsFriendlyTowardsPlayer", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool());
            let god = super::game_system("GetGodModeSystem");
            let id = [entity_id(npc), 0u64];
            let mode = |m: &str| rt::call(&god, "HasGodMode", &[A::P(id.as_ptr().cast()), A::N(rt::enum_value("gameGodModeType", m))]).is_some_and(|o| Val::of(&o).bool());
            let class = red4ext_abi::rtti::RttiSystem::get().and(unsafe { red4ext_abi::rtti::object_class(npc.instance) }).map(|c| c.class_name().text().to_string()).unwrap_or_default();
            cvr_host::log!(
                "[melee] self-test: the NPC is a {class}, friendly {friendly}, invulnerable {}, immortal {} (from Rust)\n",
                mode("Invulnerable"),
                mode("Immortal")
            );
        }
        let (swings, attacks) = with(&pl, |c| (c.swing_count, c.attack_count));
        let throws = super::melee_throw::counts();
        cvr_host::log!(
            "[melee] self-test: weapon {is_weapon} kind {} reach {:.2} blade ({:.2},{:.2},{:.2}) melee attack {} ; stroke begun {began}, hits {hits}, NPCs within 30 m {near}, swings {swings} attacks {attacks}, throws {:?} (from Rust)\n",
            kind(&w), reach(&w), d[0], d[1], d[2], !melee_attack(&w, false).is_null(), throws
        );
        super::holster::equip_request(&pl, "UnequipWeapon");
        next = 2;
    } else if step == 2 && t > 55.0 {
        let c = with(&pl, |c| (c.attack_count, c.hit_count, c.confirmed_hits, c.last_multiplier, c.damage_events, c.last_native_damage));
        cvr_host::log!(
            "[melee] self-test 3 s later: attacks {} hits {} enhanced confirmed {} last multiplier {:.2} NPC damage events {} last native damage {:.1} (from Rust)\n",
            c.0, c.1, c.2, c.3, c.4, c.5
        );
        cvr_host::log!("[melee] self-test done (from Rust)\n");
        next = 3;
    }
    T.with(|c| c.set((t, next, first)));
}

// ---------------------------------------------------------------- firearm melee & thrown-firearm impacts (Items #13 & #14)

/// Resolve a firearm's own `QuickMelee` attack record (`weapon.GetAttacks()` where `AttackType == QuickMelee`),
/// falling back to TweakDB `Attacks.QuickMelee` so both equipped bash strikes and thrown weapons whose `WeaponObject`
/// was unequipped mid-flight deal native QuickMelee damage.
pub(super) fn quick_melee_record(weapon: &Handle) -> Handle {
    if !weapon.is_null() && r::is_a(weapon, "WeaponObject") {
        if let Some(all) = rt::call(weapon, "GetAttacks", &[]) {
            for x in r::items(&Val::of(&all)) {
                let h = x.handle();
                if !h.is_null() && r::is_a(&h, "Attack_GameEffect") {
                    let rec = r::o(&h, "GetRecord", &[]);
                    let at = r::o(&rec, "AttackType", &[]);
                    let name = rt::call(&at, "Name", &[])
                        .map(|o| Val::of(&o).text())
                        .unwrap_or_default();
                    if name == "QuickMelee" {
                        return rec;
                    }
                }
            }
        }
    }
    let tid = red4ext_abi::tweakdbid::from_name("Attacks.QuickMelee");
    let rec = rt::static_obj("TweakDBInterface", "GetAttackRecord", &[A::Name(tid)]);
    if !rec.is_null() {
        return rec;
    }
    rt::static_obj("TweakDBInterface", "GetRecord", &[A::Name(tid)])
}

/// Map a world impact travel direction against an NPC's world forward vector to Cyberpunk's `AnimFeature_HitReactionsData`
/// `hitDirection` integer convention (`1=Left, 2=Back, 3=Right, 4=Front`).
pub(super) fn hit_direction_int(travel: V3, npc_fwd: V3) -> i32 {
    let fl = (npc_fwd[0] * npc_fwd[0] + npc_fwd[1] * npc_fwd[1]).sqrt();
    let (fx, fy) = if fl > 1e-5 { (npc_fwd[0] / fl, npc_fwd[1] / fl) } else { (0.0, 1.0) };
    // Cyberpunk +X right, +Y fwd, +Z up -> right = (fy, -fx).
    let (rx, ry) = (fy, -fx);
    let df = travel[0] * fx + travel[1] * fy;
    let dr = travel[0] * rx + travel[1] * ry;
    if df.abs() >= dr.abs() {
        if df <= 0.0 { 4 /* Front */ } else { 2 /* Back */ }
    } else if dr >= 0.0 {
        1 /* Left (hit flying toward NPC's right came from their left) */
    } else {
        3 /* Right (hit flying toward NPC's left came from their right) */
    }
}

/// Classify a hit on an NPC into `(EAIHitBodyPart id 1..6, is_leg)` using `HitShapeUserDataBase.GetHitReactionZone`
/// when available, with a live feet-height fallback (`z < hips +0.90m` -> leg, `>= 1.48m` -> head, else torso).
pub(super) fn classify_hit_zone(hit_shape_ud: &Handle, hit_pos: V3, npc: &Handle) -> (i32, bool) {
    if !hit_shape_ud.is_null() && r::is_a(hit_shape_ud, "HitShapeUserDataBase") {
        let zone = rt::static_num("HitShapeUserDataBase", "GetHitReactionZone", &[A::H(hit_shape_ud)]).unwrap_or(-1.0) as i32;
        match zone {
            0 => return (1, false),          // Head
            1 | 2 | 3 => return (2, false),  // ChestLeft / ArmLeft / HandLeft -> LeftTorso
            4 | 5 | 6 => return (3, false),  // ChestRight / ArmRight / HandRight -> RightTorso
            7 => return (4, false),          // Abdomen -> Belly
            8 => return (5, true),           // LegLeft
            9 => return (6, true),           // LegRight
            _ => {}
        }
    }
    let npc_z = world_pos(npc).map_or(hit_pos[2] - 1.1, |p| p[2]);
    let rel_z = hit_pos[2] - npc_z;
    if rel_z >= 1.48 {
        (1, false)
    } else if rel_z >= 0.90 {
        (4, false)
    } else {
        (5, true)
    }
}

/// Queue a native `ForcedHitReactionEvent` on `npc` so firearm melee strikes and upper-body thrown firearm hits
/// reliably play directional Stagger reactions (bypassing vanilla `GetReactionType`'s QuickMelee cooldown quirk).
pub(super) fn queue_forced_reaction(npc: &Handle, hit_type: i32, intensity: i32, hit_source: i32, body_part: i32, hit_dir: i32) {
    if npc.is_null() || r::b(npc, "IsDead", &[]) {
        return;
    }
    let ev = super::lobby_ink::new("ForcedHitReactionEvent");
    if ev.is_null() {
        return;
    }
    r::hset(&ev, "hitIntensity", f64::from(intensity));
    r::hset(&ev, "hitSource", f64::from(hit_source));
    r::hset(&ev, "hitType", f64::from(hit_type));
    r::hset(&ev, "hitBodyPart", f64::from(body_part));
    r::hset(&ev, "hitDirection", f64::from(hit_dir));
    r::hset(&ev, "hitNpcMovementSpeed", -1.0);
    r::hset(&ev, "hitNpcMovementDirection", -1.0);
    rt::call(npc, "QueueEvent", &[A::H(&ev)]);
}

/// Trigger an in-place additive directional hit flinch (`animHitReactionType.Twitch`) directly on the
/// NPC's animation graph — ZERO root-motion step-back, ZERO stagger walking away, ZERO knockdown/tumble!
/// Matches native `HitReactionComponent::SendTwitchDataToAnimationGraph` (`hitReactionComponent.script:4277`).
pub(super) fn queue_inplace_twitch_reaction(
    npc: &Handle,
    intensity: i32,
    hit_source: i32,
    body_part: i32,
    hit_dir: i32,
    anim_variation: i32,
) {
    if npc.is_null() || r::b(npc, "IsDead", &[]) {
        return;
    }
    let feat = super::lobby_ink::new("AnimFeature_HitReactionsData");
    if feat.is_null() {
        return;
    }
    r::hset(&feat, "hitDirection", f64::from(hit_dir));
    r::hset(&feat, "hitIntensity", f64::from(intensity));
    r::hset(&feat, "hitType", 1.0); // animHitReactionType.Twitch (additive in-place flinch, 0 root motion)
    r::hset(&feat, "hitBodyPart", f64::from(body_part));
    r::hset(&feat, "npcMovementSpeed", 0.0);
    r::hset(&feat, "npcMovementDirection", 0.0);
    r::hset(&feat, "stance", 0.0);
    r::hset(&feat, "animVariation", f64::from(anim_variation.rem_euclid(3)));
    r::hset(&feat, "hitSource", f64::from(hit_source));
    if let Some(f) = rt::field(&feat, "useInitialRotation") {
        // SAFETY: useInitialRotation is a Bool field on AnimFeature_HitReactionsData.
        unsafe { *(f.ptr as *mut bool) = false };
    }
    rt::static_call("AnimationControllerComponent", "ApplyFeature", &[A::H(npc), n("hit"), A::H(&feat)]);
    rt::static_call("AnimationControllerComponent", "PushEvent", &[A::H(npc), n("hit")]);
}

/// Check if an NPC is a valid living non-friendly target for firearm melee / thrown-weapon hits.
fn eligible_npc(e: &Handle) -> bool {
    !e.is_null()
        && r::is_a(e, "NPCPuppet")
        && r::b(e, "IsActive", &[])
        && !r::b(e, "IsDead", &[])
        && !r::b(e, "IsDefeated", &[])
        && !rt::static_call("GameObject", "IsFriendlyTowardsPlayer", &[A::H(e)]).is_some_and(|o| Val::of(&o).bool())
}

/// Sweep segment `(prev_a..prev_b) -> (cur_a..cur_b)` against nearby living non-friendly `NPCPuppet` hitshapes
/// (`gameHitRepresentationComponent` via `blade_natives::visit_sweep_contacts`, with a body-cylinder + `"Melee"`
/// raycast fallback). Returns `(npc, npc_id, hit_pos, hit_normal, body_part_id, is_leg)`.
pub(super) fn sweep_npc_hit(
    pl: &Handle,
    prev_a: V3,
    prev_b: V3,
    cur_a: V3,
    cur_b: V3,
    pad: f32,
    max_player_dist: f64,
    ignore_id: impl Fn(u64) -> bool,
) -> Option<(Handle, u64, V3, V3, i32, bool)> {
    let mid = mul(add(cur_a, cur_b), 0.5);
    let half_seg = dist(cur_a, cur_b) * 0.5 + dist(prev_a, cur_a).max(dist(prev_b, cur_b)) + f64::from(pad) + 1.4;
    let mut best: Option<(f64, Handle, u64, V3, V3, i32, bool)> = None;

    let ends: [[f32; 3]; 4] = [
        [prev_a[0] as f32, prev_a[1] as f32, prev_a[2] as f32],
        [prev_b[0] as f32, prev_b[1] as f32, prev_b[2] as f32],
        [cur_a[0] as f32, cur_a[1] as f32, cur_a[2] as f32],
        [cur_b[0] as f32, cur_b[1] as f32, cur_b[2] as f32],
    ];

    for npc in npcs(pl, max_player_dist) {
        if !eligible_npc(&npc) {
            continue;
        }
        let id = entity_id(&npc);
        if id == 0 || ignore_id(id) {
            continue;
        }
        let Some(np) = world_pos(&npc) else { continue };
        let npc_mid = add(np, [0.0, 0.0, 1.0]);
        if dist(npc_mid, mid) > half_seg {
            continue;
        }
        let comp = super::blade::hit_representation(&npc);
        let mut hit_here = false;
        if !comp.is_null() {
            let mut local_best: Option<(f64, V3, V3, Handle)> = None;
            crate::blade_natives::visit_sweep_contacts(
                comp.instance.cast(),
                &ends,
                |obs| {
                    if obs.hit.depth <= 0.0 {
                        return;
                    }
                    let t = f64::from(obs.hit.time).clamp(0.0, 1.0);
                    let u = f64::from(obs.hit.fraction).clamp(0.0, 1.0);
                    let score = t - f64::from(obs.hit.depth) * 0.05;
                    if local_best.as_ref().is_none_or(|b| score < b.0) {
                        let p0 = add(prev_a, mul(sub(cur_a, prev_a), t));
                        let p1 = add(prev_b, mul(sub(cur_b, prev_b), t));
                        let hp = add(p0, mul(sub(p1, p0), u));
                        let cen = [f64::from(obs.center[0]), f64::from(obs.center[1]), f64::from(obs.center[2])];
                        let hn = norm(sub(hp, cen));
                        let ud = obs.item.user_data_handle();
                        local_best = Some((score, hp, hn, ud));
                    }
                },
                None,
                None,
            );
            if let Some((score, hp, hn, ud)) = local_best {
                hit_here = true;
                let (part, is_leg) = classify_hit_zone(&ud, hp, &npc);
                let dist_key = dist(prev_a, hp) + score.max(0.0) * 0.01;
                if best.as_ref().is_none_or(|b| dist_key < b.0) {
                    best = Some((dist_key, npc.clone(), id, hp, hn, part, is_leg));
                }
            }
        }
        // Fallback cylinder sweep (legs 0.10..0.90, upper body 0.90..1.72, radius 0.24 + pad) if HitRepresentation had no shapes loaded yet.
        if !hit_here {
            let r = 0.24 + f64::from(pad);
            let mut best_u = f64::MAX;
            let mut best_hp = [0.0; 3];
            for step in 0..=4 {
                let s = f64::from(step) * 0.25;
                let p0 = add(prev_a, mul(sub(cur_a, prev_a), s));
                let p1 = add(prev_b, mul(sub(cur_b, prev_b), s));
                for seg_step in 0..=3 {
                    let u = f64::from(seg_step) / 3.0;
                    let q = add(p0, mul(sub(p1, p0), u));
                    if q[2] >= np[2] + 0.05 && q[2] <= np[2] + 1.75 {
                        let dxy = ((q[0] - np[0]).powi(2) + (q[1] - np[1]).powi(2)).sqrt();
                        if dxy <= r && s < best_u {
                            best_u = s;
                            best_hp = q;
                        }
                    }
                }
            }
            if best_u < f64::MAX {
                let n = norm([best_hp[0] - np[0], best_hp[1] - np[1], 0.0]);
                let (part, is_leg) = classify_hit_zone(&Handle::null(), best_hp, &npc);
                let dist_key = dist(prev_a, best_hp);
                if best.as_ref().is_none_or(|b| dist_key < b.0) {
                    best = Some((dist_key, npc.clone(), id, best_hp, n, part, is_leg));
                }
            }
        }
    }
    best.map(|(_, npc, id, hp, hn, part, is_leg)| (npc, id, hp, hn, part, is_leg))
}

/// Dispatch a native QuickMelee `Attack_GameEffect` (dealing game QuickMelee damage, blood/impact FX, and melee stim)
/// plus guaranteed directional `ForcedHitReactionEvent` Stagger when `stun` is true (always for Item #13 firearm bash,
/// and for Item #14 thrown firearms hitting upper-body/head — NEVER for leg hits!).
pub(super) fn firearm_impact_attack(
    pl: &Handle,
    weapon: &Handle,
    npc: &Handle,
    hit_pos: V3,
    travel_dir: V3,
    body_part: i32,
    stun: bool,
    is_throw: bool,
    hit_hands: i32,
) -> bool {
    if pl.is_null() || npc.is_null() || r::b(npc, "IsDead", &[]) {
        return false;
    }
    let rec = quick_melee_record(weapon);
    if rec.is_null() {
        return false;
    }
    let dir = {
        let n = norm(travel_dir);
        if len(n) > 0.5 {
            n
        } else {
            super::belt::m::<[f32; 4]>(pl, "GetWorldForward", &[]).map(f3).unwrap_or([0.0, 1.0, 0.0])
        }
    };
    let attack_weapon = if !weapon.is_null() && r::is_a(weapon, "WeaponObject") {
        weapon.clone()
    } else {
        held_item(pl)
    };
    let Some(ctx) = r::new_struct("AttackInitContext") else { return false };
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &rec);
    r::set_h(&cv, "instigator", pl);
    r::set_h(&cv, "source", pl);
    if !attack_weapon.is_null() {
        r::set_h(&cv, "weapon", &attack_weapon);
    }
    let att = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&att, "Attack_GameEffect") {
        return false;
    }
    let effect = rt::obj(&att, "PrepareAttack", &[A::H(pl)]);
    if effect.is_null() {
        return false;
    }
    let start = sub(hit_pos, mul(dir, 0.30));
    let range = 0.65;
    if let (Some(data), Some(defs)) = (rt::call(&effect, "GetSharedData", &[]), effect_defs()) {
        let rtti = red4ext_abi::rtti::RttiSystem::get();
        let attack_type = rtti
            .and_then(|rt| rt.get_type(CName::hashed("handle:gameAttack_GameEffect")))
            .or_else(|| rtti.and_then(|rt| rt.get_type(CName::hashed("handle:IAttack"))));
        if let Some(ty) = attack_type {
            if let Some(mut h) = Owned::of_type(ty) {
                // SAFETY: handle value of its own type, assigned from `att`.
                unsafe { ty.assign(h.as_mut_ptr().cast(), (&att as *const Handle).cast()) };
                if let Some(var) = super::menu_rt::variant_of(&h) {
                    set_effect(&data, &defs, "attack", "SetVariant", A::P(var.as_ptr().cast()));
                }
            }
        }
        let bx = v4([0.36, 0.36, 0.36], 0.0);
        let pos = v4(start, 1.0);
        let fwd = v4(dir, 0.0);
        set_effect(&data, &defs, "box", "SetVector", A::P(bx.as_ptr().cast()));
        set_effect(&data, &defs, "duration", "SetFloat", A::N(0.06));
        set_effect(&data, &defs, "position", "SetVector", A::P(pos.as_ptr().cast()));
        if let Some(q) = rt::static_call("Quaternion", "BuildFromDirectionVector", &[A::P(fwd.as_ptr().cast())]) {
            set_effect(&data, &defs, "rotation", "SetQuat", A::P(q.as_ptr().cast()));
        }
        set_effect(&data, &defs, "forward", "SetVector", A::P(fwd.as_ptr().cast()));
        set_effect(&data, &defs, "range", "SetFloat", A::N(range));
        set_effect(&data, &defs, "meleeCleave", "SetBool", A::B(false));
        if !attack_weapon.is_null() {
            let fx = rt::call(&attack_weapon, "GetFxPackageQuickMelee", &[])
                .or_else(|| rt::call(&attack_weapon, "GetFxPackage", &[]));
            if let Some(var) = fx.as_ref().and_then(super::menu_rt::variant_of) {
                set_effect(&data, &defs, "fxPackage", "SetVariant", A::P(var.as_ptr().cast()));
            }
        }
        set_effect(&data, &defs, "playerOwnedWeapon", "SetBool", A::B(true));
    }
    let started = r::b(&att, "StartAttack", &[]);
    // Native melee combat audio & haptics.
    let sound_ev = if is_throw { "w_feedback_hit_npc" } else { "Quickmelee_guns" };
    let sound_on = if !is_throw && !attack_weapon.is_null() { &attack_weapon } else { npc };
    rt::static_call("GameObject", "PlaySound", &[A::H(sound_on), n(sound_ev)]);
    if hit_hands != 0 {
        native::<()>("VRHapticEvent", &[Value::Int32(14), Value::Int32(hit_hands)]);
    }
    // Guaranteed directional stagger/stun for firearm bash (always) & upper-body/head thrown gun hits (NEVER on legs!).
    if stun {
        let npc_fwd = super::belt::m::<[f32; 4]>(npc, "GetWorldForward", &[]).map(f3).unwrap_or([0.0, 1.0, 0.0]);
        let hit_dir = hit_direction_int(dir, npc_fwd);
        let hit_source = if is_throw { 0 /* EAIHitSource.Ranged: uses travel vector */ } else { 3 /* EAIHitSource.QuickMelee */ };
        queue_forced_reaction(npc, 3 /* animHitReactionType.Stagger */, 2 /* Heavy */, hit_source, body_part, hit_dir);
    }
    started
}

#[cfg(test)]
mod firearm_impact_tests {
    use super::*;

    #[test]
    fn hit_direction_maps_front_back_left_right_cleanly() {
        let npc_fwd = [0.0, 1.0, 0.0]; // facing +Y (right is +X)
        assert_eq!(hit_direction_int([0.0, -1.0, 0.0], npc_fwd), 4, "into face = Front");
        assert_eq!(hit_direction_int([0.0, 1.0, 0.0], npc_fwd), 2, "into back = Back");
        assert_eq!(hit_direction_int([1.0, 0.0, 0.0], npc_fwd), 1, "moving +X = hit from NPC Left");
        assert_eq!(hit_direction_int([-1.0, 0.0, 0.0], npc_fwd), 3, "moving -X = hit from NPC Right");
    }

    #[test]
    fn confirmed_hit_ticket_survives_for_reaction_hook_and_allows_address_reuse() {
        let mut c = Combat::default();
        let hit_ptr: usize = 0x1234_5678;
        c.enhanced.push(Enhanced {
            attack: Handle::null(),
            weapon: [1, 2],
            side: 1,
            target: 99,
            created: 10.0,
            created_sim: 10.0,
            speed: 3.4,
            swing_dir: [0.0, 1.0, 0.0],
            finisher_armed: false,
            finisher_eligible: false,
            in_execution: false,
            two_handed: false,
            claimed: true,
            confirmed: false,
            combo: 1,
            multiplier: 1.0,
            native_damage: 25.0,
            serial: 1,
        });
        c.hit_ticket.insert(hit_ptr, (1, 10.0));
        // Before confirm: pending in send_damage and blocks duplicate apply_enhanced.
        assert!(c.hit_ticket.get(&hit_ptr).is_some_and(|&(s, _)| c.enhanced.iter().any(|t| t.serial == s && !t.confirmed)));
        // Confirm (SendDamageEvents): marks confirmed WITHOUT deleting hit_ticket.
        c.enhanced[0].confirmed = true;
        c.hit_ticket.insert(hit_ptr, (1, 10.02));
        // Downstream HitReactionComponent::GetReactionType still finds the confirmed ticket & speed!
        let found = c.hit_ticket.get(&hit_ptr).and_then(|&(s, _)| c.enhanced.iter().find(|t| t.serial == s));
        assert!(found.is_some_and(|t| t.confirmed && (t.speed - 3.4).abs() < 1e-6));
        // Second confirm on same hit_ptr is blocked because ticket is already confirmed.
        assert!(!c.hit_ticket.get(&hit_ptr).is_some_and(|&(s, _)| c.enhanced.iter().any(|t| t.serial == s && !t.confirmed)));
        // Registering another attack 0.1 s later must NOT purge the confirmed ticket yet.
        let now = 10.12;
        let sim = 10.12;
        c.enhanced.retain(|t| {
            if t.confirmed {
                now >= t.created && now - t.created <= 2.0
            } else {
                now >= t.created && now - t.created <= 10.0 && sim >= t.created_sim && sim - t.created_sim <= 0.50
            }
        });
        assert_eq!(c.enhanced.len(), 1, "confirmed ticket must survive brief window for queued HitReactionRequest");
        // If engine later reuses `hit_ptr` for a new hit, `already_pending` is false so it can be claimed cleanly.
        let already_pending = c.hit_ticket.get(&hit_ptr).is_some_and(|&(s, _)| c.enhanced.iter().any(|t| t.serial == s && !t.confirmed));
        assert!(!already_pending);
    }

    #[test]
    fn melee_loop_family_classification_covers_all_looping_weapons() {
        assert_eq!(
            classify_loop_family("audio_melee_metadata_baton_alpha", "Wea_OneHandedClub", "Items.Preset_Baton_Alpha"),
            Some(MeleeLoopFamily::Baton)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_baton_beta", "Wea_OneHandedClub", "Items.Preset_Baton_Beta"),
            Some(MeleeLoopFamily::Baton)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_baton_gamma", "Wea_OneHandedClub", "Items.Preset_Baton_Gamma"),
            Some(MeleeLoopFamily::Baton)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_cattle_prod", "Wea_OneHandedClub", "Items.Preset_Baton_Tinker_Bell"),
            Some(MeleeLoopFamily::CattleProd)
        );
        assert_eq!(
            classify_loop_family("", "Wea_OneHandedClub", "Items.Preset_Baton_Tinker_Bell_Legendary"),
            Some(MeleeLoopFamily::CattleProd)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_cutomatic", "Wea_Chainsword", "Items.Preset_Chainsword_Default"),
            Some(MeleeLoopFamily::Chainsword)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_dildo", "Wea_OneHandedClub", "Items.Preset_Dildo_Stout"),
            Some(MeleeLoopFamily::Dildo)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_tomahawk", "Wea_Axe", "Items.Preset_Tomahawk_Default"),
            Some(MeleeLoopFamily::Tomahawk)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_katana", "Wea_Katana", "Items.Preset_Katana_Default"),
            Some(MeleeLoopFamily::Katana)
        );
        assert_eq!(
            classify_loop_family("audio_melee_metadata_baseballbat", "Wea_TwoHandedClub", "Items.Preset_Baseball_Bat_Default"),
            None
        );
    }

    #[test]
    fn melee_loop_stop_specs_include_verified_wwise_stop_events() {
        let baton = loop_spec(MeleeLoopFamily::Baton);
        assert!(baton.loop_events.contains(&"w_melee_baton_sparks_start"));
        assert!(baton.loop_events.contains(&"w_melee_baton_sparks_loop"));
        assert!(baton.silent_stops.contains(&"w_melee_baton_sparks_loop_stop"));
        assert_eq!(baton.unequip_sound, Some("w_melee_baton_unequip"));
        assert!(baton.hold_loop_events.contains(&"w_melee_baton_sparks_start"));

        let prod = loop_spec(MeleeLoopFamily::CattleProd);
        assert!(prod.loop_events.contains(&"w_melee_cattle_prod_equip"));
        assert_eq!(prod.unequip_sound, Some("w_melee_cattle_prod_unequip"));
        assert!(prod.loop_vfx.contains(&"electric_hold"));

        let saw = loop_spec(MeleeLoopFamily::Chainsword);
        assert!(saw.loop_events.contains(&"w_melee_cut_o_matic_equip"));
        assert!(saw.silent_stops.contains(&"w_melee_cut_o_matic_loop_stop"));
        assert_eq!(saw.unequip_sound, Some("w_melee_cut_o_matic_unequip"));

        let dildo = loop_spec(MeleeLoopFamily::Dildo);
        assert!(dildo.loop_events.contains(&"w_melee_dildo_equip"));
        assert!(dildo.silent_stops.contains(&"w_melee_dildo_loop_stop"));
        assert_eq!(dildo.unequip_sound, Some("w_melee_dildo_unequip"));
    }
}

#[cfg(test)]
mod struck_tests {
    use super::*;

    const DOWN: Down = Down { hostile: true, boss: false, mounted: false };

    #[test]
    fn a_blow_lands_on_a_hostile_person_who_is_down() {
        // Defeated or unconscious: the game no longer calls them active, and they are not dead.
        assert!(lands_on(false, false, false, || Some(DOWN)));
    }

    #[test]
    fn a_blow_spares_whom_it_always_spared() {
        assert!(lands_on(false, false, true, || unreachable!("asked of someone standing")));
        assert!(!lands_on(true, false, false, || Some(DOWN)), "a corpse");
        assert!(!lands_on(false, true, false, || Some(DOWN)), "a friend");
        assert!(!lands_on(false, false, false, || None), "inactive, yet not down");
        assert!(!lands_on(false, false, false, || Some(Down { hostile: false, ..DOWN })), "a bystander knocked out");
        assert!(!lands_on(false, false, false, || Some(Down { boss: true, ..DOWN })), "a boss the story keeps down");
        assert!(!lands_on(false, false, false, || Some(Down { mounted: true, ..DOWN })), "someone in a car");
    }
}
