//! Controller-driven Monowire choreography. All distances in metres, all clocks in seconds.
//! The animation graph owns both hands and advances them once per tracking epoch.
use crate::wire::{COUNT, Vec3, Wire, dot, finite, length, unit, v3};
use cvr_body::cmath::{cos, exp, sin};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub mod contact;
pub mod draw;
pub mod heat;
mod render;
mod settings;
#[cfg(test)]
mod tests;

pub use render::{Strips, fit_lead, hint_shape, radial, taut_filament, visible_start, width};
pub use settings::Settings;

/// The gesture classifier selects a motion once per swing.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Motion {
    Idle,
    Horizontal,
    Diagonal,
    Scissors,
    Overhead,
}

pub static RAW: AtomicU32 = AtomicU32::new(0);
pub static TAUT: AtomicBool = AtomicBool::new(false);
pub static TRIGGERS: AtomicBool = AtomicBool::new(true);
pub static GATE: AtomicU32 = AtomicU32::new(0);
pub fn buttons(available: bool, both: bool, triggers: bool, raw: u32) -> [bool; 2] {
    let v = if triggers { raw >> 16 } else { raw };
    let pressed = [v & 255 >= 128, (v >> 8) & 255 >= 128];
    if !available || (both && pressed != [true, true]) {
        [false, false]
    } else {
        pressed
    }
}
pub fn strong(side: usize) -> bool {
    let raw = RAW.load(Ordering::Acquire);
    buttons(true, false, !TRIGGERS.load(Ordering::Acquire), raw)[side]
}

pub static REQUESTED: Mutex<Settings> = Mutex::new(Settings::DEFAULT);
pub static PAIR_ACTIVE: AtomicBool = AtomicBool::new(false);

// Menu eligibility is narrower than whether the equipment slot contains the implant.
// The hint is cosmetic. Pull intent and either end still retracting own the hands.
pub fn stowed(pulling: bool, deployment: [f32; 2]) -> bool {
    !pulling && deployment == [0.; 2]
}

// Validate the variable length part of VRCyberwareFrame before doing index arithmetic.
pub fn frame_counts(header: [f32; 4], rows: usize) -> Option<[usize; 2]> {
    let count =
        |n: f32| ((0.0..=COUNT as f32).contains(&n) && n.fract() == 0.).then_some(n as usize);
    let counts = [count(header[1])?, count(header[2])?];
    (rows >= 10 + counts[0] + counts[1]).then_some(counts)
}

// Released, idle, or in the outward part of an intentional stroke. The game thread still
// requires moving contact geometry and retains the native strong-attack and hit paths.
pub static SEQUENCE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static CASTING: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

const STROKE_SECONDS: f32 = 0.62;
const MOTIONS: [Motion; 4] = [
    Motion::Horizontal,
    Motion::Diagonal,
    Motion::Scissors,
    Motion::Overhead,
];
fn envelope(phase: f32) -> f32 {
    ease(phase / 0.23) * (1. - ease((phase - 0.51) / 0.49))
}
const ZERO: Vec3 = v3(0., 0., 0.);
fn ease(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}
fn mix(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    a + (b - a) * t
}
// The guide owns only render points. No simulated deployment, grip, or contact data.
pub static HINT_VISIBLE: AtomicBool = AtomicBool::new(false);
#[derive(Clone, Copy)]
pub struct DrawHint {
    elapsed: f32,
    pub pulse: Option<f32>,
}
impl DrawHint {
    pub const NEW: Self = Self {
        elapsed: 0.,
        pulse: None,
    };
    pub fn tick(&mut self, waiting: bool, dt: f32, delay: f32) {
        if !waiting || !dt.is_finite() || !(0.0..=0.25).contains(&dt) || delay <= 0. {
            *self = Self::NEW;
            return;
        }
        self.elapsed += dt;
        if self.elapsed < delay {
            return;
        }
        const PERIOD: f32 = 2.6;
        if self.elapsed >= delay + PERIOD {
            self.elapsed -= PERIOD;
        }
        let phase = (self.elapsed - delay) / PERIOD;
        self.pulse = Some(0.5 - 0.5 * cos(phase * 2. * core::f32::consts::PI));
    }
}

