//! Native VR door touch panels embedded directly in Cyberpunk 2077 door `.app`/`.ent` assets.
//!
//! Each interactive door asset carries native `entMeshComponent`s (`vr_door_panel_s1`, `vr_door_panel_s2`,
//! and on double doors `vr_door_panel_2_s1`, `vr_door_panel_2_s2`) bound directly to the moving door leaf
//! via `entHardTransformBinding` (built by `tools/vr_lobby_assets/patch_door_assets.py` using
//! `vrport\ui\vr_door_panel.mesh`).
//!
//! At runtime this module:
//! - Discovers nearby `Door` entities (`TargetingSystem` + `GetLookAtObject` + `Door.OnAreaEnter/Exit`).
//! - Caches per-door native panel bitmask and classifies `DoorControllerPS` at 10 Hz (immediately
//!   invalidated on side flip or activation):
//!   - **Green**: closed, powered, unlocked/authorized `EDoorType.INTERACTIVE` door -> enables the player-facing
//!     native panel(s) in `green`, drives hand magnetism + C++-baked 19-bone touch pose + `ActionToggleOpen`.
//!   - **Red**: closed, unsealed door with an active Body (`Demolition`) or Tech (`Engineering`) skillcheck
//!     on the player's side -> enables the player-facing native panel(s) in `red` (visual indicator only;
//!     no hand magnetism, opens via button interaction).
//!   - **Hidden**: open, sealed, disabled, automatic, physical, remote, lift, or unopenable locked doors ->
//!     keeps all native panel components disabled (`Toggle(false)`).
//! - Reads each native panel's live world transform directly from `GetLocalToWorld()`.
use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use red4ext_abi::rtti::{Class, IType};

use super::door_panel_poses as poses;
use crate::script_call::{
    call_global_handle, call_handle, call_native, invoke, invoke_handle, method, native_class_function,
    static_function_for, Ret, Value,
};

type V3 = [f64; 3];
type Q = [f64; 4];

const NATIVE_PANELS: [&str; 4] = [
    "vr_door_panel_s1",
    "vr_door_panel_s2",
    "vr_door_panel_2_s1",
    "vr_door_panel_2_s2",
];
const NATIVE_PANEL_HASHES: [u64; 4] = [
    fnv1a64("vr_door_panel_s1"),
    fnv1a64("vr_door_panel_s2"),
    fnv1a64("vr_door_panel_2_s1"),
    fnv1a64("vr_door_panel_2_s2"),
];
const HASH_VS_SECRET: u64 = fnv1a64_lower("base\\environment\\decoration\\doors\\custom\\door_custom_i_vs_secret_room.mesh");
const HASH_DOOR_MESH: u64 = fnv1a64("door_mesh");
const HASH_MESH: u64 = fnv1a64("mesh");
const HASH_INTERACTION: u64 = fnv1a64("interaction");
const HASH_DOOR_CLASS: u64 = fnv1a64("Door");
const HASH_APP_GREEN: u64 = fnv1a64("green");
const HASH_APP_GREEN_TOUCH: u64 = fnv1a64("green_touch");
const HASH_APP_RED: u64 = fnv1a64("red");
const HASH_APP_OFF: u64 = fnv1a64("off");

const SHOW_RANGE: f64 = 10.0;
const SCAN_RANGE: f64 = 11.5;
const SCAN_INTERVAL: f64 = 0.25;
const CLASSIFY_INTERVAL: f64 = 0.10; // 10 Hz DoorControllerPS polling (invalidated immediately on side flip / open)

// Touch magnetism & activation timings
const PLAYER_REACH_MAX: f64 = 2.3;
const CAPTURE_WRIST_DIST: f64 = 0.090; // wrist within 9.0 cm of snapped wrist target
const CAPTURE_SCREEN_DIST: f64 = 0.085; // palm / fingertip probe within 8.5 cm of glowing touch screen
const SCREEN_HALF_W: f64 = 0.0385; // 77 mm glowing screen width
const SCREEN_HALF_H: f64 = 0.0795; // 159 mm glowing screen height
const SCREEN_FRONT_Y: f64 = -0.0115; // glowing screen face in panel local space
const PULL_MS: f64 = 110.0;
const PULL_ZETA: f64 = 0.95;
const ACTION_DELAY: f64 = 0.25; // dwell time on panel before dispatching ActionToggleOpen
const POST_TRIGGER_HOLD: f64 = 0.10; // brief confirmation beat before releasing wrist
const RELEASE_TIME: f64 = 0.13; // smooth ease-out back to live tracking
const ABORT_PULL_AWAY: f64 = 0.22; // pull-away abort radius (>2.4x capture radius prevents bounce)
const DOOR_COOLDOWN: f64 = 1.8; // suppress immediate re-snap after opening
const HAND_COOLDOWN: f64 = 0.30; // per-hand re-capture cooldown

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelKind {
    None,
    Green,
    Red,
}

#[derive(Clone, Copy, Debug)]
struct DoorFacts {
    is_open: bool,
    is_sealed: bool,
    is_disabled: bool,
    is_busy: bool,
    is_lift: bool,
    is_unpowered: bool,
    is_off: bool,
    is_locked: bool,
    is_secured: bool,
    is_player_authorized: bool,
    can_pay: bool,
    is_interactive_type: bool,
    sc_side_valid: bool,
    auth_side_valid: bool,
    demo_skillcheck: bool,
    eng_skillcheck: bool,
}

/// Pure classification matching Cyberpunk 2077's `DoorControllerPS.GetActions`, `ToggleOpen.IsAvailable`,
/// and `PushSkillCheckActions`:
/// - `PanelKind::Red`: closed, unsealed, active Body (`Demolition`) or Tech (`Engineering`) skillcheck on
///   player's side -> red panel, button interaction only (no hand magnetism).
/// - `PanelKind::Green`: closed, powered, `EDoorType.INTERACTIVE` on player's side, unlocked/authorized,
///   no active skillcheck, not paid -> green panel with magnetic touch.
/// - `PanelKind::None`: open, automatic, physical, remote, sealed, disabled, lift, or unopenable locked.
fn classify_door_pure(f: &DoorFacts) -> PanelKind {
    if f.is_open || f.is_sealed || f.is_disabled || f.is_lift {
        return PanelKind::None;
    }
    if (f.demo_skillcheck || f.eng_skillcheck) && f.sc_side_valid {
        return PanelKind::Red;
    }
    if f.is_busy || f.is_unpowered || f.is_off || f.can_pay || !f.is_interactive_type {
        return PanelKind::None;
    }
    if f.is_locked && !f.is_player_authorized {
        return PanelKind::None;
    }
    if f.is_secured && f.auth_side_valid && !f.is_player_authorized {
        return PanelKind::None;
    }
    PanelKind::Green
}

fn side_matches(side_enum: i32, both: i32, one: i32, two: i32, player_side: i32) -> bool {
    side_enum == both || (side_enum == one && player_side == 1) || (side_enum == two && player_side == 2)
}

#[derive(Clone, Copy)]
struct PanelPose {
    pos: V3,    // world position of panel origin (flush on door leaf)
    rot: Q,     // world rotation (+X right, -Y outward normal toward player, +Z up)
    normal: V3, // unit outward normal pointing toward player
    side: i32,  // 1 = SideOne (-doorY), 2 = SideTwo (+doorY)
}

struct ActiveDoor {
    id: u64,
    slot: u8, // index 0..4 into NATIVE_PANELS
    kind: PanelKind,
    pose: PanelPose,
    dist: f64,
}

#[derive(Clone, Copy, Default)]
struct CompVisual {
    enabled: Option<bool>,
    appearance: Option<u64>,
}

/// Per-entity cached metadata so non-native doors (elevators, shutters) skip in O(1) and
/// `DoorControllerPS` queries run at 10 Hz instead of every frame.
#[derive(Clone, Copy)]
struct DoorMeta {
    native_mask: u8,
    cached_side: i32,
    cached_kind: PanelKind,
    next_classify: f64,
}

/// Per-frame transient sync item (never retained across frames so no engine `Handle` outlives `tick`).
struct DesiredDoor {
    id: u64,
    mask: [Option<PanelKind>; 4],
    comps: [Option<Handle>; 4],
}

#[derive(Clone, Copy)]
struct SnapSession {
    hand: usize,
    door_id: u64,
    slot: u8,
    panel_pos: V3,
    panel_rot: Q,
    start_time: f64,
    pull_x: f64,
    pull_v: f64,
    last_model_pos: V3,
    last_model_rot: Q,
    has_last_model: bool,
    triggered: bool,
    trigger_time: f64,
}

#[derive(Clone, Copy)]
struct ReleaseSession {
    hand: usize,
    start_pos: V3,
    start_rot: Q,
    start_time: f64,
}

enum Magnet {
    Idle,
    Snapped(SnapSession),
    Releasing(ReleaseSession),
}

#[derive(Clone, Copy)]
struct EnumIds {
    door_none: i32,
    door_interactive: i32,
    door_remote: i32,
    sc_both: i32,
    sc_one: i32,
    sc_two: i32,
    trig_one: i32,
    trig_two: i32,
}

