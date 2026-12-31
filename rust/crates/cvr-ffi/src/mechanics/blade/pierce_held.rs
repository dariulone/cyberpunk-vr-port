//! Someone with a blade in them: slowed down and kept where they stand while it is in, killed when it leaves a wound
//! they could not survive (`PCOMantisImpaleLiving`, Blade Protocol 0.9.33).

use super::pierce_hold::Reel;
use crate::mechanics::blade_protocol::{combat_guards, posture};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;

fn name(s: &str) -> A<'static> {
    A::Name(CName::hashed(s).0)
}

pub fn slow(npc: &Handle, rate: f32, seconds: f64) {
    let how = [name("vr_blade_in_body"), A::N(f64::from(rate)), A::N(seconds), name("None"), name("None"), A::B(true), A::B(true)];
    rt::call(npc, "SetIndividualTimeDilation", &how);
}

pub fn unslow(npc: &Handle) {
    rt::call(npc, "UnsetIndividualTimeDilation", &[name("None")]);
}

/// Told to hold position until `let_go`. None: nobody tells this one what to do. A null order: a scripted walk keeps
/// its actor, there is nothing to take back.
pub fn keep(npc: &Handle) -> Option<Handle> {
    if ["IsDead", "IsRagdolling", "IsBoss", "IsMaxTac"].iter().any(|no| r::b(npc, no, &[])) {
        return None;
    }
    let ai = r::o(npc, "GetAIControllerComponent", &[]);
    if ai.is_null() {
        return None;
    }
    if !rt::obj(&ai, "GetEnqueuedOrExecutingCommand", &[name("AIMoveCommand"), A::B(true)]).is_null() {
        return Some(Handle::null());
    }
    let order = crate::mechanics::lobby_ink::new("AIHoldPositionCommand");
    if order.is_null() {
        return None;
    }
    r::hset(&order, "duration", -1.0);
    let sent = rt::call(&ai, "SendCommand", &[A::H(&order)]).is_some_and(|o| Val::of(&o).bool());
    Some(if sent { order } else { Handle::null() })
}

pub fn let_go(npc: &Handle, order: &Handle) {
    let ai = if order.is_null() { Handle::null() } else { r::o(npc, "GetAIControllerComponent", &[]) };
    if ai.is_null() {
        return;
    }
    let state = rt::field(order, "state").and_then(|v| v.num()).unwrap_or(-1.0);
    if state == r::ev("AICommandState", "Executing") {
        rt::call(&ai, "StopExecutingCommand", &[A::H(order), A::B(true)]);
    } else if state == r::ev("AICommandState", "Enqueued") {
        rt::call(&ai, "CancelCommand", &[A::H(order)]);
    }
}

/// The body goes limp now: the game may play a death standing up.
pub fn limp(npc: &Handle, even_if_limp: bool) {
    let can = rt::static_call("ScriptedPuppet", "CanRagdoll", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool());
    if !can || !even_if_limp && r::b(npc, "IsRagdolling", &[]) {
        return;
    }
    if let Some(made) = rt::global_call("CreateForceRagdollEvent", &[name("vr_blade_in_body")]) {
        let fall = Val::of(&made).handle();
        if !fall.is_null() {
            rt::call(npc, "QueueEvent", &[A::H(&fall)]);
        }
    }
}

/// The wound kills, whatever took the blade out.
pub fn finish(player: &Handle, npc: &Handle, quiet: bool) {
    if quiet {
        combat_guards::mark_knife_quiet_kill(npc);
    }
    combat_guards::keep_body(npc);
    unslow(npc);
    if !r::b(npc, "IsDead", &[]) {
        posture::skip_death_anim_if_low_posture(npc);
        rt::call(npc, "Kill", &[A::H(player), A::B(true), A::B(false)]);
    }
    limp(npc, false);
}

pub fn send_reeling(npc: &Handle, how: Reel, way: [f32; 3]) {
    let down = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Knockdown");
    let falls = how == Reel::Falls
        && rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(npc), A::Name(down)])
            .is_some_and(|o| Val::of(&o).bool());
    if !falls {
        posture::trigger_stumble(npc, way);
    }
}
