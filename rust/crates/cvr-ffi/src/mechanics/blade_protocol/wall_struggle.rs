//! Bit-for-bit Rust port of Blade Protocol VR 0.9.33 (`d0aad66`) `wall_struggle.lua`
//! plus PhysX wall corpse-pin handoff (`bp_blade::request_corpse_pin`).
//!
//! When a living human enemy is pinned to a wall by a blade:
//! - Computes strength & stamina limit from archetype (`elite`, `heavy`), HP %, blade depth & free arms.
//! - Animates bilateral hand reach/grip onto the blade, head gaze, torso yaw twist, elbow/wrist limits,
//!   and 24 finger phalanges via `cvr_rig::vrik::body_pose::set_wall_pose`.
//! - Stows the enemy's right-hand weapon (`AttachmentSlots.WeaponRight`) so their right hand grips the
//!   blade empty-handed, and restores it cleanly on non-lethal release.
//! - Feeds organic struggle strain (`[sway, forward, sink]`) into `body_lean` so hips/legs heave & sag.
//! - Hands off to native PhysX `PxD6Joint` `CorpsePin` (`bp_blade::request_corpse_pin`) when the wall-pinned
//!   enemy dies so the corpse stays physically nailed to the wall!

use super::{dot3, norm3, qrot, sub3};
use crate::mechanics::lobby_rtti::{self as rt, Val, A};
use crate::mechanics::menu_rt as r;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use red4ext_abi::tweakdbid;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static WALL_ACTIVE_EID: AtomicU64 = AtomicU64::new(0);
static WALL_RESISTANCE_BITS: AtomicU32 = AtomicU32::new(0);
static WALL_LIMIT_BITS: AtomicU32 = AtomicU32::new(0);

/// How long this person struggles against a wall before breaking free, s.
pub fn limit_for(eid: u64) -> Option<f64> {
    is_active_for(eid).then(|| f64::from(f32::from_bits(WALL_LIMIT_BITS.load(Ordering::Relaxed))))
}

#[inline]
pub fn is_active_for(eid: u64) -> bool {
    eid != 0 && WALL_ACTIVE_EID.load(Ordering::Relaxed) == eid
}

/// Lock-free live struggle drag resistance (`0.0..~0.4`) for `blade/pierce.rs` while `eid` struggles against a wall.
#[inline]
pub fn current_resistance_for(eid: u64) -> f32 {
    if eid != 0 && WALL_ACTIVE_EID.load(Ordering::Relaxed) == eid {
        f32::from_bits(WALL_RESISTANCE_BITS.load(Ordering::Relaxed))
    } else {
        0.0
    }
}

