//! Physical data shards (the Immersive VR Data Shard mod's, natively): a shard taken by hand from its case or from
//! where it lies, held in a thumb-to-index pinch, and read by putting it to the neck slot under the ear -- where the
//! game takes it into the inventory and reads it, so the VR Shard Reader shows it. Let go anywhere else, it
//! goes into the inventory to be read later.
//!
//! Reach (reach.rs) finds the shards and owns the grip, the take and the read, as it does food's; this file holds what
//! is the shard's own:
//! - the prop a shard case's shard becomes in the hand (the port's engram, `vrport\engram\vr_engram_default.ent`, the
//!   lobby's), on the hand bone's slot at the pinch place, while the case's own "shard" mesh is hidden; the case's lid
//!   opened by its own animation, and closed again (the animation reset) if the shard goes back (the reach
//!   paused, its hand lost, or the game refusing the take);
//! - the pinch: the game's finger pose of V taking a shard (mq061_00__stand__2h_on_sides__01__take_shard__01, 3.00 s),
//!   through the reload finger layer as the VR healing poses its hand, and the place on the hand bone the shard was
//!   fitted at on the game's skinned first-person arm (the mod's GAME_PLACE: the card slid 2.7 mm, the thumb opened
//!   4.7 deg so both pads rest on it);
//! - the neck slot: the side of the neck, from under the ear (0.08 m below the eyes) to its base (0.20 m), 0.06 m behind
//!   the eyes along the level gaze and 0.07 m to the chosen side (left by default, or right, or either); the shard or
//!   the palm within the read range (12 cm) of it clicks in, and letting go there reads it; a buzz quickens as the hand
//!   nears it from the guidance range (22 cm) in;
//! - the game's "new shard, press to read" notification skipped for a shard read at the neck (game_hooks.rs), since the
//!   reader opens at once;
//! - near a shard case the hand's physics climb is held off, so the grip takes the shard instead of the case's table.
//!
//! Settings (Controls > Weapons & Menus; vrport.ini): xr_shard_neck_side (0 left, 1 right, 2 either), xr_shard_guide,
//! xr_shard_read_range, xr_shard_guide_range.
use super::belt::{native, qmul, qrot, Q, V3};
use super::lobby_spawn as sp;
use crate::script_call::Value;
use cvr_host::log;
use red4ext_abi::handle::Handle;

