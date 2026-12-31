//! 1:1 Rust port of Blade Protocol VR 0.9.33 (`d0aad66`) katana/knife runtime behaviors:
//! - `katana_drop.lua::second/slide/homeGrip/pass`: a katana is held where the hands are (`sword_hold.rs` decides,
//!   `sword_grip.rs` applies). The native 2H grip (`two_hand.rs`) stays for the other weapons, and until ours is ready.
//! - `katana.lua`: Knife trigger short-click reversal (`turn`) & `reversed_pose` (0.40 s palm-clearance arc
//!   with `cvr_grasp_*` finger release during the flip + 0.24 / 24 ms haptic).
//! - `katana_drop.lua` + `blade_balance.lua`:
//!   - Pre-release open-palm / index-tip `balance_brace` + `sword_pair::set_wipe_offset` pad stop (`0.19 / 22 ms`).
//!   - Melee free-drop in weapon-grip-hold mode (`xrWeaponGripHold != 0`): real `WeaponObject` detached via
//!     `VRDetachFromSlot`, sub-stepped (`1/72 s`) rigid-bar flight + inverted-pendulum balance (`1/144 s`) +
//!     angled upward finger-pop flip launch (`0.34 / 30 ms`), mid-air knife catch (`0.22 m` press / `0.12 m` catch /
//!     `75 ms` buffer), floor rest with `0.5 s` support recheck & `floor_reach` (`0.85 m` down + `0.22 m` controller
//!     gap fallback), `seat` smooth ease back into the exact game `home` pose, `return` stow when `> 8 m` away or `> 6 m` fall.
//!   - Native `holster.rs` copy-handoff bridge (`loose_item_key`, `loose_world_pose`, `handoff_visual_copy`,
//!     `abort_visual_for_swap`, `hand_claims_grip`, `vetoes_stow`) using lock-free leaf atomics & leaf mutexes.

use super::planted_blade::EmbeddedSurfaceBlade;
use crate::mechanics::blade::pierce;
use super::balance::{
    balance_brace, balance_contact, balance_land, balance_slow, balance_step, drop_step, finite3,
    handle_gap, qinv, qnlerp, qnorm, read_balance_pads, throw_of, BalanceContact, BalancePads,
    BalancePart, BladeHold, DropShape, Pose, RigidBlade, KATANA_DROP_SHAPE, KNIFE_DROP_SHAPE, Q_ID,
};
use super::sword_grip::{self, GripFrame, GripOut, SwordGrip};
use super::sword_hold::{aim_keeps_trigger, lead_opens, Opening};
use super::{
    len3, play_haptic, qmul, qrot, raycast_group, raycast_static, sub3, v3_add, v3_mul, TraceHit,
};
use crate::mechanics::gun_flight;
use crate::mechanics::holster;
use crate::script_call::{call_native, method, Value};
use cvr_rig::vrik::cyberware_natives::HandWorldSnapshot;
use cvr_rig::vrik::sword_pair;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

// Exact `katana.lua` constants
const KNIFE_HANDLE_Z: f32 = -0.040;
const TURN_TIME: f32 = 0.40;
const SWORD_PALM: f32 = -0.055;

// Exact `katana_drop.lua` constants
const GRIP_ON: f32 = 0.60;
const GRIP_OFF: f32 = 0.40;
const HOLSTER_NEAR: f32 = 0.34;
const HOLSTER_WAIT: f64 = 0.50;
const DRAW_TIME: f64 = 2.0;
const REST_SPEED: f32 = 0.16;
const REST_SPIN: f32 = 0.8;
const REST_TIME: f64 = 0.25;
const REACH: f32 = 0.30;
const CLAIM: f32 = 0.35;
const REACH_DOWN: f32 = 0.85;
const APPROACH: f32 = 0.12;
const PICKUP_WAIT: f64 = 0.28;
const CONTROLLER_GAP: f32 = 0.22;
const FAR: f32 = 8.0;
const MAX_FALL: f32 = 6.0;
const SUPPORT_CHECK: f64 = 0.50;
const MAX_FLIGHT: f64 = 6.0;
const SEAT_TIME: f64 = 0.16;
/// The hand goes to the handle of a blade that stays in a body (`BladeConstraint::SEAT_MS`), then has it, s.
const REACH_TIME: f64 = 0.13;
const ATTACH_TRIES: f64 = 0.35;
const RETURN_WAIT: f64 = 2.0;

// ---------------------------------------------------------------------------
// Leaf lock-free / leaf-mutex bridge for `holster.rs` (zero lock inversion!)
// ---------------------------------------------------------------------------

static LOOSE_ITEM_KEY: AtomicU64 = AtomicU64::new(0);
static ACTIVE_LOOSE: AtomicBool = AtomicBool::new(false);
static REAL_WEAPON_LOOSE: AtomicBool = AtomicBool::new(false);
static KNIFE_TURNING: AtomicBool = AtomicBool::new(false);
static KNIFE_OWNS_TRIGGER: AtomicBool = AtomicBool::new(false);
static CLAIM_GRIP: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static VETO_STOW: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static LOOSE_POSE: Mutex<Option<(u64, [f64; 3], [f64; 4])>> = Mutex::new(None);

struct HandoffCopy(Option<(u64, Handle)>);
// SAFETY: engine Handles created & consumed strictly on game main thread.
unsafe impl Send for HandoffCopy {}
static HANDOFF_COPY: Mutex<HandoffCopy> = Mutex::new(HandoffCopy(None));

struct LooseReal(Option<(u64, WeakHandle, ([f64; 3], [f64; 4]))>);
// SAFETY: engine WeakHandles created, locked & dropped strictly on game main thread.
unsafe impl Send for LooseReal {}
static LOOSE_REAL: Mutex<LooseReal> = Mutex::new(LooseReal(None));

static HANDOFF_ABORT_KEY: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn loose_item_key() -> Option<u64> {
    let k = LOOSE_ITEM_KEY.load(Relaxed);
    if k != 0 {
        Some(k)
    } else {
        super::planted_blade::embedded_item_key()
    }
}

#[inline]
pub fn is_active_loose() -> bool {
    ACTIVE_LOOSE.load(Relaxed) || super::planted_blade::is_embedded_active()
}

/// True ONLY while the currently equipped real `WeaponObject` is detached/loose or planted in a wall
/// (false once transferred to a holster visual copy).
#[inline]
pub fn is_real_weapon_loose() -> bool {
    REAL_WEAPON_LOOSE.load(Relaxed) || super::planted_blade::is_embedded_real()
}

#[inline]
pub fn is_knife_turning() -> bool {
    KNIFE_TURNING.load(Relaxed)
}

#[inline]
pub fn knife_owns_trigger() -> bool {
    KNIFE_OWNS_TRIGGER.load(Relaxed)
}

#[inline]
pub fn hand_claims_grip(side: usize) -> bool {
    side < 2 && CLAIM_GRIP[side].load(Relaxed) || super::planted_blade::in_reach(side)
}

#[inline]
pub fn vetoes_stow(side: usize) -> bool {
    side < 2 && VETO_STOW[side].load(Relaxed)
}

pub fn loose_world_pose() -> Option<([f64; 3], [f64; 4])> {
    LOOSE_POSE
        .lock()
        .ok()
        .and_then(|g| g.map(|(_, p, q)| (p, q)))
        .or_else(super::planted_blade::embedded_world_pose)
}

/// Called by `holster.rs::handoff_flying_copy` right before `DrawItemRequest` for another weapon
/// while a melee weapon is detached/flying/resting/planted: transfers visual tracking to its holster copy
/// and returns the real detached `WeaponObject` + saved `home` local transform for synchronous restore.
pub fn handoff_visual_copy(item_key: u64, copy_ent: Handle) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
    if LOOSE_ITEM_KEY.load(Relaxed) == item_key && item_key != 0 {
        if let Ok(mut g) = HANDOFF_COPY.lock() {
            g.0 = Some((item_key, copy_ent));
        }
        REAL_WEAPON_LOOSE.store(false, Relaxed);
        return take_loose_real(item_key);
    }
    super::planted_blade::handoff_visual_copy(item_key, copy_ent)
}

/// Called by `holster.rs::handoff_flying_copy` when no holster copy exists for the detached melee weapon.
pub fn abort_visual_for_swap(item_key: u64) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
    if LOOSE_ITEM_KEY.load(Relaxed) == item_key && item_key != 0 {
        HANDOFF_ABORT_KEY.store(item_key, Relaxed);
        REAL_WEAPON_LOOSE.store(false, Relaxed);
        return take_loose_real(item_key);
    }
    super::planted_blade::abort_visual_for_swap(item_key)
}

fn record_loose_real(ik: u64, weapon: &Handle, home: Pose) {
    HANDOFF_ABORT_KEY.store(0, Relaxed);
    if let Ok(mut g) = LOOSE_REAL.lock() {
        g.0 = Some((
            ik,
            WeakHandle::from_handle(weapon),
            (
                [f64::from(home.p[0]), f64::from(home.p[1]), f64::from(home.p[2])],
                [
                    f64::from(home.q[0]),
                    f64::from(home.q[1]),
                    f64::from(home.q[2]),
                    f64::from(home.q[3]),
                ],
            ),
        ));
    }
}

fn take_loose_real(ik: u64) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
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

fn item_key_of(weapon: &Handle) -> u64 {
    if weapon.is_null() {
        return 0;
    }
    crate::mechanics::belt::m::<[u64; 2]>(weapon, "GetItemID", &[]).ok().map_or(0, |id| holster::item_key(&id))
}

fn publish_loose_bridge(ik: u64, pose: Option<Pose>) {
    LOOSE_ITEM_KEY.store(ik, Relaxed);
    ACTIVE_LOOSE.store(ik != 0, Relaxed);
    if let Ok(mut g) = LOOSE_POSE.lock() {
        *g = if ik != 0 {
            pose.map(|p| {
                (
                    ik,
                    [f64::from(p.p[0]), f64::from(p.p[1]), f64::from(p.p[2])],
                    [
                        f64::from(p.q[0]),
                        f64::from(p.q[1]),
                        f64::from(p.q[2]),
                        f64::from(p.q[3]),
                    ],
                )
            })
        } else {
            None
        };
    }
    if ik == 0 {
        if let Ok(mut g) = HANDOFF_COPY.lock() {
            g.0 = None;
        }
        if let Ok(mut g) = LOOSE_REAL.lock() {
            g.0 = None;
        }
        HANDOFF_ABORT_KEY.store(0, Relaxed);
    }
}