struct State {
    time: f64,
    next_scan: f64,
    enums: Option<EnumIds>,
    area_doors: HashSet<u64>,
    discovered: HashSet<u64>,
    meta: HashMap<u64, DoorMeta>,
    active: Vec<ActiveDoor>,
    green_claims: HashSet<u64>,
    managed: HashMap<u64, [CompVisual; 4]>,
    magnet: Magnet,
    door_cooldown: HashMap<u64, f64>,
    hand_cooldown: [f64; 2],
    last_play: bool,
    last_open: Option<(u64, f64, bool)>,
    // Reusable scratch buffers (zero per-frame heap allocations in steady state)
    candidates: Vec<u64>,
    stale: Vec<u64>,
    gone: Vec<u64>,
    desired: Vec<DesiredDoor>,
}

// SAFETY: accessed only from the game's main thread (plus brief read-only lock checks).
unsafe impl Send for State {}

impl Default for State {
    fn default() -> Self {
        Self {
            time: 0.0,
            next_scan: 0.0,
            enums: None,
            area_doors: HashSet::new(),
            discovered: HashSet::new(),
            meta: HashMap::new(),
            active: Vec::new(),
            green_claims: HashSet::new(),
            managed: HashMap::new(),
            magnet: Magnet::Idle,
            door_cooldown: HashMap::new(),
            hand_cooldown: [0.0; 2],
            last_play: false,
            last_open: None,
            candidates: Vec::new(),
            stale: Vec::new(),
            gone: Vec::new(),
            desired: Vec::new(),
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(State::default))
}

// ---------------------------------------------------------------- pure vector & quaternion math

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len_sq(a: V3) -> f64 {
    dot(a, a)
}
fn len(a: V3) -> f64 {
    len_sq(a).sqrt()
}
fn norm(a: V3) -> V3 {
    let l = len(a);
    if l > 1e-9 { scale(a, 1.0 / l) } else { [0.0, 0.0, 1.0] }
}
fn lerp3(a: V3, b: V3, t: f64) -> V3 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn qnorm(q: Q) -> Q {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-12 { [q[0] / l, q[1] / l, q[2] / l, q[3] / l] } else { [0.0, 0.0, 0.0, 1.0] }
}
fn qconj(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}
fn qmul(a: Q, b: Q) -> Q {
    qnorm([
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ])
}
fn qrot(q: Q, v: V3) -> V3 {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (y * v[2] - z * v[1]);
    let ty = 2.0 * (z * v[0] - x * v[2]);
    let tz = 2.0 * (x * v[1] - y * v[0]);
    [v[0] + w * tx + y * tz - z * ty, v[1] + w * ty + z * tx - x * tz, v[2] + w * tz + x * ty - y * tx]
}
fn qslerp(a: Q, mut b: Q, t: f64) -> Q {
    let mut d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if d < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        d = -d;
    }
    if d > 0.9995 {
        return qnorm([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]);
    }
    let th = d.clamp(-1.0, 1.0).acos();
    let s = th.sin();
    let wa = ((1.0 - t) * th).sin() / s;
    let wb = (t * th).sin() / s;
    qnorm([
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ])
}

/// Quaternion whose columns are the world images of local X, Y, Z.
fn quat_from_basis(x: V3, y: V3, z: V3) -> Q {
    let (m00, m01, m02) = (x[0], y[0], z[0]);
    let (m10, m11, m12) = (x[1], y[1], z[1]);
    let (m20, m21, m22) = (x[2], y[2], z[2]);
    let tr = m00 + m11 + m22;
    let (qx, qy, qz, qw) = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        ((m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s)
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        (0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s)
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        ((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s)
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        ((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s)
    };
    qnorm([qx, qy, qz, qw])
}

/// Critically damped spring step toward 1.0 (matches `reload_core::pull_in`).
fn spring_step(x: &mut f64, v: &mut f64, dt: f64, ms: f64) -> f64 {
    let wn = 6.283185307 / (ms / 1000.0);
    let d = dt.clamp(0.0, 0.1);
    let steps = ((d / 0.002).floor() as usize + 1).min(64);
    let sdt = d / steps as f64;
    for _ in 0..steps {
        let a = -wn * wn * (*x - 1.0) - 2.0 * PULL_ZETA * wn * *v;
        *v += a * sdt;
        *x += *v * sdt;
    }
    *x = x.clamp(0.0, 1.0);
    *x
}

fn world_point_in_panel(p_world: V3, panel_pos: V3, panel_rot: Q) -> V3 {
    qrot(qconj(panel_rot), sub(p_world, panel_pos))
}

/// Target world wrist `(pos, rot)` for hand `side` pressing `panel_pos/panel_rot`.
fn target_wrist_world(panel_pos: V3, panel_rot: Q, side: usize) -> (V3, Q) {
    let (lp, lq) = poses::wrist_in_panel(side);
    (add(panel_pos, qrot(panel_rot, lp)), qmul(panel_rot, lq))
}

/// Distance from a panel-local point to the glowing front touch screen rectangle (`y = -0.0115`).
fn dist_to_panel_screen(lp: V3) -> f64 {
    let cx = lp[0].clamp(-SCREEN_HALF_W, SCREEN_HALF_W);
    let cz = lp[2].clamp(-SCREEN_HALF_H, SCREEN_HALF_H);
    len([lp[0] - cx, lp[1] - SCREEN_FRONT_Y, lp[2] - cz])
}

/// Unified hand-to-panel distance (minimum of wrist-to-target, palm-to-screen, and fingertip-to-screen).
/// Shared between capture gating and `ABORT_PULL_AWAY` hysteresis so a captured hand can never bounce.
fn hand_panel_dist(hand_w_pos: V3, hand_w_rot: Q, panel_pos: V3, panel_rot: Q, side: usize) -> f64 {
    let (tgt_wrist, _) = target_wrist_world(panel_pos, panel_rot, side);
    let d_wrist = len(sub(hand_w_pos, tgt_wrist));
    let dir = if side == 0 { 1.0 } else { -1.0 };
    let palm_world = add(hand_w_pos, qrot(hand_w_rot, [dir * 0.065, 0.0, 0.0]));
    let tip_world = add(hand_w_pos, qrot(hand_w_rot, [dir * 0.110, 0.0, 0.0]));
    let d_palm = dist_to_panel_screen(world_point_in_panel(palm_world, panel_pos, panel_rot));
    let d_tip = dist_to_panel_screen(world_point_in_panel(tip_world, panel_pos, panel_rot));
    d_wrist.min(d_palm).min(d_tip)
}

/// Whether a live hand wrist (`hand_w_pos`, `hand_w_rot`) is inside the green panel's magnetic capture zone.
fn hand_in_capture_zone(hand_w_pos: V3, hand_w_rot: Q, panel_pos: V3, panel_rot: Q, side: usize) -> bool {
    let (tgt_wrist, _) = target_wrist_world(panel_pos, panel_rot, side);
    if len(sub(hand_w_pos, tgt_wrist)) <= CAPTURE_WRIST_DIST {
        let lw = world_point_in_panel(hand_w_pos, panel_pos, panel_rot);
        if lw[1] <= 0.04 {
            return true;
        }
    }
    // Probe palm center (~6.5 cm) and fingertips (~11 cm) along the hand's finger axis (+X left, -X right).
    let dir = if side == 0 { 1.0 } else { -1.0 };
    for reach in [0.065, 0.110] {
        let probe_world = add(hand_w_pos, qrot(hand_w_rot, [dir * reach, 0.0, 0.0]));
        let lp = world_point_in_panel(probe_world, panel_pos, panel_rot);
        if dist_to_panel_screen(lp) <= CAPTURE_SCREEN_DIST
            && lp[0].abs() <= 0.085
            && lp[2].abs() <= 0.125
            && lp[1] >= -0.105
            && lp[1] <= 0.050
        {
            return true;
        }
    }
    false
}

/// Extract orthonormal world `PanelPose` directly from a native `entMeshComponent`'s `GetLocalToWorld()` matrix.
fn pose_from_matrix(m: [[f32; 4]; 4], side: i32) -> Option<PanelPose> {
    let pos = [m[3][0] as f64, m[3][1] as f64, m[3][2] as f64];
    if !pos[0].is_finite() || !pos[1].is_finite() || !pos[2].is_finite() || (pos[0] == 0.0 && pos[1] == 0.0 && pos[2] == 0.0) {
        return None;
    }
    let raw_y = [m[1][0] as f64, m[1][1] as f64, m[1][2] as f64];
    let raw_z = [m[2][0] as f64, m[2][1] as f64, m[2][2] as f64];
    if len(raw_y) < 1e-4 || len(raw_z) < 1e-4 {
        return None;
    }
    let y = norm(raw_y);
    let normal = scale(y, -1.0); // panel local -Y points outward toward the player
    let z_proj = sub(raw_z, scale(y, dot(raw_z, y)));
    let z = if len(z_proj) > 1e-4 { norm(z_proj) } else { [0.0, 0.0, 1.0] };
    let x = norm(cross(y, z));
    let rot = quat_from_basis(x, y, z);
    Some(PanelPose { pos, rot, normal, side })
}

// ---------------------------------------------------------------- RTTI & engine helpers

fn player() -> Handle {
    let mut pl = Handle::null();
    // SAFETY: GetPlayer(GameInstance) into a handle of ours.
    unsafe { crate::anim_lookup::get_player(&mut pl) };
    pl
}

fn find_entity(id: u64) -> Option<Handle> {
    let f = native_class_function("ScriptGameInstance", "FindEntityByID")?;
    let g = crate::script_call::game_instance();
    // SAFETY: ScriptGameInstance.FindEntityByID(game, EntityID).
    unsafe {
        invoke_handle(
            core::ptr::null_mut(),
            f,
            &[Value::Ptr((&g as *const crate::script_call::GameInstance).cast()), Value::U64(id)],
        )
    }
    .filter(|h| !h.is_null())
}

fn find_component_hash(ent: &Handle, name_hash: u64) -> Option<Handle> {
    if ent.is_null() {
        return None;
    }
    // SAFETY: live Entity handle.
    unsafe { call_handle(ent.instance, "FindComponentByName", &[Value::U64(name_hash)]) }.filter(|c| !c.is_null())
}

fn is_door(obj: &Handle) -> bool {
    if obj.is_null() {
        return false;
    }
    // SAFETY: live handle.
    unsafe { method::<bool>(obj.instance, "IsA", &[Value::U64(HASH_DOOR_CLASS)]) }.unwrap_or(false)
}

fn entity_id(obj: &Handle) -> Option<u64> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: live Entity handle; EntityID is a single u64 hash.
    unsafe { method::<u64>(obj.instance, "GetEntityID", &[]) }.filter(|&id| id != 0)
}

fn native<T: Ret>(name: &str, args: &[Value]) -> Option<T> {
    // SAFETY: registered native with matching argument types.
    unsafe { call_native::<T>(name, args) }
}

fn world_pos(obj: &Handle) -> Option<V3> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: live GameObject/Entity handle.
    let v = unsafe { method::<[f32; 4]>(obj.instance, "GetWorldPosition", &[]) }?;
    Some([v[0] as f64, v[1] as f64, v[2] as f64])
}

