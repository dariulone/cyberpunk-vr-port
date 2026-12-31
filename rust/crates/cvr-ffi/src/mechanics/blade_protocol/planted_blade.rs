//! 1:1 native Rust port of Blade Protocol VR 0.9.33 (`planted_blade.lua`):
//! - Weapon mesh signature `(comp_name, mesh_hash, appearance_hash)` for reliable copy matching.
//! - `veto_stow` (`3.45 s` real-weapon mesh visibility defense + holster echo hide, `planted_blade.lua:104-156`)
//!   preventing stow animation flicker when a hand leaves/re-engages a planted or balancing blade.
//! - Planted-in-surface / planted-in-wall persistence state cooperating directly with `surface_stab.rs`,
//!   `blade_push.rs`, `katana.rs`, and CyberpunkVRPort's native `holster.rs` copy handoff (preserving native grips).

use super::balance::{qinv, qnorm, DropShape, Pose, Q_ID};
use super::blade_push::{self, PushState};
use super::surface_stab::{LeaveSpec, SurfaceStabState, WatchStatus};
use super::{len3, play_haptic, qmul, qrot, raycast_group, sub3, v3_add, v3_mul, TraceHit};
use crate::mechanics::blade::pierce::{self, LeftWatch};
use crate::mechanics::holster;
use crate::mechanics::lobby_rtti::{self as rt, A};
use crate::mechanics::menu_rt as r;
use cvr_rig::vrik::cyberware_natives::HandWorldSnapshot;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

// Leaf lock-free / leaf-mutex bridge cooperating with `katana.rs` & `holster.rs` (zero lock inversion!)
static EMBEDDED_ITEM_KEY: AtomicU64 = AtomicU64::new(0);
static EMBEDDED_ACTIVE: AtomicBool = AtomicBool::new(false);
static EMBEDDED_REAL: AtomicBool = AtomicBool::new(false);
static EMBEDDED_ABORT_KEY: AtomicU64 = AtomicU64::new(0);
static EMBEDDED_POSE: Mutex<Option<(u64, [f64; 3], [f64; 4])>> = Mutex::new(None);

struct EmbeddedHandoffCopy(Option<(u64, Handle)>);
// SAFETY: engine Handles created & consumed strictly on game main thread.
unsafe impl Send for EmbeddedHandoffCopy {}
static EMBEDDED_HANDOFF_COPY: Mutex<EmbeddedHandoffCopy> = Mutex::new(EmbeddedHandoffCopy(None));

struct EmbeddedReal(Option<(u64, WeakHandle, ([f64; 3], [f64; 4]))>);
// SAFETY: engine WeakHandles created, locked & dropped strictly on game main thread.
unsafe impl Send for EmbeddedReal {}
static EMBEDDED_REAL_ENT: Mutex<EmbeddedReal> = Mutex::new(EmbeddedReal(None));

#[inline]
pub fn embedded_item_key() -> Option<u64> {
    let k = EMBEDDED_ITEM_KEY.load(Relaxed);
    (k != 0).then_some(k)
}

#[inline]
pub fn is_embedded_active() -> bool {
    EMBEDDED_ACTIVE.load(Relaxed)
}

#[inline]
pub fn is_embedded_real() -> bool {
    EMBEDDED_REAL.load(Relaxed)
}

/// The planted blade itself, 0 when there is none or a holster copy stands for it.
pub(super) fn embedded_real_ptr() -> usize {
    if !is_embedded_real() {
        return 0;
    }
    let real = EMBEDDED_REAL_ENT.lock().ok().and_then(|g| g.0.as_ref().map(|(_, w, _)| w.lock()));
    real.map_or(0, |w| w.instance as usize)
}

pub fn embedded_world_pose() -> Option<([f64; 3], [f64; 4])> {
    EMBEDDED_POSE.lock().ok().and_then(|g| g.map(|(_, p, q)| (p, q)))
}

