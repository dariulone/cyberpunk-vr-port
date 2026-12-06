//! Diegetic 3D Weapon & Attachment Spawner Wall behind the H10 2nd Amendment shooting booths.
//!
//! Features:
//! - Zero black-window flash: spawns underground (`z - 40 m`), prewarms `display_on()` for 4 frames while
//!   `menu_surface.rs::rebind()` binds the `DynamicTexture`, then moves smoothly into place behind the booths.
//! - Weapon & attachment preview icons resolved via `UIInventoryItemsManager.ResolveItemIconName` + `UIIcon_Record`
//!   and aspect-fitted cleanly via `GetDesiredSize()`.
//! - Categories cover all Cyberpunk 2077 + PL firearms including `Wea_Rifle` (Assault Rifles) and `Wea_ShotgunDual`
//!   (Double-Barrel Shotguns).
//! - Pre-spawn weapon configurator: click a weapon family (e.g. `Unity`, `Ajax`) -> click a variant card ->
//!   optionally attach scopes, muzzles, or compatible 2.x weapon mods (or remove them individually) BEFORE pressing
//!   `SPAWN WEAPON` (and live-modify attachments on an already-spawned weapon too).
//! - Smooth masked vertical scrolling (`lobby_scroll::View` + tactile grabbable right-hand scrollbar slider +
//!   drag-to-scroll + right-stick scroll) replacing Prev/Next pagination.
//! - Correct 1-based VR hand haptics (`h + 1`, `21 = hover`, `20 = click`, `22 = slider step`).

use super::belt::V3;
use super::lobby_ink::{self as ink, C3};
use super::lobby_rtti::{self as rt, Val, A};
use super::lobby_scroll::{Style as ScrollStyle, View as ScrollView};
use super::lobby_spawn::{self as sp, Surface};
use super::menu_ink;
use super::menu_locale as loc;
use super::shooting_range::{BOOTHS, RANGE_FWD, RANGE_RIGHT, RANGE_UP};
use crate::script_call::Value;
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::collections::{BTreeMap, HashSet};

const ENT: &str = "vrport\\ui\\vr_menu.ent";
const UI_COMP: &str = "vrp_menu_ui";
const TAG_WALL: &str = "VRRangeSpawnerWall";
const HIDE_DEPTH: f64 = 40.0;
const WARM_TICKS: u8 = 4;

const CW: f64 = 3200.0;
const CH: f64 = 1600.0;
const WIDTH_M: f64 = 2.28;
const HEIGHT_M: f64 = 1.14;
const MAX_RAY_M: f64 = 3.8;

const HAPTIC_CLICK: i32 = 20;
const HAPTIC_HOVER: i32 = 21;
const HAPTIC_STEP: i32 = 22;

const BG_DARK: C3 = [0.04, 0.06, 0.09];
const BG_PANEL: C3 = [0.06, 0.09, 0.13];
const BG_CARD: C3 = [0.08, 0.12, 0.17];
const BG_CARD_HOV: C3 = [0.14, 0.25, 0.36];
const BG_ACTIVE: C3 = [0.10, 0.36, 0.28];
const BG_SPAWN: C3 = [0.11, 0.44, 0.30];
const ACCENT_CYAN: C3 = [0.22, 0.88, 0.96];
const ACCENT_GOLD: C3 = [0.98, 0.78, 0.22];
const ACCENT_RED: C3 = [0.94, 0.28, 0.28];
const ACCENT_GREEN: C3 = [0.25, 0.94, 0.56];
const TEXT_MAIN: C3 = [0.95, 0.98, 1.0];
const TEXT_DIM: C3 = [0.62, 0.72, 0.82];

const CATS: [(&str, &str, &[&str]); 10] = [
    ("ВСЕ", "ALL", &[]),
    ("С ДВУХ РУК", "DUAL WIELD", &["__DUAL__"]),
    ("ПИСТОЛЕТЫ", "PISTOLS", &["Handgun"]),
    ("РЕВОЛЬВЕРЫ", "REVOLVERS", &["Revolver"]),
    ("ПП", "SMGS", &["SubmachineGun"]),
    ("ШТУРМОВЫЕ", "ASSAULT", &["Rifle", "AssaultRifle"]),
    ("ТОЧНЫЕ", "PRECISION", &["PrecisionRifle"]),
    ("СНАЙПЕР.", "SNIPER", &["SniperRifle"]),
    ("ДРОБОВИКИ", "SHOTGUNS", &["Shotgun", "ShotgunDual"]),
    ("ПУЛЕМЁТЫ", "LMGS", &["LightMachineGun"]),
];

pub(super) enum Action {
    SpawnWeapon {
        record: u64,
        name: String,
        parts: Vec<(u64, String)>,
        dual_left: Option<(u64, Vec<(u64, String)>)>,
    },
    InstallPart { record: u64, slot: String },
    RemovePart { slot: String },
    ClearGear,
}

#[derive(Clone, Copy)]
struct IconRef {
    atlas: u64,
    part: u64,
}

struct FitImg {
    widget: Handle,
    cx: f64,
    cy: f64,
    w: f64,
    h: f64,
    op: f64,
}

#[derive(Clone)]
struct Variant {
    record: u64,
    record_name: String,
    label: String,
    iconic: bool,
    can_dual_wield: bool,
    score: i32,
    icon: Option<IconRef>,
}

#[derive(Clone)]
struct Family {
    key: String,
    kind: String,
    name: String,
    icon: Option<IconRef>,
    variants: Vec<Variant>,
}

