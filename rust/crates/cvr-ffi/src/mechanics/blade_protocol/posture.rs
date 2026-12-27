//! 1:1 Rust port of Blade Protocol VR 0.9.33 (`world_combat.reds:451-537, 1139-1141`,
//! `impact.lua`, `katana_penetration.lua`) R28.10 Low-Posture NPC Protection:
//! Keeps kneeling, crouching, wounded, crippled, defeated, knocked-down, unconscious,
//! and workspot NPCs in-place during melee strikes, blade penetration, and death
//! (`Twitch` in-place + `SetSkipDeathAnimation(true)` when ragdollable) instead of
//! snapping them upright into standing stagger/death animations.

use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::Call;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

static POSTURE_UNTIL: Mutex<Option<HashMap<u64, f64>>> = Mutex::new(None);

pub fn clear_all() {
    if let Ok(mut g) = POSTURE_UNTIL.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

pub fn clear_npc(npc_eid: u64) {
    if npc_eid == 0 {
        return;
    }
    if let Ok(mut g) = POSTURE_UNTIL.lock() {
        if let Some(m) = g.as_mut() {
            m.remove(&npc_eid);
        }
    }
}

/// 1:1 `NPCPuppet.PCOMantisHoldPosture(seconds)`.
pub fn hold_posture(npc_eid: u64, seconds: f64) {
    if npc_eid == 0 {
        return;
    }
    let now = crate::mechanics::melee::real_time();
    let mut g = POSTURE_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    if seconds <= 0.0 {
        map.remove(&npc_eid);
        return;
    }
    if map.len() > 64 {
        map.retain(|_, &mut until| until > now);
    }
    let target = now + seconds.clamp(0.0, 6.0);
    let entry = map.entry(npc_eid).or_insert(target);
    if target > *entry {
        *entry = target;
    }
}

/// 1:1 `NPCPuppet.PCOMantisPostureHeld()`.
pub fn is_posture_held(npc_eid: u64) -> bool {
    if npc_eid == 0 {
        return false;
    }
    let now = crate::mechanics::melee::real_time();
    let g = POSTURE_UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|m| m.get(&npc_eid)).is_some_and(|&until| until > now)
}

/// Pure geometric low-posture check (`katana_penetration.lua:1326-1339`).
#[inline]
pub fn is_low_posture_geometry(feet_z: f32, hips_z: Option<f32>, chest_z: Option<f32>, head_z: Option<f32>) -> bool {
    if hips_z.is_some_and(|hz| (hz - feet_z) < 0.80) {
        return true;
    }
    if head_z.is_some_and(|hz| (hz - feet_z) < 1.44) {
        return true;
    }
    if let (Some(cz), Some(hz)) = (chest_z, hips_z) {
        if (cz - hz) < 0.19 {
            return true;
        }
    }
    false
}

