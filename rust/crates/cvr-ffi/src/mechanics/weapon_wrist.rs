//! PER-WEAPON 6-DOF GRIP ADJUSTMENT (VR-inspired):
//!
//! - Layer 1 (Controller Profile + Global Firearm Trim): symmetric gun-local `[pitch, yaw, roll]` degrees and
//!   `[side, fwd, up]` mm applied to all firearms in both hands (mirrored on left hand) without touching bare hands
//!   or melee, stored under `"_global"` in `config\weapon_wrist.json`.
//! - Layer 2 (Per-Weapon 6-DOF Alignment, both hands + dual-wield):
//!   * Built-in defaults (`weapon_wrist_defaults.json`) with **canonical family fallback** so missing presets and
//!     iconic/DLC variants (Tamayura, Liberty, Chao, Yukimura, Rasetsu, Erebus, PL iconics, etc.) inherit their
//!     weapon family's tuned baseline instead of `[0, 0, 0]`.
//!   * Optional 3D gun-local pivot offset `[side_mm, fwd_mm, up_mm]` so each pistol/rifle grip sits squarely in
//!     the controller palm.
//!   * Independent Right and Left weapon tracking so dual-wielding applies each weapon's own grip alignment.
//!   * Live hardware-independent barrel-axis alignment readout & one-click **"Auto-Align Barrel"** (comparing
//!     `GetMuzzleSlotWorldTransform()` directly against the bare-hand gun frame `bare_gun_world`, invariant to
//!     headset hardware or OpenXR Simulator pitch shims).
//! - Layer 3 (Intuitive UI): exposed BOTH in the main in-headset VR Overlay (`OverlayPanels.cpp`) AND in the
//!   `"VR weapon grip"` dev window with intuitive Gun Pitch / Gun Yaw / Gun Roll / Grip Side / Forward / Up sliders.
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_call::{Owned, Value};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Rotation range (deg), 3D grip offset range (mm), and step increments.
const RANGE: f32 = 60.0;
const OFF_RANGE_MM: f32 = 80.0;
const STEP: f32 = 0.1;
const OFF_STEP_MM: f32 = 1.0;
/// A change is written this long after the last one (and when the windows close).
const SAVE_AFTER: f64 = 2.0;
/// Weapon records read a frame while the list is being made.
const RECORDS_PER_FRAME: u32 = 64;
/// The weapon slots noted and put back (the three of the weapon wheel).
const SLOTS: usize = 3;
/// Reserved key in config\weapon_wrist.json for symmetric Global Firearm Grip Trim.
const GLOBAL_KEY: &str = "_global";

type Item = [u64; 2];
const NONE: Item = [0, 0];

/// Stored per-weapon 6-DOF grip alignment:
/// `bone_pyr`: legacy bone-local `[p, y, r]` degrees (compatible with `weapon_wrist_defaults.json`).
/// `offset_mm`: gun-local 3D grip offset `[+X side, +Y forward, +Z up]` in millimetres.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct GripEntry {
    bone_pyr: [f32; 3],
    offset_mm: [f32; 3],
}

impl GripEntry {
    fn from_bone(bone_pyr: [f32; 3]) -> Self {
        Self { bone_pyr, offset_mm: [0.0; 3] }
    }
    fn offset_m(self) -> [f32; 3] {
        [self.offset_mm[0] * 0.001, self.offset_mm[1] * 0.001, self.offset_mm[2] * 0.001]
    }
    fn is_zero_offset(self) -> bool {
        self.offset_mm.iter().all(|v| v.abs() < 0.05)
    }
    fn gun_pyr(self) -> [f32; 3] {
        cvr_rig::vrik::weapon_wrist::bone_to_gun_deg(self.bone_pyr)
    }
    fn with_gun_pyr(gun_pyr: [f32; 3], offset_mm: [f32; 3]) -> Self {
        let bp = cvr_rig::vrik::weapon_wrist::gun_to_bone_deg(gun_pyr);
        Self {
            bone_pyr: [bp[0].clamp(-RANGE, RANGE), bp[1].clamp(-RANGE, RANGE), bp[2].clamp(-RANGE, RANGE)],
            offset_mm: [
                offset_mm[0].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                offset_mm[1].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                offset_mm[2].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
            ],
        }
    }
}

/// Global symmetric firearm trim in gun-local space: `[pitch_deg, yaw_deg, roll_deg]` + `[side_mm, fwd_mm, up_mm]`.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct GlobalTrim {
    rot_deg: [f32; 3],
    offset_mm: [f32; 3],
}

impl GlobalTrim {
    fn is_zero(self) -> bool {
        self.rot_deg.iter().all(|v| v.abs() < 0.05) && self.offset_mm.iter().all(|v| v.abs() < 0.05)
    }
    fn offset_m(self) -> [f32; 3] {
        [self.offset_mm[0] * 0.001, self.offset_mm[1] * 0.001, self.offset_mm[2] * 0.001]
    }
}

/// One weapon model of the list.
#[derive(Clone)]
struct Model {
    /// The model's key: its base appearance preset.
    key: String,
    /// Its kind (the item type without "Wea_").
    kind: String,
    /// The name shown: the drawn record's own, localized.
    name: String,
    /// The record drawn when it is picked, its name, its display name's key and how well it suits.
    record: u64,
    record_name: String,
    name_key: u64,
    score: i32,
}

#[derive(Default)]
struct Catalog {
    built: bool,
    total: u32,
    /// The weapon records' ids, read once from the TweakDB's records by type.
    ids: Vec<u64>,
    cursor: u32,
    models: BTreeMap<String, Model>,
    /// The models in the list's order: by kind, then by name.
    order: Vec<String>,
}

/// The weapons the list drew: the weapon slots and the weapon in hand at the first pick, the copies given.
struct Session {
    slots: [Item; SLOTS],
    drawn: Item,
    given: Vec<Item>,
}

/// Putting the weapons back, a step at a time: the weapon put away, the slots equipped again, the copies taken back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Restore {
    Holster,
    Slots,
    Finish,
}

struct State {
    loaded: bool,
    turns: BTreeMap<String, GripEntry>,
    global: GlobalTrim,
    /// Primary drawn weapon: entity hash, model key, record name, whether firearm (ranged), draw timestamp.
    entity: Option<u64>,
    key: Option<String>,
    record: Option<String>,
    is_firearm: bool,
    draw_clock: f64,
    align_logged: bool,
    /// Live barrel-axis deviation from canonical ergonomic aim `[pitch_deg, yaw_deg, roll_deg]` (0 = dead-on).
    live_barrel_err: [f32; 3],
    live_barrel_target: [f32; 3],
    live_barrel_ok: bool,
    /// Dual-wield left-hand weapon tracking.
    left_entity: Option<u64>,
    left_key: Option<String>,
    left_record: Option<String>,
    left_is_firearm: bool,
    left_live_barrel_err: [f32; 3],
    left_live_barrel_target: [f32; 3],
    left_live_barrel_ok: bool,
    /// When dual-wielding two weapons, whether the VR overlay edits the left-hand weapon (`true`) or right (`false`).
    ui_edit_left: bool,
    /// Last published handedness (`cvr_anim_weapon_in_left_hand`).
    last_left_handed: bool,
    /// Pending one-shot auto-align request from UI (runs on game thread where `GetMuzzleSlotWorldTransform` lives).
    want_auto_align: bool,
    dirty: bool,
    since_change: f64,
    /// The list (made on the game thread when the window asks for it), the window's filter.
    catalog: Catalog,
    want_catalog: bool,
    filter: String,
    /// A record picked in the window, drawn by the next game frame; what happened last.
    pick: Option<u64>,
    status: String,
    session: Option<Session>,
    restore: Option<(Restore, f64)>,
    clock: f64,
}
static STATE: Mutex<State> = Mutex::new(State {
    loaded: false,
    turns: BTreeMap::new(),
    global: GlobalTrim { rot_deg: [0.0; 3], offset_mm: [0.0; 3] },
    entity: None,
    key: None,
    record: None,
    is_firearm: false,
    draw_clock: 0.0,
    align_logged: false,
    live_barrel_err: [0.0; 3],
    live_barrel_target: [-16.5, 0.0, 0.0],
    live_barrel_ok: false,
    left_entity: None,
    left_key: None,
    left_record: None,
    left_is_firearm: false,
    left_live_barrel_err: [0.0; 3],
    left_live_barrel_target: [-16.5, 0.0, 0.0],
    left_live_barrel_ok: false,
    ui_edit_left: false,
    last_left_handed: false,
    want_auto_align: false,
    dirty: false,
    since_change: 0.0,
    catalog: Catalog { built: false, total: 0, ids: Vec::new(), cursor: 0, models: BTreeMap::new(), order: Vec::new() },
    want_catalog: false,
    filter: String::new(),
    pick: None,
    status: String::new(),
    session: None,
    restore: None,
    clock: 0.0,
});

