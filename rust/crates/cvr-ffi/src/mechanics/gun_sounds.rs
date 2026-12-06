//! THE SOUND OF A LOOSE THING STRIKING THE WORLD, BY WHAT IT STRIKES (2026-11-30): a gun let go of (gun_flight.rs)
//! and a dropped magazine (reload_mag.rs's drop) play the game's own Wwise events at their entity -- one for the thing
//! itself (metal, small or large, a magazine's own drop) and one for the surface it met, picked by the physics material
//! the ray answered (concrete, metal, wood, glass, the soft ones, water) -- with the closing speed handed to the
//! physics RTPCs (ph_impact_velocity, ph_collision_intensity) the game's props use.
//!
//! VR does the same in one FMOD event: Throwable.PlayImpactSound -> ObjectImpacts.QueueObjectImpactSound(intensity,
//! strength, surface) with SoundParamsObjectImpact {Intensity, Strength, SurfaceType}, deduplicated per frame and
//! held off by a cooldown per object (Throwable.soundCooldown). Wwise has no surface parameter on these events, so the
//! surface is a second event.
use crate::script_call::{method, Value};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::collections::HashMap;
use std::sync::Mutex;

/// Below this closing speed nothing is heard; the strongest at this.
const QUIET: f64 = 0.6;
const LOUD: f64 = 6.0;
/// One sound per thing per this long (VR soundCooldown).
const COOLDOWN: f64 = 0.09;
/// A pistol striking a hard surface at least this fast has fallen (its own drop); slower, it knocks (a bounce, a tap).
const SMALL_GUN_FALL: f64 = 1.5;

/// The surface's event by the physics material's name (the first rule whose part the name holds).
const SURFACES: [(&[&str], &str); 9] = [
    (&["water", "puddle"], "lcm_fs_global_water_land"),
    (&["glass", "window", "screen"], "ph_glass_hard"),
    (&["wood", "plank", "crate"], "ph_wood_solid"),
    (&["metal", "steel", "iron", "car", "vehicle", "grating", "pipe"], "ph_metal_plate_hard"),
    (&["concrete", "tarmac", "asphalt", "stone", "brick", "tile", "rock", "marble", "ceramic", "cement"], "ph_concrete_hard"),
    (&["dirt", "sand", "mud", "gravel", "soil", "ground"], "ph_sand_soft"),
    (&["carpet", "fabric", "cloth", "leather", "rubber", "foam", "mattress"], "ph_carpet_soft"),
    (&["trash", "paper", "cardboard", "garbage"], "ph_trash_soft"),
    (&["plastic", "linoleum", "vinyl"], "ph_plastic_case_solid"),
];
/// What strikes: a pistol-sized gun, a long gun, a magazine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Thing {
    SmallGun,
    LongGun,
    Magazine { rifle: bool, loaded: bool },
}
/// The thing's own event. A PISTOL: the game has no pistol drop of its own (a dropped gun is the physics' metal_small,
/// ph_metal_small_hard -- a small metal object ringing on for half a second to over one, 46 dB of a pitch over the rest
/// of its tail: a pan, the player heard, on concrete). A handgun let fall on a floor (Phantom Liberty's, 0.22 s, no
/// ring) for a fall; a metal magazine's knock on the floor (0.25 s, eleven of them) for a bounce; the long gun's soft
/// drop on a soft surface. All of the global sfx_container bank, loaded wherever a gun is.
fn own_event(thing: Thing, soft: bool, speed: f64) -> &'static str {
    match thing {
        Thing::SmallGun if soft => "w_gun_hmg_militech_drop_soft",
        Thing::SmallGun if speed >= SMALL_GUN_FALL => "q_sts_ep1_03_rinder_drop_gun",
        Thing::SmallGun => "w_gun_mag_metal_hit_floor",
        Thing::LongGun if soft => "w_gun_hmg_militech_drop_soft",
        Thing::LongGun => "w_gun_hmg_militech_drop_hard",
        Thing::Magazine { rifle: true, loaded: true } => "w_gun_rifle_power_copperhead_mag_drop_not_empty",
        Thing::Magazine { rifle: true, loaded: false } => "w_gun_rifle_power_copperhead_mag_drop",
        Thing::Magazine { rifle: false, .. } => "w_gun_pistol_power_lexington_mag_drop",
    }
}
/// The surface's event for a material name (lower case); none for an unknown one (the thing's own sound alone).
pub(super) fn surface_event(material: &str) -> Option<&'static str> {
    let m = material.to_lowercase();
    SURFACES.iter().find(|(parts, _)| parts.iter().any(|p| m.contains(p))).map(|(_, e)| *e)
}
fn soft(event: Option<&str>) -> bool {
    matches!(event, Some("ph_sand_soft" | "ph_carpet_soft" | "ph_trash_soft" | "lcm_fs_global_water_land"))
}

