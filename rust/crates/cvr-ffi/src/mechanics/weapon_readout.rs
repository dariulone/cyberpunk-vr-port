//! The weapon readout at the gun (xr_weapon_readout, on by default), from the vr-world-ui mod's Guns.reds: while a gun
//! is in hand, the game's own weapon readout -- the HUD entry ammo_counter, WeaponRosterGameController, its container
//! m_onFootContainer ("weapon_on_foot": the weapon's name, its icon, the magazine and the reserve) -- is taken out of
//! the flat HUD into a holder of ours and hangs beside the gun in the world, on the outside of the hand holding it
//! (xr_weapon_readout 1, the default; 2 = on its inside, mirrored; 0 = left on the HUD):
//! halfway from the grip to the muzzle (weapon::muzzle_world_pose), 12 cm along the view's level right or left, at 0.45
//! of its HUD size (the numbers and their tests: cvr_body::weapon_readout_math). The holder is pinned to that point with
//! cvr_render::world_markers::anchor_widget, as the port's world markers are. The container goes back to its home,
//! exactly where it was, when it must: the setting off, no gun in hand (fists, melee weapons and arm cyberware keep
//! the game's HUD readout), no player, the readout's root hidden, the HUD going away (OnUninitialize), the session
//! ending.
//!
//! FOLDS: the game folds the readout (put away, the scanner, getting into a vehicle) in OnWeaponDataChanged,
//! OnPSMVisionStateChanged and OnMountingEvent. Before those run, ours is hidden where it is and kept, so the fold
//! animation -- which finds its widgets from the readout's root -- has nothing to play on the HUD. After any of them,
//! if the game unfolded it, the next tick shows it again and ends the game's unfold transition (m_transitionAnimProxy,
//! which slides the container in from 500 px right and fades it up) at once. Given back while the game calls it folded,
//! it gets the fold's end look (hidden, transparent, moved right), so it can't show on the HUD.
//!
//! OUT OF AMMO: the game's own blink (a library animation found from the root) can't reach the readout while it is
//! ours, so while the game's rule for it holds (SetRosterSlotData: a weapon that shows ammo, an empty magazine, no ammo
//! left for it, an item-type icon) and the readout shows at the gun, the magazine count's opacity is set every tick
//! from a 0.45 s ping-pong between 1.0 and 0.2, and set back to 1.0 when it stops.
//!
//! THE PROJECTILE LAUNCH SYSTEM: its charges never show in this readout (it is the LEFT weapon), so a small readout of
//! ours in the same look -- the charges in cyan, the name and "/most" in red -- hangs beside the left palm
//! (VRPalmWorldPos 0) while the launcher is out (an item of type Cyb_Launcher in the WeaponLeft slot), from
//! PlayerPuppet.GetProjectileLauncherCharges and the stat ProjectileLauncherMaxCharges.
//!
//! Both holders sit on a full-screen canvas of ours added to the HUD's window, the top parent of the readout's root,
//! beside the HUD's own root (as the mod's layer and the knowledge base's "draw a HUD widget at a point in the world"):
//! the port lifts only widgets under the HUD layer (world_markers' hud_root), the readout's own parents are laid out
//! for the flat HUD, and the screen point's -1..1 maps onto a canvas that covers the whole view.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use crate::script_call::Value;
use crate::script_hooks::{Call, HookFn, Kind};
use cvr_body::weapon_readout_math as m;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::{Mutex, MutexGuard, TryLockError};

const ROSTER: &str = "WeaponRosterGameController";
/// Our canvas on the HUD's window, and the two holders on it.
const LAYER: &str = "VRWeaponReadout_layer";
const GUN_HOLDER: &str = "VRWeaponReadout_gun";
const LAUNCHER_HOLDER: &str = "VRWeaponReadout_launcher";
/// The weapon readout's colours: its numbers (cyan) and its labels (red).
const ACCENT: ink::C3 = [0.37, 0.96, 1.0];
const LABEL: ink::C3 = [1.0, 0.38, 0.33];
/// The launcher readout's text sizes before the holder's scale (the weapon readout's digits measured about this).
const LAUNCHER_DIGITS: f64 = 72.0;
const LAUNCHER_LABEL: f64 = 20.0;

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 8] = [
    (ROSTER, "OnInitialize", Kind::After, on_initialize),
    (ROSTER, "OnUninitialize", Kind::Before, on_uninitialize),
    (ROSTER, "OnWeaponDataChanged", Kind::Before, weapon_data_before),
    (ROSTER, "OnWeaponDataChanged", Kind::After, unfold_after),
    (ROSTER, "OnPSMVisionStateChanged", Kind::Before, vision_before),
    (ROSTER, "OnPSMVisionStateChanged", Kind::After, unfold_after),
    (ROSTER, "OnMountingEvent", Kind::Before, mounting_before),
    (ROSTER, "OnMountingEvent", Kind::After, unfold_after),
];

