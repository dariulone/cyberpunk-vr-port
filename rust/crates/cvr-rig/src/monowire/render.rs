//! Visual paths for a pair of filaments. Combat continues to use the solver points.
use super::{Motion, Pair, Settings, ZERO, ease, envelope, mix};
use crate::wire::{COUNT, Vec3, dot, length, unit, v3};
use cvr_body::cmath::{cos, sin};

// Preserve near-field exposure and increase the projected area of the emissive core.
pub fn width(distance: f32, peak: f32) -> f32 {
    if !distance.is_finite() {
        return 1.;
    }
    // For the 2.6 mm core hold angular diameter beyond 1.4 m, up to 6 m.
    // Values up to 4.5 cap the boost for a thinner appearance.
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

// Coincident end rings on the two sides of a mesh boundary share one distance.
fn ring(i: usize) -> usize {
    i - usize::from(i > 11) - usize::from(i > 20) - usize::from(i > 28) - usize::from(i > 37)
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
        let k = ring(i);
        let t = k as f32 / 41.;
        pts[i] = slot + out * (0.029 * t - 0.012 * t * t) + along * (0.025 * t * t);
        gain[i] = 0.56 - 0.22 * ease((t - 0.66) / 0.34);
    }
}

// Exact strand from the pinch through the midpoint, with matching seam
// rings and a small overlap so the two end caps do not open a center gap.
pub fn taut_filament(anchor: Vec3, mid: Vec3, pts: &mut [Vec3; COUNT]) {
    let half = mid - anchor;
    let end = mid + unit(half) * length(half).min(0.0015);
    for i in 5..COUNT {
        let n = ring(i) - 5;
        pts[i] = mix(anchor, end, n as f32 / 36.);
    }
}

// Only fair isolated reversals. The source points are also used by combat and must
// never be overwritten. Cosine thresholds correspond to bends of 50 to 100 degrees.
pub(super) fn soften_bends(points: &mut [Vec3; COUNT]) {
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
    // Work on copies together, before the wrist lead, strip seams and vanish.
    pub fn render_pair(&self, mut arms: [[Vec3; COUNT]; 2]) -> Option<[[Vec3; COUNT]; 2]> {
        let lead = self.lead_hand?;
        let motion = self.decision.motion;
        if self.drawing
            || !matches!(
                motion,
                Motion::Horizontal | Motion::Diagonal | Motion::Overhead
            )
        {
            return None;
        }
        let phase = self.strokes[lead].phase();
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

    // Fold the visible strand without moving the contact path.
    // Alternating signs across the two hands keep the outgoing and returning arcs distinct.
    pub fn fold(&self, side: usize, points: &mut [Vec3; COUNT]) {
        let Some(lead) = self.lead_hand else { return };
        let shape = self.decision.shape;
        let motion = self.decision.motion;
        if matches!(motion, Motion::Idle | Motion::Scissors) {
            return;
        }
        let axis = self.strokes[lead].axis;
        let right = unit(v3(axis.y, -axis.x, 0.));
        let up = v3(0., 0., 1.);
        let phase = self.strokes[lead].phase();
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
        let tilt = if self.decision.down { -tilt } else { tilt };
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
                    let lift = if self.decision.down { -1. } else { 1. };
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
    let slope = 0.46 + 0.36 * close;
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

// Five mesh strips form three moving sections. Seams at 20 and 37 always stay joined.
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
        let Some(lead) = pair.lead_hand.filter(|_| enabled && !pair.drawing) else {
            self.captured = false;
            return gain;
        };
        let shot = pair.strokes[lead];
        let phase = (shot.phase()).clamp(0., 1.);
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
