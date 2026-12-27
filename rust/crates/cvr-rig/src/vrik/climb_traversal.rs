//! Blade Protocol VR 1-to-1 native traversal engine, CCT trajectory controller, `WallPin`, and Climb/WallRun/Backflip Leg IK.
//!
//! Direct 1-to-1 Rust port of Inturio's:
//! - `native/mantis/traversal.hpp` (`Climber`, `WallRun`, `GripMomentum`, `launchVelocity`, `backflipLaunch`, `backflipVelocity`, `runReleaseVelocity`, `wallJumpLaunch`, `findFootTarget`, `fitLeg`)
//! - `native/mantis/ledge.hpp` (`LedgeMount`)
//! - `native/mantis/finisher_approach.hpp` (`FinisherApproach`, `FinisherAirAssist`)
//! - `native/mantis/footwork.hpp` (`WallStride`, `Footwork`, `wallFootPose`, `looseWallFoot`)
//! - `native/mantis/climb_ik.hpp` (`WallPin`, `Leg`, `solve`, `tuckWeight`, `tuck`, `dashStep`)
//! - `native/mantis/climb_bridge.cpp` (`move`, `step`, `footProbes`, `feet`)
use super::blade_pose;
use super::env::*;
use super::gestures::now_ms;
use super::mantis_playback::{self, Bone};
use super::state::s_bendLegOwned;
use super::MAX_BONES;
use std::sync::Mutex;
use std::time::Instant;

extern "C" {
    fn VRIK_ReadCurrentBodyFrame(worldPosition: *mut f32, worldRotation: *mut f32, trackingYaw: *mut f32) -> bool;
}

pub const DEFAULT_SLIDE_CRUISE: f32 = 5.5;
pub const BACKFLIP_GRAVITY: f32 = 9.81;
pub const BACKFLIP_CARRY: f32 = 0.30;
const COMMAND_LIFE_MS: u64 = 100;
const FOOT_LIFE_MS: u64 = 110;
const DUAL_WALL_WINDOW: f32 = 0.30;
const GRIP_WINDOW: f32 = 0.56;

#[derive(Clone, Copy, Debug, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const UP: Self = Self { x: 0.0, y: 0.0, z: 1.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    #[inline]
    pub const fn from_arr(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }
    #[inline]
    pub const fn to_arr(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
    #[inline]
    pub fn finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
    #[inline]
    pub fn add(self, b: Self) -> Self {
        Self::new(self.x + b.x, self.y + b.y, self.z + b.z)
    }
    #[inline]
    pub fn sub(self, b: Self) -> Self {
        Self::new(self.x - b.x, self.y - b.y, self.z - b.z)
    }
    #[inline]
    pub fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
    #[inline]
    pub fn dot(self, b: Self) -> f32 {
        self.x * b.x + self.y * b.y + self.z * b.z
    }
    #[inline]
    pub fn cross(self, b: Self) -> Self {
        Self::new(
            self.y * b.z - self.z * b.y,
            self.z * b.x - self.x * b.z,
            self.x * b.y - self.y * b.x,
        )
    }
    #[inline]
    pub fn len(self) -> f32 {
        self.dot(self).sqrt()
    }
    #[inline]
    pub fn on_plane(self, normal: Self) -> Self {
        self.sub(normal.mul(self.dot(normal)))
    }
    #[inline]
    pub fn limit(self, maximum: f32) -> Self {
        let speed = self.len();
        if speed > maximum { self.mul(maximum / speed) } else { self }
    }
}

pub type Quat = [f32; 4];

#[inline]
fn unit_rot(mut q: Quat) -> Option<Quat> {
    let norm = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !norm.is_finite() || norm < 0.5 || norm > 1.5 {
        return None;
    }
    let inv = 1.0 / norm.sqrt();
    for k in &mut q {
        *k *= inv;
    }
    Some(q)
}

#[inline]
fn qmul(a: Quat, b: Quat) -> Quat {
    mantis_playback::multiply(&a, &b)
}

#[inline]
fn qinv(q: Quat) -> Quat {
    mantis_playback::inverse(&q)
}

#[inline]
fn qrot(q: Quat, v: Vec3) -> Vec3 {
    Vec3::from_arr(mantis_playback::rotate(&q, &v.to_arr()))
}

#[inline]
fn qblend(a: Quat, b: Quat, w: f32) -> Quat {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let s = if dot < 0.0 { -1.0 } else { 1.0 };
    let mut out = [
        a[0] + (s * b[0] - a[0]) * w,
        a[1] + (s * b[1] - a[1]) * w,
        a[2] + (s * b[2] - a[2]) * w,
        a[3] + (s * b[3] - a[3]) * w,
    ];
    let n = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if n > 1e-12 {
        for v in &mut out {
            *v /= n;
        }
    } else {
        out = [0.0, 0.0, 0.0, 1.0];
    }
    out
}

#[inline]
fn smooth_rotation(prev: Quat, desired: Quat, dt: f32, tau: f32) -> Quat {
    qblend(prev, desired, 1.0 - (-dt / tau).exp())
}

#[inline]
fn turn_between(from: Vec3, to: Vec3) -> Quat {
    let squared = from.dot(from) * to.dot(to);
    if !(squared > 1e-10) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let axis = from.cross(to);
    let w = squared.sqrt() + from.dot(to);
    let norm = axis.len().hypot(w);
    if norm > 1e-6 {
        return [axis.x / norm, axis.y / norm, axis.z / norm, w / norm];
    }
    let ref_v = if from.x.abs() > from.y.abs() { Vec3::new(0.0, 1.0, 0.0) } else { Vec3::new(1.0, 0.0, 0.0) };
    let other = from.cross(ref_v);
    let ol = other.len().max(1e-6);
    [other.x / ol, other.y / ol, other.z / ol, 0.0]
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Surface {
    pub point: Vec3,
    pub normal: Vec3,
}

impl Surface {
    #[inline]
    pub fn valid(self) -> bool {
        if !self.point.finite() || !self.normal.finite() {
            return false;
        }
        let sq = self.normal.dot(self.normal);
        (0.96..=1.04).contains(&sq)
    }
    #[inline]
    pub fn is_wall(self) -> bool {
        self.normal.z.abs() <= 0.36
    }
    #[inline]
    pub fn is_overhead(self) -> bool {
        self.normal.z < -0.36
    }
}

#[inline]
pub fn wall_heading(normal: Vec3) -> Vec3 {
    let m = normal.x.hypot(normal.y);
    if m > 0.1 { Vec3::new(normal.x / m, normal.y / m, 0.0) } else { Vec3::ZERO }
}

// ---------------------------------------------------------------------------
// Ballistic launch profiles (`traversal.hpp:33-95`)
// ---------------------------------------------------------------------------

#[inline]
pub fn run_release_velocity(initial: Vec3, elapsed: f32) -> Option<Vec3> {
    if !initial.finite() || !(0.0..0.20).contains(&elapsed) {
        return None;
    }
    let f = ((0.20 - elapsed) / 0.14).clamp(0.0, 1.0);
    Some(initial.mul(f).sub(Vec3::UP.mul(9.81 * elapsed)))
}

#[inline]
pub fn launch_velocity(initial: Vec3, elapsed: f32) -> Option<Vec3> {
    let horiz = initial.x.hypot(initial.y);
    let vert_duration = if initial.z > 1.0 { initial.z / 9.81 } else { 0.0 };
    let horiz_duration = if horiz > 1.0 { (0.44 + horiz * 0.042).clamp(0.44, 0.76) } else { 0.34 };
    let duration = vert_duration.max(horiz_duration);
    if !(elapsed >= 0.0 && elapsed < duration) {
        return None;
    }
    let gravity = if initial.z > 1.0 { 9.81 } else { 4.2 };
    let fade = ((duration - elapsed) / 0.09).clamp(0.0, 1.0);
    Some(Vec3::new(initial.x * fade, initial.y * fade, (initial.z - elapsed * gravity) * fade))
}

#[inline]
pub fn backflip_launch(push: Vec3, wall_normal: Vec3) -> Option<Vec3> {
    let away = wall_heading(wall_normal);
    if !push.finite() || away.len() < 0.5 {
        return None;
    }
    let speed = push.len();
    let outward = push.dot(away);
    if speed < 1.02 || outward < 0.45 * speed || push.z < -0.50 * speed {
        return None;
    }
    let lateral = Vec3::new(push.x, push.y, 0.0).on_plane(away);
    let back = (outward * 2.2).clamp(3.4, 5.0);
    let up = (5.3 + push.z.max(0.0) * 0.9).clamp(5.3, 6.6);
    Some(away.mul(back).add(lateral.mul(1.1).limit(1.6)).add(Vec3::UP.mul(up)))
}

#[inline]
pub fn backflip_velocity(initial: Vec3, elapsed: f32) -> Option<Vec3> {
    let rise = initial.z.max(0.0) / BACKFLIP_GRAVITY;
    let duration = rise + BACKFLIP_CARRY;
    if !initial.finite() || !(elapsed >= 0.0 && elapsed < duration) {
        return None;
    }
    let fade = ((duration - elapsed) / 0.10).clamp(0.0, 1.0);
    Some(Vec3::new(
        initial.x * fade,
        initial.y * fade,
        (initial.z - elapsed * BACKFLIP_GRAVITY) * fade,
    ))
}

#[inline]
pub fn wall_jump_launch(wall_normal: Vec3, run_dir: Vec3, run_speed: f32) -> Vec3 {
    let away = wall_heading(wall_normal);
    let mut impulse = away.mul(4.4).add(Vec3::UP.mul(5.8));
    if run_speed.abs() > 0.5 && run_dir.finite() {
        impulse = impulse.add(run_dir.mul((run_speed * 1.05).clamp(-7.2, 7.2)));
    }
    impulse.limit(10.5)
}

// ---------------------------------------------------------------------------
// `Climber` + `WallRun` + `GripMomentum` (`traversal.hpp:106-684`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct HandInput {
    pub tracked: bool,
    pub deployed: bool,
    pub grip: bool,
    pub slide_requested: bool,
    pub base: Vec3,
    pub tip: Vec3,
    pub tip_valid: bool,
    pub raw_wrist: Vec3,
    pub wrist_rot: Quat,
    pub velocity: Vec3,
    pub impact: Option<Surface>,
    pub slide_surface: Option<Surface>,
    pub controller_velocity: Option<Vec3>,
}

