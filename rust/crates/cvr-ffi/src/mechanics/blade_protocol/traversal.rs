//! Blade Protocol 1.5.1 Traversal:
//! - Wall Cling, Wall Climb, Wall Slide (cruise speed `2.5..10.0 m/s`), Wall Run (`2.1 s`, `0.55 s` cooldown),
//!   Ledge Mantle, Wall Jump (resets double-jump in `LocomotionAirEvents` & suppresses hard-land/fall FX),
//! - Native 360° Backflip camera (`2π u² (3 - 2u)` Hermite curve directly into `cvr_rig::vrik::patch_camera::set_backflip_pitch_rad`!),
//! - Aerial Dive / Plunge (`idle -> aim -> dive -> land`), gated off during `melee::is_leap_movement` and `vr_perks::finisher_action_active()`.
//!
//! Consumes the shared per-hand `WorldContact` raycast from `mod.rs` (zero redundant raycasts).

use super::{
    dot3, len3, norm3, play_haptic, play_sound, sub3, v3_add, v3_mul, BladeGeom, Config,
    HandWorldSnapshot, WorldContact,
};
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::Call;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const WALL_MAX_NORMAL_Z: f32 = 0.42; // reject floors/ceilings (must be mostly vertical wall)
const WALL_CLING_RELEASE_DIST: f32 = 0.55;
const WALL_RUN_MAX_SECS: f32 = 2.10;
const WALL_RUN_COOLDOWN: f64 = 0.55;
const WALL_JUMP_SPEED: f32 = 6.2;
const WALL_JUMP_UP: f32 = 5.4;
const BACKFLIP_DURATION: f32 = 0.68;
const BACKFLIP_BACK_SPEED: f32 = 4.8;
const BACKFLIP_UP_SPEED: f32 = 5.6;
const DIVE_MIN_HEIGHT: f32 = 2.2;
const DIVE_SPEED: f32 = 15.5;
const DIVE_AOE_RADIUS: f32 = 3.2;

/// Shared lock-free flags read by `LocomotionAirEvents`, `FallEvents`, `LocomotionAirDecisions`, and `vr_healing.rs`.
static NO_FALL_FX: AtomicBool = AtomicBool::new(false);
static WALL_AIR_RESET: AtomicBool = AtomicBool::new(false);
static LEFT_CLIMBING: AtomicBool = AtomicBool::new(false);
static TRAVERSAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Dive-strike attack deduplication map (`attack_ptr -> (target_eid, hit_consumed, created_at)`).
static DIVE_ATTACKS: Mutex<Option<HashMap<usize, (u64, bool, f64)>>> = Mutex::new(None);

#[inline]
pub fn left_climbing() -> bool {
    LEFT_CLIMBING.load(Ordering::Acquire)
}

#[inline]
pub fn is_active() -> bool {
    TRAVERSAL_ACTIVE.load(Ordering::Acquire)
}

pub fn consume_dive_attack(attack_ptr: usize, target_eid: u64) -> Option<bool> {
    let mut g = DIVE_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.as_mut()?;
    let entry = map.get_mut(&attack_ptr)?;
    if entry.1 || (entry.0 != 0 && entry.0 != target_eid) {
        return Some(false); // already consumed or wrong target -> skip!
    }
    entry.1 = true;
    Some(true)
}

fn register_dive_attack(attack_ptr: usize, target_eid: u64, now: f64) {
    let mut g = DIVE_ATTACKS.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.retain(|_, &mut (_, _, t)| now - t < 1.5);
    map.insert(attack_ptr, (target_eid, false, now));
}