fn world_rot(obj: &Handle) -> Option<Q> {
    if obj.is_null() {
        return None;
    }
    // SAFETY: live GameObject/Entity handle.
    let q = unsafe { method::<[f32; 4]>(obj.instance, "GetWorldOrientation", &[]) }?;
    Some(qnorm([q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64]))
}

fn comp_world_pos_hash(ent: &Handle, name_hash: u64) -> Option<V3> {
    let c = find_component_hash(ent, name_hash)?;
    // SAFETY: live IPlacedComponent handle; Matrix row 3 is translation.
    let m = unsafe { method::<[[f32; 4]; 4]>(c.instance, "GetLocalToWorld", &[]) }?;
    let p = [m[3][0] as f64, m[3][1] as f64, m[3][2] as f64];
    (p[0].is_finite() && p[1].is_finite() && p[2].is_finite() && (p[0] != 0.0 || p[1] != 0.0 || p[2] != 0.0)).then_some(p)
}

fn comp_prop_u64(comp: &Handle, prop_name: &str) -> Option<u64> {
    if comp.is_null() {
        return None;
    }
    // SAFETY: live IComponent handle; 8-byte property (ResourceAsyncReference / CName).
    unsafe { crate::script_call::property(comp.instance, prop_name) }.map(|p| unsafe { *(p as *const u64) })
}

const fn fnv1a64(s: &str) -> u64 {
    let b = s.as_bytes();
    let mut h: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i < b.len() {
        h ^= b[i] as u64;
        h = h.wrapping_mul(0x100000001b3);
        i += 1;
    }
    h
}

const fn fnv1a64_lower(s: &str) -> u64 {
    let b = s.as_bytes();
    let mut h: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i < b.len() {
        let ch = if b[i] >= b'A' && b[i] <= b'Z' { b[i] + 32 } else { b[i] };
        h ^= ch as u64;
        h = h.wrapping_mul(0x100000001b3);
        i += 1;
    }
    h
}

fn is_vs_secret_room(door: &Handle) -> bool {
    for hash in [HASH_DOOR_MESH, HASH_MESH] {
        if find_component_hash(door, hash)
            .and_then(|c| comp_prop_u64(&c, "mesh"))
            .is_some_and(|h| h == HASH_VS_SECRET)
        {
            return true;
        }
    }
    false
}

fn in_play(pl: &Handle) -> bool {
    if pl.is_null() {
        return false;
    }
    let Ok(r) = super::requests_handler() else { return false };
    if r.is_null() {
        return false;
    }
    // SAFETY: live requests handler.
    let pre = unsafe { method::<bool>(r.instance, "IsPreGame", &[]) }.unwrap_or(true);
    let paused = unsafe { method::<bool>(r.instance, "IsGamePaused", &[]) }.unwrap_or(true);
    !pre && !paused && !cvr_render::menu_lobby::active()
}

fn resolve_enums() -> Option<EnumIds> {
    Some(EnumIds {
        door_none: crate::script_call::enum_value("EDoorType", "NONE").unwrap_or(0) as i32,
        door_interactive: crate::script_call::enum_value("EDoorType", "INTERACTIVE")? as i32,
        door_remote: crate::script_call::enum_value("EDoorType", "REMOTELY_CONTROLLED").unwrap_or(4) as i32,
        sc_both: crate::script_call::enum_value("EDoorSkillcheckSide", "BOTH")? as i32,
        sc_one: crate::script_call::enum_value("EDoorSkillcheckSide", "ONE")? as i32,
        sc_two: crate::script_call::enum_value("EDoorSkillcheckSide", "TWO")? as i32,
        trig_one: crate::script_call::enum_value("EDoorTriggerSide", "ONE")? as i32,
        trig_two: crate::script_call::enum_value("EDoorTriggerSide", "TWO")? as i32,
    })
}

fn world_to_model(p: V3) -> Option<V3> {
    let v = [p[0] as f32, p[1] as f32, p[2] as f32, 1.0f32];
    let out = native::<[f32; 4]>("VRWorldToModel", &[Value::Ptr(v.as_ptr().cast())])?;
    if out[3] < 0.5 || !out[0].is_finite() || !out[1].is_finite() || !out[2].is_finite() {
        return None;
    }
    Some([out[0] as f64, out[1] as f64, out[2] as f64])
}

/// World -> player-model rotation quaternion matching `VRWorldToModel` / `VRWorldDirToModel`.
fn world_to_model_rot() -> Option<Q> {
    let mut ax = [[0.0; 3]; 3];
    for (i, a) in [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].iter().enumerate() {
        let w = [a[0], a[1], a[2], 0.0f32];
        let m = native::<[f32; 4]>("VRWorldDirToModel", &[Value::Ptr(w.as_ptr().cast())])?;
        if m[3] < 0.5 || !m[0].is_finite() || !m[1].is_finite() || !m[2].is_finite() {
            return None;
        }
        ax[i] = norm([m[0] as f64, m[1] as f64, m[2] as f64]);
    }
    Some(quat_from_basis(ax[0], ax[1], ax[2]))
}

fn hand_world_with_rot(side: usize, w2m: Q) -> Option<(V3, Q)> {
    let p = native::<[f32; 4]>("VRHandRawWorld", &[Value::Int32(side as i32)])?;
    if p[3] < 0.5 || !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
        return None;
    }
    let raw_rot = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)])?;
    if !raw_rot[3].is_finite() {
        return None;
    }
    let q_model = qnorm([raw_rot[0] as f64, raw_rot[1] as f64, raw_rot[2] as f64, raw_rot[3] as f64]);
    let q_world = qmul(qconj(w2m), q_model);
    Some(([p[0] as f64, p[1] as f64, p[2] as f64], q_world))
}

fn hand_raw_model(side: usize) -> Option<(V3, Q)> {
    let p = native::<[f32; 4]>("VRHandRawModel", &[Value::Int32(side as i32)])?;
    let q = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)])?;
    if p[3] < 0.5 || !p[0].is_finite() || !q[3].is_finite() {
        return None;
    }
    Some(([p[0] as f64, p[1] as f64, p[2] as f64], qnorm([q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64])))
}

// ---------------------------------------------------------------- hand & gameplay gating

fn shared(i: i32) -> f32 {
    // SAFETY: VRIK shared telemetry slot read.
    unsafe { cvr_rig::vrik::provider::shared_slot(i) }
}

fn can_use_panels_globally(pl: &Handle) -> bool {
    if shared(81) > 0.5 {
        return false;
    }
    let vehicle = unsafe { call_global_handle(core::ptr::null_mut(), "GetMountedVehicle", &[Value::Handle(pl)]) };
    if vehicle.is_some_and(|v| !v.is_null()) {
        return false;
    }
    if super::boards::cached_definition("PlayerStateMachine").is_ok() {
        if let Ok(psm) = super::boards::psm_board(pl) {
            if !psm.is_null() {
                const D: &str = "PlayerStateMachine";
                let psm_int = |f: &'static str| {
                    super::boards::cached_field(D, f)
                        .ok()
                        .and_then(|id| super::boards::get::<i32>(&psm, "GetInt", id).ok())
                };
                let psm_bool = |f: &'static str| {
                    super::boards::cached_field(D, f)
                        .ok()
                        .and_then(|id| super::boards::get::<bool>(&psm, "GetBool", id).ok())
                };
                if psm_int("SceneTier").unwrap_or(1) >= 3 {
                    return false;
                }
                if matches!(psm_int("Locomotion").unwrap_or(0), 7..=12) {
                    return false;
                }
                if psm_bool("Carrying").unwrap_or(false) {
                    return false;
                }
                if psm_int("Takedown").unwrap_or(0) > 0 {
                    return false;
                }
            }
        }
    }
    true
}

