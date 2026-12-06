//! A LOOSE RIGID BODY THE PORT MOVES ITSELF: a gun let go of (gun_flight.rs in cvr-ffi's mechanics) -- flying,
//! tumbling, striking the world, sliding and coming to rest. The world is only asked for rays; the body is a few contact
//! points (probes) of one radius in its own frame round its centre of mass, with the full inertia tensor of its shape:
//! in the air its angular momentum is kept and its angular velocity follows its orientation (Euler's equations without
//! torque), so a long gun thrown end over end keeps tumbling end over end and one spun about its middle axis wobbles off
//! it, as a real one does. The contacts are impulses at the probes with friction (reload_mag.rs's magazine drop -- main's
//! reload.lua dropTick -- with the tensor in place of its one number), each probe swept from where it was to where it
//! goes, turning included, so a fast spin does not pass a muzzle through a wall.
//!
//! The release (`Body::from_grip`) is where the hand held it: the centre of mass leaves at the grip's velocity plus the
//! spin's lever (w x r, r from the grip to the centre of mass), as a rigid body let go of does.
//!
//! VR reference Quest build (VR, read statically) lets PhysX move a dropped gun; its
//! own part is the throw's velocity (see throw_velocity.rs) and the impact sound per surface (Throwable.PlayImpactSound
//! -> SoundParamsObjectImpact {Intensity, Strength, SurfaceType}), which this body reports as impacts: where, the
//! normal, how fast it closed and the world's material.
//!
//! Frames: right-handed, Z up (the game's world), quaternions [x, y, z, w]. Everything per unit mass: in flight and
//! against the static world the mass divides out; the hold (throw_velocity.rs) is where the weight counts.

pub type V3 = [f64; 3];
pub type Q = [f64; 4];
pub type M3 = [[f64; 3]; 3];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn scale(a: V3, k: f64) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn len(a: V3) -> f64 {
    dot(a, a).sqrt()
}
pub fn qmul(a: Q, b: Q) -> Q {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
pub fn qconj(a: Q) -> Q {
    [-a[0], -a[1], -a[2], a[3]]
}
pub fn qnorm(q: Q) -> Q {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l < 1e-12 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [q[0] / l, q[1] / l, q[2] / l, q[3] / l]
    }
}
pub fn qrot(q: Q, v: V3) -> V3 {
    let r = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), qconj(q));
    [r[0], r[1], r[2]]
}
pub fn qslerp(a: Q, mut b: Q, t: f64) -> Q {
    let mut d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if d < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        d = -d;
    }
    if d > 0.9995 {
        return qnorm([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]);
    }
    let th = d.acos();
    let (s, sa, sb) = (th.sin(), ((1.0 - t) * th).sin(), (t * th).sin());
    [(a[0] * sa + b[0] * sb) / s, (a[1] * sa + b[1] * sb) / s, (a[2] * sa + b[2] * sb) / s, (a[3] * sa + b[3] * sb) / s]
}
/// q advanced by the angular velocity w (world) for h seconds.
pub fn qadvance(q: Q, w: V3, h: f64) -> Q {
    let a = qmul([w[0] * 0.5 * h, w[1] * 0.5 * h, w[2] * 0.5 * h, 0.0], q);
    qnorm([q[0] + a[0], q[1] + a[1], q[2] + a[2], q[3] + a[3]])
}
/// The rotation whose columns are x, y, z (an orthonormal basis).
pub fn from_axes(x: V3, y: V3, z: V3) -> Q {
    let (m00, m01, m02, m10, m11, m12, m20, m21, m22) = (x[0], y[0], z[0], x[1], y[1], z[1], x[2], y[2], z[2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    qnorm(q)
}
pub fn mat_vec(m: &M3, v: V3) -> V3 {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}
/// The inverse of a symmetric positive definite 3x3 (an inertia tensor).
pub fn inverse(m: &M3) -> Option<M3> {
    let c = |r1: usize, c1: usize, r2: usize, c2: usize| m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1];
    let det = m[0][0] * c(1, 1, 2, 2) - m[0][1] * c(1, 0, 2, 2) + m[0][2] * c(1, 0, 2, 1);
    if det.abs() < 1e-18 {
        return None;
    }
    let k = 1.0 / det;
    Some([
        [c(1, 1, 2, 2) * k, -c(0, 1, 2, 2) * k, c(0, 1, 1, 2) * k],
        [-c(1, 0, 2, 2) * k, c(0, 0, 2, 2) * k, -c(0, 0, 1, 2) * k],
        [c(1, 0, 2, 1) * k, -c(0, 0, 2, 1) * k, c(0, 0, 1, 1) * k],
    ])
}
/// R M R^T for the rotation q: a body-frame tensor in the world.
pub fn to_world(q: Q, m: &M3) -> M3 {
    let cols = [qrot(q, [1.0, 0.0, 0.0]), qrot(q, [0.0, 1.0, 0.0]), qrot(q, [0.0, 0.0, 1.0])];
    let r = |i: usize, j: usize| cols[j][i];
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let mut s = 0.0;
            for a in 0..3 {
                for b in 0..3 {
                    s += r(i, a) * m[a][b] * r(j, b);
                }
            }
            out[i][j] = s;
        }
    }
    out
}

/// The body's shape: contact points round the centre of mass (body frame), their radius, the inertia tensor per unit
/// mass about the centre of mass (body frame) and its inverse, the axis it lies along (the barrel) and the one it lies
/// on (its side) once it settles.
#[derive(Clone, Debug)]
pub struct Shape {
    pub probes: Vec<V3>,
    pub radius: f64,
    /// the farthest a probe's sphere reaches from the centre of mass
    pub bound: f64,
    pub inertia: M3,
    pub inv_inertia: M3,
    pub long: V3,
    pub side: V3,
}

