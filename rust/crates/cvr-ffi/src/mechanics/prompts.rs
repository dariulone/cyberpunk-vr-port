//! Prompts at their objects (xr_prompts_at_objects, on by default): the game's own interaction prompt -- "Talk", "Open",
//! "Get in", "Use", "Pick up", with the game's icons, hold ring and wording, interactionWidgetGameController's root
//! widget -- is taken off the interaction panel and hangs at the thing it belongs to, as the port's world markers hang
//! (pinned with cvr_render::world_markers::anchor_widget). It is borrowed, not redrawn: the game keeps filling it
//! wherever it is. The numbers and their tests are in cvr_body::prompt_math; they were tuned in the headset with a
//! redscript mod that did the same.
//!
//! WHOSE PROMPT: the game sends an object an InteractionActivationEvent when one of its interaction layers becomes
//! available to the player (and when it stops). Those are recorded (OnInteractionActivated, After, on people, vehicles
//! -- through their VehicleComponent --, devices, loot and containers), except the layers that never show a prompt
//! (the "within 35 m" and hint layers). The prompt's owner is the recorded object whose display name is the prompt's
//! title (UIInteractions.InteractionChoiceHub); several: the one nearest the middle of the view. None: the prompt
//! stays on the panel.
//!
//! WHERE: a person's beside the head (the prompt's left edge 0.25 m to the head's right as you see it, at most 0.3 of
//! their distance, so the face stays clear; pinned at that spot and the same size to the eye wherever it is in the view,
//! and on the panel when it is out of view), the chest or the hips when the head is out of view; a car's at the game's
//! own UI spot for the seat (trunk, hood) that offers it, a door's lowered to its window; a bike's above it; anything
//! else just above its interaction
//! spot (the UI slot UI_Interaction), 1 m above its origin without one. In view or (all but people) up to 1.5 of the
//! view's half-size out it stays there, drawn at most 0.8 from the view's middle (held at the edge on its object's
//! side); further out it goes back to the panel. Given back for that (or its owner lost), it returns only after its object has been placeable
//! for 0.15 s without a break, so it can't flicker between the panel and the object. Timed prompts move too.
//!
//! THE SAME FRAME: interactionWidgetGameController.OnUpdateInteraction and OnItemSpawned are where the game shows its
//! prompt; the decision runs right after them, so a new prompt is moved before it is ever drawn on the panel. When it
//! can't be decided there (the owner's activation not here yet, our canvas not laid out) the prompt is kept
//! see-through -- opacity, not visibility: the game sets its visibility itself -- until it is, at most 0.25 s (a prompt
//! whose wait ran out is not veiled again).
//!
//! BACK HOME: the prompt goes back to the same parent, before the sibling that was right after it (found again by its
//! name), else after the one that was right before it, else at its old place; with its anchor, anchor point, margin and
//! alignment. Other widgets of the same parent (the loot list) may be out at the same time and come back in any order.
//! It goes back when the prompt ends, its owner can't be found, it is out of view, the setting is off, the prompt HUD
//! goes away (OnUninitialize) or the session ends.
//!
//! The prompt's holder sits on a full-screen canvas of ours on the HUD LAYER's own window (inkHUDLayer's virtual
//! window): the port lifts into the world only widgets under the HUD layer; a canvas in the interaction hub's own window
//! is drawn as part of the hub's one picture and never lifted.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_call::Value;
use crate::script_hooks::{Call, HookFn, Kind};
use cvr_body::prompt_math as m;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use red4ext_abi::rtti::{Class, IType};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

const CONTROLLER: &str = "interactionWidgetGameController";
const ACTIVATED: &str = "OnInteractionActivated";
/// Our canvas on the HUD layer's window, and the holder on it.
const LAYER: &str = "VRPrompts_layer";
const HOLDER: &str = "VRPrompts_holder";

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 9] = [
    ("ScriptedPuppet", ACTIVATED, Kind::After, activated),
    ("VehicleComponent", ACTIVATED, Kind::After, vehicle_activated),
    ("InteractiveDevice", ACTIVATED, Kind::After, activated),
    ("gameLootObject", ACTIVATED, Kind::After, activated),
    ("gameContainerObjectBase", ACTIVATED, Kind::After, activated),
    (CONTROLLER, "OnInitialize", Kind::After, controller_ready),
    (CONTROLLER, "OnUpdateInteraction", Kind::After, game_showed),
    (CONTROLLER, "OnItemSpawned", Kind::After, game_showed),
    (CONTROLLER, "OnUninitialize", Kind::Before, on_uninitialize),
];

