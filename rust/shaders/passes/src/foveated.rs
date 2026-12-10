//! The foveated passes (rust/crates/cvr-gpu/src/foveated_gpu.rs), formerly its HLSL: Prepare -- the centre of an eye
//! resampled into the smaller input the upscaler takes (colour by a bilinear tap, depth and motion by the pixel, a
//! downsampled depth choosing its surface with its motion at a discontinuity) -- and Composite -- the centre's output
//! read pixel for pixel (its crop lands on the output's pixels), the periphery's upscaled by Catmull-Rom clamped to its
//! four nearest texels, the two blended over a border of 4% of the region.
//!
//! Bindings (descriptor set 0): 0 the constants (b0), 1-5 Color, Depth, Motion, Center, Peripheral (t0-t4), 6-9
//! ColorOut, DepthOut, MotionOut, Output (u0-u3), 10 the linear clamp sampler (s0). The storage images are declared in
//! float formats so that naga writes HLSL's format-free RWTexture2D<float4 / float / float2>, as the HLSL had them.
use spirv_std::glam::{vec2, vec4, IVec2, UVec2, UVec3, Vec2, Vec4};
use spirv_std::num_traits::Float;
use spirv_std::{spirv, Image, Sampler};

type Picture = Image!(2D, type = f32, sampled);
type OutColor = Image!(2D, format = rgba16f, sampled = false);
type OutDepth = Image!(2D, format = r32f, sampled = false);
type OutMotion = Image!(2D, format = rg16f, sampled = false);

/// b0, one scalar a field: HLSL's packing of float4 sourceRect; uint4 dimensions (prepared input w/h, original render
/// w/h); uint4 bases (original colour and depth origins); uint2 motionBase; float2 pixelScale; uint4 flags (low-res
/// motion, inverted depth, original output w/h); uint4 region (output x/y/w/h); float2 cropShift.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Constants {
    pub rect_x: f32,
    pub rect_y: f32,
    pub rect_w: f32,
    pub rect_h: f32,
    pub input_w: u32,
    pub input_h: u32,
    pub render_w: u32,
    pub render_h: u32,
    pub color_base_x: u32,
    pub color_base_y: u32,
    pub depth_base_x: u32,
    pub depth_base_y: u32,
    pub motion_base_x: u32,
    pub motion_base_y: u32,
    pub pixel_scale_x: f32,
    pub pixel_scale_y: f32,
    pub low_res_motion: u32,
    pub inverted_depth: u32,
    pub output_w: u32,
    pub output_h: u32,
    pub region_x: u32,
    pub region_y: u32,
    pub region_w: u32,
    pub region_h: u32,
    pub crop_shift_x: f32,
    pub crop_shift_y: f32,
}

fn saturate(x: f32) -> f32 {
    x.max(0.0).min(1.0)
}
fn clamp2(v: IVec2, hi: IVec2) -> IVec2 {
    IVec2::new(v.x.max(0).min(hi.x), v.y.max(0).min(hi.y))
}

