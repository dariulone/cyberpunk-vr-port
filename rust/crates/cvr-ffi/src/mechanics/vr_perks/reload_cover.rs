//! Reload speed -> early magwell snap (#3, #15, #41, #44), High Noon (#44) eject->seat slow-mo,
//! Muscle Memory (#20) auto-slide-rack on move, and Unexposed (#45) 3D VR Cover detection.

use super::{
    add_temp_stat_modifier, get_stat_value, has_status_effect, has_status_tag, remove_temp_stat_modifier,
    set_time_dilation, unset_time_dilation, PerkId, VrPerkContext, V3,
    AUTO_RACK_ON_MOVE, RELOAD_SPEED_MULT_BITS,
};
use super::super::lobby_rtti as rt;
use crate::script_call::Value;
use red4ext_abi::handle::Handle;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

const HIGH_NOON_MAX_SECS: f64 = 4.0;
const COVER_PROBE_INTERVAL: f64 = 0.12;
const COVER_HYSTERESIS_SECS: f64 = 0.35;

struct ReloadCoverState {
    // Reload speed ratio cache
    cached_weapon_eid: u64,
    cached_base_reload: f64,
    reload_timer: f64,
    last_reload_mult: f32,

    // #44 High Noon slow-mo window (eject -> seat)
    high_noon_eligible: bool,
    high_noon_active: bool,
    high_noon_started: f64,
    high_noon_hand: i32,

    // #45 Unexposed 3D VR Cover (+20% MitigationChance while body behind cover & head/gun peeking)
    cover_probe_timer: f64,
    cover_hold_until: f64,
    cover_mode: &'static str,
    cover_mod: Option<(u64, Handle)>,
    cover_active: bool,
    clock: f64,
}

// SAFETY: `Handle` for temporary stat modifier is only accessed on the game's main thread.
unsafe impl Send for ReloadCoverState {}

impl Default for ReloadCoverState {
    fn default() -> Self {
        Self {
            cached_weapon_eid: 0,
            cached_base_reload: 0.0,
            reload_timer: 1.0,
            last_reload_mult: 1.0,
            high_noon_eligible: false,
            high_noon_active: false,
            high_noon_started: 0.0,
            high_noon_hand: 2,
            cover_probe_timer: 0.0,
            cover_hold_until: -10.0,
            cover_mode: "none",
            cover_mod: None,
            cover_active: false,
            clock: 0.0,
        }
    }
}

static RC: Mutex<Option<ReloadCoverState>> = Mutex::new(None);

fn with_rc<T>(f: impl FnOnce(&mut ReloadCoverState) -> T) -> T {
    let mut g = RC.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(ReloadCoverState::default);
    f(s)
}

fn read_base_reload_time(weapon: &Handle) -> f64 {
    if weapon.is_null() {
        return 0.0;
    }
    let rec = rt::obj(weapon, "GetWeaponRecord", &[]);
    if rec.is_null() {
        return 0.0;
    }
    let base = rt::num(&rec, "BaseReloadTime", &[]).unwrap_or(0.0);
    if base > 0.05 {
        return base;
    }
    rt::num(&rec, "BaseEmptyReloadTime", &[]).unwrap_or(0.0)
}

fn stop_high_noon(s: &mut ReloadCoverState) {
    if s.high_noon_active {
        unset_time_dilation("VRPerk_HighNoon");
        s.high_noon_active = false;
    }
}

fn clear_cover_mod(s: &mut ReloadCoverState) {
    if let Some((eid, h)) = s.cover_mod.take() {
        remove_temp_stat_modifier(eid, h);
    }
    s.cover_active = false;
    s.cover_mode = "none";
}

fn ray_hit_dist(sq_ptr: *mut core::ffi::c_void, from: V3, to: V3) -> Option<f64> {
    match super::super::view::raycast(
        sq_ptr,
        "SyncRaycastByQueryPreset",
        from,
        to,
        "Sight Blocker",
        &[Value::Bool(true), Value::Bool(false)],
    ) {
        Ok(Some(hit)) => {
            let d = ((hit[0] - from[0]).powi(2) + (hit[1] - from[1]).powi(2) + (hit[2] - from[2]).powi(2)).sqrt();
            Some(d)
        }
        _ => None,
    }
}

