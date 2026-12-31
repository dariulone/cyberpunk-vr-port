//! Native Rust integration of Blade Protocol VR — Mantis Overhaul 1.5.1.
//!
//! Zero Lua/CET/Redscript/SQLite runtime dependencies and zero `.pdata` binary patching:
//! - `deploy.rs`: Independent per-hand Trigger+flick Mantis deploy/retract, cubic hinge fold/unfold
//!   in `cvr-rig/src/vrik/cyberware.rs`, dynamic wrist-inertia flex, stowed sleeves, left-ear scanner.
//! - `hybrid.rs`: Free-arm Mantis Blade while holding Guns/Katana/Unarmed (8-pose chunkMask + geometric
//!   blade segment + targeted `Attack_GameEffect` strikes, yielding cleanly to reload & `vr_healing`).
//! - `traversal.rs`: Wall Cling / Climb / Slide / Wall Run / Ledge Mantle / Wall Jump (air-jump reset &
//!   fall-FX suppression) / native stereo-locked 360° Backflip in `patch_camera.rs` / Aerial Dive.
//! - `parry.rs`: 3D geometric melee parry, X-Cross-Guard & 3D bullet deflection (3 aim modes, 2/80 ms
//!   shotgun cap, invokes `vr_perks::notify_player_guard_hit` & `VRHapticEvent`).
//! - `effects.rs`: 256-decal FIFO world scratching (9 material families), destructibles & tire popping,
//!   blade-to-blade clash, 30/8-stage blade friction heat + quenching + thermal damage/Burning ignition,
//!   arterial blade blood + passive drips + Samurai Chiburi flick-cleaning, corpse dismemberment.
//!
//! Preserves all CyberpunkVRPort contracts: `MELEE_PUSHBACK_SPEED = 7.0 m/s`, `vr_perks/finishers.rs`
//! (with added police revive guard, combo voice mute & BreachExplosion protection), and `vr_healing.rs`.

pub mod balance;
pub mod blade_film;
pub mod blade_push;
pub mod body_blow;
pub mod body_lean;
pub mod combat_guards;
pub mod corpse_cut;
pub mod deploy;
pub mod effects;
pub mod gun_press;
pub mod hybrid;
pub mod impact;
pub mod katana;
pub mod parry;
pub mod planted_blade;
pub mod posture;
pub mod surface_stab;
pub mod sword_grip;
pub mod sword_hold;
pub mod traversal;
pub mod wall_struggle;

use crate::mechanics::blade::pierce::BladeArchetype;
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use crate::script_hooks::{Call, HookFn, Kind};
use cvr_rig::vrik::cyberware_natives::{read_cyberware_frame_data, read_hand_world_snapshot, HandWorldSnapshot};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use red4ext_abi::resource::resource_path;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

unsafe extern "C" {
    fn cvr_cpp_xr_get_shared_slot(slot: i32) -> f32;
}

#[inline]
fn shared(slot: i32) -> f32 {
    // SAFETY: plain read of shared VR input slot block.
    unsafe { cvr_cpp_xr_get_shared_slot(slot) }
}

// ------------------------------------------------------------------ Lock-Free Config

pub struct Config {
    pub enabled: AtomicBool,
    pub hybrid_enabled: AtomicBool,
    pub dynamic_blades: AtomicBool,
    pub blade_amplitude: AtomicI32,
    pub blade_response: AtomicI32,
    pub open_sensitivity: AtomicI32,
    pub close_sensitivity: AtomicI32,
    pub climb_enabled: AtomicBool,
    pub climb_slide_speed: AtomicI32,
    pub climb_backflip: AtomicBool,
    pub air_dive_enabled: AtomicBool,
    pub charged_leap: AtomicBool,
    pub parry_enabled: AtomicBool,
    pub parry_stamina_enabled: AtomicBool,
    pub bullet_deflect_enabled: AtomicBool,
    pub bullet_aim_mode: AtomicI32, // 0=Hybrid, 1=PureAngle, 2=AutoToShooter
    pub bullet_require_perk: AtomicBool,
    pub surface_scratch_enabled: AtomicBool,
    pub heat_enabled: AtomicBool,
    pub blood_enabled: AtomicBool,
    pub corpse_dismember_enabled: AtomicBool,
    pub finisher_resistance: AtomicBool,
    pub physx_enabled: AtomicBool,
    pub wall_stop: AtomicBool,
    pub drop_katana: AtomicBool,
    pub trigger_deploy: AtomicBool,
    pub combos: AtomicBool,
}

impl Config {
    const fn defaults() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            hybrid_enabled: AtomicBool::new(true),
            dynamic_blades: AtomicBool::new(true),
            blade_amplitude: AtomicI32::new(65),
            blade_response: AtomicI32::new(50),
            open_sensitivity: AtomicI32::new(50),
            close_sensitivity: AtomicI32::new(50),
            climb_enabled: AtomicBool::new(true),
            climb_slide_speed: AtomicI32::new(55),
            climb_backflip: AtomicBool::new(true),
            air_dive_enabled: AtomicBool::new(true),
            charged_leap: AtomicBool::new(true),
            parry_enabled: AtomicBool::new(true),
            parry_stamina_enabled: AtomicBool::new(true),
            bullet_deflect_enabled: AtomicBool::new(true),
            bullet_aim_mode: AtomicI32::new(0),
            bullet_require_perk: AtomicBool::new(false),
            surface_scratch_enabled: AtomicBool::new(true),
            heat_enabled: AtomicBool::new(true),
            blood_enabled: AtomicBool::new(true),
            corpse_dismember_enabled: AtomicBool::new(true),
            finisher_resistance: AtomicBool::new(true),
            physx_enabled: AtomicBool::new(true),
            wall_stop: AtomicBool::new(true),
            drop_katana: AtomicBool::new(true),
            trigger_deploy: AtomicBool::new(true),
            combos: AtomicBool::new(true),
        }
    }
}

pub static CFG: Config = Config::defaults();
static LAST_LC_BP_ENABLED: AtomicI32 = AtomicI32::new(-1);

fn sync_cfg_from_live_controls() {
    if cvr_settings::live_controls_block::block().is_null() {
        return;
    }
    let lc_en = i32::from(cvr_settings::lc!(bpEnabled) != 0);
    let prev_en = LAST_LC_BP_ENABLED.swap(lc_en, Ordering::Relaxed);
    if prev_en != lc_en {
        CFG.enabled.store(lc_en != 0, Ordering::Relaxed);
        if prev_en == 1 && lc_en == 0 {
            detach();
        }
    }
    CFG.physx_enabled.store(cvr_settings::lc!(bpPhysx) != 0, Ordering::Relaxed);
    CFG.wall_stop.store(cvr_settings::lc!(bpWallStop) != 0, Ordering::Relaxed);
    CFG.hybrid_enabled.store(cvr_settings::lc!(bpHybrid) != 0, Ordering::Relaxed);
    CFG.dynamic_blades.store(cvr_settings::lc!(bpDynamicBlades) != 0, Ordering::Relaxed);
    CFG.blade_amplitude.store(cvr_settings::lc!(bpBladeAmplitude).clamp(0, 100), Ordering::Relaxed);
    CFG.blade_response.store(cvr_settings::lc!(bpBladeResponse).clamp(0, 100), Ordering::Relaxed);
    CFG.open_sensitivity.store(cvr_settings::lc!(bpOpenSensitivity).clamp(0, 100), Ordering::Relaxed);
    CFG.close_sensitivity.store(cvr_settings::lc!(bpCloseSensitivity).clamp(0, 100), Ordering::Relaxed);
    CFG.climb_enabled.store(cvr_settings::lc!(bpClimb) != 0, Ordering::Relaxed);
    CFG.climb_slide_speed.store(cvr_settings::lc!(bpClimbSlideSpeed).clamp(25, 100), Ordering::Relaxed);
    CFG.climb_backflip.store(cvr_settings::lc!(bpClimbBackflip) != 0, Ordering::Relaxed);
    CFG.air_dive_enabled.store(cvr_settings::lc!(bpAirDive) != 0, Ordering::Relaxed);
    CFG.charged_leap.store(cvr_settings::lc!(bpChargedLeap) != 0, Ordering::Relaxed);
    CFG.parry_enabled.store(cvr_settings::lc!(bpParry) != 0, Ordering::Relaxed);
    CFG.parry_stamina_enabled.store(cvr_settings::lc!(bpParryStamina) != 0, Ordering::Relaxed);
    CFG.bullet_deflect_enabled.store(cvr_settings::lc!(bpBulletDeflect) != 0, Ordering::Relaxed);
    CFG.bullet_aim_mode.store(cvr_settings::lc!(bpBulletAimMode).clamp(0, 2), Ordering::Relaxed);
    CFG.bullet_require_perk.store(cvr_settings::lc!(bpBulletRequirePerk) != 0, Ordering::Relaxed);
    CFG.surface_scratch_enabled.store(cvr_settings::lc!(bpSurfaceScratch) != 0, Ordering::Relaxed);
    CFG.heat_enabled.store(cvr_settings::lc!(bpHeat) != 0, Ordering::Relaxed);
    CFG.blood_enabled.store(cvr_settings::lc!(bpBlood) != 0, Ordering::Relaxed);
    CFG.corpse_dismember_enabled.store(cvr_settings::lc!(bpCorpseDismember) != 0, Ordering::Relaxed);
    CFG.finisher_resistance.store(cvr_settings::lc!(bpFinisherResistance) != 0, Ordering::Relaxed);
    CFG.drop_katana.store(cvr_settings::lc!(bpDropKatana) != 0, Ordering::Relaxed);
    CFG.trigger_deploy.store(cvr_settings::lc!(bpTriggerDeploy) != 0, Ordering::Relaxed);
    CFG.combos.store(cvr_settings::lc!(bpCombos) != 0, Ordering::Relaxed);
}

// ------------------------------------------------------------------ Shared Geometry & Math

#[derive(Clone, Copy, Default)]
pub struct BladeGeom {
    pub base: [f32; 3],
    pub tip: [f32; 3],
    pub prev_tip: [f32; 3],
    pub normal: [f32; 3],
    pub edge: [f32; 3],
    pub vel: [f32; 3],
    pub speed: f32,
    pub is_hybrid: bool,
    pub is_katana: bool,
    pub is_knife: bool,
    pub heat_exempt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFamily {
    MetalCar,
    Metal,
    Concrete,
    Wood,
    Glass,
    Plastic,
    Rubber,
    Fabric,
    Default,
}

pub struct WorldContact {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub family: SurfaceFamily,
    pub is_flesh: bool,
    pub entity: WeakHandle,
}

impl Clone for WorldContact {
    fn clone(&self) -> Self {
        Self {
            pos: self.pos,
            normal: self.normal,
            family: self.family,
            is_flesh: self.is_flesh,
            entity: self.entity.clone(),
        }
    }
}

#[inline]
pub fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
pub fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
pub fn v3_add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
pub fn v3_mul(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
pub fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
#[inline]
pub fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}
#[inline]
pub fn norm3(a: [f32; 3]) -> [f32; 3] {
    let l = len3(a);
    if l > 1e-6 { [a[0] / l, a[1] / l, a[2] / l] } else { [0.0, 1.0, 0.0] }
}
#[inline]
pub fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
#[inline]
pub fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let t = v3_mul(cross3(u, v), 2.0);
    v3_add(v3_add(v, v3_mul(t, q[3])), cross3(u, t))
}

