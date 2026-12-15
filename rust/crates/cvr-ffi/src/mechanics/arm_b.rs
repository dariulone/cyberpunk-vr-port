//! mods/cet/CyberpunkVRPort_ArmCyberwareB and mods/redscript/CyberpunkVRPort_ArmCyberwareB (main's 0.2.4): B draws the
//! installed arm cyberware from empty hands and holsters it on the next press. Mantis blades, the monowire and the
//! gorilla arms are the active meleeware; the projectile launcher is the left hand's cyberware (asked with the
//! launcher's own restrictions, VRArmBLauncherAllowed; its selection's flag, vrArmBLauncherPending, tells the launcher
//! selection the request was a weapon's). Not with a weapon in hand (but fists), not in a vehicle (shared [31]) or
//! with a device screen up ([164]); a press every 0.75 s at most.
//!
//! THE INPUT GUARD (VRArmBInputGuard, a scripted class Rust defines): while an arm cyberware B can draw is installed,
//! the game's Dodge and ToggleCrouch are consumed when the VR port reports a physical B (shared [157]) -- the port's
//! own stick dash is a synthesised B and does not raise it -- and kept consumed until their release.
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_classes::{ClassDef, Method, CB};
use crate::script_hooks::{Call, Sig};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;
use std::time::Instant;

fn shared(i: i32) -> f32 {
    super::belt::shared(i)
}
fn n(s: &str) -> A<'static> {
    A::Name(CName::hashed(s).0)
}
fn ev(e: &str, m: &str) -> f64 {
    rt::enum_value(e, m)
}

// ---------------------------------------------------------------- the input guard
/// The guard's capture of Dodge and ToggleCrouch (its instance's fields: one player, one guard).
static CAPTURED: Mutex<[bool; 2]> = Mutex::new([false; 2]);
fn on_action(call: &mut Call) {
    // ListenerAction and ListenerActionConsumer are native STRUCTS, passed in place: read as handles they had a
    // reference count taken at a word of the struct (a crash the first time an arm cyberware owner dodged)
    let (action, consumer) = (rt::listener_arg(call, 0), rt::listener_arg(call, 1));
    let name = rt::listener_name(action);
    let which = if name == CName::hashed("Dodge").0 {
        0
    } else if name == CName::hashed("ToggleCrouch").0 {
        1
    } else {
        call.set_result_bool(false);
        return;
    };
    let raw_down = shared(157) > 0.5;
    let mut captured = CAPTURED.lock().unwrap_or_else(|p| p.into_inner());
    if raw_down {
        captured[which] = true;
    }
    if captured[which] {
        rt::listener_static(true, "Consume", consumer);
        if rt::listener_static(false, "IsButtonJustReleased", action).is_some_and(|o| Val::of(&o).bool()) {
            captured[which] = false;
        }
        call.set_result_bool(true);
        return;
    }
    call.set_result_bool(false);
}
const ACTION: Sig = Sig::Of(&[("action", "gameinputScriptListenerAction"), ("consumer", "gameinputScriptListenerActionConsumer")], "Bool");
pub(crate) const CLASSES: [ClassDef; 1] = [ClassDef {
    name: "VRArmBInputGuard",
    parent: "IScriptable",
    methods: &[Method { name: "OnAction", sig: ACTION, flags: CB, hook: on_action }],
}];

