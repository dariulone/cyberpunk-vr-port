//! BladeContactPose + Unified 6-DOF BladeHold / PierceRail Servo:
//! 1. Preserves legacy `VRBladePoseOffset` additive pull (<= 10.5 cm, 160 ms fade).
//! 2. Adds per-hand 6-DOF compliant wrist hold (`set_hold` / `clear_hold`) for BOTH Blade Protocol
//!    (`WallPlane`, `FleshPin`, `ImpactDrag`, `FreeDrag`) AND Goal 3 Bone-Local Virtual Penetration Rail
//!    (`PierceRail`), with smooth 110 ms release blending, automatic staleness expiry, and `preserves_combat`
//!    so `VRIK_SolveArm` never collapses combat elbow swivel into relaxed mode while piercing or climbing!
use core::sync::atomic::{AtomicBool, Ordering::*};
pub use cvr_physhands::bp_blade_math::{ConstraintMode, PenetrationEnd, PenetrationTelemetry};
use cvr_physhands::bp_blade_math::{BladeConstraint, Quat as BpQuat, Vec3 as BpVec3};
use red4ext_abi::stack::StackFrame;
use std::sync::Mutex;

extern "C" {
    static g_hasWeaponEquipped: bool;
    static g_isInVehicle: bool;
    static g_menuModeValue: i32;
    fn VRIK_ReadCurrentBodyFrame(worldPosition: *mut f32, worldRotation: *mut f32, trackingYaw: *mut f32) -> bool;
}

#[derive(Clone, Copy)]
struct Pose {
    delta: [f32; 3],
    at: u64,
    side: i32,
}
const NONE: Pose = Pose { delta: [0.0; 3], at: 0, side: -1 };
static PUBLISHED: Mutex<Pose> = Mutex::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Per-hand 6-DOF compliant wrist hold (model space) with smooth release fade.
#[derive(Clone, Copy)]
struct HoldSlot {
    active: bool,
    target_model: [f32; 3],
    rot_model: [f32; 4],
    has_rot: bool,
    /// When true, `rot_model` is a relative model-space DELTA rotation composed onto `raw_r`
    /// (`out_r = nlerp(raw_r, qmul(rot_model, raw_r), rot_blend)`), preserving calibrated wrist bone basis!
    delta_rot: bool,
    /// Compliance blend `0..=1`: `1.0` = pinned to `target_model`, `0.55..0.65` = compliant flesh drag.
    pos_blend: f32,
    rot_blend: f32,
    preserve_combat: bool,
    expires_ms: u64,
    /// Smooth entry blend ramp (prevents frame-1 wrist snap on impact).
    entered_ms: u64,
    /// Smooth release fade-out when cleared (prevents snapping back to controller in 1 frame).
    releasing: bool,
    release_start_ms: u64,
    release_dur_ms: u64,
    last_pos: [f32; 3],
    last_rot: [f32; 4],
}

const HOLD_NONE: HoldSlot = HoldSlot {
    active: false,
    target_model: [0.0; 3],
    rot_model: [0.0, 0.0, 0.0, 1.0],
    has_rot: false,
    delta_rot: false,
    pos_blend: 0.0,
    rot_blend: 0.0,
    preserve_combat: false,
    expires_ms: 0,
    entered_ms: 0,
    releasing: false,
    release_start_ms: 0,
    release_dur_ms: 110,
    last_pos: [0.0; 3],
    last_rot: [0.0, 0.0, 0.0, 1.0],
};