fn record_embedded_real(ik: u64, weapon: &Handle, home: Pose) {
    EMBEDDED_ABORT_KEY.store(0, Relaxed);
    if let Ok(mut g) = EMBEDDED_REAL_ENT.lock() {
        g.0 = Some((
            ik,
            WeakHandle::from_handle(weapon),
            (
                [f64::from(home.p[0]), f64::from(home.p[1]), f64::from(home.p[2])],
                [f64::from(home.q[0]), f64::from(home.q[1]), f64::from(home.q[2]), f64::from(home.q[3])],
            ),
        ));
    }
}

fn take_embedded_real(ik: u64) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
    let entry = EMBEDDED_REAL_ENT.lock().ok().and_then(|mut g| {
        if g.0.as_ref().is_some_and(|(k, _, _)| *k == ik) {
            g.0.take()
        } else {
            None
        }
    })?;
    let fw = entry.1.lock();
    (!fw.is_null()).then_some((fw, entry.2))
}

pub(super) fn handoff_visual_copy(item_key: u64, copy_ent: Handle) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
    if EMBEDDED_ITEM_KEY.load(Relaxed) != item_key || item_key == 0 {
        return None;
    }
    if let Ok(mut g) = EMBEDDED_HANDOFF_COPY.lock() {
        g.0 = Some((item_key, copy_ent));
    }
    EMBEDDED_REAL.store(false, Relaxed);
    take_embedded_real(item_key)
}

pub(super) fn abort_visual_for_swap(item_key: u64) -> Option<(Handle, ([f64; 3], [f64; 4]))> {
    if EMBEDDED_ITEM_KEY.load(Relaxed) != item_key || item_key == 0 {
        return None;
    }
    EMBEDDED_ABORT_KEY.store(item_key, Relaxed);
    EMBEDDED_REAL.store(false, Relaxed);
    take_embedded_real(item_key)
}

/// The hands that would take the planted blade if they closed.
static IN_REACH: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
fn note_reach(hands: [bool; 2]) {
    for (flag, on) in IN_REACH.iter().zip(hands) {
        flag.store(on, Relaxed);
    }
}
pub fn in_reach(side: usize) -> bool {
    side < 2 && IN_REACH[side].load(Relaxed)
}

fn publish_embedded_bridge(ik: u64, pose: Option<Pose>, is_real: bool) {
    EMBEDDED_ITEM_KEY.store(ik, Relaxed);
    EMBEDDED_ACTIVE.store(ik != 0, Relaxed);
    EMBEDDED_REAL.store(ik != 0 && is_real, Relaxed);
    if let Ok(mut g) = EMBEDDED_POSE.lock() {
        *g = if ik != 0 {
            pose.map(|p| {
                (
                    ik,
                    [f64::from(p.p[0]), f64::from(p.p[1]), f64::from(p.p[2])],
                    [f64::from(p.q[0]), f64::from(p.q[1]), f64::from(p.q[2]), f64::from(p.q[3])],
                )
            })
        } else {
            None
        };
    }
    if ik == 0 {
        note_reach([false; 2]);
        if let Ok(mut g) = EMBEDDED_HANDOFF_COPY.lock() {
            g.0 = None;
        }
        if let Ok(mut g) = EMBEDDED_REAL_ENT.lock() {
            g.0 = None;
        }
        EMBEDDED_ABORT_KEY.store(0, Relaxed);
    }
}

fn restore_or_cleanup_embedded(player: &Handle, cur_weapon_ik: u64, emb: &EmbeddedSurfaceBlade) {
    if emb.visual_copy.is_some() {
        if emb.item_id != [0, 0] {
            holster::abort_flight(&emb.item_id);
        }
        return;
    }
    let ent = emb.entity.lock();
    if ent.is_null() || player.is_null() {
        return;
    }
    let slots = crate::mechanics::gun_flight::slot_component(player);
    let attached = !slots.is_null()
        && crate::mechanics::gun_flight::attach_to_hand(&ent, &slots, emb.home_side);
    if attached {
        let root = holster::root_of(&ent);
        if !root.is_null() {
            let _ = crate::mechanics::gun_flight::set_local(
                &root,
                [
                    f64::from(emb.home_local.p[0]),
                    f64::from(emb.home_local.p[1]),
                    f64::from(emb.home_local.p[2]),
                ],
                [
                    f64::from(emb.home_local.q[0]),
                    f64::from(emb.home_local.q[1]),
                    f64::from(emb.home_local.q[2]),
                    f64::from(emb.home_local.q[3]),
                ],
            );
        }
        if cur_weapon_ik != emb.item_key {
            holster::holster_melee(player);
        }
    } else {
        holster::holster_melee(player);
    }
}

