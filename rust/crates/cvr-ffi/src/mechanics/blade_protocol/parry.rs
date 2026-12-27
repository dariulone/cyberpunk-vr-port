//! Blade Protocol VR 1-to-1 3D Physical Melee Parry, X-Cross-Guard & Bullet Deflection
//! (`parry.lua` + `parry_deflect.reds`).
//!
//! Zero Lua <-> Redscript cross-VM sync! Blade segments & guard flags live in a lock-free/Mutex
//! Rust snapshot updated once per frame and consumed directly inside `DamageSystem.ModifyHitData`
//! and `DamageSystem.ProcessBlockAndDeflect` hooks.
//!
//! Preserves all CyberpunkVRPort contracts:
//! - Every resolved melee block/parry or bullet block/deflect invokes `vr_perks::notify_player_guard_hit`
//!   (#7 Kinetic Absorption, #8 Clapback, #25 Seeing Double) + `VRHapticEvent` + `melee_slot_lock::notify_bullet_block`.
//! - Shotgun anti-spam cap: max 2 reflected projectiles per 80 ms while still blocking all pellets.
//! - Flat-screen LT block/deflect suppressed strictly while 3D physical blade guard owns parry.

use super::{
    closest_segments, cross3, dot3, len3, norm3, play_haptic, play_sound, spawn_fx_simple, sub3,
    v3_add, v3_mul, BladeGeom, Config,
};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::Call;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const SHOTGUN_BURST_WINDOW: f64 = 0.08;
const SHOTGUN_MAX_REFLECTS: u32 = 2;
const PARRY_SWING_SPEED: f32 = 1.8;
const PARRY_SWING_WINDOW: f64 = 0.14;
const CROSS_MAX_DIST: f32 = 0.12;
const GUARD_STALE_SECS: f64 = 0.30;

/// Exact `parry.lua:284-290` per-kind haptic amplitude, duration (ms), and ImpactDrag hold (ms).
const HAPTIC_SPEC: [(f32, f32, u64); 5] = [
    (0.65, 65.0, 60),  // 1: melee_block
    (0.95, 110.0, 85), // 2: melee_parry
    (0.45, 38.0, 30),  // 3: bullet_block
    (0.62, 50.0, 35),  // 4: bullet_deflect
    (0.85, 75.0, 45),  // 5: bullet_parry
];

const FX_SPARK_HEAVY: &str = "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_chainsword.effect";
const FX_SPARK_LIGHT: &str = "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect";
const FX_ELEM_THERMAL: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\w_mantis_blade_thermal_trail.effect";
const FX_ELEM_ELECTRIC: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\w_mantis_blade_electric_trail.effect";
const FX_ELEM_CHEMICAL: &str = "base\\fx\\weapons\\cyberware\\mantisblades\\w_mantis_blade_chemical_trail.effect";
const MAX_SPARKS: usize = 3;
const SPARK_LIFE: f32 = 0.20;

struct ActiveParrySpark {
    handle: Handle,
    remaining: f32,
}
// SAFETY: FxInstance handles are created and killed strictly on game main thread.
unsafe impl Send for ActiveParrySpark {}
static ACTIVE_SPARKS: Mutex<Vec<ActiveParrySpark>> = Mutex::new(Vec::new());

fn age_parry_sparks(dt: f32) {
    if let Ok(mut list) = ACTIVE_SPARKS.lock() {
        let mut i = 0;
        while i < list.len() {
            list[i].remaining -= dt;
            if list[i].remaining <= 0.0 {
                let s = list.remove(i);
                if !s.handle.is_null() {
                    rt::call(&s.handle, "Kill", &[]);
                }
            } else {
                i += 1;
            }
        }
    }
}

fn kill_all_parry_sparks() {
    if let Ok(mut list) = ACTIVE_SPARKS.lock() {
        for s in list.drain(..) {
            if !s.handle.is_null() {
                rt::call(&s.handle, "Kill", &[]);
            }
        }
    }
}

fn spawn_tracked_parry_spark(path: &str, pos: [f32; 3], dir: [f32; 3]) {
    let Some(h) = spawn_fx_simple(path, pos, dir) else { return };
    if let Ok(mut list) = ACTIVE_SPARKS.lock() {
        if list.len() >= MAX_SPARKS {
            let old = list.remove(0);
            if !old.handle.is_null() {
                rt::call(&old.handle, "Kill", &[]);
            }
        }
        list.push(ActiveParrySpark { handle: h, remaining: SPARK_LIFE });
    }
}

static OWNS_PARRY: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn owns_parry() -> bool {
    OWNS_PARRY.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Default)]
pub struct GuardBlade {
    pub open: bool,
    pub in_front: bool,
    pub guard: bool,
    pub parry: bool,
    pub base: [f32; 3],
    pub tip: [f32; 3],
    pub normal: [f32; 3],
    pub speed: f32,
    pub transverse_speed: f32,
}

#[derive(Clone, Copy)]
struct HandledHit {
    hit_ptr: usize,
    kind: i32, // 1=melee_block, 2=melee_parry, 3=bullet_block, 4=bullet_deflect, 5=bullet_parry
    side: i32, // 1=left, 2=right, 3=cross_guard
    cross_guard: bool,
    blade_pos: [f32; 3],
    out_dir: [f32; 3],
}

