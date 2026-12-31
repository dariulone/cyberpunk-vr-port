//! One blow of the blade that is in a body, on that body alone (`PCOKatanaPenetrationStrike`, Blade Protocol 0.9.33):
//! the weapon's own attack, a small box around the wound, and a share of its damage.

use super::pierce_rules::Strike;
use crate::mechanics::blade_protocol::{self as bp, len3, norm3, sub3, v3_add, v3_mul};
use crate::mechanics::melee;
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

/// A game effect lives 0.08 s of game time: this leaves room for slow motion.
const KEPT: f64 = 1.5;
/// How long after a blow the engine may still bring a copy of it.
const COPIED: f64 = 0.5;

/// Who a blow was made for and how much of its damage it does.
struct Ticket<H> {
    attack: usize,
    record: u64,
    /// Other addresses the engine showed this attack at.
    copies: Vec<usize>,
    target: u64,
    scale: f32,
    landed: bool,
    at: f64,
    /// Held so the engine cannot give this address to another attack meanwhile.
    _keep: H,
}

impl<H> Ticket<H> {
    fn at_address(&self, attack: usize) -> bool {
        self.attack == attack || self.copies.contains(&attack)
    }
}

struct Tickets<H>(Vec<Ticket<H>>);

impl<H> Tickets<H> {
    fn add(&mut self, attack: usize, record: u64, target: u64, scale: f32, now: f64, keep: H) {
        self.0.retain(|t| t.attack != attack && now - t.at < KEPT);
        let scale = scale.clamp(0.0, 1.6);
        self.0.push(Ticket { attack, record, copies: Vec::new(), target, scale, landed: false, at: now, _keep: keep });
    }

    /// An attack nobody noted, met on `target`: a copy of our last blow there when it was made from the same record.
    /// Remembered at that address from then on.
    fn meet(&mut self, attack: usize, record: u64, target: u64, now: f64) {
        if record == 0 || self.scale(attack).is_some() {
            return;
        }
        let ours = |t: &&mut Ticket<H>| t.record == record && t.target == target && !t.landed && now - t.at < COPIED;
        if let Some(t) = self.0.iter_mut().rev().find(ours) {
            t.copies.push(attack);
        }
    }

    /// None: not one of ours. Only the body it was made for takes it, once.
    fn claim(&mut self, attack: usize, target: u64) -> Option<bool> {
        let t = self.0.iter_mut().find(|t| t.at_address(attack))?;
        let takes = !t.landed && t.target == target;
        t.landed |= takes;
        Some(takes)
    }

    fn scale(&self, attack: usize) -> Option<f32> {
        self.0.iter().find(|t| t.at_address(attack)).map(|t| t.scale)
    }
}

