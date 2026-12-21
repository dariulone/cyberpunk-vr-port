//! The loot box at the loot (xr_loot_box, on by default): while the game offers loot -- a container, a body, an item on
//! the ground (UIInteractions.LootData, isActive and its owner, read as reach.rs reads it) -- the game's own loot box
//! is taken off the interaction panel and hangs above the loot in the world. The box is two of the interaction hub's
//! widgets: the list ("looting" under "topWidgets": the rows and the Take / Disassemble choices, LootingController) and
//! the item card beside it ("tooltipsContainer" under "tooltipsWrapper"). Both are borrowed, not redrawn: the game keeps
//! filling them (names, BROKEN, icons, frames) wherever they are. They go into one holder of ours, a row -- the list,
//! then the card 40 px to its right, both resting on the row's bottom edge -- at 0.45 of their panel size, whose bottom
//! centre is pinned with cvr_render::world_markers::anchor_widget, as the port's world markers are, to a point above
//! the loot (the numbers and their tests: cvr_body::loot_box_math):
//!
//! - an item within 0.35 m of a palm (VRPalmWorldPos 0 / 1: Reach pulled it into the hand) hangs its box 0.15 m above
//!   the item itself;
//! - otherwise above the object's own interaction spot (its UI slot UI_Interaction, where the game puts its interaction
//!   icons): 0.15 m, 0.35 m for a device other than a door, 0.30 m below it for an arcade machine;
//! - an object with no such slot (a dropped item) 0.4 m above its origin.
//!
//! THE EDGE RULE: in view or up to 1.5 of the view's half-size out the box stays in the world, drawn at most 0.8 from
//! the view's middle (held at the edge on the loot's side, at its distance); further out both go back to the panel.
//! They go back exactly where they were -- the same parent, the same place among its children (counted as if neither
//! of ours were out, as two widgets from one parent can come back in either order), the same anchor, anchor point,
//! margin and alignment -- when the loot closes, leaves the view, the setting is off, the loot HUD goes away
//! (LootingGameController.OnUninitialize) or the session ends. While ours has the list, the port's loot-follow cone
//! (hud_natives' loot_visible) sees no list on the panel, so the panel follows as without loot: right, it is not there.
//!
//! THE SAME FRAME: LootingGameController.OnUpdateData is where the game shows its box; the decision runs right after it
//! (the After hook), so the box is moved before it is ever drawn on the panel. When it can't be decided there (the
//! owner's entity not found yet, our canvas not laid out) both widgets are kept see-through -- opacity, not visibility:
//! the game sets their visibility itself, and a hidden widget drops out of the layout -- until it is decided, at most
//! 0.25 s (a box whose wait ran out is not veiled again).
//!
//! The holder sits on a full-screen canvas of ours on the HUD LAYER's own window (inkHUDLayer's virtual window, which
//! holds the HUD's Root and covers the whole view): the port lifts into the world only widgets under the HUD layer, and
//! the interaction hub is a window of its own that the port draws as one picture (the INTERACTION channel), so a
//! canvas there would never be lifted.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_call::Value;
use crate::script_hooks::{Call, HookFn, Kind};
use core::ffi::c_void;
use cvr_body::loot_box_math as m;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use red4ext_abi::rtti::{Class, IType};
use std::sync::{Mutex, MutexGuard, TryLockError};

const LOOTING: &str = "LootingGameController";
/// The interaction hub's controller (hud_panel's PHONE_CLASSES): its root holds the list and the card.
const HUB: CName = CName::hashed("gameuiInteractionsHubGameController");
/// Our canvas on the HUD layer's window, and the row on it.
const LAYER: &str = "VRLootBox_layer";
const HOLDER: &str = "VRLootBox_holder";
/// How often the HUD layer's controllers are searched for the hub while the two widgets are not known (s).
const SCAN_EVERY_S: f64 = 1.0;

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 2] = [
    (LOOTING, "OnUpdateData", Kind::After, game_showed),
    (LOOTING, "OnUninitialize", Kind::Before, on_uninitialize),
];