fn clear_leaf_flags() {
    KNIFE_TURNING.store(false, Relaxed);
    KNIFE_OWNS_TRIGGER.store(false, Relaxed);
    CLAIM_GRIP[0].store(false, Relaxed);
    CLAIM_GRIP[1].store(false, Relaxed);
    VETO_STOW[0].store(false, Relaxed);
    VETO_STOW[1].store(false, Relaxed);
    publish_loose_bridge(0, None);
}

// ---------------------------------------------------------------------------
// Pure math helpers (`katana.lua::reversedPose`, `katana_drop.lua::fromBody/overHandle`)
// ---------------------------------------------------------------------------

/// 1:1 `katana.lua:126-132`: reversed grip pose (180° around handle center, 36 mm closer guard on knife).
/// `side`: 0 = left, 1 = right.
pub fn reversed_pose(home: Pose, side: usize, sword: bool) -> Pose {
    let s = if side == 0 { -1.0f32 } else { 1.0f32 };
    let q = qnorm(qmul(qmul(home.q, [-1.0, 0.0, 0.0, 0.0]), [0.0, 0.0, s, 0.0])).unwrap_or(home.q);
    if sword {
        return Pose {
            p: v3_add(home.p, qrot(home.q, [0.0, 0.0, 2.0 * SWORD_PALM])),
            q,
        };
    }
    let handle = [0.0, 0.0, KNIFE_HANDLE_Z];
    let center = v3_add(home.p, qrot(home.q, [0.0, 0.0, KNIFE_HANDLE_Z + 0.036]));
    Pose {
        p: sub3(center, qrot(q, handle)),
        q,
    }
}

/// 1:1 `katana_drop.lua:231-236`: point in player body frame (`+X` right, `+Y` forward, `+Z` up from feet).
pub fn from_body(point: [f32; 3], feet: [f32; 3], forward: [f32; 3]) -> Option<[f32; 3]> {
    let n = forward[0].hypot(forward[1]);
    if n < 1e-3 {
        return None;
    }
    let d = sub3(point, feet);
    let (fx, fy) = (forward[0] / n, forward[1] / n);
    Some([d[0] * fy - d[1] * fx, d[0] * fx + d[1] * fy, d[2]])
}

/// Where `point` is from V, for the log.
fn from_player(player: &Handle, point: [f32; 3]) -> Option<[f32; 3]> {
    let [px, py, pz, _]: [f32; 4] = crate::mechanics::belt::m(player, "GetWorldPosition", &[]).ok()?;
    let [fx, fy, fz, _]: [f32; 4] = crate::mechanics::belt::m(player, "GetWorldForward", &[]).ok()?;
    from_body(point, [px, py, pz], [fx, fy, fz])
}

/// Where the game keeps a knife that leaves the hand it armed: read on the knife (`now`) unless it is turned round, or
/// was taken so. `before`: what was known until then.
fn knife_home(reversed: bool, unturned: Option<Pose>, now: Pose, before: Pose) -> Pose {
    match unturned {
        None if !reversed => now,
        Some(home) if reversed => home,
        _ => before,
    }
}

#[inline]
fn over_handle(flat: f32, above: f32, margin: f32) -> bool {
    above >= 0.0 && above <= REACH_DOWN + margin && flat <= REACH + margin
}

// ---------------------------------------------------------------------------
// Engine & Grasp helpers
// ---------------------------------------------------------------------------

pub(super) fn read_world_pose(ent: &Handle) -> Option<Pose> {
    let (p, q) = gun_flight::world_pose(ent)?;
    let p3 = [p[0] as f32, p[1] as f32, p[2] as f32];
    let q4 = qnorm([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32])?;
    finite3(p3).then_some(Pose { p: p3, q: q4 })
}

pub(super) fn read_local_pose(weapon: &Handle) -> Option<Pose> {
    let root = holster::root_of(weapon);
    if root.is_null() {
        return None;
    }
    let p: [f32; 4] = unsafe { method(root.instance, "GetLocalPosition", &[]) }?;
    let q: [f32; 4] = unsafe { method(root.instance, "GetLocalOrientation", &[]) }?;
    let p3 = [p[0], p[1], p[2]];
    let q4 = qnorm(q)?;
    finite3(p3).then_some(Pose { p: p3, q: q4 })
}

pub(super) fn write_local_pose(weapon: &Handle, pose: Pose) -> bool {
    let root = holster::root_of(weapon);
    if root.is_null() || !finite3(pose.p) {
        return false;
    }
    let Some(q) = qnorm(pose.q) else { return false };
    gun_flight::set_local(
        &root,
        [f64::from(pose.p[0]), f64::from(pose.p[1]), f64::from(pose.p[2])],
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
    )
}

fn place_world_pose(ent: &Handle, pose: Pose) -> bool {
    if ent.is_null() || !finite3(pose.p) {
        return false;
    }
    let Some(q) = qnorm(pose.q) else { return false };
    gun_flight::place(
        ent,
        [f64::from(pose.p[0]), f64::from(pose.p[1]), f64::from(pose.p[2])],
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
    )
}

fn detach_slot(ent: &Handle) -> bool {
    if ent.is_null() {
        return false;
    }
    unsafe { call_native::<bool>("VRDetachFromSlot", &[Value::Handle(ent)]) == Some(true) }
}

fn attach_hand(ent: &Handle, player: &Handle, side: usize) -> bool {
    if ent.is_null() || player.is_null() {
        return false;
    }
    let slots = gun_flight::slot_component(player);
    gun_flight::attach_to_hand(ent, &slots, side)
}

pub(super) fn raw_controller_world(side: usize) -> Option<[f32; 3]> {
    let v = unsafe { call_native::<[f32; 4]>("VRHandRawWorld", &[Value::Int32(side as i32)]) }?;
    if v[3] >= 0.5 && finite3([v[0], v[1], v[2]]) {
        Some([v[0], v[1], v[2]])
    } else {
        None
    }
}

fn dir_world_to_model(dir_world: [f32; 3]) -> Option<[f32; 3]> {
    let mut bpos = [0.0f32; 3];
    let mut brot = Q_ID;
    let mut byaw = 0.0f32;
    if !unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) } {
        return None;
    }
    let frot = qnorm(brot)?;
    let v = qrot(qinv(frot), dir_world);
    finite3(v).then_some(v)
}

fn clear_grasp(side: usize) {
    cvr_rig::vrik::grasp::cvr_grasp_clear(side as i32);
}

fn static_world_ray(sq: &Handle, a: [f32; 3], b: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    if sq.is_null() {
        return None;
    }
    let mut tr = TraceHit::default();
    if raycast_group(sq, a, b, "Static", true, false, &mut tr) && !tr.is_flesh {
        return Some((tr.pos, tr.normal));
    }
    tr = TraceHit::default();
    if raycast_group(sq, a, b, "Terrain", true, false, &mut tr) && !tr.is_flesh {
        return Some((tr.pos, tr.normal));
    }
    tr = TraceHit::default();
    // Static only: this preset also sees V's own body, which would carry the blade that has just left the hand.
    if raycast_static(sq, a, b, "Bullet logic", &mut tr) && !tr.is_flesh {
        return Some((tr.pos, tr.normal));
    }
    None
}

/// What a falling blade lands on: the scenery, a car, furniture. Never a body nor a weapon.
fn landing_ray(sq: &Handle, a: [f32; 3], b: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    let fixed = static_world_ray(sq, a, b);
    let near = fixed.map_or(b, |(p, _)| p);
    super::surface_stab::solid_between(a, near).map(|h| (h.pos, h.normal)).or(fixed)
}

/// Whether we said the hand is empty: `gun_flight` says it for the guns, with the same flags.
static HAND_FREED: AtomicBool = AtomicBool::new(false);

/// Tell the rig that the hand let go of this blade: open fingers, no weapon in it. 0: nothing is out of the hand.
pub(super) fn free_hand(blade: usize) {
    use cvr_rig::vrik::xinput::{HAND_EMPTY, LOOSE_WEAPON_PTR, WEAPON_LOOSE};
    if blade == 0 && !HAND_FREED.swap(false, Relaxed) {
        return;
    }
    if blade != 0 {
        HAND_FREED.store(true, Relaxed);
    }
    LOOSE_WEAPON_PTR.store(blade, Relaxed);
    WEAPON_LOOSE.store(blade != 0, Relaxed);
    HAND_EMPTY.store(blade != 0, Relaxed);
}

// ---------------------------------------------------------------------------
// State structures
// ---------------------------------------------------------------------------

#[derive(Default)]
struct KnifeTurn {
    home: Option<Pose>,
    reversed_pose: Option<Pose>,
    at: Option<f64>,
    down: Option<f64>,
    ready: bool,
    turned: bool,
    turn_side: f32,
    fingers: bool,
    reversed: bool,
    refused: bool,
    prev_pos: Option<([f32; 3], [f32; 3])>,
}

#[derive(Default, Clone, Copy)]
struct GripSpot {
    closed: bool,
    at: f64,
    p: Option<[f32; 3]>,
}

struct OpenRelease {
    at: f64,
    v: Option<[f32; 3]>,
    w: Option<[f32; 3]>,
}

