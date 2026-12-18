//! THE GUN HELD BY THE GRIP (2026-11-30; xr_weapon_grip_hold, 1 by default): a firearm in the drawing hand stays there
//! while that hand's grip is held. Let go, it leaves the hand as the hand moved it -- the real weapon itself, with its
//! scope, its silencer and its skin, not a copy -- and flies, tumbles and falls as a rigid body of its own shape
//! (cvr_physhands::loose_body: the inertia tensor of its boxes, the release at the grip with the hand's spin, impulses
//! against the world). A grip closing on it in the air or on the ground takes it back into that hand; once it lies
//! still, or flies too far from the player, it flies home and its holster takes it in (holster.rs `arrive`).
//!
//! How: the weapon's root is taken out of the hand slot's transform (VRDetachFromSlot, the engine's own detach,
//! keeping where it is) and placed every frame (VREntitySetWorldTransform); caught, it is made the slot's child again
//! (VRAttachToSlot) and eased from where the hand met it to its own hold. The game keeps it equipped all the while; the
//! port treats the hand as empty (loose(): the trigger does nothing, the two-hand hold, the reload and the hand's gun
//! body stand down), so nothing fires from a gun in the air.
//!
//! Read from VR reference Quest build (docs/VR-gunplay-20261130.md): a held object is
//! dropped when its grip opens (InteractionHand.CheckIfShouldDrop) and thrown at its peak velocity of the last few
//! frames (Throwable.GetPeakVelocity / GetFinalThrowVelocity), the character's own motion included.
use crate::script_call::{call_handle, call_native, method, Value};
use cvr_host::log;
use super::loose_hands::{exact_shape, Free, LooseHands};
use cvr_physhands::hand_contact as hc;
use cvr_physhands::loose_body::{self as lb, Body, Hit, Params, Shape, World, Q, V3};
use cvr_physhands::part_shape::Compound;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// The grip's analog value: closed above GRIP_CLOSE; when firmly squeezed (>= GRIP_FIRM_PEAK),
/// opens early below GRIP_OPEN_FIRM to cut analog trigger travel latency on throws; when lightly
/// squeezed, keeps wider hysteresis down to GRIP_OPEN to avoid accidental drops.
const GRIP_CLOSE: f32 = 0.55;
const GRIP_OPEN: f32 = 0.35;
const GRIP_FIRM_PEAK: f32 = 0.80;
const GRIP_OPEN_FIRM: f32 = 0.72;
/// The samples the throw is measured from: this far back, at most this many.
const SAMPLE_SPAN: f64 = 0.20;
const SAMPLE_MAX: usize = 24;
/// The release velocity: the peak of the last frames (VR velocity buffer), its window, and a multiplier.
const PEAK_WINDOW: f64 = 0.10;
const THROW_SCALE: f64 = 1.0;
/// A hand catches within this of the gun's grip, or of its barrel's line.
const CATCH_GRIP: f64 = 0.14;
const CATCH_BODY: f64 = 0.12;
/// A grip closed this long before the gun comes into reach still catches it (VR InteractionHand.grabInputBuffer).
const CATCH_BUFFER: f64 = 0.20;
/// Caught: eased from where the hand met it to its own hold in this long.
const CATCH_EASE: f64 = 0.06;
/// It goes home after lying still this long, flying this long, or this far from the player.
const REST_HOME: f64 = 0.8;
const FLIGHT_HOME: f64 = 6.0;
const FAR_HOME: f64 = 8.0;
/// The flight home: its speed and its time limits.
const HOME_SPEED: f64 = 3.5;
const HOME_MIN: f64 = 0.35;
const HOME_MAX: f64 = 0.9;
const PROBE_RADIUS: f64 = 0.012;
/// THE ONE-HAND PUMP (item 4): the receiver's drag on the fore-end's rails over its mass, m/s^2 (Coulomb: a pull of
/// the hand harder than this moves the receiver along them; a pump gun hanging level from its fore-end stays shut, one
/// pointing down more than some 25 degrees opens by its weight).
const PUMP_FRICTION: f64 = 2.6;
/// The one-hand rack's recoil spring over the frame's mass: its preload (more than gravity: a pistol hanging from its
/// slide stays home) and its stiffness over the travel, m/s^2 and 1/s^2.
const RACK_PRELOAD: f64 = 12.0;
const RACK_STIFF: f64 = 250.0;
/// After a stroke of the one-hand rack the frame stays home with the hand this long, s: the jerk's way back (the hand
/// stopping its motion forward) ran the frame out of the hand a second time -- two rounds out for one jerk.
const RACK_REARM: f64 = 0.4;
/// A gun's mass from its boxes' volume: their effective density (the Kenshin's 1700 cm3 of boxes ~1 kg, the Ajax's
/// 4100 ~2.5 kg, the Defender's 15200 ~9 kg) and its bounds.
const DENSITY: f64 = 600.0;
/// And from its exact shape's: steel and plastic with hollows (the Unity's 540 cm3 ~1.1 kg, the Ajax's ~2.7).
const SOLID_DENSITY: f64 = 2000.0;
/// A hand it was thrown from faster than this does not touch it until it is clear of it.
const HAND_FREE: f64 = 0.7;
const MASS_MIN: f64 = 0.6;
const MASS_MAX: f64 = 12.0;
const RAY_PRESETS: [&str; 3] = ["Bullet", "Camera", "Sight Blocker"];
const SOFT: [&str; 9] = ["foliage", "grass", "leaf", "leaves", "bush", "plant", "vegetation", "tree", "fabric"];

type R<T> = Result<T, String>;

/// The weapon loose (in the air, lying, flying home): its entity hash, 0 when none.
static LOOSE: AtomicU64 = AtomicU64::new(0);
/// The loose weapon's holster item key (`holster::item_key`), 0 when none: lets holster.rs keep the copy
/// hidden even while the weapon is detached from its hand slot or carried in the off-hand.
static LOOSE_ITEM_KEY: AtomicU64 = AtomicU64::new(0);
/// The hand holding the loose gun now (caught, carried by the other hand, hanging from the slide): 0 left, 1 right, -1
/// none (flying, lying, going home).
static LOOSE_HAND: AtomicI32 = AtomicI32::new(-1);
/// The hand holding the loose gun by its grip (caught, carried), -1 none.
static GRIP_HAND: AtomicI32 = AtomicI32::new(-1);
/// A grip edge this frame taken by a catch (holster.rs leaves it alone), per side.
static CONSUMED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
/// Leaf locks (never acquire another mutex while held) for zero-deadlock visual copy handoff when drawing a
/// secondary weapon while a thrown firearm is still soaring through the air.
static LOOSE_POSE: Mutex<Option<(u64, V3, Q)>> = Mutex::new(None);
struct HandoffCopy(Option<(u64, Handle)>);
// SAFETY: handles are created and consumed strictly on the game's main thread.
unsafe impl Send for HandoffCopy {}
static HANDOFF_COPY: Mutex<HandoffCopy> = Mutex::new(HandoffCopy(None));
struct LooseReal(Option<(u64, WeakHandle, (V3, Q))>);
// SAFETY: handles are created, locked, and dropped strictly on the game's main thread.
unsafe impl Send for LooseReal {}
static LOOSE_REAL: Mutex<LooseReal> = Mutex::new(LooseReal(None));
/// Item key whose flight must be aborted because the player drew another weapon and there was no holster copy
/// to take over visual flight.
static HANDOFF_ABORT_KEY: AtomicU64 = AtomicU64::new(0);

fn record_loose_real(ik: u64, weapon: &Handle, hold: (V3, Q)) {
    HANDOFF_ABORT_KEY.store(0, Relaxed);
    if let Ok(mut g) = LOOSE_REAL.lock() {
        g.0 = Some((ik, WeakHandle::from_handle(weapon), hold));
    }
}
fn take_loose_real(ik: u64) -> Option<(Handle, (V3, Q))> {
    let entry = LOOSE_REAL.lock().ok().and_then(|mut g| {
        if g.0.as_ref().is_some_and(|(k, _, _)| *k == ik) {
            g.0.take()
        } else {
            None
        }
    })?;
    let fw = entry.1.lock();
    (!fw.is_null()).then_some((fw, entry.2))
}

/// The mode (xr_weapon_grip_hold, the overlay's "Hold the gun by the grip"): a gun stays only while the grip is held.
fn grip_hold() -> bool {
    cvr_settings::lc!(xrWeaponGripHold) != 0
}
/// The weapon entity hash that is loose now.
pub(super) fn loose() -> Option<u64> {
    let k = LOOSE.load(Relaxed);
    (k != 0).then_some(k)
}
/// True when `weapon` is the specific `WeaponObject` currently detached and loose (false if no flight, if flight
/// handed off to its independent holster copy, or if a newly drawn sidearm occupies the hand slot!).
pub(super) fn active_is_loose(weapon: &Handle) -> bool {
    if weapon.is_null() {
        return false;
    }
    let ptr = cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.load(Relaxed);
    if ptr != 0 {
        return weapon.instance as usize == ptr;
    }
    let k = LOOSE.load(Relaxed);
    k != 0 && cvr_rig::vrik::xinput::WEAPON_LOOSE.load(Relaxed) && super::belt::entity_hash(weapon) == Some(k)
}
/// Current world pose `(origin, q)` of the flying weapon (for seamless holster copy handoff).
pub(super) fn loose_world_pose() -> Option<(V3, Q)> {
    LOOSE_POSE.lock().ok().and_then(|g| g.map(|(_, p, q)| (p, q)))
}
/// Called by `holster.rs` right before `DrawItemRequest` for a different weapon while a thrown gun is in flight:
/// transfers visual flight to the thrown gun's independent holster copy, immediately clears `WEAPON_LOOSE` /
/// `HAND_EMPTY` so the newly drawn weapon works on frame 0, and returns the real detached `WeaponObject` + its
/// saved hand-local `hold` transform so `holster.rs` can hide it and restore its root transform BEFORE
/// `DrawItemRequest` puts it away (otherwise REDengine reuses the cached entity with world coords in its root
/// localTransform, making the weapon invisible on the next draw!).
pub(super) fn handoff_visual_copy(item_key: u64, copy_ent: Handle) -> Option<(Handle, (V3, Q))> {
    if let Ok(mut g) = HANDOFF_COPY.lock() {
        g.0 = Some((item_key, copy_ent));
    }
    cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(0, Relaxed);
    cvr_rig::vrik::xinput::WEAPON_LOOSE.store(false, Relaxed);
    cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(false, Relaxed);
    cvr_rig::vrik::xinput::HAND_EMPTY.store(false, Relaxed);
    take_loose_real(item_key)
}
/// Called by `holster.rs` right before `DrawItemRequest` for a different weapon when the flying weapon has NO
/// independent holster copy to take over visual flight: marks the flight for abort, clears loose flags, and
/// returns the real detached `WeaponObject` + saved `hold` for synchronous restore before swap.
pub(super) fn abort_visual_for_swap(item_key: u64) -> Option<(Handle, (V3, Q))> {
    HANDOFF_ABORT_KEY.store(item_key, Relaxed);
    cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(0, Relaxed);
    cvr_rig::vrik::xinput::WEAPON_LOOSE.store(false, Relaxed);
    cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(false, Relaxed);
    cvr_rig::vrik::xinput::HAND_EMPTY.store(false, Relaxed);
    take_loose_real(item_key)
}
/// Synchronously restore a detached real `WeaponObject`'s slot attachment and hand-local root transform
/// (does not lock `gun_flight::STATE` or `holster::STATE`).
pub(super) fn restore_real_weapon(weapon: &Handle, pl: &Handle, hold: (V3, Q)) {
    give_back(weapon, pl, hold);
}
/// The loose weapon's holster item key (0 -> None).
pub(super) fn loose_item_key() -> Option<u64> {
    let k = LOOSE_ITEM_KEY.load(Relaxed);
    (k != 0).then_some(k)
}
fn set_loose(key: u64, weapon_ptr: usize) {
    LOOSE.store(key, Relaxed);
    if key == 0 {
        LOOSE_ITEM_KEY.store(0, Relaxed);
        LOOSE_HAND.store(-1, Relaxed);
        GRIP_HAND.store(-1, Relaxed);
        cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
        cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(0, Relaxed);
        cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(false, Relaxed);
        if let Ok(mut g) = LOOSE_POSE.lock() {
            *g = None;
        }
        if let Ok(mut g) = HANDOFF_COPY.lock() {
            g.0 = None;
        }
        if let Ok(mut g) = LOOSE_REAL.lock() {
            g.0 = None;
        }
        HANDOFF_ABORT_KEY.store(0, Relaxed);
    } else {
        cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(weapon_ptr, Relaxed);
    }
    cvr_rig::vrik::xinput::WEAPON_LOOSE.store(key != 0, Relaxed);
}
/// The hand that holds the loose gun now (reload.rs lights the glow on the gun in it).
pub(super) fn held_by() -> Option<usize> {
    usize::try_from(LOOSE_HAND.load(Relaxed)).ok()
}
/// The hand holding the loose gun by its grip (reload.rs and hand_collision.rs take it as the gun's holder).
pub(super) fn grip_held_by() -> Option<usize> {
    usize::try_from(GRIP_HAND.load(Relaxed)).ok()
}
/// This frame's grip edge on `side` was a catch.
pub(super) fn consumed(side: usize) -> bool {
    CONSUMED.get(side).is_some_and(|c| c.load(Relaxed))
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Flying,
    Home { from: (V3, Q), to: (V3, Q), t0: f64, span: f64 },
    /// eased into the hand that caught it; `settled` gives REDengine 1 frame after `set_local(to)` to update
    /// SlotComponent world transforms before reload/slide grabs can bake a `HeldRef` against the settled weapon!
    Caught { side: usize, from: (V3, Q), to: (V3, Q), t0: f64, settled: bool },
    /// in the other hand (CarryLeft): the drawing hand's grip on it takes it over, that hand's grip opening lets it go
    Carried { side: usize },
    /// held by the slide where the hand closed on it (a pistol caught by its top): a sharp pull racks it; the grip
    /// opening lets it go
    Slide { side: usize },
}
struct Flight {
    /// Weakly held so a thrown or handed-off gun never keeps a gameweaponObject alive past engine teardown.
    weapon: WeakHandle,
    key: u64,
    item: [u64; 2],
    body: Body,
    shape: Shape,
    /// the exact shape of its meshes, for the hands (none: a gun the file does not know, the hands pass through it)
    exact: Option<Compound>,
    com: V3,
    /// kg (from its shape's volume)
    mass: f64,
    /// the root's place in the hand slot before it left (its own hold)
    hold: (V3, Q),
    phase: Phase,
    started: f64,
    rest_at: Option<f64>,
    root: Handle,
    family: String,
    rays: u32,
    impacts: u32,
    /// the grip's origin a frame ago (the catch tests the way it went since)
    origin_prev: Option<V3>,
    /// carried in the other hand: its place in that hand's slot, the hand's last position and velocity, and the
    /// one-hand pump's stroke (its start; the end of the last one)
    carry_local: Option<(V3, Q)>,
    /// the pose the gun was caught in (the hand slot's frame) and when: eased onto carry_local over CATCH_EASE
    ease: Option<((V3, Q), f64)>,
    carry_hand: Option<(f64, V3)>,
    carry_vel: V3,
    /// the one-hand rack: how far the frame is out of the hand and how fast it goes along the bore (the world's speed,
    /// not the hand's), the slide's travel
    rack: (f64, f64),
    rack_travel: Option<f64>,
    /// the frame kept home with the hand until then after a stroke (RACK_REARM)
    rack_rest: f64,
    /// true once reload::one_hand_rack was driven non-zero, until a 0.0 home report closes the slide bone
    rack_open: bool,
    /// Slide rearward lock-back offset (m) at the moment `Phase::Slide` seated `carry_local`: keeps the hand glued to
    /// a locked-back slide without snapping the slide bone forward, and shifts the frame cleanly as the slide closes.
    slide_lock_off: f64,
    /// True when `Phase::Slide` was entered via trigger-pinch on the slide (keeps holding on left trigger!).
    slide_by_trigger: bool,
    /// the drawn hand held where the slide grab had it when the gun was handed over to it: its place and turn in the
    /// controller's frame (slide_over)
    pin: Option<(V3, Q)>,
    /// the one-hand pump: the receiver ahead of the fore-end in the hand (0 shut .. the travel open) and its own speed
    /// along the bore; the pump's travel (None: not read yet), post-close cooldown, single-flick open->close cycle
    /// start time, and stiction-moving latch for trigger-held free-slide mode.
    pump: (f64, f64),
    pump_travel: Option<f64>,
    pump_none: bool,
    pump_rest: f64,
    pump_flick_t0: Option<f64>,
    pump_moving: bool,
    /// the hands on it (loose_hands.rs)
    hands: LooseHands,
    /// seconds each hand's index finger still counts as through the trigger guard
    ring: [f64; 2],
    /// and the finger's direction while it is
    ring_axis: [Option<(V3, f64)>; 2],
    /// how often it went round the finger since it was let go of (signed)
    turns: f64,
    /// Independent holster copy entity taking over visual flight when the player draws another weapon mid-flight.
    visual: Option<Handle>,
    /// Per-NPC last impact timestamp (s) so a thrown weapon hits each enemy cleanly once per pass.
    hit_npcs: std::collections::HashMap<u64, f64>,
    /// Timestamp when `Phase::Carried` began (preserves pre-handover swing velocity for 2H rifle throws).
    carried_at: f64,
    /// True when this flight originated from a two-handed hold / handover (suppresses BOTH hands for 600 ms).
    from_two_hand: bool,
    /// True once `give_back` has restored the real `WeaponObject`'s hand-local root transform.
    real_restored: bool,
    /// True once `active_weapon` has actually left this weapon after visual handoff (so the 1-3 frames before
    /// `DrawItemRequest` swaps the other weapon in never falsely trigger a mid-flight "re-drawn" abort).
    handoff_left_hand: bool,
}
#[derive(Default)]
struct State {
    t: f64,
    samples: VecDeque<(f64, V3, Q)>,
    /// Per-hand controller motion history as the runtime measures it (0=left, 1=right), in world axes.
    hand_motion: [VecDeque<(f64, V3, V3, V3)>; 2],
    sample_key: u64,
    grip: [bool; 2],
    grip_peak: [f32; 2],
    /// Re-arm latch after early firm-grip release (`analog <= 0.72` while still `> 0.35`): prevents the next
    /// frame's still-opening analog (`0.60 >= 0.55`) from firing a phantom `edge_closed` re-catch!
    grip_rearm: [bool; 2],
    /// Per-hand post-throw re-catch cooldown timestamp (`s.t < no_catch_until[side]`).
    no_catch_until: [f64; 2],
    /// Last timestamp when two-hand grip was active on the held weapon (catches Left releasing shortly before Right).
    last_two_hand_at: f64,
    /// Known clean hand-local root transform `(pos, rot)` per weapon `item_key`, used as a self-healing guard if a
    /// cached weapon ever re-enters the hand with a detached world-space root transform.
    known_holds: std::collections::HashMap<u64, (V3, Q)>,
    armed: bool,
    armed_key: u64,
    flight: Option<Flight>,
    world: GameWorld,
    owner: usize,
    said: u32,
    /// When the gun was last thrown from a hand (s.t): its path is told for a second and a half after (verbose).
    thrown_at: f64,
    /// a dev throw asked for: (v, w)
    dev_throw: Option<(V3, V3)>,
    dev_catch: Option<usize>,
    /// frames of flight after which framegen's inputs are captured (a dev throw's `cap n`)
    dev_capture: Option<u32>,
    /// per hand: until when a grip closed in the air still catches, and the nearest it came (grip, body)
    catch_until: [f64; 2],
    catch_near: [(f64, f64); 2],
    /// a dev hand-over asked for (the support hand keeps the gun as if the two-hand hold let go of it)
    dev_handover: bool,
    /// a dev catch by the slide
    dev_slide: bool,
    /// its style, forced
    dev_style: Option<String>,
    /// a dev drop over a hand: which, how high, the gun's roll (0 upright, 90 on its side), its spin; or its trigger
    /// guard put on that hand's index finger
    dev_drop: Option<(usize, f64, f64, f64, bool)>,
    /// the held weapon's shape, measured while the hand was still (its parts' places come from the world's transforms,
    /// which are not all of one moment in a swinging hand): the entity, when
    shape: Option<(u64, f64, ShapeOf)>,
}
// SAFETY: the handles are made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn m<T: crate::script_call::Ret>(o: &Handle, name: &str, values: &[Value]) -> R<T> {
    if o.is_null() {
        return Err(format!("{name}: no object"));
    }
    // SAFETY: the caller's live object, held.
    unsafe { method::<T>(o.instance, name, values) }.ok_or_else(|| format!("{name} failed"))
}
fn h(o: &Handle, name: &str, values: &[Value]) -> Handle {
    if o.is_null() {
        return Handle::null();
    }
    // SAFETY: as above.
    unsafe { call_handle(o.instance, name, values) }.unwrap_or_else(Handle::null)
}
fn native<T: crate::script_call::Ret>(name: &str, values: &[Value]) -> Option<T> {
    // SAFETY: one of the plugin's own natives, called as the script VM calls it.
    unsafe { call_native::<T>(name, values) }
}
fn shared(i: i32) -> f32 {
    // SAFETY: the shared block's read.
    unsafe { cvr_rig::vrik::provider::shared_slot(i) }
}
fn cn(s: &str) -> Value {
    Value::U64(CName::hashed(s).0)
}
fn f3(v: [f32; 4]) -> V3 {
    [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])]
}
fn f4(v: [f32; 4]) -> Q {
    [f64::from(v[0]), f64::from(v[1]), f64::from(v[2]), f64::from(v[3])]
}
fn v4(v: V3, w: f32) -> [f32; 4] {
    [v[0] as f32, v[1] as f32, v[2] as f32, w]
}
pub(super) fn world_pose(e: &Handle) -> Option<(V3, Q)> {
    let p = m::<[f32; 4]>(e, "GetWorldPosition", &[]).ok()?;
    let q = m::<[f32; 4]>(e, "GetWorldOrientation", &[]).ok()?;
    Some((f3(p), lb::qnorm(f4(q))))
}
fn active_weapon(pl: &Handle) -> Handle {
    crate::script_call::static_function_for("ScriptedPuppet", "GetActiveWeapon", &[Value::Handle(pl)])
        // SAFETY: a static function (no context).
        .and_then(|f| unsafe { crate::script_call::invoke_handle(core::ptr::null_mut(), f, &[Value::Handle(pl)]) })
        .unwrap_or_else(Handle::null)
}
fn hand_slot(side: usize) -> &'static str {
    if side == 0 {
        "WeaponLeft"
    } else {
        "WeaponRight"
    }
}
fn draw_side() -> usize {
    if super::is_left_handed() {
        0
    } else {
        1
    }
}
pub(super) fn place(e: &Handle, origin: V3, q: Q) -> bool {
    super::reload_core::place_ent(e, origin, q)
}

