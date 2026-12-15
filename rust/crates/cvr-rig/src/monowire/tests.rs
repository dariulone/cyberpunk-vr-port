use super::render::soften_bends;
use super::*;

const F: Vec3 = v3(0., 1., 0.);
const HANDS: [Vec3; 2] = [v3(-0.35, 0., 1.2), v3(0.35, 0., 1.2)];
struct Sim {
    p: Pair,
    w: [Wire; 2],
    cfg: Settings,
    h: f32,
    fixture: Option<Motion>,
    casts: usize,
}
impl Sim {
    fn new(hz: u32) -> Self {
        Self {
            p: Pair::NEW,
            w: [Wire::ZERO; 2],
            cfg: Settings::DEFAULT,
            h: 1. / hz as f32,
            fixture: None,
            casts: 0,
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
            .tracked([l, r], a, [F; 2], held, F, self.h, carry, 5., self.cfg, a);
        if self.p.started(0) || self.p.started(1) {
            self.casts += 1;
            if let Some(motion) = self.fixture {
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
        for vanish in [false, true] {
            let mut sim = Sim::for_motion(Motion::Scissors, hz);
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
                        assert!((q[12].x / q[12].y).abs() > 1.1 && (q[45].x / q[45].y).abs() > 1.1);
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
            repeats += usize::from(last == p.decision.motion);
            let i = MOTIONS
                .iter()
                .position(|&motion| motion == p.decision.motion)
                .unwrap();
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
                        sim.p.decision.shape = SwingShape::measured(motion, dir.x, dir.z, 1., 0.3);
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
                        let gain = strips[i].render(&sim.p, sim.cfg, i, true, a[i], &mut shown[i]);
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
    println!(
        "{swings} swings, {samples} launch samples, reversals over 120 degrees: {before} -> {after}"
    );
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
                if sim.casts != 0 {
                    assert_eq!(sim.casts, 1);
                    if choice.is_none() {
                        assert_eq!(sim.p.lead_hand, Some(lead));
                    }
                    assert_eq!(sim.p.decision.motion, Motion::Horizontal);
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
            assert_eq!(sim.casts, 0);
        }
    }
}

#[test]
fn retired_options_do_not_change_motion_or_discard_tuning() {
    let custom = "deploy=triggers\nquick_draw=1\ntempo=1.365\nreach=0.7\nfar_width=7";
    let cfg = Settings::parse(custom).unwrap();
    for old in [
        "native_pose=0",
        "scissors=lunge",
        "record=1",
        "style=original\nmode=independent",
    ] {
        assert_eq!(Settings::parse(&format!("{old}\n{custom}")), Some(cfg));
        assert_eq!(Settings::parse(&format!("{custom}\n{old}")), Some(cfg));
    }
    assert!(draw::enabled(cfg));
    assert_eq!((cfg.tempo, cfg.reach, cfg.far_width), (1.365, 0.7, 7.));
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
            assert_eq!(s.casts, 0);
            assert_eq!(s.p.distance(1), 0.);
            assert_eq!(s.w[1].deployed, 1.);
        }
        s.p.turning = false;
        for _ in 0..hz / 3 {
            s.step(a, [true; 2], ZERO);
            assert_eq!(s.casts, 0);
        }
        for _ in 0..hz / 6 {
            a[1].x += 2.6 * s.h;
            s.step(a, [true; 2], ZERO);
        }
        assert_eq!(s.casts, 1);
        let age = s.p.strokes[1].age;
        s.p.turning = true;
        a[1].x -= 0.5;
        s.step(a, [true; 2], ZERO);
        assert!(s.p.strokes[1].age > age && s.p.strokes[1].age < 0.62);
        assert_eq!(s.casts, 1);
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
            assert!(sim.gap() < 0.0001 && sim.casts == 0);
        }
        assert!(pickup.ready && pickup.start(ZERO, F) == F);
        for k in 0..hz / 5 {
            sim.step(
                [ZERO, v3(0.66, k as f32 * sim.h * 2.6, 0.)],
                [true; 2],
                ZERO,
            );
        }
        assert_ne!(sim.casts, 0);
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
                        let g =
                            sections[side].render(&sim.p, sim.cfg, side, true, a[side], &mut shown);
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
fn sweep_seams_and_blackout() {
    for motion in MOTIONS {
        let mut s = Sim::for_motion(motion, 90);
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
    assert!(Settings::parse("quick_draw=0").is_some_and(|s| !s.quick_draw));
    assert!(Settings::parse("quick_draw=2").is_none());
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
            println!("{motion:?} {hz}Hz peak {peak:.2} m, follow {after:.2} m, x {arc_width:?}");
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
        s.p.tracked(
            [l, r],
            HANDS,
            [F; 2],
            [true, true],
            F,
            f32::NAN,
            ZERO,
            5.,
            s.cfg,
            HANDS,
        );
        assert!(!s.w[0].valid && !s.w[1].valid);
    }
}
