//! Controller-driven Monowire choreography. All distances in metres, all clocks in seconds.
//! The animation graph owns this state alongside COMBAT. No changes to the exported Wire ABI.
use crate::wire::{dot, finite, length, unit, v3, Vec3, Wire, COUNT};
use cvr_body::cmath::{cos, exp, sin};

#[path = "wire_contact.rs"]
pub mod contact;
#[path = "wire_draw.rs"]
pub mod draw;
#[path = "wire_heat.rs"]
pub mod heat;

/// The gesture classifier selects a motion once per swing.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Motion {
    #[default]
    Idle,
    Horizontal,
    Diagonal,
    Scissors,
    Overhead,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub sensitivity: f32,
    pub reach: f32,
    pub tempo: f32,
    pub triggers: bool,
    pub record: bool,
    pub travel: f32,
    pub native_pose: bool,
    pub quick_draw: bool,
    pub hint_delay: f32,
    pub pull_rumble: f32,
    pub trigger_scale: f32,
    pub far_width: f32,
    pub vanish: bool,
    pub centered: bool,
}
impl Settings {
    pub const DEFAULT: Self = Self {
        sensitivity: 1.,
        reach: 1.,
        tempo: cvr_settings::monowire::DEFAULT,
        triggers: true,
        record: false,
        travel: 0.105,
        native_pose: true,
        quick_draw: true,
        hint_delay: 2.,
        pull_rumble: 0.14,
        trigger_scale: 0.90,
        far_width: 6.4,
        vanish: true,
        centered: false,
    };
    pub fn parse(text: &str) -> Option<Self> {
        let mut cfg = Self::DEFAULT;
        let mut found = false;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split([';', '#']).next()?.trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let number = || value.parse::<f32>().ok().filter(|n| n.is_finite());
            match key.trim() {
                "draw_hint_delay" => cfg.hint_delay = number()?.clamp(0., 30.),
                "pull_rumble" => cfg.pull_rumble = number()?.clamp(0., 0.4),
                "trigger_scale" => cfg.trigger_scale = number()?.clamp(0.7, 1.3),
                "quick_draw" => {
                    cfg.quick_draw = match value {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    }
                }
                "recovery" => {
                    cfg.vanish = match value {
                        "vanish" => true,
                        "return" => false,
                        _ => return None,
                    }
                }
                "scissors" => {
                    cfg.centered = match value {
                        "sweep" => false,
                        "lunge" => true,
                        _ => return None,
                    }
                }
                "far_width" => cfg.far_width = number()?.clamp(1., 9.),
                "travel_cm" => cfg.travel = number()?.clamp(5., 30.) * 0.01,
                "native_pose" => {
                    cfg.native_pose = match value {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    }
                }
                "record" => {
                    cfg.record = match value {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    }
                }
                "deploy" => {
                    cfg.triggers = match value {
                        "triggers" => true,
                        "grips" => false,
                        _ => return None,
                    }
                }
                // Older local INIs may still contain these keys. Ignore them
                // without losing the user's timing, hand and rendering choices.
                "style" | "draw" | "mode" | "grips" | "join" => continue,
                "sensitivity" => cfg.sensitivity = number()?.clamp(0.5, 2.),
                "reach" => cfg.reach = number()?.clamp(0.5, 1.),
                "tempo" => {
                    use cvr_settings::monowire::{MAX, MIN};
                    cfg.tempo = number()?.clamp(MIN, MAX);
                }
                _ => return None,
            }
            found = true;
        }
        found.then_some(cfg)
    }

    fn read_ini(path: &std::path::Path) -> std::io::Result<String> {
        use std::io::Read;
        let mut text = String::new();
        std::fs::File::open(path)?.take(16 * 1024 + 1).read_to_string(&mut text)?;
        if text.len() > 16 * 1024 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(text)
    }

    pub fn from_file(path: &std::path::Path) -> Option<Self> {
        Self::parse(&Self::read_ini(path).ok()?)
    }

    // Replace the last active value, as parse() does. Keep the BOM, comments,
    // manual tuning, whitespace and line endings byte-for-byte everywhere else.
    fn with_tempo(text: &str, speed: f32) -> Option<String> {
        use cvr_settings::monowire::{MAX, MIN};
        if !(MIN..=MAX).contains(&speed) {
            return None;
        }
        let mut out = text.to_string();
        let mut start = 0;
        let mut target = None;
        for line in text.split_inclusive('\n') {
            let body = line.split(['#', ';']).next()?;
            if let Some((key, raw)) = body.split_once('=') {
                if key.trim_start_matches('\u{feff}').trim() == "tempo" {
                    let i = start + key.len() + 1 + raw.len() - raw.trim_start().len();
                    target = Some(i..i + raw.trim().len());
                }
            }
            start += line.len();
        }
        let value = format!("{speed:.3}");
        if let Some(range) = target {
            out.replace_range(range, &value);
        } else {
            let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(&format!("tempo={value}{eol}"));
        }
        (out.len() <= 16 * 1024).then_some(out)
    }

    pub fn save_tempo(path: &std::path::Path, speed: f32) -> std::io::Result<Self> {
        use std::fs::{self, OpenOptions};
        use std::io::{ErrorKind, Write};
        let load = || match Self::read_ini(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let before = load()?;
        let text = before.as_deref().unwrap_or_default();
        if before.is_some() && Self::parse(text).is_none() {
            return Err(ErrorKind::InvalidData.into());
        }
        let updated = Self::with_tempo(text, speed).ok_or(ErrorKind::InvalidInput)?;
        let cfg = Self::parse(&updated).ok_or(ErrorKind::InvalidData)?;
        if updated == text {
            return Ok(cfg);
        }
        let tmp = path.with_extension(format!("ini.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let save = || {
            let written = file.write_all(updated.as_bytes());
            drop(file);
            written?;
            if load()? != before {
                return Err(ErrorKind::WouldBlock.into());
            }
            fs::rename(&tmp, path)
        };
        if let Err(e) = save() {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        Ok(cfg)
    }
}

pub static RAW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static ACTIVE_CFG: std::sync::Mutex<(Settings, Option<Decision>)> =
    std::sync::Mutex::new((Settings::DEFAULT, None));
pub static TRAVEL_MM: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
pub static TAUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static NATIVE_POSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub static TRIGGERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub static GATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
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
    use std::sync::atomic::Ordering;
    let raw = RAW.load(Ordering::Acquire);
    buttons(true, false, !TRIGGERS.load(Ordering::Acquire), raw)[side]
}

pub static REQUESTED: std::sync::Mutex<Settings> = std::sync::Mutex::new(Settings::DEFAULT);
pub static PAIR_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
pub static SEQUENCE: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
// Per side, high 16 bits = farthest visible sample range in mm,
// low 16 bits = nominal diameter there in micrometres, before rasterization.
pub static CORE_SAMPLE: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
pub static CASTING: [std::sync::atomic::AtomicBool; 2] =
    [const { std::sync::atomic::AtomicBool::new(false) }; 2];

const MOTIONS: [Motion; 4] = [
    Motion::Horizontal,
    Motion::Diagonal,
    Motion::Scissors,
    Motion::Overhead,
];
fn envelope(phase: f32) -> f32 {
    ease(phase / 0.23) * (1. - ease((phase - 0.51) / 0.49))
}
// Preserve near-field exposure and increase the projected area of the emissive core.
pub fn width(distance: f32, peak: f32) -> f32 {
    if !distance.is_finite() {
        return 1.;
    }
    // For the 2.6 mm core hold angular diameter beyond 1.4 m, up to 6 m.
    // Lower presets preserve the previous bounded curve for comparisons.
    if peak > 4.5 {
        let scale = (distance.min(6.) * (peak * 0.25)).max(1.);
        return 1. + (scale - 1.) * ease((distance - 0.95) / 0.45);
    }
    let d = (distance - 0.95).max(0.);
    1. + (peak - 1.) * (0.30 * ease(d / 1.05) + 0.70 * ease((d - 0.72) / 2.25))
}
pub fn radial(width: f32, axis: Vec3) -> [f32; 3] {
    [axis.x, axis.y, axis.z].map(|v| 1. + (width - 1.) * (1. - v * v).clamp(0., 1.))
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
pub static HINT_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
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
pub static HOUSING: std::sync::Mutex<Option<(std::time::Instant, HousingPose)>> =
    std::sync::Mutex::new(None);
pub static HOUSING_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static RUMBLE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn housing_pose() -> Option<HousingPose> {
    use std::sync::atomic::Ordering::Relaxed;
    if !HINT_VISIBLE.load(Relaxed) || GATE.load(Relaxed) != 0 {
        return None;
    }
    let (stamp, pose) = (*HOUSING.try_lock().ok()?)?;
    (stamp.elapsed().as_millis() < 100).then_some(pose)
}

// Redistribute the unchanged thread over all five strips, duplicating seams.
pub fn hint_shape(
    slot: Vec3,
    out: Vec3,
    along: Vec3,
    pts: &mut [Vec3; COUNT],
    gain: &mut [f32; COUNT],
) {
    for i in 0..COUNT {
        let k = i
            - usize::from(i > 11)
            - usize::from(i > 20)
            - usize::from(i > 28)
            - usize::from(i > 37);
        let t = k as f32 / 41.;
        pts[i] = slot + out * (0.029 * t - 0.012 * t * t) + along * (0.025 * t * t);
        gain[i] = 0.56 - 0.22 * ease((t - 0.66) / 0.34);
    }
}

// XInput and the animation graph share the VR clock. Refresh only from
// routed yaw, never stick Y, scanner zoom or physical head rotation.
pub static TURN_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static TURN_BLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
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

// Exact strand from the pinch through the midpoint, with matching seam
// rings and a small overlap so the two end caps do not open a center gap.
pub fn taut_filament(anchor: Vec3, mid: Vec3, pts: &mut [Vec3; COUNT]) {
    let half = mid - anchor;
    let end = mid + unit(half) * length(half).min(0.0015);
    for i in 5..COUNT {
        let n = i
            - 5
            - usize::from(i > 11)
            - usize::from(i > 20)
            - usize::from(i > 28)
            - usize::from(i > 37);
        pts[i] = mix(anchor, end, n as f32 / 36.);
    }
}

// Left wrist pickup is shared by both arms and advances once per XR epoch.
#[derive(Clone, Copy)]
pub struct Pickup {
    pub latched: bool,
    pub transfer: f32,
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
        a: Vec3,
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
            w.velocity.fill(ZERO);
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
        w.last_anchor = a;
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
        w.swing_tension = envelope(self.age / 0.62);
    }
    fn direction(&self, u: f32) -> Vec3 {
        let phase = self.age / 0.62;
        // A travelling bend: the base leads, the end still sweeps after the wrist stops.
        let angle = 1.75 * ease((phase - 0.02 - 0.20 * u * u) / 0.58) - 0.56;
        unit(self.axis * cos(angle) + self.tangent * sin(angle))
    }
}

// These values are sampled once per gesture and shared by both arms and both eyes.
#[derive(Clone, Copy, Debug)]
pub struct SwingShape {
    pub angle_deg: f32,
    pub scale: f32,
    pub follow: f32,
}
impl Default for SwingShape {
    fn default() -> Self {
        Self::NEUTRAL
    }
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
#[derive(Clone, Copy, Debug, Default)]
pub struct Decision {
    pub motion: Motion,
    pub id: u32,
    pub lead: usize,
    pub family: &'static str,
    pub vector: [f32; 3],
    pub speed: f32,
    pub acceleration: f32,
    pub displacement: f32,
    pub sync: f32,
    pub intensity: f32,
    pub weights: [u16; MOTIONS.len()],
    pub shape: SwingShape,
    pub roll: u32,
}

// Only fair isolated reversals. The source points are also used by combat and must
// never be overwritten. Cosine thresholds correspond to bends of 50 to 100 degrees.
fn soften_bends(points: &mut [Vec3; COUNT]) {
    let mut weights = [0f32; COUNT];
    let mut changed = false;
    for i in 1..COUNT - 1 {
        let a = points[i] - points[i - 1];
        let b = points[i + 1] - points[i];
        let norm = length(a) * length(b);
        if norm <= 1e-8 {
            continue;
        }
        let w = ((0.642788 - dot(a, b) / norm) / 0.816436).clamp(0., 1.);
        if w > 0. {
            changed = true;
            for k in i - 1..=i + 1 {
                weights[k] = weights[k].max(w);
            }
        }
    }
    if !changed {
        return;
    }
    for _ in 0..2 {
        let old = *points;
        for i in 1..COUNT - 1 {
            points[i] = mix(old[i], (old[i - 1] + old[i + 1]) * 0.5, 0.5 * weights[i]);
        }
    }
}

const TIP_SEGMENTS: usize = 6;

// Reserve the wrist and palm samples and fit the visible span by arc length.
// Leave the paired cubic samples intact so both arms arrive at the join equally.
pub fn fit_lead(src: &[Vec3; COUNT], shown: &mut [Vec3; COUNT], lead: usize, curved: bool) {
    let end = COUNT - 1 - if curved { TIP_SEGMENTS } else { 0 };
    debug_assert!(lead < end);
    let mut arc = [0.0f32; COUNT];
    for i in 1..=end {
        arc[i] = arc[i - 1] + length(src[i] - src[i - 1]);
    }
    let mut i = 1usize;
    for k in lead..end {
        let s = arc[end] * (k - lead) as f32 / (end - lead) as f32;
        while i < end && arc[i] < s {
            i += 1;
        }
        let span = arc[i] - arc[i - 1];
        let f = if span > 1e-6 {
            ((s - arc[i - 1]) / span).clamp(0., 1.)
        } else {
            0.
        };
        shown[k] = mix(src[i - 1], src[i], f);
    }
    shown[end..].copy_from_slice(&src[end..]);
}

// Replace just the distal six segments per side with two cubic arcs. Both
// arrive at the same point with equal, opposite derivatives, including on an X.
fn round_tip(arms: &mut [[Vec3; COUNT]; 2], strength: f32) {
    const TIP: usize = COUNT - 1;
    const BASE: usize = TIP - TIP_SEGMENTS;
    let a = arms[0][BASE];
    let b = arms[1][BASE];
    let tips = [arms[0][TIP], arms[1][TIP]];
    let span = length(b - a);
    let extent = length(tips[0] - a) + length(tips[1] - b);
    if extent < 0.005 || span < 0.001 {
        return;
    }
    // Large contact displacements can separate the two simulated endpoints.
    // Avoid pulling a short arc across the room to force a connection.
    let blend = strength * (1. - ease((length(tips[0] - tips[1]) / extent - 0.65) / 0.35));
    if blend <= 0. {
        return;
    }
    let center = mix((tips[0] + tips[1]) * 0.5, (a + b) * 0.5, 0.31);
    let tangent = (b - a) * 0.236;
    for (side, p) in arms.iter_mut().enumerate() {
        let start = p[BASE];
        let entry = start - p[BASE - 1];
        let control =
            start + entry * (0.38 * length(center - start) / length(entry).max(0.0001)).min(2.5);
        let exit = if side == 0 {
            center - tangent
        } else {
            center + tangent
        };
        for j in BASE + 1..=TIP {
            let t = (j - BASE) as f32 / (TIP - BASE) as f32;
            // Spend more joints around the crown where screen-space curvature peaks.
            let t = t + 0.48 * t * t * (1. - t);
            let u = 1. - t;
            let arc = start * (u * u * u)
                + control * (3. * u * u * t)
                + exit * (3. * u * t * t)
                + center * (t * t * t);
            p[j] = if blend >= 1. {
                arc
            } else {
                mix(p[j], arc, blend)
            };
        }
    }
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
        let family = if y.abs() > h.max(up) {
            if y > 0. {
                "forward"
            } else {
                "back"
            }
        } else if diag > 0.52 {
            "diagonal"
        } else if h > up {
            "horizontal"
        } else if z > 0. {
            "up"
        } else {
            "down"
        };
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
            id: self.decision.id.wrapping_add(1),
            lead,
            family,
            vector: [x, y, z],
            speed,
            acceleration,
            displacement: self.distance(lead),
            sync,
            intensity,
            shape: SwingShape::measured(motion, x, z, intensity, jitter),
            weights,
            roll: roll as u32,
        };
    }
}

