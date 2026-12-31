//! Engine side of `sword_hold.rs`: reads the wrists, keeps the sword where the hand holds it, closes the fingers and
//! gives the arm solver its order (`init.lua::mainGrip/updateSupport/checkGuard/restFree`, `katana_drop.lua::keep`).
//! `katana.rs` owns the life of the sword (drawn, loose, planted) and calls `tick` once per frame while it is in hand.

use super::balance::{
    apart, fit_surface_hold, grip_guard, handle_gap, home_hilt_pose, live_finger_slot, live_hilt_limit, reference_slot,
    world_pose_in_wrist, BladeHold, PalmFrame, Pose, SurfaceDesc, KATANA_DROP_SHAPE, KNIFE_GRIP, Q_ID, SWORD_GRIP,
};
use super::katana::{raw_controller_world, read_local_pose, read_world_pose, write_local_pose};
use super::sword_hold::{
    choose_slide, knife_in_hand, palm_frame, pickup, pickup_knife, LinkInput, PairLink, SecondInput, SwordHold,
};
use super::{len3, play_haptic};
use crate::mechanics::belt;
use crate::script_call::Value;
use cvr_rig::vrik::grasp::{cvr_grasp_blend, cvr_grasp_clear, cvr_grasp_pin, cvr_grasp_set, grasp_holding};
use cvr_rig::vrik::{cyberware_natives, shared_globals, sword_pair, two_hand};
use red4ext_abi::handle::Handle;

const GRIP_OFF: f32 = 0.40;
/// The free palm this close to the handle is reaching for it, not for a holster.
const SECOND: f32 = 0.11;
const ROOT_SLACK: f32 = 0.015;
const ROOT_TURN: f32 = 4.0;
const DETACHED: f32 = 1.5;

/// Hand that carries the blade when it is not the one the game armed, else -1.
pub fn carry() -> i32 {
    cyberware_natives::blade_hand()
}

pub fn set_carry(side: usize, native: usize) {
    cyberware_natives::set_blade_hand(if side == native { -1 } else { side as i32 });
}

fn fit(side: usize, h: &BladeHold) -> Option<BladeHold> {
    fit_surface_hold(side, h, &SWORD_GRIP)
}

/// Where the weapon slot of a hand is, seen from its wrist bone.
fn slot_of(side: usize) -> Pose {
    live_finger_slot(side).unwrap_or_else(|| reference_slot(side))
}

/// Pose of the sword root in the weapon slot of `side`.
pub fn seat(side: usize, h: &BladeHold) -> Pose {
    slot_of(side).within(h.pose)
}

/// Where the wrist is (world) when the blade that hangs at `lp` in the slot of that hand is at `blade`.
pub fn wrist_for(side: usize, blade: Pose, lp: Pose) -> Pose {
    wrist_of(blade, slot_of(side).join(lp))
}
fn wrist_of(blade: Pose, in_wrist: Pose) -> Pose {
    blade.join(in_wrist.invert())
}

/// The hold of a hand that closes on a loose sword, `None` when that hand cannot be measured.
pub fn take_loose(side: usize, sword: Pose) -> Option<BladeHold> {
    pickup(side, world_pose_in_wrist(side, sword.p, sword.q)?, frame_of(side)?, &fit)
}

/// The same for a knife the game keeps in the hand `armed`, at `home` in its slot.
pub fn take_knife(side: usize, armed: usize, home: Pose, knife: Pose) -> Option<BladeHold> {
    pickup_knife(side, armed, world_pose_in_wrist(side, knife.p, knife.q)?, slot_of(armed).join(home))
}

fn frame_of(side: usize) -> Option<PalmFrame> {
    palm_frame(side, &fit)
}

/// A sword back from a wound, the floor or the other hand can keep its old root offset: in hand the game has none.
pub fn clean_root(weapon: &Handle) -> Pose {
    let home = Pose::default();
    match read_local_pose(weapon) {
        Some(lp) => {
            let (far, turn) = apart(lp, home);
            if far <= ROOT_SLACK && turn <= ROOT_TURN || !write_local_pose(weapon, home) {
                lp
            } else {
                home
            }
        }
        None => home,
    }
}

