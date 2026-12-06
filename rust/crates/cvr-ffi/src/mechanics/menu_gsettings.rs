//! Embedded 1:1 native Cyberpunk 2077 Game Settings (`settings_main.inkwidget` / `SettingsMainGameController`)
//! inside our full-window VR menu (`section == Some("game_settings")`).
//! Spawns `vrport\ui\vr_game_settings.ent` directly at the VR menu's 6DoF pose, hides all VR menu column buttons,
//! completely freezes game time (`TimeSystem.SetTimeDilation(0.0)` + `GodModeSystem.Invulnerable`), and bridges
//! fingertip touch, VR laser pointing/dragging, thumbstick scrolling, and controller buttons directly into
//! `SettingsMainGameController`, `ListController`, `inkScrollController`, and `SettingsSelectorController` widgets.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::lobby_spawn::{self as sp, add, cross, mul, V3};
use super::menu_core::*;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use red4ext_abi::handle::Handle;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

const SETTINGS_ENT: &str = "vrport\\ui\\vr_game_settings.ent";
const SETTINGS_UI: &str = "vrp_settings_ui";
const ATLAS_HUD_HINTS: &str = "vrport\\ui\\vr_hud_hints.inkatlas";

// 16:9 full-window quad (1.0 x 0.5625 m centered on vr_menu.ent -> x=[0, 3200], y=[-100, 1700]).
const SURF_TOP_Y: f64 = -100.0;
const SURF_H_PX: f64 = 1800.0;
const BAR_H: f64 = 138.0;
const BAR_Y: f64 = CH - BAR_H - 12.0;
// Place 12 mm behind vr_menu.ent (and opaque backing at 24 mm) so alpha-blend sorting always keeps our VR bottom bar cleanly in front.
const BACK_DEPTH: f64 = 0.012;

struct SharedGSettings {
    ctrl: Handle,
    time_paused: bool,
    polished: bool,
}
// SAFETY: engine reference-counted handles accessed strictly on the game main thread under the mutex.
unsafe impl Send for SharedGSettings {}

static GS_SHARED: Mutex<Option<SharedGSettings>> = Mutex::new(None);
static EMBED_WANTED: AtomicBool = AtomicBool::new(false);
static EMBED_CTRL_PTR: AtomicUsize = AtomicUsize::new(0);

fn shared_lock() -> std::sync::MutexGuard<'static, Option<SharedGSettings>> {
    GS_SHARED.lock().unwrap_or_else(|p| p.into_inner())
}

fn embedded_ctrl() -> Handle {
    shared_lock().as_ref().map_or_else(Handle::null, |s| s.ctrl.clone())
}

pub(crate) fn is_embedded(ctrl: &Handle) -> bool {
    let p = EMBED_CTRL_PTR.load(Ordering::Acquire);
    p != 0 && ctrl.instance as usize == p
}

/// Called from `SettingsMainGameController::OnInitialize` hook.
pub(crate) fn claim_on_init(ctrl: &Handle) -> bool {
    if ctrl.is_null() || !EMBED_WANTED.load(Ordering::Acquire) {
        return false;
    }
    let cur = EMBED_CTRL_PTR.load(Ordering::Acquire);
    if cur != 0 && cur != ctrl.instance as usize {
        return false;
    }
    EMBED_CTRL_PTR.store(ctrl.instance as usize, Ordering::Release);
    let mut g = shared_lock();
    let st = g.get_or_insert_with(|| SharedGSettings {
        ctrl: Handle::null(),
        time_paused: false,
        polished: false,
    });
    st.ctrl = ctrl.clone();
    st.polished = false;
    cvr_host::log!("[VRGameSettings] claimed embedded SettingsMainGameController {:016X}\n", ctrl.instance as usize);
    true
}

/// Called from `SettingsMainGameController::OnUninitialize` hook.
pub(crate) fn release_on_uninit(ctrl: &Handle) -> bool {
    if !is_embedded(ctrl) {
        return false;
    }
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    if let Some(st) = shared_lock().as_mut() {
        st.ctrl = Handle::null();
    }
    cvr_host::log!("[VRGameSettings] released embedded SettingsMainGameController\n");
    true
}

fn pause_time(on: bool) {
    let ts = super::game_system("GetTimeSystem");
    let god = super::game_system("GetGodModeSystem");
    let pl = player();
    let eid = if !pl.is_null() { rt::call(&pl, "GetEntityID", &[]) } else { None };
    let invuln = ev("gameGodModeType", "Invulnerable");
    if on {
        if !ts.is_null() {
            rt::call(&ts, "SetTimeDilation", &[A::Name(cname("VRSettings")), A::N(0.0)]);
        }
        if !god.is_null() {
            if let Some(id) = eid.as_ref() {
                rt::call(&god, "AddGodMode", &[A::P(id.as_ptr().cast()), A::N(invuln), A::Name(cname("VRSettings"))]);
            }
        }
        if let Some(st) = shared_lock().as_mut() {
            st.time_paused = true;
        }
        cvr_host::log!("[VRGameSettings] time paused (TimeDilation=0.0 + Invulnerable)\n");
    } else {
        if !ts.is_null() {
            rt::call(&ts, "UnsetTimeDilation", &[A::Name(cname("VRSettings"))]);
        }
        if !god.is_null() {
            if let Some(id) = eid.as_ref() {
                rt::call(&god, "RemoveGodMode", &[A::P(id.as_ptr().cast()), A::N(invuln), A::Name(cname("VRSettings"))]);
            }
        }
        if let Some(st) = shared_lock().as_mut() {
            st.time_paused = false;
        }
        cvr_host::log!("[VRGameSettings] time resumed (TimeDilation unset)\n");
    }
}