// ---------------------------------------------------------------- the world the gun meets
#[derive(Default)]
pub(super) struct GameWorld {
    sq: Handle,
    pick: usize,
    floor: Option<f64>,
    feet_pos: Option<V3>,
    feet_has_collider: Option<bool>,
    rays: u32,
}
// SAFETY: main thread only (see State).
unsafe impl Send for GameWorld {}
impl GameWorld {
    /// The world about the player: the rays' system and a fallback floor only when raycasts fail (never over roof drops).
    pub(super) fn about(pl: &Handle) -> GameWorld {
        let feet = m::<[f32; 4]>(pl, "GetWorldPosition", &[]).ok().map(f3);
        GameWorld {
            sq: super::game_system("GetSpatialQueriesSystem"),
            pick: 0,
            floor: feet.map(|f| f[2] - 1.5),
            feet_pos: feet,
            feet_has_collider: None,
            rays: 0,
        }
    }
}
#[repr(C, align(16))]
struct TraceResult([f32; 24]);
fn is_soft(mat: u64) -> bool {
    let m = CName(mat).text().to_lowercase();
    !m.is_empty() && SOFT.iter().any(|s| m.contains(s))
}
impl World for GameWorld {
    fn ray(&mut self, a: V3, b: V3) -> Option<Hit> {
        if self.sq.is_null() {
            return None;
        }
        self.rays += 1;
        let (a4, b4) = (v4(a, 1.0), v4(b, 1.0));
        for n in 0..RAY_PRESETS.len() {
            let i = (self.pick + n) % RAY_PRESETS.len();
            let mut tr = TraceResult([0.0; 24]);
            let hit = m::<bool>(
                &self.sq,
                "SyncRaycastByQueryPreset",
                &[
                    Value::Ptr(a4.as_ptr().cast()),
                    Value::Ptr(b4.as_ptr().cast()),
                    Value::U64(CName::hashed(RAY_PRESETS[i]).0),
                    Value::Out((&mut tr as *mut TraceResult).cast()),
                    Value::Bool(true),
                ],
            );
            if hit == Ok(true) {
                self.pick = i;
                let t = &tr.0;
                let material = u64::from(t[6].to_bits()) | (u64::from(t[7].to_bits()) << 32);
                if is_soft(material) {
                    return None;
                }
                let n = [f64::from(t[3]), f64::from(t[4]), f64::from(t[5])];
                let l = lb::len(n);
                if l < 0.5 {
                    return None;
                }
                return Some(Hit { point: [f64::from(t[0]), f64::from(t[1]), f64::from(t[2])], normal: lb::scale(n, 1.0 / l), material });
            }
        }
        None
    }
    fn floor(&self) -> Option<f64> {
        self.floor
    }
    fn floor_at(&mut self, p: V3) -> Option<f64> {
        let fz = self.floor?;
        if self.sq.is_null() {
            return Some(fz);
        }
        // Only probe when the body is actually descending near the fallback plane (zero overhead during normal flight).
        if p[2] > fz + 2.0 {
            return Some(fz);
        }
        // Probe straight down up to 150 m at the body's (x, y): if real lower ground exists below `fz` (roof/balcony/stairs),
        // there is NO invisible roof-level floor — let the weapon/magazine fall all the way down to real geometry!
        if let Some(hit) = self.ray([p[0], p[1], fz + 0.5], [p[0], p[1], fz - 150.0]) {
            if hit.point[2] < fz - 0.05 {
                return None;
            }
            return Some(fz);
        }
        // No hit within 150 m below (p.x, p.y): check once whether raycasts work under the player's own feet.
        // If the player's feet hit a collider, empty space here is a high skyscraper drop (not broken raycasts) -> no floor!
        let feet_ok = match self.feet_has_collider {
            Some(ok) => ok,
            None => {
                let ok = self
                    .feet_pos
                    .is_some_and(|fp| self.ray([fp[0], fp[1], fp[2] + 0.5], [fp[0], fp[1], fp[2] - 5.0]).is_some());
                self.feet_has_collider = Some(ok);
                ok
            }
        };
        if feet_ok {
            None
        } else {
            Some(fz)
        }
    }
}

// ---------------------------------------------------------------- the throw
/// The release velocity and spin of the grip (the weapon's origin) from its samples (cvr_physhands::throw_velocity:
/// the held gun following the hand no faster than its weight lets the hand move it, the peak of the last PEAK_WINDOW --
/// not the slowing tail as the hand stops to let go).
fn release_motion(samples: &VecDeque<(f64, V3, Q)>, now: f64, hold: &cvr_physhands::throw_velocity::Hold) -> (V3, V3) {
    let s: Vec<(f64, V3, Q)> = samples.iter().copied().collect();
    let (v, w) = cvr_physhands::throw_velocity::release_held(&s, now, PEAK_WINDOW, hold);
    (lb::scale(v, THROW_SCALE), w)
}

