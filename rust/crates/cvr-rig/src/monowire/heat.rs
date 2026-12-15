//! Rendered filament snapshots and pure world-contact checks for transient marks.
//! No world calls or allocations from the animation worker.
use crate::wire::{COUNT, Plane, Vec3, dot, finite, length, unit, v3};
use std::sync::{Mutex, atomic::AtomicBool};
use std::time::Instant;

pub static ENABLED: AtomicBool = AtomicBool::new(false);
static LATEST: Mutex<Option<Frame>> = Mutex::new(None);
#[derive(Clone, Copy)]
pub struct Frame {
    pub epoch: u32,
    pub swing: u32,
    pub time: Instant,
    pub valid: [bool; 2],
    pub arms: [[Vec3; COUNT]; 2],
    // A previous physics plane is a search hint only. The game thread must
    // verify the current surface, material and both ends of a mark.
    near: [Option<(usize, Vec3, Vec3)>; 2],
}
impl Frame {
    pub fn new(epoch: u32, swing: u32) -> Self {
        Self {
            epoch,
            swing,
            time: Instant::now(),
            valid: [false; 2],
            arms: [[Vec3::default(); COUNT]; 2],
            near: [None; 2],
        }
    }

    pub fn capture(&mut self, side: usize, shown: [Vec3; COUNT], planes: &[Plane; COUNT]) {
        if side >= 2 {
            return;
        }
        self.arms[side] = shown;
        self.valid[side] = true;
        self.near[side] = None;
        let first = super::visible_start(&shown);
        let mut best = 0.18 * 0.18;
        // Folding and resampling move the rendered joints, so locate the
        // nearest visible point instead of borrowing the physics joint index.
        for plane in planes {
            if !plane.valid
                || !finite(plane.position)
                || !(0.8..1.2).contains(&length(plane.normal))
            {
                continue;
            }
            let n = unit(plane.normal);
            // The plane can meet the interior of a long visible segment even
            // when neither of its joints is near the surface.
            for i in first + 1..COUNT {
                let a = shown[i - 1];
                let edge = shown[i] - a;
                let towards = plane.position - a;
                let normal_step = dot(edge, n);
                let u = if normal_step.abs() > 0.0001 {
                    dot(towards, n) / normal_step
                } else {
                    dot(towards, edge) / dot(edge, edge).max(1e-10)
                };
                let p = a + edge * u.clamp(0., 1.);
                let d = p - plane.position;
                let distance2 = dot(d, d);
                if distance2 < best
                    && dot(n, d).abs() <= CONTACT_GAP
                    && length(p - shown[5]) >= 0.27
                {
                    best = distance2;
                    self.near[side] = Some((i, n, p));
                }
            }
        }
    }
}
pub fn publish(frame: Frame) {
    if frame.valid == [true, true] {
        if let Ok(mut q) = LATEST.try_lock() {
            *q = Some(frame);
        }
    }
}
pub fn take() -> Option<Frame> {
    LATEST.try_lock().ok()?.take()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Surface {
    Metal,
    Solid,
}
impl Surface {
    pub fn from_material(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        let any = |words: &[&str]| words.iter().any(|w| lower.contains(w));
        if any(&[
            "water",
            "glass",
            "flesh",
            "blood",
            "body",
            "skin",
            "ragdoll",
            "cloth",
            "fabric",
            "grass",
            "foliage",
            "leaves",
            "bush",
            "tree",
            "invisible",
            "trigger",
            "barrier",
            "blocker",
            "smoke",
            "liquid",
            "mud",
            "sand",
            "soil",
            "snow",
            "hologram",
            "paper",
            "carpet",
            "rubber",
            "gravel",
            "dirt",
            "chainlink",
            "fence",
            "grate",
        ]) {
            None
        } else if any(&[
            "metal", "steel", "iron", "alumin", "chrome", "copper", "titanium", "brass",
        ]) {
            Some(Self::Metal)
        } else {
            Some(Self::Solid)
        }
    }
    pub fn half(self) -> f32 {
        if self == Self::Metal { 0.108 } else { 0.06912 }
    }
    pub fn level(self, age: f32) -> Option<usize> {
        let t = if self == Self::Metal { age } else { age * 1.35 };
        let index = if t < 0.20 {
            0
        } else if t < 0.51 {
            1
        } else if t < 0.84 {
            2
        } else if t < 1.20 {
            3
        } else if t < 1.80 {
            4
        } else {
            return None;
        };
        Some(index.max(if self == Self::Metal { 0 } else { 1 }))
    }
}
#[derive(Clone, Copy)]
pub struct Hit {
    pub point: Vec3,
    pub normal: Vec3,
    pub surface: Surface,
}
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub point: Vec3,
    pub normal: Vec3,
    pub along: Vec3,
    pub surface: Surface,
    pub long: bool,
}
// Matches the two additional X scales baked into the heat archive.
const LONG_SCALE: f32 = 1.65;
#[cfg(test)]
impl Mark {
    fn length_m(&self) -> f32 {
        self.surface.half() * 2. * if self.long { LONG_SCALE } else { 1. }
    }
}
// Physics clears the surface by 8 mm. Allow 4 mm for the rendered skin.
const CONTACT_GAP: f32 = 0.012;
pub const BUDGET: usize = 28;
const ZERO: Vec3 = v3(0., 0., 0.);
fn project(d: Vec3, n: Vec3) -> Vec3 {
    d - n * dot(d, n)
}