#[cfg(not(test))]
extern "C" {
    fn cvr_xr_controller_profile() -> u32;
}
#[cfg(test)]
unsafe fn cvr_xr_controller_profile() -> u32 {
    0
}

fn path() -> std::path::PathBuf {
    cvr_host::paths::file(cvr_host::paths::Folder::Config, "weapon_wrist.json")
}

/// Parse a {"model": [p, y, r] | [p, y, r, sx, fy, uz], "_global": [gp, gy, gr, sx, fy, uz]} object.
fn parse_config(json: &serde_json::Value) -> (BTreeMap<String, GripEntry>, GlobalTrim) {
    let mut out = BTreeMap::new();
    let mut global = GlobalTrim::default();
    if let Some(map) = json.as_object() {
        for (k, v) in map {
            let a: Vec<f32> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect()).unwrap_or_default();
            if !a.iter().all(|x| x.is_finite()) {
                continue;
            }
            if k == GLOBAL_KEY {
                if a.len() == 3 || a.len() == 6 {
                    global.rot_deg = [a[0].clamp(-45.0, 45.0), a[1].clamp(-45.0, 45.0), a[2].clamp(-45.0, 45.0)];
                    if a.len() == 6 {
                        global.offset_mm = [
                            a[3].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                            a[4].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                            a[5].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                        ];
                    }
                }
                continue;
            }
            if a.len() == 3 {
                out.insert(
                    k.clone(),
                    GripEntry::from_bone([a[0].clamp(-RANGE, RANGE), a[1].clamp(-RANGE, RANGE), a[2].clamp(-RANGE, RANGE)]),
                );
            } else if a.len() == 6 {
                out.insert(
                    k.clone(),
                    GripEntry {
                        bone_pyr: [a[0].clamp(-RANGE, RANGE), a[1].clamp(-RANGE, RANGE), a[2].clamp(-RANGE, RANGE)],
                        offset_mm: [
                            a[3].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                            a[4].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                            a[5].clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
                        ],
                    },
                );
            }
        }
    }
    (out, global)
}

/// The built-in turns (`weapon_wrist_defaults.json`).
fn defaults() -> &'static BTreeMap<String, GripEntry> {
    static DEFAULTS: std::sync::OnceLock<BTreeMap<String, GripEntry>> = std::sync::OnceLock::new();
    DEFAULTS.get_or_init(|| {
        parse_config(&serde_json::from_str(include_str!("weapon_wrist_defaults.json")).unwrap_or(serde_json::Value::Null)).0
    })
}

/// Token-based canonical family fallback into `weapon_wrist_defaults.json` so missing base presets and
/// iconic / Phantom Liberty appearance names inherit their weapon family's tuned grip instead of `[0, 0, 0]`.
pub(crate) fn fallback_preset_for(key: &str, record: Option<&str>) -> Option<&'static str> {
    // Check model key first, then record name (strict priority so iconic names don't confuse unrelated families).
    let candidates: [&str; 2] = [key, record.unwrap_or("")];
    const FAMILY_PRESETS: &[(&[&str], &str)] = &[
        // Handguns
        (&["tamayura", "nue", "chingona", "death_and_taxes", "maiko"], "Preset_Nue_Default"),
        (&["liberty", "plan_b", "kongou", "pride", "seraph", "dex", "yorinobu"], "Preset_Liberty_Rogue"),
        (&["unity", "her_majesty", "cheetah"], "Preset_V_Unity"),
        (&["lexington", "dying_night", "wilson", "rook"], "Preset_Base_Lexington"),
        (&["omaha", "lizzie", "chao"], "Preset_Omaha_Default"),
        (&["kenshin", "chaos", "appa", "yukimura", "skippy", "genjiroh"], "Preset_Kenshin_Default"),
        (&["kappa", "crimestopper"], "Preset_Kappa_Default"),
        (&["ticon", "pariah", "reed"], "Preset_Ticon_Default"),
        (&["grit", "catahoula"], "Preset_Grit_Default"),
        (&["silverhand", "malorian"], "Preset_Silverhand_3516"),
        (&["slaughtomatic"], "Preset_Base_Slaughtomatic"),
        // Revolvers
        (&["overture", "crash", "archangel", "amnesty", "rosco", "mancinella", "ol_reliable"], "Preset_Overture_Default"),
        (&["nova", "doom_doom"], "Preset_Nova_Default"),
        (&["quasar", "gris_gris"], "Preset_Quasar_Default"),
        (&["burya", "comrade", "laika"], "Preset_Burya_Default"),
        (&["metel", "bald_eagle", "taigan"], "Preset_Metel_Default"),
        // Assault / Precision / Sniper rifles
        (&["ajax", "moron_labe", "pit_bull"], "Preset_Ajax_Default"),
        (&["copperhead", "psalm"], "Preset_Base_Copperhead"),
        (&["masamune", "prejudice"], "Preset_Base_Masamune"),
        (&["umbra", "carmen"], "Preset_Umbra_Default"),
        (&["sidewinder", "divided"], "Preset_Sidewinder_Default"),
        (&["kyubi", "hawk", "chinook"], "Preset_Kyubi_Default"),
        (&["hercules"], "Preset_Hercules_Default"),
        (&["achilles", "widow_maker"], "Preset_Achilles_Default"),
        (&["sor22"], "Preset_Sor22_Default"),
        (&["kolac", "hypercritical"], "Preset_Kolac_Default"),
        (&["grad", "overwatch", "o_five", "sparky"], "Preset_Grad_Default"),
        (&["nekomata", "breakthrough", "fox"], "Preset_Nekomata_Default"),
        (&["ashura", "yasha"], "Preset_Ashura_Default"),
        (&["rasetsu", "tech_sniper"], "Preset_Tech_Sniper_Rifle_Default"),
        (&["osprey"], "Preset_Osprey_Default"),
        // SMGs & Special
        (&["saratoga", "fenrir", "problem_solver"], "Preset_Saratoga_Default"),
        (&["pulsar", "buzzsaw", "borg4a", "erebus", "hauntedgun"], "Preset_Pulsar_Default"),
        (&["shingen"], "Preset_Shingen_Default"),
        (&["dian", "yinglong"], "Preset_Dian_Default"),
        (&["guillotine"], "Preset_Guillotine_Default"),
        (&["warden", "pizdets"], "Preset_Warden_Default"),
        (&["senkoh", "raiju"], "Preset_Senkoh_Default"),
        (&["authority"], "Preset_Authority_Default"),
        // Shotguns
        (&["tactician", "headsman", "bloody_maria"], "Preset_Tactician_Default"),
        (&["carnage", "guts", "mox"], "Preset_Carnage_Default"),
        (&["crusher", "amstaff"], "Preset_Crusher_Default"),
        (&["igla", "sovereign"], "Preset_Igla_Default"),
        (&["testera", "dezerter"], "Preset_Testera_Default"),
        (&["satara", "order"], "Preset_Satara_Default"),
        (&["palica"], "Preset_Palica_Default"),
        (&["zhuo", "ba_xing"], "Preset_Zhuo_Default"),
        (&["pozhar", "alabai"], "Preset_Pozhar_Default"),
        // LMGs / HMGs
        (&["defender", "wild_dog"], "Preset_Defender_Default"),
        (&["ma70"], "Preset_MA70_Default"),
        (&["hmg"], "Preset_HMG_Default"),
        // Melee
        (&["katana", "satori", "scalpel", "tsumetogi", "cocktail", "jinchu", "byakko", "errata", "black_unicorn", "gwynbleidd"], "Preset_Katana_Default"),
        (&["tanto", "nehan"], "Preset_Tanto_Default"),
        (&["kukri"], "Preset_Kukri_Default"),
        (&["machete", "razor", "volkodav"], "Preset_Machete_Default"),
        (&["tomahawk", "agaou"], "Preset_Tomahawk_Default"),
        (&["chainsword", "cut_o_matic"], "Preset_Chainsword_Default"),
        (&["axe", "fanged"], "Preset_Fanged_Axe_Default"),
        (&["knife", "stinger", "blue_fang", "headhunter", "fang"], "Preset_Knife_Default"),
        (&["baseball_bat", "gold_plated", "baby_boomer"], "Preset_Baseball_Bat_Default"),
        (&["hammer", "sasquatch"], "Preset_Hammer_Default"),
        (&["kanabo"], "Preset_Kanabo_Default"),
        (&["baton", "tinker_bell", "murphy"], "Preset_Baton_Alpha"),
        (&["crowbar"], "Preset_Crowbar_Default"),
        (&["iron_pipe"], "Preset_Iron_Pipe_Default"),
        (&["tire_iron"], "Preset_Tire_Iron_Default"),
        (&["shovel"], "Preset_Shovel_Caretaker"),
        (&["dildo", "sir_john", "bfc"], "Preset_Dildo_Stout"),
        (&["cane"], "Preset_Cane_Fingers"),
        (&["cattle_prod"], "Preset_Cattle_Prod_Default"),
    ];
    for text in candidates {
        if text.is_empty() {
            continue;
        }
        let lower = text.to_ascii_lowercase();
        for &(tokens, preset) in FAMILY_PRESETS {
            if tokens.iter().any(|tok| lower.contains(tok)) {
                return Some(preset);
            }
        }
    }
    None
}

