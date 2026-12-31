//! A katana, a knife or a Mantis blade in a body (`katana_penetration.lua`, Blade Protocol 0.9.33): what goes in, how it
//! is followed and what it does on the way out. The hand slides on the arm rail walls already use
//! (`blade_pose::configure_penetration`). The axe, the machete and the chainsword keep `pierce.rs`.
//!
//! Called from `pierce::tick`, once `blade_protocol::tick` has let go of its lock: a blow comes back into it.

use super::pierce::{BladeArchetype, PierceLeanSnapshot};
use super::pierce_body::{self, Contact};
use super::combo;
use super::pierce_held as held;
use super::pierce_hold::{self as hold, Anchor, Sight, Stop};
use super::pierce_rules::{self as rules, Motion, Out, Strike, Wound};
use super::pierce_strike::strike;
use super::vfx::{self, BodyZone};
use crate::mechanics::blade_protocol::corpse_cut::{Skeleton, BONES, V3};
use crate::mechanics::blade_protocol::{
    self as bp, body_lean, combat_guards as guards, dot3, effects, impact, len3, norm3, play_haptic, posture, qrot, sub3,
    surface_stab, v3_add, v3_mul, Reach, TraceHit,
};
use crate::mechanics::{melee, menu_rt as r, vr_perks};
use cvr_physhands::{bp_blade_math::Vec3, corpse_tow::Tow};
use cvr_rig::vrik::blade_pose::{self, PenetrationEnd};
use cvr_rig::vrik::physhands::bp_blade::request_tow;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// The rail lets go by itself when nobody renews it, s.
const RAIL: f32 = 0.35;
/// How far around the player people are looked for, m, and how often, s.
const NEAR: f64 = 2.6;
const LOOK: f64 = 0.125;
/// This close to a body, m, a blade that is pushed is about to go in: neither the blow nor a wall takes it first.
const CLOSE: f32 = 0.18;
const CLOSE_KNIFE: f32 = 0.10;
const AGAIN: f64 = 0.28;
const AGAIN_BELLY: f64 = 0.12;
/// The game speed of someone held on a blade, of someone it has already killed, and of a body, and how long the living
/// are held, s.
const SLOW: f32 = 0.08;
const SLOW_MORTAL: f32 = 0.04;
const SLOW_LOW: f32 = 0.02;
const HELD: f64 = 8.0;
const HELD_MORTAL: f64 = 60.0;
const STRAIGHT: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// How much further than someone alive a dead body may stay behind the hand, m.
const LAG: f32 = 0.12;
/// The point shows this far out of the back before it makes a wound there, m.
pub const OUT_THE_BACK: f32 = 0.02;

/// What holds the tip behind the body.
pub struct Behind {
    pub at: V3,
    pub normal: V3,
    pub material: String,
    pub room: f32,
}

pub struct Lodged {
    pub npc: WeakHandle,
    pub eid: u64,
    pub slots: WeakHandle,
    /// 0 for the hybrid Mantis blade, which is no weapon.
    pub weapon: u64,
    pub arch: BladeArchetype,
    pub zone: BodyZone,
    pub bone: usize,
    pub anchor: Anchor,
    pub entry0: V3,
    pub entry: V3,
    pub axis: V3,
    pub shift: V3,
    /// Dead: the blade's axis and the bone's turn it is counted from, and how it leans with the body since.
    pub from: Option<(V3, [f32; 4])>,
    pub lean: [f32; 4],
    pub most: f32,
    pub hardness: f32,
    pub metal: bool,
    pub stop: Stop,
    pub behind: Option<Behind>,
    pub bitten: bool,
    pub sight: Sight,
    pub depth: f32,
    pub pull: V3,
    pub through: f32,
    pub crossed: bool,
    pub wound: Wound,
    pub dead: bool,
    pub boss: bool,
    /// On their knees, seated or on the ground: nothing makes them stand up.
    pub low: bool,
    /// They die when the blade leaves.
    pub mortal: bool,
    /// A knife nobody heard.
    pub quiet: bool,
    /// The order that keeps them there, and whether they are slowed down.
    pub order: Option<Handle>,
    pub slowed: bool,
    pub begun: f64,
    pub seen_at: f64,
    pub spare_at: f64,
    pub pose_at: f64,
    pub burn_at: f64,
    pub slid_at: f64,
    pub tense_at: f64,
    pub grind_at: f64,
    pub woken_at: f64,
    pub blood: f32,
}

/// A planted blade a hand takes back in someone: the weapon as it is there, and where its handle wants the wrist.
#[derive(Clone, Copy, Debug)]
pub struct Retaken {
    pub side: usize,
    pub entry: V3,
    pub axis: V3,
    pub depth: f32,
    pub wrist: (V3, [f32; 4]),
}

