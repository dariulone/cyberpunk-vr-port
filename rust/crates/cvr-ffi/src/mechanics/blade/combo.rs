//! The finishing combo of Blade Protocol 0.9.33 in the game (`init.lua`, `finisher_target.lua`): both blades thrust at
//! someone who can be finished, the player goes to them, the world slows down, and every blow does what it looks like
//! until the player ends it (`combo_rules.rs`). What goes in follows `pierce_live`; the death is the one of the port's
//! own finishers (`vr_perks`), which need the trigger held where this one needs it released.
//!
//! Called from `pierce::tick`, after the blades that are in someone.

use super::combo_rules::{self as rules, Act, Combo, DoubleThrust, Ending, Pose as Hands, Stun, Verdict, Zone};
use super::pierce::{self, BladeArchetype};
use super::pierce_rules::Motion;
use super::vfx::{self, BodyZone};
use super::{pierce_held as held, pierce_live as live};
use crate::mechanics::blade_protocol::corpse_cut::{self, Pose, Skeleton, V3};
use crate::mechanics::blade_protocol::{
    self as bp, combat_guards as guards, dot3, effects, impact, len3, norm3, sub3, traversal, v3_add, v3_mul, Reach,
};
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::{belt, game_system, melee, menu_rt as r, vr_perks};
use cvr_rig::vrik::{climb_traversal as ct, hand_body};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// How far someone is looked for, m, how often, and how long they are kept once out of sight, s.
const FAR: f64 = 4.55;
const LOOK: f64 = 0.115;
const KEPT: f64 = 0.43;
/// How straight the player looks at them to choose them, then to thrust at them (cosines).
const GAZE: f32 = 0.92;
const GAZE_THRUST: f32 = 0.70;
/// The controllers' slots, by side, and what still counts as a hand that presses nothing.
const TRIGGER: [i32; 2] = [154, 160];
const GRIP: [i32; 2] = [155, 49];
const TRIGGER_FREE: f32 = 0.35;
const GRIP_FREE: f32 = 0.42;
/// The speed of the world, and of everybody else, while the player keeps theirs.
const REASON: &str = "vr_blade_combo";
const WORLD: f64 = 0.30;
const OTHERS: f32 = 0.04;
const OTHERS_FAR: f64 = 40.0;
const OTHERS_AGAIN: f64 = 0.5;
const OTHERS_FOR: f64 = 1.5;
/// Their health is kept here, %: they stay on their feet, and nothing else kills them.
const HEALTH: f64 = 60.0;
const HOLD_AGAIN: f64 = 1.0;
/// Between the last blow and their death; the longest combo; between two combos, s.
const DIES_AFTER: f64 = 0.50;
const LONGEST: f64 = 58.0;
const CALM: f64 = 1.5;
/// A blade that stays against them strikes again after this, s.
const REARM: f64 = 0.28;
/// The blades may be lost from sight for this long, s.
const UNSEEN: f64 = 0.35;
/// After the dash the thrust that opened it still goes in for this long, s.
const CARRIED: f64 = 0.35;
/// `corpse_cut`'s limbs.
const LIMBS: [&str; 5] = ["LEFT_ARM", "RIGHT_ARM", "LEFT_LEG", "RIGHT_LEG", "HEAD"];
const HEAD: usize = 4;
/// Their bones, indices of `corpse_cut::BONES`.
const HEAD_BONE: usize = 0;
const CHEST_BONE: usize = 1;
const ARM_BONES: [usize; 2] = [3, 4];

enum Stage {
    /// The player dashes to them.
    Going,
    Fighting,
    /// The last blow landed: they die at this time.
    Dying(f64),
}