#[derive(Clone, Copy, Debug)]
pub struct ClimbStepInput {
    pub dt: f32,
    pub allowed: bool,
    pub grounded: bool,
    pub slide_cruise: f32,
    pub backflip: bool,
    pub strafe: f32,
    pub forward: f32,
    pub jump_requested: bool,
    pub hands: [HandInput; 2],
    /// Optional detected ledge landing `(landing_pos, lip_above_floor)`.
    pub ledge: Option<(Vec3, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum Action {
    #[default]
    None = 0,
    Plant = 1,
    StartSlide = 2,
    PullOut = 3,
    LostContact = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum Loss {
    #[default]
    None = 0,
    Tracking = 1,
    Ground = 2,
    Surface = 3,
    Reach = 4,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Motion {
    pub actions: [Action; 2],
    pub anchors: [Option<Surface>; 2],
    pub body_velocity: Option<Vec3>,
    pub launch: Option<Vec3>,
    pub launch_wall: Option<Vec3>,
    pub slide_speed: f32,
    pub sliding: [bool; 2],
    pub losses: [Loss; 2],
    pub backflip: bool,
    pub wall_speed: f32,
    pub run_weight: f32,
    pub scrape: Vec3,
    pub running_catch: bool,
    pub run_release: bool,
    pub wall_jump: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct GripSample {
    velocity: Vec3,
    dt: f32,
}

#[derive(Clone, Copy, Debug)]
struct GripMomentum {
    samples: [GripSample; 40],
    next: usize,
    used: usize,
}

impl Default for GripMomentum {
    fn default() -> Self {
        Self { samples: [GripSample::default(); 40], next: 0, used: 0 }
    }
}

impl GripMomentum {
    fn record(&mut self, velocity: Vec3, dt: f32) {
        self.samples[self.next] = GripSample { velocity: velocity.limit(5.5), dt };
        self.next = (self.next + 1) % self.samples.len();
        self.used = (self.used + 1).min(self.samples.len());
    }

    fn previous(&self, offset: usize) -> GripSample {
        let len = self.samples.len();
        self.samples[(self.next + len - 1 - offset) % len]
    }

    fn drive(&self) -> Option<Vec3> {
        const WINDOW: f32 = 0.235;
        let mut age = 0.0f32;
        let mut displacement = Vec3::ZERO;
        for i in 0..self.used {
            if age >= WINDOW {
                break;
            }
            let s = self.previous(i);
            let dt = s.dt.min(WINDOW - age);
            let w = 1.0 - 0.55 * age / WINDOW;
            displacement = displacement.sub(s.velocity.mul(w * dt));
            age += dt;
        }
        let travel = displacement.len();
        if travel < 0.060 {
            return None;
        }
        let direction = displacement.mul(1.0 / travel);
        age = 0.0;
        let mut time = 0.0f32;
        let mut recent = WINDOW;
        let mut distance = 0.0f32;
        let mut aligned = 0u32;
        let mut effort = Vec3::ZERO;
        for i in 0..self.used {
            if age >= WINDOW {
                break;
            }
            let s = self.previous(i);
            let dt = s.dt.min(WINDOW - age);
            let forward = -s.velocity.dot(direction);
            if forward >= 0.68 && forward >= 0.72 * s.velocity.len() {
                recent = recent.min(age);
                distance += forward * dt;
                effort = effort.sub(s.velocity.mul(dt));
                time += dt;
                aligned += 1;
            }
            age += dt;
        }
        if aligned < 2 || time < 0.044 || distance < 0.072 || recent > 0.165 {
            return None;
        }
        let push = effort.mul(1.0 / time);
        if push.len() < 1.02 { None } else { Some(push) }
    }

    fn release(&self, surface: Surface) -> Option<Vec3> {
        let push = self.drive()?;
        let speed = push.len();
        let normal = surface.normal;
        let tangent = push.on_plane(normal);
        let outward = push.dot(normal);
        if surface.is_wall() {
            let wall_n = wall_heading(normal);
            if push.z >= 0.70 * speed && outward < 0.32 * speed {
                return Some(push.on_plane(wall_n).mul(2.8).limit(7.5));
            }
            let tan_len = tangent.len();
            if outward >= 0.24 * speed || tan_len >= 0.52 * speed {
                let horiz_tan = Vec3::new(tangent.x, tangent.y, 0.0);
                let out_speed = (outward.max(0.0) * 2.45).clamp(0.0, 6.2);
                let lat_vel = horiz_tan.mul(2.35).limit(6.6);
                let up_speed = if push.z < -0.25 * speed {
                    (push.z * 1.35).clamp(-4.5, 0.0)
                } else {
                    let lift_boost = if outward >= 0.30 * speed {
                        2.15
                    } else if horiz_tan.len() >= 0.45 * speed {
                        1.35
                    } else {
                        0.0
                    };
                    (push.z.max(0.0) * 2.55 + lift_boost).clamp(0.0, 7.3)
                };
                let combined = wall_n.mul(out_speed).add(lat_vel).add(Vec3::UP.mul(up_speed));
                if combined.len() >= 1.5 {
                    return Some(combined.limit(8.6));
                }
            }
            return None;
        }
        if tangent.len() >= 0.68 * speed && surface.is_overhead() {
            return Some(tangent.mul(2.1).limit(5.5));
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct WallRun {
    speed: f32,
    weight: f32,
    direction: Vec3,
    incoming: f32,
    window: f32,
    coast: f32,
    stalled: f32,
    elapsed: f32,
    rest: f32,
    steering: bool,
    blocked: bool,
    was_sliding: bool,
    last_position: Option<Vec3>,
}

impl WallRun {
    const CATCH_WINDOW: f32 = 0.150;
    const MAX_SPEED: f32 = 8.0;
    const RUN_TIME: f32 = 2.10;
    const REST_TIME: f32 = 0.55;

    fn plant(&mut self, grounded: bool, body_vel: Vec3, normal: Vec3) {
        *self = Self::default();
        self.direction = Vec3::UP.cross(wall_heading(normal));
        if grounded {
            return;
        }
        let lateral = body_vel.dot(self.direction);
        if lateral.abs() >= 1.35 {
            self.incoming = lateral.clamp(-Self::MAX_SPEED, Self::MAX_SPEED);
            self.window = Self::CATCH_WINDOW;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        dt: f32,
        grounded: bool,
        body_vel: Vec3,
        slide_cruise: f32,
        strafe: f32,
        forward_in: f32,
        capsule: Option<Vec3>,
        out: &mut Motion,
        normal: Vec3,
        new_plant: bool,
        on_face: bool,
    ) {
        if new_plant {
            self.plant(grounded, body_vel, normal);
        } else {
            self.window = (self.window - dt).max(0.0);
        }
        if grounded {
            *self = Self::default();
            return;
        }
        if out.slide_speed <= 0.0 {
            self.rest += dt;
            if self.rest >= Self::REST_TIME {
                self.elapsed = 0.0;
            }
            self.speed = 0.0;
            self.weight = 0.0;
            self.coast = 0.0;
            self.stalled = 0.0;
            self.steering = false;
            self.blocked = false;
            self.was_sliding = false;
            self.last_position = None;
            return;
        }
        let tangent = Vec3::UP.cross(wall_heading(normal));
        self.rest = 0.0;
        if tangent.dot(self.direction) < 0.8 {
            self.speed = 0.0;
            self.weight = 0.0;
            self.window = 0.0;
            self.coast = 0.0;
            self.stalled = 0.0;
            self.last_position = None;
        }
        let exhausted = self.elapsed >= Self::RUN_TIME;
        self.direction = tangent;
        let raw = if strafe.is_finite() { strafe.clamp(-1.0, 1.0) } else { 0.0 };
        self.steering = raw.abs() > if self.steering { 0.16 } else { 0.28 };
        let forward = forward_in.is_finite() && forward_in > 0.36;
        let caught = !exhausted && self.window > 0.0 && on_face && self.incoming != 0.0;
        let from_grip = !self.was_sliding && !new_plant;
        self.was_sliding = true;
        if !exhausted && from_grip && self.steering && on_face {
            self.weight = 1.0;
        }
        if caught {
            self.speed = if new_plant { self.incoming } else { self.incoming.clamp(-dt * 36.0, dt * 36.0) };
            self.weight = 1.0;
            self.coast = 0.32;
            out.running_catch = true;
        }
        self.window = 0.0;
        if !self.steering && !forward {
            self.blocked = false;
        }
        if let Some(cap) = capsule.filter(|c| c.finite()) {
            if let Some(last) = self.last_position {
                if self.speed.abs() > 1.5 && on_face {
                    let along = cap.sub(last).dot(self.direction) * 1.0f32.copysign(self.speed);
                    self.stalled = if along < self.speed.abs() * dt * 0.12 { self.stalled + dt } else { 0.0 };
                    if self.stalled > 0.125 {
                        self.blocked = true;
                    }
                } else {
                    self.stalled = 0.0;
                }
            }
            self.last_position = Some(cap);
        }
        let cruise = (if slide_cruise.is_finite() { slide_cruise } else { DEFAULT_SLIDE_CRUISE }).clamp(3.0, Self::MAX_SPEED);
        let mut target = 0.0f32;
        if self.steering {
            target = (cruise * ((raw.abs() - 0.12) / 0.88).clamp(0.30, 1.0)).copysign(raw);
            self.coast = 0.0;
        } else if forward && self.speed.abs() > 0.75 {
            target = cruise.copysign(self.speed);
            self.coast = 0.0;
        } else if self.coast > 0.0 {
            target = self.incoming;
            self.coast = (self.coast - dt).max(0.0);
        }
        if exhausted || self.blocked || !on_face {
            target = 0.0;
            self.coast = 0.0;
        }
        if !caught {
            let rate = if target == 0.0 { 21.0 } else if self.coast > 0.0 { 32.0 } else { 17.0 };
            self.speed += (target - self.speed).clamp(-rate * dt, rate * dt);
            if self.speed.abs() < 0.001 {
                self.speed = 0.0;
            }
            let desired = if target != 0.0 { 1.0 } else { 0.0 };
            self.weight += (desired - self.weight).clamp(-dt / 0.30, dt / 0.29);
            if self.weight < 0.0001 {
                self.weight = 0.0;
            }
        }
        out.run_weight = self.weight * self.weight * (3.0 - 2.0 * self.weight);
        out.wall_speed = self.speed;
        let down = Vec3::UP.on_plane(normal).mul(-1.0);
        let down_len = down.len().max(1e-5);
        let vertical = down.mul(out.slide_speed / down_len);
        let u = (self.elapsed / 0.17).min(1.0);
        let lift = (1.34 - 1.48 * self.elapsed) * u * u * (3.0 - 2.0 * u);
        out.scrape = vertical
            .mul(1.0 - out.run_weight)
            .add(self.direction.mul(self.speed))
            .sub(down.mul(lift * out.run_weight / down_len));
        if self.weight > 0.0 || self.speed != 0.0 {
            self.elapsed = (self.elapsed + dt).min(Self::RUN_TIME);
            if let Some(prior) = out.body_velocity {
                let residual = prior.sub(vertical);
                let clearance = normal.mul(residual.dot(normal));
                out.body_velocity = Some(
                    out.scrape
                        .add(residual.mul(1.0 - out.run_weight))
                        .add(clearance.mul(out.run_weight)),
                );
                out.slide_speed = out.scrape.len().max(0.01);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct HoldHand {
    anchor: Option<Surface>,
    released: bool,
    sliding: bool,
    slide_button: bool,
    lost: bool,
    approach: Vec3,
    momentum: GripMomentum,
    flip: GripMomentum,
    arm_time: f32,
    approach_time: f32,
    slide_speed: f32,
    surface_gap: f32,
    slide_rearm_cooldown: f32,
    pull_lag: f32,
    jump_lockout: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Climber {
    run: WallRun,
    hands: [HoldHand; 2],
    recent_release: Vec3,
    recent_release_wall: Option<Vec3>,
    recent_release_life: f32,
    recent_flip: Vec3,
    recent_flip_wall: Vec3,
    recent_flip_life: f32,
    dual_wall_life: f32,
}

impl Climber {
    fn keep_faster(current: &mut Option<Vec3>, candidate: Option<Vec3>) -> bool {
        let Some(cand) = candidate else { return false };
        if let Some(cur) = *current {
            if cand.dot(cand) <= cur.dot(cur) {
                return false;
            }
        }
        *current = Some(cand);
        true
    }

    fn release_velocity(input: &HandInput) -> Vec3 {
        if let Some(measured) = input.controller_velocity {
            if measured.finite() && measured.len() <= 8.0 {
                if measured.dot(input.velocity) > 0.0 {
                    return measured.mul(0.72).add(input.velocity.mul(0.28));
                }
                return measured;
            }
        }
        input.velocity
    }

    fn can_plant(hand: &HandInput, body_vel: Vec3, airborne: bool, recent: Vec3) -> bool {
        let Some(imp) = hand.impact else { return false };
        if !imp.valid() || !(imp.is_wall() || imp.is_overhead()) || !hand.tip.finite() || !hand.base.finite() {
            return false;
        }
        let axis = hand.tip.sub(hand.base);
        let normal = imp.normal;
        let body = Vec3::new(body_vel.x, body_vel.y, if imp.is_overhead() { body_vel.z.max(0.0) } else { 0.0 });
        let approach = hand.velocity.add(body);
        let previous = recent.add(body);
        let reach = axis.len();
        let inward = |v: Vec3| v.dot(normal) < -0.28 && v.dot(normal) <= -0.41 * v.len();
        let thrust = inward(approach) || (approach.dot(normal) <= 0.04 && inward(previous));
        let falling_catch = imp.is_wall()
            && airborne
            && hand.slide_requested
            && body_vel.z < -0.9
            && approach.dot(normal) < 0.10;
        let tangent = Vec3::UP.cross(wall_heading(normal));
        let along = body.dot(tangent);
        let running_catch = airborne
            && imp.is_wall()
            && along.abs() >= 1.35
            && (inward(approach.sub(tangent.mul(along)))
                || (hand.slide_requested && approach.dot(normal) <= 0.04));
        (0.16..=0.75).contains(&reach)
            && imp.point.sub(hand.tip).len() <= 0.21
            && axis.dot(normal) <= -0.43 * reach
            && (thrust || falling_catch || running_catch)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        dt: f32,
        allowed: bool,
        grounded: bool,
        body_vel: Vec3,
        slide_cruise: f32,
        backflip: bool,
        strafe: f32,
        forward: f32,
        capsule: Option<Vec3>,
        jump_requested: bool,
        hands_in: &[HandInput; 2],
        free_tips: [Vec3; 2],
    ) -> Motion {
        if !allowed || !body_vel.finite() || !(dt > 0.0 && dt <= 0.10) {
            *self = Self::default();
            return Motion::default();
        }
        let mut output = Motion::default();
        let had_wall = self.hands[0].anchor.is_some_and(Surface::is_wall)
            || self.hands[1].anchor.is_some_and(Surface::is_wall);
        let mut run_face: Option<Surface> = None;
        let mut on_face = true;
        self.recent_release_life = (self.recent_release_life - dt).max(0.0);
        self.recent_flip_life = (self.recent_flip_life - dt).max(0.0);
        let mut released_momentum: Option<Vec3> = None;
        let mut released_wall: Option<Vec3> = None;
        let mut released_grips = 0u32;
        let mut support_count = 0u32;
        let mut flip_push = Vec3::ZERO;
        let mut flip_wall = Vec3::ZERO;
        let mut flip_hands = 0u32;
        let mut wall_holds = 0u32;
        let mut pull = Vec3::ZERO;
        let cruise = (if slide_cruise.is_finite() { slide_cruise } else { DEFAULT_SLIDE_CRUISE }).clamp(2.0, 12.0);
        let max_slide_speed = (cruise * 1.35).max(8.5);
        let any_anchored_wall_slide = !grounded
            && ((self.hands[0].anchor.is_some_and(Surface::is_wall)
                && hands_in[0].grip
                && hands_in[0].slide_requested)
                || (self.hands[1].anchor.is_some_and(Surface::is_wall)
                    && hands_in[1].grip
                    && hands_in[1].slide_requested));

        for side in 0..2 {
            let input = &hands_in[side];
            let free_tip = free_tips[side];
            let hand = &mut self.hands[side];
            if !input.tracked || !free_tip.finite() || !input.velocity.finite() || (hand.anchor.is_some() && !input.deployed) {
                if hand.anchor.is_some() {
                    output.actions[side] = Action::LostContact;
                    output.losses[side] = Loss::Tracking;
                }
                *hand = HoldHand::default();
                continue;
            }
            if !input.grip {
                if let Some(anc) = hand.anchor {
                    output.actions[side] = Action::PullOut;
                    released_grips += 1;
                    if backflip && anc.is_wall() {
                        hand.flip.record(Self::release_velocity(input), dt);
                        if let Some(push) = hand.flip.drive() {
                            flip_push = flip_push.add(push);
                            flip_wall = anc.normal;
                            flip_hands += 1;
                        }
                    }
                    if (!hand.sliding && !input.slide_requested) || self.run.speed.abs() > 0.75 {
                        hand.momentum.record(Self::release_velocity(input), dt);
                        let impulse = hand.momentum.release(anc);
                        if Self::keep_faster(&mut released_momentum, impulse) {
                            let imp = impulse.unwrap();
                            let normal = wall_heading(anc.normal);
                            released_wall = if anc.is_wall() && imp.z > 1.0 && imp.dot(normal).abs() < 0.05 {
                                Some(normal)
                            } else {
                                None
                            };
                        }
                    }
                }
                *hand = HoldHand { released: true, ..HoldHand::default() };
                continue;
            }
            if hand.jump_lockout > 0.0 {
                hand.jump_lockout = (hand.jump_lockout - dt).max(0.0);
                if hand.jump_lockout == 0.0 {
                    hand.lost = false;
                }
            }
            if hand.released {
                hand.lost = false;
                hand.jump_lockout = 0.0;
                hand.arm_time = if input.slide_requested { 0.73 } else { GRIP_WINDOW };
                hand.released = false;
            }
            if input.slide_requested && !hand.slide_button && hand.jump_lockout == 0.0 {
                hand.lost = false;
            }
            if input.slide_requested && input.deployed && hand.anchor.is_none() && !hand.lost {
                hand.arm_time = 0.73;
            }
            hand.slide_button = input.slide_requested;
            hand.arm_time = (hand.arm_time - dt).max(0.0);
            if hand.arm_time > 0.0 {
                if input.velocity.len() > 0.30 {
                    hand.approach = input.velocity;
                    hand.approach_time = 0.10;
                } else {
                    hand.approach_time -= dt;
                }
            }
            let recent = if hand.approach_time > 0.0 { hand.approach } else { Vec3::ZERO };
            let plant = hand.anchor.is_none()
                && input.deployed
                && hand.arm_time > 0.0
                && Self::can_plant(input, body_vel, !grounded, recent);
            if plant {
                hand.anchor = input.impact;
                hand.arm_time = 0.0;
                hand.flip = GripMomentum::default();
                self.recent_release_life = 0.0;
                self.recent_flip_life = 0.0;
                output.actions[side] = Action::Plant;
            }
            hand.slide_rearm_cooldown = (hand.slide_rearm_cooldown - dt).max(0.0);
            let want_slide = input.slide_requested || any_anchored_wall_slide;
            if hand.anchor.is_some_and(Surface::is_wall)
                && !hand.sliding
                && want_slide
                && !grounded
                && hand.slide_rearm_cooldown <= 0.0
            {
                hand.sliding = true;
                hand.slide_speed = (-body_vel.z).clamp(cruise, max_slide_speed);
                hand.surface_gap = 0.0;
                hand.momentum = GripMomentum::default();
                self.recent_release_life = 0.0;
                output.actions[side] = Action::StartSlide;
            } else if hand.sliding && (!want_slide || grounded) {
                hand.sliding = false;
                hand.surface_gap = 0.0;
                if grounded {
                    hand.slide_rearm_cooldown = 0.30;
                }
            } else if hand.sliding {
                let anc = hand.anchor.unwrap();
                let next_surface = input.slide_surface.is_some_and(|ss| {
                    ss.valid()
                        && ss.is_wall()
                        && anc.normal.dot(ss.normal) >= 0.63
                        && ss.point.sub(anc.point).dot(anc.normal).abs() <= 0.12
                        && ss.point.sub(anc.point).len() <= hand.slide_speed.max(self.run.speed.abs()) * dt + 0.24
                });
                hand.surface_gap = if next_surface { 0.0 } else { hand.surface_gap + dt };
                let gap_limit = if self.run.speed.abs() > 0.5 {
                    (0.32 / self.run.speed.abs()).min(0.16)
                } else {
                    0.16
                };
                if grounded || hand.surface_gap >= gap_limit {
                    hand.lost = true;
                    hand.anchor = None;
                    hand.sliding = false;
                    output.actions[side] = Action::LostContact;
                    output.losses[side] = if grounded { Loss::Ground } else { Loss::Surface };
                } else if next_surface {
                    hand.anchor = input.slide_surface;
                }
            }
            let Some(anc) = hand.anchor else { continue };
            let error = anc.point.sub(free_tip);
            let stretch = if hand.sliding { error.x.hypot(error.y) } else { error.len() };
            let pulling = !hand.sliding
                && !input.slide_requested
                && anc.is_wall()
                && error.z > 0.60
                && error.x.hypot(error.y) < 0.48
                && stretch <= 1.12;
            hand.pull_lag = if pulling && stretch > 0.88 { hand.pull_lag + dt } else { 0.0 };
            if (stretch > 0.88 && (!pulling || hand.pull_lag > 0.14))
                || (hand.sliding && error.z.abs() > 1.35)
            {
                hand.anchor = None;
                hand.sliding = false;
                output.actions[side] = Action::LostContact;
                hand.lost = true;
                output.losses[side] = Loss::Reach;
                continue;
            }
            output.anchors[side] = Some(anc);
            if (!hand.sliding && !input.slide_requested) || self.run.speed.abs() > 0.75 {
                hand.momentum.record(Self::release_velocity(input), dt);
            }
            if anc.is_wall() {
                wall_holds += 1;
                if let Some(rf) = run_face {
                    if rf.normal.dot(anc.normal) < 0.86 {
                        on_face = false;
                    }
                }
                if run_face.is_none() || hand.sliding {
                    run_face = Some(anc);
                }
                if hand.surface_gap > 0.0 {
                    on_face = false;
                }
                if backflip {
                    hand.flip.record(Self::release_velocity(input), dt);
                }
            }
            let normal = anc.normal;
            let mut correction = error
                .on_plane(normal)
                .mul(9.0)
                .add(normal.mul((error.dot(normal) * 6.0).clamp(-0.7, 0.7)));
            if hand.sliding {
                if hand.slide_speed > cruise {
                    hand.slide_speed = (hand.slide_speed - 4.5 * dt).max(cruise);
                } else {
                    hand.slide_speed = (hand.slide_speed + 9.5 * dt).min(cruise);
                }
                correction.z = 0.0;
                let down = Vec3::UP.on_plane(normal).mul(-1.0);
                let speed = (hand.slide_speed - error.z * 1.6)
                    .clamp((cruise * 0.65).max(1.8), max_slide_speed)
                    * if hand.surface_gap > 0.0 { 0.72 } else { 1.0 };
                correction = correction.limit(0.85).add(down.mul(speed / down.len().max(1e-5)));
                output.slide_speed = output.slide_speed.max(speed);
                output.sliding[side] = true;
            } else {
                correction = correction.limit(if pulling { 3.35 } else { 2.8 });
            }
            pull = pull.add(correction);
            support_count += 1;
        }

        self.dual_wall_life = if wall_holds == 2 {
            DUAL_WALL_WINDOW
        } else {
            (self.dual_wall_life - dt).max(0.0)
        };

        if support_count > 0 {
            output.body_velocity = Some(pull.mul(1.0 / support_count as f32));
            if let Some(rf) = run_face.filter(|_| wall_holds == support_count) {
                self.run.update(
                    dt, grounded, body_vel, slide_cruise, strafe, forward, capsule, &mut output, rf.normal, !had_wall, on_face,
                );
            } else {
                self.run = WallRun::default();
            }
            if jump_requested && !grounded && wall_holds > 0 {
                if let Some(rf) = run_face {
                    let jump_impulse = wall_jump_launch(rf.normal, self.run.direction, self.run.speed);
                    for side in 0..2 {
                        let hand = &mut self.hands[side];
                        if hand.anchor.is_some() {
                            hand.anchor = None;
                            hand.sliding = false;
                            hand.lost = true;
                            hand.jump_lockout = 0.26;
                            hand.momentum = GripMomentum::default();
                            hand.flip = GripMomentum::default();
                            output.actions[side] = Action::PullOut;
                            output.anchors[side] = None;
                            output.sliding[side] = false;
                        }
                    }
                    output.body_velocity = None;
                    output.slide_speed = 0.0;
                    output.wall_speed = 0.0;
                    output.run_weight = 0.0;
                    output.running_catch = false;
                    output.scrape = Vec3::ZERO;
                    output.launch = Some(jump_impulse);
                    output.launch_wall = None;
                    output.wall_jump = true;
                    output.run_release = false;
                    output.backflip = false;
                    self.run = WallRun::default();
                    self.recent_release_life = 0.0;
                    self.recent_flip_life = 0.0;
                    return output;
                }
            }
            if let Some(rm) = released_momentum {
                self.recent_release = rm;
                self.recent_release_wall = released_wall;
                self.recent_release_life = 0.095;
            }
            if flip_hands > 0 {
                self.recent_flip = flip_push.mul(1.0 / flip_hands as f32);
                self.recent_flip_wall = flip_wall;
                self.recent_flip_life = DUAL_WALL_WINDOW;
            }
        } else if released_grips > 0 {
            if self.recent_release_life > 0.0 && Self::keep_faster(&mut released_momentum, Some(self.recent_release)) {
                released_wall = self.recent_release_wall;
            }
            if backflip && !grounded && self.dual_wall_life > 0.0 {
                if self.recent_flip_life > 0.0 {
                    flip_push = flip_push.add(self.recent_flip);
                    if flip_hands == 0 {
                        flip_wall = self.recent_flip_wall;
                    }
                    flip_hands += 1;
                }
                let flip = if flip_hands > 0 {
                    backflip_launch(flip_push.mul(1.0 / flip_hands as f32), flip_wall)
                } else {
                    None
                };
                if let Some(f) = flip {
                    released_momentum = Some(f);
                    released_wall = None;
                    output.backflip = true;
                }
            }
            if !output.backflip && !grounded && self.run.speed.abs() > 0.75 {
                output.run_release = released_momentum.is_none();
                let mut impulse = released_momentum.unwrap_or(Vec3::ZERO);
                let lateral = impulse.dot(self.run.direction);
                if lateral.abs() < self.run.speed.abs() {
                    impulse = impulse.add(self.run.direction.mul(self.run.speed - lateral));
                }
                released_momentum = Some(impulse.limit(10.0));
                released_wall = None;
            }
            output.launch = released_momentum;
            output.launch_wall = released_wall;
            self.recent_release_life = 0.0;
            self.recent_flip_life = 0.0;
        } else {
            self.recent_release_life = 0.0;
            self.recent_flip_life = 0.0;
        }
        if support_count == 0 {
            self.run = WallRun::default();
        }
        output
    }
}

// ---------------------------------------------------------------------------
// `LedgeMount` (`ledge.hpp`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum MountEvent {
    #[default]
    None = 0,
    Started = 1,
    Finished = 2,
    Blocked = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum MountStage {
    #[default]
    Idle,
    Lift,
    Cross,
    Settle,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LedgeMount {
    stage: MountStage,
    start: Vec3,
    last: Vec3,
    goal: Vec3,
    elapsed: f32,
    stalled: f32,
    lip: f32,
    notification: MountEvent,
}

impl LedgeMount {
    pub fn begin(&mut self, from: Vec3, landing: Vec3, lip_above_floor: f32) -> bool {
        if self.active() || !from.finite() || !landing.finite() || !(0.0..=0.30).contains(&lip_above_floor) {
            return false;
        }
        let gap = landing.sub(from);
        let depth = gap.x.hypot(gap.y);
        if !(gap.z >= 0.08 && gap.z <= 1.61 && depth >= 0.31 && depth <= 1.68) {
            return false;
        }
        self.start = from;
        self.last = from;
        self.goal = landing;
        self.lip = landing.z + lip_above_floor;
        self.stage = MountStage::Lift;
        self.elapsed = 0.0;
        self.stalled = 0.0;
        self.notification = MountEvent::Started;
        true
    }

    pub fn active(&self) -> bool {
        self.stage != MountStage::Idle
    }

    pub fn step_move(&mut self, current: Vec3, dt: f32) -> Option<Vec3> {
        if !self.active() {
            return None;
        }
        self.elapsed += dt;
        self.stalled = if current.sub(self.last).len() < 0.0018 { self.stalled + dt } else { 0.0 };
        self.last = current;
        if !current.finite() || self.elapsed > 2.0 || self.stalled > 0.25 {
            self.stage = MountStage::Idle;
            self.notification = MountEvent::Blocked;
            return None;
        }
        let clear_height = self.lip + 0.15;
        let gap = self.goal.sub(current);
        if self.stage == MountStage::Lift && current.z >= self.lip + 0.095 {
            self.stage = MountStage::Cross;
        }
        if self.stage == MountStage::Cross && gap.x.hypot(gap.y) < 0.095 {
            self.stage = MountStage::Settle;
        }
        if self.stage == MountStage::Settle && gap.z >= -0.09 {
            self.stage = MountStage::Idle;
            self.notification = MountEvent::Finished;
            return None;
        }
        if self.stage == MountStage::Lift {
            let maintain = Vec3::new(self.start.x - current.x, self.start.y - current.y, 0.0);
            return Some(maintain.mul(8.0).limit(0.42).add(Vec3::UP.mul(((clear_height - current.z) * 11.0).clamp(0.65, 2.35))));
        }
        let lateral = Vec3::new(gap.x, gap.y, 0.0);
        if self.stage == MountStage::Cross {
            return Some(lateral.mul(9.0).limit(1.85).add(Vec3::UP.mul(((clear_height - current.z) * 9.0).clamp(-0.4, 1.1))));
        }
        Some(lateral.mul(8.0).limit(0.70).add(Vec3::UP.mul(((gap.z + 0.015) * 8.0).clamp(-1.05, -0.22))))
    }

    pub fn take_event(&mut self) -> MountEvent {
        let ev = self.notification;
        self.notification = MountEvent::None;
        ev
    }
}

// ---------------------------------------------------------------------------
// `FinisherApproach` (`finisher_approach.hpp`, used for AirDive mode 8)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum ApproachPhase {
    #[default]
    Idle = 0,
    Moving = 1,
    Arrived = 2,
    Blocked = 3,
}

#[derive(Clone, Copy, Debug)]
pub struct FinisherApproach {
    pub phase: ApproachPhase,
    start: Vec3,
    last: Vec3,
    goal: Vec3,
    elapsed: f32,
    blocked: f32,
    duration: f32,
    max_speed: f32,
    min_down_vel: f32,
    max_up_vel: f32,
    arrive_tol: f32,
    z_arrive_tol: f32,
    retarget_max_xy: f32,
    retarget_max_z: f32,
    stall_tol: f32,
    stall_limit: f32,
    overrun_limit: f32,
    ignore_z_arrive: bool,
    air_dive: bool,
    ground_dash: bool,
}

impl Default for FinisherApproach {
    fn default() -> Self {
        Self {
            phase: ApproachPhase::Idle,
            start: Vec3::ZERO,
            last: Vec3::ZERO,
            goal: Vec3::ZERO,
            elapsed: 0.0,
            blocked: 0.0,
            duration: 0.0,
            max_speed: 20.0,
            min_down_vel: -1.0,
            max_up_vel: 1.0,
            arrive_tol: 0.15,
            z_arrive_tol: 0.20,
            retarget_max_xy: 2.2,
            retarget_max_z: 1.0,
            stall_tol: 0.27,
            stall_limit: 0.20,
            overrun_limit: 0.37,
            ignore_z_arrive: false,
            air_dive: false,
            ground_dash: false,
        }
    }
}

impl FinisherApproach {
    pub fn begin(&mut self, from: Vec3, to: Vec3) -> bool {
        if self.phase == ApproachPhase::Moving || !from.finite() || !to.finite() {
            return false;
        }
        let offset = to.sub(from);
        let range = offset.x.hypot(offset.y);
        if !(range >= 0.43 && range <= 9.1 && offset.z.abs() <= range * 0.7) {
            return false;
        }
        self.ground_dash = false;
        self.start = from;
        self.last = from;
        self.goal = to;
        self.elapsed = 0.0;
        self.blocked = 0.0;
        self.duration = (range / 9.0).clamp(0.18, 0.45);
        self.max_speed = 14.0;
        self.min_down_vel = -1.0;
        self.max_up_vel = 1.0;
        self.arrive_tol = 0.035;
        self.air_dive = false;
        self.z_arrive_tol = 0.20;
        self.retarget_max_xy = 2.2;
        self.retarget_max_z = 1.0;
        self.stall_tol = 0.24;
        self.stall_limit = 0.20;
        self.overrun_limit = 0.37;
        self.ignore_z_arrive = false;
        self.phase = ApproachPhase::Moving;
        true
    }

    /// Mode 9 (`finisher_approach.hpp:41-47`): horizontal leg-driven Ground Dash / Charged Leap.
    pub fn begin_ground_dash(&mut self, from: Vec3, to: Vec3) -> bool {
        if !self.begin(from, to) {
            return false;
        }
        self.duration = (0.14 + to.sub(from).len() * 0.062).clamp(0.22, 0.41);
        self.ground_dash = true;
        self.max_speed = 15.0;
        true
    }

    pub fn begin_air_dive(&mut self, from: Vec3, to: Vec3) -> bool {
        if self.phase == ApproachPhase::Moving || !from.finite() || !to.finite() {
            return false;
        }
        let offset = to.sub(from);
        let range_xy = offset.x.hypot(offset.y);
        let dist3d = offset.len();
        if !(dist3d >= 0.90 && range_xy <= 13.0 && offset.z <= 1.50 && offset.z >= -20.0) {
            return false;
        }
        self.start = from;
        self.last = from;
        self.goal = to;
        self.elapsed = 0.0;
        self.blocked = 0.0;
        self.ground_dash = false;
        self.duration = (dist3d / 16.5).clamp(0.16, 0.72);
        self.max_speed = 24.0;
        self.min_down_vel = -24.0;
        self.max_up_vel = 3.5;
        self.arrive_tol = 0.22;
        self.air_dive = true;
        self.z_arrive_tol = 0.45;
        self.retarget_max_xy = 3.2;
        self.retarget_max_z = 2.0;
        self.stall_tol = 0.28;
        self.stall_limit = 0.20;
        self.overrun_limit = 0.45;
        self.ignore_z_arrive = false;
        self.phase = ApproachPhase::Moving;
        true
    }

    pub fn retarget(&mut self, to: Vec3) -> bool {
        if self.phase != ApproachPhase::Moving || !to.finite() {
            return false;
        }
        let shift = to.sub(self.goal);
        if shift.x.hypot(shift.y) > self.retarget_max_xy || shift.z.abs() > self.retarget_max_z {
            return false;
        }
        self.goal = to;
        true
    }

    pub fn dash_progress(&self) -> f32 {
        if self.ground_dash && self.duration > 0.0 {
            (self.elapsed / self.duration).min(1.0)
        } else {
            0.0
        }
    }

    pub fn tick(&mut self, position: Vec3, dt: f32) -> Option<Vec3> {
        if self.phase != ApproachPhase::Moving {
            return None;
        }
        if !position.finite() || !(0.001..=0.1).contains(&dt) {
            self.phase = ApproachPhase::Blocked;
            return None;
        }
        let offset = self.goal.sub(position);
        let remaining = offset.x.hypot(offset.y);
        let z_ok = self.ignore_z_arrive || offset.z.abs() <= self.z_arrive_tol;
        if remaining <= self.arrive_tol && z_ok && self.elapsed >= self.duration {
            self.phase = ApproachPhase::Arrived;
            return if self.air_dive { None } else { Some(Vec3::ZERO) };
        }
        self.blocked = if position.sub(self.last).len() < 0.006 && remaining > self.stall_tol {
            self.blocked + dt
        } else {
            0.0
        };
        if self.elapsed > self.duration + self.overrun_limit || self.blocked > self.stall_limit {
            self.phase = ApproachPhase::Blocked;
            return None;
        }
        self.last = position;
        self.elapsed += dt;
        let progress = (self.elapsed / self.duration).min(1.0);
        let blend = if self.ground_dash {
            progress * progress * (6.0 + progress * (-8.0 + 3.0 * progress))
        } else {
            progress * progress * progress * (10.0 + progress * (-15.0 + 6.0 * progress))
        };
        let next = self.start.add(self.goal.sub(self.start).mul(blend));
        let mut velocity = next.sub(position).mul(1.0 / dt).limit(self.max_speed);
        if !self.air_dive {
            let planar = velocity.x.hypot(velocity.y);
            let cap = (remaining / dt).min((2.0 * if self.ground_dash { 65.0 } else { 30.0 } * remaining).sqrt());
            if planar > cap && planar > 1e-6 {
                velocity.x *= cap / planar;
                velocity.y *= cap / planar;
            }
        }
        velocity.z = velocity.z.clamp(self.min_down_vel, self.max_up_vel);
        Some(velocity)
    }
}

// ---------------------------------------------------------------------------
// `WallPin` (`climb_ik.hpp:208-248`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct WallPin {
    pub rotation: Quat,
    pub offset: Vec3,
    pub correction: Vec3,
    pub original: Quat,
    pub reach: Vec3,
    pub axis: Vec3,
    pub turn: Quat,
}

impl WallPin {
    pub fn new(q: Quat, delta: Vec3, blade: Vec3) -> Self {
        Self {
            rotation: q,
            offset: delta,
            correction: Vec3::ZERO,
            original: q,
            reach: delta,
            axis: blade,
            turn: [0.0, 0.0, 0.0, 1.0],
        }
    }

    #[inline]
    pub fn free_tip(&self, raw_wrist: Vec3) -> Vec3 {
        raw_wrist.add(self.reach)
    }

    pub fn steer(&mut self, normal: Vec3, speed: f32, weight: f32, dt: f32, to_grip: Vec3) {
        let mut goal = [0.0f32, 0.0, 0.0, 1.0];
        let span = to_grip.len();
        let fixed = span > 0.08 && span < 1.6;
        if (fixed || weight > 0.0) && self.axis.len() > 0.05 {
            let across = if fixed {
                to_grip.on_plane(normal).mul(0.82 / span).limit(0.62)
            } else {
                Vec3::ZERO
            };
            let tangent = Vec3::UP.cross(wall_heading(normal));
            let target = normal
                .mul(-1.0)
                .add(across.mul(1.0 - weight))
                .sub(tangent.mul((speed * 0.035).clamp(-0.21, 0.21) * weight));
            let q = turn_between(self.axis, target);
            let half = q[3].clamp(0.0, 1.0).acos();
            if half > 0.0001 {
                let limited = half.min(0.15) * if fixed { 1.0 } else { weight };
                let scale = limited.sin() / half.sin();
                goal = [q[0] * scale, q[1] * scale, q[2] * scale, limited.cos()];
            }
            let drift = self.correction.on_plane(normal);
            self.correction = self.correction.sub(drift.mul((dt * 18.0 * weight).min(1.0)));
        }
        self.turn = smooth_rotation(self.turn, goal, dt, 0.16);
        self.rotation = qmul(self.turn, self.original);
        self.offset = qrot(self.turn, self.reach);
    }
}

// ---------------------------------------------------------------------------
// Foot placement, `WallStride`, `Footwork` & `climb_ik::solve/tuck/dashStep`
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct FootTarget {
    pub ankle: Vec3,
    pub sole_normal: Vec3,
    pub toe: Vec3,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FootPlacement {
    pub hip: Vec3,
    pub reach: f32,
    pub candidate: Option<FootTarget>,
}

#[derive(Clone, Copy, Debug)]
struct LegPose {
    knee: Vec3,
    ankle: Vec3,
    sole_normal: Vec3,
    toe: Vec3,
}

#[inline]
pub fn foot_lead(movement: Vec3, normal: Vec3) -> Vec3 {
    movement.on_plane(normal).mul(0.17).limit(0.36)
}

pub fn find_foot_target(
    hip: Vec3,
    preferred: Vec3,
    wall_normal: Vec3,
    reach: f32,
    probes: &[Surface],
    prior: Option<FootTarget>,
) -> Option<FootTarget> {
    if !hip.finite()
        || !preferred.finite()
        || !(Surface { point: Vec3::ZERO, normal: wall_normal }).valid()
        || wall_normal.z.abs() > 0.36
        || !(reach > 0.25 && reach <= 1.5)
    {
        return None;
    }
    let mut best: Option<FootTarget> = None;
    let mut best_cost = 1.0e6f32;
    for &surface in probes {
        if !surface.valid() || surface.normal.z < -0.10 {
            continue;
        }
        let alignment = surface.normal.dot(wall_normal);
        let clearance = if alignment < 0.20 && surface.normal.z < 0.55 { 0.08 } else { 0.025 };
        if alignment < -0.15 || hip.sub(surface.point).dot(surface.normal) < clearance {
            continue;
        }
        let ledge = surface.normal.z > 0.55;
        let ankle = surface
            .point
            .add(surface.normal.mul(if ledge { 0.064 } else { 0.105 }))
            .add(Vec3::UP.mul(if ledge { 0.0 } else { 0.035 }));
        let distance = hip.sub(ankle).len();
        if distance > reach || distance < reach * 0.72 || ankle.z > hip.z - 0.17 {
            continue;
        }
        let lean = if ledge {
            surface.normal
        } else {
            surface.normal.mul(0.72).add(Vec3::UP.mul(0.69))
        };
        let sole_normal = lean.mul(1.0 / lean.len().max(1e-5));
        let toe = wall_normal.mul(-1.0).on_plane(sole_normal);
        let toe_len = toe.len();
        if toe_len < 0.1 {
            continue;
        }
        let cost = preferred.sub(ankle).len()
            + (1.0 - alignment.max(surface.normal.z)) * 0.03
            + prior.map_or(0.0, |p| p.ankle.sub(ankle).len().min(0.18) * 0.45);
        if cost < best_cost {
            best_cost = cost;
            best = Some(FootTarget { ankle, sole_normal, toe: toe.mul(1.0 / toe_len) });
        }
    }
    best
}

fn fit_leg(
    hip: Vec3,
    knee_hint: Vec3,
    target: FootTarget,
    thigh_len: f32,
    shin_len: f32,
    running: bool,
) -> Option<LegPose> {
    if !hip.finite()
        || !knee_hint.finite()
        || !target.ankle.finite()
        || !target.toe.finite()
        || !(Surface { point: Vec3::ZERO, normal: target.sole_normal }).valid()
        || !thigh_len.is_finite()
        || !shin_len.is_finite()
        || thigh_len < 0.15
        || shin_len < 0.15
    {
        return None;
    }
    let reach = target.ankle.sub(hip);
    let distance = reach.len();
    let total = thigh_len + shin_len;
    if distance < total * if running { 0.55 } else { 0.70 } || distance > total - 0.005 {
        return None;
    }
    let direction = reach.mul(1.0 / distance);
    let mut pole = knee_hint.sub(hip).on_plane(direction);
    if pole.len() < 0.015 {
        pole = target.sole_normal.on_plane(direction);
    }
    let pole_len = pole.len();
    if pole_len < 0.015 {
        return None;
    }
    let mid = (thigh_len * thigh_len - shin_len * shin_len + distance * distance) / (2.0 * distance);
    let bend = (thigh_len * thigh_len - mid * mid).max(0.0).sqrt();
    let knee = hip.add(direction.mul(mid)).add(pole.mul(bend / pole_len));
    Some(LegPose { knee, ankle: target.ankle, sole_normal: target.sole_normal, toe: target.toe })
}

fn wall_foot_pose(hip: Vec3, reach: f32, wall: Surface, mut target: FootTarget) -> Option<FootTarget> {
    if !hip.finite() || !(reach > 0.35) || !wall.valid() || !wall.is_wall() {
        return None;
    }
    let delta = target.ankle.sub(hip);
    let distance = delta.len();
    if !distance.is_finite() {
        return None;
    }
    if distance >= reach * 0.72 && distance <= reach - 0.011 && delta.z < -0.13 {
        return Some(target);
    }
    let mut lifted = delta.add(wall.normal.mul(0.075));
    lifted.z = lifted.z.min(-0.16);
    let horizontal = lifted.x * lifted.x + lifted.y * lifted.y;
    let minimum = reach * 0.735;
    if lifted.len() < minimum {
        lifted.z = -(minimum * minimum - horizontal).max(0.0).sqrt();
    }
    target.ankle = hip.add(lifted.limit(reach - 0.012));
    Some(target)
}

fn loose_wall_foot(hip: Vec3, reach: f32, wall: Surface) -> FootTarget {
    let normal = wall.normal;
    let toe = Vec3::UP.on_plane(normal);
    let approach = (wall.point.sub(hip).dot(normal) + 0.105).clamp(-reach * 0.59, -0.04);
    let delta = normal.mul(approach).sub(toe.mul(reach * 0.68));
    let lean = normal.mul(0.72).add(Vec3::UP.mul(0.69));
    FootTarget {
        ankle: hip.add(delta),
        sole_normal: lean.mul(1.0 / lean.len().max(1e-5)),
        toe: toe.mul(1.0 / toe.len().max(1e-5)),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct WallStride {
    planted: [Option<FootTarget>; 2],
    last: Option<Vec3>,
    heading: Vec3,
    phase: f32,
}

impl WallStride {
    fn run(
        &mut self,
        feet: &[FootPlacement; 2],
        face: Surface,
        signed_speed: f32,
        centre: Vec3,
        facing: Vec3,
    ) -> [Option<FootTarget>; 2] {
        let mut output = [None; 2];
        if !face.valid() || !face.is_wall() || !centre.finite() || !signed_speed.is_finite() || signed_speed.abs() < 0.15 {
            *self = Self::default();
            return output;
        }
        let forward = Vec3::UP.cross(wall_heading(face.normal)).mul(1.0f32.copysign(signed_speed));
        let pace = signed_speed.abs();
        let cycle = (0.86 + 0.34 * pace).clamp(1.10, 3.10);
        let support = (0.68 / cycle).min(0.455);
        let half = 0.5 * support * cycle;
        match self.last {
            Some(last) if self.heading.dot(forward) >= 0.80 && centre.sub(last).len() <= 0.50 => {
                let distance = centre.sub(last).dot(forward).max(0.0);
                self.phase = (self.phase + distance / cycle) % 1.0;
            }
            _ => {
                self.planted = [None; 2];
                self.phase = 0.0;
            }
        }
        self.heading = forward;
        self.last = Some(centre);
        for side in 0..2 {
            let foot = &feet[side];
            let reach = foot.reach;
            if !(reach > 0.35 && reach < 1.5) || !foot.hip.finite() {
                self.planted[side] = None;
                continue;
            }
            let t = (self.phase + if side == 0 { 0.0 } else { 0.5 }) % 1.0;
            let contact = t < support;
            if !contact || foot.candidate.is_none() {
                self.planted[side] = None;
            }
            if let Some(pl) = self.planted[side] {
                let offset = pl.ankle.sub(foot.hip);
                if offset.len() <= reach - 0.012 && offset.len() >= 0.565 * reach && offset.z < -0.10 {
                    output[side] = Some(pl);
                    continue;
                }
                self.planted[side] = None;
            }
            let u = ((t - support) / (1.0 - support)).clamp(0.0, 1.0);
            let arc = (u * core::f32::consts::PI).sin();
            let lift = arc * arc;
            let progress = u * u * (3.0 - 2.0 * u);
            let stride = half - t * cycle + cycle * progress;
            let normal = face.normal;
            let vertical = Vec3::UP.on_plane(normal);
            let up = vertical.mul(1.0 / vertical.len().max(1e-5));
            let clearance = foot.hip.sub(face.point).dot(normal) - 0.105;
            let mut depth = clearance;
            let mut probed = false;
            if let Some(cand) = foot.candidate {
                let d = foot.hip.sub(cand.ankle).dot(normal);
                probed = cand.ankle.finite()
                    && (d - clearance).abs() < 0.10
                    && d > 0.0
                    && d < 0.83 * reach
                    && (cand.ankle.sub(foot.hip).dot(forward) - stride).abs() < 0.52;
                if probed {
                    depth = d;
                }
            }
            depth = depth.clamp(0.04, reach * 0.80);
            let frontal = ((-facing.dot(normal) - 0.08) / 0.92).clamp(0.0, 1.0);
            depth = (depth - 0.070 * frontal).max(0.025);
            let radius = reach * (0.781 + 0.091 * frontal);
            let drop = (radius * radius - depth * depth).max(0.10 * reach * reach).sqrt();
            let stretch = stride.clamp(-0.51 * reach, 0.51 * reach);
            let mut delta = forward
                .mul(stretch)
                .sub(normal.mul(depth - lift * reach * 0.14))
                .sub(up.mul(drop - lift * reach * 0.108));
            let min_leg = reach * 0.57;
            if delta.len() < min_leg && delta.len() > 1e-5 {
                delta = delta.mul(min_leg / delta.len());
            }
            delta = delta.limit(reach - 0.014);
            let lean = normal.mul(0.72).add(Vec3::UP.mul(0.69));
            let sole = lean.mul(1.0 / lean.len().max(1e-5));
            let toe_raw = forward
                .mul(1.0 - 0.50 * frontal)
                .add(up.mul(0.18 * lift))
                .sub(normal.mul(frontal))
                .on_plane(sole);
            let target = FootTarget {
                ankle: foot.hip.add(delta),
                sole_normal: sole,
                toe: toe_raw.mul(1.0 / toe_raw.len().max(1e-5)),
            };
            if contact && probed && (target.ankle.sub(foot.hip).dot(normal) + depth).abs() < 0.01 {
                self.planted[side] = Some(target);
            }
            output[side] = Some(target);
        }
        output
    }
}

#[derive(Clone, Copy, Debug)]
struct FootSwing {
    side: usize,
    progress: f32,
    from: FootTarget,
    to: FootTarget,
    normal: Vec3,
}

#[derive(Clone, Copy, Debug, Default)]
struct Footwork {
    stance: [Option<FootTarget>; 2],
    hip_at_contact: [Vec3; 2],
    swing: Option<FootSwing>,
    next: usize,
}

impl Footwork {
    fn walk(
        &mut self,
        dt: f32,
        feet: &[FootPlacement; 2],
        wall_normal: Vec3,
        movement: Vec3,
    ) -> [Option<FootTarget>; 2] {
        let pace = movement.on_plane(wall_normal).len();
        let duration = (0.26 - pace * 0.048).clamp(0.13, 0.26);
        for side in 0..2 {
            if self.stance[side].is_none() {
                if let Some(cand) = feet[side].candidate {
                    self.stance[side] = Some(cand);
                    self.hip_at_contact[side] = feet[side].hip;
                }
            }
        }
        let mut output = self.stance;
        if self.swing.is_none() {
            for side in [self.next, 1 - self.next] {
                let foot = &feet[side];
                let (Some(st), Some(cand)) = (self.stance[side], foot.candidate) else { continue };
                let on_wall = foot.hip.sub(self.hip_at_contact[side]).on_plane(wall_normal);
                let change = cand.ankle.sub(st.ankle).on_plane(wall_normal);
                let future_hip = foot.hip.add(movement.mul(duration * 0.75));
                let stretching = future_hip.sub(st.ankle).len() > foot.reach * 0.88;
                let advance = if stretching { 0.15 } else { 0.23 };
                if change.len() >= advance
                    && (on_wall.len() >= 0.20 || stretching)
                    && on_wall.add(movement.mul(0.06)).dot(change) > 0.0
                {
                    self.swing = Some(FootSwing { side, progress: 0.0, from: st, to: cand, normal: wall_normal });
                    break;
                }
            }
        }
        if let Some(mut step) = self.swing {
            let side = step.side;
            let foot = &feet[side];
            let future_hip = foot.hip.add(movement.mul(duration * (1.0 - step.progress)));
            if let Some(cand) = foot.candidate {
                if pace > 0.3
                    && future_hip.sub(step.to.ankle).len() > foot.reach * 0.95
                    && future_hip.sub(cand.ankle).len() < future_hip.sub(step.to.ankle).len()
                {
                    step.to = cand;
                }
            }
            step.progress = (step.progress + dt / duration).clamp(0.0, 1.0);
            let t = step.progress;
            let blend = t * t * (3.0 - 2.0 * t);
            let arc = (t * core::f32::consts::PI).sin();
            let mut moving = step.to;
            moving.ankle = step
                .from
                .ankle
                .add(step.to.ankle.sub(step.from.ankle).mul(blend))
                .add(step.normal.mul(0.15).add(Vec3::UP.mul(0.082)).mul(arc));
            let turn = |from: Vec3, to: Vec3, w: f32| {
                let d = from.add(to.sub(from).mul(w));
                let m = d.len();
                if m > 0.10 { d.mul(1.0 / m) } else { to }
            };
            moving.sole_normal = turn(step.from.sole_normal, step.to.sole_normal, blend);
            moving.toe = turn(step.from.toe, step.to.toe, blend);
            output[side] = Some(moving);
            if t >= 1.0 {
                self.stance[side] = Some(step.to);
                self.hip_at_contact[side] = feet[side].hip;
                self.swing = None;
                self.next = 1 - side;
            } else {
                self.swing = Some(step);
            }
        }
        output
    }
}

#[derive(Clone, Copy, Debug)]
struct Leg {
    hip: Vec3,
    knee: Vec3,
    ankle: Vec3,
    heel: Vec3,
    toe: Vec3,
}

impl Leg {
    #[inline]
    fn reach(&self) -> f32 {
        self.hip.sub(self.knee).len() + self.knee.sub(self.ankle).len()
    }
}

fn solve_leg(
    leg: &Leg,
    target: FootTarget,
    parent: Quat,
    thigh: Quat,
    foot: Quat,
    side: usize,
    running: bool,
) -> Option<[Quat; 3]> {
    let thigh_len = leg.knee.sub(leg.hip).len();
    let shin_len = leg.ankle.sub(leg.knee).len();
    let right = qrot(parent, Vec3::new(0.0, 0.0, 1.0));
    let forward = qrot(parent, Vec3::new(-0.245, -0.970, 0.0));
    let mut pole = forward.add(right.mul(if side == 0 { -0.18 } else { 0.18 }));
    if running {
        pole = pole.add(target.toe.mul(0.32));
    }
    let fitted = fit_leg(leg.hip, leg.hip.add(pole), target, thigh_len, shin_len, running)?;
    let upper = fitted.knee.sub(leg.hip).mul(1.0 / thigh_len);
    let lower = fitted.ankle.sub(fitted.knee).mul(1.0 / shin_len);
    let plane = upper.cross(lower);
    let bend = plane.len();
    if bend < 0.015 {
        return None;
    }
    let hinge = plane.mul(1.0 / bend);
    if hinge.dot(right) > -0.35 {
        return None;
    }
    let flexion = bend.atan2(upper.dot(lower));
    if flexion > if running { 2.00 } else { 1.56 } {
        return None;
    }
    let sign = if side == 0 { 1.0 } else { -1.0 };
    let aim_upper = turn_between(qrot(thigh, Vec3::new(sign, 0.0, 0.0)), upper);
    let aimed = qmul(aim_upper, thigh);
    let twist = turn_between(qrot(aimed, Vec3::new(0.0, 0.0, -1.0)), hinge);
    let hip_rot = qmul(twist, aimed);
    let knee_local = [0.0, 0.0, -(flexion * 0.5).sin(), (flexion * 0.5).cos()];
    let knee_rot = qmul(hip_rot, knee_local);

    let stock_toe = leg.toe.sub(leg.heel);
    let stock_normal = leg
        .ankle
        .sub(leg.toe.add(leg.heel).mul(0.5))
        .on_plane(stock_toe.mul(1.0 / stock_toe.len().max(0.001)));
    let sole_turn = turn_between(stock_normal, fitted.sole_normal);
    let toe_turn = turn_between(qrot(sole_turn, stock_toe), fitted.toe);
    let aim_foot = qmul(toe_turn, qmul(sole_turn, foot));

    const ANKLE_NEUTRAL: Quat = [0.0, 0.0, -0.2881, 0.9576];
    let aim_local = qmul(qinv(knee_rot), aim_foot);
    let mut delta = qmul(aim_local, qinv(ANKLE_NEUTRAL));
    if delta[3] < 0.0 {
        delta = [-delta[0], -delta[1], -delta[2], -delta[3]];
    }
    let sine = delta[0].hypot(delta[1]).hypot(delta[2]);
    let mut ankle = ANKLE_NEUTRAL;
    if sine > 1e-5 {
        let scale = 2.0 * sine.atan2(delta[3]) / sine;
        let angles = Vec3::new(
            (delta[0] * scale).clamp(-0.25, 0.25),
            (delta[1] * scale).clamp(-0.22, 0.22),
            (delta[2] * scale).clamp(-0.63, 0.63),
        );
        let angle = angles.len();
        if angle > 1e-5 {
            let axis = angles.mul((angle * 0.5).sin() / angle);
            let bounded = [axis.x, axis.y, axis.z, (angle * 0.5).cos()];
            ankle = qmul(bounded, ANKLE_NEUTRAL);
        }
    }
    Some([qmul(qinv(parent), hip_rot), knee_local, ankle])
}

#[inline]
pub fn tuck_weight(vertical: f32, elapsed: f32) -> f32 {
    if !(vertical > 0.0) || !vertical.is_finite() || !elapsed.is_finite() {
        return 0.0;
    }
    let u = elapsed / (vertical / BACKFLIP_GRAVITY + BACKFLIP_CARRY);
    let ease = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    ease(u / 0.34) * ease((1.0 - u) / 0.32)
}

fn solve_tuck(leg: &Leg, parent: Quat, thigh: Quat, foot: Quat, side: usize) -> Option<[Quat; 3]> {
    let forward = qrot(parent, Vec3::new(-0.245, -0.970, 0.0));
    let up = qrot(parent, Vec3::new(0.0, 0.0, 1.0)).cross(forward);
    let target = FootTarget {
        ankle: leg.hip.add(forward.mul(0.63).sub(up.mul(0.395)).mul(leg.reach())),
        sole_normal: up,
        toe: forward,
    };
    solve_leg(leg, target, parent, thigh, foot, side, false)
}

/// Exact `climb_ik.hpp:485-495`: swing the leading knee through, extend the trailing leg, then lift its heel.
fn solve_dash_step(
    leg: &Leg,
    parent: Quat,
    thigh: Quat,
    foot: Quat,
    side: usize,
    lead: usize,
    phase: f32,
) -> Option<[Quat; 3]> {
    let forward = qrot(parent, Vec3::new(-0.245, -0.970, 0.0));
    let up = qrot(parent, Vec3::new(0.0, 0.0, 1.0)).cross(forward);
    let wave = |t: f32| (core::f32::consts::PI * t.clamp(0.0, 1.0)).sin();
    let lift = if side == lead { wave(phase / 0.82) } else { wave((phase - 0.34) / 0.66) };
    let stride = if side == lead {
        0.40 * wave(phase * 0.84)
    } else {
        -0.33 * wave(phase * 1.1 + 0.10)
    };
    let drop = (0.96 * 0.96 - stride * stride).max(0.0).sqrt() - 0.25 * lift;
    let ankle = leg.hip.add(forward.mul(stride).sub(up.mul(drop)).mul(leg.reach()));
    solve_leg(leg, FootTarget { ankle, sole_normal: up, toe: forward }, parent, thigh, foot, side, true)
}

// ---------------------------------------------------------------------------
// Unified Runtime State (1-to-1 with `climb_bridge.cpp` statics)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct FootState {
    hip: Vec3,
    reach: f32,
    target: Option<FootTarget>,
    visible: Option<FootTarget>,
    filtered: Option<[Quat; 3]>,
    target_time: u64,
    last_fit: u64,
    weight: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ControllerSnapshot {
    pub position: Vec3,
    pub velocity: Vec3,
    pub time_ms: u64,
    pub valid: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ClimbStepOutput {
    pub motion: Motion,
    pub mount_event: MountEvent,
    pub mantle_active: bool,
    pub controller_pos: Vec3,
    pub controller_vel: Vec3,
    pub controller_valid: bool,
    pub foot_hips: [Option<(Vec3, f32)>; 2],
}

struct Runtime {
    frame_time: u64,
    leg_time: u64,
    last_wall_feet: u64,
    ledge_rise_time: u64,
    climber: Climber,
    mantle: LedgeMount,
    motion: Motion,
    launch: Option<Vec3>,
    launch_wall: Option<Vec3>,
    launch_start: Vec3,
    launch_time: u64,
    launch_backflip: bool,
    launch_run: bool,
    pins: [Option<WallPin>; 2],
    feet: [FootState; 2],
    footwork: Footwork,
    stride: WallStride,
    run_blend: f32,
    run_facing: Vec3,
    controller: ControllerSnapshot,
    approach: FinisherApproach,
    approach_time: u64,
    approach_clock: Option<Instant>,
    dash_lead: usize,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            frame_time: 0,
            leg_time: 0,
            last_wall_feet: 0,
            ledge_rise_time: 0,
            climber: Climber::default(),
            mantle: LedgeMount::default(),
            motion: Motion::default(),
            launch: None,
            launch_wall: None,
            launch_start: Vec3::ZERO,
            launch_time: 0,
            launch_backflip: false,
            launch_run: false,
            pins: [None; 2],
            feet: [FootState::default(); 2],
            footwork: Footwork::default(),
            stride: WallStride::default(),
            run_blend: 0.0,
            run_facing: Vec3::ZERO,
            controller: ControllerSnapshot::default(),
            approach: FinisherApproach::default(),
            approach_time: 0,
            approach_clock: None,
            dash_lead: 1,
        }
    }
}

static RUNTIME: Mutex<Runtime> = Mutex::new(Runtime {
    frame_time: 0,
    leg_time: 0,
    last_wall_feet: 0,
    ledge_rise_time: 0,
    climber: Climber {
        run: WallRun {
            speed: 0.0, weight: 0.0, direction: Vec3::ZERO, incoming: 0.0, window: 0.0, coast: 0.0,
            stalled: 0.0, elapsed: 0.0, rest: 0.0, steering: false, blocked: false, was_sliding: false,
            last_position: None,
        },
        hands: [
            HoldHand {
                anchor: None, released: false, sliding: false, slide_button: false, lost: false,
                approach: Vec3::ZERO,
                momentum: GripMomentum { samples: [GripSample { velocity: Vec3::ZERO, dt: 0.0 }; 40], next: 0, used: 0 },
                flip: GripMomentum { samples: [GripSample { velocity: Vec3::ZERO, dt: 0.0 }; 40], next: 0, used: 0 },
                arm_time: 0.0, approach_time: 0.0, slide_speed: 0.0, surface_gap: 0.0, slide_rearm_cooldown: 0.0,
                pull_lag: 0.0, jump_lockout: 0.0,
            },
            HoldHand {
                anchor: None, released: false, sliding: false, slide_button: false, lost: false,
                approach: Vec3::ZERO,
                momentum: GripMomentum { samples: [GripSample { velocity: Vec3::ZERO, dt: 0.0 }; 40], next: 0, used: 0 },
                flip: GripMomentum { samples: [GripSample { velocity: Vec3::ZERO, dt: 0.0 }; 40], next: 0, used: 0 },
                arm_time: 0.0, approach_time: 0.0, slide_speed: 0.0, surface_gap: 0.0, slide_rearm_cooldown: 0.0,
                pull_lag: 0.0, jump_lockout: 0.0,
            },
        ],
        recent_release: Vec3::ZERO,
        recent_release_wall: None,
        recent_release_life: 0.0,
        recent_flip: Vec3::ZERO,
        recent_flip_wall: Vec3::ZERO,
        recent_flip_life: 0.0,
        dual_wall_life: 0.0,
    },
    mantle: LedgeMount {
        stage: MountStage::Idle,
        start: Vec3::ZERO, last: Vec3::ZERO, goal: Vec3::ZERO,
        elapsed: 0.0, stalled: 0.0, lip: 0.0, notification: MountEvent::None,
    },
    motion: Motion {
        actions: [Action::None; 2],
        anchors: [None; 2],
        body_velocity: None,
        launch: None,
        launch_wall: None,
        slide_speed: 0.0,
        sliding: [false; 2],
        losses: [Loss::None; 2],
        backflip: false,
        wall_speed: 0.0,
        run_weight: 0.0,
        scrape: Vec3::ZERO,
        running_catch: false,
        run_release: false,
        wall_jump: false,
    },
    launch: None,
    launch_wall: None,
    launch_start: Vec3::ZERO,
    launch_time: 0,
    launch_backflip: false,
    launch_run: false,
    pins: [None; 2],
    feet: [
        FootState { hip: Vec3::ZERO, reach: 0.0, target: None, visible: None, filtered: None, target_time: 0, last_fit: 0, weight: 0.0 },
        FootState { hip: Vec3::ZERO, reach: 0.0, target: None, visible: None, filtered: None, target_time: 0, last_fit: 0, weight: 0.0 },
    ],
    footwork: Footwork { stance: [None; 2], hip_at_contact: [Vec3::ZERO; 2], swing: None, next: 0 },
    stride: WallStride { planted: [None; 2], last: None, heading: Vec3::ZERO, phase: 0.0 },
    run_blend: 0.0,
    run_facing: Vec3::ZERO,
    controller: ControllerSnapshot { position: Vec3::ZERO, velocity: Vec3::ZERO, time_ms: 0, valid: false },
    approach: FinisherApproach {
        phase: ApproachPhase::Idle,
        start: Vec3::ZERO, last: Vec3::ZERO, goal: Vec3::ZERO,
        elapsed: 0.0, blocked: 0.0, duration: 0.0, max_speed: 20.0, min_down_vel: -1.0, max_up_vel: 1.0,
        arrive_tol: 0.15, z_arrive_tol: 0.20, retarget_max_xy: 2.2, retarget_max_z: 1.0,
        stall_tol: 0.27, stall_limit: 0.20, overrun_limit: 0.37,
        ignore_z_arrive: false, air_dive: false, ground_dash: false,
    },
    approach_time: 0,
    approach_clock: None,
    dash_lead: 1,
});

/// Reset all climb / mantle / launch / approach / leg-IK state (on player swap / scene change / disable).
pub fn reset_all() {
    if let Ok(mut rt) = RUNTIME.lock() {
        let ctrl = rt.controller;
        *rt = Runtime::default();
        rt.controller = ctrl;
    }
    blade_pose::clear_wall_pin(0);
    blade_pose::clear_wall_pin(1);
}

/// Read the latest live CCT capsule snapshot recorded by `roomscale_move.rs`.
pub fn controller_state() -> ControllerSnapshot {
    let Ok(rt) = RUNTIME.lock() else { return ControllerSnapshot::default() };
    rt.controller
}

/// True while CCT traversal owns player movement (used by `physhands` to suppress wall bounce pushback).
pub fn is_cct_owned() -> bool {
    let now = unsafe { now_ms() };
    let Ok(rt) = RUNTIME.try_lock() else { return false };
    if rt.approach.phase == ApproachPhase::Moving && now.saturating_sub(rt.approach_time) <= COMMAND_LIFE_MS {
        return true;
    }
    if now.saturating_sub(rt.frame_time) <= COMMAND_LIFE_MS {
        if rt.mantle.active() || rt.motion.body_velocity.is_some() || rt.launch.is_some() {
            return true;
        }
    }
    false
}

/// Called directly inside `cvr_roomscale_move` on every player CCT tick (`climb_bridge.cpp:132-246`).
/// Returns `Some((displacement, effective_dt))` when Blade Protocol owns the capsule step this tick.
pub fn step_cct(
    position: [f32; 3],
    velocity: [f32; 3],
    native_disp: [f32; 3],
    dt: f32,
) -> Option<([f32; 3], f32)> {
    let pos = Vec3::from_arr(position);
    let vel = Vec3::from_arr(velocity);
    if !pos.finite() || !vel.finite() || !(dt > 0.0 && dt <= 0.10) {
        return None;
    }
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return None };
    rt.controller = ControllerSnapshot { position: pos, velocity: vel, time_ms: now, valid: true };

    let mut step_seconds = dt;
    let mut velocity_cmd: Option<Vec3> = None;

    // 1. AirDive / FinisherApproach (uses real wall-clock dt so time dilation never spikes speed!)
    if rt.approach.phase == ApproachPhase::Moving && now.saturating_sub(rt.approach_time) <= COMMAND_LIFE_MS {
        let clock = Instant::now();
        let real = rt
            .approach_clock
            .map_or(0.016, |prev| clock.saturating_duration_since(prev).as_secs_f32());
        rt.approach_clock = Some(clock);
        step_seconds = real.clamp(0.004, 0.05);
        velocity_cmd = rt.approach.tick(pos, step_seconds);
    } else if now.saturating_sub(rt.frame_time) <= COMMAND_LIFE_MS {
        // 2. Cling / Slide / WallRun / LedgeMount
        velocity_cmd = rt.motion.body_velocity;
        if rt.mantle.active() {
            velocity_cmd = rt.mantle.step_move(pos, dt);
        }
        // 3. Ballistic Launch / Backflip / RunRelease + anti-drift wall hug + double-jump preemption
        if velocity_cmd.is_none() {
            if let Some(launch) = rt.launch {
                let flight = now.saturating_sub(rt.launch_time) as f32 * 0.001;
                velocity_cmd = if rt.launch_run {
                    run_release_velocity(launch, flight)
                } else if rt.launch_backflip {
                    backflip_velocity(launch, flight)
                } else {
                    launch_velocity(launch, flight)
                };
                if let Some(cmd) = velocity_cmd {
                    if flight >= 0.04 && dt > 0.001 {
                        let game_vz = native_disp[2] / dt;
                        if game_vz > cmd.z.max(0.0) + 2.2 && game_vz > 3.5 {
                            rt.launch = None;
                            velocity_cmd = None;
                        }
                    }
                }
                if let Some(ref mut cmd) = velocity_cmd {
                    if let Some(normal) = rt.launch_wall {
                        let drift = pos.sub(rt.launch_start).dot(normal);
                        *cmd = cmd.sub(normal.mul(((drift - 0.012) * 11.0).clamp(0.0, 1.5)));
                    }
                } else {
                    rt.launch = None;
                }
            }
        }
    }

    velocity_cmd.map(|v| ([v.x * step_seconds, v.y * step_seconds, v.z * step_seconds], step_seconds))
}

/// Main per-frame step called from `cvr-ffi/src/mechanics/blade_protocol/traversal.rs` (`climb_bridge.cpp:740-874`).
pub fn step_climb(input: &ClimbStepInput) -> ClimbStepOutput {
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return ClimbStepOutput::default() };

    if now.saturating_sub(rt.frame_time) > COMMAND_LIFE_MS {
        let ctrl = rt.controller;
        *rt = Runtime::default();
        rt.controller = ctrl;
    }
    if !input.allowed || !(input.dt > 0.0 && input.dt <= 0.10) {
        let ctrl = rt.controller;
        *rt = Runtime::default();
        rt.controller = ctrl;
        blade_pose::clear_wall_pin(0);
        blade_pose::clear_wall_pin(1);
        return ClimbStepOutput::default();
    }
    rt.frame_time = now;

    if input.grounded && rt.launch_run {
        rt.launch = None;
    }

    let mut free_tips = [Vec3::ZERO; 2];
    for s in 0..2 {
        free_tips[s] = match rt.pins[s] {
            Some(pin) => pin.free_tip(input.hands[s].raw_wrist),
            None => input.hands[s].tip,
        };
    }

    let previous = rt.motion;
    let body_vel = rt.controller.velocity;
    let capsule = rt.controller.valid.then_some(rt.controller.position);
    let next_motion = if rt.mantle.active() {
        Motion::default()
    } else {
        rt.climber.update(
            input.dt,
            true,
            input.grounded,
            body_vel,
            input.slide_cruise,
            input.backflip,
            input.strafe,
            input.forward,
            capsule,
            input.jump_requested,
            &input.hands,
            free_tips,
        )
    };
    rt.motion = next_motion;

    // LedgeMount trigger (exact `climb_bridge.cpp:798-815`)
    if rt.motion.body_velocity.is_none() || rt.motion.slide_speed > 0.0 {
        rt.ledge_rise_time = 0;
    } else if rt.motion.body_velocity.is_some_and(|v| v.z > 0.18) {
        rt.ledge_rise_time = now;
    }
    if let Some((landing, lip_above)) = input.ledge {
        if rt.ledge_rise_time != 0 && now.saturating_sub(rt.ledge_rise_time) <= 270 && rt.controller.valid {
            let ctrl_pos = rt.controller.position;
            let shift = landing.sub(ctrl_pos);
            for side in 0..2 {
                if let Some(anc) = rt.motion.anchors[side] {
                    if anc.is_wall()
                        && shift.dot(Vec3::new(anc.normal.x, anc.normal.y, 0.0)) < -0.30
                        && rt.mantle.begin(ctrl_pos, landing, lip_above)
                    {
                        rt.climber = Climber::default();
                        rt.motion = Motion::default();
                        rt.launch = None;
                        rt.ledge_rise_time = 0;
                        break;
                    }
                }
            }
        }
    }

    // Launch lifecycle (`climb_bridge.cpp:816-835`)
    if rt.motion.body_velocity.is_some() && rt.launch.is_some() {
        rt.launch = None;
    }
    if input.jump_requested
        && rt.motion.body_velocity.is_none()
        && rt.motion.launch.is_none()
        && rt.launch.is_some()
        && now >= rt.launch_time.saturating_add(60)
    {
        rt.launch = None;
    }
    if let Some(launch) = rt.motion.launch {
        rt.launch = Some(launch);
        rt.launch_wall = rt.motion.launch_wall;
        rt.launch_backflip = rt.motion.backflip;
        rt.launch_run = rt.motion.run_release;
        rt.launch_start = rt.controller.position;
        rt.launch_time = now;
    }

    // WallPin update + closed-loop tip correction + steer -> push directly to `blade_pose`!
    let run_weight = rt.motion.run_weight;
    let wall_speed = rt.motion.wall_speed;
    for s in 0..2 {
        let Some(anc) = rt.motion.anchors[s] else {
            rt.pins[s] = None;
            blade_pose::clear_wall_pin(s);
            continue;
        };
        if let Some(ref mut pin) = rt.pins[s] {
            if let Some(prev_anc) = previous.anchors[s] {
                if input.hands[s].tip_valid {
                    let err = prev_anc.point.sub(input.hands[s].tip);
                    if err.finite() && err.len() < 0.24 {
                        let step = err.sub(err.on_plane(anc.normal).mul(run_weight)).mul((input.dt * 9.0).min(1.0));
                        pin.correction = pin.correction.add(step).limit(0.16);
                    }
                }
            }
        } else if let Some(rot) = unit_rot(input.hands[s].wrist_rot) {
            rt.pins[s] = Some(WallPin::new(
                rot,
                input.hands[s].tip.sub(input.hands[s].raw_wrist),
                input.hands[s].tip.sub(input.hands[s].base),
            ));
        }
        if let Some(ref mut pin) = rt.pins[s] {
            pin.steer(
                anc.normal,
                wall_speed,
                run_weight,
                input.dt,
                anc.point.sub(input.hands[s].raw_wrist),
            );
            let wrist_world = anc.point.sub(pin.offset).add(pin.correction);
            blade_pose::set_wall_pin_world(s, wrist_world.to_arr(), pin.rotation, COMMAND_LIFE_MS);
        }
    }

    let foot_hips = if now.saturating_sub(rt.leg_time) <= FOOT_LIFE_MS {
        [
            (rt.feet[0].reach > 0.25).then_some((rt.feet[0].hip, rt.feet[0].reach)),
            (rt.feet[1].reach > 0.25).then_some((rt.feet[1].hip, rt.feet[1].reach)),
        ]
    } else {
        [None, None]
    };

    ClimbStepOutput {
        motion: rt.motion,
        mount_event: rt.mantle.take_event(),
        mantle_active: rt.mantle.active(),
        controller_pos: rt.controller.position,
        controller_vel: rt.controller.velocity,
        controller_valid: rt.controller.valid,
        foot_hips,
    }
}

/// Submit world-space climb foot probes from `traversal.rs` (`climb_bridge.cpp:914-947`).
pub fn submit_foot_probes(preferred: [Vec3; 2], probes: [&[Surface]; 2]) -> bool {
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return false };
    let Some(body_vel) = rt.motion.body_velocity else { return false };
    if now.saturating_sub(rt.leg_time) > FOOT_LIFE_MS || now.saturating_sub(rt.frame_time) > COMMAND_LIFE_MS {
        return false;
    }
    let mut updated = false;
    for side in 0..2 {
        let own = rt.motion.anchors[side].filter(|a| a.is_wall());
        let other = rt.motion.anchors[1 - side].filter(|a| a.is_wall());
        let Some(anchor) = own.or(other) else { continue };
        let lead = foot_lead(body_vel, anchor.normal);
        let hip = rt.feet[side].hip;
        let reach = rt.feet[side].reach;
        let prior = rt.feet[side].target;
        if let Some(target) = find_foot_target(hip.add(lead), preferred[side], anchor.normal, reach - 0.02, probes[side], prior) {
            rt.feet[side].target = Some(target);
            rt.feet[side].target_time = now;
            updated = true;
        }
    }
    updated
}

// ---------------------------------------------------------------------------
// AirDive / FinisherApproach controls
// ---------------------------------------------------------------------------

pub fn begin_ground_dash(from: Vec3, to: Vec3, lead_side: usize) -> bool {
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return false };
    rt.approach = FinisherApproach::default();
    if rt.approach.begin_ground_dash(from, to) {
        rt.approach_time = now;
        rt.approach_clock = Some(Instant::now());
        rt.dash_lead = lead_side.min(1);
        true
    } else {
        false
    }
}

pub fn keep_approach_alive(retarget_to: Option<Vec3>) -> ApproachPhase {
    keep_air_dive_alive(retarget_to)
}

pub fn dash_progress() -> f32 {
    let now = unsafe { now_ms() };
    let Ok(rt) = RUNTIME.lock() else { return 0.0 };
    if rt.approach.phase == ApproachPhase::Moving && now.saturating_sub(rt.approach_time) <= COMMAND_LIFE_MS {
        rt.approach.dash_progress()
    } else {
        0.0
    }
}

pub fn begin_air_dive(from: Vec3, to: Vec3) -> bool {
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return false };
    rt.approach = FinisherApproach::default();
    if rt.approach.begin_air_dive(from, to) {
        rt.approach_time = now;
        rt.approach_clock = Some(Instant::now());
        true
    } else {
        false
    }
}

pub fn keep_air_dive_alive(retarget_to: Option<Vec3>) -> ApproachPhase {
    let now = unsafe { now_ms() };
    let Ok(mut rt) = RUNTIME.lock() else { return ApproachPhase::Idle };
    if rt.approach.phase == ApproachPhase::Moving {
        rt.approach_time = now;
        if let Some(to) = retarget_to {
            rt.approach.retarget(to);
        }
    }
    rt.approach.phase
}

pub fn cancel_air_dive() {
    if let Ok(mut rt) = RUNTIME.lock() {
        rt.approach = FinisherApproach::default();
        rt.approach_clock = None;
    }
}

// ---------------------------------------------------------------------------
// Climb / WallRun / Backflip Leg IK (`climb_bridge.cpp:1063-1243`)
// Called right after `VRIK_ComputeFK(boneBuf, count)` inside `VRIK_SyncShadowUpper`.
// ---------------------------------------------------------------------------

/// Exact 1-to-1 `pco::climb::feet` applied in the VRIK leg shadow pass.
/// Returns `true` when any leg bone local rotation was written (caller re-runs `VRIK_ComputeFK`).
pub unsafe fn apply_feet(buffer: *mut u8, count: i32) -> bool {
    const FIRST_HEEL: i32 = 29;
    const FIRST_TOE: i32 = 43;
    if buffer.is_null() || count <= FIRST_TOE + 1 || (count as usize) > MAX_BONES {
        return false;
    }
    let now = now_ms();
    let Ok(mut rt) = RUNTIME.lock() else { return false };
    let tuck = match rt.launch {
        Some(lv) if rt.launch_backflip && now >= rt.launch_time => {
            tuck_weight(lv.z, now.saturating_sub(rt.launch_time) as f32 * 0.001)
        }
        _ => 0.0,
    };
    let phase = if rt.approach.phase == ApproachPhase::Moving && now.saturating_sub(rt.approach_time) <= COMMAND_LIFE_MS {
        rt.approach.dash_progress()
    } else {
        0.0
    };
    let ramp = (phase / 0.22).min((1.0 - phase) / 0.35).clamp(0.0, 1.0);
    let dash = ramp * ramp * (3.0 - 2.0 * ramp);
    let dash_lead = rt.dash_lead;
    if dash <= 0.0
        && (now.saturating_sub(rt.frame_time) > COMMAND_LIFE_MS
            || (rt.motion.body_velocity.is_none()
                && tuck <= 0.0
                && rt.feet[0].weight <= 0.0
                && rt.feet[1].weight <= 0.0))
    {
        return false;
    }
    let mut bpos = [0.0f32; 3];
    let mut brot = [0.0f32; 4];
    let mut byaw = 0.0f32;
    if !VRIK_ReadCurrentBodyFrame(bpos.as_mut_ptr(), brot.as_mut_ptr(), &mut byaw) {
        return false;
    }
    let Some(frame_rot) = unit_rot(brot) else { return false };
    let frame_org = Vec3::from_arr(bpos);
    if !frame_org.finite() {
        return false;
    }
    let inv_frame = qinv(frame_rot);
    let to_world = |p: Vec3| frame_org.add(qrot(frame_rot, p));
    let to_model_dir = |d: Vec3| qrot(inv_frame, d);
    let to_model = |p: Vec3| to_model_dir(p.sub(frame_org));

    let dt = (now.saturating_sub(rt.leg_time).min(40)) as f32 * 0.001;
    rt.leg_time = now;

    let leg_indices = [
        [g_VRLeftUpLegIdx, g_VRLeftLegIdx, g_VRLeftFootIdx],
        [g_VRRightUpLegIdx, g_VRRightLegIdx, g_VRRightFootIdx],
    ];
    let mut rigs: [Option<([i32; 3], Leg)>; 2] = [None, None];
    let mut placements = [FootPlacement::default(); 2];
    let in_rig = |j: i32| j >= 0 && j < count;

    for side in 0..2 {
        let [thigh, shin, foot] = leg_indices[side];
        let mut heel = FIRST_HEEL + side as i32;
        let mut toe = FIRST_TOE + side as i32;
        if !(in_rig(heel)
            && in_rig(toe)
            && g_VRBoneParent[heel as usize] as i32 == foot
            && g_VRBoneParent[toe as usize] as i32 == heel)
        {
            // Fallback search if an alternate rig reordered heel/toe indices.
            heel = -1;
            toe = -1;
            'find_ht: for h in 0..count {
                if g_VRBoneParent[h as usize] as i32 == foot {
                    for t in 0..count {
                        if g_VRBoneParent[t as usize] as i32 == h {
                            heel = h;
                            toe = t;
                            break 'find_ht;
                        }
                    }
                }
            }
        }
        if !in_rig(thigh)
            || !in_rig(shin)
            || !in_rig(foot)
            || !in_rig(heel)
            || !in_rig(toe)
            || !in_rig(g_VRBoneParent[thigh as usize] as i32)
            || g_VRBoneParent[shin as usize] as i32 != thigh
            || g_VRBoneParent[foot as usize] as i32 != shin
            || g_VRBoneParent[heel as usize] as i32 != foot
            || g_VRBoneParent[toe as usize] as i32 != heel
        {
            continue;
        }
        let leg = Leg {
            hip: Vec3::from_arr(g_fkPos[thigh as usize]),
            knee: Vec3::from_arr(g_fkPos[shin as usize]),
            ankle: Vec3::from_arr(g_fkPos[foot as usize]),
            heel: Vec3::from_arr(g_fkPos[heel as usize]),
            toe: Vec3::from_arr(g_fkPos[toe as usize]),
        };
        rt.feet[side].hip = to_world(leg.hip);
        rt.feet[side].reach = leg.reach();
        placements[side] = FootPlacement {
            hip: rt.feet[side].hip,
            reach: rt.feet[side].reach,
            candidate: if now.saturating_sub(rt.feet[side].target_time) <= FOOT_LIFE_MS {
                rt.feet[side].target
            } else {
                None
            },
        };
        rigs[side] = Some(([thigh, shin, foot], leg));
    }

    let bones = core::slice::from_raw_parts_mut(buffer as *mut Bone, count as usize);

    // Backflip leg tuck or Ground Dash stride (`climb_bridge.cpp:1259-1297`)
    if tuck > 0.0 || dash > 0.0 {
        let mut both = [[[0.0f32, 0.0, 0.0, 1.0]; 3]; 2];
        for side in 0..2 {
            let Some((joints, leg)) = rigs[side] else { return false };
            let parent = g_VRBoneParent[joints[0] as usize] as usize;
            let Some(solved) = (if dash > 0.0 {
                solve_dash_step(
                    &leg,
                    g_fkRot[parent],
                    g_fkRot[joints[0] as usize],
                    g_fkRot[joints[2] as usize],
                    side,
                    dash_lead,
                    phase,
                )
            } else {
                solve_tuck(
                    &leg,
                    g_fkRot[parent],
                    g_fkRot[joints[0] as usize],
                    g_fkRot[joints[2] as usize],
                    side,
                )
            }) else {
                return false;
            };
            both[side] = solved;
        }
        let blend_w = if dash > 0.0 { dash } else { tuck };
        for side in 0..2 {
            let (joints, _) = rigs[side].unwrap();
            let wall_w = (rt.feet[side].weight - dt * 6.5).max(0.0);
            rt.feet[side].weight = wall_w;
            for j in 0..3 {
                let idx = joints[j] as usize;
                let mut from = bones[idx].rotation;
                if let Some(filt) = rt.feet[side].filtered {
                    if wall_w > 0.0 {
                        from = qblend(from, filt[j], wall_w);
                    }
                }
                bones[idx].rotation = qblend(from, both[side][j], blend_w);
                s_bendLegOwned[idx] = true;
            }
        }
        rt.footwork = Footwork::default();
        rt.stride = WallStride::default();
        rt.run_blend = 0.0;
        return true;
    }

    // Wall climbing / sliding / wall-running foot placement
    let wall_anchor = rt
        .motion
        .anchors
        .iter()
        .copied()
        .flatten()
        .find(|a| a.is_wall());
    let stepping = wall_anchor.is_some() && rt.motion.slide_speed <= 0.0;
    let movement = match wall_anchor {
        Some(wa) if stepping => rt.motion.body_velocity.unwrap_or(Vec3::ZERO).on_plane(wa.normal),
        _ => Vec3::ZERO,
    };
    let running = wall_anchor.is_some() && rt.motion.run_weight > 0.05 && rt.motion.wall_speed.abs() > 0.4;
    let run_facing = match wall_anchor {
        Some(wa) if running => Vec3::UP.cross(wall_heading(wa.normal)).mul(1.0f32.copysign(rt.motion.wall_speed)),
        _ => Vec3::ZERO,
    };
    if running && run_facing.dot(rt.run_facing) < 0.8 {
        rt.run_blend = 0.0;
    }
    rt.run_facing = run_facing;
    let goal = if running { rt.motion.run_weight } else { 0.0 };
    rt.run_blend += (goal - rt.run_blend).clamp(-dt / 0.14, dt / 0.15);

    let mut targets = [None; 2];
    if running {
        let wa = wall_anchor.unwrap();
        rt.footwork = Footwork::default();
        rt.last_wall_feet = now;
        let mut facing = Vec3::new(0.0, 1.0, 0.0);
        for r in rigs.iter().flatten() {
            let parent = g_VRBoneParent[r.0[0] as usize] as usize;
            facing = qrot(g_fkRot[parent], Vec3::new(-0.245, -0.970, 0.0));
            break;
        }
        let ctrl_pos = rt.controller.position;
        let wall_spd = rt.motion.wall_speed;
        targets = rt.stride.run(&placements, wa, wall_spd, ctrl_pos, qrot(frame_rot, facing));
    } else if stepping {
        let wa = wall_anchor.unwrap();
        rt.last_wall_feet = now;
        targets = rt.footwork.walk(dt, &placements, wa.normal, movement);
    } else if rt.motion.slide_speed > 0.0 || now.saturating_sub(rt.last_wall_feet) > 145 {
        rt.footwork = Footwork::default();
        if wall_anchor.is_some() {
            targets = [placements[0].candidate, placements[1].candidate];
        }
    }
    if !running {
        rt.stride = WallStride::default();
    }

    let mut changed = false;
    for side in 0..2 {
        let Some((joints, leg)) = rigs[side] else { continue };
        let [thigh, _shin, foot] = joints;
        let mut target = targets[side];
        if stepping {
            if let Some(wa) = wall_anchor {
                if target.is_some() || placements[side].candidate.is_some() || movement.z > 0.18 {
                    if let Some(t) = target {
                        target = wall_foot_pose(rt.feet[side].hip, rt.feet[side].reach, wa, t);
                    }
                    if target.is_none() {
                        if let Some(cand) = placements[side].candidate {
                            target = wall_foot_pose(rt.feet[side].hip, rt.feet[side].reach, wa, cand);
                        }
                    }
                    if target.is_none() && movement.z > 0.18 {
                        target = Some(loose_wall_foot(rt.feet[side].hip, rt.feet[side].reach, wa));
                    }
                }
            }
        }
        let supported = target.is_some_and(|t| t.ankle.sub(rt.feet[side].hip).len() < rt.feet[side].reach + 0.065);
        if supported {
            rt.feet[side].visible = target;
        }
        if let Some(mut visible) = rt.feet[side].visible {
            let reach = visible.ankle.sub(rt.feet[side].hip);
            visible.ankle = rt.feet[side].hip.add(reach.limit(rt.feet[side].reach - 0.010));
            let local = FootTarget {
                ankle: to_model(visible.ankle),
                sole_normal: to_model_dir(visible.sole_normal),
                toe: to_model_dir(visible.toe),
            };
            let parent = g_VRBoneParent[thigh as usize] as usize;
            if let Some(rotations) = solve_leg(
                &leg,
                local,
                g_fkRot[parent],
                g_fkRot[thigh as usize],
                g_fkRot[foot as usize],
                side,
                running,
            ) {
                let steady = if running { rt.run_blend >= 0.998 } else { stepping && rt.run_blend <= 0.002 };
                let run_blend_now = rt.run_blend;
                if steady || rt.feet[side].filtered.is_none() {
                    rt.feet[side].filtered = Some(rotations);
                } else if let Some(ref mut filt) = rt.feet[side].filtered {
                    let response = if running { 0.055 * (1.0 - run_blend_now) + 0.003 } else { 0.062 };
                    for i in 0..3 {
                        filt[i] = smooth_rotation(filt[i], rotations[i], dt, response);
                    }
                }
                rt.feet[side].last_fit = now;
            }
        }
        let maximum = if rt.motion.slide_speed > 0.0 { 0.72 + 0.28 * rt.run_blend } else { 1.0 };
        let braced = supported && rt.feet[side].filtered.is_some() && now.saturating_sub(rt.feet[side].last_fit) < 110;
        let target_w = if braced { maximum } else { 0.0 };
        rt.feet[side].weight += (target_w - rt.feet[side].weight).clamp(-dt * 6.5, dt * 7.5);
        if rt.feet[side].weight <= 0.0 || rt.feet[side].filtered.is_none() {
            if !supported {
                rt.feet[side].filtered = None;
                rt.feet[side].visible = None;
            }
            continue;
        }
        let filt = rt.feet[side].filtered.unwrap();
        let w = rt.feet[side].weight;
        for i in 0..3 {
            let idx = joints[i] as usize;
            bones[idx].rotation = qblend(bones[idx].rotation, filt[i], w);
            s_bendLegOwned[idx] = true;
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall_surface(y: f32) -> Surface {
        Surface { point: Vec3::new(0.0, y, 1.5), normal: Vec3::new(0.0, -1.0, 0.0) }
    }

    #[test]
    fn climber_plants_on_inward_thrust_and_pulls_up() {
        let mut c = Climber::default();
        let mut hands = [HandInput::default(); 2];
        // Frame 1: grip released -> marks `released = true`
        hands[0].tracked = true;
        hands[0].deployed = true;
        hands[0].grip = false;
        hands[1].tracked = true;
        hands[1].deployed = true;
        hands[1].grip = false;
        c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), false, &hands, [Vec3::ZERO; 2]);

        // Frame 2: grip pressed + inward thrust toward wall at y=1.0 (normal = -Y)
        hands[0].grip = true;
        hands[0].base = Vec3::new(-0.2, 0.65, 1.5);
        hands[0].tip = Vec3::new(-0.2, 1.0, 1.5);
        hands[0].velocity = Vec3::new(0.0, 0.85, 0.0);
        hands[0].impact = Some(wall_surface(1.0));
        let m = c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), false, &hands, [hands[0].tip, Vec3::ZERO]);
        assert_eq!(m.actions[0], Action::Plant);
        assert!(m.anchors[0].is_some());
        assert!(m.body_velocity.is_some());

        // Frame 3: pull free_tip down by 20 cm -> upward body velocity!
        let pulled_tip = Vec3::new(-0.2, 1.0, 1.30);
        hands[0].velocity = Vec3::new(0.0, 0.0, -0.5);
        let m2 = c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), false, &hands, [pulled_tip, Vec3::ZERO]);
        let bv = m2.body_velocity.expect("should hold wall");
        assert!(bv.z > 1.0, "pulling down should drive positive upward body vel, got {}", bv.z);
    }

    #[test]
    fn wall_jump_launches_away_and_up_with_lockout() {
        let mut c = Climber::default();
        let mut hands = [HandInput::default(); 2];
        for s in 0..2 {
            hands[s].tracked = true;
            hands[s].deployed = true;
        }
        c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), false, &hands, [Vec3::ZERO; 2]);
        hands[0].grip = true;
        hands[0].base = Vec3::new(0.0, 0.65, 1.5);
        hands[0].tip = Vec3::new(0.0, 1.0, 1.5);
        hands[0].velocity = Vec3::new(0.0, 1.0, 0.0);
        hands[0].impact = Some(wall_surface(1.0));
        c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), false, &hands, [hands[0].tip, Vec3::ZERO]);
        let m = c.update(0.016, true, false, Vec3::ZERO, 5.5, true, 0.0, 0.0, Some(Vec3::ZERO), true, &hands, [hands[0].tip, Vec3::ZERO]);
        assert!(m.wall_jump);
        let lv = m.launch.expect("wall jump launch");
        assert!(lv.y < -3.0 && lv.z > 5.0, "expected away (-Y) and up (+Z), got {lv:?}");
    }

    #[test]
    fn ledge_mount_completes_lift_cross_settle() {
        let mut lm = LedgeMount::default();
        assert!(lm.begin(Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.0, 0.8, 2.0), 0.05));
        assert_eq!(lm.take_event(), MountEvent::Started);
        let mut pos = Vec3::new(0.0, 0.0, 1.0);
        let mut finished = false;
        for _ in 0..120 {
            if let Some(vel) = lm.step_move(pos, 0.016) {
                pos = pos.add(vel.mul(0.016));
            }
            if lm.take_event() == MountEvent::Finished {
                finished = true;
                break;
            }
        }
        assert!(finished, "ledge mount should reach Finished (pos={pos:?})");
    }

