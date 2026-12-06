//! The smart frames' photo switcher on the VR menu (the frame by the door of V's stash room, the apartments' frames).
//! The frame's own popup (PopupsManager.OnFrameSwitcherEvent -> FrameSwitcherMenuGameController, a flat game screen
//! the headset cannot use) is taken over: the menu opens standalone beside the frame -- no column, no player summary --
//! as the mirror's appearance editor does. The gallery's photos come from the game's own listing
//! (RequestGameScreenshotsForLoad, to a listener of ours) with their thumbnails (RequestGameScreenshot); a photo picked
//! goes on the frame at once (FrameSwitch: the frame itself is the preview), ACCEPT keeps it, CANCEL or leaving puts
//! the frame's photo back, REMOVE clears it.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_core::*;
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use crate::script_call::Value;
use red4ext_abi::handle::Handle;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;

/// The tiles: two in a row, 16:9.
const TILE_W: f64 = 370.0;
const TILE_H: f64 = 208.0;
const TILE_GAP: f64 = 18.0;
/// At most this many photos are listed (newest first): each is a thumbnail request.
const MAX_SHOTS: usize = 60;
/// Farther from the frame than this the switcher closes (and the photo goes back).
const WALK_AWAY_M: f32 = 5.0;

#[derive(Clone)]
struct Shot {
    path: String,
    /// The path's hash, as the frame keeps its photo (GetPathHash of the path).
    hash: u32,
    index: i32,
    created: u64,
}
#[derive(Clone, Copy, PartialEq)]
struct Photo {
    hash: u32,
    index: i32,
    uv: [f32; 4],
}
#[derive(Default)]
struct Visit {
    frame: Handle,
    original: Option<Photo>,
    shown: Option<Photo>,
    /// The photo whose size is still being read: put on the frame again with its fill once it is known.
    pending_fill: Option<usize>,
    listener: Handle,
    shots: Option<Vec<Shot>>,
    images: HashMap<i32, Handle>,
    /// The thumbnail requests' callback targets (GalleryScreenshotItem objects of ours) -> the photo's index.
    targets: HashMap<usize, i32>,
    target_handles: Vec<Handle>,
    sizes: HashMap<i32, [f32; 2]>,
    requested: bool,
    open_pending: bool,
    accepted: bool,
    revision: u64,
    drawn: u64,
}
/// The visit, one for the process: the hooks run on the game's script thread, the menu on the mechanics' thread. No
/// game call is made while it is held.
struct Shared(Option<Visit>);
// SAFETY: the handles inside are the engine's reference-counted objects, used under the lock only.
unsafe impl Send for Shared {}
static STATE: Mutex<Shared> = Mutex::new(Shared(None));
fn with<R>(f: impl FnOnce(&mut Option<Visit>) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut g.0)
}

fn rect_of(v: Option<Val>) -> [f32; 4] {
    let Some(v) = v else { return [0.0, 0.0, 1.0, 1.0] };
    let n = |f: &str, d: f32| v.f(f).and_then(|x| x.num()).map_or(d, |x| x as f32);
    [n("Left", 0.0), n("Top", 0.0), n("Right", 1.0), n("Bottom", 1.0)]
}
/// A RectF value (Left, Top, Right, Bottom) for the game's calls.
fn rect_value(r: [f32; 4]) -> Option<crate::script_call::Owned> {
    let o = new_struct("RectF")?;
    let v = val(&o);
    for (f, x) in [("Left", r[0]), ("Top", r[1]), ("Right", r[2]), ("Bottom", r[3])] {
        set(&v, f, f64::from(x));
    }
    Some(o)
}
/// GetFilledUV (frameSwitcher.script): the part of a `content` image that fills a `container` of another shape.
fn filled_uv(container: [f32; 2], content: [f32; 2]) -> [f32; 4] {
    if container[0] <= 0.0 || container[1] <= 0.0 || content[0] <= 0.0 || content[1] <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let (cr, pr) = (container[0] / container[1], content[0] / content[1]);
    if (cr - pr).abs() < 1e-4 {
        [0.0, 0.0, 1.0, 1.0]
    } else if cr > pr {
        let scale = container[0] / content[0];
        let top = (1.0 - container[1] / (content[1] * scale)) / 2.0;
        [0.0, top, 1.0, 1.0 - top]
    } else {
        let scale = container[1] / content[1];
        let left = (1.0 - container[0] / (content[0] * scale)) / 2.0;
        [left, 0.0, 1.0 - left, 1.0]
    }
}
fn frame_size(frame: &Handle) -> [f32; 2] {
    let Some(o) = rt::call(frame, "GetFrameSize", &[]) else { return [16.0, 9.0] };
    let v = val(&o);
    let n = |f: &str| v.f(f).and_then(|x| x.num()).unwrap_or(0.0) as f32;
    [n("X"), n("Y")]
}
/// The frame's photo set (FrameSwitch, as the popup's confirm sends it): the frame loads it and keeps it in its state.
fn put(frame: &Handle, photo: Photo) {
    let evt = ink::new("FrameSwitch");
    if evt.is_null() || frame.is_null() {
        return;
    }
    hset(&evt, "hash", f64::from(photo.hash));
    hset(&evt, "index", f64::from(photo.index));
    if let Some(uv) = rt::field(&evt, "uv") {
        for (f, x) in [("Left", photo.uv[0]), ("Top", photo.uv[1]), ("Right", photo.uv[2]), ("Bottom", photo.uv[3])] {
            set(&uv, f, f64::from(x));
        }
    }
    rt::call(frame, "QueueEvent", &[A::H(&evt)]);
}