/// Ericson §5.1.9 exact closest distance, points, and normalized segment parameters `(s, t)` in `[0, 1]`.
pub fn closest_segments_st(p1: [f32; 3], q1: [f32; 3], p2: [f32; 3], q2: [f32; 3]) -> (f32, [f32; 3], [f32; 3], f32, f32) {
    let d1 = sub3(q1, p1);
    let d2 = sub3(q2, p2);
    let r = sub3(p1, p2);
    let a = dot3(d1, d1);
    let e = dot3(d2, d2);
    let f = dot3(d2, r);
    let (mut s, mut t) = (0.0f32, 0.0f32);
    if a <= 1e-6 && e <= 1e-6 {
        return (len3(sub3(p1, p2)), p1, p2, 0.0, 0.0);
    }
    if a <= 1e-6 {
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = dot3(d1, r);
        if e <= 1e-6 {
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = dot3(d1, d2);
            let denom = a * e - b * b;
            if denom > 1e-6 {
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
    let c1 = v3_add(p1, v3_mul(d1, s));
    let c2 = v3_add(p2, v3_mul(d2, t));
    (len3(sub3(c1, c2)), c1, c2, s, t)
}

/// Ericson §5.1.9 exact closest distance and points between 3D segments `[p1, q1]` and `[p2, q2]`.
pub fn closest_segments(p1: [f32; 3], q1: [f32; 3], p2: [f32; 3], q2: [f32; 3]) -> (f32, [f32; 3], [f32; 3]) {
    let (d, c1, c2, _, _) = closest_segments_st(p1, q1, p2, q2);
    (d, c1, c2)
}

/// Orthonormal quaternion aligning +Y to `dir` and +Z to `up` (matching REDengine decal projection).
pub fn quat_from_dir_up(dir: [f32; 3], up_hint: [f32; 3]) -> [f32; 4] {
    let y = norm3(dir);
    let mut x = cross3(y, up_hint);
    if len3(x) < 1e-4 {
        let alt = if y[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
        x = cross3(y, alt);
    }
    x = norm3(x);
    let z = norm3(cross3(x, y));
    // Rotation matrix columns = (x, y, z)
    let (m00, m01, m02) = (x[0], y[0], z[0]);
    let (m10, m11, m12) = (x[1], y[1], z[1]);
    let (m20, m21, m22) = (x[2], y[2], z[2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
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
    let ql = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-6);
    [q[0] / ql, q[1] / ql, q[2] / ql, q[3] / ql]
}

// ------------------------------------------------------------------ Engine Helpers (Zero Allocation / Cached)

pub fn play_sound(obj: &Handle, event: &str) {
    if !obj.is_null() {
        rt::static_call("GameObject", "PlaySoundEvent", &[A::H(obj), A::Name(CName::hashed(event).0)]);
    }
}

pub fn play_haptic(hand_mask: u8, amp: f32, dur_ms: f32) {
    cvr_rig::vrik::haptics::play_envelope(hand_mask.into(), 6, [(amp.clamp(0.0, 1.0), dur_ms.max(8.0)), (0.0, 0.0), (0.0, 0.0)]);
}

/// Pattern-aware haptic pulse matching Blade Protocol's `playHaptic(side, amp, ms, pattern)`:
/// pattern 16 = continuous low-priority cloth/blade slide rub; pattern 1 = gentle contact; others = standard envelope.
pub fn play_haptic_pattern(hand_mask: u8, amp: f32, dur_ms: f32, pattern: i32) {
    let a = amp.clamp(0.0, 1.0);
    if pattern == 16 {
        cvr_rig::vrik::haptics::play_continuous(hand_mask.into(), a, dur_ms.max(8.0));
    } else {
        let pri = if pattern == 1 { 2 } else { 6 };
        cvr_rig::vrik::haptics::play_envelope(hand_mask.into(), pri, [(a, dur_ms.max(8.0)), (0.0, 0.0), (0.0, 0.0)]);
    }
}

/// Safely write a `ref<>` / `wref<>` property directly on a `Handle`-backed object via `CBaseRTTIType::Assign`
/// (properly updating reference counts, unlike raw pointer overwrites).
pub fn set_obj_handle(obj: &Handle, field: &str, val: &Handle) {
    if obj.is_null() {
        return;
    }
    let Some(f) = rt::field(obj, field) else { return };
    // SAFETY: `f.ptr` points to the live object's property of type `f.ty`.
    unsafe {
        match f.ty.kind() {
            9 => f.ty.assign(f.ptr, (val as *const Handle).cast()),
            10 => {
                let w = WeakHandle::from_handle(val);
                f.ty.assign(f.ptr, (&w as *const WeakHandle).cast());
            }
            _ => {}
        }
    }
}

/// Safely write a `Float` property directly on a `Handle`-backed object.
pub fn set_obj_f32(obj: &Handle, field: &str, val: f32) {
    if obj.is_null() {
        return;
    }
    let Some(f) = rt::field(obj, field) else { return };
    if f.ty.size() == 4 {
        // SAFETY: 4-byte float property inside live object.
        unsafe { *(f.ptr as *mut f32) = val };
    }
}

fn depot_has_hash(hash: u64) -> bool {
    static CACHE: Mutex<Option<std::collections::HashMap<u64, bool>>> = Mutex::new(None);
    if hash == 0 {
        return false;
    }
    if let Ok(g) = CACHE.lock() {
        if let Some(hit) = g.as_ref().and_then(|m| m.get(&hash).copied()) {
            return hit;
        }
    }
    // SAFETY: read-only depot presence check (mounted archives are static after boot).
    let exists = unsafe {
        let depot = crate::archive_ext::rt_depot_get();
        !depot.is_null() && crate::archive_ext::rt_depot_exists(depot, hash)
    };
    if let Ok(mut g) = CACHE.lock() {
        let map = g.get_or_insert_with(std::collections::HashMap::new);
        if map.len() < 512 {
            map.insert(hash, exists);
        }
    }
    exists
}

pub fn depot_has(path: &str) -> bool {
    depot_has_hash(resource_path(path))
}

/// Spawn any `.effect` via `FxSystem.SpawnEffect` using a stack-allocated `gameFxResource` hash.
pub fn spawn_fx_oriented(path: &str, pos: [f32; 3], dir: [f32; 3], up: [f32; 3]) -> Option<Handle> {
    let hash = resource_path(path);
    if !depot_has_hash(hash) {
        return None;
    }
    let fx_sys = crate::mechanics::game_system("GetFxSystem");
    if fx_sys.is_null() {
        return None;
    }
    let fx_res: [u64; 1] = [hash];
    let q = quat_from_dir_up(dir, up);
    let xf = crate::mechanics::reload_core::world_bytes(
        [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
    );
    let h = rt::call(&fx_sys, "SpawnEffect", &[A::P(fx_res.as_ptr().cast()), A::P(xf.as_ptr().cast())])
        .map(|o| Val::of(&o).handle())
        .unwrap_or_else(Handle::null);
    (!h.is_null()).then_some(h)
}

pub fn spawn_fx_quat(path: &str, pos: [f32; 3], q: [f32; 4]) -> Option<Handle> {
    let hash = resource_path(path);
    if !depot_has_hash(hash) {
        return None;
    }
    let fx_sys = crate::mechanics::game_system("GetFxSystem");
    if fx_sys.is_null() {
        return None;
    }
    let fx_res: [u64; 1] = [hash];
    let xf = crate::mechanics::reload_core::world_bytes(
        [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2]), f64::from(q[3])],
    );
    let h = rt::call(&fx_sys, "SpawnEffect", &[A::P(fx_res.as_ptr().cast()), A::P(xf.as_ptr().cast())])
        .map(|o| Val::of(&o).handle())
        .unwrap_or_else(Handle::null);
    (!h.is_null()).then_some(h)
}

pub fn spawn_fx_simple(path: &str, pos: [f32; 3], normal: [f32; 3]) -> Option<Handle> {
    let n = norm3(normal);
    let up = if n[2].abs() > 0.9 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    spawn_fx_oriented(path, pos, n, up)
}

pub struct TraceHit {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub material_cname: u64,
    pub family: SurfaceFamily,
    pub is_flesh: bool,
    pub entity: Handle,
}

impl Default for TraceHit {
    fn default() -> Self {
        Self {
            pos: [0.0; 3],
            normal: [0.0, 0.0, 1.0],
            material_cname: 0,
            family: SurfaceFamily::Default,
            is_flesh: false,
            entity: Handle::null(),
        }
    }
}

fn trace_material_offset() -> Option<usize> {
    static OFF: OnceLock<Option<usize>> = OnceLock::new();
    *OFF.get_or_init(|| {
        crate::blade_natives::class("physicsTraceResult")
            .and_then(|c| crate::blade_natives::prop(c, "material"))
    })
}

pub fn classify_material(mat_lower: &str) -> (SurfaceFamily, bool) {
    if mat_lower.is_empty() {
        return (SurfaceFamily::Default, false);
    }
    if mat_lower.contains("flesh") || mat_lower.contains("meat") || mat_lower.contains("blood") {
        return (SurfaceFamily::Default, true);
    }
    if mat_lower.contains("tire") || mat_lower.contains("rubber") {
        return (SurfaceFamily::Rubber, false);
    }
    if mat_lower.contains("glass") || mat_lower.contains("plexiglass") || mat_lower.contains("neon") {
        return (SurfaceFamily::Glass, false);
    }
    if mat_lower.contains("metal_car") || mat_lower.contains("car_metal") {
        return (SurfaceFamily::MetalCar, false);
    }
    if mat_lower.contains("metal")
        || mat_lower.contains("cyberware")
        || mat_lower.contains("armor")
        || mat_lower.contains("chrome")
        || mat_lower.contains("ricochet")
    {
        return (SurfaceFamily::Metal, false);
    }
    if mat_lower.contains("wood") || mat_lower.contains("cardboard") || mat_lower.contains("paper") {
        return (SurfaceFamily::Wood, false);
    }
    if mat_lower.contains("plastic") || mat_lower.contains("vinyl") || mat_lower.contains("electronic") {
        return (SurfaceFamily::Plastic, false);
    }
    if mat_lower.contains("upholstery")
        || mat_lower.contains("fabric")
        || mat_lower.contains("carpet")
        || mat_lower.contains("leather")
    {
        return (SurfaceFamily::Fabric, false);
    }
    if mat_lower.contains("concrete")
        || mat_lower.contains("asphalt")
        || mat_lower.contains("stone")
        || mat_lower.contains("brick")
        || mat_lower.contains("plaster")
        || mat_lower.contains("tile")
        || mat_lower.contains("ceramic")
    {
        return (SurfaceFamily::Concrete, false);
    }
    (SurfaceFamily::Default, false)
}

pub fn raycast_preset(
    sq: &Handle,
    start: [f32; 3],
    end: [f32; 3],
    preset: &str,
    dynamic_only: bool,
    out: &mut TraceHit,
) -> bool {
    raycast_preset_ex(sq, start, end, preset, false, dynamic_only, out)
}

/// Static-geometry-only raycast (`staticOnly = true`): skips all NPCs/puppets and hits only solid walls, pillars, doors & props!
pub fn raycast_static(
    sq: &Handle,
    start: [f32; 3],
    end: [f32; 3],
    preset: &str,
    out: &mut TraceHit,
) -> bool {
    raycast_preset_ex(sq, start, end, preset, true, false, out)
}

/// Collision-group raycast (`SyncRaycastByCollisionGroup`, used by 3-tier `climb_ray`: `"Static"`, `"Interaction"`).
pub fn raycast_group(
    sq: &Handle,
    start: [f32; 3],
    end: [f32; 3],
    group: &str,
    static_only: bool,
    dynamic_only: bool,
    out: &mut TraceHit,
) -> bool {
    raycast_impl(sq, "SyncRaycastByCollisionGroup", start, end, group, static_only, dynamic_only, out)
}

fn raycast_preset_ex(
    sq: &Handle,
    start: [f32; 3],
    end: [f32; 3],
    preset: &str,
    static_only: bool,
    dynamic_only: bool,
    out: &mut TraceHit,
) -> bool {
    raycast_impl(sq, "SyncRaycastByQueryPreset", start, end, preset, static_only, dynamic_only, out)
}

fn raycast_impl(
    sq: &Handle,
    method_name: &str,
    start: [f32; 3],
    end: [f32; 3],
    query_name: &str,
    static_only: bool,
    dynamic_only: bool,
    out: &mut TraceHit,
) -> bool {
    if sq.is_null() {
        return false;
    }
    #[repr(C, align(16))]
    struct RawTrace([u8; 0x60]);
    let mut raw = RawTrace([0u8; 0x60]);
    let s = [start[0], start[1], start[2], 1.0f32];
    let e = [end[0], end[1], end[2], 1.0f32];
    let values = [
        crate::script_call::Value::Ptr(s.as_ptr().cast()),
        crate::script_call::Value::Ptr(e.as_ptr().cast()),
        crate::script_call::Value::U64(CName::hashed(query_name).0),
        crate::script_call::Value::Out(raw.0.as_mut_ptr().cast()),
        crate::script_call::Value::Bool(static_only),
        crate::script_call::Value::Bool(dynamic_only),
    ];
    let hit = unsafe { crate::script_call::method::<bool>(sq.instance, method_name, &values) } == Some(true);
    if !hit {
        return false;
    }
    let rf = |i: usize| f32::from_le_bytes([raw.0[i * 4], raw.0[i * 4 + 1], raw.0[i * 4 + 2], raw.0[i * 4 + 3]]);
    out.pos = [rf(0), rf(1), rf(2)];
    out.normal = norm3([rf(3), rf(4), rf(5)]);
    out.entity = crate::blade_natives::trace_entity(&raw.0);
    if let Some(off) = trace_material_offset().filter(|&o| o + 8 <= raw.0.len()) {
        let hash = u64::from_le_bytes(raw.0[off..off + 8].try_into().unwrap_or([0; 8]));
        out.material_cname = hash;
        let text = CName(hash).text().to_ascii_lowercase();
        let (fam, flesh) = classify_material(&text);
        out.family = fam;
        out.is_flesh = flesh || crate::mechanics::blade::vfx::is_flesh_npc(&out.entity);
    } else {
        out.is_flesh = crate::mechanics::blade::vfx::is_flesh_npc(&out.entity);
        out.family = SurfaceFamily::Default;
    }
    true
}

pub fn effect_shared_defs() -> Handle {
    super::boards::defs()
        .ok()
        .and_then(|defs| super::boards::definition(&defs, "EffectSharedData").ok().cloned())
        .unwrap_or_else(Handle::null)
}

/// Create a verified `Attack_GameEffect` using `AttackInitContext` + `menu_rt::set_h` (properly handling both
/// `Handle` and `WeakHandle` fields so refcounts are never corrupted). Returns null if the record is missing
/// or does not instantiate an `Attack_GameEffect`.
pub fn create_game_effect_attack(rec_name: &str, player: &Handle, weapon: Option<&Handle>) -> Handle {
    let tid = red4ext_abi::tweakdbid::from_name(rec_name);
    let rec = rt::static_obj("TweakDBInterface", "GetAttackRecord", &[A::Name(tid)]);
    if rec.is_null() {
        return Handle::null();
    }
    let Some(ctx) = r::new_struct("AttackInitContext") else {
        return Handle::null();
    };
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &rec);
    r::set_h(&cv, "instigator", player);
    r::set_h(&cv, "source", player);
    if let Some(w) = weapon.filter(|w| !w.is_null()) {
        r::set_h(&cv, "weapon", w);
    }
    let att = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&att, "Attack_GameEffect") {
        return Handle::null();
    }
    att
}

pub fn ed_set_vec4(shared: *const core::ffi::c_void, defs: &Handle, field: &str, v: [f32; 4]) {
    if let Ok(id) = super::boards::field(defs, field) {
        rt::static_call("EffectData", "SetVector", &[A::P(shared), A::P(id), A::P(v.as_ptr().cast())]);
    }
}
pub fn ed_set_f32(shared: *const core::ffi::c_void, defs: &Handle, field: &str, v: f32) {
    if let Ok(id) = super::boards::field(defs, field) {
        rt::static_call("EffectData", "SetFloat", &[A::P(shared), A::P(id), A::N(f64::from(v))]);
    }
}
pub fn ed_set_bool(shared: *const core::ffi::c_void, defs: &Handle, field: &str, v: bool) {
    if let Ok(id) = super::boards::field(defs, field) {
        rt::static_call("EffectData", "SetBool", &[A::P(shared), A::P(id), A::B(v)]);
    }
}
pub fn ed_set_quat_from_dir(shared: *const core::ffi::c_void, defs: &Handle, field: &str, dir: [f32; 3]) {
    let Ok(id) = super::boards::field(defs, field) else { return };
    let fwd = [dir[0], dir[1], dir[2], 0.0f32];
    if let Some(q) = rt::static_call("Quaternion", "BuildFromDirectionVector", &[A::P(fwd.as_ptr().cast())]) {
        rt::static_call("EffectData", "SetQuat", &[A::P(shared), A::P(id), A::P(q.as_ptr().cast())]);
    }
}
/// Pack an `Attack_GameEffect` handle into a proper 24-byte REDengine `Variant` (typed by `handle:gameAttack_GameEffect`)
/// before passing it to `EffectData.SetVariant` (passing a raw 16-byte `Handle` faults REDengine!).
pub fn ed_set_variant(shared: *const core::ffi::c_void, defs: &Handle, field: &str, h: &Handle) {
    let Ok(id) = super::boards::field(defs, field) else { return };
    let rtti = red4ext_abi::rtti::RttiSystem::get();
    let attack_type = rtti
        .and_then(|rt| rt.get_type(CName::hashed("handle:gameAttack_GameEffect")))
        .or_else(|| rtti.and_then(|rt| rt.get_type(CName::hashed("handle:IAttack"))));
    let Some(ty) = attack_type else { return };
    let Some(mut owned) = crate::script_call::Owned::of_type(ty) else { return };
    // SAFETY: a handle value of its own type, assigned from ours (matches `melee.rs::attack`).
    unsafe { ty.assign(owned.as_mut_ptr().cast(), (h as *const Handle).cast()) };
    if let Some(var) = super::menu_rt::variant_of(&owned) {
        rt::static_call("EffectData", "SetVariant", &[A::P(shared), A::P(id), A::P(var.as_ptr().cast())]);
    }
}
pub fn ed_set_fx_package(shared: *const core::ffi::c_void, defs: &Handle, weapon: &Handle) {
    if weapon.is_null() {
        return;
    }
    let Ok(id) = super::boards::field(defs, "fxPackage") else { return };
    let fx = rt::call(weapon, "GetFxPackage", &[]);
    if let Some(var) = fx.as_ref().and_then(super::menu_rt::variant_of) {
        rt::static_call("EffectData", "SetVariant", &[A::P(shared), A::P(id), A::P(var.as_ptr().cast())]);
    }
}

/// Safely read `attack.GetStatModList(out statMods)` using the RTTI method's own parameter type
/// (`array:handle:gameStatModifierData_Deprecated`) and `Value::Out`.
pub(super) fn get_attack_stat_mod_list(attack: &Handle) -> Option<crate::script_call::Owned> {
    rt::call_outs(attack, "GetStatModList", &[], 1)
        .and_then(|(_, mut outs)| outs.pop())
}

/// Disambiguate `StatusEffectHelper.ApplyStatusEffect(target, statusEffectID, instigatorEntityID)` so
/// `entEntityID` can never accidentally bind to the `(GameObject, TweakDBID, TweakDBID)` overload.
pub fn apply_status_effect_with_instigator(target: &Handle, status_id: u64, instigator_eid: u64) {
    if target.is_null() || status_id == 0 {
        return;
    }
    if instigator_eid != 0 {
        if let Some(f) = crate::script_call::static_overloads("StatusEffectHelper", "ApplyStatusEffect")
            .into_iter()
            .find(|f| {
                let ps = f.params.as_slice();
                ps.len() >= 3
                    && unsafe { ps[2].as_ref().and_then(|p| p.ty.as_ref()) }
                        .is_some_and(|t| t.name().text() == "entEntityID")
            })
        {
            let tid_val = status_id;
            let eid_val = [instigator_eid, 0u64];
            let _ = unsafe {
                crate::script_call::invoke_void(
                    core::ptr::null_mut(),
                    f,
                    &[
                        crate::script_call::Value::Handle(target),
                        crate::script_call::Value::Ptr((&tid_val as *const u64).cast()),
                        crate::script_call::Value::Ptr(eid_val.as_ptr().cast()),
                    ],
                )
            };
            return;
        }
    }
    rt::static_call("StatusEffectHelper", "ApplyStatusEffect", &[A::H(target), A::Name(status_id)]);
}

// ------------------------------------------------------------------ Finisher Guards (Police Revive, Voice Mute, Breach Guard)

#[derive(Default)]
struct FinisherGuards {
    exec_guarded: HashMap<u64, f64>,  // tid -> expires_at
    police_finish: HashMap<u64, f64>, // tid -> expires_at (45s anti-revive after dismemberment)
}

static FIN_GUARDS: Mutex<Option<FinisherGuards>> = Mutex::new(None);

/// Called by `vr_perks/finishers.rs` when starting/ending a blade execution window.
pub fn register_finisher_execution(tid: u64, active: bool) {
    if tid == 0 {
        return;
    }
    let now = crate::mechanics::melee::real_time();
    {
        let mut g = FIN_GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        let fg = g.get_or_insert_with(FinisherGuards::default);
        if active {
            fg.exec_guarded.insert(tid, now + 5.5);
            fg.police_finish.insert(tid, now + 45.0);
        } else {
            fg.exec_guarded.remove(&tid);
        }
    }
    combat_guards::set_combo_voice_by_tid(tid, active);
    if active {
        combat_guards::keep_body_by_tid(tid);
    }
}

fn is_combo_guarded(tid: u64, now: f64) -> bool {
    if tid == 0 {
        return false;
    }
    let g = FIN_GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref()
        .and_then(|fg| fg.exec_guarded.get(&tid))
        .is_some_and(|&until| until > now)
}

/// `NPCPuppet.OnResurrected` (After): prevents executed/dismembered police NPCs from reviving at 100% HP.
fn on_npc_resurrected(call: &mut Call) {
    let npc = call.this();
    if npc.is_null() {
        return;
    }
    let tid = crate::mechanics::melee::entity_id(&npc);
    let now = crate::mechanics::melee::real_time();
    let guarded = {
        let mut g = FIN_GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        g.as_mut()
            .and_then(|fg| fg.police_finish.remove(&tid))
            .is_some_and(|until| until > now)
    };
    if !guarded {
        return;
    }
    let dcomp = rt::obj(&npc, "GetDismembermentComponent", &[]);
    if !dcomp.is_null() {
        if let Some(res) = rt::call(&dcomp, "GetDismemberedLimbCount", &[]) {
            let v = Val::of(&res);
            let f = v.f("fleshDismemberments").and_then(|x| x.num()).unwrap_or(0.0);
            let c = v.f("cyberDismemberments").and_then(|x| x.num()).unwrap_or(0.0);
            if f + c > 0.0 {
                let pl = crate::mechanics::belt::player();
                rt::call(&npc, "Kill", &[A::H(&pl), A::B(true), A::B(false)]);
            }
        }
    }
}

/// 1:1 `world_combat.reds:1194-1215` (`WeaponObject.OnMeleeHitEvent`): suppresses vanilla low-res
/// `MeleeHit` blood shader on managed player blades (`Wea_Katana`, `Wea_Knife`, `Wea_ShortBlade`,
/// `Cyb_MantisBlades`) by providing a temporary empty blackboard across `call.original()`, preserving
/// hit audio and haptics without leaving white/red residual vanilla blood after Chiburi.
fn on_melee_hit_event(call: &mut Call) {
    if !CFG.enabled.load(Ordering::Relaxed) || !CFG.blood_enabled.load(Ordering::Relaxed) {
        call.original();
        return;
    }
    let weapon = call.this();
    let evt = call.arg_handle(0);
    if weapon.is_null() {
        call.original();
        return;
    }
    let id = r::id16(&weapon, "GetItemID", &[]);
    let mut managed = false;
    for ty_name in ["Wea_Katana", "Wea_Knife", "Wea_ShortBlade", "Cyb_MantisBlades"] {
        let ty = r::ev("gamedataItemType", ty_name);
        if ty >= 0.0
            && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(ty)])
                .is_some_and(|o| Val::of(&o).bool())
        {
            managed = true;
            break;
        }
    }
    let player_hit = evt.is_null()
        || rt::field(&evt, "instigator")
            .map(|v| v.handle())
            .is_none_or(|inst| inst.is_null() || r::b(&inst, "IsPlayer", &[]));
    if managed && player_hit {
        let bb = crate::mechanics::lobby_ink::new("worldEffectBlackboard");
        if !bb.is_null() {
            set_obj_handle(&weapon, "m_meleeHitEffectBlackboard", &bb);
        }
        call.original();
        set_obj_f32(&weapon, "m_meleeHitEffectValue", 0.0);
        if !bb.is_null() {
            rt::call(&bb, "SetValue", &[A::Name(CName::hashed("value").0), A::N(0.0)]);
        }
        set_obj_handle(&weapon, "m_meleeHitEffectBlackboard", &Handle::null());
        return;
    }
    call.original();
}

