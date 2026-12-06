//! SAVE GAME inside the VR menu: native save enumeration (`RequestSavesForSave`), live thumbnails & metadata,
//! creating a new manual save (`ManualSave("ManualSave-")`), quick saving (`QuickSave()`), overwriting an
//! existing manual save (`OverrideSave(index)`), and deleting an existing manual save (`DeleteSavedGame(index)`),
//! with full save-lock awareness and `OnSavingComplete` feedback.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, A};
use super::menu_core::*;
use super::menu_gameplay as gp;
use super::menu_gpdata as gd;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use crate::script_call::Value;
use red4ext_abi::handle::Handle;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

const W: f64 = 1780.0;
const H: f64 = 1305.0;
const MANUAL_PREFIX: &str = "ManualSave-";

#[derive(Clone)]
struct Info {
    index: i64,
    save_id: f64,
    stamp: u64,
    valid: bool,
    life: f64,
    level: f64,
    seconds: f64,
    quest: String,
    internal: String,
    version: String,
    location: String,
}

fn info_of(h: &Handle) -> Info {
    Info {
        index: pnum(h, "saveIndex") as i64,
        save_id: pnum(h, "saveID"),
        stamp: pf(h, "timestamp").map_or(0, |v| unsafe { *(v.ptr as *const u64) }),
        valid: pf(h, "isValid").is_some_and(|v| v.bool()),
        life: pnum(h, "lifePath"),
        level: pnum(h, "level"),
        seconds: pnum(h, "playTime").max(pnum(h, "playthroughTime")),
        quest: ptext(h, "trackedQuest"),
        internal: ptext(h, "internalName"),
        version: ptext(h, "gameVersion"),
        location: ptext(h, "locationName"),
    }
}

struct Ctx {
    handler: Handle,
    listener: Handle,
    records: HashMap<i64, Info>,
    names: Vec<String>,
    images: HashMap<i64, Handle>,
    revision: u64,
    received: usize,
    total: usize,
    loading: bool,
    timed_out: bool,
    saving: bool,
    has_free_slot: bool,
    last_complete: Option<bool>,
    last_deleted: Option<bool>,
    closed: bool,
}

struct SharedSave(Ctx);
// SAFETY: engine reference-counted handles accessed strictly under the mutex.
unsafe impl Send for SharedSave {}

static SAVE: std::sync::Mutex<Option<SharedSave>> = std::sync::Mutex::new(None);
static LISTENER_PTR: AtomicUsize = AtomicUsize::new(0);

fn save_lock() -> std::sync::MutexGuard<'static, Option<SharedSave>> {
    SAVE.lock().unwrap_or_else(|p| p.into_inner())
}

fn with<R>(f: impl FnOnce(&mut Ctx) -> R) -> Option<R> {
    save_lock().as_mut().map(|s| f(&mut s.0))
}

/// True when `listener` is our own VR menu SaveGameMenuGameController instance.
pub(crate) fn is_our_listener(listener: &Handle) -> bool {
    let p = LISTENER_PTR.load(Ordering::Acquire);
    p != 0 && listener.instance as usize == p
}

/// True when Cyberpunk's engine currently disallows saving (combat, scene lock, etc.).
pub(super) fn saving_locked() -> bool {
    let g = rt::game();
    let locked = rt::static_outs("GameInstance", "IsSavingLocked", &[A::P((&g as *const crate::script_call::GameInstance).cast())])
        .and_then(|(ret, _)| ret)
        .is_some_and(|o| rt::Val::of(&o).bool());
    if locked {
        return true;
    }
    let pl = player();
    !pl.is_null() && b(&pl, "IsInCombat", &[])
}

