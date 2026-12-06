//! A LOOSE THING AND THE HANDS: a gun in the air, or a magazine, landing on a palm, rolling off a forearm, hanging by its
//! trigger guard on a finger and spinning round it. The hand is spheres along its drawn bones (hand_skin's widths), each
//! moving from where it was a frame ago to where it is; the thing is its exact shape (part_shape.rs). Every step the
//! spheres are put to the shape, the ones pressed into it are contacts, and the contacts are solved together: no closing
//! speed at any of them, friction up to its share of the push, the hand of infinite mass with its own speed. What is
//! pressed in is brought out by moving and turning the thing, without adding to its speed.
use super::hand_skin::HandSkin;
use super::loose_body::{add, cross, dot, len, mat_vec, qadvance, qconj, qrot, scale, sub, to_world, M3, Q, V3};
use super::part_shape::Compound;

/// One ball of a hand: where it was a frame ago and is now, how wide, how it grips (friction).
#[derive(Clone, Copy, Debug)]
pub struct Sphere {
    pub c: [V3; 2],
    pub r: f64,
    pub mu: f64,
    /// along its segment the skin holds better than round it: a guard goes round a finger and does not run off it
    pub axis: Option<(V3, f64)>,
    /// 0..4 the fingers (index first, the thumb last), 5 the palm, 6 the forearm; the hand: +0 left, +8 right
    pub part: u8,
}
const PALM_R: f64 = 0.014;
/// How the skin holds: the pads, the palm, the arm; a finger a gun spins on lets it slide.
const MU_FINGER: f64 = 0.6;
const MU_INDEX: f64 = 0.16;
const MU_INDEX_ALONG: f64 = 1.1;
const MU_PALM: f64 = 0.8;
const MU_ARM: f64 = 0.5;

/// A hand's bones as drawn: the wrist, each finger's three joints (index, middle, ring, little, thumb), the elbow.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bones {
    pub wrist: (V3, Q),
    pub joint: [[(V3, Q); 3]; 5],
    pub elbow: Option<V3>,
}
fn f3(v: [f32; 3]) -> V3 {
    v.map(f64::from)
}
/// A ball of the hand now: its middle, its radius, its friction and the one along its segment, its part.
#[derive(Clone, Copy, Debug)]
pub struct Ball {
    pub c: V3,
    pub r: f64,
    pub mu: f64,
    pub axis: Option<(V3, f64)>,
    pub part: u8,
}
impl Ball {
    /// The ball having come from `from`, `r` wide.
    pub fn sphere(&self, from: V3, r: f64) -> Sphere {
        Sphere { c: [from, self.c], r, mu: self.mu, axis: self.axis, part: self.part }
    }
}
/// The hand's balls from its bones: the palm's box, the fingers along their skin's lines, the forearm.
pub fn spheres(side: usize, b: &Bones, skin: &HandSkin) -> Vec<Ball> {
    let hand = (side as u8) * 8;
    let mut out = Vec::with_capacity(170);
    let (lo, hi) = (f3(skin.box_lo), f3(skin.box_hi));
    let n = |k: usize, gap: f64| (((hi[k] - lo[k] - 2.0 * PALM_R).max(0.0) / gap).ceil() as usize).max(1);
    let (nx, ny, nz) = (n(0, 0.012), n(1, 0.012), n(2, 0.016));
    for x in 0..=nx {
        for y in 0..=ny {
            for z in 0..=nz {
                let t = [x as f64 / nx as f64, y as f64 / ny as f64, z as f64 / nz as f64];
                let c = [0, 1, 2].map(|k| lo[k] + PALM_R + (hi[k] - lo[k] - 2.0 * PALM_R).max(0.0) * t[k]);
                out.push(Ball { c: add(b.wrist.0, qrot(b.wrist.1, c)), r: PALM_R, mu: MU_PALM, axis: None, part: hand + 5 });
            }
        }
    }
    for f in 0..5 {
        for s in 0..3 {
            let r = f64::from(skin.radius[f][s]);
            if r <= 0.0 {
                continue;
            }
            let off = qrot(b.joint[f][s].1, f3(skin.offset[f][s]));
            let a = add(b.joint[f][s].0, off);
            let e = if s < 2 { add(b.joint[f][s + 1].0, off) } else { add(b.joint[f][s].0, qrot(b.joint[f][s].1, f3(skin.tip[f]))) };
            let l = len(sub(e, a));
            if !(0.002..0.12).contains(&l) {
                continue;
            }
            // as many every frame (a hand whose balls are another number is a new hand): some 5 mm apart
            let k = [9, 6, 5][s];
            for i in 0..=k {
                // a joint's ball belongs to the segment after it
                if i == k && s < 2 {
                    continue;
                }
                let axis = (f == 0).then(|| (scale(sub(e, a), 1.0 / l), MU_INDEX_ALONG));
                out.push(Ball { c: add(a, scale(sub(e, a), i as f64 / k as f64)), r, mu: if f == 0 { MU_INDEX } else { MU_FINGER }, axis, part: hand + f as u8 });
            }
        }
    }
    if let Some(e) = b.elbow {
        let d = sub(e, b.wrist.0);
        let l = len(d);
        if (0.12..0.40).contains(&l) {
            let k = 13;
            for i in 1..=k {
                let t = i as f64 / k as f64;
                let w = ((t * l - 0.03) / 0.08).clamp(0.0, 1.0);
                let r = f64::from(skin.fore_lower) * (1.0 - w) + f64::from(skin.fore_upper) * w;
                out.push(Ball { c: add(b.wrist.0, scale(d, t)), r, mu: MU_ARM, axis: None, part: hand + 6 });
            }
        }
    }
    out
}

