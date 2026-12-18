//! Foveated variable-rate shading under engine stereo (rust/crates/cvr-render/src/rate_foveation.rs), formerly its
//! HLSL: the engine's own adaptive rate image made coarser in place, tile by tile -- 2x2 outside each eye's full-rate
//! centre, 4x4 outside its ring (mode 2), the coarsest rate on the hidden area's tiles -- each axis the coarser of the
//! engine's rate and the foveation's, so the engine's own coarse tiles stay coarse in the centre.
//!
//! Bindings (descriptor set 0): 0 the constants (b0, root constants), 1 the rate image (u0).
use spirv_std::glam::{vec2, UVec2, UVec3, UVec4, Vec2, Vec4};
use spirv_std::{spirv, Image};

type Rates = Image!(2D, format = r8ui, sampled = false);

/// b0: grid (tiles across, tiles down, the tile's size in pixels, the right eye's first pixel column or 0), mode (0 /
/// 1 2x2 outside the centre / 2 also 4x4 outside the ring; the coarsest rate's log2; the hidden test on; overwrite all
/// tiles when engine shading-rate compute is bypassed), and per eye in its own pixels: the full-rate centre and the
/// ring (left, top, right, bottom), the lens axis (x, y), the visible ellipse's radii (left, right, up, down) and the
/// FOV's rectangle.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Foveation {
    pub grid: UVec4,
    pub mode: UVec4,
    pub centre: [Vec4; 2],
    pub ring: [Vec4; 2],
    pub axis: [Vec4; 2],
    pub radii: [Vec4; 2],
    pub fov: [Vec4; 2],
}

/// Whether the tile [a, b) lies wholly outside the rectangle r (left, top, right, bottom).
fn outside(r: Vec4, a: Vec2, b: Vec2) -> bool {
    b.x <= r.x || a.x >= r.z || b.y <= r.y || a.y >= r.w
}
fn pick(k: &[Vec4; 2], eye: u32) -> Vec4 {
    if eye == 1 {
        k[1]
    } else {
        k[0]
    }
}

#[spirv(compute(threads(8, 8, 1)))]
pub fn foveate(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Foveation,
    #[spirv(descriptor_set = 0, binding = 1)] rates: &Rates,
) {
    if id.x >= k.grid.x || id.y >= k.grid.y {
        return;
    }
    let tile = k.grid.z as f32;
    let mut a = vec2(id.x as f32 * tile, id.y as f32 * tile);
    let mut b = a + vec2(tile, tile);
    let mut eye = 0u32;
    let mut seam_tile = false;
    if k.grid.w > 0 {
        let seam = k.grid.w as f32;
        if a.x < seam && b.x > seam {
            seam_tile = true;
        } else if a.x >= seam {
            eye = 1;
            a.x -= seam;
            b.x -= seam;
        }
    }
    let mut level = 0u32;
    if !seam_tile {
        if k.mode.x > 0 && outside(pick(&k.centre, eye), a, b) {
            level = if k.mode.x == 2 && outside(pick(&k.ring, eye), a, b) { 2 } else { 1 };
        }
        if k.mode.z != 0 {
            let mut hidden = outside(pick(&k.fov, eye), a, b);
            if !hidden {
                let axis = pick(&k.axis, eye);
                let radii = pick(&k.radii, eye);
                // the tile's point nearest the axis: an axis-aligned ellipse quadrant is nearest there
                let q = vec2(axis.x.max(a.x).min(b.x) - axis.x, axis.y.max(a.y).min(b.y) - axis.y);
                let r = vec2(if q.x < 0.0 { radii.x } else { radii.y }, if q.y < 0.0 { radii.z } else { radii.w });
                let n = vec2(q.x / r.x.max(1e-3), q.y / r.y.max(1e-3));
                hidden = n.x * n.x + n.y * n.y > 1.0;
            }
            if hidden {
                level = 2;
            }
        }
        level = level.min(k.mode.y);
    }
    let at = UVec2::new(id.x, id.y);
    if k.mode.w != 0 {
        let rate = (level << 2) | level;
        unsafe { rates.write(at, rate) };
        return;
    }
    if seam_tile || level == 0 {
        return;
    }
    let e: u32 = rates.read(at);
    let rate = ((e >> 2).max(level) << 2) | (e & 3).max(level);
    unsafe { rates.write(at, rate) };
}