#[derive(Default)]
struct ParryShared {
    enabled: bool,
    bullet_enabled: bool,
    bullet_require_perk: bool,
    aim_mode: i32, // 0=Hybrid, 1=PureAngle, 2=AutoToShooter
    stamina_enabled: bool,
    updated_at: f64,
    blades: [GuardBlade; 2],
    swinging: [bool; 2],
    prev_guard: [bool; 2],
    guard_cue_at: [f64; 2],
    parry_until: [f64; 2],
    cross_guard: bool,
    handled: Option<HandledHit>,
    last_sound_at: f64,
    last_reflect_at: f64,
    reflect_burst: u32,
    pub melee_parry_count: u32,
    pub melee_block_count: u32,
    pub bullet_deflect_count: u32,
    pub heat_bumps: [f32; 2],
    pub elements: [&'static str; 2],
}

static PARRY: Mutex<ParryShared> = Mutex::new(ParryShared {
    enabled: false,
    bullet_enabled: false,
    bullet_require_perk: false,
    aim_mode: 0,
    stamina_enabled: true,
    updated_at: -10.0,
    blades: [
        GuardBlade {
            open: false, in_front: false, guard: false, parry: false,
            base: [0.0; 3], tip: [0.0; 3], normal: [0.0; 3], speed: 0.0, transverse_speed: 0.0,
        },
        GuardBlade {
            open: false, in_front: false, guard: false, parry: false,
            base: [0.0; 3], tip: [0.0; 3], normal: [0.0; 3], speed: 0.0, transverse_speed: 0.0,
        },
    ],
    swinging: [false; 2],
    prev_guard: [false; 2],
    guard_cue_at: [-10.0; 2],
    parry_until: [0.0; 2],
    cross_guard: false,
    handled: None,
    last_sound_at: -10.0,
    last_reflect_at: -10.0,
    reflect_burst: 0,
    melee_parry_count: 0,
    melee_block_count: 0,
    bullet_deflect_count: 0,
    heat_bumps: [0.0; 2],
    elements: ["physical", "physical"],
});

pub fn clear_guard_and_sparks() {
    OWNS_PARRY.store(false, Ordering::Release);
    kill_all_parry_sparks();
    if let Ok(mut p) = PARRY.lock() {
        p.enabled = false;
        p.cross_guard = false;
        p.blades = [GuardBlade::default(); 2];
        p.swinging = [false; 2];
        p.prev_guard = [false; 2];
        p.parry_until = [0.0; 2];
        p.handled = None;
    }
}

pub fn reset() {
    OWNS_PARRY.store(false, Ordering::Release);
    kill_all_parry_sparks();
    if let Ok(mut p) = PARRY.lock() {
        *p = ParryShared::default();
        p.stamina_enabled = true;
        p.elements = ["physical", "physical"];
        p.guard_cue_at = [-10.0; 2];
        p.last_sound_at = -10.0;
        p.last_reflect_at = -10.0;
    }
}

pub fn stats() -> (u32, u32, u32, bool) {
    let p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
    (p.melee_parry_count, p.melee_block_count, p.bullet_deflect_count, p.cross_guard)
}

pub fn take_heat_bumps() -> [f32; 2] {
    let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
    let out = p.heat_bumps;
    p.heat_bumps = [0.0; 2];
    out
}

/// Active parry window per side (used by `deploy.rs::motion_mode` matching `init.lua:4995-4996`).
pub fn is_parrying(now: f64) -> [bool; 2] {
    let p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
    [now < p.parry_until[0], now < p.parry_until[1]]
}

#[inline]
fn horiz_norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if l > 1e-4 {
        [v[0] / l, v[1] / l, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Exact `parry.lua:103-117` blade flat normal perpendicular to `[base -> tip]` facing `fwd`.
pub fn blade_normal(base: [f32; 3], tip: [f32; 3], fwd: [f32; 3]) -> [f32; 3] {
    let raw_axis = sub3(tip, base);
    let f = if len3(fwd) > 1e-5 { norm3(fwd) } else { [0.0, 1.0, 0.0] };
    if len3(raw_axis) < 1e-5 {
        return f;
    }
    let axis = norm3(raw_axis);
    let proj = dot3(f, axis);
    let perp = [f[0] - axis[0] * proj, f[1] - axis[1] * proj, f[2] - axis[2] * proj];
    let mut n = if len3(perp) > 1e-5 {
        norm3(perp)
    } else {
        let c = cross3(axis, [0.0, 0.0, 1.0]);
        if len3(c) > 1e-5 { norm3(c) } else { [0.0, 1.0, 0.0] }
    };
    if dot3(n, f) < 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    n
}

/// Update live 3D blade guard geometry once per frame from `blade_protocol::tick` (`parry.lua:120-405`).
#[allow(clippy::too_many_arguments)]
pub fn update_guard_state(
    cfg: &Config,
    blades: &[Option<BladeGeom>; 2],
    prev_blades: &[Option<BladeGeom>; 2],
    body_delta: [f32; 3],
    player_pos: [f32; 3],
    head_pos: [f32; 3],
    head_fwd: [f32; 3],
    elements: [&'static str; 2],
    dt: f32,
    now: f64,
) {
    age_parry_sparks(dt);
    let enabled = cfg.enabled.load(Ordering::Relaxed) && cfg.parry_enabled.load(Ordering::Relaxed);
    // Exclude knives from 3D blade guard (exact `init.lua:4864`).
    let guard_blades = [
        blades[0].filter(|b| !b.is_knife),
        blades[1].filter(|b| !b.is_knife),
    ];
    let any_open = guard_blades[0].is_some() || guard_blades[1].is_some();
    if !enabled || !any_open {
        OWNS_PARRY.store(false, Ordering::Release);
        if let Ok(mut p) = PARRY.lock() {
            p.enabled = false;
            p.cross_guard = false;
            p.blades = [GuardBlade::default(); 2];
            p.swinging = [false; 2];
            p.prev_guard = [false; 2];
            p.parry_until = [0.0; 2];
        }
        return;
    }

    let hf = horiz_norm(head_fwd);
    let origin = [head_pos[0], head_pos[1], head_pos[2] - 0.30];
    let floor_z = player_pos[2];
    let top_z = head_pos[2];

    let mut gb = [GuardBlade::default(); 2];
    let mut axes = [[0.0f32, 1.0, 0.0]; 2];
    for side in 0..2 {
        if let Some(b) = guard_blades[side] {
            let mid = v3_mul(v3_add(b.base, b.tip), 0.5);
            let axis = if len3(sub3(b.tip, b.base)) > 1e-5 {
                norm3(sub3(b.tip, b.base))
            } else {
                hf
            };
            axes[side] = axis;
            let rel = sub3(mid, origin);
            let fwd_dist = rel[0] * hf[0] + rel[1] * hf[1];
            let in_front = (-0.06..=0.95).contains(&fwd_dist)
                && mid[2] >= floor_z + 0.68
                && mid[2] <= top_z + 0.40;
            // Forward-pointing thrust (`|dot(axis_xy, headFwd_xy)| > 0.82`) is NOT static guard (`parry.lua:140-143`).
            let axis_fwd = (axis[0] * hf[0] + axis[1] * hf[1]).abs();
            let guard = in_front && mid[2] >= floor_z + 0.74 && axis_fwd <= 0.82;

            let (mut speed, mut transverse_speed) = (0.0f32, 0.0f32);
            if let Some(pb) = prev_blades[side] {
                if dt > 1e-4 && dt <= 0.15 {
                    let prev_mid = v3_mul(v3_add(pb.base, pb.tip), 0.5);
                    let d_tip = sub3(sub3(b.tip, pb.tip), body_delta);
                    let d_mid = sub3(sub3(mid, prev_mid), body_delta);
                    speed = len3(d_tip).max(len3(d_mid)) / dt;
                    let t_tip = sub3(d_tip, v3_mul(axis, dot3(d_tip, axis)));
                    let t_mid = sub3(d_mid, v3_mul(axis, dot3(d_mid, axis)));
                    transverse_speed = len3(t_tip).max(len3(t_mid)) / dt;
                }
            }

            let normal = blade_normal(b.base, b.tip, hf);
            gb[side] = GuardBlade {
                open: true,
                in_front,
                guard,
                parry: false,
                base: b.base,
                tip: b.tip,
                normal,
                speed,
                transverse_speed,
            };
        }
    }

    // Exact `parry.lua:176-184` X-Cross-Guard: dist <= 0.12 m, |dot(axisL, axisR)| < 0.85, both inFront -> promotes both to guard!
    let cross_guard = if gb[0].open && gb[1].open && gb[0].in_front && gb[1].in_front {
        let (d, _, _) = closest_segments(gb[0].base, gb[0].tip, gb[1].base, gb[1].tip);
        d <= CROSS_MAX_DIST && dot3(axes[0], axes[1]).abs() < 0.85
    } else {
        false
    };
    if cross_guard {
        gb[0].guard = true;
        gb[1].guard = true;
    }

    let mut cue_sides = [false; 2];
    {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        for s in 0..2 {
            if gb[s].guard && !p.prev_guard[s] && (now - p.guard_cue_at[s]) >= 0.75 {
                p.guard_cue_at[s] = now;
                cue_sides[s] = true;
            }
            p.prev_guard[s] = gb[s].guard;
            if gb[s].open {
                let swing = gb[s].guard
                    && gb[s].transverse_speed >= PARRY_SWING_SPEED
                    && gb[s].transverse_speed >= 0.72 * gb[s].speed;
                if swing && !p.swinging[s] {
                    p.parry_until[s] = now + PARRY_SWING_WINDOW;
                }
                gb[s].parry = gb[s].guard && now < p.parry_until[s];
                p.swinging[s] = swing;
            } else {
                p.swinging[s] = false;
                p.parry_until[s] = 0.0;
            }
        }
        p.enabled = true;
        p.stamina_enabled = cfg.parry_stamina_enabled.load(Ordering::Relaxed);
        p.bullet_enabled = cfg.bullet_deflect_enabled.load(Ordering::Relaxed);
        p.bullet_require_perk = cfg.bullet_require_perk.load(Ordering::Relaxed);
        p.aim_mode = cfg.bullet_aim_mode.load(Ordering::Relaxed).clamp(0, 2);
        p.elements = elements;
        p.updated_at = now;
        p.blades = gb;
        p.cross_guard = cross_guard;
    }
    for s in 0..2 {
        if cue_sides[s] {
            play_haptic(if s == 0 { 1 } else { 2 }, 0.14, 22.0);
        }
    }
    OWNS_PARRY.store(true, Ordering::Release);
}

/// Pure-math melee parry geometric test (Ericson §5.1.9, exact `parry_deflect.reds:228-318`).
pub fn resolve_melee_geometry(
    blades: &[GuardBlade; 2],
    cross_guard: bool,
    player_pos: [f32; 3],
    player_fwd: [f32; 3],
    to_attacker: [f32; 3],
    hit_pos: [f32; 3],
    hit_dir: [f32; 3],
) -> Option<(i32, bool, [f32; 3])> {
    let p_fwd = horiz_norm(player_fwd);
    let to_att = horiz_norm(to_attacker);
    let front_dot = dot3(to_att, p_fwd);
    let approach = if len3(hit_dir) > 0.01 {
        sub3(hit_pos, v3_mul(norm3(hit_dir), 0.65))
    } else {
        hit_pos
    };

    let mut scores = [999.0f32; 2];
    let mut pts = [hit_pos; 2];
    for s in 0..2 {
        let b = blades[s];
        if !b.open || (!b.guard && !b.parry) {
            continue;
        }
        let mid = v3_mul(v3_add(b.base, b.tip), 0.5);
        let side_dot = dot3(to_att, horiz_norm(sub3(mid, player_pos)));
        let f_min = if b.parry { -0.15 } else { 0.15 };
        let s_min = if b.parry { 0.10 } else { 0.25 };
        if front_dot >= f_min || side_dot >= s_min {
            let (dist, _, c2) = closest_segments(approach, hit_pos, b.base, b.tip);
            let cap = if b.parry { 0.20 } else { 0.15 };
            if dist <= cap {
                scores[s] = dist;
                pts[s] = c2;
            }
        }
    }
    if scores[0] > 900.0 && scores[1] > 900.0 {
        return None;
    }
    if cross_guard && scores[0] < 900.0 && scores[1] < 900.0 {
        Some((3, blades[0].parry || blades[1].parry, v3_mul(v3_add(pts[0], pts[1]), 0.5)))
    } else if scores[0] <= scores[1] {
        Some((1, blades[0].parry, pts[0]))
    } else {
        Some((2, blades[1].parry, pts[1]))
    }
}

/// Pure-math 3D bullet deflection & reflection calculation (exact `parry_deflect.reds:340-503`).
#[allow(clippy::too_many_arguments)]
pub fn resolve_bullet_geometry(
    blades: &[GuardBlade; 2],
    cross_guard: bool,
    aim_mode: i32,
    player_pos: [f32; 3],
    player_fwd: [f32; 3],
    hit_pos: [f32; 3],
    ray_dir_in: [f32; 3],
    shooter_aim_target: Option<[f32; 3]>,
    is_time_dilated: bool,
    can_deflect: bool,
) -> Option<(i32, i32, [f32; 3], [f32; 3])> {
    if len3(ray_dir_in) < 1e-3 {
        return None;
    }
    let ray_dir = norm3(ray_dir_in);
    let incoming = [-ray_dir[0], -ray_dir[1], -ray_dir[2]];
    let p_fwd = horiz_norm(player_fwd);
    let seg_start = sub3(hit_pos, v3_mul(ray_dir, 1.45));

    let mut best_dist = 999.0f32;
    let mut best_side = 0i32;
    let mut best_parry = false;
    let mut best_pt = hit_pos;
    let mut best_norm = p_fwd;

    for s in 0..2 {
        let b = blades[s];
        if !b.open || (!b.guard && !b.parry) {
            continue;
        }
        let (d, _, pt) = closest_segments(seg_start, hit_pos, b.base, b.tip);
        let cap = if b.parry { 0.12 } else if cross_guard { 0.10 } else { 0.08 };
        let blade_from_p = horiz_norm(sub3(pt, player_pos));
        let facing_ok = dot3(horiz_norm(incoming), p_fwd) >= -0.08 || dot3(horiz_norm(incoming), blade_from_p) >= 0.35;
        if facing_ok && d <= cap && d < best_dist && dot3(sub3(pt, hit_pos), ray_dir) <= 0.01 {
            best_dist = d;
            best_side = (s + 1) as i32;
            best_parry = b.parry;
            best_pt = pt;
            best_norm = b.normal;
        }
    }
    if best_side == 0 {
        return None;
    }

    let kind = if best_parry && can_deflect {
        if is_time_dilated { 5 } else { 4 }
    } else {
        3
    };

    let mut n = if len3(best_norm) < 0.01 { p_fwd } else { norm3(best_norm) };
    if dot3(n, incoming) < 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    let refl = {
        let r = sub3(ray_dir, v3_mul(n, 2.0 * dot3(ray_dir, n)));
        if len3(r) < 0.01 { incoming } else { norm3(r) }
    };
    let mut out_dir = refl;
    if (kind == 4 || kind == 5) && aim_mode != 1 {
        if let Some(aim) = shooter_aim_target {
            let to_shooter = sub3(aim, best_pt);
            if len3(to_shooter) > 0.15 {
                let ts = norm3(to_shooter);
                if aim_mode == 2 {
                    out_dir = ts;
                } else {
                    let dot_r = dot3(refl, ts);
                    let dot_n = dot3(n, ts);
                    if dot_r >= 0.68 || dot_n >= 0.72 || (kind == 5 && dot_n >= 0.48) {
                        out_dir = ts;
                    }
                }
            }
        }
    }
    let out_side = if cross_guard { 3 } else { best_side };
    Some((kind, out_side, best_pt, out_dir))
}

// ------------------------------------------------------------------ Script Hooks

pub fn on_flat_block_decision(call: &mut Call) {
    if OWNS_PARRY.load(Ordering::Acquire) {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

/// `DamageSystem.ModifyHitData` (After): exact `parry_deflect.reds:684-715`.
pub fn on_modify_hit_data(call: &mut Call) {
    if !OWNS_PARRY.load(Ordering::Acquire) {
        return;
    }
    let hit = call.arg_handle(0);
    if hit.is_null() || rt::field(&hit, "projectionPipeline").is_some_and(|v| v.bool()) {
        return;
    }
    let target = rt::field(&hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if target.is_null() || !r::is_a(&target, "PlayerPuppet") {
        return;
    }
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if data.is_null() {
        return;
    }
    let instigator = r::o(&data, "GetInstigator", &[]);
    if !instigator.is_null() && instigator.instance == target.instance {
        return;
    }
    let atk_ty = rt::call(&data, "GetAttackType", &[]).and_then(|o| Val::of(&o).num()).unwrap_or(-1.0);
    let is_expl = rt::static_call("AttackData", "IsExplosion", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool());
    let is_dot = rt::static_call("AttackData", "IsDoT", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool());
    let deal_no_dmg = rt::call(&data, "HasFlag", &[A::N(r::ev("hitFlag", "DealNoDamage"))]).is_some_and(|o| Val::of(&o).bool());
    if is_expl || is_dot || deal_no_dmg {
        return;
    }
    let is_melee = rt::static_call("AttackData", "IsMelee", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool());
    let is_ranged = !is_melee && rt::static_call("AttackData", "IsRangedOnly", &[A::N(atk_ty)]).is_some_and(|o| Val::of(&o).bool());
    if !is_melee && !is_ranged {
        return;
    }

    let now = crate::mechanics::melee::real_time();
    let (blades, cross_guard, bullet_enabled, bullet_require_perk, aim_mode, stamina_enabled) = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        p.handled = None;
        if !p.enabled || (now - p.updated_at) > GUARD_STALE_SECS {
            return;
        }
        (p.blades, p.cross_guard, p.bullet_enabled, p.bullet_require_perk, p.aim_mode, p.stamina_enabled)
    };

    let p_pos = crate::mechanics::belt::m::<[f32; 4]>(&target, "GetWorldPosition", &[])
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or([0.0; 3]);
    let p_fwd = crate::mechanics::belt::m::<[f32; 4]>(&target, "GetWorldForward", &[])
        .map(|v| [v[0], v[1], v[2]])
        .unwrap_or([0.0, 1.0, 0.0]);
    let raw_pos = rt::field(&hit, "hitPosition")
        .map(|v| unsafe { *(v.ptr as *const [f32; 4]) })
        .unwrap_or([0.0; 4]);
    let raw_dir = rt::field(&hit, "hitDirection")
        .map(|v| unsafe { *(v.ptr as *const [f32; 4]) })
        .unwrap_or([0.0; 4]);
    let hit_dir = [raw_dir[0], raw_dir[1], raw_dir[2]];
    let has_raw_pos = raw_pos[0].abs() + raw_pos[1].abs() + raw_pos[2].abs() >= 0.001;
    let hit_pos = if has_raw_pos {
        [raw_pos[0], raw_pos[1], raw_pos[2]]
    } else if is_melee {
        v3_add(v3_add(p_pos, v3_mul(horiz_norm(p_fwd), 0.45)), [0.0, 0.0, 1.25])
    } else {
        // Exact `parry_deflect.reds:370-372`: reject non-positional ranged/AoE damage with zero `hitPosition`.
        return;
    };

    if is_melee {
        let to_att = if !instigator.is_null() {
            let ip = crate::mechanics::belt::m::<[f32; 4]>(&instigator, "GetWorldPosition", &[])
                .map(|v| [v[0], v[1], v[2]])
                .unwrap_or(p_pos);
            sub3(ip, p_pos)
        } else {
            [-hit_dir[0], -hit_dir[1], -hit_dir[2]]
        };
        let Some((side, is_parry, blade_pt)) = resolve_melee_geometry(&blades, cross_guard, p_pos, p_fwd, to_att, hit_pos, hit_dir) else {
            return;
        };
        remove_flag(&data, "WasBlocked");
        remove_flag(&data, "WasDeflected");
        if is_parry {
            add_flag(&data, "WasDeflected", "PCOMantisParry");
        } else {
            add_flag(&data, "WasBlocked", "PCOMantisBlock");
        }
        add_flag(&data, "DontShowDamageFloater", "PCOMantisParry");
        add_flag(&data, "DisablePlayerHitReaction", "PCOMantisParry");
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        p.handled = Some(HandledHit {
            hit_ptr: hit.instance as usize,
            kind: if is_parry { 2 } else { 1 },
            side,
            cross_guard,
            blade_pos: blade_pt,
            out_dir: horiz_norm(to_att),
        });
    } else if is_ranged && bullet_enabled {
        // Exact `parry_deflect.reds:349-355, 444-453`: Milestone_2 >= 2 to block, Perk_2_1 > 0 + stamina/dilation to deflect!
        let mut can_deflect_perk = true;
        if bullet_require_perk {
            let dev = rt::static_call("PlayerDevelopmentSystem", "GetData", &[A::H(&target)])
                .map(|o| Val::of(&o).handle())
                .unwrap_or_else(Handle::null);
            let m2 = r::ev("gamedataNewPerkType", "Reflexes_Right_Milestone_2");
            let lvl = rt::num(&dev, "IsNewPerkBought", &[A::N(m2)]).unwrap_or(0.0);
            if lvl < 2.0 {
                return;
            }
            let p21 = r::ev("gamedataNewPerkType", "Reflexes_Right_Perk_2_1");
            can_deflect_perk = rt::num(&dev, "IsNewPerkBought", &[A::N(p21)]).unwrap_or(0.0) > 0.0;
        }
        let ray_dir = if len3(hit_dir) >= 0.01 {
            hit_dir
        } else if !instigator.is_null() {
            let ip = crate::mechanics::belt::m::<[f32; 4]>(&instigator, "GetWorldPosition", &[])
                .map(|v| [v[0], v[1], v[2] + 1.35])
                .unwrap_or(p_pos);
            sub3(hit_pos, ip)
        } else {
            [-p_fwd[0], -p_fwd[1], -p_fwd[2]]
        };
        let ts = crate::mechanics::game_system("GetTimeSystem");
        let is_dilated = r::b(&ts, "IsTimeDilationActive", &[]);
        let stamina_pct = read_stamina(&target, true);
        let can_deflect = can_deflect_perk && (is_dilated || !stamina_enabled || stamina_pct > 20.0);

        let shooter_aim = if !instigator.is_null() {
            read_shooter_aim_slot(&instigator, is_dilated).or_else(|| {
                crate::mechanics::belt::m::<[f32; 4]>(&instigator, "GetWorldPosition", &[])
                    .ok()
                    .map(|v| [v[0], v[1], v[2] + if is_dilated { 1.55 } else { 1.18 }])
            })
        } else {
            None
        };
        let Some((kind, side, blade_pt, out_dir)) = resolve_bullet_geometry(
            &blades,
            cross_guard,
            aim_mode,
            p_pos,
            p_fwd,
            hit_pos,
            ray_dir,
            shooter_aim,
            is_dilated,
            can_deflect,
        ) else {
            return;
        };
        remove_flag(&data, "WasBlocked");
        remove_flag(&data, "WasBulletBlocked");
        remove_flag(&data, "WasBulletDeflected");
        remove_flag(&data, "WasBulletParried");
        match kind {
            5 => {
                add_flag(&data, "WasBulletParried", "PCOMantisBulletParry");
                add_flag(&data, "WasBulletDeflected", "PCOMantisBulletParry");
            }
            4 => {
                add_flag(&data, "WasBulletDeflected", "PCOMantisBulletDeflect");
            }
            _ => {
                add_flag(&data, "WasBlocked", "PCOMantisBulletBlock");
                add_flag(&data, "WasBulletBlocked", "PCOMantisBulletBlock");
            }
        }
        add_flag(&data, "DontShowDamageFloater", "PCOMantisBullet");
        add_flag(&data, "DisablePlayerHitReaction", "PCOMantisBullet");
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        p.handled = Some(HandledHit {
            hit_ptr: hit.instance as usize,
            kind,
            side,
            cross_guard,
            blade_pos: blade_pt,
            out_dir,
        });
    }
}

/// `DamageSystem.ProcessBlockAndDeflect` (Override): exact `parry_deflect.reds:717-840`.
pub fn on_process_block_and_deflect(call: &mut Call) {
    let hit = call.arg_handle(0);
    if hit.is_null() {
        call.original();
        return;
    }
    let hit_ptr = hit.instance as usize;
    let now = crate::mechanics::melee::real_time();
    let (handled, stamina_enabled) = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        match p.handled {
            Some(h) if h.hit_ptr == hit_ptr => {
                p.handled = None;
                (h, p.stamina_enabled)
            }
            _ => {
                drop(p);
                call.original();
                return;
            }
        }
    };

    let player = rt::field(&hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let data = rt::field(&hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let computed = rt::field(&hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if player.is_null() || data.is_null() || computed.is_null() {
        call.original();
        return;
    }

    let instigator = r::o(&data, "GetInstigator", &[]);
    // Exact `parry_deflect.reds:41-51` (`PCOMantisActiveMantis`): only treat Mantis Blades or Katana as the
    // blocking weapon so Hybrid Mantis parries while holding a gun use the `ArmsCW` fallback and never fire
    // `MeleeBlock` FX on a firearm!
    let weapon = crate::mechanics::frame_active_weapon(&player)
        .ok()
        .filter(|w| {
            if w.is_null() {
                return false;
            }
            let id = r::id16(w, "GetItemID", &[]);
            let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
            let katana_ty = r::ev("gamedataItemType", "Wea_Katana");
            rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)]).is_some_and(|o| Val::of(&o).bool())
                || rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(katana_ty)]).is_some_and(|o| Val::of(&o).bool())
        })
        .unwrap_or_else(Handle::null);
    let ts = crate::mechanics::game_system("GetTimeSystem");
    let is_dilated = r::b(&ts, "IsTimeDilationActive", &[]);
    let current_stamina = read_stamina(&player, false);

    let play_sfx = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        let sfx = (now - p.last_sound_at) >= 0.07;
        if sfx {
            p.last_sound_at = now;
        }
        match handled.kind {
            2 => p.melee_parry_count += 1,
            1 => p.melee_block_count += 1,
            _ => p.bullet_deflect_count += 1,
        }
        sfx
    };

    let mut damage_factor = 0.0f64;
    let mut actual_kind = handled.kind;
    let strength: f32;
    let hand_mask: i32 = match handled.side {
        1 => 1,
        2 => 2,
        _ => 3,
    };

    match handled.kind {
        2 => {
            // Perfect 3D melee parry: 0 damage, 0 stamina, XP, stagger attacker (`parry_deflect.reds:744-757`).
            rt::static_call("RPGManager", "AwardExperienceFromDeflect", &[A::H(&hit)]);
            react_attacker(&instigator, true, handled.side, handled.cross_guard);
            trigger_melee_block_fx(&weapon);
            if play_sfx {
                play_sound(&player, "w_melee_katana_impact_block");
                play_sound(&player, "w_cyb_mantis_ring");
            }
            strength = 1.0;
        }
        1 => {
            // 3D melee block: FREE in TimeDilation; half stamina in X-cross-guard; exhaustion -> BlockBroken (`758-789`).
            let mut broke = false;
            if stamina_enabled && !is_dilated {
                let exh_id = rt::static_call("PlayerStaminaHelpers", "GetExhaustedStatusEffectID", &[])
                    .map(|o| unsafe { *(o.as_ptr() as *const u64) })
                    .unwrap_or(0);
                if exh_id != 0
                    && rt::static_call("StatusEffectSystem", "ObjectHasStatusEffect", &[A::H(&player), A::Name(exh_id)])
                        .is_some_and(|o| Val::of(&o).bool())
                {
                    broke = true;
                } else {
                    let cost = if handled.cross_guard { 7.0 } else { 14.0 };
                    if current_stamina - cost <= 0.0 {
                        broke = true;
                    }
                    rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(&player), A::N(-cost)]);
                    rt::static_call("PlayerStaminaHelpers", "OnPlayerBlock", &[A::H(&player)]);
                }
            }
            if broke {
                let bb = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.BlockBroken");
                rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(&player), A::Name(bb)]);
                remove_flag(&data, "WasBlocked");
                let factor_tid = red4ext_abi::tweakdbid::from_name("Constants.DamageSystem.blockBreakPlayerDamageFactor");
                damage_factor = rt::static_num("TweakDBInterface", "GetFloatDefault", &[A::Name(factor_tid)])
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.5);
                strength = 0.4;
            } else {
                react_attacker(&instigator, false, handled.side, handled.cross_guard);
                trigger_melee_block_fx(&weapon);
                if play_sfx {
                    play_sound(&player, "w_melee_katana_impact_block");
                    play_sound(&player, "w_cyb_mantis_scrape_fast");
                }
                strength = if handled.cross_guard { 0.80 } else { 0.65 };
            }
        }
        _ => {
            // Bullet: kind 5 (parry), 4 (deflect), 3 (block) (`parry_deflect.reds:791-835`).
            if stamina_enabled && !is_dilated && actual_kind != 5 {
                let cost = if actual_kind == 4 {
                    if handled.cross_guard { 5.0 } else { 8.0 }
                } else {
                    5.0
                };
                let remain = (current_stamina - cost).max(0.0);
                rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(&player), A::N(-cost)]);
                rt::static_call("PlayerStaminaHelpers", "OnPlayerBlock", &[A::H(&player)]);
                if remain <= 0.0 {
                    actual_kind = 3;
                    damage_factor = 0.35;
                }
            }
            if actual_kind == 5 {
                rt::static_call("RPGManager", "AwardExperienceFromDeflect", &[A::H(&hit)]);
            }
            if actual_kind >= 4 {
                trigger_melee_block_fx(&weapon);
                let can_reflect = {
                    let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
                    if (now - p.last_reflect_at) > SHOTGUN_BURST_WINDOW {
                        p.last_reflect_at = now;
                        p.reflect_burst = 0;
                    }
                    if p.reflect_burst < SHOTGUN_MAX_REFLECTS {
                        p.reflect_burst += 1;
                        true
                    } else {
                        false
                    }
                };
                if can_reflect {
                    fire_deflected_bullet(&player, &weapon, &hit, &data, &computed, handled.blade_pos, handled.out_dir, actual_kind == 5);
                }
            }
            if play_sfx {
                match actual_kind {
                    5 => {
                        play_sound(&player, "w_melee_katana_impact_block");
                        play_sound(&player, "w_melee_katana_bending_sparks");
                    }
                    4 => {
                        play_sound(&player, "w_melee_perks_katana_bullet_deflecting");
                        play_sound(&player, "w_melee_katana_bending_sparks");
                    }
                    _ => {
                        play_sound(&player, "w_perk_lead_and_steel");
                    }
                }
            }
            strength = match actual_kind {
                5 => 1.0,
                4 => 0.78,
                _ => 0.55,
            };
        }
    }

    rt::call(&computed, "MultAttackValue", &[A::N(damage_factor)]);

    // Exact sparks (`chainsword` on perfect parry 2/5, `katana` on 1/3/4) with FIFO cap (3 / 0.20 s)
    // + elemental perfect-parry flash FX (`parry.lua:232-262, 313-319`).
    let spark_fx = if actual_kind == 2 || actual_kind == 5 {
        FX_SPARK_HEAVY
    } else {
        FX_SPARK_LIGHT
    };
    spawn_tracked_parry_spark(spark_fx, handled.blade_pos, handled.out_dir);
    // Friction heat bump from steel-on-steel / bullet-on-steel parry impact.
    {
        let heat_bump = if actual_kind == 2 || actual_kind == 5 { 0.08 } else { 0.04 };
        if let Ok(mut p) = PARRY.lock() {
            for s in 0..2 {
                if handled.side == 3 || handled.side == (s as i32 + 1) {
                    p.heat_bumps[s] = (p.heat_bumps[s] + heat_bump).min(0.25);
                }
            }
        }
    }
    if actual_kind == 2 || actual_kind == 5 {
        let elems = PARRY.lock().map(|p| p.elements).unwrap_or(["physical", "physical"]);
        let elem = match handled.side {
            1 => elems[0],
            2 => elems[1],
            _ => if elems[0] != "physical" { elems[0] } else { elems[1] },
        };
        let elem_fx = match elem {
            "thermal" => Some(FX_ELEM_THERMAL),
            "electric" => Some(FX_ELEM_ELECTRIC),
            "chemical" => Some(FX_ELEM_CHEMICAL),
            _ => None,
        };
        if let Some(efx) = elem_fx {
            spawn_tracked_parry_spark(efx, handled.blade_pos, handled.out_dir);
        }
    }

    // Exact per-kind haptics & directional ImpactDrag (`parry.lua:284-331`: `holdBlade(..., 2, zero, outDir, dragDur)`).
    let spec = HAPTIC_SPEC[(actual_kind - 1).clamp(0, 4) as usize];
    let amp = (spec.0 * (0.75 + 0.25 * strength)).clamp(0.25, 1.0);
    play_haptic(hand_mask as u8, amp, spec.1);
    let drag_dir = norm3(handled.out_dir);
    let drag_sec = spec.2 as f32 * 0.001;
    for s in 0..2 {
        if handled.side == 3 || handled.side == (s as i32 + 1) {
            cvr_rig::vrik::blade_pose::configure_constraint(
                s as i32,
                cvr_rig::vrik::blade_pose::ConstraintMode::ImpactDrag,
                None,
                drag_dir,
                drag_sec,
            );
        }
    }

    // CRITICAL: Keep VR Perks (#7 Kinetic Absorption, #8 Clapback, #25 Seeing Double) firing without double haptics!
    let haptic_kind: i32 = match actual_kind {
        5 | 4 => 13, // WasBulletDeflected
        3 => 12,     // WasBulletBlocked
        2 => 11,     // WasDeflected
        _ => 10,     // WasBlocked
    };
    if actual_kind >= 3 {
        cvr_rig::vrik::melee_slot_lock::notify_bullet_block();
    }
    LAST_GUARD_HANDLE_MS.store(
        unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() },
        Ordering::Release,
    );
    crate::mechanics::vr_perks::notify_player_guard_hit(haptic_kind, hand_mask);
}