fn open() {
    let handler = super::requests_handler().unwrap_or_else(|_| Handle::null());
    let listener = ink::new("SaveGameMenuGameController");
    LISTENER_PTR.store(listener.instance as usize, Ordering::Release);
    let mut registered = 0;
    for cb in ["OnSavesForSaveReady", "OnSaveMetadataReady", "OnSavingComplete", "OnSaveDeleted"] {
        registered += rt::call(&handler, "RegisterToCallback", &[A::Name(cname(cb)), A::H(&listener), A::Name(cname(cb))]).is_some() as i32;
    }
    let prefix = Arg::new(MANUAL_PREFIX);
    let has_free_slot = b(&handler, "HasFreeSaveSlot", &[prefix.a()]);
    cvr_host::log!(
        "[VRMenu] save: requested saves for save, {registered} callback(s) registered, free_slot={has_free_slot}\n"
    );
    save_lock().replace(SharedSave(Ctx {
        handler: handler.clone(),
        listener,
        records: HashMap::new(),
        names: Vec::new(),
        images: HashMap::new(),
        revision: 0,
        received: 0,
        total: 0,
        loading: true,
        timed_out: false,
        saving: false,
        has_free_slot,
        last_complete: None,
        last_deleted: None,
        closed: false,
    }));
    rt::call(&handler, "RequestSavesForSave", &[]);
}

fn refresh() {
    let h = with(|c| {
        if c.saving {
            return None;
        }
        c.loading = true;
        c.timed_out = false;
        Some(c.handler.clone())
    })
    .flatten();
    if let Some(h) = h {
        let prefix = Arg::new(MANUAL_PREFIX);
        let free = b(&h, "HasFreeSaveSlot", &[prefix.a()]);
        with(|c| {
            c.has_free_slot = free;
        });
        rt::call(&h, "RequestSavesForSave", &[]);
    }
}

pub(crate) fn names_ready(listener: &Handle, names: Vec<String>) {
    if !is_our_listener(listener) {
        return;
    }
    cvr_host::log!("[VRMenu] save: {} manual save slot(s) ready\n", names.len());
    let Some(handler) = with(|c| {
        c.names = names.clone();
        c.revision += 1;
        c.handler.clone()
    }) else {
        return;
    };
    let prefix = Arg::new(MANUAL_PREFIX);
    let free = b(&handler, "HasFreeSaveSlot", &[prefix.a()]);
    let mut images = HashMap::new();
    for i in 0..names.len() {
        let img = ink::new("inkImageWidget");
        rt::call(&handler, "RequestSavedGameScreenshot", &[A::N(i as f64), A::H(&img)]);
        images.insert(i as i64, img);
    }
    with(|c| {
        c.has_free_slot = free;
        c.records = HashMap::new();
        c.images = images;
        c.received = 0;
        c.total = names.len();
        c.loading = !names.is_empty();
        c.revision += 1;
    });
}

pub(crate) fn metadata_ready(listener: &Handle, info: &Handle) {
    if !is_our_listener(listener) {
        return;
    }
    let i = info_of(info);
    with(|c| {
        if c.names.get(i.index as usize).is_none() {
            return;
        }
        if !c.records.contains_key(&i.index) {
            c.received += 1;
        }
        c.records.insert(i.index, i);
        c.loading = c.received < c.total;
        c.revision += 1;
    });
}

pub(crate) fn saving_complete(listener: &Handle, success: bool) {
    if !is_our_listener(listener) {
        return;
    }
    cvr_host::log!("[VRMenu] save: OnSavingComplete success={success}\n");
    with(|c| {
        c.saving = false;
        c.last_complete = Some(success);
        c.revision += 1;
    });
}

pub(crate) fn save_deleted(listener: &Handle, result: bool, idx: i32) {
    if !is_our_listener(listener) {
        return;
    }
    cvr_host::log!("[VRMenu] save: OnSaveDeleted result={result} idx={idx}\n");
    with(|c| {
        c.last_deleted = Some(result);
        c.revision += 1;
    });
}

fn trigger_new_save() -> bool {
    if saving_locked() {
        return false;
    }
    let h = with(|c| {
        if c.saving || !c.has_free_slot {
            return None;
        }
        c.saving = true;
        c.revision += 1;
        Some(c.handler.clone())
    })
    .flatten();
    let Some(h) = h else { return false };
    let prefix = Arg::new(MANUAL_PREFIX);
    rt::call(&h, "ManualSave", &[prefix.a()]).is_some()
}

fn trigger_quick_save() -> bool {
    if saving_locked() {
        return false;
    }
    let h = with(|c| {
        if c.saving {
            return None;
        }
        c.saving = true;
        c.revision += 1;
        Some(c.handler.clone())
    })
    .flatten();
    let Some(h) = h else { return false };
    rt::call(&h, "QuickSave", &[]).is_some()
}