/// One of the game's widgets, borrowed: where it lived, to put it back exactly (read when it is taken).
struct Borrowed {
    widget: WeakHandle,
    home: WeakHandle,
    index: i32,
    margin: [f32; 4],
    anchor: f64,
    anchor_point: [f32; 2],
    h_align: f64,
    v_align: f64,
    moved: bool,
    /// The last give-back found no home (said once).
    stuck: bool,
}
/// Our launcher readout: its holder and texts, what they show, hidden or not.
#[derive(Default)]
struct Launcher {
    holder: WeakHandle,
    count: WeakHandle,
    most: WeakHandle,
    name: WeakHandle,
    record: u64,
    shown: Option<(i64, i64)>,
    hidden: bool,
}
#[derive(Default)]
struct State {
    roster: WeakHandle,
    /// The HUD's window our canvas is on, the canvas, the gun readout's holder.
    window: WeakHandle,
    layer: WeakHandle,
    holder: WeakHandle,
    readout: Option<Borrowed>,
    /// The holder hidden at the gun (out of view, folded, not in a hand yet): the view test then uses the nearer limit.
    hidden_out: bool,
    /// The holder shown and pinned this tick (the blink runs only then).
    shown: bool,
    /// The game may have started its unfold animation since the last tick: ended at the next placement.
    end_transition: bool,
    blink_target: WeakHandle,
    blink_since: f64,
    launcher: Launcher,
    report: &'static str,
    launcher_report: &'static str,
}
// SAFETY: the game thread's alone (the roster's script callbacks and the mechanics' frame).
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
/// xr_weapon_readout: 0 on the HUD, 1 outside the holding hand (default), 2 inside it.
fn mode() -> i32 {
    cvr_settings::lc!(xrWeaponReadout)
}
fn on() -> bool {
    mode() != m::ON_THE_HUD
}
fn same(a: &WeakHandle, b: &Handle) -> bool {
    !b.is_null() && a.alive_instance() == b.instance
}

// ---------------------------------------------------------------- the roster's callbacks
/// The readout's controller, kept weakly: set by its OnInitialize; its other callbacks adopt it only while none is
/// alive (one initialised before our hooks were in), so a second controller can't make it change hands every callback.
fn remember(s: &mut State, this: &Handle) {
    if !this.is_null() && s.roster.alive_instance().is_null() {
        s.roster = WeakHandle::from_handle(this);
    }
}
fn on_initialize(call: &mut Call) {
    let this = call.this();
    if let Some(mut g) = hook_state() {
        if !this.is_null() {
            g.get_or_insert_with(State::default).roster = WeakHandle::from_handle(&this);
        }
    }
}
/// The readout going away (a load, a death, fast travel): what we borrowed goes back first, while its home still exists.
fn on_uninitialize(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let Some(s) = g.as_mut() else { return };
    if same(&s.roster, &this) {
        give_back(s, "the weapon readout HUD is going away");
        hide_launcher(s);
        s.roster = WeakHandle::null();
    }
}
/// The game is about to fold the readout: hidden at the gun now, kept ours, so the fold has nothing to play on the HUD.
fn before_fold(this: &Handle, why: &str) {
    let Some(mut g) = hook_state() else { return };
    let s = g.get_or_insert_with(State::default);
    remember(s, this);
    if s.readout.as_ref().is_some_and(|b| b.moved) {
        if !s.hidden_out {
            cvr_host::log!("[weapon-readout] hidden at the gun ({why}), kept\n");
        }
        hide_holder(s, true);
    }
}
/// OnWeaponDataChanged(value): no right weapon in the new data is the game putting the weapon away. Read after
/// left_handed's own Before hook (installed first), which puts the left hand's lone weapon under rightWeapon.
fn weapon_data_before(call: &mut Call) {
    let data = call.arg_variant_handle(0);
    let right = rt::field(&data, "rightWeapon").and_then(|w| w.f("weaponID")).map(|v| {
        // SAFETY: an ItemID value in place (its TweakDBID first).
        unsafe { *(v.ptr as *const u64) }
    });
    if right == Some(0) {
        before_fold(&call.this(), "putting the weapon away");
    }
}
/// OnPSMVisionStateChanged(value): the scanner (gamePSMVision.Focus) folds it.
fn vision_before(call: &mut Call) {
    if call.arg_number(0) == Some(rt::enum_value("gamePSMVision", "Focus")) {
        before_fold(&call.this(), "the scanner");
    }
}
/// OnMountingEvent(evt): only the mount the game folds for, the player as the child of a vehicle.
fn mounting_before(call: &mut Call) {
    let evt = call.arg_handle(0);
    let rel = rt::field(&evt, "relationship");
    let num = |f: &str| rel.and_then(|r| r.f(f)).and_then(|v| v.num());
    if num("relationshipType") == Some(rt::enum_value("gameMountingRelationshipType", "Parent"))
        && num("otherMountableType") == Some(rt::enum_value("gameMountingObjectType", "Vehicle"))
    {
        before_fold(&call.this(), "getting into a vehicle");
    }
}
/// After a callback that may have unfolded it: the next tick takes it (or shows it again) and ends the unfold.
fn unfold_after(call: &mut Call) {
    let this = call.this();
    let Some(mut g) = hook_state() else { return };
    let s = g.get_or_insert_with(State::default);
    remember(s, &this);
    if same(&s.roster, &this) && !folded(&this) {
        s.end_transition = true;
    }
}