#[inline]
fn sat(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

#[inline]
fn ease(x: f32) -> f32 {
    let s = sat(x);
    s * s * (3.0 - 2.0 * s)
}

#[derive(Clone, Copy, Debug)]
pub struct WallProfile {
    pub power: f32,
    pub limit: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct WallSample {
    pub left: f32,
    pub right: f32,
    pub effort: f32,
    pub look: f32,
    pub sink: f32,
    pub sway: f32,
    pub forward: f32,
    pub slide: f32,
}

/// Exact `wall_struggle.lua:7-12`: estimate strength & struggle duration limit from target profile.
pub fn profile(elite: bool, heavy: bool, health_pct: f32, depth: f32, hands: i32) -> WallProfile {
    let mut power = (1.0 + if elite { 0.20 } else { 0.0 } + if heavy { 0.17 } else { 0.0 })
        * (0.66 + 0.34 * sat(health_pct / 100.0));
    power *= 0.72 + 0.14 * hands as f32;
    let limit = ((6.4 + 4.8 * depth.min(0.65)) / power).clamp(4.5, 12.0);
    WallProfile { power, limit }
}

/// Exact `wall_struggle.lua:14-32`: real-time struggle curve (shock, 2-hand grab stagger, cyclic effort, fatigue).
pub fn sample(
    prof: WallProfile,
    left_ok: bool,
    right_ok: bool,
    t: f32,
    pull: bool,
    dying_elapsed: Option<f32>,
) -> WallSample {
    let fatigue = sat(t / prof.limit);
    let phase = (t - 1.10).max(0.0) * (3.85 + 0.80 * prof.power) * (1.0 - 0.18 * fatigue);
    let cycle = 0.5 - 0.5 * phase.cos();
    let fade = if let Some(dying) = dying_elapsed {
        1.0 - ease((dying - 1.35) / 0.94)
    } else {
        1.0 - ease((t - prof.limit + 0.30) / 0.30)
    };
    let effort = sat(cycle * cycle * (1.0 - 0.45 * fatigue) + if pull { 0.55 } else { 0.0 }) * fade;
    let breath = (t * 5.2).sin() * 0.007;
    let shock = (core::f32::consts::PI * sat(t / 0.58)).sin();
    let first = ease((t - 0.30) / 0.65) * fade;
    let second = ease((t - 0.66) / 0.72) * fade;
    WallSample {
        left: if left_ok { first } else { 0.0 },
        right: if right_ok {
            if left_ok { second } else { first }
        } else {
            0.0
        },
        effort,
        look: sat(ease(t / 0.45) * (0.84 - 0.50 * effort + 0.10 * cycle)) * fade,
        sink: -(shock * 0.076 + effort * 0.060 + fatigue * 0.038 + breath) * fade,
        sway: (0.018 * (phase * 0.5).sin() + 0.003 * (t * 38.0).sin() * effort) * fade,
        forward: (0.057 * effort + breath) * fade,
        slide: effort * 0.035 + 0.0025 * (t * 31.0).sin() * effort,
    }
}

fn injured(npc: &Handle, side_suffix: &str) -> bool {
    let ses = crate::mechanics::game_system("GetStatusEffectSystem");
    if ses.is_null() {
        return false;
    }
    let eid = crate::mechanics::melee::entity_id(npc);
    if eid == 0 {
        return false;
    }
    for kind in ["CrippledArm", "CrippledHand", "DismemberedArm", "DismemberedHand"] {
        let name = format!("BaseStatusEffect.{kind}{side_suffix}");
        let tid = tweakdbid::from_name(&name);
        if rt::call(&ses, "HasStatusEffect", &[A::P((&eid as *const u64).cast()), A::Name(tid)])
            .is_some_and(|o| Val::of(&o).bool())
        {
            return true;
        }
    }
    false
}

struct StowedWeapon {
    item_id: r::Id16,
    slot_tdb: u64,
    body_tdb: Option<u64>,
}

fn try_stow_right_weapon(npc: &Handle, draws: &mut u32) -> (Option<StowedWeapon>, &'static str) {
    let tx = crate::mechanics::game_system("GetTransactionSystem");
    if tx.is_null() {
        return (None, "empty");
    }
    let slot_tdb = tweakdbid::from_name("AttachmentSlots.WeaponRight");
    let item = rt::obj(&tx, "GetItemInSlot", &[A::H(npc), A::Name(slot_tdb)]);
    if item.is_null() {
        return (None, "empty");
    }
    let id = r::id16(&item, "GetItemID", &[]);
    if !rt::static_call("RPGManager", "IsItemWeapon", &[id.a()]).is_some_and(|o| Val::of(&o).bool()) {
        return (None, "protected");
    }
    let fists_ty = r::ev("gamedataItemType", "Wea_Fists");
    if rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(fists_ty)])
        .is_some_and(|o| Val::of(&o).bool())
    {
        return (None, "fists");
    }
    for prot in ["Cyb_StrongArms", "Cyb_MantisBlades", "Cyb_NanoWires", "Wea_HeavyMachineGun"] {
        let ty = r::ev("gamedataItemType", prot);
        if ty >= 0.0
            && rt::static_call("WeaponObject", "IsOfType", &[id.a(), A::N(ty)])
                .is_some_and(|o| Val::of(&o).bool())
        {
            return (None, "protected");
        }
    }
    if !rt::call(&tx, "HasItem", &[A::H(npc), id.a()]).is_some_and(|o| Val::of(&o).bool())
        || !rt::call(&tx, "HasItemInSlot", &[A::H(npc), A::Name(slot_tdb), id.a()])
            .is_some_and(|o| Val::of(&o).bool())
    {
        return (None, "unowned");
    }
    if *draws >= 3 {
        return (None, "repeated");
    }
    // Try body holster slot first (`AIActionTransactionSystem.GetItemsBodySlot`), else inventory unequip.
    let body_slot: Option<u64> = rt::static_call_outs("AIActionTransactionSystem", "GetItemsBodySlot", &[A::H(npc), id.a()], 1)
        .and_then(|(ok, outs)| {
            if !ok.as_ref().is_some_and(|o| Val::of(o).bool()) {
                return None;
            }
            let out = outs.first()?;
            let raw = unsafe { *(out.as_ptr() as *const u64) };
            (raw != 0).then_some(raw)
        });

    if let Some(body) = body_slot {
        let busy = !rt::obj(&tx, "GetItemInSlot", &[A::H(npc), A::Name(body)]).is_null()
            || rt::call(&tx, "IsSlotEmptySpawningItem", &[A::H(npc), A::Name(body)])
                .is_some_and(|o| Val::of(&o).bool())
            || !rt::call(&tx, "CanPlaceItemInSlot", &[A::H(npc), A::Name(body), id.a()])
                .is_some_and(|o| Val::of(&o).bool());
        if busy {
            return (None, "busy");
        }
        if rt::call(&tx, "ChangeItemToSlot", &[A::H(npc), A::Name(body), id.a()])
            .is_some_and(|o| Val::of(&o).bool())
        {
            *draws += 1;
            return (
                Some(StowedWeapon {
                    item_id: id,
                    slot_tdb,
                    body_tdb: Some(body),
                }),
                "stowed",
            );
        }
        return (None, "refused");
    }
    if rt::call(&tx, "RemoveItemFromSlot", &[A::H(npc), A::Name(slot_tdb), A::B(true)])
        .is_some_and(|o| Val::of(&o).bool())
    {
        *draws += 1;
        (
            Some(StowedWeapon {
                item_id: id,
                slot_tdb,
                body_tdb: None,
            }),
            "inventory",
        )
    } else {
        (None, "refused")
    }
}