#[derive(Default, Clone, Copy)]
struct LooseHand {
    closed: bool,
    pressed: bool,
    p: Option<[f32; 3]>,
    gap: Option<f32>,
    approach: bool,
    near: bool,
    pick_at: Option<f64>,
    catch_at: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LooseMode {
    Fly,
    Rest,
    Seat,
    Return,
}

/// The hand is free while its blade is in this state, `copy`: another weapon is in it by now.
fn frees_hand(mode: LooseMode, copy: bool) -> bool {
    !copy && mode != LooseMode::Seat
}

struct LooseState {
    weapon: WeakHandle,
    visual_copy: Option<Handle>,
    item_id: [u64; 2],
    item_key: u64,
    side: usize,
    owner: usize,
    mode: LooseMode,
    p: [f32; 3],
    q: [f32; 4],
    at: f64,
    since: f64,
    shape: DropShape,
    measured_tip: Option<[f32; 3]>,
    body: RigidBlade,
    balance: Option<BalanceContact>,
    ignore_palm: f64,
    calm: Option<f64>,
    held_at: Option<f64>,
    struck_at: f64,
    hands: [LooseHand; 2],
    seated_at: Option<f64>,
    from_pose: Pose,
    target_pose: Pose,
    caught_gap: Option<f32>,
    /// It is still in someone: the hand comes to it, until then.
    reach_until: Option<f64>,
    /// How the hand that took a katana holds it; nothing for the game's own place.
    hold: Option<BladeHold>,
    taken: bool,
    returned: bool,
    handoff_left_hand: bool,
    pickup_asked_at: Option<f64>,
}

/// Output consumed by `blade_protocol/mod.rs` every frame.
#[derive(Default, Clone, Copy)]
pub struct KatanaTickOut {
    /// Suppress blade hit/sweep/Chiburi this frame (knife reversal flip or loose weapon).
    pub suppress_blade: bool,
    /// Per-hand Chiburi busy bump (`seconds`).
    pub sword_busy_bump: [f64; 2],
    /// True if loose blade is currently active (flying / resting / balancing / seating).
    pub loose_active: bool,
    /// If player released grip while stabbed into a surface (`surface_stab::can_leave`), requests planting into `planted_blade`.
    pub leave_surface: Option<(usize, Pose, [u64; 2], u64, DropShape, usize, Pose)>,
    /// Exact `init.lua:4982-4984` per-hand busy state for `blade_blood` / `blade_wipe` (kept even when blade stays active!).
    pub busy_for_blood: [bool; 2],
    /// Hand whose trigger moves the grip along the katana: no charged leap with it.
    pub trigger_reserved: Option<usize>,
}

/// Per-frame input context from `blade_protocol/mod.rs`.
pub struct KatanaTickCtx<'a> {
    pub player: &'a Handle,
    pub weapon: &'a Handle,
    pub weapon_eid: u64,
    pub is_katana: bool,
    pub is_knife: bool,
    pub native_side: usize,
    pub snap: &'a HandWorldSnapshot,
    pub triggers: [f32; 2],
    pub grips: [f32; 2],
    pub shared_162: f32,
    pub cloth_active: [bool; 2],
    pub climbing: bool,
    pub air_dive: bool,
    pub surface_stab_can_leave: [bool; 2],
    /// The weapon in hand is planted somewhere; or another one is, and only one blade at a time can be out of hand.
    pub planted_embedded: bool,
    pub other_planted: bool,
    pub hybrid_side: Option<usize>,
    pub dt: f32,
    pub now: f64,
}

pub struct KatanaState {
    weapon_eid: u64,
    item_id: [u64; 2],
    item_key: u64,
    side: usize,
    home_side: usize,
    home: Pose,
    shape: DropShape,
    armed: bool,
    trail: Vec<(f64, [f32; 3], [f32; 4])>,
    grips: [GripSpot; 2],
    spots: [Option<[f32; 3]>; 2],
    open: Option<OpenRelease>,
    pad: Option<BalanceContact>,
    touch_at: f64,
    aim_at: f64,
    turn: KnifeTurn,
    loose: Option<LooseState>,
    grip: SwordGrip,
    real: Option<WeakHandle>,
    /// Entity put away while the other hand carried it: it would come back in that hand's slot.
    stray: u64,
    /// The katana moved in the hand: until then its blade is not a stroke.
    quiet_until: f64,
    // Stats for `bp status`
    pub turn_count: u32,
    pub drop_count: u32,
    pub balance_count: u32,
    pub pop_count: u32,
}

impl Default for KatanaState {
    fn default() -> Self {
        Self {
            weapon_eid: 0,
            item_id: [0, 0],
            item_key: 0,
            side: 1,
            home_side: 1,
            home: Pose::default(),
            shape: KATANA_DROP_SHAPE,
            armed: false,
            trail: Vec::with_capacity(16),
            grips: [GripSpot::default(); 2],
            spots: [None, None],
            open: None,
            pad: None,
            touch_at: 0.0,
            aim_at: -10.0,
            turn: KnifeTurn::default(),
            loose: None,
            grip: SwordGrip::default(),
            real: None,
            stray: 0,
            quiet_until: 0.0,
            turn_count: 0,
            drop_count: 0,
            balance_count: 0,
            pop_count: 0,
        }
    }
}

impl KatanaState {
    pub fn two_handed(&self) -> bool {
        self.grip.paired()
    }

    /// A blade in the other hand back into the slot the game put it in.
    fn give_back(&self, player: &Handle, weapon: &Handle) {
        if !player.is_null() && detach_slot(weapon) && attach_hand(weapon, player, self.home_side) {
            let _ = write_local_pose(weapon, self.home);
        }
    }

    pub fn reset(&mut self) {
        self.clear_pad();
        let fw = self.real.take().filter(|_| sword_grip::carry() >= 0 && self.loose.is_none()).map(|w| w.lock());
        if let Some(fw) = fw.filter(|w| !w.is_null()) {
            self.give_back(&crate::mechanics::belt::player(), &fw);
        }
        self.grip.let_go();
        self.stray = 0;
        if let Some(s) = self.loose.take() {
            if let Some(copy) = s.visual_copy {
                let _ = detach_slot(&copy);
            } else {
                let fw = s.weapon.lock();
                if !fw.is_null() {
                    let pl = crate::mechanics::belt::player();
                    if !pl.is_null() {
                        let _ = detach_slot(&fw);
                        let _ = place_world_pose(&fw, Pose { p: s.p, q: s.q });
                        let _ = attach_hand(&fw, &pl, self.home_side);
                        let _ = write_local_pose(&fw, self.home);
                    }
                }
            }
        }
        if self.turn.fingers {
            clear_grasp(self.side);
        }
        self.turn = KnifeTurn::default();
        self.weapon_eid = 0;
        self.item_id = [0, 0];
        self.item_key = 0;
        self.armed = false;
        self.open = None;
        self.trail.clear();
        sword_pair::set_two_hand_suppress(false);
        clear_leaf_flags();
    }

    /// The blade that is out of the hand, on its own or planted: 0 when the hand has it, or another weapon.
    pub(super) fn out_of_hand(&self) -> usize {
        match self.loose.as_ref() {
            Some(l) if frees_hand(l.mode, l.visual_copy.is_some()) => l.weapon.lock().instance as usize,
            Some(_) => 0,
            None => super::planted_blade::embedded_real_ptr(),
        }
    }

    pub fn summary(&self) -> String {
        let mode = match self.loose.as_ref().map(|l| (l.mode, l.balance.is_some())) {
            Some((LooseMode::Fly, true)) => "balance",
            Some((LooseMode::Fly, false)) => "fly",
            Some((LooseMode::Rest, _)) => "rest",
            Some((LooseMode::Seat, _)) => "seat",
            Some((LooseMode::Return, _)) => "return",
            None if self.turn.at.is_some() => "turn",
            None if self.turn.reversed => "knife_rev",
            None if self.grip.paired() => "two_hands",
            None if self.grip.fitted() => "held",
            None => "native",
        };
        format!(
            "mode={mode} turns={} drops={} bal={} pops={}",
            self.turn_count, self.drop_count, self.balance_count, self.pop_count
        )
    }

    fn clear_pad(&mut self) {
        if let Some(p) = self.pad.take() {
            if p.applied {
                sword_pair::set_wipe_offset((1 - p.side) as i32, None);
            }
        }
    }

    fn stop_spin(&mut self) {
        self.trail.clear();
        self.open = None;
    }

    fn forget(&mut self) {
        self.clear_pad();
        self.stop_spin();
        self.armed = false;
    }

    fn note_grips(&mut self, ctx: &KatanaTickCtx<'_>) {
        let feet = crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldPosition", &[])
            .ok()
            .map(|v| [v[0], v[1], v[2]]);
        let fwd = crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldForward", &[])
            .ok()
            .map(|v| [v[0], v[1], v[2]]);
        for side in 0..2 {
            let g = &mut self.grips[side];
            let val = ctx.grips[side];
            if val < GRIP_OFF {
                g.closed = false;
                continue;
            }
            if g.closed || val < GRIP_ON {
                continue;
            }
            g.closed = true;
            if let (Some(ft), Some(fw)) = (feet, fwd) {
                if ctx.snap.valid && ctx.snap.hand_valid[side] {
                    if let Some(p) = from_body(ctx.snap.hand_world_pos[side], ft, fw) {
                        if p[0].hypot(p[1]) < 0.50 && p[2] > 0.40 && p[2] < 1.90 {
                            g.at = ctx.now;
                            g.p = Some(p);
                        }
                    }
                }
            }
        }
    }

    fn near_holster(&self, side: usize, body_hand: Option<[f32; 3]>) -> bool {
        let Some(p) = body_hand else { return false };
        let home = self.spots[side].unwrap_or([if side == 1 { -0.20 } else { 0.20 }, 0.10, 0.95]);
        len3(sub3(p, home)) <= HOLSTER_NEAR
    }

    /// Keep a reversed knife's local pose intact against REDengine animations (never touches upright game grip).
    fn keep_reversed_knife(&self, weapon: &Handle) {
        if self.loose.is_some() || !self.turn.reversed || self.grip.fitted() {
            return;
        }
        let Some(target) = self.turn.reversed_pose else { return };
        let Some(cur) = read_local_pose(weapon) else { return };
        let qdot = (cur.q[0] * target.q[0]
            + cur.q[1] * target.q[1]
            + cur.q[2] * target.q[2]
            + cur.q[3] * target.q[3])
            .abs();
        if len3(sub3(cur.p, target.p)) >= 0.001 || qdot <= 0.99999 {
            let _ = write_local_pose(weapon, target);
        }
    }