// ---------------------------------------------------------------- the readout's own state
fn folded(roster: &Handle) -> bool {
    rt::field(roster, "m_folded").is_some_and(|v| v.bool())
}
/// inkWidgetRef.Get(this.m_onFootContainer).
fn on_foot(roster: &Handle) -> Handle {
    rt::field(roster, "m_onFootContainer").and_then(|v| v.f("widget")).map(|v| v.handle()).unwrap_or_else(Handle::null)
}
/// The right weapon's magazine count (what the blink pulses).
fn ammo_text(roster: &Handle) -> Handle {
    rt::field(roster, "m_rightWeaponCurrentAmmo").and_then(|v| v.f("widget")).map(|v| v.handle()).unwrap_or_else(Handle::null)
}
/// The game's rule for its out-of-ammo blink (SetRosterSlotData): a weapon that shows ammo, an empty magazine, no ammo
/// left for it, and an item-type icon. The ammo left is only asked once the magazine reads 0.
fn out_of_ammo(roster: &Handle) -> bool {
    let record = rt::field(roster, "m_rightWeaponRecord").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if record.is_null() || super::menu_rt::b(roster, "ShouldHideAmmoCount", &[]) {
        return false;
    }
    if rt::field(roster, "m_activeRightWeapon").and_then(|v| v.f("ammoCurrent")).and_then(|v| v.num()) != Some(0.0) {
        return false;
    }
    rt::num(roster, "GetAllAmmoCount", &[]) == Some(0.0) && rt::call(roster, "GetItemTypeIcon", &[]).is_some_and(|o| Val::of(&o).name_hash() != 0)
}
/// Ends a running fold or unfold animation where it would end (the game does this itself before starting another).
fn end_transition(roster: &Handle) {
    let proxy = rt::field(roster, "m_transitionAnimProxy").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if !proxy.is_null() && super::menu_rt::b(&proxy, "IsValid", &[]) {
        rt::call(&proxy, "GotoEndAndStop", &[]);
    }
}
/// The container as the unfold animation leaves it: shown, opaque, not shifted (the fold hides it, fades it to 0 and
/// moves it 500 px right).
fn looks_unfolded(w: &Handle) -> bool {
    let t = ink::get::<[f32; 2]>(w, "GetTranslation", &[]).unwrap_or([0.0; 2]);
    ink::is_visible(w) && ink::get::<f32>(w, "GetOpacity", &[]).unwrap_or(1.0) > 0.99 && t[0].abs() < 1.0 && t[1].abs() < 1.0
}

