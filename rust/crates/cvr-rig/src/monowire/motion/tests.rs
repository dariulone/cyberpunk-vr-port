use super::*;
const F: Vec3 = v3(0., 1., 0.);
const R: Vec3 = v3(1., 0., 0.);
const U: Vec3 = v3(0., 0., 1.);
const HZ: [usize; 7] = [30, 45, 60, 72, 90, 120, 144];

struct Sim {
    p: Pair,
    w: [Wire; 2],
    a: [Vec3; 2],
    dt: f32,
    starts: [usize; 2],
}
impl Sim {
    fn new(hz: usize) -> Self {
        let mut s = Self {
            p: Pair::NEW,
            w: [Wire::ZERO; 2],
            a: [v3(-0.36, 0.44, 1.3), v3(0.36, 0.44, 1.3)],
            dt: 1. / hz as f32,
            starts: [0; 2],
        };
        s.drive([ZERO; 2], 0.30);
        s
    }
    fn step(&mut self, velocity: [Vec3; 2]) {
        for i in 0..2 {
            self.a[i] = self.a[i] + velocity[i] * self.dt;
        }
        let [l, r] = &mut self.w;
        self.p.tracked(
            [l, r],
            self.a,
            [true; 2],
            F,
            self.dt,
            ZERO,
            5.,
            Settings::DEFAULT,
            self.a,
        );
        for i in 0..2 {
            self.starts[i] += self.p.started(i) as usize;
            assert_eq!(self.a[i], self.w[i].point[0]);
            assert!(
                self.w[i]
                    .point
                    .iter()
                    .all(|&p| finite(p) && length(p - self.a[i]) < 5.2)
            );
        }
        if !self.p.flight.split && self.w.iter().all(|w| w.deployed >= 1.) {
            assert!(length(self.w[0].point[TIP] - self.w[1].point[TIP]) < 0.0001);
        }
    }
    fn drive(&mut self, velocity: [Vec3; 2], seconds: f32) {
        for _ in 0..(seconds / self.dt).round() as usize {
            self.step(velocity);
        }
    }
}

#[test]
fn lasso_tracks_pitch_during_payout_and_recovery() {
    let mut worst = 0f32;
    for hz in HZ {
        for hand in 0..2 {
            for degrees in [-50_f32, -20., -8., 0., 8., 20., 35., 50.] {
                let rad = degrees.to_radians();
                let d = F * cos(rad) + U * sin(rad);
                let mut s = Sim::new(hz);
                let mut velocity = [ZERO; 2];
                // The hand starts above its partner. A small lift on its
                // own must not launch. Then make the actual forward cast.
                velocity[hand] = U * 0.52;
                s.drive(velocity, 0.12);
                s.drive([ZERO; 2], 0.13);
                assert_eq!(s.starts, [0, 0]);
                velocity[hand] = d * 2.85;
                let mut samples = [0; 2];
                for n in 0..hz {
                    s.step(if (n as f32) * s.dt < 0.145 {
                        velocity
                    } else {
                        [ZERO; 2]
                    });
                    let t = s.p.strokes[hand].age / STROKE_SECONDS;
                    if !(0.07..0.80).contains(&t) {
                        continue;
                    }
                    let power = extension(t);
                    // The crown begins at the midpoint of the taut line.
                    let origin = mix(s.p.mid, s.a[hand], power);
                    let ray = s.w[hand].point[TIP] - origin;
                    let pitch = ray.z.atan2(dot(ray, F)).to_degrees();
                    worst = worst.max((pitch - degrees).abs());
                    samples[usize::from(t >= 0.315)] += 1;
                }
                assert!(samples.iter().all(|&n| n > 0));
                assert_eq!(s.starts[hand], 1);
                assert!(s.p.settled());
            }
        }
    }
    assert!(worst < 0.7, "pitch error {worst} degrees");
}