fn free_hand_item_type(k: usize) -> Option<i64> {
    static VALUES: [std::sync::OnceLock<i64>; 2] = [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    if let Some(&v) = VALUES[k].get() {
        return Some(v);
    }
    let v = crate::script_call::enum_value("gamedataItemType", ["Wea_Fists", "Cyb_StrongArms"][k])?;
    let _ = VALUES[k].set(v);
    Some(v)
}

fn is_bare_hand_item(item: &Handle) -> bool {
    let Some(id_words) = (unsafe { method::<[u64; 2]>(item.instance, "GetItemID", &[]) }) else {
        return false;
    };
    let mut id_bytes = [0u8; 16];
    id_bytes[..8].copy_from_slice(&id_words[0].to_le_bytes());
    id_bytes[8..].copy_from_slice(&id_words[1].to_le_bytes());
    let f = static_function_for("WeaponObject", "IsOfType", &[Value::Ptr(id_bytes.as_ptr().cast()), Value::U64(0)]);
    let Some(f) = f else { return false };
    for k in 0..2 {
        let Some(v) = free_hand_item_type(k) else { continue };
        if unsafe { invoke::<bool>(core::ptr::null_mut(), f, &[Value::Ptr(id_bytes.as_ptr().cast()), Value::U64(v as u64)]) } == Some(true) {
            return true;
        }
    }
    false
}

fn weapon_slot_tdb(side: usize) -> u64 {
    static SLOTS: std::sync::OnceLock<[u64; 2]> = std::sync::OnceLock::new();
    let s = SLOTS.get_or_init(|| {
        [
            red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponLeft"),
            red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponRight"),
        ]
    });
    s[side & 1]
}

/// Whether `side` (0 = Left, 1 = Right) is empty/free to touch a door panel.
fn hand_free(pl: &Handle, side: usize, our_owned: Option<usize>) -> bool {
    let owned_slot = shared(162);
    if owned_slot >= -0.5 {
        let cur = owned_slot.round() as i32;
        if our_owned != Some(side) || cur != side as i32 {
            return false;
        }
    }
    // While `our_owned == Some(side)`, `door_panel` itself sets `g_VRReloadFingerActive[side] = 1`,
    // which causes `cvr_gestures_port_holds(side)` inside `reach::hand_holds(side)` to return true.
    // Gate on `reach::hand_holds` before acquiring ownership; once owned, `shared(162)`,
    // `hand_collision::holding`, and `GetItemInSlot` still allow immediate preemption.
    if our_owned != Some(side) && cvr_rig::vrik::reach::hand_holds(side as i32) {
        return false;
    }
    if super::hand_collision::holding(side) || super::vr_healing::holding_hand(side) {
        return false;
    }
    let ts = super::game_system("GetTransactionSystem");
    if !ts.is_null() {
        let slot_tdb = weapon_slot_tdb(side);
        // SAFETY: TransactionSystem.GetItemInSlot(object, TweakDBID).
        if let Some(item) = unsafe { call_handle(ts.instance, "GetItemInSlot", &[Value::Handle(pl), Value::U64(slot_tdb)]) } {
            if !item.is_null() && !is_bare_hand_item(&item) {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------- wrist & 19-bone finger pose control

fn claim_hand(side: Option<usize>) {
    native::<()>("SetVRReloadOwnedHand", &[Value::Int32(side.map_or(-1, |s| s as i32))]);
}

fn release_claim_if_owned(side: usize) {
    if (shared(162) - side as f32).abs() < 0.25 {
        native::<()>("SetVRReloadOwnedHand", &[Value::Int32(-1)]);
    }
}

fn set_hand_stop(side: usize, on: bool, model_pos: V3, model_rot: Q) {
    let v = [model_pos[0] as f32, model_pos[1] as f32, model_pos[2] as f32, if on { 1.0 } else { 0.0 }];
    native::<bool>("VRHandStopModel", &[Value::Int32(side as i32), Value::Bool(on), Value::Ptr(v.as_ptr().cast())]);
    native::<bool>(
        "VRHandStopRot",
        &[
            Value::Int32(side as i32),
            Value::Int32(if on { 1 } else { 0 }),
            Value::Float(model_rot[0] as f32),
            Value::Float(model_rot[1] as f32),
            Value::Float(model_rot[2] as f32),
            Value::Float(model_rot[3] as f32),
        ],
    );
}

fn upload_touch_pose(side: usize) {
    native::<i32>("VRReloadFingerClear", &[Value::Int32(side as i32)]);
    for &(left_name, q) in poses::TOUCH_POSE {
        let name = poses::bone_name_for_hand(side, left_name);
        let bone = super::belt::tdb_str(&name);
        native::<i32>(
            "VRReloadFingerSet",
            &[
                Value::Int32(side as i32),
                bone.value(),
                Value::Float(q[0] as f32),
                Value::Float(q[1] as f32),
                Value::Float(q[2] as f32),
                Value::Float(q[3] as f32),
            ],
        );
    }
}

fn set_finger_pose(side: usize, on: bool, blend: f64) {
    if on {
        native::<i32>("VRReloadFingerBlend", &[Value::Int32(side as i32), Value::Float(blend.clamp(0.0, 1.0) as f32)]);
        native::<i32>("VRReloadFingerApply", &[Value::Int32(side as i32), Value::Int32(1)]);
    } else {
        native::<i32>("VRReloadFingerApply", &[Value::Int32(side as i32), Value::Int32(0)]);
    }
}

fn haptic(side: usize, kind: i32) {
    native::<()>("VRHapticEvent", &[Value::Int32(kind), Value::Int32(if side == 0 { 1 } else { 2 })]);
}

// ---------------------------------------------------------------- door discovery, classification, native panels & open

/// Called from `game_hooks.rs` (`Door.OnAreaEnter` After hook).
pub(super) fn on_door_area_enter(door: &Handle) {
    if let Some(id) = entity_id(door) {
        with_state(|s| {
            s.area_doors.insert(id);
        });
    }
}

/// Called from `game_hooks.rs` (`Door.OnAreaExit` After hook).
pub(super) fn on_door_area_exit(door: &Handle) {
    if let Some(id) = entity_id(door) {
        with_state(|s| {
            s.area_doors.remove(&id);
        });
    }
}

/// Scan nearby `Door` entities via `TargetingSystem.GetTargetParts` within `max_dist` metres.
fn scan_nearby_doors(pl: &Handle, max_dist: f64, out: &mut HashSet<u64>) {
    out.clear();
    let Some(qt_class) = crate::script_call::class_any("TargetSearchQuery") else { return };
    // SAFETY: TargetSearchQuery is a plain RTTI struct.
    let qt: &'static IType = unsafe { &*(qt_class as *const Class as *const IType) };
    let Some(mut query) = crate::script_call::Owned::of_type(qt) else { return };
    let Some(complete_val) = crate::script_call::enum_value("TargetingSet", "Complete") else { return };
    unsafe {
        let at = query.as_mut_ptr().cast::<c_void>();
        if let Some(p) = qt_class.property(CName::hashed("maxDistance")) {
            *(at.byte_add(p.value_offset as usize) as *mut f32) = max_dist as f32;
        }
        if let Some(p) = qt_class.property(CName::hashed("ignoreInstigator")) {
            *(at.byte_add(p.value_offset as usize) as *mut bool) = true;
        }
        if let Some(p) = qt_class.property(CName::hashed("testedSet")) {
            let dst = at.byte_add(p.value_offset as usize);
            match p.ty.as_ref().map_or(4, |t| t.size()) {
                1 => *(dst as *mut i8) = complete_val as i8,
                2 => *(dst as *mut i16) = complete_val as i16,
                8 => *(dst as *mut i64) = complete_val,
                _ => *(dst as *mut i32) = complete_val as i32,
            }
        }
    }
    let targeting = super::game_system("GetTargetingSystem");
    if targeting.is_null() {
        return;
    }
    // SAFETY: targeting system RTTI.
    let Some(t_class) = (unsafe { red4ext_abi::rtti::object_class(targeting.instance) }) else { return };
    let Some(f) = t_class.function(CName::hashed("GetTargetParts")) else { return };
    let Some(parts_ty) = (unsafe { f.params.as_slice().get(2).and_then(|p| p.as_ref()).and_then(|p| p.ty.as_ref()) }) else {
        return;
    };
    let Some(mut parts) = crate::script_call::Owned::of_type(parts_ty) else { return };
    let ok = unsafe {
        crate::script_call::invoke::<bool>(
            targeting.instance,
            f,
            &[Value::Handle(pl), Value::Ptr(query.as_ptr().cast()), Value::Out(parts.as_mut_ptr().cast())],
        )
    }
    .unwrap_or(false);
    if !ok {
        return;
    }
    let Some(get_comp) = crate::script_call::class_any("TS_TargetPartInfo")
        .and_then(|c| c.function(CName::hashed("GetComponent")))
    else {
        return;
    };
    unsafe {
        let storage = parts.as_mut_ptr().cast::<c_void>();
        let count = parts_ty.array_length(storage);
        for i in 0..count {
            let part = parts_ty.array_element(storage, i);
            let Some(c) = crate::script_call::invoke_handle(core::ptr::null_mut(), get_comp, &[Value::Ptr(part)]) else {
                continue;
            };
            if c.is_null() {
                continue;
            }
            let Some(ent) = call_handle(c.instance, "GetEntity", &[]) else { continue };
            if ent.is_null() || !is_door(&ent) {
                continue;
            }
            if let Some(id) = entity_id(&ent) {
                out.insert(id);
            }
        }
    }
}

/// Determine which side of `door` the player is on (`1` = SideOne `-Y`, `2` = SideTwo `+Y`).
fn detect_player_side(door: &Handle, pl: &Handle, pl_pos: V3, door_pos: V3, fwd_y: V3, enums: &EnumIds) -> i32 {
    // SAFETY: Door.GetDoorTriggerSide(forEntity: ref<Entity>) -> EDoorTriggerSide (i32)
    if let Some(trig) = unsafe { method::<i32>(door.instance, "GetDoorTriggerSide", &[Value::Handle(pl)]) } {
        if trig == enums.trig_one {
            return 1;
        }
        if trig == enums.trig_two {
            return 2;
        }
    }
    let center = comp_world_pos_hash(door, HASH_INTERACTION).unwrap_or(door_pos);
    if dot(sub(pl_pos, center), fwd_y) < 0.0 { 1 } else { 2 }
}

/// Inspect `DoorControllerPS` and classify this door on `player_side` (`1` or `2`).
fn inspect_door_kind(door: &Handle, pl_id: u64, player_side: i32, enums: &EnumIds) -> PanelKind {
    // SAFETY: Door.GetDevicePS() -> ref<DoorControllerPS>
    let Some(ps) = (unsafe { call_handle(door.instance, "GetDevicePS", &[]) }) else { return PanelKind::None };
    if ps.is_null() {
        return PanelKind::None;
    }
    let pb = |name: &str| unsafe { method::<bool>(ps.instance, name, &[]) }.unwrap_or(false);
    // Early-out before reading skillcheck/type/auth properties on open, sealed, disabled, or lift doors.
    if pb("IsOpen") || pb("IsSealed") || pb("IsDisabled") || pb("IsLiftDoor") {
        return PanelKind::None;
    }
    let pi = |name: &str| unsafe { method::<i32>(ps.instance, name, &[]) }.unwrap_or(0);

    let sc_side = pi("GetDoorSkillcheckSide");
    let demo_skillcheck = pb("IsDemolitionSkillCheckActive");
    let eng_skillcheck = pb("IsEngineeringSkillCheckActive");
    let sc_side_valid = side_matches(sc_side, enums.sc_both, enums.sc_one, enums.sc_two, player_side);
    if (demo_skillcheck || eng_skillcheck) && sc_side_valid {
        return PanelKind::Red;
    }

    let side_type = if player_side == 1 { pi("GetDoorTypeSideOne") } else { pi("GetDoorTypeSideTwo") };
    // Match DoorControllerPS.InitializeDoorTypes(): NONE falls back to GetDoorType().
    let eff_type = if side_type == enums.door_none { pi("GetDoorType") } else { side_type };
    let is_interactive_type = eff_type == enums.door_interactive;
    if !is_interactive_type {
        return PanelKind::None;
    }

    let auth_side = pi("GetDoorAuthorizationSide");
    let is_auth = pb("IsPlayerAuthorized")
        || unsafe { method::<bool>(ps.instance, "IsUserAuthorized", &[Value::U64(pl_id)]) }.unwrap_or(false);

    let facts = DoorFacts {
        is_open: false,
        is_sealed: false,
        is_disabled: false,
        is_busy: pb("IsBusy"),
        is_lift: false,
        is_unpowered: pb("IsUnpowered"),
        is_off: pb("IsOFF"),
        is_locked: pb("IsLocked"),
        is_secured: pb("IsDeviceSecured"),
        is_player_authorized: is_auth,
        can_pay: pb("CanPayToAuthorize"),
        is_interactive_type,
        sc_side_valid,
        auth_side_valid: side_matches(auth_side, enums.sc_both, enums.sc_one, enums.sc_two, player_side),
        demo_skillcheck,
        eng_skillcheck,
    };
    classify_door_pure(&facts)
}

/// Set visibility & appearance on one native embedded `vr_door_panel_*` `entMeshComponent`.
fn sync_native_component(comp: &Handle, vis: &mut CompVisual, want_on: bool, want_app: u64) {
    if want_on {
        let was_off = vis.enabled != Some(true);
        if was_off {
            let _ = unsafe { method::<()>(comp.instance, "Toggle", &[Value::Bool(true)]) };
            vis.enabled = Some(true);
        }
        if was_off || vis.appearance != Some(want_app) {
            // Components authored with `isEnabled = 0` skip initial appearance build on entity spawn,
            // so trigger an async reload/appearance rebuild when enabling or switching state.
            if !crate::engine_objects::component_change_appearance(comp, want_app, false) {
                crate::engine_objects::component_refresh_appearance(comp);
            }
            vis.appearance = Some(want_app);
        }
    } else if vis.enabled != Some(false) {
        let cur_on = unsafe { method::<bool>(comp.instance, "IsEnabled", &[]) }.unwrap_or(true);
        if cur_on {
            let _ = unsafe { method::<()>(comp.instance, "Toggle", &[Value::Bool(false)]) };
        }
        vis.enabled = Some(false);
    }
}

fn hide_all_managed(s: &mut State) {
    for (door_id, visuals) in s.managed.drain() {
        let Some(door) = find_entity(door_id) else { continue };
        for (ci, vis) in visuals.iter().enumerate() {
            if vis.enabled == Some(true) {
                if let Some(comp) = find_component_hash(&door, NATIVE_PANEL_HASHES[ci]) {
                    let _ = unsafe { method::<()>(comp.instance, "Toggle", &[Value::Bool(false)]) };
                }
            }
        }
    }
}

/// Trigger normal `ToggleOpen` on `door` (exact native pipeline: audio, animation, occluder, quest notifies).
fn trigger_door_open(door_id: u64, pl: &Handle) -> bool {
    let Some(door) = find_entity(door_id) else { return false };
    // SAFETY: Door.GetDevicePS() -> ref<DoorControllerPS>
    let Some(ps) = (unsafe { call_handle(door.instance, "GetDevicePS", &[]) }) else { return false };
    if ps.is_null() || unsafe { method::<bool>(ps.instance, "IsOpen", &[]) }.unwrap_or(true) {
        return false;
    }
    // SAFETY: DoorControllerPS.ActionToggleOpen() -> ref<ToggleOpen>
    let Some(action) = (unsafe { call_handle(ps.instance, "ActionToggleOpen", &[]) }) else { return false };
    if action.is_null() {
        return false;
    }
    let weak_pl = red4ext_abi::handle::WeakHandle::from_handle(pl);
    let _ = unsafe { method::<()>(action.instance, "RegisterAsRequester", &[Value::U64(door_id)]) };
    let _ = unsafe {
        method::<()>(
            action.instance,
            "SetExecutor",
            &[Value::Ptr((&weak_pl as *const red4ext_abi::handle::WeakHandle).cast())],
        )
    };

    // Primary path: DoorControllerPS.ExecutePSAction (same path as DoorControllerPS.OnDoorCollision).
    let ps_exec = unsafe {
        crate::script_call::find_function_typed(
            ps.instance,
            "ExecutePSAction",
            2,
            &["handle:ScriptableDeviceAction", "handle:gamePersistentState"],
        )
    };
    let dispatched = if let Some(f) = ps_exec {
        unsafe { invoke::<()>(ps.instance, f, &[Value::Handle(&action), Value::Handle(&ps)]).is_some() }
    } else {
        unsafe { crate::script_call::call(ps.instance, "ExecutePSAction", &[Value::Handle(&action), Value::Handle(&ps)]) }
    };
    if dispatched {
        return true;
    }

    // Fallback: Device.ExecuteAction(action, executor) -> Bool
    unsafe {
        method::<bool>(
            door.instance,
            "ExecuteAction",
            &[Value::Handle(&action), Value::Ptr((&weak_pl as *const red4ext_abi::handle::WeakHandle).cast())],
        )
    }
    .unwrap_or(false)
}

// ---------------------------------------------------------------- magnetism state machine

fn abort_magnet_hard(s: &mut State) {
    let hand = match &s.magnet {
        Magnet::Snapped(sn) => Some(sn.hand),
        Magnet::Releasing(rl) => Some(rl.hand),
        Magnet::Idle => None,
    };
    if let Some(h) = hand {
        set_hand_stop(h, false, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        set_finger_pose(h, false, 0.0);
        release_claim_if_owned(h);
    }
    s.magnet = Magnet::Idle;
}

fn begin_release(s: &mut State, sn: SnapSession) {
    s.hand_cooldown[sn.hand] = s.time + HAND_COOLDOWN;
    if sn.has_last_model {
        s.magnet = Magnet::Releasing(ReleaseSession {
            hand: sn.hand,
            start_pos: sn.last_model_pos,
            start_rot: sn.last_model_rot,
            start_time: s.time,
        });
    } else {
        set_hand_stop(sn.hand, false, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        set_finger_pose(sn.hand, false, 0.0);
        release_claim_if_owned(sn.hand);
        s.magnet = Magnet::Idle;
    }
}

fn tick_magnet(s: &mut State, pl: &Handle, dt: f64) {
    // Fast-path: when idle with no green panel within reach, skip all vehicle/blackboard/inventory/XR queries.
    if matches!(s.magnet, Magnet::Idle)
        && !s.active.iter().any(|d| d.kind == PanelKind::Green && d.dist <= PLAYER_REACH_MAX + 0.35)
    {
        return;
    }

    if !can_use_panels_globally(pl) {
        abort_magnet_hard(s);
        return;
    }

    match s.magnet {
        Magnet::Idle => {
            let Some(w2m) = world_to_model_rot() else { return };
            // Check each free hand against GREEN active native panels (RED panels never magnetize).
            for side in 0..2 {
                if s.time < s.hand_cooldown[side] || !hand_free(pl, side, None) {
                    continue;
                }
                let Some((hw_pos, hw_rot)) = hand_world_with_rot(side, w2m) else { continue };
                let mut best: Option<(usize, f64)> = None;
                for (i, d) in s.active.iter().enumerate() {
                    if d.kind != PanelKind::Green
                        || d.dist > PLAYER_REACH_MAX
                        || s.door_cooldown.get(&d.id).is_some_and(|&until| s.time < until)
                    {
                        continue;
                    }
                    if hand_in_capture_zone(hw_pos, hw_rot, d.pose.pos, d.pose.rot, side) {
                        let dist = hand_panel_dist(hw_pos, hw_rot, d.pose.pos, d.pose.rot, side);
                        if best.is_none_or(|(_, bd)| dist < bd) {
                            best = Some((i, dist));
                        }
                    }
                }
                if let Some((idx, _)) = best {
                    let d = &s.active[idx];
                    let (tgt_w_pos, tgt_w_rot) = target_wrist_world(d.pose.pos, d.pose.rot, side);
                    let Some(tgt_m_pos) = world_to_model(tgt_w_pos) else { continue };
                    let tgt_m_rot = qmul(w2m, tgt_w_rot);
                    let mut pull_x = 0.0;
                    let mut pull_v = 0.0;
                    let u0 = spring_step(&mut pull_x, &mut pull_v, dt.max(0.008), PULL_MS);
                    let (cur_pos, cur_rot) = match hand_raw_model(side) {
                        Some((rp, rq)) => (lerp3(rp, tgt_m_pos, u0), qslerp(rq, tgt_m_rot, u0)),
                        None => (tgt_m_pos, tgt_m_rot),
                    };
                    // Claim and lock wrist stop on Frame 0 so PhysX never pushes the hand off the door.
                    native::<bool>("VRHandStopDeadband", &[Value::Float(0.002)]);
                    claim_hand(Some(side));
                    upload_touch_pose(side);
                    set_hand_stop(side, true, cur_pos, cur_rot);
                    set_finger_pose(side, true, u0);
                    haptic(side, 1);
                    s.magnet = Magnet::Snapped(SnapSession {
                        hand: side,
                        door_id: d.id,
                        slot: d.slot,
                        panel_pos: d.pose.pos,
                        panel_rot: d.pose.rot,
                        start_time: s.time,
                        pull_x,
                        pull_v,
                        last_model_pos: cur_pos,
                        last_model_rot: cur_rot,
                        has_last_model: true,
                        triggered: false,
                        trigger_time: 0.0,
                    });
                    break;
                }
            }
        }
        Magnet::Snapped(mut sn) => {
            if !hand_free(pl, sn.hand, Some(sn.hand)) {
                begin_release(s, sn);
                return;
            }
            if let Some(d) = s.active.iter().find(|d| d.id == sn.door_id && d.slot == sn.slot && d.kind == PanelKind::Green) {
                sn.panel_pos = d.pose.pos;
                sn.panel_rot = d.pose.rot;
            } else if !sn.triggered {
                begin_release(s, sn);
                return;
            }

            let Some(w2m) = world_to_model_rot() else {
                begin_release(s, sn);
                return;
            };

            // Unified pull-away hysteresis (0.09 m capture vs 0.22 m abort -> cannot bounce).
            if let Some((hw_pos, hw_rot)) = hand_world_with_rot(sn.hand, w2m) {
                let raw_dist = hand_panel_dist(hw_pos, hw_rot, sn.panel_pos, sn.panel_rot, sn.hand);
                let elapsed = s.time - sn.start_time;
                if !sn.triggered && elapsed > 0.06 && raw_dist > ABORT_PULL_AWAY {
                    begin_release(s, sn);
                    return;
                }
            }

            let (tgt_w_pos, tgt_w_rot) = target_wrist_world(sn.panel_pos, sn.panel_rot, sn.hand);
            let Some(tgt_m_pos) = world_to_model(tgt_w_pos) else {
                begin_release(s, sn);
                return;
            };
            let tgt_m_rot = qmul(w2m, tgt_w_rot);
            let u = spring_step(&mut sn.pull_x, &mut sn.pull_v, dt, PULL_MS);
            let (cur_pos, cur_rot) = match hand_raw_model(sn.hand) {
                Some((rp, rq)) => (lerp3(rp, tgt_m_pos, u), qslerp(rq, tgt_m_rot, u)),
                None => (tgt_m_pos, tgt_m_rot),
            };

            claim_hand(Some(sn.hand));
            set_hand_stop(sn.hand, true, cur_pos, cur_rot);
            set_finger_pose(sn.hand, true, u);
            sn.last_model_pos = cur_pos;
            sn.last_model_rot = cur_rot;
            sn.has_last_model = true;

            let elapsed = s.time - sn.start_time;
            if !sn.triggered && elapsed >= ACTION_DELAY {
                let opened = trigger_door_open(sn.door_id, pl);
                sn.triggered = true;
                sn.trigger_time = s.time;
                s.last_open = Some((sn.door_id, s.time, opened));
                s.door_cooldown.insert(sn.door_id, s.time + DOOR_COOLDOWN);
                if let Some(m) = s.meta.get_mut(&sn.door_id) {
                    m.next_classify = 0.0; // hide panel immediately on next frame once IsOpen flips
                }
                if opened {
                    haptic(sn.hand, 2);
                }
            }

            if sn.triggered && (s.time - sn.trigger_time) >= POST_TRIGGER_HOLD {
                begin_release(s, sn);
                return;
            }

            s.magnet = Magnet::Snapped(sn);
        }
        Magnet::Releasing(rl) => {
            let mut u = (s.time - rl.start_time) / RELEASE_TIME;
            let raw = hand_raw_model(rl.hand);
            if u >= 1.0 || raw.is_none() {
                set_hand_stop(rl.hand, false, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
                set_finger_pose(rl.hand, false, 0.0);
                release_claim_if_owned(rl.hand);
                s.magnet = Magnet::Idle;
                return;
            }
            u = u * u * (3.0 - 2.0 * u);
            let (rp, rq) = raw.unwrap();
            let pos = lerp3(rl.start_pos, rp, u);
            let rot = qslerp(rl.start_rot, rq, u);
            claim_hand(Some(rl.hand));
            set_hand_stop(rl.hand, true, pos, rot);
            set_finger_pose(rl.hand, true, 1.0 - u);
        }
    }
}

// ---------------------------------------------------------------- public entrypoints

/// Whether `door_panel` currently displays an active GREEN native panel on `entity_id`
/// (used by `reach.rs` to avoid double-drawing its cyan reach marker on green panel doors).
pub(super) fn claims_green_door(entity_id: u64) -> bool {
    STATE
        .lock()
        .ok()
        .is_some_and(|g| g.as_ref().is_some_and(|s| s.green_claims.contains(&entity_id)))
}

/// Whether `door_panel` currently owns hand `side` (magnet snapped or releasing).
pub(super) fn owns_hand(side: usize) -> bool {
    STATE.lock().ok().is_some_and(|g| {
        g.as_ref().is_some_and(|s| match &s.magnet {
            Magnet::Snapped(sn) => sn.hand == side,
            Magnet::Releasing(rl) => rl.hand == side,
            Magnet::Idle => false,
        })
    })
}

/// Drop cached state and release any active magnet before world teardown / save reload.
pub(super) fn detach() {
    let old = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = g.as_mut() {
            abort_magnet_hard(s);
        }
        g.take()
    };
    drop(old);
}

/// Clean shutdown when leaving the Running state.
pub(super) fn shutdown() {
    let old = {
        let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = g.as_mut() {
            abort_magnet_hard(s);
            hide_all_managed(s);
        }
        g.take()
    };
    drop(old);
}

/// Main-thread per-frame tick (called from `mechanics.rs` before `reach::tick` and `hand_collision::tick`).
pub(super) fn tick(dt: f32) {
    let dt = f64::from(dt).clamp(0.0, 0.1);
    let pl = player();
    let playing = in_play(&pl);

    with_state(|s| {
        s.time += dt;

        if !playing {
            if s.last_play {
                abort_magnet_hard(s);
                hide_all_managed(s);
                s.active.clear();
                s.green_claims.clear();
                s.area_doors.clear();
                s.discovered.clear();
                s.meta.clear();
                s.last_play = false;
            }
            return;
        }
        s.last_play = true;

        if s.enums.is_none() {
            s.enums = resolve_enums();
            if s.enums.is_none() {
                return;
            }
        }

        let now = s.time;
        if !s.door_cooldown.is_empty() {
            s.door_cooldown.retain(|_, &mut until| until > now);
        }

        // Periodic nearby-door discovery (4 Hz) + OnAreaEnter hooks + look-at
        if now >= s.next_scan {
            s.next_scan = now + SCAN_INTERVAL;
            scan_nearby_doors(&pl, SCAN_RANGE, &mut s.discovered);
            let targeting = super::game_system("GetTargetingSystem");
            if !targeting.is_null() {
                if let Some(obj) = unsafe {
                    call_handle(targeting.instance, "GetLookAtObject", &[Value::Handle(&pl), Value::Bool(false), Value::Bool(false)])
                } {
                    if !obj.is_null() && is_door(&obj) {
                        if let Some(id) = entity_id(&obj) {
                            s.discovered.insert(id);
                        }
                    }
                }
            }
            // Prune cached metadata for doors no longer nearby or managed.
            let disc = &s.discovered;
            let area = &s.area_doors;
            let managed = &s.managed;
            s.meta.retain(|id, _| disc.contains(id) || area.contains(id) || managed.contains_key(id));
        }

        // Fast-path: nothing nearby and nothing active.
        if s.discovered.is_empty() && s.area_doors.is_empty() && s.managed.is_empty() && matches!(s.magnet, Magnet::Idle) {
            s.active.clear();
            s.green_claims.clear();
            return;
        }

        let Some(pl_pos) = world_pos(&pl) else { return };
        let Some(pl_id) = entity_id(&pl) else { return };
        let Some(enums_copy) = s.enums else { return };

        s.candidates.clear();
        for &id in &s.discovered {
            s.candidates.push(id);
        }
        for &id in &s.area_doors {
            if !s.discovered.contains(&id) {
                s.candidates.push(id);
            }
        }

        s.active.clear();
        s.green_claims.clear();
        s.desired.clear();
        s.stale.clear();

        let cull_sq = (SHOW_RANGE + 2.0) * (SHOW_RANGE + 2.0);
        let show_sq = SHOW_RANGE * SHOW_RANGE;

        for idx in 0..s.candidates.len() {
            let id = s.candidates[idx];
            if s.meta.get(&id).is_some_and(|m| m.native_mask == 0) {
                continue;
            }
            let Some(door) = find_entity(id) else {
                s.stale.push(id);
                continue;
            };

            let mut meta = match s.meta.get(&id).copied() {
                Some(m) => m,
                None => {
                    if !is_door(&door) {
                        s.stale.push(id);
                        continue;
                    }
                    let mut mask = 0u8;
                    if !is_vs_secret_room(&door) {
                        for (ci, &h) in NATIVE_PANEL_HASHES.iter().enumerate() {
                            if find_component_hash(&door, h).is_some() {
                                mask |= 1u8 << ci;
                            }
                        }
                    }
                    let m = DoorMeta {
                        native_mask: mask,
                        cached_side: 0,
                        cached_kind: PanelKind::None,
                        next_classify: 0.0,
                    };
                    s.meta.insert(id, m);
                    if mask == 0 {
                        continue;
                    }
                    m
                }
            };

            let Some(d_pos) = world_pos(&door) else { continue };
            let d_sq = len_sq(sub(d_pos, pl_pos));
            if d_sq > cull_sq {
                continue;
            }
            let Some(d_rot) = world_rot(&door) else { continue };
            let fwd_y = qrot(d_rot, [0.0, 1.0, 0.0]);
            let geo_side = if dot(sub(pl_pos, d_pos), fwd_y) < 0.0 { 1 } else { 2 };

            if now >= meta.next_classify || meta.cached_side == 0 || (geo_side != meta.cached_side && d_sq > 0.36) {
                let player_side = detect_player_side(&door, &pl, pl_pos, d_pos, fwd_y, &enums_copy);
                meta.cached_side = player_side;
                meta.cached_kind = inspect_door_kind(&door, pl_id, player_side, &enums_copy);
                meta.next_classify = now + CLASSIFY_INTERVAL;
                s.meta.insert(id, meta);
            }

            let kind = meta.cached_kind;
            if kind == PanelKind::None {
                continue;
            }

            let player_side = meta.cached_side;
            let player_outward = norm(if player_side == 1 { scale(fwd_y, -1.0) } else { fwd_y });
            let prev_vis = s.managed.get(&id).copied();

            let mut mask = [None; 4];
            let mut comps: [Option<Handle>; 4] = [None, None, None, None];
            let mut any_shown = false;
            for ci in 0..4 {
                if (meta.native_mask & (1u8 << ci)) == 0 {
                    continue;
                }
                let Some(comp) = find_component_hash(&door, NATIVE_PANEL_HASHES[ci]) else { continue };
                let Some(m) = (unsafe { method::<[[f32; 4]; 4]>(comp.instance, "GetLocalToWorld", &[]) }) else { continue };
                let Some(pose) = pose_from_matrix(m, player_side) else { continue };
                if dot(pose.normal, player_outward) <= 0.3 {
                    if prev_vis.is_some_and(|v| v[ci].enabled == Some(true)) {
                        comps[ci] = Some(comp);
                    }
                    continue;
                }
                let p_sq = len_sq(sub(pose.pos, pl_pos));
                if p_sq > show_sq {
                    if prev_vis.is_some_and(|v| v[ci].enabled == Some(true)) {
                        comps[ci] = Some(comp);
                    }
                    continue;
                }
                mask[ci] = Some(kind);
                comps[ci] = Some(comp);
                any_shown = true;
                s.active.push(ActiveDoor { id, slot: ci as u8, kind, pose, dist: p_sq.sqrt() });
            }
            if any_shown {
                s.desired.push(DesiredDoor { id, mask, comps });
                if kind == PanelKind::Green {
                    s.green_claims.insert(id);
                }
            }
        }

        for &id in &s.stale {
            s.area_doors.remove(&id);
            s.meta.remove(&id);
        }
        s.active.sort_by(|a, b| a.dist.total_cmp(&b.dist));

        // Update hand magnetism first so `green_touch` appearance reflects snap on the same frame.
        tick_magnet(s, &pl, dt);

        let snapped_key = match &s.magnet {
            Magnet::Snapped(sn) => Some((sn.door_id, sn.slot)),
            _ => None,
        };

        // Sync visibility & appearance using the already-fetched component handles (zero duplicate lookups).
        for item in &s.desired {
            let entry = s.managed.entry(item.id).or_default();
            for ci in 0..4 {
                let Some(comp) = item.comps[ci].as_ref() else { continue };
                match item.mask[ci] {
                    Some(kind) => {
                        let app = match kind {
                            PanelKind::Red => HASH_APP_RED,
                            PanelKind::Green if snapped_key == Some((item.id, ci as u8)) => HASH_APP_GREEN_TOUCH,
                            PanelKind::Green => HASH_APP_GREEN,
                            PanelKind::None => HASH_APP_OFF,
                        };
                        sync_native_component(comp, &mut entry[ci], true, app);
                    }
                    None => {
                        sync_native_component(comp, &mut entry[ci], false, HASH_APP_OFF);
                    }
                }
            }
        }

        // Disable native panels on doors that opened, locked, or moved out of range.
        if !s.managed.is_empty() {
            s.gone.clear();
            for &door_id in s.managed.keys() {
                if !s.desired.iter().any(|d| d.id == door_id) {
                    s.gone.push(door_id);
                }
            }
            for i in 0..s.gone.len() {
                let door_id = s.gone[i];
                if let Some(visuals) = s.managed.remove(&door_id) {
                    if let Some(door) = find_entity(door_id) {
                        for ci in 0..4 {
                            if visuals[ci].enabled == Some(true) {
                                if let Some(comp) = find_component_hash(&door, NATIVE_PANEL_HASHES[ci]) {
                                    let _ = unsafe { method::<()>(comp.instance, "Toggle", &[Value::Bool(false)]) };
                                }
                            }
                        }
                    }
                }
            }
        }

        // Release all transient component handles before returning (never retain engine handles across frames).
        s.desired.clear();
    });
}

/// Concise dev command diagnostic (`door_panel` in `dev_cmd.rs`).
pub(super) fn dev(_arg: &str) -> String {
    with_state(|s| {
        let pl = player();
        let pl_pos = world_pos(&pl).unwrap_or([0.0; 3]);
        let eye_wp = unsafe { cvr_rig::vrik::hand_body::view_world_pos() };
        let w2m = world_to_model_rot().unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let h_l = hand_world_with_rot(0, w2m).map(|(p, _)| p).unwrap_or([0.0; 3]);
        let h_r = hand_world_with_rot(1, w2m).map(|(p, _)| p).unwrap_or([0.0; 3]);
        let cam_fwd = super::view::camera_axes().ok().flatten().map(|(_, f, _)| f).unwrap_or([0.0; 3]);

        let mag = match &s.magnet {
            Magnet::Idle => String::from("idle"),
            Magnet::Snapped(sn) => format!("snapped(hand={} door=0x{:x} slot={} pull={:.2} trig={})", sn.hand, sn.door_id, sn.slot, sn.pull_x, sn.triggered),
            Magnet::Releasing(rl) => format!("releasing(hand={})", rl.hand),
        };
        let last_open = match s.last_open {
            Some((id, t, ok)) => format!("0x{:x}(ok={},ago={:.2}s)", id, ok, s.time - t),
            None => String::from("none"),
        };
        let mut parts = vec![format!(
            "active={} managed={} disc={} area={} meta={} magnet={} owned162={:.0} last_open={} pl=({:.2},{:.2},{:.2}) eye=({:.2},{:.2},{:.2}) fwd=({:.2},{:.2},{:.2}) hL=({:.2},{:.2},{:.2}) hR=({:.2},{:.2},{:.2})",
            s.active.len(),
            s.managed.len(),
            s.discovered.len(),
            s.area_doors.len(),
            s.meta.len(),
            mag,
            shared(162),
            last_open,
            pl_pos[0], pl_pos[1], pl_pos[2],
            eye_wp[0], eye_wp[1], eye_wp[2],
            cam_fwd[0], cam_fwd[1], cam_fwd[2],
            h_l[0], h_l[1], h_l[2],
            h_r[0], h_r[1], h_r[2],
        )];
        for d in &s.active {
            let k = match d.kind { PanelKind::Green => "GREEN", PanelKind::Red => "RED", PanelKind::None => "NONE" };
            let (wl, _) = target_wrist_world(d.pose.pos, d.pose.rot, 0);
            let (wr, _) = target_wrist_world(d.pose.pos, d.pose.rot, 1);
            parts.push(format!(
                "door=0x{:x}#{}({}) kind={} side={} dist={:.2}m pos=({:.3},{:.3},{:.3}) n=({:.2},{:.2},{:.2}) wristL=({:.3},{:.3},{:.3}) wristR=({:.3},{:.3},{:.3})",
                d.id, d.slot, NATIVE_PANELS[d.slot as usize], k, d.pose.side, d.dist,
                d.pose.pos[0], d.pose.pos[1], d.pose.pos[2],
                d.pose.normal[0], d.pose.normal[1], d.pose.normal[2],
                wl[0], wl[1], wl[2], wr[0], wr[1], wr[2]
            ));
        }
        parts.join(" | ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_interactive() -> DoorFacts {
        DoorFacts {
            is_open: false,
            is_sealed: false,
            is_disabled: false,
            is_busy: false,
            is_lift: false,
            is_unpowered: false,
            is_off: false,
            is_locked: false,
            is_secured: false,
            is_player_authorized: true,
            can_pay: false,
            is_interactive_type: true,
            sc_side_valid: true,
            auth_side_valid: true,
            demo_skillcheck: false,
            eng_skillcheck: false,
        }
    }

    #[test]
    fn prehashed_panel_names_match_cname() {
        for i in 0..4 {
            assert_eq!(NATIVE_PANEL_HASHES[i], CName::hashed(NATIVE_PANELS[i]).0);
        }
        assert_eq!(HASH_DOOR_MESH, CName::hashed("door_mesh").0);
        assert_eq!(HASH_MESH, CName::hashed("mesh").0);
        assert_eq!(HASH_INTERACTION, CName::hashed("interaction").0);
        assert_eq!(HASH_DOOR_CLASS, CName::hashed("Door").0);
        assert_eq!(HASH_APP_GREEN, CName::hashed("green").0);
        assert_eq!(HASH_APP_GREEN_TOUCH, CName::hashed("green_touch").0);
        assert_eq!(HASH_APP_RED, CName::hashed("red").0);
        assert_eq!(HASH_APP_OFF, CName::hashed("off").0);
    }

    #[test]
    fn classify_normal_interactive_door_is_green() {
        assert_eq!(classify_door_pure(&base_interactive()), PanelKind::Green);
    }

    #[test]
    fn classify_body_or_tech_skillcheck_door_is_red_even_if_locked_or_unpowered_or_auto() {
        let mut body_door = base_interactive();
        body_door.demo_skillcheck = true;
        body_door.is_locked = true;
        body_door.is_unpowered = true;
        assert_eq!(classify_door_pure(&body_door), PanelKind::Red);

        let mut tech_door = base_interactive();
        tech_door.eng_skillcheck = true;
        tech_door.is_interactive_type = false;
        assert_eq!(classify_door_pure(&tech_door), PanelKind::Red);

        let mut other_side = base_interactive();
        other_side.demo_skillcheck = true;
        other_side.sc_side_valid = false;
        assert_eq!(classify_door_pure(&other_side), PanelKind::Green);
    }

    #[test]
    fn classify_open_auto_sealed_lift_locked_paid_doors_show_no_panel() {
        let cases: &[(&str, fn(&mut DoorFacts))] = &[
            ("open", |f| f.is_open = true),
            ("sealed", |f| { f.is_sealed = true; f.demo_skillcheck = true; }),
            ("disabled", |f| f.is_disabled = true),
            ("lift", |f| f.is_lift = true),
            ("automatic", |f| f.is_interactive_type = false),
            ("unpowered_no_sc", |f| f.is_unpowered = true),
            ("locked_no_sc", |f| { f.is_locked = true; f.is_player_authorized = false; }),
            ("unauthorized_no_sc", |f| { f.is_secured = true; f.is_player_authorized = false; }),
            ("paid", |f| f.can_pay = true),
        ];
        for &(name, mutate) in cases {
            let mut f = base_interactive();
            mutate(&mut f);
            assert_eq!(classify_door_pure(&f), PanelKind::None, "case {name}");
        }
    }

    #[test]
    fn pose_from_matrix_extracts_side1_and_side2_orthonormal_frames() {
        let m1 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [10.0, 20.0, 1.38, 1.0],
        ];
        let p1 = pose_from_matrix(m1, 1).unwrap();
        assert!((dot(p1.normal, [0.0, -1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!((dot(qrot(p1.rot, [0.0, -1.0, 0.0]), p1.normal) - 1.0).abs() < 1e-6);
        assert!((dot(qrot(p1.rot, [0.0, 0.0, 1.0]), [0.0, 0.0, 1.0]) - 1.0).abs() < 1e-6);

        let m2 = [
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, -1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [10.0, 20.1, 1.38, 1.0],
        ];
        let p2 = pose_from_matrix(m2, 2).unwrap();
        assert!((dot(p2.normal, [0.0, 1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!((dot(qrot(p2.rot, [0.0, -1.0, 0.0]), p2.normal) - 1.0).abs() < 1e-6);
        assert!(dot(cross(qrot(p2.rot, [1.0, 0.0, 0.0]), qrot(p2.rot, [0.0, 1.0, 0.0])), qrot(p2.rot, [0.0, 0.0, 1.0])) > 0.9999);
    }

    #[test]
    fn left_and_right_wrist_targets_and_capture_zone_are_symmetric() {
        let m1 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [10.0, 20.0, 1.22, 1.0],
        ];
        let p = pose_from_matrix(m1, 1).unwrap();
        let (wl, ql) = target_wrist_world(p.pos, p.rot, 0);
        let (wr, qr) = target_wrist_world(p.pos, p.rot, 1);
        assert!(((wl[0] - p.pos[0]) + (wr[0] - p.pos[0])).abs() < 1e-5);
        assert!((wl[1] - wr[1]).abs() < 1e-5);
        assert!((wl[2] - wr[2]).abs() < 1e-5);
        assert!(wl[1] < p.pos[1] - 0.08);
        assert!(hand_in_capture_zone(wl, ql, p.pos, p.rot, 0));
        assert!(hand_in_capture_zone(wr, qr, p.pos, p.rot, 1));
        assert!(!hand_in_capture_zone([p.pos[0], p.pos[1] - 0.55, p.pos[2]], qr, p.pos, p.rot, 1));
    }

    #[test]
    fn capture_to_abort_hysteresis_never_bounces() {
        let m1 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [10.0, 20.0, 1.38, 1.0],
        ];
        let p = pose_from_matrix(m1, 1).unwrap();
        let mut captured = 0usize;
        for side in 0..2 {
            let rots = [
                target_wrist_world(p.pos, p.rot, side).1,
                p.rot,
                qmul(p.rot, [0.0, 0.0, if side == 0 { 0.7071 } else { -0.7071 }, 0.7071]),
            ];
            for &rq in &rots {
                for ix in -4..=4 {
                    for iy in -6..=2 {
                        for iz in -5..=5 {
                            let hw = [p.pos[0] + ix as f64 * 0.03, p.pos[1] + iy as f64 * 0.03, p.pos[2] + iz as f64 * 0.03];
                            if hand_in_capture_zone(hw, rq, p.pos, p.rot, side) {
                                captured += 1;
                                let d = hand_panel_dist(hw, rq, p.pos, p.rot, side);
                                assert!(
                                    d <= 0.095 && d < ABORT_PULL_AWAY - 0.12,
                                    "bounce risk on side {side} at {hw:?}: dist={d:.4} vs abort={ABORT_PULL_AWAY}"
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(captured > 100, "expected plenty of captured test poses, got {captured}");
        let (_, qr) = target_wrist_world(p.pos, p.rot, 1);
        assert!(!hand_in_capture_zone([p.pos[0], p.pos[1] - 0.28, p.pos[2]], qr, p.pos, p.rot, 1));
    }

    #[test]
    fn pose_bone_mirroring_renames_left_to_right_for_all_19_bones() {
        assert_eq!(poses::TOUCH_POSE.len(), 19);
        for &(nm, q) in poses::TOUCH_POSE {
            assert!(nm.starts_with("Left"));
            let rn = poses::bone_name_for_hand(1, nm);
            assert!(rn.starts_with("Right"));
            let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
            assert!((n - 1.0).abs() < 1e-4, "non-unit quat on {nm}: {n}");
        }
    }
}
