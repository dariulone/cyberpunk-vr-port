use super::*;

const F: Vec3 = v3(0., 1., 0.);
const HANDS: [Vec3; 2] = [v3(-0.35, 0., 1.2), v3(0.35, 0., 1.2)];
struct Sim {
    p: Pair,
    w: [Wire; 2],
    cfg: Settings,
    h: f32,
    casts: usize,
}
impl Sim {
    fn new(hz: u32) -> Self {
        Self {
            p: Pair::NEW,
            w: [Wire::ZERO; 2],
            cfg: Settings::DEFAULT,
            h: 1. / hz as f32,
            casts: 0,
        }
    }
    fn step(&mut self, a: [Vec3; 2], held: [bool; 2], carry: Vec3) {
        let [l, r] = &mut self.w;
        self.p
            .tracked([l, r], a, held, F, self.h, carry, 5., self.cfg, a);
        if self.p.started(0) || self.p.started(1) {
            self.casts += 1;
        }
        for (i, w) in self.w.iter().enumerate() {
            assert_eq!(w.point[0], a[i]);
            for &point in &w.point {
                assert!(finite(point) && length(point - a[i]) <= 5.01);
            }
        }
    }
    fn gap(&self) -> f32 {
        length(self.w[0].point[45] - self.w[1].point[45])
    }
}
#[test]
fn wrist_rotation_and_jitter_do_not_cast() {
    for hz in [45, 90, 144] {
        let mut s = Sim::new(hz);
        for i in 0..180 {
            let sign = if i % 2 == 0 { 1. } else { -1. };
            let [l, r] = &mut s.w;
            s.p.tracked(
                [l, r],
                HANDS.map(|v| v + F * (sign * 0.08)),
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
    for hz in [72, 90, 120] {
        for sign in [-1., 1.] {
            let mut s = Sim::new(hz);
            let mut cast = false;
            let mut a = HANDS;
            for i in 0..220 {
                a[1].x = HANDS[1].x + sign * 2.4 * s.h * (i as f32 - 36.).clamp(0., 12.);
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
fn retired_options_do_not_change_motion_or_discard_tuning() {
    let custom = "quick_draw=1\ntempo=1.365\nreach=0.7\nfar_width=7";
    let cfg = Settings::parse(custom).unwrap();
    for old in [
        "deploy=grips",
        "deploy=triggers",
        "native_pose=0",
        "scissors=lunge",
        "record=1",
        "style=original\nmode=independent",
    ] {
        assert_eq!(Settings::parse(&format!("{old}\n{custom}")), Some(cfg));
        assert_eq!(Settings::parse(&format!("{custom}\n{old}")), Some(cfg));
    }
    assert!(cfg.quick_draw);
    assert!(
        !Settings::parse("deploy=grips\nquick_draw=0")
            .unwrap()
            .quick_draw
    );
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
            assert_eq!(s.p.strokes[1].travel, 0.);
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
fn fresh_installs_and_reset_use_the_same_speed() {
    let ini = include_str!("../../../../../mods/config/monowire.ini");
    assert_eq!(Settings::parse(ini).unwrap().tempo, Settings::DEFAULT.tempo);
    assert_eq!(Settings::parse("tempo=0.912").unwrap().tempo, 0.912);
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
fn deployment_requires_both_triggers() {
    for hz in [45, 90, 144] {
        let mut s = Sim::new(hz);
        for _ in 0..30 {
            s.step(HANDS, [true, false], ZERO);
        }
        assert_eq!(s.w[0].deployed, 0.);
        for _ in 0..30 {
            s.step(HANDS, [true, true], ZERO);
        }
        assert!(s.gap() < 0.0001);
        for _ in 0..hz / 5 {
            s.step(HANDS, [false, true], ZERO);
        }
        assert_eq!((s.w[0].deployed, s.w[1].deployed), (0., 0.));
    }
}
#[test]
fn spread_is_a_hold() {
    for hz in [45, 90, 144] {
        let mut s = Sim::new(hz);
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
fn carry_and_tracking_reset() {
    for hz in [72, 90, 120] {
        let mut s = Sim::new(hz);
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