    /// 1:1 `katana.lua:50-120`: Knife trigger short-click reversal (`<= 0.30 s` click, `0.40 s` palm-clearance flip).
    fn tick_knife_turn(
        &mut self,
        weapon: &Handle,
        side: usize,
        now: f64,
        trigger: f32,
        blocked: bool,
    ) -> bool {
        if self.turn.at.is_none() {
            if blocked {
                self.turn.down = None;
                self.turn.ready = false;
            } else if trigger <= 0.30 {
                let down = self.turn.down.take();
                self.turn.ready = true;
                if let Some(d) = down {
                    if now > d && (now - d) <= 0.30 {
                        if self.turn.home.is_none() {
                            let Some(lp) = read_local_pose(weapon) else {
                                return false;
                            };
                            if len3(lp.p) > 0.35 {
                                return false;
                            }
                            self.turn.home = Some(lp);
                            self.turn.turn_side = if self.turn.reversed { -1.0 } else { 1.0 };
                        }
                        self.turn.at = Some(now);
                        self.turn.ready = false;
                    }
                }
            } else if trigger >= 0.60 && self.turn.ready {
                self.turn.down = Some(now);
                self.turn.ready = false;
            }
        }
        let Some(at) = self.turn.at else {
            KNIFE_TURNING.store(false, Relaxed);
            return false;
        };
        let Some(h) = self.turn.home else {
            self.turn.at = None;
            KNIFE_TURNING.store(false, Relaxed);
            return false;
        };
        KNIFE_TURNING.store(true, Relaxed);
        let t = (((now - at) as f32) / TURN_TIME).clamp(0.0, 1.0);
        let u = t * t * (3.0 - 2.0 * t);
        let open = (std::f32::consts::PI * t).sin();
        let s_sign = (if side == 0 { -1.0f32 } else { 1.0f32 }) * self.turn.turn_side;
        let phase = if self.turn.turned { 1.0 - u } else { u };
        let a = std::f32::consts::FRAC_PI_2 * phase;
        let (sa, ca) = (a.sin(), a.cos());
        let mut q = qnorm(qmul(qmul(h.q, [-sa, 0.0, 0.0, ca]), [0.0, 0.0, s_sign * sa, ca])).unwrap_or(h.q);
        let handle = [0.0, 0.0, KNIFE_HANDLE_Z];
        let center = v3_add(
            h.p,
            qrot(
                h.q,
                [
                    -s_sign * 0.034 * open,
                    0.020 * open,
                    KNIFE_HANDLE_Z + 0.008 * open + 0.036 * phase,
                ],
            ),
        );
        let grip_pt = v3_add(
            h.p,
            qrot(h.q, [-s_sign * 0.0185 * open, 0.010 * open, KNIFE_HANDLE_Z]),
        );
        let mut p = sub3(center, qrot(q, handle));
        if t >= 1.0 && self.turn.turned {
            p = h.p;
            q = h.q;
        }
        if !write_local_pose(weapon, Pose { p, q }) {
            self.reset_knife_turn(weapon, side, false);
            return true;
        }
        // Temporarily open fingers around grip box only during the 0.40 s flip animation (`katana.lua` 0.9.33).
        let half = [0.009 + 0.0185 * open, 0.016 + 0.012 * open, 0.050];
        let ok = unsafe {
            cvr_rig::vrik::grasp::cvr_grasp_set(side as i32, 0, half.as_ptr(), grip_pt.as_ptr(), h.q.as_ptr())
        };
        if ok {
            cvr_rig::vrik::grasp::cvr_grasp_pin(side as i32, false);
            cvr_rig::vrik::grasp::cvr_grasp_blend(side as i32, (0.85 * open * open).clamp(0.0, 1.0));
            self.turn.fingers = true;
        }
        if t >= 1.0 {
            self.turn.reversed = !self.turn.reversed;
            self.turn.turned = !self.turn.turned;
            self.turn.at = None;
            self.turn_count += 1;
            KNIFE_TURNING.store(false, Relaxed);
            if self.turn.fingers {
                clear_grasp(side);
                self.turn.fingers = false;
            }
            if !self.turn.turned {
                self.reset_knife_turn(weapon, side, false);
            } else {
                self.turn.reversed_pose = Some(Pose { p, q });
            }
            self.grip.knife_turned(side, Pose { p, q });
            play_haptic(if side == 0 { 1 } else { 2 }, 0.24, 24.0);
        }
        true
    }

    fn reset_knife_turn(&mut self, weapon: &Handle, side: usize, detached: bool) {
        if let Some(home) = self.turn.home {
            if !detached && !weapon.is_null() {
                let _ = write_local_pose(weapon, home);
            }
        }
        if self.turn.fingers {
            clear_grasp(side);
        }
        if self.turn.turned {
            self.turn.reversed = !self.turn.reversed;
        }
        self.turn.home = None;
        self.turn.reversed_pose = None;
        self.turn.at = None;
        self.turn.down = None;
        self.turn.ready = false;
        self.turn.fingers = false;
        self.turn.turned = false;
        self.turn.turn_side = 1.0;
        KNIFE_TURNING.store(false, Relaxed);
    }

    /// Attach the blade to the hand that took it: at the place that hand measured, else at the game's own.
    fn settle_in(&mut self, player: &Handle, now: f64) -> bool {
        let Some(target) = self.loose.as_ref().map(|s| self.seat_of(s)) else { return false };
        let Some(s) = self.loose.as_mut() else { return false };
        let fw = s.weapon.lock();
        if fw.is_null() || !attach_hand(&fw, player, s.side) {
            return false;
        }
        sword_grip::set_carry(s.side, self.home_side);
        let cur_lp = read_local_pose(&fw);
        s.seated_at = Some(now);
        s.target_pose = target;
        let usable = cur_lp.filter(|lp| len3(lp.p) <= 2.0);
        let mut from = usable.unwrap_or(target);
        if s.caught_gap.is_some() || s.reach_until.is_some() {
            let _ = write_local_pose(&fw, target);
            from = target;
        }
        s.from_pose = from;
        true
    }

    /// Its place in the slot of the hand that took it.
    fn seat_of(&self, s: &LooseState) -> Pose {
        match s.hold.as_ref() {
            Some(h) if !s.shape.is_knife || h.follow_slot => sword_grip::seat(s.side, h),
            Some(h) if h.reversed => reversed_pose(self.home, s.side, false),
            _ => self.home,
        }
    }

    /// How the hand that takes a loose blade holds it.
    fn hold_of(&self, side: usize, knife: bool, blade: Pose) -> Option<BladeHold> {
        if knife {
            sword_grip::take_knife(side, self.home_side, self.home, blade)
        } else {
            sword_grip::take_loose(side, blade)
        }
    }

    /// The blade, at `lp` in the slot of `side`, leaves the hand. `home` stays its place in the hand the game armed.
    fn leave_hand(&mut self, side: usize, lp: Pose) {
        if self.shape.is_knife && side == self.home_side {
            self.home = knife_home(self.turn.reversed, self.turn.home, lp, self.home);
        }
        self.grip.let_go();
        if self.turn.fingers {
            clear_grasp(side);
        }
        self.turn = KnifeTurn::default();
        KNIFE_TURNING.store(false, Relaxed);
        self.side = self.home_side;
    }

    /// 1:1 `katana_drop.lua:916-971`: detach real melee weapon into `'fly'` or immediate palm/index `'balance'`.
    fn start_drop(&mut self, player: &Handle, weapon: &Handle, side: usize, now: f64) -> bool {
        if self.loose.is_some() {
            return false;
        }
        let (Some(wp), Some(lp)) = (read_world_pose(weapon), read_local_pose(weapon)) else {
            self.armed = false;
            self.open = None;
            return false;
        };
        self.armed = false;
        let open = self.open.take();
        if len3(lp.p) > 1.5 || !detach_slot(weapon) {
            return false;
        }
        self.leave_hand(side, lp);
        if !place_world_pose(weapon, wp) {
            let _ = attach_hand(weapon, player, self.home_side);
            let _ = write_local_pose(weapon, self.home);
            return false;
        }
        let shape = self.shape;
        let (v, w) = open
            .and_then(|o| o.v.zip(o.w))
            .unwrap_or_else(|| throw_of(&self.trail, &shape));
        let pad = self.pad.take();
        if let Some(p) = pad.filter(|p| p.applied) {
            sword_pair::set_wipe_offset((1 - p.side) as i32, None);
        }
        let measured_tip = pad.map(|p| p.tip);
        self.forget();
        let mut body = RigidBlade {
            c: v3_add(wp.p, qrot(wp.q, shape.center)),
            q: wp.q,
            v,
            w,
            shape,
            touching: false,
            floor: None,
            standing: false,
        };
        let mut balance = None;
        if let Some(mut p) = pad {
            if p.side == 1 - side && now >= p.at && (now - p.at) <= 0.06 && balance_slow(body.v, body.w, body.q, &p) {
                balance_land(&mut body, &mut p);
                p.at = now;
                play_haptic(if p.side == 0 { 1 } else { 2 }, 0.27, 30.0);
                self.balance_count += 1;
                balance = Some(p);
            }
        }
        let ik = self.item_key;
        let item_id = if self.item_id != [0, 0] {
            self.item_id
        } else {
            crate::mechanics::belt::m::<[u64; 2]>(weapon, "GetItemID", &[]).unwrap_or([0, 0])
        };
        record_loose_real(ik, weapon, self.home);
        publish_loose_bridge(ik, Some(wp));
        self.drop_count += 1;
        cvr_host::log!(
            "[blade_protocol] blade let go: hand {side}, {:.2?} from V (right, front, up), speed {v:.2?}, spin {w:.1?}, balanced {}\n",
            from_player(player, wp.p).unwrap_or_default(),
            balance.is_some()
        );
        self.loose = Some(LooseState {
            weapon: WeakHandle::from_handle(weapon),
            visual_copy: None,
            item_id,
            item_key: ik,
            side,
            owner: side,
            mode: LooseMode::Fly,
            p: wp.p,
            q: wp.q,
            at: now,
            since: now,
            shape,
            measured_tip,
            body,
            balance,
            ignore_palm: 0.0,
            calm: None,
            held_at: None,
            struck_at: -1.0,
            hands: [
                LooseHand { closed: true, ..Default::default() },
                LooseHand { closed: true, ..Default::default() },
            ],
            seated_at: None,
            from_pose: self.home,
            target_pose: self.home,
            caught_gap: None,
            reach_until: None,
            hold: None,
            taken: false,
            returned: false,
            handoff_left_hand: false,
            pickup_asked_at: None,
        });
        true
    }