#[spirv(compute(threads(8, 8, 1)))]
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Constants,
    #[spirv(descriptor_set = 0, binding = 1)] color: &Picture,
    #[spirv(descriptor_set = 0, binding = 2)] depth_t: &Picture,
    #[spirv(descriptor_set = 0, binding = 3)] motion_t: &Picture,
    #[spirv(descriptor_set = 0, binding = 6)] color_out: &OutColor,
    #[spirv(descriptor_set = 0, binding = 7)] depth_out: &OutDepth,
    #[spirv(descriptor_set = 0, binding = 8)] motion_out: &OutMotion,
    #[spirv(descriptor_set = 0, binding = 10)] linear: &Sampler,
) {
    if id.x >= k.input_w || id.y >= k.input_h {
        return;
    }
    let at = UVec2::new(id.x, id.y);
    let uv = vec2((id.x as f32 + 0.5) / k.input_w as f32, (id.y as f32 + 0.5) / k.input_h as f32);
    let pixel = vec2(k.rect_x, k.rect_y) + uv * vec2(k.rect_w, k.rect_h);
    let scale = vec2(k.rect_w / k.input_w as f32, k.rect_h / k.input_h as f32);
    let wide_x = scale.x > 2.01;
    let wide_y = scale.y > 2.01;
    let size: UVec2 = color.query_size_lod(0);
    let c: Vec4 = if scale.x > 1.5 || scale.y > 1.5 {
        let delta = vec2(
            if wide_x { ((scale.x - 1.0) / 3.0).max(0.0) } else { 0.25 * scale.x },
            if wide_y { ((scale.y - 1.0) / 3.0).max(0.0) } else { 0.25 * scale.y },
        );
        let inv = vec2(1.0 / size.x as f32, 1.0 / size.y as f32);
        let lo = vec2(k.color_base_x as f32 + 0.5, k.color_base_y as f32 + 0.5);
        let hi = vec2((k.color_base_x + k.render_w) as f32 - 0.5, (k.color_base_y + k.render_h) as f32 - 0.5);
        let center = vec2(k.color_base_x as f32, k.color_base_y as f32) + pixel;
        let tap = |dx: f32, dy: f32| -> Vec4 {
            let p = (center + vec2(dx, dy)).max(lo).min(hi) * inv;
            color.sample_by_lod(*linear, p, 0.0)
        };
        0.25 * (tap(-delta.x, -delta.y) + tap(delta.x, -delta.y) + tap(-delta.x, delta.y) + tap(delta.x, delta.y))
    } else {
        color.sample_by_lod(
            *linear,
            vec2((k.color_base_x as f32 + pixel.x) / size.x as f32, (k.color_base_y as f32 + pixel.y) / size.y as f32),
            0.0,
        )
    };
    unsafe { color_out.write(at, c) };
    let last = IVec2::new(k.render_w as i32 - 1, k.render_h as i32 - 1);
    let base = IVec2::new(k.depth_base_x as i32, k.depth_base_y as i32);
    let mut p = clamp2(IVec2::new(pixel.x.floor() as i32, pixel.y.floor() as i32), last);
    let first: Vec4 = depth_t.fetch(base + p);
    let mut depth = first.x;
    // Downsampling selects a surface and its motion together at discontinuities: the 2x2 written out (a loop whose
    // result is read after it loses its last iteration in naga's HLSL).
    if scale.x > 1.0 || scale.y > 1.0 {
        let d0 = vec2(
            if wide_x { pixel.x - scale.x * (1.0 / 3.0) } else { pixel.x - 0.5 },
            if wide_y { pixel.y - scale.y * (1.0 / 3.0) } else { pixel.y - 0.5 },
        );
        let d_step = vec2(
            if wide_x { scale.x * (2.0 / 3.0) } else { 1.0 },
            if wide_y { scale.y * (2.0 / 3.0) } else { 1.0 },
        );
        let mut consider = |ox: f32, oy: f32| {
            let pos = d0 + vec2(ox * d_step.x, oy * d_step.y);
            let q = clamp2(IVec2::new(pos.x.floor() as i32, pos.y.floor() as i32), last);
            let s: Vec4 = depth_t.fetch(base + q);
            let d = s.x;
            let nearer = if (k.inverted_depth & 1) != 0 { d > depth } else { d < depth };
            if nearer {
                depth = d;
                p = q;
            }
        };
        consider(0.0, 0.0);
        consider(1.0, 0.0);
        consider(0.0, 1.0);
        consider(1.0, 1.0);
    }
    unsafe { depth_out.write(at, depth) };
    let scale = if k.low_res_motion != 0 {
        vec2(k.render_w as f32, k.render_h as f32)
    } else {
        vec2(k.output_w as f32, k.output_h as f32)
    };
    let mpos = vec2((p.x as f32 + 0.5) / k.render_w as f32, (p.y as f32 + 0.5) / k.render_h as f32) * scale;
    let m = UVec2::new(k.motion_base_x + mpos.x as u32, k.motion_base_y + mpos.y as u32);
    let motion: Vec4 = motion_t.fetch(IVec2::new(m.x as i32, m.y as i32));
    unsafe {
        motion_out.write(
            at,
            vec2(motion.x, motion.y) * vec2(k.pixel_scale_x, k.pixel_scale_y) + vec2(k.crop_shift_x, k.crop_shift_y),
        )
    };
}