pub fn clear_dive_attacks() {
    if let Ok(mut g) = DIVE_ATTACKS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

/// Cubic Hermite 360-degree backflip pitch curve (`2π * u^2 * (3 - 2u)` from `backflip_camera.lua`).
#[inline]
pub fn backflip_hermite_rad(u: f32) -> f32 {
    let t = u.clamp(0.0, 1.0);
    TAU * t * t * (3.0 - 2.0 * t)
}

/// Maps `climb_slide_speed` (0..100, default 55) to wall-slide terminal speed (`2.5..10.0 m/s`).
#[inline]
pub fn slide_speed_mps(setting: i32) -> f32 {
    let f = (setting.clamp(0, 100) as f32) * 0.01;
    2.5 + f * 7.5
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClimbMode {
    None,
    Cling,
    Slide,
    WallRun,
    Mantle,
    Backflip,
    AirDive,
}

#[derive(Clone, Copy, Default)]
struct HandAnchor {
    anchored: bool,
    wall_pos: [f32; 3],
    wall_normal: [f32; 3],
    prev_hand_track: [f32; 3],
    scrape_haptic_at: f64,
}

struct DiveState {
    aiming: bool,
    diving: bool,
    target_pos: [f32; 3],
    target_npc: WeakHandle,
    target_eid: u64,
    started_at: f64,
}

impl Default for DiveState {
    fn default() -> Self {
        Self {
            aiming: false,
            diving: false,
            target_pos: [0.0; 3],
            target_npc: WeakHandle::null(),
            target_eid: 0,
            started_at: 0.0,
        }
    }
}

pub struct TraversalState {
    pub mode: ClimbMode,
    anchors: [HandAnchor; 2],
    wall_normal: [f32; 3],
    wall_run_elapsed: f32,
    wall_run_cooldown_until: f64,
    wall_run_dir: [f32; 3],
    mantle_remaining: f32,
    mantle_dir: [f32; 3],
    backflip_elapsed: f32,
    backflip_vel: [f32; 3],
    no_fall_until: f64,
    dive: DiveState,
    pub climb_count: u32,
    pub backflip_count: u32,
    pub dive_count: u32,
}

impl Default for TraversalState {
    fn default() -> Self {
        Self {
            mode: ClimbMode::None,
            anchors: [HandAnchor::default(), HandAnchor::default()],
            wall_normal: [0.0, 1.0, 0.0],
            wall_run_elapsed: 0.0,
            wall_run_cooldown_until: 0.0,
            wall_run_dir: [0.0; 3],
            mantle_remaining: 0.0,
            mantle_dir: [0.0; 3],
            backflip_elapsed: 0.0,
            backflip_vel: [0.0; 3],
            no_fall_until: 0.0,
            dive: DiveState::default(),
            climb_count: 0,
            backflip_count: 0,
            dive_count: 0,
        }
    }
}

impl TraversalState {
    pub fn reset(&mut self) {
        self.release_all_holds();
        cvr_rig::vrik::roomscale_move::clear_blade_traversal();
        cvr_rig::vrik::patch_camera::set_backflip_pitch_rad(0.0);
        NO_FALL_FX.store(false, Ordering::Release);
        WALL_AIR_RESET.store(false, Ordering::Release);
        LEFT_CLIMBING.store(false, Ordering::Release);
        TRAVERSAL_ACTIVE.store(false, Ordering::Release);
        clear_dive_attacks();
        *self = Self::default();
    }

    fn release_all_holds(&mut self) {
        for s in 0..2 {
            if self.anchors[s].anchored {
                cvr_rig::vrik::blade_pose::clear_hold(s, 110);
                self.anchors[s].anchored = false;
            }
        }
    }

    /// Force-trigger a native 360° backflip (used by wall backflip gesture or `bp backflip` dev_cmd).
    pub fn start_backflip(&mut self, player: &Handle, away_dir: [f32; 3], now: f64) {
        self.release_all_holds();
        let dir = {
            let flat = [away_dir[0], away_dir[1], 0.0];
            if len3(flat) > 0.05 { norm3(flat) } else { [0.0, -1.0, 0.0] }
        };
        self.mode = ClimbMode::Backflip;
        self.backflip_elapsed = 0.0;
        self.backflip_vel = [dir[0] * BACKFLIP_BACK_SPEED, dir[1] * BACKFLIP_BACK_SPEED, BACKFLIP_UP_SPEED];
        self.no_fall_until = now + 2.2;
        self.backflip_count += 1;
        WALL_AIR_RESET.store(true, Ordering::Release);
        NO_FALL_FX.store(true, Ordering::Release);
        play_sound(player, "lcm_player_double_jump");
        play_haptic(3, 0.78, 40.0);
    }

    /// Main per-frame traversal update. Returns `(slide_heat_gain_per_hand, wall_slide_active)`.
    pub fn tick(
        &mut self,
        cfg: &Config,
        player: &Handle,
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        contacts: &[Option<WorldContact>; 2],
        grips: [f32; 2],
        airborne: bool,
        dt: f32,
        now: f64,
    ) -> [f32; 2] {
        let mut heat_gain = [0.0f32; 2];

        // 1. Active 360-degree Backflip pitch curve (runs to completion smoothly).
        if self.mode == ClimbMode::Backflip {
            self.backflip_elapsed += dt;
            let u = (self.backflip_elapsed / BACKFLIP_DURATION).clamp(0.0, 1.0);
            let pitch_rad = backflip_hermite_rad(u);
            cvr_rig::vrik::patch_camera::set_backflip_pitch_rad(pitch_rad);
            // Parabolic arc velocity decay.
            let vz = self.backflip_vel[2] - 9.81 * self.backflip_elapsed;
            cvr_rig::vrik::roomscale_move::set_blade_traversal(
                [self.backflip_vel[0], self.backflip_vel[1], vz],
                true,
                true,
                80,
            );
            NO_FALL_FX.store(true, Ordering::Release);
            TRAVERSAL_ACTIVE.store(true, Ordering::Release);
            if u >= 1.0 {
                cvr_rig::vrik::patch_camera::set_backflip_pitch_rad(0.0);
                cvr_rig::vrik::roomscale_move::clear_blade_traversal();
                self.mode = ClimbMode::None;
                TRAVERSAL_ACTIVE.store(false, Ordering::Release);
            }
            return heat_gain;
        }

        // 2. Active Ledge Mantle vault.
        if self.mode == ClimbMode::Mantle {
            let step = dt.min(self.mantle_remaining);
            self.mantle_remaining -= step;
            cvr_rig::vrik::roomscale_move::set_blade_traversal(
                [self.mantle_dir[0] * 2.6, self.mantle_dir[1] * 2.6, 3.8],
                true,
                true,
                80,
            );
            NO_FALL_FX.store(true, Ordering::Release);
            TRAVERSAL_ACTIVE.store(true, Ordering::Release);
            if self.mantle_remaining <= 0.0 {
                cvr_rig::vrik::roomscale_move::clear_blade_traversal();
                self.mode = ClimbMode::None;
                TRAVERSAL_ACTIVE.store(false, Ordering::Release);
            }
            return heat_gain;
        }

        // 3. Active Aerial Dive / Plunge (gated off during melee leap or finisher!).
        if self.mode == ClimbMode::AirDive {
            self.tick_air_dive(player, snap, airborne, dt, now);
            return heat_gain;
        }

        let climb_on = cfg.climb_enabled.load(Ordering::Relaxed);
        if !climb_on || !snap.valid {
            if self.mode != ClimbMode::None {
                self.release_all_holds();
                cvr_rig::vrik::roomscale_move::clear_blade_traversal();
                self.mode = ClimbMode::None;
            }
            NO_FALL_FX.store(now < self.no_fall_until, Ordering::Release);
            LEFT_CLIMBING.store(false, Ordering::Release);
            TRAVERSAL_ACTIVE.store(false, Ordering::Release);
            return heat_gain;
        }

        // 4. Evaluate per-hand wall anchor (Grip held + Mantis/Hybrid open + vertical wall contact).
        let mut anchored_count = 0usize;
        let mut pull_vel = [0.0f32; 3];
        let mut last_release_vel = [0.0f32; 3];
        let mut released_any = false;
        let mut avg_wall_n = [0.0f32; 3];

        for side in 0..2 {
            let grip_held = grips[side] >= 0.55;
            let blade_ok = blades[side].is_some_and(|b| !b.is_katana);
            let wall_hit = contacts[side].as_ref().filter(|c| !c.is_flesh && c.normal[2].abs() <= WALL_MAX_NORMAL_Z);

            if self.anchors[side].anchored {
                let hand_world = snap.hand_world_pos[side];
                let anchor_dist = len3(sub3(hand_world, self.anchors[side].wall_pos));
                let cur_track = snap.hand_track_pos[side];
                let d_track = sub3(cur_track, self.anchors[side].prev_hand_track);
                let hand_v = if dt > 1e-4 && dt <= 0.12 { v3_mul(d_track, 1.0 / dt) } else { [0.0; 3] };

                if !grip_held || !blade_ok || anchor_dist > WALL_CLING_RELEASE_DIST {
                    self.anchors[side].anchored = false;
                    cvr_rig::vrik::blade_pose::clear_hold(side, 110);
                    released_any = true;
                    last_release_vel = hand_v;
                } else {
                    anchored_count += 1;
                    // Pulling hand down in tracking space (-Y in XR tracking = +Z world climb up).
                    let cy = snap.tracking_yaw.cos();
                    let sy = snap.tracking_yaw.sin();
                    let gx = -hand_v[0];
                    let gy = hand_v[2];
                    let gz = -hand_v[1];
                    let world_pull = [gx * cy - gy * sy, gx * sy + gy * cy, gz];
                    pull_vel = v3_add(pull_vel, world_pull);
                    avg_wall_n = v3_add(avg_wall_n, self.anchors[side].wall_normal);
                    self.anchors[side].prev_hand_track = cur_track;

                    // Keep wrist anchored to the wall plane via compliant `BladeHold` (world -> model space).
                    let target_w = v3_add(self.anchors[side].wall_pos, v3_mul(self.anchors[side].wall_normal, 0.14));
                    cvr_rig::vrik::blade_pose::set_hold_world(
                        side,
                        target_w,
                        None,
                        0.72,
                        0.0,
                        true,
                        90,
                    );
                }
            } else if grip_held && blade_ok && snap.hand_valid[side] {
                if let Some(hit) = wall_hit {
                    self.anchors[side] = HandAnchor {
                        anchored: true,
                        wall_pos: hit.pos,
                        wall_normal: hit.normal,
                        prev_hand_track: snap.hand_track_pos[side],
                        scrape_haptic_at: now,
                    };
                    anchored_count += 1;
                    avg_wall_n = v3_add(avg_wall_n, hit.normal);
                    if self.mode == ClimbMode::None {
                        self.climb_count += 1;
                    }
                    let mask = if side == 0 { 1 } else { 2 };
                    play_sound(player, "w_cyb_mantis_scrape_medium");
                    play_haptic(mask, 0.65, 30.0);
                }
            }
        }

        LEFT_CLIMBING.store(self.anchors[0].anchored, Ordering::Release);

        if anchored_count > 0 {
            let n = norm3(avg_wall_n);
            self.wall_normal = n;
            let inv = 1.0 / (anchored_count as f32);
            let mut climb_v = v3_mul(pull_vel, inv);
            // Project climb velocity strictly onto wall tangent plane (no tunneling through wall).
            let into = dot3(climb_v, n);
            climb_v = sub3(climb_v, v3_mul(n, into));

            // Check ledge mantle if pulling upward near top of wall (head-height forward ray clears).
            if climb_v[2] > 0.65 && self.check_ledge_clear(snap, n) {
                self.release_all_holds();
                self.mode = ClimbMode::Mantle;
                self.mantle_remaining = 0.28;
                self.mantle_dir = [-n[0], -n[1], 0.0];
                self.no_fall_until = now + 1.2;
                play_sound(player, "lcm_player_climb");
                play_haptic(3, 0.55, 26.0);
                TRAVERSAL_ACTIVE.store(true, Ordering::Release);
                return heat_gain;
            }

            // Decide between Wall Run (airborne lateral rush with single hand), Wall Slide (descending), or Cling/Climb.
            let horiz_spd = (climb_v[0] * climb_v[0] + climb_v[1] * climb_v[1]).sqrt();
            if airborne && anchored_count == 1 && horiz_spd >= 2.2 && now >= self.wall_run_cooldown_until && self.wall_run_elapsed < WALL_RUN_MAX_SECS {
                self.mode = ClimbMode::WallRun;
                self.wall_run_elapsed += dt;
                self.wall_run_dir = norm3([climb_v[0], climb_v[1], 0.0]);
                // Slight upward parabolic arc then gentle drop over 2.1 s.
                let arc_z = 1.2 * (1.0 - (self.wall_run_elapsed / WALL_RUN_MAX_SECS) * 1.4);
                cvr_rig::vrik::roomscale_move::set_blade_traversal(
                    [self.wall_run_dir[0] * 5.8, self.wall_run_dir[1] * 5.8, arc_z],
                    true,
                    true,
                    80,
                );
                for side in 0..2 {
                    if self.anchors[side].anchored {
                        heat_gain[side] += dt * 0.24;
                    }
                }
            } else if climb_v[2] < -0.55 || (airborne && len3(climb_v) < 0.22 && grips[0] > 0.5 && grips[1] > 0.5 && snap.head_fwd[2] < -0.35) {
                // Controlled Wall Slide!
                self.mode = ClimbMode::Slide;
                let cruise = slide_speed_mps(cfg.climb_slide_speed.load(Ordering::Relaxed));
                cvr_rig::vrik::roomscale_move::set_blade_traversal(
                    [climb_v[0] * 0.4, climb_v[1] * 0.4, -cruise.min(climb_v[2].abs().max(2.5))],
                    false,
                    true,
                    80,
                );
                for side in 0..2 {
                    if self.anchors[side].anchored {
                        heat_gain[side] += dt * 0.36;
                        if now - self.anchors[side].scrape_haptic_at >= 0.11 {
                            self.anchors[side].scrape_haptic_at = now;
                            play_haptic(if side == 0 { 1 } else { 2 }, 0.48, 22.0);
                        }
                    }
                }
            } else {
                // Wall Cling & Climb!
                self.mode = ClimbMode::Cling;
                let clamp_v = [
                    climb_v[0].clamp(-4.5, 4.5),
                    climb_v[1].clamp(-4.5, 4.5),
                    climb_v[2].clamp(-4.5, 5.2),
                ];
                cvr_rig::vrik::roomscale_move::set_blade_traversal(clamp_v, true, true, 90);
            }

            self.no_fall_until = now + 1.25;
            NO_FALL_FX.store(true, Ordering::Release);
            WALL_AIR_RESET.store(true, Ordering::Release);
            TRAVERSAL_ACTIVE.store(true, Ordering::Release);
            return heat_gain;
        }

        // 5. Just released from wall -> evaluate Wall Jump or 360° Backflip!
        if released_any && matches!(self.mode, ClimbMode::Cling | ClimbMode::Slide | ClimbMode::WallRun) {
            if self.mode == ClimbMode::WallRun {
                self.wall_run_cooldown_until = now + WALL_RUN_COOLDOWN;
            }
            self.wall_run_elapsed = 0.0;
            let push_speed = len3(last_release_vel);
            let looking_back = dot3(snap.head_fwd, self.wall_normal) > 0.35;
            if cfg.climb_backflip.load(Ordering::Relaxed) && push_speed >= 2.3 && looking_back {
                self.start_backflip(player, self.wall_normal, now);
                return heat_gain;
            } else if push_speed >= 1.65 {
                // Wall Jump launch away from wall + reset double jump.
                let launch = [
                    self.wall_normal[0] * WALL_JUMP_SPEED,
                    self.wall_normal[1] * WALL_JUMP_SPEED,
                    WALL_JUMP_UP,
                ];
                cvr_rig::vrik::roomscale_move::set_blade_traversal(launch, true, true, 140);
                WALL_AIR_RESET.store(true, Ordering::Release);
                self.no_fall_until = now + 1.5;
                play_sound(player, "lcm_player_jump");
                play_haptic(3, 0.55, 25.0);
            } else {
                cvr_rig::vrik::roomscale_move::clear_blade_traversal();
            }
            self.mode = ClimbMode::None;
        }

        // 6. Check Aerial Dive initiation when airborne (strictly gated off during MeleeLeap or Finishers!).
        if airborne
            && cfg.air_dive_enabled.load(Ordering::Relaxed)
            && !crate::mechanics::melee::is_leap_movement(player)
            && !crate::mechanics::vr_perks::finisher_action_active()
        {
            self.check_air_dive_entry(player, snap, blades, grips, now);
        } else {
            self.dive.aiming = false;
        }

        NO_FALL_FX.store(now < self.no_fall_until, Ordering::Release);
        TRAVERSAL_ACTIVE.store(self.mode != ClimbMode::None, Ordering::Release);
        heat_gain
    }

    fn check_ledge_clear(&self, snap: &HandWorldSnapshot, wall_normal: [f32; 3]) -> bool {
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return false;
        }
        let start = [snap.head_world[0], snap.head_world[1], snap.head_world[2] + 0.35];
        let into = [-wall_normal[0], -wall_normal[1], 0.0];
        let end = v3_add(start, v3_mul(into, 0.95));
        let mut tr = super::TraceHit::default();
        !super::raycast_preset(&sq, start, end, "Bullet logic", false, &mut tr)
    }

    fn check_air_dive_entry(
        &mut self,
        player: &Handle,
        snap: &HandWorldSnapshot,
        blades: &[Option<BladeGeom>; 2],
        grips: [f32; 2],
        now: f64,
    ) {
        let any_blade = blades[0].is_some() || blades[1].is_some();
        let any_grip = grips[0] >= 0.55 || grips[1] >= 0.55;
        if !any_blade || !any_grip || snap.head_fwd[2] > -0.45 {
            self.dive.aiming = false;
            return;
        }
        // Check downward thrust velocity on either open blade.
        let plunging = blades
            .iter()
            .flatten()
            .any(|b| b.vel[2] <= -2.1 && b.speed >= 2.2);
        if !plunging {
            self.dive.aiming = true;
            return;
        }
        // Raycast downward along gaze cone to verify sufficient drop height (>= 2.2 m).
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if sq.is_null() {
            return;
        }
        let ray_dir = norm3([snap.head_fwd[0], snap.head_fwd[1], snap.head_fwd[2].min(-0.55)]);
        let end = v3_add(snap.head_world, v3_mul(ray_dir, 22.0));
        let mut tr = super::TraceHit::default();
        if !super::raycast_preset(&sq, snap.head_world, end, "Bullet logic", false, &mut tr) {
            return;
        }
        let drop_z = snap.body_origin[2] - tr.pos[2];
        if drop_z < DIVE_MIN_HEIGHT {
            return;
        }
        self.mode = ClimbMode::AirDive;
        self.dive = DiveState {
            aiming: false,
            diving: true,
            target_pos: tr.pos,
            target_npc: if !tr.entity.is_null() && r::is_a(&tr.entity, "NPCPuppet") {
                WeakHandle::from_handle(&tr.entity)
            } else {
                WeakHandle::null()
            },
            target_eid: if !tr.entity.is_null() && r::is_a(&tr.entity, "NPCPuppet") {
                crate::mechanics::melee::entity_id(&tr.entity)
            } else {
                0
            },
            started_at: now,
        };
        self.dive_count += 1;
        self.no_fall_until = now + 3.0;
        NO_FALL_FX.store(true, Ordering::Release);
        TRAVERSAL_ACTIVE.store(true, Ordering::Release);
        play_sound(player, "w_cyb_mantis_whoosh_fast");
        play_haptic(3, 0.72, 35.0);
    }

    fn tick_air_dive(
        &mut self,
        player: &Handle,
        snap: &HandWorldSnapshot,
        airborne: bool,
        _dt: f32,
        now: f64,
    ) {
        let delta = sub3(self.dive.target_pos, snap.body_origin);
        let dist = len3(delta);
        let timed_out = now - self.dive.started_at > 1.6;
        if !airborne || dist <= 1.25 || timed_out {
            // Landing impact!
            cvr_rig::vrik::roomscale_move::clear_blade_traversal();
            self.deliver_dive_impact(player, self.dive.target_pos, now);
            self.mode = ClimbMode::None;
            self.dive = DiveState::default();
            self.no_fall_until = now + 0.6;
            TRAVERSAL_ACTIVE.store(false, Ordering::Release);
            return;
        }
        let dir = norm3(delta);
        cvr_rig::vrik::roomscale_move::set_blade_traversal(v3_mul(dir, DIVE_SPEED), true, true, 80);
        NO_FALL_FX.store(true, Ordering::Release);
        TRAVERSAL_ACTIVE.store(true, Ordering::Release);
    }

    fn deliver_dive_impact(&self, player: &Handle, impact_pos: [f32; 3], now: f64) {
        play_sound(player, "w_melee_katana_impact_block");
        play_sound(player, "lcm_player_land_heavy");
        play_haptic(3, 1.0, 65.0);
        super::spawn_fx_simple(
            "base\\fx\\weapons\\impacts\\concrete\\melee\\imp_concrete_decal_katana.effect",
            impact_pos,
            [0.0, 0.0, 1.0],
        );

        let direct = self.dive.target_npc.lock();
        if !direct.is_null() && !r::b(&direct, "IsDead", &[]) {
            fire_dive_attack(player, &direct, impact_pos, now);
        }

        // Radial knockback/impact to nearby hostile NPCs within `DIVE_AOE_RADIUS`.
        let enemies = crate::mechanics::melee::npcs(player, DIVE_AOE_RADIUS as f64);
        for npc in enemies {
            if !r::is_a(&npc, "NPCPuppet") || r::b(&npc, "IsDead", &[]) {
                continue;
            }
            let tid = crate::mechanics::melee::entity_id(&npc);
            if tid == self.dive.target_eid {
                continue;
            }
            if let Ok(pos) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]) {
                if len3(sub3([pos[0], pos[1], pos[2]], impact_pos)) <= DIVE_AOE_RADIUS {
                    fire_dive_attack(player, &npc, [pos[0], pos[1], pos[2] + 1.0], now);
                }
            }
        }
    }
}