fn try_restore_weapon(npc: &Handle, stowed: &StowedWeapon) -> bool {
    if npc.is_null() || !r::b(npc, "IsAttached", &[]) || r::b(npc, "IsDead", &[]) || r::b(npc, "IsRagdolling", &[]) {
        return false;
    }
    let tx = crate::mechanics::game_system("GetTransactionSystem");
    if tx.is_null() {
        return false;
    }
    if !rt::call(&tx, "HasItem", &[A::H(npc), stowed.item_id.a()]).is_some_and(|o| Val::of(&o).bool()) {
        return false;
    }
    if rt::call(&tx, "HasItemInSlot", &[A::H(npc), A::Name(stowed.slot_tdb), stowed.item_id.a()])
        .is_some_and(|o| Val::of(&o).bool())
    {
        return true;
    }
    if !rt::obj(&tx, "GetItemInSlot", &[A::H(npc), A::Name(stowed.slot_tdb)]).is_null()
        || rt::call(&tx, "IsSlotEmptySpawningItem", &[A::H(npc), A::Name(stowed.slot_tdb)])
            .is_some_and(|o| Val::of(&o).bool())
        || !rt::call(&tx, "CanPlaceItemInSlot", &[A::H(npc), A::Name(stowed.slot_tdb), stowed.item_id.a()])
            .is_some_and(|o| Val::of(&o).bool())
    {
        return false;
    }
    if let Some(body) = stowed.body_tdb {
        if !rt::call(&tx, "HasItemInSlot", &[A::H(npc), A::Name(body), stowed.item_id.a()])
            .is_some_and(|o| Val::of(&o).bool())
        {
            return false;
        }
        rt::call(&tx, "ChangeItemToSlot", &[A::H(npc), A::Name(stowed.slot_tdb), stowed.item_id.a()])
            .is_some_and(|o| Val::of(&o).bool())
    } else {
        if rt::call(&tx, "HasItemInAnySlot", &[A::H(npc), stowed.item_id.a()]).is_some_and(|o| Val::of(&o).bool()) {
            return false;
        }
        rt::call(&tx, "AddItemToSlot", &[A::H(npc), A::Name(stowed.slot_tdb), stowed.item_id.a(), A::B(true)])
            .is_some_and(|o| Val::of(&o).bool())
    }
}

struct ActiveStruggle {
    npc: WeakHandle,
    eid: u64,
    side: usize,
    profile: WallProfile,
    left_ok: bool,
    right_ok: bool,
    high: bool,
    offset: f32,
    started_at: f64,
    mortal_at: Option<f64>,
    recheck_at: f64,
    draws: u32,
    occupied: bool,
    failed: bool,
    stowed: Option<StowedWeapon>,
    resistance: f32,
    strain: Option<[f32; 3]>,
    last_wall_point: [f32; 3],
    last_axis: [f32; 3],
    last_bone_world: [f32; 3],
}

