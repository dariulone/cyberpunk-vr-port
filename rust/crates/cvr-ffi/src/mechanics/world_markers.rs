//! CyberpunkVRPort_Cyberware's world markers: the HUD's markers drawn where their thing is in the world.
//!
//! - The cyberware breach marker: the tracked breach's world point (the player's breach finder) projected by the plugin
//!   (VRWorldMarkerScreenPoint) for the controller's screen position and fluff, its canvas at half scale, the root
//!   anchored there (VRWorldMarkerAnchor); its canvas and anchor kept for VRBreachGeometry.
//! - NPC nameplates, damage digits, accumulated damage digits and chatter lines take their projection from the plugin
//!   (VRWorldMarkerProjection); mappins put nothing into the nameplate's slot, and the hostile stealth, quest and
//!   quickhack mappins project to screen space when their nameplate shows.
use super::lobby_rtti::{self as rt, A};
use super::menu_rt as r;
use crate::script_call::Value;
use crate::script_hooks::{Call, HookFn, Kind};
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::Mutex;

/// The breach controller's canvas (its breachCanvasWRef) and anchor, the visible flag.
struct Breach {
    canvas: Option<WeakHandle>,
    anchor: [f32; 4],
    visible: bool,
}
// SAFETY: the weak handle is used on the game's main thread only.
unsafe impl Send for Breach {}
static BREACH: Mutex<Breach> = Mutex::new(Breach { canvas: None, anchor: [0.0; 4], visible: false });

fn native_v4(name: &str, v: [f32; 4]) -> [f32; 4] {
    super::belt::native::<[f32; 4]>(name, &[Value::Ptr(v.as_ptr().cast())]).unwrap_or([0.0; 4])
}
/// gameaiCyberwareBreachGameController.OnBreachDataChanged (after).
fn breach_changed(call: &mut Call) {
    let this = call.this();
    let params = call.arg_variant_handle(0);
    let tracking = !params.is_null() && rt::field(&params, "tracking").is_some_and(|v| v.bool());
    let visible = tracking && rt::field(&params, "visible").is_some_and(|v| v.bool());
    BREACH.lock().unwrap_or_else(|p| p.into_inner()).visible = visible;
    // its name in the RTTI (the script dump's m_breachCanvasWRef is the decompiler's): looked up as the dump has it the
    // canvas was never found and the diamond kept the game's placement, sliding with the head
    let Ok(canvas) = super::world_touch::widget_ref(&this, "breachCanvasWRef") else { return };
    if canvas.is_null() {
        return;
    }
    let mut world = [0.0f32; 4];
    let pl = super::belt::player();
    if tracking && !pl.is_null() {
        let finder = r::o(&pl, "GetBreachFinderComponent", &[]);
        let breach = r::o(&finder, "GetTrackedBreachComponent", &[]);
        if let Some(p) = rt::call(&breach, "GetPosition", &[]) {
            // SAFETY: a Vector4 result.
            world = unsafe { *(p.as_ptr() as *const [f32; 4]) };
            world[3] = 1.0;
        }
    }
    let mut screen = [0.0f32; 4];
    if world[3] > 0.5 {
        screen = native_v4("VRWorldMarkerScreenPoint", world);
        if screen[3] > 0.5 {
            let v2 = [screen[0], screen[1]];
            super::lobby_ink::call(&this, "ChangeScreenPosition", &[Value::Ptr(v2.as_ptr().cast())]);
            let radius = rt::field(&params, "radius").and_then(|v| v.num()).unwrap_or(0.0);
            super::lobby_ink::call(&this, "ChangeFluff", &[Value::Ptr(v2.as_ptr().cast()), Value::Float(radius as f32)]);
        }
    }
    // a line each time the outcome changes: what the placement was made from, or why the game's stays
    let outcome = (params.is_null(), tracking, world[3] > 0.5, screen[3] > 0.5);
    static SAID: Mutex<Option<(bool, bool, bool, bool)>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    if *said != Some(outcome) {
        *said = Some(outcome);
        cvr_host::vlog!(
            "[world-markers] breach: parameters {}, tracking {tracking}, breach point {:?}, UI camera point {:?}
",
            if params.is_null() { "not read" } else { "read" },
            world,
            screen
        );
    }
    drop(said);
    super::lobby_ink::v2(&canvas, "SetScale", 0.9, 0.9);
    {
        let mut b = BREACH.lock().unwrap_or_else(|p| p.into_inner());
        b.canvas = Some(WeakHandle::from_handle(&canvas));
        b.anchor = world;
    }
    let root = rt::obj(&this, "GetRootWidget", &[]);
    super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&root), Value::Ptr(world.as_ptr().cast())]);
}
fn projection(widget: &Handle, projection: &Handle) {
    super::belt::native::<()>("VRWorldMarkerProjection", &[Value::Handle(widget), Value::Handle(projection)]);
}
/// NpcNameplateGameController.OnScreenProjectionUpdate (after): the nameplate's projection (the device one for a
/// device) to the plugin.
fn nameplate(call: &mut Call) {
    let this = call.this();
    let field = |f: &str| rt::field(&this, f).map(|v| v.handle()).unwrap_or_else(Handle::null);
    let main = field("m_nameplateProjection");
    let mut selected = Handle::null();
    if !main.is_null() && !r::o(&main, "GetEntity", &[]).is_null() {
        selected = main;
        let buffered = field("m_bufferedGameObject");
        if !buffered.is_null() && r::b(&buffered, "IsDevice", &[]) {
            selected = field("m_nameplateProjectionDevice");
        }
    }
    if let Ok(w) = super::world_touch::widget_ref(&this, "projection") {
        projection(&w, &selected);
    }
}
fn no_nameplate_slot(call: &mut Call) {
    let null = [0u8; 16];
    call.set_result_from(null.as_ptr().cast());
}
fn screen_space(this: &Handle, scale: bool) {
    if scale {
        rt::call(this, "OverrideScaleByDistance", &[A::B(true)]);
    }
    rt::call(this, "SetProjectToScreenSpace", &[A::B(true)]);
}
fn stealth_nameplate(call: &mut Call) {
    let this = call.this();
    let f = |n: &str| rt::field(&this, n).is_some_and(|v| v.bool());
    if call.arg_bool(0) && (f("m_isAggressive") || f("m_isHostile") || f("m_isTurret")) {
        screen_space(&this, true);
    }
}
fn quest_nameplate(call: &mut Call) {
    if call.arg_bool(0) {
        screen_space(&call.this(), true);
    }
}
fn quickhack_nameplate(call: &mut Call) {
    if call.arg_bool(0) {
        screen_space(&call.this(), false);
    }
}
fn digit_projection(call: &mut Call) {
    let this = call.this();
    let root = rt::field(&this, "m_rootWidget").map(|v| v.handle()).unwrap_or_else(Handle::null);
    projection(&root, &call.arg_handle(0));
}
fn chatter_projection(call: &mut Call) {
    let this = call.this();
    let p = rt::field(&this, "m_projection").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if !p.is_null() {
        let root = rt::field(&this, "m_rootWidget").map(|v| v.handle()).unwrap_or_else(Handle::null);
        projection(&root, &p);
    }
}
/// VRBreachGeometry: the breach canvas's scale and size, and its anchor (empty without the canvas).
#[allow(dead_code)]
pub(super) fn breach_geometry() -> Vec<[f32; 4]> {
    let b = BREACH.lock().unwrap_or_else(|p| p.into_inner());
    let Some(c) = b.canvas.as_ref().map(WeakHandle::lock).filter(|h| !h.is_null()) else { return Vec::new() };
    let v2 = |f: &str| super::belt::m::<[f32; 2]>(&c, f, &[]).unwrap_or([0.0; 2]);
    let (s, z) = (v2("GetScale"), v2("GetSize"));
    vec![[s[0], s[1], z[0], z[1]], b.anchor]
}

/// gameCameraSystem.ProjectPoint (after). Under the engine's stereo the HUD canvas is laid out for one eye through
/// that eye's narrowed camera, while ProjectPoint answers through the plain one: half the angle across. The game's
/// scripts never call it; mods do, to place HUD widgets -- NightCoop's player markers among them, which slid off
/// their partner as the head turned. The point the UI's own camera gives the canvas (VRWorldMarkerScreenPoint, y
/// down) is answered instead, in ProjectPoint's terms (y up, its depth kept). Without a fresh UI camera, or for a
/// point the plain camera cannot project (w 0), the game's answer stays.
fn project_point(call: &mut Call) {
    let Some((arg, _)) = call.arg(0) else { return };
    // SAFETY: the Vector4 argument.
    let world = unsafe { *(arg as *const [f32; 4]) };
    let Some((out, _)) = call.result() else { return };
    // SAFETY: the Vector4 result.
    let mut point = unsafe { *(out as *const [f32; 4]) };
    if point[3] <= 0.5 {
        return;
    }
    let ui = native_v4("VRWorldMarkerScreenPoint", [world[0], world[1], world[2], 1.0]);
    if ui[3] <= 0.5 {
        return;
    }
    point[0] = ui[0];
    point[1] = -ui[1];
    call.set_result_from(point.as_ptr().cast());
}