#[test]
fn lasso_keeps_bend_and_length_and_leaves_side_swings_alone() {
    for d in [
        R,
        U,
        unit(F + R * 0.4 + U * 0.67),
        unit(F - R * 0.2 - U * 0.9),
        F,
    ] {
        let swing = Sweep {
            forward: F,
            direction: d,
            speed: 2.9,
        };
        for n in 0..=50 {
            let t = n as f32 / 50.;
            let original = swing.path(t, 4.5);
            let aimed = swing.lasso(t, 4.5);
            if dot(d, F) == 0. || d == F {
                assert_eq!(original, aimed);
            } else {
                let crown = mix(aimed[TIP], aimed[TIP - TIP_SEGMENTS], CROWN_INSET);
                assert!(length(unit(crown) - d) < 0.0001);
            }
            for k in 1..COUNT {
                let a = original[k] - original[k - 1];
                let b = aimed[k] - aimed[k - 1];
                assert!((length(a) - length(b)).abs() < 0.00001);
                assert!((length(original[k]) - length(aimed[k])).abs() < 0.00001);
            }
        }
    }
}

#[test]
fn outward_pair_opens_one_continuous_front_span() {
    let mut min_angle = 90f32;
    for hz in HZ {
        for opening in [0.105, 0.40, 0.80] {
            for delay in [0., 0.045] {
                let mut s = Sim::new(hz);
                let left = unit(F - R * opening) * 2.65;
                let right = unit(F + R * opening) * 2.65;
                s.drive([left, ZERO], delay);
                s.drive([left, right], 0.135 - delay);
                s.drive([ZERO, right], delay);
                assert_eq!(s.starts, [1, 1]);
                assert!(s.p.flight.wide.is_some());
                assert!(s.p.flight.wide.is_some() && !s.p.flight.split);
                let mut peak = false;
                while !s.p.settled() {
                    let t = s.p.strokes[1].age / STROKE_SECONDS;
                    let mid = s.p.mid;
                    let crown = s.w[0].point[TIP];
                    assert!(length(crown - s.w[1].point[TIP]) < 0.0001);
                    if (0.40..0.48).contains(&t) {
                        peak = true;
                        assert!(s.p.casting(0) && s.p.casting(1));
                        assert!(s.p.outbound_swing().is_some());
                        assert!((crown.x - mid.x).abs() < 0.0001);
                        assert!(crown.y - mid.y > 3.1);
                        let mut rendered = [s.w[0].point, s.w[1].point];
                        for i in 0..2 {
                            let side = if i == 0 { -1. } else { 1. };
                            let arm = s.w[i].point;
                            let x = |p: Vec3| (p.x - mid.x) * side;
                            let wing = arm[TIP / 3];
                            assert!(x(wing) > x(s.a[i]) + 1.35);
                            min_angle = min_angle.min(wing.x.abs().atan2(wing.y).to_degrees());
                            for k in 1..COUNT {
                                let sign = if k <= TIP / 3 { 1. } else { -1. };
                                assert!((x(arm[k]) - x(arm[k - 1])) * sign >= -0.0001);
                                assert!(arm[k].y >= arm[k - 1].y - 0.0001);
                                assert!((arm[k].z - mid.z).abs() < 0.0001);
                            }
                            let gain = s.p.render(i, true, &mut rendered[i]);
                            assert!(gain.iter().all(|&g| g >= 0.99));
                            for k in [11, 20, 28, 37] {
                                assert_eq!(rendered[i][k], rendered[i][k + 1]);
                            }
                        }
                        assert_eq!(rendered[0][TIP], rendered[1][TIP]);
                        let tails = rendered.map(|p| unit(p[TIP] - p[TIP - 1]));
                        assert!(dot(tails[0], tails[1]) < -0.99);
                    }
                    s.step([ZERO; 2]);
                    assert!(t < 1.10);
                }
                assert!(peak);
                assert!(!s.p.flight.split && s.p.flight.wide.is_none());
            }
        }
    }
    assert!(min_angle > 52., "narrowest span {min_angle} degrees");
}

