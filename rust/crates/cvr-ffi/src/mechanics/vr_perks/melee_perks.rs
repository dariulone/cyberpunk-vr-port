//! Melee, Blunt, Quake/Superhero Landing (Epicenter), Guard/Parry haptics, Pyromania 3D throw arc, and Juggler feedback:
//! - #4 Skullcracker: stamina-scaled physical QuickMelee (firearm bash) damage bonus.
//! - #7 Kinetic Absorption / #8 Clapback / #25 Seeing Double: distinct physical block/parry haptics.
//! - #9 Breakthrough / #47 Accelerated Toxin / #54 Limiter Removal: velocity-triggered strong strikes.
//! - #10 Quake & #11 Epicenter: Lv2 reduced hit-cooldown & speed damage; Lv3 / Superhero Landing triggered
//!   natively by pressing Right Stick Click (R3) while holding melee (drives the real `MeleeGroundSlamAttack`
//!   -> `AirHover` -> `SuperheroFall` -> `SuperheroLand` state machine with native `GroundSlamNear`/`Far`,
//!   Epicenter fall-time scaling, Ripple Effect HP heal, Aftershock stamina restore, and `GroundSlamCooldown`).
//! - #27 Flash of Steel synergy: 6 s reduced hit-cooldown & speed damage after a VR finisher.
//! - #30 Pyromania: ONLY while bought, draws a crisp 3D parabolic throw trajectory arc when holding an armed grenade.
//! - #48 Juggler: crisp haptic pulse + 3D audio chime on throwing-weapon instant cooldown reset.

use super::{
    flash_of_steel_active, has_status_effect, play_sound_on, PerkId, VrPerkContext, WeaponClass, V3,
    GUARD_PARRY_CYBERWARE, MELEE_COOLDOWN_MULT_BITS, MELEE_SPEED_DMG_MULT_BITS, SKULLCRACKER_MULT_BITS,
    STRONG_VELOCITY_BLUNT, STRONG_VELOCITY_KNIFE,
};
use super::super::lobby_rtti::{self as rt, Val, A};
use super::super::lobby_spawn::{self as sp, add, cross, dot, mul, norm, quat_from_basis, sub};
use super::super::menu_rt as r;
use crate::script_call::Value;
use crate::script_hooks::Call;
use red4ext_abi::handle::Handle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static PYRO_ARC_LIVE: AtomicBool = AtomicBool::new(false);
static GROUND_SLAM_TAP_ACTIVE: AtomicBool = AtomicBool::new(false);

const ARC_ENT: &str = "vrport\\ui\\vr_marker.ent";
const ARC_TAG: &str = "VRPerkPyroArc";
const ARC_DOTS: usize = 7;

/// Buffered tap window for Right Stick Click (`R3`, shared slot 159) -> `MeleeGroundSlamAttack`.
/// Cleared immediately once `MeleeGroundSlamAttackEvents::OnEnter` consumes it.
const GROUND_SLAM_TAP_WINDOW: f64 = 0.20;

#[derive(Default)]
struct ArcDot {
    id: Option<u64>,
    entity: Handle,
    visible: bool,
}

struct MeleePerksState {
    // Native Quake / Superhero Landing (R3 click with melee)
    prev_r3: bool,
    tap_until: f64,
    last_aoe_haptic_at: f64,
    quake_count: u32,
    air_slam_count: u32,
    last_range_mod: f32,

    // Juggler instant reset watcher
    was_recovering: bool,
    recover_started: f64,
    last_juggler_chime: f64,
    last_juggler_se_poll: f64,
    juggler_count: u32,

    // Pyromania 3D arc markers (strictly lazy-spawned ONLY when Pyromania is owned & grenade armed)
    arc_dots: Vec<ArcDot>,
    arc_active: bool,
    last_arc_raycast: f64,
}

// SAFETY: entity `Handle`s are only touched on the game's main thread.
unsafe impl Send for MeleePerksState {}

impl Default for MeleePerksState {
    fn default() -> Self {
        Self {
            prev_r3: false,
            tap_until: -10.0,
            last_aoe_haptic_at: -10.0,
            quake_count: 0,
            air_slam_count: 0,
            last_range_mod: 0.0,
            was_recovering: false,
            recover_started: -10.0,
            last_juggler_chime: -10.0,
            last_juggler_se_poll: -10.0,
            juggler_count: 0,
            arc_dots: Vec::new(),
            arc_active: false,
            last_arc_raycast: -10.0,
        }
    }
}

