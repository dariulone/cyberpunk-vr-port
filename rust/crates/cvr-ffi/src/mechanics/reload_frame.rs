//! reload.lua's M.frame and the helpers that read its slide / magazine / hatch / hammer / cylinder state: part A, the
//! frame's start (the rig signatures per drawn weapon, the holder debounced, the shotgun handed over, the bore axis,
//! the free hand) and the slide (its lock and catch, the press pose, the manual cycle, the grab by the recorded grips
//! turned round the part, the rack with its riders, the ejected round's fling and the next one's chase).
use super::belt::{f4, m, native, player, qmul, qrot, V3, Q};
use super::reload_core::*;
use super::reload_data::Lua;
use crate::script_call::Value;
use red4ext_abi::handle::{Handle, WeakHandle};
use serde_json::Value as J;

#[derive(Default)]
pub(super) struct SlideS {
    /// the slide's slot in the gun's frame with the slide home, by the gun's entity (note_slide_home)
    pub home_local: Option<(u64, V3)>,
    pub ammo: Option<i32>,
    pub ammo_last: Option<i32>,
    pub catch_off: bool,
    pub chambered: bool,
    /// true ONLY when the last round was fired with the magazine seated (allows slide lock-back)
    pub shot_empty: bool,
    /// true when seating a full mag on a chambered round exceeded GetMagazineCapacity and the engine clamped
    pub chamber_plus_one: bool,
    pub plus_one_cap: i32,
    pub plus_one_at: f64,
    pub chase_v: Option<f64>,
    pub click_prev: bool,
    pub cycle_held: bool,
    pub cycle_hid: Option<bool>,
    pub dist: f64,
    pub drain: f64,
    pub eject_t: Option<f64>,
    pub fired: bool,
    pub fired_at: Option<f64>,
    pub g_loc: Option<V3>,
    pub grabbed: bool,
    pub grip: Option<J>,
    pub hand: Option<usize>,
    pub hist: Vec<(f64, f64)>,
    pub hist_d: f64,
    pub hist_dir: i32,
    pub hist_t: f64,
    pub hr: V3,
    pub lock_base: Option<V3>,
    pub locked: bool,
    pub lt_near: bool,
    pub moved: bool,
    pub own_spend_at: Option<f64>,
    pub rack: f64,
    pub racked: bool,
    pub releasing: bool,
    /// Stick-click slide release waiting for the holding-hand thumb to reach and depress the slide-stop lever (~80 ms)
    /// before physically unlocking and slamming the slide forward.
    pub release_pending: bool,
    pub rider_v: Vec<f64>,
    pub seated_shown: Option<bool>,
    pub snd_rider: bool,
    pub spent: Option<bool>,
    pub style: String,
    pub tagged: bool,
    pub trip: bool,
    pub user_closed: bool,
    pub was_active: bool,
    pub weapon_key: Option<u64>,
    pub why: String,
    pub case_snd: Option<String>,
    /// The stroke held until the hand and the spring finish it (main's slideStroke, 9528baf08).
    pub active_stroke: Option<&'static J>,
    /// where the hand's grab of the slide holds the drawn hand (model space) and its turn (none: the hand's own)
    pub pin: Option<(V3, Option<Q>)>,
    /// the grab in the frame of the controller that holds the gun (none: the old model-space measure)
    pub held: Option<HeldRef>,
    /// Active input mode (`Some("trigger")` vs `None` = grip) for the currently grabbed slide grip.
    pub grab_with: Option<&'static str>,
    /// the free hand whose slide grip is previewed or held now (gun_flight.rs leaves that hand's grip to the slide)
    pub near_hand: Option<usize>,
    /// the free hand within reach of a bolt/charging-handle grab (grip OR trigger, even before trigger touch)
    pub bolt_near_hand: Option<usize>,
    /// the free hand currently fading/previewing a slide/bolt pose (for palm-only physhands collision)
    pub preview_hand: Option<usize>,
    /// the slide bone's write as the pose pass had applied it when the hand brought the slide to the round's throw-out
    /// (none: not there): the round goes only once a pass has drawn it there
    pub eject_seen: Option<u32>,
}
/// THE SLIDE'S GRAB IN THE GUN'S FRAME, as VR measures it (BoltHandleGrabPoint.ControllerPositionDelta: the
/// controller's place taken into the gun's own transform, less where it was at the grab). The gun's frame here is the
/// controller of the hand that holds it, both read this frame: the hand's pull is the hand against the gun. Measured
/// against a place fixed in the player's model space, a turn of the head (the body turning under it) or a step moved
/// the free hand along the bore, racked the slide and spent a round, and the drawn hand pinned to the gun's last
/// frame's pose shook as the body turned.
#[derive(Clone, Copy, Default)]
pub(super) struct HeldRef {
    /// the free hand where it took hold, the bore, the grip's place and turn: in the holding controller's frame
    pub hand: V3,
    pub axis: V3,
    pub grip: V3,
    pub turn: Option<Q>,
}
/// The holding hand's controller this frame (model space).
pub(super) fn holder_pose(side: usize) -> Option<(V3, Q)> {
    let p = hand_model(side)?;
    let q = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4)?;
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    (l > 1e-6).then(|| (p, q.map(|v| v / l)))
}
fn q_inv(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}
pub(super) fn into_held(h: (V3, Q), p: V3) -> V3 {
    qrot(q_inv(h.1), [p[0] - h.0[0], p[1] - h.0[1], p[2] - h.0[2]])
}
pub(super) fn out_of_held(h: (V3, Q), l: V3) -> V3 {
    let w = qrot(h.1, l);
    [h.0[0] + w[0], h.0[1] + w[1], h.0[2] + w[2]]
}
#[derive(Default)]
pub(super) struct HatchS {
    pub btn_prev: bool,
    pub lat: Option<f64>,
    pub open: bool,
    pub open_t: f64,
    pub p: f64,
    pub pw: Vec<bool>,
    pub read: Option<String>,
    pub rest: Option<[f64; 7]>,
    pub rest_candidate: Option<[f64; 7]>,
    pub rest_time: f64,
    pub flick_samples: i32,
    pub flick_travel: f64,
    pub want_prev: Option<f64>,
    pub wrote: bool,
    pub write_slot: Option<i32>,
}
#[derive(Default)]
pub(super) struct HamS {
    pub dbg: String,
    pub fall: Option<f64>,
    pub fin: bool,
    pub fired: bool,
    pub key: Option<String>,
    pub last: Option<i32>,
    pub p: f64,
    pub p0: f64,
    pub prev: bool,
    pub seq: Option<f64>,
    pub sounded: bool,
    pub want: f64,
    pub wrote: bool,
}
#[derive(Default)]
pub(super) struct SpinS {
    pub ang: f64,
    pub dbg: String,
    pub det: Option<f64>,
    pub faded: bool,
    pub hand: Option<usize>,
    pub on: bool,
    pub pp: Option<V3>,
    pub pc: V3,
    pub w: f64,
    pub wrote: bool,
    /// A speedloader / magazine just went home: the hand that pushed it turns nothing until its grip has opened.
    pub seat_hold: bool,
    /// The magazine's state last frame (its seat is the change from the hand to home).
    pub mag_prev: &'static str,
}
#[derive(Default)]
pub(super) struct Jit {
    pub n: i32,
    pub on: i32,
    pub lo: [Option<f64>; 4],
    pub hi: [Option<f64>; 4],
}
#[derive(Default)]
#[allow(dead_code)]
pub(super) struct Glide {
    pub t: f64,
    pub from: V3,
    pub from_q: Q,
    pub dur: f64,
    pub hand: Option<usize>,
}
/// A hand's hold on a magazine in its well: the hand's place along the well less the magazine's depth when it took
/// hold (`k`), its distance off the well's line then (`lat`), and the hand's pose on the magazine in the gun's frame.
#[derive(Clone, Copy)]
pub(super) struct Grab {
    pub k: f64,
    /// the hand's offset across the well when it took hold, in the seat's frame: pulled this far off it (`hold`), it lets go
    pub lat: V3,
}
/// THE WELL (reload_mag.rs, VR MagazineWell): an unlocked magazine on its well's axis.
#[derive(Clone, Copy)]
pub(super) struct Well {
    /// metres out of the seat along the well (0 seated .. insertRun at the mouth) and the speed out (+) or in (-)
    pub d: f64,
    pub v: f64,
    /// frames the entity has been waited for, and found (the old look goes at 3: the entity drawn where it is)
    pub wait: i32,
    pub ready: i32,
    /// let go by that hand (its carrier or item shows the magazine until the entity does, the hand pinned where it was
    /// -- `pin`, the wrist's model pose); None: unlocked from the seat (the gun's own magazine shows it till then)
    pub from_hand: Option<usize>,
    pub pin: Option<(V3, Q)>,
    /// the gun at the seat: its last world position and velocity (a magazine falling out leaves with it); in the
    /// player's frame its last position, velocity, the raw and the averaged acceleration, frames read
    pub gp: Option<V3>,
    pub gv: V3,
    pub gpm: Option<V3>,
    pub gvm: V3,
    pub ga_raw: V3,
    pub ga: V3,
    pub n: i32,
    /// the free hand's last world position (the palm's push)
    pub hp: Option<V3>,
    /// the pose the magazine came in with (in the seat's frame), eased onto the well's line
    pub ease_p: V3,
    pub ease_q: Q,
    pub ease_t: f64,
    /// the gun's magazine slot's child (its place along the well set in the slot's frame); the gun flew loose meanwhile
    /// (gun_flight.rs: its motion read again from the next frame)
    pub riding: bool,
    pub flew: bool,
    /// the holding hand kept where it held the magazine when the well took it in, as a place and turn in the
    /// controller's frame (none: the hand is the controller's); how far the hand has gone off the line since it took
    /// hold (`magwell state`)
    pub hand_off: Option<(V3, Q)>,
    /// when the hand was put there (eased onto the magazine from the controller over WELL_HAND_EASE)
    pub hand_off_at: f64,
    pub lat_off: f64,
    /// held by that hand (it moves the magazine along the well), and the hold taken
    pub held_by: Option<usize>,
    pub grab: Option<Grab>,
    /// an open palm at the magazine's base (pushing it in, or under it)
    pub palm: bool,
    /// unlocked from the seat and not yet past the lock: the catch stays out of its way (a short tap of the release ends
    /// while the entity is still awaited, and the magazine would be caught where it lay)
    pub freed: bool,
    /// the well's other axis the hand brought it in by (wellAxes, the gun's basis); None: wellAxis
    pub alt: Option<V3>,
    /// Seat-in glide once locked at `d <= thr`: `(start_d, elapsed, held_by)` glided cleanly to `d = 0` over ~45 ms.
    pub lock_t: Option<(f64, f64, Option<usize>)>,
}
/// Smooth post-lock / post-exit wrist unpin ease: blends the pinned pose (tracked in the gun-holder's controller
/// frame) back to the raw tracked controller over `dur` seconds so releasing a mag never teleports the wrist.
#[derive(Clone, Copy)]
pub(super) struct UnpinEase {
    pub side: usize,
    pub holder: usize,
    pub rel: Option<(V3, Q)>,
    pub p: V3,
    pub q: Q,
    pub t: f64,
    pub dur: f64,
}
impl Default for Well {
    fn default() -> Self {
        Well {
            d: 0.0,
            v: 0.0,
            wait: 0,
            ready: 0,
            from_hand: None,
            pin: None,
            gp: None,
            gv: [0.0; 3],
            gpm: None,
            gvm: [0.0; 3],
            ga_raw: [0.0; 3],
            ga: [0.0; 3],
            n: 0,
            hp: None,
            ease_p: [0.0; 3],
            ease_q: [0.0, 0.0, 0.0, 1.0],
            ease_t: 1.0,
            riding: false,
            flew: false,
            hand_off: None,
            hand_off_at: 0.0,
            lat_off: 0.0,
            held_by: None,
            grab: None,
            palm: false,
            freed: false,
            alt: None,
            lock_t: None,
        }
    }
}
/// Companion magazine palmed alongside the active magazine in the same free hand
/// during an VR tactical dual-mag reload (zero-teleport 5-stage choreography):
///   - Stage 2 (approaching seated pistol with fresh mag): fresh mag tucks left (`slot_out`, `tuck: 0->1`)
///     while the free right/inner side of the palm (`slot_in`, `dock_w: 0->1`) presses flush on the seated old mag.
///   - Stage 3 (`B` pressed while docked): fresh mag stays in `slot_out` (`companion_is_fresh = true`) while
///     the old mag is physically pulled straight out of the pistol grip in `slot_in` (`state = "well"`).
///   - Stage 4–5 (old mag clears well -> V-cradle -> fresh mag insert): roles hand off with 0 mm motion
///     (`active_in_outer = true`, `companion_is_fresh = false`): fresh mag stays in `slot_out` (left prong `\`)
///     and aligns straight into the magwell while old mag stays in `slot_in` (right prong `/`) outside the grip.
#[derive(Default)]
pub(super) struct PalmMag {
    pub ent_id: Option<u64>,
    /// `(side, start_local_pos, start_local_rot, attach_time)` when riding on the hand's slot.
    pub ride: Option<(usize, V3, Q, f64)>,
    /// World spawn pose + start time for smooth catch-drop fallback when pressing B from below the grip.
    pub spawn_pose: Option<(V3, Q, f64)>,
    pub logged: bool,
    /// Rounds carried in the companion magazine (`None` = fresh full mag from reserve, `Some(n)` = exact count).
    pub carried: Option<i32>,
    pub rounds: i32,
    pub skin_want: Option<String>,
    /// Last written slot-local `(pos, rot)` so promoting to primary single-mag eases seamlessly.
    pub last_local: Option<(V3, Q)>,
    /// Last written world `(pos, rot)` for seamless wrist-relative ease if `place_ent` path was used.
    pub last_world: Option<(V3, Q)>,
    /// Magwell gate after catching from below: prevents instant snap before intentional upward push.
    pub well_gate_depth: Option<f64>,
    /// Smooth 0..1 tuck of the fresh magazine into `slot_out` (outer/left canted V-prong `\`).
    pub tuck: f64,
    /// Smooth 0..1 dock magnet of the free right/inner palm (`slot_in`) against the pistol's seated old mag.
    pub dock_w: f64,
    /// True during Stage 3 (`state = "well"` pull-out): `palm.ent_id` holds the FRESH mag in `slot_out`,
    /// while `ent_id` is the OLD mag sliding physically out of the pistol grip in `slot_in`.
    pub companion_is_fresh: bool,
    /// True during Stages 4–5: the active `ent_id` (FRESH mag) sits in `slot_out` (left prong `\`),
    /// so `hand_target`, `mag_from_raw`, and `mag_wrist_target_at` all align `slot_out` onto the magwell
    /// while the companion OLD mag stays calmly in `slot_in` (right prong `/`, clear of the grip).
    pub active_in_outer: bool,
    /// Smooth 0..1 gentle inward V-splay (`+7 deg`) for the OLD mag in `slot_in` once pulled clear of the well.
    pub inner_splay: f64,
    /// Timestamp when the old mag cleared the well mouth (short lockout so fresh mag doesn't instant-snap).
    pub pull_exit_at: Option<f64>,
}
#[derive(Default)]
#[allow(dead_code)]
pub(super) struct MagS {
    /// the magazine entity riding on the holding hand's slot: the hand, its root's place in the slot when it was put
    /// there, and when (eased from there into the hold)
    pub hand_ride: Option<(usize, V3, Q, f64)>,
    /// True when the player holds a magazine in the free hand while another magazine is STILL seated in the gun
    /// (drawn from belt before ejecting, or holding the old magazine after seating the fresh one).
    pub seated_in_gun: bool,
    /// Secondary (old) magazine palmed alongside the primary magazine during a tactical dual-mag reload.
    pub palm: PalmMag,
    pub armed: bool,
    pub btn_was: bool,
    pub carried: Option<i32>,
    /// the rounds of the magazine lying or falling loose (taken back with it)
    pub drop_rounds: Option<i32>,
    /// the loose magazine just taken: its pose in the wrist's frame at the take, the time since
    pub take_from: Option<(V3, Q, f64)>,
    pub cases_out: bool,
    pub dbg2: String,
    pub depth: Option<f64>,
    pub diag: String,
    pub dist: f64,
    pub drop_c: Option<V3>,
    pub drop_c0: Option<V3>,
    pub drop_c1: Option<V3>,
    pub drop_hits: i32,
    pub drop_id: Option<u64>,
    pub drop_p: Option<V3>,
    pub drop_q: Option<Q>,
    pub drop_q0: Option<Q>,
    pub drop_q1: Option<Q>,
    pub drop_rest: Option<f64>,
    pub drop_t: f64,
    pub drop_touch: Option<f64>,
    pub drop_v: Option<V3>,
    pub drop_w: Option<V3>,
    pub dry: bool,
    pub ent_id: Option<u64>,
    pub fresh_load: bool,
    pub from_belt: bool,
    pub gap_v: Option<f64>,
    pub glide: Option<Glide>,
    pub grip_lock: bool,
    pub guide_out: bool,
    pub hand: Option<usize>,
    /// The held magazine's last pose and motion: position 0..3, orientation 3..7, velocity 7..10, spin 10..13.
    pub hold: Option<[f64; 13]>,
    pub in_well: bool,
    pub ins_d: Option<f64>,
    pub ins_w: Option<f64>,
    pub jit: Option<Jit>,
    pub loaded: Option<i32>,
    pub lt_near: bool,
    pub mag_side: Option<usize>,
    pub magnet: i32,
    pub palm_dot: Option<f64>,
    pub pending: Option<i32>,
    pub perp: Option<f64>,
    pub pose_ok: Option<bool>,
    pub roll: Option<Q>,
    pub route: Option<String>,
    pub seat_wt: Option<[f64; 7]>,
    pub seen_d: Option<f64>,
    pub skin_want: Option<String>,
    pub slide_has_pose: bool,
    pub slot_comp: WeakHandle,
    pub snap_d: Option<f64>,
    pub snap_dpre: Option<f64>,
    pub state: &'static str,
    pub t: f64,
    pub tk: V3,
    pub turn_q: Option<Q>,
    pub variant: Option<i32>,
    pub well_pick: i32,
    pub zero_at: Option<f64>,
    pub off: V3,
    pub ent_ready: bool,
    pub magnet_w: f64,
    pub stage_key: Option<String>,
    pub stage_pose: Option<super::reload_data::Pose>,
    pub turn_on: bool,
    pub well: Option<Well>,
    /// Smooth wrist release ease after locking or Stage 3->4 exit.
    pub unpin_ease: Option<UnpinEase>,
    /// Seated magazine entities kept riding for 1 overlap frame while `gun_mag(true)` takes effect on the anim thread.
    pub despawn_delay: Vec<(u64, i32)>,
    /// in the hand: what the magazine lacks to the seat and the well's axis, model space (`magwell state`)
    pub need: Option<(V3, V3)>,
    /// Free hand currently wanting a seated/in-well detachable magazine grab (`gun_flight` yields grip).
    pub wants_hand: Option<usize>,
    /// Hand currently hovering over a detachable-mag belt pouch (`gun_flight` and `holster` yield grip).
    pub belt_wants_hand: Option<usize>,
    /// Weapon config id while holding a belt-drawn magazine empty-handed (before a gun is drawn).
    pub free_belt_cfg: Option<&'static str>,
    /// Grip edge tracker for empty-handed belt magazine grabs.
    pub free_belt_grip_was: [bool; 2],
}
pub(super) struct FrameState {
    pub slide: SlideS,
    pub rot_t: f64,
    pub hatch: HatchS,
    pub ham: HamS,
    pub spin: SpinS,
    pub mag: MagS,
}
impl FrameState {
    pub(super) fn new() -> FrameState {
        FrameState {
            slide: SlideS { dist: -1.0, style: "-".into(), ..Default::default() },
            rot_t: -1.0,
            hatch: HatchS::default(),
            ham: HamS::default(),
            spin: SpinS::default(),
            mag: MagS { state: "in", dist: -1.0, ..Default::default() },
        }
    }
}

