//! 1:1 native Rust port of Blade Protocol VR 0.9.33 (`impact.lua`):
//! - Anatomical zone classification (`tete`, `torse_gauche`, `torse_droit`, `ventre`, `jambe_gauche`, `jambe_droite`)
//!   mapped to exact `EAIHitBodyPart` indices `1..=6` (never `0`).
//! - 3-tier hit reaction (`LIGHT < 1.4` Twitch via `AnimFeature_HitReactionsData`, `1.4..4.4` Impact,
//!   `>= 4.4` Stagger with `0.85 s` cooldown, `direction = FRONT = 4`; low-posture forces Twitch + `0.90 s` hold).
//! - Per-NPC individual hit-stop (`60..120 ms` at `0.1x` time dilation via `SetIndividualTimeDilation("pco_mantis_impact")`,
//!   automatically restored to `1.0` in `tick(now)` and `forget(npc)`).
//! - Exit-gap (`90 ms`) + reverse-slash (`>= 1.85 m/s`, `dot <= -0.35`, `>= 0.30 s`) re-arm gate.
//! - Local ragdoll impulses for corpses (`28..95 N`, 1-frame deferred after `CreateForceRagdollEvent`),
//!   planted-blade shoves (`5..30 N`), and downed/unconscious NPCs (`3..16 N`, `z <= 0`, radius `0.22 m`).

use super::body_blow::HARDEST_SWING;
use super::{dot3, len3, posture};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub const LIGHT: f32 = 1.4;
pub const MEDIUM: f32 = 2.4;
pub const STAGGER: f32 = 4.4;
pub const STAGGER_COOLDOWN: f64 = 0.85;
pub const CONTACT_COOLDOWN: f64 = 0.25;
pub const MIN_HIT_SPEED: f32 = 1.35;
pub const SWING_REARM_GAP: f64 = 0.09;
pub const REVERSE_REARM_COOLDOWN: f64 = 0.30;
pub const REVERSE_REARM_SPEED: f32 = 1.85;
pub const STOP_RATE: f32 = 0.1;
pub const REASON: &str = "pco_mantis_impact";
pub const FRONT: i32 = 4;
pub const CORPSE_IMPULSE_RADIUS: f32 = 0.45;
/// A blow given in full (m/s).
pub const CORPSE_BLOW_SPEED: f32 = 5.0;
/// A blow already in the body pushes again once it is this much faster (m/s).
const CORPSE_BLOW_STEP: f32 = 0.5;
pub const SHOVE_MIN: f32 = 5.0;
pub const SHOVE_MAX: f32 = 30.0;
pub const SHOVE_PER_METRE: f32 = 350.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImpactZone {
    Tete,
    TorseGauche,
    TorseDroit,
    Ventre,
    JambeGauche,
    JambeDroite,
}

impl ImpactZone {
    #[inline]
    pub const fn body_part_index(self) -> i32 {
        match self {
            Self::Tete => 1,
            Self::TorseGauche => 2,
            Self::TorseDroit => 3,
            Self::Ventre => 4,
            Self::JambeGauche => 5,
            Self::JambeDroite => 6,
        }
    }
}

/// Exact `impact.lua:35-43` anatomical zone from height above feet & NPC right vector.
#[inline]
pub fn classify_zone(point: [f32; 3], feet: [f32; 3], right: [f32; 2]) -> ImpactZone {
    let h = point[2] - feet[2];
    if h >= 1.50 {
        return ImpactZone::Tete;
    }
    let lat = (point[0] - feet[0]) * right[0] + (point[1] - feet[1]) * right[1];
    let right_side = lat >= 0.0;
    if h < 0.85 {
        return if right_side { ImpactZone::JambeDroite } else { ImpactZone::JambeGauche };
    }
    if h < 1.10 {
        return ImpactZone::Ventre;
    }
    if right_side { ImpactZone::TorseDroit } else { ImpactZone::TorseGauche }
}