/// NightCoop's player markers, found in the HUD window: (the marker canvas, its partner's nickname).
struct CoopMarkers {
    markers: Vec<(WeakHandle, String)>,
    scanned: Option<std::time::Instant>,
}
// SAFETY: the weak handles are used on the game's main thread only.
unsafe impl Send for CoopMarkers {}
static COOP_MARKERS: Mutex<CoopMarkers> = Mutex::new(CoopMarkers { markers: Vec::new(), scanned: None });
/// How high over a partner's body its marker is anchored, m: the depth the marker is lifted to (the marker stays where
/// NightCoop's projection puts it on the canvas; only its distance comes from here).
const COOP_MARKER_HEIGHT: f32 = 2.0;

/// A partner of the session: (nickname, the point its marker is anchored at).
fn coop_partners() -> Vec<(String, [f32; 4])> {
    let Some(peers) = rt::static_call("NightCoopSdk", "Peers", &[]) else { return Vec::new() };
    let peers = rt::Val::of(&peers);
    let mut out = Vec::new();
    for i in 0..peers.len() {
        let Some(peer) = peers.at(i).and_then(|v| v.num()) else { continue };
        let name = rt::static_call("NightCoopSdk", "PeerName", &[A::N(peer)]).map(|o| rt::Val::of(&o).text()).unwrap_or_default();
        let Some(body) = rt::static_call("NightCoopSdk", "PartnerBody", &[A::N(peer)]) else { continue };
        // SAFETY: an EntityID result: its hash first.
        let id = unsafe { *(body.as_ptr() as *const u64) };
        if name.is_empty() || id == 0 {
            continue;
        }
        let Ok(entity) = super::find_entity(id) else { continue };
        if entity.is_null() {
            continue;
        }
        let Some(p) = rt::call(&entity, "GetWorldPosition", &[]) else { continue };
        // SAFETY: a Vector4 result.
        let p = unsafe { *(p.as_ptr() as *const [f32; 4]) };
        out.push((name, [p[0], p[1], p[2] + COOP_MARKER_HEIGHT, 1.0]));
    }
    out
}
/// The HUD window (the top of a HUD controller's root).
fn hud_window() -> Handle {
    let layer = crate::engine_objects::layer_wrapper(red4ext_abi::cname::CName::hashed("inkHUDLayer").0);
    if layer.is_null() {
        return Handle::null();
    }
    let Ok(controllers) = super::hud_panel::game_controllers(&layer) else { return Handle::null() };
    for c in controllers.iter().filter(|c| !c.is_null()) {
        let mut w = rt::obj(c, "GetRootWidget", &[]);
        for _ in 0..32 {
            if w.is_null() {
                break;
            }
            let parent = rt::obj(&w, "GetParentWidget", &[]);
            if parent.is_null() {
                return w;
            }
            w = parent;
        }
    }
    Handle::null()
}
fn children(w: &Handle) -> Vec<Handle> {
    // SAFETY: the widget, held.
    if w.is_null() || unsafe { crate::script_call::find_function(w.instance, "GetNumChildren", 0) }.is_none() {
        return Vec::new();
    }
    let n = rt::num(w, "GetNumChildren", &[]).unwrap_or(0.0) as i32;
    (0..n).map(|i| rt::obj(w, "GetWidgetByIndex", &[A::N(f64::from(i))])).filter(|c| !c.is_null()).collect()
}
/// NightCoop's markers under the HUD window: a nickname text's parent, in a child of the window other than the HUD's
/// own Root, two levels down at most.
fn scan_coop_markers(names: &[&str]) -> Vec<(WeakHandle, String)> {
    let window = hud_window();
    let mut found = Vec::new();
    for layer in children(&window) {
        if rt::call(&layer, "GetName", &[]).map(|o| rt::Val::of(&o).text()).as_deref() == Some("Root") {
            continue;
        }
        for marker in children(&layer) {
            for part in children(&marker) {
                if rt::call(&part, "GetClassName", &[]).map(|o| rt::Val::of(&o).text()).as_deref() != Some("inkTextWidget") {
                    continue;
                }
                let text = rt::call(&part, "GetText", &[]).map(|o| rt::Val::of(&o).text()).unwrap_or_default();
                if let Some(name) = names.iter().find(|n| **n == text) {
                    found.push((WeakHandle::from_handle(&marker), (*name).to_string()));
                }
            }
        }
    }
    found
}
/// Every frame in a NightCoop session: each partner's marker anchored at its partner (VRWorldMarkerAnchor), as the
/// breach marker is -- the port lifts it to that depth in each eye instead of leaving it on the flat HUD in one place
/// for both. A partner off the canvas or behind has no marker (NightCoop's edge marker is not drawn).
pub(super) fn coop_markers_tick() {
    if !cvr_rig::vrik::nightcoop::loaded() || rt::static_num("NightCoopSdk", "InSession", &[]).is_none_or(|v| v == 0.0) {
        return;
    }
    let partners = coop_partners();
    let mut s = COOP_MARKERS.lock().unwrap_or_else(|p| p.into_inner());
    let stale = s.scanned.is_none_or(|t| t.elapsed().as_secs_f64() > 1.0)
        || s.markers.iter().any(|(m, _)| m.lock().is_null())
        || s.markers.len() < partners.len();
    if stale {
        let names: Vec<&str> = partners.iter().map(|(n, _)| n.as_str()).collect();
        s.markers = scan_coop_markers(&names);
        s.scanned = Some(std::time::Instant::now());
    }
    let mut anchored = 0usize;
    for (marker, name) in &s.markers {
        let marker = marker.lock();
        let Some((_, point)) = partners.iter().find(|(n, _)| n == name) else { continue };
        if marker.is_null() {
            continue;
        }
        let screen = native_v4("VRWorldMarkerScreenPoint", *point);
        let on_canvas = screen[3] > 0.5 && screen[0].abs() <= 1.0 && screen[1].abs() <= 1.0;
        // off the canvas or behind: not drawn (NightCoop holds it at the screen's edge, which in the headset is a
        // marker on the HUD that points nowhere)
        let anchor = [point[0], point[1], point[2], if on_canvas { 1.0 } else { -1.0 }];
        super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&marker), Value::Ptr(anchor.as_ptr().cast())]);
        anchored += on_canvas as usize;
    }
    // a line each time what is found changes (partners, markers in the HUD window, anchored on the canvas)
    let seen = (partners.len(), s.markers.len(), anchored.min(1));
    static SAID: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    if *said != Some(seen) {
        *said = Some(seen);
        cvr_host::log!("[world-markers] NightCoop: {} partner(s), {} marker(s) in the HUD window, {} anchored at a partner\n", seen.0, seen.1, anchored);
    }
}

// ---- Smart-Link stereo target lock-on markers (no HUD square crosshair, yes 3D stereo target markers)
struct SmartTarget {
    widget: WeakHandle,
    entity_id: u64,
    bone_name: u64,
    state: i32,
}
struct SmartState {
    targets: Vec<SmartTarget>,
    controller: Option<WeakHandle>,
    params_calls: u64,
    has_smart_link: bool,
    /// The game shows its smart HUD for the drawn gun (`smartLinkFirmwareOnline`): Smart Link is installed, and the gun
    /// isn't one of those without a smart HUD (`ShouldIgnoreSmartUI`).
    hud_online: bool,
    last_raw_targets: usize,
}
// SAFETY: weak handles are created, locked, and dropped exclusively on the game's main thread.
unsafe impl Send for SmartTarget {}
unsafe impl Send for SmartState {}
static SMART_STATE: Mutex<SmartState> = Mutex::new(SmartState {
    targets: Vec::new(),
    controller: None,
    params_calls: 0,
    has_smart_link: false,
    hud_online: false,
    last_raw_targets: 0,
});

// ---- "The eyes choose, the barrel decides": how a smart target the barrel can't take yet is drawn
/// The lock marker's corners (`raBucket` > `all_elements` > `square_to_rhombus` > `a`-`d`, `master_crosshair` parts
/// `smart_riffle_a`-`d`) take their tint from the style colour `MainColors.Red` in `crosshair_smart_rifle.inkwidget`;
/// a held target's corners are bound to `MainColors.Grey` instead, so a style refresh keeps the colour chosen and the
/// player's colour settings still apply.
const CORNER_STYLE_RED: &str = "MainColors.Red";
const CORNER_STYLE_GREY: &str = "MainColors.Grey";
/// What a pooled marker widget was last given.
struct ReachLook {
    widget: WeakHandle,
    /// its pieces, looked up by name once; None until they are there
    parts: Option<ReticleParts>,
    held: bool,
    /// Updates in a row this reticle's point has been Targetable (stops counting at SETTLE_UPDATES).
    targetable_updates: u8,
}
/// The pieces of a reticle the port touches: the corner box (`square_to_rhombus`), its corners `a`-`d`, and what the
/// `locking` animation shows (the centre "+", the red fill).
struct ReticleParts {
    square: WeakHandle,
    corners: Vec<WeakHandle>,
    shown_by_locking: Vec<WeakHandle>,
}
// SAFETY: the weak handles are made, locked and dropped on the game's main thread only.
unsafe impl Send for ReachLook {}
static REACH_LOOKS: Mutex<Vec<ReachLook>> = Mutex::new(Vec::new());
/// For this many updates after a point turns Targetable its reticle is put back to the open square without asking first
/// (an animation stopped in its first instant has turned nothing yet); after that only when found turned.
const SETTLE_UPDATES: u8 = 30;