// The game thread uses the same left carrier and pulse material as a reload.
pub type HousingPose = ([f64; 3], [f64; 4]);
pub static HOUSING: Mutex<Option<(std::time::Instant, HousingPose)>> = Mutex::new(None);
pub static RUMBLE: AtomicU32 = AtomicU32::new(0);
pub fn housing_pose() -> Option<HousingPose> {
    if !HINT_VISIBLE.load(Ordering::Relaxed) || GATE.load(Ordering::Relaxed) != 0 {
        return None;
    }
    let (stamp, pose) = (*HOUSING.try_lock().ok()?)?;
    (stamp.elapsed().as_millis() < 100).then_some(pose)
}

// XInput and the animation graph share the VR clock. Refresh only from
// routed yaw, never stick Y, scanner zoom or physical head rotation.
pub static TURN_UNTIL: AtomicU64 = AtomicU64::new(0);
pub fn turn_deadline(now: u64, yaw: f32, snap: f32) -> Option<u64> {
    if snap.abs() > 0.0 {
        Some(now.saturating_add(170))
    } else if yaw.abs() > 0.0001 {
        Some(now.saturating_add(120))
    } else {
        None
    }
}
pub fn turn_blocked(now: u64, until: u64) -> bool {
    now < until && until - now <= 200
}