    /// A blade nobody carries any more, from where it was planted.
    pub fn fall(&mut self, emb: EmbeddedSurfaceBlade, wp: Pose, now: f64) {
        let shape = emb.shape;
        (self.item_key, self.item_id, self.shape) = (emb.item_key, emb.item_id, shape);
        (self.home, self.home_side, self.side) = (emb.home_local, emb.home_side, emb.home_side);
        if emb.visual_copy.is_some() {
            // Another weapon is in hand: it is measured again once this one is back.
            self.weapon_eid = 0;
        }
        if emb.visual_copy.is_none() {
            record_loose_real(emb.item_key, &emb.entity.lock(), self.home);
        }
        publish_loose_bridge(emb.item_key, Some(wp));
        self.loose = Some(LooseState {
            weapon: emb.entity,
            visual_copy: emb.visual_copy,
            item_id: emb.item_id,
            item_key: emb.item_key,
            side: emb.home_side,
            owner: emb.home_side,
            mode: LooseMode::Fly,
            p: wp.p,
            q: wp.q,
            at: now,
            since: now,
            shape,
            measured_tip: None,
            body: RigidBlade {
                c: v3_add(wp.p, qrot(wp.q, shape.center)),
                q: wp.q,
                v: [0.0; 3],
                w: [0.0; 3],
                shape,
                touching: false,
                floor: None,
                standing: false,
            },
            balance: None,
            ignore_palm: 0.0,
            calm: None,
            held_at: None,
            struck_at: -1.0,
            hands: Default::default(),
            seated_at: None,
            from_pose: self.home,
            target_pose: self.home,
            caught_gap: None,
            reach_until: None,
            hold: None,
            taken: false,
            returned: false,
            handoff_left_hand: emb.handoff_left_hand,
            pickup_asked_at: None,
        });
    }

    /// `katana_drop.lua::seize`: `side` pulls out a blade that was left planted. `stays`: it is in someone, and slides
    /// there again; the wrist then goes where this says.
    pub fn seize(&mut self, player: &Handle, emb: EmbeddedSurfaceBlade, wp: Pose, side: usize, now: f64, stays: bool) -> Option<Pose> {
        self.fall(emb, wp, now);
        let hold = self.hold_of(side, self.shape.is_knife, wp);
        if let Some(s) = self.loose.as_mut() {
            s.side = if hold.is_some() { side } else { self.home_side };
            (s.hold, s.mode, s.taken) = (hold, LooseMode::Seat, true);
            s.reach_until = (stays && hold.is_some()).then_some(now + REACH_TIME);
        }
        let comes = self.loose.as_ref().filter(|s| s.reach_until.is_some());
        if let Some(wrist) = comes.map(|s| sword_grip::wrist_for(s.side, wp, self.seat_of(s))) {
            return Some(wrist);
        }
        let _ = self.settle_in(player, now);
        None
    }

    /// `katana_drop.lua::pass`: `from` opens while the other hand already holds the katana, which stays where it is.
    fn pass(&mut self, player: &Handle, weapon: &Handle, from: usize, now: f64) -> bool {
        let to = 1 - from;
        self.open = None;
        let near = read_local_pose(weapon).is_some_and(|lp| len3(lp.p) <= 1.5);
        let Some(wp) = read_world_pose(weapon).filter(|_| near) else { return false };
        if !detach_slot(weapon) {
            self.armed = false;
            return false;
        }
        let _ = place_world_pose(weapon, wp);
        let hold = self.grip.pass(from);
        self.forget();
        let ik = self.item_key;
        record_loose_real(ik, weapon, self.home);
        publish_loose_bridge(ik, Some(wp));
        let shape = self.shape;
        self.loose = Some(LooseState {
            weapon: WeakHandle::from_handle(weapon),
            visual_copy: None,
            item_id: self.item_id,
            item_key: ik,
            side: if hold.is_some() { to } else { self.home_side },
            owner: to,
            mode: LooseMode::Seat,
            p: wp.p,
            q: wp.q,
            at: now,
            since: now,
            shape,
            measured_tip: None,
            body: RigidBlade {
                c: v3_add(wp.p, qrot(wp.q, shape.center)),
                q: wp.q,
                v: [0.0; 3],
                w: [0.0; 3],
                shape,
                touching: false,
                floor: None,
                standing: false,
            },
            balance: None,
            ignore_palm: 0.0,
            calm: None,
            held_at: None,
            struck_at: -1.0,
            hands: [
                LooseHand { closed: true, ..Default::default() },
                LooseHand { closed: true, ..Default::default() },
            ],
            seated_at: None,
            from_pose: self.home,
            target_pose: self.home,
            caught_gap: None,
            reach_until: None,
            hold,
            taken: true,
            returned: false,
            handoff_left_hand: false,
            pickup_asked_at: None,
        });
        let _ = self.settle_in(player, now);
        play_haptic(1 << to, 0.45, 35.0);
        true
    }

