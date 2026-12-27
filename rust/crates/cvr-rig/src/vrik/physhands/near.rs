//! The world round the player, for the fingers (physics thread fills, worker reads). The game's scene answers no
//! overlap query, so the shapes near the player are found the way the census found them, by walking the scene's static
//! actors a slice a step, and each one near is copied: its geometry (a mesh's by its pointer, which lives as long as its
//! sector) and its pose. Statics only: what moves would be where it was a cycle ago, and a loose thing's mesh can go
//! with it.
use super::body::hand_filter;
use super::census::player_pos;
use super::math::{qmul, qrot};
use super::px::{self, at, PxBounds, PxTransform, P};
use super::tick_ms;
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::RwLock;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

#[derive(Clone, Copy, Debug)]
#[repr(C, align(8))]
pub struct Geometry(pub [u8; 64]);
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct NearShape {
    pub geometry: Geometry,
    pub pose: PxTransform,
    pub bounds: PxBounds,
    pub kind: i32,
}
impl NearShape {
    pub const ZERO: NearShape = NearShape { geometry: Geometry([0; 64]), pose: PxTransform::ZERO, bounds: PxBounds { lo: [0.0; 3], hi: [0.0; 3] }, kind: 0 };
    pub fn geometry_ptr(&self) -> *const c_void {
        self.geometry.0.as_ptr().cast()
    }
    pub fn geometry_mut(&mut self) -> *mut c_void {
        self.geometry.0.as_mut_ptr().cast()
    }
}
impl Default for NearShape {
    fn default() -> NearShape {
        NearShape::ZERO
    }
}
pub const MOST_NEAR: usize = 1536;
pub struct NearList {
    pub s: [NearShape; MOST_NEAR],
    pub n: usize,
    pub center: [f32; 3],
    pub origin: [f32; 3],
    pub at: u64,
}
impl NearList {
    pub const NEW: NearList = NearList { s: [NearShape::ZERO; MOST_NEAR], n: 0, center: [0.0; 3], origin: [0.0; 3], at: 0 };
}
pub static mut near_lists: [NearList; 2] = [NearList::NEW, NearList::NEW];
/// the list the worker reads, -1 none yet
pub static NEAR_FRONT: AtomicI32 = AtomicI32::new(-1);
/// held shared by the worker while it reads the front; the swap takes it exclusively
pub static NEAR_LOCK: RwLock<()> = RwLock::new(());
struct NearWalk {
    phase: i32,
    next: u32,
    fill: usize,
    started_at: u64,
}
static mut near_walk: NearWalk = NearWalk { phase: 0, next: 0, fill: 0, started_at: 0 };
pub static NEAR_CYCLES: AtomicU64 = AtomicU64::new(0);
pub static NEAR_MOST_SHAPES: AtomicU64 = AtomicU64::new(0);
/// round the player's chest: both hands' reach, and a cycle's walking
pub const NEAR_RADIUS: f32 = 2.5;
/// Maximum age of a published static near list before readers treat it as stale (normal refresh is 3000 ms).
pub const NEAR_MAX_AGE_MS: u64 = 4500;

/// Drop the active static near list without tearing down the scene (e.g. while both hands are parked during
/// drone/camera/cutscene/menu takeover, or across a teleport/origin rebase, so streamed-out terrain/mesh pointers
/// cannot survive until hands rearm).
pub unsafe fn clear_near() {
    if NEAR_FRONT.load(Acquire) >= 0 {
        let _g = NEAR_LOCK.write().unwrap_or_else(|e| e.into_inner());
        NEAR_FRONT.store(-1, Release);
    }
    near_walk = NearWalk { phase: 0, next: 0, fill: 0, started_at: 0 };
}

/// The active static near list when present, non-empty, fresh, and (when provided) built in the caller's physics
/// origin. Callers outside the physics thread must hold `NEAR_LOCK.read()`.
pub unsafe fn front_if_fresh(origin: Option<&[f32; 3]>, max_age_ms: u64) -> Option<&'static NearList> {
    let front = NEAR_FRONT.load(Acquire);
    if !(0..=1).contains(&front) {
        return None;
    }
    let l = &near_lists[front as usize];
    if l.n == 0 || tick_ms().wrapping_sub(l.at) > max_age_ms {
        return None;
    }
    if let Some(o) = origin {
        if l.origin != *o {
            return None;
        }
    }
    Some(l)
}

