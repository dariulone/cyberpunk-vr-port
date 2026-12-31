//! mods/cet/CyberpunkVRPort_Weapon's tracked combat (the mod's combatFrame after the weapon frame, with cyberware.lua,
//! ordinary_melee.lua, physical_throw.lua and melee_tuning.lua), every frame:
//! - the iconic cyberware chord (VRCyberwareChordTake -> PlayerPuppet.VRActivateIconicCyberware);
//! - the arm implant in hand (PlayerPuppet.VRCyberwareKind per weapon entity: 1 Gorilla Arms, 2 Mantis Blades, 3
//!   Monowire, 4 Projectile Launcher; a plain melee weapon is the ordinary kind 5) to the plugin (VRCyberwareSelect),
//!   and which hands hold something other than fists or an implant (VRHandEquipment);
//! - the physical throw (VRMeleeThrowFrame): a grip press arms it, the release throws along the stroke's measured
//!   velocity (the best 20..65 ms segment ending within 100 ms of the release), its pitch mostly the head's and its
//!   heading leaning to the gaze the head had when the hand was last still (PlayerPuppet.VRMeleeThrowRelease);
//! - the implant's two swing histories (VRCyberwareFrame: the drawn geometry per hand, the controllers' poses): a
//!   swing begins at the hand's tracked speed past the threshold once re-armed by stillness or a reversal
//!   (VRCyberwareBeginSwing / UpdateSwing), the whoosh on the controllers' motion over 90 ms, the contacts swept
//!   between the frames' geometry (VRCyberwareContacts; the Monowire also collides its wire, VRCyberwareCollideWire);
//! - an ordinary melee weapon's swing from the grip's physical movement (VRMeleeInputFrame), the blade swept between
//!   frames (VRMeleeSweepHit).
use crate::script_call::{call_native, method, Value};
use super::blade_protocol::{body_blow::Arm, effects::Swing};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

// melee_tuning.lua
const SWING_SPEED: f64 = 3.0;
const WHOOSH_SPEED: f64 = 3.5;
const GORILLA_SWING_SPEED: f64 = 2.0;
const GORILLA_WHOOSH_SPEED: f64 = 2.0;
const REARM_SPEED: f64 = 1.0;
const FAST_SPEED: f64 = 4.2;
const MIN_GAP: f64 = 0.25;
const WINDOW: f64 = 0.09;
const MIN_SPAN: f64 = 0.04;
const TELEPORT: f64 = 0.30;
const EQUIP_MUTE: f64 = 0.8;
const FIREARM_BASH_COOLDOWN: f64 = 0.70;

type V3 = [f64; 3];
type V4 = [f32; 4];
/// The points as f64 vectors (the swings' geometry in mechanics/melee.rs).
fn d3(p: &[V4]) -> Vec<V3> {
    p.iter().map(|x| v3(*x)).collect()
}
fn v3(v: V4) -> V3 {
    [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn len(v: V3) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn scaled(a: V3, k: f64) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn v4w(v: V3, w: f32) -> V4 {
    [v[0] as f32, v[1] as f32, v[2] as f32, w]
}
/// The angle between two orientations (quaternions as x, y, z, w).
fn angle(a: V4, b: V4) -> f64 {
    let d = f64::from(a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]);
    2.0 * d.abs().min(1.0).acos()
}
/// The XR clock's milliseconds, modulo 2^24, as seconds between two stamps.
fn age(a: f32, b: f32) -> f64 {
    (f64::from(a) - f64::from(b)).rem_euclid(16_777_216.0) * 0.001
}

type R<T> = Result<T, String>;
fn m<T: crate::script_call::Ret>(o: &Handle, name: &str, values: &[Value]) -> R<T> {
    if o.is_null() {
        return Err(format!("{name}: no object"));
    }
    // SAFETY: the caller's live object, held.
    unsafe { method::<T>(o.instance, name, values) }.ok_or_else(|| format!("{name} failed"))
}
fn native<T: crate::script_call::Ret>(name: &str, values: &[Value]) -> Option<T> {
    // SAFETY: one of the plugin's own natives, called as the script VM calls it.
    unsafe { call_native::<T>(name, values) }
}
/// A native returning array<Vector4> (VRCyberwareFrame, VRMeleeInputFrame, VRMeleeThrowFrame).
fn native_frame(name: &str) -> Option<Vec<V4>> {
    let f = red4ext_abi::rtti::RttiSystem::get()?.get_function(CName::hashed(name))?;
    // SAFETY: a registered global function, no context; the array result kept while read.
    let owned = unsafe { crate::script_call::invoke_owned(core::ptr::null_mut(), &f.base, &[]) }?;
    // SAFETY: a DynArray of Vector4.
    let arr = unsafe { &*(owned.as_ptr() as *const red4ext_abi::dynarray::DynArray<V4>) };
    Some(arr.as_slice().to_vec())
}
fn shared(i: i32) -> f32 {
    // SAFETY: the shared block's read.
    unsafe { cvr_rig::vrik::provider::shared_slot(i) }
}
fn paused() -> bool {
    super::requests_handler().ok().filter(|r| !r.is_null()).is_some_and(|r| m::<bool>(&r, "IsGamePaused", &[]).unwrap_or(false))
}
/// A weapon's entity id: read once a frame per handle (mechanics.rs frame_entity_id; weapon::tick read the active
/// weapon's already), None for a null handle.
fn entity_hash(o: &Handle) -> Option<u64> {
    super::frame_entity_id(o)
}
fn is_of_type(id: &[u64; 2], ty: &str) -> bool {
    let Some(t) = crate::script_call::enum_value("gamedataItemType", ty) else { return false };
    // the overload the ItemID fits in place, not the first by name (IsOfType / IsMelee also take a record handle)
    let values = [Value::Ptr(id.as_ptr().cast()), Value::U64(t as u64)];
    crate::script_call::static_function_for("WeaponObject", "IsOfType", &values)
        // SAFETY: a static function (no context).
        .and_then(|f| unsafe { crate::script_call::invoke::<bool>(core::ptr::null_mut(), f, &values) })
        .unwrap_or(false)
}
fn is_melee(w: &Handle) -> bool {
    let Ok(id) = m::<[u64; 2]>(w, "GetItemID", &[]) else { return false };
    let values = [Value::Ptr(id.as_ptr().cast())];
    crate::script_call::static_function_for("WeaponObject", "IsMelee", &values)
        // SAFETY: as above.
        .and_then(|f| unsafe { crate::script_call::invoke::<bool>(core::ptr::null_mut(), f, &values) })
        .unwrap_or(false)
}


#[derive(Clone)]
struct Sample {
    time: f64,
    points: Vec<V3>,
    control: V4,
    rotation: V4,
}
struct Hand {
    history: Vec<Sample>,
    sound: Vec<Sample>,
    armed: bool,
    mute: f64,
    last_whoosh: f64,
    episode: bool,
    epoch: Option<f32>,
    time: Option<f64>,
    track_time: Option<f64>,
    rel: Option<Vec<V3>>,
    points: Option<Vec<V4>>,
    origin: Option<V3>,
    control: Option<V4>,
    rotation: Option<V4>,
    track_origin: Option<f32>,
    quiet_since: Option<f64>,
    direction: Option<V3>,
    strong: bool,
    whoosh: bool,
    last_begin: f64,
    live_until: f64,
    wire_live_until: f64,
    began_on_hit: bool,
    peak: f64,
}
fn fresh(now: f64) -> Hand {
    Hand {
        history: Vec::new(),
        sound: Vec::new(),
        armed: false,
        mute: now + EQUIP_MUTE,
        last_whoosh: -10.0,
        episode: false,
        epoch: None,
        time: None,
        track_time: None,
        rel: None,
        points: None,
        origin: None,
        control: None,
        rotation: None,
        track_origin: None,
        quiet_since: None,
        direction: None,
        strong: false,
        whoosh: false,
        last_begin: -10.0,
        live_until: -1.0,
        wire_live_until: -1.0,
        began_on_hit: false,
        peak: 0.0,
    }
}

/// ordinary_melee.lua's sample: the XR grip's sample and turn, the solved weapon's grip and tip, the player's origin.
#[derive(Clone)]
struct OSample {
    id: u64,
    control: V4,
    rotation: V4,
    position: V4,
    tip: V4,
    origin: V3,
    relative_grip: V3,
    relative_tip: V3,
    stamp: f32,
    epoch: f32,
    line: Option<V3>,
    time: f64,
}
struct Ordinary {
    sample: OSample,
    geometry: OSample,
    history: Vec<OSample>,
    mute: f64,
    armed: bool,
    sound_armed: bool,
    last_begin: f64,
    last_sound: f64,
    quiet: Option<f64>,
    direction: Option<V3>,
    strong: bool,
    episode: bool,
    began_on_hit: bool,
    peak: f64,
    live_until: f64,
    repeat_age: f64,
    left: bool,
    whole: Option<f64>, // grip to the far end
    arm: Option<Option<Arm>>, // what it is to a corpse
}

/// How long the first motion of a hand that just took the blade is still the taking of it.
const TAKEN_MUTE: f64 = 0.10;
impl Ordinary {
    /// The stroke is measured on the hand that has the blade. Out of any hand, or in another one, nothing before now
    /// is a stroke: true when there is nothing to measure on this frame.
    fn follow(&mut self, sample: &OSample, out_of_hand: bool, left: bool) -> bool {
        if !out_of_hand && self.left == left {
            return false;
        }
        self.left = left;
        (self.sample, self.geometry, self.history) = (sample.clone(), sample.clone(), vec![sample.clone()]);
        (self.episode, self.began_on_hit, self.quiet, self.direction, self.repeat_age) = (false, false, None, None, 0.0);
        self.mute = self.mute.max(sample.time + TAKEN_MUTE);
        true
    }
}

/// physical_throw.lua's state.
struct ThrowAim {
    t: f32,
    gaze: Option<V4>,
    eye: Option<V4>,
}
struct Throw {
    key: u64,
    origin: f32,
    seq: f32,
    stamp: f32,
    p: V3,
    down: bool,
    held: bool,
    started: f32,
    history: Vec<(V3, f32)>,
    aims: Vec<ThrowAim>,
}

/// Firearm bash (Item #13: pistol whip / rifle buttstroke) state tracked per equipped ranged firearm.
struct FirearmBash {
    key: u64,
    min_y: f64,
    max_y: f64,
    prev_a: V3,
    prev_b: V3,
    history: Vec<(f64, V3, V3)>,
    mute_until: f64,
    armed: bool,
    quiet_since: Option<f64>,
    last_dir: Option<V3>,
    last_hit_npc: std::collections::HashMap<u64, f64>,
    clock: f64,
}

struct State {
    cached_id: Option<Option<u64>>,
    cached_kind: i32,
    cached_ordinary: bool,
    cached_fists: bool,
    hands: [Option<Hand>; 2],
    previous_stamp: Option<f32>,
    real_clock: f64,
    cyber_track_stamp: Option<f32>,
    cyber_track_seq: Option<f32>,
    cyber_track_clock: f64,
    cyber_track_last_real: f64,
    ordinary: Option<Ordinary>,
    ordinary_clock: f64,
    firearm_bash: Option<FirearmBash>,
    sample_ids: u64,
    throw: Option<Throw>,
    errors: Vec<String>,
    reported: bool,
    classified: bool,
}
// SAFETY: the mechanics tick on the game's main thread only.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// CVR_MELEE_TRACE=1: the physical stroke's samples and sweeps logged (a melee hit followed from the controller's
/// motion to the blade's contact).
fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CVR_MELEE_TRACE").is_ok_and(|v| v == "1"))
}

