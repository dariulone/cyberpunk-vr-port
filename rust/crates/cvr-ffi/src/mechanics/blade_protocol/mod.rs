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
pub mod deploy;
pub mod effects;
pub mod hybrid;
pub mod katana;
pub mod parry;
pub mod posture;
pub mod traversal;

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
    pub parry_enabled: AtomicBool,
    pub bullet_deflect_enabled: AtomicBool,
    pub bullet_aim_mode: AtomicI32, // 0=Hybrid, 1=PureAngle, 2=AutoToShooter
    pub bullet_require_perk: AtomicBool,
    pub surface_scratch_enabled: AtomicBool,
    pub heat_enabled: AtomicBool,
    pub blood_enabled: AtomicBool,
    pub corpse_dismember_enabled: AtomicBool,
    pub finisher_resistance: AtomicBool,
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
            parry_enabled: AtomicBool::new(true),
            bullet_deflect_enabled: AtomicBool::new(true),
            bullet_aim_mode: AtomicI32::new(0),
            bullet_require_perk: AtomicBool::new(false),
            surface_scratch_enabled: AtomicBool::new(true),
            heat_enabled: AtomicBool::new(true),
            blood_enabled: AtomicBool::new(true),
            corpse_dismember_enabled: AtomicBool::new(true),
            finisher_resistance: AtomicBool::new(true),
        }
    }
}

pub static CFG: Config = Config::defaults();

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