/// The hands about a loose thing this frame, and the thing's shape (in its own frame, whose centre of mass is `com`).
pub struct Field<'a> {
    pub spheres: &'a [Sphere],
    pub shape: &'a Compound,
    pub com: V3,
    /// the frame's length, over which the spheres go from c[0] to c[1]
    pub dt: f64,
    /// the wrists a frame ago and now (a hand not there: None)
    pub wrist: [Option<[(V3, Q); 2]>; 2],
    /// a hand's index finger is through the thing's trigger guard: which hand, the finger's direction there, and how far
    /// up the finger from its knuckle the guard is
    pub ring: Option<(usize, V3, f64)>,
}

/// At rest on a hand: its pose in the wrist's frame, the support's direction there, the friction, the hand's speed a frame
/// ago. It moves with the hand until the hand moves it off: dropped from under it, tilted or jerked past the friction.
#[derive(Clone, Copy, Debug)]
pub struct Asleep {
    pub side: usize,
    pub p: V3,
    pub q: Q,
    pub up: V3,
    pub mu: f64,
    pub vel: Option<V3>,
    pub acc: V3,
    pub parts: u16,
    /// hanging on it (a finger through its guard): the way down in the wrist's frame when it came to rest -- it wakes as
    /// soon as the hand turns that or moves
    pub hang: Option<V3>,
}
/// It sleeps after lying this long on one hand with less than this speed and spin of its own.
pub const SLEEP_AFTER: f64 = 0.22;
pub const SLEEP_V: f64 = 0.05;
pub const SLEEP_W: f64 = 0.6;
/// Its weight on the hand below this, m/s^2, or the pull along the skin past this share of the friction, wakes it.
const WAKE_WEIGHT: f64 = 3.0;
const WAKE_SLIDE: f64 = 0.85;
/// A thing hanging still wakes when the hand speeds up by this, m/s^2, or turns the way down by this, radians.
const HANG_SHAKE: f64 = 1.6;
const HANG_TURN: f64 = 0.03;
/// On a finger through its guard: its wobble off the finger's axis dies away, 1/s; its swing about it hardly.
pub const WOBBLE: f64 = 40.0;
pub const SWING: f64 = 0.25;
/// The guard is as thick as a finger and keeps square to it: leaning more than this off it, the thing is brought back
/// at LEAN_BACK a second.
pub const LEAN: f64 = 0.10;
pub const LEAN_BACK: f64 = 14.0;
/// Along the finger it hardly slips, loaded or not (the bow is round the finger, the pad gives): 1/s.
pub const ALONG: f64 = 28.0;
/// The guard on the finger holds still along it while the pull along the finger is within this much of what presses
/// the guard on it (its weight across the finger, the spin's pull round it): skin on steel.
pub const RING_MU: f64 = 0.6;
/// The gun's centre of mass from the finger through its guard, about (for the spin's pull), m.
pub const RING_ARM: f64 = 0.05;
/// Nearer the knuckle than this the fist keeps it off: brought up the finger at KNUCKLE_OUT a second.
pub const KNUCKLE: f64 = 0.026;
pub const KNUCKLE_OUT: f64 = 14.0;
impl Field<'_> {
    /// The hand's speed at `at` and its spin over the frame.
    pub fn hand_motion(&self, side: usize, at: V3) -> Option<(V3, V3)> {
        let [a, b] = self.wrist[side]?;
        let dq = super::loose_body::qmul(b.1, qconj(a.1));
        let dq = if dq[3] < 0.0 { dq.map(|x| -x) } else { dq };
        let s = len([dq[0], dq[1], dq[2]]);
        let w = if s > 1e-9 { scale([dq[0], dq[1], dq[2]], 2.0 * s.atan2(dq[3]) / (s * self.dt.max(1e-4))) } else { [0.0; 3] };
        let now = add(b.0, qrot(b.1, qrot(qconj(a.1), sub(at, a.0))));
        Some((scale(sub(now, at), 1.0 / self.dt.max(1e-4)), w))
    }
    /// One frame of a thing at rest on a hand: its pose and motion carried by it, None when it wakes.
    pub fn carry(&self, a: &mut Asleep, gravity: f64) -> Option<(V3, Q, V3, V3)> {
        let [w0, w1] = self.wrist[a.side]?;
        let p = add(w1.0, qrot(w1.1, a.p));
        let q = super::loose_body::qnorm(super::loose_body::qmul(w1.1, a.q));
        let was = add(w0.0, qrot(w0.1, a.p));
        let v = scale(sub(p, was), 1.0 / self.dt.max(1e-4));
        if let Some(v0) = a.vel {
            a.acc = add(scale(a.acc, 0.4), scale(sub(v, v0), 0.6 / self.dt.max(1e-4)));
        }
        a.vel = Some(v);
        if let Some(down) = a.hang {
            if len(a.acc) > HANG_SHAKE || dot(qrot(w1.1, down), [0.0, 0.0, -1.0]) < HANG_TURN.cos() {
                return None;
            }
            let (_, w) = self.hand_motion(a.side, p)?;
            return Some((p, q, v, w));
        }
        let need = add(a.acc, [0.0, 0.0, gravity]);
        let up = qrot(w1.1, a.up);
        let weight = dot(need, up);
        let slide = len(sub(need, scale(up, weight)));
        if weight < WAKE_WEIGHT || slide > WAKE_SLIDE * a.mu * weight {
            return None;
        }
        let (_, w) = self.hand_motion(a.side, p)?;
        Some((p, q, v, w))
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Contact {
    /// on the thing's surface
    pub point: V3,
    /// out of the hand, into the thing
    pub normal: V3,
    pub depth: f64,
    /// the hand's speed there
    pub vel: V3,
    pub mu: f64,
    pub axis: Option<(V3, f64)>,
    pub part: u8,
}
fn to32(v: V3) -> [f32; 3] {
    v.map(|x| x as f32)
}
impl Field<'_> {
    /// The spheres pressed into the thing at `p`, `q` (its centre of mass, its turn), `u` of the frame's way through.
    pub fn contacts(&self, p: V3, q: Q, u: f64, out: &mut Vec<Contact>) {
        out.clear();
        let iq = qconj(q);
        for s in self.spheres {
            // the hand whose finger it hangs on: its other fingers are curled out of the thing's way
            if self.ring.is_some_and(|(side, ..)| usize::from(s.part / 8) == side && s.part % 8 != 0) {
                continue;
            }
            let way = sub(s.c[1], s.c[0]);
            let c = add(s.c[0], scale(way, u));
            let l = add(qrot(iq, sub(c, p)), self.com);
            let Some((at, n, d)) = self.shape.nearest(to32(l), s.r as f32) else { continue };
            let d = f64::from(d);
            if d >= s.r {
                continue;
            }
            let point = add(p, qrot(q, sub(at.map(f64::from), self.com)));
            let normal = scale(qrot(q, n.map(f64::from)), -1.0);
            out.push(Contact { point, normal, depth: s.r - d, vel: scale(way, 1.0 / self.dt.max(1e-4)), mu: s.mu, axis: s.axis, part: s.part });
        }
    }
    /// Any sphere within `reach` of the thing, anywhere on its way this frame.
    pub fn near(&self, p: V3, reach: f64) -> bool {
        self.spheres.iter().any(|s| len(sub(s.c[0], p)).min(len(sub(s.c[1], p))) < reach + s.r)
    }
}

