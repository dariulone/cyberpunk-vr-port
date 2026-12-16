//! Continuous wrist planes for the two 46-joint strips.
//! The solver owns the geometry used by the renderer and by contact sampling.
use super::render::{CROWN_INSET, TIP_SEGMENTS, round_tip};
use super::{Pair, STROKE_SECONDS, Settings, Stroke, ZERO, ease, mix};
use crate::wire::{COUNT, Vec3, Wire, dot, finite, length, unit, v3};
use cvr_body::cmath::{cos, exp, sin};

const TIP: usize = COUNT - 1;

impl Stroke {
    fn recent(&self) -> Vec3 {
        let mut chord = ZERO;
        let mut left = 0.064_f32;
        for offset in 1..=self.periods.len() {
            let k = (self.cursor + self.periods.len() - offset) % self.periods.len();
            let period = self.periods[k];
            if period <= 0. || left <= 0. {
                break;
            }
            chord = chord + self.samples[k] * (left.min(period) / period);
            left -= period;
        }
        chord
    }

    pub(super) fn outward_or_across(&self, motion: Vec3, forward: Vec3, cfg: Settings) -> bool {
        // Signed depth relative to the facing plane. Radial distance to the
        // chest would misclassify the first half of a wide cross-body slice.
        // Confirm with fresh samples so the filtered wind-up cannot launch on
        // the way back. A transverse reversal is allowed during the same sweep.
        let chord = self.recent();
        if self.recovery_left > 0. {
            // Moving back along an opening span is usually gathering the
            // loop, even if the controllers are still travelling forward.
            if dot(motion, self.spread_out) < -0.22 * length(motion)
                || dot(chord, self.spread_out) < -0.22 * length(chord)
            {
                return false;
            }
            // Demand a little more speed and fresh travel only on a rapid
            // follow-up. A positive sideways reversal can still chain.
            let recent = ease(self.recovery_left / 0.19);
            if length(motion) * cfg.sensitivity < (1.32 + 0.49 * recent) * cfg.trigger_scale
                || length(chord) < cfg.travel * cfg.trigger_scale * (0.40 + 0.39 * recent)
                || dot(chord, forward) < (-0.45 + 0.28 * recent) * length(chord)
            {
                return false;
            }
        }
        length(chord) > cfg.travel * cfg.trigger_scale * 0.40
            && dot(chord, motion) > 0.
            && dot(motion, forward) >= -0.45 * length(motion)
            && dot(chord, forward) >= -0.45 * length(chord)
    }
}

#[derive(Clone, Copy)]
struct Sweep {
    forward: Vec3,
    direction: Vec3,
    speed: f32,
}

impl Sweep {
    const NEW: Self = Self {
        forward: ZERO,
        direction: ZERO,
        speed: 0.,
    };

    fn track(&mut self, s: &Stroke, motion: Vec3, facing: Vec3, dt: f32) {
        // Use the short chord to catch a change of incline during acceleration.
        // Freeze before extension. A braking wrist must not tow the far tip back.
        if s.age > 0.105 || length(motion) < 0.001 {
            return;
        }
        let chord = s.recent();
        let v = if length(chord) > 0.035 && dot(chord, motion) > 0. {
            unit(unit(motion) * 0.38 + unit(chord) * 0.62)
        } else {
            unit(motion)
        };
        if s.age == 0. {
            *self = Self {
                forward: facing,
                direction: v,
                speed: length(motion),
            };
        } else if dot(v, self.direction) > 0.25 {
            let follow = (1. - exp(-dt / 0.021)) * (1. - ease(s.age / 0.105));
            self.direction = unit(mix(self.direction, v, follow));
            self.speed = self.speed.max(length(motion));
        }
    }

    fn strength(self) -> f32 {
        ease((self.speed - 0.85) / 2.45)
    }

