//! The apartments' wardrobe on the VR menu: the closet's own menu (MenuScenario_Wardrobe ->
//! WardrobeUIGameController, a flat game screen) is taken over and the menu opens standalone before the player. With EquipmentEx it shares
//! the equipment editor. Otherwise it is laid out as the game's closet: the outfit sets on the left (WardrobeSystem: up to six ClothingSets of six areas' looks;
//! one picked is worn, NO OUTFIT takes it off, an empty slot saves the look worn now, a set is deleted with a second
//! press), the picked set's clothes on the right -- its six areas' items with their pictures -- and under them every
//! piece the wardrobe has stored for the area picked: one chosen is saved into the set and worn at once (the body is
//! the preview). Chosen with no outfit on, it starts a new set from the clothes worn.
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_core::*;
use super::menu_data::Icon;
use super::menu_gameplay as gp;
use super::menu_invdata::{image_name, Item};
use super::menu_inventory::{tile, wrow, Extra, WRowOpts};
use super::menu_ink as k;
use super::menu_locale as loc;
use super::menu_rt::*;
use red4ext_abi::handle::Handle;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use core::ffi::c_void;
use red4ext_abi::cname::CName;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// The sets the game's wardrobe offers (WardrobeUIGameController.m_maxSetsAmount).
const SETS: i32 = 6;
/// The areas a set dresses, in the game editor's order.
const AREAS: [(&str, &str, &str); 6] = [
    ("Head", "ГОЛОВА", "HEAD"),
    ("Face", "ЛИЦО", "FACE"),
    ("OuterChest", "ВЕРХНЯЯ ОДЕЖДА", "OUTER TORSO"),
    ("InnerChest", "НИЖНЯЯ ОДЕЖДА", "INNER TORSO"),
    ("Legs", "НОГИ", "LEGS"),
    ("Feet", "ОБУВЬ", "FEET"),
];
/// The area whose clothes are offered first (the outer torso: the piece most seen).
const FIRST_AREA: usize = 2;
/// The wardrobe closes farther than this from where it opened.
const WALK_AWAY_M: f32 = 4.0;
/// The wardrobe's place on the menu canvas: the sets' panel, the clothes' panel beside it.
pub(super) const WD_X: f64 = 710.0;
pub(super) const WD_W: f64 = 1780.0;
const LEFT_W: f64 = 600.0;
const RIGHT_X: f64 = 620.0;
const RIGHT_W: f64 = 1160.0;
const PANEL_H: f64 = 1140.0;
/// The areas' tiles across the clothes' panel.
const SLOT_W: f64 = 174.0;
const SLOT_STEP: f64 = 187.0;
const SLOT_Y: f64 = 124.0;
const SLOT_H: f64 = 200.0;
/// The stored clothes' grid under them.
const GRID_TOP: f64 = 392.0;
const GRID_H: f64 = 720.0;
const GRID_COLS: usize = 5;
const GRID_TILE_H: f64 = 200.0;

/// The closet asked for its menu (set on the script thread by the hook, taken by the menu).
static PENDING: AtomicBool = AtomicBool::new(false);
/// True when `native_request` (`index == 0`, scenario switch) intercepted `MenuScenario_Wardrobe` before it reached
/// `inkMenuInstance::SwitchToScenario`. Apartment closet scenes (`questSwitchToScenario_NodeType`) wait on a scenario
/// listener for `MenuScenario_Idle` before looping back to re-enable `[Use wardrobe]`; `SCENARIO_INSTANCE` records the
/// live `inkMenuInstance` on the GameThread so `finish()` can re-enter `MenuScenario_Idle` on close.
static SCENARIO_WAIT: AtomicBool = AtomicBool::new(false);
static SCENARIO_INSTANCE: AtomicUsize = AtomicUsize::new(0);
/// The game's menus' window is hidden by the wardrobe (ahead of the closet's press, through its takeover).
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// The wardrobe's menu scenario entered without its menu, to be sent back to idle by the menu's next tick.
struct Held(Handle);
// SAFETY: a strong handle to a script object, only called through the script runtime.
unsafe impl Send for Held {}
static SCENARIO: Mutex<Option<Held>> = Mutex::new(None);

struct Session {
    /// The set shown on the right (None: no outfit on, the clothes worn shown).
    selected: Option<i32>,
    /// The area whose stored clothes the grid offers (AREAS' index).
    area: usize,
    delete_armed: Option<i32>,
    opened_at: Option<[f32; 4]>,
    /// When the panel is drawn again after a request (the equipment system applies it on its next update).
    refresh_at: Option<f64>,
    /// The two lists' scroll (sets, clothes) kept across redraws; the clothes' reset when another area is picked.
    scroll: [Option<f64>; 2],
    reset_clothes: bool,
}
/// The open wardrobe (never locked twice on one thread: no call below nests it).
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
fn with<R>(f: impl FnOnce(&mut Option<Session>) -> R) -> R {
    f(&mut SESSION.lock().unwrap_or_else(|p| p.into_inner()))
}
fn session<R>(f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    with(|s| s.as_mut().map(f))
}
thread_local! {
    /// The clothes' names and pictures by record, made once per open wardrobe (the grid redraws on every choice).
    static LOOKS: RefCell<HashMap<u64, (String, Option<Icon>)>> = RefCell::new(HashMap::new());
}