const PROP: &str = "vrport\\engram\\vr_engram_default.ent";
const PROP_TAG: &str = "VRDataShard";
const ITEM: &str = "item";
const SLOTS: &str = "ItemAttachmentSlots";
/// The hand bones' own slots (0 left, 1 right): the pinch place is measured from the hand bone.
const HAND_BONE: [&str; 2] = ["LeftHand", "RightHand"];
/// Where the shard lies on the RIGHT hand bone (centre, then its turn x, y, z, w); the left hand gets the mirror.
const PINCH_POS: V3 = [-0.116640, 0.021537, 0.056808];
const PINCH_ROT: Q = [0.408244, -0.513262, -0.567660, -0.497655];
/// The fingers round a held shard, parent-local rotations (x, y, z, w) sampled from the game's animation and written
/// under left-hand names; the right hand takes the same numbers under its own names.
const PINCH: [(&str, Q); 19] = [
    ("LeftInHandThumb", [-0.944946, 0.219524, 0.241471, 0.024052]),
    ("LeftInHandIndex", [0.753243, -0.049231, -0.027644, 0.655315]),
    ("LeftInHandMiddle", [0.687868, 0.015176, 0.046883, 0.724161]),
    ("LeftInHandRing", [0.558377, 0.108133, 0.134388, 0.811457]),
    ("LeftInHandPinky", [0.564805, 0.126280, 0.191106, 0.792797]),
    ("LeftHandThumb1", [0.019834, 0.018972, -0.122885, 0.992041]),
    ("LeftHandThumb2", [-0.000021, -0.000002, -0.403243, 0.915093]),
    ("LeftHandIndex1", [0.007979, 0.126093, -0.317599, 0.939770]),
    ("LeftHandIndex2", [-0.000021, -0.000021, -0.470898, 0.882188]),
    ("LeftHandIndex3", [-0.006738, -0.014482, -0.417799, 0.908399]),
    ("LeftHandMiddle1", [0.023313, 0.079186, -0.477905, 0.874524]),
    ("LeftHandMiddle2", [-0.000019, -0.000019, -0.791762, 0.610830]),
    ("LeftHandMiddle3", [-0.000002, 0.000111, -0.261289, 0.965260]),
    ("LeftHandRing1", [0.018672, 0.035865, -0.465386, 0.884184]),
    ("LeftHandRing2", [-0.000019, -0.000019, -0.872721, 0.488219]),
    ("LeftHandRing3", [-0.000402, 0.000045, -0.254042, 0.967193]),
    ("LeftHandPinky1", [0.054593, 0.007270, -0.604382, 0.794789]),
    ("LeftHandPinky2", [-0.000019, -0.000019, -0.795590, 0.605835]),
    ("LeftHandPinky3", [-0.000386, 0.000178, -0.276566, 0.960995]),
];
// The neck slot, measured from the eyes (VRViewWorldPos) along the level gaze: the side of the neck, a line from under
// the ear (Immersive VR Data Shard's point, tuned in game: 0.10 m down, 0.06 m back, 0.07 m to the side) on down to the
// neck's base, so a shard or a palm put anywhere on that side of the neck reads. Not the VR healing's neck model
// (vr_healing.rs PIVOT_FWD / PIVOT_UP, a pivot behind the head for its shoulder zone, private to that file); nothing of
// it is copied or shared here, so the two can be brought together later.
const NECK_TOP: f64 = 0.08;
const NECK_BOTTOM: f64 = 0.20;
const NECK_BACK: f64 = 0.06;
const NECK_SIDE: f64 = 0.07;
/// Near a shard case (m from the palm) the hand's climb is held off.
pub(super) const CASE_CLIMB: f64 = 0.76;
/// The guidance buzz: the gap between buzzes far (at the guidance range) and near (at the read range), their strength.
const GUIDE_GAP_FAR: f64 = 0.35;
const GUIDE_GAP_NEAR: f64 = 0.08;
const GUIDE_AMP_FAR: f32 = 0.15;
const GUIDE_AMP_NEAR: f32 = 0.55;
const GUIDE_MS: f32 = 18.0;

// ---------------------------------------------------------------- the settings
/// The neck side: 0 left (the mod's), 1 right, 2 either.
fn neck_side() -> i32 {
    cvr_settings::lc!(xrShardNeckSide)
}
fn guide_on() -> bool {
    cvr_settings::lc!(xrShardGuide) != 0
}
pub(super) fn read_range() -> f64 {
    f64::from(cvr_settings::lc!(xrShardReadRange))
}
fn guide_range() -> f64 {
    f64::from(cvr_settings::lc!(xrShardGuideRange))
}

