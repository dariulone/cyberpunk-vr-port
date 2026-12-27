//! mods/cet/CyberpunkVRPort_Weapon's weapon frame (the mod's updateWeapon; the tracked combat -- arm cyberware, ordinary
//! melee swings, the physical throw -- stays the Lua host's for now), with a player, every frame:
//! - the hand-over (carryTick): right grip with the left grip held hands a long gun to the left hand (WeaponLeft, its
//!   slot entry set to where the gun was against PropLeft's frame, the item object and the weapon plane passed); right
//!   grip again within the plugin's reach takes it back; an empty left slot left displaced is reset (re-checked every
//!   2 s once clean). Not with two guns, an arm implant, a pistol, or left-handed;
//! - the aim instrument and the weapon-aim hooks installed once, 3 s in (InstallVRProvInstrument, InstallWeaponAimHook);
//! - the muzzle (SetVRMuzzleQuat, SetVRMuzzlePos) and where its line hits the static world (SetVRAimHit);
//! - the recoil profile per drawn weapon (SetVRWeaponName/Kick/Class: the family from the record and its friendlyName,
//!   the game's peak kick table, the class from itemType, melee by the game's own predicate) and the camera kick
//!   removed at the weapon (Multiplier 0 on the item's stats object, one set per object); the same for the left gun
//!   (SetVRLeftWeaponKick), and the guns that may be drawn into the left hand prepared while holstered (every 0.5 s);
//! - handedness: a change of the setting puts the weapon away and draws it again into the other hand; a loaded save's
//!   weapon is restored into the hand the controls use (watched for 120 s after the attach: VRWeaponAttached);
//! - the draw sound (VREquipSound) on a new weapon entity, the camera zoom (SetVRZoomLevel);
//! - the blade guard: IsBlocking / IsDeflecting stat modifiers on the player while a melee blade is held outside the
//!   forward thrust cone (a parry window of 0.25 s on entry); taken off otherwise and at the shutdown.
use crate::script_call::{call_handle, call_native, invoke, invoke_handle, method, static_function, Value};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use red4ext_abi::tweakdbid::from_name as tdbid;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const GUARD_THRUST_DOT: f64 = 0.50;
const GUARD_PARRY_WINDOW: f64 = 0.25;
const CAMERA_KICK_SCALE: f32 = 0.0;
const RECOIL_STATS: [&str; 10] = [
    "RecoilKickMin",
    "RecoilKickMax",
    "RecoilKickMinADS",
    "RecoilKickMaxADS",
    "RecoilAngle",
    "RecoilAngleADS",
    "RecoilCycleSize",
    "RecoilCycleSizeADS",
    "RecoilDriftRandomRangeMin",
    "RecoilDriftRandomRangeMax",
];
/// Moderate flat-screen per-shot reticle spread bloom in VR while keeping attachment/mod spread modifiers clearly felt
/// (base mechanical MOA & shotgun pellet spread stay at 1.0x).
const VR_BLOOM_SCALE: f32 = 0.65;
const SPREAD_BLOOM_STATS: [&str; 4] = ["SpreadChangePerShot", "SpreadAdsChangePerShot", "SpreadAdsMaxX", "SpreadAdsMaxY"];
/// CP2077 2.51 inlined `RecoilManager::GetTotalOffset` into `sub_14245EA60` at `exe+0x245EB12`:
/// `subss xmm3, xmm1; subss xmm5, xmm2` (`F3 0F 5C D9 F3 0F 5C EA`, 8 bytes), which subtracts the recoil offset
/// directly from player camera angles. NOPing those 8 bytes when `CAMERA_KICK_SCALE == 0.0` prevents left-hand
/// dual-wield weapons from kicking the VR camera while leaving bullet spread, hitscan, animations, and VR hand recoil
/// untouched.
const RECOIL_CAM_OFFSET_PATCH_RVA: usize = 0x245_EB12;
const RECOIL_CAM_OFFSET_ORIG: [u8; 8] = [0xF3, 0x0F, 0x5C, 0xD9, 0xF3, 0x0F, 0x5C, 0xEA];
static RECOIL_CAM_HOOK_DONE: AtomicBool = AtomicBool::new(false);

fn ensure_recoil_cam_hook() {
    if CAMERA_KICK_SCALE != 0.0
        || RECOIL_CAM_HOOK_DONE.swap(true, Ordering::AcqRel)
        || !cvr_engine::game_build::supported()
    {
        return;
    }
    let exe = cvr_engine::code::image_base();
    if exe == 0 {
        return;
    }
    let site = exe + RECOIL_CAM_OFFSET_PATCH_RVA;
    let mut got = [0u8; 8];
    if !cvr_engine::code::read_bytes(site, &mut got) || got != RECOIL_CAM_OFFSET_ORIG {
        log!("[CyberpunkVRPort_Weapon] native camera-recoil patch skipped (signature mismatch @rva:{RECOIL_CAM_OFFSET_PATCH_RVA:#x})\n");
        return;
    }
    // SAFETY: verified 8-byte `subss xmm3, xmm1; subss xmm5, xmm2` in sub_14245EA60.
    if unsafe { cvr_engine::trampoline::patch_bytes(site, &[0x90; 8]) } {
        log!("[CyberpunkVRPort_Weapon] installed native camera-recoil suppression patch @rva:{RECOIL_CAM_OFFSET_PATCH_RVA:#x}\n");
    } else {
        log!("[CyberpunkVRPort_Weapon] native camera-recoil patch failed @rva:{RECOIL_CAM_OFFSET_PATCH_RVA:#x}\n");
    }
}