/// xr_prompts_at_objects: 1 at the object (default), 0 on the panel.
fn on() -> bool {
    cvr_settings::lc!(xrPromptsAtObjects) != 0
}
fn same(a: &WeakHandle, b: &Handle) -> bool {
    !b.is_null() && a.alive_instance() == b.instance
}
fn hash(name: &str) -> u64 {
    CName::hashed(name).0
}

// ---------------------------------------------------------------- who has a layer on for the player
/// An object with an interaction layer on for the player that can show a prompt.
struct Active {
    who: WeakHandle,
    tag: u64,
}
struct ActiveList(Vec<Active>);
// SAFETY: the game thread's alone (the objects' event callbacks and the mechanics' frame).
unsafe impl Send for ActiveList {}
/// Its own lock, held only to change or copy the list (never across a script call), so an activation is never lost.
static ACTIVE: Mutex<ActiveList> = Mutex::new(ActiveList(Vec::new()));

fn no_prompt(tag: u64) -> bool {
    static HASHES: OnceLock<Vec<u64>> = OnceLock::new();
    HASHES.get_or_init(|| m::NO_PROMPT_LAYERS.iter().map(|t| hash(t)).collect()).contains(&tag)
}
/// EIET_activate's value (the event's eventType), read once; the engine's 0 if the enum can't be found.
fn activate_value() -> f64 {
    static VALUE: OnceLock<f64> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let v = crate::script_call::enum_value("gameinteractionsEInteractionEventType", "EIET_activate")
            .or_else(|| crate::script_call::enum_value("EInteractionEventType", "EIET_activate"));
        if v.is_none() {
            cvr_host::log!("[prompts] the interaction event type enum was not found: EIET_activate taken as 0\n");
        }
        v.unwrap_or(0) as f64
    })
}
fn player() -> Handle {
    let mut p = Handle::null();
    // SAFETY: GetPlayer(GameInstance) into a handle of ours.
    unsafe { crate::anim_lookup::get_player(&mut p) };
    p
}
/// An InteractionActivationEvent for `who` (argument 0): its layer recorded or dropped when the player is the
/// activator. The layer first: most events nearby are on no-prompt layers.
fn report(who: &Handle, call: &Call) {
    if who.is_null() {
        return;
    }
    let evt = call.arg_handle(0);
    let Some(layer) = rt::field(&evt, "layerData") else { return };
    let tag = layer.f("tag").map_or(0, |v| v.name_hash());
    if tag == 0 || no_prompt(tag) {
        return;
    }
    let activator = rt::field(&evt, "activator").map_or_else(Handle::null, |v| v.handle());
    let pl = player();
    if activator.is_null() || pl.is_null() || activator.instance != pl.instance {
        return;
    }
    let on = rt::field(&evt, "eventType").and_then(|v| v.num()).is_some_and(|v| v == activate_value());
    let mut list = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
    list.0.retain(|a| {
        let alive = a.who.alive_instance();
        !alive.is_null() && !(alive == who.instance && a.tag == tag)
    });
    if on {
        list.0.push(Active { who: WeakHandle::from_handle(who), tag });
    }
}
fn activated(call: &mut Call) {
    report(&call.this(), call);
}
/// Vehicles take their interaction events in their VehicleComponent: the vehicle is the owner.
fn vehicle_activated(call: &mut Call) {
    let vehicle = rt::obj(&call.this(), "GetVehicle", &[]);
    report(&vehicle, call);
}
/// The list now, held strongly for the frame (the dead ones dropped).
fn active_now() -> Vec<(Handle, u64)> {
    let mut list = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
    list.0.retain(|a| !a.who.alive_instance().is_null());
    list.0.iter().map(|a| (a.who.lock(), a.tag)).filter(|(h, _)| !h.is_null()).collect()
}