/// `GameObject.PlayVoiceOver` (Static Override): mute chatter on NPCs inside an active finisher execution combo.
fn on_play_vo(call: &mut Call) {
    let target = call.arg_handle(0);
    if !target.is_null() && r::is_a(&target, "NPCPuppet") {
        let tid = crate::mechanics::melee::entity_id(&target);
        if is_combo_guarded(tid, crate::mechanics::melee::real_time()) || combat_guards::is_voice_held(tid) {
            call.skip();
            return;
        }
    }
    call.original();
}

// ------------------------------------------------------------------ Cross-Module Bridges

/// Returns `true` if `DamageSystem.ProcessPipeline` should skip this hit (Hybrid target filter,
/// Dive strike deduplication, World-only prop filter, or BreachExplosion guard during finisher).
pub fn filter_process_pipeline(hit: &Handle, attack: &Handle) -> bool {
    if hit.is_null() {
        return false;
    }
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let target = rt::field(hit, "target").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let proj = rt::field(hit, "projectionPipeline").is_some_and(|v| v.bool());
    let tid = if target.is_null() { 0 } else { crate::mechanics::melee::entity_id(&target) };

    if !proj && crate::mechanics::blade::combo::owns(tid) {
        return true;
    }
    if !proj && !data.is_null() && tid != 0 {
        let breach_flag = r::ev("hitFlag", "BreachExplosion");
        if breach_flag >= 0.0
            && rt::call(&data, "HasFlag", &[A::N(breach_flag)]).is_some_and(|o| Val::of(&o).bool())
            && is_combo_guarded(tid, crate::mechanics::melee::real_time())
        {
            return true;
        }
    }
    if attack.is_null() {
        return false;
    }
    let aptr = attack.instance as usize;
    if let Some(allow) = hybrid::claim_hybrid_hit(aptr, if proj { 0 } else { tid }) {
        if !allow {
            return true;
        }
    }
    if let Some(allow) = traversal::consume_dive_attack(aptr, tid) {
        if !allow {
            return true;
        }
    }
    if crate::mechanics::blade::pierce_strike::claim(attack, if proj { 0 } else { tid }) == Some(false) {
        return true;
    }
    if let Some(world_tid) = effects::lookup_world_attack(aptr) {
        if proj || target.is_null() || r::is_a(&target, "ScriptedPuppet") || (world_tid != 0 && tid != world_tid) {
            return true;
        }
    }
    false
}

/// Called by `vr_healing.rs::hand_free()`: prevent grabbing an inhaler into an open Hybrid blade or while
/// wall-climbing with the healing hand (`side`: 0 left, 1 right -- the right in left-handed mode)!
#[inline]
pub fn blade_blocks_heal(side: usize) -> bool {
    CFG.enabled.load(Ordering::Relaxed)
        && if side == 1 {
            hybrid::right_hybrid_open() || traversal::right_climbing()
        } else {
            hybrid::left_hybrid_open() || traversal::left_climbing()
        }
}

/// Called by `weapon_combat.rs`: deployment fraction `0.0..1.0` for native Mantis hand (1.0 when disabled).
#[inline]
pub fn mantis_deploy_for_hand(side: usize) -> f32 {
    if !CFG.enabled.load(Ordering::Relaxed) {
        1.0
    } else {
        deploy::published_deploy(side)
    }
}

/// Called by `weapon_combat.rs`: suppress `strong` flag while trigger+flick toggle is in progress.
#[inline]
pub fn suppress_mantis_strong(side: usize) -> bool {
    CFG.enabled.load(Ordering::Relaxed) && deploy::suppress_strong(side)
}

/// Called by `melee.rs`, `blade/pierce.rs`, `hybrid.rs` whenever a blade hits flesh.
pub fn notify_flesh_hit(side: usize, _weapon: &Handle, _heat_exempt: bool, amount: f32) {
    if !CFG.enabled.load(Ordering::Relaxed) {
        return;
    }
    with_state(|st| st.effects.add_flesh_blood(side.min(1), amount));
}

/// The dead in the way of a weapon the blade stages do not follow (a machete, a bat, a fist): the game's own blows
/// pass them by.
pub fn strike_the_dead(player: &Handle, swings: &[effects::Swing]) {
    if !CFG.enabled.load(Ordering::Relaxed) {
        return;
    }
    let Ok(mut g) = STATE.try_lock() else { return };
    let cuts = CFG.corpse_dismember_enabled.load(Ordering::Relaxed);
    g.get_or_insert_with(State::default).effects.strike_the_dead(player, swings, cuts, crate::mechanics::melee::real_time());
}

/// Live friction heat `0.0..=1.0` on `side` (used by `blade/pierce.rs` for Thermal Armor Melt!).
pub fn blade_heat(side: usize) -> f32 {
    if !CFG.enabled.load(Ordering::Relaxed) {
        return 0.0;
    }
    with_state(|st| st.effects.heat(side.min(1)))
}

/// Synchronize stepped piercing blade blood coating into Blade Protocol's arterial blood / dripping / Chiburi tracker!
pub fn sync_pierce_blood(side: usize, min_blood: f32) -> f32 {
    if !CFG.enabled.load(Ordering::Relaxed) {
        return 0.0;
    }
    with_state(|st| st.effects.raise_blood(side.min(1), min_blood))
}

/// Fast check whether any free-arm Hybrid Mantis blade is currently deployed (`>= 85%` open).
pub fn any_hybrid_open() -> bool {
    if !CFG.enabled.load(Ordering::Relaxed) {
        return false;
    }
    with_state(|st| st.hybrid.open && st.hybrid.progress >= 0.85)
}

/// Live world-space `(base, tip, edge)` segment of an open free-arm Hybrid Mantis blade on `side`, if deployed.
pub fn hybrid_blade_segment(side: usize) -> Option<([f32; 3], [f32; 3], [f32; 3])> {
    if !CFG.enabled.load(Ordering::Relaxed) || side >= 2 {
        return None;
    }
    with_state(|st| {
        st.last_blades[side]
            .filter(|b| b.is_hybrid)
            .map(|b| (b.base, b.tip, b.edge))
    })
}

// ------------------------------------------------------------------ Built-In QPC Profiler

const PERF_RING: usize = 256;
const PERF_STAGES: usize = 8; // deploy, hybrid, raycast, traversal, parry+effects, physx, lean+wall, total

struct PerfStats {
    ring: [[u32; PERF_STAGES]; PERF_RING],
    sum_ns: [u64; PERF_STAGES],
    max_ns: [u32; PERF_STAGES],
    cursor: usize,
    filled: usize,
    frames: u64,
    over_500us: u64,
}

impl Default for PerfStats {
    fn default() -> Self {
        Self {
            ring: [[0; PERF_STAGES]; PERF_RING],
            sum_ns: [0; PERF_STAGES],
            max_ns: [0; PERF_STAGES],
            cursor: 0,
            filled: 0,
            frames: 0,
            over_500us: 0,
        }
    }
}

impl PerfStats {
    fn record(&mut self, ns: [u32; PERF_STAGES]) {
        self.ring[self.cursor] = ns;
        self.cursor = (self.cursor + 1) % PERF_RING;
        if self.filled < PERF_RING {
            self.filled += 1;
        }
        self.frames += 1;
        for i in 0..PERF_STAGES {
            self.sum_ns[i] += u64::from(ns[i]);
            if ns[i] > self.max_ns[i] {
                self.max_ns[i] = ns[i];
            }
        }
        if ns[PERF_STAGES - 1] >= 3_000_000 {
            cvr_host::log!(
                "[bp-perf] spike total={:.1}us (deploy={:.1} hybrid={:.1} ray={:.1} trav={:.1} fx={:.1} physx={:.1} lean={:.1})\n",
                ns[7] as f64 / 1000.0,
                ns[0] as f64 / 1000.0,
                ns[1] as f64 / 1000.0,
                ns[2] as f64 / 1000.0,
                ns[3] as f64 / 1000.0,
                ns[4] as f64 / 1000.0,
                ns[5] as f64 / 1000.0,
                ns[6] as f64 / 1000.0,
            );
        }
        if ns[PERF_STAGES - 1] >= 500_000 {
            self.over_500us += 1;
        }
    }

    fn report(&self) -> String {
        if self.frames == 0 {
            return "no frames sampled yet".to_string();
        }
        let n = self.filled.max(1);
        let mut tot: Vec<u32> = (0..n).map(|i| self.ring[i][PERF_STAGES - 1]).collect();
        tot.sort_unstable();
        let p50 = tot[n / 2] as f64 / 1000.0;
        let p99 = tot[(n * 99) / 100] as f64 / 1000.0;
        let avg = (self.sum_ns[PERF_STAGES - 1] as f64 / self.frames as f64) / 1000.0;
        let max = self.max_ns[PERF_STAGES - 1] as f64 / 1000.0;
        format!(
            "frames={} avg={avg:.1}us p50={p50:.1}us p99={p99:.1}us max={max:.1}us >500us={} (deploy={:.1}us hybrid={:.1}us ray={:.1}us trav={:.1}us fx={:.1}us physx={:.1}us lean={:.1}us max=[{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0}])",
            self.frames,
            self.over_500us,
            (self.sum_ns[0] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[1] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[2] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[3] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[4] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[5] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[6] as f64 / self.frames as f64) / 1000.0,
            self.max_ns[0] as f64 / 1000.0,
            self.max_ns[1] as f64 / 1000.0,
            self.max_ns[2] as f64 / 1000.0,
            self.max_ns[3] as f64 / 1000.0,
            self.max_ns[4] as f64 / 1000.0,
            self.max_ns[5] as f64 / 1000.0,
            self.max_ns[6] as f64 / 1000.0,
        )
    }
}