enum End {
    Killed,
    /// The blade stays in them and kills when it leaves.
    Lodged,
    Stopped(&'static str),
}

struct Run {
    npc: WeakHandle,
    eid: u64,
    sword: bool,
    rules: Combo,
    stage: Stage,
    begun: f64,
    /// Where the player stood for the last blow, and where they are.
    from: V3,
    body: V3,
    health: Option<f64>,
    inside: [bool; 2],
    old: [Option<Pose>; 2],
    motion: [Motion; 2],
    touching: [Option<f64>; 2],
    seen_at: f64,
    hold_at: f64,
    stun: Stun,
    /// Their orders: to stay where they are.
    order: Option<Handle>,
    others_at: f64,
    others: Vec<(u64, WeakHandle)>,
    /// Limbs already off, bits of `LIMBS`.
    cut: u32,
    blows: i32,
}

struct Aim {
    npc: WeakHandle,
    eid: u64,
    seen_at: f64,
}

#[derive(Default)]
struct State {
    thrust: DoubleThrust,
    aim: Option<Aim>,
    looked_at: f64,
    calm_until: f64,
    run: Option<Run>,
}
// SAFETY: the handles are only used on the game's main thread, from `pierce::tick`.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Who the combo is played on. Read from the game's own hooks.
static ON: AtomicU64 = AtomicU64::new(0);
/// The player is dashing to them: nothing goes into anybody on the way.
static GOING: AtomicBool = AtomicBool::new(false);

/// Out of the lock while the game is called.
fn take() -> State {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default()
}
fn put(s: State) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

pub fn is_on() -> bool {
    ON.load(Relaxed) != 0
}
/// This person belongs to the combo: no ordinary blow, wound or finisher counts on them.
pub fn owns(eid: u64) -> bool {
    eid != 0 && ON.load(Relaxed) == eid
}

pub fn on_the_way() -> bool {
    GOING.load(Relaxed)
}

/// The player stands and fights: no climbing. Not on the way, where stopping the climb would stop the dash with it.
pub fn stands() -> bool {
    is_on() && !on_the_way()
}

fn eyes() -> Option<(V3, V3)> {
    // SAFETY: plain reads of the view pose the rig publishes every image.
    let (p, q) = unsafe { (hand_body::view_world_pos(), hand_body::view_world_rot()) };
    let [x, y, z, w] = q;
    let ahead = [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)];
    (p[3] > 0.5).then(|| ([p[0], p[1], p[2]], norm3(ahead)))
}
fn hand(side: usize) -> Option<V3> {
    // SAFETY: plain read of the raw hand the rig publishes every image.
    let h = unsafe { hand_body::hand_raw_world(side == 1) };
    (h[3] >= 0.5 && h.iter().all(|v| v.is_finite())).then(|| [h[0], h[1], h[2]])
}
fn feet(npc: &Handle) -> Option<V3> {
    belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]).ok().map(|p| [p[0], p[1], p[2]])
}
fn at4(p: V3) -> [f32; 4] {
    [p[0], p[1], p[2], 1.0]
}

/// The health of someone: the share left, %, and in points.
fn health(eid: u64) -> Option<(f64, f64)> {
    let pools = game_system("GetStatPoolsSystem");
    if pools.is_null() {
        return None;
    }
    let id = [eid, 0u64];
    let read = |share| {
        rt::num(&pools, "GetStatPoolValue", &[A::P(id.as_ptr().cast()), A::N(r::ev("gamedataStatPoolType", "Health")), A::B(share)])
    };
    Some((read(true)?, read(false)?)).filter(|(share, points)| *share > 0.0 && *points > 0.0)
}
fn set_health(player: &Handle, eid: u64, share: f64) {
    let Some((now, points)) = health(eid) else { return };
    let id = [eid, 0u64];
    let change = points / now * (share - now);
    let kind = r::ev("gamedataStatPoolType", "Health");
    let how = [A::P(id.as_ptr().cast()), A::N(kind), A::N(change), A::H(player), A::B(false), A::B(false)];
    rt::call(&game_system("GetStatPoolsSystem"), "RequestChangingStatPoolValue", &how);
}

/// The world slows down around the player, or goes on.
fn slow_world(on: bool) {
    let time = game_system("GetTimeSystem");
    if time.is_null() {
        return;
    }
    let (reason, none) = (CName::hashed(REASON).0, CName::hashed("None").0);
    if on {
        rt::call(&time, "SetTimeDilation", &[A::Name(reason), A::N(WORLD), A::N(LONGEST + 2.0)]);
        rt::call(&time, "SetTimeDilationOnLocalPlayerZero", &[A::Name(reason), A::N(1.0), A::N(LONGEST + 2.0)]);
    } else {
        rt::call(&time, "UnsetTimeDilation", &[A::Name(reason), A::Name(none)]);
        rt::call(&time, "UnsetTimeDilationOnLocalPlayerZero", &[A::Name(reason), A::Name(none)]);
    }
}

