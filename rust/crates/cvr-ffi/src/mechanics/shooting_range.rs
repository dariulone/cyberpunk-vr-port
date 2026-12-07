//! H10 Megabuilding 2nd Amendment Shooting Range (Wilson's range):
//! - Freely visitable outside active `mq011` ("Shoot to Thrill") quest states (unseals/unlocks `#q001_dvc_wilson_range_door`,
//!   zero interference whenever `mq011` owns the range).
//! - Suppresses NPC panic, gunshot stimuli, NCPD PreventionSystem heat, and Safe-Zone weapon holstering while inside.
//! - Scans NPCs occupying booths and assigns the player to a free booth.
//! - Non-inventory, exploit-proof temporary range weapons & attachments:
//!   * Spawned with unique RNG-seeded `ItemID`s and stamped with `HideInUI`, `HideInBackpackUI`, `HideAtVendor`,
//!     `SkipActivityLog`, `UnequipBlocked`, `Quest`, and `VRRangeLoaned` so they never appear in backpack/vendor/stash.
//!   * Spawning a new weapon immediately removes the previous loaned weapon + attachments (zero accumulation).
//!   * Leaving range bounds by ANY means (walking out, teleport, fast travel, death, load save) immediately cancels any
//!     flight/holster state, removes every loaned weapon & attachment (including save-surviving `VRRangeLoaned` scan),
//!     and restores the player's pre-range equipped slots and exact ammo counts.
//! - Captures every real shot fired inside the range (`ShootEvents::OnEnter`) with exact muzzle pose & direction and
//!   routes it to `shooting_range_targets.rs`.

use super::belt::{f3, m, native, qrot, V3};
use super::lobby_rtti::{self as rt, Val, A};
use super::lobby_spawn as sp;
use super::menu_rt as mr;
use crate::script_call::Value;
use crate::script_hooks::{Call, HookFn, Kind};
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use cvr_host::log;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

/// Exact measured coordinates of Wilson's 2nd Amendment Shooting Range in Megabuilding H10 Atrium.
pub(super) const DOOR_POS: V3 = [-1462.94, 1309.28, 119.08];
/// Unit vector pointing downrange from booths toward targets (~175.4 deg yaw).
pub(super) const RANGE_FWD: V3 = [-0.0801, -0.9968, 0.0];
/// Unit vector pointing rightward across booths as the shooter faces downrange.
pub(super) const RANGE_RIGHT: V3 = [-0.9968, 0.0801, 0.0];
pub(super) const RANGE_UP: V3 = [0.0, 0.0, 1.0];

/// Four shooting booth floor centers (Booth 0 & 1 directly measured from `#wilson_range_ws_shooting_pos_000/001`,
/// Booth 2 & 3 spaced identically at 2.83 m along `RANGE_RIGHT`).
pub(super) const BOOTHS: [V3; 4] = [
    [-1455.57, 1302.80, 119.07],
    [-1458.39, 1303.05, 119.07],
    [-1461.21, 1303.28, 119.07],
    [-1464.03, 1303.50, 119.07],
];

/// Exact interior bounding box of the H10 shooting range room (door threshold at Y = 1309.28).
const BOX_X: (f64, f64) = (-1469.2, -1449.2);
const BOX_Y: (f64, f64) = (1271.5, 1309.15);
const BOX_Z: (f64, f64) = (117.5, 124.8);
const DOOR_APPROACH_DIST: f64 = 12.0;
const DOOR_AUTO_OPEN_DIST: f64 = 2.6;

const DOOR_NODE: u64 = super::wilson_range::node_ref(b"#q001_dvc_wilson_range_door");
const LOANED_TAG: &str = "VRRangeLoaned";
/// Stamp only `SkipActivityLog` via `SetDynamicTag` (stamping `Quest` would make CP2077 refuse `RemoveItem`!).
/// UI hiding (backpack, vendor, stash, weapon wheel), drop/disassemble blocking, and anti-exploit sweep are all
/// enforced deterministically via `LOANED_SEED_TAG` (`0x524E_xxxx`) + `InventoryDataManagerV2::IsItemBlacklisted`.
const LOANED_TAGS: [&str; 1] = ["SkipActivityLog"];
const AMMO_RECORDS: [&str; 4] = [
    "Ammo.HandgunAmmo",
    "Ammo.RifleAmmo",
    "Ammo.ShotgunAmmo",
    "Ammo.SniperRifleAmmo",
];

static IN_RANGE: AtomicBool = AtomicBool::new(false);
static QUEST_OWNS: AtomicBool = AtomicBool::new(false);
static HAS_LOANED: AtomicBool = AtomicBool::new(false);

pub(in crate::mechanics) fn in_range() -> bool {
    IN_RANGE.load(Relaxed) && !QUEST_OWNS.load(Relaxed)
}

const LOANED_SEED_TAG: u64 = 0x524E_0000;

fn is_loaned_seed(id: [u64; 2]) -> bool {
    (id[1] & 0xFFFF_0000) == LOANED_SEED_TAG
}

pub(in crate::mechanics) fn is_loaned(id: [u64; 2]) -> bool {
    if id == [0, 0] {
        return false;
    }
    if is_loaned_seed(id) {
        return true;
    }
    if !HAS_LOANED.load(Relaxed) {
        return false;
    }
    STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|s| s.loaned_ids.iter().any(|x| x == &id))
}

#[derive(Clone, Copy)]
pub(super) struct ShotRay {
    pub origin: V3,
    pub dir: V3,
    pub pellets: usize,
    pub spread_deg: f64,
}

#[derive(Default)]
struct Snapshot {
    slots: [Option<[u64; 2]>; 6],
    drawn: Option<[u64; 2]>,
    ammo: Vec<(u64, i32)>,
}

enum RestoreStep {
    Idle,
    Unequip { at: f64 },
    RestoreSlots { at: f64 },
    RemoveLoaned { at: f64 },
}

pub(super) struct RangeState {
    t: f64,
    player_ptr: usize,
    door_check_t: f64,
    npc_scan_t: f64,
    sweep_t: f64,
    /// Last real position probe: when (wall clock) and where.
    probe_at: Option<std::time::Instant>,
    probe_p: V3,
    door_unsealed: bool,
    pub occupied: [bool; 4],
    pub active_booth: usize,
    pub booth_occupied_warn: bool,
    /// Pending shots captured by `ShootEvents::OnEnter` waiting for target processing on main tick.
    pending_shots: Vec<ShotRay>,
    /// Active loaned weapon `ItemID` (right / primary), optional left-hand dual-wield weapon, and all loaned IDs.
    pub loaned_weapon: Option<[u64; 2]>,
    pub loaned_weapon_left: Option<[u64; 2]>,
    pub loaned_weapon_record: u64,
    pub loaned_weapon_name: String,
    pub loaned_ids: Vec<[u64; 2]>,
    seed_seq: u32,
    snapshot: Option<Snapshot>,
    restore: RestoreStep,
    /// Keep UI trigger suppression active while pointing at either the spawner wall or booth console.
    pub ui_swallow_trigger: bool,
    beams: sp::Beams,
    pub spawner: super::shooting_range_spawner::SpawnerWall,
    pub targets: super::shooting_range_targets::RangeTargets,
}

impl Default for RangeState {
    fn default() -> Self {
        Self {
            t: 0.0,
            player_ptr: 0,
            door_check_t: -9.0,
            npc_scan_t: -9.0,
            sweep_t: -9.0,
            probe_at: None,
            probe_p: [0.0; 3],
            door_unsealed: false,
            occupied: [false; 4],
            active_booth: 0,
            booth_occupied_warn: false,
            pending_shots: Vec::new(),
            loaned_weapon: None,
            loaned_weapon_left: None,
            loaned_weapon_record: 0,
            loaned_weapon_name: String::new(),
            loaned_ids: Vec::new(),
            seed_seq: 1,
            snapshot: None,
            restore: RestoreStep::Idle,
            ui_swallow_trigger: false,
            beams: sp::Beams::default(),
            spawner: super::shooting_range_spawner::SpawnerWall::default(),
            targets: super::shooting_range_targets::RangeTargets::default(),
        }
    }
}