/// The attack itself, held.
struct Attack(#[allow(dead_code)] Handle);
// SAFETY: made and dropped on the game's main thread (`strike`); the other side only compares the address.
unsafe impl Send for Attack {}

static TICKETS: Mutex<Tickets<Attack>> = Mutex::new(Tickets(Vec::new()));

fn tickets() -> std::sync::MutexGuard<'static, Tickets<Attack>> {
    TICKETS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether this attack is one of ours. The port's own reading of an attack (`blade::key_of`) leaves these alone:
/// it would take them, by their record, for a copy of the last swing and drop them.
pub fn made(attack: usize) -> bool {
    tickets().scale(attack).is_some()
}

fn meet(attack: &Handle, target: u64) {
    if !attack.is_null() && !made(attack.instance as usize) && !super::noted(attack) {
        let record = super::record_of(attack);
        tickets().meet(attack.instance as usize, record, target, melee::real_time());
    }
}

/// `DamageSystem.ProcessPipeline`: None for an attack that is not one of ours, else whether this body takes it.
pub fn claim(attack: &Handle, target: u64) -> Option<bool> {
    meet(attack, target);
    tickets().claim(attack.instance as usize, target)
}

fn attack_of(data: &Handle) -> Handle {
    if data.is_null() { Handle::null() } else { r::o(data, "GetAttackDefinition", &[]) }
}

/// Whether this blow comes from a blade already in the body: the surface mute is not for it.
pub fn is_ours(data: &Handle, target: u64) -> bool {
    let attack = attack_of(data);
    meet(&attack, target);
    !attack.is_null() && made(attack.instance as usize)
}

/// `DamageSystem.DealDamages`, before the floor that keeps a lodged body alive.
pub fn scale_damage(hit: &Handle) {
    let data = rt::field(hit, "attackData").map(|v| v.handle()).unwrap_or_else(Handle::null);
    let Some(scale) = tickets().scale(attack_of(&data).instance as usize) else { return };
    let computed = rt::field(hit, "attackComputed").map(|v| v.handle()).unwrap_or_else(Handle::null);
    if !computed.is_null() && (scale - 1.0).abs() > 0.01 {
        rt::call(&computed, "MultAttackValue", &[A::N(f64::from(scale))]);
    }
}

/// The attack the weapon would have made itself; no weapon in hand is the hybrid Mantis blade.
fn record(player: &Handle, weapon: &Handle, heavy: bool) -> Handle {
    if !weapon.is_null() {
        let names = ["MeleeStrongAttack0", "MeleeComboAttack0"];
        for name in if heavy { names } else { [names[1], names[0]] } {
            let attack = rt::obj(weapon, "GetAttack", &[A::Name(CName::hashed(name).0)]);
            if !attack.is_null() {
                return rt::obj(&attack, "GetRecord", &[]);
            }
        }
        let attack = rt::obj(weapon, "GetCurrentAttack", &[]);
        if !attack.is_null() {
            return rt::obj(&attack, "GetRecord", &[]);
        }
    }
    bp::hybrid::pick_arms_attack_record(player, heavy)
}

fn place(o: &Handle) -> Option<[f32; 3]> {
    crate::mechanics::belt::m::<[f32; 4]>(o, "GetWorldPosition", &[]).ok().map(|p| [p[0], p[1], p[2]])
}

/// Strikes `npc` at the wound. False when the engine would not start the attack; a dead body is never struck.
pub fn strike(player: &Handle, npc: &Handle, weapon: &Handle, at: [f32; 3], blow: Strike, now: f64) -> bool {
    if player.is_null() || npc.is_null() || !r::b(npc, "IsAttached", &[]) || r::b(npc, "IsDead", &[]) {
        return false;
    }
    let target = melee::entity_id(npc);
    let rec = record(player, weapon, blow.heavy);
    if target == 0 || rec.is_null() {
        return false;
    }
    bp::combat_guards::spare_limbs(target, 0.75);
    let Some(ctx) = r::new_struct("AttackInitContext") else { return false };
    let cv = r::val(&ctx);
    r::set_h(&cv, "record", &rec);
    r::set_h(&cv, "instigator", player);
    r::set_h(&cv, "source", player);
    if !weapon.is_null() {
        r::set_h(&cv, "weapon", weapon);
    }
    let attack = r::so("IAttack", "Create", &[A::P(r::ptr(&ctx))]);
    if !r::is_a(&attack, "Attack_GameEffect") {
        return false;
    }
    let mods = bp::get_attack_stat_mod_list(&attack);
    let effect = rt::obj(&attack, "PrepareAttack", &[A::H(player)]);
    let defs = bp::effect_shared_defs();
    if effect.is_null() || defs.is_null() {
        return false;
    }
    let Some(shared) = rt::call(&effect, "GetSharedData", &[]) else { return false };
    let shared = shared.as_ptr().cast();
    let mut way = sub3(place(npc).unwrap_or(at), place(player).unwrap_or(at));
    way[2] = 0.0;
    let dir = if len3(way) > 0.05 { norm3(way) } else { [0.0, 1.0, 0.0] };
    let from = v3_add(at, v3_mul(dir, -0.14));
    bp::ed_set_variant(shared, &defs, "attack", &attack);
    let set = |field: &str, how: &str, value: A| {
        if let Ok(fid) = crate::mechanics::boards::field(&defs, field) {
            rt::static_call("EffectData", how, &[A::P(shared), A::P(fid), value]);
        }
    };
    if let Some(var) = mods.as_ref().and_then(r::variant_of) {
        set("attackStatModList", "SetVariant", A::P(var.as_ptr().cast()));
    }
    bp::ed_set_vec4(shared, &defs, "box", [0.22, 0.22, 0.22, 0.0]);
    bp::ed_set_f32(shared, &defs, "duration", 0.08);
    bp::ed_set_vec4(shared, &defs, "position", [from[0], from[1], from[2], 1.0]);
    bp::ed_set_quat_from_dir(shared, &defs, "rotation", dir);
    bp::ed_set_vec4(shared, &defs, "forward", [dir[0], dir[1], dir[2], 0.0]);
    bp::ed_set_f32(shared, &defs, "range", 0.44);
    set("attackNumber", "SetInt", A::N(0.0));
    if let Some(slot) = rt::call(&rec, "ImpactFxSlot", &[]).map(|o| unsafe { *(o.as_ptr() as *const u64) }) {
        set("impactOrientationSlot", "SetName", A::Name(slot));
    }
    bp::ed_set_bool(shared, &defs, "meleeCleave", false);
    bp::ed_set_bool(shared, &defs, "ignoreMountedVehicleCollision", true);
    bp::ed_set_bool(shared, &defs, "playerOwnedWeapon", true);
    let made_from = super::record_of(&attack);
    tickets().add(attack.instance as usize, made_from, target, blow.scale, now, Attack(attack.clone()));
    r::b(&attack, "StartAttack", &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one() -> Tickets<()> {
        let mut t = Tickets(Vec::new());
        t.add(0x1000, 0xA, 42, 0.35, 10.0, ());
        t
    }

    #[test]
    fn someone_elses_attack_is_left_alone() {
        let mut t = one();
        assert_eq!(t.claim(0x2000, 42), None);
        assert_eq!(t.scale(0x2000), None);
    }

    #[test]
    fn only_the_body_it_was_made_for_takes_it() {
        let mut t = one();
        assert_eq!(t.claim(0x1000, 7), Some(false), "the one standing next to him");
        assert_eq!(t.claim(0x1000, 0), Some(false), "a wall, a prop");
        assert_eq!(t.claim(0x1000, 42), Some(true));
    }

    #[test]
    fn it_lands_once() {
        let mut t = one();
        assert_eq!(t.claim(0x1000, 42), Some(true));
        assert_eq!(t.claim(0x1000, 42), Some(false));
        assert_eq!(t.scale(0x1000), Some(0.35), "the damage step comes after");
    }

    #[test]
    fn the_share_of_damage_stays_sane() {
        let mut t = one();
        t.add(0x3000, 0xA, 42, 9.0, 10.0, ());
        t.add(0x4000, 0xA, 42, -1.0, 10.0, ());
        assert_eq!(t.scale(0x3000), Some(1.6));
        assert_eq!(t.scale(0x4000), Some(0.0));
    }

    #[test]
    fn old_ones_go_when_a_new_one_comes() {
        let mut t = one();
        t.add(0x5000, 0xA, 42, 1.0, 11.0, ());
        assert!(t.scale(0x1000).is_some());
        t.add(0x6000, 0xA, 42, 1.0, 11.6, ());
        assert_eq!(t.scale(0x1000), None);
        assert!(t.scale(0x5000).is_some());
    }

    #[test]
    fn the_engines_copy_of_a_blow_is_that_blow() {
        let mut t = one();
        t.meet(0x9000, 0xA, 42, 10.1);
        assert_eq!(t.scale(0x9000), Some(0.35));
        assert_eq!(t.claim(0x9000, 42), Some(true));
        assert_eq!(t.claim(0x1000, 42), Some(false), "the same blow, already landed");
    }

    #[test]
    fn a_swing_made_from_the_same_record_is_not_taken_for_a_copy() {
        let mut t = one();
        t.meet(0x9000, 0xB, 42, 10.1);
        t.meet(0x9100, 0xA, 7, 10.1);
        t.meet(0x9200, 0xA, 42, 10.6);
        t.meet(0x9300, 0, 42, 10.1);
        for other in [0x9000, 0x9100, 0x9200, 0x9300] {
            assert_eq!(t.claim(other, 42), None, "{other:#x}");
        }
        t.claim(0x1000, 42);
        t.meet(0x9400, 0xA, 42, 10.1);
        assert_eq!(t.claim(0x9400, 42), None, "ours has landed: this one is another blow");
    }

    #[test]
    fn a_new_blow_at_the_same_address_starts_over() {
        let mut t = one();
        t.claim(0x1000, 42);
        t.add(0x1000, 0xA, 43, 1.0, 10.2, ());
        assert_eq!(t.claim(0x1000, 43), Some(true));
        assert_eq!(t.scale(0x1000), Some(1.0));
    }
}
