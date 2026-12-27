//! In-world 3D VR Shard Reader: intercepts `PopupsManager.OnShardRead(evt: NotifyShardRead)` so reading a shard
//! (from world pickup, HUD notification, backpack, or quests) opens a standalone scrollable 3D panel on the VR menu
//! instead of the flat-screen 2D `shard_notification.inkwidget` popup that cannot be scrolled in VR.
//!
//! Preserves all native side effects:
//! - marks the `JournalOnscreen` entry visited (`JournalManager.SetEntryVisited(entry, true)`),
//! - resolves localized title/body through `CodexUtils.GetShardTitleString` / `GetShardTextString`,
//! - renders optional shard artwork (`m_imageId` via `TweakDBInterface.GetUIIconRecord`),
//! - triggers `encoded_shard_tutorial` fact for encrypted shards when tutorials are enabled,
//! - supports cracking encrypted shards (`HackingMinigame.IsJournalTarget = false` + `ItemActionsHelper.PerformItemAction`),
//! - scrolls via Right Stick Y, trigger/finger drag anywhere on the text, R3 drag, or the Up/Down arrow buttons,
//! - closes via the top-right X, controller B button, menu gesture, or flinging it aside (a centred hint line under
//!   the text says how to scroll and close; there is no CLOSE bar, only CRACK SHARD on an encrypted shard),
//! - puts V's weapons away as it opens (as the menu gesture does), so V's index fingertip can press it,
//! - follows V outside a vehicle (instead of closing when V walks away): it stays before the eyes while V walks and
//!   turns once the head has turned away, holding still while a hand is on it; in a vehicle it rides with the car as
//!   the menu does.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, A};
use super::lobby_spawn::{add, mul, V3};
use super::menu_bits::Cam;
use super::menu_core::*;
use super::menu_data::Icon;
use super::menu_gameplay as gp;
use super::menu_gpdata as gd;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use red4ext_abi::handle::Handle;
use std::rc::Rc;
use std::sync::Mutex;

/// Standalone shard panel dimensions, centered on the 3200 x 1600 VR menu canvas.
pub(super) const SHARD_W: f64 = 1200.0;
pub(super) const SHARD_X: f64 = (CW - SHARD_W) / 2.0;
const SHARD_H: f64 = 1140.0;
const HEADER_H: f64 = 112.0;
const BODY_TOP: f64 = 126.0;
/// The bottom: a centred hint line (how to scroll and close), and above it CRACK SHARD on an encrypted shard, the
/// Shards page's bar (menu_journal.rs: gp::hub_action, 20 px in from the sides). The text takes the rest, down to a
/// little above them (room for the scroll arrows).
const HINT_H: f64 = 44.0;
const HINT_Y: f64 = SHARD_H - 22.0 - HINT_H;
const CRACK_H: f64 = 68.0;
const CRACK_Y: f64 = HINT_Y - 10.0 - CRACK_H;
const BODY_GAP: f64 = 24.0;
const TITLE_CLIP: usize = 44;

#[derive(Clone)]
struct Session {
    title: String,
    text: String,
    is_crypted: bool,
    item_id: Id16,
    can_crack: bool,
    image: Option<Icon>,
    open_pending: bool,
}

static STATE: Mutex<Option<Session>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Option<Session>) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut g)
}

/// `PopupsManager.OnShardRead(evt: NotifyShardRead)` override (returns `true` when taken over by the VR menu).
pub(super) fn begin(evt: &Handle) -> bool {
    if !super::menu_vendor::interface_enabled() || evt.is_null() || super::menu_main::paused() {
        return false;
    }
    let entry = pf(evt, "entry").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let raw_title = ptext(evt, "title");
    let raw_text = ptext(evt, "text");
    let is_crypted = pf(evt, "isCrypted").is_some_and(|v| v.bool());
    let item_id = pf(evt, "itemID").map(|v| Id16::of(&v)).unwrap_or_default();
    let image_id = pf(evt, "m_imageId")
        .filter(|v| v.ty.size() >= 8)
        // SAFETY: TweakDBID is an 8-byte struct/value on NotifyShardRead.
        .map_or(0u64, |v| unsafe { *(v.ptr as *const u64) });

    // Native side effect 1: mark journal entry visited (PopupsManager.ShardRead).
    if !entry.is_null() {
        let j = jm();
        if !j.is_null() {
            rt::call(&j, "SetEntryVisited", &[A::H(&entry), A::B(true)]);
        }
    }
    // Native side effect 2: encrypted shard tutorial fact (PopupsManager.ProcessCrackableShardTutorial).
    if is_crypted {
        let qs = super::game_system("GetQuestsSystem");
        if !qs.is_null() {
            let enc = cname("encoded_shard_tutorial");
            let dis = cname("disable_tutorials");
            if n(&qs, "GetFact", &[A::Name(enc)]) == 0.0 && n(&qs, "GetFact", &[A::Name(dis)]) == 0.0 {
                rt::call(&qs, "SetFact", &[A::Name(enc), A::N(1.0)]);
            }
        }
    }

    let ta = Arg::new(&raw_title);
    let mut title = ss("CodexUtils", "GetShardTitleString", &[A::B(is_crypted), ta.a()]);
    if title.is_empty() {
        title = loc(&raw_title);
    }
    let xa = Arg::new(&raw_text);
    let mut text = ss("CodexUtils", "GetShardTextString", &[A::B(is_crypted), xa.a()]);
    if text.is_empty() {
        text = loc(&raw_text);
    }
    let image = gd::image(image_id);
    let can_crack = is_crypted && item_id.tdbid() != 0 && !so("ItemActionsHelper", "GetCrackAction", &[item_id.a()]).is_null();

    cvr_host::log!(
        "[VRMenu] shard: reading {:?} (crypted={}, can_crack={}, image={:#x}, chars={}) on the VR menu (from Rust)\n",
        title,
        is_crypted,
        can_crack,
        image_id,
        text.chars().count()
    );
    with(|s| {
        *s = Some(Session {
            title,
            text,
            is_crypted,
            item_id,
            can_crack,
            image,
            open_pending: true,
        });
    });
    true
}