// ------------------------------------------------------------------ Master Orchestrator State

#[derive(Clone, Copy)]
struct WallPlane {
    point: [f32; 3],
    normal: [f32; 3],
    at: f64,
}

struct State {
    deploy: deploy::DeployState,
    hybrid: hybrid::HybridState,
    traversal: traversal::TraversalState,
    effects: effects::EffectsState,
    katana: katana::KatanaState,
    body_lean: body_lean::BodyLeanState,
    wall_struggle: wall_struggle::WallStruggleManager,
    surface_stab: surface_stab::SurfaceStabState,
    planted_blade: planted_blade::PlantedBladeState,
    perf: PerfStats,
    prev_blade_tips: [Option<[f32; 3]>; 2],
    prev_raw_hands: [Option<[f32; 3]>; 2],
    prev_body_origin: Option<[f32; 3]>,
    last_blades: [Option<BladeGeom>; 2],
    last_contacts: [Option<WorldContact>; 2],
    near_npc_poll_at: f64,
    near_npcs: Vec<[f32; 3]>,
    physx_npc_poll_at: f64,
    physx_npcs: Vec<(u64, WeakHandle)>,
    physx_people_active: bool,
    physx_fast_slash: [f64; 2],
    physx_logged_ready: bool,
    physx_logged_census: bool,
    wall_hold: [bool; 2],
    wall_plane: [Option<WallPlane>; 2],
    wall_cue: [f64; 2],
    cached_weapon_eid: u64,
    cached_weapon_flags: (bool, bool, bool, bool, bool),
    last_player_eid: u64,
    logged_init: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            deploy: deploy::DeployState::default(),
            hybrid: hybrid::HybridState::default(),
            traversal: traversal::TraversalState::default(),
            effects: effects::EffectsState::default(),
            katana: katana::KatanaState::default(),
            body_lean: body_lean::BodyLeanState::default(),
            wall_struggle: wall_struggle::WallStruggleManager::default(),
            surface_stab: surface_stab::SurfaceStabState::default(),
            planted_blade: planted_blade::PlantedBladeState::default(),
            perf: PerfStats::default(),
            prev_blade_tips: [None, None],
            prev_raw_hands: [None, None],
            prev_body_origin: None,
            last_blades: [None, None],
            last_contacts: [None, None],
            near_npc_poll_at: 0.0,
            near_npcs: Vec::new(),
            physx_npc_poll_at: 0.0,
            physx_npcs: Vec::new(),
            physx_people_active: false,
            physx_fast_slash: [0.0; 2],
            physx_logged_ready: false,
            physx_logged_census: false,
            wall_hold: [false; 2],
            wall_plane: [None, None],
            wall_cue: [0.0; 2],
            cached_weapon_eid: 0,
            cached_weapon_flags: (false, false, false, false, false),
            last_player_eid: 0,
            logged_init: false,
        }
    }
}

// SAFETY: accessed strictly on game main thread inside mechanics::update and dev_cmd.
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// A blade as `blade::pierce_live` needs it: where it is, the hand that pushes it, and whether that hand is free to.
#[derive(Clone, Copy)]
pub struct Reach {
    pub arch: BladeArchetype,
    pub hybrid: bool,
    pub base: [f32; 3],
    pub tip: [f32; 3],
    pub wrist: Option<[f32; 3]>,
    pub body: [f32; 3],
    pub free: bool,
}

/// The blade of this hand on the last `tick`; `held` is what the weapon in hand is.
pub fn reach(side: usize, held: Option<BladeArchetype>) -> Option<Reach> {
    with_state(|st| {
        let b = st.last_blades[side]?;
        Some(Reach {
            arch: if b.is_hybrid { BladeArchetype::Mantis } else { held? },
            hybrid: b.is_hybrid,
            base: b.base,
            tip: b.tip,
            wrist: st.prev_raw_hands[side],
            body: st.prev_body_origin?,
            free: st.traversal.anchored_sides() == [false; 2]
                && !st.traversal.is_dive_active()
                && !st.surface_stab.is_active(side),
        })
    })
}

/// The corpses seen near the player lately, also those the game's targeting no longer lists.
pub fn known_corpses() -> Vec<(u64, WeakHandle)> {
    with_state(|st| st.effects.known_corpses())
}

/// The player stands on something.
pub fn on_the_ground() -> bool {
    with_state(|st| st.traversal.is_grounded_for_leap())
}

/// How far a blade has bent this person, m.
pub fn leaned(eid: u64) -> f32 {
    with_state(|st| st.body_lean.leaned(eid))
}

/// The tip goes into the wall behind someone.
pub fn mark_stab(player: &Handle, at: [f32; 3], normal: [f32; 3], material: &str) {
    with_state(|st| st.effects.spawn_surface_stab_fx(player, at, normal, material));
}

/// Hook table installed once by `reds_hooks::install_all()`.
pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 18] = [
    ("MeleeBlockDecisions", "EnterCondition", Kind::Override, parry::on_flat_block_decision),
    ("MeleeDeflectDecisions", "EnterCondition", Kind::Override, parry::on_flat_block_decision),
    ("DamageSystem", "ModifyHitData", Kind::After, parry::on_modify_hit_data),
    ("DamageSystem", "ProcessBlockAndDeflect", Kind::Override, parry::on_process_block_and_deflect),
    ("PlayerPuppet", "OnAction", Kind::After, traversal::on_player_action),
    ("LocomotionAirEvents", "OnUpdate", Kind::Override, traversal::on_locomotion_air_update),
    ("FallEvents", "OnEnter", Kind::After, traversal::on_fall_enter),
    ("LocomotionAirDecisions", "ToHardLand", Kind::Override, traversal::on_to_hard_land),
    ("LocomotionAirDecisions", "ToVeryHardLand", Kind::Override, traversal::on_to_hard_land),
    ("LocomotionAirDecisions", "ToDeathLand", Kind::Override, traversal::on_to_hard_land),
    ("WeaponObject", "OnMeleeHitEvent", Kind::Override, on_melee_hit_event),
    ("HitReactionComponent", "SendDataToAIBehavior", Kind::Override, posture::on_send_data_to_ai_behavior),
    ("HitReactionComponent", "OnForcedHitReaction", Kind::Override, posture::on_forced_hit_reaction),
    ("MeleeTransition", "ShouldHold", Kind::Override, combat_guards::on_melee_transition_should_hold),
    ("StimBroadcasterComponent", "TriggerSingleBroadcast", Kind::Override, combat_guards::on_stim_dying_guard),
    ("StimBroadcasterComponent", "AddActiveStimuli", Kind::Override, combat_guards::on_stim_dying_guard),
    ("MeleeHitAnimEventExecutor", "IsMuted", Kind::Override, combat_guards::on_melee_hit_anim_is_muted),
    ("NPCPuppet", "OnHit", Kind::Override, combat_guards::on_npc_hit),
];

pub(super) const EXTRA_HOOKS: [(&str, &str, Kind, HookFn); 1] = [
    ("NPCPuppet", "OnResurrected", Kind::After, on_npc_resurrected),
];

pub(super) const STATIC_HOOKS: [(&str, &str, Kind, HookFn); 2] = [
    ("GameObject", "PlayVoiceOver", Kind::Override, on_play_vo),
    ("DismembermentComponent", "RequestDismemberment", Kind::Override, combat_guards::on_request_dismemberment),
];

pub(in crate::mechanics) fn detach() {
    if let Ok(mut g) = STATE.lock() {
        if let Some(st) = g.as_mut() {
            st.deploy.reset();
            st.hybrid.reset();
            st.traversal.reset();
            st.effects.reset();
            st.katana.reset();
            st.body_lean.reset();
            st.wall_struggle.reset();
            st.surface_stab.reset();
            st.planted_blade.reset();
            st.prev_blade_tips = [None, None];
            st.prev_raw_hands = [None, None];
            st.prev_body_origin = None;
            st.last_blades = [None, None];
            st.last_contacts = [None, None];
            st.near_npcs.clear();
            st.near_npc_poll_at = 0.0;
            st.physx_npcs.clear();
            st.physx_npc_poll_at = 0.0;
            st.physx_people_active = false;
            st.physx_fast_slash = [0.0; 2];
            st.wall_hold = [false; 2];
            st.wall_plane = [None, None];
            st.cached_weapon_eid = 0;
            st.cached_weapon_flags = (false, false, false, false, false);
        }
    }
    parry::reset();
    posture::clear_all();
    combat_guards::clear_all();
    impact::reset_all();
    cvr_rig::vrik::sword_pair::reset_all();
    cvr_rig::vrik::blade_pose::clear_constraint(-1);
    cvr_rig::vrik::physhands::bp_blade::sync_state(false, false, [0.0; 3], 1.0, -1);
    cvr_rig::vrik::physhands::bp_blade::push_npc_capsules_raw(&[]);
    cvr_rig::vrik::physhands::bp_blade::set_enabled(false);
    if let Ok(mut g) = FIN_GUARDS.lock() {
        *g = None;
    }
}

/// Suspend active traversal, backflip, parry, and cloth-wipe state on menu/overlay/scene/vehicle/BD/gap (`init.lua:72-95,8827-8840`).
fn suspend_active_state() {
    if let Ok(mut g) = STATE.lock() {
        if let Some(st) = g.as_mut() {
            st.traversal.cancel_active();
            st.effects.release_cloth(0);
            st.effects.release_cloth(1);
            st.body_lean.release_free(false);
            st.wall_struggle.reset();
            st.surface_stab.reset();
            st.deploy.suspend_input();
            st.hybrid.suspend_input();
            st.prev_blade_tips = [None, None];
            st.prev_raw_hands = [None, None];
            st.prev_body_origin = None;
            st.last_blades = [None, None];
            st.last_contacts = [None, None];
            st.physx_people_active = false;
            st.wall_hold = [false; 2];
            st.wall_plane = [None, None];
        }
    }
    katana::free_hand(0);
    parry::clear_guard_and_sparks();
    cvr_rig::vrik::blade_pose::clear_constraint(-1);
    cvr_rig::vrik::physhands::bp_blade::sync_state(false, false, [0.0; 3], 1.0, -1);
    cvr_rig::vrik::physhands::bp_blade::push_npc_capsules_raw(&[]);
}

static PERF_ENABLED: AtomicBool = AtomicBool::new(false);

fn perf_enabled() -> bool {
    cvr_host::log::verbose() || PERF_ENABLED.load(Ordering::Relaxed)
}

