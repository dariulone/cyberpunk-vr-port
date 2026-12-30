//! 1:1 Rust port of Blade Protocol VR 0.9.33 (`world_combat.reds`) combat guards,
//! stealth/knife contact filtering, body/voice holds, body hardness classifier,
//! limb-sparing & lodged health-floor hooks.
//!
//! Zero Lua / Redscript overhead:
//! - Hot hooks (`on_melee_hit_anim_is_muted`, `on_npc_hit`, `on_request_dismemberment`,
//!   `on_stim_*`, `apply_lodged_health_floor`) short-circuit on lock-free `AtomicBool` fast flags
//!   in ~1 ns when no guard window is active.
//! - Zero duplicate detours: `HitReactionComponent.DismembermentConditions` and `NPCPuppet.OnDetach`
//!   call into this module from `blade/hooks.rs`; `DamageSystem.DealDamages` calls from `melee.rs`.

use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::Call;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

static ANY_SPARED: AtomicBool = AtomicBool::new(false);
static ANY_LODGED: AtomicBool = AtomicBool::new(false);
static ANY_VOICE_HELD: AtomicBool = AtomicBool::new(false);
static ANY_KNIFE_DEATH_QUIET: AtomicBool = AtomicBool::new(false);
static ANY_KNIFE_QUIET: AtomicBool = AtomicBool::new(false);
static SURFACE_MUTE_UNTIL_BITS: AtomicU64 = AtomicU64::new(0);

/// Suppress stray melee hit animations/stimuli for `seconds` while a blade is lodged in a world surface (`surface_stab.lua:220`).
pub fn mute_surface_hits(seconds: f64) {
    if seconds <= 0.0 {
        return;
    }
    let until = now_sec() + seconds.clamp(0.0, 0.50);
    let prev = f64::from_bits(SURFACE_MUTE_UNTIL_BITS.load(Relaxed));
    if until > prev {
        SURFACE_MUTE_UNTIL_BITS.store(until.to_bits(), Relaxed);
    }
}

#[inline]
pub fn is_surface_muted() -> bool {
    let bits = SURFACE_MUTE_UNTIL_BITS.load(Relaxed);
    if bits == 0 {
        return false;
    }
    f64::from_bits(bits) > now_sec()
}

struct BodyHold {
    npc: WeakHandle,
    ticks_left: i32,
    delayed_removal: bool,
    next_at: f64,
}

struct VoiceHold {
    until: f64,
    muted_voices: Vec<WeakHandle>,
}

#[derive(Default)]
struct KnifeContact {
    weapon_eid: u64,
    target_tid: u64,
    quiet_until: f64,
    turn_until: f64,
}

#[derive(Default)]
struct GuardState {
    spare_until: HashMap<u64, f64>,
    own_cut_until: HashMap<u64, f64>,
    lodged_until: HashMap<u64, f64>,
    body_holds: HashMap<u64, BodyHold>,
    voice_holds: HashMap<u64, VoiceHold>,
    knife_death_until: HashMap<u64, f64>,
    knife_contact: KnifeContact,
}

// SAFETY: accessed strictly on game main thread (hooks, tick, detach) or under unit tests.
unsafe impl Send for GuardState {}
static GUARDS: Mutex<Option<GuardState>> = Mutex::new(None);

fn sync_fast_flags(g: &GuardState) {
    ANY_SPARED.store(!g.spare_until.is_empty(), Relaxed);
    ANY_LODGED.store(!g.lodged_until.is_empty(), Relaxed);
    ANY_VOICE_HELD.store(!g.voice_holds.is_empty(), Relaxed);
    ANY_KNIFE_DEATH_QUIET.store(!g.knife_death_until.is_empty(), Relaxed);
    ANY_KNIFE_QUIET.store(g.knife_contact.weapon_eid != 0, Relaxed);
}