pub const KEEP_TTL: f64 = 0.5;
pub const DRAW_WAIT: f64 = 2.5;
pub const VETO_STOW_SECS: f64 = 3.45;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MeshKey {
    pub name_hash: u64,
    pub mesh_hash: u64,
    pub look_hash: u64,
}

/// Extract the immutable mesh signature of an entity (`planted_blade.lua:30-39, 89-92`).
pub fn mesh_signature(entity: &Handle) -> Option<HashSet<MeshKey>> {
    if entity.is_null() {
        return None;
    }
    let mut keys = HashSet::new();
    for &[inst, _] in unsafe { crate::anim_lookup::components(entity.instance as usize) } {
        if inst == 0 {
            continue;
        }
        let h = unsafe { Handle::from_instance(inst as *mut _) };
        if h.is_null() || (!r::is_a(&h, "entMeshComponent") && !r::is_a(&h, "entSkinnedMeshComponent")) {
            continue;
        }
        let mesh_hash = rt::field(&h, "mesh")
            .map(|f| unsafe { *(f.ptr as *const u64) })
            .unwrap_or(0);
        if mesh_hash == 0 {
            continue;
        }
        let name_hash = rt::field(&h, "name")
            .map(|f| unsafe { *(f.ptr as *const u64) })
            .unwrap_or(0);
        let look_hash = rt::field(&h, "meshAppearance")
            .map(|f| unsafe { *(f.ptr as *const u64) })
            .unwrap_or(0);
        keys.insert(MeshKey { name_hash, mesh_hash, look_hash });
    }
    (!keys.is_empty()).then_some(keys)
}

/// Exact `planted_blade.lua:94-99`: every mesh key in `keys` exists on `weapon`.
pub fn signature_matches(keys: &HashSet<MeshKey>, weapon_keys: &HashSet<MeshKey>) -> bool {
    !keys.is_empty() && keys.iter().all(|k| weapon_keys.contains(k))
}

struct DrawnGuard {
    weapon_eid: u64,
    weapon: WeakHandle,
    real_meshes: Vec<WeakHandle>,
    echo_meshes: Vec<WeakHandle>,
    since: f64,
    until: Option<f64>,
}

/// A blade currently left embedded in a static world surface or moving entity (`surface_stab.leave`).
pub struct EmbeddedSurfaceBlade {
    pub entity: WeakHandle,
    pub visual_copy: Option<Handle>,
    pub item_id: [u64; 2],
    pub item_key: u64,
    pub support: Option<WeakHandle>,
    /// The bone that carries it, with its slots component, when it is in someone.
    pub bone: Option<(WeakHandle, u64)>,
    pub in_body: bool,
    /// How much further it goes by itself, m.
    pub sink: f32,
    pub lp: [f32; 3],
    pub lq: [f32; 4],
    pub out_local: [f32; 3],
    pub shape: DropShape,
    pub depth: f32,
    /// Where it went in, in the frame of what carries it.
    pub wound: [f32; 3],
    pub push: Option<PushState>,
    pub home_side: usize,
    pub home_local: Pose,
    pub side: usize,
    pub asked_at: Option<f64>,
    pub asked_side: usize,
    pub handoff_left_hand: bool,
}

fn bone_frame(slots: &WeakHandle, bone: u64) -> Option<Pose> {
    let slots = slots.lock();
    let f = (!slots.is_null()).then(|| crate::blade_natives::slot_frame(slots.instance, bone))??;
    Some(Pose { p: f.position(), q: qnorm(f.orientation())? })
}

