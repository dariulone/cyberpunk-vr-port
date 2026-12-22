//! THE HEALING PANEL (xr_vr_healing_panel, off by default): while vr_healing.rs holds a healing item, a panel beside
//! the hand shows the item, its charges and the time to the next one, how much it heals, and the next step. Ported from
//! Immersive VR Healing 0.2.0 (modules/panel.lua, modules/heal_data.lua).
//!
//!   LEFT (top to bottom)                RIGHT (right-aligned)
//!   BOUNCE BACK MK.3  (name, cyan)      3 /3       (charges: big cyan, red at 0; the most)
//!   +80 HEALTH        (instant, red)    CHARGES
//!   +17/S FOR 10 S    (over time)       NEXT 0:18  (the time to the next charge; not when full or empty)
//!   [LT] PRIME        (the next step, cyan; "EMPTY   NEXT IN 0:18" in red at 0 charges)
//!
//! The numbers are the player's live stats, perks included. The heal over time lasts 10 s (Items.BonesMcCoy70Duration) or
//! 6 s x CyberwareDurationBuff (Items.BloodPumpBuffDuration); how that buff combines is read from TweakDB, not measured.
//!
//! The panel sits on a canvas layer of its own in the HUD layer's virtual window, placed every frame at the screen point
//! of its world point and lifted to that depth, as the NightCoop markers are (world_markers.rs). A Blood Pump is held
//! only where the grip does not heal at once; with nothing in the hand to sit beside, its panel floats ahead of the view.
use super::belt::{f3, f4, native, player, qrot, V3};
use super::lobby_ink::{self as ink, margin, set_text, v2, visible, C3};
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_ink;
use super::menu_rt::{id, so};
use super::vr_healing::Held;
use crate::script_call::{enum_value, Value};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

const ICONS: &str = "base\\gameplay\\gui\\common\\input\\icons_durango.inkatlas";
const LAYER_NAME: &str = "VRHealingPanel_layer";

// The layout, HUD canvas units before SCALE.
const W: f64 = 540.0;
const H: f64 = 196.0;
const RIGHT_W: f64 = 200.0;
const RIGHT_PAD: f64 = 36.0;
const ROW_NAME: f64 = 20.0;
const ROW_HEAL: f64 = 62.0;
const ROW_HEAL2: f64 = 96.0;
const ROW_HINT: f64 = 136.0;
const PAD: f64 = 26.0;
/// The panel's scale at the hand.
const SCALE: f64 = 0.5;
/// The shape drawn at 1/2 size and scaled up: a thicker line and a bigger notch.
const SHAPE_SCALE: f64 = 2.0;
/// Metres beside the palm, along the view's level right or left.
const GAP: f64 = 0.12;
/// A held Blood Pump's panel: this far ahead of the eyes along the level heading, this far up (negative: below), and
/// this scale.
const PUMP_AHEAD: f64 = 0.45;
const PUMP_UP: f64 = -0.15;
const PUMP_SCALE: f64 = 0.7;
/// Screen units (1 = the view's edge): shown within, hidden beyond.
const SHOW_WITHIN: f32 = 1.1;
const HIDE_BEYOND: f32 = 1.2;

const INJECTOR_SECONDS: f64 = 10.0;
const PUMP_SECONDS: f64 = 6.0;
/// Seconds between reads of the game's numbers.
const READ_EVERY: f64 = 0.25;
/// Seconds between checks that the HUD window is still the one the panel was built in.
const WINDOW_EVERY: f64 = 2.0;

// Names and actions cyan, information red.
const RED: C3 = [1.0, 0.38, 0.33];
const CYAN: C3 = [0.37, 0.96, 1.0];
const FILL: C3 = [0.03, 0.10, 0.12];

// ---------------------------------------------------------------- the game's numbers

/// The healing numbers the panel shows, read every READ_EVERY seconds.
#[derive(Clone, Default)]
struct Data {
    item: u64,
    charges: Option<f64>,
    most: Option<f64>,
    to_next: Option<f64>,
    inhaler_heal: f64,
    injector_heal: f64,
    over_time: f64,
    duration_buff: f64,
}

/// Whole charges the pool holds at most: max points / points per charge.
fn most_charges(max_points: f64, cost: f64) -> Option<f64> {
    (cost > 0.0 && max_points > 0.0).then(|| (max_points / cost).round())
}