#[derive(Clone, Copy)]
pub struct Pair {
    pub decision: Decision,
    strokes: [Stroke; 2],
    joined: f32,
    loop_driver: Option<usize>,
    seed: u32,
    pub drawing: bool,
    pub turning: bool,
    mid: Vec3,
    pub body: Vec3,
    pub eye_height: f32,
    pub facing: Vec3,
}
impl Pair {
    pub const NEW: Self = Self {
        decision: Decision {
            motion: Motion::Idle,
            id: 0,
            lead: 0,
            family: "idle",
            vector: [0.; 3],
            speed: 0.,
            acceleration: 0.,
            displacement: 0.,
            sync: 0.,
            intensity: 0.,
            weights: [0; MOTIONS.len()],
            shape: SwingShape::NEUTRAL,
            roll: 0,
        },
        strokes: [Stroke::NEW; 2],
        joined: 0.,
        loop_driver: None,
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

    // Work on copies together, before the wrist lead, strip seams and vanish.
    pub fn render_pair(&self, mut arms: [[Vec3; COUNT]; 2]) -> Option<[[Vec3; COUNT]; 2]> {
        let lead = self.loop_driver?;
        let motion = self.decision.motion;
        if self.drawing
            || !matches!(
                motion,
                Motion::Horizontal | Motion::Diagonal | Motion::Overhead
            )
        {
            return None;
        }
        let phase = self.strokes[lead].age / 0.62;
        let strength = ease(self.joined) * envelope(phase);
        if strength <= 0. {
            return None;
        }
        for (side, p) in arms.iter_mut().enumerate() {
            soften_bends(p);
            self.fold(side, p);
        }
        round_tip(&mut arms, ease(strength / 0.22));
        Some(arms)
    }

    // Render-only folds. The underlying Loop path remains the collision and damage path.
    // Alternating signs across the two hands keep the outgoing and returning arcs distinct.
    pub fn fold(&self, side: usize, points: &mut [Vec3; COUNT]) {
        let Some(lead) = self.loop_driver else { return };
        let shape = self.decision.shape;
        let motion = self.decision.motion;
        if matches!(motion, Motion::Idle | Motion::Scissors) {
            return;
        }
        let axis = self.strokes[lead].axis;
        let right = unit(v3(axis.y, -axis.x, 0.));
        let up = v3(0., 0., 1.);
        let phase = self.strokes[lead].age / 0.62;
        let strength = ease(self.joined) * envelope(phase);
        if strength <= 0. {
            return;
        }
        let sign = if side == lead { 1. } else { -1. };
        // Normalize the reach once. Keep the bend visible until the span is reeled in.
        let span = length(points[COUNT - 1] - points[0]);
        let radius = (span * 0.78 / strength.max(0.18)).min(2.65);
        let release = ease((shape.recovery(phase) - 0.51) / 0.49);
        let angle = shape.angle_deg.to_radians();
        let (c, s) = (cos(angle), sin(angle));
        let spread = 1. + 0.8 * (shape.scale - 1.);
        let tilt = if dot(self.strokes[lead].tangent, right) < 0. {
            -1.
        } else {
            1.
        };
        let tilt = if self.decision.vector[2] < 0. {
            -tilt
        } else {
            tilt
        };
        for j in 1..COUNT - 1 {
            let u = j as f32 / (COUNT - 1) as f32;
            let turn = sin(core::f32::consts::PI * u);
            let wave = sin(core::f32::consts::PI * 2. * u + (0.50 - phase) * 1.55 * turn);
            let hand = if side == 0 { -1. } else { 1. };
            let offset = match motion {
                Motion::Horizontal => {
                    (right * c + up * s) * (sign * wave * shape.scale)
                        + up * (0.22 * hand * turn * spread)
                }
                Motion::Diagonal => {
                    let slash = (up * s + right * (tilt * c)) * 1.103;
                    slash * (sign * wave * shape.scale) + right * (0.22 * hand * turn * spread)
                }
                Motion::Overhead => {
                    // One vertical sweep. Separate the arms gently and carry the
                    // crown over the wrists. Reverse the lead on an upward stroke.
                    let lift = if self.decision.vector[2] < 0. {
                        -1.
                    } else {
                        1.
                    };
                    let vertical = up * s + right * c;
                    vertical * ((0.24 * turn + 0.63 * lift * sign * wave) * shape.scale)
                        + right * (hand * 0.38 * turn * spread)
                }
                _ => ZERO,
            };
            let curl = (up * (-0.55) + right * (0.58 * hand - 0.32 * tilt)) * turn;
            let returning = mix(offset, curl, release * (1. - u * 0.6));
            points[j] = points[j] + returning * (strength * radius);
        }
    }
    // Use the visible outward stroke, never the guide, the deployed
    // span, or disappearing strips. Use the same ID for both hands and eyes.
    pub fn outbound_swing(&self) -> Option<u32> {
        use std::sync::atomic::Ordering;
        let lead = self.loop_driver?;
        let phase = self.strokes[lead].age / 0.62;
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
        !self.loop_driver.is_some_and(|driver| driver != side) && self.strokes[side].age < 0.465
    }
    pub fn settled(&self) -> bool {
        self.joined >= 1. && self.strokes.iter().all(|s| s.age >= 0.62 && s.energy == 0.)
    }
    pub fn distance(&self, side: usize) -> f32 {
        self.strokes[side].travel
    }
    pub fn advance(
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
    ) {
        self.tracked(
            wires, anchors, dirs, held, forward, dt, carry, reach, cfg, anchors,
        )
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
        let locked = self.loop_driver;
        if self.drawing {
            self.loop_driver = None;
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
                anchors[i],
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
                if self.strokes[driver].age >= 0.62 {
                    self.loop_driver = None;
                } else {
                    lead = driver;
                }
            }
            if self.loop_driver.is_none() {
                let active = self.strokes.map(|s| s.age < 0.62);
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
                    self.loop_driver = Some(lead);
                }
            }
        } else {
            self.loop_driver = None;
        }
        let loop_weight = join * wires[lead].swing_tension;
        if loop_weight > 0. {
            // A single world-space bight. The opposite lateral lobes fold back into one
            // moving apex. Budget both halves together, preserving their common endpoint.
            let stroke = &self.strokes[lead];
            let angle = 1.55 * ease((stroke.age - 0.03) / 0.38) - 0.55
                + 0.38 * ease((stroke.age - 0.36) / 0.26);
            let ray = if self.decision.motion == Motion::Scissors && cfg.centered {
                self.facing
            } else {
                unit(stroke.axis * cos(angle) + stroke.tangent * sin(angle))
            };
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
        let wires_lead_t = wires[lead].swing_tension;
        let idle_join = join * (1. - wires_lead_t);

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
            if join == 1. && out == 1. && wires_lead_t == 0. {
                for j in 1..COUNT {
                    w.point[j] = mix(a, anchors[1 - i], 0.5 * j as f32 / (COUNT - 1) as f32);
                }
                w.velocity.fill(ZERO);
                continue;
            }
            for j in 1..COUNT {
                let u = j as f32 / (COUNT - 1) as f32;
                let resting = a + dir * (0.63 * u) + v3(0., 0., -0.44 * u * u);
                let taut = a + across * (0.5 * u);
                cast = cast + self.strokes[i].direction(u) * ds;
                let mut shape = mix(mix(resting, taut, idle_join), cast, t);
                let stroke = &self.strokes[i];
                if stroke.blend && stroke.age < 0.105 {
                    shape = mix(a + stroke.reprise[j], shape, ease(stroke.age / 0.105));
                }
                shape = mix(shape, mix(taut, loop_points[i][j], wires_lead_t), join);
                let mut p = mix(a, shape, out);
                let plane = w.planes[j];
                if wires_lead_t > 0.02
                    && plane.valid
                    && finite(plane.position)
                    && finite(plane.normal)
                    && out > 0.01
                {
                    let n = unit(plane.normal);
                    let delta = p - plane.position;
                    let depth = dot(delta, n);
                    if depth < 0.008 && length(delta - n * depth) < 0.65 {
                        p = p + n * ((0.008 - depth) * ease((wires_lead_t - 0.02) / 0.32));
                    }
                }
                // Bound the path even beside a wall. Do not retain old corrections on retraction.
                let seg = p - prev;
                if length(seg) > ds * out {
                    p = prev + unit(seg) * (ds * out);
                }
                w.velocity[j] = if h > 0.0001 {
                    (p - w.point[j] - carry) * (1. / h)
                } else {
                    ZERO
                };
                w.point[j] = p;
                prev = p;
            }
        }
    }
}
// The first mesh strip belongs to the wrist. The other strips form ONE
// straight diagonal per hand. Their coincident rings are duplicated in the
// archive, so parameterise the 30 edges, not the 34 joints.
fn scissors(
    pair: &Pair,
    cfg: Settings,
    side: usize,
    lead: usize,
    phase: f32,
    anchor: Vec3,
    pts: &mut [Vec3; COUNT],
) -> [f32; COUNT] {
    let mut gain = [1.; COUNT];
    let shape = pair.decision.shape;
    let time = shape.recovery(phase);
    let relight = if cfg.vanish { 0.815 } else { 0.84 };
    if time >= relight {
        let join = ease((time - relight) / 0.14);
        taut_filament(anchor, mix(anchor, pair.mid, join), pts);
        gain[5..].fill(ease(join * 3.).max(0.045));
        return gain;
    }

    // Only the short held span retracts into the pinch. No triangle connects
    // ring 11 to 12, even when both pieces are in sight at launch.
    let hold = 1. - ease(phase / 0.078);
    for k in 5..12 {
        pts[k] = mix(anchor, pair.mid, hold * ((k - 5) as f32 / 6.));
        gain[k] = hold.max(0.045);
    }
    let hand = if side == 0 { -1. } else { 1. };
    // Keep the crossing on the player's forward axis. Steering the entire
    // X by the lead wrist brings the opposite tips back into the frustum.
    let f = pair.facing;
    let right = v3(f.y, -f.x, 0.);
    let up = v3(0., 0., 1.);
    let eye = pair.body + up * 0.26;
    let lag = if side == lead { 0. } else { 0.024 };
    let cut = ease((phase - 0.01 - lag) / 0.315);
    let close = ease((phase - 0.08) / 0.46);
    let push = ease((phase - 0.025) / 0.48);
    let pull = if cfg.vanish {
        0.
    } else {
        ease((time - 0.51) / 0.32)
    };
    let exit = if cfg.vanish {
        ease((time - 0.48 - lag * 0.4) / 0.17)
    } else {
        0.
    };

    // Points are in metres in the world shared by both eyes. The lower
    // end is closer and stays above ground. The two upper ends travel on
    // opposite sides of the head, with a little depth separation at the X.
    let roll = shape.angle_deg.to_radians() * 0.55;
    let (c, s) = (cos(roll), sin(roll));
    let slope = if cfg.centered {
        0.72
    } else {
        0.46 + 0.36 * close
    };
    let diagonal = (right * c + up * s) * (-hand) + (up * c - right * s) * slope;
    let aim = f - up * 0.087;
    let extent = (1.38 * shape.scale).max(1.34);
    let travel = push * (1. - pull);
    let near = (0.63 + 0.69 * travel)
        .min((pair.eye_height - 0.10).max(0.35) / (0.087 + extent * diagonal.z).max(0.1));
    let far = 1.12 + 1.86 * travel;
    let bias = f * (hand * 0.018);
    let low = eye + (aim - diagonal * extent) * near + bias;
    let high = eye + (aim + diagonal * extent) * far + bias;
    let tail = mix(low, high, exit);
    let tip = mix(low, high, cut * (1. - pull));
    let light =
        (ease(cut * 4.) * (1. - ease((exit - 0.48) / 0.52)) * (1. - ease((pull - 0.69) / 0.31)))
            .max(0.045);
    for j in 12..COUNT {
        let n = j - 12 - usize::from(j > 20) - usize::from(j > 28) - usize::from(j > 37);
        let t = n as f32 / 30.;
        pts[j] = mix(tail, tip, t);
        // Keep the crossing at full width. Taper only the outermost rings.
        gain[j] = (light * (0.23 + 0.77 * ease(t.min(1. - t) * 12.))).max(0.045);
    }
    gain
}