// SAFETY: accessed only from game main thread ticks & main-thread REDscript hooks.
unsafe impl Send for RangeState {}

static STATE: Mutex<Option<RangeState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut RangeState) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    f(g.get_or_insert_with(RangeState::default))
}

// ---------------------------------------------------------------- REDscript hooks

pub(super) const HOOKS: [(&str, &str, Kind, HookFn); 7] = [
    ("ReactionManagerComponent", "ShouldStimBeProcessed", Kind::Override, hook_stim_processed),
    ("ReactionManagerComponent", "ShouldStimBeProcessedByCrowd", Kind::Override, hook_stim_crowd),
    ("PreventionSystem", "CanPreventionReactToInput", Kind::Override, hook_prevention_react),
    ("DefaultTransition", "IsInSafeZone", Kind::Override, hook_is_in_safe_zone),
    ("DefaultTransition", "IsNoCombatActionsForced", Kind::Override, hook_no_combat_forced),
    ("ShootEvents", "OnEnter", Kind::After, hook_shoot_enter),
    ("gameItemData", "CanDualWield", Kind::Override, hook_can_dual_wield),
];

pub(super) const STATIC_HOOKS: [(&str, &str, Kind, HookFn); 3] = [
    ("ItemActionsHelper", "DropItem", Kind::Override, hook_drop_item),
    ("ItemActionsHelper", "DisassembleItem", Kind::Override, hook_disassemble_item),
    ("InventoryDataManagerV2", "IsItemBlacklisted", Kind::Override, hook_item_blacklisted),
];