/// THE THROW, VR way (`Throwable.velocityBuffer` / `GetPeakVelocity` + `clampHoldingForces`):
/// an ~8-step (`0.09 s`) window of force/torque-clamped hand velocities so single-frame release jitter and earlier
/// wrist flicks never over-launch or kick the gun sideways, while still taking the swing's peak rather than the
/// slowing tail as the grip opens.
const THROW_WINDOW: f64 = 0.09;
/// VR-matched hold force & torque ceilings (N, N*m) and arm stroke reach (m): pistols follow a quick flick cleanly,
/// heavy rifles naturally cap lower, and release jitter spikes cannot inject phantom impulse.
const THROW_MAX_FORCE: f64 = 180.0;
const THROW_MAX_TORQUE: f64 = 10.0;
const THROW_ARM: f64 = 0.55;
/// Maximum angular release rate (rad/s) so finger-opening controller wobble never kicks `Body::from_grip`'s CoM lever sideways.
const THROW_MAX_SPIN: f64 = 12.0;
fn motion(side: usize, spin: bool) -> Option<V3> {
    native::<[f32; 4]>("VRHandMotion", &[Value::Int32(side as i32), Value::Bool(spin)]).filter(|v| v[3] >= 0.5).map(f3)
}
/// Two-handed throw collision suppression duration (600 ms so long rifles clear both hands cleanly).
const TWO_HAND_SUPPRESS_MS: u64 = 600;
const ONE_HAND_SUPPRESS_MS: u64 = 260;
const RECENT_TWO_HAND_WINDOW: f64 = 0.50;
const POST_THROW_NO_CATCH_S: f64 = 0.18;
/// Update grip state with adaptive analog release hysteresis AND re-arm latch so a monotonic opening
/// (`0.95 -> 0.68 -> 0.58 -> 0.30`) never emits a phantom `edge_closed` re-catch while fingers are opening.
fn step_grip(was: bool, peak: &mut f32, rearm: &mut bool, analog: f32) -> (bool, bool, bool) {
    if !was && *rearm {
        if analog <= GRIP_OPEN {
            *rearm = false;
        } else {
            *peak = 0.0;
            return (false, false, false);
        }
    }
    let now = if was {
        *peak = (*peak).max(analog);
        let open_at = if *peak >= GRIP_FIRM_PEAK { GRIP_OPEN_FIRM } else { GRIP_OPEN };
        analog > open_at
    } else if analog >= GRIP_CLOSE {
        *peak = analog;
        true
    } else {
        *peak = 0.0;
        false
    };
    if !now {
        if was && analog > GRIP_OPEN {
            *rearm = true;
        }
        *peak = 0.0;
    }
    (now, now && !was, !now && was)
}
fn grip_value(side: usize) -> f32 {
    cvr_rig::vrik::xinput::grip_analog(side).unwrap_or_else(|| shared(if side == 0 { 155 } else { 49 }))
}
fn clear_hand_motions(s: &mut State) {
    s.hand_motion[0].clear();
    s.hand_motion[1].clear();
}
fn sample_hand_motion(s: &mut State, pl: &Handle, side: usize) {
    let (Some(v), Some(w)) = (motion(side, false), motion(side, true)) else { return };
    let Ok(pq) = m::<[f32; 4]>(pl, "GetWorldOrientation", &[]) else { return };
    let Some(p) = native::<[f32; 4]>("VRHandRawWorld", &[Value::Int32(side as i32)]).filter(|p| p[3] >= 0.5).map(f3) else { return };
    let pq = lb::qnorm(f4(pq));
    let buf = &mut s.hand_motion[side];
    buf.push_back((s.t, lb::qrot(pq, v), lb::qrot(pq, w), p));
    while buf.front().is_some_and(|x| s.t - x.0 > 0.25) || buf.len() > 48 {
        buf.pop_front();
    }
}
/// Peak hand speed (m/s) in the last `THROW_WINDOW` for fast-throw holster guard.
fn recent_hand_speed(s: &State, side: usize) -> f64 {
    s.hand_motion[side]
        .iter()
        .filter(|x| s.t - x.0 <= THROW_WINDOW + 0.04)
        .map(|x| lb::len(x.1))
        .fold(0.0, f64::max)
}
/// Pure VR-matched force/torque-clamped peak throw velocity over `THROW_WINDOW` (0.09 s).
/// Filters raw OpenXR linear/angular velocity through the hand's finite holding force & torque (so single-frame
/// release wobble cannot spike or deflect a gentle toss), omits duplicate controller-to-origin lever amplification
/// (since `Body::from_grip` already applies `cross(w, R * com)`), and gently damps release spin on low-speed tosses.
fn compute_vr_throw_window(samples: &[(f64, V3, V3, V3)], now: f64, mass: f64, window: f64) -> Option<(V3, V3)> {
    if samples.is_empty() {
        return None;
    }
    let m = mass.max(0.25);
    // Approximate effective inertia about the grip for torque clamping (~0.015 kg*m^2 pistol .. ~0.18 kg*m^2 rifle).
    let i_eff = (0.012 * m * m).clamp(0.010, 0.25);
    let mut filtered: Vec<(f64, V3, V3)> = Vec::with_capacity(samples.len());
    let (mut vf, mut wf) = (samples[0].1, samples[0].2);
    filtered.push((samples[0].0, vf, wf));
    for pair in samples.windows(2) {
        let dt = (pair[1].0 - pair[0].0).clamp(0.001, 0.05);
        let dv = lb::sub(pair[1].1, vf);
        let dvl = lb::len(dv);
        let cap_v = (THROW_MAX_FORCE / m) * dt;
        vf = lb::add(vf, if dvl > cap_v && dvl > 1e-9 { lb::scale(dv, cap_v / dvl) } else { dv });

        let dw = lb::sub(pair[1].2, wf);
        let dwl = lb::len(dw);
        let cap_w = (THROW_MAX_TORQUE / i_eff) * dt;
        wf = lb::add(wf, if dwl > cap_w && dwl > 1e-9 { lb::scale(dw, cap_w / dwl) } else { dw });
        filtered.push((pair[1].0, vf, wf));
    }
    let recent: Vec<usize> = (0..filtered.len()).filter(|&i| now - filtered[i].0 <= window + 1e-6).collect();
    let &peak = recent.iter().max_by(|&&a, &&b| lb::len(filtered[a].1).total_cmp(&lb::len(filtered[b].1)))?;
    let (lo, hi) = (peak.saturating_sub(1), (peak + 1).min(filtered.len() - 1));
    let n = (hi - lo + 1) as f64;
    let (mut v, mut w) = ([0.0; 3], [0.0; 3]);
    for x in &filtered[lo..=hi] {
        (v, w) = (lb::add(v, x.1), lb::add(w, x.2));
    }
    let (mut v, mut w) = (lb::scale(v, 1.0 / n), lb::scale(w, 1.0 / n));
    let speed = lb::len(v);
    let most = (2.0 * THROW_MAX_FORCE / m * THROW_ARM).sqrt();
    if speed > most && speed > 1e-6 {
        v = lb::scale(v, most / speed);
    }
    // Gentle tosses (< 2.5 m/s) damp controller-release wrist jitter so straight-up tosses don't drift sideways via CoM lever.
    let toss_spin_scale = 0.55 + 0.35 * ((speed - 1.0) / 3.0).clamp(0.0, 1.0);
    w = lb::scale(w, toss_spin_scale);
    let wl = lb::len(w);
    if wl > THROW_MAX_SPIN {
        w = lb::scale(w, THROW_MAX_SPIN / wl);
    }
    Some((v, w))
}
fn compute_vr_throw(samples: &[(f64, V3, V3, V3)], now: f64, mass: f64) -> Option<(V3, V3)> {
    compute_vr_throw_window(samples, now, mass, THROW_WINDOW)
}
fn throw_from_hand(s: &State, pl: &Handle, side: usize, two_handed: bool, mass: f64) -> Option<(V3, V3)> {
    let h_main: Vec<(f64, V3, V3, V3)> = s.hand_motion[side].iter().copied().collect();
    let mut best = compute_vr_throw(&h_main, s.t, mass);
    if two_handed {
        let h_other: Vec<(f64, V3, V3, V3)> = s.hand_motion[1 - side].iter().copied().collect();
        // Wider 0.22 s window on the earlier-released hand bridges staggered 2H rifle releases without a dead zone!
        if let Some(other) = compute_vr_throw_window(&h_other, s.t, mass, 0.22) {
            if best.is_none_or(|b| lb::len(other.0) > lb::len(b.0)) {
                best = Some(other);
            }
        }
    }
    let (mut v, mut w) = best?;
    let mut speed = lb::len(v);
    let hold_model = cvr_physhands::throw_velocity::Hold::new(mass, [[1e-3, 0.0, 0.0], [0.0, 1e-3, 0.0], [0.0, 0.0, 1e-3]], [0.0; 3]);
    let (old, old_w) = release_motion(&s.samples, s.t, &hold_model);
    let old_speed = lb::len(old);
    if speed < 0.35 && old_speed > speed + 0.35 {
        // Staggered release or tracker velocity dropout while the weapon body itself is moving fast:
        // preserve the weapon's real momentum instead of dropping it at 0 m/s.
        let most = (2.0 * THROW_MAX_FORCE / mass.max(0.25) * THROW_ARM).sqrt();
        v = if old_speed > most && old_speed > 1e-6 { lb::scale(old, most / old_speed) } else { old };
        w = old_w;
        speed = lb::len(v);
    } else if let Ok(pv) = m::<[f32; 4]>(pl, "GetVelocity", &[]) {
        v = lb::add(v, f3(pv));
    }
    let last = h_main.last().map_or([0.0; 3], |x| x.1);
    log!(
        "[GunFlight] throw from hand (2H={two_handed}): {:.2} m/s ({:.2} {:.2} {:.2}), spin {:.1} rad/s; hand at release {:.2} m/s; gun path {:.2} m/s\n",
        speed,
        v[0],
        v[1],
        v[2],
        lb::len(w),
        lb::len(last),
        old_speed
    );
    Some((v, w))
}
type ShapeOf = (Shape, V3, String, f64, Option<Compound>);
/// The held weapon's shape, as it was measured while the hand was still (now, when it never was).
fn held_shape(s: &State, weapon: &Handle) -> Option<ShapeOf> {
    let key = super::belt::entity_hash(weapon)?;
    match &s.shape {
        Some((k, _, sh)) if *k == key => Some(sh.clone()),
        _ => shape_of(weapon),
    }
}
/// Measured again now and then while the hand holds it still (a sight or a magazine may have come or gone).
fn note_shape(s: &mut State, weapon: &Handle, key: u64) {
    let due = s.shape.as_ref().is_none_or(|(k, at, _)| *k != key || s.t - at > 1.0);
    let still = match (s.samples.front(), s.samples.back()) {
        (Some(a), Some(b)) if b.0 - a.0 > 0.08 => lb::len(lb::sub(b.1, a.1)) < 0.15 * (b.0 - a.0),
        _ => false,
    };
    if due && still {
        if let Some(sh) = shape_of_nonblocking(weapon) {
            s.shape = Some((key, s.t, sh));
        }
    }
}
fn shape_of_nonblocking(weapon: &Handle) -> Option<ShapeOf> {
    let compound = match super::loose_hands::exact_shape_without_nonblocking(weapon, None) {
        super::loose_hands::ExactShapePoll::Pending => return None,
        super::loose_hands::ExactShapePoll::Ready(c) => c,
    };
    shape_from_compound(weapon, compound)
}
fn shape_of(weapon: &Handle) -> Option<ShapeOf> {
    shape_from_compound(weapon, exact_shape(weapon))
}
fn shape_from_compound(weapon: &Handle, compound: Option<cvr_physhands::part_shape::Compound>) -> Option<ShapeOf> {
    if let Some(c) = compound {
        if let (Some((shape, com)), Some((vol, ..)), Some((_, family))) = (Shape::from_compound(&c, 0.004), c.mass(), super::hand_collision::weapon_parts(weapon)) {
            let mass = (vol * SOLID_DENSITY).clamp(MASS_MIN, MASS_MAX);
            return Some((shape, com, family, mass, Some(c)));
        }
    }
    let (parts, family) = super::hand_collision::weapon_parts(weapon)?;
    let boxes: Vec<[f64; 6]> = parts.iter().map(|b| b.map(f64::from)).collect();
    let (shape, com) = Shape::from_boxes(&boxes, PROBE_RADIUS)?;
    let volume: f64 = boxes.iter().map(|b| (b[1] - b[0]).abs() * (b[3] - b[2]).abs() * (b[5] - b[4]).abs()).sum();
    let mass = (volume * DENSITY).clamp(MASS_MIN, MASS_MAX);
    Some((shape, com, family, mass, None))
}
fn part_hands(f: &mut Flight, free: [Free; 2]) {
    f.hands.part(free);
    f.turns = 0.0;
    f.body.asleep = None;
}
fn part_hands_for(f: &mut Flight, free: [Free; 2], free_min: f64) {
    f.hands.part_for(free, free_min);
    f.turns = 0.0;
    f.body.asleep = None;
}
/// Development: the loose gun put over a hand, at rest, its middle `high` above the palm's, the barrel along the fingers
/// (or, `guard`, its trigger guard's middle on the index finger's middle segment, the finger through it).
fn dev_drop(f: &mut Flight, h: &cvr_rig::vrik::hand_shape::Hand, high: f64, roll: f64, spin: f64, guard: bool) {
    // what it lay on and its lying down there forgotten (else they pull it back)
    f.body.place(f.body.p, f.body.q);
    let (a, b) = (h.bones.joint[0][1].0, h.bones.joint[0][2].0);
    let along = if guard { lb::sub(b, a) } else { lb::sub(h.bones.joint[1][0].0, h.bones.wrist.0) };
    let up = [0.0, 0.0, 1.0];
    let flat = lb::sub(along, lb::scale(up, lb::dot(along, up)));
    let flat = lb::scale(flat, 1.0 / lb::len(flat).max(1e-6));
    if guard {
        // the gun's x along the finger, its top up
        let x = lb::scale(along, 1.0 / lb::len(along).max(1e-6));
        let y = lb::cross(up, x);
        let y = lb::scale(y, 1.0 / lb::len(y).max(1e-6));
        f.body.q = lb::from_axes(x, y, lb::cross(x, y));
        let mid = lb::scale(lb::add(a, b), 0.5);
        f.body.p = lb::add(mid, lb::qrot(f.body.q, lb::sub(f.com, [0.0, 0.082, -0.012])));
        let w = lb::scale(x, spin);
        f.body.v = lb::cross(w, lb::sub(f.body.p, mid));
        f.body.l = lb::mat_vec(&lb::to_world(f.body.q, &f.shape.inertia), w);
    } else {
        let q0 = lb::from_axes(lb::cross(flat, up), flat, up);
        let r = roll.to_radians() * 0.5;
        f.body.q = lb::qnorm(lb::qmul(q0, [0.0, r.sin(), 0.0, r.cos()]));
        let palm = lb::add(h.bones.wrist.0, lb::scale(along, 0.7));
        f.body.p = lb::add(palm, [0.0, 0.0, high]);
        f.body.v = [0.0; 3];
        f.body.l = lb::mat_vec(&lb::to_world(f.body.q, &f.shape.inertia), lb::scale(flat, spin));
    }
    part_hands(f, [Free::Nothing; 2]);
    f.origin_prev = None;
}
/// A hand's index finger is through a hole of the gun -- its trigger guard: where the finger crosses the gun's middle
/// plane (the guard stands in it) there is gun all round, in that plane, within a guard's length. Where it is, the
/// finger's direction there.
fn ringed(exact: &Compound, h: &cvr_rig::vrik::hand_shape::Hand, skin: &cvr_physhands::hand_skin::HandSkin, p: V3, q: Q, com: V3) -> Option<(V3, f64)> {
    // a guard is some 55 x 30 mm: from a finger at one end of it the other is that far
    const REACH: f64 = 0.066;
    let iq = lb::qconj(q);
    let at = |x: V3| lb::add(lb::qrot(iq, lb::sub(x, p)), com);
    let j = &h.bones.joint[0];
    let tip = lb::add(j[2].0, lb::qrot(j[2].1, skin.tip[0].map(f64::from)));
    let pts = [at(j[0].0), at(j[1].0), at(j[2].0), at(tip)];
    for (s, w) in pts.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        if a[0] * b[0] > 0.0 {
            continue;
        }
        let t = a[0] / (a[0] - b[0] + if a[0] == b[0] { 1e-9 } else { 0.0 });
        let c = lb::add(a, lb::scale(lb::sub(b, a), t.clamp(0.0, 1.0)));
        if exact.nearest(c.map(|v| v as f32), 0.03).is_none_or(|n| n.2 < -0.003) {
            continue;
        }
        let around = (0..12)
            .filter(|i| {
                let g = f64::from(*i) * std::f64::consts::PI / 6.0;
                let d = [0.0, g.cos(), g.sin()];
                // marched out to the gun by its distance
                let mut r = 0.0;
                while r < REACH {
                    match exact.nearest(lb::add(c, lb::scale(d, r)).map(|v| v as f32), 0.02) {
                        Some(n) if n.2 < 0.0012 => return true,
                        Some(n) => r += f64::from(n.2).max(0.0015),
                        None => r += 0.02,
                    }
                }
                false
            })
            .count();
        if around >= 12 {
            let ends = [j[0].0, j[1].0, j[2].0, tip];
            let x = lb::sub(ends[s + 1], ends[s]);
            // how far up the finger: the segments before this one and its share of this one
            let up: f64 = (0..s).map(|k| lb::len(lb::sub(ends[k + 1], ends[k]))).sum::<f64>() + t.clamp(0.0, 1.0) * lb::len(x);
            return Some((lb::scale(x, 1.0 / lb::len(x).max(1e-6)), up));
        }
    }
    None
}
fn note_ringed(f: &mut Flight, p: V3, q: Q) {
    let Some(exact) = f.exact.as_ref() else { return };
    for side in 0..2 {
        // Never engage trigger-guard finger ring on a hand that holds the gun OR is collision-suppressed after a throw.
        if f.hands.free[side] != Free::Nothing {
            f.ring[side] = 0.0;
            f.ring_axis[side] = None;
            cvr_rig::vrik::xinput::FINGER_RINGED[side].store(false, Relaxed);
            continue;
        }
        let holds = match f.phase {
            Phase::Slide { side: s } | Phase::Carried { side: s } | Phase::Caught { side: s, .. } => s == side,
            Phase::Home { .. } => true,
            Phase::Flying => false,
        };
        let on = if holds { None } else { cvr_rig::vrik::hand_shape::drawn(side).and_then(|h| ringed(exact, &h, cvr_rig::vrik::hand_shape::skin(side), p, q, f.com)) };
        // it comes out of it a moment late: a guard passing the tip does not open the hand
        if on.is_some() {
            f.ring[side] = 0.15;
        } else if f.ring_axis[side].is_some() && f.ring[side] <= 0.0 && f.hands.free[side] == Free::Nothing {
            // out of it: the curled fingers open again, and do not strike the gun with that
            f.hands.free[side] = Free::Fingers;
        }
        f.ring_axis[side] = on.or(f.ring_axis[side].filter(|_| f.ring[side] > 0.0));
        cvr_rig::vrik::xinput::FINGER_RINGED[side].store(f.ring[side] > 0.0, Relaxed);
    }
}
fn root_local(weapon: &Handle) -> (Handle, Option<(V3, Q)>) {
    let root = super::holster::root_of(weapon);
    if root.is_null() {
        return (root, None);
    }
    let p = m::<[f32; 4]>(&root, "GetLocalPosition", &[]).ok().map(f3);
    let q = m::<[f32; 4]>(&root, "GetLocalOrientation", &[]).ok().map(f4);
    let local = p.zip(q).map(|(p, q)| (p, lb::qnorm(q)));
    (root, local)
}
pub(super) fn set_local(root: &Handle, p: V3, q: Q) -> bool {
    let (pv, qv) = (v4(p, 1.0), [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
    m::<()>(root, "SetLocalTransform", &[Value::Ptr(pv.as_ptr().cast()), Value::Ptr(qv.as_ptr().cast())]).is_ok()
}
pub(super) fn slot_component(pl: &Handle) -> Handle {
    h(pl, "FindComponentByName", &[cn("ItemAttachmentSlots")])
}
/// The weapon made the child of a hand slot where it is now: out of whatever carries it first (the engine attaches
/// only a root with no parent), then onto the slot (both keep the world pose).
pub(super) fn attach_to_hand(weapon: &Handle, slots: &Handle, side: usize) -> bool {
    if slots.is_null() {
        return false;
    }
    native::<bool>("VRDetachFromSlot", &[Value::Handle(weapon)]);
    native::<bool>("VRAttachToSlot", &[Value::Handle(weapon), Value::Handle(slots), cn(hand_slot(side))]) == Some(true)
}

/// The weapon given back to the engine as the engine keeps it: the child of the slot it is the item of (of none, when
/// the game has put it away meanwhile), its root at its own place there.
///
/// The engine draws and puts away without touching the root's local transform (sub_1407E250C attaches and
/// sub_141125750 detaches with their keep-the-world flag 0): it relies on the weapon's own place in the hand staying in
/// it. The flight's detach (flag 1) and its placing write the world's transform there instead. Left so, the next draw
/// hung the gun at its world coordinates off the hand -- the fingers closed on nothing, the gun two kilometres away --
/// and the next flight took that for its hold.
fn give_back(weapon: &Handle, pl: &Handle, hold: (V3, Q)) -> bool {
    let side = draw_side();
    let slot = red4ext_abi::tweakdbid::from_name(&format!("AttachmentSlots.{}", hand_slot(side)));
    let item = h(&super::belt::transactions(), "GetItemInSlot", &[Value::Handle(pl), Value::U64(slot)]);
    let out = native::<bool>("VRDetachFromSlot", &[Value::Handle(weapon)]) == Some(true);
    let held = item.instance == weapon.instance;
    let on = !held || attach_to_hand(weapon, &slot_component(pl), side);
    let (root, _) = root_local(weapon);
    let ok = out && on && !root.is_null() && set_local(&root, hold.0, hold.1);
    if !ok {
        log!("[GunFlight] the weapon could not be given back to the hand's slot as it was (out {out}, on {on})\n");
    }
    ok
}
/// Pure check for whether a held weapon's root local position looks corrupted with world coordinates
/// (a detached flight transform left behind when REDengine reused a cached weapon entity).
fn root_local_corrupted(local_pos: V3, known_hold: (V3, Q)) -> bool {
    lb::len(local_pos) > 0.5 && lb::len(known_hold.0) <= 0.5
}

fn is_handgun_family(family: &str) -> bool {
    family.starts_with("w_handgun") || family.starts_with("w_revolver") || family.contains("senkoh")
}
fn is_pistol_slide_family(family: &str) -> bool {
    family.starts_with("w_handgun") || family == "w_revolver__techtronika_metel"
}
fn pre_detect_ringed(exact: Option<&Compound>, p: V3, q: Q, com: V3) -> [Option<(V3, f64)>; 2] {
    let Some(exact) = exact else { return [None; 2] };
    [0, 1].map(|side| cvr_rig::vrik::hand_shape::drawn(side).and_then(|h| ringed(exact, &h, cvr_rig::vrik::hand_shape::skin(side), p, q, com)))
}

fn launch(s: &mut State, pl: &Handle, weapon: &Handle, given: Option<(V3, V3)>, opened: [bool; 2]) -> bool {
    s.thrown_at = s.t;
    let Some(key) = super::belt::entity_hash(weapon) else { return false };
    let Some((origin, q)) = world_pose(weapon) else { return false };
    let Some((shape, com, family, mass, exact)) = held_shape(s, weapon) else {
        log!("[GunFlight] no shape for the weapon -- it stays in the hand\n");
        return false;
    };
    let item = m::<[u64; 2]>(weapon, "GetItemID", &[]).unwrap_or([0, 0]);
    let (root, local) = root_local(weapon);
    let hold = local.unwrap_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    let toss_side = draw_side();
    let is_handgun = is_handgun_family(&family);
    // Pointing an off-hand index finger into a pistol trigger guard requires holding grip on the off-hand (`gestures.rs`),
    // so NEVER classify `s.grip[1 - toss_side]` alone as a 600 ms two-handed rifle throw on handguns!
    let active_2h = native::<bool>("GetVRTwoHandActive", &[]) == Some(true) || (s.t - s.last_two_hand_at) < RECENT_TWO_HAND_WINDOW;
    let two_handed = if is_handgun {
        active_2h || opened[1 - toss_side]
    } else {
        true
    };
    let hold_model = cvr_physhands::throw_velocity::Hold::new(mass, shape.inertia, com);
    let (v, w) = given
        .or_else(|| throw_from_hand(s, pl, toss_side, two_handed, mass))
        .unwrap_or_else(|| release_motion(&s.samples, s.t, &hold_model));
    let speed = lb::len(v);
    let prm = Params::default();
    let body = Body::from_grip(origin, q, v, w, com, &shape, &prm);
    // Pre-detect if either hand's index finger is ALREADY threaded inside the pistol trigger guard for a finger-spin!
    let pre_ring = if is_handgun { pre_detect_ringed(exact.as_ref(), body.p, body.q, com) } else { [None; 2] };
    let ringed_hand = [0, 1].map(|side| pre_ring[side].is_some() && (side != toss_side || speed < HAND_FREE));
    let any_ringed = ringed_hand[0] || ringed_hand[1];
    let suppress_2h = if is_handgun { two_handed && speed >= HAND_FREE && !any_ringed } else { true };
    if native::<bool>("VRDetachFromSlot", &[Value::Handle(weapon)]) != Some(true) {
        log!("[GunFlight] the engine kept the weapon on its slot -- it stays in the hand\n");
        return false;
    }
    // Clear physics-thread held shape immediately so PhysX never collides on frame 0 before hand_collision::tick runs.
    cvr_rig::vrik::physhands::held_shape::clear();
    place(weapon, origin, q);
    s.world = GameWorld::about(pl);
    log!(
        "[GunFlight] let go (2H={suppress_2h}, ring={ringed_hand:?}): {family} ({mass:.1} kg), v ({:.2} {:.2} {:.2}) {:.2} m/s, w ({:.1} {:.1} {:.1}) {:.1} rad/s, centre of mass ({:.3} {:.3} {:.3}), hold ({:.3} {:.3} {:.3}), {} probes, {} exact parts\n",
        v[0], v[1], v[2], speed, w[0], w[1], w[2], lb::len(w), com[0], com[1], com[2], hold.0[0], hold.0[1], hold.0[2], shape.probes.len(), exact.as_ref().map_or(0, |c| c.parts.len())
    );
    s.flight = Some(Flight { weapon: WeakHandle::from_handle(weapon), key, item, body, shape, com, mass, hold, phase: Phase::Flying, started: s.t, rest_at: None, root, family, rays: 0, impacts: 0, origin_prev: None, carry_local: None, ease: None, carry_hand: None, carry_vel: [0.0; 3], rack: (0.0, 0.0), rack_travel: None, rack_rest: 0.0, rack_open: false, slide_lock_off: 0.0, slide_by_trigger: false, pin: None, pump: (0.0, 0.0), pump_travel: None, pump_none: false, pump_rest: 0.0, pump_flick_t0: None, pump_moving: false, exact, hands: LooseHands::default(), ring: [0.0; 2], ring_axis: [None; 2], turns: 0.0, visual: None, hit_npcs: std::collections::HashMap::new(), carried_at: 0.0, from_two_hand: suppress_2h, real_restored: false, handoff_left_hand: false });
    if let Some(f) = s.flight.as_mut() {
        if suppress_2h {
            // Suppress BOTH hands for 600 ms so a thrown rifle clears both palms/forearms without snagging!
            part_hands_for(f, [Free::All; 2], super::loose_hands::FREE_MIN_TWO_HAND);
            cvr_rig::vrik::physhands::body::suppress_hand_collision(0, TWO_HAND_SUPPRESS_MS);
            cvr_rig::vrik::physhands::body::suppress_hand_collision(1, TWO_HAND_SUPPRESS_MS);
            s.no_catch_until = [s.t + POST_THROW_NO_CATCH_S; 2];
        } else {
            let mut free = [Free::Nothing; 2];
            if !ringed_hand[toss_side] {
                free[toss_side] = Free::All;
                cvr_rig::vrik::physhands::body::suppress_hand_collision(toss_side, ONE_HAND_SUPPRESS_MS);
                s.no_catch_until[toss_side] = s.t + POST_THROW_NO_CATCH_S;
            }
            part_hands(f, free);
        }
        for side in 0..2 {
            if ringed_hand[side] {
                f.ring[side] = 0.15;
                f.ring_axis[side] = pre_ring[side];
                cvr_rig::vrik::xinput::FINGER_RINGED[side].store(true, Relaxed);
            } else {
                f.ring[side] = 0.0;
                f.ring_axis[side] = None;
                cvr_rig::vrik::xinput::FINGER_RINGED[side].store(false, Relaxed);
            }
        }
    }
    s.catch_until = [0.0; 2];
    let ik = super::holster::item_key(&item);
    if lb::len(hold.0) <= 0.5 {
        s.known_holds.insert(ik, hold);
    }
    LOOSE_ITEM_KEY.store(ik, Relaxed);
    if let Ok(mut g) = LOOSE_POSE.lock() {
        *g = Some((ik, origin, q));
    }
    record_loose_real(ik, weapon, hold);
    set_loose(key, weapon.instance as usize);
    s.samples.clear();
    clear_hand_motions(s);
    s.armed = false;
    true
}

/// THE SUPPORT HAND KEEPS IT (item 4): the drawing hand lets go while the other holds the gun's fore-end (the two-hand
/// hold) -- the gun is made that hand's slot's child where it is (VRAttachToSlot keeps the world pose), so it stays
/// put in the support hand: no jump, no flight. The drawing hand's grip near it takes it back; the support hand's
/// grip opening throws it from there.
fn hand_over(s: &mut State, weapon: &Handle, to: usize) -> bool {
    let pl = super::belt::player();
    let Some(key) = super::belt::entity_hash(weapon) else { return false };
    let Some((origin, q)) = world_pose(weapon) else { return false };
    let Some((shape, com, family, mass, exact)) = held_shape(s, weapon) else { return false };
    let item = m::<[u64; 2]>(weapon, "GetItemID", &[]).unwrap_or([0, 0]);
    let (_, local) = root_local(weapon);
    let hold = local.unwrap_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    let slots = slot_component(&pl);
    if !attach_to_hand(weapon, &slots, to) {
        log!("[GunFlight] hand-over refused (attach)\n");
        give_back(weapon, &pl, hold);
        return false;
    }
    let (root, carried_at) = root_local(weapon);
    let prm = Params::default();
    let body = Body::from_grip(origin, q, [0.0; 3], [0.0; 3], com, &shape, &prm);
    cvr_rig::vrik::two_hand::CARRY_NO_BLEND.store(false, Relaxed);
    cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(true, Relaxed);
    cvr_rig::vrik::two_hand::REENGAGE_TWO_HAND.store(false, Relaxed);
    native::<()>("SetVRCarryLeft", &[Value::Int32(1)]);
    log!("[GunFlight] {family}: the drawing hand let go, the support hand keeps it\n");
    s.flight = Some(Flight { weapon: WeakHandle::from_handle(weapon), key, item, body, shape, com, mass, hold, phase: Phase::Carried { side: to }, started: s.t, rest_at: None, root, family, rays: 0, impacts: 0, origin_prev: None, carry_local: None, ease: None, carry_hand: None, carry_vel: [0.0; 3], rack: (0.0, 0.0), rack_travel: None, rack_rest: 0.0, rack_open: false, slide_lock_off: 0.0, slide_by_trigger: false, pin: None, pump: (0.0, 0.0), pump_travel: None, pump_none: false, pump_rest: 0.0, pump_flick_t0: None, pump_moving: false, exact, hands: LooseHands::default(), ring: [0.0; 2], ring_axis: [None; 2], turns: 0.0, visual: None, hit_npcs: std::collections::HashMap::new(), carried_at: s.t, from_two_hand: true, real_restored: false, handoff_left_hand: false });
    if let Some(f) = s.flight.as_mut() {
        f.carry_local = carried_at;
    }
    // Suppress releasing drawing hand so it doesn't collide with the grip/stock or snatch the rifle back immediately.
    let ds = draw_side();
    cvr_rig::vrik::physhands::body::suppress_hand_collision(ds, TWO_HAND_SUPPRESS_MS);
    s.no_catch_until[ds] = s.t + POST_THROW_NO_CATCH_S;
    let ik = super::holster::item_key(&item);
    if lb::len(hold.0) <= 0.5 {
        s.known_holds.insert(ik, hold);
    }
    LOOSE_ITEM_KEY.store(ik, Relaxed);
    record_loose_real(ik, weapon, hold);
    set_loose(key, weapon.instance as usize);
    // Publish holder/loose hand synchronously on Frame 0 so `reload::tick` immediately sees `grip_held_by() == Some(to)`
    // instead of running `release_for_loose` for 1 frame!
    LOOSE_HAND.store(to as i32, Relaxed);
    GRIP_HAND.store(to as i32, Relaxed);
    cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(true, Relaxed);
    cvr_rig::vrik::xinput::HAND_EMPTY.store(true, Relaxed);
    // Keep pre-handover `samples` and `hand_motion` intact so releasing right-then-left during a 2H rifle throw
    // preserves the full two-handed swing velocity instead of dropping the rifle at zero speed!
    s.armed = false;
    true
}

/// THE OTHER HAND ON THE SLIDE KEEPS IT: the drawing hand lets go while the other holds the pistol's slide (the reload's
/// own rack grab) -- that hand takes the gun by the slide where it holds it, as a pistol caught by its top
/// (Phase::Slide): it hangs from the slide, a sharp pull racks it, the drawing hand's grip takes it back, that hand's
/// grip opening lets it go. The reload's grab ends as a let-go of the slide. Before, the gun fell from both hands.
fn slide_over(s: &mut State, pl: &Handle, weapon: &Handle, to: usize) -> bool {
    if !super::reload::slide_held_by(weapon, to) {
        return false;
    }
    let Some(key) = super::belt::entity_hash(weapon) else { return false };
    let Some((origin, q)) = world_pose(weapon) else { return false };
    let Some((shape, com, family, mass, exact)) = held_shape(s, weapon) else { return false };
    if !is_pistol_slide_family(&family) {
        return false;
    }
    let item = m::<[u64; 2]>(weapon, "GetItemID", &[]).unwrap_or([0, 0]);
    let (_, local) = root_local(weapon);
    let hold = local.unwrap_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    let by_trigger = super::reload::slide_held_by_trigger(weapon, to);
    let (_raw_pin, cur_back) = super::reload::slide_hand_over(weapon, to);
    // Compute calibrated slide grip in `to`'s hand slot at the live `cur_back` offset (preserving lock-back / partial rack!)
    // so the pistol eases cleanly onto the controller's true slide pose instead of freezing a lagged/twisted `f.pin`.
    let met = hand_in_gun(to, origin, q);
    let span = slide_span(weapon);
    let cal_grip = met.and_then(|m| super::reload::slide_grip_at(weapon, to, m, span, cur_back));
    if !attach_to_hand(weapon, &slot_component(pl), to) {
        log!("[GunFlight] the slide hand-over refused (attach)\n");
        give_back(weapon, pl, hold);
        return false;
    }
    let (root, carried_at) = root_local(weapon);
    let Some(carried_at) = carried_at else {
        give_back(weapon, pl, hold);
        return false;
    };
    let prm = Params::default();
    let body = Body::from_grip(origin, q, [0.0; 3], [0.0; 3], com, &shape, &prm);
    let to_local = match (&cal_grip, super::reload_mag::wrist_to_slot(to, false)) {
        (Some(g), Some((r, e))) => {
            let iq = lb::qconj(g.q);
            let gun_in_hand = (lb::scale(lb::qrot(iq, g.p), -1.0), iq);
            let ie = lb::qconj(e);
            (lb::qrot(ie, lb::sub(gun_in_hand.0, r)), lb::qnorm(lb::qmul(ie, gun_in_hand.1)))
        }
        _ => carried_at,
    };
    // Release reload's 2H wrist stop cleanly so `to` tracks the player's actual controller while `ease` brings the gun home.
    super::reload_core::stop_model(to, false, [0.0; 3]);
    super::reload_core::stop_rot(to, 0, [0.0, 0.0, 0.0, 1.0]);
    cvr_rig::vrik::arm::set_rel_stop(to, None);
    native::<()>("SetVRReloadOwnedHand", &[Value::Int32(-1)]);
    if let Some(g) = &cal_grip {
        super::reload::slide_fingers(to, Some(g.pose.as_str()));
    }
    let still_locked = super::reload::slide_lock_offset(weapon) > 0.0;
    s.flight = Some(Flight { weapon: WeakHandle::from_handle(weapon), key, item, body, shape, com, mass, hold, phase: Phase::Slide { side: to }, started: s.t, rest_at: None, root, family, rays: 0, impacts: 0, origin_prev: None, carry_local: Some(to_local), ease: Some((carried_at, s.t)), carry_hand: None, carry_vel: [0.0; 3], rack: (cur_back, 0.0), rack_travel: None, rack_rest: 0.0, rack_open: cur_back > 0.0005 && !still_locked, slide_lock_off: cur_back, slide_by_trigger: by_trigger, pin: None, pump: (0.0, 0.0), pump_travel: None, pump_none: false, pump_rest: 0.0, pump_flick_t0: None, pump_moving: false, exact, hands: LooseHands::default(), ring: [0.0; 2], ring_axis: [None; 2], turns: 0.0, visual: None, hit_npcs: std::collections::HashMap::new(), carried_at: s.t, from_two_hand: false, real_restored: false, handoff_left_hand: false });
    if to != draw_side() {
        cvr_rig::vrik::two_hand::CARRY_NO_BLEND.store(true, Relaxed);
        native::<()>("SetVRCarryLeft", &[Value::Int32(1)]);
    }
    let ik = super::holster::item_key(&item);
    if lb::len(hold.0) <= 0.5 {
        s.known_holds.insert(ik, hold);
    }
    LOOSE_ITEM_KEY.store(ik, Relaxed);
    record_loose_real(ik, weapon, hold);
    set_loose(key, weapon.instance as usize);
    s.samples.clear();
    s.armed = false;
    log!("[GunFlight] the drawing hand let go, the {} hand keeps it by the slide (back={:.0} mm, locked={still_locked})\n", if to == 0 { "left" } else { "right" }, 1000.0 * cur_back);
    true
}

/// A pin of the drawn hand at `p` (model space), turned `q` (none: the hand's own turn), as an offset in the controller's
/// frame: kept so, the hand moves with the controller and stays where the pin had it on the gun.
fn pin_offset(side: usize, p: V3, q: Option<Q>) -> Option<(V3, Q)> {
    let rp = native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side as i32)]).filter(|p| p[3] >= 0.5).map(f3)?;
    let rq = lb::qnorm(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4)?);
    let iq = lb::qconj(rq);
    Some((lb::qrot(iq, lb::sub(p, rp)), lb::qnorm(lb::qmul(iq, q.unwrap_or(rq)))))
}
/// The pin written, the wrist claimed as the reload claims the one it glues to a part (shared [162]): hand_collision.rs
/// clears a stop on every wrist no one claims, and the hand went back onto the controller -- the gun with it.
fn pin_hand(side: usize, off: (V3, Q)) {
    native::<()>("SetVRReloadOwnedHand", &[Value::Int32(side as i32)]);
    let Some(rp) = native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side as i32)]).filter(|p| p[3] >= 0.5).map(f3) else { return };
    let Some(rq) = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4).map(lb::qnorm) else { return };
    super::reload_core::stop_model(side, true, lb::add(rp, lb::qrot(rq, off.0)));
    super::reload_core::stop_rot(side, 1, lb::qnorm(lb::qmul(rq, off.1)));
    // the pose solve composes the pin with this controller's pose of its own frame: the point above is the hand's last
    // solved frame, and while the head turns the model frame moves under it (the hand on the slide lagged and jerked)
    let f3_32 = |v: V3| [v[0] as f32, v[1] as f32, v[2] as f32];
    let q = lb::qnorm(off.1);
    cvr_rig::vrik::arm::set_rel_stop(side, Some((side, f3_32(off.0), Some([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]))));
}
fn unpin(f: &mut Flight, side: usize) {
    if f.pin.take().is_some() {
        super::reload_core::stop_model(side, false, [0.0; 3]);
        super::reload_core::stop_rot(side, 0, [0.0, 0.0, 0.0, 1.0]);
        cvr_rig::vrik::arm::set_rel_stop(side, None);
        native::<()>("SetVRReloadOwnedHand", &[Value::Int32(-1)]);
    }
}
/// The raw hand in the player's frame, and a world direction in it: the one-hand rack and pump feel the hand's own
/// motion, not the walk's or the turn's -- the game's locomotion starts and stops at once, and felt by the frame as a
/// jerk it racked a slide held still while walking.
fn hand_rel(side: usize) -> Option<V3> {
    native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side as i32)]).filter(|p| p[3] >= 0.5).map(f3)
}
fn bore_rel(q: Q) -> V3 {
    let w = lb::qrot(q, [0.0, 1.0, 0.0]);
    native::<[f32; 4]>("VRWorldDirToModel", &[Value::Ptr(v4(w, 0.0).as_ptr().cast())]).map(f3).filter(|m| lb::len(*m) > 0.5).unwrap_or(w)
}