impl Shape {
    /// From the thing's exact shape (part_shape.rs): the mass properties of its solid, and the probes its extreme points
    /// along 26 directions, pulled in by the probes' radius.
    pub fn from_compound(c: &super::part_shape::Compound, radius: f64) -> Option<(Shape, V3)> {
        let (_, com, inertia) = c.mass()?;
        let inv_inertia = inverse(&inertia)?;
        let mut probes: Vec<V3> = Vec::new();
        for e in c.extremes() {
            let o = sub(e.map(f64::from), com);
            let l = len(o);
            let p = scale(o, ((l - radius) / l.max(1e-9)).max(0.0));
            if !probes.iter().any(|q| len(sub(*q, p)) < radius) {
                probes.push(p);
            }
        }
        let bound = probes.iter().map(|p| len(*p)).fold(0.0, f64::max) + radius;
        Some((Shape { probes, radius, bound, inertia, inv_inertia, long: [0.0, 1.0, 0.0], side: [1.0, 0.0, 0.0] }, com))
    }
    /// From axis-aligned boxes [x0, x1, y0, y1, z0, z1] in the body's own frame (a gun's: origin at the grip, +Y along
    /// the barrel, +Z up) of one density: the centre of mass (their volume-weighted centroid, returned with the shape),
    /// the inertia tensor about it (each box's own plus its offset's, products of inertia included), and the probes:
    /// each box's corners pulled in by the probe radius, the hull's extremes along 26 directions kept.
    pub fn from_boxes(boxes: &[[f64; 6]], radius: f64) -> Option<(Shape, V3)> {
        let size = |b: &[f64; 6]| [(b[1] - b[0]).abs(), (b[3] - b[2]).abs(), (b[5] - b[4]).abs()];
        let mid = |b: &[f64; 6]| [(b[0] + b[1]) * 0.5, (b[2] + b[3]) * 0.5, (b[4] + b[5]) * 0.5];
        let mut volume = 0.0;
        let mut centroid = [0.0; 3];
        for b in boxes {
            let s = size(b);
            let v = s[0] * s[1] * s[2];
            volume += v;
            centroid = add(centroid, scale(mid(b), v));
        }
        if volume <= 1e-9 {
            return None;
        }
        let com = scale(centroid, 1.0 / volume);
        let mut inertia = [[0.0; 3]; 3];
        for b in boxes {
            let s = size(b);
            let v = s[0] * s[1] * s[2];
            let d = sub(mid(b), com);
            let own = [(s[1] * s[1] + s[2] * s[2]) / 12.0, (s[0] * s[0] + s[2] * s[2]) / 12.0, (s[0] * s[0] + s[1] * s[1]) / 12.0];
            let dd = dot(d, d);
            for i in 0..3 {
                for j in 0..3 {
                    let delta = if i == j { 1.0 } else { 0.0 };
                    inertia[i][j] += v * ((if i == j { own[i] } else { 0.0 }) + dd * delta - d[i] * d[j]);
                }
            }
        }
        for row in &mut inertia {
            for x in row.iter_mut() {
                *x /= volume;
            }
        }
        let inv_inertia = inverse(&inertia)?;
        let mut corners: Vec<V3> = Vec::new();
        for b in boxes {
            let (m, s) = (mid(b), size(b));
            for &sx in &[-1.0, 1.0] {
                for &sy in &[-1.0, 1.0] {
                    for &sz in &[-1.0, 1.0] {
                        // pulled in by the radius, so the probe's sphere stays inside the box's corner
                        let c = [m[0] + sx * (s[0] * 0.5 - radius).max(0.0), m[1] + sy * (s[1] * 0.5 - radius).max(0.0), m[2] + sz * (s[2] * 0.5 - radius).max(0.0)];
                        corners.push(sub(c, com));
                    }
                }
            }
        }
        let mut probes: Vec<V3> = Vec::new();
        for x in [-1.0f64, 0.0, 1.0] {
            for y in [-1.0f64, 0.0, 1.0] {
                for z in [-1.0f64, 0.0, 1.0] {
                    if x == 0.0 && y == 0.0 && z == 0.0 {
                        continue;
                    }
                    let d = [x, y, z];
                    let best = corners.iter().copied().fold(None::<V3>, |m, c| match m {
                        Some(m) if dot(m, d) >= dot(c, d) => Some(m),
                        _ => Some(c),
                    });
                    if let Some(p) = best {
                        if !probes.iter().any(|q| len(sub(*q, p)) < radius) {
                            probes.push(p);
                        }
                    }
                }
            }
        }
        let bound = probes.iter().map(|p| len(*p)).fold(0.0, f64::max) + radius;
        Some((Shape { probes, radius, bound, inertia, inv_inertia, long: [0.0, 1.0, 0.0], side: [1.0, 0.0, 0.0] }, com))
    }
}