// Left wrist pickup is shared by both arms and advances once per XR epoch.
#[derive(Clone, Copy)]
pub struct Pickup {
    pub latched: bool,
    transfer: f32,
    pub ready: bool,
    pub moving: bool,
    furthest: f32,
    last: f32,
    quiet: f32,
}
impl Pickup {
    pub const NEW: Self = Self {
        latched: false,
        transfer: 0.,
        ready: false,
        moving: false,
        furthest: 0.,
        last: 0.,
        quiet: 0.,
    };
    pub fn resume(&mut self, initial_span: f32) {
        if !self.latched && (0.025..=0.201).contains(&initial_span) {
            self.latched = true;
            self.last = initial_span;
        }
    }
    pub fn update(&mut self, held: bool, near: f32, span: f32, dt: f32) {
        if !held || !near.is_finite() || !span.is_finite() || !dt.is_finite() || dt > 0.25 {
            *self = Self::NEW;
            return;
        }
        if self.ready {
            return;
        }
        if !self.latched {
            if near > 0.20 || span > 0.30 {
                return;
            }
            self.latched = true;
            self.last = span;
        }
        self.moving = dt > 0. && self.transfer < 1. && span - self.last > 0.06 * dt;
        self.furthest = self.furthest.max(span);
        self.transfer = ease((self.furthest - 0.20) / 0.15);
        let h = dt.clamp(0., 0.05);
        if self.transfer == 1. && (span - self.last).abs() <= 0.65 * h + 0.001 {
            self.quiet += h;
        } else {
            self.quiet = 0.;
        }
        self.last = span;
        self.ready = self.quiet >= 0.105;
        self.moving &= self.transfer < 1.;
    }
    // Seat the strand in the open hand first. The hand can pause at any
    // distance without a timer closing the fingers around empty space.
    pub fn feed(&self) -> f32 {
        ease(self.transfer / 0.62)
    }
    pub fn finger_weight(&self, side: i32, deployment: f32) -> f32 {
        if side == 0 && self.latched && !self.ready {
            deployment * ease((self.transfer - 0.39) / 0.61)
        } else {
            deployment
        }
    }
    pub fn start(&self, slot: Vec3, left: Vec3) -> Vec3 {
        if self.feed() >= 1. {
            left
        } else {
            mix(slot, left, self.feed())
        }
    }
}
#[derive(Clone, Copy)]
struct Stroke {
    samples: [Vec3; 24],
    periods: [f32; 24],
    cursor: usize,
    last_wrist: Vec3,
    quiet: f32,
    travel: f32,
    axis: Vec3,
    tangent: Vec3,
    age: f32,
    armed: bool,
    // Residual motion keeps the rest join from snapping in early.
    energy: f32,
    reprise: [Vec3; COUNT],
    blend: bool,
}
impl Stroke {
    const NEW: Self = Self {
        samples: [ZERO; 24],
        periods: [0.; 24],
        cursor: 0,
        last_wrist: ZERO,
        quiet: 0.,
        travel: 0.,
        axis: ZERO,
        tangent: ZERO,
        age: 10.,
        armed: true,
        energy: 0.,
        reprise: [ZERO; COUNT],
        blend: false,
    };
    fn sample(
        &mut self,
        w: &mut Wire,
        d: Vec3,
        forward: Vec3,
        held: bool,
        dt: f32,
        carry: Vec3,
        cfg: Settings,
        locked: bool,
        turning: bool,
        wrist: Vec3,
    ) {
        // A chord of real controller translations. Neither the animated thumb
        // nor finger curl nor a change in pointing direction can start a cast.
        let delta = wrist - self.last_wrist - carry;
        let reset = !w.valid || dt > 0.10 || (!turning && length(delta) > 0.42) || !finite(delta);
        let h = dt.clamp(0., 0.05);
        let axis = unit(forward);
        if reset {
            *self = Self::NEW;
            w.motion = ZERO;
            w.deployed = 0.;
            w.planes.fill(Default::default());
        }
        self.last_wrist = wrist;
        if turning || !held || reset || w.deployed < 0.7 {
            self.periods.fill(0.);
            self.travel = 0.;
            w.motion = ZERO;
        } else if h > 0.0001 {
            self.samples[self.cursor] = delta;
            self.periods[self.cursor] = h;
            self.cursor = (self.cursor + 1) % 24;
            let mut chord = ZERO;
            let mut span = 0f32;
            for k in 0..24 {
                let j = (self.cursor + 23 - k) % 24;
                let sample = self.periods[j];
                if sample <= 0. || span >= 0.105 {
                    break;
                }
                let take = sample.min(0.105 - span);
                chord = chord + self.samples[j] * (take / sample);
                span += take;
            }
            self.travel = length(chord);
            let avg = chord * (1. / span.max(0.055));
            w.motion = mix(w.motion, avg, 1. - exp(-h / 0.022));
        }
        w.valid = true;
        w.last_direction = d;
        w.deployed = (w.deployed + h * if held { 8. } else { -10. }).clamp(0., 1.);
        // Advance the lead-in and tail faster without speeding up the sweep.
        let rate =
            1. + 0.34 * (1. - ease(self.age / 0.115)) + 0.21 * ease((self.age - 0.46) / 0.14);
        self.age += h * cfg.tempo * rate;
        let lateral = w.motion - axis * dot(w.motion, axis);
        let speed = length(lateral) * cfg.sensitivity;
        let drive = (length(w.motion) * cfg.sensitivity).min(8.);
        let threshold = 1.32;
        let deliberate =
            self.travel >= cfg.travel * cfg.trigger_scale && drive >= threshold * cfg.trigger_scale;
        let reversed = dot(lateral, self.tangent) < -1.05;
        if drive < 0.48 {
            self.quiet += h;
        } else {
            self.quiet = 0.;
        }
        if self.quiet >= 0.075 || reversed {
            self.armed = true;
        }
        if !held {
            self.armed = true;
            if w.deployed == 0. {
                *self = Self::NEW;
                w.motion = ZERO;
            }
        } else if !turning
            && !locked
            && w.deployed >= 0.95
            && self.armed
            && deliberate
            && self.age > 0.40
        {
            self.blend = w.swing_tension > 0.01;
            if self.blend {
                for j in 0..COUNT {
                    self.reprise[j] = w.point[j] - w.point[0];
                }
            }
            self.age = 0.;
            // Preserve the measured swing plane. A forward thrust goes
            // forward rather than being assigned a random vertical direction.
            self.axis = unit(axis * 0.78 + unit(w.motion) * 0.22);
            self.tangent = if speed > 0.40 {
                unit(lateral - self.axis * dot(lateral, self.axis))
            } else {
                ZERO
            };
            self.armed = false;
        }
        let target = if held
            && self.age < 0.55
            && w.deployed >= 0.95
            && (deliberate || drive > 0.65 && self.energy > 0.2)
        {
            ease((drive - 0.45) / 1.50)
        } else {
            0.
        };
        self.energy += (target - self.energy)
            * (1. - exp(-h * cfg.tempo / if target > self.energy { 0.095 } else { 0.16 }));
        if self.energy < 0.02 {
            self.energy = 0.;
        }
        w.swing_tension = envelope(self.phase());
    }
    fn phase(&self) -> f32 {
        self.age / STROKE_SECONDS
    }
    fn direction(&self, u: f32) -> Vec3 {
        let phase = self.phase();
        // A travelling bend: the base leads, the end still sweeps after the wrist stops.
        let angle = 1.75 * ease((phase - 0.02 - 0.20 * u * u) / 0.58) - 0.56;
        unit(self.axis * cos(angle) + self.tangent * sin(angle))
    }
}