/// A Targetable reticle always looks the same: the open square. The game's `Crosshair_Smart_Rifl_Bucket.SetData` does
/// nothing for a Targetable point, so the closing animation a Locking point started (`m_lockingAnimationProxy`, the
/// square turning into a diamond) plays on to its end when the lock doesn't finish, with its lock sounds still due.
/// Here, as the game's own `ResetData` does: both animations stopped and their fields emptied (so a later Locking
/// starts afresh), the lock's sounds cancelled; then the shape itself is set (open_shape), whatever the stop left.
fn settle_reticle(w: &Handle, parts: &ReticleParts, force: bool) {
    let ctrl = rt::obj(w, "GetController", &[]);
    if !ctrl.is_null() {
        for name in ["m_lockingAnimationProxy", "m_unlockingAnimationProxy"] {
            // SAFETY: the controller's own strong `inkAnimProxy` field (asked for as a handle: instance, counts), taken
            // out in place with a null left behind; the handle taken holds that field's reference and releases it when
            // dropped.
            let proxy = unsafe {
                let handle = red4ext_abi::rtti::RttiKind::Handle as u8;
                let Some(slot) = crate::script_call::property_of_kind(ctrl.instance, name, handle) else { continue };
                let slot = slot.cast::<Handle>();
                if (*slot).is_null() {
                    continue;
                }
                core::ptr::replace(slot, Handle::null())
            };
            rt::call(&proxy, "GotoStartAndStop", &[]);
            if name == "m_lockingAnimationProxy" {
                // the sounds StartLocking scheduled for this lock (`m_activeCallbacks`)
                let delays = r::static_gi("GameInstance", "GetDelaySystem", &[])
                    .map(|o| rt::Val::of(&o).handle())
                    .unwrap_or_else(Handle::null);
                if !delays.is_null() {
                    rt::call(&ctrl, "ClearCallbacks", &[A::H(&delays)]);
                }
            }
        }
    }
    open_shape(parts, force);
}

/// The reticle's shape put back to the open square directly: what the `locking` animation moves (the corner box turned
/// 45 degrees, each corner pulled 13 px inward, the centre "+" shown) at its start values, and the red fill hidden as
/// the widget file has it. Without `force`, only when the box is found turned (one read an update).
fn open_shape(parts: &ReticleParts, force: bool) {
    let square = parts.square.lock();
    if square.is_null() {
        return;
    }
    if !force && super::belt::m::<f32>(&square, "GetRotation", &[]).unwrap_or(0.0).abs() < 0.5 {
        return;
    }
    super::lobby_ink::call(&square, "SetRotation", &[Value::Float(0.0)]);
    for c in parts.corners.iter().map(WeakHandle::lock).filter(|c| !c.is_null()) {
        super::lobby_ink::v2(&c, "SetTranslation", 0.0, 0.0);
    }
    for x in parts.shown_by_locking.iter().map(WeakHandle::lock).filter(|x| !x.is_null()) {
        super::lobby_ink::opacity(&x, 0.0);
    }
}

/// A reticle's pieces by their names in the widget file; None while its corner box isn't there.
fn reticle_parts(w: &Handle) -> Option<ReticleParts> {
    let elements = named_child(w, "all_elements");
    let square = named_child(&elements, "square_to_rhombus");
    if square.is_null() {
        return None;
    }
    let weak = |h: Handle| (!h.is_null()).then(|| WeakHandle::from_handle(&h));
    Some(ReticleParts {
        corners: ["a", "b", "c", "d"].iter().filter_map(|n| weak(named_child(&square, n))).collect(),
        shown_by_locking: [named_child(&elements, "dot"), named_child(&square, "fill_red")].into_iter().filter_map(weak).collect(),
        square: WeakHandle::from_handle(&square),
    })
}

fn named_child(w: &Handle, name: &str) -> Handle {
    children(w)
        .into_iter()
        .find(|c| rt::call(c, "GetName", &[]).is_some_and(|o| rt::Val::of(&o).text().eq_ignore_ascii_case(name)))
        .unwrap_or_else(Handle::null)
}

fn reach_look(w: &Handle, state: i32) {
    // Visible (1) targets never reach the crosshair: the engine drops them first (0x254BAB0)
    let held = state == 2;
    let mut looks = REACH_LOOKS.lock().unwrap_or_else(|p| p.into_inner());
    // widgets that are gone are forgotten, so a new one at a reused address starts from the game's own look
    looks.retain(|l| !l.widget.alive_instance().is_null());
    let at = match looks.iter().position(|l| l.widget.alive_instance() == w.instance) {
        Some(i) => i,
        None => {
            looks.push(ReachLook { widget: WeakHandle::from_handle(w), parts: None, held: false, targetable_updates: 0 });
            looks.len() - 1
        }
    };
    let look = &mut looks[at];
    if look.parts.as_ref().is_none_or(|p| p.square.alive_instance().is_null()) {
        look.parts = reticle_parts(w);
    }
    let Some(parts) = look.parts.as_ref() else { return };
    if held {
        settle_reticle(w, parts, look.targetable_updates < SETTLE_UPDATES);
        look.targetable_updates = (look.targetable_updates + 1).min(SETTLE_UPDATES);
    } else {
        look.targetable_updates = 0;
    }
    if look.held != held {
        let colour = if held { CORNER_STYLE_GREY } else { CORNER_STYLE_RED };
        let property = red4ext_abi::cname::CName::hashed("tintColor").0;
        let path = red4ext_abi::cname::CName::hashed(colour).0;
        for c in parts.corners.iter().map(WeakHandle::lock).filter(|c| !c.is_null()) {
            rt::call(&c, "BindProperty", &[A::Name(property), A::Name(path)]);
        }
        look.held = held;
    }
}

// ---- "The eyes choose": the targeting frame in V's vision, a widget of the port's own with the game's own layout
// The game's own frame lives inside the smart crosshair and takes part in all that happens to it (the game's sizes
// each update, the scale its roots get from the depth of what is in view, the hiding walks, the mask), and a copy of
// the game's widget brings the crosshair's controller with it, which resizes it the same way. So
// the game's frame stays hidden as in 0.3.1.5 and this one is drawn instead: the same widgets with the same layout
// rules as `crosshair_smart_rifle.inkwidget` has them (FRAME_TREE, generated from the game's file), no controller,
// under the HUD's window, where nothing else moves it. The game's layout arranges it as it arranges its own.
const FRAME_ATLAS: &str = r"base\gameplay\gui\widgets\crosshair\smart_rifle\arghtlas_smargun.inkatlas";
const DOT_ATLAS: &str = r"base\gameplay\gui\widgets\crosshair\master_crosshair.inkatlas";
/// The scale our root draws the game's layout at. The game's own moves with the depth of what is in view (its roots'
/// scales multiplied: 0.537 to 0.86); this is near its largest, where the three lines of the small marks stay apart. At
/// 0.537 they run together into dots.
const ART: f64 = 0.84;
/// How far away the frame is drawn in stereo: about a metre, so it feels like looking through a screen in V's vision.
/// Its size is set by angle, so the distance doesn't change how big it looks.
const FRAME_DEPTH: f32 = 1.0;
/// Seconds the frame takes to fade in when it appears (the game's crosshair intro takes as long).
const FRAME_FADE: f32 = 0.25;

