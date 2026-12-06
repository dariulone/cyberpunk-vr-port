//! THE GUN IN THE OTHER HAND, AS IT IS: its exact shape (cvr-physhands part_shape, the weapon meshes' closed shapes, the
//! ones a loose gun meets the hands with and hangs by its trigger guard on) on the hand that holds it, met by the free
//! hand. It replaces the gun's few boxes on the holding hand's body (shapes.rs), which were up to a couple of
//! centimetres off the gun and kept the magazine there while it was out (a rifle's 19 cm under the well).
//!
//! The free hand's rigid parts (its palm's box and its forearm, touch.rs body_shapes, as spheres) collide and slide on it
//! where its body is sent (step.rs, keep_off); its fingers bend on it in the fingers' own solve (fingers.rs), as they do
//! on the world. The shape is asked for its nearest surface (a bounding-volume tree over its triangles, the distance
//! signed); a hand far from the gun is passed by the gun's bounding sphere alone.
use super::body::actor;
use super::loose::global_pose;
use super::math::{compose, qconj, qmul, qrot};
use super::px::{self, BoxGeometry, CapsuleGeometry, PxTransform};
use super::tick_ms;
use super::touch::body_shapes;
use cvr_physhands::part_shape::Compound;
use std::sync::{Arc, Mutex};

struct Held {
    holder: usize,
    /// the gun's frame in the holding hand body's: turn and place
    q: [f32; 4],
    p: [f32; 3],
    shape: Arc<Compound>,
    /// the farthest of the shape from the gun's origin, m
    reach: f32,
    at: u64,
}
static HELD: Mutex<Option<Held>> = Mutex::new(None);