// ---------------------------------------------------------------- the world
fn xyz(v: [f32; 4]) -> [f32; 3] {
    [v[0], v[1], v[2]]
}
fn palm(side: i32) -> Option<[f32; 3]> {
    super::belt::native::<[f32; 4]>("VRPalmWorldPos", &[Value::Int32(side)]).filter(|p| p[3] > 0.5).map(xyz)
}
fn eye() -> Option<[f32; 3]> {
    super::belt::native::<[f32; 4]>("VRViewWorldPos", &[]).filter(|p| p[3] > 0.5).map(xyz)
}
/// The ranged weapon in the hand that holds the weapon (WeaponLeft for the left-handed controls' lone weapon), or null.
fn held_gun(pl: &Handle) -> Handle {
    let ts = super::game_system("GetTransactionSystem");
    let w = rt::obj(&ts, "GetItemInSlot", &[A::H(pl), A::Name(super::left_handed::held_slot(pl))]);
    if super::menu_rt::is_a(&w, "WeaponObject") && super::menu_rt::b(&w, "IsRanged", &[]) {
        w
    } else {
        Handle::null()
    }
}

// ---------------------------------------------------------------- our widgets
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
fn pin(w: &Handle, world: [f32; 4]) {
    if !w.is_null() {
        cvr_render::world_markers::anchor_widget(w, world);
    }
}
fn unpin_and_hide(w: &Handle) {
    if !w.is_null() {
        ink::visible(w, false);
        cvr_render::world_markers::anchor_widget(w, [0.0, 0.0, 0.0, -1.0]);
    }
}
/// A row anchored top-left by its edge's middle, sized to its content, at the readout's scale, not interactive, hidden.
fn new_holder(layer: &Handle, name: &str) -> Handle {
    let h = ink::new("inkHorizontalPanel");
    if h.is_null() {
        return h;
    }
    rt::call(&h, "SetName", &[A::Name(CName::hashed(name).0)]);
    set_enum(&h, "SetAnchor", "inkEAnchor", "TopLeft");
    ink::v2(&h, "SetAnchorPoint", 0.0, 0.5);
    ink::v2(&h, "SetRenderTransformPivot", 0.0, 0.5);
    ink::v2(&h, "SetScale", f64::from(m::SCALE), f64::from(m::SCALE));
    rt::call(&h, "SetFitToContent", &[A::B(true)]);
    rt::call(&h, "SetInteractive", &[A::B(false)]);
    ink::visible(&h, false);
    ink::reparent(&h, layer);
    h
}
/// The top parent of `w` (its window).
fn top_of(w: &Handle) -> Handle {
    let mut top = w.clone();
    for _ in 0..32 {
        let up = parent(&top);
        if up.is_null() {
            break;
        }
        top = up;
    }
    top
}
/// Our canvas on the HUD's window (made again for a new window), and its laid-out size. The window is the HUD LAYER's
/// own virtual window (as hud_panel's tick takes it), which holds the HUD's "Root" and covers the whole view -- NOT the
/// top parent of the readout's root: the game draws the weapon readout (ammo_counter) into a window of its own, drawn
/// into a texture through a slot; a canvas there is cropped away and painted in a composite pass the world-marker lift
/// refuses (first play build: "AT THE GUN" for seconds with nothing drawn, 2026-12-21).
fn layer_ready(s: &mut State, roster: &Handle) -> Option<(Handle, [f32; 2])> {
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
        // said once per window: what it holds, and whether the readout lives in it or in a window of its own
        let n = rt::num(&top, "GetNumChildren", &[]).unwrap_or(0.0) as i32;
        let root_name = CName::hashed("Root").0;
        let holds_root = (0..n).any(|k| name_hash(&rt::obj(&top, "GetWidgetByIndex", &[A::N(f64::from(k))])) == root_name);
        let readout_root = rt::obj(roster, "GetRootWidget", &[]);
        let readout_here = !readout_root.is_null() && top_of(&readout_root).instance == top.instance;
        cvr_host::log!(
            "[weapon-readout] the HUD layer's window: {n} children, holds the HUD's Root: {holds_root}; the readout's own root is {}\n",
            if readout_here { "in it" } else { "in another window (the game's own for ammo_counter)" }
        );
    }
    if layer.is_null() || !same(&s.window, &top) {
        if s.readout.as_ref().is_some_and(|b| b.moved) {
            give_back(s, "a new HUD window");
        }
        // one of ours left in this window from before (the HUD kept across a restart of ours) goes first
        let want = CName::hashed(LAYER).0;
        let n = rt::num(&top, "GetNumChildren", &[]).unwrap_or(0.0) as i32;
        for k in (0..n).rev() {
            let old = rt::obj(&top, "GetWidgetByIndex", &[A::N(f64::from(k))]);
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
        s.launcher = Launcher::default();
        cvr_host::vlog!("[weapon-readout] our canvas added to the HUD's window\n");
    }
    let grid = ink::get::<[f32; 2]>(&top, "GetChildSize", &[Value::Handle(&layer)])?;
    (grid[0] >= 1.0 && grid[1] >= 1.0).then_some((layer, grid))
}
fn gun_holder(s: &mut State, layer: &Handle) -> Handle {
    let h = s.holder.lock();
    if !h.is_null() {
        return h;
    }
    let h = new_holder(layer, GUN_HOLDER);
    s.holder = WeakHandle::from_handle(&h);
    h
}

