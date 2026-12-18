//! THE HANDS ON A LOOSE THING -- a gun let go of (gun_flight.rs), a magazine dropped (reload_mag.rs): its exact shape
//! (grips/CyberpunkVR_WeaponShapes.bin, cvr-physhands' part_shape.rs) against the drawn hands' balls (hand_contact.rs,
//! cvr-rig's hand_shape.rs). It follows the hand it touches (made its slot's child) a moment after the last touch. The hand
//! that let go of it does not touch it with its fingers until they are clear of it (opening, they would knock it away),
//! nor, thrown fast, with any of it; a ball of a hand that is in it grows back out of it.
use super::gun_flight::{attach_to_hand, place, set_local, slot_component, world_pose};
use crate::script_call::{call_native, method, Ret, Value};
use cvr_host::log;
use cvr_physhands::hand_contact::{self as hc, Sphere};
use cvr_physhands::loose_body::{self as lb, Body, Q, V3};
use cvr_physhands::part_shape::{Compound, Library};
use red4ext_abi::handle::Handle;
use std::sync::Mutex;

/// It follows a hand this long after the last touch, seconds; a hand's ball in it grows back this fast, m/s.
const HAND_KEEP: f64 = 0.12;
const HAND_GROW: f64 = 0.06;
/// The hand that let it go stays out of it at least this long, s: its fingers and palm following through a toss
/// are part of the throw (the release velocity has the hand's motion), not an accidental second blow to the gun.
const FREE_MIN: f64 = 0.26;
/// Extended suppression window (600 ms) for two-handed weapon throws so long rifles clear both hands cleanly.
pub(super) const FREE_MIN_TWO_HAND: f64 = 0.60;
/// ...and while the thing still rises from it, up to this long, s: a hand following a gun it tossed up meets it again
/// only on its way down (to land on it), not on the way up (it struck it and sent it off on a crooked path)
const FREE_RISING_MOST: f64 = 0.6;

/// What of a hand does not touch the thing until it is clear of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Free {
    #[default]
    Nothing,
    Fingers,
    All,
}
fn m<T: Ret>(o: &Handle, name: &str, values: &[Value]) -> Option<T> {
    if o.is_null() {
        return None;
    }
    // SAFETY: the caller's live object, held.
    unsafe { method::<T>(o.instance, name, values) }
}
fn f3(v: [f32; 4]) -> V3 {
    [0, 1, 2].map(|k| f64::from(v[k]))
}
static LIBRARY: Mutex<Option<Option<Library>>> = Mutex::new(None);
static LIBRARY_LOADING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PENDING_PARTS: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);

/// Ensure `CyberpunkVR_WeaponShapes.bin` loads asynchronously off the GameThread (avoids 15 ms first-draw hitch).
fn kick_library_load() {
    if LIBRARY_LOADING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("cvr_wshapes_io".into()).spawn(|| {
        let path = cvr_host::paths::file(cvr_host::paths::Folder::Grips, "CyberpunkVR_WeaponShapes.bin");
        let l = std::fs::read(&path).ok().and_then(Library::new);
        match &l {
            Some(l) => log!("[GunFlight] {} exact weapon shapes\n", l.len()),
            None => log!("[GunFlight] no exact weapon shapes ({})\n", path.display()),
        }
        let mut g = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
        if g.is_none() {
            *g = Some(l);
        }
    });
}

/// Queue missing `Part` BVH builds onto a background worker thread so GameThread never stalls 9–15 ms on weapon draw.
fn kick_part_builds(jobs: Vec<(u64, Vec<u8>)>) {
    if jobs.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("cvr_wshapes_bvh".into()).spawn(move || {
        let built: Vec<(u64, Option<std::sync::Arc<cvr_physhands::part_shape::Part>>)> =
            jobs.into_iter().map(|(h, bytes)| (h, Library::parse_record(&bytes))).collect();
        {
            let mut g = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(Some(lib)) = g.as_mut() {
                for (h, p) in &built {
                    lib.insert_built(*h, p.clone());
                }
            }
        }
        let mut pend = PENDING_PARTS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(set) = pend.as_mut() {
            for (h, _) in &built {
                set.remove(h);
            }
        }
    });
}