static MP: Mutex<Option<MeleePerksState>> = Mutex::new(None);

fn with_mp<T>(f: impl FnOnce(&mut MeleePerksState) -> T) -> T {
    let mut g = MP.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(MeleePerksState::default);
    f(s)
}

/// Lock-free check: true during the brief window after pressing Right Stick Click (R3) with melee equipped.
#[inline]
pub(super) fn ground_slam_tap_active() -> bool {
    GROUND_SLAM_TAP_ACTIVE.load(Ordering::Relaxed)
}

fn clear_ground_slam_tap() {
    if GROUND_SLAM_TAP_ACTIVE.swap(false, Ordering::Relaxed) {
        with_mp(|s| s.tap_until = -10.0);
    }
}

fn is_player_si(si: &Handle) -> bool {
    if si.is_null() {
        return false;
    }
    let owner = rt::field(si, "executionOwner").map(|v| v.handle()).unwrap_or_else(Handle::null);
    !owner.is_null() && super::fast_is_a(&owner, "PlayerPuppet")
}

/// `MeleeTransition::WantsToQuickMelee(stateContext, scriptInterface)` (static `Override`):
/// feeds VR Right Stick Click (`R3`) cleanly into native `MeleeGroundSlamAttackDecisions::EnterCondition`
/// regardless of the game's gamepad preset (`Dynamic` maps `QuickMelee` to LB, `Classic` maps it to R3,
/// and both are owned by the VR input layer).
pub(super) fn on_wants_quick_melee(call: &mut Call) {
    call.original();
    if call.result_bool() || !ground_slam_tap_active() {
        return;
    }
    let si = call.arg_handle(1);
    if !is_player_si(&si) {
        return;
    }
    if rt::static_call("MeleeTransition", "IsPlayingSyncedAnimation", &[A::H(&si)])
        .is_some_and(|o| Val::of(&o).bool())
    {
        return;
    }
    call.set_result_bool(true);
}

/// `MeleeTransition::QuickMeleeTapped(scriptInterface)` (static `Override`):
/// also allows exiting `MeleeBlockSprint` (Wrecking Ball) cleanly into `MeleeGroundSlamAttack` on R3 click.
pub(super) fn on_quick_melee_tapped(call: &mut Call) {
    call.original();
    if call.result_bool() || !ground_slam_tap_active() {
        return;
    }
    let si = call.arg_handle(0);
    if is_player_si(&si) {
        call.set_result_bool(true);
    }
}

/// `MeleeGroundSlamAttackEvents::OnEnter(stateContext, scriptInterface)` (`After`):
/// consumes the buffered R3 tap immediately so a single press never double-triggers, and plays windup haptics.
pub(super) fn on_ground_slam_enter(call: &mut Call) {
    let si = call.arg_handle(1);
    if !is_player_si(&si) {
        return;
    }
    clear_ground_slam_tap();
    let grounded = r::b(&si, "IsOnGround", &[]);
    let (quakes, air_slams) = with_mp(|s| {
        if grounded {
            s.quake_count += 1;
        } else {
            s.air_slam_count += 1;
        }
        (s.quake_count, s.air_slam_count)
    });
    cvr_rig::vrik::haptics::play_envelope(3, 7, [(0.45, 22.0), (0.65, 28.0), (0.0, 0.0)]);
    cvr_host::log!(
        "[vr_perks] Native GroundSlam entered (mode={}, quakes={}, airSlams={})\n",
        if grounded { "Quake" } else { "SuperheroLanding" },
        quakes,
        air_slams
    );
}

/// `SuperheroLandEvents::SpawmGroundSlamAoEAttack(si, record, propagationRate, rangeModifier, height, offset)` (`After`):
/// fires heavy symmetric two-hand VR impact haptics once per landing and records Epicenter `rangeModifier`.
pub(super) fn on_ground_slam_aoe(call: &mut Call) {
    let si = call.arg_handle(0);
    if !is_player_si(&si) {
        return;
    }
    let range_mod = call.arg_number(3).unwrap_or(0.0) as f32;
    let now = super::super::melee::real_time();
    let fire = with_mp(|s| {
        s.last_range_mod = range_mod;
        if now - s.last_aoe_haptic_at >= 0.25 {
            s.last_aoe_haptic_at = now;
            true
        } else {
            false
        }
    });
    if fire {
        cvr_rig::vrik::haptics::play_envelope(3, 10, [(1.0, 55.0), (0.65, 65.0), (0.25, 55.0)]);
        cvr_host::log!("[vr_perks] Native GroundSlam shockwave landed (epicenterRangeMod={range_mod:.2})\n");
    }
}

