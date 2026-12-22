//! Blade Protocol VR 1-to-1 Mantis Blades Deploy/Retract & Dynamic Articulation driver
//! (`init.lua:7944-8068, 8529-8688` + `blade_input.lua`).
//!
//! Drives `cvr_rig::vrik::mantis_playback::commit_pose` using Cyberpunk 2077's real
//! `melee_equip` / `melee_unequip` bone tracks and `BladeSpring` articulation in `cvr-rig`,
//! progressive draw cues (`w_cyb_mantis_mechanical` -> `whoosh_synth` -> `scrape_medium` + `whoosh_fast`),
//! extension-lock clicks, stowed closed-arm sleeves, auto-unequip via `mantis_playback::both_closed`,
//! and left-ear Kiroshi scanner (spatially disambiguated from `vr_healing.rs`).

use super::{
    dot3, len3, play_haptic, play_sound, sub3, v3_add, v3_mul, Config, HandWorldSnapshot,
};
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const OPEN_SECONDS: f32 = 0.28;
const CLOSE_SECONDS: f32 = 0.32;
const TRIGGER_PRESS_THRESH: f32 = 0.55;
const TRIGGER_RELEASE_THRESH: f32 = 0.35;
const REARM_WAIT_SECS: f32 = 0.28;
const CLOSED_UNEQUIP_SECS: f32 = 0.12;
const CLOSED_TIMEOUT_SECS: f32 = 0.85;
const REQUEST_TIMEOUT_SECS: f32 = 1.20;
const STRONG_SUPPRESS_WINDOW: f64 = 0.35;
const MOTION_CLICK_COOLDOWN: f32 = 1.10;
const SCANNER_EAR_RADIUS: f32 = 0.14;
const SCANNER_HOLD_SECS: f32 = 0.16;
const SCANNER_COOLDOWN: f64 = 0.65;
/// Neck-forward clearance matching `vr_healing.rs::SHOULDER_MAX_F = 0.03`: left-ear scanner only
/// triggers strictly in front of the neck plane so it never overlaps behind-left-shoulder healing.
const SCANNER_MIN_FWD_FROM_NECK: f32 = 0.035;

/// Exact Blade Protocol progressive draw cues (`init.lua:8800-8804`).
const DRAW_SOUND_CUES: [&[&str]; 3] = [
    &["w_cyb_mantis_mechanical"],
    &["w_cyb_mantis_whoosh_synth"],
    &["w_cyb_mantis_scrape_medium", "w_cyb_mantis_whoosh_fast"],
];

/// Exact Blade Protocol fold cues (`init.lua:8805-8807`).
const FOLD_SOUNDS: [&str; 3] = [
    "w_cyb_mantis_unequip",
    "w_cyb_mantis_whoosh_synth",
    "w_cyb_mantis_ring",
];

/// Published lock-free per-hand deployment fraction (0.0 = stowed, 1.0 = fully open) for `weapon_combat.rs`.
static DEPLOY_FRAC: [AtomicU32; 2] = [AtomicU32::new(0x3f80_0000), AtomicU32::new(0x3f80_0000)];
/// True while a hand is within the deploy/retract flick window (suppresses `strong` swing flag).
static SUPPRESS_STRONG: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

#[inline]
pub fn published_deploy(side: usize) -> f32 {
    if side < 2 {
        f32::from_bits(DEPLOY_FRAC[side].load(Ordering::Acquire))
    } else {
        1.0
    }
}

#[inline]
pub fn suppress_strong(side: usize) -> bool {
    side < 2 && SUPPRESS_STRONG[side].load(Ordering::Acquire)
}

#[inline]
fn rig_now_ms() -> u64 {
    // SAFETY: monotonic millisecond clock in cvr-rig.
    unsafe { cvr_rig::vrik::gestures::now_ms() }
}

/// Exact `blade_input.lua` omnidirectional wrist-flick integrator.
/// Integrates vector displacement rather than scalar speed so oscillating wrist tremor cancels out.
#[derive(Clone, Copy, Default, Debug)]
pub struct FlickDetector {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub count: u32,
    pub peak: f32,
    pub travel: f32,
    pub pause: f32,
}