// ---------------------------------------------------------------- the state
/// The prompt widget, borrowed: where it lived, to put it back (read when it is taken).
struct Borrowed {
    widget: WeakHandle,
    home: WeakHandle,
    index: i32,
    /// The names of its neighbours in its home (0: none, or no usable name).
    next: u64,
    prev: u64,
    margin: [f32; 4],
    anchor: f64,
    anchor_point: [f32; 2],
    h_align: f64,
    v_align: f64,
    moved: bool,
}
/// The prompt kept see-through while the decision waits, with its opacity before.
#[derive(Default)]
struct Veil {
    widget: WeakHandle,
    before: f32,
    on: bool,
    since: f64,
    frames: u32,
}
/// What a prompt's owner is.
#[derive(Clone, Copy, PartialEq)]
enum What {
    Person,
    Vehicle { bike: bool },
    Object(m::Kind),
}
/// An owner's name and kind, asked once per prompt.
struct Owner {
    who: WeakHandle,
    name: String,
    what: What,
}
/// What the decision was, logged when it changes.
#[derive(Clone, Copy, PartialEq, Default)]
struct Report {
    text: &'static str,
    part: &'static str,
    edged: bool,
}
#[derive(Default)]
struct State {
    /// The prompt HUD's controller and its root, the prompt.
    controller: WeakHandle,
    prompt: Option<Borrowed>,
    /// The HUD layer's window our canvas is on, the canvas, the holder on it.
    window: WeakHandle,
    layer: WeakHandle,
    holder: WeakHandle,
    /// The holder's anchor point as last set: beside a person (left middle) or above a thing (bottom centre).
    beside: Option<bool>,
    /// The holder's scale over the prompt's own, as last set (0: no holder yet).
    grow: f32,
    /// The prompt on offer (its hub id) and its title in the player's language.
    hub: Option<i32>,
    raw_title: String,
    title: String,
    /// The owners' names and kinds for this prompt.
    owners: Vec<Owner>,
    switch: m::Switch,
    /// Not decided this frame (the owner, the widget or our canvas not there yet): the veil may wait.
    pending: bool,
    veil: Veil,
    gave_up_hub: Option<i32>,
    shown: bool,
    report: Report,
}
// SAFETY: the game thread's alone (the prompt HUD's script callbacks and the mechanics' frame).
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The state for a hook or a release. The tick holds the lock across its script calls; a hook fired from inside one of
/// them finds it held and does nothing (std's Mutex is not re-entrant: waiting would never end).
fn hook_state() -> Option<MutexGuard<'static, Option<State>>> {
    match STATE.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