/// Pre-zero camera recoil stats on a newly spawned item before `GameplayEquipRequest` attaches it to `WeaponLeft`/`WeaponRight`.
pub(super) fn pre_zero_camera_kick(p: &Handle, item: [u64; 2]) {
    if p.is_null() {
        return;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(|| State { left_prep_clock: 0.5, left_checked_at: -10.0, guard_parry_until: -1.0, ..Default::default() });
    let _ = zero_camera_kick_item(s, p, item, None, None);
}
const RESTORE_WATCH: f64 = 120.0;
const RESTORE_SETTLE: f64 = 1.5;
const REHAND_WAIT: f64 = 3.0;
const CARRY_BACK_DIST_NOTE: f64 = 0.18; // the plugin answers the reach (xr_carry_radius); kept for the record
const PLANE_WEAPON: u64 = 2;
/// The game's peak camera kick per weapon family (TweakDB's max RecoilKickMax across the family),
/// plus all Phantom Liberty / iconic families so longest-match always wins over shorter substrings (e.g. `tamayura` over `nue`).
const RECOIL_KICK_BY_FAMILY: &[(&str, f64)] = &[
    ("achilles", 2.0), ("ajax", 1.3), ("ashura", 1.0), ("buck", 8.0), ("burya", 9.0), ("carnage", 12.0), ("chao", 0.4),
    ("copperhead", 0.9), ("cpo", 4.0), ("crusher", 5.6), ("defender", 0.466), ("dian", 0.24), ("erebus", 0.9), ("grad", 8.0),
    ("grit", 1.1), ("guillotine", 0.65), ("hercules", 1.1), ("hmg", 0.8), ("igla", 8.0), ("kappa", 0.24), ("kenshin", 0.8),
    ("kolac", 3.8), ("kyubi", 1.4), ("lexington", 0.56), ("liberty", 2.0), ("ma70", 0.6), ("masamune", 1.2), ("metel", 4.5),
    ("nekomata", 7.2), ("nova", 3.5), ("nowaki", 1.1), ("nue", 3.2), ("omaha", 2.8), ("osprey", 6.5), ("overture", 4.0), ("palica", 5.6),
    ("pozhar", 5.4), ("pulsar", 0.85), ("quasar", 1.2), ("rasetsu", 7.0), ("rocketlauncher", 15.0), ("saratoga", 0.6),
    ("satara", 9.6), ("senkoh", 0.8), ("shigure", 0.55), ("shingen", 0.28), ("sidewinder", 0.56), ("silverhand", 1.9), ("slaughtomatic", 1.3),
    ("sor22", 3.5), ("tactician", 11.0), ("tamayura", 2.6), ("testera", 10.4), ("ticon", 0.70), ("umbra", 1.05), ("unity", 2.25),
    ("warden", 0.75), ("yukimura", 0.7), ("zhuo", 2.8),
];
/// Felt recoil where the game's number came back wrong in the headset.
const RECOIL_KICK_OVERRIDE: [(&str, f64); 1] = [("unity", 0.87)];
/// Hold names for weapons the kick table does not name (the two-hand hold & VR ballistics lookup use this name).
const HOLD_NAMES: [&str; 31] = [
    "ticon", "tamayura", "osprey", "rasetsu", "hercules", "warden", "grit", "erebus", "katana", "machete", "kukri", "knife", "tanto",
    "tomahawk", "chainsword", "axe", "baton", "sledgehammer", "hammer", "kanabo", "crowbar", "pipe_wrench", "iron_pipe",
    "tire_iron", "bat", "wrench", "pipe", "mantis", "monowire", "gorilla", "projectilelauncher",
];

/// The player attached (VRWeaponAttached): the loaded save's weapon is watched for.
static ATTACHED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct State {
    installed: bool,
    install_timer: f64,
    recoil_killed: Option<u64>,
    kick_mods: HashMap<u64, Vec<Handle>>,
    /// The drawn weapon's stats object the camera kick was taken off, read back every half second (kick_watch).
    kick_target: Option<[u64; 2]>,
    kick_watch_clock: f64,
    /// Weapons whose kick came back once already (said once each).
    kick_back_seen: std::collections::HashSet<u64>,
    last_class: i32,
    left_killed: Option<u64>,
    left_prep_clock: f64,
    equip_init: bool,
    equip_id: Option<u64>,
    equip_loop_family: Option<super::melee::MeleeLoopFamily>,
    guard_clock: f64,
    guard_parry_until: f64,
    guard_was_on: bool,
    guard_block: Handle,
    guard_parry: Handle,
    melee_for: Option<u64>,
    melee_was: bool,
    melee_tdbid: u64,
    melee_slot_exempt: bool,
    kind_for: Option<u64>,
    kind: i32,
    handed_was: Option<bool>,
    rehand_left: Option<f64>,
    restore_watch: Option<f64>,
    restore_held: f64,
    carry_on: bool,
    carry_item: Option<[u64; 2]>,
    carry_rgrip_was: bool,
    left_clean: bool,
    left_checked_at: f64,
    clock: f64,
    reported_muzzle: bool,
    reported_hit: bool,
    /// The weapon in hand's one-handed and supported spring accents (hand_kick.rs), the hand-pose smoothing the accent
    /// blends over, and the blend toward the supported one (0 one hand, 1 two).
    active_solo: Option<f64>,
    active_supported: Option<f64>,
    support_time: f64,
    support_blend: f64,
    /// The smart-gun answer for the drawn weapon entity (only an answer is remembered: a weapon just drawn can have no
    /// record yet).
    smart_key: Option<u64>,
    smart_is: bool,
    /// Cached Q306 `Items.BlackwallForce` state for the drawn weapon entity or `EquipmentSystem` active slot.
    blackwall_for: Option<u64>,
    blackwall_was: bool,
    blackwall_checked_at: f64,
    /// The camera zoom last sent (SetVRZoomLevel), None after the player went.
    zoom_sent: Option<f32>,
}
// SAFETY: the handles are made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

type R<T> = Result<T, String>;
fn m<T: crate::script_call::Ret>(o: &Handle, name: &str, values: &[Value]) -> R<T> {
    if o.is_null() {
        return Err(format!("{name}: no object"));
    }
    // SAFETY: the caller's live object, held.
    unsafe { method::<T>(o.instance, name, values) }.ok_or_else(|| format!("{name} failed"))
}
fn h(o: &Handle, name: &str, values: &[Value]) -> Handle {
    if o.is_null() {
        return Handle::null();
    }
    // SAFETY: as above.
    unsafe { call_handle(o.instance, name, values) }.unwrap_or_else(Handle::null)
}
fn native<T: crate::script_call::Ret>(name: &str, values: &[Value]) -> Option<T> {
    // SAFETY: one of the plugin's own natives, called as the script VM calls it.
    unsafe { call_native::<T>(name, values) }
}
fn stat_static<T: crate::script_call::Ret>(class: &str, name: &str, values: &[Value]) -> R<T> {
    let f = crate::script_call::static_function_for(class, name, values).ok_or_else(|| format!("no {class}.{name}"))?;
    // SAFETY: a static function (no context).
    unsafe { invoke::<T>(core::ptr::null_mut(), f, values) }.ok_or_else(|| format!("{class}.{name} failed"))
}
fn static_handle(class: &str, name: &str, values: &[Value]) -> Handle {
    // SAFETY: a static function (no context).
    crate::script_call::static_function_for(class, name, values).and_then(|f| unsafe { invoke_handle(core::ptr::null_mut(), f, values) }).unwrap_or_else(Handle::null)
}
fn shared(i: i32) -> f32 {
    // SAFETY: the shared block's read.
    unsafe { cvr_rig::vrik::provider::shared_slot(i) }
}
fn player() -> Handle {
    let mut p = Handle::null();
    // SAFETY: GetPlayer(GameInstance) into a handle of ours.
    unsafe { crate::anim_lookup::get_player(&mut p) };
    p
}
/// The player's active weapon: the frame's one answer (mechanics.rs frame_active_weapon), null when it failed.
fn active_weapon(p: &Handle) -> Handle {
    super::frame_active_weapon(p).unwrap_or_else(|_| Handle::null())
}
fn entity_hash(o: &Handle) -> Option<u64> {
    m::<u64>(o, "GetEntityID", &[]).ok()
}
fn enum_v(name: &str, member: &str) -> u64 {
    crate::script_call::enum_value(name, member).unwrap_or(0) as u64
}
/// A TweakDB flat's 8-byte value (a CName, a TweakDBID) by its raw TweakDBID.
pub(super) fn flat_u64_id(id: u64) -> Option<u64> {
    let db = red4ext_abi::tweakdb::get();
    if db.is_null() {
        return None;
    }
    // SAFETY: the database's own flat lookup: a FlatValue object, its value through its own GetValue (8 bytes: a
    // CName, a TweakDBID, a ResRef).
    unsafe {
        let flat = red4ext_abi::tweakdb::flat_value(db, id);
        if flat.is_null() {
            return None;
        }
        let v = red4ext_abi::tweakdb::flat_stack_value(flat);
        (!v.value.is_null()).then(|| *(v.value as *const u64))
    }
}
/// A TweakDB flat's 8-byte value derived directly from a base TweakDBID + property suffix (no string lookup needed).
pub(super) fn flat_u64_of(base: u64, suffix: &str) -> Option<u64> {
    flat_u64_id(red4ext_abi::tweakdbid::derive(base, suffix))
}
/// A TweakDB flat's 8-byte value (a CName, a TweakDBID) by its name.
pub(super) fn flat_u64(name: &str) -> Option<u64> {
    flat_u64_id(tdbid(name))
}
/// A record's name: one the plugin built an id from (tdb_names.rs: the port's own records + loaded kark), else
/// TDBID.ToStringDEBUG (the plugin's names, or Cyber Engine Tweaks' when it is installed), when the game knows it.
pub(super) fn tdbid_name(id: u64) -> Option<String> {
    if let Some(name) = crate::tdb_names::name_of(id) {
        return Some(name);
    }
    let why = |what: &'static str| {
        crate::audit::once(crate::audit::key(&[0x5444, CName::hashed(what).0]), || format!("TDBID.ToStringDEBUG: {what}"));
    };
    let Some(f) = static_function("TDBID", "ToStringDEBUG") else {
        why("no such static");
        return None;
    };
    // SAFETY: a static returning a String, kept while read.
    let Some(s) = (unsafe { crate::script_call::invoke_owned(core::ptr::null_mut(), f, &[Value::U64(id)]) }) else {
        why("the call did not run");
        return None;
    };
    // SAFETY: the String result.
    let text = unsafe { (*(s.as_ptr() as *const red4ext_abi::cstring::CString)).as_str().to_string() };
    if text.is_empty() {
        why("an empty name");
        return None;
    }
    // Reject CET's / debug unresolved fallback ("<TDBID:XXXXXXXX:XX>") so callers do not treat it as a record name.
    if text.starts_with("<TDBID:") || text.starts_with("<tdbid:") {
        return None;
    }
    Some(text)
}
fn log_probe(line: &str) {
    // Hitch audit #4: gate synchronous main-thread file open/write/close (60-235 ms Defender stall per draw!)
    // behind opt-in `CVR_RECOIL_PROBE` env var cached once.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("CVR_RECOIL_PROBE").is_some()) {
        return;
    }
    use std::io::Write;
    let path = cvr_host::paths::file(cvr_host::paths::Folder::Lua, "CyberpunkVRPort_Weapon\\recoil_probe.txt");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Iconic & Phantom Liberty preset aliases whose TweakDB record IDs do not contain their base family name.
/// Checked before generic substring matching so every iconic/sub-variant resolves to its true base weapon family
/// for two-handed grips (`two_hand.rs`), weapon recoil (`weapon_recoil.rs`), and the shooting range catalog.
const ICONIC_FAMILY_ALIASES: &[(&str, &str)] = &[
    // Revolvers
    ("preset_nue_arasaka_", "tamayura"),
    ("rosco", "overture"),
    ("archangel", "overture"),
    ("amnesty", "overture"),
    ("crash", "overture"),
    ("overture_river", "overture"),
    ("overture_kerry", "overture"),
    ("overture_cassidy", "overture"),
    ("mancinella", "nova"),
    ("ol_reliable", "nova"),
    ("doom_doom", "nova"),
    ("bald_eagle", "metel"),
    ("taigan", "metel"),
    ("catahoula", "metel"),
    ("laika", "burya"),
    ("comrade", "burya"),
    ("gris_gris", "quasar"),
    // Pistols
    ("her_majesty", "unity"),
    ("cheetah", "unity"),
    ("chingona", "nue"),
    ("death_and_taxes", "nue"),
    ("kongou", "liberty"),
    ("plan_b", "liberty"),
    ("pride", "liberty"),
    ("seraph", "liberty"),
    ("dying_night", "lexington"),
    ("rook", "lexington"),
    ("pariah", "ticon"),
    ("scorch", "ticon"),
    ("lizzie", "omaha"),
    ("chaos", "kenshin"),
    ("apparition", "kenshin"),
    ("genjiroh", "yukimura"),
    ("skippy", "yukimura"),
    ("crimestopper", "kappa"),
    ("ogou", "kappa"),
    // SMGs
    ("problem_solver", "saratoga"),
    ("fenrir", "saratoga"),
    ("buzzsaw", "pulsar"),
    ("yinglong", "dian"),
    ("pizdets", "warden"),
    ("chesapeake", "warden"),
    ("raiju", "senkoh"),
    ("cheshire", "guillotine"),
    ("borg4a", "erebus"),
    ("hauntedgun", "erebus"),
    ("midnight_borg", "erebus"),
    // Assault / Precision / Sniper / LMG
    ("moron_labe", "ajax"),
    ("pit_bull", "ajax"),
    ("psalm", "copperhead"),
    ("divided_we_stand", "sidewinder"),
    ("prejudice", "masamune"),
    ("carmen", "umbra"),
    ("hawk", "kyubi"),
    ("chinook", "kyubi"),
    ("widow_maker", "achilles"),
    ("hypercritical", "kolac"),
    ("grad_buck", "grad"),
    ("overwatch", "grad"),
    ("o_five", "grad"),
    ("sparky", "grad"),
    ("tech_sniper_rifle", "rasetsu"),
    ("yasha", "ashura"),
    ("breakthrough", "nekomata"),
    ("fox_hound", "nekomata"),
    ("wild_dog", "ma70"),
    // Shotguns
    ("headsman", "tactician"),
    ("bloody_maria", "tactician"),
    ("amstaff", "tactician"),
    ("sovereign", "igla"),
    ("dezerter", "testera"),
    ("guts", "carnage"),
    ("mox", "carnage"),
    ("order", "satara"),
    ("alabai", "pozhar"),
    ("ba_xing_chong", "zhuo"),
    // Melee iconics
    ("satori", "katana"),
    ("jinchu", "katana"),
    ("byakko", "katana"),
    ("scalpel", "katana"),
    ("cocktail_stick", "katana"),
    ("tsumeto", "katana"),
    ("errata", "katana"),
    ("gwynbleidd", "katana"),
    ("black_unicorn", "katana"),
    ("stinger", "knife"),
    ("blue_fang", "knife"),
    ("headhunter", "knife"),
    ("fang", "knife"),
    ("nehan", "tanto"),
    ("agaou", "axe"),
    ("caretaker", "shovel"),
];