/// cyberware.lua's M.kind: the implant in hand, asked once per weapon entity.
fn kind(s: &mut State, weapon: &Handle, player: &Handle) -> i32 {
    let id = if weapon.is_null() { None } else { entity_hash(weapon) };
    if s.cached_id != Some(id) {
        if s.cached_kind == 3 {
            super::cyberware::wire_effect(player, &Handle::null(), false);
        }
        (s.cached_id, s.cached_kind, s.hands, s.previous_stamp, s.cyber_track_stamp, s.cyber_track_seq, s.cached_ordinary, s.cached_fists) =
            (Some(id), 0, [None, None], None, None, None, false, false);
        s.ordinary = None;
        s.classified = false;
    }
    // an entity can enter its slot before its equipment record is ready (a restore): the same entity retried
    if !s.classified && !weapon.is_null() && !player.is_null() && super::blade::record_ready(weapon) {
        s.cached_kind = super::melee::kind(weapon);
        s.cached_ordinary = s.cached_kind == 0 && (is_melee(weapon) || super::blade::kind(weapon) > 0);
        s.cached_fists = s.cached_kind == 0 && m::<[u64; 2]>(weapon, "GetItemID", &[]).is_ok_and(|id| is_of_type(&id, "Wea_Fists"));
        s.classified = true;
    }
    s.cached_kind
}
fn input_kind(s: &State) -> i32 {
    if s.cached_ordinary {
        5
    } else {
        s.cached_kind
    }
}
/// cyberware.lua's M.handEquipment: which hands hold something other than fists or an implant.
fn hand_equipment(player: &Handle) {
    if player.is_null() {
        native::<()>("VRHandEquipment", &[Value::Int32(3)]);
        return;
    }
    let ts = super::game_system("GetTransactionSystem");
    let mut mask = 0;
    for (bit, slot) in [(1, "AttachmentSlots.WeaponLeft"), (2, "AttachmentSlots.WeaponRight")] {
        if ts.is_null() {
            break;
        }
        // SAFETY: the system, held.
        let item = unsafe {
            crate::script_call::call_handle(ts.instance, "GetItemInSlot", &[Value::Handle(player), Value::U64(red4ext_abi::tweakdbid::from_name(slot))])
        }
        .unwrap_or_else(Handle::null);
        if item.is_null() {
            continue;
        }
        let Ok(id) = m::<[u64; 2]>(&item, "GetItemID", &[]) else { continue };
        let free = ["Wea_Fists", "Cyb_StrongArms", "Cyb_MantisBlades", "Cyb_NanoWires"].iter().any(|t| is_of_type(&id, t));
        if !free {
            mask += bit;
        }
    }
    native::<()>("VRHandEquipment", &[Value::Int32(mask)]);
}

/// Minimum XR span (seconds) and physical travel (metres) required before a velocity sample is
/// trusted to cross high-speed thresholds (`MELEE_PUSHBACK_SPEED` / velocity-strong upgrades).
/// A genuine `>= 7.0 m/s` punch or slash moves `>= 14 cm` in `20 ms`; shorter windows cannot
/// distinguish real strikes from single-frame tracking jitter or micro-flicks.
const SUSTAINED_MIN_SPAN: f64 = 0.016;
const SUSTAINED_MIN_TRAVEL: f64 = 0.10;
const UNSUSTAINED_PEAK_CAP: f64 = 5.0;

/// Compute responsive stroke speed (for swing initiation / re-arm) and sustained multi-frame speed
/// (for high-velocity pushback / strong-attack upgrades) strictly from XR-timestamped samples.
#[allow(clippy::too_many_arguments)]
fn cyber_window_speeds(
    history: &[Sample],
    now_track: f64,
    extra_age: f64,
    rel: &[V3],
    control: V4,
    rotation: V4,
    lever: f64,
    sustained_lever: f64,
    min_travel: f64,
    prefer_control_dir: bool,
) -> (f64, f64, V3) {
    let (mut speed, mut sustained, mut velocity) = (0.0f64, 0.0f64, [0.0; 3]);
    let count = rel.len();
    for old in history {
        let dt = now_track - old.time;
        if dt < 0.004 || old.points.len() != count {
            continue;
        }
        let denom = dt + extra_age;
        let (mut solved_d, mut solved_mv) = (0.0f64, [0.0; 3]);
        for i in 0..count {
            let mv = sub(rel[i], old.points[i]);
            let d = len(mv);
            if d > solved_d {
                (solved_d, solved_mv) = (d, mv);
            }
        }
        let ctrl_mv = sub(v3(control), v3(old.control));
        let ctrl_d = len(ctrl_mv);
        let rot_angle = angle(rotation, old.rotation);
        let tracked_d = ctrl_d.max(rot_angle * lever);
        let phys_d = solved_d.min(tracked_d);
        if phys_d >= min_travel {
            let v = phys_d / denom;
            if v > speed {
                speed = v;
                velocity = if prefer_control_dir && ctrl_d > 0.002 { ctrl_mv } else { solved_mv };
            }
        }
        if dt >= SUSTAINED_MIN_SPAN {
            let sust_tracked = ctrl_d.max(rot_angle * sustained_lever);
            let sust_d = solved_d.min(sust_tracked);
            if sust_d >= SUSTAINED_MIN_TRAVEL {
                let v = sust_d / denom;
                if v > sustained {
                    sustained = v;
                }
            }
        }
    }
    (speed, sustained, velocity)
}