static HOLDS: Mutex<[HoldSlot; 2]> = Mutex::new([HOLD_NONE; 2]);
static HOLD_ACTIVE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static HOLD_COMBAT: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Exact 1-to-1 `climb_bridge.cpp:stopHand` world-space wall pin slot (zero entry ramp sag,
/// transforms into live model space inside `VRIK_ApplyHandStop` via `VRIK_ReadCurrentBodyFrame`,
/// survives Scanner open, 100 ms command lease, 0.95 m reach guard).
#[derive(Clone, Copy)]
struct WallPinSlot {
    active: bool,
    wrist_world: [f32; 3],
    rot_world: [f32; 4],
    expires_ms: u64,
}
const WALL_PIN_NONE: WallPinSlot = WallPinSlot {
    active: false,
    wrist_world: [0.0; 3],
    rot_world: [0.0, 0.0, 0.0, 1.0],
    expires_ms: 0,
};
static WALL_PINS: Mutex<[WallPinSlot; 2]> = Mutex::new([WALL_PIN_NONE; 2]);
static WALL_PIN_ACTIVE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Exact 1-to-1 Blade Protocol 0.9.33 5-mode `BladeConstraint` (`WallStop`, `ImpactDrag`, `FreeDrag`,
/// `FleshPin`, `Penetration` + 45 ms release blend), cooperating alongside `HoldSlot` (`pierce.rs`).
static CONSTRAINTS: Mutex<[BladeConstraint; 2]> = Mutex::new([BladeConstraint::new(), BladeConstraint::new()]);
static CONSTRAINT_ACTIVE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Configure a Blade Protocol `BladeConstraint` on `side` (`-1` clears both hands).
pub fn configure_constraint(
    side: i32,
    mode: ConstraintMode,
    explicit_point_world: Option<[f32; 3]>,
    axis_world: [f32; 3],
    duration_sec: f32,
) -> bool {
    let now = tick_ms();
    let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
    if side < 0 {
        g[0].clear(now, true);
        g[1].clear(now, true);
        CONSTRAINT_ACTIVE[0].store(false, Release);
        CONSTRAINT_ACTIVE[1].store(false, Release);
        return true;
    }
    if side > 1 {
        return false;
    }
    let s = side as usize;
    let ok = g[s].configure(
        mode,
        explicit_point_world.map(BpVec3::from_arr),
        BpVec3::from_arr(axis_world),
        duration_sec,
        now,
    );
    if ok {
        CONSTRAINT_ACTIVE[s].store(true, Release);
    }
    ok
}

/// Clear active `BladeConstraint` on `side` (`-1` clears both) with 45 ms release ease where applicable.
pub fn clear_constraint(side: i32) {
    let now = tick_ms();
    let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
    if side < 0 {
        g[0].clear(now, true);
        g[1].clear(now, true);
    } else if (0..=1).contains(&side) {
        g[side as usize].clear(now, true);
    }
}

/// Peak FreeDrag displacement applied on `side` (`-1.0` when inactive or unsampled).
pub fn applied_drag_peak(side: usize) -> f32 {
    if side >= 2 {
        return -1.0;
    }
    let g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
    if g[side].current_mode() == ConstraintMode::FreeDrag {
        g[side].applied_drag_peak()
    } else {
        -1.0
    }
}

/// Configure a Blade Protocol `Penetration` rail constraint on `side` (`surface_stab.lua` / `katana_penetration.lua`).
#[allow(clippy::too_many_arguments)]
pub fn configure_penetration(
    side: i32,
    anchor_or_shift_world: [f32; 3],
    axis_world: [f32; 3],
    initial_depth: f32,
    hardness: f32,
    max_depth: f32,
    duration_sec: f32,
    relative_shift: bool,
) -> bool {
    if !(0..=1).contains(&side) {
        return false;
    }
    let now = tick_ms();
    let s = side as usize;
    let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
    let ok = g[s].configure_penetration(
        BpVec3::from_arr(anchor_or_shift_world),
        BpVec3::from_arr(axis_world),
        initial_depth,
        hardness,
        max_depth,
        duration_sec,
        now,
        relative_shift,
    );
    if ok {
        CONSTRAINT_ACTIVE[s].store(true, Release);
    }
    ok
}

/// The rail `configure_penetration` has just laid is that of a blade already in place: its handle wants the wrist there.
pub fn seat_penetration(side: usize, wrist: [f32; 3], turn: [f32; 4]) {
    if side < 2 {
        let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
        g[side].seat_penetration(BpVec3::from_arr(wrist), BpQuat::from_arr(turn));
    }
}

/// The blade turns with a body about its wound: `BladeConstraint::carry_penetration`.
pub fn carry_penetration(side: usize, entry: [f32; 3], turn: [f32; 4], loose: f32) {
    if side < 2 {
        let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
        g[side].carry_penetration(BpVec3::from_arr(entry), BpQuat::from_arr(turn), loose);
    }
}

/// Read live penetration rail telemetry (`depth`, `slip_speed`, `tension`, `active`, `end`, `twist`, `pull`) on `side`.
pub fn penetration_telemetry(side: usize) -> PenetrationTelemetry {
    if side >= 2 {
        return PenetrationTelemetry::default();
    }
    let now = tick_ms();
    CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner())[side].penetration_telemetry(now)
}

/// Current `ConstraintMode` active on `side`.
pub fn constraint_mode(side: usize) -> ConstraintMode {
    if side >= 2 {
        return ConstraintMode::Off;
    }
    CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner())[side].current_mode()
}

