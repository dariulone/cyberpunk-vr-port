//! DLSS 5 Foveated Neural Rendering codec (`encode`, `decode`, `motion_shift`), exact Rust-GPU parity
//! with `fsr3_shaders::CODEC` and `fsr3_shaders::NR_MOTION_SHIFT`.
//!
//! Bindings (descriptor set 0):
//!   - 0 -> b0: 16 root constants (`Params`)
//!   - 1 -> t0: `Src` (game eye HDR output in `encode`, NR model output in `decode`, game MVs in `motion_shift`)
//!   - 2 -> t1: `Proxy` (what NR was shown, used by Ratio Resolve `decode`)
//!   - 3 -> u0: `Dst` (SDR proxy in `encode`, game eye HDR output in `decode`, shifted MVs in `motion_shift`)
//!   - 4 -> s0: `Linear` static clamp sampler (used by `decode` when `work < crop`)
use spirv_std::glam::{IVec2, UVec2, UVec3, Vec2, Vec3, Vec4};
#[cfg(target_arch = "spirv")]
use spirv_std::num_traits::Float;
use spirv_std::{spirv, Image, Sampler};

type Texture = Image!(2D, type = f32, sampled);
type Target = Image!(2D, format = rgba16f, sampled = false);
type OutPair = Image!(2D, format = rg16f, sampled = false);

const K_FLOOR: f32 = 0.05;

/// b0: 16 root 32-bit constants (exact layout shared by `Encode`, `Decode`, and `Shift`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Params {
    pub crop_w: u32,
    pub crop_h: u32,
    pub work_w: u32,
    pub work_h: u32,
    pub off_x: u32,
    pub off_y: u32,
    pub paper_white: f32,
    pub color_strength: f32,
    pub feather_x: f32,
    pub feather_y: f32,
    pub edges: u32,
    pub flags: u32,
    pub max_ratio: f32,
    pub pad0: u32,
    pub pad1: u32,
    pub pad2: u32,
}