/// Why the blade is no longer in.
pub enum End {
    /// The hand opened and the blade stays in them.
    Left,
    /// The hand took it out, or the rail gave way.
    Rail(PenetrationEnd),
    /// The body, the weapon or the time is gone.
    Gone(&'static str),
}

#[derive(Default)]
struct Live {
    sides: [Option<Lodged>; 2],
    motion: [Motion; 2],
    free_at: [f64; 2],
    near: Vec<WeakHandle>,
    near_at: f64,
    /// A combo has just brought the player to this person: what is in them goes in, until then.
    carry: (u64, f64),
}
// SAFETY: the handles are only used on the game's main thread, from `pierce::tick` and the queries of the same frame.
unsafe impl Send for Live {}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Who each blade is in. Read from the game's own hooks, also while `LIVE` is being worked on.
static IN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When a blade was last about to go in.
static CLOSE_AT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The hand opened and the blade falls.
static DROPPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    f(LIVE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Live::default))
}

/// Whether these blades follow the rules of this file.
pub fn on(arch: BladeArchetype) -> bool {
    rules::ours(arch) && bp::CFG.enabled.load(Relaxed)
}
pub fn is_in(side: usize) -> bool {
    side < 2 && IN[side].load(Relaxed) != 0
}
pub fn any() -> bool {
    is_in(0) || is_in(1)
}
pub fn is_in_body(eid: u64) -> bool {
    eid != 0 && IN.iter().any(|i| i.load(Relaxed) == eid)
}
/// This blade is being pushed into someone: a wall behind them must not take it.
pub fn is_close(side: usize, now: f64) -> bool {
    side < 2 && (0.0..0.10).contains(&(now - f64::from_bits(CLOSE_AT[side].load(Relaxed))))
}

/// Both blades are in the same person.
pub fn same_body() -> bool {
    is_in(0) && IN[0].load(Relaxed) == IN[1].load(Relaxed)
}
pub fn with<R>(side: usize, f: impl FnOnce(&Lodged) -> R) -> Option<R> {
    live(|s| s.sides.get(side)?.as_ref().map(f))
}
/// The hand opens and the blade stays: `pierce_left` has it from now on.
pub fn take(side: usize) -> Option<Lodged> {
    let l = live(|s| s.sides.get_mut(side)?.take())?;
    IN[side].store(0, Relaxed);
    blade_pose::clear_constraint(side as i32);
    Some(l)
}
/// The hand opens and the blade falls.
pub fn dropped(side: usize) {
    if is_in(side) {
        DROPPED[side].store(1, Relaxed);
    }
}
/// This hand has just let go of a body.
pub fn rest(side: usize, now: f64) {
    live(|s| {
        s.motion[side].clear();
        s.free_at[side] = now + AGAIN;
    });
}

pub fn feel(side: usize, strength: f32, ms: f32) {
    play_haptic(1 << side, strength, ms);
}
fn zone_name(zone: BodyZone) -> &'static str {
    match zone {
        BodyZone::Head => "Head",
        BodyZone::Neck => "Neck",
        BodyZone::Chest => "Chest",
        BodyZone::Abdomen => "Hips",
        BodyZone::LeftArm => "LeftArm",
        BodyZone::RightArm => "RightArm",
        BodyZone::LeftLeg => "LeftLeg",
        BodyZone::RightLeg => "RightLeg",
    }
}
fn at(from: V3, way: V3, far: f32) -> V3 {
    v3_add(from, v3_mul(way, far))
}
pub fn is_dead(npc: &Handle) -> bool {
    r::b(npc, "IsDead", &[])
}

fn behind(entry: V3, axis: V3, most: f32, knife: bool) -> Option<(f32, Behind)> {
    let hit: TraceHit = surface_stab::solid_between(entry, at(entry, axis, most + 0.02))?;
    let material = CName(hit.material_cname).text().to_string();
    let room = surface_stab::stab_material_of(&material).depth.clamp(0.0, 0.2) * if knife { 0.5 } else { 1.0 };
    let depth = (dot3(sub3(hit.pos, entry), axis) - 0.004).max(0.03);
    Some((depth, Behind { at: hit.pos, normal: hit.normal, material, room }))
}