/// Main per-frame update called from `mechanics::update_frame`.
pub(in crate::mechanics) fn tick(dt: f32) {
    sync_cfg_from_live_controls();
    if !CFG.enabled.load(Ordering::Relaxed) || dt <= 0.0 {
        katana::free_hand(0);
        return;
    }
    if dt > 0.12 {
        suspend_active_state();
        return;
    }
    let perf_on = perf_enabled();
    let t_start = perf_on.then(Instant::now);
    let player = crate::mechanics::belt::player();
    if player.is_null() {
        suspend_active_state();
        return;
    }
    let in_vehicle = unsafe { cvr_rig::vrik::env::g_isInVehicle };
    let remote_ctrl = {
        let tc = crate::mechanics::game_system("GetTakeOverControlSystem");
        !tc.is_null() && r::b(&tc, "IsDeviceControlled", &[])
    };
    if in_vehicle || remote_ctrl || crate::mechanics::arm_b::arm_cyberware_ui_blocked(&player) {
        suspend_active_state();
        return;
    }
    let player_eid = crate::mechanics::frame_entity_id(&player).unwrap_or(0);
    let now = crate::mechanics::melee::real_time();
    let weapon = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
    let weapon_eid = if weapon.is_null() { 0 } else { crate::mechanics::frame_entity_id(&weapon).unwrap_or(0) };
    let weapon_in_left = crate::mechanics::weapon_in_left_hand();
    let triggers = [shared(154), shared(160)];
    let grips = [shared(155), shared(49)];
    let shared_162 = shared(162);
    let snap = read_hand_world_snapshot();
    // gamePSMLocomotionStates: Jump=4, DoubleJump=5, HoverJump=6, ChargeJump=7, Fall=8 (published by vrik::tick).
    let airborne = matches!(crate::mechanics::vrik::locomotion_snapshot().0, 4..=8);

    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(State::default);
    if st.last_player_eid != 0 && player_eid != 0 && st.last_player_eid != player_eid {
        st.traversal.cancel_active();
        st.deploy.reset();
        st.hybrid.reset();
        st.katana.reset();
        st.effects.release_cloth(0);
        st.effects.release_cloth(1);
        parry::clear_guard_and_sparks();
    }
    st.last_player_eid = player_eid;
    let (is_mantis, is_katana, is_knife, is_fists, heat_exempt) = if weapon_eid == 0 {
        st.cached_weapon_eid = 0;
        st.cached_weapon_flags = (false, false, false, false, false);
        (false, false, false, false, false)
    } else if st.cached_weapon_eid == weapon_eid {
        st.cached_weapon_flags
    } else {
        let flags = classify_active_weapon(&weapon);
        st.cached_weapon_eid = weapon_eid;
        st.cached_weapon_flags = flags;
        flags
    };
    let unarmed = weapon_eid == 0;
    let other_weapon = weapon_eid != 0 && !is_mantis && !is_fists;
    if !st.logged_init {
        st.logged_init = true;
        cvr_host::log!("[blade_protocol] native Rust Blade Protocol 1-to-1 active\n");
    }

    let body_delta = match st.prev_body_origin.replace(snap.body_origin) {
        Some(prev) if snap.valid && len3(sub3(snap.body_origin, prev)) < 1.5 => sub3(snap.body_origin, prev),
        _ => [0.0; 3],
    };
    let prev_blades = st.last_blades;

    let raw_hands: [Option<[f32; 3]>; 2] = [0usize, 1].map(|s| {
        // SAFETY: main-thread raw hand pose (same as VRHandRawWorld, zero script VM round-trip).
        let v = unsafe { cvr_rig::vrik::hand_body::hand_raw_world(s != 0) };
        (v[3] >= 0.5 && v[0].is_finite() && v[1].is_finite() && v[2].is_finite())
            .then_some([v[0], v[1], v[2]])
    });

    // Stage 0: Hybrid <-> Native seamless handoff (`init.lua:8935-8950`) before Deploy ticks!
    let free_side_for_handoff = if weapon_in_left { 1 } else { 0 };
    if !is_mantis
        && st.deploy.was_mantis_equipped()
        && other_weapon
        && CFG.hybrid_enabled.load(Ordering::Relaxed)
        && st.deploy.is_open(free_side_for_handoff)
        && !st.hybrid.is_active()
    {
        st.hybrid.handoff_from_native(free_side_for_handoff, &player, player_eid);
    }

    // Stage 0: Per-hand Mantis Deploy / Retract (real CDPR tracks + BladeSpring) + Stowed Sleeves + Left-Ear Scanner.
    let t0 = perf_on.then(Instant::now);
    let carried_hybrid_side = if unarmed && st.hybrid.is_active() {
        st.hybrid.active_side()
    } else {
        None
    };
    let scanner_open =
        deploy::DeployState::is_ui_scanner_open() || crate::mechanics::vrik::locomotion_snapshot().2 == 1;
    let two_hand_active =
        unsafe { core::ptr::read_volatile(&raw const cvr_rig::vrik::env::CyberpunkVR_TwoHandActive) != 0 };
    let hand_busy = [
        crate::mechanics::arm_b::hand_occupied_for_mantis(&player, 0, shared_162),
        crate::mechanics::arm_b::hand_occupied_for_mantis(&player, 1, shared_162),
    ];
    let holster_recent = crate::mechanics::holster::holster_intent_active(0.6);
    let weapons_forbidden = crate::mechanics::holster::weapons_forbidden(&player);
    let deploy_ctx = deploy::DeployContext {
        unarmed,
        mantis_equipped: is_mantis,
        weapon_is_thermal: is_mantis && st.traversal.cached_element_str() == "thermal",
        fists_selected: is_fists,
        carried_hybrid_side,
        climbing_sides: st.traversal.anchored_sides(),
        mounting: st.traversal.is_mounting(),
        was_gripping: st.traversal.was_gripping_sides(),
        parrying: parry::is_parrying(now),
        touching_world: [
            st.last_contacts[0].as_ref().is_some_and(|c| !c.is_flesh),
            st.last_contacts[1].as_ref().is_some_and(|c| !c.is_flesh),
        ],
        impaling: [
            crate::mechanics::blade::pierce::is_pierce_or_lodged(0),
            crate::mechanics::blade::pierce::is_pierce_or_lodged(1),
        ],
        dive_active: st.traversal.is_dive_active(),
        leap_owns_trigger: [st.traversal.owns_trigger(0), st.traversal.owns_trigger(1)],
        leap_owns_grip: [st.traversal.owns_grip(0), st.traversal.owns_grip(1)],
        airborne,
        dodge_active: traversal::is_dodge_active(now),
        scanner_open,
        hand_busy,
        holster_recent,
        weapons_forbidden,
    };
    let charged_leap_on = CFG.charged_leap.load(Ordering::Relaxed);
    let trav_ref = &mut st.traversal;
    st.deploy.tick(
        &CFG,
        &player,
        player_eid,
        &deploy_ctx,
        &snap,
        triggers,
        grips,
        dt,
        now,
        |s, want_ret, fdt| {
            if charged_leap_on {
                trav_ref.filter_fold(s, want_ret, fdt)
            } else {
                want_ret
            }
        },
    );
    let ns_deploy = t0.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 1: Resolve live blade geometries (Native Mantis, Katana, Knife, or Hybrid free arm).
    let t1 = perf_on.then(Instant::now);
    let mut blades: [Option<BladeGeom>; 2] = [None, None];
    let mut native_mantis_wrists: [Option<[f32; 3]>; 2] = [None, None];
    let mut katana_rig_info: Option<(usize, [f32; 3], [f32; 4], [f32; 3], [f32; 3])> = None;
    if is_mantis {
        if let Some(frame) = read_cyberware_frame_data(false).filter(|f| f.family == 2) {
            for side in 0..2 {
                if frame.wrists[side].iter().all(|v| v.is_finite()) {
                    native_mantis_wrists[side] = Some(frame.wrists[side]);
                }
                if st.deploy.is_open(side) && frame.points[side].len() >= 2 {
                    let pts = &frame.points[side];
                    let base = [pts[0][0], pts[0][1], pts[0][2]];
                    let tip = [pts[pts.len() - 1][0], pts[pts.len() - 1][1], pts[pts.len() - 1][2]];
                    let prev_tip = st.prev_blade_tips[side].replace(tip).unwrap_or(tip);
                    let vel = v3_mul(sub3(tip, prev_tip), 1.0 / dt);
                    let normal = if snap.valid && snap.hand_valid[side] {
                        norm3(snap.hand_right[side])
                    } else {
                        [1.0, 0.0, 0.0]
                    };
                    let edge = if snap.valid && snap.hand_valid[side] {
                        norm3(snap.hand_up[side])
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    blades[side] = Some(BladeGeom {
                        base,
                        tip,
                        prev_tip,
                        normal,
                        edge,
                        vel,
                        speed: len3(vel),
                        is_hybrid: false,
                        is_katana: false,
                        is_knife: false,
                        heat_exempt,
                    });
                } else {
                    st.prev_blade_tips[side] = None;
                }
            }
        }
    } else if (is_katana || is_knife) && !weapon.is_null() && !st.planted_blade.holds(&weapon) {
        let k_side = if weapon_in_left { 0usize } else { 1usize };
        if let Some((base, tip, wq, wp, origin_local, tip_local)) =
            read_katana_segment(&weapon, &snap, k_side, is_knife)
        {
            katana_rig_info = Some((k_side, wp, wq, origin_local, tip_local));
            let prev_tip = st.prev_blade_tips[k_side].replace(tip).unwrap_or(tip);
            let vel = v3_mul(sub3(tip, prev_tip), 1.0 / dt);
            // Exact `katana.lua:542`: weapon flat normal = `rot(weapon_q, (1, 0, 0))` (flips cleanly with reversed knife!).
            let normal = norm3(qrot(wq, [1.0, 0.0, 0.0]));
            let edge = norm3(qrot(wq, [0.0, 1.0, 0.0]));
            blades[k_side] = Some(BladeGeom {
                base,
                tip,
                prev_tip,
                normal,
                edge,
                vel,
                speed: len3(vel),
                is_hybrid: false,
                is_katana,
                is_knife,
                heat_exempt: heat_exempt || is_knife,
            });
        }
        st.prev_blade_tips[1 - k_side] = None;
    }

    // Hybrid free-arm Mantis (1:1 `hybrid_visual.lua` + `hybrid_combat.reds`, yields cleanly to dual-wield/reload/healing).
    let free_side = if unarmed {
        st.hybrid.active_side().unwrap_or(if weapon_in_left { 1 } else { 0 })
    } else if weapon_in_left {
        1
    } else {
        0
    };
    let k_side = if weapon_in_left { 0usize } else { 1usize };
    let hybrid_heat_f32 = st.effects.heat(free_side);
    let hybrid_bloody = st.effects.blood(free_side) >= 0.12;
    let climbing_any_pre = {
        let c = st.traversal.anchored_sides();
        c[0] || c[1]
    };
    let hybrid_dash_protected = traversal::is_dodge_active(now)
        || (climbing_any_pre && grips[free_side] >= 0.42)
        || st.traversal.hand_anchored(free_side)
        || (airborne && CFG.air_dive_enabled.load(Ordering::Relaxed))
        || st.traversal.is_dive_active()
        || st.traversal.owns_grip(free_side)
        || st.traversal.owns_trigger(free_side);
    // The free hand on the sword slides along it with its trigger: that is no hybrid blade.
    let sword_dash_busy = st.katana.two_handed()
        || is_katana
            && !is_knife
            && charged_leap_on
            && st.traversal.is_grounded_for_leap()
            && triggers[k_side] >= 0.55;
    let throwing_held = if weapon.is_null() {
        false
    } else {
        let has_tag = r::b(&weapon, "WeaponHasTag", &[A::Name(CName::hashed("Throwable").0)]);
        if has_tag {
            rt::static_call("MeleeTransition", "CanThrowWeaponObject", &[A::H(&player), A::H(&weapon)])
                .map_or(true, |o| Val::of(&o).bool())
        } else {
            false
        }
    };
    let held_gun = (other_weapon
        && triggers[free_side] >= hybrid::TRIGGER_RELEASE_THRESH
        && r::b(&weapon, "IsRanged", &[]))
    .then(|| gun_press::HeldGun::read(&weapon))
    .flatten();
    let hybrid_ctx = hybrid::HybridTickCtx {
        cfg: &CFG,
        player: &player,
        player_eid,
        other_weapon,
        unarmed,
        mantis_equipped: is_mantis,
        throwing_held,
        weapon_in_left,
        snap: &snap,
        raw_hands,
        triggers,
        gun: held_gun,
        shared_162,
        shared_165: shared(165),
        heat_f32: hybrid_heat_f32,
        bloody: hybrid_bloody,
        passive: scanner_open,
        climbing: climbing_any_pre,
        parrying: parry::is_parrying(now)[free_side],
        dive_active: st.traversal.is_dive_active(),
        touching_world: st.last_contacts[free_side].as_ref().is_some_and(|c| !c.is_flesh),
        dash_protected: hybrid_dash_protected,
        sword_dash_busy,
        hand_busy: hand_busy[free_side] || holster_recent,
        two_hand_active,
        weapons_forbidden,
        dt,
        now,
    };
    let trav_for_h = &mut st.traversal;
    if let Some((h_side, h_geom)) = st.hybrid.tick(&hybrid_ctx, |s, want_ret, fdt| {
        if charged_leap_on && (!is_katana || is_knife) {
            trav_for_h.filter_fold(s, want_ret, fdt)
        } else {
            want_ret
        }
    }) {
        blades[h_side] = Some(h_geom);
    }
    let pending_hybrid_hit = st.hybrid.take_pending_hit();
    if let Some(ref hit) = pending_hybrid_hit {
        if crate::mechanics::blade::vfx::is_flesh_npc(&hit.npc) {
            st.effects.add_flesh_blood(hit.side, hit.blood_amount);
        }
    }
    // Stage 1b: Katana / Knife 0.9.33 controller (knife reversal, palm/index balance + pop, free-drop; native 1H/2H grips preserved).
    let hybrid_side = st.hybrid.active_side().filter(|_| st.hybrid.open);
    // Exact `init.lua:8590-8642`: left-ear Kiroshi scanner works in BOTH native Mantis AND Hybrid Mode (and while scanner is open).
    let scanner_armed = is_mantis && (st.deploy.is_open(0) || st.deploy.is_open(1)) || hybrid_side.is_some();
    st.deploy.tick_ear_scanner_public(&player, &snap, grips[0], dt, scanner_armed);
    let climbing_any = {
        let c = st.traversal.anchored_sides();
        c[0] || c[1]
    };
    let k_ctx = katana::KatanaTickCtx {
        player: &player,
        weapon: &weapon,
        weapon_eid,
        is_katana,
        is_knife,
        native_side: if cvr_rig::vrik::cyberware_natives::weapon_in_left_hand() { 0 } else { 1 },
        snap: &snap,
        triggers,
        grips,
        shared_162,
        cloth_active: [st.effects.cloth_active(0), st.effects.cloth_active(1)],
        climbing: climbing_any,
        air_dive: st.traversal.is_dive_active(),
        surface_stab_can_leave: [
            st.surface_stab.can_leave(0).is_some() || crate::mechanics::blade::pierce::can_leave_in_body(0),
            st.surface_stab.can_leave(1).is_some() || crate::mechanics::blade::pierce::can_leave_in_body(1),
        ],
        planted_embedded: st.planted_blade.holds(&weapon),
        other_planted: st.planted_blade.is_embedded() && !st.planted_blade.holds(&weapon),
        hybrid_side,
        dt,
        now,
    };
    let k_out = st.katana.tick(&k_ctx);
    follow_blood(st, weapon_in_left, now);
    if let Some((l_side, wp, item_id, item_key, shape, home_side, home_local)) = k_out.leave_surface {
        let spec = crate::mechanics::blade::pierce::leave_in_body(l_side, now)
            .or_else(|| st.surface_stab.can_leave(l_side).filter(|_| st.surface_stab.leave(&player, l_side, now)));
        if let Some(spec) = spec {
            let _ = st.planted_blade.plant_in_surface(
                &weapon,
                wp,
                item_id,
                item_key,
                shape,
                home_side,
                home_local,
                l_side,
                spec,
            );
        }
    }
    katana::free_hand(st.katana.out_of_hand());
    if weapon_eid != 0 && (is_katana || is_knife) && !k_out.loose_active && !st.planted_blade.holds(&weapon) {
        let ik = crate::mechanics::belt::m::<[u64; 2]>(&weapon, "GetItemID", &[])
            .ok()
            .map(|id| crate::mechanics::holster::item_key(&id))
            .unwrap_or(0);
        let echo_copy = crate::mechanics::holster::copy_entity_for(ik);
        let _ = st.planted_blade.remember_drawn(weapon_eid, &weapon, echo_copy.as_ref());
        if katana::vetoes_stow(k_side) {
            let _ = st.planted_blade.veto_stow(weapon_eid, now);
        } else {
            let _ = st.planted_blade.restore_drawn(weapon_eid, now);
        }
    }
    for side in 0..2 {
        if k_out.sword_busy_bump[side] > 0.0 {
            st.effects.note_sword_busy(side, now, k_out.sword_busy_bump[side]);
        }
    }
    if k_out.suppress_blade {
        for side in 0..2 {
            if blades[side].is_some_and(|b| b.is_katana || b.is_knife) {
                blades[side] = None;
                st.prev_blade_tips[side] = None;
            }
        }
    }

    let ns_hybrid = t1.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 2: SINGLE shared per-hand world contact raycast (fed to BOTH traversal & effects!).
    let t2 = perf_on.then(Instant::now);
    let mut contacts: [Option<WorldContact>; 2] = [None, None];
    if blades[0].is_some() || blades[1].is_some() {
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if !sq.is_null() {
            for side in 0..2 {
                if crate::mechanics::blade::pierce::is_pierce_or_lodged(side) {
                    continue;
                }
                if let Some(b) = blades[side] {
                    let mut tr = TraceHit::default();
                    let ext = if !b.is_katana && grips[side] >= 0.42 { 0.14 } else { 0.06 };
                    let ext_tip = v3_add(b.tip, v3_mul(norm3(sub3(b.tip, b.base)), ext));
                    if raycast_preset(&sq, b.base, ext_tip, "Bullet logic", false, &mut tr) {
                        let is_self = !tr.entity.is_null() && crate::mechanics::melee::entity_id(&tr.entity) == player_eid;
                        if !is_self {
                            contacts[side] = Some(WorldContact {
                                pos: tr.pos,
                                normal: tr.normal,
                                family: tr.family,
                                is_flesh: tr.is_flesh,
                                entity: if tr.entity.is_null() {
                                    WeakHandle::null()
                                } else {
                                    WeakHandle::from_handle(&tr.entity)
                                },
                            });
                        }
                    }
                }
            }
        }
    }
    let ns_ray = t2.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 3: Traversal (Wall Cling / Climb / Slide / Wall Run / Mantle / Wall Jump / Backflip / Single-Target AirDive).
    let t3 = perf_on.then(Instant::now);
    let deploy_ready = [st.deploy.is_climb_ready(0), st.deploy.is_climb_ready(1)];
    let cur_heat = [st.effects.heat(0), st.effects.heat(1)];
    let mut dash_triggers = triggers;
    if let Some(side) = k_out.trigger_reserved {
        dash_triggers[side] = 0.0;
    }
    let trav_out = st.traversal.tick(
        &CFG,
        &player,
        &weapon,
        is_mantis,
        deploy_ready,
        &snap,
        &blades,
        grips,
        dash_triggers,
        airborne,
        cur_heat,
        dt,
        now,
    );
    for side in 0..2 {
        if trav_out.dive_blood[side] > 0.0 {
            st.effects.add_flesh_blood(side, trav_out.dive_blood[side]);
        }
    }
    let ns_trav = t3.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 4: 3D Parry/Deflect Guard Sync + Physical Effects (Surface Scratch, Clash/Rub, Heat, Blood/Chiburi/Wipe, Corpse Dismember).
    let t4 = perf_on.then(Instant::now);
    let cur_elem = st.traversal.cached_element_str();
    let parry_elems = [
        if hybrid_side == Some(0) { st.hybrid.element_str() } else { cur_elem },
        if hybrid_side == Some(1) { st.hybrid.element_str() } else { cur_elem },
    ];
    parry::update_guard_state(
        &CFG,
        &blades,
        &prev_blades,
        body_delta,
        snap.body_origin,
        snap.head_world,
        snap.head_fwd,
        parry_elems,
        dt,
        now,
    );
    let parry_heat = parry::take_heat_bumps();
    combat_guards::tick(now);
    let bloody_sword = blades.iter().enumerate().any(|(s, b)| {
        b.is_some_and(|bl| bl.is_katana || bl.is_knife) && st.effects.blood(s) > 0.04
    });
    if bloody_sword && (now - st.near_npc_poll_at) >= 0.10 {
        st.near_npc_poll_at = now;
        st.near_npcs.clear();
        collect_nearby_living_npcs(&player, &mut st.near_npcs);
    } else if !bloody_sword {
        st.near_npcs.clear();
    }
    let climb_sides = st.traversal.anchored_sides();
    let climbing_any = climb_sides[0] || climb_sides[1];
    // CRITICAL: `blade_wrists` MUST be the SOLVED wrist world position (`VRPalmWorldPos` / native `frame.wrists`),
    // NOT raw `snap.hand_world_pos` (which equals `raw_hands`), so `raw_hands - blade_wrists` captures wall-stop / PhysX compliance!
    let blade_wrists: [Option<[f32; 3]>; 2] = [0usize, 1].map(|s| {
        if let Some(mw) = native_mantis_wrists[s] {
            return Some(mw);
        }
        let p = unsafe { cvr_rig::vrik::hand_body::palm_world_pos(s != 0) };
        if p[3] >= 0.5 && p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
            Some([p[0], p[1], p[2]])
        } else {
            (snap.valid && snap.hand_valid[s]).then_some(snap.hand_world_pos[s])
        }
    });
    let physx_touch = [
        cvr_rig::vrik::physhands::bp_blade::is_touching_world(0),
        cvr_rig::vrik::physhands::bp_blade::is_touching_world(1),
    ];

    // Direct world-surface stabbing (`surface_stab.lua` + `planted_blade.lua` + `blade_push.lua`)
    for side in 0..2 {
        let b_opt = blades[side].as_ref();
        if st.surface_stab.is_active(side) {
            st.surface_stab.tick(&player, side, weapon_eid, b_opt, now);
        } else {
            st.surface_stab.record(side, b_opt, blade_wrists[side], raw_hands[side], snap.body_origin, now);
            if let Some(b) = b_opt {
                let barred = if climbing_any {
                    Some("climbing")
                } else if st.traversal.is_dive_active() {
                    Some("diving")
                } else if crate::mechanics::blade::pierce::is_pierce_or_lodged(side) {
                    Some("in someone")
                } else if crate::mechanics::blade::pierce::is_about_to_enter(side, now) {
                    Some("someone close")
                } else {
                    None
                };
                if let Some(why) = barred {
                    st.surface_stab.barred(side, why);
                } else {
                    if let Some((hit_pos, hit_norm, mat_name)) =
                        st.surface_stab.scan(&player, side, weapon_eid, b, blade_wrists[side], raw_hands[side], now)
                    {
                        st.effects.spawn_surface_stab_fx(&player, hit_pos, hit_norm, &mat_name);
                    }
                }
            }
        }
        let touching = st.wall_plane[side].filter(|_| st.wall_hold[side]).map(|w| w.normal);
        st.surface_stab.note_against(side, b_opt, touching, now);
    }
    let cur_weapon_ik = if weapon.is_null() {
        0
    } else {
        crate::mechanics::belt::m::<[u64; 2]>(&weapon, "GetItemID", &[])
            .ok()
            .map(|id| crate::mechanics::holster::item_key(&id))
            .unwrap_or(0)
    };
    let embedded_active = st.planted_blade.tick_embedded(
        &player,
        snap.body_origin,
        cur_weapon_ik,
        usize::from(!weapon_in_left),
        &snap,
        grips,
        &mut st.surface_stab,
        dt,
        now,
    );
    if let Some(fallen) = st.planted_blade.fallen.take() {
        if let Some(wp) = st.planted_blade.last_pose {
            st.katana.fall(fallen, wp, now);
        }
    }
    if let Some(((entry, axis, depth), wp, side)) = st.planted_blade.redrawn.take() {
        let w = sword_grip::wrist_for(side, wp, katana::read_local_pose(&weapon).unwrap_or_default());
        crate::mechanics::blade::pierce::left_resumed(crate::mechanics::blade::pierce::Retaken { side, entry, axis, depth, wrist: (w.p, w.q) });
    }
    if let Some((emb, side)) = st.planted_blade.taken.take() {
        if let Some(wp) = st.planted_blade.last_pose {
            let was_left = crate::mechanics::weapon_in_left_hand();
            let wound = emb.in_wound();
            let wrist = st.katana.seize(&player, emb, wp, side, now, wound.is_some());
            if let Some(((entry, axis, depth), w)) = wound.zip(wrist) {
                crate::mechanics::blade::pierce::left_resumed(crate::mechanics::blade::pierce::Retaken { side, entry, axis, depth, wrist: (w.p, w.q) });
            }
            follow_blood(st, was_left, now);
        }
    }
    if embedded_active && (st.planted_blade.holds(&weapon) || !st.planted_blade.is_embedded()) {
        for side in 0..2 {
            if blades[side].is_some_and(|b| b.is_katana || b.is_knife) {
                blades[side] = None;
            }
        }
    }

    let blood_ctx = effects::BloodTickCtx {
        raw_hands,
        prev_raw_hands: st.prev_raw_hands,
        blade_wrists,
        physx_touch,
        blocked: [
            climb_sides[0] || st.surface_stab.is_active(0) || crate::mechanics::blade::pierce::is_pierce_or_lodged(0),
            climb_sides[1] || st.surface_stab.is_active(1) || crate::mechanics::blade::pierce::is_pierce_or_lodged(1),
        ],
        katana_busy: k_out.busy_for_blood,
        two_handed: st.katana.two_handed(),
        near_npcs: &st.near_npcs,
        element: cur_elem,
    };
    st.effects.tick(
        &CFG,
        &player,
        &weapon,
        &blades,
        &prev_blades,
        &contacts,
        &blood_ctx,
        body_delta,
        trav_out.slide_heat,
        parry_heat,
        dt,
        now,
    );

    let ns_fx = t4.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 5: Native PhysX solid blade engine sync + living-NPC kinematic capsules + WallStop fallback.
    let t5 = perf_on.then(Instant::now);
    sync_physx_and_wall_stop(
        st,
        &player,
        &snap,
        &blades,
        blade_wrists,
        raw_hands,
        grips,
        is_mantis,
        is_katana,
        is_knife,
        hybrid_side,
        katana_rig_info,
        k_out.suppress_blade,
        climbing_any,
        dt,
        now,
    );
    let ns_physx = t5.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 6: Enemy hips/knees/steps (`body_lean`) + 35-bone wall struggle IK + corpse wall-nailing (`wall_struggle`).
    let t6 = perf_on.then(Instant::now);
    let pierce_snaps = crate::mechanics::blade::pierce::active_pierce_snapshots();
    let ns_s6_snaps = t6.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
    st.wall_struggle.tick(&pierce_snaps, now);
    let ns_s6_wall = t6.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32).saturating_sub(ns_s6_snaps);
    st.body_lean.tick_pierced(&pierce_snaps, &st.wall_struggle, now, perf_on);
    let ns_s6_after_lean = t6.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
    let player_pos = if snap.valid && snap.body_origin.iter().all(|v| v.is_finite()) {
        snap.body_origin
    } else {
        crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[])
            .map(|p| [p[0], p[1], p[2]])
            .unwrap_or([0.0; 3])
    };
    if is_knife && (now - st.physx_npc_poll_at) >= 0.12 {
        st.physx_npc_poll_at = now;
        st.physx_npcs.clear();
        collect_nearby_npc_handles(&player, 2.4, 4, &mut st.physx_npcs);
    }
    st.body_lean.knife_watch.update(&player, weapon_eid, player_pos, is_knife, &st.physx_npcs, now);
    let free_grab_allowed = (is_katana || is_knife)
        && hybrid_side.is_none()
        && !climbing_any
        && !st.traversal.is_dive_active()
        && !st.effects.cloth_active(free_side);
    if free_grab_allowed && grips[free_side] >= 0.36 && (now - st.physx_npc_poll_at) >= 0.12 {
        st.physx_npc_poll_at = now;
        st.physx_npcs.clear();
        collect_nearby_npc_handles(&player, 2.2, 4, &mut st.physx_npcs);
    }
    let _ = st.body_lean.tick_free_hand(
        free_side,
        grips[free_side],
        &snap,
        free_grab_allowed,
        &st.physx_npcs,
        now,
    );
    let ns_s6_after_free = t6.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);

    // Stage 6b: Per-NPC hit-stop & deferred corpse/downed ragdoll impulses (`impact.lua`).
    impact::tick(now);

    st.prev_raw_hands = raw_hands;
    st.last_blades = blades;
    st.last_contacts = contacts;
    if perf_on {
        let ns_lean = t6.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
        let ns_tot = t_start.map_or(0, |t| t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
        if ns_lean >= 2_000_000 {
            let sp = st.body_lean.last_sub_perf;
            let ns_free = ns_s6_after_free.saturating_sub(ns_s6_after_lean);
            let ns_imp = ns_lean.saturating_sub(ns_s6_after_free);
            cvr_host::log!(
                "[bp-perf] lean-detail snaps={:.1} wall={:.1} init={:.1} sup={:.1} pelv={:.1} leave={:.1} free={:.1} imp={:.1}\n",
                f64::from(ns_s6_snaps) / 1000.0,
                f64::from(ns_s6_wall) / 1000.0,
                f64::from(sp.init_ns) / 1000.0,
                f64::from(sp.support_ns) / 1000.0,
                f64::from(sp.pelvis_ns) / 1000.0,
                f64::from(sp.leaving_ns) / 1000.0,
                f64::from(ns_free) / 1000.0,
                f64::from(ns_imp) / 1000.0,
            );
        }
        st.perf.record([ns_deploy, ns_hybrid, ns_ray, ns_trav, ns_fx, ns_physx, ns_lean, ns_tot]);
    }
    drop(g);

    // Dispatch Hybrid Mantis hit to piercing + `impact.lua` reaction/hit-stop + wound decal AFTER releasing `STATE` mutex!
    if let Some(hit) = pending_hybrid_hit {
        let tid = crate::mechanics::melee::entity_id(&hit.npc);
        if tid != 0 && !crate::mechanics::vr_perks::is_execution_target(tid) {
            let speed = len3(hit.tip_vel);
            let dir_n = norm3(hit.tip_vel);
            if crate::mechanics::blade::vfx::is_flesh_npc(&hit.npc) {
                let fwd = norm3(sub3(hit.tip, hit.base));
                effects::spawn_surface_wound(tid, hit.hit_pos, dir_n, [-fwd[0], -fwd[1], -fwd[2]], false, false);
            }
            if impact::is_downed(&hit.npc) {
                let _ = impact::hit_downed(&hit.npc, hit.hit_pos, dir_n, speed, now);
            } else if impact::accept(tid, hit.side, now, Some(dir_n), speed) {
                let _ = impact::hit(&hit.npc, tid, hit.hit_pos, speed, false, now);
            }
            impact::struck_alive(tid, hit.side, now);
        }
        crate::mechanics::blade::pierce::on_confirmed_hybrid_hit(
            &player,
            &hit.npc,
            hit.side,
            hit.hit_pos,
            hit.tip_vel,
            hit.base,
            hit.tip,
            hit.edge,
        );
    }
}