/// cyberware.lua's M.update: the implant's (or dual-hand `Wea_Fists`) two swing histories.
fn cyber_update(s: &mut State, dt: f64, player: &Handle, weapon: &Handle, kind: i32, fists_dual: bool) -> R<()> {
    let threshold = if kind == 1 { GORILLA_SWING_SPEED } else { SWING_SPEED };
    let sound_threshold = if kind == 1 { GORILLA_WHOOSH_SPEED } else { WHOOSH_SPEED };
    if kind == 4 {
        return Ok(());
    }
    if dt <= 0.0 || dt > 0.1 || paused() {
        s.hands = [None, None];
        return Ok(());
    }
    let Some(frame) = cvr_rig::vrik::cyberware_natives::read_cyberware_frame_data(fists_dual) else {
        s.hands = [None, None];
        return Ok(());
    };
    if frame.family != kind {
        s.hands = [None, None];
        return Ok(());
    }
    if let Some(prev) = s.previous_stamp {
        s.real_clock += age(frame.body_origin[3], prev).min(0.25);
    }
    s.previous_stamp = Some(frame.body_origin[3]);
    let now = s.real_clock;
    // Advance tracking clock strictly on OpenXR tracking sample publication, never on pose_hook wall time:
    // adjacent pose_hook ticks 4 ms apart can straddle a 11-22 ms XR frame and would otherwise invent 8-12 m/s spikes.
    let mut track_advanced = false;
    if s.cyber_track_seq != Some(frame.track_seq) {
        let tspan = s.cyber_track_stamp.map(|p| age(frame.track_stamp_ms, p)).unwrap_or(0.0);
        if s.cyber_track_stamp.is_none() || tspan >= 0.004 {
            s.cyber_track_clock += tspan.min(0.25);
            s.cyber_track_stamp = Some(frame.track_stamp_ms);
            s.cyber_track_seq = Some(frame.track_seq);
            s.cyber_track_last_real = now;
            track_advanced = true;
        }
    }
    let track_now = s.cyber_track_clock;
    let track_repeat_age = (now - s.cyber_track_last_real).max(0.0);
    let left_n = frame.points[0].len();
    let right_n = frame.points[1].len();
    if kind == 3 {
        super::cyberware::wire_effect(player, weapon, left_n + right_n > 0);
    }
    let origin = v3(frame.body_origin);
    for side in 0..2usize {
        let points = &frame.points[side];
        let count = points.len();
        if s.hands[side].is_none() {
            s.hands[side] = Some(fresh(now));
        }
        let (control, rotation) = (frame.tracking[side], frame.tracking[2 + side]);
        let mantis_stowed = kind == 2 && super::blade_protocol::mantis_deploy_for_hand(side) < 0.85;
        if count < 2 || control[3] <= 0.0 || mantis_stowed {
            s.hands[side] = Some(fresh(now));
            continue;
        }
        let mut h = s.hands[side].take().unwrap_or_else(|| fresh(now));
        if h.epoch == Some(frame.epoch) || h.time.is_some_and(|t| now - t < 0.004) {
            s.hands[side] = Some(h);
            continue;
        }
        h.epoch = Some(frame.epoch);
        if kind == 3 {
            let prev = h.points.clone().unwrap_or_default();
            let span = h.time.map(|t| now - t).unwrap_or(dt);
            super::cyberware::collide_wire(player, side as i32, frame.epoch as i32, &d3(points), &d3(&prev), span);
        }
        let rel: Vec<V3> = points.iter().map(|p| sub(v3(*p), origin)).collect();
        let leap_move = super::melee::is_leap_movement(player);
        let origin_jump = h.origin.is_some_and(|o| len(sub(origin, o)) > 0.6);
        let mut bad_track = false;
        if h.track_origin.is_some_and(|t| t != control[3]) {
            bad_track = true;
        }
        if h.time.is_some_and(|t| now - t > 0.1) {
            bad_track = true;
        }
        if let (Some(c), Some(tt)) = (h.control, h.track_time) {
            let dt_t = (track_now - tt).max(0.0);
            if dt_t > 0.1 || len(sub(v3(control), v3(c))) > TELEPORT.max(dt_t * 20.0) {
                bad_track = true;
            }
        }
        let mut teleport = origin_jump || bad_track;
        let mut wire_motion = 0.0f64;
        if let (Some(prev), Some(t)) = (&h.rel, h.time) {
            if prev.len() == count {
                for i in 0..count {
                    let mv = sub(rel[i], prev[i]);
                    let d = len(mv);
                    if kind != 3 && d > 0.65f64.max((now - t) * 25.0) {
                        bad_track = true;
                        teleport = true;
                    }
                    wire_motion = wire_motion.max(d / (now - t).max(0.001));
                }
            }
        }
        if teleport {
            h = fresh(now);
            if leap_move && origin_jump && !bad_track {
                h.mute = now;
                h.armed = true;
            }
        }
        let lever = match kind {
            2 => 0.65,
            3 => 0.35,
            _ => 0.10,
        };
        let sustained_lever = match kind {
            2 => 0.35,
            3 => 0.35,
            _ => 0.10,
        };
        let min_travel = if kind == 1 { 0.035 } else { 0.045 };
        if track_advanced || h.history.is_empty() {
            h.history.push(Sample { time: track_now, points: rel.clone(), control, rotation });
            if let Some(last) = h.history.last().cloned() {
                h.sound.push(last);
            }
        }
        let window = if kind == 3 { 0.08 } else { 0.06 };
        while h.history.len() > 2 && track_now - h.history[0].time > window {
            h.history.remove(0);
        }
        while h.sound.first().is_some_and(|e| track_now - e.time > WINDOW) {
            h.sound.remove(0);
        }
        let (speed, sustained, velocity) = if track_repeat_age > 0.06 {
            (0.0, 0.0, [0.0; 3])
        } else {
            cyber_window_speeds(&h.history, track_now, track_repeat_age, &rel, control, rotation, lever, sustained_lever, min_travel, kind == 1)
        };
        let peak_sample = if sustained > 0.0 { sustained } else { speed.min(UNSUSTAINED_PEAK_CAP) };
        // the solved item over the audio window, with tracked motion too: a passive wire's oscillation stays silent
        let mut sound_speed = 0.0;
        if track_repeat_age <= 0.06 {
            if let Some(oldest) = h.sound.first() {
                let s_dt = track_now - oldest.time;
                if oldest.points.len() == count && s_dt >= MIN_SPAN {
                    let tracked = len(sub(v3(control), v3(oldest.control))).max(angle(rotation, oldest.rotation) * lever);
                    let solved = (0..count).map(|i| len(sub(rel[i], oldest.points[i]))).fold(0.0, f64::max);
                    sound_speed = speed.min(tracked.min(solved) / (s_dt + track_repeat_age));
                }
            }
        }
        if speed < REARM_SPEED {
            let q = *h.quiet_since.get_or_insert(now);
            if now - q >= 0.08 {
                (h.armed, h.episode, h.whoosh) = (true, false, false);
            }
        } else if !h.armed && h.direction.is_some() && speed >= threshold && len(velocity) > 0.0001 {
            h.quiet_since = None;
            let dir = h.direction.unwrap_or_default();
            if dot(velocity, dir) < -0.1 * len(velocity) * len(dir) {
                h.armed = true;
            }
        } else {
            h.quiet_since = None;
        }
        let min_rearm = 0.12 * super::vr_perks::melee_cooldown_mult();
        if h.armed && speed >= threshold && now >= h.mute && now - h.last_begin >= min_rearm {
            let vel_strong = super::vr_perks::velocity_strong_attack(peak_sample, kind == 1, false)
                || peak_sample >= super::melee::MELEE_PUSHBACK_SPEED;
            let trig_strong = shared(if side == 0 { 154 } else { 160 }) > 0.5
                && !(kind == 2 && super::blade_protocol::suppress_mantis_strong(side));
            h.strong = trig_strong || super::melee::post_leap_strong(player) || vel_strong;
            (h.episode, h.began_on_hit, h.peak) = (true, false, peak_sample);
            h.last_begin = now;
            h.live_until = now + 0.06;
            if kind == 3 && h.episode {
                h.wire_live_until = now + 0.45;
            }
            (h.armed, h.direction, h.whoosh) = (false, Some(velocity), false);
        }
        if h.episode && speed >= threshold {
            h.live_until = now + 0.06;
            h.peak = h.peak.max(peak_sample);
        }
        if h.episode && sound_speed >= sound_threshold && !h.whoosh && now - h.last_whoosh >= MIN_GAP * super::vr_perks::melee_cooldown_mult() {
            super::melee::whoosh(weapon, sound_speed >= FAST_SPEED, h.strong);
            (h.whoosh, h.last_whoosh) = (true, now);
        }
        if let Some(prev) = h.points.clone().filter(|p| p.len() == count) {
            let active = (h.episode && (speed >= threshold || now <= h.live_until))
                || (kind == 3 && now < h.wire_live_until && wire_motion >= threshold);
            let radius = if kind == 3 { 0.035 } else if kind == 1 { 0.10 } else { 0.08 };
            let peak = if h.peak > 0.0 { h.peak } else { peak_sample };
            let strong_hit = h.strong || peak >= super::melee::MELEE_PUSHBACK_SPEED;
            if trace() && (speed >= REARM_SPEED || active) {
                log!(
                    "[melee-trace] cyber side={side} speed={speed:.2} sust={sustained:.2} peak={peak:.2} strong={strong_hit} active={active}\n"
                );
            }
            let hit = super::melee::contacts(player, weapon, side as i32, &d3(points), &d3(&prev), radius, !active, !h.began_on_hit, strong_hit, peak);
            if hit > 0 {
                h.began_on_hit = true;
            }
            let world = |p: &[V4]| p.iter().map(|p| v3(*p)).collect::<Vec<V3>>();
            let mut swings = swings_of_the_arm(kind, side, &world(points), &world(&prev), &rel, h.rel.as_deref().unwrap_or(&[]), h.time.map_or(0.0, |t| now - t));
            if !swings.is_empty() {
                if kind == 1 && super::melee::weapon_is_type(weapon, "Cyb_StrongArms") {
                    swings.iter_mut().for_each(|s| s.arm = Arm::StrongFist);
                }
                super::blade_protocol::strike_the_dead(player, &swings);
            }
        }
        (h.rel, h.points, h.origin, h.time, h.track_time) = (Some(rel), Some(points.clone()), Some(origin), Some(now), Some(track_now));
        (h.control, h.rotation, h.track_origin) = (Some(control), Some(rotation), Some(control[3]));
        s.hands[side] = Some(h);
    }
    Ok(())
}