/// The one the player looks at, among those the finisher perk allows.
fn choose(player: &Handle, head: V3, look: V3, before: Option<u64>) -> Option<(Handle, u64)> {
    let mut best: Option<(f32, Handle, u64)> = None;
    for npc in melee::npcs(player, FAR) {
        if !vr_perks::blades_may_finish(player, &npc) || impact::is_mounted(&npc) || impact::is_downed(&npc) {
            continue;
        }
        let eid = melee::entity_id(&npc);
        let Some(chest) = effects::bones(&npc).and_then(|(_, b)| b[CHEST_BONE]) else { continue };
        let same = before == Some(eid);
        let straight = dot3(norm3(sub3(chest, head)), look);
        if straight < if same { GAZE_THRUST } else { GAZE } || effects::wall_between(head, chest) {
            continue;
        }
        let score = straight + if same { 0.05 } else { 0.0 };
        if best.as_ref().is_none_or(|(b, ..)| score > *b) {
            best = Some((score, npc, eid));
        }
    }
    best.map(|(_, npc, eid)| (npc, eid))
}

impl State {
    /// Nobody is being finished: do both blades thrust at someone who can be?
    fn watch(&mut self, player: &Handle, blades: &[Option<Reach>; 2], now: f64) -> Option<Run> {
        let found = self.thrust_at(player, blades, now);
        if found.is_none() {
            self.thrust.clear();
        }
        let (npc, eid, hands, head, toward, sword) = found?;
        if !self.thrust.push(hands, toward, sword) {
            return None;
        }
        self.thrust.clear();
        let run = begin(player, &npc, eid, hands.body, head, sword, now);
        if let Err(why) = &run {
            cvr_host::log!("[combo] refused: {why}\n");
            self.calm_until = now + 0.5;
        }
        run.ok()
    }

    #[allow(clippy::type_complexity)]
    fn thrust_at(&mut self, player: &Handle, blades: &[Option<Reach>; 2], now: f64) -> Option<(Handle, u64, Hands, V3, V3, bool)> {
        let sword = has_sword(blades);
        let body = blades.iter().flatten().next().filter(|_| out(blades, sword))?.body;
        let (head, look) = eyes()?;
        if !(0.0..LOOK).contains(&(now - self.looked_at)) {
            self.looked_at = now;
            if let Some((npc, eid)) = choose(player, head, look, self.aim.as_ref().map(|a| a.eid)) {
                self.aim = Some(Aim { npc: WeakHandle::from_handle(&npc), eid, seen_at: now });
            }
        }
        let aim = self.aim.as_ref().filter(|a| now - a.seen_at < KEPT)?;
        let (npc, eid) = (aim.npc.lock(), aim.eid);
        if npc.is_null() || vr_perks::finisher_action_active() {
            return None;
        }
        let free = |side: usize| {
            let holds = blades[side].is_some_and(|b| b.arch == BladeArchetype::Katana);
            // A blade may already be in them: this very thrust put it there.
            blades[side].is_none_or(|b| b.free)
                && live::with(side, |l| l.eid == eid && now - l.begun < 0.5).unwrap_or(true)
                && belt::shared(TRIGGER[side]) < TRIGGER_FREE.into()
                && (holds || belt::shared(GRIP[side]) < GRIP_FREE.into())
        };
        let toward = norm3(sub3(feet(&npc)?, body));
        if !free(0) || !free(1) || dot3(toward, look) < GAZE_THRUST {
            return None;
        }
        Some((npc, eid, Hands { at: now, body, head, hands: [hand(0)?, hand(1)?] }, head, toward, sword))
    }
}