/// #7 Kinetic Absorption / #8 Clapback / #25 Seeing Double: distinct counter-ready haptic accent
/// when player physically blocks (`10`, `12`) or parries/deflects (`11`, `13`) an incoming blow.
pub(super) fn on_player_guard_hit(kind: i32, hands: i32) {
    if !GUARD_PARRY_CYBERWARE.load(Ordering::Relaxed) || hands == 0 {
        return;
    }
    if kind == 11 || kind == 13 {
        // Parry / deflect counter window accent.
        cvr_rig::vrik::haptics::play_envelope(hands, 8, [(0.90, 26.0), (0.0, 18.0), (0.70, 32.0)]);
    } else if kind == 10 || kind == 12 {
        // Blunt physical absorption thump.
        cvr_rig::vrik::haptics::play_envelope(hands, 6, [(0.65, 30.0), (0.25, 25.0), (0.0, 0.0)]);
    }
}

fn hide_pyromania_arc(s: &mut MeleePerksState) {
    if !s.arc_active && s.arc_dots.is_empty() {
        return;
    }
    for d in &mut s.arc_dots {
        if d.visible && !d.entity.is_null() {
            // Park cleanly underground so re-show is instant with zero respawn hitch.
            sp::set_world(&d.entity, [0.0, 0.0, -500.0], [0.0, 0.0, 0.0, 1.0]);
            d.visible = false;
        }
    }
    s.arc_active = false;
}

fn clear_pyromania_arc(s: &mut MeleePerksState) {
    if !s.arc_dots.is_empty() {
        sp::clear(ARC_TAG);
        s.arc_dots.clear();
    }
    s.arc_active = false;
}

/// #30 Pyromania: lightweight 3D parabolic throw trajectory arc rendered STRICTLY when `Tech_Left_Milestone_3 >= 1`
/// AND player holds an armed belt grenade (throttled to 25 Hz raycasts, zero VM view queries).
fn update_pyromania_arc(ctx: &VrPerkContext, s: &mut MeleePerksState) {
    if !ctx.has(PerkId::Pyromania, 1) {
        clear_pyromania_arc(s);
        return;
    }
    let Some((_side, origin, aim_vel)) = super::super::belt::armed_grenade_pose() else {
        hide_pyromania_arc(s);
        return;
    };
    // SAFETY: reads published per-frame VR eye pose without script VM calls.
    let (wp, wq) = unsafe {
        (
            cvr_rig::vrik::hand_body::view_world_pos(),
            cvr_rig::vrik::hand_body::view_world_rot(),
        )
    };
    if wp[3] <= 0.5 {
        hide_pyromania_arc(s);
        return;
    }
    let eye = [f64::from(wp[0]), f64::from(wp[1]), f64::from(wp[2])];
    let eq = [f64::from(wq[0]), f64::from(wq[1]), f64::from(wq[2]), f64::from(wq[3])];

    // Integrate ballistic curve (gravity -9.81 m/s²) with static collision clip.
    let v_speed = dot(aim_vel, aim_vel).sqrt();
    let v0 = if v_speed >= 3.0 {
        aim_vel
    } else {
        let gx = 2.0 * (eq[0] * eq[1] - eq[3] * eq[2]);
        let gy = 1.0 - 2.0 * (eq[0] * eq[0] + eq[2] * eq[2]);
        let gz = 2.0 * (eq[1] * eq[2] + eq[3] * eq[0]);
        let dir = norm([gx, gy, (gz + 0.28).clamp(-0.5, 0.85)]);
        mul(dir, 12.5)
    };

    // Throttle static collision raycasts to 25 Hz while still updating billboard pose smoothly.
    let do_raycast = ctx.now - s.last_arc_raycast >= 0.04;
    if do_raycast {
        s.last_arc_raycast = ctx.now;
    }
    let sq = if do_raycast {
        super::super::game_system("GetSpatialQueriesSystem")
    } else {
        Handle::null()
    };
    let mut pts: [Option<V3>; ARC_DOTS] = [None; ARC_DOTS];
    let mut prev = origin;
    let dt_step = 0.14;
    let mut vel = v0;
    let mut hit_surface = false;

    for (idx, slot) in pts.iter_mut().enumerate() {
        if hit_surface {
            break;
        }
        let next = [
            prev[0] + vel[0] * dt_step,
            prev[1] + vel[1] * dt_step,
            prev[2] + vel[2] * dt_step - 0.5 * 9.81 * dt_step * dt_step,
        ];
        vel[2] -= 9.81 * dt_step;
        if do_raycast && !sq.is_null() && idx < 5 {
            if let Ok(Some(hit)) = super::super::view::raycast(
                sq.instance,
                "SyncRaycastByQueryPreset",
                prev,
                next,
                "Sight Blocker",
                &[Value::Bool(true), Value::Bool(false)],
            ) {
                *slot = Some(add(hit, [0.0, 0.0, 0.05]));
                hit_surface = true;
                continue;
            }
        }
        *slot = Some(next);
        prev = next;
    }

    // Lazily spawn pool of `ARC_DOTS` markers on first armed grenade with Pyromania owned.
    if s.arc_dots.is_empty() {
        for _ in 0..ARC_DOTS {
            let id = sp::spawn(ARC_ENT, [0.0, 0.0, -500.0], [0.0, 0.0, 0.0, 1.0], ARC_TAG);
            s.arc_dots.push(ArcDot { id, entity: Handle::null(), visible: false });
        }
    }

    s.arc_active = true;
    for (i, dot_slot) in s.arc_dots.iter_mut().enumerate() {
        if dot_slot.entity.is_null() {
            dot_slot.entity = sp::find_entity(dot_slot.id);
        }
        if dot_slot.entity.is_null() {
            continue;
        }
        if let Some(p) = pts[i] {
            let to_eye = norm(sub(eye, p));
            let r_ax = norm(cross(to_eye, [0.0, 0.0, 1.0]));
            let u_ax = cross(r_ax, to_eye);
            let q = quat_from_basis(r_ax, mul(to_eye, -1.0), u_ax);
            sp::set_world(&dot_slot.entity, p, q);
            dot_slot.visible = true;
        } else if dot_slot.visible {
            sp::set_world(&dot_slot.entity, [0.0, 0.0, -500.0], [0.0, 0.0, 0.0, 1.0]);
            dot_slot.visible = false;
        }
    }
}