pub struct GripFrame<'a> {
    pub weapon: &'a Handle,
    pub side: usize,
    pub native: usize,
    pub now: f64,
    pub triggers: [f32; 2],
    pub grips: [f32; 2],
    pub palms: [Option<[f32; 3]>; 2],
    /// The free hand is busy elsewhere: climbing, hybrid blade, reload.
    pub occupied: bool,
    /// The sword is: lodged, diving, or its wrist owned by the holster.
    pub locked: bool,
    /// Wrist owned by another system (`shared(162)`), -1 for none.
    pub owned: i32,
}

#[derive(Default, Clone, Copy)]
pub struct GripOut {
    pub paired: bool,
    /// The second hand really holds the sword and can keep it alone.
    pub receiver: bool,
    /// The sword moved in the hand: that is not a stroke.
    pub moved: bool,
    pub lost: bool,
    pub homed: bool,
    /// The lead trigger moves the grip: no dash.
    pub reserved: bool,
    pub claims: [bool; 2],
}

struct Fingers {
    on: SurfaceDesc,
    carrier: bool,
    check_at: f64,
    again: bool,
}

#[derive(Default)]
pub struct SwordGrip {
    hold: SwordHold,
    link: PairLink,
    fingers: [Option<Fingers>; 2],
    guard_at: [f64; 2],
    fit_at: f64,
    slide: Option<usize>,
    reserved: bool,
    paired: bool,
    hilt_lent: bool,
    rest: Option<(usize, f64)>,
}

impl SwordGrip {
    pub fn paired(&self) -> bool {
        self.paired
    }

    pub fn fitted(&self) -> bool {
        self.hold.held.is_some_and(|h| h.surface.is_some())
    }

    /// The sword left the hands: fingers, second arm and carrying hand go back to the game.
    pub fn let_go(&mut self) {
        self.unlink();
        self.end_rest();
        for side in 0..2 {
            self.open(side);
        }
        *self = Self::default();
        cyberware_natives::set_blade_hand(-1);
    }

    fn unlink(&mut self) {
        if std::mem::take(&mut self.paired) {
            sword_pair::clear_support();
        }
        self.link = PairLink::default();
        self.slide = None;
        self.reserved = false;
    }

    /// The hold of a sword that just reached the hand, or nothing for the game's own.
    pub fn take(&mut self, hold: Option<BladeHold>) {
        self.hold.clear();
        self.hold.held = hold;
        self.fit_at = 0.0;
    }

    /// The lead hand opens, the other keeps the sword where it already holds it.
    pub fn pass(&mut self, from: usize) -> Option<BladeHold> {
        if !self.hold.pass() {
            return None;
        }
        self.unlink();
        self.open(from);
        self.hold.held
    }

    pub fn tick(&mut self, f: &GripFrame<'_>) -> GripOut {
        let mut out = GripOut::default();
        let (side, free) = (f.side, 1 - f.side);
        let owned = |s: usize| f.owned == s as i32;
        self.keep(f.weapon, side);
        if !self.fitted() && !owned(side) && f.now >= self.fit_at {
            self.fit_at = f.now + 0.10;
            self.fit_drawn(f.weapon, side, f.now);
        }
        // The game's two-hand grip would hold the second wrist at its own place. It stays while ours is not ready.
        sword_pair::set_two_hand_suppress(self.fitted() || side != f.native);

        let blade = read_world_pose(f.weapon);
        self.second_hand(f, blade, &mut out);
        self.rest_native(f);

        let (reserved, moved) = self.hold.home_grip(
            side,
            f.now,
            f.triggers[side],
            f.grips[side],
            f.locked || self.paired,
            &|t| Some(home_hilt_pose(side, t)),
        );
        out.homed = moved;
        out.moved |= moved;
        self.reserved = f.triggers[side] >= 0.35 && (self.reserved || reserved || self.slide == Some(side));
        out.reserved = self.reserved || self.paired;
        if let Some((s, amp, ms)) = self.hold.pulse.take() {
            play_haptic(1 << s, amp, ms);
        }

        if !f.locked {
            if self.fingers[side].is_some() {
                out.moved |= self.check_guard(side, f.now, false);
            }
            if self.fingers[free].is_some() && self.link.touching(f.now) {
                out.moved |= self.check_guard(free, f.now, true);
            }
        }
        if out.moved {
            self.keep(f.weapon, side);
        }
        if let Some(h) = self.hold.held {
            self.close(side, &h, true, f);
        }
        out.paired = self.paired;
        out.claims[side] = self.paired || side != f.native;
        out.claims[free] |= self.paired;
        out
    }