/// Seconds to the next charge: the points still missing from the current charge over the refill rate.
fn seconds_to_next(points: f64, cost: f64, rate: f64, full: bool) -> Option<f64> {
    (!full && cost > 0.0 && rate > 0.0).then(|| (cost - points.rem_euclid(cost)) / rate)
}

fn stat(stats: &Handle, eid: &[u64; 2], ty: &str) -> f64 {
    let Some(v) = enum_value("gamedataStatType", ty) else { return 0.0 };
    ink::get::<f32>(stats, "GetStatValue", &[Value::Ptr(eid.as_ptr().cast()), Value::U64(v as u64)]).map_or(0.0, f64::from)
}

fn read(pl: &Handle) -> Data {
    let eid = [ink::get::<u64>(pl, "GetEntityID", &[]).unwrap_or(0), 0];
    let (pools, stats) = (super::game_system("GetStatPoolsSystem"), super::game_system("GetStatsSystem"));
    let pool_ty = enum_value("gamedataStatPoolType", "HealingItemsCharges").unwrap_or(0) as u64;
    let points = ink::get::<f32>(&pools, "GetStatPoolValue", &[Value::Ptr(eid.as_ptr().cast()), Value::U64(pool_ty), Value::Bool(false)]).map(f64::from);
    let max = ink::get::<f32>(&pools, "GetStatPoolMaxPointValue", &[Value::Ptr(eid.as_ptr().cast()), Value::U64(pool_ty)]).map(f64::from);
    let cost = rt::num(pl, "GetHealingItemUseCost", &[]).unwrap_or(0.0);
    let full = rt::call(pl, "HealingItemChargesAreOnMax", &[]).is_some_and(|o| Val::of(&o).bool());
    let rate = stat(&stats, &eid, "HealingItemsChargesRegenRate");
    Data {
        item: super::vr_healing::equipped_item(pl).unwrap_or(0),
        charges: rt::num(pl, "GetHealingItemCharges", &[]),
        most: max.and_then(|mx| most_charges(mx, cost)),
        to_next: points.and_then(|p| seconds_to_next(p, cost, rate, full)),
        inhaler_heal: stat(&stats, &eid, "InhalerBaseHealing"),
        injector_heal: stat(&stats, &eid, "InjectorBaseHealing"),
        over_time: stat(&stats, &eid, "InjectorBaseOverTheTimeHealing"),
        duration_buff: stat(&stats, &eid, "CyberwareDurationBuff"),
    }
}

/// The item's name in the game's language, upper case; its record name when it has none.
fn display_name(item: u64) -> String {
    let rec = so("TweakDBInterface", "GetItemRecord", &[A::Name(item)]);
    let name = if rec.is_null() {
        String::new()
    } else {
        let key = id(&rec, "DisplayName", &[]);
        rt::global_call("GetLocalizedItemNameByCName", &[A::Name(key)]).map(|o| Val::of(&o).text()).unwrap_or_default()
    };
    let name = if name.trim().is_empty() { super::belt::record_name(item).unwrap_or_default() } else { name };
    name.to_uppercase()
}

// ---------------------------------------------------------------- the words