// ---------------------------------------------------------------- the game's side
/// The prompt on offer: UIInteractions.InteractionChoiceHub's id and title while it is active with choices. None when
/// the board can't be read, Some(None) without a prompt.
fn hub() -> Option<Option<(i32, String)>> {
    const D: &str = "UIInteractions";
    let def = super::boards::cached_definition(D).ok()?;
    let board = super::boards::system_board(&def).ok()?;
    if board.is_null() {
        return None;
    }
    let id = super::boards::cached_field(D, "InteractionChoiceHub").ok()?;
    let read = super::boards::variant_struct(&board, id, |data, class: &Class| {
        // SAFETY: an IType of the class kind is the Class itself (its base); types live as long as the game.
        let ty: &'static IType = unsafe { &*(class as *const Class as *const IType) };
        let hub = Val { ptr: data, ty };
        let active = hub.f("active").is_some_and(|v| v.bool());
        let choices = hub.f("choices").map_or(0, |v| v.len());
        if !active || choices == 0 {
            return Some(None);
        }
        let id = hub.f("id").and_then(|v| v.num()).unwrap_or(0.0) as i32;
        Some(Some((id, hub.f("title").map(|v| v.text()).unwrap_or_default())))
    })
    .ok()?;
    Some(read.flatten())
}
/// A game text key ("LocKey#...") in the player's language; other text as it is.
fn localized(text: &str) -> String {
    if text.starts_with("LocKey#") {
        if let Some(t) = super::lobby_spawn::global_text("GetLocalizedText", text).filter(|t| !t.is_empty()) {
            return t;
        }
    }
    text.to_string()
}
/// An object's display name in the player's language; a person without one: their record's.
fn name_of(who: &Handle, what: What) -> String {
    let name = localized(&super::menu_rt::s(who, "GetDisplayName", &[]));
    if !name.is_empty() || what != What::Person {
        return name;
    }
    let record = rt::obj(who, "GetRecord", &[]);
    let key = rt::call(&record, "DisplayName", &[]).map_or(0, |o| Val::of(&o).name_hash());
    super::menu_data::loc_name(key)
}
fn what_of(who: &Handle) -> What {
    use super::menu_rt::is_a;
    if is_a(who, "ScriptedPuppet") {
        What::Person
    } else if is_a(who, "VehicleObject") {
        What::Vehicle { bike: is_a(who, "BikeObject") }
    } else if is_a(who, "ArcadeMachine") {
        What::Object(m::Kind::Arcade)
    } else if is_a(who, "Device") && !is_a(who, "Door") {
        What::Object(m::Kind::Device)
    } else {
        What::Object(m::Kind::Other)
    }
}
/// The owner's name and kind for this prompt (asked once per prompt).
fn owner_info(s: &mut State, who: &Handle) -> (String, What) {
    if let Some(o) = s.owners.iter().find(|o| same(&o.who, who)) {
        return (o.name.clone(), o.what);
    }
    let what = what_of(who);
    let name = name_of(who, what);
    s.owners.push(Owner { who: WeakHandle::from_handle(who), name: name.clone(), what });
    (name, what)
}
fn xyz(v: [f32; 4]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}
fn origin(who: &Handle) -> [f32; 3] {
    ink::get::<[f32; 4]>(who, "GetWorldPosition", &[]).map_or([0.0; 3], xyz)
}
fn screen(p: [f32; 3]) -> [f32; 4] {
    cvr_render::world_markers::screen_point([p[0], p[1], p[2], 1.0])
}
/// The slot of that name on a slot component, in the world.
fn slot(component: &Handle, name: &str) -> Option<[f32; 3]> {
    if component.is_null() {
        return None;
    }
    crate::blade_natives::slot_frame(component.instance, hash(name)).map(|t| t.position())
}
/// Where the eye is: the game's camera (VRViewWorldPos goes stale in scenes and vehicles), else VRViewWorldPos.
fn eye() -> Option<[f32; 3]> {
    if let Ok(Some((o, _, _))) = super::view::camera_axes() {
        return Some(o.map(|v| v as f32));
    }
    super::belt::native::<[f32; 4]>("VRViewWorldPos", &[]).filter(|p| p[3] > 0.5).map(xyz)
}
/// Where `who`'s prompt hangs for its layer `tag`, and what that point is (for the log).
fn point_of(who: &Handle, what: What, tag: u64) -> ([f32; 3], &'static str) {
    let at = origin(who);
    match what {
        What::Person => {
            let slots = rt::obj(who, "GetHitRepresantationSlotComponent", &[]);
            let head = slot(&slots, "Head").unwrap_or_else(|| m::head_fallback(at));
            let (p, part) = m::body_point(at, head, screen);
            let part = match part {
                m::BodyPart::Head => "beside the head",
                m::BodyPart::Chest => "beside the chest (the head out of view)",
                m::BodyPart::Hips => "beside the hips (the head and chest out of view)",
            };
            (p, part)
        }
        What::Vehicle { bike } => {
            let layer = m::SEAT_SPOTS.iter().find(|(t, _)| hash(t) == tag).map_or("", |(t, _)| t);
            let ui = rt::obj(who, "FindComponentByName", &[A::Name(hash("UI_slots"))]);
            let (p, rule) = m::vehicle_point(bike, layer, at, |name| slot(&ui, name));
            let part = match rule {
                m::VehicleRule::Window(_) => "at a vehicle's door, at its window",
                m::VehicleRule::Spot(s) if s == m::VEHICLE_SPOT => "above a vehicle",
                m::VehicleRule::Spot(_) => "at a vehicle's trunk or hood",
                m::VehicleRule::Origin => "1 m above a vehicle's origin (no UI spots)",
            };
            (p, part)
        }
        What::Object(kind) => {
            let ui = rt::obj(who, "GetUISlotComponent", &[]);
            let (p, rule) = m::object_point(at, slot(&ui, "UI_Interaction"), kind);
            let part = match (rule, kind) {
                (m::ObjectRule::Spot, m::Kind::Arcade) => "below an arcade machine's interaction spot",
                (m::ObjectRule::Spot, m::Kind::Device) => "above a device's interaction spot",
                (m::ObjectRule::Spot, m::Kind::Other) => "above an object's interaction spot",
                (m::ObjectRule::Origin, _) => "1 m above an object's origin (no interaction spot)",
            };
            (p, part)
        }
    }
}