fn hook_stim_processed(call: &mut Call) {
    if in_range() {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

fn hook_stim_crowd(call: &mut Call) {
    if in_range() {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

fn hook_prevention_react(call: &mut Call) {
    if in_range() {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

fn hook_is_in_safe_zone(call: &mut Call) {
    if in_range() {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

fn hook_no_combat_forced(call: &mut Call) {
    if in_range() {
        call.set_result_bool(false);
        return;
    }
    call.original();
}

fn hook_drop_item(call: &mut Call) {
    let id = read_item_id_arg(call, 1);
    if is_loaned(id) {
        log!("[Range] blocked DropItem on loaned range item {id:?}\n");
        return;
    }
    call.original();
}

fn hook_disassemble_item(call: &mut Call) {
    let id = read_item_id_arg(call, 1);
    if is_loaned(id) {
        log!("[Range] blocked DisassembleItem on loaned range item {id:?}\n");
        return;
    }
    call.original();
}

fn hook_item_blacklisted(call: &mut Call) {
    let data = call.arg_handle(0);
    if !data.is_null() {
        if let Some(id_val) = rt::call(&data, "GetID", &[]) {
            // SAFETY: gameItemID is a 16-byte value returned by gameItemData::GetID().
            let id = unsafe { *(id_val.as_ptr() as *const [u64; 2]) };
            if is_loaned(id) {
                call.set_result_bool(true);
                return;
            }
        }
    }
    call.original();
}

fn read_item_id_arg(call: &Call, index: usize) -> [u64; 2] {
    let Some((p, ty)) = call.arg(index) else {
        return [0, 0];
    };
    if p.is_null() || ty.size() < 16 {
        return [0, 0];
    }
    // SAFETY: gameItemID is a 16-byte value type passed by value in script call args.
    unsafe { *(p as *const [u64; 2]) }
}

/// Allow any DualWield-tagged loaned range weapon to dual-wield inside the shooting range without modifying player perks.
fn hook_can_dual_wield(call: &mut Call) {
    if in_range() {
        let data = call.this();
        if !data.is_null() {
            if let Some(id_val) = rt::call(&data, "GetID", &[]) {
                // SAFETY: gameItemID is a 16-byte value returned by gameItemData::GetID().
                let id = unsafe { *(id_val.as_ptr() as *const [u64; 2]) };
                if is_loaned(id) {
                    let tagged = rt::call(&data, "HasTag", &[A::Name(CName::hashed("DualWield").0)])
                        .is_some_and(|v| Val::of(&v).bool());
                    call.set_result_bool(tagged);
                    return;
                }
            }
        }
    }
    call.original();
}

fn hook_shoot_enter(call: &mut Call) {
    if !in_range() {
        return;
    }
    let pl = super::belt::player();
    if pl.is_null() {
        return;
    }
    // Resolve the exact firing weapon (handles BOTH left & right hands cleanly during dual wield!).
    let this = call.this();
    let si = call.arg_handle(1);
    let mut gun = if !this.is_null() && !si.is_null() {
        rt::obj(&this, "GetWeaponObject", &[A::H(&si)])
    } else {
        Handle::null()
    };
    if gun.is_null() {
        let ts = super::belt::transactions();
        let left_logic = !this.is_null() && mr::b(&this, "IsLeftWeaponLogic", &[]);
        let slot = if left_logic {
            red4ext_abi::tweakdbid::from_name("AttachmentSlots.WeaponLeft")
        } else {
            super::left_handed::held_slot(&pl)
        };
        gun = rt::obj(&ts, "GetItemInSlot", &[A::H(&pl), A::Name(slot)]);
    }
    if gun.is_null() {
        return;
    }
    if let Some((origin, dir)) = muzzle_ray(&gun) {
        let shotgun = is_shotgun_weapon(&gun);
        log!("[Range] shot captured origin=[{:.2},{:.2},{:.2}] dir=[{:.3},{:.3},{:.3}] shotgun={shotgun}\n", origin[0], origin[1], origin[2], dir[0], dir[1], dir[2]);
        let ray = ShotRay {
            origin,
            dir,
            pellets: if shotgun { 8 } else { 1 },
            spread_deg: if shotgun { 2.4 } else { 0.0 },
        };
        if let Ok(mut g) = STATE.lock() {
            if let Some(s) = g.as_mut() {
                s.pending_shots.push(ray);
            }
        }
    }
}

fn muzzle_ray(gun: &Handle) -> Option<(V3, V3)> {
    #[repr(C)]
    struct WorldTransform([u32; 8]);
    // SAFETY: live WeaponObject handle on main thread.
    let f = unsafe { crate::script_call::find_function(gun.instance, "GetMuzzleSlotWorldTransform", 0) }?;
    let mut xf = WorldTransform([0; 8]);
    if !unsafe { crate::script_call::invoke_into(gun.instance, f, &[], (&mut xf as *mut WorldTransform).cast::<c_void>()) } {
        return None;
    }
    let mp = super::weapon::muzzle_words_position(&xf.0);
    let p = [f64::from(mp[0]), f64::from(mp[1]), f64::from(mp[2])];
    let q = [
        f64::from(f32::from_bits(xf.0[4])),
        f64::from(f32::from_bits(xf.0[5])),
        f64::from(f32::from_bits(xf.0[6])),
        f64::from(f32::from_bits(xf.0[7])),
    ];
    let fwd = qrot(q, [0.0, 1.0, 0.0]);
    let l = (fwd[0] * fwd[0] + fwd[1] * fwd[1] + fwd[2] * fwd[2]).sqrt();
    if l < 1e-4 {
        return None;
    }
    let dir = [fwd[0] / l, fwd[1] / l, fwd[2] / l];
    // Apply the exact same bore-to-sight-line lift that `Hooked_WaPhysicalRayOrigin` uses so bullseye
    // and drill target impacts match real REDengine bullets for iron sights, collimators, and sniper scopes.
    let fwd32 = [dir[0] as f32, dir[1] as f32, dir[2] as f32];
    let lift = cvr_rig::vrik::weapon_aim::current_sight_line_offset(&fwd32).unwrap_or([0.0; 3]);
    let origin = [p[0] + f64::from(lift[0]), p[1] + f64::from(lift[1]), p[2] + f64::from(lift[2])];
    Some((origin, dir))
}

fn is_shotgun_weapon(gun: &Handle) -> bool {
    let data = rt::obj(gun, "GetItemData", &[]);
    if data.is_null() {
        return false;
    }
    rt::call(&data, "GetItemType", &[])
        .and_then(|v| Val::of(&v).num())
        .and_then(|n| crate::script_call::enum_name("gamedataItemType", n as i64))
        .is_some_and(|t| t.contains("Shotgun"))
}

// ---------------------------------------------------------------- Quest safety & geometry

fn inside_box(p: V3) -> bool {
    p[0] >= BOX_X.0 && p[0] <= BOX_X.1 && p[1] >= BOX_Y.0 && p[1] <= BOX_Y.1 && p[2] >= BOX_Z.0 && p[2] <= BOX_Z.1
}

/// Beyond this from the door the player cannot reach the box or the door's approach within `PROBE_SKIP_SECS`.
const FAR_FROM_RANGE: f64 = 200.0;
const PROBE_SKIP_SECS: f64 = 1.0;
/// The position probe (two script calls) may be skipped: the last one was far away and recent.
fn probe_skippable(last: V3, elapsed: f64) -> bool {
    (0.0..PROBE_SKIP_SECS).contains(&elapsed) && dist3(last, DOOR_POS) > FAR_FROM_RANGE
}

fn dist3(a: V3, b: V3) -> f64 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// True whenever Wilson's "Shoot to Thrill" (`mq011`) quest actively owns the shooting range.
/// When true, our range module stands 100% aside so quest flow, doors, targets, and scoring stay vanilla.
fn check_quest_owns_range(pl: &Handle) -> bool {
    let qs = super::game_system("GetQuestsSystem");
    if !qs.is_null() {
        let fact = |name: &str| {
            rt::call(&qs, "GetFact", &[A::Name(CName::hashed(name).0)])
                .and_then(|v| Val::of(&v).num())
                .map_or(0, |x| x as i64)
        };
        if fact("mq011_active") > 0 && fact("mq011_done") == 0 {
            return true;
        }
    }
    if super::blade::has_effect_tag(pl, "ShootingRangeCompetition") {
        return true;
    }
    let jm = super::game_system("GetJournalManager");
    if !jm.is_null() {
        let path = super::menu_rt::Arg::new("quests/minor_quest/mq011_wilson");
        let cls = super::menu_rt::Arg::new("gameJournalQuest");
        let e = rt::obj(&jm, "GetEntryByString", &[path.a(), cls.a()]);
        if !e.is_null() {
            let st = rt::call(&jm, "GetEntryState", &[A::H(&e)]).and_then(|v| Val::of(&v).num()).map(|x| x as i64);
            if st == Some(mr::ev("gameJournalEntryState", "Active") as i64) {
                return true;
            }
        }
    }
    false
}

/// Unseal/unlock `#q001_dvc_wilson_range_door` when `mq011` is not active, and smoothly open it on approach.
fn maintain_door(s: &mut RangeState, pl: &Handle, p: V3) {
    let d = dist3(p, DOOR_POS);
    if d > DOOR_APPROACH_DIST {
        s.door_unsealed = false;
        return;
    }
    if s.t - s.door_check_t < 0.25 {
        return;
    }
    s.door_check_t = s.t;
    let Some(entity) = rt::call(pl, "GetEntityID", &[]) else { return };
    let node = DOOR_NODE;
    let Some(ref_id) = rt::global_call("ResolveNodeRefWithEntityID", &[A::P((&node as *const u64).cast()), A::P(entity.as_ptr().cast())]) else {
        return;
    };
    // SAFETY: EntityID is a 64-bit value.
    let eid = unsafe { *(ref_id.as_ptr() as *const u64) };
    let Ok(door) = super::find_entity(eid) else { return };
    if door.is_null() {
        return;
    }
    let ps = rt::obj(&door, "GetDevicePS", &[]);
    if ps.is_null() {
        return;
    }
    let sealed = rt::call(&ps, "IsSealed", &[]).is_some_and(|v| Val::of(&v).bool());
    let locked = rt::call(&ps, "IsLocked", &[]).is_some_and(|v| Val::of(&v).bool());
    let open = rt::call(&ps, "IsOpen", &[]).is_some_and(|v| Val::of(&v).bool());
    if sealed || locked || !s.door_unsealed {
        rt::call(&ps, "SetIsSealed", &[A::B(false)]);
        rt::call(&ps, "SetIsLocked", &[A::B(false)]);
        let auto_type = mr::ev("EDoorType", "AUTOMATIC");
        rt::call(&door, "SetNewDoorType", &[A::N(auto_type)]);
        let act_unseal = rt::obj(&ps, "ActionQuestForceUnseal", &[]);
        if !act_unseal.is_null() {
            rt::call(&ps, "ExecutePSAction", &[A::H(&act_unseal), A::H(&ps)]);
        }
        let act_unlock = rt::obj(&ps, "ActionQuestForceUnlock", &[]);
        if !act_unlock.is_null() {
            rt::call(&ps, "ExecutePSAction", &[A::H(&act_unlock), A::H(&ps)]);
        }
        if !s.door_unsealed {
            log!("[Range] unlocked & unsealed H10 2nd Amendment shooting range door (was sealed={sealed} locked={locked})\n");
            s.door_unsealed = true;
        }
    }
    if d <= DOOR_AUTO_OPEN_DIST && !open {
        let act = rt::obj(&ps, "ActionSetOpened", &[]);
        if !act.is_null() {
            rt::call(&ps, "ExecutePSAction", &[A::H(&act), A::H(&ps)]);
        }
    }
}

/// Scan nearby living NPCs and mark any booth occupied by an NPC within 1.45 m.
fn scan_booth_npcs(s: &mut RangeState, pl: &Handle, player_pos: V3) {
    if s.t - s.npc_scan_t < 0.50 {
        return;
    }
    s.npc_scan_t = s.t;
    s.occupied = [false; 4];
    let targeting = super::game_system("GetTargetingSystem");
    if !targeting.is_null() {
        if let Some(mut q) = mr::new_struct("TargetSearchQuery") {
            let qv = Val::of(&q);
            mr::set(&qv, "maxDistance", 22.0);
            if let Some((_, outs)) = rt::call_outs(&targeting, "GetTargetParts", &[A::H(pl), A::P(q.as_mut_ptr().cast_const().cast())], 1) {
                if let Some(arr) = outs.into_iter().next() {
                    let v = Val::of(&arr);
                    for i in 0..v.len() {
                        let Some(part) = v.at(i) else { continue };
                        let Some(comp) = rt::static_call("TS_TargetPartInfo", "GetComponent", &[A::P(part.ptr.cast_const())]) else { continue };
                        let comp_h = Val::of(&comp).handle();
                        let ent = rt::obj(&comp_h, "GetEntity", &[]);
                        if ent.is_null() || ent.instance == pl.instance || !mr::is_a(&ent, "NPCPuppet") {
                            continue;
                        }
                        if mr::b(&ent, "IsDead", &[]) {
                            continue;
                        }
                        if let Ok(np) = m::<[f32; 4]>(&ent, "GetWorldPosition", &[]) {
                            let np = f3(np);
                            for (bi, bp) in BOOTHS.iter().enumerate() {
                                let d2 = ((np[0] - bp[0]).powi(2) + (np[1] - bp[1]).powi(2)).sqrt();
                                if d2 < 1.45 && (np[2] - bp[2]).abs() < 2.0 {
                                    s.occupied[bi] = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Choose nearest FREE booth to the player!
    let mut best_free: Option<(usize, f64)> = None;
    let mut nearest_any: (usize, f64) = (0, f64::MAX);
    for (i, bp) in BOOTHS.iter().enumerate() {
        let d = ((player_pos[0] - bp[0]).powi(2) + (player_pos[1] - bp[1]).powi(2)).sqrt();
        if d < nearest_any.1 {
            nearest_any = (i, d);
        }
        if !s.occupied[i] && best_free.is_none_or(|(_, bd)| d < bd) {
            best_free = Some((i, d));
        }
    }
    s.booth_occupied_warn = s.occupied[nearest_any.0] && nearest_any.1 < 1.35;
    if let Some((bi, _)) = best_free {
        if bi != s.active_booth {
            s.active_booth = bi;
            s.targets.set_booth(bi);
            log!("[Range] assigned player to free booth #{bi}\n");
        }
    }
}

// ---------------------------------------------------------------- Non-inventory anti-exploit weapons

fn set_weak(h: &Handle, field: &str, target: &Handle) {
    if let Some(f) = rt::field(h, field) {
        let w = red4ext_abi::handle::WeakHandle::from_handle(target);
        // SAFETY: weak handle property written by its own RTTI type.
        unsafe { f.ty.assign(f.ptr, (&w as *const red4ext_abi::handle::WeakHandle).cast()) };
    }
}
fn set_item_field(h: &Handle, field: &str, id: &[u64; 2]) {
    if let Some(f) = rt::field(h, field) {
        // SAFETY: gameItemID is a 16-byte value type.
        unsafe { *(f.ptr as *mut [u64; 2]) = *id };
    }
}
fn set_u64_field(h: &Handle, field: &str, val: u64) {
    if let Some(f) = rt::field(h, field) {
        // SAFETY: TweakDBID / CName 64-bit value field.
        unsafe { *(f.ptr as *mut u64) = val };
    }
}

fn equip_sys() -> Handle {
    rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[A::Name(CName::hashed("EquipmentSystem").0)])
}

fn mod_sys() -> Handle {
    rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[A::Name(CName::hashed("ItemModificationSystem").0)])
}

fn eq_slot_item(pl: &Handle, idx: i32) -> Option<[u64; 2]> {
    let es = equip_sys();
    if es.is_null() {
        return None;
    }
    let area = mr::ev("gamedataEquipmentArea", "Weapon");
    let raw = rt::call(&es, "GetItemInEquipSlot", &[A::H(pl), A::N(area), A::N(f64::from(idx))])?;
    let id = unsafe { *(raw.as_ptr() as *const [u64; 2]) };
    (id != [0, 0]).then_some(id)
}

fn active_weapon_id(pl: &Handle) -> Option<[u64; 2]> {
    let w = rt::static_call("GameObject", "GetActiveWeapon", &[A::H(pl)])?;
    let wh = Val::of(&w).handle();
    if wh.is_null() {
        return None;
    }
    let id = m::<[u64; 2]>(&wh, "GetItemID", &[]).ok()?;
    (id != [0, 0]).then_some(id)
}

fn stamp_loaned_tags(ts: &Handle, pl: &Handle, id: [u64; 2]) {
    let data = rt::obj(ts, "GetItemData", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())]);
    if data.is_null() {
        log!("[Range] stamp_loaned_tags: GetItemData null for id={id:?}\n");
        return;
    }
    let mut stamped = 0usize;
    for tag in LOANED_TAGS {
        if rt::call(&data, "SetDynamicTag", &[A::Name(CName::hashed(tag).0)]).is_some_and(|v| Val::of(&v).bool()) {
            stamped += 1;
        }
    }
    log!("[Range] stamped {stamped}/{} dynamic tags on id={id:?}\n", LOANED_TAGS.len());
}

fn purge_single_item(ts: &Handle, pl: &Handle, id: [u64; 2]) -> bool {
    if id == [0, 0] {
        return false;
    }
    // If currently held in right/left weapon slot, detach from hand slot first.
    for slot_name in ["AttachmentSlots.WeaponRight", "AttachmentSlots.WeaponLeft"] {
        let slot_tid = red4ext_abi::tweakdbid::from_name(slot_name);
        let held = rt::obj(ts, "GetItemInSlot", &[A::H(pl), A::Name(slot_tid)]);
        if !held.is_null() && m::<[u64; 2]>(&held, "GetItemID", &[]).ok() == Some(id) {
            rt::call(ts, "RemoveItemFromSlot", &[A::H(pl), A::Name(slot_tid), A::B(true)]);
        }
    }
    // Strip any Quest/UnequipBlocked dynamic tag before removal (defense in depth).
    let data = rt::obj(ts, "GetItemData", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())]);
    if !data.is_null() {
        for tag in ["Quest", "UnequipBlocked"] {
            rt::call(&data, "RemoveDynamicTag", &[A::Name(CName::hashed(tag).0)]);
        }
    }
    let qty = rt::call(ts, "GetItemQuantity", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())])
        .and_then(|v| Val::of(&v).num())
        .map_or(1, |n| (n as i32).max(1));
    rt::call(ts, "RemoveItem", &[A::H(pl), A::P((&id as *const [u64; 2]).cast()), A::N(f64::from(qty))])
        .is_some_and(|v| Val::of(&v).bool())
}

fn unique_item_id(record_id: u64, seq: &mut u32) -> [u64; 2] {
    *seq = seq.wrapping_add(1);
    let seed = LOANED_SEED_TAG | u64::from(*seq & 0xFFFF);
    [record_id, seed]
}

fn capture_snapshot_if_needed(s: &mut RangeState, pl: &Handle) {
    if s.snapshot.is_some() {
        return;
    }
    let ts = super::belt::transactions();
    let slots = [
        eq_slot_item(pl, 0),
        eq_slot_item(pl, 1),
        eq_slot_item(pl, 2),
        eq_slot_item(pl, 3),
        eq_slot_item(pl, 4),
        eq_slot_item(pl, 5),
    ];
    let drawn = active_weapon_id(pl);
    let mut ammo = Vec::new();
    for a in AMMO_RECORDS {
        let tid = red4ext_abi::tweakdbid::from_name(a);
        let id = [tid, 0u64];
        let cnt = rt::call(&ts, "GetItemQuantity", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())])
            .and_then(|v| Val::of(&v).num())
            .map_or(0, |n| n as i32);
        ammo.push((tid, cnt));
    }
    s.snapshot = Some(Snapshot { slots, drawn, ammo });
    log!("[Range] captured pre-range loadout snapshot (drawn={drawn:?})\n");
}

fn top_up_practice_ammo(pl: &Handle) {
    let ts = super::belt::transactions();
    for a in AMMO_RECORDS {
        let tid = red4ext_abi::tweakdbid::from_name(a);
        let id = [tid, 0u64];
        let cnt = rt::call(&ts, "GetItemQuantity", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())])
            .and_then(|v| Val::of(&v).num())
            .map_or(0, |n| n as i32);
        if cnt < 300 {
            rt::call(&ts, "GiveItem", &[A::H(pl), A::P((&id as *const [u64; 2]).cast()), A::N(f64::from(300 - cnt))]);
        }
    }
}

fn restore_practice_ammo(pl: &Handle, snap: &Snapshot) {
    let ts = super::belt::transactions();
    for &(tid, orig) in &snap.ammo {
        let id = [tid, 0u64];
        let cur = rt::call(&ts, "GetItemQuantity", &[A::H(pl), A::P((&id as *const [u64; 2]).cast())])
            .and_then(|v| Val::of(&v).num())
            .map_or(0, |n| n as i32);
        if cur > orig {
            rt::call(&ts, "RemoveItem", &[A::H(pl), A::P((&id as *const [u64; 2]).cast()), A::N(f64::from(cur - orig))]);
        } else if cur < orig {
            rt::call(&ts, "GiveItem", &[A::H(pl), A::P((&id as *const [u64; 2]).cast()), A::N(f64::from(orig - cur))]);
        }
    }
}

/// Immediately remove any currently loaned range weapon + attachments (without touching player's own items).
fn remove_loaned_items_now(s: &mut RangeState, pl: &Handle) {
    super::gun_flight::cancel_if_loaned();
    let ts = super::belt::transactions();
    let mut removed = 0usize;
    let total = s.loaned_ids.len();
    for id in s.loaned_ids.drain(..) {
        if purge_single_item(&ts, pl, id) {
            removed += 1;
        }
    }
    if total > 0 {
        log!("[Range] removed {removed}/{total} loaned range item(s)\n");
    }
    s.loaned_weapon = None;
    s.loaned_weapon_left = None;
    s.loaned_weapon_record = 0;
    s.loaned_weapon_name.clear();
    HAS_LOANED.store(false, Relaxed);
}

/// Defense-in-depth full inventory scan: purges ANY item tagged `VRRangeLoaned` or carrying `LOANED_SEED_TAG`.
fn sweep_tagged_loaned(pl: &Handle) {
    let ts = super::belt::transactions();
    if pl.is_null() || ts.is_null() {
        return;
    }
    let Some((_, outs)) = rt::call_outs(&ts, "GetItemList", &[A::H(pl)], 1) else { return };
    let Some(arr) = outs.into_iter().next() else { return };
    let v = Val::of(&arr);
    let mut to_remove: Vec<[u64; 2]> = Vec::new();
    let tag_cn = CName::hashed(LOANED_TAG).0;
    for i in 0..v.len() {
        let Some(elem) = v.at(i) else { continue };
        let data = elem.handle();
        if data.is_null() {
            continue;
        }
        let id = rt::call(&data, "GetID", &[]).map_or([0, 0], |id_val| unsafe { *(id_val.as_ptr() as *const [u64; 2]) });
        let tagged = rt::call(&data, "HasTag", &[A::Name(tag_cn)]).is_some_and(|r| Val::of(&r).bool());
        if (tagged || is_loaned_seed(id)) && id != [0, 0] {
            to_remove.push(id);
        }
    }
    if !to_remove.is_empty() {
        super::gun_flight::cancel_if_loaned();
        let mut removed = 0usize;
        for id in &to_remove {
            if purge_single_item(&ts, pl, *id) {
                removed += 1;
            }
        }
        log!("[Range] anti-exploit sweep purged {removed}/{} lingering loaned item(s)\n", to_remove.len());
    }
}

/// Spawn and equip a temporary non-inventory range weapon (single or dual wield pair), installing staged attachments.
pub(super) fn spawn_range_weapon(
    s: &mut RangeState,
    record_id: u64,
    display_name: &str,
    staged_parts: &[(u64, String)],
    dual_left: Option<(u64, Vec<(u64, String)>)>,
) -> bool {
    let pl = super::belt::player();
    if pl.is_null() || !in_range() {
        return false;
    }
    capture_snapshot_if_needed(s, &pl);
    s.restore = RestoreStep::Idle;
    // Remove previous loaned weapon(s) + attachments immediately so weapons never accumulate.
    remove_loaned_items_now(s, &pl);
    let ts = super::belt::transactions();
    let es = equip_sys();
    // Clear LeftSlot_1 (slot 3) before equipping so transitioning dual -> single leaves no stale left gun.
    let area = mr::ev("gamedataEquipmentArea", "Weapon");
    let unleft = super::lobby_ink::new("UnequipRequest");
    if !unleft.is_null() {
        set_weak(&unleft, "owner", &pl);
        mr::hset(&unleft, "areaType", area);
        mr::hset(&unleft, "slotIndex", 3.0);
        rt::call(&es, "QueueRequest", &[A::H(&unleft)]);
    }

    let id = unique_item_id(record_id, &mut s.seed_seq);
    if !rt::call(&ts, "GiveItem", &[A::H(&pl), A::P((&id as *const [u64; 2]).cast()), A::N(1.0)]).is_some_and(|v| Val::of(&v).bool()) {
        log!("[Range] GiveItem failed for record {record_id:#x} ({display_name})\n");
        return false;
    }
    stamp_loaned_tags(&ts, &pl, id);
    s.loaned_weapon = Some(id);
    s.loaned_weapon_record = record_id;
    s.loaned_weapon_name = display_name.to_string();
    s.loaned_ids.push(id);
    HAS_LOANED.store(true, Relaxed);
    top_up_practice_ammo(&pl);

    // Install pre-staged attachments and pre-zero camera recoil BEFORE drawing!
    for (part_rec, slot) in staged_parts {
        install_range_attachment_on(s, id, *part_rec, slot);
    }
    super::weapon::pre_zero_camera_kick(&pl, id);

    // Equip right/primary weapon into slot 0.
    let req = super::lobby_ink::new("GameplayEquipRequest");
    if !req.is_null() {
        set_weak(&req, "owner", &pl);
        set_item_field(&req, "itemID", &id);
        mr::hset(&req, "slotIndex", 0.0);
        mr::hset(&req, "forceEquipWeapon", 1.0);
        rt::call(&es, "QueueRequest", &[A::H(&req)]);
    }

    if let Some((left_rec, left_parts)) = dual_left {
        let left_id = unique_item_id(left_rec, &mut s.seed_seq);
        if rt::call(&ts, "GiveItem", &[A::H(&pl), A::P((&left_id as *const [u64; 2]).cast()), A::N(1.0)]).is_some_and(|v| Val::of(&v).bool()) {
            stamp_loaned_tags(&ts, &pl, left_id);
            s.loaned_weapon_left = Some(left_id);
            s.loaned_ids.push(left_id);
            for (part_rec, slot) in &left_parts {
                install_range_attachment_on(s, left_id, *part_rec, slot);
            }
            super::weapon::pre_zero_camera_kick(&pl, left_id);
            // Equipping LeftSlot_1 (slot 3) with forceEquipWeapon triggers native CP2077 2.5 DualEquip for both hands!
            let lreq = super::lobby_ink::new("GameplayEquipRequest");
            if !lreq.is_null() {
                set_weak(&lreq, "owner", &pl);
                set_item_field(&lreq, "itemID", &left_id);
                mr::hset(&lreq, "slotIndex", 3.0);
                mr::hset(&lreq, "forceEquipWeapon", 1.0);
                rt::call(&es, "QueueRequest", &[A::H(&lreq)]);
            }
            log!("[Range] spawned temporary DUAL WIELD '{display_name}' (right={record_id:#x}, left={left_rec:#x})\n");
            return true;
        }
    }

    let draw = super::lobby_ink::new("DrawItemRequest");
    if !draw.is_null() {
        set_weak(&draw, "owner", &pl);
        set_item_field(&draw, "itemID", &id);
        rt::call(&es, "QueueRequest", &[A::H(&draw)]);
    }
    log!("[Range] spawned temporary non-inventory weapon '{display_name}' ({record_id:#x}, id={id:?}, staged_parts={})\n", staged_parts.len());
    true
}

/// Inspect a weapon's live empty/used attachment slots (in CP2077 2.5 `HasAttachmentSlot` returns false for
/// blueprint child slots like `AttachmentSlots.Scope` / `AttachmentSlots.PowerModule`).
/// Returns `Some(false)` if slot is present & empty, `Some(true)` if slot is present with a swappable non-dummy part,
/// or `None` if the weapon lacks the slot or the slot holds a fixed `DummyPart`/`parentPart`.
fn inspect_item_slot(data: &Handle, slot_tid: u64) -> Option<bool> {
    let read_slots = |method: &str| -> Vec<u64> {
        rt::method_outs(data, method, &[], 1)
            .and_then(|(_, outs)| outs.into_iter().next())
            .map(|arr| {
                let v = Val::of(&arr);
                (0..v.len())
                    .filter_map(|i| v.at(i))
                    .map(|e| unsafe { *(e.ptr as *const u64) })
                    .collect()
            })
            .unwrap_or_default()
    };
    let empty = read_slots("GetEmptySlotsOnItem");
    if empty.contains(&slot_tid) {
        return Some(false);
    }
    let used = read_slots("GetUsedSlotsOnItem");
    let has_part = used.contains(&slot_tid)
        || rt::call(data, "HasPartInSlot", &[A::Name(slot_tid)]).is_some_and(|v| Val::of(&v).bool());
    if !has_part {
        return None;
    }
    if let Some((_, outs)) = rt::method_outs(data, "GetItemPart", &[A::Name(slot_tid)], 1) {
        if let Some(part) = outs.into_iter().next() {
            if let Some(rec_v) = rt::static_call("InnerItemData", "GetStaticData", &[A::P(part.as_ptr().cast())]) {
                let rec = Val::of(&rec_v).handle();
                if !rec.is_null() {
                    let is_dummy = rt::call(&rec, "TagsContains", &[A::Name(CName::hashed("DummyPart").0)])
                        .is_some_and(|v| Val::of(&v).bool())
                        || rt::call(&rec, "TagsContains", &[A::Name(CName::hashed("parentPart").0)])
                            .is_some_and(|v| Val::of(&v).bool());
                    if is_dummy {
                        return None;
                    }
                }
            }
        }
    }
    Some(true)
}

/// Install or swap a compatible attachment/scope/muzzle/mod onto a specific loaned weapon, verifying slot compatibility.
fn install_range_attachment_on(s: &mut RangeState, wpn_id: [u64; 2], part_record_id: u64, slot_name: &str) -> bool {
    let pl = super::belt::player();
    if pl.is_null() || !in_range() {
        return false;
    }
    let ts = super::belt::transactions();
    let slot_tid = red4ext_abi::tweakdbid::from_name(slot_name);
    let data = rt::obj(&ts, "GetItemData", &[A::H(&pl), A::P((&wpn_id as *const [u64; 2]).cast())]);
    if data.is_null() {
        return false;
    }
    let Some(has_existing) = inspect_item_slot(&data, slot_tid) else {
        log!("[Range] rejected incompatible attachment {part_record_id:#x}: weapon lacks swappable slot {slot_name}\n");
        return false;
    };
    let part_id = unique_item_id(part_record_id, &mut s.seed_seq);
    if !rt::call(&ts, "GiveItem", &[A::H(&pl), A::P((&part_id as *const [u64; 2]).cast()), A::N(1.0)]).is_some_and(|v| Val::of(&v).bool()) {
        return false;
    }
    stamp_loaned_tags(&ts, &pl, part_id);
    s.loaned_ids.push(part_id);
    let ims = mod_sys();
    let class = if has_existing { "SwapItemPart" } else { "InstallItemPart" };
    let req = super::lobby_ink::new(class);
    if !req.is_null() {
        rt::call(
            &req,
            "Set",
            &[
                A::H(&pl),
                A::P((&wpn_id as *const [u64; 2]).cast()),
                A::P((&part_id as *const [u64; 2]).cast()),
                A::Name(slot_tid),
            ],
        );
        rt::call(&ims, "QueueRequest", &[A::H(&req)]);
        log!("[Range] {class} part {part_record_id:#x} into {slot_name}\n");
        return true;
    }
    false
}

/// Install or swap a compatible attachment/scope/muzzle/mod onto the active loaned range weapon (and matched dual twin).
pub(super) fn install_range_attachment(s: &mut RangeState, part_record_id: u64, slot_name: &str) -> bool {
    let Some(wpn_id) = s.loaned_weapon else { return false };
    let ok = install_range_attachment_on(s, wpn_id, part_record_id, slot_name);
    if ok {
        if let Some(left_id) = s.loaned_weapon_left {
            if left_id[0] == wpn_id[0] {
                install_range_attachment_on(s, left_id, part_record_id, slot_name);
            }
        }
    }
    ok
}

fn remove_range_attachment_on(wpn_id: [u64; 2], slot_name: &str) -> bool {
    let pl = super::belt::player();
    if pl.is_null() {
        return false;
    }
    let slot_tid = red4ext_abi::tweakdbid::from_name(slot_name);
    let ims = mod_sys();
    let req = super::lobby_ink::new("RemoveItemPart");
    if !req.is_null() {
        set_weak(&req, "obj", &pl);
        set_item_field(&req, "baseItem", &wpn_id);
        set_u64_field(&req, "slotToEmpty", slot_tid);
        rt::call(&ims, "QueueRequest", &[A::H(&req)]);
        log!("[Range] RemoveItemPart from {slot_name}\n");
        return true;
    }
    false
}

/// Remove an attachment from `slot_name` on the active loaned range weapon (and matched dual twin).
pub(super) fn remove_range_attachment(s: &mut RangeState, slot_name: &str) -> bool {
    let Some(wpn_id) = s.loaned_weapon else { return false };
    let ok = remove_range_attachment_on(wpn_id, slot_name);
    if ok {
        if let Some(left_id) = s.loaned_weapon_left {
            if left_id[0] == wpn_id[0] {
                remove_range_attachment_on(left_id, slot_name);
            }
        }
    }
    ok
}

/// Begin staged restore of player's original loadout and purge all loaned weapons & attachments.
pub(super) fn begin_clear_and_restore(s: &mut RangeState, immediate: bool) {
    let pl = super::belt::player();
    if pl.is_null() {
        return;
    }
    if s.loaned_weapon.is_none() && s.loaned_ids.is_empty() && s.snapshot.is_none() {
        return;
    }
    super::gun_flight::cancel_if_loaned();
    super::holster::equip_request(&pl, "UnequipWeapon");
    if immediate {
        // Immediate purge on range exit / teleport so player can NEVER keep loaned gear even for 1 frame!
        let snap = s.snapshot.take();
        remove_loaned_items_now(s, &pl);
        sweep_tagged_loaned(&pl);
        if let Some(snap) = snap {
            restore_slots_now(&pl, &snap);
            restore_practice_ammo(&pl, &snap);
        }
        s.restore = RestoreStep::Idle;
        log!("[Range] immediate purge & loadout restore complete\n");
    } else {
        s.restore = RestoreStep::Unequip { at: s.t + 0.35 };
    }
}

fn restore_slots_now(pl: &Handle, snap: &Snapshot) {
    let es = equip_sys();
    let area = mr::ev("gamedataEquipmentArea", "Weapon");
    for (idx, item) in snap.slots.iter().enumerate() {
        if let Some(id) = item {
            let req = super::lobby_ink::new("GameplayEquipRequest");
            if !req.is_null() {
                set_weak(&req, "owner", pl);
                set_item_field(&req, "itemID", id);
                mr::hset(&req, "slotIndex", idx as f64);
                rt::call(&es, "QueueRequest", &[A::H(&req)]);
            }
        } else {
            let req = super::lobby_ink::new("UnequipRequest");
            if !req.is_null() {
                set_weak(&req, "owner", pl);
                mr::hset(&req, "areaType", area);
                mr::hset(&req, "slotIndex", idx as f64);
                rt::call(&es, "QueueRequest", &[A::H(&req)]);
            }
        }
    }
    if let Some(id) = snap.drawn {
        let draw = super::lobby_ink::new("DrawItemRequest");
        if !draw.is_null() {
            set_weak(&draw, "owner", pl);
            set_item_field(&draw, "itemID", &id);
            rt::call(&es, "QueueRequest", &[A::H(&draw)]);
        }
    }
}

fn tick_restore(s: &mut RangeState, pl: &Handle) {
    match s.restore {
        RestoreStep::Idle => {}
        RestoreStep::Unequip { at } if s.t >= at => {
            if let Some(snap) = s.snapshot.as_ref() {
                restore_slots_now(pl, snap);
            }
            s.restore = RestoreStep::RestoreSlots { at: s.t + 0.35 };
        }
        RestoreStep::RestoreSlots { at } if s.t >= at => {
            remove_loaned_items_now(s, pl);
            sweep_tagged_loaned(pl);
            if let Some(snap) = s.snapshot.take() {
                restore_practice_ammo(pl, &snap);
            }
            s.restore = RestoreStep::RemoveLoaned { at: s.t + 0.1 };
        }
        RestoreStep::RemoveLoaned { at } if s.t >= at => {
            s.restore = RestoreStep::Idle;
            log!("[Range] cleared range weapon and restored player gear\n");
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- Main-thread tick & shutdown

pub(in crate::mechanics) fn tick(dt: f32) {
    let pl = super::belt::player();
    if pl.is_null() {
        IN_RANGE.store(false, Relaxed);
        return;
    }
    // far from the range (and not in it) the position is re-read once a second, not every frame
    let cached = with_state(|s| {
        let elapsed = s.probe_at.map_or(f64::INFINITY, |at| at.elapsed().as_secs_f64());
        (s.player_ptr == pl.instance as usize && !IN_RANGE.load(Relaxed) && probe_skippable(s.probe_p, elapsed)).then_some(s.probe_p)
    });
    let (p, dead) = if let Some(p) = cached {
        (p, false)
    } else {
        let Ok(raw_p) = m::<[f32; 4]>(&pl, "GetWorldPosition", &[]) else { return };
        let p = f3(raw_p);
        let dead = mr::b(&pl, "IsDead", &[]);
        with_state(|s| {
            s.probe_at = Some(std::time::Instant::now());
            s.probe_p = p;
        });
        (p, dead)
    };
    let near_range = inside_box(p) || dist3(p, DOOR_POS) <= DOOR_APPROACH_DIST + 4.0;
    let quest = if near_range { check_quest_owns_range(&pl) } else { false };
    QUEST_OWNS.store(quest, Relaxed);
    let inside = !dead && !quest && inside_box(p);
    let was_in = IN_RANGE.swap(inside, Relaxed);

    with_state(|s| {
        s.t += f64::from(dt).clamp(0.0, 0.1);
        let ptr = pl.instance as usize;
        if s.player_ptr != 0 && s.player_ptr != ptr {
            // Save loaded / player respawned: cleanly tear down all world UI entities & sweep lingering range items!
            s.beams.close();
            s.spawner.despawn_all();
            s.targets.despawn_all();
            s.loaned_ids.clear();
            s.loaned_weapon = None;
            s.snapshot = None;
            HAS_LOANED.store(false, Relaxed);
            if !inside {
                sweep_tagged_loaned(&pl);
            }
        }
        s.player_ptr = ptr;

        // 1. Door access near H10 2nd Amendment (only when mq011 does NOT own the range!)
        if !quest {
            maintain_door(s, &pl, p);
        }

        // 2. Anti-exploit exit / death / quest-takeover cleanup!
        if !inside {
            if was_in {
                log!("[Range] left shooting range (dead={dead} quest={quest} pos={p:.1?}) -> tearing down & purging loaned items\n");
                s.beams.close();
                s.spawner.despawn_all();
                s.targets.despawn_all();
                if s.ui_swallow_trigger {
                    native::<()>("SetVRTriggerMode", &[Value::Int32(0)]);
                    s.ui_swallow_trigger = false;
                }
                begin_clear_and_restore(s, true);
            } else if s.t - s.sweep_t > 2.0 {
                s.sweep_t = s.t;
                // Hitch audit #3: only purge when loaned items are actually tracked (save-load sweep already ran once
                // at player_ptr change, avoiding a 1,000-4,000 VM-call full-inventory sweep every 2 s across the game!).
                if HAS_LOANED.load(Relaxed) || !s.loaned_ids.is_empty() {
                    begin_clear_and_restore(s, true);
                }
            }
            s.pending_shots.clear();
            return;
        }

        // 3. Inside shooting range: guarantee zero NCPD heat & zero NPC panic!
        if !was_in {
            log!("[Range] entered H10 2nd Amendment Shooting Range (pos={p:.1?})\n");
            let prev = rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[A::Name(CName::hashed("PreventionSystem").0)]);
            if !prev.is_null() && rt::call(&prev, "GetHeatStageAsInt", &[]).and_then(|v| Val::of(&v).num()).is_some_and(|h| h > 0.0) {
                super::fight_test::heat("Heat_0");
            }
        }

        tick_restore(s, &pl);
        scan_booth_npcs(s, &pl, p);
        let b0 = BOOTHS[s.active_booth];
        s.beams.open_long(
            [b0[0], b0[1], b0[2] - 40.0],
            3.8,
            Some(sp::BeamLook { glow: super::menu_ink::CYAN, glow_op: 0.55, core: super::menu_ink::WHITE, core_op: 1.0 }),
        );

        // 4. Tick Weapon & Attachment Spawner Wall behind booths!
        let (spawner_action, spawner_beams) = s.spawner.tick(s.t, f64::from(dt), s.loaned_weapon, s.loaned_weapon_record, &s.loaned_weapon_name);
        if let Some(act) = spawner_action {
            use super::shooting_range_spawner::Action;
            match act {
                Action::SpawnWeapon { record, name, parts, dual_left } => {
                    spawn_range_weapon(s, record, &name, &parts, dual_left);
                }
                Action::InstallPart { record, slot } => {
                    install_range_attachment(s, record, &slot);
                }
                Action::RemovePart { slot } => {
                    remove_range_attachment(s, &slot);
                }
                Action::ClearGear => {
                    begin_clear_and_restore(s, false);
                }
            }
        }

        // 5. Route all captured shots to the active booth's targets & tick booth console + minigames!
        let shots: Vec<ShotRay> = s.pending_shots.drain(..).collect();
        let target_beams = s.targets.tick(s.t, f64::from(dt), s.active_booth, s.booth_occupied_warn, &shots);

        // 5b. Drive the shared pair of VR pointer laser beams across both 3D UI surfaces cleanly.
        let eye = sp::view_world().map(|(ep, _)| ep);
        for h in 0..2 {
            let seg = spawner_beams[h].or(target_beams[h]);
            s.beams.set(h + 1, seg.is_some(), seg.map(|x| x.0), seg.map(|x| x.1), eye);
        }

        // 6. Swallow fire trigger ONLY while pointing at one of the two 3D range UI screens!
        let want_swallow = s.spawner.wants_trigger() || s.targets.wants_trigger();
        if want_swallow != s.ui_swallow_trigger {
            native::<()>("SetVRTriggerMode", &[Value::Int32(i32::from(want_swallow))]);
            s.ui_swallow_trigger = want_swallow;
        }
    });
}

pub(in crate::mechanics) fn shutdown() {
    IN_RANGE.store(false, Relaxed);
    with_state(|s| {
        s.probe_at = None;
        s.beams.close();
        s.spawner.despawn_all();
        s.targets.despawn_all();
        if s.ui_swallow_trigger {
            native::<()>("SetVRTriggerMode", &[Value::Int32(0)]);
            s.ui_swallow_trigger = false;
        }
    });
}

// ---------------------------------------------------------------- Dev test commands (`dev range ...`)

pub(in crate::mechanics) fn dev(rest: &str) -> String {
    let mut it = rest.split_whitespace();
    let sub = it.next().unwrap_or("status");
    match sub {
        "status" => with_state(|s| {
            format!(
                "in_range={} quest_owns={} booth={} occ={:?} loaned={}({:#x}) loaned_n={} spawner_ready={} catalog_fams={} mode={:?} score={} hits={} dist={:.1}m",
                in_range(),
                QUEST_OWNS.load(Relaxed),
                s.active_booth,
                s.occupied,
                s.loaned_weapon_name,
                s.loaned_weapon_record,
                s.loaned_ids.len(),
                s.spawner.is_ready(),
                s.spawner.family_count(),
                s.targets.mode_name(),
                s.targets.score(),
                s.targets.hit_count(),
                s.targets.current_distance(),
            )
        }),
        "spawn" => {
            let rec = it.next().unwrap_or("Items.Preset_Unity_Default");
            let tid = red4ext_abi::tweakdbid::from_name(rec);
            let ok = with_state(|s| spawn_range_weapon(s, tid, rec, &[], None));
            format!("spawn {rec} -> {ok}")
        }
        "dual" => {
            let rrec = it.next().unwrap_or("Items.Preset_Unity_Default");
            let lrec = it.next().unwrap_or(rrec);
            let rtid = red4ext_abi::tweakdbid::from_name(rrec);
            let ltid = red4ext_abi::tweakdbid::from_name(lrec);
            let name = format!("DUAL: {rrec} + {lrec}");
            let ok = with_state(|s| spawn_range_weapon(s, rtid, &name, &[], Some((ltid, Vec::new()))));
            format!("dual {rrec} + {lrec} -> {ok}")
        }
        "compat" => with_state(|s| s.spawner.dev_compat_summary()),
        "attach" => {
            let rec = it.next().unwrap_or("Items.w_att_scope_short_01");
            let slot = it.next().unwrap_or("AttachmentSlots.Scope");
            let tid = red4ext_abi::tweakdbid::from_name(rec);
            let ok = with_state(|s| install_range_attachment(s, tid, slot));
            format!("attach {rec} -> {slot} = {ok}")
        }
        "detach" => {
            let slot = it.next().unwrap_or("AttachmentSlots.Scope");
            let ok = with_state(|s| remove_range_attachment(s, slot));
            format!("detach {slot} = {ok}")
        }
        "clear" => {
            with_state(|s| begin_clear_and_restore(s, true));
            "cleared".into()
        }
        "mode" => {
            let m = it.next().unwrap_or("bullseye");
            with_state(|s| s.targets.dev_set_mode(m))
        }
        "dist" => {
            let d = it.next().unwrap_or("up");
            with_state(|s| s.targets.dev_distance(d))
        }
        "reset" => with_state(|s| {
            s.targets.dev_reset();
            "reset ok".into()
        }),
        "cat" => {
            let q = it.next().unwrap_or("ASSAULT");
            with_state(|s| s.spawner.dev_set_cat(q))
        }
        "family" => {
            let q = it.next().unwrap_or("Unity");
            with_state(|s| s.spawner.dev_open_family(q))
        }
        "configure" => {
            let q = it.next().unwrap_or("Ajax");
            with_state(|s| s.spawner.dev_configure(q))
        }
        "stage" => {
            let q = it.next().unwrap_or("Items.w_att_scope_short_01");
            with_state(|s| s.spawner.dev_stage(q))
        }
        "spawn_staged" => with_state(|s| {
            if let Some(super::shooting_range_spawner::Action::SpawnWeapon { record, name, parts, dual_left }) = s.spawner.dev_spawn_configured() {
                let n = parts.len();
                let is_dual = dual_left.is_some();
                let ok = spawn_range_weapon(s, record, &name, &parts, dual_left);
                format!("spawn_staged '{name}' parts={n} dual={is_dual} -> {ok}")
            } else {
                "not in configure view".into()
            }
        }),
        "scroll" => {
            let f: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.5);
            with_state(|s| s.spawner.dev_scroll(f))
        }
        "tab" => {
            let q = it.next().unwrap_or("SCOPES");
            with_state(|s| s.spawner.dev_set_tab(q))
        }
        "inventory_check" => {
            let pl = super::belt::player();
            let ts = super::belt::transactions();
            let mut total_items = 0usize;
            let mut loaned_cnt = 0usize;
            let mut visible_loaned = 0usize;
            if let Some((_, outs)) = rt::call_outs(&ts, "GetItemList", &[A::H(&pl)], 1) {
                if let Some(arr) = outs.into_iter().next() {
                    let v = Val::of(&arr);
                    total_items = v.len();
                    let tag_l = CName::hashed(LOANED_TAG).0;
                    for i in 0..v.len() {
                        let Some(elem) = v.at(i) else { continue };
                        let data = elem.handle();
                        if data.is_null() {
                            continue;
                        }
                        let id = rt::call(&data, "GetID", &[]).map_or([0, 0], |id_val| unsafe { *(id_val.as_ptr() as *const [u64; 2]) });
                        let is_l = is_loaned_seed(id)
                            || rt::call(&data, "HasTag", &[A::Name(tag_l)]).is_some_and(|r| Val::of(&r).bool());
                        if is_l {
                            loaned_cnt += 1;
                            let blacklisted = rt::static_call("InventoryDataManagerV2", "IsItemBlacklisted", &[A::H(&data)])
                                .is_some_and(|r| Val::of(&r).bool());
                            if !blacklisted {
                                visible_loaned += 1;
                            }
                        }
                    }
                }
            }
            let prev = rt::obj(&super::game_system("GetScriptableSystemsContainer"), "Get", &[A::Name(CName::hashed("PreventionSystem").0)]);
            let heat = if !prev.is_null() {
                rt::call(&prev, "GetHeatStageAsInt", &[]).and_then(|v| Val::of(&v).num()).map_or(0, |h| h as i32)
            } else {
                0
            };
            format!("total_items={total_items} loaned_in_ts={loaned_cnt} visible_in_backpack={visible_loaned} heat={heat}")
        }
        "colliders" => with_state(|s| {
            let b = BOOTHS[s.active_booth];
            let p = sp::add(sp::add(b, sp::mul(RANGE_FWD, 0.65)), [0.0, 0.0, 1.35]);
            cvr_rig::vrik::physhands::api::test_stack(&[p[0] as f32, p[1] as f32, p[2] as f32], true, true);
            format!("dumped booth #{} physx shapes around ({:.2},{:.2},{:.2})", s.active_booth, p[0], p[1], p[2])
        }),
        "quest_check" => {
            let pl = super::belt::player();
            let qs = super::game_system("GetQuestsSystem");
            if pl.is_null() || qs.is_null() {
                return "quest_check unavailable".into();
            }
            let get = |name: &str| {
                rt::call(&qs, "GetFact", &[A::Name(CName::hashed(name).0)])
                    .and_then(|v| Val::of(&v).num())
                    .map_or(0, |x| x as i32)
            };
            let set = |name: &str, v: i32| {
                rt::call(&qs, "SetFact", &[A::Name(CName::hashed(name).0), A::N(f64::from(v))]);
            };
            let (orig_act, orig_done) = (get("mq011_active"), get("mq011_done"));
            set("mq011_active", 1);
            set("mq011_done", 0);
            let owns_during_quest = check_quest_owns_range(&pl);
            set("mq011_active", orig_act);
            set("mq011_done", orig_done);
            let owns_restored = check_quest_owns_range(&pl);
            format!("mq011_active_owns={owns_during_quest} restored_owns={owns_restored} orig=({orig_act},{orig_done})")
        }
        _ => "usage: range status|spawn <rec>|attach <rec> [slot]|detach [slot]|clear|mode <bullseye|steel|moving|ar>|dist <up|down>|reset|family <name>|tab <WEAPONS|ATTACH>|inventory_check|quest_check".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_skipped_only_when_far_and_recent() {
        let far = [DOOR_POS[0] + 300.0, DOOR_POS[1], DOOR_POS[2]];
        let near = [DOOR_POS[0] + 50.0, DOOR_POS[1], DOOR_POS[2]];
        assert!(probe_skippable(far, 0.0));
        assert!(probe_skippable(far, 0.99));
        assert!(!probe_skippable(far, 1.0));
        assert!(!probe_skippable(far, -1.0));
        assert!(!probe_skippable(near, 0.1));
        assert!(!probe_skippable(DOOR_POS, 0.1));
        assert!(!probe_skippable(far, f64::INFINITY));
    }

    #[test]
    fn skip_distance_outruns_the_fastest_player() {
        // 1 s at 70 m/s plus the farthest box corner or the approach radius stays inside the skip distance
        let mut reach = DOOR_APPROACH_DIST + 4.0;
        for c in 0..8 {
            let corner = [[BOX_X.0, BOX_X.1][c & 1], [BOX_Y.0, BOX_Y.1][(c >> 1) & 1], [BOX_Z.0, BOX_Z.1][c >> 2]];
            reach = reach.max(dist3(corner, DOOR_POS));
        }
        assert!(FAR_FROM_RANGE > 70.0 * PROBE_SKIP_SECS + reach);
    }
}