pub(super) fn tick(ctx: &VrPerkContext) {
    let active_play = ctx.is_gameplay_active() && !ctx.in_vehicle;

    if !active_play {
        // Keep prev_r3 in sync across menu/vehicle transitions so holding R3 while closing a menu never fires.
        let r3_now = super::shared(159) > 0.5;
        with_mp(|s| {
            s.prev_r3 = r3_now;
            s.tap_until = -10.0;
        });
        GROUND_SLAM_TAP_ACTIVE.store(false, Ordering::Relaxed);
        if MELEE_COOLDOWN_MULT_BITS.load(Ordering::Relaxed) != 1.0f32.to_bits() {
            MELEE_COOLDOWN_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
        }
        if MELEE_SPEED_DMG_MULT_BITS.load(Ordering::Relaxed) != 1.0f32.to_bits() {
            MELEE_SPEED_DMG_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
        }
        if SKULLCRACKER_MULT_BITS.load(Ordering::Relaxed) != 1.0f32.to_bits() {
            SKULLCRACKER_MULT_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
        }
        if STRONG_VELOCITY_BLUNT.load(Ordering::Relaxed) {
            STRONG_VELOCITY_BLUNT.store(false, Ordering::Relaxed);
        }
        if STRONG_VELOCITY_KNIFE.load(Ordering::Relaxed) {
            STRONG_VELOCITY_KNIFE.store(false, Ordering::Relaxed);
        }
        if PYRO_ARC_LIVE.load(Ordering::Relaxed) {
            with_mp(|s| hide_pyromania_arc(s));
            PYRO_ARC_LIVE.store(false, Ordering::Relaxed);
        }
        return;
    }

    // ---- #4 Skullcracker: stamina-scaled physical QuickMelee damage bonus (dirty-checked atomic write)
    let skull_mult = if ctx.has(PerkId::Skullcracker, 1) {
        let missing = (1.0 - ctx.stamina_pct).clamp(0.0, 1.0);
        (1.25 + 0.50 * missing).clamp(1.25, 1.75)
    } else {
        1.0
    };
    let skull_bits = skull_mult.to_bits();
    if SKULLCRACKER_MULT_BITS.load(Ordering::Relaxed) != skull_bits {
        SKULLCRACKER_MULT_BITS.store(skull_bits, Ordering::Relaxed);
    }

    // ---- #9 Breakthrough, #47 Accelerated Toxin Absorption, #54 Limiter Removal
    let vel_blunt = (ctx.has(PerkId::Breakthrough, 1) && ctx.weapon_class == WeaponClass::Blunt)
        || (ctx.has(PerkId::LimiterRemoval, 1) && ctx.cyber_kind == 1 && ctx.weapon_trigger_held());
    if STRONG_VELOCITY_BLUNT.load(Ordering::Relaxed) != vel_blunt {
        STRONG_VELOCITY_BLUNT.store(vel_blunt, Ordering::Relaxed);
    }
    let vel_knife = ctx.has(PerkId::AcceleratedToxin, 1)
        && (ctx.weapon_class == WeaponClass::Throwable || ctx.is_throwable);
    if STRONG_VELOCITY_KNIFE.load(Ordering::Relaxed) != vel_knife {
        STRONG_VELOCITY_KNIFE.store(vel_knife, Ordering::Relaxed);
    }

    // ---- #10 Quake Lv2, #26 Bladerunner Lv2, #27 Flash of Steel -> hit cooldown & swing-speed damage bonus
    let mut cd_mult: f32 = 1.0;
    let mut spd_dmg: f32 = 1.0;
    if ctx.weapon_class == WeaponClass::Blunt && ctx.has(PerkId::Quake, 2) {
        cd_mult = cd_mult.min(0.85);
        spd_dmg = spd_dmg.max(1.15);
    }
    if ctx.weapon_class == WeaponClass::Blade && ctx.has(PerkId::Bladerunner, 2) {
        cd_mult = cd_mult.min(0.85);
        spd_dmg = spd_dmg.max(1.15);
    }
    if ctx.weapon_class == WeaponClass::Blade && ctx.has(PerkId::FlashOfSteel, 1) && flash_of_steel_active(ctx.now) {
        cd_mult = cd_mult.min(0.76);
        spd_dmg = spd_dmg.max(1.28);
    }
    let cd_bits = cd_mult.to_bits();
    if MELEE_COOLDOWN_MULT_BITS.load(Ordering::Relaxed) != cd_bits {
        MELEE_COOLDOWN_MULT_BITS.store(cd_bits, Ordering::Relaxed);
    }
    let dmg_bits = spd_dmg.to_bits();
    if MELEE_SPEED_DMG_MULT_BITS.load(Ordering::Relaxed) != dmg_bits {
        MELEE_SPEED_DMG_MULT_BITS.store(dmg_bits, Ordering::Relaxed);
    }

    // ---- #10 Quake Lv3 & #11 Superhero Landing / Epicenter:
    // Press Right Stick Click (R3, shared slot 159) while holding a melee weapon to drive the game's
    // native `MeleeGroundSlamAttack` -> `AirHover` -> `SuperheroFall` -> `SuperheroLand` state machine.
    // Firearms keep R3 strictly for slide/bolt release because `weapon_class.is_melee()` is false for guns.
    let r3_now = super::shared(159) > 0.5;
    let melee_ready_for_r3 = !ctx.weapon.is_null()
        && ctx.weapon_class.is_melee()
        && !ctx.in_scanner
        && !super::finishers::action_active();
    let real_now = super::super::melee::real_time();
    let tap_live = with_mp(|s| {
        if ctx.equip_changed_this_frame || !melee_ready_for_r3 {
            s.tap_until = -10.0;
        }
        if melee_ready_for_r3 && r3_now && !s.prev_r3 {
            s.tap_until = real_now + GROUND_SLAM_TAP_WINDOW;
        }
        s.prev_r3 = r3_now;
        real_now < s.tap_until
    });
    if GROUND_SLAM_TAP_ACTIVE.load(Ordering::Relaxed) != tap_live {
        GROUND_SLAM_TAP_ACTIVE.store(tap_live, Ordering::Relaxed);
    }

    // ---- #48 Juggler: detect instant throwable cooldown reset -> return haptic pulse + 3D audio chime (SE throttled 10 Hz!)
    if ctx.has(PerkId::Juggler, 1) && (ctx.weapon_class == WeaponClass::Throwable || ctx.is_throwable) && !ctx.weapon.is_null() {
        let recovering = super::super::melee_throw::recovering(&ctx.weapon);
        let (mut chime, check_se) = with_mp(|s| {
            let mut fire = false;
            if recovering && !s.was_recovering {
                s.recover_started = ctx.now;
            } else if !recovering && s.was_recovering {
                let dur = ctx.now - s.recover_started;
                if dur <= 0.65 && ctx.now - s.last_juggler_chime >= 0.40 {
                    fire = true;
                }
            }
            s.was_recovering = recovering;
            let want_se = !fire && !recovering && ctx.now - s.last_juggler_chime >= 1.2 && ctx.now - s.last_juggler_se_poll >= 0.10;
            if want_se {
                s.last_juggler_se_poll = ctx.now;
            }
            if fire {
                s.last_juggler_chime = ctx.now;
                s.juggler_count += 1;
            }
            (fire, want_se)
        });
        if check_se && has_status_effect(&ctx.player, "BaseStatusEffect.JugglerSE") {
            with_mp(|s| {
                s.last_juggler_chime = ctx.now;
                s.juggler_count += 1;
            });
            chime = true;
        }
        if chime {
            play_sound_on(&ctx.weapon, "w_melee_knife_equip");
            cvr_rig::vrik::haptics::play_envelope(ctx.weapon_hand_mask, 7, [(0.55, 22.0), (0.0, 18.0), (0.75, 26.0)]);
        }
    }

    // ---- #30 Pyromania: lock-free fast path (zero mutexes / zero raycasts unless Pyromania owned & grenade armed!)
    let pyro_armed = ctx.has(PerkId::Pyromania, 1) && super::super::belt::has_armed_grenade();
    if pyro_armed {
        PYRO_ARC_LIVE.store(true, Ordering::Relaxed);
        with_mp(|s| update_pyromania_arc(ctx, s));
    } else if PYRO_ARC_LIVE.load(Ordering::Relaxed) {
        with_mp(|s| {
            if !ctx.has(PerkId::Pyromania, 1) {
                clear_pyromania_arc(s);
            } else {
                hide_pyromania_arc(s);
            }
        });
        PYRO_ARC_LIVE.store(false, Ordering::Relaxed);
    }
}