// ---- Native widget geometry & SettingsMainGameController helpers
#[derive(Clone, Copy, Debug)]
struct Rect {
    l: f64,
    t: f64,
    r: f64,
    b: f64,
}
impl Rect {
    fn valid(self) -> bool {
        self.r > self.l + 1.0 && self.b > self.t + 1.0
    }
    fn contains(self, x: f64, y: f64) -> bool {
        self.valid() && x >= self.l && x <= self.r && y >= self.t && y <= self.b
    }
}

fn screen_rect(w: &Handle) -> Option<Rect> {
    if w.is_null() {
        return None;
    }
    let out = rt::global_call("GetScreenPosition", &[A::H(w)])?;
    let v = Val::of(&out);
    let r = Rect { l: fnum(&v, "Left"), t: fnum(&v, "Top"), r: fnum(&v, "Right"), b: fnum(&v, "Bottom") };
    r.valid().then_some(r)
}

fn ref_widget(owner: &Handle, field: &str) -> Handle {
    pf(owner, field).map(|v| fh(&v, "widget")).unwrap_or_else(Handle::null)
}

fn settings_sys(ctrl: &Handle) -> Handle {
    if !ctrl.is_null() {
        let h = pf(ctrl, "m_settings").map(|v| v.handle()).unwrap_or_else(Handle::null);
        if !h.is_null() {
            return h;
        }
    }
    super::game_system("GetSettingsSystem")
}

fn req_handler(ctrl: &Handle) -> Handle {
    if !ctrl.is_null() {
        let h = pf(ctrl, "m_requestHandler").map(|v| v.handle()).unwrap_or_else(Handle::null);
        if !h.is_null() {
            return h;
        }
    }
    super::requests_handler().unwrap_or_else(|_| Handle::null())
}

fn groups_ctrl(ctrl: &Handle) -> Handle {
    pf(ctrl, "m_groupsSelectorCtrl").map(|v| v.handle()).unwrap_or_else(Handle::null)
}

fn scroll_ctrl(ctrl: &Handle) -> Handle {
    let sw = ref_widget(ctrl, "m_scrollPanel");
    if sw.is_null() {
        return Handle::null();
    }
    o(&sw, "GetController", &[])
}

fn selector_elements(ctrl: &Handle) -> Vec<Handle> {
    let Some(arr) = pf(ctrl, "m_settingsElements") else {
        return Vec::new();
    };
    items(&arr).into_iter().map(|v| v.handle()).filter(|h| !h.is_null()).collect()
}

fn save_if_immediate(ctrl: &Handle) {
    let us = settings_sys(ctrl);
    let rh = req_handler(ctrl);
    if us.is_null() || rh.is_null() {
        return;
    }
    let needs_confirm = b(&us, "NeedsConfirmation", &[]) || b(&us, "NeedsRestartToApply", &[]) || b(&us, "NeedsLoadLastCheckpoint", &[]);
    if !needs_confirm && b(&us, "WasModifiedSinceLastSave", &[]) {
        rt::call(&rh, "RequestSaveUserSettings", &[]);
    }
}

fn apply_changes(m: &mut Menu, ctrl: &Handle) {
    let us = settings_sys(ctrl);
    let rh = req_handler(ctrl);
    if us.is_null() {
        return;
    }
    let mut changed = false;
    if b(&us, "NeedsConfirmation", &[]) {
        rt::call(&us, "ConfirmChanges", &[]);
        changed = true;
    }
    if b(&us, "WasModifiedSinceLastSave", &[]) || changed {
        if !rh.is_null() {
            rt::call(&rh, "RequestSaveUserSettings", &[]);
        }
        changed = true;
    }
    rt::call(ctrl, "CheckButtons", &[]);
    if b(&us, "NeedsRestartToApply", &[]) {
        let t = loc::tr("Сохранено — требуется перезапуск игры", "Saved — game restart required");
        toast(m, &t);
    } else if changed {
        let t = loc::tr("Настройки применены и сохранены", "Settings applied and saved");
        toast(m, &t);
    } else {
        let t = loc::tr("Нет несохранённых изменений", "No pending changes");
        toast(m, &t);
    }
}

fn reset_changes(m: &mut Menu, ctrl: &Handle) {
    let us = settings_sys(ctrl);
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
    rt::call(ctrl, "CheckButtons", &[]);
    if rejected {
        for el in selector_elements(ctrl) {
            rt::call(&el, "Refresh", &[]);
        }
        let t = loc::tr("Изменения отменены", "Changes reverted");
        toast(m, &t);
    }
}

fn restore_defaults(m: &mut Menu, ctrl: &Handle) {
    let us = settings_sys(ctrl);
    let gc = groups_ctrl(ctrl);
    if us.is_null() || gc.is_null() {
        return;
    }
    let idx = n(&gc, "GetToggledIndex", &[]) as usize;
    if let Some(menus) = pf(ctrl, "m_menusList") {
        let list = items(&menus);
        if let Some(path_v) = list.get(idx) {
            let path = path_v.name_hash();
            if path != 0 {
                rt::call(&us, "RestoreDefaults", &[A::Name(path)]);
                save_if_immediate(ctrl);
                rt::call(ctrl, "CheckButtons", &[]);
                for el in selector_elements(ctrl) {
                    rt::call(&el, "Refresh", &[]);
                }
                let t = loc::tr("Сброшено к настройкам по умолчанию", "Restored default settings");
                toast(m, &t);
            }
        }
    }
}