static LAST: Mutex<Option<HashMap<u64, f64>>> = Mutex::new(None);
static SEEN: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

fn play(audio: &Handle, event: &str, id: u64) {
    // SAFETY: the game's audio system, held; Play(eventName, entityID, emitterName).
    unsafe { method::<()>(audio.instance, "Play", &[Value::U64(CName::hashed(event).0), Value::U64(id), Value::U64(0)]) };
}
fn parameter(audio: &Handle, name: &str, value: f32, id: u64) {
    // SAFETY: as above; Parameter(parameterName, parameterValue, entityID, emitterName).
    unsafe { method::<()>(audio.instance, "Parameter", &[Value::U64(CName::hashed(name).0), Value::Float(value), Value::U64(id), Value::U64(0)]) };
}

/// `entity` struck a surface of `material` (a CName hash) at `speed` m/s (closing along the normal).
pub(super) fn impact(entity: &Handle, speed: f64, material: u64, thing: Thing) {
    if entity.is_null() || speed < QUIET {
        return;
    }
    let Some(id) = super::belt::entity_hash(entity) else { return };
    let now = super::belt::now();
    {
        let mut g = LAST.lock().unwrap_or_else(|p| p.into_inner());
        let last = g.get_or_insert_with(HashMap::new);
        if last.get(&id).is_some_and(|t| now - t < COOLDOWN && now >= *t) {
            return;
        }
        last.insert(id, now);
        if last.len() > 64 {
            last.retain(|_, t| now - *t < 5.0);
        }
    }
    let name = CName(material).text().to_string();
    let surface = surface_event(&name);
    let audio = super::game_system("GetAudioSystem");
    if audio.is_null() {
        return;
    }
    let strength = ((speed - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0);
    parameter(&audio, "ph_impact_velocity", speed as f32, id);
    parameter(&audio, "ph_collision_intensity", (strength * 100.0) as f32, id);
    play(&audio, own_event(thing, soft(surface), speed), id);
    if let Some(e) = surface {
        play(&audio, e, id);
    }
    let mut g = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    let seen = g.get_or_insert_with(HashMap::new);
    let n = seen.entry(material).or_insert(0);
    *n += 1;
    if *n > 1 {
        // every later hit too (the verbose log only)
        cvr_host::vlog!(
            "[GunSounds] {:?} struck '{}' at {:.2} m/s: {} + {}\n",
            thing,
            name,
            speed,
            own_event(thing, soft(surface), speed),
            surface.unwrap_or("(no surface event)")
        );
    } else {
        cvr_host::log!(
            "[GunSounds] {:?} struck '{}' at {:.2} m/s: {} + {}\n",
            thing,
            name,
            speed,
            own_event(thing, soft(surface), speed),
            surface.unwrap_or("(no surface event)")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn surfaces_by_their_names() {
        assert_eq!(surface_event("concrete_rough.physmat"), Some("ph_concrete_hard"));
        assert_eq!(surface_event("Metal_Hollow"), Some("ph_metal_plate_hard"));
        assert_eq!(surface_event("wood_solid"), Some("ph_wood_solid"));
        assert_eq!(surface_event("glass_thin"), Some("ph_glass_hard"));
        assert_eq!(surface_event("water"), Some("lcm_fs_global_water_land"));
        assert_eq!(surface_event("dirt"), Some("ph_sand_soft"));
        assert_eq!(surface_event("unknown_thing"), None);
        assert!(soft(surface_event("carpet")));
    }
    #[test]
    fn a_pistol_falls_and_knocks_not_rings() {
        assert_eq!(own_event(Thing::SmallGun, false, 3.0), "q_sts_ep1_03_rinder_drop_gun");
        assert_eq!(own_event(Thing::SmallGun, false, 0.9), "w_gun_mag_metal_hit_floor");
        assert_eq!(own_event(Thing::SmallGun, true, 3.0), "w_gun_hmg_militech_drop_soft");
        assert_ne!(own_event(Thing::SmallGun, false, 3.0), "ph_metal_small_hard");
    }
}
