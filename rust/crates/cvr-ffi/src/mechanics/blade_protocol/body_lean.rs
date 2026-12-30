//! Bit-for-bit Rust port of Blade Protocol VR 0.9.33 (`d0aad66`) `body_lean.lua` & `body_steps.lua` orchestration:
//! - Living enemy hips, knees, foot-stepping, dual-blade lifting/dangling, micro-travel (`AITeleportCommand`),
//!   hard-landing stumble, and post-release smooth return home (`2.50 s`) via `cvr_rig::vrik::body_pose::set_body_pose`.
//! - Stealth knife approach watcher (`KnifeWatch`: `1.65 m` acquire, `2.00 m` release, `4.5 s` window).
//! - Free-hand living NPC grab (`free_hand`: `Head`, `Chest`, arms/hands via `npc_grip::grip`) + stealth mouth cover
//!   haptic (`0.24 / 32 ms`) & jaw finger-wrap (`cvr_rig::vrik::grasp::grasp_person`).
//! - Cooperates cleanly with `blade/pierce.rs` (respects `npc_grip::side_active` and yields upper body during `wall_struggle`).

use super::balance::{qinv, qnorm};
use super::{dot3, len3, norm3, play_haptic, qrot, raycast_group, sub3, v3_add, v3_mul, TraceHit};
use crate::mechanics::blade::pierce::PierceLeanSnapshot;
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use cvr_physhands::bp_body_pose::BodySteps;
use cvr_rig::vrik::cyberware_natives::HandWorldSnapshot;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashMap;

pub const START: f32 = 0.020;
pub const GUARD_SLACK: f32 = 0.030;
pub const GUARD_NEAR: f32 = 0.020;
pub const FRICTION: f32 = 0.30;
pub const MAX_DRAG_PUSH: f32 = 0.06;
pub const MAX_DRAG_PULL: f32 = 0.05;
pub const TAU: f32 = 0.07;
pub const SPILL: f32 = 0.07;
pub const SPILL_SHARE: f32 = 0.70;
pub const HIPS_FREE: f32 = 0.07;
pub const HIPS_CHEST: f32 = 0.40;
pub const HIPS_BELLY: f32 = 0.90;
pub const HIPS_START: f32 = 0.010;
pub const KNEES_FREE: f32 = 0.03;
pub const KNEES_SHARE: f32 = 0.85;
pub const STAND_HIPS: f32 = 0.62;
pub const STAND_HEAD: f32 = 1.15;
pub const TRAVEL_FROM: f32 = 0.03;
pub const TRAVEL_STEP: f32 = 0.02;
pub const TRAVEL_WAIT: f64 = 0.80;
pub const JUMP: f32 = 0.50;
pub const HOME_TIME: f64 = 2.50;
pub const LAND_HEIGHT: f32 = 0.12;

pub const APPROACH_TIME: f64 = 4.5;
pub const APPROACH_NEAR: f32 = 1.65;
pub const APPROACH_FAR: f32 = 2.00;

#[derive(Clone, Copy)]
pub struct PartLimits {
    pub part: i32,
    pub side: f32,
    pub front: f32,
    pub back: f32,
    pub up: f32,
    pub down: f32,
    pub speed: f32,
}

pub const PART_HEAD: PartLimits = PartLimits {
    part: 4,
    side: 0.13,
    front: 0.12,
    back: 0.10,
    up: 0.03,
    down: 0.10,
    speed: 1.3,
};
pub const PART_CHEST: PartLimits = PartLimits {
    part: 5,
    side: 0.20,
    front: 0.26,
    back: 0.14,
    up: 0.03,
    down: 0.12,
    speed: 0.9,
};
pub const PART_HIPS: PartLimits = PartLimits {
    part: -1,
    side: 0.14,
    front: 0.18,
    back: 0.16,
    up: 0.0,
    down: 0.24,
    speed: 0.7,
};

/// Exact `body_lean.lua:81-92`: progressive directional hyperbolic-tangent resistance around rest pose.
pub fn soften(want: [f32; 3], part: PartLimits, scale: f32, extra: f32, sunk: f32) -> [f32; 3] {
    let flat = want[0].hypot(want[1]);
    let z = (want[2].min(0.0) + sunk).clamp(-part.down * scale, 0.0) - sunk
        + want[2].clamp(0.0, part.up * scale);
    if flat < 1e-5 {
        return [0.0, 0.0, z];
    }
    let ux = want[0] / flat;
    let uy = want[1] / flat;
    let ahead = if uy >= 0.0 { part.front } else { part.back };
    let limit = scale / ((ux / part.side).powi(2) + (uy / ahead).powi(2)).sqrt() + extra;
    let e = (-2.0 * flat / limit).exp();
    let kept = limit * (1.0 - e) / (1.0 + e);
    [ux * kept, uy * kept, z]
}

/// Exact `body_lean.lua:207-211`: detect free hand covering an enemy's mouth/jaw in NPC local space.
#[inline]
pub fn is_mouth_zone(p_local: [f32; 3], head_local: [f32; 3]) -> bool {
    if !p_local.iter().all(|v| v.is_finite()) || !head_local.iter().all(|v| v.is_finite()) {
        return false;
    }
    let d = sub3(p_local, head_local);
    d[1] > 0.035 && len3(sub3(d, [0.0, 0.095, -0.040])) < 0.110
}

#[derive(Clone, Copy)]
struct Frame {
    p: [f32; 3],
    q: [f32; 4],
}

impl Frame {
    fn to_local(&self, world: [f32; 3]) -> [f32; 3] {
        let inv = [-self.q[0], -self.q[1], -self.q[2], self.q[3]];
        qrot(inv, sub3(world, self.p))
    }
    fn to_world(&self, local: [f32; 3]) -> [f32; 3] {
        v3_add(self.p, qrot(self.q, local))
    }
    fn rot_local(&self, world_dir: [f32; 3]) -> [f32; 3] {
        let inv = [-self.q[0], -self.q[1], -self.q[2], self.q[3]];
        qrot(inv, world_dir)
    }
    fn rot_world(&self, local_dir: [f32; 3]) -> [f32; 3] {
        qrot(self.q, local_dir)
    }
}

fn npc_frame(npc: &Handle) -> Option<Frame> {
    if let Some((p, q)) = cvr_rig::vrik::npc_grip::entity_world_frame(npc.instance as usize) {
        return Some(Frame { p, q });
    }
    let p = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]).ok()?;
    let q = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldOrientation", &[]).ok()?;
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !(0.8..=1.2).contains(&n) || !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
        return None;
    }
    Some(Frame {
        p: [p[0], p[1], p[2]],
        q: [q[0] / n, q[1] / n, q[2] / n, q[3] / n],
    })
}

