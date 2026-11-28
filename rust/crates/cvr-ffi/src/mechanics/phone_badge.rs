//! The phone's badge on the VR menu's phone icon: what the HUD's phone hotkey shows, mirrored. PhoneHotkeyController's
//! UpdateData (on every journal change) decides it -- the unread count ("9+" past nine), or the quest circle with the
//! quest messages' count or the quest call's icon, and the quest mark -- and leaves it in its widgets; read after it
//! ran (game_hooks.rs), published for the menu (menu_main.rs draws it).
use super::lobby_rtti::{self as rt, Val};
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

/// The badge as the phone shows it: its text (a count, "9+", or "!" for a quest call / a quest mark alone) and whether
/// it is the quest one.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Badge {
    pub text: String,
    pub quest: bool,
}
/// The badge (None: the phone shows none) and its revision (bumped on every change).
struct State {
    badge: Option<Badge>,
    revision: u64,
}
static STATE: Mutex<State> = Mutex::new(State { badge: None, revision: 0 });

/// An inkWidgetRef field's widget.
fn widget(ctrl: &Handle, field: &str) -> Handle {
    rt::field(ctrl, field).and_then(|v| v.f("widget")).map(|v| v.handle()).unwrap_or_else(Handle::null)
}
fn visible(w: &Handle) -> bool {
    !w.is_null() && rt::call(w, "IsVisible", &[]).is_some_and(|o| Val::of(&o).bool())
}
fn text(w: &Handle) -> String {
    if w.is_null() {
        return String::new();
    }
    rt::call(w, "GetText", &[]).map(|o| Val::of(&o).text()).unwrap_or_default()
}

/// PhoneHotkeyController.UpdateData ran: its counter widgets read.
pub(super) fn from_hotkey(ctrl: &Handle) {
    if ctrl.is_null() {
        return;
    }
    let circle = visible(&widget(ctrl, "messageCounterLabelCircle"));
    let label = visible(&widget(ctrl, "messageCounterLabel"));
    let badge = if circle {
        let call = visible(&widget(ctrl, "callIcon"));
        let count = text(&widget(ctrl, "messageCounterCircle"));
        Some(Badge { text: if call || count.trim().is_empty() { "!".into() } else { count.trim().to_string() }, quest: true })
    } else if label {
        let count = text(&widget(ctrl, "messageCounter"));
        (!count.trim().is_empty() && count.trim() != "0").then(|| Badge { text: count.trim().to_string(), quest: false })
    } else if visible(&widget(ctrl, "questIcon")) {
        Some(Badge { text: "!".into(), quest: true })
    } else {
        None
    };
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if g.badge != badge {
        cvr_host::log!("[VRMenu] phone badge: {badge:?} (from Rust)\n");
        g.badge = badge;
        g.revision += 1;
    }
}
/// The badge now and its revision.
pub(super) fn current() -> (Option<Badge>, u64) {
    let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    (g.badge.clone(), g.revision)
}