/// Consumes a pending shard open request (once per `OnShardRead`).
pub(super) fn poll() -> bool {
    with(|s| s.as_mut().is_some_and(|v| std::mem::take(&mut v.open_pending)))
}

/// Whether a shard reading session is currently active.
pub(super) fn current() -> bool {
    with(|s| s.is_some())
}

/// Clears active shard state when closed.
pub(super) fn finish() {
    let _ = with(|s| s.take());
}

pub(super) fn release() {
    finish();
}

pub(super) fn detach() {
    finish();
}

fn launch_crack(m: &mut Menu, item_id: Id16) {
    if item_id.tdbid() == 0 {
        return;
    }
    super::menu_main::close(m);
    if so("ItemActionsHelper", "GetCrackAction", &[item_id.a()]).is_null() {
        return;
    }
    if let Ok(defs) = super::boards::defs() {
        if let Ok(dd) = super::boards::definition(&defs, "HackingMinigame") {
            if let (Ok(bb), Ok(f)) = (super::boards::system_board(dd), super::boards::field(dd, "IsJournalTarget")) {
                rt::call(&bb, "SetBool", &[A::P(f.cast_const()), A::B(false)]);
            }
        }
    }
    rt::static_call("ItemActionsHelper", "PerformItemAction", &[A::H(&player()), item_id.a()]);
    m.gp.jobs.drop_key("shards");
}