/// EVERY FRAME (a diagnostic, verbose log only): the gun carried in a hand (by its grip or its slide) and that hand's
/// drawn wrist, its controller and the view in the world.
fn carry_diag(t: f64, weapon: &Handle, side: usize) {
    if let (true, Some((p, _)), Some(d)) = (cvr_host::log::verbose(), world_pose(weapon), cvr_rig::vrik::hand_shape::drawn(side)) {
        // EVERY FRAME (a diagnostic): the carried gun and its hand's drawn wrist in the world
        let w = d.bones.wrist.0;
        // the hand's controller in the world (the model frame's place and turn): what the hand follows
        let raw = super::reload_core::player_frame().zip(super::reload_core::hand_model(side)).map(|((b, cq), m)| lb::add(b, lb::qrot(lb::qconj(cq), m)));
        let r = raw.unwrap_or([0.0; 3]);
        let v = native::<[f32; 4]>("VRViewWorldPos", &[]).map(f3).unwrap_or([0.0; 3]);
        // the view's heading and the player's (its place and heading): which of them the hand follows
        let yaw_of = |q: [f64; 4]| {
            let f = lb::qrot(q, [0.0, 1.0, 0.0]);
            f[1].atan2(f[0]).to_degrees()
        };
        let vy = native::<[f32; 4]>("VRViewWorldRot", &[]).map(|q| yaw_of(lb::qnorm(f4(q)))).unwrap_or(0.0);
        let (pb, py) = super::reload_core::player_frame().map_or(([0.0; 3], 0.0), |(b, cq)| (b, yaw_of(lb::qconj(cq))));
        cvr_host::vlog!(
            "[GunFlight] carried t {:.3}: view yaw {:.3} player ({:.4} {:.4} {:.4}) yaw {:.3}\n",
            t,
            vy,
            pb[0],
            pb[1],
            pb[2],
            py
        );
        cvr_host::vlog!(
            "[GunFlight] carried t {:.3}: world gun ({:.4} {:.4} {:.4}) wrist ({:.4} {:.4} {:.4}) controller ({:.4} {:.4} {:.4}) view ({:.4} {:.4} {:.4})\n",
            t,
            p[0],
            p[1],
            p[2],
            w[0],
            w[1],
            w[2],
            r[0],
            r[1],
            r[2],
            v[0],
            v[1],
            v[2]
        );
    }
}

/// The hand's raw pose in the gun's frame (the gun at `p`, `q` in the world).
fn hand_in_gun(side: usize, p: V3, q: Q) -> Option<(V3, Q)> {
    let gp = native::<[f32; 4]>("VRWorldToModel", &[Value::Ptr(v4(p, 1.0).as_ptr().cast())]).map(f3)?;
    let mut ax = [[0.0; 3]; 3];
    for (i, a) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].iter().enumerate() {
        let w = v4(lb::qrot(q, *a), 0.0);
        let m = native::<[f32; 4]>("VRWorldDirToModel", &[Value::Ptr(w.as_ptr().cast())]).map(f3)?;
        ax[i] = lb::scale(m, 1.0 / lb::len(m).max(1e-9));
    }
    let gq = lb::from_axes(ax[0], ax[1], ax[2]);
    let hp = native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side as i32)]).filter(|p| p[3] >= 0.5).map(f3)?;
    let hq = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4)?;
    let ig = lb::qconj(lb::qnorm(gq));
    Some((lb::qrot(ig, lb::sub(hp, gp)), lb::qnorm(lb::qmul(ig, lb::qnorm(hq)))))
}

/// The palm's middle in the world, as it is round the loose gun.
fn palm_pos(side: usize, f: &Flight) -> Option<V3> {
    let o = f.body.origin(f.com);
    let (p, q) = hand_in_gun(side, o, f.body.q)?;
    let palm = lb::add(p, lb::qrot(q, super::reload_frame::palm_of(side)));
    Some(lb::add(o, lb::qrot(f.body.q, palm)))
}
/// Where the drawing hand's hold (the gun's own place in the hand slot) has the hand, in the gun's frame.
fn own_grip(f: &Flight, side: usize) -> Option<(V3, Q)> {
    let (r, e) = super::reload_mag::wrist_to_slot(side, false)?;
    let gun = (lb::add(r, lb::qrot(e, f.hold.0)), lb::qnorm(lb::qmul(e, f.hold.1)));
    let iq = lb::qconj(gun.1);
    Some((lb::scale(lb::qrot(iq, gun.0), -1.0), iq))
}
/// Where the slide runs along the gun: use a tolerant upper-body height band so stepped rear sights (Nue, Ticon)
/// and tall mounted optics never collapse the span to a 3 cm stub.
fn slide_span(weapon: &Handle) -> (f64, f64) {
    let Some((parts, _)) = super::hand_collision::weapon_parts(weapon) else { return (0.0, 0.0) };
    let over = |b: &&[f32; 6]| b[2] < 0.05 && b[3] > 0.0 && b[5] < 0.095;
    let top = parts.iter().filter(over).map(|b| b[5]).fold(f32::MIN, f32::max);
    let strip: Vec<&[f32; 6]> = parts.iter().filter(|b| b[5] >= top - 0.020 && b[5] <= top + 0.005 && b[5] > 0.015).collect();
    let lo = strip.iter().map(|b| b[2]).fold(f32::MAX, f32::min);
    let hi = strip.iter().map(|b| b[3]).fold(f32::MIN, f32::max);
    if hi > lo {
        (f64::from(lo), f64::from(hi))
    } else {
        (0.0, 0.0)
    }
}

/// THE ONE-HAND RACK, VR way (CyclicBoltHandle.BoltInertialCycle: a gun hanging from the hand that holds only its
/// bolt handle cycles by its own inertia): a pistol held by its slide, the frame is a mass on the slide's axis that keeps
/// its own speed along the bore. The hand moves by what it moved (no acceleration is taken from it, so a pull that fits
/// in two frames is not lost); gravity and the recoil spring change the frame's speed -- the spring's preload is more
/// than gravity, so hanging from the slide it stays home -- and a hand that starts away from it or stops under it runs it
/// the slide's travel: the round thrown out at the back, the next one chambered as the spring brings it home, the
/// reload's slide written on the stroke with its sounds (reload.rs one_hand_rack).
/// Fraction of slide travel at which an inertial one-hand rack ejects and arms `RACK_REARM`.
/// Shared with `reload_frame::one_hand_rack` so rearm and round ejection never disagree.
pub(super) const RACK_EJECT_FRAC: f64 = 0.80;

/// Decide what fraction to send to `reload::one_hand_rack`, whether the slide remains open (requiring a
/// later 0.0 home report even if the spring already rebounded within the same frame), and whether to arm rearm.
fn rack_step(x: f64, peak_x: f64, was: f64, travel: f64, rack_open: bool) -> (Option<f64>, bool, bool) {
    if travel <= 0.0 || (x <= 0.0 && peak_x <= 0.0 && was <= 0.0 && !rack_open) {
        return (None, false, false);
    }
    if peak_x >= RACK_EJECT_FRAC * travel {
        // Report the substep peak so a fast single-frame stroke still triggers ejection, and keep `rack_open`
        // set so the next frame always delivers `0.0` (closing the slide bone, playing slideRelease, and
        // chambering the next round) even if `x` already rebounded to 0.0 inside this frame.
        (Some(peak_x / travel), true, was < RACK_EJECT_FRAC * travel)
    } else {
        (Some(x / travel), x > 0.0, false)
    }
}

/// Advance the one-hand inertial slide spring over `dt` (pure physics kernel, unit-tested).
/// Returns `(x, v, peak_x, unlocked_now)`.
fn step_slide_spring(
    mut x: f64,
    mut v: f64,
    hand_v: f64,
    g: f64,
    dt: f64,
    travel: f64,
    mut cur_lock: f64,
) -> (f64, f64, f64, bool) {
    let mut peak_x = x;
    let mut unlocked_now = false;
    let n = (dt / 0.002).ceil();
    for _ in 0..n as usize {
        let h = dt / n;
        let max_x = if cur_lock > 0.0 { travel.max(cur_lock + 0.006) } else { travel };
        v += (g - RACK_PRELOAD - RACK_STIFF * x) * h;
        x += (v - hand_v) * h;
        if cur_lock > 0.0 && x >= cur_lock + 0.0045 {
            // Pulled back >= 4.5 mm off the slide-stop notch (works even when lock_dist == travel, e.g. Tamayura/Liberty/Nue):
            // unlatch ONCE so the recoil spring drives the slide smoothly forward to battery!
            cur_lock = 0.0;
            unlocked_now = true;
        }
        if x <= cur_lock {
            (x, v) = (cur_lock, hand_v.max(v));
        } else if x >= max_x {
            // on the slide's stop
            (x, v) = (max_x, v.min(hand_v));
        }
        if x > peak_x {
            peak_x = x;
        }
    }
    (x, v, peak_x, unlocked_now)
}

fn one_hand_rack(f: &mut Flight, t: f64, side: usize) {
    let hand = hand_rel(side);
    let mut dt = 0.0;
    if let (Some(p), Some((t0, p0))) = (hand, f.carry_hand) {
        dt = t - t0;
        if dt > 1e-3 {
            f.carry_vel = lb::scale(lb::sub(p, p0), 1.0 / dt);
        }
    }
    // the controller's own velocity, as the runtime measures it in the room (in the model's axes, as the bore is): a
    // turn of the head turns the body and the model's frame under a still hand, and differenced in that frame the hand
    // swung round the body -- the frame ran out of it, racked, and spent a round
    if let Some(v) = native::<[f32; 4]>("VRHandMotion", &[Value::Int32(side as i32), Value::Bool(false)]).filter(|v| v[3] >= 0.5) {
        f.carry_vel = f3(v);
    }
    f.carry_hand = hand.map(|p| (t, p));
    let Some(mut local) = f.carry_local else { return };
    if let Some((from, t0)) = f.ease {
        let u = ((t - t0) / CATCH_EASE).min(1.0);
        let k = u * u * (3.0 - 2.0 * u);
        local = (lb::add(from.0, lb::scale(lb::sub(local.0, from.0), k)), lb::qslerp(from.1, local.1, k));
        if u >= 1.0 {
            f.ease = None;
        }
    }
    let fw = f.weapon.lock();
    let travel = match f.rack_travel {
        Some(tr) => tr,
        None if f.pump_none => 0.0,
        None => match super::reload::slide_travel(&fw) {
            Some(tr) => {
                f.rack_travel = Some(tr);
                tr
            }
            None => {
                f.pump_none = true;
                0.0
            }
        },
    };
    let lock_now = super::reload::slide_lock_offset(&fw);
    let (mut x, mut v) = f.rack;
    if lock_now > 0.0 && x < lock_now {
        x = lock_now;
    }
    let mut peak_x = x;
    let mut unlocked_now = false;
    let hand_v = lb::dot(f.carry_vel, bore_rel(f.body.q));
    let resting = x <= lock_now && t < f.rack_rest;
    if travel > 0.0 && (1e-3..0.1).contains(&dt) && f.ease.is_none() && !resting {
        let g = -9.81 * lb::qrot(f.body.q, [0.0, 1.0, 0.0])[2];
        // the spring's stroke is a twentieth of a second: in steps, the hand's speed the frame's own
        (x, v, peak_x, unlocked_now) = step_slide_spring(x, v, hand_v, g, dt, travel, lock_now);
        if unlocked_now {
            super::reload::one_hand_unlock_slide(&fw);
            f.rack_rest = t + RACK_REARM;
            log!("[GunFlight] {}: slide unlatched by inertia ({:.0} mm -> running home)\n", f.family, 1000.0 * peak_x);
        }
    } else {
        (x, v) = (x.max(lock_now), hand_v);
    }
    let was = f.rack.0;
    f.rack = (x, v);
    let still_locked = !unlocked_now && super::reload::slide_lock_offset(&fw) > 0.0;
    if x > lock_now + 0.005 && was <= lock_now + 0.005 {
        log!("[GunFlight] {}: the frame runs out of the hand ({:+.2} m/s, the hand {:+.2})\n", f.family, v, hand_v);
    }
    if still_locked {
        // Slide stays latched back on its stop: actively write `lockLocal` (plus any small sub-unlatch pull)
        // every frame so REDengine never snaps the slide forward across slot handoffs or Reload anim states.
        if travel > 0.0 {
            super::reload::one_hand_rack(&fw, x / travel);
            f.rack_open = true;
        }
    } else {
        // After unlatching from slide lock (`f.slide_lock_off > 0.0`), always report live `x / travel` so the
        // player sees the full forward spring closing stroke (`lockLocal` -> `restLocal`) instead of pinning `peak_x`.
        let (report, open_next, rearm) = if f.slide_lock_off > 0.0 && travel > 0.0 {
            (Some((x / travel).clamp(0.0, 1.5)), x > 0.0, false)
        } else {
            rack_step(x, peak_x, was, travel, f.rack_open)
        };
        f.rack_open = open_next;
        if let Some(frac) = report {
            super::reload::one_hand_rack(&fw, frac);
            if rearm {
                f.rack_rest = t + RACK_REARM;
                log!("[GunFlight] {}: racked by the slide (the frame's inertia, {:.0} mm)\n", f.family, 1000.0 * peak_x);
            }
        }
    }
    // Shift the frame relative to the hand's `carry_local` (which was seated at `slide_lock_off`):
    // - While locked back (`x == slide_lock_off`): delta == 0 -> hand stays glued to the locked-back slide.
    // - After unlatching & slamming closed (`x -> 0.0`): delta == -slide_lock_off -> frame shifts rearward
    //   under the hand as the slide runs forward, keeping the fingers glued to the closed slide!
    let frame_shift = x - f.slide_lock_off;
    set_local(&f.root, lb::add(local.0, lb::qrot(local.1, [0.0, frame_shift, 0.0])), local.1);
    if !still_locked && f.slide_lock_off > 0.0 && x <= 0.0005 && f.ease.is_none() {
        let shifted = lb::add(local.0, lb::qrot(local.1, [0.0, -f.slide_lock_off, 0.0]));
        f.carry_local = Some((shifted, local.1));
        f.slide_lock_off = 0.0;
    }
}