/// Seconds as m:ss, rounded up.
fn clock(sec: f64) -> String {
    let s = sec.max(0.0).ceil() as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The two heal lines: the instant heal, and the heal over time ("" when there is none).
fn heal_lines(kind: &str, d: &Data) -> (String, String) {
    let n = |x: f64| (x + 0.5).floor() as i64;
    let (instant, seconds) = match kind {
        "inhaler" => return (format!("+{} HEALTH", n(d.inhaler_heal)), String::new()),
        "injector" => (d.injector_heal, INJECTOR_SECONDS),
        _ => (d.inhaler_heal, PUMP_SECONDS * if d.duration_buff > 0.0 { d.duration_buff } else { 1.0 }),
    };
    let per_sec = n(d.over_time);
    let first = format!("+{} HEALTH", n(instant));
    if per_sec <= 0 {
        return (first, String::new());
    }
    (first, format!("+{per_sec}/S FOR {} S", n(seconds)))
}

/// The next step: its words, the trigger icon's atlas part (None: no icon), and whether it is the red "empty" line.
fn hint(h: &Held, charges: Option<f64>, to_next: Option<f64>) -> (String, Option<&'static str>, bool) {
    if charges.is_some_and(|c| c <= 0.0) {
        let text = to_next.map_or_else(|| "EMPTY".to_string(), |t| format!("EMPTY   NEXT IN {}", clock(t)));
        return (text, None, true);
    }
    let trigger = if h.side == 1 { "right_trigger" } else { "left_trigger" };
    let (text, part) = match h.kind {
        "inhaler" if h.primed => ("INHALE", Some(trigger)),
        "inhaler" => ("BRING IT TO YOUR MOUTH", None),
        "injector" if !h.primed => ("PRIME", Some(trigger)),
        "injector" if h.need_clear => ("PULL AWAY, THEN JAB", None),
        "injector" => ("JAB INTO YOUR BODY", None),
        "blood_pump" => ("PUMP", Some(trigger)),
        _ => ("", None),
    };
    (text.to_string(), part, false)
}

// ---------------------------------------------------------------- where

/// `palm` moved `gap` metres sideways along the level line across the view from `eye` to it: towards the view's right
/// for `side` +1, its left for -1. Too close to the eye to have a direction: left in place.
fn beside(palm: V3, eye: V3, gap: f64, side: f64) -> V3 {
    let (dx, dy) = (palm[0] - eye[0], palm[1] - eye[1]);
    let flat = (dx * dx + dy * dy).sqrt();
    if flat < 0.05 {
        return palm;
    }
    let m = gap * side;
    [palm[0] + dy / flat * m, palm[1] - dx / flat * m, palm[2]]
}

/// `dist` metres ahead of `eye` along the level part of `forward`, and `up` metres up; the eye itself when looking
/// straight up or down.
fn ahead(eye: V3, forward: V3, dist: f64, up: f64) -> V3 {
    let flat = (forward[0] * forward[0] + forward[1] * forward[1]).sqrt();
    if flat < 0.05 {
        return [eye[0], eye[1], eye[2] + up];
    }
    [eye[0] + forward[0] / flat * dist, eye[1] + forward[1] / flat * dist, eye[2] + up]
}

/// The inside of hand `side` (towards the other hand) on the view's right/left axis: right of a left hand (+1), left of
/// a right hand (-1).
fn inside_of(side: usize) -> f64 {
    if side == 1 {
        -1.0
    } else {
        1.0
    }
}

fn world_v4(name: &str, args: &[Value]) -> Option<V3> {
    let p = native::<[f32; 4]>(name, args)?;
    (p[3] >= 0.5).then(|| f3(p))
}

/// The panel's world point, its anchor point's x (0 grows right, 1 grows left, 0.5 centred) and scale.
fn where_for(h: &Held) -> Option<(V3, f64, f64)> {
    let eye = world_v4("VRViewWorldPos", &[])?;
    if h.kind == "blood_pump" {
        let q = native::<[f32; 4]>("VRViewWorldRot", &[])?;
        let forward = qrot(f4(q), [0.0, 1.0, 0.0]);
        return Some((ahead(eye, forward, PUMP_AHEAD, PUMP_UP), 0.5, PUMP_SCALE));
    }
    let palm = world_v4("VRPalmWorldPos", &[Value::Int32(h.side as i32)])?;
    let side = inside_of(h.side);
    Some((beside(palm, eye, GAP, side), if side > 0.0 { 0.0 } else { 1.0 }, SCALE))
}

// ---------------------------------------------------------------- the widgets

fn enum_arg(w: &Handle, setter: &str, ty: &str, member: &str) {
    if let Some(v) = enum_value(ty, member) {
        ink::call(w, setter, &[Value::U64(v as u64)]);
    }
}
/// A new widget of `class` put in `parent`; not interactive.
fn new_widget(class: &str, parent: &Handle) -> Handle {
    let w = ink::new(class);
    ink::call(&w, "SetInteractive", &[Value::Bool(false)]);
    ink::reparent(&w, parent);
    w
}
fn top_left(w: &Handle, x: f64, y: f64) {
    enum_arg(w, "SetAnchor", "inkEAnchor", "TopLeft");
    margin(w, x, y, 0.0, 0.0);
}
/// A text in the game language's font, else raj in `style`.
fn text(parent: &Handle, size: i32, colour: C3, style: &str) -> Handle {
    let t = new_widget("inkTextWidget", parent);
    match menu_ink::foreign(&ink::language()) {
        Some((family, bold, _)) => ink::set_font(&t, &family, bold),
        None => ink::set_font(&t, ink::FONT, style),
    }
    ink::call(&t, "SetFontSize", &[Value::Int32(size)]);
    ink::tint(&t, colour);
    t
}
/// The game's panel shape, nine-sliced over the whole panel.
fn shape(parent: &Handle, part: &str, colour: C3, opacity: f64) {
    let q = menu_ink::slice(parent, 0.0, 0.0, W / SHAPE_SCALE, H / SHAPE_SCALE, menu_ink::ATLAS_SHAPES, part, Some(colour), opacity);
    ink::call(&q, "SetFitToContent", &[Value::Bool(false)]);
    v2(&q, "SetRenderTransformPivot", 0.0, 0.0);
    v2(&q, "SetScale", SHAPE_SCALE, SHAPE_SCALE);
}

struct Widgets {
    window: Handle,
    layer: Handle,
    root: Handle,
    name: Handle,
    count: Handle,
    most: Handle,
    next: Handle,
    heal: Handle,
    heal2: Handle,
    icon: Handle,
    hint: Handle,
}

/// The HUD layer's own virtual window. Not the top of some HUD controller's root: the game draws some HUD entries
/// (the weapon readout) into windows of their own, where a canvas is cropped away and not lifted.
fn hud_window() -> Handle {
    ink::child(&crate::engine_objects::layer_wrapper(CName::hashed("inkHUDLayer").0), "GetVirtualWindow", &[])
}

/// The panel built in the HUD window: a layer of ours beside the HUD's Root (an older one of ours removed first).
fn build() -> Option<Widgets> {
    let window = hud_window();
    if window.is_null() {
        return None;
    }
    let layer_name = CName::hashed(LAYER_NAME).0;
    for k in (0..ink::get::<i32>(&window, "GetNumChildren", &[]).unwrap_or(0)).rev() {
        let old = ink::child(&window, "GetWidgetByIndex", &[Value::Int32(k)]);
        if ink::get::<u64>(&old, "GetName", &[]) == Some(layer_name) {
            ink::call(&window, "RemoveChild", &[Value::Handle(&old)]);
        }
    }
    let layer = new_widget("inkCanvasWidget", &window);
    if layer.is_null() {
        return None;
    }
    ink::call(&layer, "SetName", &[Value::U64(layer_name)]);
    enum_arg(&layer, "SetAnchor", "inkEAnchor", "Fill");

    let root = new_widget("inkCanvasWidget", &layer);
    enum_arg(&root, "SetAnchor", "inkEAnchor", "TopLeft");
    v2(&root, "SetSize", W, H);
    v2(&root, "SetScale", SCALE, SCALE);
    visible(&root, false);

    shape(&root, "tooltip_side_bg", FILL, 0.85);
    shape(&root, "tooltip_side_fg", RED, 1.0);

    // LEFT COLUMN: the name, the heal (instant, then over time), the next step.
    let name = text(&root, 34, CYAN, "Semi-Bold");
    top_left(&name, PAD, ROW_NAME);
    let heal = text(&root, 30, RED, "Medium");
    top_left(&heal, PAD, ROW_HEAL);
    let heal2 = text(&root, 30, RED, "Medium");
    top_left(&heal2, PAD, ROW_HEAL2);

    // RIGHT COLUMN: a fixed-width vertical panel, its rows right-aligned and packed tight (negative top margins: the
    // font's line boxes are taller than the letters) so the timer ends above the notched corner.
    let column = new_widget("inkVerticalPanelWidget", &root);
    top_left(&column, W - RIGHT_PAD - RIGHT_W, 10.0);
    ink::call(&column, "SetFitToContent", &[Value::Bool(false)]);
    v2(&column, "SetSize", RIGHT_W, H - 20.0);
    let row = new_widget("inkHorizontalPanelWidget", &column);
    ink::call(&row, "SetFitToContent", &[Value::Bool(true)]);
    enum_arg(&row, "SetHAlign", "inkEHorizontalAlign", "Right");
    let count = text(&row, 72, CYAN, "Semi-Bold");
    // "/3" on the count's baseline, so it reads "3/3".
    let most = text(&row, 40, RED, "Medium");
    enum_arg(&most, "SetVAlign", "inkEVerticalAlign", "Bottom");
    margin(&most, 6.0, 0.0, 0.0, 7.0);
    let label = text(&column, 24, RED, "Medium");
    ink::opacity(&label, 0.55);
    enum_arg(&label, "SetHAlign", "inkEHorizontalAlign", "Right");
    margin(&label, 0.0, -8.0, 0.0, 0.0);
    set_text(&label, "CHARGES");
    let next = text(&column, 26, RED, "Medium");
    enum_arg(&next, "SetHAlign", "inkEHorizontalAlign", "Right");
    margin(&next, 0.0, -4.0, 0.0, 0.0);

    // The next step (left column, bottom): the game's trigger icon (when the step is a trigger) and a word or two.
    let hint_row = new_widget("inkHorizontalPanelWidget", &root);
    top_left(&hint_row, PAD, ROW_HINT);
    ink::call(&hint_row, "SetFitToContent", &[Value::Bool(true)]);
    let icon = new_widget("inkImageWidget", &hint_row);
    ink::set_atlas(&icon, ICONS, "left_trigger");
    ink::call(&icon, "SetFitToContent", &[Value::Bool(false)]);
    v2(&icon, "SetSize", 40.0, 40.0);
    enum_arg(&icon, "SetVAlign", "inkEVerticalAlign", "Center");
    ink::tint(&icon, CYAN);
    let hint = text(&hint_row, 30, CYAN, "Semi-Bold");
    enum_arg(&hint, "SetVAlign", "inkEVerticalAlign", "Center");
    margin(&hint, 10.0, 0.0, 0.0, 0.0);

    log!("[VRHeal] panel built in the HUD window\n");
    Some(Widgets { window, layer, root, name, count, most, next, heal, heal2, icon, hint })
}

// ---------------------------------------------------------------- per frame

#[derive(Default)]
struct State {
    time: f64,
    widgets: Option<Widgets>,
    /// The next look at the HUD window: is it still the one the panel was built in, or is there one to build in.
    window_at: f64,
    read_at: f64,
    data: Data,
    shown_item: u64,
    shown: bool,
    last_why: &'static str,
    last_hint: String,
    /// The step the words were last written for (none after a new build).
    last_held: Option<Held>,
}
// SAFETY: the handles are made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn hide(s: &mut State, why: &'static str) {
    if let Some(w) = s.widgets.as_ref().filter(|_| s.shown) {
        visible(&w.root, false);
        let off = [0.0f32, 0.0, 0.0, -1.0];
        native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w.root), Value::Ptr(off.as_ptr().cast())]);
    }
    s.shown = false;
    if why != s.last_why {
        s.last_why = why;
        log!("[VRHeal] panel hidden: {why}\n");
    }
}