/// Apply Blade Protocol `BladeConstraint` in `VRIK_ApplyHandStop` (`climb_bridge.cpp:516-558`).
/// Uses `raw_model` for `FleshPin`/`FreeDrag`/`Penetration` and `post_model` (post-PhysHands) for `WallStop`/`ImpactDrag`.
pub unsafe fn apply_constraint(
    side: i32,
    raw_model: [f32; 3],
    post_model: [f32; 3],
    raw_rot_model: [f32; 4],
    out_target: &mut [f32; 3],
    out_rot: &mut [f32; 4],
) -> bool {
    if !(0..=1).contains(&side) {
        return false;
    }
    let s = side as usize;
    if !CONSTRAINT_ACTIVE[s].load(Acquire) {
        return false;
    }
    if g_isInVehicle || g_menuModeValue != 0 {
        clear_constraint(side);
        CONSTRAINT_ACTIVE[s].store(false, Release);
        return false;
    }
    let mut body_pos = [0.0f32; 3];
    let mut body_rot = [0.0f32; 4];
    let mut yaw = 0.0f32;
    if !VRIK_ReadCurrentBodyFrame(body_pos.as_mut_ptr(), body_rot.as_mut_ptr(), &mut yaw) {
        return false;
    }
    let now = tick_ms();
    let raw_off = crate::math::quat_rotate_vec(&body_rot, &raw_model);
    let post_off = crate::math::quat_rotate_vec(&body_rot, &post_model);
    let raw_world = BpVec3::new(body_pos[0] + raw_off[0], body_pos[1] + raw_off[1], body_pos[2] + raw_off[2]);
    let post_world = BpVec3::new(body_pos[0] + post_off[0], body_pos[1] + post_off[1], body_pos[2] + post_off[2]);
    let raw_world_rot = Some(BpQuat::from_arr(qmul_xyzw(body_rot, raw_rot_model)));

    let pose = {
        let mut g = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
        let mode = g[s].current_mode();
        let input = match mode {
            ConstraintMode::FleshPin | ConstraintMode::FreeDrag | ConstraintMode::Penetration => raw_world,
            _ => post_world,
        };
        let ext = if mode == ConstraintMode::FreeDrag {
            super::mantis_playback::arm_extension(s, now)
        } else {
            0.0
        };
        let res = g[s].apply_pose(input, raw_world_rot, now, ext);
        if res.is_none() && g[s].current_mode() == ConstraintMode::Off {
            CONSTRAINT_ACTIVE[s].store(false, Release);
        }
        res
    };
    let Some(constrained) = pose else { return false };
    let inv_body = [-body_rot[0], -body_rot[1], -body_rot[2], body_rot[3]];
    let rel_w = [
        constrained.position.x - body_pos[0],
        constrained.position.y - body_pos[1],
        constrained.position.z - body_pos[2],
    ];
    let wrist_m = crate::math::quat_rotate_vec(&inv_body, &rel_w);
    if !finite3(wrist_m) {
        return false;
    }
    let dx = wrist_m[0] - raw_model[0];
    let dy = wrist_m[1] - raw_model[1];
    let dz = wrist_m[2] - raw_model[2];
    if (dx * dx + dy * dy + dz * dz).sqrt() > BladeConstraint::MAX_PULL_OFF {
        return false;
    }
    *out_target = wrist_m;
    if let Some(rq) = constrained.rotation {
        *out_rot = qmul_xyzw(inv_body, rq.to_arr());
    }
    true
}