/// THE ONE-HAND PUMP, by the receiver's inertia (as the one-hand rack): the hand carries a pump gun by its fore-end, its
/// grip and trigger held (the action free); the receiver is a mass on the bore that keeps its own speed along it, the
/// fore-end moves with the hand. Gravity along the bore and the rails' Coulomb drag against the slip change the
/// Smooth single-flick one-hand pump stroke profile: 0 -> 1 (open & eject) -> brief rear dwell -> 0 (close & chamber).
/// Returns `(frac, finished)`.
fn pump_flick_profile(elapsed: f64) -> (f64, bool) {
    const OPEN_DUR: f64 = 0.095;
    const APEX_DWELL: f64 = 0.040;
    const CLOSE_DUR: f64 = 0.115;
    let total = OPEN_DUR + APEX_DWELL + CLOSE_DUR;
    if elapsed <= 0.0 {
        return (0.0, false);
    }
    if elapsed < OPEN_DUR {
        let u = elapsed / OPEN_DUR;
        return (u * u * (3.0 - 2.0 * u), false);
    }
    if elapsed < OPEN_DUR + APEX_DWELL {
        return (1.0, false);
    }
    if elapsed < total {
        let u = (elapsed - OPEN_DUR - APEX_DWELL) / CLOSE_DUR;
        let s = u * u * (3.0 - 2.0 * u);
        return (1.0 - s, false);
    }
    (0.0, true)
}

/// One-hand pump-shotgun fore-end cycling while held only by the support hand:
/// - Normal grip (trigger NOT held): enforces the shotgun's action-bar lock when a live round is chambered (no
///   double-cycling on wrist rebound!). After firing (or on an empty chamber), one decisive axial jerk (`>= 1.35 m/s`
///   along the bore) runs strictly ONE complete Open (eject) -> Close (chamber) cycle and re-locks closed with a
///   `0.45 s` cooldown so the bolt never stays stuck open and never reloads twice.
/// - Trigger held (`grip + trigger`): releases the action-bar lock for manual inertial free-slide / hold-open (e.g.
///   port-loading a single shell into the ejection port or clearing a live round) using stiction hysteresis and zero
///   open-end glue detent.
fn one_hand_pump(f: &mut Flight, t: f64, side: usize, grip: bool) {
    const PUMP_REARM: f64 = 0.45;
    const PUMP_FLICK_THRESH: f64 = 1.35;
    const PUMP_STICTION: f64 = 2.0;
    const PUMP_FREE_FRICTION: f64 = PUMP_FRICTION;

    if f.pump_none {
        return;
    }
    let hand = hand_rel(side);
    let mut dt = 0.0;
    if let (Some(p), Some((t0, p0))) = (hand, f.carry_hand) {
        dt = t - t0;
        if dt > 1e-3 {
            f.carry_vel = lb::scale(lb::sub(p, p0), 1.0 / dt);
        }
    }
    // Use room-space controller velocity (in model axes) so turning the head/body never creates fake axial jerks.
    if let Some(v) = native::<[f32; 4]>("VRHandMotion", &[Value::Int32(side as i32), Value::Bool(false)]).filter(|v| v[3] >= 0.5) {
        f.carry_vel = f3(v);
    }
    f.carry_hand = hand.map(|p| (t, p));
    let Some(local) = f.carry_local else { return };
    let fw = f.weapon.lock();
    let (travel, action_locked) = match super::reload::pump_info(&fw) {
        Some(info) => {
            f.pump_travel = Some(info.0);
            info
        }
        None => {
            f.pump_none = true;
            return;
        }
    };
    if travel <= 0.0 {
        return;
    }

    let fwd = lb::qrot(f.body.q, [0.0, 1.0, 0.0]);
    let hand_v = lb::dot(f.carry_vel, bore_rel(f.body.q));
    let hand_speed = lb::len(f.carry_vel);
    let axial_dominant = hand_speed > 1e-4 && hand_v.abs() >= 0.55 * hand_speed;
    let trig = super::reload_core::trig_of(side);
    let (mut x, mut v) = f.pump;
    let was = x;

    if let Some(t0) = f.pump_flick_t0 {
        // Complete an active one-jerk Open -> Close cycle cleanly before accepting any new input.
        let (frac, done) = pump_flick_profile(t - t0);
        x = frac * travel;
        v = hand_v;
        if done {
            x = 0.0;
            f.pump_flick_t0 = None;
            f.pump_moving = false;
            f.pump_rest = t + PUMP_REARM;
        }
    } else if grip && trig {
        // Trigger held = action-bar lock released: manual inertial free-slide & hold-open (no open-end glue detent).
        let can_start = t >= f.pump_rest;
        if !f.pump_moving {
            if can_start && (x > 0.002 || (hand_v.abs() >= PUMP_STICTION && axial_dominant)) {
                f.pump_moving = true;
            }
        } else if x <= 0.001 && hand_v.abs() < 0.25 * PUMP_STICTION {
            f.pump_moving = false;
        }
        if f.pump_moving && (1e-3..0.1).contains(&dt) {
            let g = -9.81 * fwd[2];
            let n = (dt / 0.002).ceil();
            for _ in 0..n as usize {
                let h = dt / n;
                let slip = v - hand_v;
                // Gentle close-snap only near battery; never pin the bolt open at the rear stop.
                let close_snap = if x < 0.14 * travel && x > 0.0 && slip <= 0.10 { -5.0 } else { 0.0 };
                if slip.abs() <= PUMP_FREE_FRICTION * h && (g + close_snap).abs() <= PUMP_FREE_FRICTION {
                    v = hand_v;
                } else {
                    let drag = if slip.abs() > 1e-9 {
                        -PUMP_FREE_FRICTION * slip.signum()
                    } else {
                        -PUMP_FREE_FRICTION * (g + close_snap).signum()
                    };
                    v += (g + close_snap + drag) * h;
                }
                x += (v - hand_v) * h;
                if x <= 0.0 {
                    (x, v) = (0.0, v.max(hand_v));
                } else if x >= travel {
                    (x, v) = (travel, v.min(hand_v));
                }
            }
            if was > 0.14 * travel && x <= 0.002 {
                x = 0.0;
                f.pump_moving = false;
                f.pump_rest = t + 0.40;
            }
        } else {
            v = hand_v;
        }
    } else if grip {
        // Normal one-hand forend grip: one sharp axial jerk runs ONE full Open -> Close cycle, then locks closed.
        f.pump_moving = false;
        v = hand_v;
        if x <= 0.002 {
            if !action_locked && t >= f.pump_rest && -hand_v >= PUMP_FLICK_THRESH && axial_dominant {
                f.pump_flick_t0 = Some(t);
                log!(
                    "[GunFlight] {}: one-hand pump flick triggered (axial {:.2} m/s)\n",
                    f.family,
                    -hand_v
                );
            }
        } else if (1e-3..0.1).contains(&dt) {
            // If trigger was released while holding the bolt partially/fully open, let a forward snap shut it cleanly.
            if hand_v >= 0.90 && axial_dominant {
                x = (x - (hand_v * 1.4).max(0.8) * dt).max(0.0);
                if x <= 0.002 {
                    x = 0.0;
                    f.pump_rest = t + PUMP_REARM;
                }
            }
        }
    } else {
        f.pump_moving = false;
        v = hand_v;
    }

    f.pump = (x, v);
    if x > 0.0 || was > 0.0 {
        if super::reload::one_hand_pump(&fw, x / travel).is_none() {
            f.pump_none = true;
            f.pump_flick_t0 = None;
            set_local(&f.root, local.0, local.1);
            return;
        }
        if x >= 0.75 * travel && was < 0.75 * travel {
            log!("[GunFlight] {}: one-hand pump open ({:.0} mm)\n", f.family, 1000.0 * x);
        }
        if x <= 0.14 * travel && was > 0.14 * travel {
            log!("[GunFlight] {}: one-hand pump shut\n", f.family);
        }
    }
    // the receiver ahead along its barrel by what it ran: the fore-end stays where the hand holds it
    set_local(&f.root, lb::add(local.0, lb::qrot(local.1, [0.0, x, 0.0])), local.1);
}

/// Thrown again from the hand that carried it (the other one): out of that hand's slot, at its peak motion.
fn relaunch(s: &mut State, pl: &Handle) {
    let Some(f) = s.flight.as_ref() else { return };
    let mass = f.mass;
    let is_handgun = is_handgun_family(&f.family);
    let from_two_hand = !is_handgun || f.from_two_hand;
    let toss_side = match f.phase {
        Phase::Slide { side } | Phase::Carried { side } => side,
        _ => 1 - draw_side(),
    };
    let hold_model = cvr_physhands::throw_velocity::Hold::new(mass, f.shape.inertia, f.com);
    let fw = f.weapon.lock();
    let Some((origin, q)) = world_pose(&fw) else { return };
    let (v, w) = throw_from_hand(s, pl, toss_side, from_two_hand, mass)
        .unwrap_or_else(|| release_motion(&s.samples, s.t, &hold_model));
    let speed = lb::len(v);
    let Some(f) = s.flight.as_mut() else { return };
    let prm = Params::default();
    let body = Body::from_grip(origin, q, v, w, f.com, &f.shape, &prm);
    // Pre-detect if the player threaded their index finger into the trigger guard while holding the pistol by its
    // slide or in the off-hand (`Phase::Slide` / `Phase::Carried`) before releasing to spin it!
    let pre_ring = if is_handgun { pre_detect_ringed(f.exact.as_ref(), body.p, body.q, f.com) } else { [None; 2] };
    let ringed_hand = [0, 1].map(|side| pre_ring[side].is_some() && (side != toss_side || speed < HAND_FREE));
    let any_ringed = ringed_hand[0] || ringed_hand[1];
    let suppress_2h = if is_handgun { from_two_hand && speed >= HAND_FREE && !any_ringed } else { true };
    if native::<bool>("VRDetachFromSlot", &[Value::Handle(&fw)]) != Some(true) {
        return;
    }
    cvr_rig::vrik::physhands::held_shape::clear();
    f.body = body;
    if suppress_2h {
        // Two-handed / long-gun release from support hand: suppress BOTH hands for 600 ms so the stock/receiver
        // never snags on the right hand or support hand!
        part_hands_for(f, [Free::All; 2], super::loose_hands::FREE_MIN_TWO_HAND);
        cvr_rig::vrik::physhands::body::suppress_hand_collision(0, TWO_HAND_SUPPRESS_MS);
        cvr_rig::vrik::physhands::body::suppress_hand_collision(1, TWO_HAND_SUPPRESS_MS);
        s.no_catch_until = [s.t + POST_THROW_NO_CATCH_S; 2];
    } else {
        let mut free = [Free::Nothing; 2];
        if !ringed_hand[toss_side] {
            free[toss_side] = Free::All;
            cvr_rig::vrik::physhands::body::suppress_hand_collision(toss_side, ONE_HAND_SUPPRESS_MS);
            s.no_catch_until[toss_side] = s.t + POST_THROW_NO_CATCH_S;
        }
        part_hands(f, free);
    }
    for side in 0..2 {
        if ringed_hand[side] {
            f.ring[side] = 0.15;
            f.ring_axis[side] = pre_ring[side];
            cvr_rig::vrik::xinput::FINGER_RINGED[side].store(true, Relaxed);
        } else {
            f.ring[side] = 0.0;
            f.ring_axis[side] = None;
            cvr_rig::vrik::xinput::FINGER_RINGED[side].store(false, Relaxed);
        }
    }
    s.catch_until = [0.0; 2];
    f.phase = Phase::Flying;
    f.slide_lock_off = 0.0;
    f.rack = (0.0, 0.0);
    f.rack_open = false;
    f.pump = (0.0, 0.0);
    f.pump_flick_t0 = None;
    f.pump_moving = false;
    f.started = s.t;
    f.rest_at = None;
    s.world = GameWorld::about(pl);
    s.samples.clear();
    clear_hand_motions(s);
    log!("[GunFlight] let go from the other hand (2H={suppress_2h}, ring={ringed_hand:?}): v {:.2} m/s, w {:.1} rad/s\n", speed, lb::len(w));
}

/// The nearest a hand at `p` is to the gun: its grip (along the way the grip went since the last frame, so a fast gun
/// does not pass the hand between two frames), and its barrel's line from the grip forward.
fn reach_to(f: &Flight, p: V3) -> (f64, f64) {
    let origin = f.body.origin(f.com);
    let from = f.origin_prev.unwrap_or(origin);
    let seg = lb::sub(origin, from);
    let sl2 = lb::dot(seg, seg);
    let u = if sl2 > 1e-9 { (lb::dot(lb::sub(p, from), seg) / sl2).clamp(0.0, 1.0) } else { 1.0 };
    let grip = lb::len(lb::sub(p, lb::add(from, lb::scale(seg, u))));
    let ahead = f.shape.probes.iter().map(|o| o[1] + f.com[1]).fold(0.0f64, f64::max);
    let axis = lb::qrot(f.body.q, [0.0, 1.0, 0.0]);
    let t = lb::dot(lb::sub(p, origin), axis).clamp(0.0, ahead);
    let line = lb::len(lb::sub(p, lb::add(origin, lb::scale(axis, t))));
    // and any part of it: its probes' spheres (the stock, the grip's foot, the sights)
    let part = f.shape.probes.iter().map(|o| lb::len(lb::sub(p, lb::add(f.body.p, lb::qrot(f.body.q, *o)))) - f.shape.radius).fold(f64::MAX, f64::min);
    (grip, line.min(part))
}

fn catch(s: &mut State, pl: &Handle, side: usize) -> bool {
    catch_with(s, pl, side, false, 0.0)
}
fn catch_with(s: &mut State, pl: &Handle, side: usize, force_slide_by_trigger: bool, prev_rack: f64) -> bool {
    let Some(f) = s.flight.as_mut() else { return false };
    let slots = slot_component(pl);
    if slots.is_null() {
        return false;
    }
    let fw = f.weapon.lock();
    if fw.is_null() {
        return false;
    }
    if !attach_to_hand(&fw, &slots, side) {
        log!("[GunFlight] the {} hand could not take it (attach refused)\n", if side == 0 { "left" } else { "right" });
        return false;
    }
    let (root, local) = root_local(&fw);
    f.root = root;
    f.hands.on_hand = None;
    f.body.asleep = None;
    let from = local.unwrap_or(f.hold);
    // BY THE SLIDE: the hand's pose in the gun's frame as it met it, and what it is nearest to -- the gun's own grip or
    // one of the slide's recorded ones (a pistol's; reload_frame.rs slide_grip has VR choice)
    let by_slide = std::mem::take(&mut s.dev_slide) || force_slide_by_trigger;
    let style = s.dev_style.take();
    let Some(f) = s.flight.as_mut() else { return false };
    let in_guard = f.ring[side] > 0.0 && !by_slide;
    // once caught, the gun is no longer twirling on a finger
    f.ring = [0.0; 2];
    f.ring_axis = [None; 2];
    for r in &cvr_rig::vrik::xinput::FINGER_RINGED {
        r.store(false, Relaxed);
    }
    let pistol = is_pistol_slide_family(&f.family) && !in_guard;
    let met = hand_in_gun(side, f.body.origin(f.com), f.body.q);
    let own = met.zip(own_grip(f, side)).map(|(h, g)| super::reload_frame::grip_weight(side, h, g));
    let span = if pistol { slide_span(&fw) } else { (0.0, 0.0) };
    let mut grip = met.filter(|_| pistol).and_then(|met| super::reload::slide_grip_at(&fw, side, met, span, prev_rack));
    if let Some(st) = style {
        let forced = met.and_then(|met| super::reload::slide_grips(&fw, side, met, span).into_iter().find(|g| g.style == st));
        grip = forced.or(grip);
    }
    let nearer = grip.as_ref().zip(own).is_some_and(|(g, o)| g.score < o.0);
    if let (Some(g), Some(o)) = (&grip, own) {
        log!("[GunFlight] the hand met it {:.0} mm / {:.0} deg off its grip, {:.0} mm / {:.0} deg off the slide's {}\n", 1000.0 * o.1, o.2, 1000.0 * g.off, g.turn, g.style);
    }
    // Align slide-catch radius with `CATCH_BODY (0.12 m)` when the hand is genuinely closer to the slide than the handle,
    // so pre-buffered mid-air slide catches don't get hijacked onto the grip at 90-125 mm!
    let slide_aligned = grip.as_ref().is_some_and(|g| g.off <= 0.130 && g.turn <= 115.0);
    if grip.is_some() && (by_slide || (nearer && slide_aligned)) {
        f.phase = Phase::Slide { side };
        f.slide_by_trigger = force_slide_by_trigger;
        let h = met.map_or([0.0; 3], |m| m.0);
        let to = match (&grip, super::reload_mag::wrist_to_slot(side, false)) {
            (Some(g), Some((r, e))) => {
                let iq = lb::qconj(g.q);
                let gun_in_hand = (lb::scale(lb::qrot(iq, g.p), -1.0), iq);
                let ie = lb::qconj(e);
                (lb::qrot(ie, lb::sub(gun_in_hand.0, r)), lb::qnorm(lb::qmul(ie, gun_in_hand.1)))
            }
            _ => from,
        };
        f.carry_local = Some(to);
        f.ease = Some((from, s.t));
        let lock_off = super::reload::slide_lock_offset(&fw);
        let cur_back = lock_off.max(prev_rack);
        f.slide_lock_off = cur_back;
        f.rack = (cur_back, 0.0);
        f.rack_open = cur_back > 0.0005 && lock_off <= 0.0;
        super::reload::slide_fingers(side, grip.as_ref().map(|g| g.pose.as_str()));
        if side != draw_side() {
            cvr_rig::vrik::two_hand::CARRY_NO_BLEND.store(true, Relaxed);
            cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
            native::<()>("SetVRCarryLeft", &[Value::Int32(1)]);
        }
        log!(
            "[GunFlight] caught by the {} hand by the slide {:.2} s after its launch or a hand's last touch (hand at ({:.3} {:.3} {:.3}) in the gun, grip {}, brought {:.0} mm, back {:.0} mm)\n",
            if side == 0 { "left" } else { "right" },
            s.t - f.started,
            h[0],
            h[1],
            h[2],
            grip.as_ref().map_or("none recorded".to_string(), |g| format!("{} / {}, {:.0} mm and {:.0} deg off it", g.style, g.pose, 1000.0 * g.off, g.turn)),
            1000.0 * lb::len(lb::sub(to.0, from.0)),
            1000.0 * cur_back
        );
        return true;
    }
    if prev_rack > 0.0 && super::reload::slide_lock_offset(&fw) <= 0.0 {
        super::reload::one_hand_rack(&fw, 0.0);
    }
    if f.pump_flick_t0.is_some() || f.pump.0 > 0.002 {
        // Finish closing an in-flight one-hand pump flick cleanly when the gun is caught back in the main hand.
        if f.pump_flick_t0.is_some() {
            super::reload::one_hand_pump(&fw, 1.0);
            super::reload::one_hand_pump(&fw, 0.0);
        } else {
            super::reload::one_hand_pump(&fw, 0.0);
        }
    }
    f.slide_lock_off = 0.0;
    f.rack = (0.0, 0.0);
    f.rack_open = false;
    f.pump = (0.0, 0.0);
    f.pump_flick_t0 = None;
    f.pump_moving = false;
    f.phase = Phase::Caught { side, from, to: f.hold, t0: s.t, settled: false };
    log!(
        "[GunFlight] caught by the {} hand {:.2} s after its launch or a hand's last touch ({} rays, {} impacts), eased from ({:.3} {:.3} {:.3}) to its hold\n",
        if side == 0 { "left" } else { "right" },
        s.t - f.started,
        f.rays,
        f.impacts,
        from.0[0],
        from.0[1],
        from.0[2]
    );
    if side != draw_side() {
        cvr_rig::vrik::two_hand::CARRY_NO_BLEND.store(true, Relaxed);
        cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
        native::<()>("SetVRCarryLeft", &[Value::Int32(1)]);
    }
    true
}