/// The contacts solved together on the thing's speed and spin (per unit mass: `v` and the angular momentum `l`); the
/// hardest push, m/s.
pub fn solve(contacts: &[Contact], p: V3, v: &mut V3, l: &mut V3, iw: &M3) -> f64 {
    struct Row {
        r: V3,
        n: V3,
        t: [V3; 2],
        kn: f64,
        kt: [f64; 2],
        want: f64,
        jn: f64,
        jt: [f64; 2],
    }
    let mut w = mat_vec(iw, *l);
    let k = |r: V3, d: V3| {
        let c = cross(r, d);
        1.0 / (1.0 + dot(c, mat_vec(iw, c))).max(1e-9)
    };
    let mut rows: Vec<Row> = contacts
        .iter()
        .map(|c| {
            let r = sub(c.point, p);
            let n = c.normal;
            // the first direction along the finger's segment, when the skin tells them apart
            let a = match c.axis {
                Some((x, _)) if len(cross(x, n)) > 0.3 => cross(x, n),
                _ => if n[0].abs() < 0.7 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] },
            };
            let t0 = cross(n, a);
            let t0 = scale(t0, 1.0 / len(t0).max(1e-9));
            let t1 = cross(n, t0);
            let vn = dot(sub(add(*v, cross(w, r)), c.vel), n);
            // what a palm gives back: hardly anything, and only of a hard knock
            let want = if vn < -1.2 { -0.12 * vn } else { 0.0 };
            Row { r, n, t: [t0, t1], kn: k(r, n), kt: [k(r, t0), k(r, t1)], want, jn: 0.0, jt: [0.0; 2] }
        })
        .collect();
    let mut hardest = 0.0f64;
    for _ in 0..12 {
        for (c, row) in contacts.iter().zip(rows.iter_mut()) {
            let rel = sub(add(*v, cross(w, row.r)), c.vel);
            let dj = (row.want - dot(rel, row.n)) * row.kn;
            let jn = (row.jn + dj).max(0.0);
            let dj = jn - row.jn;
            row.jn = jn;
            *v = add(*v, scale(row.n, dj));
            *l = add(*l, cross(row.r, scale(row.n, dj)));
            w = mat_vec(iw, *l);
            hardest = hardest.max(jn);
            let rel = sub(add(*v, cross(w, row.r)), c.vel);
            let mut j = [0, 1].map(|i| row.jt[i] - dot(rel, row.t[i]) * row.kt[i]);
            let most = c.mu * row.jn;
            if let Some((_, along)) = c.axis {
                j = [j[0].clamp(-along * row.jn, along * row.jn), j[1].clamp(-most, most)];
            } else {
                let jl = (j[0] * j[0] + j[1] * j[1]).sqrt();
                if jl > most {
                    j = j.map(|x| x * most / jl);
                }
            }
            for i in 0..2 {
                let d = j[i] - row.jt[i];
                *v = add(*v, scale(row.t[i], d));
                *l = add(*l, cross(row.r, scale(row.t[i], d)));
            }
            row.jt = j;
            w = mat_vec(iw, *l);
        }
    }
    hardest
}