/// The blade is no longer planted: `lost`, or back in a hand.
fn give_up(stab: &mut SurfaceStabState, player: &Handle, emb: &EmbeddedSurfaceBlade, lost: bool, now: f64) {
    if emb.in_body {
        pierce::left_ended(!lost);
    } else {
        stab.withdraw(player, lost, now);
    }
}

impl EmbeddedSurfaceBlade {
    /// From now on it goes with this bone.
    fn follow(&mut self, slots: WeakHandle, bone: u64) -> bool {
        let Some((wp, frame)) = self.world_pose().zip(bone_frame(&slots, bone)) else { return false };
        let (out, back) = (self.support_frame().map_or(self.out_local, |f| qrot(f.q, self.out_local)), qinv(frame.q));
        if let Some(was) = self.support_frame() {
            self.wound = qrot(back, sub3(v3_add(was.p, qrot(was.q, self.wound)), frame.p));
        }
        self.lp = qrot(back, sub3(wp.p, frame.p));
        self.lq = qmul(back, wp.q);
        self.out_local = qrot(back, out);
        self.bone = Some((slots, bone));
        self.push = None;
        true
    }

    /// In someone: where it went in, along what, and how deep it is.
    pub fn in_wound(&self) -> Option<([f32; 3], [f32; 3], f32)> {
        let f = self.in_body.then(|| self.support_frame())??;
        Some((v3_add(f.p, qrot(f.q, self.wound)), v3_mul(qrot(f.q, self.out_local), -1.0), self.depth))
    }

    fn support_frame(&self) -> Option<Pose> {
        if let Some((slots, bone)) = &self.bone {
            return bone_frame(slots, *bone);
        }
        let Some(ref sup) = self.support else {
            return Some(Pose { p: [0.0; 3], q: Q_ID });
        };
        let h = sup.lock();
        if h.is_null() {
            return None;
        }
        let p = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldPosition", &[]).ok()?;
        let q = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldOrientation", &[]).ok()?;
        let q4 = qnorm(q)?;
        Some(Pose { p: [p[0], p[1], p[2]], q: q4 })
    }

    pub fn world_pose(&self) -> Option<Pose> {
        let frame = self.support_frame()?;
        Some(Pose {
            p: v3_add(frame.p, qrot(frame.q, self.lp)),
            q: qmul(frame.q, self.lq),
        })
    }
}

#[derive(Default)]
pub struct PlantedBladeState {
    drawn: Option<DrawnGuard>,
    pub embedded: Option<EmbeddedSurfaceBlade>,
    pub embedded_count: u32,
    /// It fell from a body on this frame: `katana` has it from now on.
    pub fallen: Option<EmbeddedSurfaceBlade>,
    /// This hand pulled it out on this frame: `katana` seats it there.
    pub taken: Option<(EmbeddedSurfaceBlade, usize)>,
    /// The same for a blade the game had to draw again: where it was in its wound, and as a whole.
    pub redrawn: Option<(([f32; 3], [f32; 3], f32), Pose, usize)>,
    pub last_pose: Option<Pose>,
}

impl PlantedBladeState {
    #[inline]
    pub fn is_embedded(&self) -> bool {
        self.embedded.is_some()
    }
    /// The weapon the player has out is the planted one: any other works as usual meanwhile.
    pub fn holds(&self, weapon: &Handle) -> bool {
        self.embedded.as_ref().is_some_and(|e| {
            e.visual_copy.is_none() && (weapon.is_null() || e.entity.lock().instance == weapon.instance)
        })
    }

    pub fn reset(&mut self) {
        self.drawn = None;
        if let Some(emb) = self.embedded.take() {
            if emb.in_body {
                pierce::left_ended(false);
            }
            if emb.visual_copy.is_some() && emb.item_id != [0, 0] {
                holster::abort_flight(&emb.item_id);
            }
        }
        publish_embedded_bridge(0, None, false);
    }