/// True if `needle` appears in `haystack` bounded by non-alphanumeric separators (start/end, `_`, `.`, space, `/`, `\`),
/// preventing short iconic names like `"order"` from falsely matching `"preorder"` or `"hawk"` matching `"tomahawk"`.
fn contains_token(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let is_sep = |b: u8| !b.is_ascii_alphanumeric();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let i = start + pos;
        let left_ok = i == 0 || is_sep(hb[i - 1]);
        let right_ok = i + nb.len() == hb.len() || is_sep(hb[i + nb.len()]);
        if left_ok && right_ok {
            return true;
        }
        start = i + 1;
    }
    false
}

/// Match a single metadata string against base families (longest token match), then iconic aliases, then hold names.
fn match_family_str(s: &str) -> Option<&'static str> {
    if s.is_empty() {
        return None;
    }
    let low = s.to_lowercase();
    if low.contains("preset_nue_arasaka_") {
        return Some("tamayura");
    }
    if low.contains("grad_buck") {
        return Some("grad");
    }
    let mut best = 0usize;
    let mut fam: Option<&'static str> = None;
    for &(f, _) in RECOIL_KICK_BY_FAMILY {
        // Never let generic multiplayer prefix `cpo` shadow a real firearm family (e.g. `Items.CPO_Base_Nue`).
        if f == "cpo" {
            continue;
        }
        if f.len() > best && contains_token(&low, f) {
            (fam, best) = (Some(f), f.len());
        }
    }
    if fam.is_some() {
        return fam;
    }
    for &(needle, alias_fam) in ICONIC_FAMILY_ALIASES {
        if contains_token(&low, needle) {
            return Some(alias_fam);
        }
    }
    if contains_token(&low, "cpo") {
        return Some("cpo");
    }
    for &(f, _) in RECOIL_KICK_BY_FAMILY {
        if f.len() >= 4 && f.len() > best && low.contains(f) {
            (fam, best) = (Some(f), f.len());
        }
    }
    if fam.is_some() {
        return fam;
    }
    let mut best2 = 0usize;
    for w in HOLD_NAMES {
        if w.len() > best2 && contains_token(&low, w) {
            (fam, best2) = (Some(w), w.len());
        }
    }
    fam
}

/// Resolve a weapon's canonical base family name in strict priority order:
/// `key` (TweakDB record ID) -> `friendlyName` -> `appearanceResourceName` -> `audioName` (last resort only,
/// so weapons that reuse another gun's sound bank like DA8 Umbra -> Copperhead audio are never misclassified!).
pub(super) fn canonical_family(key: &str, friendly: &str, appearance: &str, audio: &str) -> Option<&'static str> {
    match_family_str(key)
        .or_else(|| match_family_str(friendly))
        .or_else(|| match_family_str(appearance))
        .or_else(|| match_family_str(audio))
}