    /// 1:1 `katana_drop.lua:1191-1502`: advance loose blade (`Fly` / `Balance` / `Rest` / `Seat` / `Return`).
    fn tick_loose(&mut self, ctx: &KatanaTickCtx<'_>, out: &mut KatanaTickOut) {
        if let Some(s) = self.loose.as_mut() {
            if HANDOFF_ABORT_KEY.load(Relaxed) == s.item_key && s.item_key != 0 {
                HANDOFF_ABORT_KEY.store(0, Relaxed);
                self.loose = None;
                publish_loose_bridge(0, None);
                return;
            }
            let handed = HANDOFF_COPY.lock().ok().and_then(|mut g| {
                if g.0.as_ref().is_some_and(|(k, _)| *k == s.item_key) {
                    g.0.take().map(|(_, ent)| ent)
                } else {
                    None
                }
            });
            if let Some(ent) = handed {
                s.visual_copy = Some(ent);
                s.handoff_left_hand = false;
            }
        }

        let Some(mut s) = self.loose.take() else {
            publish_loose_bridge(0, None);
            return;
        };
        let cur_ik = if ctx.weapon.is_null() {
            0
        } else {
            crate::mechanics::belt::m::<[u64; 2]>(ctx.weapon, "GetItemID", &[])
                .ok()
                .map(|id| holster::item_key(&id))
                .unwrap_or(0)
        };
        // Non-holster weapon swap (weapon wheel / hotkeys) while real weapon is loose: hand off to holster copy!
        if s.visual_copy.is_none() && s.item_key != 0 && cur_ik != s.item_key {
            cvr_host::log!("[blade_protocol] loose blade {:x}: {cur_ik:x} is in hand now, its holster copy takes over\n", s.item_key);
            if let Some(copy_ent) = holster::handoff_copy_for(
                s.item_key,
                [f64::from(s.p[0]), f64::from(s.p[1]), f64::from(s.p[2])],
                [f64::from(s.q[0]), f64::from(s.q[1]), f64::from(s.q[2]), f64::from(s.q[3])],
            ) {
                if let Some((fw, hold)) = take_loose_real(s.item_key) {
                    gun_flight::restore_real_weapon(&fw, ctx.player, hold);
                }
                s.visual_copy = Some(copy_ent);
                s.handoff_left_hand = true;
            } else {
                if let Some((fw, hold)) = take_loose_real(s.item_key) {
                    gun_flight::restore_real_weapon(&fw, ctx.player, hold);
                }
                REAL_WEAPON_LOOSE.store(false, Relaxed);
                publish_loose_bridge(0, None);
                return;
            }
        }
        let active_ent = if let Some(ref copy) = s.visual_copy {
            copy.clone()
        } else {
            s.weapon.lock()
        };
        if active_ent.is_null() {
            if s.visual_copy.is_some() && s.item_id != [0, 0] {
                holster::abort_flight(&s.item_id);
            }
            REAL_WEAPON_LOOSE.store(false, Relaxed);
            publish_loose_bridge(0, None);
            return;
        }
        if s.visual_copy.is_some() {
            if cur_ik != s.item_key {
                s.handoff_left_hand = true;
            } else if s.pickup_asked_at.is_some() || s.handoff_left_hand {
                if s.item_id != [0, 0] {
                    holster::abort_flight(&s.item_id);
                }
                REAL_WEAPON_LOOSE.store(false, Relaxed);
                publish_loose_bridge(0, None);
                return;
            }
            if s.pickup_asked_at.is_some_and(|at| (ctx.now - at) > 2.5) {
                if s.item_id != [0, 0] {
                    holster::abort_flight(&s.item_id);
                }
                REAL_WEAPON_LOOSE.store(false, Relaxed);
                publish_loose_bridge(0, None);
                return;
            }
            if s.pickup_asked_at.is_some() {
                let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                REAL_WEAPON_LOOSE.store(false, Relaxed);
                publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                self.loose = Some(s);
                out.suppress_blade = true;
                out.loose_active = true;
                return;
            }
        }

        let dt = ((ctx.now - s.at) as f32).clamp(0.0, 0.10);
        s.at = ctx.now;
        for side in 0..2 {
            let h = &mut s.hands[side];
            h.p = None;
            h.pressed = false;
            h.gap = None;
            h.approach = false;
            let grip = ctx.grips[side];
            if (0.0..=1.0).contains(&grip) {
                let closed = grip >= if h.closed { GRIP_OFF } else { GRIP_ON };
                h.pressed = closed && !h.closed;
                h.closed = closed;
                if ctx.snap.valid && ctx.snap.hand_valid[side] && finite3(ctx.snap.hand_world_pos[side]) {
                    h.p = Some(ctx.snap.hand_world_pos[side]);
                }
            }
            if h.p.is_none() {
                h.near = false;
                if s.mode == LooseMode::Rest {
                    h.closed = true;
                }
            }
            if !h.closed
                || h.p.is_none()
                || h.pick_at.is_some_and(|at| ctx.now < at || (ctx.now - at) > PICKUP_WAIT)
            {
                h.pick_at = None;
            }
            if !h.closed || h.p.is_none() || dt > 0.06 {
                h.catch_at = None;
            }
        }

        match s.mode {
            LooseMode::Return => {
                let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                if (ctx.now - s.since) > RETURN_WAIT {
                    if s.visual_copy.is_some() {
                        if s.item_id != [0, 0] {
                            holster::abort_flight(&s.item_id);
                        }
                        publish_loose_bridge(0, None);
                        return;
                    }
                    s.mode = LooseMode::Seat;
                    s.side = self.home_side;
                    s.hold = None;
                    s.since = ctx.now;
                    s.seated_at = None;
                }
                publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                self.loose = Some(s);
                out.suppress_blade = true;
                out.loose_active = true;
                return;
            }
            LooseMode::Seat => {
                if s.visual_copy.is_some() {
                    publish_loose_bridge(0, None);
                    return;
                }
                if s.seated_at.is_none() && s.reach_until.is_some_and(|until| ctx.now < until) {
                    let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                    publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                    self.loose = Some(s);
                    out.suppress_blade = true;
                    out.loose_active = true;
                    return;
                }
                if s.seated_at.is_none() {
                    self.loose = Some(s);
                    let ok = self.settle_in(ctx.player, ctx.now);
                    let mut s = self.loose.take().unwrap();
                    if !ok && (ctx.now - s.since) > ATTACH_TRIES {
                        if s.returned {
                            publish_loose_bridge(0, None);
                            return;
                        }
                        s.returned = true;
                        s.mode = LooseMode::Return;
                        s.since = ctx.now;
                        s.p[2] -= 30.0;
                        let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                        holster::equip_helper(ctx.player, "VRHolsterMelee");
                    }
                    publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                    self.loose = Some(s);
                    out.suppress_blade = true;
                    out.loose_active = true;
                    return;
                }
                let u = if s.caught_gap.is_some() || s.reach_until.is_some() {
                    1.0f32
                } else {
                    (((ctx.now - s.seated_at.unwrap()) / SEAT_TIME) as f32).clamp(0.0, 1.0)
                };
                let e = u * u * (3.0 - 2.0 * u);
                let to = s.target_pose;
                let cur = Pose {
                    p: v3_add(s.from_pose.p, v3_mul(sub3(to.p, s.from_pose.p), e)),
                    q: qnlerp(s.from_pose.q, to.q, e),
                };
                let _ = write_local_pose(&active_ent, cur);
                if let Some(wp) = read_world_pose(&active_ent) {
                    s.p = wp.p;
                    s.q = wp.q;
                }
                if u >= 1.0 {
                    let _ = write_local_pose(&active_ent, to);
                    self.forget();
                    self.side = s.side;
                    self.armed = s.taken || s.hands[s.side].closed;
                    if s.shape.is_knife && s.hold.is_some_and(|h| h.reversed) {
                        self.turn.reversed = true;
                        self.turn.reversed_pose = Some(to);
                    }
                    self.grip.take(s.hold.filter(|h| !s.shape.is_knife || h.follow_slot));
                    publish_loose_bridge(0, None);
                    return;
                }
                publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                self.loose = Some(s);
                out.suppress_blade = true;
                out.loose_active = true;
                return;
            }
            LooseMode::Fly => {
                let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
                let mut left = dt;
                let mut hardest = 0.0f32;
                let free = 1 - s.owner;
                let free_h = s.hands[free];
                let mut pads: Option<BalancePads> = None;
                let pad_allowed = free_h.p.is_some()
                    && s.calm.is_none()
                    && ctx.shared_162 as i32 != free as i32
                    && ctx.triggers[free] <= 0.35
                    && !ctx.climbing
                    && (s.balance.is_some() || (ctx.now >= s.ignore_palm && len3(s.body.v) < 1.25));
                if pad_allowed {
                    if let Some(mut ps) = read_balance_pads(free, free_h.closed) {
                        if free_h.closed {
                            ps.palm = None;
                        }
                        if ps.palm.is_some() || ps.index.is_some() {
                            pads = Some(ps);
                        }
                    }
                }
                if let Some(mut c) = s.balance {
                    let res = balance_step(&mut s.body, &mut c, pads, dt, |a, b| {
                        landing_ray(&sq, a, b).is_some()
                    });
                    match res {
                        Ok(()) => {
                            s.balance = Some(c);
                            left = 0.0;
                            VETO_STOW[free].store(true, Relaxed);
                        }
                        Err(why) => {
                            if why == "pop" {
                                play_haptic(if free == 0 { 1 } else { 2 }, 0.34, 30.0);
                                self.pop_count += 1;
                                left = 0.0;
                            }
                            s.balance = None;
                            s.since = ctx.now;
                            s.ignore_palm = ctx.now + if why == "pop" { 0.28 } else { 0.20 };
                            pads = None;
                        }
                    }
                }
                while left > 1e-5 {
                    let h = left.min(1.0 / 72.0);
                    let (hit, _, _) = drop_step(&mut s.body, h, |a, b| landing_ray(&sq, a, b));
                    if hit > hardest {
                        hardest = hit;
                    }
                    left -= h;
                }
                s.q = s.body.q;
                s.p = sub3(s.body.c, qrot(s.q, s.shape.center));
                if let Some(ps) = pads {
                    if s.balance.is_none() && !s.body.touching && dt <= 0.08 && s.body.v[2] <= 0.12 {
                        if let Some(mut c) = balance_contact(&s.shape, s.p, s.q, ps, s.measured_tip, None) {
                            if balance_slow(s.body.v, s.body.w, s.body.q, &c) {
                                c.side = free;
                                c.at = ctx.now;
                                balance_land(&mut s.body, &mut c);
                                play_haptic(if free == 0 { 1 } else { 2 }, 0.27, 30.0);
                                self.balance_count += 1;
                                s.balance = Some(c);
                            }
                        }
                    }
                }
                let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                if hardest > 0.8 && (ctx.now - s.struck_at) > 0.12 {
                    s.struck_at = ctx.now;
                    super::play_sound(ctx.player, "w_melee_katana_hit_metal");
                }
                let calm = s.body.touching
                    && !s.body.standing
                    && len3(s.body.v) < REST_SPEED
                    && len3(s.body.w) < REST_SPIN;
                s.calm = if calm { s.calm.or(Some(ctx.now)) } else { None };
                if s.calm.is_some_and(|c0| (ctx.now - c0) >= REST_TIME) && s.body.floor.is_some() {
                    cvr_host::log!(
                        "[blade_protocol] blade at rest: {:.2?} from V (right, front, up) after {:.2} s\n",
                        from_player(ctx.player, s.p).unwrap_or_default(),
                        ctx.now - s.since
                    );
                    s.mode = LooseMode::Rest;
                    s.since = ctx.now;
                } else if s.balance.is_none() && (ctx.now - s.since) > MAX_FLIGHT {
                    if s.body.floor.is_some() {
                        s.mode = LooseMode::Rest;
                    } else {
                        s.mode = LooseMode::Return;
                        s.since = ctx.now;
                        s.p[2] -= 30.0;
                        let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                        if s.visual_copy.is_none() {
                            holster::equip_helper(ctx.player, "VRHolsterMelee");
                        }
                    }
                }
            }
            LooseMode::Rest => {
                let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                if (ctx.now - s.held_at.unwrap_or(s.since)) >= SUPPORT_CHECK {
                    s.held_at = Some(ctx.now);
                    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
                    let c = s.body.c;
                    if landing_ray(&sq, [c[0], c[1], c[2] + 0.05], [c[0], c[1], c[2] - 0.15]).is_none() {
                        s.mode = LooseMode::Fly;
                        s.since = ctx.now;
                        s.calm = None;
                        s.held_at = None;
                        s.body = RigidBlade {
                            c,
                            q: s.q,
                            v: [0.0; 3],
                            w: [0.0; 3],
                            shape: s.shape,
                            touching: false,
                            floor: None,
                            standing: false,
                        };
                    }
                }
            }
        }

        // Far-away auto-return (`> 8 m` or `> 6 m` fall).
        if let Ok(pp) = crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldPosition", &[]) {
            let away = sub3(s.p, [pp[0], pp[1], pp[2]]);
            if len3(away) > FAR || away[2] < -MAX_FALL {
                if s.visual_copy.is_some() {
                    if s.item_id != [0, 0] {
                        holster::abort_flight(&s.item_id);
                    }
                    publish_loose_bridge(0, None);
                    return;
                }
                s.mode = LooseMode::Return;
                s.since = ctx.now;
                s.p[2] -= 30.0;
                let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                holster::equip_helper(ctx.player, "VRHolsterMelee");
                publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                self.loose = Some(s);
                out.suppress_blade = true;
                out.loose_active = true;
                return;
            }
        }

        // Pickup & mid-air knife catch: the blade stays in the hand that took it.
        let grounded = s.mode == LooseMode::Rest
            || (s.mode == LooseMode::Fly && s.calm.is_some() && s.body.floor.is_some());
        let mut best: Option<(usize, f32, bool)> = None;
        for side in 0..2 {
            let skip_idx = s
                .balance
                .is_some_and(|b| b.side == side && b.part == BalancePart::Index);
            let h = &mut s.hands[side];
            let Some(hp) = h.p else { continue };
            if skip_idx {
                continue;
            }
            let (mut gap, flat, above) = handle_gap(s.p, s.q, hp, &s.shape);
            h.gap = Some(gap);
            let mut reach = gap <= REACH;
            let catch = s.mode == LooseMode::Fly && !grounded && s.shape.is_knife;
            if catch {
                if h.pressed && gap <= 0.22 {
                    h.catch_at = Some(ctx.now);
                }
                reach = gap <= 0.12
                    && (h.pressed || h.catch_at.is_some_and(|at| (ctx.now - at) <= 0.075));
            }
            if grounded {
                reach = reach || over_handle(flat, above, 0.0);
                if !reach && over_handle(flat, above, CONTROLLER_GAP) {
                    if let Some(input) = raw_controller_world(side) {
                        if len3(sub3(input, hp)) <= CONTROLLER_GAP {
                            let (dist, across, height) = handle_gap(s.p, s.q, input, &s.shape);
                            if dist <= REACH || over_handle(across, height, 0.0) {
                                reach = true;
                                gap = dist;
                                h.gap = Some(dist);
                            }
                        }
                    }
                }
                h.approach = reach || over_handle(flat, above, APPROACH);
                if !h.approach {
                    h.pick_at = None;
                } else if h.pressed {
                    h.pick_at = Some(ctx.now);
                }
            } else {
                h.pick_at = None;
            }
            if reach && !h.near {
                play_haptic(if side == 0 { 1 } else { 2 }, 0.22, 25.0);
            }
            h.near = reach;
            let claims = (h.pick_at.is_some() || !h.closed)
                && (h.approach || h.gap.is_some_and(|g| g < CLAIM));
            CLAIM_GRIP[side].store(claims, Relaxed);
            if claims {
                // The fist closing on a blade by the kerb is not a hand holding on to the kerb.
                cvr_rig::vrik::physhands::body::note_holster_grip(side);
            }
            if reach
                && (h.pressed || h.pick_at.is_some() || catch)
                && best.is_none_or(|(_, bg, _)| gap < bg)
            {
                best = Some((side, gap, catch));
            }
        }