fn start_home(s: &mut State, pl: &Handle, why: &str) {
    let Some(f) = s.flight.as_mut() else { return };
    let fw = f.weapon.lock();
    if let Phase::Slide { side } = f.phase {
        unpin(f, side);
        if (f.rack.0 > 0.0 || f.rack_open) && !fw.is_null() && super::reload::slide_lock_offset(&fw) <= 0.0 {
            super::reload::one_hand_rack(&fw, 0.0);
            f.rack = (0.0, 0.0);
            f.rack_open = false;
        }
    }
    if f.hands.on_hand.take().is_some() && !fw.is_null() {
        native::<bool>("VRDetachFromSlot", &[Value::Handle(&fw)]);
    }
    let from = (f.body.origin(f.com), f.body.q);
    let to = super::holster::mouth_of(&f.item, pl);
    let Some(to) = to else {
        // no holster for it on the body: put away where it is
        log!("[GunFlight] {why}: no holster place for it -- put away where it lies\n");
        finish_home(s, pl, from);
        return;
    };
    let dist = lb::len(lb::sub(to.0, from.0));
    let span = (dist / HOME_SPEED).clamp(HOME_MIN, HOME_MAX);
    log!("[GunFlight] {why}: home to its holster, {dist:.2} m in {span:.2} s\n");
    f.phase = Phase::Home { from, to, t0: s.t, span };
}
fn finish_home(s: &mut State, pl: &Handle, at: (V3, Q)) {
    let Some(f) = s.flight.take() else { return };
    // hidden first, so it does not show in the hand it is given back to; put away from there, as any weapon
    let handed_off = f.visual.is_some();
    let fw = f.weapon.lock();
    // Always guarantee the real WeaponObject's root localTransform was restored to `f.hold` even when
    // visual flight was handed off to the holster copy (prevents invisible gun on next draw!).
    if handed_off && !f.real_restored && !fw.is_null() {
        give_back(&fw, pl, f.hold);
    }
    let back = || {
        if !handed_off && !f.real_restored && !fw.is_null() {
            give_back(&fw, pl, f.hold);
        }
    };
    let ok = super::holster::arrive(&f.item, &fw, pl, at.0, at.1, true, back);
    if !ok && !handed_off {
        // no copy to take it in: the game's own put-away
        super::holster::put_away_hidden(&f.item, &fw, pl, back);
    } else if !ok && handed_off {
        super::holster::abort_flight(&f.item);
    }
    log!("[GunFlight] home: {} ({})\n", f.family, if ok { "teleported to holster" } else { "put away" });
    set_loose(0, 0);
}
fn release_flags() {
    set_loose(0, 0);
    cvr_rig::vrik::xinput::HAND_EMPTY.store(false, Relaxed);
    for r in &cvr_rig::vrik::xinput::FINGER_RINGED {
        r.store(false, Relaxed);
    }
    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
}

/// Item #14: sweep the flying firearm's physical butt-to-muzzle segment against living non-friendly `NPCPuppet`
/// hitshapes; on impact, bounce & tumble the flying gun physically, play impact audio, deal native QuickMelee
/// damage, and apply directional `ForcedHitReactionEvent` Stagger (`EAIHitSource.Ranged`) ONLY on upper-body/head
/// hits (NEVER stun on leg hits!).
fn check_thrown_npc_impact(f: &mut Flight, pl: &Handle, t: f64, prev_origin: V3, cur_origin: V3) {
    let speed = lb::len(f.body.v);
    if speed < 2.2 {
        return;
    }
    let min_y = f.shape.probes.iter().map(|o| o[1] + f.com[1]).fold(f64::INFINITY, f64::min).min(-0.08);
    let max_y = f.shape.probes.iter().map(|o| o[1] + f.com[1]).fold(f64::NEG_INFINITY, f64::max).max(0.24);
    let prev_a = lb::add(prev_origin, lb::qrot(f.body.q, [0.0, min_y, 0.0]));
    let prev_b = lb::add(prev_origin, lb::qrot(f.body.q, [0.0, max_y, 0.0]));
    let cur_a = lb::add(cur_origin, lb::qrot(f.body.q, [0.0, min_y, 0.0]));
    let cur_b = lb::add(cur_origin, lb::qrot(f.body.q, [0.0, max_y, 0.0]));
    f.hit_npcs.retain(|_, &mut at| t - at < 2.0);
    let hit = super::melee::sweep_npc_hit(pl, prev_a, prev_b, cur_a, cur_b, 0.06, 28.0, |id| {
        f.hit_npcs.get(&id).is_some_and(|&at| t - at < 0.45)
    });
    let Some((npc, npc_id, hit_pos, hit_normal, body_part, is_leg)) = hit else { return };
    f.hit_npcs.insert(npc_id, t);
    let travel = lb::scale(f.body.v, 1.0 / speed.max(1e-6));
    let n = if lb::len(hit_normal) > 0.5 {
        lb::scale(hit_normal, 1.0 / lb::len(hit_normal))
    } else {
        lb::scale(travel, -1.0)
    };
    // Physical fleshy bounce + tumble impulse so the thrown gun visibly smacks off the enemy and falls.
    let vn = lb::dot(f.body.v, n);
    let v_norm = lb::scale(n, vn);
    let v_tan = lb::sub(f.body.v, v_norm);
    f.body.v = lb::add(lb::scale(v_tan, 0.35), lb::scale(n, (-vn).abs().max(speed * 0.25) * 0.30));
    f.body.v[2] = f.body.v[2].max(0.6);
    let r_hit = lb::sub(hit_pos, f.body.p);
    let tumble = lb::cross(r_hit, lb::scale(n, (speed * 0.6).min(5.0)));
    f.body.l = lb::add(f.body.l, tumble);
    f.impacts += 1;

    let long = (max_y - min_y) > 0.45;
    let fw = f.weapon.lock();
    let vis = f.visual.as_ref().unwrap_or(&fw);
    super::gun_sounds::impact(vis, speed, CName::hashed("flesh").0, if long { super::gun_sounds::Thing::LongGun } else { super::gun_sounds::Thing::SmallGun });
    let stun = !is_leg;
    let ok = !fw.is_null() && super::melee::firearm_impact_attack(pl, &fw, &npc, hit_pos, travel, body_part, stun, true, 0);
    log!(
        "[GunFlight] thrown hit npc={npc_id} family={} speed={speed:.2} m/s part={body_part} leg={is_leg} stun={stun} started={ok}\n",
        f.family
    );
}

extern "C" {
    /// cvr-render's framegen capture switch: 1 records the next three real frames' inputs (log\framegen-capture).
    static CyberpunkVR_FramegenCapture: std::sync::atomic::AtomicI32;
}
fn fly(s: &mut State, pl: &Handle, dt: f64) {
    let t = s.t;
    if let Some(n) = s.dev_capture.as_mut() {
        if *n == 0 {
            // SAFETY: an exported atomic.
            unsafe { CyberpunkVR_FramegenCapture.store(1, Relaxed) };
            s.dev_capture = None;
            log!("[GunFlight] framegen inputs captured in flight\n");
        } else {
            *n -= 1;
        }
    }
    let drop = s.dev_drop.take();
    let Some(f) = s.flight.as_mut() else { return };
    let ik = super::holster::item_key(&f.item);
    // If holster.rs aborted flight because the player drew another weapon and this gun had no holster copy:
    if HANDOFF_ABORT_KEY.load(Relaxed) == ik {
        if let Some(mut old) = s.flight.take() {
            if let Phase::Slide { side } = old.phase {
                unpin(&mut old, side);
            }
            if !old.real_restored {
                if let Some((fw, hold)) = take_loose_real(ik) {
                    give_back(&fw, pl, hold);
                } else {
                    let fw = old.weapon.lock();
                    if !fw.is_null() {
                        give_back(&fw, pl, old.hold);
                    }
                }
            }
        }
        release_flags();
        return;
    }
    // Adopt an independent holster copy if the player just drew another weapon while this gun is flying.
    if f.visual.is_none() {
        if let Ok(mut g) = HANDOFF_COPY.lock() {
            if g.0.as_ref().is_some_and(|(k, _)| *k == ik) {
                if let Some((_, copy_ent)) = g.0.take() {
                    if !f.real_restored {
                        if let Some((fw, hold)) = take_loose_real(ik) {
                            give_back(&fw, pl, hold);
                        }
                        f.real_restored = true;
                    }
                    let (vis_p, vis_q) = match f.phase {
                        Phase::Home { from, .. } => from,
                        _ => (f.body.origin(f.com), f.body.q),
                    };
                    place(&copy_ent, vis_p, vis_q);
                    f.visual = Some(copy_ent);
                    f.handoff_left_hand = false;
                    f.root = Handle::null();
                }
            }
        }
    }
    // Handle non-holster weapon swaps (weapon wheel, hotkeys 1/2/3, dev commands) and mid-flight re-draw of
    // the SAME thrown weapon so `fw` never keeps a world-space root transform and never blocks the new gun.
    let cur_active = active_weapon(pl);
    if f.visual.is_none() {
        let fw_now = f.weapon.lock();
        if !cur_active.is_null() && !fw_now.is_null() && cur_active.instance != fw_now.instance {
            if !f.real_restored {
                let _ = take_loose_real(ik);
                give_back(&fw_now, pl, f.hold);
                f.real_restored = true;
            }
            let cur_origin = f.body.origin(f.com);
            let cur_q = f.body.q;
            if let Some(copy_ent) = super::holster::handoff_copy_for(ik, cur_origin, cur_q) {
                f.visual = Some(copy_ent);
                f.handoff_left_hand = true;
                f.root = Handle::null();
                cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(0, Relaxed);
                cvr_rig::vrik::xinput::WEAPON_LOOSE.store(false, Relaxed);
                cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(false, Relaxed);
                cvr_rig::vrik::xinput::HAND_EMPTY.store(false, Relaxed);
                log!("[GunFlight] {} handed off to holster copy after non-holster weapon swap\n", f.family);
            } else {
                if let Some(mut old) = s.flight.take() {
                    if let Phase::Slide { side } = old.phase {
                        unpin(&mut old, side);
                    }
                    log!("[GunFlight] {} flight ended after non-holster weapon swap (no holster copy)\n", old.family);
                }
                release_flags();
                return;
            }
        }
    } else {
        let active_is_same = !cur_active.is_null()
            && m::<[u64; 2]>(&cur_active, "GetItemID", &[]).is_ok_and(|id| super::holster::item_key(&id) == ik);
        if !active_is_same {
            f.handoff_left_hand = true;
        } else if f.handoff_left_hand {
            // Player re-drew the SAME weapon AFTER the swapped gun had entered the hand, while this gun's holster
            // copy was still returning: abort copy flight immediately and guarantee its root localTransform is clean.
            if let Some(mut old) = s.flight.take() {
                if let Phase::Slide { side } = old.phase {
                    unpin(&mut old, side);
                }
                if !old.real_restored {
                    give_back(&cur_active, pl, old.hold);
                } else if let (_, Some((lp, _))) = root_local(&cur_active) {
                    if root_local_corrupted(lp, old.hold) {
                        give_back(&cur_active, pl, old.hold);
                    }
                }
                super::holster::abort_flight(&old.item);
                log!("[GunFlight] {} re-drawn while returning -- aborted copy flight cleanly\n", old.family);
            }
            release_flags();
            return;
        }
    }
    // If the engine already destroyed the weapon without a visual copy handoff (e.g. unequipped/removed), end flight cleanly.
    if f.visual.is_none() && f.weapon.alive_instance().is_null() {
        s.flight = None;
        release_flags();
        return;
    }
    let Some(f) = s.flight.as_mut() else { return };
    match f.phase {
        Phase::Flying => {
            let prev_origin = f.origin_prev.unwrap_or_else(|| f.body.origin(f.com));
            let prm = Params::default();
            if let Some((side, high, roll, spin, guard)) = drop {
                if let Some(h) = cvr_rig::vrik::hand_shape::drawn(side) {
                    dev_drop(f, &h, high, roll, spin, guard);
                }
            }
            s.world.rays = 0;
            let (spheres, wrist, slots) = match &f.exact {
                Some(exact) => f.hands.spheres_ringed(exact, &f.body, f.com, dt, [f.ring[0] > 0.0, f.ring[1] > 0.0]),
                None => Default::default(),
            };
            let heard = match f.exact.as_ref().filter(|_| !spheres.is_empty()) {
                Some(exact) => {
                    let ring = [1usize, 0].into_iter().find_map(|s| f.ring_axis[s].map(|(a, up)| (s, a, up)));
                    let field = hc::Field { spheres: &spheres, shape: exact, com: f.com, dt, wrist, ring };
                    f.body.advance_with(dt, &f.shape, &prm, &mut s.world, Some(&field))
                }
                None => f.body.advance(dt, &f.shape, &prm, &mut s.world),
            };
            if let Some((axis, _)) = [1usize, 0].into_iter().find_map(|s| f.ring_axis[s]) {
                f.turns += lb::dot(f.body.omega(&f.shape), axis) * dt / std::f64::consts::TAU;
            }
            if cvr_host::log::verbose() && t - s.thrown_at < 1.5 {
                // THE PATH AFTER A THROW, every frame: where it is, how fast, which parts of a hand it is on
                cvr_host::vlog!(
                    "[GunFlight] path t {:.3} p ({:.4} {:.4} {:.4}) v ({:.2} {:.2} {:.2}) hand {:#06x}\n",
                    t - s.thrown_at,
                    f.body.p[0],
                    f.body.p[1],
                    f.body.p[2],
                    f.body.v[0],
                    f.body.v[1],
                    f.body.v[2],
                    f.body.hand_parts
                );
            }
            if f.body.hand_knock > 0.6 && s.said < 40 {
                s.said += 1;
                log!("[GunFlight] on the hand: parts {:#06x}, {:.2} m/s\n", f.body.hand_parts, f.body.hand_knock);
            }
            f.rays += s.world.rays;
            f.impacts += heard.len() as u32;
            let fw = f.weapon.lock();
            for i in heard.iter().take(1) {
                if s.said < 40 {
                    s.said += 1;
                    log!("[GunFlight] struck {} at {:.2} m/s\n", CName(i.material).text(), i.speed);
                }
                let long = f.shape.probes.iter().map(|o| o[1]).fold(f64::MIN, f64::max) - f.shape.probes.iter().map(|o| o[1]).fold(f64::MAX, f64::min) > 0.45;
                let vis = f.visual.as_ref().unwrap_or(&fw);
                super::gun_sounds::impact(vis, i.speed, i.material, if long { super::gun_sounds::Thing::LongGun } else { super::gun_sounds::Thing::SmallGun });
            }
            let cur_origin = f.body.origin(f.com);
            check_thrown_npc_impact(f, pl, t, prev_origin, cur_origin);
            let cur_origin = f.body.origin(f.com);
            f.origin_prev = Some(cur_origin);
            let ik = super::holster::item_key(&f.item);
            if let Ok(mut g) = LOOSE_POSE.lock() {
                *g = Some((ik, cur_origin, f.body.q));
            }
            if let Some(vis) = f.visual.as_ref() {
                place(vis, cur_origin, f.body.q);
            } else if !fw.is_null() {
                f.hands.draw(&fw, &mut f.root, &f.body, f.com, pl, slots);
            }
            if f.body.resting {
                f.rest_at.get_or_insert(t);
            } else {
                f.rest_at = None;
            }
            if f.body.since_hand < 0.4 {
                // on a hand it stays as long as it lies there
                f.started = t;
            }
            let me = m::<[f32; 4]>(pl, "GetWorldPosition", &[]).ok().map(f3).unwrap_or(f.body.p);
            let far = lb::len(lb::sub(f.body.p, me)) > FAR_HOME || f.body.p[2] < me[2] - 6.0;
            let why = if f.rest_at.is_some_and(|r| t - r > REST_HOME) {
                Some("at rest")
            } else if far {
                Some("too far")
            } else if t - f.started > FLIGHT_HOME {
                Some("too long")
            } else {
                None
            };
            if let Some(why) = why {
                start_home(s, pl, why);
            }
        }
        Phase::Home { from, mut to, t0, span } => {
            if let Some(live_to) = super::holster::mouth_of(&f.item, pl) {
                to = live_to;
                if let Phase::Home { to: dst, .. } = &mut f.phase {
                    *dst = live_to;
                }
            }
            // Wait stationary at the resting drop pose for the exact same duration a fly-back arc would have taken,
            // then teleport cleanly into the holster (no visible flying arc through the air).
            let ik = super::holster::item_key(&f.item);
            if let Ok(mut g) = LOOSE_POSE.lock() {
                *g = Some((ik, from.0, from.1));
            }
            if t - t0 >= span {
                finish_home(s, pl, to);
            }
        }
        Phase::Caught { side, from, to, t0, settled } => {
            if settled {
                // One full engine tick after `set_local(to)` so REDengine's SlotComponent world transforms match
                // `to = f.hold` BEFORE `reload::tick` runs and captures any still-held trigger pinch `HeldRef`!
                if side == draw_side() {
                    if let Some(d) = s.flight.take() {
                        log!("[GunFlight] {} in the hand\n", d.family);
                    }
                    release_flags();
                    s.armed = s.grip[side];
                    s.samples.clear();
                } else {
                    f.phase = Phase::Carried { side };
                    f.carry_local = Some(to);
                    log!("[GunFlight] {} carried in the other hand\n", f.family);
                }
            } else {
                let u = ((t - t0) / CATCH_EASE).min(1.0);
                let e = u * u * (3.0 - 2.0 * u);
                let p = lb::add(from.0, lb::scale(lb::sub(to.0, from.0), e));
                let q = lb::qslerp(from.1, to.1, e);
                set_local(&f.root, p, q);
                if u >= 1.0 {
                    f.phase = Phase::Caught { side, from, to, t0, settled: true };
                }
            }
        }
        Phase::Carried { .. } | Phase::Slide { .. } => {}
    }
}