/// The weapon's recoil profile off its record: the record key, the family, the kick and the class.
/// The recoil profile: (the record key, the family, the spring kick, the class, the item type, the VR presentation).
type Profile = (Option<String>, Option<&'static str>, f64, i32, Option<String>, Option<cvr_body::hand_kick::HandKick>);
fn recoil_profile(wpn: &Handle) -> Profile {
    let item = m::<[u64; 2]>(wpn, "GetItemID", &[]).ok();
    let base_id = item.map(|i| i[0]);
    let key = base_id.and_then(tdbid_name);
    let fname = base_id.and_then(|id| flat_u64_of(id, ".friendlyName")).map(|n| CName(n).text().to_string());
    let app = base_id.and_then(|id| flat_u64_of(id, ".appearanceResourceName")).map(|n| CName(n).text().to_string());
    let audio_s = base_id.and_then(|id| flat_u64_of(id, ".audioName")).map(|n| CName(n).text().to_string());
    let fam = canonical_family(
        key.as_deref().unwrap_or(""),
        fname.as_deref().unwrap_or(""),
        app.as_deref().unwrap_or(""),
        audio_s.as_deref().unwrap_or(""),
    );
    let mut kick: Option<f64> = fam.and_then(|f| RECOIL_KICK_BY_FAMILY.iter().find(|&&(k, _)| k == f).map(|&(_, v)| v));
    if let Some(f) = fam {
        if let Some(&(_, v)) = RECOIL_KICK_OVERRIDE.iter().find(|e| e.0 == f) {
            kick = Some(v);
        }
    }
    let kick = kick.filter(|k| *k > 0.0).unwrap_or(1.0);
    let mut cls = 0;
    let it_name = base_id.and_then(|id| flat_u64_of(id, ".itemType")).and_then(tdbid_name);
    if base_id.is_some() {
        let low = it_name.as_deref().unwrap_or("nil").to_lowercase();
        let any = |ts: &[&str]| ts.iter().any(|t| low.contains(t));
        cls = if low.contains("shotgun") {
            3
        } else if any(&["handgun", "revolver"]) {
            1
        } else if any(&["sniperrifle", "precisionrifle"]) {
            4
        } else if any(&["rifle", "machinegun", "submachine"]) {
            2
        } else if any(&["katana", "blade", "knife", "machete", "axe", "hammer", "club", "chainsword", "sword", "fists", "melee"]) {
            5
        } else {
            0
        };
    }
    if let Some(i) = item {
        if stat_static::<bool>("WeaponObject", "IsMelee", &[Value::Ptr(i.as_ptr().cast())]).unwrap_or(false) {
            cls = 5;
        }
    }
    // THE ORDINARY VR PRESENTATION (hand_kick.rs) takes precedence over the legacy family kick after the type lookup:
    // the audio family within the item type, a weapon with a trigger mode.
    let kick_profile = base_id.and_then(|id| {
        let mode = |property: &str| {
            flat_u64_of(id, property).and_then(tdbid_name).is_some_and(|n| {
                n.strip_prefix("TriggerMode.").is_some_and(|rest| !rest.is_empty() && rest.starts_with(|c: char| c.is_alphanumeric()))
            })
        };
        let modes = mode(".primaryTriggerMode") || mode(".secondaryTriggerMode");
        cvr_body::hand_kick::profile(key.as_deref().unwrap_or(""), it_name.as_deref().unwrap_or(""), audio_s.as_deref(), modes)
    });
    let kick = kick_profile.map_or(kick, |p| p.solo);
    (key, fam, kick, cls, it_name, kick_profile)
}
/// Two-hand recoil damping is handled directly by the ported VR `VR` physics solver
/// (`OneHanded` -> `TwoHanded` -> `Stocked` profiles in `cvr_body::weapon_recoil`), so we keep `SetVRWeaponKick`
/// steady for haptic scaling without double-attenuating.
fn update_support_accent(_s: &mut State, _dt: f64) {}
/// A smart gun (its record's evolution), asked once per drawn weapon entity: `key` the weapon's entity id, read once
/// by weapon_frame.
fn is_smart_weapon(s: &mut State, wpn: &Handle, key: Option<u64>) -> bool {
    if key.is_none() || key != s.smart_key {
        let record = h(wpn, "GetWeaponRecord", &[]);
        if record.is_null() {
            return false;
        }
        let evolution = h(&record, "Evolution", &[]);
        let smart = if evolution.is_null() {
            false
        } else {
            let ty = super::lobby_rtti::num(&evolution, "Type", &[]);
            let Some(ty) = ty else { return false };
            ty == super::lobby_rtti::enum_value("gamedataWeaponEvolution", "Smart")
        };
        s.smart_key = key;
        s.smart_is = smart;
    }
    s.smart_is
}
/// The camera kick off one weapon: a Multiplier of CAMERA_KICK_SCALE on the item's stats object (else on `fallback`,
/// the gun entity), one set per object (the previous set taken off first). The object it went on.
fn zero_camera_kick_item(s: &mut State, p: &Handle, item: [u64; 2], fallback: Option<u64>, wid: Option<u64>) -> R<[u64; 2]> {
    let ts = super::game_system("GetTransactionSystem");
    let data = h(&ts, "GetItemData", &[Value::Handle(p), Value::Ptr(item.as_ptr().cast())]);
    let sid = m::<[u64; 2]>(&data, "GetStatsObjectID", &[]).ok().filter(|s| s[0] != 0);
    let target = match (sid, fallback) {
        (Some(s), _) => s,
        (None, Some(e)) => [e, 0],
        (None, None) => return Err("no stats object".into()),
    };
    let ss = super::game_system("GetStatsSystem");
    let key = sid.map(|s| s[0]).or(wid).unwrap_or(target[0]);
    // Hitch audit #6: skip redundant RemoveModifier/CreateStatModifier/AddModifier churn on holstered slots
    // whose stats object already has our camera-kick modifiers installed (when called with `fallback.is_none()`).
    if fallback.is_none() && wid.is_none() && s.kick_mods.contains_key(&key) {
        return Ok(target);
    }
    for old in s.kick_mods.remove(&key).unwrap_or_default() {
        let _ = m::<bool>(&ss, "RemoveModifier", &[Value::Ptr(target.as_ptr().cast()), Value::Handle(&old)]);
    }
    let mut mods = Vec::new();
    let mult = enum_v("gameStatModifierType", "Multiplier");
    for name in RECOIL_STATS {
        let Some(st) = crate::script_call::enum_value("gamedataStatType", name) else { continue };
        let md = static_handle("RPGManager", "CreateStatModifier", &[Value::U64(st as u64), Value::U64(mult), Value::Float(CAMERA_KICK_SCALE)]);
        if md.is_null() {
            return Err("CreateStatModifier failed".into());
        }
        m::<bool>(&ss, "AddModifier", &[Value::Ptr(target.as_ptr().cast()), Value::Handle(&md)])?;
        mods.push(md);
    }
    let is_shotgun = super::lobby_rtti::call(&data, "GetItemType", &[])
        .and_then(|v| super::lobby_rtti::Val::of(&v).num())
        .and_then(|n| crate::script_call::enum_name("gamedataItemType", n as i64))
        .is_some_and(|t| t.contains("Shotgun"));
    if !is_shotgun {
        for name in SPREAD_BLOOM_STATS {
            let Some(st) = crate::script_call::enum_value("gamedataStatType", name) else { continue };
            let md = static_handle("RPGManager", "CreateStatModifier", &[Value::U64(st as u64), Value::U64(mult), Value::Float(VR_BLOOM_SCALE)]);
            if !md.is_null() && m::<bool>(&ss, "AddModifier", &[Value::Ptr(target.as_ptr().cast()), Value::Handle(&md)]).is_ok() {
                mods.push(md);
            }
        }
    }
    s.kick_mods.insert(key, mods);
    Ok(target)
}
/// The drawn weapon's camera kick read back from its stats object every half second: a kick there again (its stats
/// rebuilt after the draw -- a tier or level rescale, another mod's modifiers or a stats reset dropping ours) is taken
/// off again on the next frame, and said once per weapon (issue #317: the camera moved sideways on every shot).
fn kick_watch(s: &mut State, wid: Option<u64>, dt: f64) {
    s.kick_watch_clock += dt;
    if s.kick_watch_clock < 0.5 || CAMERA_KICK_SCALE != 0.0 || s.recoil_killed.is_none() || s.recoil_killed != wid {
        return;
    }
    s.kick_watch_clock = 0.0;
    let Some(target) = s.kick_target else { return };
    let ss = super::game_system("GetStatsSystem");
    let read = |name: &str| {
        crate::script_call::enum_value("gamedataStatType", name)
            .and_then(|st| m::<f32>(&ss, "GetStatValue", &[Value::Ptr(target.as_ptr().cast()), Value::U64(st as u64)]).ok())
            .unwrap_or(0.0)
    };
    let (name, kick) = RECOIL_STATS[..4].iter().map(|n| (*n, read(n))).fold(("", 0.0f32), |a, b| if b.1.abs() > a.1.abs() { b } else { a });
    if kick.abs() <= 1e-4 {
        return;
    }
    let key = wid.unwrap_or(target[0]);
    if s.kick_back_seen.insert(key) {
        log!("[CyberpunkVRPort_Weapon] recoil: the camera kick came back on the drawn weapon ({name} {kick:.3}): taken off again\n");
    }
    s.recoil_killed = None;
}
fn kill_camera_recoil(s: &mut State, p: &Handle, wpn: &Handle, wid: Option<u64>) {
    if s.recoil_killed == wid {
        return;
    }
    let (key, fam, kick, cls, it_name, kick_profile) = recoil_profile(wpn);
    let supported = kick_profile.map(|p| p.supported);
    s.active_solo = Some(kick);
    s.active_supported = supported.filter(|v| *v != kick);
    s.support_time = kick_profile.map_or(0.0, |p| p.blend_time);
    s.support_blend = 0.0;
    let name = fam.map(str::to_string).or_else(|| key.as_ref().map(|k| k.to_lowercase())).unwrap_or_default();
    let ballistics = cvr_body::weapon_recoil::lookup_ballistics(&name, cls);
    if let Some(text) = std::ffi::CString::new(name.clone()).ok().and_then(|c| red4ext_abi::cstring::CString::new(&c)) {
        native::<()>("SetVRWeaponName", &[Value::Ptr((&text as *const red4ext_abi::cstring::CString).cast())]);
    }
    native::<()>("SetVRWeaponKick", &[Value::Float(kick as f32)]);
    native::<()>("SetVRWeaponClass", &[Value::Int32(cls)]);
    s.last_class = cls;
    let (key_s, it_s) = (key.as_deref().unwrap_or("nil").to_string(), it_name.as_deref().unwrap_or("nil").to_string());
    log_probe(&format!("class={cls} type={it_s} key={key_s} ref={} mass={:.2} J={:.2} stock={}", ballistics.recoil_ref, ballistics.mass_kg, ballistics.impulse_ns, ballistics.has_stock));
    cvr_host::vlog!("[CyberpunkVRPort_Weapon] recoil: itemType={it_s} class={cls} fam={name} ref='{}' mass={:.2}kg J={:.2}Ns stock={} (from Rust)\n", ballistics.recoil_ref, ballistics.mass_kg, ballistics.impulse_ns, ballistics.has_stock);
    cvr_host::vlog!(
        "[CyberpunkVRPort_Weapon] recoil: key={key_s} spring={kick} supported={} grip blend={}s manual tap scale={} reference={} (from Rust)\n",
        supported.map_or("nil".into(), |v| v.to_string()),
        kick_profile.map_or("nil".into(), |p| p.blend_time.to_string()),
        kick_profile.map_or("nil".into(), |p| p.tap_scale.to_string()),
        kick_profile.map_or("nil", |p| p.reference)
    );
    let wid_s = wid.map(|w| w.to_string()).unwrap_or_else(|| "nil".into());
    log_probe(&format!("key={key_s} kick={kick} wid={wid_s} cls={cls} type={it_s}"));
    super::no_anims::publish_trigger_profile(wpn, None);
    let item = m::<[u64; 2]>(wpn, "GetItemID", &[]);
    match item.and_then(|i| zero_camera_kick_item(s, p, i, entity_hash(wpn), wid)) {
        Ok(target) => {
            s.recoil_killed = wid;
            s.kick_target = Some(target);
            s.kick_watch_clock = 0.0;
        }
        Err(e) => log!("[CyberpunkVRPort_Weapon] recoil: kill failed: {e}\n"),
    }
}
fn left_gun_frame(s: &mut State, p: &Handle, dt: f64, primary_wid: Option<u64>) -> R<()> {
    let ts = super::game_system("GetTransactionSystem");
    let gun_raw = h(&ts, "GetItemInSlot", &[Value::Handle(p), Value::U64(tdbid("AttachmentSlots.WeaponLeft"))]);
    // Ignore non-weapon props in WeaponLeft (e.g. a cigarette held in the left hand while firing right-handed).
    let gun = if super::menu_rt::is_a(&gun_raw, "WeaponObject") { gun_raw } else { Handle::null() };
    // The left gun's installed parts (attachment_recoil.rs): only a partner, never the primary seen through this slot.
    let gun_wid = if gun.is_null() { None } else { entity_hash(&gun) };
    let partner = (!gun.is_null() && gun_wid != primary_wid).then_some(&gun);
    super::attachment_recoil::update(0, p, partner, partner.and(gun_wid), dt);
    // Periodically pre-zero all 6 weapon slots (0..=5, including left partner slots 3..=5) even while dual-wielding
    // so switching pairs never attaches an un-zeroed weapon to WeaponLeft.
    s.left_prep_clock += dt;
    if s.left_prep_clock >= 0.5 {
        s.left_prep_clock = 0.0;
        let data = static_handle("EquipmentSystem", "GetData", &[Value::Handle(p)]);
        let area = enum_v("gamedataEquipmentArea", "Weapon");
        let n_slots = m::<i32>(&data, "GetNumberOfSlots", &[Value::U64(area), Value::Bool(true)]).unwrap_or(0);
        for slot in 0..n_slots {
            if let Some(id) = super::holster::equip_slot_item(&data, area, slot) {
                if stat_static::<bool>("ItemID", "IsValid", &[Value::Ptr(id.as_ptr().cast())]).unwrap_or(false) {
                    let _ = zero_camera_kick_item(s, p, id, None, None);
                }
            }
        }
    }
    if gun.is_null() {
        if s.left_killed.take().is_some() {
            cvr_rig::vrik::recoil::set_weapon_family(0, "");
            native::<()>("SetVRLeftWeaponKick", &[Value::Float(0.0), Value::Int32(0)]);
            super::no_anims::publish_trigger_profile_hand(0, &Handle::null(), None);
        }
        return Ok(());
    }
    let wid = entity_hash(&gun);
    if wid == s.left_killed {
        return Ok(());
    }
    let (key, fam, kick, cls, _, _) = recoil_profile(&gun);
    let left_name = fam.map(str::to_string).or_else(|| key.as_ref().map(|k| k.to_lowercase())).unwrap_or_default();
    cvr_rig::vrik::recoil::set_weapon_family(0, &left_name);
    native::<()>("SetVRLeftWeaponKick", &[Value::Float(kick as f32), Value::Int32(cls)]);
    super::no_anims::publish_trigger_profile_hand(0, &gun, None);
    match m::<[u64; 2]>(&gun, "GetItemID", &[]).and_then(|i| zero_camera_kick_item(s, p, i, wid, wid)) {
        Ok(_) => s.left_killed = wid,
        Err(e) => log!("[CyberpunkVRPort_Weapon] recoil: left kill failed: {e}\n"),
    }
    log!("[CyberpunkVRPort_Weapon] recoil: left key={} kick={kick} class={cls} (from Rust)\n", key.as_deref().unwrap_or("nil"));
    Ok(())
}
/// The guard's two stat modifiers on the player, matching the wanted phase. Nothing wanted and nothing on (every frame
/// outside a blade's guard) is nothing to do: returned before the stats system, the player's id and the enum are asked.
fn guard_stats(s: &mut State, p: &Handle, parry: bool, block: bool) {
    if !parry && !block && s.guard_parry.is_null() && s.guard_block.is_null() {
        return;
    }
    let ss = super::game_system("GetStatsSystem");
    let Some(id) = entity_hash(p) else { return };
    let target = [id, 0u64];
    let add = enum_v("gameStatModifierType", "Additive");
    for (want, slot, stat) in [(parry, &mut s.guard_parry, "IsDeflecting"), (block, &mut s.guard_block, "IsBlocking")] {
        if want && slot.is_null() {
            let md = static_handle("RPGManager", "CreateStatModifier", &[Value::U64(enum_v("gamedataStatType", stat)), Value::U64(add), Value::Float(1.0)]);
            if !md.is_null() && m::<bool>(&ss, "AddModifier", &[Value::Ptr(target.as_ptr().cast()), Value::Handle(&md)]).is_ok() {
                *slot = md;
            }
        } else if !want && !slot.is_null() {
            let _ = m::<bool>(&ss, "RemoveModifier", &[Value::Ptr(target.as_ptr().cast()), Value::Handle(slot)]);
            *slot = Handle::null();
        }
    }
}

#[repr(C, align(16))]
struct WorldTransform([u32; 8]);
#[repr(C, align(16))]
struct TraceResult([f32; 24]);
/// The muzzle's world position out of GetMuzzleSlotWorldTransform's result. On 2.5 its WorldPosition words hold the
/// plain float bits of the world coordinates (CET reads the same words as fixed point and gets -7590, 8783, 8418 for a
/// muzzle at -1433, 1264, 24), so they are read as floats; a genuine 17.15 fixed-point value shows as a float that is
/// huge or denormal, and is then read as fixed point.
fn muzzle_position(xf: &WorldTransform) -> [f32; 3] {
    muzzle_words_position(&xf.0)
}
/// [`muzzle_position`] for any copy of GetMuzzleSlotWorldTransform's eight words (the aim threat, the dual reload, the
/// shooting range read it too).
pub(super) fn muzzle_words_position(words: &[u32; 8]) -> [f32; 3] {
    let float = [0, 1, 2].map(|i| f32::from_bits(words[i]));
    let plausible = |v: f32| v.is_finite() && v.abs() < 100_000.0 && (v == 0.0 || v.abs() > 1e-20);
    if float.iter().all(|v| plausible(*v)) {
        float
    } else {
        [0, 1, 2].map(|i| words[i] as i32 as f32 / 131072.0)
    }
}
/// Normalize a quaternion and return its `+Y` (barrel forward) axis.
fn quat_forward_y(q: [f32; 4]) -> Option<[f32; 3]> {
    let n2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !n2.is_finite() || !(0.5..=1.5).contains(&n2) {
        return None;
    }
    let inv = 1.0 / n2.sqrt();
    let (x, y, z, w) = (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv);
    Some([2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)])
}