// ---------------------------------------------------------------- the mod
struct State {
    pull: cvr_rig::monowire::draw::Gesture,
    previous_down: bool,
    cooldown: f64,
    launcher_pending: f64,
    /// The guard listening to the player's input, and the player it listens to.
    guard: Option<(Handle, Handle)>,
    /// Whether B can draw an arm cyberware, as last read from the equipment, and when.
    cache: Option<Cache>,
}
struct Cache {
    monowire: bool,
    eligible: bool,
    at: Instant,
}
/// How long the equipment's answer is trusted while B is not pressed; the player's detach drops it at once.
const CACHE_SECS: f64 = 0.75;
// SAFETY: the game thread's alone (the mechanics' frame and the player's detach hook).
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// PlayerPuppet.VRArmBSetInputGuard: the guard made and attached (registered for Dodge and ToggleCrouch), or detached.
fn set_input_guard(s: &mut State, pl: &Handle, enabled: bool) {
    let attached_here = s.guard.as_ref().is_some_and(|(_, p)| p.instance == pl.instance);
    if enabled && !attached_here {
        detach(s);
        let guard = super::lobby_ink::new("VRArmBInputGuard");
        if guard.is_null() || pl.is_null() {
            return;
        }
        rt::call(pl, "RegisterInputListener", &[A::H(&guard), n("Dodge")]);
        rt::call(pl, "RegisterInputListener", &[A::H(&guard), n("ToggleCrouch")]);
        s.guard = Some((guard, pl.clone()));
    } else if !enabled {
        detach(s);
    }
}
fn cancel_pull(s: &mut State) {
    s.pull = Default::default();
    cvr_rig::monowire::draw::cancel();
}
fn detach(s: &mut State) {
    cancel_pull(s);
    unregister(s.guard.take());
}
fn unregister(guard: Option<(Handle, Handle)>) {
    if let Some((guard, pl)) = guard {
        if !pl.is_null() {
            rt::call(&pl, "UnregisterInputListener", &[A::H(&guard)]);
        }
    }
    *CAPTURED.lock().unwrap_or_else(|p| p.into_inner()) = [false; 2];
}
/// PlayerPuppet.OnDetach (game_hooks.rs): the guard goes with the player, unregistered and dropped once the lock is
/// released.
pub(in crate::mechanics) fn player_detach() {
    let guard = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        g.as_mut().and_then(|s| {
            cancel_pull(s);
            s.cache = None;
            s.guard.take()
        })
    };
    unregister(guard);
}
/// Session/BeforeEnd / LoadSavedGame (mechanics::detach_session_handles): drop the strong player/guard handles
/// without making script calls during teardown.
pub(in crate::mechanics) fn detach_handles() {
    let _guard = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        g.as_mut().and_then(|s| {
            cancel_pull(s);
            s.cache = None;
            s.guard.take()
        })
    };
    *CAPTURED.lock().unwrap_or_else(|p| p.into_inner()) = [false; 2];
}
/// PlayerPuppet.VRArmBLauncherAllowed: no status effect forbidding weapons, arms or combat, the RB hotkey free.
pub(in crate::mechanics) fn launcher_allowed(pl: &Handle) -> bool {
    for tag in ["NoWeapons", "NoArmsCW", "NoCombat", "Melee", "Fists", "OneHandedFirearms", "DriverCombatFirearms", "DriverCombatBikeWeapons"] {
        if rt::static_call("StatusEffectSystem", "ObjectHasStatusEffectWithTag", &[A::H(pl), n(tag)]).is_some_and(|o| Val::of(&o).bool()) {
            return false;
        }
    }
    !super::menu_rt::static_gi("PlayerGameplayRestrictions", "IsHotkeyRestricted", &[A::N(ev("EHotkey", "RB"))]).is_some_and(|o| Val::of(&o).bool())
}
fn item_of(o: &crate::script_call::Owned) -> [u64; 2] {
    // SAFETY: an ItemID result.
    unsafe { *(o.as_ptr() as *const [u64; 2]) }
}
fn is_type(item: &[u64; 2], ty: &str) -> bool {
    rt::static_call("WeaponObject", "IsOfType", &[A::P(item.as_ptr().cast()), A::N(ev("gamedataItemType", ty))]).is_some_and(|o| Val::of(&o).bool())
}
fn same(a: &[u64; 2], b: &[u64; 2]) -> bool {
    a[0] == b[0] && a[1] == b[1]
}

fn wrist_span() -> Option<f32> {
    let hand = |i| super::belt::native::<[f32; 4]>("VRHandRawModel", &[crate::script_call::Value::Int32(i)])
        .filter(|p| p[3] > 0.5 && p.iter().all(|v| v.is_finite()));
    let (a,b) = (hand(0)?,hand(1)?);
    Some(super::blade::dist(&a,&b))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Occupant {
    Free,
    Dropped,
    Busy,
}

// The active item and one attachment slot can both be the same dropped
// object. Never infer that a different item is free just because one is loose.
fn pull_source(slots: [Occupant; 3], occupied: bool, loose: Option<u64>) -> Result<Option<u64>, &'static str> {
    if occupied {
        return Err("hands_busy");
    }
    if slots.contains(&Occupant::Busy) {
        return Err("item_held");
    }
    if slots.contains(&Occupant::Dropped) {
        return loose.map(Some).ok_or("drop_changed");
    }
    Ok(None)
}