fn switch_tab(ctrl: &Handle, delta: i32) {
    let gc = groups_ctrl(ctrl);
    if gc.is_null() {
        return;
    }
    let sz = n(&gc, "Size", &[]) as i32;
    if sz <= 0 {
        return;
    }
    let cur = n(&gc, "GetToggledIndex", &[]) as i32;
    let next = (cur + delta).rem_euclid(sz);
    rt::call(&gc, "SetToggledIndex", &[A::N(f64::from(next))]);
}

fn hide_native_flat_buttons(ctrl: &Handle) {
    for name in [
        "m_buttonHintsManagerRef",
        "m_benchmarkButton",
        "m_brightnessButton",
        "m_hdrButton",
        "m_controllerButton",
        "m_safezonesButton",
        "m_replayTutorialButton",
        "m_applyButton",
        "m_resetButton",
        "m_defaultButton",
    ] {
        let w = ref_widget(ctrl, name);
        if !w.is_null() {
            ink::visible(&w, false);
        }
    }
}

/// Hide native flat-screen bottom hints & modal-screen side buttons (Brightness/HDR/Benchmark/Safezones)
/// that expect a MenuScenario dispatcher on `inkMenuLayer`, plus native bottom Apply/Reset/Defaults
/// replaced by our VR bottom bar.
fn polish_embedded_widgets(ctrl: &Handle) {
    let root_w = o(ctrl, "GetRootWidget", &[]);
    if !root_w.is_null() {
        ink::visible(&root_w, true);
        ink::opacity(&root_w, 1.0);
    }
    hide_native_flat_buttons(ctrl);
    cvr_rig::vrik::input_prompts::refresh_prompt_icons_vr();
}

/// Update native right-side description box (`m_descriptionText`) and row highlight to match `item`.
fn set_hovered_item(m: &mut Menu, ctrl: &Handle, item: &Handle) {
    let new_ptr = if item.is_null() { 0 } else { item.instance as usize };
    if new_ptr == m.gsettings.hovered_ptr {
        return;
    }
    // Unhighlight previous row cleanly
    if !m.gsettings.hovered_item.is_null() {
        let prev = &m.gsettings.hovered_item;
        let hl = ref_widget(prev, "m_hoverGeneralHighlight");
        if !hl.is_null() {
            ink::visible(&hl, false);
        }
        let hint = ref_widget(prev, "m_optionSwitchHint");
        if !hint.is_null() {
            ink::visible(&hint, false);
        }
        let lbl = ref_widget(prev, "m_LabelText");
        if !lbl.is_null() {
            rt::call(&lbl, "SetState", &[A::Name(cname("Default"))]);
        }
    }
    m.gsettings.hovered_ptr = new_ptr;
    m.gsettings.hovered_item = item.clone();

    let desc_w = ref_widget(ctrl, "m_descriptionText");
    if item.is_null() {
        if !desc_w.is_null() {
            ink::visible(&desc_w, false);
        }
        return;
    }
    let hl = ref_widget(item, "m_hoverGeneralHighlight");
    if !hl.is_null() {
        ink::visible(&hl, true);
    }
    let hint = ref_widget(item, "m_optionSwitchHint");
    if !hint.is_null() {
        ink::visible(&hint, true);
    }
    let lbl = ref_widget(item, "m_LabelText");
    if !lbl.is_null() {
        rt::call(&lbl, "SetState", &[A::Name(cname("Hover"))]);
    }
    if !desc_w.is_null() {
        let mut text = String::new();
        if let Some(dk) = rt::call(item, "GetDescription", &[]) {
            let key = Val::of(&dk).name_hash();
            if key != 0 {
                if let Some(loc_s) = rt::global_call("GetLocalizedTextByKey", &[A::Name(key)]) {
                    text = Val::of(&loc_s).text();
                }
            }
        }
        if let Some(wk) = rt::call(item, "GetWarning", &[]) {
            let wkey = Val::of(&wk).name_hash();
            if wkey != 0 && wkey != cname("None") {
                if let Some(ws) = rt::global_call("GetLocalizedTextByKey", &[A::Name(wkey)]) {
                    let s0 = Val::of(&ws).text();
                    if !s0.is_empty() {
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str(&s0);
                    }
                }
            }
        }
        let pol = n(item, "GetVarUpdatePolicy", &[]);
        if (pol - ev("ConfigVarUpdatePolicy", "ConfirmationRequired")).abs() < 0.5 {
            let ls = super::menu_rt::loc("LocKey#76947");
            if !ls.is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&ls);
            }
        } else if (pol - ev("ConfigVarUpdatePolicy", "RestartRequired")).abs() < 0.5 {
            let ls = super::menu_rt::loc("LocKey#76948");
            if !ls.is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&ls);
            }
        }
        ink::set_text(&desc_w, &text);
        ink::visible(&desc_w, !text.is_empty());
    }
}

/// Convert `vr_menu.ent` canvas coordinates `(lx, ly)` to native `GetScreenPosition` coordinates of `root`.
fn to_native_xy(root: &Handle, lx: f64, ly: f64) -> Option<(f64, f64)> {
    let rr = screen_rect(root)?;
    let u = (lx / CW).clamp(0.0, 1.0);
    let v = ((ly - SURF_TOP_Y) / SURF_H_PX).clamp(0.0, 1.0);
    Some((rr.l + u * (rr.r - rr.l), rr.t + v * (rr.b - rr.t)))
}