/// If a weapon's rigged `muzzle` slot quaternion (`mq`) has its `+Y` axis rotated away from the weapon
/// entity's canonical `+Y` barrel axis (`wq`) by more than ~25 deg (`dot < 0.90` — e.g. Kang Tao L-69 Zhuo
/// and Ba Xing Chong, whose `muzzle` slot `+Y` points straight up along weapon `+Z`), return `wq` instead so
/// projectiles, Smart-Link lock-on cones, hitscan, and aim rays always follow the real barrel.
pub(super) fn canonical_muzzle_quat(mq: [f32; 4], wq: Option<[f32; 4]>) -> ([f32; 4], Option<f32>) {
    let Some(mf) = quat_forward_y(mq) else {
        return (wq.unwrap_or(mq), None);
    };
    let Some(wq) = wq else {
        return (mq, None);
    };
    let Some(wf) = quat_forward_y(wq) else {
        return (mq, None);
    };
    let dot = mf[0] * wf[0] + mf[1] * wf[1] + mf[2] * wf[2];
    if dot < 0.90 {
        (wq, Some(dot))
    } else {
        (mq, None)
    }
}

/// Read a weapon's live muzzle world position and barrel-aligned world orientation (`+Y` = barrel forward).
pub(super) fn muzzle_world_pose(wpn: &Handle) -> Option<([f32; 3], [f32; 4])> {
    if wpn.is_null() {
        return None;
    }
    // SAFETY: live WeaponObject handle on main thread.
    let f = unsafe { crate::script_call::find_function(wpn.instance, "GetMuzzleSlotWorldTransform", 0) }?;
    let mut xf = WorldTransform([0; 8]);
    // SAFETY: plain WorldTransform storage.
    if !unsafe { crate::script_call::invoke_into(wpn.instance, f, &[], (&mut xf as *mut WorldTransform).cast()) } {
        return None;
    }
    let pos = muzzle_position(&xf);
    let mq = [f32::from_bits(xf.0[4]), f32::from_bits(xf.0[5]), f32::from_bits(xf.0[6]), f32::from_bits(xf.0[7])];
    let wq = m::<[f32; 4]>(wpn, "GetWorldOrientation", &[]).ok();
    let (q, corrected_dot) = canonical_muzzle_quat(mq, wq);
    if let Some(dot) = corrected_dot {
        static LAST_ROTATED_MUZZLE: AtomicU64 = AtomicU64::new(0);
        let key = entity_hash(wpn).unwrap_or(1);
        if LAST_ROTATED_MUZZLE.swap(key, Ordering::Relaxed) != key {
            log!(
                "[CyberpunkVRPort_Weapon] rotated muzzle slot detected (dot={dot:.3}); using weapon root barrel orientation\n"
            );
        }
    }
    Some((pos, q))
}

fn update_muzzle(s: &mut State, wpn: &Handle, id: Option<u64>) {
    let Some((pos, q)) = muzzle_world_pose(wpn) else { return };
    native::<()>("SetVRMuzzleQuat", &[Value::Float(q[0]), Value::Float(q[1]), Value::Float(q[2]), Value::Float(q[3])]);
    // Smart guns notice targets in a cone around the targeting ray; while this reports a smart gun, refreshed every frame
    // with the muzzle, the plugin keeps that ray on the head's (or the eyes') gaze and lets only the barrel's targets lock.
    let smart = is_smart_weapon(s, wpn, id);
    native::<()>("SetVRSmartWeapon", &[Value::Bool(smart)]);
    // a smart gun with an empty magazine can't deliver: nothing may lock until it's reloaded (weapon_aim's barrel check)
    cvr_rig::vrik::weapon_aim::set_smart_mag_empty(smart && super::reload_core::mag_ammo(wpn) == Some(0));
    // the port's own eye gaze (head space) for a smart gun that follows the eyes (xr_smart_link_eyes); none: the head
    let gaze = if smart { Some(cvr_xr::eye_gaze::snapshot()) } else { None };
    cvr_rig::vrik::weapon_aim::set_smart_eye_dir(gaze.filter(|g| g.sample_valid).map(|g| g.dir));
    native::<()>("SetVRMuzzlePos", &[Value::Float(pos[0]), Value::Float(pos[1]), Value::Float(pos[2])]);
    if !s.reported_muzzle {
        s.reported_muzzle = true;
        log!("[CyberpunkVRPort_Weapon] muzzlePos OK: ({:.4}, {:.4}, {:.4}) from Rust\n", pos[0], pos[1], pos[2]);
    }
    // Where that line hits the static world (the forward is the quaternion's +Y).
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let fwd = [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)];
    let sq = super::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return;
    }
    let o = [pos[0], pos[1], pos[2], 1.0];
    let far = [pos[0] + fwd[0] * 200.0, pos[1] + fwd[1] * 200.0, pos[2] + fwd[2] * 200.0, 1.0];
    let mut trace = TraceResult([0.0; 24]);
    let hit = m::<bool>(
        &sq,
        "SyncRaycastByCollisionGroup",
        &[
            Value::Ptr(o.as_ptr().cast()),
            Value::Ptr(far.as_ptr().cast()),
            Value::U64(CName::hashed("Static").0),
            Value::Out((&mut trace as *mut TraceResult).cast()),
            Value::Bool(false),
            Value::Bool(false),
        ],
    );
    if hit == Ok(true) {
        let t = &trace.0;
        native::<()>("SetVRAimHit", &[Value::Float(t[0]), Value::Float(t[1]), Value::Float(t[2]), Value::Float(t[3]), Value::Float(t[4]), Value::Float(t[5])]);
        if !s.reported_hit {
            s.reported_hit = true;
            log!("[CyberpunkVRPort_Weapon] aimHit OK: ({:.3}, {:.3}, {:.3}) n=({:.2}, {:.2}, {:.2}) from Rust\n", t[0], t[1], t[2], t[3], t[4], t[5]);
        }
    }
}