/// `apply_constraint` while the world is slowed: only for a blade that is in something.
pub unsafe fn apply_constraint_slowed(side: i32, target: &mut [f32; 3], rot: &mut [f32; 4]) -> bool {
    let holds = (0..=1).contains(&side)
        && CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner())[side as usize].runs_in_slow_motion();
    let (raw, raw_rot) = (*target, *rot);
    holds && apply_constraint(side, raw, raw, raw_rot, target, rot)
}

/// Set a world-space Blade Protocol wall pin (`anchor - pin.offset + pin.correction`, `pin.rotation`).
/// Transformed to live model space inside `VRIK_ApplyHandStop` with zero entry lag.
pub fn set_wall_pin_world(side: usize, wrist_world: [f32; 3], rot_world: [f32; 4], ttl_ms: u64) {
    if side >= 2
        || !wrist_world.iter().all(|v| v.is_finite())
        || !rot_world.iter().all(|v| v.is_finite())
    {
        return;
    }
    let n = (rot_world[0] * rot_world[0]
        + rot_world[1] * rot_world[1]
        + rot_world[2] * rot_world[2]
        + rot_world[3] * rot_world[3])
        .sqrt();
    if n < 0.5 {
        return;
    }
    let q = [rot_world[0] / n, rot_world[1] / n, rot_world[2] / n, rot_world[3] / n];
    let now = tick_ms();
    let mut g = WALL_PINS.lock().unwrap_or_else(|e| e.into_inner());
    g[side] = WallPinSlot {
        active: true,
        wrist_world,
        rot_world: q,
        expires_ms: now.saturating_add(ttl_ms.clamp(40, 250)),
    };
    WALL_PIN_ACTIVE[side].store(true, Release);
}

/// Immediately clear a Blade Protocol wall pin on `side`.
pub fn clear_wall_pin(side: usize) {
    if side >= 2 {
        return;
    }
    let mut g = WALL_PINS.lock().unwrap_or_else(|e| e.into_inner());
    g[side] = WALL_PIN_NONE;
    WALL_PIN_ACTIVE[side].store(false, Release);
}

/// True while a Blade Protocol wall pin is currently active on `side`.
pub fn is_wall_pinned(side: usize) -> bool {
    side < 2 && WALL_PIN_ACTIVE[side].load(Acquire)
}

/// True while either a wall pin OR a 6-DOF hold (including release fade) is active on `side`.
pub fn is_holding_or_releasing(side: usize) -> bool {
    side < 2 && (WALL_PIN_ACTIVE[side].load(Acquire) || HOLD_ACTIVE[side].load(Acquire))
}

/// Apply live world-space `WallPin` onto `(target, hand_rot)` in model space (`climb_bridge.cpp:408-417`).
/// Persists across Scanner open so V stays anchored to a wall while scanning/quickhacking.
pub unsafe fn apply_wall_pin(side: i32, target: *mut f32, hand_rot: *mut f32) -> bool {
    if !(0..=1).contains(&side) || target.is_null() {
        return false;
    }
    let s = side as usize;
    if !WALL_PIN_ACTIVE[s].load(Acquire) {
        return false;
    }
    if g_isInVehicle || g_menuModeValue != 0 {
        clear_wall_pin(s);
        return false;
    }
    let now = tick_ms();
    let slot = {
        let mut g = WALL_PINS.lock().unwrap_or_else(|e| e.into_inner());
        if !g[s].active || now > g[s].expires_ms {
            g[s] = WALL_PIN_NONE;
            WALL_PIN_ACTIVE[s].store(false, Release);
            return false;
        }
        g[s]
    };
    let mut body_pos = [0.0f32; 3];
    let mut body_rot = [0.0f32; 4];
    let mut yaw = 0.0f32;
    if !VRIK_ReadCurrentBodyFrame(body_pos.as_mut_ptr(), body_rot.as_mut_ptr(), &mut yaw) {
        return false;
    }
    let inv_body = [-body_rot[0], -body_rot[1], -body_rot[2], body_rot[3]];
    let rel_w = [
        slot.wrist_world[0] - body_pos[0],
        slot.wrist_world[1] - body_pos[1],
        slot.wrist_world[2] - body_pos[2],
    ];
    let wrist_m = crate::math::quat_rotate_vec(&inv_body, &rel_w);
    if !finite3(wrist_m) {
        return false;
    }
    let cur = [*target, *target.add(1), *target.add(2)];
    let dx = wrist_m[0] - cur[0];
    let dy = wrist_m[1] - cur[1];
    let dz = wrist_m[2] - cur[2];
    if (dx * dx + dy * dy + dz * dz).sqrt() > 0.95 {
        return false;
    }
    *target = wrist_m[0];
    *target.add(1) = wrist_m[1];
    *target.add(2) = wrist_m[2];
    if !hand_rot.is_null() {
        let rot_m = qmul_xyzw(inv_body, slot.rot_world);
        *hand_rot = rot_m[0];
        *hand_rot.add(1) = rot_m[1];
        *hand_rot.add(2) = rot_m[2];
        *hand_rot.add(3) = rot_m[3];
    }
    true
}