/// A model's built-in default (exact preset match, then canonical family fallback, then zero).
fn default_of_with_record(key: &str, record: Option<&str>) -> GripEntry {
    if let Some(&e) = defaults().get(key) {
        return e;
    }
    if let Some(preset) = fallback_preset_for(key, record) {
        if let Some(&e) = defaults().get(preset) {
            return e;
        }
    }
    GripEntry::default()
}

fn default_of(key: &str) -> GripEntry {
    default_of_with_record(key, None)
}

fn load(s: &mut State) {
    if s.loaded {
        return;
    }
    s.loaded = true;
    s.turns = defaults().clone();
    let (own, global) = match std::fs::read_to_string(path()) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(json) => parse_config(&json),
            Err(_) => {
                log!("[weapon-wrist] config\\weapon_wrist.json is not JSON: kept aside, not read\n");
                (BTreeMap::new(), GlobalTrim::default())
            }
        },
        Err(_) => (BTreeMap::new(), GlobalTrim::default()),
    };
    s.global = global;
    let changed = own.iter().filter(|(k, t)| **t != default_of(k)).count();
    if changed != own.len() {
        s.dirty = true;
        s.since_change = 0.0;
    }
    s.turns.extend(own);
    cvr_rig::vrik::weapon_wrist::set_global_trim(s.global.rot_deg, s.global.offset_m());
    log!(
        "[weapon-wrist] {} built-in wrist turn(s), {changed} of the player's own, global_trim={:?}\n",
        defaults().len(),
        s.global
    );
}