fn fire_dive_attack(player: &Handle, target: &Handle, hit_pos: [f32; 3], now: f64) {
    let attack = super::create_game_effect_attack("MantisBladesAttacks.MantisBladesStrongAttack1", player, None);
    if attack.is_null() {
        return;
    }
    register_dive_attack(attack.instance as usize, crate::mechanics::melee::entity_id(target), now);
    let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
    if effect.is_null() {
        return;
    }
    let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else { return };
    let defs = super::effect_shared_defs();
    if defs.is_null() {
        return;
    }
    let sptr = shared.as_ptr().cast();
    super::ed_set_variant(sptr, &defs, "attack", &attack);
    super::ed_set_vec4(sptr, &defs, "box", [0.45, 0.45, 0.45, 0.0]);
    super::ed_set_f32(sptr, &defs, "duration", 0.08);
    super::ed_set_vec4(sptr, &defs, "position", [hit_pos[0], hit_pos[1], hit_pos[2] + 0.25, 1.0]);
    super::ed_set_quat_from_dir(sptr, &defs, "rotation", [0.0, 0.0, -1.0]);
    super::ed_set_vec4(sptr, &defs, "forward", [0.0, 0.0, -1.0, 0.0]);
    super::ed_set_f32(sptr, &defs, "range", 0.90);
    super::ed_set_bool(sptr, &defs, "meleeCleave", false);
    super::ed_set_bool(sptr, &defs, "playerOwnedWeapon", true);
    let _ = r::b(&attack, "StartAttack", &[]);
}

