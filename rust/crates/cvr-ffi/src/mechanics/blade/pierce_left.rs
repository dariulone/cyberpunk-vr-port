//! A katana or a knife the hand let go of in someone (`katana_penetration.lua`, Blade Protocol 0.9.33): it follows the
//! body, or nails it to what is behind. `planted_blade` moves the weapon and sees the hands; this file does what
//! happens to the person.
//!
//! `planted_blade` runs under the lock of `blade_protocol`: what it says is only noted here, and `tick` acts on it
//! later in the same frame, once that lock is free.

use super::pierce::PierceLeanSnapshot;
use super::pierce_held as held;
use super::pierce_hold::Reel;
use super::pierce_live::{self as live, feel, is_dead, End, Lodged, Retaken};
use super::pierce_nail::{self as rules, Fate, Hung, Nail, Push, Pushes};
use super::pierce_rules::{Out, Strike};
use super::pierce_strike::strike;
use super::vfx;
use crate::mechanics::blade_protocol::blade_push::PushEvent;
use crate::mechanics::blade_protocol::corpse_cut::{BONES, V3};
use crate::mechanics::blade_protocol::surface_stab::LeaveSpec;
use crate::mechanics::blade_protocol::{self as bp, combat_guards as guards, impact, len3, qmul, sub3, v3_add, v3_mul, wall_struggle};
use crate::mechanics::hand_collision::nat;
use crate::mechanics::menu_rt as r;
use crate::script_call::Value;
use cvr_rig::vrik::physhands::bp_blade::request_corpse_pin;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;

/// What `request_corpse_pin` answers.
const SEEKING: i32 = 1;
const HELD: i32 = 2;
const MISSING: i32 = 3;
const LOST: i32 = 5;

/// Someone alive on a wall is slowed down this much, or this much once killed by the blade, for so long, s.
const SLOW: f32 = 0.08;
const SLOW_MORTAL: f32 = 0.04;
const LONGEST: f64 = 95.0;
/// They hang first and die at most this much later: killed standing, the game throws them away.
const KILL_AFTER: f64 = 0.60;
/// Without physics, a body that went further than this from its nail is no longer on it, m.
const SLIP: f32 = 0.35;
/// A nailed body the game or the port may have put to sleep since, s.
const ASLEEP: f64 = 2.5;
/// How often a body must be told to stay limp: while the game plays a death, and someone knocked out, s.
const LIMP: f64 = 0.12;
const LIMP_KO: f64 = 0.40;
/// Someone knocked out hangs this long, s.
const KO: f64 = 8.0;
const SHOVE: f64 = 0.12;

struct Left {
    l: Lodged,
    side: usize,
    at: f64,
    /// The hand has just opened.
    fresh: bool,
    /// In what is behind them too.
    wall: bool,
    corpse: bool,
    full: f32,
    /// The body is gone from the blade: taking it back hurts nobody.
    fell: bool,
    /// A silent knife: they die when it comes out.
    pending: bool,
    mortal_at: Option<f64>,
    kill_at: Option<f64>,
    nail: Option<Nail>,
    nailed: bool,
    nailed_at: f64,
    code: i32,
    body: i32,
    slid: f32,
    limp_at: f64,
    /// Their last pose alive on the wall: the bone, and how it was turned.
    alive: Option<(V3, [f32; 4])>,
    recall: bool,
    bone_at: V3,
    pushes: Pushes,
    shove_at: f64,
}
// SAFETY: the handles are only used on the game's main thread.
unsafe impl Send for Left {}

/// What `planted_blade` has to do with the weapon.
pub enum Watch {
    InPlace,
    /// The nail did not hold: the blade stays in the body and goes with it.
    Follows(WeakHandle, u64),
    Falls,
}