// ---------------------------------------------------------------- the game's wardrobe
fn wardrobe_system() -> Handle {
    super::game_system("GetWardrobeSystem")
}
fn equipment_system() -> Handle {
    let c = super::game_system("GetScriptableSystemsContainer");
    rt::obj(&c, "Get", &[A::Name(cname("EquipmentSystem"))])
}
/// One set as the game keeps it: its slot (0..5) and its areas' looks.
struct Set {
    slot: i32,
    looks: Vec<(f64, Id16)>,
}
fn sets() -> Vec<Set> {
    let Some(o) = rt::call(&wardrobe_system(), "GetClothingSets", &[]) else { return Vec::new() };
    let list = Val::of(&o);
    (0..list.len())
        .filter_map(|i| {
            let h = list.at(i)?.handle();
            if h.is_null() {
                return None;
            }
            let slot = rt::field(&h, "setID").and_then(|v| v.num())? as i32;
            let looks = rt::field(&h, "clothingList").map_or(Vec::new(), |l| {
                (0..l.len())
                    .filter_map(|j| {
                        let e = l.at(j)?;
                        Some((e.f("areaType")?.num()?, Id16::of(&e.f("visualItem")?)))
                    })
                    .collect()
            });
            (0..SETS).contains(&slot).then_some(Set { slot, looks })
        })
        .collect()
}
/// The set worn now (its slot), None without one.
fn active() -> Option<i32> {
    let v = rt::static_call("EquipmentSystem", "GetActiveWardrobeSetID", &[A::H(&player())]).and_then(|o| Val::of(&o).num())?;
    let v = v as i32;
    (0..SETS).contains(&v).then_some(v)
}
fn valid(id: &Id16) -> bool {
    id.tdbid() & 0xFF_FFFF_FFFF != 0
}
fn item_name(item: &Id16) -> String {
    if !valid(item) {
        return String::new();
    }
    let rec = so("TweakDBInterface", "GetItemRecord", &[A::Name(item.tdbid())]);
    let dn = super::menu_rt::id(&rec, "DisplayName", &[]);
    rt::global_call("GetLocalizedItemNameByCName", &[A::Name(dn)]).map(|o| Val::of(&o).text()).unwrap_or_default()
}
/// An item's picture: its record's icon, else the one the game's resolver names for it (as the inventory does).
fn item_icon(item: &Id16) -> Option<Icon> {
    let rec = so("TweakDBInterface", "GetItemRecord", &[A::Name(item.tdbid())]);
    let path = rt::call(&rec, "IconPath", &[]).map(|o| Val::of(&o).text()).unwrap_or_default();
    image_name(&path).or_else(|| {
        let resolver = so("IconsNameResolver", "GetIconsNameResolver", &[]);
        let male = super::menu_rt::id(&player(), "GetResolvedGenderName", &[]) != cname("Female");
        let name = rt::call(&resolver, "TranslateItemToIconName", &[A::Name(item.tdbid()), A::B(male)]).map(|o| Val::of(&o).text()).unwrap_or_default();
        image_name(&name)
    })
}
/// A piece of clothing as the menu's item tiles draw it (its name and picture, made once).
fn look_item(item: &Id16, area_value: f64) -> Item {
    let tdbid = item.tdbid();
    let known = LOOKS.with(|c| c.borrow().get(&tdbid).cloned());
    let (name, image) = known.unwrap_or_else(|| {
        let made = (item_name(item), item_icon(item));
        LOOKS.with(|c| c.borrow_mut().insert(tdbid, made.clone()));
        made
    });
    Item { id: *item, key: format!("{tdbid:x}"), name, image, area: area_value, ..Default::default() }
}
fn text(key: &str) -> String {
    super::menu_invdata::wd_text(key)
}
fn request(class: &str, slot: Option<i32>) -> bool {
    let r = ink::new(class);
    if r.is_null() {
        return false;
    }
    if let Some(s) = slot {
        hset(&r, "setID", f64::from(s));
    }
    super::menu_main::set_handle_prop(&r, "owner", &player());
    rt::call(&equipment_system(), "QueueRequest", &[A::H(&r)]).is_some()
}
fn wear(slot: i32) -> bool {
    request("EquipWardrobeSetRequest", Some(slot))
}
fn take_off() -> bool {
    request("UnequipWardrobeSetRequest", None)
}
fn delete(slot: i32) -> bool {
    if active() == Some(slot) {
        take_off();
    }
    request("DeleteWardrobeSetRequest", Some(slot))
}
/// The wardrobe's stored copy of an item (what a set keeps), the item itself stored first when it is not yet.
fn stored(item: &Id16) -> Id16 {
    let ws = wardrobe_system();
    let s = id16(&ws, "GetStoredItemID", &[A::Name(item.tdbid())]);
    if valid(&s) {
        return s;
    }
    rt::call(&ws, "StoreUniqueItemID", &[item.a()]);
    let s = id16(&ws, "GetStoredItemID", &[A::Name(item.tdbid())]);
    if valid(&s) {
        s
    } else {
        *item
    }
}
/// The clothes the wardrobe has stored for an area, by name.
fn stored_for(area_value: f64) -> Vec<Id16> {
    let Some(o) = rt::call(&wardrobe_system(), "GetFilteredStoredItemIDs", &[A::N(area_value)]) else { return Vec::new() };
    let l = Val::of(&o);
    let mut out: Vec<(String, Id16)> = (0..l.len())
        .filter_map(|i| l.at(i))
        .map(|v| Id16::of(&v))
        .filter(valid)
        .map(|item| (look_item(&item, area_value).name, item))
        .filter(|(name, _)| !name.is_empty())
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().map(|(_, item)| item).collect()
}
/// What the player wears now in an area.
fn worn(area_value: f64) -> Option<Id16> {
    let data = so("EquipmentSystem", "GetData", &[A::H(&player())]);
    let item = id16(&data, "GetActiveItem", &[A::N(area_value)]);
    valid(&item).then_some(item)
}
/// A set written (its slot, its areas' looks: None for bare) and handed to the wardrobe, then worn.
fn save(slot: i32, looks: &[(f64, Option<Id16>)]) -> bool {
    // a new set as the game's editor makes one (PushBackClothingSet puts it in its slot's place)
    let cs = ink::new("ClothingSet");
    if cs.is_null() {
        return false;
    }
    hset(&cs, "setID", f64::from(slot));
    let Some(list) = rt::field(&cs, "clothingList") else { return false };
    // SAFETY: the set's own array of SSlotVisualInfo, resized by its type.
    if !unsafe { list.ty.array_resize(list.ptr, looks.len() as u32) } {
        return false;
    }
    for (i, (area_value, item)) in looks.iter().enumerate() {
        let Some(e) = list.at(i) else { return false };
        set(&e, "areaType", *area_value);
        set(&e, "isHidden", 0.0);
        if let Some(f) = e.f("visualItem") {
            let item = item.unwrap_or_default();
            let n = (f.ty.size() as usize).min(16);
            // SAFETY: the element's ItemID, its own bytes.
            unsafe { core::ptr::copy_nonoverlapping(item.0.as_ptr().cast::<u8>(), f.ptr.cast::<u8>(), n) };
        }
    }
    rt::call(&wardrobe_system(), "PushBackClothingSet", &[A::H(&cs)]);
    cvr_host::log!("[VRMenu] wardrobe: set {} saved ({} areas) (from Rust)\n", slot + 1, looks.len());
    wear(slot)
}
/// The look worn now, as a set's areas.
fn worn_looks() -> Vec<(f64, Option<Id16>)> {
    AREAS.iter().map(|(a, _, _)| area(a)).map(|v| (v, worn(v).map(|item| stored(&item)))).collect()
}
/// A set's areas, every area present (a missing one bare).
fn looks_of(all: &[Set], slot: i32) -> Vec<(f64, Option<Id16>)> {
    let set = all.iter().find(|s| s.slot == slot);
    AREAS
        .iter()
        .map(|(a, _, _)| area(a))
        .map(|v| (v, set.and_then(|s| s.looks.iter().find(|(av, item)| *av == v && valid(item)).map(|(_, item)| *item))))
        .collect()
}
fn area(name: &str) -> f64 {
    ev("gamedataEquipmentArea", name)
}