/// The player's ItemAttachmentSlots entry whose slot name contains `name`: (the entry, the component held).
fn slot_entry(p: &Handle, name: &str) -> Option<(*mut u8, Handle)> {
    let c = h(p, "FindComponentByName", &[Value::U64(CName::hashed("ItemAttachmentSlots").0)]);
    if c.is_null() {
        return None;
    }
    // SAFETY: the component's `slots` array of entSlot (0x30 each: slotName 0x00, relativePosition 0x10,
    // relativeRotation 0x20).
    let arr = unsafe { crate::script_call::property(c.instance, "slots") }? as *const red4ext_abi::dynarray::DynArray<[u128; 3]>;
    let entries = unsafe { (*arr).as_slice() };
    let e = entries.iter().find(|e| CName(unsafe { *(*e as *const [u128; 3] as *const u64) }).text().contains(name))?;
    Some((e as *const [u128; 3] as *mut u8, c))
}
fn slot_get_rel(p: &Handle, name: &str) -> Option<[f32; 3]> {
    let (e, _held) = slot_entry(p, name)?;
    // SAFETY: the entry's relativePosition.
    Some(unsafe { *(e.add(0x10) as *const [f32; 3]) })
}
fn slot_set_rel(p: &Handle, name: &str, pos: [f32; 3], rot: [f32; 4]) -> bool {
    let Some((e, _held)) = slot_entry(p, name) else { return false };
    // SAFETY: the entry's relativePosition and relativeRotation, written in place when they differ.
    unsafe {
        let (pp, rp) = (e.add(0x10) as *mut [f32; 3], e.add(0x20) as *mut [f32; 4]);
        let same = (0..3).all(|i| ((*pp)[i] - pos[i]).abs() < 1e-5) && (0..4).all(|i| ((*rp)[i] - rot[i]).abs() < 1e-5);
        if !same {
            *pp = pos;
            *rp = rot;
        }
    }
    true
}
/// A slot's world frame (origin and basis) from four slot position providers.
fn slot_frame(p: &Handle, name: &str) -> Option<([f32; 3], [[f32; 3]; 3])> {
    let at = |x: f32, y: f32, z: f32| -> Option<[f32; 3]> {
        let off = [x, y, z];
        let pp = static_handle("IPositionProvider", "CreateSlotPositionProvider", &[Value::Handle(p), Value::U64(CName::hashed(name).0), Value::Ptr(off.as_ptr().cast())]);
        let mut out = [0.0f32; 4];
        (m::<bool>(&pp, "CalculatePosition", &[Value::Out(out.as_mut_ptr().cast())]) == Ok(true)).then_some([out[0], out[1], out[2]])
    };
    let (o, x, y, z) = (at(0.0, 0.0, 0.0)?, at(1.0, 0.0, 0.0)?, at(0.0, 1.0, 0.0)?, at(0.0, 0.0, 1.0)?);
    let d = |v: [f32; 3]| [v[0] - o[0], v[1] - o[1], v[2] - o[2]];
    Some((o, [d(x), d(y), d(z)]))
}
/// A quaternion from a world basis (columns X, Y, Z), Shepperd's method.
fn quat_from_basis(b: [[f32; 3]; 3]) -> [f32; 4] {
    let m = [[b[0][0], b[1][0], b[2][0]], [b[0][1], b[1][1], b[2][1]], [b[0][2], b[1][2], b[2][2]]];
    let tr = m[0][0] + m[1][1] + m[2][2];
    if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s]
    }
}
/// The arm implant in hand (melee::kind), asked once per weapon entity: `id` the weapon's entity id (None without a
/// weapon), as the caller read it.
fn cyber_kind(s: &mut State, _p: &Handle, wpn: &Handle, id: Option<u64>) -> i32 {
    if s.kind_for != id || id.is_none() {
        s.kind_for = id;
        s.kind = if wpn.is_null() { 0 } else { super::melee::kind(wpn) };
    }
    s.kind
}
const IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// THE RIGHT GRIP NO LONGER HANDS A SUPPORTED WEAPON TO THE LEFT HAND (main's 0.2.4 CARRY_LEFT = false); a carry
/// already active keeps its recovery.
const CARRY_LEFT: bool = false;
/// The hand-over between the hands (the mod's carryTick).
fn carry_tick(s: &mut State, p: &Handle) -> R<()> {
    if !CARRY_LEFT && !s.carry_on {
        return Ok(());
    }
    if !s.carry_on && super::weapon_in_left_hand() {
        return Ok(());
    }
    if stat_static::<bool>("GameObject", "IsDualWielding", &[Value::Handle(p)]).unwrap_or(false) {
        return Ok(());
    }
    let wpn = active_weapon(p);
    if cyber_kind(s, p, &wpn, entity_hash(&wpn)) != 0 {
        return Ok(());
    }
    let ts = super::game_system("GetTransactionSystem");
    if ts.is_null() {
        return Ok(());
    }
    if cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.load(Ordering::Relaxed) {
        if s.carry_on {
            s.carry_on = false;
            s.carry_item = None;
            slot_set_rel(p, "WeaponLeft", [0.0; 3], IDENTITY);
            native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
        }
        return Ok(());
    }
    let (right, left) = (tdbid("AttachmentSlots.WeaponRight"), tdbid("AttachmentSlots.WeaponLeft"));
    let (rg, lg) = (shared(49), shared(155));
    let r_down = rg > 0.5;
    let r_fresh = r_down && !s.carry_rgrip_was;
    s.carry_rgrip_was = r_down;
    let in_slot = |slot: u64| h(&ts, "GetItemInSlot", &[Value::Handle(p), Value::U64(slot)]);
    if !r_fresh {
        if s.left_clean && s.clock - s.left_checked_at < 2.0 {
            return Ok(());
        }
        if in_slot(left).is_null() {
            let cur = slot_get_rel(p, "WeaponLeft");
            if cur.is_some_and(|c| c[0].abs() + c[1].abs() + c[2].abs() > 0.0005) {
                slot_set_rel(p, "WeaponLeft", [0.0; 3], IDENTITY);
                log!("[CyberpunkVRPort_Weapon] carry: left slot empty but displaced -- reset (from Rust)\n");
            }
            (s.left_clean, s.left_checked_at) = (cur.is_some(), s.clock);
        }
        return Ok(());
    }
    let item_obj = |w: &Handle| m::<[u64; 2]>(w, "GetItemID", &[]);
    let move_to = |from: u64, to: u64, id: &[u64; 2], w: &Handle| -> (bool, bool) {
        let r = m::<bool>(&ts, "RemoveItemFromSlot", &[Value::Handle(p), Value::U64(from), Value::Bool(false)]).unwrap_or(false);
        let a = m::<bool>(&ts, "AddItemToSlot", &[Value::Handle(p), Value::U64(to), Value::Ptr(id.as_ptr().cast()), Value::Bool(true), Value::Handle(w), Value::U64(PLANE_WEAPON)])
            .unwrap_or(false);
        (r, a)
    };
    if !s.carry_on {
        if s.last_class == 1 || lg <= 0.5 {
            return Ok(());
        }
        let w = in_slot(right);
        if w.is_null() {
            return Ok(());
        }
        let id = item_obj(&w)?;
        if is_blackwall_force_item_id(id[0]) {
            return Ok(());
        }
        let frame = slot_frame(p, "PropLeft");
        let wp = m::<[f32; 4]>(&w, "GetWorldPosition", &[]).ok();
        let wq = m::<[f32; 4]>(&w, "GetWorldOrientation", &[]).ok();
        let (Some((o, b)), Some(wp), Some(wq)) = (frame, wp, wq) else {
            log!("[CyberpunkVRPort_Weapon] carry: cannot measure (frame={} pos={} rot={})\n", frame.is_some(), wp.is_some(), wq.is_some());
            return Ok(());
        };
        let d = [wp[0] - o[0], wp[1] - o[1], wp[2] - o[2]];
        let off = [0, 1, 2].map(|k| d[0] * b[k][0] + d[1] * b[k][1] + d[2] * b[k][2]);
        let bq = quat_from_basis(b);
        let (ci, cj, ck, cr) = (-bq[0], -bq[1], -bq[2], bq[3]);
        let rot = [
            cr * wq[0] + ci * wq[3] + cj * wq[2] - ck * wq[1],
            cr * wq[1] - ci * wq[2] + cj * wq[3] + ck * wq[0],
            cr * wq[2] + ci * wq[1] - cj * wq[0] + ck * wq[3],
            cr * wq[3] - ci * wq[0] - cj * wq[1] - ck * wq[2],
        ];
        s.left_clean = false;
        let wrote = slot_set_rel(p, "WeaponLeft", off, rot);
        let (ok_r, ok_a) = move_to(right, left, &id, &w);
        if !ok_a {
            log!("[CyberpunkVRPort_Weapon] carry: add to the left slot refused (remove={ok_r})\n");
        }
        s.carry_on = ok_a;
        s.carry_item = Some(id);
        if ok_a {
            native::<()>("SetVRCarryLeft", &[Value::Int32(1)]);
        } else {
            move_to(left, right, &id, &w);
            slot_set_rel(p, "WeaponLeft", [0.0; 3], IDENTITY);
        }
        log!(
            "[CyberpunkVRPort_Weapon] carry: -> LEFT pos ({:.3} {:.3} {:.3}) rot ({:.3} {:.3} {:.3} {:.3}) wrote={wrote} ok={} (from Rust)\n",
            off[0], off[1], off[2], rot[0], rot[1], rot[2], rot[3], s.carry_on
        );
    } else {
        s.left_clean = false;
        let w = in_slot(left);
        if !w.is_null() && native::<i32>("GetVRCarryNear", &[]).unwrap_or(-1) == 0 {
            log!("[CyberpunkVRPort_Weapon] carry: right hand too far to take it back (from Rust)\n");
            return Ok(());
        }
        let id = s.carry_item.or_else(|| item_obj(&w).ok());
        let mut ok_a = false;
        if let Some(id) = id {
            ok_a = move_to(left, right, &id, &w).1;
            if !ok_a {
                log!("[CyberpunkVRPort_Weapon] carry: add to the right slot refused\n");
            }
        }
        s.carry_on = !ok_a;
        if ok_a {
            s.carry_item = None;
        }
        slot_set_rel(p, "WeaponLeft", [0.0; 3], IDENTITY);
        native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
        log!("[CyberpunkVRPort_Weapon] carry: -> RIGHT ok={ok_a} (from Rust)\n");
    }
    let _ = CARRY_BACK_DIST_NOTE;
    Ok(())
}