/// Non-blocking result for held weapon shape lookup on the GameThread.
pub(super) enum ExactShapePoll {
    Ready(Option<Compound>),
    Pending,
}

/// Non-blocking exact-shape build for `hand_collision`: never blocks GameThread on disk I/O or BVH construction.
pub(super) fn exact_shape_without_nonblocking(weapon: &Handle, skip: Option<u64>) -> ExactShapePoll {
    let comps = crate::engine_objects::entity_components(weapon);
    let mut hashes: Vec<(Handle, u64)> = Vec::with_capacity(comps.len());
    for c in comps {
        if let Some(h) = crate::engine_objects::component_resource(&c) {
            hashes.push((c, h));
        }
    }
    let mut jobs: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut any_pending = false;
    {
        let g = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
        let Some(opt_lib) = g.as_ref() else {
            drop(g);
            kick_library_load();
            return ExactShapePoll::Pending;
        };
        let Some(lib) = opt_lib.as_ref() else {
            return ExactShapePoll::Ready(None);
        };
        let mut pend = PENDING_PARTS.lock().unwrap_or_else(|p| p.into_inner());
        let pend_set = pend.get_or_insert_with(Default::default);
        let mut check_hash = |h: u64| {
            if lib.part_cached(h).is_none() {
                any_pending = true;
                if pend_set.insert(h) {
                    if let Some(bytes) = lib.record_bytes(h) {
                        jobs.push((h, bytes));
                    }
                }
            }
        };
        if let Some(sh) = skip {
            check_hash(sh);
        }
        for (_, h) in &hashes {
            check_hash(*h);
        }
    }
    if any_pending {
        kick_part_builds(jobs);
        return ExactShapePoll::Pending;
    }
    ExactShapePoll::Ready(exact_shape_without(weapon, skip))
}