// ---------------------------------------------------------------- borrowing the readout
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
            stuck: false,
        }
    }
    /// Into `holder`, its home and its place there read now.
    fn take(&mut self, holder: &Handle) {
        let w = self.widget.lock();
        if self.moved || w.is_null() || holder.is_null() {
            return;
        }
        let home = parent(&w);
        let n = rt::num(&home, "GetNumChildren", &[]).unwrap_or(0.0) as i32;
        self.index = (0..n).find(|&i| rt::obj(&home, "GetWidgetByIndex", &[A::N(f64::from(i))]).instance == w.instance).unwrap_or(0);
        self.home = WeakHandle::from_handle(&home);
        self.margin = ink::get::<[f32; 4]>(&w, "GetMargin", &[]).unwrap_or([0.0; 4]);
        self.anchor = rt::num(&w, "GetAnchor", &[]).unwrap_or(0.0);
        self.anchor_point = ink::get::<[f32; 2]>(&w, "GetAnchorPoint", &[]).unwrap_or([0.0; 2]);
        self.h_align = rt::num(&w, "GetHAlign", &[]).unwrap_or(0.0);
        self.v_align = rt::num(&w, "GetVAlign", &[]).unwrap_or(0.0);
        ink::reparent(&w, holder);
        self.moved = parent(&w).instance == holder.instance;
    }
    /// Back where it was. With its home gone it stays with us, still `moved`, and is tried again next time; taken out of
    /// our holder by someone else meanwhile, it is theirs: nothing to give back. True when it is not ours any more.
    fn give(&mut self, holder: &Handle) -> bool {
        if !self.moved {
            return true;
        }
        let w = self.widget.lock();
        if w.is_null() || parent(&w).instance != holder.instance {
            self.moved = false;
            return true;
        }
        let home = self.home.lock();
        if home.is_null() {
            self.stuck = true;
            return false;
        }
        self.stuck = false;
        let n = rt::num(&home, "GetNumChildren", &[]).unwrap_or(0.0) as i32;
        rt::call(&w, "Reparent", &[A::H(&home), A::N(f64::from(self.index.clamp(0, n)))]);
        rt::call(&w, "SetAnchor", &[A::N(self.anchor)]);
        ink::v2(&w, "SetAnchorPoint", f64::from(self.anchor_point[0]), f64::from(self.anchor_point[1]));
        let [l, t, r, b] = self.margin.map(f64::from);
        ink::margin(&w, l, t, r, b);
        rt::call(&w, "SetHAlign", &[A::N(self.h_align)]);
        rt::call(&w, "SetVAlign", &[A::N(self.v_align)]);
        self.moved = false;
        true
    }
}
fn moved(s: &State) -> bool {
    s.readout.as_ref().is_some_and(|b| b.moved)
}
/// Hidden at the gun, still ours (anchor cleared once).
fn hide_holder(s: &mut State, was_moved: bool) {
    if !s.hidden_out || !was_moved {
        unpin_and_hide(&s.holder.lock());
    }
    s.hidden_out = true;
    s.shown = false;
}
/// Back to the HUD. If the game calls it folded by now, with the fold's end look: the fold animation played while it
/// was ours and couldn't reach it, and without this it stays shown on the HUD with the weapon put away.
fn give_back(s: &mut State, why: &str) {
    stop_blink(s);
    let holder = s.holder.lock();
    if s.shown || s.hidden_out {
        unpin_and_hide(&holder);
    }
    s.hidden_out = false;
    s.shown = false;
    let roster = s.roster.lock();
    let Some(b) = s.readout.as_mut() else { return };
    if !b.moved {
        return;
    }
    let was_stuck = b.stuck;
    let ok = b.give(&holder);
    let folded = !roster.is_null() && folded(&roster);
    let w = b.widget.lock();
    if ok && folded && !w.is_null() {
        ink::visible(&w, false);
        ink::opacity(&w, 0.0);
        ink::v2(&w, "SetTranslation", 500.0, 0.0);
    }
    if ok || !was_stuck {
        cvr_host::log!(
            "[weapon-readout] readout returned to the HUD ({why}){}{}\n",
            if ok { "" } else { ", NOT DONE: its home is gone" },
            if ok && folded { ", given the folded look" } else { "" }
        );
    }
}
/// A new readout (the HUD rebuilt): the old container goes home; if it can't, it is at least taken out of our holder,
/// so it can't be drawn beside the new one.
fn new_readout(s: &mut State, container: &Handle) {
    if moved(s) {
        give_back(s, "a new readout");
        let holder = s.holder.lock();
        if let Some(b) = s.readout.as_ref().filter(|b| b.moved) {
            let w = b.widget.lock();
            if !holder.is_null() && !w.is_null() && parent(&w).instance == holder.instance {
                rt::call(&holder, "RemoveChild", &[A::H(&w)]);
                cvr_host::log!("[weapon-readout] the old readout had no home to go back to: removed from our holder\n");
            }
        }
    }
    s.readout = Some(Borrowed::of(container));
}