#[inline]
fn now_sec() -> f64 {
    #[cfg(test)]
    {
        TEST_NOW.with(|c| {
            let v = c.get();
            if v >= 0.0 { v } else { crate::mechanics::melee::real_time() }
        })
    }
    #[cfg(not(test))]
    {
        crate::mechanics::melee::real_time()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_NOW: core::cell::Cell<f64> = const { core::cell::Cell::new(-1.0) };
}

fn find_entity_by_id(tid: u64) -> Handle {
    if tid == 0 {
        return Handle::null();
    }
    let gi = rt::game();
    let eid = [tid, 0u64];
    let mut obj = rt::global_obj(
        "FindEntityByID",
        &[A::P((&gi as *const crate::script_call::GameInstance).cast()), A::P(eid.as_ptr().cast())],
    );
    if obj.is_null() {
        obj = r::so(
            "ScriptGameInstance",
            "FindEntityByID",
            &[A::P((&gi as *const crate::script_call::GameInstance).cast()), A::P(eid.as_ptr().cast())],
        );
    }
    obj
}

fn is_immortal_or_invulnerable(tid: u64) -> bool {
    let god = crate::mechanics::game_system("GetGodModeSystem");
    if god.is_null() {
        return false;
    }
    let id = [tid, 0u64];
    for mode in ["Immortal", "Invulnerable"] {
        let mv = r::ev("gameGodModeType", mode);
        if mv >= 0.0
            && rt::call(&god, "HasGodMode", &[A::P(id.as_ptr().cast()), A::N(mv)])
                .is_some_and(|o| Val::of(&o).bool())
        {
            return true;
        }
    }
    false
}

fn prevention_system() -> Handle {
    let container = crate::mechanics::game_system("GetScriptableSystemsContainer");
    if container.is_null() {
        return Handle::null();
    }
    rt::obj(&container, "Get", &[A::Name(CName::hashed("PreventionSystem").0)])
}

fn restore_body_hold(tid: u64, delayed_removal: bool) {
    if !delayed_removal || tid == 0 {
        return;
    }
    let police = prevention_system();
    if !police.is_null() {
        let eid = [tid, 0u64];
        rt::call(&police, "TrySetNPCMarkedForDespawnAI", &[A::P(eid.as_ptr().cast()), A::B(true)]);
    }
}

fn restore_voice_handles(muted: Vec<WeakHandle>) {
    for wh in muted {
        let comp = wh.lock();
        if !comp.is_null() {
            rt::call(&comp, "Toggle", &[A::B(true)]);
        }
    }
}

// ------------------------------------------------------------------ Public State & Lifecycle

pub fn clear_all() {
    SURFACE_MUTE_UNTIL_BITS.store(0, Relaxed);
    let mut restored_bodies: Vec<(u64, bool)> = Vec::new();
    let mut restored_voices: Vec<WeakHandle> = Vec::new();
    if let Ok(mut lock) = GUARDS.lock() {
        if let Some(g) = lock.as_mut() {
            for (tid, bh) in g.body_holds.drain() {
                restored_bodies.push((tid, bh.delayed_removal));
            }
            for (_, vh) in g.voice_holds.drain() {
                restored_voices.extend(vh.muted_voices);
            }
            g.spare_until.clear();
            g.own_cut_until.clear();
            g.lodged_until.clear();
            g.knife_death_until.clear();
            g.knife_contact = KnifeContact::default();
            sync_fast_flags(g);
        }
    }
    for (tid, delayed) in restored_bodies {
        restore_body_hold(tid, delayed);
    }
    restore_voice_handles(restored_voices);
}

/// Called from `blade/hooks.rs::npc_detach` when an `NPCPuppet` detaches from the world.
pub fn on_npc_detached(_npc: &Handle, tid: u64) {
    if tid == 0 {
        return;
    }
    let mut body_delayed = false;
    let mut voices = Vec::new();
    if let Ok(mut lock) = GUARDS.lock() {
        if let Some(g) = lock.as_mut() {
            g.spare_until.remove(&tid);
            g.own_cut_until.remove(&tid);
            g.lodged_until.remove(&tid);
            g.knife_death_until.remove(&tid);
            if let Some(bh) = g.body_holds.remove(&tid) {
                body_delayed = bh.delayed_removal;
            }
            if let Some(vh) = g.voice_holds.remove(&tid) {
                voices = vh.muted_voices;
            }
            if g.knife_contact.target_tid == tid {
                g.knife_contact.target_tid = 0;
                g.knife_contact.quiet_until = 0.0;
            }
            sync_fast_flags(g);
        }
    }
    restore_body_hold(tid, body_delayed);
    restore_voice_handles(voices);
}

/// 1:1 `world_combat.reds:548-562`: spare limbs from accidental engine dismemberment while thrusting/piercing.
pub fn spare_limbs(tid: u64, seconds: f64) {
    if tid == 0 || seconds <= 0.0 {
        return;
    }
    let now = now_sec();
    let until = now + seconds.clamp(0.0, 2.0);
    let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let g = lock.get_or_insert_with(GuardState::default);
    let entry = g.spare_until.entry(tid).or_insert(until);
    if until > *entry {
        *entry = until;
    }
    ANY_SPARED.store(true, Relaxed);
}

/// 1:1 `world_combat.reds:554-556`: allow our own intentional dismemberment (`+0.35 s`) to bypass `spare_limbs`.
pub fn allow_cut(tid: u64) {
    if tid == 0 {
        return;
    }
    let until = now_sec() + 0.35;
    let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let g = lock.get_or_insert_with(GuardState::default);
    g.own_cut_until.insert(tid, until);
}

/// 1:1 `world_combat.reds:559-562`: true when `spare_until > now && own_cut_until <= now`.
pub fn limbs_spared(tid: u64) -> bool {
    if tid == 0 || !ANY_SPARED.load(Relaxed) {
        return false;
    }
    let now = now_sec();
    let lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(g) = lock.as_ref() else { return false };
    let spared = g.spare_until.get(&tid).is_some_and(|&u| u > now);
    if !spared {
        return false;
    }
    let cut_allowed = g.own_cut_until.get(&tid).is_some_and(|&u| u > now);
    !cut_allowed
}

/// 1:1 `world_combat.reds:434-449`: keeps a pierced living NPC at >= 1% HP while the blade stays lodged
/// (bosses, dead NPCs, and Immortal/Invulnerable targets keep native behavior).
/// Returns `true` if a lethal blow was held (Health <= 1.5%) so withdrawal should finish the kill.
pub fn set_lodged(npc: &Handle, active: bool) -> bool {
    if npc.is_null() {
        return false;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 {
        return false;
    }
    if !active
        || r::b(npc, "IsBoss", &[])
        || r::b(npc, "IsDead", &[])
        || is_immortal_or_invulnerable(tid)
    {
        if let Ok(mut lock) = GUARDS.lock() {
            if let Some(g) = lock.as_mut() {
                g.lodged_until.remove(&tid);
                sync_fast_flags(g);
            }
        }
        return false;
    }
    let now = now_sec();
    {
        let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        let g = lock.get_or_insert_with(GuardState::default);
        g.lodged_until.insert(tid, now + 0.75);
        ANY_LODGED.store(true, Relaxed);
    }
    let pools = crate::mechanics::game_system("GetStatPoolsSystem");
    if pools.is_null() {
        return false;
    }
    let sid = [tid, 0u64];
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(true)])
        .is_some_and(|pct| pct <= 1.5)
}