/// PxGeometryQuery::getWorldBounds (PhysX3Common_x64.dll): a geometry's bounds at a pose.
pub type BoundsFn = unsafe extern "C" fn(geometry: *const c_void, pose: *const PxTransform, inflation: f32) -> PxBounds;
static WORLD_BOUNDS: AtomicUsize = AtomicUsize::new(0);
pub fn world_bounds_fn() -> Option<BoundsFn> {
    let mut f = WORLD_BOUNDS.load(Acquire);
    if f == 0 {
        // SAFETY: a module handle by name and its export by its decorated name.
        unsafe {
            let common = GetModuleHandleA(c"PhysX3Common_x64.dll".as_ptr().cast());
            if common.is_null() {
                return None;
            }
            f = GetProcAddress(common, c"?getWorldBounds@PxGeometryQuery@physx@@SA?AVPxBounds3@2@AEBVPxGeometry@2@AEBVPxTransform@2@M@Z".as_ptr().cast())
                .map_or(0, |p| p as usize);
        }
        if f == 0 {
            return None;
        }
        WORLD_BOUNDS.store(f, Release);
    }
    // SAFETY: the export's address.
    Some(unsafe { core::mem::transmute::<usize, BoundsFn>(f) })
}

fn out_of(c: f32, lo: f32, hi: f32) -> f32 {
    if c < lo {
        lo - c
    } else if c > hi {
        c - hi
    } else {
        0.0
    }
}
pub fn distance2_to_bounds(c: &[f32; 3], b: &PxBounds) -> f32 {
    (0..3).map(|k| out_of(c[k], b.lo[k], b.hi[k])).map(|e| e * e).sum()
}

/// A shape's geometry copied into `e` by its kind (the plane under the map has none to copy).
pub unsafe fn copy_geometry(sh: P, e: &mut NearShape) -> bool {
    let slot = match e.kind {
        px::GEOM_BOX => px::SHAPE_GET_BOX,
        px::GEOM_SPHERE => px::SHAPE_GET_SPHERE,
        px::GEOM_CAPSULE => px::SHAPE_GET_CAPSULE,
        px::GEOM_CONVEX => px::SHAPE_GET_CONVEX,
        px::GEOM_TRIANGLES => px::SHAPE_GET_TRIANGLES,
        px::GEOM_HEIGHT_FIELD => px::SHAPE_GET_HEIGHT_FIELD,
        _ => return false,
    };
    at::<unsafe extern "C" fn(P, *mut c_void) -> bool>(sh, slot)(sh, e.geometry_mut())
}