/// Draws the standalone 3D VR Shard Reader panel centered on the menu canvas.
pub(super) fn draw(m: &mut Menu, p: &Handle) {
    let Some(ses) = with(|s| s.clone()) else {
        return;
    };
    let (x, y) = (SHARD_X, P1Y);
    glass(m, p, SHARD_W, SHARD_H, Some((x, y)));

    // Header: eyebrow category + shard title + top-right close X
    let eyebrow = if ses.is_crypted {
        loc::tr("ЗАШИФРОВАННЫЙ ЧИП", "ENCRYPTED SHARD")
    } else {
        loc::tr("ЧИП", "SHARD")
    };
    k::text(p, 28.0, 10.0, SHARD_W - 150.0, 32.0, &eyebrow, 24.0, if ses.is_crypted { k::YELLOW } else { k::CYAN }, "left", false);
    let title_upper = k::upper(&ses.title);
    let shown_title = if title_upper.is_empty() {
        loc::tr("ЧИП", "SHARD")
    } else {
        k::clip(&title_upper, TITLE_CLIP)
    };
    k::text(p, 28.0, 42.0, SHARD_W - 150.0, 62.0, &shown_title, 38.0, k::WHITE, "left", false);
    k::rect(p, 24.0, HEADER_H, SHARD_W - 48.0, 2.0, k::CYAN, 0.35);

    let close_bg = k::round_fill(p, SHARD_W - 104.0, 24.0, 76.0, 56.0, k::CYAN, 0.12, Some(8.0));
    gp::line(p, SHARD_W - 80.0, 38.0, SHARD_W - 52.0, 66.0, k::CYAN, 1.0, 3.0);
    gp::line(p, SHARD_W - 52.0, 38.0, SHARD_W - 80.0, 66.0, k::CYAN, 1.0, 3.0);
    let close_x = button(
        m,
        "p1",
        &at(x, y),
        SHARD_W - 104.0,
        24.0,
        76.0,
        56.0,
        Some(Rc::new(|m: &mut Menu, _| super::menu_main::close(m))),
        Some(Rc::new(move |h, _| {
            ink::tint(&close_bg, if h { k::YELLOW } else { k::CYAN });
            ink::opacity(&close_bg, if h { 0.30 } else { 0.12 });
        })),
    );
    *close_x.key.borrow_mut() = Some("shardCloseTop".into());

    // Scrollable shard body: full title (if clipped in header), optional image, and wrapped body text
    let content_w = SHARD_W - 2.0 * PAD;
    let mut rows: Vec<Row> = Vec::new();
    if k::display_units(&title_upper) > TITLE_CLIP {
        gp::text_rows(&mut rows, &title_upper, content_w, Some(k::CYAN), Some(text_size()));
        gp::text_rows(&mut rows, "", content_w, Some(k::TEXT), Some(16.0));
    }
    if let Some(img) = ses.image.clone() {
        rows.push(Row {
            h: 350.0,
            build: Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| {
                gp::picture(m, c, 24.0, 10.0, it.cw - 48.0, 330.0, Some(&img), Some((it.view.clone(), it.y)));
                button(m, "p2", &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) }, 0.0, 0.0, it.cw, 350.0, None, None);
            }),
        });
    }
    if ses.text.trim().is_empty() {
        gp::text_rows(&mut rows, &loc::tr("[ Пустой чип ]", "[ Empty shard ]"), content_w, Some(k::GREY), Some(text_size()));
    } else {
        gp::text_rows(&mut rows, &ses.text, content_w, Some(k::TEXT), Some(text_size()));
    }
    // The whole panel under the header takes a press (it does nothing itself): a fling can start anywhere on it, not
    // only on a line of text -- a short shard has a few lines at the top and empty glass below. Made before the text,
    // the arrows and CRACK SHARD, so those (the newer buttons) still take their own presses.
    button(m, "p1", &at(x, y), 0.0, BODY_TOP, SHARD_W, SHARD_H - BODY_TOP, None, None);
    let body_max = (if ses.can_crack { CRACK_Y } else { HINT_Y }) - BODY_GAP - BODY_TOP;
    let vr = list(m, p, "p1", "shard", x, y, BODY_TOP, content_w, rows, body_max, None);
    let scrolls = vr.borrow().scrollable();
    if scrolls {
        vr.borrow_mut().enable_mask();
    }

    // CRACK SHARD on an encrypted shard, as the Shards page draws it (no CLOSE bar: the top-right X closes, and the hint
    // says so)
    if ses.can_crack {
        let item_id = ses.item_id;
        let crack_btn = gp::hub_action(
            m,
            p,
            x,
            20.0,
            CRACK_Y,
            SHARD_W - 40.0,
            &loc::tr("ВЗЛОМАТЬ ЧИП", "CRACK SHARD"),
            Rc::new(move |m: &mut Menu, _| launch_crack(m, item_id)),
            true,
            Some(CRACK_H),
            None,
        );
        *crack_btn.key.borrow_mut() = Some("shardCrack".into());
    }

    // The hint line: scrolling when the text scrolls, the fling when the panel follows V (not in a vehicle)
    let close = if reader_open(m) && fling_on() {
        loc::tr("X ИЛИ СМАХНИТЕ В СТОРОНУ, ЧТОБЫ ЗАКРЫТЬ", "X OR FLING AWAY TO CLOSE")
    } else {
        loc::tr("X, ЧТОБЫ ЗАКРЫТЬ", "X TO CLOSE")
    };
    let hint = if scrolls { format!("{}   -   {close}", loc::tr("ПРОВЕДИТЕ ДЛЯ ПРОКРУТКИ", "DRAG TO SCROLL")) } else { close };
    k::text(p, 28.0, HINT_Y, SHARD_W - 56.0, HINT_H, &hint, 26.0, k::GREY, "center", false);
}

// ---------------------------------------------------------------- following V, and the fling
// Outside a vehicle the panel follows V: it keeps its place before the eyes as V walks, so a shard can be read on the
// move, and it turns only once the head has turned FOLLOW_START away, easing in at CATCH_UP per second until it is
// within FOLLOW_STOP, so small head movements don't make it swim. While a hand is on it (a press, a drag) it holds
// still, so head movement doesn't turn into presses or scrolls. A fingertip pressed on it and moving sideways fast
// flings it off to that side; it slides away and closes.
//
// The settings (Controls > Weapons & Menus; vrport.ini xr_shard_*): the place (follows lazily -- the default, always
// facing, or stays where it opened and closes when V walks away), the follow angle (FOLLOW_START, 25 deg by default),
// the distance and height before the eyes (0.50 m ahead and 0.18 m down, the menu's own), the text size, and the fling
// with its speed and distance (1.2 m/s and 7 cm, as in Immersive VR Data Shard).
const FOLLOW_STOP: f64 = 2.0 * std::f64::consts::PI / 180.0;
const CATCH_UP: f64 = 4.0;
/// The fling's window: the fingertip's sideways speed across the panel is measured over the last FLING_WINDOW s; then
/// the panel slides off that way at FLING_SLIDE m/s for FLING_TIME s.
const FLING_WINDOW: f64 = 0.10;
const FLING_SLIDE: f64 = 2.4;
const FLING_TIME: f64 = 0.25;