#[inline]
pub fn is_lodged(tid: u64) -> bool {
    if tid == 0 || !ANY_LODGED.load(Relaxed) {
        return false;
    }
    let now = now_sec();
    let lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    lock.as_ref()
        .and_then(|g| g.lodged_until.get(&tid))
        .is_some_and(|&u| u > now)
}

/// 1:1 `hybrid_combat.reds:192-197`: called from `melee.rs::deal_damages` (Before) to enforce the 1% HP floor
/// on NPCs actively held by `set_lodged`.
pub fn apply_lodged_health_floor(hit: &Handle) {
    if !ANY_LODGED.load(Relaxed) || hit.is_null() {
        return;
    }
    if rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if target.is_null() || !r::is_a(&target, "NPCPuppet") {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(&target);
    if !is_lodged(tid) {
        return;
    }
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() {
        return;
    }
    let cur = rt::num(&data, "GetMinimumHealthPercent", &[]).unwrap_or(0.0);
    if cur < 1.0 {
        rt::call(&data, "SetMinimumHealthPercent", &[A::N(1.0)]);
    }
}

/// 1:1 `world_combat.reds:587-604`:
/// - `2`: mechanical / android / mech / Cerberus chassis
/// - `1`: heavy armor / cyberware (Massive, MaxTac, Cyberpsycho, or Maelstrom/Arasaka/Militech/KangTao non-civilian)
/// - `0`: unarmored flesh
pub fn body_hardness(npc: &Handle) -> i32 {
    if npc.is_null() || !r::is_a(npc, "NPCPuppet") {
        return 0;
    }
    if r::b(npc, "IsMechanical", &[])
        || r::b(npc, "IsAndroid", &[])
        || r::b(npc, "IsMech", &[])
        || r::b(npc, "IsCerberus", &[])
    {
        return 2;
    }
    if r::b(npc, "IsMassive", &[])
        || r::b(npc, "IsMaxTac", &[])
        || r::b(npc, "IsCharacterCyberpsycho", &[])
    {
        return 1;
    }
    if r::b(npc, "IsCharacterCivilian", &[]) {
        return 0;
    }
    let rec = r::o(npc, "GetRecord", &[]);
    if rec.is_null() {
        return 0;
    }
    let aff = r::o(&rec, "Affiliation", &[]);
    if aff.is_null() {
        return 0;
    }
    let side = rt::num(&aff, "Type", &[]).unwrap_or(-1.0);
    for name in ["Maelstrom", "Arasaka", "Militech", "KangTao"] {
        let ev = r::ev("gamedataAffiliation", name);
        if ev >= 0.0 && (side - ev).abs() < 0.5 {
            return 1;
        }
    }
    0
}

/// 1:1 `world_combat.reds:266-271`: prevents police/prevention corpse despawn for ~10 s (`41 * 0.25 s`).
pub fn keep_body(npc: &Handle) {
    if npc.is_null() {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 {
        return;
    }
    let now = now_sec();
    let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let g = lock.get_or_insert_with(GuardState::default);
    if g.body_holds.contains_key(&tid) {
        return;
    }
    g.body_holds.insert(
        tid,
        BodyHold {
            npc: WeakHandle::from_handle(npc),
            ticks_left: 41,
            delayed_removal: false,
            next_at: now,
        },
    );
}

pub fn keep_body_by_tid(tid: u64) {
    let npc = find_entity_by_id(tid);
    if !npc.is_null() && r::is_a(&npc, "NPCPuppet") {
        keep_body(&npc);
    }
}

/// 1:1 `world_combat.reds:327-358`: mutes an NPC's `VoicesetComponent` instances and VO playback for `1.5 s`.
pub fn set_combo_voice(npc: &Handle, active: bool) {
    if npc.is_null() {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 {
        return;
    }
    if !active {
        let voices = {
            let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(g) = lock.as_mut() {
                let v = g.voice_holds.remove(&tid).map(|vh| vh.muted_voices).unwrap_or_default();
                sync_fast_flags(g);
                v
            } else {
                Vec::new()
            }
        };
        restore_voice_handles(voices);
        return;
    }
    let now = now_sec();
    let already_held = {
        let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        let g = lock.get_or_insert_with(GuardState::default);
        if let Some(vh) = g.voice_holds.get_mut(&tid) {
            vh.until = now + 1.5;
            ANY_VOICE_HELD.store(true, Relaxed);
            true
        } else {
            false
        }
    };
    if already_held {
        return;
    }
    let mut muted = Vec::new();
    // SAFETY: reads entity component list on game main thread (same pattern as `effects.rs::update_heat_light`).
    for &[inst, _] in unsafe { crate::anim_lookup::components(npc.instance as usize) } {
        if inst == 0 {
            continue;
        }
        let h = unsafe { Handle::from_instance(inst as *mut _) };
        if !h.is_null() && r::is_a(&h, "VoicesetComponent") && r::b(&h, "IsEnabled", &[]) {
            rt::call(&h, "Toggle", &[A::B(false)]);
            muted.push(WeakHandle::from_handle(&h));
        }
    }
    let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let g = lock.get_or_insert_with(GuardState::default);
    g.voice_holds.insert(tid, VoiceHold { until: now + 1.5, muted_voices: muted });
    ANY_VOICE_HELD.store(true, Relaxed);
}

pub fn set_combo_voice_by_tid(tid: u64, active: bool) {
    if !active {
        let voices = {
            let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(g) = lock.as_mut() {
                let v = g.voice_holds.remove(&tid).map(|vh| vh.muted_voices).unwrap_or_default();
                sync_fast_flags(g);
                v
            } else {
                Vec::new()
            }
        };
        restore_voice_handles(voices);
        return;
    }
    let npc = find_entity_by_id(tid);
    if !npc.is_null() && r::is_a(&npc, "NPCPuppet") {
        set_combo_voice(&npc, true);
    }
}

#[inline]
pub fn is_voice_held(tid: u64) -> bool {
    if tid == 0 || !ANY_VOICE_HELD.load(Relaxed) {
        return false;
    }
    let now = now_sec();
    let lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    lock.as_ref()
        .and_then(|g| g.voice_holds.get(&tid))
        .is_some_and(|vh| vh.until > now)
}

/// 1:1 `world_combat.reds:698-706`: suppresses `gamedataStimType.Dying` broadcast and voice on stealth knife kills.
pub fn mark_knife_quiet_kill(npc: &Handle) {
    if npc.is_null() {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if tid == 0 {
        return;
    }
    let until = now_sec() + 1.50;
    {
        let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        let g = lock.get_or_insert_with(GuardState::default);
        g.knife_death_until.insert(tid, until);
        ANY_KNIFE_DEATH_QUIET.store(true, Relaxed);
    }
    set_combo_voice(npc, true);
}

pub fn is_knife_death_quiet(tid: u64, npc: &Handle) -> bool {
    if tid == 0 || !ANY_KNIFE_DEATH_QUIET.load(Relaxed) {
        return false;
    }
    let now = now_sec();
    let active = {
        let lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        lock.as_ref()
            .and_then(|g| g.knife_death_until.get(&tid))
            .is_some_and(|&u| u > now)
    };
    active && !npc.is_null() && r::b(npc, "IsDead", &[])
}

/// 1:1 `world_combat.reds:803-823`: reserves knife melee contact during in-hand flip (`target_tid = 0`)
/// or stealth abdominal thrust (`target_tid != 0`).
pub fn reserve_knife_contact(weapon_eid: u64, seconds: f64, target_tid: u64) {
    if weapon_eid == 0 {
        return;
    }
    let now = now_sec();
    let expires = now + seconds.clamp(0.0, 0.30);
    let mut lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let g = lock.get_or_insert_with(GuardState::default);
    if g.knife_contact.weapon_eid != weapon_eid {
        g.knife_contact = KnifeContact {
            weapon_eid,
            target_tid: 0,
            quiet_until: 0.0,
            turn_until: 0.0,
        };
    }
    if target_tid != 0 {
        g.knife_contact.target_tid = target_tid;
        g.knife_contact.quiet_until = expires;
    } else {
        g.knife_contact.turn_until = expires;
    }
    ANY_KNIFE_QUIET.store(true, Relaxed);
}

/// 1:1 `world_combat.reds:826-832`: true while the held knife is flipping or reserved against `target_tid`.
pub fn is_knife_quiet(weapon_eid: u64, target_tid: u64) -> bool {
    if super::katana::is_knife_turning() {
        return true;
    }
    if weapon_eid == 0 || !ANY_KNIFE_QUIET.load(Relaxed) {
        return false;
    }
    let now = now_sec();
    let lock = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(g) = lock.as_ref() else { return false };
    if g.knife_contact.weapon_eid != weapon_eid {
        return false;
    }
    g.knife_contact.turn_until > now
        || (target_tid != 0 && g.knife_contact.target_tid == target_tid && g.knife_contact.quiet_until > now)
}

/// 1:1 `world_combat.reds:838-853` (`PCOKnifeAbdomen`):
/// Returns `0` (not eligible), `1` (34% HP wound applied), or `2` (<= 34% HP remaining -> lethal finish).
pub fn knife_abdomen_wound(player: &Handle, target: &Handle, weapon: &Handle) -> i32 {
    if player.is_null() || target.is_null() || weapon.is_null() {
        return 0;
    }
    if !r::b(target, "IsAttached", &[])
        || r::b(target, "IsDead", &[])
        || r::b(target, "IsBoss", &[])
        || r::b(target, "IsMaxTac", &[])
    {
        return 0;
    }
    let tid = crate::mechanics::melee::entity_id(target);
    let weid = crate::mechanics::melee::entity_id(weapon);
    if tid == 0 || weid == 0 || !is_knife_quiet(weid, tid) || is_immortal_or_invulnerable(tid) {
        return 0;
    }
    let pools = crate::mechanics::game_system("GetStatPoolsSystem");
    if pools.is_null() {
        return 0;
    }
    let sid = [tid, 0u64];
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    let pct = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(true)]).unwrap_or(0.0);
    let hp = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(false)]).unwrap_or(0.0);
    if pct <= 0.0 || hp <= 0.0 {
        return 0;
    }
    if pct <= 34.0 {
        return 2;
    }
    let delta = -34.0 * hp / pct;
    rt::call(
        &pools,
        "RequestChangingStatPoolValue",
        &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::N(delta), A::H(player), A::B(false), A::B(false)],
    );
    1
}

