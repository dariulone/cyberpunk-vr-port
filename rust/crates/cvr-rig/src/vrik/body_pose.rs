//! Bit-for-bit native Rust port of Blade Protocol VR 0.9.33 `native/mantis/body_pose.cpp`.
//!
//! Zero extra MinHook detours: plugs directly into our existing verified `anim_pose_hook.rs`
//! `pose_local_to_model` hook right BEFORE `npc_grip::pose_completed`, so hips/legs/wall-struggle
//! run in the exact same pose pass before VRNpcGrip bends the chest/head.
//!
//! All pose writes execute inside an SEH frame (`cvr_engine::code::guarded_call4`) and lock-free
//! `ACTIVE[0..2]` atomics make the common case (no active enemy body/wall pose) a 2-load no-op!

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use cvr_engine::code::{read, read_bytes};
use cvr_physhands::bp_body_pose::{
    fade, finite_command, scaled, Bone, Command, Retained, Skeleton, WallCommand, WallMemory,
    WallRig, BODY_BONE_NAMES, TOUCHED_BONES,
};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

const OBJECT_RIG: usize = 0x08;
const OBJECT_POSE: usize = 0x18;
const ENTITY_STATUS: usize = 0x156;
const STATUS_ATTACHED: u8 = 4;
const META_PARENTS: usize = 0x10;
const META_NAMES: usize = 0x20;
const ARRAY_SIZE: usize = 0x0C;
const MAX_BONES: u32 = 2048;

pub const STATUS_RELEASED: i32 = 0;
pub const STATUS_WAITING: i32 = 1;
pub const STATUS_APPLIED: i32 = 2;
pub const STATUS_NO_HOOK: i32 = -1;
pub const STATUS_NOT_ATTACHED: i32 = -2;
pub const STATUS_NO_SKELETON: i32 = -3;
pub const STATUS_BUSY: i32 = -5;
pub const STATUS_BROKEN: i32 = -6;
pub const STATUS_REFUSED: i32 = -7;

#[repr(C)]
struct PoseBuffer {
    bones: *mut Bone,
    capacity: u32,
    count: u32,
}

struct Hold {
    entity: usize,
    descriptor: usize,
    meta: usize,
    verified_bones_addr: usize,
    verified_bones_count: usize,
    rig: Skeleton,
    command: Command,
    asked: u64,
    released: u64,
    applied: u64,
    checked: u64,
    passes: u32,
    refused: u32,
    drop: f32,
    retained: Retained,
    wall_rig: WallRig,
    wall_memory: WallMemory,
    wall: WallCommand,
    wall_asked: u64,
    wall_released: u64,
    wall_applied: u64,
    wall_passes: u32,
    gaps: [f32; 2],
}

static BROKEN: AtomicBool = AtomicBool::new(false);
static ACTIVE: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static HOLDS: Mutex<[Option<Hold>; 2]> = Mutex::new([None, None]);

struct CachedMetaRig {
    meta: usize,
    names_ptr: usize,
    parents_ptr: usize,
    names_n: u32,
    rig: Skeleton,
    wall_rig: WallRig,
}

static METARIG_CACHE: Mutex<Vec<CachedMetaRig>> = Mutex::new(Vec::new());

#[inline]
fn valid_user_ptr(addr: usize, align_mask: usize) -> bool {
    addr >= 0x10000 && addr < 0x0000_7FFF_FFFF_FFFF && (addr & align_mask) == 0
}