fn weapon_trigger() -> bool {
    shared(if super::weapon_in_left_hand() { 154 } else { 160 }) > 0.5
}
/// controllerTravel: the grip's travel, the line's turn at the lever, the turn's chord at the item's end.
fn controller_travel(a: &OSample, b: &OSample, reach: f64) -> f64 {
    let mut travel = len(sub(v3(a.control), v3(b.control)));
    if let (Some(la), Some(lb)) = (a.line, b.line) {
        travel = travel.max(dot(la, lb).clamp(-1.0, 1.0).acos() * (reach * 0.5).max(0.10));
    }
    let (u, r) = (a.rotation, b.rotation);
    let cosine = f64::from(u[0] * r[0] + u[1] * r[1] + u[2] * r[2] + u[3] * r[3]).abs();
    // a stationary grip can still turn the prop: the world check rejects pure roll
    travel.max(2.0 * reach * (1.0 - cosine.min(1.0).powi(2)).max(0.0).sqrt())
}
/// The grip's physical travel: the controller's own movement, and with both hands on the weapon the turn of the line
/// between them at a lever of half the reach. A stroke is the arm's: a turn of the wrist alone (or a roll) gives the
/// blade's end a sword-length lever and was taken for a swing -- the air's whoosh and a full blow on every wrist flick.
fn grip_travel(a: &OSample, b: &OSample, lever: f64) -> f64 {
    let mut travel = len(sub(v3(a.control), v3(b.control)));
    if let (Some(la), Some(lb)) = (a.line, b.line) {
        travel = travel.max(dot(la, lb).clamp(-1.0, 1.0).acos() * lever);
    }
    travel
}
/// solvedMotion: the solved item's larger end motion relative to the player.
fn solved_motion(a: &OSample, b: &OSample) -> V3 {
    let grip = sub(a.relative_grip, b.relative_grip);
    let tip = sub(a.relative_tip, b.relative_tip);
    if dot(tip, tip) > dot(grip, grip) {
        tip
    } else {
        grip
    }
}
/// contactMotion: a short stroke along the blade or across its edge, the controller moving too.
fn contact_motion(a: &OSample, b: &OSample, axis: V3, edge: Option<V3>, reach: f64) -> bool {
    if controller_travel(a, b, reach) < 0.022 {
        return false;
    }
    let d = solved_motion(a, b);
    let magnitude = len(d);
    if magnitude < 0.020 {
        return false;
    }
    let along = dot(d, axis);
    let across = edge.map_or(0.0, |e| dot(d, e) - along * dot(e, axis));
    along.max(across.abs()) >= 0.65 * magnitude
}
/// trackedWorldMotion: the XR grip's motion in the world by the tracking basis.
fn tracked_world_motion(a: &OSample, b: &OSample) -> V4 {
    let d = sub(v3(a.control), v3(b.control));
    let basis = crate::blade_natives::tracking_basis();
    if basis[3] < 0.5 {
        return [0.0; 4];
    }
    let (bx, by) = (f64::from(basis[0]), f64::from(basis[1]));
    [(bx * d[0] + by * d[2]) as f32, (by * d[0] - bx * d[2]) as f32, d[1] as f32, 0.0]
}
/// sweep: the latest solved interval swept (VRMeleeSweepHit) -- probed in a stroke, or a short contact stroke of a
/// blade; the stroke begun on its first contact.
#[allow(clippy::too_many_arguments)]
fn o_sweep(o: &mut Ordinary, player: &Handle, weapon: &Handle, sample: &OSample, forward: V3, reach: f64, active: bool, allow_short: bool, motion: V4, dt: f64) {
    let old = std::mem::replace(&mut o.geometry, sample.clone());
    let travel = len(solved_motion(sample, &old));
    let edge = m::<V4>(weapon, "GetWorldForward", &[]).ok().map(v3);
    let short = allow_short && super::blade::kind(weapon) > 0 && o.history.first().is_some_and(|first| contact_motion(sample, first, forward, edge, reach));
    let probe = travel > 0.001 && (active || short);
    let speed = if active { o.peak } else { (travel / dt.max(1e-6)).min(UNSUSTAINED_PEAK_CAP) };
    let strong = probe && ((active && (o.strong || speed >= super::melee::MELEE_PUSHBACK_SPEED)) || (!active && (weapon_trigger() || super::melee::post_leap_strong(player))));
    let hit = super::melee::sweep_hit(player, weapon, sample.position, sample.tip, old.position, old.tip, 0.08, !probe, motion, !(active && o.began_on_hit), strong, speed);
    if trace() && (probe || hit != 0) {
        log!(
            "[melee-trace] sweep: travel {travel:.3} m, active {active}, short {short}, probe {probe}, strong {strong}, speed {speed:.2} -> {hit}\n"
        );
    }
    if hit > 0 && active {
        o.began_on_hit = true;
    }
    let end = scaled(sub(sample.relative_tip, old.relative_tip), 1.0 / dt.max(1e-3));
    if travel > 0.001 && fast_enough(end) && !super::holster::holster_intent_active(1.0) {
        if let Some(arm) = *o.arm.get_or_insert_with(|| arm_against_the_dead(weapon)) {
            let whole = *o.whole.get_or_insert_with(|| {
                let kind = MELEE_ENDS.iter().find(|(name, _)| super::melee::weapon_is_type(weapon, name)).map_or("", |(name, _)| *name);
                whole_length(super::hand_collision::melee_end(weapon), kind)
            });
            let pose = |s: &OSample| to_the_end(v3(s.position), v3(s.tip), whole);
            let side = usize::from(!super::weapon_in_left_hand());
            let swing = Swing { arm, side, both_hands: sample.line.is_some(), blade: pose(sample), old: Some(pose(&old)), vel: d3f(end), dt: dt as f32 };
            super::blade_protocol::strike_the_dead(player, &[swing]);
        }
    }
}
fn d3f(v: V3) -> [f32; 3] {
    [v[0] as f32, v[1] as f32, v[2] as f32]
}
/// How far a melee weapon goes past the grip by its type, where its mesh family has no measured boxes (as
/// holster.rs's type_handle does for the other end).
const MELEE_ENDS: [(&str, f64); 6] =
    [("Wea_TwoHandedClub", 0.60), ("Wea_Hammer", 0.55), ("Wea_Machete", 0.50), ("Wea_Axe", 0.45), ("Wea_Chainsword", 0.70), ("Wea_OneHandedClub", 0.46)];