/// Per-frame maintenance called from `blade_protocol::tick`: expires windows, updates 0.25 s police
/// body-hold heartbeats, and restores expired muted `VoicesetComponent`s.
pub fn tick(now: f64) {
    let mut due_bodies: Vec<(u64, WeakHandle, i32)> = Vec::new();
    let mut release_bodies: Vec<(u64, bool)> = Vec::new();
    let mut restore_voices: Vec<WeakHandle> = Vec::new();

    if let Ok(mut lock) = GUARDS.lock() {
        if let Some(g) = lock.as_mut() {
            g.spare_until.retain(|_, &mut u| u > now);
            g.own_cut_until.retain(|_, &mut u| u > now);
            g.lodged_until.retain(|_, &mut u| u > now);
            g.knife_death_until.retain(|_, &mut u| u > now);
            if g.knife_contact.weapon_eid != 0
                && g.knife_contact.turn_until <= now
                && g.knife_contact.quiet_until <= now
            {
                g.knife_contact = KnifeContact::default();
            }

            // Expired voice holds
            let expired_voice_ids: Vec<u64> = g
                .voice_holds
                .iter()
                .filter_map(|(&tid, vh)| (vh.until <= now).then_some(tid))
                .collect();
            for tid in expired_voice_ids {
                if let Some(vh) = g.voice_holds.remove(&tid) {
                    restore_voices.extend(vh.muted_voices);
                }
            }

            // 0.25 s body holds (`world_combat.reds:274-299`)
            for (&tid, bh) in g.body_holds.iter_mut() {
                if now >= bh.next_at {
                    bh.ticks_left -= 1;
                    bh.next_at = now + 0.25;
                    due_bodies.push((tid, bh.npc.clone(), bh.ticks_left));
                }
            }

            sync_fast_flags(g);
        }
    }

    restore_voice_handles(restore_voices);

    if !due_bodies.is_empty() {
        let reaction = crate::mechanics::game_system("GetReactionSystem");
        let police = prevention_system();
        let mut mark_delayed: Vec<u64> = Vec::new();
        let mut remove_ids: Vec<u64> = Vec::new();

        for (tid, wh, ticks_left) in due_bodies {
            let npc = wh.lock();
            if npc.is_null() || !r::b(&npc, "IsAttached", &[]) {
                remove_ids.push(tid);
                continue;
            }
            let dead = r::b(&npc, "IsDeadNoStatPool", &[]) || r::b(&npc, "IsDead", &[]);
            if ticks_left <= 0 || (ticks_left < 36 && !dead) {
                remove_ids.push(tid);
                continue;
            }
            if dead {
                let eid = [tid, 0u64];
                if !reaction.is_null() {
                    rt::call(&reaction, "UnmarkDespawnCandidate", &[A::P(eid.as_ptr().cast())]);
                }
                if !police.is_null()
                    && (r::b(&npc, "IsPrevention", &[]) || r::b(&npc, "IsCharacterPolice", &[]))
                {
                    let marked = rt::call_outs(
                        &police,
                        "TryGetNPCMarkedForDespawnAI",
                        &[A::P(eid.as_ptr().cast())],
                        1,
                    )
                    .is_some_and(|(ret, outs)| {
                        ret.as_ref().is_some_and(|o| Val::of(o).bool())
                            && outs.first().is_some_and(|o| Val::of(o).bool())
                    });
                    if marked
                        && rt::call(&police, "TrySetNPCMarkedForDespawnAI", &[A::P(eid.as_ptr().cast()), A::B(false)])
                            .is_some_and(|o| Val::of(&o).bool())
                    {
                        mark_delayed.push(tid);
                    }
                }
            }
        }

        if let Ok(mut lock) = GUARDS.lock() {
            if let Some(g) = lock.as_mut() {
                for tid in mark_delayed {
                    if let Some(bh) = g.body_holds.get_mut(&tid) {
                        bh.delayed_removal = true;
                    }
                }
                for tid in remove_ids {
                    if let Some(bh) = g.body_holds.remove(&tid) {
                        release_bodies.push((tid, bh.delayed_removal));
                    }
                }
            }
        }
        for (tid, delayed) in release_bodies {
            restore_body_hold(tid, delayed);
        }
    }
}