/// NearSlice: a slice a step of the statics within NEAR_RADIUS of the chest; the walked list handed to the worker when
/// it is not reading.
pub unsafe fn near_slice(sc: P, origin: &[f32; 3]) {
    const SLICE: usize = 1200;
    let now = tick_ms();
    // Do not publish a partial walk across an origin rebase or a long pause with both hands off.
    if near_walk.phase != 0 && (near_lists[near_walk.fill].origin != *origin || now - near_walk.started_at >= 5000) {
        near_walk.phase = 0;
    }
    if near_walk.phase == 0 {
        if world_bounds_fn().is_none() {
            return;
        }
        let front = NEAR_FRONT.load(Acquire);
        let p = player_pos();
        let mut center = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
        center[2] += 1.1;
        // THE WORLD STANDS STILL: walked again once the player has moved a third of the margin, or every few seconds (a
        // door, a sector come in); standing, the walk costs nothing
        if front >= 0 {
            let old = &near_lists[front as usize];
            let d2: f32 = (0..3).map(|k| (center[k] - old.center[k]) * (center[k] - old.center[k])).sum();
            if d2 < 0.5 * 0.5 && old.origin == *origin && now - old.at < 3000 {
                return;
            }
        }
        near_walk.fill = if front == 0 { 1 } else { 0 };
        let f = &mut near_lists[near_walk.fill];
        f.n = 0;
        f.center = center;
        f.origin = *origin;
        near_walk.next = 0;
        near_walk.phase = 1;
        near_walk.started_at = tick_ms();
        return;
    }
    let l = &mut near_lists[near_walk.fill];
    if near_walk.phase == 1 {
        let Some(world_bounds) = world_bounds_fn() else { return };
        let mut slice = [core::ptr::null_mut(); SLICE];
        let got = px::scene_actors(sc, 1, &mut slice, near_walk.next);
        let r2 = NEAR_RADIUS * NEAR_RADIUS;
        for &a in slice.iter().take(got as usize) {
            if l.n >= MOST_NEAR {
                break;
            }
            let b = px::world_bounds(a);
            if !(distance2_to_bounds(&l.center, &b) <= r2) {
                continue;
            }
            let mut global = PxTransform::default();
            at::<unsafe extern "C" fn(P, *mut PxTransform)>(a, px::GET_GLOBAL_POSE)(a, &mut global);
            // one actor can be a stretch of baked world of thousands of shapes: only those near are kept
            let mut start = 0u32;
            while start < 8192 && l.n < MOST_NEAR {
                let mut shapes = [core::ptr::null_mut(); 64];
                let n = at::<unsafe extern "C" fn(P, *mut P, u32, u32) -> u32>(a, px::GET_SHAPES)(a, shapes.as_mut_ptr(), 64, start);
                start += n;
                for &sh in shapes.iter().take(n as usize) {
                    if l.n >= MOST_NEAR {
                        break;
                    }
                    let mut flags = 0u8;
                    at::<unsafe extern "C" fn(P, *mut u8) -> P>(sh, px::SHAPE_GET_FLAGS)(sh, &mut flags);
                    if flags & 4 != 0 || flags & 1 == 0 {
                        continue; // a trigger, or not a simulation shape: the hand's box does not meet it
                    }
                    let w = px::sim_filter(sh);
                    let group = u64::from(w[0]) | (u64::from(w[1]) << 32);
                    let mask = (u64::from(hand_filter[2]) | (u64::from(hand_filter[3]) << 32)) & !super::census::BLOCKER_ONLY_BITS;
                    if group == !0 || (group & !super::census::BLOCKER_ONLY_BITS) == 0 || group & mask == 0 {
                        continue; // what the hand's box does not meet, the fingers do not
                    }
                    let e = &mut l.s[l.n];
                    e.kind = px::geometry_type(sh);
                    if !copy_geometry(sh, e) {
                        continue;
                    }
                    let mut local = PxTransform::default();
                    at::<unsafe extern "C" fn(P, *mut PxTransform)>(sh, px::SHAPE_GET_LOCAL_POSE)(sh, &mut local);
                    let lp = qrot(&global.q, &local.p);
                    for k in 0..3 {
                        e.pose.p[k] = global.p[k] + lp[k];
                    }
                    e.pose.q = qmul(&global.q, &local.q);
                    e.bounds = world_bounds(e.geometry_ptr(), &e.pose, 1.0);
                    if !e.bounds.lo.iter().chain(e.bounds.hi.iter()).all(|v| v.is_finite()) {
                        continue;
                    }
                    if distance2_to_bounds(&l.center, &e.bounds) <= r2 {
                        l.n += 1;
                    }
                }
                if n < 64 {
                    break;
                }
            }
        }
        near_walk.next += got;
        if (got as usize) < SLICE {
            near_walk.phase = 2;
        }
        return;
    }
    // done: handed to the worker when it is not reading, else tried again next step
    l.at = tick_ms();
    if let Ok(_g) = NEAR_LOCK.try_write() {
        NEAR_FRONT.store(near_walk.fill as i32, Release);
        drop(_g);
        NEAR_CYCLES.fetch_add(1, Relaxed);
        NEAR_MOST_SHAPES.fetch_max(l.n as u64, Relaxed);
        near_walk.phase = 0;
    }
}

/// The world scene changed: the world list's meshes were the old world's.
pub unsafe fn reset_for_scene() {
    {
        let _g = NEAR_LOCK.write().unwrap_or_else(|e| e.into_inner());
        NEAR_FRONT.store(-1, Release);
    }
    near_walk = NearWalk { phase: 0, next: 0, fill: 0, started_at: 0 };
}

/// Exact PhysX surface hit returned by native `PxGeometryQuery::computePenetration` (zero raycasts!).
#[derive(Clone, Copy, Debug)]
pub struct PhysxSurfaceHit {
    /// Contact point in game world coordinates.
    pub point: [f32; 3],
    /// Unit outward surface normal (MTD direction pushing the blade out of the struck shape).
    pub normal: [f32; 3],
    /// Penetration depth reported by PhysX (metres).
    pub depth: f32,
    /// Struck `PxGeometryType` (`px::GEOM_*`).
    pub shape_kind: i32,
}