#[inline]
fn tick_ms() -> u64 {
    // SAFETY: plain OS tick counter.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

fn drop_slot(holds: &mut [Option<Hold>; 2], slot: usize) {
    ACTIVE[slot].store(0, Release);
    holds[slot] = None;
}

/// Inspect a root animated object and verify its humanoid skeleton + 7 leg/hip bones + optional 35 wall-struggle bones.
fn humanoid(object: usize) -> Option<Hold> {
    if object == 0 || (object & 7) != 0 {
        return None;
    }
    let meta = read::<usize>(object + OBJECT_RIG)?;
    let descriptor = read::<usize>(object + OBJECT_POSE)?;
    if meta == 0 || descriptor == 0 || (meta & 7) != 0 || (descriptor & 7) != 0 {
        return None;
    }
    let names_ptr = read::<usize>(meta + META_NAMES)?;
    let names_n = read::<u32>(meta + META_NAMES + ARRAY_SIZE)?;
    let parents_ptr = read::<usize>(meta + META_PARENTS)?;
    let parents_n = read::<u32>(meta + META_PARENTS + ARRAY_SIZE)?;
    let desc_cap = read::<u32>(descriptor + 8)?;

    if names_n < 20
        || names_n > MAX_BONES
        || parents_n != names_n
        || desc_cap < names_n
        || desc_cap > MAX_BONES * 2
        || !valid_user_ptr(names_ptr, 7)
        || !valid_user_ptr(parents_ptr, 1)
    {
        return None;
    }
    let n = names_n as usize;
    // Fast path: all human NPCs share ~2-3 MetaRigs; reuse verified `(Skeleton, WallRig)` with zero SEH copy or scan.
    if let Ok(cache) = METARIG_CACHE.lock() {
        if let Some(hit) = cache.iter().find(|c| {
            c.meta == meta && c.names_ptr == names_ptr && c.parents_ptr == parents_ptr && c.names_n == names_n
        }) {
            return Some(Hold {
                entity: 0,
                descriptor,
                meta,
                verified_bones_addr: 0,
                verified_bones_count: 0,
                rig: hit.rig.clone(),
                command: Command::default(),
                asked: 0,
                released: 0,
                applied: 0,
                checked: 0,
                passes: 0,
                refused: 0,
                drop: 0.0,
                retained: Retained::default(),
                wall_rig: hit.wall_rig,
                wall_memory: WallMemory::default(),
                wall: WallCommand::default(),
                wall_asked: 0,
                wall_released: 0,
                wall_applied: 0,
                wall_passes: 0,
                gaps: [-1.0, -1.0],
            });
        }
    }

    // Read under SEH (`read_bytes`), NEVER `VirtualQuery` (a page-table walk on CP2077's huge heap costs 7-13 ms per call).
    let mut parents = vec![0i16; n];
    // SAFETY: `i16` is plain old data; bulk copy uses 1 SEH frame instead of `n` individual SEH reads.
    let parents_bytes = unsafe { core::slice::from_raw_parts_mut(parents.as_mut_ptr().cast::<u8>(), n * 2) };
    if !read_bytes(parents_ptr, parents_bytes) {
        return None;
    }
    let mut name_hashes = vec![0u64; n];
    // SAFETY: `u64` is plain old data; bulk copy uses 1 SEH frame instead of `n` individual SEH reads.
    let names_bytes = unsafe { core::slice::from_raw_parts_mut(name_hashes.as_mut_ptr().cast::<u8>(), n * 8) };
    if !read_bytes(names_ptr, names_bytes) {
        return None;
    }

    let mut touched = [-1i32; TOUCHED_BONES];
    for (i, wanted) in BODY_BONE_NAMES.iter().enumerate() {
        let h = CName::hashed(wanted).0;
        let idx = name_hashes.iter().position(|&x| x == h)?;
        touched[i] = idx as i32;
    }
    let rig = Skeleton { parents, touched };
    if !rig.valid() {
        return None;
    }
    let mut wall_rig = WallRig::default();
    wall_rig.find(|name| {
        let h = CName::hashed(name).0;
        name_hashes.iter().position(|&x| x == h).map_or(-1, |idx| idx as i32)
    });
    if let Ok(mut cache) = METARIG_CACHE.lock() {
        if cache.len() >= 16 {
            cache.remove(0);
        }
        cache.push(CachedMetaRig {
            meta,
            names_ptr,
            parents_ptr,
            names_n,
            rig: rig.clone(),
            wall_rig,
        });
    }

    Some(Hold {
        entity: 0,
        descriptor,
        meta,
        verified_bones_addr: 0,
        verified_bones_count: 0,
        rig,
        command: Command::default(),
        asked: 0,
        released: 0,
        applied: 0,
        checked: 0,
        passes: 0,
        refused: 0,
        drop: 0.0,
        retained: Retained::default(),
        wall_rig,
        wall_memory: WallMemory::default(),
        wall: WallCommand::default(),
        wall_asked: 0,
        wall_released: 0,
        wall_applied: 0,
        wall_passes: 0,
        gaps: [-1.0, -1.0],
    })
}

unsafe extern "C" fn solve_pass_guarded(
    holds_ptr: *mut c_void,
    descriptor_ptr: *mut c_void,
    meta_ptr: *mut c_void,
    _unused: *mut c_void,
) {
    let holds = &mut *(holds_ptr as *mut [Option<Hold>; 2]);
    let descriptor = descriptor_ptr as usize;
    let meta = meta_ptr as usize;
    let now = tick_ms();

    for slot in 0..2 {
        let should_drop = {
            let Some(hold) = holds[slot].as_mut() else {
                continue;
            };
            if hold.descriptor != descriptor || hold.meta != meta {
                continue;
            }
            let pb = &*(descriptor as *const PoseBuffer);
            let count = pb.count as usize;
            let cap = pb.capacity as usize;
            let bones_addr = pb.bones as usize;
            if !valid_user_ptr(bones_addr, 7)
                || count < hold.rig.parents.len()
                || count > cap
                || count > (MAX_BONES as usize) * 2
            {
                continue;
            }
            // Runs inside `guarded_call4` (SEH-guarded) on the engine's own PoseBuffer: never call `VirtualQuery` here
            // (7-13 ms kernel page-table walk on CP2077's heap region).
            hold.verified_bones_addr = bones_addr;
            hold.verified_bones_count = count;
            let bones = core::slice::from_raw_parts_mut(pb.bones, count);
            let weight = if hold.asked != 0 {
                fade(now, hold.asked, hold.released)
            } else {
                0.0
            };
            let upper = if hold.wall_asked != 0 {
                fade(now, hold.wall_asked, hold.wall_released)
            } else {
                0.0
            };
            if hold.wall_asked != 0 && upper <= 0.0 {
                hold.wall_memory.restore(&hold.wall_rig, bones);
                hold.wall_memory = WallMemory::default();
                hold.wall_asked = 0;
                hold.wall_applied = 0;
            }
            if weight <= 0.0 {
                hold.retained.restore(&hold.rig, bones);
                if upper <= 0.0 {
                    true
                } else {
                    hold.asked = 0;
                    false
                }
            } else {
                if let Some(lowered) = hold.retained.apply(&hold.rig, bones, scaled(&hold.command, weight)) {
                    hold.drop = lowered;
                    hold.applied = now;
                    hold.passes = hold.passes.wrapping_add(1);
                } else {
                    hold.refused = hold.refused.wrapping_add(1);
                }
                false
            }
        };
        if should_drop {
            drop_slot(holds, slot);
            continue;
        }
        if let Some(hold) = holds[slot].as_mut() {
            if hold.descriptor == descriptor && hold.meta == meta && hold.wall_asked != 0 {
                let upper = fade(now, hold.wall_asked, hold.wall_released);
                if upper > 0.0 {
                    let pb = &*(descriptor as *const PoseBuffer);
                    let bones = core::slice::from_raw_parts_mut(pb.bones, pb.count as usize);
                    hold.gaps = hold
                        .wall_memory
                        .apply(&hold.rig, &hold.wall_rig, bones, &hold.wall, upper);
                    hold.wall_applied = now;
                    hold.wall_passes = hold.wall_passes.wrapping_add(1);
                }
            }
        }
    }
}

/// Called from `anim_pose_hook.rs::pose_local_to_model` right BEFORE `npc_grip::pose_completed`.
#[inline]
pub fn before_conversion(descriptor: usize, meta: usize) {
    if descriptor == 0
        || (ACTIVE[0].load(Acquire) != descriptor && ACTIVE[1].load(Acquire) != descriptor)
    {
        return;
    }
    if BROKEN.load(Relaxed) {
        return;
    }
    let Ok(mut guard) = HOLDS.lock() else { return };
    if BROKEN.load(Relaxed) {
        return;
    }
    // SAFETY: guarded_call4 catches any SEH fault inside pose manipulation and disables body_pose cleanly.
    let ok = unsafe {
        cvr_engine::code::guarded_call4(
            solve_pass_guarded as *const () as usize,
            (&mut *guard as *mut [Option<Hold>; 2]).cast(),
            descriptor as *mut c_void,
            meta as *mut c_void,
            core::ptr::null_mut(),
        )
    };
    if ok.is_none() {
        BROKEN.store(true, Relaxed);
        ACTIVE[0].store(0, Release);
        ACTIVE[1].store(0, Release);
        *guard = [None, None];
    }
}

fn command(
    entity: &Handle,
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    upper: bool,
    find_root: &dyn Fn() -> usize,
) -> [f32; 4] {
    if BROKEN.load(Relaxed) {
        return [0.0, 0.0, 0.0, STATUS_BROKEN as f32];
    }
    let id = entity.instance as usize;
    if id == 0 || read::<u8>(id + ENTITY_STATUS) != Some(STATUS_ATTACHED) {
        return [0.0, 0.0, 0.0, STATUS_NOT_ATTACHED as f32];
    }
    let now = tick_ms();
    let on = a[3] >= 0.5;
    let asked = Command {
        hips: [a[0], a[1], a[2]],
        feet: [[b[0], b[1], b[2]], [c[0], c[1], c[2]]],
        hang: a[3] - 1.0,
    };
    let pose = WallCommand {
        point: [a[0], a[1], a[2]],
        out: [b[0], b[1], b[2]],
        grip: [c[0], c[1]],
        look: c[2],
        effort: c[3],
    };
    if on && (if upper { !pose.valid() } else { !finite_command(&asked) }) {
        return [0.0, 0.0, 0.0, STATUS_REFUSED as f32];
    }

    // Perform quick slot inspection under the lock; run `find_root()` / `humanoid()` OUTSIDE `HOLDS.lock()`
    // so `redDispatcher` animation worker threads NEVER stall waiting on GameThread!
    enum Plan {
        Ready(usize),
        NeedNew(usize),
        NeedRecheck { slot: usize, prev_desc: usize, prev_meta: usize },
    }
    let plan = {
        let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        let mut slot = 2usize;
        for i in 0..2 {
            if let Some(ref h) = holds[i] {
                let last_t = h.asked.max(h.applied).max(h.wall_asked);
                if now.saturating_sub(last_t) > 1000 {
                    drop_slot(&mut holds, i);
                } else if h.entity == id {
                    slot = i;
                }
            }
        }
        if !on {
            if slot < 2 {
                if let Some(ref mut h) = holds[slot] {
                    let stamp = if upper { &mut h.wall_released } else { &mut h.released };
                    if *stamp == 0 {
                        *stamp = now;
                    }
                }
            }
            return [0.0, 0.0, 0.0, STATUS_RELEASED as f32];
        }
        if slot == 2 {
            let free = if holds[0].is_none() {
                0
            } else if holds[1].is_none() {
                1
            } else {
                return [0.0, 0.0, 0.0, STATUS_BUSY as f32];
            };
            Plan::NeedNew(free)
        } else if let Some(ref h) = holds[slot] {
            if now.saturating_sub(h.checked) > 250 {
                Plan::NeedRecheck { slot, prev_desc: h.descriptor, prev_meta: h.meta }
            } else {
                Plan::Ready(slot)
            }
        } else {
            return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
        }
    };

    let (slot, prebuilt_new, recheck_result) = match plan {
        Plan::Ready(slot) => (slot, None, None),
        Plan::NeedNew(slot) => {
            let obj = find_root();
            let Some(mut found) = humanoid(obj) else {
                return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
            };
            found.entity = id;
            found.checked = now;
            (slot, Some(found), None)
        }
        Plan::NeedRecheck { slot, prev_desc, prev_meta } => {
            let obj = find_root();
            if obj == 0 || (obj & 7) != 0 {
                let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
                if holds[slot].as_ref().is_some_and(|h| h.entity == id) {
                    drop_slot(&mut holds, slot);
                }
                return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
            }
            let cur_meta = read::<usize>(obj + OBJECT_RIG).unwrap_or(0);
            let cur_desc = read::<usize>(obj + OBJECT_POSE).unwrap_or(0);
            if cur_meta == prev_meta && cur_desc == prev_desc && cur_meta != 0 && cur_desc != 0 {
                // Fast path: rig & pose descriptor pointers unchanged -> zero skeleton rebuild!
                (slot, None, Some(None))
            } else {
                let Some(again) = humanoid(obj) else {
                    let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
                    if holds[slot].as_ref().is_some_and(|h| h.entity == id) {
                        drop_slot(&mut holds, slot);
                    }
                    return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
                };
                (slot, None, Some(Some(again)))
            }
        }
    };

    let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = prebuilt_new {
        let desc = found.descriptor;
        holds[slot] = Some(found);
        ACTIVE[slot].store(desc, Release);
    } else if let Some(maybe_again) = recheck_result {
        let Some(ref mut hold) = holds[slot] else {
            return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
        };
        if hold.entity != id {
            return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
        }
        hold.checked = now;
        if let Some(again) = maybe_again {
            if again.descriptor != hold.descriptor || again.meta != hold.meta {
                hold.descriptor = again.descriptor;
                hold.meta = again.meta;
                hold.verified_bones_addr = 0;
                hold.verified_bones_count = 0;
                hold.rig = again.rig;
                hold.retained = Retained::default();
                hold.wall_rig = again.wall_rig;
                hold.wall_memory = WallMemory::default();
                hold.wall_passes = 0;
                hold.wall_asked = 0;
                hold.wall_applied = 0;
                ACTIVE[slot].store(hold.descriptor, Release);
            }
        }
    }

    let Some(hold) = holds[slot].as_mut() else {
        return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
    };
    if hold.entity != id {
        return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
    }
    if upper {
        if !hold.wall_rig.valid(&hold.rig) {
            return [0.0, 0.0, 0.0, STATUS_NO_SKELETON as f32];
        }
        hold.wall = pose;
        hold.wall_released = 0;
        hold.wall_asked = now;
        let status = if hold.wall_applied != 0 && now.saturating_sub(hold.wall_applied) <= 250 {
            STATUS_APPLIED
        } else {
            STATUS_WAITING
        };
        return [hold.wall_passes as f32, hold.gaps[0], hold.gaps[1], status as f32];
    }

    hold.released = 0;
    hold.command = asked;
    hold.asked = now;
    let status = if hold.applied != 0 && now.saturating_sub(hold.applied) <= 250 {
        STATUS_APPLIED
    } else {
        STATUS_WAITING
    };
    [hold.passes as f32, hold.drop, hold.refused as f32, status as f32]
}

/// Exact `PCOMantisBodyPose(target, hips, leftFoot, rightFoot)` equivalent.
/// Returns `[passes, drop_m, refused, status]` (`status == 2` Applied, `1` Waiting, `0` Released, `< 0` Error).
pub fn set_body_pose(
    entity: &Handle,
    hips: [f32; 4],
    left_foot: [f32; 4],
    right_foot: [f32; 4],
    find_root: &dyn Fn() -> usize,
) -> [f32; 4] {
    command(entity, hips, left_foot, right_foot, false, find_root)
}

/// Exact `PCOMantisWallPose(target, contact, outward, weights)` equivalent.
/// Returns `[wall_passes, gap_left_m, gap_right_m, status]`.
pub fn set_wall_pose(
    entity: &Handle,
    contact: [f32; 4],
    outward: [f32; 4],
    weights: [f32; 4],
    find_root: &dyn Fn() -> usize,
) -> [f32; 4] {
    command(entity, contact, outward, weights, true, find_root)
}

/// Release all enemy body/wall pose slots on detach/reset.
pub fn clear_all() {
    let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    drop_slot(&mut holds, 0);
    drop_slot(&mut holds, 1);
    BROKEN.store(false, Relaxed);
    if let Ok(mut cache) = METARIG_CACHE.lock() {
        cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::mantis_victim_tracks::{Frame, JOINTS, JOINT_COUNT, MA_HIT, MB_HIT, PARENTS, WA_HIT};
    use cvr_physhands::bp_body_pose::*;

    fn test_skeleton() -> Skeleton {
        let find = |name: &str| -> i32 {
            if name == "Root" {
                return 0;
            }
            JOINTS.iter().position(|&j| j == name).map_or(-1, |i| i as i32 + 1)
        };
        let mut parents = Vec::with_capacity(JOINT_COUNT + 1);
        parents.push(-1i16);
        for &p in &PARENTS {
            parents.push(find(p) as i16);
        }
        let mut touched = [-1i32; TOUCHED_BONES];
        for (i, &n) in BODY_BONE_NAMES.iter().enumerate() {
            touched[i] = find(n);
        }
        Skeleton { parents, touched }
    }

    fn test_pose(frame: &Frame) -> Vec<Bone> {
        let mut bones = vec![Bone::default(); JOINT_COUNT + 1];
        for i in 0..JOINT_COUNT {
            bones[i + 1].position = [frame[i].position[0], frame[i].position[1], frame[i].position[2], 0.0];
            bones[i + 1].rotation = frame[i].rotation;
        }
        bones
    }

    fn apart(a: V3, b: V3) -> f32 {
        let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    }

    fn turned(a: Quat, b: Quat) -> f32 {
        let d = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs();
        2.0 * d.min(1.0).acos()
    }

    fn qmul(a: Quat, b: Quat) -> Quat {
        [
            a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
            a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
            a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
            a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
        ]
    }

    fn qrot_x(q: Quat) -> f32 {
        let v = [1.0f32, 0.0, 0.0, 0.0];
        let inv = [-q[0], -q[1], -q[2], q[3]];
        qmul(qmul(q, v), inv)[0]
    }

    fn bones_eq(a: &[Bone], b: &[Bone]) -> bool {
        a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.eq_bits(y))
    }

    /// Exact port of `body_pose_test.cpp::poses()` across all 3 real game rigs (MA, MB, WA).
    #[test]
    fn real_rigs_body_pose_hips_knees_and_feet() {
        let rig = test_skeleton();
        assert!(rig.valid(), "captured human skeleton accepted");
        let mut wrong = rig.clone();
        wrong.touched.swap(2, 5);
        assert!(!wrong.valid(), "crossed legs refused");

        let clips: [&[Frame]; 3] = [&MA_HIT, &MB_HIT, &WA_HIT];
        let moves = [
            Command { hips: [0.12, 0.0, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [-0.20, 0.05, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, -0.25, 0.0], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, 0.18, -0.12], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.0, 0.0, -0.30], feet: [[0.0; 3]; 2], hang: 0.0 },
            Command { hips: [0.08, 0.0, 0.0], feet: [[-0.25, 0.0, 0.0], [0.0; 3]], hang: 0.0 },
            Command { hips: [0.0, -0.05, 0.0], feet: [[0.0, 0.22, 0.0], [0.0, -0.08, 0.10]], hang: 0.0 },
        ];
        for clip in clips {
            for f in (0..clip.len()).step_by(9) {
                for mv in moves {
                    let rest = test_pose(&clip[f]);
                    let mut bones = rest.clone();
                    let lowered = solve(&rig, &mut bones, mv).expect("standing pose can be moved");
                    let hips_was = place_of(&rig, &rest, rig.hips()).unwrap().p;
                    let hips = place_of(&rig, &bones, rig.hips()).unwrap().p;
                    assert!((hips[0] - hips_was[0] - mv.hips[0]).abs() < 1e-3);
                    assert!((hips[1] - hips_was[1] - mv.hips[1]).abs() < 1e-3);
                    assert!(hips[2] <= hips_was[2] + 1e-3);
                    assert!(hips[2] >= hips_was[2] - MAX_HIP_DROP - 1e-3);
                    assert!((hips_was[2] - hips[2] - lowered).abs() < 1e-3);
                    for side in 0..2 {
                        let foot = place_of(&rig, &bones, rig.foot(side)).unwrap().p;
                        let rfoot = place_of(&rig, &rest, rig.foot(side)).unwrap().p;
                        let wanted = [
                            rfoot[0] + mv.feet[side][0],
                            rfoot[1] + mv.feet[side][1],
                            rfoot[2] + mv.feet[side][2],
                        ];
                        assert!(apart(foot, wanted) < 0.012, "feet stay planted");
                        assert!(
                            turned(
                                place_of(&rig, &bones, rig.foot(side)).unwrap().q,
                                place_of(&rig, &rest, rig.foot(side)).unwrap().q
                            ) < 0.01,
                            "soles stay flat"
                        );
                        let l_now = apart(
                            place_of(&rig, &bones, rig.upper(side)).unwrap().p,
                            place_of(&rig, &bones, rig.shin(side)).unwrap().p,
                        );
                        let l_was = apart(
                            place_of(&rig, &rest, rig.upper(side)).unwrap().p,
                            place_of(&rig, &rest, rig.shin(side)).unwrap().p,
                        );
                        assert!((l_now - l_was).abs() < 1e-3, "bones keep length");
                    }
                    for i in 0..bones.len() {
                        if !rig.touched.contains(&(i as i32)) {
                            assert!(bones[i].eq_bits(&rest[i]), "no other bone written");
                        }
                    }
                }
            }
        }
        // Smooth crouch + scaled body + corrupt pose rejection
        let rest = test_pose(&MA_HIT[0]);
        let mut prev = [
            place_of(&rig, &rest, rig.shin(0)).unwrap().p,
            place_of(&rig, &rest, rig.shin(1)).unwrap().p,
        ];
        for i in 1..=60 {
            let mut bones = rest.clone();
            assert!(solve(&rig, &mut bones, Command { hips: [0.0, 0.0, -0.005 * i as f32], ..Default::default() }).is_some());
            for side in 0..2 {
                let knee = place_of(&rig, &bones, rig.shin(side)).unwrap().p;
                assert!(apart(knee, prev[side]) < 0.05);
                prev[side] = knee;
            }
        }
        let mut flat = rest.clone();
        flat[rig.hips() as usize].scale[1] = 0.4;
        assert!(solve(&rig, &mut flat, Command { hips: [0.1, 0.0, 0.0], ..Default::default() }).is_none());
        let mut bad = rest.clone();
        bad[rig.upper(0) as usize].rotation[0] = f32::NAN;
        let copy = bad.clone();
        assert!(solve(&rig, &mut bad, Command { hips: [0.1, 0.0, 0.0], ..Default::default() }).is_none());
        assert!(bones_eq(&bad, &copy));
    }

    /// Exact port of `body_pose_test.cpp::lifted()` and `retained()`.
    #[test]
    fn real_rigs_lifted_hanging_and_retained_undo() {
        let rig = test_skeleton();
        let clips: [&[Frame]; 3] = [&MA_HIT, &MB_HIT, &WA_HIT];
        for clip in clips {
            for f in (0..clip.len()).step_by(9) {
                let rest = test_pose(&clip[f]);
                for hang in [0.0f32, 0.4, 1.0] {
                    for lift in [0.12f32, 0.30, 0.50] {
                        let mut bones = rest.clone();
                        let mv = Command {
                            hips: [0.30, -0.35, lift],
                            feet: [[0.30, -0.30, lift], [0.30, -0.30, lift]],
                            hang,
                        };
                        let lowered = solve(&rig, &mut bones, mv).unwrap();
                        assert!(lowered < 0.12);
                        let was = place_of(&rig, &rest, rig.hips()).unwrap().p;
                        let hips = place_of(&rig, &bones, rig.hips()).unwrap().p;
                        assert!((hips[2] - was[2] - lift + lowered).abs() < 1e-3);
                        assert!((hips[0] - was[0] - 0.30).abs() < 1e-3);
                        for side in 0..2 {
                            let foot = place_of(&rig, &bones, rig.foot(side)).unwrap().p;
                            let ground = place_of(&rig, &rest, rig.foot(side)).unwrap().p;
                            assert!(foot[2] > ground[2] + 0.05);
                            if hang == 1.0 && lift >= 0.25 {
                                let hip = place_of(&rig, &bones, rig.upper(side)).unwrap().p;
                                assert!((foot[0] - hip[0]).hypot(foot[1] - hip[1]) < 0.32);
                                assert!(foot[2] < hip[2] - 0.45);
                                let tip = turned(
                                    place_of(&rig, &bones, rig.foot(side)).unwrap().q,
                                    place_of(&rig, &rest, rig.foot(side)).unwrap().q,
                                );
                                assert!((tip - TOE_DROP).abs() < 0.01);
                            }
                        }
                    }
                }
            }
        }

        // Retained undo & copy buffer
        let rest = test_pose(&MA_HIT[0]);
        let later = test_pose(&MA_HIT[9]);
        let mv = Command { hips: [0.10, 0.0, 0.0], ..Default::default() };
        let further = Command { hips: [0.16, 0.0, 0.0], ..Default::default() };
        let mut memory = Retained::default();
        let mut bones = rest.clone();
        assert!(memory.apply(&rig, &mut bones, mv).is_some());
        let once = bones.clone();
        for _ in 0..5 {
            assert!(memory.apply(&rig, &mut bones, mv).is_some());
        }
        assert!(bones_eq(&bones, &once));
        assert!(memory.apply(&rig, &mut bones, further).is_some());
        assert!((place_of(&rig, &bones, rig.hips()).unwrap().p[0] - place_of(&rig, &rest, rig.hips()).unwrap().p[0] - 0.16).abs() < 1e-3);
        let mut elsewhere = bones.clone();
        assert!(memory.apply(&rig, &mut elsewhere, mv).is_some());
        assert!((place_of(&rig, &elsewhere, rig.hips()).unwrap().p[0] - place_of(&rig, &rest, rig.hips()).unwrap().p[0] - 0.10).abs() < 1e-3);
        let fresh = rig.shin(0) as usize;
        bones[fresh] = later[fresh];
        memory.restore(&rig, &mut bones);
        for &b in &rig.touched {
            let i = b as usize;
            let expected = if i == fresh { &later[i] } else { &rest[i] };
            assert_eq!(bones[i].rotation, expected.rotation);
        }
    }

    /// Exact port of `body_pose_test.cpp::wallPoses()` across MA/MB/WA rigs, all angles & efforts.
    #[test]
    fn real_rigs_wall_pose_elbows_wrists_and_restore() {
        let rig = test_skeleton();
        let mut wall = WallRig::default();
        wall.find(|name| JOINTS.iter().position(|&j| j == name).map_or(-1, |i| i as i32 + 1));
        assert!(wall.valid(&rig), "upper wall chains found");

        let clips: [&[Frame]; 3] = [&MA_HIT, &MB_HIT, &WA_HIT];
        for body in [0.0f32, 1.4, -1.4] {
            for clip in clips {
                for frame in clip.iter().step_by(5) {
                    let mut initial = test_pose(frame);
                    let turn = [0.0, 0.0, (body * 0.5).sin(), (body * 0.5).cos()];
                    let hi = rig.hips() as usize;
                    initial[hi].rotation = qmul(turn, initial[hi].rotation);
                    for angle in [-0.70f32, 0.0, 0.70] {
                        for effort in [0.0f32, 1.0] {
                            let mut bones = initial.clone();
                            let chest = place_of(&rig, &bones, wall.index[1]).unwrap().p;
                            let axis = [angle.sin(), angle.cos(), 0.0];
                            let k = 0.19 + 0.035 * effort;
                            let cmd = WallCommand {
                                point: [chest[0] + axis[0] * k, chest[1] + axis[1] * k, chest[2]],
                                out: axis,
                                grip: [1.0, 1.0],
                                look: 0.7,
                                effort,
                            };
                            let mut mem = WallMemory::default();
                            let gaps = mem.apply(&rig, &wall, &mut bones, &cmd, 1.0);
                            for j in 0..2 {
                                let fore = &bones[wall.index[4 + 4 * j] as usize];
                                let hand = &bones[wall.index[5 + 4 * j] as usize];
                                if gaps[j] < 0.0 {
                                    assert!(body != 0.0, "facing body keeps both hands on blade");
                                    continue;
                                }
                                assert!(gaps[j].is_finite());
                                if gaps[j] > 0.02 {
                                    continue;
                                }
                                assert!(fore.rotation[0].hypot(fore.rotation[1]) < 0.001);
                                assert!(fore.rotation[2] <= 0.0);
                                assert!(fore.rotation[3] >= 0.34);
                                assert!(qrot_x(hand.rotation) > 0.55);
                                assert!((hand.rotation[0] / hand.rotation[3]).atan().abs() < 0.78);
                            }
                            assert!(gaps[0] >= 0.0 || gaps[1] >= 0.0);
                            mem.restore(&wall, &mut bones);
                            assert!(bones_eq(&bones, &initial));
                        }
                    }
                }
            }
        }

        // Repeatability & no drift across 60 frames
        for frame in [&MA_HIT[0], &MB_HIT[0], &WA_HIT[0]] {
            let mut bones = test_pose(frame);
            let rest = bones.clone();
            let chest = place_of(&rig, &rest, wall.index[1]).unwrap().p;
            let mut cmd = WallCommand {
                point: [chest[0], chest[1] + 0.17, chest[2]],
                out: [0.0, 1.0, 0.0],
                grip: [1.0, 1.0],
                look: 0.9,
                effort: 0.6,
            };
            let mut mem = WallMemory::default();
            let gaps = mem.apply(&rig, &wall, &mut bones, &cmd, 1.0);
            assert!(gaps[0] >= 0.0 && gaps[1] >= 0.0 && gaps[0] < 0.16 && gaps[1] < 0.16);
            let once = bones.clone();
            for _ in 0..60 {
                mem.apply(&rig, &wall, &mut bones, &cmd, 1.0);
            }
            assert!(bones_eq(&bones, &once), "no wall drift");
            mem.restore(&wall, &mut bones);
            assert!(bones_eq(&bones, &rest), "wall release restores pose");
            cmd.grip[0] = 0.0;
            mem.apply(&rig, &wall, &mut bones, &cmd, 1.0);
            assert!(bones[wall.index[4] as usize].eq_bits(&rest[wall.index[4] as usize]), "left arm spared");
            cmd.point[0] = f32::NAN;
            assert!(!cmd.valid());
        }
    }
}