    /// Record currently visible meshes on the real equipped weapon (`planted_blade.lua:104-121`).
    pub fn remember_drawn(&mut self, weapon_eid: u64, weapon: &Handle, echo_copy: Option<&Handle>) -> bool {
        if weapon.is_null() || weapon_eid == 0 {
            return false;
        }
        if self.drawn.as_ref().is_some_and(|d| d.weapon_eid == weapon_eid && d.until.is_some()) {
            return true;
        }
        self.drawn = None;
        let collect_meshes = |ent: &Handle, only_enabled: bool| -> Vec<WeakHandle> {
            let mut out = Vec::new();
            for &[inst, _] in unsafe { crate::anim_lookup::components(ent.instance as usize) } {
                if inst == 0 {
                    continue;
                }
                let h = unsafe { Handle::from_instance(inst as *mut _) };
                if h.is_null() || (!r::is_a(&h, "entMeshComponent") && !r::is_a(&h, "entSkinnedMeshComponent")) {
                    continue;
                }
                let mh = rt::field(&h, "mesh")
                    .map(|f| unsafe { *(f.ptr as *const u64) })
                    .unwrap_or(0);
                if mh == 0 {
                    continue;
                }
                if !only_enabled || r::b(&h, "IsEnabled", &[]) {
                    out.push(WeakHandle::from_handle(&h));
                }
            }
            out
        };
        let real_meshes = collect_meshes(weapon, true);
        if real_meshes.is_empty() {
            return false;
        }
        let echo_meshes = echo_copy
            .filter(|c| !c.is_null())
            .map(|c| collect_meshes(c, false))
            .unwrap_or_default();
        self.drawn = Some(DrawnGuard {
            weapon_eid,
            weapon: WeakHandle::from_handle(weapon),
            real_meshes,
            echo_meshes,
            since: 0.0,
            until: None,
        });
        true
    }

    /// Start the `3.45 s` real-weapon visibility defense (`planted_blade.lua:149-156`).
    pub fn veto_stow(&mut self, weapon_eid: u64, now: f64) -> bool {
        if let Some(d) = self.drawn.as_mut() {
            if d.weapon_eid == weapon_eid {
                d.since = now;
                d.until = Some(now + VETO_STOW_SECS);
                return self.restore_drawn(weapon_eid, now);
            }
        }
        false
    }

    /// Enforce visible real weapon + hidden echo copy during active `veto_stow` window (`planted_blade.lua:133-147`).
    pub fn restore_drawn(&mut self, weapon_eid: u64, now: f64) -> bool {
        let Some(d) = self.drawn.as_mut() else {
            return false;
        };
        let Some(until) = d.until else {
            return false;
        };
        if d.weapon_eid != weapon_eid || now < d.since || d.weapon.lock().is_null() {
            self.drawn = None;
            return false;
        }
        if now > until {
            d.until = None;
            return false;
        }
        for w in &d.real_meshes {
            let c = w.lock();
            if !c.is_null() && !r::b(&c, "IsEnabled", &[]) {
                rt::call(&c, "Toggle", &[A::B(true)]);
            }
        }
        for w in &d.echo_meshes {
            let c = w.lock();
            if !c.is_null() && r::b(&c, "IsEnabled", &[]) {
                rt::call(&c, "Toggle", &[A::B(false)]);
            }
        }
        true
    }