fn whole_length(boxes: Option<f64>, type_name: &str) -> f64 {
    boxes.or_else(|| MELEE_ENDS.iter().find(|(name, _)| *name == type_name).map(|(_, end)| *end)).unwrap_or(0.0)
}
/// The whole weapon from its grip: its Impact marker is about the middle of a bat.
fn to_the_end(grip: V3, marker: V3, whole: f64) -> ([f32; 3], [f32; 3]) {
    let along = sub(marker, grip);
    let longer = (whole / len(along).max(0.05)).max(1.0);
    let far = scaled(along, longer);
    (d3f(grip), d3f([grip[0] + far[0], grip[1] + far[1], grip[2] + far[2]]))
}
fn fast_enough(end: V3) -> bool {
    len(end) >= f64::from(super::blade_protocol::impact::MIN_HIT_SPEED)
}
/// What the held weapons are to a corpse, but for the katana and the knives, which the blade stages follow.
const DEAD_ARMS: [(&str, Arm); 8] = [
    ("Wea_Sword", Arm::Sword),
    ("Wea_LongBlade", Arm::Sword),
    ("Wea_Machete", Arm::Sword),
    ("Wea_Axe", Arm::Axe),
    ("Wea_Chainsword", Arm::Saw),
    ("Wea_TwoHandedClub", Arm::Bat),
    ("Wea_Hammer", Arm::Hammer),
    ("Wea_OneHandedClub", Arm::Club),
];
fn arm_against_the_dead(weapon: &Handle) -> Option<Arm> {
    if super::blade::kind(weapon) == 1 || super::melee::weapon_is_type(weapon, "Wea_Katana") {
        return None;
    }
    Some(DEAD_ARMS.iter().find(|(t, _)| super::melee::weapon_is_type(weapon, t)).map_or(Arm::Club, |(_, arm)| *arm))
}
/// The knuckles, or the monowire by a few of its lengths, between two frames.
fn swings_of_the_arm(kind: i32, side: usize, points: &[V3], prev: &[V3], rel: &[V3], prev_rel: &[V3], span: f64) -> Vec<Swing> {
    let count = points.len();
    if !(kind == 1 || kind == 3) || count < 2 || prev.len() != count || rel.len() != count || prev_rel.len() != count || !(0.001..0.12).contains(&span) {
        return Vec::new();
    }
    let (arm, first, step) = if kind == 1 { (Arm::Fist, count - 2, 1) } else { (Arm::Wire, 0, (count / 5).max(1)) };
    (first..count - 1)
        .step_by(step)
        .filter_map(|i| {
            let j = (i + step).min(count - 1);
            let end = scaled(sub(rel[j], prev_rel[j]), 1.0 / span);
            fast_enough(end).then(|| Swing {
                arm,
                side,
                both_hands: false,
                blade: (d3f(points[i]), d3f(points[j])),
                old: Some((d3f(prev[i]), d3f(prev[j]))),
                vel: d3f(end),
                dt: span as f32,
            })
        })
        .collect()
}
/// ordinary_melee.lua's M.update: the solved item's swept points, the tracking confirming the player's motion;
/// the XR grip's sample for the blade's pose (before any virtual resistance).
fn ordinary_update(s: &mut State, dt: f64, player: &Handle, weapon: &Handle, position: V4, forward: V4, origin: V3) -> R<Option<V4>> {
    let input = native_frame("VRMeleeInputFrame");
    let Some(input) = input.filter(|i| i.len() == 5 && i[2][3] > 0.0 && dt > 0.0 && dt <= 0.25 && !paused()) else {
        s.ordinary = None;
        return Ok(None);
    };
    let reach = super::melee::reach(weapon).min(1.25);
    let (p3, f3) = (v3(position), v3(forward));
    let tip = v4w([p3[0] + f3[0] * reach, p3[1] + f3[1] * reach, p3[2] + f3[2] * reach], 1.0);
    s.sample_ids += 1;
    let mut sample = OSample {
        id: s.sample_ids,
        control: input[2],
        rotation: input[4],
        position,
        tip,
        origin,
        relative_grip: sub(p3, origin),
        relative_tip: sub(v3(tip), origin),
        stamp: input[0][0],
        epoch: input[0][1],
        line: None,
        time: 0.0,
    };
    if input[0][2] > 0.5 && input[1][3] > 0.0 {
        let line = sub(v3(input[1]), v3(input[2]));
        let n = len(line);
        if n > 0.03 {
            sample.line = Some(scaled(line, 1.0 / n));
        }
    }
    let tracking = Some(input[2]);
    sample.time = s.ordinary_clock;
    let (loose, left) = (super::blade_protocol::katana::is_real_weapon_loose(), super::weapon_in_left_hand());
    if s.ordinary.as_mut().is_some_and(|o| o.follow(&sample, loose, left)) {
        return Ok(tracking);
    }
    let mut previous = s.ordinary.as_ref().map(|o| o.sample.clone());
    let leap_move = super::melee::is_leap_movement(player);
    let repeated = previous.as_ref().is_some_and(|p| p.epoch == sample.epoch);
    let mut span = previous.as_ref().map(|p| age(sample.stamp, p.stamp)).unwrap_or(0.0);
    if repeated {
        span = 0.0;
        let o = s.ordinary.as_mut().ok_or("no ordinary state")?;
        o.repeat_age += dt;
        if len(sub(origin, o.geometry.origin)) > 0.6 {
            if leap_move {
                o.geometry = sample.clone();
                o.sample = sample.clone();
                o.history = vec![sample];
                o.armed = true;
                o.sound_armed = true;
                o.mute = o.mute.min(s.ordinary_clock);
            } else {
                s.ordinary = None;
            }
            return Ok(tracking);
        }
        if o.repeat_age > 0.06 {
            // the passive contacts still polled; a stale input interval never replayed
            o_sweep(o, player, weapon, &sample, f3, reach, false, false, [0.0; 4], dt);
            return Ok(tracking);
        }
    } else if previous.is_some() && span < 0.004 {
        return Ok(tracking);
    }
    s.ordinary_clock += span.min(0.25);
    let clock = s.ordinary_clock;
    sample.time = clock;
    let mut leap_reset = false;
    if let Some(p) = &previous {
        let origin_jump = len(sub(origin, p.origin)) > 0.6;
        let bad_track = span > 0.1
            || p.control[3] != sample.control[3]
            || len(sub(v3(sample.control), v3(p.control))) > TELEPORT.max(span * 15.0);
        if bad_track || origin_jump {
            leap_reset = leap_move && origin_jump && !bad_track;
            s.ordinary = None;
            previous = None;
        }
    }
    let (Some(o), Some(mut previous)) = (s.ordinary.as_mut(), previous) else {
        s.ordinary = Some(Ordinary {
            sample: sample.clone(),
            geometry: sample.clone(),
            history: vec![sample],
            mute: if leap_reset { clock } else { clock + EQUIP_MUTE },
            armed: leap_reset,
            sound_armed: leap_reset,
            last_begin: -10.0,
            last_sound: -10.0,
            quiet: None,
            direction: None,
            strong: false,
            episode: false,
            began_on_hit: false,
            peak: 0.0,
            live_until: -1.0,
            repeat_age: 0.0,
            left: super::weapon_in_left_hand(),
            whole: None,
            arm: None,
        });
        return Ok(tracking);
    };
    if previous.line.is_some() != sample.line.is_some() {
        // a change of grip is not motion: the stroke and the mute kept
        o.history.clear();
        previous = sample.clone();
        o.geometry = sample.clone();
    }
    if repeated && !o.history.is_empty() {
        let last = o.history.len() - 1;
        o.history[last] = sample.clone();
    } else {
        o.history.push(sample.clone());
    }
    while o.history.len() > 1 && clock - o.history[0].time > 0.18 {
        o.history.remove(0);
    }
    // the stroke's speed is the grip's physical movement (grip_travel); the blade's solved motion only the direction
    let (mut speed, mut sustained, mut velocity) = (0.0f64, 0.0f64, [0.0; 3]);
    let second_last = o.history.len().checked_sub(2).map(|i| o.history[i].id);
    let extra = if repeated { o.repeat_age } else { 0.0 };
    let lever = (reach * 0.5).max(0.10);
    for old in &o.history {
        let seconds = clock - old.time;
        if seconds >= 0.004 && (seconds <= 0.065 || Some(old.id) == second_last) {
            let travel = grip_travel(&sample, old, lever);
            let value = travel / (seconds + extra);
            // a one-sample twitch rejected by its excursion, a short real stroke not averaged over standing still
            if travel >= 0.05 && value > speed {
                speed = value;
                velocity = sub(v3(sample.control), v3(old.control));
                if sample.line.is_some() && len(velocity) < 0.005 {
                    velocity = solved_motion(&sample, old);
                }
            }
            if seconds >= SUSTAINED_MIN_SPAN && travel >= SUSTAINED_MIN_TRAVEL && value > sustained {
                sustained = value;
            }
        }
    }
    let peak_sample = if sustained > 0.0 { sustained } else { speed.min(UNSUSTAINED_PEAK_CAP) };
    if speed < REARM_SPEED {
        let q = *o.quiet.get_or_insert(clock);
        if clock - q >= 0.06 {
            (o.armed, o.sound_armed) = (true, true);
        }
    } else {
        o.quiet = None;
        if let Some(dir) = o.direction {
            if dot(velocity, dir) < -0.2 * len(velocity) * len(dir) && clock - o.last_begin >= 0.12 {
                (o.armed, o.sound_armed) = (true, true);
            }
        }
    }
    let min_rearm = 0.12 * super::vr_perks::melee_cooldown_mult();
    if clock >= o.mute && speed >= SWING_SPEED && o.armed && clock - o.last_begin >= min_rearm {
        let vel_strong = if peak_sample >= 4.2 && super::vr_perks::any_velocity_strong_enabled() {
            let is_knife = super::lobby_rtti::call(weapon, "WeaponHasTag", &[super::lobby_rtti::A::Name(CName::hashed("Throwable").0)])
                .is_some_and(|o| super::lobby_rtti::Val::of(&o).bool());
            let is_blunt = !is_knife && super::blade::kind(weapon) == 0;
            super::vr_perks::velocity_strong_attack(peak_sample, is_blunt, is_knife)
        } else {
            false
        };
        o.strong = weapon_trigger() || super::melee::post_leap_strong(player) || vel_strong || peak_sample >= super::melee::MELEE_PUSHBACK_SPEED;
        (o.episode, o.began_on_hit, o.peak) = (true, false, peak_sample);
        (o.armed, o.last_begin, o.direction) = (false, clock, Some(velocity));
    }
    if o.episode && speed >= SWING_SPEED {
        o.live_until = clock + 0.06;
        o.peak = o.peak.max(peak_sample);
    }
    // the air's sound is the physical stroke's: one whoosh a stroke or reversal
    if clock >= o.mute && speed >= WHOOSH_SPEED && o.sound_armed && clock - o.last_sound >= 0.12 {
        super::melee::whoosh(weapon, speed >= FAST_SPEED, weapon_trigger());
        (o.sound_armed, o.last_sound) = (false, clock);
    }
    let active = o.episode && clock <= o.live_until && !super::vr_perks::finisher_action_active();
    if trace() && (speed >= REARM_SPEED || active) {
        log!("[melee-trace] stroke: speed {speed:.2} m/s, armed {}, episode {}, active {active}, peak {:.2}\n", o.armed, o.episode, o.peak);
    }
    if !active {
        o.episode = false;
    }
    if !repeated {
        o.repeat_age = 0.0;
    }
    let short = !repeated && clock >= o.mute && controller_travel(&sample, &previous, reach) > 0.0015;
    let motion = tracked_world_motion(&sample, &previous);
    o_sweep(o, player, weapon, &sample, f3, reach, active, short, motion, if repeated { dt } else { span });
    o.sample = sample;
    Ok(tracking)
}