// ---------------------------------------------------------------- widgets
fn set_enum(w: &Handle, setter: &str, en: &str, member: &str) {
    if !w.is_null() {
        rt::call(w, setter, &[A::N(rt::enum_value(en, member))]);
    }
}
fn name_hash(w: &Handle) -> u64 {
    rt::call(w, "GetName", &[]).map_or(0, |o| Val::of(&o).name_hash())
}
fn parent(w: &Handle) -> Handle {
    rt::obj(w, "GetParentWidget", &[])
}
fn children(w: &Handle) -> i32 {
    rt::num(w, "GetNumChildren", &[]).unwrap_or(0.0) as i32
}
fn child_at(w: &Handle, i: i32) -> Handle {
    rt::obj(w, "GetWidgetByIndex", &[A::N(f64::from(i))])
}
/// The name of the child at `i`, 0 when there is none there or its name is shared with another child of `home` (it
/// could not be found again).
fn unique_name_at(home: &Handle, i: i32, n: i32) -> u64 {
    if i < 0 || i >= n {
        return 0;
    }
    let name = name_hash(&child_at(home, i));
    if name == 0 || (0..n).filter(|&k| k != i).any(|k| name_hash(&child_at(home, k)) == name) {
        return 0;
    }
    name
}
/// Where the child named so is among `home`'s children now.
fn index_of_name(home: &Handle, name: u64, n: i32) -> Option<i32> {
    if name == 0 {
        return None;
    }
    (0..n).find(|&k| name_hash(&child_at(home, k)) == name)
}
fn unpin_and_hide(w: &Handle) {
    if !w.is_null() {
        ink::visible(w, false);
        cvr_render::world_markers::anchor_widget(w, [0.0, 0.0, 0.0, -1.0]);
    }
}
/// Our canvas on the HUD layer's window (made again for a new window), and its laid-out size.
fn layer_ready(s: &mut State) -> Option<(Handle, [f32; 2])> {
    let hud = crate::engine_objects::layer_wrapper(hash("inkHUDLayer"));
    if hud.is_null() {
        return None;
    }
    let top = rt::obj(&hud, "GetVirtualWindow", &[]);
    if top.is_null() {
        return None;
    }
    let mut layer = s.layer.lock();
    if layer.is_null() || !same(&s.window, &top) {
        if moved(s) {
            give_back(s, "a new HUD window");
        }
        // one of ours left in this window from before (the HUD kept across a restart of ours) goes first
        let want = hash(LAYER);
        for k in (0..children(&top)).rev() {
            let old = child_at(&top, k);
            if !old.is_null() && name_hash(&old) == want {
                rt::call(&top, "RemoveChild", &[A::H(&old)]);
            }
        }
        layer = ink::new("inkCanvas");
        if layer.is_null() {
            return None;
        }
        rt::call(&layer, "SetName", &[A::Name(want)]);
        set_enum(&layer, "SetAnchor", "inkEAnchor", "Fill");
        rt::call(&layer, "SetInteractive", &[A::B(false)]);
        ink::reparent(&layer, &top);
        s.window = WeakHandle::from_handle(&top);
        s.layer = WeakHandle::from_handle(&layer);
        s.holder = WeakHandle::null();
        s.beside = None;
        s.shown = false;
        cvr_host::log!("[prompts] our canvas added to the HUD layer's window\n");
    }
    let grid = ink::get::<[f32; 2]>(&top, "GetChildSize", &[Value::Handle(&layer)])?;
    (grid[0] >= 1.0 && grid[1] >= 1.0).then_some((layer, grid))
}
/// The holder: a row sized to its content, at the prompt's scale, not interactive, hidden.
fn holder(s: &mut State, layer: &Handle) -> Handle {
    let h = s.holder.lock();
    if !h.is_null() {
        return h;
    }
    let h = ink::new("inkHorizontalPanel");
    if h.is_null() {
        return h;
    }
    rt::call(&h, "SetName", &[A::Name(hash(HOLDER))]);
    set_enum(&h, "SetAnchor", "inkEAnchor", "TopLeft");
    ink::v2(&h, "SetScale", f64::from(m::SCALE), f64::from(m::SCALE));
    rt::call(&h, "SetFitToContent", &[A::B(true)]);
    rt::call(&h, "SetInteractive", &[A::B(false)]);
    ink::visible(&h, false);
    ink::reparent(&h, layer);
    s.holder = WeakHandle::from_handle(&h);
    s.beside = None;
    s.grow = 1.0;
    h
}
/// The holder's scale: the prompt's own times `grow` (set when it changes).
fn grow_holder(s: &mut State, holder: &Handle, grow: f32) {
    if (grow - s.grow).abs() < 0.01 {
        return;
    }
    let scale = f64::from(m::SCALE * grow);
    ink::v2(holder, "SetScale", scale, scale);
    s.grow = grow;
}
/// The holder pinned by its left middle (beside a person) or its bottom centre (above a thing), which it scales about.
fn anchor_holder(s: &mut State, holder: &Handle, beside: bool) {
    if s.beside == Some(beside) {
        return;
    }
    let (x, y) = if beside { (0.0, 0.5) } else { (0.5, 1.0) };
    ink::v2(holder, "SetAnchorPoint", x, y);
    ink::v2(holder, "SetRenderTransformPivot", x, y);
    s.beside = Some(beside);
}