// ------------------------------------------------------------------ Native Rust Script Hooks

/// 1:1 `@wrapMethod(MeleeTransition) ShouldHold` (`world_combat.reds:682-689`):
/// prevents the game from entering a charged-attack hold state while a knife owns trigger reversal or is flipping.
pub(super) fn on_melee_transition_should_hold(call: &mut Call) {
    if super::CFG.enabled.load(Relaxed)
        && (super::katana::is_knife_turning() || super::katana::knife_owns_trigger())
    {
        let iface = call.arg_handle(1);
        let owner = rt::field(&iface, "executionOwner")
            .map(|v| v.handle())
            .unwrap_or_else(Handle::null);
        if !owner.is_null() && r::is_a(&owner, "PlayerPuppet") {
            call.set_result_bool(false);
            return;
        }
    }
    call.original();
}

/// 1:1 `@wrapMethod(StimBroadcasterComponent) TriggerSingleBroadcast` & `AddActiveStimuli`
/// (`world_combat.reds:708-724`): suppresses `gamedataStimType.Dying` on stealth knife kills.
pub(super) fn on_stim_dying_guard(call: &mut Call) {
    if ANY_KNIFE_DEATH_QUIET.load(Relaxed) && super::CFG.enabled.load(Relaxed) {
        let dying = r::ev("gamedataStimType", "Dying");
        if dying >= 0.0 && call.arg_enum(1) == Some(dying as i64) {
            let source = call.arg_handle(0);
            if !source.is_null() && r::is_a(&source, "NPCPuppet") {
                let tid = crate::mechanics::melee::entity_id(&source);
                if is_knife_death_quiet(tid, &source) {
                    call.skip();
                    return;
                }
            }
        }
    }
    call.original();
}