fn tick_ms() -> u64 {
    // SAFETY: a plain OS call.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && (v[0].abs() + v[1].abs() + v[2].abs()) < 10.0
}

fn qmul_xyzw(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let mut o = [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ];
    let n = (o[0] * o[0] + o[1] * o[1] + o[2] * o[2] + o[3] * o[3]).sqrt();
    if n > 1e-6 {
        for c in &mut o {
            *c /= n;
        }
    } else {
        o = [0.0, 0.0, 0.0, 1.0];
    }
    o
}

fn nlerp_quat(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let s = if dot < 0.0 { -1.0 } else { 1.0 };
    let mut out = [
        a[0] + (b[0] * s - a[0]) * t,
        a[1] + (b[1] * s - a[1]) * t,
        a[2] + (b[2] * s - a[2]) * t,
        a[3] + (b[3] * s - a[3]) * t,
    ];
    let n = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if n > 1e-6 {
        for c in &mut out {
            *c /= n;
        }
    } else {
        out = [0.0, 0.0, 0.0, 1.0];
    }
    out
}

/// Smooth C1 entry ramp (`0.35 -> 1.00` over `35 ms`) so frame-1 blade-pierce holds seat cleanly without an arm pop.
pub fn entry_ramp_factor(elapsed_ms: u64) -> f32 {
    const RAMP_MS: f32 = 35.0;
    let u = (elapsed_ms as f32 / RAMP_MS).clamp(0.0, 1.0);
    let smooth = u * u * (3.0 - 2.0 * u);
    0.35 + 0.65 * smooth
}

/// Set a per-hand 6-DOF compliant model-space wrist hold (auto-expires after `ttl_ms`).
#[allow(clippy::too_many_arguments)]
pub fn set_hold(
    side: usize,
    target_model: [f32; 3],
    rot_model: Option<[f32; 4]>,
    pos_blend: f32,
    rot_blend: f32,
    preserve_combat: bool,
    ttl_ms: u64,
) {
    if side >= 2 || !finite3(target_model) {
        return;
    }
    let now = tick_ms();
    let (has_rot, rq) = match rot_model {
        Some(q) if q[0].is_finite() && q[1].is_finite() && q[2].is_finite() && q[3].is_finite() => {
            let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
            if n > 0.1 {
                (true, [q[0] / n, q[1] / n, q[2] / n, q[3] / n])
            } else {
                (false, [0.0, 0.0, 0.0, 1.0])
            }
        }
        _ => (false, [0.0, 0.0, 0.0, 1.0]),
    };
    let mut g = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut g[side];
    if !slot.active {
        slot.entered_ms = now;
    }
    slot.active = true;
    slot.target_model = target_model;
    slot.rot_model = rq;
    slot.has_rot = has_rot;
    slot.delta_rot = false;
    slot.pos_blend = pos_blend.clamp(0.0, 1.0);
    slot.rot_blend = rot_blend.clamp(0.0, 1.0);
    slot.preserve_combat = preserve_combat;
    slot.expires_ms = now.saturating_add(ttl_ms.clamp(40, 500));
    slot.releasing = false;
    slot.last_pos = target_model;
    slot.last_rot = rq;
    HOLD_ACTIVE[side].store(true, Release);
    HOLD_COMBAT[side].store(preserve_combat, Release);
}

