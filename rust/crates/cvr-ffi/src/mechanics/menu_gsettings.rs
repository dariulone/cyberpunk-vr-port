//! Native Cyberpunk 2077 Game Settings drawn directly in our full-window VR menu (`section == Some("game_settings")`).
//!
//! Dynamically reads every category, subgroup, option, range, list, visibility/disabled cascade, update policy, and
//! localized string straight from the game's live `UserSettings` / `ConfigGroup` / `ConfigVar*` RTTI objects — zero
//! manual translation tables and zero flat-screen embedded `settings_main.inkwidget`.
//!
//! Preserves:
//! - Full-window expansion hiding the main VR menu icon column (`full_window` in `menu_core.rs` / `menu_main.rs`),
//! - Complete game-time freeze (`TimeSystem.SetTimeDilation("VRSettings", 0.0)` + `GodModeSystem.Invulnerable`),
//! - Native game tab ordering, subgroup grouping, sub-option indentation, right-side localized description/warning/policy
//!   panel, and exact `ConfigVarUpdatePolicy` apply/confirm/reject/save/defaults semantics.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::lobby_scroll::{Style, View};
use super::lobby_spawn::V3;
use super::menu_bits::ViewRef;
use super::menu_core::*;
use super::menu_data as d;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use super::menu_settings as sd;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

// ---- Full-window canvas geometry (inside m.layer_panel, 3200 x 1600)
const WX: f64 = 64.0;
const WY: f64 = 20.0;
const WW: f64 = CW - 2.0 * WX; // 3072
const WH: f64 = CH - 2.0 * WY; // 1560

const TITLE_Y: f64 = 14.0;
const TITLE_H: f64 = 64.0;
const TAB_Y: f64 = 88.0;
const TAB_H: f64 = 72.0;
const TAB_GAP: f64 = 8.0;

const BODY_Y: f64 = 178.0;
const LX: f64 = 24.0;
const LW: f64 = 2210.0;
const VIEW_H: f64 = 1138.0;
const ARROW_Y: f64 = BODY_Y + VIEW_H + 10.0;
const ARROW_H_GS: f64 = 52.0;

const DX: f64 = LX + LW + 22.0;
const DW: f64 = WW - DX - 24.0; // 792
const DH: f64 = VIEW_H + 10.0 + ARROW_H_GS; // 1200

const BAR_Y: f64 = ARROW_Y + ARROW_H_GS + 16.0;
const RH: f64 = 88.0;
const RH_KB: f64 = 74.0;
const RH_HEAD: f64 = 80.0;
const GAP: f64 = 8.0;
const INDENT: f64 = 44.0;
const FS_LABEL: f64 = 34.0;
const FS_VALUE: f64 = 32.0;
const FS_DESC: f64 = 28.0;
const SOFT: [f64; 3] = [1.0, 0.80, 0.75];
const ATLAS_HUD_HINTS: &str = "vrport\\ui\\vr_hud_hints.inkatlas";

const BTN_A: u16 = 0x1000;
const BTN_B: u16 = 0x2000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;
const BTN_LB: u16 = 0x0100;
const BTN_RB: u16 = 0x0200;

// ---- Cross-command shared state (accessed strictly on the game main thread)
#[derive(Default)]
struct SharedGSettings {
    active: bool,
    time_paused: bool,
    cur_tab: usize,
    cur_tab_path: String,
    tab_count: usize,
    row_count: usize,
    pending_tab: Option<usize>,
    pending_refresh: bool,
    pending_save_after_confirm: bool,
    pending_save_after_restart: bool,
    pending_save_ticks: u8,
    /// Async LoadLastCheckpoint commit state machine (survives menu close):
    /// 0 = idle, 1 = waiting for `inGameConfigUserSettings::Update()` to commit pending checkpoint vars
    /// (`!NeedsLoadLastCheckpoint()`), 2 = post-`RequestSaveUserSettings()` countdown before `LoadLastCheckpoint(true)`.
    pending_checkpoint_stage: u8,
    pending_checkpoint_ticks: u8,
    pending_action: Option<PendingAction>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    Apply,
    Reset,
    Defaults,
}

static HAS_PENDING_ASYNC: AtomicBool = AtomicBool::new(false);

static GS_SHARED: Mutex<SharedGSettings> = Mutex::new(SharedGSettings {
    active: false,
    time_paused: false,
    cur_tab: 0,
    cur_tab_path: String::new(),
    tab_count: 0,
    row_count: 0,
    pending_tab: None,
    pending_refresh: false,
    pending_save_after_confirm: false,
    pending_save_after_restart: false,
    pending_save_ticks: 0,
    pending_checkpoint_stage: 0,
    pending_checkpoint_ticks: 0,
    pending_action: None,
});

fn refresh_pending_async_flag(s: &SharedGSettings) {
    let any = s.pending_save_after_confirm
        || s.pending_save_after_restart
        || s.pending_save_ticks > 0
        || s.pending_checkpoint_stage > 0;
    HAS_PENDING_ASYNC.store(any, Ordering::Release);
}

fn shared_lock() -> std::sync::MutexGuard<'static, SharedGSettings> {
    GS_SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

// ---- Time freeze & UserSettings RTTI access
fn pause_time(on: bool) {
    let ts = super::game_system("GetTimeSystem");
    let god = super::game_system("GetGodModeSystem");
    let pl = player();
    let eid = if !pl.is_null() { rt::call(&pl, "GetEntityID", &[]) } else { None };
    let invuln = ev("gameGodModeType", "Invulnerable");
    let tag = cname_registered(c"VRSettings");
    if on {
        if !ts.is_null() {
            rt::call(&ts, "SetTimeDilation", &[A::Name(tag), A::N(0.0)]);
        }
        if !god.is_null() {
            if let Some(id_val) = eid.as_ref() {
                rt::call(&god, "AddGodMode", &[A::P(id_val.as_ptr().cast()), A::N(invuln), A::Name(tag)]);
            }
        }
        shared_lock().time_paused = true;
        cvr_host::log!("[VRGameSettings] time paused (TimeDilation=0.0 + Invulnerable)\n");
    } else {
        if !ts.is_null() {
            rt::call(&ts, "UnsetTimeDilation", &[A::Name(tag), A::Name(0)]);
        }
        if !god.is_null() {
            if let Some(id_val) = eid.as_ref() {
                rt::call(&god, "RemoveGodMode", &[A::P(id_val.as_ptr().cast()), A::N(invuln), A::Name(tag)]);
            }
        }
        shared_lock().time_paused = false;
        cvr_host::log!("[VRGameSettings] time resumed (TimeDilation unset)\n");
    }
}

fn user_settings() -> Handle {
    super::game_system("GetSettingsSystem")
}

fn req_handler() -> Handle {
    super::requests_handler().unwrap_or_else(|_| Handle::null())
}

fn is_pre_game() -> bool {
    let rh = req_handler();
    !rh.is_null() && b(&rh, "IsPreGame", &[])
}

fn get_var_safe(us: &Handle, group_hash: u64, var_hash: u64) -> Handle {
    if us.is_null() || group_hash == 0 || var_hash == 0 {
        return Handle::null();
    }
    if !b(us, "HasGroup", &[A::Name(group_hash)]) || !b(us, "HasVar", &[A::Name(group_hash), A::Name(var_hash)]) {
        return Handle::null();
    }
    o(us, "GetVar", &[A::Name(group_hash), A::Name(var_hash)])
}

// ---- Native game localization helpers
fn game_loc_cname(hash: u64) -> String {
    if hash == 0 || hash == cname("None") {
        return String::new();
    }
    let s = d::loc_name(hash);
    if !s.is_empty() {
        return s;
    }
    let raw = CName(hash).text();
    if raw.is_empty() || raw == "None" {
        return String::new();
    }
    let s2 = d::loc(raw);
    if !s2.is_empty() && s2 != raw {
        s2
    } else {
        String::new()
    }
}

fn game_loc_key(key: &str, fallback: &str) -> String {
    let s = d::loc_key_text(key);
    if !s.is_empty() {
        return s;
    }
    let s2 = d::loc(key);
    if !s2.is_empty() && s2 != key {
        return s2;
    }
    fallback.to_string()
}

/// Pure `%` placeholder substitution matching `SettingsSelectorController.Refresh()`.
fn substitute_display_name(template: &str, parts: &[String]) -> String {
    let mut text = template.to_string();
    for part in parts {
        if let Some(pos) = text.find('%') {
            text.replace_range(pos..pos + 1, part);
        }
    }
    text
}

/// Clean human-readable label for a `ConfigVar` using native `GetDisplayName` + `GetDisplayNameKey(i)` substitution.
fn var_display_name(var: &Handle) -> String {
    let key_size = (n(var, "GetDisplayNameKeysSize", &[]) as i32).max(0) as usize;
    let disp_hash = id(var, "GetDisplayName", &[]);
    let text = if key_size > 0 {
        let mut tmpl = game_loc_cname(disp_hash);
        if tmpl.is_empty() {
            tmpl = CName(disp_hash).text().to_string();
        }
        let mut parts = Vec::with_capacity(key_size);
        for i in 0..key_size {
            let kh = id(var, "GetDisplayNameKey", &[A::N(i as f64)]);
            let loc_p = game_loc_cname(kh);
            parts.push(if !loc_p.is_empty() { loc_p } else { CName(kh).text().to_string() });
        }
        substitute_display_name(&tmpl, &parts)
    } else {
        game_loc_cname(disp_hash)
    };
    if !text.is_empty() {
        return text;
    }
    let raw_disp = CName(disp_hash).text();
    if !raw_disp.is_empty() && raw_disp != "None" {
        return raw_disp.to_string();
    }
    let vn = id(var, "GetName", &[]);
    CName(vn).text().to_string()
}

fn group_display_name(grp: &Handle) -> String {
    let dh = id(grp, "GetDisplayName", &[]);
    let loc_s = game_loc_cname(dh);
    if !loc_s.is_empty() {
        return loc_s;
    }
    let raw = CName(dh).text();
    if !raw.is_empty() && raw != "None" {
        return raw.to_string();
    }
    let nh = id(grp, "GetName", &[]);
    CName(nh).text().to_string()
}

fn format_float_value(v: f64, step: f64) -> String {
    let prec = float_precision(step);
    format!("{v:.prec$}")
}

fn float_precision(step: f64) -> usize {
    let s = step.abs();
    if s >= 0.999 {
        0
    } else if s >= 0.099 {
        1
    } else {
        2
    }
}

fn format_key_binding(raw: &str) -> String {
    if raw.is_empty() || raw == "None" || raw == "IK_None" {
        return "—".to_string();
    }
    let trimmed = raw.strip_prefix("IK_").unwrap_or(raw);
    match trimmed {
        "LeftMouse" => "LMB".into(),
        "RightMouse" => "RMB".into(),
        "MiddleMouse" => "MMB".into(),
        "Mouse4" => "Mouse 4".into(),
        "Mouse5" => "Mouse 5".into(),
        "MouseWheelUp" => "Wheel Up".into(),
        "MouseWheelDown" => "Wheel Down".into(),
        "LControl" => "LCtrl".into(),
        "RControl" => "RCtrl".into(),
        "LShift" => "LShift".into(),
        "RShift" => "RShift".into(),
        "LAlt" => "LAlt".into(),
        "RAlt" => "RAlt".into(),
        "Escape" => "Esc".into(),
        "Backspace" => "Bksp".into(),
        "CapsLock" => "Caps".into(),
        other => other.replace('_', " "),
    }
}