// ---------------------------------------------------------------- the hook and the menu's side
/// The closet's request (a switch to MenuScenario_Wardrobe or its OnOpenWardrobeMenu menu event, at the in-game menu's
/// native handlers: native_request), taken over before the game does anything with it: no UI state switch, no
/// scenario, no menus of the game's shown (true: the request is not passed on).
fn begin_request(what: &str, scenario_switch: bool) -> bool {
    if !super::menu_vendor::interface_enabled() {
        return false;
    }
    if scenario_switch {
        SCENARIO_WAIT.store(true, Ordering::Release);
    }
    PENDING.store(true, Ordering::SeqCst);
    cvr_host::log!("[VRMenu] wardrobe: the closet's request ({what}) on the VR menu (from Rust)\n");
    true
}

// ---------------------------------------------------------------- the closet's request, natively
// The in-game menu's native handlers, each `(this, request)` with the request's name at +0x40 and its user data at
// +0x48 (2.5). Both switch the UI to inkInGameMenuState first -- the game's menus are shown -- and only then hand the
// request on to the menu scenarios, whose first script call (Idle's leave) came a frame later: the game's menu flashed
// before the VR one. Taken over here, as a vendor's request is at UISystem.RequestVendorMenu, the game shows nothing.
//  - RVA 0xC7DEF0: a switch to a scenario by name (MenuScenario_Wardrobe among the names it takes) -- the apartments'
//    closet comes this way from native code (x64dbg: the stack under MenuScenario_Wardrobe.OnEnterScenario), no script
//    function on its way.
//  - RVA 0xC7CD30: a menu event (the names it knows are sorted by RVA 0x20A7360), OnOpenWardrobeMenu among them -- a
//    closet device's OnOpenWardrobeUI spawns it.
struct NativeRequest {
    what: &'static str,
    rva: usize,
    /// The function's first bytes on 2.5: another build's function there is left alone.
    prologue: &'static [u8],
    /// The request's name taken over.
    name: &'static str,
    detour: unsafe extern "C" fn(usize, usize) -> u64,
    original: &'static AtomicUsize,
}
static ORIGINAL_SCENARIO_REQUEST: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_MENU_EVENT: AtomicUsize = AtomicUsize::new(0);
const NATIVE_REQUESTS: [NativeRequest; 2] = [
    NativeRequest {
        what: "scenario switch",
        rva: 0xC7DEF0,
        // 2.51: mov [rsp+18h],rbx / mov [rsp+20h],rsi / push rbp,rdi,r12,r14,r15 / lea rbp,[rsp-37h] / sub rsp,0B0h
        prologue: &[
            0x48, 0x89, 0x5C, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20, 0x55, 0x57, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0x6C, 0x24, 0xC9,
            0x48,
        ],
        name: "MenuScenario_Wardrobe",
        detour: scenario_request_detour,
        original: &ORIGINAL_SCENARIO_REQUEST,
    },
    NativeRequest {
        what: "menu event",
        rva: 0xC7CD30,
        // 2.51: push rbp,r14,r15 / lea rbp,[rsp-210h] / sub rsp,310h / test byte ptr [rcx+15Ch],4
        prologue: &[
            0x40, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8D, 0xAC, 0x24, 0xF0, 0xFD, 0xFF, 0xFF, 0x48, 0x81, 0xEC, 0x10, 0x03, 0x00, 0x00, 0xF6, 0x81,
            0x5C,
        ],
        name: "OnOpenWardrobeMenu",
        detour: menu_event_detour,
        original: &ORIGINAL_MENU_EVENT,
    },
];
type RequestFn = unsafe extern "C" fn(usize, usize) -> u64;

