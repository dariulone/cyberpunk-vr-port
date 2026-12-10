//! TEST COMMANDS TO THE RUNNING GAME (development): with a file `cvr_dev_commands` beside the game's executable, the
//! port reads log/dev_cmd.txt twice a second, takes it (deletes it) and runs its lines -- so a test drives a game that is
//! already running instead of relaunching it with environment switches. Every command answers with a "[dev]" line in
//! the log (the harness waits for it). Without the marker nothing is read.
//!
//!   ping                      -> "[dev] pong"
//!   vendor <name part>        walk to the nearest vendor whose record has that in its name (the H10 atrium if none
//!                             near), facing it; its lines are "[VRMenu] vendor walk: ..."
//!   trade                     with a visit's trade page open: sell one piece, buy it back, the money before and after
//!   weapon <record>           give the weapon (and handgun rounds), equip it to the active slot and draw it
//!   equip <record>            give the item and ask the equipment system to equip it (cyberware into its area)
//!   car | mount | unmount     an Archer spawned beside the player; the player put in its driver's seat; out again
//!   teleport <x> <y> <z> [yaw] the player put there (facing yaw degrees, 0 = +Y)
//!   screen <class> [n]        before the n-th nearest loaded world screen whose owner is a <class> (Computer ...),
//!                             facing it (dev_devices.rs)
//!   roof [x y]                an open City Center roof; with a point, the highest flat roof round it
//!   ammo <n>                  the held gun's magazine set to n rounds
//!   holster                   every weapon put away (the equipment system's UnequipAll)
//!   menu [section]            the VR menu opened before the eyes, on that section (inventory, character, map ...) (with "reach 1" its rays go to log/menu_ray.json)
//!   lobby <row>               the main menu lobby's top page: that row pressed as a hand presses it (e.g. "new")
//!   reach <1|0>               the free hand's grip targets written to log/reload_reach.json (reload_reach.rs)
//!   hand <left|right>         the controls' handedness switched (the left-handed mode on or off)
//!   xp [type] [amount]        experience of a proficiency (StreetCred, Level, Assault ...; 1000 by default) granted
//!   levelup [type] [level]    the level-up signal (UI_LevelUp.level) of a proficiency (StreetCred, 50 by default)
//!   nr [1|0]                  DLSS 5 neural rendering on / off as the STEREO page's checkbox; alone, its state
//!   carry [kg]                the carry capacity raised for this session (10000 kg by default: an overloaded save sprints)
//!   god                       the player invulnerable and immortal (GodModeSystem)
//!   wanted [0-5]              the police's heat at that many stars (3 by default; 0 calls them off)
//!   activator <1|0>           the player's TriggerActivator on / off (off: no trigger object, the resize guard's case)
//!   gun throw vx vy vz [wx wy wz] | gun catch [left|right] | gun mode 0|1 | gun
//!                             the held gun thrown with that velocity and spin (gun_flight.rs), caught by that hand
//!                             wherever it is, the grip-hold mode, the flight's state
use crate::script_call::Value;
use std::cell::Cell;

thread_local! {
    static POLL: Cell<f64> = const { Cell::new(0.0) };
    static MARKER: Cell<(f64, bool)> = const { Cell::new((0.0, false)) };
}

/// The marker, looked at every 5 s (a file made while the game runs counts).
fn enabled(dt: f64) -> bool {
    MARKER.with(|m| {
        let (t, on) = m.get();
        let t = t - dt;
        if t > 0.0 {
            m.set((t, on));
            return on;
        }
        let on = cvr_host::paths::test_marker("cvr_dev_commands");
        m.set((5.0, on));
        on
    })
}

pub(in crate::mechanics) fn tick(dt: f64) {
    if !enabled(dt) {
        return;
    }
    let due = POLL.with(|c| {
        let v = c.get() + dt;
        c.set(if v > 0.5 { 0.0 } else { v });
        v > 0.5
    });
    if !due {
        return;
    }
    let path = cvr_host::paths::file(cvr_host::paths::Folder::Log, "dev_cmd.txt");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        run(line);
    }
}