/// 1:1 `NPCPuppet.PCOMantisLowPosture()` + geometric backup (`katana_penetration.lua:1326-1339`).
pub fn is_low_posture(npc: &Handle) -> bool {
    if npc.is_null() || !r::is_a(npc, "NPCPuppet") || r::b(npc, "IsDead", &[]) || r::b(npc, "IsBoss", &[]) {
        return false;
    }
    // 1. WorkspotSystem.IsActorInWorkspot
    let ws = crate::mechanics::game_system("GetWorkspotSystem");
    if !ws.is_null() && rt::call(&ws, "IsActorInWorkspot", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool()) {
        return true;
    }
    // 2. AIActionHelper.IsCurrentlyCrouching
    if rt::static_call("AIActionHelper", "IsCurrentlyCrouching", &[A::H(npc)])
        .is_some_and(|o| Val::of(&o).bool())
    {
        return true;
    }
    // 3. PuppetState blackboard Stance == Crouch
    let bb = r::o(npc, "GetPuppetStateBlackboard", &[]);
    if !bb.is_null() {
        if let Ok(f) = crate::mechanics::boards::cached_field("PuppetState", "Stance") {
            let stance = rt::num(&bb, "GetInt", &[A::P(f)]).unwrap_or(-1.0);
            let crouch = r::ev("gamedataNPCStanceState", "Crouch");
            if crouch >= 0.0 && (stance - crouch).abs() < 0.5 {
                return true;
            }
        }
    }
    // 4. Low-posture status effects (`Wounded`, `Crippled`, `Defeated`, `Knockdown`, `Unconscious`)
    for ty_name in ["Wounded", "Crippled", "Defeated", "Knockdown", "Unconscious"] {
        let ty = r::ev("gamedataStatusEffectType", ty_name);
        if ty >= 0.0
            && rt::static_call(
                "StatusEffectSystem",
                "ObjectHasStatusEffectOfType",
                &[A::H(npc), A::N(ty)],
            )
            .is_some_and(|o| Val::of(&o).bool())
        {
            return true;
        }
    }
    // 5. Geometric backup from entity root vs `Slots` (`Hips`/`Chest`/`Head`)
    if let Ok(wp) = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]) {
        let slots = rt::obj(npc, "FindComponentByName", &[A::Name(CName::hashed("Slots").0)]);
        if !slots.is_null() {
            let slot_z = |name: &str| {
                crate::blade_natives::slot_frame(slots.instance, CName::hashed(name).0)
                    .map(|f| f.position()[2])
            };
            if is_low_posture_geometry(wp[2], slot_z("Hips"), slot_z("Chest"), slot_z("Head")) {
                return true;
            }
        }
    }
    false
}