/// Set a per-hand 6-DOF compliant wrist hold from WORLD-space target position + optional WORLD-space
/// DELTA rotation (`delta_rot_world`), preserving 100% of VRIK's calibrated wrist bone orientation
/// when the blade is inside the angular wiggle cone while physically resisting prying/twisting outside!
#[allow(clippy::too_many_arguments)]
pub fn set_hold_world_delta_rot(
    side: usize,
    target_world: [f32; 3],
    delta_rot_world: Option<[f32; 4]>,
    pos_blend: f32,
    rot_blend: f32,
    preserve_combat: bool,
    ttl_ms: u64,
) {
    if side >= 2 {
        return;
    }
    // SAFETY: reads the exact view/cam frame pair published for VRHandStop / VRWorldToModel.
    let Some(target_model) = (unsafe { super::hand_body::world_to_model_pos(target_world) }) else {
        return;
    };
    if !finite3(target_model) {
        return;
    }
    let delta_model = delta_rot_world.and_then(|dq| {
        if dq.iter().all(|v| v.is_finite()) {
            unsafe { super::hand_body::world_delta_to_model_rot(dq) }
        } else {
            None
        }
    });
    let (has_rot, rq) = match delta_model {
        Some(q) => (true, q),
        None => (false, [0.0, 0.0, 0.0, 1.0]),
    };
    let now = tick_ms();
    let mut g = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut g[side];
    if !slot.active {
        slot.entered_ms = now;
    }
    slot.active = true;
    slot.target_model = target_model;
    slot.rot_model = rq;
    slot.has_rot = has_rot;
    slot.delta_rot = true;
    slot.pos_blend = pos_blend.clamp(0.0, 1.0);
    slot.rot_blend = rot_blend.clamp(0.0, 1.0);
    slot.preserve_combat = preserve_combat;
    slot.expires_ms = now.saturating_add(ttl_ms.clamp(40, 500));
    slot.releasing = false;
    slot.last_pos = target_model;
    slot.last_rot = rq;
    HOLD_ACTIVE[side].store(true, Release);
    HOLD_COMBAT[side].store(preserve_combat, Release);
}

/// Set a per-hand 6-DOF compliant wrist hold from WORLD-space coordinates `(target_world, rot_world)`,
/// converting cleanly into exact `VRIK_ApplyHandStop` model space via `hand_body::world_to_model_pos`!
#[allow(clippy::too_many_arguments)]
pub fn set_hold_world(
    side: usize,
    target_world: [f32; 3],
    rot_world: Option<[f32; 4]>,
    pos_blend: f32,
    rot_blend: f32,
    preserve_combat: bool,
    ttl_ms: u64,
) {
    // SAFETY: reads the exact view/cam frame pair published for VRHandStop / VRWorldToModel.
    let Some(target_model) = (unsafe { super::hand_body::world_to_model_pos(target_world) }) else {
        return;
    };
    let rot_model = rot_world.and_then(|rw| unsafe { super::hand_body::world_to_model_rot(rw) });
    set_hold(side, target_model, rot_model, pos_blend, rot_blend, preserve_combat, ttl_ms);
}

/// Release a hand's 6-DOF hold with a smooth fade-out (`fade_ms`, e.g. 110 ms) back to 1:1 controller tracking.
pub fn clear_hold(side: usize, fade_ms: u64) {
    if side >= 2 {
        return;
    }
    let now = tick_ms();
    let mut g = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut g[side];
    if slot.active && fade_ms > 0 {
        slot.active = false;
        slot.releasing = true;
        slot.release_start_ms = now;
        slot.release_dur_ms = fade_ms.clamp(20, 260);
        HOLD_COMBAT[side].store(false, Release);
    } else {
        *slot = HOLD_NONE;
        HOLD_ACTIVE[side].store(false, Release);
        HOLD_COMBAT[side].store(false, Release);
    }
}