fn update(s: &mut State, dt: f64) -> R<()> {
    s.t += dt;
    CONSUMED[0].store(false, Relaxed);
    CONSUMED[1].store(false, Relaxed);
    let pl = super::belt::player();
    if pl.is_null() {
        return Ok(());
    }
    let owner = pl.instance as usize;
    if s.owner != owner {
        // a new player (a load): a flight of the old one is over
        if let Some(mut f) = s.flight.take() {
            if let Phase::Slide { side } = f.phase {
                unpin(&mut f, side);
            }
            if f.visual.is_some() {
                super::holster::abort_flight(&f.item);
            }
            release_flags();
        }
        s.owner = owner;
        s.known_holds.clear();
    }
    let mut edges = [false; 2];
    let mut opened = [false; 2];
    for side in 0..2 {
        let g = grip_value(side);
        let (now, edge, open) = step_grip(s.grip[side], &mut s.grip_peak[side], &mut s.grip_rearm[side], g);
        edges[side] = edge;
        opened[side] = open;
        s.grip[side] = now;
    }
    let forced = s.dev_catch.take();
    if let Some(side) = forced {
        edges[side] = true;
    }
    let ds = draw_side();
    if s.flight.is_some()
        && (cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.load(Relaxed)
            || s.flight.as_ref().is_some_and(|f| super::weapon::is_blackwall_force_item_id(f.item[0])))
    {
        if let Some(mut f) = s.flight.take() {
            if let Phase::Slide { side } = f.phase {
                unpin(&mut f, side);
            }
            if f.visual.take().is_some() {
                super::holster::abort_flight(&f.item);
            }
            let fw = f.weapon.lock();
            if !fw.is_null() {
                give_back(&fw, &pl, f.hold);
            }
            release_flags();
            s.samples.clear();
            clear_hand_motions(s);
            s.armed = false;
            log!("[GunFlight] cancelled flight while BlackwallForce is active ({})\n", f.family);
        }
        return Ok(());
    }
    if s.flight.is_some() {
        let phase = s.flight.as_ref().map(|f| f.phase);
        match phase {
            // a grip closing near it takes it immediately; if closed early outside reach, keep the CATCH_BUFFER window
            // open and catch the instant it enters reach (VR grabInputBuffer)
            Some(Phase::Flying) => {
                // If another weapon has already been drawn into the hand (visual handed off to holster copy),
                // let the thrown weapon finish its flight & impact uninterrupted without stealing catch grips.
                let handed_off = s.flight.as_ref().is_some_and(|f| f.visual.is_some());
                if !handed_off {
                    let lk = loose_item_key();
                    for side in [ds, 1 - ds] {
                        if forced != Some(side) && s.t < s.no_catch_until[side] {
                            continue;
                        }
                        let near_now = s.flight.as_ref().and_then(|f| palm_pos(side, f).map(|p| reach_to(f, p)));
                        let near_fly = near_now.is_some_and(|(g, b)| g < 0.45 || b < 0.45);
                        if edges[side] {
                            // Never steal a grip press when the player reaches for a DIFFERENT holstered weapon
                            // (e.g. drawing hip pistol right after throwing a rifle!) while the rifle flies away.
                            if !near_fly && super::holster::near_other_holster(side, lk) {
                                continue;
                            }
                            s.catch_until[side] = s.t + CATCH_BUFFER;
                            s.catch_near[side] = (f64::MAX, f64::MAX);
                            CONSUMED[side].store(true, Relaxed);
                        }
                        let open = s.grip[side] && s.t <= s.catch_until[side];
                        if !open && forced != Some(side) {
                            if s.catch_until[side] > 0.0 && s.t > s.catch_until[side] {
                                let (g, b) = s.catch_near[side];
                                log!("[GunFlight] the {} hand closed {:.3} m from the grip, {:.3} m from the barrel: missed\n", if side == 0 { "left" } else { "right" }, g, b);
                                s.catch_until[side] = 0.0;
                            }
                            continue;
                        }
                        if let Some((g, b)) = near_now {
                            let n = &mut s.catch_near[side];
                            *n = (n.0.min(g), n.1.min(b));
                        }
                        let reach = near_now.is_some_and(|(g, b)| g < CATCH_GRIP || b < CATCH_BODY);
                        if (reach || forced == Some(side)) && catch(s, &pl, side) {
                            CONSUMED[side].store(true, Relaxed);
                            s.catch_until = [0.0; 2];
                            break;
                        }
                    }
                }
            }
            Some(Phase::Carried { side }) => {
                // Sample BOTH hands independently so staggered 2H rifle releases never hit a velocity dead zone.
                sample_hand_motion(s, &pl, side);
                sample_hand_motion(s, &pl, 1 - side);
                if let Some(f) = s.flight.as_mut() {
                    let fw = f.weapon.lock();
                    carry_diag(s.t, &fw, side);
                    if let Some((p, q)) = world_pose(&fw) {
                        s.samples.push_back((s.t, p, q));
                        while s.samples.len() > SAMPLE_MAX || s.samples.front().is_some_and(|x| s.t - x.0 > SAMPLE_SPAN) {
                            s.samples.pop_front();
                        }
                        // the body follows the gun in the hand, so a reach and a throw start from where it is
                        f.body.q = q;
                        f.body.p = lb::add(p, lb::qrot(q, f.com));
                    }
                    one_hand_pump(f, s.t, side, s.grip[side]);
                }
                let near = s.flight.as_ref().and_then(|f| palm_pos(ds, f).map(|p| reach_to(f, p)));
                let from_2h = s.flight.as_ref().is_some_and(|f| f.from_two_hand);
                let at_slide = forced != Some(ds) && (super::reload::slide_wants(ds) || (from_2h && super::reload::bolt_near(ds)));
                let at_mag = forced != Some(ds) && (super::reload::mag_wants(ds) || super::reload::belt_mag_wants(ds));
                let holding_mag = super::reload::mag_held_by(ds);
                let can_recatch = forced == Some(ds) || s.t >= s.no_catch_until[ds];
                // On a 2H long gun carried in the support hand, require reaching the pistol grip (`g < CATCH_GRIP`),
                // not anywhere along the receiver/barrel (`b < CATCH_BODY`), so gripping near the bolt never snatches
                // the rifle back prematurely.
                let in_catch = if from_2h {
                    near.is_some_and(|(g, _)| g < CATCH_GRIP)
                } else {
                    near.is_some_and(|(g, b)| g < CATCH_GRIP || b < CATCH_BODY)
                };
                if can_recatch && edges[ds] && !at_slide && !at_mag && !holding_mag && (in_catch || forced == Some(ds)) {
                    // the drawing hand takes it over: preserve continuous 2H foregrip hold if support grip is still held!
                    let keep_2h = from_2h && s.grip[side];
                    cvr_rig::vrik::two_hand::REENGAGE_TWO_HAND.store(keep_2h, Relaxed);
                    cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
                    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                    if catch(s, &pl, ds) {
                        CONSUMED[ds].store(true, Relaxed);
                    }
                } else if !grip_hold() && from_2h && (opened[side] || !s.grip[side]) {
                    // Toggle-grip mode: releasing the left foregrip while carrying a 2H rifle returns it smoothly to the
                    // drawing hand instead of dropping or locking permanently in the left hand.
                    cvr_rig::vrik::two_hand::REENGAGE_TWO_HAND.store(false, Relaxed);
                    cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
                    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                    let _ = catch(s, &pl, ds);
                } else if {
                    let released = if s.flight.as_ref().is_some_and(|f| f.slide_by_trigger) {
                        !super::reload_core::trig_of(side)
                    } else {
                        (opened[side] || !s.grip[side]) && grip_hold()
                    };
                    released
                } {
                    // let go from the other hand: stow if gently released near holster (never stow a fast throw!)
                    cvr_rig::vrik::two_hand::REENGAGE_TWO_HAND.store(false, Relaxed);
                    cvr_rig::vrik::two_hand::CARRY_FOREGRIP_FINGERS.store(false, Relaxed);
                    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                    let fast_throw = recent_hand_speed(s, side).max(recent_hand_speed(s, 1 - side)) > 1.5;
                    let stowed = !fast_throw
                        && s
                            .flight
                            .as_ref()
                            .and_then(|f| {
                                let fw = f.weapon.lock();
                                world_pose(&fw).map(|(p, q)| (f.item, fw, f.hold, p, q))
                            })
                            .is_some_and(|(item, weapon, hold, p, q)| super::holster::release_into_loose(side, &weapon, &item, p, q, || { let _ = give_back(&weapon, &pl, hold); }));
                    let slide_other = s.flight.as_ref().map(|f| f.weapon.lock()).filter(|w| !w.is_null() && super::reload::slide_held_by(w, 1 - side));
                    if let Some(w) = slide_other {
                        native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                        if !slide_over(s, &pl, &w, 1 - side) {
                            relaunch(s, &pl);
                        }
                    } else if stowed {
                        s.flight = None;
                        release_flags();
                        s.samples.clear();
                        clear_hand_motions(s);
                        s.armed = false;
                    } else {
                        relaunch(s, &pl);
                    }
                }
            }
            Some(Phase::Slide { side }) => {
                sample_hand_motion(s, &pl, side);
                if let Some(f) = s.flight.as_mut() {
                    let fw = f.weapon.lock();
                    carry_diag(s.t, &fw, side);
                    if let Some((p, q)) = world_pose(&fw) {
                        s.samples.push_back((s.t, p, q));
                        while s.samples.len() > SAMPLE_MAX || s.samples.front().is_some_and(|x| s.t - x.0 > SAMPLE_SPAN) {
                            s.samples.pop_front();
                        }
                        f.body.q = q;
                        f.body.p = lb::add(p, lb::qrot(q, f.com));
                    }
                    one_hand_rack(f, s.t, side);
                    if let Some(off) = f.pin {
                        pin_hand(side, off);
                    }
                }
                // the other hand closing on it takes it over: by its grip, or by the slide (grip OR trigger-pinch!)
                let o = 1 - side;
                let near = s.flight.as_ref().and_then(|f| palm_pos(o, f).map(|p| reach_to(f, p)));
                let trig_pinch = super::reload_core::trig_of(o)
                    && near.is_some_and(|(_, b)| b < CATCH_BODY)
                    && s.flight.as_ref().is_some_and(|f| is_pistol_slide_family(&f.family));
                if (edges[o] || trig_pinch) && (near.is_some_and(|(g, b)| g < CATCH_GRIP || b < CATCH_BODY) || forced == Some(o)) {
                    let prev_rack = s.flight.as_ref().map_or(0.0, |f| f.rack.0);
                    if let Some(f) = s.flight.as_mut() {
                        unpin(f, side);
                    }
                    super::reload::slide_fingers(side, None);
                    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                    // Preserve `prev_rack` & slide lock-back when handing slide-to-slide! (`catch_with` only clears rack if caught by handle.)
                    if catch_with(s, &pl, o, !edges[o] && trig_pinch, prev_rack) {
                        CONSUMED[o].store(true, Relaxed);
                    }
                } else if {
                    let released = if s.flight.as_ref().is_some_and(|f| f.slide_by_trigger) {
                        !super::reload_core::trig_of(side)
                    } else {
                        (opened[side] || !s.grip[side]) && grip_hold()
                    };
                    released
                } {
                    // let go of the slide: stow if released near its holster, otherwise throw from there
                    if let Some(f) = s.flight.as_mut() {
                        unpin(f, side);
                    }
                    super::reload::slide_fingers(side, None);
                    if let Some(f) = s.flight.as_mut().filter(|f| f.rack.0 > 0.0 || f.rack_open) {
                        let fw = f.weapon.lock();
                        if !fw.is_null() && super::reload::slide_lock_offset(&fw) <= 0.0 {
                            super::reload::one_hand_rack(&fw, 0.0);
                        }
                        f.rack = (0.0, 0.0);
                        f.rack_open = false;
                    }
                    native::<()>("SetVRCarryLeft", &[Value::Int32(0)]);
                    let stowed = s
                        .flight
                        .as_ref()
                        .and_then(|f| {
                            let fw = f.weapon.lock();
                            world_pose(&fw).map(|(p, q)| (f.item, fw, f.hold, p, q))
                        })
                        .is_some_and(|(item, weapon, hold, p, q)| super::holster::release_into_loose(side, &weapon, &item, p, q, || { let _ = give_back(&weapon, &pl, hold); }));
                    if stowed {
                        s.flight = None;
                        release_flags();
                        s.samples.clear();
                        clear_hand_motions(s);
                        s.armed = false;
                    } else {
                        relaunch(s, &pl);
                    }
                }
            }
            _ => {}
        }
        fly(s, &pl, dt);
        if let Some(f) = s.flight.as_mut() {
            let (p, q) = (f.body.p, f.body.q);
            f.ring = f.ring.map(|t| (t - dt).max(0.0));
            note_ringed(f, p, q);
        } else {
            for r in &cvr_rig::vrik::xinput::FINGER_RINGED {
                r.store(false, Relaxed);
            }
        }
        let hand = s.flight.as_ref().and_then(|f| match f.phase {
            Phase::Caught { side, .. } | Phase::Carried { side } | Phase::Slide { side } => Some(side as i32),
            Phase::Flying | Phase::Home { .. } => None,
        });
        LOOSE_HAND.store(hand.unwrap_or(-1), Relaxed);
        cvr_rig::vrik::xinput::WEAPON_HELD_LOOSE.store(hand.is_some(), Relaxed);
        // Only report `GRIP_HAND` once the weapon has finished easing and settled in `Phase::Carried`!
        // Publishing `GRIP_HAND` on frame 0 of `Phase::Caught` allowed `reload::tick` to immediately grab a
        // still-held trigger pinch against the UN-EASED `from` weapon pose, welding the left hand 15-30 cm away!
        let by_grip = s.flight.as_ref().and_then(|f| match f.phase {
            Phase::Carried { side } => Some(side as i32),
            _ => None,
        });
        GRIP_HAND.store(by_grip.unwrap_or(-1), Relaxed);
        // the drawing hand is a free one while the gun is elsewhere (unless visual flight handed off to a holster
        // copy because the player already drew another weapon into their hand!).
        let handed_off = s.flight.as_ref().is_some_and(|f| f.visual.is_some());
        let empty = !handed_off && s.flight.as_ref().is_some_and(|f| !matches!(f.phase, Phase::Caught { side, .. } if side == ds));
        cvr_rig::vrik::xinput::HAND_EMPTY.store(empty, Relaxed);
        return Ok(());
    }
    let weapon = active_weapon(&pl);
    let key = super::belt::entity_hash(&weapon).unwrap_or(0);
    if key != s.armed_key {
        s.armed_key = key;
        s.armed = key != 0 && s.grip[ds];
        s.samples.clear();
        // Self-healing guard: if a previously thrown weapon is drawn again with a stale world-space root
        // localTransform (e.g., an async engine unequip race), restore its clean hand-local hold immediately.
        if !weapon.is_null() {
            if let Ok(id) = m::<[u64; 2]>(&weapon, "GetItemID", &[]) {
                let ik = super::holster::item_key(&id);
                if let (root, Some((lp, lq))) = root_local(&weapon) {
                    if let Some(&known) = s.known_holds.get(&ik) {
                        if root_local_corrupted(lp, known) {
                            log!(
                                "[GunFlight] healing corrupted root localTransform ({:.2}, {:.2}, {:.2}) on re-draw of item {ik:#x}\n",
                                lp[0], lp[1], lp[2]
                            );
                            if !give_back(&weapon, &pl, known) && !root.is_null() {
                                set_local(&root, known.0, known.1);
                            }
                        }
                    } else if lb::len(lp) <= 0.5 {
                        s.known_holds.insert(ik, (lp, lq));
                    }
                }
            }
        }
    }
    if weapon.is_null() {
        return Ok(());
    }
    if let Some((p, q)) = world_pose(&weapon) {
        if s.sample_key != key {
            s.sample_key = key;
            s.samples.clear();
        }
        s.samples.push_back((s.t, p, q));
        while s.samples.len() > SAMPLE_MAX || s.samples.front().is_some_and(|x| s.t - x.0 > SAMPLE_SPAN) {
            s.samples.pop_front();
        }
    }
    note_shape(s, &weapon, key);
    sample_hand_motion(s, &pl, ds);
    sample_hand_motion(s, &pl, 1 - ds);
    if native::<bool>("GetVRTwoHandActive", &[]) == Some(true) {
        s.last_two_hand_at = s.t;
    }
    if s.grip[ds] {
        s.armed = true;
    }
    let given = s.dev_throw.take();
    if given.is_some() {
        if let Some(why) = let_go_refused(&pl, &weapon, ds) {
            log!("[GunFlight] the asked throw refused: {why}\n");
        }
    }
    let two_hand_held = (native::<bool>("GetVRTwoHandActive", &[]) == Some(true) || s.t - s.last_two_hand_at < 0.15)
        && s.grip[1 - ds]
        && !opened[1 - ds];
    let wants = (opened[ds] && s.armed && (grip_hold() || two_hand_held)) || given.is_some();
    if wants && may_let_go(&pl, &weapon, ds) {
        let fast_throw = recent_hand_speed(s, ds).max(recent_hand_speed(s, 1 - ds)) > 1.5;
        // the other hand on the slide keeps it by the slide, the support hand on the fore-end keeps it; otherwise it flies
        if given.is_none() && (s.grip[1 - ds] || super::reload_core::trig_of(1 - ds)) && slide_over(s, &pl, &weapon, 1 - ds) {
        } else if two_hand_held && given.is_none() {
            hand_over(s, &weapon, 1 - ds);
        } else if !grip_hold() && given.is_none() {
            // Toggle-grip mode: never throw/drop on grip release unless explicitly requested.
        } else if given.is_none() && !fast_throw && super::holster::release_into(ds, &weapon) {
            // let go of at its own holster: put away there, as a grip at the holster puts it away
            (s.armed, s.samples) = (false, VecDeque::new());
            clear_hand_motions(s);
        } else if launch(s, &pl, &weapon, given, opened) {
            // Advance immediately on the release frame so the gun leaves the hand without a 1-frame freeze.
            fly(s, &pl, dt);
            let empty = s.flight.as_ref().is_some_and(|f| !matches!(f.phase, Phase::Caught { side, .. } if side == ds));
            cvr_rig::vrik::xinput::HAND_EMPTY.store(empty, Relaxed);
        }
    } else if std::mem::take(&mut s.dev_handover) && may_let_go(&pl, &weapon, ds) {
        hand_over(s, &weapon, 1 - ds);
    }
    Ok(())
}

/// A gun the drawing hand holds alone, the player free to let it go.
fn may_let_go(pl: &Handle, weapon: &Handle, side: usize) -> bool {
    let_go_refused(pl, weapon, side).is_none()
}
/// Why the gun may not be let go of (None: it may).
fn let_go_refused(pl: &Handle, weapon: &Handle, side: usize) -> Option<&'static str> {
    if m::<bool>(weapon, "IsMelee", &[]).unwrap_or(true) {
        return Some("a melee weapon");
    }
    if cvr_rig::vrik::xinput::BLACKWALL_FORCE_ACTIVE.load(Relaxed) || super::weapon::is_blackwall_force_weapon(weapon) {
        return Some("BlackwallForce");
    }
    if super::blade::has_effect_tag(pl, "FirearmsNoUnequipNoSwitch") || super::blade::has_effect_tag(pl, "FirearmsNoUnequip") {
        return Some("FirearmsNoUnequip restriction");
    }
    // not in a vehicle, nor while a scene plays the body
    if shared(31) > 0.5 || native::<bool>("VRSceneOwnsBody", &[]) == Some(true) {
        return Some("in a vehicle or a scene");
    }
    let ts = super::belt::transactions();
    let in_hand = h(&ts, "GetItemInSlot", &[Value::Handle(pl), Value::U64(red4ext_abi::tweakdbid::from_name(&format!("AttachmentSlots.{}", hand_slot(side))))]);
    if in_hand.instance != weapon.instance {
        return Some("not the drawing hand's slot's item");
    }
    let other = h(&ts, "GetItemInSlot", &[Value::Handle(pl), Value::U64(red4ext_abi::tweakdbid::from_name(&format!("AttachmentSlots.{}", hand_slot(1 - side))))]);
    (!other.is_null() && super::menu_rt::is_a(&other, "WeaponObject")).then_some("the other hand's slot holds an item")
}