// ------------------------------------------------------------------ Script Hooks (LocomotionAir & FallEvents)

/// `LocomotionAirEvents.OnUpdate` (Override):
/// 1. Resets `currentNumberOfJumps = 1` on wall-jump / backflip so the player gets a fresh air jump.
/// 2. Suppresses fall wind/VFX and landing impact speed while wall-clinging, wall-sliding, wall-running, or diving.
pub fn on_locomotion_air_update(call: &mut Call) {
    let sc = call.arg_handle(1);
    let si = call.arg_handle(2);
    if WALL_AIR_RESET.swap(false, Ordering::AcqRel) && !sc.is_null() {
        rt::call(&sc, "SetPermanentIntParameter", &[A::Name(CName::hashed("currentNumberOfJumps").0), A::N(1.0), A::B(true)]);
    }
    if NO_FALL_FX.load(Ordering::Acquire) && !sc.is_null() && !si.is_null() {
        let this = call.this();
        rt::call(&this, "ResetFallingParameters", &[A::H(&sc)]);
        rt::call(&sc, "SetPermanentFloatParameter", &[A::Name(CName::hashed("ImpactSpeed").0), A::N(0.0), A::B(true)]);
        rt::call(&sc, "SetPermanentFloatParameter", &[A::Name(CName::hashed("InAirDuration").0), A::N(0.0), A::B(true)]);
        if let Some(owner) = rt::field(&si, "executionOwner").map(|v| v.handle()).filter(|h| !h.is_null()) {
            rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
            rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
            rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("Player_falling_wind_loop").0)]);
            play_sound(&owner, "lcm_falling_wind_loop_end");
        }
        call.skip();
        return;
    }
    call.original();
}