    /// A knife in the hand the game did not arm: its handle is too short for a second one. `turning`: `katana.rs`
    /// moves it in the hand and has the fingers.
    pub fn tick_knife(&mut self, f: &GripFrame<'_>, turning: bool) -> GripOut {
        sword_pair::set_two_hand_suppress(true);
        self.rest_native(f);
        if turning {
            self.fingers[f.side] = None;
        } else if let Some(h) = self.hold.held {
            self.keep(f.weapon, f.side);
            self.close(f.side, &h, false, f);
        }
        let mut out = GripOut::default();
        out.claims[f.side] = true;
        out
    }

    /// That knife was turned round in the hand, and is now at `local` in its slot.
    pub fn knife_turned(&mut self, side: usize, local: Pose) {
        if let Some(h) = self.hold.held.as_mut().filter(|h| h.follow_slot) {
            h.reversed = !h.reversed;
            h.t = if h.reversed { KNIFE_GRIP.back } else { KNIFE_GRIP.palm };
            h.pose = slot_of(side).join(local);
            *h = knife_in_hand(side, *h);
        }
    }

    /// `katana_drop.lua::seatHeld`: a drawn sword goes from the game's slot to the palm.
    fn fit_drawn(&mut self, weapon: &Handle, side: usize, now: f64) {
        let Some(lp) = read_local_pose(weapon).filter(|lp| len3(lp.p) <= DETACHED) else { return };
        let slot = slot_of(side);
        let seed = self.hold.held.unwrap_or(BladeHold {
            pose: slot.join(lp),
            t: SWORD_GRIP.palm,
            reversed: false,
            blade: false,
            guard_max: None,
            surface: None,
            local_knife: false,
            follow_slot: false,
        });
        if let Some(h) = fit(side, &seed) {
            if write_local_pose(weapon, slot.within(h.pose)) {
                self.hold.held = Some(h);
                self.guard_at[side] = now + 0.13;
            }
        }
    }

    /// The hand is the reference: the animated slot moves, even at rest, and the game may put the sword back in it.
    fn keep(&self, weapon: &Handle, side: usize) {
        let Some(h) = self.hold.held.filter(|h| h.surface.is_some_and(|s| s.side == side)) else { return };
        let pinned = self.fingers[side].as_ref().is_some_and(|g| g.carrier) && grasp_holding(side);
        let slot = if pinned { Some(reference_slot(side)) } else { live_finger_slot(side) };
        let (Some(slot), Some(cur)) = (slot, read_local_pose(weapon)) else { return };
        // Out of the slot these are world coordinates: the sword is lodged somewhere, not ours to move.
        if len3(cur.p) > DETACHED {
            return;
        }
        let to = slot.within(h.pose);
        let (far, turn) = apart(cur, to);
        if far >= 0.001 || turn >= 0.5 {
            let _ = write_local_pose(weapon, to);
        }
    }