fn trigger_overwrite(index: i64) -> bool {
    if saving_locked() {
        return false;
    }
    let h = with(|c| {
        if c.saving || c.names.get(index as usize).is_none() {
            return None;
        }
        c.saving = true;
        c.revision += 1;
        Some(c.handler.clone())
    })
    .flatten();
    let Some(h) = h else { return false };
    rt::call(&h, "OverrideSave", &[A::N(index as f64)]).is_some()
}

fn trigger_delete(index: i64) -> bool {
    let h = with(|c| {
        if c.saving || c.names.get(index as usize).is_none() {
            return None;
        }
        c.revision += 1;
        Some(c.handler.clone())
    })
    .flatten();
    let Some(h) = h else { return false };
    rt::call(&h, "DeleteSavedGame", &[A::N(index as f64)]).is_some()
}

fn close() {
    LISTENER_PTR.store(0, Ordering::Release);
    let c = save_lock().take().map(|s| s.0);
    if let Some(c) = c.filter(|c| !c.closed) {
        for cb in ["OnSavesForSaveReady", "OnSaveMetadataReady", "OnSavingComplete", "OnSaveDeleted"] {
            rt::call(&c.handler, "UnregisterFromCallback", &[A::Name(cname(cb)), A::H(&c.listener), A::Name(cname(cb))]);
        }
        rt::call(&c.handler, "CancelSavesRequest", &[]);
        rt::call(&c.handler, "CancelSavedGameScreenshotRequests", &[]);
    }
}

fn sorted_saves() -> Vec<Info> {
    let mut list: Vec<Info> = with(|c| (0..c.total as i64).filter_map(|i| c.records.get(&i).cloned()).collect()).unwrap_or_default();
    list.sort_by(|a, b| b.stamp.cmp(&a.stamp).then(a.index.cmp(&b.index)));
    list
}

// ---------------------------------------------------------------- the view
#[derive(Default)]
pub(super) struct SaveState {
    open: bool,
    seen_revision: Option<u64>,
    started: f64,
    save_at: Option<f64>,
    selection: Option<i64>,
    confirm: Option<&'static str>,
    draw_at: f64,
    offset: Option<f64>,
}

fn tr(ru: &str, en: &str) -> String {
    loc::tr(ru, en)
}

fn life(v: f64) -> String {
    if v == ev("inkLifePath", "Nomad") {
        tr("КОЧЕВНИК", "NOMAD")
    } else if v == ev("inkLifePath", "Corporate") {
        tr("КОРПОРАТ", "CORPO")
    } else if v == ev("inkLifePath", "StreetKid") {
        tr("ДИТЯ УЛИЦ", "STREETKID")
    } else {
        tr("ПРОХОЖДЕНИЕ", "PLAYTHROUGH")
    }
}

fn duration(seconds: f64) -> String {
    let minutes = (seconds.max(0.0) / 60.0).floor() as i64;
    let hours = minutes / 60;
    if hours > 0 {
        format!("{hours}{}{}{}", tr(" ч. ", " h "), minutes % 60, tr(" мин.", " min"))
    } else {
        format!("{minutes}{}", tr(" мин.", " min"))
    }
}

fn date(p: &Handle, x: f64, y: f64, w: f64, h: f64, stamp: u64, size: f64) -> Handle {
    let label = k::text(p, x, y, w, h, "", size, k::CYAN, "right", false);
    ink::call(&label, "SetDateTimeByTimestamp", &[Value::U64(stamp)]);
    label
}

fn preview(p: &Handle, index: i64, x: f64, y: f64, w: f64, h: f64) {
    k::round_fill(p, x, y, w, h, k::BLACK, 0.8, Some(5.0));
    let Some(img) = with(|c| c.images.get(&index).cloned()).flatten() else { return };
    if let Some(v) = crate::script_call::enum_value("inkEAnchor", "TopLeft") {
        ink::call(&img, "SetAnchor", &[Value::U64(v as u64)]);
    }
    ink::v2(&img, "SetAnchorPoint", 0.0, 0.0);
    ink::v2(&img, "SetRenderTransformPivot", 0.0, 0.0);
    ink::v2(&img, "SetScale", 1.0, 1.0);
    ink::reparent(&img, p);
    ink::move_to(&img, x, y);
    ink::size(&img, w, h);
    ink::opacity(&img, 1.0);
    ink::visible(&img, true);
}