#[allow(non_snake_case)]
extern "system" {
    fn MH_CreateHook(target: *mut c_void, detour: *mut c_void, original: *mut *mut c_void) -> i32;
    fn MH_EnableHook(target: *mut c_void) -> i32;
}

/// A native request: the wardrobe's taken over (not passed on), any other handed to the engine's function.
///
/// # Safety
/// The engine's own call of the hooked function, `index` its entry in NATIVE_REQUESTS.
unsafe fn native_request(index: usize, this: usize, request: usize) -> u64 {
    let n = &NATIVE_REQUESTS[index];
    let name = if request == 0 { 0 } else { cvr_engine::code::read::<u64>(request + 0x40).unwrap_or(0) };
    if name == CName::hashed(n.name).0 && begin_request(n.what, index == 0) {
        return 0;
    }
    let ft_name = if index == 0 { "MenuScenario_FastTravel" } else { "OnOpenFastTravel" };
    if name == CName::hashed(ft_name).0 && super::menu_map::begin_fast_travel_request(n.what) {
        return 0;
    }
    let original = n.original.load(Ordering::Acquire);
    // SAFETY: MinHook's trampoline to the engine's function, with the engine's own arguments.
    unsafe { core::mem::transmute::<usize, RequestFn>(original)(this, request) }
}
unsafe extern "C" fn scenario_request_detour(this: usize, request: usize) -> u64 {
    // SAFETY: the engine's call of RVA 0xC7DEF0.
    unsafe { native_request(0, this, request) }
}
unsafe extern "C" fn menu_event_detour(this: usize, request: usize) -> u64 {
    // SAFETY: the engine's call of RVA 0xC7CD30.
    unsafe { native_request(1, this, request) }
}