static LAST_GUARD_HANDLE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn recently_handled_guard_hit() -> bool {
    let t = LAST_GUARD_HANDLE_MS.load(Ordering::Acquire);
    t != 0 && unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }.wrapping_sub(t) < 50
}

fn read_stamina(player: &Handle, perc: bool) -> f64 {
    let sp = crate::mechanics::game_system("GetStatPoolsSystem");
    if sp.is_null() {
        return 100.0;
    }
    let Some(eid) = crate::mechanics::frame_entity_id(player) else { return 100.0 };
    let sid: [u64; 2] = [eid, 0];
    let st_enum = r::ev("gamedataStatPoolType", "Stamina");
    rt::num(&sp, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(st_enum), A::B(perc)]).unwrap_or(100.0)
}

fn read_shooter_aim_slot(instigator: &Handle, prefer_head: bool) -> Option<[f32; 3]> {
    let slots = rt::obj(instigator, "FindComponentByName", &[A::Name(CName::hashed("Slots").0)]);
    if slots.is_null() {
        return None;
    }
    let order: &[&str] = if prefer_head { &["Head", "Chest"] } else { &["Chest"] };
    for name in order {
        if let Some(frame) = crate::blade_natives::slot_frame(slots.instance, CName::hashed(name).0) {
            let p = frame.position();
            if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
                return Some(p);
            }
        }
    }
    None
}