impl Lodged {
    fn knife(&self) -> bool {
        self.arch == BladeArchetype::Knife
    }
    /// Where the tip meets something, and how far it can go into it.
    fn limits(&self) -> (f32, f32) {
        let face = self.stop.depth().map_or(self.most, |s| s.min(self.most));
        let bite = self.stop.depth().and(self.behind.as_ref()).map_or(0.0, |b| b.room);
        (face, (face + bite).min(self.most))
    }
    pub fn shown(&self) -> f32 {
        self.depth + self.sight.off
    }
    fn rail(&self, side: usize) -> bool {
        let most = (self.limits().1 - self.sight.off).max(0.03);
        let laid = blade_pose::configure_penetration(side as i32, self.shift, self.axis, self.depth, self.hardness, most, RAIL, true);
        if laid && self.dead {
            blade_pose::carry_penetration(side, self.entry0, self.lean, LAG);
        }
        laid
    }
    fn bone_pose(&self) -> Option<hold::Pose> {
        let slots = self.slots.lock();
        let f = (!slots.is_null()).then(|| crate::blade_natives::slot_frame(slots.instance, CName::hashed(BONES[self.bone]).0))??;
        Some((f.position(), f.orientation()))
    }
    /// Someone alive stays where the blade is.
    fn keep_there(&mut self, npc: &Handle) {
        guards::set_lodged(npc, true);
        let (done, long) = (self.quiet || self.mortal, if self.quiet || self.mortal { HELD_MORTAL } else { HELD });
        if self.low {
            posture::hold_posture(self.eid, 3.0);
            self.slow(npc, SLOW_LOW, long);
        } else if !self.boss {
            self.slow(npc, if done { SLOW_MORTAL } else { SLOW }, long);
            self.order = held::keep(npc);
        }
    }
    /// The hand moves the body it holds on its blade.
    fn tow(&mut self, side: usize, npc: &Handle, bone: V3, hand: &blade_pose::PenetrationTelemetry, now: f64) {
        let [x, y, z] = self.axis;
        let tow = Tow {
            strain: hand.strain,
            lean: hand.lean,
            axis: Vec3::new(x, y, z),
            depth: self.depth,
            both_hands: cvr_rig::vrik::sword_pair::is_active(),
        };
        if !tow.pulls() {
            return;
        }
        if now >= self.woken_at {
            // A body at rest is no longer the simulation's.
            self.woken_at = now + 0.5;
            crate::mechanics::hand_collision::wake_corpse(self.eid);
            impact::wake_dead(npc);
        }
        let trunk = matches!(self.zone, BodyZone::Chest | BodyZone::Abdomen | BodyZone::Neck);
        request_tow(side, self.eid, self.begun.to_bits(), at(self.entry, self.axis, 0.5 * self.depth.min(self.through)), bone, trunk, tow);
    }
    fn hurt(&self, player: &Handle, npc: &Handle, weapon: &Handle, side: usize, blow: Option<Strike>, now: f64) {
        if let Some(blow) = blow.filter(|_| !self.dead && !self.mortal && !combo::owns(self.eid)) {
            if strike(player, npc, weapon, self.entry, blow, now) {
                impact::struck_alive(self.eid, side, now);
            }
        }
    }
    pub fn stain(&self, npc: &Handle, weapon: &Handle, side: usize, amount: f32) {
        vfx::coat_weapon_blood_if_flesh(npc, weapon, side, amount);
    }
    fn mark(&self, npc: &Handle, point: V3, out: V3) {
        if vfx::is_flesh_npc(npc) {
            effects::spawn_surface_wound(self.eid, point, self.axis, out, true, self.knife());
        }
    }
    /// The tip shows on the other side.
    pub fn come_out(&mut self, npc: &Handle, weapon: &Handle, side: usize) {
        self.crossed = true;
        let out = at(self.entry, self.axis, self.through);
        self.mark(npc, out, self.axis);
        if !self.quiet {
            vfx::emit_skewer_exit_vfx(npc, self.zone, out, self.axis);
        }
        feel(side, 0.62, 28.0);
        self.stain(npc, weapon, side, 0.22);
    }
    /// Nothing keeps them any longer.
    pub fn release_hold(&mut self, npc: &Handle) {
        if let Some(order) = self.order.take() {
            held::let_go(npc, &order);
        }
        if std::mem::take(&mut self.slowed) {
            held::unslow(npc);
        }
    }
    pub fn slow(&mut self, npc: &Handle, rate: f32, seconds: f64) {
        held::slow(npc, rate, seconds);
        self.slowed = true;
    }
}

/// The people around, dead ones too, whom a blow of the player may land on.
fn people(player: &Handle, now: f64) -> Vec<(Handle, bool)> {
    if live(|l| !(0.0..LOOK).contains(&(now - l.near_at))) {
        let mut found: Vec<(u64, WeakHandle)> = melee::people(player, NEAR)
            .iter()
            .filter(|e| r::is_a(e, "NPCPuppet"))
            .map(|e| (melee::entity_id(e), WeakHandle::from_handle(e)))
            .collect();
        rules::recall(&mut found, bp::known_corpses());
        live(|l| (l.near, l.near_at) = (found.into_iter().map(|f| f.1).collect(), now));
    }
    let near = live(|l| l.near.clone());
    let mut out = Vec::new();
    for npc in near.iter().map(WeakHandle::lock) {
        if npc.is_null() || !r::b(&npc, "IsAttached", &[]) {
            continue;
        }
        let dead = is_dead(&npc);
        let taken = vr_perks::is_execution_target(melee::entity_id(&npc));
        if !taken && (dead || melee::struck(player, &npc, r::b(&npc, "IsActive", &[]))) {
            out.push((npc, dead));
        }
    }
    out
}