// ---------------------------------------------------------------- borrowing
impl Borrowed {
    fn of(widget: &Handle) -> Borrowed {
        Borrowed {
            widget: WeakHandle::from_handle(widget),
            home: WeakHandle::null(),
            index: 0,
            next: 0,
            prev: 0,
            margin: [0.0; 4],
            anchor: 0.0,
            anchor_point: [0.0; 2],
            h_align: 0.0,
            v_align: 0.0,
            moved: false,
        }
    }
    /// The widget alive and either ours or still in a parent.
    fn known(&self) -> bool {
        let w = self.widget.lock();
        !w.is_null() && (self.moved || !parent(&w).is_null())
    }
    /// Into `holder`, its home, its place and its neighbours' names read now.
    fn take(&mut self, holder: &Handle) {
        let w = self.widget.lock();
        if self.moved || w.is_null() || holder.is_null() {
            return;
        }
        let home = parent(&w);
        if home.is_null() {
            return;
        }
        let n = children(&home);
        self.index = (0..n).find(|&i| child_at(&home, i).instance == w.instance).unwrap_or(0);
        self.next = unique_name_at(&home, self.index + 1, n);
        self.prev = unique_name_at(&home, self.index - 1, n);
        self.home = WeakHandle::from_handle(&home);
        self.margin = ink::get::<[f32; 4]>(&w, "GetMargin", &[]).unwrap_or([0.0; 4]);
        self.anchor = rt::num(&w, "GetAnchor", &[]).unwrap_or(0.0);
        self.anchor_point = ink::get::<[f32; 2]>(&w, "GetAnchorPoint", &[]).unwrap_or([0.0; 2]);
        self.h_align = rt::num(&w, "GetHAlign", &[]).unwrap_or(0.0);
        self.v_align = rt::num(&w, "GetVAlign", &[]).unwrap_or(0.0);
        ink::reparent(&w, holder);
        self.moved = parent(&w).instance == holder.instance;
    }
    /// Back where it was. Taken out of our holder by someone else meanwhile, it is theirs: nothing to give back. With its
    /// home gone it is taken out of our holder. True when it went home or was not ours any more.
    fn give(&mut self, holder: &Handle) -> bool {
        if !self.moved {
            return true;
        }
        self.moved = false;
        let w = self.widget.lock();
        if w.is_null() || parent(&w).instance != holder.instance {
            return true;
        }
        let home = self.home.lock();
        if home.is_null() {
            rt::call(holder, "RemoveChild", &[A::H(&w)]);
            return false;
        }
        let n = children(&home);
        let place = m::return_place(index_of_name(&home, self.next, n), index_of_name(&home, self.prev, n), self.index, n);
        rt::call(&w, "Reparent", &[A::H(&home), A::N(f64::from(place))]);
        rt::call(&w, "SetAnchor", &[A::N(self.anchor)]);
        ink::v2(&w, "SetAnchorPoint", f64::from(self.anchor_point[0]), f64::from(self.anchor_point[1]));
        let [l, t, r, b] = self.margin.map(f64::from);
        ink::margin(&w, l, t, r, b);
        rt::call(&w, "SetHAlign", &[A::N(self.h_align)]);
        rt::call(&w, "SetVAlign", &[A::N(self.v_align)]);
        true
    }
}
fn moved(s: &State) -> bool {
    s.prompt.as_ref().is_some_and(|b| b.moved)
}
/// Back to the panel, the holder hidden and unpinned.
fn give_back(s: &mut State, why: &str) {
    let holder = s.holder.lock();
    if s.shown {
        unpin_and_hide(&holder);
        s.shown = false;
    }
    let Some(prompt) = s.prompt.as_mut().filter(|b| b.moved) else { return };
    if prompt.give(&holder) {
        cvr_host::log!("[prompts] the prompt returned to the panel ({why})\n");
    } else {
        // its home is gone (the hub rebuilt): found again from the next prompt HUD
        s.prompt = None;
        cvr_host::log!("[prompts] the prompt taken out of ours ({why}); NOT returned: its home is gone\n");
    }
}
/// The prompt HUD's controller and its root, adopted (the one before given back first).
fn adopt(s: &mut State, controller: &Handle, why: &str) {
    let root = rt::obj(controller, "GetRootWidget", &[]);
    if root.is_null() {
        return;
    }
    if moved(s) {
        give_back(s, "a new prompt HUD");
    }
    release_veil(s);
    s.controller = WeakHandle::from_handle(controller);
    s.prompt = Some(Borrowed::of(&root));
    cvr_host::log!("[prompts] the game's prompt widget found {why}\n");
}