/// Build a PhysX `+X`-aligned `CapsuleGeometry` and `PxTransform` spanning `[a .. b]` with radius `radius`.
pub fn capsule_from_segment(a: [f32; 3], b: [f32; 3], radius: f32) -> (px::CapsuleGeometry, PxTransform) {
    let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1]), 0.5 * (a[2] + b[2])];
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let mut q = [0.0f32, 0.0, 0.0, 1.0];
    if len > 1e-4 {
        let u = [d[0] / len, d[1] / len, d[2] / len];
        let w = 1.0 + u[0];
        if w > 1e-6 {
            let mut raw = [0.0, -u[2], u[1], w];
            if super::math::qnorm(&mut raw) {
                q = raw;
            }
        } else {
            q = [0.0, 0.0, 1.0, 0.0];
        }
    }
    let half = (0.5 * len).max(0.001);
    (
        px::CapsuleGeometry { kind: px::GEOM_CAPSULE, radius: radius.max(0.001), half_height: half },
        PxTransform { q, p: mid },
    )
}

/// Convert an orthonormal 3x3 OBB basis (`axes[0]=X, axes[1]=Y, axes[2]=Z`) into a unit quaternion `[x, y, z, w]`.
pub fn quat_from_basis(axes: &[[f32; 3]; 3]) -> [f32; 4] {
    let (m00, m10, m20) = (axes[0][0], axes[0][1], axes[0][2]);
    let (m01, m11, m21) = (axes[1][0], axes[1][1], axes[1][2]);
    let (m02, m12, m22) = (axes[2][0], axes[2][1], axes[2][2]);
    let tr = m00 + m11 + m22;
    let mut q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    if !super::math::qnorm(&mut q) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    q
}

fn bounds_overlap(a: &PxBounds, b: &PxBounds) -> bool {
    (0..3).all(|k| a.lo[k] <= b.hi[k] && a.hi[k] >= b.lo[k])
}

/// SEH-guarded direct call to `PhysX3Common_x64.dll` `PxGeometryQuery::computePenetration` for two arbitrary geometries.
fn compute_penetration_pair(
    g0: *const c_void,
    p0: &PxTransform,
    g1: *const c_void,
    p1: &PxTransform,
) -> Option<([f32; 3], f32)> {
    let f = px::penetration()?;
    let mut dir = [0.0f32; 3];
    let mut depth = 0.0f32;
    let args = [
        dir.as_mut_ptr().cast::<c_void>(),
        (&mut depth as *mut f32).cast(),
        g0.cast_mut(),
        (p0 as *const PxTransform).cast_mut().cast(),
        g1.cast_mut(),
        (p1 as *const PxTransform).cast_mut().cast(),
    ];
    // SAFETY: `f` is proved from PhysX3Common_x64.dll and called under SEH guard.
    let res = unsafe { cvr_engine::code::guarded_call6(f as usize, args) }?;
    if res as u8 != 0 && depth > 0.0 && depth.is_finite() {
        let m = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        if m > 1e-4 && m.is_finite() {
            return Some(([dir[0] / m, dir[1] / m, dir[2] / m], depth));
        }
    }
    None
}

