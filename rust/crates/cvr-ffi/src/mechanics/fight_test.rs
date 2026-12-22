//! FIGHT TEST (tests only, CVR_FIGHT_TEST=1): a live freeze repro with no CET in the process. Once the loaded world
//! runs: god mode (Invulnerable and Immortal) put on the player and READ BACK; only when both hold, an item dropped
//! before the player's feet (a pick-up interaction) and the police called with heat 3 (the prevention system's console
//! instruction) for CVR_FIGHT_TEST_SECONDS (default 90), then the heat taken off. Every step is logged with the QPC
//! clock in seconds, to line the game's events up with SteamVR's frame timings.
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_call::Value;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;

fn n(s: &str) -> A<'static> {
    A::Name(CName::hashed(s).0)
}
fn qpc_s() -> f64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryPerformanceCounter(count: *mut i64) -> i32;
        fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
    }
    let (mut c, mut f) = (0i64, 1i64);
    // SAFETY: two out integers.
    unsafe {
        QueryPerformanceCounter(&mut c);
        QueryPerformanceFrequency(&mut f);
    }
    c as f64 / f as f64
}
fn god_modes(pl: &Handle) -> (bool, bool) {
    let god = super::game_system("GetGodModeSystem");
    let id = [super::melee::entity_id(pl), 0u64];
    let has = |m: &str| {
        !god.is_null() && rt::call(&god, "HasGodMode", &[A::P(id.as_ptr().cast()), A::N(rt::enum_value("gameGodModeType", m))]).is_some_and(|o| Val::of(&o).bool())
    };
    (has("Invulnerable"), has("Immortal"))
}
fn god_sources(god: &Handle, id: &[u64; 2], mode: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let v = rt::enum_value("gameGodModeType", mode);
    if let Some(arr) = rt::call(god, "GetGodModeSources", &[A::P(id.as_ptr().cast()), A::N(v)]) {
        for item in super::menu_rt::items(&Val::of(&arr)) {
            // SAFETY: array:CName elements are 8-byte CName hashes.
            out.push(unsafe { *(item.ptr as *const u64) });
        }
    }
    out
}

fn remove_god_source(god: &Handle, id: &[u64; 2], src_hash: u64) -> usize {
    let mut removed = 0usize;
    for m in ["Invulnerable", "Immortal"] {
        let v = rt::enum_value("gameGodModeType", m);
        for _ in 0..16 {
            let before = god_sources(god, id, m).iter().filter(|&&h| h == src_hash).count();
            if before == 0 {
                break;
            }
            // Note: `RemoveGodMode` returns `false` for `CName::NONE` (0) even when it removes an entry,
            // so verify removal directly from `GetGodModeSources` instead of breaking on the bool return.
            let _ = rt::call(god, "RemoveGodMode", &[A::P(id.as_ptr().cast()), A::N(v), A::Name(src_hash)]);
            let after = god_sources(god, id, m).iter().filter(|&&h| h == src_hash).count();
            if after < before {
                removed += before - after;
            } else {
                break;
            }
        }
    }
    removed
}

pub(super) fn add_god_mode(pl: &Handle) -> String {
    let god = super::game_system("GetGodModeSystem");
    if god.is_null() || pl.is_null() {
        return "no god mode system".into();
    }
    let id = [super::melee::entity_id(pl), 0u64];
    let tag = CName::add(c"cvr_fight_test").0;
    let mut said = Vec::new();
    for m in ["Invulnerable", "Immortal"] {
        if god_sources(&god, &id, m).contains(&tag) {
            said.push(format!("{m} already on"));
            continue;
        }
        let v = rt::enum_value("gameGodModeType", m);
        let ok = rt::call(&god, "AddGodMode", &[A::P(id.as_ptr().cast()), A::N(v), A::Name(tag)])
            .is_some_and(|o| Val::of(&o).bool());
        said.push(format!("{m}={v} added {ok}"));
    }
    said.join(", ")
}

