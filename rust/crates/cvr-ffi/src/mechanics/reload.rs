//! mods/cet/CyberpunkVRPort_Reload/init.lua's onUpdate: every frame the dual wield first (which lets the hand reload
//! go while two guns are out), the plugin's capture and the hand-stop deadband once, the held gun (the active weapon,
//! kept ~30 frames while GetActiveWeapon blinks) and its slot component, the hand holding it (the hand slot the gun is
//! in, else the nearer tracked hand, latched), then the reload's frame (reload_frame.rs and its parts) unless the
//! game's own reload has the gun, the glow on the gun, and the wrist the reload owns this frame published
//! (SetVRReloadOwnedHand). The overlay's magazine tuner stays the Lua host's and reports to VRReloadTune.
use super::belt::{native, player};
use super::reload_core::State;
use super::reload_data::{self as data, Lua};
use crate::script_call::Value;
use cvr_host::log;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::Mutex;

const DEAD: f32 = 0.002;
const HOLDER_DROP: f64 = 0.30;
const HOLDER_EDGE: f64 = 0.05;

struct Reload {
    s: State,
    glow: super::reload_glow::Glow,
    dual: super::reload_dual::Dual,
    cap_on: bool,
    dead_set: bool,
    last_w: WeakHandle,
    /// The weapon is confirmed in a hand this frame (the active weapon, or one in a hand slot).
    held_confirmed: bool,
    slot_comp: WeakHandle,
    slot_ent: Option<u64>,
    holder_side: Option<usize>,
    holder_ent: Option<u64>,
    slot_holder: Option<usize>,
    slot_holder_for: Option<u64>,
    dual_yielded: bool,
    last_owned: Option<usize>,
    log_acc: f64,
    note: String,
    reported: bool,
    /// The held weapon whose animated objects were last published to the rig pass, the time since, and them.
    held_for: usize,
    held_t: f64,
    held_objs: Vec<usize>,
}
// SAFETY: the handles are made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for Reload {}
static RELOAD: Mutex<Option<Reload>> = Mutex::new(None);