// physical_throw.lua
const AIM_PITCH_HAND: f64 = 0.2;
const AIM_YAW_HAND: f64 = 0.35;
const AIM_STILL: f64 = 1.0;
const LAUNCH_BASE: f64 = 10.0;
const LAUNCH_PER_HAND: f64 = 5.0;
const LAUNCH_MIN: f64 = 10.0;
const LAUNCH_MAX: f64 = 45.0;
fn heading(v: V3) -> f64 {
    v[0].atan2(-v[2])
}
fn pitch(v: V3) -> f64 {
    (v[1] / len(v).max(1e-6)).clamp(-1.0, 1.0).asin()
}
fn wrap(a: f64) -> f64 {
    (a + std::f64::consts::PI).rem_euclid(2.0 * std::f64::consts::PI) - std::f64::consts::PI
}
fn flat(v: V3) -> f64 {
    (v[0] * v[0] + v[2] * v[2]).sqrt() / len(v).max(1e-6)
}
fn along(yaw: f64, p: f64) -> V3 {
    [yaw.sin() * p.cos(), p.sin(), -yaw.cos() * p.cos()]
}
/// Tracking space (Y up, -Z forward) to the world by the body's heading `b` (x, y).
fn world(v: V3, b: V4) -> V4 {
    let (bx, by) = (f64::from(b[0]), f64::from(b[1]));
    v4w([bx * v[0] + by * v[2], by * v[0] - bx * v[2], v[1]], 0.0)
}
fn aimed(d: V3, gaze: Option<V3>) -> (V3, V3) {
    let Some(gaze) = gaze.filter(|g| len(*g) >= 0.5) else { return (d, d) };
    let gaze_yaw = if flat(gaze) > 0.2 { heading(gaze) } else { heading(d) };
    let own = if flat(d) > 0.35 { heading(d) } else { gaze_yaw };
    let off = wrap(own - gaze_yaw).abs();
    let (window, fade) = (30f64.to_radians(), 60f64.to_radians());
    let share = if off <= window { AIM_YAW_HAND } else { AIM_YAW_HAND + (1.0 - AIM_YAW_HAND) * ((off - window) / (fade - window)).min(1.0) };
    let p = pitch(gaze) + AIM_PITCH_HAND * (pitch(d) - pitch(gaze));
    (along(gaze_yaw + wrap(own - gaze_yaw) * share, p), along(own, p))
}
fn throw_reset(s: &mut State, player: &Handle) {
    s.throw = None;
    if !player.is_null() {
        super::melee_throw::cancel();
    }
}
/// physical_throw.lua's M.update; true while the throw owns the weapon (no melee swing then).
fn throw_update(s: &mut State, dt: f64, player: &Handle, weapon: &Handle) -> R<bool> {
    let ready = !player.is_null() && !weapon.is_null() && super::melee_throw::ready(player, weapon);
    if !ready || dt <= 0.0 || dt > 0.1 || paused() {
        throw_reset(s, player);
        return Ok(!player.is_null() && super::melee_throw::recovering(weapon));
    }
    let Some(frame) = native_frame("VRMeleeThrowFrame").filter(|f| f.len() >= 4) else {
        throw_reset(s, player);
        return Ok(true);
    };
    let (hd, p, b) = (frame[0], v3(frame[1]), frame[2]);
    let (gaze_now, eye_now) = (frame.get(4).copied(), frame.get(5).copied());
    let key = entity_hash(weapon).unwrap_or(0);
    let new = s.throw.as_ref().is_none_or(|t| t.key != key || t.origin != hd[2]);
    if new {
        s.throw = Some(Throw { key, origin: hd[2], seq: hd[1], stamp: hd[0], p, down: b[3] > 0.35, held: false, started: hd[0], history: Vec::new(), aims: Vec::new() });
        return Ok(false);
    }
    let Some(t) = s.throw.as_mut() else { return Ok(true) };
    if hd[1] != t.seq {
        let span = age(hd[0], t.stamp);
        if span > 0.1 || len(sub(p, t.p)) > 0.45f64.max(span * 16.0) {
            throw_reset(s, player);
            return Ok(true);
        }
        let moved = if span > 0.0 { len(sub(p, t.p)) / span } else { 0.0 };
        (t.seq, t.stamp, t.p) = (hd[1], hd[0], p);
        if t.held {
            if moved < AIM_STILL {
                t.aims.push(ThrowAim { t: hd[0], gaze: gaze_now, eye: eye_now });
                if t.aims.len() > 128 {
                    t.aims.remove(0);
                }
            }
            t.history.push((p, hd[0]));
            while t.history.len() > 1 && age(hd[0], t.history[0].1) > 0.20 {
                t.history.remove(0);
            }
        }
    }
    let down = (t.down && b[3] > 0.35) || (!t.down && b[3] >= 0.65);
    let releasing = !down && t.down && t.held;
    if down && !t.down {
        (t.held, t.started) = (true, hd[0]);
        t.history = vec![(p, hd[0])];
        t.aims = vec![ThrowAim { t: hd[0], gaze: gaze_now, eye: eye_now }];
    } else if !down && t.down && t.held {
        t.held = false;
        let (mut best, mut velocity, mut began) = (0.0f64, None::<V3>, hd[0]);
        for (i, finish) in t.history.iter().enumerate() {
            let recency = age(hd[0], finish.1);
            if recency > 0.10 {
                continue;
            }
            for start in &t.history[i.saturating_sub(6)..i] {
                let seconds = age(finish.1, start.1);
                if (0.02..=0.065).contains(&seconds) {
                    let delta = sub(finish.0, start.0);
                    let travel = len(delta);
                    let speed = travel / seconds;
                    let score = speed * (1.0 - 0.25 * recency / 0.10);
                    if travel >= 0.035 && speed <= 16.0 && score > best {
                        (best, velocity, began) = (score, Some(scaled(delta, 1.0 / seconds)), start.1);
                    }
                }
            }
        }
        let speed = velocity.map(len).unwrap_or(0.0);
        let mut aim = t.aims.first();
        for a in &t.aims {
            if age(began, a.t) < 60.0 {
                aim = Some(a);
            }
        }
        let gaze = aim.and_then(|a| a.gaze).or(gaze_now).map(v3);
        let eye = aim.and_then(|a| a.eye).or(eye_now).map(v3);
        let base = if speed >= 0.7 { scaled(velocity.unwrap_or_default(), 1.0 / speed) } else { v3(frame[3]) };
        let (direction, own) = aimed(base, gaze);
        let look = match gaze.filter(|g| len(*g) > 0.5) {
            Some(g) => world(g, b),
            None => world(direction, b),
        };
        let eye_offset = eye.map(|e| world(sub(e, p), b)).unwrap_or([0.0; 4]);
        let launch = (LAUNCH_BASE + speed * LAUNCH_PER_HAND).clamp(LAUNCH_MIN, LAUNCH_MAX);
        if age(hd[0], t.started) >= 0.04 {
            let (dw, ow) = (world(direction, b), world(own, b));
            let accepted = super::melee_throw::release(player, weapon, v3(dw), f64::from(launch as f32), f64::from(speed as f32), v3(ow), v3(look), v3(eye_offset));
            log!("[CyberpunkVRPort_Weapon] throw: {} (hand {speed:.2} m/s, launch {launch:.1} m/s) from Rust\n", if accepted { "released" } else { "rejected" });
        }
        t.history.clear();
    }
    t.down = down;
    // aiming a throwable item is also a melee state: the input reserved only for an armed throw, its release frame or
    // a pending transition
    let held = t.held;
    Ok(held || releasing || super::melee_throw::pending(weapon))
}