fn trigger_melee_block_fx(weapon: &Handle) {
    if weapon.is_null() {
        return;
    }
    let fx_action = r::ev("gamedataFxAction", "MeleeBlock");
    if fx_action >= 0.0 {
        rt::static_call("WeaponObject", "TriggerWeaponEffects", &[A::H(weapon), A::N(fx_action)]);
    }
}

fn add_flag(data: &Handle, flag: &str, source: &str) {
    let f = r::ev("hitFlag", flag);
    if f >= 0.0 {
        rt::call(data, "AddFlag", &[A::N(f), A::Name(CName::hashed(source).0)]);
    }
}

fn remove_flag(data: &Handle, flag: &str) {
    let f = r::ev("hitFlag", flag);
    if f >= 0.0 {
        rt::call(data, "RemoveFlag", &[A::N(f)]);
    }
}

fn queue_ai_event(npc: &Handle, name: &str) {
    let evt = crate::mechanics::lobby_ink::new("AIEvent");
    if evt.is_null() {
        return;
    }
    if let Some(f) = rt::field(&evt, "name") {
        // SAFETY: `AIEvent.name` is a `CName` (u64) on a newly allocated handle.
        unsafe { *(f.ptr as *mut u64) = CName::hashed(name).0 };
    }
    rt::call(npc, "QueueEvent", &[A::H(&evt)]);
}