fn new_reload() -> Reload {
    Reload {
        s: State::new(),
        glow: Default::default(),
        dual: Default::default(),
        cap_on: false,
        dead_set: false,
        last_w: WeakHandle::null(),
        held_confirmed: false,
        slot_comp: WeakHandle::null(),
        slot_ent: None,
        holder_side: None,
        holder_ent: None,
        slot_holder: None,
        slot_holder_for: None,
        dual_yielded: false,
        last_owned: None,
        log_acc: 0.0,
        note: "-".into(),
        reported: false,
        held_for: 0,
        held_t: 0.0,
        held_objs: Vec::new(),
    }
}
/// The player's active weapon: the frame's one answer (mechanics.rs frame_active_weapon; held_weapon and
/// holder_from_slot both ask, after weapon::tick), null when it failed.
fn active_weapon(pl: &Handle) -> Handle {
    super::frame_active_weapon(pl).unwrap_or_else(|_| Handle::null())
}
/// A weapon's entity id, read once a frame per handle (mechanics.rs frame_entity_id).
fn weapon_id(w: &Handle) -> Option<u64> {
    super::frame_entity_id(w)
}
/// heldWeapon: the active weapon, else the one the real hand slots hold, right first (main's 4b743a124: an entity can
/// answer GetWorldPosition for a second after holstering, which is no evidence its reload highlight belongs in the
/// hand). The Lua kept the last weapon for 30 frames only when the slot query itself failed; here it cannot.
fn held_weapon(r: &mut Reload) -> Handle {
    r.held_confirmed = false;
    let pl = player();
    if pl.is_null() {
        r.last_w = WeakHandle::null();
        return Handle::null();
    }
    let mut w = active_weapon(&pl);
    if w.is_null() {
        w = super::belt::in_slot(&pl, "AttachmentSlots.WeaponRight");
        if w.is_null() {
            w = super::belt::in_slot(&pl, "AttachmentSlots.WeaponLeft");
        }
    }
    (r.last_w, r.held_confirmed) = (if w.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&w) }, !w.is_null());
    w
}
/// readWeapon: the held gun's slot component (the one carrying the first of its capsules' slots); 0 without a gun.
fn read_weapon(r: &mut Reload) -> usize {
    let caps = data::data().g("weapon_capsules").arr();
    if caps.is_empty() || player().is_null() {
        return 0;
    }
    let w = held_weapon(r);
    if w.is_null() {
        (r.slot_comp, r.slot_ent) = (WeakHandle::null(), None);
        return 0;
    }
    if super::reload_core::player_frame().is_none() {
        return 0;
    }
    let key = weapon_id(&w);
    if key != r.slot_ent {
        (r.slot_comp, r.slot_ent) = (WeakHandle::null(), key);
    }
    let mut sc = r.slot_comp.lock();
    if sc.is_null() {
        let first = caps[0].s("slot").unwrap_or("");
        sc = super::belt::components(&w)
            .into_iter()
            .find(|c| super::belt::class_name(c).contains("SlotComponent") && super::reload_core::slot_world(c, first).is_some())
            .unwrap_or_else(Handle::null);
        if sc.is_null() {
            r.slot_comp = WeakHandle::null();
            return 0;
        }
        r.slot_comp = WeakHandle::from_handle(&sc);
    }
    usize::from(caps.iter().any(|c| c.s("slot").is_some_and(|sl| super::reload_core::slot_world(&sc, sl).is_some())))
}
/// holderFromSlot: the hand slot the active weapon is in (right first), cached per weapon.
fn holder_from_slot(r: &mut Reload) -> Option<usize> {
    let pl = player();
    let w = if pl.is_null() { Handle::null() } else { active_weapon(&pl) };
    if w.is_null() {
        (r.slot_holder, r.slot_holder_for) = (None, None);
        return None;
    }
    let wid = weapon_id(&w)?;
    if r.slot_holder_for == Some(wid) {
        return r.slot_holder;
    }
    let mut found = None;
    for (side, slot) in [(1, "AttachmentSlots.WeaponRight"), (0, "AttachmentSlots.WeaponLeft")] {
        let it = super::belt::in_slot(&pl, slot);
        if !it.is_null() && weapon_id(&it) == Some(wid) {
            found = Some(side);
            break;
        }
    }
    if found.is_some() {
        (r.slot_holder, r.slot_holder_for) = (found, Some(wid));
    }
    found
}
fn holder_of(r: &mut Reload, rl: Option<[f32; 4]>, rr: Option<[f32; 4]>) -> Option<usize> {
    // a gun caught or carried by its grip (gun_flight.rs) is held by that hand, whatever slot the game keeps it in: the
    // other hand is the free one, the one that racks its slide and pulls its magazine
    if let Some(s) = super::gun_flight::grip_held_by() {
        (r.holder_side, r.holder_ent) = (Some(s), r.slot_ent);
        return Some(s);
    }
    if let Some(s) = holder_from_slot(r) {
        (r.holder_side, r.holder_ent) = (Some(s), r.slot_ent);
        return Some(s);
    }
    if r.slot_ent != r.holder_ent {
        (r.holder_side, r.holder_ent) = (None, r.slot_ent);
    }
    let dist = |v: [f32; 4]| (f64::from(v[0]).powi(2) + f64::from(v[1]).powi(2) + f64::from(v[2]).powi(2)).sqrt();
    let dl = rl.map_or(-1.0, dist);
    let dr = rr.map_or(-1.0, dist);
    if let Some(hs) = r.holder_side {
        let d = if hs == 0 { dl } else { dr };
        if (0.0..=HOLDER_DROP).contains(&d) {
            return Some(hs);
        }
        r.holder_side = None;
    }
    r.holder_side = match (rl, rr) {
        (Some(_), Some(_)) => Some(if dl + HOLDER_EDGE < dr { 0 } else { 1 }),
        (None, Some(_)) => Some(1),
        (Some(_), None) => Some(0),
        _ => None,
    };
    r.holder_side
}
fn publish_owned_hand(r: &mut Reload, hand: Option<usize>) {
    if hand == r.last_owned {
        return;
    }
    r.last_owned = hand;
    native::<()>("SetVRReloadOwnedHand", &[Value::Int32(hand.map_or(-1, |h| h as i32))]);
}
fn update(r: &mut Reload, dt: f64) {
    super::reload_frame::tick_loose_rounds(&mut r.s, dt);
    let dual = super::reload_dual::frame(&mut r.dual, &mut r.s, dt);
    if !r.cap_on && native::<()>("SetVRDiagCapture", &[Value::Int32(1)]).is_some() {
        r.cap_on = true;
    }
    if !r.dead_set && native::<()>("VRHandStopDeadband", &[Value::Float(DEAD)]).is_some() {
        r.dead_set = true;
    }
    let raw = |side: i32| native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side)]).filter(|p| p[3] >= 0.5);
    let (rl, rr) = (raw(0), raw(1));
    if rl.is_none() && rr.is_none() {
        // no tracked hand: no valid place for a hand-mounted highlight
        super::reload_glow::hide(&mut r.glow);
        return;
    }
    let have_gun = read_weapon(r) > 0;
    let mut holder = None;
    if have_gun {
        holder = holder_of(r, rl, rr);
        if holder.is_some_and(|hs| if hs == 0 { rl.is_none() } else { rr.is_none() }) {
            holder = None;
        }
    }
    let weapon = r.last_w.lock();
    publish_held(r, have_gun, dt);
    if dual {
        if !r.dual_yielded {
            super::reload_frame::release(&mut r.s, &weapon);
        }
        r.dual_yielded = true;
        r.note = "dual wield".into();
    } else {
        r.dual_yielded = false;
        if super::reload_frame::game_reload(&mut r.s, &weapon) {
            r.note = "game reload".into();
        } else {
            let sc = r.slot_comp.lock();
            super::reload_frame::frame(&mut r.s, &weapon, &sc, holder, dt);
            if holder.is_some() && !weapon.is_null() && !sc.is_null() {
                super::reload_frame::note_slide_home(&mut r.s, &weapon, &sc);
            }
            r.note = "-".into();
        }
    }
    let mine = r.held_confirmed && have_gun && !dual && r.note == "-";
    let sc = r.slot_comp.lock();
    if mine {
        let hold = r.s.holder_ok.or(holder);
        super::reload_glow::frame(&mut r.glow, &mut r.s, &weapon, hold, &sc, dt);
    } else {
        super::reload_glow::frame(&mut r.glow, &mut r.s, &Handle::null(), None, &sc, dt);
    }
    let owned = r.s.owned_hand;
    publish_owned_hand(r, owned);
    super::reload_probe::row(&r.s, &r.note, dt);
    if !r.reported {
        r.reported = true;
        log!(
            "[Reload] from Rust (build {}): {} weapon configs, gun {}, holder {:?}, dual {dual} ({})\n",
            super::reload_core::BUILD,
            data::configs().len(),
            if have_gun { "yes" } else { "no" },
            holder,
            r.note
        );
    }
    r.log_acc += dt;
    if r.log_acc >= 1.0 && super::belt::shared(156) > 0.5 {
        r.log_acc = 0.0;
        log!(
            "[Reload] gun={} slots={} holder={:?} own={:?} {} (from Rust)\n",
            if have_gun { "yes" } else { "no" },
            if r.slot_comp.alive_instance().is_null() { "no" } else { "yes" },
            holder,
            r.s.owned_hand,
            r.note
        );
        log!("[Reload] {} {} (from Rust)\n", super::reload_shotgun::diag(&r.s), super::reload_revolver::diag(&r.s));
    }
}
/// The animated objects of the weapons in the hands (the held gun, a dual wield's second one in the other hand slot)
/// published to the rig pass, which then reads and writes only their rigs, not every copy of the same gun (holsters'
/// copies, the other guns, NPCs'): looked up again when the gun changes, then every 3 s (0.5 s while none is found).
fn publish_held(r: &mut Reload, have_gun: bool, dt: f64) {
    r.held_t += dt;
    let w = if have_gun { r.last_w.alive_instance() as usize } else { 0 };
    let due = w != r.held_for || r.held_t >= if r.held_objs.is_empty() { 0.5 } else { 3.0 };
    if !due {
        return;
    }
    r.held_t = 0.0;
    r.held_for = w;
    let mut objs = Vec::new();
    // CVR_RIG_HELD_FILTER=0: every copy of the gun read and written as before (an A/B switch, read once: only ever
    // inherited at launch)
    static FILTER_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if w != 0 && !*FILTER_OFF.get_or_init(|| std::env::var("CVR_RIG_HELD_FILTER").as_deref() == Ok("0")) {
        let mut ents = vec![w];
        let pl = player();
        for slot in ["AttachmentSlots.WeaponLeft", "AttachmentSlots.WeaponRight"] {
            let e = super::belt::in_slot(&pl, slot);
            if !e.is_null() && !ents.contains(&(e.instance as usize)) {
                ents.push(e.instance as usize);
            }
        }
        for e in ents {
            for o in crate::anim_lookup::animated_objects_for_entity(e) {
                if !objs.contains(&o) {
                    objs.push(o);
                }
            }
        }
        objs.truncate(8);
    }
    if objs != r.held_objs {
        let stats = cvr_rig::vrik::weapon_rig::HELD_STATS.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        cvr_host::vlog!("[Reload] rig passes for the held gun: {} animated object(s) {:x?} (passes so far: held {}, others skipped {}, unscoped {}) (from Rust)\n", objs.len(), objs, stats[0], stats[1], stats[2]);
    }
    cvr_rig::vrik::weapon_rig::set_held_objects(&objs);
    r.held_objs = objs;
}
/// The recorded grip of the slide nearest the hand that caught the pistol by it (reload_frame.rs slide_grip).
pub(in crate::mechanics) fn slide_grip(weapon: &Handle, side: usize, hand: ([f64; 3], [f64; 4]), span: (f64, f64)) -> Option<super::reload_frame::SlideGrip> {
    slide_grip_at(weapon, side, hand, span, 0.0)
}
pub(in crate::mechanics) fn slide_grip_at(weapon: &Handle, side: usize, hand: ([f64; 3], [f64; 4]), span: (f64, f64), extra_rack: f64) -> Option<super::reload_frame::SlideGrip> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    super::reload_frame::slide_grip_at(&mut guard.get_or_insert_with(new_reload).s, weapon, side, hand, span, extra_rack)
}
/// All of them (the development catch's forced style, `gun grips`).
pub(in crate::mechanics) fn slide_grips(weapon: &Handle, side: usize, hand: ([f64; 3], [f64; 4]), span: (f64, f64)) -> Vec<super::reload_frame::SlideGrip> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    super::reload_frame::slide_grips(&mut guard.get_or_insert_with(new_reload).s, weapon, side, hand, span).unwrap_or_default()
}
/// Pure read-only slide travel distance (m) for `weapon`, None without a slide.
pub(in crate::mechanics) fn slide_travel(weapon: &Handle) -> Option<f64> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    super::reload_frame::slide_travel(&mut guard.get_or_insert_with(new_reload).s, weapon)
}
/// Rearward lock-back distance (m) if `weapon`'s slide is currently locked open on its slide stop (0.0 otherwise).
pub(in crate::mechanics) fn slide_lock_offset(weapon: &Handle) -> f64 {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    super::reload_frame::slide_lock_offset(&mut guard.get_or_insert_with(new_reload).s, weapon)
}
/// Unlatch the slide stop during a one-hand inertial rack so the recoil spring drives the slide forward to battery.
pub(in crate::mechanics) fn one_hand_unlock_slide(weapon: &Handle) {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    super::reload_frame::one_hand_unlock_slide(&mut guard.get_or_insert_with(new_reload).s, weapon);
}
/// That grip's fingers on the hand (None: let go of, eased back to the tracked ones).
pub(in crate::mechanics) fn slide_fingers(side: usize, pose: Option<&str>) {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut guard.get_or_insert_with(new_reload).s;
    match pose {
        Some(p) => super::reload_core::fade_in(s, side, Some(p)),
        None => super::reload_core::fade_out(s),
    }
}
/// The mesh (its depot path's hash) of the magazine that is out of `weapon` -- in a hand, in the well unlocked, dropped or
/// on its way in -- for the gun's shape the free hand meets (hand_collision.rs); None while it is in.
pub(in crate::mechanics) fn magazine_out(weapon: &Handle) -> Option<u64> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.as_mut()?;
    if r.last_w.instance != weapon.instance || r.s.frame.mag.seated_in_gun || !matches!(r.s.frame.mag.state, "hand" | "well" | "gone" | "glide") {
        return None;
    }
    let cfg = super::reload_core::cfg_for(&mut r.s, weapon)?;
    let mesh = cfg.g("mag").s("mesh")?;
    Some(cvr_physhands::part_shape::depot_hash(&mesh.to_lowercase()))
}
/// `gun slidebone`: the slide bone's write as the pose pass last drew it (its local place and how many passes took it).
pub(in crate::mechanics) fn slide_bone_report() -> String {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_mut() else { return "no reload".into() };
    let w = r.last_w.lock();
    let Some(cfg) = super::reload_core::cfg_for(&mut r.s, &w) else { return "no gun config".into() };
    let sc = cfg.g("slide");
    let (which, bone) = (sc.f("which", 0.0) as i32, sc.f("bone", 0.0) as i32);
    match cvr_rig::vrik::pose_rig::write_status(which, bone) {
        Some((n, t)) => format!("slide bone {which}/{bone} local [{:.4}, {:.4}, {:.4}] applied {n} rack {:.3}", t[0], t[1], t[2], r.s.frame.slide.rack),
        None => format!("slide bone {which}/{bone}: no write (local [0, 0, 0]) rack {:.3}", r.s.frame.slide.rack),
    }
}
/// Whether the free hand `side` has the slide of the gun in hand now: its grip previewed in reach, or held.
pub(in crate::mechanics) fn slide_wants(side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| r.s.frame.slide.near_hand == Some(side) || (r.s.frame.slide.grabbed && r.s.frame.slide.hand == Some(side)))
}
/// Whether `side` is within reach of the weapon's bolt / charging handle (even before touching trigger).
pub(in crate::mechanics) fn bolt_near(side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| r.s.frame.slide.bolt_near_hand == Some(side) || (r.s.frame.slide.grabbed && r.s.frame.slide.hand == Some(side)))
}
/// Whether `side` is hovering over a detachable seated/in-well magazine (`gun_flight` yields grip).
pub(in crate::mechanics) fn mag_wants(side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| r.s.frame.mag.wants_hand == Some(side))
}
/// Whether `side` is hovering over a detachable-mag/shell belt pouch (`gun_flight` yields grip).
pub(in crate::mechanics) fn belt_mag_wants(side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| r.s.frame.mag.belt_wants_hand == Some(side))
}
/// Whether a belt magazine/shell pouch should take priority over a reachable holster at `holster_dist` for `side`.
/// Dominant (weapon-drawing) hand and seated-magazine tactical draws NEVER block holsters; when the old mag is
/// already ejected (or reloading shells), the pouch only wins if it is strictly closer than the holster.
pub(in crate::mechanics) fn belt_mag_takes_priority(side: usize, holster_dist: f64) -> bool {
    if !super::reload_core::belt_mag_hand_allowed(side, super::reload_core::dominant_hand()) {
        return false;
    }
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_ref() else { return false };
    if r.s.frame.mag.belt_wants_hand != Some(side) {
        return false;
    }
    !super::reload_mag::belt_mag_yields_to_holster(
        r.s.frame.mag.belt_wants_dist,
        Some(holster_dist),
        r.s.frame.mag.belt_wants_seated,
    )
}
/// Whether `side` is currently holding a magazine (in hand or manipulating in well).
pub(in crate::mechanics) fn mag_held_by(side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| {
        let mg = &r.s.frame.mag;
        (mg.state == "hand" && mg.hand == Some(side))
            || (mg.state == "well" && mg.well.as_ref().is_some_and(|w| w.held_by == Some(side)))
    })
}
/// True if reload currently holds any magazine from the belt (used by belt.rs to recover from missed release flags).
pub(in crate::mechanics) fn any_belt_mag_held() -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| {
        let mg = &r.s.frame.mag;
        (mg.state == "hand" || mg.state == "well") && mg.from_belt
    })
}
/// True if reload currently holds any shotgun shell in hand (used by belt.rs to recover from missed release flags).
pub(in crate::mechanics) fn any_belt_shell_held() -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    guard.as_ref().is_some_and(|r| super::reload_shotgun::holding_shell(&r.s))
}
/// Whether the hand `side` holds the slide of `weapon` now (the reload's own rack grab, the hand still squeezing).
pub(in crate::mechanics) fn slide_held_by(weapon: &Handle, side: usize) -> bool {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_mut() else { return false };
    if r.last_w.instance != weapon.instance {
        return false;
    }
    let Some(cfg) = super::reload_core::cfg_for(&mut r.s, weapon) else { return false };
    super::reload_frame::slide_held_by(&r.s, cfg, side)
}
/// True when `side` is currently pinching the weapon's slide via Trigger (rather than Grip).
pub(in crate::mechanics) fn slide_held_by_trigger(weapon: &Handle, side: usize) -> bool {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_ref() else { return false };
    r.last_w.instance == weapon.instance
        && r.s.frame.slide.grabbed
        && r.s.frame.slide.hand == Some(side)
        && r.s.frame.slide.grab_with == Some("trigger")
}
/// THE SLIDE HANDED OVER (gun_flight.rs): the reload's grab of the slide by `side` ended as a hand-off to `Phase::Slide`.
/// Returns `(pin, cur_back)` where `cur_back` is the slide's exact rearward displacement (m) at hand-off.
pub(in crate::mechanics) fn slide_hand_over(weapon: &Handle, side: usize) -> (Option<([f64; 3], Option<[f64; 4]>)>, f64) {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_mut() else { return (None, 0.0) };
    let Some(cfg) = super::reload_core::cfg_for(&mut r.s, weapon) else { return (None, 0.0) };
    let (pin, cur_back) = super::reload_frame::slide_hand_over(&mut r.s, weapon, cfg, side);
    // the wrist stays claimed (the one-hand hold claims it from here and lets it go): unclaimed for a moment, the physics
    // hand and hand_collision.rs took it back for a step; published as this side, which the native already holds
    if pin.is_some() {
        r.last_owned = Some(side);
    } else {
        let owned = r.s.owned_hand;
        publish_owned_hand(r, owned);
    }
    (pin, cur_back)
}
/// `magwell state` (dev_cmd.rs): the magazine's state as the last frame left it.
pub(in crate::mechanics) fn dev_mag_state() -> String {
    let guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = guard.as_ref() else { return "no reload yet".into() };
    let mg = &r.s.frame.mag;
    format!(
        "{} hand {:?} armed {} seated {} palm {}({} tuck={:.2} dock={:.2} outer={} cfresh={}) in_well {} depth {:?} out {:?} off {:?} magnet {:?} well {:?} rounds {:?} carried {:?} pending {:?} loose rounds {:?} slide locked {} ch {} p1 {} se {} uc {} need {:.4?} dropped {} | slide grabbed {} by {:?} style {} rack {:.3} held {} near {:?} holder {:?}",
        mg.state,
        mg.hand,
        mg.armed,
        mg.seated_in_gun,
        mg.palm.ent_id.is_some(),
        mg.palm.rounds,
        mg.palm.tuck,
        mg.palm.dock_w,
        mg.palm.active_in_outer,
        mg.palm.companion_is_fresh,
        mg.in_well,
        mg.depth.map(|d| (d * 1000.0).round()),
        mg.ins_d.map(|d| (d * 1000.0).round()),
        mg.perp.map(|d| (d * 1000.0).round()),
        mg.ins_w.map(|w| (w * 100.0).round() / 100.0),
        mg.well.map(|w| ((w.d * 1000.0).round(), (w.v * 1000.0).round() / 100.0, w.ready, w.riding, w.held_by, (w.lat_off * 1000.0).round())),
        super::reload_core::mag_ammo(&r.last_w.lock()),
        mg.carried,
        mg.pending,
        mg.drop_rounds,
        r.s.frame.slide.locked,
        r.s.frame.slide.chambered,
        r.s.frame.slide.chamber_plus_one,
        r.s.frame.slide.shot_empty,
        r.s.frame.slide.user_closed,
        mg.need,
        super::reload_mag::loose_state(),
        r.s.frame.slide.grabbed,
        r.s.frame.slide.hand,
        r.s.frame.slide.style,
        r.s.frame.slide.rack,
        r.s.frame.slide.held.is_some(),
        r.s.frame.slide.near_hand,
        r.holder_side
    )
}
/// The mod's onUpdate.
pub(in crate::mechanics) fn tick(dt: f32) {
    // a gun let go of is not reloaded in the air (gun_flight.rs); the reload resumes once it is caught. One the other hand
    // has caught or carries by its grip is reloaded there, that hand its holder (holder_of): skipped, the free hand
    // could neither rack its slide nor pull its magazine, and closing on the slide it took the gun by it instead
    if super::gun_flight::active_is_loose(&active_weapon(&super::belt::player())) && super::gun_flight::grip_held_by().is_none() {
        let flight_hand = super::gun_flight::held_by();
        if let Some(r) = RELOAD.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            // Keep loose ejected rounds/cases and litter ticking while the gun is loose or held by its slide.
            super::reload_frame::tick_loose_rounds(&mut r.s, f64::from(dt));
            super::reload_frame::release_for_loose(&mut r.s, flight_hand);
            if flight_hand.is_none() {
                publish_owned_hand(r, None);
            } else {
                // gun_flight owns the hand during Phase::Slide; keep our cache synced so the next reload tick publishes cleanly
                r.last_owned = None;
            }
            super::reload_core::fade_tick(&mut r.s, f64::from(dt), Some(0.10));
            // THE HIGHLIGHT ON THE GUN where it is: lit by the glow carrier of the hand that holds it now (caught, carried
            // by the other hand, hanging from the slide), none while it flies or goes home. The reload's frame waits
            // meanwhile, and left to it the glow stayed at the drawing hand's slot where the gun had been.
            let w = r.last_w.lock();
            if flight_hand.is_some() && !w.is_null() {
                publish_held(r, true, f64::from(dt));
            }
            match flight_hand.filter(|_| !w.is_null()) {
                Some(side) => {
                    let sc = r.slot_comp.lock();
                    super::reload_glow::frame(&mut r.glow, &mut r.s, &w, Some(side), &sc, f64::from(dt));
                }
                None => super::reload_glow::hide(&mut r.glow),
            }
        }
        // a magazine part way down its well rides with the gun (made the gun's slot's child); a dropped one falls on
        let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(r) = guard.as_mut() {
            let w = r.last_w.lock();
            if !w.is_null() && r.s.frame.mag.drop_id.is_some() {
                if let Some(cfg) = super::reload_core::cfg_for(&mut r.s, &w) {
                    super::reload_mag::loose_tick(&mut r.s, &w, cfg.g("mag"), f64::from(dt));
                }
            }
            if !w.is_null() && r.s.frame.mag.state == "well" {
                if let Some(cfg) = super::reload_core::cfg_for(&mut r.s, &w) {
                    let sc = r.slot_comp.lock();
                    super::reload_mag::well_ride(&mut r.s, &sc, cfg.g("mag"));
                }
            }
        }
        return;
    }
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    update(r, f64::from(dt));
}
/// Read-only pump query (gun_flight.rs): returns `(travel_m, action_locked)` without mutating fore-end stroke.
pub(in crate::mechanics) fn pump_info(weapon: &Handle) -> Option<(f64, bool)> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    let cfg = super::reload_core::cfg_for(&mut r.s, weapon)?;
    super::reload_shotgun::pump_info(&mut r.s, weapon, cfg)
}
/// THE ONE-HAND PUMP (gun_flight.rs): the stroke of the pump gun `weapon` set to `frac` (0 shut .. 1 open) with its
/// sounds, eject and chambering; its travel in metres, None for a gun that is not a pump.
pub(in crate::mechanics) fn one_hand_pump(weapon: &Handle, frac: f64) -> Option<f64> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    let cfg = super::reload_core::cfg_for(&mut r.s, weapon)?;
    super::reload_shotgun::one_hand_stroke(&mut r.s, weapon, cfg, frac)
}
/// THE ONE-HAND RACK (gun_flight.rs): the slide of the pistol `weapon` set to `frac` (0 home .. 1 back) with its sounds,
/// ejection and chambering; its travel in metres, None for a gun without a slide.
pub(in crate::mechanics) fn one_hand_rack(weapon: &Handle, frac: f64) -> Option<f64> {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    let cfg = super::reload_core::cfg_for(&mut r.s, weapon)?;
    if !cfg.g("slide").present() || cfg.g("shotgun").present() {
        return None;
    }
    let key = super::belt::entity_hash(weapon);
    let mut sc = if r.slot_ent == key { r.slot_comp.lock() } else { Handle::null() };
    if sc.is_null() {
        let sl = cfg.g("slide").s("slot").unwrap_or("");
        sc = super::belt::components(weapon)
            .into_iter()
            .find(|c| super::belt::class_name(c).contains("SlotComponent") && (sl.is_empty() || super::reload_core::slot_world(c, sl).is_some()))
            .unwrap_or_else(Handle::null);
        r.slot_comp = if sc.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&sc) };
        r.slot_ent = key;
    }
    let last = r.last_w.lock();
    if last.is_null() || super::belt::entity_hash(&last) != key {
        r.last_w = WeakHandle::from_handle(weapon);
    }
    super::reload_frame::one_hand_rack(&mut r.s, weapon, &sc, cfg, frac)
}
/// PlayerPuppet.OnDetach: drop all cached entity/component handles before the old world tears down.
pub(in crate::mechanics) fn detach() {
    {
        let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(r) = guard.as_mut() {
            r.last_w = WeakHandle::null();
            r.held_confirmed = false;
            r.slot_comp = WeakHandle::null();
            r.slot_ent = None;
            r.holder_side = None;
            r.holder_ent = None;
            r.slot_holder = None;
            r.slot_holder_for = None;
            r.held_for = 0;
            r.held_objs.clear();
            super::reload_glow::detach(&mut r.glow);
            r.s.hold = Default::default();
            r.s.item = Default::default();
            r.s.case_q.clear();
            r.s.frame.mag.slot_comp = WeakHandle::null();
            super::reload_shotgun::detach(&mut r.s);
        }
    }
    super::reload_mag::detach();
    super::reload_recorder::detach();
}
/// The mod's onShutdown.
pub(in crate::mechanics) fn shutdown() {
    {
        let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
        let Some(r) = guard.as_mut() else { return };
        super::reload_shotgun::clear_loose_rounds(&mut r.s);
        publish_owned_hand(r, None);
        for side in 0..2 {
            super::reload_core::stop_model(side, false, [0.0; 3]);
            super::reload_core::stop_rot(side, 0, [0.0, 0.0, 0.0, 1.0]);
        }
        super::reload_dual::release(&mut r.dual);
        super::reload_glow::clear(&mut r.glow);
        r.last_w = WeakHandle::null();
        r.slot_comp = WeakHandle::null();
        r.s.hold = Default::default();
        r.s.item = Default::default();
        r.s.case_q.clear();
        r.s.frame.mag.slot_comp = WeakHandle::null();
        super::reload_shotgun::detach(&mut r.s);
    }
    super::reload_mag::detach();
}
/// VRReloadTune: the overlay's magazine tuner (M.tune) as the Lua host's window has it.
#[allow(clippy::too_many_arguments)]
pub(in crate::mechanics) fn set_tune(hold: bool, d: [f32; 3], rot: [f32; 3], stage: f32, seat: f32, lead: f32, rev: i32) {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    let t = &mut r.s.tune;
    t.hold = hold;
    t.d = d.map(f64::from);
    t.r = rot.map(f64::from);
    t.stage = f64::from(stage);
    t.seat = f64::from(seat);
    t.lead = f64::from(lead);
    t.rev = rev;
}
/// VRReloadTuneJoint: one finger joint's weight (1..19).
pub(in crate::mechanics) fn set_tune_joint(i: i32, w: f32) {
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    if let Some(slot) = usize::try_from(i).ok().and_then(|i| i.checked_sub(1)).and_then(|i| r.s.tune.w.get_mut(i)) {
        *slot = f64::from(w);
    }
}