// ---- Policy & Var data model
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VarKind {
    Bool,
    Int,
    Float,
    IntList,
    FloatList,
    StringList,
    NameList,
    KeyBinding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdatePolicy {
    Immediately,
    ConfirmationRequired,
    RestartRequired,
    LoadLastCheckpoint,
    Other,
}

impl UpdatePolicy {
    fn from_raw(v: f64) -> Self {
        let c = v.round() as i64;
        if c == ev("ConfigVarUpdatePolicy", "Immediately").round() as i64 {
            Self::Immediately
        } else if c == ev("ConfigVarUpdatePolicy", "ConfirmationRequired").round() as i64 {
            Self::ConfirmationRequired
        } else if c == ev("ConfigVarUpdatePolicy", "RestartRequired").round() as i64 {
            Self::RestartRequired
        } else if c == ev("ConfigVarUpdatePolicy", "LoadLastCheckpointRequired").round() as i64 {
            Self::LoadLastCheckpoint
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Debug)]
struct VarEntry {
    id: String,
    group_hash: u64,
    var_hash: u64,
    group_path: String,
    var_name: String,
    subgroup_label: String,
    label: String,
    description: String,
    warning: String,
    kind: VarKind,
    policy: UpdatePolicy,
    disabled: bool,
    sub_option: bool,
    modified_sym: &'static str,
    // Typed payload
    bool_val: bool,
    num_val: f64,
    num_min: f64,
    num_max: f64,
    num_step: f64,
    list_idx: usize,
    list_labels: Vec<String>,
    list_raw_names: Vec<u64>,
    value_text: String,
    default_text: String,
}

#[derive(Clone, Debug)]
struct SubgroupData {
    id: String,
    label: String,
    vars: Vec<VarEntry>,
}

#[derive(Clone, Debug)]
struct CategoryData {
    group_hash: u64,
    path: String,
    label: String,
    direct_vars: Vec<VarEntry>,
    subgroups: Vec<SubgroupData>,
}

#[derive(Clone, Debug)]
enum ListRow {
    Subgroup { id: String, label: String, count: usize },
    Var(VarEntry),
}

#[derive(Clone, Debug, PartialEq)]
struct HoverInfo {
    category: String,
    subgroup: String,
    label: String,
    value: String,
    default_val: String,
    description: String,
    warning: String,
    policy: UpdatePolicy,
    disabled: bool,
    modified_sym: &'static str,
}

fn read_list_labels(var: &Handle, kind: VarKind, var_hash: u64) -> (Vec<String>, Vec<u64>, usize) {
    let has_disp = b(var, "ListHasDisplayValues", &[]);
    let idx = (n(var, "GetIndex", &[]) as i32).max(0) as usize;
    let Some(arr_owned) = rt::call(var, "GetValues", &[]) else {
        return (Vec::new(), Vec::new(), 0);
    };
    let arr = Val::of(&arr_owned);
    let len = arr.len();
    let mut labels = Vec::with_capacity(len);
    let mut raw_names = Vec::new();
    let is_vo = var_hash == cname("VoiceOver");
    let ru_key = cname("UI-Settings-Language-Russian");
    let ru2_key = cname("UI-Settings-Language-Russian2");
    for i in 0..len {
        if kind == VarKind::NameList {
            let h = arr.at(i).map_or(0, |v| v.name_hash());
            raw_names.push(h);
        }
        let disp = if has_disp {
            let mut dh = id(var, "GetDisplayValue", &[A::N(i as f64)]);
            if is_vo && dh == ru_key {
                dh = ru2_key;
            }
            let s0 = game_loc_cname(dh);
            if !s0.is_empty() {
                s0
            } else {
                CName(dh).text().to_string()
            }
        } else {
            match kind {
                VarKind::IntList => format!("{}", arr.at(i).and_then(|v| v.num()).unwrap_or(0.0).round() as i64),
                VarKind::FloatList => format!("{:.2}", arr.at(i).and_then(|v| v.num()).unwrap_or(0.0)),
                VarKind::StringList => {
                    let raw = arr.at(i).map(|v| v.text()).unwrap_or_default();
                    let l = d::loc(&raw);
                    if !l.is_empty() { l } else { raw }
                }
                VarKind::NameList => {
                    let h = arr.at(i).map_or(0, |v| v.name_hash());
                    let l = game_loc_cname(h);
                    if !l.is_empty() { l } else { CName(h).text().to_string() }
                }
                _ => String::new(),
            }
        };
        labels.push(disp);
    }
    let clamped = if len == 0 { 0 } else { idx.min(len - 1) };
    (labels, raw_names, clamped)
}

fn read_var_entry(var: &Handle, subgroup_label: &str, force_visible: bool, is_key_bindings_cat: bool) -> Option<VarEntry> {
    if var.is_null() {
        return None;
    }
    if !force_visible && !b(var, "IsVisible", &[]) {
        return None;
    }
    let raw_type = n(var, "GetType", &[]).round() as i64;
    let kind = if raw_type == ev("ConfigVarType", "Bool").round() as i64 {
        VarKind::Bool
    } else if raw_type == ev("ConfigVarType", "Int").round() as i64 {
        VarKind::Int
    } else if raw_type == ev("ConfigVarType", "Float").round() as i64 {
        VarKind::Float
    } else if raw_type == ev("ConfigVarType", "IntList").round() as i64 {
        VarKind::IntList
    } else if raw_type == ev("ConfigVarType", "FloatList").round() as i64 {
        VarKind::FloatList
    } else if raw_type == ev("ConfigVarType", "StringList").round() as i64 {
        VarKind::StringList
    } else if raw_type == ev("ConfigVarType", "NameList").round() as i64 {
        VarKind::NameList
    } else if raw_type == ev("ConfigVarType", "Name").round() as i64 && is_key_bindings_cat {
        VarKind::KeyBinding
    } else {
        return None;
    };

    let group_hash = id(var, "GetGroupPath", &[]);
    let var_hash = id(var, "GetName", &[]);
    let group_path = CName(group_hash).text().to_string();
    let var_name = CName(var_hash).text().to_string();
    let label = var_display_name(var);
    let description = game_loc_cname(id(var, "GetDescription", &[]));
    let warning = game_loc_cname(id(var, "GetWarning", &[]));
    let policy = UpdatePolicy::from_raw(n(var, "GetUpdatePolicy", &[]));
    let disabled = b(var, "IsDisabled", &[]);
    let sub_option = b(var, "IsSubOption", &[]);
    let has_req = b(var, "HasRequestedValue", &[]);
    let mod_since = b(var, "WasModifiedSinceLastSave", &[]);
    let modified_sym = match policy {
        UpdatePolicy::ConfirmationRequired if has_req => "*",
        UpdatePolicy::RestartRequired | UpdatePolicy::LoadLastCheckpoint if has_req || mod_since => "!",
        _ => "",
    };

    let mut bool_val = false;
    let mut num_val = 0.0;
    let mut num_min = 0.0;
    let mut num_max = 1.0;
    let mut num_step = 1.0;
    let mut list_idx = 0usize;
    let mut list_labels = Vec::new();
    let mut list_raw_names = Vec::new();
    let value_text: String;
    let default_text: String;

    match kind {
        VarKind::Bool => {
            bool_val = b(var, "GetValue", &[]);
            let def = b(var, "GetDefaultValue", &[]);
            let on_s = game_loc_key("UI-Settings-On", &loc::tr("ВКЛ", "ON"));
            let off_s = game_loc_key("UI-Settings-Off", &loc::tr("ВЫКЛ", "OFF"));
            value_text = if bool_val { on_s.clone() } else { off_s.clone() };
            default_text = if def { on_s } else { off_s };
        }
        VarKind::Int => {
            num_val = n(var, "GetValue", &[]).round();
            num_min = n(var, "GetMinValue", &[]).round();
            num_max = n(var, "GetMaxValue", &[]).round();
            num_step = n(var, "GetStepValue", &[]).abs().max(1.0).round();
            let def = n(var, "GetDefaultValue", &[]).round();
            value_text = format!("{}", num_val as i64);
            default_text = format!("{}", def as i64);
        }
        VarKind::Float => {
            num_val = n(var, "GetValue", &[]);
            num_min = n(var, "GetMinValue", &[]);
            num_max = n(var, "GetMaxValue", &[]);
            num_step = n(var, "GetStepValue", &[]).abs().max(0.005);
            let def = n(var, "GetDefaultValue", &[]);
            value_text = format_float_value(num_val, num_step);
            default_text = format_float_value(def, num_step);
        }
        VarKind::IntList | VarKind::FloatList | VarKind::StringList | VarKind::NameList => {
            let (lbls, raw_ns, idx) = read_list_labels(var, kind, var_hash);
            if lbls.is_empty() {
                return None;
            }
            let def_idx = (n(var, "GetDefaultIndex", &[]) as i32).max(0) as usize;
            value_text = lbls.get(idx).cloned().unwrap_or_default();
            default_text = lbls.get(def_idx).cloned().unwrap_or_default();
            list_idx = idx;
            list_labels = lbls;
            list_raw_names = raw_ns;
        }
        VarKind::KeyBinding => {
            let vh = id(var, "GetValue", &[]);
            let dh = id(var, "GetDefaultValue", &[]);
            value_text = format_key_binding(CName(vh).text());
            default_text = format_key_binding(CName(dh).text());
        }
    }

    Some(VarEntry {
        id: format!("{group_path}/{var_name}"),
        group_hash,
        var_hash,
        group_path,
        var_name,
        subgroup_label: subgroup_label.to_string(),
        label,
        description,
        warning,
        kind,
        policy,
        disabled,
        sub_option,
        modified_sym,
        bool_val,
        num_val,
        num_min,
        num_max,
        num_step,
        list_idx,
        list_labels,
        list_raw_names,
        value_text,
        default_text,
    })
}

/// Append useful game vars hidden behind flat-only modal screens (Gamma/HDR calibration on `/video/display`,
/// `InputSchemesMode` on `/controls/controller`) when present in `UserSettings`.
fn append_extra_vars(us: &Handle, sub_path: &str, sub_label: &str, out: &mut Vec<VarEntry>) {
    let have: HashSet<u64> = out.iter().map(|v| v.var_hash).collect();
    if sub_path == "/video/display" {
        let gh = cname("/video/display");
        let hdr_v = get_var_safe(us, gh, cname("HDRModes"));
        let hdr_on = !hdr_v.is_null() && (n(&hdr_v, "GetIndex", &[]) as i32) > 0;
        let extras: &[&str] = if hdr_on {
            &["MaxMonitorBrightness", "PaperWhiteLevel", "TonemappingMidpoint", "Saturation"]
        } else {
            &["Gamma"]
        };
        for name in extras {
            let vh = cname(name);
            if have.contains(&vh) {
                continue;
            }
            let var = get_var_safe(us, gh, vh);
            if let Some(ve) = read_var_entry(&var, sub_label, true, false) {
                out.push(ve);
            }
        }
    } else if sub_path == "/controls/controller" {
        let gh = cname("/controls/controller");
        let vh = cname("InputSchemesMode");
        if !have.contains(&vh) {
            let var = get_var_safe(us, gh, vh);
            if let Some(ve) = read_var_entry(&var, sub_label, true, false) {
                out.push(ve);
            }
        }
    }
}

/// Scan all native game setting categories & subgroups directly from `UserSettings.GetRootGroup()`.
fn scan_categories() -> Vec<CategoryData> {
    let us = user_settings();
    if us.is_null() {
        return Vec::new();
    }
    let root = o(&us, "GetRootGroup", &[]);
    if root.is_null() {
        return Vec::new();
    }
    let pre = is_pre_game();
    let kb_hash = cname("/key_bindings");
    let mut cats = Vec::new();
    for grp in os(&root, "GetGroups", &[A::B(pre)]) {
        if grp.is_null() {
            continue;
        }
        let group_hash = id(&grp, "GetPath", &[]);
        let path = CName(group_hash).text().to_string();
        let label = group_display_name(&grp);
        let is_kb = group_hash == kb_hash;

        let mut direct_vars = Vec::new();
        if b(&grp, "HasVars", &[A::B(pre)]) {
            for v in os(&grp, "GetVars", &[A::B(pre)]) {
                if let Some(ve) = read_var_entry(&v, "", false, is_kb) {
                    direct_vars.push(ve);
                }
            }
        }

        let mut subgroups = Vec::new();
        for sub in os(&grp, "GetGroups", &[A::B(pre)]) {
            if sub.is_null() || b(&sub, "IsEmpty", &[A::B(pre)]) {
                continue;
            }
            let sub_path = CName(id(&sub, "GetPath", &[])).text().to_string();
            let sub_label = group_display_name(&sub);
            let mut vars = Vec::new();
            if b(&sub, "HasVars", &[A::B(pre)]) {
                for v in os(&sub, "GetVars", &[A::B(pre)]) {
                    if let Some(ve) = read_var_entry(&v, &sub_label, false, is_kb) {
                        vars.push(ve);
                    }
                }
            }
            append_extra_vars(&us, &sub_path, &sub_label, &mut vars);
            if !vars.is_empty() {
                subgroups.push(SubgroupData { id: sub_path, label: sub_label, vars });
            }
        }

        if !direct_vars.is_empty() || !subgroups.is_empty() {
            cats.push(CategoryData { group_hash, path, label, direct_vars, subgroups });
        }
    }
    cats
}

/// Re-scan ONLY the active category (fast — avoids enumerating all 9 tabs on every single edit!).
fn scan_single_category(cat_hash: u64) -> Option<CategoryData> {
    let us = user_settings();
    if us.is_null() || cat_hash == 0 || !b(&us, "HasGroup", &[A::Name(cat_hash)]) {
        return None;
    }
    let grp = o(&us, "GetGroup", &[A::Name(cat_hash)]);
    if grp.is_null() {
        return None;
    }
    let pre = is_pre_game();
    let is_kb = cat_hash == cname("/key_bindings");
    let path = CName(cat_hash).text().to_string();
    let label = group_display_name(&grp);

    let mut direct_vars = Vec::new();
    if b(&grp, "HasVars", &[A::B(pre)]) {
        for v in os(&grp, "GetVars", &[A::B(pre)]) {
            if let Some(ve) = read_var_entry(&v, "", false, is_kb) {
                direct_vars.push(ve);
            }
        }
    }

    let mut subgroups = Vec::new();
    for sub in os(&grp, "GetGroups", &[A::B(pre)]) {
        if sub.is_null() || b(&sub, "IsEmpty", &[A::B(pre)]) {
            continue;
        }
        let sub_path = CName(id(&sub, "GetPath", &[])).text().to_string();
        let sub_label = group_display_name(&sub);
        let mut vars = Vec::new();
        if b(&sub, "HasVars", &[A::B(pre)]) {
            for v in os(&sub, "GetVars", &[A::B(pre)]) {
                if let Some(ve) = read_var_entry(&v, &sub_label, false, is_kb) {
                    vars.push(ve);
                }
            }
        }
        append_extra_vars(&us, &sub_path, &sub_label, &mut vars);
        if !vars.is_empty() {
            subgroups.push(SubgroupData { id: sub_path, label: sub_label, vars });
        }
    }
    Some(CategoryData { group_hash: cat_hash, path, label, direct_vars, subgroups })
}

fn flatten_category(cat: &CategoryData, collapsed: &HashSet<String>) -> Vec<ListRow> {
    let mut rows = Vec::new();
    for v in &cat.direct_vars {
        rows.push(ListRow::Var(v.clone()));
    }
    for sub in &cat.subgroups {
        rows.push(ListRow::Subgroup { id: sub.id.clone(), label: sub.label.clone(), count: sub.vars.len() });
        if !collapsed.contains(&sub.id) {
            for v in &sub.vars {
                rows.push(ListRow::Var(v.clone()));
            }
        }
    }
    rows
}

/// Structural signature of the list rows; when unchanged, values refresh in-place without rebuilding widgets.
fn rows_signature(rows: &[ListRow], collapsed: &HashSet<String>) -> String {
    let mut out = String::with_capacity(rows.len() * 24);
    for r in rows {
        match r {
            ListRow::Subgroup { id, label, count } => {
                out.push('H');
                out.push_str(id);
                out.push(':');
                out.push_str(label);
                out.push(':');
                out.push_str(&count.to_string());
                out.push(if collapsed.contains(id) { '0' } else { '1' });
                out.push('\u{2}');
            }
            ListRow::Var(v) => {
                out.push('V');
                out.push_str(&v.id);
                out.push(':');
                out.push_str(&format!("{:?}:{}:{}:{}", v.kind, u8::from(v.disabled), u8::from(v.sub_option), v.list_labels.len()));
                out.push('\u{2}');
            }
        }
    }
    out
}

fn var_value_changed(a: &VarEntry, b: &VarEntry) -> bool {
    a.bool_val != b.bool_val
        || (a.num_val - b.num_val).abs() > 1e-6
        || a.list_idx != b.list_idx
        || a.value_text != b.value_text
        || a.modified_sym != b.modified_sym
        || a.label != b.label
}

// ---- Applying edits to UserSettings
/// Schedule `RequestSaveUserSettings()` a few engine ticks later: `ConfigVar::SetValue/SetIndex` queues changes into
/// `inGameConfigUserSettings::pendingImmediateVars` (+456) and `ConfirmChanges` sets an atomic flag (+624), both of
/// which are committed to serialized values on the next `inGameConfigUserSettings::Update()` tick. Calling
/// `RequestSaveUserSettings()` synchronously on the same frame would serialize the pre-edit value to UserSettings.json.
fn save_if_immediate() -> bool {
    let us = user_settings();
    if us.is_null() {
        return false;
    }
    let needs_gate = b(&us, "NeedsConfirmation", &[]) || b(&us, "NeedsRestartToApply", &[]) || b(&us, "NeedsLoadLastCheckpoint", &[]);
    if !needs_gate {
        let mut s = shared_lock();
        s.pending_save_ticks = s.pending_save_ticks.max(3);
        refresh_pending_async_flag(&s);
        return true;
    }
    false
}

fn write_var_bool(group_hash: u64, var_hash: u64, val: bool) -> bool {
    let us = user_settings();
    let var = get_var_safe(&us, group_hash, var_hash);
    if var.is_null() || b(&var, "IsDisabled", &[]) {
        return false;
    }
    rt::call(&var, "SetValue", &[A::B(val)]);
    save_if_immediate();
    true
}

fn write_var_num(group_hash: u64, var_hash: u64, kind: VarKind, val: f64, commit_save: bool) -> bool {
    let us = user_settings();
    let var = get_var_safe(&us, group_hash, var_hash);
    if var.is_null() || b(&var, "IsDisabled", &[]) {
        return false;
    }
    match kind {
        VarKind::Int => {
            let lo = n(&var, "GetMinValue", &[]).round();
            let hi = n(&var, "GetMaxValue", &[]).round();
            let step = n(&var, "GetStepValue", &[]).abs().max(1.0).round();
            let snapped = snap_value(val, lo, hi, step, true);
            rt::call(&var, "SetValue", &[A::N(snapped)]);
        }
        VarKind::Float => {
            let lo = n(&var, "GetMinValue", &[]);
            let hi = n(&var, "GetMaxValue", &[]);
            let step = n(&var, "GetStepValue", &[]).abs().max(0.005);
            let snapped = snap_value(val, lo, hi, step, false);
            rt::call(&var, "SetValue", &[A::N(snapped)]);
        }
        _ => return false,
    }
    if commit_save {
        save_if_immediate();
    }
    true
}

fn snap_value(val: f64, lo: f64, hi: f64, step: f64, is_int: bool) -> f64 {
    let (a, b_hi) = (lo.min(hi), lo.max(hi));
    let s = step.abs().max(if is_int { 1.0 } else { 1e-4 });
    let snapped = (a + ((val - a) / s).round() * s).clamp(a, b_hi);
    if is_int {
        snapped.round()
    } else {
        (snapped * 10000.0).round() / 10000.0
    }
}

fn write_var_list(m: Option<&mut Menu>, group_hash: u64, var_hash: u64, idx: usize) -> Result<usize, String> {
    let us = user_settings();
    let var = get_var_safe(&us, group_hash, var_hash);
    if var.is_null() || b(&var, "IsDisabled", &[]) {
        return Err("disabled or missing".into());
    }
    let Some(arr_owned) = rt::call(&var, "GetValues", &[]) else {
        return Err("no values".into());
    };
    let arr = Val::of(&arr_owned);
    let len = arr.len();
    if len == 0 {
        return Err("empty list".into());
    }
    let target = idx % len;
    // VoiceOver guard matching SettingsSelectorControllerLanguagesList
    if var_hash == cname("VoiceOver") {
        let lang_hash = arr.at(target).map_or(0, |v| v.name_hash());
        if lang_hash != 0 {
            let installed = rt::global_call("IsLanguageVoicePackInstalled", &[A::Name(lang_hash)])
                .and_then(|o| Val::of(&o).num())
                .is_none_or(|x| x != 0.0);
            if !installed {
                let msg = game_loc_key("LocKey#76946", &loc::tr("Языковой пакет не установлен", "Language pack not installed"));
                if let Some(menu) = m {
                    toast(menu, &msg);
                }
                return Err(msg);
            }
        }
    }
    rt::call(&var, "SetIndex", &[A::N(target as f64)]);
    if var_hash == cname("OnScreen") {
        sd::use_game_language();
    }
    save_if_immediate();
    Ok(target)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PendingFlags {
    needs_confirm: bool,
    needs_restart: bool,
    needs_checkpoint: bool,
    modified: bool,
}

fn read_pending_flags() -> PendingFlags {
    let us = user_settings();
    if us.is_null() {
        return PendingFlags::default();
    }
    PendingFlags {
        needs_confirm: b(&us, "NeedsConfirmation", &[]),
        needs_restart: b(&us, "NeedsRestartToApply", &[]),
        needs_checkpoint: b(&us, "NeedsLoadLastCheckpoint", &[]),
        modified: b(&us, "WasModifiedSinceLastSave", &[]),
    }
}

// ---- Native `inGameConfigUserSettings` confirm flags for RestartRequired (+632) & LoadLastCheckpointRequired (+640)
// CDPR exposes `ConfirmChanges` (+624) and `Reject*` (+628/+636/+644) to scripts, while the `RestartRequired` (+632)
// and `LoadLastCheckpointRequired` (+640) confirm flags are only set inside the native flatscreen popup callbacks
// (`RequestNeedsRestartDialog` / `RequestLoadLastCheckpointDialog`). Without setting `+640` before `LoadLastCheckpoint(true)`,
// `inGameConfigUserSettings::ProcessLoadLastCheckpointChanges` never commits `pendingLoadLastCheckpointVars` (e.g.
// `/gameplay/difficulty::GameDifficulty`), so reloading the checkpoint reverts to the previous difficulty (issue #596).
//
// We resolve the singleton getter and exact confirm offsets dynamically from RTTI + `CBaseFunction_Handlers` by decoding
// the 28-byte native thunks of `ConfirmChanges`, `RejectChanges`, `RejectRestartToApply`, and
// `RejectLoadLastCheckpointChanges`, and cross-checking their `(confirm, reject)` pair invariant before writing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UserSettingsConfirmOffsets {
    singleton_getter: usize,
    confirm_restart: usize,
    confirm_checkpoint: usize,
}

/// Decode a 28-byte `UserSettings::Confirm*/Reject*` native script thunk:
/// `sub rsp, 28h; inc qword ptr [rdx]; call <get_singleton>; mov ecx, 1; xchg ecx, [rax + disp32]; add rsp, 28h; ret`.
/// Returns `(singleton_getter_addr, flag_byte_offset)`.
fn parse_atomic_flag_setter(bytes: &[u8; 28], handler_addr: usize) -> Option<(usize, usize)> {
    const PROLOGUE: [u8; 8] = [0x48, 0x83, 0xEC, 0x28, 0x48, 0xFF, 0x02, 0xE8];
    const SET_XCHG: [u8; 7] = [0xB9, 0x01, 0x00, 0x00, 0x00, 0x87, 0x88];
    const EPILOGUE: [u8; 5] = [0x48, 0x83, 0xC4, 0x28, 0xC3];
    if bytes[0..8] != PROLOGUE || bytes[12..19] != SET_XCHG || bytes[23..28] != EPILOGUE {
        return None;
    }
    let rel = i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let getter = handler_addr.wrapping_add(12).wrapping_add_signed(rel as isize);
    let offset = u32::from_le_bytes([bytes[19], bytes[20], bytes[21], bytes[22]]) as usize;
    if getter == 0 || offset < 8 || offset > 0x2000 {
        return None;
    }
    Some((getter, offset))
}

fn validate_confirm_pairs(
    confirm_changes: (usize, usize),
    reject_changes: (usize, usize),
    reject_restart: (usize, usize),
    reject_checkpoint: (usize, usize),
) -> Option<UserSettingsConfirmOffsets> {
    let (g, off_cc) = confirm_changes;
    if reject_changes.0 != g || reject_restart.0 != g || reject_checkpoint.0 != g {
        return None;
    }
    if reject_changes.1 != off_cc + 4 {
        return None;
    }
    let (off_rr, off_rc) = (reject_restart.1, reject_checkpoint.1);
    if off_rr <= reject_changes.1 || off_rc <= off_rr {
        return None;
    }
    if (off_rr - reject_changes.1) % 8 != 0 || (off_rc - reject_changes.1) % 8 != 0 {
        return None;
    }
    Some(UserSettingsConfirmOffsets {
        singleton_getter: g,
        confirm_restart: off_rr - 4,
        confirm_checkpoint: off_rc - 4,
    })
}

fn resolve_user_settings_confirm_offsets(us: &Handle) -> Option<UserSettingsConfirmOffsets> {
    static CACHED: OnceLock<Option<UserSettingsConfirmOffsets>> = OnceLock::new();
    *CACHED.get_or_init(|| {
        if us.is_null() {
            return None;
        }
        let handlers = red4ext_abi::reloc::resolve(red4ext_abi::hashes::CBaseFunction_Handlers)?;
        let decode_method = |name: &str| -> Option<(usize, usize)> {
            // SAFETY: `us.instance` is a live `UserSettings` RTTI object.
            let func = unsafe { crate::script_call::find_function(us.instance, name, 0) }?;
            let reg = func.reg_index() as usize;
            let handler_addr = cvr_engine::code::read::<usize>(handlers + reg * core::mem::size_of::<usize>())?;
            if handler_addr < 0x10000 {
                return None;
            }
            let bytes = cvr_engine::code::read::<[u8; 28]>(handler_addr)?;
            parse_atomic_flag_setter(&bytes, handler_addr)
        };
        let cc = decode_method("ConfirmChanges")?;
        let rc = decode_method("RejectChanges")?;
        let rr = decode_method("RejectRestartToApply")?;
        let rl = decode_method("RejectLoadLastCheckpointChanges")?;
        let resolved = validate_confirm_pairs(cc, rc, rr, rl);
        if let Some(off) = resolved {
            cvr_host::log!(
                "[VRGameSettings] resolved native UserSettings confirm flags: restart=+{:#x} checkpoint=+{:#x}\n",
                off.confirm_restart,
                off.confirm_checkpoint
            );
        } else {
            cvr_host::log!("[VRGameSettings] WARNING: failed to validate native UserSettings confirm flag layout\n");
        }
        resolved
    })
}

fn trigger_native_confirm_flag(us: &Handle, checkpoint: bool) -> bool {
    let Some(off) = resolve_user_settings_confirm_offsets(us) else {
        return false;
    };
    type GetSingletonFn = unsafe extern "C" fn() -> usize;
    // SAFETY: `singleton_getter` was decoded from `UserSettings::ConfirmChanges` and verified identical across all four thunks.
    let singleton = unsafe {
        let getter: GetSingletonFn = core::mem::transmute(off.singleton_getter);
        getter()
    };
    if singleton < 0x10000 {
        return false;
    }
    let byte_off = if checkpoint { off.confirm_checkpoint } else { off.confirm_restart };
    // SAFETY: verified atomic 32-bit flag inside `inGameConfigUserSettings`, written with the exact same atomic exchange
    // as `sub_140B81DC0` (LoadLastCheckpoint dialog confirm callback) / `inGameConfigUserSettings::Process*Changes`.
    unsafe {
        let flag = AtomicI32::from_ptr((singleton + byte_off) as *mut i32);
        flag.swap(1, Ordering::AcqRel);
    }
    true
}

fn do_apply(m: &mut Menu) {
    flush_all_sliders(m);
    let us = user_settings();
    if us.is_null() {
        return;
    }
    let f = read_pending_flags();
    if f.needs_checkpoint && !f.needs_confirm {
        if m.gsettings.confirm_checkpoint_until <= m.time {
            m.gsettings.confirm_checkpoint_until = m.time + 5.0;
            let msg = loc::tr(
                "Нажмите «Применить» ещё раз — загрузится последняя контрольная точка",
                "Press Apply again — will reload last checkpoint",
            );
            toast(m, &msg);
            refresh_status_ui(m);
            return;
        }
        m.gsettings.confirm_checkpoint_until = 0.0;
        let committed = trigger_native_confirm_flag(&us, true);
        if committed {
            let mut s = shared_lock();
            s.pending_checkpoint_stage = 1;
            s.pending_checkpoint_ticks = 60;
            refresh_pending_async_flag(&s);
            cvr_host::log!("[VRGameSettings] Confirmed LoadLastCheckpoint changes; waiting for engine commit before save & reload\n");
        } else {
            // Fallback if thunk layout changed in a future patch: still try native dialog so changes are not silently dropped.
            cvr_host::log!("[VRGameSettings] WARNING: native checkpoint confirm unavailable; falling back to RequestLoadLastCheckpointDialog\n");
            rt::call(&us, "RequestLoadLastCheckpointDialog", &[]);
        }
        let msg = loc::tr("Загрузка контрольной точки…", "Loading last checkpoint…");
        toast(m, &msg);
        m.gsettings.dirty_scan = true;
        return;
    }
    m.gsettings.confirm_checkpoint_until = 0.0;

    let mut applied = false;
    if f.needs_confirm {
        rt::call(&us, "ConfirmChanges", &[]);
        // ConfirmChanges applies asynchronously on the next engine tick; schedule RequestSaveUserSettings once NeedsConfirmation clears!
        m.gsettings.pending_save_after_confirm = true;
        let mut s = shared_lock();
        s.pending_save_after_confirm = true;
        refresh_pending_async_flag(&s);
        applied = true;
    } else if f.needs_restart {
        if trigger_native_confirm_flag(&us, false) {
            let mut s = shared_lock();
            s.pending_save_after_restart = true;
            refresh_pending_async_flag(&s);
        } else {
            m.gsettings.pending_save_ticks = m.gsettings.pending_save_ticks.max(3);
            let mut s = shared_lock();
            s.pending_save_ticks = s.pending_save_ticks.max(3);
            refresh_pending_async_flag(&s);
        }
        applied = true;
    } else if f.modified {
        m.gsettings.pending_save_ticks = m.gsettings.pending_save_ticks.max(3);
        let mut s = shared_lock();
        s.pending_save_ticks = s.pending_save_ticks.max(3);
        refresh_pending_async_flag(&s);
        applied = true;
    }
    let f_after = read_pending_flags();
    if f_after.needs_restart || f.needs_restart {
        let msg = game_loc_key("LocKey#76948", &loc::tr("Сохранено — требуется перезапуск игры", "Saved — restart required"));
        toast(m, &msg);
    } else if f_after.needs_checkpoint {
        m.gsettings.confirm_checkpoint_until = m.time + 5.0;
        let msg = loc::tr(
            "Нажмите «Применить» ещё раз — загрузится последняя контрольная точка",
            "Press Apply again — will reload last checkpoint",
        );
        toast(m, &msg);
    } else if applied {
        let msg = loc::tr("Настройки применены и сохранены", "Settings applied and saved");
        toast(m, &msg);
    } else {
        let msg = loc::tr("Нет несохранённых изменений", "No pending changes");
        toast(m, &msg);
    }
    m.gsettings.dirty_scan = true;
}

fn do_reset(m: &mut Menu) {
    m.gsettings.queued_sliders.clear();
    m.gsettings.confirm_checkpoint_until = 0.0;
    m.gsettings.confirm_defaults_until = 0.0;
    let us = user_settings();
    if us.is_null() {
        return;
    }
    let mut rejected = false;
    if b(&us, "NeedsConfirmation", &[]) {
        rt::call(&us, "RejectChanges", &[]);
        rejected = true;
    }
    if b(&us, "NeedsRestartToApply", &[]) {
        rt::call(&us, "RejectRestartToApply", &[]);
        rejected = true;
    }
    if b(&us, "NeedsLoadLastCheckpoint", &[]) {
        rt::call(&us, "RejectLoadLastCheckpointChanges", &[]);
        rejected = true;
    }
    if rejected {
        let msg = loc::tr("Изменения отменены", "Changes reverted");
        toast(m, &msg);
        m.gsettings.dirty_scan = true;
    } else {
        let msg = loc::tr("Нет изменений для отмены", "No changes to revert");
        toast(m, &msg);
    }
}

fn do_restore_defaults(m: &mut Menu, bypass_confirm: bool) {
    flush_all_sliders(m);
    if !bypass_confirm && m.gsettings.confirm_defaults_until <= m.time {
        m.gsettings.confirm_defaults_until = m.time + 4.5;
        let msg = loc::tr(
            "Нажмите «По умолчанию» ещё раз для сброса текущей вкладки",
            "Press Defaults again to reset current tab",
        );
        toast(m, &msg);
        refresh_status_ui(m);
        return;
    }
    m.gsettings.confirm_defaults_until = 0.0;
    let us = user_settings();
    let Some(cat) = m.gsettings.cats.get(m.gsettings.tab_idx).cloned() else { return };
    if us.is_null() {
        return;
    }
    let mut count = 0usize;
    let mut restore_list = |vars: &[VarEntry]| {
        for v in vars {
            if v.disabled || v.kind == VarKind::KeyBinding {
                continue;
            }
            let h = get_var_safe(&us, v.group_hash, v.var_hash);
            if !h.is_null() && b(&h, "RestoreDefault", &[]) {
                count += 1;
            }
        }
    };
    restore_list(&cat.direct_vars);
    for sub in &cat.subgroups {
        restore_list(&sub.vars);
    }
    save_if_immediate();
    let msg = if count > 0 {
        loc::tr("Сброшено к настройкам по умолчанию", "Restored defaults for this tab")
    } else {
        loc::tr("Уже установлены значения по умолчанию", "Already at default values")
    };
    toast(m, &msg);
    m.gsettings.dirty_scan = true;
}

// ---- Per-row slot & per-menu state
type RowRefresh = Rc<dyn Fn(&VarEntry)>;

struct VarSlot {
    row: ListRow,
    held: Rc<Cell<bool>>,
    refresh: Option<RowRefresh>,
}
type SlotRef = Rc<RefCell<VarSlot>>;

struct SliderQueue {
    group_hash: u64,
    var_hash: u64,
    kind: VarKind,
    val: f64,
}

#[derive(Default)]
pub(super) struct GSettingsState {
    pub active: bool,
    cats: Vec<CategoryData>,
    tab_idx: usize,
    offsets: HashMap<usize, f64>,
    collapsed: HashSet<String>,
    // Widgets owned by current draw
    panel: Handle,
    host: Handle,
    view: Option<ViewRef>,
    current_view: Rc<RefCell<Option<ViewRef>>>,
    view_tab: Option<usize>,
    tabs: Vec<BtnRef>,
    arrows: Vec<BtnRef>,
    status_pill_bg: Handle,
    status_pill_edge: Vec<Handle>,
    status_pill_txt: Handle,
    // Right description box widgets
    desc_cat: Handle,
    desc_title: Handle,
    desc_val: Handle,
    desc_body: Handle,
    desc_warn: Handle,
    desc_policy: Handle,
    desc_summary: Handle,
    // Action bar dynamic buttons
    apply_btn: Option<BtnRef>,
    reset_btn: Option<BtnRef>,
    defaults_btn: Option<BtnRef>,
    // Live row data & diffing
    sig: Option<String>,
    slots: Vec<SlotRef>,
    hover_map: HashMap<String, HoverInfo>,
    hovered_key: Option<String>,
    last_hover_info: Option<HoverInfo>,
    // Slider throttling
    queued_sliders: HashMap<String, SliderQueue>,
    sent_sliders: HashMap<String, f64>,
    // Confirmations, polling, and gamepad buttons
    confirm_defaults_until: f64,
    confirm_checkpoint_until: f64,
    pending_save_after_confirm: bool,
    pending_save_ticks: u8,
    dirty_scan: bool,
    poll_at: f64,
    prev_btns: u16,
    last_flags: PendingFlags,
}

thread_local! {
    static ACTIVE_TAB: Cell<usize> = const { Cell::new(0) };
    static APPLY_LIT: Cell<bool> = const { Cell::new(false) };
    static RESET_LIT: Cell<bool> = const { Cell::new(false) };
    static DEFAULTS_ARMED: Cell<bool> = const { Cell::new(false) };
}

fn queue_slider(m: &mut Menu, v: &VarEntry, val: f64, final_commit: bool) {
    if final_commit {
        m.gsettings.queued_sliders.remove(&v.id);
        write_var_num(v.group_hash, v.var_hash, v.kind, val, true);
        m.gsettings.sent_sliders.insert(v.id.clone(), m.time);
        m.gsettings.dirty_scan = true;
    } else {
        m.gsettings.queued_sliders.insert(
            v.id.clone(),
            SliderQueue { group_hash: v.group_hash, var_hash: v.var_hash, kind: v.kind, val },
        );
    }
}

fn flush_slider(m: &mut Menu, id: &str, commit_save: bool) {
    if let Some(q) = m.gsettings.queued_sliders.remove(id) {
        write_var_num(q.group_hash, q.var_hash, q.kind, q.val, commit_save);
        m.gsettings.sent_sliders.insert(id.to_string(), m.time);
        m.gsettings.dirty_scan = true;
    }
}

fn flush_due_sliders(m: &mut Menu, now: f64) {
    let due: Vec<String> = m
        .gsettings
        .queued_sliders
        .keys()
        .filter(|id| now - m.gsettings.sent_sliders.get(*id).copied().unwrap_or(-1.0) >= 0.1)
        .cloned()
        .collect();
    for id in due {
        flush_slider(m, &id, false);
    }
}

fn flush_all_sliders(m: &mut Menu) {
    let ids: Vec<String> = m.gsettings.queued_sliders.keys().cloned().collect();
    for id in ids {
        flush_slider(m, &id, true);
    }
}

// ---- Lifecycle: enter / leave / detach
fn enter(m: &mut Menu) {
    if m.gsettings.active {
        return;
    }
    m.gsettings.active = true;
    m.gsettings.prev_btns = current_btn_mask();
    m.gsettings.confirm_defaults_until = 0.0;
    m.gsettings.confirm_checkpoint_until = 0.0;
    pause_time(true);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(true);
    {
        let mut s = shared_lock();
        s.active = true;
        s.pending_tab = None;
        s.pending_refresh = false;
        s.pending_action = None;
    }
    cvr_host::log!("[VRGameSettings] entered native VR Game Settings menu\n");
}

pub(super) fn leave(m: &mut Menu) {
    let was_active = m.gsettings.active || shared_lock().active;
    if !was_active {
        return;
    }
    flush_all_sliders(m);
    let us = user_settings();
    if !us.is_null() {
        let (wants_save, wants_restart, wants_checkpoint) = {
            let s = shared_lock();
            (
                m.gsettings.pending_save_after_confirm
                    || m.gsettings.pending_save_ticks > 0
                    || s.pending_save_after_confirm
                    || s.pending_save_ticks > 0,
                s.pending_save_after_restart,
                s.pending_checkpoint_stage > 0,
            )
        };
        if b(&us, "NeedsConfirmation", &[]) && !wants_save {
            rt::call(&us, "RejectChanges", &[]);
        }
        if b(&us, "NeedsRestartToApply", &[]) && !wants_restart {
            rt::call(&us, "RejectRestartToApply", &[]);
        }
        if b(&us, "NeedsLoadLastCheckpoint", &[]) && !wants_checkpoint {
            rt::call(&us, "RejectLoadLastCheckpointChanges", &[]);
        }
        if !wants_checkpoint && !wants_restart {
            let rh = req_handler();
            if !rh.is_null() && (wants_save || b(&us, "WasModifiedSinceLastSave", &[])) {
                rt::call(&rh, "RequestSaveUserSettings", &[]);
            }
        }
    }
    if let Some(old) = m.gsettings.view.take() {
        drop_view(m, &old);
    }
    m.views.retain(|(k0, _)| k0 != "gset");
    clear_buttons(m, "gset");
    cvr_rig::vrik::vr_menu::set_map_stick_capture(false);
    pause_time(false);
    {
        let mut s = shared_lock();
        let keep_restart = s.pending_save_after_restart;
        let keep_ckpt_stage = s.pending_checkpoint_stage;
        let keep_ckpt_ticks = s.pending_checkpoint_ticks;
        let keep_save_ticks = if keep_restart || keep_ckpt_stage > 0 { s.pending_save_ticks } else { 0 };
        *s = SharedGSettings {
            pending_save_after_restart: keep_restart,
            pending_checkpoint_stage: keep_ckpt_stage,
            pending_checkpoint_ticks: keep_ckpt_ticks,
            pending_save_ticks: keep_save_ticks,
            ..SharedGSettings::default()
        };
        refresh_pending_async_flag(&s);
    }
    m.gsettings = GSettingsState::default();
    cvr_host::log!("[VRGameSettings] left native VR Game Settings menu cleanly\n");
}

pub(super) fn detach() {
    let mut s = shared_lock();
    *s = SharedGSettings::default();
    refresh_pending_async_flag(&s);
}

/// Complete deferred settings commits/saves/checkpoint reloads even if the VR menu closes while waiting for
/// `inGameConfigUserSettings::Update()` to drain pending changes. Zero-cost atomic check when idle.
pub(super) fn tick_pending(m: &mut Menu) {
    if !HAS_PENDING_ASYNC.load(Ordering::Acquire) {
        return;
    }
    let f = read_pending_flags();
    let mut do_save_now = false;
    let mut do_load_checkpoint = false;
    let mut dirty = false;
    {
        let mut s = shared_lock();
        if s.pending_save_after_confirm && !f.needs_confirm {
            s.pending_save_after_confirm = false;
            s.pending_save_ticks = s.pending_save_ticks.max(2);
            dirty = true;
        }
        if s.pending_save_after_restart && !f.needs_restart {
            s.pending_save_after_restart = false;
            s.pending_save_ticks = s.pending_save_ticks.max(2);
            dirty = true;
        }
        if s.pending_checkpoint_stage == 1 {
            if !f.needs_checkpoint {
                // `inGameConfigUserSettings::ProcessLoadLastCheckpointChanges` committed the pending var(s)
                // (e.g. Difficulty); persist UserSettings.json and wait 3 frames before reloading checkpoint.
                do_save_now = true;
                s.pending_checkpoint_stage = 2;
                s.pending_checkpoint_ticks = 3;
                dirty = true;
            } else if s.pending_checkpoint_ticks > 1 {
                s.pending_checkpoint_ticks -= 1;
            } else {
                cvr_host::log!("[VRGameSettings] WARNING: LoadLastCheckpoint commit timed out; proceeding with save & reload\n");
                do_save_now = true;
                s.pending_checkpoint_stage = 2;
                s.pending_checkpoint_ticks = 2;
            }
        } else if s.pending_checkpoint_stage == 2 {
            if s.pending_checkpoint_ticks > 1 {
                s.pending_checkpoint_ticks -= 1;
            } else {
                s.pending_checkpoint_stage = 0;
                s.pending_checkpoint_ticks = 0;
                do_load_checkpoint = true;
            }
        }
        if s.pending_save_ticks > 0 {
            s.pending_save_ticks -= 1;
            if s.pending_save_ticks == 0 && !f.needs_confirm && !f.needs_checkpoint && !f.needs_restart {
                do_save_now = true;
                dirty = true;
            }
        }
        refresh_pending_async_flag(&s);
    }
    if do_save_now {
        let rh = req_handler();
        if !rh.is_null() {
            rt::call(&rh, "RequestSaveUserSettings", &[]);
            cvr_host::log!("[VRGameSettings] RequestSaveUserSettings flushed (modified={}, restart={}, ckpt={})\n", f.modified, f.needs_restart, f.needs_checkpoint);
        }
    }
    if dirty && m.gsettings.active {
        m.gsettings.dirty_scan = true;
    }
    if do_load_checkpoint {
        if m.open {
            super::menu_main::close(m);
        }
        let rh = req_handler();
        if !rh.is_null() {
            cvr_host::log!("[VRGameSettings] Dispatching LoadLastCheckpoint(true) after committed settings save\n");
            rt::call(&rh, "LoadLastCheckpoint", &[A::B(true)]);
        }
    }
}

// ---- Row widget builders (matching menu_setview.rs VR holo style)
struct RowStyleCtx {
    hh: At,
    x: f64,
    w: f64,
    h: f64,
    dim: bool,
    held: Rc<Cell<bool>>,
    lit: Rc<dyn Fn(bool)>,
}

fn join_row(ctx: &RowStyleCtx, b: &BtnRef, hover_key: &str) {
    let lit = ctx.lit.clone();
    *b.also.borrow_mut() = Some(Rc::new(move |h| lit(h)));
    *b.tip.borrow_mut() = Some(hover_key.to_string());
}

fn row_backing(m: &mut Menu, c: &Handle, ctx: &mut RowStyleCtx, hover_key: &str) {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    let col = if ctx.dim { k::GREY } else { k::NAVY };
    let (rest, rest_edge) = (if ctx.dim { 0.03 } else { 0.20 }, 0.16);
    let bg = k::round_fill(c, x, 0.0, w, h, col, rest, Some(4.0));
    let edge = k::cut_frame(&mut m.pool, c, x, 0.0, w, h, k::CYAN, rest_edge, Some(9.0), Some(1.0));
    let lit: Rc<dyn Fn(bool)> = Rc::new(move |hover| {
        ink::tint(&bg, if hover { k::YELLOW } else { col });
        ink::opacity(&bg, if hover { 0.16 } else { rest });
        k::tint(&edge, if hover { k::YELLOW } else { k::CYAN }, Some(if hover { 0.85 } else { rest_edge }));
    });
    ctx.lit = lit.clone();
    let b = button(m, "gset", &ctx.hh, x, 0.0, w, h, None, Some(Rc::new(move |h, _| lit(h))));
    b.passive.set(true);
    *b.tip.borrow_mut() = Some(hover_key.to_string());
}

fn row_label_text(v: &VarEntry) -> String {
    if v.modified_sym.is_empty() {
        v.label.clone()
    } else {
        format!("{} {}", v.modified_sym, v.label)
    }
}

fn draw_row_label(c: &Handle, ctx: &RowStyleCtx, v: &VarEntry, x: f64, w: f64) -> Handle {
    let max_chars = 8f64.max((w / (FS_LABEL * 0.48)).floor()) as usize;
    let col = if ctx.dim {
        k::GREY
    } else if !v.modified_sym.is_empty() {
        k::YELLOW
    } else {
        k::TEXT
    };
    k::text(c, x, 0.0, w, ctx.h, &k::clip(&row_label_text(v), max_chars), FS_LABEL, col, "left", false)
}

fn build_subgroup_row(m: &mut Menu, c: &Handle, it: &RowCtx, sub_id: &str, label: &str) {
    let (x, w) = (0.0, it.cw);
    let open = !m.gsettings.collapsed.contains(sub_id);
    let rest = if open { 0.24 } else { 0.12 };
    let bg = k::round_fill(c, x, 10.0, w, 62.0, k::CYAN, rest, Some(R_CELL));
    let edge = k::rect(c, x + 16.0, 70.0, w - 32.0, 2.0, k::CYAN, if open { 0.55 } else { 0.25 });
    k::text(c, x + 28.0, 10.0, w - 120.0, 62.0, &k::upper(label), 36.0, k::WHITE, "left", false);
    let chev = chevron(c, x + w - 44.0, 41.0, 12.0, 5.5, if open { "down" } else { "right" }, k::CYAN, 1.0);
    let sid = sub_id.to_string();
    let hh = At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) };
    button(
        m,
        "gset",
        &hh,
        x,
        10.0,
        w,
        62.0,
        Some(Rc::new(move |m: &mut Menu, _| {
            if !m.gsettings.collapsed.remove(&sid) {
                m.gsettings.collapsed.insert(sid.clone());
            }
            m.gsettings.dirty_scan = true;
        })),
        Some(Rc::new(move |hover, _| {
            ink::tint(&bg, if hover { k::YELLOW } else { k::CYAN });
            ink::opacity(&bg, if hover { 0.34 } else { rest });
            ink::tint(&edge, if hover { k::YELLOW } else { k::CYAN });
            k::tint(&chev, if hover { k::WHITE } else { k::CYAN }, None);
        })),
    );
}