fn react_attacker(instigator: &Handle, is_parry: bool, side: i32, cross_guard: bool) {
    if instigator.is_null() || !r::is_a(instigator, "NPCPuppet") || r::b(instigator, "IsDead", &[]) {
        return;
    }
    let tough = r::b(instigator, "IsBoss", &[]) || r::b(instigator, "IsMaxTac", &[]);
    if is_parry {
        rt::static_call("AnimationControllerComponent", "PushEvent", &[A::H(instigator), A::Name(CName::hashed("myAttackParried").0)]);
        queue_ai_event(instigator, "MyAttackParried");
        crate::mechanics::melee::queue_forced_reaction(
            instigator,
            if tough { 2 } else { 3 }, // Stagger (3) or Strong Impact (2) on Boss/MaxTac
            1,
            1,
            if side == 1 { 3 } else { 2 },
            4, // Front (never 3!)
        );
    } else {
        rt::static_call("AnimationControllerComponent", "PushEvent", &[A::H(instigator), A::Name(CName::hashed("myAttackBlocked").0)]);
        rt::static_call("ScriptedPuppet", "SendActionSignal", &[A::H(instigator), A::Name(CName::hashed("BlockSignal").0), A::N(0.30)]);
        queue_ai_event(instigator, "MyAttackBlocked");
        if cross_guard && !tough {
            crate::mechanics::melee::queue_forced_reaction(instigator, 2, 0, 1, 4, 4);
        }
    }
}