/// One of the hub's widgets, borrowed: where it lived, to put it back exactly (read when it is taken).
struct Borrowed {
    widget: WeakHandle,
    home: WeakHandle,
    /// Its place among all of its home's children, as if none of ours were out.
    index: i32,
    margin: [f32; 4],
    anchor: f64,
    anchor_point: [f32; 2],
    h_align: f64,
    v_align: f64,
    moved: bool,
}
/// The widgets kept see-through while the decision waits, with their opacity before.
#[derive(Default)]
struct Veil {
    widgets: Vec<(WeakHandle, f32)>,
    on: bool,
    since: f64,
    frames: u32,
}
#[derive(Default)]
struct State {
    /// The loot HUD's controller, from its OnUpdateData: the first place the two widgets are looked for.
    looting: WeakHandle,
    /// The HUD layer's window our canvas is on, the canvas, the row on it.
    window: WeakHandle,
    layer: WeakHandle,
    holder: WeakHandle,
    list: Option<Borrowed>,
    card: Option<Borrowed>,
    /// When the HUD layer's controllers were last searched for the hub.
    scanned_at: Option<f64>,
    /// Not decided this frame (the owner, the widgets or our canvas not there yet): the veil may wait.
    pending: bool,
    veil: Veil,
    /// The loot on offer (its owner's EntityID), and the one whose veil ran out.
    loot_key: u64,
    gave_up_key: u64,
    /// The owner's kind, asked once per owner.
    kind_of: Option<(u64, m::Kind)>,
    /// The row shown and pinned.
    shown: bool,
    report: &'static str,
}
// SAFETY: the game thread's alone (the loot HUD's script callbacks and the mechanics' frame).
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
/// xr_loot_box: 1 above the loot (default), 0 on the panel.
fn on() -> bool {
    cvr_settings::lc!(xrLootBox) != 0
}
fn same(a: &WeakHandle, b: &Handle) -> bool {
    !b.is_null() && a.alive_instance() == b.instance
}