#[derive(Clone)]
struct PartEntry {
    record: u64,
    name: String,
    placement_slots: Vec<u64>,
    cat: PartCat,
    icon: Option<IconRef>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PartCat {
    Scope,
    Muzzle,
    Mod,
}

impl PartCat {
    fn index(self) -> usize {
        match self {
            PartCat::Scope => 0,
            PartCat::Muzzle => 1,
            PartCat::Mod => 2,
        }
    }
    fn label(self) -> String {
        match self {
            PartCat::Scope => loc::tr("ПРИЦЕЛ / ОПТИКА", "SCOPE / OPTIC"),
            PartCat::Muzzle => loc::tr("ДУЛО / ГЛУШИТЕЛЬ", "MUZZLE / SILENCER"),
            PartCat::Mod => loc::tr("МОДИФИКАЦИЯ", "WEAPON MOD"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Families,
    Variants(usize),
    Configure(usize, usize), // (family_idx, variant_idx)
}

#[derive(Clone)]
struct HitBtn {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    in_scroll: bool,
    kind: BtnKind,
    bg: Handle,
    base_col: C3,
}

#[derive(Clone)]
enum BtnKind {
    GoFamilies,
    ClearGear,
    Cat(usize),
    OpenFamily(usize),
    SelectVariant(usize, usize),
    BackToVariants(usize),
    PartTab(PartCat),
    StagePart { cat: PartCat, record: u64, name: String, slot: String },
    ClearStaged(PartCat),
    ToggleDualMode,
    PinLeftGun,
    ClearPinnedLeft,
    SpawnConfigured,
}

#[derive(Clone, Copy, Default)]
struct ScrollRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    bar_x: f64,
    bar_w: f64,
}

struct ScrollUi {
    rect: ScrollRect,
    view: ScrollView,
    bar_track: Handle,
    bar_thumb: Handle,
    thumb_h: f64,
    last_step_bucket: i32,
}

#[derive(Clone, Copy, Default)]
struct DragState {
    kind: u8, // 0=none, 1=pending_content, 2=dragging_content, 3=dragging_thumb
    y0: f64,
}

pub(super) struct SpawnerWall {
    surf: Surface,
    /// 0=spawning underground, 1=prewarming display_on underground (4 ticks), 2=placed at wall opacity=0 waiting painted(), 3=live visible!
    stage: u8,
    warm_ticks: u8,
    ready: bool,
    cursor: [sp::MenuCursor; 2],
    fits: Vec<FitImg>,
    // Incremental TweakDB catalogs
    wpn_ids: Vec<u64>,
    wpn_cursor: usize,
    wpn_map: BTreeMap<String, Family>,
    families: Vec<Family>,
    part_ids: Vec<u64>,
    part_cursor: usize,
    parts: Vec<PartEntry>,
    catalog_done: bool,
    // UI state
    mode: ViewMode,
    cat_idx: usize,
    part_tab: PartCat,
    /// Staged pre-spawn attachments: [Scope, Muzzle, Mod] = Option<(part_record, display_name, slot_name)>
    staged: [Option<(u64, String, String)>; 3],
    /// Dual-wield toggle on Configure screen + optional pinned custom left-hand weapon (record, name, staged parts).
    dual_mode: bool,
    pinned_left: Option<(u64, String, Vec<(u64, String)>)>,
    /// Compatible slot IDs & part IDs cached for the currently configured weapon record.
    compat_weapon_rec: u64,
    compat_scope_ids: HashSet<u64>,
    compat_muzzle_ids: HashSet<u64>,
    compat_mod_slots: Vec<u64>,
    compat_has_scope: bool,
    compat_has_muzzle: bool,
    compat_has_mod: bool,
    dirty: bool,
    last_loaned_rec: u64,
    scroll: Option<ScrollUi>,
    btns: Vec<HitBtn>,
    hover_idx: [Option<usize>; 2],
    trig_prev: [bool; 2],
    poke_prev: [bool; 2],
    drag: [DragState; 2],
    wants_trig: bool,
}

impl Default for SpawnerWall {
    fn default() -> Self {
        Self {
            surf: Surface::default(),
            stage: 0,
            warm_ticks: 0,
            ready: false,
            cursor: Default::default(),
            fits: Vec::new(),
            wpn_ids: Vec::new(),
            wpn_cursor: 0,
            wpn_map: BTreeMap::new(),
            families: Vec::new(),
            part_ids: Vec::new(),
            part_cursor: 0,
            parts: Vec::new(),
            catalog_done: false,
            mode: ViewMode::Families,
            cat_idx: 0,
            part_tab: PartCat::Scope,
            staged: [None, None, None],
            dual_mode: false,
            pinned_left: None,
            compat_weapon_rec: 0,
            compat_scope_ids: HashSet::new(),
            compat_muzzle_ids: HashSet::new(),
            compat_mod_slots: Vec::new(),
            compat_has_scope: false,
            compat_has_muzzle: false,
            compat_has_mod: false,
            dirty: true,
            last_loaned_rec: 0,
            scroll: None,
            btns: Vec::new(),
            hover_idx: [None; 2],
            trig_prev: [false; 2],
            poke_prev: [false; 2],
            drag: [DragState::default(); 2],
            wants_trig: false,
        }
    }
}

fn wall_pose() -> (V3, V3, V3) {
    let mid = [
        0.5 * (BOOTHS[1][0] + BOOTHS[2][0]),
        0.5 * (BOOTHS[1][1] + BOOTHS[2][1]),
        BOOTHS[1][2] + 1.58,
    ];
    let center = sp::sub(mid, sp::mul(RANGE_FWD, 2.35));
    let right = [-RANGE_RIGHT[0], -RANGE_RIGHT[1], 0.0];
    let up = RANGE_UP;
    (center, right, up)
}

fn hidden_pose() -> (V3, V3, V3) {
    let (c, r, u) = wall_pose();
    ([c[0], c[1], c[2] - HIDE_DEPTH], r, u)
}

fn record_by_id(id: u64) -> Handle {
    rt::static_obj("TweakDBInterface", "GetItemRecord", &[A::Name(id)])
}

fn resolve_icon(tdbid: u64, rec: &Handle) -> Option<IconRef> {
    let name = rt::static_call("UIInventoryItemsManager", "ResolveItemIconName", &[A::Name(tdbid), A::H(rec), A::B(false)])
        .map(|o| Val::of(&o).text())
        .unwrap_or_default();
    if name.is_empty() || name == "None" {
        return None;
    }
    let tid = super::menu_rt::tdb(&name);
    let icon = super::menu_gpdata::image(tid)?;
    if icon.atlas == 0 || icon.part == 0 {
        return None;
    }
    Some(IconRef { atlas: icon.atlas, part: icon.part })
}

fn localized(key: u64) -> Option<String> {
    if key == 0 {
        return None;
    }
    let out = rt::global_call("GetLocalizedTextByKey", &[A::Name(key)])?;
    let t = Val::of(&out).text();
    (!t.is_empty() && !t.starts_with("LocKey#")).then_some(t)
}

fn pretty_kind(kind: &str) -> String {
    match kind {
        "Handgun" => loc::tr("ПИСТОЛЕТ", "PISTOL"),
        "Revolver" => loc::tr("РЕВОЛЬВЕР", "REVOLVER"),
        "SubmachineGun" => loc::tr("ПП", "SMG"),
        "Rifle" | "AssaultRifle" => loc::tr("ШТУРМОВАЯ ВИНТОВКА", "ASSAULT RIFLE"),
        "PrecisionRifle" => loc::tr("ТОЧНАЯ ВИНТОВКА", "PRECISION RIFLE"),
        "SniperRifle" => loc::tr("СНАЙПЕРСКАЯ ВИНТОВКА", "SNIPER RIFLE"),
        "Shotgun" => loc::tr("ДРОБОВИК", "SHOTGUN"),
        "ShotgunDual" => loc::tr("ДВУСТВОЛКА", "DOUBLE SHOTGUN"),
        "LightMachineGun" => loc::tr("ПУЛЕМЁТ", "LMG"),
        _ => loc::tr("ОРУЖИЕ", "FIREARM"),
    }
}

fn family_matches_cat(f: &Family, want: &[&str]) -> bool {
    if want.is_empty() {
        return true;
    }
    if want == ["__DUAL__"] {
        return f.variants.iter().any(|v| v.can_dual_wield);
    }
    want.contains(&f.kind.as_str())
}

fn clean_variant_label(record_name: &str, fam_name: &str, disp: Option<String>, iconic: bool) -> String {
    let raw = record_name.trim_start_matches("Items.").trim_start_matches("Preset_");
    if let Some(d) = disp {
        if d.to_lowercase() != fam_name.to_lowercase() {
            return if iconic { format!("* {d}") } else { d };
        }
    }
    let suffix = raw.split_once('_').map_or(raw, |(_, rest)| rest).replace('_', " ");
    if iconic { format!("* {suffix}") } else { suffix }
}

impl SpawnerWall {
    pub(super) fn is_ready(&self) -> bool {
        self.ready
    }
    pub(super) fn family_count(&self) -> usize {
        self.families.len()
    }
    pub(super) fn wants_trigger(&self) -> bool {
        self.wants_trig
    }
    pub(super) fn cat_family_count(&self, cat_name: &str) -> usize {
        let Some(&(_, _, want)) = CATS.iter().find(|(_, en, _)| en.eq_ignore_ascii_case(cat_name)) else {
            return 0;
        };
        self.families.iter().filter(|f| family_matches_cat(f, want)).count()
    }

    pub(super) fn despawn_all(&mut self) {
        sp::delete(self.surf.id.take());
        self.surf = Surface::default();
        self.stage = 0;
        self.warm_ticks = 0;
        self.ready = false;
        self.scroll = None;
        self.btns.clear();
        self.fits.clear();
        self.cursor = Default::default();
        self.dirty = true;
        self.wants_trig = false;
        self.drag = [DragState::default(); 2];
    }

    fn build_catalog_step(&mut self) {
        if self.catalog_done {
            return;
        }
        let db = red4ext_abi::tweakdb::get();
        if db.is_null() {
            return;
        }
        if self.wpn_ids.is_empty() {
            if let Some(cls) = crate::script_call::class_any("gamedataWeaponItem_Record") {
                // SAFETY: live TweakDB & valid record class.
                self.wpn_ids = unsafe { red4ext_abi::tweakdb::record_ids_of_type(db, (cls as *const red4ext_abi::rtti::Class).cast()) };
            }
        }
        if self.part_ids.is_empty() {
            if let Some(cls) = crate::script_call::class_any("gamedataItem_Record") {
                // SAFETY: live TweakDB & valid record class.
                self.part_ids = unsafe { red4ext_abi::tweakdb::record_ids_of_type(db, (cls as *const red4ext_abi::rtti::Class).cast()) };
            }
        }
        let tag = |r: &Handle, t: &str| rt::call(r, "TagsContains", &[A::Name(CName::hashed(t).0)]).is_some_and(|v| Val::of(&v).bool());
        if self.wpn_cursor < self.wpn_ids.len() {
            let end = (self.wpn_cursor + 80).min(self.wpn_ids.len());
            for i in self.wpn_cursor..end {
                let id = self.wpn_ids[i];
                let r = record_by_id(id);
                if r.is_null() {
                    continue;
                }
                let Some(name) = super::weapon::tdbid_name(id) else { continue };
                if !name.starts_with("Items.Preset_") || name.contains("_inline") || name.contains("Craftable") || name.contains("Hard_") || name.contains("NPC") || name.contains("HMG_Chopper") {
                    continue;
                }
                if tag(&r, "HideInUI") || tag(&r, "IgnoreInventory") || tag(&r, "Left_Hand") {
                    continue;
                }
                let itype = rt::obj(&r, "ItemType", &[]);
                let kind_raw = rt::call(&itype, "Name", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let Some(kind) = kind_raw.strip_prefix("Wea_") else { continue };
                if !CATS.iter().any(|(_, _, cs)| cs.contains(&kind)) {
                    continue;
                }
                let app = rt::call(&r, "AppearanceResourceName", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let friendly = rt::call(&r, "FriendlyName", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let audio = rt::call(&r, "AudioName", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let fam_key = if let Some(canon) = super::weapon::canonical_family(&name, &friendly, &app, &audio) {
                    // Group all iconic/reskinned variants (e.g. Kyubi X-MOD2, Crash/Archangel/Rosco -> overture,
                    // Mancinella/Doom Doom -> nova, Bald Eagle/Taigan -> metel) cleanly under one base family card!
                    format!("{kind}::{canon}")
                } else if !app.is_empty() {
                    format!("{kind}::{app}")
                } else {
                    format!("{kind}::{}", name.trim_start_matches("Items.Preset_").split('_').next().unwrap_or(&name))
                };
                let iconic = tag(&r, "IconicWeapon");
                let can_dual_wield = tag(&r, "DualWield");
                let disp_key = super::menu_rt::id(&r, "DisplayName", &[]);
                let disp = localized(disp_key);
                let icon = resolve_icon(id, &r);
                let mut score = 0;
                if name.ends_with("_Default") {
                    score += 10;
                }
                if !iconic {
                    score += 4;
                }
                if name.contains("_Military") || name.contains("_Neon") || name.contains("_Pimp") {
                    score += 2;
                }
                let entry = self.wpn_map.entry(fam_key.clone()).or_insert_with(|| Family {
                    key: fam_key.clone(),
                    kind: kind.to_string(),
                    name: disp.clone().unwrap_or_else(|| name.trim_start_matches("Items.Preset_").split('_').next().unwrap_or(&name).to_string()),
                    icon,
                    variants: Vec::new(),
                });
                if entry.icon.is_none() && icon.is_some() {
                    entry.icon = icon;
                }
                // Always prefer the canonical non-iconic base variant's DisplayName & icon (or non-iconic over iconic)
                // so iconic skins never hijack a base family card's name/image.
                let is_best_base = (!iconic && name.ends_with("_Default"))
                    || (!iconic && !entry.variants.iter().any(|v| !v.iconic));
                if is_best_base {
                    if let Some(d) = &disp {
                        entry.name = d.clone();
                    }
                    if icon.is_some() {
                        entry.icon = icon;
                    }
                }
                let lbl = clean_variant_label(&name, &entry.name, disp, iconic);
                if !entry.variants.iter().any(|v| v.record_name == name || v.label == lbl) {
                    entry.variants.push(Variant { record: id, record_name: name, label: lbl, iconic, can_dual_wield, score, icon });
                }
            }
            self.wpn_cursor = end;
            return;
        }
        if self.part_cursor < self.part_ids.len() {
            let end = (self.part_cursor + 200).min(self.part_ids.len());
            for i in self.part_cursor..end {
                let id = self.part_ids[i];
                let Some(name) = super::weapon::tdbid_name(id) else { continue };
                if !name.starts_with("Items.")
                    || name.contains("_inline")
                    || name.contains("Craftable")
                    || name.contains("Generated")
                    || name.contains("Recipe")
                    || name.contains("Dummy")
                {
                    continue;
                }
                let r = record_by_id(id);
                if r.is_null()
                    || !rt::call(&r, "IsPart", &[]).is_some_and(|v| Val::of(&v).bool())
                    || tag(&r, "HideInUI")
                    || tag(&r, "IgnoreInventory")
                    || tag(&r, "DummyPart")
                    || tag(&r, "parentPart")
                {
                    continue;
                }
                let itype = rt::obj(&r, "ItemType", &[]);
                let tname = rt::call(&itype, "Name", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let lower_name = name.to_ascii_lowercase();
                let is_lower_tier = lower_name.ends_with("_common")
                    || lower_name.ends_with("_uncommon")
                    || lower_name.ends_with("_rare")
                    || lower_name.ends_with("_epic")
                    || lower_name.ends_with("_base");
                let cat = match tname.as_str() {
                    "Prt_Scope" | "Prt_ShortScope" | "Prt_LongScope" | "Prt_PowerSniperScope" | "Prt_TechSniperScope" => {
                        // Keep base (non-tiered) and iconic _legendary scope records; skip lower quality duplicates.
                        if is_lower_tier {
                            continue;
                        }
                        PartCat::Scope
                    }
                    "Prt_Muzzle" | "Prt_HandgunMuzzle" | "Prt_RifleMuzzle" => {
                        // Keep base (non-tiered) and iconic _legendary muzzle records; skip lower quality duplicates.
                        if is_lower_tier {
                            continue;
                        }
                        PartCat::Muzzle
                    }
                    "Prt_Mod"
                    | "Prt_RangedMod"
                    | "Prt_PowerMod"
                    | "Prt_TechMod"
                    | "Prt_SmartMod"
                    | "Prt_HandgunMod"
                    | "Prt_AR_SMG_LMGMod"
                    | "Prt_Precision_Sniper_RifleMod"
                    | "Prt_ShotgunMod" => {
                        // Keep Tier 5 (_Legendary) or non-tiered ranged mods (e.g. Chimera), skipping lower tiers.
                        if is_lower_tier {
                            continue;
                        }
                        PartCat::Mod
                    }
                    _ => continue,
                };
                let disp_key = super::menu_rt::id(&r, "DisplayName", &[]);
                // Skip abstract base templates (e.g. Items.Mod / Items.TechWeaponMod) that lack a localized player-facing name.
                let Some(disp) = localized(disp_key) else { continue };
                if disp.trim().is_empty() {
                    continue;
                }
                let icon = resolve_icon(id, &r);
                let mut placement_slots = Vec::new();
                let nslots = rt::num(&r, "GetPlacementSlotsCount", &[]).unwrap_or(0.0) as i32;
                for si in 0..nslots {
                    let srec = rt::obj(&r, "GetPlacementSlotsItemHandle", &[A::N(f64::from(si))]);
                    if !srec.is_null() {
                        let sid = super::menu_rt::id(&srec, "GetID", &[]);
                        if sid != 0 {
                            placement_slots.push(sid);
                        }
                    }
                }
                // Keep every unique record ID (deduplicating display names happens per weapon AFTER compatibility filtering
                // so distinct scope/muzzle base records never shadow each other in the global catalog).
                if !self.parts.iter().any(|p| p.record == id) {
                    self.parts.push(PartEntry { record: id, name: disp, placement_slots, cat, icon });
                }
            }
            self.part_cursor = end;
            return;
        }
        let mut fams: Vec<Family> = std::mem::take(&mut self.wpn_map).into_values().filter(|f| !f.variants.is_empty()).collect();
        for f in &mut fams {
            f.variants.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.iconic.cmp(&b.iconic)).then_with(|| a.label.cmp(&b.label)));
            if f.icon.is_none() {
                f.icon = f.variants.iter().find_map(|v| v.icon);
            }
        }
        fams.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.families = fams;
        self.parts.sort_by(|a, b| {
            let a_leg = super::weapon::tdbid_name(a.record).is_some_and(|n| n.to_ascii_lowercase().ends_with("_legendary"));
            let b_leg = super::weapon::tdbid_name(b.record).is_some_and(|n| n.to_ascii_lowercase().ends_with("_legendary"));
            (a.cat as u8).cmp(&(b.cat as u8)).then(a_leg.cmp(&b_leg)).then_with(|| a.name.cmp(&b.name))
        });
        self.catalog_done = true;
        self.dirty = true;
        let ar_n = self.cat_family_count("ASSAULT");
        let sg_n = self.cat_family_count("SHOTGUNS");
        let dw_n = self.cat_family_count("DUAL WIELD");
        log!(
            "[Range] spawner catalog ready: {} weapon families (ASSAULT={ar_n}, SHOTGUNS={sg_n}, DUAL={dw_n}), {} attachments\n",
            self.families.len(),
            self.parts.len()
        );
    }

    fn collect_blueprint_slots(elem: &Handle, out: &mut HashSet<u64>, depth: u32) {
        if elem.is_null() || depth > 8 {
            return;
        }
        let slot = rt::obj(elem, "Slot", &[]);
        if !slot.is_null() {
            let sid = super::menu_rt::id(&slot, "GetID", &[]);
            if sid != 0 {
                out.insert(sid);
            }
        }
        let n = rt::num(elem, "GetChildElementsCount", &[]).unwrap_or(0.0) as i32;
        for i in 0..n {
            let child = rt::obj(elem, "GetChildElementsItemHandle", &[A::N(f64::from(i))]);
            Self::collect_blueprint_slots(&child, out, depth + 1);
        }
    }

    /// Inspect `gamedataWeaponItem_Record` Blueprint, SlotPartList (full, uncapped), and SlotPartListPreset (including
    /// DummyPart / parentPart blocked slots) so ONLY attachments that genuinely mount on this weapon are offered.
    fn refresh_compat(&mut self, weapon_rec: u64) {
        if self.compat_weapon_rec == weapon_rec {
            return;
        }
        self.compat_weapon_rec = weapon_rec;
        self.compat_scope_ids.clear();
        self.compat_muzzle_ids.clear();
        self.compat_mod_slots.clear();
        self.compat_has_scope = false;
        self.compat_has_muzzle = false;
        self.compat_has_mod = false;
        let r = record_by_id(weapon_rec);
        if r.is_null() {
            return;
        }
        let scope_tid = super::menu_rt::tdb("AttachmentSlots.Scope");
        let muzzle_tid = super::menu_rt::tdb("AttachmentSlots.PowerModule");
        let tag = |rec: &Handle, t: &str| rt::call(rec, "TagsContains", &[A::Name(CName::hashed(t).0)]).is_some_and(|v| Val::of(&v).bool());

        let mut bp_slots: HashSet<u64> = HashSet::new();
        let mut all_slots: HashSet<u64> = HashSet::new();
        let mut blocked_slots: HashSet<u64> = HashSet::new();

        // 0. Blueprint tree: authoritative list of attachment/mod slots the weapon blueprint supports.
        let bp = rt::obj(&r, "Blueprint", &[]);
        if !bp.is_null() {
            let root = rt::obj(&bp, "RootElementHandle", &[]);
            Self::collect_blueprint_slots(&root, &mut bp_slots, 0);
            all_slots.extend(bp_slots.iter().copied());
        }

        // 1. SlotPartList (NO .min(64) truncation — walk every compatible scope & muzzle ID!)
        let n1 = rt::num(&r, "GetSlotPartListCount", &[]).unwrap_or(0.0) as i32;
        for i in 0..n1 {
            let entry = rt::obj(&r, "GetSlotPartListItemHandle", &[A::N(f64::from(i))]);
            if entry.is_null() {
                continue;
            }
            let slot = rt::obj(&entry, "Slot", &[]);
            let sid = super::menu_rt::id(&slot, "GetID", &[]);
            if sid != 0 {
                all_slots.insert(sid);
            }
            let nparts = rt::num(&entry, "GetItemPartListCount", &[]).unwrap_or(0.0) as i32;
            for j in 0..nparts {
                let p = rt::obj(&entry, "GetItemPartListItemHandle", &[A::N(f64::from(j))]);
                let item = rt::obj(&p, "Item", &[]);
                let pid = super::menu_rt::id(&item, "GetID", &[]);
                if pid == 0 {
                    continue;
                }
                if sid == scope_tid {
                    self.compat_scope_ids.insert(pid);
                } else if sid == muzzle_tid {
                    self.compat_muzzle_ids.insert(pid);
                }
            }
        }

        // 2. SlotPartListPreset (detect DummyPart / parentPart blocked slots + preset part lists)
        let n2 = rt::num(&r, "GetSlotPartListPresetCount", &[]).unwrap_or(0.0) as i32;
        for i in 0..n2 {
            let entry = rt::obj(&r, "GetSlotPartListPresetItemHandle", &[A::N(f64::from(i))]);
            if entry.is_null() {
                continue;
            }
            let slot = rt::obj(&entry, "Slot", &[]);
            let sid = super::menu_rt::id(&slot, "GetID", &[]);
            if sid != 0 {
                all_slots.insert(sid);
            }
            let preset_item = rt::obj(&entry, "ItemPartPresetHandle", &[]);
            let mut is_blocked = false;
            if !preset_item.is_null() {
                let pid = super::menu_rt::id(&preset_item, "GetID", &[]);
                let pname = super::weapon::tdbid_name(pid).unwrap_or_default();
                if tag(&preset_item, "DummyPart") || tag(&preset_item, "parentPart") || pname.contains("Dummy") {
                    is_blocked = true;
                    if sid != 0 {
                        blocked_slots.insert(sid);
                    }
                }
            }
            if !is_blocked {
                let nparts = rt::num(&entry, "GetItemPartListCount", &[]).unwrap_or(0.0) as i32;
                for j in 0..nparts {
                    let p = rt::obj(&entry, "GetItemPartListItemHandle", &[A::N(f64::from(j))]);
                    let item = rt::obj(&p, "Item", &[]);
                    let pid = super::menu_rt::id(&item, "GetID", &[]);
                    if pid != 0 {
                        if sid == scope_tid {
                            self.compat_scope_ids.insert(pid);
                        } else if sid == muzzle_tid {
                            self.compat_muzzle_ids.insert(pid);
                        }
                    }
                }
            }
        }

        // 3. Finalize strictly supported categories: require Blueprint support (when present) AND at least one real mountable part!
        let bp_has = |sid: u64| bp_slots.is_empty() || bp_slots.contains(&sid);
        self.compat_has_scope = bp_has(scope_tid)
            && !blocked_slots.contains(&scope_tid)
            && self.parts.iter().any(|p| p.cat == PartCat::Scope && self.compat_scope_ids.contains(&p.record));
        self.compat_has_muzzle = bp_has(muzzle_tid)
            && !blocked_slots.contains(&muzzle_tid)
            && self.parts.iter().any(|p| p.cat == PartCat::Muzzle && self.compat_muzzle_ids.contains(&p.record));
        for sid in all_slots {
            if blocked_slots.contains(&sid) || !bp_has(sid) {
                continue;
            }
            let Some(sname) = super::weapon::tdbid_name(sid) else { continue };
            if sname.contains("WeaponMod")
                && !sname.contains("Iconic")
                && !sname.contains("Melee")
                && !sname.contains("Blade")
                && !sname.contains("Blunt")
                && !sname.contains("Throwable")
            {
                self.compat_mod_slots.push(sid);
            }
        }
        self.compat_mod_slots.sort();
        self.compat_has_mod = !self.compat_mod_slots.is_empty()
            && self.parts.iter().any(|p| p.cat == PartCat::Mod && p.placement_slots.iter().any(|ps| self.compat_mod_slots.contains(ps)));
    }

    fn cat_supported(&self, cat: PartCat) -> bool {
        match cat {
            PartCat::Scope => self.compat_has_scope,
            PartCat::Muzzle => self.compat_has_muzzle,
            PartCat::Mod => self.compat_has_mod,
        }
    }

    fn first_supported_tab(&self) -> PartCat {
        if self.compat_has_scope {
            PartCat::Scope
        } else if self.compat_has_muzzle {
            PartCat::Muzzle
        } else if self.compat_has_mod {
            PartCat::Mod
        } else {
            PartCat::Scope
        }
    }

    fn filtered_parts_for(&self, cat: PartCat) -> Vec<PartEntry> {
        if !self.cat_supported(cat) {
            return Vec::new();
        }
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for p in &self.parts {
            if p.cat != cat {
                continue;
            }
            let compat = match cat {
                PartCat::Scope => self.compat_scope_ids.contains(&p.record),
                PartCat::Muzzle => self.compat_muzzle_ids.contains(&p.record),
                PartCat::Mod => p.placement_slots.iter().any(|ps| self.compat_mod_slots.contains(ps)),
            };
            if !compat {
                continue;
            }
            if seen_names.insert(p.name.to_lowercase()) {
                out.push(p.clone());
            }
        }
        out
    }

    fn resolve_part_slot(&self, p: &PartEntry) -> Option<String> {
        match p.cat {
            PartCat::Scope => (self.compat_has_scope && self.compat_scope_ids.contains(&p.record))
                .then(|| "AttachmentSlots.Scope".to_string()),
            PartCat::Muzzle => (self.compat_has_muzzle && self.compat_muzzle_ids.contains(&p.record))
                .then(|| "AttachmentSlots.PowerModule".to_string()),
            PartCat::Mod => {
                for &ps in &p.placement_slots {
                    if self.compat_mod_slots.contains(&ps) {
                        if let Some(name) = super::weapon::tdbid_name(ps) {
                            return Some(name);
                        }
                    }
                }
                None
            }
        }
    }

    /// Exact `menu_wheel.rs` (`612bd89fc` / `e1fffa87c`) 3-stage zero-black-flash reveal:
    /// 1. Spawn underground (`z - 40 m`), set `visualScale`, set `opacity(0.0)`, call `display_on()` underground so
    ///    the new render proxy binds its `DynamicTexture` completely out of sight (4 frames).
    /// 2. Move into place at `wall_pose()` STILL at `opacity(0.0)` (additive shader = 100% transparent, zero black quad!)
    ///    and build the catalog UI so `ink` paints the texture inside the active frustum.
    /// 3. The instant `surf.painted()` (`VRMenuSurfaceReady`) returns `true`, flip `opacity(1.0)`!
    fn ensure_spawned(&mut self, loaned_rec: u64, loaned_name: &str) -> bool {
        let (center, right, up) = wall_pose();
        let (hc, hr, hu) = hidden_pose();
        if self.surf.id.is_none() {
            self.surf.id = sp::spawn_tagged(ENT, "", hc, sp::quad_pose(hr, hu), &[TAG_WALL]);
            self.stage = 0;
            self.warm_ticks = 0;
            self.ready = false;
            return false;
        }
        if !self.surf.resolve(UI_COMP) {
            return false;
        }
        if let Some(p) = unsafe { crate::script_call::property(self.surf.comp.instance, "glitchValue") } {
            unsafe { *(p as *mut f32) = 0.0 };
        }
        match self.stage {
            0 => {
                // Prewarm underground with opacity 0.0!
                let disp = sp::find_comp(&self.surf.entity, "display");
                if !disp.is_null() {
                    if let Some(p) = unsafe { crate::script_call::property(disp.instance, "visualScale") } {
                        unsafe { *(p as *mut [f32; 3]) = [WIDTH_M as f32, HEIGHT_M as f32, 1.0] };
                    }
                }
                ink::opacity(&self.surf.root, 0.0);
                if self.surf.display_on() {
                    self.stage = 1;
                    self.warm_ticks = 0;
                }
                false
            }
            1 => {
                self.warm_ticks = self.warm_ticks.saturating_add(1);
                if self.warm_ticks >= WARM_TICKS && self.catalog_done {
                    // Render proxy is now bound to our transparent 0-opacity DynamicTexture: move into frustum to paint!
                    if self.dirty {
                        self.redraw(loaned_rec, loaned_name);
                    }
                    ink::opacity(&self.surf.root, 0.0);
                    sp::set_world(&self.surf.entity, center, sp::quad_pose(right, up));
                    self.stage = 2;
                    self.warm_ticks = 0;
                }
                false
            }
            2 => {
                self.warm_ticks = self.warm_ticks.saturating_add(1);
                self.fit_icons();
                if (self.warm_ticks >= 6 && self.surf.painted() && self.fits.is_empty()) || self.warm_ticks >= 25 {
                    ink::opacity(&self.surf.root, 1.0);
                    self.stage = 3;
                    self.ready = true;
                }
                self.ready
            }
            _ => true,
        }
    }

    fn queue_icon(&mut self, parent: &Handle, icon: Option<IconRef>, cx: f64, cy: f64, pw: f64, ph: f64, op: f64) {
        let Some(ic) = icon else { return };
        let pic = menu_ink::image_raw(parent, cx, cy, 1.0, 1.0, ic.atlas, ic.part, Some([1.0, 1.0, 1.0]), 0.001);
        ink::call(&pic, "SetFitToContent", &[Value::Bool(true)]);
        ink::v2(&pic, "SetRenderTransformPivot", 0.0, 0.0);
        ink::v2(&pic, "SetScale", 0.001, 0.001);
        self.fits.push(FitImg { widget: pic, cx, cy, w: pw, h: ph, op });
    }

    fn fit_icons(&mut self) {
        self.fits.retain(|f| {
            let Some(o0) = rt::call(&f.widget, "GetDesiredSize", &[]) else { return true };
            let v = Val::of(&o0);
            let sx = v.f("X").and_then(|x| x.num()).unwrap_or(0.0);
            let sy = v.f("Y").and_then(|x| x.num()).unwrap_or(0.0);
            if sx <= 1.0 || sy <= 1.0 {
                return true;
            }
            let kk = (f.w / sx).min(f.h / sy);
            ink::call(&f.widget, "SetFitToContent", &[Value::Bool(false)]);
            ink::size(&f.widget, sx * kk, sy * kk);
            ink::v2(&f.widget, "SetScale", 1.0, 1.0);
            ink::move_to(&f.widget, f.cx - sx * kk * 0.5, f.cy - sy * kk * 0.5);
            ink::opacity(&f.widget, f.op);
            false
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn add_btn(&mut self, parent: &Handle, x: f64, y: f64, w: f64, h: f64, col: C3, border: C3, label: &str, sub: Option<&str>, kind: BtnKind, in_scroll: bool) {
        let bg = ink::rect(parent, x, y, w, h, col, 0.93);
        ink::outline(parent, x, y, w, h, border, 0.85, 3.0);
        if let Some(s) = sub {
            let sz = ink::fit(label, w - 32.0, 40.0, 22.0);
            ink::text(parent, x + 16.0, y + 12.0, w - 32.0, h * 0.52, label, sz, TEXT_MAIN, "left", false, Some("Bold"));
            let ssz = ink::fit(s, w - 32.0, 26.0, 16.0);
            ink::text(parent, x + 16.0, y + h * 0.58, w - 32.0, h * 0.34, s, ssz, TEXT_DIM, "left", true, None);
        } else {
            let sz = ink::fit(label, w - 20.0, 34.0, 18.0);
            ink::text(parent, x + 10.0, y, w - 20.0, h, label, sz, TEXT_MAIN, "centre", false, Some("Bold"));
        }
        self.btns.push(HitBtn { x, y, w, h, in_scroll, kind, bg, base_col: col });
    }

    fn make_scroll(&mut self, root: &Handle, x: f64, y: f64, w: f64, h: f64) -> ScrollRect {
        let bar_w = 56.0;
        let list_w = w - bar_w - 14.0;
        // NOTE: Do NOT call `view.enable_mask()` — `inkScrollAreaWidget`'s internal mask clips wide 3200px canvases horizontally!
        // Instead `lobby_scroll::View` smoothly moves `content` & fades/hides rows at top/bottom, and our opaque header/footer
        // bars drawn after the scroll container provide razor-sharp clipping across the entire 3200px width!
        let view = ScrollView::new(
            root,
            x,
            y,
            x,
            y,
            list_w,
            h,
            ScrollStyle { track: [0.10, 0.16, 0.22], thumb: ACCENT_CYAN, held: ACCENT_GOLD },
        );
        let bar_x = x + list_w + 14.0;
        let bar_track = ink::rect(root, bar_x + 14.0, y, bar_w - 28.0, h, [0.09, 0.14, 0.20], 0.92);
        ink::outline(root, bar_x + 14.0, y, bar_w - 28.0, h, ACCENT_CYAN, 0.55, 2.0);
        let bar_thumb = ink::rect(root, bar_x + 6.0, y, bar_w - 12.0, 120.0, ACCENT_CYAN, 0.95);
        let rect = ScrollRect { x, y, w: list_w, h, bar_x, bar_w };
        self.scroll = Some(ScrollUi { rect, view, bar_track, bar_thumb, thumb_h: 120.0, last_step_bucket: 0 });
        rect
    }

    fn sync_scrollbar(&mut self) {
        let Some(sc) = self.scroll.as_mut() else { return };
        let scrollable = sc.view.scrollable();
        ink::visible(&sc.bar_track, scrollable);
        ink::visible(&sc.bar_thumb, scrollable);
        if !scrollable {
            return;
        }
        let max_off = sc.view.max_offset().max(1.0);
        let total = max_off + sc.rect.h;
        let th = (sc.rect.h * (sc.rect.h / total)).clamp(90.0, sc.rect.h * 0.72);
        sc.thumb_h = th;
        let frac = (sc.view.offset / max_off).clamp(0.0, 1.0);
        let ty = sc.rect.y + frac * (sc.rect.h - th);
        ink::move_to(&sc.bar_thumb, sc.rect.bar_x + 6.0, ty);
        ink::size(&sc.bar_thumb, sc.rect.bar_w - 12.0, th);
    }

    fn redraw(&mut self, loaned_rec: u64, loaned_name: &str) {
        let root = self.surf.root.clone();
        if root.is_null() {
            return;
        }
        loc::set(&ink::language());
        ink::remove_all(&root);
        self.btns.clear();
        self.fits.clear();
        self.scroll = None;
        self.hover_idx = [None; 2];

        // 1. Frame backdrop
        ink::rect(&root, 0.0, 0.0, CW, CH, BG_DARK, 0.96);

        // 2. Scrollable content area first (so scrolled rows slide cleanly UNDER the opaque header/footer chrome!)
        match self.mode {
            ViewMode::Families => self.draw_families(&root),
            ViewMode::Variants(fi) => self.draw_variants(&root, fi),
            ViewMode::Configure(fi, vi) => self.draw_configure(&root, fi, vi, loaned_rec),
        }

        // 3. Opaque top header & bottom border mask on top of scroll container
        ink::rect(&root, 0.0, 0.0, CW, 160.0, BG_DARK, 0.99);
        ink::rect(&root, 0.0, CH - 38.0, CW, 38.0, BG_DARK, 0.99);
        ink::cut_frame(&root, 14.0, 14.0, CW - 28.0, CH - 28.0, 30.0, ACCENT_CYAN, 0.92, 5.0);

        // Header bar
        ink::rect(&root, 28.0, 26.0, CW - 56.0, 122.0, BG_PANEL, 0.98);
        ink::text(
            &root,
            56.0,
            34.0,
            1280.0,
            58.0,
            &loc::tr("2-Я ПОПРАВКА // ОРУЖЕЙНАЯ VR-ТИРА", "2ND AMENDMENT // VR RANGE ARMORY"),
            46.0,
            ACCENT_CYAN,
            "left",
            false,
            Some("Bold"),
        );
        let status = if loaned_name.is_empty() {
            loc::tr(
                "ВЫБЕРИТЕ ОРУЖИЕ -> НАСТРОЙТЕ ОПТИКУ И МОДЫ -> ВЗЯТЬ (НЕ ПОПАДАЕТ В ИНВЕНТАРЬ)",
                "SELECT WEAPON -> CONFIGURE OPTICS & MODS -> SPAWN (NEVER ENTERS INVENTORY)",
            )
        } else {
            format!(
                "{}: {}   ({})",
                loc::tr("АКТИВНОЕ ОРУЖИЕ ТИРА", "ACTIVE RANGE LOAN"),
                loaned_name.to_uppercase(),
                loc::tr("УДАЛЯЕТСЯ ПРИ ВЫХОДЕ", "AUTO-REMOVED ON EXIT")
            )
        };
        ink::text(
            &root,
            56.0,
            96.0,
            1520.0,
            40.0,
            &status,
            25.0,
            if loaned_name.is_empty() { TEXT_DIM } else { ACCENT_GREEN },
            "left",
            true,
            None,
        );

        // Top nav buttons
        let lbl_all = loc::tr("ВСЁ ОРУЖИЕ", "ALL WEAPONS");
        self.add_btn(
            &root,
            CW - 930.0,
            44.0,
            410.0,
            84.0,
            if matches!(self.mode, ViewMode::Families) { BG_ACTIVE } else { BG_CARD },
            ACCENT_CYAN,
            &lbl_all,
            None,
            BtnKind::GoFamilies,
            false,
        );
        let lbl_clear = loc::tr("СБРОС / МОЁ", "CLEAR / MY GEAR");
        self.add_btn(
            &root,
            CW - 490.0,
            44.0,
            436.0,
            84.0,
            [0.30, 0.09, 0.11],
            ACCENT_RED,
            &lbl_clear,
            None,
            BtnKind::ClearGear,
            false,
        );

        // VR Menu pointer cursors + click ripple FX on top (exact menu_main.rs look!)
        for h in 0..2 {
            self.cursor[h] = sp::MenuCursor::new(&root);
        }

        self.dirty = false;
        self.last_loaned_rec = loaned_rec;
    }

    fn draw_families(&mut self, root: &Handle) {
        let want = CATS[self.cat_idx].2;
        let indices: Vec<usize> = self
            .families
            .iter()
            .enumerate()
            .filter(|(_, f)| family_matches_cat(f, want))
            .map(|(i, _)| i)
            .collect();

        if indices.is_empty() {
            ink::text(
                root,
                80.0,
                620.0,
                CW - 160.0,
                120.0,
                &loc::tr("В ЭТОЙ КАТЕГОРИИ НЕТ ОРУЖИЯ", "NO WEAPONS FOUND IN THIS CATEGORY"),
                54.0,
                ACCENT_GOLD,
                "centre",
                false,
                Some("Bold"),
            );
        } else {
            let sr = self.make_scroll(root, 42.0, 254.0, CW - 84.0, CH - 294.0);
            let cols = 4usize;
            let gap = 22.0;
            let card_w = (sr.w - gap * (cols as f64 - 1.0)) / cols as f64;
            let card_h = 286.0;
            let row_h = card_h + gap;
            let rows = (indices.len() + cols - 1) / cols;

            let mut row_items: Vec<(usize, Vec<(usize, String, String, Option<IconRef>)>)> = Vec::with_capacity(rows);
            let lbl_vars = loc::tr("ВАРИАНТОВ", "VARIANTS");
            for r in 0..rows {
                let mut entries = Vec::new();
                for col in 0..cols {
                    let k = r * cols + col;
                    if let Some(&fi) = indices.get(k) {
                        let f = &self.families[fi];
                        let sub = format!("{}  //  {} {}", pretty_kind(&f.kind), f.variants.len(), lbl_vars);
                        entries.push((fi, f.name.to_uppercase(), sub, f.icon));
                    }
                }
                if let Some(sc) = self.scroll.as_mut() {
                    sc.view.add(row_h);
                }
                row_items.push((r, entries));
            }

            let mut built_canvases: Vec<(usize, Handle, f64)> = Vec::new();
            if let Some(sc) = self.scroll.as_mut() {
                sc.view.build_all(&mut |ri, canvas, y| {
                    built_canvases.push((ri, canvas.clone(), y));
                });
            }
            for (ri, canvas, row_y) in built_canvases {
                if let Some((_, entries)) = row_items.get(ri) {
                    for (col, (fi, name, sub, icon)) in entries.iter().enumerate() {
                        let bx = col as f64 * (card_w + gap);
                        let bg = ink::rect(&canvas, bx, 0.0, card_w, card_h, BG_CARD, 0.94);
                        ink::outline(&canvas, bx, 0.0, card_w, card_h, ACCENT_CYAN, 0.85, 3.0);
                        let pic_h = card_h * 0.56;
                        ink::rect(&canvas, bx + 12.0, 10.0, card_w - 24.0, pic_h, [0.03, 0.05, 0.08], 0.88);
                        self.queue_icon(&canvas, *icon, bx + card_w * 0.5, 10.0 + pic_h * 0.5, card_w - 40.0, pic_h - 14.0, 1.0);
                        let sz = ink::fit(name, card_w - 28.0, 34.0, 20.0);
                        ink::text(&canvas, bx + 14.0, pic_h + 18.0, card_w - 28.0, 48.0, name, sz, TEXT_MAIN, "left", false, Some("Bold"));
                        let ssz = ink::fit(sub, card_w - 28.0, 22.0, 15.0);
                        ink::text(&canvas, bx + 14.0, pic_h + 68.0, card_w - 28.0, 34.0, sub, ssz, TEXT_DIM, "left", true, None);
                        self.btns.push(HitBtn {
                            x: bx,
                            y: row_y,
                            w: card_w,
                            h: card_h,
                            in_scroll: true,
                            kind: BtnKind::OpenFamily(*fi),
                            bg,
                            base_col: BG_CARD,
                        });
                    }
                }
            }
            self.sync_scrollbar();
        }

        // Opaque category bar drawn AFTER scroll container so scrolled rows clip cleanly beneath it!
        ink::rect(root, 20.0, 156.0, CW - 40.0, 92.0, BG_DARK, 0.99);
        let mut cx = 42.0;
        let cw = (CW - 84.0 - 8.0 * 12.0) / CATS.len() as f64;
        for (idx, &(ru, en, _)) in CATS.iter().enumerate() {
            let active = idx == self.cat_idx;
            let lbl = loc::tr(ru, en);
            self.add_btn(
                root,
                cx,
                166.0,
                cw,
                68.0,
                if active { BG_ACTIVE } else { BG_CARD },
                if active { ACCENT_GREEN } else { ACCENT_CYAN },
                &lbl,
                None,
                BtnKind::Cat(idx),
                false,
            );
            cx += cw + 12.0;
        }
    }

    fn draw_variants(&mut self, root: &Handle, fi: usize) {
        let Some(fam) = self.families.get(fi).cloned() else {
            self.mode = ViewMode::Families;
            self.draw_families(root);
            return;
        };
        let sr = self.make_scroll(root, 42.0, 254.0, CW - 84.0, CH - 294.0);
        let cols = 4usize;
        let gap = 22.0;
        let card_w = (sr.w - gap * (cols as f64 - 1.0)) / cols as f64;
        let card_h = 286.0;
        let row_h = card_h + gap;
        let rows = (fam.variants.len() + cols - 1) / cols;

        for _ in 0..rows {
            if let Some(sc) = self.scroll.as_mut() {
                sc.view.add(row_h);
            }
        }
        let mut built_canvases: Vec<(usize, Handle, f64)> = Vec::new();
        if let Some(sc) = self.scroll.as_mut() {
            sc.view.build_all(&mut |ri, canvas, y| {
                built_canvases.push((ri, canvas.clone(), y));
            });
        }
        for (ri, canvas, row_y) in built_canvases {
            for col in 0..cols {
                let vi = ri * cols + col;
                let Some(v) = fam.variants.get(vi) else { continue };
                let bx = col as f64 * (card_w + gap);
                let col_bg = if v.iconic { [0.16, 0.13, 0.05] } else { BG_CARD };
                let border = if v.iconic { ACCENT_GOLD } else { ACCENT_CYAN };
                let bg = ink::rect(&canvas, bx, 0.0, card_w, card_h, col_bg, 0.94);
                ink::outline(&canvas, bx, 0.0, card_w, card_h, border, 0.88, 3.0);
                let pic_h = card_h * 0.56;
                ink::rect(&canvas, bx + 12.0, 10.0, card_w - 24.0, pic_h, [0.03, 0.05, 0.08], 0.88);
                self.queue_icon(&canvas, v.icon.or(fam.icon), bx + card_w * 0.5, 10.0 + pic_h * 0.5, card_w - 40.0, pic_h - 14.0, 1.0);
                let title = v.label.to_uppercase();
                let sub = if v.iconic {
                    loc::tr("КУЛЬТОВОЕ // НАСТРОИТЬ", "ICONIC // CLICK TO CONFIGURE")
                } else {
                    loc::tr("НАСТРОИТЬ И ВЗЯТЬ", "CLICK TO ATTACH & SPAWN")
                };
                let sz = ink::fit(&title, card_w - 28.0, 34.0, 20.0);
                ink::text(&canvas, bx + 14.0, pic_h + 18.0, card_w - 28.0, 48.0, &title, sz, TEXT_MAIN, "left", false, Some("Bold"));
                let ssz = ink::fit(&sub, card_w - 28.0, 22.0, 15.0);
                ink::text(&canvas, bx + 14.0, pic_h + 68.0, card_w - 28.0, 34.0, &sub, ssz, if v.iconic { ACCENT_GOLD } else { TEXT_DIM }, "left", true, None);
                self.btns.push(HitBtn {
                    x: bx,
                    y: row_y,
                    w: card_w,
                    h: card_h,
                    in_scroll: true,
                    kind: BtnKind::SelectVariant(fi, vi),
                    bg,
                    base_col: col_bg,
                });
            }
        }
        self.sync_scrollbar();

        // Opaque sub-bar drawn ON TOP of scroll container!
        ink::rect(root, 20.0, 156.0, CW - 40.0, 92.0, BG_DARK, 0.99);
        let lbl_back_w = loc::tr("< К ОРУЖИЮ", "< BACK TO WEAPONS");
        self.add_btn(root, 42.0, 166.0, 360.0, 68.0, BG_CARD, ACCENT_GOLD, &lbl_back_w, None, BtnKind::GoFamilies, false);
        ink::text(
            root,
            430.0,
            168.0,
            2600.0,
            64.0,
            &format!(
                "{}  //  {} {}  —  {}",
                fam.name.to_uppercase(),
                fam.variants.len(),
                loc::tr("ВАРИАНТОВ", "VARIANTS"),
                loc::tr("ВЫБЕРИТЕ ДЛЯ НАСТРОЙКИ", "PICK ONE TO CONFIGURE & SPAWN")
            ),
            40.0,
            ACCENT_GOLD,
            "left",
            false,
            Some("Bold"),
        );
    }

    fn draw_configure(&mut self, root: &Handle, fi: usize, vi: usize, loaned_rec: u64) {
        let Some(fam) = self.families.get(fi).cloned() else {
            self.mode = ViewMode::Families;
            self.draw_families(root);
            return;
        };
        let Some(var) = fam.variants.get(vi).cloned() else {
            self.mode = ViewMode::Variants(fi);
            self.draw_variants(root, fi);
            return;
        };
        self.refresh_compat(var.record);

        // Top sub-bar
        let lbl_back_v = loc::tr("< К ВАРИАНТАМ", "< BACK TO VARIANTS");
        self.add_btn(root, 42.0, 166.0, 360.0, 68.0, BG_CARD, ACCENT_GOLD, &lbl_back_v, None, BtnKind::BackToVariants(fi), false);
        ink::text(
            root,
            430.0,
            168.0,
            2600.0,
            64.0,
            &format!(
                "{}: {} — {}",
                loc::tr("НАСТРОЙКА ОРУЖИЯ", "CONFIGURE LOADOUT"),
                fam.name.to_uppercase(),
                var.label.to_uppercase()
            ),
            42.0,
            ACCENT_GOLD,
            "left",
            false,
            Some("Bold"),
        );

        // ---- LEFT PANEL (Weapon showcase + Staged attachments + SPAWN WEAPON button)
        let lx = 42.0;
        let ly = 254.0;
        let lw = 1080.0;
        let lh = CH - 294.0;
        ink::rect(root, lx, ly, lw, lh, BG_PANEL, 0.95);
        ink::outline(root, lx, ly, lw, lh, ACCENT_CYAN, 0.75, 3.0);

        // Big weapon preview picture box
        ink::rect(root, lx + 28.0, ly + 24.0, lw - 56.0, 420.0, [0.03, 0.05, 0.08], 0.94);
        ink::outline(root, lx + 28.0, ly + 24.0, lw - 56.0, 420.0, if var.iconic { ACCENT_GOLD } else { ACCENT_CYAN }, 0.65, 2.0);
        self.queue_icon(root, var.icon.or(fam.icon), lx + lw * 0.5, ly + 24.0 + 210.0, lw - 110.0, 370.0, 1.0);

        let full_name = format!("{} ({})", fam.name.to_uppercase(), var.label.to_uppercase());
        let nsz = ink::fit(&full_name, lw - 56.0, 42.0, 24.0);
        ink::text(root, lx + 28.0, ly + 460.0, lw - 56.0, 52.0, &full_name, nsz, TEXT_MAIN, "left", false, Some("Bold"));
        let class_lbl = if var.can_dual_wield {
            format!(
                "{}: {}  //  {}",
                loc::tr("КЛАСС", "CLASS"),
                pretty_kind(&fam.kind),
                loc::tr("ДОСТУПНО С ДВУХ РУК", "DUAL WIELD READY")
            )
        } else {
            format!("{}: {}", loc::tr("КЛАСС", "CLASS"), pretty_kind(&fam.kind))
        };
        ink::text(root, lx + 28.0, ly + 514.0, lw - 56.0, 34.0, &class_lbl, 24.0, if var.can_dual_wield { ACCENT_GREEN } else { ACCENT_CYAN }, "left", false, None);

        // Staged attachment slots summary with per-slot REMOVE [X] buttons (only supported slots are enabled!).
        ink::text(
            root,
            lx + 28.0,
            ly + 560.0,
            lw - 56.0,
            36.0,
            &loc::tr("СОВМЕСТИМЫЕ МОДУЛИ:", "COMPATIBLE ATTACHMENTS:"),
            26.0,
            ACCENT_GOLD,
            "left",
            false,
            Some("Bold"),
        );
        for (i, cat) in [PartCat::Scope, PartCat::Muzzle, PartCat::Mod].iter().enumerate() {
            let sy = ly + 602.0 + i as f64 * 106.0;
            let supported = self.cat_supported(*cat);
            let staged_entry = if supported { self.staged[i].clone() } else { None };
            let active_tab = self.part_tab == *cat;
            let sub = if !supported {
                loc::tr("НЕ ПОДДЕРЖИВАЕТСЯ ДЛЯ ЭТОГО ОРУЖИЯ", "NOT SUPPORTED ON THIS WEAPON")
            } else {
                match &staged_entry {
                    Some((_, pname, _)) => format!("{}: {}", loc::tr("УСТАНОВЛЕНО", "EQUIPPED"), pname.to_uppercase()),
                    None => loc::tr("НЕТ (БАЗОВОЕ)", "NONE (STOCK)"),
                }
            };
            let cat_lbl = cat.label();
            self.add_btn(
                root,
                lx + 28.0,
                sy,
                lw - 196.0,
                92.0,
                if !supported {
                    [0.05, 0.06, 0.08]
                } else if active_tab {
                    BG_ACTIVE
                } else {
                    BG_CARD
                },
                if !supported {
                    TEXT_DIM
                } else if active_tab {
                    ACCENT_GREEN
                } else if staged_entry.is_some() {
                    ACCENT_GOLD
                } else {
                    ACCENT_CYAN
                },
                &cat_lbl,
                Some(&sub),
                BtnKind::PartTab(*cat),
                false,
            );
            self.add_btn(
                root,
                lx + lw - 154.0,
                sy,
                126.0,
                92.0,
                if staged_entry.is_some() { [0.34, 0.10, 0.12] } else { [0.07, 0.09, 0.12] },
                if staged_entry.is_some() { ACCENT_RED } else { TEXT_DIM },
                "X",
                None,
                BtnKind::ClearStaged(*cat),
                false,
            );
        }

        // Dual Wield selector controls for DualWield-capable weapons (same pair OR custom pinned left-hand gun!).
        let dual_y = ly + lh - 270.0;
        if var.can_dual_wield {
            let half_w = (lw - 68.0) * 0.5;
            let pinned_name = self.pinned_left.as_ref().map(|(_, lname, _)| lname.clone());
            let mode_lbl = if self.dual_mode {
                loc::tr("РЕЖИМ: С ДВУХ РУК", "MODE: DUAL WIELD")
            } else {
                loc::tr("РЕЖИМ: ОДНА РУКА", "MODE: SINGLE HAND")
            };
            let mode_sub = if !self.dual_mode {
                loc::tr("НАЖМИТЕ ДЛЯ ДВУХ РУК", "CLICK FOR DUAL WIELD")
            } else if let Some(lname) = &pinned_name {
                lname.clone()
            } else {
                loc::tr("ОДИНАКОВАЯ ПАРА (2X)", "MATCHED PAIR (2X)")
            };
            self.add_btn(
                root,
                lx + 28.0,
                dual_y,
                half_w,
                96.0,
                if self.dual_mode { BG_ACTIVE } else { BG_CARD },
                if self.dual_mode { ACCENT_GREEN } else { ACCENT_CYAN },
                &mode_lbl,
                Some(&mode_sub),
                BtnKind::ToggleDualMode,
                false,
            );
            if let Some(lname) = pinned_name {
                let short_l = format!("{}: {}", loc::tr("Л", "L"), lname.to_uppercase());
                let clr_l = loc::tr("УБРАТЬ ЛЕВОЕ", "CLEAR LEFT GUN");
                self.add_btn(
                    root,
                    lx + 40.0 + half_w,
                    dual_y,
                    half_w,
                    96.0,
                    [0.14, 0.22, 0.30],
                    ACCENT_GOLD,
                    &clr_l,
                    Some(&short_l),
                    BtnKind::ClearPinnedLeft,
                    false,
                );
            } else {
                let pin_l = loc::tr("ЗАКРЕПИТЬ В ЛЕВОЙ", "PIN AS LEFT GUN");
                let pin_sub = loc::tr("ДЛЯ РАЗНЫХ СТВОЛОВ", "FOR MIXED DUAL WIELD");
                self.add_btn(
                    root,
                    lx + 40.0 + half_w,
                    dual_y,
                    half_w,
                    96.0,
                    BG_CARD,
                    ACCENT_GOLD,
                    &pin_l,
                    Some(&pin_sub),
                    BtnKind::PinLeftGun,
                    false,
                );
            }
        } else {
            self.dual_mode = false;
        }

        // Big SPAWN WEAPON / SPAWN DUAL WIELD button!
        let already_held = loaned_rec == var.record;
        let spawn_lbl = if var.can_dual_wield && self.dual_mode {
            if self.pinned_left.is_some() {
                loc::tr("ВЗЯТЬ РАЗНУЮ ПАРУ", "SPAWN MIXED DUAL WIELD")
            } else {
                loc::tr("ВЗЯТЬ ПАРУ (С ДВУХ РУК)", "SPAWN DUAL WIELD PAIR")
            }
        } else if already_held {
            loc::tr("ОБНОВИТЬ / ПРИМЕНИТЬ", "RESPAWN / APPLY LOADOUT")
        } else {
            loc::tr("ВЗЯТЬ ОРУЖИЕ", "SPAWN WEAPON")
        };
        self.add_btn(
            root,
            lx + 28.0,
            ly + lh - 156.0,
            lw - 56.0,
            132.0,
            BG_SPAWN,
            ACCENT_GREEN,
            &spawn_lbl,
            None,
            BtnKind::SpawnConfigured,
            false,
        );

        // ---- RIGHT PANEL (Strictly compatible attachment cards only!)
        let rx = lx + lw + 32.0;
        let rw = CW - 42.0 - rx;
        let tab_supported = self.cat_supported(self.part_tab);
        let filtered = self.filtered_parts_for(self.part_tab);

        if !tab_supported || filtered.is_empty() {
            let msg = match self.part_tab {
                PartCat::Scope => loc::tr("У ЭТОГО ОРУЖИЯ НЕТ СЛОТА ПОД ПРИЦЕЛ", "THIS WEAPON HAS NO OPTIC / SCOPE SLOT"),
                PartCat::Muzzle => loc::tr("У ЭТОГО ОРУЖИЯ НЕТ СЛОТА ПОД ДУЛЬНУЮ НАСАДКУ", "THIS WEAPON HAS NO MUZZLE / SILENCER SLOT"),
                PartCat::Mod => loc::tr("У ЭТОГО ОРУЖИЯ НЕТ СОВМЕСТИМЫХ СЛОТОВ МОДОВ", "THIS WEAPON HAS NO COMPATIBLE MOD SLOTS"),
            };
            ink::rect(root, rx, ly + 104.0, rw, 220.0, BG_PANEL, 0.94);
            ink::outline(root, rx, ly + 104.0, rw, 220.0, TEXT_DIM, 0.55, 2.0);
            ink::text(root, rx + 30.0, ly + 168.0, rw - 60.0, 90.0, &msg, 38.0, ACCENT_GOLD, "centre", false, Some("Bold"));
        } else {
            let sr = self.make_scroll(root, rx, ly + 96.0, rw, lh - 96.0);
            let cols = 3usize;
            let gap = 18.0;
            let card_w = (sr.w - gap * (cols as f64 - 1.0)) / cols as f64;
            let card_h = 228.0;
            let row_h = card_h + gap;
            // Card 0 is always "NONE / REMOVE"
            let total_cards = filtered.len() + 1;
            let rows = (total_cards + cols - 1) / cols;
            for _ in 0..rows {
                if let Some(sc) = self.scroll.as_mut() {
                    sc.view.add(row_h);
                }
            }
            let mut built_canvases: Vec<(usize, Handle, f64)> = Vec::new();
            if let Some(sc) = self.scroll.as_mut() {
                sc.view.build_all(&mut |ri, canvas, y| {
                    built_canvases.push((ri, canvas.clone(), y));
                });
            }
            let cur_staged_rec = self.staged[self.part_tab.index()].as_ref().map(|x| x.0);
            let lbl_none = loc::tr("СНЯТЬ / НЕТ", "NONE / REMOVE");
            let lbl_clear_slot = loc::tr("ОЧИСТИТЬ ЭТОТ СЛОТ", "CLEAR THIS ATTACHMENT SLOT");
            let lbl_sel = loc::tr("ВЫБРАНО (БУДЕТ УСТАНОВЛЕНО)", "SELECTED (WILL INSTALL)");
            let lbl_attach = loc::tr("НАЖМИТЕ ДЛЯ УСТАНОВКИ", "CLICK TO ATTACH");
            for (ri, canvas, row_y) in built_canvases {
                for col in 0..cols {
                    let idx = ri * cols + col;
                    if idx >= total_cards {
                        continue;
                    }
                    let bx = col as f64 * (card_w + gap);
                    if idx == 0 {
                        let is_none = cur_staged_rec.is_none();
                        let cbg = if is_none { BG_ACTIVE } else { [0.22, 0.08, 0.10] };
                        let cb = if is_none { ACCENT_GREEN } else { ACCENT_RED };
                        let bg = ink::rect(&canvas, bx, 0.0, card_w, card_h, cbg, 0.94);
                        ink::outline(&canvas, bx, 0.0, card_w, card_h, cb, 0.88, 3.0);
                        ink::text(&canvas, bx + 16.0, 52.0, card_w - 32.0, 62.0, &lbl_none, 36.0, TEXT_MAIN, "centre", false, Some("Bold"));
                        ink::text(&canvas, bx + 16.0, 126.0, card_w - 32.0, 46.0, &lbl_clear_slot, 22.0, TEXT_DIM, "centre", false, None);
                        self.btns.push(HitBtn {
                            x: bx,
                            y: row_y,
                            w: card_w,
                            h: card_h,
                            in_scroll: true,
                            kind: BtnKind::ClearStaged(self.part_tab),
                            bg,
                            base_col: cbg,
                        });
                    } else {
                        let p = &filtered[idx - 1];
                        let Some(slot) = self.resolve_part_slot(p) else { continue };
                        let is_sel = cur_staged_rec == Some(p.record);
                        let cbg = if is_sel { BG_ACTIVE } else { BG_CARD };
                        let cb = if is_sel { ACCENT_GREEN } else { ACCENT_GOLD };
                        let bg = ink::rect(&canvas, bx, 0.0, card_w, card_h, cbg, 0.94);
                        ink::outline(&canvas, bx, 0.0, card_w, card_h, cb, 0.85, 3.0);
                        let pic_h = card_h * 0.50;
                        ink::rect(&canvas, bx + 10.0, 8.0, card_w - 20.0, pic_h, [0.03, 0.05, 0.08], 0.86);
                        self.queue_icon(&canvas, p.icon, bx + card_w * 0.5, 8.0 + pic_h * 0.5, card_w - 32.0, pic_h - 12.0, 1.0);
                        let title = p.name.to_uppercase();
                        let sz = ink::fit(&title, card_w - 24.0, 30.0, 18.0);
                        ink::text(&canvas, bx + 12.0, pic_h + 14.0, card_w - 24.0, 44.0, &title, sz, TEXT_MAIN, "left", false, Some("Bold"));
                        let sub = if is_sel { &lbl_sel } else { &lbl_attach };
                        ink::text(&canvas, bx + 12.0, pic_h + 62.0, card_w - 24.0, 32.0, sub, 20.0, if is_sel { ACCENT_GREEN } else { TEXT_DIM }, "left", false, None);
                        self.btns.push(HitBtn {
                            x: bx,
                            y: row_y,
                            w: card_w,
                            h: card_h,
                            in_scroll: true,
                            kind: BtnKind::StagePart { cat: p.cat, record: p.record, name: p.name.clone(), slot },
                            bg,
                            base_col: cbg,
                        });
                    }
                }
            }
            self.sync_scrollbar();
        }

        // Opaque attachment tab bar drawn ON TOP of scroll container so scrolled rows clip cleanly beneath it!
        ink::rect(root, rx - 8.0, ly - 10.0, rw + 16.0, 100.0, BG_DARK, 0.99);
        let tabs = [
            (
                PartCat::Scope,
                if self.compat_has_scope { loc::tr("ПРИЦЕЛЫ / ОПТИКА", "SCOPES / OPTICS") } else { loc::tr("ПРИЦЕЛЫ (Н/Д)", "SCOPES (N/A)") },
            ),
            (
                PartCat::Muzzle,
                if self.compat_has_muzzle { loc::tr("ДУЛО / ГЛУШИТЕЛИ", "MUZZLES / SILENCERS") } else { loc::tr("ДУЛО (Н/Д)", "MUZZLES (N/A)") },
            ),
            (
                PartCat::Mod,
                if self.compat_has_mod { loc::tr("МОДИФИКАЦИИ", "WEAPON MODS") } else { loc::tr("МОДЫ (Н/Д)", "MODS (N/A)") },
            ),
        ];
        let tw = (rw - 24.0) / 3.0;
        for (idx, (cat, lbl)) in tabs.iter().enumerate() {
            let active = *cat == self.part_tab;
            let supported = self.cat_supported(*cat);
            self.add_btn(
                root,
                rx + idx as f64 * (tw + 12.0),
                ly,
                tw,
                76.0,
                if !supported {
                    [0.05, 0.06, 0.08]
                } else if active {
                    BG_ACTIVE
                } else {
                    BG_CARD
                },
                if !supported {
                    TEXT_DIM
                } else if active {
                    ACCENT_GREEN
                } else {
                    ACCENT_GOLD
                },
                lbl,
                None,
                BtnKind::PartTab(*cat),
                false,
            );
        }
    }

    fn hit_test(&self, px: f64, py: f64) -> Option<usize> {
        let sc = self.scroll.as_ref();
        for (i, b) in self.btns.iter().enumerate() {
            if b.in_scroll {
                let Some(sc) = sc else { continue };
                if !sc.view.contains(px, py) {
                    continue;
                }
                let sx = sc.rect.x + b.x;
                let sy = sc.rect.y + b.y - sc.view.offset;
                if px >= sx && px <= sx + b.w && py >= sy && py <= sy + b.h {
                    return Some(i);
                }
            } else if px >= b.x && px <= b.x + b.w && py >= b.y && py <= b.y + b.h {
                return Some(i);
            }
        }
        None
    }

    fn on_scrollbar(&self, px: f64, py: f64) -> bool {
        let Some(sc) = self.scroll.as_ref() else { return false };
        sc.view.scrollable()
            && px >= sc.rect.bar_x - 14.0
            && px <= sc.rect.bar_x + sc.rect.bar_w + 18.0
            && py >= sc.rect.y
            && py <= sc.rect.y + sc.rect.h
    }

    fn set_scroll_from_bar_y(&mut self, py: f64, hand: usize) {
        let Some(sc) = self.scroll.as_mut() else { return };
        if !sc.view.scrollable() {
            return;
        }
        let span = (sc.rect.h - sc.thumb_h).max(1.0);
        let frac = ((py - sc.rect.y - sc.thumb_h * 0.5) / span).clamp(0.0, 1.0);
        let target_off = frac * sc.view.max_offset();
        sc.view.scroll_to(target_off);
        let bucket = (frac * 18.0).round() as i32;
        if bucket != sc.last_step_bucket {
            sc.last_step_bucket = bucket;
            sp::haptic(hand + 1, HAPTIC_STEP);
        }
        self.sync_scrollbar();
    }

    fn activate_btn(&mut self, idx: usize, loaned_rec: u64) -> Option<Action> {
        let kind = self.btns.get(idx)?.kind.clone();
        match kind {
            BtnKind::GoFamilies => {
                self.mode = ViewMode::Families;
                self.dirty = true;
                None
            }
            BtnKind::ClearGear => {
                self.staged = [None, None, None];
                self.dual_mode = false;
                self.pinned_left = None;
                self.dirty = true;
                Some(Action::ClearGear)
            }
            BtnKind::Cat(c) => {
                self.cat_idx = c;
                self.mode = ViewMode::Families;
                self.dirty = true;
                None
            }
            BtnKind::OpenFamily(fi) => {
                self.mode = ViewMode::Variants(fi);
                self.dirty = true;
                None
            }
            BtnKind::SelectVariant(fi, vi) => {
                // Keep previously staged attachments cleared when picking a different weapon so incompatibilities don't stick
                self.staged = [None, None, None];
                self.mode = ViewMode::Configure(fi, vi);
                if let Some(var) = self.families.get(fi).and_then(|f| f.variants.get(vi)).cloned() {
                    self.refresh_compat(var.record);
                    self.part_tab = self.first_supported_tab();
                    if !var.can_dual_wield {
                        self.dual_mode = false;
                    } else if CATS.get(self.cat_idx).is_some_and(|(_, en, _)| *en == "DUAL WIELD") || self.pinned_left.is_some() {
                        self.dual_mode = true;
                    }
                } else {
                    self.part_tab = PartCat::Scope;
                }
                self.dirty = true;
                None
            }
            BtnKind::BackToVariants(fi) => {
                self.mode = ViewMode::Variants(fi);
                self.dirty = true;
                None
            }
            BtnKind::PartTab(cat) => {
                self.part_tab = cat;
                self.dirty = true;
                None
            }
            BtnKind::ToggleDualMode => {
                self.dual_mode = !self.dual_mode;
                self.dirty = true;
                None
            }
            BtnKind::PinLeftGun => {
                if let ViewMode::Configure(fi, vi) = self.mode {
                    if let Some(fam) = self.families.get(fi) {
                        if let Some(var) = fam.variants.get(vi) {
                            if var.can_dual_wield {
                                let parts: Vec<(u64, String)> = self
                                    .staged
                                    .iter()
                                    .filter_map(|s| s.as_ref().map(|(rec, _, slot)| (*rec, slot.clone())))
                                    .collect();
                                self.pinned_left = Some((var.record, format!("{} ({})", fam.name, var.label), parts));
                                self.dual_mode = true;
                                self.dirty = true;
                            }
                        }
                    }
                }
                None
            }
            BtnKind::ClearPinnedLeft => {
                self.pinned_left = None;
                self.dirty = true;
                None
            }
            BtnKind::StagePart { cat, record, name, slot } => {
                self.staged[cat.index()] = Some((record, name, slot.clone()));
                self.dirty = true;
                // If this exact configured weapon is ALREADY spawned in hand, live-install immediately!
                if let ViewMode::Configure(fi, vi) = self.mode {
                    if self.families.get(fi).and_then(|f| f.variants.get(vi)).is_some_and(|v| v.record == loaned_rec && loaned_rec != 0) {
                        return Some(Action::InstallPart { record, slot });
                    }
                }
                None
            }
            BtnKind::ClearStaged(cat) => {
                let prev_slot = self.staged[cat.index()].take().map(|x| x.2);
                self.dirty = true;
                if let ViewMode::Configure(fi, vi) = self.mode {
                    if self.families.get(fi).and_then(|f| f.variants.get(vi)).is_some_and(|v| v.record == loaned_rec && loaned_rec != 0) {
                        let slot = prev_slot.or_else(|| match cat {
                            PartCat::Scope => self.compat_has_scope.then(|| "AttachmentSlots.Scope".to_string()),
                            PartCat::Muzzle => self.compat_has_muzzle.then(|| "AttachmentSlots.PowerModule".to_string()),
                            PartCat::Mod => self.compat_mod_slots.first().and_then(|&sid| super::weapon::tdbid_name(sid)),
                        });
                        if let Some(slot) = slot {
                            return Some(Action::RemovePart { slot });
                        }
                    }
                }
                None
            }
            BtnKind::SpawnConfigured => {
                if let ViewMode::Configure(fi, vi) = self.mode {
                    if let Some(fam) = self.families.get(fi) {
                        if let Some(var) = fam.variants.get(vi) {
                            let parts: Vec<(u64, String)> = self
                                .staged
                                .iter()
                                .filter_map(|s| s.as_ref().map(|(rec, _, slot)| (*rec, slot.clone())))
                                .collect();
                            let dual_pfx = loc::tr("ПАРА", "DUAL");
                            let (name, dual_left) = if var.can_dual_wield && self.dual_mode {
                                if let Some((lrec, lname, lparts)) = &self.pinned_left {
                                    (format!("{dual_pfx}: {} + {}", fam.name, lname), Some((*lrec, lparts.clone())))
                                } else {
                                    (format!("{dual_pfx}: {} ({})", fam.name, var.label), Some((var.record, parts.clone())))
                                }
                            } else {
                                (format!("{} ({})", fam.name, var.label), None)
                            };
                            self.dirty = true;
                            return Some(Action::SpawnWeapon {
                                record: var.record,
                                name,
                                parts,
                                dual_left,
                            });
                        }
                    }
                }
                None
            }
        }
    }

    pub(super) fn tick(
        &mut self,
        t: f64,
        dt: f64,
        loaned_weapon: Option<[u64; 2]>,
        loaned_rec: u64,
        loaned_name: &str,
    ) -> (Option<Action>, [Option<(V3, V3)>; 2]) {
        self.build_catalog_step();
        let rec_now = if loaned_weapon.is_some() { loaned_rec } else { 0 };
        if !self.ensure_spawned(rec_now, loaned_name) {
            self.wants_trig = false;
            return (None, [None, None]);
        }
        if self.dirty || rec_now != self.last_loaned_rec {
            self.redraw(rec_now, loaned_name);
        }
        self.fit_icons();
        if let Some(sc) = self.scroll.as_mut() {
            sc.view.update(dt, 0, &mut |_, _, _| {});
        }
        self.sync_scrollbar();

        let (center, right, up) = wall_pose();
        let v4 = |v: V3, w: f32| [v[0] as f32, v[1] as f32, v[2] as f32, w];
        // SAFETY: VRMenuPointer reads live tracked skeleton + controllers on main thread.
        let pts = unsafe { cvr_rig::vrik::vr_menu::menu_pointer(v4(center, 1.0), v4(right, 0.0), v4(up, 0.0), [WIDTH_M as f32, HEIGHT_M as f32, 0.0, 0.0]) };
        if pts.len() < 8 {
            self.wants_trig = false;
            return (None, [None, None]);
        }
        let mut any_ray = false;
        let mut action: Option<Action> = None;
        let mut beam_ends: [Option<(V3, V3)>; 2] = [None, None];
        for h in 0..2usize {
            self.cursor[h].tick_fx(t);
            let fp = pts[4 * h];
            let ry = pts[4 * h + 1];
            let org = pts[4 * h + 2];
            let hit = pts[4 * h + 3];
            let trig = org[3] > 0.65;
            let trig_down = trig && !self.trig_prev[h];
            let trig_up = !trig && self.trig_prev[h];
            self.trig_prev[h] = trig;

            let poke_in = fp[3] > 0.5 && fp[0] >= 0.0 && fp[0] <= 1.0 && fp[1] >= 0.0 && fp[1] <= 1.0 && fp[2] >= -0.04 && fp[2] <= 0.08;
            let poke_press = poke_in && fp[2] <= 0.014;
            let poke_down = poke_press && !self.poke_prev[h];
            let poke_up = !poke_press && self.poke_prev[h];
            self.poke_prev[h] = poke_press;

            let ray_in = ry[3] > 0.5 && ry[0] >= 0.0 && ry[0] <= 1.0 && ry[1] >= 0.0 && ry[1] <= 1.0 && f64::from(ry[2]) <= MAX_RAY_M;
            let active_uv = if poke_in {
                Some((f64::from(fp[0]), f64::from(fp[1])))
            } else if ray_in {
                any_ray = true;
                beam_ends[h] = Some(([f64::from(org[0]), f64::from(org[1]), f64::from(org[2])], [f64::from(hit[0]), f64::from(hit[1]), f64::from(hit[2])]));
                Some((f64::from(ry[0]), f64::from(ry[1])))
            } else {
                None
            };

            let held = poke_press || (ray_in && trig);
            let press_down = poke_down || (ray_in && trig_down);
            let press_up = poke_up || trig_up;

            if let Some((u, v)) = active_uv {
                let (px, py) = (u * CW, v * CH);
                let col = if self.hover_idx[h].is_some() || self.on_scrollbar(px, py) { menu_ink::YELLOW } else { menu_ink::CYAN };
                let size = if poke_in {
                    let frac = 1.0 - (f64::from(fp[2]) / 0.08).clamp(0.0, 1.0);
                    46.0 + 22.0 * frac
                } else if trig {
                    46.0
                } else {
                    62.0
                };
                self.cursor[h].set(px, py, size, col, 1.0);

                // 1. Scrollbar thumb/track drag OR content drag-to-scroll!
                if press_down {
                    if self.on_scrollbar(px, py) {
                        self.drag[h] = DragState { kind: 3, y0: py };
                        self.set_scroll_from_bar_y(py, h);
                    } else if self.scroll.as_ref().is_some_and(|s| s.view.scrollable() && s.view.contains(px, py)) {
                        self.drag[h] = DragState { kind: 1, y0: py };
                    } else {
                        self.drag[h] = DragState::default();
                        if action.is_none() {
                            if let Some(idx) = self.hit_test(px, py) {
                                sp::haptic(h + 1, HAPTIC_CLICK);
                                action = self.activate_btn(idx, rec_now);
                            }
                        }
                    }
                } else if held {
                    match self.drag[h].kind {
                        3 => self.set_scroll_from_bar_y(py, h),
                        1 => {
                            if (py - self.drag[h].y0).abs() > 26.0 {
                                self.drag[h].kind = 2;
                                if let Some(sc) = self.scroll.as_mut() {
                                    sc.view.begin_drag(self.drag[h].y0);
                                    sc.view.drag_to(py, t);
                                }
                            }
                        }
                        2 => {
                            if let Some(sc) = self.scroll.as_mut() {
                                sc.view.drag_to(py, t);
                                self.sync_scrollbar();
                            }
                        }
                        _ => {}
                    }
                } else if press_up {
                    let prev_kind = self.drag[h].kind;
                    self.drag[h] = DragState::default();
                    if prev_kind == 2 {
                        if let Some(sc) = self.scroll.as_mut() {
                            sc.view.end_drag();
                        }
                    } else if prev_kind == 1 && action.is_none() {
                        // Released without dragging -> treat as clean card click!
                        if let Some(idx) = self.hit_test(px, py) {
                            sp::haptic(h + 1, HAPTIC_CLICK);
                            self.cursor[h].pulse(px, py, t);
                            action = self.activate_btn(idx, rec_now);
                        }
                    }
                }

                // 2. Hover feedback (using 1-based hand index h + 1 and HAPTIC_HOVER = 21!)
                let new_hov = if self.drag[h].kind >= 2 { None } else { self.hit_test(px, py) };
                if new_hov != self.hover_idx[h] {
                    if let Some(old) = self.hover_idx[h] {
                        if let Some(b) = self.btns.get(old) {
                            ink::tint(&b.bg, b.base_col);
                        }
                    }
                    if let Some(nh) = new_hov {
                        if let Some(b) = self.btns.get(nh) {
                            ink::tint(&b.bg, BG_CARD_HOV);
                            sp::haptic(h + 1, HAPTIC_HOVER);
                        }
                    }
                    self.hover_idx[h] = new_hov;
                }
            } else {
                if self.drag[h].kind == 2 {
                    if let Some(sc) = self.scroll.as_mut() {
                        sc.view.end_drag();
                    }
                }
                self.drag[h] = DragState::default();
                self.cursor[h].hide();
                if let Some(old) = self.hover_idx[h].take() {
                    if let Some(b) = self.btns.get(old) {
                        ink::tint(&b.bg, b.base_col);
                    }
                }
            }
        }
        self.wants_trig = any_ray;
        (action, beam_ends)
    }

    // ---- Dev helpers for automated verification harness
    pub(super) fn dev_set_cat(&mut self, cat: &str) -> String {
        if let Some(idx) = CATS.iter().position(|(_, en, _)| en.eq_ignore_ascii_case(cat)) {
            self.cat_idx = idx;
            self.mode = ViewMode::Families;
            self.dirty = true;
            format!("cat={} count={}", CATS[idx].1, self.cat_family_count(CATS[idx].1))
        } else {
            format!("unknown cat {cat}")
        }
    }

    pub(super) fn dev_open_family(&mut self, query: &str) -> String {
        let q = query.to_lowercase();
        if let Some((idx, fam)) = self.families.iter().enumerate().find(|(_, f)| f.name.to_lowercase().contains(&q) || f.key.to_lowercase().contains(&q)) {
            self.mode = ViewMode::Variants(idx);
            self.dirty = true;
            format!("opened family '{}' ({} variants)", fam.name, fam.variants.len())
        } else {
            format!("family '{query}' not found ({} loaded)", self.families.len())
        }
    }

    pub(super) fn dev_configure(&mut self, query: &str) -> String {
        let q = query.to_lowercase();
        for (fi, fam) in self.families.iter().enumerate() {
            if fam.name.to_lowercase().contains(&q) || fam.key.to_lowercase().contains(&q) {
                let rec = fam.variants.first().map_or(0, |v| v.record);
                let dw = fam.variants.first().is_some_and(|v| v.can_dual_wield);
                let name = fam.name.clone();
                let nvar = fam.variants.len();
                self.staged = [None, None, None];
                self.mode = ViewMode::Configure(fi, 0);
                self.refresh_compat(rec);
                self.part_tab = self.first_supported_tab();
                if !dw {
                    self.dual_mode = false;
                }
                self.dirty = true;
                return format!("configuring '{name}' ({nvar} variants, dual={dw}, {})", self.dev_compat_summary());
            }
        }
        format!("family '{query}' not found")
    }

    pub(super) fn dev_compat_summary(&self) -> String {
        let scopes = self.filtered_parts_for(PartCat::Scope).len();
        let muzzles = self.filtered_parts_for(PartCat::Muzzle).len();
        let mods = self.filtered_parts_for(PartCat::Mod).len();
        format!(
            "scope={}({scopes}) muzzle={}({muzzles}) mod={}({mods})",
            self.compat_has_scope, self.compat_has_muzzle, self.compat_has_mod
        )
    }

    pub(super) fn dev_set_tab(&mut self, tab: &str) -> String {
        match tab.to_uppercase().as_str() {
            "WEAPONS" | "FAMILIES" => self.mode = ViewMode::Families,
            "SCOPES" | "ATTACH" => self.part_tab = PartCat::Scope,
            "MUZZLES" => self.part_tab = PartCat::Muzzle,
            "MODS" => self.part_tab = PartCat::Mod,
            _ => return format!("unknown tab {tab}"),
        }
        self.dirty = true;
        format!("tab set to {tab}")
    }

    pub(super) fn dev_stage(&mut self, part_rec_name: &str) -> String {
        let tid = super::menu_rt::tdb(part_rec_name);
        if let Some(p) = self.parts.iter().find(|x| x.record == tid).cloned() {
            let Some(slot) = self.resolve_part_slot(&p) else {
                return format!("part '{}' is NOT compatible with current weapon", p.name);
            };
            self.staged[p.cat.index()] = Some((p.record, p.name.clone(), slot.clone()));
            self.dirty = true;
            format!("staged '{}' into {slot}", p.name)
        } else {
            format!("part '{part_rec_name}' not found in {} parts", self.parts.len())
        }
    }

    pub(super) fn dev_spawn_configured(&mut self) -> Option<Action> {
        if let ViewMode::Configure(fi, vi) = self.mode {
            if let Some(fam) = self.families.get(fi) {
                if let Some(var) = fam.variants.get(vi) {
                    let parts: Vec<(u64, String)> = self
                        .staged
                        .iter()
                        .filter_map(|s| s.as_ref().map(|(rec, _, slot)| (*rec, slot.clone())))
                        .collect();
                    let (name, dual_left) = if var.can_dual_wield && self.dual_mode {
                        if let Some((lrec, lname, lparts)) = &self.pinned_left {
                            (format!("DUAL: {} + {}", fam.name, lname), Some((*lrec, lparts.clone())))
                        } else {
                            (format!("DUAL: {} ({})", fam.name, var.label), Some((var.record, parts.clone())))
                        }
                    } else {
                        (format!("{} ({})", fam.name, var.label), None)
                    };
                    return Some(Action::SpawnWeapon {
                        record: var.record,
                        name,
                        parts,
                        dual_left,
                    });
                }
            }
        }
        None
    }

    pub(super) fn dev_scroll(&mut self, frac: f64) -> String {
        let res = if let Some(sc) = self.scroll.as_mut() {
            let max = sc.view.max_offset();
            sc.view.scroll_to(max * frac.clamp(0.0, 1.0));
            sc.view.update(0.016, 0, &mut |_, _, _| {});
            Some((sc.view.offset, max))
        } else {
            None
        };
        if let Some((off, max)) = res {
            self.sync_scrollbar();
            format!("scrolled to {off:.0}/{max:.0}")
        } else {
            "no active scroll view".into()
        }
    }
}