fn run(line: &str) {
    let (cmd, rest) = line.split_once(' ').map_or((line, ""), |(c, r)| (c, r.trim()));
    match cmd {
        "ping" => cvr_host::log!("[dev] pong\n"),
        "gun" => {
            let answer = super::gun_flight::dev(rest);
            cvr_host::log!("[dev] gun: {answer}\n");
        }
        "holsters" => {
            let answer = if rest.trim() == "drawn" { super::holster::dev_drawn(1) } else { super::holster::dev(rest) };
            cvr_host::log!("[dev] holsters: {answer}\n");
        }
        "smoke" => {
            let answer = super::smoke::dev(rest);
            cvr_host::log!("[dev] smoke: {answer}\n");
        }
        "magwell" => {
            let answer = if rest.trim() == "state" { super::reload::dev_mag_state() } else if rest.trim() == "base" { super::reload_mag::dev_base() } else if let Some(r) = rest.trim().strip_prefix("oldpush") {
                let on = r.trim() == "on";
                super::reload_mag::OLD_PUSH.store(on, std::sync::atomic::Ordering::Relaxed);
                format!("the open hand's push at the base: {}", if on { "AS BEFORE (a 12 mm disc, 1 cm deep)" } else { "the magazine's footprint, 3 cm deep" })
            } else if let Some(r) = rest.strip_prefix("drop") { super::reload_mag::dev_drop(r) } else { super::reload_mag::dev_well(rest) };
            cvr_host::log!("[dev] magwell: {answer}\n");
        }
        "vendor" => {
            super::menu_vendor::dev_vendor(rest);
            cvr_host::log!("[dev] vendor '{rest}': walking\n");
        }
        "trade" => {
            super::menu_vendor::dev_trade_start();
            cvr_host::log!("[dev] trade: started\n");
        }
        "weapon" => {
            super::reload_probe::dev_weapon(rest);
            cvr_host::log!("[dev] weapon '{rest}': giving\n");
        }
        "car" | "bike" | "mount" | "unmount" => {
            let said = super::car_hands_probe::dev(cmd);
            cvr_host::log!("[dev] {cmd}: {said}\n");
        }
        "equip" => {
            let said = super::reload_probe::dev_equip(rest);
            cvr_host::log!("[dev] equip: {said}\n");
        }
        "teleport" => {
            let v: Vec<f32> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() < 3 {
                cvr_host::log!("[dev] teleport: x y z [yaw] wanted\n");
                return;
            }
            teleport_yaw([v[0], v[1], v[2]], v.get(3).copied().unwrap_or(0.0));
            cvr_host::log!("[dev] teleport ({}, {}, {}): done\n", v[0], v[1], v[2]);
        }
        "screen" => match super::dev_devices::place(rest) {
            Ok((at, yaw)) => {
                teleport_yaw(at, yaw);
                cvr_host::log!("[dev] screen '{rest}': put before it\n");
            }
            Err(e) => cvr_host::log!("[dev] screen '{rest}': {e}\n"),
        },
        "roof" => {
            // without a point: a known open roof (City Center, nothing over it); the search below can land under a
            // roof whose top has no collision (a megabuilding's) -- inside the geometry
            let v: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 2 {
                roof(Some([v[0], v[1]]));
            } else {
                teleport(OPEN_ROOF);
                cvr_host::log!("[dev] roof: put at ({:.1}, {:.1}, {:.1})\n", OPEN_ROOF[0], OPEN_ROOF[1], OPEN_ROOF[2]);
            }
        }
        "ammo" => {
            let n: i32 = rest.parse().unwrap_or(0);
            let w = super::belt::st_handle("ScriptedPuppet", "GetActiveWeapon", &[Value::Handle(&super::belt::player())]);
            let r = if w.is_null() { "no weapon in the hands".to_string() } else { super::reload_core::dev_set_ammo(&w, n) };
            cvr_host::log!("[dev] ammo: {r}\n");
        }
        "holster" => {
            super::menu_main::holster_all();
            cvr_host::log!("[dev] holster: asked
");
        }
        "menu" => {
            // answered by the menu's update ("[dev] menu: open ...")
            super::menu_main::dev_open(rest);
        }
        "lobby" => {
            // answered by the lobby's tick ("[dev] lobby '<row>': pressed ...")
            super::lobby::dev_press(rest);
        }
        "reach" => {
            let on = rest != "0";
            cvr_rig::vrik::reach_dev::set(on);
            cvr_host::log!("[dev] reach: {on}\n");
        }
        "vrik" => {
            let mode: i32 = rest.parse().unwrap_or(4);
            let _ = super::belt::native::<()>("SetVRBindMode", &[Value::Int32(mode)]);
            cvr_host::log!("[dev] vrik: mode={mode}\n");
        }
        "twohand" => {
            if rest == "capture" {
                let _ = super::belt::native::<()>("VRTwoHandCapture", &[]);
                cvr_host::log!("[dev] twohand: capture requested\n");
            } else {
                let st = super::belt::native::<i32>("VRTwoHandStatus", &[]).unwrap_or(-1);
                cvr_host::log!("[dev] twohand: status={st}\n");
            }
        }
        "weaponshape" => {
            let ans = super::loose_hands::dump_weapon_shape(rest);
            cvr_host::log!("[dev] weaponshape: {ans}\n");
        }
        "hand" => {
            // the controls' handedness switched as the settings switch it (VRSetLeftHanded)
            let left = rest == "left";
            let set = super::belt::native::<bool>("VRSetLeftHanded", &[Value::Bool(left)]);
            let now = super::belt::native::<bool>("VRLeftHanded", &[]);
            cvr_host::log!("[dev] hand {rest}: set {set:?}, left-handed now {now:?}\n");
        }
        "xp" => {
            // experience as the game grants it (AddExperience to PlayerDevelopmentSystem): a level-up when enough
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("StreetCred").to_string();
            let amount: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1000.0);
            let said = add_experience(&kind, amount);
            cvr_host::log!("[dev] xp {kind} {amount}: {said}\n");
        }
        "npc" => {
            // "npc <record>" spawns it 6 m before the player facing them; "npc hostile" turns the last one on the
            // player (attitude and threat); "npc clear" removes them
            cvr_host::log!("[dev] npc {rest}: {}\n", dev_npc(rest.trim()));
        }
        "held" => {
            // the rules' view of the left hand's weapon (held_hand.rs) on or off
            super::held_hand::set_enabled(rest.trim() != "0");
            cvr_host::log!("[dev] held {rest}
");
        }
        "perk" => {
            // a perk bought up to a level as the perk screen buys it (BuyNewPerk, forced: no points spent)
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("").to_string();
            let level: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
            cvr_host::log!("[dev] perk {kind} {level}: {}\n", buy_perk(&kind, level));
        }
        "levelup" => {
            // the level-up signal itself (UI_LevelUp.level): a banner for a proficiency already at its cap
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("StreetCred").to_string();
            let lvl: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(50.0);
            let said = level_up_signal(&kind, lvl).unwrap_or_else(|e| e);
            cvr_host::log!("[dev] levelup {kind} {lvl}: {said}\n");
        }
        "hub" => {
            // a dialogue hub of three choices (the HUD hints' self-test): "hub 0" takes it away
            cvr_host::log!("[dev] hub {rest}: {}\n", super::hud_hints::dev_hub(rest != "0"));
        }
        "god" => {
            // the player invulnerable and immortal (GodModeSystem, as fight_test.rs does it)
            cvr_host::log!("[dev] god: {}\n", super::fight_test::add_god_mode(&super::belt::player()));
        }
        "wanted" => {
            // the police's heat (PreventionSystem's console instruction): 1..5 stars, 0 calls them off
            let stars = rest.trim().parse::<u32>().unwrap_or(3).min(5);
            let queued = super::fight_test::heat(&format!("Heat_{stars}"));
            cvr_host::log!("[dev] wanted {stars}: {}\n", if queued { "queued" } else { "no prevention system" });
        }
        "carry" => {
            // the carry capacity raised for this session (an overloaded test save walks: no sprint, no dash)
            let kg: f64 = rest.trim().parse().unwrap_or(10000.0);
            cvr_host::log!("[dev] carry {kg}: {}\n", raise_carry(kg));
        }
        "activator" => {
            // the player's TriggerActivator toggled (off: its trigger object released, as before it is registered)
            cvr_host::log!("[dev] activator {rest}: {}\n", toggle_activator(rest != "0"));
        }
        "save_dev" => {
            cvr_host::log!("[dev] save_dev: {}\n", super::menu_save::dev_action(rest));
        }
        "map" => {
            cvr_host::log!("[dev] map: {}\n", super::menu_map::dev(rest));
        }
        "gsettings" => {
            cvr_host::log!("[dev] gsettings: {}\n", super::menu_gsettings::dev(rest));
        }
        "sprint" => {
            cvr_host::log!("[dev] sprint: {}\n", cvr_rig::vrik::xinput::dev_sprint(rest));
        }
        "range" => {
            cvr_host::log!("[dev] range: {}\n", super::shooting_range::dev(rest));
        }
        "range_probe" => {
            cvr_host::log!("[dev] range_probe: {}\n", range_probe());
        }
        "smartlock" => {
            cvr_host::log!("[dev] smartlock: {}\n", super::world_markers::dev_smartlock_status());
        }
        "ricochet" => {
            cvr_host::log!("[dev] ricochet: {}\n", cvr_rig::vrik::weapon_aim::ricochet_preview_status());
        }
        "melee_leap" => {
            cvr_host::log!("[dev] melee_leap: {}\n", super::melee::dev_leap_status());
        }
        "body_height" => {
            cvr_host::log!("[dev] body_height: {}\n", body_height_probe());
        }
        "nr" => {
            // DLSS 5 neural rendering switched as the STEREO page's checkbox does; "nr" alone only reports
            if !rest.is_empty() {
                cvr_render::neural_render::dev_switch(rest != "0");
            }
            cvr_host::log!("[dev] nr {rest}: {}\n", cvr_render::neural_render::status());
        }
        _ => cvr_host::log!("[dev] unknown command '{line}'\n"),
    }
}

/// Probe H10 Megabuilding 2nd Amendment Shooting Range world coordinates, facts, door, targets, and booth workspots.
fn range_probe() -> String {
    use super::lobby_rtti::{self as rt, Val, A};
    let pl = super::belt::player();
    if pl.is_null() {
        return "no player".into();
    }
    let Some(entity) = rt::call(&pl, "GetEntityID", &[]) else { return "no eid".into() };
    let qs = super::game_system("GetQuestsSystem");
    let fact = |name: &str| {
        rt::call(&qs, "GetFact", &[A::Name(red4ext_abi::cname::CName::hashed(name).0)])
            .and_then(|v| Val::of(&v).num())
            .map_or(-1, |x| x as i64)
    };
    let mut out = format!(
        "facts(mq011_active={} mq011_done={} mq011_over={})",
        fact("mq011_active"),
        fact("mq011_done"),
        fact("mq011_shooting_over")
    );
    let g = rt::game();
    let names = [
        "#q001_dvc_wilson_range_door",
        "#mq011_target_000",
        "#mq011_target_001",
        "#mq011_target_002",
        "#mq011_target_003",
        "#mq011_target_004",
        "#mq011_target_005",
        "#mq011_dvc_lcd_screen_timer",
        "#mq011_dvc_lcd_screen_timer_text",
        "#wilson_range_ws_shooting_pos_000",
        "#wilson_range_ws_shooting_pos_001",
        "#mq011_tr_shooting_position",
        "#mq011_tr_outside_quest_area",
        "#mq011_tr_block_shooting_range_end",
        "#mq011_tr_disable_shooting_range_crowd",
        "#mq011_pr_wilson",
        "#wilson",
    ];
    for name in names {
        let h = super::wilson_range::node_ref(name.as_bytes());
        let Some(ref_id) = rt::global_call("ResolveNodeRefWithEntityID", &[A::P((&h as *const u64).cast()), A::P(entity.as_ptr().cast())]) else {
            continue;
        };
        if let Some((found, outs)) = rt::static_outs(
            "GameInstance",
            "GetNodeTransform",
            &[A::P((&g as *const crate::script_call::GameInstance).cast()), A::P(ref_id.as_ptr().cast())],
        ) {
            if found.is_some_and(|f| Val::of(&f).bool()) {
                if let Some(t) = outs.into_iter().next() {
                    // SAFETY: Transform is [pos: Vector4, rot: Quaternion] (32 bytes).
                    let raw = unsafe { *(t.as_ptr() as *const [f32; 8]) };
                    out.push_str(&format!(
                        " | {name}=({:.2},{:.2},{:.2}) q=({:.2},{:.2},{:.2},{:.2})",
                        raw[0], raw[1], raw[2], raw[4], raw[5], raw[6], raw[7]
                    ));
                }
            }
        }
        // Also inspect door entity & DoorControllerPS if resolved!
        if name == "#q001_dvc_wilson_range_door" {
            let eid_val = unsafe { *(ref_id.as_ptr() as *const u64) };
            if let Ok(ent) = super::find_entity(eid_val) {
                if !ent.is_null() {
                    let ps = rt::obj(&ent, "GetDevicePS", &[]);
                    let locked = rt::call(&ps, "IsLocked", &[]).map(|v| Val::of(&v).bool());
                    let open = rt::call(&ps, "IsOpen", &[]).map(|v| Val::of(&v).bool());
                    let sealed = rt::call(&ps, "IsSealed", &[]).map(|v| Val::of(&v).bool());
                    let powered = rt::call(&ps, "IsPowered", &[]).map(|v| Val::of(&v).bool());
                    out.push_str(&format!(" DOOR_PS(locked={locked:?} open={open:?} sealed={sealed:?} powered={powered:?})"));
                }
            }
        }
    }
    out
}

/// An additive CarryCapacity modifier of `kg` on the player (not saved: AddModifier, not AddSavedModifier), the weight
/// counted again; the capacity after it.
fn raise_carry(kg: f64) -> String {
    use super::lobby_rtti::A;
    use super::menu_rt::{ev, id16, n, so};
    let player = super::belt::player();
    let stats = super::game_system("GetStatsSystem");
    if player.is_null() || stats.is_null() {
        return "no player".into();
    }
    let eid = id16(&player, "GetEntityID", &[]);
    let stat = ev("gamedataStatType", "CarryCapacity");
    let modifier = so("RPGManager", "CreateStatModifier", &[A::N(stat), A::N(ev("gameStatModifierType", "Additive")), A::N(kg)]);
    if modifier.is_null() {
        return "no modifier".into();
    }
    let added = super::lobby_rtti::call(&stats, "AddModifier", &[eid.a(), A::H(&modifier)]).is_some();
    super::menu_invdata::refresh_weight();
    let capacity = n(&stats, "GetStatValue", &[eid.a(), A::N(stat)]);
    format!("modifier added {added}, capacity now {capacity:.0} kg")
}

/// AddExperience(player, amount, type, false) queued to the PlayerDevelopmentSystem.
fn add_experience(kind: &str, amount: f64) -> String {
    use super::lobby_rtti::{self as rt, A};
    let container = super::game_system("GetScriptableSystemsContainer");
    let pds = rt::obj(&container, "Get", &[A::Name(super::menu_rt::cname("PlayerDevelopmentSystem"))]);
    let req = super::lobby_ink::new("AddExperience");
    if pds.is_null() || req.is_null() {
        return "no development system".into();
    }
    let player = super::belt::player();
    let ty = super::menu_rt::ev("gamedataProficiencyType", kind);
    rt::call(&req, "Set", &[A::H(&player), A::N(amount), A::N(ty), A::B(false)]);
    if rt::call(&pds, "QueueRequest", &[A::H(&req)]).is_some() { "queued".into() } else { "not queued".into() }
}
/// Live diagnostic for proportional body-height shortening: neutral rig math, live FK bone Z heights,
/// active engine camera Z, and resolved VR view Z above the player entity floor.
fn body_height_probe() -> String {
    let diag = cvr_rig::vrik::rig::body_height_diag();
    let pl = super::belt::player();
    let pl_z = if pl.is_null() {
        f32::NAN
    } else {
        super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]).map(|v| v[2]).unwrap_or(f32::NAN)
    };
    let cam_z = super::view::camera().ok().flatten().map_or(f32::NAN, |(p, _)| p[2] as f32);
    let mut vr_view = [f32::NAN; 3];
    let vr_ok = unsafe { cvr_rig::vrik::snapshot::VRIK_ResolveViewPos(vr_view.as_mut_ptr()) };
    let fk = match cvr_rig::vrik::rig::live_body_height_fk() {
        Some((z, ez)) => format!(
            "fkZ(hips={:.4} lFoot={:.4} rFoot={:.4} spine3={:.4} neck={:.4} head={:.4}) entZ={:.4}",
            z[0], z[1], z[2], z[3], z[4], z[5], ez
        ),
        None => "fkZ=none".into(),
    };
    format!(
        "{diag} | {fk} | plZ={:.4} engCamRelZ={:.4} vrViewRelZ={}({:.4})",
        pl_z,
        cam_z - pl_z,
        vr_ok,
        vr_view[2] - pl_z,
    )
}