/// Hard-clear both hands immediately (used on detach / scene change / menu).
pub fn clear_all_holds() {
    let mut g = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    *g = [HOLD_NONE; 2];
    let mut wp = WALL_PINS.lock().unwrap_or_else(|e| e.into_inner());
    *wp = [WALL_PIN_NONE; 2];
    let mut cs = CONSTRAINTS.lock().unwrap_or_else(|e| e.into_inner());
    *cs = [BladeConstraint::new(), BladeConstraint::new()];
    for s in 0..2 {
        HOLD_ACTIVE[s].store(false, Release);
        HOLD_COMBAT[s].store(false, Release);
        WALL_PIN_ACTIVE[s].store(false, Release);
        CONSTRAINT_ACTIVE[s].store(false, Release);
    }
}

/// True while a combat `BladeHold`, `PierceRail`, or `WallPin` is active on `side` (keeps combat elbow swivel alive in `arm.rs`).
pub fn preserves_combat(side: usize) -> bool {
    side < 2 && (HOLD_COMBAT[side].load(Acquire) || WALL_PIN_ACTIVE[side].load(Acquire))
}

/// Apply active 6-DOF compliant `BladeHold` / `PierceRail` onto `(target, handRot)` in `VRIK_ApplyHandStop`.
/// Returns `true` when this hold owns the wrist (suppressing competing PhysHands world bounce).
pub unsafe fn apply_hold(side: i32, target: *mut f32, hand_rot: *mut f32) -> bool {
    if !(0..=1).contains(&side) || target.is_null() {
        return false;
    }
    let s = side as usize;
    if !HOLD_ACTIVE[s].load(Acquire) {
        return false;
    }
    if g_isInVehicle || g_menuModeValue != 0 {
        clear_hold(s, 0);
        return false;
    }
    let now = tick_ms();
    let mut g = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut g[s];
    if slot.active && now > slot.expires_ms {
        slot.active = false;
        slot.releasing = true;
        slot.release_start_ms = now;
        slot.release_dur_ms = 110;
        HOLD_COMBAT[s].store(false, Release);
    }
    let (pos_w, rot_w, hold_p, hold_r, has_r, is_delta_r, owns) = if slot.active {
        let ramp = entry_ramp_factor(now.saturating_sub(slot.entered_ms));
        (slot.pos_blend * ramp, slot.rot_blend * ramp, slot.target_model, slot.rot_model, slot.has_rot, slot.delta_rot, slot.pos_blend >= 0.45)
    } else if slot.releasing {
        let elapsed = now.saturating_sub(slot.release_start_ms);
        if elapsed >= slot.release_dur_ms {
            *slot = HOLD_NONE;
            HOLD_ACTIVE[s].store(false, Release);
            HOLD_COMBAT[s].store(false, Release);
            return false;
        }
        let u = 1.0 - (elapsed as f32 / slot.release_dur_ms as f32);
        let smooth = u * u * (3.0 - 2.0 * u);
        (slot.pos_blend * smooth, slot.rot_blend * smooth, slot.last_pos, slot.last_rot, slot.has_rot, slot.delta_rot, false)
    } else {
        HOLD_ACTIVE[s].store(false, Release);
        HOLD_COMBAT[s].store(false, Release);
        return false;
    };
    let raw_p = [*target, *target.add(1), *target.add(2)];
    let out_p = [
        raw_p[0] + (hold_p[0] - raw_p[0]) * pos_w,
        raw_p[1] + (hold_p[1] - raw_p[1]) * pos_w,
        raw_p[2] + (hold_p[2] - raw_p[2]) * pos_w,
    ];
    if finite3(out_p) {
        *target = out_p[0];
        *target.add(1) = out_p[1];
        *target.add(2) = out_p[2];
        slot.last_pos = out_p;
    }
    if has_r && !hand_rot.is_null() && rot_w > 1e-3 {
        let raw_r = [*hand_rot, *hand_rot.add(1), *hand_rot.add(2), *hand_rot.add(3)];
        let target_r = if is_delta_r { qmul_xyzw(hold_r, raw_r) } else { hold_r };
        let out_r = nlerp_quat(raw_r, target_r, rot_w);
        *hand_rot = out_r[0];
        *hand_rot.add(1) = out_r[1];
        *hand_rot.add(2) = out_r[2];
        *hand_rot.add(3) = out_r[3];
        if !is_delta_r {
            slot.last_rot = out_r;
        }
    }
    owns
}

