//! reload.lua's M.frame, part B: the magazine (a config with mag.enabled and mag.entity). It comes out by the free
//! hand's grip at its take point (or the release button drops it, or a tipped open cylinder spills it), rides the
//! hand -- on the player's carrier component, as an item in the hand slot, or as an entity placed every frame and led
//! by the player's own step -- in the hold the recorded stages give for its depth, and goes back in when it is brought
//! down its well: the hand magnetised onto the well's line (bent or turned where the well is), seated at the seat
//! fraction (or gliding home by itself), the rounds loaded from the reserve. Let go anywhere else it falls with its own
//! contact physics (three probes along it, impulses with friction and spin, settling flat) and is swept away. Empty,
//! a fresh one is taken from the belt's pouch or the body.
use super::belt::{f3, f4, m, native, qmul, qrot, V3, Q};
use super::reload_core::*;
use super::reload_data::{self as data, Lua, Pose};
use super::reload_frame::{Ctx, Glide, Grab, UnpinEase, Well};
use cvr_host::log;
use cvr_physhands::loose_body as lb;
use crate::script_call::Value;
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use serde_json::Value as J;

const LEFT_SLOT: &str = "AttachmentSlots.WeaponLeft";
const RIGHT_SLOT: &str = "AttachmentSlots.WeaponRight";
fn hand_slot(side: usize) -> &'static str {
    if side == 0 {
        LEFT_SLOT
    } else {
        RIGHT_SLOT
    }
}
fn neg(q: Q) -> Q {
    [-q[0], -q[1], -q[2], q[3]]
}
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: V3, k: f64) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn qn(q: Q) -> Q {
    let l = q.iter().map(|c| c * c).sum::<f64>().sqrt();
    if l > 1e-9 {
        q.map(|c| c / l)
    } else {
        q
    }
}
fn lerp_q(a: Q, b: Q, t: f64) -> Q {
    let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let sg = if d < 0.0 { -1.0 } else { 1.0 };
    [0, 1, 2, 3].map(|i| a[i] + (b[i] * sg - a[i]) * t)
}
/// A vector in the gun's basis (f, d, s) to model space.
fn in_basis(c: &Ctx, a: V3) -> V3 {
    [
        c.gf[0] * a[0] + c.gd[0] * a[1] + c.gs[0] * a[2],
        c.gf[1] * a[0] + c.gd[1] * a[1] + c.gs[1] * a[2],
        c.gf[2] * a[0] + c.gd[2] * a[1] + c.gs[2] * a[2],
    ]
}
/// The DROP body's number `k`, overridden by the config's mag.drop.
fn dcfg(mc: &J, k: &str) -> f64 {
    if let Some(v) = mc.g("drop").fo(k) {
        return v;
    }
    let d = &DROP;
    match k {
        "radius" => d.radius,
        "flat" => d.flat,
        "probe" => d.probe,
        "arm" => d.arm,
        "inertia" => d.inertia,
        "bounce" => d.bounce,
        "friction" => d.friction,
        "spinAir" => d.spin_air,
        "drag" => d.drag,
        "restE" => d.rest_e,
        "spinDamp" => d.spin_damp,
        "touchRest" => d.touch_rest,
        "restV" => d.rest_v,
        "settle" => d.settle,
        "maxV" => d.max_v,
        "maxW" => d.max_w,
        _ => 0.0,
    }
}
fn dcfg3(mc: &J, k: &str) -> V3 {
    if let Some(v) = mc.g("drop").v3(k) {
        return v;
    }
    match k {
        "centre" => DROP.centre,
        "long" => DROP.long,
        "thin" => DROP.thin,
        _ => [0.0; 3],
    }
}
/// The magazine's local frame: the hold the stages give for the depth (or the tuner's pinned one), rolled when held.
#[allow(dead_code)]
struct MagCtx<'a> {
    mc: &'a J,
    w: V3,
    hm: Option<V3>,
    tw: Option<(V3, Q)>,
}
fn vpick<'a>(s: &State, stage: &'a J, key: &str) -> &'a J {
    if s.frame.mag.variant == Some(2) {
        let k2 = stage.g(&format!("{key}2"));
        if k2.present() {
            return k2;
        }
    }
    stage.g(key)
}
fn tuned(s: &State, o: V3, q: Q) -> (V3, Q) {
    let t = &s.tune;
    if t.d == [0.0; 3] && t.r == [0.0; 3] {
        return (o, q);
    }
    let o2 = add(o, t.d);
    let mut q2 = q;
    for (deg, ax) in [(t.r[0], [1.0, 0.0, 0.0]), (t.r[1], [0.0, 1.0, 0.0]), (t.r[2], [0.0, 0.0, 1.0])] {
        let h = deg.to_radians() * 0.5;
        let sn = h.sin();
        q2 = qmul(q2, [ax[0] * sn, ax[1] * sn, ax[2] * sn, h.cos()]);
    }
    (o2, q2)
}
fn stage_bracket<'a>(st: &'a [J], d: f64) -> (&'a J, &'a J, f64) {
    let first = &st[0];
    let last = &st[st.len() - 1];
    if d >= first.f("d", 0.0) {
        return (first, first, 0.0);
    }
    if d <= last.f("d", 0.0) {
        return (last, last, 0.0);
    }
    for i in 0..st.len() - 1 {
        let (a, b) = (&st[i], &st[i + 1]);
        if d <= a.f("d", 0.0) && d >= b.f("d", 0.0) {
            let span = a.f("d", 0.0) - b.f("d", 0.0);
            return (a, b, if span > 1e-6 { (a.f("d", 0.0) - d) / span } else { 0.0 });
        }
    }
    (first, first, 0.0)
}
fn hold_at_depth(s: &State, mc: &J, depth: f64) -> (V3, Q) {
    let st = mc.g("poseStages").arr();
    let fallback = || tuned(s, mc.v3("holdOffset").unwrap_or([0.0; 3]), mc.v4("holdRotBasis").unwrap_or([0.0, 0.0, 0.0, 1.0]));
    if st.is_empty() || !st[0].g("off").present() {
        return fallback();
    }
    let d = if s.tune.stage >= 0.0 { s.tune.stage } else { depth.max(0.0) };
    let (a, b, t) = stage_bracket(st, d);
    let v3 = |j: &J| -> Option<V3> {
        let a = j.as_array()?;
        Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])
    };
    let v4 = |j: &J| -> Option<Q> {
        let a = j.as_array()?;
        Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?, a.get(3)?.as_f64()?])
    };
    let (Some(ao), Some(bo)) = (v3(vpick(s, a, "off")), v3(vpick(s, b, "off"))) else { return fallback() };
    let ar = v4(vpick(s, a, "rot")).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let br = v4(vpick(s, b, "rot")).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    if t <= 0.001 {
        return tuned(s, ao, ar);
    }
    let o = [ao[0] + (bo[0] - ao[0]) * t, ao[1] + (bo[1] - ao[1]) * t, ao[2] + (bo[2] - ao[2]) * t];
    let q = lerp_q(ar, br, t);
    let l = q.iter().map(|c| c * c).sum::<f64>().sqrt();
    tuned(s, o, if l > 1e-6 { q.map(|c| c / l) } else { q })
}
fn hold_at_raw(s: &State, mc: &J) -> (V3, Q) {
    hold_at_depth(s, mc, s.frame.mag.depth.unwrap_or(0.0).max(0.0))
}
fn hold_at(s: &State, mc: &J) -> (V3, Q) {
    let (o, r) = hold_at_raw(s, mc);
    if let (Some(rr), true) = (s.frame.mag.roll, s.frame.mag.state == "hand" || s.frame.mag.state == "glide") {
        return (o, qmul(r, rr));
    }
    (o, r)
}
/// The player's hand slot (ItemAttachmentSlots WeaponLeft / WeaponRight or the config's) in the world.
fn hold_slot_tr(s: &mut State, mc: &J, side: usize) -> Option<(V3, Q)> {
    let mut sc = s.frame.mag.slot_comp.lock();
    if sc.is_null() {
        sc = super::belt::components(&super::belt::player())
            .into_iter()
            .find(|c| super::belt::comp_name(c).contains("ItemAttachmentSlots"))
            .unwrap_or_else(Handle::null);
        s.frame.mag.slot_comp = if sc.is_null() { WeakHandle::null() } else { WeakHandle::from_handle(&sc) };
    }
    if sc.is_null() {
        return None;
    }
    let nm = if side == 0 { mc.s("holdSlot").unwrap_or("WeaponLeft") } else { mc.s("holdSlotRight").unwrap_or("WeaponRight") };
    let r = slot_world(&sc, nm);
    if r.is_none() {
        s.frame.mag.slot_comp = WeakHandle::null();
    }
    r
}
fn mag_ent(s: &State) -> Handle {
    s.frame.mag.ent_id.and_then(|id| super::find_entity(id).ok()).unwrap_or_else(Handle::null)
}
/// The skin the gun's magazine is drawn in: its first mag_std component not on `default`.
fn mag_skin(weapon: &Handle) -> Option<String> {
    for c in super::belt::components(weapon) {
        if super::belt::comp_name(&c).contains("mag_std") {
            // SAFETY: the mesh component's CName property.
            let v = unsafe { crate::script_call::property(c.instance, "meshAppearance") }.map(|p| CName(unsafe { *(p as *const u64) }).text().to_string());
            if let Some(v) = v.filter(|v| !v.is_empty() && v != "default") {
                return Some(v);
            }
        }
    }
    None
}
/// Multi-part magazine entities name their plain static meshes `mag_mesh` and `mag_mesh_NN`
/// (Quasar `mag_mesh` + `mag_mesh_01..17` where `mag_mesh_16` is the disc body, Masamune, Overture),
/// and LMG drum boxes (Defender, MA70) additionally carry the box body and its decals under `drum_box_00..02`.
pub(super) fn is_mag_mesh_comp(name: &str) -> bool {
    name == "mag_mesh" || name.starts_with("mag_mesh_") || name.starts_with("drum_box_")
}
fn apply_skin(s: &mut State) {
    let Some(skin) = s.frame.mag.skin_want.clone() else { return };
    let e = mag_ent(s);
    if e.is_null() {
        return;
    }
    for c in super::belt::components(&e) {
        let name = super::belt::comp_name(&c);
        if is_mag_mesh_comp(&name) || name == "vrp_mag_empty" {
            super::belt::set_cname_prop(&c, "meshAppearance", CName::hashed(&skin).0);
            crate::engine_objects::component_refresh_appearance(&c);
        }
    }
    s.frame.mag.skin_want = None;
}
fn held_mag_empty(s: &State) -> bool {
    s.frame.mag.carried.is_some_and(|r| r <= 0)
}
fn drop_mag_empty(s: &State) -> bool {
    s.frame.mag.drop_rounds.is_some_and(|r| r <= 0)
}
/// Switches a spawned magazine entity between its loaded `mag_mesh*` and its top-round-stripped `vrp_mag_empty`
/// component, AND unconditionally disables any legacy `entSkinnedMeshComponent` / shadow `entMeshComponent`
/// whenever `mag_mesh*` is authored on the template. (Templates repacked with `mag_mesh` left the base skinned
/// component enabled; on Tsunami Nue its `BindPose * IBM` adds an extra 63.3 mm shift straight through the hand
/// and wrist, and on all other weapons it causes Z-fighting / default-skin bleed on iconic magazines.)
pub(super) fn sync_mag_empty(e: &Handle, empty: bool) {
    if e.is_null() {
        return;
    }
    let comps = super::belt::components(e);
    let has_mag_mesh = comps.iter().any(|c| is_mag_mesh_comp(&super::belt::comp_name(c)));
    let has_empty = comps.iter().any(|c| super::belt::comp_name(c) == "vrp_mag_empty");
    if !has_mag_mesh && !has_empty {
        return;
    }
    let want_empty = empty && has_empty;
    for c in comps {
        let name = super::belt::comp_name(&c);
        let want = if name == "vrp_mag_empty" {
            Some(want_empty)
        } else if is_mag_mesh_comp(&name) {
            Some(!want_empty)
        } else if has_mag_mesh
            && (super::hand_collision::is_a(&c, "entSkinnedMeshComponent")
                || (super::hand_collision::is_a(&c, "entMeshComponent") && !name.contains("decal")))
        {
            // Never render the legacy skinned or shadow duplicate alongside `mag_mesh*`.
            Some(false)
        } else if !has_mag_mesh
            && super::hand_collision::is_a(&c, "entSkinnedMeshComponent")
            && !name.contains("decal")
            && !name.contains("shadow")
        {
            Some(!want_empty)
        } else {
            None
        };
        if let Some(want) = want {
            if m::<bool>(&c, "IsEnabled", &[]) != Ok(want) {
                super::belt::toggle(&c, want);
                if name == "vrp_mag_empty" && want {
                    // Components authored with isEnabled=0 skip initial proxy/appearance build on
                    // default-skin weapons (where apply_skin never runs); reload loads the empty mesh
                    // and refreshes its appearance once ready.
                    let reloaded = crate::engine_objects::component_reload(&c, false);
                    if !reloaded {
                        crate::engine_objects::component_refresh_appearance(&c);
                    }
                    cvr_host::vlog!("[MagWell] enabled vrp_mag_empty (reload={reloaded})\n");
                }
            }
        }
    }
}
fn spawn_mag(s: &mut State, weapon: &Handle, mc: &J, p: V3, q: Q, ent: Option<&str>) -> bool {
    if s.frame.mag.ent_id.is_some() {
        return true;
    }
    let path = ent.or(mc.s("entity")).unwrap_or("");
    s.frame.mag.ent_id = spawn_at(path, p, q);
    s.frame.mag.hold = None;
    lead_reset(s, "hand");
    s.frame.mag.skin_want = mag_skin(weapon);
    apply_skin(s);
    let e = mag_ent(s);
    sync_mag_empty(&e, held_mag_empty(s));
    s.frame.mag.ent_id.is_some()
}
fn despawn_mag(s: &mut State) {
    if let Some(id) = s.frame.mag.ent_id.take() {
        if !despawn(id) {
            s.litter.push(id);
        }
    }
}
/// placeMag: the held magazine where the hand has it -- on the carrier, the item, or as an entity led by the step.
#[allow(clippy::too_many_arguments)]
fn place_mag(s: &mut State, c: &Ctx, p: V3, q: Q, side: Option<usize>, l: Option<(V3, Q)>) -> bool {
    let on_carrier = side.is_some_and(|sd| s.hold.on[sd]) && l.is_some();
    let on_item = side.is_some_and(|sd| s.item.name[sd].is_some()) && l.is_some();
    let e = mag_ent(s);
    if e.is_null() && !on_carrier && !on_item {
        return false;
    }
    if !e.is_null() {
        if s.frame.mag.skin_want.is_some() {
            apply_skin(s);
        }
        sync_mag_empty(&e, held_mag_empty(s));
    }
    let iv = 1.0 / c.dt.max(1e-3);
    match &mut s.frame.mag.hold {
        Some(ph) => {
            let a = 0.45;
            for k in 0..3 {
                ph[7 + k] += ((p[k] - ph[k]) * iv - ph[7 + k]) * a;
            }
            let pq = [ph[3], ph[4], ph[5], ph[6]];
            let si = if q[0] * pq[0] + q[1] * pq[1] + q[2] * pq[2] + q[3] * pq[3] < 0.0 { -1.0 } else { 1.0 };
            let d = qmul(q.map(|v| v * si), neg(pq));
            for k in 0..3 {
                ph[10 + k] += (2.0 * d[k] * iv - ph[10 + k]) * a;
            }
            ph[..3].copy_from_slice(&p);
            ph[3..7].copy_from_slice(&q);
        }
        None => {
            let mut ph = [0.0; 13];
            ph[..3].copy_from_slice(&p);
            ph[3..7].copy_from_slice(&q);
            s.frame.mag.hold = Some(ph);
        }
    }
    if let (true, Some(sd), Some((lp, lk))) = (on_carrier, side, l) {
        hold_place(s, sd, lp, lk);
        s.frame.mag.diag.push_str(" carrier");
        return true;
    }
    if let (true, Some(sd), Some((lp, lk))) = (on_item, side, l) {
        let ok = item_place(s, sd, hand_slot(sd), lp, lk);
        s.frame.mag.diag.push_str(if ok { " item" } else { " item(waiting)" });
        return true;
    }
    // THE MAGAZINE IN THE HAND RIDES ON THE HAND'S SLOT, as the gun does: placed in the world from the hand each frame it
    // was where the hand had been a frame before -- centimetres behind a walking player
    if let (Some(sd), Some((lp, lk))) = (side, l) {
        if hand_ride(s, c, &e, sd, lp, lk) {
            s.frame.mag.diag.push_str(" rides the hand");
            return true;
        }
    }
    let (da, dad) = fresh_delta(c.b);
    let (a, step) = lead_world(s, "hand", add(p, da));
    let anchor = if dad >= 0.0 {
        format!("{:.0}mm", 1000.0 * dad)
    } else if dad > -1.5 {
        "no-native".into()
    } else {
        "rejected".into()
    };
    let lead = 1000.0 * len3(sub(sub(a, p), da));
    s.frame.mag.diag.push_str(&format!(" anchor={anchor} step={:.0}mm lead={lead:.0}mm", 1000.0 * step));
    place_ent(&e, a, q)
}
/// gunMag: the gun's own magazine shown or hidden (its bones scaled, or its show track held at 0 by us).
fn gun_mag(mc: &J, show: bool) -> bool {
    let which = mc.f("which", 0.0) as i32;
    let hide = mc.g("hideScale").arr();
    if !hide.is_empty() {
        for bn in hide {
            rig_write_scale(which, bn.as_f64().unwrap_or(0.0) as i32, if show { 0.0 } else { 0.001 });
        }
        return true;
    }
    let trk = mc.f("showTrack", 0.0) as i32;
    if show {
        track_write(which, trk, 1.0, 0);
    } else {
        track_write(which, trk, 0.0, 1);
    }
    true
}
/// wristToSlot: the hand slot's pose in the wrist's frame (the measured one, or the rig's bind when it is off).
pub(super) fn wrist_to_slot(side: usize, raw: bool) -> Option<(V3, Q)> {
    let (bw, bs) = if side == 0 { (23, 26) } else { (24, 28) };
    let (pw, ps) = (bone_pos(bw)?, bone_pos(bs)?);
    let (qw, qs) = (bone_rot(bw)?, bone_rot(bs)?);
    if pw[3] <= 0.5 || ps[3] <= 0.5 {
        return None;
    }
    let e = qmul(neg(qw), qs);
    let r = qrot(neg(qw), sub(f3(ps), f3(pw)));
    if !raw {
        if let Some(b) = slot_bind(side, r, e) {
            return Some(([b[0], b[1], b[2]], [b[3], b[4], b[5], b[6]]));
        }
    }
    Some((r, e))
}
fn origin_shift(mc: &J, q: Q) -> V3 {
    mc.v3("originOffset").map_or([0.0; 3], |o| qrot(q, o))
}
fn mag_base_off(s: &State, mc: &J) -> V3 {
    let st = mc.g("poseStages").arr();
    st.first()
        .and_then(|s0| {
            let a = vpick(s, s0, "off").as_array()?;
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])
        })
        .or(mc.v3("holdOffset"))
        .unwrap_or([0.0; 3])
}
/// magFromRaw: where the active held magazine would be from the raw (tracked) wrist.
/// When `palm.active_in_outer` is true (Stages 4–5: FRESH mag sits in the outer/left V-slot `slot_out`),
/// returns the FRESH mag's actual `slot_out` position so the magwell tracks the inserting prong!
fn mag_from_raw(s: &State, c: &Ctx, mc: &J, side: usize, base: bool) -> Option<V3> {
    let p = raw_hand(side)?;
    let q = f4(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)])?);
    let (r, e) = wrist_to_slot(side, false)?;
    let sq = qmul(q, e);
    let a2 = qrot(q, r);
    let (ho0, hb) = if base { (mag_base_off(s, mc), hold_at(s, mc).1) } else { hold_at(s, mc) };
    let ho_in = hand_hold(side, Some(ho0)).unwrap_or([0.0; 3]);
    let ho = if s.frame.mag.palm.active_in_outer {
        let rel = weapon_model_q(c).filter(|_| c.db.is_some()).map_or([0.0, 0.0, 0.0, 1.0], |wm| qmul(neg(basis_quat(c.gf, c.gd, c.gs)), wm));
        let k_in = hand_hold_rot(side, qmul(hb, rel));
        palm_outer_slot(mc, side, ho_in, k_in, 1.0).0
    } else {
        ho_in
    };
    let o = qrot(sq, ho);
    Some(add(add(f3(p), a2), o))
}
/// The weapon's orientation in model space.
fn weapon_model_q(c: &Ctx) -> Option<Q> {
    m::<[f32; 4]>(&c.weapon, "GetWorldOrientation", &[]).ok().map(|wq| qmul(c.c, f4(wq)))
}
/// magWristTarget: the wrist pose that puts the held magazine seated in the gun (roll `extra` on top).
/// The well's magnet lets go of the hand over this long (no snap of the hand back to the tracked one as the magazine
/// clears the well), seconds.
const MAG_LET_GO: f64 = 0.12;
/// The hold's stage follows the magazine's depth no faster than this (no snap of the magazine's turn in the hand as it
/// meets or clears the well), metres a second.
const STAGE_SPEED: f64 = 0.8;
#[allow(clippy::too_many_arguments)]
fn mag_wrist_target_slot(s: &State, c: &Ctx, mc: &J, w: V3, side: usize, extra: Option<Q>, depth: Option<f64>, use_outer: bool) -> Option<(V3, Q)> {
    c.db?;
    let wm = weapon_model_q(c)?;
    let bq = basis_quat(c.gf, c.gd, c.gs);
    let r = qmul(neg(bq), wm);
    let (ho0, mut hb) = match depth {
        Some(d) => hold_at_depth(s, mc, d),
        None => hold_at(s, mc),
    };
    if let Some(x) = extra {
        hb = qmul(hb, x);
    }
    let k_in = hand_hold_rot(side, qmul(hb, r));
    let ho_in = hand_hold(side, Some(ho0)).unwrap_or([0.0; 3]);
    let (ho, k) = if use_outer { palm_outer_slot(mc, side, ho_in, k_in, 1.0) } else { (ho_in, k_in) };
    let mut mq = wm;
    if let Some(sr) = mc.v4("seatRot") {
        mq = qmul(wm, sr);
    }
    let sq = qmul(mq, neg(k));
    let o = qrot(sq, ho);
    let s2 = sub(w, o);
    let (rv, e) = wrist_to_slot(side, false)?;
    let t = qmul(sq, neg(e));
    let v = qrot(t, rv);
    Some((sub(s2, v), qn(t)))
}
fn mag_wrist_target_at(s: &State, c: &Ctx, mc: &J, w: V3, side: usize, extra: Option<Q>, depth: Option<f64>) -> Option<(V3, Q)> {
    mag_wrist_target_slot(s, c, mc, w, side, extra, depth, s.frame.mag.palm.active_in_outer)
}
fn mag_wrist_target(s: &State, c: &Ctx, mc: &J, w: V3, side: usize, extra: Option<Q>) -> Option<(V3, Q)> {
    mag_wrist_target_at(s, c, mc, w, side, extra, None)
}
/// Calibrated wrist pose (model space) for holding the magazine at depth `d` along the well axis `u_world`,
/// matching `poseStages` so the palm and curled fingers sit flush on the magazine without any gap or wrist twist.
fn well_wrist_target(s: &State, c: &Ctx, mc: &J, w: V3, u_world: V3, d: f64, alt: Option<V3>, side: usize) -> Option<(V3, Q)> {
    let d = d.max(0.0);
    let (t0, q0) = mag_wrist_target_at(s, c, mc, w, side, s.frame.mag.roll, Some(d))?;
    let u_m = qrot(c.c, u_world);
    let of = scale(u_m, d);
    let mut p = add(t0, of);
    let mut q = q0;
    if alt.is_none() && d > 0.0 && mc.g("wellTurn").present() {
        let r = well_turn(c, mc, d).0;
        let pv = add(w, of);
        p = add(pv, qrot(r, sub(p, pv)));
        q = qn(qmul(r, q));
    }
    Some((p, q))
}
fn roll_ways(mc: &J) -> Option<Vec<Q>> {
    if let Some(ws) = mc.g("rollWays").as_array() {
        return Some(ws.iter().filter_map(|w| Some([w.i(1).as_f64()?, w.i(2).as_f64()?, w.i(3).as_f64()?, w.i(4).as_f64()?])).collect());
    }
    let rs = mc.g("rollSym");
    if rs.present() {
        let a = rs.v3("axis").unwrap_or([0.0, 1.0, 0.0]);
        let n = rs.f("n", 2.0) as i32;
        let l = len3(a);
        if l < 1e-6 || n < 2 {
            return None;
        }
        return Some(
            (1..n)
                .map(|k| {
                    let h = std::f64::consts::PI * f64::from(k) / f64::from(n);
                    let sn = h.sin() / l;
                    [a[0] * sn, a[1] * sn, a[2] * sn, h.cos()]
                })
                .collect(),
        );
    }
    mc.v4("rollAlt").map(|q| vec![q])
}
fn pick_roll(s: &mut State, c: &Ctx, mc: &J, w: V3, side: usize) -> Option<Q> {
    let ways = roll_ways(mc)?;
    let Some(hq) = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4) else { return s.frame.mag.roll };
    let keep = s.frame.mag.roll.take();
    let (mut best, mut bd) = (None, None::<f64>);
    for k in 0..=ways.len() {
        let wy = if k > 0 { Some(ways[k - 1]) } else { None };
        if let Some((_, q)) = mag_wrist_target(s, c, mc, w, side, wy) {
            let d = (hq[0] * q[0] + hq[1] * q[1] + hq[2] * q[2] + hq[3] * q[3]).abs();
            if bd.is_none_or(|b| d > b) {
                (best, bd) = (wy, Some(d));
            }
        }
    }
    s.frame.mag.roll = keep;
    if bd.is_none() {
        return keep;
    }
    best
}
fn mag_release(side: Option<usize>) {
    let Some(sd) = side else { return };
    stop_model(sd, false, [0.0; 3]);
    stop_rot(sd, 0, [0.0, 0.0, 0.0, 1.0]);
    cvr_rig::vrik::arm::set_rel_stop(sd, None);
}
/// magMagnet: the hand pulled by `w` onto the wrist target (the gun hand never).
fn mag_magnet(s: &mut State, c: &Ctx, x: &MagCtx, side: usize, w: f64, at: Option<V3>, aq: Option<Q>) {
    let tw = x.tw;
    let target = at.or(tw.map(|t| t.0));
    let tq = aq.or(tw.map(|t| t.1));
    if side == c.holder {
        mag_release(s.frame.mag.mag_side);
        (s.frame.mag.mag_side, s.frame.mag.magnet) = (None, 0);
        return;
    }
    if s.frame.mag.mag_side.is_some_and(|m| m != side) {
        mag_release(s.frame.mag.mag_side);
        (s.frame.mag.mag_side, s.frame.mag.magnet) = (None, 0);
    }
    let (Some(t), Some(hm), true) = (target, x.hm, w > 0.0) else {
        if s.frame.mag.magnet > 0 {
            mag_release(Some(side));
        }
        (s.frame.mag.magnet, s.frame.mag.mag_side) = (0, None);
        return;
    };
    let p = add(hm, scale(sub(t, hm), w));
    s.frame.mag.unpin_ease = None;
    s.owned_hand = Some(side);
    stop_model(side, true, p);
    let mut rq_out: Option<Q> = None;
    if let (Some(hq), Some(tq)) = (native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4), tq) {
        let q = lerp_q(hq, tq, w);
        let l = q.iter().map(|v| v * v).sum::<f64>().sqrt();
        if l > 1e-6 {
            let qn_v = q.map(|v| v / l);
            stop_rot(side, 1, qn_v);
            rq_out = Some(qn_v);
        }
    }
    if w >= 0.85 {
        let rel = hand_model(c.holder)
            .zip(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(c.holder as i32)]).map(f4).map(qn))
            .map(|(hp, hq)| {
                let (o, rq) = target_in_holder(hp, hq, p, rq_out.unwrap_or([0.0, 0.0, 0.0, 1.0]));
                let rot_opt = rq_out.map(|_| [rq[0] as f32, rq[1] as f32, rq[2] as f32, rq[3] as f32]);
                (c.holder, [o[0] as f32, o[1] as f32, o[2] as f32], rot_opt)
            });
        cvr_rig::vrik::arm::set_rel_stop(side, rel);
    } else {
        cvr_rig::vrik::arm::set_rel_stop(side, None);
    }
    (s.frame.mag.magnet, s.frame.mag.mag_side) = (if w > 0.0 { 1 } else { 0 }, Some(side));
    s.frame.mag.magnet_w = w;
}
fn drop_centre(mc: &J) -> V3 {
    let c = dcfg3(mc, "centre");
    match mc.v3("originOffset") {
        Some(o) => sub(c, o),
        None => c,
    }
}
fn drop_clear(s: &mut State) {
    s.flick.cancel();
    loose_let_go();
    let Some(id) = s.frame.mag.drop_id.take() else { return };
    if !despawn(id) {
        s.litter.push(id);
    }
    let mg = &mut s.frame.mag;
    (mg.drop_p, mg.drop_v, mg.drop_q, mg.drop_t) = (None, None, None, 0.0);
    (mg.drop_c, mg.drop_w, mg.drop_rest, mg.drop_hits, mg.drop_touch) = (None, None, None, 0, None);
    // its rounds go with its entity
    mg.drop_rounds = None;
}
/// dropSettle: the magazine laid flat on the surface it came to rest on, its long axis kept in that plane.
fn drop_settle(s: &mut State, mc: &J, hp: V3, hn: V3) {
    let Some(q) = s.frame.mag.drop_q else { return };
    let (lg, th) = (dcfg3(mc, "long"), dcfg3(mc, "thin"));
    let a1 = qrot(q, th);
    let n = if dot(a1, hn) < 0.0 { scale(hn, -1.0) } else { hn };
    let mut h2 = qrot(q, lg);
    let d2 = dot(h2, n);
    h2 = sub(h2, scale(n, d2));
    let mut hl = len3(h2);
    if hl < 1e-3 {
        h2 = qrot(q, cross(th, lg));
        let d2 = dot(h2, n);
        h2 = sub(h2, scale(n, d2));
        hl = len3(h2);
    }
    if hl < 1e-3 {
        return;
    }
    h2 = scale(h2, 1.0 / hl);
    let y = cross(h2, n);
    let t = basis_quat(n, y, h2);
    let fl = dcfg(mc, "flat");
    let mg = &mut s.frame.mag;
    mg.drop_q0 = Some(q);
    mg.drop_q1 = Some(t);
    mg.drop_c0 = mg.drop_c;
    mg.drop_c1 = Some(add(hp, scale(hn, fl)));
    mg.drop_rest = Some(0.0);
    mg.drop_v = Some([0.0; 3]);
    mg.drop_w = Some([0.0; 3]);
}
/// THE DROPPED MAGAZINE BY ITS EXACT SHAPE (loose_hands.rs): it falls, tumbles and strikes as the gun does, and lands on a
/// hand; on a hand it does not count as litter. Without a shape in the file dropTick's own body has it.
struct LooseMag {
    id: u64,
    entity: Handle,
    root: Handle,
    exact: cvr_physhands::part_shape::Compound,
    shape: lb::Shape,
    com: V3,
    body: lb::Body,
    hands: super::loose_hands::LooseHands,
    world: super::gun_flight::GameWorld,
    prm: lb::Params,
}
// SAFETY: made, used and dropped on the game's main thread, where the mechanics tick.
unsafe impl Send for LooseMag {}
static LOOSE_MAG: std::sync::Mutex<Option<LooseMag>> = std::sync::Mutex::new(None);
/// `magwell state`: the dropped magazine's hand, the parts that touch it, at rest on a hand, its speed.
pub(super) fn loose_state() -> String {
    let near = [0, 1].map(|k| loose_reach(k, 0.0).map(|d| (1000.0 * d).round()));
    let g = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().map_or("none".into(), |l| {
        let at = l.entity.is_null().then_some((0.0, 0.0)).unwrap_or_else(|| super::gun_flight::world_pose(&l.entity).map_or((-1.0, -1.0), |(p, _)| (1000.0 * len3(sub(p, l.body.origin(l.com))), 0.0)));
        format!(
            "hand {:?} {:#06x} asleep {} v {:.2} resting {} at ({:.2} {:.2} {:.2}) palms {:?} mm, entity {:.0} mm off the body, com {:.3?} parts at {:?}",
            l.hands.on_hand,
            l.body.hand_parts,
            l.body.asleep.is_some(),
            lb::len(l.body.v),
            l.body.resting,
            l.body.p[0],
            l.body.p[1],
            l.body.p[2],
            near,
            at.0,
            l.com,
            l.exact.parts.iter().map(|(p, o, _)| ([0, 1, 2].map(|k| (1000.0 * o[k]).round()), [0, 1, 2].map(|k| (1000.0 * (p.hi[k] - p.lo[k])).round()))).collect::<Vec<_>>()
        )
    })
}
/// Development (`magwell drop [left|right] [m]`): the dropped magazine put over the palm, on its side along the fingers.
/// A development drop over a palm starts the magazine's time on the floor over (the next loose step reads it).
static DEV_FRESH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) fn dev_drop(rest: &str) -> String {
    DEV_FRESH.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut a = rest.split_whitespace();
    let side = usize::from(a.next() == Some("right"));
    let high: f64 = a.next().and_then(|x| x.parse().ok()).unwrap_or(0.12);
    // `arm`: over the forearm's middle instead of the palm
    let arm = a.next() == Some("arm");
    let mut g = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner());
    let (Some(l), Some(h)) = (g.as_mut(), cvr_rig::vrik::hand_shape::drawn(side)) else { return "no dropped magazine".into() };
    let along = sub(h.bones.joint[1][0].0, h.bones.wrist.0);
    let flat = [along[0], along[1], 0.0];
    let y = scale(flat, 1.0 / len3(flat).max(1e-6));
    // its thin side up, its length along the fingers
    let body = lb::from_axes(l.shape.side, l.shape.long, lb::cross(l.shape.side, l.shape.long));
    let up = [0.0, 0.0, 1.0];
    let q = lb::qnorm(lb::qmul(lb::from_axes(up, y, lb::cross(up, y)), lb::qconj(body)));
    let under = match (arm, h.bones.elbow) {
        (true, Some(e)) => add(h.bones.wrist.0, scale(sub(e, h.bones.wrist.0), 0.45)),
        (true, None) => return "no elbow known".into(),
        _ => add(h.bones.wrist.0, scale(along, 0.8)),
    };
    l.body.place(add(under, [0.0, 0.0, high]), q);
    l.hands.off(&l.entity);
    l.hands.part([super::loose_hands::Free::Nothing; 2]);
    drop(g);
    let mm = |d: Option<f64>| d.map(|d| (1000.0 * d).round());
    format!("over the palm ({:?} mm from it, {:?} mm within {LOOSE_AHEAD} s)", mm(loose_reach(side, 0.0)), mm(loose_reach(side, LOOSE_AHEAD)))
}
/// How near the palm's middle of that hand comes to the loose magazine's surface within `ahead` seconds of its flight
/// (gravity and its speed, its turning not counted; 0: now), m.
fn loose_reach(side: usize, ahead: f64) -> Option<f64> {
    let g = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner());
    let l = g.as_ref()?;
    let h = cvr_rig::vrik::hand_shape::drawn(side)?;
    let skin = cvr_rig::vrik::hand_shape::skin(side);
    let mid = [0, 1, 2].map(|k| 0.5 * f64::from(skin.box_lo[k] + skin.box_hi[k]));
    let palm = add(h.bones.wrist.0, qrot(h.bones.wrist.1, mid));
    let fall = if l.body.resting { [0.0; 3] } else { l.body.v };
    let steps = (ahead / 0.04).ceil() as usize;
    (0..=steps)
        .filter_map(|k| {
            let t = ahead * k as f64 / steps.max(1) as f64;
            let at = add(add(l.body.p, scale(fall, t)), [0.0, 0.0, -0.5 * l.prm.gravity * t * t]);
            let local = add(qrot(lb::qconj(l.body.q), sub(palm, at)), l.com);
            l.exact.nearest(local.map(|x| x as f32), 0.3).map(|n| f64::from(n.2))
        })
        .reduce(f64::min)
}
/// A grip closing this near the loose magazine takes it, m (from the palm's middle; the palm is some 2 cm thick).
const TAKE_REACH: f64 = 0.055;
/// Whether the loose magazine touched that hand just now (its last contact with it, this recent, s).
fn loose_touching(side: usize) -> bool {
    let g = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().is_some_and(|l| l.body.since_hand < 0.15 && l.body.hand_parts & if side == 0 { 0x00ff } else { 0xff00 } != 0)
}
/// While the loose magazine is, or within LOOSE_AHEAD of its fall comes, this near the palm the hand takes no fresh one:
/// it waits for that one, m.
const LOOSE_NEAR: f64 = 0.1;
const LOOSE_AHEAD: f64 = 0.4;
/// THE DROPPED MAGAZINE TAKEN BACK (VR: a magazine is a thing, its rounds in it): a grip closing with the palm at it --
/// lying on the hand, or in the air -- takes that magazine, its rounds with it; its entity becomes the hand's.
fn take_dropped(s: &mut State, c: &Ctx, mc: &J, side: usize) -> bool {
    let Some(id) = s.frame.mag.drop_id else { return false };
    // near the palm's middle, or touching that hand (a closed hand meets it with its knuckles, its palm's middle inside)
    let d = loose_reach(side, 0.0).unwrap_or(f64::MAX);
    if d >= TAKE_REACH && !loose_touching(side) {
        return false;
    }
    let from = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|l| (l.body.origin(l.com), l.body.q));
    let wrist = cvr_rig::vrik::hand_shape::drawn(side).map(|h| h.bones.wrist);
    s.frame.mag.take_from = from.zip(wrist).map(|((p, q), (wp, wq))| {
        let i = lb::qconj(wq);
        (qrot(i, sub(p, wp)), lb::qnorm(qmul(i, q)), 0.0)
    });
    loose_let_go();
    s.flick.cancel();
    let rounds = s.frame.mag.drop_rounds.take();
    let mg = &mut s.frame.mag;
    mg.drop_id = None;
    (mg.drop_p, mg.drop_v, mg.drop_q, mg.drop_t) = (None, None, None, 0.0);
    (mg.drop_c, mg.drop_w, mg.drop_rest, mg.drop_hits, mg.drop_touch) = (None, None, None, 0, None);
    mg.ent_id = Some(id);
    mg.route = Some("entity".into());
    mg.hold = None;
    lead_reset(s, "hand");
    let mg = &mut s.frame.mag;
    (mg.state, mg.hand, mg.armed, mg.in_well, mg.guide_out, mg.from_belt) = ("hand", Some(side), false, false, false, false);
    mg.carried = rounds;
    (mg.ins_w, mg.depth) = (Some(0.0), Some(1.0));
    mg.variant.get_or_insert(1);
    mag_fade(s, mc, true, side, None);
    play_snd(&c.weapon, c.snd.s("magGrab"));
    log!("[MagWell] the loose magazine taken back by the hand {:.0} mm from the palm ({} rounds in it)\n", 1000.0 * d, rounds.unwrap_or(0));
    true
}
/// The magazine taken off the hand or out of the air goes into the hold over this long, s: from the pose it was caught
/// in (carried along by the wrist) to the hold's, not turned in one frame.
const TAKE_BLEND: f64 = 0.12;
fn take_blend(s: &mut State, side: usize, t: V3, q: Q, dt: f64) -> (V3, Q) {
    let Some((rp, rq, e)) = s.frame.mag.take_from else { return (t, q) };
    let Some(h) = cvr_rig::vrik::hand_shape::drawn(side) else {
        s.frame.mag.take_from = None;
        return (t, q);
    };
    let e = e + dt;
    s.frame.mag.take_from = (e < TAKE_BLEND).then_some((rp, rq, e));
    let (wp, wq) = h.bones.wrist;
    let u = (e / TAKE_BLEND).min(1.0);
    let u = u * u * (3.0 - 2.0 * u);
    let (fp, fq) = (add(wp, qrot(wq, rp)), qmul(wq, rq));
    ([0, 1, 2].map(|k| fp[k] + (t[k] - fp[k]) * u), qslerp(fq, q, u))
}
/// The rounds a magazine seated on a locked slide gave to the reserve to be chambered, taken back: they leave with it.
fn pending_out(s: &mut State, weapon: &Handle) -> i32 {
    match s.frame.mag.pending.take() {
        Some(p) if p > 0 => {
            take_reserve(weapon, p);
            p
        }
        _ => 0,
    }
}
fn loose_let_go() {
    if let Some(mut l) = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner()).take() {
        l.hands.off(&l.entity);
    }
}
/// PlayerPuppet.OnDetach / shutdown: drop any loose magazine entity/root handles outside the mutex lock.
pub(super) fn detach() {
    let old = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner()).take();
    drop(old);
}
pub(super) fn loose_tick(s: &mut State, weapon: &Handle, mc: &J, dt: f64) -> bool {
    let Some(id) = s.frame.mag.drop_id else {
        loose_let_go();
        return false;
    };
    let mut g = LOOSE_MAG.lock().unwrap_or_else(|p| p.into_inner());
    if g.as_ref().is_none_or(|l| l.id != id) {
        *g = None;
        let (Some(p), Some(q)) = (s.frame.mag.drop_p, s.frame.mag.drop_q) else { return false };
        let Some(e) = super::find_entity(id).ok().filter(|e| !e.is_null()) else { return false };
        // Spawned magazine entities place `mag_mesh` / `vrp_mag_empty` at local `[0, 0, 0]` (`seated_pose` and
        // `hand_target_raw` already add `originOffset` to the entity root!). Never subtract `originOffset` here —
        // on Tsunami Nue that shifted the dropped empty mag collider 63.3 mm too high!
        let origin = [0.0; 3];
        let empty = drop_mag_empty(s);
        sync_mag_empty(&e, empty);
        let exact = if empty {
            mc.s("mesh").and_then(|m| super::loose_hands::mesh_shape(m, origin)).or_else(|| super::loose_hands::exact_shape(&e))
        } else {
            super::loose_hands::exact_shape(&e).or_else(|| mc.s("mesh").and_then(|m| super::loose_hands::mesh_shape(m, origin)))
        };
        let Some((exact, (mut shape, com))) = exact.and_then(|x| lb::Shape::from_compound(&x, 0.003).map(|y| (x, y))) else { return false };
        (shape.long, shape.side) = (dcfg3(mc, "long"), dcfg3(mc, "thin"));
        let prm = lb::Params {
            gravity: mc.f("gravity", 9.81),
            drag: dcfg(mc, "drag"),
            spin_air: dcfg(mc, "spinAir"),
            friction: dcfg(mc, "friction"),
            bounce: dcfg(mc, "bounce"),
            rest_e: dcfg(mc, "restE"),
            spin_damp: dcfg(mc, "spinDamp"),
            max_v: dcfg(mc, "maxV"),
            max_w: dcfg(mc, "maxW"),
            rest_v: dcfg(mc, "restV"),
            touch_rest: dcfg(mc, "touchRest"),
            settle: dcfg(mc, "settle"),
            ..Default::default()
        };
        let body = lb::Body::new(add(p, qrot(q, com)), q, s.frame.mag.drop_v.unwrap_or([0.0; 3]), s.frame.mag.drop_w.unwrap_or([0.0; 3]), &shape, &prm);
        let mut hands = super::loose_hands::LooseHands::default();
        hands.part([super::loose_hands::Free::Fingers; 2]);
        let root = super::loose_hands::root_of(&e);
        log!("[MagWell] the dropped magazine has its exact shape ({} parts, {} probes)\n", exact.parts.len(), shape.probes.len());
        *g = Some(LooseMag { id, entity: e, root, exact, shape, com, body, hands, world: super::gun_flight::GameWorld::about(&super::belt::player()), prm });
    }
    let Some(l) = g.as_mut() else { return false };
    sync_mag_empty(&l.entity, drop_mag_empty(s));
    let touched = s.frame.mag.drop_hits > 0 || s.frame.mag.drop_touch.unwrap_or(0.0) > 0.0;
    if let (false, Some(v)) = (touched, s.frame.mag.drop_v) {
        // a flick of the gun directs it while it falls clear (reload_flick.rs)
        l.body.v = v;
    }
    let dt = dt.min(0.1);
    let (spheres, wrist, slots) = l.hands.spheres(&l.exact, &l.body, l.com, dt);
    let field = cvr_physhands::hand_contact::Field { spheres: &spheres, shape: &l.exact, com: l.com, dt, wrist, ring: None };
    let heard = l.body.advance_with(dt, &l.shape, &l.prm, &mut l.world, Some(&field));
    if let Some(i) = heard.iter().max_by(|a, b| a.speed.total_cmp(&b.speed)).filter(|i| i.speed > 0.6) {
        let rifle = !weapon.is_null() && super::belt::m::<i32>(&super::belt::h(weapon, "GetItemData", &[]), "GetItemType", &[])
            .ok()
            .and_then(|t| crate::script_call::enum_name("gamedataItemType", i64::from(t)))
            .is_some_and(|t| !(t.contains("Handgun") || t.contains("Revolver")));
        super::gun_sounds::impact(&l.entity, i.speed, i.material, super::gun_sounds::Thing::Magazine { rifle, loaded: !s.frame.mag.dry });
    }
    l.hands.draw(&l.entity, &mut l.root, &l.body, l.com, &super::belt::player(), slots);
    let mg = &mut s.frame.mag;
    mg.drop_hits += heard.len() as i32;
    if l.body.since_hand <= 0.0 || l.body.resting {
        mg.drop_touch = Some(mg.drop_touch.unwrap_or(0.0) + dt);
    }
    if l.body.resting {
        mg.drop_rest.get_or_insert(0.0);
    }
    let o = l.body.origin(l.com);
    (mg.drop_p, mg.drop_c, mg.drop_q) = (Some(o), Some(l.body.p), Some(l.body.q));
    (mg.drop_v, mg.drop_w) = (Some(l.body.v), Some(l.body.omega(&l.shape)));
    if DEV_FRESH.swap(false, std::sync::atomic::Ordering::Relaxed) {
        mg.drop_t = 0.0;
    }
    if l.body.since_hand > 0.4 {
        mg.drop_t += dt;
    }
    let over = mg.drop_t >= mc.f("litterTime", 3.0);
    drop(g);
    if over {
        drop_clear(s);
    }
    true
}
/// dropTick: one step of the falling magazine.
fn drop_tick(s: &mut State, c: &Ctx, mc: &J) {
    if loose_tick(s, &c.weapon, mc, c.dt) {
        return;
    }
    let (Some(id), Some(mut cp)) = (s.frame.mag.drop_id, s.frame.mag.drop_c) else { return };
    s.frame.mag.drop_t += c.dt;
    let h = c.dt.min(0.04);
    let mut v = s.frame.mag.drop_v.unwrap_or([0.0; 3]);
    let mut w = s.frame.mag.drop_w.unwrap_or([0.0; 3]);
    let mut q = s.frame.mag.drop_q.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let ctr = drop_centre(mc);
    if let Some(rest) = s.frame.mag.drop_rest {
        let rest = rest + h;
        s.frame.mag.drop_rest = Some(rest);
        let t = (rest / dcfg(mc, "settle")).min(1.0);
        if let (Some(q0), Some(q1), Some(c0), Some(c1)) = (s.frame.mag.drop_q0, s.frame.mag.drop_q1, s.frame.mag.drop_c0, s.frame.mag.drop_c1) {
            q = qslerp(q0, q1, t);
            cp = [0, 1, 2].map(|k| c0[k] + (c1[k] - c0[k]) * t);
        }
    } else {
        v[2] -= mc.f("gravity", 9.81) * h;
        let dg = (1.0 - dcfg(mc, "drag") * h).max(0.0);
        v = scale(v, dg);
        let sg = (1.0 - dcfg(mc, "spinAir") * h).max(0.0);
        w = scale(w, sg);
        if dot(w, w) > 1e-8 {
            let a = qmul([w[0] * 0.5 * h, w[1] * 0.5 * h, w[2] * 0.5 * h, 0.0], q);
            q = qn([q[0] + a[0], q[1] + a[1], q[2] + a[2], q[3] + a[3]]);
        }
        let nxt = add(cp, scale(v, h));
        let stp = sub(nxt, cp);
        let sl = len3(stp);
        let a1 = qrot(q, dcfg3(mc, "long"));
        let rr = dcfg(mc, "probe");
        let arm = dcfg(mc, "arm");
        let fz = c.b[2] + mc.f("floorLift", 0.02);
        let mut touching: Vec<(f64, V3, V3, V3)> = Vec::new();
        let mut material = 0u64;
        for pi in -1i32..=1 {
            let o = scale(a1, arm * f64::from(pi));
            let p0 = add(cp, o);
            let q0 = add(nxt, o);
            let mut hit: Option<(V3, V3)> = None;
            if sl > 1e-4 {
                let kk = (sl + rr) / sl;
                let found = super::reload_core::ray_hit_material(s, p0, add(p0, scale(stp, kk)));
                if let Some((_, _, mat)) = found {
                    material = mat;
                }
                hit = found.map(|(p, n, _)| (p, n));
                if hit.is_some_and(|(_, hn)| dot(v, hn) > -1e-4) {
                    hit = None;
                }
            }
            if hit.is_none() && v[2] < 0.0 && q0[2] - rr <= fz {
                hit = Some(([q0[0], q0[1], fz], [0.0, 0.0, 1.0]));
            }
            if let Some((hp2, hn2)) = hit {
                let pen = rr + 0.001 - dot(sub(q0, hp2), hn2);
                if pen > 0.0 {
                    touching.push((pen, hp2, hn2, o));
                }
            }
        }
        // the strike heard, by what it struck (gun_sounds.rs): the fastest closing contact of this step
        let closing = touching.iter().map(|(_, _, hn, r)| -dot(add(v, cross(w, *r)), *hn)).fold(0.0f64, f64::max);
        if closing > 0.6 {
            if let Ok(e) = super::find_entity(id) {
                let rifle = !c.weapon.is_null() && super::belt::m::<i32>(&super::belt::h(&c.weapon, "GetItemData", &[]), "GetItemType", &[])
                    .ok()
                    .and_then(|t| crate::script_call::enum_name("gamedataItemType", i64::from(t)))
                    .is_some_and(|t| !(t.contains("Handgun") || t.contains("Revolver")));
                super::gun_sounds::impact(&e, closing, material, super::gun_sounds::Thing::Magazine { rifle, loaded: !s.frame.mag.dry });
            }
        }
        cp = nxt;
        let best = touching.last().copied();
        let ii = dcfg(mc, "inertia");
        for (pen, _, hn, r) in &touching {
            let corr = pen - 0.001;
            if corr > 0.0 {
                cp = add(cp, scale(*hn, corr * 0.8));
            }
            let cv = add(v, cross(w, *r));
            let vn = dot(cv, *hn);
            if vn < 0.0 {
                let mu = dcfg(mc, "friction");
                let e2 = if -vn > dcfg(mc, "restE") { dcfg(mc, "bounce") } else { 0.0 };
                let cr = cross(*r, *hn);
                let kn = 1.0 + dot(cr, cr) / ii;
                let jn = -(1.0 + e2) * vn / kn;
                v = add(v, scale(*hn, jn));
                w = add(w, scale(cr, jn / ii));
                let tv = sub(cv, scale(*hn, vn));
                let tl = len3(tv);
                if tl > 1e-6 {
                    let u = scale(tv, 1.0 / tl);
                    let du = cross(*r, u);
                    let kt = 1.0 + dot(du, du) / ii;
                    let jt = (tl / kt).min(mu * jn);
                    v = sub(v, scale(u, jt));
                    w = sub(w, scale(du, jt / ii));
                }
                let dl = (1.0 - dcfg(mc, "spinDamp")).max(0.0);
                w = scale(w, dl);
                let wl = len3(w);
                let wm = dcfg(mc, "maxW");
                if wl > wm {
                    w = scale(w, wm / wl);
                }
            }
            s.frame.mag.drop_hits += 1;
        }
        s.frame.mag.drop_q = Some(q);
        if let Some((_, hp, hn, _)) = best {
            let touch = s.frame.mag.drop_touch.unwrap_or(0.0) + h;
            s.frame.mag.drop_touch = Some(touch);
            if (len3(v) < dcfg(mc, "restV") && len3(w) < 3.0) || touch > dcfg(mc, "touchRest") {
                (s.frame.mag.drop_c, s.frame.mag.drop_v, s.frame.mag.drop_w) = (Some(cp), Some(v), Some(w));
                drop_settle(s, mc, hp, hn);
                v = s.frame.mag.drop_v.unwrap_or(v);
                w = s.frame.mag.drop_w.unwrap_or(w);
            }
        }
    }
    let o2 = qrot(q, ctr);
    let dp = sub(cp, o2);
    let mg = &mut s.frame.mag;
    (mg.drop_c, mg.drop_v, mg.drop_w, mg.drop_q, mg.drop_p) = (Some(cp), Some(v), Some(w), Some(q), Some(dp));
    if let Ok(e) = super::find_entity(id) {
        if !e.is_null() {
            sync_mag_empty(&e, drop_mag_empty(s));
            place_ent(&e, dp, q);
        }
    }
    if s.frame.mag.drop_t >= mc.f("litterTime", 3.0) {
        drop_clear(s);
    }
}
#[allow(clippy::too_many_arguments)]
fn drop_release(s: &mut State, c: &Ctx, mc: &J, p: V3, q: Q, v: V3, w: V3, ent: Option<&str>) {
    drop_clear(s);
    if s.frame.mag.ent_id.is_none() {
        spawn_mag(s, &c.weapon, mc, p, q, ent.or(mc.s("dropEntity")));
    }
    let mg = &mut s.frame.mag;
    (mg.drop_id, mg.ent_id) = (mg.ent_id, None);
    mg.drop_q = Some(q);
    let o2 = qrot(q, drop_centre(mc));
    mg.drop_c = Some(add(p, o2));
    mg.drop_p = Some(p);
    let mut v = v;
    let vl = len3(v);
    if vl > dcfg(mc, "maxV") {
        v = scale(v, dcfg(mc, "maxV") / vl);
    }
    let mut w = w;
    let wl = len3(w);
    if wl > dcfg(mc, "maxW") {
        w = scale(w, dcfg(mc, "maxW") / wl);
    }
    let mg = &mut s.frame.mag;
    (mg.drop_v, mg.drop_w) = (Some(v), Some(w));
    (mg.drop_t, mg.drop_rest, mg.drop_hits, mg.drop_touch) = (0.0, None, 0, Some(0.0));
}
/// stagePose: the finger pose for the depth (two recorded stages blended), cached by its key.
fn stage_pose(s: &mut State, mc: &J, depth: Option<f64>) -> Option<(Pose, String)> {
    let st = mc.g("poseStages").arr();
    if st.is_empty() {
        return None;
    }
    let d = if s.tune.stage >= 0.0 { s.tune.stage } else { depth.unwrap_or(0.0).max(0.0) };
    let (a, b, t) = stage_bracket(st, d);
    let an = vpick(s, a, "pose").as_str().unwrap_or("").to_string();
    let bn = vpick(s, b, "pose").as_str().unwrap_or("").to_string();
    let key = format!("mag|{an}|{bn}|{t:.2}|{}", s.tune.rev);
    if s.frame.mag.stage_key.as_deref() == Some(key.as_str()) {
        return s.frame.mag.stage_pose.clone().map(|p| (p, key));
    }
    let pa = data::pose(&an)?;
    let pb = data::pose(&bn);
    let out = if pb.as_ref().is_some_and(|pb| t > 0.005 && pb.len() == pa.len()) { mix_pose(Some(&pa), pb.as_ref(), t).unwrap_or(pa) } else { pa };
    s.frame.mag.stage_key = Some(key.clone());
    s.frame.mag.stage_pose = Some(out.clone());
    Some((out, key))
}
const PALM_RIDE_EASE: f64 = 0.10;
const PALM_CATCH_RADIUS: f64 = 0.22;
/// Proximity radius (m) around the seated pistol magwell where pressing `B` while holding a fresh pistol mag
/// triggers VR zero-teleport physical pull-out (fresh -> LEFT `slot_out`, old -> RIGHT `slot_in`).
const PALM_PULL_RADIUS: f64 = 0.155;
/// Short post-extraction lockout (s) after pulling the old mag out of the well before inserting the fresh mag.
const PALM_PULL_LOCKOUT: f64 = 0.16;

