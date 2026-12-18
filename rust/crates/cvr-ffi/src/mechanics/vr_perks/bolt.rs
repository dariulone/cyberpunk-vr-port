//! Diegetic Tech-weapon Bolt cues (#31 Bolt, #32 In Charge, #33 Internal Clock) — zero Redscript.
//!
//! Hooks `WeaponObject::PlayPerfectChargeUIEvent(type: CName)` and `WeaponObject::OnUpdateWeaponCharge`
//! via `script_hooks` (`Kind::After`) and drives 3 synchronized channels strictly when `Bolt >= 3`:
//!   1. Haptics: ramping charge vibration -> crisp double-tap envelope on Bolt sweet-spot entry ->
//!      rhythmic gentle hold pulse when `In Charge` (#32) holds full charge -> punchy discharge thump
//!      on `perfectChargeShot` -> clean instant cutoff on `perfectChargeFailed` / holster / menu.
//!   2. 3D weapon audio click: `GameObject.PlaySound` on the weapon, strictly deduped once per entry.
//!   3. Diegetic weapon glow: `GameObjectEffectHelper.StartEffectEvent` / `StopEffectEvent` synced to
//!      the live Bolt window (automatically honoring `Internal Clock` #33's wider window!).

use super::{cname, fast_weapon_charge_norm, play_sound_on, start_effect_on, stop_effect_on, PerkId, VrPerkContext, WeaponEvo};
use crate::script_hooks::Call;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoltPhase {
    Idle,
    Charging,
    InWindow,
    HoldingFull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoltEvent {
    None,
    Start,
    Charged,
    Failed,
    Shot,
}

// Lock-free inbox written by script hooks on the main thread and consumed inside `bolt::tick`.
// `ACTIVE_WEAPON_PTR` gates BOTH hooks to the player's currently equipped Tech weapon when Bolt >= 3,
// preventing NPC weapons from clobbering state or paying RTTI cost when Bolt is inactive.
static ACTIVE_WEAPON_PTR: AtomicU64 = AtomicU64::new(0);
static BOLT_IDLE: AtomicBool = AtomicBool::new(true);
static HOOK_EVENT: AtomicU32 = AtomicU32::new(0); // 1=Start, 2=Charged, 3=Failed, 4=Shot
static HOOK_CHARGE_BITS: AtomicU32 = AtomicU32::new(0);
static HOOK_WEAPON_PTR: AtomicU64 = AtomicU64::new(0);

struct BoltState {
    phase: BoltPhase,
    weapon_eid: u64,
    glow_weapon: WeakHandle,
    glow_active: bool,
    window_started: f64,
    window_sound_played: bool,
    charge_norm: f32,
    ramp_pulse_at: f64,
    hold_pulse_at: f64,
    event_count: u32,
    shot_count: u32,
    last_event_label: &'static str,
}

// SAFETY: `WeakHandle` is only accessed on the game's main thread.
unsafe impl Send for BoltState {}

impl Default for BoltState {
    fn default() -> Self {
        Self {
            phase: BoltPhase::Idle,
            weapon_eid: 0,
            glow_weapon: WeakHandle::null(),
            glow_active: false,
            window_started: 0.0,
            window_sound_played: false,
            charge_norm: 0.0,
            ramp_pulse_at: -10.0,
            hold_pulse_at: -10.0,
            event_count: 0,
            shot_count: 0,
            last_event_label: "none",
        }
    }
}

static BOLT: Mutex<Option<BoltState>> = Mutex::new(None);

fn with_bolt<T>(f: impl FnOnce(&mut BoltState) -> T) -> T {
    let mut g = BOLT.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(BoltState::default);
    f(s)
}

/// `WeaponObject::PlayPerfectChargeUIEvent(type: CName)` (`Kind::After`).
/// Receives exact engine CNames: `perfectChargeStart`, `perfectChargeCharged`, `perfectChargeFailed`, `perfectChargeShot`.
pub(super) fn on_perfect_charge_ui_event(call: &mut Call) {
    let active_ptr = ACTIVE_WEAPON_PTR.load(Ordering::Relaxed);
    if active_ptr == 0 {
        return;
    }
    let this = call.this();
    let ptr = this.instance as usize as u64;
    if ptr == 0 || ptr != active_ptr {
        return;
    }
    let name = call.arg_u64(0);
    let code = if name == cname("perfectChargeStart") {
        1
    } else if name == cname("perfectChargeCharged") {
        2
    } else if name == cname("perfectChargeFailed") {
        3
    } else if name == cname("perfectChargeShot") {
        4
    } else {
        0
    };
    if code != 0 {
        HOOK_WEAPON_PTR.store(ptr, Ordering::Relaxed);
        HOOK_EVENT.store(code, Ordering::Release);
    }
}

/// `WeaponObject::OnUpdateWeaponCharge(evt)` (`Kind::After`).
pub(super) fn on_update_weapon_charge(call: &mut Call) {
    let active_ptr = ACTIVE_WEAPON_PTR.load(Ordering::Relaxed);
    if active_ptr == 0 {
        return;
    }
    let this = call.this();
    let ptr = this.instance as usize as u64;
    if ptr == 0 || ptr != active_ptr {
        return;
    }
    let charge = fast_weapon_charge_norm(&this);
    HOOK_WEAPON_PTR.store(ptr, Ordering::Relaxed);
    HOOK_CHARGE_BITS.store(charge.to_bits(), Ordering::Relaxed);
}

fn stop_glow(s: &mut BoltState) {
    if s.glow_active {
        let w = s.glow_weapon.lock();
        if !w.is_null() {
            stop_effect_on(&w, "tech_weapon_charge");
            stop_effect_on(&w, "perfect_charge");
        }
        s.glow_active = false;
        s.glow_weapon = WeakHandle::null();
    }
}

fn start_glow(s: &mut BoltState, weapon: &Handle) {
    if !weapon.is_null() && !s.glow_active {
        start_effect_on(weapon, "tech_weapon_charge");
        start_effect_on(weapon, "perfect_charge");
        s.glow_weapon = WeakHandle::from_handle(weapon);
        s.glow_active = true;
    }
}

fn take_hook_event() -> BoltEvent {
    match HOOK_EVENT.swap(0, Ordering::AcqRel) {
        1 => BoltEvent::Start,
        2 => BoltEvent::Charged,
        3 => BoltEvent::Failed,
        4 => BoltEvent::Shot,
        _ => BoltEvent::None,
    }
}

pub(super) fn tick(ctx: &VrPerkContext) {
    let bolt_ready = ctx.is_gameplay_active()
        && !ctx.weapon.is_null()
        && ctx.weapon_evo == WeaponEvo::Tech
        && ctx.has(PerkId::Bolt, 3);

    if !bolt_ready {
        if ACTIVE_WEAPON_PTR.load(Ordering::Relaxed) != 0 {
            ACTIVE_WEAPON_PTR.store(0, Ordering::Relaxed);
        }
        let _ = take_hook_event();
        if !BOLT_IDLE.load(Ordering::Relaxed) {
            with_bolt(|s| {
                if s.phase != BoltPhase::Idle || s.glow_active {
                    stop_glow(s);
                    s.phase = BoltPhase::Idle;
                    s.window_sound_played = false;
                    s.charge_norm = 0.0;
                }
            });
            BOLT_IDLE.store(true, Ordering::Relaxed);
        }
        return;
    }

    let wptr = ctx.weapon.instance as usize as u64;
    if ACTIVE_WEAPON_PTR.load(Ordering::Relaxed) != wptr {
        ACTIVE_WEAPON_PTR.store(wptr, Ordering::Relaxed);
    }
    BOLT_IDLE.store(false, Ordering::Relaxed);

    let ev = take_hook_event();
    let in_charge = ctx.has(PerkId::InCharge, 1);
    let internal_clock = ctx.has(PerkId::InternalClock, 1);
    let hand = ctx.weapon_hand_mask;

    // Live charge normalized from hook (fallback via cached fast invoke when trigger held at 0).
    let hook_ptr = HOOK_WEAPON_PTR.load(Ordering::Relaxed);
    let mut charge = if hook_ptr == wptr {
        f32::from_bits(HOOK_CHARGE_BITS.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if ctx.weapon_trigger_held() && charge <= 0.001 {
        charge = fast_weapon_charge_norm(&ctx.weapon);
    }

    with_bolt(|s| {
        if s.weapon_eid != ctx.weapon_eid {
            stop_glow(s);
            s.weapon_eid = ctx.weapon_eid;
            s.phase = BoltPhase::Idle;
            s.window_sound_played = false;
            s.charge_norm = 0.0;
        }
        s.charge_norm = charge;

        // 1. Handle authoritative engine Bolt UI events first.
        match ev {
            BoltEvent::Start => {
                s.event_count += 1;
                s.last_event_label = "perfectChargeStart";
                s.phase = BoltPhase::Charging;
                s.window_sound_played = false;
            }
            BoltEvent::Charged => {
                s.event_count += 1;
                s.last_event_label = "perfectChargeCharged";
                s.phase = BoltPhase::InWindow;
                s.window_started = ctx.now;
                start_glow(s, &ctx.weapon);
                // Crisp double-tap Bolt sweet-spot haptic envelope.
                cvr_rig::vrik::haptics::play_envelope(hand, 8, [(0.88, 28.0), (0.0, 22.0), (0.95, 38.0)]);
                if !s.window_sound_played {
                    s.window_sound_played = true;
                    // 3D diegetic click directly on the weapon entity (strictly once per entry).
                    play_sound_on(&ctx.weapon, "ui_focus_mode_zooming_in_step_change");
                }
            }
            BoltEvent::Shot => {
                s.event_count += 1;
                s.shot_count += 1;
                s.last_event_label = "perfectChargeShot";
                stop_glow(s);
                s.phase = BoltPhase::Idle;
                s.window_sound_played = false;
                // Distinct discharge thump confirming a successful Bolt release.
                cvr_rig::vrik::haptics::play_envelope(hand, 9, [(1.0, 42.0), (0.45, 36.0), (0.0, 0.0)]);
                return;
            }
            BoltEvent::Failed => {
                s.event_count += 1;
                s.last_event_label = "perfectChargeFailed";
                stop_glow(s);
                s.phase = BoltPhase::Idle;
                s.window_sound_played = false;
                return;
            }
            BoltEvent::None => {}
        }

        // 2. Continuous phase update synced with charge & trigger state.
        if !ctx.weapon_trigger_held() && charge < 0.05 {
            if s.phase != BoltPhase::Idle || s.glow_active {
                stop_glow(s);
                s.phase = BoltPhase::Idle;
                s.window_sound_played = false;
            }
            return;
        }

        match s.phase {
            BoltPhase::Idle => {
                if ctx.weapon_trigger_held() && charge >= 0.12 {
                    s.phase = BoltPhase::Charging;
                    s.window_sound_played = false;
                }
            }
            BoltPhase::Charging => {
                // Ramping continuous charge feedback while trigger is building charge (0.12..0.40 amplitude).
                if charge >= 0.15 && ctx.now - s.ramp_pulse_at >= 0.055 {
                    s.ramp_pulse_at = ctx.now;
                    let amp = (0.12 + 0.28 * charge).clamp(0.12, 0.40);
                    cvr_rig::vrik::haptics::play_continuous(hand, amp, 50.0);
                }
                // #32 In Charge: if full charge is held cleanly at >= 0.99 after window closes, switch to rhythmic hold.
                if in_charge && charge >= 0.99 && ctx.weapon_trigger_held() {
                    s.phase = BoltPhase::HoldingFull;
                    s.hold_pulse_at = ctx.now - 0.30;
                }
            }
            BoltPhase::InWindow => {
                // Keep diegetic glow & gentle buzz alive during the window (honors #33 Internal Clock extended window).
                let max_window = if internal_clock { 0.72 } else { 0.42 };
                if ctx.now - s.window_started > max_window {
                    stop_glow(s);
                    if in_charge && charge >= 0.98 && ctx.weapon_trigger_held() {
                        s.phase = BoltPhase::HoldingFull;
                        s.hold_pulse_at = ctx.now;
                    } else {
                        s.phase = BoltPhase::Idle;
                    }
                    s.window_sound_played = false;
                } else if ctx.now - s.ramp_pulse_at >= 0.07 {
                    s.ramp_pulse_at = ctx.now;
                    cvr_rig::vrik::haptics::play_continuous(hand, 0.34, 48.0);
                }
            }
            BoltPhase::HoldingFull => {
                // #32 In Charge: distinct gentle rhythmic pulse (every 0.34 s) while holding full charge without firing.
                if !in_charge || !ctx.weapon_trigger_held() || charge < 0.90 {
                    stop_glow(s);
                    s.phase = BoltPhase::Idle;
                    s.window_sound_played = false;
                } else if ctx.now - s.hold_pulse_at >= 0.34 {
                    s.hold_pulse_at = ctx.now;
                    cvr_rig::vrik::haptics::play_continuous(hand, 0.22, 32.0);
                }
            }
        }
    });
}

pub(super) fn on_menu_or_pause() {
    with_bolt(|s| {
        stop_glow(s);
        s.phase = BoltPhase::Idle;
        s.window_sound_played = false;
    });
}

pub(super) fn detach() {
    HOOK_EVENT.store(0, Ordering::Relaxed);
    HOOK_CHARGE_BITS.store(0, Ordering::Relaxed);
    HOOK_WEAPON_PTR.store(0, Ordering::Relaxed);
    with_bolt(|s| {
        stop_glow(s);
        *s = BoltState::default();
    });
}

pub(super) fn dev_status() -> String {
    with_bolt(|s| {
        format!(
            "bolt(phase={:?} chg={:.2} glow={} evs={} shots={} last={})",
            s.phase, s.charge_norm, s.glow_active, s.event_count, s.shot_count, s.last_event_label
        )
    })
}

pub(super) fn dev(arg: &str) -> String {
    if arg == "sim_window" {
        // Trigger a live diegetic Bolt window cue on the currently equipped weapon (for simulator showcase / verification).
        let player = super::super::belt::player();
        let wpn = super::super::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
        if wpn.is_null() {
            return "no weapon equipped".into();
        }
        HOOK_WEAPON_PTR.store(wpn.instance as usize as u64, Ordering::Relaxed);
        HOOK_CHARGE_BITS.store(0.86f32.to_bits(), Ordering::Relaxed);
        HOOK_EVENT.store(2, Ordering::Release);
        return "simulated perfectChargeCharged".into();
    }
    dev_status()
}
