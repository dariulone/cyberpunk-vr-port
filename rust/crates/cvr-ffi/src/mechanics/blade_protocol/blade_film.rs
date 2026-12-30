//! Blood and heat film of a knife, or of a katana that has none of its own: an entity laid on the blade
//! (`katana.lua::bindSurface`, `syncSurface`). The weapon itself carries it. Put in the world every frame, it shows where
//! the blade was a frame ago, and floats behind the hand.

use super::balance::Pose;
use super::katana::read_world_pose;
use super::{len3, sub3};
use crate::mechanics::{holster, lobby_spawn as spawn};
use crate::script_call::Value;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;

/// s: the engine may still move the film after the attach.
const SEAT: f64 = 0.22;
/// m swept by the tip in a frame: above, the film and the blade are not read on the same frame.
const CALM: f32 = 0.004;
/// Past this it is not on the blade: m, and cosine of the half angle.
const ASTRAY: (f32, f32) = (0.035, 0.96);
const FITS: (f32, f32) = (0.002, 0.999_9);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Carrier {
    /// Nothing on this weapon took it yet: it follows a frame late.
    #[default]
    World,
    Slot,
    Grip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    Fits,
    /// Where it has to sit in what carries it.
    Trim(Pose),
    Astray,
}

#[derive(Default)]
pub struct BladeFilm {
    pub carrier: Carrier,
    /// m between the film and the blade, the last time the hand was calm.
    pub gap: f32,
    /// The film seen from what carries it.
    local: Pose,
    blade: Option<Pose>,
    since: f64,
    astray: u8,
    trims: u8,
    trim_at: f64,
    tries: u8,
    try_at: f64,
    refused: [bool; 2],
}

fn cosine(a: [f32; 4], b: [f32; 4]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>().abs().min(1.0)
}

/// How far a point `reach` metres from the guard moved.
fn swept(was: Pose, is: Pose, reach: f32) -> f32 {
    let c = cosine(was.q, is.q);
    len3(sub3(is.p, was.p)).max(2.0 * reach * (1.0 - c * c).max(0.0).sqrt())
}

fn look(local: Pose, film: Pose, blade: Pose) -> Look {
    let (gap, c) = (len3(sub3(film.p, blade.p)), cosine(film.q, blade.q));
    if gap > ASTRAY.0 || c < ASTRAY.1 {
        Look::Astray
    } else if gap <= FITS.0 && c >= FITS.1 {
        Look::Fits
    } else {
        Look::Trim(local.join(film.within(blade)))
    }
}

fn part(film: &Handle) -> Handle {
    let visual = spawn::find_comp(film, "pco_mantis_visual");
    if visual.is_null() { holster::root_of(film) } else { visual }
}

fn wide(p: Pose) -> ([f64; 3], [f64; 4]) {
    (p.p.map(f64::from), p.q.map(f64::from))
}

fn seat(film: &Handle, local: Pose) -> bool {
    let (root, (p, q)) = (part(film), wide(local));
    !root.is_null() && crate::mechanics::gun_flight::set_local(&root, p, q)
}

impl BladeFilm {
    /// Every frame, whether the weapon is in a hand, falling, on the ground or planted.
    pub fn follow(&mut self, film: &Handle, weapon: &Handle, reach: f32, now: f64) {
        let Some(blade) = read_world_pose(weapon) else { return };
        let moved = self.blade.replace(blade).map_or(0.0, |was| swept(was, blade, reach));
        if self.carrier == Carrier::World {
            if self.tries < 12 && now >= self.try_at && (self.tries == 0 || moved <= 0.01) {
                self.tries += 1;
                self.try_at = now + 0.06;
                self.refused = [false; 2];
                if self.attach(film, weapon, blade, now) {
                    return;
                }
            }
            let (p, q) = wide(blade);
            let _ = spawn::set_world(film, p, q);
            return;
        }
        if now - self.since <= SEAT {
            seat(film, self.local);
            return;
        }
        if moved > CALM {
            return;
        }
        let Some(seen) = read_world_pose(film) else { return };
        self.gap = len3(sub3(seen.p, blade.p));
        match look(self.local, seen, blade) {
            Look::Fits => self.astray = 0,
            Look::Trim(local) => {
                self.astray = 0;
                if self.trims < 12 && now >= self.trim_at {
                    self.trims += 1;
                    self.trim_at = now + 0.10;
                    self.local = local;
                    seat(film, local);
                }
            }
            Look::Astray => {
                self.astray += 1;
                if self.astray >= 3 {
                    self.refused[usize::from(self.carrier == Carrier::Grip)] = true;
                    self.detach(film);
                    if !self.attach(film, weapon, blade, now) {
                        self.try_at = now + 1.0;
                    }
                }
            }
        }
    }