    // A forward solo cast aims the whole loop along the measured wrist
    // motion from the first frame. Keep the travelling bend relative to the
    // crown. Fade the correction out for a transverse slice.
    fn lasso(self, t: f32, reach: f32) -> [Vec3; COUNT] {
        let mut path = self.path(t, reach);
        let forward = dot(self.direction, self.forward);
        let weight = ease((forward - 0.15) / 0.42);
        let lateral = self.direction - self.forward * forward;
        if weight == 0. || length(lateral) < 1e-5 || length(path[TIP]) < 1e-5 {
            return path;
        }

        // Rotate every joint together in the swing plane. This keeps segment
        // lengths and curvature intact, including on the way back.
        let side = unit(lateral);
        // Aim the rounded crown seen in the headset. Its centre sits a
        // little behind the last joint when the bend reaches the far end.
        let from = unit(mix(path[TIP], path[TIP - TIP_SEGMENTS], CROWN_INSET));
        let to = unit(mix(from, self.direction, weight));
        let c = dot(from, to);
        let s = dot(from, self.forward) * dot(to, side) - dot(from, side) * dot(to, self.forward);
        for p in &mut path {
            let quarter_turn = side * dot(*p, self.forward) - self.forward * dot(*p, side);
            *p = *p * c + quarter_turn * s;
        }
        path
    }

    fn across(self) -> Vec3 {
        self.direction - self.forward * dot(self.direction, self.forward)
    }

    // Use the shared component of two timely sweeps, not their common
    // forward thrust. Crossing and staggered strokes keep their own snap.
    fn alignment([l, r]: [Self; 2], delay: f32) -> f32 {
        let (a, b) = (l.across(), r.across());
        ease((dot(unit(a), unit(b)) - 0.38) / 0.45)
            * ease((length(a).min(length(b)) - 0.125) / 0.235)
            * (1. - ease((delay - 0.125) / 0.165))
    }

    // A free end has to catch up with the wrist. Move a single reverse
    // bend, drive and recoil along the strand. Integrate tangent angles
    // instead of displacing points so no joint stretches or folds back.
    fn whip(self, t: f32, reach: f32, alignment: f32, travel: Vec3) -> [Vec3; COUNT] {
        let lateral = self.across();
        let side = unit(lateral);
        let drive = self.strength();
        let swing = ease(length(lateral) / 0.73) * (0.83 + 0.22 * drive);
        let bend = 0.87 + 0.20 * drive;
        // Hold back some of the actual wrist displacement while feeding
        // out wire. The bend unwinds from the wrist toward the free end.
        let lag_angle = 0.94 * dot(travel, side).clamp(0., 0.95) / reach.max(2.5)
            * (1. - ease((t - 0.47) / 0.21));
        let plane = ease(length(lateral) / 0.16);
        let ds = reach * (0.88 + 0.12 * drive) / TIP as f32;
        let mut path = [ZERO; COUNT];
        for k in 1..COUNT {
            let u = (k as f32 - 0.5) / TIP as f32;
            // Let the free end trail the wrist briefly. Wider pulses keep
            // the main arc broad and the small trailing recoil subdued.
            let lag = t - (0.123 + 0.383 * u);
            let pulse = |x: f32| 1. - ease(x.abs());
            let wave = bend
                * (-0.72 * pulse((lag + 0.079) / 0.186) + 0.76 * pulse((lag - 0.098) / 0.194)
                    - 0.205 * pulse((lag - 0.251) / 0.211));
            let base = swing * (-0.13 + 1.08 * ease((t + 0.04 - 0.26 * u) / 0.40));
            // Ease into the steepest part of the bend. A hard angle cap
            // creates a flat spot that snaps free as the crest moves on.
            let raw = base + plane * wave;
            let excess = (raw - 1.).max(0.);
            let mut angle = raw - excess * excess / (0.5 + excess);
            if alignment > 0. {
                // One smooth, opposing bow. Turning the tangent only once
                // leaves a section in front even as both hands finish rising.
                let follow = ease((t - 0.40 - 0.175 * u) / 0.40);
                let bow = -(0.74 + 0.13 * drive) * cos(core::f32::consts::PI * u);
                let delayed = bow * (1. - 0.96 * follow) + 0.97 * follow - lag_angle;
                angle += (delayed - angle) * alignment;
            }
            // An almost straight thrust has no reliable side. Keep a
            // smaller vertical wave instead of amplifying tracking noise.
            let dir = self.forward * cos(angle) + side * sin(angle);
            let tangent = if plane < 1. {
                unit(dir + v3(0., 0., 0.54 * wave * (1. - plane)))
            } else {
                dir
            };
            path[k] = path[k - 1] + tangent * ds;
        }
        path
    }