/// The following panel's state (Menu.shard_follow).
#[derive(Default)]
pub(super) struct Follow {
    /// The menu opening this state belongs to (Menu.anchor_gen): each opening starts afresh.
    gen: u64,
    /// The panel's heading (radians about the world's up, 0 along +X) and whether it is turning to catch the head up.
    yaw: Option<f64>,
    catching: bool,
    /// The fling under way: its start (Menu.time) and side (+1 along the panel's right, -1 its left).
    fling: Option<(f64, f64)>,
    /// Each hand's fingertip press (where it began, canvas px) and its recent points (time, x, y).
    press: [Option<(f64, f64)>; 2],
    points: [Vec<(f64, f64, f64)>; 2],
    /// Each press's fastest sideways moment (|sideways|, |up or down| m/s) and farthest sideways travel (m), for the log
    /// line of a swipe that didn't fling.
    peak: [(f64, f64, f64); 2],
    /// Where the panel stays, placed "stays where it opened".
    home: Option<Anchor>,
}

/// The settings it reads (cvr-settings LiveControls, vrport.ini xr_shard_*).
fn place_setting() -> i32 {
    cvr_settings::lc!(xrShardPlace)
}
fn fling_on() -> bool {
    cvr_settings::lc!(xrShardFling) != 0
}
pub(super) fn text_size() -> f64 {
    f64::from(cvr_settings::lc!(xrShardTextSize))
}