fn collect_nearby_living_npcs(player: &Handle, out: &mut Vec<[f32; 3]>) {
    let ts = crate::mechanics::game_system("GetTargetingSystem");
    if ts.is_null() {
        return;
    }
    let Some(mut qs) = r::new_struct("TargetSearchQuery") else { return };
    let qv = r::val(&qs);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Complete"));
    r::set(&qv, "maxDistance", 3.5);
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if let (Some(filter), Some(sf)) = (rt::global_call("TSF_NPC", &[]), qv.f("searchFilter")) {
        // SAFETY: filter value matches `searchFilter` field type.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let Some((_, outs)) = rt::call_outs(
        &ts,
        "GetTargetParts",
        &[A::H(player), A::P(qs.as_mut_ptr().cast_const().cast())],
        1,
    ) else {
        return;
    };
    let Some(parts) = outs.first() else { return };
    for part in r::items(&Val::of(parts)).into_iter().take(12) {
        let comp = rt::static_call("TS_TargetPartInfo", "GetComponent", &[A::P(part.ptr.cast_const())])
            .map(|o| Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        let ent = r::o(&comp, "GetEntity", &[]);
        if ent.is_null() || !r::is_a(&ent, "NPCPuppet") || r::b(&ent, "IsDead", &[]) {
            continue;
        }
        if let Ok(p) = crate::mechanics::belt::m::<[f32; 4]>(&ent, "GetWorldPosition", &[]) {
            out.push([p[0], p[1], p[2]]);
        }
    }
}

/// The blood on a blade goes with it to the other hand.
fn follow_blood(st: &mut State, was_left: bool, now: f64) {
    let is_left = crate::mechanics::weapon_in_left_hand();
    if is_left != was_left {
        st.effects.transfer_blood_pass(usize::from(!was_left), usize::from(!is_left), now);
    }
}

fn classify_active_weapon(weapon: &Handle) -> (bool, bool, bool, bool, bool) {
    if weapon.is_null() {
        return (false, false, false, false, false);
    }
    let id = r::id16(weapon, "GetItemID", &[]);
    let mantis_ty = r::ev("gamedataItemType", "Cyb_MantisBlades");
    let katana_ty = r::ev("gamedataItemType", "Wea_Katana");
    let knife_ty = r::ev("gamedataItemType", "Wea_Knife");
    let short_blade_ty = r::ev("gamedataItemType", "Wea_ShortBlade");
    let fists_ty = r::ev("gamedataItemType", "Wea_Fists");
    let is_mantis = rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(mantis_ty)])
        .is_some_and(|o| Val::of(&o).bool());
    let is_katana = !is_mantis
        && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(katana_ty)])
            .is_some_and(|o| Val::of(&o).bool());
    let is_knife = !is_mantis
        && !is_katana
        && (rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(knife_ty)])
            .is_some_and(|o| Val::of(&o).bool())
            || (short_blade_ty >= 0.0
                && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(short_blade_ty)])
                    .is_some_and(|o| Val::of(&o).bool())));
    let is_fists = !is_mantis
        && !is_katana
        && !is_knife
        && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(fists_ty)])
            .is_some_and(|o| Val::of(&o).bool());
    let rec = crate::mechanics::belt::record_name(id.tdbid()).unwrap_or_default();
    let heat_exempt = rec.contains("Thermal") || rec.contains("Errata");
    (is_mantis, is_katana, is_knife, is_fists, heat_exempt)
}