// These values are sampled once per gesture and shared by both arms and both eyes.
#[derive(Clone, Copy, Debug)]
struct SwingShape {
    angle_deg: f32,
    scale: f32,
    follow: f32,
}
impl SwingShape {
    const NEUTRAL: Self = Self {
        angle_deg: 0.,
        scale: 1.,
        follow: 0.,
    };

    fn measured(motion: Motion, x: f32, z: f32, drive: f32, jitter: f32) -> Self {
        let slope = cvr_body::cmath::atan2(z.abs(), x.abs().max(0.001)).to_degrees();
        let angle_deg = match motion {
            Motion::Horizontal => {
                (z * 30. * if x < 0. { -1. } else { 1. } + jitter * 3.).clamp(-14., 14.)
            }
            Motion::Diagonal => (slope * 0.86 + 6.3 + jitter * 3.).clamp(25., 65.),
            Motion::Scissors => (x * 9. + jitter * 3.).clamp(-10., 10.),
            Motion::Overhead => {
                90. - (x * 21. * if z < 0. { -1. } else { 1. } + jitter * 2.).clamp(-11., 11.)
            }
            _ => 0.,
        };
        Self {
            angle_deg,
            scale: 0.91 + 0.20 * drive + 0.018 * jitter,
            follow: 0.038 * drive,
        }
    }

    // Only ease the visible tail. Peak, relight, next gesture and combat clocks stay fixed.
    fn recovery(self, phase: f32) -> f32 {
        phase - self.follow * ease((phase - 0.51) / 0.13) * (1. - ease((phase - 0.64) / 0.17))
    }
}
#[derive(Clone, Copy)]
struct Decision {
    motion: Motion,
    down: bool,
    shape: SwingShape,
}