struct ActiveCorpsePin {
    eid: u64,
    npc: WeakHandle,
    started_at: f64,
}

#[derive(Default)]
pub struct WallStruggleManager {
    active: Option<ActiveStruggle>,
    corpse_pin: Option<ActiveCorpsePin>,
    pub struggle_count: u32,
    pub corpse_pin_count: u32,
}

impl WallStruggleManager {
    pub fn active_strain_for(&self, eid: u64) -> Option<[f32; 3]> {
        self.active
            .as_ref()
            .filter(|a| a.eid == eid)
            .and_then(|a| a.strain)
    }

    pub fn active_resistance(&self) -> f32 {
        self.active.as_ref().map_or(0.0, |a| a.resistance)
    }

    /// Tick active wall-pinned NPC struggle (`wall_struggle.lua`) & corpse wall-nail handoff (`bp_blade::request_corpse_pin`).
    pub fn tick(
        &mut self,
        snaps: &[Option<crate::mechanics::blade::pierce::PierceLeanSnapshot>; 2],
        now: f64,
    ) {
        // Check if active corpse pin expired, entity vanished, or its lodged blade was pulled out.
        if let Some(ref cp) = self.corpse_pin {
            let ent = cp.npc.lock();
            let rep = cvr_rig::vrik::physhands::bp_blade::request_corpse_pin(
                2,
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
            );
            let torn = rep[0] < 0.0 || rep[0] >= 3.0;
            let blade_still_lodged = crate::mechanics::blade::pierce::has_lodged_blade_in(cp.eid);
            if ent.is_null() || torn || !blade_still_lodged || (now - cp.started_at) > 45.0 {
                cvr_rig::vrik::physhands::bp_blade::request_corpse_pin(0, [0.0; 4], [0.0; 4], [0.0; 4]);
                self.corpse_pin = None;
            }
        }

        // Find any wall-pinned living NPC snapshot.
        let pinned_snap = snaps
            .iter()
            .flatten()
            .find(|s| s.wall_pinned && s.npc_eid != 0 && !s.npc.is_null());

        if let Some(sp) = pinned_snap {
            // If previously struggling NPC just died while wall-pinned -> hand off to PhysX CorpsePin!
            if sp.dead {
                if self.active.as_ref().is_some_and(|a| a.eid == sp.npc_eid) {
                    let wp = sp.wall_point.unwrap_or(sp.entry_world);
                    let ax = norm3(sp.axis_world);
                    let bone = sp.wound_world;
                    self.stop_active(true, "died");
                    self.begin_corpse_pin(&sp.npc, sp.npc_eid, wp, ax, bone, now);
                }
                return;
            }

            let need_start = self.active.as_ref().is_none_or(|a| a.eid != sp.npc_eid);
            if need_start {
                if self.active.is_some() {
                    self.stop_active(false, "switch");
                }
                self.start_for(sp, now);
            }

            if let Some(ref mut act) = self.active {
                if act.eid == sp.npc_eid && !act.failed {
                    self.tick_active(sp, now);
                }
            }
        } else if let Some(ref act) = self.active {
            // Only hand off to PhysX CorpsePin if the NPC died AND a blade actually stayed lodged in them against the wall!
            let npc = act.npc.lock();
            let died = !npc.is_null() && r::b(&npc, "IsDead", &[]);
            let lodged = died && crate::mechanics::blade::pierce::has_lodged_blade_in(act.eid);
            let (eid, wp, ax, bn) = (act.eid, act.last_wall_point, act.last_axis, act.last_bone_world);
            self.stop_active(died, if died { "died_release" } else { "released" });
            if lodged {
                self.begin_corpse_pin(&npc, eid, wp, ax, bn, now);
            }
        }
    }