fn slider_set_fraction(ctrl: &Handle, item: &Handle, frac: f64) -> bool {
    let var = o(item, "GetVar", &[]);
    if var.is_null() || b(&var, "IsDisabled", &[]) {
        return false;
    }
    let f = frac.clamp(0.0, 1.0);
    let cls = super::belt::class_name(&var);
    if cls.contains("ConfigVarInt") {
        let lo = n(&var, "GetMinValue", &[]);
        let hi = n(&var, "GetMaxValue", &[]);
        let step = n(&var, "GetStepValue", &[]).max(1.0);
        let raw = lo + (hi - lo) * f;
        let snapped = (lo + ((raw - lo) / step).round() * step).clamp(lo, hi).round();
        rt::call(&var, "SetValue", &[A::N(snapped)]);
        rt::call(item, "Refresh", &[]);
        rt::call(ctrl, "CheckButtons", &[]);
        save_if_immediate(ctrl);
        return true;
    }
    if cls.contains("ConfigVarFloat") {
        let lo = n(&var, "GetMinValue", &[]);
        let hi = n(&var, "GetMaxValue", &[]);
        let step = n(&var, "GetStepValue", &[]).max(1e-4);
        let raw = lo + (hi - lo) * f;
        let snapped = (lo + ((raw - lo) / step).round() * step).clamp(lo, hi);
        rt::call(&var, "SetValue", &[A::N(snapped)]);
        rt::call(item, "Refresh", &[]);
        rt::call(ctrl, "CheckButtons", &[]);
        save_if_immediate(ctrl);
        return true;
    }
    false
}

/// Activate a setting row at native coordinates `(nx, ny)` (bool toggle, arrow step, slider click, or button execute).
fn click_setting_row(ctrl: &Handle, item: &Handle, nx: f64, ny: f64) -> bool {
    let var = o(item, "GetVar", &[]);
    if var.is_null() || b(&var, "IsDisabled", &[]) {
        return false;
    }
    let cls = super::belt::class_name(item);
    // Bool toggle
    if cls.contains("Bool") {
        rt::call(item, "AcceptValue", &[A::B(true)]);
        rt::call(item, "Refresh", &[]);
        rt::call(ctrl, "CheckButtons", &[]);
        save_if_immediate(ctrl);
        return true;
    }
    // Check explicit Left / Right arrows first (works for Int, Float, and all List selectors)
    if let Some(lr) = screen_rect(&ref_widget(item, "m_LeftArrow")) {
        if lr.contains(nx, ny) {
            rt::call(item, "AcceptValue", &[A::B(false)]);
            rt::call(item, "Refresh", &[]);
            rt::call(ctrl, "CheckButtons", &[]);
            save_if_immediate(ctrl);
            return true;
        }
    }
    if let Some(rr) = screen_rect(&ref_widget(item, "m_RightArrow")) {
        if rr.contains(nx, ny) {
            rt::call(item, "AcceptValue", &[A::B(true)]);
            rt::call(item, "Refresh", &[]);
            rt::call(ctrl, "CheckButtons", &[]);
            save_if_immediate(ctrl);
            return true;
        }
    }
    // Int / Float slider bar direct position click
    if cls.contains("ControllerInt") || cls.contains("ControllerFloat") {
        let sw = ref_widget(item, "m_sliderWidget");
        if let Some(sr) = screen_rect(&sw) {
            if sr.contains(nx, ny) {
                let frac = (nx - sr.l) / (sr.r - sr.l);
                return slider_set_fraction(ctrl, item, frac);
            }
        }
    }
    // Fallback for row click: right half steps forward, left half steps backward (lists/ranges); buttons execute
    let rw = o(item, "GetRootWidget", &[]);
    let forward = screen_rect(&rw).map_or(true, |r| nx >= r.l + (r.r - r.l) * 0.62);
    rt::call(item, "AcceptValue", &[A::B(forward)]);
    rt::call(item, "Refresh", &[]);
    rt::call(ctrl, "CheckButtons", &[]);
    save_if_immediate(ctrl);
    true
}

fn find_row_at(ctrl: &Handle, nx: f64, ny: f64) -> Option<Handle> {
    let scroll_r = screen_rect(&ref_widget(ctrl, "m_scrollPanel"));
    if let Some(sr) = scroll_r {
        if !sr.contains(nx, ny) {
            return None;
        }
    }
    for el in selector_elements(ctrl) {
        let rw = o(&el, "GetRootWidget", &[]);
        if rw.is_null() || !b(&rw, "IsVisible", &[]) {
            continue;
        }
        if let Some(r) = screen_rect(&rw) {
            if r.contains(nx, ny) {
                return Some(el);
            }
        }
    }
    None
}

// ---- Per-menu state
#[derive(Default)]
struct DragState {
    active: bool,
    start_x: f64,
    start_y: f64,
    last_y: f64,
    dragged: bool,
    slider_item: Handle,
    slider_rect: Option<Rect>,
}

#[derive(Default)]
pub(super) struct GSettingsState {
    pub active: bool,
    pub surf: Surf,
    drag: DragState,
    hovered_ptr: usize,
    hovered_item: Handle,
    last_hover_at: f64,
    prev_btns: u16,
}

fn resolve_surf(m: &Menu, h: &mut Surf) -> bool {
    if h.id.is_none() {
        return false;
    }
    if !h.root.is_null() {
        return true;
    }
    h.entity = sp::find_entity(h.id);
    if !h.entity.is_null() {
        h.comp = sp::find_comp(&h.entity, SETTINGS_UI);
    }
    if !h.comp.is_null() {
        h.root = ink::child(&h.comp, "GetWidget", &[]);
    }
    if !h.root.is_null() {
        h.ready_in = Some(m.time - h.at);
        return true;
    }
    false
}