/// `FallEvents.OnEnter` (After): immediately silence falling wind/VFX if climbing/diving.
pub fn on_fall_enter(call: &mut Call) {
    if !NO_FALL_FX.load(Ordering::Acquire) {
        return;
    }
    let si = call.arg_handle(1);
    if let Some(owner) = rt::field(&si, "executionOwner").map(|v| v.handle()).filter(|h| !h.is_null()) {
        rt::static_call("GameObjectEffectHelper", "StopEffectEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
        rt::static_call("GameObjectEffectHelper", "BreakEffectLoopEvent", &[A::H(&owner), A::Name(CName::hashed("falling").0)]);
        play_sound(&owner, "lcm_falling_wind_loop_end");
    }
}

/// `LocomotionAirDecisions.{ToHardLand, ToVeryHardLand, ToDeathLand}` (Override): prevent fall damage during traversal.
pub fn on_to_hard_land(call: &mut Call) {
    if NO_FALL_FX.load(Ordering::Acquire) {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backflip_hermite_starts_zero_ends_tau_smoothly() {
        assert!((backflip_hermite_rad(0.0)).abs() < 1e-6);
        assert!((backflip_hermite_rad(0.5) - std::f32::consts::PI).abs() < 1e-5);
        assert!((backflip_hermite_rad(1.0) - TAU).abs() < 1e-5);
        // Zero derivative at start and end -> monotonic acceleration/deceleration.
        assert!(backflip_hermite_rad(0.1) < backflip_hermite_rad(0.5) * 0.1);
        assert!(backflip_hermite_rad(0.9) > TAU - backflip_hermite_rad(0.5) * 0.1);
    }

    #[test]
    fn slide_speed_maps_full_bp151_range() {
        assert!((slide_speed_mps(0) - 2.5).abs() < 1e-5);
        assert!((slide_speed_mps(55) - 6.625).abs() < 1e-4);
        assert!((slide_speed_mps(100) - 10.0).abs() < 1e-5);
    }
}