fn has_sword(blades: &[Option<Reach>; 2]) -> bool {
    blades.iter().flatten().any(|b| b.arch == BladeArchetype::Katana)
}
/// A sword is enough by itself; the Mantis blades have to be out both.
fn out(blades: &[Option<Reach>; 2], sword: bool) -> bool {
    if sword { has_sword(blades) } else { blades.iter().all(Option::is_some) }
}
fn apart(a: V3, b: V3) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn begin(player: &Handle, npc: &Handle, eid: u64, body: V3, head: V3, sword: bool, now: f64) -> Result<Run, &'static str> {
    let time = game_system("GetTimeSystem");
    if time.is_null() || r::b(&time, "IsTimeDilationActive", &[]) {
        return Err("time already slowed");
    }
    if !bp::on_the_ground() {
        return Err("in the air");
    }
    let chest = effects::bones(npc).and_then(|(_, b)| b[CHEST_BONE]).ok_or("no bones")?;
    let gap = apart(chest, head);
    let stage = match rules::dash(gap, sword) {
        None => Stage::Fighting,
        Some(far) => {
            let way = norm3([chest[0] - head[0], chest[1] - head[1], 0.0]);
            let to = v3_add(body, v3_mul(way, far));
            if feet(npc).is_none_or(|f| (f[2] - body[2]).abs() > 0.65) || !traversal::ground_is_clear(body, way, far) {
                return Err("no way to them");
            }
            if !ct::begin_ground_dash(ct::Vec3::from_arr(body), ct::Vec3::from_arr(to), 1) {
                return Err("no dash");
            }
            Stage::Going
        }
    };
    ON.store(eid, Relaxed);
    GOING.store(matches!(stage, Stage::Going), Relaxed);
    let before = health(eid).map(|(share, _)| share);
    vr_perks::hold_for_combo(npc, true);
    slow_world(true);
    live::feel(0, 0.68, 40.0);
    live::feel(1, 0.68, 40.0);
    cvr_host::log!("[combo] begins: target={eid:#x} sword={sword} gap={gap:.2} dash={} health={before:.0?}\n", matches!(stage, Stage::Going));
    Ok(Run {
        npc: WeakHandle::from_handle(npc),
        eid,
        sword,
        rules: Combo::new(sword, now),
        stage,
        begun: now,
        from: body,
        body,
        health: before,
        inside: [false; 2],
        old: [None; 2],
        motion: Default::default(),
        touching: [None; 2],
        seen_at: now,
        hold_at: now,
        stun: Stun::default(),
        order: held::keep(npc),
        others_at: f64::NEG_INFINITY,
        others: Vec::new(),
        cut: 0,
        blows: 0,
    })
}

impl Run {
    fn step(&mut self, player: &Handle, weapon: &Handle, blades: &[Option<Reach>; 2], now: f64) -> Result<(), End> {
        let npc = self.npc.lock();
        if npc.is_null() || !r::b(&npc, "IsAttached", &[]) {
            return Err(End::Stopped("gone"));
        }
        guards::mute_surface_hits(0.25);
        if live::is_dead(&npc) {
            return Err(End::Stopped("dead"));
        }
        if let Stage::Dying(at) = self.stage {
            return if now >= at { Err(End::Killed) } else { Ok(()) };
        }
        if impact::is_downed(&npc) {
            return Err(End::Stopped("fell"));
        }
        if out(blades, self.sword) {
            self.seen_at = now;
        } else if now - self.seen_at > UNSEEN {
            return Err(End::Stopped("blades away"));
        }
        if let Some(b) = blades.iter().flatten().next() {
            self.body = b.body;
        }
        if now - self.begun > LONGEST {
            return Err(End::Stopped("too long"));
        }
        self.keep(player, &npc, now);
        let Some((_, bones)) = effects::bones(&npc) else { return Err(End::Stopped("no bones")) };
        if matches!(self.stage, Stage::Going) {
            return self.arrive(&bones, now);
        }
        if let Some(why) = self.rules.over(apart(self.body, self.from), now) {
            return Err(End::Stopped(why));
        }
        for side in 0..2 {
            let none = Handle::null();
            let weapon = if blades[side].is_none_or(|b| b.hybrid) { &none } else { weapon };
            if let Some((act, at, way)) = self.read(side, blades[side].as_ref(), &bones, now) {
                self.blow(player, &npc, weapon, side, act, at, way, &bones, now)?;
            }
            if matches!(self.stage, Stage::Dying(_)) {
                break;
            }
        }
        Ok(())
    }

