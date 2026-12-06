//! THE THROW'S VELOCITY: what a held thing leaves the hand with, from the poses it was seen at (a gun let go of,
//! gun_flight.rs). VR reference Quest build keeps a ring of the held body's velocities
//! (Throwable.velocityBuffer / angularVelocityBuffer) and throws at their peak (GetPeakVelocity, then
//! GetFinalThrowVelocity's multiplier and modifiers): a hand slowing as it opens must not throw at its slowing speed.
//! Here: per interval between samples, the velocity and the spin; the fastest interval of the last `window` seconds
//! and its two neighbours averaged.

use crate::loose_body::{add, dot, len, qconj, qmul, scale, sub, M3, Q, V3};

/// The angular velocity taking a to b in dt (world), the shorter way.
pub fn spin_between(a: Q, b: Q, dt: f64) -> V3 {
    let mut d = qmul(b, qconj(a));
    if d[3] < 0.0 {
        d = [-d[0], -d[1], -d[2], -d[3]];
    }
    let s = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if s < 1e-12 || dt <= 0.0 {
        return [0.0; 3];
    }
    let angle = 2.0 * s.atan2(d[3]);
    scale([d[0] / s, d[1] / s, d[2] / s], angle / dt)
}

/// The release velocity and spin from (time, position, orientation) samples, oldest first, at time `now`.
pub fn release(samples: &[(f64, V3, Q)], now: f64, window: f64) -> (V3, V3) {
    if samples.len() < 2 {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut iv: Vec<(f64, V3, V3)> = Vec::new();
    for w in samples.windows(2) {
        let dt = w[1].0 - w[0].0;
        if dt > 1e-4 {
            iv.push((w[1].0, scale(sub(w[1].1, w[0].1), 1.0 / dt), spin_between(w[0].2, w[1].2, dt)));
        }
    }
    let recent: Vec<usize> = (0..iv.len()).filter(|i| now - iv[*i].0 <= window + 1e-6).collect();
    let Some(&peak) = recent.iter().max_by(|a, b| len(iv[**a].1).total_cmp(&len(iv[**b].1))) else {
        return ([0.0; 3], [0.0; 3]);
    };
    let lo = peak.saturating_sub(1);
    let hi = (peak + 1).min(iv.len() - 1);
    let n = (hi - lo + 1) as f64;
    let (mut v, mut w) = ([0.0; 3], [0.0; 3]);
    for x in &iv[lo..=hi] {
        v = add(v, x.1);
        w = add(w, x.2);
    }
    (scale(v, 1.0 / n), scale(w, 1.0 / n))
}

/// WHAT THE HAND CAN DO TO IT: the hand's pull and twist have limits (VR Throwable.clampHoldingForces with
/// maxHoldingForce / maxHoldingTorque, its held mass massWhenHeld), so a heavy long gun lags a fast swing and a flick
/// of the wrist barely turns it, where a pistol follows the hand exactly.
#[derive(Clone, Copy, Debug)]
pub struct Hold {
    /// kg
    pub mass: f64,
    /// the inertia tensor per unit mass about the centre of mass (body frame) and the centre of mass from the grip
    pub inertia: M3,
    pub com: V3,
    /// N and N*m the hand applies at most
    pub max_force: f64,
    pub max_torque: f64,
}
impl Hold {
    /// The defaults for an arm: about 300 N of pull and 12 N*m of twist at the grip.
    pub fn new(mass: f64, inertia: M3, com: V3) -> Hold {
        Hold { mass: mass.max(0.1), inertia, com, max_force: 300.0, max_torque: 12.0 }
    }
    /// The moment of inertia about the grip, along the unit axis n (body frame): m (n I n + |r|^2 - (n.r)^2).
    pub fn moment_at_grip(&self, n: V3) -> f64 {
        let i = crate::loose_body::mat_vec(&self.inertia, n);
        let r = self.com;
        self.mass * (dot(n, i) + dot(r, r) - dot(n, r) * dot(n, r))
    }
}

/// THE RELEASE OF A HELD BODY OF WEIGHT: the hand's motion per interval (as `release`), the held body's own velocity
/// following it no faster than the hand's force and torque allow (`q` the body's orientation turns the axis into the
/// body frame), and the peak of the held body's motion in the window.
pub fn release_held(samples: &[(f64, V3, Q)], now: f64, window: f64, hold: &Hold) -> (V3, V3) {
    if samples.len() < 2 {
        return ([0.0; 3], [0.0; 3]);
    }
    let (mut v, mut w) = ([0.0; 3], [0.0; 3]);
    let mut seen: Vec<(f64, V3, V3)> = Vec::new();
    let mut first = true;
    for pair in samples.windows(2) {
        let dt = pair[1].0 - pair[0].0;
        if dt <= 1e-4 {
            continue;
        }
        let hv = scale(sub(pair[1].1, pair[0].1), 1.0 / dt);
        let hw = spin_between(pair[0].2, pair[1].2, dt);
        if first {
            (v, w, first) = (hv, hw, false);
        } else {
            let dv = sub(hv, v);
            let cap = hold.max_force / hold.mass * dt;
            let l = len(dv);
            v = add(v, if l > cap { scale(dv, cap / l) } else { dv });
            let dw = sub(hw, w);
            let l = len(dw);
            if l > 1e-9 {
                let n_world = scale(dw, 1.0 / l);
                let n_body = crate::loose_body::qrot(qconj(pair[1].2), n_world);
                let cap = hold.max_torque / hold.moment_at_grip(n_body).max(1e-6) * dt;
                w = add(w, if l > cap { scale(dw, cap / l) } else { dw });
            }
        }
        seen.push((pair[1].0, v, w));
    }
    let recent: Vec<usize> = (0..seen.len()).filter(|i| now - seen[*i].0 <= window + 1e-6).collect();
    let Some(&peak) = recent.iter().max_by(|a, b| len(seen[**a].1).total_cmp(&len(seen[**b].1))) else {
        return ([0.0; 3], [0.0; 3]);
    };
    let lo = peak.saturating_sub(1);
    let hi = (peak + 1).min(seen.len() - 1);
    let n = (hi - lo + 1) as f64;
    let (mut v, mut w) = ([0.0; 3], [0.0; 3]);
    for x in &seen[lo..=hi] {
        v = add(v, x.1);
        w = add(w, x.2);
    }
    (scale(v, 1.0 / n), scale(w, 1.0 / n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loose_body::{qnorm, qrot};

    fn axis_angle(axis: V3, a: f64) -> Q {
        let s = (a * 0.5).sin();
        qnorm([axis[0] * s, axis[1] * s, axis[2] * s, (a * 0.5).cos()])
    }

    #[test]
    fn a_steady_spin_is_measured() {
        let q0 = axis_angle([0.0, 0.0, 1.0], 0.3);
        let q1 = qmul(axis_angle([1.0, 0.0, 0.0], 0.2), q0);
        let w = spin_between(q0, q1, 0.02);
        assert!((w[0] - 10.0).abs() < 1e-6 && w[1].abs() < 1e-6 && w[2].abs() < 1e-6, "{w:?}");
        // the shorter way round
        let w2 = spin_between(q0, [-q1[0], -q1[1], -q1[2], -q1[3]], 0.02);
        assert!((w2[0] - 10.0).abs() < 1e-6);
        let _ = qrot(q0, [1.0, 0.0, 0.0]);
    }

    fn flick(spin: f64) -> Vec<(f64, V3, Q)> {
        // a wrist flick about x at 45 Hz: up to `spin` rad/s over 0.13 s, the hand barely moving
        let mut s = Vec::new();
        let mut a = 0.0;
        for i in 0..8 {
            let t = i as f64 / 45.0;
            let rate = spin * (i as f64 / 6.0).min(1.0);
            a += rate / 45.0;
            s.push((t, [0.0, 0.0, 0.0], axis_angle([1.0, 0.0, 0.0], a)));
        }
        s
    }

    #[test]
    fn a_pistol_follows_the_wrist_a_rifle_does_not() {
        use crate::loose_body::Shape;
        let (pistol, pc) = Shape::from_boxes(&[[-0.015, 0.015, -0.03, 0.2, -0.05, 0.04], [-0.015, 0.015, -0.04, 0.0, -0.14, -0.05]], 0.01).unwrap();
        let (rifle, rc) = Shape::from_boxes(&[[-0.03, 0.03, -0.3, 0.6, -0.04, 0.06], [-0.02, 0.02, -0.05, 0.0, -0.14, -0.04]], 0.01).unwrap();
        let s = flick(20.0);
        let now = s.last().unwrap().0;
        let (_, wp) = release_held(&s, now, 0.1, &Hold::new(1.0, pistol.inertia, pc));
        let (_, wr) = release_held(&s, now, 0.1, &Hold::new(3.5, rifle.inertia, rc));
        assert!(wp[0] > 17.0, "a pistol spins with the wrist: {wp:?}");
        assert!(wr[0] < 0.6 * wp[0], "a rifle lags it: {wr:?} vs {wp:?}");
    }

    #[test]
    fn the_peak_not_the_slowing_tail() {
        // a swing at 45 Hz: up to 5 m/s, then the hand slows to 1 m/s as it opens
        let speeds = [0.5, 2.0, 4.0, 5.0, 4.8, 2.0, 1.0];
        let mut s = Vec::new();
        let (mut t, mut x) = (0.0, 0.0);
        s.push((t, [x, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        for v in speeds {
            t += 1.0 / 45.0;
            x += v / 45.0;
            s.push((t, [x, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        }
        let (v, _) = release(&s, t, 0.10);
        assert!(v[0] > 4.0 && v[0] < 5.0, "the peak and its neighbours: {v:?}");
        // too old a peak is not taken
        let (v, _) = release(&s, t + 0.2, 0.10);
        assert!(v[0] == 0.0, "{v:?}");
    }
}