// ---------------------------------------------------------------- the hooks (game_hooks.rs)
/// PopupsManager.OnFrameSwitcherEvent: the frame's switcher taken over (true: the game's popup is not shown).
pub(super) fn begin(evt: &Handle) -> bool {
    if !super::menu_vendor::interface_enabled() || evt.is_null() {
        return false;
    }
    let frame = rt::field(evt, "frame").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if frame.is_null() {
        return false;
    }
    let hash = rt::field(evt, "hash").and_then(|v| v.num()).unwrap_or(0.0) as u32;
    let index = rt::field(evt, "index").and_then(|v| v.num()).unwrap_or(0.0) as i32;
    let photo = Photo { hash, index, uv: rect_of(rt::field(evt, "uv")) };
    with(|s| *s = Some(Visit { frame, original: Some(photo), shown: Some(photo), open_pending: true, ..Default::default() }));
    cvr_host::log!("[VRMenu] frame: its photo switcher on the VR menu (photo {hash:08X}) (from Rust)\n");
    true
}
/// The listing's listener is ours (GalleryMenuGameController.OnScreenshotsForLoadReady).
pub(super) fn is_listener(this: &Handle) -> bool {
    !this.is_null() && with(|s| s.as_ref().is_some_and(|v| v.listener.instance == this.instance))
}
/// The gallery's photos (an array of GameScreenshotInfo), newest first.
pub(super) fn shots_ready(list: Val) {
    cvr_host::log!(
        "[VRMenu] frame: the listing came as {} (kind {}), {} entries (from Rust)\n",
        list.ty.name().text(),
        list.ty.kind(),
        list.len()
    );
    let mut shots: Vec<Shot> = (0..list.len())
        .filter_map(|i| {
            let s = list.at(i)?;
            let path = s.f("path").map(|v| v.text()).unwrap_or_default();
            let created = s.f("creationDate").and_then(|v| v.num()).unwrap_or(0.0) as u64;
            let hash = s.f("pathHash").and_then(|v| v.num()).unwrap_or(0.0) as u32;
            // the handler's own index of the photo, as the gallery sets it (its position in the listing)
            Some(Shot { path, hash, index: i as i32, created })
        })
        .filter(|s| !s.path.is_empty())
        .collect();
    shots.sort_by(|a, b| b.created.cmp(&a.created));
    shots.truncate(MAX_SHOTS);
    cvr_host::log!("[VRMenu] frame: {} photo(s) in the gallery (from Rust)\n", shots.len());
    with(|s| {
        if let Some(v) = s.as_mut() {
            v.shots = Some(shots);
            v.revision += 1;
        }
    });
}
/// A thumbnail request's target is ours (GalleryScreenshotItem.OnScreenshotLoaded).
pub(super) fn is_target(this: &Handle) -> bool {
    !this.is_null() && with(|s| s.as_ref().is_some_and(|v| v.targets.contains_key(&(this.instance as usize))))
}
/// A thumbnail loaded: its photo's size (for the frame's fill and the tile's).
pub(super) fn shot_loaded(this: &Handle, size: Option<[f32; 2]>, error: f64) {
    with(|s| {
        let Some(v) = s.as_mut() else { return };
        let Some(&index) = v.targets.get(&(this.instance as usize)) else { return };
        if let Some(sz) = size.filter(|sz| error == 0.0 && sz[0] > 0.0 && sz[1] > 0.0) {
            v.sizes.insert(index, sz);
            v.revision += 1;
        }
    });
}