/// A blade in the hand that is in nobody: does this push go in?
fn seek(player: &Handle, weapon: &Handle, side: usize, blade: Option<Reach>, now: f64) {
    let Some(b) = blade.filter(|b| b.free && !combo::on_the_way() && !vr_perks::finisher_action_active()) else {
        live(|l| l.motion[side].clear());
        return;
    };
    let ready = live(|l| {
        l.motion[side].push(now, b.tip, b.wrist, b.body);
        (now >= l.free_at[side]).then(|| l.motion[side].travel()).flatten()
    });
    let Some(travel) = ready else { return };
    let axis = norm3(sub3(b.tip, b.base));
    let carried = live(|l| (now < l.carry.1).then_some(l.carry.0));
    if carried.is_none() && rules::thrust(rules::gate(b.arch, true), &travel, axis).is_none() {
        return;
    }
    let mut best: Option<(Handle, bool, Handle, Skeleton, Contact)> = None;
    let mut close = false;
    for (npc, dead) in people(player, now) {
        let push = rules::thrust(rules::gate(b.arch, dead), &travel, axis).map(|p| p.along);
        let Some(along) = push.or_else(|| (carried == Some(melee::entity_id(&npc))).then_some(1.0)) else { continue };
        let Some((slots, body)) = effects::bones(&npc) else { continue };
        match pierce_body::contact(&body, b.base, b.tip, 0.0) {
            Some(c) => {
                let better = best.as_ref().is_none_or(|(.., other)| c.score < other.score);
                if better && rules::zone_takes(c.zone, along) && !effects::wall_between(b.base, c.enter) {
                    best = Some((npc, dead, slots, body, c));
                }
            }
            None => {
                let margin = if b.arch == BladeArchetype::Knife { CLOSE_KNIFE } else { CLOSE };
                close |= pierce_body::contact(&body, b.base, b.tip, margin).is_some();
            }
        }
    }
    if let Some((npc, dead, slots, body, contact)) = best {
        enter(player, weapon, side, &b, &npc, dead, &slots, &body, &contact, now);
    } else if close {
        CLOSE_AT[side].store(now.to_bits(), Relaxed);
        guards::mute_surface_hits(0.14);
    }
}

#[allow(clippy::too_many_arguments)]
fn enter(
    player: &Handle, weapon: &Handle, side: usize, b: &Reach, npc: &Handle, dead: bool, slots: &Handle, body: &Skeleton,
    c: &Contact, now: f64,
) {
    let eid = melee::entity_id(npc);
    let Some(frame) = crate::blade_natives::slot_frame(slots.instance, CName::hashed(BONES[c.bone]).0) else { return };
    let axis = norm3(sub3(b.tip, b.base));
    let knife = b.arch == BladeArchetype::Knife;
    let Some(anchor) = Anchor::new(c, axis, body, (frame.position(), frame.orientation()), dead) else { return };
    let (first, most) = hold::room(b.arch, b.base, b.tip, c.enter);
    let (hardness, metal) = hold::hardness(c.zone, guards::body_hardness(npc), dead);
    // The port's own wide blows stop before anything else happens.
    guards::mute_surface_hits(0.30);
    guards::spare_limbs(eid, 0.75);
    let boss = r::b(npc, "IsBoss", &[]);
    let low = !dead && !boss && (impact::is_downed(npc) || posture::is_low_posture(npc));
    let vital = !matches!(c.zone, BodyZone::LeftArm | BodyZone::RightArm | BodyZone::LeftLeg | BodyZone::RightLeg);
    let quiet = knife && !dead && !boss && vital && !impact::is_downed(npc) && body_lean::knife_watch_owns_id(eid, now);
    let mut l = Lodged {
        npc: WeakHandle::from_handle(npc),
        eid,
        slots: WeakHandle::from_handle(slots),
        weapon: if weapon.is_null() { 0 } else { melee::entity_id(weapon) },
        arch: b.arch,
        zone: c.zone,
        bone: c.bone,
        anchor,
        entry0: c.enter,
        entry: c.enter,
        axis,
        shift: [0.0; 3],
        from: dead.then(|| (axis, frame.orientation())),
        lean: STRAIGHT,
        most,
        hardness,
        metal,
        stop: Stop::default(),
        behind: None,
        bitten: false,
        sight: Sight::default(),
        depth: first,
        pull: [0.0; 3],
        through: dot3(sub3(c.exit, c.enter), axis),
        crossed: false,
        wound: Wound::new(b.arch, c.zone, quiet, first, now),
        dead,
        boss,
        low,
        mortal: quiet,
        quiet,
        order: None,
        slowed: false,
        begun: now,
        seen_at: now,
        spare_at: now + 0.25,
        pose_at: now + 0.40,
        burn_at: now + 0.45,
        slid_at: now,
        tense_at: now,
        grind_at: now,
        woken_at: now,
        blood: 0.0,
    };
    if let Some((depth, wall)) = behind(c.enter, axis, most, knife) {
        l.stop.probe(Some(depth), most, now);
        l.behind = Some(wall);
    }
    // No shift: the rail takes the hand from where it is, so nothing jumps.
    if !l.rail(side) {
        return;
    }
    IN[side].store(eid, Relaxed);
    if quiet {
        guards::reserve_knife_contact(l.weapon, 0.30, eid);
    }
    // Held before they are hurt: their own reaction must not throw them off the blade, and the first blow may be the last.
    if !dead {
        l.keep_there(npc);
    }
    l.mark(npc, c.enter, v3_mul(axis, -1.0));
    if metal {
        vfx::emit_armor_deflect_vfx(player, c.enter, v3_mul(axis, -1.0), true);
    }
    if !quiet {
        feel(side, if metal { 1.0 } else { 0.84 }, 65.0);
        vfx::emit_pierce_entry_vfx(player, npc, weapon, side, c.zone, c.enter, axis, knife);
    }
    l.hurt(player, npc, weapon, side, l.wound.entry(), now);
    cvr_host::vlog!(
        "[pierce] IN side={side} arch={:?} zone={:?} dead={dead} quiet={quiet} low={low} first={first:.2} most={most:.2} through={:.2} stop={:?}\n",
        b.arch, c.zone, l.through, l.stop.depth()
    );
    live(|s| s.sides[side] = Some(l));
}