#[allow(clippy::too_many_arguments)]
fn action(m: &mut Menu, p: &Handle, x: f64, y: f64, w: f64, ru: &str, en: &str, f: Act, enabled: bool, key: &str) -> BtnRef {
    let b = gp::hub_action(m, p, P1X, x, y, w, &tr(ru, en), f, enabled, None, None);
    *b.key.borrow_mut() = Some(key.to_string());
    b
}

fn draw_confirm(m: &mut Menu, p: &Handle, info: &Info, saving: bool, locked: bool) {
    preview(p, info.index, 80.0, 135.0, 400.0, 225.0);
    k::text(p, 520.0, 155.0, 1150.0, 60.0, &k::clip(&loc(&info.quest), 62), 38.0, k::WHITE, "left", false);
    k::text(p, 520.0, 230.0, 1100.0, 50.0, &format!("{}  /  {}", info.internal, duration(info.seconds)), 29.0, k::CYAN, "left", false);
    date(p, 520.0, 295.0, 1100.0, 44.0, info.stamp, 27.0);

    let is_del = m.gp.save.confirm == Some("delete");
    let heading = if is_del {
        tr("УДАЛИТЬ ЭТО СОХРАНЕНИЕ?", "DELETE THIS SAVE?")
    } else {
        tr("ПЕРЕЗАПИСАТЬ ЭТО СОХРАНЕНИЕ?", "OVERWRITE THIS SAVE?")
    };
    let border_col = if is_del { k::RED } else { k::YELLOW };
    k::round_fill(p, 80.0, 425.0, W - 160.0, 520.0, k::BLACK, 1.0, Some(16.0));
    k::cut_frame(&mut m.pool, p, 80.0, 425.0, W - 160.0, 520.0, border_col, 0.85, Some(20.0), Some(2.0));
    k::text(p, 125.0, 460.0, W - 250.0, 65.0, &heading, 40.0, border_col, "left", false);
    k::rect(p, 125.0, 545.0, W - 250.0, 2.0, k::CYAN, 0.5);
    let message = if is_del {
        tr("Файл сохранения будет удалён безвозвратно.", "This save file will be permanently deleted.")
    } else if locked {
        tr("Сохранение сейчас заблокировано игрой (бой или сюжетная сцена).", "Saving is currently locked by the game (combat or scene).")
    } else {
        tr("Текущий прогресс заменит выбранное сохранение.", "Your current progress will overwrite the selected save.")
    };
    k::text(p, 125.0, 590.0, W - 250.0, 200.0, &message, 35.0, k::WHITE, "left", true);

    if saving {
        k::text(p, 125.0, 840.0, W - 250.0, 65.0, &tr("Сохранение…", "Saving…"), 34.0, k::YELLOW, "center", false);
        return;
    }
    let idx = info.index;
    if is_del {
        action(
            m,
            p,
            740.0,
            840.0,
            440.0,
            "УДАЛИТЬ",
            "DELETE",
            Rc::new(move |m: &mut Menu, _| {
                if trigger_delete(idx) {
                    (m.gp.save.confirm, m.gp.save.selection) = (None, None);
                    gp::redraw(m);
                } else {
                    let t = m.tx("blocked");
                    toast(m, &t);
                }
            }),
            true,
            "saveDeleteConfirm",
        );
    } else {
        action(
            m,
            p,
            240.0,
            840.0,
            440.0,
            "УДАЛИТЬ СЛОТ",
            "DELETE SLOT",
            Rc::new(move |m: &mut Menu, _| {
                m.gp.save.confirm = Some("delete");
                gp::redraw(m);
            }),
            true,
            "saveDeleteAsk",
        );
        action(
            m,
            p,
            740.0,
            840.0,
            440.0,
            "ПЕРЕЗАПИСАТЬ",
            "OVERWRITE",
            Rc::new(move |m: &mut Menu, _| {
                if trigger_overwrite(idx) {
                    m.gp.save.save_at = Some(m.time);
                    gp::redraw(m);
                } else {
                    let t = tr("Сохранение сейчас недоступно", "Cannot save right now");
                    toast(m, &t);
                }
            }),
            !locked,
            "saveOverwriteConfirm",
        );
    }
    action(
        m,
        p,
        1210.0,
        840.0,
        440.0,
        "ОТМЕНА",
        "CANCEL",
        Rc::new(|m: &mut Menu, _| {
            (m.gp.save.confirm, m.gp.save.selection) = (None, None);
            gp::redraw(m);
        }),
        true,
        "saveCancel",
    );
}

