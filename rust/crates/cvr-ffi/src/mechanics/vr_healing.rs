//! Native VR shoulder healing (inhaler / syringe / Blood Pump) in Rust.
//!
//! Gesture flow (off hand, by default behind its own shoulder; written for the left hand):
//! - **Grab zone**: left hand behind the left shoulder (`Left Grip`, `shared[155]`). A subtle
//!   touch tick plays when entering the zone with a free left hand and an equipped healing item.
//! - **Blood Pump (`Cyb_HealingAbility`)**: pressing Left Grip behind the left shoulder activates
//!   the Blood Pump immediately via its direct RPG action (no prop, no trigger pull).
//! - **Inhaler (MaxDoc / `Con_Inhaler`)**: pressing Left Grip behind the left shoulder takes the
//!   equipped inhaler into the left hand (`AttachmentSlots.LeftHand` -> `WeaponLeft` fallback,
//!   `ERenderingPlane.RPl_Weapon`, 19-bone game-extracted finger pose from `pma_consumables.anims`).
//!   Held while Left Grip is held; bring to mouth/face and press Left Trigger (`shared[154]`) to
//!   heal directly without playing the vanilla FPP arm animation. Releasing Left Grip stows it.
//! - **Syringe / Injector (Bounce Back / `Con_Injector`)**: pressing Left Grip behind the left
//!   shoulder takes the equipped syringe into the left hand (`RPl_Weapon` + 19-bone grip pose).
//!   Press Left Trigger (`shared[154]`) to prime/activate (thumb-down pose, latched until jab or
//!   grip release), then jab into any part of the player's body (chest, belly, hips, right arm /
//!   forearm, thighs, shins — excluding the holding left arm and head) to heal directly.
//! - **Left-handed controls (`VRLeftHanded`)**: the same on the right hand (`shared[49]` / `[160]`,
//!   behind the right shoulder, `AttachmentSlots.RightHand`), jabbing the left arm instead of the
//!   right. Finger poses go by the right bone names (`reload_core::for_hand`), the item is mirrored
//!   as `belt_grenade.rs` mirrors its hold. Switching hands while holding stows the item.
//!
//! Settings (CONTROLS > HEALING; the defaults are the flow above):
//! - **`xr_vr_healing`** (1): 0 = no gestures, so a separate healing mod does not heal twice.
//! - **`xr_vr_healing_zone`** (0): 1 = grab at the middle of the chest instead of behind the shoulder.
//! - **`xr_vr_healing_pump_trigger`** (0): 1 = Left Grip takes hold of the Blood Pump and each Left
//!   Trigger squeeze heals; releasing Left Grip or moving the hand away lets go.
//! - **`xr_dpad_heals`** (1): 0 = D-pad up does not heal.
//! - **`xr_wheel_switch_heals`** (1): 0 = the VR wheel only switches the healing item (menu_wheel.rs).
use super::belt::{conj, f3, f4, native, player, qmul, qrot, shared, V3, Q};
use super::lobby_ink as ink;
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_rt::{self as r, cname, ev, hset, id, id16, o, sb, tdb, Id16};
use crate::script_call::{call_handle, method, Value};
use crate::script_hooks::{Call, HookFn, Kind};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

/// Per physical hand (0 left, 1 right): grip and trigger shared slots, as belt_grenade.rs.
const GRIP_SLOT: [i32; 2] = [155, 49];
const TRIGGER_SLOT: [i32; 2] = [154, 160];
const MENU_OPEN_SLOT: i32 = 81;

/// The hand that heals: the off hand, the right one with the left-handed controls.
fn off_hand() -> usize {
    usize::from(super::belt::left_handed())
}

const TRIGGER_ON: f64 = 0.60;
const TRIGGER_OFF: f64 = 0.40;

// Neck-pivot model (matches calibrated eye-to-neck pivot across standing, crouched, looking down).
const PIVOT_FWD: f64 = 0.024;
const PIVOT_UP: f64 = 0.166;

// Behind-left-shoulder grab zone relative to the neck pivot (along horizontal forward f, right r, up u).
const SHOULDER_ANCHOR_F: f64 = -0.16;
const SHOULDER_ANCHOR_R: f64 = -0.20;
const SHOULDER_ANCHOR_U: f64 = 0.02;
const SHOULDER_RADIUS: f64 = 0.26;
const SHOULDER_EXIT_HYST: f64 = 0.04;
const SHOULDER_MAX_F: f64 = 0.03; // must be at or behind the neck plane (never in front of chest/face)
const SHOULDER_MAX_R: f64 = 0.02; // must be on the left half of the body

// Middle-of-the-chest grab zone relative to the same neck pivot (fitted to chest grips standing, crouched, looking down).
const CHEST_ANCHOR_F: f64 = 0.10;
const CHEST_ANCHOR_R: f64 = -0.02;
const CHEST_ANCHOR_U: f64 = -0.135;
const CHEST_RADIUS: f64 = 0.12;
const CHEST_EXIT_HYST: f64 = 0.03;

/// A held Blood Pump lets go this far beyond the grab zone's exit radius.
const PUMP_LET_GO: f64 = 0.05;
const PUMP_COOLDOWN: f64 = 0.45;

/// The grab zone setting (`xr_vr_healing_zone`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    /// Behind the off hand's shoulder (the left; the right with the left-handed controls).
    Shoulder,
    Chest,
}

fn grab_zone() -> Zone {
    if cvr_settings::lc!(xrVrHealingZone) != 0 {
        Zone::Chest
    } else {
        Zone::Shoulder
    }
}

// Inhaler mouth / face proximity (world space, metres).
const MOUTH_BELOW_EYE: f64 = 0.09;
const MOUTH_NEAR: f64 = 0.20;
const MOUTH_EXIT_HYST: f64 = 0.03;

// Syringe body-contact thresholds (model space, metres).
const SYRINGE_PROBE_RADIUS: f64 = 0.038;
const SYRINGE_CLEAR_MARGIN: f64 = 0.045;
const SYRINGE_TIP_LOCAL: V3 = [0.095, -0.030, -0.024]; // approx needle tip in LeftHand bone frame (negated on the right)

// Head-relative torso cylinder fallback (covers chest + abdomen even when leaning/crouching).
const TORSO_CYL_F: f64 = 0.02;
const TORSO_CYL_U_TOP: f64 = -0.04;
const TORSO_CYL_U_BOT: f64 = -0.58;
const TORSO_CYL_RADIUS: f64 = 0.175;

const ATTACH_TIMEOUT: f64 = 2.0;

// Haptic event kinds (cvr-rig haptics.rs / state_globals.rs).
const HAPTIC_TOUCH: i32 = 1; // subtle belt/pouch entry tick
const HAPTIC_PRIME: i32 = 3; // light prime tap
const HAPTIC_FAIL: i32 = 11; // failure knock (played twice, FAIL_GAP apart)
const HAPTIC_SUCCESS: i32 = 14; // solid heal confirmation thump
const HAPTIC_GRAB: i32 = 20; // crisp grab click
const FAIL_GAP: f64 = 0.18;

/// Attachment slots tried in order for holding the real equipped healing item, per hand (0 left, 1 right): the
/// hand's own slot first, then its weapon slot, then the other weapon slot.
const HOLD_SLOTS: [[(&str, &str); 3]; 2] = [
    [
        ("LeftHand", "AttachmentSlots.LeftHand"),
        ("WeaponLeft", "AttachmentSlots.WeaponLeft"),
        ("WeaponRight", "AttachmentSlots.WeaponRight"),
    ],
    [
        ("RightHand", "AttachmentSlots.RightHand"),
        ("WeaponRight", "AttachmentSlots.WeaponRight"),
        ("WeaponLeft", "AttachmentSlots.WeaponLeft"),
    ],
];

// ---------------------------------------------------------------- game-extracted poses (pma_consumables.anims)

#[derive(Clone, Copy)]
struct ItemPlace {
    pos: V3,
    rot: Q,
}

impl ItemPlace {
    /// The place in hand `side`'s slot. The places below are the left hand's; behaviour-mirrored wrists have opposite
    /// local translations, and the item takes a half-turn about its own X to keep its visible orientation
    /// (q x (1, 0, 0, 0) = (w, z, -y, -x), as belt_grenade.rs's grenade hold).
    fn for_hand(self, side: usize) -> Self {
        if side != 1 {
            return self;
        }
        let [x, y, z, w] = self.rot;
        Self { pos: scale(self.pos, -1.0), rot: [w, z, -y, -x] }
    }
}

const INHALER_ITEM: ItemPlace = ItemPlace {
    pos: [0.048634, -0.002782, -0.016669],
    rot: [-0.197864, 0.704336, -0.646187, 0.217264],
};

const INJECTOR_ITEM: ItemPlace = ItemPlace {
    pos: [0.068546, -0.028195, -0.023506],
    rot: [-0.199880, -0.634371, 0.504322, -0.550709],
};