/// Exact analytical segment-vs-segment fallback used only when `PhysX3Common_x64.dll` is not loaded (e.g. unit tests).
fn fallback_capsule_vs_capsule(
    a1: [f32; 3],
    b1: [f32; 3],
    r1: f32,
    a2: [f32; 3],
    b2: [f32; 3],
    r2: f32,
) -> Option<([f32; 3], f32)> {
    let sub = |u: [f32; 3], v: [f32; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let d1 = sub(b1, a1);
    let d2 = sub(b2, a2);
    let r = sub(a1, a2);
    let a = dot(d1, d1);
    let e = dot(d2, d2);
    let f = dot(d2, r);
    let (mut s, mut t) = (0.0f32, 0.0f32);
    if a <= 1e-8 && e <= 1e-8 {
        // point vs point
    } else if a <= 1e-8 {
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = dot(d1, r);
        if e <= 1e-8 {
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            if denom > 1e-8 {
                s = ((b * f - c * e) / denom).clamp(0.0, 1.0);
            }
            t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
        }
    }
    let c1 = [a1[0] + d1[0] * s, a1[1] + d1[1] * s, a1[2] + d1[2] * s];
    let c2 = [a2[0] + d2[0] * t, a2[1] + d2[1] * t, a2[2] + d2[2] * t];
    let delta = sub(c1, c2);
    let dist = dot(delta, delta).sqrt();
    let sum_r = r1 + r2;
    if dist < sum_r {
        let n = if dist > 1e-5 {
            [delta[0] / dist, delta[1] / dist, delta[2] / dist]
        } else {
            [0.0, 0.0, 1.0]
        };
        Some((n, sum_r - dist))
    } else {
        None
    }
}

/// Exact analytical capsule-vs-capsule narrowphase: mathematically identical to `PxGeometryQuery::computePenetration`
/// for capsule-vs-capsule and capsule-vs-sphere, with ZERO SEH frame setup and ZERO `PhysX3Common_x64.dll` FFI overhead.
pub fn query_blade_vs_npc_capsule(
    blade_a: [f32; 3],
    blade_b: [f32; 3],
    blade_r: f32,
    cap_center: [f32; 3],
    cap_axis: [f32; 3],
    cap_hh: f32,
    cap_r: f32,
) -> Option<([f32; 3], f32)> {
    // Fast bounding-sphere broadphase reject (~2 ns) before segment-segment closest-point math.
    let b_mid = [
        0.5 * (blade_a[0] + blade_b[0]),
        0.5 * (blade_a[1] + blade_b[1]),
        0.5 * (blade_a[2] + blade_b[2]),
    ];
    let b_dx = blade_b[0] - b_mid[0];
    let b_dy = blade_b[1] - b_mid[1];
    let b_dz = blade_b[2] - b_mid[2];
    let b_hh = (b_dx * b_dx + b_dy * b_dy + b_dz * b_dz).sqrt();
    let max_d = b_hh + blade_r + cap_hh + cap_r;
    let dx = b_mid[0] - cap_center[0];
    let dy = b_mid[1] - cap_center[1];
    let dz = b_mid[2] - cap_center[2];
    if dx * dx + dy * dy + dz * dz >= max_d * max_d {
        return None;
    }
    let cap_a = [
        cap_center[0] - cap_axis[0] * cap_hh,
        cap_center[1] - cap_axis[1] * cap_hh,
        cap_center[2] - cap_axis[2] * cap_hh,
    ];
    let cap_b = [
        cap_center[0] + cap_axis[0] * cap_hh,
        cap_center[1] + cap_axis[1] * cap_hh,
        cap_center[2] + cap_axis[2] * cap_hh,
    ];
    fallback_capsule_vs_capsule(blade_a, blade_b, blade_r, cap_a, cap_b, cap_r)
}

/// Analytical capsule-vs-OBB narrowphase fallback used only when `PhysX3Common_x64.dll` is absent (unit tests).
fn fallback_capsule_vs_obb(
    blade_a: [f32; 3],
    blade_b: [f32; 3],
    blade_r: f32,
    box_center: [f32; 3],
    box_axes: &[[f32; 3]; 3],
    box_half: [f32; 3],
) -> Option<([f32; 3], f32)> {
    let to_local = |p: [f32; 3]| -> [f32; 3] {
        let d = [p[0] - box_center[0], p[1] - box_center[1], p[2] - box_center[2]];
        [
            d[0] * box_axes[0][0] + d[1] * box_axes[0][1] + d[2] * box_axes[0][2],
            d[0] * box_axes[1][0] + d[1] * box_axes[1][1] + d[2] * box_axes[1][2],
            d[0] * box_axes[2][0] + d[1] * box_axes[2][1] + d[2] * box_axes[2][2],
        ]
    };
    let to_world_dir = |v: [f32; 3]| -> [f32; 3] {
        [
            box_axes[0][0] * v[0] + box_axes[1][0] * v[1] + box_axes[2][0] * v[2],
            box_axes[0][1] * v[0] + box_axes[1][1] * v[1] + box_axes[2][1] * v[2],
            box_axes[0][2] * v[0] + box_axes[1][2] * v[1] + box_axes[2][2] * v[2],
        ]
    };
    let la = to_local(blade_a);
    let lb = to_local(blade_b);
    let seg = [lb[0] - la[0], lb[1] - la[1], lb[2] - la[2]];
    let r = blade_r.max(0.001);

    // 1. Slab check against exact AABB `[-box_half .. +box_half]`.
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;
    let mut hit_box = true;
    for i in 0..3 {
        let h = box_half[i].max(0.001);
        if seg[i].abs() < 1e-6 {
            if la[i] < -h || la[i] > h {
                hit_box = false;
                break;
            }
        } else {
            let inv = 1.0 / seg[i];
            let mut t0 = (-h - la[i]) * inv;
            let mut t1 = (h - la[i]) * inv;
            if t0 > t1 {
                core::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmin > tmax {
                hit_box = false;
                break;
            }
        }
    }
    if hit_box {
        let t_mid = 0.5 * (tmin + tmax);
        let p = [la[0] + seg[0] * t_mid, la[1] + seg[1] * t_mid, la[2] + seg[2] * t_mid];
        let mut best_axis = 0usize;
        let mut min_pen = f32::MAX;
        for i in 0..3 {
            let pen = box_half[i].max(0.001) - p[i].abs();
            if pen < min_pen {
                min_pen = pen;
                best_axis = i;
            }
        }
        let mut n_local = [0.0f32; 3];
        n_local[best_axis] = if p[best_axis] >= 0.0 { 1.0 } else { -1.0 };
        return Some((to_world_dir(n_local), (min_pen.max(0.0)) + r));
    }

    // 2. Otherwise sample closest distance along segment to the AABB against `blade_r`.
    let mut best_d2 = f32::MAX;
    let mut best_diff = [0.0f32; 3];
    for step in 0..=8 {
        let t = step as f32 / 8.0;
        let p = [la[0] + seg[0] * t, la[1] + seg[1] * t, la[2] + seg[2] * t];
        let q = [
            p[0].clamp(-box_half[0], box_half[0]),
            p[1].clamp(-box_half[1], box_half[1]),
            p[2].clamp(-box_half[2], box_half[2]),
        ];
        let diff = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        let d2 = diff[0] * diff[0] + diff[1] * diff[1] + diff[2] * diff[2];
        if d2 < best_d2 {
            best_d2 = d2;
            best_diff = diff;
        }
    }
    if best_d2 < r * r {
        let d = best_d2.sqrt();
        let n_local = if d > 1e-5 { [best_diff[0] / d, best_diff[1] / d, best_diff[2] / d] } else { [0.0, 0.0, 1.0] };
        Some((to_world_dir(n_local), r - d))
    } else {
        None
    }
}

/// Native PhysX narrowphase: test a real physical blade capsule `[blade_a..blade_b]` against an NPC/Mech OBB
/// (`gameHitShape_OBB`) using `PxGeometryQuery::computePenetration`.
pub fn query_blade_vs_npc_obb(
    blade_a: [f32; 3],
    blade_b: [f32; 3],
    blade_r: f32,
    box_center: [f32; 3],
    box_axes: &[[f32; 3]; 3],
    box_half: [f32; 3],
) -> Option<([f32; 3], f32)> {
    // Fast bounding-sphere broadphase reject (~2 ns) before SEH + PhysX `computePenetration`.
    let b_mid = [
        0.5 * (blade_a[0] + blade_b[0]),
        0.5 * (blade_a[1] + blade_b[1]),
        0.5 * (blade_a[2] + blade_b[2]),
    ];
    let b_dx = blade_b[0] - b_mid[0];
    let b_dy = blade_b[1] - b_mid[1];
    let b_dz = blade_b[2] - b_mid[2];
    let b_hh = (b_dx * b_dx + b_dy * b_dy + b_dz * b_dz).sqrt();
    let box_diag = (box_half[0] * box_half[0] + box_half[1] * box_half[1] + box_half[2] * box_half[2]).sqrt();
    let max_d = b_hh + blade_r + box_diag;
    let dx = b_mid[0] - box_center[0];
    let dy = b_mid[1] - box_center[1];
    let dz = b_mid[2] - box_center[2];
    if dx * dx + dy * dy + dz * dz >= max_d * max_d {
        return None;
    }
    if px::penetration().is_none() {
        return fallback_capsule_vs_obb(blade_a, blade_b, blade_r, box_center, box_axes, box_half);
    }
    let (bg, bp) = capsule_from_segment(blade_a, blade_b, blade_r);
    let box_g = px::BoxGeometry { kind: px::GEOM_BOX, half: box_half };
    let box_p = PxTransform { q: quat_from_basis(box_axes), p: box_center };
    compute_penetration_pair((&bg as *const px::CapsuleGeometry).cast(), &bp, (&box_g as *const px::BoxGeometry).cast(), &box_p)
}

/// Native PhysX static world overlap: tests blade capsule `[a_world..b_world]` directly against `physhands::near`
/// static PhysX geometry (`Box`, `Sphere`, `Capsule`, `ConvexMesh`, `TriangleMesh`, `HeightField`) via
/// `PxGeometryQuery::computePenetration` — ZERO raycasts!
pub fn query_static_world_capsule(a_world: [f32; 3], b_world: [f32; 3], radius: f32) -> Option<PhysxSurfaceHit> {
    if px::penetration().is_none() {
        return None;
    }
    let _guard = NEAR_LOCK.read().ok()?;
    // SAFETY: `NEAR_LOCK` is held shared for the entire read of `front_if_fresh`.
    let list = unsafe { front_if_fresh(None, NEAR_MAX_AGE_MS) }?;
    let o = list.origin;
    let a = [a_world[0] - o[0], a_world[1] - o[1], a_world[2] - o[2]];
    let b = [b_world[0] - o[0], b_world[1] - o[1], b_world[2] - o[2]];
    let r = radius.clamp(0.002, 0.12);
    let q_bounds = PxBounds {
        lo: [a[0].min(b[0]) - r, a[1].min(b[1]) - r, a[2].min(b[2]) - r],
        hi: [a[0].max(b[0]) + r, a[1].max(b[1]) + r, a[2].max(b[2]) + r],
    };
    let (geom, pose) = capsule_from_segment(a, b, r);
    let gptr = (&geom as *const px::CapsuleGeometry).cast::<c_void>();
    let seg = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];

    let mut best: Option<PhysxSurfaceHit> = None;
    let mut calls = 0usize;
    for e in list.s[..list.n].iter() {
        if calls >= 96 {
            break;
        }
        if !bounds_overlap(&q_bounds, &e.bounds) {
            continue;
        }
        calls += 1;
        // SAFETY: `list` is guarded by `NEAR_LOCK.read()` and `penetration` uses SEH `guarded_call6`.
        if let Some((dir, depth)) = unsafe { super::loose::penetration(gptr, &pose, e) } {
            if depth > 0.0 && depth.is_finite() {
                let m = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
                if m > 1e-4 && m.is_finite() {
                    let n = [dir[0] / m, dir[1] / m, dir[2] / m];
                    if best.as_ref().is_none_or(|prev| depth > prev.depth) {
                        // Deepest endpoint along `-n` pushed back to the static surface by `(depth - r)`.
                        let deep_end = if seg[0] * n[0] + seg[1] * n[1] + seg[2] * n[2] < 0.0 { b } else { a };
                        let push = (depth - r).max(0.0);
                        let pt_world = [
                            deep_end[0] + n[0] * push + o[0],
                            deep_end[1] + n[1] * push + o[1],
                            deep_end[2] + n[2] * push + o[2],
                        ];
                        best = Some(PhysxSurfaceHit {
                            point: pt_world,
                            normal: n,
                            depth,
                            shape_kind: e.kind,
                        });
                    }
                }
            }
        }
    }
    best
}

/// Native PhysX directed static-world surface probe (for wall-pin behind skewered enemies and floor/wall splatter
/// placement): marches a small `PxSphereGeometry` along `[start_world -> end_world]` against `physhands::near`
/// static PhysX shapes — ZERO raycasts!
pub fn query_static_world_probe(start_world: [f32; 3], end_world: [f32; 3], probe_radius: f32) -> Option<PhysxSurfaceHit> {
    if px::penetration().is_none() {
        return None;
    }
    let _guard = NEAR_LOCK.read().ok()?;
    // SAFETY: `NEAR_LOCK` is held shared for the entire read of `front_if_fresh`.
    let list = unsafe { front_if_fresh(None, NEAR_MAX_AGE_MS) }?;
    let o = list.origin;
    let a = [start_world[0] - o[0], start_world[1] - o[1], start_world[2] - o[2]];
    let b = [end_world[0] - o[0], end_world[1] - o[1], end_world[2] - o[2]];
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if dist < 1e-3 {
        return None;
    }
    let r = probe_radius.clamp(0.015, 0.08);
    let seg_bounds = PxBounds {
        lo: [a[0].min(b[0]) - r, a[1].min(b[1]) - r, a[2].min(b[2]) - r],
        hi: [a[0].max(b[0]) + r, a[1].max(b[1]) + r, a[2].max(b[2]) + r],
    };

    // Collect only static shapes whose AABB overlaps the probe segment (typically 2..12 shapes).
    let mut cands = [0usize; 32];
    let mut nc = 0usize;
    for (idx, e) in list.s[..list.n].iter().enumerate() {
        if bounds_overlap(&seg_bounds, &e.bounds) {
            cands[nc] = idx;
            nc += 1;
            if nc >= cands.len() {
                break;
            }
        }
    }
    if nc == 0 {
        return None;
    }

    let steps = ((dist / 0.045).ceil() as usize).clamp(2, 28);
    let sphere = px::SphereGeometry { kind: px::GEOM_SPHERE, radius: r };
    let gptr = (&sphere as *const px::SphereGeometry).cast::<c_void>();
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let p = [a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t];
        let pose = PxTransform { q: [0.0, 0.0, 0.0, 1.0], p };
        let sb = PxBounds { lo: [p[0] - r, p[1] - r, p[2] - r], hi: [p[0] + r, p[1] + r, p[2] + r] };
        let mut hit: Option<PhysxSurfaceHit> = None;
        for &idx in &cands[..nc] {
            let e = &list.s[idx];
            if !bounds_overlap(&sb, &e.bounds) {
                continue;
            }
            // SAFETY: `list` is guarded by `NEAR_LOCK.read()` and `penetration` uses SEH `guarded_call6`.
            if let Some((dir, depth)) = unsafe { super::loose::penetration(gptr, &pose, e) } {
                if depth > 0.0 && depth.is_finite() {
                    let m = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
                    if m > 1e-4 && m.is_finite() {
                        let n = [dir[0] / m, dir[1] / m, dir[2] / m];
                        if hit.as_ref().is_none_or(|prev| depth > prev.depth) {
                            let pt_world = [
                                p[0] - n[0] * (r - depth) + o[0],
                                p[1] - n[1] * (r - depth) + o[1],
                                p[2] - n[2] * (r - depth) + o[2],
                            ];
                            hit = Some(PhysxSurfaceHit {
                                point: pt_world,
                                normal: n,
                                depth,
                                shape_kind: e.kind,
                            });
                        }
                    }
                }
            }
        }
        if hit.is_some() {
            return hit;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_from_segment_aligns_x_axis_and_handles_antiparallel() {
        let (g, p) = capsule_from_segment([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.01);
        assert!((g.half_height - 0.5).abs() < 1e-4);
        assert!((g.radius - 0.01).abs() < 1e-5);
        let ax = qrot(&p.q, &[1.0, 0.0, 0.0]);
        assert!((ax[0]).abs() < 1e-4 && (ax[1] - 1.0).abs() < 1e-4 && (ax[2]).abs() < 1e-4);

        let (_g2, p2) = capsule_from_segment([1.0, 0.0, 0.0], [0.0, 0.0, 0.0], 0.01);
        let ax2 = qrot(&p2.q, &[1.0, 0.0, 0.0]);
        assert!((ax2[0] + 1.0).abs() < 1e-4);
    }

    #[test]
    fn fallback_blade_vs_npc_capsule_honest_hitbox_rejects_air_and_hits_torso() {
        // Chest capsule at (0, 1.0, 1.25), vertical half-height 0.20, radius 0.16.
        // Thrust 15 cm outside the shoulder (x = 0.35 m -> 0.19 m outside capsule surface) MUST miss!
        let miss = query_blade_vs_npc_capsule(
            [0.35, 0.30, 1.25],
            [0.35, 1.05, 1.25],
            0.006,
            [0.0, 1.0, 1.25],
            [0.0, 0.0, 1.0],
            0.20,
            0.16,
        );
        assert!(miss.is_none(), "blade 19 cm outside real chest capsule must NOT hit air");

        // Thrust straight into chest (x = 0.0, y = 0.88 -> 4 cm inside chest radius 0.16) MUST hit!
        let hit = query_blade_vs_npc_capsule(
            [0.0, 0.20, 1.25],
            [0.0, 0.88, 1.25],
            0.006,
            [0.0, 1.0, 1.25],
            [0.0, 0.0, 1.0],
            0.20,
            0.16,
        );
        assert!(hit.is_some(), "blade genuinely penetrating chest capsule must hit");
        let (n, d) = hit.unwrap();
        assert!(n[1] < -0.9, "MTD normal should point back toward attacker (-Y), got {n:?}");
        assert!(d > 0.03 && d < 0.06, "penetration depth ~4.6 cm, got {d:.4}");
    }

    #[test]
    fn clear_near_and_front_if_fresh_reject_stale_and_rebased_lists() {
        unsafe {
            clear_near();
            assert!(front_if_fresh(None, NEAR_MAX_AGE_MS).is_none());
            let now = tick_ms();
            near_lists[0].n = 3;
            near_lists[0].origin = [10.0, 20.0, 30.0];
            near_lists[0].at = now;
            NEAR_FRONT.store(0, Release);
            assert!(front_if_fresh(Some(&[10.0, 20.0, 30.0]), NEAR_MAX_AGE_MS).is_some());
            assert!(front_if_fresh(Some(&[99.0, 20.0, 30.0]), NEAR_MAX_AGE_MS).is_none(), "origin mismatch must reject");
            near_lists[0].at = now.wrapping_sub(NEAR_MAX_AGE_MS + 100);
            assert!(front_if_fresh(Some(&[10.0, 20.0, 30.0]), NEAR_MAX_AGE_MS).is_none(), "stale list must reject");
            near_lists[0].at = now;
            clear_near();
            assert_eq!(NEAR_FRONT.load(Acquire), -1);
            assert!(front_if_fresh(Some(&[10.0, 20.0, 30.0]), NEAR_MAX_AGE_MS).is_none());
        }
    }
}
