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
//!   freeze <1|0>              the world stands still (its time, not the player's view), or goes on
//!   clock <hour> [minute]     the time of day in the game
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
use cvr_render::imgui;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::CString;
use std::sync::Mutex;

const CONSOLE_MAX_LOG: usize = 400;
const CONSOLE_MAX_HISTORY: usize = 100;
const CHILD_BORDERS: i32 = 1; // ImGuiChildFlags_Borders
const HEADER_DEFAULT_OPEN: i32 = 32; // ImGuiTreeNodeFlags_DefaultOpen
const DEFAULT_HOSTILE_NPC: &str = "Character.tyger_claws_gangster1_melee1_fists_ma";

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Command,
    Output,
    Error,
    Info,
}

#[derive(Clone)]
struct ConsoleEntry {
    kind: EntryKind,
    text: String,
}

#[derive(Clone, Debug, PartialEq)]
struct QueuedCmd {
    delay: f64,
    line: String,
}

struct ConsoleState {
    input_buf: [u8; 512],
    queue: VecDeque<QueuedCmd>,
    log: VecDeque<ConsoleEntry>,
    history: Vec<String>,
    hist_idx: Option<usize>,
    auto_scroll: bool,
    scroll_to_bottom: bool,
    focus_input: bool,
    preset_npc_dist: f32,
    preset_wanted: i32,
    preset_ammo: i32,
}

impl Default for ConsoleState {
    fn default() -> Self {
        let mut log = VecDeque::with_capacity(64);
        log.push_back(ConsoleEntry {
            kind: EntryKind::Info,
            text: "VR Dev Console ready. Type 'help' or use Presets. Chain commands with ';' (e.g. 'god; roof').".into(),
        });
        Self {
            input_buf: [0u8; 512],
            queue: VecDeque::new(),
            log,
            history: Vec::new(),
            hist_idx: None,
            auto_scroll: true,
            scroll_to_bottom: true,
            focus_input: false,
            preset_npc_dist: 2.2,
            preset_wanted: 3,
            preset_ammo: 99,
        }
    }
}

impl ConsoleState {
    fn push_log(&mut self, kind: EntryKind, text: impl Into<String>) {
        let text = text.into();
        for part in text.lines() {
            if self.log.len() >= CONSOLE_MAX_LOG {
                self.log.pop_front();
            }
            self.log.push_back(ConsoleEntry { kind, text: part.to_string() });
        }
        if self.auto_scroll {
            self.scroll_to_bottom = true;
        }
    }

    fn set_input(&mut self, s: &str) {
        self.input_buf.fill(0);
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.input_buf.len() - 1);
        self.input_buf[..n].copy_from_slice(&bytes[..n]);
    }

    fn input_str(&self) -> String {
        let end = self.input_buf.iter().position(|&b| b == 0).unwrap_or(self.input_buf.len());
        String::from_utf8_lossy(&self.input_buf[..end]).into_owned()
    }

    fn record_history(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_string());
            if self.history.len() > CONSOLE_MAX_HISTORY {
                self.history.remove(0);
            }
        }
        self.hist_idx = None;
    }

    fn navigate_history(&mut self, dir: i32) {
        if self.history.is_empty() || dir == 0 {
            return;
        }
        let len = self.history.len();
        let next = match (self.hist_idx, dir < 0) {
            (None, true) => Some(len - 1),
            (None, false) => None,
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) => {
                if i + 1 < len {
                    Some(i + 1)
                } else {
                    None
                }
            }
        };
        self.hist_idx = next;
        match next {
            Some(i) => {
                let s = self.history[i].clone();
                self.set_input(&s);
            }
            None => self.set_input(""),
        }
        self.focus_input = true;
    }

    fn enqueue_script(&mut self, script: &str, record_hist: bool) {
        let trimmed = script.trim();
        if trimmed.is_empty() {
            return;
        }
        if record_hist {
            self.record_history(trimmed);
        }
        let parsed = parse_script(trimmed);
        for item in parsed {
            self.queue.push_back(item);
        }
    }
}

/// Parse a semicolon-separated command script (supporting `wait <secs>` between steps) into sequential `QueuedCmd`s.
fn parse_script(script: &str) -> Vec<QueuedCmd> {
    let mut out = Vec::new();
    let mut pending_delay = 0.0f64;
    for raw in script.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(rest) = raw.strip_prefix("wait") {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                let secs = rest.trim().parse::<f64>().unwrap_or(0.5).clamp(0.0, 30.0);
                pending_delay += secs;
                continue;
            }
        }
        out.push(QueuedCmd { delay: pending_delay, line: raw.to_string() });
        pending_delay = 0.0;
    }
    out
}

static CONSOLE: Mutex<Option<ConsoleState>> = Mutex::new(None);

fn with_console<T>(f: impl FnOnce(&mut ConsoleState) -> T) -> T {
    let mut g = CONSOLE.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(ConsoleState::default);
    f(s)
}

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
    // 1. Always drain commands queued from the Home overlay VR Dev Console (no file marker required!).
    tick_pending_hostile(dt);
    let mut ready = Vec::new();
    with_console(|c| {
        if let Some(front) = c.queue.front_mut() {
            if front.delay > 0.0 {
                front.delay = (front.delay - dt.max(0.0)).max(0.0);
            }
        }
        while ready.len() < 16 {
            let is_ready = c.queue.front().is_some_and(|q| q.delay <= 0.0);
            if !is_ready {
                break;
            }
            if let Some(item) = c.queue.pop_front() {
                ready.push(item.line);
            }
        }
    });
    for line in ready {
        run_and_record(&line);
    }

    // 2. File-based dev_cmd.txt polling (gated by bin\x64\cvr_dev_commands marker).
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
        run_and_record(line);
    }
}

fn run_and_record(line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed == "clear" {
        with_console(|c| {
            c.log.clear();
            c.push_log(EntryKind::Info, "Console cleared.");
        });
        return;
    }
    with_console(|c| c.push_log(EntryKind::Command, format!("> {trimmed}")));
    let (msg, is_err) = run(trimmed);
    if !msg.is_empty() {
        cvr_host::log!("[dev] {msg}\n");
        with_console(|c| c.push_log(if is_err { EntryKind::Error } else { EntryKind::Output }, msg));
    }
}

fn help_text() -> String {
    [
        "Available dev_cmd commands (chain multiple with ';', pause with 'wait <sec>'):",
        "  ping | help | clear",
        "  god | carry [kg] | wanted [0-5] | roof [x y] | teleport <x> <y> <z> [yaw]",
        "  weapon <record> | equip <record> | ammo <n> | holster | hand <left|right>",
        "  npc <record> [dist] | npc hostile | npc clear",
        "  vrperks [status|perf|perf reset|enable 0|1|grant_all|finisher force on/off/exec/sling/pounce|bolt ...|cover ...|quake ...]",
        "  perk <NewPerkEnum> [level] | xp [Proficiency] [amount] | levelup [Proficiency] [level]",
        "  car [sport|porsche|standard|heavy|truck|<Vehicle.*>] | bike | mount | unmount | traffic [status] | freeze <1|0> | steer",
        "  shard [long|real|crypted|status|scroll <dy>|close] | menu [inventory|character|map|settings] | lobby <row>",
        "  vendor <name> | trade | screen <class> [n] | activator <1|0> | hub <1|0>",
        "  gun [throw|catch|mode] | holsters [drawn] | magwell [state|base|drop|oldpush]",
        "  door_panel [...] | streaming_heap [...] | melee_leap | smartlock | ricochet | body_height | nr [0|1]",
        "  reach <1|0> | vrik <mode> | twohand [capture] | weaponshape [...] | sprint [...] | range [...] | map [...] | gsettings [...] | modsettings [...]",
    ]
    .join("\n")
}