    /// The player is on their way.
    fn arrive(&mut self, bones: &Skeleton, now: f64) -> Result<(), End> {
        if ct::keep_approach_alive(None) == ct::ApproachPhase::Moving && now - self.begun < 1.0 {
            return Ok(());
        }
        ct::cancel_air_dive();
        let gap = eyes().zip(bones[CHEST_BONE]).map_or(f32::MAX, |((head, _), chest)| apart(head, chest));
        if gap > 1.7 {
            return Err(End::Stopped("stopped on the way"));
        }
        GOING.store(false, Relaxed);
        self.stage = Stage::Fighting;
        self.from = self.body;
        live::carry(self.eid, now + CARRIED);
        Ok(())
    }

    /// They stay on their feet and alive, do not hit back, and nobody else moves.
    fn keep(&mut self, player: &Handle, npc: &Handle, now: f64) {
        if self.inside == [false; 2] && self.stun.again(vr_perks::is_held_for_combo(npc), now) {
            vr_perks::hold_for_combo(npc, false);
            vr_perks::hold_for_combo(npc, true);
            if let Some(order) = self.order.take() {
                held::let_go(npc, &order);
            }
            self.order = held::keep(npc);
        }
        if now >= self.hold_at {
            self.hold_at = now + HOLD_AGAIN;
            vr_perks::hold_for_combo(npc, true);
            bp::register_finisher_execution(self.eid, true);
            if health(self.eid).is_some_and(|(share, _)| (share - HEALTH).abs() > 5.0) {
                set_health(player, self.eid, HEALTH);
            }
        }
        if now >= self.others_at {
            self.others_at = now + OTHERS_AGAIN;
            for other in melee::npcs(player, OTHERS_FAR) {
                let eid = melee::entity_id(&other);
                if eid == self.eid || pierce::is_npc_pierced(eid) || r::b(&other, "IsCrowd", &[]) {
                    continue;
                }
                held::slow(&other, OTHERS, OTHERS_FOR);
                if !self.others.iter().any(|(e, _)| *e == eid) {
                    self.others.push((eid, WeakHandle::from_handle(&other)));
                }
            }
        }
    }

    fn free_others(&mut self) {
        for (eid, other) in self.others.drain(..) {
            let other = other.lock();
            if !other.is_null() && !pierce::is_npc_pierced(eid) {
                held::unslow(&other);
            }
        }
    }

    /// What this hand has just done to them, where, and which way the blade went.
    fn read(&mut self, side: usize, blade: Option<&Reach>, bones: &Skeleton, now: f64) -> Option<(Act, V3, V3)> {
        let entry = live::with(side, |l| (l.eid == self.eid).then_some((l.entry, l.axis))).flatten();
        let went = self.inside[side] != entry.is_some();
        if went {
            self.inside[side] = entry.is_some();
            self.rules.plant(side, entry.is_some());
            // The blade that has just left them does not cut on its way.
            self.touching[side] = Some(now);
        }
        let Some(b) = blade else {
            self.old[side] = None;
            self.motion[side].clear();
            return None;
        };
        self.motion[side].push(now, b.tip, b.wrist, b.body);
        let old = self.old[side].replace((b.base, b.tip));
        if let Some((entry, axis)) = entry {
            if went {
                return Some((Act::Thrust, entry, axis));
            }
            if !self.rules.may_tear() {
                return None;
            }
            let t = self.motion[side].travel()?;
            let moved = t.wrist?;
            let toward = sub3(bones[CHEST_BONE]?, self.body);
            return rules::tear(moved, t.span, toward, side).map(|act| (act, entry, norm3(moved)));
        }
        let Some(at) = corpse_cut::find_touch(bones, old, (b.base, b.tip), self.cut) else {
            self.touching[side] = None;
            return None;
        };
        let swung = self.motion[side].travel().filter(|t| rules::swings(t.tip, t.span, sub3(b.tip, b.base)))?;
        if self.touching[side].is_some_and(|since| now - since < REARM) || effects::wall_between(b.base, at) {
            return None;
        }
        self.touching[side] = Some(now);
        let (head, chest) = (bones[HEAD_BONE]?, bones[CHEST_BONE]?);
        let zone = rules::zone(at[2], head[2] - 0.10, chest[2]);
        let limb = corpse_cut::find_limb_cut(bones, old, (b.base, b.tip), self.cut | 1 << HEAD).map(|c| c.part);
        Some((Act::Slash(zone, limb), at, norm3(swung.tip)))
    }