fn save(s: &mut State) {
    if !s.dirty {
        return;
    }
    s.dirty = false;
    let mut map: serde_json::Map<String, serde_json::Value> = s
        .turns
        .iter()
        .filter(|(k, t)| **t != default_of(k))
        .map(|(k, t)| {
            let val = if t.is_zero_offset() {
                serde_json::json!([round(t.bone_pyr[0]), round(t.bone_pyr[1]), round(t.bone_pyr[2])])
            } else {
                serde_json::json!([
                    round(t.bone_pyr[0]),
                    round(t.bone_pyr[1]),
                    round(t.bone_pyr[2]),
                    round(t.offset_mm[0]),
                    round(t.offset_mm[1]),
                    round(t.offset_mm[2]),
                ])
            };
            (k.clone(), val)
        })
        .collect();
    if !s.global.is_zero() {
        map.insert(
            GLOBAL_KEY.to_string(),
            serde_json::json!([
                round(s.global.rot_deg[0]),
                round(s.global.rot_deg[1]),
                round(s.global.rot_deg[2]),
                round(s.global.offset_mm[0]),
                round(s.global.offset_mm[1]),
                round(s.global.offset_mm[2]),
            ]),
        );
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_default();
    match std::fs::write(path(), text) {
        Ok(()) => log!("[weapon-wrist] config\\weapon_wrist.json written\n"),
        Err(e) => log!("[weapon-wrist] config\\weapon_wrist.json not written: {e}\n"),
    }
}

fn round(v: f32) -> f64 {
    (f64::from(v) * 10.0).round() / 10.0
}

fn lookup_entry(s: &State, key: &str, record: Option<&str>) -> GripEntry {
    s.turns.get(key).copied().unwrap_or_else(|| default_of_with_record(key, record))
}

fn publish(s: &State) {
    cvr_rig::vrik::weapon_wrist::set_global_trim(s.global.rot_deg, s.global.offset_m());
    // Publish physical right hand (`side=1`) and physical left hand (`side=0`) independently so dual wield
    // (including mixed pairs or temporarily empty right slot) always applies both per-weapon and global grip trim.
    let pure_single_lh = s.last_left_handed && s.left_key.is_none();
    if pure_single_lh {
        if let Some(key) = &s.key {
            let e = lookup_entry(s, key, s.record.as_deref());
            cvr_rig::vrik::weapon_wrist::set_hand(0, true, s.is_firearm, e.bone_pyr, e.offset_m());
        } else {
            cvr_rig::vrik::weapon_wrist::set_hand(0, false, false, [0.0; 3], [0.0; 3]);
        }
        cvr_rig::vrik::weapon_wrist::set_hand(1, false, false, [0.0; 3], [0.0; 3]);
    } else {
        if let Some(key) = &s.key {
            let e = lookup_entry(s, key, s.record.as_deref());
            cvr_rig::vrik::weapon_wrist::set_hand(1, true, s.is_firearm, e.bone_pyr, e.offset_m());
        } else {
            cvr_rig::vrik::weapon_wrist::set_hand(1, false, false, [0.0; 3], [0.0; 3]);
        }
        if let Some(lkey) = &s.left_key {
            let e = lookup_entry(s, lkey, s.left_record.as_deref());
            cvr_rig::vrik::weapon_wrist::set_hand(0, true, s.left_is_firearm, e.bone_pyr, e.offset_m());
        } else {
            cvr_rig::vrik::weapon_wrist::set_hand(0, false, false, [0.0; 3], [0.0; 3]);
        }
    }
}

/// Which hand the in-headset VR Overlay is currently editing (`true` = left hand, `false` = right/primary).
fn ui_target_left(s: &State) -> bool {
    if s.left_key.is_some() && s.key.is_none() {
        true
    } else if s.key.is_some() && s.left_key.is_some() {
        s.ui_edit_left
    } else {
        false
    }
}

// ---------------------------------------------------------------- live barrel-axis measurement (VR PoseMatchingMode.Controller)

fn qconj_f32(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}
fn qmul_f32(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
fn qrot_f32(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [
        v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
        v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
        v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
    ]
}

/// Canonical firearm barrel orientation `[pitch_deg, yaw_deg, roll_deg]` relative to `bare_gun_world`
/// (derived from real Quest/Touch controller physics + VR ±5 deg ergonomic inward yaw and verified
/// across tuned Unity/Nue/Lexington/Shingen/Grad baselines):
///   - Pitch = -16.5 deg (places barrel at -69 - 16.5 = -85.5 deg below OpenXR fist grip -Z, matching VR)
///   - Yaw   = +5.0 deg for 1H pistols/revolvers (inward ergonomic angle), 0.0 deg for 2H rifles/SMGs/shotguns
///   - Roll  = 0.0 deg (level sights)
fn canonical_barrel_target(item: &Item) -> [f32; 3] {
    let is_one_hand = if valid(item) {
        let r = weapon_record(item[0]);
        let kind = name_text(ret_u64(rt::call(&rt::obj(&r, "ItemType", &[]), "Name", &[])));
        matches!(kind.as_str(), "Wea_Handgun" | "Wea_Revolver")
    } else {
        false
    };
    [-16.5, if is_one_hand { 5.0 } else { 0.0 }, 0.0]
}

/// Measure the weapon's live muzzle orientation `[pitch_deg, yaw_deg, roll_deg]` relative to the player's bare
/// hand gun frame (`bare_gun_world`). Completely hardware-independent (identical on Quest, Index, Simulator).
fn measure_barrel_vs_bare(wpn: &Handle, side: usize) -> Option<[f32; 3]> {
    if wpn.is_null() {
        return None;
    }
    let bare = cvr_rig::vrik::weapon_wrist::bare_gun_world(side)?;
    #[repr(C)]
    struct WorldTransform([u32; 8]);
    // SAFETY: live WeaponObject on main thread.
    let f = unsafe { crate::script_call::find_function(wpn.instance, "GetMuzzleSlotWorldTransform", 0) }?;
    let mut xf = WorldTransform([0; 8]);
    if !unsafe { crate::script_call::invoke_into(wpn.instance, f, &[], (&mut xf as *mut WorldTransform).cast()) } {
        return None;
    }
    let mq = [4, 5, 6, 7].map(|i| f32::from_bits(xf.0[i]));
    let n2 = mq[0] * mq[0] + mq[1] * mq[1] + mq[2] * mq[2] + mq[3] * mq[3];
    if !n2.is_finite() || n2 < 0.5 {
        return None;
    }
    let rel = qmul_f32(qconj_f32(bare), mq);
    let fwd = qrot_f32(rel, [0.0, 1.0, 0.0]);
    let up = qrot_f32(rel, [0.0, 0.0, 1.0]);
    let right = qrot_f32(rel, [1.0, 0.0, 0.0]);
    let pitch = fwd[2].atan2(fwd[0].hypot(fwd[1])).to_degrees();
    let yaw = (-fwd[0]).atan2(fwd[1]).to_degrees();
    let roll = (-right[2]).atan2(up[2]).to_degrees();
    if pitch.is_finite() && yaw.is_finite() && roll.is_finite() {
        Some([pitch, yaw, roll])
    } else {
        None
    }
}

// ---------------------------------------------------------------- the game's side
fn ret_u64(o: Option<Owned>) -> u64 {
    // SAFETY: an 8-byte result read as such.
    o.filter(|o| o.ty().size() == 8).map_or(0, |o| unsafe { *(o.as_ptr() as *const u64) })
}
fn ret_item(o: Option<Owned>) -> Item {
    // SAFETY: an ItemID result (16 bytes).
    o.filter(|o| o.ty().size() == 16).map_or(NONE, |o| unsafe { *(o.as_ptr() as *const Item) })
}
fn ret_bool(o: Option<Owned>) -> bool {
    o.is_some_and(|o| Val::of(&o).bool())
}
fn valid(i: &Item) -> bool {
    i[0] != 0
}
/// ItemID equality: the record, the seed and the counter.
fn same(a: &Item, b: &Item) -> bool {
    a[0] == b[0] && (a[1] & 0xFFFF_FFFF_FFFF) == (b[1] & 0xFFFF_FFFF_FFFF)
}
fn ip(i: &Item) -> A<'_> {
    A::P(i.as_ptr().cast())
}
fn name_text(hash: u64) -> String {
    let t = CName(hash).text().to_string();
    if t == "None" {
        String::new()
    } else {
        t
    }
}
/// The game's text for a localization key (a display name's CName), by GetLocalizedTextByKey.
fn localized(key: u64) -> Option<String> {
    if key == 0 {
        return None;
    }
    let f = red4ext_abi::rtti::RttiSystem::get()?.get_function(CName::hashed("GetLocalizedTextByKey"))?;
    // SAFETY: the global function with its CName by value; its String result read while it is held.
    let r = unsafe { crate::script_call::invoke_owned(core::ptr::null_mut(), &f.base, &[Value::U64(key)]) }?;
    if r.ty().name().text() != "String" {
        return None;
    }
    // SAFETY: a String result.
    let t = unsafe { (*(r.as_ptr() as *const red4ext_abi::cstring::CString)).as_str().to_string() };
    (!t.is_empty()).then_some(t)
}
fn weapon_record(id: u64) -> Handle {
    rt::static_obj("TweakDBInterface", "GetWeaponItemRecord", &[A::Name(id)])
}
/// The weapon model a record belongs to (its base appearance preset); none for a record without one.
fn model_of(record: &Handle) -> Option<String> {
    let key = name_text(ret_u64(rt::call(record, "AppearanceResourceName", &[])));
    (!key.is_empty()).then_some(key)
}
fn is_ranged_weapon(wpn: &Handle, item: &Item) -> bool {
    if valid(item)
        && rt::static_call("WeaponObject", "IsRanged", &[ip(item)]).is_some_and(|o| Val::of(&o).bool())
    {
        return true;
    }
    !wpn.is_null() && super::menu_rt::b(wpn, "IsRanged", &[])
}
fn equipment() -> Handle {
    rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[A::Name(CName::hashed("EquipmentSystem").0)])
}
fn queue(req: &Handle, pl: &Handle) {
    super::menu_main::set_handle_prop(req, "owner", pl);
    rt::call(&equipment(), "QueueRequest", &[A::H(req)]);
}
fn set_item(req: &Handle, field: &str, item: &Item) {
    if let Some(f) = rt::field(req, field) {
        // SAFETY: an ItemID field, assigned from an ItemID of the same type.
        unsafe { f.ty.assign(f.ptr, item.as_ptr().cast()) };
    }
}
fn slot_item(pl: &Handle, index: usize) -> Item {
    let area = rt::enum_value("gamedataEquipmentArea", "Weapon");
    ret_item(rt::call(&equipment(), "GetItemInEquipSlot", &[A::H(pl), A::N(area), A::N(index as f64)]))
}
fn draw(pl: &Handle, item: &Item) {
    let req = super::lobby_ink::new("DrawItemRequest");
    if req.is_null() {
        return;
    }
    set_item(&req, "itemID", item);
    queue(&req, pl);
}
fn in_hand(wpn: &Handle) -> Item {
    if wpn.is_null() {
        return NONE;
    }
    // SAFETY: the weapon, held.
    unsafe { crate::script_call::method::<Item>(wpn.instance, "GetItemID", &[]) }.unwrap_or(NONE)
}
fn entity_hash(wpn: &Handle) -> Option<u64> {
    if wpn.is_null() {
        return None;
    }
    // SAFETY: live GameObject on main thread.
    unsafe { crate::script_call::method::<u64>(wpn.instance, "GetEntityID", &[]) }.filter(|&h| h != 0)
}

/// TweakDBInterface.GetRecord of a record's id.
fn record_by_id(id: u64) -> Handle {
    let values = [Value::U64(id)];
    crate::script_call::static_function_for("TweakDBInterface", "GetRecord", &values)
        // SAFETY: a static returning a handle (no context).
        .and_then(|f| unsafe { crate::script_call::invoke_handle(core::ptr::null_mut(), f, &values) })
        .unwrap_or_else(Handle::null)
}