/// Require a verified brush, a visible segment crossing, or a short sweep
/// between samples. All three require support under both ends of the strip.
pub fn scan(
    frame: &Frame,
    old: Option<&Frame>,
    side: usize,
    recent: &[Vec3],
    mut ray: impl FnMut(Vec3, Vec3) -> Option<Hit>,
) -> (Option<Mark>, usize) {
    let mut rays = 0usize;
    let mut cast = |a: Vec3, b: Vec3| -> Option<Hit> {
        if rays >= BUDGET || !finite(a) || !finite(b) {
            return None;
        }
        let d = b - a;
        if !(0.001..=5.).contains(&length(d)) {
            return None;
        }
        rays += 1;
        let mut h = ray(a, b)?;
        if !finite(h.point) || !finite(h.normal) || !(0.8..1.2).contains(&length(h.normal)) {
            return None;
        }
        h.normal = unit(h.normal);
        if dot(h.normal, d) > 0. {
            h.normal = h.normal * (-1.);
        }
        let t = dot(h.point - a, d) / dot(d, d);
        if !(-0.02..=1.02).contains(&t) || length(h.point - (a + d * t)) > 0.009 {
            return None;
        }
        Some(h)
    };
    let old = old.filter(|p| {
        p.swing == frame.swing && p.epoch != frame.epoch && p.time.elapsed().as_millis() < 110
    });
    if side >= frame.arms.len() {
        return (None, 0);
    }
    let accept = |arm: usize,
                  k: usize,
                  h: Hit,
                  cast: &mut dyn FnMut(Vec3, Vec3) -> Option<Hit>|
     -> Option<Mark> {
        let p = &frame.arms[arm];
        let clearance = if h.surface == Surface::Metal {
            0.26
        } else {
            0.20
        };
        if length(h.point - p[5]) < 0.26 || recent.iter().any(|&v| length(v - h.point) < clearance)
        {
            return None;
        }
        let n = h.normal;
        let drift = old
            .filter(|prev| prev.valid[arm])
            .map_or(ZERO, |prev| project(p[k] - prev.arms[arm][k], n));
        let tangent = project(
            p[(k + 1).min(COUNT - 1)] - p[k.saturating_sub(1).max(super::visible_start(p))],
            n,
        );
        let travel = length(drift);
        let moving = finite(drift) && (0.008..1.6).contains(&travel);
        let along = if moving { drift } else { tangent };
        if !finite(along) || length(along) < 0.002 {
            return None;
        }
        let along = unit(along);
        // Always validate the short footprint first. Extend only on a real
        // sweep, never on a stationary touch. A corner or an exhausted ray
        // budget simply leaves the shorter, already supported stroke.
        let mut supported = |half: f32| {
            [-1., 1.].into_iter().all(|sign| {
                let tip = h.point + along * (sign * half);
                cast(tip + n * 0.025, tip - n * 0.025).is_some_and(|other| {
                    other.surface == h.surface
                        && dot(n, other.normal) > 0.985
                        && length(other.point - tip) < 0.002
                })
            })
        };
        let half = h.surface.half();
        if !supported(half) {
            return None;
        }
        let long = moving && travel >= 0.105 && supported(half * LONG_SCALE);
        Some(Mark {
            point: h.point,
            normal: n,
            along,
            surface: h.surface,
            long,
        })
    };

    let order = [side, 1 - side];
    // The collision solver deliberately holds the wire just outside walls.
    // Probe through this clearance, never paint from a cached plane alone.
    for arm in order {
        if let Some((k, n, p)) = frame.near[arm].filter(|_| frame.valid[arm]) {
            if let Some(h) = cast(p + n * 0.025, p - n * 0.025) {
                if length(h.point - p) <= CONTACT_GAP && dot(h.normal, n) > 0.96 {
                    if let Some(m) = accept(arm, k, h, &mut cast) {
                        return (Some(m), rays);
                    }
                }
            }
        }
    }
    for arm in order {
        if !frame.valid[arm] {
            continue;
        }
        let p = &frame.arms[arm];
        for i in (super::visible_start(p)..COUNT - 1).step_by(5) {
            let end = (i + 5).min(COUNT - 1);
            if cast(p[i], p[end]).is_none() {
                continue;
            }
            for k in i..end {
                if let Some(h) = cast(p[k], p[k + 1]) {
                    if let Some(m) = accept(arm, k, h, &mut cast) {
                        return (Some(m), rays);
                    }
                }
            }
        }
    }
    // A fast swing can enter and leave a thin surface between two scans.
    // Spend only the remaining ray budget, alternating the first arm.
    if let Some(prev) = old {
        for k in [42, 33, 24, 15] {
            for arm in order {
                if !frame.valid[arm] || !prev.valid[arm] {
                    continue;
                }
                let a = prev.arms[arm][k];
                let b = frame.arms[arm][k];
                if !(0.012..0.85).contains(&length(b - a)) {
                    continue;
                }
                if let Some(h) = cast(a, b) {
                    if let Some(m) = accept(arm, k, h, &mut cast) {
                        return (Some(m), rays);
                    }
                }
            }
        }
    }
    (None, rays)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn arm() -> Frame {
        let mut f = Frame::new(1, 1);
        f.valid[0] = true;
        f.arms[0] = std::array::from_fn(|i| v3(i as f32 * 0.043, 0., 1.013 - i as f32 * 0.05));
        f
    }
    fn wall(a: Vec3, b: Vec3) -> Option<Hit> {
        if a.z < 0. || b.z > 0. || a.z == b.z {
            return None;
        }
        Some(Hit {
            point: a + (b - a) * (a.z / (a.z - b.z)),
            normal: v3(0., 0., 1.),
            surface: Surface::Metal,
        })
    }
    #[test]
    fn rejects_invalid_arm_before_indexing() {
        let (mark, rays) = scan(&arm(), None, usize::MAX, &[], wall);
        assert!(mark.is_none());
        assert_eq!(rays, 0);
    }
    #[test]
    fn marks_lie_on_a_supported_surface() {
        let f = arm();
        let (mark, n) = scan(&f, None, 0, &[], wall);
        let m = mark.unwrap();
        assert!(m.point.z.abs() < 1e-5 && dot(m.along, m.normal).abs() < 1e-5 && n <= BUDGET);
        assert!(scan(&f, None, 0, &[m.point], wall).0.is_none());
        assert!(scan(&f, None, 0, &[], |_, _| None).0.is_none());
        assert!(
            scan(&f, None, 0, &[], |a, b| wall(a, b)
                .filter(|h| h.point.x < m.point.x + 0.04))
            .0
            .is_none()
        );
        assert!(
            scan(&f, None, 0, &[], |a, b| wall(a, b)
                .map(|h| Hit { normal: ZERO, ..h }))
            .0
            .is_none()
        );
    }
    #[test]
    fn only_a_real_segment_can_leave_a_mark() {
        let mut f = arm();
        f.arms[0][20].y = 0.5;
        f.arms[0][21].y = 0.5;
        let (mark, n) = scan(&f, None, 0, &[], |a, b| {
            wall(a, b).filter(|h| h.point.y.abs() < 0.45)
        });
        assert!(mark.is_none() && n <= BUDGET);
        let (_, n) = scan(&f, None, 0, &[ZERO], |a, b| {
            Some(Hit {
                point: (a + b) * 0.5,
                normal: v3(0., 0., 1.),
                surface: Surface::Solid,
            })
        });
        assert!(n <= BUDGET);
    }
    #[test]
    fn resting_clearance_needs_a_current_surface_and_both_ends() {
        let mut f = arm();
        let mut planes = [Plane::default(); COUNT];
        let normal = v3(0., 0., 1.);
        planes[21] = Plane {
            valid: true,
            position: v3(0.90, 0., 0.),
            normal,
        };
        let shown = std::array::from_fn(|i| v3(i as f32 * 0.045, 0., 0.008));
        f.capture(0, shown, &planes);
        let (mark, rays) = scan(&f, None, 1, &[], wall);
        let point = mark.unwrap().point;
        assert!(point.z.abs() < 1e-5 && (point.x - 0.90).abs() < 0.001 && rays <= BUDGET);
        assert!(scan(&f, None, 0, &[point], wall).0.is_none());
        assert!(scan(&f, None, 0, &[], |_, _| None).0.is_none());
        assert!(
            scan(&f, None, 0, &[], |a, b| wall(a, b)
                .filter(|h| h.point.x < 0.92))
            .0
            .is_none()
        );
        f.capture(0, shown.map(|p| p + normal * 0.009), &planes);
        assert!(scan(&f, None, 0, &[], wall).0.is_none());
        // A stale plane on another object must not tag a distant wall.
        planes[21].position.x = 4.;
        f.capture(0, shown, &planes);
        assert!(scan(&f, None, 0, &[], wall).0.is_none());
    }
    #[test]
    fn no_heat_across_a_detached_diagonal() {
        let mut f = arm();
        let mut shown = std::array::from_fn(|i| v3(i as f32 * 0.06, 0., -0.3));
        shown[..12].fill(v3(0., 0., 0.3));
        let plane = Plane {
            valid: true,
            position: v3(0.36, 0., 0.),
            normal: v3(0., 0., 1.),
        };
        f.capture(0, shown, &[plane; COUNT]);
        assert!(scan(&f, None, 0, &[], wall).0.is_none());
        shown[12..25].iter_mut().for_each(|p| p.z = 0.3);
        f.capture(0, shown, &[Plane::default(); COUNT]);
        assert!(scan(&f, None, 0, &[], wall).0.is_some());
    }
    #[test]
    fn plane_finds_a_crossing_between_joints() {
        let mut f = arm();
        let mut planes = [Plane::default(); COUNT];
        planes[18] = Plane {
            position: v3(0.925, 0., 0.),
            normal: v3(0., 0., 1.),
            valid: true,
        };
        let mut shown = std::array::from_fn(|i| v3(i as f32 * 0.05, 0., 0.06));
        shown[19].z = -0.06;
        // The chord skips this dip, and both endpoints are outside the 12 mm clearance.
        f.capture(0, shown, &planes);
        let (mark, rays) = scan(&f, None, 0, &[], wall);
        assert!(rays == 3 && (mark.unwrap().point.x - 0.925).abs() < 0.001);
        assert!(scan(&f, None, 0, &[], |_, _| None).0.is_none());
    }
    #[test]
    fn short_sweep_uses_matching_frames_and_ignores_teleports() {
        let mut a = arm();
        a.arms[0] = std::array::from_fn(|i| v3(i as f32 * 0.045, 0., 0.12));
        let mut b = a;
        b.epoch += 1;
        b.arms[0] = a.arms[0].map(|p| p - v3(0., 0., 0.24));
        let (mark, rays) = scan(&b, Some(&a), 0, &[], wall);
        assert!(mark.is_some() && rays <= BUDGET);
        assert!(scan(&b, None, 0, &[], wall).0.is_none());
        a.swing += 1;
        assert!(scan(&b, Some(&a), 0, &[], wall).0.is_none());
        a.swing = b.swing;
        a.time -= std::time::Duration::from_millis(140);
        assert!(scan(&b, Some(&a), 0, &[], wall).0.is_none());
        a.time = Instant::now();
        a.arms[0] = a.arms[0].map(|p| p + v3(0., 0., 2.));
        assert!(scan(&b, Some(&a), 0, &[], wall).0.is_none());
    }
    #[test]
    fn fast_grazes_extend_only_where_the_outer_tips_are_supported() {
        let f = arm();
        let base = scan(&f, None, 0, &[], wall).0.unwrap();
        assert!(!base.long && (base.length_m() - 0.216).abs() < 1e-5);
        let mut previous = f;
        previous.epoch += 1;
        previous.arms[0] = f.arms[0].map(|p| p - v3(0., 0.21, 0.));
        let (mark, rays) = scan(&f, Some(&previous), 0, &[], wall);
        let mark = mark.unwrap();
        assert!(mark.long && mark.along.y > 0.99 && rays <= BUDGET);
        assert!((mark.length_m() - 0.3564).abs() < 1e-5);
        let ledge = scan(&f, Some(&previous), 0, &[], |a, b| {
            wall(a, b).filter(|h| h.point.y < 0.13)
        });
        assert!(!ledge.0.unwrap().long && ledge.1 <= BUDGET);
        let mixed = scan(&f, Some(&previous), 0, &[], |a, b| {
            wall(a, b).map(|mut h| {
                if h.point.y < -0.13 {
                    h.surface = Surface::Solid;
                }
                h
            })
        });
        assert!(!mixed.0.unwrap().long);
        let stone = scan(&f, Some(&previous), 0, &[], |a, b| {
            wall(a, b).map(|h| Hit {
                surface: Surface::Solid,
                ..h
            })
        })
        .0
        .unwrap();
        assert!(stone.long && (stone.length_m() - 0.228096).abs() < 1e-5);
        previous.arms[0] = f.arms[0].map(|p| p - v3(0., 0.06, 0.));
        assert!(!scan(&f, Some(&previous), 0, &[], wall).0.unwrap().long);
    }

    #[test]
    fn surfaces_cool_and_soft_materials_are_skipped() {
        assert_eq!(
            Surface::from_material("painted_Steel"),
            Some(Surface::Metal)
        );
        assert_eq!(Surface::from_material("concrete"), Some(Surface::Solid));
        for name in ["glass", "water", "character_skin", "metal_fence", "grass"] {
            assert_eq!(Surface::from_material(name), None);
        }
        assert_eq!(Surface::Solid.level(0.), Some(1));
        assert_eq!(Surface::Metal.level(0.), Some(0));
        assert_eq!(Surface::Metal.level(0.9), Some(3));
        assert_eq!(Surface::Solid.level(0.9), Some(4));
        assert_eq!(Surface::Solid.level(1.33), Some(4));
        assert_eq!(Surface::Solid.level(1.34), None);
        assert_eq!(Surface::Metal.level(1.79), Some(4));
        assert_eq!(Surface::Metal.level(1.80), None);
    }
}