// ---------------------------------------------------------------- the menu's side
/// The switcher asks for the menu (once).
pub(super) fn poll() -> bool {
    with(|s| s.as_mut().is_some_and(|v| std::mem::take(&mut v.open_pending)))
}
/// A switcher is on, the player still by the frame.
pub(super) fn current() -> bool {
    let Some(frame) = with(|s| s.as_ref().map(|v| v.frame.clone())) else { return false };
    let pl = player();
    let (Ok(a), Ok(b)) = (super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[]), super::belt::m::<[f32; 4]>(&frame, "GetWorldPosition", &[])) else {
        return true;
    };
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>() <= WALK_AWAY_M * WALK_AWAY_M
}
/// The section's frame: the listing asked for once, the thumbnails asked for when it came, the panel drawn again as
/// photos and sizes arrive, a picked photo's fill put on the frame once its size is known.
pub(super) fn tick(m: &mut Menu) {
    let Ok(handler) = super::requests_handler() else { return };
    if with(|s| s.as_mut().is_some_and(|v| !std::mem::replace(&mut v.requested, true))) {
        let listener = ink::new("GalleryMenuGameController");
        with(|s| {
            if let Some(v) = s.as_mut() {
                v.listener = listener.clone();
            }
        });
        let cb = cname("OnScreenshotsForLoadReady");
        rt::call(&handler, "RegisterToCallback", &[A::Name(cb), A::H(&listener), A::Name(cb)]);
        rt::call(&handler, "RequestGameScreenshotsForLoad", &[]);
    }
    let wanted: Vec<i32> = with(|s| {
        s.as_ref().map_or(Vec::new(), |v| v.shots.as_ref().map_or(Vec::new(), |list| list.iter().map(|x| x.index).filter(|i| !v.images.contains_key(i)).collect()))
    });
    for index in wanted {
        let img = ink::new("inkImageWidget");
        let target = ink::new("GalleryScreenshotItem");
        if img.is_null() || target.is_null() {
            continue;
        }
        with(|s| {
            if let Some(v) = s.as_mut() {
                v.images.insert(index, img.clone());
                v.targets.insert(target.instance as usize, index);
                v.target_handles.push(target.clone());
            }
        });
        rt::call(&handler, "RequestGameScreenshot", &[A::N(f64::from(index)), A::H(&img), A::H(&target), A::Name(cname("OnScreenshotLoaded"))]);
    }
    // a photo put on the frame before its size was known: again, filled
    let refill = with(|s| {
        let v = s.as_mut()?;
        let i = v.pending_fill?;
        let shot = v.shots.as_ref()?.get(i)?.clone();
        let size = *v.sizes.get(&shot.index)?;
        v.pending_fill = None;
        Some((v.frame.clone(), shot, size))
    });
    if let Some((frame, shot, size)) = refill {
        let photo = Photo { hash: shot.hash, index: shot.index, uv: filled_uv(frame_size(&frame), size) };
        put(&frame, photo);
        with(|s| {
            if let Some(v) = s.as_mut() {
                v.shown = Some(photo);
            }
        });
    }
    let redraw = with(|s| s.as_mut().is_some_and(|v| std::mem::replace(&mut v.drawn, v.revision) != v.revision));
    if redraw && m.menu.as_ref().is_some_and(|s| s.built) {
        super::menu_main::build_panels(m, false, false);
    }
}
/// A photo picked: on the frame at once.
fn pick(i: usize) {
    let Some((frame, shot, size)) = with(|s| {
        let v = s.as_ref()?;
        let shot = v.shots.as_ref()?.get(i)?.clone();
        Some((v.frame.clone(), shot.clone(), v.sizes.get(&shot.index).copied()))
    }) else {
        return;
    };
    let uv = size.map_or([0.0, 0.0, 1.0, 1.0], |sz| filled_uv(frame_size(&frame), sz));
    let photo = Photo { hash: shot.hash, index: shot.index, uv };
    put(&frame, photo);
    with(|s| {
        if let Some(v) = s.as_mut() {
            v.shown = Some(photo);
            v.pending_fill = size.is_none().then_some(i);
            v.revision += 1;
        }
    });
}
/// The frame emptied (the popup's REMOVE).
fn clear() {
    let Some(frame) = with(|s| s.as_ref().map(|v| v.frame.clone())) else { return };
    let photo = Photo { hash: 0, index: -1, uv: [0.0, 0.0, 1.0, 1.0] };
    put(&frame, photo);
    with(|s| {
        if let Some(v) = s.as_mut() {
            (v.shown, v.pending_fill) = (Some(photo), None);
            v.revision += 1;
        }
    });
}
/// The switcher ends (the menu closed): the frame's photo back unless accepted, the requests and the listener gone.
pub(super) fn finish() {
    let Some(v) = with(|s| s.take()) else { return };
    if !v.accepted {
        if let (Some(orig), Some(shown)) = (v.original, v.shown) {
            if orig != shown {
                put(&v.frame, orig);
            }
        }
    }
    if let Ok(handler) = super::requests_handler() {
        rt::call(&handler, "CancelGameScreenshotRequests", &[]);
        if !v.listener.is_null() {
            let cb = cname("OnScreenshotsForLoadReady");
            rt::call(&handler, "UnregisterFromCallback", &[A::Name(cb), A::H(&v.listener), A::Name(cb)]);
        }
    }
    cvr_host::log!("[VRMenu] frame: the switcher closed, {} (from Rust)\n", if v.accepted { "the photo kept" } else { "the photo put back" });
}
/// The game is quitting or the menu is torn down: nothing put on the frame any more.
pub(super) fn release() {
    let old = with(|s| s.take());
    drop(old);
}
pub(super) fn detach() {
    release();
}