fn build_bool_row(m: &mut Menu, c: &Handle, v: &VarEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    const TW: f64 = 190.0;
    let tx = x + w - TW - 16.0;
    let lbl = draw_row_label(c, ctx, v, x + 26.0, tx - x - 44.0);
    let max_lbl = 8f64.max(((tx - x - 44.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let tbg = k::round_fill(c, tx, 12.0, TW, h - 24.0, k::CYAN, 0.10, Some((h - 24.0) / 2.0));
    let tedge = k::round_edge(c, tx, 12.0, TW, h - 24.0, k::CYAN, 0.60, Some((h - 24.0) / 2.0));
    let ttxt = k::text(c, tx, 12.0, TW, h - 24.0, "", FS_VALUE, k::CYAN, "center", false);
    let on_w = game_loc_key("UI-Settings-On", &m.tx("on"));
    let off_w = game_loc_key("UI-Settings-Off", &m.tx("off"));
    let st = Rc::new(Cell::new((v.bool_val, false)));
    let dim = ctx.dim;
    let s2 = st.clone();
    let paint: Rc<dyn Fn()> = Rc::new(move || {
        let (on, hover) = s2.get();
        let base = if dim { k::GREY } else if on { k::YELLOW } else { k::CYAN };
        let col = if hover { k::YELLOW } else { base };
        ink::tint(&tbg, col);
        ink::opacity(&tbg, if on { 0.38 } else if hover { 0.22 } else { 0.08 });
        k::tint(&tedge, col, Some(if on || hover { 1.0 } else { 0.55 }));
        ink::set_text(&ttxt, if on { &on_w } else { &off_w });
        ink::tint(&ttxt, if on || hover { k::WHITE } else { base });
    });
    paint();
    if !ctx.dim {
        let (s3, p3, gh, vh) = (st.clone(), paint.clone(), v.group_hash, v.var_hash);
        let (s4, p4, lit) = (st.clone(), paint.clone(), ctx.lit.clone());
        let b = button(
            m,
            "gset",
            &ctx.hh,
            x,
            0.0,
            w,
            h,
            Some(Rc::new(move |m: &mut Menu, _| {
                let (on, hv) = s3.get();
                let next = !on;
                s3.set((next, hv));
                p3();
                if write_var_bool(gh, vh, next) {
                    m.gsettings.dirty_scan = true;
                }
            })),
            Some(Rc::new(move |hv, _| {
                s4.set((s4.get().0, hv));
                p4();
                lit(hv);
            })),
        );
        *b.tip.borrow_mut() = Some(v.id.clone());
    }
    Some(Rc::new(move |nv: &VarEntry| {
        st.set((nv.bool_val, st.get().1));
        paint();
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
    }))
}

fn build_range_row(m: &mut Menu, c: &Handle, v: &VarEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let (lw, vw, sb) = ((w * 0.42).floor(), 150.0, 74.0);
    let lbl = draw_row_label(c, ctx, v, x + 26.0, lw - 34.0);
    let max_lbl = 8f64.max(((lw - 34.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let val_txt = k::text(c, x + lw, 0.0, vw, h, &v.value_text, FS_VALUE, if ctx.dim { k::GREY } else { k::YELLOW }, "right", false);
    let mx = x + lw + vw + 22.0;
    let px = x + w - sb - 12.0;
    let sx = mx + sb + 40.0;
    let sw = (px - 40.0 - sx).max(160.0);
    let (lo, hi) = (v.num_min.min(v.num_max), v.num_min.max(v.num_max));
    let step = v.num_step.max(if v.kind == VarKind::Int { 1.0 } else { 0.005 });
    let cur = Rc::new(Cell::new(v.num_val));
    let sl: Rc<RefCell<Option<BtnRef>>> = Rc::new(RefCell::new(None));
    let item = Rc::new(RefCell::new(v.clone()));
    let (c2, sl2, val2, it2) = (cur.clone(), sl.clone(), val_txt.clone(), item.clone());
    let set: Rc<dyn Fn(&mut Menu, f64, bool) -> f64> = Rc::new(move |m, raw, last| {
        let vi = it2.borrow().clone();
        let is_int = vi.kind == VarKind::Int;
        let snapped = snap_value(raw, lo, hi, step, is_int);
        c2.set(snapped);
        let formatted = if is_int { format!("{}", snapped as i64) } else { format_float_value(snapped, step) };
        ink::set_text(&val2, &formatted);
        let show = sl2.borrow().as_ref().and_then(|s| s.show.borrow().clone());
        if let Some(show) = show {
            show(snapped);
        }
        queue_slider(m, &vi, snapped, last);
        snapped
    });
    if ctx.dim {
        let t = if hi > lo { ((cur.get() - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
        k::rect(c, sx, h / 2.0 - 5.0, sw, 10.0, k::GREY, 0.25);
        k::rect(c, sx, h / 2.0 - 5.0, sw * t, 10.0, k::GREY, 0.6);
    } else {
        let (s1, c1) = (set.clone(), cur.clone());
        let b = step_button(m, c, "gset", &ctx.hh, mx, 10.0, sb, h - 20.0, Err(false), true, Rc::new(move |m: &mut Menu, _| {
            s1(m, c1.get() - step, true);
        }));
        join_row(ctx, &b, &v.id);
        let (s1, c1) = (set.clone(), cur.clone());
        let b = step_button(m, c, "gset", &ctx.hh, px, 10.0, sb, h - 20.0, Err(true), true, Rc::new(move |m: &mut Menu, _| {
            s1(m, c1.get() + step, true);
        }));
        join_row(ctx, &b, &v.id);
        let s1 = set.clone();
        let (held, vid) = (ctx.held.clone(), v.id.clone());
        let b = slider(
            m,
            c,
            "gset",
            &ctx.hh,
            sx,
            0.0,
            sw,
            h,
            lo,
            hi,
            Some(cur.get()),
            Rc::new(move |m: &mut Menu, val| Some(s1(m, val, false))),
            Some(step),
            Some(Rc::new(move |m: &mut Menu, phase: &str| {
                held.set(phase == "begin");
                if phase == "end" {
                    flush_slider(m, &vid, true);
                }
            })),
        );
        join_row(ctx, &b, &v.id);
        *sl.borrow_mut() = Some(b);
    }
    let held = ctx.held.clone();
    let dim = ctx.dim;
    Some(Rc::new(move |nv: &VarEntry| {
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
        if held.get() {
            return;
        }
        *item.borrow_mut() = nv.clone();
        cur.set(nv.num_val);
        ink::set_text(&val_txt, &nv.value_text);
        let show = sl.borrow().as_ref().and_then(|s| s.show.borrow().clone());
        if let Some(show) = show {
            show(nv.num_val);
        }
    }))
}

fn build_list_row(m: &mut Menu, c: &Handle, v: &VarEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let (sb, ow) = (74.0, 560f64.min((w * 0.38).floor()));
    let rx = x + w - sb - 12.0;
    let ox = rx - 10.0 - ow;
    let lx = ox - 10.0 - sb;
    let lbl = draw_row_label(c, ctx, v, x + 26.0, lx - x - 44.0);
    let max_lbl = 8f64.max(((lx - x - 44.0) / (FS_LABEL * 0.48)).floor()) as usize;
    let col = if ctx.dim { k::GREY } else { k::CYAN };
    let obg = k::round_fill(c, ox, 10.0, ow, h - 20.0, col, 0.10, Some(R_CELL));
    let oedge = k::round_edge(c, ox, 10.0, ow, h - 20.0, col, 0.50, Some(R_CELL));
    let otxt = k::text(c, ox + 10.0, 10.0, ow - 20.0, h - 28.0, "", FS_VALUE, if ctx.dim { k::GREY } else { k::YELLOW }, "center", false);
    // Subtle option dots along the bottom of the selector pill (matching native SettingsSelectorControllerList)
    let mut dots = Vec::new();
    let n_opts = v.list_labels.len();
    if n_opts > 1 && n_opts <= 12 {
        let gap = 6.0;
        let dw = ((ow - 48.0 - (n_opts - 1) as f64 * gap) / n_opts as f64).clamp(10.0, 44.0);
        let total = dw * n_opts as f64 + gap * (n_opts - 1) as f64;
        let dx0 = ox + (ow - total) * 0.5;
        for i in 0..n_opts {
            dots.push(k::rect(c, dx0 + i as f64 * (dw + gap), h - 18.0, dw, 4.0, col, 0.25));
        }
    }
    let state = Rc::new(RefCell::new((v.list_labels.clone(), v.list_idx)));
    let (s2, t2, dots2, dim) = (state.clone(), otxt.clone(), dots, ctx.dim);
    let max_opt = 6f64.max(((ow - 24.0) / (FS_VALUE * 0.48)).floor()) as usize;
    let show: Rc<dyn Fn()> = Rc::new(move || {
        let s = s2.borrow();
        let text = s.0.get(s.1).map_or("?", String::as_str);
        ink::set_text(&t2, &k::clip(text, max_opt));
        for (i, d_h) in dots2.iter().enumerate() {
            let active = i == s.1;
            ink::tint(d_h, if dim { k::GREY } else if active { k::YELLOW } else { k::CYAN });
            ink::opacity(d_h, if active { 0.95 } else { 0.25 });
        }
    });
    show();
    let (s3, sh3, gh, vh) = (state.clone(), show.clone(), v.group_hash, v.var_hash);
    let pick: Rc<dyn Fn(&mut Menu, i64)> = Rc::new(move |m, delta| {
        let target = {
            let s = s3.borrow();
            let n = s.0.len() as i64;
            if n == 0 {
                return;
            }
            ((s.1 as i64 + delta).rem_euclid(n)) as usize
        };
        if let Ok(applied) = write_var_list(Some(m), gh, vh, target) {
            s3.borrow_mut().1 = applied;
            sh3();
            m.gsettings.dirty_scan = true;
        }
    });
    if !ctx.dim {
        let p1 = pick.clone();
        let b = step_button(m, c, "gset", &ctx.hh, lx, 10.0, sb, h - 20.0, Ok("left"), true, Rc::new(move |m: &mut Menu, _| p1(m, -1)));
        join_row(ctx, &b, &v.id);
        let p2 = pick.clone();
        let b = button(
            m,
            "gset",
            &ctx.hh,
            ox,
            10.0,
            ow,
            h - 20.0,
            Some(Rc::new(move |m: &mut Menu, _| p2(m, 1))),
            Some(Rc::new(move |hv, _| {
                ink::tint(&obg, if hv { k::YELLOW } else { k::CYAN });
                ink::opacity(&obg, if hv { 0.28 } else { 0.10 });
                k::tint(&oedge, if hv { k::YELLOW } else { k::CYAN }, Some(if hv { 1.0 } else { 0.50 }));
                ink::tint(&otxt, if hv { k::WHITE } else { k::YELLOW });
            })),
        );
        join_row(ctx, &b, &v.id);
        let p3 = pick.clone();
        let b = step_button(m, c, "gset", &ctx.hh, rx, 10.0, sb, h - 20.0, Ok("right"), true, Rc::new(move |m: &mut Menu, _| p3(m, 1)));
        join_row(ctx, &b, &v.id);
    }
    Some(Rc::new(move |nv: &VarEntry| {
        *state.borrow_mut() = (nv.list_labels.clone(), nv.list_idx);
        show();
        ink::set_text(&lbl, &k::clip(&row_label_text(nv), max_lbl));
        ink::tint(&lbl, if dim { k::GREY } else if !nv.modified_sym.is_empty() { k::YELLOW } else { k::TEXT });
    }))
}

fn build_keybinding_row(m: &mut Menu, c: &Handle, v: &VarEntry, ctx: &mut RowStyleCtx) -> Option<RowRefresh> {
    let (x, w, h) = (ctx.x, ctx.w, ctx.h);
    row_backing(m, c, ctx, &v.id);
    let kw = 360.0;
    let kx = x + w - kw - 18.0;
    draw_row_label(c, ctx, v, x + 26.0, kx - x - 44.0);
    k::round_fill(c, kx, 10.0, kw, h - 20.0, k::ICE, 0.08, Some(10.0));
    k::round_edge(c, kx, 10.0, kw, h - 20.0, k::CYAN, 0.35, Some(10.0));
    let ktxt = k::text(c, kx + 10.0, 10.0, kw - 20.0, h - 20.0, &k::clip(&v.value_text, 22), 30.0, k::YELLOW, "center", false);
    Some(Rc::new(move |nv: &VarEntry| {
        ink::set_text(&ktxt, &k::clip(&nv.value_text, 22));
    }))
}

fn build_row_widget(m: &mut Menu, c: &Handle, it: &RowCtx, slot: &SlotRef) {
    let (row, held) = {
        let s = slot.borrow();
        (s.row.clone(), s.held.clone())
    };
    match row {
        ListRow::Subgroup { id, label, .. } => build_subgroup_row(m, c, it, &id, &label),
        ListRow::Var(v) => {
            let indent_x = if v.sub_option { INDENT } else { 0.0 };
            let mut ctx = RowStyleCtx {
                hh: At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                x: indent_x,
                w: it.cw - indent_x,
                h: it.h - GAP,
                dim: v.disabled,
                held,
                lit: Rc::new(|_| {}),
            };
            let refresh = match v.kind {
                VarKind::Bool => build_bool_row(m, c, &v, &mut ctx),
                VarKind::Int | VarKind::Float => build_range_row(m, c, &v, &mut ctx),
                VarKind::IntList | VarKind::FloatList | VarKind::StringList | VarKind::NameList => build_list_row(m, c, &v, &mut ctx),
                VarKind::KeyBinding => build_keybinding_row(m, c, &v, &mut ctx),
            };
            slot.borrow_mut().refresh = refresh;
        }
    }
}

fn row_height(r: &ListRow) -> f64 {
    match r {
        ListRow::Subgroup { .. } => RH_HEAD,
        ListRow::Var(v) if v.kind == VarKind::KeyBinding => RH_KB,
        ListRow::Var(_) => RH,
    }
}

// ---- List rebuild, in-place refresh, and tab switching
fn repaint_btns(m: &Menu, list: &[BtnRef]) {
    for b in list {
        let hov = m.hovered.iter().any(|h| Rc::ptr_eq(h, b));
        b.repaint(hov);
    }
}

fn list_busy(m: &Menu) -> bool {
    let Some(v) = m.gsettings.view.as_ref() else { return false };
    m.hands.iter().any(|p| {
        p.pend.as_ref().is_some_and(|g| Rc::ptr_eq(&g.view, v))
            || p.scroll.as_ref().is_some_and(|s| Rc::ptr_eq(&s.0, v))
            || p.drag.as_ref().and_then(|b| b.view.as_ref()).is_some_and(|bv| Rc::ptr_eq(bv, v))
    })
}

fn populate_hover_map(m: &mut Menu, cat: &CategoryData, rows: &[ListRow]) {
    m.gsettings.hover_map.clear();
    for r in rows {
        if let ListRow::Var(v) = r {
            let desc = if v.kind == VarKind::KeyBinding && v.description.is_empty() {
                loc::tr("Привязка клавиши (только просмотр в VR)", "Key binding (read-only in VR)")
            } else {
                v.description.clone()
            };
            m.gsettings.hover_map.insert(
                v.id.clone(),
                HoverInfo {
                    category: cat.label.clone(),
                    subgroup: v.subgroup_label.clone(),
                    label: v.label.clone(),
                    value: v.value_text.clone(),
                    default_val: v.default_text.clone(),
                    description: desc,
                    warning: v.warning.clone(),
                    policy: v.policy,
                    disabled: v.disabled,
                    modified_sym: v.modified_sym,
                },
            );
        }
    }
}

fn rebuild_list(m: &mut Menu, rows: Vec<ListRow>, sig: String) {
    if m.gsettings.host.is_null() {
        return;
    }
    let offset = match (&m.gsettings.view, m.gsettings.view_tab == Some(m.gsettings.tab_idx)) {
        (Some(old), true) => old.borrow().offset,
        _ => m.gsettings.offsets.get(&m.gsettings.tab_idx).copied().unwrap_or(0.0),
    };
    if let Some(old) = m.gsettings.view.take() {
        drop_view(m, &old);
    }
    clear_buttons(m, "gset");
    let host = m.gsettings.host.clone();
    ink::remove_all(&host);

    let mut v = View::new(&host, LX, BODY_Y, WX + LX, WY + BODY_Y, LW, VIEW_H, Style { track: k::CYAN, thumb: k::CYAN, held: k::YELLOW });
    let mut slots = Vec::with_capacity(rows.len());
    let mut builds: Vec<RowBuild> = Vec::with_capacity(rows.len());
    let empty = rows.is_empty();
    let row_count = rows.len();
    for row in rows {
        v.add(row_height(&row));
        let slot: SlotRef = Rc::new(RefCell::new(VarSlot { row, held: Rc::new(Cell::new(false)), refresh: None }));
        let s2 = slot.clone();
        builds.push(Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| build_row_widget(m, c, &it, &s2)));
        slots.push(slot);
    }
    if empty {
        let e = m.tx("empty");
        k::text(&host, LX + 34.0, BODY_Y + 20.0, LW - 68.0, 90.0, &e, 38.0, k::GREY, "left", false);
    }
    v.scroll_to(offset);
    let vr: ViewRef = Rc::new(RefCell::new(v));
    m.gsettings.slots = slots;
    m.gsettings.sig = Some(sig);
    m.gsettings.view = Some(vr.clone());
    *m.gsettings.current_view.borrow_mut() = Some(vr.clone());
    m.gsettings.view_tab = Some(m.gsettings.tab_idx);
    let arrows = m.gsettings.arrows.clone();
    m.views.retain(|(k0, _)| k0 != "gset");
    m.views.push(("gset".into(), MView { v: vr, builds, section: m.section.clone(), arrows: arrows.clone(), first: true, last_offset: f64::NAN }));
    update_view(m, "gset", 0.0, 0);
    repaint_btns(m, &arrows);
    shared_lock().row_count = row_count;
}

/// Sync the active tab from live `UserSettings` (refreshes values in-place if structure matches, else rebuilds list).
fn sync_active_tab(m: &mut Menu, force: bool, anyway: bool) -> bool {
    let Some(cat_hash) = m.gsettings.cats.get(m.gsettings.tab_idx).map(|c| c.group_hash) else {
        return true;
    };
    let Some(cat) = scan_single_category(cat_hash) else {
        return true;
    };
    if let Some(slot_cat) = m.gsettings.cats.get_mut(m.gsettings.tab_idx) {
        *slot_cat = cat.clone();
    }
    {
        let mut s = shared_lock();
        s.cur_tab = m.gsettings.tab_idx;
        s.cur_tab_path = cat.path.clone();
        s.tab_count = m.gsettings.cats.len();
    }

    let rows = flatten_category(&cat, &m.gsettings.collapsed);
    populate_hover_map(m, &cat, &rows);
    let sig = rows_signature(&rows, &m.gsettings.collapsed);

    if force || m.gsettings.view.is_none() || m.gsettings.sig.as_deref() != Some(sig.as_str()) {
        if list_busy(m) && !anyway {
            return false;
        }
        rebuild_list(m, rows, sig);
        refresh_status_ui(m);
        refresh_desc_panel(m, true);
        return true;
    }

    // Same structural rows -> refresh values/modified flags in-place without dropping widgets or scroll!
    let now = m.time;
    for (i, row) in rows.into_iter().enumerate() {
        let ListRow::Var(nv) = row else { continue };
        let Some(slot) = m.gsettings.slots.get(i).cloned() else { continue };
        let (changed, held) = {
            let s = slot.borrow();
            match &s.row {
                ListRow::Var(old) => (var_value_changed(old, &nv), s.held.get()),
                _ => (false, false),
            }
        };
        if !changed {
            continue;
        }
        let quiet = held || m.gsettings.queued_sliders.contains_key(&nv.id) || m.gsettings.sent_sliders.get(&nv.id).is_some_and(|t| now - t < 0.25);
        if !quiet {
            let refresh = {
                let mut s = slot.borrow_mut();
                s.row = ListRow::Var(nv.clone());
                s.refresh.clone()
            };
            if let Some(rf) = refresh {
                rf(&nv);
            }
        }
    }
    refresh_status_ui(m);
    refresh_desc_panel(m, false);
    true
}

fn switch_tab(m: &mut Menu, target: usize) {
    let count = m.gsettings.cats.len();
    if count == 0 {
        return;
    }
    let idx = target % count;
    if idx == m.gsettings.tab_idx && m.gsettings.view.is_some() {
        return;
    }
    flush_all_sliders(m);
    if let Some(v) = &m.gsettings.view {
        let off = v.borrow().offset;
        m.gsettings.offsets.insert(m.gsettings.tab_idx, off);
    }
    m.gsettings.tab_idx = idx;
    m.gsettings.sig = None;
    m.gsettings.hovered_key = None;
    m.gsettings.last_hover_info = None;
    m.gsettings.confirm_defaults_until = 0.0;
    ACTIVE_TAB.with(|t| t.set(idx));
    let tabs = m.gsettings.tabs.clone();
    repaint_btns(m, &tabs);
    sync_active_tab(m, true, true);
}

fn step_tab(m: &mut Menu, delta: i32) {
    let count = m.gsettings.cats.len() as i32;
    if count <= 0 {
        return;
    }
    let next = (m.gsettings.tab_idx as i32 + delta).rem_euclid(count) as usize;
    switch_tab(m, next);
}

// ---- Description panel & pending status banner updates
fn refresh_status_ui(m: &mut Menu) {
    let flags = read_pending_flags();
    let defaults_armed = m.gsettings.confirm_defaults_until > m.time;
    let ckpt_armed = m.gsettings.confirm_checkpoint_until > m.time;
    let has_pending = flags.needs_confirm || flags.needs_restart || flags.needs_checkpoint;
    m.gsettings.last_flags = flags;

    APPLY_LIT.with(|c| c.set(has_pending || ckpt_armed));
    RESET_LIT.with(|c| c.set(has_pending));
    DEFAULTS_ARMED.with(|c| c.set(defaults_armed));

    let mut to_repaint = Vec::new();
    for opt in [&m.gsettings.apply_btn, &m.gsettings.reset_btn, &m.gsettings.defaults_btn] {
        if let Some(b) = opt.as_ref() {
            to_repaint.push(b.clone());
        }
    }
    repaint_btns(m, &to_repaint);

    if !m.gsettings.status_pill_txt.is_null() {
        let (msg, col, show) = if ckpt_armed {
            (loc::tr("! ПОДТВЕРДИТЕ ПЕРЕЗАГРУЗКУ ТОЧКИ", "! CONFIRM CHECKPOINT RELOAD"), k::RED, true)
        } else if flags.needs_confirm {
            (game_loc_key("LocKey#76947", &loc::tr("* Требуется подтверждение", "* Confirmation Required")), k::YELLOW, true)
        } else if flags.needs_restart {
            (game_loc_key("LocKey#76948", &loc::tr("! Требуется перезапуск", "! Restart Required")), k::RED, true)
        } else if flags.needs_checkpoint {
            (loc::tr("! Требуется загрузка контрольной точки", "! Reload Checkpoint Required"), k::RED, true)
        } else {
            (String::new(), k::CYAN, false)
        };
        ink::visible(&m.gsettings.status_pill_bg, show);
        for e in &m.gsettings.status_pill_edge {
            ink::visible(e, show);
        }
        ink::visible(&m.gsettings.status_pill_txt, show);
        if show {
            ink::tint(&m.gsettings.status_pill_bg, col);
            k::tint(&m.gsettings.status_pill_edge, col, Some(0.90));
            ink::tint(&m.gsettings.status_pill_txt, col);
            ink::set_text(&m.gsettings.status_pill_txt, &k::clip(&msg, 44));
        }
    }

    if !m.gsettings.desc_summary.is_null() {
        let mut lines = Vec::new();
        if flags.needs_confirm {
            lines.push(format!("* {}", game_loc_key("LocKey#76947", &loc::tr("Есть неподтверждённые изменения", "Unconfirmed changes pending"))));
        }
        if flags.needs_restart {
            lines.push(format!("! {}", game_loc_key("LocKey#76948", &loc::tr("Требуется перезапуск игры", "Game restart required"))));
        }
        if flags.needs_checkpoint {
            lines.push(format!("! {}", loc::tr("Требуется загрузка контрольной точки", "Checkpoint reload required")));
        }
        if lines.is_empty() {
            lines.push(loc::tr("Все изменения сохраняются автоматически", "Immediate changes save automatically"));
        }
        ink::set_text(&m.gsettings.desc_summary, &lines.join("\n"));
        ink::tint(&m.gsettings.desc_summary, if has_pending { k::YELLOW } else { k::GREY });
    }
}

fn refresh_desc_panel(m: &mut Menu, force: bool) {
    if m.gsettings.desc_body.is_null() {
        return;
    }
    let info = m.gsettings.hovered_key.as_ref().and_then(|k0| m.gsettings.hover_map.get(k0)).cloned();
    if !force && info == m.gsettings.last_hover_info {
        return;
    }
    m.gsettings.last_hover_info = info.clone();

    let wrap_chars = ((DW - 64.0) / (FS_DESC * 0.62)).floor().max(16.0) as usize;
    match info {
        Some(h) => {
            let crumb = if h.subgroup.is_empty() {
                k::upper(&h.category)
            } else {
                format!("{}  /  {}", k::upper(&h.category), k::upper(&h.subgroup))
            };
            ink::set_text(&m.gsettings.desc_cat, &k::clip(&crumb, 34));
            let title_lines = sd::wrap(&h.label, ((DW - 64.0) / (36.0 * 0.62)).floor().max(12.0) as usize);
            ink::set_text(&m.gsettings.desc_title, &title_lines.into_iter().take(2).collect::<Vec<_>>().join("\n"));
            ink::tint(&m.gsettings.desc_title, if h.disabled { k::GREY } else { k::WHITE });

            let mut val_line = h.value.clone();
            if !h.default_val.is_empty() && h.default_val != h.value {
                val_line.push_str(&format!(" ({}: {})", loc::tr("умолч.", "def"), h.default_val));
            }
            if !h.modified_sym.is_empty() {
                val_line = format!("{} {}", h.modified_sym, val_line);
            }
            ink::set_text(&m.gsettings.desc_val, &k::clip(&val_line, 34));
            ink::tint(&m.gsettings.desc_val, if h.disabled { k::GREY } else { k::YELLOW });

            let body_src = if h.description.is_empty() {
                loc::tr("Дополнительное описание отсутствует.", "No additional description.")
            } else {
                h.description.clone()
            };
            let body_lines: Vec<String> = sd::wrap(&body_src, wrap_chars).into_iter().take(12).collect();
            ink::set_text(&m.gsettings.desc_body, &body_lines.join("\n"));
            ink::tint(&m.gsettings.desc_body, if h.description.is_empty() { k::GREY } else { SOFT });

            if !h.warning.is_empty() {
                let w_lines: Vec<String> = sd::wrap(&h.warning, wrap_chars).into_iter().take(4).collect();
                ink::set_text(&m.gsettings.desc_warn, &w_lines.join("\n"));
                ink::visible(&m.gsettings.desc_warn, true);
            } else {
                ink::set_text(&m.gsettings.desc_warn, "");
                ink::visible(&m.gsettings.desc_warn, false);
            }

            let (pol_txt, pol_col) = match h.policy {
                UpdatePolicy::ConfirmationRequired => (game_loc_key("LocKey#76947", &loc::tr("(Требуется подтверждение)", "(Confirmation Required)")), k::YELLOW),
                UpdatePolicy::RestartRequired => (game_loc_key("LocKey#76948", &loc::tr("(Требуется перезапуск игры)", "(Restart Required)")), k::RED),
                UpdatePolicy::LoadLastCheckpoint => (loc::tr("(Требуется загрузка контрольной точки)", "(Reload Last Checkpoint Required)"), k::RED),
                _ => (String::new(), k::CYAN),
            };
            if !pol_txt.is_empty() {
                let p_lines: Vec<String> = sd::wrap(&pol_txt, wrap_chars).into_iter().take(3).collect();
                ink::set_text(&m.gsettings.desc_policy, &p_lines.join("\n"));
                ink::tint(&m.gsettings.desc_policy, pol_col);
                ink::visible(&m.gsettings.desc_policy, true);
            } else {
                ink::set_text(&m.gsettings.desc_policy, "");
                ink::visible(&m.gsettings.desc_policy, false);
            }
        }
        None => {
            let cat_name = m.gsettings.cats.get(m.gsettings.tab_idx).map_or_else(String::new, |c| k::upper(&c.label));
            ink::set_text(&m.gsettings.desc_cat, &cat_name);
            let title = game_loc_key("UI-Labels-Settings", &loc::tr("НАСТРОЙКИ", "SETTINGS"));
            ink::set_text(&m.gsettings.desc_title, &title);
            ink::tint(&m.gsettings.desc_title, k::WHITE);
            ink::set_text(&m.gsettings.desc_val, "");
            let hint_lines = sd::wrap(&m.tx("hint"), wrap_chars);
            ink::set_text(&m.gsettings.desc_body, &hint_lines.join("\n"));
            ink::tint(&m.gsettings.desc_body, k::GREY);
            ink::set_text(&m.gsettings.desc_warn, "");
            ink::visible(&m.gsettings.desc_warn, false);
            ink::set_text(&m.gsettings.desc_policy, "");
            ink::visible(&m.gsettings.desc_policy, false);
        }
    }
}

/// Update hovered setting description panel (called from `menu_main::pointers`).
pub(super) fn hover(m: &mut Menu, hovered: &[BtnRef]) {
    if !m.gsettings.active || m.gsettings.desc_body.is_null() {
        return;
    }
    let mut key: Option<String> = None;
    for b in hovered {
        if let Some(t) = b.tip.borrow().as_ref().filter(|t| !t.is_empty()) {
            key = Some(t.clone());
            if !b.passive.get() {
                break;
            }
        }
    }
    if key == m.gsettings.hovered_key {
        return;
    }
    m.gsettings.hovered_key = key;
    refresh_desc_panel(m, false);
}

// ---- Action bar & UI chrome builders
fn top_text(parent: &Handle, x: f64, y: f64, w: f64, s: &str, size: f64, col: [f64; 3]) -> Handle {
    let t = k::text(parent, x, y, w, size * 1.4, s, size, col, "left", false);
    ink::v2(&t, "SetAnchorPoint", 0.0, 0.0);
    ink::move_to(&t, x, y);
    if let Some(v) = crate::script_call::enum_value("textVerticalAlignment", "Top") {
        ink::call(&t, "SetVerticalAlignment", &[crate::script_call::Value::U64(v as u64)]);
    }
    t
}

fn hud_icon(host: &Handle, part: &str, x: f64, y: f64, size: f64, col: [f64; 3]) -> Handle {
    k::image(host, x, y, size, size, ATLAS_HUD_HINTS, part, Some(col), 1.0)
}

#[allow(clippy::too_many_arguments)]
fn action_btn(
    m: &mut Menu,
    host: &Handle,
    hh: &At,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    icon_part: Option<&str>,
    text: &str,
    key: &str,
    accent: [f64; 3],
    dynamic_mode: u8, // 0=normal, 1=apply, 2=reset, 3=defaults
    f: Act,
) -> BtnRef {
    let bg = k::round_fill(host, x, y, w, h, accent, 0.14, Some(10.0));
    let edge = k::round_edge(host, x, y, w, h, accent, 0.72, Some(10.0));
    let icon_h = icon_part.map(|part| hud_icon(host, part, x + 14.0, y + (h - 36.0) * 0.5, 36.0, accent));
    let (tx, tw, align) = if icon_part.is_some() { (x + 56.0, w - 66.0, "left") } else { (x + 10.0, w - 20.0, "center") };
    let max_c = 6f64.max((tw / (24.0 * 0.50)).floor()) as usize;
    let base_label = k::clip(&k::upper(text), max_c);
    let confirm_label = k::clip(&loc::tr("ПОДТВЕРДИТЬ?", "CONFIRM?"), max_c);
    let lbl = k::text(host, tx, y, tw, h, &base_label, 25.0, k::WHITE, align, false);
    let b = button(
        m,
        "p1",
        hh,
        x,
        y,
        w,
        h,
        Some(f),
        Some(Rc::new(move |hov, _| {
            let (col, bg_op, edge_op, txt_col, txt_str) = match dynamic_mode {
                1 => {
                    let lit = APPLY_LIT.with(Cell::get);
                    let c = if hov || lit { k::YELLOW } else { k::CYAN };
                    (c, if hov { 0.38 } else if lit { 0.28 } else { 0.10 }, if hov || lit { 1.0 } else { 0.50 }, if hov || lit { k::WHITE } else { k::TEXT }, base_label.as_str())
                }
                2 => {
                    let lit = RESET_LIT.with(Cell::get);
                    let c = if hov { k::YELLOW } else if lit { k::CYAN } else { k::GREY };
                    (c, if hov { 0.30 } else if lit { 0.16 } else { 0.05 }, if hov { 1.0 } else if lit { 0.80 } else { 0.30 }, if hov || lit { k::WHITE } else { k::GREY }, base_label.as_str())
                }
                3 => {
                    let armed = DEFAULTS_ARMED.with(Cell::get);
                    let c = if hov || armed { k::YELLOW } else { accent };
                    let s = if armed { confirm_label.as_str() } else { base_label.as_str() };
                    (c, if hov { 0.36 } else if armed { 0.28 } else { 0.14 }, if hov || armed { 1.0 } else { 0.72 }, if hov || armed { k::WHITE } else { k::TEXT }, s)
                }
                _ => {
                    let c = if hov { k::YELLOW } else { accent };
                    (c, if hov { 0.34 } else { 0.14 }, if hov { 1.0 } else { 0.72 }, if hov { k::YELLOW } else { k::WHITE }, base_label.as_str())
                }
            };
            ink::tint(&bg, col);
            ink::opacity(&bg, bg_op);
            k::tint(&edge, col, Some(edge_op));
            ink::set_text(&lbl, txt_str);
            ink::tint(&lbl, txt_col);
            if let Some(ic) = icon_h.as_ref() {
                ink::tint(ic, col);
            }
        })),
    );
    *b.key.borrow_mut() = Some(key.to_string());
    b
}

/// Draw the full-window native VR Game Settings UI directly on `m.layer_panel`.
pub(super) fn draw(m: &mut Menu, layer: &Handle, _frame_pose: Option<(V3, V3, V3)>) {
    if !m.gsettings.active {
        enter(m);
    }
    // Reset widget handles owned by the previous panel build while keeping tab_idx, scroll offsets & collapsed map.
    m.gsettings.panel = Handle::null();
    m.gsettings.host = Handle::null();
    m.gsettings.view = None;
    *m.gsettings.current_view.borrow_mut() = None;
    m.gsettings.view_tab = None;
    m.gsettings.tabs.clear();
    m.gsettings.arrows.clear();
    m.gsettings.slots.clear();
    m.gsettings.sig = None;
    m.gsettings.last_hover_info = None;
    m.gsettings.apply_btn = None;
    m.gsettings.reset_btn = None;
    m.gsettings.defaults_btn = None;

    let panel = ink::canvas(layer, WX, WY, WW, WH);
    glass(m, &panel, WW, WH, Some((WX, WY)));
    // Slightly denser dark inner backing for maximum legibility over bright Night City scenes
    k::round_fill(&panel, 12.0, 12.0, WW - 24.0, WH - 24.0, k::NAVY, 0.72, Some(18.0));
    m.gsettings.panel = panel.clone();

    let hh = at(WX, WY);

    // ---- Top Title Row
    let title = k::upper(&game_loc_key("UI-Labels-Settings", &loc::tr("НАСТРОЙКИ", "SETTINGS")));
    k::text(&panel, 30.0, TITLE_Y, 900.0, TITLE_H, &title, 48.0, k::WHITE, "left", false);
    k::rect(&panel, 24.0, TITLE_Y + TITLE_H + 2.0, WW - 48.0, 2.0, k::ICE, 0.22);

    // Pending status pill (top-right)
    let pill_w = 880.0;
    let pill_x = WW - pill_w - 30.0;
    let pill_y = TITLE_Y + 8.0;
    let pill_h = 48.0;
    m.gsettings.status_pill_bg = k::round_fill(&panel, pill_x, pill_y, pill_w, pill_h, k::YELLOW, 0.16, Some(22.0));
    m.gsettings.status_pill_edge = k::round_edge(&panel, pill_x, pill_y, pill_w, pill_h, k::YELLOW, 0.85, Some(22.0));
    m.gsettings.status_pill_txt = k::text(&panel, pill_x + 18.0, pill_y, pill_w - 36.0, pill_h, "", 28.0, k::YELLOW, "center", false);
    ink::visible(&m.gsettings.status_pill_bg, false);
    for e in &m.gsettings.status_pill_edge {
        ink::visible(e, false);
    }
    ink::visible(&m.gsettings.status_pill_txt, false);

    // ---- Dynamically parsed native game category tabs
    let cats = scan_categories();
    let count = cats.len();
    if count > 0 {
        m.gsettings.tab_idx = m.gsettings.tab_idx.min(count - 1);
    } else {
        m.gsettings.tab_idx = 0;
    }
    m.gsettings.cats = cats;
    ACTIVE_TAB.with(|t| t.set(m.gsettings.tab_idx));

    let total_tab_w = WW - 48.0;
    let mut tab_btns = Vec::with_capacity(count);
    let tab_labels: Vec<String> = m.gsettings.cats.iter().map(|c| c.label.clone()).collect();
    if count > 0 {
        // Weight tab widths gently by label length so Russian labels ("ИГРОВОЙ ПРОЦЕСС", "ПРИВЯЗКА КЛАВИШ") fit cleanly!
        let weights: Vec<f64> = tab_labels.iter().map(|lbl| (k::display_units(lbl) as f64).clamp(6.0, 18.0) + 4.0).collect();
        let w_sum: f64 = weights.iter().sum::<f64>().max(1.0);
        let avail_w = total_tab_w - (count.saturating_sub(1) as f64) * TAB_GAP;
        let mut tx = 24.0;
        for (i, cat_label) in tab_labels.iter().enumerate() {
            let tw = (avail_w * (weights[i] / w_sum)).floor();
            let bg = k::round_fill(&panel, tx, TAB_Y, tw, TAB_H, k::ICE, 0.05, Some(TAB_H / 2.0));
            let edge = k::round_edge(&panel, tx, TAB_Y, tw, TAB_H, k::ICE, 0.0, Some(TAB_H / 2.0));
            let under = k::rect(&panel, tx + 14.0, TAB_Y + TAB_H - 8.0, (tw - 28.0).max(16.0), 4.0, k::YELLOW, 0.0);
            let fs = if count >= 8 { 26.0 } else { 30.0 };
            let max_c = 6f64.max(((tw - 20.0) / (fs * 0.50)).floor()) as usize;
            let txt = k::text(&panel, tx + 8.0, TAB_Y, tw - 16.0, TAB_H, &k::clip(&k::upper(cat_label), max_c), fs, k::TEXT, "center", false);
            let paint: Paint = Rc::new(move |hover, _| {
                let sel = ACTIVE_TAB.with(Cell::get) == i;
                let lit = if hover || sel { Some(k::YELLOW) } else { None };
                ink::tint(&bg, lit.unwrap_or(k::ICE));
                ink::opacity(&bg, if hover { 0.30 } else if sel { 0.22 } else { 0.05 });
                k::tint(&edge, lit.unwrap_or(k::ICE), Some(if lit.is_some() { 1.0 } else { 0.16 }));
                ink::opacity(&under, if sel { 1.0 } else { 0.0 });
                ink::tint(&txt, if hover { k::WHITE } else if sel { k::YELLOW } else { k::TEXT });
            });
            let b = button(m, "p1", &hh, tx, TAB_Y, tw, TAB_H, Some(Rc::new(move |m: &mut Menu, _| switch_tab(m, i))), Some(paint));
            *b.key.borrow_mut() = Some(format!("gsTab:{i}"));
            tab_btns.push(b);
            tx += tw + TAB_GAP;
        }
    }
    m.gsettings.tabs = tab_btns;
    let tabs_clone = m.gsettings.tabs.clone();
    repaint_btns(m, &tabs_clone);

    // ---- Scroll host & up/down arrows (left column)
    let cur = m.gsettings.current_view.clone();
    let current_fn: Rc<dyn Fn() -> Option<ViewRef>> = Rc::new(move || cur.borrow().clone());
    let aw = (LW - 16.0) / 2.0;
    m.gsettings.arrows = vec![
        arrow_bar_of(m, &panel, "p1", &hh, LX, ARROW_Y, aw, ARROW_H_GS, true, current_fn.clone()),
        arrow_bar_of(m, &panel, "p1", &hh, LX + aw + 16.0, ARROW_Y, aw, ARROW_H_GS, false, current_fn),
    ];
    m.gsettings.host = ink::canvas(&panel, 0.0, 0.0, WW, WH);

    // ---- Right Description & Details Panel (matching 2.51 settings screenshot)
    k::round_fill(&panel, DX, BODY_Y, DW, DH, k::ICE, 0.05, Some(R_CELL));
    k::cut_frame(&mut m.pool, &panel, DX, BODY_Y, DW, DH, k::CYAN, 0.45, Some(16.0), Some(1.5));
    let px = DX + 26.0;
    let pw = DW - 52.0;
    m.gsettings.desc_cat = top_text(&panel, px, BODY_Y + 24.0, pw, "", 24.0, k::CYAN);
    m.gsettings.desc_title = top_text(&panel, px, BODY_Y + 66.0, pw, "", 36.0, k::WHITE);
    m.gsettings.desc_val = top_text(&panel, px, BODY_Y + 174.0, pw, "", 28.0, k::YELLOW);
    k::rect(&panel, px, BODY_Y + 224.0, pw, 2.0, k::CYAN, 0.28);
    m.gsettings.desc_body = top_text(&panel, px, BODY_Y + 244.0, pw, "", FS_DESC, SOFT);
    m.gsettings.desc_warn = top_text(&panel, px, BODY_Y + 748.0, pw, "", 26.0, k::YELLOW);
    m.gsettings.desc_policy = top_text(&panel, px, BODY_Y + 908.0, pw, "", 28.0, k::YELLOW);
    k::rect(&panel, px, BODY_Y + DH - 154.0, pw, 2.0, k::ICE, 0.22);
    m.gsettings.desc_summary = top_text(&panel, px, BODY_Y + DH - 134.0, pw, "", 24.0, k::GREY);

    // ---- Bottom VR Hints & Action Bar
    k::rect(&panel, 24.0, BAR_Y - 6.0, WW - 48.0, 2.0, k::ICE, 0.18);
    let hint_items = [
        ("rs_vertical", loc::tr("Прокрутка списка", "Scroll list")),
        ("rt", loc::tr("Палец / луч: выбрать", "Finger / ray: select")),
        ("vr_grip_l", loc::tr("LB / RB: вкладки", "LB / RB: tabs")),
    ];
    let hint_w = |s: &str| 42.0 + (k::display_units(s) as f64 * 15.5).clamp(120.0, 380.0);
    let total_hw: f64 = hint_items.iter().map(|(_, l)| hint_w(l)).sum::<f64>() + 48.0 * (hint_items.len() - 1) as f64;
    let mut hx = ((WW - total_hw) * 0.5).max(80.0);
    for (part, label) in &hint_items {
        hud_icon(&panel, part, hx, BAR_Y + 2.0, 36.0, k::CYAN);
        let lw = (k::display_units(label) as f64 * 15.5).clamp(120.0, 380.0);
        k::text(&panel, hx + 44.0, BAR_Y + 2.0, lw, 36.0, label, 26.0, k::TEXT, "left", false);
        hx += 44.0 + lw + 48.0;
    }

    let y_btn = BAR_Y + 50.0;
    let h_btn = 72.0;
    let close_lbl = game_loc_key("Common-Access-Close", &loc::tr("ЗАКРЫТЬ", "CLOSE"));
    let apply_lbl = game_loc_key("UI-ResourceExports-Apply", &loc::tr("ПРИМЕНИТЬ", "APPLY"));
    let reset_lbl = game_loc_key("UI-Settings-Reset", &loc::tr("СБРОСИТЬ", "RESET"));
    let defaults_lbl = game_loc_key("UI-Settings-Defaults", &loc::tr("ПО УМОЛЧАНИЮ", "DEFAULTS"));

    let specs: [(&str, Option<&str>, String, [f64; 3], f64, u8, Act); 7] = [
        ("gsClose", Some("b"), close_lbl, k::RED, 280.0, 0, Rc::new(|m, _| super::menu_main::close(m))),
        ("gsBack", Some("menu"), loc::tr("МЕНЮ", "MENU"), k::CYAN, 235.0, 0, Rc::new(|m, _| super::menu_main::open_section(m, Some("game"), true))),
        ("gsTabPrev", Some("vr_grip_l"), loc::tr("ВКЛАДКА <", "PREV TAB"), k::CYAN, 255.0, 0, Rc::new(|m, _| step_tab(m, -1))),
        ("gsTabNext", Some("vr_grip_r"), loc::tr("ВКЛАДКА >", "NEXT TAB"), k::CYAN, 255.0, 0, Rc::new(|m, _| step_tab(m, 1))),
        ("gsApply", Some("a"), apply_lbl, k::YELLOW, 310.0, 1, Rc::new(|m, _| do_apply(m))),
        ("gsReset", Some("x"), reset_lbl, k::CYAN, 280.0, 2, Rc::new(|m, _| do_reset(m))),
        ("gsDefaults", Some("y"), defaults_lbl, k::CYAN, 355.0, 3, Rc::new(|m, _| do_restore_defaults(m, false))),
    ];
    let b_gap = 18.0;
    let total_bw: f64 = specs.iter().map(|s| s.4).sum::<f64>() + b_gap * (specs.len() - 1) as f64;
    let mut bx = ((WW - total_bw) * 0.5).max(24.0);
    for (key, icon, lbl, accent, bw, mode, act) in specs {
        let btn = action_btn(m, &panel, &hh, bx, y_btn, bw, h_btn, icon, &lbl, key, accent, mode, act);
        match mode {
            1 => m.gsettings.apply_btn = Some(btn),
            2 => m.gsettings.reset_btn = Some(btn),
            3 => m.gsettings.defaults_btn = Some(btn),
            _ => {}
        }
        bx += bw + b_gap;
    }

    sync_active_tab(m, true, true);
    m.gsettings.poll_at = m.time + 0.35;
}

fn current_btn_mask() -> u16 {
    let mut mask = 0u16;
    for bit in [BTN_A, BTN_B, BTN_X, BTN_Y, BTN_LB, BTN_RB] {
        if cvr_rig::vrik::xinput::face_buttons_held(bit) {
            mask |= bit;
        }
    }
    mask
}

/// Per-frame tick while Game Settings is open.
pub(super) fn update(m: &mut Menu, dt: f64, _c: V3, _r: V3, _u: V3, _moving: bool) {
    if !m.gsettings.active {
        return;
    }
    let now = m.time;
    flush_due_sliders(m, now);

    // Handle any pending dev commands targeting the live VR settings UI
    let (want_tab, want_refresh, want_action) = {
        let mut s = shared_lock();
        (s.pending_tab.take(), std::mem::take(&mut s.pending_refresh), s.pending_action.take())
    };
    if let Some(ti) = want_tab {
        switch_tab(m, ti);
    }
    if let Some(act) = want_action {
        match act {
            PendingAction::Apply => do_apply(m),
            PendingAction::Reset => do_reset(m),
            PendingAction::Defaults => do_restore_defaults(m, true),
        }
    }
    if want_refresh {
        m.gsettings.dirty_scan = true;
    }

    // Complete deferred disk save once async ConfirmChanges() / SetValue() has committed on inGameConfigUserSettings::Update()
    if m.gsettings.pending_save_after_confirm {
        let f = read_pending_flags();
        if !f.needs_confirm {
            m.gsettings.pending_save_after_confirm = false;
            m.gsettings.pending_save_ticks = m.gsettings.pending_save_ticks.max(2);
            m.gsettings.dirty_scan = true;
        }
    }
    if m.gsettings.pending_save_ticks > 0 {
        m.gsettings.pending_save_ticks -= 1;
        if m.gsettings.pending_save_ticks == 0 {
            let f = read_pending_flags();
            if !f.needs_confirm && !f.needs_checkpoint && !f.needs_restart && f.modified {
                let rh = req_handler();
                if !rh.is_null() {
                    rt::call(&rh, "RequestSaveUserSettings", &[]);
                    cvr_host::log!("[VRGameSettings] RequestSaveUserSettings flushed (modified={}, restart={})\n", f.modified, f.needs_restart);
                }
            }
            m.gsettings.dirty_scan = true;
        }
    }

    // Expire armed 2-step confirmation banners cleanly
    if (m.gsettings.confirm_defaults_until > 0.0 && now >= m.gsettings.confirm_defaults_until)
        || (m.gsettings.confirm_checkpoint_until > 0.0 && now >= m.gsettings.confirm_checkpoint_until)
    {
        if now >= m.gsettings.confirm_defaults_until {
            m.gsettings.confirm_defaults_until = 0.0;
        }
        if now >= m.gsettings.confirm_checkpoint_until {
            m.gsettings.confirm_checkpoint_until = 0.0;
        }
        refresh_status_ui(m);
    }

    // Controller face/shoulder bindings
    let cur_btns = current_btn_mask();
    let pressed = cur_btns & !m.gsettings.prev_btns;
    m.gsettings.prev_btns = cur_btns;
    if pressed & BTN_B != 0 {
        play(m, "click");
        super::menu_main::close(m);
        return;
    }
    if pressed & BTN_LB != 0 {
        step_tab(m, -1);
        play(m, "click");
    }
    if pressed & BTN_RB != 0 {
        step_tab(m, 1);
        play(m, "click");
    }
    if pressed & BTN_A != 0 {
        let f = read_pending_flags();
        if f.needs_confirm || f.needs_restart || f.needs_checkpoint || m.gsettings.confirm_checkpoint_until > now {
            do_apply(m);
            play(m, "click");
        }
    }
    if pressed & BTN_X != 0 {
        do_reset(m);
        play(m, "click");
    }
    if pressed & BTN_Y != 0 {
        do_restore_defaults(m, false);
        play(m, "click");
    }

    // Smooth right-thumbstick Y scrolling of the virtualized settings list
    let sticks = cvr_rig::vrik::vr_menu::map_sticks();
    let ry = sticks[3];
    if ry.abs() > 0.18 {
        if let Some(vr) = m.gsettings.view.clone() {
            vr.borrow_mut().scroll_by(-f64::from(ry) * dt * 1150.0);
        }
    }

    // Immediate cascade scan after edits, or gentle 0.45s background poll for external changes
    if m.gsettings.dirty_scan {
        if sync_active_tab(m, false, false) {
            m.gsettings.dirty_scan = false;
            m.gsettings.poll_at = now + 0.45;
        }
    } else if now >= m.gsettings.poll_at {
        m.gsettings.poll_at = now + 0.45;
        let _ = sync_active_tab(m, false, false);
    }
}

// ---- Dev / automated verification interface (`dev gsettings ...`)
fn find_var_in_cats(cats: &[CategoryData], active_tab: usize, needle: &str) -> Option<VarEntry> {
    let exact_in = |cat: &CategoryData| -> Option<VarEntry> {
        for v in &cat.direct_vars {
            if v.var_name.eq_ignore_ascii_case(needle) || v.id.eq_ignore_ascii_case(needle) {
                return Some(v.clone());
            }
        }
        for sub in &cat.subgroups {
            for v in &sub.vars {
                if v.var_name.eq_ignore_ascii_case(needle) || v.id.eq_ignore_ascii_case(needle) {
                    return Some(v.clone());
                }
            }
        }
        None
    };
    if let Some(c) = cats.get(active_tab).and_then(exact_in) {
        return Some(c);
    }
    for c in cats {
        if let Some(v) = exact_in(c) {
            return Some(v);
        }
    }
    None
}

pub(super) fn dev(arg: &str) -> String {
    let trimmed = arg.trim();
    let cats = scan_categories();
    let (active, paused, cur_tab, row_count) = {
        let s = shared_lock();
        (s.active, s.time_paused, s.cur_tab.min(cats.len().saturating_sub(1)), s.row_count)
    };
    match trimmed {
        "" | "status" => {
            let f = read_pending_flags();
            let ts = super::game_system("GetTimeSystem");
            let dilated = !ts.is_null() && b(&ts, "IsTimeDilationActive", &[]);
            let game_sec = super::menu_gpdata::game_seconds_now();
            let cur_path = cats.get(cur_tab).map_or("", |c| c.path.as_str());
            let cur_lbl = cats.get(cur_tab).map_or("", |c| c.label.as_str());
            format!(
                "active={active} tabs={} cur_tab={cur_tab}({cur_path}:{cur_lbl}) rows={row_count} modified={} needs_confirm={} needs_restart={} needs_ckpt={} paused={paused} time_dilated={dilated} game_sec={game_sec:.2}",
                cats.len(),
                f.modified,
                f.needs_confirm,
                f.needs_restart,
                f.needs_checkpoint
            )
        }
        "tabs" => cats
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let n_vars = c.direct_vars.len() + c.subgroups.iter().map(|s| s.vars.len()).sum::<usize>();
                format!("{i}:{}='{}'(subs={},vars={n_vars})", c.path, c.label, c.subgroups.len())
            })
            .collect::<Vec<_>>()
            .join(" | "),
        "list" => {
            let Some(cat) = cats.get(cur_tab) else { return "no active tab".into() };
            let mut out = Vec::new();
            for v in &cat.direct_vars {
                out.push(format!("{}({:?})='{}'{}", v.var_name, v.kind, v.value_text, if v.disabled { "[dis]" } else { "" }));
            }
            for sub in &cat.subgroups {
                let items: Vec<String> = sub
                    .vars
                    .iter()
                    .map(|v| {
                        format!(
                            "{}({:?})='{}'{}{}",
                            v.var_name,
                            v.kind,
                            v.value_text,
                            v.modified_sym,
                            if v.disabled { "[dis]" } else { "" }
                        )
                    })
                    .collect();
                out.push(format!("[{}] {}", sub.label, items.join(", ")));
            }
            out.join(" || ")
        }
        "apply" => {
            let us = user_settings();
            if us.is_null() {
                return "no UserSettings".into();
            }
            let f0 = read_pending_flags();
            if f0.needs_confirm {
                rt::call(&us, "ConfirmChanges", &[]);
                let mut s = shared_lock();
                s.pending_save_after_confirm = true;
                s.pending_refresh = true;
                refresh_pending_async_flag(&s);
            } else if f0.needs_checkpoint {
                let ok = trigger_native_confirm_flag(&us, true);
                if ok {
                    let mut s = shared_lock();
                    s.pending_checkpoint_stage = 1;
                    s.pending_checkpoint_ticks = 60;
                    s.pending_refresh = true;
                    refresh_pending_async_flag(&s);
                } else {
                    rt::call(&us, "RequestLoadLastCheckpointDialog", &[]);
                }
            } else if f0.needs_restart {
                let ok = trigger_native_confirm_flag(&us, false);
                let mut s = shared_lock();
                if ok {
                    s.pending_save_after_restart = true;
                } else {
                    s.pending_save_ticks = s.pending_save_ticks.max(2);
                }
                s.pending_refresh = true;
                refresh_pending_async_flag(&s);
            } else {
                let mut s = shared_lock();
                s.pending_save_ticks = s.pending_save_ticks.max(2);
                s.pending_refresh = true;
                refresh_pending_async_flag(&s);
            }
            let f1 = read_pending_flags();
            format!("apply ok: confirm {}->{}, restart={}, ckpt={}, modified={} (async=true)", f0.needs_confirm, f1.needs_confirm, f1.needs_restart, f1.needs_checkpoint, f1.modified)
        }
        "reset" => {
            let us = user_settings();
            if us.is_null() {
                return "no UserSettings".into();
            }
            if b(&us, "NeedsConfirmation", &[]) {
                rt::call(&us, "RejectChanges", &[]);
            }
            if b(&us, "NeedsRestartToApply", &[]) {
                rt::call(&us, "RejectRestartToApply", &[]);
            }
            if b(&us, "NeedsLoadLastCheckpoint", &[]) {
                rt::call(&us, "RejectLoadLastCheckpointChanges", &[]);
            }
            shared_lock().pending_refresh = true;
            let f1 = read_pending_flags();
            format!("reset ok: confirm={}, restart={}, modified={}", f1.needs_confirm, f1.needs_restart, f1.modified)
        }
        "defaults" => {
            shared_lock().pending_action = Some(PendingAction::Defaults);
            "queued defaults for current tab".into()
        }
        rest if rest.starts_with("tab ") => {
            let arg = rest["tab ".len()..].trim();
            let found = if let Ok(i) = arg.parse::<usize>() {
                (i < cats.len()).then_some(i)
            } else {
                cats.iter().position(|c| c.path.eq_ignore_ascii_case(arg) || c.path.trim_start_matches('/').eq_ignore_ascii_case(arg))
            };
            let Some(idx) = found else { return format!("tab '{arg}' not found (count={})", cats.len()) };
            {
                let mut s = shared_lock();
                s.cur_tab = idx;
                s.pending_tab = Some(idx);
            }
            let c = &cats[idx];
            let n_vars = c.direct_vars.len() + c.subgroups.iter().map(|s| s.vars.len()).sum::<usize>();
            format!("tab={idx} {}='{}' subs={} vars={n_vars}", c.path, c.label, c.subgroups.len())
        }
        rest if rest.starts_with("get ") => {
            let target = rest["get ".len()..].trim();
            let Some(v) = find_var_in_cats(&cats, cur_tab, target) else {
                return format!("var '{target}' not found");
            };
            format!(
                "{} label='{}' kind={:?} policy={:?} disabled={} sub={} val='{}' num={} idx={}/{} mod='{}' desc='{}'",
                v.id,
                v.label,
                v.kind,
                v.policy,
                v.disabled,
                v.sub_option,
                v.value_text,
                v.num_val,
                v.list_idx,
                v.list_labels.len(),
                v.modified_sym,
                k::clip(&v.description, 80)
            )
        }
        rest if rest.starts_with("toggle ") => {
            let target = rest["toggle ".len()..].trim();
            let Some(v) = find_var_in_cats(&cats, cur_tab, target) else {
                return format!("toggle '{target}': not found");
            };
            if v.kind != VarKind::Bool {
                return format!("toggle '{}': not a Bool ({:?})", v.id, v.kind);
            }
            let before = v.bool_val;
            if !write_var_bool(v.group_hash, v.var_hash, !before) {
                return format!("toggle '{}': disabled or failed", v.id);
            }
            shared_lock().pending_refresh = true;
            let us = user_settings();
            let var = get_var_safe(&us, v.group_hash, v.var_hash);
            let after = b(&var, "GetValue", &[]);
            let f = read_pending_flags();
            format!("toggle {}: {before} -> {after} (confirm={}, modified={})", v.id, f.needs_confirm, f.modified)
        }
        rest if rest.starts_with("set ") => {
            let mut parts = rest["set ".len()..].split_whitespace();
            let (Some(target), Some(raw_val)) = (parts.next(), parts.next()) else {
                return "usage: set <VarName|/group/VarName> <value|index>".into();
            };
            let Some(v) = find_var_in_cats(&cats, cur_tab, target) else {
                return format!("set '{target}': not found");
            };
            match v.kind {
                VarKind::Bool => {
                    let bv = matches!(raw_val.to_ascii_lowercase().as_str(), "1" | "true" | "on");
                    if !write_var_bool(v.group_hash, v.var_hash, bv) {
                        return format!("set '{}': failed/disabled", v.id);
                    }
                    shared_lock().pending_refresh = true;
                    let var = get_var_safe(&user_settings(), v.group_hash, v.var_hash);
                    format!("set {}: {} -> {}", v.id, v.bool_val, b(&var, "GetValue", &[]))
                }
                VarKind::Int | VarKind::Float => {
                    let Ok(fv) = raw_val.parse::<f64>() else {
                        return format!("set '{}': bad number '{raw_val}'", v.id);
                    };
                    if !write_var_num(v.group_hash, v.var_hash, v.kind, fv, true) {
                        return format!("set '{}': failed/disabled", v.id);
                    }
                    shared_lock().pending_refresh = true;
                    let var = get_var_safe(&user_settings(), v.group_hash, v.var_hash);
                    let after = n(&var, "GetValue", &[]);
                    let f = read_pending_flags();
                    format!("set {}: {} -> {} (confirm={}, modified={})", v.id, v.num_val, after, f.needs_confirm, f.modified)
                }
                VarKind::IntList | VarKind::FloatList | VarKind::StringList | VarKind::NameList => {
                    let Ok(idx) = raw_val.parse::<usize>() else {
                        return format!("set '{}': bad index '{raw_val}'", v.id);
                    };
                    match write_var_list(None, v.group_hash, v.var_hash, idx) {
                        Ok(applied) => {
                            shared_lock().pending_refresh = true;
                            let f = read_pending_flags();
                            let after_lbl = v.list_labels.get(applied).map_or("?", String::as_str);
                            format!(
                                "set {}: idx {}('{}') -> {}('{}') (confirm={}, restart={}, modified={})",
                                v.id, v.list_idx, v.value_text, applied, after_lbl, f.needs_confirm, f.needs_restart, f.modified
                            )
                        }
                        Err(e) => format!("set '{}': {e}", v.id),
                    }
                }
                VarKind::KeyBinding => format!("set '{}': keybinding is read-only", v.id),
            }
        }
        rest if rest.starts_with("step ") => {
            let mut parts = rest["step ".len()..].split_whitespace();
            let (Some(target), Some(raw_d)) = (parts.next(), parts.next()) else {
                return "usage: step <VarName> <+1|-1>".into();
            };
            let delta: i64 = raw_d.parse().unwrap_or(1);
            let Some(v) = find_var_in_cats(&cats, cur_tab, target) else {
                return format!("step '{target}': not found");
            };
            match v.kind {
                VarKind::Int | VarKind::Float => {
                    let next = v.num_val + (delta as f64) * v.num_step;
                    if !write_var_num(v.group_hash, v.var_hash, v.kind, next, true) {
                        return format!("step '{}': failed/disabled", v.id);
                    }
                    shared_lock().pending_refresh = true;
                    let var = get_var_safe(&user_settings(), v.group_hash, v.var_hash);
                    format!("step {}: {} -> {}", v.id, v.num_val, n(&var, "GetValue", &[]))
                }
                VarKind::IntList | VarKind::FloatList | VarKind::StringList | VarKind::NameList => {
                    let len = v.list_labels.len() as i64;
                    if len == 0 {
                        return format!("step '{}': empty list", v.id);
                    }
                    let next = (v.list_idx as i64 + delta).rem_euclid(len) as usize;
                    match write_var_list(None, v.group_hash, v.var_hash, next) {
                        Ok(applied) => {
                            shared_lock().pending_refresh = true;
                            let f = read_pending_flags();
                            format!("step {}: idx {} -> {} (confirm={}, modified={})", v.id, v.list_idx, applied, f.needs_confirm, f.modified)
                        }
                        Err(e) => format!("step '{}': {e}", v.id),
                    }
                }
                _ => format!("step '{}': unsupported kind {:?}", v.id, v.kind),
            }
        }
        _ => "gsettings: status | tabs | tab <N|path> | list | get <Var> | toggle <Var> | set <Var> <Val> | step <Var> <Delta> | apply | reset | defaults".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitute_display_name_replaces_sequentially() {
        assert_eq!(substitute_display_name("% (%)", &["DLSS".into(), "Quality".into()]), "DLSS (Quality)");
        assert_eq!(substitute_display_name("Ray Tracing: %", &["Ultra".into()]), "Ray Tracing: Ultra");
        assert_eq!(substitute_display_name("Plain Label", &[]), "Plain Label");
    }

    #[test]
    fn snap_value_clamps_and_steps_accurately() {
        assert_eq!(snap_value(53.0, 0.0, 100.0, 5.0, true), 55.0);
        assert_eq!(snap_value(-10.0, 0.0, 100.0, 5.0, true), 0.0);
        assert_eq!(snap_value(1.23, 0.0, 2.0, 0.05, false), 1.25);
        assert_eq!(snap_value(2.9, 0.5, 2.0, 0.1, false), 2.0);
    }

    #[test]
    fn float_formatting_matches_step_granularity() {
        assert_eq!(format_float_value(75.0, 1.0), "75");
        assert_eq!(format_float_value(1.5, 0.1), "1.5");
        assert_eq!(format_float_value(0.75, 0.05), "0.75");
    }

    #[test]
    fn key_binding_formats_cleanly() {
        assert_eq!(format_key_binding("IK_W"), "W");
        assert_eq!(format_key_binding("IK_LeftMouse"), "LMB");
        assert_eq!(format_key_binding("IK_None"), "—");
        assert_eq!(format_key_binding("IK_LShift"), "LShift");
    }

    #[test]
    fn native_confirm_flag_decoder_matches_251_thunks() {
        // Exact 28-byte thunks verified in Cyberpunk2077.exe 2.51:
        // ConfirmChanges @ 0x140b81490 -> getter 0x1437eed80, offset +0x270 (624)
        // RejectChanges  @ 0x140b814b0 -> getter 0x1437eed80, offset +0x274 (628)
        // RejectRestart  @ 0x140b81500 -> getter 0x1437eed80, offset +0x27c (636)
        // RejectCkpt     @ 0x140b81550 -> getter 0x1437eed80, offset +0x284 (644)
        let reject_restart: [u8; 28] = [
            0x48, 0x83, 0xec, 0x28, 0x48, 0xff, 0x02, 0xe8, 0x74, 0xd8, 0xc6, 0x02, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x87,
            0x88, 0x7c, 0x02, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x28, 0xc3,
        ];
        let reject_ckpt: [u8; 28] = [
            0x48, 0x83, 0xec, 0x28, 0x48, 0xff, 0x02, 0xe8, 0x24, 0xd8, 0xc6, 0x02, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x87,
            0x88, 0x84, 0x02, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x28, 0xc3,
        ];
        let rr = parse_atomic_flag_setter(&reject_restart, 0x140b81500).unwrap();
        let rl = parse_atomic_flag_setter(&reject_ckpt, 0x140b81550).unwrap();
        assert_eq!(rr, (0x1437eed80, 636));
        assert_eq!(rl, (0x1437eed80, 644));

        let validated = validate_confirm_pairs((0x1437eed80, 624), (0x1437eed80, 628), rr, rl).unwrap();
        assert_eq!(validated.singleton_getter, 0x1437eed80);
        assert_eq!(validated.confirm_restart, 632);
        assert_eq!(validated.confirm_checkpoint, 640);

        // Corrupted opcode must fail safely instead of writing to an unknown offset.
        let mut bad = reject_ckpt;
        bad[17] = 0x90;
        assert_eq!(parse_atomic_flag_setter(&bad, 0x140b81550), None);
        // Mismatched singleton getter must fail validation.
        assert_eq!(validate_confirm_pairs((0x1437eed80, 624), (0x1437eed80, 628), rr, (0x140000000, 644)), None);
    }
}