/// Enter embedded 1:1 Game Settings mode: freeze time, capture sticks, spawn `vr_game_settings.ent`.
pub(super) fn enter(m: &mut Menu, c: V3, r: V3, u: V3) {
    if m.gsettings.active {
        return;
    }
    m.gsettings.active = true;
    m.gsettings.prev_btns = current_btn_mask();
    EMBED_WANTED.store(true, Ordering::Release);
    {
        let mut g = shared_lock();
        *g = Some(SharedGSettings {
            ctrl: Handle::null(),
            time_paused: false,
            polished: false,
        });
    }
    pause_time(true);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(true);
    let n_dir = cross(r, u);
    let (p, q) = pose(add(c, mul(n_dir, -BACK_DEPTH)), r, u);
    m.gsettings.surf = spawn(m, SETTINGS_ENT, p, q);
    cvr_host::log!("[VRGameSettings] spawned embedded {SETTINGS_ENT} id={:?}\n", m.gsettings.surf.id);
}

/// Leave embedded Game Settings mode: flush/save immediate changes (or reject unconfirmed), despawn entity, resume time.
pub(super) fn leave(m: &mut Menu) {
    let was_active = m.gsettings.active || m.gsettings.surf.id.is_some() || EMBED_WANTED.load(Ordering::Acquire);
    if !was_active {
        return;
    }
    let ctrl = embedded_ctrl();
    if !ctrl.is_null() {
        let us = settings_sys(&ctrl);
        if !us.is_null() {
            if b(&us, "NeedsConfirmation", &[]) {
                rt::call(&us, "RejectChanges", &[]);
            } else {
                save_if_immediate(&ctrl);
            }
        }
    }
    EMBED_WANTED.store(false, Ordering::Release);
    cvr_rig::vrik::vr_menu::set_map_stick_capture(false);
    let mut surf = std::mem::take(&mut m.gsettings.surf);
    despawn(m, &mut surf);
    pause_time(false);
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    *shared_lock() = None;
    m.gsettings = GSettingsState::default();
    cvr_host::log!("[VRGameSettings] left embedded Game Settings cleanly\n");
}

fn hud_icon(host: &Handle, part: &str, x: f64, y: f64, size: f64, col: [f64; 3]) -> Handle {
    k::image(host, x, y, size, size, ATLAS_HUD_HINTS, part, Some(col), 1.0)
}

#[allow(clippy::too_many_arguments)]
fn bar_btn(m: &mut Menu, host: &Handle, x: f64, y_local: f64, w: f64, h: f64, icon_part: Option<&str>, text: &str, key: &str, accent: [f64; 3], f: Act) {
    let bg = k::round_fill(host, x, y_local, w, h, accent, 0.14, Some(8.0));
    let edge = k::round_edge(host, x, y_local, w, h, accent, 0.72, Some(8.0));
    let icon_h = icon_part.map(|part| hud_icon(host, part, x + 14.0, y_local + (h - 38.0) * 0.5, 38.0, accent));
    let (tx, tw, align) = if icon_part.is_some() { (x + 58.0, w - 68.0, "left") } else { (x + 8.0, w - 16.0, "center") };
    let lbl = k::text(host, tx, y_local, tw, h, text, 26.0, k::WHITE, align, false);
    let b = button(
        m,
        "p1",
        &ORIGIN,
        x,
        BAR_Y + y_local,
        w,
        h,
        Some(f),
        Some(Rc::new(move |hov, _| {
            ink::opacity(&bg, if hov { 0.34 } else { 0.14 });
            k::tint(&edge, if hov { k::YELLOW } else { accent }, Some(if hov { 1.0 } else { 0.72 }));
            ink::tint(&lbl, if hov { k::YELLOW } else { k::WHITE });
            if let Some(ic) = icon_h.as_ref() {
                ink::tint(ic, if hov { k::YELLOW } else { accent });
            }
        })),
    );
    *b.key.borrow_mut() = Some(key.to_string());
}