fn is_pistol_mag(mc: &J) -> bool {
    mc.s("mesh").is_some_and(|m| m.to_lowercase().contains("\\handgun\\"))
}
fn is_palmable_pistol(c: &Ctx, mc: &J) -> bool {
    // Classic vertical bottom-well pistols (`holdOffset.x > 0.06`, excluding horizontal stick-mag pistols
    // like Krausser Grit whose 264 mm horizontal mag cannot sit side-by-side in the palm), plus compact
    // pistol-layout Arasaka Senkoh LX (whose native reload is tactical dual-mag palming).
    let is_senkoh = mc.s("mesh").is_some_and(|m| m.to_lowercase().contains("senkoh_lx"));
    ((is_pistol_mag(mc) && mc.v3("holdOffset").is_some_and(|ho| ho[0] > 0.06)) || is_senkoh)
        && well_physics(c, mc)
        && mc.v3("wellAxis").is_some_and(|a| a[2] < -0.5)
}
fn smooth01(u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}
fn palm_ent(s: &State) -> Handle {
    s.frame.mag.palm.ent_id.and_then(|id| super::find_entity(id).ok()).unwrap_or_else(Handle::null)
}
fn palm_despawn(s: &mut State) {
    if let Some(id) = s.frame.mag.palm.ent_id.take() {
        if s.frame.mag.palm.ride.take().is_some() {
            if let Ok(e) = super::find_entity(id) {
                if !e.is_null() {
                    native::<bool>("VRDetachFromSlot", &[Value::Handle(&e)]);
                }
            }
        }
        if !despawn(id) {
            s.litter.push(id);
        }
    }
    s.frame.mag.palm = super::reload_frame::PalmMag::default();
}
/// Compute the magazine's base pivot and Z-width in hand-slot space (`WeaponLeft` / `WeaponRight`)
/// from the pistol's exact `mesh_shape` AABB.
fn palm_aabb_pivot(mc: &J, side: usize, lp: V3, lk: Q) -> (V3, f64, f64) {
    let up_sign = if side == 0 { 1.0 } else { -1.0 };
    let origin_off = mc.v3("originOffset").unwrap_or([0.0; 3]);
    let (lo, hi) = mc
        .s("mesh")
        .and_then(|mesh| super::loose_hands::mesh_shape(mesh, origin_off))
        .and_then(|c| {
            c.parts.first().map(|(p, at, _)| {
                (
                    [f64::from(p.lo[0] + at[0]), f64::from(p.lo[1] + at[1]), f64::from(p.lo[2] + at[2])],
                    [f64::from(p.hi[0] + at[0]), f64::from(p.hi[1] + at[1]), f64::from(p.hi[2] + at[2])],
                )
            })
        })
        .unwrap_or_else(|| {
            let fl = dcfg(mc, "flat").clamp(0.010, 0.022);
            ([-fl, -0.026, -0.105], [fl, 0.026, 0.010])
        });
    let (mut up_min, mut y_min, mut y_max, mut z_min, mut z_max) = (f64::MAX, f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for &ix in &[lo[0], hi[0]] {
        for &iy in &[lo[1], hi[1]] {
            for &iz in &[lo[2], hi[2]] {
                let c = add(lp, qrot(lk, [ix, iy, iz]));
                let up_coord = c[0] * up_sign;
                up_min = up_min.min(up_coord);
                y_min = y_min.min(c[1]);
                y_max = y_max.max(c[1]);
                z_min = z_min.min(c[2]);
                z_max = z_max.max(c[2]);
            }
        }
    }
    // Use the magazine's true lateral thickness (`hi[0] - lo[0]` in weapon/mag space, ~20–26 mm) rather than the
    // slanted AABB's inflated Z projection (~38–48 mm), so `sep_z` (~30–33 mm) clears both mags cleanly without
    // pushing the outer FRESH mag 5 mm into the thumb pad!
    let z_width = (hi[0] - lo[0]).abs().max(0.018);
    let base_pivot = [(up_min + 0.014) * up_sign, 0.5 * (y_min + y_max), 0.5 * (z_min + z_max)];
    (base_pivot, z_width, up_sign)
}
/// VR outer/left V-slot (`slot_out`, where the FRESH magazine sits from approach through insertion):
/// shifted outward along `+Z_slot` (LEFT on left hand, RIGHT on right hand — away from the pistol grip),
/// forward (+9mm) & slightly lifted (+3mm) off the thumb base so the thumb stays straight & natural (VR
/// `GPistol_Magazine_MagPalming_Pistol*`), and canted 17 deg outward (`\`) around `+Y_slot`.
/// Verified in `tools/dual_mag_generator/dual_mag_baker.cpp` against real FPP hand mesh (0.00 mm bind error) + Unity grip.
fn palm_outer_slot(mc: &J, side: usize, lp: V3, lk: Q, tuck: f64) -> (V3, Q) {
    let t = tuck.clamp(0.0, 1.0);
    if t <= 1e-4 {
        return (lp, lk);
    }
    let (base_pivot, z_width, up_sign) = palm_aabb_pivot(mc, side, lp, lk);
    // Unity thickness ~26 mm -> sep_z=33 mm, Ticon ~36 mm -> sep_z=36 mm; optional `dualMagShiftZ` / `dualMagOutShiftZ`
    // shifts the pair/outer mag cleanly rightward away from the thumb without lifting off the palm!
    let sep_z = (z_width + 0.007).clamp(0.030, 0.036) * t;
    let dz = (mc.f("dualMagShiftZ", 0.0) + mc.f("dualMagOutShiftZ", 0.0)) * t;
    let pitch_half = (mc.f("dualMagPitchDeg", 0.0) * up_sign * t).to_radians() * 0.5;
    let q_pitch = [0.0, 0.0, pitch_half.sin(), pitch_half.cos()];
    let splay_half = (-17.0_f64 * up_sign * t).to_radians() * 0.5;
    let q_splay = [0.0, splay_half.sin(), 0.0, splay_half.cos()];
    let yaw_half = (3.0_f64 * t).to_radians() * 0.5;
    let q_yaw = [yaw_half.sin(), 0.0, 0.0, yaw_half.cos()];
    let q_rel = qn(qmul(q_splay, qmul(q_yaw, q_pitch)));
    let lk2 = qn(qmul(q_rel, lk));
    let shifted_pivot = add(base_pivot, [0.004 * up_sign * t, 0.009 * t, sep_z + dz]);
    let lp2 = add(shifted_pivot, qrot(q_rel, sub(lp, base_pivot)));
    (lp2, lk2)
}
/// VR inner/right V-slot (`slot_in`, where the OLD magazine sits after being pulled straight out of the pistol):
/// at `splay = 0` it is the exact calibrated magwell-docked pose `(lp, lk)`; once pulled clear of the well,
/// `splay -> 1` opens a +9 deg inward tilt (`/`) & -6 mm shift clamping OLD cleanly between Index and Middle/Ring/Pinky.
fn palm_inner_slot(mc: &J, side: usize, lp: V3, lk: Q, splay: f64) -> (V3, Q) {
    let t = splay.clamp(0.0, 1.0);
    if t <= 1e-4 {
        return (lp, lk);
    }
    let (base_pivot, _, up_sign) = palm_aabb_pivot(mc, side, lp, lk);
    let dz = mc.f("dualMagShiftZ", 0.0) * t;
    let pitch_half = (mc.f("dualMagPitchDeg", 0.0) * up_sign * t).to_radians() * 0.5;
    let q_pitch = [0.0, 0.0, pitch_half.sin(), pitch_half.cos()];
    let splay_half = (9.0_f64 * up_sign * t).to_radians() * 0.5;
    let q_splay = [0.0, splay_half.sin(), 0.0, splay_half.cos()];
    let q_rel = qn(qmul(q_splay, q_pitch));
    let lk2 = qn(qmul(q_rel, lk));
    let shifted_pivot = add(base_pivot, [0.0, 0.002 * t, -0.006 * t + dz]);
    let lp2 = add(shifted_pivot, qrot(q_rel, sub(lp, base_pivot)));
    (lp2, lk2)
}
/// Delay (seconds) matching VR `MagReleaseInteraction._reachTime` (0.05 s) for catch-from-below fallback.
const PALM_RELEASE_DELAY: f64 = 0.050;
/// Smooth gravity-Bezier drop duration (seconds) for catching the old magazine from below into `slot_in`.
const PALM_DROP_DUR: f64 = 0.18;
/// Total elapsed time from pressing `B` (below-grip catch) until the old magazine lands in `slot_in`.
const PALM_CATCH_END: f64 = PALM_RELEASE_DELAY + PALM_DROP_DUR;
/// Extra settle margin after a below-grip catch before upward hand motion unlocks the magwell guide.
const PALM_WELL_SETTLE: f64 = 0.05;
/// Minimum upward push (meters) toward the magwell after a below-grip catch to intentionally engage insertion.
const PALM_WELL_PUSH_UNLOCK: f64 = 0.025;

/// Compute the zero-overshoot quadratic-Bezier drop pose `(pos, rot)` for the old magazine sliding cleanly
/// out of the pistol grip `(sx, sq_well)` along `well_axis` directly into the catching inner palm `(target_p, target_q)`.
fn palm_drop_bezier(sx: V3, sq_well: Q, well_axis: V3, target_p: V3, target_q: Q, insert_run: f64, u: f64) -> (V3, Q) {
    let u = u.clamp(0.0, 1.0);
    let to_palm = sub(target_p, sx);
    let along = dot(to_palm, well_axis).clamp(0.032, insert_run * 0.85);
    let ctrl = add(sx, scale(well_axis, along * 0.72));
    let s_pos = 0.30 * u * u + 0.70 * (u * u * (3.0 - 2.0 * u));
    let om = 1.0 - s_pos;
    let wp = [0, 1, 2].map(|i| om * om * sx[i] + 2.0 * om * s_pos * ctrl[i] + s_pos * s_pos * target_p[i]);
    let q_u = ((u - 0.18) / 0.82).clamp(0.0, 1.0);
    let s_rot = q_u * q_u * (3.0 - 2.0 * q_u);
    let wq = qslerp(sq_well, target_q, s_rot);
    (wp, wq)
}

/// Position the companion palmed magazine (`s.frame.mag.palm.ent_id`) in its fixed VR V-slot:
/// - Stage 3 (`companion_is_fresh == true`): FRESH mag stays parked in `slot_out` (LEFT/outer prong `\`)
///   while the OLD mag slides physically out of the pistol grip in `slot_in`.
/// - Stages 4–5 (`companion_is_fresh == false`): OLD mag stays parked in `slot_in` (RIGHT/inner prong `/`)
///   while the FRESH mag in `slot_out` aligns straight into the pistol magwell!
fn palm_tick(s: &mut State, c: &Ctx, mc: &J, side: usize, lp2: V3, lk2: Q) {
    let e = palm_ent(s);
    if e.is_null() {
        return;
    }
    if let Some(skin) = s.frame.mag.palm.skin_want.take() {
        for comp in super::belt::components(&e) {
            let name = super::belt::comp_name(&comp);
            if is_mag_mesh_comp(&name) || name == "vrp_mag_empty" {
                super::belt::set_cname_prop(&comp, "meshAppearance", CName::hashed(&skin).0);
                crate::engine_objects::component_refresh_appearance(&comp);
            }
        }
    }
    let is_empty = if s.frame.mag.palm.companion_is_fresh {
        s.frame.mag.palm.carried.is_some_and(|r| r <= 0)
    } else {
        s.frame.mag.palm.rounds <= 0
    };
    sync_mag_empty(&e, is_empty);
    let now = super::belt::now();
    let Some((sp, sq)) = hold_slot_tr(s, mc, side) else { return };
    let target_p = add(sp, qrot(sq, lp2));
    let target_q = qn(qmul(sq, lk2));

    // Below-grip catch fallback: drop OLD mag straight down along `well_axis` into `slot_in` (right/inner palm!).
    if let Some((orig_sx, orig_sq, t0)) = s.frame.mag.palm.spawn_pose {
        let elapsed = (now - t0).max(0.0);
        if elapsed < PALM_CATCH_END {
            let (sx, sq_well) = seated_world(c, mc).unwrap_or((orig_sx, orig_sq));
            let (wp, wq) = if elapsed < PALM_RELEASE_DELAY {
                (sx, sq_well)
            } else {
                let u = ((elapsed - PALM_RELEASE_DELAY) / PALM_DROP_DUR).clamp(0.0, 1.0);
                let ax = well_axis_of(c, mc, None).unwrap_or([0.0, 0.0, -1.0]);
                palm_drop_bezier(sx, sq_well, ax, target_p, target_q, mc.f("insertRun", 0.115), u)
            };
            let (da, _) = fresh_delta(c.b);
            let (p_led, _) = lead_world(s, "palm", add(wp, da));
            place_ent(&e, p_led, wq);
            s.frame.mag.palm.last_world = Some((p_led, wq));
            return;
        }
    }

    // Riding zero-lag in hand slot (`WeaponLeft` / `WeaponRight`).
    if !s.frame.mag.palm.logged {
        play_snd(&c.weapon, c.snd.s("magGrab"));
        native::<()>("VRHapticEvent", &[Value::Int32(1), Value::Int32(if side == 0 { 1 } else { 2 })]);
    }
    let cushion_x = s.frame.mag.palm.spawn_pose.map_or(0.0, |(_, _, t0)| {
        let post = (now - t0 - PALM_CATCH_END).max(0.0);
        if post < 0.09 {
            -0.005 * (std::f64::consts::PI * (post / 0.09)).sin()
        } else {
            0.0
        }
    });
    let up_sign = if side == 0 { 1.0 } else { -1.0 };
    let lp2_cush = [lp2[0] + cushion_x * up_sign, lp2[1], lp2[2]];
    let comp = s.frame.mag.slot_comp.lock();
    let root = transform_root(&e);
    if !comp.is_null() && !root.is_null() {
        let slot = if side == 0 { mc.s("holdSlot").unwrap_or("WeaponLeft") } else { mc.s("holdSlotRight").unwrap_or("WeaponRight") };
        let ride = match s.frame.mag.palm.ride {
            Some(r) if r.0 == side => Some(r),
            other => {
                if other.is_some() {
                    native::<bool>("VRDetachFromSlot", &[Value::Handle(&e)]);
                }
                s.frame.mag.palm.ride = None;
                if native::<bool>("VRAttachToSlot", &[Value::Handle(&e), Value::Handle(&comp), Value::U64(CName::hashed(slot).0)]) == Some(true) {
                    let fp = m::<[f32; 4]>(&root, "GetLocalPosition", &[]).ok().map(f3).unwrap_or(lp2_cush);
                    let fq = m::<[f32; 4]>(&root, "GetLocalOrientation", &[]).ok().map(f4).unwrap_or(lk2);
                    let r = (side, fp, fq, now);
                    s.frame.mag.palm.ride = Some(r);
                    Some(r)
                } else {
                    None
                }
            }
        };
        if let Some(ride) = ride {
            let u = ((now - ride.3) / PALM_RIDE_EASE).clamp(0.0, 1.0);
            let k = smooth01(u);
            let p = [0, 1, 2].map(|i| ride.1[i] + (lp2_cush[i] - ride.1[i]) * k);
            let q = qslerp(ride.2, lk2, k);
            if set_local(&root, p, q) {
                s.frame.mag.palm.last_local = Some((p, q));
                if !s.frame.mag.palm.logged {
                    s.frame.mag.palm.logged = true;
                    log!("[MagPalm] companion mag riding in {} slot (lp2={:.3?})\n", if s.frame.mag.palm.companion_is_fresh { "outer/LEFT" } else { "inner/RIGHT" }, lp2);
                }
                return;
            }
        }
    }
    // Fallback: world-space placement
    let wp_cush = add(sp, qrot(sq, lp2_cush));
    let (da, _) = fresh_delta(c.b);
    let (p_led, _) = lead_world(s, "palm", add(wp_cush, da));
    place_ent(&e, p_led, target_q);
    s.frame.mag.palm.last_local = Some((lp2_cush, lk2));
    s.frame.mag.palm.last_world = Some((p_led, target_q));
    if !s.frame.mag.palm.logged {
        s.frame.mag.palm.logged = true;
        log!("[MagPalm] companion mag world-placed in {} slot (lp2={:.3?})\n", if s.frame.mag.palm.companion_is_fresh { "outer/LEFT" } else { "inner/RIGHT" }, lp2);
    }
}
fn mag_fade(s: &mut State, mc: &J, on: bool, side: usize, depth: Option<f64>) {
    if on {
        let run = mc.f("insertRun", 0.115).max(0.02);
        if s.frame.mag.palm.ent_id.is_some() {
            let p_dock = mc.s("dualMagDockPose").and_then(data::pose).or_else(|| data::pose("dual_mag_dock"));
            let p_cradle = mc.s("dualMagCradlePose").and_then(data::pose).or_else(|| data::pose("dual_mag_cradle"));
            let p_insert = mc.s("dualMagInsertPose").and_then(data::pose).or_else(|| data::pose("dual_mag_insert"));
            if let (Some(dock), Some(cradle), Some(ins)) = (p_dock, p_cradle, p_insert) {
                if s.frame.mag.palm.companion_is_fresh {
                    // Stage 3: physical pull-out of OLD mag in RIGHT palm while FRESH mag stays tucked LEFT.
                    // Smoothly transition `dual_mag_dock` (d=0 at pistol grip) -> `dual_mag_cradle` (d=run pulled clear).
                    let u = smooth01(depth.unwrap_or(0.0) / run);
                    let key = format!("dualmag|pull|{u:.2}");
                    let mixed = mix_pose(Some(&dock), Some(&cradle), u).unwrap_or(cradle);
                    fade_in_table(s, side, &key, Some(&mixed));
                    return;
                } else {
                    // Stages 4–5: V-cradle in air (`dual_mag_cradle`) smoothly blending -> `dual_mag_insert`
                    // as FRESH mag (`slot_out`) enters the pistol grip while OLD mag (`slot_in`) stays clear to the right!
                    let w_ins = if s.frame.mag.state == "well" {
                        1.0 - (depth.unwrap_or(run) / run).clamp(0.0, 1.0)
                    } else {
                        let w_mag = s.frame.mag.ins_w.unwrap_or(0.0).clamp(0.0, 1.0);
                        let d_w = depth.map_or(0.0, |d| 1.0 - (d / run).clamp(0.0, 1.0));
                        (w_mag * d_w).clamp(0.0, 1.0)
                    };
                    let u = smooth01(w_ins);
                    if u <= 0.02 {
                        fade_in_table(s, side, "dualmag|cradle", Some(&cradle));
                    } else if u >= 0.98 {
                        fade_in_table(s, side, "dualmag|insert", Some(&ins));
                    } else {
                        let key = format!("dualmag|ins|{u:.2}");
                        let mixed = mix_pose(Some(&cradle), Some(&ins), u).unwrap_or(ins);
                        fade_in_table(s, side, &key, Some(&mixed));
                    }
                    return;
                }
            }
        } else if s.frame.mag.palm.tuck > 0.01 {
            // Stage 2: approaching pistol grip -> smoothly blend single-mag carry into `dual_mag_dock`
            // (FRESH mag tucked LEFT pinched by Thumb+Index, FREE right/inner palm pressing flush on seated OLD mag)!
            let w = smooth01(s.frame.mag.palm.tuck);
            if let Some(dock) = mc.s("dualMagDockPose").and_then(data::pose).or_else(|| data::pose("dual_mag_dock")) {
                if w < 0.98 {
                    if let Some((sp, sk)) = stage_pose(s, mc, depth) {
                        let key = format!("dualmag|dock|{sk}|{w:.2}");
                        if let Some(mixed) = mix_pose(Some(&sp), Some(&dock), w) {
                            fade_in_table(s, side, &key, Some(&mixed));
                            return;
                        }
                    }
                }
                fade_in_table(s, side, "dualmag|dock|1.00", Some(&dock));
                return;
            }
        }
        match stage_pose(s, mc, depth) {
            Some((ps, key)) => fade_in_table(s, side, &key, Some(&ps)),
            None => fade_in(s, side, mc.s("pose")),
        }
    } else if s.fade.key.as_deref() == mc.s("pose")
        || s.fade.key.as_deref().is_some_and(|k| k.starts_with("mag|") || k.starts_with("dualmag|"))
    {
        fade_out(s);
    }
}
enum PalmSlot {
    Outer(f64),
    Inner(f64),
}
/// Compute a held or palmed magazine's `(world_pos, world_rot, slot_local_pos, slot_local_rot)` with the V-slot
/// transform (`palm_outer_slot` or `palm_inner_slot`) applied in the canonical pre-`fb` slot frame before un-compensating
/// `fb`, keeping primary and companion magazines in the exact same coordinate frame.
fn hand_target_slot(s: &mut State, c: &Ctx, mc: &J, side: usize, slot: PalmSlot) -> Option<(V3, Q, V3, Q)> {
    let Some((mut sp, mut sq)) = hold_slot_tr(s, mc, side) else {
        s.frame.mag.diag = "hold slot did not resolve".into();
        return None;
    };
    if c.db.is_none() {
        s.frame.mag.diag = "no gun basis".into();
        return None;
    }
    let fr = wrist_to_slot(side, true);
    let fb = fr.and_then(|(r, e)| slot_bind(side, r, e));
    if let (Some((fr_r, fr_e)), Some(b)) = (fr, fb) {
        let wq = qmul(sq, neg(fr_e));
        let a = qrot(wq, fr_r);
        let b2 = qrot(wq, [b[0], b[1], b[2]]);
        sp = add(sub(sp, a), b2);
        sq = qmul(wq, [b[3], b[4], b[5], b[6]]);
    }
    let Some(wm) = weapon_model_q(c) else {
        s.frame.mag.diag = "no weapon orientation".into();
        return None;
    };
    let (ho0, hb) = hold_at(s, mc);
    let ho_in = hand_hold(side, Some(ho0)).unwrap_or([0.0; 3]);
    let bq = basis_quat(c.gf, c.gd, c.gs);
    let r = qmul(neg(bq), wm);
    let k_in = hand_hold_rot(side, qmul(hb, r));
    let (ho, mut k) = match slot {
        PalmSlot::Outer(tuck) if tuck > 1e-4 => palm_outer_slot(mc, side, ho_in, k_in, tuck),
        PalmSlot::Inner(splay) if splay > 1e-4 => palm_inner_slot(mc, side, ho_in, k_in, splay),
        _ => (ho_in, k_in),
    };
    let mut t = add(sp, qrot(sq, ho));
    let rq = qmul(sq, k);
    t = add(t, origin_shift(mc, rq));
    let ep = mag_ent(s);
    let got = (!ep.is_null()).then(|| m::<[f32; 4]>(&ep, "GetWorldPosition", &[]).ok()).flatten();
    s.frame.mag.diag = format!(
        "slot({:.2},{:.2},{:.2}) want({:.2},{:.2},{:.2}) got({})",
        sp[0],
        sp[1],
        sp[2],
        t[0],
        t[1],
        t[2],
        got.map_or("-".to_string(), |p| format!("{:.2},{:.2},{:.2}", p[0], p[1], p[2]))
    );
    let ol = qrot(k, mc.v3("originOffset").unwrap_or([0.0; 3]));
    let mut l0 = add(ho, ol);
    if let (Some((fr_r, fr_e)), Some(b)) = (fr, fb) {
        let bq7 = [b[3], b[4], b[5], b[6]];
        let p2 = qrot(bq7, l0);
        l0 = qrot(neg(fr_e), sub(add([b[0], b[1], b[2]], p2), fr_r));
        let c1 = qmul(bq7, k);
        k = qmul(neg(fr_e), c1);
    }
    Some((t, rq, l0, k))
}
fn hand_target_raw(s: &mut State, c: &Ctx, mc: &J, side: usize, outer_tuck: f64) -> Option<(V3, Q, V3, Q)> {
    hand_target_slot(s, c, mc, side, PalmSlot::Outer(outer_tuck))
}
/// handTarget: where the active held magazine goes for the hand (automatically applies `slot_out` tuck during Stage 2 & Stages 4–5).
fn hand_target(s: &mut State, c: &Ctx, mc: &J, side: usize) -> Option<(V3, Q, V3, Q)> {
    let outer_tuck = if s.frame.mag.palm.active_in_outer {
        1.0
    } else if s.frame.mag.seated_in_gun && s.frame.mag.palm.ent_id.is_none() {
        smooth01(s.frame.mag.palm.tuck)
    } else {
        0.0
    };
    hand_target_raw(s, c, mc, side, outer_tuck)
}
/// Companion magazine target in the exact canonical pre-`fb` slot frame (`slot_out` for fresh, `slot_in` for old).
fn hand_target_companion(s: &mut State, c: &Ctx, mc: &J, side: usize) -> Option<(V3, Q, V3, Q)> {
    let slot = if s.frame.mag.palm.companion_is_fresh {
        PalmSlot::Outer(1.0)
    } else {
        PalmSlot::Inner(smooth01(s.frame.mag.palm.inner_splay))
    };
    hand_target_slot(s, c, mc, side, slot)
}
fn pull_w(d: f64, r: f64, g: f64) -> f64 {
    if d < 0.0 || d > r {
        return 0.0;
    }
    ((1.0 - d / r) * g).min(1.0)
}
/// seatMag: the magazine home in the gun -- the rounds from the reserve (on the rack when the slide is on its stop).
/// If the hand was palming an old magazine alongside the fresh one (tactical dual-mag reload), promotes the palmed
/// old magazine cleanly into single-mag hand carry so the player can stow it to the belt or drop it.
fn seat_mag(s: &mut State, c: &Ctx, x: &MagCtx, hh: Option<usize>) {
    let mc = x.mc;
    let keep_palm = hh.filter(|_| s.frame.mag.palm.ent_id.is_some());
    // Capture the current pinned wrist pose before clearing the mag so the wrist eases smoothly back to the raw
    // controller over ~90 ms instead of teleporting in 1 frame.
    let unpin_pose = hh.and_then(|h| {
        well_axis_of(c, mc, None)
            .and_then(|u| well_wrist_target(s, c, mc, x.w, u, 0.0, None, h))
            .or(x.tw)
    });
    // Turn on the weapon's native magazine FIRST and keep the seated entity for 1 overlap frame (`despawn_delay`)
    // so `VRRigTrackWrite`/`VRRigWriteScale` propagates on the animation thread before the entity vanishes (0 blink!).
    gun_mag(mc, true);
    if let Some(id) = s.frame.mag.ent_id.take() {
        if let Ok(e) = super::find_entity(id) {
            if !e.is_null() {
                if let Some((sx, sq)) = seated_world(c, mc) {
                    if !well_local(&e, c, mc, sx, sq) {
                        place_ent(&e, sx, sq);
                    }
                }
            }
        }
        s.frame.mag.despawn_delay.push((id, 1));
    }
    hold_hide(s, None);
    if keep_palm.is_none() {
        drop_clear(s);
    }
    if keep_palm.is_none() {
        mag_fade(s, mc, false, 0, None);
    }
    item_drop(s, 0, LEFT_SLOT);
    item_drop(s, 1, RIGHT_SLOT);
    s.frame.mag.in_well = false;
    if let Some(h) = hh {
        (s.frame.mag.magnet, s.frame.mag.mag_side) = (0, None);
        if let Some((tp, tq)) = unpin_pose {
            start_unpin_ease(s, c, h, tp, tq, 0.09);
        } else {
            mag_release(Some(h));
        }
        // Keep inserting-hand collision disabled for 220 ms after seating so pulling away from the grip never bounces!
        cvr_rig::vrik::physhands::body::suppress_hand_collision(h, 220);
    }
    let mg = &mut s.frame.mag;
    (mg.state, mg.hand, mg.armed) = ("in", None, false);
    mg.depth = Some(0.0);
    (mg.glide, mg.take_from, mg.hand_ride) = (None, None, None);
    mg.fresh_load = true;
    let cor = mc.g("chamberOnRack");
    let rack = cor == &J::Bool(true) || (cor.as_str() == Some("dry") && mg.dry);
    mg.dry = false;
    let w = &c.weapon;
    let has_ch = super::reload_frame::has_chamber(c.cfg);
    let already_chambered = has_ch && s.frame.slide.chambered && !s.frame.slide.locked && mag_ammo(w).unwrap_or(0) >= 1;
    let cap = mag_capacity(w);
    let load = match s.frame.mag.carried {
        Some(l) => {
            give_reserve(w, l);
            l
        }
        None => cap.min(reserve_ammo(w)),
    };
    if already_chambered {
        let total = load + 1;
        let now = super::belt::now();
        set_mag_ammo(s, w, total);
        s.frame.slide.own_spend_at = Some(now);
        s.frame.slide.ammo_last = Some(total.min(cap.max(total)));
        if total > cap && cap > 0 {
            // If Cyberpunk clamps SetAmmoCountEvent to magazine capacity, hold the +1 overflow round
            // until the first shot (cleared automatically if the engine natively accepts cap + 1).
            s.frame.slide.chamber_plus_one = true;
            s.frame.slide.plus_one_cap = cap;
            s.frame.slide.plus_one_at = now;
            s.frame.slide.ammo_last = Some(cap);
        } else {
            s.frame.slide.chamber_plus_one = false;
        }
        s.frame.mag.pending = None;
        s.frame.mag.loaded = Some(load);
        s.frame.slide.user_closed = false;
        s.frame.slide.shot_empty = false;
    } else if s.frame.slide.locked || (has_ch && super::reload_frame::has_manual_rack(c.cfg) && !s.frame.slide.chambered) || rack {
        if load > 0 && super::vr_perks::auto_rack_on_move() {
            // #20 Muscle Memory: automatically release locked slide or chamber round when seating a mag on the move.
            if s.frame.slide.locked {
                s.frame.mag.pending = Some(load);
                s.frame.mag.loaded = Some(load);
                s.frame.slide.chamber_plus_one = false;
                super::reload_frame::execute_slide_release(s, c);
            } else {
                let now = super::belt::now();
                set_mag_ammo(s, w, load);
                s.frame.slide.own_spend_at = Some(now);
                s.frame.slide.ammo_last = Some(load);
                s.frame.mag.pending = None;
                s.frame.mag.loaded = Some(load);
                s.frame.slide.chambered = true;
                s.frame.slide.shot_empty = false;
                s.frame.slide.user_closed = false;
                play_snd(w, c.snd.s("slideRelease"));
            }
        } else {
            s.frame.mag.pending = (load > 0).then_some(load);
            s.frame.mag.loaded = Some(load);
            s.frame.slide.chamber_plus_one = false;
            if !s.frame.slide.locked && c.cfg.g("slide").g("lockLocal").present() {
                s.frame.slide.user_closed = true;
            }
        }
    } else {
        let now = super::belt::now();
        set_mag_ammo(s, w, load);
        s.frame.slide.own_spend_at = Some(now);
        s.frame.slide.ammo_last = Some(load);
        s.frame.mag.pending = None;
        s.frame.mag.loaded = Some(load);
        s.frame.slide.chambered = load > 0;
        s.frame.slide.shot_empty = false;
        s.frame.slide.user_closed = false;
    }
    s.frame.mag.carried = None;
    play_snd(w, c.snd.s("magIn"));
    super::vr_perks::notify_mag_seated();
    if let Some(h) = keep_palm {
        let palm = std::mem::take(&mut s.frame.mag.palm);
        let now = super::belt::now();
        let take_from = if palm.ride.is_none() {
            palm.last_world.zip(cvr_rig::vrik::hand_shape::drawn(h)).map(|((wp, wq), hand)| {
                let (hp, hq) = hand.bones.wrist;
                (qrot(neg(hq), sub(wp, hp)), qn(qmul(neg(hq), wq)), 0.0)
            })
        } else {
            None
        };
        lead_reset(s, "hand");
        let mg = &mut s.frame.mag;
        mg.ent_id = palm.ent_id;
        mg.hand_ride = if palm.ride.is_some() { palm.last_local.map(|(p, q)| (h, p, q, now)).or(palm.ride) } else { None };
        mg.take_from = take_from;
        mg.seated_in_gun = true;
        mg.from_belt = false;
        mg.state = "hand";
        mg.hand = Some(h);
        mg.in_well = false;
        mg.ins_w = Some(0.0);
        mg.depth = Some(1.0);
        mg.route = Some("entity".into());
        mg.grip_lock = false;
        if palm.companion_is_fresh {
            // Player pushed the OLD mag back into the pistol during Stage 3 pull-out -> keep holding the FRESH mag
            // and smoothly untuck it back to center single-mag carry without any auto-magnet onto the grip!
            mg.carried = palm.carried;
            mg.armed = true;
            mg.palm.tuck = 1.0;
            mg.palm.dock_w = 0.0;
            log!("[MagPalm] old mag re-seated -> keeping fresh mag in hand\n");
        } else {
            // Stage 5 complete: FRESH mag seated in pistol -> keep holding OLD mag in `slot_in` (0 mm jump)!
            let old_rds = palm.carried.unwrap_or(palm.rounds);
            mg.carried = Some(old_rds);
            mg.armed = false;
            log!("[MagPalm] fresh mag seated -> holding old mag ({old_rds} rds) in hand\n");
        }
        mag_fade(s, mc, true, h, Some(1.0));
    } else {
        s.frame.mag.in_well = false;
        s.frame.mag.seated_in_gun = false;
        s.frame.mag.grip_lock = true;
        s.frame.mag.palm = super::reload_frame::PalmMag::default();
    }
}
/// Compute rounds leaving with the magazine vs staying in the chamber (+1 rule).
/// Returns `(rounds_in_mag, left_in_chamber)`.
fn mag_out_ammo(s: &mut State, cfg: &J, weapon: &Handle) -> (i32, bool) {
    let mut had = mag_ammo(weapon).unwrap_or(0) + pending_out(s, weapon);
    if std::mem::take(&mut s.frame.slide.chamber_plus_one) {
        take_reserve(weapon, 1);
        had += 1;
    }
    let chamber = super::reload_frame::has_chamber(cfg) && s.frame.slide.chambered && !s.frame.slide.locked && had > 0;
    let keep = i32::from(chamber);
    let in_mag = (had - keep).max(0);
    super::reload_frame::slide_closed_on_mag_out(s, cfg, had);
    set_mag_ammo(s, weapon, keep);
    let now = super::belt::now();
    s.frame.slide.own_spend_at = Some(now);
    s.frame.slide.ammo_last = Some(keep);
    s.frame.mag.zero_at = Some(now);
    (in_mag, chamber)
}
// ---------------------------------------------------------------- THE WELL, VR WAY
// Physical magazine well: an unlocked magazine is a body on
// one axis. Not held, it runs along the well under gravity and the gun's own acceleration as felt in the gun's frame,
// held back by Coulomb friction from the rest of that acceleration (the magazine pressed against the well's wall) and,
// near the top, by the catch's drag while the release is not pressed; it locks at the seat fraction once the release
// is let go (the click, its rounds back in the gun), and past the mouth it falls free with the speed it had. Let go
// part way in, it stays there; the free hand takes it back by its base, or a palm pushed up into the base drives it in;
// a flick of the gun seats it or throws it out.

/// A development request (`magwell <mm> [release]`): the seated magazine unlocked and left that far out of its seat, still
/// (the release held for its first frames with `release`).
static DEV_WELL: std::sync::Mutex<Option<(f64, bool, f64)>> = std::sync::Mutex::new(None);
pub(super) fn dev_well(rest: &str) -> String {
    let mut a = rest.split_whitespace();
    let Some(mm) = a.next().and_then(|v| v.parse::<f64>().ok()) else { return "usage: magwell <mm out of the seat> [release]".into() };
    let release = a.next() == Some("release");
    *DEV_WELL.lock().unwrap_or_else(|p| p.into_inner()) = Some((mm / 1000.0, release, super::belt::now()));
    format!("the seated magazine to {mm:.0} mm out{}", if release { ", the release held" } else { "" })
}
/// The ease of a magazine let go in the well from the hand's pose onto the well's line, seconds.
const WELL_EASE: f64 = 0.08;
/// Frames a found entity is placed before the old look (the gun's own magazine, the hand's carrier) goes.
const WELL_SHOWN: i32 = 2;

/// Whether this gun's magazine runs in its well VR way: a straight well on the weapon's own basis, the magazine an
/// entity (not a turned, bent or many-axis well, a hatch, a cylinder or a self-seat). The rifles whose magazine the
/// hand pulls (handPull, with the left trigger as the release: pullTrigger) take it by the well too.
fn well_physics(c: &Ctx, mc: &J) -> bool {
    c.g_weapon
        && mc.v3("wellAxis").is_some()
        && mc.s("entity").is_some()
        && !mc.g("wellBend").present()
        && !mc.g("eject").present()
        && !mc.g("selfSeat").present()
        && !c.cfg.g("hatch").b("manual")
        && !mc.g("well").b("off")
}
/// The well's axis the magazine runs along: the other one the hand brought it in by (wellAxes, the gun's basis as the
/// magnet reads them), else wellAxis.
fn well_axis_of(c: &Ctx, mc: &J, alt: Option<V3>) -> Option<V3> {
    let Some(a) = alt else { return well_axis(c, mc) };
    let u = in_basis(c, a);
    let l = len3(u);
    (l > 1e-6).then(|| scale(u, 1.0 / l))
}
/// The magazine's other well axis picked while the hand brings it in (wellAxes; None: wellAxis).
fn picked_alt(s: &State, mc: &J) -> Option<V3> {
    let k = s.frame.mag.well_pick;
    if k <= 0 {
        return None;
    }
    mc.g("wellAxes").arr().get(k as usize - 1).and_then(|a| a.as_array()).and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?]))
}
/// The well's axis in the world, out of the gun (wellAxis on the weapon's own orientation).
fn well_axis(c: &Ctx, mc: &J) -> Option<V3> {
    let wq = f4(m::<[f32; 4]>(&c.weapon, "GetWorldOrientation", &[]).ok()?);
    let u = qrot(wq, mc.v3("wellAxis")?);
    let l = len3(u);
    (l > 1e-6).then(|| scale(u, 1.0 / l))
}
fn seat_frac(s: &State, mc: &J) -> f64 {
    if s.tune.seat >= 0.0 {
        s.tune.seat
    } else if mc.b("earlySeat") || mc.g("selfSeat").present() {
        super::vr_perks::magwell_seat_frac(mc.f("seatAt", 0.55).clamp(0.35, 0.90))
    } else {
        // Match VR lockThreshold (~0.86-0.90) by default; reload-speed perks snap earlier (#3, #15, #41, #44).
        super::vr_perks::magwell_seat_frac(mc.f("seatAt", 0.86).max(0.84))
    }
}
/// A model-space point in the world, and back.
fn model_world(c: &Ctx, p: V3) -> V3 {
    add(c.b, qrot(neg(c.c), p))
}
fn world_model(c: &Ctx, p: V3) -> V3 {
    qrot(c.c, sub(p, c.b))
}
/// A TURNED WELL (wellTurn: the magazine turned `deg` about `axis` over the last `to` of its travel, as the magnet has
/// it -- rocked in): its turn at that depth out of the seat, in the world and in the gun's own frame.
fn well_turn(c: &Ctx, mc: &J, d: f64) -> (Q, Q) {
    let wt = mc.g("wellTurn");
    let id = [0.0, 0.0, 0.0, 1.0];
    if !wt.present() {
        return (id, id);
    }
    let a = wt.v3("axis").unwrap_or([-1.0, 0.0, 0.0]);
    let half = 0.5 * (wt.f("deg", 0.0) * (d / wt.f("to", 0.035)).clamp(0.0, 1.0)).to_radians();
    let about = |x: V3| {
        let l = len3(x);
        if l < 1e-9 {
            return id;
        }
        let s = half.sin() / l;
        [x[0] * s, x[1] * s, x[2] * s, half.cos()]
    };
    (about(in_basis(c, a)), about(a))
}
/// The magazine's pose at its depth on the well's line (turned there, `turn`), the pose it came in with eased away.
fn well_pose(wl: &Well, sx: V3, sq: Q, u: V3, turn: Q) -> (V3, Q) {
    let p = add(sx, scale(u, wl.d));
    let sq = qmul(turn, sq);
    let k = 1.0 - (wl.ease_t / WELL_EASE).min(1.0);
    if k <= 0.0 {
        return (p, sq);
    }
    let k = k * k;
    (add(p, qrot(sq, scale(wl.ease_p, k))), qmul(sq, qslerp([0.0, 0.0, 0.0, 1.0], wl.ease_q, k)))
}
/// The release pressed on a seated magazine: unlocked, it starts down its well with the follower's push (VR
/// UnlockMagazine); the entity stands in for the gun's own magazine once it is drawn.
fn well_unlock(s: &mut State, c: &Ctx, mc: &J, by_hand: bool) -> bool {
    let Some((sx, sq)) = seated_world(c, mc) else { return false };
    if !spawn_mag(s, &c.weapon, mc, sx, sq, None) {
        return false;
    }
    let (in_mag, chamber) = mag_out_ammo(s, c.cfg, &c.weapon);
    s.frame.mag.carried = Some(in_mag);
    s.frame.mag.dry = !chamber && in_mag <= 0;
    play_snd(&c.weapon, c.snd.s("magOut"));
    super::vr_perks::notify_mag_eject();
    lead_reset(s, "well");
    s.frame.mag.well = Some(Well { v: if by_hand { 0.0 } else { mc.g("well").f("push", 0.25) }, freed: true, ..Default::default() });
    let mg = &mut s.frame.mag;
    (mg.state, mg.hand, mg.armed, mg.in_well) = ("well", None, false, false);
    log!("[MagWell] unlocked from the seat ({in_mag} rounds in mag, {} in chamber)\n", i32::from(chamber));
    // B WITH THE FREE GRIP HELD: the magazine comes out into that hand, the hand at its base (the gesture; the frames
    // after the release had it fall out of the well before a grip held from before was seen)
    let free = c.free;
    let busy = (s.frame.slide.grabbed && s.frame.slide.hand == Some(free)) || s.hold.on[free] || s.item.name[free].is_some();
    let wc = mc.g("well");
    if !by_hand {
        if let (true, false, Some(hm), Some(u)) = (grip_of(free), busy, hand_model(free), well_axis_of(c, mc, None)) {
            let base_len = base_out(s, mc, sq, u);
            let base_pt = add(sx, scale(u, base_len));
            let hw = model_world(c, hm);
            let near = len3(sub(hw, base_pt));
            if near < wc.f("takeFar", 0.25) {
                let pts = base_points(s, mc, sx, sq, u, base_len, 0.04);
                let off = hand_to_base(c, free, base_pt, u, wc.f("baseGrip", 0.025), &pts);
                let proj = dot(sub(hw, sx), u);
                let lat = qrot(neg(sq), sub(sub(hw, sx), scale(u, proj)));
                if let Some(wl) = s.frame.mag.well.as_mut() {
                    (wl.held_by, wl.grab, wl.hand_off, wl.hand_off_at) =
                        (Some(free), Some(Grab { k: proj, lat }), off.or(Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0]))), super::belt::now());
                }
                play_snd(&c.weapon, c.snd.s("magGrab"));
                log!("[MagWell] B with the grip held: taken by the hand {:.0} mm from its base, the hand to it\n", 1000.0 * near);
            }
        }
    }
    true
}
/// The hand let go of the magazine part way down the well: it stays on the well's line at that depth, moving as the
/// hand had it moving; a carrier's or an item's magazine stays shown (the hand pinned where it let go) until the entity
/// standing in for it is drawn.
#[allow(clippy::too_many_arguments)]
fn well_from_hand(s: &mut State, c: &Ctx, x: &MagCtx, mc: &J, hh: usize, d: f64, pose: (V3, Q), pin: Option<(V3, Q)>, kept: bool) -> bool {
    let alt = picked_alt(s, mc);
    let (Some((sx, sq)), Some(u)) = (seated_world(c, mc), well_axis_of(c, mc, alt)) else { return false };
    let shown = s.hold.on[hh] || s.item.name[hh].is_some();
    if !spawn_mag(s, &c.weapon, mc, pose.0, pose.1, None) {
        return false;
    }
    let hv = s.frame.mag.hold.map_or([0.0; 3], |h| [h[7], h[8], h[9]]);
    let line = add(sx, scale(u, d));
    let sq = qmul(well_turn(c, mc, d).0, sq);
    // When the player releases grip loosely near the mouth (`!kept`), damp inward coasting speed so normal
    // approach velocity doesn't launch the magazine up into the lock automatically; a real slap via `palm_stop`
    // still drives it home crisply.
    let v0 = if kept { dot(hv, u).clamp(-2.0, 2.0) } else { dot(hv, u).clamp(-0.18, 2.0) };
    let mut wl = Well { d, v: v0, from_hand: shown.then_some(hh), pin: pin.filter(|_| shown), alt, ..Default::default() };
    // Measure actual current entity world pose (not 1-frame-stale hold_slot_tr) so already-aligned mags don't wobble.
    let e_now = mag_ent(s);
    let actual_pose = if !shown && !e_now.is_null() {
        m::<[f32; 4]>(&e_now, "GetWorldPosition", &[])
            .ok()
            .zip(m::<[f32; 4]>(&e_now, "GetWorldOrientation", &[]).ok())
            .map(|(p, q)| (f3(p), qn(f4(q))))
            .unwrap_or(pose)
    } else {
        pose
    };
    let ep_err = sub(actual_pose.0, line);
    if kept && !shown && len3(ep_err) < 0.008 {
        wl.ease_p = [0.0; 3];
        wl.ease_q = [0.0, 0.0, 0.0, 1.0];
        wl.ease_t = WELL_EASE;
    } else {
        wl.ease_p = qrot(neg(sq), ep_err);
        wl.ease_q = qn(qmul(neg(sq), actual_pose.1));
        wl.ease_t = 0.0;
    }
    if !shown {
        // The entity already is the magazine: synchronously transfer from hand slot -> weapon magwell slot on Frame N
        // with zero unparented gap and without unpinning/refading when `kept == true` (no cross-thread VRIK snap).
        wl.ready = WELL_SHOWN;
        hand_unride(s);
        if !e_now.is_null() {
            wl.riding = well_attach(&e_now, &c.slot_comp, mc);
            let (p_now, q_now) = well_pose(&wl, sx, sq, u, well_turn(c, mc, wl.d).0);
            if wl.riding && !well_local(&e_now, c, mc, p_now, q_now) {
                well_detach(&e_now, &mut wl);
            }
        }
        if !kept {
            mag_magnet(s, c, x, hh, 0.0, None, None);
            mag_fade(s, mc, false, hh, None);
        }
    } else if !kept {
        mag_fade(s, mc, false, hh, None);
    }
    lead_reset(s, "well");
    s.frame.mag.well = Some(wl);
    let mg = &mut s.frame.mag;
    (mg.state, mg.hand, mg.armed, mg.in_well) = ("well", None, false, false);
    if !kept {
        log!("[MagWell] let go {:.0} mm out of the seat ({:+.2} m/s)\n", 1000.0 * d, wl.v);
    }
    true
}
/// THE WELL TAKES IT IN FROM THE HAND (VR MagazineWell: a magazine in the mouth runs only along the well's axis and
/// leaves only by the mouth): the hand that brought it in keeps hold of it as of one taken in the well (well_frame) --
/// moved only along the axis, locked at the seat fraction, out by the mouth back into the hand, let go by the grip
/// opening or by a pull off the well past its `hold`, then left in the well where it is. Before, the hand's magazine was
/// the magnet's until it was seated, and a pull across the well took it out through the gun's side. The hand's place on
/// it is where the magnet had it on the line (`on_line`), so neither moves at the change.
#[allow(clippy::too_many_arguments)]
fn well_take_in(s: &mut State, c: &Ctx, x: &MagCtx, mc: &J, hh: usize, d: f64, pose: (V3, Q), on_line: (V3, Q)) -> bool {
    let alt = picked_alt(s, mc);
    let (Some(hm), Some((sx, sq)), Some(u)) = (x.hm, seated_world(c, mc), well_axis_of(c, mc, alt)) else { return false };
    if !well_from_hand(s, c, x, mc, hh, d, pose, Some(on_line), true) {
        return false;
    }
    let hw = model_world(c, hm);
    let proj = dot(sub(hw, sx), u);
    let lat = qrot(neg(sq), sub(sub(hw, sx), scale(u, proj)));
    if let Some(wl) = s.frame.mag.well.as_mut() {
        wl.held_by = Some(hh);
        wl.grab = Some(Grab { k: proj - d, lat });
        // The drawn hand stays pinned to the calibrated magwell wrist pose in the gun-holding hand's frame:
        // zero jump at entry, zero head-turn lag, and no free wrist twist while sliding in the well.
        wl.hand_off_at = 0.0;
        wl.hand_off = Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    }
    // the hand stays on it, its fingers in the stage's pose, through the change
    s.frame.mag.depth = Some(d);
    well_pin_in_holder(s, c, hh, on_line.0, on_line.1, 0.0);
    mag_fade(s, mc, true, hh, Some(d));
    log!("[MagWell] in the mouth {:.0} mm out of the seat: the well holds it, the hand runs it along the axis\n", 1000.0 * d);
    true
}
/// The gun let go of with its magazine part way down the well (gun_flight.rs; the reload waits while the gun is loose):
/// the magazine is made the child of the gun's magazine slot where it is, so it flies, spins and lands with the gun
/// with no frame's lag; the reload's next frame in the hand takes it off again.
pub(super) fn well_ride(s: &mut State, slot_comp: &Handle, mc: &J) {
    let Some(wl) = s.frame.mag.well.as_mut() else { return };
    wl.flew = true;
    let wl = *wl;
    if wl.riding || wl.ready < WELL_SHOWN || slot_comp.is_null() {
        return;
    }
    let e = mag_ent(s);
    if e.is_null() {
        return;
    }
    let slot = mc.s("slot").unwrap_or("vrp_mag_slot");
    let ok = native::<bool>("VRAttachToSlot", &[Value::Handle(&e), Value::Handle(slot_comp), Value::U64(CName::hashed(slot).0)]) == Some(true);
    if let Some(w) = s.frame.mag.well.as_mut() {
        w.riding = ok;
    }
    log!("[MagWell] the gun let go of: the magazine rides in its well {:.0} mm out ({})\n", 1000.0 * wl.d, if ok { "attached" } else { "attach refused" });
}
/// The well lost (no seat, no gun's orientation): the magazine and any carrier's look gone.
fn well_lost(s: &mut State) {
    if let Some(h) = s.frame.mag.well.take().and_then(|w| w.from_hand) {
        hold_hide(s, Some(h));
        item_drop(s, h, hand_slot(h));
    }
    despawn_mag(s);
    let mg = &mut s.frame.mag;
    (mg.state, mg.hand, mg.armed, mg.carried) = ("gone", None, false, None);
}
/// One frame of the magazine in its well, unlocked (VR MagazineWell.Update for a linear well).
fn well_frame(s: &mut State, c: &Ctx, x: &MagCtx, mc: &J, grip_take: bool, btn: bool) {
    let free = c.free;
    let alt = s.frame.mag.well.and_then(|w| w.alt);
    let (Some(mut wl), Some((sx, sq)), Some(u)) = (s.frame.mag.well, seated_world(c, mc), well_axis_of(c, mc, alt)) else {
        well_lost(s);
        return;
    };
    let wc = mc.g("well");
    let dt = c.dt.clamp(1e-3, 0.05);
    let run = mc.f("insertRun", 0.115);
    let thr = (1.0 - seat_frac(s, mc)) * run;
    // THE ENTITY DRAWN FIRST: until it is, the old look stays -- the gun's own magazine (physics held at the seat), or the
    // carrier on the hand pinned where it let go; then the old look goes in the frame the entity is drawn in its place
    let e = mag_ent(s);
    if !e.is_null() {
        if s.frame.mag.skin_want.is_some() {
            apply_skin(s);
        }
        sync_mag_empty(&e, held_mag_empty(s));
    }
    if wl.flew {
        // the gun in the hand again: its motion read afresh (the flight's is not the hand's)
        (wl.flew, wl.gp, wl.gpm, wl.n, wl.hp) = (false, None, None, 0, None);
        log!("[MagWell] the gun in the hand again, the magazine {:.0} mm out in its well\n", 1000.0 * wl.d);
    }
    if wl.ready < WELL_SHOWN {
        if let (Some(hs), true) = (wl.held_by, s.frame.mag.palm.ent_id.is_some()) {
            if let Some((_, _, l, k)) = hand_target_companion(s, c, mc, hs) {
                palm_tick(s, c, mc, hs, l, k);
            }
        }
        if let Some(h) = wl.from_hand {
            if let Some((tp, tq)) = well_wrist_target(s, c, mc, x.w, u, wl.d, wl.alt, h) {
                well_pin_in_holder(s, c, h, tp, tq, 0.0);
            } else if let Some((pp, pq)) = wl.pin {
                mag_magnet(s, c, x, h, 1.0, Some(pp), Some(pq));
            }
        }
        if let (None, Some(h)) = (wl.from_hand, wl.held_by) {
            // ease smoothly onto the calibrated magwell hold from frame 0 while the spawned magazine entity comes in
            cvr_rig::vrik::physhands::body::suppress_hand_collision(h, 150);
            s.frame.mag.depth = Some(wl.d);
            if let Some((tp, tq)) = well_wrist_target(s, c, mc, x.w, u, wl.d, wl.alt, h) {
                well_pin_in_holder(s, c, h, tp, tq, wl.hand_off_at);
            } else {
                mag_magnet(s, c, x, h, 1.0, None, None);
            }
            mag_fade(s, mc, true, h, Some(wl.d));
        }
        if e.is_null() {
            wl.wait += 1;
            s.frame.mag.well = Some(wl);
            if wl.wait > 120 {
                log!("[MagWell] the magazine's entity never came: put back\n");
                match wl.from_hand {
                    Some(h) => {
                        mag_magnet(s, c, x, h, 0.0, None, None);
                        well_lost(s);
                    }
                    None => {
                        s.frame.mag.well = None;
                        seat_mag(s, c, x, None);
                    }
                }
            }
            return;
        }
        // Attach to `vrp_mag_slot` immediately once entity exists so it moves with the gun with 0 world-space lag,
        // and keep `gun_mag`-overlapping spawns at d=0.0 until `gun_mag(false)` fires (eliminates Stage 3A double-mag!).
        if !wl.riding {
            wl.riding = well_attach(&e, &c.slot_comp, mc);
        }
        let draw_d = if wl.from_hand.is_none() { 0.0 } else { wl.d };
        let mut draw_wl = wl;
        draw_wl.d = draw_d;
        let (p, q) = well_pose(&draw_wl, sx, sq, u, well_turn(c, mc, draw_d).0);
        if wl.riding && !well_local(&e, c, mc, p, q) {
            well_detach(&e, &mut wl);
        }
        if !wl.riding {
            let (gd, _) = fresh_delta(c.b);
            let (gp, _) = lead_world(s, "well", add(p, gd));
            place_ent(&e, gp, q);
        }
        wl.ready += 1;
        if wl.ready < WELL_SHOWN {
            if wl.from_hand.is_none() && wl.ready == 1 {
                gun_mag(mc, false);
            }
            s.frame.mag.well = Some(wl);
            return;
        }
        match wl.from_hand {
            Some(h) => {
                hold_hide(s, Some(h));
                item_drop(s, h, hand_slot(h));
                if wl.held_by != Some(h) {
                    mag_magnet(s, c, x, h, 0.0, None, None);
                }
            }
            None => {
                gun_mag(mc, false);
            }
        }
        wl.gp = None;
    }
    // Crisp seat-in glide once locked at `d <= thr`: visibly slides the magazine flush to `d = 0.0` while
    // attached to `vrp_mag_slot` before calling `seat_mag`, eliminating any visual lock jump.
    if let Some((start_d, elapsed, lock_held)) = wl.lock_t {
        let next_t = elapsed + dt;
        let lock_dur = (start_d / (0.90 * super::vr_perks::magwell_lock_speed_mult())).clamp(0.025, 0.085);
        let u_g = (next_t / lock_dur).clamp(0.0, 1.0);
        let d_g = start_d * (1.0 - smooth01(u_g));
        wl.d = d_g;
        wl.lock_t = Some((start_d, next_t, lock_held));
        if let Some(hs) = lock_held {
            cvr_rig::vrik::physhands::body::suppress_hand_collision(hs, 120);
            s.frame.mag.depth = Some(d_g);
            if let Some((tp, tq)) = well_wrist_target(s, c, mc, x.w, u, d_g, wl.alt, hs) {
                well_pin_in_holder(s, c, hs, tp, tq, 0.0);
            }
            mag_fade(s, mc, true, hs, Some(d_g));
            if s.frame.mag.palm.ent_id.is_some() {
                if let Some((_, _, l, k)) = hand_target_companion(s, c, mc, hs) {
                    palm_tick(s, c, mc, hs, l, k);
                }
            }
        }
        let (p, q) = well_pose(&wl, sx, sq, u, well_turn(c, mc, wl.d).0);
        if wl.riding && !e.is_null() && !well_local(&e, c, mc, p, q) {
            well_detach(&e, &mut wl);
        }
        if !e.is_null() && !wl.riding {
            let (gd, _) = fresh_delta(c.b);
            let (gp, _) = lead_world(s, "well", add(p, gd));
            place_ent(&e, gp, q);
        }
        if u_g >= 1.0 {
            s.frame.mag.well = None;
            log!("[MagWell] locked{}\n", if lock_held.is_some() { " by the hand" } else { "" });
            seat_mag(s, c, x, lock_held);
            return;
        }
        s.frame.mag.depth = Some(d_g);
        s.frame.mag.well = Some(wl);
        return;
    }
    // ON THE GUN (VR well keeps its magazine in the gun's own frame): the gun's magazine slot's child, its place along
    // the well set in that slot's frame each frame, so it moves with the gun as the engine draws it. Placed in the world
    // from the gun's last read pose it fell a couple of centimetres behind on a step or a turn of the hand.
    if !wl.riding && !e.is_null() {
        wl.riding = well_attach(&e, &c.slot_comp, mc);
        if !wl.riding {
            log!("[MagWell] the magazine could not be made the gun's slot's child: placed in the world\n");
        }
    }
    // THE GUN'S MOTION at the seat (UpdateGunVelocityEstimate: differenced, two frames' acceleration averaged) in the
    // player's frame: the hands' motion is felt, not the walk's or the turn's (the game's locomotion starts and stops at
    // once); a jump (a teleport, a camera cut) starts it over. The world's velocity is the one a magazine falling out
    // leaves with.
    if let Some(gp) = wl.gp {
        let step = sub(sx, gp);
        wl.gv = if len3(step) > 0.5 { [0.0; 3] } else { scale(step, 1.0 / dt) };
    }
    wl.gp = Some(sx);
    let sxm = world_model(c, sx);
    if let Some(gp) = wl.gpm {
        let step = sub(sxm, gp);
        if len3(step) > 0.5 {
            wl.n = 0;
        } else {
            let v = scale(step, 1.0 / dt);
            if wl.n >= 1 {
                let a = scale(sub(v, wl.gvm), 1.0 / dt);
                wl.ga = if wl.n >= 2 { scale(add(a, wl.ga_raw), 0.5) } else { [0.0; 3] };
                wl.ga_raw = a;
            }
            wl.gvm = v;
            wl.n += 1;
        }
    }
    wl.gpm = Some(sxm);
    // the tracking's jitter differenced twice is several m/s^2: below `shake` the gun's acceleration is not felt
    let mut inert = qrot(neg(c.c), scale(wl.ga, -1.0));
    let il = len3(inert);
    let shake = wc.f("shake", 4.0);
    inert = if il > shake { scale(inert, (il - shake) / il) } else { [0.0; 3] };
    let g = [0.0, 0.0, -mc.f("gravity", 9.81)];
    let a_rel = add(g, inert);
    let drive = dot(a_rel, u);
    let normal = len3(sub(a_rel, scale(u, drive)));
    let mut resist = wc.f("mu", 0.4) * normal;
    if !btn && !wl.freed && wl.d < thr + wc.f("catchZone", 0.03) {
        resist += wc.f("catch", 14.0);
    }
    let mut v = wl.v + drive * dt;
    let dv = resist * dt;
    v = if v.abs() <= dv { 0.0 } else { v - dv * v.signum() };
    // THE FREE HAND: its grip at the magazine's base takes hold of it there -- held, the magazine runs along the well
    // with the hand's motion along it (VR UpdateMagazineTransform with a holding hand) and the hand stays on it
    // where it took it; open, pushed up into the base faster than the magazine moves, it drives it in at the hand's
    // speed (the palm's slap)
    let mut held_d: Option<f64> = None;
    let mut palm_cap: Option<f64> = None;
    // the magazine's own base, out along the well from its origin
    let base_len = base_out(s, mc, sq, u);
    if let Some(hm) = x.hm {
        let hw = model_world(c, hm);
        let hv = wl.hp.map(|p| scale(sub(hw, p), 1.0 / dt));
        wl.hp = Some(hw);
        let base = add(sx, scale(u, wl.d + base_len));
        let rel = sub(hw, base);
        let along = dot(rel, u);
        let perp = len3(sub(rel, scale(u, along)));
        // the grip anywhere along the magazine, from its top at the seat's line to its base, takes hold of it
        let top = add(sx, scale(u, wl.d));
        let span = base_len.max(1e-3);
        let on = dot(sub(hw, top), u).clamp(0.0, span);
        let near_mag = len3(sub(hw, add(top, scale(u, on))));
        // the grip closed with the release (B) or held as the magazine comes out reaches it from farther: the hand goes to
        // its base (the screenshot of 2026-12-01: B with the left grip held left the hand 20 cm off the magazine)
        let base_pt = add(sx, scale(u, wl.d + base_len));
        // the grip held through the release is the gesture itself: a grip closed earlier elsewhere (grip_lock) does not
        // refuse it; a hand that holds the slide or a thing does not take it
        let busy = (s.frame.slide.grabbed && s.frame.slide.hand == Some(free)) || s.hold.on[free] || s.item.name[free].is_some();
        let just_out = wl.ease_t < wc.f("takeWindow", 0.6) && !busy;
        let near_base = len3(sub(hw, base_pt));
        // Only snatch from far on a fresh grip edge (catching the falling mag) or in the initial 0.15s of B+grip held;
        // once hanging in the well, holding grip (e.g. pointing index finger) collides via palm_stop instead of snatching.
        let far_take = just_out && (grip_take || (wl.ease_t < 0.15 && grip_of(free))) && near_base < wc.f("takeFar", 0.25);
        if grip_of(free) && wl.held_by.is_none() && wl.ease_t < 1.0 {
            cvr_host::vlog!("[MagWell] grip held by the well: base {:.0} mm off, {:.2} s out, busy {}, take {}\n", 1000.0 * near_base, wl.ease_t, busy, far_take);
        }
        if wl.held_by.is_none() && ((grip_take && near_mag < wc.f("take", 0.085)) || far_take) {
            (wl.held_by, wl.grab) = (Some(free), None);
            // the drawn hand goes onto the magazine where it holds one, and keeps that offset from its controller from
            // here (VR grab: the hand on the grab point, the controller's offset kept); it stayed at the controller,
            // up to the take's reach away from the magazine it held
            let pts = base_points(s, mc, add(sx, scale(u, wl.d)), sq, u, base_len, 0.04);
            wl.hand_off = hand_to_base(c, free, base_pt, u, wc.f("baseGrip", 0.025), &pts).or(Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0])));
            wl.hand_off_at = super::belt::now();
            play_snd(&c.weapon, c.snd.s("magGrab"));
            log!("[MagWell] taken hold of by the hand {:.0} mm out of the seat\n", 1000.0 * wl.d);
        }
        if wl.held_by == Some(free) {
            let proj = dot(sub(hw, sx), u);
            // across the well, as a way in the seat's frame: the hand holds the magazine by its base, a hand's breadth
            // off the axis, and led round it or across it its distance from the axis hardly changed
            let lat = qrot(neg(sq), sub(sub(hw, sx), scale(u, proj)));
            wl.lat_off = wl.grab.map_or(0.0, |gb| len3(sub(lat, gb.lat)));
            if wl.grab.is_none() {
                wl.grab = Some(Grab { k: proj - wl.d, lat });
            }
            let hold_lat = if s.frame.mag.palm.ent_id.is_some() && s.frame.mag.palm.companion_is_fresh {
                wc.f("hold", 0.15).max(0.22)
            } else {
                wc.f("hold", 0.15)
            };
            match wl.grab {
                Some(gb) if grip_of(free) && len3(sub(lat, gb.lat)) < hold_lat => {
                    let to = (proj - gb.k).max(0.0);
                    v = ((to - wl.d) / dt).clamp(-4.0, 4.0);
                    held_d = Some(to);
                }
                _ => {
                    // let go of (or pulled off it sideways): damp inward coasting speed so releasing at the
                    // mouth of the well never launches the magazine straight into the lock!
                    v = v.max(-0.18);
                    (wl.held_by, wl.grab) = (None, None);
                    s.frame.mag.grip_lock = true;
                    if wl.hand_off.take().is_some() {
                        well_unpin(s, free);
                    }
                    mag_magnet(s, c, x, free, 0.0, None, None);
                    mag_fade(s, mc, false, free, None);
                    palm_despawn(s);
                    log!("[MagWell] let go of by the hand {:.0} mm out ({:+.2} m/s)\n", 1000.0 * wl.d, v);
                }
            }
        } else {
            // The hand at the base (open palm OR curled/pointing fingers with grip held): the magazine goes no lower
            // than the drawn hand spheres have it -- pushed in gently by a finger or slapped in with the palm.
            let foot = base_foot(s, mc, sq, u);
            // A/B (dev `magwell oldpush on`): the base where the config had it
            let push_base = if OLD_PUSH.load(std::sync::atomic::Ordering::Relaxed) { wc.f("base", run) } else { base_len };
            let stop = palm_stop(free, sx, u, wl.d + base_len, wc.f("baseWidth", 0.012), &foot, wl.d + push_base);
            let at_base = stop.is_some();
            let _ = (perp, along);
            if let Some(st) = stop {
                palm_cap = Some(st - base_len);
                let push = hv.map_or(0.0, |hv| -dot(sub(hv, wl.gv), u));
                if push > wc.f("slap", 0.4) && -v < push {
                    v = -push;
                    if !wl.palm {
                        log!("[MagWell] the palm drives it in at {push:.2} m/s\n");
                    }
                }
            }
            wl.palm = at_base;
        }
    }
    // a cover over the well (the hatch, open while the magazine is out) not yet open: it goes in, not out
    let cover_shut = c.cfg.g("hatch").present() && s.frame.hatch.p < 0.9;
    if cover_shut {
        v = v.min(0.0);
        held_d = held_d.map(|hd| hd.min(wl.d));
    }
    let mut d = held_d.unwrap_or(wl.d + v * dt);
    if let Some(cap) = palm_cap.filter(|cap| d > *cap) {
        v = ((cap - wl.d) / dt).clamp(-4.0, 0.0);
        d = cap;
    }
    if d <= 0.0 {
        d = 0.0;
        v = v.max(0.0);
    }
    (wl.d, wl.v) = (d, v);
    wl.ease_t += dt;
    // a hand holding it where the release let it go does not lock it again: only one pushing it in does (or out and
    // back past the catch)
    // a held one is freed of the catch only by going out past it (then a push in locks it), not by the hand's jitter at
    // the seat
    let pushed = wl.held_by.is_none() && v <= 0.0;
    // one released waits at the seat for its cover to open: not caught again meanwhile
    if !(cover_shut && wl.freed) && (d > thr + wc.f("catchZone", 0.03) || palm_cap.is_some() || (wl.freed && pushed && d > 0.0)) {
        wl.freed = false;
    }
    // Pin the free hand to the calibrated pose at depth `d` in the gun-holding hand's controller frame:
    // palm and fingers match `poseStages` flush against the magazine (no palm gap) and wrist twist is locked out.
    if let (Some(hs), Some(_)) = (wl.held_by, wl.grab) {
        cvr_rig::vrik::physhands::body::suppress_hand_collision(hs, 120);
        s.frame.mag.depth = Some(d);
        if let Some((tp, tq)) = well_wrist_target(s, c, mc, x.w, u, d, wl.alt, hs) {
            well_pin_in_holder(s, c, hs, tp, tq, wl.hand_off_at);
        } else if let Some(off) = wl.hand_off {
            // Fallback for weapons without calibrated poseStages: anchor the offset in the holder's frame without wrist twist.
            if let (Some(rp), Some(rq)) = (hand_model(hs), native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(hs as i32)]).map(f4).map(qn)) {
                let tp = add(rp, qrot(rq, off.0));
                let tq = qn(qmul(rq, off.1));
                well_pin_in_holder(s, c, hs, tp, tq, wl.hand_off_at);
            }
        }
        mag_fade(s, mc, true, hs, Some(d));
        if s.frame.mag.palm.ent_id.is_some() {
            if let Some((_, _, l, k)) = hand_target_companion(s, c, mc, hs) {
                palm_tick(s, c, mc, hs, l, k);
            }
        }
    }
    // LOCKED at the seat fraction once the release is let go (LockMagazine): glide crisply over ~45 ms to d=0
    // before committing `seat_mag` so the magazine seats flush without a 16 mm visual snap.
    if !btn && !wl.freed && d <= thr && (wl.held_by.is_some() || wl.palm || d <= thr * 0.65) {
        if d > 0.002 {
            wl.lock_t = Some((d, 0.0, wl.held_by));
            let (p, q) = well_pose(&wl, sx, sq, u, well_turn(c, mc, wl.d).0);
            if wl.riding && !e.is_null() && !well_local(&e, c, mc, p, q) {
                well_detach(&e, &mut wl);
            }
            if !e.is_null() && !wl.riding {
                let (gd, _) = fresh_delta(c.b);
                let (gp, _) = lead_world(s, "well", add(p, gd));
                place_ent(&e, gp, q);
            }
            s.frame.mag.depth = Some(d);
            s.frame.mag.well = Some(wl);
            return;
        }
        s.frame.mag.well = None;
        log!("[MagWell] locked{}\n", if wl.held_by.is_some() { " by the hand" } else { "" });
        seat_mag(s, c, x, wl.held_by);
        return;
    }
    // OUT OF THE MOUTH in the hand: keep the wrist pinned on Frame N and attach the mag to the hand slot
    // immediately so Frame N+1 decays `ins_w` 1.0 -> 0.0 smoothly with ZERO 1-frame snap to raw controller!
    if let (true, Some(hs)) = (d >= run + wc.f("exit", 0.005), wl.held_by) {
        let exit_pose = well_pose(&wl, sx, sq, u, well_turn(c, mc, d).0);
        let tp_exit = well_wrist_target(s, c, mc, x.w, u, d, wl.alt, hs);
        well_detach(&e, &mut wl);
        s.frame.mag.well = None;
        if s.frame.mag.palm.ent_id.is_some() && s.frame.mag.palm.companion_is_fresh {
            // Stage 3 -> Stage 4 zero-teleport handoff:
            // OLD mag (`ent_id`) just cleared the well mouth in `slot_in` (RIGHT/inner palm),
            // FRESH mag (`palm.ent_id`) is ALREADY riding in `slot_out` (LEFT/outer palm).
            // Swap handles so `ent_id` becomes FRESH (`active_in_outer = true`, stays at exact `slot_out`)
            // and `palm.ent_id` becomes OLD (`companion_is_fresh = false`, stays at exact `slot_in`)!
            let now = super::belt::now();
            let old_id = s.frame.mag.ent_id.take();
            let old_carried = s.frame.mag.carried.take();
            let old_rounds = old_carried.unwrap_or(0);
            let fresh_id = s.frame.mag.palm.ent_id.take();
            let fresh_ride = s.frame.mag.palm.ride.take();
            let fresh_carried = s.frame.mag.palm.carried.take();
            let fresh_last_local = s.frame.mag.palm.last_local;
            s.frame.mag.ent_id = fresh_id;
            s.frame.mag.hand_ride = fresh_ride.or_else(|| fresh_last_local.map(|(p, q)| (hs, p, q, now)));
            s.frame.mag.carried = fresh_carried;
            s.frame.mag.palm = super::reload_frame::PalmMag {
                ent_id: old_id,
                ride: None,
                spawn_pose: None,
                logged: true,
                carried: Some(old_rounds),
                rounds: old_rounds,
                skin_want: None,
                last_local: None,
                last_world: Some(exit_pose),
                well_gate_depth: None,
                tuck: 1.0,
                dock_w: 0.0,
                companion_is_fresh: false,
                active_in_outer: true,
                inner_splay: 0.0,
                pull_exit_at: Some(now),
            };
            s.frame.mag.route = Some("entity".into());
            s.frame.mag.hold = None;
            lead_reset(s, "hand");
            lead_reset(s, "palm");
            let mg = &mut s.frame.mag;
            (mg.state, mg.hand, mg.armed, mg.in_well, mg.guide_out) = ("hand", Some(hs), true, false, false);
            (mg.ins_w, mg.depth) = (Some(0.0), Some(1.0));
            // Smoothly ease the wrist off the well mouth over 100 ms instead of instant 1-frame snap,
            // and attach the detached old mag onto the hand slot immediately while the wrist is still aligned.
            if let Some((tp, tq)) = tp_exit {
                (s.frame.mag.magnet, s.frame.mag.mag_side) = (0, None);
                start_unpin_ease(s, c, hs, tp, tq, 0.10);
            } else {
                well_unpin(s, hs);
            }
            if let Some((_, _, l_in, k_in)) = hand_target_companion(s, c, mc, hs) {
                palm_tick(s, c, mc, hs, l_in, k_in);
            }
            native::<()>("VRHapticEvent", &[Value::Int32(1), Value::Int32(if hs == 0 { 1 } else { 2 })]);
            log!("[MagPalm] pulled old mag ({old_rounds} rds) out of well -> V-cradle (fresh=LEFT, old=RIGHT)\n");
            return;
        }
        s.frame.mag.route = Some("entity".into());
        s.frame.mag.hold = None;
        lead_reset(s, "hand");
        let mg = &mut s.frame.mag;
        (mg.state, mg.hand, mg.armed, mg.in_well, mg.guide_out) = ("hand", Some(hs), true, false, false);
        (mg.ins_w, mg.depth) = (Some(1.0), Some(d));
        if let Some((tp, tq)) = tp_exit {
            mag_magnet(s, c, x, hs, 1.0, Some(tp), Some(tq));
        } else {
            mag_magnet(s, c, x, hs, 1.0, None, None);
        }
        if let Some((_, _, l, k)) = hand_target(s, c, mc, hs) {
            hand_ride(s, c, &e, hs, l, k);
        }
        log!("[MagWell] pulled out of the well by the hand\n");
        return;
    }
    // PAST THE MOUTH: it falls free with what it had (the gun's own motion with it)
    if d >= run + wc.f("exit", 0.005) && v > 0.0 {
        let (p, q) = well_pose(&wl, sx, sq, u, well_turn(c, mc, wl.d).0);
        well_detach(&e, &mut wl);
        s.frame.mag.well = None;
        drop_release(s, c, mc, p, q, add(wl.gv, scale(u, v)), [0.0; 3], None);
        let mg = &mut s.frame.mag;
        mg.drop_rounds = mg.carried.take();
        (mg.state, mg.hand, mg.carried) = ("gone", None, None);
        mg.depth = Some(0.0);
        log!("[MagWell] out of the well at {v:.2} m/s\n");
        return;
    }
    let (p, q) = well_pose(&wl, sx, sq, u, well_turn(c, mc, wl.d).0);
    if wl.riding && !e.is_null() && !well_local(&e, c, mc, p, q) {
        // its place on the gun not set: off the gun before it is placed in the world (a world pose written into a
        // slot's child is read as its place in the slot -- it was drawn far off)
        well_detach(&e, &mut wl);
    }
    if !e.is_null() && !wl.riding {
        let (gd, _) = fresh_delta(c.b);
        let (gp, _) = lead_world(s, "well", add(p, gd));
        place_ent(&e, gp, q);
    }
    s.frame.mag.depth = Some(d);
    s.frame.mag.well = Some(wl);
}
/// The drawn hand eased onto a magazine taken in the well over this long, s.
const WELL_HAND_EASE: f64 = 0.1;
/// Half a palm's thickness, m: the palm's middle this far off the magazine's side.
const PALM_HALF: f64 = 0.014;
/// The magazine's shape in its own frame: the drawn entity's meshes, else the config's mesh at local `[0, 0, 0]`
/// (since `seated_pose` and `hand_target_raw` already place the entity root at `+originOffset`!).
fn mag_shape(s: &State, mc: &J) -> Option<cvr_physhands::part_shape::Compound> {
    let e = mag_ent(s);
    let origin = [0.0; 3];
    if held_mag_empty(s) {
        return mc.s("mesh").and_then(|m| super::loose_hands::mesh_shape(m, origin)).or_else(|| if e.is_null() { None } else { super::loose_hands::exact_shape(&e) });
    }
    let from_ent = if e.is_null() { None } else { super::loose_hands::exact_shape(&e) };
    from_ent.or_else(|| super::loose_hands::mesh_shape(mc.s("mesh")?, origin))
}
/// The magazine's points in its own frame (its shape's corners).
fn mag_points(shape: &cvr_physhands::part_shape::Compound) -> Vec<V3> {
    let mut out = Vec::new();
    for (part, at, q) in &shape.parts {
        for v in &part.verts {
            let w = cvr_physhands::part_shape::qrot(*q, *v);
            out.push([f64::from(w[0] + at[0]), f64::from(w[1] + at[1]), f64::from(w[2] + at[2])]);
        }
    }
    out
}
/// The last magazine's base: its mesh (or entity), the well's axis in its frame, and how far out along it its base is.
static BASE_OUT: std::sync::Mutex<Option<(String, V3, f64, Vec<V3>)>> = std::sync::Mutex::new(None);
/// The magazine's points this near its base make its footprint there, m.
const FOOT_NEAR: f64 = 0.03;
/// HOW FAR OUT ALONG THE WELL THE MAGAZINE'S BASE IS from its origin (its place in the well), m: the farthest of its own
/// mesh's shape along the axis `u` (the world), the magazine turned `sq`. The config's `base` (else insertRun, the
/// travel the animation gives it) stood for it, and it is no length of the magazine: on the Unity the base the hand
/// went to and the base a finger pushed back in were centimetres inside the magazine drawn. That one where the mesh is
/// not known.
fn base_out(s: &State, mc: &J, sq: Q, u: V3) -> f64 {
    let fallback = mc.g("well").f("base", mc.f("insertRun", 0.115));
    let ul = qrot(neg(sq), u);
    let key = mc.s("mesh").map(str::to_string).unwrap_or_else(|| format!("ent {:?}", s.frame.mag.ent_id));
    let mut g = BASE_OUT.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((k, a, v, _)) = g.as_ref() {
        if *k == key && dot(*a, ul) > 0.9999 {
            return *v;
        }
    }
    let Some(shape) = mag_shape(s, mc) else { return fallback };
    let pts = mag_points(&shape);
    let Some(out) = pts.iter().map(|p| dot(*p, ul)).reduce(f64::max) else { return fallback };
    // its footprint at the base: the points near it, across the axis (the magazine's own frame)
    let foot: Vec<V3> = pts.iter().filter(|p| dot(**p, ul) >= out - FOOT_NEAR).map(|p| sub(*p, scale(ul, dot(*p, ul)))).collect();
    let ext = |d: V3| foot.iter().map(|p| dot(*p, d)).fold(0.0f64, f64::max);
    log!(
        "[MagWell] the magazine's base {:.0} mm out along its well (its mesh; the config's {:.0} mm), its footprint there {:.0} x {:.0} mm\n",
        1000.0 * out,
        1000.0 * fallback,
        1000.0 * (ext([1.0, 0.0, 0.0]) + ext([-1.0, 0.0, 0.0])),
        1000.0 * (ext([0.0, 1.0, 0.0]) + ext([0.0, -1.0, 0.0])),
    );
    *g = Some((key, ul, out, foot));
    out
}
/// The magazine's footprint at its base (base_out's): its points there across the well's axis, in the world (the
/// magazine turned `sq`); none where its mesh is not known.
fn base_foot(s: &State, mc: &J, sq: Q, u: V3) -> Vec<V3> {
    base_out(s, mc, sq, u);
    let g = BASE_OUT.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().map_or_else(Vec::new, |(_, _, _, foot)| foot.iter().map(|p| qrot(sq, *p)).collect())
}
/// How far a point `lat` off the well's axis (its part across it) is outside the magazine's footprint (`foot`, across
/// the axis): its distance from the axis less the magazine's own extent that way. With no footprint known, a disc `w`
/// wide.
fn outside_foot(lat: V3, foot: &[V3], w: f64) -> f64 {
    let l = len3(lat);
    if foot.is_empty() {
        return (l - w).max(0.0);
    }
    if l < 1e-6 {
        return 0.0;
    }
    let d = scale(lat, 1.0 / l);
    (l - foot.iter().map(|p| dot(*p, d)).fold(0.0f64, f64::max)).max(0.0)
}
/// The magazine's points near its base (within `near` of it along `u`), in the world, the magazine at `origin` turned
/// `sq`.
fn base_points(s: &State, mc: &J, origin: V3, sq: Q, u: V3, base: f64, near: f64) -> Vec<V3> {
    let Some(shape) = mag_shape(s, mc) else { return Vec::new() };
    mag_points(&shape)
        .into_iter()
        .map(|p| add(origin, qrot(sq, p)))
        .filter(|w| dot(sub(*w, origin), u) >= base - near)
        .collect()
}
/// Where the holding hand's controller would be for the middle of its palm to be on the magazine `up` above its base
/// (`base_w`, the world; the well's axis `u`, out), on the hand's own side of the magazine and a palm's depth off its
/// axis: as an offset in the controller's frame (its turn its own).
fn hand_to_base(c: &Ctx, side: usize, base_w: V3, u: V3, up: f64, pts: &[V3]) -> Option<(V3, Q)> {
    let raw = hand_model(side)?;
    let rq = qn(f4(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)])?));
    let palm_now = add(raw, qrot(rq, super::reload_frame::palm_of(side)));
    let at = world_model(c, sub(base_w, scale(u, up)));
    let um = sub(world_model(c, add(base_w, u)), world_model(c, base_w));
    // off the axis toward where the palm is now
    let rel = sub(palm_now, at);
    let across = sub(rel, scale(um, dot(rel, um)));
    let l = len3(across);
    let side_dir = if l > 1e-4 { scale(across, 1.0 / l) } else { [0.0; 3] };
    // on the magazine's own side there (its points near the base), not a set distance off its axis: a palm 3 cm off the
    // axis was in a magazine deeper than that
    let ext = pts.iter().map(|p| dot(sub(world_model(c, *p), at), side_dir)).fold(0.0f64, f64::max);
    let palm_to = add(at, scale(side_dir, if pts.is_empty() { 0.03 } else { ext + PALM_HALF }));
    let d = sub(palm_to, palm_now);
    (len3(d) < 0.4).then(|| (qrot(neg(rq), d), [0.0, 0.0, 0.0, 1.0]))
}
/// THE OPEN HAND UNDER THE WELL: the farthest along the well (from the seat `sx`, along `u`) the magazine's base -- a
/// disc `w` wide, `base_now` out now -- can go before it meets the hand as drawn (its palm and fingers, cvr-physhands
/// hand_contact's balls; the forearm left out). Only what is at the base or a little past it: the fingers round the
/// grip above it hold nothing up. The controller's own point stood for the hand before, centimetres off its palm.
fn palm_stop(side: usize, sx: V3, u: V3, base_now: f64, w: f64, foot: &[V3], push_base: f64) -> Option<f64> {
    let (best, deepest) = hand_at_base(side, sx, u, base_now, w, foot, push_base)?;
    if let (true, Some((d, part))) = (cvr_host::log::verbose(), deepest) {
        cvr_host::vlog!(
            "[MagWell] the open hand at the base: {} {:.1} mm into the magazine past its base ({:.0} mm out), pushed {}\n",
            PART_NAMES[usize::from(part.min(7))],
            1000.0 * d,
            1000.0 * base_now,
            best.is_some()
        );
    }
    best
}
const PART_NAMES: [&str; 8] = ["index", "middle", "ring", "little", "thumb", "palm", "forearm", "?"];
/// The open hand at the magazine's base (`base_now` out along `u` from the seat `sx`, its footprint `foot`): the
/// farthest the base can go before it meets the hand (palm_stop), and the hand's part deepest in the magazine past its
/// base (how far, which part).
fn hand_at_base(side: usize, sx: V3, u: V3, base_now: f64, w: f64, foot: &[V3], push_base: f64) -> Option<(Option<f64>, Option<(f64, u8)>)> {
    let h = cvr_rig::vrik::hand_shape::drawn(side)?;
    let balls = cvr_physhands::hand_contact::spheres(side, &h.bones, cvr_rig::vrik::hand_shape::skin(side));
    let old = OLD_PUSH.load(std::sync::atomic::Ordering::Relaxed);
    let deep = if old { 0.01 } else { PUSH_DEEP };
    let mut best: Option<f64> = None;
    let mut deepest: Option<(f64, u8)> = None;
    for b in &balls {
        if b.part % 8 == 6 {
            continue;
        }
        let rel = sub(b.c, sx);
        let along = dot(rel, u);
        // the magazine's own footprint (its mesh), not a disc 12 mm wide: a fingertip at its side went by it
        let lat = sub(rel, scale(u, along));
        let off = outside_foot(lat, foot, w);
        if off < b.r {
            let top = along - (b.r * b.r - off * off).sqrt();
            if top < base_now && along > 0.0 {
                let inside = base_now - top;
                if deepest.is_none_or(|(d, _)| inside > d) {
                    deepest = Some((inside, b.part % 8));
                }
            }
        }
        // the push: the magazine's footprint (as before, A/B: a disc `w` wide at the config's base)
        let off = if old { (len3(lat) - w).max(0.0) } else { off };
        if off >= b.r {
            continue;
        }
        let top = along - (b.r * b.r - off * off).sqrt() + (base_now - push_base);
        // a part already in it up to PUSH_DEEP still pushes it (a quick push goes that far in one frame; only 1 cm was
        // taken, and a finger past it went on into the magazine)
        if top < base_now - deep || top > base_now + 0.04 {
            continue;
        }
        best = Some(best.map_or(top, |x: f64| x.min(top)));
    }
    Some((best, deepest))
}