pub(super) fn toggle_god_mode(pl: &Handle, arg: &str) -> String {
    let god = super::game_system("GetGodModeSystem");
    if god.is_null() || pl.is_null() {
        return "no god mode system".into();
    }
    let id = [super::melee::entity_id(pl), 0u64];
    let tag = CName::add(c"cvr_fight_test").0;
    let inv_srcs = god_sources(&god, &id, "Invulnerable");
    let imm_srcs = god_sources(&god, &id, "Immortal");
    let has_ours = inv_srcs.iter().chain(imm_srcs.iter()).any(|&h| h == tag || h == 0);
    let turn_on = match arg.trim() {
        "on" | "1" | "true" => true,
        "off" | "0" | "false" => false,
        _ => !has_ours,
    };
    if turn_on {
        format!("ON ({})", add_god_mode(pl))
    } else {
        let n_tag = remove_god_source(&god, &id, tag);
        let n_none = remove_god_source(&god, &id, 0);
        format!("OFF (removed tag={n_tag}, leaked_none={n_none})")
    }
}

thread_local! {
    static SANITIZED_PLAYER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(in crate::mechanics) fn detach() {
    SANITIZED_PLAYER.with(|c| c.set(0));
}

/// Purge leaked `GodModeSystem` entries on the player once per loaded save:
/// - `CName(0)` (`None`): never created by vanilla CP2077; occurs when an unregistered `CName::hashed(...)`
///   (`cvr_fight_test`, `VRSettings`, `VRMap`, `VRModSettings`) was serialized into `sav.dat` as `""` -> `None`.
///   While Second Heart is ready its `Immortal` override masks those leaked `Invulnerable` entries, so V appears
///   normal until Second Heart triggers and calls `DisableOverride("SecondHeart")`, suddenly leaving V permanently
///   invulnerable.
/// - Stale `cvr_fight_test` / VR menu tags left over when neither `CVR_FIGHT_TEST` nor any VR menu is open.
fn sanitize_leaked_player_god_mode(fight_test_on: bool) {
    let pl = super::belt::player();
    if pl.is_null() || super::is_lobby_active() || super::menu_main::is_open() {
        return;
    }
    let pre_game = super::requests_handler()
        .ok()
        .filter(|r| !r.is_null())
        .is_some_and(|r| super::belt::m::<bool>(&r, "IsPreGame", &[]).unwrap_or(false));
    if pre_game {
        return;
    }
    let ptr = pl.instance as usize;
    if SANITIZED_PLAYER.with(|c| c.get()) == ptr {
        return;
    }
    SANITIZED_PLAYER.with(|c| c.set(ptr));

    let god = super::game_system("GetGodModeSystem");
    if god.is_null() {
        return;
    }
    let id = [super::melee::entity_id(&pl), 0u64];
    if id[0] == 0 {
        return;
    }
    let inv_srcs = god_sources(&god, &id, "Invulnerable");
    let imm_srcs = god_sources(&god, &id, "Immortal");
    let stale_tags = [
        CName::hashed("VRSettings").0,
        CName::hashed("VRMap").0,
        CName::hashed("VRModSettings").0,
        CName::hashed("cvr_fight_test").0,
    ];
    let mut to_purge: Vec<u64> = Vec::new();
    for &h in inv_srcs.iter().chain(imm_srcs.iter()) {
        let is_leaked_none = h == 0;
        let is_stale_ours = stale_tags.contains(&h) && !(fight_test_on && h == stale_tags[3]);
        if (is_leaked_none || is_stale_ours) && !to_purge.contains(&h) {
            to_purge.push(h);
        }
    }
    if to_purge.is_empty() {
        return;
    }
    let mut total_removed = 0usize;
    for h in &to_purge {
        total_removed += remove_god_source(&god, &id, *h);
    }
    let inv_after = god_sources(&god, &id, "Invulnerable").len();
    let imm_after = god_sources(&god, &id, "Immortal").len();
    cvr_host::log!(
        "[vitals] purged {total_removed} leaked player GodMode entry(s) on load (tags={:x?}, remaining inv_sources={inv_after}, imm_sources={imm_after})\n",
        to_purge
    );
}
fn prevention() -> Handle {
    let c = super::game_system("GetScriptableSystemsContainer");
    rt::obj(&c, "Get", &[n("PreventionSystem")])
}
pub(super) fn heat(stage: &str) -> bool {
    let ps = prevention();
    let req = super::lobby_ink::new("PreventionConsoleInstructionRequest");
    if ps.is_null() || req.is_null() {
        return false;
    }
    let active = stage != "Heat_0";
    super::menu_rt::hset(&req, "instruction", super::menu_rt::ev("EPreventionSystemInstruction", if active { "Active" } else { "Safe" }));
    super::menu_rt::hset(&req, "heatStage", super::menu_rt::ev("EPreventionHeatStage", stage));
    rt::call(&ps, "QueueRequest", &[A::H(&req)]);
    true
}
fn heat_now() -> f64 {
    let ps = prevention();
    if ps.is_null() {
        return -1.0;
    }
    rt::num(&ps, "GetHeatStageAsInt", &[]).unwrap_or(-1.0)
}
fn drop_item(pl: &Handle) -> bool {
    let ts = super::belt::transactions();
    let Some(rid) = super::belt::st::<[u64; 2]>("ItemID", "FromTDBID", &[super::belt::tdb("Items.Preset_Lexington_Default")]) else { return false };
    let given = super::belt::m::<bool>(&ts, "GiveItem", &[Value::Handle(pl), Value::Ptr(rid.as_ptr().cast()), Value::Int32(1)]).unwrap_or(false);
    rt::static_call("ItemActionsHelper", "DropItem", &[A::H(pl), A::P(rid.as_ptr().cast())]);
    given
}

pub(super) fn tick(dt: f64) {
    thread_local! {
        static T: std::cell::Cell<(f64, u32, usize)> = const { std::cell::Cell::new((0.0, 0, 0)) };
    }
    // the switch read once, at the first tick (it is inherited at launch: set it before the game starts); this runs
    // every frame, and each read took the environment's lock and scanned its block for nothing
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let fight_on = *ON.get_or_init(|| std::env::var_os("CVR_FIGHT_TEST").is_some());
    sanitize_leaked_player_god_mode(fight_on);
    if !fight_on {
        return;
    }
    let pl = super::belt::player();
    let (t, step, first) = T.with(|c| c.get());
    if pl.is_null() || step >= 9 {
        return;
    }
    let p = pl.instance as usize;
    let first = if first == 0 { p } else { first };
    if p == first || super::belt::native::<bool>("VRLobbyActive", &[]) == Some(true) {
        T.with(|c| c.set((t, step, first)));
        return;
    }
    let fight: f64 = std::env::var("CVR_FIGHT_TEST_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(90.0);
    // the police come this long after the car (CVR_FIGHT_TEST_CALM seconds, default 10); the fight's steps count from them
    let heat_at = 25.0 + std::env::var("CVR_FIGHT_TEST_CALM").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(10.0);
    let t = t + dt;
    let mut next = step;
    let q = qpc_s();
    match step {
        0 if t > 15.0 => {
            let (inv, imm) = god_modes(&pl);
            let said = add_god_mode(&pl);
            cvr_host::log!("[fight-test] t={q:.3} world runs; before: invulnerable {inv}, immortal {imm}; god mode asked for: {said} (from Rust)\n");
            next = 1;
        }
        1 if t > 17.0 => {
            let (inv, imm) = god_modes(&pl);
            cvr_host::log!("[fight-test] t={q:.3} god mode read back: invulnerable {inv}, immortal {imm} (from Rust)\n");
            // Immortal is what keeps V alive (health stops at its floor); the game's own Invulnerable sources come and go
            next = if imm { 2 } else { 9 };
            if next == 9 {
                cvr_host::log!("[fight-test] god mode NOT on: no police called (from Rust)\n");
            }
        }
        2 if t > 25.0 => {
            let given = drop_item(&pl);
            // the player's car summoned: parked beside V, it brings the "get in" interaction (seen crouched)
            let vs = super::game_system("GetVehicleSystem");
            // the VR menu's own call: the player's first car that may be summoned, as its CALL VEHICLE button does
            let _ = &vs;
            let cars = super::menu_data::vehicles();
            let pick = cars.iter().find(|v| v.kind == "car" && v.repair <= 0.0).or_else(|| cars.first());
            let (active, said) = pick.map_or((false, "no vehicle"), super::menu_data::summon);
            cvr_host::log!("[fight-test] {} vehicles; summon: {said} ({}) (from Rust)\n", cars.len(), pick.map_or("-", |v| v.name.as_str()));
            // summoning is barred in some places (the H10 entrance): a car put down 2.5 m before V, side on, instead
            let any = !active && {
                let at = |name: &str| {
                    rt::call(&pl, name, &[]).map(|o| {
                        let v = Val::of(&o);
                        let c = |k: &str| v.f(k).and_then(|x| x.num()).unwrap_or(0.0);
                        [c("X"), c("Y"), c("Z")]
                    })
                };
                // along the view (the headset's, which a harness cannot turn on SteamVR), else the body's forward;
                // CVR_FIGHT_TEST_CAR_DISTANCE metres away (default 2.5)
                let cam = super::game_system("GetCameraSystem");
                let view = (!cam.is_null())
                    .then(|| rt::call(&cam, "GetActiveCameraForward", &[]))
                    .flatten()
                    .map(|o| {
                        let v = Val::of(&o);
                        let c = |k: &str| v.f(k).and_then(|x| x.num()).unwrap_or(0.0);
                        [c("X"), c("Y"), c("Z")]
                    })
                    .filter(|f| f[0].hypot(f[1]) > 0.2);
                let dist: f64 = std::env::var("CVR_FIGHT_TEST_CAR_DISTANCE").ok().and_then(|v| v.parse().ok()).unwrap_or(2.5);
                match (at("GetWorldPosition"), view.or_else(|| at("GetWorldForward"))) {
                    (Some(p), Some(f)) => {
                        let len = (f[0] * f[0] + f[1] * f[1]).sqrt().max(1e-6);
                        let (fx, fy) = (f[0] / len, f[1] / len);
                        let pos = [p[0] + fx * dist, p[1] + fy * dist, p[2]];
                        // the car's forward along V's right: its side (a door) faces V
                        let yaw = fy.atan2(fx) - std::f64::consts::FRAC_PI_2 - std::f64::consts::FRAC_PI_2;
                        let q = [0.0, 0.0, (yaw / 2.0).sin(), (yaw / 2.0).cos()];
                        let id = super::lobby_spawn::spawn_record("Vehicle.v_standard2_archer_hella", pos, q, "cvr_fight_car");
                        cvr_host::log!("[fight-test] car put down at ({:.2}, {:.2}, {:.2}): entity {id:?} (from Rust)\n", pos[0], pos[1], pos[2]);
                        id.is_some()
                    }
                    _ => false,
                }
            };
            // weapon slot 1 drawn, for the shots the harness fires through the test pad
            let c = super::game_system("GetScriptableSystemsContainer");
            let equipment = rt::obj(&c, "Get", &[n("EquipmentSystem")]);
            let req = super::lobby_ink::new("EquipmentSystemWeaponManipulationRequest");
            if !equipment.is_null() && !req.is_null() {
                super::menu_rt::hset(&req, "requestType", super::menu_rt::ev("EquipmentManipulationAction", "RequestWeaponSlot1"));
                super::menu_main::set_handle_prop(&req, "owner", &pl);
                rt::call(&equipment, "QueueRequest", &[A::H(&req)]);
            }
            cvr_host::log!("[fight-test] t={q:.3} item given {given} and dropped before the player; car summoned: active {active}, any {any}; weapon slot 1 asked for (from Rust)\n");
            next = 3;
        }
        3 if t > heat_at => {
            let asked = heat("Heat_3");
            cvr_host::log!("[fight-test] t={q:.3} police heat 3 asked {asked} (from Rust)\n");
            next = 4;
        }
        4 if t > heat_at + 5.0 => {
            let (inv, imm) = god_modes(&pl);
            cvr_host::log!("[fight-test] t={q:.3} heat now {}; god mode invulnerable {inv}, immortal {imm} (from Rust)\n", heat_now());
            next = 5;
        }
        5 if t > heat_at + fight / 2.0 => {
            cvr_host::log!("[fight-test] t={q:.3} half way: heat {} (from Rust)\n", heat_now());
            next = 6;
        }
        6 if t > heat_at + fight => {
            heat("Heat_0");
            cvr_host::log!("[fight-test] t={q:.3} heat taken off (from Rust)\n");
            next = 7;
        }
        7 if t > heat_at + 5.0 + fight => {
            cvr_host::log!("[fight-test] t={q:.3} done: heat {} (from Rust)\n", heat_now());
            next = 9;
        }
        _ => {}
    }
    T.with(|c| c.set((t, next, first)));
}