/// Build the full-window 1:1 Game Settings interactive overlay & bottom VR action bar on `m.layer_panel`.
pub(super) fn draw(m: &mut Menu, layer: &Handle, frame_pose: Option<(V3, V3, V3)>) {
    if !m.gsettings.active {
        if let Some((c, r, u)) = frame_pose {
            enter(m, c, r, u);
        }
    }
    m.glass_rects.push(GRect {
        x: -16.0,
        y: SURF_TOP_Y - 16.0,
        w: CW + 32.0,
        h: SURF_H_PX + 32.0,
        depth: Some(0.024),
        icon: false,
        opaque: true,
        visible: true,
    });

    // Interactive transparent surface over settings_main.inkwidget (above the bottom bar)
    let surf_btn = button(m, "p1", &ORIGIN, 0.0, 0.0, CW, BAR_Y, None, None);
    *surf_btn.key.borrow_mut() = Some("gsettingsSurface".into());
    surf_btn.mute.set(true);
    *surf_btn.drag.borrow_mut() = Some(Rc::new(|m, px, phase, _hand, py| {
        let ctrl = embedded_ctrl();
        let root = m.gsettings.surf.root.clone();
        if ctrl.is_null() || root.is_null() {
            return;
        }
        match phase {
            "begin" => {
                if let (Some(x), Some(y)) = (px, py) {
                    let mut slider_item = Handle::null();
                    let mut slider_rect = None;
                    if let Some((nx, ny)) = to_native_xy(&root, x, y) {
                        if let Some(el) = find_row_at(&ctrl, nx, ny) {
                            let cls = super::belt::class_name(&el);
                            if cls.contains("ControllerInt") || cls.contains("ControllerFloat") {
                                if let Some(sr) = screen_rect(&ref_widget(&el, "m_sliderWidget")) {
                                    if sr.contains(nx, ny) {
                                        slider_item = el;
                                        slider_rect = Some(sr);
                                    }
                                }
                            }
                        }
                    }
                    m.gsettings.drag = DragState {
                        active: true,
                        start_x: x,
                        start_y: y,
                        last_y: y,
                        dragged: !slider_item.is_null(),
                        slider_item,
                        slider_rect,
                    };
                }
            }
            "move" => {
                let (Some(x), Some(y)) = (px, py) else { return };
                if !m.gsettings.drag.slider_item.is_null() {
                    if let (Some((nx, _)), Some(sr)) = (to_native_xy(&root, x, y), m.gsettings.drag.slider_rect) {
                        let frac = (nx - sr.l) / (sr.r - sr.l);
                        let item = m.gsettings.drag.slider_item.clone();
                        slider_set_fraction(&ctrl, &item, frac);
                    }
                    return;
                }
                let dy = y - m.gsettings.drag.last_y;
                m.gsettings.drag.last_y = y;
                if !m.gsettings.drag.dragged && (x - m.gsettings.drag.start_x).hypot(y - m.gsettings.drag.start_y) > 26.0 {
                    m.gsettings.drag.dragged = true;
                }
                if m.gsettings.drag.dragged && dy.abs() > 1.0 {
                    let sc = scroll_ctrl(&ctrl);
                    if !sc.is_null() {
                        let cur = n(&sc, "GetScrollPosition", &[]);
                        let next = (cur - dy / 1100.0).clamp(0.0, 1.0);
                        rt::call(&sc, "SetScrollPosition", &[A::N(next)]);
                    }
                }
            }
            "end" => {
                let was_drag = m.gsettings.drag.dragged;
                let (lx, ly) = (m.gsettings.drag.start_x, m.gsettings.drag.last_y);
                m.gsettings.drag = DragState::default();
                if was_drag {
                    return;
                }
                let Some((nx, ny)) = to_native_xy(&root, lx, ly) else { return };
                // 1) Category tabs at the top
                let gc = groups_ctrl(&ctrl);
                if !gc.is_null() {
                    let count = (n(&gc, "Size", &[]) as usize).min(24);
                    for i in 0..count {
                        let tab_w = o(&gc, "GetItemAt", &[A::N(i as f64)]);
                        if let Some(tr) = screen_rect(&tab_w) {
                            if tr.contains(nx, ny) {
                                rt::call(&gc, "SetToggledIndex", &[A::N(i as f64)]);
                                play(m, "click");
                                return;
                            }
                        }
                    }
                }
                // 2) Native Apply / Reset / Defaults buttons inside settings_main.inkwidget
                for (field, act) in [("m_applyButton", 0), ("m_resetButton", 1), ("m_defaultButton", 2)] {
                    let bw = ref_widget(&ctrl, field);
                    if !bw.is_null() && b(&bw, "IsVisible", &[]) {
                        if let Some(br) = screen_rect(&bw) {
                            if br.contains(nx, ny) {
                                match act {
                                    0 => apply_changes(m, &ctrl),
                                    1 => reset_changes(m, &ctrl),
                                    _ => restore_defaults(m, &ctrl),
                                }
                                play(m, "click");
                                return;
                            }
                        }
                    }
                }
                // 3) Setting rows
                if let Some(el) = find_row_at(&ctrl, nx, ny) {
                    set_hovered_item(m, &ctrl, &el);
                    if click_setting_row(&ctrl, &el, nx, ny) {
                        play(m, "click");
                    }
                }
            }
            _ => {}
        }
    }));

    // Seamless transparent overlay at the bottom of the native settings window (no protruding full-width strip/line):
    // Row 1 (ABOVE buttons): larger, crisp VR HUD hint icons + labels
    // Row 2 (BELOW hints): action buttons starting with Close
    let bar = ink::canvas(layer, 0.0, BAR_Y, CW, BAR_H);

    let y_hints = 4.0;
    let hint_items = [
        ("rs_vertical", loc::tr("Прокрутка", "Scroll")),
        ("ls_horizontal", loc::tr("Изменить значение", "Adjust value")),
        ("rt", loc::tr("Палец / луч: выбрать", "Finger / ray: select")),
    ];
    let hint_w = |s: &str| 48.0 + (s.chars().count() as f64 * 17.5).clamp(130.0, 420.0);
    let total_hw: f64 = hint_items.iter().map(|(_, l)| hint_w(l)).sum::<f64>() + 44.0 * (hint_items.len() - 1) as f64;
    let mut hx = ((CW - total_hw) * 0.5).max(580.0);
    for (part, label) in &hint_items {
        hud_icon(&bar, part, hx, y_hints + 2.0, 44.0, k::CYAN);
        let lw = (label.chars().count() as f64 * 17.5).clamp(130.0, 420.0);
        k::text(&bar, hx + 52.0, y_hints + 4.0, lw, 42.0, label, 30.0, k::TEXT, "left", false);
        hx += 52.0 + lw + 44.0;
    }

    let y_btn = 64.0;
    let h_btn = 60.0;
    bar_btn(
        m,
        &bar,
        590.0,
        y_btn,
        245.0,
        h_btn,
        Some("b"),
        &loc::tr("ЗАКРЫТЬ", "CLOSE"),
        "gsClose",
        k::RED,
        Rc::new(|m, _| super::menu_main::close(m)),
    );
    bar_btn(
        m,
        &bar,
        850.0,
        y_btn,
        215.0,
        h_btn,
        Some("menu"),
        &loc::tr("МЕНЮ", "MENU"),
        "gsBack",
        k::CYAN,
        Rc::new(|m, _| super::menu_main::open_section(m, Some("game"), true)),
    );
    bar_btn(
        m,
        &bar,
        1080.0,
        y_btn,
        240.0,
        h_btn,
        Some("vr_grip_l"),
        &loc::tr("ВКЛАДКА <", "PREV TAB"),
        "gsTabPrev",
        k::CYAN,
        Rc::new(|_, _| switch_tab(&embedded_ctrl(), -1)),
    );
    bar_btn(
        m,
        &bar,
        1335.0,
        y_btn,
        240.0,
        h_btn,
        Some("vr_grip_r"),
        &loc::tr("ВКЛАДКА >", "NEXT TAB"),
        "gsTabNext",
        k::CYAN,
        Rc::new(|_, _| switch_tab(&embedded_ctrl(), 1)),
    );
    bar_btn(
        m,
        &bar,
        1590.0,
        y_btn,
        290.0,
        h_btn,
        Some("a"),
        &loc::tr("ПРИМЕНИТЬ", "APPLY"),
        "gsApply",
        k::YELLOW,
        Rc::new(|m, _| apply_changes(m, &embedded_ctrl())),
    );
    bar_btn(
        m,
        &bar,
        1895.0,
        y_btn,
        265.0,
        h_btn,
        Some("x"),
        &loc::tr("СБРОСИТЬ", "RESET"),
        "gsReset",
        k::CYAN,
        Rc::new(|m, _| reset_changes(m, &embedded_ctrl())),
    );
    bar_btn(
        m,
        &bar,
        2175.0,
        y_btn,
        345.0,
        h_btn,
        Some("y"),
        &loc::tr("ПО УМОЛЧАНИЮ", "DEFAULTS"),
        "gsDefaults",
        k::CYAN,
        Rc::new(|m, _| restore_defaults(m, &embedded_ctrl())),
    );
}

