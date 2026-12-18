//! Blade Protocol 1.5.1 3D Physical Melee Parry, X-Cross-Guard & Bullet Deflection.
//!
//! Zero Lua <-> Redscript cross-VM sync! Blade segments & guard flags live in a lock-free/Mutex
//! Rust snapshot updated once per frame and consumed directly inside `DamageSystem.ModifyHitData`
//! and `DamageSystem.ProcessBlockAndDeflect` hooks.
//!
//! CRITICAL COMPATIBILITY CONTRACTS:
//! 1. Every resolved melee block/parry or bullet block/deflect invokes `vr_perks::notify_player_guard_hit`
//!    (keeping #7 Kinetic Absorption, #8 Clapback, and #25 Seeing Double 100% functional) AND fires
//!    `VRHapticEvent` + `melee::deflect_tutorial` flags (`WasBlocked` / `WasDeflected` / `WasBulletDeflected`).
//! 2. Shotgun anti-spam cap: max `2` reflected projectiles per `80 ms` while still blocking all pellets.
//! 3. Flat-screen LT block/deflect (`MeleeBlockDecisions` / `MeleeDeflectDecisions`) suppressed strictly
//!    while 3D blade guard owns parry so trigger deploy/retract never triggers flat-screen blocking.

use super::{
    closest_segments, dot3, len3, norm3, play_haptic, play_sound, spawn_fx_simple, sub3, v3_add,
    v3_mul, BladeGeom, Config,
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
const PARRY_SPEED_THRESH: f32 = 1.15;
const GUARD_STALE_SECS: f64 = 0.35;

static OWNS_PARRY: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn owns_parry() -> bool {
    OWNS_PARRY.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Default)]
pub struct GuardBlade {
    pub open: bool,
    pub guard: bool,
    pub parry: bool,
    pub base: [f32; 3],
    pub tip: [f32; 3],
    pub normal: [f32; 3],
    pub speed: f32,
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
    cross_guard: bool,
    handled: Option<HandledHit>,
    last_sound_at: f64,
    last_reflect_at: f64,
    reflect_burst: u32,
    pub melee_parry_count: u32,
    pub melee_block_count: u32,
    pub bullet_deflect_count: u32,
    pub heat_bumps: [f32; 2],
}

static PARRY: Mutex<ParryShared> = Mutex::new(ParryShared {
    enabled: false,
    bullet_enabled: false,
    bullet_require_perk: false,
    aim_mode: 0,
    stamina_enabled: true,
    updated_at: -10.0,
    blades: [
        GuardBlade { open: false, guard: false, parry: false, base: [0.0; 3], tip: [0.0; 3], normal: [0.0; 3], speed: 0.0 },
        GuardBlade { open: false, guard: false, parry: false, base: [0.0; 3], tip: [0.0; 3], normal: [0.0; 3], speed: 0.0 },
    ],
    cross_guard: false,
    handled: None,
    last_sound_at: -10.0,
    last_reflect_at: -10.0,
    reflect_burst: 0,
    melee_parry_count: 0,
    melee_block_count: 0,
    bullet_deflect_count: 0,
    heat_bumps: [0.0; 2],
});