fn check_hands(pl: &Handle) -> Result<Option<u64>, &'static str> {
    use crate::script_call::Value;
    let ts = super::game_system("GetTransactionSystem");
    if ts.is_null() {
        return Err("no_inventory");
    }
    let classify = |obj: &Handle| {
        if obj.is_null() {
            Occupant::Free
        } else if super::gun_flight::active_is_loose(obj) {
            Occupant::Dropped
        } else if rt::call(obj, "GetItemID", &[]).is_some_and(|o| super::weapon_combat::is_of_type(&item_of(&o), "Wea_Fists")) {
            Occupant::Free
        } else {
            Occupant::Busy
        }
    };
    let slot = |name| {
        let args = [Value::Handle(pl), Value::U64(red4ext_abi::tweakdbid::from_name(name))];
        // SAFETY: the live transaction system and player are held throughout the call.
        let item = unsafe { crate::script_call::call_handle(ts.instance, "GetItemInSlot", &args) };
        item.as_ref().map(&classify).ok_or("unknown_slot")
    };
    let active = super::frame_active_weapon(pl).map_err(|_| "unknown_active")?;
    let occupied = super::gun_flight::held_by().is_some()
        || super::hand_collision::holding(0) || super::hand_collision::holding(1);
    pull_source(
        [classify(&active), slot("AttachmentSlots.WeaponLeft")?, slot("AttachmentSlots.WeaponRight")?],
        occupied,
        super::gun_flight::loose_item_key(),
    )
}

fn try_pull(s: &mut State, pl: &Handle, now: u64, span: f32) {
    use cvr_rig::monowire::{draw, REQUESTED};
    super::weapon_combat::poll_wire_settings();
    let Ok(cfg) = REQUESTED.try_lock().map(|settings| *settings) else {return};
    if !draw::enabled(cfg) {return;}
    let source = check_hands(pl).and_then(|drop| {
        super::menu_wheel::allow_wire_draw(pl).then_some(drop).ok_or("game_blocked")
    });
    let drop = match source {
        Ok(key) => key,
        Err(reason) => {
            if cfg.record {
                cvr_host::log!("[WireDraw] gesture ignored reason={reason}\n");
            }
            return;
        }
    };
    draw::request(now, span, drop.is_some());
    if !super::holster::equip_after_drop(pl, "RequestActiveMeleeware", drop) {
        draw::cancel();
        if cfg.record {
            cvr_host::log!("[WireDraw] gesture ignored reason=handoff_unavailable\n");
        }
        return;
    }
    s.cooldown = 0.75;
    if cfg.record {
        let source = if drop.is_some() { "drop" } else { "empty" };
        cvr_host::log!("[WireDraw] installed Monowire requested source={source} pinch_mm={:.0}\n", span * 1000.);
    }
}