/// What the load left in the hands (the mod's restoreFinding).
fn restore_finding(p: &Handle, left: bool) -> Option<&'static str> {
    let r = super::requests_handler().ok().filter(|r| !r.is_null())?;
    if m::<bool>(&r, "IsPreGame", &[]).unwrap_or(true) || m::<bool>(&r, "IsGamePaused", &[]).unwrap_or(true) {
        return None;
    }
    let rw = !static_handle("GameObject", "GetRightActiveWeapon", &[Value::Handle(p)]).is_null();
    let lw = !static_handle("GameObject", "GetLeftActiveWeapon", &[Value::Handle(p)]).is_null();
    if (left && rw && !lw) || (!left && lw && !rw) {
        return Some("rehand");
    }
    if rw || lw {
        return Some("done");
    }
    super::left_handed::restore_pending(p).then_some("draw")
}
fn handedness_frame(s: &mut State, p: &Handle, dt: f64) {
    let now = super::is_left_handed();
    if s.handed_was.is_some_and(|w| w != now) {
        let away = super::left_handed::rehand(p);
        s.rehand_left = away.then_some(REHAND_WAIT);
        log!("[CyberpunkVRPort_Weapon] handedness: left-handed={now}, weapon put away to change hands={away} (from Rust)\n");
    }
    s.handed_was = Some(now);
    if let (Some(watch), None) = (s.restore_watch, s.rehand_left) {
        let watch = watch - dt;
        s.restore_watch = Some(watch);
        if watch <= 0.0 {
            s.restore_watch = None;
            log!("[CyberpunkVRPort_Weapon] handedness: nothing to restore after the load\n");
        } else {
            let f = restore_finding(p, now);
            if f == Some("done") {
                s.restore_watch = None;
            } else {
                s.restore_held = if f.is_some() { s.restore_held + dt } else { 0.0 };
                if let (Some(f), true) = (f, s.restore_held >= RESTORE_SETTLE) {
                    s.restore_watch = None;
                    if f == "draw" {
                        let drawn = super::left_handed::draw_restored(p);
                        log!("[CyberpunkVRPort_Weapon] handedness: the save's left-hand weapon drawn={drawn}\n");
                    } else {
                        let away = super::left_handed::rehand(p);
                        s.rehand_left = away.then_some(REHAND_WAIT);
                        log!("[CyberpunkVRPort_Weapon] handedness: the save's weapon came up in the other hand, put away to change hands={away}\n");
                    }
                }
            }
        }
    }
    let Some(left) = s.rehand_left else { return };
    let left = left - dt;
    s.rehand_left = Some(left);
    if super::left_handed::hands_free(p) {
        s.rehand_left = None;
        log!("[CyberpunkVRPort_Weapon] handedness: drawn again={}\n", super::left_handed::redraw(p));
    } else if left <= 0.0 {
        s.rehand_left = None;
        log!("[CyberpunkVRPort_Weapon] handedness: the hands did not empty, no redraw\n");
    }
}
/// True if `id` is the Q306 Songbird-carry `Items.BlackwallForce` item record.
pub(in crate::mechanics) fn is_blackwall_force_item_id(id: u64) -> bool {
    static BW_ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    id != 0 && id == *BW_ID.get_or_init(|| tdbid("Items.BlackwallForce"))
}

/// True if `wpn` is the Q306 `Items.BlackwallForce` weapon object (by item TweakDBID or `BlackwallForce` tag).
pub(in crate::mechanics) fn is_blackwall_force_weapon(wpn: &Handle) -> bool {
    if wpn.is_null() {
        return false;
    }
    if m::<[u64; 2]>(wpn, "GetItemID", &[]).ok().is_some_and(|id| is_blackwall_force_item_id(id[0])) {
        return true;
    }
    super::menu_rt::b(wpn, "WeaponHasTag", &[super::lobby_rtti::A::Name(CName::hashed("BlackwallForce").0)])
}

/// True if `EquipmentSystem` currently has `Items.BlackwallForce` equipped on `pl` (exact vanilla check used by
/// `BlackwallForceInteractionCondition` — stays true even while `WeaponRight` is temporarily unequipped).
pub(in crate::mechanics) fn is_blackwall_force_equipped(pl: &Handle) -> bool {
    !pl.is_null() && m::<bool>(pl, "IsBlackwallForceEquippedOnPlayer", &[]).unwrap_or(false)
}

fn update_blackwall_force_state(s: &mut State, p: &Handle, wpn: &Handle, cur: Option<u64>) {
    let active = if !wpn.is_null() {
        if cur != s.blackwall_for {
            s.blackwall_for = cur;
            s.blackwall_was = is_blackwall_force_weapon(wpn);
        }
        s.blackwall_was
    } else {
        s.blackwall_for = None;
        let carry_active = super::vrik::body_carrying_state() != 0;
        if carry_active || s.blackwall_was || s.clock - s.blackwall_checked_at >= 0.25 || s.clock < s.blackwall_checked_at {
            s.blackwall_checked_at = s.clock;
            s.blackwall_was = is_blackwall_force_equipped(p);
        }
        s.blackwall_was
    };
    let prev = cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.swap(active, Ordering::Relaxed);
    if prev != active {
        log!("[CyberpunkVRPort_Weapon] BlackwallForce active={active} (wpn_drawn={}, carry={})\n", !wpn.is_null(), super::vrik::body_carrying_state());
    }
}