// ---------------------------------------------------------------- the panel
/// `x` is the panel's left edge on the menu canvas: the menu opens centred on the frame, the panel stands beside it.
pub(super) fn draw(m: &mut Menu, p: &Handle, x: f64) {
    let y = P1Y;
    glass(m, p, 820.0, 1140.0, Some((x, y)));
    k::text(p, 24.0, 8.0, 760.0, 70.0, &loc::tr("УМНЫЕ РАМКИ", "SMART FRAMES"), 40.0, k::CYAN, "left", false);
    k::text(p, 24.0, 80.0, 760.0, 44.0, &loc::tr("Снимок для рамки", "A photo for the frame"), 26.0, k::TEXT, "left", false);
    let (shots, shown, sizes, images) = with(|s| {
        s.as_ref().map_or((None, None, HashMap::new(), HashMap::new()), |v| (v.shots.clone(), v.shown, v.sizes.clone(), v.images.clone()))
    });
    match shots {
        None => {
            k::text(p, 24.0, 160.0, 772.0, 50.0, &loc::tr("Загрузка галереи...", "Loading the gallery..."), 30.0, k::TEXT, "left", false);
        }
        Some(list) if list.is_empty() => {
            k::text(
                p,
                24.0,
                160.0,
                772.0,
                100.0,
                &loc::tr("В галерее нет снимков.\nСделайте их в фоторежиме.", "The gallery has no photos.\nTake some in photo mode."),
                30.0,
                k::TEXT,
                "left",
                false,
            );
        }
        Some(list) => {
            let shown_index = shown.filter(|ph| ph.hash != 0).map(|ph| ph.index);
            let list = Rc::new(list);
            let sizes = Rc::new(sizes);
            let images = Rc::new(images);
            let mut rows = Vec::new();
            for first in (0..list.len()).step_by(2) {
                let (list, sizes, images) = (list.clone(), sizes.clone(), images.clone());
                rows.push(Row {
                    h: TILE_H + TILE_GAP,
                    build: Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| {
                        for col in 0..2usize {
                            let i = first + col;
                            let Some(shot) = list.get(i) else { break };
                            let tx = 12.0 + col as f64 * (TILE_W + TILE_GAP);
                            tile(m, c, &it, tx, shot, i, shown_index == Some(shot.index), sizes.get(&shot.index).copied(), images.get(&shot.index).cloned());
                        }
                    }),
                });
            }
            let keep = m.keep_scroll;
            list_view(m, p, x, y, rows, keep);
        }
    }
    let empty = shown.is_none_or(|ph| ph.hash == 0);
    let b = action(
        m,
        p,
        "p1",
        &at(x, y),
        25.0,
        950.0,
        770.0,
        64.0,
        &loc::tr("УБРАТЬ СНИМОК", "REMOVE THE PHOTO"),
        !empty,
        Rc::new(|m: &mut Menu, _| {
            clear();
            super::menu_main::build_panels(m, false, false);
        }),
        Some(k::CYAN),
        None,
    );
    *b.key.borrow_mut() = Some("frameRemove".into());
    for (bx, label, accept, key) in [(25.0, loc::tr("ОТМЕНА", "CANCEL"), false, "frameCancel"), (425.0, loc::tr("ПРИНЯТЬ", "ACCEPT"), true, "frameAccept")] {
        let b = action(
            m,
            p,
            "p1",
            &at(x, y),
            bx,
            1030.0,
            370.0,
            76.0,
            &label,
            true,
            Rc::new(move |m: &mut Menu, _| {
                if accept {
                    with(|s| {
                        if let Some(v) = s.as_mut() {
                            v.accepted = true;
                        }
                    });
                }
                super::menu_main::close(m);
            }),
            Some(k::CYAN),
            None,
        );
        *b.key.borrow_mut() = Some(key.into());
    }
}
fn list_view(m: &mut Menu, p: &Handle, x: f64, y: f64, rows: Vec<Row>, keep: Option<f64>) {
    list(m, p, "p1", "frame", x, y, 140.0, 792.0, rows, 790.0, keep);
}
/// One photo's tile: its thumbnail filled to the tile, a frame round the one on the frame now, the whole tile a button.
#[allow(clippy::too_many_arguments)]
fn tile(m: &mut Menu, c: &Handle, it: &RowCtx, tx: f64, shot: &Shot, i: usize, on_frame: bool, size: Option<[f32; 2]>, img: Option<Handle>) {
    let ty = 4.0;
    k::round_fill(c, tx, ty, TILE_W, TILE_H, k::BLACK, 0.85, Some(4.0));
    if let Some(img) = img {
        if let Some(v) = crate::script_call::enum_value("inkEAnchor", "TopLeft") {
            ink::call(&img, "SetAnchor", &[Value::U64(v as u64)]);
        }
        ink::v2(&img, "SetAnchorPoint", 0.0, 0.0);
        ink::v2(&img, "SetScale", 1.0, 1.0);
        ink::reparent(&img, c);
        ink::move_to(&img, tx, ty);
        ink::size(&img, TILE_W, TILE_H);
        if let Some(r) = size.and_then(|sz| rect_value(filled_uv([TILE_W as f32, TILE_H as f32], sz))) {
            ink::call(&img, "SetDynamicTextureUV", &[Value::Ptr(ptr(&r))]);
        }
        ink::opacity(&img, 1.0);
        ink::visible(&img, true);
    }
    let edge = k::round_edge(c, tx, ty, TILE_W, TILE_H, if on_frame { k::YELLOW } else { k::CYAN }, if on_frame { 1.0 } else { 0.35 }, Some(4.0));
    let b = button(
        m,
        "p1",
        &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
        tx,
        ty,
        TILE_W,
        TILE_H,
        Some(Rc::new(move |m: &mut Menu, _| {
            pick(i);
            super::menu_main::build_panels(m, false, false);
        })),
        Some(Rc::new(move |h, _| k::tint(&edge, if h || on_frame { k::YELLOW } else { k::CYAN }, Some(if h || on_frame { 1.0 } else { 0.35 })))),
    );
    *b.key.borrow_mut() = Some(format!("frameShot:{}", shot.index));
}