static LEFT: Mutex<Option<Left>> = Mutex::new(None);
/// Who is nailed alive: they do not react to other blows.
static PINNED: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU8 = AtomicU8::new(IN_PLACE);
const IN_PLACE: u8 = 0;
const FOLLOWS: u8 = 1;
const FALLS: u8 = 2;
/// The blade is out: taken back by a hand, or lost.
static ENDED: AtomicU8 = AtomicU8::new(0);
const LOST_IT: u8 = 1;
const TAKEN: u8 = 2;
static PUSHED: Mutex<Option<PushEvent>> = Mutex::new(None);
/// By the hand that takes it back, when it holds it as it is there.
static RETAKEN: Mutex<Option<Retaken>> = Mutex::new(None);

fn left<R>(f: impl FnOnce(&mut Option<Left>) -> R) -> R {
    f(&mut LEFT.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn any() -> bool {
    left(|l| l.is_some())
}
pub fn is_pinned(eid: u64) -> bool {
    eid != 0 && PINNED.load(Relaxed) == eid
}

fn behind(l: &Lodged, side: usize) -> rules::Behind {
    rules::Behind {
        arch: l.arch,
        normal: l.behind.as_ref().filter(|_| l.sight.touching).map(|b| b.normal),
        dead: l.dead,
        boss: l.boss,
        zone: l.zone,
        held: l.order.is_some() || l.mortal,
        shared: live::is_in(1 - side) && live::is_in_body(l.eid) && live::same_body(),
    }
}

/// Opening the hand leaves the blade there.
pub fn can_leave(side: usize) -> bool {
    !any() && live::with(side, |l| l.weapon != 0 && rules::stays(l.arch, l.shown())).unwrap_or(false)
}

/// The hand opened: the blade is on its own from now on.
pub fn leave(side: usize, now: f64) -> Option<LeaveSpec> {
    if !can_leave(side) {
        return None;
    }
    let l = live::take(side)?;
    let wall = rules::pins(&behind(&l, side));
    let depth = l.shown();
    let bite = l.behind.as_ref().map_or(0.0, |b| b.room);
    let sink = l.stop.depth().filter(|_| wall).map_or(0.0, |stop| rules::sink(l.most, stop, bite, depth));
    let spec = LeaveSpec {
        entity: None,
        bone: (!wall).then(|| (l.slots.clone(), CName::hashed(BONES[l.bone]).0)),
        in_body: true,
        entry: l.entry,
        axis: l.axis,
        depth,
        sink,
    };
    cvr_host::vlog!("[pierce] LEFT side={side} zone={:?} dead={} mortal={} depth={depth:.2} wall={wall}\n", l.zone, l.dead, l.mortal);
    STATUS.store(IN_PLACE, Relaxed);
    ENDED.store(0, Relaxed);
    *PUSHED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    PINNED.store(if wall && !l.dead { l.eid } else { 0 }, Relaxed);
    let new = Left {
        side,
        at: now,
        fresh: true,
        wall,
        corpse: l.dead,
        full: (depth + sink).min(l.most),
        fell: false,
        pending: false,
        mortal_at: (wall && l.mortal).then_some(now),
        kill_at: None,
        nail: None,
        nailed: false,
        nailed_at: now,
        code: -1,
        body: 0,
        slid: 0.0,
        limp_at: 0.0,
        alive: None,
        recall: false,
        bone_at: bone(&l).map_or(l.entry, |b| b.0),
        pushes: Pushes::default(),
        shove_at: 0.0,
        l,
    };
    left(|s| *s = Some(new));
    Some(spec)
}

pub fn watch() -> Watch {
    match STATUS.load(Relaxed) {
        FALLS => Watch::Falls,
        FOLLOWS => {
            STATUS.store(IN_PLACE, Relaxed);
            left(|s| s.as_ref().map(|s| (s.l.slots.clone(), s.l.bone)))
                .map_or(Watch::Falls, |(slots, bone)| Watch::Follows(slots, CName::hashed(BONES[bone]).0))
        }
        _ if any() => Watch::InPlace,
        _ => Watch::Falls,
    }
}
/// What pushing it meets: the skull keeps a blade straighter, a wall keeps it from going further.
pub fn meets() -> (bool, bool) {
    left(|s| s.as_ref().map_or((false, false), |s| (s.l.zone == vfx::BodyZone::Head, s.wall)))
}
pub fn pushed(e: &PushEvent) {
    let mut p = PUSHED.lock().unwrap_or_else(|e| e.into_inner());
    let before = p.take().map_or((0.0, 0.0), |b| (b.sunk, b.moved));
    *p = Some(PushEvent { sunk: e.sunk + before.0, moved: e.moved + before.1, ..*e });
}
/// After `ended(true)`: the blade is still in them.
pub fn resumed(t: Retaken) {
    *RETAKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
}
pub fn ended(taken: bool) {
    ENDED.store(if taken { TAKEN } else { LOST_IT }, Relaxed);
}

fn bone(l: &Lodged) -> Option<(V3, [f32; 4])> {
    let slots = l.slots.lock();
    let slot = (!slots.is_null()).then(|| crate::blade_natives::slot_frame(slots.instance, CName::hashed(BONES[l.bone]).0))??;
    Some((slot.position(), slot.orientation()))
}
fn ask(mode: i32, a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
    request_corpse_pin(mode, a, b, c)
}
fn from_v3(v: V3) -> [f32; 4] {
    [v[0], v[1], v[2], 0.0]
}

impl Left {
    /// Nothing keeps them but the nail.
    fn loosen(&mut self, npc: &Handle) {
        PINNED.store(0, Relaxed);
        if !self.l.dead {
            guards::set_lodged(npc, false);
        }
        self.l.release_hold(npc);
    }

    /// Hangs the limp body on the blade.
    fn hang(&mut self, npc: &Handle, now: f64) -> bool {
        let last = self.alive.filter(|_| !self.corpse);
        let hung = Hung {
            entry: self.l.entry,
            axis: self.l.axis,
            bone: last.map_or(self.bone_at, |a| a.0),
            zone: self.l.zone,
            thick: self.l.through,
            depth: self.l.shown(),
            full: self.full,
            most: self.l.most,
            stop: self.l.stop.depth(),
        };
        let n = rules::nail(&hung, last.map(|_| self.l.behind.as_ref().map(|b| b.at)));
        self.code = ask(n.mode, n.at, n.axis, n.bone)[0] as i32;
        self.nailed = self.code > 0;
        self.nailed_at = now;
        self.slid = 0.0;
        self.recall = self.nailed && last.is_some();
        self.nail = Some(n);
        if self.recall {
            held::limp(npc, false);
        }
        cvr_host::vlog!("[pierce] NAIL fresh={} asked={} {n:?}\n", last.is_some(), self.nailed);
        self.nailed
    }

    fn unhang(&mut self, npc: &Handle, now: f64) {
        if !std::mem::take(&mut self.nailed) {
            return;
        }
        ask(0, [0.0; 4], [0.0; 4], [0.0; 4]);
        // Asleep or frozen on the wall, they would stay in the air without the blade.
        if !npc.is_null() && (self.code != HELD || now - self.nailed_at > ASLEEP) {
            if self.body > 0 {
                nat::<bool>("VRCorpseFreeze", &[Value::Int32(self.body), Value::Bool(false)]);
            }
            held::limp(npc, true);
        }
    }

    fn settle_death(&mut self, player: &Handle, npc: &Handle, force: bool, now: f64) {
        if self.kill_at.is_some_and(|at| force || now >= at || self.code == HELD) {
            self.kill_at = None;
            if !npc.is_null() {
                held::finish(player, npc, self.l.quiet);
            }
        }
    }

    /// The first image after the hand opened.
    fn settle(&mut self, player: &Handle, weapon: &Handle, npc: &Handle, now: f64) {
        if !self.wall {
            self.pending = self.l.wound.silent_end(Out::Drawn);
            live::leave(player, weapon, npc, self.side, &mut self.l, End::Left, now);
            return;
        }
        live::rest(self.side, now);
        if let Some(b) = self.l.behind.as_ref().filter(|b| b.room > 0.0) {
            bp::mark_stab(player, b.at, b.normal, &b.material);
        }
        if self.l.dead {
            self.l.release_hold(npc);
            guards::spare_limbs(self.l.eid, 0.60);
            self.hang(npc, now);
        } else {
            self.l.slow(npc, if self.l.mortal { SLOW_MORTAL } else { SLOW }, LONGEST);
        }
    }

    fn follow(&mut self, player: &Handle, npc: &Handle, now: f64) -> u8 {
        if npc.is_null() || !r::b(npc, "IsAttached", &[]) {
            if std::mem::take(&mut self.wall) && !npc.is_null() {
                self.loosen(npc);
            }
            self.settle_death(player, npc, true, now);
            self.unhang(npc, now);
            self.fell = true;
            return FALLS;
        }
        if !self.wall {
            return IN_PLACE;
        }
        if self.l.dead {
            let status = self.follow_nail(npc, now);
            self.settle_death(player, npc, !self.nailed, now);
            return status;
        }
        if is_dead(npc) || r::b(npc, "IsRagdolling", &[]) {
            self.loosen(npc);
            self.l.dead = true;
            return self.hang_or_fall(npc, now);
        }
        if guards::set_lodged(npc, true) && !self.l.mortal {
            self.l.mortal = true;
            self.mortal_at = Some(now);
            self.l.slow(npc, SLOW_MORTAL, LONGEST);
        }
        if let Some(b) = bone(&self.l) {
            self.alive = Some(b);
        }
        let limit = wall_struggle::limit_for(self.l.eid);
        match rules::fate(now - self.at, self.mortal_at.map(|at| now - at), limit) {
            None => IN_PLACE,
            Some(Fate::Dies) => {
                self.loosen(npc);
                self.l.dead = true;
                self.kill_at = Some(now + KILL_AFTER);
                let status = self.hang_or_fall(npc, now);
                self.settle_death(player, npc, status == FALLS, now);
                status
            }
            Some(Fate::BreaksFree) => {
                self.loosen(npc);
                self.wall = false;
                self.fell = true;
                held::send_reeling(npc, Reel::Stumbles, v3_mul(self.l.axis, -1.0));
                FALLS
            }
        }
    }

    fn hang_or_fall(&mut self, npc: &Handle, now: f64) -> u8 {
        if self.hang(npc, now) {
            return IN_PLACE;
        }
        self.wall = false;
        self.fell = true;
        FALLS
    }

    fn follow_nail(&mut self, npc: &Handle, now: f64) -> u8 {
        let mut code = -1;
        if self.nailed {
            let [c, body, _, slid] = ask(2, [0.0; 4], [0.0; 4], [0.0; 4]);
            code = c as i32;
            if body > 0.0 {
                self.body = body as i32;
            }
            if code == HELD {
                self.slid = slid;
            }
        }
        let at = bone(&self.l);
        if code == SEEKING {
            self.code = code;
            if let Some(((was, turned), (is, turn))) = self.alive.filter(|_| self.recall).zip(at) {
                // The game may already have laid them down: back to where they were on the wall.
                let back = qmul(turned, [-turn[0], -turn[1], -turn[2], turn[3]]);
                let way = if back[3] < 0.0 { -1.0 } else { 1.0 };
                ask(3, from_v3(is), [back[0] * way, back[1] * way, back[2] * way, 0.0], from_v3(was));
            }
            if self.recall && now >= self.limp_at {
                self.limp_at = now + LIMP;
                held::limp(npc, false);
            }
            return IN_PLACE;
        }
        // Knocked out, not dead: the game would make them stand up again.
        let out_cold = self.kill_at.is_none() && now - self.at < KO && !is_dead(npc) && !r::b(npc, "IsIncapacitated", &[]);
        if out_cold {
            if let Some(n) = self.nail.filter(|_| code == LOST) {
                let n = Nail { mode: 1, ..n.after(self.slid) };
                self.slid = 0.0;
                self.nail = Some(n);
                self.limp_at = 0.0;
                code = ask(1, n.at, n.axis, n.bone)[0] as i32;
                if code <= 0 {
                    code = MISSING;
                }
            }
            if now >= self.limp_at {
                self.limp_at = now + LIMP_KO;
                held::limp(npc, true);
            }
            if code == SEEKING {
                self.code = code;
                return IN_PLACE;
            }
        }
        let gone = at.map_or(0.0, |(p, _)| len3(sub3(p, self.bone_at)));
        if code == HELD {
            self.code = code;
            self.bone_at = at.map_or(self.bone_at, |a| a.0);
            return IN_PLACE;
        }
        if code == LOST && gone <= SLIP {
            self.code = code;
            return IN_PLACE;
        }
        cvr_host::vlog!("[pierce] NAIL_END code={code} gone={gone:.2}\n");
        self.code = code;
        self.unhang(npc, now);
        self.wall = false;
        if self.corpse && (code == MISSING || code < 0) {
            return FOLLOWS;
        }
        self.fell = true;
        FALLS
    }

    /// A bare hand moved the blade.
    fn push(&mut self, player: &Handle, weapon: &Handle, npc: &Handle, e: &PushEvent, now: f64) {
        let side = e.side.unwrap_or(self.side);
        self.l.depth = e.depth - self.l.sight.off;
        (self.l.entry, self.l.axis) = (e.entry, e.axis);
        self.bone_at = bone(&self.l).map_or(self.bone_at, |b| b.0);
        if !self.l.crossed && e.depth >= self.l.through + live::OUT_THE_BACK {
            self.l.come_out(npc, weapon, side);
        }
        let dead = self.l.dead || is_dead(npc) || r::b(npc, "IsRagdolling", &[]);
        let felt = self.pushes.push(&Push { sunk: e.sunk, turned: e.moved, strain: e.strain }, dead || self.l.mortal || self.l.quiet, now);
        if felt.bleeds {
            vfx::emit_pierce_deep_vfx(npc, self.l.zone, e.entry);
        }
        if dead {
            if let Some((at, strain)) = e.at.zip(e.strain).filter(|_| now >= self.shove_at) {
                self.shove_at = now + SHOVE;
                impact::shove(npc, at, strain);
            }
            return;
        }
        if let Some(blow) = felt.hurt {
            guards::spare_limbs(self.l.eid, 0.60);
            if strike(player, npc, weapon, e.entry, blow, now) {
                impact::struck_alive(self.l.eid, side, now);
            }
            self.l.stain(npc, weapon, side, 0.25);
        }
        if felt.staggers && !self.wall && !self.l.boss {
            held::send_reeling(npc, Reel::Stumbles, e.strain.unwrap_or(e.axis));
        }
    }

    /// The blade is in a hand again and still in them. `Some`: it could not be, and `end` does the rest.
    fn resume(mut self, player: &Handle, weapon: &Handle, npc: &Handle, t: &Retaken, now: f64) -> Option<Self> {
        let Some(held) = (!self.fell).then(|| live::hold_again(&self.l, npc, weapon, t)).flatten() else { return Some(self) };
        if self.wall {
            self.loosen(npc);
        }
        PINNED.store(0, Relaxed);
        self.settle_death(player, npc, true, now);
        self.unhang(npc, now);
        self.l.mortal |= self.pending;
        live::resume(self.l, npc, weapon, t, held, now);
        None
    }

    /// The blade is back in a hand, or gone.
    fn end(mut self, player: &Handle, weapon: &Handle, npc: &Handle, taken: bool, now: f64) {
        if self.wall && !npc.is_null() {
            self.loosen(npc);
        }
        PINNED.store(0, Relaxed);
        self.settle_death(player, npc, true, now);
        self.unhang(npc, now);
        cvr_host::vlog!("[pierce] LEFT_END taken={taken} dead={} mortal={} held={:.1}s\n", self.l.dead, self.l.mortal, now - self.at);
        if npc.is_null() {
            return;
        }
        let dead = self.l.dead || is_dead(npc);
        let point = bone(&self.l).map_or(self.l.entry, |b| v3_add(self.l.entry, sub3(b.0, self.bone_at)));
        let side = self.side;
        if taken {
            live::rest(side, now);
            if !self.fell {
                feel(side, 0.84, 58.0);
                if self.l.quiet {
                    self.l.stain(npc, weapon, side, (0.18 + self.l.wound.peak() * 0.90).clamp(0.20, 0.55));
                } else {
                    vfx::emit_withdrawal_vfx(player, npc, weapon, side, self.l.zone, point, self.l.axis, false, dead || self.l.mortal);
                }
            }
        }
        if dead {
            return;
        }
        let mut silent = taken && self.pending;
        if silent && self.l.wound.in_belly() {
            guards::reserve_knife_contact(self.l.weapon, 0.20, self.l.eid);
            silent = guards::knife_abdomen_wound(player, npc, weapon) == 2;
        }
        if self.l.mortal || silent {
            held::finish(player, npc, self.l.quiet);
            impact::struck_alive(self.l.eid, side, now);
        } else if taken && !self.fell && !self.l.quiet && !weapon.is_null() {
            guards::spare_limbs(self.l.eid, 0.60);
            if strike(player, npc, weapon, point, Strike { scale: 1.0, heavy: true }, now) {
                impact::struck_alive(self.l.eid, side, now);
            }
            if !self.l.boss && !is_dead(npc) {
                held::send_reeling(npc, Reel::Stumbles, v3_mul(self.l.axis, -1.0));
            }
        }
    }
}

pub fn tick(player: &Handle, weapon: &Handle, now: f64) {
    let Some(mut s) = left(Option::take) else { return };
    let npc = s.l.npc.lock();
    if std::mem::take(&mut s.fresh) && !npc.is_null() {
        s.settle(player, weapon, &npc, now);
    }
    let end = ENDED.swap(0, Relaxed);
    if end != 0 {
        let back = RETAKEN.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = back.filter(|_| end == TAKEN && !npc.is_null()) {
            match s.resume(player, weapon, &npc, &t, now) {
                None => return,
                Some(same) => s = same,
            }
        }
        s.end(player, weapon, &npc, end == TAKEN, now);
        return;
    }
    let status = s.follow(player, &npc, now);
    let push = PUSHED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(e) = push.filter(|_| status != FALLS) {
        s.push(player, weapon, &npc, &e, now);
    }
    // `watch` clears FOLLOWS once the weapon has changed hands.
    if status != IN_PLACE {
        STATUS.store(status, Relaxed);
    }
    left(|l| *l = Some(s));
}

/// The world goes away, or the feature is turned off: people are let go of, nothing else.
pub fn forget_all() {
    PINNED.store(0, Relaxed);
    let Some(mut s) = left(Option::take) else { return };
    if s.nailed {
        ask(0, [0.0; 4], [0.0; 4], [0.0; 4]);
    }
    let npc = s.l.npc.lock();
    if !npc.is_null() && !s.l.dead {
        s.loosen(&npc);
    }
}

/// Someone alive on a wall, for `wall_struggle` and `body_lean`.
pub fn snapshot() -> Option<PierceLeanSnapshot> {
    left(|s| {
        let s = s.as_ref().filter(|s| s.wall && !s.l.dead)?;
        let mut snap = live::snapshot_of(&s.l, s.side)?;
        snap.pull_world = [0.0; 3];
        snap.guard = 0.0;
        snap.wall_pinned = true;
        snap.wall_point = s.l.behind.as_ref().map(|b| b.at);
        snap.two_handed = false;
        snap.mortal = s.l.mortal;
        Some(snap)
    })
}