/// Exact `impact.lua:45-47` hit-stop duration (`60..120 ms`).
#[inline]
pub fn stop_duration(speed: f32) -> f64 {
    f64::from(0.06 + 0.06 * ((speed - 1.0) / 3.0).clamp(0.0, 1.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReactionPlan {
    pub hit_type: i32,  // 1=Twitch, 2=Impact, 3=Stagger
    pub intensity: i32, // 0=Light, 1=Medium
    pub body_part: i32, // 1..=6
    pub direction: i32, // 4=Front
}

/// Exact `impact.lua:49-60` reaction planner.
#[inline]
pub fn plan_reaction(zone: ImpactZone, speed: f32, allow_stagger: bool) -> ReactionPlan {
    let hit_type = if speed < LIGHT {
        1
    } else if allow_stagger && speed >= STAGGER {
        3
    } else {
        2
    };
    ReactionPlan {
        hit_type,
        intensity: i32::from(speed >= MEDIUM),
        body_part: zone.body_part_index(),
        direction: FRONT,
    }
}

struct HitStopEntry {
    npc: WeakHandle,
    ends: f64,
}

struct PendingCorpseImpulse {
    npc: WeakHandle,
    at: [f32; 4],
    impulse: [f32; 4],
}

struct PendingDownedImpulse {
    npc: WeakHandle,
    pos: [f32; 4],
    impulse: [f32; 4],
    since: f64,
}

#[derive(Default)]
struct ImpactStore {
    last_contact: HashMap<(u64, usize), f64>,
    last_inside: HashMap<(u64, usize), f64>,
    last_dir: HashMap<(u64, usize), [f32; 3]>,
    /// The speed a blow on a corpse has been pushed for.
    pushed: HashMap<(u64, usize), f32>,
    locked_until: HashMap<(u64, usize), f64>,
    /// Contacts begun on a living body, until the blade leaves it.
    on_living: HashSet<(u64, usize)>,
    last_stagger: HashMap<u64, f64>,
    stops: HashMap<u64, HitStopEntry>,
    pending_corpse: Vec<PendingCorpseImpulse>,
    pending_downed: HashMap<u64, PendingDownedImpulse>,
}

// SAFETY: accessed strictly on game main thread.
unsafe impl Send for ImpactStore {}
static STORE: Mutex<Option<ImpactStore>> = Mutex::new(None);

fn with_store<R>(f: impl FnOnce(&mut ImpactStore) -> R) -> R {
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(ImpactStore::default))
}

pub fn note_overlap(key: u64, side: usize, now: f64) {
    with_store(|st| {
        st.last_inside.insert((key, side), now);
    });
}

pub fn is_locked(key: u64, side: usize, now: f64) -> bool {
    with_store(|st| {
        if st.last_inside.get(&(key, side)).is_some_and(|&t| (now - t) < SWING_REARM_GAP) {
            return true;
        }
        st.locked_until.get(&(key, side)).is_some_and(|&until| now < until)
    })
}

pub fn lockout(key: u64, side: usize, now: f64, duration: f64) {
    with_store(|st| {
        let until = now + duration;
        let entry = st.locked_until.entry((key, side)).or_insert(until);
        if until > *entry {
            *entry = until;
        }
        st.last_inside.insert((key, side), now);
    });
}

/// Exact `impact.lua:84-118` re-arm gate (90 ms exit gap OR true reverse slash `>= 1.85 m/s`, `dot <= -0.35`, `>= 0.30 s`).
pub fn accept(key: u64, side: usize, now: f64, move_dir: Option<[f32; 3]>, speed: f32) -> bool {
    with_store(|st| {
        let id = (key, side);
        if st.locked_until.get(&id).is_some_and(|&until| now < until) {
            st.last_inside.insert(id, now);
            return false;
        }
        let last = st.last_contact.get(&id).copied();
        if last.is_some_and(|t| (now - t) < CONTACT_COOLDOWN) {
            st.last_inside.insert(id, now);
            return false;
        }
        let inside = st.last_inside.get(&id).copied();
        if let (Some(lt), Some(it)) = (last, inside) {
            if (now - it) < SWING_REARM_GAP {
                let reversed = st.last_dir.get(&id).zip(move_dir).is_some_and(|(&prev, cur)| {
                    speed >= REVERSE_REARM_SPEED
                        && (now - lt) >= REVERSE_REARM_COOLDOWN
                        && dot3(prev, cur) <= -0.35
                });
                if !reversed {
                    st.last_inside.insert(id, now);
                    return false;
                }
            }
        }
        st.on_living.remove(&id);
        st.last_contact.insert(id, now);
        st.last_inside.insert(id, now);
        if let Some(d) = move_dir {
            st.last_dir.insert(id, d);
        } else {
            st.last_dir.remove(&id);
        }
        true
    })
}

pub fn is_downed(npc: &Handle) -> bool {
    if npc.is_null() {
        return false;
    }
    if r::b(npc, "IsIncapacitated", &[]) {
        return true;
    }
    if rt::static_call("ScriptedPuppet", "IsDefeated", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool()) {
        return true;
    }
    rt::static_call("ScriptedPuppet", "IsUnconscious", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool())
}

pub fn is_mounted(npc: &Handle) -> bool {
    if npc.is_null() {
        return false;
    }
    let gi = rt::game();
    if let Some(o) = rt::static_call(
        "VehicleComponent",
        "IsMountedToVehicle",
        &[A::P((&gi as *const crate::script_call::GameInstance).cast()), A::H(npc)],
    ) {
        return Val::of(&o).bool();
    }
    false
}

pub fn in_transit(npc: &Handle) -> bool {
    if is_mounted(npc) || r::b(npc, "IsRagdollEnabled", &[]) || r::b(npc, "IsRagdolling", &[]) {
        return true;
    }
    let hrc = r::o(npc, "GetHitReactionComponent", &[]);
    if !hrc.is_null() && r::b(&hrc, "IsInKnockdown", &[]) {
        return true;
    }
    crate::mechanics::belt::m::<[f32; 4]>(npc, "GetVelocity", &[])
        .map(|v| v[2].abs() > 0.8)
        .unwrap_or(false)
}

fn is_knocked(npc: &Handle) -> bool {
    if r::b(npc, "IsDead", &[]) || r::b(npc, "IsRagdolling", &[]) {
        return true;
    }
    let hrc = r::o(npc, "GetHitReactionComponent", &[]);
    !hrc.is_null() && r::b(&hrc, "IsInKnockdown", &[])
}

fn set_i32_field(obj: &Handle, field: &str, v: i32) {
    if let Some(f) = rt::field(obj, field) {
        if f.ty.size() == 4 {
            unsafe { *(f.ptr as *mut i32) = v };
        }
    }
}

fn dispatch_reaction(npc: &Handle, plan: ReactionPlan) {
    if plan.hit_type == 1 {
        let feat = crate::mechanics::lobby_ink::new("AnimFeature_HitReactionsData");
        if feat.is_null() {
            return;
        }
        set_i32_field(&feat, "hitType", plan.hit_type);
        set_i32_field(&feat, "hitIntensity", plan.intensity);
        set_i32_field(&feat, "hitDirection", plan.direction);
        set_i32_field(&feat, "hitBodyPart", plan.body_part);
        set_i32_field(&feat, "hitSource", 1);
        set_i32_field(&feat, "stance", 0);
        set_i32_field(&feat, "animVariation", 0);
        super::set_obj_f32(&feat, "npcMovementSpeed", 0.0);
        super::set_obj_f32(&feat, "npcMovementDirection", 0.0);
        let hit_name = CName::hashed("hit").0;
        rt::static_call("AnimationControllerComponent", "ApplyFeatureToReplicate", &[A::H(npc), A::Name(hit_name), A::H(&feat)]);
        rt::static_call("AnimationControllerComponent", "PushEventToReplicate", &[A::H(npc), A::Name(hit_name)]);
        return;
    }
    let evt = crate::mechanics::lobby_ink::new("ForcedHitReactionEvent");
    if evt.is_null() {
        return;
    }
    set_i32_field(&evt, "hitType", plan.hit_type);
    set_i32_field(&evt, "hitIntensity", plan.intensity);
    set_i32_field(&evt, "hitSource", 1);
    set_i32_field(&evt, "hitDirection", plan.direction);
    set_i32_field(&evt, "hitBodyPart", plan.body_part);
    set_i32_field(&evt, "hitNpcMovementDirection", -1);
    set_i32_field(&evt, "hitNpcMovementSpeed", -1);
    rt::call(npc, "QueueEvent", &[A::H(&evt)]);
}

fn set_dilation(npc: &Handle, rate: f32) {
    if npc.is_null() {
        return;
    }
    let reason = CName::hashed(REASON).0;
    let none = CName::hashed("None").0;
    rt::call(
        npc,
        "SetIndividualTimeDilation",
        &[
            A::Name(reason),
            A::N(f64::from(rate)),
            A::N(120.0),
            A::Name(none),
            A::Name(none),
            A::B(true),
            A::B(true),
        ],
    );
}

/// Exact `impact.lua:190-217`: trigger in-place reaction & per-NPC 0.1x hit-stop (`60..120 ms`).
pub fn hit(
    npc: &Handle,
    key: u64,
    point: [f32; 3],
    speed: f32,
    piercing: bool,
    now: f64,
) -> Option<(ImpactZone, Option<ReactionPlan>, Option<f64>)> {
    if npc.is_null() {
        return None;
    }
    let fwd = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
    let pos = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
    let zone = classify_zone(point, [pos[0], pos[1], pos[2]], [fwd[1], -fwd[0]]);
    if is_knocked(npc) || in_transit(npc) || is_downed(npc) {
        return Some((zone, None, None));
    }
    let low = posture::is_low_posture(npc);
    if low {
        posture::hold_posture(key, 0.90);
    }
    let allow_stagger = !low
        && !piercing
        && with_store(|st| {
            st.last_stagger
                .get(&key)
                .is_none_or(|&t| (now - t) >= STAGGER_COOLDOWN)
        });
    let mut plan = plan_reaction(zone, speed, allow_stagger);
    if low {
        plan.hit_type = 1;
    }
    if plan.hit_type == 3 {
        with_store(|st| {
            st.last_stagger.insert(key, now);
        });
    }
    dispatch_reaction(npc, plan);
    let stop = if !piercing {
        let dur = stop_duration(speed);
        set_dilation(npc, STOP_RATE);
        with_store(|st| {
            st.stops.insert(key, HitStopEntry { npc: WeakHandle::from_handle(npc), ends: now + dur });
        });
        Some(dur)
    } else {
        None
    };
    Some((zone, Some(plan), stop))
}

fn queue_force_ragdoll(npc: &Handle) {
    let reason = CName::hashed(REASON).0;
    if let Some(evt) = rt::global_call("CreateForceRagdollEvent", &[A::Name(reason)]) {
        let h = Val::of(&evt).handle();
        if !h.is_null() {
            rt::call(npc, "QueueEvent", &[A::H(&h)]);
        }
    }
}

fn queue_ragdoll_impulse(npc: &Handle, at: [f32; 4], impulse: [f32; 4], radius: f32) {
    if let Some(evt) = rt::global_call(
        "CreateRagdollApplyImpulseEvent",
        &[A::P(at.as_ptr().cast()), A::P(impulse.as_ptr().cast()), A::N(f64::from(radius))],
    ) {
        let h = Val::of(&evt).handle();
        if !h.is_null() {
            rt::call(npc, "QueueEvent", &[A::H(&h)]);
        }
    }
}

/// Exact `impact.lua:222-248`: wake dead corpse ragdoll if needed and push locally along blade direction.
/// This blade just struck a living body.
pub fn struck_alive(key: u64, side: usize, now: f64) {
    with_store(|st| {
        st.on_living.insert((key, side));
        st.pushed.remove(&(key, side));
        st.last_inside.insert((key, side), now);
    });
}

/// The blade is still in the blow that struck this body alive: a blow that kills does not also cut the corpse. True
/// until the blade has left it for `SWING_REARM_GAP`.
pub fn spent(key: u64, side: usize, now: f64) -> bool {
    with_store(|st| {
        let id = (key, side);
        let still = st.on_living.contains(&id) && st.last_inside.get(&id).is_some_and(|&t| now - t < SWING_REARM_GAP);
        if !still {
            st.on_living.remove(&id);
        }
        still
    })
}

/// What a blow on a corpse still has to push with: the speed it has reached, and the one it was already pushed for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CorpseBlow {
    pub speed: f32,
    pub before: f32,
}
impl CorpseBlow {
    /// The first contact of the blow, not the same one speeding up.
    pub fn fresh(self) -> bool {
        self.before == 0.0
    }
    /// The push for this speed by `push`, less the one already given.
    pub fn impulse(self, push: impl Fn(f32) -> f32) -> f32 {
        push(self.speed) - if self.fresh() { 0.0 } else { push(self.before) }
    }
}

/// `init.lua:4277-4316`: a weapon's contact with a corpse this frame. `Some` when it is a new blow, or the same one
/// faster than it was pushed for: a swing often meets the body before it is at full speed. In all a contact pushes
/// once, for its fastest.
pub fn corpse_blow(key: u64, side: usize, now: f64, vel: [f32; 3], speed: f32) -> Option<CorpseBlow> {
    if speed < MIN_HIT_SPEED {
        note_overlap(key, side, now);
        return None;
    }
    let len = len3(vel);
    let dir = (len > 1e-4).then(|| [vel[0] / len, vel[1] / len, vel[2] / len]);
    let speed = speed.min(HARDEST_SWING);
    let fresh = accept(key, side, now, dir, speed);
    with_store(|st| {
        let id = (key, side);
        if fresh {
            st.pushed.insert(id, speed);
            return Some(CorpseBlow { speed, before: 0.0 });
        }
        let before = st.pushed.get_mut(&id).filter(|b| speed >= **b + CORPSE_BLOW_STEP || (speed == HARDEST_SWING && speed > **b))?;
        Some(CorpseBlow { speed, before: std::mem::replace(before, speed) })
    })
}

pub fn hit_corpse(npc: &Handle, point: [f32; 3], direction: [f32; 3], push: f32) -> bool {
    if npc.is_null() || !r::b(npc, "IsDead", &[]) {
        return false;
    }
    let norm = len3(direction);
    if norm < 1e-4 {
        return false;
    }
    let ux = direction[0] / norm;
    let uy = direction[1] / norm;
    let uz = direction[2] / norm + 0.08;
    let un = (ux * ux + uy * uy + uz * uz).sqrt().max(1e-6);
    let impulse = [ux / un * push, uy / un * push, uz / un * push, 0.0];
    let at = [point[0], point[1], point[2], 1.0];
    if !r::b(npc, "IsRagdolling", &[]) {
        queue_force_ragdoll(npc);
        with_store(|st| {
            st.pending_corpse.push(PendingCorpseImpulse {
                npc: WeakHandle::from_handle(npc),
                at,
                impulse,
            });
        });
    } else {
        queue_ragdoll_impulse(npc, at, impulse, CORPSE_IMPULSE_RADIUS);
    }
    true
}

/// The game puts a dead body to sleep where it lies: nothing moves it until it is a ragdoll again.
pub fn wake_dead(npc: &Handle) {
    if !npc.is_null() && !r::b(npc, "IsRagdolling", &[]) {
        queue_force_ragdoll(npc);
    }
}

/// Exact `impact.lua:251-263`: continuous gentle ragdoll shove from pushing a planted blade.
pub fn shove(npc: &Handle, at: [f32; 3], push: [f32; 3]) -> bool {
    if npc.is_null() {
        return false;
    }
    let n = len3(push);
    if n < 1e-4 {
        return false;
    }
    if !r::b(npc, "IsRagdolling", &[]) {
        queue_force_ragdoll(npc);
        return false;
    }
    let gain = (n * SHOVE_PER_METRE).clamp(SHOVE_MIN, SHOVE_MAX) / n;
    queue_ragdoll_impulse(
        npc,
        [at[0], at[1], at[2], 1.0],
        [push[0] * gain, push[1] * gain, push[2] * gain, 0.0],
        CORPSE_IMPULSE_RADIUS,
    );
    true
}

fn still_down(npc: &Handle) -> bool {
    !npc.is_null() && !r::b(npc, "IsDead", &[]) && is_downed(npc) && !is_mounted(npc) && r::b(npc, "IsAttached", &[])
}

/// Exact `impact.lua:273-289`: downed/unconscious living NPC impulse (`3..16 N`, `z <= 0`, radius `0.22 m`).
pub fn hit_downed(npc: &Handle, point: [f32; 3], direction: [f32; 3], speed: f32, now: f64) -> bool {
    if !still_down(npc) {
        return false;
    }
    let gain = (speed * 3.0).clamp(3.0, 16.0);
    let impulse = [direction[0] * gain, direction[1] * gain, direction[2].min(0.0) * gain, 0.0];
    let pos = [point[0], point[1], point[2], 1.0];
    if r::b(npc, "IsRagdolling", &[]) {
        queue_ragdoll_impulse(npc, pos, impulse, 0.22);
        return true;
    }
    if !rt::static_call("ScriptedPuppet", "CanRagdoll", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool()) {
        return false;
    }
    let id = crate::mechanics::melee::entity_id(npc);
    if id == 0 {
        return false;
    }
    let already = with_store(|st| st.pending_downed.contains_key(&id));
    if already {
        return false;
    }
    queue_force_ragdoll(npc);
    with_store(|st| {
        st.pending_downed.insert(
            id,
            PendingDownedImpulse {
                npc: WeakHandle::from_handle(npc),
                pos,
                impulse,
                since: now,
            },
        );
    });
    true
}

/// Advance deferred ragdoll impulses and expire per-NPC hit-stops (`impact.lua:291-319`).
pub fn tick(now: f64) {
    let (corpse_batch, downed_ready, expired_stops) = with_store(|st| {
        let cb = std::mem::take(&mut st.pending_corpse);
        let mut dr = Vec::new();
        st.pending_downed.retain(|&id, item| {
            let actor = item.npc.lock();
            if now < item.since || (now - item.since) > 0.25 || !still_down(&actor)
                || crate::mechanics::melee::entity_id(&actor) != id
            {
                return false;
            }
            if !r::b(&actor, "IsRagdolling", &[]) {
                return true;
            }
            dr.push((actor, item.pos, item.impulse));
            false
        });
        let mut es = Vec::new();
        st.stops.retain(|_, stop| {
            if now >= stop.ends {
                es.push(stop.npc.lock());
                false
            } else {
                true
            }
        });
        (cb, dr, es)
    });
    for (actor, pos, impulse) in downed_ready {
        queue_ragdoll_impulse(&actor, pos, impulse, 0.22);
    }
    for item in corpse_batch {
        let npc = item.npc.lock();
        if !npc.is_null() && r::b(&npc, "IsDead", &[]) {
            queue_ragdoll_impulse(&npc, item.at, item.impulse, CORPSE_IMPULSE_RADIUS);
        }
    }
    for npc in expired_stops {
        if !npc.is_null() {
            set_dilation(&npc, 1.0);
        }
    }
}

/// Clean up hit-stop and pending downed impulses when an NPC detaches (`impact.lua:321-328`).
pub fn forget(npc: &Handle) {
    if npc.is_null() {
        return;
    }
    let key = crate::mechanics::melee::entity_id(npc);
    if key == 0 {
        return;
    }
    let had_stop = with_store(|st| {
        st.pending_downed.remove(&key);
        st.stops.remove(&key).is_some()
    });
    if had_stop {
        set_dilation(npc, 1.0);
    }
}

pub fn reset_all() {
    let stops = with_store(|st| {
        let v: Vec<Handle> = st.stops.drain().map(|(_, s)| s.npc.lock()).collect();
        *st = ImpactStore::default();
        v
    });
    for npc in stops {
        if !npc.is_null() {
            set_dilation(&npc, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contacts live in one store, which `reset_all` empties: its tests run one at a time.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn zone_classification_covers_all_6_body_parts() {
        let feet = [0.0, 0.0, 0.0];
        let right = [1.0, 0.0];
        assert_eq!(classify_zone([0.0, 0.0, 1.55], feet, right), ImpactZone::Tete);
        assert_eq!(classify_zone([0.1, 0.0, 1.30], feet, right), ImpactZone::TorseDroit);
        assert_eq!(classify_zone([-0.1, 0.0, 1.30], feet, right), ImpactZone::TorseGauche);
        assert_eq!(classify_zone([0.1, 0.0, 0.95], feet, right), ImpactZone::Ventre);
        assert_eq!(classify_zone([0.1, 0.0, 0.45], feet, right), ImpactZone::JambeDroite);
        assert_eq!(classify_zone([-0.1, 0.0, 0.45], feet, right), ImpactZone::JambeGauche);
    }

    #[test]
    fn hit_stop_and_reaction_tiers_match_bp() {
        assert!((stop_duration(1.0) - 0.06).abs() < 1e-6);
        assert!((stop_duration(4.0) - 0.12).abs() < 1e-6);
        assert!((stop_duration(9.0) - 0.12).abs() < 1e-6);
        assert_eq!(plan_reaction(ImpactZone::Tete, 1.1, true).hit_type, 1);
        assert_eq!(plan_reaction(ImpactZone::Tete, 2.0, true).hit_type, 2);
        assert_eq!(plan_reaction(ImpactZone::Tete, 2.5, true).intensity, 1);
        assert_eq!(plan_reaction(ImpactZone::Tete, 4.5, true).hit_type, 3);
        assert_eq!(plan_reaction(ImpactZone::Tete, 4.5, false).hit_type, 2);
    }

    #[test]
    fn a_blade_kept_in_a_corpse_pushes_it_once_per_blow() {
        const BODY: u64 = 9_001;
        let _alone = alone();
        let push = [3.0, 0.0, 0.0];
        // One second of pushing at 90 Hz without ever leaving the body.
        let blows = (0..90).filter(|i| corpse_blow(BODY, 1, 10.0 + f64::from(*i) / 90.0, push, 3.0).is_some()).count();
        assert_eq!(blows, 1, "the impulse must not repeat on every frame of one contact");
        // Out of the body for longer than the re-arm gap: a new blow.
        assert!(corpse_blow(BODY, 1, 11.2, push, 3.0).is_some());
    }

    #[test]
    fn a_slow_blade_never_launches_a_corpse_and_keeps_the_contact_alive() {
        const BODY: u64 = 9_002;
        let _alone = alone();
        assert!(corpse_blow(BODY, 0, 20.0, [2.0, 0.0, 0.0], 2.0).is_some());
        for i in 1..60 {
            assert!(corpse_blow(BODY, 0, 20.0 + f64::from(i) / 90.0, [0.5, 0.0, 0.0], 0.5).is_none());
        }
        // Accelerating again without leaving the body is the same contact.
        assert!(corpse_blow(BODY, 0, 20.67, [2.0, 0.0, 0.0], 2.0).is_none());
    }

    #[test]
    fn a_blow_on_a_corpse_counts_up_to_the_hardest_swing() {
        let _alone = alone();
        assert_eq!(corpse_blow(9_003, 1, 30.0, [9.0, 0.0, 0.0], 9.0).map(|b| b.speed), Some(9.0));
        assert_eq!(corpse_blow(9_003, 0, 30.0, [19.0, 0.0, 0.0], 19.0).map(|b| b.speed), Some(10.0));
    }

    #[test]
    fn a_blow_that_speeds_up_inside_the_body_pushes_as_much_as_its_fastest() {
        const BODY: u64 = 9_006;
        let _alone = alone();
        // The blade enters the body early in its swing and is at full speed when it leaves.
        let speeds = [1.9, 2.4, 3.1, 3.9, 4.6, 5.8, 6.4, 5.0, 3.0];
        let blows: Vec<CorpseBlow> = speeds
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| corpse_blow(BODY, 1, 60.0 + i as f64 / 90.0, [v, 0.0, 0.0], v))
            .collect();
        assert_eq!(blows.iter().filter(|b| b.fresh()).count(), 1, "one blow is felt once");
        let push = |v: f32| v * v;
        let pushed: f32 = blows.iter().map(|b| b.impulse(push)).sum();
        let at_once = corpse_blow(BODY, 1, 61.0, [6.4, 0.0, 0.0], 6.4).expect("a new blow").impulse(push);
        assert!((pushed - at_once).abs() < 0.01, "pushed {pushed}, a blow at full speed {at_once}");
    }

    #[test]
    fn the_blow_that_kills_does_not_push_the_corpse_as_it_goes_on() {
        const BODY: u64 = 9_007;
        let _alone = alone();
        assert!(corpse_blow(BODY, 1, 70.0, [2.0, 0.0, 0.0], 2.0).is_some());
        assert!(accept(BODY, 1, 72.0, Some([1.0, 0.0, 0.0]), 2.0));
        struck_alive(BODY, 1, 72.0);
        assert_eq!(corpse_blow(BODY, 1, 72.02, [5.0, 0.0, 0.0], 5.0), None);
    }

    #[test]
    fn the_blow_that_kills_does_not_also_cut_the_corpse() {
        const BODY: u64 = 9_004;
        let _alone = alone();
        assert!(accept(BODY, 1, 40.0, Some([1.0, 0.0, 0.0]), 5.0));
        struck_alive(BODY, 1, 40.0);
        assert!(!spent(BODY, 0, 40.01), "the other hand is free");
        // Dead from the next frame on, the blade still going through.
        for i in 1..30 {
            let now = 40.0 + f64::from(i) / 90.0;
            assert!(spent(BODY, 1, now));
            note_overlap(BODY, 1, now);
        }
        // Out of the body: the next blow cuts.
        assert!(!spent(BODY, 1, 40.0 + 29.0 / 90.0 + 0.10));
    }

    #[test]
    fn the_next_blow_on_the_body_is_free_to_cut() {
        const BODY: u64 = 9_005;
        let _alone = alone();
        assert!(accept(BODY, 1, 50.0, Some([1.0, 0.0, 0.0]), 5.0));
        struck_alive(BODY, 1, 50.0);
        // The first touch of the next swing is counted before anyone asks whether the last one is spent.
        assert!(corpse_blow(BODY, 1, 50.4, [4.0, 0.0, 0.0], 4.0).is_some());
        assert!(!spent(BODY, 1, 50.4));
    }

    #[test]
    fn rearm_requires_exit_gap_or_true_reverse_slash() {
        let _alone = alone();
        reset_all();
        assert!(accept(42, 1, 1.00, Some([1.0, 0.0, 0.0]), 2.0));
        // Inside contact cooldown (0.25 s): rejected
        assert!(!accept(42, 1, 1.10, Some([-1.0, 0.0, 0.0]), 3.0));
        // Past contact cooldown (0.32 s) still overlapping (`now - lastInside < 0.09`), same direction: rejected
        note_overlap(42, 1, 1.30);
        assert!(!accept(42, 1, 1.32, Some([1.0, 0.0, 0.0]), 3.0));
        // Reverse direction at >= 1.85 m/s and >= 0.30 s since last contact: accepted!
        assert!(accept(42, 1, 1.35, Some([-1.0, 0.0, 0.0]), 2.0));
        // Clean exit gap (>= 0.09 s + >= 0.25 s cooldown): accepted!
        assert!(accept(42, 1, 1.65, Some([-1.0, 0.0, 0.0]), 1.5));
        reset_all();
    }
}