    #[allow(clippy::too_many_arguments)]
    fn blow(
        &mut self, player: &Handle, npc: &Handle, weapon: &Handle, side: usize, act: Act, at: V3, way: V3, bones: &Skeleton,
        now: f64,
    ) -> Result<(), End> {
        let was_open = self.rules.open();
        let verdict = self.rules.feed(side, act, now);
        match verdict {
            Verdict::Nothing => return Ok(()),
            Verdict::Waiting => {
                live::feel(side, 0.60, 24.0);
                return Ok(());
            }
            Verdict::Hit | Verdict::Cut(_) | Verdict::Final(_) => {}
        }
        self.from = self.body;
        self.blows += 1;
        cvr_host::log!("[combo] blow {}: side={side} {act:?} -> {verdict:?}\n", self.blows);
        self.shake(npc, side, act);
        self.stun.shake(now);
        if let Act::Slash(zone, _) = act {
            let zone = match zone {
                Zone::Neck => BodyZone::Neck,
                Zone::Chest => BodyZone::Chest,
                Zone::Belly => BodyZone::Abdomen,
            };
            vfx::emit_slash_vfx(npc, weapon, side, zone, at, way, 4.0, !self.sword, false);
            if vfx::is_flesh_npc(npc) {
                effects::spawn_surface_wound(self.eid, at, way, norm3(sub3(self.body, at)), false, false);
            }
            live::feel(side, 1.0, 120.0);
        }
        vr_perks::sound_on(npc, if side == 0 { "w_cyb_finisher_mantis01_hit_L" } else { "w_cyb_finisher_mantis01_hit_R" });
        if let Verdict::Cut(limb) = verdict {
            self.sever(player, npc, weapon, side, limb, at, way);
        }
        if let Verdict::Final(ending) = verdict {
            return self.finale(player, npc, weapon, side, ending, at, way, bones, now);
        }
        if self.rules.open() && !was_open {
            // The other hand says that the end is theirs to choose.
            live::feel(1 - side, 0.80, 90.0);
        }
        Ok(())
    }