/// How this person is still held by a blade that was left in them; nothing when it cannot be measured.
pub fn hold_again(l: &Lodged, npc: &Handle, weapon: &Handle, t: &Retaken) -> Option<(Anchor, [f32; 4])> {
    if t.side > 1 || is_in(t.side) || weapon.is_null() || t.depth < 0.02 || !r::b(npc, "IsAttached", &[]) {
        return None;
    }
    let bone = l.bone_pose()?;
    let (_, body) = effects::bones(npc)?;
    Some((l.anchor.again(&body, bone)?, bone.1))
}
/// A hand takes back the blade it had left there: it slides in the same wound again, from where it is.
pub fn resume(mut l: Lodged, npc: &Handle, weapon: &Handle, t: &Retaken, (anchor, turned): (Anchor, [f32; 4]), now: f64) {
    let side = t.side;
    l.dead |= is_dead(npc) || r::b(npc, "IsRagdolling", &[]);
    l.weapon = melee::entity_id(weapon);
    l.anchor = anchor;
    (l.entry0, l.entry, l.axis, l.shift, l.pull) = (t.entry, t.entry, norm3(t.axis), [0.0; 3], [0.0; 3]);
    (l.from, l.lean) = (l.dead.then_some((l.axis, turned)), STRAIGHT);
    (l.sight, l.depth) = (Sight::default(), t.depth.clamp(0.03, l.most));
    (l.begun, l.seen_at, l.slid_at, l.tense_at, l.grind_at, l.woken_at) = (now, now, now, now, now, now);
    (l.spare_at, l.pose_at, l.burn_at) = (now, now + 0.40, now + 0.45);
    blade_pose::clear_constraint(side as i32);
    if !l.rail(side) {
        return;
    }
    blade_pose::seat_penetration(side, t.wrist.0, t.wrist.1);
    DROPPED[side].store(0, Relaxed);
    IN[side].store(l.eid, Relaxed);
    if !l.dead {
        l.keep_there(npc);
    }
    feel(side, 0.60, 40.0);
    cvr_host::log!("[bp] a blade taken back in a body: hand {side}, {:?}, dead {}, {:.2} m deep\n", l.zone, l.dead, l.depth);
    live(|s| s.sides[side] = Some(l));
}