    fn second_hand(&mut self, f: &GripFrame<'_>, blade: Option<Pose>, out: &mut GripOut) {
        let (side, free) = (f.side, 1 - f.side);
        let palm = f.palms[free];
        if let (Some(b), Some(p), false) = (blade, palm, f.occupied || f.grips[free] >= GRIP_OFF) {
            out.claims[free] = handle_gap(b.p, b.q, p, &KATANA_DROP_SHAPE).0 <= SECOND;
        }
        let touching = self.hold.other.is_some() && palm.is_some() && !f.locked && self.link.touching(f.now);
        self.slide = choose_slide(self.slide, side, touching, f.triggers, f.grips);
        let closing = f.grips[free] >= GRIP_OFF && self.hold.other.is_none();
        let order = self.hold.second(&SecondInput {
            now: f.now,
            lead: side,
            grip: f.grips[free],
            palm,
            blade,
            raw: blade.and_then(|b| world_pose_in_wrist(free, b.p, b.q)),
            frame: if closing { frame_of(free) } else { None },
            controllers: if self.slide.is_some() {
                [raw_controller_world(0), raw_controller_world(1)]
            } else {
                [None; 2]
            },
            slide: self.slide,
            blocked: f.occupied,
            fit: &fit,
        });
        let status = order.map(|o| sword_pair::set_sword_pair(side as i32, o.at, o.turn, o.first, o.second));
        let link = self.link.judge(LinkInput {
            now: f.now,
            status,
            free_closed: self.hold.other_closed,
            grips: f.grips,
            lead: side,
            busy: f.occupied || f.locked,
        });
        out.moved |= order.is_some_and(|o| o.moved);
        out.lost = link.lost;
        if link.touched {
            play_haptic(1 << free, 0.22, 22.0);
            if let Some(o) = self.hold.other {
                let on = if o.blade { "blade" } else { "handle" };
                cvr_host::log!("[blade_protocol] second hand on the {on}: hand {free}, {:.0} cm from the guard\n", o.t * 100.0);
            }
        }
        if link.lost {
            self.hold.retry_support(f.now);
        }
        let was = std::mem::replace(&mut self.paired, order.is_some() && !link.lost);
        if was && !self.paired || link.lost {
            sword_pair::clear_support();
            self.slide = None;
            if f.grips[free] >= GRIP_OFF {
                let why = match status {
                    Some(s) => format!("{s:?}"),
                    None if f.occupied => "busy".into(),
                    None if palm.is_none() => "not tracked".into(),
                    None => "far".into(),
                };
                cvr_host::log!("[blade_protocol] second hand off the sword, still closed: hand {free}, {why}\n");
            }
        }
        out.receiver = link.receiver && !f.locked;
        match self.hold.other.filter(|_| link.close_fingers) {
            Some(o) => self.close(free, &o, false, f),
            None => self.open(free),
        }
    }

    /// `init.lua::checkGuard`: the measured fingers stay under the guard, whatever the length of this hand.
    fn check_guard(&mut self, side: usize, now: f64, second: bool) -> bool {
        if now < self.guard_at[side] {
            return false;
        }
        let (mine, theirs) =
            if second { (self.hold.other, self.hold.held) } else { (self.hold.held, self.hold.other) };
        let (Some(mut mine), mut theirs) = (mine, theirs) else { return false };
        self.guard_at[side] = now + 0.45;
        let Some(limit) = live_hilt_limit(side, &mine) else { return false };
        mine.guard_max = Some(limit.min(mine.guard_max.unwrap_or(SWORD_GRIP.high)));
        let moved = grip_guard(&mut mine, theirs.as_mut());
        if moved {
            self.guard_at[side] = now + 0.10;
        }
        (self.hold.held, self.hold.other) = if second { (theirs, Some(mine)) } else { (Some(mine), theirs) };
        moved
    }

    /// Fingers of a hand on the sword. `carrier`: this hand's slot carries it, and stops following the animation.
    fn close(&mut self, side: usize, h: &BladeHold, carrier: bool, f: &GripFrame<'_>) {
        let Some(on) = h.surface.filter(|s| s.side == side) else { return };
        if f.owned == side as i32 {
            // Another system poses this hand. What it leaves behind is not ours either: start again after it.
            self.return_hilt(side);
            self.fingers[side] = None;
            return;
        }
        let mut again = true;
        if let Some(g) = &self.fingers[side] {
            if g.on.pose == on.pose && g.on.code == on.code && g.carrier == carrier {
                // The holster's hand-over fades out over 180 ms and can clear the grasp behind it.
                if f.now < g.check_at || !g.again && grasp_holding(side) {
                    return;
                }
                again = false;
            }
        }
        let (code, pose) = (on.code, on.pose);
        // SAFETY: three live arrays of the lengths the native reads (3, 3, 4).
        let set = unsafe {
            cvr_grasp_set(side as i32, code, on.half.as_ptr(), pose.p.as_ptr(), pose.q.as_ptr())
        };
        if !set {
            return;
        }
        // On the handle the game's own fingers are right for the armed hand, and the calibrated hilt for the left one.
        let authored = !h.blade && !h.follow_slot && (side == f.native || self.lend_hilt(side));
        if h.blade || h.follow_slot || side == f.native {
            self.return_hilt(side);
        }
        let blend = if authored { 0.0 } else if h.blade { 0.94 } else { 0.98 };
        if !cvr_grasp_pin(side as i32, carrier) || !cvr_grasp_blend(side as i32, blend) {
            self.return_hilt(side);
            cvr_grasp_clear(side as i32);
            return;
        }
        self.fingers[side] = Some(Fingers { on, carrier, check_at: f.now + if again { 0.23 } else { 0.15 }, again });
        if again {
            self.guard_at[side] = f.now + 0.13;
        }
    }