        let hold = best
            .filter(|_| s.visual_copy.is_none())
            .and_then(|(side, _, _)| self.hold_of(side, s.shape.is_knife, Pose { p: s.p, q: s.q }));
        if let Some((side, _, _)) = best {
            // Without a measure only the armed hand has a known place for the katana.
            if hold.is_none() && side != self.home_side && !s.shape.is_knife && s.visual_copy.is_none() {
                s.hands[side].pick_at = None;
                best = None;
            }
        }
        if let Some((pick_side, gap, catch)) = best {
            if s.visual_copy.is_some() {
                // Exact `planted_blade.lua:273`: re-grabbing a detached copy after weapon swap uses the
                // saved `s.item_id` (NEVER `GetItemID` on `vrp_holster_weapon.ent`) and keeps the copy
                // visible until `cur_ik == s.item_key` (or 2.5 s timeout).
                if s.item_id != [0, 0] {
                    let _ = holster::request_draw_item_id(ctx.player, s.item_id);
                    s.pickup_asked_at = Some(ctx.now);
                    play_haptic(if pick_side == 0 { 1 } else { 2 }, 0.55, 45.0);
                    let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
                    REAL_WEAPON_LOOSE.store(false, Relaxed);
                    publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
                    self.loose = Some(s);
                    out.suppress_blade = true;
                    out.loose_active = true;
                    return;
                }
                play_haptic(if pick_side == 0 { 1 } else { 2 }, 0.55, 45.0);
                publish_loose_bridge(0, None);
                REAL_WEAPON_LOOSE.store(false, Relaxed);
                return;
            }
            s.side = if hold.is_some() { pick_side } else { self.home_side };
            s.hold = hold;
            s.caught_gap = catch.then_some(gap);
            s.balance = None;
            s.mode = LooseMode::Seat;
            s.since = ctx.now;
            s.seated_at = None;
            s.taken = true;
            let _ = place_world_pose(&active_ent, Pose { p: s.p, q: s.q });
            play_haptic(if pick_side == 0 { 1 } else { 2 }, 0.55, 45.0);
            if catch {
                self.loose = Some(s);
                let _ = self.settle_in(ctx.player, ctx.now);
                if let Some(st) = self.loose.as_ref() {
                    publish_loose_bridge(st.item_key, Some(Pose { p: st.p, q: st.q }));
                }
                out.suppress_blade = true;
                out.loose_active = true;
                return;
            }
        }

