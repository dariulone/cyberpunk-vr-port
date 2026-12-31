//! 1:1 native Rust port of Blade Protocol VR 0.9.33 (`surface_stab.lua` + `world_surface.lua` `Surface.STAB`):
//! Direct katana / knife stabbing into world surfaces (walls, wood, plaster, brick, glass, metal, vehicles, tables):
//! - Uses the exact 15-material `Surface.STAB` depth/burst/decal/cue table (verified CP2077 2.51 `.effect` paths).
//! - Drives the native `BladeConstraint::Penetration` rail in `cvr-rig/src/vrik/blade_pose.rs` (zero-jump 2-step shift init,
//!   wrist-flex tip correction `FIX = 0.3 / MAX_FIX = 0.15 m`, sliding & tension haptics).
//! - Tracks moving entities (`frameOf(entity)`) so blades stabbed into cars/doors follow them seamlessly and release on jumps `> 0.5 m`.
//! - Supports leaving the blade embedded in the surface (`KEEP = 0.018 m`) with `0.25 s` / `4 misses` / `25 m` support monitoring.

use super::balance::{qinv, qnorm, Pose, Q_ID};
use super::{
    classify_material, dot3, len3, play_haptic, play_sound, qrot, raycast_group, raycast_static,
    sub3, v3_add, v3_mul, BladeGeom, SurfaceFamily, TraceHit,
};
use cvr_rig::vrik::blade_pose::{self, PenetrationEnd};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::VecDeque;

// Exact `surface_stab.lua` constants
pub const SPEED: f32 = 0.70;
pub const MAX_SPEED: f32 = 9.0;
pub const ALIGN: f32 = 0.80;
pub const FACE: f32 = 0.45;
pub const ENTER: f32 = 0.015;
pub const LEAN: f32 = 0.09;
pub const LEAN_SPEED: f32 = 0.06;
pub const BEHIND: f32 = 0.30;
pub const FIRST: f32 = 0.02;
pub const MIN_ROOM: f32 = 0.02;
pub const KNIFE_FACTOR: f32 = 0.7;
pub const KEEP: f32 = 0.018;
/// A blade the arm could not bring nearer than this is not in the wall.
pub const MAX_SHORT: f32 = 0.12;
pub const RAIL_TTL: f32 = 0.35;
pub const COOLDOWN: f64 = 0.35;
pub const WINDOW: f64 = 0.075;
pub const FIX: f32 = 0.3;
pub const MAX_FIX: f32 = 0.15;
pub const MAX_STEP: f32 = 0.5;
pub const PROBE_INTERVAL: f64 = 0.25;
pub const MISSES: u32 = 4;
pub const SEEN_DIST: f32 = 25.0;

/// Exact 1:1 `world_surface.lua:77-102` (`Surface.STAB`) specification per material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StabMaterial {
    pub kind: &'static str,
    pub depth: f32,
    pub like_family: SurfaceFamily,
    pub burst: Option<&'static str>,
    pub mark: Option<&'static str>,
    pub cue: Option<&'static str>,
}

const IMP: &str = "base\\fx\\weapons\\impacts\\";

