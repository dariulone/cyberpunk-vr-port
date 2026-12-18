//! Per-hand independent Mantis Blades deploy/retract (Trigger + omnidirectional wrist flick),
//! smooth cubic hinge interpolation, dynamic wrist-inertia blade flex, stowed closed-arm sleeve
//! toggling, and left-ear Kiroshi scanner gesture (spatially disambiguated from `vr_healing.rs`).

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
const FLICK_COOLDOWN: f64 = 0.42;
const TRIGGER_PRESS_THRESH: f32 = 0.52;
const STRONG_SUPPRESS_WINDOW: f64 = 0.35;
const SCANNER_EAR_RADIUS: f32 = 0.14;
const SCANNER_HOLD_SECS: f32 = 0.16;
const SCANNER_COOLDOWN: f64 = 0.65;
/// Neck-forward clearance matching `vr_healing.rs::SHOULDER_MAX_F = 0.03`: left-ear scanner only
/// triggers strictly in front of the neck plane so it never overlaps behind-left-shoulder healing.
const SCANNER_MIN_FWD_FROM_NECK: f32 = 0.035;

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
    /// Exact formula from Blade Protocol 1.5.1 `blade_input.lua`:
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

#[derive(Default)]
struct HandDeploy {
    open: bool,
    progress: f32,
    flick: FlickDetector,
    last_toggle_at: f64,
    suppress_strong_until: f64,
    prev_track_pos: Option<[f32; 3]>,
    prev_vel: [f32; 3],
    dyn_pitch: f32,
    dyn_yaw: f32,
    dyn_pitch_vel: f32,
    dyn_yaw_vel: f32,
    /// Post-swing fold filter: prevents accidental closing right after a high-speed combat swing.
    recent_swing_until: f64,
}