/// What is pressed in brought out: the thing moved and turned, its speed left alone.
pub fn push_out(contacts: &[Contact], p: &mut V3, q: &mut Q, inv_inertia: &M3) {
    const SLOP: f64 = 0.0004;
    let iw = to_world(*q, inv_inertia);
    let (mut dp, mut dw) = ([0.0; 3], [0.0; 3]);
    for _ in 0..6 {
        for c in contacts {
            let r = sub(c.point, *p);
            let moved = dot(add(dp, cross(dw, r)), c.normal);
            let left = c.depth - SLOP - moved;
            if left <= 0.0 {
                continue;
            }
            let cr = cross(r, c.normal);
            let j = (0.35 * left).min(0.004) / (1.0 + dot(cr, mat_vec(&iw, cr)));
            dp = add(dp, scale(c.normal, j));
            dw = add(dw, scale(mat_vec(&iw, cr), j));
        }
    }
    *p = add(*p, dp);
    *q = qadvance(*q, dw, 1.0);
}

#[cfg(test)]
pub mod tests {
    use super::super::loose_body::{qmul, Body, Hit, Params, Shape, World};
    use super::super::part_shape::{depot_hash, tests as shapes, Compound};
    use super::*;
    struct Air;
    impl World for Air {
        fn ray(&mut self, _: V3, _: V3) -> Option<Hit> {
            None
        }
    }
    pub fn unity() -> (Compound, Shape, V3) {
        let mut l = shapes::file();
        let c = Compound { parts: vec![(l.part(depot_hash(shapes::UNITY)).unwrap(), [0.0; 3], [0.0, 0.0, 0.0, 1.0])] };
        let (shape, com) = Shape::from_compound(&c, 0.004).unwrap();
        (c, shape, com)
    }
    const STILL: [Option<[(V3, Q); 2]>; 2] = [Some([([0.0; 3], [0.0, 0.0, 0.0, 1.0]); 2]), None];
    fn still(balls: &[Ball]) -> Vec<Sphere> {
        balls.iter().map(|b| b.sphere(b.c, b.r)).collect()
    }
    /// An open palm facing up, its fingers straight and level, as balls.
    fn open_palm() -> Vec<Ball> {
        let skin = &super::super::hand_skin::HAND_SKIN[0][0];
        // the left hand: +x along the fingers, the palm's face turned up
        let mut b = Bones { wrist: ([0.0; 3], [0.0, 0.0, 0.0, 1.0]), ..Default::default() };
        for f in 0..4 {
            let y = 0.03 - 0.02 * f as f64;
            for s in 0..3 {
                b.joint[f][s] = ([0.085 + [0.0, 0.045, 0.07][s], y, 0.0], [0.0, 0.0, 0.0, 1.0]);
            }
        }
        for s in 0..3 {
            b.joint[4][s] = ([0.02 + 0.03 * s as f64, 0.06, -0.005], [0.0, 0.0, 0.0, 1.0]);
        }
        spheres(0, &b, skin)
    }
    fn run(body: &mut Body, shape: &Shape, field: &mut Field, t: f64, dt: f64, mut each: impl FnMut(&Body)) {
        let prm = Params::default();
        let mut s = 0.0;
        while s < t {
            body.advance_with(dt, shape, &prm, &mut Air, Some(field));
            each(body);
            s += dt;
        }
    }
    #[test]
    fn a_pistol_dropped_flat_lies_still_on_an_open_palm() {
        let (c, shape, com) = unity();
        let balls = still(&open_palm());
        // on its side: the gun's x up, its barrel along the fingers; its middle over the palm
        let q = super::super::loose_body::from_axes([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let at = [0.06, 0.0, 0.16];
        for dt in [1.0 / 90.0, 1.0 / 36.0] {
            let mut body = Body::new(at, q, [0.0; 3], [0.0; 3], &shape, &Params::default());
            let mut f = Field { spheres: &balls, shape: &c, com, dt, wrist: STILL, ring: None };
            run(&mut body, &shape, &mut f, 1.5, dt, |_| {});
            assert!(body.p[2] > 0.02 && body.p[2] < 0.06, "it lies on the palm: {:?}", body.p);
            let (p0, q0) = (body.p, body.q);
            let mut far = 0.0f64;
            let mut turned = 0.0f64;
            run(&mut body, &shape, &mut f, 2.0, dt, |b| {
                far = far.max(len(sub(b.p, p0)));
                let d = (0..4).map(|i| b.q[i] * q0[i]).sum::<f64>().abs().min(1.0);
                turned = turned.max(2.0 * d.acos().to_degrees());
            });
            assert!(far < 0.002 && turned < 1.5, "still for two seconds: {:.1} mm {turned:.2} deg at {dt:.3}", 1000.0 * far);
            assert!(body.q.iter().all(|x| x.is_finite()));
            assert!(body.asleep.is_some());
            // the palm turned over: it slides off
            let mut angle = 0.0;
            for _ in 0..(1.2 / dt) as usize {
                let turn = |a: f64| -> Q { [(0.5 * a).sin(), 0.0, 0.0, (0.5 * a).cos()] };
                let (q0, q1) = (turn(angle), turn(angle + 1.6 * dt));
                angle += 1.6 * dt;
                let sp: Vec<Sphere> = balls.iter().map(|b| Sphere { c: [qrot(q0, b.c[0]), qrot(q1, b.c[0])], ..*b }).collect();
                let w = [([0.0; 3], q0), ([0.0; 3], q1)];
                body.advance_with(dt, &shape, &Params::default(), &mut Air, Some(&Field { spheres: &sp, shape: &c, com, dt, wrist: [Some(w), None], ring: None }));
            }
            assert!(body.p[2] < -0.1, "it slid off the turned palm: {:?}", body.p);
        }
    }
    /// A straight finger along x at the origin.
    fn finger(len_: f64, tilt: f64) -> Vec<Ball> {
        let x = [tilt.cos(), 0.0, tilt.sin()];
        let n = (len_ / 0.006) as usize;
        (0..=n).map(|i| Ball { c: scale(x, -0.5 * len_ + 0.006 * i as f64), r: 0.0082, mu: MU_INDEX, axis: Some((x, MU_INDEX_ALONG)), part: 0 }).collect()
    }
    /// The index finger bent as it is drawn, its knuckle at `at`: two segments and the tip.
    fn bent_finger(at: V3) -> Vec<Ball> {
        let pts = [[0.034, 0.02, 0.003], [0.0, 0.0, 0.0], [-0.024, 0.002, 0.0], [-0.044, -0.004, 0.0]].map(|p| add(p, at));
        let mut out = Vec::new();
        for (s, (n, r)) in [(9, 0.0100), (6, 0.0085), (5, 0.0066)].into_iter().enumerate() {
            let d = sub(pts[s + 1], pts[s]);
            let x = scale(d, 1.0 / len(d));
            for i in 0..=n {
                if i < n || s == 2 {
                    out.push(Ball { c: add(pts[s], scale(d, i as f64 / n as f64)), r, mu: MU_INDEX, axis: Some((x, MU_INDEX_ALONG)), part: 8 });
                }
            }
        }
        out
    }
    #[test]
    fn twirled_by_the_hand_it_stays_on_the_finger() {
        let (c, shape, com) = unity();
        for fps in [30.0, 72.0] {
            for (r, f_) in [(0.035, 1.6), (0.05, 2.2), (0.05, 3.2), (0.04, 4.0)] {
                let dt = 1.0 / fps;
                let mut body = Body::new(sub(com, [0.0, 0.082, -0.012]), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], &shape, &Params::default());
                let prm = Params::default();
                let hand = |t: f64| -> V3 {
                    let k = ((t - 0.5) / 0.3).clamp(0.0, 1.0);
                    let a = 2.0 * std::f64::consts::PI * f_ * (t - 0.5).max(0.0);
                    [0.0, r * k * (a.cos() - 1.0), r * k * a.sin()]
                };
                let mut t = 0.0;
                let mut turns = 0.0;
                let mut last = body.q;
                while t < 4.0 {
                    let (a, b) = (hand(t), hand(t + dt));
                    let now = bent_finger(b);
                    let sp: Vec<Sphere> = bent_finger(a).iter().zip(&now).map(|(x, y)| y.sphere(x.c, y.r)).collect();
                    let id = [0.0, 0.0, 0.0, 1.0];
                    let fl = Field { spheres: &sp, shape: &c, com, dt, wrist: [None, Some([(a, id), (b, id)])], ring: Some((1, [1.0, 0.0, 0.0], 0.04)) };
                    body.advance_with(dt, &shape, &prm, &mut Air, Some(&fl));
                    t += dt;
                    let (u0, u1) = (qrot(last, [0.0, 1.0, 0.0]), qrot(body.q, [0.0, 1.0, 0.0]));
                    turns += cross(u0, u1)[0].atan2(dot(u0, u1)) / (2.0 * std::f64::consts::PI);
                    last = body.q;
                    // the finger where it crosses the gun's middle is in the guard
                    let l = add(qrot(qconj(body.q), sub(b, body.p)), com);
                    assert!(
                        l[1] > 0.035 && l[1] < 0.115 && l[2] > -0.045 && l[2] < 0.012,
                        "{fps} fps, {:.0} mm at {f_} Hz: off the finger at {t:.2} s, {turns:.1} turns, finger in the gun {:?}, v {:.2}",
                        1000.0 * r,
                        l.map(|v| (1000.0 * v).round()),
                        len(body.v)
                    );
                }
                println!("{fps} fps, {:.0} mm at {f_} Hz: {turns:.1} turns", 1000.0 * r);
            }
        }
    }
    #[test]
    fn it_does_not_run_off_a_finger_that_points_down_a_little() {
        let (c, shape, com) = unity();
        let balls = still(&finger(0.12, -0.5));
        let mut body = Body::new(sub(com, [0.0, 0.082, -0.012]), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], &shape, &Params::default());
        let dt = 1.0 / 72.0;
        let mut f = Field { spheres: &balls, shape: &c, com, dt, wrist: STILL, ring: Some((0, [(-0.5f64).cos(), 0.0, (-0.5f64).sin()], 0.04)) };
        run(&mut body, &shape, &mut f, 3.0, dt, |_| {});
        assert!(len(body.p) < 0.10, "still on the finger: {:?}", body.p);
    }
    #[test]
    fn it_runs_off_a_finger_that_points_down_steeply() {
        // the weight's pull along a finger 63 degrees down is more than the friction of its pressing on it can hold
        let (c, shape, com) = unity();
        let balls = still(&finger(0.12, -1.1));
        let mut body = Body::new(sub(com, [0.0, 0.082, -0.012]), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], &shape, &Params::default());
        let dt = 1.0 / 72.0;
        let mut f = Field { spheres: &balls, shape: &c, com, dt, wrist: STILL, ring: Some((0, [(-1.1f64).cos(), 0.0, (-1.1f64).sin()], 0.04)) };
        run(&mut body, &shape, &mut f, 3.0, dt, |_| {});
        assert!(len(body.p) > 0.10, "it should have run off the finger: {:?}", body.p);
    }
    #[test]
    fn twirled_by_the_wrist_it_goes_round_the_finger() {
        // the controller still, the hand turned in a cone about the wrist (the finger sweeping it): the guard stays round
        // the finger and the gun goes round it
        let (c, shape, com) = unity();
        let pivot = [0.10, 0.0, 0.0];
        for fps in [45.0, 72.0] {
            let dt = 1.0 / fps;
            let prm = Params::default();
            let mut body = Body::new(sub(com, [0.0, 0.082, -0.012]), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], &shape, &prm);
            let rot = |t: f64| -> Q {
                let k = ((t - 0.5) / 0.3).clamp(0.0, 1.0);
                let a = 25f64.to_radians() * k;
                let ph = 2.0 * std::f64::consts::PI * 4.0 * (t - 0.5).max(0.0);
                let (z, y) = (a * (ph.cos() - 1.0), a * ph.sin());
                qmul([0.0, 0.0, (z / 2.0).sin(), (z / 2.0).cos()], [0.0, (y / 2.0).sin(), 0.0, (y / 2.0).cos()])
            };
            let place = |q: Q| -> Vec<Ball> {
                bent_finger([0.0; 3]).into_iter().map(|b| Ball { c: add(pivot, qrot(q, sub(b.c, pivot))), axis: b.axis.map(|(x, m)| (qrot(q, x), m)), ..b }).collect()
            };
            let (mut t, mut turns) = (0.0, 0.0);
            let mut last = [0.0, 0.0, 0.0, 1.0];
            while t < 4.0 {
                let (qa, qb) = (rot(t), rot(t + dt));
                let now = place(qb);
                let sp: Vec<Sphere> = place(qa).iter().zip(&now).map(|(x, y)| y.sphere(x.c, y.r)).collect();
                // as the game has it: the finger's direction toward its tip, and how far up it from the knuckle the guard is
                let axis = qrot(qb, [-1.0, 0.0, 0.0]);
                let knuckle = add(pivot, qrot(qb, sub([0.034, 0.02, 0.003], pivot)));
                let guard = add(body.p, qrot(body.q, sub([0.0, 0.082, -0.012], com)));
                let up = dot(sub(guard, knuckle), axis);
                let fl = Field { spheres: &sp, shape: &c, com, dt, wrist: [None, Some([(pivot, qa), (pivot, qb)])], ring: Some((1, axis, up)) };
                body.advance_with(dt, &shape, &prm, &mut Air, Some(&fl));
                t += dt;
                // the gun's turn about the finger, in the hand's frame
                let rel = qmul(qconj(qb), body.q);
                let (u0, u1) = (qrot(last, [0.0, 1.0, 0.0]), qrot(rel, [0.0, 1.0, 0.0]));
                turns += cross(u0, u1)[0].atan2(dot(u0, u1)) / (2.0 * std::f64::consts::PI);
                last = rel;
                // the finger where it crosses the gun's middle is in the guard
                let fp = add(pivot, qrot(qb, sub([0.0; 3], pivot)));
                let l = add(qrot(qconj(body.q), sub(fp, body.p)), com);
                assert!(
                    l[1] > 0.035 && l[1] < 0.115 && l[2] > -0.045 && l[2] < 0.012,
                    "{fps} fps: off the finger at {t:.2} s, {turns:.1} turns, finger in the gun {:?}",
                    l.map(|v| (1000.0 * v).round())
                );
            }
            println!("{fps} fps: the wrist's cone, {turns:.1} turns");
            assert!(turns.abs() > 1.0, "{fps} fps: only {turns:.2} turns");
        }
    }
    #[test]
    fn it_hangs_by_its_trigger_guard_on_a_finger() {
        let (c, shape, com) = unity();
        let balls = still(&finger(0.12, 0.0));
        // the guard's middle is at (0, 0.082, -0.012) in the gun: put there on the finger
        let mut body = Body::new(sub(com, [0.0, 0.082, -0.012]), [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], &shape, &Params::default());
        let dt = 1.0 / 72.0;
        let mut f = Field { spheres: &balls, shape: &c, com, dt, wrist: STILL, ring: Some((0, [1.0, 0.0, 0.0], 0.04)) };
        run(&mut body, &shape, &mut f, 4.0, dt, |_| {});
        // it hangs: the centre of mass under the finger, not fallen, the guard still round the finger
        assert!(len(body.p) < 0.08, "{:?}", body.p);
        let w = len(body.omega(&shape));
        assert!(w < 3.0, "it comes to hang: {w}");
        let inside = add(qrot(qconj(body.q), scale(body.p, -1.0)), com);
        assert!(inside[1] > 0.03 && inside[1] < 0.11 && inside[2] > -0.05 && inside[2] < 0.02, "the finger is in the guard: {inside:?}");
    }
    #[test]
    fn spun_on_the_finger_it_goes_round() {
        let (c, shape, com) = unity();
        let balls = still(&finger(0.12, 0.0));
        // hanging: turned so the centre of mass is under the finger, given 16 rad/s about it
        let arm = sub(com, [0.0, 0.082, -0.012]);
        let w = [16.0, 0.0, 0.0];
        let mut body = Body::new(arm, [0.0, 0.0, 0.0, 1.0], cross(w, arm), w, &shape, &Params::default());
        let dt = 1.0 / 72.0;
        let mut f = Field { spheres: &balls, shape: &c, com, dt, wrist: STILL, ring: Some((0, [1.0, 0.0, 0.0], 0.04)) };
        let mut turned = 0.0;
        let mut last = body.q;
        run(&mut body, &shape, &mut f, 1.0, dt, |b| {
            let up0 = qrot(last, [0.0, 1.0, 0.0]);
            let up1 = qrot(b.q, [0.0, 1.0, 0.0]);
            turned += cross(up0, up1)[0].atan2(dot(up0, up1));
            last = b.q;
        });
        assert!(turned > 1.5 * std::f64::consts::PI, "round the finger: {:.1} turns", turned / (2.0 * std::f64::consts::PI));
        assert!(len(body.p) < 0.12, "still on it: {:?}", body.p);
    }
    #[test]
    fn a_hand_moving_up_lifts_it_and_a_jerk_throws_it() {
        let (c, shape, com) = unity();
        let balls = open_palm();
        let q = super::super::loose_body::from_axes([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let mut body = Body::new([0.06, 0.0, 0.05], q, [0.0; 3], [0.0; 3], &shape, &Params::default());
        let prm = Params::default();
        let dt = 1.0 / 72.0;
        let mut z = 0.0;
        let step = |body: &mut Body, z: &mut f64, dz: f64| {
            let sp: Vec<Sphere> = balls.iter().map(|b| Ball { c: add(b.c, [0.0, 0.0, *z + dz]), ..*b }.sphere(add(b.c, [0.0, 0.0, *z]), b.r)).collect();
            let w = [([0.0, 0.0, *z], [0.0, 0.0, 0.0, 1.0]), ([0.0, 0.0, *z + dz], [0.0, 0.0, 0.0, 1.0])];
            *z += dz;
            body.advance_with(dt, &shape, &prm, &mut Air, Some(&Field { spheres: &sp, shape: &c, com, dt, wrist: [Some(w), None], ring: None }));
        };
        for _ in 0..72 {
            step(&mut body, &mut z, 0.0);
        }
        // slowly up: it comes along
        for _ in 0..72 {
            step(&mut body, &mut z, 0.004);
        }
        assert!((body.p[2] - z) > 0.015 && (body.p[2] - z) < 0.06, "lifted: {} over {z}", body.p[2]);
        // fast up and stopped: it leaves the hand
        for _ in 0..8 {
            step(&mut body, &mut z, 0.03);
        }
        let mut top = 0.0f64;
        for _ in 0..14 {
            step(&mut body, &mut z, 0.0);
            top = top.max(body.p[2] - z);
        }
        assert!(top > 0.12, "thrown up: {top}");
    }
}
