//! Visual paths for a pair of filaments. Combat continues to use the solver points.
use super::{Pair, ease, mix};
use crate::wire::{COUNT, Vec3, length, unit};

// Preserve near-field exposure and increase the projected area of the emissive core.
pub fn width(distance: f32, peak: f32) -> f32 {
    if !distance.is_finite() {
        return 1.;
    }
    // For the 2.6 mm core hold angular diameter beyond 1.4 m, up to 6 m.
    // Values up to 4.5 cap the boost for a thinner appearance.
    if peak > 4.5 {
        let scale = (distance.min(6.) * (peak * 0.25)).max(1.);
        return 1. + (scale - 1.) * ease((distance - 0.95) / 0.45);
    }
    let d = (distance - 0.95).max(0.);
    1. + (peak - 1.) * (0.30 * ease(d / 1.05) + 0.70 * ease((d - 0.72) / 2.25))
}
pub fn radial(width: f32, axis: Vec3) -> [f32; 3] {
    [axis.x, axis.y, axis.z].map(|v| 1. + (width - 1.) * (1. - v * v).clamp(0., 1.))
}

// Coincident end rings on the two sides of a mesh boundary share one distance.
fn ring(i: usize) -> usize {
    i - usize::from(i > 11) - usize::from(i > 20) - usize::from(i > 28) - usize::from(i > 37)
}

// Redistribute the unchanged thread over all five strips, duplicating seams.
pub fn hint_shape(
    slot: Vec3,
    out: Vec3,
    along: Vec3,
    pts: &mut [Vec3; COUNT],
    gain: &mut [f32; COUNT],
) {
    for i in 0..COUNT {
        let k = ring(i);
        let t = k as f32 / 41.;
        pts[i] = slot + out * (0.029 * t - 0.012 * t * t) + along * (0.025 * t * t);
        gain[i] = 0.56 - 0.22 * ease((t - 0.66) / 0.34);
    }
}

// Exact strand from the pinch through the midpoint, with matching seam
// rings and a small overlap so the two end caps do not open a center gap.
pub fn taut_filament(anchor: Vec3, mid: Vec3, pts: &mut [Vec3; COUNT]) {
    let half = mid - anchor;
    let end = mid + unit(half) * length(half).min(0.0015);
    for i in 5..COUNT {
        let n = ring(i) - 5;
        pts[i] = mix(anchor, end, n as f32 / 36.);
    }
}

pub(super) const TIP_SEGMENTS: usize = 6;
pub(super) const CROWN_INSET: f32 = 0.31;

// Reserve the wrist and palm samples and fit the visible span by arc length.
// Leave the paired cubic samples intact so both arms arrive at the join equally.
pub fn fit_lead(src: &[Vec3; COUNT], shown: &mut [Vec3; COUNT], lead: usize, curved: bool) {
    let end = COUNT - 1 - if curved { TIP_SEGMENTS } else { 0 };
    debug_assert!(lead < end);
    let mut arc = [0.0f32; COUNT];
    for i in 1..=end {
        arc[i] = arc[i - 1] + length(src[i] - src[i - 1]);
    }
    let mut i = 1usize;
    for k in lead..end {
        let s = arc[end] * (k - lead) as f32 / (end - lead) as f32;
        while i < end && arc[i] < s {
            i += 1;
        }
        let span = arc[i] - arc[i - 1];
        let f = if span > 1e-6 {
            ((s - arc[i - 1]) / span).clamp(0., 1.)
        } else {
            0.
        };
        shown[k] = mix(src[i - 1], src[i], f);
    }
    shown[end..].copy_from_slice(&src[end..]);
}

// Replace just the distal six segments per side with two cubic arcs. Both
// arrive at the same point with equal, opposite derivatives, at the shared tip.
pub(super) fn round_tip(arms: &mut [[Vec3; COUNT]; 2]) {
    const TIP: usize = COUNT - 1;
    const BASE: usize = TIP - TIP_SEGMENTS;
    let a = arms[0][BASE];
    let b = arms[1][BASE];
    let tips = [arms[0][TIP], arms[1][TIP]];
    let span = length(b - a);
    let extent = length(tips[0] - a) + length(tips[1] - b);
    if extent < 0.005 || span < 0.001 {
        return;
    }
    let center = mix((tips[0] + tips[1]) * 0.5, (a + b) * 0.5, CROWN_INSET);
    let tangent = (b - a) * 0.236;
    for (side, p) in arms.iter_mut().enumerate() {
        let start = p[BASE];
        let entry = start - p[BASE - 1];
        let control =
            start + entry * (0.38 * length(center - start) / length(entry).max(0.0001)).min(2.5);
        let exit = if side == 0 {
            center - tangent
        } else {
            center + tangent
        };
        for j in BASE + 1..=TIP {
            let t = (j - BASE) as f32 / (TIP - BASE) as f32;
            // Spend more joints around the crown where screen-space curvature peaks.
            let t = t + 0.48 * t * t * (1. - t);
            let u = 1. - t;
            let arc = start * (u * u * u)
                + control * (3. * u * u * t)
                + exit * (3. * u * t * t)
                + center * (t * t * t);
            p[j] = arc;
        }
    }
}

impl Pair {
    // The mesh has four duplicated end rings. Resample each strip and keep
    // both vertices of a seam coincident even during a split or a fade.
    pub fn render(&self, side: usize, active: bool, pts: &mut [Vec3; COUNT]) -> [f32; COUNT] {
        let mut gain = [1.; COUNT];
        let old = *pts;
        // Put both cut rings on the same position in continuous poses.
        for (lo, hi, a, b) in [(12, 28, 11., 28.), (29, 45, 28., 45.)] {
            for j in lo..=hi {
                let t = a + (b - a) * ((j - lo) as f32 / 16.);
                let k = (t as usize).min(44);
                pts[j] = mix(old[k], old[k + 1], t - k as f32);
            }
        }
        pts[COUNT - 1] = old[COUNT - 1];
        if active && !self.drawing {
            self.tint_split(side, &mut gain);
        }
        for j in [20, 37] {
            let p = mix(pts[j], pts[j + 1], 0.5);
            pts[j] = p;
            pts[j + 1] = p;
        }
        for j in [11, 20, 28, 37] {
            gain[j + 1] = gain[j];
        }
        gain
    }
}