    /// They flinch where they stand, and stop for an instant.
    fn shake(&self, npc: &Handle, side: usize, act: Act) {
        let part = match act {
            Act::Slash(Zone::Neck, _) => 1,
            Act::Slash(Zone::Belly, _) => 4,
            _ if side == 0 => 3,
            _ => 2,
        };
        melee::queue_inplace_twitch_reaction(npc, 1, 1, part, 4, self.blows % 3);
        if self.inside == [false; 2] {
            held::slow(npc, 0.04, 0.12);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sever(&mut self, player: &Handle, npc: &Handle, weapon: &Handle, side: usize, limb: usize, at: V3, way: V3) {
        if self.cut & (1 << limb) != 0 {
            return;
        }
        self.cut |= 1 << limb;
        guards::allow_cut(self.eid);
        let (part, wound, at4) = (r::ev("gameDismBodyPart", LIMBS[limb]), r::ev("gameDismWoundType", "CLEAN"), at4(at));
        let how = [A::H(npc), A::N(part), A::N(wound), A::P(at4.as_ptr().cast()), A::B(limb == 2 || limb == 3)];
        rt::static_call("DismembermentComponent", "RequestDismemberment", &how);
        vfx::emit_sever_dismember_vfx(player, npc, weapon, side, BodyZone::Chest, at, way);
    }

    #[allow(clippy::too_many_arguments)]
    fn finale(
        &mut self, player: &Handle, npc: &Handle, weapon: &Handle, side: usize, ending: Ending, at: V3, way: V3, bones: &Skeleton,
        now: f64,
    ) -> Result<(), End> {
        cvr_host::log!("[combo] ending: {ending:?} after {} blows\n", self.rules.hits());
        live::feel(0, 1.0, 260.0);
        live::feel(1, 1.0, 260.0);
        slow_world(false);
        self.free_others();
        if matches!(ending, Ending::Blow(None)) && live::doom(self.eid) {
            return Err(End::Lodged);
        }
        live::pull_out(player, self.eid, now);
        match ending {
            Ending::Arms => {
                for (limb, bone) in ARM_BONES.into_iter().enumerate() {
                    self.sever(player, npc, weapon, side, limb, bones[bone].unwrap_or(at), way);
                }
            }
            Ending::Head => self.sever(player, npc, weapon, side, HEAD, at, way),
            Ending::Belly => {
                let chest = bones[CHEST_BONE].unwrap_or(at);
                for up in [-0.35, -0.30, -0.25] {
                    let belly = [chest[0], chest[1], chest[2] + up];
                    vfx::emit_skewer_exit_vfx(npc, BodyZone::Abdomen, belly, norm3(sub3(self.body, belly)));
                }
            }
            Ending::Blow(limb) => {
                if let Some(limb) = limb {
                    self.sever(player, npc, weapon, side, limb, at, way);
                }
            }
        }
        self.stage = Stage::Dying(now + DIES_AFTER);
        Ok(())
    }

    fn stop(mut self, player: &Handle, weapon: &Handle, end: End) {
        if matches!(self.stage, Stage::Going) {
            ct::cancel_air_dive();
        }
        slow_world(false);
        self.free_others();
        live::carry(0, 0.0);
        ON.store(0, Relaxed);
        GOING.store(false, Relaxed);
        let why = match end {
            End::Killed => "killed",
            End::Lodged => "blade left in them",
            End::Stopped(why) => why,
        };
        cvr_host::log!("[combo] ends: {why} blows={} cut={:#b}\n", self.rules.hits(), self.cut);
        let npc = self.npc.lock();
        if npc.is_null() || !r::b(&npc, "IsAttached", &[]) {
            bp::register_finisher_execution(self.eid, false);
            return;
        }
        vr_perks::hold_for_combo(&npc, false);
        if let Some(order) = self.order.take().filter(|_| !matches!(end, End::Lodged)) {
            held::let_go(&npc, &order);
        }
        if live::is_dead(&npc) {
            return;
        }
        // Nobody lives on without a limb.
        let dies = matches!(end, End::Killed) || self.cut != 0 && !matches!(end, End::Lodged);
        if dies {
            let chest = effects::bones(&npc).and_then(|(_, b)| b[CHEST_BONE]).unwrap_or(self.body);
            vr_perks::finish_with_blades(player, weapon, &npc, chest, norm3(sub3(chest, self.body)));
            return;
        }
        bp::register_finisher_execution(self.eid, false);
        if !matches!(end, End::Lodged) {
            if let (Some(before), Some((share, _))) = (self.health, health(self.eid)) {
                set_health(player, self.eid, before.min(share));
            }
        }
    }
}

/// `arch`: what the weapon in hand is.
pub fn tick(player: &Handle, weapon: &Handle, arch: Option<BladeArchetype>, now: f64) {
    let blades = [0, 1].map(|side| {
        bp::reach(side, arch).filter(|b| matches!(b.arch, BladeArchetype::Mantis | BladeArchetype::Katana) && live::on(b.arch))
    });
    play(player, weapon, &blades, now);
}

/// The hands are lost from sight: the combo waits a little for them, then stops.
pub fn tick_blind(player: &Handle, now: f64) {
    if is_on() {
        play(player, &Handle::null(), &[None, None], now);
    }
}

fn play(player: &Handle, weapon: &Handle, blades: &[Option<Reach>; 2], now: f64) {
    let mut s = take();
    match s.run.take() {
        Some(mut run) => match run.step(player, weapon, blades, now) {
            Ok(()) => s.run = Some(run),
            Err(end) => {
                run.stop(player, weapon, end);
                s.calm_until = now + CALM;
            }
        },
        None if now >= s.calm_until && bp::CFG.combos.load(Relaxed) => s.run = s.watch(player, blades, now),
        None => s.thrust.clear(),
    }
    put(s);
}

/// A menu, a vehicle, the end of the world: everything goes back to normal.
pub fn drop_all(player: &Handle, why: &'static str) {
    let s = take();
    if let Some(run) = s.run {
        run.stop(player, &Handle::null(), End::Stopped(why));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn climbing_stops_once_the_player_is_there_not_on_the_way() {
        assert!(!stands(), "no combo");
        ON.store(7, Relaxed);
        GOING.store(true, Relaxed);
        let going = stands();
        GOING.store(false, Relaxed);
        let there = stands();
        ON.store(0, Relaxed);
        assert!(!going, "the dash would stop");
        assert!(there);
    }
}