const INJECTOR_GRIP: [(&str, Q); 16] = [
    ("LeftHandIndex1", [-0.090351, 0.004373, -0.283169, 0.954795]),
    ("LeftHandIndex2", [-0.000021, -0.000021, -0.392627, 0.919698]),
    ("LeftHandIndex3", [-0.000021, -0.000187, -0.523297, 0.852150]),
    ("LeftHandMiddle1", [0.012509, 0.014182, -0.211833, 0.977123]),
    ("LeftHandMiddle2", [-0.000020, -0.000020, -0.631529, 0.775353]),
    ("LeftHandMiddle3", [-0.000021, -0.000021, -0.516673, 0.856183]),
    ("LeftHandPinky1", [0.097558, -0.063866, -0.279795, 0.952953]),
    ("LeftHandPinky2", [-0.000021, -0.000021, -0.396890, 0.917866]),
    ("LeftHandPinky3", [0.000105, -0.000021, -0.444940, 0.895561]),
    ("LeftHandRing1", [0.037957, 0.018195, -0.185104, 0.981817]),
    ("LeftHandRing2", [-0.000021, -0.000021, -0.588871, 0.808227]),
    ("LeftHandRing3", [-0.000146, -0.000230, -0.488893, 0.872344]),
    ("LeftInHandIndex", [-0.753104, -0.041387, 0.059244, -0.653920]),
    ("LeftInHandMiddle", [0.679384, 0.110116, -0.054427, 0.723429]),
    ("LeftInHandPinky", [0.594946, 0.225208, 0.046268, 0.770182]),
    ("LeftInHandRing", [0.642632, 0.169441, -0.050607, 0.745488]),
];

const INJECTOR_THUMB_UP: [(&str, Q); 3] = [
    ("LeftHandThumb1", [-0.036086, 0.021678, 0.043298, 0.998175]),
    ("LeftHandThumb2", [-0.000022, -0.000022, 0.066640, 0.997777]),
    ("LeftInHandThumb", [-0.925278, 0.328901, 0.104742, 0.157206]),
];

const INJECTOR_THUMB_DOWN: [(&str, Q); 3] = [
    ("LeftHandThumb1", [-0.038036, 0.019827, -0.005458, 0.999065]),
    ("LeftHandThumb2", [-0.000021, -0.000021, -0.512872, 0.858465]),
    ("LeftInHandThumb", [-0.925295, 0.328862, 0.104723, 0.157201]),
];

const INHALER_GRIP: [(&str, Q); 16] = [
    ("LeftHandIndex1", [0.119706, -0.023570, -0.654665, 0.746009]),
    ("LeftHandIndex2", [-0.000021, -0.000021, -0.372705, 0.927950]),
    ("LeftHandIndex3", [0.054653, -0.100092, -0.576641, 0.808999]),
    ("LeftHandMiddle1", [0.127855, 0.103617, -0.624074, 0.763838]),
    ("LeftHandMiddle2", [-0.000021, -0.000021, -0.543814, 0.839206]),
    ("LeftHandMiddle3", [-0.006354, -0.057903, -0.454272, 0.888956]),
    ("LeftHandPinky1", [0.066219, 0.115063, -0.736411, 0.663381]),
    ("LeftHandPinky2", [-0.000021, -0.000021, -0.376496, 0.926418]),
    ("LeftHandPinky3", [0.040258, -0.053799, -0.227385, 0.971484]),
    ("LeftHandRing1", [0.059468, 0.070572, -0.682133, 0.725381]),
    ("LeftHandRing2", [-0.000021, -0.000021, -0.410637, 0.911799]),
    ("LeftHandRing3", [-0.067665, -0.109698, -0.492841, 0.860520]),
    ("LeftInHandIndex", [-0.659848, 0.131648, 0.007708, -0.739737]),
    ("LeftInHandMiddle", [0.634389, -0.116477, -0.004520, 0.764175]),
    ("LeftInHandPinky", [0.660557, -0.112181, 0.093119, 0.736484]),
    ("LeftInHandRing", [0.712321, -0.154718, 0.023149, 0.684197]),
];

const INHALER_THUMB_UP: [(&str, Q); 3] = [
    ("LeftHandThumb1", [0.085743, -0.007386, -0.219020, 0.971918]),
    ("LeftHandThumb2", [-0.000022, -0.000022, 0.134624, 0.990897]),
    ("LeftInHandThumb", [-0.830824, 0.478814, 0.105643, -0.263263]),
];

const INHALER_THUMB_DOWN: [(&str, Q); 3] = [
    ("LeftHandThumb1", [0.129935, 0.014456, -0.254168, 0.958283]),
    ("LeftHandThumb2", [-0.000021, -0.000021, -0.562145, 0.827039]),
    ("LeftInHandThumb", [-0.849882, 0.445878, 0.156263, -0.233401]),
];

// Body bone capsules for syringe jabbing (matching hand_collision/capsules.json, excluding left arm & head).
#[derive(Clone, Copy)]
struct BodyCapDef {
    name: &'static str,
    bone: i32,
    r: f64,
    half: f64,
    c: V3,
}

const BODY_CAPS: [BodyCapDef; 14] = [
    BodyCapDef { name: "pelvis_l", bone: 2, r: 0.12, half: 0.0892, c: [0.0892, -0.04, -0.029] },
    BodyCapDef { name: "pelvis_r", bone: 2, r: 0.12, half: 0.0892, c: [0.0892, -0.04, 0.029] },
    BodyCapDef { name: "belly_l", bone: 7, r: 0.113, half: 0.0469, c: [0.0469, -0.04, -0.03] },
    BodyCapDef { name: "belly_r", bone: 7, r: 0.113, half: 0.0469, c: [0.0469, -0.04, 0.03] },
    BodyCapDef { name: "chest_l", bone: 10, r: 0.117, half: 0.0592, c: [0.0592, -0.044, -0.065] },
    BodyCapDef { name: "chest_r", bone: 10, r: 0.117, half: 0.0592, c: [0.0592, -0.044, 0.05] },
    BodyCapDef { name: "upper_l", bone: 13, r: 0.126, half: 0.0795, c: [0.0795, -0.041, -0.038] },
    BodyCapDef { name: "upper_r", bone: 13, r: 0.126, half: 0.0795, c: [0.0795, -0.041, 0.06] },
    BodyCapDef { name: "neck", bone: 16, r: 0.07, half: 0.0741, c: [0.0741, 0.0, 0.0] },
    BodyCapDef { name: "arm_r", bone: 18, r: 0.07, half: 0.0752, c: [-0.1452, 0.0, 0.0] },
    BodyCapDef { name: "forearm_r", bone: 21, r: 0.052, half: 0.0916, c: [-0.1376, -0.007, -0.003] },
    BodyCapDef { name: "thigh_l", bone: 5, r: 0.092, half: 0.1325, c: [0.2215, 0.01, -0.004] },
    BodyCapDef { name: "thigh_r", bone: 6, r: 0.092, half: 0.1325, c: [-0.2215, 0.01, 0.004] },
    BodyCapDef { name: "shin_l", bone: 8, r: 0.065, half: 0.1525, c: [0.2125, 0.0, 0.0] },
];
const EXTRA_SHIN_R: BodyCapDef = BodyCapDef { name: "shin_r", bone: 9, r: 0.065, half: 0.1525, c: [-0.2125, 0.0, 0.0] };
/// The left arm (the right one's capsules mirrored), jabbed by the right hand instead of its own arm.
const LEFT_ARM_CAPS: [BodyCapDef; 2] = [
    BodyCapDef { name: "arm_l", bone: 17, r: 0.07, half: 0.0752, c: [0.1452, 0.0, 0.0] },
    BodyCapDef { name: "forearm_l", bone: 20, r: 0.052, half: 0.0916, c: [0.1376, 0.007, 0.003] },
];
const HAND_BONE: [i32; 2] = [23, 24];

/// The capsules a syringe held in hand `side` may jab: never the arm that holds it.
fn jab_caps(side: usize) -> impl Iterator<Item = &'static BodyCapDef> {
    let left_arm: &'static [BodyCapDef] = if side == 1 { &LEFT_ARM_CAPS } else { &[] };
    BODY_CAPS
        .iter()
        .chain(std::iter::once(&EXTRA_SHIN_R))
        .filter(move |cap| side != 1 || !matches!(cap.bone, 18 | 21))
        .chain(left_arm)
}

// ---------------------------------------------------------------- pure math helpers

#[inline]
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
fn len(a: V3) -> f64 {
    dot(a, a).sqrt()
}
#[inline]
fn norm(a: V3) -> Option<V3> {
    let l = len(a);
    (l > 1e-6).then(|| scale(a, 1.0 / l))
}
/// Shortest distance from point `p` to line segment `a..=b`.
fn point_segment_dist(p: V3, a: V3, b: V3) -> f64 {
    let ab = sub(b, a);
    let len2 = dot(ab, ab);
    if len2 <= 1e-12 {
        return len(sub(p, a));
    }
    let t = (dot(sub(p, a), ab) / len2).clamp(0.0, 1.0);
    len(sub(p, add(a, scale(ab, t))))
}

/// Model-space head frame anchored at the eyes, with neck pivot derived from head pitch.
#[derive(Clone, Copy, Debug)]
struct HeadFrame {
    pivot: V3,
    f: V3, // horizontal forward
    r: V3, // horizontal right
    u: V3, // vertical up
}

impl HeadFrame {
    fn from_parts(eye_m: V3, f: V3, r: V3, u: V3, pitch_rad: f64) -> Self {
        let ef = PIVOT_FWD * pitch_rad.cos() - PIVOT_UP * pitch_rad.sin();
        let eu = PIVOT_FWD * pitch_rad.sin() + PIVOT_UP * pitch_rad.cos();
        let pivot = sub(sub(eye_m, scale(f, ef)), scale(u, eu));
        Self { pivot, f, r, u }
    }

    fn rel_pivot(&self, p: V3) -> (f64, f64, f64) {
        let d = sub(p, self.pivot);
        (dot(d, self.f), dot(d, self.r), dot(d, self.u))
    }

    fn shoulder_anchor(&self) -> V3 {
        add(
            add(add(self.pivot, scale(self.f, SHOULDER_ANCHOR_F)), scale(self.r, SHOULDER_ANCHOR_R)),
            scale(self.u, SHOULDER_ANCHOR_U),
        )
    }