        REAL_WEAPON_LOOSE.store(s.visual_copy.is_none(), Relaxed);
        publish_loose_bridge(s.item_key, Some(Pose { p: s.p, q: s.q }));
        self.loose = Some(s);
        out.suppress_blade = true;
        out.loose_active = true;
        out.busy_for_blood = [true, true];
    }

    /// Main per-frame Katana & Knife controller.
    pub fn tick(&mut self, ctx: &KatanaTickCtx<'_>) -> KatanaTickOut {
        let mut out = KatanaTickOut::default();
        CLAIM_GRIP[0].store(false, Relaxed);
        CLAIM_GRIP[1].store(false, Relaxed);
        VETO_STOW[0].store(false, Relaxed);
        VETO_STOW[1].store(false, Relaxed);

        self.note_grips(ctx);
        if let Some(s) = self.loose.as_ref().filter(|s| s.taken && s.mode == LooseMode::Seat && s.side < 2) {
            CLAIM_GRIP[s.side].store(true, Relaxed);
        }

        // 1. Active loose weapon (flying / balancing / resting / seating / returning).
        if self.loose.is_some() {
            KNIFE_OWNS_TRIGGER.store(false, Relaxed);
            sword_pair::set_two_hand_suppress(true);
            self.tick_loose(ctx, &mut out);
            // A blade on the ground does not keep another one from cutting.
            let other = |s: &LooseState| s.visual_copy.is_some() && item_key_of(ctx.weapon) != s.item_key;
            if self.loose.as_ref().is_some_and(other) {
                out.suppress_blade = false;
                out.busy_for_blood = [false; 2];
            }
            return out;
        }

        // The native two-hand grip serves every weapon but a blade we hold ourselves (`SwordGrip` says when).
        REAL_WEAPON_LOOSE.store(false, Relaxed);
        let sword = ctx.is_katana && !ctx.is_knife && !ctx.weapon.is_null();
        if !sword && !self.grip.fitted() || ctx.planted_embedded {
            sword_pair::set_two_hand_suppress(false);
        }

        // If the real weapon is currently left planted in a surface, suppress katana drop/spin/flip on it.
        if ctx.planted_embedded {
            KNIFE_OWNS_TRIGGER.store(false, Relaxed);
            out.suppress_blade = true;
            return out;
        }

        // 2. No katana or knife equipped: clear state.
        if !(ctx.is_katana || ctx.is_knife) || ctx.weapon.is_null() {
            KNIFE_OWNS_TRIGGER.store(false, Relaxed);
            if self.weapon_eid != 0 {
                self.forget();
                self.stray = if sword_grip::carry() >= 0 { self.weapon_eid } else { 0 };
                self.real = None;
                self.grip.let_go();
                self.turn = KnifeTurn::default();
                self.weapon_eid = 0;
                self.item_id = [0, 0];
                self.item_key = 0;
                KNIFE_TURNING.store(false, Relaxed);
            }
            return out;
        }

        // 3. Track weapon switch.
        let shape = if ctx.is_knife {
            KNIFE_DROP_SHAPE
        } else {
            KATANA_DROP_SHAPE
        };
        if self.weapon_eid != ctx.weapon_eid {
            self.forget();
            self.grip.let_go();
            self.turn = KnifeTurn::default();
            self.weapon_eid = ctx.weapon_eid;
            self.side = ctx.native_side;
            self.home_side = ctx.native_side;
            self.shape = shape;
            let raw_id = crate::mechanics::belt::m::<[u64; 2]>(ctx.weapon, "GetItemID", &[]).unwrap_or([0, 0]);
            self.item_id = raw_id;
            self.item_key = if raw_id != [0, 0] { holster::item_key(&raw_id) } else { 0 };
            self.real = Some(WeakHandle::from_handle(ctx.weapon));
            self.home = Pose::default();
            if std::mem::take(&mut self.stray) == ctx.weapon_eid {
                self.give_back(ctx.player, ctx.weapon);
            }
            if sword {
                self.home = sword_grip::clean_root(ctx.weapon);
            } else if let Some(lp) = read_local_pose(ctx.weapon) {
                if len3(lp.p) <= 1.5 {
                    self.home = lp;
                }
            }
            if let Some(p) = self.grips[self.side].p {
                if (ctx.now - self.grips[self.side].at) <= DRAW_TIME {
                    self.spots[self.side] = Some(p);
                }
            }
        }

        let side = self.side;
        let free = 1 - side;
        let native_2h = cvr_rig::vrik::two_hand::is_two_hand_active();
        let occupied = ctx.hybrid_side == Some(free)
            || ctx.climbing
            || native_2h
            || ctx.shared_162 as i32 == free as i32;
        let locked = crate::mechanics::blade::pierce::is_pierce_or_lodged(side)
            || ctx.air_dive
            || ctx.shared_162 as i32 == side as i32;

        let held = if sword || self.grip.fitted() {
            let frame = GripFrame {
                weapon: ctx.weapon,
                side,
                native: self.home_side,
                now: ctx.now,
                triggers: ctx.triggers,
                grips: ctx.grips,
                palms: [0, 1].map(|s| {
                    (ctx.snap.valid && ctx.snap.hand_valid[s] && finite3(ctx.snap.hand_world_pos[s]))
                        .then(|| ctx.snap.hand_world_pos[s])
                }),
                occupied,
                locked,
                owned: ctx.shared_162 as i32,
            };
            let held = if sword { self.grip.tick(&frame) } else { self.grip.tick_knife(&frame, self.turn.at.is_some()) };
            for s in 0..2 {
                CLAIM_GRIP[s].store(held.claims[s], Relaxed);
                VETO_STOW[s].store(held.paired || s == side && side != self.home_side, Relaxed);
            }
            if held.moved {
                self.stop_spin();
                self.quiet_until = ctx.now + 0.08;
            }
            out.suppress_blade = ctx.now < self.quiet_until;
            out.sword_busy_bump[side] = if held.lost { 0.55 } else if held.homed { 0.30 } else { 0.0 };
            out.trigger_reserved = held.reserved.then_some(side);
            held
        } else {
            GripOut::default()
        };

        // Keep reversed knife pose intact if flipped (never touches katana or upright knife!).
        if ctx.is_knife {
            self.keep_reversed_knife(ctx.weapon);
        }

        // 4. Knife trigger short-click reversal (`init.lua:6792-6826`).
        if ctx.is_knife {
            let aiming_throw = crate::mechanics::melee_throw::ready(ctx.player, ctx.weapon);
            KNIFE_OWNS_TRIGGER.store(!aiming_throw, Relaxed);
            if aiming_throw {
                self.aim_at = ctx.now;
            }
            let pl_pos = crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2]]);
            let w_pos = read_world_pose(ctx.weapon).map(|wp| wp.p);
            let hand_speed = match (w_pos, pl_pos, self.turn.prev_pos) {
                (Some(p), Some(here), Some((wp, wh))) if ctx.dt > 1e-4 => {
                    self.turn.prev_pos = Some((p, here));
                    len3(sub3(sub3(p, wp), sub3(here, wh))) / ctx.dt
                }
                (Some(p), Some(here), _) => {
                    self.turn.prev_pos = Some((p, here));
                    0.0
                }
                _ => {
                    self.turn.prev_pos = None;
                    0.0
                }
            };
            let turn_busy = native_2h
                || ctx.climbing
                || aim_keeps_trigger(aiming_throw, side, ctx.native_side)
                || ctx.triggers[free] > 0.35
                || (ctx.grips[side] < GRIP_OFF && cvr_settings::lc!(xrWeaponGripHold) != 0)
                || crate::mechanics::blade::pierce::is_pierce_or_lodged(side)
                || hand_speed > 2.4;
            let clicked = ctx.triggers[side] >= 0.60;
            self.turn.refused = clicked && (self.turn.refused || turn_busy);
            if self.tick_knife_turn(ctx.weapon, side, ctx.now, ctx.triggers[side], self.turn.refused || turn_busy) {
                VETO_STOW[side].store(true, Relaxed);
                self.stop_spin();
                out.suppress_blade = true;
                out.busy_for_blood[side] = true;
                return out;
            }
        } else {
            KNIFE_OWNS_TRIGGER.store(false, Relaxed);
        }

        // In someone or in a wall, the blade stays there whichever hand opens, even next to its holster
        // (`init.lua:7105-7110`).
        let planted = ctx.surface_stab_can_leave[side] && !ctx.other_planted;
        if planted {
            VETO_STOW[side].store(true, Relaxed);
        }

        // 5. Watch grip trail, pre-release balance brace, and free-drop (hold-grip mode only).
        if let Some(wp) = read_world_pose(ctx.weapon) {
            if self
                .trail
                .last()
                .is_some_and(|&(t, _, _)| ctx.now <= t || (ctx.now - t) > 0.20)
            {
                self.forget();
            }
            self.trail.push((ctx.now, wp.p, wp.q));
            if self.trail.len() > 12 {
                self.trail.remove(0);
            }
            let grip = ctx.grips[side];
            if grip >= GRIP_ON {
                self.armed = true;
            }

            // Pre-release open-palm / index-tip balance brace (`katana_drop.lua:364-388`)
            let mut old_pad = self.pad.take();
            if old_pad.is_some_and(|o| ctx.now <= o.at || (ctx.now - o.at) > 0.08) {
                if let Some(o) = old_pad.take().filter(|o| o.applied) {
                    sword_pair::set_wipe_offset((1 - o.side) as i32, None);
                }
            }
            let block_pad = occupied
                || locked
                || held.paired
                || held.moved
                || self.turn.at.is_some()
                || (ctx.now - self.aim_at) <= 0.05
                || ctx.cloth_active[side]
                || ctx.triggers[free] > 0.35;
            if self.armed && !block_pad {
                let free_closed = ctx.grips[free] >= GRIP_OFF;
                if let Some(mut pads) = read_balance_pads(free, free_closed) {
                    if free_closed {
                        pads.palm = None;
                    }
                    if pads.palm.is_some() || pads.index.is_some() {
                        let raw = raw_controller_world(side);
                        let loc = crate::mechanics::blade::local_end(ctx.weapon);
                        let measured_tip = (len3([loc[0], loc[1], loc[2]]) >= 0.12).then_some([loc[0], loc[1], loc[2]]);
                        if let Some(mut c) = balance_brace(&shape, wp.p, wp.q, pads, measured_tip, old_pad.as_ref(), raw) {
                            let (v, w) = throw_of(&self.trail, &shape);
                            if balance_slow(v, w, wp.q, &c) {
                                c.side = free;
                                c.at = ctx.now;
                                if c.origin.is_some() && c.depth > 0.0001 {
                                    if let Some(up_m) = dir_world_to_model([0.0, 0.0, 1.0]) {
                                        c.applied = sword_pair::set_wipe_offset(
                                            side as i32,
                                            Some(v3_mul(up_m, c.depth)),
                                        );
                                    }
                                }
                                if old_pad.is_none() && ctx.now >= self.touch_at {
                                    self.touch_at = ctx.now + 0.26;
                                    play_haptic(if free == 0 { 1 } else { 2 }, 0.19, 22.0);
                                }
                                VETO_STOW[side].store(true, Relaxed);
                                self.pad = Some(c);
                            }
                        }
                    }
                }
            }
            if self.pad.is_none_or(|p| !p.applied) {
                if let Some(o) = old_pad.filter(|o| o.applied) {
                    sword_pair::set_wipe_offset((1 - o.side) as i32, None);
                }
            }
            // Exact `init.lua:4982-4984`: report sword/knife busy to blood/wipe (turn, pad, trigger>=0.35, pierce, dive).
            out.busy_for_blood[side] = self.turn.at.is_some()
                || held.paired
                || self.pad.is_some()
                || ctx.triggers[side] >= 0.35
                || crate::mechanics::blade::pierce::is_pierce_or_lodged(side)
                || ctx.air_dive;

            // Free-drop on grip release in weapon-grip-hold mode (never while 2H held or near holster).
            let hold_mode = cvr_settings::lc!(xrWeaponGripHold) != 0
                && super::CFG.drop_katana.load(Relaxed);
            if hold_mode && self.armed && grip < GRIP_OFF && !native_2h {
                let throwing_knife = ctx.is_knife
                    && (crate::mechanics::melee_throw::ready(ctx.player, ctx.weapon)
                        || crate::mechanics::melee_throw::pending(ctx.weapon)
                        || (ctx.now - self.aim_at) <= 0.25);
                if throwing_knife {
                    self.forget();
                } else {
                    if self.open.is_none() {
                        let (v, w) = throw_of(&self.trail, &shape);
                        self.open = Some(OpenRelease {
                            at: ctx.now,
                            v: Some(v),
                            w: Some(w),
                        });
                    }
                    let open_at = self.open.as_ref().unwrap().at;
                    let since = ctx.now - open_at;
                    let in_body = pierce::in_hand_and_body(side);
                    let stays = ctx.air_dive || !in_body && pierce::is_pierce_or_lodged(side);
                    let opening = lead_opens(grip, since, held.paired, held.receiver);
                    if opening == Opening::Held {
                        self.open = None;
                    } else if opening == Opening::Pass && !stays && !planted && !ctx.other_planted {
                        if self.pass(ctx.player, ctx.weapon, side, ctx.now) {
                            pierce::dropped_from_body(side);
                            out.suppress_blade = true;
                            out.loose_active = true;
                            return out;
                        }
                    } else if (opening == Opening::Fall || opening == Opening::Pass) && !stays {
                        let body_hand = crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldPosition", &[])
                            .ok()
                            .zip(crate::mechanics::belt::m::<[f32; 4]>(ctx.player, "GetWorldForward", &[]).ok())
                            .and_then(|(ft, fw)| {
                                (ctx.snap.valid && ctx.snap.hand_valid[side])
                                    .then(|| from_body(ctx.snap.hand_world_pos[side], [ft[0], ft[1], ft[2]], [fw[0], fw[1], fw[2]]))
                                    .flatten()
                            });
                        let holster_waiting = !planted
                            && self.pad.is_none()
                            && side == self.home_side
                            && since < HOLSTER_WAIT
                            && self.near_holster(side, body_hand);
                        if holster_waiting {
                            if let Some(o) = self.open.as_mut() {
                                o.v = None;
                                o.w = None;
                            }
                        } else if !planted
                            && self.pad.is_none()
                            && side == self.home_side
                            && holster::release_into(side, ctx.weapon)
                        {
                            self.forget();
                        } else if planted {
                            // 1:1 `surface_stab.lua:232-246`: leave blade embedded in wall/surface instead of dropping!
                            if let (Some(wp), Some(lp)) = (read_world_pose(ctx.weapon), read_local_pose(ctx.weapon)) {
                                if len3(lp.p) <= 1.5 && detach_slot(ctx.weapon) {
                                    self.leave_hand(side, lp);
                                    let item_id = crate::mechanics::belt::m::<[u64; 2]>(ctx.weapon, "GetItemID", &[])
                                        .unwrap_or([0, 0]);
                                    self.forget();
                                    out.leave_surface = Some((side, wp, item_id, self.item_key, shape, self.home_side, self.home));
                                    out.suppress_blade = true;
                                    return out;
                                }
                            }
                        } else if !ctx.other_planted && self.start_drop(ctx.player, ctx.weapon, side, ctx.now) {
                            pierce::dropped_from_body(side);
                            out.suppress_blade = true;
                            out.loose_active = true;
                            return out;
                        }
                    }
                }
            } else {
                self.open = None;
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversed_pose_flips_sword_around_palm_and_shifts_knife_guard_36mm() {
        let home = Pose::default();
        let sw = reversed_pose(home, 1, true);
        assert!((sw.p[2] - 2.0 * SWORD_PALM).abs() < 1e-5);
        let z_dir = qrot(sw.q, [0.0, 0.0, 1.0]);
        assert!(z_dir[2] < -0.999);

        let kn = reversed_pose(home, 1, false);
        assert!((kn.p[2] - (-0.044)).abs() < 1e-4, "knife reversed z={}", kn.p[2]);
    }

    #[test]
    fn a_hand_is_free_from_the_drop_until_the_blade_comes_back() {
        for mode in [LooseMode::Fly, LooseMode::Rest, LooseMode::Return] {
            assert!(frees_hand(mode, false));
            assert!(!frees_hand(mode, true), "the hand holds another weapon");
        }
        assert!(!frees_hand(LooseMode::Seat, false), "the fingers close on it");
    }

    #[test]
    fn a_knife_that_leaves_the_hand_keeps_its_place_in_the_game() {
        let at = |z: f32| Pose { p: [0.0, 0.0, z], q: Q_ID };
        let (now, before) = (at(0.01), at(0.02));
        assert_eq!(knife_home(false, None, now, before), now, "as the game holds it");
        assert_eq!(knife_home(true, Some(at(0.03)), now, before), at(0.03), "turned round in the hand");
        assert_eq!(knife_home(true, None, now, before), before, "taken the other way round");
        assert_eq!(knife_home(false, Some(at(0.03)), now, before), before, "taken so, then turned upright");
    }

    #[test]
    fn from_body_projects_right_forward_up() {
        let p = from_body([0.20, 0.15, 0.95], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap();
        assert!((p[0] - 0.20).abs() < 1e-5);
        assert!((p[1] - 0.15).abs() < 1e-5);
        assert!((p[2] - 0.95).abs() < 1e-5);
    }

    #[test]
    fn over_handle_matches_floor_pickup_envelope() {
        assert!(over_handle(0.25, 0.50, 0.0));
        assert!(!over_handle(0.25, -0.05, 0.0));
        assert!(!over_handle(0.35, 0.50, 0.0));
        assert!(over_handle(0.35, 0.50, APPROACH));
        assert!(!over_handle(0.20, 0.90, 0.0));
    }
}