#[test]
fn joining_a_little_late_does_not_rewind_the_first_hand() {
    let mut s = Sim::new(90);
    let mut depth = 0.;
    let mut wide = false;
    for tick in 0..=26 {
        let time = tick as f32 / 90.;
        for (i, delay) in [0., 0.078].into_iter().enumerate() {
            let side = if i == 0 { -1. } else { 1. };
            s.a[i] = v3(side * 0.385, 0.44, 1.31)
                + unit(F + R * (side * 0.20)) * (0.36 * ease((time - delay) / 0.175));
        }
        s.step([ZERO; 2]);
        let current = s.w[0].point[TIP].y;
        if s.p.flight.wide.is_some() {
            wide = true;
            assert!(current >= depth - 0.02);
        }
        depth = current;
    }
    assert!(wide && depth > 3.9);
}

#[test]
fn late_or_inward_pairs_stay_independent() {
    for (x, y, delay) in [(0.2, -0.2, 0.), (0.35, 0.52, 0.), (-0.2, 0.2, 0.14)] {
        let mut s = Sim::new(90);
        let l = unit(F + R * x) * 2.7;
        let r = unit(F + R * y) * 2.7;
        s.drive([l, ZERO], delay);
        s.drive([if delay > 0. { ZERO } else { l }, r], 0.14);
        assert_eq!(s.starts, [1, 1]);
        assert!(s.p.flight.wide.is_none() && s.p.flight.split);
    }
}

#[test]
fn wide_loop_does_not_follow_the_view() {
    let mut s = Sim::new(90);
    s.drive(
        [
            unit(F - R * 0.15 + U * 0.16) * 2.7,
            unit(F + R * 0.21 + U * 0.14) * 2.7,
        ],
        0.14,
    );
    s.drive([ZERO; 2], 0.13);
    let before = s.w.map(|w| w.point);
    assert!(before[0][TIP].z > s.p.mid.z + 0.3);
    let [l, r] = &mut s.w;
    s.p.tracked(
        [l, r],
        s.a,
        [true; 2],
        R,
        0.,
        ZERO,
        5.,
        Settings::DEFAULT,
        s.a,
    );
    assert_eq!(before, s.w.map(|w| w.point));
}

#[test]
fn diagonal_opening_rolls_the_front_and_gathering_does_not_recast() {
    for hz in HZ {
        for sign in [-1., 1.] {
            for depth in [0., 0.55] {
                let mut s = Sim::new(hz);
                let axis = unit(R + U * (sign * 0.78));
                let hands = [unit(F * depth - axis) * 3.0, unit(F * depth + axis) * 3.0];
                s.drive(hands, 0.15);
                s.drive([ZERO; 2], 0.112);
                assert!(s.p.flight.wide.is_some());
                let front = unit(s.w[1].point[TIP - 4] - s.w[0].point[TIP - 4]);
                assert!(front.z * sign > 0.38 && dot(front, axis) > 0.93);
                assert!(s.w[0].point[TIP].y - s.p.mid.y > 2.9);
                s.drive([axis * 1.48 + F * 0.73, F * 0.73 - axis * 1.48], 0.295);
                s.drive([ZERO; 2], 0.25);
                assert_eq!(s.starts, [1, 1], "gather at {hz} Hz");
                s.drive([unit(R + U * 0.6) * 2.8, unit(U * 0.6 - R) * 2.8], 0.135);
                assert_eq!(s.starts, [2, 2]);
                assert!(s.p.flight.split);
            }
        }
    }
}

#[test]
fn staggered_hand_height_tilts_wide_span_even_with_level_velocities() {
    let mut s = Sim::new(90);
    s.a[0] = s.a[0] + U * 0.26;
    s.a[1] = s.a[1] - U * 0.26;
    s.w = [Wire::ZERO; 2];
    s.drive([ZERO; 2], 0.30);
    s.drive([F * 2.7 - R * 0.7, F * 2.7 + R * 0.7], 0.14);
    s.drive([ZERO; 2], 0.12);
    assert!(s.p.flight.wide.is_some());
    assert!(s.w[0].point[TIP - 5].z > s.w[1].point[TIP - 5].z + 0.4);
}