/// The list made a few dozen records a frame.
fn catalog_step(c: &mut Catalog) {
    if c.total == 0 {
        let db = red4ext_abi::tweakdb::get();
        c.ids = match crate::script_call::class_any("gamedataWeaponItem_Record") {
            // SAFETY: the live TweakDB and a record class.
            Some(class) if !db.is_null() => unsafe {
                red4ext_abi::tweakdb::record_ids_of_type(db, (class as *const red4ext_abi::rtti::Class).cast())
            },
            _ => Vec::new(),
        };
        c.total = c.ids.len() as u32;
        if c.total == 0 {
            c.built = true;
            log!("[weapon-wrist] the game has no weapon records to list\n");
            return;
        }
    }
    let tag = |r: &Handle, t: &str| ret_bool(rt::call(r, "TagsContains", &[A::Name(CName::hashed(t).0)]));
    let end = (c.cursor + RECORDS_PER_FRAME).min(c.total);
    for i in c.cursor..end {
        let r = record_by_id(c.ids[i as usize]);
        if r.is_null() {
            continue;
        }
        let id = ret_u64(rt::call(&r, "GetID", &[]));
        let Some(name) = super::weapon::tdbid_name(id) else { continue };
        if !name.starts_with("Items.") || name.starts_with("Items.Base_") {
            continue;
        }
        let kind = name_text(ret_u64(rt::call(&rt::obj(&r, "ItemType", &[]), "Name", &[])));
        let Some(kind) = kind.strip_prefix("Wea_") else { continue };
        if matches!(kind, "Fists" | "VehicleMissileLauncher" | "VehiclePowerWeapon") {
            continue;
        }
        if tag(&r, "HideInUI") || tag(&r, "IgnoreInventory") || tag(&r, "Left_Hand") {
            continue;
        }
        let Some(key) = model_of(&r) else { continue };
        let mut score = 0;
        if name.starts_with("Items.Preset_") {
            score += 4;
        }
        if name.ends_with("_Default") {
            score += 8;
        }
        if !tag(&r, "IconicWeapon") {
            score += 2;
        }
        if name.contains("Hard_") || name.contains("Craftable") {
            score -= 6;
        }
        let better = c.models.get(&key).is_none_or(|m| score > m.score || score == m.score && name.len() < m.record_name.len());
        if better {
            let name_key = ret_u64(rt::call(&r, "DisplayName", &[]));
            c.models.insert(
                key.clone(),
                Model { key, kind: kind.to_string(), name: String::new(), record: id, record_name: name, name_key, score },
            );
        }
    }
    c.cursor = end;
    if c.cursor >= c.total {
        for m in c.models.values_mut() {
            m.name = localized(m.name_key).unwrap_or_else(|| m.record_name.trim_start_matches("Items.").to_string());
        }
        let mut seen: BTreeMap<String, u32> = BTreeMap::new();
        for m in c.models.values() {
            *seen.entry(m.name.clone()).or_default() += 1;
        }
        for m in c.models.values_mut() {
            if seen.get(&m.name).copied().unwrap_or(0) > 1 {
                m.name = format!("{} ({})", m.name, m.record_name.trim_start_matches("Items.").trim_start_matches("Preset_"));
            }
        }
        let mut order: Vec<&Model> = c.models.values().collect();
        order.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        c.order = order.iter().map(|m| m.key.clone()).collect();
        c.built = true;
        log!("[weapon-wrist] the weapon list: {} models from {} weapon records\n", c.models.len(), c.total);
    }
}

/// A model picked: its record in the hand -- the player's own copy, or one given for the test.
fn pick(s: &mut State, pl: &Handle, wpn: &Handle, record: u64) {
    let label = s.catalog.models.values().find(|m| m.record == record).map_or_else(|| format!("{record:#x}"), |m| m.name.clone());
    if s.restore.is_some() {
        s.status = String::from("Your weapons are being put back: pick again in a moment.");
        return;
    }
    let ts = super::belt::transactions();
    if s.session.is_none() {
        let slots = core::array::from_fn(|i| slot_item(pl, i));
        s.session = Some(Session { slots, drawn: in_hand(wpn), given: Vec::new() });
        log!("[weapon-wrist] the weapon slots noted before the list's first draw\n");
    }
    let data = rt::obj(&ts, "GetItemDataByTDBID", &[A::H(pl), A::Name(record)]);
    let own = if data.is_null() { NONE } else { ret_item(rt::call(&data, "GetID", &[])) };
    let item = if valid(&own) {
        own
    } else {
        let id = ret_item(rt::static_call("ItemID", "FromTDBID", &[A::Name(record)]));
        if !valid(&id) || !ret_bool(rt::call(&ts, "GiveItem", &[A::H(pl), ip(&id), A::N(1.0)])) {
            s.status = format!("{label}: the game did not give it");
            log!("[weapon-wrist] {label}: GiveItem refused\n");
            return;
        }
        if let Some(session) = &mut s.session {
            session.given.push(id);
        }
        id
    };
    draw(pl, &item);
    s.status = format!("{label}: drawn{}", if valid(&own) { " (your own)" } else { " (given for the test)" });
    log!("[weapon-wrist] {label} drawn from the list ({})\n", if valid(&own) { "the player's own" } else { "given" });
}

/// Putting the weapons back, one step a call.
fn restore_step(s: &mut State, pl: &Handle) {
    let Some((step, since)) = s.restore else { return };
    let Some(session) = &s.session else {
        s.restore = None;
        return;
    };
    let t = s.clock;
    match step {
        Restore::Holster => {
            super::holster::equip_request(pl, "UnequipWeapon");
            s.restore = Some((Restore::Slots, t));
        }
        Restore::Slots if t - since > 1.2 => {
            for (i, want) in session.slots.iter().enumerate() {
                let now = slot_item(pl, i);
                if same(&now, want) {
                    continue;
                }
                if valid(want) {
                    let req = super::lobby_ink::new("GameplayEquipRequest");
                    set_item(&req, "itemID", want);
                    super::menu_rt::hset(&req, "slotIndex", i as f64);
                    queue(&req, pl);
                } else {
                    let req = super::lobby_ink::new("UnequipRequest");
                    super::menu_main::set_enum_prop(&req, "areaType", "gamedataEquipmentArea", "Weapon");
                    super::menu_rt::hset(&req, "slotIndex", i as f64);
                    queue(&req, pl);
                }
            }
            s.restore = Some((Restore::Finish, t));
        }
        Restore::Finish if t - since > 0.8 => {
            let ts = super::belt::transactions();
            let kept: Vec<Item> = (0..SLOTS).map(|i| slot_item(pl, i)).collect();
            let mut taken = 0;
            for id in &session.given {
                if kept.iter().any(|k| same(k, id)) {
                    continue;
                }
                if ret_bool(rt::call(&ts, "RemoveItem", &[A::H(pl), ip(id), A::N(1.0)])) {
                    taken += 1;
                }
            }
            if valid(&session.drawn) {
                draw(pl, &session.drawn);
            } else {
                super::holster::equip_request(pl, "UnequipWeapon");
            }
            s.status = format!("Your weapon slots are as they were; {taken} weapon(s) given for the test taken back.");
            log!("[weapon-wrist] the weapons put back: the slots equipped again, {taken} copy(ies) taken back\n");
            s.session = None;
            s.restore = None;
        }
        _ => {}
    }
}

