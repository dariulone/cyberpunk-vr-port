//! Controller-driven Monowire choreography. All distances in metres, all clocks in seconds.
//! The animation graph owns both hands and advances them once per tracking epoch.
use crate::wire::{COUNT, Vec3, Wire, dot, finite, length, unit, v3};
use cvr_body::cmath::{cos, exp};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub mod draw;
pub mod heat;
mod motion;
mod render;
mod settings;
#[cfg(test)]
mod tests;

pub use render::{fit_lead, hint_shape, radial, taut_filament, width};
pub use settings::Settings;

pub static STRONG: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
pub static TAUT: AtomicBool = AtomicBool::new(false);
pub static BLOCKED: AtomicBool = AtomicBool::new(false);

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
    if !HINT_VISIBLE.load(Ordering::Relaxed) || BLOCKED.load(Ordering::Relaxed) {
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
    tangent: Vec3,
    age: f32,
    armed: bool,
    // Cooldown is in real seconds, independent of the speed slider.
    recovery_left: f32,
    spread_out: Vec3,
    reprise: [Vec3; COUNT],
}
impl Stroke {
    const NEW: Self = Self {
        samples: [ZERO; 24],
        periods: [0.; 24],
        cursor: 0,
        last_wrist: ZERO,
        quiet: 0.,
        travel: 0.,
        tangent: ZERO,
        age: 10.,
        armed: true,
        recovery_left: 0.,
        spread_out: ZERO,
        reprise: [ZERO; COUNT],
    };
    fn sample(
        &mut self,
        w: &mut Wire,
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
        self.recovery_left = (self.recovery_left - h).max(0.);
        // If the return has already begun, finish gathering before
        // rearming. Otherwise the timeout can fire halfway home.
        if dot(w.motion, self.spread_out) < -0.45 {
            self.recovery_left = self.recovery_left.max(0.16);
        }
        if !held || self.quiet >= 0.105 {
            self.recovery_left = 0.;
        }
        if self.recovery_left == 0. {
            self.spread_out = ZERO;
        }
        if self.quiet >= 0.075
            || reversed
            || (dot(w.motion, axis) < -0.75 && dot(w.motion, axis) < -0.55 * length(w.motion))
        {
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
            && self.age > 0.245
            && (self.age >= 0.40 || (reversed && dot(unit(lateral), self.tangent) < -0.35))
            && self.outward_or_across(w.motion, axis, cfg)
        {
            self.age = 0.;
            // Keep the transverse direction for detecting a deliberate reversal.
            let normal = unit(axis * 0.78 + unit(w.motion) * 0.22);
            self.tangent = if speed > 0.40 {
                unit(lateral - normal * dot(lateral, normal))
            } else {
                ZERO
            };
            self.armed = false;
        }
    }
}

pub struct Pair {
    strokes: [Stroke; 2],
    flight: motion::Flight,
    joined: f32,
    pub drawing: bool,
    pub turning: bool,
    mid: Vec3,
    facing: Vec3,
}
impl Pair {
    pub const NEW: Self = Self {
        strokes: [Stroke::NEW; 2],
        flight: motion::Flight::NEW,
        joined: 0.,
        drawing: false,
        turning: false,
        mid: ZERO,
        facing: v3(0., 1., 0.),
    };

    // Both eyes and both hands share the same surface mark budget.
    pub fn outbound_swing(&self) -> Option<u32> {
        let outbound = self
            .strokes
            .iter()
            .any(|s| (0.085..0.58).contains(&(s.age / STROKE_SECONDS)));
        if self.drawing || self.turning || self.joined < 0.99 || !outbound {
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
        !self.turning && !self.drawing && self.strokes[side].age < STROKE_SECONDS * 0.64
    }
    pub fn settled(&self) -> bool {
        self.joined >= 1. && self.strokes.iter().all(|s| s.age >= STROKE_SECONDS)
    }
    pub fn curved_join(&self) -> bool {
        !self.flight.split && self.strokes.iter().any(|s| s.age < STROKE_SECONDS)
    }
    pub fn tracked(
        &mut self,
        wires: [&mut Wire; 2],
        anchors: [Vec3; 2],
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
            || anchors.iter().chain(wrists.iter()).any(|&v| !finite(v))
        {
            *self = Self::NEW;
            for w in wires {
                w.reset();
            }
            return;
        }
        let both = held == [true; 2];
        if self.drawing {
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
                forward,
                both,
                dt,
                carry,
                cfg,
                self.drawing,
                self.turning,
                wrists[i],
            );
        }
        self.facing = unit(v3(forward.x, forward.y, 0.));
        self.mid = (anchors[0] + anchors[1]) * 0.5;
        let span = length(anchors[1] - anchors[0]);
        self.solve(wires, anchors, both && span < 2.1, dt, carry, reach, cfg);
    }
}