#[inline(always)]
fn saturate(v: f32) -> f32 {
    if v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

#[inline(always)]
fn clamp_i32(v: i32, lo: i32, hi: i32) -> i32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

#[inline(always)]
fn encode1(v: f32) -> f32 {
    let c = saturate(v);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline(always)]
fn decode1(c: f32) -> f32 {
    let s = saturate(c);
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

#[inline(always)]
fn luma(c: Vec3) -> f32 {
    c.x * 0.2126 + c.y * 0.7152 + c.z * 0.0722
}

#[inline(always)]
fn positive(c: Vec3) -> Vec3 {
    Vec3::new(c.x.max(0.0), c.y.max(0.0), c.z.max(0.0))
}

#[inline(always)]
fn ramp(d: f32, f: f32) -> f32 {
    if f <= 0.0 {
        return 1.0;
    }
    let t = saturate(d / f);
    t * t * (3.0 - 2.0 * t)
}

#[inline(always)]
fn compress(raw_rgb: Vec3, pw: f32, reinhard: bool) -> Vec3 {
    let lin = positive(raw_rgb) / pw;
    if reinhard {
        return lin / (Vec3::ONE + lin);
    }
    let m = lin.x.max(lin.y.max(lin.z));
    if m > 1e-6 {
        lin / (m * m + 1.0).sqrt()
    } else {
        lin
    }
}

#[inline(always)]
fn tap(source: &Texture, centre: Vec2, span: Vec2, dx: f32, dy: f32, max_x: i32, max_y: i32, off_x: i32, off_y: i32, pw: f32, reinhard: bool) -> Vec3 {
    let px = clamp_i32((centre.x + dx * span.x).floor() as i32, 0, max_x) + off_x;
    let py = clamp_i32((centre.y + dy * span.y).floor() as i32, 0, max_y) + off_y;
    let s: Vec4 = source.fetch(IVec2::new(px, py));
    compress(Vec3::new(s.x, s.y, s.z), pw, reinhard)
}

#[spirv(compute(threads(8, 8, 1)))]
pub fn encode(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Params,
    #[spirv(descriptor_set = 0, binding = 1)] source: &Texture,
    #[spirv(descriptor_set = 0, binding = 3)] target: &Target,
) {
    if id.x >= k.work_w || id.y >= k.work_h {
        return;
    }
    let pw = k.paper_white.max(1e-4);
    let reinhard = (k.flags & 1) != 0;
    let same_size = (k.flags & 2) != 0;
    let c = if same_size {
        let s: Vec4 = source.fetch(UVec2::new(id.x + k.off_x, id.y + k.off_y));
        compress(Vec3::new(s.x, s.y, s.z), pw, reinhard)
    } else {
        let span = Vec2::new(k.crop_w as f32 / k.work_w as f32, k.crop_h as f32 / k.work_h as f32);
        let centre = (Vec2::new(id.x as f32, id.y as f32) + 0.5) * span;
        let max_x = k.crop_w as i32 - 1;
        let max_y = k.crop_h as i32 - 1;
        let ox = k.off_x as i32;
        let oy = k.off_y as i32;
        let sum = tap(source, centre, span, -0.25, -0.25, max_x, max_y, ox, oy, pw, reinhard)
            + tap(source, centre, span, 0.25, -0.25, max_x, max_y, ox, oy, pw, reinhard)
            + tap(source, centre, span, -0.25, 0.25, max_x, max_y, ox, oy, pw, reinhard)
            + tap(source, centre, span, 0.25, 0.25, max_x, max_y, ox, oy, pw, reinhard);
        sum * 0.25
    };
    unsafe { target.write(UVec2::new(id.x, id.y), Vec4::new(encode1(c.x), encode1(c.y), encode1(c.z), 1.0)) };
}

#[spirv(compute(threads(8, 8, 1)))]
pub fn decode(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Params,
    #[spirv(descriptor_set = 0, binding = 1)] model: &Texture,
    #[spirv(descriptor_set = 0, binding = 2)] proxy: &Texture,
    #[spirv(descriptor_set = 0, binding = 3)] target: &Target,
    #[spirv(descriptor_set = 0, binding = 4)] linear: &Sampler,
) {
    if id.x >= k.crop_w || id.y >= k.crop_h {
        return;
    }
    let g = UVec2::new(id.x + k.off_x, id.y + k.off_y);
    let pw = k.paper_white.max(1e-4);
    let reinhard = (k.flags & 1) != 0;
    let same_size = (k.flags & 2) != 0;
    let show_border = (k.flags & 4) != 0;

    let o: Vec4 = target.read(g);
    let original = Vec3::new(o.x, o.y, o.z);
    let (given_srgb, shown_srgb) = if same_size {
        let g4: Vec4 = model.fetch(UVec2::new(id.x, id.y));
        let p4: Vec4 = if !reinhard { proxy.fetch(UVec2::new(id.x, id.y)) } else { Vec4::ZERO };
        (Vec3::new(g4.x, g4.y, g4.z), Vec3::new(p4.x, p4.y, p4.z))
    } else {
        let uv = Vec2::new((id.x as f32 + 0.5) / k.crop_w as f32, (id.y as f32 + 0.5) / k.crop_h as f32);
        let g4: Vec4 = model.sample_by_lod(*linear, uv, 0.0);
        let p4: Vec4 = if !reinhard { proxy.sample_by_lod(*linear, uv, 0.0) } else { Vec4::ZERO };
        (Vec3::new(g4.x, g4.y, g4.z), Vec3::new(p4.x, p4.y, p4.z))
    };
    let given = Vec3::new(decode1(given_srgb.x), decode1(given_srgb.y), decode1(given_srgb.z));

    let mut out_rgb = original;
    if reinhard {
        if luma(given) > 1e-5 {
            let mut c = Vec3::new(
                given.x / (1.0 - given.x).max(1e-4),
                given.y / (1.0 - given.y).max(1e-4),
                given.z / (1.0 - given.z).max(1e-4),
            ) * pw;
            let oy = luma(positive(original));
            let cy = luma(positive(c));
            if oy > 1e-5 && cy > 1e-5 {
                let lim = k.max_ratio.max(1.0);
                let ratio = cy / oy;
                let held = if ratio > lim { lim } else { ratio };
                c *= (held * oy) / cy;
            }
            let mut edge = 1.0f32;
            let px = id.x as f32 + 0.5;
            let py = id.y as f32 + 0.5;
            if (k.edges & 1) != 0 { edge *= ramp(px, k.feather_x); }
            if (k.edges & 2) != 0 { edge *= ramp(k.crop_w as f32 - px, k.feather_x); }
            if (k.edges & 4) != 0 { edge *= ramp(py, k.feather_y); }
            if (k.edges & 8) != 0 { edge *= ramp(k.crop_h as f32 - py, k.feather_y); }
            let strength = k.color_strength.max(0.0) * edge;
            out_rgb = positive(original + (c - original) * strength);
        }
    } else {
        let shown = Vec3::new(decode1(shown_srgb.x), decode1(shown_srgb.y), decode1(shown_srgb.z));
        if luma(given) > 1e-5 || luma(shown) <= 1e-3 {
            let before = positive(original) / pw;
            let mut res = (before + Vec3::splat(K_FLOOR)) * (given + Vec3::splat(K_FLOOR))
                / (shown + Vec3::splat(K_FLOOR))
                - Vec3::splat(K_FLOOR);
            let was = luma(before);
            let now = luma(positive(res));
            let lim = k.max_ratio.max(1.0);
            let most = was * lim + 0.02;
            if now > most && now > 1e-6 {
                res *= most / now;
            }
            let c = positive(res) * pw;
            let mut edge = 1.0f32;
            let px = id.x as f32 + 0.5;
            let py = id.y as f32 + 0.5;
            if (k.edges & 1) != 0 { edge *= ramp(px, k.feather_x); }
            if (k.edges & 2) != 0 { edge *= ramp(k.crop_w as f32 - px, k.feather_x); }
            if (k.edges & 4) != 0 { edge *= ramp(py, k.feather_y); }
            if (k.edges & 8) != 0 { edge *= ramp(k.crop_h as f32 - py, k.feather_y); }
            let strength = k.color_strength.max(0.0) * edge;
            out_rgb = positive(original + (c - original) * strength);
        }
    }

    if show_border {
        let on_edge = (((k.edges & 1) != 0) && id.x < 2)
            || (((k.edges & 2) != 0) && id.x + 2 >= k.crop_w)
            || (((k.edges & 4) != 0) && id.y < 2)
            || (((k.edges & 8) != 0) && id.y + 2 >= k.crop_h);
        if on_edge {
            out_rgb = Vec3::new(0.0, 2.0 * pw, 1.4 * pw);
        }
    }
    unsafe { target.write(g, Vec4::new(out_rgb.x, out_rgb.y, out_rgb.z, o.w)) };
}

#[spirv(compute(threads(8, 8, 1)))]
pub fn motion_shift(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Params,
    #[spirv(descriptor_set = 0, binding = 1)] source: &Texture,
    #[spirv(descriptor_set = 0, binding = 3)] target: &OutPair,
) {
    if id.x >= k.crop_w || id.y >= k.crop_h {
        return;
    }
    let s: Vec4 = source.fetch(UVec2::new(id.x + k.off_x, id.y + k.off_y));
    unsafe { target.write(UVec2::new(id.x, id.y), Vec2::new(s.x + k.paper_white, s.y + k.color_strength)) };
}