const BTN_B: u16 = 0x2000;
const BTN_A: u16 = 0x1000;
const BTN_X: u16 = 0x4000;
const BTN_Y: u16 = 0x8000;
const BTN_LB: u16 = 0x0100;
const BTN_RB: u16 = 0x0200;

fn current_btn_mask() -> u16 {
    let mut mask = 0u16;
    for bit in [BTN_A, BTN_B, BTN_X, BTN_Y, BTN_LB, BTN_RB] {
        if cvr_rig::vrik::xinput::face_buttons_held(bit) {
            mask |= bit;
        }
    }
    mask
}

/// Per-frame tick while embedded Game Settings is open.
pub(super) fn update(m: &mut Menu, dt: f64, c: V3, r: V3, u: V3, moving: bool) {
    if !m.gsettings.active {
        return;
    }
    let mut surf = std::mem::take(&mut m.gsettings.surf);
    let resolved = resolve_surf(m, &mut surf);
    if resolved {
        unglitch(&surf);
        if ready(&mut surf) && (moving || !surf.placed) {
            let n_dir = cross(r, u);
            let (p, q) = pose(add(c, mul(n_dir, -BACK_DEPTH)), r, u);
            place(&surf, p, q);
            surf.placed = true;
            cvr_host::vlog!("[VRGameSettings] placed embedded 1:1 settings surface at ({:.2}, {:.2}, {:.2})\n", p[0], p[1], p[2]);
        }
    }
    let root = surf.root.clone();
    m.gsettings.surf = surf;

    let ctrl = embedded_ctrl();
    if ctrl.is_null() {
        return;
    }

    let need_polish = shared_lock().as_ref().is_some_and(|s| !s.polished);
    if need_polish {
        polish_embedded_widgets(&ctrl);
        if let Some(st) = shared_lock().as_mut() {
            st.polished = true;
        }
    } else {
        // Keep flat-only buttons hidden after CheckButtons runs on tab switches or value edits.
        hide_native_flat_buttons(&ctrl);
    }

    // VR controller button bindings
    let cur_btns = current_btn_mask();
    let pressed = cur_btns & !m.gsettings.prev_btns;
    m.gsettings.prev_btns = cur_btns;
    if pressed & BTN_B != 0 {
        play(m, "click");
        super::menu_main::close(m);
        return;
    }
    if pressed & BTN_LB != 0 {
        switch_tab(&ctrl, -1);
        play(m, "click");
    }
    if pressed & BTN_RB != 0 {
        switch_tab(&ctrl, 1);
        play(m, "click");
    }
    if pressed & BTN_A != 0 {
        let hi = m.gsettings.hovered_item.clone();
        if !hi.is_null() {
            rt::call(&hi, "AcceptValue", &[A::B(true)]);
            rt::call(&hi, "Refresh", &[]);
            rt::call(&ctrl, "CheckButtons", &[]);
            save_if_immediate(&ctrl);
        } else {
            apply_changes(m, &ctrl);
        }
        play(m, "click");
    }
    if pressed & BTN_X != 0 {
        reset_changes(m, &ctrl);
        play(m, "click");
    }
    if pressed & BTN_Y != 0 {
        restore_defaults(m, &ctrl);
        play(m, "click");
    }

    // Right thumbstick Y smoothly scrolls the native settings list
    let sticks = cvr_rig::vrik::vr_menu::map_sticks();
    let ry = sticks[3];
    if ry.abs() > 0.18 {
        let sc = scroll_ctrl(&ctrl);
        if !sc.is_null() {
            let cur = n(&sc, "GetScrollPosition", &[]);
            let next = (cur - f64::from(ry) * dt * 0.75).clamp(0.0, 1.0);
            rt::call(&sc, "SetScrollPosition", &[A::N(next)]);
        }
    }

    // Hover highlight + live description update
    if !root.is_null() && m.time - m.gsettings.last_hover_at >= 0.05 && !m.gsettings.drag.dragged {
        let active_cursor = [1usize, 0usize].into_iter().find_map(|i| {
            let cur = m.cursors.get(i)?;
            let op = ink::get::<f32>(&cur.host, "GetOpacity", &[]).unwrap_or(0.0);
            (op > 0.05 && cur.y < BAR_Y).then_some((cur.x, cur.y))
        });
        if let Some((cx, cy)) = active_cursor {
            m.gsettings.last_hover_at = m.time;
            if let Some((nx, ny)) = to_native_xy(&root, cx, cy) {
                let hit = find_row_at(&ctrl, nx, ny).unwrap_or_else(Handle::null);
                set_hovered_item(m, &ctrl, &hit);
            }
        }
    }
}