/// One widget of the game's frame as its file has it: depth under the crosshair's root, class, name, size, fit to
/// content, anchor and anchor point, margin (left, top, right, bottom), alignments, size rule and coefficient,
/// translation, opacity, atlas (0 none, 1 the smart gun's, 2 the crosshairs'), texture part, nine-slice, the brush's
/// tiling and mirroring, the content's alignments, text with its font size, style, tracking and alignments, tint.
/// Every other property of these widgets is at its default in the file.
struct N {
    d: u8,
    class: &'static str,
    name: &'static str,
    size: [f32; 2],
    fit: bool,
    anchor: &'static str,
    ap: [f32; 2],
    m: [f32; 4],
    h: &'static str,
    v: &'static str,
    rule: &'static str,
    coef: f32,
    tr: [f32; 2],
    op: f32,
    atlas: u8,
    part: &'static str,
    nine: bool,
    tile: &'static str,
    mirror: &'static str,
    ch: &'static str,
    cv: &'static str,
    text: &'static str,
    font: i32,
    fstyle: &'static str,
    track: i32,
    tah: &'static str,
    tav: &'static str,
    tint: [f32; 3],
}
/// `crosshair_smart_rifle.inkwidget` (game 2.5), library item `Root`, without what isn't the frame (`holderLock`,
/// `holderRoot`, `wmrk`, `dotContainer`, `sizeBuffer`, `reticle_no_smart_link`): written out by a script from the
/// file's own values, in the file's order (a parent before its children). Not edited by hand.
#[rustfmt::skip]
const FRAME_TREE: [N; 63] = [
    N { d: 0, class: "inkFlexWidget", name: "smartGun", size: [100.0, 100.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 1.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 1, class: "inkFlexWidget", name: "smartGunFrame", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 2, class: "inkVerticalPanelWidget", name: "smartGunFrame", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 3, class: "inkHorizontalPanelWidget", name: "smartGunFrameTop", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkImageWidget", name: "smartGunFrameTopLeft", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 26.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFrameTopLeft", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 4, class: "inkImageWidget", name: "smartGunFrameTopRight", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 26.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFrameTopRight", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 3, class: "inkHorizontalPanelWidget", name: "smartGunFrameBottom", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkImageWidget", name: "smartGunFrameBottomLeft", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFrameBottomLeft", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 4, class: "inkImageWidget", name: "smartGunFrameBottomRight", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFrameBottomRight", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 1, class: "inkFlexWidget", name: "smartGunBG", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 0.325, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 2, class: "inkImageWidget", name: "smartGunFrameTopLeft", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 26.0, 0.0, 42.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.015, atlas: 1, part: "dotgrid", nine: false, tile: "Both", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 2, class: "inkVerticalPanelWidget", name: "smartGunBG", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 0.017, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 3, class: "inkHorizontalPanelWidget", name: "smartBgTop", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkImageWidget", name: "smartBgTopLeft", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgTopLeft", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 4, class: "inkImageWidget", name: "smartBgTopCenter", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgTopCenter", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 4, class: "inkImageWidget", name: "smartBgTopRight", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgTopRight", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 3, class: "inkHorizontalPanelWidget", name: "smartBgBottom", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkImageWidget", name: "smartBgBottomLeft", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgBottomLeft", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 4, class: "inkImageWidget", name: "smartBgBottomCenter", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgBottomCenter", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 4, class: "inkImageWidget", name: "smartBgBottomRight", size: [400.0, 889.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartBgBottomRight", nine: true, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.070588, 0.780392, 0.654902] },
    N { d: 1, class: "inkVerticalPanelWidget", name: "smartGunFluff", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 2, class: "inkHorizontalPanelWidget", name: "smartGunFluffTop", size: [0.0, 0.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 3, class: "inkVerticalPanelWidget", name: "smartGunFluffTopLeft", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkHorizontalPanelWidget", name: "ldl", size: [0.0, 36.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Top", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkFlexWidget", name: "ldlBuffer", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.368627, 0.964706, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "ldlLed", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 4.0, 0.0, 0.0], h: "Left", v: "Top", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 0.05, atlas: 1, part: "smartFluffLed", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 4, class: "inkVerticalPanelWidget", name: "smartGunFluffTopLeft", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkFlexWidget", name: "smartGunFluffTopLeftTop", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 6, class: "inkImageWidget", name: "smartBG-bottomLeft", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Center", v: "Bottom", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentVert", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 5, class: "inkFlexWidget", name: "smartGunFluffTopLeftBottom", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 3.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.368627, 0.964706, 1.0] },
    N { d: 3, class: "inkVerticalPanelWidget", name: "smartGunFluffTopCenter", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkHorizontalPanelWidget", name: "cmc", size: [0.0, 36.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Top", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "cmcLeftLed", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [24.0, 4.0, 0.0, 0.0], h: "Left", v: "Center", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentHori", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 5, class: "inkFlexWidget", name: "cmcCenter", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 6, class: "inkVerticalPanelWidget", name: "cmcCenterContainer", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 7, class: "inkTextWidget", name: "cmcText", size: [100.0, 32.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 4.0, 0.0, 4.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Center", cv: "Fill", text: "000", font: 18, fstyle: "Semi-Bold", track: 2, tah: "Center", tav: "Top", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 7, class: "inkImageWidget", name: "cmcRuler", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 2.0, 0.0, 0.0], h: "Fill", v: "Top", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffRuler", nine: false, tile: "Horizontal", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 5, class: "inkImageWidget", name: "cmcRightLed", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 4.0, 24.0, 0.0], h: "Right", v: "Center", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentHori", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 3, class: "inkVerticalPanelWidget", name: "smartGunFluffTopRight", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkHorizontalPanelWidget", name: "ldr", size: [0.0, 36.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Top", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "ldlLed", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 4.0, 0.0, 0.0], h: "Right", v: "Top", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 0.05, atlas: 1, part: "smartFluffLed", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 5, class: "inkFlexWidget", name: "ldrBuffer", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkVerticalPanelWidget", name: "smartGunFluffTopRight", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkFlexWidget", name: "smartGunFluffTopRightTop", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 6, class: "inkImageWidget", name: "smartBG-bottomRight", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Center", v: "Bottom", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentVert", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 5, class: "inkFlexWidget", name: "smartGunFluffTopRightBottom", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 3.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 2, class: "inkFlexWidget", name: "frt", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 3, class: "inkVerticalPanelWidget", name: "frt", size: [0.0, 0.0], fit: true, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Bottom", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 4, class: "inkHorizontalPanelWidget", name: "smartGunFluffBottom1", size: [0.0, 36.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "smartGunFluffBottom1Left", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Right", v: "Top", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentVert", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 5, class: "inkFlexWidget", name: "smartGunFluffBottom1Spacer", size: [100.0, 100.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Stretch", coef: 5.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "smartGunFluffBottom1Right", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Left", v: "Top", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffVentVert", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.301961, 0.690196, 0.647059] },
    N { d: 4, class: "inkHorizontalPanelWidget", name: "smartGunFluffBottom2", size: [0.0, 36.0], fit: false, anchor: "TopLeft", ap: [0.0, 0.0], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 5, class: "inkImageWidget", name: "smartBG-bottomLeft", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Right", v: "Center", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.05, atlas: 1, part: "smartFluffLed", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 5, class: "inkImageWidget", name: "smartBG-bottomCenter", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 4.0, 0.0, 0.0], h: "Center", v: "Top", rule: "Stretch", coef: 2.0, tr: [0.0, 0.0], op: 1.0, atlas: 1, part: "smartFluffArrow", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 5, class: "inkImageWidget", name: "smartBG-bottomRight", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Left", v: "Center", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.05, atlas: 1, part: "smartFluffLed", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 1, class: "inkBorderWidget", name: "sizeProvider", size: [1000.0, 482.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Center", v: "Center", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 0.0, 0.0] },
    N { d: 0, class: "inkFlexWidget", name: "smartFots", size: [100.0, 100.0], fit: false, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Fill", v: "Fill", rule: "Fixed", coef: 1.0, tr: [1.0, 1.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 1.0, 1.0] },
    N { d: 1, class: "inkBorderWidget", name: "sizeProvider", size: [1200.0, 800.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Center", v: "Center", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 1.0, atlas: 0, part: "", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [1.0, 0.0, 0.0] },
    N { d: 1, class: "inkImageWidget", name: "dotTopRight", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Right", v: "Top", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.047, atlas: 2, part: "dot", nine: false, tile: "NoTile", mirror: "Vertical", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 1, class: "inkImageWidget", name: "dotTopLeft", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Left", v: "Top", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.047, atlas: 2, part: "dot", nine: false, tile: "NoTile", mirror: "Both", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 1, class: "inkImageWidget", name: "dotBottomRight", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Right", v: "Bottom", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.047, atlas: 2, part: "dot", nine: false, tile: "NoTile", mirror: "NoMirror", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
    N { d: 1, class: "inkImageWidget", name: "dotBottomLeft", size: [400.0, 889.0], fit: true, anchor: "Centered", ap: [0.5, 0.5], m: [0.0, 0.0, 0.0, 0.0], h: "Left", v: "Bottom", rule: "Stretch", coef: 1.0, tr: [0.0, 0.0], op: 0.047, atlas: 2, part: "dot", nine: false, tile: "NoTile", mirror: "Horizontal", ch: "Fill", cv: "Fill", text: "", font: 0, fstyle: "", track: 0, tah: "", tav: "", tint: [0.1583, 1.3033, 1.4142] },
];

/// The frame's widgets, made once per HUD window, and when it last appeared.
struct OwnFrame {
    window: usize,
    window_w: Option<WeakHandle>,
    root: Option<WeakHandle>,
    /// the stand-in for the crosshair's 3840 x 2160 root, with the frame at its middle
    centre: Option<WeakHandle>,
    /// the two size frames everything is laid out from: `smartGun`'s (the cyan corners) and `smartFots`' (the dots)
    gun_size: Option<WeakHandle>,
    dots_size: Option<WeakHandle>,
    shown_at: Option<std::time::Instant>,
}
// SAFETY: the weak handles are made, locked and dropped on the game's main thread only.
unsafe impl Send for OwnFrame {}
static FRAME: Mutex<OwnFrame> =
    Mutex::new(OwnFrame { window: 0, window_w: None, root: None, centre: None, gun_size: None, dots_size: None, shown_at: None });

/// The frame's widgets under `window`, made again if the window changed or the root is gone: FRAME_TREE built as the
/// file has it, each widget given its layout rules before it is hung under its parent.
fn own_frame_widgets(f: &mut OwnFrame, window: &Handle) -> Handle {
    use super::lobby_ink as ink;
    let key = window.instance as usize;
    let root = f.root.as_ref().map(WeakHandle::lock).unwrap_or_else(Handle::null);
    if f.window == key && !root.is_null() {
        return root;
    }
    let root = ink::canvas(window, 0.0, 0.0, 10.0, 10.0);
    if root.is_null() {
        return root;
    }
    ink::v2(&root, "SetRenderTransformPivot", 0.0, 0.0);
    ink::v2(&root, "SetScale", ART, ART);
    let centre = ink::canvas(&root, 0.0, 0.0, 3840.0, 2160.0);
    let mut missing: Vec<&'static str> = Vec::new();
    let mut set = |w: &Handle, setter: &'static str, values: &[Value]| {
        // SAFETY: the widget, held.
        if unsafe { crate::script_call::find_function(w.instance, setter, values.len()) }.is_none() {
            if !missing.contains(&setter) {
                missing.push(setter);
            }
            return;
        }
        ink::call(w, setter, values);
    };
    let en = |ty: &str, member: &str| crate::script_call::enum_value(ty, member).map(|v| Value::U64(v as u64));
    // the parents so far, by depth; depth 0 hangs under the stand-in root
    let mut parents: Vec<Handle> = vec![centre.clone()];
    f.gun_size = None;
    f.dots_size = None;
    for n in &FRAME_TREE {
        let w = ink::new(n.class);
        if w.is_null() {
            cvr_host::log!("[smart-link] the targeting frame: no widget class {}\n", n.class);
            parents.truncate(usize::from(n.d) + 1);
            parents.push(Handle::null());
            continue;
        }
        set(&w, "SetName", &[Value::U64(red4ext_abi::cname::CName::hashed(n.name).0)]);
        ink::size(&w, f64::from(n.size[0]), f64::from(n.size[1]));
        set(&w, "SetFitToContent", &[Value::Bool(n.fit)]);
        if let Some(v) = en("inkEAnchor", n.anchor) {
            set(&w, "SetAnchor", &[v]);
        }
        ink::v2(&w, "SetAnchorPoint", f64::from(n.ap[0]), f64::from(n.ap[1]));
        ink::margin(&w, f64::from(n.m[0]), f64::from(n.m[1]), f64::from(n.m[2]), f64::from(n.m[3]));
        if let Some(v) = en("inkEHorizontalAlign", n.h) {
            set(&w, "SetHAlign", &[v]);
        }
        if let Some(v) = en("inkEVerticalAlign", n.v) {
            set(&w, "SetVAlign", &[v]);
        }
        if let Some(v) = en("inkESizeRule", n.rule) {
            set(&w, "SetSizeRule", &[v]);
        }
        set(&w, "SetSizeCoefficient", &[Value::Float(n.coef)]);
        if n.tr != [0.0, 0.0] {
            ink::v2(&w, "SetTranslation", f64::from(n.tr[0]), f64::from(n.tr[1]));
        }
        // where the content sits in the widget: a text has no setter for it, only the property
        for (prop, ty, member) in [("contentHAlign", "inkEHorizontalAlign", n.ch), ("contentVAlign", "inkEVerticalAlign", n.cv)] {
            if member == "Fill" {
                continue;
            }
            if let Some(v) = crate::script_call::enum_value(ty, member) {
                // SAFETY: the new widget's own property of a one-byte enum (Int8), written before its first paint.
                if let Some(p) = unsafe { crate::script_call::property(w.instance, prop) } {
                    unsafe { *(p as *mut i8) = v as i8 };
                }
            }
        }
        ink::opacity(&w, f64::from(n.op));
        ink::tint(&w, [f64::from(n.tint[0]), f64::from(n.tint[1]), f64::from(n.tint[2])]);
        if n.atlas != 0 {
            ink::set_atlas(&w, if n.atlas == 1 { FRAME_ATLAS } else { DOT_ATLAS }, n.part);
            if n.tile != "NoTile" {
                if let Some(v) = en("inkBrushTileType", n.tile) {
                    set(&w, "SetBrushTileType", &[v]);
                }
            }
            if n.mirror != "NoMirror" {
                if let Some(v) = en("inkBrushMirrorType", n.mirror) {
                    set(&w, "SetBrushMirrorType", &[v]);
                }
            }
            if n.nine {
                // the corner art keeps its size and its edges stretch (no setter exists for this: the image's own Bool)
                // SAFETY: the new image's own property, written in place before its first paint.
                if let Some(p) = unsafe { crate::script_call::property(w.instance, "useNineSliceScale") } {
                    unsafe { *(p as *mut u8) = 1 };
                }
            }
        }
        if !n.text.is_empty() {
            ink::set_font(&w, ink::FONT, n.fstyle);
            set(&w, "SetFontSize", &[Value::Int32(n.font)]);
            set(&w, "SetTracking", &[Value::Int32(n.track)]);
            if let Some(v) = en("textHorizontalAlignment", n.tah) {
                set(&w, "SetHorizontalAlignment", &[v]);
            }
            if let Some(v) = en("textVerticalAlignment", n.tav) {
                set(&w, "SetVerticalAlignment", &[v]);
            }
            ink::set_text(&w, n.text);
        }
        let d = usize::from(n.d);
        parents.truncate(d + 1);
        if let Some(parent) = parents.get(d).filter(|p| !p.is_null()) {
            ink::reparent(&w, parent);
        }
        // the two size frames: the direct `sizeProvider` children of `smartGun` and of `smartFots`
        if n.name == "sizeProvider" && n.d == 1 {
            let slot = if f.gun_size.is_none() { &mut f.gun_size } else { &mut f.dots_size };
            *slot = Some(WeakHandle::from_handle(&w));
        }
        parents.push(w);
    }
    if !missing.is_empty() {
        cvr_host::log!("[smart-link] the targeting frame: setters not found: {}\n", missing.join(", "));
    }
    f.window = key;
    f.root = Some(WeakHandle::from_handle(&root));
    f.centre = Some(WeakHandle::from_handle(&centre));
    f.shown_at = None;
    root
}

/// The frame laid out for cyan corners `w` x `h` in the game's own layout pixels (the root is scaled by ART): the
/// stand-in root's middle on the corners' middle, and the two size frames set to the same box: the faint dots sit on its
/// corners, as in the game, whose targetable and locking angles are the same for each gun seen. The game's layout does
/// the rest.
fn own_frame_layout(f: &OwnFrame, w: f64, h: f64) {
    use super::lobby_ink as ink;
    let lock = |wk: &Option<WeakHandle>| wk.as_ref().map(WeakHandle::lock).filter(|h| !h.is_null());
    if let Some(c) = lock(&f.centre) {
        ink::move_to(&c, w * 0.5 - 1920.0, h * 0.5 - 1080.0);
    }
    for frame in [&f.gun_size, &f.dots_size] {
        if let Some(s) = lock(frame) {
            ink::size(&s, w, h);
        }
    }
}

/// Every frame: the port's own targeting frame, flat on the HUD's window (fixed to the head) and drawn FRAME_DEPTH away
/// in stereo; put on the smart aim (the head's gaze, or the eyes'), sized so its cyan corners span the weapon's
/// targetable angles; not drawn in menus, the scanner or without a fresh aim, nor where the game shows no smart HUD
/// (no Smart Link, or a gun without one).
fn smart_frame_tick() {
    use super::lobby_ink as ink;
    let online = {
        let st = SMART_STATE.lock().unwrap_or_else(|p| p.into_inner());
        st.hud_online && st.controller.as_ref().is_some_and(|c| !c.alive_instance().is_null())
    };
    let mut f = FRAME.lock().unwrap_or_else(|p| p.into_inner());
    // without a smart aim (no smart gun drawn, a menu, the scanner) nothing is looked up or built: a frame made
    // earlier is hidden, and that is all
    let scanner = super::vrik::locomotion_snapshot().2 != 0;
    let Some((c, yaw, pitch)) = (online && !scanner).then(cvr_rig::vrik::weapon_aim::smart_frame).flatten() else {
        if f.shown_at.take().is_some() {
            let old = f.root.as_ref().map(WeakHandle::lock).unwrap_or_else(Handle::null);
            if !old.is_null() {
                ink::visible(&old, false);
            }
        }
        return;
    };
    // the HUD's window, looked up again only when the one kept is gone
    let mut window = f.window_w.as_ref().map(WeakHandle::lock).unwrap_or_else(Handle::null);
    if window.is_null() {
        window = hud_window();
        if window.is_null() {
            return;
        }
        f.window_w = Some(WeakHandle::from_handle(&window));
    }
    let root = own_frame_widgets(&mut f, &window);
    if root.is_null() {
        return;
    }
    let hide = |f: &mut OwnFrame| {
        ink::visible(&root, false);
        f.shown_at = None;
    };
    // the one smart aim, relative to the head (the noticing ray is the same direction): the frame sits on it
    let s = native_v4("VRWorldMarkerViewPoint", [c[0], c[1], c[2], 0.0]);
    // the edges: the centre turned by the targetable angles about the frame's own level right and up (camera axes)
    let rl = c[0].hypot(c[2]);
    let right = if rl > 1e-3 { [c[2] / rl, 0.0, -c[0] / rl] } else { [1.0, 0.0, 0.0] };
    let up = [c[1] * right[2] - c[2] * right[1], c[2] * right[0] - c[0] * right[2], c[0] * right[1] - c[1] * right[0]];
    let edge = |axis: [f32; 3], deg: f32| {
        let (sn, cs) = deg.to_radians().sin_cos();
        native_v4("VRWorldMarkerViewPoint", [c[0] * cs + axis[0] * sn, c[1] * cs + axis[1] * sn, c[2] * cs + axis[2] * sn, 0.0])
    };
    let (left, right_e, bottom, top) = (edge(right, -yaw), edge(right, yaw), edge(up, -pitch), edge(up, pitch));
    if s[3] <= 0.5 || [left, right_e, bottom, top].iter().any(|e| e[3] <= 0.5) {
        hide(&mut f); // no UI camera
        return;
    }
    // the window's own pixels: nothing above the root is scaled, so these are what is drawn
    let win = super::belt::m::<[f32; 2]>(&window, "GetSize", &[]).unwrap_or([0.0, 0.0]);
    let (win_w, win_h) = if win[0] > 10.0 && win[1] > 10.0 { (win[0], win[1]) } else { (3840.0, 2160.0) };
    let px = |e: [f32; 4]| [(e[0] + 1.0) * 0.5 * win_w, (e[1] + 1.0) * 0.5 * win_h];
    let span = |a: [f32; 4], b: [f32; 4]| {
        let (a, b) = (px(a), px(b));
        (b[0] - a[0]).hypot(b[1] - a[1])
    };
    let (w, h) = (span(left, right_e), span(bottom, top));
    if !(w.is_finite() && h.is_finite() && w > 4.0 && h > 4.0) {
        hide(&mut f);
        return;
    }
    let centre = px(s);
    ink::move_to(&root, f64::from(centre[0] - w * 0.5), f64::from(centre[1] - h * 0.5));
    ink::size(&root, f64::from(w) / ART, f64::from(h) / ART);
    own_frame_layout(&f, f64::from(w) / ART, f64::from(h) / ART);
    // fades in when it appears
    let now = std::time::Instant::now();
    let since = *f.shown_at.get_or_insert(now);
    ink::opacity(&root, f64::from((now.duration_since(since).as_secs_f32() / FRAME_FADE).min(1.0)));
    ink::visible(&root, true);
    // flat on the HUD's window (which is fixed to the head), drawn FRAME_DEPTH away in stereo
    super::belt::native::<()>("VRWorldMarkerFlat", &[Value::Handle(&root), Value::Float(FRAME_DEPTH)]);
}

fn first_widget_ref(ctrl: &Handle, names: &[&str]) -> Handle {
    for &name in names {
        if let Ok(w) = super::world_touch::widget_ref(ctrl, name) {
            if !w.is_null() {
                return w;
            }
        }
    }
    Handle::null()
}

fn collect_ancestors(start: &Handle, stop_at: usize, out: &mut Vec<usize>) {
    let mut cur = start.clone();
    for _ in 0..16 {
        if cur.is_null() {
            break;
        }
        let ptr = cur.instance as usize;
        if !out.contains(&ptr) {
            out.push(ptr);
        }
        if ptr == stop_at {
            break;
        }
        cur = rt::obj(&cur, "GetParentWidget", &[]);
    }
}

fn hide_non_protected_children(
    parent: &Handle,
    protected: &[usize],
    holder_leaves: &[usize],
    layout_spacers: &[usize],
    depth: u32,
) {
    if parent.is_null() || depth > 8 {
        return;
    }
    for child in children(parent) {
        let ptr = child.instance as usize;
        if holder_leaves.contains(&ptr) {
            // `holderLock` / `holder`: keep visible and never touch the spawned `raBucket` lock markers inside!
            rt::call(&child, "SetVisible", &[A::B(true)]);
            continue;
        }
        if protected.contains(&ptr) {
            // Ancestor on the path to `holderLock` / `holder` (e.g. `smartGun`, `holderRoot`): never hide it;
            // keep `holderRoot` visible and recurse so sibling fluff / `holderMask` get hidden.
            let name = rt::call(&child, "GetName", &[])
                .map(|o| rt::Val::of(&o).text())
                .unwrap_or_default();
            if name.eq_ignore_ascii_case("holderRoot") {
                rt::call(&child, "SetVisible", &[A::B(true)]);
            }
            hide_non_protected_children(&child, protected, holder_leaves, layout_spacers, depth + 1);
            continue;
        }
        if layout_spacers.contains(&ptr) {
            // Invisible zero-thickness flex spacer (`sizeProvider` / `reticleFrame`) keeps holders centered.
            continue;
        }
        // Flat HUD reticle parts (`smartGunFrame`, `dotContainer`, `smartGunBG`, `smartGunFluff`, `wmrk`,
        // `smartFots`, `reticle_no_smart_link`) AND `holderMask` (`inkMaskWidget` that clips barrel-aimed
        // `Targetable`/`Locking` markers outside the head-centered box).
        rt::call(&child, "SetVisible", &[A::B(false)]);
    }
}

/// Hide the flat head-locked Smart reticle box/fluff and the head-box clip mask (`holderMask`) while preserving
/// `smartGun` (`m_smartLinkFirmwareOnline`), `holderRoot`, `holderLock`, `holder`, and every `raBucket` lock marker.
///
/// NOTE: in `crosshair_smart_rifle.inkwidget`, `m_smartLinkFirmwareOnline` points to `smartGun`, which is the
/// direct ancestor of BOTH `m_lockHolder` (`holderLock`) and `m_targetHolder` (`holderRoot/holder`). Hiding
/// `smartLinkFirmwareOnline` hides every single target lock-on indicator (issue #423).
pub(super) fn hide_smart_reticle_controller(ctrl: &Handle) {
    if ctrl.is_null() {
        return;
    }
    let root = rt::obj(ctrl, "GetRootWidget", &[]);
    if root.is_null() {
        return;
    }
    let lock_holder = first_widget_ref(ctrl, &["lockHolder", "m_lockHolder"]);
    let target_holder = first_widget_ref(ctrl, &["targetHolder", "m_targetHolder"]);
    let reticle_frame = first_widget_ref(ctrl, &["reticleFrame", "m_reticleFrame"]);
    let has_link = rt::field(ctrl, "m_hasSmartLink").is_some_and(|v| v.bool());

    let mut holder_leaves = Vec::with_capacity(2);
    let mut protected = Vec::with_capacity(8);
    let root_ptr = root.instance as usize;
    protected.push(root_ptr);
    if !lock_holder.is_null() {
        holder_leaves.push(lock_holder.instance as usize);
        collect_ancestors(&lock_holder, root_ptr, &mut protected);
    }
    if !target_holder.is_null() {
        holder_leaves.push(target_holder.instance as usize);
        collect_ancestors(&target_holder, root_ptr, &mut protected);
    }
    if holder_leaves.is_empty() {
        // Fallback if widget refs failed to resolve: walk by exact widget names without hiding `smartGun`.
        hide_smart_reticle_tree(&root);
        return;
    }
    if has_link {
        let online = first_widget_ref(ctrl, &["smartLinkFirmwareOnline", "m_smartLinkFirmwareOnline"]);
        if !online.is_null() {
            rt::call(&online, "SetVisible", &[A::B(true)]);
        }
    }
    let mut spacers = Vec::with_capacity(1);
    if !reticle_frame.is_null() {
        spacers.push(reticle_frame.instance as usize);
    }
    hide_non_protected_children(&root, &protected, &holder_leaves, &spacers, 0);
}

/// Fallback when only the active crosshair root widget is available (no controller handle): hide known flat HUD
/// smart-reticle parts and `holderMask` while preserving `smartGun`, `holderRoot`, `holderLock`, `holder`, and
/// all spawned `lockOnMarkerTarget` (`raBucket`) lock-on markers.
pub(super) fn hide_smart_reticle_tree(widget: &Handle) {
    if widget.is_null() {
        return;
    }
    hide_smart_reticle_walk(widget, 0);
}

fn hide_smart_reticle_walk(w: &Handle, depth: u32) {
    if w.is_null() || depth > 4 {
        return;
    }
    for child in children(w) {
        let name = rt::call(&child, "GetName", &[])
            .map(|o| rt::Val::of(&o).text())
            .unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        // Never hide or walk inside target marker holders or their spawned `raBucket` children!
        if matches!(
            lower.as_str(),
            "holderlock" | "holder" | "lockonmarkertarget" | "targetholder" | "lockholder" | "bucket"
        ) {
            rt::call(&child, "SetVisible", &[A::B(true)]);
            continue;
        }
        // Ancestors of `holderLock` / `holder`: recurse without hiding!
        if matches!(lower.as_str(), "smartgun" | "holderroot") {
            if lower == "holderroot" {
                rt::call(&child, "SetVisible", &[A::B(true)]);
            }
            hide_smart_reticle_walk(&child, depth + 1);
            continue;
        }
        // Invisible zero-thickness flex spacer inside `smartGun` keeps `holderLock`/`holder` centered.
        if lower == "sizeprovider" && depth == 1 {
            continue;
        }
        let hide_me = matches!(
            lower.as_str(),
            "smartgunframe"
                | "dotcontainer"
                | "smartgunbg"
                | "smartgunfluff"
                | "wmrk"
                | "holdermask"
                | "smartfots"
                | "reticle_no_smart_link"
        ) || lower.contains("reticle")
            || lower.contains("targetingframe")
            || lower.contains("bufferframe")
            || lower.contains("fluff")
            || lower.contains("firmwareoffline")
            || lower.contains("reload");
        if hide_me {
            rt::call(&child, "SetVisible", &[A::B(false)]);
        }
    }
}

fn resolve_smart_target_world(entity_id: u64, bone_name: u64) -> Option<([f32; 3], bool)> {
    if entity_id == 0 {
        return None;
    }
    // the point the engine itself aims at for this reticle (its targeting component), when the last smart-gun update
    // had it; the bone lookup below is the fallback (a robot's IK bones aren't slots it can find, so all its points
    // used to land on one spot)
    if let Some(p) = cvr_rig::vrik::weapon_aim::smart_point(entity_id, bone_name) {
        return Some((p, true));
    }
    let ent = super::find_entity(entity_id).ok().filter(|e| !e.is_null())?;
    // Prefer the exact bone slot Smart-Link locked onto (attachedBoneName), then Chest / Head / Center, then origin + 1.35m.
    // On NPCPuppet, hit-box / skeleton slots live on `GetHitRepresantationSlotComponent()` (CDPR's spelling) and `GetSlotComponent()`.
    let mut comps: Vec<Handle> = Vec::with_capacity(4);
    for getter in ["GetHitRepresantationSlotComponent", "GetSlotComponent"] {
        let c = rt::obj(&ent, getter, &[]);
        if !c.is_null() {
            comps.push(c);
        }
    }
    for comp_name in ["slots", "TargetingSlot"] {
        let c = rt::call(&ent, "FindComponentByName", &[A::Name(red4ext_abi::cname::CName::hashed(comp_name).0)])
            .map(|o| rt::Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        if !c.is_null() && !comps.iter().any(|x| x.instance == c.instance) {
            comps.push(c);
        }
    }
    let mut try_bones: Vec<u64> = Vec::with_capacity(4);
    if bone_name != 0 {
        try_bones.push(bone_name);
    }
    try_bones.push(red4ext_abi::cname::CName::hashed("Chest").0);
    try_bones.push(red4ext_abi::cname::CName::hashed("Head").0);
    try_bones.push(red4ext_abi::cname::CName::hashed("Center").0);
    for comp in &comps {
        for &bn in &try_bones {
            let mut xf = [0u32; 8];
            let ok = super::belt::m::<bool>(
                comp,
                "GetSlotTransform",
                &[Value::U64(bn), Value::Out(xf.as_mut_ptr().cast())],
            )
            .unwrap_or(false);
            if ok {
                let p = super::weapon::muzzle_words_position(&xf);
                if p.iter().all(|v| v.is_finite()) && (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]) > 1.0 {
                    return Some((p, true));
                }
            }
        }
    }
    let po = rt::call(&ent, "GetWorldPosition", &[])?;
    // SAFETY: a Vector4 result.
    let p = unsafe { *(po.as_ptr() as *const [f32; 4]) };
    if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
        Some(([p[0], p[1], p[2] + 1.35], false))
    } else {
        None
    }
}

fn smart_gun_params(call: &mut Call) {
    let this = call.this();
    // the game has just shown or hidden its smart HUD for this gun; asked before the port's own hiding touches it
    let online = first_widget_ref(&this, &["smartLinkFirmwareOnline", "m_smartLinkFirmwareOnline"]);
    let hud_online = !online.is_null() && r::b(&online, "IsVisible", &[]);
    // Ensure the crosshair container stays visible only while this Smart controller is active for a Smart weapon.
    super::crosshair::ensure_visible_for_smart(&this);
    hide_smart_reticle_controller(&this);
    let has_smart_link = rt::field(&this, "m_hasSmartLink").is_some_and(|v| v.bool());
    let mut active = Vec::new();
    let mut raw_count = 0usize;
    if let Some(targets_val) = rt::field(&this, "m_targets") {
        let items = r::items(&targets_val);
        raw_count = items.len();
        for item in items {
            let w = item.handle();
            if w.is_null() {
                continue;
            }
            let ctrl = rt::obj(&w, "GetController", &[]);
            if ctrl.is_null() {
                continue;
            }
            let Some(data) = rt::field(&ctrl, "m_data") else {
                continue;
            };
            let entity_id = data.f("entityID").map_or(0u64, |v| {
                // SAFETY: EntityID begins with u64 hash.
                unsafe { *(v.ptr as *const u64) }
            });
            let bone_name = data.f("attachedBoneName").map_or(0u64, |v| {
                // SAFETY: CName is u64 hash.
                unsafe { *(v.ptr as *const u64) }
            });
            let state = data.f("state").and_then(|v| v.num()).map_or(-1, |n| n as i32);
            if entity_id != 0 {
                active.push(SmartTarget {
                    widget: WeakHandle::from_handle(&w),
                    entity_id,
                    bone_name,
                    state,
                });
            }
        }
    }
    let dropped: Vec<SmartTarget> = {
        let mut st = SMART_STATE.lock().unwrap_or_else(|p| p.into_inner());
        st.controller = Some(WeakHandle::from_handle(&this));
        st.params_calls += 1;
        st.has_smart_link = has_smart_link;
        st.hud_online = hud_online;
        st.last_raw_targets = raw_count;
        let prev = std::mem::replace(&mut st.targets, active);
        let new_ptrs: Vec<usize> = st
            .targets
            .iter()
            .map(|t| t.widget.alive_instance() as usize)
            .collect();
        prev.into_iter()
            .filter(|t| !new_ptrs.contains(&(t.widget.alive_instance() as usize)))
            .collect()
    };
    let zero = [0.0f32; 4];
    for t in dropped {
        let w = t.widget.lock();
        if !w.is_null() {
            super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w), Value::Ptr(zero.as_ptr().cast())]);
        }
    }
    smart_markers_tick();
}