/// The "npc" development command (a person to test against: the blade's block and deflect, a hostile shooter).
fn dev_npc(arg: &str) -> String {
    use super::lobby_rtti::{self as rt, A};
    static LAST: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
    let pl = super::belt::player();
    if pl.is_null() {
        return "no player".into();
    }
    match arg {
        "clear" => {
            super::lobby_spawn::clear("cvr_dev_npc");
            "removed".into()
        }
        "hostile" => {
            let id = *LAST.lock().unwrap_or_else(|p| p.into_inner());
            let npc = super::lobby_spawn::find_entity(id);
            if npc.is_null() {
                return "the last one is not there (yet)".into();
            }
            let (agent, theirs) = (rt::obj(&npc, "GetAttitudeAgent", &[]), rt::obj(&pl, "GetAttitudeAgent", &[]));
            rt::call(&agent, "SetAttitudeTowards", &[A::H(&theirs), A::N(super::menu_rt::ev("EAIAttitude", "AIA_Hostile"))]);
            rt::static_call("TargetTrackingExtension", "InjectThreat", &[A::H(&npc), A::H(&pl)]);
            rt::static_call("NPCPuppet", "ChangeHighLevelState", &[A::H(&npc), A::N(super::menu_rt::ev("gamedataNPCHighLevelState", "Combat"))]);
            "hostile".into()
        }
        record if !record.is_empty() => {
            let mut parts = record.split_whitespace();
            let rec = parts.next().unwrap_or(record);
            let dist = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(6.0).clamp(0.5, 40.0);
            let p = super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
            let f = super::belt::m::<[f32; 4]>(&pl, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
            let (fx, fy) = (f64::from(f[0]), f64::from(f[1]));
            let len = (fx * fx + fy * fy).sqrt().max(1e-6);
            let (fx, fy) = (fx / len, fy / len);
            let pos = [f64::from(p[0]) + fx * dist, f64::from(p[1]) + fy * dist, f64::from(p[2])];
            // facing the player: the yaw whose forward (-sin, cos) is -f
            let yaw = (fx).atan2(-fy);
            let q = [0.0, 0.0, (yaw * 0.5).sin(), (yaw * 0.5).cos()];
            let id = super::lobby_spawn::spawn_record(rec, pos, q, "cvr_dev_npc");
            *LAST.lock().unwrap_or_else(|p| p.into_inner()) = id;
            format!("spawned {id:?} at {:.2} {:.2} {:.2} (dist={dist:.2})", pos[0], pos[1], pos[2])
        }
        _ => "npc <record> | hostile | clear".into(),
    }
}
/// PlayerDevelopmentData.BuyNewPerk(type, forceBuy) until the perk is at `level`; the level it ends at.
fn buy_perk(kind: &str, level: f64) -> String {
    use super::lobby_rtti::{self as rt, A};
    let data = rt::static_obj("PlayerDevelopmentSystem", "GetData", &[A::H(&super::belt::player())]);
    if data.is_null() || kind.is_empty() {
        return "no development data or no perk named".into();
    }
    let ty = super::menu_rt::ev("gamedataNewPerkType", kind);
    let now = || rt::num(&data, "IsNewPerkBought", &[A::N(ty)]).unwrap_or(-1.0);
    for _ in 0..4 {
        if now() >= level {
            break;
        }
        rt::call(&data, "BuyNewPerk", &[A::N(ty), A::B(true)]);
    }
    format!("level {}", now())
}
/// The player's TriggerActivator component toggled; its trigger object (component + 0x140) as it is afterwards.
fn toggle_activator(on: bool) -> String {
    use super::lobby_rtti::{self as rt, A};
    let player = super::belt::player();
    if player.is_null() {
        return "no player".into();
    }
    let comp = rt::obj(&player, "FindComponentByName", &[A::Name(red4ext_abi::cname::CName::hashed("TriggerActivator").0)]);
    if comp.is_null() {
        return "no TriggerActivator".into();
    }
    rt::call(&comp, "Toggle", &[A::B(on)]);
    // SAFETY: the live component; the trigger object pointer is a field of it.
    let object = unsafe { *(comp.instance.cast::<u8>().add(0x140) as *const usize) };
    format!("component {:p}, trigger object {object:#x}", comp.instance)
}
/// UI_LevelUp.level set to a LevelUpData of that proficiency and level, as the development system sets it on a
/// level-up: the HUD's level-up queue shows its banner (Street Cred's on a save where it is already at its cap).
fn level_up_signal(kind: &str, lvl: f64) -> Result<String, String> {
    use super::lobby_rtti::{self as rt, Val, A};
    let rtti = red4ext_abi::rtti::RttiSystem::get().ok_or("no RTTI")?;
    // the script's LevelUpData is a native struct, registered under its native name
    let ty = ["questLevelUpData", "LevelUpData"]
        .iter()
        .find_map(|n| rtti.get_type(red4ext_abi::cname::CName::hashed(n)))
        .ok_or("no LevelUpData")?;
    let data = crate::script_call::Owned::of_type(ty).ok_or("no LevelUpData value")?;
    let v = Val::of(&data);
    super::menu_rt::set(&v, "lvl", lvl);
    super::menu_rt::set(&v, "type", super::menu_rt::ev("gamedataProficiencyType", kind));
    let defs = super::boards::defs()?;
    let def = super::boards::definition(&defs, "UI_LevelUp")?.clone();
    let board = super::boards::system_board(&def)?;
    if board.is_null() {
        return Err("no UI_LevelUp board".into());
    }
    let id = super::boards::field(&def, "level")?;
    let var = super::menu_rt::variant_of(&data).ok_or("no variant")?;
    rt::call(&board, "SetVariant", &[A::P(id.cast_const()), A::P(var.as_ptr().cast()), A::B(true)]).ok_or("SetVariant failed")?;
    Ok("signalled".into())
}
/// An open roof in City Center: flat, lit, nobody about, sky over it.
const OPEN_ROOF: [f32; 3] = [-666.89, 850.52, 64.2];

fn teleport(p: [f32; 3]) {
    teleport_yaw(p, 0.0);
}

/// The player put at `p` facing `yaw` degrees (EulerAngles: roll, pitch, yaw; 0 = +Y, positive to the left).
fn teleport_yaw(p: [f32; 3], yaw: f32) {
    let pl = super::belt::player();
    let tf = super::game_system("GetTeleportationFacility");
    let to = [p[0], p[1], p[2], 1.0];
    let rot = [0.0f32, 0.0, yaw];
    super::lobby_ink::call(&tf, "Teleport", &[Value::Handle(&pl), Value::Ptr(to.as_ptr().cast()), Value::Ptr(rot.as_ptr().cast())]);
}

/// The "roof x y" command: the highest flat static surface within 60 m of the player (or over the point given) -- a roof to
/// try weapons on with nobody about. Rays straight down from 800 m on a 10 m grid; a hit counts when four more 1.5 m
/// round it land within 0.3 m of it.
fn roof(at: Option<[f64; 2]>) {
    let pl = super::belt::player();
    let me = super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]).ok().map(|v| [f64::from(v[0]), f64::from(v[1])]).unwrap_or([0.0; 2]);
    let c = at.unwrap_or(me);
    let sq_held = super::game_system("GetSpatialQueriesSystem");
    if sq_held.instance.is_null() {
        cvr_host::log!("[dev] roof: no spatial queries\n");
        return;
    }
    let down = |x: f64, y: f64| -> Option<f64> {
        super::view::raycast(sq_held.instance, "SyncRaycastByCollisionGroup", [x, y, 800.0], [x, y, -50.0], "Static", &[Value::Bool(false), Value::Bool(false)])
            .ok()
            .flatten()
            .map(|p| p[2])
    };
    let mut best: Option<[f64; 3]> = None;
    let span = if at.is_some() { 2 } else { 6 };
    for i in -span..=span {
        for j in -span..=span {
            let (x, y) = (c[0] + f64::from(i) * 10.0, c[1] + f64::from(j) * 10.0);
            let Some(z) = down(x, y) else { continue };
            if best.is_some_and(|b| z <= b[2]) {
                continue;
            }
            let flat = [[1.5, 0.0], [-1.5, 0.0], [0.0, 1.5], [0.0, -1.5]].iter().all(|o| down(x + o[0], y + o[1]).is_some_and(|z2| (z2 - z).abs() < 0.3));
            if flat {
                best = Some([x, y, z]);
            }
        }
    }
    let Some(p) = best else {
        cvr_host::log!("[dev] roof: no flat surface found round ({:.1}, {:.1})\n", c[0], c[1]);
        return;
    };
    let tf = super::game_system("GetTeleportationFacility");
    let to = [p[0] as f32, p[1] as f32, (p[2] + 0.1) as f32, 1.0];
    let rot = [0.0f32; 3];
    super::lobby_ink::call(&tf, "Teleport", &[Value::Handle(&pl), Value::Ptr(to.as_ptr().cast()), Value::Ptr(rot.as_ptr().cast())]);
    cvr_host::log!("[dev] roof: put at ({:.1}, {:.1}, {:.1})\n", p[0], p[1], p[2]);
}