/// The 19 joints a recorded pose carries, by finger (M.tune.joints: 1-based, the recorder's order).
const JOINTS: [(&str, &[usize], &[&str]); 5] = [
    ("thumb", &[1, 6, 7], &["meta", "base", "tip"]),
    ("index", &[2, 8, 9, 10], &["meta", "base", "mid", "tip"]),
    ("middle", &[3, 11, 12, 13], &["meta", "base", "mid", "tip"]),
    ("ring", &[4, 14, 15, 16], &["meta", "base", "mid", "tip"]),
    ("pinky", &[5, 17, 18, 19], &["meta", "base", "mid", "tip"]),
];
/// The mod's "VR magazine tuner" window (dev_windows.rs): M.tune edited in place.
pub(in crate::mechanics) fn dev_window(frame: [f32; 2]) {
    use super::dev_windows as w;
    let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
    let r = guard.get_or_insert_with(new_reload);
    let t = &mut r.s.tune;
    w::window("VR magazine tuner", [0.46, 0.04], [0.24, 0.91], frame, || {
        w::text("Hold a magazine and shape the hand. Print writes the numbers to the log.");
        w::checkbox("hold a magazine (no reload needed)", &mut t.hold);
        w::separator();
        w::text("WHERE IT SITS IN THE HAND  (added to the measured holdOffset, metres)");
        w::slider_f64("x  along the hand", &mut t.d[0], -0.15, 0.15);
        w::slider_f64("y", &mut t.d[1], -0.15, 0.15);
        w::slider_f64("z", &mut t.d[2], -0.15, 0.15);
        w::text("HOW IT IS TURNED  (degrees, on top of the measured rotation)");
        w::slider_f64("pitch", &mut t.r[0], -180.0, 180.0);
        w::slider_f64("yaw", &mut t.r[1], -180.0, 180.0);
        w::slider_f64("roll", &mut t.r[2], -180.0, 180.0);
        w::separator();
        w::text("FINGERS  0 = tracking, 1 = the recorded pose, above 1 curls HARDER than the animation");
        for (name, idx, labels) in JOINTS {
            w::tree(name, || {
                for (k, &j) in idx.iter().enumerate() {
                    if w::slider_f64(&format!("{}##{name}", labels[k]), &mut t.w[j - 1], 0.0, 2.5) {
                        t.rev += 1;
                    }
                }
                let mut all = idx.iter().map(|&j| t.w[j - 1]).sum::<f64>() / idx.len() as f64;
                if w::slider_f64(&format!("ALL##{name}"), &mut all, 0.0, 2.5) {
                    for &j in idx {
                        t.w[j - 1] = all;
                    }
                    t.rev += 1;
                }
            });
        }
        if w::button("every joint 1") {
            t.w = [1.0; 19];
            t.rev += 1;
        }
        w::same_line();
        if w::button("every joint 0") {
            t.w = [0.0; 19];
            t.rev += 1;
        }
        w::separator();
        w::text("POSE STAGE  (-1 follows the magazine, otherwise pins to that depth in metres)");
        w::slider_f64("stage depth", &mut t.stage, -1.0, 0.15);
        w::separator();
        w::text("WELL  (-1 keeps the weapon config, otherwise the fraction of the run at which it catches)");
        w::slider_f64("seat depth", &mut t.seat, -1.0, 1.0);
        w::separator();
        w::text("HELD ENTITY LEAD  (frames of the player's travel; 0 = off)");
        w::slider_f64("lead frames", &mut t.lead, 0.0, 4.0);
        w::separator();
        if w::button("PRINT to the log") {
            log!("[MagTune] holdOffset += {{ {:.5}, {:.5}, {:.5} }}   rot += {{ {:.2}, {:.2}, {:.2} }} deg\n", t.d[0], t.d[1], t.d[2], t.r[0], t.r[1], t.r[2]);
            let w: Vec<String> = t.w.iter().map(|x| format!("{x:.2}")).collect();
            log!("[MagTune] joints = {{ {} }}\n", w.join(", "));
            log!("[MagTune] seatAt = {}\n", if t.seat >= 0.0 { format!("{:.3}", t.seat) } else { "config".into() });
            log!("[MagTune] lead = {:.2} frames\n", t.lead);
        }
        w::same_line();
        if w::button("reset") {
            t.d = [0.0; 3];
            t.r = [0.0; 3];
            t.seat = -1.0;
            t.lead = 2.0;
            t.w = [1.0; 19];
            t.rev += 1;
            t.stage = -1.0;
        }
    });
}