impl FlickDetector {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns `true` when an intentional omnidirectional wrist flick completes.
    /// Exact formula from Blade Protocol `blade_input.lua`:
    /// `scale = 1 + (50 - clamp(sens, 0, 100)) * 0.009`
    /// triggers when `count >= 2 && peak >= 0.48 * scale && travel >= 0.105 * scale`.
    pub fn advance(&mut self, vel: [f32; 3], dt: f32, sensitivity: i32) -> bool {
        let speed = len3(vel);
        if !speed.is_finite() || speed > 12.0 || speed < 0.20 || dt <= 0.0 || dt > 0.10 {
            self.pause += dt.max(0.0);
            if !speed.is_finite() || speed > 12.0 || self.pause >= 0.16 || dt > 0.10 {
                self.x = 0.0;
                self.y = 0.0;
                self.z = 0.0;
                self.count = 0;
                self.peak = 0.0;
                self.travel = 0.0;
            }
            return false;
        }
        self.pause = 0.0;
        self.x += vel[0] * dt;
        self.y += vel[1] * dt;
        self.z += vel[2] * dt;
        self.count += 1;
        self.travel = len3([self.x, self.y, self.z]);
        if speed > self.peak {
            self.peak = speed;
        }
        let sens = (sensitivity.clamp(0, 100)) as f32;
        let scale = 1.0 + (50.0 - sens) * 0.009;
        self.count >= 2 && self.peak >= 0.48 * scale && self.travel >= 0.105 * scale
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingAction {
    Deploy,
    Retract,
}

#[derive(Clone, Copy, Debug)]
struct PendingReq {
    action: PendingAction,
    side: usize,
    paired: bool,
    remaining: f32,
}

/// Context passed into `DeployState::tick` describing active combat/traversal locks per hand.
#[derive(Clone, Copy, Default)]
pub struct DeployContext {
    pub unarmed: bool,
    pub mantis_equipped: bool,
    pub fists_selected: bool,
    pub climbing_sides: [bool; 2],
    pub mounting: bool,
    pub was_gripping: [bool; 2],
    pub parrying: [bool; 2],
    pub touching_world: [bool; 2],
    pub impaling: [bool; 2],
    pub dive_active: bool,
    pub airborne: bool,
    pub dodge_active: bool,
}

#[derive(Default)]
struct HandDeploy {
    open: bool,
    progress: f32,
    published_progress: f32,
    retract_clip: bool,
    draw_cue: Option<usize>,
    fold_sound_played: bool,
    flick: FlickDetector,
    stroke_active: bool,
    stroke_retract: bool,
    trig_down: bool,
    trig_blocked: bool,
    rearm_wait: f32,
    suppress_strong_until: f64,
    prev_track_pos: Option<[f32; 3]>,
}

#[derive(Default)]
pub struct DeployState {
    hands: [HandDeploy; 2],
    controlled: bool,
    was_mantis_equipped: bool,
    has_mantis_installed: bool,
    last_implant_check: f64,
    pending: Option<PendingReq>,
    paired_action: Option<bool>,
    closed_secs: f32,
    motion_cooldown: f32,
    cached_player_eid: u64,
    stowed_sleeves: [WeakHandle; 2],
    sleeves_probed: bool,
    sleeves_visible: [Option<bool>; 2],
    scanner_hold: f32,
    scanner_last_toggle: f64,
    pub toggle_count: u32,
}

impl DeployState {
    pub fn reset(&mut self) {
        self.hands = [HandDeploy::default(), HandDeploy::default()];
        self.controlled = false;
        self.was_mantis_equipped = false;
        self.has_mantis_installed = false;
        self.last_implant_check = -10.0;
        self.pending = None;
        self.paired_action = None;
        self.closed_secs = 0.0;
        self.motion_cooldown = 0.0;
        self.cached_player_eid = 0;
        self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
        self.sleeves_probed = false;
        self.sleeves_visible = [None, None];
        self.scanner_hold = 0.0;
        for s in 0..2 {
            DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
            SUPPRESS_STRONG[s].store(false, Ordering::Release);
        }
        cvr_rig::vrik::mantis_playback::reset_all();
    }

    pub fn has_mantis_installed(&self) -> bool {
        self.has_mantis_installed
    }

    pub fn progress(&self, side: usize) -> f32 {
        self.hands[side].progress
    }

    pub fn goal_open(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open
    }

    pub fn is_open(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open && self.hands[side].progress >= 0.80
    }

    /// Exact `init.lua:1554`: climb/combat-ready deployed check (`goal == 1 && progress >= 0.97`).
    pub fn is_climb_ready(&self, side: usize) -> bool {
        side < 2 && self.hands[side].open && self.hands[side].progress >= 0.97
    }

    /// Exact `init.lua:7981-7989`: claim animation control at open (`true`) or closed (`false`).
    fn claim_animation(&mut self, active: bool) {
        self.controlled = true;
        let val = if active { 1.0 } else { 0.0 };
        for h in &mut self.hands {
            h.open = active;
            h.progress = val;
            h.published_progress = val;
            h.retract_clip = false;
            h.draw_cue = None;
            h.fold_sound_played = false;
            h.flick.reset();
            h.stroke_active = false;
        }
    }

    /// Release animation control back to stock full-open pose (`commit_pose(-1, -1)`).
    fn release_animation(&mut self) {
        self.controlled = false;
        self.closed_secs = 0.0;
        self.paired_action = None;
        for s in 0..2 {
            self.hands[s].open = false;
            self.hands[s].progress = 0.0;
            self.hands[s].published_progress = 0.0;
            self.hands[s].retract_clip = false;
            self.hands[s].draw_cue = None;
            self.hands[s].fold_sound_played = false;
            self.hands[s].flick.reset();
            self.hands[s].stroke_active = false;
            DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
            SUPPRESS_STRONG[s].store(false, Ordering::Release);
        }
        let now_ms = rig_now_ms();
        cvr_rig::vrik::mantis_playback::commit_pose(-1.0, false, -1.0, false, 0.0, 0.0, 0, 0, [false; 2], now_ms);
    }

    /// Exact `init.lua:7991-7998`: latch `retract_clip` on endpoints and arm progressive `draw_cue`.
    fn set_goal(&mut self, side: usize, open: bool, now: f64) {
        let h = &mut self.hands[side];
        if h.progress == 0.0 || h.progress == 1.0 {
            h.retract_clip = !open;
        }
        if !open {
            h.draw_cue = None;
        } else if !h.open && h.progress == 0.0 {
            h.draw_cue = Some(1);
        }
        let changed = h.open != open;
        h.open = open;
        h.suppress_strong_until = now + STRONG_SUPPRESS_WINDOW;
        if changed {
            self.toggle_count += 1;
        }
    }

    /// Force-set a hand's open/closed target (used by `bp deploy`/`bp retract` dev_cmd).
    pub fn set_target(&mut self, player: &Handle, side: usize, open: bool, instant: bool, now: f64) {
        if side >= 2 {
            return;
        }
        if !self.controlled {
            self.claim_animation(self.was_mantis_equipped);
        }
        let prev_open = self.hands[side].open;
        self.set_goal(side, open, now);
        if instant {
            let val = if open { 1.0 } else { 0.0 };
            self.hands[side].progress = val;
            self.hands[side].published_progress = val;
            self.hands[side].draw_cue = None;
            if prev_open != open {
                if open {
                    for cue in DRAW_SOUND_CUES {
                        for s in cue {
                            play_sound(player, s);
                        }
                    }
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.72, 42.0);
                } else {
                    for s in FOLD_SOUNDS {
                        play_sound(player, s);
                    }
                    play_haptic(if side == 0 { 1 } else { 2 }, 0.45, 28.0);
                }
            }
        }
        self.hands[side].flick.reset();
        self.hands[side].stroke_active = false;
        let now_ms = rig_now_ms();
        cvr_rig::vrik::mantis_playback::commit_pose(
            self.hands[0].progress,
            self.hands[0].retract_clip,
            self.hands[1].progress,
            self.hands[1].retract_clip,
            0.0,
            0.0,
            0,
            0,
            [false; 2],
            now_ms,
        );
        DEPLOY_FRAC[side].store(self.hands[side].progress.to_bits(), Ordering::Release);
    }

    /// Cached check (every 2 s) for whether the player currently has `Cyb_MantisBlades` installed in `ArmsCW`.
    fn probe_mantis_installed(&mut self, player: &Handle, now: f64) {
        if now - self.last_implant_check < 2.0 && self.last_implant_check > 0.0 {
            return;
        }
        self.last_implant_check = now;
        self.has_mantis_installed = false;
        if player.is_null() {
            return;
        }
        let eq = rt::static_call("EquipmentSystem", "GetData", &[A::H(player)])
            .map(|o| crate::mechanics::lobby_rtti::Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        if eq.is_null() {
            return;
        }
        let area = r::ev("gamedataEquipmentArea", "ArmsCW");
        let id = rt::call_typed(&eq, "GetActiveItem", &["gamedataEquipmentArea"], &[A::N(area)])
            .map(|o| r::Id16::of(&crate::mechanics::lobby_rtti::Val::of(&o)))
            .unwrap_or_default();
        if !rt::static_call("ItemID", "IsValid", &[id.a()])
            .is_some_and(|o| crate::mechanics::lobby_rtti::Val::of(&o).bool())
        {
            return;
        }
        let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
        self.has_mantis_installed = rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)])
            .is_some_and(|o| crate::mechanics::lobby_rtti::Val::of(&o).bool());
    }

    /// Probe optional `pco_mantis_stowed_{left,right}` components ONCE per player.
    fn ensure_sleeves(&mut self, player: &Handle, player_eid: u64) {
        if self.cached_player_eid != player_eid {
            self.cached_player_eid = player_eid;
            self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
            self.sleeves_probed = false;
            self.sleeves_visible = [None, None];
            self.last_implant_check = -10.0;
            self.pending = None;
            self.closed_secs = 0.0;
        }
        if self.sleeves_probed || player.is_null() {
            return;
        }
        self.sleeves_probed = true;
        const NAMES: [&str; 2] = ["pco_mantis_stowed_left", "pco_mantis_stowed_right"];
        for side in 0..2 {
            let comp = rt::obj(player, "FindComponentByName", &[A::Name(CName::hashed(NAMES[side]).0)]);
            if !comp.is_null() {
                self.stowed_sleeves[side] = WeakHandle::from_handle(&comp);
            }
        }
    }

    fn sync_sleeves(&mut self, mantis_equipped: bool) {
        for side in 0..2 {
            let want = mantis_equipped && self.hands[side].progress <= 0.14;
            if self.sleeves_visible[side] == Some(want) {
                continue;
            }
            let comp = self.stowed_sleeves[side].lock();
            if !comp.is_null() {
                rt::call(&comp, "Toggle", &[A::B(want)]);
                self.sleeves_visible[side] = Some(want);
            } else {
                self.sleeves_visible[side] = Some(false);
            }
        }
    }

    /// Exact `init.lua:7944-7979` per-hand Trigger + omnidirectional wrist flick gesture recognizer.
    fn poll_gesture(
        h: &mut HandDeploy,
        trigger: f32,
        vel: [f32; 3],
        valid: bool,
        retract: bool,
        open_sens: i32,
        close_sens: i32,
        dt: f32,
    ) -> Option<bool> {
        if !valid {
            h.trig_down = true;
            h.trig_blocked = true;
            h.stroke_active = false;
            h.rearm_wait = 0.0;
            h.flick.reset();
            return None;
        }
        if trigger < TRIGGER_RELEASE_THRESH {
            h.trig_down = false;
            h.trig_blocked = false;
            h.stroke_active = false;
            h.rearm_wait = 0.0;
            h.flick.reset();
            return None;
        }
        let speed = len3(vel);
        if speed.is_finite() && speed < 0.25 {
            h.rearm_wait = (h.rearm_wait - dt).max(0.0);
        }
        if trigger >= TRIGGER_PRESS_THRESH
            && !h.trig_blocked
            && !h.stroke_active
            && (!h.trig_down || h.rearm_wait <= 0.0)
        {
            h.trig_down = true;
            h.stroke_active = true;
            h.stroke_retract = retract;
            h.flick.reset();
        }
        if !h.stroke_active {
            return None;
        }
        if h.stroke_retract != retract {
            h.stroke_active = false;
            h.flick.reset();
            h.rearm_wait = 0.18;
            return None;
        }
        let sens = if retract { close_sens } else { open_sens };
        if h.flick.advance(vel, dt, sens) {
            let detected_open = !h.stroke_retract;
            h.stroke_active = false;
            h.flick.reset();
            h.rearm_wait = REARM_WAIT_SECS;
            return Some(detected_open);
        }
        None
    }

    /// Exact `init.lua:4991-5000`: MotionMode code shared with `articulation.hpp`.
    fn motion_mode(
        &self,
        side: usize,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        dyn_on: bool,
        amp: f32,
    ) -> i32 {
        if !dyn_on || amp <= 0.0 || self.hands[side].progress != 1.0 || !snap.valid || !snap.hand_valid[side] {
            return 0; // Off
        }
        if ctx.climbing_sides[0]
            || ctx.climbing_sides[1]
            || ctx.mounting
            || ctx.parrying[side]
            || ctx.dive_active
            || ctx.impaling[side]
        {
            return 2; // Hold
        }
        if ctx.touching_world[side] {
            return 3; // Contact
        }
        1 // Free
    }

    /// Exact `init.lua:8006-8068`: advance `progress`, commit real CDPR pose & `BladeSpring`, play cues.
    fn drive_animation(
        &mut self,
        cfg: &Config,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        player: Option<&Handle>,
        dt: f32,
        now_ms: u64,
    ) {
        let mut cues = [false; 3];
        for side in 0..2 {
            let h = &mut self.hands[side];
            let seconds = if h.retract_clip { CLOSE_SECONDS } else { OPEN_SECONDS };
            let goal: f32 = if h.open { 1.0 } else { 0.0 };
            let prior = h.progress;
            let step = if dt > 0.0 { dt / seconds } else { 0.0 };
            h.progress = goal.clamp(prior - step, prior + step);
            while let Some(cue) = h.draw_cue {
                if player.is_none() || h.progress <= prior || h.progress < (cue as f32 - 1.0) / 23.0 {
                    break;
                }
                if cue >= 1 && cue <= DRAW_SOUND_CUES.len() {
                    cues[cue - 1] = true;
                }
                h.draw_cue = if cue < DRAW_SOUND_CUES.len() { Some(cue + 1) } else { None };
            }
            if prior != goal && h.progress == goal {
                play_haptic(if side == 0 { 1 } else { 2 }, 0.40, 22.0);
            }
            DEPLOY_FRAC[side].store(h.progress.to_bits(), Ordering::Release);
        }

        // Exact `init.lua:8006-8030` dynamic articulation + `commit_pose`
        self.motion_cooldown = (self.motion_cooldown - dt).max(0.0);
        let dyn_on = cfg.dynamic_blades.load(Ordering::Relaxed);
        let amp = (cfg.blade_amplitude.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let resp = (cfg.blade_response.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let use_dynamic = player.is_some()
            && dt > 0.0
            && dt <= 0.12
            && dyn_on
            && amp > 0.0
            && (self.hands[0].progress == 1.0
                || self.hands[1].progress == 1.0
                || (self.hands[0].retract_clip && self.hands[0].progress > 0.72)
                || (self.hands[1].retract_clip && self.hands[1].progress > 0.72));

        let (mode_l, mode_r, call_amp, call_resp) = if use_dynamic {
            (
                self.motion_mode(0, ctx, snap, dyn_on, amp),
                self.motion_mode(1, ctx, snap, dyn_on, amp),
                amp,
                resp,
            )
        } else {
            (0, 0, 0.0, 0.0)
        };

        let flags = cvr_rig::vrik::mantis_playback::commit_pose(
            self.hands[0].progress,
            self.hands[0].retract_clip,
            self.hands[1].progress,
            self.hands[1].retract_clip,
            call_amp,
            call_resp,
            mode_l,
            mode_r,
            ctx.impaling,
            now_ms,
        );

        if flags >= 0 {
            if let Some(pl) = player {
                if use_dynamic
                    && (flags & 3) != 0
                    && self.motion_cooldown <= 0.0
                    && self.hands[0].progress == (if self.hands[0].open { 1.0 } else { 0.0 })
                    && self.hands[1].progress == (if self.hands[1].open { 1.0 } else { 0.0 })
                {
                    self.motion_cooldown = MOTION_CLICK_COOLDOWN;
                    play_sound(pl, DRAW_SOUND_CUES[0][0]);
                }

                let mut folding = false;
                for h in &mut self.hands {
                    if h.progress == 1.0 {
                        h.fold_sound_played = false;
                    } else if h.progress < h.published_progress && !h.fold_sound_played {
                        h.fold_sound_played = true;
                        folding = true;
                    }
                    h.published_progress = h.progress;
                }
                for (i, triggered) in cues.iter().enumerate() {
                    if *triggered {
                        for snd in DRAW_SOUND_CUES[i] {
                            play_sound(pl, snd);
                        }
                    }
                }
                if folding {
                    for snd in FOLD_SOUNDS {
                        play_sound(pl, snd);
                    }
                }
            }
        }
    }

    /// Main per-frame update: handles unarmed Trigger+flick Mantis deploy, equipped per-hand
    /// fold/unfold with exact CDPR tracks + dynamic `BladeSpring`, auto-unequip via `both_closed`,
    /// stowed sleeves, and left-ear Kiroshi scanner.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        player_eid: u64,
        ctx: &DeployContext,
        snap: &HandWorldSnapshot,
        triggers: [f32; 2],
        grips: [f32; 2],
        dt: f32,
        now: f64,
    ) {
        self.ensure_sleeves(player, player_eid);
        if ctx.mantis_equipped {
            self.has_mantis_installed = true;
        } else {
            self.probe_mantis_installed(player, now);
        }

        // Advance pending EquipmentSystem request confirmation / timeout (`init.lua:8497-8527`).
        if let Some(mut pend) = self.pending {
            let confirmed = match pend.action {
                PendingAction::Deploy => ctx.mantis_equipped,
                PendingAction::Retract => !ctx.mantis_equipped,
            };
            pend.remaining -= dt;
            if confirmed {
                self.pending = None;
                for s in 0..2 {
                    if self.hands[s].trig_down {
                        self.hands[s].rearm_wait = self.hands[s].rearm_wait.max(REARM_WAIT_SECS);
                    }
                }
            } else if pend.remaining <= 0.0 {
                self.pending = None;
                if pend.action == PendingAction::Deploy && !ctx.mantis_equipped {
                    self.release_animation();
                }
            } else {
                self.pending = Some(pend);
            }
        }

        // Release animation control when Mantis unequipped (unless waiting for a deploy request).
        if !ctx.mantis_equipped {
            if self.was_mantis_equipped {
                self.was_mantis_equipped = false;
                if !self.pending.is_some_and(|p| p.action == PendingAction::Deploy) {
                    self.release_animation();
                }
                self.sync_sleeves(false);
            }
            self.scanner_hold = 0.0;
        } else if !self.was_mantis_equipped {
            self.was_mantis_equipped = true;
            self.closed_secs = 0.0;
            // If native B / weapon wheel equipped Mantis without our pre-armed deploy, claim open!
            if !self.controlled {
                self.claim_animation(true);
            }
        }

        let open_sens = cfg.open_sensitivity.load(Ordering::Relaxed);
        let close_sens = cfg.close_sensitivity.load(Ordering::Relaxed);

        // Compute per-hand tracking velocities (always updated so flick never sees stale jump).
        let mut hand_vels = [[0.0f32; 3]; 2];
        for side in 0..2 {
            let h = &mut self.hands[side];
            let valid = snap.valid && snap.hand_valid[side];
            if valid && dt > 1e-4 && dt <= 0.12 {
                let cur = snap.hand_track_pos[side];
                hand_vels[side] = match h.prev_track_pos {
                    Some(prev) => v3_mul(sub3(cur, prev), 1.0 / dt),
                    None => [0.0; 3],
                };
                h.prev_track_pos = Some(cur);
            } else if !valid {
                h.prev_track_pos = None;
            }
        }

        // Paired triggers lock (`init.lua:8529-8541`).
        let paired_triggers = triggers[0] >= TRIGGER_PRESS_THRESH && triggers[1] >= TRIGGER_PRESS_THRESH;
        if self.controlled && paired_triggers && !ctx.dive_active {
            if self.pending.is_some_and(|p| p.action == PendingAction::Deploy) {
                self.paired_action = Some(true);
            } else if self.paired_action == Some(false) && !self.hands[0].open && !self.hands[1].open {
                self.paired_action = None;
            } else if self.paired_action == Some(true) && self.hands[0].open && self.hands[1].open {
                self.paired_action = None;
            }
            if self.paired_action.is_none() {
                self.paired_action = Some(!(self.hands[0].open || self.hands[1].open));
            }
        } else {
            self.paired_action = None;
        }

        let can_unarmed_deploy = !ctx.mantis_equipped && ctx.unarmed && self.has_mantis_installed;
        let can_poll = ctx.mantis_equipped || can_unarmed_deploy;

        if can_poll {
            let now_ms = rig_now_ms();
            for side in 0..2 {
                let retract = if self.controlled { self.hands[side].open } else { ctx.mantis_equipped };
                let hold = ctx.climbing_sides[side];
                let free_at_wall = !ctx.mounting && !hold && ctx.climbing_sides[1 - side];
                let was_gripping = free_at_wall && ctx.was_gripping[side];
                let grip_cut = if free_at_wall && !was_gripping { 0.62 } else { 0.42 };
                let reserving_slide = self.controlled
                    && ctx.mantis_equipped
                    && retract
                    && (hold || grips[side] >= grip_cut);
                let dash_protects_blade = ctx.dive_active
                    || (retract && (ctx.dodge_active || (ctx.airborne && !free_at_wall)));
                let heal_blocks = side == 0 && !ctx.mantis_equipped && crate::mechanics::vr_healing::holding_hand(0);

                let blocked = ctx.fists_selected || dash_protects_blade || reserving_slide || heal_blocks;
                let action = if blocked {
                    let down = triggers[side] >= TRIGGER_RELEASE_THRESH;
                    let h = &mut self.hands[side];
                    h.trig_down = down;
                    h.trig_blocked = (ctx.fists_selected || dash_protects_blade || hold || heal_blocks) && down;
                    h.stroke_active = false;
                    h.flick.reset();
                    None
                } else {
                    Self::poll_gesture(
                        &mut self.hands[side],
                        triggers[side],
                        hand_vels[side],
                        snap.valid && snap.hand_valid[side],
                        retract,
                        open_sens,
                        close_sens,
                        dt,
                    )
                };

                if let Some(want_open) = action {
                    let blocked_by_paired = want_open && self.paired_action == Some(false);
                    let pending_ok = self.pending.is_none()
                        || (self.controlled && self.pending.is_some_and(|p| p.action == PendingAction::Deploy));
                    if !blocked_by_paired && pending_ok {
                        if !self.controlled {
                            // Pre-arm both closed poses before RequestActiveMeleeware reveals the rig (zero pop-in!).
                            self.claim_animation(false);
                            if paired_triggers {
                                self.paired_action = Some(true);
                            }
                            self.set_goal(side, true, now);
                            if paired_triggers {
                                self.set_goal(1 - side, true, now);
                            }
                            self.drive_animation(cfg, ctx, snap, None, 0.0, now_ms);
                            self.pending = Some(PendingReq {
                                action: PendingAction::Deploy,
                                side,
                                paired: paired_triggers,
                                remaining: REQUEST_TIMEOUT_SECS,
                            });
                            crate::mechanics::holster::equip_request(player, "RequestActiveMeleeware");
                            cvr_host::log!(
                                "[blade_protocol] unarmed deploy flick side={} paired={} -> RequestActiveMeleeware\n",
                                side,
                                paired_triggers
                            );
                        } else {
                            self.set_goal(side, want_open, now);
                        }
                    }
                }
            }
        } else {
            for side in 0..2 {
                let h = &mut self.hands[side];
                h.stroke_active = false;
                h.flick.reset();
                if triggers[side] < TRIGGER_RELEASE_THRESH {
                    h.trig_down = false;
                    h.trig_blocked = false;
                    h.rearm_wait = 0.0;
                }
            }
        }

        if !self.controlled {
            return;
        }

        let now_ms = rig_now_ms();
        let drive_dt = if ctx.mantis_equipped { dt } else { 0.0 };
        let drive_player = ctx.mantis_equipped.then_some(player);
        self.drive_animation(cfg, ctx, snap, drive_player, drive_dt, now_ms);

        for side in 0..2 {
            let sup = now < self.hands[side].suppress_strong_until || self.hands[side].progress < 0.85;
            SUPPRESS_STRONG[side].store(sup, Ordering::Release);
        }

        if !ctx.mantis_equipped {
            return;
        }

        // Exact `init.lua:8664-8687`: auto-unequip once BOTH arms have fully folded away AND VRIK confirmed closed!
        if self.pending.is_none()
            && !self.hands[0].open
            && !self.hands[1].open
            && self.hands[0].progress <= 0.001
            && self.hands[1].progress <= 0.001
        {
            self.closed_secs += dt;
            let pose_closed =
                self.closed_secs >= CLOSED_UNEQUIP_SECS && cvr_rig::vrik::mantis_playback::both_closed(now_ms);
            if pose_closed || self.closed_secs >= CLOSED_TIMEOUT_SECS {
                self.closed_secs = 0.0;
                self.pending = Some(PendingReq {
                    action: PendingAction::Retract,
                    side: 1,
                    paired: true,
                    remaining: REQUEST_TIMEOUT_SECS,
                });
                crate::mechanics::holster::holster_melee(player);
                cvr_host::log!(
                    "[blade_protocol] both Mantis arms folded (confirmed={}) -> UnequipWeapon\n",
                    pose_closed
                );
            }
        } else {
            self.closed_secs = 0.0;
        }

        self.sync_sleeves(true);
        self.tick_ear_scanner(player, snap, grips[0], dt, now);
    }

    fn tick_ear_scanner(
        &mut self,
        player: &Handle,
        snap: &HandWorldSnapshot,
        left_grip: f32,
        dt: f32,
        now: f64,
    ) {
        if left_grip < 0.55
            || !snap.valid
            || !snap.hand_valid[0]
            || crate::mechanics::vr_healing::holding_hand(0)
            || (now - self.scanner_last_toggle) < SCANNER_COOLDOWN
        {
            self.scanner_hold = 0.0;
            return;
        }
        let left_ear = v3_add(snap.head_world, v3_mul(snap.head_right, -0.095));
        let dist = len3(sub3(snap.hand_world_pos[0], left_ear));
        let neck = [snap.head_world[0], snap.head_world[1], snap.head_world[2] - 0.165];
        let rel_neck = sub3(snap.hand_world_pos[0], neck);
        let fwd_flat = {
            let f = [snap.head_fwd[0], snap.head_fwd[1], 0.0];
            let l = len3(f);
            if l > 1e-4 { v3_mul(f, 1.0 / l) } else { [0.0, 1.0, 0.0] }
        };
        let fwd_dist = dot3(rel_neck, fwd_flat);
        if dist <= SCANNER_EAR_RADIUS && fwd_dist >= SCANNER_MIN_FWD_FROM_NECK {
            self.scanner_hold += dt;
            if self.scanner_hold >= SCANNER_HOLD_SECS {
                self.scanner_hold = 0.0;
                self.scanner_last_toggle = now;
                toggle_kiroshi_scanner(player);
                play_haptic(1, 0.42, 24.0);
            }
        } else {
            self.scanner_hold = 0.0;
        }
    }
}