/// One image of a blade that is in someone.
fn follow(player: &Handle, weapon: &Handle, npc: &Handle, side: usize, l: &mut Lodged, blade: Option<Reach>, now: f64) -> Result<(), End> {
    if DROPPED[side].swap(0, Relaxed) != 0 {
        return Err(End::Gone("dropped"));
    }
    if hold::outstayed(l.dead || l.mortal, now - l.begun) {
        return Err(End::Gone("time"));
    }
    if blade.is_some_and(|b| b.arch == l.arch) {
        l.seen_at = now;
    }
    let same = if l.weapon == 0 { now - l.seen_at < 0.25 } else { !weapon.is_null() && melee::entity_id(weapon) == l.weapon };
    if !same {
        return Err(End::Gone("weapon"));
    }
    if npc.is_null() || !r::b(npc, "IsAttached", &[]) || vr_perks::is_execution_target(l.eid) {
        return Err(End::Gone("body"));
    }
    if !l.dead {
        let mortal = guards::set_lodged(npc, true);
        if is_dead(npc) || r::b(npc, "IsRagdolling", &[]) {
            // Something else killed them: the blade follows the body.
            l.dead = true;
            if let Some(order) = l.order.take() {
                held::let_go(npc, &order);
            }
            l.slow(npc, SLOW_LOW, HELD_MORTAL);
        } else if mortal && !l.mortal {
            l.mortal = true;
            if !l.boss {
                l.slow(npc, SLOW_MORTAL, HELD_MORTAL);
            }
        } else if !l.mortal && now - l.begun >= HELD {
            l.release_hold(npc);
        }
    }

    // Where the wound went.
    let body = effects::bones(npc).map(|(_, b)| b);
    let Some((bone, moved)) = l.bone_pose().zip(body).and_then(|(f, b)| Some((f, l.anchor.moved(&b, f)?))) else {
        return Err(End::Gone("bone"));
    };
    let mut shift = moved;
    if l.dead {
        let (axis, was) = l.from.get_or_insert((l.axis, bone.1));
        l.lean = hold::leans(*axis, was, bone.1);
        l.axis = qrot(l.lean, *axis);
        let lever = sub3(l.entry0, l.anchor.from());
        shift = v3_add(moved, sub3(qrot(l.lean, lever), lever));
    }
    let leaned = if l.dead { 0.0 } else { bp::leaned(l.eid) };
    if hold::torn_away(l.dead, len3(sub3(shift, l.shift)), len3(shift) - leaned) {
        return Err(End::Gone("moved"));
    }
    l.shift = shift;
    l.entry = v3_add(l.entry0, shift);

    // What the hand did since the last image.
    let hand = blade_pose::penetration_telemetry(side);
    if !hand.active {
        return Err(End::Rail(hand.end));
    }
    let slid = (hand.depth - l.depth).abs();
    l.depth = hand.depth;
    l.pull = [hand.pull.x, hand.pull.y, hand.pull.z];
    if let Some(b) = blade.filter(|_| hand.slip_speed.abs() < 0.15) {
        l.sight.see(dot3(sub3(b.tip, l.entry), l.axis), l.depth);
    }

    // What stops the tip behind them.
    if l.stop.due(now) {
        let found = behind(l.entry, l.axis, l.most, l.knife());
        let (depth, wall) = found.map_or((None, None), |(d, w)| (Some(d), Some(w)));
        if l.stop.probe(depth, l.most, now) {
            l.behind = wall;
        } else if l.stop.depth().is_none() {
            l.behind = None;
        }
    }
    let (face, limit) = l.limits();
    let shown = l.shown();
    if l.stop.depth().is_some() {
        if l.sight.touch(shown, face) {
            feel(side, 0.95, 45.0);
            bp::play_sound(player, "w_cyb_mantis_scrape_medium");
        }
        let biting = shown >= face + 0.015;
        if biting && !l.bitten {
            if let Some(wall) = &l.behind {
                feel(side, 1.0, 60.0);
                bp::mark_stab(player, wall.at, wall.normal, &wall.material);
            }
        }
        l.bitten = biting || l.bitten && shown >= face - 0.015;
    } else {
        (l.sight.touching, l.bitten) = (false, false);
    }
    if !l.rail(side) {
        return Err(End::Gone("rail"));
    }
    if l.dead {
        l.tow(side, npc, bone.0, &hand, now);
    }
    guards::mute_surface_hits(0.25);
    if l.quiet {
        guards::reserve_knife_contact(l.weapon, 0.25, l.eid);
    }
    if now >= l.spare_at {
        l.spare_at = now + 0.25;
        guards::spare_limbs(l.eid, 0.75);
    }
    if l.low && !l.dead && now >= l.pose_at {
        l.pose_at = now + 0.40;
        posture::hold_posture(l.eid, 2.5);
    }
    if !l.dead && !l.quiet && now >= l.burn_at && bp::blade_heat(side) > 0.35 {
        l.burn_at = now + 0.45;
        let burning = red4ext_abi::tweakdbid::from_name("BaseStatusEffect.Burning");
        bp::apply_status_effect_with_instigator(npc, burning, melee::entity_id(player));
        bp::play_sound(npc, "w_cyb_mantis_scrape_medium");
    }

    // Out of the back.
    if !l.crossed && shown >= l.through + OUT_THE_BACK {
        l.come_out(npc, weapon, side);
    }

    // Turned in the wound, or deep into it.
    let twists = l.wound.twists();
    let blow = l.wound.step(l.depth, hand.twist, l.stop.depth().is_some().then_some(limit - l.sight.off), now);
    if l.wound.twists() > twists {
        feel(side, 1.0, 95.0);
        if !l.quiet {
            vfx::emit_twist_wound_vfx(player, npc, weapon, side, l.zone, l.entry, l.axis);
            l.mark(npc, l.entry, v3_mul(l.axis, -1.0));
        }
    } else if blow.is_some() && !l.dead {
        feel(side, 0.94, 75.0);
        vfx::emit_pierce_deep_vfx(npc, l.zone, l.entry);
        l.stain(npc, weapon, side, 0.32);
    }
    l.hurt(player, npc, weapon, side, blow, now);

    // The blade slides, or the hand strains without moving it.
    let (slip, strain) = (hand.slip_speed.abs(), hand.tension.abs());
    if slip >= 0.06 && now - l.slid_at >= 0.045 {
        l.slid_at = now;
        let out = hand.slip_speed < 0.0;
        let mut strength = if out {
            (0.28 + slip * 0.26 + l.depth * 0.42).clamp(0.30, 0.84)
        } else {
            (0.22 + slip * 0.22 + l.depth * 0.38).clamp(0.24, 0.76)
        };
        if l.metal && slip >= 0.15 && now - l.grind_at >= 0.24 {
            l.grind_at = now;
            strength = (strength + 0.22).min(1.0);
            vfx::emit_armor_deflect_vfx(player, l.entry, v3_mul(l.axis, -1.0), true);
        }
        feel(side, strength, if out { 28.0 } else { 22.0 });
    } else if slip < 0.05 && strain >= 0.012 && now - l.tense_at >= 0.070 {
        l.tense_at = now;
        feel(side, (strain * 7.5).clamp(0.10, 0.26), 14.0);
    }
    if slid > 0.002 {
        l.blood += slid;
        if l.blood >= 0.055 {
            l.stain(npc, weapon, side, (l.blood * 1.15).clamp(0.08, 0.24));
            l.blood = 0.0;
        }
    }
    Ok(())
}