/// A development check (CVR_AMMO_TEST): 44 s into the loaded save the first weapon slot is drawn; at 52 s the
/// magazine's count is read (mag_ammo -- WeaponObject.GetMagazineAmmoCount, a static called on the weapon as CET
/// calls it) and set one lower through setMagAmmo, and 2 s later read again; then filled as a reload fills it (the
/// capacity, at most the reserve) and read again 2 s later.
pub(in crate::mechanics) fn ammo_test(dt: f64) {
    thread_local! {
        static T: std::cell::Cell<(f64, u32, usize, i32)> = const { std::cell::Cell::new((0.0, 0, 0, -1)) };
    }
    // the switch read once (it ticks every frame; only ever inherited at launch)
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("CVR_AMMO_TEST").is_some()) {
        return;
    }
    let pl = player();
    let (t, step, first, before) = T.with(|c| c.get());
    if pl.is_null() || step >= 4 {
        return;
    }
    let p = pl.instance as usize;
    let first = if first == 0 { p } else { first };
    if p == first || native::<bool>("VRLobbyActive", &[]) == Some(true) {
        T.with(|c| c.set((t, step, first, before)));
        return;
    }
    let t = t + dt;
    let (mut step, mut before) = (step, before);
    if step == 0 && t > 44.0 {
        super::holster::equip_request(&pl, "RequestWeaponSlot1");
        // the weapon records as the weapon grip window lists them (the TweakDB's records by type, no TweakXL)
        let db = red4ext_abi::tweakdb::get();
        let n = match crate::script_call::class_any("gamedataWeaponItem_Record") {
            // SAFETY: the live TweakDB and a record class.
            Some(class) if !db.is_null() => unsafe { red4ext_abi::tweakdb::record_ids_of_type(db, (class as *const red4ext_abi::rtti::Class).cast()) }.len(),
            _ => 0,
        };
        log!("[Reload] ammo test: {n} weapon records in the TweakDB (from Rust)\n");
        step = 1;
    } else if step == 1 && t > 52.0 {
        let weapon = active_weapon(&pl);
        let cur = super::reload_core::mag_ammo(&weapon);
        let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
        let r = guard.get_or_insert_with(new_reload);
        let ok = cur.is_some_and(|c| super::reload_core::set_mag_ammo(&mut r.s, &weapon, c - 1));
        log!("[Reload] ammo test: weapon {} count {cur:?}, set one lower: {ok} ({}) (from Rust)\n", !weapon.is_null(), r.s.ammo_err);
        before = cur.unwrap_or(-1);
        step = 2;
    } else if step == 2 && t > 54.0 {
        let weapon = active_weapon(&pl);
        let after = super::reload_core::mag_ammo(&weapon);
        log!("[Reload] ammo test 2 s later: count {after:?} (was {before}) (from Rust)\n");
        // the magazine filled as a reload fills it: the capacity, at most the reserve
        let (cap, reserve) = (super::reload_core::mag_capacity(&weapon), super::reload_core::reserve_ammo(&weapon));
        let mut guard = RELOAD.lock().unwrap_or_else(|p| p.into_inner());
        let r = guard.get_or_insert_with(new_reload);
        let ok = super::reload_core::set_mag_ammo(&mut r.s, &weapon, cap.min(reserve));
        log!("[Reload] ammo test fill: capacity {cap}, reserve {reserve}, set {}: {ok} ({}) (from Rust)\n", cap.min(reserve), r.s.ammo_err);
        step = 3;
    } else if step == 3 && t > 56.0 {
        let after = super::reload_core::mag_ammo(&active_weapon(&pl));
        log!("[Reload] ammo test fill 2 s later: count {after:?} (from Rust)\n");
        step = 4;
    }
    T.with(|c| c.set((t, step, first, before)));
}