    // Integrate unit tangents, delaying the same turn down the length of the
    // filament. One bend travels outward. A nearly axial thrust has almost no
    // transverse amplitude, so tracking noise cannot pick a random slash.
    fn path(self, t: f32, reach: f32) -> [Vec3; COUNT] {
        let lateral = self.across();
        let side = unit(lateral);
        let amplitude = ease(length(lateral) / 0.73) * (0.90 + 0.22 * self.strength());
        let ds = reach * (0.88 + 0.12 * self.strength()) / TIP as f32;
        let mut path = [ZERO; COUNT];
        for k in 1..COUNT {
            let u = (k as f32 - 0.5) / TIP as f32;
            let turn = ease((t + 0.045 - 0.30 * u) / 0.46);
            let theta = amplitude * (-0.25 + 1.31 * turn);
            path[k] = path[k - 1] + (self.forward * cos(theta) + side * sin(theta)) * ds;
        }
        path
    }
}

// Two nearly simultaneous, forward-opening wrists keep a common front edge.
// Derive its plane and breadth once, in world space. Looking at either end
// during the stroke must never drag it back into the centre of the view.
#[derive(Clone, Copy)]
struct WideLoop {
    axis: Vec3,
    right: Vec3,
    width: f32,
    depth: f32,
}

impl WideLoop {
    fn from_hands(hands: [Sweep; 2], span: Vec3) -> Option<Self> {
        let [l, r] = hands;
        let f = unit(l.forward + r.forward);
        let right = v3(f.y, -f.x, 0.);
        let left_out = -dot(l.direction, right);
        let right_out = dot(r.direction, right);
        let opening = (left_out + right_out) * 0.5;
        let fl = dot(l.direction, f);
        let fr = dot(r.direction, f);
        // The common motion aims the loop. The difference between the
        // two wrists rolls its front edge, including an oblique spread
        // with very little forward travel.
        let shear = r.direction.z - l.direction.z;
        let oblique = opening > 0.30 && shear.abs() > 0.35;
        if dot(span, right) < 0.04
            || left_out.min(right_out) < -0.035
            || opening < 0.07
            || (fl.min(fr) < 0.15 && (!oblique || fl + fr < -0.24))
            || (!oblique && l.direction.z.abs().max(r.direction.z.abs()) > 0.79)
        {
            return None;
        }
        let up = v3(0., 0., 1.);
        // Project the span a short distance into the motion. This keeps
        // both hand height and relative velocity meaningful at launch.
        let slope = (span.z + 0.30 * shear) / (dot(span, right) + 0.60 * opening);
        let direction_weight = 0.65 * ease(opening / 0.42) * ease(shear.abs() / 0.65);
        let roll = (slope + direction_weight * (shear / (2. * opening) - slope)).clamp(-1.73, 1.73);
        let lift = ((l.direction.z + r.direction.z) / (fl + fr).max(0.95)).clamp(-0.85, 0.85);
        let axis = unit(f + unit(up - right * roll) * lift);
        let right = unit(right + up * roll);
        let strength = (l.strength() + r.strength()) * 0.5;
        Some(Self {
            axis,
            right,
            width: 0.45 + 0.105 * ease(opening / 0.75),
            depth: 0.64 + 0.10 * strength,
        })
    }