/// 3D VR Cover detection for #45 Unexposed:
/// - Over-cover peek: lower torso ray (+0.85 m) blocked by static cover within 0.25..1.35 m while HMD eye or weapon muzzle ray is clear.
/// - Corner peek: left or right torso shoulder ray (+1.15 m, ±0.35 m lateral) blocked by static cover within 0.25..1.25 m while HMD eye or weapon muzzle ray is clear.
fn probe_vr_cover(ctx: &VrPerkContext) -> &'static str {
    let sq = super::super::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return "none";
    }
    let Ok(p_pos) = super::super::belt::m::<[f32; 4]>(&ctx.player, "GetWorldPosition", &[]) else {
        return "none";
    };
    let base = [f64::from(p_pos[0]), f64::from(p_pos[1]), f64::from(p_pos[2])];

    // Eye pose and horizontal gaze direction from lock-free cvr-rig view (zero VM calls; fallback to camera).
    let (eye, fwd_xy) = {
        // SAFETY: reads published per-frame VR view pose.
        let wp = unsafe { cvr_rig::vrik::hand_body::view_world_pos() };
        if wp[3] > 0.5 {
            let vq = unsafe { cvr_rig::vrik::hand_body::view_world_rot() };
            let (qx, qy, qz, qw) = (f64::from(vq[0]), f64::from(vq[1]), f64::from(vq[2]), f64::from(vq[3]));
            let fx = 2.0 * (qx * qy - qw * qz);
            let fy = 1.0 - 2.0 * (qx * qx + qz * qz);
            let fl = (fx * fx + fy * fy).sqrt();
            let vp = [f64::from(wp[0]), f64::from(wp[1]), f64::from(wp[2])];
            if fl > 1e-4 {
                (vp, [fx / fl, fy / fl, 0.0])
            } else {
                (vp, [0.0, 1.0, 0.0])
            }
        } else if let Ok(Some((cp, _))) = super::super::view::camera() {
            let pf = super::super::belt::m::<[f32; 4]>(&ctx.player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
            let fl = (f64::from(pf[0]).powi(2) + f64::from(pf[1]).powi(2)).sqrt().max(1e-4);
            (cp, [f64::from(pf[0]) / fl, f64::from(pf[1]) / fl, 0.0])
        } else {
            return "none";
        }
    };

    let right_xy = [fwd_xy[1], -fwd_xy[0], 0.0];
    let add_s = |a: V3, b: V3, k: f64| [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k];

    // Clear line check: short-circuit muzzle raycast whenever HMD eye line is already unobstructed!
    let eye_clear = ray_hit_dist(sq.instance, eye, add_s(eye, fwd_xy, 1.65)).is_none_or(|d| d > 1.45);
    let clear = if eye_clear {
        true
    } else if !ctx.weapon.is_null() {
        let (mp, seq) = cvr_rig::vrik::provider::muzzle_world();
        if seq != 0 && mp.iter().all(|v| v.is_finite()) {
            let m3 = [f64::from(mp[0]), f64::from(mp[1]), f64::from(mp[2])];
            ray_hit_dist(sq.instance, m3, add_s(m3, fwd_xy, 1.55)).is_none_or(|d| d > 1.35)
        } else {
            false
        }
    } else {
        false
    };
    if !clear {
        return "none";
    }

    // 1. Over-cover check (crouched or standing behind chest-high/waist-high cover).
    let torso_z = if ctx.crouched { 0.65 } else { 0.90 };
    let torso = [base[0], base[1], base[2] + torso_z];
    if let Some(d) = ray_hit_dist(sq.instance, torso, add_s(torso, fwd_xy, 1.35)) {
        if (0.20..=1.35).contains(&d) {
            return "over";
        }
    }

    // 2. Lateral corner-peek check (left or right side of chest sheltered by wall corner while peeking out).
    let chest = [base[0], base[1], base[2] + if ctx.crouched { 0.85 } else { 1.25 }];
    for (sign, label) in [(-0.36, "corner_left"), (0.36, "corner_right")] {
        let side_pt = add_s(chest, right_xy, sign);
        if let Some(d) = ray_hit_dist(sq.instance, side_pt, add_s(side_pt, fwd_xy, 1.25)) {
            if (0.20..=1.25).contains(&d) {
                return label;
            }
        }
    }

    "none"
}