fn wrap_angle(a: f64) -> f64 {
    (a + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI
}

/// The panel's heading a frame later, and whether it is still catching up: unchanged while the head is within start
/// (radians, the follow angle) of it, else easing towards the head until within FOLLOW_STOP.
pub(super) fn step_yaw(yaw: f64, head: f64, catching: bool, start: f64, dt: f64) -> (f64, bool) {
    let turn = wrap_angle(head - yaw);
    if !catching && turn.abs() <= start {
        return (yaw, false);
    }
    (wrap_angle(yaw + turn * (1.0 - (-dt * CATCH_UP).exp())), turn.abs() >= FOLLOW_STOP)
}

/// A fingertip's swipe, from its recent points (time, x, y in canvas px, oldest first) and where its press began
/// (x0): its sideways and up-or-down speeds across the panel over those points (m/s, signed) and how far it has moved
/// sideways since the press (m, signed). None over less than 0.02 s.
fn swipe_of(points: &[(f64, f64, f64)], x0: f64) -> Option<(f64, f64, f64)> {
    let (&(t0, xa, ya), &(t1, x1, y1)) = (points.first()?, points.last()?);
    let span = t1 - t0;
    if span <= 0.02 {
        return None;
    }
    Some(((x1 - xa) / PX / span, (y1 - ya) / PX / span, (x1 - x0) / PX))
}

/// The fling a swipe makes: the side it went (+1 right, -1 left) when, over its recent points, it went across the panel
/// faster than speed (m/s), and it has moved distance (m) sideways since the press. Up-or-down movement doesn't count
/// either way (as in Immersive VR Data Shard, where this was tuned: a scroll is slow sideways, so it doesn't fling).
pub(super) fn fling_side(points: &[(f64, f64, f64)], x0: f64, speed: f64, distance: f64) -> Option<f64> {
    let (vx, _, moved) = swipe_of(points, x0)?;
    (vx.abs() > speed && moved.abs() > distance).then(|| vx.signum())
}

/// Keeps a fingertip's points to the last FLING_WINDOW s (at least two).
fn push_point(points: &mut Vec<(f64, f64, f64)>, p: (f64, f64, f64)) {
    points.push(p);
    while points.len() > 2 && p.0 - points[0].0 > FLING_WINDOW {
        points.remove(0);
    }
}

/// The shard panel is open and placed here: the shard section, outside a vehicle (where it rides with the car as the
/// menu does). It may be flung.
pub(super) fn reader_open(m: &Menu) -> bool {
    m.open && m.section.as_deref() == Some("shard") && m.anchor.is_some_and(|a| !a.vehicle)
}

/// The shard panel is open and follows V (placed "follows lazily" or "always facing"): it never falls behind, so it
/// isn't closed when V walks away.
pub(super) fn following(m: &Menu) -> bool {
    reader_open(m) && place_setting() != 2
}

/// The panel's place before the eyes at p, facing the level heading yaw, at the settings' distance and height.
fn anchor_at(p: V3, yaw: f64) -> Anchor {
    let f: V3 = [yaw.cos(), yaw.sin(), 0.0];
    let reach = f64::from(cvr_settings::lc!(xrShardDistance));
    let drop = f64::from(cvr_settings::lc!(xrShardDrop));
    super::menu_main::level_anchor_at(p, f, [f[1], -f[0], 0.0], reach, -drop)
}

/// A hand is on the panel: a press, a drag or a scroll under way (last frame's: the pointers run after the placing).
fn hand_on(m: &Menu) -> bool {
    m.hands.iter().any(|h| h.state == "pressed" || h.touch.is_some() || h.pend.is_some() || h.scroll.is_some() || h.drag.is_some())
}

/// Each frame before the menu is placed (menu_main::tick): the anchor moves with V, or holds while a hand is on the
/// panel; a flung panel slides off. True when the fling has run out and the menu is closed.
pub(super) fn follow(m: &mut Menu, cam: &Cam, dt: f64) -> bool {
    if !reader_open(m) {
        return false;
    }
    if m.shard_follow.gen != m.anchor_gen {
        // the heading the menu opened with: its right is (f.y, -f.x)
        let r = m.anchor.map_or(cam.r, |a| a.r);
        m.shard_follow = Follow { gen: m.anchor_gen, yaw: Some(r[0].atan2(-r[1])), ..Follow::default() };
    }
    let fling = m.shard_follow.fling;
    if fling.is_none() && hand_on(m) {
        return false;
    }
    let place = place_setting();
    let st = &mut m.shard_follow;
    let head = cam.f[1].atan2(cam.f[0]);
    let mut a = match place {
        // stays where it opened: placed once, at the settings' distance and height
        2 => *st.home.get_or_insert_with(|| anchor_at(cam.p, st.yaw.unwrap_or(head))),
        // always facing: turned to the head every frame
        1 => {
            st.yaw = Some(head);
            anchor_at(cam.p, head)
        }
        // follows lazily
        _ => {
            let start = f64::from(cvr_settings::lc!(xrShardFollowAngle)).to_radians();
            let (yaw, catching) = step_yaw(st.yaw.unwrap_or(head), head, st.catching, start, dt);
            (st.yaw, st.catching) = (Some(yaw), catching);
            anchor_at(cam.p, yaw)
        }
    };
    if let Some((t0, side)) = fling {
        let gone = (m.time - t0).max(0.0);
        if gone >= FLING_TIME {
            super::menu_main::close(m);
            return true;
        }
        a.c = add(a.c, mul(a.r, side * FLING_SLIDE * gone));
    }
    m.anchor = Some(a);
    false
}

/// The fling's speed (m/s) and distance (m), from the settings.
fn fling_limits() -> (f64, f64) {
    (f64::from(cvr_settings::lc!(xrShardFlingSpeed)), f64::from(cvr_settings::lc!(xrShardFlingDistance)))
}

/// A pressed fingertip moved on the open panel (menu_main::move_, its point slope-corrected): records it, and starts
/// the fling when it flings (with the fling on). True then: the caller lets the press go without a click.
pub(super) fn fling_check(m: &mut Menu, hand: usize, x: f64, y: f64) -> bool {
    if !reader_open(m) || !fling_on() || m.shard_follow.fling.is_some() {
        return false;
    }
    let Some(origin) = m.hands[hand - 1].touch.as_ref().filter(|t| t.by == "finger").map(|t| (t.x0, t.y0)) else {
        return false;
    };
    let (i, now) = (hand - 1, m.time);
    let st = &mut m.shard_follow;
    if st.press[i] != Some(origin) {
        (st.press[i], st.peak[i]) = (Some(origin), (0.0, 0.0, 0.0));
        st.points[i].clear();
    }
    push_point(&mut st.points[i], (now, x, y));
    if let Some((vx, vy, moved)) = swipe_of(&st.points[i], origin.0) {
        let p = &mut st.peak[i];
        if vx.abs() > p.0 {
            (p.0, p.1) = (vx.abs(), vy.abs());
        }
        p.2 = p.2.max(moved.abs());
    }
    let (speed, distance) = fling_limits();
    let Some(side) = fling_side(&st.points[i], origin.0, speed, distance) else {
        return false;
    };
    st.fling = Some((now, side));
    st.points[i].clear();
    let p = st.peak[i];
    cvr_host::log!("[VRMenu] shard: flung {} ({:.2} m/s sideways, {:.3} m) (from Rust)\n", if side > 0.0 { "right" } else { "left" }, p.0, p.2);
    true
}

/// A fingertip let go of the panel (menu_main::finish): a press that swiped sideways at least 3 cm without flinging is
/// logged with what it reached, so a fling that feels hard to make can be tuned from the log.
pub(super) fn finger_released(m: &mut Menu, hand: usize) {
    let i = hand - 1;
    let st = &mut m.shard_follow;
    if st.press[i].take().is_none() {
        return;
    }
    st.points[i].clear();
    let (vx, vy, moved) = std::mem::take(&mut st.peak[i]);
    if st.fling.is_none() && moved >= 0.03 {
        let (speed, distance) = fling_limits();
        cvr_host::log!(
            "[VRMenu] shard: a swipe without a fling: {vx:.2} m/s sideways at its fastest (needs {speed:.2}), {vy:.2} m/s up or down then, {moved:.3} m sideways (needs {distance:.3}) (from Rust)\n"
        );
    }
}

fn set_string_prop(o: &Handle, field: &str, text: &str) {
    let Some(f) = rt::field(o, field) else { return };
    let s = super::lobby_spawn::Str::new(text);
    if let crate::script_call::Value::Ptr(p) = s.v() {
        // SAFETY: `f` is a RED4 String property; `s` holds a valid RED4 CString and `assign` copies it.
        unsafe { f.ty.assign(f.ptr, p) };
    }
}

fn queue_notify_shard(entry: &Handle, title: &str, text: &str, is_crypted: bool, image_id: u64) -> Result<(), &'static str> {
    let evt = ink::new("NotifyShardRead");
    if evt.is_null() {
        return Err("failed to instantiate NotifyShardRead");
    }
    if !entry.is_null() {
        super::menu_main::set_handle_prop(&evt, "entry", entry);
    }
    set_string_prop(&evt, "title", title);
    set_string_prop(&evt, "text", text);
    hset(&evt, "isCrypted", if is_crypted { 1.0 } else { 0.0 });
    if image_id != 0 {
        if let Some(f) = rt::field(&evt, "m_imageId") {
            if f.ty.size() >= 8 {
                // SAFETY: TweakDBID is an 8-byte struct/value on NotifyShardRead.
                unsafe { *(f.ptr as *mut u64) = image_id };
            }
        }
    }
    let ui = super::game_system("GetUISystem");
    if ui.is_null() {
        return Err("GetUISystem returned null");
    }
    rt::call(&ui, "QueueEvent", &[A::H(&evt)]).ok_or("UISystem.QueueEvent failed")?;
    Ok(())
}