fn bone_local_slots(slots: &Handle, frame: Frame, bone: &str) -> Option<[f32; 3]> {
    if slots.is_null() {
        return None;
    }
    let wt = crate::blade_natives::slot_frame(slots.instance, CName::hashed(bone).0)?;
    let p = wt.position();
    p.iter().all(|v| v.is_finite()).then(|| frame.to_local(p))
}

fn bone_local(npc: &Handle, frame: Frame, bone: &str) -> Option<[f32; 3]> {
    let slots = r::o(npc, "GetSlotComponent", &[]);
    bone_local_slots(&slots, frame, bone)
}

fn npc_weight_scale(npc: &Handle, boss: bool) -> f32 {
    if r::b(npc, "IsMech", &[]) || r::b(npc, "IsDrone", &[]) {
        return 0.0;
    }
    let mut s: f32 = if r::b(npc, "IsMassive", &[]) { 0.5 } else { 1.0 };
    if boss {
        s = s.min(0.5);
    }
    s
}

impl BodyLeanState {
    /// How far a blade has bent this person, m.
    pub fn leaned(&self, eid: u64) -> f32 {
        self.pelvis.get(&eid).map_or(0.0, |p| super::len3(p.cur))
    }
}

fn move_impaled_living(npc: &Handle, world_pos: [f32; 3], yaw_deg: f32) -> bool {
    if npc.is_null() || !r::b(npc, "IsAttached", &[]) || r::b(npc, "IsDead", &[]) || r::b(npc, "IsRagdolling", &[]) {
        return false;
    }
    let ai = r::o(npc, "GetAIControllerComponent", &[]);
    if ai.is_null() {
        return false;
    }
    let cmd = crate::mechanics::lobby_ink::new("AITeleportCommand");
    if cmd.is_null() {
        return false;
    }
    if let Some(f) = rt::field(&cmd, "position") {
        if f.ty.size() >= 16 {
            let v = [world_pos[0], world_pos[1], world_pos[2], 1.0f32];
            unsafe { *(f.ptr as *mut [f32; 4]) = v };
        }
    }
    super::set_obj_f32(&cmd, "rotation", yaw_deg);
    if let Some(f) = rt::field(&cmd, "doNavTest") {
        if f.ty.size() >= 1 {
            unsafe { *(f.ptr as *mut u8) = 0 };
        }
    }
    rt::call(&ai, "SendCommand", &[A::H(&cmd)]).is_some_and(|o| Val::of(&o).bool())
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static KNIFE_WATCH_EID: AtomicU64 = AtomicU64::new(0);
static KNIFE_WATCH_EXPIRES_BITS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn knife_watch_owns_id(eid: u64, now: f64) -> bool {
    eid != 0
        && KNIFE_WATCH_EID.load(Relaxed) == eid
        && f64::from_bits(KNIFE_WATCH_EXPIRES_BITS.load(Relaxed)) > now
}

// ------------------------------------------------------------------ Stealth Knife Approach Watch

#[derive(Default)]
pub struct KnifeWatch {
    target_eid: u64,
    target: Option<WeakHandle>,
    spent_eid: u64,
    player_eid: u64,
    owned_overwrite: bool,
    expires: f64,
    renew_at: f64,
    next_scan: f64,
}

impl KnifeWatch {
    pub fn owns(&self, eid: u64, now: f64) -> bool {
        self.target_eid != 0 && self.target_eid == eid && now < self.expires
    }

    pub fn close(&mut self) {
        if self.owned_overwrite && self.player_eid != 0 {
            if let Some(ref wh) = self.target {
                let npc = wh.lock();
                if !npc.is_null() {
                    let senses = r::o(&npc, "GetSensesComponent", &[]);
                    if !senses.is_null() {
                        let pid = [self.player_eid, 0u64];
                        rt::call(&senses, "RemoveDetectionOverwrite", &[A::P(pid.as_ptr().cast())]);
                    }
                }
            }
        }
        self.target_eid = 0;
        self.target = None;
        self.owned_overwrite = false;
        self.expires = 0.0;
        self.renew_at = 0.0;
        KNIFE_WATCH_EID.store(0, Relaxed);
        KNIFE_WATCH_EXPIRES_BITS.store(0, Relaxed);
    }

    fn apply_detection_overwrite(&mut self, player: &Handle, npc: &Handle) {
        let senses = r::o(npc, "GetSensesComponent", &[]);
        if senses.is_null() || player.is_null() {
            return;
        }
        let pid = crate::mechanics::melee::entity_id(player);
        if pid == 0 {
            return;
        }
        self.player_eid = pid;
        let id_buf = [pid, 0u64];
        let already = rt::call(&senses, "HasDetectionOverwrite", &[A::P(id_buf.as_ptr().cast())])
            .is_some_and(|o| Val::of(&o).bool());
        if !already {
            rt::call(&senses, "SetDetectionOverwrite", &[A::P(id_buf.as_ptr().cast())]);
            self.owned_overwrite = true;
        }
    }

    fn behind(player_pos: [f32; 3], npc: &Handle) -> Option<(bool, f32, f32)> {
        let at = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldPosition", &[]).ok()?;
        let fwd = crate::mechanics::belt::m::<[f32; 4]>(npc, "GetWorldForward", &[]).ok()?;
        let dx = player_pos[0] - at[0];
        let dy = player_pos[1] - at[1];
        let dist = dx.hypot(dy);
        let fl = fwd[0].hypot(fwd[1]).max(0.001);
        let front = (fwd[0] * dx + fwd[1] * dy) / (dist.max(0.001) * fl);
        Some(((player_pos[2] - at[2]).abs() < 0.95 && front < -0.40, dist, front))
    }

    fn is_unaware(npc: &Handle) -> bool {
        if npc.is_null()
            || !r::b(npc, "IsAttached", &[])
            || r::b(npc, "IsDead", &[])
            || r::b(npc, "IsRagdolling", &[])
            || r::b(npc, "IsInCombat", &[])
            || !r::b(npc, "IsActive", &[])
        {
            return false;
        }
        let relaxed = r::ev("gamedataNPCHighLevelState", "Relaxed");
        if relaxed >= 0.0
            && rt::num(npc, "GetHighLevelStateFromBlackboard", &[])
                .is_some_and(|st| (st - relaxed).abs() > 0.5)
        {
            return false;
        }
        true
    }

    pub fn update(
        &mut self,
        player: &Handle,
        weapon_eid: u64,
        player_pos: [f32; 3],
        is_knife: bool,
        npcs: &[(u64, WeakHandle)],
        now: f64,
    ) {
        if !is_knife {
            self.close();
            return;
        }
        if let Some(ref wh) = self.target {
            if now >= self.expires {
                self.close();
                return;
            }
            let npc = wh.lock();
            let keep = Self::is_unaware(&npc)
                && Self::behind(player_pos, &npc)
                    .is_some_and(|(_, dist, front)| dist < APPROACH_FAR && front < 0.18);
            if !keep {
                self.close();
            } else if now >= self.renew_at {
                self.renew_at = now + 0.10;
                if !self.owned_overwrite {
                    self.apply_detection_overwrite(player, &npc);
                }
                if weapon_eid != 0 {
                    super::combat_guards::reserve_knife_contact(
                        weapon_eid,
                        (self.expires - now).min(0.30),
                        self.target_eid,
                    );
                }
            }
            return;
        }
        if now < self.next_scan {
            return;
        }
        self.next_scan = now + 0.10;
        if let Ok(vel) = crate::mechanics::belt::m::<[f32; 4]>(player, "GetVelocity", &[]) {
            if vel[0] * vel[0] + vel[1] * vel[1] > 2.5 * 2.5 {
                return;
            }
        }
        // Clear spent target once player backs away >= 2.0 m.
        if self.spent_eid != 0 {
            let still_close = npcs.iter().any(|(eid, wh)| {
                *eid == self.spent_eid
                    && Self::behind(player_pos, &wh.lock()).is_some_and(|(_, d, _)| d < APPROACH_FAR)
            });
            if !still_close {
                self.spent_eid = 0;
            } else {
                return;
            }
        }
        let mut best: Option<(u64, WeakHandle, f32)> = None;
        for (eid, wh) in npcs {
            let npc = wh.lock();
            if !Self::is_unaware(&npc) || r::b(&npc, "IsBoss", &[]) {
                continue;
            }
            if let Some((true, dist, _)) = Self::behind(player_pos, &npc) {
                if dist <= APPROACH_NEAR && best.as_ref().is_none_or(|b| dist < b.2) {
                    best = Some((*eid, WeakHandle::from_handle(&npc), dist));
                }
            }
        }
        if let Some((eid, wh, _)) = best {
            let npc = wh.lock();
            self.target_eid = eid;
            self.target = Some(wh);
            self.spent_eid = eid;
            self.expires = now + APPROACH_TIME;
            self.renew_at = now + 0.10;
            self.apply_detection_overwrite(player, &npc);
            if weapon_eid != 0 {
                super::combat_guards::reserve_knife_contact(weapon_eid, 0.30, eid);
            }
            KNIFE_WATCH_EID.store(eid, Relaxed);
            KNIFE_WATCH_EXPIRES_BITS.store(self.expires.to_bits(), Relaxed);
        }
    }
}

// ------------------------------------------------------------------ Free-Hand Grab (`body_lean.lua:304-433`)

const REACH_PARTS: [(&str, i32, f32); 8] = [
    ("Head", 4, 0.155),
    ("Chest", 5, 0.175),
    ("LeftArm", 0, 0.105),
    ("RightArm", 1, 0.105),
    ("LeftForeArm", 0, 0.10),
    ("RightForeArm", 1, 0.10),
    ("LeftHand", 0, 0.09),
    ("RightHand", 1, 0.09),
];

struct FreeGrab {
    npc: WeakHandle,
    eid: u64,
    hand: usize,
    part: i32,
    origin: [f32; 3],
    cur: [f32; 3],
    last_at: f64,
    cue_at: f64,
    mouth: bool,
    fitted: bool,
    fit_at: f64,
}

// ------------------------------------------------------------------ Per-NPC Pelvis & Steps State

struct Demand {
    eid: u64,
    part_is_head: bool,
    rest_local: [f32; 3],
    want_local: [f32; 3],
    resting_local: Option<[f32; 3]>,
    scale: f32,
    lever: f32,
    hips_share: f32,
    wall_pose: bool,
    haptic_at: f64,
}

struct PelvisTrack {
    npc: WeakHandle,
    cur: [f32; 3],
    at: f64,
    since: f64,
    lowered: f32,
    ready: bool,
    off: bool,
}

struct SupportTrack {
    npc: WeakHandle,
    p: [f32; 3],
    steps: BodySteps,
    moved: [f32; 3],
    asked_at: Option<f64>,
    asked_from: [f32; 3],
    last_travel_at: f64,
    no_travel: bool,
    held: bool,
    may_lift: bool,
    leaving_at: Option<f64>,
    scale: f32,
}

#[derive(Clone, Copy, Default)]
pub struct LeanSubPerf {
    pub init_ns: u32,
    pub support_ns: u32,
    pub pelvis_ns: u32,
    pub leaving_ns: u32,
}

#[derive(Default)]
pub struct BodyLeanState {
    demands: [Option<Demand>; 2],
    pelvis: HashMap<u64, PelvisTrack>,
    support: HashMap<u64, SupportTrack>,
    free: Option<FreeGrab>,
    free_ready: Option<usize>,
    free_until: f64,
    free_next_try: f64,
    pub knife_watch: KnifeWatch,
    pub pelvis_active_count: u32,
    pub steps_taken_total: u32,
    pub last_sub_perf: LeanSubPerf,
}

impl BodyLeanState {
    fn support_at(&self, eid: u64, frame: Frame) -> [f32; 3] {
        let Some(s) = self.support.get(&eid) else {
            return [0.0; 3];
        };
        let c = s.steps.center();
        let at = frame.rot_local([c[0], c[1], 0.0]);
        [at[0], at[1], s.steps.lift]
    }

    fn drop_pelvis(&mut self, eid: u64) {
        if let Some(hips) = self.pelvis.remove(&eid) {
            if !hips.off {
                let npc = hips.npc.lock();
                if !npc.is_null() {
                    let z = [0.0f32; 4];
                    let _ = cvr_rig::vrik::body_pose::set_body_pose(
                        &npc,
                        z,
                        z,
                        z,
                        &|| crate::npc_grip_natives::root_object(&npc),
                    );
                }
            }
        }
    }

    fn follow(&mut self, eid: u64, frame: Frame) {
        let Some(s) = self.support.get_mut(&eid) else { return };
        let mut mv = [frame.p[0] - s.p[0], frame.p[1] - s.p[1], 0.0];
        s.p = frame.p;
        let far = len3(mv);
        if far < 1e-5 {
            return;
        }
        if far > JUMP {
            s.steps = BodySteps::new(s.steps.at);
            return;
        }
        if s.leaving_at.is_some() {
            let c = s.steps.center();
            let away = c[0].hypot(c[1]);
            if away < 1e-4 {
                return;
            }
            let back = ((mv[0] * c[0] + mv[1] * c[1]) / away).clamp(0.0, away);
            mv = [c[0] * back / away, c[1] * back / away, 0.0];
        } else if !s.held {
            return;
        }
        s.moved = v3_add(s.moved, mv);
        s.steps.shift([mv[0], mv[1]]);
        let shift = frame.rot_local(mv);
        if let Some(hips) = self.pelvis.get_mut(&eid) {
            if hips.ready {
                hips.cur = sub3(hips.cur, shift);
            }
        }
        for d in self.demands.iter_mut().flatten() {
            if d.eid == eid {
                d.want_local = sub3(d.want_local, shift);
            }
        }
    }

    fn tick_support(
        &mut self,
        eid: u64,
        frame: Frame,
        want_local: [f32; 3],
        up: Option<f32>,
        now: f64,
    ) {
        let right3 = frame.rot_world([1.0, 0.0, 0.0]);
        let ahead3 = frame.rot_world([0.0, 1.0, 0.0]);
        let aim3 = frame.rot_world([want_local[0], want_local[1], 0.0]);
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");

        let mut clear_closure = |from: [f32; 2], to: [f32; 2]| -> bool {
            if sq.is_null() {
                return true;
            }
            let dx = to[0] - from[0];
            let dy = to[1] - from[1];
            let n = dx.hypot(dy);
            if n < 1e-4 {
                return false;
            }
            let far = (n + 0.24) / n;
            let mut tr = TraceHit::default();
            for h in [0.40f32, 1.05] {
                let a = [frame.p[0] + from[0], frame.p[1] + from[1], frame.p[2] + h];
                let b = [a[0] + dx * far, a[1] + dy * far, a[2]];
                if raycast_group(&sq, a, b, "Static", false, false, &mut tr) {
                    return false;
                }
            }
            let foot = [frame.p[0] + to[0], frame.p[1] + to[1], frame.p[2]];
            if raycast_group(
                &sq,
                [foot[0], foot[1], foot[2] + 0.45],
                [foot[0], foot[1], foot[2] - 0.35],
                "Static",
                false,
                false,
                &mut tr,
            ) {
                (tr.pos[2] - frame.p[2]).abs() <= 0.12
            } else {
                false
            }
        };

        let mut landed_hard = false;
        let mut npc_handle = Handle::null();
        let mut travel_to: Option<[f32; 3]> = None;

        if let Some(s) = self.support.get_mut(&eid) {
            let before_taken = s.steps.taken;
            s.steps.update(
                now,
                [aim3[0], aim3[1]],
                up,
                [right3[0], right3[1]],
                [ahead3[0], ahead3[1]],
                Some(&mut clear_closure),
            );
            if s.steps.taken > before_taken {
                self.steps_taken_total += s.steps.taken - before_taken;
            }
            if let Some(h) = s.steps.landed {
                play_haptic(3, 0.30, 40.0);
                if h >= LAND_HEIGHT {
                    landed_hard = true;
                    npc_handle = s.npc.lock();
                }
            }
            // Micro-travel (`<= 2 cm` per step) to bring game entity root under stepped display body.
            if !s.no_travel {
                let c = s.steps.center();
                let away = c[0].hypot(c[1]);
                if away >= TRAVEL_FROM {
                    if s.asked_at.is_none() {
                        s.asked_at = Some(now);
                        s.asked_from = s.moved;
                    }
                    if let Some(t0) = s.asked_at {
                        if (now - t0) > TRAVEL_WAIT && len3(sub3(s.moved, s.asked_from)) < 0.015 {
                            s.no_travel = true;
                        } else if (now - s.last_travel_at) >= 0.10 {
                            s.last_travel_at = now;
                            let step = away.min(TRAVEL_STEP);
                            travel_to = Some([
                                frame.p[0] + c[0] * step / away,
                                frame.p[1] + c[1] * step / away,
                                frame.p[2],
                            ]);
                            npc_handle = s.npc.lock();
                        }
                    }
                } else {
                    s.asked_at = None;
                }
            }
        }
        if let Some(to) = travel_to {
            if !npc_handle.is_null() {
                let yaw = crate::mechanics::belt::m::<f32>(&npc_handle, "GetWorldYaw", &[]).unwrap_or(0.0);
                let _ = move_impaled_living(&npc_handle, to, yaw);
            }
        }
        if landed_hard && !npc_handle.is_null() && !r::b(&npc_handle, "IsDead", &[]) {
            if let Ok(fwd) = crate::mechanics::belt::m::<[f32; 4]>(&npc_handle, "GetWorldForward", &[]) {
                let _ = super::posture::trigger_stumble(&npc_handle, [-fwd[0], -fwd[1], 0.0]);
            }
        }
    }

    fn drive_pelvis(
        &mut self,
        eid: u64,
        npc: &Handle,
        goal: [f32; 3],
        scale: f32,
        now: f64,
        frame: Frame,
    ) -> ([f32; 3], f32) {
        let may_lift = self.support.get(&eid).is_some_and(|s| s.may_lift);
        if !self.pelvis.contains_key(&eid) {
            if len3(goal) < HIPS_START && !may_lift {
                return ([0.0; 3], 0.0);
            }
            self.pelvis.insert(
                eid,
                PelvisTrack {
                    npc: WeakHandle::from_handle(npc),
                    cur: [0.0; 3],
                    at: now,
                    since: now,
                    lowered: 0.0,
                    ready: false,
                    off: false,
                },
            );
            self.pelvis_active_count += 1;
        }
        let s_info = self.support.get(&eid).map(|s| {
            let f0 = frame.rot_local([s.steps.feet[0][0], s.steps.feet[0][1], 0.0]);
            let f1 = frame.rot_local([s.steps.feet[1][0], s.steps.feet[1][1], 0.0]);
            (
                s.steps.speed,
                s.steps.lift,
                s.steps.hang,
                [f0[0], f0[1], s.steps.feet[0][2] + s.steps.lift],
                [f1[0], f1[1], s.steps.feet[1][2] + s.steps.lift],
            )
        });
        let Some(hips) = self.pelvis.get_mut(&eid) else {
            return ([0.0; 3], 0.0);
        };
        if hips.off {
            return ([0.0; 3], 0.0);
        }
        let dt = ((now - hips.at) as f32).clamp(0.0, 0.10);
        hips.at = now;
        if hips.ready {
            let step = sub3(goal, hips.cur);
            let far = len3(step);
            if far > 1e-6 {
                let speed = PART_HIPS.speed * (0.5 + 0.5 * scale)
                    + s_info.map_or(0.0, |si| 0.7 + si.0 * 1.5);
                let mv = (far * (1.0 - (-dt / TAU).exp())).min(speed * dt);
                hips.cur = v3_add(hips.cur, v3_mul(step, mv / far));
            }
        }
        let (hips4, left4, right4) = if let Some((_, lift, hang, lf, rf)) = s_info {
            hips.cur[2] = hips.cur[2].min(lift);
            (
                [hips.cur[0], hips.cur[1], hips.cur[2], 1.0 + hang],
                [lf[0], lf[1], lf[2], 0.0],
                [rf[0], rf[1], rf[2], 0.0],
            )
        } else {
            ([hips.cur[0], hips.cur[1], hips.cur[2], 1.0], [0.0; 4], [0.0; 4])
        };

        let out = cvr_rig::vrik::body_pose::set_body_pose(
            npc,
            hips4,
            left4,
            right4,
            &|| crate::npc_grip_natives::root_object(npc),
        );
        let status = out[3].round() as i32;
        if status == -1 || status == -3 || status <= -6 {
            hips.off = true;
            self.support.remove(&eid);
            return ([0.0; 3], 0.0);
        }
        if status < 2 {
            hips.ready = false;
            hips.cur = [0.0; 3];
            hips.lowered = 0.0;
            return ([0.0; 3], 0.0);
        }
        hips.ready = true;
        hips.lowered = out[1].clamp(0.0, 0.5);
        (hips.cur, hips.lowered)
    }

    /// Tick living pierced / wall-pinned NPC hips, knees, steps, lift & post-release return home.
    pub fn tick_pierced(
        &mut self,
        snaps: &[Option<PierceLeanSnapshot>; 2],
        wall_mgr: &super::wall_struggle::WallStruggleManager,
        now: f64,
        profile: bool,
    ) {
        let mut sub_perf = LeanSubPerf::default();
        let t_init = profile.then(std::time::Instant::now);
        let mut active_eids: [u64; 2] = [0, 0];
        let dual_same_npc = snaps[0]
            .as_ref()
            .zip(snaps[1].as_ref())
            .is_some_and(|(a, b)| a.npc_eid != 0 && a.npc_eid == b.npc_eid && !a.dead);

        for side in 0..2 {
            let Some(ref sp) = snaps[side] else {
                self.stop_side(side, false, now);
                continue;
            };
            if sp.dead || sp.npc.is_null() || sp.npc_eid == 0 {
                self.stop_side(side, sp.dead, now);
                continue;
            }
            let part_is_head = sp.zone == "Head" || sp.zone == "Neck";
            let is_chest_or_hips = sp.zone == "Chest" || sp.zone == "Abdomen" || sp.zone == "Hips";
            if !part_is_head && !is_chest_or_hips {
                self.stop_side(side, false, now);
                continue;
            }
            let Some(frame) = npc_frame(&sp.npc) else { continue };
            active_eids[side] = sp.npc_eid;

            if self.demands[side].as_ref().is_some_and(|d| d.eid != sp.npc_eid) {
                self.stop_side(side, false, now);
            }
            let mut cached_slots: Option<Handle> = None;
            if self.demands[side].is_none() {
                let scale = npc_weight_scale(&sp.npc, sp.boss);
                let rest = frame.to_local(sp.wound_world);
                let mut lever = 1.0f32;
                let mut hips_share = HIPS_CHEST;
                if !part_is_head {
                    let slots = cached_slots.get_or_insert_with(|| r::o(&sp.npc, "GetSlotComponent", &[]));
                    if let (Some(h), Some(c)) = (
                        bone_local_slots(slots, frame, "Hips"),
                        bone_local_slots(slots, frame, "Chest"),
                    ) {
                        if c[2] - h[2] > 0.10 {
                            let ht = (rest[2] - h[2]) / (c[2] - h[2]);
                            lever = ht.clamp(0.45, 1.15);
                            hips_share = HIPS_BELLY + (HIPS_CHEST - HIPS_BELLY) * ht.clamp(0.0, 1.0);
                        }
                    }
                }
                self.demands[side] = Some(Demand {
                    eid: sp.npc_eid,
                    part_is_head,
                    rest_local: rest,
                    want_local: [0.0; 3],
                    resting_local: None,
                    scale,
                    lever,
                    hips_share,
                    wall_pose: false,
                    haptic_at: now,
                });
            }
            let scale = self.demands[side].as_ref().unwrap().scale;
            if scale <= 0.0 {
                continue;
            }

            // Initialize standing footwork tracker if NPC is standing upright.
            if !self.support.contains_key(&sp.npc_eid)
                && !self.pelvis.get(&sp.npc_eid).is_some_and(|p| p.off)
            {
                let slots = cached_slots.get_or_insert_with(|| r::o(&sp.npc, "GetSlotComponent", &[]));
                if let (Some(h), Some(hd)) = (
                    bone_local_slots(slots, frame, "Hips"),
                    bone_local_slots(slots, frame, "Head"),
                ) {
                    if h[2] >= STAND_HIPS && hd[2] >= STAND_HEAD {
                        self.support.insert(
                            sp.npc_eid,
                            SupportTrack {
                                npc: WeakHandle::from_handle(&sp.npc),
                                p: frame.p,
                                steps: BodySteps::new(now),
                                moved: [0.0; 3],
                                asked_at: None,
                                asked_from: [0.0; 3],
                                last_travel_at: -10.0,
                                no_travel: false,
                                held: true,
                                may_lift: false,
                                leaving_at: None,
                                scale,
                            },
                        );
                    }
                }
            }
            if let Some(s) = self.support.get_mut(&sp.npc_eid) {
                s.leaving_at = None;
                s.steps.home = false;
                s.held = !sp.wall_pinned;
                s.may_lift = (dual_same_npc || sp.two_handed) && scale >= 1.0 && !sp.wall_pinned;
            }
            self.follow(sp.npc_eid, frame);

            if let Some(ref mut d) = self.demands[side] {
                if !sp.wall_pinned {
                    let gap = sub3(v3_add(sp.entry_world, sp.pull_world), frame.to_world(d.rest_local));
                    let ax = norm3(sp.axis_world);
                    let along = dot3(gap, ax);
                    let across = sub3(gap, v3_mul(ax, along));
                    let push = if along > 0.0 && sp.guard > 0.0 && sp.depth >= sp.guard - GUARD_NEAR {
                        (along - GUARD_SLACK).max(along.min(GUARD_SLACK) * FRICTION)
                    } else {
                        (along * FRICTION).clamp(-MAX_DRAG_PULL, MAX_DRAG_PUSH)
                    };
                    d.want_local = frame.rot_local(v3_add(across, v3_mul(ax, push)));
                    d.wall_pose = false;
                } else if let Some(strain) = wall_mgr.active_strain_for(sp.npc_eid) {
                    d.wall_pose = true;
                    let resting = *d.resting_local.get_or_insert(d.want_local);
                    d.want_local = v3_add(
                        [resting[0] * 0.35, resting[1] * 0.35, (resting[2] * 0.25).min(0.0)],
                        strain,
                    );
                }
            }
        }
        if let Some(t) = t_init {
            sub_perf.init_ns = t.elapsed().as_nanos().min(u32::MAX as u128) as u32;
        }

        // Apply combined hips + knee + step solver once per unique living pierced NPC.
        let mut processed = [0u64; 2];
        let mut proc_n = 0usize;
        for side in 0..2 {
            let eid = active_eids[side];
            if eid == 0 || processed[..proc_n].contains(&eid) {
                continue;
            }
            processed[proc_n] = eid;
            proc_n += 1;
            let Some(ref sp) = snaps[side] else { continue };
            let Some(frame) = npc_frame(&sp.npc) else { continue };

            let mut want_head = [0.0f32; 3];
            let mut want_chest = [0.0f32; 3];
            let mut n_head = 0u32;
            let mut n_chest = 0u32;
            let mut share_sum = 0.0f32;
            let mut scale = 1.0f32;
            let mut fixed = false;
            for d in self.demands.iter().flatten() {
                if d.eid == eid {
                    fixed |= d.wall_pose;
                    if d.part_is_head {
                        want_head = v3_add(want_head, d.want_local);
                        n_head += 1;
                    } else {
                        want_chest = v3_add(want_chest, d.want_local);
                        n_chest += 1;
                        share_sum += d.hips_share;
                    }
                    scale = scale.min(d.scale);
                }
            }
            if n_head > 1 {
                want_head = v3_mul(want_head, 1.0 / n_head as f32);
            }
            if n_chest > 1 {
                want_chest = v3_mul(want_chest, 1.0 / n_chest as f32);
            }

            if self.support.contains_key(&eid) {
                let mut c = self.support_at(eid, frame);
                let hips_ready = self.pelvis.get(&eid).is_some_and(|p| p.ready);
                if fixed {
                    if let Some(s) = self.support.get_mut(&eid) {
                        s.no_travel = true;
                        s.steps.at = now;
                    }
                } else if hips_ready {
                    let mut aim = if n_chest > 0 { want_chest } else { c };
                    if n_head > 0 {
                        let away = (want_head[0] - c[0]).hypot(want_head[1] - c[1]);
                        let part = if away > SPILL { (away - SPILL) * SPILL_SHARE / away } else { 0.0 };
                        aim = v3_add(aim, [(want_head[0] - c[0]) * part, (want_head[1] - c[1]) * part, 0.0]);
                    }
                    let may_lift = self.support.get(&eid).is_some_and(|s| s.may_lift);
                    let up = (may_lift && n_chest > 0).then_some(want_chest[2]);
                    let ts = profile.then(std::time::Instant::now);
                    self.tick_support(eid, frame, aim, up, now);
                    if let Some(t) = ts {
                        sub_perf.support_ns = sub_perf.support_ns.saturating_add(t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
                    }
                    c = self.support_at(eid, frame);
                } else if let Some(s) = self.support.get_mut(&eid) {
                    s.steps.at = now;
                }
                if n_head > 0 {
                    want_head = sub3(want_head, c);
                }
                if n_chest > 0 {
                    want_chest = sub3(want_chest, c);
                }
            }

            let base = self.support_at(eid, frame);
            let share = if n_chest > 0 {
                share_sum / n_chest as f32
            } else {
                HIPS_CHEST
            };
            let pull = want_head[0].hypot(want_head[1]);
            let spill = if pull > SPILL {
                let part = (pull - SPILL) * SPILL_SHARE / pull;
                [want_head[0] * part, want_head[1] * part, 0.0]
            } else {
                [0.0; 3]
            };
            let body = v3_add(want_chest, spill);
            let flat = body[0].hypot(body[1]);
            let belly = ((share - HIPS_CHEST) / (HIPS_BELLY - HIPS_CHEST)).clamp(0.0, 1.0);
            let kept = if flat > 1e-5 {
                (flat - HIPS_FREE * (1.0 - belly)).max(0.0) * share / flat
            } else {
                0.0
            };
            let mut sink = (want_chest[2].min(want_head[2]) + KNEES_FREE).min(0.0) * KNEES_SHARE;
            if let Some(s) = self.support.get(&eid) {
                sink = sink.min(-s.steps.dip);
            }
            let hips_goal = v3_add(base, soften([body[0] * kept, body[1] * kept, sink], PART_HIPS, scale, 0.0, 0.0));
            let tp = profile.then(std::time::Instant::now);
            let (hips_cur, lowered) = self.drive_pelvis(eid, &sp.npc, hips_goal, scale, now, frame);
            if let Some(t) = tp {
                sub_perf.pelvis_ns = sub_perf.pelvis_ns.saturating_add(t.elapsed().as_nanos().min(u32::MAX as u128) as u32);
            }

            // Weight haptic when lifting an enemy off the ground.
            if let Some(s) = self.support.get(&eid) {
                if !fixed && s.steps.lift > 0.02 {
                    if let Some(ref mut d) = self.demands[side] {
                        if (now - d.haptic_at) >= 0.08 {
                            d.haptic_at = now;
                            let w = (0.14 + s.steps.lift * 0.30).clamp(0.10, 0.32);
                            play_haptic(if side == 0 { 1 } else { 2 }, w, 18.0);
                        }
                    }
                }
            }
            let moving = hips_cur[0].hypot(hips_cur[1]) > 0.002 || lowered > 0.002;
            let still = self.support.get(&eid).is_none_or(|s| s.steps.still());
            let should_drop = self
                .pelvis
                .get(&eid)
                .is_some_and(|p| !p.off && !moving && flat < HIPS_START && sink == 0.0 && (now - p.since) > 1.0 && still);
            if should_drop {
                self.drop_pelvis(eid);
            }
        }

        // Update released NPCs stepping smoothly back home / finishing free-fall dip (`body_lean.lua:911-927`).
        let tl = profile.then(std::time::Instant::now);
        let leaving_keys: Vec<u64> = self
            .support
            .iter()
            .filter_map(|(&k, s)| s.leaving_at.map(|_| k))
            .collect();
        for key in leaving_keys {
            let Some(s_npc) = self.support.get(&key).map(|s| (s.npc.lock(), s.leaving_at.unwrap_or(now), s.scale)) else {
                continue;
            };
            let (npc, left_at, scale) = s_npc;
            let gone = npc.is_null() || !r::b(&npc, "IsAttached", &[]) || r::b(&npc, "IsDead", &[]) || r::b(&npc, "IsRagdolling", &[]);
            let frame = (!gone).then(|| npc_frame(&npc)).flatten();
            let done = frame.is_none()
                || self.support.get(&key).is_none_or(|s| s.steps.still())
                || (now - left_at) > HOME_TIME;
            if done {
                self.support.remove(&key);
                self.drop_pelvis(key);
            } else if let Some(fr) = frame {
                self.follow(key, fr);
                self.tick_support(key, fr, [0.0; 3], None, now);
                let dip = self.support.get(&key).map_or(0.0, |s| s.steps.dip);
                let goal = v3_add(self.support_at(key, fr), [0.0, 0.0, -dip]);
                let _ = self.drive_pelvis(key, &npc, goal, scale, now, fr);
            }
        }
        if let Some(t) = tl {
            sub_perf.leaving_ns = t.elapsed().as_nanos().min(u32::MAX as u128) as u32;
        }
        self.last_sub_perf = sub_perf;
    }

    fn stop_side(&mut self, side: usize, dead: bool, now: f64) {
        let Some(d) = self.demands[side].take() else { return };
        if self.demands[1 - side].as_ref().is_some_and(|o| o.eid == d.eid) {
            return;
        }
        let keep_returning = !dead
            && self.pelvis.get(&d.eid).is_some_and(|p| !p.off)
            && self.support.get(&d.eid).is_some_and(|s| !s.steps.still());
        if keep_returning {
            if let Some(s) = self.support.get_mut(&d.eid) {
                s.leaving_at = Some(now);
                s.held = false;
                s.may_lift = false;
                s.steps.home = true;
                s.scale = d.scale;
            }
            return;
        }
        self.support.remove(&d.eid);
        self.drop_pelvis(d.eid);
    }

    /// Exact `body_lean.lua:351-433`: grab a living NPC with your free non-weapon hand + stealth mouth/jaw cover!
    #[allow(clippy::too_many_arguments)]
    pub fn tick_free_hand(
        &mut self,
        hand: usize,
        grip_amount: f32,
        snap: &HandWorldSnapshot,
        allowed: bool,
        npcs: &[(u64, WeakHandle)],
        now: f64,
    ) -> bool {
        let palm = (snap.valid && snap.hand_valid[hand]).then_some(snap.hand_world_pos[hand]);
        let wrong_hand = self.free.as_ref().is_some_and(|h| h.hand != hand);
        if !allowed || palm.is_none() || wrong_hand {
            self.release_free(false);
            return false;
        }
        let palm = palm.unwrap();
        if grip_amount < 0.36 {
            self.release_free(false);
            self.free_ready = Some(hand);
            return false;
        }
        if self.free_ready == Some(hand) && grip_amount >= 0.62 {
            self.free_ready = None;
            self.free_until = now + 0.70;
            self.free_next_try = 0.0;
        }
        if self.free.is_none() && now > self.free_until {
            return false;
        }
        // Never steal a grip owned by pierce.rs or PhysHands!
        if self.free.is_none() && cvr_rig::vrik::npc_grip::side_active(hand as i32) {
            return false;
        }

        if self.free.is_none() {
            if now < self.free_next_try {
                return false;
            }
            self.free_next_try = now + 0.04;
            let mut best_ratio = 1.0f32;
            let mut picked: Option<FreeGrab> = None;
            for (eid, wh) in npcs {
                let npc = wh.lock();
                if npc.is_null()
                    || !r::b(&npc, "IsAttached", &[])
                    || r::b(&npc, "IsDead", &[])
                    || r::b(&npc, "IsRagdolling", &[])
                    || r::b(&npc, "IsBoss", &[])
                    || !r::b(&npc, "IsActive", &[])
                {
                    continue;
                }
                let Some(frame) = npc_frame(&npc) else { continue };
                let p = frame.to_local(palm);
                for &(bname, part_id, radius) in &REACH_PARTS {
                    if let Some(bone) = bone_local(&npc, frame, bname) {
                        let mut ratio = len3(sub3(p, bone)) / radius;
                        if part_id == 4 && self.knife_watch.owns(*eid, now) && is_mouth_zone(p, bone) {
                            ratio *= 0.25;
                        }
                        if ratio < best_ratio {
                            best_ratio = ratio;
                            picked = Some(FreeGrab {
                                npc: WeakHandle::from_handle(&npc),
                                eid: *eid,
                                hand,
                                part: part_id,
                                origin: p,
                                cur: [0.0; 3],
                                last_at: now,
                                cue_at: 0.0,
                                mouth: false,
                                fitted: false,
                                fit_at: 0.0,
                            });
                        }
                    }
                }
            }
            let Some(cand) = picked else { return false };
            self.free = Some(cand);
        }

        let Some(ref mut h) = self.free else { return false };
        let npc = h.npc.lock();
        let live = !npc.is_null()
            && r::b(&npc, "IsAttached", &[])
            && !r::b(&npc, "IsDead", &[])
            && !r::b(&npc, "IsRagdolling", &[])
            && r::b(&npc, "IsActive", &[]);
        let frame = live.then(|| npc_frame(&npc)).flatten();
        let Some(frame) = frame else {
            self.release_free(false);
            return false;
        };
        let point = frame.to_local(palm);
        if len3(sub3(point, h.origin)) > 0.50 {
            self.release_free(false);
            return false;
        }
        let delta = sub3(point, h.origin);
        let limits = match h.part {
            4 => Some(PART_HEAD),
            5 => Some(PART_CHEST),
            _ => None,
        };
        let goal_delta = limits.map_or(delta, |lim| soften(delta, lim, 1.0, 0.0, 0.0));
        let dt = ((now - h.last_at) as f32).clamp(0.0, 0.05);
        h.last_at = now;
        let change = sub3(goal_delta, h.cur);
        let ch_len = len3(change);
        let pace = limits.map_or(1.8, |l| l.speed);
        let step_k = (1.0 - (-dt / 0.045).exp()).min(dt * pace / ch_len.max(0.0001));
        h.cur = v3_add(h.cur, v3_mul(change, step_k));
        let force = len3(sub3(delta, goal_delta));
        if force > 0.045 && now >= h.cue_at {
            h.cue_at = now + 0.25;
            play_haptic(if hand == 0 { 1 } else { 2 }, (0.14 + force).clamp(0.18, 0.40), 32.0);
        }
        let goal = v3_add(h.origin, h.cur);
        if len3(sub3(point, goal)) > 0.20 {
            self.release_free(false);
            return false;
        }
        let target4 = [goal[0], goal[1], goal[2], 1.0];
        let id_q = [0.0f32, 0.0, 0.0, 1.0];
        let miss = cvr_rig::vrik::npc_grip::grip(
            &npc,
            hand as i32,
            h.part,
            &target4,
            &id_q,
            &|| crate::npc_grip_natives::root_object(&npc),
        );
        if miss < 0.0 || miss > 0.16 {
            self.release_free(false);
            return false;
        }
        // Stealth mouth cover cue & jaw finger capsule wrap (`body_lean.lua:409-426`).
        if h.part == 4 {
            let face = self
                .knife_watch
                .owns(h.eid, now)
                .then(|| bone_local(&npc, frame, "Head"))
                .flatten();
            let mouth = face.is_some_and(|f| is_mouth_zone(point, f));
            if mouth && !h.mouth {
                play_haptic(if hand == 0 { 1 } else { 2 }, 0.24, 32.0);
            }
            if mouth && (!h.mouth || now >= h.fit_at) {
                // Exact 1:1 `body_lean.lua:214-223` + `init.lua:6600-6616`: transform head into hand-bone space
                // and fit a FLAT (style=4) jaw capsule (`half=0.035`, `radius=0.088`).
                if let Some(f_local) = face {
                    let head_world = frame.to_world(f_local);
                    let mut bpos = [0.0f32; 3];
                    let mut brot = [0.0f32, 0.0, 0.0, 1.0];
                    let mut byaw = 0.0f32;
                    let ok_frame = unsafe { cvr_rig::vrik::body_frame_read(&mut bpos, &mut brot, &mut byaw) };
                    if ok_frame {
                        if let (Some(bq), Some((hand_m_p, hand_m_q_raw))) = (
                            qnorm(brot),
                            cvr_rig::vrik::fk_bone_model_pose(23 + hand),
                        ) {
                            if let Some(hq) = qnorm(hand_m_q_raw) {
                                let head_m = qrot(qinv(bq), sub3(head_world, bpos));
                                let center = qrot(qinv(hq), sub3(head_m, hand_m_p));
                                if len3(center) <= 0.32 {
                                    let axis_raw = qrot(qinv(hq), [0.0, 0.0, 1.0]);
                                    let an = len3(axis_raw);
                                    if an > 1e-4 {
                                        let a = [axis_raw[0] / an, axis_raw[1] / an, axis_raw[2] / an];
                                        let q_cap = if a[2] > 0.9999 {
                                            [0.0, 0.0, 0.0, 1.0]
                                        } else if a[2] < -0.9999 {
                                            [1.0, 0.0, 0.0, 0.0]
                                        } else {
                                            qnorm([-a[1], a[0], 0.0, 1.0 + a[2]]).unwrap_or([0.0, 0.0, 0.0, 1.0])
                                        };
                                        if cvr_rig::vrik::grasp::grasp_person_gap(
                                            hand,
                                            4,
                                            Some(&center),
                                            Some(&q_cap),
                                            0.035,
                                            0.088,
                                            -1.0,
                                        )
                                        .is_some()
                                        {
                                            h.fitted = true;
                                        }
                                        h.fit_at = now + 0.10;
                                    }
                                }
                            }
                        }
                    }
                }
            } else if h.fitted && !mouth {
                let _ = cvr_rig::vrik::grasp::grasp_person(hand, 0, None, None, 0.0, 0.0);
                h.fitted = false;
            }
            h.mouth = mouth;
        }
        true
    }

    pub fn release_free(&mut self, port_owns: bool) {
        self.free_ready = None;
        self.free_until = 0.0;
        let Some(h) = self.free.take() else { return };
        if !port_owns {
            let npc = h.npc.lock();
            if !npc.is_null() {
                let zero = [0.0f32; 4];
                let id = [0.0f32, 0.0, 0.0, 1.0];
                let _ = cvr_rig::vrik::npc_grip::grip(&npc, h.hand as i32, h.part, &zero, &id, &|| 0);
            }
            if h.fitted {
                let _ = cvr_rig::vrik::grasp::grasp_person(h.hand, 0, None, None, 0.0, 0.0);
            }
        }
    }

    pub fn reset(&mut self) {
        self.release_free(false);
        self.knife_watch.close();
        self.demands = [None, None];
        self.support.clear();
        let keys: Vec<u64> = self.pelvis.keys().copied().collect();
        for k in keys {
            self.drop_pelvis(k);
        }
        cvr_rig::vrik::body_pose::clear_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soften_respects_asymmetric_front_back_and_down_limits() {
        let f = soften([0.0, 1.0, 0.0], PART_CHEST, 1.0, 0.0, 0.0);
        let b = soften([0.0, -1.0, 0.0], PART_CHEST, 1.0, 0.0, 0.0);
        assert!(f[1] > 0.24 && f[1] < PART_CHEST.front);
        assert!(b[1] < -0.12 && b[1] > -PART_CHEST.back);
        let d = soften([0.0, 0.0, -0.50], PART_HIPS, 1.0, 0.0, 0.0);
        assert!((d[2] + PART_HIPS.down).abs() < 1e-5);
    }

    #[test]
    fn mouth_zone_detects_jaw_in_front_of_head() {
        assert!(is_mouth_zone([0.0, 0.095, -0.040], [0.0, 0.0, 0.0]));
        assert!(!is_mouth_zone([0.0, -0.05, 0.0], [0.0, 0.0, 0.0]));
        assert!(!is_mouth_zone([0.30, 0.095, -0.040], [0.0, 0.0, 0.0]));
    }
}