// In the outbound sampling window a collapsed wrist strip and the start
// of the detached diagonal are separated by a real mesh boundary.
pub fn visible_start(pts: &[Vec3; COUNT]) -> usize {
    if pts[5] == pts[11] && pts[11] != pts[12] {
        12
    } else {
        5
    }
}

// The archive has disjoint index ranges bound to joints 0..11,12..28,29..45.
// Never span a break with a triangle or estimate a tangent across a gap.
#[derive(Clone, Copy)]
pub struct Strips {
    peak: [Vec3; COUNT],
    captured: bool,
    last: f32,
}
impl Strips {
    pub const NEW: Self = Self {
        peak: [ZERO; COUNT],
        captured: false,
        last: 0.,
    };
    pub fn render(
        &mut self,
        pair: &Pair,
        cfg: Settings,
        side: usize,
        enabled: bool,
        anchor: Vec3,
        pts: &mut [Vec3; COUNT],
    ) -> [f32; COUNT] {
        let mut gain = self.animate(pair, cfg, side, enabled, anchor, pts);
        for j in [20, 37] {
            let p = mix(pts[j], pts[j + 1], 0.5);
            pts[j] = p;
            pts[j + 1] = p;
            gain[j + 1] = gain[j];
        }
        gain
    }
    fn animate(
        &mut self,
        pair: &Pair,
        cfg: Settings,
        side: usize,
        enabled: bool,
        anchor: Vec3,
        pts: &mut [Vec3; COUNT],
    ) -> [f32; COUNT] {
        let mut gain = [1.; COUNT];
        let old = *pts;
        // Put both cut rings on the same position in continuous poses.
        for (lo, hi, a, b) in [(12, 28, 11., 28.), (29, 45, 28., 45.)] {
            for j in lo..=hi {
                let t = a + (b - a) * ((j - lo) as f32 / 16.);
                let k = (t as usize).min(44);
                pts[j] = mix(old[k], old[k + 1], t - k as f32);
            }
        }
        pts[COUNT - 1] = old[COUNT - 1];
        let motion = pair.decision.motion;
        let Some(lead) = pair.loop_driver.filter(|_| enabled && !pair.drawing) else {
            self.captured = false;
            return gain;
        };
        let shot = pair.strokes[lead];
        let phase = (shot.age / 0.62).clamp(0., 1.);
        if phase < self.last {
            self.captured = false;
        }
        self.last = phase;
        if motion == Motion::Scissors {
            self.captured = false;
            return scissors(pair, cfg, side, lead, phase, anchor, pts);
        }
        if !cfg.vanish {
            return gain;
        }
        let phase = pair.decision.shape.recovery(phase);
        let f = unit(v3(shot.axis.x, shot.axis.y, 0.));
        let r = v3(f.y, -f.x, 0.);
        let z = v3(0., 0., 1.);
        let sign = if side == 0 { -1. } else { 1. };
        let travel = if length(shot.tangent) > 0.2 {
            shot.tangent
        } else {
            r * sign
        };
        let mid = pair.mid;
        let pi = core::f32::consts::PI;
        if phase <= 0.51 || !self.captured {
            self.peak = *pts;
            self.captured = true;
        }
        if phase <= 0.51 {
            return gain;
        }
        // Wind down the distant sections in place, then relight a fresh span from each hand.
        let relight = ease((phase - 0.815) / 0.105);
        let draw = ease((phase - 0.51) / 0.19);
        let end = mid + (mid - anchor) * 0.024;
        for j in 5..12 {
            let u = (j - 5) as f32 / 6.;
            // Bend away from the fingers and fan towards the periphery, with a delayed tip.
            let roll = sin(pi * (phase - 0.18 * u));
            let wrist = anchor
                + travel * (0.48 * u * (1. - u) * roll)
                + r * (sign * (0.15 * u + 1.45 * u * u))
                + f * (0.6 * sin(pi * u) - 0.25 * u)
                - z * (0.22 * u + 0.36 * u * u);
            let whip = mix(self.peak[j], wrist, draw);
            pts[j] = mix(
                whip,
                mix(anchor, end, u * relight),
                ease((phase - 0.53) / 0.115),
            );
            gain[j] = (1. - draw * (0.24 + 0.69 * ease((u - 0.24) / 0.76)))
                * (1. - ease((phase - 0.52) / 0.13))
                + relight
                + 1.05 * ease(1. - (relight - u).abs() * 3.) * sin(pi * relight);
            gain[j] = gain[j].clamp(0.045, 2.18);
        }
        for strip in 0..2 {
            let lo = 12 + 17 * strip;
            let fade = ease((phase - 0.515) / 0.125);
            let center =
                self.peak[lo + 8] + (travel * 1.1 + f * 0.35) * ease((phase - 0.51) / 0.36);
            for j in lo..lo + 17 {
                let mut target = center + (self.peak[j] - self.peak[lo + 8]) * (1. - fade);
                let mut g = 1. - fade;
                if phase >= 0.65 {
                    target = mix(anchor, end, relight);
                    g = ease((phase - 0.91) / 0.08);
                }
                pts[j] = target;
                gain[j] = g.max(0.045);
            }
        }
        // Unroll the same straight span across all three strips before handing it back.
        if phase >= 0.93 {
            let blend = ease((phase - 0.93) / 0.07);
            for j in 5..COUNT {
                let k = j - if j >= 29 {
                    2
                } else if j >= 12 {
                    1
                } else {
                    0
                };
                pts[j] = mix(pts[j], mix(anchor, end, (k - 5) as f32 / 38.), blend);
            }
        }
        gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: Vec3 = v3(0., 1., 0.);
    const HANDS: [Vec3; 2] = [v3(-0.35, 0., 1.2), v3(0.35, 0., 1.2)];
    struct Sim {
        p: Pair,
        w: [Wire; 2],
        cfg: Settings,
        h: f32,
        fixture: Option<Motion>,
    }
    impl Sim {
        fn new(hz: u32) -> Self {
            Self {
                p: Pair::NEW,
                w: [Wire::ZERO; 2],
                cfg: Settings::DEFAULT,
                h: 1. / hz as f32,
                fixture: None,
            }
        }
        // Exercise every renderer with the same input without a runtime selector.
        fn for_motion(motion: Motion, hz: u32) -> Self {
            Self {
                fixture: Some(motion),
                ..Self::new(hz)
            }
        }
        fn step(&mut self, a: [Vec3; 2], held: [bool; 2], carry: Vec3) {
            let [l, r] = &mut self.w;
            self.p
                .advance([l, r], a, [F; 2], held, F, self.h, carry, 5., self.cfg);
            if let Some(motion) = self.fixture {
                if self.p.started(0) || self.p.started(1) {
                    self.p.decision.motion = motion;
                    self.p.decision.shape = SwingShape::measured(motion, 0.7, 0.7, 0.45, 0.);
                }
            }
            for (i, w) in self.w.iter().enumerate() {
                assert_eq!(w.point[0], a[i]);
                for seg in w.point.windows(2) {
                    assert!(finite(seg[1]) && length(seg[1] - seg[0]) <= 5. / 45. + 0.0001);
                }
            }
        }
        fn gap(&self) -> f32 {
            length(self.w[0].point[45] - self.w[1].point[45])
        }
    }
    #[test]
    fn wrist_rotation_and_jitter_do_not_cast() {
        for motion in MOTIONS {
            let mut s = Sim::for_motion(motion, 90);
            for i in 0..180 {
                let sign = if i % 2 == 0 { 1. } else { -1. };
                let [l, r] = &mut s.w;
                s.p.tracked(
                    [l, r],
                    HANDS.map(|v| v + F * (sign * 0.08)),
                    [F * sign; 2],
                    [true; 2],
                    F,
                    s.h,
                    ZERO,
                    5.,
                    s.cfg,
                    HANDS.map(|v| v + F * (sign * 0.01)),
                );
                assert!(!s.p.casting(0) && !s.p.casting(1));
                if i > 40 {
                    assert!(s.p.settled() && s.gap() < 0.00001);
                }
            }
        }
    }
    #[test]
    fn contact_cannot_split_a_returned_span() {
        for motion in MOTIONS {
            for sign in [-1., 1.] {
                let mut s = Sim::for_motion(motion, 90);
                let mut cast = false;
                let mut a = HANDS;
                for i in 0..220 {
                    a[1].x = HANDS[1].x + sign * 0.025 * (i as f32 - 36.).clamp(0., 12.);
                    for plane in &mut s.w[0].planes {
                        plane.position = HANDS[0] + F * 0.125;
                        plane.normal = F;
                        plane.valid = true;
                    }
                    s.step(a, [true; 2], ZERO);
                    cast |= s.p.casting(1);
                }
                assert!(cast && s.p.settled() && s.gap() < 0.00001);
                for side in 0..2 {
                    for (i, &pt) in s.w[side].point.iter().enumerate() {
                        assert!(
                            length(pt - (a[side] + (a[1 - side] - a[side]) * (i as f32 / 90.)))
                                < 0.0001
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn scissors_make_two_straight_independent_strokes() {
        for hz in [45, 72, 90, 120, 144] {
            for centered in [false, true] {
                for vanish in [false, true] {
                    let mut sim = Sim::for_motion(Motion::Scissors, hz);
                    sim.cfg.centered = centered;
                    sim.cfg.vanish = vanish;
                    let mut strips = [Strips::NEW; 2];
                    let mut peak = 0;
                    for k in 0..2 * hz {
                        let mut a = HANDS;
                        a[1].x += (sim.h * k as f32 - 0.4).clamp(0., 0.16) * 2.5;
                        sim.step(a, [true; 2], ZERO);
                        sim.p.body = v3(0., 0., 1.34);
                        let raw = [sim.w[0].point, sim.w[1].point];
                        let mut shown = raw;
                        let phase = sim.p.strokes[1].age / 0.62;
                        assert!(sim.p.render_pair(raw).is_none());
                        for side in 0..2 {
                            let q = &mut shown[side];
                            let gain = strips[side].render(&sim.p, sim.cfg, side, true, a[side], q);
                            assert_eq!(q[0], raw[side][0]);
                            assert!(q.iter().copied().all(finite));
                            assert!(gain.iter().all(|v| v.is_finite() && *v > 0.));
                            for seam in [20, 28, 37] {
                                assert_eq!(q[seam], q[seam + 1]);
                            }
                            if (0.085..0.505).contains(&phase) {
                                assert_eq!(visible_start(q), 12);
                            }
                            if (0.09..0.58).contains(&phase) {
                                let d = unit(q[45] - q[12]);
                                for w in q[12..].windows(2) {
                                    let delta = w[1] - w[0];
                                    if length(delta) > 0.0001 {
                                        assert!(dot(unit(delta), d) > 0.99999);
                                    }
                                }
                            }
                            if (0.36..0.49).contains(&phase) {
                                assert!(q[12].z > 0.05 && q[12].z < 1.6 && q[45].z > 1.6);
                                assert!(q[12].x * q[45].x < 0.);
                                assert!(
                                    (q[12].x / q[12].y).abs() > 1.1
                                        && (q[45].x / q[45].y).abs() > 1.1
                                );
                                assert!(gain[24] > 0.99);
                            }
                        }
                        if (0.36..0.49).contains(&phase) {
                            peak += 1;
                            assert!(length(shown[0][45] - shown[1][45]) > 4.);
                            assert!(shown[0][12].x < 0. && shown[1][12].x > 0.);
                        }
                        assert_eq!(raw, [sim.w[0].point, sim.w[1].point]);
                        if k > hz && sim.p.settled() {
                            assert!(length(shown[0][45] - shown[1][45]) < 0.0001);
                        }
                    }
                    assert!(peak >= 3 && sim.p.settled());
                }
            }
        }
    }
    #[test]
    fn motion_ordinary_swings_cover_the_pool() {
        for (dir, family, expected) in [
            (v3(1., 0., 0.), "horizontal", Motion::Horizontal),
            (v3(-0.7, 0., 0.7), "diagonal", Motion::Diagonal),
            (v3(0., 0., -1.), "down", Motion::Overhead),
            (v3(0., 0., 1.), "up", Motion::Overhead),
            (F, "forward", Motion::Scissors),
        ] {
            let mut p = Pair::NEW;
            let mut count = [0; MOTIONS.len()];
            let mut repeats = 0;
            for _ in 0..4000 {
                let last = p.decision.motion;
                p.choose_motion(1, [ZERO, dir * 1.6], 12.);
                let d = p.decision;
                assert_eq!(family, d.family);
                repeats += usize::from(last == p.decision.motion);
                let mut edge = 0u32;
                let i = d
                    .weights
                    .iter()
                    .position(|&w| {
                        edge += w as u32;
                        d.roll < edge
                    })
                    .unwrap();
                assert_eq!(MOTIONS[i], p.decision.motion);
                count[i] += 1;
            }
            assert!(
                repeats > 2000,
                "{family} should preserve clear repeated gestures"
            );
            assert_eq!(count[3] > 0, matches!(family, "up" | "down"));
            assert_eq!(
                MOTIONS[count.iter().enumerate().max_by_key(|(_, n)| *n).unwrap().0],
                expected
            );
        }
    }

    #[test]
    fn motion_reversals_and_overhead_are_directional() {
        let mut p = Pair::NEW;
        // The two near-horizontal reversals in the December recording.
        for _ in 0..50 {
            for x in [-0.988, 0.987] {
                p.choose_motion(0, [v3(x, 0.10, -0.10) * 1.5, ZERO], 8.);
                assert_eq!(p.decision.motion, Motion::Horizontal);
                assert!(p.decision.shape.angle_deg.abs() <= 14.);
            }
            p.choose_motion(1, [ZERO, F * 2.], 10.);
            assert_ne!(p.decision.motion, Motion::Overhead);
        }
        let mut angles = Vec::new();
        for degrees in [20f32, 45., 70.] {
            let r = degrees.to_radians();
            angles.push(SwingShape::measured(Motion::Diagonal, cos(r), sin(r), 0.5, 0.).angle_deg);
        }
        assert!(angles[0] <= 25.1 && (angles[1] - 45.).abs() < 0.1 && angles[2] >= 64.9);
        let light = SwingShape::measured(Motion::Horizontal, 1., 0., 0., 0.);
        let heavy = SwingShape::measured(Motion::Horizontal, 1., 0., 1., 0.);
        assert!(heavy.scale > light.scale && heavy.recovery(0.64) < light.recovery(0.64));
        for t in [0., 0.4, 0.51, 0.815, 1.] {
            assert_eq!(heavy.recovery(t), t);
        }
        for i in 1..=100 {
            let t = i as f32 / 100.;
            assert!(heavy.recovery(t) > heavy.recovery(t - 0.01));
        }
    }

    fn reversals(p: &[Vec3; COUNT]) -> usize {
        p.windows(3)
            .filter(|s| {
                let a = s[1] - s[0];
                let b = s[2] - s[1];
                dot(a, b) < -0.5 * length(a) * length(b)
            })
            .count()
    }

    #[test]
    fn smooth_reversals_without_moving_wrist_or_tip() {
        let mut p = std::array::from_fn(|i| v3(i as f32 * 0.012, 0., 0.));
        let straight = p;
        soften_bends(&mut p);
        assert_eq!(straight, p);
        for (i, z) in [0., 0.111, 0.021, 0.132, 0.043, 0.054]
            .into_iter()
            .enumerate()
        {
            p[29 + i].z = z;
        }
        let original = p;
        soften_bends(&mut p);
        assert!(reversals(&p) < reversals(&original));
        assert_eq!(p[0], original[0]);
        assert_eq!(p[COUNT - 1], original[COUNT - 1]);
        assert_eq!(p[..26], original[..26]);
        let mut degenerate = [ZERO; COUNT];
        soften_bends(&mut degenerate);
        assert_eq!(degenerate, [ZERO; COUNT]);
    }

    #[test]
    fn smooth_active_join_and_unchanged_contact_points() {
        for hz in [45, 72, 90, 120, 144] {
            for motion in [
                Motion::Horizontal,
                Motion::Diagonal,
                Motion::Scissors,
                Motion::Overhead,
            ] {
                for vanish in [true, false] {
                    let mut sim = Sim::new(hz);
                    sim.cfg.tempo = 0.912;
                    sim.cfg.vanish = vanish;
                    let mut strips = [Strips::NEW; 2];
                    let mut peak = 0;
                    let mut min_cos = 1f32;
                    for k in 0..hz * 2 {
                        let mut a = HANDS;
                        let dir = if motion == Motion::Overhead {
                            v3(0., 0., -1.)
                        } else {
                            v3(1., 0., 0.)
                        };
                        a[1] = a[1] + dir * ((k as f32 * sim.h - 0.4).clamp(0., 0.16) * 2.5);
                        sim.step(a, [true; 2], ZERO);
                        if sim.p.started(1) {
                            sim.p.decision.motion = motion;
                            sim.p.decision.shape =
                                SwingShape::measured(motion, dir.x, dir.z, 1., 0.3);
                        }
                        let raw = [sim.w[0].point, sim.w[1].point];
                        let output = sim.p.render_pair(raw);
                        assert_eq!(raw, [sim.w[0].point, sim.w[1].point]);
                        let phase = sim.p.strokes[1].age / 0.62;
                        let mut shown = output.unwrap_or(raw);
                        for i in 0..2 {
                            assert_eq!(shown[i][0], raw[i][0]);
                            if i == 0 {
                                let src = shown[i];
                                fit_lead(&src, &mut shown[i], 5, output.is_some());
                            }
                            let gain =
                                strips[i].render(&sim.p, sim.cfg, i, true, a[i], &mut shown[i]);
                            assert!(shown[i].iter().all(|v| finite(*v)));
                            assert!(gain.iter().all(|g| g.is_finite()));
                        }
                        if (0.20..0.51).contains(&phase) {
                            peak += 1;
                            if motion == Motion::Scissors {
                                assert!(length(shown[0][45] - shown[1][45]) > 0.8);
                                assert_eq!(visible_start(&shown[0]), 12);
                                continue;
                            }
                            assert_eq!(shown[0][45], shown[1][45]);
                            let d0 = unit(shown[0][45] - shown[0][44]);
                            let d1 = unit(shown[1][44] - shown[1][45]);
                            min_cos = min_cos.min(dot(d0, d1));
                        }
                        if sim.p.settled() {
                            assert!(output.is_none());
                        }
                    }
                    assert!(
                        peak > 5 && min_cos > 0.92,
                        "{motion:?} {hz}Hz, {peak} peak frames, min cosine {min_cos}"
                    );
                    assert!(sim.p.settled());
                }
            }
        }
    }

    // Optional offline check. The recording contains contact points, before
    // fold and skinning. Never treat it as a rendered image or a pose replay.
    #[test]
    #[ignore = "set CVR_WIRE_TRACE to a monowire.csv with recorded swings"]
    fn recorded_launch_reversals() {
        let file = std::fs::read_to_string(std::env::var_os("CVR_WIRE_TRACE").unwrap()).unwrap();
        let mut previous = "";
        let mut start = 0u64;
        let (mut swings, mut samples, mut before, mut after) = (0, 0, 0, 0);
        for row in file.lines().skip(1) {
            let fields: Vec<_> = row.split(',').collect();
            let id = fields[45];
            if id.is_empty() {
                previous = "";
                continue;
            }
            let ms = fields[0].parse::<u64>().unwrap();
            if id != previous {
                swings += 1;
                previous = id;
                start = ms;
                continue;
            }
            if ms.saturating_sub(start) >= 140 || fields[12] != "46" || fields[13] != "46" {
                continue;
            }
            samples += 1;
            let mut numbers = fields[20]
                .split_whitespace()
                .map(|s| s.parse::<f32>().unwrap() * 0.001);
            for _ in 0..2 {
                let mut p = std::array::from_fn(|_| {
                    v3(
                        numbers.next().unwrap(),
                        numbers.next().unwrap(),
                        numbers.next().unwrap(),
                    )
                });
                let original = p;
                before += reversals(&p);
                soften_bends(&mut p);
                after += reversals(&p);
                assert!(p.iter().all(|&v| finite(v)));
                assert_eq!((p[0], p[45]), (original[0], original[45]));
            }
            assert!(numbers.next().is_none());
        }
        println!("{swings} swings, {samples} launch samples, reversals over 120 degrees: {before} -> {after}");
        assert!(samples > 0 && after <= before);
    }

    #[test]
    fn motion_waits_for_cast_then_latches() {
        for hz in [45, 72, 90, 120, 144] {
            for lead in 0..2 {
                let mut sim = Sim::new(hz);
                let mut choice = None;
                for k in 0..2 * hz {
                    let mut a = HANDS;
                    a[lead].x += (sim.h * k as f32 - 0.4).clamp(0., 0.16) * 2.5;
                    sim.step(a, [true; 2], ZERO);
                    if sim.p.decision.id != 0 {
                        assert_eq!(sim.p.decision.id, 1);
                        assert_eq!(sim.p.decision.lead, lead);
                        assert_eq!(sim.p.decision.family, "horizontal");
                        let current = sim.p.decision.motion;
                        assert_eq!(current, *choice.get_or_insert(current));
                    }
                }
                assert!(choice.is_some() && sim.p.settled());
            }
            let mut sim = Sim::new(hz);
            for k in 0..2 * hz {
                let dx = (sim.h * k as f32 - 0.4).clamp(0., 0.16) * 2.;
                sim.step(
                    [HANDS[0] - v3(dx, 0., 0.), HANDS[1] + v3(dx, 0., 0.)],
                    [true; 2],
                    ZERO,
                );
                assert_eq!(sim.p.decision.id, 0);
            }
        }
    }

    #[test]
    fn legacy_controls_cannot_select_another_motion_path() {
        let custom =
            "deploy=triggers\nnative_pose=1\nquick_draw=1\nrecord=1\nreach=0.7\nfar_width=7";
        let cfg = Settings::parse(custom).unwrap();
        let old_keys = "style=original\ndraw=auto\nmode=independent\njoin=0";
        for text in [
            format!("{old_keys}\n{custom}"),
            format!("{custom}\n{old_keys}"),
        ] {
            assert_eq!(Settings::parse(&text), Some(cfg));
        }
        assert!(cfg.record && cfg.native_pose && draw::enabled(cfg));
        assert_eq!((cfg.reach, cfg.far_width), (0.7, 7.));
    }
    #[test]
    fn guide_reappears_only_while_waiting() {
        for hz in [45, 72, 90, 120, 144] {
            let mut hint = DrawHint::NEW;
            let h = 1. / hz as f32;
            for _ in 0..3 {
                for _ in 0..2 * hz - 1 {
                    hint.tick(true, h, 2.);
                    assert!(hint.pulse.is_none());
                }
                let mut max = 0f32;
                for _ in 0..6 * hz {
                    hint.tick(true, h, 2.);
                    if let Some(p) = hint.pulse {
                        assert!((0.0..=1.0).contains(&p));
                        max = max.max(p);
                    }
                }
                assert!(max > 0.999);
                hint.tick(false, h, 2.);
                assert!(hint.pulse.is_none());
            }
            hint.tick(true, 0.5, 2.);
            assert!(hint.pulse.is_none());
            for _ in 0..3 * hz {
                hint.tick(true, h, 0.);
            }
            assert!(hint.pulse.is_none());
        }
        assert_eq!(Settings::parse("draw_hint_delay=2").unwrap().hint_delay, 2.);
    }
    #[test]
    fn held_filament_is_straight_and_joined() {
        for anchor in [HANDS[0], HANDS[1], v3(0.28, 0.12, 1.08)] {
            let mid = v3(0., 0., 1.2);
            let mut pts = [ZERO; COUNT];
            taut_filament(anchor, mid, &mut pts);
            let axis = unit(mid - anchor);
            for p in &pts[5..] {
                let delta = *p - anchor;
                assert!(length(delta - axis * dot(delta, axis)) < 0.00001);
            }
            for i in [11, 20, 28, 37] {
                assert!(length(pts[i] - pts[i + 1]) < 0.00001);
            }
            assert!(dot(pts[45] - mid, axis) > 0.001);
        }
    }
    #[test]
    fn thread_meets_the_outlet() {
        let mut a = [ZERO; COUNT];
        let mut g = [0.; COUNT];
        let slot = HANDS[0];
        let out = v3(0., 0., 1.);
        hint_shape(slot, out, F, &mut a, &mut g);
        assert!(length(a[0] - slot) < 0.00001);
        for k in [11, 20, 28, 37] {
            assert!(length(a[k] - a[k + 1]) < 0.00001);
        }
        assert!(length(a[45] - slot) < 0.04);
    }
    #[test]
    fn turn_flushes_cast_history_but_keeps_deployment() {
        assert_eq!(turn_deadline(501, 0., 0.), None);
        assert_eq!(turn_deadline(501, -0.5, 0.), Some(621));
        assert_eq!(turn_deadline(501, 0., 45.), Some(671));
        assert!(turn_blocked(620, 621));
        assert!(!turn_blocked(621, 621));
        for hz in [45, 72, 90, 120, 144] {
            let mut s = Sim::new(hz);
            s.cfg.trigger_scale = 0.90;
            for _ in 0..hz {
                s.step(HANDS, [true; 2], ZERO);
            }
            let mut a = HANDS;
            for i in 0..hz {
                s.p.turning = true;
                a[1].x = if i % 2 == 0 { 0.64 } else { 0.1 };
                s.step(a, [true; 2], ZERO);
                assert_eq!(s.p.decision.id, 0);
                assert_eq!(s.p.distance(1), 0.);
                assert_eq!(s.w[1].deployed, 1.);
            }
            s.p.turning = false;
            for _ in 0..hz / 3 {
                s.step(a, [true; 2], ZERO);
                assert_eq!(s.p.decision.id, 0);
            }
            for _ in 0..hz / 6 {
                a[1].x += 2.6 * s.h;
                s.step(a, [true; 2], ZERO);
            }
            assert_eq!(s.p.decision.id, 1);
            let age = s.p.strokes[1].age;
            s.p.turning = true;
            a[1].x -= 0.5;
            s.step(a, [true; 2], ZERO);
            assert!(s.p.strokes[1].age > age && s.p.strokes[1].age < 0.62);
            assert_eq!(s.p.decision.id, 1);
        }
    }
    #[test]
    fn rumble_only_during_outward_draw() {
        let mut p = Pickup::NEW;
        for (span, moving) in [
            (0.1, false),
            (0.14, true),
            (0.14, false),
            (0.12, false),
            (0.28, true),
            (0.37, false),
        ] {
            p.update(true, 0.10, span, 0.012);
            assert_eq!(p.moving, moving);
        }
        p.update(false, 0., 0., 0.012);
        assert!(!p.moving);
        let cfg = Settings::parse("trigger_scale=0.9\ntempo=0.912\npull_rumble=0.14").unwrap();
        assert_eq!(
            (cfg.trigger_scale, cfg.tempo, cfg.pull_rumble),
            (0.9, 0.912, 0.14)
        );
    }
    #[test]
    fn thread_reaches_pinch_before_the_left_fist_closes() {
        let slot = v3(1., 0.5, 1.);
        let pinch = slot + v3(0.125, -0.02, 0.015);
        for hz in [45, 72, 90, 120, 144] {
            for speed in [0.05, 0.7, 3.2] {
                let mut pickup = Pickup::NEW;
                let dt = 1. / hz as f32;
                pickup.update(true, 0.09, 0.14, dt);
                for _ in 0..hz {
                    pickup.update(true, 0.14, 0.14, dt);
                    assert_eq!(pickup.start(slot, pinch), slot);
                    assert_eq!(pickup.finger_weight(0, 1.), 0.);
                    assert_eq!(pickup.finger_weight(1, 1.), 1.);
                }
                let mut paused = pickup;
                paused.update(true, 0.27, 0.27, dt);
                let half = paused.finger_weight(0, 1.);
                assert!(half < 0.1);
                for _ in 0..hz {
                    paused.update(true, 0.27, 0.27, dt);
                    assert_eq!(paused.finger_weight(0, 1.), half);
                    assert!(!paused.ready);
                }
                let mut previous = 0.;
                for i in 1..=hz * 5 {
                    let span = 0.14 + i as f32 * dt * speed;
                    pickup.update(true, span, span, dt);
                    let weight = pickup.finger_weight(0, 1.);
                    assert!((previous..=1.).contains(&weight));
                    if weight >= 0.33 {
                        assert_eq!(pickup.start(slot, pinch), pinch);
                    }
                    if weight > 0. {
                        assert!(pickup.feed() > 0.68);
                    }
                    previous = weight;
                    if span >= 0.36 {
                        break;
                    }
                    // Relaxing inward or stopping midway cannot close the fist further.
                    pickup.update(true, span, span - 0.005, dt);
                    assert_eq!(pickup.finger_weight(0, 1.), weight);
                }
                assert_eq!(previous, 1.);
                pickup.update(false, 0., 0., dt);
                assert!(!pickup.latched);
                assert_eq!(pickup.finger_weight(0, 0.7), 0.7);
            }
        }
    }
    #[test]
    fn left_slot_capture_draw_and_release() {
        for hz in [45, 72, 90, 120, 144] {
            let mut pickup = Pickup::NEW;
            let mut sim = Sim::new(hz);
            pickup.update(true, 0.6, 0.65, sim.h);
            assert!(!pickup.latched);
            pickup.update(true, 0.12, 0.16, sim.h);
            assert!(pickup.latched && !pickup.ready);
            assert_eq!(pickup.start(ZERO, F), ZERO);
            for k in 0..hz {
                let x = 0.16 + (k as f32 * sim.h * 2.8).min(0.5);
                pickup.update(true, x, x, sim.h);
                sim.p.drawing = !pickup.ready;
                sim.step([ZERO, v3(x, 0., 0.)], [true; 2], ZERO);
                assert!(sim.gap() < 0.0001 && sim.p.decision.id == 0);
            }
            assert!(pickup.ready && pickup.start(ZERO, F) == F);
            for k in 0..hz / 5 {
                sim.step(
                    [ZERO, v3(0.66, k as f32 * sim.h * 2.6, 0.)],
                    [true; 2],
                    ZERO,
                );
            }
            assert_ne!(sim.p.decision.id, 0);
            pickup.update(false, 0.5, 0.6, sim.h);
            assert!(!pickup.latched && !pickup.ready);
        }
    }
    #[test]
    fn three_distinct_shapes_keep_both_endpoints() {
        let mut shapes = [[ZERO; COUNT]; 3];
        for (i, motion) in [Motion::Horizontal, Motion::Diagonal, Motion::Scissors]
            .into_iter()
            .enumerate()
        {
            let mut sim = Sim::for_motion(motion, 90);
            for k in 0..180 {
                let mut a = HANDS;
                a[1].x += (k as f32 * sim.h - 0.4).clamp(0., 0.16) * 2.5;
                sim.step(a, [true; 2], ZERO);
                for side in 0..2 {
                    let before = sim.w[side].point;
                    let mut shown = before;
                    sim.p.fold(side, &mut shown);
                    assert!(shown.iter().all(|&p| finite(p)));
                    assert_eq!(shown[0], before[0]);
                    assert_eq!(shown[COUNT - 1], before[COUNT - 1]);
                    if sim.p.settled() {
                        assert_eq!(before, shown);
                    }
                    if k == 78 && side == 1 {
                        shapes[i] = shown;
                    }
                }
            }
        }
        for i in 0..3 {
            assert!(length(shapes[i][12] - shapes[(i + 1) % 3][12]) > 0.3);
        }
    }
    #[test]
    fn core_preserves_apparent_diameter() {
        for d in [1.4, 2., 3., 4., 5., 6.] {
            assert!((width(d, 6.4) * 0.0026 / d - 0.00416).abs() < 0.00001);
        }
        assert_eq!(width(0.95, 6.4), 1.);
        assert_eq!(width(15., 6.4), width(6., 6.4));
        assert!(!Settings::parse("scissors=sweep").unwrap().centered);
        assert!(Settings::parse("scissors=lunge").unwrap().centered);
    }
    #[test]
    fn width_is_radial_and_near_field_is_untouched() {
        assert_eq!(width(0.94, 2.2), 1.);
        assert_eq!(width(5., 2.2), 2.2);
        assert_eq!(width(5., 1.), 1.);
        let mut last = 1.;
        for i in 0..501 {
            let w = width(i as f32 * 0.01, 2.2);
            assert!(w >= last && w - last < 0.015);
            assert_eq!(radial(w, F), [w, 1., w]);
            last = w;
        }
    }
    #[test]
    fn recovery_finishes_without_a_last_frame_jump() {
        for motion in MOTIONS {
            for hz in [45, 72, 90, 120, 144] {
                let mut s = Sim::for_motion(motion, hz);
                let mut last = [ZERO; COUNT];
                let mut returning = false;
                let mut done = false;
                for k in 0..hz * 2 {
                    let mut a = HANDS;
                    a[1].x += (k as f32 * s.h - 0.4).clamp(0., 0.16) * 2.5;
                    s.step(a, [true; 2], ZERO);
                    let mut shown = s.w[1].point;
                    s.p.fold(1, &mut shown);
                    if !s.p.settled() && k as f32 * s.h > 0.63 {
                        returning = true;
                    }
                    if returning && s.p.settled() {
                        let jump = (0..COUNT)
                            .map(|j| length(shown[j] - last[j]))
                            .fold(0f32, f32::max);
                        assert!(jump < 0.08, "{motion:?} {hz}Hz {jump}m");
                        done = true;
                        break;
                    }
                    last = shown;
                }
                assert!(done);
            }
        }
    }
    #[test]
    fn strip_seams_and_recovery() {
        for motion in MOTIONS {
            for hz in [45, 72, 90, 120, 144] {
                for vanish in [false, true] {
                    let mut sim = Sim::for_motion(motion, hz);
                    sim.cfg.vanish = vanish;
                    let mut sections = [Strips::NEW; 2];
                    let mut dimmed = false;
                    for k in 0..hz * 2 {
                        let mut a = HANDS;
                        a[1].x += (k as f32 * sim.h - 0.4).clamp(0., 0.16) * 2.5;
                        sim.step(a, [true; 2], ZERO);
                        for side in 0..2 {
                            let mut shown = sim.w[side].point;
                            sim.p.fold(side, &mut shown);
                            let g = sections[side]
                                .render(&sim.p, sim.cfg, side, true, a[side], &mut shown);
                            assert!(shown.iter().all(|&x| finite(x)));
                            assert!(g.iter().all(|v| v.is_finite() && *v > 0. && *v < 2.3));
                            let gap = length(shown[12] - shown[11]);
                            if g[30] < 0.15 {
                                dimmed = true;
                            }
                            if sim.p.settled() || k == 2 * hz - 1 {
                                assert!(gap < 0.0001 && length(shown[29] - shown[28]) < 0.0001);
                                assert_eq!(g, [1.; COUNT]);
                            }
                        }
                    }
                    assert_eq!(dimmed, vanish || motion == Motion::Scissors);
                }
            }
        }
    }
    #[test]
    fn lunge_seams_and_blackout() {
        for motion in MOTIONS {
            let mut s = Sim::for_motion(motion, 90);
            s.cfg.centered = true;
            let mut strips = [Strips::NEW; 2];
            let mut dark = 0;
            let mut peak = false;
            for k in 0..165 {
                let mut a = HANDS;
                a[1].x += (k as f32 * s.h - 0.4).clamp(0., 0.16) * 2.5;
                s.step(a, [true; 2], ZERO);
                s.p.body = v3(0., 0., 1.2);
                for i in 0..2 {
                    let mut shown = s.w[i].point;
                    s.p.fold(i, &mut shown);
                    let gain = strips[i].render(&s.p, s.cfg, i, true, a[i], &mut shown);
                    let phase = s.p.strokes[1].age / 0.62;
                    if phase > 0.3 && phase < 0.49 {
                        peak = true;
                        if motion == Motion::Scissors {
                            assert!(shown[12].x * shown[45].x < 0. && shown[45].y > 2.0);
                        }
                        assert_eq!(shown[20], shown[21]);
                        assert_eq!(shown[37], shown[38]);
                    }
                    if phase > 0.66 && phase < 0.81 {
                        assert!(gain[5..].iter().all(|&x| x < 0.06));
                        dark += 1;
                    }
                }
            }
            assert!(peak && dark >= 14);
        }
    }
    #[test]
    fn config() {
        assert!(!Settings::DEFAULT.record);
        assert!(Settings::parse("record=1\r\n").unwrap().record);
        assert!(Settings::parse("").is_none());
        assert!(Settings::parse("# unfinished\n[wire]").is_none());
        assert!(Settings::parse("tempo=1\nunknown=1").is_none());
        assert!(Settings::parse("reach=NaN").is_none());
        let c = Settings::parse("reach=7\ntempo=0.1").unwrap();
        assert_eq!((c.reach, c.tempo), (1., 0.65));
    }
    #[test]
    fn menu_only_when_stowed() {
        assert!(stowed(false, [0.; 2]));
        assert!(!stowed(true, [0.; 2]));
        for active in [[0., 0.01], [0.2, 0.], [1., 1.], [f32::NAN, 0.]] {
            assert!(!stowed(false, active));
        }
    }
    #[test]
    fn rejects_malformed_frame_lengths() {
        let n = COUNT as f32;
        assert_eq!(
            frame_counts([3., n, n, 2.], 10 + 2 * COUNT),
            Some([COUNT; 2])
        );
        assert_eq!(frame_counts([3., 0., 0., 2.], 10), Some([0; 2]));
        assert_eq!(frame_counts([3., n, n, 2.], 9 + 2 * COUNT), None);
        for bad in [n + 1., -1., 1.5, f32::NAN, f32::INFINITY, f32::MAX] {
            assert_eq!(frame_counts([3., bad, n, 2.], usize::MAX), None);
            assert_eq!(frame_counts([3., n, bad, 2.], usize::MAX), None);
        }
    }
    #[test]
    fn grips() {
        for bits in 0u32..16 {
            let raw = (0..4).fold(0u32, |v, i| v | (((bits >> i) & 1) * 255 << (8 * i)));
            let t = [bits & 4 != 0, bits & 8 != 0];
            assert_eq!(buttons(true, true, true, raw), [t[0] && t[1]; 2]);
            assert_eq!(buttons(false, false, true, raw), [false; 2]);
            assert_eq!(buttons(true, false, true, raw), t);
            assert_eq!(
                buttons(true, false, false, raw),
                [bits & 1 != 0, bits & 2 != 0]
            );
        }
        assert_eq!(buttons(true, true, true, 0x807fffff), [false; 2]);
        assert_eq!(buttons(true, true, true, 0x80800000), [true; 2]);
        assert!(!Settings::parse("deploy=grips").unwrap().triggers);
        for motion in MOTIONS {
            let mut s = Sim::for_motion(motion, 90);
            for _ in 0..30 {
                s.step(HANDS, [true, false], ZERO);
            }
            assert_eq!(s.w[0].deployed, 0.);
            for _ in 0..30 {
                s.step(HANDS, [true, true], ZERO);
            }
            assert!(s.gap() < 0.0001);
            for _ in 0..12 {
                s.step(HANDS, [false, true], ZERO);
            }
            assert_eq!((s.w[0].deployed, s.w[1].deployed), (0., 0.));
        }
    }
    #[test]
    fn spread_is_a_hold() {
        for motion in MOTIONS {
            let mut s = Sim::for_motion(motion, 90);
            for i in 0..90 {
                let x = 0.15 + 0.02 * (i as f32 - 25.).clamp(0., 18.);
                s.step([v3(-x, 0., 1.), v3(x, 0., 1.)], [true, true], ZERO);
                assert!(!s.p.casting(0) && !s.p.casting(1));
                if i > 20 {
                    assert!(s.gap() < 0.001);
                }
            }
        }
    }
    #[test]
    fn sweeps() {
        for motion in MOTIONS {
            for hz in [45, 60, 72, 80, 90, 120, 144] {
                let mut s = Sim::for_motion(motion, hz);
                let mut peak = 0f32;
                let mut after = 0f32;
                let mut last = ZERO;
                let mut arc_width = [0f32; 2];
                let mut active = false;
                for i in 0..hz * 2 {
                    let t = i as f32 * s.h;
                    let mut a = HANDS;
                    a[1].x += (t - 0.4).clamp(0., 0.16) * 2.5;
                    s.step(a, [true, true], ZERO);
                    let tip = s.w[1].point[45];
                    peak = peak.max(length(tip - a[1]));
                    if t > 0.59 && t < 0.73 {
                        after += length(tip - last);
                    }
                    if t > 0.3 {
                        assert!(s.gap() < 0.0002, "{}", s.gap());
                        arc_width[0] = arc_width[0].min(tip.x);
                        arc_width[1] = arc_width[1].max(tip.x);
                    }
                    if s.p.casting(1) {
                        active = true;
                    }
                    assert!(!s.p.casting(0));
                    last = tip;
                }
                println!(
                    "{motion:?} {hz}Hz peak {peak:.2} m, follow {after:.2} m, x {arc_width:?}"
                );
                assert!(peak > 2.65 && peak <= 5.001 && active && after > 0.12);
                assert!(s.gap() < 0.001 && !s.p.casting(1));
            }
        }
    }
    #[test]
    fn carry_and_tracking_reset() {
        for motion in MOTIONS {
            let mut s = Sim::for_motion(motion, 72);
            let delta = v3(0.06, 0.04, 0.);
            for i in 0..100 {
                s.step(HANDS.map(|v| v + delta * i as f32), [true, true], delta);
                assert!(!s.p.casting(0) && !s.p.casting(1));
            }
            s.step(HANDS, [true, true], ZERO);
            assert!(!s.p.casting(0));
            s.h = 0.3;
            s.step(HANDS, [true, true], ZERO);
            assert!(!s.p.casting(1));
            let [l, r] = &mut s.w;
            s.p.advance(
                [l, r],
                HANDS,
                [F; 2],
                [true, true],
                F,
                f32::NAN,
                ZERO,
                5.,
                s.cfg,
            );
            assert!(!s.w[0].valid && !s.w[1].valid);
        }
    }
}

#[cfg(test)]
mod menu_tests {
    use super::Settings;

    #[test]
    fn speed_edits_preserve_comments_encoding_and_the_last_key_wins() {
        let original = "\u{feff}tempo=0.8\r\n# tempo=1\r\ntempo  =  0.912 \t; speed\r\nrecord=1\r\n";
        let result = Settings::with_tempo(original, 1.15).unwrap();
        assert_eq!(result, original.replace("0.912", "1.150"));
        let mut expected = Settings::parse(original).unwrap();
        expected.tempo = 1.15;
        assert_eq!(Settings::parse(&result), Some(expected));
        assert_eq!(Settings::with_tempo("\u{feff}tempo=1", 0.912).unwrap(), "\u{feff}tempo=0.912");
        assert_eq!(Settings::with_tempo("record=1", 1.).unwrap(), "record=1\ntempo=1.000\n");
        assert!(Settings::with_tempo("tempo=1", f32::NAN).is_none());
        assert!(Settings::with_tempo("tempo=1", 1.501).is_none());
    }

    #[test]
    fn speed_saves_round_trip_and_refuse_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("wire-speed-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("monowire.ini");
        for speed in [0.65, 1.5, 0.912] {
            let saved = Settings::save_tempo(&path, speed).unwrap();
            assert_eq!(saved.tempo, speed);
            assert_eq!(Settings::from_file(&path), Some(saved));
        }
        for bad in ["tempo=bad\n", "other_key=1\n", "", &"#".repeat(16 * 1024 + 1)] {
            std::fs::write(&path, bad).unwrap();
            assert!(Settings::save_tempo(&path, 1.).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
