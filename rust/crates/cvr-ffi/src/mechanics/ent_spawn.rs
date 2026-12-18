//! The mechanics' own entities (the VR menu's and the weapon wheel's quads, the holsters' copies on the bones, a thrown
//! grenade, the reach marker, magazines): spawned through the plugin's own spawner (`spawn_system`: the template's own
//! SpawnableObject record in the population system, with `always_spawned`, `spawn_in_view`, `prefetch_appearance`,
//! preserved default appearance for `0`, and proper `worldRuntimeEntityRegistry` cleanup on despawn). That works
//! identically with or without Cyber Engine Tweaks installed and avoids CET `exEntitySpawner` ABI/streaming issues.
//! Falls back to CET's `exEntitySpawner` only if `spawn_system` is unavailable or `CVR_USE_EX_SPAWNER=1` is set.
use crate::script_call::{invoke, Value};
use red4ext_abi::function::BaseFunction;
use red4ext_abi::handle::Handle;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

type V3 = [f64; 3];
type Q = [f64; 4];

#[repr(C, align(16))]
struct WorldTransform([u32; 8]);

static EX_SPAWNED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

fn ex_spawned() -> &'static Mutex<HashSet<u64>> {
    EX_SPAWNED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn prefer_ex() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("CVR_USE_EX_SPAWNER").is_ok_and(|v| v == "1"))
}

fn ex(name: &str) -> Option<&'static BaseFunction> {
    static OFF: OnceLock<bool> = OnceLock::new();
    if *OFF.get_or_init(|| std::env::var("CVR_NO_EX_SPAWNER").is_ok_and(|v| v == "1")) {
        return None;
    }
    // CET's class, looked up without the missing-class audit: a clean game has no CET, and the plugin spawns itself
    let rtti = red4ext_abi::rtti::RttiSystem::get()?;
    rtti.get_class(red4ext_abi::cname::CName::hashed("exEntitySpawner")).and_then(|c| c.function(red4ext_abi::cname::CName::hashed(name)))
}

/// Which spawner was taken, said once each.
fn say(ex: bool) {
    static SAID: AtomicU8 = AtomicU8::new(0);
    let bit = if ex { 1 } else { 2 };
    if SAID.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        cvr_host::log!(
            "[spawn] the mechanics' entities through {}\n",
            if ex { "Cyber Engine Tweaks' exEntitySpawner" } else { "the plugin's own spawner" }
        );
    }
}

fn spawn_via_own(path: &str, p: V3, q: Q, appearance: u64) -> Option<u64> {
    if !crate::spawn_system::available() {
        return None;
    }
    say(false);
    let position = [p[0] as f32, p[1] as f32, p[2] as f32, 1.0];
    let orientation = [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32];
    let id = crate::spawn_system::spawn_template(path, appearance, &position, &orientation);
    (id != 0).then_some(id)
}

fn spawn_via_ex(path: &str, p: V3, q: Q, appearance: u64) -> Option<u64> {
    let f = ex("Spawn")?;
    say(true);
    let mut t = WorldTransform([0u32; 8]);
    for k in 0..3 {
        t.0[k] = ((p[k] * 131072.0) as i32) as u32;
    }
    for k in 0..4 {
        t.0[4 + k] = (q[k] as f32).to_bits();
    }
    let res = red4ext_abi::resource::resource_path(path);
    // SAFETY: the spawner's static: the entity's resource path, its 16-byte-aligned WorldTransform and its appearance.
    let id = unsafe { invoke::<u64>(core::ptr::null_mut(), f, &[Value::U64(res), Value::Ptr(t.0.as_ptr().cast()), Value::U64(appearance)]) }
        .filter(|id| *id != 0)?;
    if let Ok(mut set) = ex_spawned().lock() {
        set.insert(id);
    }
    Some(id)
}

/// Whether entities can be spawned now.
pub(super) fn available() -> bool {
    crate::spawn_system::available() || ex("Spawn").is_some()
}

/// The template (an .ent path) at the place, in an appearance (0 its default); its entity id once asked.
pub(super) fn spawn(path: &str, p: V3, q: Q, appearance: u64) -> Option<u64> {
    if prefer_ex() {
        spawn_via_ex(path, p, q, appearance).or_else(|| spawn_via_own(path, p, q, appearance))
    } else {
        spawn_via_own(path, p, q, appearance).or_else(|| spawn_via_ex(path, p, q, appearance))
    }
}

/// The entity let go, by the spawner that made it.
pub(super) fn despawn(e: &Handle) -> bool {
    if e.is_null() {
        return false;
    }
    let id = super::lobby_rtti::call(e, "GetEntityID", &[]).map(|o| {
        // SAFETY: an EntityID result (its hash first).
        unsafe { *(o.as_ptr() as *const u64) }
    });
    let was_ex = id.is_some_and(|eid| ex_spawned().lock().map(|mut set| set.remove(&eid)).unwrap_or(false));
    if was_ex {
        if let Some(f) = ex("Despawn") {
            // SAFETY: the spawner's static with the entity held.
            unsafe { invoke::<()>(core::ptr::null_mut(), f, &[Value::Handle(e)]) };
            return true;
        }
    }
    if let Some(eid) = id {
        if crate::spawn_system::delete_spawned(eid) {
            return true;
        }
    }
    if !was_ex {
        if let Some(f) = ex("Despawn") {
            // SAFETY: fallback despawn if the entity came from CET before tracking.
            unsafe { invoke::<()>(core::ptr::null_mut(), f, &[Value::Handle(e)]) };
            return true;
        }
    }
    false
}
