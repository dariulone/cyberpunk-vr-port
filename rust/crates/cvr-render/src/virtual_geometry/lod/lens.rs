//! How far a surface may be moved before an eye can tell: the bound every level is chosen by.
//!
//! A point at depth w and at the tangents t from the view's axis moves on the screen by at most f * sqrt(1 + |t|^2) / w
//! pixels for each metre it moves: that is the largest singular value of the projection's derivative there. (Its distance
//! alone says less: at the view's corner a point is nearer in depth than it is away, and seen at an angle.) The bound is
//! taken over the whole body, over both eyes, and over every pose the head may be in before the held camera follows it.

use super::{Eye, UNITS};

/// The head may move this far, and an axis of an eye turn away by this much (the chord, 2 degrees), before the held
/// camera follows: a head held still changes no level. What it may be off by is in the bound, so that what has to become
/// finer does so at once.
pub const HOLD_METRES: f32 = 0.08;
pub const HOLD_TURN: f32 = 0.035;
/// Extra tangent margin so TAA/DLSS subpixel projection jitter does not invalidate a held lens.
pub const HOLD_SIDE: f32 = 0.02;
/// Nearer than this in depth nothing is bounded: the near plane may cut it.
const NEAREST: f32 = 0.02;

/// The held camera, for both eyes.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Lens {
    /// Right, up and ahead, of unit length.
    pub axes: [[f32; 3]; 3],
    /// The tangents of the view's sides: the farther of left and right, of up and down, of either eye.
    pub side: [f32; 2],
    /// Metres an eye may be away from the held camera.
    pub slack: f32,
    /// How far an eye's axes may be from the held ones, as a chord: metres off for every metre of distance.
    pub turn: f32,
    /// World error allowed for every metre of depth, straight ahead.
    pub per_metre: f32,
}
/// What a body takes up, seen from the held camera.
#[derive(Clone, Copy)]
pub struct Extent {
    /// Its least depth, its farthest reach to either side, and its farthest distance.
    pub depth: f32,
    pub across: [f32; 2],
    pub far: f32,
}
impl Extent {
    pub const NONE: Extent = Extent { depth: f32::MAX, across: [0.0; 2], far: 0.0 };
    #[inline]
    pub fn add(&mut self, o: Extent) {
        self.depth = self.depth.min(o.depth);
        self.across = [self.across[0].max(o.across[0]), self.across[1].max(o.across[1])];
        self.far = self.far.max(o.far);
    }
}
fn dot(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
impl Lens {
    /// Nothing is known: nothing is allowed, and it covers no eyes.
    pub const NONE: Lens = Lens { axes: [[0.0; 3]; 3], side: [0.0; 2], slack: 0.0, turn: 0.0, per_metre: 0.0 };
    /// A body around `to` (from the held camera) that reaches `reach` along an axis, `radius` in any direction.
    #[inline]
    pub fn extent(&self, to: &[f32; 3], radius: f32, reach: impl Fn(&[f32; 3]) -> f32) -> Extent {
        let [right, up, ahead] = &self.axes;
        Extent {
            depth: dot(ahead, to) - reach(ahead),
            across: [dot(right, to).abs() + reach(right), dot(up, to).abs() + reach(up)],
            far: dot(to, to).sqrt() + radius,
        }
    }
    /// The metres any point of the body may move without moving more than the frame's pixels on either eye's picture; 0
    /// where nothing can be said. `loose`: metres it may be outside the extent.
    ///
    /// Points outside the view are nobody's: the tangents end at its sides.
    #[inline]
    pub fn allowed(&self, e: &Extent, loose: f32) -> f32 {
        let off = (e.far + self.slack) * self.turn + self.slack + loose;
        let depth = e.depth - off;
        if !(depth > NEAREST) {
            return 0.0;
        }
        // the way from the old place to the new one is inside too
        let depth_new = depth / (1.0 + self.per_metre);
        let moved = depth - depth_new;
        let depth = depth_new;
        let t = [((e.across[0] + off + moved) / depth).min(self.side[0]), ((e.across[1] + off + moved) / depth).min(self.side[1])];
        self.per_metre * depth / (1.0 + t[0] * t[0] + t[1] * t[1]).sqrt()
    }
    /// Whether what is held still covers both eyes.
    pub fn covers(&self, at: &[i32; 3], eyes: &[Eye; 2]) -> bool {
        self.slack > 0.0 && eyes.iter().all(|e| e.away(at) <= self.slack && self.turned(e) <= self.turn && e.side[0] <= self.side[0] && e.side[1] <= self.side[1])
    }
    fn turned(&self, e: &Eye) -> f32 {
        let chord = |a: &[f32; 3], b: &[f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        (0..3).map(|i| chord(&self.axes[i], &e.axes[i])).fold(0.0, f32::max)
    }
    /// Between the eyes, with room for both and for the head's next movements.
    pub fn between(at: &[i32; 3], eyes: &[Eye; 2]) -> Option<Lens> {
        let unit = |v: [f32; 3]| {
            let n = dot(&v, &v).sqrt();
            (n > 0.5).then(|| v.map(|c| c / n))
        };
        let sum = |i: usize| -> [f32; 3] { core::array::from_fn(|k| eyes[0].axes[i][k] + eyes[1].axes[i][k]) };
        let without = |v: [f32; 3], a: &[f32; 3]| -> [f32; 3] { core::array::from_fn(|k| v[k] - dot(&v, a) * a[k]) };
        let ahead = unit(sum(2))?;
        let right = unit(without(sum(0), &ahead))?;
        let up = unit(without(without(sum(1), &ahead), &right))?;
        let mut lens = Lens { axes: [right, up, ahead], ..Default::default() };
        lens.slack = eyes.iter().map(|e| e.away(at)).fold(0.0, f32::max) + HOLD_METRES;
        lens.turn = eyes.iter().map(|e| lens.turned(e)).fold(0.0, f32::max) + HOLD_TURN;
        lens.side = [0, 1].map(|i| eyes[0].side[i].max(eyes[1].side[i]) + HOLD_SIDE);
        (lens.slack < 1.0 && lens.turn < 0.7).then_some(lens)
    }
}
impl Eye {
    /// Its axes, its sides' tangents and the pixels a metre covers at a metre, out of its matrices (row vectors):
    /// whatever part of a side's row is along the view's axis only shifts the picture.
    pub fn of(at: [i32; 3], view: [f32; 16], projection: [f32; 16], size: [u32; 2]) -> Option<Eye> {
        if view.iter().chain(&projection).any(|v| !v.is_finite()) || size.iter().any(|&s| s == 0 || s > 1 << 15) {
            return None;
        }
        let row = |column: usize| -> [f32; 3] { core::array::from_fn(|r| (0..3).map(|k| view[r * 4 + k] * projection[k * 4 + column]).sum()) };
        let (x, y, w) = (row(0), row(1), row(3));
        let n = dot(&w, &w).sqrt();
        // a perspective one, whose rays all meet in the eye
        if !(n > 1e-6) || [projection[12], projection[13], projection[15]].iter().any(|v| v.abs() > 1e-4 * n) {
            return None;
        }
        let ahead = w.map(|c| c / n);
        let part = |v: [f32; 3]| {
            let shift = dot(&v, &ahead);
            let across: [f32; 3] = core::array::from_fn(|k| v[k] - shift * ahead[k]);
            (across, dot(&across, &across).sqrt(), shift / n)
        };
        let ((x, x_length, x_shift), (y, y_length, y_shift)) = (part(x), part(y));
        let (x_scale, y_scale) = (x_length / n, y_length / n);
        // (the bound is for sides at a right angle)
        if !(x_scale > 1e-3 && y_scale > 1e-3) || dot(&x, &y).abs() > 1e-3 * x_length * y_length {
            return None;
        }
        Some(Eye {
            at,
            view,
            projection,
            axes: [x.map(|c| c / x_length), y.map(|c| c / y_length), ahead],
            side: [(1.0 + x_shift.abs()) / x_scale, (1.0 + y_shift.abs()) / y_scale],
            focal: (x_scale * size[0] as f32).max(y_scale * size[1] as f32) * 0.5,
        })
        .filter(|e| e.focal.is_finite() && e.focal > 1.0)
    }
    /// Metres from a place.
    fn away(&self, at: &[i32; 3]) -> f32 {
        let d = |a: usize| (i64::from(self.at[a]) - i64::from(at[a])) as f64 / UNITS;
        (d(0) * d(0) + d(1) * d(1) + d(2) * d(2)).sqrt() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn by the angles about z, x and y, as rows of a view matrix with x right, y up, z ahead (the world's y).
    fn view(yaw: f64, pitch: f64, roll: f64) -> [f32; 16] {
        let (sy, cy, sp, cp, sr, cr) = (yaw.sin(), yaw.cos(), pitch.sin(), pitch.cos(), roll.sin(), roll.cos());
        let ahead = [-sy * cp, cy * cp, sp];
        let (right, up) = ([cy, sy, 0.0], [sy * sp, -cy * sp, cp]);
        let (r, u): ([f64; 3], [f64; 3]) = (core::array::from_fn(|k| cr * right[k] + sr * up[k]), core::array::from_fn(|k| cr * up[k] - sr * right[k]));
        let mut m = [0.0f32; 16];
        for k in 0..3 {
            m[k * 4] = r[k] as f32;
            m[k * 4 + 1] = u[k] as f32;
            m[k * 4 + 2] = ahead[k] as f32;
        }
        m[15] = 1.0;
        m
    }
    /// Reversed depth, tangents of the four sides.
    fn projection(left: f64, right: f64, down: f64, up: f64) -> [f32; 16] {
        let mut m = [0.0f32; 16];
        m[0] = (2.0 / (left + right)) as f32;
        m[5] = (2.0 / (up + down)) as f32;
        m[8] = ((left - right) / (left + right)) as f32;
        m[9] = ((down - up) / (up + down)) as f32;
        m[11] = 1.0;
        m[14] = 0.05;
        m
    }
    fn pixel(e: &Eye, size: [u32; 2], p: &[f64; 3]) -> Option<[f64; 2]> {
        let at: [f64; 3] = core::array::from_fn(|k| p[k] - f64::from(e.at[k]) / UNITS);
        let v: [f64; 3] = core::array::from_fn(|c| (0..3).map(|r| at[r] * f64::from(e.view[r * 4 + c])).sum());
        let clip = |c: usize| (0..3).map(|k| v[k] * f64::from(e.projection[k * 4 + c])).sum::<f64>() + f64::from(e.projection[12 + c]);
        let (x, y, w) = (clip(0), clip(1), clip(3));
        (w > 0.05 && x.abs() <= w && y.abs() <= w).then(|| [x / w * 0.5 * f64::from(size[0]), y / w * 0.5 * f64::from(size[1])])
    }

    #[test]
    fn nothing_allowed_is_seen_from_any_pose_the_camera_is_held_for() {
        let mut state = 5u64;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as f64 / (1u64 << 31) as f64
        };
        let (mut tried, mut worst, mut finest) = (0, 0.0f64, 0);
        for _ in 0..3_000 {
            // a headset: canted, asymmetric, narrow or very wide, with some IPD
            let (yaw, pitch, roll, cant, ipd) = (next() * 6.28, next() * 2.0 - 1.0, next() - 0.5, next() * 0.2, 0.050 + next() * 0.03);
            let sides: [f64; 4] = core::array::from_fn(|_| 0.5 + next() * 1.6);
            let size = [600 + (next() * 3000.0) as u32, 600 + (next() * 3000.0) as u32];
            let pose = |shift: [f64; 3], turn: [f64; 3]| -> Option<[Eye; 2]> {
                let eye = |side: f64| {
                    let v = view(yaw + turn[0] - side * cant, pitch + turn[1], roll + turn[2]);
                    let at: [i32; 3] = core::array::from_fn(|k| ((shift[k] + side * 0.5 * ipd * f64::from(v[k * 4])) * UNITS) as i32);
                    let p = if side < 0.0 { projection(sides[0], sides[1], sides[2], sides[3]) } else { projection(sides[1], sides[0], sides[2], sides[3]) };
                    Eye::of(at, v, p, size)
                };
                Some([eye(-1.0)?, eye(1.0)?])
            };
            let held = pose([0.0; 3], [0.0; 3]).unwrap();
            let mut lens = Lens::between(&[0; 3], &held).unwrap();
            let pixels = 0.5;
            lens.per_metre = pixels / held[0].focal.max(held[1].focal);
            // a box somewhere, sheared and mirrored
            let axes: [[f32; 3]; 3] = core::array::from_fn(|_| core::array::from_fn(|_| (next() * 2.0 - 1.0) as f32));
            let half = [next() as f32 * 2.0, next() as f32 * 2.0, next() as f32 * 2.0];
            let to: [f32; 3] = core::array::from_fn(|_| (next() * 60.0 - 30.0) as f32);
            let reach = |u: &[f32; 3]| (0..3).map(|k| dot(&axes[k], u).abs() * half[k]).sum::<f32>();
            let radius = (0..3).map(|k| dot(&axes[k], &axes[k]).sqrt() * half[k]).sum::<f32>();
            let allowed = f64::from(lens.allowed(&lens.extent(&to, radius, reach), 0.0));
            if allowed == 0.0 {
                finest += 1;
                continue;
            }
            // any head within what is held, any point of the box, any way to move it
            for _ in 0..12 {
                let d = |n: f64, s: f64| (n * 2.0 - 1.0) * s;
                let Some(eyes) = pose([d(next(), 0.045), d(next(), 0.045), d(next(), 0.045)], [d(next(), 0.012), d(next(), 0.012), d(next(), 0.012)]) else { continue };
                if !lens.covers(&[0; 3], &eyes) {
                    continue;
                }
                for _ in 0..12 {
                    let l: [f32; 3] = core::array::from_fn(|k| (next() * 2.0 - 1.0) as f32 * half[k]);
                    let p: [f64; 3] = core::array::from_fn(|r| f64::from(to[r]) + (0..3).map(|k| f64::from(axes[k][r] * l[k])).sum::<f64>());
                    let v = [next() - 0.5, next() - 0.5, next() - 0.5];
                    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-9);
                    let q: [f64; 3] = core::array::from_fn(|k| p[k] + v[k] / n * allowed);
                    for e in &eyes {
                        if let (Some(a), Some(b)) = (pixel(e, size, &p), pixel(e, size, &q)) {
                            let moved = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
                            assert!(moved <= f64::from(pixels) * 1.0005, "{moved} px allowed {allowed} at {p:?}");
                            worst = worst.max(moved);
                            tried += 1;
                        }
                    }
                }
            }
        }
        assert!(tried > 20_000 && finest > 100 && worst > 0.4, "{tried} {finest} {worst}");
    }

    #[test]
    fn a_projection_that_is_none_is_refused() {
        let v = view(0.3, 0.1, 0.0);
        let p = projection(1.0, 1.2, 0.9, 1.1);
        assert!(Eye::of([0; 3], v, p, [2000, 2000]).is_some());
        let mut flat = p;
        flat[11] = 0.0;
        flat[15] = 1.0;
        assert!(Eye::of([0; 3], v, flat, [2000, 2000]).is_none(), "orthographic");
        let mut lost = p;
        lost[0] = f32::NAN;
        assert!(Eye::of([0; 3], v, lost, [2000, 2000]).is_none());
        let mut skew = p;
        skew[1] = 0.4;
        assert!(Eye::of([0; 3], v, skew, [2000, 2000]).is_none(), "sides not at a right angle");
    }

    #[test]
    fn allowed_stays_positive_and_monotonic_for_large_per_metre() {
        let mut lens = Lens {
            axes: [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]],
            side: [1.2, 1.1],
            slack: 0.1,
            turn: 0.05,
            per_metre: 0.0,
        };
        let ext = lens.extent(&[1.0, 10.0, 0.5], 0.5, |_| 0.5);
        let mut prev = 0.0f32;
        for pm in [0.01f32, 0.1, 0.5, 1.0, 2.0, 10.0] {
            lens.per_metre = pm;
            let a = lens.allowed(&ext, 0.0);
            assert!(a.is_finite() && a > prev, "per_metre={pm}: allowed={a} <= prev={prev}");
            prev = a;
        }
    }

    #[test]
    fn covers_rejects_wider_fov_than_held_lens() {
        let v = view(0.0, 0.0, 0.0);
        let narrow = projection(0.5, 0.5, 0.5, 0.5);
        let wide = projection(1.2, 1.2, 1.2, 1.2);
        let narrow_eyes: [Eye; 2] = core::array::from_fn(|_| Eye::of([0; 3], v, narrow, [2000, 2000]).unwrap());
        let wide_eyes: [Eye; 2] = core::array::from_fn(|_| Eye::of([0; 3], v, wide, [2000, 2000]).unwrap());
        let lens = Lens::between(&[0; 3], &narrow_eyes).unwrap();
        assert!(lens.covers(&[0; 3], &narrow_eyes));
        assert!(!lens.covers(&[0; 3], &wide_eyes), "zoom-out widens FOV beyond held lens side tangents");
    }

    #[test]
    fn covers_absorbs_taa_subpixel_projection_jitter() {
        let v = view(0.0, 0.0, 0.0);
        let base = projection(0.95, 1.05, 0.9, 1.0);
        let base_eyes: [Eye; 2] = core::array::from_fn(|_| Eye::of([0; 3], v, base, [1656, 1790]).unwrap());
        let lens = Lens::between(&[0; 3], &base_eyes).unwrap();
        for (jx, jy) in [(-0.002f32, -0.002f32), (0.002, -0.002), (-0.002, 0.002), (0.002, 0.002)] {
            let mut jit = base;
            jit[8] += jx;
            jit[9] += jy;
            let eyes: [Eye; 2] = core::array::from_fn(|_| Eye::of([0; 3], v, jit, [1656, 1790]).unwrap());
            assert!(lens.covers(&[0; 3], &eyes), "subpixel TAA jitter ({jx}, {jy}) must not invalidate held lens");
        }
    }
}