/// The weapon frame, every frame with a player: the player, the weapon in hand (`wpn` null for none) and its entity's
/// hash. Tracks primary hand AND dual-wield left hand, plus measures live barrel alignment against `bare_gun_world`.
pub(super) fn frame(pl: &Handle, wpn: &Handle, _entity: Option<u64>, dt: f64) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *g;
    load(s);
    s.clock += dt;
    if s.want_catalog && !s.catalog.built {
        catalog_step(&mut s.catalog);
    }
    if let Some(record) = s.pick.take() {
        pick(s, pl, wpn, record);
    }
    restore_step(s, pl);

    // SAFETY: reads VRIK handedness flag.
    let left_handed = unsafe { cvr_rig::vrik::weapon_arm::cvr_anim_weapon_in_left_hand() };
    let mut need_publish = left_handed != s.last_left_handed;
    s.last_left_handed = left_handed;

    // Track physical Right (`AttachmentSlots.WeaponRight`) and Left (`AttachmentSlots.WeaponLeft`) weapons
    // independently, retrying unresolved `GetItemID` on spawn races so dual-wield left never gets stuck inactive!
    let ts = super::belt::transactions();
    let slot_wpn = |slot_name: &str| -> Handle {
        if ts.is_null() {
            return Handle::null();
        }
        let sid = red4ext_abi::tweakdbid::from_name(slot_name);
        let raw = rt::obj(&ts, "GetItemInSlot", &[A::H(pl), A::Name(sid)]);
        if super::menu_rt::is_a(&raw, "WeaponObject") { raw } else { Handle::null() }
    };
    let right_slot_wpn = slot_wpn("AttachmentSlots.WeaponRight");
    let left_slot_wpn = slot_wpn("AttachmentSlots.WeaponLeft");
    let (right_wpn, left_wpn) = if !right_slot_wpn.is_null() || !left_slot_wpn.is_null() {
        (right_slot_wpn, left_slot_wpn)
    } else {
        (wpn.clone(), Handle::null())
    };
    let right_ent = entity_hash(&right_wpn);
    let left_ent = entity_hash(&left_wpn).filter(|&h| Some(h) != right_ent);

    if s.entity != right_ent || (right_ent.is_some() && s.key.is_none()) {
        let changed_ent = s.entity != right_ent;
        s.entity = right_ent;
        if changed_ent {
            s.draw_clock = s.clock;
            s.align_logged = false;
            s.live_barrel_ok = false;
        }
        let item = in_hand(&right_wpn);
        s.is_firearm = is_ranged_weapon(&right_wpn, &item);
        s.live_barrel_target = canonical_barrel_target(&item);
        if !right_wpn.is_null() && !valid(&item) {
            crate::audit::once(crate::audit::key(&[0x5757, 1]), || "weapon wrist: the weapon's GetItemID did not answer".to_string());
        }
        s.record = valid(&item).then(|| super::weapon::tdbid_name(item[0]).unwrap_or_else(|| format!("TDBID:{:010X}", item[0] & 0xFF_FFFF_FFFF)));
        s.key = if valid(&item) { model_of(&weapon_record(item[0])).or_else(|| s.record.clone()) } else { None };
        if let (Some(k), Some(r)) = (&s.key, &s.record) {
            if k != r && s.turns.get(k).is_none_or(|t| *t == default_of_with_record(k, Some(r))) {
                if let Some(t) = s.turns.remove(r) {
                    s.turns.insert(k.clone(), t);
                    s.dirty = true;
                    s.since_change = 0.0;
                    log!("[weapon-wrist] {r}'s turn now its model's, {k}\n");
                }
            }
        }
        need_publish = true;
        if let Some(k) = &s.key {
            let e = lookup_entry(s, k, s.record.as_deref());
            let gp = e.gun_pyr();
            let fb = if defaults().contains_key(k) { "exact" } else { fallback_preset_for(k, s.record.as_deref()).unwrap_or("none") };
            log!(
                "[weapon-wrist] right {k} (fb={fb}, ranged={}): gun=[p:{:.1} y:{:.1} r:{:.1}] off_mm={:.0?}\n",
                s.is_firearm,
                gp[0],
                gp[1],
                gp[2],
                e.offset_mm
            );
        }
    }

    if s.left_entity != left_ent || (left_ent.is_some() && s.left_key.is_none()) {
        let changed_ent = s.left_entity != left_ent;
        s.left_entity = left_ent;
        if changed_ent {
            s.left_live_barrel_ok = false;
        }
        if left_ent.is_some() {
            let litem = in_hand(&left_wpn);
            s.left_is_firearm = is_ranged_weapon(&left_wpn, &litem);
            s.left_live_barrel_target = canonical_barrel_target(&litem);
            s.left_record = valid(&litem).then(|| super::weapon::tdbid_name(litem[0]).unwrap_or_else(|| format!("TDBID:{:010X}", litem[0] & 0xFF_FFFF_FFFF)));
            s.left_key = if valid(&litem) { model_of(&weapon_record(litem[0])).or_else(|| s.left_record.clone()) } else { None };
            if let (Some(k), Some(r)) = (&s.left_key, &s.left_record) {
                if k != r && s.turns.get(k).is_none_or(|t| *t == default_of_with_record(k, Some(r))) {
                    if let Some(t) = s.turns.remove(r) {
                        s.turns.insert(k.clone(), t);
                        s.dirty = true;
                        s.since_change = 0.0;
                    }
                }
            }
            if let Some(lk) = &s.left_key {
                let e = lookup_entry(s, lk, s.left_record.as_deref());
                let gp = e.gun_pyr();
                let fb = if defaults().contains_key(lk) { "exact" } else { fallback_preset_for(lk, s.left_record.as_deref()).unwrap_or("none") };
                log!(
                    "[weapon-wrist] left {lk} (fb={fb}, ranged={}): gun=[p:{:.1} y:{:.1} r:{:.1}] off_mm={:.0?}\n",
                    s.left_is_firearm,
                    gp[0],
                    gp[1],
                    gp[2],
                    e.offset_mm
                );
            }
        } else {
            s.left_is_firearm = false;
            s.left_record = None;
            s.left_key = None;
            s.left_live_barrel_ok = false;
        }
        need_publish = true;
    }

    if need_publish {
        publish(s);
    }

    // Measure live barrel alignment relative to bare hand for BOTH right (side 1) and left (side 0) firearms.
    let right_side = if s.last_left_handed && s.left_key.is_none() { 0 } else { 1 };
    if s.is_firearm && !right_wpn.is_null() {
        if let Some(bare_rel) = measure_barrel_vs_bare(&right_wpn, right_side) {
            let sign = if right_side == 0 { -1.0 } else { 1.0 };
            let tgt = [s.live_barrel_target[0], s.live_barrel_target[1] * sign, s.live_barrel_target[2] * sign];
            let err = [bare_rel[0] - tgt[0], bare_rel[1] - tgt[1], bare_rel[2] - tgt[2]];
            s.live_barrel_err = err;
            s.live_barrel_ok = true;
            if !s.align_logged && (s.clock - s.draw_clock) >= 0.55 {
                s.align_logged = true;
                if let Some(k) = &s.key {
                    let e = lookup_entry(s, k, s.record.as_deref());
                    let gp = e.gun_pyr();
                    log!(
                        "[weapon-wrist-align] {k} gun=[p:{:.1} y:{:.1} r:{:.1}] bare_rel=[p:{:.1} y:{:.1} r:{:.1}] err=[p:{:+.1} y:{:+.1} r:{:+.1}]\n",
                        gp[0], gp[1], gp[2], bare_rel[0], bare_rel[1], bare_rel[2], err[0], err[1], err[2]
                    );
                }
            }
        }
    } else {
        s.live_barrel_ok = false;
    }
    if s.left_is_firearm && !left_wpn.is_null() {
        if let Some(bare_rel) = measure_barrel_vs_bare(&left_wpn, 0) {
            let tgt = [s.left_live_barrel_target[0], -s.left_live_barrel_target[1], -s.left_live_barrel_target[2]];
            let err = [bare_rel[0] - tgt[0], bare_rel[1] - tgt[1], bare_rel[2] - tgt[2]];
            s.left_live_barrel_err = err;
            s.left_live_barrel_ok = true;
        }
    } else {
        s.left_live_barrel_ok = false;
    }

    if s.want_auto_align {
        s.want_auto_align = false;
        let edit_left = ui_target_left(s);
        let (key_opt, rec_opt, ok, err, sign) = if edit_left {
            (s.left_key.clone(), s.left_record.clone(), s.left_live_barrel_ok, s.left_live_barrel_err, -1.0f32)
        } else {
            let sign = if right_side == 0 { -1.0 } else { 1.0 };
            (s.key.clone(), s.record.clone(), s.live_barrel_ok, s.live_barrel_err, sign)
        };
        if ok {
            if let Some(k) = key_opt {
                let cur = lookup_entry(s, &k, rec_opt.as_deref());
                let gp = cur.gun_pyr();
                let new_gp = [
                    ((gp[0] - err[0]) * 10.0).round() / 10.0,
                    ((gp[1] - err[1] * sign) * 10.0).round() / 10.0,
                    ((gp[2] - err[2] * sign) * 10.0).round() / 10.0,
                ];
                let next = GripEntry::with_gun_pyr(new_gp, cur.offset_mm);
                s.turns.insert(k.clone(), next);
                s.dirty = true;
                s.since_change = 0.0;
                publish(s);
                s.status = format!("Auto-aligned {k}: pitch {:.1} yaw {:.1} roll {:.1}", new_gp[0], new_gp[1], new_gp[2]);
                log!("[weapon-wrist] auto-aligned {} {k}: err={:.1?} -> gun={:.1?}\n", if edit_left { "left" } else { "right" }, err, new_gp);
            }
        }
    }

    if s.dirty {
        s.since_change += dt;
        if s.since_change >= SAVE_AFTER {
            save(s);
        }
    }
}

/// The windows closed: a change is written now.
pub(super) fn closed() {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    save(&mut g);
}

// ---------------------------------------------------------------- C-ABI bridge for in-headset VR Overlay (OverlayPanels.cpp)