impl Pair {
    // All candidates share the normal cast gate. The second hand is an optional bonus.
    fn choose_motion(&mut self, lead: usize, motion: [Vec3; 2], acceleration: f32) {
        let v = motion[lead];
        let speed = length(v);
        let other = motion[1 - lead];
        let sync = (dot(v, other) / speed.max(length(other)).max(0.01).powi(2)).clamp(0., 1.);
        let right = v3(self.facing.y, -self.facing.x, 0.);
        let dir = unit(v);
        let x = dot(dir, right);
        let y = dot(dir, self.facing);
        let z = dir.z;
        let h = x.abs();
        let up = z.abs();
        let diag = 2. * h * up;
        let flat = (h - 0.85 * up).max(0.);
        let vertical = (up - 0.85 * h).max(0.);
        let push = y.max(0.);
        let intensity = (0.55 * ease((speed - 1.3) / 1.1)
            + 0.25 * ease((acceleration - 7.) / 25.)
            + 0.20 * ease((self.distance(lead) - 0.105) / 0.10))
        .clamp(0., 1.);
        let mut scores = [0.; MOTIONS.len()];
        // A clear wrist direction should survive a reversal or an immediate repeat.
        // Keep weighted choice in the overlap between gestures.
        let overhead = ease((up - 0.72) / 0.23) * ease((0.52 - h) / 0.27);
        let lateral = ease((h - 0.71) / 0.20) * ease((0.34 - up) / 0.18);
        scores[0] = (5. + 148. * flat * flat + 26. * h) * (1. - overhead);
        scores[1] = (6. + 137. * diag * diag + 20. * diag + 46. * vertical)
            * (1. - lateral)
            * (1. - 0.90 * overhead);
        scores[2] = (2. + (60. + 42. * sync) * push * push + 12. * y.abs())
            * (1. - lateral)
            * (1. - overhead);
        scores[3] = 146. * overhead;
        let weights = std::array::from_fn::<_, { MOTIONS.len() }, _>(|i| {
            let repeat = if MOTIONS[i] == self.decision.motion {
                0.78
            } else {
                1.
            };
            (scores[i] * 10. * repeat).round() as u16
        });
        let total: usize = weights.iter().map(|&x| x as usize).sum();
        let roll = self.random(total);
        let mut motion = Motion::Horizontal;
        let mut edge = 0;
        for (i, weight) in weights.iter().enumerate() {
            edge += *weight as usize;
            if roll < edge {
                motion = MOTIONS[i];
                break;
            }
        }
        let jitter = self.random(2001) as f32 * 0.001 - 1.;
        self.decision = Decision {
            motion,
            down: z < 0.,
            shape: SwingShape::measured(motion, x, z, intensity, jitter),
        };
    }
}