/// The native requests' detours, once (with the game hooks): one whose function is not where 2.5 has it is not
/// installed (the closet's scenario is still taken over at its OnEnterScenario, its menus hidden from Idle's leave).
pub(super) fn install_request_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let base = cvr_engine::code::image_base();
        let supported = cvr_engine::game_build::supported();
        for n in &NATIVE_REQUESTS {
            let target = base + n.rva;
            let mut got = vec![0u8; n.prologue.len()];
            if !supported || !cvr_engine::code::read_bytes(target, &mut got) || got != n.prologue {
                cvr_host::log!("[VRMenu] wardrobe: the in-game menu's {} is not where 2.51 has it; not taken over\n", n.what);
                continue;
            }
            let mut original: *mut c_void = core::ptr::null_mut();
            // SAFETY: MinHook on the engine function verified above; the trampoline published before the hook is
            // enabled.
            let ok = unsafe {
                MH_CreateHook(target as *mut c_void, n.detour as *mut c_void, &mut original) == 0 && {
                    n.original.store(original as usize, Ordering::Release);
                    MH_EnableHook(target as *mut c_void) == 0
                }
            };
            cvr_host::log!("[VRMenu] wardrobe: the in-game menu's {} hooked {} @{target:X} (from Rust)\n", n.what, if ok { "ok" } else { "FAILED" });
        }
    });
}
/// MenuScenario_Wardrobe.OnEnterScenario, should the wardrobe's scenario be entered another way (a closet device's own
/// OnOpenWardrobeUI): the menu taken over (true: the game's is not opened); Idle's leave before it hid the game's
/// menus' window (menu_vendor's hook), the scenario is sent back to idle by the VR menu's next tick.
pub(super) fn begin(scenario: Handle) -> bool {
    if !super::menu_vendor::interface_enabled() {
        return false;
    }
    *SCENARIO.lock().unwrap_or_else(|p| p.into_inner()) = Some(Held(scenario));
    hide_ahead();
    PENDING.store(true, Ordering::SeqCst);
    cvr_host::log!("[VRMenu] wardrobe: the closet's menu on the VR menu (from Rust)\n");
    true
}
/// The game's menus' window hidden by the wardrobe (once until shown again).
pub(super) fn hide_ahead() {
    if !HIDDEN.swap(true, Ordering::SeqCst) {
        super::menu_vendor::hide_game_menus();
    }
}
/// Every tick: the game's menus' window, hidden for a takeover through the closet's scenario, shown again once the
/// wardrobe is closed (the scenario went back to idle long before).
pub(super) fn watch() {
    if !HIDDEN.load(Ordering::SeqCst) {
        return;
    }
    let busy = PENDING.load(Ordering::SeqCst) || SCENARIO.lock().unwrap_or_else(|p| p.into_inner()).is_some() || with(|s| s.is_some());
    if !busy && HIDDEN.swap(false, Ordering::SeqCst) {
        super::menu_vendor::show_game_menus();
    }
}/// The closet asks for the menu (once): its scenario closed first as the game's wardrobe screen closes it (the menu event
/// OnWardrobeClose, through the in-game menu's controller), the session started on the next tick.
pub(super) fn poll(m: &Menu) -> bool {
    if let Some(Held(scenario)) = SCENARIO.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let ctrl = m.shared.menu_controller.clone();
        let sent = super::menu_data::menu_event(&ctrl, "OnWardrobeClose");
        let called = !sent && rt::call(&scenario, "GotoIdleState", &[]).is_some();
        cvr_host::log!("[VRMenu] wardrobe: the game's menu scenario closed (event {sent}, idle asked {called}) (from Rust)\n");
        return false;
    }
    if !PENDING.swap(false, Ordering::SeqCst) {
        return false;
    }
    if SCENARIO_WAIT.swap(false, Ordering::AcqRel) {
        // SAFETY: GameThread tick while inkMenuLayer is alive.
        let instance = unsafe { cvr_rig::vrik::vendor_route::current_menu_instance() };
        SCENARIO_INSTANCE.store(instance, Ordering::Release);
    }
    let at = super::belt::m::<[f32; 4]>(&player(), "GetWorldPosition", &[]).ok();
    // the set worn now shown first, as the game's closet selects it
    let selected = active();
    with(|s| {
        *s = Some(Session {
            selected,
            area: FIRST_AREA,
            delete_armed: None,
            opened_at: at,
            refresh_at: None,
            scroll: [None; 2],
            reset_clothes: false,
        })
    });
    true
}
/// The session is on, the player still by the closet.
pub(super) fn current() -> bool {
    let pl = player();
    if pl.is_null() {
        return false;
    }
    let Some(at) = with(|s| s.as_ref().map(|s| s.opened_at)) else { return false };
    let (Some(a), Ok(p)) = (at, super::belt::m::<[f32; 4]>(&pl, "GetWorldPosition", &[])) else { return true };
    (0..3).map(|i| (a[i] - p[i]).powi(2)).sum::<f32>() <= WALK_AWAY_M * WALK_AWAY_M
}
/// The menu's frame while the wardrobe is shown: the clothes' pictures fitted as they load, the panel drawn again once
/// a request has been applied.
pub(super) fn tick(m: &mut Menu) {
    if player().is_null() {
        return;
    }
    gp::fit_images(m);
    if m.gp.inv.s.wardrobe {
        return super::menu_inventory::update(m);
    }
    let due = session(|s| s.refresh_at.is_some_and(|t| m.time >= t) && s.refresh_at.take().is_some()).unwrap_or(false);
    if due {
        redraw(m);
    }
}
/// A request sent (`ok`): the panel drawn now and again when the game has applied it; refused, a toast says so.
fn after(m: &mut Menu, ok: bool) {
    if ok {
        let at = m.time + 0.35;
        session(|s| s.refresh_at = Some(at));
    } else {
        toast(m, &loc::tr("Сейчас недоступно", "Not available right now"));
    }
    redraw(m);
}
/// Complete an intercepted `questSwitchToScenario` (`MenuScenario_Wardrobe` -> `MenuScenario_Idle`) so the apartment
/// scene's closet loop advances and re-enables `[Use wardrobe]`.
fn complete_scenario() -> Option<bool> {
    let recorded = SCENARIO_INSTANCE.swap(0, Ordering::AcqRel);
    let pending_wait = SCENARIO_WAIT.swap(false, Ordering::AcqRel);
    let instance = if recorded != 0 {
        recorded
    } else if pending_wait {
        // SAFETY: GameThread close/release before `poll()` ran.
        unsafe { cvr_rig::vrik::vendor_route::current_menu_instance() }
    } else {
        return None;
    };
    // SAFETY: GameThread while inkMenuLayer is alive; `finish_idle_scenario` verifies the recorded instance is still
    // the active `inkMenuLayer` instance and currently in `MenuScenario_Idle`.
    Some(unsafe { cvr_rig::vrik::vendor_route::finish_idle_scenario(instance) })
}
/// The menu closed: the session ends.
pub(super) fn finish() {
    PENDING.store(false, Ordering::SeqCst);
    let had_session = with(|s| s.take()).is_some();
    if had_session {
        LOOKS.with(|c| c.borrow_mut().clear());
    }
    let completed = complete_scenario();
    if had_session || completed.is_some() {
        match completed {
            Some(ok) => cvr_host::log!("[VRMenu] wardrobe: closed (sceneCompleted={ok}) (from Rust)\n"),
            None => cvr_host::log!("[VRMenu] wardrobe: closed (from Rust)\n"),
        }
    }
}
/// Release wardrobe session and scenario handles without script calls on world teardown.
pub(super) fn detach() {
    PENDING.store(false, Ordering::Relaxed);
    HIDDEN.store(false, Ordering::Relaxed);
    SCENARIO_WAIT.store(false, Ordering::Relaxed);
    SCENARIO_INSTANCE.store(0, Ordering::Relaxed);
    let old_s = with(|s| s.take());
    let old_sc = SCENARIO.lock().unwrap_or_else(|p| p.into_inner()).take();
    drop((old_s, old_sc));
}