/// The blade is out.
pub fn leave(player: &Handle, weapon: &Handle, npc: &Handle, side: usize, l: &mut Lodged, end: End, now: f64) {
    let other = 1 - side;
    let shared = IN[other].load(Relaxed) == l.eid;
    blade_pose::clear_constraint(side as i32);
    IN[side].store(0, Relaxed);
    let (out, rail) = match end {
        End::Rail(e) => (hold::way_out(e), Some(e)),
        End::Gone(_) | End::Left => (Out::Lost, None),
    };
    let drawn = out != Out::Lost;
    let peak = l.wound.peak();
    live(|s| {
        s.motion[side].clear();
        s.free_at[side] = now + if l.wound.in_belly() && drawn { AGAIN_BELLY } else { AGAIN };
    });
    cvr_host::vlog!(
        "[pierce] OUT side={side} zone={:?} dead={} mortal={} peak={peak:.2} held={:.2}s why={}\n",
        l.zone, l.dead, l.mortal, now - l.begun, match &end { End::Gone(why) => why, End::Rail(e) => rail_name(*e), End::Left => "left" }
    );
    if npc.is_null() {
        return;
    }
    l.dead |= is_dead(npc);
    if l.quiet {
        guards::reserve_knife_contact(l.weapon, 0.20, l.eid);
        l.mortal = l.wound.silent_end(out);
        if l.mortal && l.wound.in_belly() && !l.dead {
            l.mortal = guards::knife_abdomen_wound(player, npc, weapon) == 2;
        }
    }
    if shared {
        // The other blade still holds them: it keeps the death back, and them in place.
        live(|s| {
            if let Some(o) = s.sides[other].as_mut() {
                o.mortal |= l.mortal;
                o.slowed |= std::mem::take(&mut l.slowed);
                if o.order.is_none() {
                    o.order = l.order.take();
                }
            }
        });
        if let Some(order) = l.order.take() {
            held::let_go(npc, &order);
        }
    } else {
        guards::set_lodged(npc, false);
        l.release_hold(npc);
    }
    guards::spare_limbs(l.eid, 0.60);
    if drawn {
        guards::mute_surface_hits(0.20);
    }
    let stays = matches!(end, End::Left);
    if !stays && (drawn || peak >= if l.knife() { 0.05 } else { 0.08 }) {
        let (strength, ms) = if out == Out::Ripped { (1.0, 110.0) } else if drawn { (0.84, 58.0) } else { (0.45, 30.0) };
        feel(side, strength, ms);
        if l.quiet {
            l.stain(npc, weapon, side, (0.18 + peak * 0.90).clamp(0.20, 0.55));
        } else {
            vfx::emit_withdrawal_vfx(player, npc, weapon, side, l.zone, l.entry, l.axis, out == Out::Ripped, l.mortal || l.dead);
        }
    }
    if l.low && !l.dead && !l.mortal {
        posture::hold_posture(l.eid, 0.90);
    }
    if l.dead || combo::owns(l.eid) {
        return;
    }
    if l.mortal {
        if !shared {
            held::finish(player, npc, l.quiet);
            impact::struck_alive(l.eid, side, now);
        }
        return;
    }
    l.hurt(player, npc, weapon, side, l.wound.out(out), now);
    if shared || l.quiet || l.low || l.boss {
        return;
    }
    let past = len3(l.pull);
    if let Some(how) = rail.and_then(|e| hold::reel(e, l.knife(), peak, bp::leaned(l.eid), past)) {
        if !is_dead(npc) {
            held::send_reeling(npc, how, if past > 0.05 { l.pull } else { l.axis });
        }
    }
}