    /// Plant a detached weapon entity into the surface described by `spec`, computing local pose & push axis.
    #[allow(clippy::too_many_arguments)]
    pub fn plant_in_surface(
        &mut self,
        entity: &Handle,
        world_pose: Pose,
        item_id: [u64; 2],
        item_key: u64,
        shape: DropShape,
        home_side: usize,
        home_local: Pose,
        side: usize,
        spec: LeaveSpec,
    ) -> bool {
        if entity.is_null() {
            return false;
        }
        let bone = spec.bone.as_ref().map(|(slots, bone)| bone_frame(slots, *bone));
        let frame = match spec.entity.as_ref() {
            // Without its bone it falls, at the next look.
            _ if bone.is_some() => bone.flatten().unwrap_or_default(),
            None => Pose { p: [0.0; 3], q: Q_ID },
            Some(wh) => {
                let h = wh.lock();
                if h.is_null() {
                    return false;
                }
                let Ok(p) = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldPosition", &[]) else {
                    return false;
                };
                let Ok(q) = crate::mechanics::belt::m::<[f32; 4]>(&h, "GetWorldOrientation", &[]) else {
                    return false;
                };
                let Some(q4) = qnorm(q) else { return false };
                Pose { p: [p[0], p[1], p[2]], q: q4 }
            }
        };
        let back = qinv(frame.q);
        // Keep exact world release pose on frame 0 (never teleport forward by full `spec.sink`).
        let lp = qrot(back, sub3(world_pose.p, frame.p));
        let lq = qmul(back, world_pose.q);
        let out_local = qrot(back, v3_mul(spec.axis, -1.0));
        self.last_pose = Some(world_pose);
        record_embedded_real(item_key, entity, home_local);
        publish_embedded_bridge(item_key, Some(world_pose), true);
        self.embedded = Some(EmbeddedSurfaceBlade {
            entity: WeakHandle::from_handle(entity),
            visual_copy: None,
            item_id,
            item_key,
            support: spec.entity,
            bone: spec.bone,
            in_body: spec.in_body,
            sink: spec.sink,
            lp,
            lq,
            out_local,
            shape,
            depth: spec.depth,
            wound: qrot(back, sub3(spec.entry, frame.p)),
            push: None,
            home_side,
            home_local,
            side,
            asked_at: None,
            asked_side: side,
            handoff_left_hand: false,
        });
        self.embedded_count += 1;
        true
    }

    /// Update any blade left embedded in a surface: follow moving support, apply `blade_push` hand collisions/wall vibration,
    /// monitor surface support (`surface_stab.watch`), and handle re-grab pickup (`DrawItemRequest`).
    #[allow(clippy::too_many_arguments)]
    pub fn tick_embedded(
        &mut self,
        player: &Handle,
        player_pos: [f32; 3],
        cur_weapon_ik: u64,
        weapon_side: usize,
        snap: &HandWorldSnapshot,
        grips: [f32; 2],
        stab: &mut SurfaceStabState,
        dt: f32,
        now: f64,
    ) -> bool {
        let Some(mut emb) = self.embedded.take() else {
            publish_embedded_bridge(0, None, false);
            return false;
        };
        if EMBEDDED_ABORT_KEY.load(Relaxed) == emb.item_key && emb.item_key != 0 {
            EMBEDDED_ABORT_KEY.store(0, Relaxed);
            give_up(stab, player, &emb, true, now);
            publish_embedded_bridge(0, None, false);
            return false;
        }
        let handed = EMBEDDED_HANDOFF_COPY.lock().ok().and_then(|mut g| {
            if g.0.as_ref().is_some_and(|(k, _)| *k == emb.item_key) {
                g.0.take().map(|(_, ent)| ent)
            } else {
                None
            }
        });
        if let Some(copy) = handed {
            emb.visual_copy = Some(copy);
            emb.handoff_left_hand = false;
        }
        // Non-holster weapon swap (weapon wheel / hotkey): hand off cleanly to holster copy if available!
        if emb.visual_copy.is_none() && emb.item_key != 0 && cur_weapon_ik != emb.item_key {
            if let Some(wp) = emb.world_pose() {
                if let Some(copy) = holster::handoff_copy_for(
                    emb.item_key,
                    [f64::from(wp.p[0]), f64::from(wp.p[1]), f64::from(wp.p[2])],
                    [f64::from(wp.q[0]), f64::from(wp.q[1]), f64::from(wp.q[2]), f64::from(wp.q[3])],
                ) {
                    if let Some((fw, hold)) = take_embedded_real(emb.item_key) {
                        crate::mechanics::gun_flight::restore_real_weapon(&fw, player, hold);
                    }
                    emb.visual_copy = Some(copy);
                    emb.handoff_left_hand = true;
                } else {
                    restore_or_cleanup_embedded(player, cur_weapon_ik, &emb);
                    give_up(stab, player, &emb, true, now);
                    publish_embedded_bridge(0, None, false);
                    return false;
                }
            }
        }

        let ent = if let Some(ref copy) = emb.visual_copy {
            copy.clone()
        } else {
            emb.entity.lock()
        };
        if ent.is_null() {
            restore_or_cleanup_embedded(player, cur_weapon_ik, &emb);
            give_up(stab, player, &emb, true, now);
            publish_embedded_bridge(0, None, false);
            return false;
        }
        // Track whether the player switched away and later re-equipped this weapon manually or via pickup.
        if emb.visual_copy.is_some() {
            if cur_weapon_ik != emb.item_key {
                emb.handoff_left_hand = true;
            } else if emb.asked_at.is_some() || emb.handoff_left_hand {
                if emb.item_id != [0, 0] {
                    holster::abort_flight(&emb.item_id);
                }
                if emb.asked_at.is_some() && emb.asked_side == weapon_side {
                    self.redrawn = emb.in_wound().zip(emb.world_pose()).map(|(wound, wp)| (wound, wp, weapon_side));
                }
                give_up(stab, player, &emb, emb.asked_at.is_none(), now);
                publish_embedded_bridge(0, None, false);
                return false;
            }
        }
        if emb.asked_at.is_some_and(|t| (now - t) > DRAW_WAIT) {
            restore_or_cleanup_embedded(player, cur_weapon_ik, &emb);
            give_up(stab, player, &emb, true, now);
            publish_embedded_bridge(0, None, false);
            return false;
        }

        // Watch support surface integrity (`surface_stab.lua:249-260`); never orphan the real weapon mid-air!
        let kept = if emb.in_body {
            match pierce::left_watch() {
                LeftWatch::InPlace => WatchStatus::Held,
                LeftWatch::Follows(slots, bone) if emb.follow(slots.clone(), bone) => WatchStatus::Held,
                _ => WatchStatus::Loose,
            }
        } else {
            stab.watch(player_pos, now)
        };
        if emb.in_body && (matches!(kept, WatchStatus::Loose | WatchStatus::Gone) || emb.support_frame().is_none()) {
            // Nobody carries it any more: it falls, it does not go back to its holster by itself.
            give_up(stab, player, &emb, true, now);
            publish_embedded_bridge(0, None, false);
            self.fallen = Some(emb);
            return true;
        }
        match kept {
            WatchStatus::Loose | WatchStatus::Gone => {
                restore_or_cleanup_embedded(player, cur_weapon_ik, &emb);
                give_up(stab, player, &emb, true, now);
                publish_embedded_bridge(0, None, false);
                return false;
            }
            WatchStatus::Held => {}
        }

        let Some(frame) = emb.support_frame() else {
            restore_or_cleanup_embedded(player, cur_weapon_ik, &emb);
            give_up(stab, player, &emb, true, now);
            publish_embedded_bridge(0, None, false);
            return false;
        };

        if emb.sink > 0.0 && emb.push.is_none() {
            let step = emb.sink.min(dt);
            emb.sink -= step;
            emb.lp = v3_add(emb.lp, v3_mul(emb.out_local, -step));
            emb.depth += step;
        }
        let (head, pinned) = if emb.in_body { pierce::left_meets() } else { (false, true) };
        // Run 1:1 `blade_push.lua` hand push & wall vibration spring on the embedded handle!
        let sq = crate::mechanics::game_system("GetSpatialQueriesSystem");
        if let Some(ev) = blade_push::tick_planted_push(
            &mut emb.push,
            emb.lp,
            emb.lq,
            emb.out_local,
            &emb.shape,
            emb.depth,
            head,
            pinned,
            frame.p,
            frame.q,
            snap,
            grips,
            dt,
            |a, b| {
                let mut tr = TraceHit::default();
                raycast_group(&sq, a, b, "Static", true, false, &mut tr).then_some(tr.pos)
            },
        ) {
            emb.lp = ev.pose.p;
            emb.lq = ev.pose.q;
            emb.out_local = ev.out_local;
            emb.depth = ev.depth;
            if emb.in_body {
                emb.wound = qrot(qinv(frame.q), sub3(ev.entry, frame.p));
                pierce::left_pushed(&ev);
            }
        }

        // Place entity at updated world pose and refresh bridge.
        let wp_opt = emb.world_pose();
        self.last_pose = wp_opt;
        if let Some(wp) = wp_opt {
            let _ = crate::mechanics::gun_flight::place(
                &ent,
                [f64::from(wp.p[0]), f64::from(wp.p[1]), f64::from(wp.p[2])],
                [f64::from(wp.q[0]), f64::from(wp.q[1]), f64::from(wp.q[2]), f64::from(wp.q[3])],
            );
            // Re-grab check: closing grip within 0.28 m of handle pulls the blade out!
            if emb.asked_at.is_none() && snap.valid {
                let busy = cur_weapon_ik != 0 && cur_weapon_ik != emb.item_key;
                let handle_mid = v3_add(wp.p, qrot(wp.q, v3_mul(v3_add(emb.shape.pommel, emb.shape.handle[1]), 0.5)));
                let near = [0, 1].map(|side| {
                    !(busy && side == weapon_side)
                        && snap.hand_valid[side]
                        && len3(sub3(snap.hand_world_pos[side], handle_mid)) <= 0.28
                });
                note_reach(near);
                for side in 0..2 {
                    if near[side] && grips[side] >= 0.60 {
                        if let Some(ref mut ps) = emb.push {
                            ps.grabbed();
                        }
                        if emb.visual_copy.is_none() && cur_weapon_ik == emb.item_key {
                            // Still the real equipped weapon: it goes to the hand that pulls.
                            give_up(stab, player, &emb, false, now);
                            publish_embedded_bridge(0, None, false);
                            // Until the next frame, when the hand holds it.
                            note_reach([side == 0, side == 1]);
                            play_haptic(if side == 0 { 1 } else { 2 }, 0.70, 45.0);
                            self.taken = Some((emb, side));
                            return true;
                        } else if emb.item_id != [0, 0] {
                            let _ = holster::request_draw_item_id(player, emb.item_id);
                            emb.asked_at = Some(now);
                            emb.asked_side = side;
                            play_haptic(if side == 0 { 1 } else { 2 }, 0.70, 45.0);
                        }
                        break;
                    }
                }
            }
        }

        publish_embedded_bridge(emb.item_key, wp_opt, emb.visual_copy.is_none());
        self.embedded = Some(emb);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_on_the_handle_of_a_planted_blade_takes_it_before_a_holster() {
        let claims = super::super::katana::hand_claims_grip;
        note_reach([false, true]);
        assert!(!claims(0) && claims(1));
        publish_embedded_bridge(0, None, false);
        assert!(!claims(1), "it is gone");
    }

    #[test]
    fn signature_matching_requires_subset_of_weapon_meshes() {
        let k1 = MeshKey { name_hash: 1, mesh_hash: 100, look_hash: 10 };
        let k2 = MeshKey { name_hash: 2, mesh_hash: 200, look_hash: 20 };
        let k3 = MeshKey { name_hash: 3, mesh_hash: 300, look_hash: 30 };
        let mut copy_sig = HashSet::new();
        copy_sig.insert(k1.clone());
        let mut weapon_sig = HashSet::new();
        weapon_sig.insert(k1);
        weapon_sig.insert(k2);
        assert!(signature_matches(&copy_sig, &weapon_sig));
        copy_sig.insert(k3);
        assert!(!signature_matches(&copy_sig, &weapon_sig));
        assert!(!signature_matches(&HashSet::new(), &weapon_sig));
    }
}