    /// Distance from model-space point `p` to the behind-left-shoulder grab zone and whether it is inside.
    fn in_left_shoulder_zone(&self, p: V3, radius: f64) -> (bool, f64) {
        let (rf, rr, _ru) = self.rel_pivot(p);
        let d = len(sub(p, self.shoulder_anchor()));
        let inside = d <= radius && rf <= SHOULDER_MAX_F && rr <= SHOULDER_MAX_R;
        (inside, d)
    }

    /// The shoulder grab zone of hand `side` (0 left, 1 right): for the right hand, the left zone mirrored across the
    /// body's middle -- the point reflected over the plane through the pivot normal to `r`, then tested as the left.
    fn in_shoulder_zone(&self, p: V3, radius: f64, side: usize) -> (bool, f64) {
        self.in_left_shoulder_zone(self.mirror_for(p, side), radius)
    }

    /// Point `p` as the left hand's zones see it: unchanged for the left hand (0); for the right (1), reflected over
    /// the plane through the pivot normal to `r` (the body's middle).
    fn mirror_for(&self, p: V3, side: usize) -> V3 {
        if side == 1 {
            let across = dot(sub(p, self.pivot), self.r);
            sub(p, scale(self.r, 2.0 * across))
        } else {
            p
        }
    }

    fn chest_anchor(&self) -> V3 {
        add(
            add(add(self.pivot, scale(self.f, CHEST_ANCHOR_F)), scale(self.r, CHEST_ANCHOR_R)),
            scale(self.u, CHEST_ANCHOR_U),
        )
    }

    /// Distance from model-space point `p` to the middle-of-the-chest grab point of hand `side` and whether it is
    /// within `radius` (the point's 2 cm sideways offset towards that hand: mirrored for the right hand).
    fn in_chest_zone(&self, p: V3, radius: f64, side: usize) -> (bool, f64) {
        let d = len(sub(self.mirror_for(p, side), self.chest_anchor()));
        (d <= radius, d)
    }

    /// The chosen grab zone of hand `side`, its radius widened by `extra` (hysteresis, a held Blood Pump's let-go
    /// margin).
    fn in_grab_zone(&self, zone: Zone, p: V3, extra: f64, side: usize) -> (bool, f64) {
        match zone {
            Zone::Shoulder => self.in_shoulder_zone(p, SHOULDER_RADIUS + extra, side),
            Zone::Chest => self.in_chest_zone(p, CHEST_RADIUS + extra, side),
        }
    }

    /// Signed clearance from point `p` to the head-derived torso cylinder (<= 0 means touching/inside).
    fn torso_cylinder_clearance(&self, p: V3, probe_r: f64) -> f64 {
        let (rf, rr, ru) = self.rel_pivot(p);
        let u_clamped = ru.clamp(TORSO_CYL_U_BOT, TORSO_CYL_U_TOP);
        let df = rf - TORSO_CYL_F;
        let radial = (df * df + rr * rr).sqrt();
        let dr = (radial - TORSO_CYL_RADIUS).max(0.0);
        let du = (ru - u_clamped).abs();
        (dr * dr + du * du).sqrt() - probe_r
    }
}

/// Evaluate a bone capsule (`pos`, `rot`) against a probe point `p`, returning signed clearance (<= 0 means hit).
fn bone_capsule_clearance(p: V3, bone_pos: V3, bone_rot: Q, cap: &BodyCapDef, probe_r: f64) -> f64 {
    let axis = qrot(bone_rot, [1.0, 0.0, 0.0]);
    let center = add(bone_pos, qrot(bone_rot, cap.c));
    let a = sub(center, scale(axis, cap.half));
    let b = add(center, scale(axis, cap.half));
    point_segment_dist(p, a, b) - (cap.r + probe_r)
}

// ---------------------------------------------------------------- types & state

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HealKind {
    None,
    Inhaler,
    Injector,
    BloodPump,
}