/// An encrypted shard read by hand (shard_hold.rs, at the neck slot): it has no read action, only a crack, so the
/// reader is opened as the game opens one it is given (ShardCollectedInventoryCallback.OpenShardPopup): the journal
/// entry its crack action's effector names, scrambled, with the item, so CRACK SHARD is offered. True when the reader
/// takes it.
pub(super) fn open_encrypted(item: &Id16) -> bool {
    let crack = so("ItemActionsHelper", "GetCrackAction", &[item.a()]);
    if crack.is_null() {
        return false;
    }
    let effector = rt::obj(&crack, "Effector", &[]);
    let journal = if effector.is_null() { String::new() } else { s(&effector, "JournalEntry", &[]) };
    let j = jm();
    if journal.is_empty() || j.is_null() {
        cvr_host::log!("[VRMenu] shard: an encrypted shard without a journal entry (from Rust)\n");
        return false;
    }
    let (ja, ka) = (Arg::new(&journal), Arg::new("gameJournalOnscreen"));
    let entry = o(&j, "GetEntryByString", &[ja.a(), ka.a()]);
    if entry.is_null() {
        cvr_host::log!("[VRMenu] shard: the encrypted shard's journal entry {journal:?} was not found (from Rust)\n");
        return false;
    }
    let evt = ink::new("NotifyShardRead");
    if evt.is_null() {
        return false;
    }
    super::menu_main::set_handle_prop(&evt, "entry", &entry);
    set_string_prop(&evt, "title", &s(&entry, "GetTitle", &[]));
    set_string_prop(&evt, "text", &s(&entry, "GetDescription", &[]));
    hset(&evt, "isCrypted", 1.0);
    if let Some(f) = rt::field(&evt, "itemID").filter(|f| f.ty.size() >= 16) {
        // SAFETY: NotifyShardRead's ItemID field, 16 bytes.
        unsafe { core::ptr::copy_nonoverlapping(item.0.as_ptr().cast::<u8>(), f.ptr.cast::<u8>(), 16) };
    }
    // queued as the game queues it, so it reaches PopupsManager.OnShardRead (the reader's own way in)
    let ui = super::game_system("GetUISystem");
    !ui.is_null() && rt::call(&ui, "QueueEvent", &[A::H(&evt)]).is_some()
}