/// Toggle Kiroshi Vision Mode natively via `VisionModeSystem`.
fn toggle_kiroshi_scanner(player: &Handle) {
    let vs = crate::mechanics::game_system("GetVisionModeSystem");
    if vs.is_null() {
        return;
    }
    let active = r::b(&vs, "IsInFocusMode", &[]);
    let next_mode = if active {
        r::ev("gameVisionModeType", "Default")
    } else {
        r::ev("gameVisionModeType", "Focus")
    };
    rt::call(&vs, "EnterMode", &[A::H(player), A::N(next_mode)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flick_detector_matches_bp_sensitivity_curve() {
        let mut f = FlickDetector::default();
        for _ in 0..10 {
            assert!(!f.advance([0.10, 0.0, 0.0], 0.016, 50));
        }
        f.reset();
        for i in 0..8 {
            let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
            assert!(!f.advance([dir * 1.2, 0.0, 0.0], 0.016, 50));
        }
        f.reset();
        let mut fired = false;
        for _ in 0..6 {
            if f.advance([0.0, 1.8, 0.0], 0.016, 50) {
                fired = true;
                break;
            }
        }
        assert!(fired, "deliberate flick should trigger at sensitivity 50");
        let mut hi = FlickDetector::default();
        let mut lo = FlickDetector::default();
        let (mut hi_step, mut lo_step) = (99, 99);
        for step in 0..20 {
            if hi_step == 99 && hi.advance([0.0, 0.9, 0.0], 0.016, 100) {
                hi_step = step;
            }
            if lo_step == 99 && lo.advance([0.0, 0.9, 0.0], 0.016, 0) {
                lo_step = step;
            }
        }
        assert!(hi_step < lo_step, "higher sensitivity must fire earlier ({hi_step} < {lo_step})");
    }
}
