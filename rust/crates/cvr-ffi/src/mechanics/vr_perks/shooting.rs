//! Shooting, VR-ADS, Focus/Deep Breath, Deadeye 5° LoS-checked Silent Aim + micro-haptics,
//! Smart Weapon RAM cone scaling, Quick Draw, Run 'N' Gun, and QA rig feeds (#37, #38, #46).

use super::{
    add_temp_stat_modifier, enemy_search_filter, fast_comp_world_pos, fast_is_a, fast_is_friendly,
    fast_part_component, get_stat_value, has_status_effect, remove_temp_stat_modifier,
    set_time_dilation, unset_time_dilation, PerkId, VrPerkContext, WeaponEvo, V3,
};
use super::super::lobby_rtti::{self as rt, Val, A};
use super::super::menu_rt as r;
use crate::script_call::Value;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

const DEADEYE_CONE_DEG: f32 = 5.0;
const DEADEYE_MAX_DIST: f64 = 45.0;
const DEADEYE_SOLVE_INTERVAL_ACTIVE: f64 = 0.035; // ~28 Hz while firing / focusing
const DEADEYE_SOLVE_INTERVAL_IDLE: f64 = 0.065;   // ~15 Hz while aiming/combat without trigger
const SE_POLL_INTERVAL: f64 = 0.10;       // 10 Hz for FocusedCoolPerkSE / DeadeyeSE / SharpshooterSE
const QUICK_DRAW_WINDOW: f64 = 2.0;

struct ShootingState {
    deep_breath_active: bool,
    quick_draw_mod: Option<(u64, Handle)>,
    quick_draw_active: bool,
    last_deadeye_seq: u32,
    deadeye_corrections: u32,
    deadeye_locked: bool,
    deadeye_target_pos: [f32; 3],
    deadeye_angle_deg: f32,
    deadeye_solve_at: f64,
    cached_deadeye_target: Option<([f32; 3], f32)>,
    // Throttled 10 Hz status-effect cache
    se_poll_at: f64,
    cached_focus_se: bool,
    cached_deadeye_se: bool,
    cached_sharp_se: bool,
    // RAM cache (1 Hz)
    cached_max_ram: f64,
    ram_timer: f64,
    // Dirty-checked cross-thread publications
    pub_smart_ads: bool,
    pub_rw_drive_cw: bool,
    pub_rw_dodge: bool,
    pub_lt_override: bool,
    pub_steady_aim: bool,
    pub_recoil_side: i32,
    last_recoil_scale: f32,
    last_spread_scale: f32,
    last_focus_on: bool,
    last_deadeye_on: bool,
    last_smart_bonus_pct: i32,
    published_neutral: bool,
}

// SAFETY: `Handle` for temporary stat modifier is only touched on the game's main thread.
unsafe impl Send for ShootingState {}

impl Default for ShootingState {
    fn default() -> Self {
        Self {
            deep_breath_active: false,
            quick_draw_mod: None,
            quick_draw_active: false,
            last_deadeye_seq: 0,
            deadeye_corrections: 0,
            deadeye_locked: false,
            deadeye_target_pos: [0.0; 3],
            deadeye_angle_deg: 0.0,
            deadeye_solve_at: -10.0,
            cached_deadeye_target: None,
            se_poll_at: -10.0,
            cached_focus_se: false,
            cached_deadeye_se: false,
            cached_sharp_se: false,
            cached_max_ram: 0.0,
            ram_timer: 10.0,
            pub_smart_ads: false,
            pub_rw_drive_cw: false,
            pub_rw_dodge: false,
            pub_lt_override: false,
            pub_steady_aim: false,
            pub_recoil_side: -1,
            last_recoil_scale: 1.0,
            last_spread_scale: 1.0,
            last_focus_on: false,
            last_deadeye_on: false,
            last_smart_bonus_pct: 0,
            published_neutral: false,
        }
    }
}

static SHOOT: Mutex<Option<ShootingState>> = Mutex::new(None);

fn with_shoot<T>(f: impl FnOnce(&mut ShootingState) -> T) -> T {
    let mut g = SHOOT.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(ShootingState::default);
    f(s)
}