/// Exact `parry_deflect.reds:532-636`: copies original bullet damage per type (scaled up to blocking weapon's
/// `EffectiveDamagePerHit` on TimeDilation parry), attaches `attackStatModList` + shooter weapon `fxPackage` tracers!
#[allow(clippy::too_many_arguments)]
fn fire_deflected_bullet(
    player: &Handle,
    blocking_weapon: &Handle,
    _hit: &Handle,
    data: &Handle,
    computed: &Handle,
    blade_pos: [f32; 3],
    out_dir: [f32; 3],
    is_parry: bool,
) {
    let rec_str = if is_parry {
        "Attacks.Reflexes_Right_Milestone_2_ParryDeflect"
    } else {
        "Attacks.Reflexes_Right_Milestone_2_Deflect"
    };
    let attack = super::create_game_effect_attack(rec_str, player, None);
    if attack.is_null() {
        return;
    }

    // Copy original incoming damage values per gamedataDamageType (`parry_deflect.reds:555`: plural `GetOriginalAttackValues`).
    let orig_arr: Vec<f64> = rt::call(computed, "GetOriginalAttackValues", &[])
        .map(|o| r::items(&Val::of(&o)).into_iter().map(|v| v.num().unwrap_or(0.0)).collect())
        .unwrap_or_default();
    const DMG_TYPES: [(&str, &str); 4] = [
        ("Physical", "PhysicalDamage"),
        ("Thermal", "ThermalDamage"),
        ("Electric", "ElectricDamage"),
        ("Chemical", "ChemicalDamage"),
    ];
    let mut vals = [0.0f64; 4];
    let mut total_orig = 0.0f64;
    for (idx, (d_ty, _)) in DMG_TYPES.iter().enumerate() {
        let dt_enum = r::ev("gamedataDamageType", d_ty);
        if dt_enum >= 0.0 {
            let v = orig_arr
                .get(dt_enum as usize)
                .copied()
                .filter(|x| x.is_finite() && *x > 0.0)
                .or_else(|| rt::num(computed, "GetAttackValue", &[A::N(dt_enum)]))
                .unwrap_or(0.0);
            if v > 0.0 {
                vals[idx] = v;
                total_orig += v;
            }
        }
    }
    if total_orig <= 0.0 {
        let hp = r::ev("gamedataStatPoolType", "Health");
        let tot = rt::num(computed, "GetTotalAttackValue", &[A::N(hp)]).unwrap_or(0.0);
        if tot > 0.0 {
            vals[0] = tot;
            total_orig = tot;
        }
    }

    let mut mult = 1.0f64;
    if is_parry && total_orig > 0.0 {
        let stats = crate::mechanics::game_system("GetStatsSystem");
        if !stats.is_null() {
            let mut wdmg = 0.0f64;
            let stat = r::ev("gamedataStatType", "EffectiveDamagePerHit");
            if !blocking_weapon.is_null() {
                if let Some(wid) = crate::mechanics::frame_entity_id(blocking_weapon) {
                    let sid: [u64; 2] = [wid, 0];
                    wdmg = rt::num(&stats, "GetStatValue", &[A::P(sid.as_ptr().cast()), A::N(stat)]).unwrap_or(0.0);
                }
            } else {
                // Exact `parry_deflect.reds:569-578`: Hybrid ArmsCW fallback when `blocking_weapon` is null.
                let eq = rt::static_obj("EquipmentSystem", "GetData", &[A::H(player)]);
                let ts = crate::mechanics::game_system("GetTransactionSystem");
                if !eq.is_null() && !ts.is_null() {
                    let area = r::ev("gamedataEquipmentArea", "ArmsCW");
                    if let Some(id_o) = rt::call_typed(&eq, "GetActiveItem", &["gamedataEquipmentArea"], &[A::N(area)]) {
                        let id = r::Id16::of(&Val::of(&id_o));
                        let item_data = rt::obj(&ts, "GetItemData", &[A::H(player), id.a()]);
                        if !item_data.is_null() {
                            if let Some(sid_o) = rt::call(&item_data, "GetStatsObjectID", &[]) {
                                wdmg = rt::num(&stats, "GetStatValue", &[A::P(sid_o.as_ptr().cast()), A::N(stat)]).unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
            if wdmg > total_orig {
                mult = wdmg / total_orig;
            }
        }
    }

    let add_mode = r::ev("gameStatModifierType", "Additive");
    for (idx, (_, stat_name)) in DMG_TYPES.iter().enumerate() {
        let v = vals[idx] * mult;
        if v > 0.0 {
            let st = r::ev("gamedataStatType", stat_name);
            if st >= 0.0 {
                let sm = rt::static_obj("RPGManager", "CreateStatModifier", &[A::N(st), A::N(add_mode), A::N(v)]);
                if !sm.is_null() {
                    rt::call(&attack, "AddStatModifier", &[A::H(&sm)]);
                }
            }
        }
    }

    // Exact `parry_deflect.reds:610-611, 634`: copy `attack.GetStatModList(out statMods)` into `defs.attackStatModList`!
    let stat_mods_owned = super::get_attack_stat_mod_list(&attack);
    let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
    if effect.is_null() {
        return;
    }
    let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else { return };
    let defs = super::effect_shared_defs();
    if defs.is_null() {
        return;
    }
    let dir = norm3(out_dir);
    let start = v3_add(blade_pos, v3_mul(dir, 0.12));
    let sptr = shared.as_ptr().cast();
    super::ed_set_vec4(sptr, &defs, "position", [start[0], start[1], start[2], 1.0]);
    super::ed_set_vec4(sptr, &defs, "muzzlePosition", [blade_pos[0], blade_pos[1], blade_pos[2], 1.0]);
    super::ed_set_quat_from_dir(sptr, &defs, "rotation", dir);
    super::ed_set_vec4(sptr, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
    super::ed_set_bool(sptr, &defs, "playerOwnedWeapon", true);
    let atk_weapon = r::o(data, "GetWeapon", &[]);
    if !atk_weapon.is_null() {
        super::ed_set_fx_package(sptr, &defs, &atk_weapon);
    }
    super::ed_set_variant(sptr, &defs, "attack", &attack);
    if let Some(ref sm) = stat_mods_owned {
        if let (Ok(id), Some(var)) = (
            crate::mechanics::boards::field(&defs, "attackStatModList"),
            crate::mechanics::menu_rt::variant_of(sm),
        ) {
            rt::static_call("EffectData", "SetVariant", &[A::P(sptr), A::P(id), A::P(var.as_ptr().cast())]);
        }
    }
    let _ = r::b(&attack, "StartAttack", &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn melee_cross_guard_detects_both_blades() {
        let blades = [
            GuardBlade {
                open: true,
                in_front: true,
                guard: true,
                parry: true,
                base: [-0.25, 0.45, 1.10],
                tip: [0.20, 0.45, 1.45],
                normal: [0.0, 1.0, 0.0],
                speed: 2.1,
                transverse_speed: 2.0,
            },
            GuardBlade {
                open: true,
                in_front: true,
                guard: true,
                parry: false,
                base: [0.25, 0.45, 1.10],
                tip: [-0.20, 0.45, 1.45],
                normal: [0.0, 1.0, 0.0],
                speed: 0.2,
                transverse_speed: 0.2,
            },
        ];
        let res = resolve_melee_geometry(
            &blades,
            true,
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.45, 1.28],
            [0.0, -1.0, 0.0],
        );
        let (side, is_parry, _) = res.expect("cross guard should catch centered front strike");
        assert_eq!(side, 3);
        assert!(is_parry);
    }

    #[test]
    fn bullet_hybrid_aim_reflects_back_to_shooter_when_aligned() {
        let blades = [
            GuardBlade::default(),
            GuardBlade {
                open: true,
                in_front: true,
                guard: true,
                parry: true,
                base: [0.0, 0.45, 1.05],
                tip: [0.0, 0.45, 1.50],
                normal: [0.0, 1.0, 0.0],
                speed: 2.2,
                transverse_speed: 2.1,
            },
        ];
        let res = resolve_bullet_geometry(
            &blades,
            false,
            0,
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.40, 1.25],
            [0.0, -1.0, 0.0],
            Some([0.0, 8.0, 1.35]),
            false,
            true,
        );
        let (kind, side, _, out_dir) = res.expect("parry blade should deflect front bullet");
        assert_eq!(kind, 4);
        assert_eq!(side, 2);
        assert!(out_dir[1] > 0.95);
    }

    #[test]
    fn blade_normal_is_perpendicular_to_axis_and_faces_forward() {
        let n = blade_normal([0.0, 0.4, 1.0], [0.0, 0.4, 1.5], [0.0, 1.0, 0.0]);
        assert!(n[1] > 0.99 && n[2].abs() < 1e-4);
    }
}