fn combat_frame(s: &mut State, dt: f64) -> R<()> {
    let mut pl = Handle::null();
    // SAFETY: GetPlayer(GameInstance) into a handle of ours.
    unsafe { crate::anim_lookup::get_player(&mut pl) };
    // the frame's one GetActiveWeapon (mechanics.rs frame_active_weapon: weapon::tick asked it already), the physical
    // blade put in its place below
    let wpn = if pl.is_null() { Handle::null() } else { super::frame_active_weapon(&pl).unwrap_or_else(|_| Handle::null()) };
    let mut wpn = wpn;
    if !pl.is_null() {
        let held = super::blade::physical_weapon(&pl);
        if !held.is_null() && super::blade::kind(&held) > 0 {
            wpn = held;
        }
    }
    if !pl.is_null() {
        super::melee::tick_post_leap(&pl);
    }
    if !pl.is_null() && !paused() && native::<bool>("VRCyberwareChordTake", &[]) == Some(true) {
        super::cyberware::activate_iconic(&pl);
    }
    if super::vrik::remote_vehicle_control() {
        cvr_rig::vrik::cyberware::set_fists_equipped(false);
        native::<()>("VRCyberwareSelect", &[Value::Int32(0)]);
        s.firearm_bash = None;
        super::blade::pose_reset();
        return Ok(());
    }
    let k = kind(s, &wpn, &pl);
    cvr_rig::vrik::cyberware::set_fists_equipped(s.cached_fists && !pl.is_null());
    native::<()>("VRCyberwareSelect", &[Value::Int32(input_kind(s))]);
    hand_equipment(&pl);
    let throwing = throw_update(s, dt, &pl, &wpn)?;
    let mut blade_frame = false;
    if k != 0 {
        cyber_update(s, dt, &pl, &wpn, k, false)?;
    } else if s.cached_fists && !throwing {
        s.firearm_bash = None;
        cyber_update(s, dt, &pl, &wpn, 1, true)?;
    } else if input_kind(s) == 5 && !throwing {
        s.firearm_bash = None;
        let pos = m::<V4>(&wpn, "GetWorldPosition", &[])?;
        let fwd = super::melee::direction(&wpn);
        let origin = v3(m::<V4>(&pl, "GetWorldPosition", &[])?);
        let tracking = ordinary_update(s, dt, &pl, &wpn, pos, fwd, origin)?;
        blade_frame = true;
        super::blade::pose_update(dt, &pl, &wpn, pos, fwd, tracking);
    } else if s.classified && k == 0 && !wpn.is_null() && !throwing && !super::gun_flight::active_is_loose(&wpn) {
        firearm_bash_update(s, dt, &pl, &wpn);
    } else {
        s.firearm_bash = None;
    }
    if !blade_frame {
        super::blade::pose_reset();
    }
    if !s.reported && !pl.is_null() {
        s.reported = true;
        cvr_host::vlog!("[mechanics] weapon combat: from Rust (kind {k}, input kind {}, throwing {throwing})\n", input_kind(s));
    }
    Ok(())
}

/// Item #13 — Physical firearm melee strikes (pistol whip, revolver bash, rifle/shotgun buttstroke).
/// Uses the firearm's actual buttstock-to-muzzle segment swept against living non-friendly NPC hitshapes
/// (zero button emulation) and dispatches native `QuickMelee` `Attack_GameEffect` damage + guaranteed Stagger stun.
fn firearm_bash_update(s: &mut State, dt: f64, pl: &Handle, wpn: &Handle) {
    if dt <= 0.0 || dt > 0.1 || paused() || super::holster::holster_intent_active(0.35) {
        return;
    }
    let Some(key) = entity_hash(wpn) else { return };
    let Ok(wp4) = m::<V4>(wpn, "GetWorldPosition", &[]) else { return };
    let Ok(wq4) = m::<V4>(wpn, "GetWorldOrientation", &[]) else { return };
    let Ok(po4) = m::<V4>(pl, "GetWorldPosition", &[]) else { return };
    let wp = v3(wp4);
    let po = v3(po4);
    let wq = super::belt::f4(wq4);
    let need_init = s.firearm_bash.as_ref().is_none_or(|b| b.key != key);
    if need_init {
        let (min_y, max_y) = super::hand_collision::weapon_parts(wpn)
            .map(|(parts, _)| {
                let lo = parts.iter().map(|b| f64::from(b[2])).fold(f64::INFINITY, f64::min);
                let hi = parts.iter().map(|b| f64::from(b[3])).fold(f64::NEG_INFINITY, f64::max);
                if lo.is_finite() && hi.is_finite() && hi > lo {
                    (lo.min(-0.06), hi.max(0.22))
                } else {
                    (-0.08, 0.25)
                }
            })
            .unwrap_or((-0.08, 0.25));
        let a = add3(wp, super::belt::qrot(wq, [0.0, min_y, 0.01]));
        let b = add3(wp, super::belt::qrot(wq, [0.0, max_y, 0.02]));
        s.firearm_bash = Some(FirearmBash {
            key,
            min_y,
            max_y,
            prev_a: a,
            prev_b: b,
            history: vec![(0.0, sub(a, po), sub(b, po))],
            mute_until: 0.45,
            armed: true,
            quiet_since: None,
            last_dir: None,
            last_hit_npc: std::collections::HashMap::new(),
            clock: 0.0,
        });
        return;
    }
    let Some(b) = s.firearm_bash.as_mut() else { return };
    b.clock += dt;
    let cur_a = add3(wp, super::belt::qrot(wq, [0.0, b.min_y, 0.01]));
    let cur_b = add3(wp, super::belt::qrot(wq, [0.0, b.max_y, 0.02]));
    let rel_a = sub(cur_a, po);
    let rel_b = sub(cur_b, po);
    // Teleport / respawn guard
    if len(sub(cur_a, b.prev_a)) > 0.65 && len(sub(cur_b, b.prev_b)) > 0.65 {
        b.prev_a = cur_a;
        b.prev_b = cur_b;
        b.history.clear();
        b.history.push((b.clock, rel_a, rel_b));
        return;
    }
    b.history.push((b.clock, rel_a, rel_b));
    while b.history.len() > 2 && b.clock - b.history[0].0 > 0.09 {
        b.history.remove(0);
    }
    let (mut speed, mut vel) = (0.0f64, [0.0; 3]);
    for &(ot, oa, ob) in &b.history {
        let span = b.clock - ot;
        if span >= 0.012 && span <= 0.085 {
            let da = sub(rel_a, oa);
            let db = sub(rel_b, ob);
            let la = len(da);
            let lb = len(db);
            let (best_d, best_l) = if lb >= la { (db, lb) } else { (da, la) };
            let v = best_l / span;
            if best_l >= 0.045 && v > speed {
                speed = v;
                vel = scaled(best_d, 1.0 / span);
            }
        }
    }
    const BASH_SPEED: f64 = 2.0;
    const BASH_REARM: f64 = 0.85;
    let clock = b.clock;
    if speed < BASH_REARM {
        let q = *b.quiet_since.get_or_insert(clock);
        if clock - q >= 0.05 && clock >= b.mute_until {
            b.armed = true;
        }
    } else {
        b.quiet_since = None;
        if clock >= b.mute_until {
            if let Some(prev_dir) = b.last_dir {
                if dot(vel, prev_dir) < -0.25 * len(vel) * len(prev_dir) {
                    b.armed = true;
                }
            }
        }
    }
    b.last_hit_npc.retain(|_, &mut t| clock - t < 1.5);
    if clock >= b.mute_until && speed >= BASH_SPEED && b.armed {
        let prev_a = b.prev_a;
        let prev_b = b.prev_b;
        let hit = super::melee::sweep_npc_hit(pl, prev_a, prev_b, cur_a, cur_b, 0.045, 2.6, |id| {
            b.last_hit_npc.get(&id).is_some_and(|&t| clock - t < FIREARM_BASH_COOLDOWN)
        });
        if let Some((npc, npc_id, hit_pos, _hn, body_part, _is_leg)) = hit {
            b.armed = false;
            b.mute_until = clock + FIREARM_BASH_COOLDOWN;
            b.last_dir = Some(vel);
            b.last_hit_npc.insert(npc_id, clock);
            let two_hand = native::<bool>("GetVRTwoHandActive", &[]) == Some(true);
            let hit_hands = if two_hand {
                3
            // SAFETY: reads the active handedness flag.
            } else if unsafe { cvr_rig::vrik::weapon_arm::cvr_anim_weapon_in_left_hand() } {
                1
            } else {
                2
            };
            let ok = super::melee::firearm_impact_attack(pl, wpn, &npc, hit_pos, vel, body_part, true, false, hit_hands);
            log!(
                "[FirearmMelee] bash hit npc={npc_id} clock={clock:.3} mute_until={:.3} part={body_part} speed={speed:.2} m/s hands={hit_hands} started={ok}\n",
                b.mute_until
            );
        }
    }
    b.prev_a = cur_a;
    b.prev_b = cur_b;
}