fn run(line: &str) -> (String, bool) {
    let (cmd, rest) = line.split_once(' ').map_or((line, ""), |(c, r)| (c, r.trim()));
    match cmd {
        "help" | "?" => (help_text(), false),
        "ping" => ("pong".into(), false),
        "gun" => (format!("gun: {}", super::gun_flight::dev(rest)), false),
        "holsters" => {
            let answer = if rest.trim() == "drawn" { super::holster::dev_drawn(1) } else { super::holster::dev(rest) };
            (format!("holsters: {answer}"), false)
        }
        "smoke" => (format!("smoke: {}", super::smoke::dev(rest)), false),
        "heal" => (format!("heal: {}", super::vr_healing::dev(rest)), false),
        "aim_guard" => (format!("aim_guard: {}", super::camera_assist_guard::dev_status()), false),
        "door_panel" => (format!("door_panel: {}", super::door_panel::dev(rest)), false),
        "streaming_heap" => (format!("streaming_heap: {}", cvr_render::device_creation::streaming_heap_dev_cmd(rest)), false),
        "magwell" => {
            let answer = if rest.trim() == "state" { super::reload::dev_mag_state() } else if rest.trim() == "base" { super::reload_mag::dev_base() } else if let Some(r) = rest.trim().strip_prefix("oldpush") {
                let on = r.trim() == "on";
                super::reload_mag::OLD_PUSH.store(on, std::sync::atomic::Ordering::Relaxed);
                format!("the open hand's push at the base: {}", if on { "AS BEFORE (a 12 mm disc, 1 cm deep)" } else { "the magazine's footprint, 3 cm deep" })
            } else if let Some(r) = rest.strip_prefix("drop") { super::reload_mag::dev_drop(r) } else { super::reload_mag::dev_well(rest) };
            (format!("magwell: {answer}"), false)
        }
        "vendor" => {
            super::menu_vendor::dev_vendor(rest);
            (format!("vendor '{rest}': walking"), false)
        }
        "trade" => {
            super::menu_vendor::dev_trade_start();
            ("trade: started".into(), false)
        }
        "weapon" => {
            super::reload_probe::dev_weapon(rest);
            (format!("weapon '{rest}': giving"), false)
        }
        "car" | "bike" | "mount" | "unmount" | "traffic" => {
            let said = super::car_hands_probe::dev(cmd, rest);
            (format!("{cmd}: {said}"), false)
        }
        "freeze" => {
            // the world stands still, the camera does not: the same picture can be taken with two settings
            use super::lobby_rtti::{self as rt, A};
            let ts = super::game_system("GetTimeSystem");
            let name = || A::Name(super::menu_rt::cname("CvrDevFreeze"));
            let on = rest != "0";
            if on {
                rt::call(&ts, "SetTimeDilation", &[name(), A::N(0.0)]);
            } else {
                rt::call(&ts, "UnsetTimeDilation", &[name(), A::Name(0)]);
            }
            (format!("freeze: {}", if on { "the world stands" } else { "it goes on" }), ts.is_null())
        }
        "clock" => {
            use super::lobby_rtti::{self as rt, A};
            let v: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            let (hour, minute) = (v.first().copied().unwrap_or(12.0), v.get(1).copied().unwrap_or(0.0));
            let ts = super::game_system("GetTimeSystem");
            rt::call(&ts, "SetGameTimeByHMS", &[A::N(hour), A::N(minute), A::N(0.0)]);
            (format!("clock: {hour}:{minute:02}"), ts.is_null())
        }
        "steer" => (format!("steer: {}", super::driving::dev_status()), false),
        "shard" => (format!("shard: {}", super::menu_shard::dev(rest)), false),
        "equip" => (format!("equip: {}", super::reload_probe::dev_equip(rest)), false),
        "teleport" => {
            let v: Vec<f32> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() < 3 {
                return ("teleport: x y z [yaw] wanted".into(), true);
            }
            teleport_yaw([v[0], v[1], v[2]], v.get(3).copied().unwrap_or(0.0));
            (format!("teleport ({}, {}, {}): done", v[0], v[1], v[2]), false)
        }
        "screen" => match super::dev_devices::place(rest) {
            Ok((at, yaw)) => {
                teleport_yaw(at, yaw);
                (format!("screen '{rest}': put before it"), false)
            }
            Err(e) => (format!("screen '{rest}': {e}"), true),
        },
        "roof" => {
            // without a point: a known open roof (City Center, nothing over it); the search below can land under a
            // roof whose top has no collision (a megabuilding's) -- inside the geometry
            let v: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 2 {
                roof(Some([v[0], v[1]]))
            } else {
                teleport(OPEN_ROOF);
                (format!("roof: put at ({:.1}, {:.1}, {:.1})", OPEN_ROOF[0], OPEN_ROOF[1], OPEN_ROOF[2]), false)
            }
        }
        "ammo" => {
            let n: i32 = rest.parse().unwrap_or(0);
            let w = super::belt::st_handle("ScriptedPuppet", "GetActiveWeapon", &[Value::Handle(&super::belt::player())]);
            let r = if w.is_null() { "no weapon in the hands".to_string() } else { super::reload_core::dev_set_ammo(&w, n) };
            (format!("ammo: {r}"), w.is_null())
        }
        "holster" => {
            super::menu_main::holster_all();
            ("holster: asked".into(), false)
        }
        "menu" => {
            // answered by the menu's update ("[dev] menu: open ...")
            super::menu_main::dev_open(rest);
            (format!("menu '{rest}': requested"), false)
        }
        "lobby" => {
            // answered by the lobby's tick ("[dev] lobby '<row>': pressed ...")
            super::lobby::dev_press(rest);
            (format!("lobby '{rest}': requested"), false)
        }
        "reach" => {
            let on = rest != "0";
            cvr_rig::vrik::reach_dev::set(on);
            (format!("reach: {on}"), false)
        }
        "vrik" => {
            let mode: i32 = rest.parse().unwrap_or(4);
            let _ = super::belt::native::<()>("SetVRBindMode", &[Value::Int32(mode)]);
            (format!("vrik: mode={mode}"), false)
        }
        "twohand" => {
            if rest == "capture" {
                let _ = super::belt::native::<()>("VRTwoHandCapture", &[]);
                ("twohand: capture requested".into(), false)
            } else {
                let st = super::belt::native::<i32>("VRTwoHandStatus", &[]).unwrap_or(-1);
                (format!("twohand: status={st}"), false)
            }
        }
        "weaponshape" => (format!("weaponshape: {}", super::loose_hands::dump_weapon_shape(rest)), false),
        "hand" => {
            // the controls' handedness switched as the settings switch it (VRSetLeftHanded)
            let left = rest == "left";
            let set = super::belt::native::<bool>("VRSetLeftHanded", &[Value::Bool(left)]);
            let now = super::belt::native::<bool>("VRLeftHanded", &[]);
            (format!("hand {rest}: set {set:?}, left-handed now {now:?}"), false)
        }
        "xp" => {
            // experience as the game grants it (AddExperience to PlayerDevelopmentSystem): a level-up when enough
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("StreetCred").to_string();
            let amount: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1000.0);
            let said = add_experience(&kind, amount);
            (format!("xp {kind} {amount}: {said}"), false)
        }
        "npc" => {
            // "npc <record>" spawns it 6 m before the player facing them; "npc hostile" turns the last one on the
            // player (attitude and threat); "npc clear" removes them
            (format!("npc {rest}: {}", dev_npc(rest.trim())), false)
        }
        "held" => {
            // the rules' view of the left hand's weapon (held_hand.rs) on or off
            super::held_hand::set_enabled(rest.trim() != "0");
            (format!("held {rest}"), false)
        }
        "perk" => {
            // a perk bought up to a level as the perk screen buys it (BuyNewPerk, forced: no points spent)
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("").to_string();
            let level: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
            (format!("perk {kind} {level}: {}", buy_perk(&kind, level)), false)
        }
        "levelup" => {
            // the level-up signal itself (UI_LevelUp.level): a banner for a proficiency already at its cap
            let mut it = rest.split_whitespace();
            let kind = it.next().unwrap_or("StreetCred").to_string();
            let lvl: f64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(50.0);
            match level_up_signal(&kind, lvl) {
                Ok(said) => (format!("levelup {kind} {lvl}: {said}"), false),
                Err(e) => (format!("levelup {kind} {lvl}: {e}"), true),
            }
        }
        "hub" => (format!("hub {rest}: {}", super::hud_hints::dev_hub(rest != "0")), false),
        "god" => (format!("god: {}", super::fight_test::toggle_god_mode(&super::belt::player(), rest)), false),
        "wanted" => {
            // the police's heat (PreventionSystem's console instruction): 1..5 stars, 0 calls them off
            let stars = rest.trim().parse::<u32>().unwrap_or(3).min(5);
            let queued = super::fight_test::heat(&format!("Heat_{stars}"));
            (format!("wanted {stars}: {}", if queued { "queued" } else { "no prevention system" }), !queued)
        }
        "carry" => {
            // the carry capacity raised for this session (an overloaded test save walks: no sprint, no dash)
            let kg: f64 = rest.trim().parse().unwrap_or(10000.0);
            (format!("carry {kg}: {}", raise_carry(kg)), false)
        }
        "activator" => (format!("activator {rest}: {}", toggle_activator(rest != "0")), false),
        "save_dev" => (format!("save_dev: {}", super::menu_save::dev_action(rest)), false),
        "map" => (format!("map: {}", super::menu_map::dev(rest)), false),
        "gsettings" => (format!("gsettings: {}", super::menu_gsettings::dev(rest)), false),
        "modsettings" => (format!("modsettings: {}", super::menu_modsettings::dev(rest)), false),
        "sprint" => (format!("sprint: {}", cvr_rig::vrik::xinput::dev_sprint(rest)), false),
        "range" => (format!("range: {}", super::shooting_range::dev(rest)), false),
        "range_probe" => (format!("range_probe: {}", range_probe()), false),
        "smartlock" => (format!("smartlock: {}", super::world_markers::dev_smartlock_status()), false),
        "ricochet" => (format!("ricochet: {}", cvr_rig::vrik::weapon_aim::ricochet_preview_status()), false),
        "melee_leap" => (format!("melee_leap: {}", super::melee::dev_leap_status()), false),
        "body_height" => (format!("body_height: {}", body_height_probe()), false),
        "nr" => {
            // DLSS 5 Foveated Neural Rendering control & diagnostics:
            // `nr` | `nr 0|1` | `nr fov 0|1` | `nr size <w%> <h%>` | `nr scale 100|75|50|25`
            // `nr codec ratio|reinhard` | `nr fmt rgba8|rgba16f` | `nr feather <pct>` | `nr boundary 0|1`
            (format!("nr {rest}: {}", cvr_render::neural_render::dev_cmd(rest)), false)
        }
        "vrperks" => (format!("vrperks: {}", super::vr_perks::dev(rest)), false),
        "bp" => (format!("bp: {}", super::blade_protocol::dev_cmd(rest)), false),
        "pierce" => (format!("pierce: {}", super::blade::pierce::dev_cmd(rest)), false),
        "vitals" => (format!("vitals: {}", dev_vitals(rest)), false),
        _ => (format!("unknown command '{line}' (type 'help' for list)"), true),
    }
}