impl HealKind {
    fn as_str(self) -> &'static str {
        match self {
            HealKind::None => "none",
            HealKind::Inhaler => "inhaler",
            HealKind::Injector => "injector",
            HealKind::BloodPump => "blood_pump",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Holding,
}

struct State {
    time: f64,
    phase: Phase,
    kind: HealKind,
    /// The healing hand (0 left, 1 right): the off hand, chosen while idle and kept while holding.
    side: usize,
    slot_name: Option<&'static str>,
    slot_tdb: Option<&'static str>,
    present: bool,
    waited: f64,
    grip: bool,
    trigger: bool,
    primed: bool,
    /// Syringe anti-self-jab: if armed while already touching the body, require pulling clear first.
    need_clear: bool,
    /// Hysteresis flag for subtle shoulder-zone entry haptic (the chosen grab zone's: the chest has no haptic).
    in_shoulder: bool,
    /// Last finger pose applied: (kind, pressed).
    pose_applied: Option<(HealKind, bool)>,
    /// Active trigger-block writer ("SetVRLeftTriggerBlock" or "SetVRTriggerMode").
    trigger_writer: Option<&'static str>,
    /// Pending second knock of a failure double-knock haptic.
    fail_knock_at: Option<f64>,
    /// Cooldown preventing Blood Pump double-fire if grip flickers.
    pump_cooldown_until: f64,
    /// Telemetry counters for diagnostics / dev console.
    heals_ok: u32,
    heals_refused: u32,
    last_hit_part: &'static str,
}

impl Default for State {
    fn default() -> Self {
        Self {
            time: 0.0,
            phase: Phase::Idle,
            kind: HealKind::None,
            side: 0,
            slot_name: None,
            slot_tdb: None,
            present: false,
            waited: 0.0,
            grip: false,
            trigger: false,
            primed: false,
            need_clear: false,
            in_shoulder: false,
            pose_applied: None,
            trigger_writer: None,
            fail_knock_at: None,
            pump_cooldown_until: 0.0,
            heals_ok: 0,
            heals_refused: 0,
            last_hit_part: "none",
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The hand holding an inhaler or syringe (0 left, 1 right), -1 for none.
static HOLDING: AtomicI32 = AtomicI32::new(-1);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// True while `vr_healing` is actively holding an inhaler, syringe or Blood Pump in `side` (0 = Left, 1 = Right).
pub(super) fn holding_hand(side: usize) -> bool {
    HOLDING.load(Ordering::Acquire) == side as i32
}

// ---------------------------------------------------------------- engine / RTTI helpers

fn to_model(w: V3) -> Option<V3> {
    let v = [w[0] as f32, w[1] as f32, w[2] as f32, 1.0];
    let p = native::<[f32; 4]>("VRWorldToModel", &[Value::Ptr(v.as_ptr().cast())])?;
    (p[3] >= 0.5).then(|| f3(p))
}

fn head_frame() -> Option<HeadFrame> {
    let vp = native::<[f32; 4]>("VRViewWorldPos", &[])?;
    if vp[3] < 0.5 {
        return None;
    }
    let vq = native::<[f32; 4]>("VRViewWorldRot", &[])?;
    let eye_w = f3(vp);
    let q = f4(vq);
    let fwd_w = qrot(q, [0.0, 1.0, 0.0]);
    let f_flat = norm([fwd_w[0], fwd_w[1], 0.0])?;
    let r_flat = [f_flat[1], -f_flat[0], 0.0];
    let o_m = to_model(eye_w)?;
    let of_m = to_model(add(eye_w, f_flat))?;
    let or_m = to_model(add(eye_w, r_flat))?;
    let ou_m = to_model(add(eye_w, [0.0, 0.0, 1.0]))?;
    let f_m = norm(sub(of_m, o_m))?;
    let r_m = norm(sub(or_m, o_m))?;
    let u_m = norm(sub(ou_m, o_m))?;
    let pitch = fwd_w[2].clamp(-1.0, 1.0).asin();
    Some(HeadFrame::from_parts(o_m, f_m, r_m, u_m, pitch))
}

fn palm_model(side: usize) -> Option<V3> {
    let p = native::<[f32; 4]>("VRPalmModelPos", &[Value::Int32(side as i32)])?;
    (p[3] >= 0.5).then(|| f3(p))
}

fn palm_world(side: usize) -> Option<V3> {
    let p = native::<[f32; 4]>("VRPalmWorldPos", &[Value::Int32(side as i32)])?;
    (p[3] >= 0.5).then(|| f3(p))
}

fn mouth_world() -> Option<V3> {
    if let Some(p) = native::<[f32; 4]>("VRSmokeMouthWorldPos", &[]) {
        if p[3] >= 0.5 {
            return Some(f3(p));
        }
    }
    let vp = native::<[f32; 4]>("VRViewWorldPos", &[])?;
    (vp[3] >= 0.5).then(|| [f64::from(vp[0]), f64::from(vp[1]), f64::from(vp[2]) - MOUTH_BELOW_EYE])
}

fn bone_pose(idx: i32) -> Option<(V3, Q)> {
    let p = native::<[f32; 4]>("VRBoneModelPos", &[Value::Int32(idx)])?;
    if p[3] < 0.5 {
        return None;
    }
    let q = native::<[f32; 4]>("VRBoneModelRot", &[Value::Int32(idx)])?;
    Some((f3(p), f4(q)))
}

fn body_bone_pos(slot: i32) -> Option<V3> {
    let p = native::<[f32; 4]>("VRBodyBonePos", &[Value::Int32(slot)])?;
    (p[3] >= 0.5).then(|| f3(p))
}

/// Probe syringe tip + palm of hand `side` against the body capsules other than that arm's (and head-derived torso
/// cylinder). Returns `(min_clearance_m, closest_part_name)` where `clearance <= 0.0` means contact.
fn syringe_body_clearance(frame: Option<&HeadFrame>, side: usize) -> Option<(f64, &'static str)> {
    let palm = palm_model(side)?;
    let tip_local = if side == 1 { scale(SYRINGE_TIP_LOCAL, -1.0) } else { SYRINGE_TIP_LOCAL };
    let tip = bone_pose(HAND_BONE[side.min(1)])
        .map(|(bp, bq)| add(bp, qrot(bq, tip_local)))
        .unwrap_or(palm);
    let probes = [palm, tip];

    let mut best = f64::INFINITY;
    let mut part = "none";

    // 1. Live solved FK capsules (torso, hips, neck, the other arm/forearm, thighs, shins).
    let mut any_fk = false;
    for cap in jab_caps(side) {
        let Some((bp, bq)) = bone_pose(cap.bone) else { continue };
        any_fk = true;
        for &pr in &probes {
            let c = bone_capsule_clearance(pr, bp, bq, cap, SYRINGE_PROBE_RADIUS);
            if c < best {
                best = c;
                part = cap.name;
            }
        }
    }

    // 2. Fallback to VRBodyBonePos segments (hips/spine/chest/neck/legs) if FK snapshot is absent.
    if !any_fk {
        let segs: [(i32, i32, f64, &str); 6] = [
            (0, 1, 0.13, "hips_spine"),
            (1, 2, 0.14, "spine_chest"),
            (2, 3, 0.11, "chest_neck"),
            (5, 6, 0.095, "thigh_l"),
            (8, 9, 0.095, "thigh_r"),
            (6, 7, 0.07, "shin_l"),
        ];
        for (a_i, b_i, rad, name) in segs {
            if let (Some(a), Some(b)) = (body_bone_pos(a_i), body_bone_pos(b_i)) {
                for &pr in &probes {
                    let c = point_segment_dist(pr, a, b) - (rad + SYRINGE_PROBE_RADIUS);
                    if c < best {
                        best = c;
                        part = name;
                    }
                }
            }
        }
    }

    // 3. Head-derived torso cylinder (reliable across standing, crouching, and looking down).
    if let Some(hf) = frame {
        for &pr in &probes {
            let c = hf.torso_cylinder_clearance(pr, SYRINGE_PROBE_RADIUS);
            if c < best {
                best = c;
                part = "torso";
            }
        }
    }

    best.is_finite().then_some((best, part))
}

fn haptic(kind: i32, side: usize) {
    // VRHapticEvent(kind, hands): 1 = left, 2 = right.
    native::<()>("VRHapticEvent", &[Value::Int32(kind), Value::Int32(if side == 1 { 2 } else { 1 })]);
}

fn play_fail_buzz(s: &mut State) {
    haptic(HAPTIC_FAIL, s.side);
    s.fail_knock_at = Some(s.time + FAIL_GAP);
}

fn set_trigger_block(s: &mut State, on: bool) {
    let writer = on.then(|| {
        // The primary hand's trigger is SetVRTriggerMode's, the other hand's SetVRLeftTriggerBlock's (as
        // belt_grenade.rs): the primary is the left hand (0) in left-handed mode, else the right (1).
        let primary = usize::from(!super::belt::left_handed());
        if s.side == primary {
            "SetVRTriggerMode"
        } else {
            "SetVRLeftTriggerBlock"
        }
    });
    if let Some(old) = s.trigger_writer.filter(|w| Some(*w) != writer) {
        native::<()>(old, &[Value::Int32(0)]);
    }
    s.trigger_writer = writer;
    if let Some(w) = writer {
        native::<()>(w, &[Value::Int32(1)]);
    }
}

fn claim_hand(side: usize, on: bool) {
    if on {
        native::<()>("SetVRReloadOwnedHand", &[Value::Int32(side as i32)]);
    } else if (shared(162) - side as f32).abs() < 0.25 {
        native::<()>("SetVRReloadOwnedHand", &[Value::Int32(-1)]);
    }
}

fn apply_finger_pose(s: &mut State, kind: HealKind, pressed: bool) {
    let (grip, thumb): (&[(&str, Q)], &[(&str, Q)]) = match (kind, pressed) {
        (HealKind::Inhaler, false) => (&INHALER_GRIP, &INHALER_THUMB_UP),
        (HealKind::Inhaler, true) => (&INHALER_GRIP, &INHALER_THUMB_DOWN),
        (HealKind::Injector, false) => (&INJECTOR_GRIP, &INJECTOR_THUMB_UP),
        (HealKind::Injector, true) => (&INJECTOR_GRIP, &INJECTOR_THUMB_DOWN),
        _ => return,
    };
    let hand = s.side as i32;
    if s.pose_applied != Some((kind, pressed)) {
        native::<i32>("VRReloadFingerClear", &[Value::Int32(hand)]);
        for &(name, q) in grip.iter().chain(thumb.iter()) {
            // The poses are the left hand's; the right hand takes the same rotations under its own bone names.
            let bone = super::belt::tdb_str(&super::reload_core::for_hand(s.side, name));
            native::<i32>(
                "VRReloadFingerSet",
                &[
                    Value::Int32(hand),
                    bone.value(),
                    Value::Float(q[0] as f32),
                    Value::Float(q[1] as f32),
                    Value::Float(q[2] as f32),
                    Value::Float(q[3] as f32),
                ],
            );
        }
        s.pose_applied = Some((kind, pressed));
    }
    native::<i32>("VRReloadFingerBlend", &[Value::Int32(hand), Value::Float(1.0)]);
    native::<i32>("VRReloadFingerApply", &[Value::Int32(hand), Value::Int32(1)]);
}

fn release_finger_pose(s: &mut State) {
    if s.pose_applied.take().is_some() {
        native::<i32>("VRReloadFingerApply", &[Value::Int32(s.side as i32), Value::Int32(0)]);
        native::<i32>("VRReloadFingerClear", &[Value::Int32(s.side as i32)]);
    }
}

// ---------------------------------------------------------------- game RTTI: equipped item, checks, slot, direct heal

fn equipment_player_data(pl: &Handle) -> Handle {
    let sc = super::game_system("GetScriptableSystemsContainer");
    if sc.is_null() {
        return Handle::null();
    }
    let es = o(&sc, "Get", &[A::Name(cname("EquipmentSystem"))]);
    if es.is_null() {
        return Handle::null();
    }
    o(&es, "GetPlayerData", &[A::H(pl)])
}

fn active_consumable(pl: &Handle) -> Option<(Id16, HealKind)> {
    let pd = equipment_player_data(pl);
    if pd.is_null() {
        return None;
    }
    let item = id16(&pd, "GetActiveConsumable", &[]);
    if !sb("ItemID", "IsValid", &[item.a()]) {
        return None;
    }
    let kind = classify_item(&item);
    Some((item, kind))
}

fn classify_item(item: &Id16) -> HealKind {
    let ty = rt::static_num("RPGManager", "GetItemType", &[item.a()]);
    if let Some(v) = ty {
        let pump = ev("gamedataItemType", "Cyb_HealingAbility");
        let inhaler = ev("gamedataItemType", "Con_Inhaler");
        let injector = ev("gamedataItemType", "Con_Injector");
        if (v - pump).abs() < 0.5 {
            return HealKind::BloodPump;
        }
        if (v - inhaler).abs() < 0.5 {
            return HealKind::Inhaler;
        }
        if (v - injector).abs() < 0.5 {
            return HealKind::Injector;
        }
    }
    // Fallback by TweakDB record name (matches BloodPump cyberware or FirstAidWhiff / BonesMcCoy).
    let name = super::belt::record_name(item.tdbid()).unwrap_or_default();
    if name.contains("BloodPump") {
        HealKind::BloodPump
    } else if name.contains("FirstAidWhiff") || name.contains("Inhaler") {
        HealKind::Inhaler
    } else if name.contains("BonesMcCoy") || name.contains("Injector") {
        HealKind::Injector
    } else {
        HealKind::None
    }
}

fn in_vehicle() -> bool {
    shared(31) > 0.5
}

fn is_bare_hand_item(item: &Handle) -> bool {
    let name = super::belt::record_name(id16(item, "GetItemID", &[]).tdbid()).unwrap_or_default();
    name.is_empty()
        || name.contains("w_melee_004__fists")
        || name.contains("StrongArms")
        || name.contains("MantisBlades")
        || name.contains("NanoWires")
        || name.contains("ProjectileLauncher")
        || name.contains("BareHands")
}

/// True when hand `side` (the off hand) is currently free to reach its grab zone and grab a heal.
fn hand_free(pl: &Handle, side: usize) -> bool {
    if shared(162) >= -0.5 {
        return false;
    }
    if cvr_rig::vrik::reach::hand_holds(side as i32) {
        return false;
    }
    if super::hand_collision::holding(side) {
        return false;
    }
    if super::holster::grip_consumed(side) {
        return false;
    }
    if super::smoke::hand_owns_grip(pl, side == 0) {
        return false;
    }
    if super::reload::mag_held_by(side) {
        return false;
    }
    if super::blade_protocol::blade_blocks_heal(side) {
        return false;
    }
    let ts = super::game_system("GetTransactionSystem");
    if !ts.is_null() {
        // The hand's own weapon slot: left-handed mode puts a lone weapon in the game's left hand (left_handed.rs),
        // so the game's sides are the physical ones.
        let wl = tdb(if side == 1 { "AttachmentSlots.WeaponRight" } else { "AttachmentSlots.WeaponLeft" });
        // SAFETY: TransactionSystem.GetItemInSlot(object, TweakDBID).
        if let Some(item) = unsafe { call_handle(ts.instance, "GetItemInSlot", &[Value::Handle(pl), Value::U64(wl)]) } {
            if !item.is_null() && !is_bare_hand_item(&item) {
                return false;
            }
        }
    }
    true
}

/// Mirror the game's heal-refusal checks: returns `Some(reason)` if a heal would be refused right now.
fn refuse_reason(pl: &Handle) -> Option<&'static str> {
    let charges = rt::num(pl, "GetHealingItemCharges", &[])?;
    if charges <= 0.0 {
        return Some("no charges");
    }
    let up = ev("EHotkey", "DPAD_UP");
    if r::static_gi("PlayerGameplayRestrictions", "IsHotkeyRestricted", &[A::N(up)]).is_some_and(|o| Val::of(&o).bool()) {
        return Some("hotkey restricted");
    }
    if let Ok(eid) = unsafe { method::<u64>(pl.instance, "GetEntityID", &[]) }.ok_or(()) {
        if let Ok(def) = super::boards::cached_definition("PlayerStateMachine") {
            if let Ok(bb) = super::boards::local_board(eid, &def) {
                if !bb.is_null() {
                    if let Ok(f) = super::boards::cached_field("PlayerStateMachine", "HighLevel") {
                        let hi = rt::num(&bb, "GetInt", &[A::P(f)]).unwrap_or(0.0) as i32;
                        if (3..=5).contains(&hi) {
                            return Some("high-level state");
                        }
                    }
                    if let Ok(f) = super::boards::cached_field("PlayerStateMachine", "Carrying") {
                        if rt::num(&bb, "GetBool", &[A::P(f)]).unwrap_or(0.0) != 0.0 {
                            return Some("carrying body");
                        }
                    }
                    if let Ok(f) = super::boards::cached_field("PlayerStateMachine", "Vision") {
                        if rt::num(&bb, "GetInt", &[A::P(f)]).unwrap_or(0.0) as i32 == 1 {
                            return Some("scanner active");
                        }
                    }
                }
            }
        }
    }
    None
}

fn increment_started_healing_perk() {
    let Ok(def) = super::boards::cached_definition("PlayerPerkData") else { return };
    let Ok(bb) = super::boards::system_board(&def) else { return };
    if bb.is_null() {
        return;
    }
    let Ok(fid) = super::boards::cached_field("PlayerPerkData", "StartedUsingHealingItemOrCyberware") else { return };
    let cur = rt::num(&bb, "GetUint", &[A::P(fid)]).unwrap_or(0.0);
    rt::call(&bb, "SetUint", &[A::P(fid), A::N(cur + 1.0), A::B(true)]);
}

/// Route B direct heal (no vanilla Consumable state / arm animation, matches `UseConsumableEffector`).
fn heal_direct(pl: &Handle) -> bool {
    let Some((item, kind)) = active_consumable(pl) else { return false };
    let is_pump = kind == HealKind::BloodPump;
    let tid = item.tdbid();

    if tid == tdb("Items.Old_Inhaler") || tid == tdb("Items.Old_Injector") {
        increment_started_healing_perk();
        rt::static_call("ItemActionsHelper", "ConsumeItem", &[A::H(pl), item.a(), A::B(false)]);
    } else {
        let record = if is_pump {
            rt::static_obj("ItemActionsHelper", "GetUseAction", &[item.a()])
        } else {
            rt::static_obj("ItemActionsHelper", "GetUseHealChargeAction", &[item.a()])
        };
        if record.is_null() {
            log!("[VRHeal] heal_direct: no action record for kind={}\n", kind.as_str());
            return false;
        }
        let item_data = r::static_gi("RPGManager", "GetItemData", &[A::H(pl), item.a()])
            .map(|o| Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        if item_data.is_null() {
            log!("[VRHeal] heal_direct: GetItemData returned null\n");
            return false;
        }
        let rec_id = id(&record, "GetID", &[]);
        let action = r::static_gi(
            "ItemActionsHelper",
            "SetupItemAction",
            &[A::H(pl), A::H(&item_data), A::Name(rec_id), A::B(true)],
        )
        .map(|o| Val::of(&o).handle())
        .unwrap_or_else(Handle::null);
        if action.is_null() {
            log!("[VRHeal] heal_direct: SetupItemAction returned null\n");
            return false;
        }
        let possible = rt::call(&action, "IsPossible", &[A::H(pl), A::H(&record), A::D])
            .is_some_and(|o| Val::of(&o).bool());
        if !possible {
            log!("[VRHeal] heal_direct: action.IsPossible returned false\n");
            return false;
        }
        if !is_pump {
            increment_started_healing_perk();
        }
        let g = rt::game();
        rt::call(&action, "ProcessRPGAction", &[A::P((&g as *const crate::script_call::GameInstance).cast())]);
    }

    // Notify HUD so the heal slot flashes / updates cleanly.
    let evd = ink::new("DPADActionPerformed");
    hset(&evd, "action", ev("EHotkey", "DPAD_UP"));
    hset(&evd, "successful", 1.0);
    rt::call(&super::game_system("GetUISystem"), "QueueEvent", &[A::H(&evd)]);
    true
}

fn trigger_heal(s: &mut State, pl: &Handle, what: &str) -> bool {
    if let Some(reason) = refuse_reason(pl) {
        s.heals_refused += 1;
        play_fail_buzz(s);
        log!("[VRHeal] {what} refused: {reason}\n");
        return false;
    }
    if heal_direct(pl) {
        s.heals_ok += 1;
        s.fail_knock_at = None;
        haptic(HAPTIC_SUCCESS, s.side);
        log!("[VRHeal] {what} healed (route B, ok={})\n", s.heals_ok);
        true
    } else {
        s.heals_refused += 1;
        play_fail_buzz(s);
        log!("[VRHeal] {what} action failed\n");
        false
    }
}

// ---------------------------------------------------------------- slot attachment & placement

fn attach_held_item(pl: &Handle, item: &Id16, side: usize) -> Option<(&'static str, &'static str)> {
    let ts = super::game_system("GetTransactionSystem");
    if ts.is_null() {
        return None;
    }
    if !r::b(&ts, "HasItem", &[A::H(pl), item.a()]) {
        return None;
    }
    let plane = ev("ERenderingPlane", "RPl_Weapon");
    let null = Handle::null();
    for &(slot_name, slot_tdb) in &HOLD_SLOTS[side.min(1)] {
        let tid = tdb(slot_tdb);
        let occ = rt::obj(&ts, "GetItemInSlot", &[A::H(pl), A::Name(tid)]);
        if !occ.is_null() {
            continue;
        }
        let ok = r::b(
            &ts,
            "AddItemToSlot",
            &[
                A::H(pl),
                A::Name(tid),
                item.a(),
                A::B(true),
                A::H(&null),
                A::N(plane),
                A::B(false),
                A::B(true),
            ],
        );
        if ok {
            return Some((slot_name, slot_tdb));
        }
    }
    None
}

fn detach_held_item(pl: &Handle, slot_tdb: &str) {
    let ts = super::game_system("GetTransactionSystem");
    if ts.is_null() || pl.is_null() {
        return;
    }
    rt::call(&ts, "RemoveItemFromSlot", &[A::H(pl), A::Name(tdb(slot_tdb)), A::B(false)]);
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct WorldTransform {
    pos: [i32; 3],
    _pad: i32,
    ori: [f32; 4],
}

fn slot_world_transform(pl: &Handle, slot_name: &str) -> Option<(V3, Q)> {
    let comp = unsafe { call_handle(pl.instance, "FindComponentByName", &[Value::U64(CName::hashed("ItemAttachmentSlots").0)]) }?;
    if comp.is_null() {
        return None;
    }
    let mut wt = WorldTransform::default();
    let ok = unsafe {
        method::<bool>(
            comp.instance,
            "GetSlotTransform",
            &[Value::U64(CName::hashed(slot_name).0), Value::Out((&mut wt as *mut WorldTransform).cast())],
        )
    };
    if ok != Some(true) {
        return None;
    }
    // WorldPosition stores fixed-point 1/131072 m per LSB (same convention as holster.rs / belt.rs).
    const FIXED: f64 = 1.0 / 131_072.0;
    let p = [f64::from(wt.pos[0]) * FIXED, f64::from(wt.pos[1]) * FIXED, f64::from(wt.pos[2]) * FIXED];
    let q = f4(wt.ori);
    Some((p, q))
}

/// `place` is relative to hand `side`'s own slot (LeftHand / RightHand, already mirrored for the right hand); in a
/// fallback weapon slot it is carried over through the two slots' world transforms.
fn place_held_item(pl: &Handle, obj: &Handle, slot_name: &str, place: ItemPlace, side: usize) {
    let root = unsafe { call_handle(obj.instance, "FindComponentByName", &[Value::U64(CName::hashed("root").0)]) };
    let Some(root) = root.filter(|r| !r.is_null()) else { return };

    let hand_slot = HOLD_SLOTS[side.min(1)][0].0;
    let (lp, lq) = if slot_name == hand_slot {
        (place.pos, place.rot)
    } else if let (Some((hp, hq)), Some((sp, sq))) = (slot_world_transform(pl, hand_slot), slot_world_transform(pl, slot_name)) {
        let want_p = add(hp, qrot(hq, place.pos));
        let want_q = qmul(hq, place.rot);
        let inv = conj(sq);
        (qrot(inv, sub(want_p, sp)), qmul(inv, want_q))
    } else {
        (place.pos, place.rot)
    };

    let pv = [lp[0] as f32, lp[1] as f32, lp[2] as f32, 1.0];
    let qv = [lq[0] as f32, lq[1] as f32, lq[2] as f32, lq[3] as f32];
    let _ = unsafe { method::<()>(root.instance, "SetLocalTransform", &[Value::Ptr(pv.as_ptr().cast()), Value::Ptr(qv.as_ptr().cast())]) };
}

fn stow(s: &mut State, pl: Option<&Handle>, why: &str) {
    if let Some(slot_tdb) = s.slot_tdb.take() {
        if let Some(pl) = pl {
            detach_held_item(pl, slot_tdb);
        }
    }
    if s.phase == Phase::Holding {
        log!("[VRHeal] stowed {} ({why})\n", s.kind.as_str());
    }
    s.phase = Phase::Idle;
    s.kind = HealKind::None;
    s.slot_name = None;
    s.present = false;
    s.waited = 0.0;
    s.primed = false;
    s.need_clear = false;
    HOLDING.store(-1, Ordering::Release);
    release_finger_pose(s);
    set_trigger_block(s, false);
    claim_hand(s.side, false);
}

// ---------------------------------------------------------------- D-pad heals

/// `DefaultTransition.CheckActiveConsumable`: only the upper-body states' D-pad-up heal checks ask it, not the gestures
/// or the VR wheel. With `xr_dpad_heals = 0` it answers "no healing item", so the press does nothing.
fn check_active_consumable(call: &mut Call) {
    if cvr_settings::lc!(xrDpadHeals) == 0 {
        call.set_result_bool(false);
    }
}

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 1] =
    [("DefaultTransition", "CheckActiveConsumable", Kind::Override, check_active_consumable)];

// ---------------------------------------------------------------- per-frame tick

pub(super) fn tick(dt: f32) {
    let dt = f64::from(dt).clamp(0.0, 0.25);
    let pl = player();
    if pl.is_null() {
        detach();
        return;
    }

    with_state(|s| {
        s.time += dt;

        // Play pending second knock of failure double-buzz.
        if let Some(at) = s.fail_knock_at {
            if s.time >= at {
                s.fail_knock_at = None;
                haptic(HAPTIC_FAIL, s.side);
            }
        }

        let on = cvr_settings::lc!(xrVrHealing) != 0;
        let session_ok = on
            && cvr_xr::events::session_running()
            && !super::world_map_open()
            && !super::vrik::remote_vehicle_control()
            && native::<bool>("VRSceneOwnsBody", &[]) != Some(true)
            && !in_vehicle();

        if !session_ok {
            if s.phase == Phase::Holding {
                stow(s, Some(&pl), if on { "interrupted" } else { "switched off" });
            }
            s.in_shoulder = false;
            s.grip = false;
            s.trigger = false;
            return;
        }

        // The healing hand is the off hand: chosen while idle, kept while holding; a held item goes back if the
        // left-handed controls are switched meanwhile. A new hand starts from its own grip and trigger (no false edge).
        let off = off_hand();
        if s.phase == Phase::Holding && s.side != off {
            stow(s, Some(&pl), "handedness changed");
        }
        if s.phase == Phase::Idle && s.side != off {
            s.side = off;
            s.grip = shared(GRIP_SLOT[off]) > 0.5;
            s.trigger = f64::from(shared(TRIGGER_SLOT[off])) >= TRIGGER_ON;
            s.in_shoulder = false;
        }

        // Edge-detect the off hand's grip & trigger (with trigger hysteresis).
        let grip = shared(GRIP_SLOT[s.side]) > 0.5;
        let trig_val = f64::from(shared(TRIGGER_SLOT[s.side]));
        let trig = if trig_val >= TRIGGER_ON {
            true
        } else if trig_val <= TRIGGER_OFF {
            false
        } else {
            s.trigger
        };
        let grip_down = grip && !s.grip;
        let grip_up = !grip && s.grip;
        let trig_down = trig && !s.trigger;
        s.grip = grip;
        s.trigger = trig;

        let hf = head_frame();
        let palm_m = palm_model(s.side);

        let zone = grab_zone();
        let hyst = match zone {
            Zone::Shoulder => SHOULDER_EXIT_HYST,
            Zone::Chest => CHEST_EXIT_HYST,
        };

        // Update grab-zone hover feedback while idle.
        let mut inside_shoulder = false;
        if s.phase == Phase::Idle {
            if let (Some(frame), Some(palm)) = (hf.as_ref(), palm_m) {
                let (in_z, _dist) = frame.in_grab_zone(zone, palm, if s.in_shoulder { hyst } else { 0.0 }, s.side);
                inside_shoulder = in_z;
                // The entry tick only behind the shoulder: a free hand crosses the chest too often for it.
                if in_z && !s.in_shoulder && zone == Zone::Shoulder && hand_free(&pl, s.side) {
                    if let Some((_, k)) = active_consumable(&pl) {
                        if k != HealKind::None {
                            haptic(HAPTIC_TOUCH, s.side);
                        }
                    }
                }
                s.in_shoulder = in_z;
            } else {
                s.in_shoulder = false;
            }
        } else {
            s.in_shoulder = false;
        }

        // ---- IDLE: grab in the grab zone on the off hand's grip press
        if s.phase == Phase::Idle && grip_down && inside_shoulder {
            if !hand_free(&pl, s.side) {
                return;
            }
            let Some((item, kind)) = active_consumable(&pl) else { return };
            match kind {
                HealKind::BloodPump if cvr_settings::lc!(xrVrHealingPumpTrigger) != 0 => {
                    // No prop and no finger pose; the hand is claimed so the two-hand grip does not take it meanwhile.
                    s.phase = Phase::Holding;
                    s.kind = kind;
                    s.primed = false;
                    s.need_clear = false;
                    HOLDING.store(s.side as i32, Ordering::Release);
                    claim_hand(s.side, true);
                    set_trigger_block(s, true);
                    haptic(HAPTIC_GRAB, s.side);
                    log!("[VRHeal] took hold of the blood_pump (heals on the trigger)\n");
                }
                HealKind::BloodPump => {
                    if s.time >= s.pump_cooldown_until {
                        s.pump_cooldown_until = s.time + PUMP_COOLDOWN;
                        trigger_heal(s, &pl, "blood_pump");
                    }
                }
                HealKind::Inhaler | HealKind::Injector => {
                    if let Some((slot_name, slot_tdb)) = attach_held_item(&pl, &item, s.side) {
                        s.phase = Phase::Holding;
                        s.kind = kind;
                        s.slot_name = Some(slot_name);
                        s.slot_tdb = Some(slot_tdb);
                        s.present = false;
                        s.waited = 0.0;
                        s.primed = false;
                        s.need_clear = false;
                        HOLDING.store(s.side as i32, Ordering::Release);
                        claim_hand(s.side, true);
                        set_trigger_block(s, true);
                        apply_finger_pose(s, kind, false);
                        haptic(HAPTIC_GRAB, s.side);
                        log!("[VRHeal] grabbed {} into {slot_name}\n", kind.as_str());
                    } else {
                        log!("[VRHeal] could not attach {} to any slot of hand {}\n", kind.as_str(), s.side);
                    }
                }
                HealKind::None => {}
            }
            return;
        }

        // ---- HOLDING: keep item positioned, posed, and handle inhaler/syringe actions
        if s.phase != Phase::Holding {
            return;
        }

        if grip_up {
            stow(s, Some(&pl), "grip released");
            return;
        }

        // ---- HOLDING the Blood Pump: Left Trigger heals, leaving the zone lets go
        if s.kind == HealKind::BloodPump {
            if let (Some(frame), Some(palm)) = (hf.as_ref(), palm_m) {
                if !frame.in_grab_zone(zone, palm, hyst + PUMP_LET_GO, s.side).0 {
                    stow(s, Some(&pl), "left the grab zone");
                    return;
                }
            }
            claim_hand(s.side, true);
            set_trigger_block(s, true);
            if trig_down && s.time >= s.pump_cooldown_until {
                if active_consumable(&pl).map(|(_, k)| k) != Some(HealKind::BloodPump) {
                    stow(s, Some(&pl), "healing item changed");
                    return;
                }
                s.pump_cooldown_until = s.time + PUMP_COOLDOWN;
                trigger_heal(s, &pl, "blood_pump");
            }
            return;
        }

        // Maintain trigger block & hand claim every frame while held.
        claim_hand(s.side, true);
        set_trigger_block(s, true);

        // Track item entity presence & apply root local transform.
        let (Some(slot_name), Some(slot_tdb)) = (s.slot_name, s.slot_tdb) else {
            stow(s, Some(&pl), "missing slot");
            return;
        };
        let ts = super::game_system("GetTransactionSystem");
        let obj = if ts.is_null() {
            Handle::null()
        } else {
            rt::obj(&ts, "GetItemInSlot", &[A::H(&pl), A::Name(tdb(slot_tdb))])
        };
        if obj.is_null() {
            if s.present {
                stow(s, None, "removed by game");
                return;
            }
            s.waited += dt;
            if s.waited > ATTACH_TIMEOUT {
                stow(s, Some(&pl), "attach timeout");
                return;
            }
        } else {
            if !s.present {
                s.present = true;
                log!("[VRHeal] {} appeared in {slot_name} after {:.2}s\n", s.kind.as_str(), s.waited);
            }
            let place = if s.kind == HealKind::Inhaler { INHALER_ITEM } else { INJECTOR_ITEM };
            place_held_item(&pl, &obj, slot_name, place.for_hand(s.side), s.side);
        }

        match s.kind {
            HealKind::Inhaler => {
                // Mouth / face proximity with hysteresis.
                if let (Some(pw), Some(mw)) = (palm_world(s.side), mouth_world()) {
                    let md = len(sub(pw, mw));
                    if !s.primed && md <= MOUTH_NEAR {
                        s.primed = true;
                        haptic(HAPTIC_PRIME, s.side);
                    } else if s.primed && md > MOUTH_NEAR + MOUTH_EXIT_HYST {
                        s.primed = false;
                    }
                }
                if trig_down {
                    if s.primed {
                        trigger_heal(s, &pl, "inhaler");
                    } else if let Some(reason) = refuse_reason(&pl) {
                        play_fail_buzz(s);
                        log!("[VRHeal] inhaler check away from mouth: {reason}\n");
                    } else {
                        haptic(HAPTIC_PRIME, s.side);
                    }
                }
                apply_finger_pose(s, HealKind::Inhaler, s.trigger);
            }
            HealKind::Injector => {
                let body_hit = syringe_body_clearance(hf.as_ref(), s.side);
                let touching = body_hit.is_some_and(|(c, _)| c <= 0.0);
                let cleared = body_hit.is_none_or(|(c, _)| c > SYRINGE_CLEAR_MARGIN);

                if trig_down {
                    if let Some(reason) = refuse_reason(&pl) {
                        play_fail_buzz(s);
                        log!("[VRHeal] injector prime refused: {reason}\n");
                    } else {
                        s.primed = true;
                        // If player activated the syringe while already resting against their body,
                        // wait for a brief pull-away before contact triggers the jab.
                        s.need_clear = touching;
                        haptic(HAPTIC_PRIME, s.side);
                        log!("[VRHeal] injector primed (need_clear={})\n", s.need_clear);
                    }
                }

                if s.primed {
                    if s.need_clear {
                        if cleared {
                            s.need_clear = false;
                        }
                    } else if touching {
                        let part = body_hit.map_or("body", |(_, p)| p);
                        s.last_hit_part = part;
                        trigger_heal(s, &pl, &format!("injector({part})"));
                        s.primed = false;
                        s.need_clear = true;
                    }
                }

                // Thumb pressed down while primed or while trigger is held.
                apply_finger_pose(s, HealKind::Injector, s.primed || s.trigger);
            }
            _ => {}
        }
    });
}

/// Drop session state & clear active finger pose / trigger block / hand ownership on save load or exit.
pub(super) fn detach() {
    with_state(|s| {
        s.phase = Phase::Idle;
        s.kind = HealKind::None;
        s.slot_name = None;
        s.slot_tdb = None;
        s.present = false;
        s.waited = 0.0;
        s.grip = false;
        s.trigger = false;
        s.primed = false;
        s.need_clear = false;
        s.in_shoulder = false;
        s.fail_knock_at = None;
        HOLDING.store(-1, Ordering::Release);
        release_finger_pose(s);
        set_trigger_block(s, false);
        claim_hand(s.side, false);
    });
}

// ---------------------------------------------------------------- dev console helper

pub(super) fn dev(arg: &str) -> String {
    let pl = player();
    if pl.is_null() {
        return "no player".into();
    }
    let cmd = arg.trim();
    if cmd == "damage" {
        let sps = super::game_system("GetStatPoolsSystem");
        if sps.is_null() {
            return "no StatPoolsSystem".into();
        }
        let eid = unsafe { method::<u64>(pl.instance, "GetEntityID", &[]) }.unwrap_or(0);
        let sid = [eid, 0u64];
        let hp = ev("gamedataStatPoolType", "Health");
        let _ = rt::call(
            &sps,
            "RequestChangingStatPoolValue",
            &[A::P(sid.as_ptr().cast()), A::N(hp), A::N(-35.0), A::H(&pl), A::B(false), A::B(true)],
        );
        return "damaged player -35% HP".into();
    }
    if cmd == "direct" {
        let ok = with_state(|s| trigger_heal(s, &pl, "dev_direct"));
        return format!("direct heal ok={ok}");
    }
    if let Some(which) = cmd.strip_prefix("equip ") {
        let which = which.trim();
        let is_pump = matches!(which, "pump" | "bloodpump");
        let item_rec = match which {
            "inhaler" | "maxdoc" => "Items.FirstAidWhiffV2",
            "injector" | "bounceback" | "syringe" => "Items.BonesMcCoy70V2",
            "pump" | "bloodpump" => "Items.AdvancedBloodPumpEpic",
            other => other,
        };
        let ts = super::game_system("GetTransactionSystem");
        let sc = super::game_system("GetScriptableSystemsContainer");
        let es = o(&sc, "Get", &[A::Name(cname("EquipmentSystem"))]);
        let Some(item_id) = rt::static_call("ItemID", "FromTDBID", &[A::Name(tdb(item_rec))]).map(|o| Id16::of(&Val::of(&o))) else {
            return format!("invalid item {item_rec}");
        };
        if !r::b(&ts, "HasItem", &[A::H(&pl), item_id.a()]) {
            let _ = r::b(&ts, "GiveItem", &[A::H(&pl), item_id.a(), A::N(1.0)]);
        }
        if is_pump {
            let eq = ink::new("GameplayEquipRequest");
            super::menu_invdata::hset_handle(&eq, "owner", &pl);
            super::menu_invdata::hset_id(&eq, "itemID", &item_id);
            rt::call(&es, "QueueRequest", &[A::H(&eq)]);
        }
        let up = ev("EHotkey", "DPAD_UP");
        let req = r::so(
            "HotkeyAssignmentRequest",
            "Construct",
            &[item_id.a(), A::N(up), A::H(&pl), A::N(ev("EHotkeyRequestType", "Assign"))],
        );
        if req.is_null() {
            return format!("HotkeyAssignmentRequest failed for {item_rec}");
        }
        rt::call(&es, "QueueRequest", &[A::H(&req)]);
        return format!("assigned {item_rec} to DPAD_UP");
    }

    // Default: status report (equipped item, charges, HP, shoulder/mouth/body distances).
    let (item_name, kind_str) = match active_consumable(&pl) {
        Some((id16v, k)) => (super::belt::record_name(id16v.tdbid()).unwrap_or_else(|| format!("{:#x}", id16v.tdbid())), k.as_str()),
        None => ("none".into(), "none"),
    };
    let charges = rt::num(&pl, "GetHealingItemCharges", &[]).unwrap_or(-1.0);
    let sps = super::game_system("GetStatPoolsSystem");
    let eid = unsafe { method::<u64>(pl.instance, "GetEntityID", &[]) }.unwrap_or(0);
    let sid = [eid, 0u64];
    let hp_pct = rt::num(&sps, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(ev("gamedataStatPoolType", "Health")), A::B(true)]).unwrap_or(-1.0);
    let hf = head_frame();
    let side = off_hand();
    let palm_m = palm_model(side);
    let sh_info = match (hf.as_ref(), palm_m) {
        (Some(f), Some(p)) => {
            let (in_z, d) = f.in_shoulder_zone(p, SHOULDER_RADIUS, side);
            let (in_c, dc) = f.in_chest_zone(p, CHEST_RADIUS, side);
            let (rf, rr, ru) = f.rel_pivot(p);
            format!(
                "hand={side} zone={:?} in={in_z} d={d:.3} chest_in={in_c} chest_d={dc:.3} (f={rf:.2},r={rr:.2},u={ru:.2})",
                grab_zone()
            )
        }
        _ => "n/a".into(),
    };
    let mouth_d = match (palm_world(side), mouth_world()) {
        (Some(pw), Some(mw)) => format!("{:.3}m", len(sub(pw, mw))),
        _ => "n/a".into(),
    };
    let body_info = match syringe_body_clearance(hf.as_ref(), side) {
        Some((c, part)) => format!("{part} ({c:+.3}m)"),
        None => "n/a".into(),
    };
    let refuse = refuse_reason(&pl).unwrap_or("allowed");
    with_state(|s| {
        format!(
            "phase={:?} kind={} item={} charges={:.0} hp={:.1}% refuse={} shoulder=[{}] mouth={} body=[{}] slot={:?} present={} primed={} need_clear={} ok={} ref={} last_part={}",
            s.phase,
            kind_str,
            item_name,
            charges,
            hp_pct,
            refuse,
            sh_info,
            mouth_d,
            body_info,
            s.slot_name,
            s.present,
            s.primed,
            s.need_clear,
            s.heals_ok,
            s.heals_refused,
            s.last_hit_part
        )
    })
}

// ---------------------------------------------------------------- unit tests

#[cfg(test)]
mod tests {
    use super::*;

    fn level_head_frame() -> HeadFrame {
        // Player facing +Y, right +X, up +Z, eyes at (0, 0, 1.65), level pitch (0 rad).
        HeadFrame::from_parts([0.0, 0.0, 1.65], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0)
    }

    #[test]
    fn left_shoulder_zone_accepts_behind_left_and_rejects_front_and_right() {
        let hf = level_head_frame();
        // Behind & over left shoulder -> INSIDE
        let over_left = add(hf.pivot, [-0.20, -0.15, 0.08]);
        assert!(hf.in_left_shoulder_zone(over_left, SHOULDER_RADIUS).0);

        // Further behind left shoulder blade -> INSIDE
        let back_left = add(hf.pivot, [-0.24, -0.26, -0.06]);
        assert!(hf.in_left_shoulder_zone(back_left, SHOULDER_RADIUS).0);

        // In front of chest -> OUTSIDE (rel_f > SHOULDER_MAX_F)
        let front_chest = add(hf.pivot, [-0.10, 0.14, -0.10]);
        assert!(!hf.in_left_shoulder_zone(front_chest, SHOULDER_RADIUS).0);

        // Behind RIGHT shoulder -> OUTSIDE (rel_r > SHOULDER_MAX_R)
        let back_right = add(hf.pivot, [0.20, -0.16, 0.02]);
        assert!(!hf.in_left_shoulder_zone(back_right, SHOULDER_RADIUS).0);

        // Left hand resting down at left hip -> OUTSIDE (too far vertically)
        let hip_left = add(hf.pivot, [-0.22, -0.04, -0.48]);
        assert!(!hf.in_left_shoulder_zone(hip_left, SHOULDER_RADIUS).0);
    }

    #[test]
    fn chest_zone_takes_chest_grips_and_not_the_mouth_or_the_shoulder() {
        let hf = level_head_frame();
        // The fitted chest point itself, and a grip 8 cm off it -> INSIDE
        let chest = add(hf.pivot, [-0.02, 0.10, -0.135]);
        assert!(hf.in_chest_zone(chest, CHEST_RADIUS, 0).0);
        assert!(hf.in_chest_zone(add(chest, [0.0, 0.05, 0.06]), CHEST_RADIUS, 0).0);
        assert!((hf.chest_anchor()[1] - chest[1]).abs() < 1e-9 && (hf.chest_anchor()[0] - chest[0]).abs() < 1e-9);

        // The mouth (0.09 m below the eyes) -> OUTSIDE
        let eyes = [0.0, 0.0, 1.65];
        let mouth = [eyes[0], eyes[1] + 0.05, eyes[2] - MOUTH_BELOW_EYE];
        assert!(!hf.in_chest_zone(mouth, CHEST_RADIUS, 0).0);

        // Behind the left shoulder -> OUTSIDE the chest zone; the chest point -> OUTSIDE the shoulder zone
        let over_left = add(hf.pivot, [-0.20, -0.15, 0.08]);
        assert!(!hf.in_chest_zone(over_left, CHEST_RADIUS, 0).0);
        assert!(!hf.in_left_shoulder_zone(chest, SHOULDER_RADIUS).0);

        // The setting picks the zone; the extra margin widens only the radius
        assert!(hf.in_grab_zone(Zone::Chest, chest, 0.0, 0).0);
        assert!(!hf.in_grab_zone(Zone::Shoulder, chest, 0.0, 0).0);
        assert!(hf.in_grab_zone(Zone::Shoulder, over_left, 0.0, 0).0);
        let edge = add(chest, [0.0, 0.0, -(CHEST_RADIUS + 0.02)]);
        assert!(!hf.in_grab_zone(Zone::Chest, edge, 0.0, 0).0);
        assert!(hf.in_grab_zone(Zone::Chest, edge, CHEST_EXIT_HYST, 0).0);
    }

    #[test]
    fn right_hand_chest_point_is_the_left_one_mirrored() {
        let hf = level_head_frame();
        // The left hand's point sits 2 cm to the left of the middle; the right hand's 2 cm to the right.
        let left_point = add(hf.pivot, [-0.02, 0.10, -0.135]);
        let right_point = add(hf.pivot, [0.02, 0.10, -0.135]);
        assert!(hf.in_chest_zone(right_point, 1e-9, 1).0);
        assert!(!hf.in_chest_zone(right_point, 1e-9, 0).0);
        assert!(hf.in_chest_zone(left_point, 1e-9, 0).0);
        // Mirrored grips get the same distance; the shoulder zone follows the hand too
        let grip = add(left_point, [-0.03, 0.04, 0.05]);
        let mirrored = add(right_point, [0.03, 0.04, 0.05]);
        assert!((hf.in_chest_zone(grip, CHEST_RADIUS, 0).1 - hf.in_chest_zone(mirrored, CHEST_RADIUS, 1).1).abs() < 1e-12);
        let over_right = add(hf.pivot, [0.15, -0.20, 0.08]);
        assert!(hf.in_grab_zone(Zone::Shoulder, over_right, 0.0, 1).0);
        assert!(!hf.in_grab_zone(Zone::Shoulder, over_right, 0.0, 0).0);
    }

    #[test]
    fn torso_cylinder_and_bone_capsules_detect_body_jabs() {
        let hf = level_head_frame();
        // Jab at center chest -> hit (<= 0)
        let chest_pt = add(hf.pivot, [0.0, 0.14, -0.20]);
        assert!(hf.torso_cylinder_clearance(chest_pt, SYRINGE_PROBE_RADIUS) <= 0.0);

        // Jab at belly -> hit (<= 0)
        let belly_pt = add(hf.pivot, [0.04, 0.15, -0.45]);
        assert!(hf.torso_cylinder_clearance(belly_pt, SYRINGE_PROBE_RADIUS) <= 0.0);

        // Hand held out 45 cm in front -> clear (> SYRINGE_CLEAR_MARGIN)
        let air_pt = add(hf.pivot, [-0.10, 0.45, -0.15]);
        assert!(hf.torso_cylinder_clearance(air_pt, SYRINGE_PROBE_RADIUS) > SYRINGE_CLEAR_MARGIN);

        // Right forearm bone capsule jab -> hit (<= 0)
        let forearm = BODY_CAPS.iter().find(|c| c.name == "forearm_r").unwrap();
        let forearm_pos = [0.25, 0.30, 1.15];
        let forearm_rot = [0.0, 0.0, 0.0, 1.0];
        let jab_forearm = [0.25 - 0.14, 0.30, 1.15 + 0.04];
        assert!(bone_capsule_clearance(jab_forearm, forearm_pos, forearm_rot, forearm, SYRINGE_PROBE_RADIUS) <= 0.0);

        // Right thigh bone capsule jab -> hit (<= 0)
        let thigh = BODY_CAPS.iter().find(|c| c.name == "thigh_r").unwrap();
        let thigh_pos = [0.12, 0.0, 0.90];
        // Thigh bone X points down (-Z): rotate +X to -Z (90 deg about Y: qy = sin(45), qw = cos(45))
        let thigh_rot = [0.0, std::f64::consts::FRAC_1_SQRT_2, 0.0, std::f64::consts::FRAC_1_SQRT_2];
        // Bone local cx = -0.2215 along rotated X = (0,0,-1) -> center at z = 0.90 + 0.2215 (or mirror)
        let center = add(thigh_pos, qrot(thigh_rot, thigh.c));
        assert!(bone_capsule_clearance(add(center, [0.08, 0.0, 0.0]), thigh_pos, thigh_rot, thigh, SYRINGE_PROBE_RADIUS) <= 0.0);
    }

    #[test]
    fn body_capsules_exclude_left_arm_and_head() {
        for cap in BODY_CAPS.iter().chain(std::iter::once(&EXTRA_SHIN_R)) {
            assert!(!matches!(cap.bone, 17 | 20 | 22 | 23), "left arm or head bone {} must not be a syringe target", cap.bone);
        }
    }

    #[test]
    fn right_hand_jabs_the_left_arm_and_never_its_own() {
        let names: Vec<&str> = jab_caps(1).map(|c| c.name).collect();
        for cap in jab_caps(1) {
            assert!(!matches!(cap.bone, 18 | 21 | 22 | 24), "right arm or head bone {} must not be a right-hand target", cap.bone);
        }
        assert!(names.contains(&"arm_l") && names.contains(&"forearm_l"));
        // Left hand: exactly the body table. Right hand: the same body and legs, only the arm differs.
        assert!(jab_caps(0).map(|c| c.name).eq(BODY_CAPS.iter().chain(std::iter::once(&EXTRA_SHIN_R)).map(|c| c.name)));
        assert_eq!(jab_caps(0).count(), jab_caps(1).count());
        // The left arm's capsules are the right's mirrored (centre negated, same size).
        for (l, r) in LEFT_ARM_CAPS.iter().zip(BODY_CAPS.iter().filter(|c| matches!(c.bone, 18 | 21))) {
            assert_eq!((l.r, l.half), (r.r, r.half));
            assert_eq!(l.c, scale(r.c, -1.0));
        }
    }

    #[test]
    fn right_shoulder_zone_is_the_left_one_mirrored() {
        let hf = level_head_frame();
        // Behind & over the RIGHT shoulder -> inside for the right hand, outside for the left
        let over_right = add(hf.pivot, [0.15, -0.20, 0.08]);
        assert!(hf.in_shoulder_zone(over_right, SHOULDER_RADIUS, 1).0);
        assert!(!hf.in_shoulder_zone(over_right, SHOULDER_RADIUS, 0).0);
        // Behind the LEFT shoulder -> inside for the left hand only
        let over_left = add(hf.pivot, [-0.15, -0.20, 0.08]);
        assert!(hf.in_shoulder_zone(over_left, SHOULDER_RADIUS, 0).0);
        assert!(!hf.in_shoulder_zone(over_left, SHOULDER_RADIUS, 1).0);
        // In front of the chest -> outside for both
        let front_chest = add(hf.pivot, [0.10, 0.14, -0.10]);
        assert!(!hf.in_shoulder_zone(front_chest, SHOULDER_RADIUS, 1).0);
        // Side 0 is exactly the existing left zone
        for p in [over_right, over_left, front_chest] {
            assert_eq!(hf.in_shoulder_zone(p, SHOULDER_RADIUS, 0), hf.in_left_shoulder_zone(p, SHOULDER_RADIUS));
        }
        // Mirrored points get the same answer and distance
        let (a, da) = hf.in_shoulder_zone(over_left, SHOULDER_RADIUS, 0);
        let (b, db) = hf.in_shoulder_zone(over_right, SHOULDER_RADIUS, 1);
        assert_eq!(a, b);
        assert!((da - db).abs() < 1e-12);
    }

    #[test]
    fn right_hand_item_place_is_mirrored_with_a_half_turn_about_x() {
        for place in [INHALER_ITEM, INJECTOR_ITEM] {
            // The left hand keeps the game's place.
            let left = place.for_hand(0);
            assert_eq!((left.pos, left.rot), (place.pos, place.rot));
            // The right hand: position negated, rotation q x (half-turn about X), still a unit quaternion.
            let right = place.for_hand(1);
            assert_eq!(right.pos, scale(place.pos, -1.0));
            assert!((qmul(place.rot, [1.0, 0.0, 0.0, 0.0])
                .iter()
                .zip(right.rot.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f64::max))
                < 1e-12);
            let n: f64 = right.rot.iter().map(|c| c * c).sum();
            assert!((n - 1.0).abs() < 1e-4);
        }
    }
}
