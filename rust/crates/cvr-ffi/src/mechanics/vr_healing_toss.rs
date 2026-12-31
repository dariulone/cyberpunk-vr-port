//! Tossing a held healing item and grabbing it again (vr_healing.rs calls it).
//!
//! The item in the hand is the real one, from the inventory. Let go of with the hand moving, it goes back into the
//! inventory and a copy of it flies off, on the belt grenade's own flight (belt_flight.rs): the game's inhaler and
//! syringe meshes have no collision shape, so the game's physics can't carry them. The copy bounces, lies on its side
//! and stays until it is grabbed (the real item is in the hand again), another item is taken out, `STAYS` has passed or
//! the player is `LOST_AWAY` from it. No charge is spent.
use super::belt::{dist, f3, m, player, qmul, Cfg, Q, V3};
use super::belt_flight::Flights;
use super::lobby_items::throw_velocity;
use std::sync::OnceLock;

const INHALER: &str = "base\\gameplay\\items\\consumables\\inhalers\\base_inhaler_item.ent";
const INJECTOR: &str = "base\\gameplay\\items\\consumables\\injectors\\base_injector_item.ent";

/// The hand's speed (m/s, over the player's own) from which letting go is a toss; slower, the item is put away.
const TOSS_SPEED: f64 = 1.0;
const MAX_SPEED: f64 = 12.0;
/// How much of the hand's movement is kept, and the step between two frames that is a jump of the tracking or a turn.
const TRAIL: f64 = 0.12;
const JUMP: f64 = 0.35;
/// How near the palm must be to grab it (m): from the floor too, where the hand stops above it.
const REACH: f64 = 0.30;
const STAYS: f64 = 60.0;
const LOST_AWAY: f64 = 25.0;

fn cfg() -> &'static Cfg {
    static CFG: OnceLock<Cfg> = OnceLock::new();
    CFG.get_or_init(|| {
        Cfg::of(serde_json::json!({
            "flight_lies_flat": true,
            "grenade_flight_gravity": -9.81,
            "grenade_flight_radius": 0.018, // half its thickness, so it lies on the ground
            "grenade_fuse_s": STAYS,
            "grenade_fuse_after_hit_s": STAYS,
        }))
    })
}

#[derive(Default)]
pub(super) struct Toss {
    flights: Flights,
    /// The item tossed (its TweakDBID).
    item: u64,
    trail: Vec<(f64, V3, Q)>,
}
// SAFETY: the handles are made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for Toss {}

/// The velocity (m/s) an item let go of flies off with, or `None` when the hand is too slow for a toss. `body` is the
/// player's own velocity, which is no toss by itself.
fn toss_velocity(trail: &[(f64, V3, Q)], body: V3) -> Option<V3> {
    let (v, _) = throw_velocity(trail);
    if dist(v, body) < TOSS_SPEED {
        return None;
    }
    let speed = dist(v, [0.0; 3]);
    Some(v.map(|c| c * (MAX_SPEED / speed).min(1.0)))
}

impl Toss {
    /// Every frame an item is held: the hand's movement.
    pub(super) fn record(&mut self, time: f64, palm: V3) {
        if self.trail.last().is_some_and(|l| dist(l.1, palm) > JUMP) {
            self.trail.clear();
        }
        self.trail.push((time, palm, [0.0, 0.0, 0.0, 1.0]));
        self.trail.retain(|e| time - e.0 <= TRAIL);
    }
    /// An item was taken out: the one lying about is gone.
    pub(super) fn taken(&mut self) {
        self.trail.clear();
        self.flights.clear();
    }
    /// The item let go of now: its velocity if it is tossed.
    pub(super) fn velocity(&self) -> Option<V3> {
        let body = m::<[f32; 4]>(&player(), "GetVelocity", &[]).map_or([0.0; 3], f3);
        toss_velocity(&self.trail, body)
    }
    /// A copy of `item`, in the appearance `look`, flies off from where the item was in the hand.
    pub(super) fn launch(&mut self, inhaler: bool, item: u64, look: u64, (p, q): (V3, Q), v: V3) -> bool {
        self.item = item;
        self.flights.launch(cfg(), if inhaler { INHALER } else { INJECTOR }, look, None, p, q, v)
    }
    /// Every frame: the copy flies, lies there, or is gone.
    pub(super) fn tick(&mut self, dt: f64) {
        let Some(at) = self.flights.last_at() else { return };
        self.flights.tick(cfg(), dt);
        if m::<[f32; 4]>(&player(), "GetWorldPosition", &[]).is_ok_and(|p| dist(f3(p), at) > LOST_AWAY) {
            self.flights.clear();
        }
    }
    /// The item within the hand's reach, if it is there.
    pub(super) fn within_reach(&self, palm: V3) -> Option<u64> {
        self.flights.last_at().filter(|at| dist(*at, palm) <= REACH).map(|_| self.item)
    }
}

/// Where an item placed at `place` in a slot at `slot` is in the world.
pub(super) fn in_world(slot: (V3, Q), place: (V3, Q)) -> (V3, Q) {
    let off = super::belt::qrot(slot.1, place.0);
    ([slot.0[0] + off[0], slot.0[1] + off[1], slot.0[2] + off[2]], qmul(slot.1, place.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand moving at `v` m/s along x for 0.2 s, at 90 frames a second.
    fn moving(v: f64) -> Toss {
        let mut t = Toss::default();
        for i in 0..18 {
            let time = f64::from(i) / 90.0;
            t.record(time, [v * time, 0.0, 1.0]);
        }
        t
    }

    #[test]
    fn a_moving_hand_tosses_and_a_slow_one_puts_away() {
        let v = toss_velocity(&moving(3.0).trail, [0.0; 3]).expect("a toss");
        assert!((v[0] - 3.0).abs() < 1e-6);
        assert_eq!(toss_velocity(&moving(0.5).trail, [0.0; 3]), None);
        assert_eq!(toss_velocity(&[], [0.0; 3]), None);
    }

    #[test]
    fn walking_is_no_toss_but_is_carried_into_one() {
        assert_eq!(toss_velocity(&moving(4.0).trail, [4.0, 0.0, 0.0]), None);
        let v = toss_velocity(&moving(6.0).trail, [4.0, 0.0, 0.0]).expect("a toss");
        assert!((v[0] - 6.0).abs() < 1e-6);
    }

    #[test]
    fn a_toss_is_capped_and_a_jump_is_not_one() {
        let v = toss_velocity(&moving(30.0).trail, [0.0; 3]).expect("a toss");
        assert!((v[0] - MAX_SPEED).abs() < 1e-6);
        let mut t = moving(0.0);
        t.record(0.21, [1.0, 0.0, 1.0]);
        assert_eq!(toss_velocity(&t.trail, [0.0; 3]), None);
    }
}