/// Optional player incoming-hit diagnostic trace flag toggled via `vitals trace 1|0`.
pub(in crate::mechanics) static VITALS_TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Live diagnostic for player health, god modes, invulnerability stats, PSM vitals/high-level, and active status effects.
fn dev_vitals(rest: &str) -> String {
    use super::lobby_rtti::{self as rt, Val, A};
    use super::menu_rt as r;
    let mut parts = rest.split_whitespace();
    let sub = parts.next().unwrap_or("status");
    if sub == "trace" {
        let on = parts.next().unwrap_or("1") != "0";
        VITALS_TRACE.store(on, std::sync::atomic::Ordering::Relaxed);
        return format!("trace={on}");
    }
    let pl = super::belt::player();
    if pl.is_null() {
        return "no player".into();
    }
    let eid = super::melee::entity_id(&pl);
    let sid = [eid, 0u64];
    let pools = super::game_system("GetStatPoolsSystem");
    let health_enum = r::ev("gamedataStatPoolType", "Health");
    if sub == "set_hp" {
        let pct: f64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(2.0);
        let ok = rt::call(
            &pools,
            "RequestSettingStatPoolValue",
            &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::N(pct), A::H(&pl), A::B(true)],
        )
        .is_some();
        return format!("set_hp({pct:.2}%) ok={ok}");
    }
    let hp_pct = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(true)]).unwrap_or(-1.0);
    let hp_pts = rt::num(&pools, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(health_enum), A::B(false)]).unwrap_or(-1.0);
    let god = super::game_system("GetGodModeSystem");
    let has_god = |m: &str| {
        !god.is_null()
            && rt::call(&god, "HasGodMode", &[A::P((&eid as *const u64).cast()), A::N(r::ev("gameGodModeType", m))])
                .is_some_and(|o| Val::of(&o).bool())
    };
    let god_sources = |m: &str| -> String {
        if god.is_null() {
            return String::new();
        }
        let mut out = Vec::new();
        if let Some(arr) = rt::call(&god, "GetGodModeSources", &[A::P((&eid as *const u64).cast()), A::N(r::ev("gameGodModeType", m))]) {
            for item in r::items(&Val::of(&arr)) {
                // SAFETY: array:CName elements are 8-byte CName hashes.
                let h = unsafe { *(item.ptr as *const u64) };
                let s = red4ext_abi::cname::CName(h).text();
                out.push(if s.is_empty() { format!("{h:#x}") } else { s.to_string() });
            }
        }
        out.join(",")
    };
    let stats = super::game_system("GetStatsSystem");
    let stat_v = |name: &str| {
        rt::num(&stats, "GetStatValue", &[A::P(sid.as_ptr().cast()), A::N(r::ev("gamedataStatType", name))]).unwrap_or(-1.0)
    };
    let is_dead = r::b(&pl, "IsDead", &[]);
    let is_incap = r::b(&pl, "IsIncapacitated", &[]);
    let ps = r::o(&pl, "GetPuppetPS", &[]);
    let ps_dead = !ps.is_null() && r::b(&ps, "GetIsDead", &[]);
    let hl = super::blade::psm_int(&pl, "HighLevel").unwrap_or(-1.0);
    let vit = super::blade::psm_int(&pl, "Vitals").unwrap_or(-1.0);
    let ub = super::blade::psm_int(&pl, "UpperBody").unwrap_or(-1.0);
    let loc = super::blade::psm_int(&pl, "LocomotionDetailed").unwrap_or(-1.0);
    let combat = super::blade::psm_int(&pl, "Combat").unwrap_or(-1.0);
    let ses = super::game_system("GetStatusEffectSystem");
    let mut se_list: Vec<String> = Vec::new();
    if !ses.is_null() {
        if let Some((_, outs)) = rt::call_outs(&ses, "GetAppliedEffects", &[A::P((&eid as *const u64).cast())], 1) {
            if let Some(arr) = outs.first() {
                for item in r::items(&Val::of(arr)) {
                    let se = item.handle();
                    if se.is_null() {
                        continue;
                    }
                    let rec = r::o(&se, "GetRecord", &[]);
                    let rid = rt::call(&rec, "GetID", &[])
                        .map(|o| unsafe { *(o.as_ptr() as *const u64) })
                        .unwrap_or(0);
                    let rname = super::belt::record_name(rid).unwrap_or_else(|| format!("{rid:#x}"));
                    let rem = rt::num(&se, "GetRemainingDuration", &[]).unwrap_or(-1.0);
                    se_list.push(format!("{rname}({rem:.1}s)"));
                }
            }
        }
    }
    let ts = super::game_system("GetTimeSystem");
    let td = rt::num(&ts, "GetActiveTimeDilation", &[A::Name(0)]).unwrap_or(-1.0);
    let td_on = r::b(&ts, "IsTimeDilationActive", &[]);
    format!(
        "hp={hp_pct:.1}%({hp_pts:.1}) god(inv={}[{}],imm={}[{}]) stat(IsInvuln={:.2},HasSH={:.2},IsDodging={:.2},Evasion={:.1}) dead(puppet={},incap={},ps={}) psm(HL={hl:.0},Vitals={vit:.0},UB={ub:.0},Loc={loc:.0},Combat={combat:.0}) td(on={td_on},val={td:.2}) se=[{}]",
        has_god("Invulnerable"),
        god_sources("Invulnerable"),
        has_god("Immortal"),
        god_sources("Immortal"),
        stat_v("IsInvulnerable"),
        stat_v("HasSecondHeart"),
        stat_v("IsDodging"),
        stat_v("Evasion"),
        is_dead,
        is_incap,
        ps_dead,
        se_list.join(", "),
    )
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