/// VRBladePoseOffset(side, modelOffset) -> Bool: the blade's pull on that hand (model space, at most 10.5 cm), w > 0.5
/// to accept; anything else clears it.
#[no_mangle]
pub unsafe extern "C" fn VRBladePoseOffset(_this: *mut core::ffi::c_void, frame: *mut StackFrame, out: *mut bool, _: i64) {
    let (mut side, mut d) = (-1i32, [0.0f32; 4]);
    if let Some(frame) = frame.as_mut() {
        frame.get_parameter(&mut side);
        frame.get_parameter(&mut d);
        frame.finish_params();
    }
    let accepted = publish(side, d);
    if !out.is_null() {
        *out = accepted;
    }
}

/// The pull published (the native's body, for the blade's own script in Rust): accepted for a side, w > 0.5 and at
/// most 10.5 cm; anything else clears it.
pub fn publish(side: i32, d: [f32; 4]) -> bool {
    let m2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let accepted = (0..=1).contains(&side) && d[3] > 0.5 && m2.is_finite() && m2 <= 0.011;
    let mut p = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
    *p = if accepted { Pose { delta: [d[0], d[1], d[2]], at: tick_ms(), side } } else { NONE };
    ACTIVE.store(accepted, Release);
    accepted
}

/// ApplyPose: the blade's published pull added to the weapon hand's target, fading out 160 ms after it was given.
pub unsafe fn apply_pose(side: i32, target: *mut f32) {
    if !ACTIVE.load(Acquire)
        || !g_hasWeaponEquipped
        || g_isInVehicle
        || g_menuModeValue != 0
        || super::cyberware::cvr_cyberware_selected_kind() != 5
        || side != (if super::weapon_arm::cvr_anim_weapon_in_left_hand() { 0 } else { 1 })
    {
        return;
    }
    let p = *PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
    let age = tick_ms().wrapping_sub(p.at);
    if p.side != side || age >= 160 {
        return;
    }
    let fade = 1.0f32.min((160 - age) as f32 / 80.0);
    for i in 0..3 {
        *target.add(i) += p.delta[i] * fade;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_rot_identity_preserves_calibrated_wrist_quat_exactly() {
        let wrist = [0.25, -0.5, 0.35, 0.75332596];
        let id = [0.0, 0.0, 0.0, 1.0];
        let applied = qmul_xyzw(id, wrist);
        let blended = nlerp_quat(wrist, applied, 0.65);
        for i in 0..4 {
            assert!((blended[i] - wrist[i]).abs() < 1e-5);
        }
    }

    #[test]
    fn delta_rot_applies_controlled_rotation_blend() {
        let raw = [0.0, 0.0, 0.0, 1.0];
        // 30 deg around Z
        let half = (30.0f32).to_radians() * 0.5;
        let dq = [0.0, 0.0, half.sin(), half.cos()];
        let target = qmul_xyzw(dq, raw);
        let half_blend = nlerp_quat(raw, target, 0.5);
        // Should be ~15 deg around Z
        let ang = 2.0 * half_blend[2].atan2(half_blend[3]).to_degrees();
        assert!((ang - 15.0).abs() < 0.25, "expected ~15 deg, got {ang}");
    }

    #[test]
    fn entry_ramp_factor_smoothly_eases_without_frame1_snap() {
        assert!((entry_ramp_factor(0) - 0.35).abs() < 1e-4);
        assert!(entry_ramp_factor(17) > 0.60 && entry_ramp_factor(17) < 0.75);
        assert!((entry_ramp_factor(35) - 1.0).abs() < 1e-4);
        assert!((entry_ramp_factor(120) - 1.0).abs() < 1e-4);
    }
}