    fn start_for(&mut self, sp: &crate::mechanics::blade::pierce::PierceLeanSnapshot, now: f64) {
        let npc = &sp.npc;
        if sp.dead || sp.boss || !r::b(npc, "IsHuman", &[]) || r::b(npc, "IsMechanical", &[]) || r::b(npc, "IsMaxTac", &[]) {
            return;
        }
        let health = {
            let sps = crate::mechanics::game_system("GetStatPoolsSystem");
            let hp_ty = r::ev("gamedataStatPoolType", "Health");
            if !sps.is_null() && hp_ty >= 0.0 {
                let sid = [sp.npc_eid, 0u64];
                rt::call(&sps, "GetStatPoolValue", &[A::P(sid.as_ptr().cast()), A::N(hp_ty), A::B(true)])
                    .and_then(|o| Val::of(&o).num())
                    .unwrap_or(100.0) as f32
            } else {
                100.0
            }
        };
        let left_ok = !injured(npc, "Left");
        let right_ok = !injured(npc, "Right");
        let hands = i32::from(left_ok) + i32::from(right_ok);
        let prof = profile(
            r::b(npc, "IsElite", &[]),
            r::b(npc, "IsMassive", &[]),
            health,
            sp.depth,
            hands,
        );
        let high = sp.zone == "Head" || sp.zone == "Neck";
        let offset = (0.69 - sp.depth).max(0.04).min(if high { 0.18 } else { 0.125 });
        WALL_ACTIVE_EID.store(sp.npc_eid, Ordering::Relaxed);
        WALL_LIMIT_BITS.store(prof.limit.to_bits(), Ordering::Relaxed);
        self.struggle_count += 1;
        self.active = Some(ActiveStruggle {
            npc: WeakHandle::from_handle(npc),
            eid: sp.npc_eid,
            side: sp.side,
            profile: prof,
            left_ok,
            right_ok,
            high,
            offset,
            started_at: now,
            mortal_at: None,
            recheck_at: 0.0,
            draws: 0,
            occupied: false,
            failed: false,
            stowed: None,
            resistance: 0.0,
            strain: None,
            last_wall_point: sp.wall_point.unwrap_or(sp.entry_world),
            last_axis: norm3(sp.axis_world),
            last_bone_world: sp.wound_world,
        });
    }

    fn tick_active(&mut self, sp: &crate::mechanics::blade::pierce::PierceLeanSnapshot, now: f64) {
        let Some(ref mut act) = self.active else { return };
        let npc = &sp.npc;
        let t = (now - act.started_at) as f32;
        let pull = sp.pulling_out;
        if sp.mortal {
            act.mortal_at.get_or_insert(now);
        }
        let dying = act.mortal_at.map(|mt| (now - mt) as f32);
        let mut a = sample(act.profile, act.left_ok, act.right_ok, t, pull, dying);
        act.resistance = 0.0;
        act.strain = None;
        if act.occupied {
            a.right = 0.0;
        }

        // Convert world-space blade contact + outward axis (toward hilt = -blade_axis) into NPC model space.
        let Some((ent_p, ent_q)) = cvr_rig::vrik::npc_grip::entity_world_frame(npc.instance as usize) else {
            return;
        };
        let inv_q = [-ent_q[0], -ent_q[1], -ent_q[2], ent_q[3]];
        let outward_w = norm3([-sp.axis_world[0], -sp.axis_world[1], -sp.axis_world[2]]);
        let point_m = qrot(inv_q, sub3(sp.entry_world, ent_p));
        let axis_m = norm3(qrot(inv_q, outward_w));
        let at = act.offset + a.slide + sp.slide_amount.clamp(0.0, 0.055);
        let contact = [
            point_m[0] + axis_m[0] * at,
            point_m[1] + axis_m[1] * at,
            point_m[2] + axis_m[2] * at,
            1.0,
        ];
        let outward = [axis_m[0], axis_m[1], axis_m[2], 0.0];
        let weights = [
            a.left,
            a.right,
            if act.high { 0.12 * a.look } else { a.look },
            a.effort,
        ];
        act.last_wall_point = sp.wall_point.unwrap_or(sp.entry_world);
        act.last_axis = norm3(sp.axis_world);
        act.last_bone_world = sp.wound_world;

        let res = cvr_rig::vrik::body_pose::set_wall_pose(
            npc,
            contact,
            outward,
            weights,
            &|| crate::npc_grip_natives::root_object(npc),
        );
        if res[3] < 0.0 {
            act.failed = true;
            WALL_ACTIVE_EID.store(0, Ordering::Relaxed);
            WALL_RESISTANCE_BITS.store(0, Ordering::Relaxed);
            return;
        }
        if (res[3] - 2.0).abs() > 0.5 {
            WALL_RESISTANCE_BITS.store(0, Ordering::Relaxed);
            return;
        }
        act.strain = Some([a.sway, a.forward, a.sink]);
        act.resistance = sat((a.left + a.right) * 0.5) * (0.12 + 0.18 * a.effort) * act.profile.power.min(1.3);
        WALL_RESISTANCE_BITS.store(act.resistance.to_bits(), Ordering::Relaxed);

        // Periodically stow right-hand weapon so the NPC grabs the blade cleanly.
        let in_window = if let Some(mt) = act.mortal_at {
            (now - mt) < 1.35
        } else {
            t < act.profile.limit - 0.30
        };
        if act.right_ok && !act.occupied && now >= act.recheck_at && in_window {
            act.recheck_at = now + 0.16;
            let (stowed, reason) = try_stow_right_weapon(npc, &mut act.draws);
            if let Some(sw) = stowed {
                act.stowed = Some(sw);
            } else if reason != "empty" && reason != "fists" {
                act.occupied = true;
            }
        }
    }