/// 1:1 `@wrapMethod(MeleeHitAnimEventExecutor) IsMuted` (`world_combat.reds:858-870`):
/// mutes melee impact sound/stim during reserved knife turns, stealth abdominal stabs, or surface stabs.
pub(super) fn on_melee_hit_anim_is_muted(call: &mut Call) {
    let surf_muted = is_surface_muted();
    if (surf_muted || ANY_KNIFE_QUIET.load(Relaxed) || super::katana::is_knife_turning())
        && super::CFG.enabled.load(Relaxed)
    {
        if let (Some((ctx_ptr, _)), Some((app_ptr, _))) = (call.arg(0), call.arg(1)) {
            let owner = r::so("EffectScriptContext", "GetInstigator", &[A::P(ctx_ptr.cast_const())]);
            if !owner.is_null() && r::is_a(&owner, "PlayerPuppet") {
                if surf_muted {
                    call.set_result_bool(true);
                    return;
                }
                let victim = r::so("EffectExecutionScriptContext", "GetTarget", &[A::P(app_ptr.cast_const())]);
                if !victim.is_null() && r::is_a(&victim, "NPCPuppet") {
                    let blade = r::so("EffectScriptContext", "GetWeapon", &[A::P(ctx_ptr.cast_const())]);
                    let weid = if blade.is_null() { 0 } else { crate::mechanics::melee::entity_id(&blade) };
                    let tid = crate::mechanics::melee::entity_id(&victim);
                    if is_knife_quiet(weid, tid) {
                        call.set_result_bool(true);
                        return;
                    }
                }
            }
        }
    }
    call.original();
}