pub(super) fn tick(dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if cvr_settings::lc!(xrVrHealingPanel) == 0 {
        if let Some(s) = g.as_mut() {
            hide(s, "off in the settings");
        }
        return;
    }
    let s = g.get_or_insert_with(State::default);
    s.time += f64::from(dt).clamp(0.0, 0.25);

    let Some(held) = super::vr_healing::held() else {
        hide(s, "nothing held");
        return;
    };
    let pl = player();
    if pl.is_null() {
        hide(s, "no player");
        return;
    }

    // Built once per HUD window; a new window (a save loaded, the HUD rebuilt) builds it again.
    if s.time >= s.window_at {
        s.window_at = s.time + WINDOW_EVERY;
        let now = hud_window();
        if s.widgets.as_ref().is_none_or(|w| w.window.instance != now.instance) {
            s.widgets = build();
            s.shown = false;
            s.shown_item = 0;
            s.last_held = None;
        }
    }
    if s.widgets.is_none() {
        hide(s, "no HUD window yet");
        return;
    }

    // The words change only with the game's numbers (read every READ_EVERY s) or the step; the place every frame.
    let mut fresh = s.last_held != Some(held);
    if s.time >= s.read_at {
        s.read_at = s.time + READ_EVERY;
        s.data = read(&pl);
        fresh = true;
    }
    if fresh {
        s.last_held = Some(held);
        texts(s, &held);
    }
    place(s, &held);
}