/// How it moves and meets the world.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub gravity: f64,
    /// 1/s in flight, linear and angular (the air)
    pub drag: f64,
    pub spin_air: f64,
    pub friction: f64,
    /// restitution, for contacts closing faster than `rest_e`
    pub bounce: f64,
    pub rest_e: f64,
    /// angular momentum shed per contact
    pub spin_damp: f64,
    pub max_v: f64,
    pub max_w: f64,
    /// a contact leaving less than these is the end of it
    pub rest_v: f64,
    pub rest_w: f64,
    /// seconds of accumulated contact after which it lies down
    pub touch_rest: f64,
    /// seconds to lie down
    pub settle: f64,
    /// the longest step integrated at once (longer frames are cut into steps)
    pub max_step: f64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            gravity: 9.81,
            drag: 0.03,
            spin_air: 0.05,
            friction: 0.45,
            bounce: 0.25,
            rest_e: 0.6,
            spin_damp: 0.10,
            max_v: 30.0,
            max_w: 40.0,
            rest_v: 0.35,
            rest_w: 2.5,
            touch_rest: 1.0,
            settle: 0.2,
            max_step: 1.0 / 240.0,
        }
    }
}

/// What the world answered for a ray: where, its normal (towards the ray's start) and its material (opaque).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub point: V3,
    pub normal: V3,
    pub material: u64,
}

pub trait World {
    /// The first hit of the segment a..b, if any.
    fn ray(&mut self, a: V3, b: V3) -> Option<Hit>;
    /// A floor to fall back on where a ray finds nothing (the player's feet): its height, if known.
    fn floor(&self) -> Option<f64> {
        None
    }
    /// Position-aware fallback floor (allows disabling the player-feet floor over open drops / roof edges).
    fn floor_at(&mut self, _p: V3) -> Option<f64> {
        self.floor()
    }
}

/// One contact that closed fast enough to be heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Impact {
    pub point: V3,
    pub normal: V3,
    pub material: u64,
    /// the closing speed along the normal, m/s
    pub speed: f64,
}

#[derive(Clone, Debug)]
pub struct Body {
    /// the centre of mass, the orientation, the velocity and the angular momentum per unit mass (world)
    pub p: V3,
    pub q: Q,
    pub v: V3,
    pub l: V3,
    pub t: f64,
    touch: f64,
    /// the frames since a probe last touched (the broad phase is skipped while it is in contact)
    since_contact: u32,
    /// lying down: from, to, elapsed
    settle: Option<(V3, Q, V3, Q, f64)>,
    pub resting: bool,
    pub last_normal: Option<V3>,
    /// seconds since a hand touched it (a long time: never), and the parts of the hands that do now (a bit each of
    /// hand_contact's `part`)
    pub since_hand: f64,
    pub hand_parts: u16,
    /// the hardest push of a hand this frame, m/s
    pub hand_knock: f64,
    /// at rest on a hand (hand_contact.rs), and how long it has hardly moved on it
    pub asleep: Option<super::hand_contact::Asleep>,
    quiet: f64,
}

impl Body {
    /// Put somewhere else at rest in the air (a development drop): its contacts, its lying down on what it lay on and
    /// its sleep on a hand forgotten, so nothing pulls it back there.
    pub fn place(&mut self, p: V3, q: Q) {
        (self.p, self.q, self.v, self.l) = (p, qnorm(q), [0.0; 3], [0.0; 3]);
        (self.touch, self.since_contact, self.settle, self.resting, self.last_normal) = (0.0, u32::MAX, None, false, None);
        (self.asleep, self.quiet, self.hand_parts, self.hand_knock) = (None, 0.0, 0, 0.0);
    }
    /// From the centre of mass's pose and motion.
    pub fn new(p: V3, q: Q, v: V3, w: V3, shape: &Shape, prm: &Params) -> Body {
        let clamp = |a: V3, m: f64| {
            let l = len(a);
            if l > m {
                scale(a, m / l)
            } else {
                a
            }
        };
        let q = qnorm(q);
        let l = mat_vec(&to_world(q, &shape.inertia), clamp(w, prm.max_w));
        Body { p, q, v: clamp(v, prm.max_v), l, t: 0.0, touch: 0.0, since_contact: u32::MAX, settle: None, resting: false, last_normal: None, since_hand: 1e9, hand_parts: 0, hand_knock: 0.0, asleep: None, quiet: 0.0 }
    }

    /// Let go of where it was held: `origin`/`q` the body frame's origin (a gun's grip) in the world, `v` that point's
    /// velocity and `w` the hand's angular velocity; the centre of mass `com` (body frame) leaves at v + w x r.
    pub fn from_grip(origin: V3, q: Q, v: V3, w: V3, com: V3, shape: &Shape, prm: &Params) -> Body {
        let r = qrot(q, com);
        Body::new(add(origin, r), q, add(v, cross(w, r)), w, shape, prm)
    }

    /// The body frame's origin (the grip) for placing the entity.
    pub fn origin(&self, com: V3) -> V3 {
        sub(self.p, qrot(self.q, com))
    }

    pub fn omega(&self, shape: &Shape) -> V3 {
        mat_vec(&to_world(self.q, &shape.inv_inertia), self.l)
    }

    /// The frame's time `dt` in steps of at most `max_step`; the impacts heard on the way.
    pub fn advance(&mut self, dt: f64, shape: &Shape, prm: &Params, world: &mut dyn World) -> Vec<Impact> {
        self.advance_with(dt, shape, prm, world, None)
    }