fn qrot(q: [f64; 4], v: V3) -> V3 {
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

/// Lock-free muzzle ray from `cvr-rig` published muzzle world pose (zero RTTI calls in steady state).
fn muzzle_ray(weapon: &Handle) -> Option<(V3, V3)> {
    let (mp, seq) = cvr_rig::vrik::provider::muzzle_world();
    let (p, q) = if seq != 0 && mp.iter().all(|v| v.is_finite()) {
        let mq = cvr_rig::vrik::provider::muzzle_q();
        (
            [f64::from(mp[0]), f64::from(mp[1]), f64::from(mp[2])],
            [f64::from(mq[0]), f64::from(mq[1]), f64::from(mq[2]), f64::from(mq[3])],
        )
    } else if let Some((mp2, mq2)) = super::super::weapon::muzzle_world_pose(weapon) {
        (
            [f64::from(mp2[0]), f64::from(mp2[1]), f64::from(mp2[2])],
            [f64::from(mq2[0]), f64::from(mq2[1]), f64::from(mq2[2]), f64::from(mq2[3])],
        )
    } else {
        let wp = super::super::belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[]).ok()?;
        let wf = super::super::belt::m::<[f32; 4]>(weapon, "GetWorldForward", &[]).ok()?;
        let l = (f64::from(wf[0]).powi(2) + f64::from(wf[1]).powi(2) + f64::from(wf[2]).powi(2)).sqrt();
        if l < 1e-4 {
            return None;
        }
        return Some((
            [f64::from(wp[0]), f64::from(wp[1]), f64::from(wp[2])],
            [f64::from(wf[0]) / l, f64::from(wf[1]) / l, f64::from(wf[2]) / l],
        ));
    };

    let fwd = qrot(q, [0.0, 1.0, 0.0]);
    let l = (fwd[0] * fwd[0] + fwd[1] * fwd[1] + fwd[2] * fwd[2]).sqrt();
    if l > 1e-4 {
        let dir = [fwd[0] / l, fwd[1] / l, fwd[2] / l];
        let fwd32 = [dir[0] as f32, dir[1] as f32, dir[2] as f32];
        let lift = cvr_rig::vrik::weapon_aim::current_sight_line_offset(&fwd32).unwrap_or([0.0; 3]);
        return Some(([p[0] + f64::from(lift[0]), p[1] + f64::from(lift[1]), p[2] + f64::from(lift[2])], dir));
    }
    None
}