/// The panel's words from the last read and the step.
fn texts(s: &mut State, held: &Held) {
    let d = s.data.clone();
    let Some(w) = s.widgets.as_ref() else { return };

    if d.item != 0 && d.item != s.shown_item {
        s.shown_item = d.item;
        set_text(&w.name, &display_name(d.item));
    }
    let empty = d.charges.is_some_and(|c| c <= 0.0);
    set_text(&w.count, &d.charges.map_or_else(|| "?".to_string(), |c| format!("{}", c.max(0.0) as i64)));
    ink::tint(&w.count, if empty { RED } else { CYAN });
    set_text(&w.most, &d.most.map_or_else(String::new, |mx| format!("/{}", mx as i64)));
    // At 0 charges the red hint line says "EMPTY   NEXT IN m:ss", so the column doesn't repeat it.
    set_text(&w.next, &d.to_next.filter(|_| !empty).map_or_else(String::new, |t| format!("NEXT {}", clock(t))));
    let (instant, over_time) = heal_lines(held.kind, &d);
    set_text(&w.heal, &instant);
    set_text(&w.heal2, &over_time);
    let (words, part, red) = hint(held, d.charges, d.to_next);
    set_text(&w.hint, &words);
    ink::tint(&w.hint, if red { RED } else { CYAN });
    if let Some(part) = part {
        ink::call(&w.icon, "SetTexturePart", &[Value::U64(CName::hashed(part).0)]);
    }
    visible(&w.icon, part.is_some());
    // The clock ticking isn't a new step.
    let key: String = words.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
    if key != s.last_hint {
        log!("[VRHeal] panel step: {}{words} | {instant} {over_time}\n", part.map_or(String::new(), |p| format!("[{p}] ")));
        s.last_hint = key;
    }
}