// ---------------------------------------------------------------- pure
/// The pinch place on hand `hand`'s bone (1 left, 2 right): the right hand's as fitted, the left hand's its mirror
/// (pos -> -pos, (x, y, z, w) -> (w, z, -y, -x), as the port's grenade and the VR healing mirror theirs).
pub(super) fn pinch_place(hand: usize) -> (V3, Q) {
    if hand == 2 {
        return (PINCH_POS, PINCH_ROT);
    }
    let (p, q) = (PINCH_POS, PINCH_ROT);
    ([-p[0], -p[1], -p[2]], [q[3], q[2], -q[1], -q[0]])
}
/// A pinch bone's name for hand `hand` (1 left, 2 right).
pub(super) fn bone_for(hand: usize, name: &str) -> String {
    match (hand, name.strip_prefix("Left")) {
        (2, Some(rest)) => format!("Right{rest}"),
        _ => name.to_string(),
    }
}
/// The neck slots for the eyes at `eye` facing the level heading `f` (each a line, its top under the ear and its bottom
/// at the neck's base): the left side of the neck, the right, or both.
pub(super) fn neck_slots(eye: V3, f: V3, side: i32) -> Vec<(V3, V3)> {
    let r = [f[1], -f[0], 0.0];
    let at = |s: f64, drop: f64| [eye[0] - f[0] * NECK_BACK + r[0] * s * NECK_SIDE, eye[1] - f[1] * NECK_BACK + r[1] * s * NECK_SIDE, eye[2] - drop];
    let line = |s: f64| (at(s, NECK_TOP), at(s, NECK_BOTTOM));
    match side {
        1 => vec![line(1.0)],
        2 => vec![line(-1.0), line(1.0)],
        _ => vec![line(-1.0)],
    }
}
/// How far the point `p` is from the line from `a` to `b`.
pub(super) fn to_line(p: V3, a: V3, b: V3) -> f64 {
    let ab = sp::sub(b, a);
    let l2 = sp::dot(ab, ab);
    let k = if l2 > 1e-12 { (sp::dot(sp::sub(p, a), ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let d = sp::sub(p, sp::add(a, sp::mul(ab, k)));
    sp::dot(d, d).sqrt()
}
/// The guidance at distance `d` from the slot: the gap to the next buzz and its strength, from the guidance range (slow,
/// soft) to the read range (quick, firm); None outside the guidance range.
pub(super) fn guide_at(d: f64, read: f64, guide: f64) -> Option<(f64, f32)> {
    if d > guide || guide <= read {
        return None;
    }
    let k = ((guide - d) / (guide - read)).clamp(0.0, 1.0);
    Some((GUIDE_GAP_FAR + (GUIDE_GAP_NEAR - GUIDE_GAP_FAR) * k, GUIDE_AMP_FAR + (GUIDE_AMP_NEAR - GUIDE_AMP_FAR) * k as f32))
}

/// How long the hand holding a shard may go unread before the shard goes back (s).
const LOST_FOR: f64 = 2.0;
/// What the hand holding a shard does this frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Hold {
    Held,
    LetGo,
    Lost,
}
/// Held while the grip is closed. A hand that can't be read (`read` false: untracked) says nothing of its grip, so it
/// still holds, until it has gone unread for LOST_FOR.
pub(super) fn hold_of(grip: bool, read: bool, lost_for: f64) -> Hold {
    match (read, grip) {
        (true, false) => Hold::LetGo,
        (true, true) => Hold::Held,
        (false, _) if lost_for > LOST_FOR => Hold::Lost,
        (false, _) => Hold::Held,
    }
}

// ---------------------------------------------------------------- the neck
/// The eyes and the level heading they face, in the world.
fn eyes_level() -> Option<(V3, V3)> {
    let vp = native::<[f32; 4]>("VRViewWorldPos", &[])?;
    if vp[3] < 0.5 {
        return None;
    }
    let vq = native::<[f32; 4]>("VRViewWorldRot", &[])?;
    let q: Q = [f64::from(vq[0]), f64::from(vq[1]), f64::from(vq[2]), f64::from(vq[3])];
    let f = qrot(q, [0.0, 1.0, 0.0]);
    let l = (f[0] * f[0] + f[1] * f[1]).sqrt();
    (l > 1e-4).then(|| ([f64::from(vp[0]), f64::from(vp[1]), f64::from(vp[2])], [f[0] / l, f[1] / l, 0.0]))
}
/// How far the point `p` (the shard or the palm) is from the nearest neck slot of the chosen side(s).
pub(super) fn neck_distance(p: V3) -> Option<f64> {
    let (eye, f) = eyes_level()?;
    neck_slots(eye, f, neck_side()).into_iter().map(|(a, b)| to_line(p, a, b)).reduce(f64::min)
}

// ---------------------------------------------------------------- the hand
/// Each hand's pinch is set (its bones written once, as the VR healing writes its pose once).
static PINCHED: [std::sync::atomic::AtomicBool; 2] = [std::sync::atomic::AtomicBool::new(false), std::sync::atomic::AtomicBool::new(false)];
/// The pinch on hand `hand` (1 left, 2 right): the finger layer owned, the pose set once and blended in every frame; off,
/// let go.
pub(super) fn pinch(hand: usize, on: bool) {
    use std::sync::atomic::Ordering;
    let h = (hand - 1) as i32;
    if !on {
        if PINCHED[hand - 1].swap(false, Ordering::Relaxed) {
            native::<i32>("VRReloadFingerApply", &[Value::Int32(h), Value::Int32(0)]);
            native::<i32>("VRReloadFingerClear", &[Value::Int32(h)]);
            if (super::belt::shared(162) - h as f32).abs() < 0.25 {
                native::<()>("SetVRReloadOwnedHand", &[Value::Int32(-1)]);
            }
        }
        return;
    }
    if !PINCHED[hand - 1].swap(true, Ordering::Relaxed) {
        native::<()>("SetVRReloadOwnedHand", &[Value::Int32(h)]);
        native::<i32>("VRReloadFingerClear", &[Value::Int32(h)]);
        let mut matched = 0;
        for &(name, q) in &PINCH {
            let bone = super::belt::tdb_str(&bone_for(hand, name));
            let slot = native::<i32>("VRReloadFingerSet", &[Value::Int32(h), bone.value(), Value::Float(q[0] as f32), Value::Float(q[1] as f32), Value::Float(q[2] as f32), Value::Float(q[3] as f32)]);
            matched += i32::from(slot.is_some_and(|s| s >= 0));
        }
        log!("[VRShard] the pinch on the {} hand ({matched} of {} bones) (from Rust)\n", if hand == 1 { "left" } else { "right" }, PINCH.len());
    }
    native::<i32>("VRReloadFingerBlend", &[Value::Int32(h), Value::Float(1.0)]);
    native::<i32>("VRReloadFingerApply", &[Value::Int32(h), Value::Int32(1)]);
}
/// A guidance buzz on hand `hand` when it is due (`next`: when), by the hand's distance to the neck slot.
pub(super) fn guide(hand: usize, d: f64, time: f64, next: &mut f64) {
    if !guide_on() || time < *next {
        return;
    }
    if let Some((gap, amp)) = guide_at(d, read_range(), guide_range()) {
        cvr_rig::vrik::haptics::play_continuous(hand as i32, amp, GUIDE_MS);
        *next = time + gap;
    }
}
// ---------------------------------------------------------------- the game's "new shard" notification
/// A shard about to be taken at the neck slot (its record's key) and until when: the game's notification of it as it
/// enters the inventory ("new shard, press to read") is skipped (game_hooks.rs, ShardCollectedInventoryCallback) -- it
/// is being read already.
static NECK_READ: std::sync::Mutex<Option<(u64, std::time::Instant)>> = std::sync::Mutex::new(None);
/// A TweakDBID's own key: its name's hash and length (the low 40 bits; the high 24 are its offset in the table, which
/// one copy of an ID carries and another leaves 0).
fn record_key(tdb: u64) -> u64 {
    tdb & 0xFF_FFFF_FFFF
}
/// The shard of record `tdb` is about to be taken at the neck slot: its notification skipped for the next 2 s.
pub(super) fn expect_neck_read(tdb: u64) {
    *NECK_READ.lock().unwrap_or_else(|p| p.into_inner()) = Some((record_key(tdb), std::time::Instant::now() + std::time::Duration::from_secs(2)));
}
/// The game collects the shard of record `tdb`: true (skip its notification) when it is the one taken at the neck slot.
/// Once.
pub(super) fn quiet_collected(tdb: u64) -> bool {
    let mut g = NECK_READ.lock().unwrap_or_else(|p| p.into_inner());
    let quiet = g.is_some_and(|(key, till)| key == record_key(tdb) && std::time::Instant::now() <= till);
    if quiet {
        *g = None;
        log!("[VRShard] the game's new-shard notification skipped: it is being read (from Rust)\n");
    }
    quiet
}

/// The shard in the neck slot: one firm click on hand `hand` (letting go now reads it).
pub(super) fn slotted(hand: usize) {
    cvr_rig::vrik::haptics::play_continuous(hand as i32, 0.8, 35.0);
}
/// Near a shard case: hand `hand`'s physics climb held off for a moment (renewed while it stays near).
pub(super) fn no_climb(hand: usize) {
    cvr_rig::vrik::physhands::body::suppress_hand_collision(hand - 1, 150);
}

// ---------------------------------------------------------------- the case and its prop
/// A shard case's own shard mesh: shown or hidden.
pub(super) fn case_shard_shown(case: &Handle, on: bool) {
    let c = sp::find_comp(case, "shard");
    if !c.is_null() {
        super::belt::toggle(&c, on);
    }
}
/// Whether the game offers a thing (its Take and Read): off while its shard is in the hand, on again after. That prompt is
/// the "Loot" layer of a container's and a drop's interactions (generic_container_interaction.interaction, a shard case's,
/// and the loot drops'); the others there, its icon's ranges, are the game's to switch.
pub(super) fn offered_by_game(thing: &Handle, on: bool) {
    use super::lobby_rtti::{self as rt, A};
    let ev = super::lobby_ink::new("InteractionSetEnableEvent");
    if ev.is_null() {
        log!("[VRShard] the game's prompt can't be switched: no such event (from Rust)\n");
        return;
    }
    super::menu_rt::hset(&ev, "enable", if on { 1.0 } else { 0.0 });
    if let Some(f) = rt::field(&ev, "layer") {
        // SAFETY: a CName field.
        unsafe { *(f.ptr as *mut u64) = red4ext_abi::cname::CName::hashed("Loot").0 };
    }
    rt::call(thing, "QueueEvent", &[A::H(&ev)]);
}
/// The case's lid opened: by the container's own (OpenContainerWithTransformAnimation, what the game's Take plays), else
/// by its "Open" transform animation as an event (the mod's way).
pub(super) fn open_case(case: &Handle) {
    use super::lobby_rtti::{self as rt, A};
    let own = rt::call(case, "OpenContainerWithTransformAnimation", &[]).is_some();
    if own {
        super::menu_rt::hset(case, "m_wasOpened", 1.0);
    } else {
        let ev = super::lobby_ink::new("gameTransformAnimationPlayEvent");
        if !ev.is_null() {
            if let Some(f) = rt::field(&ev, "animationName") {
                // SAFETY: a CName field.
                unsafe { *(f.ptr as *mut u64) = red4ext_abi::cname::CName::hashed("Open").0 };
            }
            super::menu_rt::hset(&ev, "timeScale", 1.0);
            super::menu_rt::hset(&ev, "looping", 0.0);
            super::menu_rt::hset(&ev, "timesPlayed", 1.0);
            rt::call(case, "QueueEvent", &[A::H(&ev)]);
        }
    }
    log!("[VRShard] the case opened by {} (from Rust)\n", if own { "its own animation" } else { "the Open event" });
}
/// The case's lid shut again (its shard put back): its "Open" transform animation reset to the start
/// (gameTransformAnimationResetEvent), and the case unopened, so the game's own Take opens it again.
pub(super) fn close_case(case: &Handle) {
    use super::lobby_rtti::{self as rt, A};
    let ev = super::lobby_ink::new("gameTransformAnimationResetEvent");
    if !ev.is_null() {
        if let Some(f) = rt::field(&ev, "animationName") {
            // SAFETY: a CName field.
            unsafe { *(f.ptr as *mut u64) = red4ext_abi::cname::CName::hashed("Open").0 };
        }
        rt::call(case, "QueueEvent", &[A::H(&ev)]);
    }
    super::menu_rt::hset(case, "m_wasOpened", 0.0);
}
/// The shard a case's shard becomes in the hand: spawned at the palm, put on the hand bone at the pinch place once it is
/// in the world (`frame`).
pub(super) struct Prop {
    hand: usize,
    id: Option<u64>,
    attached: bool,
    tries: u32,
}
impl Prop {
    pub(super) fn spawn(hand: usize, at: V3, q: Q) -> Prop {
        let id = sp::spawn_tagged(PROP, "", at, q, &[PROP_TAG]);
        if id.is_none() {
            log!("[VRShard] the shard prop could not be spawned (from Rust)\n");
        }
        Prop { hand, id, attached: false, tries: 0 }
    }
    /// Every frame: once the prop is in the world, kinematic and out of the hands' queries, on the hand bone's slot at
    /// the pinch place.
    pub(super) fn frame(&mut self, pl: &Handle) {
        if self.attached || self.id.is_none() || self.tries > 120 {
            return;
        }
        self.tries += 1;
        let e = sp::find_entity(self.id);
        if e.is_null() {
            return;
        }
        let comp = sp::find_comp(&e, ITEM);
        if !comp.is_null() {
            let body = super::lobby_ink::child(&comp, "CreatePhysicalBodyInterface", &[Value::Int32(0)]);
            if !body.is_null() {
                super::lobby_ink::call(&body, "SetIsKinematic", &[Value::Bool(true)]);
                super::lobby_ink::call(&body, "SetIsQueryable", &[Value::Bool(false)]);
            }
        }
        let slots = sp::find_comp(pl, SLOTS);
        let bone = HAND_BONE[self.hand - 1];
        // the root put on the slot first, so the place below is from the bone itself
        if let Some((sp_, sq)) = slot_world(pl, bone) {
            sp::set_world(&e, sp_, sq);
        }
        if slots.is_null() || native::<bool>("VRAttachToSlot", &[Value::Handle(&e), Value::Handle(&slots), sp::cn(bone)]) != Some(true) {
            return;
        }
        self.attached = true;
        let (lp, lq) = pinch_place(self.hand);
        let root = sp::find_comp(&e, "root");
        let placed = if root.is_null() { super::reload_core::set_local(&comp, lp, lq) } else { super::reload_core::set_local(&root, lp, lq) };
        log!("[VRShard] the shard on the {bone} slot at the pinch place ({placed}) (from Rust)\n");
    }
    /// Where the prop (the shard in the hand) is now.
    pub(super) fn world_pos(&self) -> Option<V3> {
        let e = sp::find_entity(self.id);
        if e.is_null() {
            return None;
        }
        let p = super::lobby_ink::get::<[f32; 4]>(&e, "GetWorldPosition", &[])?;
        Some([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
    }
    /// Gone: off the slot and despawned.
    pub(super) fn remove(self) {
        let e = sp::find_entity(self.id);
        if self.attached && !e.is_null() {
            native::<bool>("VRDetachFromSlot", &[Value::Handle(&e)]);
        }
        sp::delete(self.id);
    }
}
/// A slot of the player's ItemAttachmentSlots in the world (position, turn).
fn slot_world(pl: &Handle, slot: &str) -> Option<(V3, Q)> {
    #[repr(C, align(16))]
    #[derive(Default)]
    struct WorldTransform {
        pos: [i32; 3],
        _pad: i32,
        ori: [f32; 4],
    }
    let comp = sp::find_comp(pl, SLOTS);
    if comp.is_null() {
        return None;
    }
    let mut wt = WorldTransform::default();
    // SAFETY: the slot component; the transform's storage for the out parameter.
    let ok = unsafe {
        crate::script_call::method::<bool>(comp.instance, "GetSlotTransform", &[sp::cn(slot), Value::Out((&mut wt as *mut WorldTransform).cast())])
    };
    if ok != Some(true) {
        return None;
    }
    // WorldPosition: fixed point, 1/131072 m (as holster.rs, belt.rs and the VR healing read it)
    const FIXED: f64 = 1.0 / 131_072.0;
    let p = [f64::from(wt.pos[0]) * FIXED, f64::from(wt.pos[1]) * FIXED, f64::from(wt.pos[2]) * FIXED];
    let q = [f64::from(wt.ori[0]), f64::from(wt.ori[1]), f64::from(wt.ori[2]), f64::from(wt.ori[3])];
    Some((p, q))
}
/// The pinch place in the world for hand `hand` (where a held loose shard is put): its bone's slot times the place.
pub(super) fn pinch_world(pl: &Handle, hand: usize) -> Option<(V3, Q)> {
    let (sp_, sq) = slot_world(pl, HAND_BONE[hand - 1])?;
    let (lp, lq) = pinch_place(hand);
    Some((sp::add(sp_, qrot(sq, lp)), qmul(sq, lq)))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn the_left_pinch_mirrors_the_right() {
        let (rp, rq) = pinch_place(2);
        let (lp, lq) = pinch_place(1);
        assert_eq!(rp, PINCH_POS);
        assert_eq!(rq, PINCH_ROT);
        assert!(close(lp[0], -rp[0]) && close(lp[1], -rp[1]) && close(lp[2], -rp[2]));
        assert_eq!(lq, [rq[3], rq[2], -rq[1], -rq[0]]);
        // still a unit turn
        assert!(close(lq.iter().map(|v| v * v).sum::<f64>(), rq.iter().map(|v| v * v).sum::<f64>()));
    }

    #[test]
    fn only_the_shard_read_at_the_neck_loses_its_notification_once() {
        let shard = 0x0012_3456_0F12_3456_u64;
        expect_neck_read(shard);
        assert!(!quiet_collected(0x0000_0000_0E11_1111), "another shard keeps its notification");
        // the same record, its table offset left 0 in this copy of the ID
        assert!(quiet_collected(shard & 0xFF_FFFF_FFFF));
        assert!(!quiet_collected(shard), "once");
    }

    #[test]
    fn an_untracked_hand_does_not_let_go() {
        assert_eq!(hold_of(true, true, 0.0), Hold::Held);
        assert_eq!(hold_of(false, true, 0.0), Hold::LetGo);
        // untracked, the grip reads open: not a release, whatever it says
        assert_eq!(hold_of(false, false, 0.5), Hold::Held);
        assert_eq!(hold_of(true, false, LOST_FOR), Hold::Held);
        assert_eq!(hold_of(false, false, LOST_FOR + 0.1), Hold::Lost);
    }

    #[test]
    fn the_right_hand_takes_right_bone_names() {
        assert_eq!(bone_for(2, "LeftHandIndex3"), "RightHandIndex3");
        assert_eq!(bone_for(2, "LeftInHandThumb"), "RightInHandThumb");
        assert_eq!(bone_for(1, "LeftHandIndex3"), "LeftHandIndex3");
    }

    #[test]
    fn the_neck_slots_sit_under_the_ears() {
        // eyes at 1.7 m facing +Y: right is +X
        let eye = [0.0, 0.0, 1.7];
        let f = [0.0, 1.0, 0.0];
        let left = neck_slots(eye, f, 0);
        assert_eq!(left.len(), 1);
        let (top, bottom) = left[0];
        assert!(close(top[0], -NECK_SIDE) && close(top[1], -NECK_BACK) && close(top[2], 1.7 - NECK_TOP));
        assert!(close(bottom[0], -NECK_SIDE) && close(bottom[2], 1.7 - NECK_BOTTOM));
        let right = neck_slots(eye, f, 1);
        assert!(close(right[0].0[0], NECK_SIDE));
        assert_eq!(neck_slots(eye, f, 2).len(), 2);
        // anywhere down the side of the neck counts: the mod's point under the ear (0.10 m down) is on the line
        assert!(to_line([-NECK_SIDE, -NECK_BACK, 1.7 - 0.10], top, bottom) < 1e-9);
        assert!(close(to_line([-NECK_SIDE - 0.05, -NECK_BACK, 1.7 - 0.15], top, bottom), 0.05));
        assert!(close(to_line([-NECK_SIDE, -NECK_BACK, 1.7], top, bottom), NECK_TOP), "above it: from its top");
    }

    #[test]
    fn the_guidance_quickens_and_firms_toward_the_slot() {
        assert_eq!(guide_at(0.30, 0.10, 0.22), None);
        let (gap_far, amp_far) = guide_at(0.22, 0.10, 0.22).expect("at the edge");
        let (gap_mid, amp_mid) = guide_at(0.16, 0.10, 0.22).expect("halfway");
        let (gap_near, amp_near) = guide_at(0.10, 0.10, 0.22).expect("at the read range");
        assert!(close(gap_far, GUIDE_GAP_FAR) && close(gap_near, GUIDE_GAP_NEAR));
        assert!(gap_far > gap_mid && gap_mid > gap_near);
        assert!(amp_far < amp_mid && amp_mid < amp_near);
        assert_eq!(guide_at(0.15, 0.20, 0.10), None, "a guidance range inside the read range gives none");
    }
}