/// Dev command handler (`dev gsettings <status|tab N|list|toggle NAME|set_float NAME VAL|apply>`).
pub(super) fn dev(arg: &str) -> String {
    let ctrl = embedded_ctrl();
    let paused = shared_lock().as_ref().is_some_and(|s| s.time_paused);
    let trimmed = arg.trim();
    match trimmed {
        "" | "status" => {
            let gc = groups_ctrl(&ctrl);
            let tabs = if !gc.is_null() { n(&gc, "Size", &[]) as i64 } else { -1 };
            let cur_tab = if !gc.is_null() { n(&gc, "GetToggledIndex", &[]) as i64 } else { -1 };
            let elems = selector_elements(&ctrl).len();
            let us = settings_sys(&ctrl);
            let modified = !us.is_null() && b(&us, "WasModifiedSinceLastSave", &[]);
            let needs_confirm = !us.is_null() && b(&us, "NeedsConfirmation", &[]);
            let ts = super::game_system("GetTimeSystem");
            let dilated = !ts.is_null() && b(&ts, "IsTimeDilationActive", &[]);
            let game_sec = super::menu_gpdata::game_seconds_now();
            format!(
                "ctrl={} tabs={tabs} cur_tab={cur_tab} elems={elems} modified={modified} needs_confirm={needs_confirm} paused={paused} time_dilated={dilated} game_sec={game_sec:.2}",
                !ctrl.is_null()
            )
        }
        "list" => {
            let mut out = Vec::new();
            for el in selector_elements(&ctrl).into_iter().take(25) {
                let var = o(&el, "GetVar", &[]);
                if var.is_null() {
                    continue;
                }
                let cls = super::belt::class_name(&var);
                let nm = rt::call(&var, "GetName", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                let val = if cls.contains("Bool") {
                    format!("{}", b(&var, "GetValue", &[]))
                } else if cls.contains("Float") && !cls.contains("List") {
                    format!("{:.2}", n(&var, "GetValue", &[]))
                } else if cls.contains("Int") && !cls.contains("List") {
                    format!("{}", n(&var, "GetValue", &[]) as i64)
                } else {
                    format!("idx={}", n(&var, "GetIndex", &[]) as i64)
                };
                out.push(format!("{nm}({cls})={val}"));
            }
            out.join(", ")
        }
        "apply" => {
            if ctrl.is_null() {
                return "no ctrl".into();
            }
            let us = settings_sys(&ctrl);
            let rh = req_handler(&ctrl);
            if !us.is_null() && b(&us, "NeedsConfirmation", &[]) {
                rt::call(&us, "ConfirmChanges", &[]);
            }
            if !rh.is_null() {
                rt::call(&rh, "RequestSaveUserSettings", &[]);
            }
            rt::call(&ctrl, "CheckButtons", &[]);
            "apply ok".into()
        }
        rest if rest.starts_with("tab ") => {
            let idx: i32 = rest["tab ".len()..].trim().parse().unwrap_or(0);
            let gc = groups_ctrl(&ctrl);
            if gc.is_null() {
                return "no groups ctrl".into();
            }
            rt::call(&gc, "SetToggledIndex", &[A::N(f64::from(idx))]);
            format!("tab={idx} elems={}", selector_elements(&ctrl).len())
        }
        rest if rest.starts_with("toggle ") => {
            let target = rest["toggle ".len()..].trim();
            for el in selector_elements(&ctrl) {
                let var = o(&el, "GetVar", &[]);
                if var.is_null() {
                    continue;
                }
                let nm = rt::call(&var, "GetName", &[]).map(|v| Val::of(&v).text()).unwrap_or_default();
                if nm == target {
                    let before = b(&var, "GetValue", &[]);
                    rt::call(&el, "AcceptValue", &[A::B(true)]);
                    rt::call(&el, "Refresh", &[]);
                    rt::call(&ctrl, "CheckButtons", &[]);
                    save_if_immediate(&ctrl);
                    let after = b(&var, "GetValue", &[]);
                    return format!("toggle {target}: {before} -> {after}");
                }
            }
            format!("toggle {target}: not found on current tab")
        }
        _ => "gsettings: status | tab <N> | list | toggle <VarName> | apply".into(),
    }
}
/// Release embedded settings controller handles without script calls before world teardown.
pub(super) fn detach() {
    EMBED_WANTED.store(false, Ordering::Release);
    EMBED_CTRL_PTR.store(0, Ordering::Release);
    let old = shared_lock().take();
    drop(old);
}