fn smart_return_all(call: &mut Call) {
    // ProcessParams always calls ReturnAllTargetsToPool right before swapping in newTargets; `smart_gun_params`
    // diffs active vs dropped targets cleanly right after ProcessParams without flickering live target anchors.
    hide_smart_reticle_controller(&call.this());
}

fn smart_state_change(call: &mut Call) {
    let this = call.this();
    super::crosshair::ensure_visible_for_smart(&this);
    hide_smart_reticle_controller(&this);
}

/// Walk `w`'s strict ancestor chain up to the HUD's top-level `Base Window` and return
/// `(win_w, win_h, total_scale_x, total_scale_y)` so `SetTranslation(screen.x * win_w * 0.5 / total_scale_x, ...)`
/// lands the marker's emitted canvas center on `anchor.canvas` to sub-pixel precision even when
/// `CrosshairContainer`, `Crosshair_Smart_Rifl`, and `HUDMiddleWidget` each carry their own scale
/// (e.g. `0.82 * 0.82 * 0.6896 = 0.4637`).
fn ancestor_canvas_transform(w: &Handle) -> (f32, f32, f32, f32) {
    #[allow(non_upper_case_globals)]
    extern "C" {
        static CyberpunkVR_HudRootWidth: f32;
        static CyberpunkVR_HudRootHeight: f32;
    }
    let mut sx = 1.0f32;
    let mut sy = 1.0f32;
    let mut top_size = [0.0f32; 2];
    let mut cur = rt::obj(w, "GetParentWidget", &[]);
    for _ in 0..16 {
        if cur.is_null() {
            break;
        }
        let sc = super::belt::m::<[f32; 2]>(&cur, "GetScale", &[]).unwrap_or([1.0, 1.0]);
        if sc[0].is_finite() && sc[0].abs() > 0.01 {
            sx *= sc[0];
        }
        if sc[1].is_finite() && sc[1].abs() > 0.01 {
            sy *= sc[1];
        }
        let sz = super::belt::m::<[f32; 2]>(&cur, "GetSize", &[]).unwrap_or([0.0, 0.0]);
        if sz[0].is_finite() && sz[1].is_finite() && sz[0] > 10.0 && sz[1] > 10.0 {
            top_size = sz;
        }
        cur = rt::obj(&cur, "GetParentWidget", &[]);
    }
    // SAFETY: plain exported HUD root pixel dimensions written by `hud_natives`.
    let (hud_w, hud_h) = unsafe {
        (
            core::ptr::read_volatile(&raw const CyberpunkVR_HudRootWidth),
            core::ptr::read_volatile(&raw const CyberpunkVR_HudRootHeight),
        )
    };
    let (win_w, win_h) = if top_size[0] > 10.0 && top_size[1] > 10.0 {
        (top_size[0], top_size[1])
    } else if hud_w.is_finite() && hud_h.is_finite() && hud_w > 10.0 && hud_h > 10.0 {
        (hud_w, hud_h)
    } else {
        (3840.0, 2160.0)
    };
    (win_w, win_h, sx.max(0.05), sy.max(0.05))
}