#[test]
fn soft_reversal_is_recovery_and_a_fresh_swing_keeps_its_threshold() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        s.drive([ZERO, R * (-2.6)], 0.16);
        s.drive([ZERO, R * 1.46], 0.24);
        s.drive([ZERO; 2], 0.32);
        assert_eq!(s.starts, [0, 1], "recovery at {hz} Hz");
        s.drive([ZERO, R * 1.46], 0.17);
        assert_eq!(s.starts, [0, 2], "fresh swing at {hz} Hz");
    }
}

#[test]
fn travelling_reverse_bend_reaches_the_free_end_and_preserves_length() {
    let sweep = Sweep {
        forward: F,
        direction: unit(R + U * 0.45),
        speed: 3.0,
    };
    let peak_at = |t: f32| {
        let p = sweep.whip(t, 5., 0., ZERO);
        let mut peak = (0., 0);
        let mut negative = false;
        for k in 1..COUNT {
            let delta = p[k] - p[k - 1];
            assert!(
                (length(delta) - 5. * (0.88 + 0.12 * sweep.strength()) / TIP as f32).abs()
                    < 0.00001
            );
            assert!(delta.y > 0.);
            let d = dot(unit(delta), sweep.direction);
            if d > peak.0 {
                peak = (d, k);
            }
            negative |= d < -0.25;
        }
        if t < 0.35 {
            assert!(negative);
        }
        assert!(peak.0 > 0.87);
        peak.1
    };
    let peaks = [0.22, 0.34, 0.46, 0.58].map(peak_at);
    assert!(
        peaks[0] < 14 && peaks[3] > 33 && peaks.windows(2).all(|p| p[1] > p[0] + 5),
        "{peaks:?}"
    );
    let axial = Sweep {
        direction: F,
        ..sweep
    }
    .whip(0.3, 5., 0., ZERO);
    assert!(axial.iter().all(|p| p.x.abs() < 1e-5 && finite(*p)));
    assert!(axial.iter().any(|p| p.z.abs() > 0.15));
}

#[test]
fn broad_split_wave_lags_before_crossing_and_has_a_quiet_tail() {
    let swing = Sweep {
        forward: F,
        direction: R,
        speed: 3.,
    };
    // Positions relative to the moving hand, projected along the flick.
    let early = swing.whip(0.18, 5., 0., ZERO);
    assert!(early[TIP].x < -0.5);
    let arc = swing.whip(0.30, 5., 0., ZERO);
    let chord = unit(arc[TIP]);
    let bow = arc
        .iter()
        .map(|p| (p.x * chord.y - p.y * chord.x).abs())
        .fold(0f32, f32::max);
    assert!(bow > 1.3);
    // After the crest has passed the wrist, avoid a second hard kick.
    let wrist_angle = |t| {
        let p = swing.whip(t, 5., 0., ZERO);
        p[1].x.atan2(p[1].y)
    };
    let settling = wrist_angle(0.65);
    for k in 40..65 {
        assert!((wrist_angle(k as f32 * 0.01) - settling).abs() < 0.24);
    }
}

#[test]
fn parallel_upstroke_keeps_a_low_moving_section_out_front() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        let mut samples = 0;
        let mut early = 0_f32;
        let mut late = 0_f32;
        for k in 0..hz {
            let elapsed = k as f32 * s.dt;
            let v = if elapsed < 0.24 {
                F * 1.72 + U * 2.85
            } else {
                ZERO
            };
            s.step([v; 2]);
            let t = s.p.strokes[1].age / STROKE_SECONDS;
            if (0.25..0.36).contains(&t) {
                early = early.max(s.w[1].point[TIP].y - s.a[1].y);
            }
            if (0.43..0.565).contains(&t) {
                assert!(s.p.flight.split && s.p.flight.alignment > 0.99);
                for i in 0..2 {
                    let p = &s.w[i].point;
                    assert!(p[TIP / 2].z < s.a[i].z - 0.42);
                    assert!(p[TIP].y - s.a[i].y > 3.1);
                    let mut rising = false;
                    for j in 1..COUNT {
                        let d = p[j] - p[j - 1];
                        assert!(d.y > 0.);
                        if d.z > 0. {
                            rising = true;
                        }
                        if rising {
                            assert!(d.z >= 0.);
                        }
                    }
                    assert!(rising);
                }
                samples += 1;
            }
            if (0.54..0.635).contains(&t) {
                late = late.max(s.w[1].point[TIP].y - s.a[1].y);
            }
        }
        assert!(
            samples > 0 && late > early + 0.65 && early > 0.,
            "rate {hz} Hz, reaches {early} then {late}"
        );
        assert!(s.p.settled());
        assert_eq!(s.starts, [1, 1]);
    }
}