pub fn reset() {
    OWNS_PARRY.store(false, Ordering::Release);
    if let Ok(mut p) = PARRY.lock() {
        *p = ParryShared::default();
        p.stamina_enabled = true;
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

/// Update live 3D blade guard geometry once per frame from `blade_protocol::tick`.
pub fn update_guard_state(
    cfg: &Config,
    blades: &[Option<BladeGeom>; 2],
    head_pos: [f32; 3],
    head_fwd: [f32; 3],
    now: f64,
) {
    let enabled = cfg.enabled.load(Ordering::Relaxed) && cfg.parry_enabled.load(Ordering::Relaxed);
    let any_open = blades[0].is_some() || blades[1].is_some();
    if !enabled || !any_open {
        OWNS_PARRY.store(false, Ordering::Release);
        if let Ok(mut p) = PARRY.lock() {
            p.enabled = false;
            p.cross_guard = false;
            p.blades = [GuardBlade::default(); 2];
        }
        return;
    }

    let fwd_h = horiz_norm(head_fwd);
    let mut gb = [GuardBlade::default(); 2];
    for side in 0..2 {
        if let Some(b) = blades[side] {
            let mid = v3_mul(v3_add(b.base, b.tip), 0.5);
            let rel = sub3(mid, head_pos);
            let in_front = dot3(horiz_norm(rel), fwd_h) >= -0.15;
            let raised = mid[2] >= head_pos[2] - 0.68;
            let guard = in_front && raised;
            let parry = guard && b.speed >= PARRY_SPEED_THRESH;
            gb[side] = GuardBlade {
                open: true,
                guard,
                parry,
                base: b.base,
                tip: b.tip,
                normal: b.normal,
                speed: b.speed,
            };
        }
    }

    // X-Cross-Guard: both blades open, in front of chest, crossing within 0.24 m of each other!
    let cross_guard = if gb[0].guard && gb[1].guard {
        let (d, _, _) = closest_segments(gb[0].base, gb[0].tip, gb[1].base, gb[1].tip);
        let axis_l = norm3(sub3(gb[0].tip, gb[0].base));
        let axis_r = norm3(sub3(gb[1].tip, gb[1].base));
        d <= 0.24 && dot3(axis_l, axis_r).abs() <= 0.82
    } else {
        false
    };

    let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
    p.enabled = true;
    p.bullet_enabled = cfg.bullet_deflect_enabled.load(Ordering::Relaxed);
    p.bullet_require_perk = cfg.bullet_require_perk.load(Ordering::Relaxed);
    p.aim_mode = cfg.bullet_aim_mode.load(Ordering::Relaxed).clamp(0, 2);
    p.updated_at = now;
    p.blades = gb;
    p.cross_guard = cross_guard;
    OWNS_PARRY.store(true, Ordering::Release);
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

/// Pure-math melee parry geometric test (Ericson §5.1.9, matching `parry_deflect.reds`).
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

/// Pure-math 3D bullet deflection & reflection calculation (matching `parry_deflect.reds`).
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

    let kind = if best_parry {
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

/// `MeleeBlockDecisions.EnterCondition` & `MeleeDeflectDecisions.EnterCondition` (Override):
/// Prevent flat-screen LT trigger block when 3D physical blade guard owns parry.
pub fn on_flat_block_decision(call: &mut Call) {
    if OWNS_PARRY.load(Ordering::Acquire) {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

/// `DamageSystem.ModifyHitData` (After): intercept incoming melee & ranged hits against the player
/// using exact 3D blade segments and stamp vanilla `WasDeflected`/`WasBlocked`/`WasBulletDeflected` flags.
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
    let (blades, cross_guard, bullet_enabled, bullet_require_perk, aim_mode) = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        p.handled = None;
        if !p.enabled || (now - p.updated_at) > GUARD_STALE_SECS {
            return;
        }
        (p.blades, p.cross_guard, p.bullet_enabled, p.bullet_require_perk, p.aim_mode)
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
    let hit_pos = if raw_pos[0].abs() + raw_pos[1].abs() + raw_pos[2].abs() >= 0.001 {
        [raw_pos[0], raw_pos[1], raw_pos[2]]
    } else {
        v3_add(v3_add(p_pos, v3_mul(horiz_norm(p_fwd), 0.45)), [0.0, 0.0, 1.25])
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
        if bullet_require_perk {
            let dev = rt::static_call("PlayerDevelopmentSystem", "GetData", &[A::H(&target)])
                .map(|o| Val::of(&o).handle())
                .unwrap_or_else(Handle::null);
            let perk_ty = r::ev("gamedataNewPerkType", "Reflexes_Right_Milestone_2");
            let lvl = rt::num(&dev, "IsNewPerkBought", &[A::N(perk_ty)]).unwrap_or(0.0);
            if lvl < 2.0 {
                return;
            }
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
        let shooter_aim = if !instigator.is_null() {
            crate::mechanics::belt::m::<[f32; 4]>(&instigator, "GetWorldPosition", &[])
                .ok()
                .map(|v| [v[0], v[1], v[2] + if is_dilated { 1.55 } else { 1.18 }])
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

/// `DamageSystem.ProcessBlockAndDeflect` (Override): execute parry/deflect damage zeroing,
/// attacker stagger, reflected bullet `Attack_GameEffect`, sparks, audio, haptics, AND
/// `vr_perks::notify_player_guard_hit` so Kinetic Absorption / Clapback / Seeing Double fire!
pub fn on_process_block_and_deflect(call: &mut Call) {
    let hit = call.arg_handle(0);
    if hit.is_null() {
        call.original();
        return;
    }
    let hit_ptr = hit.instance as usize;
    let now = crate::mechanics::melee::real_time();
    let handled = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        match p.handled {
            Some(h) if h.hit_ptr == hit_ptr => {
                p.handled = None;
                h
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
    let (play_sfx, can_reflect) = {
        let mut p = PARRY.lock().unwrap_or_else(|e| e.into_inner());
        let sfx = (now - p.last_sound_at) >= 0.07;
        if sfx {
            p.last_sound_at = now;
        }
        let refl = if handled.kind >= 4 {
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
        } else {
            false
        };
        match handled.kind {
            2 => p.melee_parry_count += 1,
            1 => p.melee_block_count += 1,
            _ => p.bullet_deflect_count += 1,
        }
        match handled.side {
            1 => p.heat_bumps[0] += 0.05,
            2 => p.heat_bumps[1] += 0.05,
            _ => {
                p.heat_bumps[0] += 0.04;
                p.heat_bumps[1] += 0.04;
            }
        }
        (sfx, refl)
    };

    let mut damage_factor = 0.0f64;
    let hand_mask: i32 = match handled.side {
        1 => 1,
        2 => 2,
        _ => 3,
    };

    match handled.kind {
        2 => {
            // Perfect 3D melee parry: 0 damage, XP, stagger attacker!
            rt::static_call("RPGManager", "AwardExperienceFromDeflect", &[A::H(&hit)]);
            react_attacker(&instigator, true, handled.side, handled.cross_guard);
            if play_sfx {
                play_sound(&player, "w_melee_katana_impact_block");
                play_sound(&player, "w_cyb_mantis_ring");
            }
        }
        1 => {
            // 3D melee block (half stamina in X-cross-guard).
            let cost = if handled.cross_guard { 7.0 } else { 14.0 };
            rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(&player), A::N(-cost)]);
            rt::static_call("PlayerStaminaHelpers", "OnPlayerBlock", &[A::H(&player)]);
            react_attacker(&instigator, false, handled.side, handled.cross_guard);
            if play_sfx {
                play_sound(&player, "w_melee_katana_impact_block");
                play_sound(&player, "w_cyb_mantis_scrape_fast");
            }
        }
        4 | 5 => {
            // 3D bullet deflect / time-dilated bullet parry!
            if handled.kind == 5 {
                rt::static_call("RPGManager", "AwardExperienceFromDeflect", &[A::H(&hit)]);
            } else {
                let cost = if handled.cross_guard { 5.0 } else { 8.0 };
                rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(&player), A::N(-cost)]);
                rt::static_call("PlayerStaminaHelpers", "OnPlayerBlock", &[A::H(&player)]);
            }
            if can_reflect {
                fire_deflected_bullet(&player, handled.blade_pos, handled.out_dir, handled.kind == 5);
            }
            if play_sfx {
                play_sound(
                    &player,
                    if handled.kind == 5 { "w_melee_katana_impact_block" } else { "w_melee_perks_katana_bullet_deflecting" },
                );
                play_sound(&player, "w_melee_katana_bending_sparks");
            }
        }
        _ => {
            // Bullet block
            rt::static_call("PlayerStaminaHelpers", "ModifyStamina", &[A::H(&player), A::N(-5.0)]);
            if play_sfx {
                play_sound(&player, "w_perk_lead_and_steel");
            }
            damage_factor = 0.0;
        }
    }

    rt::call(&computed, "MultAttackValue", &[A::N(damage_factor)]);

    // Sparks at exact 3D blade contact point.
    spawn_fx_simple(
        "base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect",
        handled.blade_pos,
        handled.out_dir,
    );

    // CRITICAL: Keep VR Perks (#7 Kinetic Absorption, #8 Clapback, #25 Seeing Double) + haptics firing!
    let haptic_kind: i32 = match handled.kind {
        5 | 4 => 13, // WasBulletDeflected
        3 => 12,     // WasBulletBlocked
        2 => 11,     // WasDeflected
        _ => 10,     // WasBlocked
    };
    if handled.kind >= 3 {
        cvr_rig::vrik::melee_slot_lock::notify_bullet_block();
    }
    LAST_GUARD_HANDLE_MS.store(
        unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() },
        std::sync::atomic::Ordering::Release,
    );
    play_haptic(hand_mask as u8, if handled.kind == 2 || handled.kind == 5 { 0.92 } else { 0.65 }, 38.0);
    rt::global_call("VRHapticEvent", &[A::N(f64::from(haptic_kind)), A::N(f64::from(hand_mask))]);
    crate::mechanics::vr_perks::notify_player_guard_hit(haptic_kind, hand_mask);
}

static LAST_GUARD_HANDLE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// True if Blade Protocol's `on_process_block_and_deflect` already emitted guard haptics & perk notifications
/// within the last 50 ms, so `reds_hooks::hit_data` does not double-fire on the same hit.
pub fn recently_handled_guard_hit() -> bool {
    let t = LAST_GUARD_HANDLE_MS.load(std::sync::atomic::Ordering::Acquire);
    t != 0 && unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }.wrapping_sub(t) < 50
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

fn react_attacker(instigator: &Handle, is_parry: bool, side: i32, cross_guard: bool) {
    if instigator.is_null() || !r::is_a(instigator, "NPCPuppet") || r::b(instigator, "IsDead", &[]) {
        return;
    }
    let tough = r::b(instigator, "IsBoss", &[]) || r::b(instigator, "IsMaxTac", &[]);
    if is_parry {
        rt::static_call("AnimationControllerComponent", "PushEvent", &[A::H(instigator), A::Name(CName::hashed("myAttackParried").0)]);
        crate::mechanics::melee::queue_forced_reaction(
            instigator,
            if tough { 2 } else { 3 }, // Stagger (3) or Strong Impact (2) on Boss
            1,
            1,
            if side == 1 { 3 } else { 2 },
            4, // Front (never 3!)
        );
    } else {
        rt::static_call("AnimationControllerComponent", "PushEvent", &[A::H(instigator), A::Name(CName::hashed("myAttackBlocked").0)]);
        if cross_guard && !tough {
            crate::mechanics::melee::queue_forced_reaction(instigator, 2, 0, 1, 4, 4);
        }
    }
}

fn fire_deflected_bullet(player: &Handle, blade_pos: [f32; 3], out_dir: [f32; 3], is_parry: bool) {
    let rec_str = if is_parry {
        "Attacks.Reflexes_Right_Milestone_2_ParryDeflect"
    } else {
        "Attacks.Reflexes_Right_Milestone_2_Deflect"
    };
    let attack = super::create_game_effect_attack(rec_str, player, None);
    if attack.is_null() {
        return;
    }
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
    super::ed_set_variant(sptr, &defs, "attack", &attack);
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
                guard: true,
                parry: true,
                base: [-0.25, 0.45, 1.10],
                tip: [0.20, 0.45, 1.45],
                normal: [0.0, 1.0, 0.0],
                speed: 1.8,
            },
            GuardBlade {
                open: true,
                guard: true,
                parry: false,
                base: [0.25, 0.45, 1.10],
                tip: [-0.20, 0.45, 1.45],
                normal: [0.0, 1.0, 0.0],
                speed: 0.2,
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
                guard: true,
                parry: true,
                base: [0.0, 0.45, 1.05],
                tip: [0.0, 0.45, 1.50],
                normal: [0.0, 1.0, 0.0],
                speed: 2.0,
            },
        ];
        let res = resolve_bullet_geometry(
            &blades,
            false,
            0, // Hybrid
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.02, 0.40, 1.25],
            [0.0, -1.0, 0.0],
            Some([0.0, 6.0, 1.4]),
            false,
        );
        let (kind, side, _, out_dir) = res.expect("aligned moving blade should deflect incoming bullet");
        assert_eq!(kind, 4);
        assert_eq!(side, 2);
        assert!(out_dir[1] > 0.95, "reflected bullet should head back toward shooter: {out_dir:?}");
    }
}
