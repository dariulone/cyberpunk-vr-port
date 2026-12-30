//! 1:1 native Rust port of Blade Protocol VR 0.9.33 (`surface_stab.lua` + `world_surface.lua` `Surface.STAB`):
//! Direct katana / knife stabbing into world surfaces (walls, wood, plaster, brick, glass, metal, vehicles, tables):
//! - Uses the exact 15-material `Surface.STAB` depth/burst/decal/cue table (verified CP2077 2.51 `.effect` paths).
//! - Drives the native `BladeConstraint::Penetration` rail in `cvr-rig/src/vrik/blade_pose.rs` (zero-jump 2-step shift init,
//!   wrist-flex tip correction `FIX = 0.3 / MAX_FIX = 0.15 m`, sliding & tension haptics).
//! - Tracks moving entities (`frameOf(entity)`) so blades stabbed into cars/doors follow them seamlessly and release on jumps `> 0.5 m`.
//! - Supports leaving the blade embedded in the surface (`KEEP = 0.018 m`) with `0.25 s` / `4 misses` / `25 m` support monitoring.

use super::balance::{qinv, qnorm, Pose, Q_ID};
use super::{
    classify_material, dot3, len3, play_haptic, play_sound, qrot, raycast_group, raycast_preset,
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

fn ray_surface_stab(sq: &Handle, a: [f32; 3], b: [f32; 3]) -> Option<TraceHit> {
    if sq.is_null() {
        return None;
    }
    let mut tr = TraceHit::default();
    if raycast_preset(sq, a, b, "Bullet logic", false, &mut tr) {
        // Never fall through to `Static` and stab a wall through an intervening NPC!
        if tr.is_flesh || (!tr.entity.is_null() && crate::mechanics::menu_rt::is_a(&tr.entity, "ScriptedPuppet")) {
            return None;
        }
        return Some(tr);
    }
    tr = TraceHit::default();
    if raycast_group(sq, a, b, "Static", false, false, &mut tr)
        && !tr.is_flesh
        && (tr.entity.is_null() || !crate::mechanics::menu_rt::is_a(&tr.entity, "ScriptedPuppet"))
    {
        return Some(tr);
    }
    None
}

/// The first solid thing between two points, whoever stands before it: a wall, the ground, a car, a table.
pub fn solid_between(a: [f32; 3], b: [f32; 3]) -> Option<TraceHit> {
    let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
    if sq.is_null() {
        return None;
    }
    let body = |hit: &TraceHit| {
        hit.is_flesh
            || !hit.entity.is_null()
                && ["ScriptedPuppet", "gameItemObject"].iter().any(|class| crate::mechanics::menu_rt::is_a(&hit.entity, class))
    };
    ["Static", "Terrain", "Vehicle", "Dynamic", "Destructible"]
        .iter()
        .filter_map(|group| {
            let mut hit = TraceHit::default();
            (raycast_group(&sq, a, b, group, false, false, &mut hit) && !body(&hit)).then_some(hit)
        })
        .min_by(|x, y| len3(sub3(x.pos, a)).total_cmp(&len3(sub3(y.pos, a))))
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
    pub stab_count: u32,
}

impl Default for SurfaceStabState {
    fn default() -> Self {
        Self {
            sides: [None, None],
            motion: [VecDeque::with_capacity(12), VecDeque::with_capacity(12)],
            free_at: [-10.0, -10.0],
            left: None,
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
        let (speed, align) = eval_gesture(&self.motion[side], axis)?;
        if align < ALIGN || speed < LEAN_SPEED {
            return None;
        }
        let free = free_tip(blade.tip, blade_wrist, raw_wrist);
        let ahead = dot3(sub3(free, blade.tip), axis).max(0.0);
        let size = len3(sub3(blade.tip, blade.base));
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        let start = v3_add(blade.tip, v3_mul(axis, -(size * 0.85).min(BEHIND + 0.15)));
        let end = v3_add(blade.tip, v3_mul(axis, ahead + 0.01));
        let hit = ray_surface_stab(&sq, start, end)?;
        let normal = unit3(hit.normal)?;
        if -dot3(normal, axis) < FACE {
            return None;
        }
        let deep = dot3(sub3(free, hit.pos), axis);
        let shown = dot3(sub3(blade.tip, hit.pos), axis);
        let req_enter = if speed >= SPEED { ENTER } else { LEAN };
        if shown > BEHIND || deep < req_enter {
            return None;
        }
        let mat_name = CName(hit.material_cname).text().to_string();
        let spec = stab_material_of(&mat_name);
        let room = spec.depth * if blade.is_knife { KNIFE_FACTOR } else { 1.0 };
        if room < MIN_ROOM {
            return None;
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
                if len3(off) < 0.25 {
                    st.fix = v3_add(st.fix, v3_mul(off, FIX));
                    let far = len3(st.fix);
                    if far > MAX_FIX {
                        st.fix = v3_mul(st.fix, MAX_FIX / far);
                    }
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
        if st.depth < KEEP {
            return None;
        }
        Some(LeaveSpec {
            entity: st.entity.clone(),
            bone: None,
            in_body: false,
            entry: st.entry,
            axis: st.axis,
            depth: st.depth,
            sink: (st.room - st.depth).clamp(0.0, 0.2),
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
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        let a = v3_add(entry, v3_mul(normal, 0.06));
        let b = v3_add(entry, v3_mul(normal, -0.06));
        if ray_surface_stab(&sq, a, b).is_some() {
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