#[test]
fn alignment_requires_a_shared_transverse_flick_and_similar_timing() {
    let l = Sweep {
        forward: F,
        direction: unit(F + U * 0.8),
        speed: 2.,
    };
    let weight = |d, delay| {
        Sweep::alignment(
            [
                l,
                Sweep {
                    direction: unit(d),
                    ..l
                },
            ],
            delay,
        )
    };
    assert!(weight(F + U * 0.6 + R * 0.1, 0.05) > 0.99);
    assert_eq!(weight(F - U * 0.8, 0.), 0.);
    assert_eq!(weight(F + R * 0.8, 0.), 0.);
    assert_eq!(weight(F, 0.), 0.);
    assert_eq!(weight(l.direction, 0.32), 0.);
    assert!((0.05..0.95).contains(&weight(l.direction, 0.20)));
}

#[test]
fn moving_the_player_does_not_drag_the_parallel_bend() {
    let mut a = Sim::new(90);
    let mut b = Sim::new(90);
    let carry = v3(0.018, 0.01, -0.009);
    for k in 0..53 {
        let v = if k < 19 { F * 2. + U * 2.4 } else { ZERO };
        a.step([v; 2]);
        b.a = a.a.map(|p| p + carry * ((k + 1) as f32));
        let [l, r] = &mut b.w;
        b.p.tracked(
            [l, r],
            b.a,
            [true; 2],
            F,
            b.dt,
            carry,
            5.,
            Settings::DEFAULT,
            b.a,
        );
        for i in 0..2 {
            for j in 0..COUNT {
                let diff = (a.w[i].point[j] - a.a[i]) - (b.w[i].point[j] - b.a[i]);
                assert!(length(diff) < 0.0001);
            }
        }
    }
    assert_eq!(a.starts, [1, 1]);
}

#[test]
fn a_widely_spaced_passive_hand_keeps_the_crown_connected_and_in_reach() {
    let mut s = Sim::new(90);
    s.a = [v3(-0.74, 0.44, 1.3), v3(0.74, 0.44, 1.3)];
    s.drive([ZERO; 2], 0.3);
    s.drive([R * (-2.9), ZERO], 0.13);
    for _ in 0..50 {
        s.step([ZERO; 2]);
        for i in 0..2 {
            assert!(s.w[i].point.iter().all(|p| length(*p - s.a[i]) <= 5.001));
        }
    }
}

#[test]
fn one_hand_steers_a_single_connected_crown() {
    let mut worst = 0f32;
    for hz in HZ {
        for i in 0..2 {
            for n in 0..36 {
                let rad = (n as f32 * 10. + 3.).to_radians();
                let dir = R * cos(rad) + U * sin(rad);
                let mut vel = [ZERO; 2];
                vel[i] = dir * 2.8;
                let mut s = Sim::new(hz);
                s.drive(vel, 0.132);
                s.drive([ZERO; 2], 0.146);
                assert_eq!(s.starts[i], 1);
                assert_eq!(s.starts[1 - i], 0);
                assert!(!s.p.flight.split && !s.p.casting(1 - i));
                let tip = s.w[i].point[TIP] - s.a[i];
                let screen = tip - F * dot(tip, F);
                assert!(length(screen) > 1.7);
                let error = (screen.x * dir.z - screen.z * dir.x)
                    .abs()
                    .atan2(dot(dir, screen))
                    .to_degrees();
                worst = worst.max(error);
                s.drive([ZERO; 2], 0.5);
                assert!(s.p.settled());
                assert!(length(s.w[i].point[TIP] - s.p.mid) < 1e-5);
            }
        }
    }
    assert!(worst < 2., "peak error {worst} degrees");
}