pub(super) fn on_mag_eject() {
    with_rc(|s| {
        if s.high_noon_eligible && !s.high_noon_active {
            set_time_dilation("VRPerk_HighNoon", 0.50);
            s.high_noon_active = true;
            s.high_noon_started = s.clock;
            cvr_rig::vrik::haptics::play_envelope(s.high_noon_hand, 7, [(0.55, 24.0), (0.20, 32.0), (0.0, 0.0)]);
            cvr_host::vlog!("[vr_perks] High Noon slow-mo engaged on mag eject (50% time scale)\n");
        }
    });
}

pub(super) fn on_mag_seated() {
    with_rc(|s| {
        if s.high_noon_active {
            stop_high_noon(s);
            cvr_rig::vrik::haptics::play_envelope(s.high_noon_hand, 7, [(0.65, 22.0), (0.0, 0.0), (0.0, 0.0)]);
            cvr_host::vlog!("[vr_perks] High Noon slow-mo ended cleanly on mag seat\n");
        }
    });
}

pub(super) fn tick(ctx: &VrPerkContext) {
    let active_play = ctx.is_gameplay_active();

    // ---- #20 Muscle Memory: auto-rack slide on mag seat while moving/sprinting/sliding
    let auto_rack = active_play
        && ctx.has(PerkId::MuscleMemory, 1)
        && (ctx.moving || ctx.sprinting || ctx.sliding);
    AUTO_RACK_ON_MOVE.store(auto_rack, Ordering::Relaxed);

    if !active_play {
        RELOAD_SPEED_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
        with_rc(|s| {
            s.clock = ctx.now;
            s.high_noon_eligible = false;
            stop_high_noon(s);
            clear_cover_mod(s);
        });
        return;
    }

    // ---- Shared Early Magwell Snap (#3, #15, #41, #44) & #44 High Noon eligibility (throttled 4 Hz, RTTI outside lock!)
    let wants_reload_poll = !ctx.weapon.is_null()
        && ctx.weapon_class.is_ranged()
        && (ctx.has(PerkId::RushOfBlood, 1)
            || ctx.has(PerkId::ReadyRestedReloaded, 1)
            || ctx.has(PerkId::RinseAndReload, 1)
            || ctx.has(PerkId::HighNoon, 1));
    let cool_high_noon = ctx.weapon_class.is_cool_gun() && ctx.has(PerkId::HighNoon, 1) && !ctx.in_vehicle;

    let (need_poll, weapon_changed, cached_base_reload, need_cover_probe, prev_cover_active) = with_rc(|s| {
        s.clock = ctx.now;
        s.high_noon_hand = ctx.weapon_hand_mask;
        if !cool_high_noon {
            s.high_noon_eligible = false;
        }
        // Safety cap on High Noon slow-mo: never stuck indefinitely if player drops/holsters gun.
        if s.high_noon_active && (ctx.weapon.is_null() || ctx.now - s.high_noon_started >= HIGH_NOON_MAX_SECS) {
            stop_high_noon(s);
        }
        let mut need_poll = false;
        let mut wchg = false;
        let mut base_rl = s.cached_base_reload;
        if !wants_reload_poll {
            s.cached_weapon_eid = 0;
            s.cached_base_reload = 0.0;
            s.last_reload_mult = 1.0;
        } else {
            s.reload_timer += ctx.dt;
            wchg = s.cached_weapon_eid != ctx.weapon_eid;
            if wchg {
                s.cached_weapon_eid = ctx.weapon_eid;
                s.reload_timer = 0.0;
                need_poll = true;
            } else if s.reload_timer >= 0.25 {
                s.reload_timer = 0.0;
                need_poll = true;
            }
            base_rl = s.cached_base_reload;
        }
        let cover_eligible = ctx.has(PerkId::Unexposed, 1) && !ctx.in_vehicle && !ctx.in_scanner && ctx.in_combat;
        let need_cover = if cover_eligible {
            s.cover_probe_timer += ctx.dt;
            if s.cover_probe_timer >= COVER_PROBE_INTERVAL {
                s.cover_probe_timer = 0.0;
                true
            } else {
                false
            }
        } else {
            if s.cover_active {
                clear_cover_mod(s);
            }
            false
        };
        (need_poll, wchg, base_rl, need_cover, s.cover_active)
    });

    if !wants_reload_poll {
        let one = 1.0f32.to_bits();
        if RELOAD_SPEED_MULT_BITS.load(Ordering::Relaxed) != one {
            RELOAD_SPEED_MULT_BITS.store(one, Ordering::Relaxed);
        }
    } else if need_poll {
        let base_reload = if weapon_changed {
            read_base_reload_time(&ctx.weapon)
        } else {
            cached_base_reload
        };
        let has_high_noon_se = cool_high_noon
            && (has_status_effect(&ctx.player, "BaseStatusEffect.DeadeyeQuickReloadSE")
                || has_status_tag(&ctx.player, "DeadeyeQuickReload"));
        let high_noon_elig = cool_high_noon
            && (has_high_noon_se || has_status_effect(&ctx.player, "BaseStatusEffect.DeadeyeSE"));

        let mut mult = 1.0f64;
        if base_reload > 0.05 {
            let live = get_stat_value(ctx.weapon_eid, "ReloadTime");
            if live > 0.05 {
                mult = (base_reload / live).clamp(1.0, 2.8);
            }
        }
        if has_high_noon_se {
            mult = mult.max(1.55);
        }
        if ctx.has(PerkId::RinseAndReload, 1) && ctx.weapon_class.is_cool_gun() {
            if has_status_effect(&ctx.player, "BaseStatusEffect.RinseAndReloadSE")
                || has_status_tag(&ctx.player, "RinseAndReload")
            {
                mult = mult.max(1.30);
            } else {
                mult = mult.max(1.12);
            }
        }
        let mult_f32 = if mult.is_finite() && mult >= 1.0 { mult as f32 } else { 1.0 };
        with_rc(|s| {
            if weapon_changed {
                s.cached_base_reload = base_reload;
            }
            s.high_noon_eligible = high_noon_elig;
            s.last_reload_mult = mult_f32;
        });
        let bits = mult_f32.to_bits();
        if RELOAD_SPEED_MULT_BITS.load(Ordering::Relaxed) != bits {
            RELOAD_SPEED_MULT_BITS.store(bits, Ordering::Relaxed);
        }
    }

    let _ = prev_cover_active;
    if need_cover_probe {
        let mode = probe_vr_cover(ctx);
        with_rc(|s| {
            if mode != "none" {
                s.cover_hold_until = ctx.now + COVER_HYSTERESIS_SECS;
                s.cover_mode = mode;
            }
            let active_now = ctx.now <= s.cover_hold_until;
            if active_now && !s.cover_active {
                if let Some(m) = add_temp_stat_modifier(ctx.player_eid, "MitigationChance", "Additive", 20.0) {
                    s.cover_mod = Some((ctx.player_eid, m));
                    s.cover_active = true;
                }
            } else if !active_now && s.cover_active {
                clear_cover_mod(s);
            }
        });
    }
}

pub(super) fn on_menu_or_pause(_ctx: &VrPerkContext) {
    with_rc(|s| {
        stop_high_noon(s);
        clear_cover_mod(s);
    });
}

pub(super) fn detach() {
    RELOAD_SPEED_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    AUTO_RACK_ON_MOVE.store(false, Ordering::Relaxed);
    with_rc(|s| {
        stop_high_noon(s);
        clear_cover_mod(s);
        *s = ReloadCoverState::default();
    });
}

pub(super) fn dev_status() -> String {
    with_rc(|s| {
        format!(
            "reload(mult={:.2} highNoonElig={} highNoonOn={}) cover(on={} mode={})",
            s.last_reload_mult, s.high_noon_eligible, s.high_noon_active, s.cover_active, s.cover_mode
        )
    })
}

pub(super) fn dev(arg: &str) -> String {
    if arg == "probe" {
        let pl = super::super::belt::player();
        if pl.is_null() {
            return "no player".into();
        }
        let eid = super::super::frame_entity_id(&pl).unwrap_or(0);
        let mit = get_stat_value(eid, "MitigationChance");
        return format!("{} | MitigationChance={mit:.1}", dev_status());
    }
    dev_status()
}