pub(super) fn draw(m: &mut Menu, p: &Handle, _p2: &Handle) {
    if !m.gp.save.open || save_lock().is_none() {
        m.gp.save = SaveState { open: true, started: m.time, ..Default::default() };
        open();
    }
    glass(m, p, W, H, Some((P1X, P1Y)));
    gp::title(p, &tr("СОХРАНИТЬ ИГРУ", "SAVE GAME"), W);

    let (loading, saving, has_free, timed_out, received) =
        with(|c| (c.loading, c.saving, c.has_free_slot, c.timed_out, c.received)).unwrap_or((false, false, true, false, 0));
    let locked = saving_locked();

    let refresh_b = gp::head_action(
        m,
        p,
        P1X,
        W - 72.0,
        &tr("ОБНОВИТЬ", "REFRESH"),
        Rc::new(|m: &mut Menu, _| {
            (m.gp.save.confirm, m.gp.save.selection, m.gp.save.started) = (None, None, m.time);
            refresh();
            gp::redraw(m);
        }),
        !loading && !saving,
        None,
    );
    *refresh_b.key.borrow_mut() = Some("saveRefresh".into());

    let qs_b = gp::head_action(
        m,
        p,
        P1X,
        refresh_b.x.get() - P1X - 12.0,
        &tr("БЫСТРОЕ СОХР.", "QUICK SAVE"),
        Rc::new(|m: &mut Menu, _| {
            if trigger_quick_save() {
                m.gp.save.save_at = Some(m.time);
                gp::redraw(m);
            } else {
                let t = tr("Сохранение сейчас недоступно", "Cannot save right now");
                toast(m, &t);
            }
        }),
        !saving && !locked,
        None,
    );
    *qs_b.key.borrow_mut() = Some("saveQuick".into());

    let back_b = gp::head_action(
        m,
        p,
        P1X,
        qs_b.x.get() - P1X - 12.0,
        &tr("МЕНЮ", "MENU"),
        Rc::new(|m: &mut Menu, _| gp::open_section(m, "game")),
        !saving,
        None,
    );
    *back_b.key.borrow_mut() = Some("saveBack".into());

    let sel_info = m.gp.save.selection.and_then(|i| with(|c| c.records.get(&i).cloned()).flatten());
    if let (Some(_), Some(info)) = (m.gp.save.confirm, sel_info) {
        return draw_confirm(m, p, &info, saving, locked);
    }

    let mut rows = Vec::new();

    // Row 0: prominent NEW SAVE slot
    let can_new = !saving && !locked && has_free;
    rows.push(Row {
        h: 156.0,
        build: Rc::new(move |m: &mut Menu, row: &Handle, it: RowCtx| {
            let w = it.cw - 12.0;
            let accent = if can_new { k::YELLOW } else { k::GREY };
            let bg = k::round_fill(row, 6.0, 6.0, w, 140.0, if can_new { k::YELLOW } else { k::ICE }, if can_new { 0.11 } else { 0.04 }, Some(10.0));
            let edge = k::round_edge(row, 6.0, 6.0, w, 140.0, accent, if can_new { 0.85 } else { 0.4 }, Some(10.0));
            // Plus badge
            k::round_fill(row, 30.0, 32.0, 88.0, 88.0, accent, 0.18, Some(10.0));
            k::text(row, 30.0, 26.0, 88.0, 96.0, "+", 64.0, accent, "center", false);
            let title = if saving {
                tr("СОХРАНЕНИЕ…", "SAVING…")
            } else {
                tr("НОВОЕ СОХРАНЕНИЕ", "NEW SAVE")
            };
            let sub = if locked {
                tr("Сохранение сейчас заблокировано (бой или сюжетная сцена)", "Saving is currently locked (combat or scene)")
            } else if !has_free {
                tr("Нет свободных слотов — выберите существующее сохранение ниже для перезаписи", "No free manual slots — select an existing save below to overwrite")
            } else {
                tr("Создать новый слот ручного сохранения (ManualSave)", "Create a new manual save slot (ManualSave)")
            };
            k::text(row, 145.0, 26.0, w - 180.0, 52.0, &title, 38.0, if can_new { k::YELLOW } else { k::GREY }, "left", false);
            k::text(row, 145.0, 82.0, w - 180.0, 44.0, &sub, 25.0, if can_new { k::WHITE } else { k::GREY }, "left", false);
            let b = button(
                m,
                "p1",
                &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                6.0,
                6.0,
                w,
                140.0,
                Some(Rc::new(move |m: &mut Menu, _| {
                    if !can_new {
                        let t = tr("Сохранение сейчас недоступно", "Cannot save right now");
                        toast(m, &t);
                        return;
                    }
                    if trigger_new_save() {
                        m.gp.save.save_at = Some(m.time);
                        gp::redraw(m);
                    } else {
                        let t = tr("Не удалось создать сохранение", "Could not create save");
                        toast(m, &t);
                    }
                })),
                Some(Rc::new(move |h, _| {
                    ink::opacity(&bg, if h && can_new { 0.22 } else if can_new { 0.11 } else { 0.04 });
                    k::tint(&edge, accent, Some(if h && can_new { 1.0 } else if can_new { 0.85 } else { 0.4 }));
                })),
            );
            *b.key.borrow_mut() = Some("saveNew".into());
        }),
    });

    // Rows 1..N: existing manual saves (click to overwrite or delete)
    let saves = sorted_saves();
    for save in saves {
        rows.push(Row {
            h: 190.0,
            build: Rc::new(move |m: &mut Menu, row: &Handle, it: RowCtx| {
                let w = it.cw - 12.0;
                let bg = k::round_fill(row, 6.0, 5.0, w, 177.0, k::ICE, 0.04, Some(8.0));
                let edge = k::round_edge(row, 6.0, 5.0, w, 177.0, k::CYAN, 0.45, Some(8.0));
                preview(row, save.index, 18.0, 14.0, 260.0, 146.0);
                let title = if save.valid { loc(&save.quest) } else { tr("Повреждённое сохранение", "Corrupted save") };
                k::text(row, 300.0, 16.0, w - 650.0, 48.0, &k::clip(&title, 56), 34.0, k::WHITE, "left", false);
                k::text(row, w - 330.0, 20.0, 310.0, 38.0, &format!("{}{}", tr("Версия ", "Version "), save.version), 23.0, k::GREY, "right", false);
                k::text(
                    row,
                    300.0,
                    79.0,
                    w - 330.0,
                    40.0,
                    &format!("{}   /   {}   /   {}{}   /   {}", duration(save.seconds), life(save.life), tr("Уровень ", "Level "), save.level.floor() as i64, k::clip(&loc(&save.location), 38)),
                    25.0,
                    k::CYAN,
                    "left",
                    false,
                );
                k::text(row, 300.0, 130.0, 760.0, 32.0, &format!("{}  —  {}", save.internal, tr("нажмите, чтобы перезаписать", "click to overwrite")), 23.0, k::GREY, "left", false);
                date(row, w - 490.0, 130.0, 470.0, 32.0, save.stamp, 24.0);
                let idx = save.index;
                let b = button(
                    m,
                    "p1",
                    &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                    6.0,
                    5.0,
                    w,
                    177.0,
                    Some(Rc::new(move |m: &mut Menu, _| {
                        if with(|c| c.saving).unwrap_or(false) {
                            return;
                        }
                        (m.gp.save.selection, m.gp.save.confirm) = (Some(idx), Some("overwrite"));
                        gp::redraw(m);
                    })),
                    Some(Rc::new(move |h, _| {
                        ink::opacity(&bg, if h { 0.14 } else { 0.04 });
                        k::tint(&edge, if h { k::YELLOW } else { k::CYAN }, Some(if h { 1.0 } else { 0.45 }));
                    })),
                );
                *b.key.borrow_mut() = Some(format!("saveSlot:{}", gd::fmt_g(save.save_id)));
            }),
        });
    }

    let keep = m.gp.save.offset;
    let v = gp::glist(m, p, "p1", "p1", P1X, 115.0, W, rows, 1050.0, keep);
    v.borrow_mut().enable_mask();

    let foot = if saving {
        tr("Идёт сохранение игры…", "Saving game…")
    } else if loading {
        tr("Загрузка списка ручных сохранений…", "Loading manual saves…")
    } else if timed_out {
        tr("Не все данные получены. Нажмите «Обновить».", "Some data is missing. Select Refresh.")
    } else {
        format!(
            "{}  /  {}",
            loc::count(received as i64, "ручное сохранение", "ручных сохранения", "ручных сохранений", "manual save", "manual saves"),
            if locked { tr("Сохранение заблокировано", "Saving locked") } else { tr("Готово к сохранению", "Ready to save") }
        )
    };
    k::text(p, 24.0, 1232.0, W - 48.0, 45.0, &foot, 26.0, if locked { k::RED } else { k::GREY }, "left", false);
}