// ---------------------------------------------------------------- the frame
/// Where the readout is this frame (the line logged when it changes).
fn place(s: &mut State) -> &'static str {
    if !on() {
        give_back(s, "off in the settings");
        return "in the HUD: off in the settings";
    }
    let roster = s.roster.lock();
    if roster.is_null() {
        give_back(s, "no readout");
        return "in the HUD: no readout yet";
    }
    let pl = super::belt::player();
    if pl.is_null() {
        give_back(s, "no player");
        return "in the HUD: no player (a camera, a menu)";
    }
    let container = on_foot(&roster);
    if container.is_null() {
        give_back(s, "its container is gone");
        return "in the HUD: no 'weapon_on_foot' container";
    }
    if !s.readout.as_ref().is_some_and(|b| same(&b.widget, &container)) {
        new_readout(s, &container);
    }
    if folded(&roster) {
        // Kept, hidden (given back, the fold would show on the HUD). Not ours yet (folded since the load): it stays on
        // the HUD, folded, until the first draw.
        if !moved(s) {
            return "in the HUD: folded, not taken yet";
        }
        hide_holder(s, true);
        return "at the gun, hidden: folded (put away, the scanner, a vehicle)";
    }
    let gun = held_gun(&pl);
    if gun.is_null() {
        give_back(s, "no gun in hand");
        return "in the HUD: no gun in hand (fists, melee and arm cyberware stay there)";
    }
    let root = rt::obj(&roster, "GetRootWidget", &[]);
    if !root.is_null() && !ink::is_visible(&root) {
        give_back(s, "its root is hidden");
        return "in the HUD: its root is hidden";
    }
    let Some((layer, grid)) = layer_ready(s, &roster) else {
        give_back(s, "our canvas is not ready");
        return "in the HUD: our canvas is not ready";
    };
    let holder = gun_holder(s, &layer);
    let was_moved = moved(s);
    if let Some(b) = s.readout.as_mut() {
        b.take(&holder);
    }
    if !moved(s) {
        return "in the HUD: could not take it";
    }
    if !was_moved || s.end_transition {
        // the unfold animation, if it can still reach the container in our holder, would slide it in from 500 px
        // right and fade it up: ended at once
        end_transition(&roster);
        s.end_transition = false;
        if !was_moved {
            cvr_host::log!("[weapon-readout] readout moved to the gun\n");
        }
    }
    if !looks_unfolded(&container) {
        ink::visible(&container, true);
        ink::opacity(&container, 1.0);
        ink::v2(&container, "SetTranslation", 0.0, 0.0);
    }
    // The first frame after a draw reports the gun at the world's origin: nothing is shown until it is in a hand.
    let grip = ink::get::<[f32; 4]>(&gun, "GetWorldPosition", &[]).map_or([0.0; 3], xyz);
    if !m::in_hand(grip, &[palm(0), palm(1)]) {
        hide_holder(s, was_moved);
        return "at the gun, hidden: not in a hand yet";
    }
    // SAFETY: the rig's published flag, read on the game thread.
    let left = unsafe { cvr_rig::vrik::weapon_arm::cvr_anim_weapon_in_left_hand() };
    let base = super::weapon::muzzle_world_pose(&gun).map_or(grip, |(muzzle, _)| m::blend(grip, muzzle, m::ALONG));
    let side = m::side(mode(), left);
    let at = m::beside(base, eye(), side, m::GAP_M, m::HEIGHT_M);
    let world = [at[0], at[1], at[2], 1.0];
    let p = cvr_render::world_markers::screen_point(world);
    if !m::in_view(p, s.hidden_out) {
        // out of view: hidden, still ours (giving it back would flip it between the HUD and the gun as you move)
        hide_holder(s, was_moved);
        return "at the gun, hidden: out of view";
    }
    s.hidden_out = false;
    ink::margin(&container, 0.0, 0.0, 0.0, 0.0);
    set_enum(&container, "SetVAlign", "inkEVerticalAlign", "Center");
    let edge = f64::from(m::edge(side));
    ink::v2(&holder, "SetAnchorPoint", edge, 0.5);
    ink::v2(&holder, "SetRenderTransformPivot", edge, 0.5);
    let c = m::canvas_point(p, grid);
    ink::move_to(&holder, f64::from(c[0]), f64::from(c[1]));
    ink::opacity(&holder, if root.is_null() { 1.0 } else { f64::from(ink::get::<f32>(&root, "GetOpacity", &[]).unwrap_or(1.0)) });
    ink::visible(&holder, true);
    pin(&holder, world);
    s.shown = true;
    match (left, side > 0.0) {
        (true, false) => "AT THE GUN, left hand, to its left (outside)",
        (true, true) => "AT THE GUN, left hand, to its right (inside)",
        (false, true) => "AT THE GUN, right hand, to its right (outside)",
        (false, false) => "AT THE GUN, right hand, to its left (inside)",
    }
}
/// The out-of-ammo blink: the count's opacity from the ping-pong while the game's rule holds and ours shows.
fn blink(s: &mut State) {
    let roster = s.roster.lock();
    let target = if s.shown && moved(s) && !roster.is_null() && out_of_ammo(&roster) { ammo_text(&roster) } else { Handle::null() };
    if target.is_null() {
        stop_blink(s);
        return;
    }
    let now = super::belt::now();
    if !same(&s.blink_target, &target) {
        stop_blink(s);
        s.blink_target = WeakHandle::from_handle(&target);
        s.blink_since = now;
        cvr_host::log!("[weapon-readout] out-of-ammo blink started at the gun\n");
    }
    ink::opacity(&target, f64::from(m::blink_opacity(now - s.blink_since)));
}
fn stop_blink(s: &mut State) {
    if s.blink_target.alive_instance().is_null() {
        s.blink_target = WeakHandle::null();
        return;
    }
    ink::opacity(&s.blink_target.lock(), 1.0);
    s.blink_target = WeakHandle::null();
    cvr_host::log!("[weapon-readout] out-of-ammo blink stopped\n");
}