    /// The same with the hands about it (hand_contact.rs): while one is near, in finer steps.
    pub fn advance_with(&mut self, dt: f64, shape: &Shape, prm: &Params, world: &mut dyn World, hands: Option<&super::hand_contact::Field>) -> Vec<Impact> {
        let mut out = Vec::new();
        let dt = dt.min(0.1);
        self.hand_parts = 0;
        self.hand_knock = 0.0;
        self.since_hand += dt;
        let hands = hands.filter(|f| f.near(self.p, shape.bound + len(self.v) * dt + 0.02));
        let max_step = if hands.is_some() { prm.max_step.min(1.0 / 480.0) } else { prm.max_step };
        let n = ((dt / max_step).ceil() as usize).clamp(1, 48);
        let h = dt / n as f64;
        let mut contacts = Vec::new();
        if let Some(mut a) = self.asleep.take() {
            // carried by the hand it lies on, while the hand keeps it and nothing else meets it
            if let Some((p, q, v, w)) = hands.and_then(|f| f.carry(&mut a, prm.gravity)) {
                let other = hands.is_some_and(|f| {
                    f.contacts(p, q, 1.0, &mut contacts);
                    contacts.iter().any(|c| usize::from(c.part / 8) != a.side)
                });
                if !other && !self.near_anything(dt, shape, world) {
                    (self.p, self.q, self.v) = (p, q, v);
                    self.l = mat_vec(&to_world(q, &shape.inertia), w);
                    self.t += dt;
                    self.since_hand = 0.0;
                    self.hand_parts = a.parts;
                    self.asleep = Some(a);
                    return out;
                }
            }
            self.quiet = 0.0;
        }
        if let (Some(f), true) = (hands, self.resting || self.settle.is_some()) {
            // lying on the ground: a hand on it wakes it
            f.contacts(self.p, self.q, 1.0, &mut contacts);
            if contacts.iter().any(|c| c.depth > 0.0015 || len(c.vel) > 0.15) {
                (self.resting, self.settle, self.touch) = (false, None, 0.0);
            }
        }
        let near = self.resting || self.settle.is_some() || self.since_contact < 2 || self.near_anything(dt, shape, world);
        for k in 0..n {
            self.step(h, shape, prm, world, &mut out, near);
            if let (Some(f), false) = (hands, self.resting || self.settle.is_some()) {
                self.meet_hands(f, (k + 1) as f64 / n as f64, h, shape, prm, &mut contacts);
            }
        }
        if let Some(f) = hands {
            self.fall_asleep(f, dt, shape, &mut contacts);
        }
        out
    }

    /// Lying on one hand with hardly a motion of its own: it goes to rest there.
    fn fall_asleep(&mut self, f: &super::hand_contact::Field, dt: f64, shape: &Shape, contacts: &mut Vec<super::hand_contact::Contact>) {
        use super::hand_contact::{Asleep, SLEEP_AFTER, SLEEP_V, SLEEP_W};
        let hold = || -> Option<usize> {
            if self.since_hand > 0.0 || self.since_contact < 2 {
                return None;
            }
            let side = if self.hand_parts & 0x00ff != 0 { 0 } else { 1 };
            // one hand's only
            (self.hand_parts & (0xff << (8 * (1 - side))) == 0).then_some(side)
        };
        let side = hold();
        let calm = side.and_then(|s| f.hand_motion(s, self.p)).is_some_and(|(v, w)| len(sub(self.v, v)) < SLEEP_V && len(sub(self.omega(shape), w)) < SLEEP_W);
        self.quiet = if calm { self.quiet + dt } else { 0.0 };
        if let (true, Some(side), Some(Some(w))) = (self.quiet > SLEEP_AFTER, side, side.map(|s| f.wrist[s])) {
            f.contacts(self.p, self.q, 1.0, contacts);
            // enough under it to lie on: three points apart from each other
            let apart = contacts.iter().map(|c| len(sub(c.point, contacts[0].point))).fold(0.0, f64::max);
            let up = contacts.iter().fold([0.0; 3], |s, c| add(s, c.normal));
            let l = len(up);
            let finger = self.hand_parts & !0x0101 == 0 && !contacts.is_empty();
            if (contacts.len() < 3 || apart < 0.012 || l < 1e-6) && !(finger && self.quiet > 2.0 * SLEEP_AFTER && l > 1e-6) {
                return;
            }
            let iq = qconj(w[1].1);
            let mu = contacts.iter().map(|c| c.mu).sum::<f64>() / contacts.len() as f64;
            let parts = contacts.iter().fold(0u16, |s, c| s | 1 << c.part);
            self.asleep = Some(Asleep { side, p: qrot(iq, sub(self.p, w[1].0)), q: qnorm(qmul(iq, self.q)), up: qrot(iq, scale(up, 1.0 / l)), mu, vel: None, acc: [0.0; 3], parts, hang: finger.then(|| qrot(iq, [0.0, 0.0, -1.0])) });
        }
    }