// ---------------------------------------------------------------- the helpers that read the frame's state
/// True ONLY for genuine magazine-fed weapons (`mag.enabled`, not a shotgun, not an Overture speedloader,
/// not a cylinder/non-well revolver, and not Metel's self-seating revolver cylinder).
pub(super) fn has_detachable_mag(cfg: &J) -> bool {
    let mc = cfg.g("mag");
    if !mc.b("enabled") || cfg.g("shotgun").present() || mc.g("eject").present() {
        return false;
    }
    if !(mc.s("mesh").is_some() || mc.s("entity").is_some()) {
        return false;
    }
    // Cylinder / fixed-drum revolvers are excluded; box-mag pistols, SMGs, rifles, snipers, and mag-fed shotguns pass.
    let id = cfg.s("id").unwrap_or("");
    !matches!(id, "darra_nova" | "darra_quasar" | "techtronika_burya" | "techtronika_metel")
}

/// magHome: the magazine home -- the held entity and any fall despawned, the carriers and items let go, the hatch shut,
/// the hands' magnets off, the belt's pouch full again.
pub(super) fn mag_home(s: &mut State) {
    s.flick.cancel();
    for id in [s.frame.mag.ent_id.take(), s.frame.mag.drop_id.take(), s.frame.mag.palm.ent_id.take()]
        .into_iter()
        .flatten()
        .chain(s.frame.mag.despawn_delay.drain(..).map(|(id, _)| id))
    {
        if !despawn(id) {
            s.litter.push(id);
        }
    }
    if let Some(ue) = s.frame.mag.unpin_ease.take() {
        stop_model(ue.side, false, [0.0; 3]);
        stop_rot(ue.side, 0, [0.0, 0.0, 0.0, 1.0]);
        cvr_rig::vrik::arm::set_rel_stop(ue.side, None);
    }
    s.frame.mag.palm = PalmMag::default();
    let had_seated = std::mem::take(&mut s.frame.mag.seated_in_gun);
    s.frame.mag.free_belt_cfg = None;
    s.frame.mag.wants_hand = None;
    s.frame.mag.belt_wants_hand = None;
    hold_hide(s, None);
    item_drop(s, 0, "AttachmentSlots.WeaponLeft");
    item_drop(s, 1, "AttachmentSlots.WeaponRight");
    lead_reset(s, "hand");
    lead_reset(s, "glide");
    let mg = &mut s.frame.mag;
    (mg.drop_p, mg.drop_v, mg.drop_q, mg.drop_t) = (None, None, None, 0.0);
    (mg.drop_c, mg.drop_w, mg.drop_rest, mg.drop_hits, mg.hold) = (None, None, None, 0, None);
    // the loose magazine's entity is gone, its rounds with it
    (mg.drop_touch, mg.drop_rounds, mg.take_from) = (None, None, None);
    let h = &mut s.frame.hatch;
    (h.p, h.wrote, h.pw, h.want_prev) = (0.0, false, Vec::new(), None);
    if had_seated {
        s.frame.mag.state = "in";
    } else if s.frame.mag.state == "glide" || s.frame.mag.state == "well" {
        s.frame.mag.state = "gone";
    }
    s.frame.mag.well = None;
    s.frame.mag.glide = None;
    track_write(0, 0, 1.0, 0);
    track_write(0, 1, 0.0, 0);
    if s.frame.mag.magnet > 0 {
        for h in 0..2 {
            stop_model(h, false, [0.0; 3]);
            stop_rot(h, 0, [0.0, 0.0, 0.0, 1.0]);
        }
    }
    let mg = &mut s.frame.mag;
    mg.magnet = 0;
    (mg.state, mg.hand, mg.t, mg.armed) = ("in", None, 0.0, false);
    mg.from_belt = false;
    belt_mag_taken(false);
    mg.slot_comp = WeakHandle::null();
    s.hold.comp = [WeakHandle::null(), WeakHandle::null()];
    s.hold.mesh = [None, None];
    s.hold.skin = [None, None];
    s.hold.on = [false, false];
    s.hold.pending = [false, false];
    let h = &mut s.frame.hatch;
    (h.open, h.btn_prev, h.open_t) = (false, false, 0.0);
    (h.rest, h.rest_candidate, h.rest_time) = (None, None, 0.0);
    (h.flick_travel, h.flick_samples) = (0.0, 0);
}
/// The game's own reload is running (the PSM's weapon state of the support hand reads Reload).
pub(super) fn game_reloading() -> bool {
    let pl = player();
    let bb = super::belt::h(&pl, "GetPlayerStateMachineBlackboard", &[]);
    if bb.is_null() {
        return false;
    }
    (|| -> Result<i32, String> {
        let defs = super::boards::defs()?;
        let d = super::boards::definition(&defs, "PlayerStateMachine")?;
        let f = super::boards::field(d, if support_hand() == 1 { "LeftWeapon" } else { "RightWeapon" })?;
        super::boards::get::<i32>(&bb, "GetInt", f)
    })()
    .is_ok_and(|v| v == 2)
}
/// oursActive: anything of ours is holding the weapon.
pub(super) fn ours_active(s: &State) -> bool {
    let (sl, mg, f) = (&s.frame.slide, &s.frame.mag, &s.frame);
    sl.grabbed
        || sl.releasing
        || sl.user_closed
        || sl.tagged
        || f.rot_t >= 0.0
        || sl.eject_t.is_some()
        || sl.chase_v.is_some()
        || mg.state != "in"
        || mg.pending.is_some()
        || mg.unpin_ease.is_some()
        || mg.cases_out
        || f.hatch.p > 0.0
        || f.ham.p > 0.0
        || f.spin.wrote
        || s.own_tagged
        || s.fade.hand.is_some()
        || s.press.on
        || sl.fired
        || sl.cycle_held
        || super::reload_shotgun::active(s)
}
/// yieldAll: everything of ours let go; the game's reload has the weapon.
pub(super) fn yield_all(s: &mut State, weapon: &Handle) {
    if let Some(c) = s.frame.mag.carried {
        give_reserve(weapon, c);
    }
    let mg = &mut s.frame.mag;
    (mg.carried, mg.pending, mg.loaded) = (None, None, None);
    (mg.fresh_load, mg.grip_lock) = (false, false);
    if mg.cases_out {
        super::reload_revolver::clear(s);
        s.frame.mag.cases_out = false;
    }
    mag_home(s);
    if let Some(cfg) = (!weapon.is_null()).then(|| cfg_for(s, weapon)).flatten() {
        let mc = cfg.g("mag");
        if mc.present() {
            let which = mc.f("which", 0.0) as i32;
            let show = mc.f("showTrack", 0.0) as i32;
            if which != 0 || show != 0 {
                track_write(which, show, 1.0, 0);
            }
            for bn in mc.g("hideScale").arr() {
                rig_write_scale(which, bn.as_f64().unwrap_or(0.0) as i32, 0.0);
            }
        }
    }
    let sl = &mut s.frame.slide;
    (sl.grabbed, sl.releasing, sl.release_pending, sl.hand, sl.grip) = (false, false, false, None, None);
    sl.active_stroke = None;
    (sl.user_closed, sl.lock_base, sl.tagged) = (false, None, false);
    (sl.eject_t, sl.chase_v, sl.rack, sl.drain) = (None, None, 0.0, 0.0);
    (sl.fired, sl.fired_at, sl.cycle_held, sl.ammo_last, sl.racked, sl.cycle_hid) = (false, None, false, None, false, None);
    (sl.lt_near, sl.locked) = (false, false);
    s.frame.mag.lt_near = false;
    s.frame.rot_t = -1.0;
    let hm = &mut s.frame.ham;
    (hm.p, hm.want, hm.wrote) = (0.0, 0.0, false);
    s.frame.spin = SpinS::default();
    s.own_tagged = false;
    rig_write_clear();
    fade_reset(s);
    clear_press(s);
    pull_in_reset(s);
    for h in 0..2 {
        stop_rot(h, 0, [0.0, 0.0, 0.0, 1.0]);
        stop_model(h, false, [0.0; 3]);
    }
    s.owned_hand = None;
    super::reload_shotgun::yield_(s, weapon);
    set_trg(s, 0);
}
/// M.release: the weapon let go (dual wield took it, or it went away).
pub(super) fn release(s: &mut State, weapon: &Handle) {
    s.flick.cancel();
    s.frame.mag.btn_was = true;
    yield_all(s, weapon);
    th_mask(s, 0);
    super::reload_shotgun::lost(s);
    super::reload_shotgun::preview_stop(s);
}
/// M.gameReload: true while the game's own reload runs (ours cancelled once at its start).
pub(super) fn game_reload(s: &mut State, weapon: &Handle) -> bool {
    if !game_reloading() {
        s.yield_on = false;
        return false;
    }
    s.flick.cancel();
    s.frame.mag.btn_was = super::belt::shared(157) > 0.5;
    super::reload_shotgun::cycle_free(s);
    if s.yield_on {
        return true;
    }
    if !ours_active(s) {
        // the animated crane left to the game even when its reload began while the VR controls were idle
        let cfg = (!weapon.is_null()).then(|| cfg_for(s, weapon)).flatten();
        if !cfg.is_some_and(|c| c.g("hatch").g("closedRotation").present()) {
            return false;
        }
        (s.frame.hatch.rest_candidate, s.frame.hatch.rest_time) = (None, 0.0);
        s.frame.hatch.btn_prev = super::belt::shared(157) > 0.5;
        return true;
    }
    yield_all(s, weapon);
    s.yield_on = true;
    cvr_host::log!("[Reload] game reload: our interaction cancelled, the reload is the game's (from Rust)\n");
    true
}
/// cylinderLateralFlick (main's 60ad61ac9): a crane shut by a lateral swing of the tracked hand -- turning the gun to
/// look into the chambers and bringing it upright is not a closing gesture. At least two samples in one direction and
/// 2.5 cm of travel at the swing's speed: a single tracking spike cannot close it.
pub(super) fn cylinder_lateral_flick(h: &mut HatchS, v: Option<[f32; 4]>, a: V3, dt: f64, threshold: f64) -> bool {
    let Some(v) = v.filter(|v| v[3] > 0.5 && dt.is_finite() && dt > 0.0 && dt <= 0.10) else {
        (h.flick_travel, h.flick_samples) = (0.0, 0);
        return false;
    };
    let rate = f64::from(v[0]) * a[0] + f64::from(v[1]) * a[1] + f64::from(v[2]) * a[2];
    let speed = rate.abs();
    if !speed.is_finite() || speed < threshold {
        (h.flick_travel, h.flick_samples) = (0.0, 0);
        return false;
    }
    h.lat = Some(h.lat.unwrap_or(0.0).max(speed));
    let mut travel = h.flick_travel;
    if travel * rate < 0.0 {
        travel = 0.0;
        h.flick_samples = 0;
    }
    h.flick_travel = travel + rate * dt;
    h.flick_samples += 1;
    h.flick_samples >= 2 && h.flick_travel.abs() >= 0.025
}
/// captureCraneRest: the crane bone's own rest pose, once it has been still for 0.15 s.
pub(super) fn capture_crane_rest(h: &mut HatchS, hc: &J, dt: f64) {
    if h.rest.is_some() || h.open || h.p > 0.0 {
        return;
    }
    let (which, bone) = (hc.f("which", 0.0) as i32, hc.f("bone", 0.0) as i32);
    let mut p = [0.0; 7];
    for (i, v) in p.iter_mut().enumerate() {
        match rig_bone(which, bone, i as i32) {
            Some(x) => *v = x,
            None => {
                (h.rest_candidate, h.rest_time) = (None, 0.0);
                return;
            }
        }
    }
    let norm = (p[3] * p[3] + p[4] * p[4] + p[5] * p[5] + p[6] * p[6]).sqrt();
    if !(0.95..=1.05).contains(&norm) || p[0] * p[0] + p[1] * p[1] + p[2] * p[2] > 0.36 {
        (h.rest_candidate, h.rest_time) = (None, 0.0);
        return;
    }
    for c in &mut p[3..7] {
        *c /= norm;
    }
    // a native reload can hold the OPEN pose perfectly still: stability alone cannot identify the rest frame, so it is
    // compared against the equipped rig's bind rotation (within 2 degrees)
    let closed = hc.v4("closedRotation");
    if let Some(cl) = closed {
        let dot = (p[3] * cl[0] + p[4] * cl[1] + p[5] * cl[2] + p[6] * cl[3]).abs();
        if dot < 0.99985 {
            (h.rest_candidate, h.rest_time) = (None, 0.0);
            return;
        }
    }
    let stable = h.rest_candidate.is_some_and(|q| {
        let d = (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2);
        let dot = (p[3] * q[3] + p[4] * q[4] + p[5] * q[5] + p[6] * q[6]).abs();
        d < 0.000001 && dot > 0.99999
    });
    h.rest_time = if stable { h.rest_time + dt.min(0.05) } else { 0.0 };
    if !stable {
        h.rest_candidate = Some(p);
    }
    if h.rest_time >= 0.15 {
        if let Some(cl) = closed {
            p[3..7].copy_from_slice(&cl);
        }
        h.rest = Some(p);
    }
}
/// slideStroke: one stroke kept until the hand and the spring have finished it (ejecting the case clears `fired`
/// mid-stroke and must not reverse a held bolt); after a shot a manual action's `postShot` stroke stands in.
pub(super) fn slide_stroke(sc: &'static J, sl: &mut SlideS, mg: &MagS) -> &'static J {
    if let Some(a) = sl.active_stroke {
        if sl.grabbed || sl.releasing || sl.drain > 0.0 {
            return a;
        }
    }
    sl.active_stroke = None;
    if sc.g("postShot").present() && sl.fired && !mg.pending.is_some_and(|p| p > 0) {
        return post_shot(sc);
    }
    sc
}
/// The slide's config with its `postShot` fields over it (Lua's setmetatable(sc.postShot, { __index = sc })), made once.
fn post_shot(sc: &'static J) -> &'static J {
    use std::sync::Mutex;
    static MADE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let key = sc as *const J as usize;
    let mut made = MADE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(&(_, at)) = made.iter().find(|(k, _)| *k == key) {
        // SAFETY: a leaked config, alive for the process.
        return unsafe { &*(at as *const J) };
    }
    let mut merged = sc.clone();
    if let (Some(m), Some(over)) = (merged.as_object_mut(), sc.g("postShot").as_object()) {
        for (k, v) in over {
            m.insert(k.clone(), v.clone());
        }
    }
    let leaked: &'static J = Box::leak(Box::new(merged));
    made.push((key, leaked as *const J as usize));
    leaked
}
/// driveCraneRest: the crane written as its rest pose turned by `angle` about its axis.
pub(super) fn drive_crane_rest(h: &mut HatchS, hc: &J, angle: f64) -> bool {
    let Some(p) = h.rest else { return false };
    let Some(ax) = hc.v3("axis") else { return false };
    let n = len3(ax);
    if n < 0.001 {
        return false;
    }
    let hh = (angle * hc.f("sign", 1.0)).to_radians() * 0.5;
    let sn = hh.sin() / n;
    let q = qmul([p[3], p[4], p[5], p[6]], [ax[0] * sn, ax[1] * sn, ax[2] * sn, hh.cos()]);
    let (which, bone) = (hc.f("which", 0.0) as i32, hc.f("bone", 0.0) as i32);
    rig_write_rot(which, bone, 0.0, ax);
    h.write_slot = rig_write_abs(which, bone, [p[0], p[1], p[2]], q, 1);
    true
}

// ---------------------------------------------------------------- M.frame, part A
/// The frame's locals shared by its parts.
pub(super) struct Ctx {
    pub weapon: Handle,
    pub slot_comp: Handle,
    pub holder: usize,
    pub free: usize,
    pub dt: f64,
    pub cfg: &'static J,
    pub snd: &'static J,
    pub sc: &'static J,
    pub la: V3,
    pub b: V3,
    pub c: Q,
    pub a: V3,
    pub h: V3,
    pub empty: bool,
    pub sp: Option<V3>,
    pub db: Option<V3>,
    pub sb: Option<V3>,
    pub g_weapon: bool,
    pub gf: V3,
    pub gd: V3,
    pub gs: V3,
}
static EMPTY: J = J::Null;
fn snd_of<'a>(c: &'a Ctx, k: &str) -> Option<&'a str> {
    c.snd.s(k)
}
fn slide_read(c: &Ctx) -> Option<V3> {
    let (which, bone) = (c.sc.f("which", 0.0) as i32, c.sc.f("bone", 0.0) as i32);
    Some([rig_bone(which, bone, 0)?, rig_bone(which, bone, 1)?, rig_bone(which, bone, 2)?])
}
fn slide_locked_now(c: &Ctx) -> bool {
    let Some(lk) = c.sc.v3("lockLocal") else { return false };
    let Some(x) = slide_read(c) else { return false };
    let rl = c.sc.v3("restLocal").unwrap_or([0.0; 3]);
    len3([x[0] - lk[0], x[1] - lk[1], x[2] - lk[2]]) < len3([x[0] - rl[0], x[1] - rl[1], x[2] - rl[2]])
}
/// driveSlide: the slide written `r` metres back along its axis (from its lock base), its riders after it.
pub(super) fn drive_slide(s: &mut State, c: &Ctx, r: f64) {
    let sc = c.sc;
    let la = c.la;
    let (which, bone) = (sc.f("which", 0.0) as i32, sc.f("bone", 0.0) as i32);
    let sign = sc.f("sign", 1.0);
    let d = r * sign;
    let rl = sc.v3("restLocal");
    let rq = sc.v4("restRot");
    let sl = &mut s.frame.slide;
    if let Some(rl) = rl {
        let base = sl.lock_base.unwrap_or(rl);
        rig_write_abs(which, bone, [base[0] + la[0] * d, base[1] + la[1] * d, base[2] + la[2] * d], rq.unwrap_or([0.0, 0.0, 0.0, 1.0]), 1);
    } else {
        rig_write(which, bone, la.map(|v| v * d));
    }
    let riders = sc.g("riders").arr();
    if riders.is_empty() {
        return;
    }
    sl.hist_t += c.dt;
    sl.hist.push((sl.hist_t, d));
    while sl.hist.len() > 1 && sl.hist[0].0 < sl.hist_t - 0.30 {
        sl.hist.remove(0);
    }
    let dd = d - sl.hist_d;
    if dd > 1e-6 {
        sl.hist_dir = 1;
    } else if dd < -1e-6 {
        sl.hist_dir = -1;
    }
    let outward = sl.hist_dir >= 0;
    sl.hist_d = d;
    let delayed = |sl: &SlideS, del: Option<f64>| -> f64 {
        let Some(del) = del.filter(|v| *v > 0.0) else { return d };
        if sl.hist.len() < 2 {
            return d;
        }
        let want = sl.hist_t - del;
        if sl.hist[0].0 >= want {
            return sl.hist[0].1;
        }
        for k in (1..sl.hist.len()).rev() {
            let (a, b) = (sl.hist[k - 1], sl.hist[k]);
            if a.0 <= want && want <= b.0 {
                let span = b.0 - a.0;
                let t2 = if span > 1e-6 { (want - a.0) / span } else { 0.0 };
                return a.1 + (b.1 - a.1) * t2;
            }
        }
        d
    };
    let mut lock_d = 0.0;
    if let (Some(lb), Some(rl)) = (sl.lock_base, rl) {
        lock_d = ((lb[0] - rl[0]) * la[0] + (lb[1] - rl[1]) * la[1] + (lb[2] - rl[2]) * la[2]) * sign;
    }
    if sl.rider_v.len() < riders.len() {
        sl.rider_v.resize(riders.len(), 0.0);
    }
    for (i, rd) in riders.iter().enumerate() {
        let mut v = d;
        if rd.b("abs") {
            v = d + lock_d;
        }
        if rd.g("delayOut").present() || rd.g("delayHome").present() || rd.g("delay").present() {
            let del = if outward { rd.fo("delayOut").or(rd.fo("delay")) } else { rd.fo("delayHome").or(rd.fo("delay")) };
            v = delayed(sl, del);
        } else if let Some(lag) = rd.fo("lag").filter(|l| *l > 0.0) {
            let prev = sl.rider_v[i];
            v = prev + (v - prev) * (1.0 - (-c.dt / lag).exp());
        }
        sl.rider_v[i] = v;
        let rbone = rd.f("bone", -1.0) as i32;
        let travel = sc.f("travel", 1.0);
        if rbone == bone {
            if let (Some(turn), Some(rl)) = (rd.fo("turn"), rl) {
                let ft = (v / rd.f("turnAt", travel)).clamp(0.0, 1.0);
                let ax = rd.v3("axis").unwrap_or([0.0, 0.0, 1.0]);
                let hh = (turn * ft).to_radians() * 0.5;
                let sn = hh.sin();
                let q = qmul(rq.unwrap_or([0.0, 0.0, 0.0, 1.0]), [ax[0] * sn, ax[1] * sn, ax[2] * sn, hh.cos()]);
                let base = sl.lock_base.unwrap_or(rl);
                rig_write_abs(which, bone, [base[0] + la[0] * d, base[1] + la[1] * d, base[2] + la[2] * d], q, 1);
            }
        } else if let Some(keys) = rd.g("turnKeys").as_array().filter(|k| !k.is_empty()) {
            // AN AUTHORED HINGE (main's 05481c080, the Metel): its parent-local rest and the keys pairing metres from
            // home with degrees from rest; written absolute, any relative turn cleared first
            let key = |k: &J| (k.get(0).and_then(J::as_f64).unwrap_or(0.0), k.get(1).and_then(J::as_f64).unwrap_or(0.0));
            let mut angle = key(&keys[keys.len() - 1]).1;
            for j in 1..keys.len() {
                let (ka, kb) = (key(&keys[j - 1]), key(&keys[j]));
                if v <= kb.0 {
                    let f = ((v - ka.0) / (kb.0 - ka.0)).max(0.0);
                    angle = ka.1 + (kb.1 - ka.1) * f;
                    break;
                }
            }
            let offset = v * rd.f("ratio", 1.0);
            let x = la.map(|l| l * offset);
            let ax = rd.v3("axis").unwrap_or([0.0, 0.0, 1.0]);
            let p = rd.v3("restLocal").unwrap_or([0.0; 3]);
            let q = rd.v4("restRot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let half = angle.to_radians() * 0.5;
            let sn = half.sin();
            let qq = qmul(q, [ax[0] * sn, ax[1] * sn, ax[2] * sn, half.cos()]);
            rig_write_rot(which, rbone, 0.0, ax);
            rig_write_abs(which, rbone, [p[0] + x[0], p[1] + x[1], p[2] + x[2]], qq, 1);
        } else if let Some(vec) = rd.v3("vec") {
            rig_write(which, rbone, vec.map(|x| x * v));
        } else {
            let mut rr2 = v * rd.f("ratio", 1.0);
            if let Some(cap) = rd.fo("cap") {
                rr2 = rr2.min(cap);
            }
            rig_write(which, rbone, la.map(|x| x * rr2));
        }
        if let (Some(turn), true) = (rd.fo("turn"), rbone != bone) {
            let ft = (v / rd.f("turnAt", travel)).clamp(0.0, 1.0);
            let ax = rd.v3("axis").unwrap_or([0.0, 0.0, 1.0]);
            rig_write_rot(which, rbone, turn * ft, ax);
        }
    }
}
/// Find the weapon's own `SlotComponent` that exposes `slot_name` (never the player's `ItemAttachmentSlots`!).
fn weapon_slot_comp(weapon: &Handle, slot_name: &str) -> Option<Handle> {
    super::belt::components(weapon)
        .into_iter()
        .find(|c| super::hand_collision::is_a(c, "entSlotComponent") && slot_world(c, slot_name).is_some())
}
/// Resolve a slide grip JSON entry for closed vs locked-open slide state (applying optional
/// `lockedOff`/`lockedRot`/`lockedPose` overrides when the slide is retracted on its slide stop).
fn resolve_slide_grip(recorded: &J, is_open: bool) -> J {
    if is_open && (recorded.g("lockedOff").present() || recorded.g("lockedPose").present()) {
        let mut m = recorded.clone();
        if let Some(obj) = m.as_object_mut() {
            if let Some(lo) = obj.get("lockedOff").cloned() {
                obj.insert("off".into(), lo);
            }
            if let Some(lr) = obj.get("lockedRot").cloned() {
                obj.insert("rot".into(), lr);
            }
            if let Some(lp) = obj.get("lockedPose").cloned() {
                obj.insert("pose".into(), lp);
            }
        }
        m
    } else {
        recorded.clone()
    }
}
/// Live slide bone local position read directly from the weapon's anim rig (`rig_bone`).
fn slide_read_cfg(sc: &J) -> Option<V3> {
    let (which, bone) = (sc.f("which", 0.0) as i32, sc.f("bone", 0.0) as i32);
    Some([rig_bone(which, bone, 0)?, rig_bone(which, bone, 1)?, rig_bone(which, bone, 2)?])
}
/// Whether a live slide bone resting near `lockLocal` should re-sync `sl.locked = true` (e.g. when REDengine
/// finished empty-mag lockback while the pistol was airborne). Must NEVER re-lock once the user has already
/// unlatched (`racked`), started a spring release (`releasing`), or explicitly closed the slide (`user_closed`).
fn should_resync_slide_lock(locked: bool, user_closed: bool, racked: bool, releasing: bool, live_back: f64, lock_dist_cfg: f64) -> bool {
    !locked && !user_closed && !racked && !releasing && lock_dist_cfg > 0.005 && live_back >= 0.80 * lock_dist_cfg
}

/// Compute the slide's true live rearward displacement (m) & whether it is currently locked back / open:
/// combines live `rig_bone` reading (catching REDengine lockback that finished during flight!), `sl.locked`,
/// `sl.rack`, and any `extra_rack` (`gun_flight` `f.rack.0`).
fn slide_live_back(s: &mut State, weapon: &Handle, cfg: &J, extra_rack: f64) -> (f64, bool) {
    let sc = cfg.g("slide");
    let travel = sc.f("travel", 0.0);
    if travel <= 0.0 {
        return (0.0, false);
    }
    let rl = sc.v3("restLocal");
    let lk = sc.v3("lockLocal");
    let la = sc.v3("localAxis").unwrap_or([0.0, 0.0, -1.0]);
    let sign = sc.f("sign", 1.0);
    let lock_dist_cfg = match (rl, lk) {
        (Some(r), Some(l)) => len3([r[0] - l[0], r[1] - l[1], r[2] - l[2]]),
        _ => 0.0,
    };
    let max_dist = travel.max(lock_dist_cfg + 0.006);
    let key = super::belt::entity_hash(weapon);
    let same_key = key.is_some() && s.frame.slide.weapon_key == key;
    let mut locked = same_key && s.frame.slide.locked;
    let mut live_back = 0.0;
    if let (Some(r), Some(x)) = (rl, slide_read_cfg(sc)) {
        let proj = ((x[0] - r[0]) * la[0] + (x[1] - r[1]) * la[1] + (x[2] - r[2]) * la[2]) * sign;
        if proj.is_finite() && proj > 0.002 && proj <= max_dist + 0.02 {
            live_back = proj.clamp(0.0, max_dist);
            if same_key
                && should_resync_slide_lock(
                    locked,
                    s.frame.slide.user_closed,
                    s.frame.slide.racked,
                    s.frame.slide.releasing,
                    live_back,
                    lock_dist_cfg,
                )
            {
                // REDengine finished its empty-mag recoil-to-lockback while the pistol was airborne/detached:
                // re-sync `sl.locked = true` so catches and one-hand racks preserve lock-back!
                s.frame.slide.locked = true;
                locked = true;
            }
        }
    }
    let state_lock = if locked { lock_dist_cfg } else { 0.0 };
    let state_rack = if same_key { s.frame.slide.rack.max(0.0) } else { 0.0 };
    let back = live_back.max(state_lock + state_rack).max(extra_rack.max(0.0)).clamp(0.0, max_dist);
    let is_open = locked || (lock_dist_cfg > 0.005 && back >= 0.50 * lock_dist_cfg);
    (back, is_open)
}
/// The slide's slot in the gun's own frame, read while the gun is in the hand with its slide home (the slot's and the
/// gun's world transforms come from the same pass there, so neither lags the other; in the air they do).
pub(super) fn note_slide_home(s: &mut State, weapon: &Handle, slot_comp: &Handle) {
    let Some(cfg) = cfg_for(s, weapon) else { return };
    let sc = cfg.g("slide");
    let sl = &s.frame.slide;
    if !sc.present() || sl.grabbed || sl.releasing || sl.locked || sl.shot_empty || sl.rack > 0.0005 {
        return;
    }
    // Never pollute `home_local` while the slide bone is recoiling or sitting back on its slide stop!
    if let (Some(rl), Some(x)) = (sc.v3("restLocal"), slide_read_cfg(sc)) {
        if len3([x[0] - rl[0], x[1] - rl[1], x[2] - rl[2]]) > 0.0025 {
            return;
        }
    }
    let (Some(key), Some(name)) = (super::belt::entity_hash(weapon), sc.s("slot")) else { return };
    let Some((sp, _)) = slot_world(slot_comp, name) else { return };
    let (Ok(wp), Ok(wq)) = (m::<[f32; 4]>(weapon, "GetWorldPosition", &[]), m::<[f32; 4]>(weapon, "GetWorldOrientation", &[])) else { return };
    let (wp, wq) = (super::belt::f3(wp), f4(wq));
    let l = qrot([-wq[0], -wq[1], -wq[2], wq[3]], [sp[0] - wp[0], sp[1] - wp[1], sp[2] - wp[2]]);
    if len3(l) < 0.6 {
        s.frame.slide.home_local = Some((key, l));
    }
}
/// How a hand holds the slide: the hand's pose in the gun's frame, the finger pose's name and the grip's style.
pub(super) struct SlideGrip {
    pub p: V3,
    pub q: Q,
    pub pose: String,
    pub style: String,
    /// how far the hand is from it: the choice's score, metres and degrees
    pub score: f64,
    pub off: f64,
    pub turn: f64,
}
/// VR seats a hand on discrete solid-serration GrabPoints parented directly to the moving slide transform
/// (`InteractionHand.InteractableGrabPosition / InteractableGrabRotation`, `GetBestGrabPoint`, `shapeAllowSliding=0`,
/// `shapeAllowFlip=0`): the hand tracks lock-back & partial rack automatically and NEVER slides across the open
/// ejection port or exposed barrel.
pub(super) fn slide_grip(s: &mut State, weapon: &Handle, side: usize, hand: (V3, Q), span: (f64, f64)) -> Option<SlideGrip> {
    slide_grip_at(s, weapon, side, hand, span, 0.0)
}
pub(super) fn slide_grip_at(s: &mut State, weapon: &Handle, side: usize, hand: (V3, Q), span: (f64, f64), extra_rack: f64) -> Option<SlideGrip> {
    slide_grips_at(s, weapon, side, hand, span, extra_rack)?.into_iter().min_by(|a, b| a.score.total_cmp(&b.score))
}
/// The middle of the palm in the hand bone's frame.
pub(super) fn palm_of(side: usize) -> V3 {
    [if side == 0 { 0.065 } else { -0.065 }, 0.0, 0.0]
}
/// A grip's weight for a hand (both poses in the gun's frame): VR, less is better; and the distance and the turn.
pub(super) fn grip_weight(side: usize, hand: (V3, Q), grip: (V3, Q)) -> (f64, f64, f64) {
    let palm = palm_of(side);
    let (a, b) = (qrot(hand.1, palm), qrot(grip.1, palm));
    let d = len3([0, 1, 2].map(|k| hand.0[k] + a[k] - grip.0[k] - b[k]));
    let dq = (0..4).map(|i| hand.1[i] * grip.1[i]).sum::<f64>().abs().min(1.0);
    let turn = 2.0 * dq.acos().to_degrees();
    (d * (1.0 + 0.25 * (turn / 180.0).min(1.0)), d, turn)
}
/// Every recorded grip of the slide for that hand, scored against the hand as it met the gun (accounting for live
/// slide lock-back and partial rack displacement, VR style).
pub(super) fn slide_grips(s: &mut State, weapon: &Handle, side: usize, hand: (V3, Q), span: (f64, f64)) -> Option<Vec<SlideGrip>> {
    slide_grips_at(s, weapon, side, hand, span, 0.0)
}
pub(super) fn slide_grips_at(s: &mut State, weapon: &Handle, side: usize, hand: (V3, Q), _span: (f64, f64), extra_rack: f64) -> Option<Vec<SlideGrip>> {
    let cfg = cfg_for(s, weapon)?;
    let sc = cfg.g("slide");
    if !sc.present() || cfg.g("shotgun").present() {
        return None;
    }
    let key = super::belt::entity_hash(weapon)?;
    let (cur_back, is_open) = slide_live_back(s, weapon, cfg, extra_rack);
    let pull_dir = sc.f("pullDirection", 1.0);
    let slot_name = sc.s("slot")?;
    // Prefer the cached closed-slide home shifted back by live `cur_back`; if never seen closed (e.g. drawn
    // empty/locked back), look up the weapon's own `SlotComponent` (NOT player's `ItemAttachmentSlots`!).
    let home = if let Some((_, home0)) = s.frame.slide.home_local.filter(|(k, _)| *k == key) {
        [home0[0], home0[1] - cur_back * pull_dir, home0[2]]
    } else {
        let slot_comp = weapon_slot_comp(weapon, slot_name)?;
        let (sp, _) = slot_world(&slot_comp, slot_name)?;
        let wp = super::belt::f3(m::<[f32; 4]>(weapon, "GetWorldPosition", &[]).ok()?);
        let wq = f4(m::<[f32; 4]>(weapon, "GetWorldOrientation", &[]).ok()?);
        let live = qrot([-wq[0], -wq[1], -wq[2], wq[3]], [sp[0] - wp[0], sp[1] - wp[1], sp[2] - wp[2]]);
        if len3(live) >= 0.6 {
            return None;
        }
        live
    };
    // Support both `"basis": "weapon"` (standard) and legacy barrel/mag basis (Malorian 3516) by computing
    // the gun-local basis quaternion `basis_q` in weapon space (`identity` for `"basis": "weapon"`).
    let basis_q = if cfg.s("basis") == Some("weapon") {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        let slot_comp = weapon_slot_comp(weapon, slot_name)?;
        let br = cfg.g("barrel");
        let (Some(fn_), Some(bn_)) = (br.s("front"), br.s("back")) else { return None };
        let (Some((fp, _)), Some((bp, _))) = (slot_world(&slot_comp, fn_), slot_world(&slot_comp, bn_)) else { return None };
        let wp = super::belt::f3(m::<[f32; 4]>(weapon, "GetWorldPosition", &[]).ok()?);
        let wq = f4(m::<[f32; 4]>(weapon, "GetWorldOrientation", &[]).ok()?);
        let iwq = [-wq[0], -wq[1], -wq[2], wq[3]];
        let fl = qrot(iwq, [fp[0] - wp[0], fp[1] - wp[1], fp[2] - wp[2]]);
        let bl = qrot(iwq, [bp[0] - wp[0], bp[1] - wp[1], bp[2] - wp[2]]);
        let vnorm = |v: V3| {
            let l = len3(v).max(1e-9);
            [v[0] / l, v[1] / l, v[2] / l]
        };
        let gf = vnorm([fl[0] - bl[0], fl[1] - bl[1], fl[2] - bl[2]]);
        let gd0 = [0.0, 0.0, -1.0];
        let d = gd0[0] * gf[0] + gd0[1] * gf[1] + gd0[2] * gf[2];
        let gd = vnorm([gd0[0] - gf[0] * d, gd0[1] - gf[1] * d, gd0[2] - gf[2] * d]);
        let gs = vnorm([gf[1] * gd[2] - gf[2] * gd[1], gf[2] * gd[0] - gf[0] * gd[2], gf[0] * gd[1] - gf[1] * gd[0]]);
        basis_quat(gf, gd, gs)
    };
    let mut all = Vec::new();
    for (style, recorded) in sc.g("grips").as_object()? {
        let rec_use = resolve_slide_grip(recorded, is_open);
        for g in hand_grips(&rec_use, side, true, sc.s("handleSide")) {
            let (Some(o), Some(q), Some(pose)) = (g.v3("off"), g.v4("rot"), g.s("pose")) else { continue };
            let o_w = qrot(basis_q, o);
            let raw_q = qmul(basis_q, q);
            let ql = (raw_q[0] * raw_q[0] + raw_q[1] * raw_q[1] + raw_q[2] * raw_q[2] + raw_q[3] * raw_q[3]).sqrt().max(1e-9);
            let q_w = [raw_q[0] / ql, raw_q[1] / ql, raw_q[2] / ql, raw_q[3] / ql];
            let p = [home[0] + o_w[0], home[1] + o_w[1], home[2] + o_w[2]];
            let (score, off, turn) = grip_weight(side, hand, (p, q_w));
            all.push(SlideGrip { p, q: q_w, pose: pose.to_string(), style: style.clone(), score, off, turn });
        }
    }
    Some(all)
}
/// Slide travel distance (m) for `weapon`, pure read-only query (no bone writes or side effects).
pub(super) fn slide_travel(s: &mut State, weapon: &Handle) -> Option<f64> {
    let cfg = cfg_for(s, weapon)?;
    let sc = cfg.g("slide");
    let (_, _) = (sc.v3("restLocal")?, sc.v3("localAxis")?);
    let travel = sc.f("travel", 0.0);
    (travel > 0.0).then_some(travel)
}
/// Current slide-lock rearward offset (m) for `weapon`: returns > 0 ONLY while the slide-stop latch is actually
/// engaged (`sl.locked`, synced once from live `rig_bone` when REDengine locked open during flight). Once
/// `one_hand_unlock_slide` clears `sl.locked`, returns 0.0 immediately even while the bone is still moving forward.
pub(super) fn slide_lock_offset(s: &mut State, weapon: &Handle) -> f64 {
    let Some(cfg) = cfg_for(s, weapon) else { return 0.0 };
    let sc = cfg.g("slide");
    let lock_dist_cfg = match (sc.v3("restLocal"), sc.v3("lockLocal")) {
        (Some(rl), Some(lk)) => len3([rl[0] - lk[0], rl[1] - lk[1], rl[2] - lk[2]]),
        _ => return 0.0,
    };
    let (back, _) = slide_live_back(s, weapon, cfg, 0.0);
    let key = super::belt::entity_hash(weapon);
    let latched = key.is_some() && s.frame.slide.weapon_key == key && s.frame.slide.locked;
    if latched {
        back.max(lock_dist_cfg)
    } else {
        0.0
    }
}
/// Release the slide-stop latch during a one-hand inertial rack so the recoil spring can drive the slide
/// smoothly from `lockLocal` all the way forward to closed battery (`restLocal`).
pub(super) fn one_hand_unlock_slide(s: &mut State, weapon: &Handle) {
    let Some(key) = super::belt::entity_hash(weapon) else { return };
    if s.frame.slide.weapon_key == Some(key) && s.frame.slide.locked {
        let snd = cfg_for(s, weapon).and_then(|c| c.g("sounds").s("slidePull"));
        s.frame.slide.locked = false;
        s.frame.slide.lock_base = None;
        s.frame.slide.shot_empty = false;
        s.frame.slide.racked = true;
        play_snd(weapon, snd);
    }
}
/// THE ONE-HAND RACK (gun_flight.rs, item 4): a pistol caught by its slide and hanging from it is racked by a sharp pull
/// of that hand -- gun_flight drives the stroke `frac` (0 home .. 1 back) and moves the frame out of the hand; here the
/// slide bone is written at that stroke (absolute, from its rest, as the hand's own rack writes it), its pull sound and
/// full round/case ejection at the back (matching `slide_grabbed`: live round via `eject_pistol_round` or `ejectFx`,
/// fired case via `ejectFx`, `eject` sound and landing sound), the release sound home with the next round chambered and
/// the slide off its stop; at home the bone goes back to the animation (or stays held at `restLocal` when `user_closed`
/// on an empty gun so REDengine never snaps a closed empty slide back open). Its travel in metres; None without a slide.
pub(super) fn one_hand_rack(s: &mut State, weapon: &Handle, slot_comp: &Handle, cfg: &'static J, frac: f64) -> Option<f64> {
    let sc = cfg.g("slide");
    let (Some(rl), Some(la)) = (sc.v3("restLocal"), sc.v3("localAxis")) else { return None };
    let travel = sc.f("travel", 0.0);
    if travel <= 0.0 {
        return None;
    }
    let wkey = super::belt::entity_hash(weapon);
    if wkey != s.frame.slide.weapon_key {
        new_weapon(s, cfg, wkey);
    }
    let (which, bone) = (sc.f("which", 0.0) as i32, sc.f("bone", 0.0) as i32);
    let rest_rot = sc.v4("restRot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let lock_dist = if let (true, Some(lk)) = (s.frame.slide.locked, sc.v3("lockLocal")) {
        len3([rl[0] - lk[0], rl[1] - lk[1], rl[2] - lk[2]])
    } else {
        0.0
    };
    let max_dist = travel.max(lock_dist + 0.006);
    let dist_m = if s.frame.slide.locked && lock_dist > 0.0 {
        (frac.max(0.0) * travel).clamp(lock_dist, max_dist)
    } else {
        (frac.max(0.0) * travel).clamp(0.0, max_dist)
    };
    let d = dist_m * sc.f("sign", 1.0);
    let snd = cfg.g("sounds");
    let am = mag_ammo(weapon).unwrap_or(0);
    s.frame.slide.ammo = Some(am);
    // If the gun was caught by its slide before slide_ammo ran, mirror slide_ammo's chamber initialization.
    if am > 0 && !s.frame.slide.chambered && !s.frame.slide.fired && !s.frame.slide.racked && s.frame.mag.pending.is_none() {
        s.frame.slide.chambered = true;
    }
    let eject_at = super::gun_flight::RACK_EJECT_FRAC;
    // Never falsely trip `racked`/`slidePull` just from resting on the slide stop (where `lock_dist / travel >= 0.80`).
    let drawn_back = !s.frame.slide.locked && frac >= eject_at;
    if drawn_back && !s.frame.slide.racked {
        s.frame.slide.racked = true;
        play_snd(weapon, snd.s("slidePull"));
        let fx = sc.s("ejectFx");
        let has_round = sc.g("chamberRound").present();
        let live = sc.g("ejectLiveRound");
        if live != &J::Bool(false) && s.frame.slide.chambered && am > 0 && consume_ammo(weapon, 1) {
            s.frame.slide.chambered = false;
            s.frame.slide.eject_t = has_round.then_some(0.0);
            s.frame.slide.spent = Some(true);
            s.frame.slide.own_spend_at = Some(super::belt::now());
            if s.frame.slide.chamber_plus_one {
                s.frame.slide.chamber_plus_one = false;
                let cap = s.frame.slide.plus_one_cap;
                if cap > 0 {
                    set_mag_ammo(s, weapon, cap);
                }
            } else if am <= 1 {
                s.frame.slide.shot_empty = false;
                s.frame.slide.locked = false;
                if sc.g("lockLocal").present() {
                    s.frame.slide.user_closed = true;
                }
            }
            play_snd(weapon, snd.s("eject"));
            let mut visible = has_round;
            if live == &J::Bool(true) && !slot_comp.is_null() {
                visible = super::reload_shotgun::eject_pistol_round(s, weapon, slot_comp, sc.s("slot"));
            }
            if !visible {
                play_fx(weapon, fx);
            }
            if visible || fx.is_some() {
                let mut cs = s.frame.slide.case_snd.take();
                case_land(s, weapon, &mut cs);
                s.frame.slide.case_snd = cs;
            }
        } else if s.frame.slide.fired {
            s.frame.slide.fired = false;
            play_snd(weapon, snd.s("eject"));
            play_fx(weapon, fx);
            if fx.is_some() || has_round {
                let mut cs = s.frame.slide.case_snd.take();
                case_land(s, weapon, &mut cs);
                s.frame.slide.case_snd = cs;
            }
        }
    } else if frac <= 0.08 && s.frame.slide.racked && !s.frame.slide.locked {
        let sl = &mut s.frame.slide;
        sl.racked = false;
        play_snd(weapon, snd.s("slideRelease"));
        (sl.locked, sl.lock_base, sl.shot_empty) = (false, None, false);
        // home as the hand's own rack leaves it: closed, a locked slide's charge given
        if let Some(p) = s.frame.mag.pending.filter(|p| *p > 0) {
            set_mag_ammo(s, weapon, p);
            s.frame.mag.pending = None;
            let now = super::belt::now();
            s.frame.slide.own_spend_at = Some(now);
            s.frame.slide.ammo_last = Some(p);
            s.frame.slide.user_closed = false;
            s.frame.slide.chambered = true;
        } else {
            let rem = mag_ammo(weapon).unwrap_or(0);
            s.frame.slide.chambered = rem > 0;
            if sc.g("lockLocal").present() && rem <= 0 {
                s.frame.slide.user_closed = true;
            }
        }
    }
    // Write the slide bone AFTER updating `user_closed` above so a single-frame close onto an empty gun writes
    // `rig_write_abs(..., restLocal, ...)` immediately instead of releasing the bone back to REDengine's open stop!
    if dist_m <= 0.0 {
        if sc.g("lockLocal").present() && s.frame.slide.user_closed && !s.frame.slide.locked {
            rig_write_abs(which, bone, rl, rest_rot, 1);
        } else {
            rig_write_off(which, bone);
        }
    } else if s.frame.slide.locked && lock_dist > 0.0 && (dist_m - lock_dist).abs() < 1e-5 {
        if let Some(lk) = sc.v3("lockLocal") {
            rig_write_abs(which, bone, lk, rest_rot, 1);
        } else {
            rig_write_abs(which, bone, [rl[0] + la[0] * d, rl[1] + la[1] * d, rl[2] + la[2] * d], rest_rot, 1);
        }
    } else {
        rig_write_abs(which, bone, [rl[0] + la[0] * d, rl[1] + la[1] * d, rl[2] + la[2] * d], rest_rot, 1);
    }
    Some(travel)
}
/// Whether this weapon has a chamber separate from its detachable magazine (+1 round stays in the gun
/// when the magazine is removed, and an empty chamber requires racking or slide-release to chamber).
pub(super) fn has_chamber(cfg: &J) -> bool {
    cfg.g("slide").present()
        && !cfg.g("mag").g("eject").present()
        && !cfg.g("shotgun").present()
        && !cfg.g("mag").b("cylinder")
}
/// Whether this weapon has at least one manual slide/bolt grip that the player can rack by hand.
/// Smart/tech pistols like Yukimura/Skippy/Genjiroh and Omaha/Lizzie have an animated slide lock (`lockLocal`)
/// released by stick-click, but NO manual slide grips (`grips: {}`): seating a fresh mag into their closed empty
/// chamber must immediately load ammo rather than softlocking in `mag.pending`.
pub(super) fn has_manual_rack(cfg: &J) -> bool {
    cfg.g("slide").g("grips").as_object().is_some_and(|o| !o.is_empty())
}
/// THE SLIDE STAYS FORWARD as the magazine leaves unless it was already locked back from firing the last shot.
/// Only firing the last round with a magazine seated locks the slide back; in all other empty cases it stays forward.
pub(super) fn slide_closed_on_mag_out(s: &mut State, cfg: &J, _had: i32) {
    if !s.frame.slide.locked {
        s.frame.slide.shot_empty = false;
        if cfg.g("slide").g("lockLocal").present() {
            s.frame.slide.user_closed = true;
        }
    }
}
/// Pistol slide pinch (`behind` grip on grip-racked pistols/revolvers) uses 2x preview/grab radius
/// and grabs with the free hand's trigger (left trigger in RH mode), while `overhand` stays on grip at 1x radius.
pub(super) fn is_pistol_pinch(sc: &J, style: &str) -> bool {
    style == "behind" && sc.s("grabWith").is_none()
}
/// Long-gun bolt / charging handle (`grabWith == "trigger"` on rifles, SMGs, snipers, LMGs, box-mag shotguns)
/// uses 2x grab radius so reaching the charging handle in VR is effortless without interfering with 2H fore-end GRIP.
pub(super) fn is_long_gun_bolt(sc: &J) -> bool {
    sc.s("grabWith") == Some("trigger")
}
fn style_grab_with(sc: &J, style: &str) -> Option<&'static str> {
    if is_pistol_pinch(sc, style) || is_long_gun_bolt(sc) {
        Some("trigger")
    } else {
        None
    }
}
fn style_radius(sc: &J, style: &str) -> f64 {
    let base = sc.f("previewRadius", 0.05);
    if is_pistol_pinch(sc, style) || is_long_gun_bolt(sc) {
        base * 2.0
    } else {
        base
    }
}
/// The hand `side` holds the slide: its rack grab, the hand still squeezing.
pub(super) fn slide_held_by(s: &State, cfg: &J, side: usize) -> bool {
    let sc = cfg.g("slide");
    let sl = &s.frame.slide;
    let gw = sl.grab_with.or_else(|| sc.s("grabWith"));
    sc.present() && !cfg.g("shotgun").present() && sl.grabbed && sl.hand == Some(side) && squeeze(gw, side)
}
/// The hand's grab of the slide ended as a hand-off to `gun_flight`'s one-hand slide hold (`Phase::Slide`):
/// preserves the slide's exact current rearward displacement (`cur_back`) so neither a locked-back slide nor
/// an unlatched/partly-racked slide ever teleports out from under the fingers. Returns `(pin, cur_back)`.
pub(super) fn slide_hand_over(s: &mut State, weapon: &Handle, cfg: &J, side: usize) -> (Option<(V3, Option<Q>)>, f64) {
    if !slide_held_by(s, cfg, side) {
        return (None, 0.0);
    }
    let pin = s.frame.slide.pin.take();
    let sc = cfg.g("slide");
    // the hand's stop is not let off here: the one-hand hold writes the same one in this frame (gun_flight.rs pin_hand),
    // and a frame with none had the hand spring to the controller and back over a fifth of a second, the gun with it
    if pin.is_none() {
        stop_model(side, false, [0.0; 3]);
        stop_rot(side, 0, [0.0, 0.0, 0.0, 1.0]);
    }
    if s.owned_hand == Some(side) {
        s.owned_hand = None;
    }
    pull_in_reset(s);
    let travel = sc.f("travel", 0.0);
    let rl = sc.v3("restLocal");
    let lk = sc.v3("lockLocal");
    let la = sc.v3("localAxis").unwrap_or([0.0, 0.0, -1.0]);
    let rest_rot = sc.v4("restRot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let sign = sc.f("sign", 1.0);
    let sl = &mut s.frame.slide;
    let lock_dist = match (sl.locked, rl, lk) {
        (true, Some(r), Some(l)) => len3([r[0] - l[0], r[1] - l[1], r[2] - l[2]]),
        _ => 0.0,
    };
    let max_dist = travel.max(lock_dist + 0.006);
    let cur_back = if travel > 0.0 { (lock_dist + sl.rack).clamp(0.0, max_dist) } else { 0.0 };
    let pulled = sl.racked || sl.catch_off;
    (sl.grabbed, sl.releasing, sl.release_pending, sl.trip, sl.hand, sl.grab_with, sl.lt_near, sl.catch_off, sl.drain) = (false, false, false, false, None, None, false, false, 0.0);
    (sl.rack, sl.racked, sl.moved, sl.snd_rider, sl.lock_base) = (0.0, false, false, false, None);
    let which = sc.f("which", 0.0) as i32;
    let bone = sc.f("bone", 0.0) as i32;
    if pulled && cur_back > 0.002 && rl.is_some() {
        // Unlatched / pulled back while the grip hand released: keep the slide at `cur_back` and mark `racked = true`
        // so `one_hand_rack`'s recoil spring smoothly pulls the frame rearward under the hand as the slide runs home.
        sl.locked = false;
        sl.shot_empty = false;
        sl.racked = true;
        let rl = rl.unwrap();
        let d = cur_back * sign;
        rig_write_abs(which, bone, [rl[0] + la[0] * d, rl[1] + la[1] * d, rl[2] + la[2] * d], rest_rot, 1);
    } else if pulled {
        sl.locked = false;
        sl.shot_empty = false;
        play_snd(weapon, cfg.g("sounds").s("slideRelease"));
        if let Some(p) = s.frame.mag.pending.filter(|p| *p > 0) {
            set_mag_ammo(s, weapon, p);
            s.frame.mag.pending = None;
            let now = super::belt::now();
            s.frame.slide.own_spend_at = Some(now);
            s.frame.slide.ammo_last = Some(p);
            s.frame.slide.chambered = true;
            s.frame.slide.user_closed = false;
        } else {
            let rem = mag_ammo(weapon).unwrap_or(0);
            s.frame.slide.chambered = rem > 0;
            if sc.g("lockLocal").present() && rem <= 0 {
                s.frame.slide.user_closed = true;
            }
        }
        if let (Some(r), true) = (rl, sc.g("lockLocal").present() && s.frame.slide.user_closed) {
            rig_write_abs(which, bone, r, rest_rot, 1);
        } else {
            rig_write_off(which, bone);
        }
    } else if sl.locked && lock_dist > 0.0 {
        // Still latched on the slide stop: actively hold `lockLocal` so slot handoff never snaps it forward.
        if let Some(l) = lk {
            rig_write_abs(which, bone, l, rest_rot, 1);
        }
    } else if cur_back > 0.002 && rl.is_some() {
        // Closed slide was pulled partway back without tripping rack; let `one_hand_rack` spring it closed cleanly.
        let rl = rl.unwrap();
        let d = cur_back * sign;
        rig_write_abs(which, bone, [rl[0] + la[0] * d, rl[1] + la[1] * d, rl[2] + la[2] * d], rest_rot, 1);
    } else if let (Some(r), true) = (rl, sc.g("lockLocal").present() && sl.user_closed) {
        rig_write_abs(which, bone, r, rest_rot, 1);
    } else {
        rig_write_off(which, bone);
    }
    for rd in sc.g("riders").arr() {
        if let Some(b) = rd.fo("bone") {
            rig_write_off(which, b as i32);
        }
    }
    (pin, cur_back)
}
/// The chambered round's bones handed back to the animation (main's releaseRoundPose, 16c8d26fa): a write of zero is
/// an override still; a hidden spent case stays hidden but no longer owns a pose.
fn release_round_pose(s: &State, which: i32, bones: &[i32]) {
    for &bone in bones {
        rig_write_off(which, bone);
        if s.frame.slide.seated_shown == Some(false) {
            rig_write_scale(which, bone, 0.001);
        }
    }
}
fn show_seated(s: &mut State, c: &Ctx, v: f64) {
    let show = v > 0.5;
    s.frame.slide.seated_shown = Some(show);
    let scale = if show { 0.0 } else { 0.001 };
    let which = c.sc.f("which", 0.0) as i32;
    for bn in c.sc.g("chamberRound").g("bones").arr() {
        rig_write_scale(which, bn.as_f64().unwrap_or(0.0) as i32, scale);
    }
}
fn release_slide(s: &mut State, c: &Ctx) -> bool {
    let (which, bone) = (c.sc.f("which", 0.0) as i32, c.sc.f("bone", 0.0) as i32);
    rig_write_off(which, bone);
    for (i, rd) in c.sc.g("riders").arr().iter().enumerate() {
        if let Some(b) = rd.fo("bone") {
            rig_write_off(which, b as i32);
        }
        if let Some(v) = s.frame.slide.rider_v.get_mut(i) {
            *v = 0.0;
        }
    }
    (s.frame.slide.rack, s.frame.slide.lock_base) = (0.0, None);
    true
}
fn grip_target(c: &Ctx, g: &J, preview: bool) -> V3 {
    let o = g.v3("off").unwrap_or([0.0; 3]);
    let (mut x, mut y, mut z) = (o[0], o[1], o[2]);
    if preview {
        if let Some(po) = g.v3("previewOff") {
            (x, y, z) = (x + po[0], y + po[1], z + po[2]);
        }
    }
    let sp = c.sp.unwrap_or([0.0; 3]);
    [
        sp[0] + c.gf[0] * x + c.gd[0] * y + c.gs[0] * z,
        sp[1] + c.gf[1] * x + c.gd[1] * y + c.gs[1] * z,
        sp[2] + c.gf[2] * x + c.gd[2] * y + c.gs[2] * z,
    ]
}
fn reset_spin(s: &mut State) {
    let sp = &mut s.frame.spin;
    (sp.ang, sp.pp, sp.hand, sp.w, sp.det, sp.on) = (0.0, None, None, 0.0, None, false);
    if sp.faded {
        sp.faded = false;
        fade_out(s);
    }
}
/// Release any active slide or well pin belonging to `hand` so a hand that just became the gun's holder
/// (or a gun that went loose) never keeps a stale wrist stop or rotation lock.
pub(super) fn release_hand_if_holder(s: &mut State, hand: usize) {
    let mut cleared = false;
    if s.frame.slide.grabbed && s.frame.slide.hand == Some(hand) {
        let sl = &mut s.frame.slide;
        (sl.grabbed, sl.releasing, sl.trip, sl.hand, sl.grab_with, sl.lt_near, sl.pin, sl.held) = (false, false, false, None, None, false, None, None);
        cleared = true;
    }
    if let Some(wl) = s.frame.mag.well.as_mut() {
        if wl.held_by == Some(hand) {
            (wl.held_by, wl.grab, wl.hand_off) = (None, None, None);
            cleared = true;
        }
    }
    if s.frame.mag.mag_side == Some(hand) {
        (s.frame.mag.mag_side, s.frame.mag.magnet) = (None, 0);
        cleared = true;
    }
    if s.frame.mag.unpin_ease.is_some_and(|u| u.side == hand) {
        s.frame.mag.unpin_ease = None;
        s.frame.mag.in_well = false;
        cleared = true;
    }
    if cleared || s.owned_hand == Some(hand) {
        stop_model(hand, false, [0.0; 3]);
        stop_rot(hand, 0, [0.0, 0.0, 0.0, 1.0]);
        cvr_rig::vrik::arm::set_rel_stop(hand, None);
        if s.fade.hand == Some(hand) {
            fade_out(s);
        }
        if s.owned_hand == Some(hand) {
            s.owned_hand = None;
        }
        pull_in_reset(s);
    }
}
/// Release reload-owned hand pins while the gun is loose with no grip holder, preserving any hand
/// that `gun_flight` itself currently pins (e.g. `Phase::Slide`).
pub(super) fn release_for_loose(s: &mut State, flight_hand: Option<usize>) {
    (s.holder_ok, s.holder_seen, s.holder_for) = (None, None, 0.0);
    for side in 0..2 {
        if flight_hand == Some(side) {
            continue;
        }
        release_hand_if_holder(s, side);
    }
}
/// M.tickLooseRounds: what is already loose -- the litter, the racked-out cases, the falling shells and rounds -- goes on
/// every frame, whatever is in the hands and whoever has the gun (main's d495625fb).
pub(super) fn tick_loose_rounds(s: &mut State, dt: f64) {
    mag_litter_sweep(s);
    case_tick(s);
    super::reload_shotgun::tick_bodies(s, dt);
}
/// M.frame: one frame of the hand-driven reload.
pub(super) fn frame(s: &mut State, weapon: &Handle, slot_comp: &Handle, holder: Option<usize>, dt: f64) {
    super::reload_shotgun::tick_preview(s, dt);
    s.owned_hand = None;
    if !s.frame.slide.grabbed {
        pull_in_reset(s);
    }
    let Some(holder) = holder.filter(|_| !weapon.is_null() && !slot_comp.is_null()) else {
        s.flick.cancel();
        s.frame.mag.btn_was = true;
        s.frame.mag.wants_hand = None;
        set_trg(s, 0);
        reset_spin(s);
        if s.frame.mag.state == "well" && !weapon.is_null() {
            if let Some(n) = s.frame.mag.carried.take() {
                let cur = mag_ammo(weapon).unwrap_or(0);
                give_reserve(weapon, n);
                set_mag_ammo(s, weapon, cur + n);
            }
        }
        // If empty-handed (holstered), allow grabbing & holding a belt magazine with either hand (right or left)
        // for genuine magazine-fed weapons (`has_detachable_mag`).
        if super::reload_mag::tick_free_belt_mag(s, dt) {
            if s.frame.slide.grabbed {
                rig_write_clear();
                (s.frame.slide.grabbed, s.frame.slide.hand, s.frame.slide.grab_with, s.frame.slide.lt_near) = (false, None, None, false);
                clear_press(s);
            }
            super::reload_shotgun::lost(s);
            s.exit_at = "freebelt";
            return;
        }
        if s.frame.mag.state != "in" || s.frame.mag.ent_id.is_some() {
            mag_home(s);
        }
        if s.frame.slide.grabbed || s.fade.hand.is_some() || s.frame.mag.unpin_ease.is_some() || s.frame.mag.in_well {
            rig_write_clear();
            (s.frame.slide.grabbed, s.frame.slide.hand, s.frame.slide.grab_with, s.frame.slide.lt_near) = (false, None, None, false);
            s.frame.mag.unpin_ease = None;
            s.frame.mag.in_well = false;
            fade_reset(s);
            clear_press(s);
            for h in 0..2 {
                stop_model(h, false, [0.0; 3]);
                stop_rot(h, 0, [0.0, 0.0, 0.0, 1.0]);
                cvr_rig::vrik::arm::set_rel_stop(h, None);
            }
        }
        super::reload_shotgun::lost(s);
        s.frame.slide.preview_hand = None;
        cvr_rig::vrik::physhands::body::set_slide_preview(0, false);
        cvr_rig::vrik::physhands::body::set_slide_preview(1, false);
        s.exit_at = "noholder";
        return;
    };
    let cfg = cfg_for(s, weapon);
    if cfg.is_none_or(|c| !c.g("shotgun").present()) {
        super::reload_shotgun::lost(s);
    }
    let alt = cfg.and_then(|c| c.g("mag").fo("holdAlt")).filter(|_| s.frame.mag.state != "in");
    th_mask(s, alt.map_or(0, |a| 2f64.powf(a + 1.0).floor() as i32));
    let Some(cfg) = cfg else {
        s.frame.slide.preview_hand = None;
        cvr_rig::vrik::physhands::body::set_slide_preview(0, false);
        cvr_rig::vrik::physhands::body::set_slide_preview(1, false);
        s.exit_at = "nocfg";
        return;
    };
    let wkey = super::belt::entity_hash(weapon);
    if wkey != s.frame.slide.weapon_key {
        let keep_free = s
            .frame
            .mag
            .free_belt_cfg
            .filter(|id| Some(*id) == cfg.s("id"))
            .zip(s.frame.mag.hand.filter(|&h| h != holder));
        if let Some((_, h)) = keep_free {
            let route = s.frame.mag.route.take();
            let hold_on = s.hold.on[h];
            let hold_mesh = s.hold.mesh[h].clone();
            let hold_skin = s.hold.skin[h].clone();
            new_weapon(s, cfg, wkey);
            if hold_on {
                if let Some(mesh) = hold_mesh.as_deref() {
                    hold_show(s, h, mesh, hold_skin.as_deref());
                }
            }
            s.frame.mag.route = route.or_else(|| Some("carrier".into()));
            s.frame.mag.free_belt_cfg = None;
            s.frame.mag.state = "hand";
            s.frame.mag.hand = Some(h);
            s.frame.mag.seated_in_gun = true;
            s.frame.mag.from_belt = true;
            s.frame.mag.armed = true;
            s.frame.mag.depth = Some(1.0);
            s.frame.mag.variant = Some(1);
            s.frame.mag.ins_w = Some(0.0);
            belt_mag_taken(true);
            fade_in(s, h, cfg.g("mag").s("pose"));
        } else {
            s.frame.mag.free_belt_cfg = None;
            new_weapon(s, cfg, wkey);
        }
    }
    let flight_holder = super::gun_flight::grip_held_by().is_some();
    if flight_holder {
        // gun_flight explicitly owns which hand holds the grip (e.g. caught by the left hand out of a twirl):
        // do not debounce against the pre-flight holder, or the catching hand looks like the free hand for 0.25 s.
        (s.holder_seen, s.holder_for, s.holder_ok) = (Some(holder), 0.25, Some(holder));
    } else if s.was_flight_holder {
        // Returning from left-hand flight carry to dominant-hand grip: snap immediately without 0.25 s debounce.
        (s.holder_seen, s.holder_for, s.holder_ok) = (Some(holder), 0.25, Some(holder));
    } else {
        if Some(holder) != s.holder_seen {
            (s.holder_seen, s.holder_for) = (Some(holder), 0.0);
        } else {
            s.holder_for += dt;
        }
        if s.holder_ok.is_none() || (s.holder_for >= 0.25 && Some(holder) != s.holder_ok) {
            s.holder_ok = Some(holder);
        }
    }
    s.was_flight_holder = flight_holder;
    let holder = s.holder_ok.unwrap_or(holder);
    release_hand_if_holder(s, holder);
    if cfg.g("shotgun").present() {
        let (r, own) = super::reload_shotgun::frame(s, weapon, slot_comp, holder, dt, cfg);
        s.exit_at = r;
        s.owned_hand = own;
        return;
    }
    let free = if holder == 1 { 0 } else { 1 };
    let Some((b, cq)) = player_frame() else {
        s.exit_at = "noframe";
        return;
    };
    let barrel = cfg.g("barrel");
    let (Some(fr), Some(bk)) = (slot_model(slot_comp, barrel.s("front"), b, cq), slot_model(slot_comp, barrel.s("back"), b, cq)) else {
        s.exit_at = "nobarrel";
        return;
    };
    let a0 = [fr[0] - bk[0], fr[1] - bk[1], fr[2] - bk[2]];
    let al = len3(a0);
    if al < 1e-4 {
        return;
    }
    let a = a0.map(|v| v / al);
    let Some(h) = hand_model(free) else {
        s.exit_at = "nohand";
        return;
    };
    s.exit_at = "ok";
    let base: &'static J = if cfg.g("slide").present() { cfg.g("slide") } else { &EMPTY };
    let sc = slide_stroke(base, &mut s.frame.slide, &s.frame.mag);
    let mut c = Ctx {
        weapon: weapon.clone(),
        slot_comp: slot_comp.clone(),
        holder,
        free,
        dt,
        cfg,
        snd: cfg.g("sounds"),
        sc,
        la: sc.v3("localAxis").unwrap_or([0.0, 0.0, -1.0]),
        b,
        c: cq,
        a,
        h,
        empty: w0_is_empty(weapon),
        sp: None,
        db: None,
        sb: None,
        g_weapon: false,
        gf: a,
        gd: [0.0; 3],
        gs: [0.0; 3],
    };
    slide_lock(s, &c);
    press_tick(s, &c);
    slide_hold(s, &c);
    slide_basis(s, &mut c);
    slide_ammo(s, &c);
    if c.sp.is_some() && c.db.is_some() {
        if s.frame.slide.grabbed {
            s.frame.slide.preview_hand = None;
            slide_grabbed(s, &c);
            if super::reload_reach::on() {
                reach_publish(s, &c, None, "grabbed");
            }
        } else {
            slide_free(s, &c);
        }
    } else {
        s.frame.slide.preview_hand = None;
        if super::reload_reach::on() {
            reach_publish(s, &c, None, if c.sp.is_none() { "no slide position" } else { "no slide basis" });
        }
    }
    chamber_round(s, &c);
    fade_tick(s, dt, sc.fo("blendTime"));
    let slide_preview_side = if s.frame.slide.grabbed {
        None
    } else if s.frame.mag.slide_has_pose {
        Some(free)
    } else if let Some(ph) = s.frame.slide.preview_hand {
        if s.fade.hand == Some(ph) && s.fade.blend > 0.01 {
            Some(ph)
        } else {
            s.frame.slide.preview_hand = None;
            None
        }
    } else {
        None
    };
    cvr_rig::vrik::physhands::body::set_slide_preview(0, slide_preview_side == Some(0));
    cvr_rig::vrik::physhands::body::set_slide_preview(1, slide_preview_side == Some(1));
    belt_mag_taken(s.frame.mag.state == "hand" && s.frame.mag.from_belt);
    super::reload_mag::frame(s, &c);
    // Always enforce off-hand trigger ADS suppression when trigger-pinch / trigger-bolt is active or near,
    // even if `reload_mag::frame` returned early on a mag-less or slot-missing weapon.
    super::reload_mag::lt_block(s, s.frame.mag.lt_near || s.frame.slide.lt_near);
}
/// CVR_RELOAD_REACH: the free hand's slide as the frame saw it (reload_reach.rs).
fn reach_publish(s: &State, c: &Ctx, near: Option<super::reload_reach::Near>, note: &str) {
    let sc = c.sc;
    let hq = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(c.free as i32)]).map(f4);
    let why = if note.is_empty() { s.frame.slide.why.clone() } else { format!("{note}; {}", s.frame.slide.why) };
    super::reload_reach::publish(&super::reload_reach::Part {
        kind: "slide",
        weapon: c.cfg.s("id").unwrap_or("?"),
        free: c.free,
        near,
        hand: c.h,
        hand_rot: hq,
        axis: c.a,
        travel: sc.f("travel", 1.0),
        radius: if is_long_gun_bolt(sc) { sc.f("previewRadius", 0.05) * 2.0 } else { sc.f("previewRadius", 0.05) },
        angle_max: sc.f("styleAngleMax", 60.0),
        grab_with: sc.s("grabWith").unwrap_or("grip"),
        grabbed: s.frame.slide.grabbed,
        rack: s.frame.slide.rack,
        why: &why,
        exit: s.exit_at,
    });
}
/// A freshly drawn gun: chambered, the rig signatures registered, our magazine home.
fn new_weapon(s: &mut State, cfg: &J, wkey: Option<u64>) {
    s.frame.mag.btn_was = super::belt::shared(157) > 0.5;
    let sl = &mut s.frame.slide;
    sl.weapon_key = wkey;
    sl.chambered = true;
    (sl.shot_empty, sl.chamber_plus_one, sl.plus_one_cap, sl.plus_one_at) = (false, false, 0, 0.0);
    (sl.eject_t, sl.chase_v) = (None, None);
    (sl.fired, sl.ammo_last, sl.fired_at, sl.cycle_held, sl.racked, sl.cycle_hid) = (false, None, None, false, false, None);
    (sl.locked, sl.lock_base, sl.user_closed, sl.catch_off) = (false, None, false, false);
    sl.tagged = false;
    // a locked slide's charge is the reserve's already (seat_mag gave it); another weapon does not take it
    s.frame.mag.pending = None;
    rig_write_clear();
    native::<()>("VRRigReset", &[]);
    register_rig_list(super::reload_data::data().g("rigs").arr().iter().chain(cfg.g("rigs").arr().iter()));
    mag_home(s);
}
/// The known rig signatures (rigs.lua's list, the reload data's "rigs"): the recorder registers them before a take,
/// as the mod's registerRigs did.
pub(super) fn register_rigs() {
    register_rig_list(super::reload_data::data().g("rigs").arr().iter());
}
/// VRRigSignature for each rig of the list.
fn register_rig_list<'a>(rigs: impl Iterator<Item = &'a J>) {
    for r in rigs {
        let n = r.g("names").arr();
        let name = |k: usize| -> (i32, super::belt::ArgStr) {
            let e = n.get(k);
            (e.map_or(-1, |e| e.i(1).as_f64().unwrap_or(-1.0) as i32), super::belt::tdb_str(e.and_then(|e| e.i(2).as_str()).unwrap_or("")))
        };
        let (n1, n2, n3, n4) = (name(0), name(1), name(2), name(3));
        let slot = native::<i32>(
            "VRRigSignature",
            &[
                Value::Int32(r.f("which", 0.0) as i32),
                Value::Int32(r.f("bones", 0.0) as i32),
                Value::Int32(n1.0),
                n1.1.value(),
                Value::Int32(n2.0),
                n2.1.value(),
                Value::Int32(n3.0),
                n3.1.value(),
                Value::Int32(n4.0),
                n4.1.value(),
            ],
        );
        if slot == Some(-1) {
            cvr_host::log!("[Reload] RIG SIGNATURE REJECTED (table full): which={} bones={}\n", r.f("which", -1.0), r.f("bones", -1.0));
        }
    }
}
/// True ONLY for handguns with a real thumb-actuated spring slide-stop lever (Unity, Tamayura, Nue, Liberty,
/// Lexington, Ticon). Assault rifles (`arasaka_masamune`), SMGs (`arasaka_shingen`, `krausser_warden`),
/// revolvers (`techtronika_metel`), and non-rackable tech/smart pistols (`militech_omaha`, `arasaka_yukimura`)
/// must NEVER play the pistol thumb slide-release animation even when right-stick click releases their bolt/slider.
pub(super) fn has_pistol_slide_stop_anim(cfg: &J, sc: &J) -> bool {
    let is_handgun = cfg
        .g("mag")
        .s("mesh")
        .is_some_and(|m| m.to_ascii_lowercase().contains("\\handgun\\"));
    is_handgun
        && sc.s("grabWith").is_none()
        && (sc.g("grips").present() || sc.s("pressPose").is_some())
}
/// Physically unlocks a locked-back slide/bolt and slams it home with its release sound.
fn execute_slide_release(s: &mut State, c: &Ctx) {
    if s.frame.slide.locked && !(s.frame.slide.grabbed || s.frame.slide.releasing) {
        let lock_dist = match (c.sc.v3("restLocal"), c.sc.v3("lockLocal")) {
            (Some(rl), Some(lk)) => len3([rl[0] - lk[0], rl[1] - lk[1], rl[2] - lk[2]]),
            _ => c.sc.f("travel", 0.04) * 0.85,
        };
        s.frame.slide.locked = false;
        s.frame.slide.lock_base = None;
        s.frame.slide.shot_empty = false;
        s.frame.slide.rack = lock_dist.max(0.005);
        s.frame.slide.releasing = true;
        s.frame.slide.racked = s.frame.mag.pending.is_some_and(|p| p > 0);
        play_snd(&c.weapon, snd_of(c, "slideRelease"));
        drive_slide(s, c, s.frame.slide.rack);
    }
}
/// The slide's lock: locks back ONLY after firing the last round with a magazine seated (`shot_empty`);
/// in all other empty cases (dropped mag, racked empty, fired +1 without mag, drawn empty) stays forward.
fn slide_lock(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    if sc.g("lockLocal").present() && sc.g("restLocal").present() {
        if !c.empty {
            s.frame.slide.locked = false;
            s.frame.slide.shot_empty = false;
            if s.frame.mag.state == "in" || s.frame.mag.seated_in_gun {
                s.frame.slide.user_closed = false;
            }
        } else if s.frame.slide.shot_empty && !s.frame.slide.user_closed && slide_locked_now(c) {
            s.frame.slide.locked = true;
        } else if !s.frame.slide.shot_empty && !s.frame.slide.locked {
            s.frame.slide.user_closed = true;
        }
        let click = super::belt::shared(159) > 0.5;
        let edge = click && !s.frame.slide.click_prev;
        s.frame.slide.click_prev = click;
        let sl = &s.frame.slide;
        if edge && c.empty && sl.locked && !(sl.grabbed || sl.releasing || sl.release_pending) {
            let wid = c.cfg.s("id").unwrap_or("unknown");
            if has_pistol_slide_stop_anim(c.cfg, sc) {
                // Spring-slide pistol: play the holding-hand thumb reach+press animation first; the slide
                // stays physically locked until the thumb drives the slide-stop lever down (~80 ms).
                cvr_host::log!("[SlideLock] R3 release anim=true ({wid})\n");
                s.frame.slide.release_pending = true;
                trigger_press(s, c.holder, PressKind::SlideRelease);
            } else {
                // Rifles, SMGs, revolvers, and non-spring-slide weapons: release bolt/slider directly
                // without playing the pistol thumb animation or palm cant.
                cvr_host::log!("[SlideLock] R3 release anim=false ({wid})\n");
                execute_slide_release(s, c);
            }
        }
        if s.frame.slide.user_closed && !s.frame.slide.release_pending {
            s.frame.slide.locked = false;
        }
    } else {
        s.frame.slide.locked = false;
    }
}
/// Start a holding-hand thumb + palm-press interaction (SlideRelease on stick click, MagRelease on B/Y).
/// Runs on whichever hand currently holds the firearm (works symmetrically for right-handed and left-handed).
pub(super) fn trigger_press(s: &mut State, hand: usize, kind: PressKind) {
    if kind == PressKind::None {
        return;
    }
    if s.press.on {
        if let Some(prev) = s.press.hand.filter(|&h| h != hand) {
            clear_grip(prev);
        }
    }
    s.press = Press { t: 0.0, hand: Some(hand), on: false, kind };
}
/// Clear any active holding-hand thumb-press animation and palm shift immediately.
pub(super) fn clear_press(s: &mut State) {
    if s.press.on {
        if let Some(h) = s.press.hand {
            clear_grip(h);
        }
    }
    cvr_rig::vrik::reload::set_thumb_shift(-1, 0, 0.0);
    s.frame.slide.release_pending = false;
    s.press = Press { t: -1.0, hand: None, on: false, kind: PressKind::None };
}
/// VR 3-stage holding-hand thumb + palm-press choreography:
///   1) reach (`0..t_reach`): thumb moves onto the slide-stop lever / mag-catch button, palm begins press-in
///   2) press (`t_reach..t_reach+t_press`): thumb drives lever down / button inward, palm presses into grip
///   3) hold (`..+t_hold`) -> smoothstep return (`..+t_out`) back to normal firing grip.
fn press_tick_inner(s: &mut State, dt: f64, sc: Option<&J>) {
    if s.press.t < 0.0 || s.press.kind == PressKind::None {
        return;
    }
    let Some(hand) = s.press.hand else {
        clear_press(s);
        return;
    };
    let kind = s.press.kind;
    let (t_reach, t_press, t_hold, t_out, reach_name, press_name, shift_kind) = match kind {
        PressKind::SlideRelease => {
            let ti = sc.map_or(0.055, |sc| sc.f("pressIn", 0.055));
            let tp = 0.055;
            let th = sc.map_or(0.065, |sc| sc.f("pressHold", 0.065));
            let to = sc.map_or(0.145, |sc| sc.f("pressOut", 0.145));
            let press = sc.and_then(|sc| sc.s("pressPose")).unwrap_or("slide_thumb_press");
            (ti, tp, th, to, "slide_thumb_reach", press, 1)
        }
        PressKind::MagRelease => (0.055, 0.065, 0.070, 0.145, "mag_thumb_reach", "mag_thumb_press", 2),
        PressKind::None => return,
    };
    s.press.t += dt;
    let t = s.press.t;
    let total = t_reach + t_press + t_hold + t_out;
    let reach_pose = super::reload_data::pose(reach_name);
    let press_pose = super::reload_data::pose(press_name);
    if t >= total || press_pose.is_none() || s.fade.hand == Some(hand) {
        clear_press(s);
        return;
    }
    let smooth = |u: f64| {
        let u = u.clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let (blend, mix_u, shift_w) = if t < t_reach {
        let u = smooth(t / t_reach.max(1e-4));
        (u, 0.0, 0.55 * u)
    } else if t < t_reach + t_press {
        let u = smooth((t - t_reach) / t_press.max(1e-4));
        (1.0, u, 0.55 + 0.45 * u)
    } else if t < t_reach + t_press + t_hold {
        (1.0, 1.0, 1.0)
    } else {
        let u = smooth((t - t_reach - t_press - t_hold) / t_out.max(1e-4));
        (1.0 - u, 1.0 - 0.5 * u, 1.0 - u)
    };
    if let Some(pose) = mix_pose(reach_pose.as_ref().or(press_pose.as_ref()), press_pose.as_ref(), mix_u) {
        apply_grip(hand, &pose, blend);
        s.press.on = true;
    }
    cvr_rig::vrik::reload::set_thumb_shift(hand as i32, shift_kind, shift_w as f32);
}
/// The holding-hand thumb-press animation ticked each reload frame.
/// For `SlideRelease`, holds the slide physically locked until the thumb reaches and presses down on the
/// slide-stop lever (`t >= t_reach + 0.45 * t_press`, ~80 ms), then unlocks and slams the slide home smoothly.
fn press_tick(s: &mut State, c: &Ctx) {
    press_tick_inner(s, c.dt, Some(c.sc));
    if s.frame.slide.release_pending && s.press.kind == PressKind::SlideRelease {
        let t_reach = c.sc.f("pressIn", 0.055);
        let t_trigger = t_reach + 0.45 * 0.055;
        if s.press.t >= t_trigger {
            s.frame.slide.release_pending = false;
            execute_slide_release(s, c);
        }
    }
}
/// Dual-wield tick for holding-hand mag-release thumb-press animation.
pub(super) fn press_tick_dual(s: &mut State, dt: f64) {
    press_tick_inner(s, dt, None);
}
/// The weapon's own reload stage held while our slide holds an empty gun; the manual cycle; the idle slide home.
fn slide_hold(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    let has_slide = c.cfg.g("slide").present();
    let now = super::belt::now();
    if has_slide && sc.g("lockLocal").present() && sc.g("restLocal").present() {
        let sl = &s.frame.slide;
        if c.empty && (sl.user_closed || sl.grabbed || sl.releasing) {
            hold_reload_stage(&c.weapon);
            s.frame.slide.tagged = true;
        } else if sl.tagged {
            push_anim_event(&c.weapon, "InterruptReload");
            s.frame.slide.tagged = false;
        }
    }
    let hold = sc.f("cycleHold", 2.8);
    let sl = &s.frame.slide;
    if has_slide && sc.b("manual") && !(sl.grabbed || sl.releasing) && (sl.fired || now - sl.fired_at.unwrap_or(-99.0) < hold) {
        drive_slide(s, c, 0.0);
        s.frame.slide.cycle_held = true;
    } else if s.frame.slide.cycle_held {
        s.frame.slide.cycle_held = false;
    }
    let hide_bones = sc.g("cycleHide").arr();
    if !hide_bones.is_empty() {
        let sl = &s.frame.slide;
        let hide = sl.fired || now - sl.fired_at.unwrap_or(-99.0) < hold;
        if hide != (sl.cycle_hid == Some(true)) {
            s.frame.slide.cycle_hid = Some(hide);
            let which = sc.f("which", 0.0) as i32;
            for bn in hide_bones {
                rig_write_scale(which, bn.as_f64().unwrap_or(0.0) as i32, if hide { 0.001 } else { 0.0 });
            }
        }
    }
    let sl = &s.frame.slide;
    if has_slide && sc.g("lockLocal").present() && sl.user_closed && !(sl.grabbed || sl.releasing || sl.locked) {
        // Hold the slide physically closed at restLocal so REDengine's empty-weapon lock-back pose
        // never overrides a closed slide when empty without a last-round shot.
        drive_slide(s, c, 0.0);
    } else if has_slide && !(sl.grabbed || sl.releasing || sl.locked || sl.cycle_held) {
        if s.frame.slide.drain > 0.0 {
            s.frame.slide.drain -= c.dt;
            drive_slide(s, c, 0.0);
        } else if !release_slide(s, c) {
            drive_slide(s, c, 0.0);
        }
    }
}
/// The slide's frame: its slot, the magazine-ward direction off the bore, the weapon's own basis when asked.
fn slide_basis(s: &mut State, c: &mut Ctx) {
    let sc = c.sc;
    c.sp = slot_model(&c.slot_comp, sc.s("slot"), c.b, c.c);
    if let Some(sp) = c.sp {
        let mslot = c.cfg.g("mag").s("slot").unwrap_or("vrp_mag_std");
        if let Some(mg) = slot_model(&c.slot_comp, Some(mslot), c.b, c.c) {
            let a = c.a;
            let dm = [mg[0] - sp[0], mg[1] - sp[1], mg[2] - sp[2]];
            let dd = dm[0] * a[0] + dm[1] * a[1] + dm[2] * a[2];
            let p = [dm[0] - dd * a[0], dm[1] - dd * a[1], dm[2] - dd * a[2]];
            let pl = len3(p);
            if pl > 1e-4 {
                let db = p.map(|v| v / pl);
                let sb = [a[1] * db[2] - a[2] * db[1], a[2] * db[0] - a[0] * db[2], a[0] * db[1] - a[1] * db[0]];
                (c.db, c.sb) = (Some(db), Some(sb));
                let u = db.map(|v| -v);
                let cz = u[0] * a[1] - u[1] * a[0];
                s.frame.slide.g_loc = Some([-cz, -u[2], -a[2]]);
            }
        }
    }
    (c.gd, c.gs) = (c.db.unwrap_or([0.0; 3]), c.sb.unwrap_or([0.0; 3]));
    if c.cfg.s("basis") == Some("weapon") {
        if let Ok(wq0) = m::<[f32; 4]>(&c.weapon, "GetWorldOrientation", &[]) {
            let w = qmul(c.c, f4(wq0));
            c.g_weapon = true;
            c.gf = qrot(w, [1.0, 0.0, 0.0]);
            c.gd = qrot(w, [0.0, 1.0, 0.0]);
            c.gs = qrot(w, [0.0, 0.0, 1.0]);
            if c.db.is_none() {
                (c.db, c.sb) = (Some(c.gd), Some(c.gs));
            }
        }
    }
}
/// The magazine's count: tracks real shots vs our own ammo updates, enforces the +1 chamber overflow
/// when the engine clamps SetAmmoCountEvent to magazine capacity, and arms `shot_empty` ONLY when
/// firing the last round with a magazine seated.
fn slide_ammo(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    let cur = mag_ammo(&c.weapon);
    s.frame.slide.ammo = cur;
    let now = super::belt::now();
    if let Some(a) = cur {
        let last = s.frame.slide.ammo_last;
        match last {
            None => {
                if a <= 0 {
                    s.frame.slide.chambered = false;
                    s.frame.slide.shot_empty = false;
                    if sc.g("lockLocal").present() {
                        s.frame.slide.user_closed = true;
                        s.frame.slide.locked = false;
                    }
                } else {
                    s.frame.slide.chambered = true;
                }
                s.frame.slide.ammo_last = Some(a);
            }
            Some(prev) => {
                // If the engine natively accepted cap + 1, clear our overflow shadow.
                if s.frame.slide.chamber_plus_one && now - s.frame.slide.plus_one_at > 0.08 && a > s.frame.slide.plus_one_cap {
                    s.frame.slide.chamber_plus_one = false;
                }
                let real_shot = a < prev && now - s.frame.slide.own_spend_at.unwrap_or(-9.0) > 0.35;
                if real_shot {
                    let mag_present = s.frame.mag.state == "in" || s.frame.mag.seated_in_gun;
                    if s.frame.slide.chamber_plus_one && mag_present && a > 0 && a == s.frame.slide.plus_one_cap - 1 {
                        // First shot fired out of a clamped cap+1 load: spend the +1 shadow and top back to cap.
                        let cap = s.frame.slide.plus_one_cap;
                        s.frame.slide.chamber_plus_one = false;
                        set_mag_ammo(s, &c.weapon, cap);
                        s.frame.slide.own_spend_at = Some(now);
                        s.frame.slide.ammo_last = Some(cap);
                        s.frame.slide.chambered = true;
                    } else if sc.b("manual") {
                        if mag_present {
                            (s.frame.slide.fired, s.frame.slide.chambered, s.frame.slide.fired_at) = (true, false, Some(now));
                        }
                        s.frame.slide.ammo_last = Some(a);
                    } else {
                        if a == 0 {
                            s.frame.slide.chambered = false;
                            s.frame.slide.chamber_plus_one = false;
                            if mag_present {
                                // Fired the last round with a magazine seated: slide locks back!
                                s.frame.slide.shot_empty = true;
                                s.frame.slide.user_closed = false;
                            } else {
                                // Fired the +1 chambered round with no magazine in the gun: slide stays forward!
                                s.frame.slide.shot_empty = false;
                                s.frame.slide.user_closed = true;
                                s.frame.slide.locked = false;
                            }
                        } else {
                            s.frame.slide.chambered = true;
                        }
                        s.frame.slide.ammo_last = Some(a);
                    }
                } else {
                    s.frame.slide.ammo_last = Some(a);
                }
            }
        }
    }
    let sl = &s.frame.slide;
    if let (Some(a), None, None) = (sl.ammo, sl.eject_t, sl.chase_v) {
        if a <= 0 {
            if sl.chambered || sl.seated_shown != Some(false) {
                s.frame.slide.chambered = false;
                show_seated(s, c, 0.001);
            }
        } else if !sl.chambered && !sl.grabbed && sl.rack <= 0.0 && !sl.fired && s.frame.mag.pending.is_none() {
            s.frame.slide.chambered = true;
            show_seated(s, c, 1.0);
        }
    }
}
/// The slide held: let go -- the spring home; else the rack by the hand's pull along the bore.
fn slide_grabbed(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    let hh = s.frame.slide.hand.unwrap_or(c.free);
    let travel = sc.f("travel", 1.0);
    let active_gw = s.frame.slide.grab_with.or_else(|| sc.s("grabWith"));
    if hh == c.holder || !squeeze(active_gw, hh) || s.frame.slide.trip {
        let sl = &mut s.frame.slide;
        (sl.grabbed, sl.releasing, sl.trip, sl.grab_with, sl.lt_near) = (false, true, false, None, false);
        if let (true, Some(rl), Some(lk)) = (sl.locked, sc.v3("restLocal"), sc.v3("lockLocal")) {
            sl.rack += len3([rl[0] - lk[0], rl[1] - lk[1], rl[2] - lk[2]]);
            sl.lock_base = None;
            sl.racked = true;
        }
        sl.catch_off = false;
        play_snd(&c.weapon, snd_of(c, "slideRelease"));
        s.frame.slide.snd_rider = false;
        fade_out(s);
        stop_model(hh, false, [0.0; 3]);
        stop_rot(hh, 0, [0.0, 0.0, 0.0, 1.0]);
        cvr_rig::vrik::arm::set_rel_stop(hh, None);
        s.frame.slide.hand = None;
        s.frame.slide.pin = None;
        s.frame.slide.held = None;
        return;
    }
    s.frame.slide.lt_near = active_gw == Some("trigger") && hh == aim_hand();
    let Some(hg) = hand_model(hh) else { return };
    let a = c.a;
    let hr = s.frame.slide.hr;
    let held = s.frame.slide.held.zip(holder_pose(c.holder));
    let pull = match held {
        Some((r, h)) => {
            let d = into_held(h, hg);
            (d[0] - r.hand[0]) * r.axis[0] + (d[1] - r.hand[1]) * r.axis[1] + (d[2] - r.hand[2]) * r.axis[2]
        }
        None => (hg[0] - hr[0]) * a[0] + (hg[1] - hr[1]) * a[1] + (hg[2] - hr[2]) * a[2],
    };
    let mut rack = -pull * sc.f("pullDirection", 1.0);
    let (mut cap, mut lo, mut stop) = (travel, 0.0, 0.0);
    if let (true, Some(rl), Some(lk)) = (s.frame.slide.locked, sc.v3("restLocal"), sc.v3("lockLocal")) {
        stop = len3([rl[0] - lk[0], rl[1] - lk[1], rl[2] - lk[2]]);
        cap = sc.f("lockPull", 0.002);
        if s.frame.slide.catch_off {
            lo = -stop;
        }
    }
    rack = rack.clamp(lo, cap.max(lo));
    s.frame.slide.rack = rack;
    drive_slide(s, c, rack);
    if s.frame.slide.locked && rack >= cap {
        s.frame.slide.catch_off = true;
    }
    if s.frame.slide.catch_off || rack >= sc.f("chamberAt", 0.6) * travel {
        s.frame.slide.racked = true;
    }
    if s.frame.slide.catch_off && stop > 0.0 && rack <= -stop + 0.002 {
        let sl = &mut s.frame.slide;
        (sl.locked, sl.lock_base, sl.catch_off, sl.shot_empty) = (false, None, false, false);
        (sl.rack, sl.user_closed) = (0.0, true);
        drive_slide(s, c, 0.0);
        play_snd(&c.weapon, snd_of(c, "slideRelease"));
        if let Some(p) = s.frame.mag.pending.filter(|p| *p > 0) {
            set_mag_ammo(s, &c.weapon, p);
            s.frame.mag.pending = None;
            let now = super::belt::now();
            s.frame.slide.own_spend_at = Some(now);
            s.frame.slide.ammo_last = Some(p);
            s.frame.slide.chambered = true;
            s.frame.slide.user_closed = false;
        }
    }
    if !s.frame.slide.moved && rack > sc.f("pullSndAt", 0.05) * travel {
        s.frame.slide.moved = true;
        play_snd(&c.weapon, snd_of(c, "slidePull"));
    }
    if !s.frame.slide.snd_rider && rack > sc.f("riderSndAt", 0.72) * travel {
        s.frame.slide.snd_rider = true;
        play_snd(&c.weapon, snd_of(c, "slideRider"));
    }
    let eject_at = sc.f("ejectAt", 0.85) * travel;
    if rack < eject_at {
        s.frame.slide.eject_seen = None;
    }
    let fx = sc.s("ejectFx");
    let has_round = sc.g("chamberRound").present();
    // the live round thrown out only while there is one, and only once the game's consume event is queued (main's
    // d495625fb); a gun with `ejectLiveRound` throws the port's own intact cartridge as a loose body
    let live = sc.g("ejectLiveRound");
    // THE ROUND GOES ONLY WITH THE SLIDE DRAWN BACK: the slide bone's write at the throw-out must have been taken by a pose
    // pass of the weapon's own rig (pose_rig.rs write_status: its applied count grown since the hand got there) -- a
    // rack measured from the hand alone spent a round with the slide standing still on the screen
    let drawn_back = rack >= eject_at && slide_drawn(s, sc);
    if live != &J::Bool(false) && s.frame.slide.chambered && s.frame.slide.ammo.unwrap_or(0) > 0 && drawn_back && consume_ammo(&c.weapon, 1) {
        let prev_am = s.frame.slide.ammo.unwrap_or(0);
        s.frame.slide.chambered = false;
        s.frame.slide.eject_t = has_round.then_some(0.0);
        s.frame.slide.spent = Some(true);
        s.frame.slide.own_spend_at = Some(super::belt::now());
        if s.frame.slide.chamber_plus_one {
            s.frame.slide.chamber_plus_one = false;
            let cap = s.frame.slide.plus_one_cap;
            if cap > 0 {
                set_mag_ammo(s, &c.weapon, cap);
                s.frame.slide.ammo_last = Some(cap);
            }
        } else if prev_am <= 1 {
            // Racking out the last round by hand must NEVER lock the slide back.
            s.frame.slide.shot_empty = false;
            s.frame.slide.locked = false;
            if sc.g("lockLocal").present() {
                s.frame.slide.user_closed = true;
            }
        }
        play_snd(&c.weapon, snd_of(c, "eject"));
        let mut visible = has_round;
        if live == &J::Bool(true) {
            visible = super::reload_shotgun::eject_pistol_round(s, &c.weapon, &c.slot_comp, sc.s("slot"));
        }
        if !visible {
            play_fx(&c.weapon, fx);
        }
        if visible || fx.is_some() {
            let mut cs = s.frame.slide.case_snd.take();
            case_land(s, &c.weapon, &mut cs);
            s.frame.slide.case_snd = cs;
        }
    } else if s.frame.slide.fired && drawn_back {
        s.frame.slide.fired = false;
        play_snd(&c.weapon, snd_of(c, "eject"));
        play_fx(&c.weapon, fx);
        if fx.is_some() || has_round {
            let mut cs = s.frame.slide.case_snd.take();
            case_land(s, &c.weapon, &mut cs);
            s.frame.slide.case_snd = cs;
        }
    }
    if sc.b("gripSnap") {
        let Some(grip) = s.frame.slide.grip.clone() else { return };
        // Defense-in-depth for pinch re-grab: if `sl.held` was captured while the gun root was still settling
        // (e.g. re-grabbing right grip while keeping left trigger held) and now sits > 30 mm away from the
        // live `grip_target` at `rack == 0`, refresh `sl.held` against the settled weapon pose immediately!
        let live_t = grip_target(c, &grip, false);
        let held = if let Some((r, h)) = held {
            if s.frame.slide.rack.abs() < 0.002 {
                let held_t = out_of_held(h, r.grip);
                let drift = len3([held_t[0] - live_t[0], held_t[1] - live_t[1], held_t[2] - live_t[2]]);
                if drift > 0.030 {
                    let bq = basis_quat(c.gf, c.gd, c.gs);
                    let turn = grip.v4("rot").map(|gq| qmul(q_inv(h.1), qmul(bq, gq)));
                    let axis = qrot(q_inv(h.1), c.a);
                    let refreshed = HeldRef { hand: r.hand, axis, grip: into_held(h, live_t), turn };
                    s.frame.slide.held = Some(refreshed);
                    Some((refreshed, h))
                } else {
                    Some((r, h))
                }
            } else {
                Some((r, h))
            }
        } else {
            None
        };
        // the grip runs with the slide along the bore from where it was taken
        let t = match held {
            Some((r, h)) => {
                let k = s.frame.slide.rack * sc.f("pullDirection", 1.0);
                out_of_held(h, [r.grip[0] - r.axis[0] * k, r.grip[1] - r.axis[1] * k, r.grip[2] - r.axis[2] * k])
            }
            None => live_t,
        };
        s.owned_hand = Some(hh);
        let pw = pull_in(s, "slide", c.dt);
        let mut p = t;
        if let (Some(hr), true) = (hand_model(hh), pw < 0.999) {
            p = [hr[0] + (t[0] - hr[0]) * pw, hr[1] + (t[1] - hr[1]) * pw, hr[2] + (t[2] - hr[2]) * pw];
        }
        stop_model(hh, true, p);
        // ONCE ON THE SLIDE, the stop held in the holding hand's own frame: the pose solve puts it on that hand's target
        // of the same frame (arm.rs RelStop); `p` from this tick is the holding hand's last solved frame
        let rel = match (held, pw >= 0.85) {
            (Some((r, _)), true) => {
                let k = s.frame.slide.rack * sc.f("pullDirection", 1.0);
                let at = [r.grip[0] - r.axis[0] * k, r.grip[1] - r.axis[1] * k, r.grip[2] - r.axis[2] * k].map(|v| v as f32);
                let turn = grip.v4("rot").and(r.turn).map(|q| q.map(|v| v as f32));
                Some((c.holder, at, turn))
            }
            _ => None,
        };
        cvr_rig::vrik::arm::set_rel_stop(hh, rel);
        s.frame.slide.pin = Some((p, None));
        if cvr_host::log::verbose() {
            // EVERY FRAME (a diagnostic): the free hand's drawn wrist and the holding hand's in the gun's own frame (its
            // entity's): on the slide held still they stay put, whatever the head does
            let in_gun = |side: usize| -> Option<V3> {
                let (gp, gq) = super::gun_flight::world_pose(&c.weapon)?;
                let w = cvr_rig::vrik::hand_shape::drawn(side)?.bones.wrist.0;
                Some(qrot(q_inv(gq), [w[0] - gp[0], w[1] - gp[1], w[2] - gp[2]]))
            };
            let world = |side: usize| cvr_rig::vrik::hand_shape::drawn(side).map(|d| d.bones.wrist.0);
            if let (Some(f), Some(h), Some((gp, _)), Some(fw)) = (in_gun(hh), in_gun(c.holder), super::gun_flight::world_pose(&c.weapon), world(hh)) {
                cvr_host::vlog!(
                    "[Reload] slide hold t {:.3}: the free wrist in the gun ({:.1} {:.1} {:.1}) mm, the holder's ({:.1} {:.1} {:.1}) mm, rack {:.1} mm; world gun ({:.4} {:.4} {:.4}) free wrist ({:.4} {:.4} {:.4})\n",
                    super::belt::now(),
                    1000.0 * f[0],
                    1000.0 * f[1],
                    1000.0 * f[2],
                    1000.0 * h[0],
                    1000.0 * h[1],
                    1000.0 * h[2],
                    1000.0 * s.frame.slide.rack,
                    gp[0],
                    gp[1],
                    gp[2],
                    fw[0],
                    fw[1],
                    fw[2]
                );
            }
        }
        if let Some(gq) = grip.v4("rot") {
            let bq = basis_quat(c.gf, c.gd, c.gs);
            let mut r = match held.and_then(|(r, h)| r.turn.map(|t| (t, h))) {
                Some((t, h)) => qmul(h.1, t),
                None => qmul(bq, gq),
            };
            if let (Some(hq), true) = (native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(hh as i32)]).map(f4), pw < 0.999) {
                let d2 = hq[0] * r[0] + hq[1] * r[1] + hq[2] * r[2] + hq[3] * r[3];
                let sg = if d2 < 0.0 { -1.0 } else { 1.0 };
                let q = [0, 1, 2, 3].map(|i| hq[i] + (r[i] * sg - hq[i]) * pw);
                let l2 = q.iter().map(|v| v * v).sum::<f64>().sqrt();
                if l2 > 1e-6 {
                    r = q.map(|v| v / l2);
                }
            }
            stop_rot(hh, 1, r);
            s.frame.slide.pin = Some((p, Some(r)));
        }
    }
}
/// Whether the slide bone's write has been drawn since the slide reached the throw-out (the first call there notes the
/// write's applied count, and a later one sees it grown); reset when the slide goes forward of it.
fn slide_drawn(s: &mut State, sc: &J) -> bool {
    let (which, bone) = (sc.f("which", 0.0) as i32, sc.f("bone", 0.0) as i32);
    let Some((n, _)) = cvr_rig::vrik::pose_rig::write_status(which, bone) else { return false };
    match s.frame.slide.eject_seen {
        None => {
            s.frame.slide.eject_seen = Some(n);
            false
        }
        Some(n0) => n != n0,
    }
}
/// The slide free: the nearest recorded grip (turned round the part, canted with the gun) previewed and taken.
/// Supports per-style input & radius: on pistols, `behind` (pinch) activates on the free hand's trigger at 2x
/// `previewRadius` while `overhand` stays on the grip button at 1x `previewRadius`.
fn slide_free(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    let free = c.free;
    let hx = c.h;
    let sp = c.sp.unwrap_or([0.0; 3]);
    let travel = sc.f("travel", 1.0);
    if !grip_of(free) {
        s.frame.mag.grip_lock = false;
    }
    let base_r = sc.f("previewRadius", 0.05);
    // Track trigger-activated candidates (pistol `behind` pinch at 2x radius, rifle/SMG bolts) and grip-activated
    // candidates (`overhand` at 1x radius) independently so both work seamlessly without interfering.
    let (mut best_trig, mut best_trig_style, mut best_trig_d, mut best_trig_s, mut trig_r) = (None::<J>, "-".to_string(), 1e9f64, 1e9f64, base_r);
    let (mut any_trig, mut any_trig_style, mut any_trig_d, mut any_trig_s, mut any_trig_r) = (None::<J>, "-".to_string(), 1e9f64, 1e9f64, base_r);
    let (mut best_grip, mut best_grip_style, mut best_grip_d, mut best_grip_s, mut grip_r) = (None::<J>, "-".to_string(), 1e9f64, 1e9f64, base_r);
    let (mut any_grip, mut any_grip_style, mut any_grip_d, mut any_grip_s, mut any_grip_r) = (None::<J>, "-".to_string(), 1e9f64, 1e9f64, base_r);
    let mut near: Option<super::reload_reach::Near> = None;
    let mut dbg_per = String::new();
    let grips = sc.g("grips");
    if grips.is_object() && s.frame.mag.state != "hand" {
        let hq = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(free as i32)]).map(f4);
        let bq = basis_quat(c.gf, c.gd, c.gs);
        let mut cant: Option<Q> = None;
        let mut cant_angle = 0.0;
        {
            let u = if c.g_weapon { c.gs } else { c.gd.map(|v| -v) };
            let a = c.a;
            let au = u[0] * a[0] + u[1] * a[1] + u[2] * a[2];
            let p = [u[0] - a[0] * au, u[1] - a[1] * au, u[2] - a[2] * au];
            let w = [-a[0] * a[2], -a[1] * a[2], 1.0 - a[2] * a[2]];
            if len3(p) > 1e-3 && len3(w) > 0.3 {
                let cr = [p[1] * w[2] - p[2] * w[1], p[2] * w[0] - p[0] * w[2], p[0] * w[1] - p[1] * w[0]];
                let phi = (cr[0] * a[0] + cr[1] * a[1] + cr[2] * a[2]).atan2(p[0] * w[0] + p[1] * w[1] + p[2] * w[2]);
                if phi.abs() > 2f64.to_radians() {
                    cant_angle = phi;
                    let sn = (phi * 0.5).sin();
                    cant = Some([a[0] * sn, a[1] * sn, a[2] * sn, (phi * 0.5).cos()]);
                }
            }
        }
        if let Some(obj) = grips.as_object() {
            let is_open = s.frame.slide.locked || slide_locked_now(c);
            for (style, recorded) in obj {
                let is_trig = style_grab_with(sc, style) == Some("trigger");
                let r_lim = style_radius(sc, style);
                let rec_use = resolve_slide_grip(recorded, is_open);
                let list = hand_grips(&rec_use, free, c.g_weapon, sc.s("handleSide"));
                let (mut gd, mut ga, mut g_tilt) = (None::<f64>, None::<f64>, false);
                for g in &list {
                    let t = grip_target(c, g, true);
                    let r = g.v4("rot").map(|q| qmul(bq, q));
                    // the nearest point between the rolled and the upright candidates too: the two ends alone reject a
                    // wrist midway through a 90-degree cant while it is still on the slide (main's grip_arc.lua)
                    for vi in 1..=(if cant.is_some() { 3 } else { 1 }) {
                        let (mut v, mut vq) = (t, r);
                        if vi > 1 {
                            let mut cq = cant.unwrap_or([0.0, 0.0, 0.0, 1.0]);
                            if vi == 3 {
                                let a = c.a;
                                let phi = super::reload_flick::closest(a, cant_angle, [t[0] - sp[0], t[1] - sp[1], t[2] - sp[2]], [hx[0] - sp[0], hx[1] - sp[1], hx[2] - sp[2]]);
                                let sn = (phi * 0.5).sin();
                                cq = [a[0] * sn, a[1] * sn, a[2] * sn, (phi * 0.5).cos()];
                            }
                            let o = qrot(cq, [t[0] - sp[0], t[1] - sp[1], t[2] - sp[2]]);
                            v = [sp[0] + o[0], sp[1] + o[1], sp[2] + o[2]];
                            vq = r.map(|q| qmul(cq, q));
                        }
                        let d = len3([hx[0] - v[0], hx[1] - v[1], hx[2] - v[2]]);
                        if super::reload_reach::on() && near.is_none_or(|n| d < n.d) {
                            near = Some(super::reload_reach::Near { d, at: v, rot: vq });
                        }
                        if gd.is_none_or(|x| d < x) {
                            (gd, g_tilt) = (Some(d), vi > 1);
                        }
                        let mut ang_ok = true;
                        let mut ang_deg = 0.0f64;
                        if let (Some(hq), Some(vq)) = (hq, vq) {
                            let dq = (hq[0] * vq[0] + hq[1] * vq[1] + hq[2] * vq[2] + hq[3] * vq[3]).abs().min(1.0);
                            let an = 2.0 * dq.acos().to_degrees();
                            ang_deg = an;
                            if ga.is_none_or(|x| an < x) {
                                ga = Some(an);
                            }
                            ang_ok = an <= sc.f("styleAngleMax", 60.0);
                        }
                        // Combined position + wrist-angle score so anatomically aligned grips win over twisted ones.
                        let cand_score = d + 0.08 * ang_deg.to_radians();
                        if is_trig {
                            if cand_score < any_trig_s {
                                (any_trig, any_trig_style, any_trig_d, any_trig_s, any_trig_r) = (Some(g.clone()), style.clone(), d, cand_score, r_lim);
                            }
                            if ang_ok && cand_score < best_trig_s {
                                (best_trig, best_trig_style, best_trig_d, best_trig_s, trig_r) = (Some(g.clone()), style.clone(), d, cand_score, r_lim);
                            }
                        } else {
                            if cand_score < any_grip_s {
                                (any_grip, any_grip_style, any_grip_d, any_grip_s, any_grip_r) = (Some(g.clone()), style.clone(), d, cand_score, r_lim);
                            }
                            if ang_ok && cand_score < best_grip_s {
                                (best_grip, best_grip_style, best_grip_d, best_grip_s, grip_r) = (Some(g.clone()), style.clone(), d, cand_score, r_lim);
                            }
                        }
                    }
                }
                if let Some(gd) = gd {
                    dbg_per.push_str(&format!(" {style}{}:d={gd:.3}", if g_tilt { "~" } else { "" }));
                    if let Some(ga) = ga {
                        dbg_per.push_str(&format!("/a={ga:.0}"));
                    }
                }
            }
        }
    }
    // Style angle fallback per input channel so wrist twist inside the grab zone never refuses the slide,
    // EXCEPT for pistol `overhand` GRIP slides: a 2H pistol support wrist rotated >90 deg away from overhand
    // must never hijack GRIP into a slide rack (fixes Liberty 2H grip vs slide overlap).
    if best_trig.is_none() && any_trig_d <= any_trig_r {
        (best_trig, best_trig_style, best_trig_d, trig_r) = (any_trig, any_trig_style, any_trig_d, any_trig_r);
    }
    if best_grip.is_none() && any_grip_d <= any_grip_r && any_grip_style != "overhand" {
        (best_grip, best_grip_style, best_grip_d, grip_r) = (any_grip, any_grip_style, any_grip_d, any_grip_r);
    }
    let md_grip = s.frame.mag.snap_d.unwrap_or(-1.0);
    let md_trig = if s.frame.mag.snap_dpre.unwrap_or(-1.0) >= 0.0 {
        s.frame.mag.snap_dpre.unwrap_or(-1.0)
    } else {
        md_grip
    };
    let mag_nearer_trig = md_trig >= 0.0 && md_trig < best_trig_d;
    let mag_nearer_grip = md_grip >= 0.0 && md_grip < best_grip_d;
    // the two-hand hold owns the support hand: no slide preview or grab under it (main's 87693549b),
    // and when the support hand is inside the 2H grip sphere, yield GRIP / hover-pinch preview to 2H grip
    // so reaching for a pistol 2H grip never flips onto the slide.
    let two_hand_owns_support = native::<bool>("GetVRTwoHandActive", &[]) == Some(true);
    let th_near = cvr_rig::vrik::two_hand::support_near_grip();
    let th_in_zone = th_near.is_some_and(|(d, r, _)| d <= r);
    let th_yields_grip = th_near.is_some_and(|(d, r, cls)| {
        d <= r && ((d as f64) <= best_grip_d || (cls == 1 && best_grip_style == "overhand"))
    });
    if two_hand_owns_support && s.frame.mag.slide_has_pose {
        fade_out(s);
        s.frame.mag.slide_has_pose = false;
    }
    let trig_ok = best_trig.is_some() && best_trig_d <= trig_r && !mag_nearer_trig && !two_hand_owns_support;
    let grip_ok = best_grip.is_some() && best_grip_d <= grip_r && !mag_nearer_grip && !two_hand_owns_support && !th_yields_grip;
    let touch = f64::from(super::belt::shared(if free == 0 { 154 } else { 160 }));
    let trig_pressed = trig_of(free);
    let grip_pressed = grip_of(free) && !s.frame.mag.grip_lock;
    let trig_touching = touch > sc.f("touchAt", 0.08);
    let pinch_preview = trig_ok && (trig_touching || (!grip_ok && !th_in_zone && is_pistol_pinch(sc, &best_trig_style)));
    // Choose the active display/grab candidate: trigger wins when touching/pulling trigger or outside grip radius.
    let (active, active_style, active_d, active_gw, active_preview): (Option<J>, String, f64, Option<&'static str>, bool) =
        if trig_ok && (trig_pressed || trig_touching || !grip_ok) {
            (best_trig.clone(), best_trig_style.clone(), best_trig_d, Some("trigger"), pinch_preview)
        } else if grip_ok {
            (best_grip.clone(), best_grip_style.clone(), best_grip_d, None, true)
        } else if best_trig_d < best_grip_d {
            (best_trig.clone(), best_trig_style.clone(), best_trig_d, Some("trigger"), false)
        } else {
            (best_grip.clone(), best_grip_style.clone(), best_grip_d, None, false)
        };
    let have_best = active_d < 1e9;
    s.frame.slide.dist = if have_best { active_d } else { -1.0 };
    s.frame.slide.why = format!(
        "grips={} magSt={} wb={} best={:.3}{}",
        if grips.is_object() { "Y" } else { "n" },
        s.frame.mag.state,
        if c.g_weapon { "Y" } else { "n" },
        if have_best { active_d } else { -1.0 },
        if dbg_per.is_empty() { " none".to_string() } else { dbg_per }
    );
    if active.is_some() {
        s.frame.slide.style = active_style.clone();
    }
    s.frame.slide.near_hand = (grip_ok || (trig_ok && (trig_touching || trig_pressed))).then_some(free);
    s.frame.slide.bolt_near_hand = (grip_ok || trig_ok).then_some(free);
    s.frame.slide.lt_near = free == aim_hand() && trig_ok;
    // Preview & grab: trigger-pinch grabs on trigger press, grip-overhand grabs on grip press.
    let grab_choice: Option<(J, String, Option<&'static str>)> = if trig_ok && trig_pressed {
        best_trig.map(|g| (g, best_trig_style, Some("trigger")))
    } else if grip_ok && grip_pressed {
        best_grip.map(|g| (g, best_grip_style, None))
    } else {
        None
    };
    if let Some((g, st, gw)) = grab_choice {
        s.frame.slide.style = st;
        fade_in(s, free, g.s("pose"));
        s.frame.mag.slide_has_pose = true;
        // a shot may have been seen earlier in this same tick: the stroke chosen now is kept
        let base: &'static J = if c.cfg.g("slide").present() { c.cfg.g("slide") } else { &EMPTY };
        let stroke = slide_stroke(base, &mut s.frame.slide, &s.frame.mag);
        let sl = &mut s.frame.slide;
        (sl.grabbed, sl.releasing, sl.release_pending) = (true, false, false);
        sl.active_stroke = Some(stroke);
        sl.grab_with = gw;
        sl.pin = None;
        sl.hand = Some(free);
        sl.grip = Some(g.clone());
        sl.hr = hx;
        sl.held = holder_pose(c.holder).map(|h| {
            let at = grip_target(c, &g, false);
            let turn = g.v4("rot").map(|gq| qmul(q_inv(h.1), qmul(basis_quat(c.gf, c.gd, c.gs), gq)));
            let axis = qrot(q_inv(h.1), c.a);
            HeldRef { hand: into_held(h, hx), axis, grip: into_held(h, at), turn }
        });
        if gw != Some("trigger") {
            s.frame.mag.grip_lock = true;
        }
        let sl = &mut s.frame.slide;
        sl.drain = 0.0;
        sl.lock_base = if sl.locked { sc.v3("lockLocal") } else { None };
        if w0_is_empty(&c.weapon) && !sl.tagged {
            push_anim_event(&c.weapon, "Reload");
            s.frame.slide.tagged = true;
        }
        drive_slide(s, c, 0.0);
    } else if active_preview {
        if let Some(g) = &active {
            let _ = active_gw;
            fade_in(s, free, g.s("pose"));
            s.frame.mag.slide_has_pose = true;
            s.frame.slide.preview_hand = Some(free);
            let gt = grip_target(c, g, true);
            reach_mark(free, gt, Some(hx));
        }
    } else if s.frame.mag.slide_has_pose {
        fade_out(s);
        s.frame.mag.slide_has_pose = false;
    }
    if s.frame.slide.releasing {
        s.frame.slide.rack -= sc.f("releaseSpeed", 1.5) * c.dt;
        if s.frame.slide.rack <= 0.0 {
            (s.frame.slide.rack, s.frame.slide.releasing) = (0.0, false);
            let dr = sc.g("riders").arr().iter().map(|rd| rd.fo("delayHome").or(rd.fo("delay")).unwrap_or(0.0)).fold(0.0, f64::max);
            s.frame.slide.drain = if dr > 0.0 { dr + 0.05 } else { 0.0 };
            if sc.g("lockLocal").present() {
                s.frame.slide.user_closed = true;
            }
            if s.frame.slide.locked {
                (s.frame.slide.locked, s.frame.slide.lock_base, s.frame.slide.shot_empty) = (false, None, false);
                play_snd(&c.weapon, snd_of(c, "slideRelease"));
            }
            if let (Some(p), true) = (s.frame.mag.pending.filter(|p| *p > 0), s.frame.slide.racked) {
                set_mag_ammo(s, &c.weapon, p);
                s.frame.mag.pending = None;
                let now = super::belt::now();
                s.frame.slide.own_spend_at = Some(now);
                s.frame.slide.ammo_last = Some(p);
                s.frame.slide.chambered = true;
                s.frame.slide.user_closed = false;
            } else if mag_ammo(&c.weapon).unwrap_or(0) <= 0 && sc.g("lockLocal").present() {
                s.frame.slide.shot_empty = false;
                s.frame.slide.user_closed = true;
            }
            s.frame.slide.racked = false;
            drive_slide(s, c, 0.0);
            if c.cfg.g("rotator").present() && s.frame.slide.moved {
                s.frame.rot_t = 0.0;
            }
            s.frame.slide.moved = false;
        } else {
            let r = s.frame.slide.rack;
            drive_slide(s, c, r);
        }
    } else if s.frame.rot_t >= 0.0 {
        drive_slide(s, c, 0.0);
    }
    if super::reload_reach::on() {
        reach_publish(s, c, near, "");
    }
    let sl = &s.frame.slide;
    if !sl.chambered && sl.eject_t.is_none() && !sl.grabbed && !sl.fired && sl.rack < 0.5 * travel && sl.ammo.unwrap_or(0) > 0 {
        s.frame.slide.chambered = true;
        show_seated(s, c, 1.0);
        s.frame.slide.chase_v = sc.g("chamberRound").present().then(|| travel * sc.f("sign", 1.0));
    }
}
/// The chamber round: the ejected one flung and tumbling, the next one chasing home behind the slide.
fn chamber_round(s: &mut State, c: &Ctx) {
    let sc = c.sc;
    let cr = sc.g("chamberRound");
    if !cr.present() {
        return;
    }
    let which = sc.f("which", 0.0) as i32;
    let bones: Vec<i32> = cr.g("bones").arr().iter().map(|b| b.as_f64().unwrap_or(0.0) as i32).collect();
    if let Some(t) = s.frame.slide.eject_t {
        let t2 = t + c.dt;
        s.frame.slide.eject_t = Some(t2);
        if t2 >= cr.f("flingTime", 0.2) {
            s.frame.slide.eject_t = None;
            show_seated(s, c, 0.001);
            release_round_pose(s, which, &bones);
        } else {
            let v0 = cr.g("v0");
            let (side, up, back) = (v0.f("side", 1.1), v0.f("up", 1.9), v0.f("back", 0.5));
            let g = s.frame.slide.g_loc.unwrap_or([0.0, -1.0, 0.0]);
            let gk = 0.5 * cr.f("gravity", 9.81) * t2 * t2;
            let p = [side * t2 + g[0] * gk, up * t2 + g[1] * gk, -back * t2 + g[2] * gk];
            let ang = cr.f("spin", 900.0) * t2;
            for b in &bones {
                rig_write(which, *b, p);
                rig_write_rot(which, *b, ang, [1.0, 0.0, 0.0]);
            }
        }
    }
    if let Some(cv) = s.frame.slide.chase_v {
        let d3 = s.frame.slide.rack * sc.f("sign", 1.0);
        let cv = cv + (d3 - cv) * (1.0 - (-c.dt / cr.f("chaseLag", 0.08)).exp());
        s.frame.slide.chase_v = Some(cv);
        let rv = cr.v3("rideVec").unwrap_or(c.la);
        for b in &bones {
            rig_write(which, *b, rv.map(|v| v * cv));
        }
        if cv.abs() < 0.1 * sc.f("travel", 1.0) {
            s.frame.slide.chase_v = None;
            release_round_pose(s, which, &bones);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_stop_thumb_anim_restricted_to_spring_slide_pistols() {
        let mut animated: Vec<String> = Vec::new();
        for cfg in super::super::reload_data::configs() {
            let Some(name) = cfg.s("id") else { continue };
            let sc = cfg.g("slide");
            if sc.g("lockLocal").present() && sc.g("restLocal").present() && has_pistol_slide_stop_anim(cfg, &sc) {
                animated.push(name.to_string());
            }
        }
        animated.sort();
        let mut expected = vec![
            "arasaka_tamayura".to_string(),
            "constitutional_liberty".to_string(),
            "constitutional_unity".to_string(),
            "militech_lexington".to_string(),
            "militech_ticon".to_string(),
            "tsunami_nue".to_string(),
        ];
        expected.sort();
        assert_eq!(animated, expected, "only spring-slide pistols may trigger the SlideRelease thumb animation");
    }

    #[test]
    fn slide_lock_resync_never_relocks_after_one_hand_unlock() {
        let lock_dist = 0.038;
        // Genuine airborne lockback (bone at lockLocal, not racked/releasing/user_closed) -> resyncs true.
        assert!(should_resync_slide_lock(false, false, false, false, lock_dist, lock_dist));
        // After one_hand_unlock_slide sets locked=false and racked=true, the bone is still at lockLocal for 1 frame ->
        // MUST NOT re-lock or the slide stays frozen on lockLocal and spams slidePull on every movement!
        assert!(!should_resync_slide_lock(false, false, true, false, lock_dist, lock_dist));
        assert!(!should_resync_slide_lock(false, true, false, false, lock_dist, lock_dist));
        assert!(!should_resync_slide_lock(false, false, false, true, lock_dist, lock_dist));
        assert!(!should_resync_slide_lock(true, false, false, false, lock_dist, lock_dist));
    }
}