/// Dev command: `shard [long|real|crypted|status|scroll <dy>|close]`
pub(in crate::mechanics) fn dev(arg: &str) -> String {
    let mut parts = arg.split_whitespace();
    let sub = parts.next().unwrap_or("long");
    match sub {
        "status" => super::menu_main::dev_shard_status(),
        "close" => {
            super::menu_main::dev_open("close");
            "close requested".into()
        }
        "scroll" => {
            let dy: f64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(280.0);
            super::menu_main::dev_shard_scroll(dy)
        }
        "real" => {
            let j = jm();
            if j.is_null() {
                return "no JournalManager".into();
            }
            let Some(arr) = rt::static_call("CodexUtils", "GetShardsDataArray", &[A::H(&j), A::H(&Handle::null())]) else {
                return "CodexUtils.GetShardsDataArray failed".into();
            };
            let mut best: Option<(f64, String, String, usize)> = None;
            for it in items(&rt::Val::of(&arr)) {
                let h = it.handle();
                if pf(&h, "isHeader").is_some_and(|v| v.bool()) {
                    continue;
                }
                let d = pf(&h, "data").map(|v| v.handle()).unwrap_or_else(Handle::null);
                if d.is_null() {
                    continue;
                }
                let hash = pnum(&d, "hash");
                let title = ptext(&d, "title");
                let desc = ptext(&d, "description");
                let len = loc(&desc).chars().count();
                if best.as_ref().is_none_or(|b| len > b.3) {
                    best = Some((hash, title, desc, len));
                }
            }
            let Some((hash, mut title, mut desc, len)) = best else {
                return "no unlocked shards in journal".into();
            };
            let mut image_id = 0u64;
            let entry = o(&j, "GetEntry", &[A::N(hash)]);
            if !entry.is_null() {
                let et = s(&entry, "GetTitle", &[]);
                let ed = s(&entry, "GetDescription", &[]);
                if !et.is_empty() {
                    title = et;
                }
                if !ed.is_empty() {
                    desc = ed;
                }
                image_id = id(&entry, "GetIconID", &[]);
            }
            match queue_notify_shard(&entry, &title, &desc, false, image_id) {
                Ok(()) => format!("queued real NotifyShardRead ({:?}, {} chars, image={:#x})", loc(&title), len, image_id),
                Err(e) => format!("failed: {e}"),
            }
        }
        "crypted" => {
            let title = "NETWATCH ENCRYPTED ARCHIVE // MK-IV";
            let text = "ENCRYPTED PAYLOAD BLOCK 0x7F2A\n\n\
                Intercepted Militech convoy telemetry routed through Watson sub-net relay #14.\n\
                Decryption requires an active cyberdeck breach sequence.\n\n\
                Packet 01: 8A 4C 91 E0 55 1F 09 B7 22 D4 61 0A\n\
                Packet 02: 3E 77 C8 19 40 A2 FF 11 98 6B 03 5C\n\
                Packet 03: D0 18 44 9E 72 B5 2C 61 0F 83 E4 29\n\n\
                Additional metadata appended for scroll verification across multiple lines in the 3D VR Shard Reader.";
            match queue_notify_shard(&Handle::null(), title, text, true, 0) {
                Ok(()) => "queued crypted NotifyShardRead via UISystem.QueueEvent".into(),
                Err(e) => format!("failed: {e}"),
            }
        }
        _ => {
            let title = "VR SHARD READER DIAGNOSTIC // NIGHT CITY ARCHIVE";
            let mut text = String::new();
            for i in 1..=14 {
                text.push_str(&format!(
                    "Paragraph {i:02}: Night City telemetry log entry #{i:02}. Verify crisp 3D world-space rendering, zero flat 2D screen lock, and smooth scrolling via Right Stick Y, trigger/finger drag, and Up/Down arrows.\n\n"
                ));
            }
            text.push_str("END OF SHARD — BOTTOM LINE REACHED.");
            match queue_notify_shard(&Handle::null(), title, &text, false, 0) {
                Ok(()) => format!("queued long NotifyShardRead ({} chars) via UISystem.QueueEvent", text.chars().count()),
                Err(e) => format!("failed: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deg(d: f64) -> f64 {
        d.to_radians()
    }

    #[test]
    fn heading_holds_while_the_head_is_within_the_follow_angle() {
        assert_eq!(step_yaw(0.0, deg(20.0), false, START, 1.0 / 60.0), (0.0, false));
        assert_eq!(step_yaw(0.0, deg(-24.0), false, START, 1.0 / 60.0), (0.0, false));
    }

    #[test]
    fn heading_eases_after_the_head_and_stops_close_to_it() {
        let head = deg(40.0);
        let (mut yaw, mut catching) = step_yaw(0.0, head, false, START, 1.0 / 60.0);
        assert!(catching && yaw > 0.0 && yaw < deg(3.0), "a first small step, not a jump: {yaw}");
        for _ in 0..180 {
            (yaw, catching) = step_yaw(yaw, head, catching, START, 1.0 / 60.0);
        }
        assert!(!catching, "stopped within FOLLOW_STOP");
        assert!((head - yaw).abs() < deg(2.0), "{yaw}");
    }

    #[test]
    fn heading_turns_the_short_way_across_the_back() {
        // the head at -170 deg from a heading of 170 deg is 20 deg away, not 340
        assert_eq!(step_yaw(deg(170.0), deg(-170.0), false, START, 1.0 / 60.0), (deg(170.0), false));
        let (yaw, _) = step_yaw(deg(170.0), deg(-150.0), false, START, 0.5);
        // 40 deg the short way (through 180), eased: past 180 and not yet at -150
        assert!(yaw > deg(-180.0) && yaw < deg(-150.0), "{}", yaw.to_degrees());
    }

    const X0: f64 = 1600.0;
    /// The default follow angle (25 deg).
    const START: f64 = 25.0 * std::f64::consts::PI / 180.0;

    /// A fingertip's press: from (X0, 800) through each (vx, vy, t) leg in turn (m/s for t s), sampled at 90 Hz, kept
    /// as fling_check keeps it.
    fn press(legs: &[(f64, f64, f64)]) -> Vec<(f64, f64, f64)> {
        let (mut s, mut x, mut y) = (0.0, X0, 800.0);
        let mut points = vec![(s, x, y)];
        for &(vx, vy, t) in legs {
            for _ in 0..(t * 90.0).round() as usize {
                (s, x, y) = (s + 1.0 / 90.0, x + vx * PX / 90.0, y + vy * PX / 90.0);
                push_point(&mut points, (s, x, y));
            }
        }
        points
    }

    #[test]
    fn a_fast_sideways_swipe_flings_to_its_side() {
        assert_eq!(fling_side(&press(&[(2.0, 0.1, 0.1)]), X0, 1.2, 0.07), Some(1.0));
        assert_eq!(fling_side(&press(&[(-2.0, 0.0, 0.1)]), X0, 1.2, 0.07), Some(-1.0));
    }

    #[test]
    fn slow_short_or_upright_moves_do_not_fling() {
        assert_eq!(fling_side(&press(&[(0.6, 0.0, 0.5)]), X0, 1.2, 0.07), None, "slow");
        assert_eq!(fling_side(&press(&[(2.0, 0.0, 0.02)]), X0, 1.2, 0.07), None, "too short");
        assert_eq!(fling_side(&press(&[(0.3, 3.0, 0.1)]), X0, 1.2, 0.07), None, "a quick scroll");
    }

    #[test]
    fn up_or_down_movement_does_not_stop_a_fling() {
        // a 12 cm scroll down, then a fast sideways flick
        assert_eq!(fling_side(&press(&[(0.0, 0.4, 0.3), (2.0, 0.2, 0.1)]), X0, 1.2, 0.07), Some(1.0));
        // a fast diagonal flick
        assert_eq!(fling_side(&press(&[(-1.5, 2.0, 0.1)]), X0, 1.2, 0.07), Some(-1.0));
    }

    #[test]
    fn a_wider_follow_angle_holds_longer() {
        assert_eq!(step_yaw(0.0, deg(35.0), false, deg(40.0), 1.0 / 60.0), (0.0, false));
        assert!(step_yaw(0.0, deg(35.0), false, START, 1.0 / 60.0).1, "past the default 25 deg it turns");
    }

    #[test]
    fn the_fling_limits_come_from_the_settings() {
        // 0.9 m/s over about 11 cm: not past the default 1.2 m/s, past a speed set to 0.8
        let p = press(&[(0.9, 0.0, 0.12)]);
        assert_eq!(fling_side(&p, X0, 1.2, 0.07), None);
        assert_eq!(fling_side(&p, X0, 0.8, 0.07), Some(1.0));
        // 2 m/s over about 4.4 cm: short of the default 7 cm, past a distance set to 4 cm
        let p = press(&[(2.0, 0.0, 0.025)]);
        assert_eq!(fling_side(&p, X0, 1.2, 0.07), None);
        assert_eq!(fling_side(&p, X0, 1.2, 0.04), Some(1.0));
    }

    #[test]
    fn points_keep_only_the_fling_window() {
        let p = press(&[(1.0, 0.0, 0.5)]);
        assert!(p.len() >= 2);
        assert!(p.last().unwrap().0 - p[0].0 <= FLING_WINDOW + 1e-9);
    }
}