static LAST_NPC: Mutex<Option<u64>> = Mutex::new(None);
/// Pending `npc hostile` request waiting for an asynchronously spawned NPC to finish streaming in: `(id, ttl_sec, poll_accum)`.
static PENDING_HOSTILE: Mutex<Option<(u64, f64, f64)>> = Mutex::new(None);

fn apply_npc_hostile(pl: &red4ext_abi::handle::Handle, npc: &red4ext_abi::handle::Handle) {
    use super::lobby_rtti::{self as rt, A};
    let (agent, theirs) = (rt::obj(npc, "GetAttitudeAgent", &[]), rt::obj(pl, "GetAttitudeAgent", &[]));
    rt::call(&agent, "SetAttitudeTowards", &[A::H(&theirs), A::N(super::menu_rt::ev("EAIAttitude", "AIA_Hostile"))]);
    rt::static_call("TargetTrackingExtension", "InjectThreat", &[A::H(npc), A::H(pl)]);
    rt::static_call("NPCPuppet", "ChangeHighLevelState", &[A::H(npc), A::N(super::menu_rt::ev("gamedataNPCHighLevelState", "Combat"))]);
}

fn tick_pending_hostile(dt: f64) {
    let check_id = {
        let mut g = PENDING_HOSTILE.lock().unwrap_or_else(|p| p.into_inner());
        let Some((id, ttl, accum)) = g.as_mut() else {
            return;
        };
        *ttl -= dt.max(0.0);
        *accum += dt.max(0.0);
        if *ttl <= 0.0 {
            let expired_id = *id;
            *g = None;
            drop(g);
            let msg = format!("npc hostile: timed out waiting for entity {expired_id}");
            cvr_host::log!("[dev] {msg}\n");
            with_console(|c| c.push_log(EntryKind::Error, msg));
            return;
        }
        if *accum < 0.15 {
            return;
        }
        *accum = 0.0;
        *id
    };
    let pl = super::belt::player();
    if pl.is_null() {
        return;
    }
    let npc = super::lobby_spawn::find_entity(Some(check_id));
    if !npc.is_null() {
        apply_npc_hostile(&pl, &npc);
        *PENDING_HOSTILE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let msg = format!("npc hostile: applied (id={check_id})");
        cvr_host::log!("[dev] {msg}\n");
        with_console(|c| c.push_log(EntryKind::Output, msg));
    }
}