/// THE MAGAZINE'S BASE NOW (a well gun's, seated or out in its well): its middle and the well's axis in the world, and
/// how far out of the seat it is -- for the dev `magwell base`.
static BASE_NOW: std::sync::Mutex<Option<(V3, V3, f64)>> = std::sync::Mutex::new(None);
fn note_base(s: &State, c: &Ctx, mc: &J) {
    let d = match s.frame.mag.state {
        "in" => Some(0.0),
        "well" => s.frame.mag.well.map(|w| w.d),
        _ => None,
    };
    let alt = s.frame.mag.well.and_then(|w| w.alt);
    let geo = d.filter(|_| well_physics(c, mc)).and_then(|d| Some((d, seated_world(c, mc)?, well_axis_of(c, mc, alt)?)));
    let Some((d, (sx, sq), u)) = geo else {
        *BASE_NOW.lock().unwrap_or_else(|p| p.into_inner()) = None;
        return;
    };
    let base_now = d + base_out(s, mc, sq, u);
    *BASE_NOW.lock().unwrap_or_else(|p| p.into_inner()) = Some((add(sx, scale(u, base_now)), u, d));
    if cvr_host::log::verbose() && s.frame.mag.state == "in" {
        // a diagnostic: the free hand in a seated magazine (the gun's own shape meets the hand there)
        let foot = base_foot(s, mc, sq, u);
        if let Some((_, Some((pen, part)))) = hand_at_base(c.free, sx, u, base_now, mc.g("well").f("baseWidth", 0.012), &foot, base_now) {
            cvr_host::vlog!("[MagWell] seated: the free hand's {} {:.1} mm into the magazine past its base\n", PART_NAMES[usize::from(part.min(7))], 1000.0 * pen);
        }
    }
}
/// dev `magwell base`: the magazine's base and the well's axis (the world), and each hand's index fingertip and palm.
pub(super) fn dev_base() -> String {
    let Some((b, u, d)) = *BASE_NOW.lock().unwrap_or_else(|p| p.into_inner()) else { return "no well gun's magazine".into() };
    let mut out = format!("base [{:.4}, {:.4}, {:.4}] axis [{:.4}, {:.4}, {:.4}] out {:.1} mm", b[0], b[1], b[2], u[0], u[1], u[2], 1000.0 * d);
    for side in 0..2 {
        let Some(h) = cvr_rig::vrik::hand_shape::drawn(side) else { continue };
        let balls = cvr_physhands::hand_contact::spheres(side, &h.bones, cvr_rig::vrik::hand_shape::skin(side));
        let w = h.bones.wrist.0;
        let tip = balls.iter().filter(|x| x.part % 8 == 0).max_by(|a, z| len3(sub(a.c, w)).total_cmp(&len3(sub(z.c, w)))).map(|x| x.c);
        let palm: Vec<V3> = balls.iter().filter(|x| x.part % 8 == 5).map(|x| x.c).collect();
        let pc = (!palm.is_empty()).then(|| scale(palm.iter().fold([0.0; 3], |a, x| add(a, *x)), 1.0 / palm.len() as f64));
        if let (Some(t), Some(pc)) = (tip, pc) {
            out += &format!(" | {} tip [{:.4}, {:.4}, {:.4}] palm [{:.4}, {:.4}, {:.4}]", if side == 0 { "left" } else { "right" }, t[0], t[1], t[2], pc[0], pc[1], pc[2]);
        }
    }
    out
}
/// A part of the open hand this far into the magazine past its base still pushes it, m.
const PUSH_DEEP: f64 = 0.03;
/// A/B (dev `magwell oldpush on`): the push as before -- a disc `baseWidth` wide, 1 cm deep.
pub(super) static OLD_PUSH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Express a model-space wrist target `(target_p, target_q)` relative to the gun-holding hand's frame `(hp, hq)`.
fn target_in_holder(hp: V3, hq: Q, target_p: V3, target_q: Q) -> (V3, Q) {
    let ihq = neg(qn(hq));
    (qrot(ihq, sub(target_p, hp)), qn(qmul(ihq, target_q)))
}
/// Pin the free hand `side` to the calibrated magwell wrist pose `(target_p, target_q)` in `c.holder`'s controller frame.
/// While easing in over `WELL_HAND_EASE`, blend smoothly from the raw hand pose; once seated on the magazine, compose via
/// `set_rel_stop(side, Some((c.holder, ...)))` so wrist orientation is locked to the gun (no free wrist twist, no head-turn lag).
fn well_pin_in_holder(s: &mut State, c: &Ctx, side: usize, target_p: V3, target_q: Q, since: f64) {
    s.frame.mag.unpin_ease = None;
    let (Some(rp), Some(rq)) = (hand_model(side), native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(side as i32)]).map(f4).map(qn)) else {
        return;
    };
    let u = if since <= 0.0 { 1.0 } else { ((super::belt::now() - since) / WELL_HAND_EASE).clamp(0.0, 1.0) };
    let k = u * u * (3.0 - 2.0 * u);
    let target_q = qn(target_q);
    if k < 0.999 {
        let p = add(rp, scale(sub(target_p, rp), k));
        let q = qn(qslerp(rq, target_q, k));
        stop_model(side, true, p);
        stop_rot(side, 1, q);
        cvr_rig::vrik::arm::set_rel_stop(side, None);
    } else {
        stop_model(side, true, target_p);
        stop_rot(side, 1, target_q);
        let rel = hand_model(c.holder)
            .zip(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(c.holder as i32)]).map(f4).map(qn))
            .map(|(hp, hq)| {
                let (o, q) = target_in_holder(hp, hq, target_p, target_q);
                (c.holder, [o[0] as f32, o[1] as f32, o[2] as f32], Some([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]))
            });
        cvr_rig::vrik::arm::set_rel_stop(side, rel);
    }
    s.owned_hand = Some(side);
}
fn well_unpin(s: &mut State, side: usize) {
    s.frame.mag.unpin_ease = None;
    stop_model(side, false, [0.0; 3]);
    stop_rot(side, 0, [0.0, 0.0, 0.0, 1.0]);
    cvr_rig::vrik::arm::set_rel_stop(side, None);
    if s.owned_hand == Some(side) {
        s.owned_hand = None;
    }
}
fn start_unpin_ease(s: &mut State, c: &Ctx, side: usize, p: V3, q: Q, dur: f64) {
    if side == c.holder {
        well_unpin(s, side);
        return;
    }
    let q = qn(q);
    let rel = hand_model(c.holder)
        .zip(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(c.holder as i32)]).map(f4).map(qn))
        .map(|(hp, hq)| target_in_holder(hp, hq, p, q));
    s.frame.mag.unpin_ease = Some(UnpinEase { side, holder: c.holder, rel, p, q, t: 0.0, dur: dur.max(0.02) });
    stop_model(side, true, p);
    stop_rot(side, 1, q);
    cvr_rig::vrik::arm::set_rel_stop(side, None);
    s.owned_hand = Some(side);
}
fn tick_unpin_ease(s: &mut State, c: &Ctx) {
    let Some(mut ue) = s.frame.mag.unpin_ease else { return };
    // Distinguish active ownership transfer onto the same hand from an abort: on abort we MUST call `well_unpin`
    // so `VRHandStopRot(ue.side, 0, ...)` is never leaked (fixes revolver & general reload wrist rotation softlock).
    let transferred = (s.frame.slide.grabbed && s.frame.slide.hand == Some(ue.side))
        || (s.frame.mag.magnet > 0 && s.frame.mag.mag_side == Some(ue.side))
        || s.frame.mag.well.as_ref().is_some_and(|w| w.held_by == Some(ue.side));
    if transferred {
        s.frame.mag.unpin_ease = None;
        return;
    }
    if ue.side == c.holder || s.frame.mag.state == "well" || s.frame.mag.in_well {
        well_unpin(s, ue.side);
        return;
    }
    ue.t += c.dt.clamp(1e-3, 0.05);
    let u = (ue.t / ue.dur).clamp(0.0, 1.0);
    if u >= 1.0 {
        well_unpin(s, ue.side);
        return;
    }
    let Some((rp, rq)) = hand_model(ue.side)
        .zip(native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(ue.side as i32)]).map(f4).map(qn))
    else {
        well_unpin(s, ue.side);
        return;
    };
    let (tp, tq) = ue
        .rel
        .and_then(|(ro, rq_rel)| {
            let hp = hand_model(ue.holder)?;
            let hq = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(ue.holder as i32)]).map(f4).map(qn)?;
            Some((add(hp, qrot(hq, ro)), qn(qmul(hq, rq_rel))))
        })
        .unwrap_or((ue.p, ue.q));
    let k = 1.0 - smooth01(u);
    let p = add(rp, scale(sub(tp, rp), k));
    let q = qn(qslerp(rq, tq, k));
    stop_model(ue.side, true, p);
    stop_rot(ue.side, 1, q);
    cvr_rig::vrik::arm::set_rel_stop(ue.side, None);
    s.owned_hand = Some(ue.side);
    s.frame.mag.unpin_ease = Some(ue);
}
fn flush_despawn_delay(s: &mut State) {
    if s.frame.mag.despawn_delay.is_empty() {
        return;
    }
    let mut keep = Vec::new();
    for (id, mut frames) in s.frame.mag.despawn_delay.drain(..) {
        frames -= 1;
        if frames <= 0 {
            if let Ok(e) = super::find_entity(id) {
                if !e.is_null() {
                    native::<bool>("VRDetachFromSlot", &[Value::Handle(&e)]);
                }
            }
            if !despawn(id) {
                s.litter.push(id);
            }
        } else {
            keep.push((id, frames));
        }
    }
    s.frame.mag.despawn_delay = keep;
}
/// The entity's root component as a handle: the one VRAttachToSlot attaches (entEntity::transformComponent). Not
/// holster.rs root_of, which a magazine with two parentless components answers with none.
fn transform_root(e: &Handle) -> Handle {
    if e.is_null() {
        return Handle::null();
    }
    let rc = cvr_rig::vrik::entity_attach::root_component(e.instance);
    if rc == 0 {
        return Handle::null();
    }
    super::belt::components(e).into_iter().find(|c| c.instance as usize == rc).unwrap_or_else(Handle::null)
}
/// The magazine made the child of the gun's magazine slot where it is (the world pose kept); not without a root whose
/// place in the slot can be set.
fn well_attach(e: &Handle, slot_comp: &Handle, mc: &J) -> bool {
    let slot = mc.s("slot").unwrap_or("vrp_mag_slot");
    !e.is_null() && !slot_comp.is_null() && !transform_root(e).is_null() && native::<bool>("VRAttachToSlot", &[Value::Handle(e), Value::Handle(slot_comp), Value::U64(CName::hashed(slot).0)]) == Some(true)
}
/// The hand's ride eased in over this long from where the magazine was when it was put on the slot, s.
const HAND_RIDE_EASE: f64 = 0.12;
/// The magazine entity on the holding hand's slot (the one its hold is measured in), its root at the hold's place
/// there: the engine moves it with the hand.
fn hand_ride(s: &mut State, c: &Ctx, e: &Handle, side: usize, lp: V3, lk: Q) -> bool {
    let comp = s.frame.mag.slot_comp.lock();
    let root = transform_root(e);
    if e.is_null() || comp.is_null() || root.is_null() {
        return false;
    }
    let mc = c.cfg.g("mag");
    let slot = if side == 0 { mc.s("holdSlot").unwrap_or("WeaponLeft") } else { mc.s("holdSlotRight").unwrap_or("WeaponRight") };
    let now = super::belt::now();
    let ride = match s.frame.mag.hand_ride {
        Some(r) if r.0 == side => r,
        other => {
            if other.is_some() {
                native::<bool>("VRDetachFromSlot", &[Value::Handle(e)]);
            }
            s.frame.mag.hand_ride = None;
            if native::<bool>("VRAttachToSlot", &[Value::Handle(e), Value::Handle(&comp), Value::U64(CName::hashed(slot).0)]) != Some(true) {
                return false;
            }
            // where the attach left it (the world pose kept), the start of the ease
            let fp = m::<[f32; 4]>(&root, "GetLocalPosition", &[]).ok().map(f3).unwrap_or(lp);
            let fq = m::<[f32; 4]>(&root, "GetLocalOrientation", &[]).ok().map(f4).unwrap_or(lk);
            let r = (side, fp, fq, now);
            s.frame.mag.hand_ride = Some(r);
            log!("[MagHand] the magazine rides on the {} hand's slot\n", if side == 0 { "left" } else { "right" });
            r
        }
    };
    let u = ((now - ride.3) / HAND_RIDE_EASE).clamp(0.0, 1.0);
    let k = u * u * (3.0 - 2.0 * u);
    let p = [0, 1, 2].map(|i| ride.1[i] + (lp[i] - ride.1[i]) * k);
    set_local(&root, p, qslerp(ride.2, lk, k))
}
/// Off the hand's slot, where it is (the hand let it go, or it went into the well or the gun).
fn hand_unride(s: &mut State) {
    if s.frame.mag.hand_ride.take().is_some() {
        let e = mag_ent(s);
        if !e.is_null() {
            native::<bool>("VRDetachFromSlot", &[Value::Handle(&e)]);
        }
    }
}
/// Off the gun's slot again, where it is (it leaves the well: seated, into the hand, or falling out).
fn well_detach(e: &Handle, wl: &mut Well) {
    if std::mem::take(&mut wl.riding) && !e.is_null() {
        native::<bool>("VRDetachFromSlot", &[Value::Handle(e)]);
    }
}
/// The riding magazine at `p`, `q` (the world, as the well has it): its root's place in the slot's frame -- both read
/// this frame, so the place is right whatever frame the gun's pose was read in.
fn well_local(e: &Handle, c: &Ctx, mc: &J, p: V3, q: Q) -> bool {
    let slot = mc.s("slot").unwrap_or("vrp_mag_slot");
    let Some((sp, sq)) = slot_world(&c.slot_comp, slot) else { return false };
    let root = transform_root(e);
    if root.is_null() {
        return false;
    }
    let iq = neg(sq);
    set_local(&root, qrot(iq, sub(p, sp)), qn(qmul(iq, q)))
}
fn seated_world(c: &Ctx, mc: &J) -> Option<(V3, Q)> {
    seated_pose(&c.weapon, &c.slot_comp, mc)
}
/// The cylinder's slot in the world (the revolver's eject point).
fn cylinder(c: &Ctx, mc: &J) -> Option<(V3, Q)> {
    slot_world(&c.slot_comp, mc.g("eject").s("slot").unwrap_or("vrp_cylinder"))
}
/// The left trigger blocked while it takes a part (M.sgH.ltBlock).
pub(super) fn lt_block(s: &mut State, on: bool) {
    if !on && !s.sg_lt_on {
        return;
    }
    s.sg_lt_on = on;
    native::<()>("SetVRLeftTriggerBlock", &[Value::Int32(i32::from(on))]);
}