pub(super) fn on_menu_or_pause(_ctx: &VrPerkContext) {
    PYRO_ARC_LIVE.store(false, Ordering::Relaxed);
    clear_ground_slam_tap();
    with_mp(|s| hide_pyromania_arc(s));
}

pub(super) fn detach() {
    PYRO_ARC_LIVE.store(false, Ordering::Relaxed);
    GROUND_SLAM_TAP_ACTIVE.store(false, Ordering::Relaxed);
    with_mp(|s| {
        clear_pyromania_arc(s);
        *s = MeleePerksState::default();
    });
}

pub(super) fn dev(arg: &str) -> String {
    let arg = arg.trim();
    if arg == "trigger" || arg == "sim" {
        let now = super::super::melee::real_time();
        with_mp(|s| s.tap_until = now + GROUND_SLAM_TAP_WINDOW);
        GROUND_SLAM_TAP_ACTIVE.store(true, Ordering::Relaxed);
        return "armed native GroundSlam/SuperheroLanding R3 tap (0.20s window)".into();
    }
    if arg == "clear_cd" || arg == "reset" {
        let pl = super::super::belt::player();
        super::remove_status_effect(&pl, "BaseStatusEffect.GroundSlamCooldown");
        return "cleared BaseStatusEffect.GroundSlamCooldown".into();
    }
    let pl = super::super::belt::player();
    let peid = super::super::frame_entity_id(&pl).unwrap_or(0);
    let can_ground = super::get_stat_value(peid, "CanGroundSlamOnGround") > 0.5;
    let can_air = super::get_stat_value(peid, "CanGroundSlamInAir") > 0.5;
    let cd = has_status_effect(&pl, "BaseStatusEffect.GroundSlamCooldown");
    let (_, loco_det, _) = super::super::vrik::locomotion_snapshot();
    with_mp(|s| {
        format!(
            "melee_perks(quakes={} airSlams={} lastRangeMod={:.2} canGround={} canAir={} cd={} locoDet={} tap={} jugglers={} pyroArc={})",
            s.quake_count,
            s.air_slam_count,
            s.last_range_mod,
            can_ground,
            can_air,
            cd,
            loco_det,
            ground_slam_tap_active(),
            s.juggler_count,
            s.arc_active
        )
    })
}