/// The gun in the hand `holder` (script thread): its frame in the hand body's (turn x y z w, then place) and its shape;
/// sent again while it is held (a shape older than 1.5 s is no longer met).
pub fn set(holder: usize, frame: &[f32; 7], shape: Arc<Compound>) {
    let reach = shape
        .parts
        .iter()
        .flat_map(|(part, at, q)| {
            let (lo, hi) = (part.lo, part.hi);
            (0..8).map(move |k| {
                let c = [if k & 1 == 0 { lo[0] } else { hi[0] }, if k & 2 == 0 { lo[1] } else { hi[1] }, if k & 4 == 0 { lo[2] } else { hi[2] }];
                let w = cvr_physhands::part_shape::qrot(*q, c);
                let w = [w[0] + at[0], w[1] + at[1], w[2] + at[2]];
                (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt()
            })
        })
        .fold(0.0f32, f32::max);
    let held = Held { holder, q: [frame[0], frame[1], frame[2], frame[3]], p: [frame[4], frame[5], frame[6]], shape, reach, at: tick_ms() };
    *HELD.lock().unwrap_or_else(|p| p.into_inner()) = Some(held);
}
/// No gun in a hand (script thread).
pub fn clear() {
    *HELD.lock().unwrap_or_else(|p| p.into_inner()) = None;
}
/// Which hand holds the gun whose shape is met, if one does.
pub fn holder() -> Option<usize> {
    HELD.lock().ok().and_then(|g| g.as_ref().filter(|h| tick_ms().wrapping_sub(h.at) < 1500).map(|h| h.holder))
}

fn sub(a: &[f32; 3], b: &[f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn len(a: &[f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// The spheres of one shape of the hand, in the hand body's frame: (centre, radius). The shape's own bounding sphere
/// first (`bound`).
fn spheres(geometry: &[u8; 16], local: &PxTransform, out: &mut Vec<([f32; 3], f32)>) -> Option<([f32; 3], f32)> {
    let kind = i32::from_ne_bytes([geometry[0], geometry[1], geometry[2], geometry[3]]);
    let at = |x: f32, y: f32, z: f32| {
        let (_, p) = compose(&local.q, &local.p, &[0.0, 0.0, 0.0, 1.0], &[x, y, z]);
        p
    };
    if kind == px::GEOM_BOX {
        // SAFETY: the 16 bytes hold the box when the kind says so.
        let b: BoxGeometry = unsafe { core::ptr::read_unaligned(geometry.as_ptr().cast()) };
        let h = b.half;
        let r = h[0].min(h[1]).min(h[2]).max(0.004);
        let n = h.map(|e| ((e / r).ceil() as usize).clamp(1, 5));
        for i in 0..n[0] {
            for j in 0..n[1] {
                for k in 0..n[2] {
                    let c = |e: f32, m: usize, i: usize| if m == 1 { 0.0 } else { -e + r + (2.0 * (e - r)) * i as f32 / (m - 1) as f32 };
                    out.push((at(c(h[0], n[0], i), c(h[1], n[1], j), c(h[2], n[2], k)), r));
                }
            }
        }
        return Some((local.p, len(&h)));
    }
    if kind == px::GEOM_CAPSULE {
        // SAFETY: as above, the capsule.
        let c: CapsuleGeometry = unsafe { core::ptr::read_unaligned(geometry.as_ptr().cast()) };
        let (r, h) = (c.radius.max(0.003), c.half_height.max(0.0));
        let m = ((2.0 * h / r).ceil() as usize).clamp(1, 6);
        for i in 0..=m {
            out.push((at(-h + 2.0 * h * i as f32 / m as f32, 0.0, 0.0), r));
        }
        return Some((local.p, h + r));
    }
    None
}

static mut SAID_AT: [u64; 2] = [0; 2];
static mut SPHERES: Vec<([f32; 3], f32)> = Vec::new();
/// Per sphere of SPHERES: a finger's (true) or the palm's and the forearm's; and left out this step (a finger already in
/// the gun where the hand stands: the fingers' solve bends it out, it does not shove the hand).
static mut FINGER: Vec<bool> = Vec::new();
/// Per sphere of SPHERES: the hand's part it is of (touch.rs: 0 palm, 1 finger, 2 forearm); and how many of each were in
/// the gun in the last step (a diagnostic).
static mut PART: Vec<u8> = Vec::new();
static mut PART_IN: [u32; 3] = [0; 3];
static mut SKIP: Vec<bool> = Vec::new();
/// THE GIVE OF THE TWO HANDS MET (physics thread): how far the free hand and the gun with its holding hand are put off
/// their targets by meeting each other, m, the scene's. A state, eased away every step (GIVE_EASE) and added to by what
/// the step's meeting pushes them apart by, the overlap taken out whole in the step it comes. Measured on the TARGETS,
/// the gun where its holding hand is sent: the bodies follow theirs a step or more late, and pushes taken from where
/// the bodies stood came back later and kept both hands swinging (a gun driven into a still hand: the hand turned back
/// 13 times in 1.5 s, 20 mm and more each).
struct Give {
    /// the free hand and the holding one
    side: usize,
    holder: usize,
    /// the free hand's way off its target, and the gun's (its holding hand's) off its own
    hand: [f32; 3],
    gun: [f32; 3],
    /// the free hand's target and the gun's pose (no give in them) at the last step: the sweep's start
    was_fq: [f32; 4],
    was_fp: [f32; 3],
    was_gq: [f32; 4],
    was_gp: [f32; 3],
    /// the step it was last solved in
    step: u64,
    /// the hand was in the gun when the two first met (the gun taken into a hand right by the other): it goes through
    /// until it is out of it, not thrown out of it at once
    through: bool,
}
static mut GIVE: Option<Give> = None;
/// The physics step's count (before_simulate).
static mut STEP: u64 = 0;
/// Each hand's target as its step sent it before any give, and that step's count: the gun's pose is its holding hand's
/// target with the held frame.
static mut TARGET: [(u64, [f32; 4], [f32; 3]); 2] = [(0, [0.0, 0.0, 0.0, 1.0], [0.0; 3]); 2];
/// How fast the give eases away, s (a hand off the gun is back on its target in about three times this). Eased away
/// within the sweep, a little each part of it: eased at once at 0.05 s, a 60 Hz step took the pushed hand 25 mm back
/// into the gun, deeper than its spheres are wide, and it fell through.
const GIVE_EASE: f32 = 0.12;
/// The most the hand and the gun are moved apart in one try, m; and how much of each axis the solve takes on its own
/// (a damped least squares): two spheres in the gun from nearly opposite sides left the move along their wedge free,
/// and it came out ten times their depth (a hand thrown 125 mm).
const APART_MOST: f32 = 0.015;
const DAMP: f32 = 0.3;
/// The free hand's share of an overlap; the gun (its holding hand) gives way by the rest -- two hands alike.
const HAND_SHARE: f32 = 0.5;
/// The most the gun is put off its holding hand's target, m; past it the free hand gives way by all of it.
const GUN_MOST: f32 = 0.05;
/// The most the free hand is put off its target, m; past it the two go into each other (the player's hands pressed
/// together through the gun).
const HAND_MOST: f32 = 0.2;
/// The gun the fingers of the other hand meet this step (fingers.rs, the worker): its shape, turn and place.
static FINGER_GUN: Mutex<Option<(Arc<Compound>, [f32; 4], [f32; 3], usize)>> = Mutex::new(None);

/// A sphere of the hand no nearer to the gun's surface than this counts as off it, m.
const SKIN: f32 = 0.0005;
/// The sweep's step: smaller than the smallest of the hand's spheres, so none passes a thin part of the gun between two
/// tries, m.
const SUBSTEP: f32 = 0.004;

/// The gun's pose for this step: where its hand's body is, plus the step the hand's tracking takes it.
struct GunAt {
    q: [f32; 4],
    iq: [f32; 4],
    p: [f32; 3],
}
/// Emit spheres along a capsule segment from `a` to `e` with radius `r` in the hand body's frame.
fn segment_spheres(a: &[f32; 3], e: &[f32; 3], r: f32, out: &mut Vec<([f32; 3], f32)>) {
    let r = r.max(0.003);
    let d = sub(e, a);
    let l = len(&d);
    let m = ((l / r).ceil() as usize).clamp(1, 6);
    for i in 0..=m {
        let t = i as f32 / m as f32;
        out.push(([a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t], r));
    }
}

/// The hand's spheres in the body's frame: palm box and forearm capsules from `body_shapes`, plus the fingers from
/// `FINGER_HANDS` in their un-bent animated pose (before `fingers.rs` bends them away from the gun). Reading the
/// `BENDS`-bent `finger_shape` capsules caused a feedback collapse when pressing a seated magazine: `fingers.rs` bent
/// the fingers off the baseplate -> `keep_off` saw zero overlap and decayed `v.hand`/`v.gun` from 18 mm to 2 mm ->
/// both hands slammed back together and drove the fingers 20 mm into the magazine.
unsafe fn rigid_spheres(side: usize) -> usize {
    let list = &mut *core::ptr::addr_of_mut!(SPHERES);
    let finger = &mut *core::ptr::addr_of_mut!(FINGER);
    let part = &mut *core::ptr::addr_of_mut!(PART);
    list.clear();
    finger.clear();
    part.clear();
    let Some(shapes) = body_shapes(side) else { return 0 };
    let now = tick_ms();
    let palm_only = super::body::palm_only_preview(side);
    let unbent = if !palm_only && super::settings::current().finger_shapes != 0 {
        super::fingers::FINGER_HANDS[side].read().filter(|h| now.wrapping_sub(h.at) < 200)
    } else {
        None
    };
    for sh in &shapes.s[..shapes.n.min(shapes.s.len())] {
        if sh.part == 0 || sh.part == 2 || (!palm_only && sh.part == 1 && unbent.is_none()) {
            spheres(&sh.geometry, &sh.local, list);
            finger.resize(list.len(), sh.part == 1);
            part.resize(list.len(), sh.part);
        }
    }
    if let Some(h) = unbent {
        for (f, c) in h.f.iter().enumerate() {
            let mut j_ = [[0.0f32; 3]; 4];
            let mut fq = [[0.0f32, 0.0, 0.0, 1.0]; 3];
            let mut pq = [c.base[0], c.base[1], c.base[2], c.base[3]];
            let mut pp = [c.base[4], c.base[5], c.base[6]];
            let mut last = [0.0f32, 0.0, 0.0, 1.0];
            for j in 0..3 {
                let lq = [c.local[j][0], c.local[j][1], c.local[j][2], c.local[j][3]];
                let (nq, np) = compose(&pq, &pp, &lq, &[c.local[j][4], c.local[j][5], c.local[j][6]]);
                pq = nq;
                pp = np;
                j_[j] = np;
                last = nq;
                fq[j] = nq;
            }
            let tip = qrot(&last, &c.tip);
            for k in 0..3 {
                j_[3][k] = pp[k] + tip[k];
            }
            for j in 0..3 {
                if (f == 4 && j == 0) || c.radius[j] <= 0.0 {
                    continue;
                }
                let o = qrot(&fq[j], &c.offset[j]);
                let a = [j_[j][0] + o[0], j_[j][1] + o[1], j_[j][2] + o[2]];
                let e = [j_[j + 1][0] + o[0], j_[j + 1][1] + o[1], j_[j + 1][2] + o[2]];
                segment_spheres(&a, &e, c.radius[j] - 0.0005, list);
                finger.resize(list.len(), true);
                part.resize(list.len(), 1);
            }
        }
    }
    let skip = &mut *core::ptr::addr_of_mut!(SKIP);
    skip.clear();
    skip.resize(list.len(), false);
    list.len()
}
/// Shallow penetration margin (m) inside a closed part surface that is still resolved outward along the face
/// just crossed rather than abandoned. Less than half the thickness of a pistol magazine (26 mm) or slide,
/// while preventing an 8 mm finger sphere from dropping through when pushed past d = 0 on a substep.
const SHALLOW_IN: f32 = -0.006;

/// Whether a finger sphere at distance `d` from the surface is already deeply embedded inside the mesh
/// (center buried past `SHALLOW_IN`) and should be left to the finger solver rather than pushing the wrist.
/// Shallow contact and slight inside dips (`d >= SHALLOW_IN`, e.g. fingertips pressing a newly seated magazine
/// baseplate) MUST NOT be skipped, or the fingers lose resistance and pass straight through the gun.
fn finger_embedded(d: f32) -> bool {
    d < SHALLOW_IN
}
/// Whether a new meeting starts with the palm/forearm genuinely buried inside the gun (suppressing push until clear).
const THROUGH_DEPTH: f32 = -0.015;
unsafe fn deepest_core(h: &Held, g: &GunAt, q: &[f32; 4], p: &[f32; 3], reach: f32) -> Option<(f32, [f32; 3])> {
    let list = &*core::ptr::addr_of!(SPHERES);
    let finger = &*core::ptr::addr_of!(FINGER);
    let mut best: Option<(f32, [f32; 3])> = None;
    for (i, &(c, r)) in list.iter().enumerate() {
        if finger.get(i).copied().unwrap_or(false) {
            continue;
        }
        let (_, w) = compose(q, p, &[0.0, 0.0, 0.0, 1.0], &c);
        let l = qrot(&g.iq, &sub(&w, &g.p));
        if len(&l) > h.reach + r + reach {
            continue;
        }
        if let Some((_, n, d)) = h.shape.nearest(l, r + reach) {
            let gap = d - r;
            if best.is_none_or(|b| gap < b.0) {
                best = Some((gap, qrot(&g.q, &n)));
            }
        }
    }
    best
}

fn nlerp(a: &[f32; 4], b: &[f32; 4], t: f32) -> [f32; 4] {
    let s = if a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3] < 0.0 { -1.0 } else { 1.0 };
    let q = [0, 1, 2, 3].map(|k| a[k] * (1.0 - t) + b[k] * s * t);
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-9);
    q.map(|v| v / l)
}
fn turn_between(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    2.0 * (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs().min(1.0).acos()
}
fn lerp3(a: &[f32; 3], b: &[f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn add3(a: &[f32; 3], b: &[f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// A physics step begins (before_simulate).
pub fn begin_step() {
    // SAFETY: the physics thread's own.
    unsafe { STEP = STEP.wrapping_add(1) };
}
/// The hand `side`'s target as this step sends it, before any give (step.rs): the gun's pose is its holding hand's.
pub fn note_target(side: usize, to: &PxTransform) {
    // SAFETY: the physics thread's own.
    unsafe { TARGET[side] = (STEP, to.q, to.p) };
}

/// HOW THE HAND AT `p` TURNED `q` COMES OUT OF THE GUN: the one move that takes all of its spheres in the gun out best
/// (least squares over each sphere's depth along the gun's surface normal at it), and how many are in. Taken one sphere
/// at a time, the deepest first, a hand with spheres on two sides of the gun (the palm before the muzzle, the forearm
/// along the slide) was thrown from one side to the other every try and shook.
unsafe fn way_out(h: &Held, g: &GunAt, q: &[f32; 4], p: &[f32; 3]) -> Option<([f32; 3], u32, u32)> {
    let list = &*core::ptr::addr_of!(SPHERES);
    let skip = &*core::ptr::addr_of!(SKIP);
    let finger = &*core::ptr::addr_of!(FINGER);
    let mut n_finger = 0u32;
    // A = sum of n n^T, b = sum of n * depth
    let mut a = [[0.0f32; 3]; 3];
    let mut b = [0.0f32; 3];
    let mut n_in = 0u32;
    for (i, &(c, r)) in list.iter().enumerate() {
        if skip.get(i).copied().unwrap_or(false) {
            continue;
        }
        let (_, w) = compose(q, p, &[0.0, 0.0, 0.0, 1.0], &c);
        let l = qrot(&g.iq, &sub(&w, &g.p));
        if len(&l) > h.reach + r + SKIN {
            continue;
        }
        if let Some((_, n, d)) = h.shape.nearest(l, (r + SKIN).max(-SHALLOW_IN + 0.001)) {
            // A sphere whose centre is deeply inside the gun (past SHALLOW_IN) is left out because its nearest face
            // can flip to the far side; shallowly inside spheres still have an unambiguous outward normal back to the
            // face they crossed and must be pushed back out instead of dropping straight through the gun.
            let depth = r - d;
            if d < SHALLOW_IN || depth <= 0.0 {
                continue;
            }
            let n = qrot(&g.q, &n);
            for x in 0..3 {
                for y in 0..3 {
                    a[x][y] += n[x] * n[y];
                }
                b[x] += n[x] * (depth + SKIN);
            }
            n_in += 1;
            n_finger += u32::from(finger.get(i).copied().unwrap_or(false));
            if let Some(&k) = (&*core::ptr::addr_of!(PART)).get(i) {
                PART_IN[usize::from(k.min(2))] += 1;
            }
        }
    }
    if n_in == 0 {
        return None;
    }
    // some of each axis, so a way the spheres hardly push along is not taken far (and the solve is never singular)
    for (x, row) in a.iter_mut().enumerate() {
        row[x] += DAMP;
    }
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0]) + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    if det.abs() < 1e-12 {
        return None;
    }
    let col = |m: &[[f32; 3]; 3], k: usize| {
        let mut m = *m;
        for x in 0..3 {
            m[x][k] = b[x];
        }
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let mut x = [col(&a, 0) / det, col(&a, 1) / det, col(&a, 2) / det];
    let l = len(&x);
    if l > APART_MOST {
        x = x.map(|v| v * APART_MOST / l);
    }
    Some((x, n_in, n_finger))
}

/// THE FREE HAND AGAINST THE GUN THE OTHER HAND HOLDS (physics thread, before the body is steered): the two met as two
/// hands alike. Their give (GIVE) eases away; then the free hand's target and the gun's (its holding hand's target with
/// the held frame) are taken from where they were the last step to where they are now, in steps no longer than
/// SUBSTEP of the one against the other (nothing of the hand passes a thin part of the gun between two), and wherever
/// the hand's rigid spheres are in the gun the overlap is taken out whole along the gun's surface normal: HAND_SHARE of
/// it the hand's, the rest the gun's (no more than GUN_MOST, the hand takes what is past it). The hand is sent to its
/// target with its give (`to`); the holding hand's step adds the gun's (`holder_push`). In contact the overlap is out
/// every step whatever the ease, so the two stay on each other's surface and slide on it toward their targets.
pub unsafe fn keep_off(side: usize, body_now: &PxTransform, to: &mut PxTransform, gun_step: &[f32; 3], dt: f32) {
    let g = match HELD.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(h) = g.as_ref().filter(|h| h.holder != side && tick_ms().wrapping_sub(h.at) < 1500 && !actor[h.holder].is_null()) else {
        return;
    };
    // the gun's pose this step: its holding hand's target (this step's, or the last step's moved on by that hand's
    // tracking when it is stepped after this one) -- its body when that hand sent none
    let hb = global_pose(actor[h.holder]);
    let (tstep, tq, tp) = TARGET[h.holder];
    let moved = [tp[0] + gun_step[0], tp[1] + gun_step[1], tp[2] + gun_step[2]];
    let (hq, hp) = if tstep == STEP {
        (tq, tp)
    } else if tstep.wrapping_add(1) == STEP {
        (tq, moved)
    } else {
        (hb.q, [hb.p[0] + gun_step[0], hb.p[1] + gun_step[1], hb.p[2] + gun_step[2]])
    };
    let gq = qmul(&hq, &h.q);
    let r0 = qrot(&hq, &h.p);
    let gp = [hp[0] + r0[0], hp[1] + r0[1], hp[2] + r0[2]];
    let (fq, fp) = (to.q, to.p);
    let give = &mut *core::ptr::addr_of_mut!(GIVE);
    // a new meeting: another hand, another holder, or none solved for a while (the gun's give kept for the same holder)
    let new_meet = give.as_ref().is_none_or(|v| v.side != side || v.holder != h.holder || STEP.wrapping_sub(v.step) > 30);
    if new_meet {
        let gun = give.as_ref().filter(|v| v.holder == h.holder).map_or([0.0; 3], |v| v.gun);
        *give = Some(Give { side, holder: h.holder, hand: [0.0; 3], gun, was_fq: fq, was_fp: fp, was_gq: gq, was_gp: gp, step: STEP, through: false });
    }
    let Some(v) = give.as_mut() else { return };
    let keep = (-dt.max(0.0) / GIVE_EASE).exp();
    let (was_fq, was_fp, was_gq, was_gp) = (v.was_fq, v.was_fp, v.was_gq, v.was_gp);
    (v.was_fq, v.was_fp, v.was_gq, v.was_gp, v.step) = (fq, fp, gq, gp, STEP);
    let far = len(&sub(&body_now.p, &gp)).min(len(&sub(&fp, &gp))) > h.reach + 0.45;
    if far || rigid_spheres(side) == 0 {
        v.through = false;
        for k in 0..3 {
            v.hand[k] *= keep;
            v.gun[k] *= keep;
        }
        to.p = add3(&fp, &v.hand);
        return;
    }
    let gun_now = GunAt { q: gq, iq: qconj(&gq), p: add3(&gp, &v.gun) };
    let p_now = add3(&fp, &v.hand);
    // the fingers already in the gun where the hand WAS (the sweep's start) are left to the fingers' solve (they bend
    // out of it); the rest of them stop the hand as the palm does -- a finger poked at it pushes. Asked where the hand is
    // sent instead, a finger the step itself took into the gun counted as in it already, and no finger ever pushed
    {
        let list = &*core::ptr::addr_of!(SPHERES);
        let finger = &*core::ptr::addr_of!(FINGER);
        let skip = &mut *core::ptr::addr_of_mut!(SKIP);
        let gun_was = GunAt { q: was_gq, iq: qconj(&was_gq), p: add3(&was_gp, &v.gun) };
        let p_was = add3(&was_fp, &v.hand);
        for (i, &(c, r)) in list.iter().enumerate() {
            if finger.get(i).copied().unwrap_or(false) {
                let (_, w) = compose(&was_fq, &p_was, &[0.0, 0.0, 0.0, 1.0], &c);
                let l = qrot(&gun_was.iq, &sub(&w, &gun_was.p));
                skip[i] = h.shape.nearest(l, (r + SKIN).max(-SHALLOW_IN + 0.001)).is_some_and(|(_, _, d)| finger_embedded(d));
            }
        }
    }
    let inside = deepest_core(h, &gun_now, &fq, &p_now, SKIN).filter(|d| d.0 < 0.0);
    if new_meet && inside.is_some_and(|d| d.0 < THROUGH_DEPTH) {
        v.through = true;
    }
    if v.through {
        if inside.is_none() {
            v.through = false;
        }
        for k in 0..3 {
            v.hand[k] *= keep;
            v.gun[k] *= keep;
        }
        to.p = add3(&fp, &v.hand);
        return;
    }
    // the sweep: the hand's way against the gun this step, in the gun's frame (its turn and the gun's swinging it)
    let lp = qrot(&qconj(&was_gq), &sub(&add3(&was_fp, &v.hand), &add3(&was_gp, &v.gun)));
    let ln = qrot(&gun_now.iq, &sub(&p_now, &gun_now.p));
    let way = len(&sub(&ln, &lp)) + 0.12 * turn_between(&was_fq, &fq) + (len(&ln) + 0.05) * turn_between(&was_gq, &gq) + (1.0 - keep) * (len(&v.hand) + len(&v.gun));
    let n_sub = ((way / SUBSTEP).ceil() as usize).clamp(1, 12);
    let keep_sub = keep.powf(1.0 / n_sub as f32);
    let mut met = 0u32;
    let mut met_fingers = 0u32;
    PART_IN = [0; 3];
    let mut apart = 0.0f32;
    for i in 1..=n_sub {
        let t = i as f32 / n_sub as f32;
        let q = nlerp(&was_fq, &fq, t);
        let gqt = nlerp(&was_gq, &gq, t);
        let (base_f, base_g) = (lerp3(&was_fp, &fp, t), lerp3(&was_gp, &gp, t));
        for k in 0..3 {
            v.hand[k] *= keep_sub;
            v.gun[k] *= keep_sub;
        }
        for _ in 0..6 {
            let gun = GunAt { q: gqt, iq: qconj(&gqt), p: add3(&base_g, &v.gun) };
            match way_out(h, &gun, &q, &add3(&base_f, &v.hand)) {
                Some((x, n_in, n_f)) => {
                    let push = len(&x);
                    if push < 1e-5 {
                        break;
                    }
                    for k in 0..3 {
                        v.hand[k] += x[k] * HAND_SHARE;
                        v.gun[k] -= x[k] * (1.0 - HAND_SHARE);
                    }
                    // the gun no farther than GUN_MOST: the rest of its way is the hand's
                    let lg = len(&v.gun);
                    if lg > GUN_MOST {
                        let e = 1.0 - GUN_MOST / lg;
                        for k in 0..3 {
                            let x = v.gun[k] * e;
                            v.gun[k] -= x;
                            v.hand[k] -= x;
                        }
                    }
                    let lh = len(&v.hand);
                    if lh > HAND_MOST {
                        for k in 0..3 {
                            v.hand[k] *= HAND_MOST / lh;
                        }
                    }
                    met += n_in;
                    met_fingers += n_f;
                    apart += push;
                }
                None => break,
            }
        }
    }
    to.p = add3(&fp, &v.hand);
    let now = tick_ms();
    if cvr_host::log::verbose() && met > 0 {
        // EVERY STEP IN CONTACT (a diagnostic): the give in the gun's frame, the parts in it, and the body against where
        // it is sent (its place and its turn)
        let gh = qrot(&gun_now.iq, &v.hand);
        let d = (body_now.q[0] * to.q[0] + body_now.q[1] * to.q[1] + body_now.q[2] * to.q[2] + body_now.q[3] * to.q[3]).abs().min(1.0);
        cvr_host::vlog!(
            "[physhands] give {} t {} hand ({:.1} {:.1} {:.1}) gun {:.1} mm; in palm {} finger {} forearm {}; body {:.1} mm {:.1} deg off its target\n",
            side,
            now,
            1000.0 * gh[0],
            1000.0 * gh[1],
            1000.0 * gh[2],
            1000.0 * len(&v.gun),
            PART_IN[0],
            PART_IN[1],
            PART_IN[2],
            1000.0 * len(&sub(&body_now.p, &to.p)),
            (2.0 * d.acos()).to_degrees()
        );
    }
    if cvr_host::log::verbose() && met > 0 && now.wrapping_sub(SAID_AT[side]) >= 100 {
        SAID_AT[side] = now;
        cvr_host::vlog!(
            "[physhands] gun: the {} hand's spheres in it {} ({} of fingers) in {} steps, pushed apart {:.1} mm; the hand {:.1} mm off its target, the gun {:.1} mm off its own\n",
            if side == 1 { "right" } else { "left" },
            met,
            met_fingers,
            n_sub,
            1000.0 * apart,
            1000.0 * len(&v.hand),
            1000.0 * len(&v.gun)
        );
    }
}

/// Clear any accumulated hand/gun separation (`GIVE`) while two-hand grip is active, and mark `through = true`
/// so stale `holder_push` never shoves the rifle hand off tracking and releasing the forend glides out cleanly
/// without an explosive separation impulse. Physics thread.
pub fn clear_give_for_two_hand() {
    // SAFETY: the physics thread's own.
    unsafe {
        if let Some(v) = (&mut *core::ptr::addr_of_mut!(GIVE)).as_mut() {
            v.hand = [0.0; 3];
            v.gun = [0.0; 3];
            v.through = true;
            v.step = STEP;
        }
    }
}

/// The gun's give (keep_off): the holding hand `side`'s body is sent that much off its target. Eased away here when the
/// free hand was not solved this step or the last (placed by the script, gone). Physics thread.
pub fn holder_push(side: usize, dt: f32) -> Option<[f32; 3]> {
    // SAFETY: the physics thread's own.
    unsafe {
        let give = &mut *core::ptr::addr_of_mut!(GIVE);
        let v = give.as_mut().filter(|v| v.holder == side)?;
        if STEP.wrapping_sub(v.step) > 1 {
            let keep = (-dt.max(0.0) / GIVE_EASE).exp();
            for k in 0..3 {
                v.gun[k] *= keep;
            }
        }
        Some(v.gun)
    }
}
/// The gun the hand `side`'s fingers meet this step (the worker, fingers.rs): the shape, its turn and place in the scene
/// as the holding hand's body has it after the step (`holder_pose`, the step's own), None for the holding hand itself,
/// for a hand the script poses (on the slide, on the magazine) and with no gun held.
pub fn finger_gun(side: usize, holder_pose: impl Fn(usize) -> Option<([f32; 4], [f32; 3])>) -> Option<(Arc<Compound>, [f32; 4], [f32; 3])> {
    let g = HELD.try_lock().ok()?;
    let h = g.as_ref().filter(|h| h.holder != side && tick_ms().wrapping_sub(h.at) < 1500)?;
    // SAFETY: a flag read; the script side writes it whole.
    if unsafe { super::body::placed_by_script(side) || super::body::palm_only_preview(side) } {
        return None;
    }
    let (hq, hp) = holder_pose(h.holder)?;
    let r = qrot(&hq, &h.p);
    Some((h.shape.clone(), qmul(&hq, &h.q), [hp[0] + r[0], hp[1] + r[1], hp[2] + r[2]]))
}
/// The gun the fingers being solved now meet (set by the worker per hand, read by fingers.rs segments).
pub fn set_finger_gun(g: Option<(Arc<Compound>, [f32; 4], [f32; 3], usize)>) {
    *FINGER_GUN.lock().unwrap_or_else(|p| p.into_inner()) = g;
}
/// How deep a finger segment's capsule (from `a` to `b`, `r` wide, the scene's) is in the gun the fingers being solved
/// meet, m (0 when it is not): three points along it asked for the surface's distance.
pub fn finger_depth(a: &[f32; 3], b: &[f32; 3], r: f32) -> f32 {
    let g = match FINGER_GUN.try_lock() {
        Ok(g) => g,
        Err(_) => return 0.0,
    };
    let Some((shape, q, p, _)) = g.as_ref() else { return 0.0 };
    let iq = qconj(q);
    let mut deep = 0.0f32;
    // Search past `r` so a finger pushed > r inside a magazine or grip still reads a positive depth
    // instead of returning None (0.0) and snapping straight back through the gun.
    let within = r.max(0.025);
    for t in [0.0f32, 0.5, 1.0] {
        let w = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
        let l = qrot(&iq, &sub(&w, p));
        if let Some((_, _, d)) = shape.nearest(l, within) {
            if d < r {
                deep = deep.max(r - d);
            }
        }
    }
    deep
}

#[cfg(test)]
mod tests {
    use super::*;
    use cvr_physhands::part_shape::Library;

    fn make_box_compound(lo: [f32; 3], hi: [f32; 3]) -> Arc<Compound> {
        let verts: [[f32; 3]; 8] = [
            [lo[0], lo[1], lo[2]],
            [hi[0], lo[1], lo[2]],
            [hi[0], hi[1], lo[2]],
            [lo[0], hi[1], lo[2]],
            [lo[0], lo[1], hi[2]],
            [hi[0], lo[1], hi[2]],
            [hi[0], hi[1], hi[2]],
            [lo[0], hi[1], hi[2]],
        ];
        // Outward-facing triangles (CCW from outside)
        let tris: [[u16; 3]; 12] = [
            [0, 2, 1], [0, 3, 2], // -Z bottom
            [4, 5, 6], [4, 6, 7], // +Z top
            [0, 1, 5], [0, 5, 4], // -Y front
            [2, 3, 7], [2, 7, 6], // +Y back
            [0, 4, 7], [0, 7, 3], // -X left
            [1, 2, 6], [1, 6, 5], // +X right
        ];
        let step = [0, 1, 2].map(|k| (hi[k] - lo[k]) / 65535.0);
        let mut part = Vec::new();
        for v in lo { part.extend_from_slice(&v.to_le_bytes()); }
        for v in step { part.extend_from_slice(&v.to_le_bytes()); }
        let vol = (hi[0] - lo[0]) * (hi[1] - lo[1]) * (hi[2] - lo[2]);
        part.extend_from_slice(&vol.to_le_bytes());
        for k in 0..3 { part.extend_from_slice(&(0.5 * (lo[k] + hi[k])).to_le_bytes()); }
        for _ in 0..6 { part.extend_from_slice(&0.001f32.to_le_bytes()); }
        for _ in 0..26 {
            for k in 0..3 { part.extend_from_slice(&(0.5 * (lo[k] + hi[k])).to_le_bytes()); }
        }
        part.extend_from_slice(&(verts.len() as u16).to_le_bytes());
        part.extend_from_slice(&(tris.len() as u16).to_le_bytes());
        for v in verts {
            for k in 0..3 {
                let q = ((v[k] - lo[k]) / step[k]).round() as u16;
                part.extend_from_slice(&q.to_le_bytes());
            }
        }
        for t in tris {
            for i in t { part.extend_from_slice(&i.to_le_bytes()); }
        }
        let mut lib = Vec::new();
        lib.extend_from_slice(b"CVRW");
        lib.extend_from_slice(&1u32.to_le_bytes());
        lib.extend_from_slice(&1u32.to_le_bytes());
        let off = (12 + 16) as u32;
        lib.extend_from_slice(&42u64.to_le_bytes());
        lib.extend_from_slice(&off.to_le_bytes());
        lib.extend_from_slice(&(part.len() as u32).to_le_bytes());
        lib.extend_from_slice(&part);
        let p = Library::new(lib).unwrap().part(42).unwrap();
        Arc::new(Compound { parts: vec![(p, [0.0; 3], [0.0, 0.0, 0.0, 1.0])] })
    }

    #[test]
    fn finger_surface_contact_is_not_treated_as_embedded() {
        // Shallow contact and small inside dips on a seated magazine baseplate must still resist penetration.
        assert!(!finger_embedded(0.009));
        assert!(!finger_embedded(0.002));
        assert!(!finger_embedded(0.0));
        assert!(!finger_embedded(-0.005));
        // Only a sphere whose center is buried deeper than SHALLOW_IN skips solid collision.
        assert!(finger_embedded(-0.007));
        assert!(finger_embedded(-0.015));
    }

    #[test]
    fn finger_depth_detects_deep_penetration_inside_magazine_box() {
        let mag = make_box_compound([-0.013, -0.024, -0.120], [0.013, 0.024, 0.0]);
        set_finger_gun(Some((mag, [0.0, 0.0, 0.0, 1.0], [0.0; 3], 1)));
        // 12 mm above the bottom face (-0.120 + 0.012 = -0.108): previously returned 0.0 because > r (8 mm)!
        let d_in = finger_depth(&[0.0, 0.0, -0.108], &[0.0, 0.0, -0.100], 0.008);
        assert!(d_in > 0.019, "expected >19 mm depth inside mag box, got {:.4}", d_in);
        // 20 mm below the bottom face (-0.140): clearly outside, must return 0.0
        let d_out = finger_depth(&[0.0, 0.0, -0.140], &[0.0, 0.0, -0.150], 0.008);
        assert_eq!(d_out, 0.0);
        set_finger_gun(None);
    }
}