/// Exact `katana.lua:510-544` weapon segment & world orientation:
/// base offset (`0.03` knife / `0.025` katana), chef-knife false-marker clamp (`z > 0.30 -> 0.241`),
/// katana common-tip fix (`|z - 0.75| < 0.025 -> y=-0.0382, z=0.878286`), and knife-safe fallback (`0.22 m` vs `0.878 m`).
fn read_katana_segment(
    weapon: &Handle,
    snap: &HandWorldSnapshot,
    side: usize,
    is_knife: bool,
) -> Option<([f32; 3], [f32; 3], [f32; 4], [f32; 3], [f32; 3], [f32; 3])> {
    let p = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])
        .or_else(|| (snap.valid && snap.hand_valid[side]).then_some(snap.hand_world_pos[side]))?;
    let q = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[])
        .ok()
        .filter(|q| q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3] > 0.25)
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let raw = crate::mechanics::blade::local_end(weapon);
    let raw_len = len3([raw[0], raw[1], raw[2]]);
    let tip_local = if is_knife {
        if raw_len >= 0.08 && raw[2] > 0.05 {
            let z = if raw[2] > 0.30 { 0.241 } else { raw[2] };
            [0.0, raw[1], z]
        } else {
            [0.0, 0.0, 0.22]
        }
    } else if raw_len >= 0.25 {
        let z = if (raw[2] - 0.75).abs() < 0.025 { 0.878286 } else { raw[2] };
        let y = if raw[1].abs() < 0.005 { -0.0382 * z / 0.878286 } else { raw[1] };
        [0.0, y, z]
    } else {
        [0.0, -0.0382, 0.878286]
    };
    let origin_local = [0.0, 0.0, if is_knife { 0.03 } else { 0.025 }];
    let base = v3_add(p, qrot(q, origin_local));
    let tip = v3_add(p, qrot(q, tip_local));
    Some((base, tip, q, p, origin_local, tip_local))
}

/// 1:1 `init.lua:5013-5200` + `katana.lua:530-541` + `init.lua:4401-4489`:
/// Synchronize native PhysX solid blade engine (`bp_blade`), 32 living-NPC kinematic capsules,
/// Katana/Knife PhysX rig anchor, and WallStop fallback (`BladeConstraint::WallStop`).
#[allow(clippy::too_many_arguments)]
fn sync_physx_and_wall_stop(
    st: &mut State,
    player: &Handle,
    snap: &HandWorldSnapshot,
    blades: &[Option<BladeGeom>; 2],
    blade_wrists: [Option<[f32; 3]>; 2],
    raw_hands: [Option<[f32; 3]>; 2],
    grips: [f32; 2],
    is_mantis: bool,
    is_katana: bool,
    is_knife: bool,
    hybrid_side: Option<usize>,
    katana_rig_info: Option<(usize, [f32; 3], [f32; 4], [f32; 3], [f32; 3])>,
    katana_suppressed: bool,
    climbing_any: bool,
    dt: f32,
    now: f64,
) {
    use cvr_rig::vrik::blade_pose::{clear_constraint, configure_constraint, ConstraintMode};
    use cvr_rig::vrik::physhands::bp_blade;

    let want_physx = CFG.physx_enabled.load(Ordering::Relaxed);
    let physx_avail = bp_blade::available();
    if physx_avail {
        if bp_blade::is_enabled() != want_physx {
            bp_blade::set_enabled(want_physx);
        }
        if !st.physx_logged_ready {
            st.physx_logged_ready = true;
            cvr_host::log!("[blade_protocol] PhysX solid blade engine ready (enabled={want_physx})\n");
        }
    }

    let mut left_sim = false;
    let mut right_sim = false;
    let census_ok = physx_avail && want_physx && bp_blade::census_ready();
    if census_ok && !st.physx_logged_census {
        st.physx_logged_census = true;
        let s = bp_blade::stats();
        cvr_host::log!(
            "[blade_protocol] PhysX census ready: actors={} bits=({},{}) statics={}\n",
            s.active_actors,
            s.filter_group_bit_l,
            s.filter_group_bit_r,
            s.census_statics
        );
    }

    if physx_avail {
        let player_pos = if snap.valid && snap.body_origin.iter().all(|v| v.is_finite()) {
            snap.body_origin
        } else {
            crate::mechanics::belt::m::<[f32; 4]>(player, "GetWorldPosition", &[])
                .map(|p| [p[0], p[1], p[2]])
                .unwrap_or([0.0; 3])
        };
        let time_scale = {
            let ts = crate::mechanics::game_system("GetTimeSystem");
            let v = if !ts.is_null() {
                crate::mechanics::belt::m::<f32>(&ts, "GetActiveTimeDilation", &[]).unwrap_or(1.0)
            } else {
                1.0
            };
            if v.is_finite() && v > 0.0 { v } else { 1.0 }
        };
        let blade_sim = want_physx
            && !climbing_any
            && !st.traversal.is_dive_active()
            && !crate::mechanics::vr_perks::finisher_action_active()
            && time_scale >= 0.95;

        let pierce_l = crate::mechanics::blade::pierce::is_pierce_or_lodged(0) || st.surface_stab.is_active(0);
        let pierce_r = crate::mechanics::blade::pierce::is_pierce_or_lodged(1) || st.surface_stab.is_active(1);
        if blade_sim && is_mantis {
            left_sim = st.deploy.is_open(0) && grips[0] < 0.42 && !pierce_l;
            right_sim = st.deploy.is_open(1) && grips[1] < 0.42 && !pierce_r;
        } else if blade_sim {
            if let Some(hs) = hybrid_side {
                left_sim = hs == 0 && !pierce_l;
                right_sim = hs == 1 && !pierce_r;
            }
        }
        let mut mode: i32 = hybrid_side.map_or(-1, |hs| hs as i32);

        // Exact `katana.lua:530-541`: Katana/Knife PhysX anchor & basis quaternion (disabled while piercing or surface-stabbing).
        if blade_sim && (is_katana || is_knife) && !katana_suppressed {
            if let Some((k_side, wp, wq, origin_local, tip_local)) = katana_rig_info {
                let busy_pierce = crate::mechanics::blade::pierce::is_pierce_or_lodged(k_side)
                    || st.surface_stab.is_active(k_side);
                let axis = sub3(tip_local, origin_local);
                let length = len3(axis);
                let min_len = if is_knife { 0.08 } else { 0.45 };
                if !busy_pierce && length >= min_len && length <= 1.20 && axis[2].abs() > 1e-4 && snap.valid && snap.hand_valid[k_side] {
                    let angle = -(axis[1] / axis[2]).atan() * 0.5;
                    let s = 0.5f32.sqrt();
                    let qx = [angle.sin(), 0.0, 0.0, angle.cos()];
                    let qy = [0.0, if k_side == 0 { -s } else { s }, 0.0, s];
                    let basis = qmul(qx, qy);
                    let frac = 0.235 / 0.643;
                    let local_anchor = [
                        origin_local[0],
                        origin_local[1] + axis[1] * frac,
                        origin_local[2] + axis[2] * frac,
                    ];
                    let anchor = v3_add(wp, qrot(wq, local_anchor));
                    let aq = qmul(wq, basis);
                    let solved_wrist = blade_wrists[k_side].unwrap_or(snap.hand_world_pos[k_side]);
                    if bp_blade::push_katana_target(k_side, solved_wrist, anchor, aq, length) {
                        if k_side == 0 {
                            left_sim = true;
                        } else {
                            right_sim = true;
                        }
                        mode = k_side as i32 + 2;
                    }
                }
            }
        }

        bp_blade::sync_state(left_sim, right_sim, player_pos, time_scale.max(0.0001), mode);

        // Exact `init.lua:5013-5100`: Living NPC kinematic capsules (top 3 living NPCs <= 2.2 m).
        if census_ok && (left_sim || right_sim) {
            // Yield capsule immediately when raw hand speed reaches real slash speed (1.55 m/s).
            const MIN_HIT_SPEED: f32 = 1.55;
            if dt > 1e-4 {
                for s in 0..2 {
                    if let (Some(cur), Some(prev)) = (raw_hands[s], st.prev_raw_hands[s]) {
                        let d = sub3(cur, prev);
                        let spd = len3(d) / dt;
                        if spd >= MIN_HIT_SPEED {
                            st.physx_fast_slash[s] = now + 0.14;
                        }
                    }
                }
            }
            if (now - st.physx_npc_poll_at) >= 0.12 {
                st.physx_npc_poll_at = now;
                st.physx_npcs.clear();
                collect_nearby_npc_handles(player, 2.2, 3, &mut st.physx_npcs);
            }
            let solid_l = left_sim && now >= st.physx_fast_slash[0];
            let solid_r = right_sim && now >= st.physx_fast_slash[1];
            let mut caps: Vec<([f32; 3], [f32; 3], f32, u32)> = Vec::with_capacity(32);
            const SLOT_NAMES: [&str; 11] = [
                "Head", "Chest", "Hips", "LeftArm", "RightArm",
                "LeftForeArm", "RightForeArm", "LeftHand", "RightHand",
                "LegLeft", "LegRight",
            ];
            const BONES: [(usize, usize, f32, f32); 9] = [
                (2, 1, 0.145, 0.0),
                (1, 0, 0.085, 0.0),
                (0, 0, 0.105, 0.08),
                (3, 5, 0.062, 0.0),
                (4, 6, 0.062, 0.0),
                (5, 7, 0.052, 0.0),
                (6, 8, 0.052, 0.0),
                (2, 9, 0.105, 0.0),
                (2, 10, 0.105, 0.0),
            ];
            for &(_, ref wh) in &st.physx_npcs {
                if caps.len() >= 31 {
                    break;
                }
                let npc = wh.lock();
                if npc.is_null() || r::b(&npc, "IsDead", &[]) || r::b(&npc, "IsRagdolling", &[]) || !r::b(&npc, "IsActive", &[]) {
                    continue;
                }
                let imp_l = crate::mechanics::blade::pierce::is_pierce_or_lodged(0);
                let imp_r = crate::mechanics::blade::pierce::is_pierce_or_lodged(1);
                let mask = (if solid_l && !imp_l { 1u32 } else { 0 }) | (if solid_r && !imp_r { 2u32 } else { 0 });
                if mask == 0 {
                    continue;
                }
                let mut added = 0usize;
                let slots = r::o(&npc, "GetSlotComponent", &[]);
                if !slots.is_null() {
                    let mut pts: [Option<[f32; 3]>; 11] = [None; 11];
                    for (idx, name) in SLOT_NAMES.iter().enumerate() {
                        if let Some(wt) = crate::blade_natives::slot_frame(slots.instance, CName::hashed(name).0) {
                            let p = wt.position();
                            if p.iter().all(|v| v.is_finite()) {
                                pts[idx] = Some(p);
                            }
                        }
                    }
                    for &(ia, ib, rad, z_add) in &BONES {
                        if caps.len() >= 31 {
                            break;
                        }
                        if let (Some(pa), Some(mut pb)) = (pts[ia], pts[ib]) {
                            pb[2] += z_add;
                            caps.push((pa, pb, rad, mask));
                            added += 1;
                        }
                    }
                }
                if added == 0 && caps.len() <= 30 {
                    if let Ok(pos) = crate::mechanics::belt::m::<[f32; 4]>(&npc, "GetWorldPosition", &[]) {
                        if pos[0].is_finite() && pos[1].is_finite() && pos[2].is_finite() {
                            caps.push(([pos[0], pos[1], pos[2] + 0.30], [pos[0], pos[1], pos[2] + 1.32], 0.155, mask));
                            caps.push(([pos[0], pos[1], pos[2] + 1.48], [pos[0], pos[1], pos[2] + 1.66], 0.105, mask));
                        }
                    }
                }
            }
            bp_blade::push_npc_capsules_raw(&caps);
            st.physx_people_active = !caps.is_empty();
        } else if st.physx_people_active {
            bp_blade::push_npc_capsules_raw(&[]);
            st.physx_people_active = false;
        }
    }

    // Exact `init.lua:4401-4489`: WallStop fallback when native PhysX walls are unavailable/disabled (or Katana).
    let native_walls = census_ok;
    let wall_stop_on = CFG.wall_stop.load(Ordering::Relaxed);
    if (native_walls && !is_katana && !is_knife) || !wall_stop_on {
        for s in 0..2 {
            if st.wall_hold[s] {
                st.wall_hold[s] = false;
                clear_constraint(s as i32);
            }
            st.wall_plane[s] = None;
        }
        return;
    }
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return;
    }
    for side in 0..2 {
        let mut blade = blades[side];
        if native_walls && blade.is_none_or(|b| !b.is_katana && !b.is_knife) {
            blade = None;
        }
        let gripping = grips[side] >= 0.42;
        let active_blade = blade.filter(|b| {
            (b.is_katana || b.is_knife || !gripping)
                && snap.valid
                && snap.hand_valid[side]
                && !st.surface_stab.is_active(side)
                && !crate::mechanics::blade::pierce::is_pierce_or_lodged(side)
        });
        if st.surface_stab.is_active(side) {
            st.wall_hold[side] = false;
            st.wall_plane[side] = None;
            continue;
        }
        if let Some(b) = active_blade {
            let tracked_wrist = blade_wrists[side].unwrap_or(snap.hand_world_pos[side]);
            let wrist = raw_hands[side].unwrap_or(tracked_wrist);
            let shift = sub3(wrist, tracked_wrist);
            let free_base = v3_add(b.base, shift);
            let free_tip = v3_add(b.tip, shift);
            let prev = st.wall_plane[side];
            let mut tr = TraceHit::default();
            let mut hit = false;
            if let Some(pp) = prev {
                let depth = dot3(sub3(free_tip, pp.point), pp.normal);
                let contact_tip = v3_add(free_tip, v3_mul(pp.normal, -depth));
                let s0 = v3_add(contact_tip, v3_mul(pp.normal, 0.035));
                let s1 = v3_add(contact_tip, v3_mul(pp.normal, -0.035));
                hit = raycast_group(&sq, s0, s1, "Static", false, false, &mut tr);
            }
            if !hit {
                let axis = norm3(sub3(free_tip, free_base));
                let ext = v3_add(free_tip, v3_mul(axis, 0.012));
                hit = raycast_group(&sq, free_base, ext, "Static", false, false, &mut tr);
            }
            let plane = if hit && tr.pos.iter().all(|v| v.is_finite()) && len3(tr.normal) > 0.5 {
                let (p, n) = if let Some(pp) = prev {
                    if dot3(pp.normal, tr.normal) >= 0.98 && dot3(sub3(tr.pos, pp.point), tr.normal).abs() <= 0.012 {
                        (pp.point, pp.normal)
                    } else {
                        (tr.pos, tr.normal)
                    }
                } else {
                    (tr.pos, tr.normal)
                };
                let wp = WallPlane { point: p, normal: n, at: now };
                st.wall_plane[side] = Some(wp);
                Some(wp)
            } else if let Some(pp) = prev.filter(|pp| now - pp.at <= 0.035) {
                Some(pp)
            } else {
                st.wall_plane[side] = None;
                None
            };
            if let Some(wp) = plane {
                let pen = dot3(sub3(free_tip, wp.point), wp.normal)
                    .min(dot3(sub3(free_base, wp.point), wp.normal));
                if (-0.42..=0.006).contains(&pen) {
                    let plane_wrist = v3_add(wrist, v3_mul(wp.normal, 0.003 - pen));
                    configure_constraint(side as i32, ConstraintMode::WallStop, Some(plane_wrist), wp.normal, 0.14);
                    if !st.wall_hold[side] && now - st.wall_cue[side] >= 0.28 {
                        st.wall_cue[side] = now;
                        play_haptic(if side == 0 { 1 } else { 2 }, 0.30, 32.0);
                        play_sound(player, "w_cyb_mantis_scrape_medium");
                    }
                    st.wall_hold[side] = true;
                } else if st.wall_hold[side] {
                    st.wall_hold[side] = false;
                    clear_constraint(side as i32);
                }
            } else if st.wall_hold[side] {
                st.wall_hold[side] = false;
                clear_constraint(side as i32);
            }
        } else if st.wall_hold[side] {
            st.wall_hold[side] = false;
            st.wall_plane[side] = None;
            clear_constraint(side as i32);
        }
    }
}