/// The mod's weaponFrame.
fn weapon_frame(s: &mut State, p: &Handle, dt: f64) {
    let wpn = active_weapon(p);
    // the weapon's entity id, read once here for the muzzle's smart-gun check, the arm implant's and the rest (the
    // frame's one read: mechanics.rs frame_entity_id)
    let cur = if wpn.is_null() { None } else { super::frame_entity_id(&wpn) };
    update_blackwall_force_state(s, p, &wpn, cur);
    // the muzzle of a gun let go of (gun_flight.rs) aims nothing; a newly drawn sidearm while another gun flies aims normally.
    if !wpn.is_null() && !super::gun_flight::active_is_loose(&wpn) {
        update_muzzle(s, &wpn, cur);
    }
    // the drawn weapon's own wrist turn (the overlay's "VR weapon grip")
    super::weapon_wrist::frame(p, &wpn, cur, dt);
    // Hitch audit #4: check equip_id change BEFORE kill_camera_recoil so drawing a weapon runs kill_camera_recoil
    // ONCE instead of twice across consecutive frames (halving stat-modifier churn on every draw).
    if !s.equip_init {
        s.equip_init = true;
        s.equip_id = cur;
        s.equip_loop_family = (!wpn.is_null()).then(|| super::melee::loop_family(&wpn)).flatten();
    } else if cur != s.equip_id {
        let prev_id = s.equip_id;
        let prev_family = s.equip_loop_family.take();
        s.equip_id = cur;
        s.recoil_killed = None;
        super::crosshair::update();
        if let Some(fam) = prev_family {
            super::melee::stop_weapon_loops(p, None, prev_id, fam, true);
        }
        if !wpn.is_null() {
            s.equip_loop_family = super::melee::loop_family(&wpn);
            super::melee::equip_sound(&wpn);
        }
    }
    if !wpn.is_null() {
        kill_camera_recoil(s, p, &wpn, cur);
        kick_watch(s, cur, dt);
        if s.active_supported.is_some() {
            update_support_accent(s, dt);
        }
    } else {
        s.active_solo = None;
        s.active_supported = None;
        s.recoil_killed = None;
        s.kick_target = None;
    }
    super::attachment_recoil::update(1, p, (!wpn.is_null()).then_some(&wpn), cur, dt);
    if let Err(e) = left_gun_frame(s, p, dt, cur) {
        let _ = e;
    }
    handedness_frame(s, p, dt);
    if let Ok(z) = m::<f32>(&h(p, "GetFPPCameraComponent", &[]), "GetZoom", &[]) {
        // only a change sent: the native only stores it (shared [28], read by the diagnostics); a send that did not
        // run is tried again next frame
        if z > 0.0 && s.zoom_sent != Some(z) && native::<()>("SetVRZoomLevel", &[Value::Float(z)]).is_some() {
            s.zoom_sent = Some(z);
        }
    }
    s.guard_clock += dt;
    let ck = cyber_kind(s, p, &wpn, cur);
    // Allow physical orientation-based guard & parry for ordinary melee (0), Gorilla Arms (1), and Mantis Blades (2)
    // so #7 Kinetic Absorption, #8 Clapback, and #25 Seeing Double work physically with melee cyberware.
    if ck != 0 && ck != 1 && ck != 2 {
        cvr_rig::vrik::melee_slot_lock::set_active_melee(false, 0, 1, false);
        guard_stats(s, p, false, false);
        s.guard_was_on = false;
        return;
    }
    if wpn.is_null() {
        cvr_rig::vrik::melee_slot_lock::set_active_melee(false, 0, 1, false);
        guard_stats(s, p, false, false);
        s.guard_was_on = false;
        return;
    }
    let is_melee = if cur.is_some() && s.melee_for == cur {
        s.melee_was
    } else {
        let id = m::<[u64; 2]>(&wpn, "GetItemID", &[]).unwrap_or([0, 0]);
        let v = id != [0, 0]
            && stat_static::<bool>("WeaponObject", "IsMelee", &[Value::Ptr(id.as_ptr().cast())]).unwrap_or(false);
        let is_type = |ty: &str| {
            stat_static::<bool>(
                "WeaponObject",
                "IsOfType",
                &[Value::Ptr(id.as_ptr().cast()), Value::U64(enum_v("gamedataItemType", ty))],
            )
            .unwrap_or(false)
        };
        let is_throwable = if v && id[0] != 0 {
            let rec = super::lobby_rtti::static_obj(
                "TweakDBInterface",
                "GetWeaponItemRecord",
                &[super::lobby_rtti::A::Name(id[0])],
            );
            (!rec.is_null()
                && super::menu_rt::b(
                    &rec,
                    "TagsContains",
                    &[super::lobby_rtti::A::Name(CName::hashed("Throwable").0)],
                ))
                || super::menu_rt::b(
                    &wpn,
                    "WeaponHasTag",
                    &[super::lobby_rtti::A::Name(CName::hashed("Throwable").0)],
                )
        } else {
            false
        };
        let exempt = v && (is_type("Wea_Fists") || is_type("Wea_Knife") || is_type("Wea_ShortBlade") || is_throwable);
        s.melee_for = cur;
        s.melee_was = v;
        s.melee_tdbid = id[0];
        s.melee_slot_exempt = exempt;
        v
    };
    // Lock `WeaponRight`/`WeaponLeft` local transform for non-cyberware held melee weapons (excluding bare fists,
    // knives, and throwables) across all non-bullet-deflect melee states (`MeleeBlock`, `MeleeDeflect`, `MeleeHold`,
    // `MeleeChargedHold`, `MeleeSafe`, `MeleePublicSafe`, `MeleeParried`, locomotion, etc.).
    if is_melee && ck == 0 && !s.melee_slot_exempt {
        let side = if unsafe { cvr_rig::vrik::weapon_arm::cvr_anim_weapon_in_left_hand() } { 0 } else { 1 };
        let key = if s.melee_tdbid != 0 { s.melee_tdbid } else { cur.unwrap_or(0) };
        let can_capture = if cvr_rig::vrik::melee_slot_lock::has_cached(key, side) {
            false
        } else {
            static IDLE_STATE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
            let idle = *IDLE_STATE.get_or_init(|| crate::script_call::enum_value("gamePSMMeleeWeapon", "Idle").unwrap_or(2));
            let mw = super::blade::psm_int(p, "MeleeWeapon").map(|v| v as i64).unwrap_or(-1);
            mw == idle && shared(154) < 0.25 && shared(160) < 0.25
        };
        cvr_rig::vrik::melee_slot_lock::set_active_melee(true, key, side, can_capture);
    } else {
        cvr_rig::vrik::melee_slot_lock::set_active_melee(false, 0, 1, false);
    }
    if !is_melee {
        guard_stats(s, p, false, false);
        s.guard_was_on = false;
        return;
    }
    let (Ok(_wp), Ok(_pp), Ok(fwd)) = (
        m::<[f32; 4]>(&wpn, "GetWorldPosition", &[]),
        m::<[f32; 4]>(p, "GetWorldPosition", &[]),
        Ok::<[f32; 4], String>(super::melee::direction(&wpn)),
    ) else {
        return;
    };
    let mut guard_on = false;
    if let Ok(pf) = m::<[f32; 4]>(p, "GetWorldForward", &[]) {
        let (pfx, pfy) = (f64::from(pf[0]), f64::from(pf[1]));
        let pfl = (pfx * pfx + pfy * pfy).sqrt();
        let (bx, by, bz) = (f64::from(fwd[0]), f64::from(fwd[1]), f64::from(fwd[2]));
        let bfl = (bx * bx + by * by + bz * bz).sqrt();
        if pfl > 0.001 && bfl > 0.001 {
            guard_on = (bx * pfx + by * pfy) / (pfl * bfl) < GUARD_THRUST_DOT;
        }
    }
    if guard_on && !s.guard_was_on {
        s.guard_parry_until = s.guard_clock + GUARD_PARRY_WINDOW;
    }
    s.guard_was_on = guard_on;
    if guard_on {
        let parry = s.guard_clock < s.guard_parry_until;
        guard_stats(s, p, parry, !parry);
    } else {
        guard_stats(s, p, false, false);
    }
}

/// VRWeaponAttached(): the player attached -- the loaded save's weapon is watched for.
pub(in crate::mechanics) fn attached() {
    ATTACHED.store(true, Ordering::Relaxed);
}

/// The mod's updateWeapon, with a player.
pub(in crate::mechanics) fn tick(dt: f32) {
    let dt = f64::from(dt);
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = guard.get_or_insert_with(|| State { left_prep_clock: 0.5, left_checked_at: -10.0, guard_parry_until: -1.0, ..Default::default() });
    s.clock += dt;
    if ATTACHED.swap(false, Ordering::Relaxed) {
        (s.restore_watch, s.restore_held) = (Some(RESTORE_WATCH), 0.0);
    }
    let p = player();
    if p.is_null() {
        // The modifiers belonged to the session that ended.
        s.guard_parry = Handle::null();
        s.guard_block = Handle::null();
        s.kick_mods.clear();
        s.kick_target = None;
        s.recoil_killed = None;
        s.left_killed = None;
        // the zoom sent again to the next session's shared block
        s.zoom_sent = None;
        s.blackwall_for = None;
        s.blackwall_was = false;
        cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.store(false, Ordering::Relaxed);
        super::attachment_recoil::reset();
        cvr_rig::vrik::melee_slot_lock::reset();
        return;
    }
    ensure_recoil_cam_hook();
    if let Err(e) = carry_tick(s, &p) {
        let _ = e;
    }
    if !s.installed {
        s.install_timer += dt;
        if s.install_timer > 3.0 {
            let r = native::<i32>("InstallVRProvInstrument", &[]).unwrap_or(0);
            let a = native::<i32>("InstallWeaponAimHook", &[]);
            log!("[CyberpunkVRPort_Weapon] InstallWeaponAimHook = {a:?}, InstallVRProvInstrument = {r} (from Rust)\n");
            s.installed = true;
        }
    }
    weapon_frame(s, &p, dt);
}

/// PlayerPuppet.OnDetach: drop cached stat-modifier handles and per-session keys before the old world tears down.
pub(in crate::mechanics) fn detach() {
    cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.store(false, Ordering::Relaxed);
    super::attachment_recoil::reset();
    cvr_rig::vrik::melee_slot_lock::reset();
    let mut dropped = None;
    {
        let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = guard.as_mut() {
            s.blackwall_for = None;
            s.blackwall_was = false;
            s.recoil_killed = None;
            s.kick_target = None;
            s.kick_back_seen.clear();
            s.left_killed = None;
            let prev_id = s.equip_id.take();
            if let Some(fam) = s.equip_loop_family.take() {
                super::melee::stop_weapon_loops(&Handle::null(), None, prev_id, fam, false);
            }
            s.equip_init = false;
            s.guard_was_on = false;
            s.melee_for = None;
            s.melee_tdbid = 0;
            s.melee_slot_exempt = false;
            s.kind_for = None;
            s.smart_key = None;
            s.smart_is = false;
            s.zoom_sent = None;
            dropped = Some((
                std::mem::take(&mut s.kick_mods),
                std::mem::replace(&mut s.guard_block, Handle::null()),
                std::mem::replace(&mut s.guard_parry, Handle::null()),
            ));
        }
    }
    drop(dropped);
}
/// The mod's onShutdown: the guard's modifiers never outlive the session.
pub(in crate::mechanics) fn shutdown() {
    super::attachment_recoil::reset();
    cvr_rig::vrik::melee_slot_lock::reset();
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(s) = guard.as_mut() {
        let p = player();
        if !p.is_null() {
            guard_stats(s, &p, false, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
        [
            a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
            a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
            a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
            a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
        ]
    }

    #[test]
    fn canonical_muzzle_quat_replaces_90deg_rotated_slot() {
        // Weapon root oriented horizontally; muzzle slot pitched +90 deg around local X
        // (mapping +Y -> +Z, matching Kang Tao L-69 Zhuo / Ba Xing Chong).
        let wq = [0.0, 0.0, 0.70710677, 0.70710677]; // +90 deg yaw around Z -> +Y points -X
        let pitch_90 = [0.70710677, 0.0, 0.0, 0.70710677];
        let mq = qmul(wq, pitch_90);
        let (out, dot) = canonical_muzzle_quat(mq, Some(wq));
        assert_eq!(out, wq);
        let d = dot.expect("rotated muzzle slot must report alignment dot");
        assert!(d.abs() < 1e-4, "expected ~0 dot, got {d}");
    }

    #[test]
    fn canonical_muzzle_quat_preserves_aligned_and_small_offset_slots() {
        let wq = [0.0, 0.0, 0.0, 1.0];
        let (out_same, dot_same) = canonical_muzzle_quat(wq, Some(wq));
        assert_eq!(out_same, wq);
        assert!(dot_same.is_none());

        // 10 deg pitch offset (cos 10 deg ≈ 0.985 >= 0.90) stays intact.
        let half = 5.0_f32.to_radians();
        let small = [half.sin(), 0.0, 0.0, half.cos()];
        let (out_small, dot_small) = canonical_muzzle_quat(small, Some(wq));
        assert_eq!(out_small, small);
        assert!(dot_small.is_none());
    }

    #[test]
    fn canonical_muzzle_quat_handles_missing_or_invalid_inputs() {
        let wq = [0.0, 0.0, 0.0, 1.0];
        let (out_zero, dot_zero) = canonical_muzzle_quat([0.0; 4], Some(wq));
        assert_eq!(out_zero, wq);
        assert!(dot_zero.is_none());

        let (out_no_wq, dot_no_wq) = canonical_muzzle_quat(wq, None);
        assert_eq!(out_no_wq, wq);
        assert!(dot_no_wq.is_none());
    }
}