pub(super) fn tick(dt: f32) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(State::default);
    let dt = f64::from(dt).clamp(0.0, 0.1);
    if let Err(e) = update(s, dt) {
        if s.said < 40 {
            s.said += 1;
            log!("[GunFlight] {e}\n");
        }
    }
}
/// Immediately abort any active flight/carry of a range-loaned weapon so it can never be smuggled out of H10 range.
pub(in crate::mechanics) fn cancel_if_loaned() {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = g.as_mut() else { return };
    if s.flight.as_ref().is_some_and(|f| super::shooting_range::is_loaned(f.item)) {
        if let Some(mut f) = s.flight.take() {
            if let Phase::Slide { side } = f.phase {
                unpin(&mut f, side);
            }
            if f.visual.take().is_some() {
                super::holster::abort_flight(&f.item);
            }
            let pl = super::belt::player();
            let fw = f.weapon.lock();
            if !pl.is_null() && !fw.is_null() {
                give_back(&fw, &pl, f.hold);
            }
            release_flags();
            log!("[GunFlight] cancelled flight of range-loaned weapon {}\n", f.family);
        }
    }
}

/// PlayerPuppet.OnDetach: drop active flight weapon/root/visual handles before the old world tears down.
pub(in crate::mechanics) fn detach() {
    let old_flight;
    let old_sq;
    {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = g.as_mut() {
            old_flight = s.flight.take();
            old_sq = std::mem::replace(&mut s.world.sq, Handle::null());
        } else {
            old_flight = None;
            old_sq = Handle::null();
        }
    }
    let old_handoff = HANDOFF_COPY.lock().ok().and_then(|mut g| g.0.take());
    let old_real = LOOSE_REAL.lock().ok().and_then(|mut g| g.0.take());
    drop((old_flight, old_sq, old_handoff, old_real));
    release_flags();
}

pub(super) fn shutdown() {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(s) = g.as_mut() {
        if let Some(mut f) = s.flight.take() {
            if let Phase::Slide { side } = f.phase {
                unpin(&mut f, side);
            }
            if f.visual.take().is_some() {
                super::holster::abort_flight(&f.item);
            }
            let pl = super::belt::player();
            let fw = f.weapon.lock();
            if !pl.is_null() && !fw.is_null() {
                give_back(&fw, &pl, f.hold);
            }
        }
    }
    release_flags();
    *g = None;
}

/// `gun throw vx vy vz [wx wy wz] [cap n]` (the held gun thrown with that velocity and spin in the world; `gun toss`
/// the same in the player's frame -- x right, y forward, z up; `cap n` captures framegen's inputs n frames into the
/// flight), `gun catch [left|right] [slide [style]]` (the hand closes on it wherever it is; by the slide, that recorded grip),
/// `gun drop [left|right] [m] [roll] [spin]` and `gun finger [left|right] [spin]` (the loose gun put over
/// the palm, or its trigger guard on the index finger), `gun grips [left|right]` (the hand in the gun's frame and the slide's recorded grips), `gun handover` (the support hand keeps it, as
/// when the drawing hand lets go during the two-hand hold), `gun state`, `gun mode 0|1`.
pub(super) fn dev(rest: &str) -> String {
    let a: Vec<&str> = rest.split_whitespace().collect();
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(State::default);
    let f = |i: usize| a.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
    match a.first().copied() {
        Some("throw") | Some("toss") => {
            let (mut v, mut w) = ([f(1), f(2), f(3)], [f(4), f(5), f(6)]);
            if a[0] == "toss" {
                // the player's frame: x right, y forward, z up
                let pl = super::belt::player();
                if let Ok(fw) = m::<[f32; 4]>(&pl, "GetWorldForward", &[]) {
                    let fwd = lb::scale(f3(fw), 1.0 / lb::len(f3(fw)).max(1e-6));
                    let right = lb::cross(fwd, [0.0, 0.0, 1.0]);
                    let to_world = |x: V3| lb::add(lb::add(lb::scale(right, x[0]), lb::scale(fwd, x[1])), [0.0, 0.0, x[2]]);
                    (v, w) = (to_world(v), to_world(w));
                }
            }
            s.dev_throw = Some((v, w));
            s.dev_capture = a.iter().position(|x| *x == "cap").and_then(|i| a.get(i + 1)).and_then(|x| x.parse().ok());
            format!("{} asked", a[0])
        }
        Some("catch") => {
            s.dev_catch = Some(if a.get(1) == Some(&"left") { 0 } else { 1 });
            s.dev_slide = a.get(2) == Some(&"slide");
            s.dev_style = a.get(3).map(|x| x.to_string());
            "catch asked".into()
        }
        Some("parts") => {
            // the weapon's mesh components: name, class, mesh path's hash, enabled, its place in the gun
            let weapon = s.flight.as_ref().map_or_else(|| active_weapon(&super::belt::player()), |f| f.weapon.lock());
            let mut n = 0;
            for c in crate::engine_objects::entity_components(&weapon) {
                let Some(hash) = crate::engine_objects::component_resource(&c) else { continue };
                let name = m::<u64>(&c, "GetName", &[]).map(|x| CName(x).text().to_string()).unwrap_or_default();
                let on = m::<bool>(&c, "IsEnabled", &[]);
                let p = m::<[f32; 4]>(&c, "GetLocalPosition", &[]);
                log!("[dev] part {name} {:#018x} enabled {on:?} at {p:?}\n", hash);
                n += 1;
            }
            if let Some(c) = exact_shape(&weapon) {
                for (p, at, q) in &c.parts {
                    log!("[dev] part shape {:.0} cm3 at {at:.4?} turned {q:.3?}, its box {:.3?} {:.3?}\n", 1e6 * p.volume, p.lo, p.hi);
                }
            }
            format!("{n} mesh parts, shape {:?}", super::hand_collision::weapon_parts(&weapon).map(|p| p.1))
        }
        Some("slidebone") => super::reload::slide_bone_report(),
        Some("relstop") => {
            // A/B: off draws the hand at the script's model-space point (the hand's last solve), as before
            let off = a.get(1) == Some(&"off");
            cvr_rig::vrik::arm::REL_STOP_OFF.store(off, Relaxed);
            format!("stops held in a hand's frame composed in the solve: {}", if off { "OFF (the script's point)" } else { "on" })
        }
        Some("exact") => {
            let off = a.get(1) == Some(&"off");
            super::hand_collision::EXACT_OFF.store(off, Relaxed);
            format!("the gun in a hand met by {}", if off { "its boxes" } else { "its exact shape" })
        }
        Some("drawn") => {
            // the controller and the drawn wrist of that hand in the gun's frame, and their gap (the free hand held off
            // the gun's shape)
            let side = usize::from(a.get(1) != Some(&"left"));
            let weapon = s.flight.as_ref().map_or_else(|| active_weapon(&super::belt::player()), |f| f.weapon.lock());
            let Some((p, q)) = world_pose(&weapon) else { return "no gun".into() };
            let raw = hand_in_gun(side, p, q).map(|m| m.0);
            let drawn = cvr_rig::vrik::hand_shape::drawn(side).map(|h| lb::qrot(lb::qconj(q), lb::sub(h.bones.wrist.0, p)));
            let gap = raw.zip(drawn).map(|(r, d)| 1000.0 * lb::len(lb::sub(r, d)));
            format!("raw {raw:.4?} drawn {drawn:.4?} gap {gap:.0?} mm")
        }
        Some("grips") => {
            // the hand in the gun's frame (the gun in the hand or loose) and every recorded grip of its slide
            let side = usize::from(a.get(1) != Some(&"left"));
            let weapon = s.flight.as_ref().map_or_else(|| active_weapon(&super::belt::player()), |f| f.weapon.lock());
            let Some((p, q)) = world_pose(&weapon) else { return "no gun".into() };
            let Some(met) = hand_in_gun(side, p, q) else { return "no hand".into() };
            let span = slide_span(&weapon);
            let mut out = format!("hand {:.4?} {:.4?} slide {:.3?}", met.0, met.1, span);
            for g in super::reload::slide_grips(&weapon, side, met, span) {
                out.push_str(&format!(" | {} {} {:.4?} {:.4?} {:.0} mm {:.0} deg", g.style, g.pose, g.p, g.q, 1000.0 * g.off, g.turn));
            }
            out
        }
        Some("drop") | Some("finger") => {
            // over the hand / on its index finger: [left|right] [high m] [roll deg] [spin rad/s]
            let side = usize::from(a.get(1) != Some(&"left"));
            let guard = a[0] == "finger";
            s.dev_drop = Some((side, f(2), f(3), if guard { f(2) } else { f(4) }, guard));
            "drop asked".into()
        }
        Some("guard") => {
            // from a hand's index finger (its middle segment) to the middle of the Unity's trigger guard, the player's
            // frame, and the angle between the finger and the guard's axis
            let side = usize::from(a.get(1) != Some(&"left"));
            let weapon = s.flight.as_ref().map_or_else(|| active_weapon(&super::belt::player()), |f| f.weapon.lock());
            let (Some((p, q)), Some(h)) = (world_pose(&weapon), cvr_rig::vrik::hand_shape::drawn(side)) else { return "no gun".into() };
            let pl = super::belt::player();
            let Ok(fw) = m::<[f32; 4]>(&pl, "GetWorldForward", &[]) else { return "no player".into() };
            let fwd = lb::scale(f3(fw), 1.0 / lb::len(f3(fw)).max(1e-6));
            let right = lb::cross(fwd, [0.0, 0.0, 1.0]);
            let g = lb::add(p, lb::qrot(q, [0.0, 0.082, -0.012]));
            let (j1, j2) = (h.bones.joint[0][1].0, h.bones.joint[0][2].0);
            let d = lb::sub(g, lb::scale(lb::add(j1, j2), 0.5));
            let axis = lb::qrot(q, [1.0, 0.0, 0.0]);
            let fing = lb::sub(j2, j1);
            let fl = lb::len(fing).max(1e-6);
            let local = |v: V3| [lb::dot(v, right), lb::dot(v, fwd), v[2]];
            format!("to the guard {:.4?} finger {:.3?} axis {:.3?} angle {:.0}", local(d), local(lb::scale(fing, 1.0 / fl)), local(axis), (lb::dot(fing, axis) / fl).clamp(-1.0, 1.0).acos().to_degrees())
        }
        Some("handover") => {
            s.dev_handover = true;
            "hand-over asked".into()
        }
        Some("mode") => {
            cvr_settings::lc_set!(xrWeaponGripHold, i32::from(a.get(1) != Some(&"0")));
            format!("grip hold {}", grip_hold())
        }
        _ => match &s.flight {
            Some(fl) => format!(
                "{} ({:#x}) {:?} hand {:?} {:#06x} ring {:?} turns {:.2} asleep {} t {:.3} p ({:.3} {:.3} {:.3}) v {:.2} resting {} rays {} impacts {} rack {:.0} mm of {:?} hand v ({:.1} {:.1} {:.1}) bore ({:.2} {:.2} {:.2})",
                fl.family,
                fl.key,
                fl.phase,
                fl.hands.on_hand,
                fl.body.hand_parts,
                fl.ring.map(|r| r > 0.0),
                fl.turns,
                fl.body.asleep.is_some(),
                s.t - fl.started,
                fl.body.p[0],
                fl.body.p[1],
                fl.body.p[2],
                lb::len(fl.body.v),
                fl.body.resting,
                fl.rays,
                fl.impacts,
                1000.0 * fl.rack.0,
                fl.rack_travel,
                fl.carry_vel[0],
                fl.carry_vel[1],
                fl.carry_vel[2],
                lb::qrot(fl.body.q, [0.0, 1.0, 0.0])[0],
                lb::qrot(fl.body.q, [0.0, 1.0, 0.0])[1],
                lb::qrot(fl.body.q, [0.0, 1.0, 0.0])[2]
            ),
            None => format!("in hand, armed {}, grips {:?}, samples {}", s.armed, s.grip, s.samples.len()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_grip_releases_snappily_after_firm_squeeze_without_phantom_recatch() {
        let mut peak = 0.0f32;
        let mut rearm = false;
        // Firm squeeze reaches 0.95 -> adaptive threshold releases as soon as analog drops below 0.72.
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.60), (true, true, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.95), (true, false, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.75), (true, false, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.70), (false, false, true));
        assert_eq!(peak, 0.0);
        assert!(rearm, "rearm must latch while opening fingers are still above GRIP_OPEN (0.35)");
        // Monotonic release frames (0.65 -> 0.58 -> 0.45) must NEVER emit a phantom edge_closed re-catch!
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.65), (false, false, false));
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.58), (false, false, false));
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.45), (false, false, false));
        // Crossing below GRIP_OPEN (0.35) clears rearm so a deliberate new squeeze catches normally.
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.30), (false, false, false));
        assert!(!rearm);
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.60), (true, true, false));

        // Light squeeze (peak 0.65 < 0.80) keeps holding down to 0.35 so a gentle hold never drops early.
        peak = 0.0;
        rearm = false;
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 0.65), (true, true, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.45), (true, false, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.30), (false, false, true));
        assert!(!rearm);

        // Binary fallback (1.0 -> 0.0) opens immediately on frame 0 without latching rearm.
        assert_eq!(step_grip(false, &mut peak, &mut rearm, 1.0), (true, true, false));
        assert_eq!(step_grip(true, &mut peak, &mut rearm, 0.0), (false, false, true));
        assert!(!rearm);
    }

    #[test]
    fn rack_step_closes_slide_after_single_frame_rebound() {
        let travel = 0.045;
        // Frame 1: fast whip peaks at 41 mm (>= 80% of 45 mm) and rebounds to 0.0 within the same frame.
        let (frac1, open1, rearm1) = rack_step(0.0, 0.041, 0.0, travel, false);
        assert!(frac1.is_some_and(|f| (f - 0.041 / travel).abs() < 1e-6));
        assert!(open1, "slide must stay marked open so next frame sends 0.0 home");
        assert!(rearm1);

        // Frame 2: resting at x = 0, peak_x = 0, was = 0, but rack_open = true -> MUST send 0.0 to close slide!
        let (frac2, open2, rearm2) = rack_step(0.0, 0.0, 0.0, travel, open1);
        assert_eq!(frac2, Some(0.0));
        assert!(!open2);
        assert!(!rearm2);

        // Frame 3: settled home -> no redundant calls.
        assert_eq!(rack_step(0.0, 0.0, 0.0, travel, open2), (None, false, false));
    }

    #[test]
    fn vr_throw_keeps_gentle_upward_toss_straight_and_caps_heavy_rifle() {
        // Gentle upward toss (~1.9 m/s straight up) with a 1-frame noisy lateral spike + wrist roll jitter
        // (reproducing the user's real headset log where the old lever term spiked to 2.93 m/s + 0.54 m/s sideways).
        let mut s = Vec::new();
        let vs = [
            (0.00, [0.05, 0.0, 0.4], [0.0, 1.0, 0.0]),
            (0.015, [0.08, 0.0, 1.1], [2.0, 3.0, 1.0]),
            (0.030, [0.10, 0.0, 1.7], [4.0, 8.0, 2.0]),
            (0.045, [0.12, 0.0, 1.9], [10.0, 12.0, 4.0]),
            (0.060, [0.10, 0.0, 1.85], [8.0, 10.0, 3.0]),
            (0.075, [0.08, 0.0, 1.3], [4.0, 5.0, 1.0]),
        ];
        for (t, v, w) in vs {
            s.push((t, v, w, [0.0, 0.0, 1.0]));
        }
        let (vp, wp) = compute_vr_throw(&s, 0.075, 1.0).unwrap();
        assert!(vp[2] > 1.5 && vp[2] < 2.05, "gentle toss must stay ~1.8 m/s upward, got {vp:?}");
        assert!(vp[0].abs() < 0.15 && vp[1].abs() < 0.15, "gentle toss must not drift sideways, got {vp:?}");
        assert!(lb::len(wp) < 10.0, "release spin damped on gentle toss: {wp:?}");

        // Fast throw: heavy rifle (3.5 kg) naturally caps below light pistol (1.0 kg).
        let fast: Vec<_> = (0..8)
            .map(|i| (i as f64 * 0.011, [0.0, 16.0, 2.0], [0.0, 0.0, 0.0], [0.0; 3]))
            .collect();
        let (vf_pistol, _) = compute_vr_throw(&fast, 0.077, 1.0).unwrap();
        let (vf_rifle, _) = compute_vr_throw(&fast, 0.077, 3.5).unwrap();
        assert!(lb::len(vf_pistol) > lb::len(vf_rifle) + 2.5, "pistol {vf_pistol:?} vs rifle {vf_rifle:?}");
    }

    #[test]
    fn one_hand_slide_lock_unlatches_once_and_springs_smoothly_to_battery() {
        let travel = 0.040;
        let lock_dist = 0.036;
        let mut x = lock_dist;
        let mut v = 0.0;
        let mut cur_lock = lock_dist;
        let mut unlock_count = 0;

        // 1. Small tremor (-0.25 m/s) stays latched on the stop (0 unlocks).
        let (x0, v0, _, unl0) = step_slide_spring(x, v, -0.25, 0.0, 0.011, travel, cur_lock);
        assert!(!unl0, "gentle tremor must not unlatch slide stop");
        assert!(x0 >= lock_dist);
        (x, v) = (x0, v0);

        // 2. Crisp jerk (-0.80 m/s) pulls >= 4.5 mm past lock_dist -> unlatches ONCE, then smoothly animates to 0.0!
        let mut positions = Vec::new();
        for frame in 0..16 {
            let hand_v = if frame == 0 { -0.80 } else { 0.0 };
            let (nx, nv, _, unl) = step_slide_spring(x, v, hand_v, 0.0, 0.011, travel, cur_lock);
            if unl {
                unlock_count += 1;
                cur_lock = 0.0;
            }
            positions.push(nx);
            (x, v) = (nx, nv);
        }
        assert_eq!(unlock_count, 1, "slide stop must unlatch exactly once");
        assert!(positions.iter().any(|&p| p > 0.005 && p < lock_dist - 0.005), "slide must visibly animate through mid-stroke: {positions:?}");
        assert!(*positions.last().unwrap() <= 1e-6, "slide must finish cleanly at 0.0 battery: {positions:?}");
    }

    #[test]
    fn pump_flick_profile_cycles_open_then_closes_cleanly() {
        let (f0, d0) = pump_flick_profile(0.0);
        assert_eq!((f0, d0), (0.0, false));
        let (f_mid_open, d_mid_open) = pump_flick_profile(0.0475);
        assert!(!d_mid_open && f_mid_open > 0.4 && f_mid_open < 0.6, "open ramp mid={f_mid_open}");
        let (f_apex, d_apex) = pump_flick_profile(0.110);
        assert_eq!((f_apex, d_apex), (1.0, false));
        let (f_mid_close, d_mid_close) = pump_flick_profile(0.1925);
        assert!(!d_mid_close && f_mid_close > 0.4 && f_mid_close < 0.6, "close ramp mid={f_mid_close}");
        let (f_end, d_end) = pump_flick_profile(0.260);
        assert_eq!((f_end, d_end), (0.0, true));
    }

    #[test]
    fn root_local_corrupted_catches_world_space_offset_only() {
        let hold = ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        assert!(!root_local_corrupted([0.0, 0.0, 0.0], hold));
        assert!(!root_local_corrupted([0.02, -0.05, 0.03], hold));
        assert!(root_local_corrupted([-1420.5, 830.2, 42.1], hold));
        assert!(root_local_corrupted([0.6, 0.0, 0.0], hold));
        // If a weapon legitimately had a large hold offset, do not misclassify it.
        assert!(!root_local_corrupted([1.0, 0.0, 0.0], ([0.8, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])));
    }

    #[test]
    fn abort_visual_for_swap_marks_key_and_clears_loose_flags() {
        cvr_rig::vrik::xinput::WEAPON_LOOSE.store(true, Relaxed);
        cvr_rig::vrik::xinput::HAND_EMPTY.store(true, Relaxed);
        cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.store(0x1234, Relaxed);
        assert!(abort_visual_for_swap(0xABCD).is_none());
        assert_eq!(HANDOFF_ABORT_KEY.load(Relaxed), 0xABCD);
        assert!(!cvr_rig::vrik::xinput::WEAPON_LOOSE.load(Relaxed));
        assert!(!cvr_rig::vrik::xinput::HAND_EMPTY.load(Relaxed));
        assert_eq!(cvr_rig::vrik::xinput::LOOSE_WEAPON_PTR.load(Relaxed), 0);
        set_loose(0, 0);
        assert_eq!(HANDOFF_ABORT_KEY.load(Relaxed), 0);
    }
}