/// Populate current weapon grip & global firearm trim state for the in-headset VR Overlay.
/// - `out_weapon[6]`: `[gun_pitch_deg, gun_yaw_deg, gun_roll_deg, side_mm, fwd_mm, up_mm]`
/// - `out_global[6]`: `[pitch_deg, yaw_deg, roll_deg, side_mm, fwd_mm, up_mm]`
/// - `out_live_err[3]`: live barrel angle `[pitch_deg, yaw_deg, roll_deg]` vs bare hand
/// - `out_flags[4]`: `[has_weapon, is_firearm, live_err_valid, controller_profile_id]`
#[no_mangle]
pub unsafe extern "C" fn cvr_weapon_grip_ui_get(
    out_name: *mut core::ffi::c_char,
    name_cap: usize,
    out_weapon: *mut f32,
    out_global: *mut f32,
    out_live_err: *mut f32,
    out_flags: *mut i32,
) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *g;
    load(s);
    let edit_left = ui_target_left(s);
    let (active_key, active_rec, active_firearm, active_err, active_err_ok) = if edit_left {
        (s.left_key.as_deref(), s.left_record.as_deref(), s.left_is_firearm, s.left_live_barrel_err, s.left_live_barrel_ok)
    } else {
        (s.key.as_deref(), s.record.as_deref(), s.is_firearm, s.live_barrel_err, s.live_barrel_ok)
    };
    let has_both = s.key.is_some() && s.left_key.is_some();
    // SAFETY: caller provides valid output buffers matching documented capacities.
    unsafe {
        if !out_name.is_null() && name_cap > 0 {
            let label = match active_key {
                Some(k) if has_both => format!("{} [{}]", shown(s, k), if edit_left { "L" } else { "R" }),
                Some(k) => shown(s, k),
                None => "No weapon drawn".to_string(),
            };
            let bytes = label.as_bytes();
            let n = bytes.len().min(name_cap - 1);
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_name.cast(), n);
            *out_name.add(n) = 0;
        }
        if !out_weapon.is_null() {
            let e = active_key.map(|k| lookup_entry(s, k, active_rec)).unwrap_or_default();
            let gp = e.gun_pyr();
            let vals = [gp[0], gp[1], gp[2], e.offset_mm[0], e.offset_mm[1], e.offset_mm[2]];
            core::ptr::copy_nonoverlapping(vals.as_ptr(), out_weapon, 6);
        }
        if !out_global.is_null() {
            let vals = [
                s.global.rot_deg[0],
                s.global.rot_deg[1],
                s.global.rot_deg[2],
                s.global.offset_mm[0],
                s.global.offset_mm[1],
                s.global.offset_mm[2],
            ];
            core::ptr::copy_nonoverlapping(vals.as_ptr(), out_global, 6);
        }
        if !out_live_err.is_null() {
            core::ptr::copy_nonoverlapping(active_err.as_ptr(), out_live_err, 3);
        }
        if !out_flags.is_null() {
            let flags = [
                i32::from(active_key.is_some()),
                i32::from(active_firearm) | (i32::from(has_both) << 1) | (i32::from(edit_left) << 2),
                i32::from(active_err_ok),
                cvr_xr_controller_profile() as i32,
            ];
            core::ptr::copy_nonoverlapping(flags.as_ptr(), out_flags, 4);
        }
    }
}

#[no_mangle]
pub extern "C" fn cvr_weapon_grip_ui_set_weapon(gun_pitch: f32, gun_yaw: f32, gun_roll: f32, side_mm: f32, fwd_mm: f32, up_mm: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *g;
    load(s);
    let key = if ui_target_left(s) { s.left_key.clone() } else { s.key.clone() };
    let Some(key) = key else { return };
    let entry = GripEntry::with_gun_pyr(
        [(gun_pitch * 10.0).round() / 10.0, (gun_yaw * 10.0).round() / 10.0, (gun_roll * 10.0).round() / 10.0],
        [(side_mm * 10.0).round() / 10.0, (fwd_mm * 10.0).round() / 10.0, (up_mm * 10.0).round() / 10.0],
    );
    s.turns.insert(key, entry);
    s.dirty = true;
    s.since_change = 0.0;
    publish(s);
}

#[no_mangle]
pub extern "C" fn cvr_weapon_grip_ui_set_global(pitch: f32, yaw: f32, roll: f32, side_mm: f32, fwd_mm: f32, up_mm: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *g;
    load(s);
    s.global = GlobalTrim {
        rot_deg: [
            ((pitch * 10.0).round() / 10.0).clamp(-45.0, 45.0),
            ((yaw * 10.0).round() / 10.0).clamp(-45.0, 45.0),
            ((roll * 10.0).round() / 10.0).clamp(-45.0, 45.0),
        ],
        offset_mm: [
            ((side_mm * 10.0).round() / 10.0).clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
            ((fwd_mm * 10.0).round() / 10.0).clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
            ((up_mm * 10.0).round() / 10.0).clamp(-OFF_RANGE_MM, OFF_RANGE_MM),
        ],
    };
    s.dirty = true;
    s.since_change = 0.0;
    publish(s);
}