/// Every frame: position & anchor active Smart-Link lock-on target markers in 3D stereo space so both eyes see
/// crisp target lock-on brackets directly over each locked enemy (with no flat HUD square reticle box).
pub(super) fn smart_markers_tick() {
    smart_frame_tick();
    let mut stale_to_clear = Vec::new();
    {
        let mut st = SMART_STATE.lock().unwrap_or_else(|p| p.into_inner());
        if st.targets.is_empty() {
            return;
        }
        st.targets.retain(|t| !t.widget.alive_instance().is_null());
        for (idx, t) in st.targets.iter().enumerate() {
            let w = t.widget.lock();
            if w.is_null() {
                continue;
            }
            if !r::b(&w, "IsVisible", &[]) {
                stale_to_clear.push(w);
                continue;
            }
            if idx == 0 {
                cvr_render::world_markers::watch_widget_emit(w.instance as usize);
            }
            reach_look(&w, t.state);
            let Some((p, _)) = resolve_smart_target_world(t.entity_id, t.bone_name) else {
                continue;
            };
            let world = [p[0], p[1], p[2], 1.0];
            let screen = native_v4("VRWorldMarkerScreenPoint", world);
            if screen[3] > 0.5 {
                let (win_w, win_h, total_sx, total_sy) = ancestor_canvas_transform(&w);
                super::lobby_ink::margin(&w, 0.0, 0.0, 0.0, 0.0);
                super::lobby_ink::v2(
                    &w,
                    "SetTranslation",
                    f64::from(screen[0] * win_w * 0.5 / total_sx),
                    f64::from(screen[1] * win_h * 0.5 / total_sy),
                );
                super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w), Value::Ptr(world.as_ptr().cast())]);
            } else {
                // Never pass w = -1.0 when UI projection is temporarily unavailable — leave visible where game placed it.
                let flat = [p[0], p[1], p[2], 0.0];
                super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w), Value::Ptr(flat.as_ptr().cast())]);
            }
        }
    }
    let zero = [0.0f32; 4];
    for w in stale_to_clear {
        super::belt::native::<()>("VRWorldMarkerAnchor", &[Value::Handle(&w), Value::Ptr(zero.as_ptr().cast())]);
    }
}