fn update(s: &mut State, dt: f64) {
    s.cooldown = (s.cooldown - dt).max(0.0);
    let down = shared(157) > 0.5;
    // Sample the triggers at frame rate even on equipment cache hits. Only
    // a completed pull bypasses the cache to revalidate the installed item.
    let pinch = if s.cache.as_ref().is_some_and(|c| c.monowire)
        && s.cooldown <= 0.0 && !down && shared(31) == 0.0 && shared(164) == 0.0
    {
        // SAFETY: the controller and poses use the same monotonic VR clock.
        let now = unsafe { cvr_rig::vrik::gestures::now_ms() };
        s.pull.sample(now, wrist_span).map(|span| (now, span))
    } else {
        s.pull = Default::default();
        None
    };
    if pinch.is_none() && s.launcher_pending == 0.0 && !(down && !s.previous_down) {
        if let Some(c) = s.cache.as_ref().filter(|c| c.at.elapsed().as_secs_f64() < CACHE_SECS) {
            s.previous_down = !c.eligible || shared(31) != 0.0 || shared(164) != 0.0 || down;
            return;
        }
    }
    s.cache = None;
    let pl = super::belt::player();
    if pl.is_null() {
        cancel_pull(s);
        s.previous_down = true;
        return;
    }
    if s.launcher_pending > 0.0 {
        s.launcher_pending = (s.launcher_pending - dt).max(0.0);
        if s.launcher_pending == 0.0 {
            super::launcher_ready::set_flag(&pl, "vrArmBLauncherPending", false);
        }
    }
    let equipment = rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[n("EquipmentSystem")]);
    let data = rt::obj(&equipment, "GetPlayerData", &[A::H(&pl)]);
    let guard_off = |s: &mut State| {
        set_input_guard(s, &pl, false);
        s.previous_down = true;
        s.cache = Some(Cache { monowire: false, eligible: false, at: Instant::now() });
    };
    if data.is_null() {
        guard_off(s);
        return;
    }
    let item = rt::call(&data, "GetActiveItem", &[A::N(ev("gamedataEquipmentArea", "ArmsCW"))]).map_or([0; 2], |o| item_of(&o));
    if item[0] == 0 {
        guard_off(s);
        return;
    }
    let launcher = is_type(&item, "Cyb_Launcher");
    let monowire = super::weapon_combat::is_of_type(&item, "Cyb_NanoWires");
    let melee = monowire || is_type(&item, "Cyb_MantisBlades") || is_type(&item, "Cyb_StrongArms");
    if !launcher && !melee {
        guard_off(s);
        return;
    }
    set_input_guard(s, &pl, true);
    s.cache = Some(Cache { monowire, eligible: true, at: Instant::now() });
    if shared(31) != 0.0 || shared(164) != 0.0 {
        s.previous_down = true;
        return;
    }
    let pressed = down && !s.previous_down;
    s.previous_down = down;
    if let Some((now, span)) = pinch.filter(|_| monowire) {
        try_pull(s, &pl, now, span);
    }
    if !pressed || s.cooldown > 0.0 {
        return;
    }
    // ScriptedPuppet.GetActiveWeapon(puppet) is a static of the puppet class, not a method of the player
    let active = rt::static_obj("ScriptedPuppet", "GetActiveWeapon", &[A::H(&pl)]);
    if !active.is_null() {
        let active_id = rt::call(&active, "GetItemID", &[]).map_or([0; 2], |o| item_of(&o));
        if melee && same(&active_id, &item) {
            super::holster::holster_melee(&pl);
            s.cooldown = 0.75;
            return;
        }
        if !is_type(&active_id, "Wea_Fists") && !(launcher && same(&active_id, &item)) {
            return;
        }
    }
    let action = if launcher {
        let ts = super::game_system("GetTransactionSystem");
        let left = rt::obj(&ts, "GetItemInSlot", &[A::H(&pl), A::Name(red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponLeft"))]);
        let left_id = rt::call(&left, "GetItemID", &[]).map_or([0; 2], |o| item_of(&o));
        if !left.is_null() && same(&left_id, &item) {
            super::launcher_ready::set_flag(&pl, "vrLauncherKeepOpen", false);
            super::launcher_ready::set_flag(&pl, "vrLauncherSelectedAsWeapon", false);
            super::launcher_ready::set_flag(&pl, "vrLauncherFromWeaponCycle", true);
            "UnequipLeftHandCyberware"
        } else {
            if !launcher_allowed(&pl) {
                return;
            }
            super::launcher_ready::set_flag(&pl, "vrArmBLauncherPending", true);
            s.launcher_pending = 1.0;
            "RequestLeftHandCyberware"
        }
    } else {
        "RequestActiveMeleeware"
    };
    s.cooldown = 0.75;
    super::holster::equip_request(&pl, action);
}

pub(super) fn tick(dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(|| State { pull: Default::default(), previous_down: true, cooldown: 0.0, launcher_pending: 0.0, guard: None, cache: None });
    update(s, f64::from(dt));
}
pub(super) fn shutdown() {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(s) = g.as_mut() {
        detach(s);
    }
}

#[cfg(test)]
mod wire_tests {
    use super::{pull_source, Occupant::*};

    #[test]
    fn only_a_released_item_can_still_occupy_the_slots() {
        assert_eq!(pull_source([Free; 3], false, None), Ok(None));
        assert_eq!(pull_source([Free; 3], false, Some(11)), Ok(None));
        for slots in [[Dropped, Free, Dropped], [Dropped, Dropped, Free], [Free, Free, Dropped]] {
            assert_eq!(pull_source(slots, false, Some(11)), Ok(Some(11)));
            assert!(pull_source(slots, true, Some(11)).is_err());
            assert!(pull_source(slots, false, None).is_err());
        }
        for i in 0..3 {
            let mut slots = [Dropped; 3];
            slots[i] = Busy;
            assert!(pull_source(slots, false, Some(11)).is_err());
        }
        assert!(pull_source([Free; 3], true, None).is_err());
    }
}