/// The "npc" development command (a person to test against: the blade's block and deflect, a hostile shooter).
fn dev_npc(arg: &str) -> String {
    let pl = super::belt::player();
    if pl.is_null() {
        return "no player".into();
    }
    match arg {
        "clear" => {
            *PENDING_HOSTILE.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *LAST_NPC.lock().unwrap_or_else(|p| p.into_inner()) = None;
            super::lobby_spawn::clear("cvr_dev_npc");
            "removed".into()
        }
        "hostile" => {
            let id = *LAST_NPC.lock().unwrap_or_else(|p| p.into_inner());
            let Some(eid) = id else {
                return "no NPC spawned yet".into();
            };
            let npc = super::lobby_spawn::find_entity(Some(eid));
            if npc.is_null() {
                *PENDING_HOSTILE.lock().unwrap_or_else(|p| p.into_inner()) = Some((eid, 8.0, 0.0));
                return format!("waiting for NPC {eid} to stream in...");
            }
            apply_npc_hostile(&pl, &npc);
            "hostile".into()
        }
        record if !record.is_empty() => {
            let mut parts = record.split_whitespace();
            let rec = parts.next().unwrap_or(record);
            let p = super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
            let second = parts.next();
            let (pos, fx, fy, dist) = if second == Some("at") {
                let x = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::from(p[0]));
                let y = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::from(p[1]));
                let z = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::from(p[2]));
                let dx = x - f64::from(p[0]);
                let dy = y - f64::from(p[1]);
                let d = (dx * dx + dy * dy).sqrt().max(1e-6);
                ([x, y, z], dx / d, dy / d, d)
            } else {
                let dist = second.and_then(|s| s.parse::<f64>().ok()).unwrap_or(6.0).clamp(0.5, 40.0);
                let f = super::belt::m::<[f32; 4]>(&pl, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
                let (fx, fy) = (f64::from(f[0]), f64::from(f[1]));
                let len = (fx * fx + fy * fy).sqrt().max(1e-6);
                let (fx, fy) = (fx / len, fy / len);
                ([f64::from(p[0]) + fx * dist, f64::from(p[1]) + fy * dist, f64::from(p[2])], fx, fy, dist)
            };
            // facing the player: the yaw whose forward (-sin, cos) is -(fx, fy)
            let yaw = (fx).atan2(-fy);
            let q = [0.0, 0.0, (yaw * 0.5).sin(), (yaw * 0.5).cos()];
            let id = super::lobby_spawn::spawn_record(rec, pos, q, "cvr_dev_npc");
            *LAST_NPC.lock().unwrap_or_else(|p| p.into_inner()) = id;
            format!("spawned {id:?} at {:.2} {:.2} {:.2} (dist={dist:.2})", pos[0], pos[1], pos[2])
        }
        _ => "npc <record> [dist] | hostile | clear".into(),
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
    super::vr_perks::invalidate();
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
fn roof(at: Option<[f64; 2]>) -> (String, bool) {
    let pl = super::belt::player();
    let me = super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]).ok().map(|v| [f64::from(v[0]), f64::from(v[1])]).unwrap_or([0.0; 2]);
    let c = at.unwrap_or(me);
    let sq_held = super::game_system("GetSpatialQueriesSystem");
    if sq_held.instance.is_null() {
        return ("roof: no spatial queries".into(), true);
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
        return (format!("roof: no flat surface found round ({:.1}, {:.1})", c[0], c[1]), true);
    };
    let tf = super::game_system("GetTeleportationFacility");
    let to = [p[0] as f32, p[1] as f32, (p[2] + 0.1) as f32, 1.0];
    let rot = [0.0f32; 3];
    super::lobby_ink::call(&tf, "Teleport", &[Value::Handle(&pl), Value::Ptr(to.as_ptr().cast()), Value::Ptr(rot.as_ptr().cast())]);
    (format!("roof: put at ({:.1}, {:.1}, {:.1})", p[0], p[1], p[2]), false)
}

// ------------------------------------------------------------------ Home Overlay Interactive Console & Presets
fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn tooltip(text: &str) {
    if imgui::is_item_hovered_flags(0) {
        imgui::set_tooltip(&cstr(text));
    }
}

fn preset_button(label: &str, script: &str, same_line: bool, queued: &mut Option<(String, String)>) {
    if same_line {
        imgui::same_line(0.0, -1.0);
    }
    if imgui::button(&cstr(label), [0.0, 0.0]) {
        *queued = Some((label.to_string(), script.to_string()));
    }
    tooltip(script);
}

fn small_preset_button(label: &str, script: &str, same_line: bool, queued: &mut Option<(String, String)>) {
    if same_line {
        imgui::same_line(0.0, -1.0);
    }
    if imgui::small_button(&cstr(label)) {
        *queued = Some((label.to_string(), script.to_string()));
    }
    tooltip(script);
}

struct CmdDoc {
    template: &'static str,
    desc: &'static str,
    run_immediately: bool,
}

const COMMAND_DOCS: &[CmdDoc] = &[
    CmdDoc { template: "help", desc: "List all available dev_cmd commands", run_immediately: true },
    CmdDoc { template: "clear", desc: "Clear console output log", run_immediately: true },
    CmdDoc { template: "ping", desc: "Verify main-thread command dispatch ('pong')", run_immediately: true },
    CmdDoc { template: "god", desc: "Toggle invulnerable + immortal god mode", run_immediately: true },
    CmdDoc { template: "carry 10000", desc: "Raise carry capacity to kg (allows sprint/dash)", run_immediately: false },
    CmdDoc { template: "wanted 0", desc: "Set NCPD heat stars (0..5)", run_immediately: false },
    CmdDoc { template: "roof", desc: "Teleport to City Center open roof (or 'roof x y')", run_immediately: false },
    CmdDoc { template: "teleport 0 0 0 0", desc: "Teleport player to x y z [yaw]", run_immediately: false },
    CmdDoc { template: "weapon Items.Preset_Katana_Default", desc: "Give, equip and draw a weapon record", run_immediately: false },
    CmdDoc { template: "equip Items.AdvancedMantisBladesLegendary", desc: "Give and equip an item / cyberware record", run_immediately: false },
    CmdDoc { template: "ammo 99", desc: "Set held weapon magazine count", run_immediately: false },
    CmdDoc { template: "holster", desc: "Holster all weapons", run_immediately: true },
    CmdDoc { template: "hand right", desc: "Switch VR handedness ('left' or 'right')", run_immediately: false },
    CmdDoc { template: "npc Character.tyger_claws_gangster1_melee1_fists_ma 2.2", desc: "Spawn NPC at distance (m) in front of player", run_immediately: false },
    CmdDoc { template: "npc hostile", desc: "Turn last spawned NPC hostile in combat", run_immediately: true },
    CmdDoc { template: "npc clear", desc: "Despawn all dev_cmd spawned NPCs", run_immediately: true },
    CmdDoc { template: "vrperks status", desc: "Print VR Perks + finisher state snapshot", run_immediately: true },
    CmdDoc { template: "vrperks grant_all", desc: "Max all attributes to 20 and unlock all perks", run_immediately: true },
    CmdDoc { template: "vrperks finisher force on", desc: "Force nearby hostiles finisher-eligible (on/off)", run_immediately: false },
    CmdDoc { template: "vrperks finisher exec", desc: "Execute finisher on current locked target", run_immediately: true },
    CmdDoc { template: "vrperks finisher sling", desc: "Launch Savage Sling throw on current target", run_immediately: true },
    CmdDoc { template: "vrperks finisher pounce", desc: "Start Pounce dash toward locked target", run_immediately: true },
    CmdDoc { template: "vrperks quake", desc: "Inspect Quake / Superhero Landing stats & cooldown", run_immediately: true },
    CmdDoc { template: "vrperks quake trigger", desc: "Simulate R3 tap for Quake (ground) / Superhero Landing (air)", run_immediately: true },
    CmdDoc { template: "vrperks quake clear_cd", desc: "Clear 10 s GroundSlamCooldown immediately", run_immediately: true },
    CmdDoc { template: "vrperks perf", desc: "Print per-subsystem VR Perks frame timings", run_immediately: true },
    CmdDoc { template: "bp status", desc: "Blade Protocol 1.5.1 status (bp deploy|retract|hybrid|heat|blood|chiburi|backflip|scratch|perf)", run_immediately: true },
    CmdDoc { template: "pierce status", desc: "VR Melee Piercing & Impaling (pierce status|perf|stab [zone]|push <m> [dmg|kill]|twist|slice|dual_stab|drop_mode on|off|drop|reclaim|throw_knife|stick_world|pull [rip]|on|off)", run_immediately: true },
    CmdDoc { template: "vrperks enable 1", desc: "Enable/disable VR Perks (1/0) for ABBA profiling", run_immediately: false },
    CmdDoc { template: "perk Reflexes_Right_Milestone_3 3", desc: "Force-buy a specific NewPerk to level", run_immediately: false },
    CmdDoc { template: "xp StreetCred 10000", desc: "Grant proficiency XP (StreetCred, Level, ...)", run_immediately: false },
    CmdDoc { template: "car", desc: "Spawn car beside player ('car sport|porsche|standard|heavy|truck|<Vehicle.*>', 'mount', 'unmount', 'traffic [status]')", run_immediately: true },
    CmdDoc { template: "steer", desc: "Inspect mounted vehicle steer class & live WheelRoadDebug", run_immediately: true },
    CmdDoc { template: "shard long", desc: "Test 3D VR Shard Reader ('shard long|real|crypted|status|scroll <dy>|close')", run_immediately: true },
    CmdDoc { template: "menu character", desc: "Open VR menu section (inventory, character, map, settings)", run_immediately: false },
    CmdDoc { template: "streaming_heap", desc: "Inspect StreamingHeapCache stats & residency", run_immediately: true },
    CmdDoc { template: "door_panel", desc: "Inspect interactive door panel status", run_immediately: true },
    CmdDoc { template: "melee_leap", desc: "Inspect melee leap state & counters", run_immediately: true },
    CmdDoc { template: "smartlock", desc: "Inspect smart-weapon HUD lock status", run_immediately: true },
    CmdDoc { template: "ricochet", desc: "Inspect ricochet preview status", run_immediately: true },
    CmdDoc { template: "body_height", desc: "Probe VRIK body-height FK bones & camera Z", run_immediately: true },
    CmdDoc { template: "nr", desc: "Inspect/toggle DLSS neural rendering ('nr 1' / 'nr 0')", run_immediately: true },
];