/// Find the best living non-friendly NPC target part within `DEADEYE_CONE_DEG` (5°) of the physical
/// weapon barrel with Line-of-Sight verified against `"Sight Blocker"`.
///
/// Optimized hot path:
/// 1. Uses `TargetingSet::Visible` (only visible enemies, not every NPC on the map!).
/// 2. Checks distance & 5° cone math FIRST before any NPC status RTTI calls.
/// 3. Deduplicates already-validated / rejected entity pointers across multiple parts of the same NPC.
/// 4. Caps `SyncRaycastByQueryPreset` to AT MOST 1 LoS raycast on the single best head candidate
///    (and 1 fallback on best body candidate only if the head is occluded).
fn solve_deadeye_target(player: &Handle, weapon: &Handle) -> Option<([f32; 3], f32)> {
    let (origin, fwd) = muzzle_ray(weapon)?;
    let cos_min = f64::from(DEADEYE_CONE_DEG).to_radians().cos();

    let targeting = super::super::game_system("GetTargetingSystem");
    let queries = super::super::game_system("GetSpatialQueriesSystem");
    if targeting.is_null() || queries.is_null() {
        return None;
    }
    let mut qs = r::new_struct("TargetSearchQuery")?;
    let qv = r::val(&qs);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Visible"));
    r::set(&qv, "maxDistance", DEADEYE_MAX_DIST);
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if let (Some(filter), Some(sf)) = (enemy_search_filter(), qv.f("searchFilter")) {
        // SAFETY: same RTTI filter type returned by global `TSF_EnemyNPC` / `TSF_NPC`.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let (_, outs) = rt::call_outs(&targeting, "GetTargetParts", &[A::H(player), A::P(qs.as_mut_ptr().cast_const().cast())], 1)?;
    let parts = outs.first()?;

    let mut best_head: Option<(f64, V3)> = None;
    let mut best_body: Option<(f64, V3)> = None;
    let mut accepted_npcs: Vec<(usize, f64)> = Vec::new(); // (entity_ptr, world_z)
    let mut rejected_npcs: Vec<usize> = Vec::new();

    for part in r::items(&Val::of(parts)) {
        let comp = fast_part_component(part.ptr.cast_const());
        if comp.is_null() {
            continue;
        }
        // Cheap geometry check FIRST (eliminates 95%+ of parts outside the 5° cone before entity status RTTI!).
        let Some(point) = fast_comp_world_pos(&comp) else {
            continue;
        };
        let dx = point[0] - origin[0];
        let dy = point[1] - origin[1];
        let dz = point[2] - origin[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if !(0.36..=(DEADEYE_MAX_DIST * DEADEYE_MAX_DIST)).contains(&dist_sq) {
            continue;
        }
        let dist = dist_sq.sqrt();
        let cos_a = (dx * fwd[0] + dy * fwd[1] + dz * fwd[2]) / dist;
        if cos_a < cos_min {
            continue;
        }
        // Skip immediately if we already have a tighter head candidate AND this can't beat it!
        if best_head.is_some_and(|(c, _)| cos_a <= c) {
            continue;
        }

        let target = r::o(&comp, "GetEntity", &[]);
        let tptr = target.instance as usize;
        if tptr == 0 || rejected_npcs.contains(&tptr) {
            continue;
        }
        let npc_z = if let Some(&(_, z)) = accepted_npcs.iter().find(|&&(p, _)| p == tptr) {
            z
        } else {
            let valid = fast_is_a(&target, "ScriptedPuppet")
                && !super::super::belt::m::<bool>(&target, "IsDead", &[]).unwrap_or(true)
                && !super::super::belt::m::<bool>(&target, "IsCrowd", &[]).unwrap_or(true)
                && super::super::belt::m::<bool>(&target, "IsActive", &[]).unwrap_or(false)
                && !fast_is_friendly(&target);
            if !valid {
                rejected_npcs.push(tptr);
                continue;
            }
            let z = super::super::belt::m::<[f32; 4]>(&target, "GetWorldPosition", &[])
                .map(|p| f64::from(p[2]))
                .unwrap_or(point[2] - 1.5);
            accepted_npcs.push((tptr, z));
            z
        };

        let is_head_or_weak = (point[2] - npc_z) >= 1.42
            || rt::call(&comp, "GetName", &[])
                .map(|o| {
                    let t = Val::of(&o).text();
                    t.contains("Head") || t.contains("head") || t.contains("Weak") || t.contains("weak")
                })
                .unwrap_or(false);

        if is_head_or_weak {
            if best_head.is_none_or(|(c, _)| cos_a > c) {
                best_head = Some((cos_a, point));
            }
        } else if best_head.is_none() && best_body.is_none_or(|(c, _)| cos_a > c) {
            best_body = Some((cos_a, point));
        }
    }

    // Cap LoS raycasts to at most 1 (head) + 1 fallback (body only if head occluded).
    let los_clear = |point: V3| -> bool {
        match super::super::view::raycast(
            queries.instance,
            "SyncRaycastByQueryPreset",
            origin,
            point,
            "Sight Blocker",
            &[Value::Bool(true), Value::Bool(false)],
        ) {
            Ok(Some(hit)) => {
                let d_hit = ((hit[0] - point[0]).powi(2) + (hit[1] - point[1]).powi(2) + (hit[2] - point[2]).powi(2)).sqrt();
                d_hit < 0.45
            }
            _ => true,
        }
    };

    let winner = best_head
        .filter(|&(_, p)| los_clear(p))
        .or_else(|| best_body.filter(|&(_, p)| los_clear(p)));

    winner.map(|(cos_a, p)| {
        let dx = p[0] - origin[0];
        let dy = p[1] - origin[1];
        let dz = p[2] - origin[2];
        let l = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-4);
        ([(dx / l) as f32, (dy / l) as f32, (dz / l) as f32], cos_a.clamp(-1.0, 1.0).acos().to_degrees() as f32)
    })
}

fn clear_quick_draw_mod(s: &mut ShootingState) {
    if let Some((eid, h)) = s.quick_draw_mod.take() {
        remove_temp_stat_modifier(eid, h);
    }
    s.quick_draw_active = false;
}

fn set_deep_breath(s: &mut ShootingState, on: bool) {
    if on && !s.deep_breath_active {
        set_time_dilation("VRPerk_DeepBreath", 0.75);
        s.deep_breath_active = true;
    } else if !on && s.deep_breath_active {
        unset_time_dilation("VRPerk_DeepBreath");
        s.deep_breath_active = false;
    }
}

pub(super) fn tick(ctx: &VrPerkContext) {
    let active_play = ctx.is_gameplay_active();

    // Always feed QA rig flags cleanly (dirty-checked to avoid redundant cross-thread atomic stores!).
    // Use `eye_ads` (NOT `vr_ads`, which includes bare 2H grip) so gripping a Sidewinder/Shingen with two hands
    // keeps Hip multi-target lock (3 targets) instead of silently forcing virtual LT -> ADS (1 target)!
    let smart_ads = active_play && ctx.weapon_evo == WeaponEvo::Smart && ctx.eye_ads;
    let rw_owned = ctx.has(PerkId::RoadWarrior, 1);
    let rw_drive_cw = active_play && ctx.in_vehicle && (rw_owned || !ctx.weapon.is_null());
    let rw_dodge = active_play && ctx.in_vehicle && rw_owned && !ctx.weapon.is_null();
    let barrel_targeting = active_play && !ctx.in_scanner && !ctx.weapon.is_null() && (ctx.weapon_class.is_ranged() || ctx.is_throwable);
    // `stamp_barrel_targeting` already dirty-checks and heartbeats every 100 ms internally.
    cvr_rig::vrik::weapon_aim::stamp_barrel_targeting(barrel_targeting);

    if !active_play || ctx.weapon.is_null() || !ctx.weapon_class.is_ranged() {
        with_shoot(|s| {
            if s.pub_smart_ads != smart_ads {
                s.pub_smart_ads = smart_ads;
                cvr_rig::vrik::xinput::set_vr_ads_smart_aim(smart_ads);
            }
            if s.pub_rw_drive_cw != rw_drive_cw {
                s.pub_rw_drive_cw = rw_drive_cw;
                cvr_rig::vrik::cyberware_chord::set_road_warrior_drive_cyberware(rw_drive_cw);
            }
            if s.pub_rw_dodge != rw_dodge {
                s.pub_rw_dodge = rw_dodge;
                cvr_rig::vrik::xinput::set_road_warrior_vehicle_dodge(rw_dodge);
            }
            if !s.published_neutral {
                cvr_rig::vrik::recoil::set_perk_recoil_scale(0, 1.0);
                cvr_rig::vrik::recoil::set_perk_recoil_scale(1, 1.0);
                cvr_rig::vrik::two_hand::set_perk_steady_aim(false);
                cvr_rig::vrik::weapon_aim::set_deadeye_silent_aim(None, false, DEADEYE_CONE_DEG);
                cvr_rig::vrik::weapon_aim::set_perk_spread_scale(1.0);
                cvr_rig::vrik::weapon_aim::set_perk_smart_cone_bonus_pct(0);
                cvr_rig::vrik::xinput::set_perk_lt_override(false, false);
                s.pub_lt_override = false;
                s.pub_steady_aim = false;
                s.pub_recoil_side = -1;
                s.last_recoil_scale = 1.0;
                s.last_spread_scale = 1.0;
                s.last_smart_bonus_pct = 0;
                s.deadeye_locked = false;
                s.cached_deadeye_target = None;
                s.last_focus_on = false;
                s.last_deadeye_on = false;
                s.published_neutral = true;
            }
            set_deep_breath(s, false);
            clear_quick_draw_mod(s);
        });
        return;
    }

    // Decide what throttled RTTI polls are due (execute ALL RTTI outside SHOOT lock!).
    let has_focus = ctx.has(PerkId::Focus, 2) && ctx.weapon_class.is_cool_gun();
    let has_deadeye = ctx.has(PerkId::Deadeye, 3) && ctx.weapon_class.is_cool_gun();
    let has_sharp3 = ctx.has(PerkId::Sharpshooter, 3) && ctx.weapon_class.is_ar_or_smg();
    let wants_smart_ram = ctx.has(PerkId::PrecisionSubroutines, 1) && ctx.weapon_evo == WeaponEvo::Smart;

    let (need_se, cached_se, need_ram, cached_ram, deadeye_due, cached_de) = with_shoot(|s| {
        let do_se = (has_focus || (has_deadeye && ctx.stamina_pct < 0.85) || (has_sharp3 && !ctx.vr_ads))
            && (ctx.now - s.se_poll_at >= SE_POLL_INTERVAL);
        if do_se {
            s.se_poll_at = ctx.now;
        }
        let do_ram = if wants_smart_ram {
            s.ram_timer += ctx.dt;
            if s.ram_timer >= 1.0 {
                s.ram_timer = 0.0;
                true
            } else {
                false
            }
        } else {
            false
        };
        let de_interval = if ctx.weapon_trigger > 0.05 || ctx.support_trigger_held() {
            DEADEYE_SOLVE_INTERVAL_ACTIVE
        } else {
            DEADEYE_SOLVE_INTERVAL_IDLE
        };
        let de_due = ctx.now - s.deadeye_solve_at >= de_interval;
        (
            do_se,
            (s.cached_focus_se, s.cached_deadeye_se, s.cached_sharp_se),
            do_ram,
            s.cached_max_ram,
            de_due,
            s.cached_deadeye_target,
        )
    });

    let (native_focus_se, native_deadeye_se, native_sharp_se) = if need_se {
        (
            has_focus && has_status_effect(&ctx.player, "BaseStatusEffect.FocusedCoolPerkSE"),
            has_deadeye && ctx.stamina_pct < 0.85 && has_status_effect(&ctx.player, "BaseStatusEffect.DeadeyeSE"),
            has_sharp3 && !ctx.vr_ads && has_status_effect(&ctx.player, "BaseStatusEffect.SharpshooterSE"),
        )
    } else {
        (has_focus && cached_se.0, has_deadeye && cached_se.1, has_sharp3 && cached_se.2)
    };

    let max_ram = if need_ram {
        get_stat_value(ctx.player_eid, "Memory").max(0.0)
    } else {
        cached_ram
    };

    let mut recoil: f32 = 1.0;
    let mut spread: f32 = 1.0;
    let mut steady_aim = false;

    // ---- #39 Focus & #40 Deep Breath
    let lt_focus_req = has_focus && ctx.support_trigger_held() && !ctx.in_scanner;
    let focus_active = lt_focus_req || native_focus_se;
    if focus_active {
        recoil *= 0.40;
        steady_aim = true;
    }
    let deep_breath_want = ctx.has(PerkId::DeepBreath, 1)
        && ctx.weapon_class.is_cool_gun()
        && !ctx.in_vehicle
        && (native_focus_se || (lt_focus_req && ctx.stamina_pct > 0.05));

    // ---- #42 Deadeye (Lv 3, >= 85% stamina or DeadeyeSE): heavy recoil reduction + 5° Silent Aim + micro-haptics
    let deadeye_active = has_deadeye && (ctx.stamina_pct >= 0.85 || native_deadeye_se);
    if deadeye_active {
        recoil *= 0.45;
        steady_aim = true;
    }
    // Only scan targets when aiming, firing, focusing, or actively in combat (25 Hz throttle).
    let deadeye_should_scan = deadeye_active
        && !ctx.in_scanner
        && (ctx.in_combat || ctx.weapon_trigger > 0.08 || ctx.vr_ads || ctx.support_trigger_held());
    let (deadeye_target, ran_deadeye_solve) = if !deadeye_should_scan {
        (None, false)
    } else if deadeye_due {
        (solve_deadeye_target(&ctx.player, &ctx.weapon), true)
    } else {
        (cached_de, false)
    };

    // Pass `left_gun = false` for the primary weapon (even in left-handed mode, `left_gun` is the dual-wield off-hand!).
    if let Some((dir, _ang)) = deadeye_target {
        cvr_rig::vrik::weapon_aim::set_deadeye_silent_aim(Some(dir), false, DEADEYE_CONE_DEG);
    } else {
        cvr_rig::vrik::weapon_aim::set_deadeye_silent_aim(None, false, DEADEYE_CONE_DEG);
    }

    // ---- #1 Die! Die! Die! (Lv 2)
    if ctx.has(PerkId::DieDieDie, 2) && ctx.weapon_class.is_shotgun_or_lmg() {
        let missing = (1.0 - ctx.stamina_pct).clamp(0.0, 1.0);
        recoil *= (1.0 - 0.35 * missing).clamp(0.65, 1.0);
    }
    // ---- #2 Bullet Ballet
    if ctx.has(PerkId::BulletBallet, 1) && ctx.weapon_class.is_shotgun_or_lmg() && ctx.moving {
        recoil *= 0.80;
        spread *= 0.80;
    }
    // ---- #16 Spice of Life
    if ctx.has(PerkId::SpiceOfLife, 1) && ctx.time_since_equip <= 2.0 {
        recoil *= 0.80;
        spread *= 0.80;
    }
    // ---- #17 Mind Over Matter
    if ctx.has(PerkId::MindOverMatter, 1) && ctx.weapon_class.is_ar_or_smg() && ctx.vr_ads {
        recoil *= 0.75;
    }
    // ---- #18 Tunnel Vision
    if ctx.has(PerkId::TunnelVision, 1) && ctx.weapon_class.is_ar_or_smg() {
        spread *= 0.80;
    }
    // ---- #19 Sharpshooter
    if ctx.has(PerkId::Sharpshooter, 1) && ctx.weapon_class.is_ar_or_smg() {
        if has_sharp3 && (ctx.vr_ads || native_sharp_se) {
            recoil *= 0.72;
            steady_aim = true;
        } else {
            recoil *= 0.85;
            if ctx.vr_ads {
                steady_aim = true;
            }
        }
    }
    // ---- #21 Multitasker
    if ctx.has(PerkId::Multitasker, 1) && (ctx.sprinting || ctx.sliding || ctx.airborne) {
        recoil *= 0.72;
        spread *= 0.82;
    }
    // ---- #29 Submachine Fun
    if ctx.has(PerkId::SubmachineFun, 1) && ctx.weapon_class == super::WeaponClass::Smg && ctx.time_since_equip <= 2.5 {
        let u = (ctx.time_since_equip / 2.5).clamp(0.0, 1.0) as f32;
        recoil *= 0.70 + 0.30 * u;
    }
    // ---- #43 Quick Draw
    let quick_draw_want = ctx.has(PerkId::QuickDraw, 1)
        && ctx.weapon_class.is_cool_gun()
        && ctx.time_since_equip <= QUICK_DRAW_WINDOW;
    if quick_draw_want {
        recoil *= 0.75;
    }
    // ---- #51 Run 'N' Gun
    if ctx.has(PerkId::RunNGun, 1) && ctx.weapon_class.is_cool_gun() && !ctx.vr_ads {
        recoil *= 0.55;
        spread *= 0.80;
    }
    // ---- #36 Precision Subroutines
    let smart_bonus_pct = if wants_smart_ram {
        (max_ram * 2.0).clamp(0.0, 60.0) as i32
    } else {
        0
    };

    recoil = recoil.clamp(0.25, 1.0);
    spread = spread.clamp(0.45, 1.0);
    let side: i32 = if ctx.left_handed { 0 } else { 1 };

    let cur_seq = cvr_rig::vrik::weapon_aim::deadeye_hit_seq();
    let mut fired_micro_haptic = false;

    with_shoot(|s| {
        s.published_neutral = false;
        if need_se {
            s.cached_focus_se = native_focus_se;
            s.cached_deadeye_se = native_deadeye_se;
            s.cached_sharp_se = native_sharp_se;
        }
        if need_ram {
            s.cached_max_ram = max_ram;
        }
        if ran_deadeye_solve {
            s.deadeye_solve_at = ctx.now;
            s.cached_deadeye_target = deadeye_target;
        } else if !deadeye_should_scan {
            s.cached_deadeye_target = None;
        }

        // Dirty-checked cross-thread publications.
        if s.pub_smart_ads != smart_ads {
            s.pub_smart_ads = smart_ads;
            cvr_rig::vrik::xinput::set_vr_ads_smart_aim(smart_ads);
        }
        if s.pub_rw_drive_cw != rw_drive_cw {
            s.pub_rw_drive_cw = rw_drive_cw;
            cvr_rig::vrik::cyberware_chord::set_road_warrior_drive_cyberware(rw_drive_cw);
        }
        if s.pub_rw_dodge != rw_dodge {
            s.pub_rw_dodge = rw_dodge;
            cvr_rig::vrik::xinput::set_road_warrior_vehicle_dodge(rw_dodge);
        }
        if s.pub_lt_override != lt_focus_req {
            s.pub_lt_override = lt_focus_req;
            cvr_rig::vrik::xinput::set_perk_lt_override(false, lt_focus_req);
        }
        if s.pub_recoil_side != side as i32 || (s.last_recoil_scale - recoil).abs() > 1e-3 {
            s.pub_recoil_side = side as i32;
            cvr_rig::vrik::recoil::set_perk_recoil_scale(side, recoil);
            cvr_rig::vrik::recoil::set_perk_recoil_scale(1 - side, 1.0);
        }
        if s.pub_steady_aim != steady_aim {
            s.pub_steady_aim = steady_aim;
            cvr_rig::vrik::two_hand::set_perk_steady_aim(steady_aim);
        }
        if (s.last_spread_scale - spread).abs() > 1e-3 {
            cvr_rig::vrik::weapon_aim::set_perk_spread_scale(spread);
        }
        if s.last_smart_bonus_pct != smart_bonus_pct {
            cvr_rig::vrik::weapon_aim::set_perk_smart_cone_bonus_pct(smart_bonus_pct);
        }

        set_deep_breath(s, deep_breath_want);

        if quick_draw_want && !s.quick_draw_active {
            if let Some(m) = add_temp_stat_modifier(ctx.player_eid, "CritChance", "Additive", 15.0) {
                s.quick_draw_mod = Some((ctx.player_eid, m));
                s.quick_draw_active = true;
            }
        } else if !quick_draw_want && s.quick_draw_active {
            clear_quick_draw_mod(s);
        }

        if s.last_deadeye_seq != 0 && cur_seq != s.last_deadeye_seq {
            let delta = cur_seq.wrapping_sub(s.last_deadeye_seq);
            s.deadeye_corrections = s.deadeye_corrections.saturating_add(delta);
            fired_micro_haptic = true;
        }
        s.last_deadeye_seq = cur_seq;

        if let Some((pos, ang)) = deadeye_target {
            s.deadeye_locked = true;
            s.deadeye_target_pos = pos;
            s.deadeye_angle_deg = ang;
        } else {
            s.deadeye_locked = false;
            s.deadeye_angle_deg = 0.0;
        }
        s.last_recoil_scale = recoil;
        s.last_spread_scale = spread;
        s.last_focus_on = focus_active;
        s.last_deadeye_on = deadeye_active;
        s.last_smart_bonus_pct = smart_bonus_pct;
    });

    if fired_micro_haptic {
        cvr_rig::vrik::haptics::play_envelope(ctx.weapon_hand_mask, 6, [(0.42, 16.0), (0.0, 12.0), (0.28, 12.0)]);
    }
}

pub(super) fn on_menu_or_pause(_ctx: &VrPerkContext) {
    cvr_rig::vrik::xinput::set_perk_lt_override(false, false);
    cvr_rig::vrik::weapon_aim::set_deadeye_silent_aim(None, false, DEADEYE_CONE_DEG);
    with_shoot(|s| {
        set_deep_breath(s, false);
        clear_quick_draw_mod(s);
        s.pub_lt_override = false;
        s.deadeye_locked = false;
        s.cached_deadeye_target = None;
    });
}

pub(super) fn detach() {
    with_shoot(|s| {
        set_deep_breath(s, false);
        clear_quick_draw_mod(s);
        *s = ShootingState::default();
    });
}

pub(super) fn dev_status() -> String {
    with_shoot(|s| {
        format!(
            "shoot(recoil={:.2} spread={:.2} focus={} deepBreath={} deadeye={} lock={}({:.1}deg) corr={} quickDraw={} smartCone=+{}%)",
            s.last_recoil_scale,
            s.last_spread_scale,
            s.last_focus_on,
            s.deep_breath_active,
            s.last_deadeye_on,
            s.deadeye_locked,
            s.deadeye_angle_deg,
            s.deadeye_corrections,
            s.quick_draw_active,
            s.last_smart_bonus_pct
        )
    })
}