#[derive(Clone, Copy)]
pub struct Pair {
    decision: Decision,
    strokes: [Stroke; 2],
    joined: f32,
    lead_hand: Option<usize>,
    seed: u32,
    pub drawing: bool,
    pub turning: bool,
    mid: Vec3,
    pub body: Vec3,
    pub eye_height: f32,
    facing: Vec3,
}
impl Pair {
    pub const NEW: Self = Self {
        decision: Decision {
            motion: Motion::Idle,
            down: false,
            shape: SwingShape::NEUTRAL,
        },
        strokes: [Stroke::NEW; 2],
        joined: 0.,
        lead_hand: None,
        seed: 0,
        drawing: false,
        turning: false,
        mid: ZERO,
        body: ZERO,
        eye_height: 1.6,
        facing: v3(0., 1., 0.),
    };
    pub fn seed_once(&mut self, time: u64) {
        if self.seed == 0 {
            self.seed = (time as u32 ^ 0x9e3779b9).max(1);
        }
    }
    fn random(&mut self, n: usize) -> usize {
        self.seed_once(0);
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed as usize) % n.max(1)
    }

    // Use the visible outward stroke, never the guide, the deployed
    // span, or disappearing strips. Use the same ID for both hands and eyes.
    pub fn outbound_swing(&self) -> Option<u32> {
        let lead = self.lead_hand?;
        let phase = self.strokes[lead].phase();
        if self.drawing || self.joined < 0.99 || !(0.085..0.505).contains(&phase) {
            return None;
        }
        Some(
            SEQUENCE[0]
                .load(Ordering::Acquire)
                .wrapping_add(SEQUENCE[1].load(Ordering::Acquire)),
        )
    }

    pub fn started(&self, side: usize) -> bool {
        self.strokes[side].age == 0.
    }
    pub fn casting(&self, side: usize) -> bool {
        !self.lead_hand.is_some_and(|driver| driver != side) && self.strokes[side].age < 0.465
    }
    pub fn settled(&self) -> bool {
        self.joined >= 1.
            && self
                .strokes
                .iter()
                .all(|s| s.age >= STROKE_SECONDS && s.energy == 0.)
    }
    fn distance(&self, side: usize) -> f32 {
        self.strokes[side].travel
    }
    pub fn tracked(
        &mut self,
        wires: [&mut Wire; 2],
        anchors: [Vec3; 2],
        dirs: [Vec3; 2],
        held: [bool; 2],
        forward: Vec3,
        dt: f32,
        carry: Vec3,
        reach: f32,
        cfg: Settings,
        wrists: [Vec3; 2],
    ) {
        if !dt.is_finite()
            || !finite(forward)
            || !finite(carry)
            || !reach.is_finite()
            || anchors
                .iter()
                .chain(dirs.iter())
                .chain(wrists.iter())
                .any(|&v| !finite(v))
        {
            *self = Self::NEW;
            for w in wires {
                w.reset();
            }
            return;
        }
        let held = [held == [true, true]; 2];
        let old_motion = [wires[0].motion, wires[1].motion];
        let locked = self.lead_hand;
        if self.drawing {
            self.lead_hand = None;
            self.strokes = [Stroke::NEW; 2];
            for i in 0..2 {
                self.strokes[i].last_wrist = wrists[i];
                wires[i].motion = ZERO;
                wires[i].deployed = 1.;
                wires[i].valid = true;
            }
            self.joined = 1.;
        }
        for i in 0..2 {
            self.strokes[i].sample(
                wires[i],
                unit(dirs[i]),
                forward,
                held[i],
                dt,
                carry,
                cfg,
                self.drawing || locked.is_some(),
                self.turning,
                wrists[i],
            );
        }
        self.facing = unit(v3(forward.x, forward.y, 0.));
        self.mid = (anchors[0] + anchors[1]) * 0.5;
        let span = length(anchors[1] - anchors[0]);
        // A symmetric tensioning gesture should leave the line taut. Keep the two
        // arms independent for a single sweep or when the hands move together.
        let opposing = dot(wires[0].motion, wires[1].motion);
        if held == [true, true]
            && opposing < -0.005
            && length(wires[0].motion + wires[1].motion)
                < 0.48 * (length(wires[0].motion) + length(wires[1].motion))
        {
            for i in 0..2 {
                if self.strokes[i].age == 0. {
                    self.strokes[i].age = 10.;
                    self.strokes[i].armed = true;
                }
            }
        }
        let both = held == [true, true] && span < 2.1;
        let h = dt.clamp(0., 0.05);
        self.joined = (self.joined + h * if both { 9. } else { -12. }).clamp(0., 1.);
        let join = ease(self.joined);
        let max_len = reach.clamp(0.2, 5.) * cfg.reach;
        let mut loop_points = [[ZERO; COUNT]; 2];
        // Keep one coherent stroke until recovery, even when both wrists cross.
        // Never swap the direction of a full-length loop on a one-frame speed tie.
        let mut lead = usize::from(wires[1].swing_tension > wires[0].swing_tension);
        if both {
            if let Some(driver) = locked {
                if self.strokes[driver].age >= STROKE_SECONDS {
                    self.lead_hand = None;
                } else {
                    lead = driver;
                }
            }
            if self.lead_hand.is_none() {
                let active = self.strokes.map(|s| s.age < STROKE_SECONDS);
                if active[0] || active[1] {
                    lead = usize::from(
                        active[1]
                            && (!active[0] || length(wires[1].motion) > length(wires[0].motion)),
                    );
                    if self.started(lead) {
                        let acceleration =
                            length(wires[lead].motion - old_motion[lead]) / h.max(0.001);
                        self.choose_motion(lead, [wires[0].motion, wires[1].motion], acceleration);
                    }
                    self.lead_hand = Some(lead);
                }
            }
        } else {
            self.lead_hand = None;
        }
        let tension = wires[lead].swing_tension;
        if join * tension > 0. {
            // A single world-space bight. The opposite lateral lobes fold back into one
            // moving apex. Budget both halves together, preserving their common endpoint.
            let stroke = &self.strokes[lead];
            let angle = 1.55 * ease((stroke.age - 0.03) / 0.38) - 0.55
                + 0.38 * ease((stroke.age - 0.36) / 0.26);
            let ray = unit(stroke.axis * cos(angle) + stroke.tangent * sin(angle));
            let across = if length(stroke.tangent) < 0.1 {
                unit(anchors[lead] - anchors[1 - lead])
            } else {
                stroke.tangent * cos(angle) - stroke.axis * sin(angle)
            };
            let normal = v3(
                ray.y * across.z - ray.z * across.y,
                ray.z * across.x - ray.x * across.z,
                ray.x * across.y - ray.y * across.x,
            );
            let mut longest = 0.0f32;
            for side in 0..2 {
                let sign = if side == lead { 1. } else { -1. };
                let mut total = 0.;
                for j in 1..COUNT {
                    let u = j as f32 / (COUNT - 1) as f32;
                    let z = sin(core::f32::consts::PI * u);
                    let offset = ray * (u * (1.72 - 0.72 * u))
                        + across * (sign * 0.24 * z - 0.21 * z * (1. - u))
                        + normal * (sign * 0.105 * sin(2. * core::f32::consts::PI * u));
                    loop_points[side][j] = offset;
                    total += length(offset - loop_points[side][j - 1]);
                }
                longest = longest.max(total);
            }
            let scale = (max_len - span * 0.5).max(0.) / longest.max(1.);
            for side in 0..2 {
                let mut arc = [0.; COUNT];
                let mut curve = [ZERO; COUNT];
                for j in 0..COUNT {
                    let u = j as f32 / (COUNT - 1) as f32;
                    curve[j] = mix(anchors[side], anchors[1 - side], 0.5 * u)
                        + loop_points[side][j] * scale;
                    if j > 0 {
                        arc[j] = arc[j - 1] + length(curve[j] - curve[j - 1]);
                    }
                }
                let mut k = 1;
                for j in 0..COUNT {
                    let dist = arc[COUNT - 1] * j as f32 / (COUNT - 1) as f32;
                    while k < COUNT - 1 && arc[k] < dist {
                        k += 1;
                    }
                    loop_points[side][j] = mix(
                        curve[k - 1],
                        curve[k],
                        (dist - arc[k - 1]) / (arc[k] - arc[k - 1]).max(1e-6),
                    );
                }
            }
        }
        let idle_join = join * (1. - tension);

        for (i, w) in wires.into_iter().enumerate() {
            let a = anchors[i];
            let across = anchors[1 - i] - a;
            let t = w.swing_tension;
            let out = ease(w.deployed);
            let dir = unit(forward * 0.55 + w.last_direction * 0.45);
            let mut cast = a;
            let mut prev = a;

            let ds = max_len / (COUNT - 1) as f32;
            w.point[0] = a;
            // Do not feed stale planes, gravity or prior stroke points into a held span.
            if join == 1. && out == 1. && tension == 0. {
                for j in 1..COUNT {
                    w.point[j] = mix(a, anchors[1 - i], 0.5 * j as f32 / (COUNT - 1) as f32);
                }
                continue;
            }
            for j in 1..COUNT {
                let u = j as f32 / (COUNT - 1) as f32;
                let taut = a + across * (0.5 * u);
                let joined = mix(taut, loop_points[i][j], tension);
                // Only deployment and retraction blend in the free end. During
                // a full swing both hands share the same trajectory and tip.
                let shape = if join == 1. {
                    joined
                } else {
                    let resting = a + dir * (0.63 * u) + v3(0., 0., -0.44 * u * u);
                    let stroke = &self.strokes[i];
                    cast = cast + stroke.direction(u) * ds;
                    let mut free = mix(mix(resting, taut, idle_join), cast, t);
                    if stroke.blend && stroke.age < 0.105 {
                        free = mix(a + stroke.reprise[j], free, ease(stroke.age / 0.105));
                    }
                    mix(free, joined, join)
                };
                let mut p = mix(a, shape, out);
                let plane = w.planes[j];
                if tension > 0.02
                    && plane.valid
                    && finite(plane.position)
                    && finite(plane.normal)
                    && out > 0.01
                {
                    let n = unit(plane.normal);
                    let delta = p - plane.position;
                    let depth = dot(delta, n);
                    if depth < 0.008 && length(delta - n * depth) < 0.65 {
                        p = p + n * ((0.008 - depth) * ease((tension - 0.02) / 0.32));
                    }
                }
                // Bound the path even beside a wall. Do not retain old corrections on retraction.
                let seg = p - prev;
                if length(seg) > ds * out {
                    p = prev + unit(seg) * (ds * out);
                }
                w.point[j] = p;
                prev = p;
            }
        }
    }
}