/// Interactive `VR Dev Console` window drawn inside the `Home` overlay (`dev_windows.rs`, render thread).
pub(super) fn dev_window(frame: [f32; 2]) {
    super::dev_windows::window("VR Dev Console", [0.20, 0.08], [0.58, 0.72], frame, || {
        let mut run_preset: Option<(String, String)> = None;
        let mut fill_template: Option<String> = None;

        if imgui::begin_tab_bar(c"##vr_dev_console_tabs") {
            // ---- Tab 1: Interactive Console ----
            if imgui::begin_tab_item(c"Console") {
                // Quick-access top bar
                small_preset_button("Help", "help", false, &mut run_preset);
                imgui::same_line(0.0, -1.0);
                if imgui::small_button(c"Clear") {
                    with_console(|c| {
                        c.log.clear();
                        c.push_log(EntryKind::Info, "Console cleared.");
                    });
                }
                imgui::same_line(0.0, -1.0);
                if imgui::small_button(c"Copy") {
                    let all = with_console(|c| {
                        c.log.iter().map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n")
                    });
                    imgui::set_clipboard_text(&cstr(&all));
                }
                small_preset_button("God", "god", true, &mut run_preset);
                small_preset_button("Roof", "roof", true, &mut run_preset);
                small_preset_button("VRPerks", "vrperks status", true, &mut run_preset);
                small_preset_button("Fin Force ON", "vrperks finisher force on", true, &mut run_preset);
                let spawn_quick = format!("npc {DEFAULT_HOSTILE_NPC} 2.2; wait 0.5; npc hostile");
                small_preset_button("Spawn 2.2m", &spawn_quick, true, &mut run_preset);

                let (mut auto_scroll, pending_count) = with_console(|c| (c.auto_scroll, c.queue.len()));
                imgui::same_line(0.0, 12.0);
                if imgui::checkbox(c"Auto-scroll", &mut auto_scroll) {
                    with_console(|c| c.auto_scroll = auto_scroll);
                }
                if pending_count > 0 {
                    imgui::same_line(0.0, 10.0);
                    imgui::push_style_color(imgui::COL_TEXT, [1.0, 0.85, 0.35, 1.0]);
                    imgui::text_unformatted(&cstr(&format!("[queued: {pending_count}]")));
                    imgui::pop_style_color(1);
                }

                imgui::separator();

                // Scrollable output log
                let footer_h = imgui::frame_height() + 12.0;
                if imgui::begin_child(c"##dev_console_log", [0.0, -footer_h], CHILD_BORDERS, 0) {
                    let (entries, do_scroll) = with_console(|c| {
                        let s = c.scroll_to_bottom;
                        c.scroll_to_bottom = false;
                        (c.log.iter().cloned().collect::<Vec<_>>(), s)
                    });
                    for e in &entries {
                        let col = match e.kind {
                            EntryKind::Command => [0.35, 0.92, 1.0, 1.0],
                            EntryKind::Output => [0.90, 0.93, 0.96, 1.0],
                            EntryKind::Error => [1.0, 0.42, 0.38, 1.0],
                            EntryKind::Info => [1.0, 0.85, 0.40, 1.0],
                        };
                        imgui::push_style_color(imgui::COL_TEXT, col);
                        imgui::text_wrapped(&cstr(&e.text));
                        imgui::pop_style_color(1);
                    }
                    if do_scroll {
                        imgui::set_scroll_here_y(1.0);
                    }
                }
                imgui::end_child();

                // Bottom command input + Run button
                let avail_w = imgui::content_region_avail()[0];
                let run_btn_w = 64.0f32;
                imgui::set_next_item_width((avail_w - run_btn_w - 8.0).max(120.0));

                let mut submitted = false;
                let mut hist_dir = 0i32;
                with_console(|c| {
                    if c.focus_input {
                        imgui::set_keyboard_focus_here(0);
                        c.focus_input = false;
                    }
                    let (sub, dir) = imgui::input_text_console(
                        c"##dev_console_input",
                        c"Enter dev_cmd (e.g. help, god, vrperks status, npc ...; wait 0.5; npc hostile)",
                        &mut c.input_buf,
                    );
                    submitted = sub;
                    hist_dir = dir;
                });

                imgui::same_line(0.0, 6.0);
                let run_clicked = imgui::button(c"Run", [run_btn_w, 0.0]);

                if hist_dir != 0 {
                    with_console(|c| c.navigate_history(hist_dir));
                } else if submitted || run_clicked {
                    with_console(|c| {
                        let cmd = c.input_str();
                        if !cmd.trim().is_empty() {
                            c.enqueue_script(&cmd, true);
                            c.set_input("");
                        }
                        if submitted {
                            c.focus_input = true;
                        }
                    });
                }

                imgui::end_tab_item();
            }

            // ---- Tab 2: Categorized One-Click Presets ----
            if imgui::begin_tab_item(c"Presets") {
                if imgui::begin_child(c"##dev_console_presets", [0.0, 0.0], 0, 0) {
                    // 1. Finishers & VR Perks Sandbox
                    if imgui::collapsing_header(c"Finishers & VR Perks Sandbox", HEADER_DEFAULT_OPEN) {
                        let mut dist = with_console(|c| c.preset_npc_dist);
                        imgui::set_next_item_width(180.0);
                        if imgui::slider_float(c"Spawn Dist (m)", &mut dist, 0.8, 12.0, c"%.2f m", 0) {
                            with_console(|c| c.preset_npc_dist = dist);
                        }
                        let spawn_custom = format!("npc {DEFAULT_HOSTILE_NPC} {dist:.2}; wait 0.5; npc hostile");
                        preset_button("Spawn Hostile (Dist)", &spawn_custom, true, &mut run_preset);

                        preset_button(
                            "Setup Finisher Arena",
                            "god; carry 10000; vrperks grant_all; vrperks finisher force on; roof",
                            false,
                            &mut run_preset,
                        );
                        preset_button("Grant All Perks", "vrperks grant_all", true, &mut run_preset);
                        preset_button("Fin Force ON", "vrperks finisher force on", true, &mut run_preset);
                        preset_button("Fin Force OFF", "vrperks finisher force off", true, &mut run_preset);

                        let s_strike = format!("npc {DEFAULT_HOSTILE_NPC} 2.2; wait 0.5; npc hostile");
                        let s_grab = format!("npc {DEFAULT_HOSTILE_NPC} 1.3; wait 0.5; npc hostile");
                        let s_pounce = format!("npc {DEFAULT_HOSTILE_NPC} 4.5; wait 0.5; npc hostile");
                        preset_button("Strike Target (2.2m)", &s_strike, false, &mut run_preset);
                        preset_button("Grab Target (1.3m)", &s_grab, true, &mut run_preset);
                        preset_button("Pounce Target (4.5m)", &s_pounce, true, &mut run_preset);
                        preset_button("Clear NPCs", "npc clear", true, &mut run_preset);

                        preset_button("Exec Finisher", "vrperks finisher exec", false, &mut run_preset);
                        preset_button("Sling Throw", "vrperks finisher sling", true, &mut run_preset);
                        preset_button("Pounce Dash", "vrperks finisher pounce", true, &mut run_preset);

                        preset_button(
                            "Setup Quake / Superhero",
                            "god; carry 10000; vrperks grant_all; equip Items.AdvancedBoostedTendonsLegendary; weapon Items.Preset_Baseball_Bat_Default; roof",
                            false,
                            &mut run_preset,
                        );
                        preset_button("Quake Sim (R3)", "vrperks quake trigger", true, &mut run_preset);
                        preset_button("Clear Quake CD", "vrperks quake clear_cd", true, &mut run_preset);
                        preset_button("Quake Status", "vrperks quake", true, &mut run_preset);
                    }

                    // 2. Melee & Arm Cyberware
                    if imgui::collapsing_header(c"Melee & Arm Cyberware", HEADER_DEFAULT_OPEN) {
                        preset_button("Katana", "weapon Items.Preset_Katana_Default", false, &mut run_preset);
                        preset_button("Knife", "weapon Items.Preset_Knife_Default", true, &mut run_preset);
                        preset_button("Machete", "weapon Items.Preset_Machete_Default", true, &mut run_preset);
                        preset_button("Tomahawk Axe", "weapon Items.Preset_Tomahawk_Default", true, &mut run_preset);
                        preset_button("Cut-o-Matic", "weapon Items.Preset_Chainsword_Default", false, &mut run_preset);
                        preset_button("Baseball Bat", "weapon Items.Preset_Baseball_Bat_Default", true, &mut run_preset);
                        preset_button("Holster All", "holster", true, &mut run_preset);

                        preset_button("Mantis Blades", "equip Items.AdvancedMantisBladesLegendary", false, &mut run_preset);
                        preset_button("Gorilla Arms", "equip Items.AdvancedStrongArmsLegendary", true, &mut run_preset);
                        preset_button("Monowire", "equip Items.AdvancedNanoWiresLegendary", true, &mut run_preset);
                        preset_button("Double Jump Legs", "equip Items.AdvancedBoostedTendonsLegendary", true, &mut run_preset);
                    }

                    // 2b. VR Melee Piercing & Impaling Sandbox
                    if imgui::collapsing_header(c"VR Melee Piercing & Impaling Sandbox", HEADER_DEFAULT_OPEN) {
                        preset_button("Pierce Status", "pierce status", false, &mut run_preset);
                        preset_button("Pierce Perf", "pierce perf", true, &mut run_preset);
                        preset_button("Drop-Lodge ON", "pierce drop_mode on", true, &mut run_preset);
                        preset_button("Drop-Lodge OFF", "pierce drop_mode off", true, &mut run_preset);

                        preset_button("Chainsword", "weapon Items.Preset_Chainsword_Default", false, &mut run_preset);
                        preset_button("Tomahawk Axe", "weapon Items.Preset_Tomahawk_Default", true, &mut run_preset);
                        preset_button("Dual Mantis", "bp equip_mantis", true, &mut run_preset);

                        let s_double = format!(
                            "npc clear; wait 0.3; npc {DEFAULT_HOSTILE_NPC} 1.05; wait 0.4; npc {DEFAULT_HOSTILE_NPC} 1.52"
                        );
                        preset_button("Spawn Double-Skewer Line", &s_double, false, &mut run_preset);
                        preset_button("Stab Chest", "pierce stab chest", true, &mut run_preset);
                        preset_button("Dual Scissor-Rip Live", "pierce dual_stab live", true, &mut run_preset);
                        preset_button("Push Skewer", "pierce push 0.65 dmg", true, &mut run_preset);
                        preset_button("Twist Wound", "pierce twist", true, &mut run_preset);

                        preset_button("Slice Sever", "pierce slice", false, &mut run_preset);
                        preset_button("Drop Lodge", "pierce drop", true, &mut run_preset);
                        preset_button("Reclaim", "pierce reclaim", true, &mut run_preset);
                        preset_button("Throw Knife (NPC)", "pierce throw_knife", true, &mut run_preset);
                        preset_button("Throw Into Wall", "pierce throw_world", true, &mut run_preset);
                        preset_button("Pull Out", "pierce pull", true, &mut run_preset);

                        preset_button("Hybrid Mantis ON", "bp hybrid on 0", false, &mut run_preset);
                        preset_button("Hybrid Mantis OFF", "bp hybrid off 0", true, &mut run_preset);
                        preset_button("Chiburi Flick", "bp chiburi", true, &mut run_preset);
                    }

                    // 3. Firearms & Ammo
                    if imgui::collapsing_header(c"Firearms & Ammo", HEADER_DEFAULT_OPEN) {
                        preset_button("Unity Pistol", "weapon Items.Preset_Unity_Default", false, &mut run_preset);
                        preset_button("Omaha Tech (Bolt)", "weapon Items.Preset_Omaha_Default", true, &mut run_preset);
                        preset_button("Lexington", "weapon Items.Preset_Lexington_Default", true, &mut run_preset);
                        preset_button("Saratoga SMG", "weapon Items.Preset_Saratoga_Default", false, &mut run_preset);
                        preset_button("Carnage Shotgun", "weapon Items.Preset_Carnage_Default", true, &mut run_preset);
                        preset_button("Shingen Smart", "weapon Items.Preset_Shingen_Default", true, &mut run_preset);

                        let mut ammo = with_console(|c| c.preset_ammo);
                        imgui::set_next_item_width(140.0);
                        if imgui::slider_int_plain(c"Ammo##preset", &mut ammo, 0, 200) {
                            with_console(|c| c.preset_ammo = ammo);
                        }
                        let ammo_cmd = format!("ammo {ammo}");
                        preset_button("Set Ammo", &ammo_cmd, true, &mut run_preset);
                    }

                    // 4. Player, World & Vehicles
                    if imgui::collapsing_header(c"Player, World & Vehicles", 0) {
                        preset_button("God Mode", "god", false, &mut run_preset);
                        preset_button("Carry 10000 kg", "carry 10000", true, &mut run_preset);
                        preset_button("City Center Roof", "roof", true, &mut run_preset);
                        preset_button("Hand: Right", "hand right", false, &mut run_preset);
                        preset_button("Hand: Left", "hand left", true, &mut run_preset);
                        preset_button("XP +10k StreetCred", "xp StreetCred 10000", true, &mut run_preset);
                        preset_button("XP +10k Level", "xp Level 10000", true, &mut run_preset);

                        preset_button("Spawn Car (Std)", "car standard", false, &mut run_preset);
                        preset_button("Car: Sport", "car sport", true, &mut run_preset);
                        preset_button("Car: Porsche", "car porsche", true, &mut run_preset);
                        preset_button("Car: Heavy", "car heavy", true, &mut run_preset);
                        preset_button("Car: Truck", "car truck", true, &mut run_preset);
                        preset_button("Spawn Bike", "bike", false, &mut run_preset);
                        preset_button("Mount", "mount", true, &mut run_preset);
                        preset_button("Unmount", "unmount", true, &mut run_preset);
                        preset_button("Steer Status", "steer", true, &mut run_preset);

                        let mut stars = with_console(|c| c.preset_wanted);
                        imgui::set_next_item_width(120.0);
                        if imgui::slider_int_plain(c"Wanted##preset", &mut stars, 0, 5) {
                            with_console(|c| c.preset_wanted = stars);
                        }
                        let wanted_cmd = format!("wanted {stars}");
                        preset_button("Apply Wanted", &wanted_cmd, true, &mut run_preset);
                        preset_button("Clear Wanted (0)", "wanted 0", true, &mut run_preset);
                    }

                    // 5. VR Menus & Diagnostics
                    if imgui::collapsing_header(c"VR Menus & Diagnostics", 0) {
                        preset_button("VRPerks Status", "vrperks status", false, &mut run_preset);
                        preset_button("VRPerks Perf", "vrperks perf", true, &mut run_preset);
                        preset_button("Perf Reset", "vrperks perf reset", true, &mut run_preset);
                        preset_button("VRPerks ON", "vrperks enable 1", true, &mut run_preset);
                        preset_button("VRPerks OFF", "vrperks enable 0", true, &mut run_preset);

                        preset_button("Menu: Inventory", "menu inventory", false, &mut run_preset);
                        preset_button("Menu: Character", "menu character", true, &mut run_preset);
                        preset_button("Menu: Map", "menu map", true, &mut run_preset);
                        preset_button("Menu: Settings", "menu settings", true, &mut run_preset);
                        preset_button("Shard: Long", "shard long", false, &mut run_preset);
                        preset_button("Shard: Real", "shard real", true, &mut run_preset);
                        preset_button("Shard: Crypted", "shard crypted", true, &mut run_preset);
                        preset_button("Shard Status", "shard status", true, &mut run_preset);

                        preset_button("Streaming Heap", "streaming_heap", false, &mut run_preset);
                        preset_button("Door Panel", "door_panel", true, &mut run_preset);
                        preset_button("Melee Leap", "melee_leap", true, &mut run_preset);
                        preset_button("Smartlock", "smartlock", true, &mut run_preset);
                        preset_button("Ricochet", "ricochet", true, &mut run_preset);
                        preset_button("Body Height", "body_height", false, &mut run_preset);
                        preset_button("Ping", "ping", true, &mut run_preset);
                    }
                }
                imgui::end_child();
                imgui::end_tab_item();
            }

            // ---- Tab 3: Command Reference ----
            if imgui::begin_tab_item(c"Commands") {
                imgui::text_unformatted(c"Click Fill to copy into Console input, or Run to execute immediately:");
                imgui::separator();
                if imgui::begin_child(c"##dev_console_cmds", [0.0, 0.0], 0, 0) {
                    for (idx, doc) in COMMAND_DOCS.iter().enumerate() {
                        if imgui::small_button(&cstr(&format!("Fill##f{idx}"))) {
                            fill_template = Some(doc.template.to_string());
                        }
                        if doc.run_immediately {
                            imgui::same_line(0.0, 4.0);
                            if imgui::small_button(&cstr(&format!("Run##r{idx}"))) {
                                run_preset = Some((doc.template.to_string(), doc.template.to_string()));
                            }
                        }
                        imgui::same_line(0.0, 8.0);
                        imgui::push_style_color(imgui::COL_TEXT, [0.35, 0.92, 1.0, 1.0]);
                        imgui::text_unformatted(&cstr(doc.template));
                        imgui::pop_style_color(1);
                        imgui::same_line(0.0, 10.0);
                        imgui::push_style_color(imgui::COL_TEXT, [0.72, 0.76, 0.80, 1.0]);
                        imgui::text_unformatted(&cstr(doc.desc));
                        imgui::pop_style_color(1);
                    }
                }
                imgui::end_child();
                imgui::end_tab_item();
            }

            imgui::end_tab_bar();
        }

        if let Some((name, script)) = run_preset {
            with_console(|c| {
                c.push_log(EntryKind::Info, format!("[preset] {name}"));
                c.enqueue_script(&script, false);
            });
        }
        if let Some(tpl) = fill_template {
            with_console(|c| {
                c.set_input(&tpl);
                c.focus_input = true;
                c.push_log(EntryKind::Info, format!("[filled] {tpl} (switch to Console tab and press Enter)"));
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_script_handles_semicolons_and_wait_delays() {
        let cmds = parse_script("god; npc Character.foo 2.2; wait 0.5; npc hostile; wait 1.25; vrperks status");
        assert_eq!(cmds.len(), 4);
        assert_eq!(cmds[0], QueuedCmd { delay: 0.0, line: "god".into() });
        assert_eq!(cmds[1], QueuedCmd { delay: 0.0, line: "npc Character.foo 2.2".into() });
        assert_eq!(cmds[2], QueuedCmd { delay: 0.5, line: "npc hostile".into() });
        assert_eq!(cmds[3], QueuedCmd { delay: 1.25, line: "vrperks status".into() });
    }

    #[test]
    fn history_navigation_steps_up_and_down_cleanly() {
        let mut s = ConsoleState::default();
        s.record_history("ping");
        s.record_history("ping"); // duplicate ignored
        s.record_history("god");
        s.record_history("vrperks status");
        assert_eq!(s.history.len(), 3);

        s.navigate_history(-1);
        assert_eq!(s.input_str(), "vrperks status");
        s.navigate_history(-1);
        assert_eq!(s.input_str(), "god");
        s.navigate_history(-1);
        assert_eq!(s.input_str(), "ping");
        s.navigate_history(-1); // stays clamped at oldest
        assert_eq!(s.input_str(), "ping");
        s.navigate_history(1);
        assert_eq!(s.input_str(), "god");
        s.navigate_history(1);
        assert_eq!(s.input_str(), "vrperks status");
        s.navigate_history(1); // past newest clears prompt
        assert_eq!(s.input_str(), "");
        assert_eq!(s.hist_idx, None);
    }
}