#[spirv(compute(threads(8, 8, 1)))]
pub fn composite(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(uniform, descriptor_set = 0, binding = 0)] k: &Constants,
    #[spirv(descriptor_set = 0, binding = 4)] center: &Picture,
    #[spirv(descriptor_set = 0, binding = 5)] peripheral_t: &Picture,
    #[spirv(descriptor_set = 0, binding = 9)] output: &OutColor,
    #[spirv(descriptor_set = 0, binding = 10)] linear: &Sampler,
) {
    // The composite's dimensions are (render w/h, output w/h): `render_w`/`render_h` here are the output's.
    if id.x >= k.render_w || id.y >= k.render_h {
        return;
    }
    let local = vec2(id.x as f32 + 0.5 - k.region_x as f32, id.y as f32 + 0.5 - k.region_y as f32);
    let raw_edge = local.min(vec2(k.region_w as f32, k.region_h as f32) - local);
    let left = if k.region_x == 0 { 1e9 } else { local.x };
    let right = if k.region_x + k.region_w >= k.render_w { 1e9 } else { k.region_w as f32 - local.x };
    let top = if k.region_y == 0 { 1e9 } else { local.y };
    let bottom = if k.region_y + k.region_h >= k.render_h { 1e9 } else { k.region_h as f32 - local.y };
    let edge = vec2(left.min(right), top.min(bottom));
    let min_edge = edge.x.min(edge.y);
    let blend = saturate(min_edge / (0.04 * k.region_w.min(k.region_h) as f32).max(1.0));
    // The centre's output covers exactly the region's output pixels: read, never resampled.
    let texel = clamp2(
        IVec2::new(id.x as i32 - k.region_x as i32, id.y as i32 - k.region_y as i32),
        IVec2::new(k.region_w as i32 - 1, k.region_h as i32 - 1),
    );
    let mut value: Vec4;
    if blend >= 1.0 {
        value = center.fetch(texel);
    } else {
        let uv = vec2((id.x as f32 + 0.5) / k.render_w as f32, (id.y as f32 + 0.5) / k.render_h as f32);
        let psize: UVec2 = peripheral_t.query_size_lod(0);
        let min_dim = k.render_w.min(k.render_h) as f32;
        let far_margin = 0.15 * min_dim;
        let far_band = 0.03 * min_dim;
        // `inverted_depth` carries `flags.y`: bit 1 (`2`) = fast-periphery 1-tap bilinear beyond 15% outside fovea.
        let fast_periph = (k.inverted_depth & 2) != 0;
        if (k.render_w as f32 > 2.25 * psize.x as f32 || k.render_h as f32 > 2.25 * psize.y as f32)
            || (fast_periph && min_edge < -(far_margin + far_band))
        {
            value = peripheral_t.sample_by_lod(*linear, uv, 0.0);
        } else {
            value = upscaled(peripheral_t, linear, uv);
            if fast_periph && min_edge < -far_margin {
                let t = saturate((-min_edge - far_margin) / far_band.max(1.0));
                let lin: Vec4 = peripheral_t.sample_by_lod(*linear, uv, 0.0);
                value = value + t * (lin - value);
            }
        }
        if blend > 0.0 {
            let c: Vec4 = center.fetch(texel);
            value = value + blend * (c - value);
        }
    }
    if k.low_res_motion != 0 && raw_edge.x >= 0.0 && raw_edge.y >= 0.0 && raw_edge.x.min(raw_edge.y) < 3.0 {
        value = vec4(1.0, 0.0, 0.0, 1.0);
    }
    unsafe { output.write(UVec2::new(id.x + k.color_base_x, id.y + k.color_base_y), value) };
}

/// The periphery at `uv` through Catmull-Rom (nine bilinear taps), clamped to the range of its four nearest texels.
fn upscaled(peripheral: &Picture, linear: &Sampler, uv: Vec2) -> Vec4 {
    let size_u: UVec2 = peripheral.query_size_lod(0);
    let size = vec2(size_u.x as f32, size_u.y as f32);
    let position = uv * size;
    let p1 = vec2((position.x - 0.5).floor() + 0.5, (position.y - 0.5).floor() + 0.5);
    let f = position - p1;
    let w0 = f * (vec2(-0.5, -0.5) + f * (vec2(1.0, 1.0) - 0.5 * f));
    let w1 = vec2(1.0, 1.0) + f * f * (vec2(-2.5, -2.5) + 1.5 * f);
    let w2 = f * (vec2(0.5, 0.5) + f * (vec2(2.0, 2.0) - 1.5 * f));
    let w3 = f * f * (vec2(-0.5, -0.5) + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (p1 - vec2(1.0, 1.0)) / size;
    let t12 = (p1 + w2 / w12) / size;
    let t3 = (p1 + vec2(2.0, 2.0)) / size;
    let tap = |x: f32, y: f32| -> Vec4 { peripheral.sample_by_lod(*linear, vec2(x, y), 0.0) };
    let c = tap(t0.x, t0.y) * (w0.x * w0.y)
        + tap(t12.x, t0.y) * (w12.x * w0.y)
        + tap(t3.x, t0.y) * (w3.x * w0.y)
        + tap(t0.x, t12.y) * (w0.x * w12.y)
        + tap(t12.x, t12.y) * (w12.x * w12.y)
        + tap(t3.x, t12.y) * (w3.x * w12.y)
        + tap(t0.x, t3.y) * (w0.x * w3.y)
        + tap(t12.x, t3.y) * (w12.x * w3.y)
        + tap(t3.x, t3.y) * (w3.x * w3.y);
    let q = IVec2::new((p1.x - 0.5) as i32, (p1.y - 0.5) as i32);
    let last = IVec2::new(size_u.x as i32 - 1, size_u.y as i32 - 1);
    let a: Vec4 = peripheral.fetch(clamp2(q, last));
    let b: Vec4 = peripheral.fetch(clamp2(q + IVec2::new(1, 0), last));
    let d: Vec4 = peripheral.fetch(clamp2(q + IVec2::new(0, 1), last));
    let e: Vec4 = peripheral.fetch(clamp2(q + IVec2::new(1, 1), last));
    c.max(a.min(b).min(d.min(e))).min(a.max(b).max(d.max(e)))
}