/// The panel placed beside the hand (or ahead of the view for a held Blood Pump), or hidden when off the view.
fn place(s: &mut State, held: &Held) {
    let Some((point, edge, scale)) = where_for(held) else {
        hide(s, "no hand or view position");
        return;
    };
    let world = [point[0] as f32, point[1] as f32, point[2] as f32, 1.0];
    let p = native::<[f32; 4]>("VRWorldMarkerScreenPoint", &[Value::Ptr(world.as_ptr().cast())]).unwrap_or([0.0; 4]);
    let limit = if s.shown { HIDE_BEYOND } else { SHOW_WITHIN };
    if p[3] < 0.5 || p[0].abs() > limit || p[1].abs() > limit {
        hide(s, "out of view");
        return;
    }
    let Some(w) = s.widgets.as_ref() else { return };
    // The screen point's grid is the layer's laid-out size (GetChildSize; a Fill layer's own GetSize is 0).
    let grid = rt::call(&w.window, "GetChildSize", &[A::H(&w.layer)])
        // SAFETY: a Vector2 result.
        .map(|o| unsafe { *(o.as_ptr() as *const [f32; 2]) })
        .unwrap_or([0.0; 2]);
    if grid[0] < 1.0 {
        hide(s, "no grid size yet");
        return;
    }
    v2(&w.root, "SetAnchorPoint", edge, 0.5);
    v2(&w.root, "SetRenderTransformPivot", edge, 0.5);
    v2(&w.root, "SetScale", scale, scale);
    margin(&w.root, f64::from((p[0] + 1.0) * 0.5 * grid[0]), f64::from((p[1] + 1.0) * 0.5 * grid[1]), 0.0, 0.0);
    visible(&w.root, true);
    native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w.root), Value::Ptr(world.as_ptr().cast())]);
    if !s.shown {
        s.shown = true;
        s.last_why = "";
        log!("[VRHeal] panel shown ({}, hand {}): screen {:.2}, {:.2}\n", held.kind, held.side, p[0], p[1]);
    }
}