#[test]
fn the_two_strands_fade_independently_without_opening_mesh_seams() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        s.drive([R * 2.9, ZERO], 0.13);
        s.drive([ZERO, U * 2.8], 0.11);
        let mut faded = false;
        for _ in 0..hz {
            s.step([ZERO; 2]);
            let gains = [0, 1].map(|i| {
                let mut pts = s.w[i].point;
                let gain = s.p.render(i, true, &mut pts);
                for k in [11, 20, 28, 37] {
                    assert_eq!(pts[k], pts[k + 1]);
                    assert_eq!(gain[k], gain[k + 1]);
                }
                gain[TIP]
            });
            faded |= gains[0] < 0.1 && gains[1] > 0.9;
            if s.p.settled() {
                assert_eq!(gains, [1.; 2]);
            }
        }
        assert!(faded && s.p.settled(), "rate {hz} Hz");
    }
}

#[test]
fn two_independent_diagonals_cross_without_a_preset() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        let d = [unit(R + U * 0.68), unit(R * (-1.) + U * 1.17)];
        s.drive(d.map(|v| v * 2.7), 0.133);
        s.drive([ZERO; 2], 0.134);
        assert!(s.p.flight.split);
        assert_eq!(s.starts, [1, 1]);
        assert!(s.w[0].point[TIP].x > s.w[1].point[TIP].x);
        for i in 0..2 {
            for p in s.w[i].point {
                let q = p - s.a[i];
                assert!((q.x * d[i].z - q.z * d[i].x).abs() < 0.0001);
            }
        }
        s.drive([ZERO; 2], 0.50);
        assert!(s.p.settled() && !s.p.flight.split);
    }
}

#[test]
fn recovery_is_not_a_forward_launch_but_a_level_reversal_chains() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        s.drive([ZERO, F * (-2.3)], 0.16);
        assert_eq!(s.starts, [0, 0], "backward from rest at {hz} Hz");
        s.drive([ZERO; 2], 0.2);
        s.drive([ZERO, F * 2.9], 0.15);
        s.drive([ZERO, R * 0.9 - F * 2.9], 0.17);
        s.drive([ZERO; 2], 0.53);
        assert_eq!(s.starts, [0, 1], "forward/back at {hz} Hz");
        let mut s = Sim::new(hz);
        let d = unit(R * (-1.) + U * 0.46) * 3.2;
        s.drive([ZERO, d], 0.16);
        let before = s.w[1].point[TIP];
        let mut chained = false;
        for _ in 0..(0.18 / s.dt).round() as usize {
            let old = s.w[1].point[TIP];
            s.step([ZERO, d * (-1.)]);
            if s.p.started(1) {
                assert!(length(old - s.w[1].point[TIP]) < 0.09);
                assert!(length(s.w[1].point[TIP] - s.a[1]) > 2.);
                chained = true;
            }
        }
        assert!(
            chained && length(before - s.a[1]) > 1.0,
            "missed chain at {hz} Hz"
        );
        assert_eq!(s.starts, [0, 2]);
        s.drive([ZERO; 2], 0.14);
        assert!(s.w[1].point[TIP].x > s.a[1].x);
        s.drive([ZERO; 2], 0.42);
        assert!(s.p.settled());
    }
}

#[test]
fn one_long_oblique_slice_cannot_rearm_itself() {
    for hz in HZ {
        let mut s = Sim::new(hz);
        s.drive([ZERO, U * 2.7 - F * 0.94], 0.37);
        assert_eq!(s.starts, [0, 1], "long slice at {hz} Hz");
    }
}