// ---------------------------------------------------------------- the veil
impl Veil {
    fn put(&mut self, w: &Handle, now: f64) {
        if w.is_null() || self.on {
            return;
        }
        self.on = true;
        self.since = now;
        self.frames = 0;
        self.widget = WeakHandle::from_handle(w);
        self.before = ink::get::<f32>(w, "GetOpacity", &[]).unwrap_or(1.0);
        ink::opacity(w, 0.0);
    }
    fn lift(&mut self) {
        ink::opacity(&self.widget.lock(), f64::from(self.before));
        self.widget = WeakHandle::null();
        self.on = false;
    }
}
fn release_veil(s: &mut State) {
    if s.veil.on {
        s.veil.lift();
    }
}

// ---------------------------------------------------------------- the frame
const fn said(text: &'static str) -> Report {
    Report { text, part: "", edged: false }
}
/// Where the prompt is this frame.
fn decide(s: &mut State) -> Report {
    let Some(hub) = hub() else {
        give_back(s, "the prompt data can't be read");
        s.switch.reset();
        return said("on the panel: the prompt data can't be read");
    };
    let Some((id, title)) = hub else {
        give_back(s, "the prompt ended");
        s.switch.reset();
        s.hub = None;
        return said("no prompt");
    };
    if s.hub != Some(id) || s.raw_title != title {
        // a new prompt (its id or its title changed): its title, the names of the things on offer asked again, the
        // switch and the veil afresh
        s.hub = Some(id);
        s.title = localized(&title);
        s.raw_title = title;
        s.owners.clear();
        s.switch.reset();
        s.gave_up_hub = None;
    }
    if !on() {
        give_back(s, "off in the settings");
        s.switch.reset();
        return said("on the panel: off in the settings");
    }
    if !s.prompt.as_ref().is_some_and(Borrowed::known) {
        if moved(s) {
            give_back(s, "the prompt widget is gone");
        }
        s.prompt = None;
        s.pending = true;
        return said("on the panel: the game's prompt widget is not known yet");
    }
    // the owner: named as the title, on a layer that can show a prompt (only those are recorded); several: the one
    // nearest the middle of the view
    let mut best: Option<(f32, What, [f32; 3], [f32; 4], &'static str)> = None;
    for (who, tag) in active_now() {
        let (name, what) = owner_info(s, &who);
        if name != s.title {
            continue;
        }
        let (at, part) = point_of(&who, what, tag);
        let p = screen(at);
        let off = m::off_middle(p);
        if best.as_ref().map_or(true, |b| off < b.0) {
            best = Some((off, what, at, p, part));
        }
    }
    let now = super::belt::now();
    let Some((_, what, at, p, part)) = best else {
        give_back(s, "its owner can't be found");
        s.switch.step(id, false, now);
        s.pending = true;
        return said("on the panel: nothing named as the prompt's title has a prompt layer on");
    };
    let Some((layer, grid)) = layer_ready(s) else {
        give_back(s, "our canvas is not ready");
        s.pending = true;
        return said("on the panel: our canvas is not ready");
    };
    // a person's: beside them, pinned at that spot of its own (a card pinned at the head shrank with its distance from
    // it), at one size to the eye, while the spot is in the view
    let person = what == What::Person;
    let (at, p, grow) = match eye() {
        Some(e) if person => {
            let spot = m::beside_point(at, e).unwrap_or(at);
            let p = screen(spot);
            (spot, p, m::steady_size(spot, e, p[2]))
        }
        _ => (at, p, 1.0),
    };
    let placeable = if person { m::central(p) } else { m::near_view(p) };
    if !s.switch.step(id, placeable, now) {
        if placeable {
            // the hold after a give-back: decided, not pending (no veil)
            give_back(s, "held a moment");
            return said("on the panel: back at its object in a moment");
        }
        give_back(s, "outside the view");
        return said("on the panel: its object is outside the view");
    }
    let holder = holder(s, &layer);
    if holder.is_null() {
        s.pending = true;
        return said("on the panel: no holder");
    }
    let Some(prompt) = s.prompt.as_mut() else { return said("on the panel: no prompt widget") };
    let was_moved = prompt.moved;
    prompt.take(&holder);
    if !prompt.moved {
        give_back(s, "could not take it");
        return said("on the panel: could not take it");
    }
    let w = prompt.widget.lock();
    if !was_moved {
        cvr_host::log!("[prompts] the prompt moved to its object\n");
    }
    // inside the holder, set every frame (the game may move it): no margin of its own, centred
    ink::margin(&w, 0.0, 0.0, 0.0, 0.0);
    set_enum(&w, "SetVAlign", "inkEVerticalAlign", "Center");
    anchor_holder(s, &holder, person);
    grow_holder(s, &holder, grow);
    let c = m::canvas_point(if person { [p[0], p[1]] } else { m::at_edge(p) }, grid);
    ink::move_to(&holder, f64::from(c[0]), f64::from(c[1]));
    ink::visible(&holder, true);
    cvr_render::world_markers::anchor_widget(&holder, [at[0], at[1], at[2], 1.0]);
    s.shown = true;
    Report { text: "AT ITS OBJECT:", part, edged: !person && m::edged(p) }
}
/// One decision, then the veil lifted once decided or after its longest wait.
fn step(s: &mut State) {
    s.pending = false;
    let report = decide(s);
    if report != s.report {
        let edge = if report.edged { ", held at the edge of the view" } else { "" };
        cvr_host::log!("[prompts] {} {}{edge}\n", report.text, report.part);
        s.report = report;
    }
    if s.veil.on {
        s.veil.frames += 1;
        let waited = super::belt::now() - s.veil.since;
        if !s.pending || waited >= m::VEIL_MAX_S {
            let gave_up = s.pending;
            if gave_up {
                s.gave_up_hub = s.hub;
            }
            let frames = s.veil.frames;
            s.veil.lift();
            cvr_host::log!(
                "[prompts] see-through for {waited:.2} s ({frames} frames), then {}{}\n",
                if moved(s) { "moved" } else { "left on the panel" },
                if gave_up { " (gave up waiting)" } else { "" }
            );
        }
    }
}

// ---------------------------------------------------------------- the prompt HUD's callbacks
fn controller_ready(call: &mut Call) {
    let this = call.this();
    if this.is_null() {
        return;
    }
    let Some(mut g) = hook_state() else { return };
    let s = g.get_or_insert_with(State::default);
    adopt(s, &this, "as the prompt HUD started");
}
/// The game has just shown (or updated) its prompt: decided now, in the same frame; veiled if it can't be yet.
fn game_showed(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let s = g.get_or_insert_with(State::default);
    // a prompt HUD that started before our hooks, or whose widget was lost: this one's
    let lost = s.controller.alive_instance().is_null() || !s.prompt.as_ref().is_some_and(Borrowed::known);
    if lost && !this.is_null() && !same(&s.controller, &this) {
        adopt(s, &this, "from its update");
    }
    let was_moved = moved(s);
    step(s);
    let now_moved = moved(s);
    if now_moved && !was_moved {
        cvr_host::log!("[prompts] moved in the same frame the game showed it\n");
    }
    if s.pending && !now_moved && on() && s.hub.is_some() && s.gave_up_hub != s.hub {
        if let Some(w) = s.prompt.as_ref().filter(|b| b.known()).map(|b| b.widget.lock()) {
            s.veil.put(&w, super::belt::now());
        }
    }
}
/// The prompt HUD going away (a load, a death, fast travel): the prompt goes back first, while its home still exists.
fn on_uninitialize(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let Some(s) = g.as_mut() else { return };
    if same(&s.controller, &this) {
        release_veil(s);
        give_back(s, "the prompt HUD is going away");
        s.prompt = None;
        s.controller = WeakHandle::null();
    }
}

pub(super) fn tick(_dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    // nothing until the prompt HUD has started
    let Some(s) = g.as_mut() else { return };
    step(s);
}
/// Everything given back (the veil lifted, the prompt to its home, the anchor cleared), every handle and the list of
/// active objects dropped. Skipped if reached from inside one of the tick's own script calls (the state holds only weak
/// handles; the next release drops them).
fn release(why: &str) {
    ACTIVE.lock().unwrap_or_else(|p| p.into_inner()).0.clear();
    let Some(mut g) = hook_state() else { return };
    if let Some(s) = g.as_mut() {
        release_veil(s);
        give_back(s, why);
    }
    *g = None;
}
pub(super) fn detach() {
    release("the session is ending");
}
pub(super) fn shutdown() {
    release("the game is shutting down");
}