    /// The hands' spheres against it at this step (hand_contact.rs): the contacts solved together, what is pressed in
    /// brought out.
    fn meet_hands(&mut self, f: &super::hand_contact::Field, u: f64, h: f64, shape: &Shape, prm: &Params, contacts: &mut Vec<super::hand_contact::Contact>) {
        f.contacts(self.p, self.q, u, contacts);
        if contacts.is_empty() && f.ring.is_none() {
            return;
        }
        let iw = to_world(self.q, &shape.inv_inertia);
        let push = super::hand_contact::solve(contacts, self.p, &mut self.v, &mut self.l, &iw);
        super::hand_contact::push_out(contacts, &mut self.p, &mut self.q, &shape.inv_inertia);
        self.hand_knock = self.hand_knock.max(push);
        self.since_hand = 0.0;
        if contacts.is_empty() {
            self.hand_parts |= f.ring.map_or(0, |r| 1 << (8 * r.0));
        }
        for c in contacts.iter() {
            self.hand_parts |= 1 << c.part;
        }
        // a thing lying on the skin does not roll and rock for ever
        let on_skin = contacts.len() >= 3 && self.hand_parts & 0x6060 != 0;
        if on_skin {
            self.l = scale(self.l, (1.0 - 2.5 * h).max(0.0));
        }
        // the guard round a finger: it swings about the finger, and is kept square to it
        if let Some((side, axis, up)) = f.ring {
            use super::hand_contact::{ALONG, KNUCKLE, KNUCKLE_OUT, LEAN, LEAN_BACK, RING_ARM, RING_MU, SWING, WOBBLE};
            let w = self.omega(shape);
            let (hand_v, hand) = f.hand_motion(side, self.p).unwrap_or(([0.0; 3], [0.0; 3]));
            let out = ((KNUCKLE - up) * KNUCKLE_OUT).clamp(0.0, 0.5);
            let slip = dot(sub(self.v, hand_v), axis) - out;
            // Coulomb friction along the finger: in a step it takes up to mu times what presses the guard on the finger
            // (the weight across it, the spin's pull round it) off the slip -- all of it when that is less, so the weight
            // along a finger pointing down a little never starts it -- and the pad's give takes its share of what is left
            let g = [0.0, 0.0, -prm.gravity];
            let g_along = dot(g, axis);
            let spin = dot(sub(w, hand), axis);
            let press = len(sub(g, scale(axis, g_along))) + spin * spin * RING_ARM;
            let cap = RING_MU * press * h;
            let left = if slip.abs() <= cap { 0.0 } else { slip - cap * slip.signum() };
            let left = left * (1.0 - (ALONG * h).min(1.0));
            let take = if slip < 0.0 && out > 0.0 { slip } else { slip - left };
            self.v = sub(self.v, scale(axis, take));
            let rel = sub(w, hand);
            let round = scale(axis, dot(rel, axis));
            let off = sub(rel, round);
            let x = qrot(self.q, shape.side);
            let x = if dot(x, axis) < 0.0 { scale(x, -1.0) } else { x };
            let e = cross(x, axis);
            let lean = len(e).min(1.0).asin();
            let back = if lean > LEAN { scale(e, LEAN_BACK * (lean - LEAN) / len(e).max(1e-6)) } else { [0.0; 3] };
            let k = (WOBBLE * h).min(1.0);
            let keep = add(hand, add(scale(round, (1.0 - SWING * h).max(0.0)), add(scale(off, 1.0 - k), scale(back, k))));
            self.l = mat_vec(&to_world(self.q, &shape.inertia), keep);
        }
        let w = self.omega(shape);
        if len(w) > 1.5 * prm.max_w {
            self.l = scale(self.l, 1.5 * prm.max_w / len(w));
        }
        self.touch = 0.0;
    }