fn collect_nearby_npc_handles(player: &Handle, max_dist: f32, limit: usize, out: &mut Vec<(u64, WeakHandle)>) {
    let ts = crate::mechanics::game_system("GetTargetingSystem");
    if ts.is_null() {
        return;
    }
    let Some(mut qs) = r::new_struct("TargetSearchQuery") else { return };
    let qv = r::val(&qs);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Complete"));
    r::set(&qv, "maxDistance", f64::from(max_dist));
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if let (Some(filter), Some(sf)) = (rt::global_call("TSF_NPC", &[]), qv.f("searchFilter")) {
        // SAFETY: filter value matches `searchFilter` field type.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let Some((_, outs)) = rt::call_outs(
        &ts,
        "GetTargetParts",
        &[A::H(player), A::P(qs.as_mut_ptr().cast_const().cast())],
        1,
    ) else {
        return;
    };
    let Some(parts) = outs.first() else { return };
    for part in r::items(&Val::of(parts)).into_iter().take(24) {
        if out.len() >= limit {
            break;
        }
        let comp = rt::static_call("TS_TargetPartInfo", "GetComponent", &[A::P(part.ptr.cast_const())])
            .map(|o| Val::of(&o).handle())
            .unwrap_or_else(Handle::null);
        let ent = r::o(&comp, "GetEntity", &[]);
        if ent.is_null() || !r::is_a(&ent, "NPCPuppet") || r::b(&ent, "IsDead", &[]) {
            continue;
        }
        let eid = crate::mechanics::melee::entity_id(&ent);
        if eid != 0 && !out.iter().any(|(k, _)| *k == eid) {
            out.push((eid, WeakHandle::from_handle(&ent)));
        }
    }
}

// ------------------------------------------------------------------ Dev Console Command (`bp ...`)

pub(in crate::mechanics) fn dev_cmd(args: &str) -> String {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let sub = parts.first().copied().unwrap_or("status");
    let player = crate::mechanics::belt::player();
    let now = crate::mechanics::melee::real_time();

    match sub {
        "status" => {
            with_state(|st| {
                let (mp, mb, bd, cg) = parry::stats();
                format!(
                    "enabled={} deploy=({:.2},{:.2},inst={}) hybrid(installed={},open={},prog={:.2},strikes={}) mode={:?} heat=({:.2},{:.2}) blood=({:.2},{:.2}) parry(m={},blk={},bul={},xg={}) scratches={} stabs={} planted={} tires={} clashes={} chiburi={} drips={} quenches={} corpseDism={} climbs={} backflips={} dives={} lean(hips={},steps={},wall={},pins={}) katana({})",
                    CFG.enabled.load(Ordering::Relaxed),
                    st.deploy.progress(0),
                    st.deploy.progress(1),
                    st.deploy.has_mantis_installed(),
                    st.hybrid.has_mantis_installed,
                    st.hybrid.open,
                    st.hybrid.progress,
                    st.hybrid.strike_count,
                    st.traversal.mode,
                    st.effects.heat(0),
                    st.effects.heat(1),
                    st.effects.blood(0),
                    st.effects.blood(1),
                    mp, mb, bd, cg,
                    st.effects.scratch_count,
                    st.surface_stab.stab_count,
                    st.planted_blade.embedded_count,
                    st.effects.tire_pop_count,
                    st.effects.clash_count,
                    st.effects.chiburi_count,
                    st.effects.drip_count,
                    st.effects.quench_count,
                    st.effects.corpse_dismember_count,
                    st.traversal.climb_count,
                    st.traversal.backflip_count,
                    st.traversal.dive_count,
                    st.body_lean.pelvis_active_count,
                    st.body_lean.steps_taken_total,
                    st.wall_struggle.struggle_count,
                    st.wall_struggle.corpse_pin_count,
                    st.katana.summary(),
                )
            })
        }
        "perf" => {
            if let Some(arg) = parts.get(1).copied() {
                if arg == "on" || arg == "1" {
                    PERF_ENABLED.store(true, Ordering::Relaxed);
                    with_state(|st| st.perf = PerfStats::default());
                    return "bp perf sampling enabled".to_string();
                } else if arg == "off" || arg == "0" {
                    PERF_ENABLED.store(false, Ordering::Relaxed);
                    return "bp perf sampling disabled".to_string();
                } else if arg == "reset" {
                    with_state(|st| st.perf = PerfStats::default());
                    return "bp perf counters reset".to_string();
                }
            }
            with_state(|st| st.perf.report())
        }
        "inspect" => {
            let p_names = [
                "pco_mantis_stowed_left",
                "pco_mantis_stowed_right",
                "pco_mantis_hybrid_slots",
                "pco_mantis_hybrid_edge_left",
                "pco_mantis_hybrid_mech_left",
                "pco_mantis_hybrid_skin_left",
                "pco_mantis_hybrid_edge_right",
                "pco_mantis_hybrid_mech_right",
                "pco_mantis_hybrid_skin_right",
            ];
            let mut p_found = 0usize;
            let mut p_missing = Vec::new();
            let mut stowed_masks = [0u64; 2];
            for (idx, name) in p_names.iter().enumerate() {
                let c = r::o(&player, "FindComponentByName", &[A::Name(CName::hashed(name).0)]);
                if !c.is_null() {
                    p_found += 1;
                    if idx < 2 {
                        stowed_masks[idx] = rt::field(&c, "chunkMask")
                            .map(|f| unsafe { *(f.ptr as *const u64) })
                            .unwrap_or(0);
                    }
                } else {
                    p_missing.push(*name);
                }
            }
            let w = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
            let (w_root, w_fin, w_fin_mask) = if w.is_null() {
                (false, false, 0u64)
            } else {
                let cr = r::o(&w, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_root").0)]);
                let cf = r::o(&w, "FindComponentByName", &[A::Name(CName::hashed("pco_katana_finish").0)]);
                let fm = if cf.is_null() {
                    0
                } else {
                    rt::field(&cf, "chunkMask")
                        .map(|f| unsafe { *(f.ptr as *const u64) })
                        .unwrap_or(0)
                };
                (!cr.is_null(), !cf.is_null(), fm)
            };
            let ov = with_state(|st| st.effects.overlay_summary());
            format!(
                "player_pco={p_found}/9 missing={:?} stowed_masks=({:#x},{:#x}) weapon_pco(root={w_root},finish={w_fin},mask={w_fin_mask:#x}) {ov}",
                p_missing, stowed_masks[0], stowed_masks[1]
            )
        }
        "physx" => {
            let s = cvr_rig::vrik::physhands::bp_blade::stats();
            let touch = (
                cvr_rig::vrik::physhands::bp_blade::is_touching_world(0),
                cvr_rig::vrik::physhands::bp_blade::is_touching_world(1),
            );
            let imp = (
                cvr_rig::vrik::physhands::bp_blade::impale_count(0),
                cvr_rig::vrik::physhands::bp_blade::impale_count(1),
            );
            let cm = (
                cvr_rig::vrik::blade_pose::constraint_mode(0),
                cvr_rig::vrik::blade_pose::constraint_mode(1),
            );
            format!(
                "physx avail={} enabled={} census={} sim={} fetch={} scenes={} actors={} npcs={} bits=({},{}) statics={} contacts=({},{}) touch=({},{}) impale=({},{}) off=({:.3}m,{:.3}m) ang=({:.1}d,{:.1}d) constraint=({:?},{:?})",
                cvr_rig::vrik::physhands::bp_blade::available(),
                s.enabled,
                s.census_ready,
                s.sim_steps,
                s.fetch_steps,
                s.world_scene_changes,
                s.active_actors,
                s.active_npc_capsules,
                s.filter_group_bit_l,
                s.filter_group_bit_r,
                s.census_statics,
                s.contacts_l,
                s.contacts_r,
                touch.0,
                touch.1,
                imp.0,
                imp.1,
                s.feedback_off_l,
                s.feedback_off_r,
                s.feedback_ang_l,
                s.feedback_ang_r,
                cm.0,
                cm.1,
            )
        }
        "deploy" | "retract" => {
            let open = sub == "deploy";
            let which = parts.get(1).copied().unwrap_or("both");
            with_state(|st| {
                match which {
                    "l" | "left" | "0" => st.deploy.set_target(&player, 0, open, false, now),
                    "r" | "right" | "1" => st.deploy.set_target(&player, 1, open, false, now),
                    _ => {
                        st.deploy.set_target(&player, 0, open, false, now);
                        st.deploy.set_target(&player, 1, open, false, now);
                    }
                }
                format!("mantis {sub}({which}) -> deploy=({:.2},{:.2})", st.deploy.progress(0), st.deploy.progress(1))
            })
        }
        "hybrid" => {
            let open = parts.get(1).copied().unwrap_or("on") != "off";
            let side = parts.get(2).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
            with_state(|st| {
                st.hybrid.has_mantis_installed = true;
                st.hybrid.force_deploy(&player, side, open, true, now);
                format!("hybrid side={side} open={open} prog={:.2}", st.hybrid.progress)
            })
        }
        "heat" => {
            let val = parts.get(1).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.85);
            with_state(|st| {
                st.effects.set_heat(0, val);
                st.effects.set_heat(1, val);
                format!("heat set to {val:.2}")
            })
        }
        "blood" => {
            let val = parts.get(1).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.90);
            with_state(|st| {
                st.effects.set_blood(0, val);
                st.effects.set_blood(1, val);
                format!("blood set to {val:.2}")
            })
        }
        "chiburi" => {
            with_state(|st| {
                let side = if st.last_blades[1].is_some() { 1 } else { 0 };
                let blade = st.last_blades[side].unwrap_or_else(|| {
                    let pos = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
                    let fwd = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
                    let base = [pos[0] + fwd[0] * 0.4, pos[1] + fwd[1] * 0.4, pos[2] + 1.25];
                    BladeGeom {
                        base,
                        tip: v3_add(base, [fwd[0] * 0.5, fwd[1] * 0.5, 0.0]),
                        edge: norm3([fwd[0], fwd[1], -0.2]),
                        ..Default::default()
                    }
                });
                st.effects.force_chiburi(&player, &blade, side, now);
                format!("chiburi fired side={side} total={} blood={:.2}", st.effects.chiburi_count, st.effects.blood(side))
            })
        }
        "backflip" => {
            with_state(|st| {
                let fwd = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
                st.traversal.start_backflip(&player, [-fwd[0], -fwd[1], 0.0], now);
                format!("native 360 backflip started count={}", st.traversal.backflip_count)
            })
        }
        "scratch" => {
            with_state(|st| {
                let pos = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
                let fwd = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
                let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
                let mut tr = TraceHit::default();
                let start = [pos[0], pos[1], pos[2] + 1.25];
                let end = [start[0] + fwd[0] * 4.0, start[1] + fwd[1] * 4.0, start[2] - 1.5];
                if raycast_preset(&sq, start, end, "Bullet logic", false, &mut tr) {
                    let c = WorldContact {
                        pos: tr.pos,
                        normal: tr.normal,
                        family: tr.family,
                        is_flesh: false,
                        entity: WeakHandle::null(),
                    };
                    st.effects.force_scratch(&player, &c, 1, now);
                    format!("scratch spawned fam={:?} total={}", tr.family, st.effects.scratch_count)
                } else {
                    "no static surface in 4m front/down ray".to_string()
                }
            })
        }
        "world_strike" => {
            with_state(|st| {
                let pos = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldPosition", &[]).unwrap_or([0.0; 4]);
                let fwd = crate::mechanics::belt::m::<[f32; 4]>(&player, "GetWorldForward", &[]).unwrap_or([0.0, 1.0, 0.0, 0.0]);
                let w = crate::mechanics::frame_active_weapon(&player).unwrap_or_else(|_| Handle::null());
                let base = [pos[0] + fwd[0] * 0.45, pos[1] + fwd[1] * 0.45, pos[2] + 1.25];
                let tip = v3_add(base, [fwd[0] * 0.65, fwd[1] * 0.65, 0.0]);
                let blade = st.last_blades[1].unwrap_or(BladeGeom {
                    base,
                    tip,
                    edge: norm3([fwd[0], fwd[1], 0.0]),
                    speed: 4.0,
                    ..Default::default()
                });
                let c = WorldContact {
                    pos: tip,
                    normal: [-fwd[0], -fwd[1], 0.0],
                    family: SurfaceFamily::Glass,
                    is_flesh: false,
                    entity: WeakHandle::null(),
                };
                let outcome = st.effects.try_world_strike(&player, &w, &blade, &c, true, now);
                format!("world_strike outcome={outcome} weapon_null={}", w.is_null())
            })
        }
        "equip_mantis" => {
            match crate::mechanics::vrik_mirror::equip_cyberware("mantis") {
                Ok(rec) => format!("equip_cyberware(mantis) started: {rec}"),
                Err(e) => format!("equip_cyberware(mantis) err: {e}"),
            }
        }
        "on" | "off" => {
            let en = sub == "on";
            CFG.enabled.store(en, Ordering::Relaxed);
            if !en {
                detach();
            }
            format!("blade_protocol enabled={en}")
        }
        _ => "usage: bp [status|perf|deploy [l|r|both]|retract [l|r|both]|hybrid [on|off]|heat <v>|blood <v>|chiburi|backflip|scratch|on|off]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_segments_exact_ericson() {
        // Crossing perpendicular segments separated by 0.15 m in Z.
        let (d, c1, c2) = closest_segments([-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.15], [0.0, 1.0, 0.15]);
        assert!((d - 0.15).abs() < 1e-5);
        assert!(len3(sub3(c1, [0.0, 0.0, 0.0])) < 1e-5);
        assert!(len3(sub3(c2, [0.0, 0.0, 0.15])) < 1e-5);
    }

    #[test]
    fn material_classifier_covers_all_9_families_and_flesh() {
        assert_eq!(classify_material("metal_car_painted.physmat"), (SurfaceFamily::MetalCar, false));
        assert_eq!(classify_material("cyberware_chrome"), (SurfaceFamily::Metal, false));
        assert_eq!(classify_material("concrete_wet"), (SurfaceFamily::Concrete, false));
        assert_eq!(classify_material("wood_plank"), (SurfaceFamily::Wood, false));
        assert_eq!(classify_material("plexiglass_window"), (SurfaceFamily::Glass, false));
        assert_eq!(classify_material("rubber_tire"), (SurfaceFamily::Rubber, false));
        assert_eq!(classify_material("upholstery_leather"), (SurfaceFamily::Fabric, false));
        assert_eq!(classify_material("plastic_panel"), (SurfaceFamily::Plastic, false));
        assert_eq!(classify_material("flesh_torso"), (SurfaceFamily::Default, true));
    }
}