#[test]
fn delayed_second_hand_peels_smoothly() {
    let mut s = Sim::new(90);
    s.drive([R * 2.7, ZERO], 0.154);
    assert_eq!(s.starts, [1, 0]);
    for _ in 0..13 {
        let prev = s.w[1].point[TIP];
        s.step([ZERO, U * 2.7]);
        if s.p.started(1) {
            assert!(s.p.flight.split);
            assert!(length(s.w[1].point[TIP] - prev) < 0.05);
        }
    }
    assert_eq!(s.starts, [1, 1]);
    s.drive([ZERO; 2], 0.18);
    assert!(s.p.flight.split && !s.p.casting(0));
    s.drive([ZERO; 2], 0.42);
    assert!(s.p.settled());
}

#[test]
fn quiet_stretch_turn_and_tracking_loss_do_not_cast() {
    let mut s = Sim::new(90);
    s.drive([R * (-2.4), R * 2.4], 0.14);
    s.drive([ZERO; 2], 0.26);
    s.p.turning = true;
    s.drive([U * 2.7, U * (-2.7)], 0.14);
    s.p.turning = false;
    s.drive([R * 0.14, R * (-0.15)], 0.20);
    s.a[0] = s.a[0] + F;
    s.drive([ZERO; 2], 0.26);
    assert_eq!(s.starts, [0, 0]);
}

#[test]
#[ignore = "set CVR_WIRE_TRACE to a local Monowire CSV"]
fn replay_wrist_positions() {
    let trace = std::fs::read_to_string(std::env::var_os("CVR_WIRE_TRACE").unwrap()).unwrap();
    let mut s = Sim::new(90);
    let mut last = 0u64;
    let (mut n, mut solo, mut dual, mut chains) = (0, 0, 0, 0);
    let mut facing = F;
    for row in trace.lines().skip(1) {
        let v: Vec<_> = row.split(',').collect();
        if v.len() < 68 || v[12] != "46" || v[13] != "46" {
            last = 0;
            continue;
        }
        let ms = v[0].parse::<u64>().unwrap();
        let xyz = |k: usize| v[k].parse::<f32>().unwrap() * 0.001;
        let a = [v3(xyz(14), xyz(15), xyz(16)), v3(xyz(17), xyz(18), xyz(19))];
        let held = v[22].parse::<i32>().unwrap() > 128 && v[23].parse::<i32>().unwrap() > 128;
        if last == 0 || ms.saturating_sub(last) > 100 {
            s = Sim::new(90);
            s.w = [Wire::ZERO; 2];
            facing = F;
        }
        // These older captures have world-space wrists but no yaw. Use
        // the resting midpoint for a heading estimate, never a swing label.
        if v[43] == "1" && held {
            let center = (a[0] + a[1]) * 0.5;
            let flat = v3(center.x, center.y, 0.);
            if length(flat) > 0.18 {
                facing = unit(mix(facing, unit(flat), 0.24));
            }
        }
        let dt = ms.saturating_sub(last).clamp(2, 50) as f32 * 0.001;
        let active = s.p.strokes.each_ref().map(|j| j.age < STROKE_SECONDS);
        let [l, r] = &mut s.w;
        s.p.turning = v[66] == "1";
        s.p.tracked(
            [l, r],
            a,
            [held; 2],
            facing,
            dt,
            ZERO,
            5.,
            Settings::DEFAULT,
            a,
        );
        for i in 0..2 {
            if s.p.started(i) {
                if active[i] {
                    chains += 1;
                }
                if s.p.flight.split {
                    dual += 1;
                } else {
                    solo += 1;
                }
            }
            assert!(
                s.w[i]
                    .point
                    .iter()
                    .all(|&p| finite(p) && length(p - a[i]) < 5.5)
            );
        }
        n += 1;
        last = ms;
    }
    eprintln!(
        "wrist replay: {n} frames, {solo} linked starts, {dual} split starts, {chains} re-strikes"
    );
    assert!(n > 100 && solo + dual > 0);
}