    /// THE BROAD PHASE: anything within this frame's reach of the body -- its bound sphere grown by the frame's travel
    /// -- along the six axes, the eight diagonals and the velocity. Nothing there: the probes are not asked this frame
    /// (free flight costs 15 rays a frame, not two per probe per step).
    fn near_anything(&self, dt: f64, shape: &Shape, world: &mut dyn World) -> bool {
        let travel = len(self.v) * dt + len(self.omega(shape)) * dt * shape.bound;
        let reach = shape.bound + travel + 0.05;
        let mut dirs: Vec<V3> = Vec::with_capacity(15);
        for d in [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]] {
            dirs.push(d);
        }
        let k = 1.0 / 3f64.sqrt();
        for x in [-k, k] {
            for y in [-k, k] {
                for z in [-k, k] {
                    dirs.push([x, y, z]);
                }
            }
        }
        let vl = len(self.v);
        if vl > 1e-3 {
            dirs.push(scale(self.v, 1.0 / vl));
        }
        if world.floor_at(self.p).is_some_and(|fz| self.p[2] - reach <= fz) {
            return true;
        }
        dirs.iter().any(|d| world.ray(self.p, add(self.p, scale(*d, reach))).is_some())
    }

    fn step(&mut self, h: f64, shape: &Shape, prm: &Params, world: &mut dyn World, out: &mut Vec<Impact>, near: bool) {
        self.t += h;
        if self.resting {
            return;
        }
        if let Some((p0, q0, p1, q1, e)) = self.settle {
            let e = e + h;
            let u = (e / prm.settle).min(1.0);
            let u = u * u * (3.0 - 2.0 * u);
            self.p = [0, 1, 2].map(|k| p0[k] + (p1[k] - p0[k]) * u);
            self.q = qslerp(q0, q1, u);
            self.settle = Some((p0, q0, p1, q1, e));
            if e >= prm.settle {
                self.resting = true;
                self.v = [0.0; 3];
                self.l = [0.0; 3];
            }
            return;
        }
        let (q_old, p_old) = (self.q, self.p);
        let mut v = self.v;
        v[2] -= prm.gravity * h;
        v = scale(v, (1.0 - prm.drag * h).max(0.0));
        let mut l = scale(self.l, (1.0 - prm.spin_air * h).max(0.0));
        // torque-free: the momentum stays, the angular velocity follows the orientation (midpoint)
        let w0 = mat_vec(&to_world(q_old, &shape.inv_inertia), l);
        let q_mid = qadvance(q_old, w0, h * 0.5);
        let w_mid = mat_vec(&to_world(q_mid, &shape.inv_inertia), l);
        let q = qadvance(q_old, w_mid, h);
        let mut p = add(p_old, scale(v, h));
        let r = shape.radius;
        let floor = world.floor_at(p);
        let mut touching: Vec<(f64, Hit, V3)> = Vec::new();
        // the centre of mass's own way first: a thin wall between the old and the new centre stops it there
        if near {
            if let Some(hh) = world.ray(p_old, p).filter(|hh| dot(sub(p, p_old), hh.normal) < 0.0) {
                p = add(hh.point, scale(hh.normal, r));
            }
        }
        for o in shape.probes.iter().filter(|_| near) {
            let (a, b) = (add(p_old, qrot(q_old, *o)), add(p, qrot(q, *o)));
            let step = sub(b, a);
            let sl = len(step);
            let mut hit = None;
            if sl > 1e-6 {
                let far = add(a, scale(step, (sl + r) / sl));
                hit = world.ray(a, far).filter(|hh| dot(step, hh.normal) < 0.0);
            }
            // and from the centre of mass out through the probe: a probe that ended up inside (a contact already
            // pressed in, a turn that swung it through) still finds the surface between it and the centre
            let out = sub(b, p);
            let ol = len(out);
            if ol > 1e-6 {
                let far = add(p, scale(out, (ol + r) / ol));
                if let Some(hh) = world.ray(p, far).filter(|hh| dot(out, hh.normal) < 0.0) {
                    let deeper = |x: &Hit| r - dot(sub(b, x.point), x.normal);
                    if hit.is_none_or(|h0| deeper(&hh) > deeper(&h0)) {
                        hit = Some(hh);
                    }
                }
            }
            if hit.is_none() {
                if let Some(fz) = floor {
                    if b[2] - r <= fz {
                        hit = Some(Hit { point: [b[0], b[1], fz], normal: [0.0, 0.0, 1.0], material: 0 });
                    }
                }
            }
            if let Some(hh) = hit {
                let pen = r + 0.001 - dot(sub(b, hh.point), hh.normal);
                if pen > 0.0 {
                    touching.push((pen, hh, qrot(q, *o)));
                }
            }
        }
        if !near {
            if let Some(fz) = floor {
                for o in &shape.probes {
                    let b = add(p, qrot(q, *o));
                    if b[2] - r <= fz {
                        touching.push((r + 0.001 - (b[2] - fz), Hit { point: [b[0], b[1], fz], normal: [0.0, 0.0, 1.0], material: 0 }, qrot(q, *o)));
                    }
                }
            }
        }
        let iw = to_world(q, &shape.inv_inertia);
        let mut w = mat_vec(&iw, l);
        // out of the surfaces: each contact's depth along its normal, what an earlier one already moved not counted twice
        let mut moved = [0.0; 3];
        for (pen, hh, _) in &touching {
            let need = pen - 0.001 - dot(moved, hh.normal);
            if need > 0.0 {
                moved = add(moved, scale(hh.normal, need));
            }
        }
        p = add(p, moved);
        for (_, hh, arm) in &touching {
            let n = hh.normal;
            let cv = add(v, cross(w, *arm));
            let vn = dot(cv, n);
            if vn >= 0.0 {
                continue;
            }
            if -vn > 0.25 {
                out.push(Impact { point: hh.point, normal: n, material: hh.material, speed: -vn });
            }
            let e = if -vn > prm.rest_e { prm.bounce } else { 0.0 };
            let cr = cross(*arm, n);
            let kn = 1.0 + dot(cr, mat_vec(&iw, cr));
            let jn = -(1.0 + e) * vn / kn;
            v = add(v, scale(n, jn));
            l = add(l, scale(cr, jn));
            w = mat_vec(&iw, l);
            let cv = add(v, cross(w, *arm));
            let tv = sub(cv, scale(n, dot(cv, n)));
            let tl = len(tv);
            if tl > 1e-6 {
                let u = scale(tv, 1.0 / tl);
                let du = cross(*arm, u);
                let kt = 1.0 + dot(du, mat_vec(&iw, du));
                let jt = (tl / kt).min(prm.friction * jn);
                v = sub(v, scale(u, jt));
                l = sub(l, scale(du, jt));
            }
            l = scale(l, (1.0 - prm.spin_damp).max(0.0));
            w = mat_vec(&iw, l);
        }
        let wl = len(w);
        if wl > prm.max_w {
            l = scale(l, prm.max_w / wl);
            w = scale(w, prm.max_w / wl);
        }
        (self.p, self.q, self.v, self.l) = (p, q, v, l);
        self.since_contact = if touching.is_empty() { self.since_contact.saturating_add(1) } else { 0 };
        if let Some((_, hh, _)) = touching.iter().max_by(|a, b| a.0.total_cmp(&b.0)) {
            self.touch += h;
            self.last_normal = Some(hh.normal);
            if (len(v) < prm.rest_v && len(w) < prm.rest_w) || self.touch > prm.touch_rest {
                self.lie_down(shape, hh.point, hh.normal, world);
            }
        }
    }

    /// Laid on its side on the surface it came to rest on, its barrel kept in that plane, the lowest probe on it.
    fn lie_down(&mut self, shape: &Shape, at: V3, n: V3, world: &mut dyn World) {
        // the side nearer the surface's normal faces it; the normal itself is up
        let up = n;
        let face = if dot(qrot(self.q, shape.side), n) < 0.0 { scale(shape.side, -1.0) } else { shape.side };
        let flat = |a: V3| sub(a, scale(up, dot(a, up)));
        let mut fwd = flat(qrot(self.q, shape.long));
        if len(fwd) < 1e-3 {
            fwd = flat(qrot(self.q, cross(face, shape.long)));
        }
        if len(fwd) < 1e-3 {
            self.resting = true;
            return;
        }
        let fwd = scale(fwd, 1.0 / len(fwd));
        let body = from_axes(face, shape.long, cross(face, shape.long));
        let target = from_axes(up, fwd, cross(up, fwd));
        let q1 = qnorm(qmul(target, qconj(body)));
        let low = shape.probes.iter().map(|o| dot(qrot(q1, *o), up)).fold(f64::INFINITY, f64::min);
        let mut p1 = add(self.p, scale(up, dot(at, up) + shape.radius - low - dot(self.p, up)));
        // lying down must not lay it into a wall beside it: the settled pose's probes, seen from its centre, pushed
        // out of any other surface they would be in (a few rounds: a corner has two)
        for _ in 0..3 {
            let mut moved = false;
            for o in &shape.probes {
                let b = add(p1, qrot(q1, *o));
                let out = sub(b, p1);
                let ol = len(out);
                if ol < 1e-6 {
                    continue;
                }
                let far = add(p1, scale(out, (ol + shape.radius) / ol));
                if let Some(hh) = world.ray(p1, far).filter(|hh| dot(out, hh.normal) < 0.0 && dot(hh.normal, up) < 0.9) {
                    let pen = shape.radius + 0.001 - dot(sub(b, hh.point), hh.normal);
                    if pen > 0.0 {
                        p1 = add(p1, scale(hh.normal, pen));
                        moved = true;
                    }
                }
            }
            if !moved {
                break;
            }
        }
        self.settle = Some((self.p, self.q, p1, q1, 0.0));
        self.v = [0.0; 3];
        self.l = [0.0; 3];
    }

    pub fn settling(&self) -> bool {
        self.settle.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Floor(f64);
    impl World for Floor {
        fn ray(&mut self, a: V3, b: V3) -> Option<Hit> {
            if (a[2] - self.0) * (b[2] - self.0) <= 0.0 && a[2] != b[2] {
                let t = (a[2] - self.0) / (a[2] - b[2]);
                Some(Hit { point: add(a, scale(sub(b, a), t)), normal: [0.0, 0.0, 1.0], material: 7 })
            } else {
                None
            }
        }
    }
    struct Wall(f64);
    impl World for Wall {
        fn ray(&mut self, a: V3, b: V3) -> Option<Hit> {
            // a wall at y = self.0 facing -y, and the floor at z = 0
            if a[1] < self.0 && b[1] >= self.0 {
                let t = (self.0 - a[1]) / (b[1] - a[1]);
                return Some(Hit { point: add(a, scale(sub(b, a), t)), normal: [0.0, -1.0, 0.0], material: 3 });
            }
            Floor(0.0).ray(a, b)
        }
    }
    struct Air;
    impl World for Air {
        fn ray(&mut self, _a: V3, _b: V3) -> Option<Hit> {
            None
        }
    }
    fn pistol() -> (Shape, V3) {
        // the Kenshin's boxes from weapon_shapes.json
        let boxes = [
            [-0.019, 0.0178, -0.0635, 0.1357, -0.139, -0.0763],
            [-0.019, 0.015, -0.0333, 0.1117, -0.0763, -0.0507],
            [-0.019, 0.0181, -0.0398, 0.2297, -0.0507, 0.0525],
            [-0.0371, -0.019, 0.1032, 0.1993, 0.0089, 0.0472],
        ];
        Shape::from_boxes(&boxes, 0.012).unwrap()
    }
    fn rod() -> Shape {
        // a rifle-like rod: 0.9 x 0.06 x 0.12
        Shape::from_boxes(&[[-0.03, 0.03, -0.45, 0.45, -0.06, 0.06]], 0.01).unwrap().0
    }
    fn energy(b: &Body, s: &Shape) -> f64 {
        0.5 * dot(b.omega(s), b.l)
    }

    #[test]
    fn shape_of_a_pistol() {
        let (s, com) = pistol();
        assert!(com[1] > 0.0 && com[1] < 0.1, "the centre of mass ahead of the grip: {com:?}");
        assert!(s.probes.len() >= 8 && s.probes.len() <= 26, "{}", s.probes.len());
        let muzzle = s.probes.iter().map(|p| p[1] + com[1]).fold(f64::MIN, f64::max);
        assert!((muzzle - (0.2297 - 0.012)).abs() < 1e-6, "the muzzle's probe: {muzzle}");
        // the barrel's axis is the easy one to spin about, the side axis (end over end) the hard one
        assert!(s.inertia[1][1] < s.inertia[0][0] && s.inertia[1][1] < s.inertia[2][2], "{:?}", s.inertia);
    }

    #[test]
    fn a_rod_box_tensor_is_the_textbook_one() {
        let s = rod();
        let (a, b, c) = (0.06f64, 0.9f64, 0.12f64);
        assert!((s.inertia[0][0] - (b * b + c * c) / 12.0).abs() < 1e-9);
        assert!((s.inertia[1][1] - (a * a + c * c) / 12.0).abs() < 1e-9);
        assert!((s.inertia[2][2] - (a * a + b * b) / 12.0).abs() < 1e-9);
        assert!(s.inertia[0][1].abs() < 1e-12);
    }

    #[test]
    fn released_spinning_from_the_grip_the_centre_leaves_faster() {
        let (s, com) = pistol();
        let prm = Params::default();
        // a flick about the side axis (x): the centre of mass ahead of the grip gets w x r
        let b = Body::from_grip([0.0; 3], [0.0, 0.0, 0.0, 1.0], [0.0, 2.0, 0.0], [10.0, 0.0, 0.0], com, &s, &prm);
        let r = com;
        let want = add([0.0, 2.0, 0.0], cross([10.0, 0.0, 0.0], r));
        assert!(len(sub(b.v, want)) < 1e-9, "{:?} {:?}", b.v, want);
        assert!(len(sub(b.omega(&s), [10.0, 0.0, 0.0])) < 1e-9);
        assert!(len(sub(b.origin(com), [0.0; 3])) < 1e-12);
    }

    #[test]
    fn in_the_air_momentum_and_energy_are_kept() {
        let s = rod();
        let prm = Params { drag: 0.0, spin_air: 0.0, ..Params::default() };
        // end over end with a little roll: a stable axis (the largest moment) stays the spin's axis
        let mut b = Body::new([0.0, 0.0, 100.0], [0.0, 0.0, 0.0, 1.0], [0.0; 3], [12.0, 0.0, 0.5], &s, &prm);
        let (l0, e0) = (b.l, energy(&b, &s));
        for _ in 0..90 {
            b.advance(1.0 / 45.0, &s, &prm, &mut Air);
        }
        assert!(len(sub(b.l, l0)) < 1e-9);
        assert!((energy(&b, &s) - e0).abs() / e0 < 0.02, "energy {e0} -> {}", energy(&b, &s));
    }

    #[test]
    fn spun_about_the_middle_axis_it_tumbles() {
        // the intermediate axis theorem: a spin about the middle moment does not stay there
        let s = Shape::from_boxes(&[[-0.03, 0.03, -0.3, 0.3, -0.1, 0.1]], 0.01).unwrap().0;
        let prm = Params { drag: 0.0, spin_air: 0.0, ..Params::default() };
        // moments: x (0.6^2+0.2^2) largest, z (0.06^2+0.6^2) middle, y smallest
        let mut b = Body::new([0.0, 0.0, 100.0], [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.01, 0.01, 15.0], &s, &prm);
        let mut left = false;
        for _ in 0..200 {
            b.advance(1.0 / 45.0, &s, &prm, &mut Air);
            let w_body = qrot(qconj(b.q), b.omega(&s));
            if w_body[2].abs() < 0.5 * len(w_body) {
                left = true;
            }
        }
        assert!(left, "the spin left the middle axis");
    }

    #[test]
    fn falls_bounces_and_lies_on_its_side() {
        let (s, _) = pistol();
        let prm = Params::default();
        let mut b = Body::new([0.0, 0.0, 1.2], [0.0, 0.0, 0.0, 1.0], [1.0, 0.5, 2.0], [3.0, 8.0, 1.0], &s, &prm);
        let mut heard = Vec::new();
        let mut floor = Floor(0.0);
        for _ in 0..400 {
            heard.extend(b.advance(1.0 / 45.0, &s, &prm, &mut floor));
            if b.resting {
                break;
            }
        }
        assert!(b.resting, "at rest within 9 s: {:?} {:?}", b.v, b.l);
        assert!(!heard.is_empty() && heard[0].speed > 3.0 && heard[0].material == 7, "{heard:?}");
        let lowest = s.probes.iter().map(|o| add(b.p, qrot(b.q, *o))[2]).fold(f64::INFINITY, f64::min);
        assert!((lowest - s.radius).abs() < 0.004, "on the floor: {lowest}");
        let side = qrot(b.q, s.side);
        assert!(side[2].abs() > 0.99, "on its side: {side:?}");
    }

    #[test]
    fn a_fast_throw_does_not_pass_the_wall() {
        let (s, _) = pistol();
        let prm = Params::default();
        let mut b = Body::new([0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0], [0.0, 25.0, 1.0], [0.0, 0.0, 25.0], &s, &prm);
        let mut wall = Wall(2.0);
        let mut heard = Vec::new();
        for _ in 0..600 {
            heard.extend(b.advance(1.0 / 45.0, &s, &prm, &mut wall));
            for o in &s.probes {
                let y = add(b.p, qrot(b.q, *o))[1];
                assert!(y < 2.0 + 1e-3, "a probe through the wall: {y} at {} s, settling {}, resting {}, p {:?} v {:?}", b.t, b.settling(), b.resting, b.p, b.v);
            }
            if b.resting {
                break;
            }
        }
        assert!(b.resting);
        assert!(heard.iter().any(|i| i.material == 3), "the wall heard: {heard:?}");
    }

    struct Counting(Wall, u32);
    impl World for Counting {
        fn ray(&mut self, a: V3, b: V3) -> Option<Hit> {
            self.1 += 1;
            self.0.ray(a, b)
        }
    }
    #[test]
    fn free_flight_asks_few_rays() {
        let (s, _) = pistol();
        let prm = Params::default();
        let mut b = Body::new([0.0, 0.0, 30.0], [0.0, 0.0, 0.0, 1.0], [0.0, 3.0, 0.0], [6.0, 0.0, 0.0], &s, &prm);
        let mut w = Counting(Wall(50.0), 0);
        for _ in 0..45 {
            b.advance(1.0 / 45.0, &s, &prm, &mut w);
        }
        assert!(w.1 <= 45 * 15, "{} rays in a second of free flight", w.1);
    }

    #[test]
    fn steps_do_not_depend_on_the_frame_rate() {
        let (s, _) = pistol();
        let prm = Params::default();
        let end = |fps: f64| {
            let mut b = Body::new([0.0, 0.0, 3.0], [0.0, 0.0, 0.0, 1.0], [2.0, 0.0, 0.0], [4.0, 1.0, 0.0], &s, &prm);
            for _ in 0..(0.4 * fps).round() as usize {
                b.advance(1.0 / fps, &s, &prm, &mut Air);
            }
            (b.p, b.q)
        };
        let ((a, qa), (c, qc)) = (end(45.0), end(90.0));
        assert!(len(sub(a, c)) < 0.01, "{a:?} {c:?}");
        assert!((qa[0] * qc[0] + qa[1] * qc[1] + qa[2] * qc[2] + qa[3] * qc[3]).abs() > 0.999);
    }
}