// ---------------------------------------------------------------- the launcher's charges
fn launcher_holder(s: &mut State, layer: &Handle) -> Handle {
    let h = s.launcher.holder.lock();
    if !h.is_null() {
        return h;
    }
    let holder = new_holder(layer, LAUNCHER_HOLDER);
    if holder.is_null() {
        return holder;
    }
    // the count, then a column: the name above "/most"
    let count = ink::text(&holder, 0.0, 0.0, 0.0, 0.0, "", LAUNCHER_DIGITS, ACCENT, "left", false, Some("Medium"));
    set_enum(&count, "SetVAlign", "inkEVerticalAlign", "Center");
    let column = ink::new("inkVerticalPanel");
    set_enum(&column, "SetVAlign", "inkEVerticalAlign", "Center");
    ink::margin(&column, 12.0, 0.0, 0.0, 0.0);
    rt::call(&column, "SetInteractive", &[A::B(false)]);
    ink::reparent(&column, &holder);
    let name = ink::text(&column, 0.0, 0.0, 0.0, 0.0, "", LAUNCHER_LABEL, LABEL, "left", false, Some("Medium"));
    let most = ink::text(&column, 0.0, 0.0, 0.0, 0.0, "", LAUNCHER_LABEL * 2.0, LABEL, "left", false, Some("Medium"));
    s.launcher = Launcher {
        holder: WeakHandle::from_handle(&holder),
        count: WeakHandle::from_handle(&count),
        most: WeakHandle::from_handle(&most),
        name: WeakHandle::from_handle(&name),
        record: 0,
        shown: None,
        hidden: true,
    };
    holder
}
fn hide_launcher(s: &mut State) {
    if !s.launcher.hidden {
        unpin_and_hide(&s.launcher.holder.lock());
    }
    s.launcher.hidden = true;
}
/// The launcher's charges beside the left palm while it is out (the line logged when it changes; "" for none).
fn launcher(s: &mut State) -> &'static str {
    let pl = if on() { super::belt::player() } else { Handle::null() };
    let left = if pl.is_null() { Handle::null() } else { super::belt::in_slot(&pl, "AttachmentSlots.WeaponLeft") };
    let out = super::menu_rt::is_a(&left, "WeaponObject") && super::melee::weapon_is_type(&left, "Cyb_Launcher");
    let roster = s.roster.lock();
    if !out || roster.is_null() {
        hide_launcher(s);
        return "";
    }
    let Some((layer, grid)) = layer_ready(s, &roster) else {
        hide_launcher(s);
        return "launcher: hidden, our canvas is not ready";
    };
    let holder = launcher_holder(s, &layer);
    let Some(palm) = palm(0).filter(|_| !holder.is_null()) else {
        hide_launcher(s);
        return "launcher: hidden, no left palm";
    };
    let record = super::melee::item_id(&left)[0];
    if record != s.launcher.record {
        s.launcher.record = record;
        let rec = rt::static_obj("TweakDBInterface", "GetItemRecord", &[A::Name(record)]);
        // as the VR menu names items (menu_invdata, menu_crafting): the record's DisplayName key, then its text
        let key = super::menu_rt::id(&rec, "DisplayName", &[]);
        let name = rt::global_call("GetLocalizedItemNameByCName", &[A::Name(key)]).map(|o| Val::of(&o).text()).unwrap_or_default();
        ink::set_text(&s.launcher.name.lock(), &name);
    }
    let charges = rt::num(&pl, "GetProjectileLauncherCharges", &[]).unwrap_or(0.0) as i64;
    let most = super::belt::entity_hash(&pl).map_or(0.0, |e| super::melee::stat(e, "ProjectileLauncherMaxCharges")) as i64;
    if s.launcher.shown != Some((charges, most)) {
        s.launcher.shown = Some((charges, most));
        ink::set_text(&s.launcher.count.lock(), &charges.to_string());
        ink::set_text(&s.launcher.most.lock(), &if most > 0 { format!("/{most}") } else { String::new() });
    }
    // the left arm: its outside is the view's left, its inside the right (the same choice as the gun's)
    let side = m::side(mode(), true);
    let at = m::beside(palm, eye(), side, m::GAP_M, m::HEIGHT_M);
    let world = [at[0], at[1], at[2], 1.0];
    let p = cvr_render::world_markers::screen_point(world);
    if !m::in_view(p, s.launcher.hidden) {
        hide_launcher(s);
        return "launcher: hidden, the palm is out of view";
    }
    s.launcher.hidden = false;
    let edge = f64::from(m::edge(side));
    ink::v2(&holder, "SetAnchorPoint", edge, 0.5);
    ink::v2(&holder, "SetRenderTransformPivot", edge, 0.5);
    let c = m::canvas_point(p, grid);
    ink::move_to(&holder, f64::from(c[0]), f64::from(c[1]));
    ink::visible(&holder, true);
    pin(&holder, world);
    "launcher: AT THE LEFT PALM, to its left"
}

pub(super) fn tick(_dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    // nothing until the readout's controller has been seen
    let Some(s) = g.as_mut() else { return };
    let report = place(s);
    // where the readout is: written on each change (a release log too, as the first in-game test needed DEBUG for it)
    if report != s.report {
        cvr_host::log!("[weapon-readout] {report}\n");
        s.report = report;
    }
    blink(s);
    let launcher = launcher(s);
    if launcher != s.launcher_report {
        if !launcher.is_empty() {
            cvr_host::log!("[weapon-readout] {launcher}\n");
        }
        s.launcher_report = launcher;
    }
}
/// Everything given back (the readout to its home, the anchors cleared) and every handle dropped. Skipped if reached
/// from inside one of the tick's own script calls (the state holds only weak handles; the next release drops them).
fn release(why: &str) {
    let Some(mut g) = hook_state() else { return };
    if let Some(s) = g.as_mut() {
        give_back(s, why);
        hide_launcher(s);
    }
    *g = None;
}
pub(super) fn detach() {
    release("the session is ending");
}
pub(super) fn shutdown() {
    release("the game is shutting down");
}