#[derive(Default)]
pub struct DeployState {
    hands: [HandDeploy; 2],
    was_mantis_equipped: bool,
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
        self.was_mantis_equipped = false;
        self.cached_player_eid = 0;
        self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
        self.sleeves_probed = false;
        self.sleeves_visible = [None, None];
        self.scanner_hold = 0.0;
        for s in 0..2 {
            DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
            SUPPRESS_STRONG[s].store(false, Ordering::Release);
        }
        cvr_rig::vrik::cyberware::reset_mantis_overrides();
    }

    pub fn progress(&self, side: usize) -> f32 {
        self.hands[side].progress
    }

    pub fn is_open(&self, side: usize) -> bool {
        self.hands[side].open && self.hands[side].progress >= 0.80
    }

    /// Force-set a hand's open/closed target (used by `dev_cmd` or auto-stow).
    pub fn set_target(&mut self, player: &Handle, side: usize, open: bool, instant: bool, now: f64) {
        if side >= 2 {
            return;
        }
        let h = &mut self.hands[side];
        let changed = h.open != open;
        h.open = open;
        if instant {
            h.progress = if open { 1.0 } else { 0.0 };
        }
        h.last_toggle_at = now;
        h.suppress_strong_until = now + STRONG_SUPPRESS_WINDOW;
        h.flick.reset();
        if changed {
            self.toggle_count += 1;
            self.feedback_toggle(player, side, open);
        }
        self.publish_rig(side);
    }

    fn feedback_toggle(&self, player: &Handle, side: usize, open: bool) {
        let mask = if side == 0 { 1 } else { 2 };
        if open {
            play_sound(player, "w_cyb_mantis_equip");
            play_haptic(mask, 0.72, 42.0);
        } else {
            play_sound(player, "w_cyb_mantis_unequip");
            play_haptic(mask, 0.45, 28.0);
        }
    }

    fn publish_rig(&self, side: usize) {
        let h = &self.hands[side];
        cvr_rig::vrik::cyberware::set_mantis_deploy(side, h.progress);
        cvr_rig::vrik::cyberware::set_mantis_dynamic(side, h.dyn_pitch, h.dyn_yaw);
        DEPLOY_FRAC[side].store(h.progress.to_bits(), Ordering::Release);
    }

    /// Probe optional `pco_mantis_stowed_{left,right}` components from `Assets.archive` ONCE per player.
    fn ensure_sleeves(&mut self, player: &Handle, player_eid: u64) {
        if self.cached_player_eid != player_eid {
            self.cached_player_eid = player_eid;
            self.stowed_sleeves = [WeakHandle::null(), WeakHandle::null()];
            self.sleeves_probed = false;
            self.sleeves_visible = [None, None];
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

    /// Main per-frame update when native `Cyb_MantisBlades` is equipped (or clearing when unequipped).
    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        player_eid: u64,
        mantis_equipped: bool,
        snap: &HandWorldSnapshot,
        triggers: [f32; 2],
        grips: [f32; 2],
        dt: f32,
        now: f64,
    ) {
        self.ensure_sleeves(player, player_eid);

        if !mantis_equipped {
            if self.was_mantis_equipped {
                self.was_mantis_equipped = false;
                for s in 0..2 {
                    self.hands[s].flick.reset();
                    self.hands[s].prev_track_pos = None;
                    self.hands[s].dyn_pitch = 0.0;
                    self.hands[s].dyn_yaw = 0.0;
                    DEPLOY_FRAC[s].store(1.0f32.to_bits(), Ordering::Release);
                    SUPPRESS_STRONG[s].store(false, Ordering::Release);
                }
                cvr_rig::vrik::cyberware::reset_mantis_overrides();
                self.sync_sleeves(false);
            }
            self.scanner_hold = 0.0;
            return;
        }

        // First frame drawing Mantis Blades: smoothly unfold both blades from stowed or start open.
        if !self.was_mantis_equipped {
            self.was_mantis_equipped = true;
            for s in 0..2 {
                self.hands[s].open = true;
                self.hands[s].progress = 1.0;
                self.hands[s].flick.reset();
                self.hands[s].prev_track_pos = None;
                self.hands[s].dyn_pitch = 0.0;
                self.hands[s].dyn_yaw = 0.0;
                self.hands[s].dyn_pitch_vel = 0.0;
                self.hands[s].dyn_yaw_vel = 0.0;
                self.publish_rig(s);
            }
        }

        let amp = (cfg.blade_amplitude.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let resp = (cfg.blade_response.load(Ordering::Relaxed).clamp(0, 100) as f32) * 0.01;
        let dyn_on = cfg.dynamic_blades.load(Ordering::Relaxed);
        let open_sens = cfg.open_sensitivity.load(Ordering::Relaxed);
        let close_sens = cfg.close_sensitivity.load(Ordering::Relaxed);

        for side in 0..2 {
            let mut toggled_to: Option<bool> = None;
            {
                let h = &mut self.hands[side];
                let valid = snap.valid && snap.hand_valid[side];
                let vel = if valid && dt > 1e-4 && dt <= 0.12 {
                    let cur = snap.hand_track_pos[side];
                    let v = match h.prev_track_pos {
                        Some(prev) => v3_mul(sub3(cur, prev), 1.0 / dt),
                        None => [0.0; 3],
                    };
                    h.prev_track_pos = Some(cur);
                    v
                } else {
                    if !valid {
                        h.prev_track_pos = None;
                    }
                    [0.0; 3]
                };

                let speed = len3(vel);
                // Filter fold: if player just swung fast (> 3.2 m/s without trigger), hold off accidental close for 0.22 s.
                if speed >= 3.2 && triggers[side] < TRIGGER_PRESS_THRESH && h.open {
                    h.recent_swing_until = now + 0.22;
                }

                // Independent per-hand Trigger + omnidirectional wrist flick toggle.
                let trig_held = triggers[side] >= TRIGGER_PRESS_THRESH;
                let can_toggle = (now - h.last_toggle_at) >= FLICK_COOLDOWN;
                if trig_held && can_toggle && valid {
                    let sens = if h.open { close_sens } else { open_sens };
                    let fold_blocked = h.open && now < h.recent_swing_until;
                    if !fold_blocked && h.flick.advance(vel, dt, sens) {
                        let next_open = !h.open;
                        h.open = next_open;
                        h.last_toggle_at = now;
                        h.suppress_strong_until = now + STRONG_SUPPRESS_WINDOW;
                        h.flick.reset();
                        toggled_to = Some(next_open);
                    }
                } else {
                    h.flick.reset();
                }

                // Smooth progress integration.
                let target = if h.open { 1.0 } else { 0.0 };
                let dur = if h.open { OPEN_SECONDS } else { CLOSE_SECONDS };
                if (h.progress - target).abs() > 1e-4 {
                    let step = dt / dur.max(0.05);
                    if target > h.progress {
                        h.progress = (h.progress + step).min(1.0);
                    } else {
                        h.progress = (h.progress - step).max(0.0);
                    }
                } else {
                    h.progress = target;
                }

                // Dynamic wrist-inertia articulated blade flex (spring-damper driven by hand acceleration).
                if dyn_on && h.progress > 0.75 && valid && dt > 1e-4 && dt <= 0.10 {
                    let acc = v3_mul(sub3(vel, h.prev_vel), 1.0 / dt);
                    // Project acceleration onto world hand up/right to drive organic pitch & yaw flex.
                    let up_acc = dot3(acc, snap.hand_up[side]).clamp(-28.0, 28.0);
                    let side_acc = dot3(acc, snap.hand_right[side]).clamp(-28.0, 28.0);
                    let max_rad = 0.26 * amp;
                    let target_pitch = (-up_acc * 0.0085 * amp).clamp(-max_rad, max_rad);
                    let target_yaw = (-side_acc * 0.0070 * amp).clamp(-max_rad, max_rad);
                    let stiffness = 95.0 + resp * 165.0; // 95..260 rad/s^2
                    let damping = 13.0 + resp * 11.0;    // critically damped feel
                    h.dyn_pitch_vel += ((target_pitch - h.dyn_pitch) * stiffness - h.dyn_pitch_vel * damping) * dt;
                    h.dyn_yaw_vel += ((target_yaw - h.dyn_yaw) * stiffness - h.dyn_yaw_vel * damping) * dt;
                    h.dyn_pitch = (h.dyn_pitch + h.dyn_pitch_vel * dt).clamp(-0.32, 0.32);
                    h.dyn_yaw = (h.dyn_yaw + h.dyn_yaw_vel * dt).clamp(-0.32, 0.32);
                } else {
                    let decay = (-dt * 14.0).exp();
                    h.dyn_pitch *= decay;
                    h.dyn_yaw *= decay;
                    h.dyn_pitch_vel *= decay;
                    h.dyn_yaw_vel *= decay;
                }
                h.prev_vel = vel;

                let sup = now < h.suppress_strong_until || h.progress < 0.85;
                SUPPRESS_STRONG[side].store(sup, Ordering::Release);
            }
            if let Some(open) = toggled_to {
                self.toggle_count += 1;
                self.feedback_toggle(player, side, open);
            }
            self.publish_rig(side);
        }

        self.sync_sleeves(true);

        // Left-ear Kiroshi scanner toggle (Left Grip held near left temple/ear, strictly forward of neck plane
        // so it never overlaps `vr_healing.rs` behind-left-shoulder sphere, and skipped while holding a heal).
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
        // Left ear position in world space: ~0.095 m to left of head center, slightly forward/level.
        let left_ear = v3_add(snap.head_world, v3_mul(snap.head_right, -0.095));
        let dist = len3(sub3(snap.hand_world_pos[0], left_ear));
        // Neck-plane forward coordinate: hand must be strictly in front of shoulder heal threshold (+0.035 m).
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

/// Toggle Kiroshi Vision Mode natively via `VisionModeSystem` / `PlayerVisionModeController`.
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
    fn flick_detector_matches_bp151_sensitivity_curve() {
        let mut f = FlickDetector::default();
        // Slow drift (< 0.20 m/s) must never fire.
        for _ in 0..10 {
            assert!(!f.advance([0.10, 0.0, 0.0], 0.016, 50));
        }
        // Oscillating jitter cancels vector travel -> must not fire.
        f.reset();
        for i in 0..8 {
            let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
            assert!(!f.advance([dir * 1.2, 0.0, 0.0], 0.016, 50));
        }
        // Intentional sustained flick (1.8 m/s for ~80 ms -> 0.144 m travel) fires cleanly at sens=50.
        f.reset();
        let mut fired = false;
        for _ in 0..6 {
            if f.advance([0.0, 1.8, 0.0], 0.016, 50) {
                fired = true;
                break;
            }
        }
        assert!(fired, "deliberate flick should trigger at sensitivity 50");
        // High sensitivity (100 -> scale 0.55) fires earlier than low sensitivity (0 -> scale 1.45).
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