/// Seated magazine detachment (including left/support trigger pull) is disabled while two-handed grip owns the support hand.
pub(super) fn block_seated_mag_for_two_hand(state: &str, two_hand_active: bool) -> bool {
    state == "in" && two_hand_active
}

/// Holsters (e.g. a hip katana next to the left-hip mag pouch) take priority over belt magazine grabs:
/// - While the current magazine is still seated (`mag_seated`), any reachable holster for that hand always wins.
/// - Once the old magazine is out (`!mag_seated`), a holster wins whenever it is at least as close as the mag pouch.
pub(super) fn belt_mag_yields_to_holster(mag_dist: f64, holster_dist: Option<f64>, mag_seated: bool) -> bool {
    match holster_dist {
        None => false,
        Some(_) if mag_seated => true,
        Some(hd) => hd <= mag_dist,
    }
}

/// The magazine part of the frame.
pub(super) fn frame(s: &mut State, c: &Ctx) {
    let cfg = c.cfg;
    let mc = cfg.g("mag");
    // a magazine no longer in the hand is off the hand's slot before anything places it
    if s.frame.mag.hand_ride.is_some() && (s.frame.mag.state != "hand" || s.frame.mag.ent_id.is_none()) {
        hand_unride(s);
    }
    if !(mc.b("enabled") && mc.g("entity").present()) {
        s.frame.mag.wants_hand = None;
        s.frame.mag.belt_wants_hand = None;
        super::reload_parts::frame(s, c);
        return;
    }
    if let Some(w) = slot_model(&c.slot_comp, mc.s("slot"), c.b, c.c) {
        if super::ent_spawn::available() {
            mag_frame(s, c, mc, w);
        }
    }
    super::reload_parts::frame(s, c);
}
fn mag_frame(s: &mut State, c: &Ctx, mc: &J, w: V3) {
    flush_despawn_delay(s);
    let free = c.free;
    note_base(s, c, mc);
    let snd = c.snd;
    let hm = hand_model(free);
    s.frame.mag.dist = hm.map_or(-1.0, |h| len3(sub(h, w)));
    let mut grip = hm.is_some() && grip_of(free);
    s.frame.mag.dbg2 = format!(
        " g={} lock={} free={free} H={} hand={}",
        if grip { "Y" } else { "n" },
        if s.frame.mag.grip_lock { "Y" } else { "n" },
        s.frame.mag.hand.map_or("nil".into(), |h| h.to_string()),
        if hm.is_some() { "Y" } else { "NIL" }
    );
    let btn = super::belt::shared(157) > 0.5;
    let mut btn_edge = btn && !s.frame.mag.btn_was;
    s.frame.mag.btn_was = btn;
    if !grip {
        s.frame.mag.grip_lock = false;
    }
    let mut grip_take = grip && !s.frame.mag.grip_lock;
    s.frame.mag.pose_ok = Some(mc.s("pose").and_then(data::pose).is_some());
    let tw = mag_wrist_target(s, c, mc, w, free, None);
    s.frame.mag.seat_wt = tw.filter(|_| s.frame.mag.state == "in").map(|(p, q)| [p[0], p[1], p[2], q[0], q[1], q[2], q[3]]);
    let mut x = MagCtx { mc, w, hm, tw };
    let mut ro = [0.0; 3];
    let mw = weapon_model_q(c);
    if let (Some(mw), Some(po)) = (mw, mc.v3("previewOff")) {
        ro = qrot(mw, po);
    }
    let mut snap_r = mc.f("snapRadius", 0.05);
    let mut snap_d = match (tw, hm) {
        (Some((t, _)), Some(h)) => len3(sub(sub(h, t), ro)),
        _ => -1.0,
    };
    s.frame.mag.tk = tw.map_or([0.0; 3], |(t, _)| add(t, ro));
    let mut tk_some = tw.is_some();
    let mut gap_v: Option<V3> = None;
    if let (Some(tp), Some(mw), Some(hm)) = (mc.v3("takePoint"), mw, hm) {
        let o5 = mc.v3("originOffset").unwrap_or([0.0; 3]);
        let mut mq = mw;
        if let Some(sr) = mc.v4("seatRot") {
            mq = qmul(mq, sr);
        }
        let b5 = qrot(mq, add(o5, tp));
        let rel = sub(sub(hm, w), b5);
        snap_d = len3(rel);
        snap_r = mc.fo("takeRadius").unwrap_or(0.09);
        s.frame.mag.tk = add(w, b5);
        tk_some = true;
        let e = qrot(neg(mq), rel);
        gap_v = Some(e);
        if let Some(r5) = mc.v3("takeRadius") {
            let u5 = ((e[0] / r5[0]).powi(2) + (e[1] / r5[1]).powi(2) + (e[2] / r5[2]).powi(2)).sqrt();
            snap_r = r5[0].max(r5[1]).max(r5[2]);
            snap_d = u5 * snap_r;
        }
        if let Some(tu) = mc.fo("takeUp") {
            if let Some(hq5) = native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(free as i32)]).map(f4) {
                let pa = mc.v3("palmAxis").unwrap_or([0.0, 0.0, -1.0]);
                let p5 = qrot(hq5, pa);
                let u5 = qrot(mw, [0.0, 0.0, 1.0]);
                let dp5 = dot(p5, u5);
                s.frame.mag.palm_dot = Some(dp5);
                if dp5 < tu {
                    snap_d = -1.0;
                }
            }
        }
    }
    if let (Some(hm), Some(mw)) = (hm, mw) {
        let g7 = gap_v.or_else(|| tw.map(|(t, _)| qrot(neg(mw), sub(sub(hm, t), ro))));
        if let Some(g7) = g7 {
            s.frame.mag.dbg2.push_str(&format!(" snapD={snap_d:.3} gap=({:+.3},{:+.3},{:+.3}) palm={:.2}", g7[0], g7[1], g7[2], s.frame.mag.palm_dot.unwrap_or(-9.0)));
        }
    }
    let two_hand_owns_support = native::<bool>("GetVRTwoHandActive", &[]) == Some(true);
    if block_seated_mag_for_two_hand(s.frame.mag.state, two_hand_owns_support) {
        // Two-handed grip owns the support hand: pressing the support trigger (ADS / Steady Aim Focus)
        // must never yank the seated magazine out or block the trigger, and the continuous 2H grip
        // squeeze stays locked out of magazine grabs until the player physically opens their hand.
        s.frame.mag.grip_lock = true;
        grip_take = false;
        snap_d = -1.0;
    }
    let detachable = super::reload_frame::has_detachable_mag(c.cfg)
        && !(c.cfg.g("hatch").b("manual") && s.frame.hatch.p <= 0.9);
    let trig_held = squeeze(Some("trigger"), free);
    let snap_in_reach = snap_d >= 0.0 && snap_d <= snap_r;
    // Publish magazine-well & belt-mag intent for `gun_flight` and `holster`:
    // - On rifles/SMGs (`handPull`), hovering at the magwell yields grip immediately so the player can grip first
    //   then squeeze trigger (identical to left hand on right-held rifles).
    // - On pistols (`!handPull`, where the mag sits inside the grip), require trigger held so plain right grip
    //   still catches the pistol back into the right hand while right grip + right trigger detaches the mag!
    s.frame.mag.wants_hand = if s.frame.mag.state == "well" && detachable && !two_hand_owns_support {
        Some(free)
    } else if s.frame.mag.state == "in" && !two_hand_owns_support && detachable && snap_in_reach && (mc.b("handPull") || trig_held) {
        Some(free)
    } else {
        None
    };
    let belt_hand_ok = belt_mag_hand_allowed(free, dominant_hand());
    let belt_d_now = belt_mag_dist(free);
    let holster_d_now = super::holster::nearest_reach_dist(free);
    let holster_blocks_belt = super::holster::grip_consumed(free)
        || belt_mag_yields_to_holster(
            belt_d_now.unwrap_or(f64::MAX),
            holster_d_now,
            s.frame.mag.state == "in",
        );
    let belt_wants = detachable
        && belt_hand_ok
        && !two_hand_owns_support
        && !holster_blocks_belt
        && matches!(s.frame.mag.state, "in" | "gone")
        && reserve_ammo(&c.weapon) > 0
        && (belt_d_now.is_some_and(|d| d <= belt_mag_radius())
            || (s.frame.mag.state == "gone" && body_mag_reach(free)));
    s.frame.mag.belt_wants_hand = belt_wants.then_some(free);
    s.frame.mag.belt_wants_seated = belt_wants && s.frame.mag.state == "in";
    s.frame.mag.belt_wants_dist = if belt_wants { belt_d_now.unwrap_or(f64::MAX) } else { f64::MAX };
    let mut b_caught = false;
    if s.frame.mag.state == "in" && !mc.b("handPull") && !mc.g("eject").present() {
        // a B edge hands a seated pistol magazine to an available grip (main's mag_release.lua, 4a50f93cb);
        // detachable box-mag weapons also allow grip + trigger detach in either free hand (Item #12a).
        let busy = s.frame.slide.grabbed || s.frame.slide.releasing || s.frame.rot_t >= 0.0 || c.cfg.g("hatch").present();
        b_caught = super::reload_flick::catch_seated_mag(&c.weapon, btn_edge, grip_take, snap_d >= 0.0 && snap_d < snap_r, busy);
        let trig_pull = detachable && !busy && trig_held && snap_in_reach;
        if !b_caught && !trig_pull {
            snap_d = -1.0;
        }
    }
    s.frame.mag.snap_dpre = Some(snap_d);
    let needs_trig = mc.b("pullTrigger") || (detachable && !mc.b("handPull") && !mc.g("eject").present());
    if s.frame.mag.state == "in" && needs_trig {
        // Only suppress Left Trigger (ADS) when `free` IS the left-trigger hand (`aim_hand()`), never when
        // right hand hovers over a left-held weapon's magwell!
        s.frame.mag.lt_near = free == aim_hand() && snap_d >= 0.0 && snap_d <= snap_r;
        if !trig_held && !b_caught {
            snap_d = -1.0;
        }
    } else {
        s.frame.mag.lt_near = false;
    }
    let ltn = s.frame.mag.lt_near || s.frame.slide.lt_near;
    lt_block(s, ltn);
    let mut snap_w = if snap_d >= 0.0 && snap_d <= snap_r { 1.0 - snap_d / snap_r } else { 0.0 };
    s.frame.mag.snap_d = Some(snap_d);
    {
        let j = s.frame.mag.jit.get_or_insert_with(Default::default);
        j.n += 1;
        if snap_w > 0.0 {
            j.on += 1;
        }
        for (k, v) in [(0, Some(snap_d)), (1, Some(snap_w)), (2, tw.map(|t| t.0[0])), (3, hm.map(|h| h[0]))] {
            if let Some(v) = v {
                if j.lo[k].is_none_or(|lo| v < lo) {
                    j.lo[k] = Some(v);
                }
                if j.hi[k].is_none_or(|hi| v > hi) {
                    j.hi[k] = Some(v);
                }
            }
        }
    }
    let sl_d = s.frame.slide.dist;
    if s.frame.slide.grabbed || s.frame.slide.releasing || (s.frame.mag.slide_has_pose && sl_d >= 0.0 && snap_d >= 0.0 && sl_d < snap_d) {
        snap_w = 0.0;
    }
    if s.frame.mag.state == "in" && (snap_w > 0.0 || s.frame.mag.lt_near) && !s.frame.slide.grabbed && tk_some {
        reach_mark(free, s.frame.mag.tk, hm);
    }
    // the released magazine directed by a flick while it falls clear (main's mag_flick.lua, 26cdb7f83)
    let mg = &s.frame.mag;
    if let (Some(id), "gone", None, 0, true) = (mg.drop_id, mg.state, mg.drop_rest, mg.drop_hits, mg.drop_touch.unwrap_or(0.0) == 0.0) {
        let mut v = s.frame.mag.drop_v.unwrap_or([0.0; 3]);
        let had = s.frame.mag.drop_v.is_some();
        s.flick.update(id, c.holder, btn, c.dt, &mut v, dcfg(mc, "maxV"));
        if had {
            s.frame.mag.drop_v = Some(v);
        }
    } else {
        s.flick.cancel();
    }
    drop_tick(s, c, mc);
    if s.frame.mag.state != "in" && !s.frame.mag.seated_in_gun {
        let keep = i32::from(super::reload_frame::has_chamber(c.cfg) && s.frame.slide.chambered && !s.frame.slide.locked);
        let n = mag_ammo(&c.weapon);
        let t = super::belt::now();
        if let Some(n) = n.filter(|n| *n > keep) {
            if t - s.frame.mag.zero_at.unwrap_or(-1.0) > 0.3 {
                if set_mag_ammo(s, &c.weapon, keep) {
                    give_reserve(&c.weapon, n - keep);
                    s.frame.slide.own_spend_at = Some(t);
                    s.frame.slide.ammo_last = Some(keep);
                }
                s.frame.mag.zero_at = Some(t);
            }
        }
    }
    let gain = mc.f("snapGain", 1.6);
    let mut catch_w = snap_w;
    if s.frame.mag.state == "in" && s.frame.slide.grabbed && s.frame.slide.hand == Some(free) {
        catch_w = 0.0;
    }
    // the magazine lying on the hand or falling, taken back by the grip with its rounds (before a fresh one is taken)
    if s.frame.mag.state == "gone" && grip_take && !s.frame.slide.grabbed && !s.frame.slide.releasing && take_dropped(s, c, mc, free) {
        s.frame.mag.grip_lock = false;
    }
    let mut take_anywhere = false;
    if s.frame.mag.state == "gone" {
        let belt_d = belt_mag_dist(free);
        let at_body = body_mag_reach(free);
        let mut gone_d = mag_from_raw(s, c, mc, free, false).map_or(-1.0, |g| len3(sub(g, w)));
        if let Some(bd) = belt_d {
            gone_d = bd;
        }
        catch_w = pull_w(gone_d, if belt_d.is_some() { belt_mag_radius() } else { mc.f("seatSnapRadius", 0.12) }, gain);
        let sl_d2 = s.frame.slide.dist;
        let pr = c.sc.f("previewRadius", 0.05) * if c.sc.s("grabWith") == Some("trigger") { 2.0 } else { 1.0 };
        let busy = s.frame.slide.grabbed
            || s.frame.slide.releasing
            || (s.frame.slide.near_hand == Some(free) && s.frame.mag.slide_has_pose && sl_d2 >= 0.0 && ((at_body && sl_d2 <= pr) || (!at_body && gone_d >= 0.0 && sl_d2 < gone_d)));
        if at_body {
            catch_w = 1.0;
        }
        if busy {
            catch_w = 0.0;
        }
        // the magazine falling or lying by the hand is the one it waits for, not a fresh one (from the air, the body or
        // the belt): the hand at the body may be where it falls
        let loose_near = loose_reach(free, LOOSE_AHEAD).is_some_and(|d| d < LOOSE_NEAR);
        if loose_near {
            catch_w = 0.0;
        }
        s.frame.mag.ins_d = Some(gone_d);
        s.frame.mag.from_belt = belt_d.is_some();
        take_anywhere = !busy && !loose_near && (at_body || belt_d.is_none());
        if !belt_hand_ok || holster_blocks_belt {
            catch_w = 0.0;
            take_anywhere = false;
        }
    }
    match s.frame.mag.state {
        "in" | "gone" => {
            // where the free wrist must go to take a seated magazine (development: tests lead the hand there)
            s.frame.mag.need = if s.frame.mag.state == "in" && (mc.b("handPull") || well_physics(c, mc)) {
                tw.zip(hm).zip(well_axis(c, mc)).map(|(((t, _), h), aw)| (add(sub(t, h), ro), aw))
            } else {
                None
            };
            mag_magnet(s, c, &x, free, 0.0, None, None);
            mag_fade(s, mc, catch_w > 0.0, free, None);
            if mc.g("eject").present() && s.frame.mag.state == "in" {
                let open = s.frame.hatch.p > 0.9;
                if open && !s.frame.mag.cases_out && !s.frame.mag.fresh_load {
                    if let Some((cp, cq)) = cylinder(c, mc) {
                        let live = s.frame.slide.ammo.unwrap_or(0);
                        gun_mag(mc, false);
                        super::reload_revolver::eject(s, mc, cp, cq, Some(live));
                        s.frame.mag.cases_out = true;
                    }
                } else if !open && s.frame.mag.cases_out {
                    let back = super::reload_revolver::held_live(s);
                    super::reload_revolver::clear(s);
                    gun_mag(mc, true);
                    s.frame.mag.cases_out = false;
                    set_mag_ammo(s, &c.weapon, back);
                }
                if s.frame.mag.cases_out && super::reload_revolver::spent(s) {
                    let mg = &mut s.frame.mag;
                    (mg.state, mg.hand, mg.carried) = ("gone", None, None);
                    mg.grip_lock = grip && !body_mag_reach(free);
                    set_mag_ammo(s, &c.weapon, 0);
                    play_snd(&c.weapon, snd.s("magOut"));
                    s.frame.mag.cases_out = false;
                }
                if !open {
                    s.frame.mag.fresh_load = false;
                }
            }
            let mut tipped = false;
            let mut thr = mc.fo("dropTilt");
            if let Some(mu) = mc.fo("dropMu") {
                thr = Some(super::reload_revolver::tilt_threshold(mu));
            }
            if let (Some(t), false) = (thr, mc.g("eject").present()) {
                tipped = s.frame.hatch.p > 0.9 && c.a[2] >= t;
            }
            // a B-assisted take that also won the slide / hand arbitration goes through the carrier and its rounds below
            if btn_edge && !mc.b("handPull") && !mc.g("eject").present() && grip_take && catch_w > 0.0 {
                if s.frame.mag.state == "in" {
                    super::reload_frame::trigger_press(s, c.holder, PressKind::MagRelease);
                }
                btn_edge = false;
            }
            let dev = if s.frame.mag.state == "in" && s.frame.mag.hand.is_none() { DEV_WELL.lock().unwrap_or_else(|p| p.into_inner()).take().filter(|d| super::belt::now() - d.2 < 0.7) } else { None };
            if let Some((d0, ..)) = dev.filter(|_| well_physics(c, mc)) {
                if well_unlock(s, c, mc, false) {
                    if let Some(wl) = s.frame.mag.well.as_mut() {
                        (wl.d, wl.v, wl.freed) = (d0, 0.0, false);
                    }
                }
            }
            if ((btn_edge && thr.is_none()) || tipped) && s.frame.mag.state == "in" {
                if btn_edge && !tipped {
                    super::reload_frame::trigger_press(s, c.holder, PressKind::MagRelease);
                }
                if btn_edge && !tipped && well_physics(c, mc) && well_unlock(s, c, mc, false) {
                    // unlocked into the well (VR): it runs out by itself or stays there for the hand
                } else if let Some((sx3, sq3)) = seated_world(c, mc) {
                    gun_mag(mc, false);
                    let push = mc.f("dropPush", 1.1);
                    let mut k = [0.0, 0.0, -push];
                    if let (Some(wa0), Ok(wq0)) = (mc.v3("wellAxis"), m::<[f32; 4]>(&c.weapon, "GetWorldOrientation", &[])) {
                        k = scale(qrot(f4(wq0), wa0), push);
                    }
                    if mc.g("eject").present() {
                        if let Some((cp, cq)) = cylinder(c, mc) {
                            super::reload_revolver::eject(s, mc, cp, cq, None);
                        }
                    } else {
                        drop_release(s, c, mc, sx3, sq3, k, [0.0; 3], None);
                        if btn_edge && !mc.b("handPull") && !c.cfg.g("hatch").present() {
                            let drop = s.frame.mag.drop_id;
                            s.flick.begin(&c.weapon, c.holder, drop);
                        }
                    }
                    let mg = &mut s.frame.mag;
                    (mg.state, mg.hand, mg.carried) = ("gone", None, None);
                    let (in_mag, chamber) = mag_out_ammo(s, c.cfg, &c.weapon);
                    (s.frame.mag.dry, s.frame.mag.drop_rounds) = (!chamber && in_mag <= 0, Some(in_mag));
                    play_snd(&c.weapon, snd.s("magOut"));
                }
            } else if s.tune.hold && s.frame.mag.state != "hand" {
                if let Some((t, q, _, _)) = hand_target(s, c, mc, free) {
                    let prefer_entity = well_physics(c, mc) && mc.s("entity").is_some();
                    let skin = mag_skin(&c.weapon);
                    let mut took = !prefer_entity && mc.s("mesh").is_some_and(|mesh| hold_show(s, free, mesh, skin.as_deref()));
                    if took {
                        s.frame.mag.route = Some("carrier".into());
                    } else if !prefer_entity {
                        if let Some(item) = mc.s("item") {
                            if item_hold(s, free, item, hand_slot(free)) {
                                took = true;
                                s.frame.mag.route = Some("item".into());
                            }
                        }
                    }
                    if took || spawn_mag(s, &c.weapon, mc, t, q, None) {
                        if !took {
                            s.frame.mag.route = Some("entity".into());
                        }
                        let mg = &mut s.frame.mag;
                        (mg.state, mg.hand, mg.armed, mg.carried) = ("hand", Some(free), false, None);
                        mag_fade(s, mc, true, free, Some(1.0));
                    }
                }
            } else if grip_take && catch_w > 0.0 && s.frame.mag.state == "in" && well_physics(c, mc) && well_unlock(s, c, mc, true) {
                // taken by its base with the release pressed: unlocked into the well and held there (VR)
                let hand_off_at = super::belt::now();
                let grab = x
                    .hm
                    .zip(seated_world(c, mc))
                    .zip(well_axis_of(c, mc, None))
                    .map(|((hm, (sx, sq)), u)| {
                        let hw = model_world(c, hm);
                        let proj = dot(sub(hw, sx), u);
                        let lat = qrot(neg(sq), sub(sub(hw, sx), scale(u, proj)));
                        Grab { k: proj, lat }
                    });
                if let Some(wl) = s.frame.mag.well.as_mut() {
                    (wl.v, wl.held_by, wl.grab, wl.hand_off, wl.hand_off_at) =
                        (0.0, Some(free), grab, Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0])), hand_off_at);
                }
                play_snd(&c.weapon, snd.s("magGrab"));
                s.frame.mag.depth = Some(0.0);
                if let Some((tp, tq)) = well_axis_of(c, mc, None).and_then(|u| well_wrist_target(s, c, mc, x.w, u, 0.0, None, free)) {
                    well_pin_in_holder(s, c, free, tp, tq, hand_off_at);
                } else {
                    mag_magnet(s, c, &x, free, 1.0, None, None);
                }
                mag_fade(s, mc, true, free, Some(0.0));
            } else if grip_take && (catch_w > 0.0 || take_anywhere) {
                if let Some((t, q, _, _)) = hand_target(s, c, mc, free) {
                    let was_in = s.frame.mag.state == "in";
                    let seated_start = if was_in { seated_world(c, mc) } else { None };
                    let had = if was_in { mag_ammo(&c.weapon).unwrap_or(0) + pending_out(s, &c.weapon) } else { 0 };
                    let keep_in_chamber = i32::from(super::reload_frame::has_chamber(c.cfg) && s.frame.slide.chambered && !s.frame.slide.locked && had > 0);
                    let want_empty = was_in && (had - keep_in_chamber) <= 0 && mc.s("entity").is_some();
                    // Prefer the slot-riding entity for all straight-well weapons so entering the well never hits a
                    // carrier->entity swap freeze or double-mag ghosting.
                    let prefer_entity = want_empty || (well_physics(c, mc) && mc.s("entity").is_some());
                    let skin = mag_skin(&c.weapon);
                    let mut took = !prefer_entity && mc.s("mesh").is_some_and(|mesh| hold_show(s, free, mesh, skin.as_deref()));
                    if took {
                        s.frame.mag.route = Some("carrier".into());
                    }
                    let slot_occupied = free == 1 && super::gun_flight::grip_held_by() == Some(0);
                    if !took && !prefer_entity && !slot_occupied {
                        if let Some(item) = mc.s("item") {
                            took = item_hold(s, free, item, hand_slot(free));
                            if took {
                                s.frame.mag.route = Some("item".into());
                            }
                        }
                    }
                    let spawn_p = if was_in { seated_start.map_or(t, |(sx, _)| sx) } else { t };
                    let spawn_q = if was_in { seated_start.map_or(q, |(_, sq)| sq) } else { q };
                    if took || spawn_mag(s, &c.weapon, mc, spawn_p, spawn_q, None) {
                        if !took {
                            s.frame.mag.route = Some("entity".into());
                        }
                        play_snd(&c.weapon, if was_in { snd.s("magOut") } else { snd.s("magGrab") });
                        if was_in {
                            let (in_mag, chamber) = mag_out_ammo(s, c.cfg, &c.weapon);
                            s.frame.mag.carried = Some(in_mag);
                            s.frame.mag.dry = !chamber && in_mag <= 0;
                            let e = mag_ent(s);
                            sync_mag_empty(&e, held_mag_empty(s));
                            if let Some((sx, sq)) = seated_start {
                                if let Some(hand) = cvr_rig::vrik::hand_shape::drawn(free) {
                                    let (hp, hq) = hand.bones.wrist;
                                    s.frame.mag.take_from = Some((qrot(neg(hq), sub(sx, hp)), qn(qmul(neg(hq), sq)), 0.0));
                                }
                            }
                        } else {
                            s.frame.mag.carried = None;
                        }
                        gun_mag(mc, false);
                        s.frame.mag.depth = Some(1.0);
                        s.frame.mag.variant = Some(1);
                        s.frame.mag.roll = pick_roll(s, c, mc, w, free);
                        s.frame.mag.ins_w = Some(0.0);
                        if was_in {
                            s.frame.mag.from_belt = false;
                        }
                        s.frame.mag.guide_out = was_in && mc.g("wellTurn").present();
                        (s.frame.mag.state, s.frame.mag.hand) = ("hand", Some(free));
                        s.frame.mag.armed = false;
                        mag_fade(s, mc, true, free, None);
                    }
                }
            } else if s.frame.mag.state == "in"
                && !two_hand_owns_support
                && belt_hand_ok
                && !holster_blocks_belt
                && grip_take
                && catch_w <= 0.0
                && !s.frame.slide.grabbed
                && !s.frame.slide.releasing
                && s.frame.slide.near_hand != Some(free)
                && !mc.g("eject").present()
                && !c.cfg.g("hatch").present()
                && mc.s("mesh").is_some()
                && reserve_ammo(&c.weapon) > 0
            {
                // BELT MAG DRAW WHILE SEATED (VR / tactical reload): draw a fresh magazine ONLY for weapons that
                // have an actual physical belt mag pouch (`belt_mag_dist.is_some()`). Snipers / LMGs / large-mag
                // weapons that draw from anywhere must eject their seated magazine first.
                let belt_d = belt_mag_dist(free);
                let at_belt = belt_d.is_some_and(|d| d <= belt_mag_radius());
                if at_belt {
                    if let Some((t, q, _, _)) = hand_target(s, c, mc, free) {
                        // Spawn the fresh mag as a real slot-riding entity for palmable pistols and straight-well
                        // weapons so Stage 2->3 and well entry never hit a carrier->entity swap blink!
                        let prefer_entity = (is_palmable_pistol(c, mc) || well_physics(c, mc)) && mc.s("entity").is_some();
                        let skin = mag_skin(&c.weapon);
                        let mut took = !prefer_entity && mc.s("mesh").is_some_and(|mesh| hold_show(s, free, mesh, skin.as_deref()));
                        if took {
                            s.frame.mag.route = Some("carrier".into());
                        }
                        let slot_occupied = free == 1 && super::gun_flight::grip_held_by() == Some(0);
                        if !took && !prefer_entity && !slot_occupied {
                            if let Some(item) = mc.s("item") {
                                took = item_hold(s, free, item, hand_slot(free));
                                if took {
                                    s.frame.mag.route = Some("item".into());
                                }
                            }
                        }
                        if took || spawn_mag(s, &c.weapon, mc, t, q, None) {
                            if !took {
                                s.frame.mag.route = Some("entity".into());
                            }
                            play_snd(&c.weapon, snd.s("magGrab"));
                            let mg = &mut s.frame.mag;
                            mg.carried = None;
                            mg.seated_in_gun = true;
                            mg.from_belt = belt_d.is_some();
                            mg.depth = Some(1.0);
                            mg.variant = Some(1);
                            mg.ins_w = Some(0.0);
                            mg.guide_out = false;
                            mg.state = "hand";
                            mg.hand = Some(free);
                            mg.armed = true;
                            s.frame.mag.roll = pick_roll(s, c, mc, w, free);
                            mag_fade(s, mc, true, free, Some(1.0));
                            log!("[MagBelt] drew fresh mag from belt while current mag is still seated (belt_d={belt_d:?})\n");
                        }
                    }
                }
            }
        }
        "hand" => {
            let hh = s.frame.mag.hand.unwrap_or(free);
            if (mc.g("rollAlt").present() || mc.g("rollSym").present() || mc.g("rollWays").present()) && s.frame.mag.ins_w.unwrap_or(0.0) <= 0.0 {
                s.frame.mag.roll = pick_roll(s, c, mc, w, hh);
            }
            grip = grip_of(hh);
            x.hm = hand_model(free);
            let run = mc.f("insertRun", 0.115);
            // Keep the hand completely free while carrying a fresh mag — NO auto-magnet or auto-tuck on approach!
            // Dual-mag pull-out / catch triggers ONLY when pressing `B` while near the magwell with a fresh mag in hand.
            if s.frame.mag.palm.ent_id.is_none() {
                s.frame.mag.palm.tuck = (s.frame.mag.palm.tuck - c.dt / 0.10).max(0.0);
                s.frame.mag.palm.dock_w = 0.0;
                s.frame.mag.palm.active_in_outer = false;
            }
            // STAGE 3 (Tactical Release `B` while holding fresh mag with old mag still seated):
            // - Case 3A (near magwell <= 15.5 cm): zero-teleport transition into `state = "well"` easing the free
            //   right/inner palm (`slot_in`) onto the unlocked OLD mag while smoothly tucking the FRESH mag to
            //   `slot_out` (LEFT `\`) over 0.10 s!
            // - Case 3B (hovering below grip <= 22 cm): FRESH mag eases smoothly to `slot_out` (LEFT `\`) while OLD
            //   mag drops straight down along `wellAxis` into `slot_in` (RIGHT palm) — zero crossover!
            // - Case 3C (away from grip): drops old mag cleanly to the floor while keeping fresh mag in hand.
            if s.frame.mag.seated_in_gun && btn_edge && !mc.g("eject").present() {
                super::reload_frame::trigger_press(s, c.holder, PressKind::MagRelease);
                if let Some((sx, sq)) = seated_world(c, mc) {
                    let tw_in = mag_wrist_target_slot(s, c, mc, w, hh, None, Some(0.0), false);
                    let mr_in = mag_from_raw(s, c, mc, hh, true);
                    let (old_rounds, chamber) = mag_out_ammo(s, c.cfg, &c.weapon);
                    s.frame.mag.seated_in_gun = false;
                    s.frame.mag.dry = !chamber && old_rounds <= 0;
                    play_snd(&c.weapon, snd.s("magOut"));
                    let u_well = well_axis_of(c, mc, None);
                    let mouth = match u_well {
                        Some(u) => add(sx, scale(u, run)),
                        None => sx,
                    };
                    let d_catch_hand = x
                        .hm
                        .map(|hm| {
                            let hw = model_world(c, hm);
                            let d_ms = len3(sub(hw, mouth)).min(len3(sub(hw, sx)));
                            tw_in.map_or(d_ms, |(tp, _)| d_ms.min(len3(sub(hm, tp))))
                        })
                        .unwrap_or(9.0);
                    let d_catch_mag = mr_in
                        .map(|mr| {
                            let mw = model_world(c, mr);
                            len3(sub(mw, mouth)).min(len3(sub(mw, sx)))
                        })
                        .unwrap_or(9.0);
                    let d_catch = d_catch_hand.min(d_catch_mag);
                    let can_palm = is_palmable_pistol(c, mc) && s.frame.mag.palm.ent_id.is_none();
                    if can_palm && d_catch <= PALM_PULL_RADIUS {
                        // Case 3A: VR physical pull-out! Smoothly ease FRESH mag from current `slot_in` -> `slot_out`
                        // (`PALM_RIDE_EASE = 0.10 s`) while smoothly easing wrist onto OLD mag (`WELL_HAND_EASE = 0.10 s`)!
                        let now = super::belt::now();
                        let cur_ht = hand_target(s, c, mc, hh);
                        let cur_fresh_local = cur_ht.map(|(_, _, l, k)| (l, k));
                        let mut fresh_id = s.frame.mag.ent_id.take();
                        let mut fresh_ride = s.frame.mag.hand_ride.take();
                        let mut fresh_skin = None;
                        if fresh_id.is_none() {
                            // Defensive fallback if fresh mag was on carrier/item: materialize entity in-place!
                            hold_hide(s, Some(hh));
                            item_drop(s, hh, hand_slot(hh));
                            if let Some((fp, fq, _, _)) = cur_ht {
                                fresh_id = spawn_at(mc.s("entity").unwrap_or(""), fp, fq);
                                fresh_ride = None;
                                fresh_skin = mag_skin(&c.weapon);
                            }
                        }
                        let fresh_carried = s.frame.mag.carried.take();
                        let fresh_cap = fresh_carried.unwrap_or_else(|| mag_capacity(&c.weapon).max(1));
                        s.frame.mag.palm = super::reload_frame::PalmMag {
                            ent_id: fresh_id,
                            ride: fresh_ride.map(|(sd, fp, fq, _)| {
                                let (lp, lk) = cur_fresh_local.unwrap_or((fp, fq));
                                (sd, lp, lk, now)
                            }),
                            spawn_pose: None,
                            logged: true,
                            carried: fresh_carried,
                            rounds: fresh_cap,
                            skin_want: fresh_skin,
                            last_local: cur_fresh_local,
                            last_world: None,
                            well_gate_depth: None,
                            tuck: 1.0,
                            dock_w: 0.0,
                            companion_is_fresh: true,
                            active_in_outer: false,
                            inner_splay: 0.0,
                            pull_exit_at: None,
                        };
                        s.frame.mag.carried = Some(old_rounds);
                        if spawn_mag(s, &c.weapon, mc, sx, sq, None) {
                            let d0 = 0.012;
                            let grab = x.hm.zip(u_well).map(|(hm, u)| {
                                let hw = model_world(c, hm);
                                let proj = dot(sub(hw, sx), u);
                                let lat = qrot(neg(sq), sub(sub(hw, sx), scale(u, proj)));
                                Grab { k: proj - d0, lat }
                            });
                            cvr_rig::vrik::physhands::body::suppress_hand_collision(hh, 150);
                            s.frame.mag.well = Some(Well {
                                d: d0,
                                v: 0.30,
                                freed: true,
                                held_by: Some(hh),
                                grab,
                                hand_off: Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0])),
                                hand_off_at: now,
                                ..Default::default()
                            });
                            let mg = &mut s.frame.mag;
                            (mg.state, mg.hand, mg.armed, mg.in_well) = ("well", None, false, false);
                            mg.depth = Some(d0);
                            native::<()>("VRHapticEvent", &[Value::Int32(1), Value::Int32(if hh == 0 { 1 } else { 2 })]);
                            if let Some((_, _, l_in, k_in)) = hand_target_companion(s, c, mc, hh) {
                                palm_tick(s, c, mc, hh, l_in, k_in);
                            }
                            log!(
                                "[MagPalm] B-pressed near well: unlocked old mag ({old_rounds} rds) into physical pull-out (fresh=LEFT, old=RIGHT, d_catch={:.0} mm)\n",
                                1000.0 * d_catch
                            );
                            return;
                        } else {
                            // Restore fresh mag if old mag spawn failed
                            let mut p = std::mem::take(&mut s.frame.mag.palm);
                            s.frame.mag.ent_id = p.ent_id.take();
                            s.frame.mag.hand_ride = p.ride.take();
                            s.frame.mag.carried = p.carried.take();
                            gun_mag(mc, false);
                        }
                    } else if can_palm && d_catch <= PALM_CATCH_RADIUS {
                        // Case 3B: Catching from below -> smoothly ease FRESH mag from `slot_in` -> `slot_out` (LEFT `\`),
                        // while OLD mag drops straight down along `wellAxis` into `slot_in` (RIGHT palm)!
                        let now = super::belt::now();
                        if let Some((_, _, cur_l, cur_k)) = hand_target(s, c, mc, hh) {
                            if s.frame.mag.hand_ride.is_some() {
                                s.frame.mag.hand_ride = Some((hh, cur_l, cur_k, now));
                            }
                        }
                        gun_mag(mc, false);
                        let path = mc.s("entity").unwrap_or("");
                        if let Some(pid) = spawn_at(path, sx, sq) {
                            lead_reset(s, "palm");
                            s.frame.mag.palm = super::reload_frame::PalmMag {
                                ent_id: Some(pid),
                                ride: None,
                                spawn_pose: Some((sx, sq, now)),
                                logged: false,
                                carried: Some(old_rounds),
                                rounds: old_rounds,
                                skin_want: mag_skin(&c.weapon),
                                last_local: None,
                                last_world: Some((sx, sq)),
                                well_gate_depth: Some(-1.0),
                                tuck: 1.0,
                                dock_w: 0.0,
                                companion_is_fresh: false,
                                active_in_outer: true,
                                inner_splay: 0.0,
                                pull_exit_at: None,
                            };
                            log!(
                                "[MagPalm] B-pressed below well: catching old mag ({old_rounds} rds) straight into RIGHT palm (`slot_in`, {:.0} mm from well)\n",
                                1000.0 * d_catch
                            );
                        }
                    } else {
                        gun_mag(mc, false);
                        s.frame.mag.palm.tuck = 0.0;
                        s.frame.mag.palm.dock_w = 0.0;
                        let push = mc.f("dropPush", 1.1);
                        let k = match (mc.v3("wellAxis"), m::<[f32; 4]>(&c.weapon, "GetWorldOrientation", &[])) {
                            (Some(wa0), Ok(wq0)) => scale(qrot(f4(wq0), wa0), push),
                            _ => [0.0, 0.0, -push],
                        };
                        let keep_ent = s.frame.mag.ent_id.take();
                        drop_release(s, c, mc, sx, sq, k, [0.0; 3], None);
                        s.frame.mag.ent_id = keep_ent;
                        s.frame.mag.drop_rounds = Some(old_rounds);
                        log!(
                            "[MagBelt] dropped old mag ({old_rounds} rds) while holding fresh mag ({:.0} mm from well)\n",
                            1000.0 * d_catch
                        );
                    }
                }
            }
            // Stage 4–5: gently fan OLD mag (+6.5 deg RIGHT `/`) in `slot_in` once both mags are free in hand!
            if s.frame.mag.palm.ent_id.is_some() && !s.frame.mag.palm.companion_is_fresh {
                s.frame.mag.palm.inner_splay = (s.frame.mag.palm.inner_splay + c.dt / 0.12).min(1.0);
            }
            let ht = hand_target(s, c, mc, hh);
            let ht_comp = if s.frame.mag.palm.ent_id.is_some() { hand_target_companion(s, c, mc, hh) } else { None };
            if let Some((t, q, l, k)) = ht {
                let (t, q) = take_blend(s, hh, t, q, c.dt);
                place_mag(s, c, t, q, Some(hh), Some((l, k)));
                if s.frame.mag.palm.ent_id.is_some() {
                    if let Some((_, _, l_in, k_in)) = ht_comp {
                        palm_tick(s, c, mc, hh, l_in, k_in);
                    }
                }
            }
            s.frame.mag.hand = Some(hh);
            let mr = mag_from_raw(s, c, mc, hh, true);
            let ins_r = mc.f("seatSnapRadius", 0.12);
            let mut wa = mc.v3("wellAxis");
            let mut alt_well = false;
            if let (Some(wa0), Some(mr)) = (wa, mr) {
                let axes = mc.g("wellAxes").arr();
                if !axes.is_empty() {
                    let mut pick = if s.frame.mag.in_well { Some(s.frame.mag.well_pick) } else { None };
                    if pick.is_none() {
                        let mut best_p: Option<f64> = None;
                        for k in 0..=axes.len() {
                            let a = if k == 0 { Some(wa0) } else { axes[k - 1].as_array().and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])) };
                            let Some(a) = a else { continue };
                            let u = in_basis(c, a);
                            let v3 = sub(mr, w);
                            let dep = dot(v3, u);
                            let pp = len3(sub(v3, scale(u, dep)));
                            if dep > -0.02 && best_p.is_none_or(|b| pp < b) {
                                (pick, best_p) = (Some(k as i32), Some(pp));
                            }
                        }
                    }
                    s.frame.mag.well_pick = pick.unwrap_or(0);
                    if s.frame.mag.well_pick > 0 {
                        if let Some(a) = axes.get(s.frame.mag.well_pick as usize - 1).and_then(|a| a.as_array()).and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])) {
                            wa = Some(a);
                            alt_well = true;
                        }
                    }
                }
            }
            let aw = wa.map(|wa| in_basis(c, wa));
            s.frame.mag.need = mr.zip(aw).map(|(mr, aw)| (sub(w, mr), aw));
            let (mut depth, mut perp, mut ins_w) = (-1.0, -1.0, 0.0);
            let mut g2: Option<V3> = None;
            if let (Some(mr), Some(aw)) = (mr, aw) {
                let v2 = sub(mr, w);
                depth = dot(v2, aw);
                perp = len3(sub(v2, scale(aw, depth)));
                let d2 = depth.max(0.0);
                let mut of = scale(aw, d2);
                let wb = if alt_well { &J::Null } else { mc.g("wellBend") };
                if let Some(o2) = wb.v3("axis") {
                    let b = wb.f("at", 0.015);
                    let u0 = in_basis(c, o2);
                    let ul = len3(u0);
                    if ul > 1e-6 {
                        let u = scale(u0, 1.0 / ul);
                        let t1 = depth.min(b);
                        let p1 = len3(sub(v2, scale(aw, t1)));
                        let kv = scale(aw, b);
                        let t2 = dot(sub(v2, kv), u).max(0.0);
                        let p2 = len3(sub(sub(v2, kv), scale(u, t2)));
                        if p2 < p1 {
                            (depth, perp) = (b + t2, p2);
                            of = add(kv, scale(u, t2));
                        } else {
                            if depth > b {
                                depth = b + t2;
                            }
                            perp = p1;
                            of = scale(aw, t1.max(0.0));
                        }
                    }
                }
                if depth > mc.f("armDist", ins_r) {
                    (s.frame.mag.armed, s.frame.mag.guide_out) = (true, false);
                }
                if let Some((t, _)) = tw {
                    g2 = Some(add(t, of));
                }
                let wt = if alt_well { &J::Null } else { mc.g("wellTurn") };
                if let (true, Some(gv), Some((_, tq))) = (wt.present(), g2, tw) {
                    if depth > 0.0 {
                        let fr = (depth / wt.f("to", 0.035)).min(1.0);
                        let a = wt.v3("axis").unwrap_or([-1.0, 0.0, 0.0]);
                        let u = in_basis(c, a);
                        let ul = len3(u);
                        if ul > 1e-6 {
                            let hh2 = (wt.f("deg", 0.0) * fr).to_radians() * 0.5;
                            let sn = hh2.sin() / ul;
                            let r = [u[0] * sn, u[1] * sn, u[2] * sn, hh2.cos()];
                            let pv = add(w, of);
                            let dv = qrot(r, sub(gv, pv));
                            g2 = Some(add(pv, dv));
                            s.frame.mag.turn_q = Some(qmul(r, tq));
                            s.frame.mag.turn_on = true;
                        }
                    }
                } else if s.frame.mag.turn_q.is_some() {
                    s.frame.mag.turn_on = false;
                }
                let mdep = mc.f("magnetDepth", run * 1.6);
                if (s.frame.mag.armed || s.frame.mag.guide_out) && depth >= -0.02 && depth <= mdep {
                    let r = if s.frame.mag.in_well && !s.frame.mag.guide_out { ins_r * mc.f("holdWiden", 2.2) } else { ins_r };
                    ins_w = pull_w(perp, r, mc.f("insertGain", gain));
                    s.frame.mag.in_well = ins_w > 0.0;
                    if ins_w <= 0.0 {
                        s.frame.mag.guide_out = false;
                    }
                } else {
                    s.frame.mag.in_well = false;
                }
            } else if let Some(mr) = mr {
                depth = len3(sub(mr, w));
                perp = depth;
                if depth > mc.f("armDist", ins_r) {
                    s.frame.mag.armed = true;
                }
                ins_w = if s.frame.mag.armed { pull_w(depth, ins_r, gain) } else { 0.0 };
            }
            let mut palm_catching = false;
            if let Some(t_exit) = s.frame.mag.palm.pull_exit_at {
                if (super::belt::now() - t_exit).max(0.0) < PALM_PULL_LOCKOUT {
                    palm_catching = true;
                } else {
                    s.frame.mag.palm.pull_exit_at = None;
                }
            }
            if let Some((_, _, t0)) = s.frame.mag.palm.spawn_pose {
                let elapsed = (super::belt::now() - t0).max(0.0);
                if elapsed < PALM_CATCH_END + PALM_WELL_SETTLE {
                    palm_catching = true;
                    if depth >= 0.0 {
                        let prev = s.frame.mag.palm.well_gate_depth.unwrap_or(-1.0);
                        s.frame.mag.palm.well_gate_depth = Some(if prev < 0.0 { depth } else { prev.min(depth) });
                    }
                } else if let Some(anchor) = s.frame.mag.palm.well_gate_depth {
                    let mdep = mc.f("magnetDepth", run * 1.6);
                    let moved_toward_well = anchor >= 0.0 && depth >= 0.0 && depth <= anchor - PALM_WELL_PUSH_UNLOCK;
                    let left_zone = depth < 0.0 || depth > mdep || perp > ins_r * 1.3;
                    if moved_toward_well || left_zone {
                        s.frame.mag.palm.well_gate_depth = None;
                    } else {
                        palm_catching = true;
                        if depth > anchor {
                            s.frame.mag.palm.well_gate_depth = Some(depth);
                        }
                    }
                }
            }
            if s.frame.slide.grabbed || s.frame.slide.releasing || s.frame.mag.seated_in_gun || palm_catching {
                ins_w = 0.0;
                if s.frame.mag.seated_in_gun || palm_catching {
                    s.frame.mag.in_well = false;
                }
            } else {
                let was = s.frame.mag.ins_w.unwrap_or(0.0);
                if ins_w < was {
                    ins_w = ins_w.max(was - c.dt / MAG_LET_GO);
                } else if s.frame.mag.palm.ent_id.is_some() && ins_w > was {
                    // Gently ramp fresh-mag pull-in (`slot_out` -> well) without snapping or teleporting.
                    ins_w = ins_w.min(was + c.dt / 0.14);
                }
            }
            s.frame.mag.ins_w = Some(ins_w);
            let mut stage_d = if ins_w > 0.0 && aw.is_some() && depth >= 0.0 { depth } else { 1.0 };
            // past the first stage it is all the carry's hold: from there the stage eases at STAGE_SPEED
            let dmax = mc.g("poseStages").arr().first().map_or(1.0, |a| a.f("d", 1.0));
            stage_d = stage_d.min(dmax);
            if let Some(pd) = s.frame.mag.depth.filter(|d| d.is_finite()).map(|d| d.min(dmax)) {
                let step = c.dt * STAGE_SPEED;
                stage_d = pd + (stage_d - pd).clamp(-step, step);
            }
            (s.frame.mag.ins_d, s.frame.mag.perp, s.frame.mag.depth) = (Some(depth), Some(perp), Some(stage_d));
            // Re-evaluate wrist target at the updated `stage_d` (including `roll`) so the `"hand"` -> `"well"`
            // handoff pose is bit-identical to `well_wrist_target(d)` on the very first frame in the well!
            let tw_live = mag_wrist_target_at(s, c, mc, w, hh, s.frame.mag.roll, Some(stage_d)).or(tw);
            if let (Some((t_live, q_live)), Some(aw)) = (tw_live, aw) {
                let d2 = depth.max(0.0);
                let of = scale(aw, d2);
                let mut p_live = add(t_live, of);
                let mut q_out = q_live;
                let wt = if alt_well { &J::Null } else { mc.g("wellTurn") };
                if wt.present() && depth > 0.0 {
                    let r = well_turn(c, mc, depth).0;
                    let pv = add(w, of);
                    p_live = add(pv, qrot(r, sub(p_live, pv)));
                    q_out = qn(qmul(r, q_live));
                    s.frame.mag.turn_q = Some(q_out);
                    s.frame.mag.turn_on = true;
                }
                g2 = Some(p_live);
                x.tw = Some((t_live, q_out));
            } else if tw_live.is_some() {
                x.tw = tw_live;
            }
            mag_fade(s, mc, true, hh, Some(stage_d));
            if ins_w > 0.01 || s.frame.mag.in_well {
                // Keep inserting-hand collision disabled continuously while magnetized to the magwell!
                cvr_rig::vrik::physhands::body::suppress_hand_collision(hh, 120);
            }
            if let (Some(tq), true, true) = (s.frame.mag.turn_q, s.frame.mag.turn_on, mc.g("wellTurn").present()) {
                mag_magnet(s, c, &x, hh, ins_w, g2, Some(tq));
            } else {
                mag_magnet(s, c, &x, hh, ins_w, g2, None);
            }
            let seat = seated_world(c, mc);
            let seen_d = match (ht, seat) {
                (Some((t, ..)), Some((sx, _))) => len3(sub(t, sx)),
                _ => -1.0,
            };
            s.frame.mag.seen_d = Some(seen_d);
            let seat_now = if s.frame.mag.seated_in_gun || palm_catching {
                false
            } else if aw.is_some() && depth >= 0.0 {
                let frac = seat_frac(s, mc);
                depth <= (1.0 - frac) * run && perp <= ins_r
            } else {
                seen_d >= 0.0 && seen_d <= mc.f("seatRadius", 0.03)
            };
            if s.frame.mag.armed && (grip || (s.frame.mag.in_well && ins_w > 0.25)) && seat_now {
                let gs = if mc.g("selfSeat").present() { seated_world(c, mc) } else { None };
                let e0 = if gs.is_some() { mag_ent(s) } else { Handle::null() };
                if let (Some((gp, gq)), false) = (gs, e0.is_null()) {
                    mag_fade(s, mc, false, hh, None);
                    mag_magnet(s, c, &x, hh, 0.0, None, None);
                    let (t0, q0) = ht.map(|h| (h.0, h.1)).unwrap_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]));
                    let p5 = m::<[f32; 4]>(&e0, "GetWorldPosition", &[]).ok().map(f3).unwrap_or(t0);
                    let q5 = m::<[f32; 4]>(&e0, "GetWorldOrientation", &[]).ok().map(f4).unwrap_or(q0);
                    let d5 = qrot(neg(gq), sub(p5, gp));
                    let r5 = qmul(neg(gq), q5);
                    s.frame.mag.glide = Some(Glide { t: 0.0, from: d5, from_q: r5, dur: 0.0, hand: Some(hh) });
                    lead_reset(s, "glide");
                    let mg = &mut s.frame.mag;
                    (mg.state, mg.hand, mg.armed) = ("glide", None, false);
                    mg.grip_lock = true;
                } else {
                    if well_physics(c, mc) {
                        log!("[MagWell] seated by the hand ({:.0} mm out)\n", 1000.0 * depth);
                    }
                    seat_mag(s, c, &x, Some(hh));
                }
            } else if grip
                && !s.tune.hold
                && !s.frame.mag.seated_in_gun
                && hh == c.free
                && well_physics(c, mc)
                && aw.is_some()
                && s.frame.mag.armed
                && s.frame.mag.in_well
                && ins_w >= 0.999
                && !(s.frame.slide.grabbed || s.frame.slide.releasing)
                && depth >= 0.0
                && depth <= run
                && ht.is_some()
                && {
                    // its top in the well's mouth, on the line: the well takes it in, the hand keeps hold of it
                    let turned = s.frame.mag.turn_on && mc.g("wellTurn").present();
                    let q = if turned { s.frame.mag.turn_q.or(x.tw.map(|t| t.1)) } else { x.tw.map(|t| t.1) };
                    match (g2.or(x.tw.map(|t| t.0)), q) {
                        (Some(p), Some(q)) => {
                            let pose = ht.map_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]), |h| (h.0, h.1));
                            well_take_in(s, c, &x, mc, hh, depth, pose, (p, q))
                        }
                        _ => false,
                    }
                }
            {
                // in the mouth: the well holds it now, the hand runs it along the axis (well_frame)
            } else if !grip
                && !s.tune.hold
                && !s.frame.mag.seated_in_gun
                && well_physics(c, mc)
                && s.frame.mag.in_well
                && ins_w > 0.0
                && depth > (1.0 - seat_frac(s, mc)) * run
                && depth <= run + 0.01
                && ht.is_some()
                && {
                    let pin = match (x.hm, g2.or(tw.map(|t| t.0))) {
                        (Some(hm), Some(t)) => {
                            let p = add(hm, scale(sub(t, hm), ins_w));
                            let q = match (native::<[f32; 4]>("VRHandRawRot", &[Value::Int32(hh as i32)]).map(f4), tw.map(|t| t.1)) {
                                (Some(hq), Some(tq)) => qn(lerp_q(hq, tq, ins_w)),
                                (Some(hq), None) => hq,
                                _ => [0.0, 0.0, 0.0, 1.0],
                            };
                            Some((p, q))
                        }
                        _ => None,
                    };
                    let pose = ht.map_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0]), |h| (h.0, h.1));
                    let left_in_well = well_from_hand(s, c, &x, mc, hh, depth, pose, pin, false);
                    if left_in_well && s.frame.mag.palm.ent_id.is_some() {
                        // Player released grip while holding two mags at the well mouth: drop/clean palmed mag.
                        palm_despawn(s);
                    }
                    left_in_well
                }
            {
                // let go part way down the well: it stays there on the well's line (VR)
            } else if !grip && !s.tune.hold {
                let was_seated = std::mem::take(&mut s.frame.mag.seated_in_gun);
                let at_belt_stow = was_seated && belt_mag_dist(hh).is_some_and(|d| d <= belt_mag_radius() * 1.25);
                palm_despawn(s);
                if at_belt_stow {
                    let saved = s.frame.mag.carried.take().unwrap_or(0);
                    if saved > 0 {
                        give_reserve(&c.weapon, saved);
                    }
                    hand_unride(s);
                    despawn_mag(s);
                    hold_hide(s, None);
                    item_drop(s, hh, hand_slot(hh));
                    mag_fade(s, mc, false, hh, None);
                    mag_magnet(s, c, &x, hh, 0.0, None, None);
                    play_snd(&c.weapon, snd.s("magGrab"));
                    let mg = &mut s.frame.mag;
                    (mg.state, mg.hand, mg.armed, mg.from_belt) = ("in", None, false, false);
                    mg.depth = Some(0.0);
                    log!("[MagBelt] stowed magazine back to belt ({saved} rds returned to reserve)\n");
                } else {
                    if well_physics(c, mc) {
                        log!(
                            "[MagWell] let go out of the well: in it {}, magnet {:.2}, {:.0} mm out (seat {:.0}, mouth {:.0}), off the line {:.0} mm\n",
                            s.frame.mag.in_well,
                            ins_w,
                            1000.0 * depth,
                            1000.0 * (1.0 - seat_frac(s, mc)) * run,
                            1000.0 * run,
                            1000.0 * perp
                        );
                    }
                    hand_unride(s);
                    hold_hide(s, None);
                    item_drop(s, hh, hand_slot(hh));
                    mag_fade(s, mc, false, hh, None);
                    mag_magnet(s, c, &x, hh, 0.0, None, None);
                    let mut pose = ht.map(|h| (h.0, h.1));
                    if pose.is_none() {
                        let e = mag_ent(s);
                        if let Ok(ep) = m::<[f32; 4]>(&e, "GetWorldPosition", &[]) {
                            pose = Some((f3(ep), [0.0, 0.0, 0.0, 1.0]));
                        }
                    }
                    match pose {
                        Some((p, q)) => {
                            let hv = s.frame.mag.hold;
                            let v = hv.map_or([0.0; 3], |h| [h[7], h[8], h[9]]);
                            let wv = hv.map_or([0.0; 3], |h| [h[10], h[11], h[12]]);
                            drop_release(s, c, mc, p, q, v, wv, mc.s("entity"));
                        }
                        None => despawn_mag(s),
                    }
                    let mg = &mut s.frame.mag;
                    mg.drop_rounds = if mg.drop_id.is_some() { mg.carried.take() } else { None };
                    mg.from_belt = false;
                    (mg.state, mg.hand, mg.armed, mg.carried) = (if was_seated { "in" } else { "gone" }, None, false, None);
                    mg.depth = Some(0.0);
                }
            }
        }
        "well" => {
            // a rifle's release is the free hand's trigger (pullTrigger), a pistol's the button
            let release = btn || (mc.b("pullTrigger") && !two_hand_owns_support && squeeze(Some("trigger"), free));
            well_frame(s, c, &x, mc, grip_take, release);
        }
        "glide" => {
            let seat = seated_world(c, mc);
            let glide_hand = s.frame.mag.glide.as_ref().and_then(|g| g.hand);
            if let (Some(gh), true) = (glide_hand, s.frame.mag.palm.ent_id.is_some()) {
                if let Some((_, _, l, k)) = hand_target_companion(s, c, mc, gh) {
                    palm_tick(s, c, mc, gh, l, k);
                }
            }
            match (&s.frame.mag.glide, seat) {
                (Some(g), Some((sp5, sq5))) => {
                    let tt = mc.g("selfSeat").f("time", 0.11);
                    let gt = g.t + c.dt;
                    let (d0, q0) = (g.from, g.from_q);
                    let f = (gt / tt.max(1e-3)).min(1.0);
                    let e5 = 1.0 - (1.0 - f) * (1.0 - f);
                    let k5 = 1.0 - e5;
                    let o5 = qrot(sq5, scale(d0, k5));
                    let qq = qslerp(q0, [0.0, 0.0, 0.0, 1.0], e5);
                    let wq = qmul(sq5, qq);
                    if let Some(g) = &mut s.frame.mag.glide {
                        g.t = gt;
                    }
                    let e5e = mag_ent(s);
                    if !e5e.is_null() {
                        let (gd, _) = fresh_delta(c.b);
                        let (gp, _) = lead_world(s, "glide", add(add(sp5, o5), gd));
                        place_ent(&e5e, gp, wq);
                    }
                    s.frame.mag.depth = Some(len3(scale(d0, k5)));
                    if f >= 1.0 {
                        seat_mag(s, c, &x, glide_hand);
                    }
                }
                _ => seat_mag(s, c, &x, glide_hand),
            }
        }
        _ => {}
    }
    tick_unpin_ease(s, c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_in_holder_roundtrips_without_free_wrist_dependence() {
        let hp = [0.2, 0.4, 1.1];
        let a = 0.35f64;
        let hq = qn([0.1, -0.2, (0.5 * a).sin(), (0.5 * a).cos()]);
        let tp = [0.15, 0.38, 0.98];
        let tq = qn([0.25, 0.15, -0.3, 0.9]);
        let (rel_p, rel_q) = target_in_holder(hp, hq, tp, tq);
        let p_out = add(hp, qrot(hq, rel_p));
        let q_out = qn(qmul(hq, rel_q));
        for k in 0..3 {
            assert!((p_out[k] - tp[k]).abs() < 1e-9);
        }
        let dot_q = (0..4).map(|k| q_out[k] * tq[k]).sum::<f64>().abs();
        assert!(dot_q > 1.0 - 1e-9);
    }

    #[test]
    fn palm_v_slots_place_fresh_outer_left_and_old_inner_right_mirror_symmetrically() {
        let mc = serde_json::json!({ "drop": { "flat": 0.014 } });
        let lp_l = [0.116, 0.004, -0.039];
        let lk_l = qn([-0.006, 0.693, -0.055, 0.719]);
        let (p_out_l, q_out_l) = palm_outer_slot(&mc, 0, lp_l, lk_l, 1.0);
        let (p_in_l, q_in_l) = palm_inner_slot(&mc, 0, lp_l, lk_l, 1.0);
        // FRESH (`slot_out`) shifts cleanly outward along +Z (LEFT on left hand, away from pistol grip) by >= 30 mm,
        // while OLD (`slot_in`) stays on the inner/RIGHT palm side (`-Z`), giving a 25 deg V (`\ /`) with zero overlap!
        assert!(p_out_l[2] - p_in_l[2] >= 0.030, "expected >=30 mm V separation, got {}", p_out_l[2] - p_in_l[2]);
        assert!(p_in_l[2] <= lp_l[2] + 1e-6, "old mag must stay on inner/RIGHT side of palm: in={} lp={}", p_in_l[2], lp_l[2]);
        // At tuck=0 / splay=0, both slots reduce identically to `(lp, lk)`.
        let (p_out_0, _) = palm_outer_slot(&mc, 0, lp_l, lk_l, 0.0);
        let (p_in_0, _) = palm_inner_slot(&mc, 0, lp_l, lk_l, 0.0);
        assert!(len3(sub(p_out_0, lp_l)) < 1e-9 && len3(sub(p_in_0, lp_l)) < 1e-9);
        // Right-hand mirror symmetry (left-handed mode).
        let lp_r = [-lp_l[0], lp_l[1], lp_l[2]];
        let lk_r = qn([lk_l[0], -lk_l[1], -lk_l[2], lk_l[3]]);
        let (p_out_r, q_out_r) = palm_outer_slot(&mc, 1, lp_r, lk_r, 1.0);
        let (p_in_r, q_in_r) = palm_inner_slot(&mc, 1, lp_r, lk_r, 1.0);
        assert!(p_out_r[2] - p_in_r[2] >= 0.030);
        assert!((p_out_l[0] + p_out_r[0]).abs() < 1e-6);
        assert!((p_out_l[1] - p_out_r[1]).abs() < 1e-6);
        assert!((p_out_l[2] - p_out_r[2]).abs() < 1e-6);
        assert!((p_in_l[0] + p_in_r[0]).abs() < 1e-6);
        // Feed lips splay outward (+Z) on FRESH (`slot_out`) and inward (-Z) on OLD (`slot_in`) -> crisp V!
        let up_out_l = qrot(q_out_l, [0.0, 0.0, 1.0]);
        let up_out_r = qrot(q_out_r, [0.0, 0.0, 1.0]);
        let up_in_l = qrot(q_in_l, [0.0, 0.0, 1.0]);
        let up_in_r = qrot(q_in_r, [0.0, 0.0, 1.0]);
        assert!(up_out_l[2] > 0.24 && up_out_r[2] > 0.24, "fresh mag must cant outward +Z: L={up_out_l:?} R={up_out_r:?}");
        assert!(up_in_l[2] < -0.10 && up_in_r[2] < -0.10, "old mag must cant inward -Z: L={up_in_l:?} R={up_in_r:?}");
        // All C++-baked dual-mag hand poses (generic pistol + Senkoh LX) must exist in reload_data.json with 19 normalized finger bones.
        for name in [
            "dual_mag_dock",
            "dual_mag_cradle",
            "dual_mag_insert",
            "senkoh_dual_mag_dock",
            "senkoh_dual_mag_cradle",
            "senkoh_dual_mag_insert",
        ] {
            let p = data::pose(name).unwrap_or_else(|| panic!("missing baked pose {name}"));
            assert_eq!(p.len(), 19, "pose {name} must have 19 finger bones");
            for (bone, q) in &p {
                let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
                assert!((n - 1.0).abs() < 1e-3, "pose {name} bone {bone} unnormalized: {n}");
            }
        }
    }

    #[test]
    fn palm_drop_bezier_never_overshoots_catching_palm() {
        let sx = [0.0, 0.0, 1.0];
        let sq = [0.0, 0.0, 0.0, 1.0];
        let ax = [0.0, 0.0, -1.0];
        // Catching palm is only 65 mm below seated well and 45 mm sideways (must NOT shoot 115 mm downward!)
        let target_p = [-0.045, 0.0, 0.935];
        let target_q = qn([0.0, 0.3827, 0.0, 0.9239]);
        let mut min_z = f64::MAX;
        for step in 0..=20 {
            let u = step as f64 / 20.0;
            let (p, _) = palm_drop_bezier(sx, sq, ax, target_p, target_q, 0.115, u);
            min_z = min_z.min(p[2]);
        }
        assert!(min_z >= target_p[2] - 1e-6, "drop overshot below palm: min_z={min_z} target={}", target_p[2]);
        let (p0, _) = palm_drop_bezier(sx, sq, ax, target_p, target_q, 0.115, 0.0);
        let (p1, _) = palm_drop_bezier(sx, sq, ax, target_p, target_q, 0.115, 1.0);
        assert!(len3(sub(p0, sx)) < 1e-9);
        assert!(len3(sub(p1, target_p)) < 1e-9);
    }

    #[test]
    fn mag_empty_predicates_distinguish_fresh_loaded_and_empty() {
        let mut s = State::new();
        s.frame.mag.dry = true;
        // Fresh magazine grabbed from belt has carried == None even if previous mag was dry -> must NOT show empty.
        assert!(!held_mag_empty(&s));
        assert!(!drop_mag_empty(&s));

        s.frame.mag.carried = Some(0);
        assert!(held_mag_empty(&s));
        s.frame.mag.carried = Some(3);
        assert!(!held_mag_empty(&s));

        s.frame.mag.drop_rounds = Some(0);
        assert!(drop_mag_empty(&s));
        s.frame.mag.drop_rounds = Some(1);
        assert!(!drop_mag_empty(&s));
    }

    #[test]
    fn mag_mesh_comp_matches_multi_part_quasar_and_baked_pistol_assets_exist() {
        assert!(is_mag_mesh_comp("mag_mesh"));
        assert!(is_mag_mesh_comp("mag_mesh_01"));
        assert!(is_mag_mesh_comp("mag_mesh_16"));
        assert!(is_mag_mesh_comp("drum_box_00"));
        assert!(is_mag_mesh_comp("drum_box_01"));
        assert!(is_mag_mesh_comp("drum_box_02"));
        assert!(!is_mag_mesh_comp("vrp_mag_empty"));
        assert!(!is_mag_mesh_comp("shadow_mesh"));
        assert!(!is_mag_mesh_comp("Mesh8404"));

        let root = data::data();
        let ws = root.g("weapons");
        for rev in ["darra_quasar", "darra_nova", "midnight_sor22"] {
            assert!(ws.g(rev).g("mag").g("well").b("off"), "{rev} must have mag.well.off = true");
        }
        let metel_mag = ws.g("techtronika_metel").g("mag");
        assert!(!metel_mag.g("selfSeat").present(), "metel must use well_physics for magwell retention");
        assert!(metel_mag.b("earlySeat"), "metel must enable earlySeat");
        let s = State::new();
        assert!((seat_frac(&s, metel_mag) - 0.45).abs() < 1e-6, "metel seat_frac must honor early seatAt=0.45");
        assert!(metel_mag.g("well").f("catch", 0.0) >= 15.0, "metel must retain mag in well against gravity");
        // Normal pistol keeps VR 0.84 floor
        assert!((seat_frac(&s, ws.g("constitutional_unity").g("mag")) - 0.84).abs() < 1e-6);
        assert!(ws.g("malorian_silverhand").g("slide").v3("restLocal").is_some(), "malorian must have slide.restLocal");
    }

    #[test]
    fn two_hand_grip_blocks_seated_mag_trigger_pull() {
        assert!(block_seated_mag_for_two_hand("in", true));
        assert!(!block_seated_mag_for_two_hand("in", false));
        assert!(!block_seated_mag_for_two_hand("gone", true));
        assert!(!block_seated_mag_for_two_hand("hand", true));
        assert!(!block_seated_mag_for_two_hand("well", true));
    }

    #[test]
    fn belt_mag_forbids_dominant_hand_and_yields_to_holsters() {
        // Right-handed mode (dominant = 1): only left hand (0) may draw belt mags.
        assert!(belt_mag_hand_allowed(0, 1));
        assert!(!belt_mag_hand_allowed(1, 1));
        // Left-handed mode (dominant = 0): only right hand (1) may draw belt mags.
        assert!(belt_mag_hand_allowed(1, 0));
        assert!(!belt_mag_hand_allowed(0, 0));

        // No holster in reach -> belt mag is allowed (both seated dual-mag and empty-mag reload).
        assert!(!belt_mag_yields_to_holster(0.08, None, true));
        assert!(!belt_mag_yields_to_holster(0.08, None, false));

        // Any reachable holster ALWAYS beats grabbing a 2nd spare mag while old mag is still seated.
        assert!(belt_mag_yields_to_holster(0.04, Some(0.12), true));
        assert!(belt_mag_yields_to_holster(0.12, Some(0.05), true));

        // When old mag is already ejected, whichever is physically closer wins (ties favor holster).
        assert!(belt_mag_yields_to_holster(0.10, Some(0.07), false));
        assert!(belt_mag_yields_to_holster(0.10, Some(0.10), false));
        assert!(!belt_mag_yields_to_holster(0.05, Some(0.11), false));
    }
}