/// 1:1 `@wrapMethod(NPCPuppet) OnHit` (`world_combat.reds:878-891`):
/// filters stray melee `OnHit` triggers while the held knife is flipping, stealth-reserved, or lodged in a surface.
pub(super) fn on_npc_hit(call: &mut Call) {
    let surf_muted = is_surface_muted();
    if (surf_muted || ANY_KNIFE_QUIET.load(Relaxed) || super::katana::is_knife_turning())
        && super::CFG.enabled.load(Relaxed)
    {
        let evt = call.arg_handle(0);
        if !evt.is_null() && !rt::field(&evt, "projectionPipeline").is_some_and(|v| v.bool()) {
            let data = rt::field(&evt, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
            let own = |d: &Handle| crate::mechanics::blade::pierce_strike::is_ours(d, crate::mechanics::melee::entity_id(&call.this()));
            if !data.is_null() && !own(&data) {
                let atk_ty = rt::call(&data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
                if rt::static_call("AttackData", "IsMelee", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool()) {
                    let owner = r::o(&data, "GetInstigator", &[]);
                    if !owner.is_null() && r::is_a(&owner, "PlayerPuppet") {
                        if surf_muted {
                            call.set_result_bool(false);
                            return;
                        }
                        let weapon = r::o(&data, "GetWeapon", &[]);
                        let weid = if weapon.is_null() { 0 } else { crate::mechanics::melee::entity_id(&weapon) };
                        let tid = crate::mechanics::melee::entity_id(&call.this());
                        if is_knife_quiet(weid, tid) {
                            call.set_result_bool(false);
                            return;
                        }
                    }
                }
            }
        }
    }
    call.original();
}

/// 1:1 `@wrapMethod(DismembermentComponent) RequestDismemberment` (`world_combat.reds:575-583`):
/// prevents accidental limb/head severing during thrusts/piercing while `limbs_spared` is active.
pub(super) fn on_request_dismemberment(call: &mut Call) {
    if ANY_SPARED.load(Relaxed) && super::CFG.enabled.load(Relaxed) {
        let obj = call.arg_handle(0);
        if !obj.is_null() && r::is_a(&obj, "NPCPuppet") {
            let body = r::ev("gameDismBodyPart", "BODY");
            let part = call.arg_enum(1).unwrap_or(-1);
            if (body < 0.0 || part != body as i64) && limbs_spared(crate::mechanics::melee::entity_id(&obj)) {
                call.skip();
                return;
            }
        }
    }
    call.original();
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn spare_limbs_and_allow_cut_override() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_all();
        TEST_NOW.with(|c| c.set(10.0));
        assert!(!limbs_spared(42));
        spare_limbs(42, 0.75);
        assert!(limbs_spared(42));
        // Explicit mod cut bypasses spare window for 0.35 s
        allow_cut(42);
        assert!(!limbs_spared(42));
        TEST_NOW.with(|c| c.set(10.40));
        assert!(limbs_spared(42));
        // Expires cleanly after 0.75 s
        TEST_NOW.with(|c| c.set(10.80));
        assert!(!limbs_spared(42));
        tick(10.80);
        assert!(!ANY_SPARED.load(Relaxed));
        TEST_NOW.with(|c| c.set(-1.0));
    }

    #[test]
    fn knife_quiet_and_expiry_windows() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_all();
        TEST_NOW.with(|c| c.set(20.0));
        reserve_knife_contact(777, 0.25, 9001);
        assert!(is_knife_quiet(777, 9001));
        assert!(!is_knife_quiet(777, 9002));
        assert!(!is_knife_quiet(888, 9001));
        // Turn-only lease suppresses all targets for that weapon
        reserve_knife_contact(777, 0.20, 0);
        assert!(is_knife_quiet(777, 9002));
        // After expiry, tick clears fast-path flag
        TEST_NOW.with(|c| c.set(20.30));
        assert!(!is_knife_quiet(777, 9001));
        tick(20.30);
        assert!(!ANY_KNIFE_QUIET.load(Relaxed));
        TEST_NOW.with(|c| c.set(-1.0));
    }

    #[test]
    fn lodged_and_voice_hold_expiry() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_all();
        TEST_NOW.with(|c| c.set(50.0));
        {
            let mut lock = GUARDS.lock().unwrap();
            let g = lock.get_or_insert_with(GuardState::default);
            g.lodged_until.insert(1234, 50.75);
            g.voice_holds.insert(1234, VoiceHold { until: 51.50, muted_voices: Vec::new() });
            sync_fast_flags(g);
        }
        assert!(is_lodged(1234));
        assert!(is_voice_held(1234));
        TEST_NOW.with(|c| c.set(50.80));
        assert!(!is_lodged(1234));
        assert!(is_voice_held(1234));
        tick(50.80);
        assert!(!ANY_LODGED.load(Relaxed));
        assert!(ANY_VOICE_HELD.load(Relaxed));
        TEST_NOW.with(|c| c.set(51.60));
        tick(51.60);
        assert!(!is_voice_held(1234));
        assert!(!ANY_VOICE_HELD.load(Relaxed));
        TEST_NOW.with(|c| c.set(-1.0));
    }
}