/// Actions from the in-headset VR Overlay:
/// 1 = Auto-Align Barrel, 2 = Reset Current Weapon, 3 = Reset Global Trim, 4 = Save Now, 5 = Switch Dual-Wield Hand.
#[no_mangle]
pub extern "C" fn cvr_weapon_grip_ui_action(action: i32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *g;
    load(s);
    match action {
        1 => {
            s.want_auto_align = true;
        }
        2 => {
            let (key, rec) = if ui_target_left(s) {
                (s.left_key.clone(), s.left_record.clone())
            } else {
                (s.key.clone(), s.record.clone())
            };
            if let Some(key) = key {
                let def = default_of_with_record(&key, rec.as_deref());
                s.turns.insert(key, def);
                s.dirty = true;
                s.since_change = 0.0;
                publish(s);
            }
        }
        3 => {
            s.global = GlobalTrim::default();
            s.dirty = true;
            s.since_change = 0.0;
            publish(s);
        }
        4 => {
            s.dirty = true;
            save(s);
        }
        5 => {
            s.ui_edit_left = !s.ui_edit_left;
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- the dev window

fn row_step(label: &str, id: &str, v: &mut f32, range: f32, step: f32, fmt: &std::ffi::CStr, width: f32) -> bool {
    use cvr_render::imgui;
    let mut changed = false;
    let c = |s: &str| std::ffi::CString::new(s).unwrap_or_default();
    imgui::push_id_str(&c(id));
    imgui::push_button_repeat(true);
    if imgui::button(c"-", [0.0, 0.0]) {
        *v -= step;
        changed = true;
    }
    imgui::same_line(0.0, -1.0);
    imgui::set_next_item_width(width);
    if imgui::slider_float(c"##v", v, -range, range, fmt, 0) {
        changed = true;
    }
    imgui::same_line(0.0, -1.0);
    if imgui::button(c"+", [0.0, 0.0]) {
        *v += step;
        changed = true;
    }
    imgui::pop_button_repeat();
    imgui::same_line(0.0, -1.0);
    imgui::text_unformatted(&c(label));
    imgui::pop_id();
    if changed {
        *v = ((*v * 10.0).round() / 10.0).clamp(-range, range);
    }
    changed
}

const SIZE: [f32; 2] = [0.29, 0.68];

fn shown(s: &State, key: &str) -> String {
    s.catalog.models.get(key).map_or_else(|| key.to_string(), |m| m.name.clone())
}

/// The window, on the render thread while the overlay is open.
pub(super) fn dev_window(frame: [f32; 2]) {
    super::dev_windows::window("VR weapon grip", [0.69, 0.04], SIZE, frame, || {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let s = &mut *g;
        load(s);
        s.want_catalog = true;
        let font = cvr_render::imgui::font_size();
        let width = (cvr_render::imgui::content_region_avail()[0] - font * 10.0).max(font * 7.0);
        if let Some(key) = s.key.clone() {
            super::dev_windows::text(&format!("{}  ({key})", shown(s, &key)));
            if s.live_barrel_ok {
                super::dev_windows::text(&format!(
                    "Barrel vs hand: pitch {:+.1}  yaw {:+.1}  roll {:+.1} deg",
                    s.live_barrel_err[0], s.live_barrel_err[1], s.live_barrel_err[2]
                ));
            }
            let cur = lookup_entry(s, &key, s.record.as_deref());
            let mut gp = cur.gun_pyr();
            let mut off = cur.offset_mm;
            let mut changed = false;
            changed |= row_step("Gun Pitch", "gp", &mut gp[0], RANGE, STEP, c"%.1f deg", width);
            changed |= row_step("Gun Yaw", "gy", &mut gp[1], RANGE, STEP, c"%.1f deg", width);
            changed |= row_step("Gun Roll", "gr", &mut gp[2], RANGE, STEP, c"%.1f deg", width);
            changed |= row_step("Grip Side", "gx", &mut off[0], OFF_RANGE_MM, OFF_STEP_MM, c"%.0f mm", width);
            changed |= row_step("Grip Fwd", "gf", &mut off[1], OFF_RANGE_MM, OFF_STEP_MM, c"%.0f mm", width);
            changed |= row_step("Grip Up", "gu", &mut off[2], OFF_RANGE_MM, OFF_STEP_MM, c"%.0f mm", width);
            if s.live_barrel_ok && super::dev_windows::button("Auto-Align Barrel") {
                s.want_auto_align = true;
            }
            if s.live_barrel_ok {
                super::dev_windows::same_line();
            }
            if super::dev_windows::button("Reset this weapon") {
                let def = default_of_with_record(&key, s.record.as_deref());
                gp = def.gun_pyr();
                off = def.offset_mm;
                changed = true;
            }
            if changed {
                s.turns.insert(key, GripEntry::with_gun_pyr(gp, off));
                s.dirty = true;
                s.since_change = 0.0;
                publish(s);
            }
        } else {
            super::dev_windows::wrapped("Pick a weapon below (or draw one): adjust Gun Pitch / Yaw / Roll and 3D Grip Offset in gun-local axes.");
        }
        super::dev_windows::separator();
        super::dev_windows::text("Global Firearm Grip Trim (all firearms, L/R symmetric):");
        let mut g_changed = false;
        g_changed |= row_step("Global Pitch", "glp", &mut s.global.rot_deg[0], 45.0, STEP, c"%.1f deg", width);
        g_changed |= row_step("Global Yaw", "gly", &mut s.global.rot_deg[1], 45.0, STEP, c"%.1f deg", width);
        g_changed |= row_step("Global Fwd", "glf", &mut s.global.offset_mm[1], OFF_RANGE_MM, OFF_STEP_MM, c"%.0f mm", width);
        g_changed |= row_step("Global Up", "glu", &mut s.global.offset_mm[2], OFF_RANGE_MM, OFF_STEP_MM, c"%.0f mm", width);
        if super::dev_windows::button("Reset Global Trim") {
            s.global = GlobalTrim::default();
            g_changed = true;
        }
        if g_changed {
            s.dirty = true;
            s.since_change = 0.0;
            publish(s);
        }
        weapon_list(s);
        others(s);
    });
}

fn weapon_list(s: &mut State) {
    use cvr_render::imgui;
    super::dev_windows::separator();
    if !s.catalog.built {
        let (done, total) = (s.catalog.cursor, s.catalog.total);
        super::dev_windows::text(&format!("Reading the game's weapons... {done} / {total}"));
        return;
    }
    super::dev_windows::text(&format!("Weapons ({} models): pick one to hold it", s.catalog.order.len()));
    imgui::set_next_item_width(imgui::content_region_avail()[0]);
    super::dev_windows::input("##filter", &mut s.filter, 48);
    let filter = s.filter.trim().to_lowercase();
    let below = imgui::frame_height() * if s.session.is_some() { 2.6 } else { 1.4 };
    imgui::begin_child(c"##weapons", [0.0, -below], 1, 0);
    let mut picked = None;
    let mut kind = String::new();
    let mut open = true;
    for key in &s.catalog.order {
        let Some(m) = s.catalog.models.get(key) else { continue };
        if !filter.is_empty() {
            let hay = format!("{} {} {} {}", m.name, m.key, m.record_name, m.kind).to_lowercase();
            if !hay.contains(&filter) {
                continue;
            }
        } else if m.kind != kind {
            if !kind.is_empty() && open {
                imgui::tree_pop();
            }
            kind = m.kind.clone();
            open = imgui::tree_node(&std::ffi::CString::new(kind.clone()).unwrap_or_default());
        }
        if filter.is_empty() && !open {
            continue;
        }
        let e = lookup_entry(s, key, Some(&m.record_name));
        let gp = e.gun_pyr();
        let any = gp.iter().any(|v| *v != 0.0) || !e.is_zero_offset();
        let label = if any {
            format!("{}   [{:.1} {:.1} {:.1}]##{}", m.name, gp[0], gp[1], gp[2], m.key)
        } else {
            format!("{}##{}", m.name, m.key)
        };
        let held = s.key.as_deref() == Some(key.as_str());
        let c = std::ffi::CString::new(label.replace('\0', "")).unwrap_or_default();
        if imgui::selectable(c.as_ptr(), held, 0, [0.0, 0.0]) {
            picked = Some(m.record);
        }
    }
    if filter.is_empty() && !kind.is_empty() && open {
        imgui::tree_pop();
    }
    imgui::end_child();
    if let Some(record) = picked {
        s.pick = Some(record);
    }
    if !s.status.is_empty() {
        super::dev_windows::text(&s.status);
    }
    if let Some(session) = &s.session {
        let label = format!("Put my weapons back ({} given for the test)", session.given.len());
        if s.restore.is_none() && super::dev_windows::button(&label) {
            s.restore = Some((Restore::Holster, s.clock));
            s.status = String::from("Putting your weapons back...");
        }
    }
}

fn others(s: &mut State) {
    let others: Vec<(String, GripEntry)> = s
        .turns
        .iter()
        .filter(|(k, t)| Some(*k) != s.key.as_ref() && **t != default_of(k))
        .map(|(k, t)| (k.clone(), *t))
        .collect();
    if others.is_empty() {
        return;
    }
    super::dev_windows::separator();
    let mut reset = None;
    super::dev_windows::tree(&format!("Other weapons changed from defaults ({})", others.len()), || {
        for (k, t) in &others {
            let gp = t.gun_pyr();
            super::dev_windows::text(&format!("{}: pitch {:.1}, yaw {:.1}, roll {:.1}", shown(s, k), gp[0], gp[1], gp[2]));
            super::dev_windows::same_line();
            if super::dev_windows::small(&format!("Reset##{k}")) {
                reset = Some(k.clone());
            }
        }
    });
    if let Some(k) = reset {
        s.turns.insert(k.clone(), default_of(&k));
        s.dirty = true;
        s.since_change = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_presets_and_iconics_resolve_via_family_fallback() {
        for (key, rec, expected_preset) in [
            ("Preset_Tamayura_Default", None, "Preset_Nue_Default"),
            ("Preset_Liberty_Default", None, "Preset_Liberty_Rogue"),
            ("Preset_Liberty_Dex", None, "Preset_Liberty_Rogue"),
            ("Preset_Chao_Default", None, "Preset_Omaha_Default"),
            ("Preset_Yukimura_Default", None, "Preset_Kenshin_Default"),
            ("Preset_Rasetsu_Default", None, "Preset_Tech_Sniper_Rifle_Default"),
            ("Preset_Borg4a_HauntedGun", Some("Items.Preset_Borg4a_HauntedGun"), "Preset_Pulsar_Default"),
            ("Preset_Overture_River", None, "Preset_Overture_Default"),
            ("Preset_Ticon_Reed", None, "Preset_Ticon_Default"),
        ] {
            assert_eq!(fallback_preset_for(key, rec), Some(expected_preset), "key={key}");
            let def = default_of_with_record(key, rec);
            assert!(
                def.bone_pyr.iter().any(|&v| v != 0.0),
                "expected non-zero fallback grip for {key}, got {def:?}"
            );
        }
    }

    #[test]
    fn parse_supports_legacy_3_float_and_new_6_dof_plus_global() {
        let j = serde_json::json!({
            "Preset_V_Unity": [6.0, -4.0, 8.0],
            "Preset_Nue_Default": [5.0, -4.0, 7.0, 2.0, -10.0, 5.0],
            "_global": [3.5, -1.0, 0.0, 0.0, 8.0, -4.0]
        });
        let (map, glob) = parse_config(&j);
        assert_eq!(map["Preset_V_Unity"].bone_pyr, [6.0, -4.0, 8.0]);
        assert_eq!(map["Preset_V_Unity"].offset_mm, [0.0, 0.0, 0.0]);
        assert_eq!(map["Preset_Nue_Default"].offset_mm, [2.0, -10.0, 5.0]);
        assert_eq!(glob.rot_deg, [3.5, -1.0, 0.0]);
        assert_eq!(glob.offset_mm, [0.0, 8.0, -4.0]);
    }
}
