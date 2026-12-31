//! A CUT-OFF PIECE IN THE HAND: a limb the game cut off is a ragdoll of its own, a few bodies of a kilogram, and none of
//! the bones of the corpse it came from are its bones. What the fingers close on is measured on the piece's own shapes.
use super::{add, dot, len, mul, sub, V3};

/// A whole person's ragdoll has some forty bodies; a leg cut off at the hip has six.
const PIECE_BODIES: i32 = 12;
/// m: a part taken this far off every bone of the nearest corpse is not that corpse's.
const PIECE_OFF: f32 = 0.30;
/// m: the shapes are asked for from this far out, past the end of any limb; and from this far beside it.
const FAR: f32 = 0.8;
const BESIDE: f32 = 0.4;
/// m: what a hand's fingers are given to close on, at least and at most.
const LEAST: f32 = 0.018;
const MOST: f32 = 0.14;

/// `bodies` 0 when they cannot be counted; `off` how far the place taken is from the nearest corpse's bones.
pub(super) fn is_piece(bodies: i32, off: Option<f32>) -> bool {
    (1..=PIECE_BODIES).contains(&bodies) || off.is_none_or(|d| d > PIECE_OFF)
}

/// A capsule about the piece: its axis from `a` to `c`, as `center`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub a: V3,
    pub c: V3,
    pub r: f32,
}

/// `surface` gives the point of the held body's shapes nearest a place.
pub(super) fn measure(center: &V3, surface: &dyn Fn(&V3) -> Option<V3>) -> Option<Shape> {
    // all round it, then along the longest way found, until that way stays
    let mut seen = Vec::with_capacity(26);
    for i in 0..27 {
        let d = [(i % 3) as f32 - 1.0, (i / 3 % 3) as f32 - 1.0, (i / 9) as f32 - 1.0];
        let n = len(&d);
        if n > 0.0 {
            seen.push(surface(&add(center, &mul(&d, FAR / n)))?);
        }
    }
    let (mut a, mut c) = (seen[0], seen[0]);
    for (i, x) in seen.iter().enumerate() {
        for y in &seen[i + 1..] {
            if len(&sub(y, x)) > len(&sub(&c, &a)) {
                (a, c) = (*x, *y);
            }
        }
    }
    let way = |a: &V3, c: &V3| {
        let u = sub(c, a);
        let n = len(&u);
        (n > 1e-4).then(|| mul(&u, 1.0 / n))
    };
    let mut u = way(&a, &c)?;
    let (mut mid, mut r) = (mul(&add(&a, &c), 0.5), 0.0);
    for _ in 0..6 {
        // the middle of what stands round it there, and how far that is from it
        let side = if u[2].abs() < 0.9 { [u[1], -u[0], 0.0] } else { [0.0, u[2], -u[1]] };
        let x = mul(&side, 1.0 / len(&side));
        let y = [u[1] * x[2] - u[2] * x[1], u[2] * x[0] - u[0] * x[2], u[0] * x[1] - u[1] * x[0]];
        let mut ring = [[0.0; 3]; 8];
        for (k, p) in ring.iter_mut().enumerate() {
            let (sin, cos) = (k as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            *p = surface(&add(&mid, &mul(&add(&mul(&x, cos), &mul(&y, sin)), BESIDE)))?;
        }
        mid = mul(&ring.iter().fold([0.0; 3], |m, p| add(&m, p)), 1.0 / 8.0);
        r = ring.iter().map(|p| {
            let d = sub(p, &mid);
            len(&sub(&d, &mul(&u, dot(&d, &u))))
        }).sum::<f32>() / 8.0;
        (a, c) = (surface(&sub(&mid, &mul(&u, FAR)))?, surface(&add(&mid, &mul(&u, FAR)))?);
        mid = mul(&add(&a, &c), 0.5);
        if len(&sub(&c, &a)) > 3.0 * r {
            // the ends of a limb seen from its own line: they say its way better than any place on its side
            u = way(&a, &c)?;
        }
    }
    let half = (0.5 * len(&sub(&c, &a)) - r).max(0.002);
    Some(Shape { a: sub(&mid, &mul(&u, half)), c: add(&mid, &mul(&u, half)), r: r.clamp(LEAST, MOST) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: V3) -> V3 {
        mul(&v, 1.0 / len(&v))
    }
    /// The point of a capsule nearest a place outside it.
    fn capsule(a: V3, c: V3, r: f32) -> impl Fn(&V3) -> Option<V3> {
        move |x| {
            let u = sub(&c, &a);
            let t = (dot(&sub(x, &a), &u) / dot(&u, &u).max(1e-9)).clamp(0.0, 1.0);
            let on = add(&a, &mul(&u, t));
            Some(add(&on, &mul(&unit(sub(x, &on)), r)))
        }
    }
    fn near(x: V3, y: V3, by: f32) -> bool {
        len(&sub(&x, &y)) <= by
    }

    #[test]
    fn a_few_bodies_or_no_bone_near_is_a_cut_piece() {
        assert!(is_piece(2, None));
        assert!(is_piece(6, Some(1.16)));
        assert!(is_piece(6, Some(0.02)), "it lies on the corpse it came from");
        assert!(!is_piece(36, Some(-0.05)));
        assert!(!is_piece(44, Some(0.03)));
        assert!(is_piece(44, Some(1.16)), "the bones are another corpse's");
        assert!(!is_piece(0, Some(0.03)), "not counted: the bones decide");
        assert!(is_piece(0, None));
    }

    #[test]
    fn a_limb_is_measured_along_itself_wherever_its_origin_is() {
        let u = unit([0.4, -0.7, 0.55]);
        let (a, c) = ([10.0, -4.0, 1.2], add(&[10.0, -4.0, 1.2], &mul(&u, 0.38)));
        // a ragdoll's body has its origin at the joint, not at its middle
        for origin in [a, c, mul(&add(&a, &c), 0.5)] {
            let s = measure(&origin, &capsule(a, c, 0.055)).expect("measured");
            assert!((s.r - 0.055).abs() < 0.005, "{s:?}");
            assert!(near(s.a, a, 0.02) && near(s.c, c, 0.02) || near(s.a, c, 0.02) && near(s.c, a, 0.02), "{s:?}");
        }
    }

    #[test]
    fn a_round_piece_keeps_an_axis() {
        let at = [1.0, 2.0, 3.0];
        let s = measure(&at, &capsule(at, at, 0.09)).expect("measured");
        assert!((s.r - 0.09).abs() < 0.005, "{s:?}");
        let along = len(&sub(&s.c, &s.a));
        assert!(along > 1e-3 && along < 0.02, "{s:?}");
        assert!(near(mul(&add(&s.a, &s.c), 0.5), at, 0.01), "{s:?}");
    }

    #[test]
    fn a_shape_nobody_measures_is_none() {
        assert!(measure(&[0.0; 3], &|_| None).is_none());
    }
}