fn add3(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// The mod's combatFrame after the weapon frame, every frame.
pub(in crate::mechanics) fn tick(dt: f32) {
    let mut guard = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let s = guard.get_or_insert_with(|| State {
        cached_id: None,
        cached_kind: 0,
        cached_ordinary: false,
        cached_fists: false,
        hands: [None, None],
        previous_stamp: None,
        real_clock: 0.0,
        cyber_track_stamp: None,
        cyber_track_seq: None,
        cyber_track_clock: 0.0,
        cyber_track_last_real: 0.0,
        ordinary: None,
        ordinary_clock: 0.0,
        firearm_bash: None,
        sample_ids: 0,
        throw: None,
        errors: Vec::new(),
        reported: false,
        classified: false,
    });
    crate::blade_mesh::poll();
    super::blade::tick();
    if let Err(e) = combat_frame(s, f64::from(dt)) {
        cvr_rig::vrik::cyberware::set_fists_equipped(false);
        super::blade::pose_reset();
        if !s.errors.contains(&e) {
            log!("[CyberpunkVRPort_Weapon] cyberware combat: {e} (from Rust)\n");
            s.errors.push(e);
        }
    }
}

#[cfg(test)]
mod blade_hand_tests {
    use super::*;

    fn at(time: f64, x: f32) -> OSample {
        OSample {
            id: (time * 1000.0) as u64,
            control: [x, 0.0, 0.0, 1.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            position: [x, 0.0, 0.0, 1.0],
            tip: [x, 0.9, 0.0, 1.0],
            origin: [0.0; 3],
            relative_grip: [f64::from(x), 0.0, 0.0],
            relative_tip: [f64::from(x), 0.9, 0.0],
            stamp: (time * 1000.0) as f32,
            epoch: (time * 1000.0) as f32,
            line: None,
            time,
        }
    }
    /// A stroke is under way in the right hand.
    fn swinging() -> Ordinary {
        Ordinary {
            sample: at(5.02, 0.2),
            geometry: at(5.02, 0.2),
            history: vec![at(5.00, 0.0), at(5.02, 0.2)],
            mute: 1.0,
            armed: true,
            sound_armed: true,
            last_begin: -10.0,
            last_sound: -10.0,
            quiet: None,
            direction: Some([1.0, 0.0, 0.0]),
            strong: false,
            episode: true,
            began_on_hit: true,
            peak: 5.0,
            live_until: 5.08,
            repeat_age: 0.0,
            left: false,
            whole: None,
            arm: None,
        }
    }

    #[test]
    fn a_bat_strikes_with_its_whole_length() {
        let far = |marker: f64, boxes: Option<f64>, kind: &str| f64::from(to_the_end([1.0, 0.0, 0.0], [1.0, 0.0, marker], whole_length(boxes, kind)).1[2]);
        assert!((far(0.35, None, "Wea_TwoHandedClub") - 0.60).abs() < 1e-4, "the marker is the middle of a bat");
        assert!((far(0.35, Some(0.465), "Wea_OneHandedClub") - 0.465).abs() < 1e-4, "the measured boxes first");
        assert!((far(0.75, None, "Wea_Machete") - 0.75).abs() < 1e-4, "never shorter than the marker");
        assert!((far(0.35, None, "Wea_Sword") - 0.35).abs() < 1e-4, "nothing known: the marker");
    }

    #[test]
    fn the_hand_that_keeps_the_blade_goes_on_with_its_stroke() {
        let mut o = swinging();
        assert!(!o.follow(&at(5.03, 0.3), false, false));
        assert!(o.episode && o.history.len() == 2 && o.mute == 1.0);
    }

    #[test]
    fn a_blade_on_the_ground_makes_no_stroke_and_no_sound() {
        let mut o = swinging();
        for (i, x) in [0.4f32, 0.9, 1.4].into_iter().enumerate() {
            let now = 5.03 + i as f64 * 0.011;
            assert!(o.follow(&at(now, x), true, false), "the hand alone swings nothing");
            assert!(!o.episode && o.history.len() == 1 && o.history[0].control[0] == x);
            assert!(o.sample.control[0] == x && o.geometry.control[0] == x, "measured from where the hand is now");
        }
        assert!(o.mute > 5.05, "closing the hand on it is no stroke either");
        assert!(!o.follow(&at(5.06, 1.5), false, false), "back in the hand it is one again");
    }

    #[test]
    fn a_blade_passed_to_the_other_hand_starts_a_new_measure_there() {
        let mut o = swinging();
        assert!(o.follow(&at(5.03, -0.6), false, true), "the hands are far apart: that is not a stroke");
        assert!(!o.episode && o.history.len() == 1);
        assert!(!o.follow(&at(5.04, -0.5), false, true));
    }
}

#[cfg(test)]
mod cyber_velocity_tests {
    use super::*;

    fn mk_sample(time: f64, x: f64) -> Sample {
        Sample {
            time,
            points: vec![[x, 0.0, 0.0], [x, 0.12, 0.0]],
            control: [x as f32, 0.0, 0.0, 1.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        }
    }

    #[test]
    fn casual_swing_stays_below_pushback_threshold_even_with_subframe_polling() {
        // 3.0 m/s casual wave over 22 ms XR frames -> must NEVER cross 7.0 m/s!
        let history = vec![mk_sample(0.000, 0.0), mk_sample(0.022, 0.066), mk_sample(0.044, 0.132)];
        let (speed, sustained, _) = cyber_window_speeds(
            &history,
            0.044,
            0.0,
            &[[0.132, 0.0, 0.0], [0.132, 0.12, 0.0]],
            [0.132, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            0.10,
            0.10,
            0.035,
            true,
        );
        let peak = if sustained > 0.0 { sustained } else { speed.min(UNSUSTAINED_PEAK_CAP) };
        assert!((speed - 3.0).abs() < 0.05, "expected ~3.0 m/s, got {speed}");
        assert!((sustained - 3.0).abs() < 0.05, "expected ~3.0 m/s sustained, got {sustained}");
        assert!(peak < super::super::melee::MELEE_PUSHBACK_SPEED);
    }

    #[test]
    fn single_frame_jitter_spike_cannot_cross_pushback_threshold() {
        // Single 8 ms 6 cm jitter spike (7.5 m/s instantaneous) must be capped below 7.0 m/s.
        let history = vec![mk_sample(0.000, 0.0), mk_sample(0.008, 0.06)];
        let (speed, sustained, _) = cyber_window_speeds(
            &history,
            0.008,
            0.0,
            &[[0.06, 0.0, 0.0], [0.06, 0.12, 0.0]],
            [0.06, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            0.10,
            0.10,
            0.035,
            true,
        );
        let peak = if sustained > 0.0 { sustained } else { speed.min(UNSUSTAINED_PEAK_CAP) };
        assert_eq!(sustained, 0.0, "8 ms single-frame spike must not qualify as sustained");
        assert!(peak < super::super::melee::MELEE_PUSHBACK_SPEED, "peak={peak} must stay below 7.0 m/s");
    }

    #[test]
    fn genuine_fast_punch_exceeds_pushback_threshold() {
        // Real 8.0 m/s fast punch across 33 ms (26.4 cm travel) -> qualifies cleanly!
        let history = vec![mk_sample(0.000, 0.0), mk_sample(0.011, 0.088), mk_sample(0.022, 0.176), mk_sample(0.033, 0.264)];
        let (speed, sustained, _) = cyber_window_speeds(
            &history,
            0.033,
            0.0,
            &[[0.264, 0.0, 0.0], [0.264, 0.12, 0.0]],
            [0.264, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            0.10,
            0.10,
            0.035,
            true,
        );
        let peak = if sustained > 0.0 { sustained } else { speed.min(UNSUSTAINED_PEAK_CAP) };
        assert!((sustained - 8.0).abs() < 0.05, "expected ~8.0 m/s sustained, got {sustained}");
        assert!(peak >= super::super::melee::MELEE_PUSHBACK_SPEED);
    }

    #[test]
    fn the_knuckles_and_the_wire_swing_at_the_dead() {
        let arm: Vec<V3> = (0..4).map(|i| [0.0, 0.1 * f64::from(i), 1.0]).collect();
        let back: Vec<V3> = arm.iter().map(|p| [p[0] - 0.03, p[1], p[2]]).collect();
        let punch = swings_of_the_arm(1, 0, &arm, &back, &arm, &back, 0.01);
        assert!(DEAD_ARMS.iter().all(|(t, _)| *t != "Wea_Katana"), "the blade stages follow the katana");
        assert_eq!(punch.len(), 1);
        assert_eq!((punch[0].arm, punch[0].side, punch[0].blade.1), (Arm::Fist, 0, [0.0, 0.3, 1.0]));
        assert!((punch[0].vel[0] - 3.0).abs() < 1e-3, "{:?}", punch[0].vel);
        assert!(swings_of_the_arm(1, 0, &arm, &back, &arm, &back, 0.10).is_empty(), "0.3 m/s is no blow");
        assert!(swings_of_the_arm(2, 0, &arm, &back, &arm, &back, 0.01).is_empty(), "the blade stages follow the Mantis Blades");

        let wire: Vec<V3> = (0..40).map(|i| [0.0, 0.05 * f64::from(i), 1.0]).collect();
        let back: Vec<V3> = wire.iter().map(|p| [p[0] - 0.05, p[1], p[2]]).collect();
        let swings = swings_of_the_arm(3, 1, &wire, &back, &wire, &back, 0.01);
        assert!(swings.len() <= 6, "{} lengths", swings.len());
        assert_eq!((swings[0].blade.0, swings.last().unwrap().blade.1), ([0.0, 0.0, 1.0], d3f(wire[39])), "all of it");
    }
}