// ---------------------------------------------------------------- the game's side
/// A scripted object's or struct's field by name (as reach.rs reads the loot data).
///
/// # Safety
/// `value` is a live value of `class`.
unsafe fn field_in(value: *mut c_void, class: &Class, name: &str) -> Option<(*mut c_void, &'static IType)> {
    // SAFETY: the caller's.
    unsafe {
        let p = class.property_named(name)?;
        Some((p.value_ptr::<c_void>(value), &*p.ty))
    }
}
/// UIInteractions.LootData: whether loot is on offer, and its owner's EntityID. None when the board can't be read.
fn loot_data() -> Option<(bool, u64)> {
    const D: &str = "UIInteractions";
    let def = super::boards::cached_definition(D).ok()?;
    let board = super::boards::system_board(&def).ok()?;
    if board.is_null() {
        return None;
    }
    let id = super::boards::cached_field(D, "LootData").ok()?;
    super::boards::variant_struct(&board, id, |data, class| {
        // SAFETY: the LootData value's fields.
        unsafe {
            let active = *(field_in(data, class, "isActive")?.0 as *const bool);
            let owner = *(field_in(data, class, "ownerId")?.0 as *const u64);
            Some((active, owner))
        }
    })
    .ok()
    .flatten()
}
fn xyz(v: [f32; 4]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}
fn palm(side: i32) -> Option<[f32; 3]> {
    super::belt::native::<[f32; 4]>("VRPalmWorldPos", &[Value::Int32(side)]).filter(|p| p[3] > 0.5).map(xyz)
}
/// The object's own interaction spot: its UI slot UI_Interaction (none on dropped items).
fn interaction_spot(owner: &Handle) -> Option<[f32; 3]> {
    let slots = rt::obj(owner, "GetUISlotComponent", &[]);
    if slots.is_null() {
        return None;
    }
    crate::blade_natives::slot_frame(slots.instance, CName::hashed("UI_Interaction").0).map(|t| t.position())
}
fn kind(owner: &Handle) -> m::Kind {
    use super::menu_rt::is_a;
    if is_a(owner, "ArcadeMachine") {
        m::Kind::Arcade
    } else if is_a(owner, "Device") && !is_a(owner, "Door") {
        m::Kind::Device
    } else {
        m::Kind::Other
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
/// The child of that one name (checked: the port notes a path can answer with the root itself), or null.
fn named(w: &Handle, name: &str) -> Handle {
    let want = CName::hashed(name).0;
    let c = rt::obj(w, "GetWidgetByPathName", &[A::Name(want)]);
    if !c.is_null() && name_hash(&c) == want {
        c
    } else {
        Handle::null()
    }
}
fn unpin_and_hide(w: &Handle) {
    if !w.is_null() {
        ink::visible(w, false);
        cvr_render::world_markers::anchor_widget(w, [0.0, 0.0, 0.0, -1.0]);
    }
}

/// The list and the card in the hub whose root is `start` or one of its parents (up to 12 levels): the widget holding
/// "topWidgets" > "looting" and "tooltipsWrapper" > "tooltipsContainer" (two children there start with that name; the
/// cards are in the one named exactly so).
fn widgets_from(start: &Handle) -> Option<(Handle, Handle)> {
    let container = CName::hashed("tooltipsContainer").0;
    let mut w = start.clone();
    for _ in 0..12 {
        if w.is_null() {
            return None;
        }
        if super::menu_rt::is_a(&w, "inkCompoundWidget") {
            let top = named(&w, "topWidgets");
            let looting = if top.is_null() { Handle::null() } else { named(&top, "looting") };
            let wrapper = if looting.is_null() { Handle::null() } else { named(&w, "tooltipsWrapper") };
            if !wrapper.is_null() {
                if let Some(card) = (0..children(&wrapper)).map(|i| child_at(&wrapper, i)).find(|c| name_hash(c) == container) {
                    return Some((looting, card));
                }
            }
        }
        w = parent(&w);
    }
    None
}
/// The interaction hub's root, from the HUD layer's controllers.
fn hub_root() -> Handle {
    let hud = crate::engine_objects::layer_wrapper(CName::hashed("inkHUDLayer").0);
    if hud.is_null() {
        return Handle::null();
    }
    let Ok(controllers) = super::hud_panel::game_controllers(&hud) else { return Handle::null() };
    for c in controllers {
        // SAFETY: a live held handle; its RTTI class read directly.
        if !c.is_null() && unsafe { red4ext_abi::rtti::object_class(c.instance) }.is_some_and(|k| k.class_name() == HUB) {
            return rt::obj(&c, "GetRootWidget", &[]);
        }
    }
    Handle::null()
}
/// Both widgets known and alive, and each either ours or still in a parent.
fn known(s: &State) -> bool {
    let ok = |b: &Option<Borrowed>| {
        b.as_ref().is_some_and(|b| {
            let w = b.widget.lock();
            !w.is_null() && (b.moved || !parent(&w).is_null())
        })
    };
    ok(&s.list) && ok(&s.card)
}
/// The list and the card: from the loot HUD's controller upward, else (at most once a second) from the hub's root.
fn find(s: &mut State) -> bool {
    if known(s) {
        return true;
    }
    if moved(s) {
        give_back(s, "one of them is gone");
    }
    let looting = s.looting.lock();
    let mut found = if looting.is_null() { None } else { widgets_from(&rt::obj(&looting, "GetRootWidget", &[])) };
    let how = if found.is_some() { "from the loot HUD's root" } else { "from the interaction hub's root" };
    if found.is_none() {
        let now = super::belt::now();
        if s.scanned_at.is_some_and(|t| now - t < SCAN_EVERY_S) {
            return false;
        }
        s.scanned_at = Some(now);
        found = widgets_from(&hub_root());
    }
    let Some((list, card)) = found else { return false };
    s.list = Some(Borrowed::of(&list));
    s.card = Some(Borrowed::of(&card));
    cvr_host::log!("[loot-box] the game's loot list and item card found {how}\n");
    true
}

/// Our canvas on the HUD layer's window (made again for a new window), and its laid-out size.
fn layer_ready(s: &mut State) -> Option<(Handle, [f32; 2])> {
    let hud = crate::engine_objects::layer_wrapper(CName::hashed("inkHUDLayer").0);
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
        let want = CName::hashed(LAYER).0;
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
        s.shown = false;
        cvr_host::log!("[loot-box] our canvas added to the HUD layer's window\n");
    }
    let grid = ink::get::<[f32; 2]>(&top, "GetChildSize", &[Value::Handle(&layer)])?;
    (grid[0] >= 1.0 && grid[1] >= 1.0).then_some((layer, grid))
}
/// The row: anchored top-left by its bottom centre (its pinned point, which it scales about), sized to its content, at
/// the box's scale, not interactive, hidden.
fn holder(s: &mut State, layer: &Handle) -> Handle {
    let h = s.holder.lock();
    if !h.is_null() {
        return h;
    }
    let h = ink::new("inkHorizontalPanel");
    if h.is_null() {
        return h;
    }
    rt::call(&h, "SetName", &[A::Name(CName::hashed(HOLDER).0)]);
    set_enum(&h, "SetAnchor", "inkEAnchor", "TopLeft");
    ink::v2(&h, "SetAnchorPoint", 0.5, 1.0);
    ink::v2(&h, "SetRenderTransformPivot", 0.5, 1.0);
    ink::v2(&h, "SetScale", f64::from(m::SCALE), f64::from(m::SCALE));
    rt::call(&h, "SetFitToContent", &[A::B(true)]);
    rt::call(&h, "SetInteractive", &[A::B(false)]);
    ink::visible(&h, false);
    ink::reparent(&h, layer);
    s.holder = WeakHandle::from_handle(&h);
    h
}

// ---------------------------------------------------------------- borrowing
impl Borrowed {
    fn of(widget: &Handle) -> Borrowed {
        Borrowed {
            widget: WeakHandle::from_handle(widget),
            home: WeakHandle::null(),
            index: 0,
            margin: [0.0; 4],
            anchor: 0.0,
            anchor_point: [0.0; 2],
            h_align: 0.0,
            v_align: 0.0,
            moved: false,
        }
    }
    /// The other one's full place when it is out of the same home.
    fn out_of(&self, home: &Handle) -> Option<i32> {
        (self.moved && same(&self.home, home)).then_some(self.index)
    }
    /// Into `holder`, its home and its place there read now; `other` is the other borrowed widget.
    fn take(&mut self, holder: &Handle, other: Option<&Borrowed>) {
        let w = self.widget.lock();
        if self.moved || w.is_null() || holder.is_null() {
            return;
        }
        let home = parent(&w);
        let now = (0..children(&home)).find(|&i| child_at(&home, i).instance == w.instance).unwrap_or(0);
        let others: Vec<i32> = other.and_then(|o| o.out_of(&home)).into_iter().collect();
        self.index = m::place_among_all(now, &others);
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
    /// home gone it is taken out of our holder (it can't be drawn in the world for a hub that no longer exists). True
    /// when it went home or was not ours any more.
    fn give(&mut self, holder: &Handle, other: Option<&Borrowed>) -> bool {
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
        let others: Vec<i32> = other.and_then(|o| o.out_of(&home)).into_iter().collect();
        let place = m::place_on_return(self.index, &others, children(&home));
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
    s.list.as_ref().is_some_and(|b| b.moved) || s.card.as_ref().is_some_and(|b| b.moved)
}
/// Both into the row, the list first: it comes first in the row.
fn take_both(s: &mut State, holder: &Handle) {
    if let Some(list) = s.list.as_mut() {
        list.take(holder, s.card.as_ref());
    }
    if let Some(card) = s.card.as_mut() {
        card.take(holder, s.list.as_ref());
    }
}
/// Both back to the panel, the list first (each to its own parent at its own place), the row hidden and unpinned.
fn give_back(s: &mut State, why: &str) {
    let holder = s.holder.lock();
    if s.shown {
        unpin_and_hide(&holder);
        s.shown = false;
    }
    if !moved(s) {
        return;
    }
    let list_ok = match s.list.as_mut() {
        Some(list) => list.give(&holder, s.card.as_ref()),
        None => true,
    };
    let card_ok = match s.card.as_mut() {
        Some(card) => card.give(&holder, s.list.as_ref()),
        None => true,
    };
    if list_ok && card_ok {
        cvr_host::log!("[loot-box] list and card returned to the panel ({why})\n");
    } else {
        // a home that is gone (the hub rebuilt): found again next time
        s.list = None;
        s.card = None;
        cvr_host::log!("[loot-box] list and card taken out of ours ({why}); NOT ALL went home: a home is gone\n");
    }
}

// ---------------------------------------------------------------- the veil
impl Veil {
    fn put(&mut self, w: &Handle, now: f64) {
        if w.is_null() || self.widgets.iter().any(|(v, _)| same(v, w)) {
            return;
        }
        if !self.on {
            self.on = true;
            self.since = now;
            self.frames = 0;
        }
        self.widgets.push((WeakHandle::from_handle(w), ink::get::<f32>(w, "GetOpacity", &[]).unwrap_or(1.0)));
        ink::opacity(w, 0.0);
    }
    /// Every veiled widget's opacity back.
    fn lift(&mut self) {
        for (w, before) in self.widgets.drain(..) {
            ink::opacity(&w.lock(), f64::from(before));
        }
        self.on = false;
    }
}

// ---------------------------------------------------------------- the frame
/// Where the box is this frame (the line logged when it changes).
fn decide(s: &mut State) -> &'static str {
    let Some((active, owner_id)) = loot_data() else {
        give_back(s, "no loot data");
        return "on the panel: the loot data can't be read";
    };
    if !active {
        give_back(s, "loot closed");
        return "no loot";
    }
    s.loot_key = owner_id;
    if !on() {
        give_back(s, "off in the settings");
        return "on the panel: off in the settings";
    }
    if !find(s) {
        s.pending = true;
        return "on the panel: the hub's list and card not found yet";
    }
    let owner = super::find_entity(owner_id).unwrap_or_else(|_| Handle::null());
    if owner.is_null() {
        give_back(s, "owner not found");
        s.pending = true;
        return "on the panel: the loot's owner not found yet";
    }
    let origin = ink::get::<[f32; 4]>(&owner, "GetWorldPosition", &[]).map_or([0.0; 3], xyz);
    let kind = match s.kind_of {
        Some((id, k)) if id == owner_id => k,
        _ => {
            let k = kind(&owner);
            s.kind_of = Some((owner_id, k));
            k
        }
    };
    let (at, rule) = m::point(origin, interaction_spot(&owner), kind, &[palm(0), palm(1)]);
    let world = [at[0], at[1], at[2], 1.0];
    let p = cvr_render::world_markers::screen_point(world);
    let Some((layer, grid)) = layer_ready(s) else {
        give_back(s, "our canvas is not ready");
        s.pending = true;
        return "on the panel: our canvas is not ready";
    };
    if !m::near_view(p) {
        give_back(s, "outside the view");
        return "on the panel: the loot is outside the view";
    }
    let holder = holder(s, &layer);
    if holder.is_null() {
        s.pending = true;
        return "on the panel: no holder";
    }
    let was_moved = moved(s);
    take_both(s, &holder);
    let (Some(list), Some(card)) = (s.list.as_ref(), s.card.as_ref()) else { return "on the panel: no widgets" };
    if !list.moved || !card.moved {
        give_back(s, "could not take both");
        return "on the panel: could not take them";
    }
    let (list, card) = (list.widget.lock(), card.widget.lock());
    if !was_moved {
        cvr_host::log!("[loot-box] list and card moved into the world\n");
    }
    // inside the row, set every frame (the game may move them): no margins of their own, the card a gap to the right,
    // both resting on the row's bottom edge
    ink::margin(&list, 0.0, 0.0, 0.0, 0.0);
    set_enum(&list, "SetVAlign", "inkEVerticalAlign", "Bottom");
    ink::margin(&card, f64::from(m::GAP_PX), 0.0, 0.0, 0.0);
    set_enum(&card, "SetVAlign", "inkEVerticalAlign", "Bottom");
    let c = m::canvas_point(m::at_edge(p), grid);
    ink::move_to(&holder, f64::from(c[0]), f64::from(c[1]));
    ink::visible(&holder, true);
    cvr_render::world_markers::anchor_widget(&holder, world);
    s.shown = true;
    match (rule, m::edged(p)) {
        (m::Rule::Held, false) => "AT THE LOOT: above the item in the hand",
        (m::Rule::Held, true) => "AT THE LOOT: above the item in the hand, held at the edge of the view",
        (m::Rule::Spot, false) => "AT THE LOOT: above its interaction spot",
        (m::Rule::Spot, true) => "AT THE LOOT: above its interaction spot, held at the edge of the view",
        (m::Rule::Origin, false) => "AT THE LOOT: above the item",
        (m::Rule::Origin, true) => "AT THE LOOT: above the item, held at the edge of the view",
    }
}
/// One decision, then the veil lifted once decided or after its longest wait.
fn step(s: &mut State) {
    s.pending = false;
    let report = decide(s);
    if report != s.report {
        cvr_host::log!("[loot-box] {report}\n");
        s.report = report;
    }
    if s.veil.on {
        s.veil.frames += 1;
        let waited = super::belt::now() - s.veil.since;
        if !s.pending || waited >= m::VEIL_MAX_S {
            let gave_up = s.pending;
            if gave_up {
                s.gave_up_key = s.loot_key;
            }
            let frames = s.veil.frames;
            s.veil.lift();
            cvr_host::log!(
                "[loot-box] see-through for {waited:.2} s ({frames} frames), then {}{}\n",
                if moved(s) { "moved" } else { "left on the panel" },
                if gave_up { " (gave up waiting)" } else { "" }
            );
        }
    }
}
fn release_veil(s: &mut State) {
    if s.veil.on {
        s.veil.lift();
    }
}

// ---------------------------------------------------------------- the loot HUD's callbacks
/// The game has just shown (or updated) its loot box: decided now, in the same frame; veiled if it can't be yet.
fn game_showed(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let s = g.get_or_insert_with(State::default);
    if !this.is_null() && !same(&s.looting, &this) {
        s.looting = WeakHandle::from_handle(&this);
    }
    let was_moved = moved(s);
    step(s);
    let now_moved = moved(s);
    if now_moved && !was_moved {
        cvr_host::log!("[loot-box] moved in the same frame the game showed it\n");
    }
    if s.pending && !now_moved && on() && known(s) && s.loot_key != s.gave_up_key {
        let now = super::belt::now();
        let list = s.list.as_ref().map_or_else(Handle::null, |b| b.widget.lock());
        let card = s.card.as_ref().map_or_else(Handle::null, |b| b.widget.lock());
        s.veil.put(&list, now);
        s.veil.put(&card, now);
    }
}
/// The loot HUD going away (a load, a death, fast travel): both go back first, while their homes still exist.
fn on_uninitialize(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let Some(s) = g.as_mut() else { return };
    if same(&s.looting, &this) {
        release_veil(s);
        give_back(s, "the loot HUD is going away");
        s.list = None;
        s.card = None;
        s.looting = WeakHandle::null();
    }
}

pub(super) fn tick(_dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    // nothing until the loot HUD has shown something
    let Some(s) = g.as_mut() else { return };
    step(s);
}
/// Everything given back (the veil lifted, both widgets to their homes, the anchor cleared) and every handle dropped.
/// Skipped if reached from inside one of the tick's own script calls (the state holds only weak handles; the next
/// release drops them).
fn release(why: &str) {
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