/// Ericson §5.1.9 exact closest distance and points between 3D segments `[p1, q1]` and `[p2, q2]`.
pub fn closest_segments(p1: [f32; 3], q1: [f32; 3], p2: [f32; 3], q2: [f32; 3]) -> (f32, [f32; 3], [f32; 3]) {
    let d1 = sub3(q1, p1);
    let d2 = sub3(q2, p2);
    let r = sub3(p1, p2);
    let a = dot3(d1, d1);
    let e = dot3(d2, d2);
    let f = dot3(d2, r);
    let (mut s, mut t) = (0.0f32, 0.0f32);
    if a <= 1e-6 && e <= 1e-6 {
        return (len3(sub3(p1, p2)), p1, p2);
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
    (len3(sub3(c1, c2)), c1, c2)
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

pub fn depot_has(path: &str) -> bool {
    // SAFETY: read-only depot presence check.
    unsafe { crate::archive_ext::rt_depot_exists(crate::archive_ext::rt_depot_get(), resource_path(path)) }
}

/// Spawn any `.effect` via `FxSystem.SpawnEffect` using a stack-allocated `gameFxResource` hash.
pub fn spawn_fx_oriented(path: &str, pos: [f32; 3], dir: [f32; 3], up: [f32; 3]) -> Option<Handle> {
    let hash = resource_path(path);
    // SAFETY: check depot before asking FxSystem so missing optional assets fail silently.
    if unsafe { !crate::archive_ext::rt_depot_exists(crate::archive_ext::rt_depot_get(), hash) } {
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
    let mut g = FIN_GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let fg = g.get_or_insert_with(FinisherGuards::default);
    if active {
        fg.exec_guarded.insert(tid, now + 5.5);
        fg.police_finish.insert(tid, now + 45.0);
    } else {
        fg.exec_guarded.remove(&tid);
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
    if !target.is_null()
        && r::is_a(&target, "NPCPuppet")
        && is_combo_guarded(crate::mechanics::melee::entity_id(&target), crate::mechanics::melee::real_time())
    {
        call.skip();
        return;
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
const PERF_STAGES: usize = 6; // deploy, hybrid, raycast, traversal, parry+effects, total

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
            "frames={} avg={avg:.1}us p50={p50:.1}us p99={p99:.1}us max={max:.1}us >500us={} (deploy={:.1}us hybrid={:.1}us ray={:.1}us trav={:.1}us fx={:.1}us)",
            self.frames,
            self.over_500us,
            (self.sum_ns[0] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[1] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[2] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[3] as f64 / self.frames as f64) / 1000.0,
            (self.sum_ns[4] as f64 / self.frames as f64) / 1000.0,
        )
    }
}

// ------------------------------------------------------------------ Master Orchestrator State

struct State {
    deploy: deploy::DeployState,
    hybrid: hybrid::HybridState,
    traversal: traversal::TraversalState,
    effects: effects::EffectsState,
    katana: katana::KatanaState,
    perf: PerfStats,
    prev_blade_tips: [Option<[f32; 3]>; 2],
    prev_raw_hands: [Option<[f32; 3]>; 2],
    prev_body_origin: Option<[f32; 3]>,
    last_blades: [Option<BladeGeom>; 2],
    last_contacts: [Option<WorldContact>; 2],
    near_npc_poll_at: f64,
    near_npcs: Vec<[f32; 3]>,
    cached_weapon_eid: u64,
    cached_weapon_flags: (bool, bool, bool, bool, bool),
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
            perf: PerfStats::default(),
            prev_blade_tips: [None, None],
            prev_raw_hands: [None, None],
            prev_body_origin: None,
            last_blades: [None, None],
            last_contacts: [None, None],
            near_npc_poll_at: 0.0,
            near_npcs: Vec::new(),
            cached_weapon_eid: 0,
            cached_weapon_flags: (false, false, false, false, false),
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

/// Hook table installed once by `reds_hooks::install_all()`.
pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 13] = [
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
];

pub(super) const EXTRA_HOOKS: [(&str, &str, Kind, HookFn); 1] = [
    ("NPCPuppet", "OnResurrected", Kind::After, on_npc_resurrected),
];

pub(super) const STATIC_HOOKS: [(&str, &str, Kind, HookFn); 1] = [
    ("GameObject", "PlayVoiceOver", Kind::Override, on_play_vo),
];

pub(in crate::mechanics) fn detach() {
    if let Ok(mut g) = STATE.lock() {
        if let Some(st) = g.as_mut() {
            st.deploy.reset();
            st.hybrid.reset();
            st.traversal.reset();
            st.effects.reset();
            st.katana.reset();
            st.prev_blade_tips = [None, None];
            st.prev_raw_hands = [None, None];
            st.prev_body_origin = None;
            st.last_blades = [None, None];
            st.last_contacts = [None, None];
            st.near_npcs.clear();
            st.near_npc_poll_at = 0.0;
            st.cached_weapon_eid = 0;
            st.cached_weapon_flags = (false, false, false, false, false);
        }
    }
    parry::reset();
    posture::clear_all();
    cvr_rig::vrik::sword_pair::reset_all();
    if let Ok(mut g) = FIN_GUARDS.lock() {
        *g = None;
    }
}

/// Main per-frame update called from `mechanics::update_frame`.
pub(in crate::mechanics) fn tick(dt: f32) {
    if !CFG.enabled.load(Ordering::Relaxed) || dt <= 0.0 || dt > 0.2 {
        return;
    }
    let t_start = Instant::now();
    let player = crate::mechanics::belt::player();
    if player.is_null() {
        return;
    }
    if shared(31) > 0.5 || crate::mechanics::is_lobby_active() {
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

    // Stage 0: Per-hand Mantis Deploy / Retract (real CDPR tracks + BladeSpring) + Stowed Sleeves + Left-Ear Scanner.
    let t0 = Instant::now();
    let deploy_ctx = deploy::DeployContext {
        unarmed,
        mantis_equipped: is_mantis,
        fists_selected: is_fists,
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
        airborne,
        dodge_active: traversal::is_dodge_active(now),
    };
    st.deploy.tick(&CFG, &player, player_eid, &deploy_ctx, &snap, triggers, grips, dt, now);
    let ns_deploy = t0.elapsed().as_nanos().min(u32::MAX as u128) as u32;

    // Stage 1: Resolve live blade geometries (Native Mantis, Katana, Knife, or Hybrid free arm).
    let t1 = Instant::now();
    let mut blades: [Option<BladeGeom>; 2] = [None, None];
    if is_mantis {
        if let Some(frame) = read_cyberware_frame_data(false).filter(|f| f.family == 2) {
            for side in 0..2 {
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
    } else if (is_katana || is_knife) && !weapon.is_null() {
        let k_side = if weapon_in_left { 0usize } else { 1usize };
        if let Some((base, tip)) = read_katana_segment(&weapon, &snap, k_side) {
            let prev_tip = st.prev_blade_tips[k_side].replace(tip).unwrap_or(tip);
            let vel = v3_mul(sub3(tip, prev_tip), 1.0 / dt);
            let normal = if snap.valid && snap.hand_valid[k_side] {
                norm3(snap.hand_right[k_side])
            } else {
                [1.0, 0.0, 0.0]
            };
            let edge = if snap.valid && snap.hand_valid[k_side] {
                norm3(snap.hand_up[k_side])
            } else {
                [0.0, 0.0, 1.0]
            };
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

    // Hybrid free-arm Mantis (runs ONLY while holding another non-fists weapon AND optional hybrid visuals exist).
    let free_side = if weapon_in_left { 1 } else { 0 };
    let hybrid_heat_stage = ((st.effects.heat(free_side) * 30.0).round() as u32).clamp(0, 30);
    let hybrid_bloody = st.effects.blood(free_side) >= 0.12;
    if let Some((h_side, h_geom)) = st.hybrid.tick(
        &CFG,
        &player,
        player_eid,
        other_weapon,
        is_mantis,
        weapon_in_left,
        &snap,
        triggers,
        shared_162,
        hybrid_heat_stage,
        hybrid_bloody,
        dt,
        now,
    ) {
        blades[h_side] = Some(h_geom);
    }
    let pending_hybrid_hit = st.hybrid.take_pending_hit();
    if let Some(ref hit) = pending_hybrid_hit {
        if crate::mechanics::blade::vfx::is_flesh_npc(&hit.npc) {
            st.effects.add_flesh_blood(hit.side, hit.blood_amount);
        }
    }
    // Stage 1b: Katana / Knife 0.9.33 controller (SwordPair 2H, hilt guard clearance, continuous slide,
    // 1H home_grip, seamless 2H pass, knife trigger reversal, palm/index balance + pop, free-drop).
    let hybrid_side = if st.hybrid.open { Some(free_side) } else { None };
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
        native_side: if weapon_in_left { 0 } else { 1 },
        snap: &snap,
        triggers,
        grips,
        shared_162,
        cloth_active: [st.effects.cloth_active(0), st.effects.cloth_active(1)],
        climbing: climbing_any,
        air_dive: st.traversal.is_dive_active(),
        hybrid_side,
        dt,
        now,
    };
    let k_out = st.katana.tick(&k_ctx);
    if let Some((from, to)) = k_out.blood_pass {
        st.effects.transfer_blood_pass(from, to, now);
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

    let ns_hybrid = t1.elapsed().as_nanos().min(u32::MAX as u128) as u32;

    // Stage 2: SINGLE shared per-hand world contact raycast (fed to BOTH traversal & effects!).
    let t2 = Instant::now();
    let mut contacts: [Option<WorldContact>; 2] = [None, None];
    if blades[0].is_some() || blades[1].is_some() {
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if !sq.is_null() {
            for side in 0..2 {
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
    let ns_ray = t2.elapsed().as_nanos().min(u32::MAX as u128) as u32;

    // Stage 3: Traversal (Wall Cling / Climb / Slide / Wall Run / Mantle / Wall Jump / Backflip / Single-Target AirDive).
    let t3 = Instant::now();
    let deploy_ready = [st.deploy.is_climb_ready(0), st.deploy.is_climb_ready(1)];
    let cur_heat = [st.effects.heat(0), st.effects.heat(1)];
    let trav_out = st.traversal.tick(
        &CFG,
        &player,
        &weapon,
        is_mantis,
        deploy_ready,
        &snap,
        &blades,
        grips,
        triggers,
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
    let ns_trav = t3.elapsed().as_nanos().min(u32::MAX as u128) as u32;

    // Stage 4: 3D Parry/Deflect Guard Sync + Physical Effects (Surface Scratch, Clash/Rub, Heat, Blood/Chiburi/Wipe, Corpse Dismember).
    let t4 = Instant::now();
    parry::update_guard_state(
        &CFG,
        &blades,
        &prev_blades,
        body_delta,
        snap.body_origin,
        snap.head_world,
        snap.head_fwd,
        dt,
        now,
    );
    let parry_heat = parry::take_heat_bumps();
    let raw_hands: [Option<[f32; 3]>; 2] = [0usize, 1].map(|s| {
        unsafe {
            crate::script_call::call_native::<[f32; 4]>(
                "VRHandRawWorld",
                &[crate::script_call::Value::Int32(s as i32)],
            )
        }
        .filter(|v| v[3] >= 0.5 && v[0].is_finite() && v[1].is_finite() && v[2].is_finite())
        .map(|v| [v[0], v[1], v[2]])
    });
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
    let blood_ctx = effects::BloodTickCtx {
        raw_hands,
        prev_raw_hands: st.prev_raw_hands,
        blocked: [
            climb_sides[0] || crate::mechanics::blade::pierce::is_pierce_or_lodged(0),
            climb_sides[1] || crate::mechanics::blade::pierce::is_pierce_or_lodged(1),
        ],
        katana_busy: [k_out.suppress_blade; 2],
        near_npcs: &st.near_npcs,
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
    st.prev_raw_hands = raw_hands;
    st.last_blades = blades;
    st.last_contacts = contacts;
    let ns_fx = t4.elapsed().as_nanos().min(u32::MAX as u128) as u32;

    let ns_tot = t_start.elapsed().as_nanos().min(u32::MAX as u128) as u32;
    st.perf.record([ns_deploy, ns_hybrid, ns_ray, ns_trav, ns_fx, ns_tot]);
    drop(g);

    // Dispatch Hybrid Mantis hit to piercing engine AFTER releasing `STATE` mutex (lock-order safe!).
    if let Some(hit) = pending_hybrid_hit {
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

fn read_katana_segment(weapon: &Handle, snap: &HandWorldSnapshot, side: usize) -> Option<([f32; 3], [f32; 3])> {
    let base = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldPosition", &[])
        .ok()
        .map(|v| [v[0], v[1], v[2]])
        .or_else(|| (snap.valid && snap.hand_valid[side]).then_some(snap.hand_world_pos[side]))?;
    let local = crate::mechanics::blade::local_end(weapon);
    let q = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldOrientation", &[])
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let tip_off = qrot(q, [local[0], local[1], local[2]]);
    let tip_len = len3(tip_off);
    if tip_len >= 0.15 {
        Some((base, v3_add(base, tip_off)))
    } else {
        let fwd = crate::mechanics::belt::m::<[f32; 4]>(weapon, "GetWorldUp", &[])
            .ok()
            .map(|v| norm3([v[0], v[1], v[2]]))
            .or_else(|| (snap.valid && snap.hand_valid[side]).then_some(norm3(snap.hand_fwd[side])))?;
        Some((base, v3_add(base, v3_mul(fwd, 0.84))))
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
                    "enabled={} deploy=({:.2},{:.2},inst={}) hybrid(installed={},open={},prog={:.2},strikes={}) mode={:?} heat=({:.2},{:.2}) blood=({:.2},{:.2}) parry(m={},blk={},bul={},xg={}) scratches={} tires={} clashes={} chiburi={} drips={} quenches={} corpseDism={} climbs={} backflips={} dives={} katana({})",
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
                    st.effects.tire_pop_count,
                    st.effects.clash_count,
                    st.effects.chiburi_count,
                    st.effects.drip_count,
                    st.effects.quench_count,
                    st.effects.corpse_dismember_count,
                    st.traversal.climb_count,
                    st.traversal.backflip_count,
                    st.traversal.dive_count,
                    st.katana.summary(),
                )
            })
        }
        "perf" => with_state(|st| st.perf.report()),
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