    fn trace(self, arms: &mut [[Vec3; COUNT]; 2], a: [Vec3; 2], reach: f32, t: f32) {
        let mid = (a[0] + a[1]) * 0.5;
        // The sides flare before the front flies out, then stay wide until
        // the front has started travelling back. No hidden or detached strips.
        let flare = ease(t / 0.235) * (1. - ease((t - 0.54) / 0.46));
        let push = ease(t / 0.385) * (1. - ease((t - 0.48) / 0.52));
        let depth = self.axis * (self.depth * reach * push);
        let crown = mid + depth;
        for i in 0..2 {
            let side = self.right * if i == 0 { -1. } else { 1. };
            let radius = side * (self.width * reach);
            let wing = mid + radius + depth * 0.20;
            // Each half has a smooth turnaround out to the side and a
            // common, tilted tangent at the exact centre of the span.
            let elbow = a[i] + side * (dot(mid + radius - a[i], side) * 0.60);
            const BEND: usize = TIP / 3;
            for k in 0..COUNT {
                let u = k as f32 / TIP as f32;
                let (p0, p1, p2, p3, x) = if k < BEND {
                    (
                        a[i],
                        elbow,
                        wing - depth * 0.20,
                        wing,
                        k as f32 / BEND as f32,
                    )
                } else {
                    (
                        wing,
                        wing + depth * 0.40,
                        crown + radius * 0.95,
                        crown,
                        (k - BEND) as f32 / (TIP - BEND) as f32,
                    )
                };
                let y = 1. - x;
                let curve = p0
                    + (p1 - p0) * (3. * y * y * x)
                    + (p2 - p0) * (3. * y * x * x)
                    + (p3 - p0) * (x * x * x);
                arms[i][k] = mix(mix(a[i], mid, u), curve, flare);
            }
            arms[i][TIP] = mix(mid, crown, flare);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Flight {
    hands: [Sweep; 2],
    pub(super) split: bool,
    wide: Option<WideLoop>,
    alignment: f32,
    origins: [Vec3; 2],
    peel: Option<usize>,
    spread: Vec3,
}

impl Flight {
    pub(super) const NEW: Self = Self {
        hands: [Sweep::NEW; 2],
        split: false,
        wide: None,
        alignment: 0.,
        origins: [ZERO; 2],
        peel: None,
        spread: ZERO,
    };
}

fn extension(t: f32) -> f32 {
    ease(t / 0.315) * (1. - ease((t - 0.53) / 0.47))
}

// Keep only local, soft contact with the already sampled scenery. Apply the
// displacement over neighbouring joints to avoid a single hard corner. Leave
// both the wrist and the shared crown constrained. No extra physics queries.
fn touch(points: &mut [Vec3; COUNT], wire: &Wire, amount: f32) {
    if amount <= 0. {
        return;
    }
    let mut deflect = [ZERO; COUNT];
    for (j, plane) in wire.planes.iter().enumerate() {
        if !plane.valid
            || !finite(plane.normal)
            || !finite(plane.position)
            || length(plane.normal) < 0.01
        {
            continue;
        }
        let normal = unit(plane.normal);
        let d = points[j] - plane.position;
        let depth = dot(d, normal);
        if depth >= 0.008 || length(d) > 0.65 {
            continue;
        }
        let correction = (0.008 - depth).min(0.16) * (1. - ease(length(d) / 0.65));
        for k in j.saturating_sub(5)..=(j + 5).min(TIP) {
            let v = normal * (correction * (1. - ease(k.abs_diff(j) as f32 / 6.)));
            if dot(v, v) > dot(deflect[k], deflect[k]) {
                deflect[k] = v;
            }
        }
    }
    for k in 1..TIP {
        let border = ease(k.min(TIP - k) as f32 / 6.);
        points[k] = points[k] + deflect[k] * (border * amount);
    }
}

impl Pair {
    pub(super) fn solve(
        &mut self,
        wires: [&mut Wire; 2],
        a: [Vec3; 2],
        both: bool,
        dt: f32,
        carry: Vec3,
        reach: f32,
        cfg: Settings,
    ) {
        let h = dt.clamp(0., 0.05);
        self.joined = (self.joined + h * if both { 9. } else { -12. }).clamp(0., 1.);
        let line = unit(a[1] - a[0]);
        let v = [wires[0].motion, wires[1].motion];
        let separating = dot(v[0], line) < -0.5 && dot(v[1], line) > 0.5;
        let diagonal = (unit(v[1]).z - unit(v[0]).z).abs() > 0.35;
        let stretching = separating
            && !diagonal
            && dot(unit(v[0]), line) < -0.94
            && dot(unit(v[1]), line) > 0.94;
        for i in 0..2 {
            let s = &mut self.strokes[i];
            if !both || self.drawing || (stretching && s.age == 0.) {
                s.age = 10.;
                s.armed = !stretching;
            }
            // Work in the same carried frame as the wrist samples.
            if s.age < STROKE_SECONDS {
                self.flight.origins[i] = if s.age == 0. {
                    s.last_wrist
                } else {
                    self.flight.origins[i] + carry
                };
            }
            if s.age == 0. {
                s.recovery_left = 0.55;
                s.spread_out = ZERO;
            }
            if !self.turning {
                self.flight.hands[i].track(s, v[i], self.facing, h);
            }
        }
        // A disappearing tail is no longer a second swinging hand.
        for i in 0..2 {
            if self.started(i) && self.strokes[1 - i].age >= STROKE_SECONDS * 0.82 {
                self.strokes[1 - i].age = 10.;
            }
        }
        let t = self
            .strokes
            .each_ref()
            .map(|s| (s.age / STROKE_SECONDS).clamp(0., 1.));
        let active = t.map(|p| p < 1.);
        let launch = (0..2).find(|&i| self.started(i));
        if !active[0] && !active[1] {
            self.flight = Flight::NEW;
        } else if let Some(new) = launch {
            // Blend from the actual previous shape on a second-hand entry
            // or a deliberate reversal. Do not jerk a live tip back to rest.
            let moving = wires.iter().any(|w| {
                length(w.point[TIP] - w.point[0]) > 0.01
                    && length(w.point[TIP] - self.mid - carry) > 0.12
            });
            // Join only during the initial payout. Once a strand is out,
            // a later deliberate swing still peels off independently.
            self.flight.wide = if t[0].max(t[1]) <= 0.245 {
                WideLoop::from_hands(self.flight.hands, a[1] - a[0])
            } else {
                None
            };
            self.flight.split = active[0] && active[1] && self.flight.wide.is_none();
            self.flight.alignment = if self.flight.split {
                Sweep::alignment(self.flight.hands, t[0].max(t[1]))
            } else {
                0.
            };
            // Keep the side of the bend fixed through a wrist crossover.
            let across = a[1 - new] - a[new];
            self.flight.spread = if length(across) > 0.06 {
                unit(across)
            } else {
                v3(self.facing.y, -self.facing.x, 0.)
            };
            self.flight.peel = None;
            if moving {
                self.flight.peel = Some(new);
                for i in 0..2 {
                    for j in 0..COUNT {
                        self.strokes[i].reprise[j] = wires[i].point[j] - wires[i].point[0];
                    }
                }
            }
        }
        if (launch.is_some() && self.flight.wide.is_some())
            || (separating && (stretching || (self.flight.split && t[0].max(t[1]) < 0.30)))
        {
            for i in 0..2 {
                let s = &mut self.strokes[i];
                s.spread_out = line * if i == 0 { -1. } else { 1. };
                s.recovery_left = s.recovery_left.max(0.43);
            }
        }
        let max_len = reach.clamp(0.2, 5.) * cfg.reach;
        let mut arms = [[ZERO; COUNT]; 2];
        let phase = t[0].min(t[1]);
        let mut power = [extension(phase); 2];
        if let Some(wide) = self.flight.wide {
            // The first hand already paid out wire. Carry its progress
            // through the join instead of restarting payout at hand two.
            let shared = phase + (t[0].max(t[1]) - phase) * (1. - ease(phase));
            wide.trace(&mut arms, a, max_len, shared);
            power.fill(extension(shared));
        } else if self.flight.split {
            let join = ease((phase - 0.82) / 0.18);
            for i in 0..2 {
                let alignment = self.flight.alignment;
                let travel = self.strokes[i].last_wrist - self.flight.origins[i];
                let ray = self.flight.hands[i].whip(t[i], max_len, alignment, travel);
                // Let the tips continue to pay out through the upstroke.
                // Keep the original end time and combat window.
                let full = 0.315 + 0.24 * alignment;
                let retract = 0.53 + 0.075 * alignment;
                power[i] = ease(t[i] / full) * (1. - ease((t[i] - retract) / (0.86 - retract)));
                let rest = (1. - ease(t[i] / 0.20)) + join;
                for k in 0..COUNT {
                    let u = k as f32 / TIP as f32;
                    let p = ray[k] * power[i] + (self.mid - a[i]) * (rest * u);
                    arms[i][k] = a[i] + p;
                }
            }
        } else if phase < 1. {
            // One hand drives one bend. The other hand is a passive endpoint,
            // not a second cast. Converge smoothly onto the same centreline.
            let lead = usize::from(active[1]);
            let across = a[1 - lead] - a[lead];
            let spread = self.flight.spread;
            let ray =
                self.flight.hands[lead].lasso(phase, (max_len - 0.5 * length(across)).max(0.));
            for k in 0..COUNT {
                let u = k as f32 / TIP as f32;
                let axis = a[lead] + ray[k];
                let width = spread * (0.047 * max_len * sin(2.40 * u));
                arms[lead][k] = axis - width;
                arms[1 - lead][k] = axis + width + across * ((1. - u) * (1. - u));
            }
            // The common endpoint is a constraint even on short rigs.
            let end = a[lead] + ray[TIP];
            arms[0][TIP] = end;
            arms[1][TIP] = end;
            round_tip(&mut arms);
            for i in 0..2 {
                for k in 0..COUNT {
                    arms[i][k] = mix(
                        mix(a[i], self.mid, k as f32 / TIP as f32),
                        arms[i][k],
                        power[i],
                    );
                }
            }
        } else {
            for i in 0..2 {
                for k in 0..COUNT {
                    arms[i][k] = mix(a[i], self.mid, k as f32 / TIP as f32);
                }
            }
        }
        if let Some(new) = self.flight.peel {
            let blend = ease(t[new] / 0.31);
            if blend >= 1. {
                self.flight.peel = None;
            } else {
                let crown =
                    (a[0] + self.strokes[0].reprise[TIP] + a[1] + self.strokes[1].reprise[TIP])
                        * 0.5;
                for i in 0..2 {
                    let close = if self.flight.split {
                        ZERO
                    } else {
                        crown - a[i] - self.strokes[i].reprise[TIP]
                    };
                    for k in 0..COUNT {
                        let old =
                            a[i] + self.strokes[i].reprise[k] + close * ease(k as f32 / TIP as f32);
                        arms[i][k] = mix(old, arms[i][k], blend);
                    }
                }
            }
        }
        for i in 0..2 {
            touch(&mut arms[i], wires[i], power[i]);
        }
        // A quiet arm can be farther from the crown than the casting
        // hand. Shorten both halves toward the taut span by the same
        // factor. Clamping individual joints would kink or split the loop.
        if !self.flight.split && phase < 1. {
            let mut far2 = max_len * max_len;
            for i in 0..2 {
                for &p in &arms[i] {
                    let d = p - a[i];
                    far2 = far2.max(dot(d, d));
                }
            }
            if far2 > max_len * max_len {
                let half = length(a[1] - a[0]) * 0.5;
                let scale = (max_len - half).max(0.) / (far2.sqrt() - half).max(1e-5);
                for i in 0..2 {
                    for k in 0..COUNT {
                        let rest = mix(a[i], self.mid, k as f32 / TIP as f32);
                        arms[i][k] = mix(rest, arms[i][k], scale);
                    }
                }
            }
        }
        for (i, w) in wires.into_iter().enumerate() {
            let deployed = ease(w.deployed);
            for k in 0..COUNT {
                let p = if k == 0 {
                    a[i]
                } else {
                    mix(a[i], arms[i][k], deployed)
                };
                w.point[k] = p;
            }
        }
    }

    pub(super) fn tint_split(&self, side: usize, gain: &mut [f32; COUNT]) {
        if !self.flight.split {
            return;
        }
        let t = self.strokes[side].age / STROKE_SECONDS;
        let phase = t.min(self.strokes[1 - side].age / STROKE_SECONDS);
        let relight = ease((phase - 0.82) / 0.15);
        for k in 5..COUNT {
            let u = k as f32 / TIP as f32;
            let fade = ease((t - 0.64 + 0.09 * u) / 0.18);
            gain[k] = (1. - fade * (1. - relight)).max(0.045);
        }
    }
}

#[cfg(test)]
mod tests;