/// 1:1 `world_combat.reds:571-576, 1139-1141`: prevent low-posture/held NPCs from standing up to play death anim.
pub fn skip_death_anim_if_low_posture(npc: &Handle) {
    if npc.is_null() || r::b(npc, "IsBoss", &[]) {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(npc);
    if !(is_posture_held(tid) || is_low_posture(npc)) {
        return;
    }
    if rt::static_call("ScriptedPuppet", "CanRagdoll", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool()) {
        rt::call(npc, "SetSkipDeathAnimation", &[A::B(true)]);
    }
}

/// 1:1 `@wrapMethod(HitReactionComponent) SendDataToAIBehavior(reactionPlayed: animHitReactionType)`
/// (`world_combat.reds:566-584`).
pub(super) fn on_send_data_to_ai_behavior(call: &mut Call) {
    if !super::CFG.enabled.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    let hrc = call.this();
    let npc = rt::field(&hrc, "m_ownerNPC")
        .map(|v| v.handle())
        .unwrap_or_else(Handle::null);
    if npc.is_null() || r::b(&npc, "IsBoss", &[]) {
        call.original();
        return;
    }
    let tid = crate::mechanics::melee::entity_id(&npc);
    let held = is_posture_held(tid);
    let pierced_low = !held
        && crate::mechanics::blade::pierce::is_npc_pierced(tid)
        && is_low_posture(&npc);
    if !held && !pierced_low {
        call.original();
        return;
    }
    let reaction = call.arg_enum(0).unwrap_or(-1);
    let death = r::ev("animHitReactionType", "Death");
    let ragdoll = r::ev("animHitReactionType", "Ragdoll");
    if death >= 0.0 && reaction == death as i64 {
        if rt::static_call("ScriptedPuppet", "CanRagdoll", &[A::H(&npc)]).is_some_and(|o| Val::of(&o).bool()) {
            rt::call(&npc, "SetSkipDeathAnimation", &[A::B(true)]);
        }
        call.original();
        return;
    }
    if ragdoll >= 0.0 && reaction == ragdoll as i64 {
        call.original();
        return;
    }
    // Keep NPC in-place with animation-graph twitch instead of snapping upright in AI behavior.
    rt::call(&hrc, "SendTwitchDataToAnimationGraph", &[]);
    call.skip();
}

/// 1:1 `@wrapMethod(HitReactionComponent) OnForcedHitReaction(forcedHitReaction: ref<ForcedHitReactionEvent>) -> Bool`
/// (`world_combat.reds:586-606`).
pub(super) fn on_forced_hit_reaction(call: &mut Call) {
    if !super::CFG.enabled.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    let hrc = call.this();
    let npc = rt::field(&hrc, "m_ownerNPC")
        .map(|v| v.handle())
        .unwrap_or_else(Handle::null);
    let evt = call.arg_handle(0);
    if npc.is_null() || evt.is_null() || r::b(&npc, "IsBoss", &[]) {
        call.original();
        return;
    }
    let tid = crate::mechanics::melee::entity_id(&npc);
    if !(is_posture_held(tid) || is_low_posture(&npc)) {
        call.original();
        return;
    }
    let hit_type = rt::field(&evt, "hitType").and_then(|v| v.num()).unwrap_or(-1.0);
    let death = r::ev("animHitReactionType", "Death");
    let ragdoll = r::ev("animHitReactionType", "Ragdoll");
    if (death >= 0.0 && (hit_type - death).abs() < 0.5)
        || (ragdoll >= 0.0 && (hit_type - ragdoll).abs() < 0.5)
    {
        call.original();
        return;
    }
    if let Some(anim) = rt::field(&hrc, "m_animHitReaction").map(|v| v.handle()) {
        if !anim.is_null() {
            let twitch = r::ev("animHitReactionType", "Twitch");
            if twitch >= 0.0 {
                r::hset(&anim, "hitType", twitch);
            }
            if let Some(bp) = rt::field(&evt, "hitBodyPart").and_then(|v| v.num()) {
                if bp > 0.5 {
                    r::hset(&anim, "hitBodyPart", bp);
                }
            }
            if let Some(hd) = rt::field(&evt, "hitDirection").and_then(|v| v.num()) {
                if hd > 0.5 {
                    r::hset(&anim, "hitDirection", hd);
                }
            }
        }
    }
    rt::call(&hrc, "SendTwitchDataToAnimationGraph", &[]);
    call.set_result_bool(true);
}

/// Queue a directional stagger hit reaction on a living NPC (`init.lua:7337` `bodyReact(npc, 3, 4, dir)`).
pub fn trigger_stumble(npc: &Handle, dir_world: [f32; 3]) -> bool {
    if npc.is_null() || r::b(npc, "IsDead", &[]) || r::b(npc, "IsBoss", &[]) {
        return false;
    }
    let evt = crate::mechanics::lobby_ink::new("ForcedHitReactionEvent");
    if evt.is_null() {
        return false;
    }
    r::hset(&evt, "hitType", 3.0);
    r::hset(&evt, "hitBodyPart", 4.0);
    let mut hit_dir = 1.0f64;
    if let (Ok(fwd), Ok(right)) = (
        crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldForward", &[]),
        crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldRight", &[]),
    ) {
        let df = dir_world[0] * fwd[0] + dir_world[1] * fwd[1];
        let dr = dir_world[0] * right[0] + dir_world[1] * right[1];
        hit_dir = if df.abs() >= dr.abs() {
            if df >= 0.0 { 1.0 } else { 3.0 }
        } else if dr >= 0.0 {
            2.0
        } else {
            4.0
        };
    }
    r::hset(&evt, "hitDirection", hit_dir);
    rt::call(npc, "QueueEvent", &[A::H(&evt)]);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_posture_geometry_detects_kneeling_crouching_and_seated() {
        // Standing adult: hips 0.95 m, chest 1.35 m, head 1.68 m
        assert!(!is_low_posture_geometry(0.0, Some(0.95), Some(1.35), Some(1.68)));
        // Kneeling: hips at 0.55 m (< 0.80)
        assert!(is_low_posture_geometry(0.0, Some(0.55), Some(0.95), Some(1.25)));
        // Crouching: head at 1.35 m (< 1.44)
        assert!(is_low_posture_geometry(0.0, Some(0.82), Some(1.10), Some(1.35)));
        // Slumped/hunched: chest - hips < 0.19
        assert!(is_low_posture_geometry(0.0, Some(0.85), Some(1.00), Some(1.50)));
    }
}
