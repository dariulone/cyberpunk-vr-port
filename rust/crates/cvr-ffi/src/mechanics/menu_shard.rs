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
//! - closes via CLOSE button, top-right X, controller B button, menu gesture, or walking away.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, A};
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
const BODY_MAX_H: f64 = 860.0;
const ACTION_Y: f64 = 1034.0;
const ACTION_H: f64 = 76.0;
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
    if title_upper.chars().count() > TITLE_CLIP {
        gp::text_rows(&mut rows, &title_upper, content_w, Some(k::CYAN), Some(34.0));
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
        gp::text_rows(&mut rows, &loc::tr("[ Пустой чип ]", "[ Empty shard ]"), content_w, Some(k::GREY), Some(34.0));
    } else {
        gp::text_rows(&mut rows, &ses.text, content_w, Some(k::TEXT), Some(34.0));
    }
    let vr = list(m, p, "p1", "shard", x, y, BODY_TOP, content_w, rows, BODY_MAX_H, None);
    if vr.borrow().scrollable() {
        vr.borrow_mut().enable_mask();
    }

    // Bottom action bar: CRACK SHARD (if encrypted) + CLOSE
    if ses.can_crack {
        let item_id = ses.item_id;
        let crack_btn = action(
            m,
            p,
            "p1",
            &at(x, y),
            28.0,
            ACTION_Y,
            556.0,
            ACTION_H,
            &loc::tr("ВЗЛОМАТЬ ЧИП", "CRACK SHARD"),
            true,
            Rc::new(move |m: &mut Menu, _| launch_crack(m, item_id)),
            Some(k::YELLOW),
            None,
        );
        *crack_btn.key.borrow_mut() = Some("shardCrack".into());

        let close_btn = action(
            m,
            p,
            "p1",
            &at(x, y),
            616.0,
            ACTION_Y,
            556.0,
            ACTION_H,
            &loc::tr("ЗАКРЫТЬ", "CLOSE"),
            true,
            Rc::new(|m: &mut Menu, _| super::menu_main::close(m)),
            Some(k::CYAN),
            None,
        );
        *close_btn.key.borrow_mut() = Some("shardClose".into());
    } else {
        let bw = 560.0;
        let bx = (SHARD_W - bw) / 2.0;
        let close_btn = action(
            m,
            p,
            "p1",
            &at(x, y),
            bx,
            ACTION_Y,
            bw,
            ACTION_H,
            &loc::tr("ЗАКРЫТЬ", "CLOSE"),
            true,
            Rc::new(|m: &mut Menu, _| super::menu_main::close(m)),
            Some(k::CYAN),
            None,
        );
        *close_btn.key.borrow_mut() = Some("shardClose".into());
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