fn rail_name(end: PenetrationEnd) -> &'static str {
    match end {
        PenetrationEnd::Extracted => "extracted",
        PenetrationEnd::Lateral => "lateral",
        PenetrationEnd::Overrun => "overrun",
        PenetrationEnd::Expired => "expired",
        PenetrationEnd::Rip => "rip",
    }
}

/// `held`: what the weapon in hand is.
pub fn tick(player: &Handle, weapon: &Handle, held: Option<BladeArchetype>, now: f64) {
    for side in 0..2 {
        let blade = bp::reach(side, held).filter(|b| on(b.arch));
        let hybrid = blade.map_or_else(|| live(|s| s.sides[side].as_ref().is_some_and(|l| l.weapon == 0)), |b| b.hybrid);
        let none = Handle::null();
        let weapon = if hybrid { &none } else { weapon };
        let Some(mut l) = live(|s| s.sides[side].take()) else {
            seek(player, weapon, side, blade, now);
            continue;
        };
        let npc = l.npc.lock();
        match follow(player, weapon, &npc, side, &mut l, blade, now) {
            Ok(()) => live(|s| s.sides[side] = Some(l)),
            Err(end) => leave(player, weapon, &npc, side, &mut l, end, now),
        }
    }
}

/// A menu, a vehicle, the end of the world: every blade is out, nobody is hurt.
pub fn drop_all(player: &Handle, why: &'static str) {
    for side in 0..2 {
        if let Some(mut l) = live(|s| s.sides[side].take()) {
            let npc = l.npc.lock();
            leave(player, &Handle::null(), &npc, side, &mut l, End::Gone(why), melee::real_time());
        }
    }
    live(|s| {
        s.near.clear();
        s.near_at = f64::NEG_INFINITY;
    });
}

/// The world goes away, or the feature is turned off: people are let go of, nothing else.
pub fn forget_all() {
    for side in 0..2 {
        let left = live(|s| s.sides[side].take());
        if IN[side].swap(0, Relaxed) != 0 {
            blade_pose::clear_constraint(side as i32);
        }
        if let Some(mut l) = left {
            let npc = l.npc.lock();
            if !npc.is_null() {
                guards::set_lodged(&npc, false);
                l.release_hold(&npc);
            }
        }
    }
}

/// Until then, a blade that is in this person goes in without a new push.
pub fn carry(eid: u64, until: f64) {
    live(|s| s.carry = (eid, until));
}

/// Whatever it has cost them so far, they die when the blade leaves. False: no blade is in them.
pub fn doom(eid: u64) -> bool {
    let mut npc = None;
    live(|s| {
        for l in s.sides.iter_mut().flatten().filter(|l| l.eid == eid) {
            (l.mortal, l.slowed) = (true, true);
            npc = Some(l.npc.lock());
        }
    });
    let Some(npc) = npc else { return false };
    if !npc.is_null() {
        held::slow(&npc, SLOW_MORTAL, HELD_MORTAL);
    }
    true
}

/// Every blade in this person comes out.
pub fn pull_out(player: &Handle, eid: u64, now: f64) {
    for side in 0..2 {
        if let Some(mut l) = live(|s| s.sides[side].take_if(|l| l.eid == eid)) {
            let npc = l.npc.lock();
            leave(player, &Handle::null(), &npc, side, &mut l, End::Gone("combo"), now);
        }
    }
}

/// This person leaves the world: nothing more to tell them.
pub fn forget(eid: u64) {
    for side in 0..2 {
        if IN[side].load(Relaxed) == eid && eid != 0 {
            live(|s| s.sides[side] = None);
            IN[side].store(0, Relaxed);
            blade_pose::clear_constraint(side as i32);
        }
    }
}

/// For the hips, the knees and the feet of someone alive (`body_lean`).
pub fn snapshot(side: usize) -> Option<PierceLeanSnapshot> {
    with(side, |l| snapshot_of(l, side).filter(|_| !l.low)).flatten()
}
pub fn snapshot_of(l: &Lodged, side: usize) -> Option<PierceLeanSnapshot> {
    let npc = l.npc.lock();
    if npc.is_null() {
        return None;
    }
    Some(PierceLeanSnapshot {
        side,
        npc,
        npc_eid: l.eid,
        zone: zone_name(l.zone),
        entry_world: l.entry,
        wound_world: l.entry,
        axis_world: l.axis,
        pull_world: l.pull,
        depth: l.shown(),
        // A tip that a wall stops pushes nobody with its guard.
        guard: if l.limits().1 >= l.most { l.most } else { 0.0 },
        dead: l.dead,
        boss: l.boss,
        wall_pinned: false,
        wall_point: None,
        pulling_out: false,
        slide_amount: 0.0,
        two_handed: cvr_rig::vrik::sword_pair::is_active(),
        mortal: l.mortal,
    })
}