pub(super) fn update(m: &mut Menu) {
    if !m.gp.save.open {
        return;
    }
    if let Some(ok) = with(|c| c.last_complete.take()).flatten() {
        m.gp.save.save_at = None;
        (m.gp.save.confirm, m.gp.save.selection) = (None, None);
        if ok {
            let t = tr("Игра сохранена", "Game saved");
            toast(m, &t);
            play(m, "confirm");
            m.gp.save.started = m.time;
            refresh();
        } else {
            let t = tr("Не удалось сохранить игру (сохранение заблокировано)", "Save failed (saving is locked)");
            toast(m, &t);
        }
        gp::redraw(m);
        return;
    }
    if let Some(ok) = with(|c| c.last_deleted.take()).flatten() {
        (m.gp.save.confirm, m.gp.save.selection) = (None, None);
        if ok {
            let t = tr("Сохранение удалено", "Save deleted");
            toast(m, &t);
            m.gp.save.started = m.time;
            refresh();
        }
        gp::redraw(m);
        return;
    }
    if with(|c| c.saving).unwrap_or(false) && m.time - m.gp.save.save_at.unwrap_or(m.time) > 15.0 {
        with(|c| {
            c.saving = false;
            c.revision += 1;
        });
        m.gp.save.save_at = None;
        let t = tr("Истекло время ожидания сохранения", "Save timed out");
        toast(m, &t);
        gp::redraw(m);
    }
    let started = m.gp.save.started;
    with(|c| {
        if c.loading && m.time - started > 15.0 {
            c.loading = false;
            c.timed_out = true;
            c.revision += 1;
        }
    });
    let rev = with(|c| c.revision);
    if rev != m.gp.save.seen_revision && m.time - m.gp.save.draw_at > 0.2 {
        m.gp.save.seen_revision = rev;
        m.gp.save.draw_at = m.time;
        gp::redraw(m);
    }
}