// ---------------------------------------------------------------- the panels
/// `host` is the wardrobe's canvas at (WD_X, P1Y) on the menu canvas.
pub(super) fn draw(m: &mut Menu, host: &Handle) {
    if super::menu_invdata::wd_available() {
        return super::menu_inventory::apartment(m, host, WD_X);
    }
    let (selected, area_index, armed, keep) =
        with(|s| s.as_ref().map_or((None, FIRST_AREA, None, [None; 2]), |s| (s.selected, s.area.min(AREAS.len() - 1), s.delete_armed, s.scroll)));
    let all = sets();
    let worn_now = active();
    // the item tiles' pictures, fitted by tick (the panels were rebuilt: the old ones are gone)
    m.gp.images.clear();

    // the sets
    let left = ink::canvas(host, 0.0, 0.0, LEFT_W, CH - P1Y);
    glass(m, &left, LEFT_W, PANEL_H, Some((WD_X, P1Y)));
    k::text(&left, 24.0, 8.0, LEFT_W - 48.0, 70.0, &k::upper(&text("Gameplay-Devices-DisplayNames-Wardrobe")), 40.0, k::CYAN, "left", false);
    let rows = set_rows(&all, worn_now, selected, armed);
    list(m, &left, "p1", "wardrobeSets", WD_X, P1Y, 100.0, LEFT_W - 2.0 * PAD, rows, 900.0, keep[0]);
    let b = action(
        m,
        &left,
        "p1",
        &at(WD_X, P1Y),
        25.0,
        1030.0,
        LEFT_W - 50.0,
        76.0,
        &loc::tr("ЗАКРЫТЬ", "CLOSE"),
        true,
        Rc::new(|m: &mut Menu, _| super::menu_main::close(m)),
        Some(k::CYAN),
        None,
    );
    *b.key.borrow_mut() = Some("wardrobeClose".into());

    // the set's clothes
    let rx = WD_X + RIGHT_X;
    let right = ink::canvas(host, RIGHT_X, 0.0, RIGHT_W, CH - P1Y);
    glass(m, &right, RIGHT_W, PANEL_H, Some((rx, P1Y)));
    let title = match selected {
        Some(s) if worn_now == Some(s) => format!("{}  {}  ·  {}", loc::tr("КОМПЛЕКТ", "OUTFIT"), s + 1, loc::tr("НАДЕТ", "WORN")),
        Some(s) => format!("{}  {}", loc::tr("КОМПЛЕКТ", "OUTFIT"), s + 1),
        None => loc::tr("СВОЯ ОДЕЖДА", "YOUR OWN CLOTHES"),
    };
    k::text(&right, 24.0, 8.0, RIGHT_W - 48.0, 70.0, &title, 40.0, k::CYAN, "left", false);
    let looks: Vec<Option<Id16>> = match selected {
        Some(s) => looks_of(&all, s).into_iter().map(|(_, item)| item).collect(),
        None => AREAS.iter().map(|(a, _, _)| worn(area(a))).collect(),
    };
    let origin = at(rx, P1Y);
    for (i, (an, ru, en)) in AREAS.iter().enumerate() {
        let x = 24.0 + i as f64 * SLOT_STEP;
        let picked = i == area_index;
        k::text(&right, x, 84.0, SLOT_W, 36.0, &loc::tr(ru, en), 21.0, if picked { k::YELLOW } else { k::WHITE }, "left", false);
        let item = looks.get(i).copied().flatten().map(|it| look_item(&it, area(an)));
        tile(
            m,
            &right,
            &origin,
            x,
            SLOT_Y,
            SLOT_W,
            SLOT_H,
            item.as_ref(),
            Some("+"),
            Rc::new(move |m: &mut Menu, _| {
                session(|s| {
                    s.reset_clothes = s.area != i;
                    s.area = i;
                });
                redraw(m);
            }),
            picked,
            &format!("wardrobeArea{}", i + 1),
            None,
        );
    }
    let (an, ru, en) = AREAS[area_index];
    let av = area(an);
    let stored = stored_for(av);
    k::text(&right, 24.0, 340.0, 620.0, 44.0, &format!("{}  ·  {}", loc::tr(ru, en), stored.len()), 26.0, k::CYAN, "left", false);
    if selected.is_none() {
        k::text(&right, 520.0, 342.0, RIGHT_W - 544.0, 40.0, &loc::tr("Выбранная вещь создаст комплект", "A piece picked starts an outfit"), 21.0, k::GREY, "right", false);
    }
    let current = looks.get(area_index).copied().flatten().map(|it| it.tdbid());
    let mut cells: Vec<Option<Id16>> = vec![None];
    cells.extend(stored.into_iter().map(Some));
    let rows: Vec<Row> = cells
        .chunks(GRID_COLS)
        .enumerate()
        .map(|(r, chunk)| {
            let chunk = chunk.to_vec();
            Row {
                h: GRID_TILE_H + 12.0,
                build: Rc::new(move |m: &mut Menu, c: &Handle, it: RowCtx| {
                    let cw = ((it.cw - (GRID_COLS as f64 - 1.0) * 10.0) / GRID_COLS as f64).floor();
                    for (j, cell) in chunk.iter().enumerate() {
                        let item = cell.map(|id| look_item(&id, av));
                        let chosen = cell.map(|id| id.tdbid()) == current;
                        let cell = *cell;
                        let index = r * GRID_COLS + j;
                        tile(
                            m,
                            c,
                            &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                            j as f64 * (cw + 10.0),
                            0.0,
                            cw,
                            GRID_TILE_H,
                            item.as_ref(),
                            Some(&text("UI-Labels-EmptySlot")),
                            Rc::new(move |m: &mut Menu, _| choose(m, area_index, cell)),
                            chosen,
                            &if index == 0 { "wardrobePickNone".to_string() } else { format!("wardrobePick{index}") },
                            None,
                        );
                    }
                }),
            }
        })
        .collect();
    list(m, &right, "p1", "wardrobeClothes", rx, P1Y, GRID_TOP, RIGHT_W - 2.0 * PAD, rows, GRID_H, keep[1]);
}
/// A piece (None: the area bare) chosen for the set shown: saved into it and worn. With no outfit on, a new set is
/// started in the first free slot from the clothes worn.
fn choose(m: &mut Menu, area_index: usize, item: Option<Id16>) {
    let all = sets();
    let (slot, mut looks) = match session(|s| s.selected).flatten() {
        Some(s) => (s, looks_of(&all, s)),
        None => {
            let Some(free) = (0..SETS).find(|s| !all.iter().any(|x| x.slot == *s)) else {
                return toast(m, &loc::tr("Нет свободного комплекта", "No free outfit slot"));
            };
            toast(m, &format!("{} {}", loc::tr("Новый комплект", "New outfit"), free + 1));
            (free, worn_looks())
        }
    };
    if let Some(e) = looks.get_mut(area_index) {
        e.1 = item;
    }
    session(|s| (s.selected, s.delete_armed) = (Some(slot), None));
    let ok = save(slot, &looks);
    after(m, ok);
}
/// The panels drawn again, the lists where they were.
fn redraw(m: &mut Menu) {
    let keep = ["wardrobeSets", "wardrobeClothes"].map(|key| m.view(key).map(|v| v.v.borrow().offset));
    session(|s| s.scroll = [keep[0], if std::mem::take(&mut s.reset_clothes) { None } else { keep[1] }]);
    super::menu_main::build_panels(m, false, false);
}
fn set_rows(all: &[Set], worn_now: Option<i32>, selected: Option<i32>, armed: Option<i32>) -> Vec<Row> {
    // the game has no word of its own for it (UI-Wardrobe-NoOutfit is EquipmentEx's)
    let mut rows = vec![wrow(
        loc::tr("БЕЗ КОМПЛЕКТА", "NO OUTFIT"),
        Some(loc::tr("Своя одежда", "Your own clothes")),
        Rc::new(|m: &mut Menu, _| {
            session(|s| (s.selected, s.delete_armed) = (None, None));
            let ok = take_off();
            after(m, ok);
        }),
        WRowOpts { selected: selected.is_none(), key: "wardrobeNone".into(), ..Default::default() },
        None,
    )];
    for slot in 0..SETS {
        let label = format!("{}  {}", loc::tr("КОМПЛЕКТ", "OUTFIT"), slot + 1);
        let Some(set) = all.iter().find(|s| s.slot == slot) else {
            rows.push(wrow(
                format!("+  {label}"),
                Some(loc::tr("Пусто: сохранить то, что надето", "Empty: save what is worn")),
                Rc::new(move |m: &mut Menu, _| {
                    session(|s| (s.selected, s.delete_armed) = (Some(slot), None));
                    let ok = save(slot, &worn_looks());
                    after(m, ok);
                }),
                WRowOpts { size: Some(28.0), key: format!("wardrobeNew{}", slot + 1), ..Default::default() },
                None,
            ));
            continue;
        };
        let names: Vec<String> = set.looks.iter().filter(|(_, item)| valid(item)).map(|(_, item)| item_name(item)).filter(|n| !n.is_empty()).collect();
        let is_armed = armed == Some(slot);
        let note = if is_armed {
            format!("{}?", text("UI-Wardrobe-Deleteset"))
        } else if worn_now == Some(slot) {
            format!("{}  ·  {}", loc::tr("НАДЕТ", "WORN"), names.join(", "))
        } else {
            names.join(", ")
        };
        let extra: Extra = Rc::new(move |m: &mut Menu, c: &Handle, w: f64, h: f64, it: &RowCtx| {
            // DELETE (a second press deletes)
            let bx = w - 70.0;
            let col = if is_armed { k::RED } else { k::CYAN };
            let bg = k::round_fill(c, bx, 14.0, 56.0, h - 28.0, col, if is_armed { 0.18 } else { 0.06 }, Some(4.0));
            let marks = [
                gp::line(c, bx + 18.0, h / 2.0 - 10.0, bx + 38.0, h / 2.0 + 10.0, col, 1.0, 3.0),
                gp::line(c, bx + 38.0, h / 2.0 - 10.0, bx + 18.0, h / 2.0 + 10.0, col, 1.0, 3.0),
            ];
            let b = button(
                m,
                "p1",
                &At { ox: it.vx, oy: it.y, view: Some(it.view.clone()) },
                bx,
                14.0,
                56.0,
                h - 28.0,
                Some(Rc::new(move |m: &mut Menu, _| {
                    if is_armed {
                        session(|s| {
                            s.delete_armed = None;
                            if s.selected == Some(slot) {
                                s.selected = None;
                            }
                        });
                        let ok = delete(slot);
                        return after(m, ok);
                    }
                    session(|s| s.delete_armed = Some(slot));
                    redraw(m);
                })),
                Some(Rc::new(move |hover, _| {
                    let lit = if hover { if is_armed { k::RED } else { k::YELLOW } } else { col };
                    ink::tint(&bg, lit);
                    ink::opacity(&bg, if hover { 0.3 } else { 0.06 });
                    for w in &marks {
                        ink::tint(w, lit);
                    }
                })),
            );
            *b.key.borrow_mut() = Some(format!("wardrobeDelete{}", slot + 1));
        });
        rows.push(wrow(
            label,
            Some(note),
            Rc::new(move |m: &mut Menu, _| {
                session(|s| (s.selected, s.delete_armed) = (Some(slot), None));
                let ok = wear(slot);
                after(m, ok);
            }),
            WRowOpts {
                selected: selected == Some(slot),
                right_w: 64.0,
                clip: Some(22),
                note_col: if is_armed { Some(k::RED) } else { None },
                key: format!("wardrobeSet{}", slot + 1),
                ..Default::default()
            },
            Some(extra),
        ));
    }
    rows
}
