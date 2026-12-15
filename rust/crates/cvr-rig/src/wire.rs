//! Geometry and per-hand state for the paired Monowire solver.
use cvr_body::cmath::sqrt;
use core::ops::{Add, Mul, Sub};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}
pub const fn v3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}
impl Add for Vec3 {
    type Output = Vec3;
    #[inline(always)]
    fn add(self, b: Vec3) -> Vec3 {
        v3(self.x + b.x, self.y + b.y, self.z + b.z)
    }
}
impl Sub for Vec3 {
    type Output = Vec3;
    #[inline(always)]
    fn sub(self, b: Vec3) -> Vec3 {
        v3(self.x - b.x, self.y - b.y, self.z - b.z)
    }
}
impl Mul<f32> for Vec3 {
    type Output = Vec3;
    #[inline(always)]
    fn mul(self, s: f32) -> Vec3 {
        v3(self.x * s, self.y * s, self.z * s)
    }
}
#[inline(always)]
pub fn length(v: Vec3) -> f32 {
    sqrt(v.x * v.x + v.y * v.y + v.z * v.z)
}
#[inline(always)]
pub fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}
#[inline(always)]
pub fn unit(v: Vec3) -> Vec3 {
    let n = length(v);
    if n > 1e-6 {
        v * (1.0 / n)
    } else {
        v3(0.0, 1.0, 0.0)
    }
}
#[inline(always)]
pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Plane {
    pub position: Vec3,
    pub normal: Vec3,
    pub valid: bool,
}

pub const COUNT: usize = 46;
pub const REACH: f32 = 5.0;

#[derive(Clone, Copy)]
pub struct Wire {
    pub point: [Vec3; COUNT],
    pub planes: [Plane; COUNT],
    pub last_direction: Vec3,
    pub motion: Vec3,
    pub deployed: f32,
    pub swing_tension: f32,
    pub valid: bool,
}
impl Default for Wire {
    fn default() -> Self {
        Self::ZERO
    }
}
impl Wire {
    pub const ZERO: Wire = Wire {
        point: [v3(0.0, 0.0, 0.0); COUNT],
        planes: [Plane { position: v3(0.0, 0.0, 0.0), normal: v3(0.0, 0.0, 0.0), valid: false }; COUNT],
        last_direction: v3(0.0, 0.0, 0.0),
        motion: v3(0.0, 0.0, 0.0),
        deployed: 0.0,
        swing_tension: 0.0,
        valid: false,
    };
    pub fn reset(&mut self) {
        *self = Self::ZERO;
    }
}