    fn open(&mut self, side: usize) {
        if self.fingers[side].take().is_some() {
            self.return_hilt(side);
            cvr_grasp_clear(side as i32);
        }
    }

    /// The port's calibrated left hand on a katana hilt, fingers only: the wrist stays free along the handle.
    fn lend_hilt(&mut self, side: usize) -> bool {
        const BONES: [&str; 19] = [
            "LeftInHandThumb", "LeftInHandIndex", "LeftInHandMiddle", "LeftInHandRing", "LeftInHandPinky",
            "LeftHandThumb1", "LeftHandIndex1", "LeftHandMiddle1", "LeftHandRing1", "LeftHandPinky1",
            "LeftHandThumb2", "LeftHandIndex2", "LeftHandMiddle2", "LeftHandRing2", "LeftHandPinky2",
            "LeftHandIndex3", "LeftHandMiddle3", "LeftHandRing3", "LeftHandPinky3",
        ];
        if side != 0 {
            return false;
        }
        let Some(pose) = two_hand::katana_hilt_grip_19() else { return false };
        if !self.hilt_lent {
            finger_layer("VRReloadFingerClear", &[]);
        }
        for (name, q) in BONES.iter().zip(pose) {
            let bone = belt::tdb_str(name);
            let args = [bone.value(), Value::Float(q[0]), Value::Float(q[1]), Value::Float(q[2]), Value::Float(q[3])];
            if finger_layer("VRReloadFingerSet", &args) < 0 {
                finger_layer("VRReloadFingerClear", &[]);
                return false;
            }
        }
        finger_layer("VRReloadFingerBlend", &[Value::Float(1.0)]);
        finger_layer("VRReloadFingerApply", &[Value::Int32(1)]);
        self.hilt_lent = true;
        true
    }

    fn return_hilt(&mut self, side: usize) {
        if side == 0 && std::mem::take(&mut self.hilt_lent) {
            finger_layer("VRReloadFingerApply", &[Value::Int32(0)]);
            finger_layer("VRReloadFingerClear", &[]);
        }
    }

    /// `init.lua::restFree`: after a pass the game still closes the armed hand around a sword that is not there.
    fn rest_native(&mut self, f: &GripFrame<'_>) {
        let n = f.native;
        let empty = f.side != n
            && !self.paired
            && !f.occupied
            && f.owned != n as i32
            && self.fingers[n].is_none()
            && f.grips[n] < 0.35
            && f.triggers[n] <= 0.15
            && (self.rest.is_some() || !grasp_holding(n));
        if !empty {
            self.end_rest();
            return;
        }
        if self.rest.is_none() {
            self.rest = Some((n, f.now));
            if n == 1 {
                rest_right(true);
            } else {
                // SAFETY: three live arrays of the lengths the native reads (3, 3, 4).
                unsafe {
                    cvr_grasp_set(0, 0, [0.026f32, 0.027, 0.052].as_ptr(), [0.0f32, 0.0, -0.02].as_ptr(), Q_ID.as_ptr());
                }
                cvr_grasp_pin(0, false);
            }
        }
        if let Some((0, since)) = self.rest {
            let u = ((f.now - since) / 0.10).clamp(0.0, 1.0) as f32;
            cvr_grasp_blend(0, 0.52 * u * (1.0 - f.grips[0]));
        }
    }

    fn end_rest(&mut self) {
        match self.rest.take() {
            Some((1, _)) => rest_right(false),
            Some(_) => {
                cvr_grasp_clear(0);
            }
            None => {}
        }
    }
}

fn finger_layer(native: &str, args: &[Value]) -> i32 {
    let mut all = vec![Value::Int32(0)];
    all.extend_from_slice(args);
    belt::native::<i32>(native, &all).unwrap_or(-1)
}

/// The port's recorded resting fingers of the right hand, as it shows them when a gun is carried in the left one.
fn rest_right(on: bool) {
    // SAFETY: an aligned i32 the pose hook only reads.
    unsafe { core::ptr::write_volatile(&raw mut shared_globals::CyberpunkVR_RestFingerForceR, i32::from(on)) };
}