/// Diagnostic snapshot for `dev_cmd` (`smartlock`): verifies Smart-Link reticle tree, holders, mask, and live lock targets.
pub(super) fn dev_smartlock_status() -> String {
    let ch = super::crosshair::dev_status();
    let (ctrl_h, params_calls, has_link, raw_targets, target_snap): (
        Handle,
        u64,
        bool,
        usize,
        Vec<(Handle, u64, u64, i32)>,
    ) = {
        let st = SMART_STATE.lock().unwrap_or_else(|p| p.into_inner());
        let c = st
            .controller
            .as_ref()
            .map(WeakHandle::lock)
            .unwrap_or_else(Handle::null);
        let list = st
            .targets
            .iter()
            .map(|t| (t.widget.lock(), t.entity_id, t.bone_name, t.state))
            .collect();
        (c, st.params_calls, st.has_smart_link, st.last_raw_targets, list)
    };
    let (assist_ok, cone_pct, grace_ms, cone_updates, grace_holds, spread_clamps, sticky_boosts) =
        cvr_rig::vrik::weapon_aim::smart_gun_assist_stats();
    let mut out = format!(
        "{ch} | smartParams={params_calls} hasLink={has_link} rawTargets={raw_targets} tracked={} smartAssist(hook={} cone={cone_pct}% grace={grace_ms}ms updates={cone_updates} holds={grace_holds} spreadClamps={spread_clamps} sticky={sticky_boosts})",
        target_snap.len(),
        if assist_ok { 1 } else { 0 }
    );
    if !ctrl_h.is_null() {
        let vis = |h: &Handle| if h.is_null() { "null" } else if r::b(h, "IsVisible", &[]) { "1" } else { "0" };
        let root = rt::obj(&ctrl_h, "GetRootWidget", &[]);
        let online = first_widget_ref(&ctrl_h, &["smartLinkFirmwareOnline", "m_smartLinkFirmwareOnline"]);
        let lock_h = first_widget_ref(&ctrl_h, &["lockHolder", "m_lockHolder"]);
        let tgt_h = first_widget_ref(&ctrl_h, &["targetHolder", "m_targetHolder"]);
        let holder_root = if !tgt_h.is_null() { rt::obj(&tgt_h, "GetParentWidget", &[]) } else { Handle::null() };
        let mut mask_vis = "none";
        for c in children(&holder_root) {
            let nm = rt::call(&c, "GetName", &[]).map(|o| rt::Val::of(&o).text()).unwrap_or_default();
            if nm.eq_ignore_ascii_case("holderMask") {
                mask_vis = if r::b(&c, "IsVisible", &[]) { "1" } else { "0" };
            }
        }
        let mut frame_vis = "none";
        for c in children(&online) {
            let nm = rt::call(&c, "GetName", &[]).map(|o| rt::Val::of(&o).text()).unwrap_or_default();
            if nm.eq_ignore_ascii_case("smartGunFrame") {
                frame_vis = if r::b(&c, "IsVisible", &[]) { "1" } else { "0" };
            }
        }
        out.push_str(&format!(
            " | vis(root={} smartGun={} frame={} holderLock={} holderRoot={} holderMask={} holder={})",
            vis(&root),
            vis(&online),
            frame_vis,
            vis(&lock_h),
            vis(&holder_root),
            mask_vis,
            vis(&tgt_h)
        ));
    }
    for (idx, (w, eid, bone, state)) in target_snap.iter().enumerate() {
        let wvis = !w.is_null() && r::b(w, "IsVisible", &[]);
        let parent_name = if !w.is_null() {
            let p = rt::obj(w, "GetParentWidget", &[]);
            rt::call(&p, "GetName", &[]).map(|o| rt::Val::of(&o).text()).unwrap_or_default()
        } else {
            String::new()
        };
        let bname = red4ext_abi::cname::CName(*bone).text();
        let tr = if !w.is_null() {
            super::belt::m::<[f32; 2]>(w, "GetTranslation", &[]).unwrap_or([0.0, 0.0])
        } else {
            [0.0, 0.0]
        };
        let emit_desc = if !w.is_null() {
            match cvr_render::world_markers::last_widget_emit(w.instance as usize) {
                Some(d) => format!(
                    " emit(mid=({:.0},{:.0}) anc=({:.0},{:.0}) src=({:.0},{:.0}) p=({:.2},{:.2},{:.2},{:.2}) lift={})",
                    (d.v_min[0] + d.v_max[0]) * 0.5,
                    (d.v_min[1] + d.v_max[1]) * 0.5,
                    d.anchor_canvas[0],
                    d.anchor_canvas[1],
                    d.source_size[0],
                    d.source_size[1],
                    d.source_proj[0],
                    d.source_proj[1],
                    d.source_proj[2],
                    d.source_proj[3],
                    if d.lifted { 1 } else { 0 }
                ),
                None => " emit=none".into(),
            }
        } else {
            String::new()
        };
        let chain_desc = if idx == 0 && !w.is_null() {
            let (win_w, win_h, sx, sy) = ancestor_canvas_transform(w);
            format!(" win=({win_w:.0},{win_h:.0}) ancScale=({sx:.4},{sy:.4})")
        } else {
            String::new()
        };
        let world_desc = match resolve_smart_target_world(*eid, *bone) {
            Some((p, from_slot)) => {
                let sc = native_v4("VRWorldMarkerScreenPoint", [p[0], p[1], p[2], 1.0]);
                format!(
                    "world=({:.1},{:.1},{:.1} slot={}) scr=({:.2},{:.2},z={:.1},w={:.0})",
                    p[0], p[1], p[2], from_slot, sc[0], sc[1], sc[2], sc[3]
                )
            }
            None => "world=none".into(),
        };
        out.push_str(&format!(
            " | t[{idx}](eid={eid:#x} state={state} bone={bname} vis={wvis} parent={parent_name} tr=({:.0},{:.0}) {world_desc}{emit_desc}{chain_desc})",
            tr[0], tr[1]
        ));
    }
    out
}

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 17] = [
    ("gameCameraSystem", "ProjectPoint", Kind::After, project_point),
    ("gameaiCyberwareBreachGameController", "OnBreachDataChanged", Kind::After, breach_changed),
    ("NpcNameplateGameController", "OnScreenProjectionUpdate", Kind::After, nameplate),
    ("BaseMappinBaseController", "GetWidgetForNameplateSlot", Kind::Override, no_nameplate_slot),
    ("StealthMappinController", "GetWidgetForNameplateSlot", Kind::Override, no_nameplate_slot),
    ("StealthMappinController", "OnNameplate", Kind::After, stealth_nameplate),
    ("QuestMappinController", "OnNameplate", Kind::After, quest_nameplate),
    ("QuickHackMappinController", "OnNameplate", Kind::After, quickhack_nameplate),
    ("DamageDigitLogicController", "OnScreenProjectionUpdate", Kind::After, digit_projection),
    ("AccumulatedDamageDigitLogicController", "OnScreenProjectionUpdate", Kind::After, digit_projection),
    ("ChatterLineLogicController", "UpdateProjection", Kind::After, chatter_projection),
    ("CrosshairGameController_Smart_Rifl", "OnPreIntro", Kind::After, smart_state_change),
    ("CrosshairGameController_Smart_Rifl", "OnSmartGunParams", Kind::After, smart_gun_params),
    ("CrosshairGameController_Smart_Rifl", "ReturnAllTargetsToPool", Kind::After, smart_return_all),
    ("CrosshairGameController_Smart_Rifl", "OnCrosshairStateChange", Kind::After, smart_state_change),
    ("CrosshairGameController_Jailbreak_Smart", "OnPreIntro", Kind::After, smart_state_change),
    ("CrosshairGameController_Jailbreak_Smart", "OnCrosshairStateChange", Kind::After, smart_state_change),
];