/// Save load or exit: the widgets' handles dropped (the HUD goes with the world); built again in the next HUD.
pub(super) fn detach() {
    *STATE.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(kind: &'static str, primed: bool, need_clear: bool) -> Held {
        Held { kind, side: 0, primed, need_clear }
    }

    #[test]
    fn clock_rounds_up_to_whole_seconds() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(17.2), "0:18");
        assert_eq!(clock(60.0), "1:00");
        assert_eq!(clock(125.01), "2:06");
        assert_eq!(clock(-3.0), "0:00");
    }

    #[test]
    fn charges_and_next_charge_from_the_pool() {
        // 3 charges of 28 points
        assert_eq!(most_charges(84.0, 28.0), Some(3.0));
        assert_eq!(most_charges(84.0, 0.0), None);
        // 10 points into the next charge at 1 point/s: 18 s to go
        assert_eq!(seconds_to_next(66.0, 28.0, 1.0, false), Some(18.0));
        assert_eq!(seconds_to_next(84.0, 28.0, 1.0, true), None);
        assert_eq!(seconds_to_next(66.0, 28.0, 0.0, false), None);
    }

    #[test]
    fn heal_lines_per_item() {
        let d = Data { inhaler_heal: 40.4, injector_heal: 79.6, over_time: 16.6, duration_buff: 1.5, ..Data::default() };
        assert_eq!(heal_lines("inhaler", &d), ("+40 HEALTH".to_string(), String::new()));
        assert_eq!(heal_lines("injector", &d), ("+80 HEALTH".to_string(), "+17/S FOR 10 S".to_string()));
        assert_eq!(heal_lines("blood_pump", &d), ("+40 HEALTH".to_string(), "+17/S FOR 9 S".to_string()));
        // no duration buff: the plain 6 s; no over-time stat: no second line
        let plain = Data { duration_buff: 0.0, ..d.clone() };
        assert_eq!(heal_lines("blood_pump", &plain).1, "+17/S FOR 6 S");
        let none = Data { over_time: 0.0, ..d };
        assert_eq!(heal_lines("injector", &none).1, "");
    }

    #[test]
    fn hints_follow_the_gestures() {
        assert_eq!(hint(&held("inhaler", false, false), Some(2.0), None), ("BRING IT TO YOUR MOUTH".into(), None, false));
        assert_eq!(hint(&held("inhaler", true, false), Some(2.0), None), ("INHALE".into(), Some("left_trigger"), false));
        assert_eq!(hint(&held("injector", false, false), Some(2.0), None), ("PRIME".into(), Some("left_trigger"), false));
        assert_eq!(hint(&held("injector", true, true), Some(2.0), None), ("PULL AWAY, THEN JAB".into(), None, false));
        assert_eq!(hint(&held("injector", true, false), Some(2.0), None), ("JAB INTO YOUR BODY".into(), None, false));
        assert_eq!(hint(&held("blood_pump", false, false), Some(2.0), None), ("PUMP".into(), Some("left_trigger"), false));
        // the right hand's trigger icon
        let right = Held { side: 1, ..held("inhaler", true, false) };
        assert_eq!(hint(&right, Some(1.0), None).1, Some("right_trigger"));
        // empty: the red line, with the time when it is known
        assert_eq!(hint(&held("injector", true, false), Some(0.0), Some(17.2)), ("EMPTY   NEXT IN 0:18".into(), None, true));
        assert_eq!(hint(&held("inhaler", false, false), Some(0.0), None), ("EMPTY".into(), None, true));
    }

    #[test]
    fn beside_moves_across_the_view_and_ahead_along_it() {
        // Looking along +Y from the origin at a palm 0.5 m ahead: the view's right is +X.
        let eye = [0.0, 0.0, 1.6];
        let palm = [0.0, 0.5, 1.2];
        let right = beside(palm, eye, 0.12, 1.0);
        assert!((right[0] - 0.12).abs() < 1e-12 && (right[1] - 0.5).abs() < 1e-12 && right[2] == 1.2);
        let left = beside(palm, eye, 0.12, -1.0);
        assert!((left[0] + 0.12).abs() < 1e-12);
        // a palm right under the eye: no direction, left in place
        assert_eq!(beside([0.01, 0.01, 1.0], eye, 0.12, 1.0), [0.01, 0.01, 1.0]);
        // the inside of a left hand is to its right, of a right hand to its left
        assert_eq!(inside_of(0), 1.0);
        assert_eq!(inside_of(1), -1.0);
        // ahead: along the level heading, whatever the pitch
        let a = ahead(eye, [0.0, 0.6, -0.8], 0.45, -0.15);
        assert!((a[1] - 0.45).abs() < 1e-12 && a[0].abs() < 1e-12 && (a[2] - 1.45).abs() < 1e-12);
        let down = ahead(eye, [0.0, 0.0, -1.0], 0.45, -0.15);
        assert!(down[0] == 0.0 && down[1] == 0.0 && (down[2] - 1.45).abs() < 1e-12);
    }
}