/// Classify a raw CP2077 physical material name (`TraceResult.material`) into its exact `Surface.STAB` spec.
pub fn stab_material_of(raw_mat: &str) -> StabMaterial {
    let m = raw_mat.to_ascii_lowercase();
    let (fam, is_flesh) = classify_material(&m);
    if is_flesh {
        return StabMaterial {
            kind: "flesh",
            depth: 0.0,
            like_family: SurfaceFamily::Default,
            burst: None,
            mark: None,
            cue: None,
        };
    }
    if matches!(fam, SurfaceFamily::Default | SurfaceFamily::Concrete | SurfaceFamily::Wood) {
        // Exact `Surface.STAB_ORDER = {'plaster', 'brick', 'ceramic', 'sand', 'grass', 'paper'}`
        if m.contains("plaster") {
            return StabMaterial {
                kind: "plaster",
                depth: 0.10,
                like_family: SurfaceFamily::Concrete,
                burst: Some("base\\fx\\weapons\\impacts\\plaster\\imp_plaster_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\plaster\\imp_plaster_decal.effect"),
                cue: None,
            };
        }
        if m.contains("brick") {
            return StabMaterial {
                kind: "brick",
                depth: 0.07,
                like_family: SurfaceFamily::Concrete,
                burst: Some("base\\fx\\weapons\\impacts\\brick\\imp_brick_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\brick\\imp_brick_decal.effect"),
                cue: None,
            };
        }
        if m.contains("ceramic") || m.contains("tile") {
            return StabMaterial {
                kind: "ceramic",
                depth: 0.06,
                like_family: SurfaceFamily::Concrete,
                burst: Some("base\\fx\\weapons\\impacts\\ceramic\\imp_ceramic_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\ceramic\\imp_ceramic_decal.effect"),
                cue: None,
            };
        }
        if m.contains("sand") || m.contains("dirt") || m.contains("soil") || m.contains("mud") || m.contains("gravel") {
            return StabMaterial {
                kind: "sand",
                depth: 0.16,
                like_family: SurfaceFamily::Fabric,
                burst: Some("base\\fx\\weapons\\impacts\\sand\\imp_sand_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\sand\\imp_sand_decal.effect"),
                cue: None,
            };
        }
        if m.contains("grass") || m.contains("vegetation") || m.contains("foliage") {
            return StabMaterial {
                kind: "grass",
                depth: 0.16,
                like_family: SurfaceFamily::Fabric,
                burst: Some("base\\fx\\weapons\\impacts\\grass\\imp_grass_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\sand\\imp_sand_decal.effect"),
                cue: None,
            };
        }
        if m.contains("paper") || m.contains("cardboard") {
            return StabMaterial {
                kind: "paper",
                depth: 0.12,
                like_family: SurfaceFamily::Wood,
                burst: Some("base\\fx\\weapons\\impacts\\paper\\imp_paper_refl.effect"),
                mark: Some("base\\fx\\weapons\\impacts\\paper\\imp_paper_decal.effect"),
                cue: None,
            };
        }
    }
    let _ = IMP;
    match fam {
        SurfaceFamily::Fabric => StabMaterial {
            kind: "fabric",
            depth: 0.13,
            like_family: SurfaceFamily::Fabric,
            burst: None,
            mark: Some("base\\fx\\weapons\\impacts\\upholstery_car\\melee\\imp_upholstery_car_decal_knife.effect"),
            cue: None,
        },
        SurfaceFamily::Wood => StabMaterial {
            kind: "wood",
            depth: 0.11,
            like_family: SurfaceFamily::Wood,
            burst: Some("base\\fx\\weapons\\impacts\\wood\\melee\\imp_wood_refl_katana.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::Plastic => StabMaterial {
            kind: "plastic",
            depth: 0.09,
            like_family: SurfaceFamily::Plastic,
            burst: Some("base\\fx\\weapons\\impacts\\plastic\\imp_plastic_refl.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::Rubber => StabMaterial {
            kind: "rubber",
            depth: 0.09,
            like_family: SurfaceFamily::Rubber,
            burst: Some("base\\fx\\weapons\\impacts\\rubber\\imp_rubber_refl.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::MetalCar => StabMaterial {
            kind: "metal_car",
            depth: 0.07,
            like_family: SurfaceFamily::MetalCar,
            burst: Some("base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::Concrete => StabMaterial {
            kind: "concrete",
            depth: 0.06,
            like_family: SurfaceFamily::Concrete,
            burst: Some("base\\fx\\weapons\\impacts\\concrete\\melee\\imp_concrete_refl_katana.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::Glass => StabMaterial {
            kind: "glass",
            depth: 0.05,
            like_family: SurfaceFamily::Glass,
            burst: Some("base\\fx\\weapons\\impacts\\glass\\imp_glass_refl.effect"),
            mark: None,
            cue: None,
        },
        SurfaceFamily::Metal => StabMaterial {
            kind: "metal",
            depth: 0.045,
            like_family: SurfaceFamily::Metal,
            burst: Some("base\\fx\\weapons\\impacts\\metal\\melee\\imp_metal_refl_katana.effect"),
            mark: None,
            cue: Some("w_melee_katana_impact_block"),
        },
        SurfaceFamily::Default => StabMaterial {
            kind: "default",
            depth: 0.06,
            like_family: SurfaceFamily::Default,
            burst: Some("base\\fx\\weapons\\impacts\\concrete\\melee\\imp_concrete_refl_katana.effect"),
            mark: None,
            cue: None,
        },
    }
}

#[inline]
fn finite3(v: [f32; 3]) -> bool {
    v[0].is_finite()
        && v[1].is_finite()
        && v[2].is_finite()
        && v[0].abs() < 1e6
        && v[1].abs() < 1e6
        && v[2].abs() < 1e6
}

#[inline]
fn unit3(v: [f32; 3]) -> Option<[f32; 3]> {
    let n = len3(v);
    (n > 1e-6).then(|| [v[0] / n, v[1] / n, v[2] / n])
}

#[derive(Clone, Copy)]
struct MotionSample {
    at: f64,
    p: [f32; 3],
}

/// Pure gesture speed & alignment evaluation over the sliding `75 ms` motion window (`surface_stab.lua:106-119`).
fn eval_gesture(samples: &VecDeque<MotionSample>, axis: [f32; 3]) -> Option<(f32, f32)> {
    let (first, last) = (samples.front()?, samples.back()?);
    let span = (last.at - first.at) as f32;
    if span < 0.018 {
        return None;
    }
    let way = sub3(last.p, first.p);
    let far = len3(way);
    if far < 1e-4 || far / span > MAX_SPEED {
        return None;
    }
    for i in 1..samples.len() {
        let dt = (samples[i].at - samples[i - 1].at) as f32;
        if dt <= 0.0 || len3(sub3(samples[i].p, samples[i - 1].p)) > MAX_SPEED * dt {
            return None;
        }
    }
    Some((dot3(way, axis) / span, dot3(way, axis) / far))
}

fn free_tip(blade_tip: [f32; 3], blade_wrist: Option<[f32; 3]>, raw_wrist: Option<[f32; 3]>) -> [f32; 3] {
    if let (Some(w), Some(bw)) = (raw_wrist, blade_wrist) {
        if finite3(w) && finite3(bw) {
            let shift = sub3(w, bw);
            if len3(shift) <= 0.55 {
                return v3_add(blade_tip, shift);
            }
        }
    }
    blade_tip
}

/// The wrist bends, the tip stays in its hole. Along the blade it is the hand that decides: an arm too short to bring the
/// tip there must not count as a hand that pulls.
fn back_in_hole(fix: [f32; 3], off: [f32; 3], axis: [f32; 3]) -> [f32; 3] {
    let off = sub3(off, v3_mul(axis, dot3(off, axis)));
    let fix = v3_add(fix, v3_mul(off, FIX));
    let far = len3(fix);
    if far > MAX_FIX { v3_mul(fix, MAX_FIX / far) } else { fix }
}

/// Where the blade is when the hand opens: how deep, and how far it still has to go when the arm was too short for it.
fn left_at(depth: f32, short: f32) -> (f32, f32) {
    if short > 0.005 { (depth - short, short) } else { (depth, 0.0) }
}

fn entity_frame(entity: &WeakHandle) -> Option<Pose> {
    let h = entity.lock();
    if h.is_null() {
        return None;
    }
    let p = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldPosition", &[]).ok()?;
    let q = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldOrientation", &[]).ok()?;
    let p3 = [p[0], p[1], p[2]];
    let q4 = qnorm(q)?;
    finite3(p3).then_some(Pose { p: p3, q: q4 })
}

/// Somebody, V included, or something they hold.
fn is_somebody(hit: &TraceHit) -> bool {
    hit.is_flesh
        || !hit.entity.is_null()
            && ["ScriptedPuppet", "gameItemObject"].iter().any(|class| crate::mechanics::menu_rt::is_a(&hit.entity, class))
}

/// The nearest of these that is not somebody.
fn nearest_solid(from: [f32; 3], hits: impl Iterator<Item = TraceHit>) -> Option<TraceHit> {
    hits.filter(|h| !is_somebody(h)).min_by(|x, y| len3(sub3(x.pos, from)).total_cmp(&len3(sub3(y.pos, from))))
}

/// The first solid thing between two points, whoever stands before it: a wall, the ground, a car, a table.
pub fn solid_between(a: [f32; 3], b: [f32; 3]) -> Option<TraceHit> {
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return None;
    }
    let hits = ["Static", "Terrain", "Vehicle", "Dynamic", "Destructible"].iter().filter_map(|group| {
        let mut hit = TraceHit::default();
        raycast_group(&sq, a, b, group, false, false, &mut hit).then_some(hit)
    });
    nearest_solid(a, hits).or_else(|| {
        let mut hit = TraceHit::default();
        (raycast_static(&sq, a, b, "Bullet logic", &mut hit) && !is_somebody(&hit)).then_some(hit)
    })
}

/// How near a push came to going in: the gate that stopped it, and what it measured.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Try {
    gate: u8,
    why: &'static str,
    speed: f32,
    align: f32,
    past: f32,
}

/// A blade held against something it does not enter, for one line in the log.
struct Against {
    since: f64,
    seen: f64,
    knife: bool,
    face: f32,
    best: Try,
}

impl Against {
    fn keep(&mut self, t: Try) {
        if (t.gate, t.speed) > (self.best.gate, self.best.speed) {
            self.best = t;
        }
    }
}

struct ActiveStab {
    weapon_eid: u64,
    knife: bool,
    at: f64,
    room: f32,
    hardness: f32,
    depth: f32,
    peak: f32,
    shift: [f32; 3],
    fix: [f32; 3],
    /// How far the shown tip is from its place in the wall.
    short: f32,
    entry0: [f32; 3],
    entry: [f32; 3],
    axis: [f32; 3],
    entity: Option<WeakHandle>,
    entry_local: [f32; 3],
    axis_local: [f32; 3],
    normal_local: [f32; 3],
    slid: f32,
    pulse_at: f64,
}

impl ActiveStab {
    fn to_world(&self) -> Option<([f32; 3], [f32; 3], [f32; 3])> {
        let pose = match self.entity.as_ref() {
            None => Pose { p: [0.0; 3], q: Q_ID },
            Some(wh) => entity_frame(wh)?,
        };
        Some((
            v3_add(pose.p, qrot(pose.q, self.entry_local)),
            qrot(pose.q, self.axis_local),
            qrot(pose.q, self.normal_local),
        ))
    }
}

/// Snapshot returned by `can_leave` when player releases grip on an embedded blade (`surface_stab.lua:232-236`).
pub struct LeaveSpec {
    pub entity: Option<WeakHandle>,
    /// The bone that carries it, with its slots component, when it is in someone.
    pub bone: Option<(WeakHandle, u64)>,
    pub in_body: bool,
    pub entry: [f32; 3],
    pub axis: [f32; 3],
    pub depth: f32,
    pub sink: f32,
}

struct LeftStab {
    side: usize,
    entity: Option<WeakHandle>,
    entry_local: [f32; 3],
    normal_local: [f32; 3],
    missed: u32,
    probe_at: f64,
}

impl LeftStab {
    fn to_world(&self) -> Option<([f32; 3], [f32; 3])> {
        let pose = match self.entity.as_ref() {
            None => Pose { p: [0.0; 3], q: Q_ID },
            Some(wh) => entity_frame(wh)?,
        };
        Some((
            v3_add(pose.p, qrot(pose.q, self.entry_local)),
            qrot(pose.q, self.normal_local),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    Held,
    Loose,
    Gone,
}

pub struct SurfaceStabState {
    sides: [Option<ActiveStab>; 2],
    motion: [VecDeque<MotionSample>; 2],
    free_at: [f64; 2],
    left: Option<LeftStab>,
    tried: [Option<Try>; 2],
    against: [Option<Against>; 2],
    pub stab_count: u32,
}

impl Default for SurfaceStabState {
    fn default() -> Self {
        Self {
            sides: [None, None],
            motion: [VecDeque::with_capacity(12), VecDeque::with_capacity(12)],
            free_at: [-10.0, -10.0],
            left: None,
            tried: [None; 2],
            against: [None, None],
            stab_count: 0,
        }
    }
}

impl SurfaceStabState {
    pub fn reset(&mut self) {
        for side in 0..2 {
            if self.sides[side].take().is_some() {
                blade_pose::clear_constraint(side as i32);
            }
            self.motion[side].clear();
        }
        self.left = None;
    }

    #[inline]
    pub fn is_active(&self, side: usize) -> bool {
        side < 2 && self.sides[side].is_some()
    }

    #[inline]
    pub fn any_active(&self) -> bool {
        self.sides[0].is_some() || self.sides[1].is_some()
    }

    /// Record body-relative free-tip motion sample (`surface_stab.lua:91-104`).
    pub fn record(
        &mut self,
        side: usize,
        blade: Option<&BladeGeom>,
        blade_wrist: Option<[f32; 3]>,
        raw_wrist: Option<[f32; 3]>,
        body: [f32; 3],
        now: f64,
    ) {
        if side >= 2 {
            return;
        }
        let Some(b) = blade else {
            self.motion[side].clear();
            return;
        };
        if self.sides[side].is_some() || !finite3(b.tip) || !finite3(body) {
            self.motion[side].clear();
            return;
        }
        let list = &mut self.motion[side];
        if list.back().is_some_and(|l| now <= l.at || (now - l.at) > 0.10) {
            list.clear();
        }
        let tip = free_tip(b.tip, blade_wrist, raw_wrist);
        list.push_back(MotionSample { at: now, p: sub3(tip, body) });
        while list.len() > 2 && (now - list.front().unwrap().at) > WINDOW {
            list.pop_front();
        }
    }

    fn refuse<T>(&mut self, side: usize, gate: u8, why: &'static str, (speed, align, past): (f32, f32, f32)) -> Option<T> {
        self.tried[side] = Some(Try { gate, why, speed, align, past });
        None
    }

    /// Something else than the push itself keeps the blade from going in.
    pub fn barred(&mut self, side: usize, why: &'static str) {
        let _: Option<()> = self.refuse(side, 1, why, (0.0, 0.0, 0.0));
    }

    /// `touching`: the blade in this hand rests on a surface of this normal.
    pub fn note_against(&mut self, side: usize, blade: Option<&BladeGeom>, touching: Option<[f32; 3]>, now: f64) {
        let tried = self.tried[side].take();
        if self.sides[side].is_some() {
            self.against[side] = None;
            return;
        }
        if let (Some(b), Some(normal)) = (blade.filter(|b| b.is_katana || b.is_knife), touching) {
            let a = self.against[side].get_or_insert(Against { since: now, seen: now, knife: b.is_knife, face: 0.0, best: Try::default() });
            a.seen = now;
            a.face = unit3(sub3(b.tip, b.base)).map_or(0.0, |axis| -dot3(normal, axis));
            if let Some(t) = tried {
                a.keep(t);
            }
        } else if self.against[side].as_ref().is_some_and(|a| now - a.seen > 0.15) {
            let Some(a) = self.against[side].take() else { return };
            if a.seen - a.since > 0.08 {
                cvr_host::log!(
                    "[blade_protocol] blade against a surface, not in: hand {side}, {}, {}, {:.2} m/s, align {:.2}, hand {:.1} cm past, facing {:.2}, {:.1} s\n",
                    if a.knife { "knife" } else { "katana" }, if a.best.why.is_empty() { "no push" } else { a.best.why },
                    a.best.speed, a.best.align, a.best.past * 100.0, a.face, a.seen - a.since
                );
            }
        }
    }

    /// Scan for a new surface stab on `side` (`surface_stab.lua:122-164`).
    /// Returns `Some((pos, normal, raw_mat_text))` when a new stab engages so `effects.rs` can spawn burst/decal/cue!
    #[allow(clippy::too_many_arguments)]
    pub fn scan(
        &mut self,
        player: &Handle,
        side: usize,
        weapon_eid: u64,
        blade: &BladeGeom,
        blade_wrist: Option<[f32; 3]>,
        raw_wrist: Option<[f32; 3]>,
        now: f64,
    ) -> Option<([f32; 3], [f32; 3], String)> {
        if side >= 2
            || player.is_null()
            || weapon_eid == 0
            || !(blade.is_katana || blade.is_knife)
            || !finite3(blade.tip)
            || !finite3(blade.base)
        {
            return None;
        }
        if self.sides[side].is_some() || (now - self.free_at[side]) < COOLDOWN {
            return None;
        }
        let axis = unit3(sub3(blade.tip, blade.base))?;
        let free = free_tip(blade.tip, blade_wrist, raw_wrist);
        let ahead = dot3(sub3(free, blade.tip), axis).max(0.0);
        let Some((speed, align)) = eval_gesture(&self.motion[side], axis) else {
            return self.refuse(side, 1, "no gesture read", (0.0, 0.0, ahead));
        };
        if align < ALIGN || speed < LEAN_SPEED {
            return self.refuse(side, 2, if speed < LEAN_SPEED { "too slow" } else { "not along the blade" }, (speed, align, ahead));
        }
        let size = len3(sub3(blade.tip, blade.base));
        // From just in front of the guard: on a knife that is in V's own fist, which must not hide the wall.
        let start = v3_add(blade.tip, v3_mul(axis, -(size * 0.85).min(BEHIND + 0.15)));
        let end = v3_add(blade.tip, v3_mul(axis, ahead + 0.01));
        let Some(hit) = solid_between(start, end) else {
            return self.refuse(side, 3, "nothing in front", (speed, align, ahead));
        };
        let normal = unit3(hit.normal)?;
        if -dot3(normal, axis) < FACE {
            return self.refuse(side, 4, "across the surface", (speed, align, ahead));
        }
        let deep = dot3(sub3(free, hit.pos), axis);
        let shown = dot3(sub3(blade.tip, hit.pos), axis);
        let req_enter = if speed >= SPEED { ENTER } else { LEAN };
        if shown > BEHIND || deep < req_enter {
            return self.refuse(side, 5, if shown > BEHIND { "already through" } else { "not deep enough" }, (speed, align, deep));
        }
        let mat_name = CName(hit.material_cname).text().to_string();
        let spec = stab_material_of(&mat_name);
        let room = spec.depth * if blade.is_knife { KNIFE_FACTOR } else { 1.0 };
        if room < MIN_ROOM {
            return self.refuse(side, 6, "too hard", (speed, align, deep));
        }
        let (entity_opt, frame) = if !hit.entity.is_null() {
            let wh = WeakHandle::from_handle(&hit.entity);
            match entity_frame(&wh) {
                Some(f) => (Some(wh), f),
                None => (None, Pose { p: [0.0; 3], q: Q_ID }),
            }
        } else {
            (None, Pose { p: [0.0; 3], q: Q_ID })
        };

        let first = shown.max(FIRST).clamp(FIRST, room.max(FIRST));
        let hardness = (1.7 - room * 8.0).clamp(0.45, 1.6);
        let shift = sub3(v3_add(hit.pos, v3_mul(axis, first)), free);

        // Exact 2-step zero-jump relative-shift initialization (`surface_stab.lua:147-148`).
        if !blade_pose::configure_penetration(side as i32, [0.0; 3], axis, first, hardness, room, RAIL_TTL, true)
            || !blade_pose::configure_penetration(side as i32, shift, axis, first, hardness, room, RAIL_TTL, true)
        {
            return None;
        }
        let back = qinv(frame.q);
        self.sides[side] = Some(ActiveStab {
            weapon_eid,
            knife: blade.is_knife,
            at: now,
            room,
            hardness,
            depth: first,
            peak: first,
            shift,
            fix: [0.0; 3],
            short: 0.0,
            entry0: hit.pos,
            entry: hit.pos,
            axis,
            entity: entity_opt,
            entry_local: qrot(back, sub3(hit.pos, frame.p)),
            axis_local: qrot(back, axis),
            normal_local: qrot(back, normal),
            slid: first,
            pulse_at: now,
        });
        self.motion[side].clear();
        self.stab_count += 1;
        cvr_host::log!(
            "[blade_protocol] blade in the surface: hand {side}, {} in {mat_name}, {speed:.2} m/s, align {align:.2}, hand {:.1} cm in, room {:.1} cm\n",
            if blade.is_knife { "knife" } else { "katana" }, deep * 100.0, room * 100.0
        );
        super::combat_guards::mute_surface_hits(0.25);
        play_haptic(if side == 0 { 1 } else { 2 }, 1.0, 60.0);
        Some((hit.pos, normal, mat_name))
    }

    pub fn release(&mut self, player: &Handle, side: usize, extracted_out: bool, now: f64) -> bool {
        if side >= 2 {
            return false;
        }
        let Some(_st) = self.sides[side].take() else {
            return false;
        };
        self.motion[side].clear();
        self.free_at[side] = now;
        blade_pose::clear_constraint(side as i32);
        super::combat_guards::mute_surface_hits(0.10);
        if extracted_out {
            play_haptic(if side == 0 { 1 } else { 2 }, 0.70, 45.0);
            play_sound(player, "w_cyb_mantis_scrape_medium");
        }
        true
    }

    pub fn release_all(&mut self, player: &Handle, now: f64) {
        for side in 0..2 {
            self.release(player, side, false, now);
        }
    }

    /// Maintain active surface stab rail on `side` (`surface_stab.lua:187-229`). Returns `true` while held.
    pub fn tick(
        &mut self,
        player: &Handle,
        side: usize,
        weapon_eid: u64,
        blade: Option<&BladeGeom>,
        now: f64,
    ) -> bool {
        if side >= 2 || self.sides[side].is_none() {
            return false;
        }
        let wrong_weapon = player.is_null() || weapon_eid != self.sides[side].as_ref().unwrap().weapon_eid;
        if wrong_weapon {
            self.release(player, side, false, now);
            return false;
        }
        let tel = blade_pose::penetration_telemetry(side);
        if !tel.active {
            let out = matches!(
                tel.end,
                PenetrationEnd::Extracted | PenetrationEnd::Lateral | PenetrationEnd::Rip | PenetrationEnd::Overrun
            );
            if let Some(st) = self.sides[side].as_ref() {
                cvr_host::log!(
                    "[blade_protocol] blade out of the surface: hand {side}, {:?}, {:.1} cm at most, {:.1} s, arm {:.1} cm short\n",
                    tel.end, st.peak * 100.0, now - st.at, st.short * 100.0
                );
            }
            self.release(player, side, out, now);
            return false;
        }
        let st = self.sides[side].as_mut().unwrap();
        st.depth = tel.depth;
        st.peak = st.peak.max(st.depth);
        let Some((entry, axis, _)) = st.to_world() else {
            self.release(player, side, false, now);
            return false;
        };
        if len3(sub3(entry, st.entry)) > MAX_STEP {
            self.release(player, side, false, now);
            return false;
        }
        if let Some(b) = blade {
            if finite3(b.tip) && (now - st.at) > 0.02 {
                let off = sub3(v3_add(st.entry, v3_mul(st.axis, st.depth)), b.tip);
                st.short = dot3(off, st.axis);
                if len3(off) < 0.25 {
                    st.fix = back_in_hole(st.fix, off, st.axis);
                }
            }
        }
        st.entry = entry;
        st.axis = axis;
        let total_shift = v3_add(v3_add(st.shift, sub3(entry, st.entry0)), st.fix);
        let depth = st.depth;
        let hardness = st.hardness;
        let room = st.room;
        if !blade_pose::configure_penetration(side as i32, total_shift, axis, depth, hardness, room, RAIL_TTL, true) {
            self.release(player, side, false, now);
            return false;
        }
        super::combat_guards::mute_surface_hits(0.25);
        let mask = if side == 0 { 1 } else { 2 };
        if (st.depth - st.slid).abs() > 0.008 && (now - st.pulse_at) > 0.05 {
            st.slid = st.depth;
            st.pulse_at = now;
            play_haptic(mask, (0.25 + hardness * 0.3).clamp(0.3, 0.8), 22.0);
        } else if tel.slip_speed.abs() < 0.05 && tel.tension.abs() > 0.015 && (now - st.pulse_at) > 0.08 {
            st.pulse_at = now;
            play_haptic(mask, (tel.tension.abs() * 6.0).clamp(0.10, 0.28), 14.0);
        }
        true
    }

    pub fn can_leave(&self, side: usize) -> Option<LeaveSpec> {
        let st = self.sides.get(side)?.as_ref()?;
        if st.depth < KEEP || st.short > MAX_SHORT {
            return None;
        }
        let (depth, sink) = left_at(st.depth, st.short);
        Some(LeaveSpec {
            entity: st.entity.clone(),
            bone: None,
            in_body: false,
            entry: st.entry,
            axis: st.axis,
            depth,
            sink,
        })
    }

    pub fn leave(&mut self, player: &Handle, side: usize, now: f64) -> bool {
        let Some(st) = self.sides.get(side).and_then(|s| s.as_ref()) else {
            return false;
        };
        let left = LeftStab {
            side,
            entity: st.entity.clone(),
            entry_local: st.entry_local,
            normal_local: st.normal_local,
            missed: 0,
            probe_at: now + PROBE_INTERVAL,
        };
        let _ = st.knife;
        self.left = Some(left);
        self.release(player, side, false, now);
        true
    }

    /// Watch support surface beneath a left-in-surface blade (`surface_stab.lua:249-260`).
    pub fn watch(&mut self, player_pos: [f32; 3], now: f64) -> WatchStatus {
        let Some(st) = self.left.as_mut() else {
            return WatchStatus::Gone;
        };
        let Some((entry, normal)) = st.to_world() else {
            return WatchStatus::Loose;
        };
        if now < st.probe_at {
            return WatchStatus::Held;
        }
        st.probe_at = now + PROBE_INTERVAL;
        if !finite3(player_pos) || len3(sub3(entry, player_pos)) > SEEN_DIST {
            return WatchStatus::Held;
        }
        let a = v3_add(entry, v3_mul(normal, 0.06));
        let b = v3_add(entry, v3_mul(normal, -0.06));
        if solid_between(a, b).is_some() {
            st.missed = 0;
            WatchStatus::Held
        } else {
            st.missed += 1;
            if st.missed >= MISSES { WatchStatus::Loose } else { WatchStatus::Held }
        }
    }

    pub fn withdraw(&mut self, player: &Handle, abandoned: bool, now: f64) -> bool {
        let Some(st) = self.left.take() else {
            return false;
        };
        if !abandoned {
            self.free_at[st.side] = now;
            play_haptic(if st.side == 0 { 1 } else { 2 }, 0.80, 50.0);
            play_sound(player, "w_cyb_mantis_scrape_medium");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stab_material_table_matches_all_15_bp_depths_and_precedence() {
        assert!((stab_material_of("plaster_wall").depth - 0.10).abs() < 1e-5);
        assert!((stab_material_of("brick_red").depth - 0.07).abs() < 1e-5);
        assert!((stab_material_of("ceramic_tile").depth - 0.06).abs() < 1e-5);
        assert!((stab_material_of("sand_dry").depth - 0.16).abs() < 1e-5);
        assert!((stab_material_of("grass_lawn").depth - 0.16).abs() < 1e-5);
        assert!((stab_material_of("cardboard_box").depth - 0.12).abs() < 1e-5);
        assert!((stab_material_of("upholstery_fabric").depth - 0.13).abs() < 1e-5);
        assert!((stab_material_of("wood_oak").depth - 0.11).abs() < 1e-5);
        assert!((stab_material_of("plastic_crate").depth - 0.09).abs() < 1e-5);
        assert!((stab_material_of("rubber_mat").depth - 0.09).abs() < 1e-5);
        assert!((stab_material_of("metal_car_door").depth - 0.07).abs() < 1e-5);
        assert!((stab_material_of("concrete_slab").depth - 0.06).abs() < 1e-5);
        assert!((stab_material_of("glass_pane").depth - 0.05).abs() < 1e-5);
        let metal = stab_material_of("metal_beam");
        assert!((metal.depth - 0.045).abs() < 1e-5 && metal.cue == Some("w_melee_katana_impact_block"));
        assert_eq!(stab_material_of("flesh_torso").depth, 0.0);
    }

    /// The hand 9 cm past the wall, for two seconds at 90 Hz; the arm brings the blade to `short` of its place.
    fn held_in_a_wall(short: f32, aside: f32) -> (bool, f32, [f32; 3]) {
        use cvr_physhands::bp_blade_math::{BladeConstraint, Vec3};
        let axis = [0.0, 1.0, 0.0];
        let (hand, shift) = (Vec3::new(0.0, 0.09, 0.0), [0.0, -0.07, 0.0]);
        let mut c = BladeConstraint::new();
        let (mut fix, mut depth) = ([0.0; 3], FIRST);
        let mut set = |c: &mut BladeConstraint, s: [f32; 3], depth: f32, at: u64| {
            assert!(c.configure_penetration(Vec3::from_arr(s), Vec3::from_arr(axis), depth, 1.36, 0.042, RAIL_TTL, at, true));
        };
        set(&mut c, [0.0; 3], depth, 1000);
        for frame in 0..180u64 {
            let at = 1000 + frame * 11;
            set(&mut c, v3_add(shift, fix), depth, at);
            c.apply_pose(hand, None, at, 0.0);
            let tel = c.penetration_telemetry(at);
            if !tel.active {
                return (false, tel.depth, fix);
            }
            depth = tel.depth;
            fix = back_in_hole(fix, [aside - fix[0], short, 0.0], axis);
        }
        (true, depth, fix)
    }

    #[test]
    fn an_arm_too_short_for_the_wall_does_not_pull_the_blade_out() {
        let (held, depth, _) = held_in_a_wall(0.0, 0.0);
        assert!(held && depth >= KEEP, "a plain thrust: {held}, {depth}");
        let (held, depth, fix) = held_in_a_wall(0.04, 0.0);
        assert!(held && depth >= KEEP, "4 cm short: held {held}, {:.1} cm in, corrected by {fix:?}", depth * 100.0);
        // What the correction is for.
        let (held, _, fix) = held_in_a_wall(0.0, 0.03);
        assert!(held && (fix[0] - 0.03).abs() < 1e-3, "a bent wrist: {fix:?}");
    }

    #[test]
    fn a_blade_left_short_of_the_wall_goes_in() {
        assert_eq!(left_at(0.04, 0.0), (0.04, 0.0), "it stays where the hand opened");
        let (depth, sink) = left_at(0.04, 0.05);
        assert!((depth + 0.01).abs() < 1e-6 && (sink - 0.05).abs() < 1e-6, "{depth}, {sink}");
    }

    #[test]
    fn the_wall_is_found_behind_the_hand_that_holds_the_knife() {
        let hit = |y: f32, is_flesh: bool| TraceHit { pos: [0.0, y, 0.0], is_flesh, ..Default::default() };
        let from = [0.0; 3];
        let wall = nearest_solid(from, [hit(0.01, true), hit(0.30, false), hit(0.12, false)].into_iter()).expect("a wall");
        assert_eq!(wall.pos[1], 0.12, "past V's own hand, the nearest");
        assert!(nearest_solid(from, [hit(0.01, true)].into_iter()).is_none(), "a body alone is no wall");
    }

    #[test]
    fn a_thrust_is_read_on_every_frame_of_a_120_hz_headset() {
        let mut stab = SurfaceStabState::default();
        let start = std::time::Instant::now();
        let mut read = 0;
        for frame in 0..30u32 {
            while start.elapsed().as_secs_f64() < f64::from(frame) / 120.0 {
                std::hint::spin_loop();
            }
            let y = start.elapsed().as_secs_f32();
            let blade = BladeGeom {
                base: [0.0, y - 0.2, 0.0],
                tip: [0.0, y, 0.0],
                prev_tip: [0.0; 3],
                normal: [1.0, 0.0, 0.0],
                edge: [0.0, 0.0, 1.0],
                vel: [0.0; 3],
                speed: 0.0,
                is_hybrid: false,
                is_katana: false,
                is_knife: true,
                heat_exempt: true,
            };
            stab.record(1, Some(&blade), None, None, [0.0; 3], crate::mechanics::melee::real_time());
            if frame >= 3 && eval_gesture(&stab.motion[1], [0.0, 1.0, 0.0]).is_some_and(|(speed, align)| speed > SPEED && align > 0.99) {
                read += 1;
            }
        }
        assert!(read >= 25, "a steady 1 m/s thrust was read on {read} of 27 frames");
    }

    #[test]
    fn gesture_accepts_aligned_thrust_and_rejects_slashes_and_tracking_jumps() {
        let mut q = VecDeque::new();
        q.push_back(MotionSample { at: 0.000, p: [0.0, 0.0, 0.0] });
        q.push_back(MotionSample { at: 0.020, p: [0.0, 0.03, 0.0] });
        q.push_back(MotionSample { at: 0.040, p: [0.0, 0.06, 0.0] });
        let (spd, align) = eval_gesture(&q, [0.0, 1.0, 0.0]).expect("valid thrust");
        assert!((spd - 1.5).abs() < 1e-3 && align > 0.99);
        // Orthogonal slash along +X has alignment ~0 (< 0.80)
        let (_, slash_align) = eval_gesture(&q, [1.0, 0.0, 0.0]).unwrap();
        assert!(slash_align < ALIGN);
        // Tracking jump > 9.0 m/s in one frame must return None
        q.push_back(MotionSample { at: 0.050, p: [0.0, 0.25, 0.0] });
        assert!(eval_gesture(&q, [0.0, 1.0, 0.0]).is_none());
    }
}