/// The weapon's exact shape: its enabled mesh components' (the file's by each mesh's path), each at its place in the gun.
pub(super) fn exact_shape(weapon: &Handle) -> Option<Compound> {
    exact_shape_without(weapon, None)
}
/// The same without the mesh whose path's hash is `skip` (a magazine out of the gun: its component stays, hidden by
/// its bones' scale).
pub(super) fn exact_shape_without(weapon: &Handle, skip: Option<u64>) -> Option<Compound> {
    let mut lib = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
    let lib = lib
        .get_or_insert_with(|| {
            let path = cvr_host::paths::file(cvr_host::paths::Folder::Grips, "CyberpunkVR_WeaponShapes.bin");
            let l = std::fs::read(&path).ok().and_then(Library::new);
            match &l {
                Some(l) => log!("[GunFlight] {} exact weapon shapes\n", l.len()),
                None => log!("[GunFlight] no exact weapon shapes ({})\n", path.display()),
            }
            l
        })
        .as_mut()?;
    let (wp, wq) = world_pose(weapon)?;
    let skip_part = skip.and_then(|h| lib.part(h));
    let mut out = Compound::default();
    let comps = crate::engine_objects::entity_components(weapon);
    // Tsunami Nue carries both unskinned `mag_std_01` (centered mesh, shifted by Bone/IBM at runtime!) and
    // `mag_stdr_01` (already in seated weapon coordinates `Z = -125.5..+5.9 mm`). If `mag_stdr_01` is enabled
    // and loaded in `CyberpunkVR_WeaponShapes.bin`, prefer it over the unskinned centered `mag_std_01` so
    // the held-gun collider matches the visual magazine instead of sitting 63.3 mm too high!
    let has_seated_stdr = skip.is_none()
        && comps.iter().any(|c| {
            super::belt::comp_name(c).contains("mag_stdr")
                && m::<bool>(c, "IsEnabled", &[]) != Some(false)
                && crate::engine_objects::component_resource(c).and_then(|h| lib.part(h)).is_some()
        });
    for c in comps {
        let Some(hash) = crate::engine_objects::component_resource(&c) else { continue };
        if Some(hash) == skip || m::<bool>(&c, "IsEnabled", &[]) == Some(false) {
            continue;
        }
        let cname = super::belt::comp_name(&c);
        if skip.is_some() && cname.contains("mag_std") {
            // Guns like Unity and Tamayura carry an enabled reload-duplicate mag mesh (mag_stdr_01) alongside mag_std_01;
            // when the magazine is out of the gun, exclude both so no ghost magazine remains in the collision shape.
            continue;
        }
        let Some(part) = lib.part(hash) else { continue };
        if has_seated_stdr && cname.contains("mag_std") && !cname.contains("mag_stdr") && part.hi[2] > 0.03 {
            // Skip centered unskinned `mag_std_01` (e.g. Tsunami Nue `Z=-65..+66mm`) when `mag_stdr_01` supplies the seated shape!
            continue;
        }
        if let Some(sp) = &skip_part {
            if (0..3).all(|k| (sp.lo[k] - part.lo[k]).abs() < 0.006 && (sp.hi[k] - part.hi[k]).abs() < 0.006) {
                continue;
            }
        }
        // the component's place in the gun (a magazine, a rail and a frame are at its origin; a sight is on its rail)
        let (mut p, mut q) = ([0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        if let Some(l2w) = m::<[[f32; 4]; 4]>(&c, "GetLocalToWorld", &[]) {
            let at = f3(l2w[3]);
            let x = f3(l2w[0]);
            let y = f3(l2w[1]);
            let z = f3(l2w[2]);
            if lb::len(x) > 0.5 && lb::len(y) > 0.5 && lb::len(lb::sub(at, wp)) < 1.5 {
                let cq = lb::from_axes(lb::scale(x, 1.0 / lb::len(x)), lb::scale(y, 1.0 / lb::len(y)), lb::scale(z, 1.0 / lb::len(z).max(1e-6)));
                p = lb::qrot(lb::qconj(wq), lb::sub(at, wp));
                q = lb::qnorm(lb::qmul(lb::qconj(wq), cq));
            }
        }
        // two magazines of one shape in one place (the standard and the extended one of a gun: one is hidden): once
        let same = |o: &(std::sync::Arc<cvr_physhands::part_shape::Part>, [f32; 3], [f32; 4])| {
            (0..3).all(|k| (o.0.lo[k] - part.lo[k]).abs() < 0.004 && (o.0.hi[k] - part.hi[k]).abs() < 0.004 && (f64::from(o.1[k]) - p[k]).abs() < 0.004)
        };
        if out.parts.iter().any(same) {
            continue;
        }
        out.parts.push((part, p.map(|x| x as f32), q.map(|x| x as f32)));
    }
    (!out.parts.is_empty()).then_some(out)
}
/// Dump the currently equipped weapon's exact live `weapon_in_rightHand` transform + every enabled mesh part
/// `(name, hash, p, q)` in weapon space to `log/weaponshape_<tag>.json`, so C++ offline pose bakers & viewers
/// match the live REDengine weapon attachment to 0.00 mm (never relying on static `rig.local.at(28)`!).
pub(super) fn dump_weapon_shape(tag: &str) -> String {
    let weapon = super::belt::st_handle("ScriptedPuppet", "GetActiveWeapon", &[Value::Handle(&super::belt::player())]);
    if weapon.is_null() {
        return "no active weapon".into();
    }
    let Some((wp, wq)) = world_pose(&weapon) else {
        return "no weapon world pose".into();
    };
    let Some((pp, pq)) = super::belt::model_basis(&super::belt::player()) else {
        return "no player model_basis".into();
    };
    let Some(hp4) = super::belt::native::<[f32; 4]>("VRBoneModelPos", &[Value::Int32(24)]) else {
        return "no RightHand bone pos".into();
    };
    let Some(hq4) = super::belt::native::<[f32; 4]>("VRBoneModelRot", &[Value::Int32(24)]) else {
        return "no RightHand bone rot".into();
    };
    let hp = [f64::from(hp4[0]), f64::from(hp4[1]), f64::from(hp4[2])];
    let hq = [f64::from(hq4[0]), f64::from(hq4[1]), f64::from(hq4[2]), f64::from(hq4[3])];
    // Convert weapon world pose -> player model space -> RightHand bone local space!
    let p_model = lb::qrot(pq, lb::sub(wp, pp));
    let q_model = lb::qnorm(lb::qmul(pq, wq));
    let w_in_r_p = lb::qrot(lb::qconj(hq), lb::sub(p_model, hp));
    let w_in_r_q = lb::qnorm(lb::qmul(lb::qconj(hq), q_model));

    // Also inspect live LeftHand (23) relative to RightHand (24) in the exact same frame!
    let l_in_r = match (
        super::belt::native::<[f32; 4]>("VRBoneModelPos", &[Value::Int32(23)]),
        super::belt::native::<[f32; 4]>("VRBoneModelRot", &[Value::Int32(23)]),
    ) {
        (Some(lp4), Some(lq4)) => {
            let lp = [f64::from(lp4[0]), f64::from(lp4[1]), f64::from(lp4[2])];
            let lq = [f64::from(lq4[0]), f64::from(lq4[1]), f64::from(lq4[2]), f64::from(lq4[3])];
            let p = lb::qrot(lb::qconj(hq), lb::sub(lp, hp));
            let q = lb::qnorm(lb::qmul(lb::qconj(hq), lq));
            Some((p, q))
        }
        _ => None,
    };

    let mut lib = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
    let lib = lib.get_or_insert_with(|| {
        let path = cvr_host::paths::file(cvr_host::paths::Folder::Grips, "CyberpunkVR_WeaponShapes.bin");
        std::fs::read(&path).ok().and_then(Library::new)
    });
    let Some(lib) = lib.as_mut() else {
        return "no WeaponShapes.bin".into();
    };
    let comps = crate::engine_objects::entity_components(&weapon);
    let has_seated_stdr = comps.iter().any(|c| {
        super::belt::comp_name(c).contains("mag_stdr")
            && m::<bool>(c, "IsEnabled", &[]) != Some(false)
            && crate::engine_objects::component_resource(c).and_then(|h| lib.part(h)).is_some()
    });
    let mut parts_json = Vec::new();
    for c in comps {
        let Some(hash) = crate::engine_objects::component_resource(&c) else { continue };
        if m::<bool>(&c, "IsEnabled", &[]) == Some(false) {
            continue;
        }
        let cname = super::belt::comp_name(&c);
        let Some(part) = lib.part(hash) else { continue };
        if has_seated_stdr && cname.contains("mag_std") && !cname.contains("mag_stdr") && part.hi[2] > 0.03 {
            continue;
        }
        let (mut p, mut q) = ([0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        if let Some(l2w) = m::<[[f32; 4]; 4]>(&c, "GetLocalToWorld", &[]) {
            let at = f3(l2w[3]);
            let x = f3(l2w[0]);
            let y = f3(l2w[1]);
            let z = f3(l2w[2]);
            if lb::len(x) > 0.5 && lb::len(y) > 0.5 && lb::len(lb::sub(at, wp)) < 1.5 {
                let cq = lb::from_axes(
                    lb::scale(x, 1.0 / lb::len(x)),
                    lb::scale(y, 1.0 / lb::len(y)),
                    lb::scale(z, 1.0 / lb::len(z).max(1e-6)),
                );
                p = lb::qrot(lb::qconj(wq), lb::sub(at, wp));
                q = lb::qnorm(lb::qmul(lb::qconj(wq), cq));
            }
        }
        parts_json.push(format!(
            "{{\"name\":\"{}\",\"hash\":{},\"p\":[{:.6},{:.6},{:.6}],\"q\":[{:.6},{:.6},{:.6},{:.6}]}}",
            cname.replace('\"', ""),
            hash,
            p[0], p[1], p[2], q[0], q[1], q[2], q[3]
        ));
    }
    let clean_tag: String = tag.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    let fname = format!("weaponshape_{}.json", if clean_tag.is_empty() { "cur" } else { &clean_tag });
    let out_path = cvr_host::paths::file(cvr_host::paths::Folder::Log, &fname);
    let lr_str = match l_in_r {
        Some((p, q)) => format!("[{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6}]", p[0], p[1], p[2], q[0], q[1], q[2], q[3]),
        None => "null".into(),
    };
    let json = format!(
        "{{\"tag\":\"{}\",\"weapon_in_right\":[{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6}],\"left_in_right\":{},\"parts\":[{}]}}\n",
        clean_tag,
        w_in_r_p[0], w_in_r_p[1], w_in_r_p[2], w_in_r_q[0], w_in_r_q[1], w_in_r_q[2], w_in_r_q[3],
        lr_str,
        parts_json.join(",")
    );
    if std::fs::write(&out_path, &json).is_ok() {
        format!("wrote {} ({} parts, wInR=[{:.3},{:.3},{:.3}])", fname, parts_json.len(), w_in_r_p[0], w_in_r_p[1], w_in_r_p[2])
    } else {
        "write failed".into()
    }
}

/// The shape of one mesh by its depot path (once exact_shape has read the file).
pub(super) fn mesh_shape(path: &str, at: V3) -> Option<Compound> {
    let mut lib = LIBRARY.lock().unwrap_or_else(|p| p.into_inner());
    let part = lib.as_mut()?.as_mut()?.part(cvr_physhands::part_shape::depot_hash(&path.to_lowercase()))?;
    Some(Compound { parts: vec![(part, at.map(|x| x as f32), [0.0, 0.0, 0.0, 1.0])] })
}

/// The component the entity is moved by: found by its kind, else the engine's own root among its components.
pub(super) fn root_of(e: &Handle) -> Handle {
    let r = super::holster::root_of(e);
    if !r.is_null() {
        return r;
    }
    let root = cvr_rig::vrik::entity_attach::root_component(e.instance);
    crate::engine_objects::entity_components(e).into_iter().find(|c| root != 0 && c.instance as usize == root).unwrap_or_else(Handle::null)
}

/// A frame's balls, the wrists a frame ago and now, the hands' slots.
pub(super) type Balls = (Vec<Sphere>, [Option<[(V3, Q); 2]>; 2], [Option<(V3, Q)>; 2]);
/// The hands' balls a frame ago, how wide each still may be, the wrists, what of a hand is still to come clear, and the
/// hand whose slot's child the thing is while that hand touches it.
#[derive(Default)]
pub(super) struct LooseHands {
    balls: [Vec<(V3, f64)>; 2],
    wrists: [Option<(V3, Q)>; 2],
    pub free: [Free; 2],
    pub on_hand: Option<usize>,
    /// how long since it was let go of
    since: f64,
    /// minimum collision-free duration (s); 0.0 falls back to FREE_MIN (0.26 s).
    free_min: f64,
}
impl LooseHands {
    /// Let go of: the balls that are in it now are no wider than leaves them out of it (they grow back).
    pub(super) fn part(&mut self, free: [Free; 2]) {
        self.part_for(free, FREE_MIN);
    }
    /// Same as `part`, with an explicit minimum free duration (e.g. `FREE_MIN_TWO_HAND = 0.60 s` for 2H rifle throws).
    pub(super) fn part_for(&mut self, free: [Free; 2], free_min: f64) {
        *self = LooseHands { free, free_min: free_min.max(FREE_MIN), ..Default::default() };
    }
    /// This frame's balls of both hands: where they were and are, as wide as they may be yet.
    pub(super) fn spheres(&mut self, exact: &Compound, body: &Body, com: V3, dt: f64) -> Balls {
        self.spheres_ringed(exact, body, com, dt, [false; 2])
    }
    /// Same as `spheres`, preserving full index-finger radius (`part % 8 == 0`) on a hand whose index finger is
    /// already threaded inside the trigger guard for a pistol finger-spin (so the pistol never drops through it!).
    pub(super) fn spheres_ringed(&mut self, exact: &Compound, body: &Body, com: V3, dt: f64, ringed: [bool; 2]) -> Balls {
        let mut out = Vec::new();
        let mut wrists = [None; 2];
        let mut slots = [None; 2];
        self.since += dt;
        for side in 0..2 {
            let Some(h) = cvr_rig::vrik::hand_shape::drawn(side) else {
                self.balls[side].clear();
                self.wrists[side] = None;
                continue;
            };
            slots[side] = Some(h.slot);
            let now = hc::spheres(side, &h.bones, cvr_rig::vrik::hand_shape::skin(side));
            let fresh = self.balls[side].len() != now.len();
            let iq = lb::qconj(body.q);
            // how far each ball's middle is from the surface, for a ball that starts in the thing
            let off = |c: V3, r: f64| {
                let l = lb::add(lb::qrot(iq, lb::sub(c, body.p)), com).map(|x| x as f32);
                exact.nearest(l, r as f32).map_or(r, |x| f64::from(x.2))
            };
            if fresh {
                self.balls[side] = now
                    .iter()
                    .map(|b| {
                        let r0 = if ringed[side] && b.part % 8 == 0 {
                            b.r
                        } else {
                            (off(b.c, b.r) - 5e-4).clamp(0.0, b.r)
                        };
                        (b.c, r0)
                    })
                    .collect();
                self.wrists[side] = None;
            }
            // a jump (a teleport, a turn) is not a blow
            let jump = self.wrists[side].is_none_or(|w| lb::len(lb::sub(w.0, h.bones.wrist.0)) > 0.35);
            let mut clear = true;
            for (b, (was, r)) in now.iter().zip(self.balls[side].iter_mut()) {
                let from = if jump { b.c } else { *was };
                let out_of = match self.free[side] {
                    Free::Nothing => false,
                    Free::Fingers => b.part % 8 < 5,
                    Free::All => true,
                };
                if out_of {
                    clear &= off(b.c, b.r) >= b.r;
                } else if *r > 0.0005 {
                    out.push(b.sphere(from, *r));
                }
                *was = b.c;
                // one whose middle is in the thing waits until it is out of it
                if *r < b.r {
                    let room = if *r <= 0.0005 { off(b.c, b.r) } else { b.r };
                    if room > 0.0 {
                        *r = (*r + HAND_GROW * dt).min(b.r);
                    }
                }
            }
            let min_dur = self.free_min.max(FREE_MIN);
            let rising = body.v[2] > 0.0 && self.since < FREE_RISING_MOST.max(min_dur);
            if self.free[side] != Free::Nothing && clear && self.since >= min_dur && !rising {
                self.free[side] = Free::Nothing;
                for (b, (_, r)) in now.iter().zip(self.balls[side].iter_mut()) {
                    *r = b.r;
                }
            }
            let w = h.bones.wrist;
            wrists[side] = Some([if jump { w } else { self.wrists[side].unwrap_or(w) }, w]);
            self.wrists[side] = Some(w);
        }
        (out, wrists, slots)
    }
    /// The thing drawn where its body is: the child of the hand's slot while that hand touches it (so it moves with the
    /// hand as it is drawn this frame, not as it was a frame ago), else by itself in the world.
    pub(super) fn draw(&mut self, e: &Handle, root: &mut Handle, body: &Body, com: V3, pl: &Handle, slots: [Option<(V3, Q)>; 2]) {
        let want = (body.since_hand < HAND_KEEP).then(|| if body.hand_parts != 0 { usize::from(body.hand_parts & 0x00ff == 0) } else { self.on_hand.unwrap_or(1) });
        let want = want.filter(|s| slots[*s].is_some());
        if want != self.on_hand {
            match want {
                // a root carried by a slot is not told from the entity's other parts any more: known from before, and a
                // thing without one is drawn in the world
                Some(side) if !root.is_null() => {
                    let sc = slot_component(pl);
                    if attach_to_hand(e, &sc, side) {
                        self.on_hand = Some(side);
                    }
                }
                Some(_) => {}
                None => self.off(e),
            }
        }
        let (o, q) = (body.origin(com), body.q);
        match self.on_hand.and_then(|s| slots[s]) {
            Some((sp, sq)) => {
                let i = lb::qconj(sq);
                set_local(root, lb::qrot(i, lb::sub(o, sp)), lb::qnorm(lb::qmul(i, q)));
            }
            None => {
                place(e, o, q);
            }
        }
    }
    /// Out of the hand's slot.
    pub(super) fn off(&mut self, e: &Handle) {
        if self.on_hand.take().is_some() {
            // SAFETY: the plugin's own native, called as the script VM calls it.
            unsafe { call_native::<bool>("VRDetachFromSlot", &[Value::Handle(e)]) };
        }
    }
}