    fn begin_corpse_pin(
        &mut self,
        npc: &Handle,
        eid: u64,
        wall_point: [f32; 3],
        axis: [f32; 3],
        bone_world: [f32; 3],
        now: f64,
    ) {
        if npc.is_null() || !cvr_rig::vrik::physhands::bp_blade::is_enabled() {
            return;
        }
        // Force ragdoll immediately so PhysX dynamic body is present for CorpsePin (`init.lua:7392-7396`).
        if !r::b(npc, "IsRagdolling", &[]) {
            if let Some(ev) = rt::global_call("CreateForceRagdollEvent", &[A::Name(CName::hashed("pco_katana_nail").0)]) {
                let ev_h = Val::of(&ev).handle();
                if !ev_h.is_null() {
                    rt::call(npc, "QueueEvent", &[A::H(&ev_h)]);
                }
            }
        }
        let ax = norm3(axis);
        let d = dot3(sub3(wall_point, bone_world), ax).clamp(0.06, 0.35);
        let rep = cvr_rig::vrik::physhands::bp_blade::request_corpse_pin(
            4,
            [wall_point[0], wall_point[1], wall_point[2], 0.0],
            [ax[0], ax[1], ax[2], d],
            [bone_world[0], bone_world[1], bone_world[2], 0.08],
        );
        if rep[0] >= 0.0 {
            self.corpse_pin_count += 1;
            self.corpse_pin = Some(ActiveCorpsePin {
                eid,
                npc: WeakHandle::from_handle(npc),
                started_at: now,
            });
        }
    }

    fn stop_active(&mut self, mortal: bool, _reason: &str) {
        WALL_ACTIVE_EID.store(0, Ordering::Relaxed);
        WALL_RESISTANCE_BITS.store(0, Ordering::Relaxed);
        let Some(act) = self.active.take() else { return };
        let npc = act.npc.lock();
        if !npc.is_null() {
            let zero = [0.0f32; 4];
            let _ = cvr_rig::vrik::body_pose::set_wall_pose(
                &npc,
                zero,
                zero,
                zero,
                &|| crate::npc_grip_natives::root_object(&npc),
            );
            if !mortal {
                if let Some(ref sw) = act.stowed {
                    let _ = try_restore_weapon(&npc, sw);
                }
            }
        }
    }

    pub fn reset(&mut self) {
        self.stop_active(false, "reset");
        if self.corpse_pin.take().is_some() {
            cvr_rig::vrik::physhands::bp_blade::request_corpse_pin(0, [0.0; 4], [0.0; 4], [0.0; 4]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_profile_and_sample_match_lua_curves() {
        let p = profile(true, false, 80.0, 0.35, 2);
        assert!(p.power > 1.0 && p.limit >= 4.5 && p.limit <= 12.0);
        let s0 = sample(p, true, true, 0.0, false, None);
        assert_eq!(s0.left, 0.0);
        assert_eq!(s0.right, 0.0);
        let s2 = sample(p, true, true, 2.0, false, None);
        assert!(s2.left > 0.99 && s2.right > 0.99);
        assert!(s2.sink < 0.0);
        let s_pull = sample(p, true, true, 2.0, true, None);
        assert!(s_pull.effort > s2.effort);
        let s_end = sample(p, true, true, p.limit + 0.5, false, None);
        assert_eq!(s_end.left, 0.0);
        assert_eq!(s_end.effort, 0.0);
    }
}