pub(super) fn before_build(m: &mut Menu) {
    if m.gp.save.open {
        let off = m.view("p1").map(|v| v.v.borrow().offset);
        if off.is_some() {
            m.gp.save.offset = off;
        }
    }
}

pub(super) fn leave(m: &mut Menu) {
    if m.gp.save.open {
        close();
        m.gp.save = SaveState::default();
    }
}
pub(super) fn detach() {
    LISTENER_PTR.store(0, Ordering::Release);
    let old = save_lock().take();
    drop(old);
}

// ---- Dev helpers for automated live verification
pub(super) fn dev_action(arg: &str) -> String {
    match arg {
        "new" => {
            let ok = trigger_new_save();
            format!("new_save={ok} locked={}", saving_locked())
        }
        "quick" => {
            let ok = trigger_quick_save();
            format!("quick_save={ok} locked={}", saving_locked())
        }
        "status" => {
            let st = with(|c| format!("open=true names={} received={} loading={} saving={} free={} locked={}", c.names.len(), c.received, c.loading, c.saving, c.has_free_slot, saving_locked()))
                .unwrap_or_else(|| format!("open=false locked={}", saving_locked()));
            st
        }
        rest if rest.starts_with("overwrite ") => {
            let idx: i64 = rest["overwrite ".len()..].trim().parse().unwrap_or(0);
            let ok = trigger_overwrite(idx);
            format!("overwrite({idx})={ok} locked={}", saving_locked())
        }
        _ => "save_dev: status | new | quick | overwrite <idx>".into(),
    }
}