    /// The blade's own `Impact` slot, else its `Grip`.
    fn attach(&mut self, film: &Handle, weapon: &Handle, blade: Pose, now: f64) -> bool {
        if !self.refused[0] {
            for name in ["item_slot_attachments", "item_slots_attachments"] {
                let slots = spawn::find_comp(weapon, name);
                if slots.is_null() {
                    continue;
                }
                let Some(f) = crate::blade_natives::slot_frame(slots.instance, CName::hashed("Impact").0) else { continue };
                let Some(q) = super::balance::qnorm(f.orientation()) else { continue };
                let local = Pose { p: f.position(), q }.within(blade);
                if len3(local.p) < 1.25 && self.hang(film, &slots, "Impact", local, Carrier::Slot, now) {
                    return true;
                }
            }
        }
        if !self.refused[1] {
            let grip = spawn::find_comp(weapon, "Grip");
            if !grip.is_null() && self.hang(film, &grip, "None", Pose::default(), Carrier::Grip, now) {
                return true;
            }
        }
        false
    }

    fn hang(&mut self, film: &Handle, parent: &Handle, slot: &str, local: Pose, carrier: Carrier, now: f64) -> bool {
        let on = [Value::Handle(film), Value::Handle(parent), spawn::cn(slot)];
        if spawn::native::<bool>("VRAttachToSlot", &on) != Some(true) {
            return false;
        }
        self.carrier = carrier;
        if !seat(film, local) {
            self.detach(film);
            return false;
        }
        (self.local, self.since, self.astray, self.trims) = (local, now, 0, 0);
        true
    }

    pub fn detach(&mut self, film: &Handle) {
        if self.carrier != Carrier::World {
            let _ = spawn::native::<bool>("VRDetachFromSlot", &[Value::Handle(film)]);
            self.carrier = Carrier::World;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turned(axis: usize, deg: f32) -> [f32; 4] {
        let h = deg.to_radians() * 0.5;
        let mut q = [0.0, 0.0, 0.0, h.cos()];
        q[axis] = h.sin();
        q
    }

    #[test]
    fn a_trimmed_film_is_exactly_on_the_blade() {
        let slot = Pose { p: [1.0, 2.0, 3.0], q: turned(0, 40.0) };
        let blade = Pose { p: [1.1, 2.2, 2.9], q: turned(2, 65.0) };
        let mut local = slot.within(blade);
        local.p[1] += 0.012;
        let film = slot.join(local);
        let Look::Trim(better) = look(local, film, blade) else { panic!("12 mm off") };
        let film = slot.join(better);
        assert!(len3(sub3(film.p, blade.p)) < 1e-4);
        assert_eq!(look(better, film, blade), Look::Fits);
    }

    #[test]
    fn a_film_left_behind_is_not_trimmed() {
        let blade = Pose::default();
        assert_eq!(look(blade, Pose { p: [0.05, 0.0, 0.0], ..blade }, blade), Look::Astray);
        assert_eq!(look(blade, Pose { q: turned(1, 60.0), ..blade }, blade), Look::Astray);
    }

    #[test]
    fn a_wrist_turning_on_the_spot_moves_the_blade() {
        let still = Pose::default();
        assert_eq!(swept(still, still, 0.23), 0.0);
        assert!(swept(still, Pose { q: turned(0, 5.0), ..still }, 0.23) > CALM);
    }
}