    #[test]
    fn air_dive_reaches_target_cleanly() {
        let mut fa = FinisherApproach::default();
        assert!(fa.begin_air_dive(Vec3::new(0.0, 0.0, 5.0), Vec3::new(0.0, 4.0, 1.0)));
        let mut pos = Vec3::new(0.0, 0.0, 5.0);
        for _ in 0..80 {
            if let Some(v) = fa.tick(pos, 0.016) {
                pos = pos.add(v.mul(0.016));
            } else {
                break;
            }
        }
        assert_eq!(fa.phase, ApproachPhase::Arrived);
        assert!(pos.sub(Vec3::new(0.0, 4.0, 1.0)).len() < 0.35);
    }

    #[test]
    fn ground_dash_reaches_target_with_dash_progress() {
        let mut fa = FinisherApproach::default();
        assert!(fa.begin_ground_dash(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 2.5, 0.0)));
        let mut pos = Vec3::ZERO;
        let mut mid_prog = 0.0f32;
        for step in 0..60 {
            if let Some(v) = fa.tick(pos, 0.016) {
                pos = pos.add(v.mul(0.016));
                if step == 8 {
                    mid_prog = fa.dash_progress();
                }
            } else {
                break;
            }
            if fa.phase == ApproachPhase::Arrived {
                break;
            }
        }
        assert!(mid_prog > 0.25 && mid_prog < 0.95, "mid dash progress={mid_prog}");
        assert_eq!(fa.phase, ApproachPhase::Arrived);
        assert!(pos.sub(Vec3::new(0.0, 2.5, 0.0)).len() < 0.10, "pos={pos:?}");
    }
}
